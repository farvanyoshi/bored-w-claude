//! Bare MP3 files: ID3 tags, a Xing/Info or VBRI header, then frames.

use super::{audio, plain, Demuxer, Reader};
use crate::audio::mp3::FrameHeader;
use crate::util::scale;
use crate::{Codec, Error, Packet, Result, Track};

/// Seeking counts frames up to this many bytes into the file.
const WALK: u64 = 1 << 20;

pub(super) struct Mp3File {
    r: Reader,
    track: [Track; 1],
    first: FrameHeader,
    start: u64,
    end: Option<u64>,
    /// Number of frames, if the file says.
    frames: Option<u64>,
    toc: Option<Vec<u8>>,
    /// Encoder delay and padding, in samples.
    gapless: Option<(u32, u32)>,
    /// The frame the reader is at.
    frame: u64,
    /// `frame` is a guess after a seek without an index.
    seeked: bool,
}

impl Mp3File {
    pub fn open(mut r: Reader) -> Result<Mp3File> {
        let mut h = [0u8; 10];
        // ID3v2 tags, possibly several
        for _ in 0..16 {
            let at = r.pos();
            r.read_exact(&mut h)?;
            r.seek(at);
            if &h[..3] != b"ID3" {
                break;
            }
            let size = h[6..10]
                .iter()
                .fold(0u64, |v, &b| v << 7 | (b & 0x7f) as u64);
            r.skip(10 + size + if h[5] & 0x10 != 0 { 10 } else { 0 });
        }
        let first = sync(&mut r, None)?.ok_or(Error::Invalid("no MP3 frames"))?;
        let mut start = r.pos();
        let data = r.read_vec(first.size).unwrap_or_default();
        r.seek(start);
        let mut frames = None;
        let mut toc = None;
        let mut gapless = None;
        let at = 4 + if first.crc { 2 } else { 0 } + first.side_info();
        let tag = data.get(at..at + 4).unwrap_or(&[]);
        if tag == b"Xing" || tag == b"Info" {
            let mut b = crate::util::Bytes::new(&data[at + 4..]);
            let mut parse = || -> Result<()> {
                let flags = b.be32()?;
                if flags & 1 != 0 {
                    frames = Some(b.be32()? as u64);
                }
                if flags & 2 != 0 {
                    b.be32()?;
                }
                if flags & 4 != 0 {
                    toc = Some(b.take(100)?.to_vec());
                }
                if flags & 8 != 0 {
                    b.be32()?;
                }
                // the LAME extension: 21 bytes in, 12 + 12 bits
                let lame = b.take(24)?;
                if lame[..4].iter().all(|c| c.is_ascii_graphic()) {
                    let v = (lame[21] as u32) << 16 | (lame[22] as u32) << 8 | lame[23] as u32;
                    gapless = Some((v >> 12, v & 0xfff));
                }
                Ok(())
            };
            let _ = parse(); // a short header still counts
            start += first.size as u64;
            r.seek(start);
        } else if data.get(36..40) == Some(b"VBRI") {
            frames = data
                .get(50..54)
                .map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]) as u64);
            start += first.size as u64;
            r.seek(start);
        }
        let mut end = r.size()?;
        if let Some(len) = end {
            // an ID3v1 tag at the end
            if len >= start + 128 {
                let mut t = [0u8; 3];
                r.seek(len - 128);
                r.read_exact(&mut t)?;
                r.seek(start);
                if &t == b"TAG" {
                    end = Some(len - 128);
                }
            }
        }
        let mut track = plain(audio(first.rate, first.channels)?, Codec::Mp3);
        if let Some((delay, _)) = gapless {
            // 529: the decoder's own delay
            track.delay_us = scale(delay as i64 + 529, 1_000_000, first.rate as i64);
        }
        track.preroll_us = scale(first.samples as i64 * 2, 1_000_000, first.rate as i64);
        Ok(Mp3File {
            r,
            track: [track],
            first,
            start,
            end,
            frames: frames.filter(|&f| f > 0),
            toc,
            gapless,
            frame: 0,
            seeked: false,
        })
    }

    /// Length in samples, before gapless trimming.
    fn samples(&self) -> Option<u64> {
        let per = self.first.samples as u64;
        match (self.frames, self.end) {
            (Some(f), _) => Some(f * per),
            (None, Some(end)) => {
                Some(end.saturating_sub(self.start) / self.first.size.max(1) as u64 * per)
            }
            _ => None,
        }
    }
}

/// Move `r` to the next frame header; with `like`, one of the same stream.
fn sync(r: &mut Reader, like: Option<&FrameHeader>) -> Result<Option<FrameHeader>> {
    let from = r.pos();
    // junk between frames is common, megabytes of it are not
    let mut off = 0u64;
    let mut buf = vec![0u8; 4096];
    while off < 4 << 20 {
        r.seek(from + off);
        let n = r.read_some(&mut buf)?;
        if n < 4 {
            return Ok(None);
        }
        for i in 0..n - 3 {
            if buf[i] != 0xff {
                continue;
            }
            let Some(h) = FrameHeader::parse(&buf[i..i + 4]) else {
                continue;
            };
            if let Some(l) = like {
                if !h.same_stream(l) {
                    continue;
                }
            }
            let at = from + off + i as u64;
            // a second header has to follow, unless the file ends
            r.seek(at + h.size as u64);
            let mut next = [0u8; 4];
            let ok = r.read_some(&mut next)? < 4
                || FrameHeader::parse(&next).is_some_and(|n| n.same_stream(&h))
                || &next[..3] == b"TAG"
                || (like.is_some() && off == 0 && i == 0);
            if ok {
                r.seek(at);
                return Ok(Some(h));
            }
        }
        if n < buf.len() {
            return Ok(None);
        }
        off += n as u64 - 3;
    }
    Ok(None)
}

impl Demuxer for Mp3File {
    fn tracks(&self) -> &[Track] {
        &self.track
    }
    fn duration_us(&self) -> Option<i64> {
        let mut n = self.samples()?;
        if let Some((d, p)) = self.gapless {
            n = n.saturating_sub(d as u64 + p as u64);
        }
        Some(scale(
            n.min(1 << 40) as i64,
            1_000_000,
            self.first.rate as i64,
        ))
    }
    fn next(&mut self) -> Result<Option<Packet>> {
        if self.end.is_some_and(|e| self.r.pos() + 4 > e) {
            return Ok(None);
        }
        let Some(h) = sync(&mut self.r, Some(&self.first))? else {
            return Ok(None);
        };
        if self.end.is_some_and(|e| self.r.pos() >= e) {
            return Ok(None);
        }
        let mut data = vec![0; h.size];
        let n = self.r.read_some(&mut data)?;
        data.truncate(n);
        let per = self.first.samples as i64;
        let pts = scale(
            self.frame.min(1 << 32) as i64 * per,
            1_000_000,
            self.first.rate as i64,
        );
        self.frame += 1;
        let mut trim_end_us = 0;
        if let (Some(frames), Some((_, pad)), false) = (self.frames, self.gapless, self.seeked) {
            // what the padding leaves of the last frames (the decoder's
            // delay eats 529 samples of it)
            let end =
                frames * per as u64 - (pad as u64).saturating_sub(529).min(frames * per as u64);
            let over = (self.frame * per as u64).saturating_sub(end);
            trim_end_us = scale(
                over.min(per as u64) as i64,
                1_000_000,
                self.first.rate as i64,
            );
        }
        Ok(Some(Packet {
            track: 0,
            pts: Some(pts - self.track[0].delay_us),
            key: true,
            trim_end_us,
            data,
        }))
    }
    fn seek(&mut self, us: i64) -> Result<()> {
        let us = us.max(0) + self.track[0].delay_us - self.track[0].preroll_us;
        let per = self.first.samples as u64;
        let frame = scale(us.max(0), self.first.rate as i64, 1_000_000) as u64 / per;
        let total = self.samples().map_or(u64::MAX, |s| s / per);
        let frame = frame.min(total);
        self.seeked = frame > 0;
        self.frame = frame;
        if frame == 0 {
            self.r.seek(self.start);
            return Ok(());
        }
        let off = match (&self.toc, self.end, self.frames) {
            (Some(toc), Some(end), Some(frames)) => {
                let x = frame as f64 / frames as f64 * 100.0;
                let i = (x as usize).min(99);
                let a = toc[i] as f64;
                let b = toc.get(i + 1).map_or(256.0, |&b| b as f64);
                let p = (a + (b - a) * (x - i as f64)) / 256.0;
                (p.clamp(0.0, 1.0) * end.saturating_sub(self.start) as f64) as u64
            }
            (None, Some(end), Some(frames)) => {
                (frame as f64 / frames as f64 * end.saturating_sub(self.start) as f64) as u64
            }
            // constant bit rate; the padding slot makes frames uneven
            _ => (frame as f64 * self.first.exact_size()) as u64,
        };
        if off <= WALK {
            // near enough to count the frames, which is exact
            self.seeked = false;
            self.r.seek(self.start);
            for _ in 0..frame {
                let Some(h) = sync(&mut self.r, Some(&self.first))? else {
                    break;
                };
                self.r.skip(h.size as u64);
            }
            return Ok(());
        }
        self.r.seek(self.start + off);
        Ok(())
    }
}
