//! MP4 and QuickTime files (ISO/IEC 14496-12), whole or fragmented.

use cs_mem::LeanSort;
use std::collections::VecDeque;

use super::{audio, Demuxer, Reader};
use crate::audio::opus;
use crate::util::{scale, BitsMsb, Bytes};
use crate::{Codec, Error, Kind, Packet, Pcm, Result, Track};

/// Largest `moov` or `moof` read into memory.
const MAX_HEADER: u64 = 64 << 20;
/// Most samples of one track kept in the index (a day at 60 per second).
const MAX_SAMPLES: usize = 6_000_000;
const MAX_TRACKS: usize = 32;

#[derive(Clone, Copy)]
struct Sample {
    offset: u64,
    size: u32,
    key: bool,
    /// Decode and presentation time in the track's units.
    dts: i64,
    pts: i64,
}

struct Lane {
    id: u32,
    scale: i64,
    samples: Vec<Sample>,
    next: usize,
    /// Presentation time (media units) shown at 0, from the edit list.
    shift: i64,
    /// Defaults for fragments: duration, size, flags.
    trex: [u32; 3],
    /// Decode time where the next fragment without a `tfdt` starts.
    frag_dts: i64,
    /// PCM: several samples are read as one packet.
    pcm: bool,
}

pub(super) struct Mp4 {
    r: Reader,
    tracks: Vec<Track>,
    lanes: Vec<Lane>,
    duration_us: Option<i64>,
    fragmented: bool,
    /// Where the next top-level box starts (fragmented files).
    at: u64,
    first_moof: u64,
    /// (time in µs, offset of the `moof`), from `sidx` or as they are read.
    index: Vec<(i64, u64)>,
    queue: VecDeque<Packet>,
}

/// A box header at the reader: type, and the offsets of body and end.
fn top_box(r: &mut Reader) -> Result<Option<([u8; 4], u64, u64)>> {
    let at = r.pos();
    let mut h = [0u8; 8];
    if r.read_some(&mut h)? < 8 {
        return Ok(None);
    }
    let kind = [h[4], h[5], h[6], h[7]];
    let mut size = u32::from_be_bytes([h[0], h[1], h[2], h[3]]) as u64;
    if size == 1 {
        let mut h = [0u8; 8];
        r.read_exact(&mut h)?;
        size = u64::from_be_bytes(h);
    } else if size == 0 {
        size = r.size()?.unwrap_or(u64::MAX).saturating_sub(at);
    }
    let body = r.pos();
    let end = at.saturating_add(size);
    if end < body {
        return Err(Error::Invalid("MP4 box size"));
    }
    Ok(Some((kind, body, end)))
}

/// Calls `f` with every box in `d`. A box that says it is longer than what
/// is left gets what is left.
fn each<'a>(d: &'a [u8], mut f: impl FnMut(&[u8; 4], &'a [u8]) -> Result<()>) -> Result<()> {
    let mut b = Bytes::new(d);
    while b.data.len() >= 8 {
        let size = b.be32()? as u64;
        let mut kind = [0u8; 4];
        kind.copy_from_slice(b.take(4)?);
        let body = match size {
            0 => b.data.len() as u64,
            1 => b
                .be64()?
                .checked_sub(16)
                .ok_or(Error::Invalid("MP4 box size"))?,
            n => n.checked_sub(8).ok_or(Error::Invalid("MP4 box size"))?,
        };
        let n = usize::try_from(body)
            .unwrap_or(usize::MAX)
            .min(b.data.len());
        f(&kind, b.take(n)?)?;
    }
    Ok(())
}

fn find<'a>(d: &'a [u8], want: &[u8; 4]) -> Option<&'a [u8]> {
    let mut found = None;
    let _ = each(d, |k, v| {
        if k == want && found.is_none() {
            found = Some(v);
        }
        Ok(())
    });
    found
}

/// A full box's version, flags and contents.
fn full(d: &[u8]) -> Result<(u8, u32, Bytes<'_>)> {
    let mut b = Bytes::new(d);
    let v = b.be32()?;
    Ok(((v >> 24) as u8, v & 0xff_ffff, b))
}

fn time(b: &mut Bytes, version: u8) -> Result<i64> {
    Ok(if version == 1 {
        b.be64()?.min(1 << 60) as i64
    } else {
        b.be32()? as i64
    })
}

impl Mp4 {
    pub fn open(mut r: Reader) -> Result<Mp4> {
        let mut moov = None;
        let mut sidx = Vec::new();
        let mut first_moof = None;
        let mut end_of_moov = 0;
        for _ in 0..10_000 {
            let at = r.pos();
            let Some((kind, body, end)) = top_box(&mut r)? else {
                break;
            };
            match &kind {
                b"moov" => {
                    if end - body > MAX_HEADER {
                        return Err(Error::Invalid("MP4 index size"));
                    }
                    moov = Some(r.read_vec((end - body) as usize)?);
                    end_of_moov = end;
                }
                b"sidx" if end - body <= MAX_HEADER => {
                    let d = r.read_vec((end - body) as usize)?;
                    sidx.push((end, d));
                }
                b"moof" => first_moof = first_moof.or(Some(at)),
                _ => {}
            }
            if moov.is_some() && (first_moof.is_some() || find_mvex(&moov).is_none()) {
                break;
            }
            r.seek(end);
        }
        let moov = moov.ok_or(Error::Invalid("MP4 without an index"))?;
        let mut m = Mp4 {
            r,
            tracks: Vec::new(),
            lanes: Vec::new(),
            duration_us: None,
            fragmented: false,
            at: first_moof.unwrap_or(end_of_moov),
            first_moof: first_moof.unwrap_or(end_of_moov),
            index: Vec::new(),
            queue: VecDeque::new(),
        };
        let mut movie_scale = 1000;
        each(&moov, |k, v| {
            match k {
                b"mvhd" => {
                    let (ver, _, mut b) = full(v)?;
                    b.skip(if ver == 1 { 16 } else { 8 })?;
                    movie_scale = b.be32()?.max(1) as i64;
                    let d = time(&mut b, ver)?;
                    if d > 0 && d < 0xffff_ffff {
                        m.duration_us = Some(scale(d, 1_000_000, movie_scale));
                    }
                }
                b"mvex" => {
                    m.fragmented = true;
                    if let Some(v) = find(v, b"mehd") {
                        let (ver, _, mut b) = full(v)?;
                        let d = time(&mut b, ver)?;
                        if d > 0 {
                            m.duration_us = Some(scale(d, 1_000_000, movie_scale));
                        }
                    }
                }
                _ => {}
            }
            Ok(())
        })?;
        each(&moov, |k, v| {
            if k == b"trak" && m.lanes.len() < MAX_TRACKS {
                m.add_track(v, movie_scale)?;
            }
            Ok(())
        })?;
        if let Some(mvex) = find(&moov, b"mvex") {
            each(mvex, |k, v| {
                if k == b"trex" {
                    let (_, _, mut b) = full(v)?;
                    let id = b.be32()?;
                    b.skip(4)?;
                    let d = [b.be32()?, b.be32()?, b.be32()?];
                    if let Some(l) = m.lanes.iter_mut().find(|l| l.id == id) {
                        l.trex = d;
                    }
                }
                Ok(())
            })?;
        }
        if m.tracks.is_empty() {
            return Err(Error::Invalid("no audio or video in the file"));
        }
        if m.fragmented {
            for (end, d) in sidx {
                let _ = m.read_sidx(&d, end);
            }
        }
        Ok(m)
    }

    fn read_sidx(&mut self, d: &[u8], end: u64) -> Result<()> {
        let (ver, _, mut b) = full(d)?;
        b.skip(4)?;
        let units = b.be32()?.max(1) as i64;
        let (mut t, first) = if ver == 0 {
            (b.be32()? as i64, b.be32()? as u64)
        } else {
            (b.be64()?.min(1 << 60) as i64, b.be64()?)
        };
        let mut at = end.saturating_add(first);
        let n = b.be32()? & 0xffff;
        for _ in 0..n {
            let size = b.be32()?;
            let dur = b.be32()?;
            b.skip(4)?;
            if size & 0x8000_0000 == 0 {
                self.index.push((scale(t, 1_000_000, units), at));
            }
            at = at.saturating_add((size & 0x7fff_ffff) as u64);
            t = t.saturating_add(dur as i64);
        }
        if self.duration_us.is_none() {
            self.duration_us = Some(scale(t, 1_000_000, units));
        }
        self.index.lean_sort();
        Ok(())
    }

    fn add_track(&mut self, d: &[u8], movie_scale: i64) -> Result<()> {
        let mdia = find(d, b"mdia").ok_or(Error::Invalid("MP4 track"))?;
        let hdlr = find(mdia, b"hdlr").ok_or(Error::Invalid("MP4 track"))?;
        let video = match hdlr.get(8..12) {
            Some(b"vide") => true,
            Some(b"soun") => false,
            _ => return Ok(()),
        };
        let (ver, _, mut b) = full(find(d, b"tkhd").ok_or(Error::Invalid("MP4 track"))?)?;
        b.skip(if ver == 1 { 16 } else { 8 })?;
        let id = b.be32()?;
        let (ver, _, mut b) = full(find(mdia, b"mdhd").ok_or(Error::Invalid("MP4 track"))?)?;
        b.skip(if ver == 1 { 16 } else { 8 })?;
        let units = b.be32()?.max(1) as i64;
        let stbl = find(mdia, b"minf")
            .and_then(|m| find(m, b"stbl"))
            .ok_or(Error::Invalid("MP4 track"))?;
        let stsd = find(stbl, b"stsd").ok_or(Error::Invalid("MP4 track"))?;
        let Some(mut track) = sample_entry(stsd.get(8..).unwrap_or(&[]), video)? else {
            return Ok(());
        };
        let mut shift = 0;
        if let Some(elst) = find(d, b"edts").and_then(|e| find(e, b"elst")) {
            // leading empty edits delay the track, the first real one says
            // where in the media it starts
            let (ver, _, mut b) = full(elst)?;
            let n = b.be32()?.min(16);
            for _ in 0..n {
                let dur = time(&mut b, ver)?;
                let at = if ver == 1 {
                    b.be64()? as i64
                } else {
                    b.be32()? as i32 as i64
                };
                b.skip(4)?;
                if at < 0 {
                    shift -= scale(dur, units, movie_scale);
                } else {
                    shift += at.min(1 << 60);
                    break;
                }
            }
        }
        let pcm = matches!(track.codec, Codec::Pcm(_));
        let samples = sample_table(stbl)?;
        if !video && shift > 0 {
            // the edit skips the encoder's delay
            if track.codec == Codec::Opus || track.codec == Codec::Mp3 {
                track.delay_us = 0;
            }
        }
        self.lanes.push(Lane {
            id,
            scale: units,
            samples,
            next: 0,
            shift,
            trex: [0; 3],
            frag_dts: 0,
            pcm,
        });
        self.tracks.push(track);
        Ok(())
    }

    /// Read boxes up to and including the next `moof`; false at the end.
    fn next_fragment(&mut self) -> Result<bool> {
        for _ in 0..100_000 {
            self.r.seek(self.at);
            let Some((kind, body, end)) = top_box(&mut self.r)? else {
                return Ok(false);
            };
            let start = self.at;
            self.at = end;
            if &kind == b"moof" {
                if end - body > MAX_HEADER {
                    return Err(Error::Invalid("MP4 fragment size"));
                }
                let d = self.r.read_vec((end - body) as usize)?;
                self.fragment(&d, start)?;
                let t = self.lanes.iter().filter_map(|l| {
                    let s = l.samples.first()?;
                    Some(scale(s.pts - l.shift, 1_000_000, l.scale))
                });
                if let Some(t) = t.min() {
                    if self.index.last().is_none_or(|l| l.0 < t) {
                        self.index.push((t, start));
                    }
                }
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn fragment(&mut self, d: &[u8], moof: u64) -> Result<()> {
        for l in &mut self.lanes {
            l.samples.clear();
            l.next = 0;
        }
        let mut data_end = moof;
        each(d, |k, v| {
            if k != b"traf" {
                return Ok(());
            }
            let (_, flags, mut b) = full(find(v, b"tfhd").ok_or(Error::Invalid("MP4 fragment"))?)?;
            let id = b.be32()?;
            let Some(l) = self.lanes.iter_mut().find(|l| l.id == id) else {
                return Ok(());
            };
            let mut base = moof;
            if flags & 1 != 0 {
                base = b.be64()?;
            } else if flags & 0x20000 == 0 {
                base = data_end;
            }
            if flags & 2 != 0 {
                b.skip(4)?;
            }
            let mut def = l.trex;
            for (bit, d) in [8, 16, 32].iter().zip(def.iter_mut()) {
                if flags & bit != 0 {
                    *d = b.be32()?;
                }
            }
            if let Some(t) = find(v, b"tfdt") {
                let (ver, _, mut b) = full(t)?;
                l.frag_dts = time(&mut b, ver)?;
            }
            let mut offset = base;
            each(v, |k, v| {
                if k != b"trun" {
                    return Ok(());
                }
                let (ver, flags, mut b) = full(v)?;
                let n = b.be32()? as usize;
                if flags & 1 != 0 {
                    let o = b.be32()? as i32 as i64;
                    offset = base.saturating_add_signed(o);
                }
                let first = (flags & 4 != 0).then(|| b.be32()).transpose()?;
                let fields = (flags >> 8 & 15).count_ones() as usize;
                // entries of no bytes could claim any number of samples
                let most = if fields == 0 {
                    65536
                } else {
                    b.data.len() / (4 * fields)
                };
                if n > most || l.samples.len() + n > MAX_SAMPLES {
                    return Err(Error::Invalid("MP4 fragment samples"));
                }
                for i in 0..n {
                    let mut field = |bit: u32, def: u32| {
                        if flags & bit != 0 {
                            b.be32()
                        } else {
                            Ok(def)
                        }
                    };
                    let dur = field(0x100, def[0])?;
                    let size = field(0x200, def[1])?;
                    let mut fl = field(0x400, def[2])?;
                    if let (0, Some(f)) = (i, first) {
                        fl = f;
                    }
                    let cts = field(0x800, 0)?;
                    let cts = if ver == 0 {
                        cts as i64
                    } else {
                        cts as i32 as i64
                    };
                    l.samples.push(Sample {
                        offset,
                        size,
                        key: fl & 0x10000 == 0,
                        dts: l.frag_dts,
                        pts: l.frag_dts.saturating_add(cts),
                    });
                    offset = offset.saturating_add(size as u64);
                    l.frag_dts = l.frag_dts.saturating_add(dur as i64);
                }
                data_end = offset;
                Ok(())
            })
        })
    }
}

fn find_mvex(moov: &Option<Vec<u8>>) -> Option<&[u8]> {
    moov.as_deref().and_then(|m| find(m, b"mvex"))
}

/// The first sample description, as a track.
fn sample_entry(d: &[u8], video: bool) -> Result<Option<Track>> {
    let mut entry = None;
    each(d, |k, v| {
        if entry.is_none() {
            entry = Some((*k, v));
        }
        Ok(())
    })?;
    let Some((kind, v)) = entry else {
        return Ok(None);
    };
    let mut b = Bytes::new(v);
    b.skip(8)?;
    let mut extra = Vec::new();
    let mut delay_us = 0;
    let mut preroll_us = 0;
    let (kind, codec) = if video {
        b.skip(16)?;
        let width = b.be16()? as u32;
        let height = b.be16()? as u32;
        let codec = match &kind {
            b"vp08" => Codec::Vp8,
            b"vp09" => Codec::Vp9,
            b"av01" => Codec::Av1,
            b"avc1" | b"avc2" | b"avc3" | b"avc4" => Codec::Other("H.264".into()),
            b"hvc1" | b"hev1" | b"dvh1" | b"dvhe" => Codec::Other("H.265".into()),
            b"encv" => Codec::Other("copy-protected video".into()),
            k => Codec::Other(String::from_utf8_lossy(k).into_owned()),
        };
        if codec == Codec::Av1 {
            b.skip(50)?;
            extra = find(b.data, b"av1C").unwrap_or(&[]).to_vec();
        }
        (Kind::Video { width, height }, codec)
    } else {
        let version = b.be16()?;
        b.skip(6)?;
        let mut channels = b.be16()? as u32;
        let bits = b.be16()?;
        b.skip(4)?;
        let mut rate = b.be32()? >> 16;
        match version {
            1 => b.skip(16)?,
            2 => {
                b.skip(4)?;
                rate = f64::from_bits(b.be64()?).clamp(0.0, 1e9) as u32;
                channels = b.be32()?;
                b.skip(20)?;
            }
            _ => {}
        }
        let boxes = b.data;
        let int = |big_endian| match bits {
            8 => Pcm::I8,
            24 => Pcm::Int {
                bytes: 3,
                big_endian,
            },
            32 => Pcm::Int {
                bytes: 4,
                big_endian,
            },
            _ => Pcm::Int {
                bytes: 2,
                big_endian,
            },
        };
        let codec = match &kind {
            b"Opus" => {
                let dops = find(boxes, b"dOps").ok_or(Error::Invalid("MP4 Opus header"))?;
                extra = opus::head_from_dops(dops)?;
                let h = opus::Head::parse(&extra)?;
                channels = h.channels as u32;
                rate = 48000;
                delay_us = scale(h.pre_skip as i64, 1_000_000, 48000);
                preroll_us = 80_000;
                Codec::Opus
            }
            b"fLaC" => {
                let d = find(boxes, b"dfLa").ok_or(Error::Invalid("MP4 FLAC header"))?;
                extra = d.get(8..42).ok_or(Error::Eof)?.to_vec();
                Codec::Flac
            }
            b".mp3" => Codec::Mp3,
            b"mp4a" => {
                let esds = find(boxes, b"esds")
                    .or_else(|| find(boxes, b"wave").and_then(|w| find(w, b"esds")));
                match esds.and_then(object_type) {
                    Some((0x69 | 0x6b, _)) => Codec::Mp3,
                    Some((0xdd, setup)) => {
                        extra = setup.to_vec();
                        Codec::Vorbis
                    }
                    Some((0xa9..=0xac, _)) => Codec::Other("DTS".into()),
                    _ => Codec::Other("AAC".into()),
                }
            }
            b"sowt" => Codec::Pcm(int(false)),
            b"twos" => Codec::Pcm(int(true)),
            b"in24" => Codec::Pcm(Pcm::Int {
                bytes: 3,
                big_endian: true,
            }),
            b"in32" => Codec::Pcm(Pcm::Int {
                bytes: 4,
                big_endian: true,
            }),
            b"fl32" => Codec::Pcm(Pcm::F32 { big_endian: true }),
            b"raw " => Codec::Pcm(Pcm::U8),
            b"ulaw" => Codec::Pcm(Pcm::MuLaw),
            b"alaw" => Codec::Pcm(Pcm::ALaw),
            b"ipcm" | b"fpcm" => {
                let c = find(boxes, b"pcmC").unwrap_or(&[]);
                let little = c.get(4).is_some_and(|f| f & 1 != 0);
                let size = c.get(5).copied().unwrap_or(0);
                match (&kind, size) {
                    (b"fpcm", 32) => Codec::Pcm(Pcm::F32 {
                        big_endian: !little,
                    }),
                    (b"fpcm", 64) => Codec::Pcm(Pcm::F64 {
                        big_endian: !little,
                    }),
                    (b"ipcm", 16 | 24 | 32) => Codec::Pcm(Pcm::Int {
                        bytes: size / 8,
                        big_endian: !little,
                    }),
                    _ => Codec::Other("PCM".into()),
                }
            }
            b"ac-3" | b"ec-3" => Codec::Other("Dolby audio".into()),
            b"enca" => Codec::Other("copy-protected audio".into()),
            k => Codec::Other(String::from_utf8_lossy(k).into_owned()),
        };
        if !codec.is_supported() {
            // its header may hold nonsense, nobody will use it
            rate = rate.clamp(1, crate::MAX_RATE);
            channels = channels.clamp(1, crate::MAX_CHANNELS);
        }
        (audio(rate, channels)?, codec)
    };
    Ok(Some(Track {
        kind,
        codec,
        extra,
        delay_us,
        preroll_us,
    }))
}

/// The object type and set-up data in an `esds` box.
fn object_type(d: &[u8]) -> Option<(u8, &[u8])> {
    fn descriptor<'a>(b: &mut Bytes<'a>) -> Option<(u8, &'a [u8])> {
        let tag = b.u8().ok()?;
        let mut size = 0usize;
        for _ in 0..4 {
            let x = b.u8().ok()?;
            size = size << 7 | (x & 0x7f) as usize;
            if x & 0x80 == 0 {
                break;
            }
        }
        let n = size.min(b.data.len());
        Some((tag, b.take(n).ok()?))
    }
    let mut b = Bytes::new(d.get(4..)?);
    let (3, es) = descriptor(&mut b)? else {
        return None;
    };
    let mut b = Bytes::new(es);
    b.skip(2).ok()?;
    let mut flags = BitsMsb::new(b.take(1).ok()?);
    if flags.flag() {
        b.skip(2).ok()?;
    }
    if flags.flag() {
        let n = b.u8().ok()? as usize;
        b.skip(n).ok()?;
    }
    if flags.flag() {
        b.skip(2).ok()?;
    }
    let (4, config) = descriptor(&mut b)? else {
        return None;
    };
    let object = *config.first()?;
    let setup = descriptor(&mut Bytes::new(config.get(13..)?))
        .filter(|(t, _)| *t == 5)
        .map_or(&[][..], |(_, d)| d);
    Some((object, setup))
}

/// Expand `stts`, `ctts`, `stsz`, `stsc`, `stco`/`co64` and `stss`.
fn sample_table(d: &[u8]) -> Result<Vec<Sample>> {
    let table = |k| find(d, k).map(full).transpose();
    let Some((_, _, mut sizes)) = table(b"stsz")? else {
        return Ok(Vec::new()); // a fragmented file
    };
    let fixed = sizes.be32()?;
    let n = sizes.be32()? as usize;
    if n > MAX_SAMPLES || (fixed == 0 && n > sizes.data.len() / 4) {
        return Err(Error::Invalid("MP4 sample count"));
    }
    if n == 0 {
        return Ok(Vec::new());
    }
    let (chunks, wide) = match (table(b"stco")?, table(b"co64")?) {
        (Some((_, _, b)), _) => (b, false),
        (_, Some((_, _, b))) => (b, true),
        _ => return Err(Error::Invalid("MP4 chunk offsets")),
    };
    let mut chunks = chunks;
    chunks.skip(4)?;
    let width = if wide { 8 } else { 4 };
    let mut chunks = chunks.data.chunks_exact(width);
    let runs = |b: Option<(u8, u32, Bytes)>| -> Result<Vec<[u32; 2]>> {
        let Some((_, _, mut b)) = b else {
            return Ok(Vec::new());
        };
        b.skip(4)?;
        let mut v = Vec::new();
        while b.data.len() >= 8 {
            v.push([b.be32()?, b.be32()?]);
        }
        Ok(v)
    };
    let ctts_signed = find(d, b"ctts").is_some_and(|c| c.first() == Some(&1));
    let stts = runs(table(b"stts")?)?;
    let ctts = runs(table(b"ctts")?)?;
    let keys = match table(b"stss")? {
        Some((_, _, mut b)) => {
            b.skip(4)?;
            let mut v = Vec::new();
            while b.data.len() >= 4 {
                v.push(b.be32()?);
            }
            Some(v)
        }
        None => None,
    };
    let mut stsc = Vec::new();
    if let Some((_, _, mut b)) = table(b"stsc")? {
        b.skip(4)?;
        while b.data.len() >= 12 {
            stsc.push((b.be32()?, b.be32()?));
            b.skip(4)?;
        }
    }
    let mut out: Vec<Sample> = Vec::new();
    let (mut time_run, mut time_left) = (0, stts.first().map_or(0, |r| r[0]));
    let (mut cts_run, mut cts_left) = (0, ctts.first().map_or(0, |r| r[0]));
    let mut dts = 0i64;
    let mut chunk = 0u32;
    let mut run = 0;
    let mut key_at = 0;
    while out.len() < n {
        let Some(c) = chunks.next() else {
            break;
        };
        chunk += 1;
        while stsc.get(run + 1).is_some_and(|r| r.0 <= chunk) {
            run += 1;
        }
        let per = stsc.get(run).map_or(1, |r| r.1);
        let mut offset = c.iter().fold(0u64, |v, &b| v << 8 | b as u64);
        for _ in 0..per {
            if out.len() == n {
                break;
            }
            let size = if fixed != 0 { fixed } else { sizes.be32()? };
            while time_left == 0 && time_run + 1 < stts.len() {
                time_run += 1;
                time_left = stts[time_run][0];
            }
            while cts_left == 0 && cts_run + 1 < ctts.len() {
                cts_run += 1;
                cts_left = ctts[cts_run][0];
            }
            let cts = if cts_left > 0 {
                let c = ctts[cts_run][1];
                if ctts_signed {
                    c as i32 as i64
                } else {
                    c as i64
                }
            } else {
                0
            };
            let number = out.len() as u32 + 1;
            let key = match &keys {
                None => true,
                Some(k) => {
                    while k.get(key_at).is_some_and(|&x| x < number) {
                        key_at += 1;
                    }
                    k.get(key_at) == Some(&number)
                }
            };
            out.push(Sample {
                offset,
                size,
                key,
                dts,
                pts: dts.saturating_add(cts),
            });
            offset = offset.saturating_add(size as u64);
            dts = dts.saturating_add(stts.get(time_run).map_or(0, |r| r[1]) as i64);
            time_left = time_left.saturating_sub(1);
            cts_left = cts_left.saturating_sub(1);
        }
    }
    Ok(out)
}

impl Demuxer for Mp4 {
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
            // the earliest sample of all tracks; tracks we can't play don't
            // hold the others up
            let next = (0..self.lanes.len())
                .filter(|&i| self.tracks[i].codec.is_supported())
                .filter_map(|i| {
                    let l = &self.lanes[i];
                    let s = l.samples.get(l.next)?;
                    Some((scale(s.dts, 1_000_000, l.scale), i))
                })
                .min();
            let Some((_, i)) = next else {
                if self.fragmented && self.next_fragment()? {
                    continue;
                }
                return Ok(None);
            };
            let l = &mut self.lanes[i];
            let s = l.samples[l.next];
            l.next += 1;
            let mut size = s.size as usize;
            if l.pcm {
                while let Some(n) = l.samples.get(l.next) {
                    if n.offset != s.offset + size as u64 || size + n.size as usize > 16384 {
                        break;
                    }
                    size += n.size as usize;
                    l.next += 1;
                }
            }
            if size > crate::MAX_PACKET {
                return Err(Error::Invalid("MP4 sample size"));
            }
            self.r.seek(s.offset);
            let data = self.r.read_vec(size)?;
            let us = scale(s.pts.saturating_sub(l.shift), 1_000_000, l.scale);
            self.queue.push_back(Packet {
                track: i,
                pts: Some(us.saturating_sub(self.tracks[i].delay_us)),
                key: s.key,
                trim_end_us: 0,
                data,
            });
        }
    }
    fn seek(&mut self, us: i64) -> Result<()> {
        self.queue.clear();
        if self.fragmented {
            let i = self.index.partition_point(|e| e.0 <= us);
            self.at = if i == 0 {
                self.first_moof
            } else {
                self.index[i - 1].1
            };
            // walk on from there: what lies past the index is unknown
            loop {
                let at = self.at;
                for l in &mut self.lanes {
                    l.samples.clear();
                    l.next = 0;
                }
                if !self.next_fragment()? {
                    self.at = self.index.last().map_or(self.first_moof, |e| e.1);
                    break;
                }
                let next = self.at;
                let later = |t: i64| t > us;
                let end = self.lanes.iter().filter_map(|l| {
                    let s = l.samples.last()?;
                    Some(scale(s.pts - l.shift, 1_000_000, l.scale))
                });
                if end.max().is_none_or(later) || next == at {
                    self.at = at;
                    break;
                }
            }
            for l in &mut self.lanes {
                l.samples.clear();
                l.next = 0;
            }
            return Ok(());
        }
        // the key frame before the target decides where the others start
        let mut us = us.max(0);
        for (l, t) in self.lanes.iter_mut().zip(&self.tracks) {
            if !matches!(t.kind, Kind::Video { .. }) || !t.codec.is_supported() {
                continue;
            }
            let want = scale(us, l.scale, 1_000_000).saturating_add(l.shift);
            let mut i = l.samples.partition_point(|s| s.dts <= want);
            i = i.saturating_sub(1);
            while i > 0 && !(l.samples[i].key && l.samples[i].pts <= want) {
                i -= 1;
            }
            l.next = i;
            if let Some(s) = l.samples.get(i) {
                us = us.min(scale(s.pts - l.shift, 1_000_000, l.scale)).max(0);
            }
        }
        for (l, t) in self.lanes.iter_mut().zip(&self.tracks) {
            if matches!(t.kind, Kind::Audio { .. }) {
                let us = us + t.delay_us - t.preroll_us;
                let want = scale(us, l.scale, 1_000_000).saturating_add(l.shift);
                l.next = l
                    .samples
                    .partition_point(|s| s.pts <= want)
                    .saturating_sub(1);
            }
        }
        Ok(())
    }
}
