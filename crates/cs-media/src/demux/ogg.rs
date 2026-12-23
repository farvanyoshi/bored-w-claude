//! Ogg files (RFC 3533) with Opus, Vorbis or FLAC tracks. Video in Ogg
//! (Theora) is not supported; its packets are skipped.

use super::{audio, plain, Demuxer, Reader};
use crate::audio::{flac, opus, vorbis};
use crate::util::{scale, Bytes};
use crate::{Codec, Error, Packet, Result, Track};

struct Page {
    serial: u32,
    granule: i64,
    /// continued, first, last
    flags: u8,
    segments: Vec<u8>,
    body: Vec<u8>,
}

struct Stream {
    serial: u32,
    /// Granule units per second.
    rate: i64,
    /// The start of a packet that continues on the next page.
    partial: Vec<u8>,
    /// Waiting for a page that starts a packet (after a seek).
    skip_continued: bool,
    /// Granule at the end of the page before; `None` until known.
    last: Option<i64>,
}

pub(super) struct Ogg {
    r: Reader,
    tracks: Vec<Track>,
    streams: Vec<Stream>,
    /// First page after the headers.
    start: u64,
    queue: std::collections::VecDeque<Packet>,
    end_granule: Option<(usize, i64)>,
    /// Granule the file starts at (live streams don't start at 0).
    base: i64,
}

const MAX_STREAMS: usize = 16;

impl Ogg {
    pub fn open(mut r: Reader) -> Result<Ogg> {
        // the first page of every stream comes first
        let mut pending = Vec::new();
        let mut unsupported = None;
        let mut start = 0;
        loop {
            let Some(p) = next_page(&mut r)? else { break };
            if p.flags & 2 == 0 || pending.len() >= MAX_STREAMS {
                break;
            }
            start = r.pos();
            match first_packet(&p.body) {
                Ok(t) => pending.push((p.serial, t)),
                Err(e) => unsupported = Some(e),
            }
        }
        if pending.is_empty() {
            return Err(unsupported.unwrap_or(Error::Invalid("Ogg without streams")));
        }
        r.seek(start);
        let mut ogg = Ogg {
            r,
            tracks: Vec::new(),
            streams: Vec::new(),
            start,
            queue: Default::default(),
            end_granule: None,
            base: 0,
        };
        let mut need = Vec::new();
        for (serial, h) in pending {
            let rate = match h.track.kind {
                crate::Kind::Audio { rate, .. } => rate as i64,
                _ => 1,
            };
            ogg.tracks.push(h.track);
            need.push(h.more);
            ogg.streams.push(Stream {
                serial,
                rate,
                partial: Vec::new(),
                skip_continued: false,
                last: Some(0),
            });
        }
        // the remaining header packets, collected into `extra`
        let mut headers: Vec<Vec<Vec<u8>>> = vec![Vec::new(); need.len()];
        for _ in 0..4096 {
            if (0..need.len()).all(|i| headers[i].len() >= need[i]) {
                break;
            }
            if ogg.queue.is_empty() && !ogg.read_page()? {
                return Err(Error::Eof);
            }
            while let Some(p) = ogg.queue.pop_front() {
                if headers[p.track].len() < need[p.track] {
                    headers[p.track].push(p.data);
                }
            }
            ogg.start = ogg.r.pos();
        }
        for (i, h) in headers.into_iter().enumerate() {
            let t = &mut ogg.tracks[i];
            match t.codec {
                Codec::Vorbis => {
                    let first = std::mem::take(&mut t.extra);
                    let [_, setup] = &h[..] else {
                        return Err(Error::Invalid("Vorbis headers"));
                    };
                    t.extra = vorbis::pack_headers(&first, &h[0], setup);
                }
                Codec::Opus | Codec::Flac => {}
                _ => {}
            }
        }
        for s in &mut ogg.streams {
            s.last = Some(0);
            s.partial.clear();
        }
        ogg.find_base()?;
        ogg.find_end()?;
        ogg.r.seek(ogg.start);
        Ok(ogg)
    }

    /// A stream cut out of a longer one starts at a late granule.
    fn find_base(&mut self) -> Result<()> {
        self.r.seek(self.start);
        for _ in 0..64 {
            let Some(p) = next_page(&mut self.r)? else {
                return Ok(());
            };
            if self.streams[0].serial == p.serial && p.granule >= 0 {
                if p.granule > self.streams[0].rate * 10 {
                    self.base = p.granule;
                    self.streams[0].last = Some(p.granule);
                }
                return Ok(());
            }
        }
        Ok(())
    }

    fn find_end(&mut self) -> Result<()> {
        let Some(len) = self.r.size()? else {
            return Ok(());
        };
        let mut back = 65536u64;
        while back <= 4 << 20 {
            let from = len.saturating_sub(back).max(self.start);
            self.r.seek(from);
            let mut last = None;
            // a page cut short at the end of the file doesn't matter
            while let Ok(Some(p)) = next_page(&mut self.r) {
                if p.granule >= 0 {
                    if let Some(i) = self.streams.iter().position(|s| s.serial == p.serial) {
                        last = Some((i, p.granule));
                    }
                }
            }
            if last.is_some() || from == self.start {
                self.end_granule = last;
                return Ok(());
            }
            back *= 4;
        }
        Ok(())
    }

    /// Queue the packets of the next page; false at the end.
    fn read_page(&mut self) -> Result<bool> {
        let Some(p) = next_page(&mut self.r)? else {
            return Ok(false);
        };
        let Some(i) = self.streams.iter().position(|s| s.serial == p.serial) else {
            return Ok(true);
        };
        let base = if i == 0 { self.base } else { 0 };
        let s = &mut self.streams[i];
        if p.flags & 1 == 0 {
            s.partial.clear();
            s.skip_continued = false;
        }
        let mut at = 0;
        let mut first = true;
        for &seg in &p.segments {
            let seg = seg as usize;
            if !s.skip_continued {
                if s.partial.len() + seg > crate::MAX_PACKET {
                    return Err(Error::Invalid("Ogg packet size"));
                }
                s.partial.extend_from_slice(&p.body[at..at + seg]);
            }
            at += seg;
            if seg < 255 {
                if s.skip_continued {
                    s.skip_continued = false;
                    continue;
                }
                let pts = s.last.filter(|_| first).map(|g| {
                    scale(g.saturating_sub(base), 1_000_000, s.rate)
                        .saturating_sub(self.tracks[i].delay_us)
                });
                first = false;
                self.queue.push_back(Packet {
                    track: i,
                    pts,
                    key: true,
                    trim_end_us: 0,
                    data: std::mem::take(&mut s.partial),
                });
            }
        }
        if p.granule >= 0 {
            s.last = Some(p.granule);
        }
        Ok(true)
    }
}

struct First {
    track: Track,
    /// Header packets still to come.
    more: usize,
}

fn first_packet(d: &[u8]) -> Result<First> {
    if d.starts_with(b"OpusHead") {
        let h = opus::Head::parse(d)?;
        let mut track = plain(audio(48000, h.channels as u32)?, Codec::Opus);
        track.delay_us = scale(h.pre_skip as i64, 1_000_000, 48000);
        track.preroll_us = 80_000;
        track.extra = d.to_vec();
        Ok(First { track, more: 1 })
    } else if d.starts_with(b"\x01vorbis") {
        let mut b = Bytes::new(d.get(11..).unwrap_or(&[]));
        let channels = b.u8()? as u32;
        let rate = b.le32()?;
        let mut track = plain(audio(rate, channels)?, Codec::Vorbis);
        track.extra = d.to_vec();
        Ok(First { track, more: 2 })
    } else if d.starts_with(b"\x7fFLAC") && d.get(9..13) == Some(b"fLaC") {
        let more = u16::from_be_bytes([d[7], d[8]]) as usize;
        let info = d.get(17..51).ok_or(Error::Eof)?;
        let si = flac::StreamInfo::parse(info)?;
        let mut track = plain(audio(si.rate, si.channels)?, Codec::Flac);
        track.extra = info.to_vec();
        Ok(First {
            track,
            more: more.min(256),
        })
    } else if d.starts_with(b"\x80theora") {
        Err(Error::Unsupported("Theora".into()))
    } else if d.starts_with(b"Speex") {
        Err(Error::Unsupported("Speex".into()))
    } else {
        Err(Error::Unsupported("this Ogg stream".into()))
    }
}

/// The next page at or after the reader's position (damaged data is
/// skipped); `None` at the end of the file.
fn next_page(r: &mut Reader) -> Result<Option<Page>> {
    let mut window = [0u8; 4096];
    let mut skipped = 0;
    loop {
        let at = r.pos();
        let n = r.read_some(&mut window)?;
        let Some(i) = window[..n].windows(4).position(|w| w == b"OggS") else {
            skipped += n;
            if n < window.len() || skipped > 4 << 20 {
                return Ok(None);
            }
            r.seek(at + n as u64 - 3);
            continue;
        };
        let at = at + i as u64;
        r.seek(at);
        let mut h = [0u8; 27];
        if r.read_some(&mut h)? < h.len() {
            return Ok(None);
        }
        if h[4] != 0 {
            r.seek(at + 4);
            continue;
        }
        let mut segments = vec![0u8; h[26] as usize];
        if r.read_some(&mut segments)? < segments.len() {
            return Ok(None);
        }
        let size = segments.iter().map(|&s| s as usize).sum();
        let mut body = vec![0u8; size];
        if r.read_some(&mut body)? < size {
            return Ok(None);
        }
        let mut g = [0u8; 8];
        g.copy_from_slice(&h[6..14]);
        return Ok(Some(Page {
            serial: u32::from_le_bytes([h[14], h[15], h[16], h[17]]),
            granule: i64::from_le_bytes(g),
            flags: h[5],
            segments,
            body,
        }));
    }
}

impl Demuxer for Ogg {
    fn tracks(&self) -> &[Track] {
        &self.tracks
    }
    fn duration_us(&self) -> Option<i64> {
        let (i, g) = self.end_granule?;
        let base = if i == 0 { self.base } else { 0 };
        let us = scale(g.saturating_sub(base), 1_000_000, self.streams[i].rate);
        Some((us - self.tracks[i].delay_us).max(0))
    }
    fn next(&mut self) -> Result<Option<Packet>> {
        while self.queue.is_empty() {
            if !self.read_page()? {
                return Ok(None);
            }
        }
        Ok(self.queue.pop_front())
    }
    fn seek(&mut self, us: i64) -> Result<()> {
        let t = &self.tracks[0];
        let want = us.saturating_add(t.delay_us).saturating_sub(t.preroll_us);
        let target = scale(want.max(0), self.streams[0].rate, 1_000_000).saturating_add(self.base);
        self.queue.clear();
        for s in &mut self.streams {
            s.partial.clear();
            s.last = None;
            s.skip_continued = true;
        }
        let mut lo = self.start;
        // bisect for the last page that ends before the target
        if let (Some(len), true) = (self.r.size()?, target > self.base) {
            let mut hi = len;
            while hi > lo + 8192 {
                let mid = lo + (hi - lo) / 2;
                self.r.seek(mid);
                let mut before = false;
                while let Some(p) = next_page(&mut self.r)? {
                    if p.serial == self.streams[0].serial && p.granule >= 0 {
                        before = p.granule < target;
                        break;
                    }
                }
                if before {
                    lo = mid;
                } else {
                    hi = mid;
                }
            }
        }
        self.r.seek(lo);
        if lo == self.start {
            for (i, s) in self.streams.iter_mut().enumerate() {
                s.last = Some(if i == 0 { self.base } else { 0 });
                s.skip_continued = false;
            }
            return Ok(());
        }
        // start after a page whose granule is known, so that times are
        for _ in 0..4096 {
            let at = self.r.pos();
            let Some(p) = next_page(&mut self.r)? else {
                break;
            };
            if p.serial != self.streams[0].serial || p.granule < 0 {
                continue;
            }
            if self.streams[0].last.is_some() && p.granule >= target {
                self.r.seek(at);
                break;
            }
            self.streams[0].last = Some(p.granule);
        }
        Ok(())
    }
}
