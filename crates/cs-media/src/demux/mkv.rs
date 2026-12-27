//! Matroska and WebM (RFC 9559).

use cs_mem::LeanSort;
use std::collections::VecDeque;

use super::{audio, Demuxer, Reader};
use crate::util::{scale, Bytes};
use crate::{Codec, Error, Kind, Packet, Pcm, Result, Track};

const SEGMENT: u32 = 0x1853_8067;
const SEEK_HEAD: u32 = 0x114D_9B74;
const INFO: u32 = 0x1549_A966;
const TRACKS: u32 = 0x1654_AE6B;
const CUES: u32 = 0x1C53_BB6B;
const CLUSTER: u32 = 0x1F43_B675;

/// Largest header element read into memory.
const MAX_HEADER: u64 = 16 << 20;
const MAX_TRACKS: usize = 32;

struct Lane {
    number: u64,
    /// Index into `Mkv::tracks`, if it is one we show.
    index: usize,
    /// Bytes that header-stripping compression took off every frame.
    strip: Vec<u8>,
    zlib: bool,
    /// Nanoseconds per frame, for laced blocks.
    frame_ns: u64,
}

pub(super) struct Mkv {
    r: Reader,
    tracks: Vec<Track>,
    lanes: Vec<Lane>,
    /// Nanoseconds per tick.
    tick: i64,
    duration_us: Option<i64>,
    segment: u64,
    first_cluster: u64,
    /// (time in ticks, cluster offset in the file)
    cues: Vec<(i64, u64)>,
    /// Where the cues are, until they are read.
    cues_at: Option<u64>,
    cluster_time: i64,
    /// After a seek: video before this time (in ticks) is skipped, as the
    /// key frame need not be the first in its cluster.
    video_from: i64,
    queue: VecDeque<Packet>,
}

/// An element header: id, size (`None`: unknown).
fn header(r: &mut Reader) -> Result<Option<(u32, Option<u64>)>> {
    let mut b = [0u8; 1];
    if r.read_some(&mut b)? == 0 {
        return Ok(None);
    }
    let n = b[0].leading_zeros() as usize;
    if n > 3 {
        return Err(Error::Invalid("EBML id"));
    }
    let mut id = b[0] as u32;
    for _ in 0..n {
        id = id << 8 | r.u8()? as u32;
    }
    let first = r.u8()?;
    let n = first.leading_zeros() as usize;
    if n > 7 {
        return Err(Error::Invalid("EBML size"));
    }
    let mut size = first as u64 & (0x7f >> n);
    let mut ones = size == (0x7f >> n);
    for _ in 0..n {
        let b = r.u8()?;
        ones &= b == 0xff;
        size = size << 8 | b as u64;
    }
    Ok(Some((id, (!ones).then_some(size))))
}

/// The same from memory: id and contents.
fn element<'a>(b: &mut Bytes<'a>) -> Result<(u32, &'a [u8])> {
    let first = b.u8()?;
    let n = first.leading_zeros() as usize;
    if n > 3 {
        return Err(Error::Invalid("EBML id"));
    }
    let mut id = first as u32;
    for _ in 0..n {
        id = id << 8 | b.u8()? as u32;
    }
    let size = vint(b)?;
    // a master element cut short keeps what is there
    let size = usize::try_from(size)
        .unwrap_or(usize::MAX)
        .min(b.data.len());
    Ok((id, b.take(size)?))
}

fn vint(b: &mut Bytes) -> Result<u64> {
    let first = b.u8()?;
    let n = first.leading_zeros() as usize;
    if n > 7 {
        return Err(Error::Invalid("EBML size"));
    }
    let mut v = first as u64 & (0x7f >> n);
    for _ in 0..n {
        v = v << 8 | b.u8()? as u64;
    }
    Ok(v)
}

fn uint(d: &[u8]) -> u64 {
    d.iter().take(8).fold(0, |v, &b| v << 8 | b as u64)
}

fn float(d: &[u8]) -> f64 {
    match d.len() {
        4 => f32::from_be_bytes([d[0], d[1], d[2], d[3]]) as f64,
        8 => f64::from_bits(uint(d)),
        _ => 0.0,
    }
}

fn each<'a>(d: &'a [u8], mut f: impl FnMut(u32, &'a [u8]) -> Result<()>) -> Result<()> {
    let mut b = Bytes::new(d);
    while !b.is_empty() {
        let (id, body) = element(&mut b)?;
        f(id, body)?;
    }
    Ok(())
}

impl Mkv {
    pub fn open(mut r: Reader) -> Result<Mkv> {
        let (_, size) = header(&mut r)?.ok_or(Error::Eof)?;
        r.skip(size.ok_or(Error::Invalid("EBML header"))?);
        let (id, _) = header(&mut r)?.ok_or(Error::Eof)?;
        if id != SEGMENT {
            return Err(Error::Invalid("Matroska without a segment"));
        }
        let mut m = Mkv {
            segment: r.pos(),
            r,
            tracks: Vec::new(),
            lanes: Vec::new(),
            tick: 1_000_000,
            duration_us: None,
            first_cluster: 0,
            cues: Vec::new(),
            cues_at: None,
            cluster_time: 0,
            video_from: i64::MIN,
            queue: VecDeque::new(),
        };
        let mut duration = None;
        let mut have_tracks = false;
        for _ in 0..10_000 {
            let at = m.r.pos();
            let Some((id, size)) = header(&mut m.r)? else {
                // (set-up data alone, as Media Source Extensions have it)
                m.first_cluster = at;
                break;
            };
            match (id, size) {
                (CLUSTER, _) => {
                    m.first_cluster = at;
                    break;
                }
                (INFO | TRACKS | SEEK_HEAD | CUES, Some(size)) if size <= MAX_HEADER => {
                    let d = m.r.read_vec(size as usize)?;
                    match id {
                        INFO => each(&d, |id, v| {
                            match id {
                                0x2A_D7B1 => m.tick = (uint(v).min(1 << 40) as i64).max(1),
                                0x4489 => duration = Some(float(v)),
                                _ => {}
                            }
                            Ok(())
                        })?,
                        TRACKS => {
                            have_tracks = true;
                            each(&d, |id, v| {
                                if id == 0xAE && m.lanes.len() < MAX_TRACKS {
                                    m.add_track(v)?;
                                }
                                Ok(())
                            })?;
                        }
                        SEEK_HEAD => {
                            let _ = m.seek_head(&d);
                        }
                        _ => {
                            let _ = m.read_cues(&d);
                        }
                    }
                }
                (_, Some(size)) => m.r.skip(size),
                (_, None) => return Err(Error::Invalid("Matroska element of unknown size")),
            }
        }
        if !have_tracks || m.first_cluster == 0 {
            return Err(Error::Invalid("Matroska without tracks or data"));
        }
        if m.tracks.is_empty() {
            return Err(Error::Invalid("no audio or video in the file"));
        }
        m.duration_us = duration
            .filter(|d| d.is_finite() && *d > 0.0)
            .map(|d| (d * m.tick as f64 / 1000.0).min(1e17) as i64);
        m.r.seek(m.first_cluster);
        Ok(m)
    }

    fn seek_head(&mut self, d: &[u8]) -> Result<()> {
        each(d, |id, v| {
            if id == 0x4DBB {
                let (mut what, mut at) = (0, None);
                each(v, |id, v| {
                    match id {
                        0x53AB => what = uint(v),
                        0x53AC => at = Some(uint(v)),
                        _ => {}
                    }
                    Ok(())
                })?;
                if what == CUES as u64 {
                    self.cues_at = at.map(|a| self.segment.saturating_add(a));
                }
            }
            Ok(())
        })
    }

    fn read_cues(&mut self, d: &[u8]) -> Result<()> {
        self.cues_at = None;
        let video = self
            .lanes
            .iter()
            .find(|l| matches!(self.tracks[l.index].kind, Kind::Video { .. }))
            .or(self.lanes.first())
            .map(|l| l.number);
        let mut cues = Vec::new();
        each(d, |id, v| {
            if id != 0xBB {
                return Ok(());
            }
            let mut time = 0;
            each(v, |id, v| {
                match id {
                    0xB3 => time = uint(v).min(1 << 60) as i64,
                    0xB7 => {
                        let (mut track, mut at) = (0, 0);
                        each(v, |id, v| {
                            match id {
                                0xF7 => track = uint(v),
                                0xF1 => at = uint(v),
                                _ => {}
                            }
                            Ok(())
                        })?;
                        if video.is_none_or(|n| n == track) {
                            cues.push((time, self.segment.saturating_add(at)));
                        }
                    }
                    _ => {}
                }
                Ok(())
            })
        })?;
        cues.lean_sort();
        self.cues = cues;
        Ok(())
    }

    fn add_track(&mut self, d: &[u8]) -> Result<()> {
        let (mut number, mut typ, mut codec, mut private) = (0, 0, "", &[][..]);
        let (mut delay, mut preroll, mut frame_ns) = (0u64, 0u64, 0);
        let (mut rate, mut channels, mut bits) = (8000.0, 1u64, 0);
        let (mut width, mut height) = (0u64, 0u64);
        let mut strip = Vec::new();
        let (mut zlib, mut protected, mut odd) = (false, false, false);
        each(d, |id, v| {
            match id {
                0xD7 => number = uint(v),
                0x83 => typ = uint(v),
                0x86 => codec = std::str::from_utf8(v).unwrap_or("").trim_end_matches('\0'),
                0x63A2 => private = v,
                0x56AA => delay = uint(v),
                0x56BB => preroll = uint(v),
                0x23E383 => frame_ns = uint(v),
                0xE1 => each(v, |id, v| {
                    match id {
                        0xB5 => rate = float(v),
                        0x9F => channels = uint(v),
                        0x6264 => bits = uint(v),
                        _ => {}
                    }
                    Ok(())
                })?,
                0xE0 => each(v, |id, v| {
                    match id {
                        0xB0 => width = uint(v),
                        0xBA => height = uint(v),
                        _ => {}
                    }
                    Ok(())
                })?,
                0x6D80 => each(v, |_, v| {
                    each(v, |id, v| {
                        match id {
                            0x5033 => protected |= uint(v) == 1,
                            0x5035 => protected = true,
                            0x5034 => {
                                let mut algo = 0;
                                each(v, |id, v| {
                                    match id {
                                        0x4254 => algo = uint(v),
                                        0x4255 => strip = v.to_vec(),
                                        _ => {}
                                    }
                                    Ok(())
                                })?;
                                zlib = algo == 0;
                                odd = !matches!(algo, 0 | 3);
                            }
                            _ => {}
                        }
                        Ok(())
                    })
                })?,
                _ => {}
            }
            Ok(())
        })?;
        let kind = match typ {
            1 => Kind::Video {
                width: width.min(1 << 16) as u32,
                height: height.min(1 << 16) as u32,
            },
            2 => audio(
                rate.clamp(0.0, 1e9) as u32,
                channels.min(u32::MAX as u64) as u32,
            )?,
            _ => return Ok(()), // subtitles and the like
        };
        let little = |bytes| Pcm::Int {
            bytes,
            big_endian: false,
        };
        let mut extra = private.to_vec();
        let codec = match codec {
            _ if protected => Codec::Other("copy-protected media".into()),
            _ if odd => Codec::Other("this track's compression".into()),
            "V_VP8" => Codec::Vp8,
            "V_VP9" => Codec::Vp9,
            "V_AV1" => Codec::Av1,
            "V_MPEG4/ISO/AVC" => Codec::Other("H.264".into()),
            "V_MPEGH/ISO/HEVC" => Codec::Other("H.265".into()),
            "A_OPUS" => Codec::Opus,
            "A_VORBIS" => Codec::Vorbis,
            "A_MPEG/L3" => Codec::Mp3,
            "A_FLAC" => {
                // the private data is the file's start: fLaC, a block header
                extra = private.get(8..).unwrap_or(&[]).to_vec();
                Codec::Flac
            }
            "A_PCM/INT/LIT" => match bits {
                8 => Codec::Pcm(Pcm::U8),
                16 | 24 | 32 => Codec::Pcm(little((bits / 8) as u8)),
                _ => Codec::Other("PCM".into()),
            },
            "A_PCM/FLOAT/IEEE" if bits == 32 => Codec::Pcm(Pcm::F32 { big_endian: false }),
            "A_PCM/FLOAT/IEEE" if bits == 64 => Codec::Pcm(Pcm::F64 { big_endian: false }),
            c if c.starts_with("A_AAC") => Codec::Other("AAC".into()),
            c => Codec::Other(c.chars().take(40).collect()),
        };
        self.lanes.push(Lane {
            number,
            index: self.tracks.len(),
            strip,
            zlib,
            frame_ns: frame_ns.min(1 << 40),
        });
        self.tracks.push(Track {
            kind,
            codec,
            extra,
            delay_us: (delay / 1000).min(10_000_000) as i64,
            preroll_us: (preroll / 1000).min(10_000_000) as i64,
        });
        Ok(())
    }

    /// Queue a block's frames.
    fn block(&mut self, d: &[u8], key: Option<bool>, padding_ns: i64) -> Result<()> {
        let mut b = Bytes::new(d);
        let number = vint(&mut b)?;
        let time = b.be16()? as i16 as i64;
        let flags = b.u8()?;
        let Some(lane) = self.lanes.iter().find(|l| l.number == number) else {
            return Ok(());
        };
        let count = if flags & 6 != 0 {
            b.u8()? as usize + 1
        } else {
            1
        };
        let mut sizes = Vec::with_capacity(count);
        match flags >> 1 & 3 {
            1 => {
                for _ in 1..count {
                    let mut n = 0;
                    loop {
                        let x = b.u8()? as usize;
                        n += x;
                        if x < 255 {
                            break;
                        }
                    }
                    sizes.push(n);
                }
            }
            3 => {
                let mut size = 0i64;
                for i in 1..count {
                    let before = b.data.len();
                    let v = vint(&mut b)? as i64;
                    let n = (before - b.data.len()) as u32;
                    size = if i == 1 {
                        v
                    } else {
                        // a difference, stored with a bias
                        size + v - ((1i64 << (7 * n - 1)) - 1)
                    };
                    sizes.push(usize::try_from(size).map_err(|_| Error::Invalid("EBML lacing"))?);
                }
            }
            2 => sizes = vec![b.data.len() / count; count - 1],
            _ => {}
        }
        let track = &self.tracks[lane.index];
        let audio = matches!(track.kind, Kind::Audio { .. });
        let ticks = self.cluster_time.saturating_add(time);
        if !audio && ticks < self.video_from {
            return Ok(());
        }
        let start = scale(ticks, self.tick, 1000);
        for i in 0..count {
            let raw = match sizes.get(i) {
                Some(&n) => b.take(n)?,
                None => std::mem::take(&mut b.data),
            };
            let data = if lane.zlib {
                cs_codec::zlib::decompress_limit(raw, crate::MAX_PACKET)
                    .map_err(|_| Error::Invalid("compressed frame"))?
            } else {
                [&lane.strip[..], raw].concat()
            };
            let pts = if i == 0 {
                Some(start)
            } else if lane.frame_ns > 0 {
                Some(start.saturating_add((lane.frame_ns.saturating_mul(i as u64) / 1000) as i64))
            } else {
                None
            };
            self.queue.push_back(Packet {
                track: lane.index,
                pts: pts.map(|p| p.saturating_sub(track.delay_us)),
                key: key.unwrap_or(flags & 0x80 != 0) || audio,
                trim_end_us: if i + 1 == count {
                    (padding_ns / 1000).clamp(0, 10_000_000)
                } else {
                    0
                },
                data,
            });
        }
        Ok(())
    }

    fn load_cues(&mut self) {
        let Some(at) = self.cues_at.take() else {
            return;
        };
        let back = self.r.pos();
        self.r.seek(at);
        if let Ok(Some((CUES, Some(size)))) = header(&mut self.r) {
            if size <= MAX_HEADER {
                if let Ok(d) = self.r.read_vec(size as usize) {
                    let _ = self.read_cues(&d);
                }
            }
        }
        self.r.seek(back);
    }

    /// The cluster at or before `ticks`, found by hopping from one to the
    /// next (files without cues).
    fn scan(&mut self, ticks: i64) -> Result<u64> {
        let mut best = self.first_cluster;
        self.r.seek(self.first_cluster);
        for _ in 0..1_000_000 {
            let at = self.r.pos();
            let Ok(Some((id, size))) = header(&mut self.r) else {
                break;
            };
            let body = self.r.pos();
            if id == CLUSTER {
                if let Ok(Some((0xE7, Some(n)))) = header(&mut self.r) {
                    if n <= 8 {
                        let t = uint(&self.r.read_vec(n as usize)?).min(1 << 60) as i64;
                        if t > ticks {
                            break;
                        }
                        best = at;
                    }
                }
                self.r.seek(body);
            }
            if let Some(n) = size {
                self.r.skip(n);
            }
        }
        Ok(best)
    }
}

impl Demuxer for Mkv {
    fn tracks(&self) -> &[Track] {
        &self.tracks
    }
    fn duration_us(&self) -> Option<i64> {
        self.duration_us
    }
    fn next(&mut self) -> Result<Option<Packet>> {
        loop {
            if let Some(p) = self.queue.pop_front() {
                return Ok(Some(p));
            }
            // clusters are entered, everything else is a leaf: that also
            // covers clusters of unknown size
            let Some((id, size)) = header(&mut self.r)? else {
                return Ok(None);
            };
            if id == CLUSTER || id == SEGMENT {
                continue;
            }
            let size = size.ok_or(Error::Invalid("Matroska element of unknown size"))?;
            match id {
                0xE7 if size <= 8 => {
                    self.cluster_time = uint(&self.r.read_vec(size as usize)?).min(1 << 60) as i64;
                }
                0xA3 | 0xA0 => {
                    if size > crate::MAX_PACKET as u64 {
                        return Err(Error::Invalid("Matroska block size"));
                    }
                    let d = self.r.read_vec(size as usize)?;
                    if id == 0xA3 {
                        self.block(&d, None, 0)?;
                    } else {
                        let (mut block, mut key, mut padding) = (&[][..], true, 0);
                        each(&d, |id, v| {
                            match id {
                                0xA1 => block = v,
                                0xFB => key = false,
                                0x75A2 if !v.is_empty() && v.len() <= 8 => {
                                    let shift = 64 - 8 * v.len() as u32;
                                    padding = ((uint(v) << shift) as i64) >> shift;
                                }
                                _ => {}
                            }
                            Ok(())
                        })?;
                        if !block.is_empty() {
                            self.block(block, Some(key), padding)?;
                        }
                    }
                }
                _ => self.r.skip(size),
            }
        }
    }
    fn seek(&mut self, us: i64) -> Result<()> {
        self.load_cues();
        self.queue.clear();
        let ticks = scale(us.max(0), 1000, self.tick);
        self.video_from = i64::MIN;
        let at = match self.cues.partition_point(|c| c.0 <= ticks) {
            0 if self.cues.is_empty() => self.scan(ticks)?,
            0 => self.first_cluster,
            i => {
                self.video_from = self.cues[i - 1].0;
                self.cues[i - 1].1
            }
        };
        self.r.seek(at);
        Ok(())
    }
}
