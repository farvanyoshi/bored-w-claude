//! Cuts a WebM or fragmented MP4 file that arrives in pieces of any size
//! into its parts: set-up data, and segments that can each be read alone
//! after it. Media Source Extensions hand files over like this.

use crate::{Error, Result};

/// The largest part, whole.
const MAX: usize = 64 << 20;

#[derive(Debug, PartialEq, Eq)]
pub enum Part {
    /// The start of a file without any packets.
    Init(Vec<u8>),
    /// To be appended to the last `Init` to get a file.
    Media(Vec<u8>),
}

#[derive(Default)]
pub struct Segments {
    buf: Vec<u8>,
    /// Bytes to pass over.
    skip: u64,
    /// The set-up data so far.
    init: Vec<u8>,
    /// An MP4 fragment's `moof`, which waits for its `mdat`.
    moof: Vec<u8>,
}

const EBML: u32 = 0x1a45dfa3;
const SEGMENT: u32 = 0x18538067;
const INFO: u32 = 0x1549a966;
const TRACKS: u32 = 0x1654ae6b;
const CLUSTER: u32 = 0x1f43b675;

/// What to do with the start of the buffer.
enum Step {
    Wait,
    /// Drop this many bytes.
    Skip(u64),
    /// This many bytes are part of the set-up data; is that complete?
    Init(usize, bool),
    Media(usize),
    Moof(usize),
}

impl Segments {
    /// Forget a part that isn't complete.
    pub fn reset(&mut self) {
        *self = Segments::default();
    }

    /// Nothing more comes: a last WebM cluster of unknown size is complete.
    pub fn finish(&mut self) -> Option<Part> {
        let whole = matches!(element(&self.buf), Ok(Some((CLUSTER, None, _))));
        whole.then(|| Part::Media(std::mem::take(&mut self.buf)))
    }

    /// Take more of the file and return the parts that are complete.
    pub fn push(&mut self, data: &[u8]) -> Result<Vec<Part>> {
        let passed = self.skip.min(data.len() as u64) as usize;
        self.skip -= passed as u64;
        self.buf.extend_from_slice(&data[passed..]);
        let mut out = Vec::new();
        let mut at = 0;
        loop {
            let rest = &self.buf[at..];
            let step = match rest {
                [] => Step::Wait,
                // (names of WebM's large elements, a filler and a checksum)
                [0x10..=0x1f | 0xec | 0xbf, ..] => webm(rest)?,
                // (sizes of boxes)
                [0..=0x0f, ..] => mp4(rest)?,
                _ => return Err(Error::Invalid("neither WebM nor MP4")),
            };
            let used = match step {
                Step::Wait => break,
                Step::Skip(n) => {
                    let here = n.min(rest.len() as u64);
                    self.skip = n - here;
                    here as usize
                }
                Step::Init(n, done) => {
                    if rest.starts_with(&EBML.to_be_bytes()) || rest[4..].starts_with(b"ftyp") {
                        self.init.clear();
                    }
                    self.init.extend_from_slice(&rest[..n]);
                    if rest.starts_with(&SEGMENT.to_be_bytes()) {
                        // its size says nothing about the parts
                        self.init.truncate(self.init.len() - n + 4);
                        self.init.extend([1, 255, 255, 255, 255, 255, 255, 255]);
                    }
                    if done {
                        out.push(Part::Init(self.init.clone()));
                    }
                    n
                }
                Step::Media(n) => {
                    let mut m = std::mem::take(&mut self.moof);
                    m.extend_from_slice(&rest[..n]);
                    out.push(Part::Media(m));
                    n
                }
                Step::Moof(n) => {
                    self.moof = rest[..n].to_vec();
                    n
                }
            };
            at += used;
        }
        self.buf.drain(..at);
        if self.buf.len() > MAX || self.init.len() > MAX {
            return Err(Error::Invalid("a segment is too large"));
        }
        Ok(out)
    }
}

/// An element's name and size (`None`: unknown), and how long they are.
fn element(d: &[u8]) -> Result<Option<(u32, Option<u64>, usize)>> {
    let bad = Error::Invalid("not a WebM segment");
    let Some(&first) = d.first() else {
        return Ok(None);
    };
    let n = first.leading_zeros() as usize + 1;
    if n > 4 {
        return Err(bad);
    }
    let (Some(name), Some(&s)) = (d.get(..n), d.get(n)) else {
        return Ok(None);
    };
    let name = name.iter().fold(0, |v, &b| v << 8 | b as u32);
    let len = s.leading_zeros() as usize + 1;
    if len > 8 {
        return Err(bad);
    }
    let Some(size) = d.get(n..n + len) else {
        return Ok(None);
    };
    let size = size.iter().fold(0, |v, &b| v << 8 | b as u64) & ((1 << (7 * len)) - 1);
    let unknown = size == (1 << (7 * len)) - 1;
    Ok(Some((name, (!unknown).then_some(size), n + len)))
}

fn webm(d: &[u8]) -> Result<Step> {
    let Some((name, size, head)) = element(d)? else {
        return Ok(Step::Wait);
    };
    if name == SEGMENT {
        return Ok(Step::Init(head, false));
    }
    if name == CLUSTER && size.is_none() {
        // it ends where something begins that isn't part of a cluster
        let mut at = head;
        loop {
            let Some((name, size, head)) = element(&d[at..])? else {
                return Ok(Step::Wait);
            };
            if name > 0xffff {
                return Ok(Step::Media(at));
            }
            let size = size.ok_or(Error::Invalid("not a WebM segment"))?;
            let end = (at + head) as u64 + size;
            if end > d.len() as u64 {
                return Ok(Step::Wait);
            }
            at = end as usize;
        }
    }
    let size = size.ok_or(Error::Invalid("not a WebM segment"))?;
    let end = head as u64 + size;
    let wanted = matches!(name, EBML | INFO | TRACKS | CLUSTER);
    if !wanted {
        return Ok(Step::Skip(end));
    }
    if end > MAX as u64 {
        return Err(Error::Invalid("a segment is too large"));
    }
    let end = end as usize;
    Ok(match name {
        _ if d.len() < end => Step::Wait,
        CLUSTER => Step::Media(end),
        _ => Step::Init(end, name == TRACKS),
    })
}

fn mp4(d: &[u8]) -> Result<Step> {
    let Some((head, _)) = d.split_first_chunk::<8>() else {
        return Ok(Step::Wait);
    };
    let kind = &head[4..];
    if !kind.iter().all(|b| (0x20..0x7f).contains(b)) {
        return Err(Error::Invalid("neither WebM nor MP4"));
    }
    let mut size = u32::from_be_bytes([head[0], head[1], head[2], head[3]]) as u64;
    if size == 1 {
        let Some(long) = d.get(8..16) else {
            return Ok(Step::Wait);
        };
        size = long.iter().fold(0, |v, &b| v << 8 | b as u64);
    }
    if size < 8 {
        return Err(Error::Invalid("MP4 box size"));
    }
    if !matches!(kind, b"ftyp" | b"moov" | b"moof" | b"mdat") {
        return Ok(Step::Skip(size));
    }
    if size > MAX as u64 {
        return Err(Error::Invalid("a segment is too large"));
    }
    let size = size as usize;
    Ok(match kind {
        _ if d.len() < size => Step::Wait,
        b"moof" => Step::Moof(size),
        b"mdat" => Step::Media(size),
        _ => Step::Init(size, kind == b"moov"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn el(name: u32, size: &[u8], data: &[u8]) -> Vec<u8> {
        let skip = name.leading_zeros() as usize / 8;
        [&name.to_be_bytes()[skip..], size, data].concat()
    }

    #[test]
    fn webm_is_cut_wherever_it_arrives() {
        let block = el(0xa3, &[0x83], b"abc");
        let time = el(0xe7, &[0x81], &[7]);
        let known = el(CLUSTER, &[0x88], &[&time[..], &block].concat());
        let unknown = el(CLUSTER, &[0xff], &[&time[..], &block, &block].concat());
        let file = [
            el(EBML, &[0x82], b"eb"),
            el(SEGMENT, &[0x40, 0x90], b""),
            el(0x114d9b74, &[0x84], b"seek"),
            el(INFO, &[0x81], b"i"),
            el(0xec, &[0x82], b"  "),
            el(TRACKS, &[0x81], b"t"),
            known.clone(),
            unknown.clone(),
            known.clone(),
            el(0x1c53bb6b, &[0x82], b"cu"),
        ]
        .concat();
        let init = [
            el(EBML, &[0x82], b"eb"),
            el(SEGMENT, &[1, 255, 255, 255, 255, 255, 255, 255], b""),
            el(INFO, &[0x81], b"i"),
            el(TRACKS, &[0x81], b"t"),
        ]
        .concat();
        for step in [1, 3, 7, file.len()] {
            let mut s = Segments::default();
            let parts: Vec<_> = file.chunks(step).flat_map(|c| s.push(c).unwrap()).collect();
            let media = |m: &Vec<u8>| Part::Media(m.clone());
            let want = [
                Part::Init(init.clone()),
                media(&known),
                media(&unknown),
                media(&known),
            ];
            assert_eq!(parts, want, "{step}");
        }
    }

    #[test]
    fn mp4_is_cut_too() {
        let bx = |kind: &[u8], data: &[u8]| {
            [&(data.len() as u32 + 8).to_be_bytes(), kind, data].concat()
        };
        let (ftyp, moov) = (bx(b"ftyp", b"iso5"), bx(b"moov", b"..."));
        let (moof, mdat) = (bx(b"moof", b"f"), bx(b"mdat", b"data"));
        let file = [
            &ftyp[..],
            &moov,
            &bx(b"sidx", b"12"),
            &moof,
            &mdat,
            &moof,
            &mdat,
        ]
        .concat();
        for step in [1, 5, file.len()] {
            let mut s = Segments::default();
            let parts: Vec<_> = file.chunks(step).flat_map(|c| s.push(c).unwrap()).collect();
            let media = || Part::Media([&moof[..], &mdat].concat());
            let init = Part::Init([&ftyp[..], &moov].concat());
            assert_eq!(parts, [init, media(), media()], "{step}");
        }
    }

    #[test]
    fn other_things_are_refused() {
        for bad in [
            &b"\0\0\0\x04free"[..],
            b"<!doctype html>",
            b"\x7fELF\0\0\0\0\0",
            &[0; 20],
        ] {
            assert!(Segments::default().push(bad).is_err(), "{bad:?}");
        }
    }
}
