//! Native FLAC files.

use super::{audio, plain, Demuxer, Reader};
use crate::audio::flac::{frame_header, StreamInfo};
use crate::util::scale;
use crate::{Codec, Error, Packet, Result, Track};

pub(super) struct FlacFile {
    r: Reader,
    track: [Track; 1],
    info: StreamInfo,
    /// Where the first frame starts.
    start: u64,
    /// (sample, byte offset from `start`)
    seek_table: Vec<(u64, u64)>,
    /// A frame's bytes, read ahead up to the next frame's header.
    pending: Vec<u8>,
    ended: bool,
}

/// Longest metadata block we read rather than skip.
const MAX_META: u32 = 1 << 20;

impl FlacFile {
    pub fn open(mut r: Reader) -> Result<FlacFile> {
        r.seek(4);
        let mut info = None;
        let mut extra = Vec::new();
        let mut seek_table = Vec::new();
        loop {
            let mut h = [0u8; 4];
            r.read_exact(&mut h)?;
            let size = u32::from_be_bytes([0, h[1], h[2], h[3]]);
            match h[0] & 0x7f {
                0 => {
                    extra = r.read_vec(size.min(64) as usize)?;
                    info = Some(StreamInfo::parse(&extra)?);
                }
                3 if size <= MAX_META => {
                    for p in r.read_vec(size as usize)?.chunks_exact(18) {
                        let n = |i: usize| {
                            let mut b = [0u8; 8];
                            b.copy_from_slice(&p[i..i + 8]);
                            u64::from_be_bytes(b)
                        };
                        if n(0) != u64::MAX {
                            seek_table.push((n(0), n(8)));
                        }
                    }
                }
                _ => r.skip(size as u64),
            }
            if h[0] & 0x80 != 0 {
                break;
            }
        }
        let info = info.ok_or(Error::Invalid("FLAC without STREAMINFO"))?;
        let mut track = plain(audio(info.rate, info.channels)?, Codec::Flac);
        track.extra = extra;
        Ok(FlacFile {
            start: r.pos(),
            r,
            track: [track],
            info,
            seek_table,
            pending: Vec::new(),
            ended: false,
        })
    }

    /// Read more into `pending`; false at the end of the file.
    fn more(&mut self) -> Result<bool> {
        if self.ended {
            return Ok(false);
        }
        if self.pending.len() > crate::MAX_PACKET {
            return Err(Error::Invalid("FLAC frame size"));
        }
        let at = self.pending.len();
        self.pending.resize(at + 16384, 0);
        let n = self.r.read_some(&mut self.pending[at..]);
        self.pending.truncate(at + *n.as_ref().unwrap_or(&0));
        self.ended = n? == 0;
        Ok(!self.ended)
    }

    /// The offset of the next frame header at or after `from`.
    fn find_frame(&mut self, from: usize) -> Result<Option<usize>> {
        let mut i = from;
        loop {
            while i + 16 <= self.pending.len() || (self.ended && i + 6 <= self.pending.len()) {
                if self.pending[i] == 0xff
                    && self.pending[i + 1] & 0xfe == 0xf8
                    && frame_header(&self.pending[i..], &self.info).is_ok()
                {
                    return Ok(Some(i));
                }
                i += 1;
            }
            if !self.more()? {
                return Ok(None);
            }
        }
    }
}

impl Demuxer for FlacFile {
    fn tracks(&self) -> &[Track] {
        &self.track
    }
    fn duration_us(&self) -> Option<i64> {
        (self.info.samples > 0)
            .then(|| scale(self.info.samples as i64, 1_000_000, self.info.rate as i64))
    }
    fn next(&mut self) -> Result<Option<Packet>> {
        let Some(at) = self.find_frame(0)? else {
            return Ok(None);
        };
        self.pending.drain(..at);
        let head = frame_header(&self.pending, &self.info)?;
        // the frame ends where the next one starts, or at the end; a header
        // can also turn up by chance, so its frame number has to fit
        let mut from = self.info.min_frame.max(head.size + 2);
        let end = loop {
            match self.find_frame(from)? {
                None => break self.pending.len(),
                Some(e) => {
                    let next = frame_header(&self.pending[e..], &self.info)?;
                    if next.sample == head.sample + head.block as u64 {
                        break e;
                    }
                    from = e + 1;
                }
            }
        };
        let rest = self.pending.split_off(end);
        let data = std::mem::replace(&mut self.pending, rest);
        Ok(Some(Packet {
            track: 0,
            pts: Some(scale(
                head.sample.min(1 << 40) as i64,
                1_000_000,
                self.info.rate as i64,
            )),
            key: true,
            trim_end_us: 0,
            data,
        }))
    }
    fn seek(&mut self, us: i64) -> Result<()> {
        let target = scale(us.max(0), self.info.rate as i64, 1_000_000) as u64;
        let (mut lo, mut lo_sample) = (0u64, 0u64);
        let mut hi = self.r.size()?.map(|l| l.saturating_sub(self.start));
        for &(s, off) in &self.seek_table {
            if s <= target && s >= lo_sample {
                (lo, lo_sample) = (off, s);
            } else if s > target {
                hi = Some(hi.map_or(off, |h| h.min(off)));
            }
        }
        // narrow it down by bisection
        if let Some(mut hi) = hi {
            while hi > lo + 65536 {
                let mid = lo + (hi - lo) / 2;
                self.jump(mid);
                let found = match self.find_frame(0)? {
                    Some(i) => frame_header(&self.pending[i..], &self.info)
                        .ok()
                        .map(|h| h.sample),
                    None => None,
                };
                match found {
                    Some(s) if s <= target => lo = mid,
                    _ => hi = mid,
                }
            }
        }
        self.jump(lo);
        // drop whole frames before the target
        loop {
            let Some(at) = self.find_frame(0)? else {
                return Ok(());
            };
            self.pending.drain(..at);
            let h = frame_header(&self.pending, &self.info)?;
            if h.sample + h.block as u64 > target {
                return Ok(());
            }
            self.next()?;
        }
    }
}

impl FlacFile {
    fn jump(&mut self, off: u64) {
        self.pending.clear();
        self.ended = false;
        self.r.seek(self.start.saturating_add(off));
    }
}
