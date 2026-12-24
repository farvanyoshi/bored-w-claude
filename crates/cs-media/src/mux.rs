//! Writes WebM files: packets of any of its codecs, in clusters of a few
//! seconds, so that a part of the file is of use before the rest exists.

use crate::{Codec, Error, Kind, Result, Track};

/// The longest cluster. Times in one are 16 bits of milliseconds.
const CLUSTER_MS: i64 = 5_000;
/// Clusters larger than this are finished early.
const CLUSTER_BYTES: usize = 4 << 20;

pub struct WebmWriter {
    /// Whether each track is video, and its `delay_us`.
    tracks: Vec<(bool, i64)>,
    out: Vec<u8>,
    /// The cluster being filled: its time and its blocks.
    cluster: Option<(i64, Vec<u8>)>,
    /// Where the duration is in `out`, until a part was taken.
    duration_at: Option<usize>,
    end_ms: i64,
}

impl WebmWriter {
    /// `Track::extra` must hold what the codec's mapping asks for.
    pub fn new(tracks: &[Track]) -> Result<WebmWriter> {
        let mut entries = Vec::new();
        for (i, t) in tracks.iter().enumerate() {
            let codec = match &t.codec {
                Codec::Vp8 => "V_VP8",
                Codec::Vp9 => "V_VP9",
                Codec::Av1 => "V_AV1",
                Codec::Opus => "A_OPUS",
                Codec::Vorbis => "A_VORBIS",
                c => return Err(Error::Unsupported(format!("{} in WebM", c.name()))),
            };
            let mut e = Vec::new();
            uint(&mut e, 0xd7, i as u64 + 1);
            uint(&mut e, 0x73c5, i as u64 + 1);
            uint(&mut e, 0x9c, 0); // no lacing
            element(&mut e, 0x86, codec.as_bytes());
            if !t.extra.is_empty() {
                element(&mut e, 0x63a2, &t.extra);
            }
            if t.delay_us > 0 {
                uint(&mut e, 0x56aa, t.delay_us as u64 * 1000);
            }
            if t.preroll_us > 0 {
                uint(&mut e, 0x56bb, t.preroll_us as u64 * 1000);
            }
            let mut kind = Vec::new();
            match t.kind {
                Kind::Video { width, height } => {
                    uint(&mut e, 0x83, 1);
                    uint(&mut kind, 0xb0, width as u64);
                    uint(&mut kind, 0xba, height as u64);
                    element(&mut e, 0xe0, &kind);
                }
                Kind::Audio { rate, channels } => {
                    uint(&mut e, 0x83, 2);
                    element(&mut kind, 0xb5, &(rate as f64).to_be_bytes());
                    uint(&mut kind, 0x9f, channels as u64);
                    element(&mut e, 0xe1, &kind);
                }
            }
            element(&mut entries, 0xae, &e);
        }
        let mut out = Vec::new();
        let mut head = Vec::new();
        for (id, v) in [(0x4286, 1), (0x42f7, 1), (0x42f2, 4), (0x42f3, 8)] {
            uint(&mut head, id, v);
        }
        element(&mut head, 0x4282, b"webm");
        uint(&mut head, 0x4287, 4);
        uint(&mut head, 0x4285, 2);
        element(&mut out, 0x1a45dfa3, &head);
        // a segment of unknown size: more may always follow
        id(&mut out, 0x18538067);
        out.extend([0x01, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff]);
        let mut info = Vec::new();
        uint(&mut info, 0x2ad7b1, 1_000_000);
        element(&mut info, 0x4d80, b"cellsurf");
        element(&mut info, 0x5741, b"cellsurf");
        // room for the duration, which only the end of the recording tells
        element(&mut info, 0xec, &[0; 9]);
        element(&mut out, 0x1549a966, &info);
        let duration_at = Some(out.len() - 11);
        element(&mut out, 0x1654ae6b, &entries);
        Ok(WebmWriter {
            tracks: tracks
                .iter()
                .map(|t| (matches!(t.kind, Kind::Video { .. }), t.delay_us.max(0)))
                .collect(),
            out,
            cluster: None,
            duration_at,
            end_ms: 0,
        })
    }

    /// Add a packet that is shown or heard at `from_us` for `len_us`. They
    /// come in the order of their times, roughly.
    pub fn push(
        &mut self,
        track: usize,
        (from_us, len_us): (i64, i64),
        key: bool,
        data: &[u8],
    ) -> Result<()> {
        let (video, delay) = *self
            .tracks
            .get(track)
            .ok_or(Error::Invalid("no such track"))?;
        let ms = ((from_us + delay).max(0) + 500) / 1000;
        let full = self.cluster.as_ref().is_some_and(|(from, blocks)| {
            !(-30_000..CLUSTER_MS).contains(&(ms - from))
                || blocks.len() > CLUSTER_BYTES
                || video && key && !blocks.is_empty()
        });
        if full {
            self.end_cluster();
        }
        let (from, blocks) = self.cluster.get_or_insert_with(|| (ms, Vec::new()));
        id(blocks, 0xa3);
        size(blocks, data.len() + 4);
        blocks.push(0x81 + track as u8);
        blocks.extend(((ms - *from) as i16).to_be_bytes());
        blocks.push(if key { 0x80 } else { 0 });
        blocks.extend(data);
        self.end_ms = self.end_ms.max(ms + (len_us.max(0) + 500) / 1000);
        Ok(())
    }

    fn end_cluster(&mut self) {
        if let Some((from, blocks)) = self.cluster.take() {
            let mut c = Vec::with_capacity(blocks.len() + 16);
            uint(&mut c, 0xe7, from as u64);
            c.extend(blocks);
            element(&mut self.out, 0x1f43b675, &c);
        }
    }

    /// What there is so far, for a recording that is read in parts.
    pub fn take(&mut self) -> Vec<u8> {
        self.end_cluster();
        self.duration_at = None;
        std::mem::take(&mut self.out)
    }

    /// How many bytes wait to be taken.
    pub fn len(&self) -> usize {
        self.out.len() + self.cluster.as_ref().map_or(0, |c| c.1.len())
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The rest. If no part was taken, the file says how long it is.
    pub fn finish(mut self) -> Vec<u8> {
        self.end_cluster();
        if let Some(at) = self.duration_at {
            let mut d = Vec::new();
            element(&mut d, 0x4489, &(self.end_ms as f64).to_be_bytes());
            self.out[at..at + 11].copy_from_slice(&d);
        }
        self.out
    }
}

fn id(out: &mut Vec<u8>, id: u32) {
    let skip = id.leading_zeros() as usize / 8;
    out.extend(&id.to_be_bytes()[skip..]);
}

fn size(out: &mut Vec<u8>, n: usize) {
    // the shortest form; all ones would mean "unknown"
    let len = (1..8)
        .find(|l| (n as u64) < (1 << (7 * l)) - 1)
        .unwrap_or(8);
    let v = n as u64 | 1 << (7 * len);
    out.extend(&v.to_be_bytes()[8 - len..]);
}

fn element(out: &mut Vec<u8>, name: u32, data: &[u8]) {
    id(out, name);
    size(out, data.len());
    out.extend(data);
}

fn uint(out: &mut Vec<u8>, name: u32, v: u64) {
    let skip = (v.leading_zeros() as usize / 8).min(7);
    element(out, name, &v.to_be_bytes()[skip..]);
}
