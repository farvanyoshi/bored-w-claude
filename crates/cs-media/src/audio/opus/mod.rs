//! Opus (RFC 6716, RFC 7845): SILK for speech, CELT for everything else,
//! or both at once. Output is always 48 kHz.
//!
//! Written after libopus 1.4 (BSD-3-Clause, see README.md); the tables are
//! its own. Not implemented: recovering lost packets from the copies in
//! later ones, since files do not lose packets.

#![allow(clippy::precedence)] // reads like the specification

mod bands;
mod celt;
mod encode;
mod range;
mod silk;
mod tables;

use crate::util::Bytes;
use crate::{Error, Result};
use celt::{Celt, Shape};
use range::{Coder, Decoder as Range};
use silk::Silk;

pub use encode::OpusEncoder;

/// Longest packet, in samples per channel.
const MAX_SAMPLES: usize = 5760;
const FRAME_5MS: usize = 240;
const FRAME_2_5MS: usize = 120;

/// The set-up data: an `OpusHead`.
#[derive(Clone, Debug)]
pub struct Head {
    pub channels: u8,
    /// Samples to drop at the start.
    pub pre_skip: u16,
    gain_q8: i16,
    streams: usize,
    coupled: usize,
    /// For each output channel, the decoded channel it plays.
    mapping: Vec<u8>,
}

impl Head {
    pub fn parse(data: &[u8]) -> Result<Head> {
        let mut b = Bytes::new(data);
        if b.take(8)? != b"OpusHead" {
            return Err(Error::Invalid("not an OpusHead"));
        }
        if b.u8()? >> 4 != 0 {
            return Err(Error::Unsupported("Opus version".into()));
        }
        let channels = b.u8()?;
        let pre_skip = b.le16()?;
        b.skip(4)?;
        let gain_q8 = b.le16()? as i16;
        let family = b.u8()?;
        let bad = Err(Error::Invalid("Opus channels"));
        if channels == 0 || channels as u32 > crate::MAX_CHANNELS {
            return bad;
        }
        let (mut streams, mut coupled) = (1, channels as usize - 1);
        let mut mapping: Vec<u8> = (0..channels).collect();
        if family != 0 {
            streams = b.u8()? as usize;
            coupled = b.u8()? as usize;
            mapping = b.take(channels as usize)?.to_vec();
        }
        let decoded = streams + coupled;
        if streams == 0
            || coupled > streams
            || decoded > 16
            || mapping.iter().any(|&m| m != 255 && m as usize >= decoded)
        {
            return bad;
        }
        Ok(Head {
            channels,
            pre_skip,
            gain_q8,
            streams,
            coupled,
            mapping,
        })
    }
}

/// The `OpusHead` that says what an MP4 `dOps` box does.
pub fn head_from_dops(dops: &[u8]) -> Result<Vec<u8>> {
    let mut b = Bytes::new(dops);
    b.skip(1)?;
    let channels = b.u8()?;
    let pre_skip = b.be16()?;
    let rate = b.be32()?;
    let gain = b.be16()?;
    let mut head = b"OpusHead\x01".to_vec();
    head.push(channels);
    head.extend(pre_skip.to_le_bytes());
    head.extend(rate.to_le_bytes());
    head.extend(gain.to_le_bytes());
    head.extend_from_slice(&dops[10.min(dops.len())..]);
    Ok(head)
}

/// The samples (per channel, at 48 kHz) in a packet, for finding out times.
pub fn duration(packet: &[u8]) -> usize {
    let Some(&toc) = packet.first() else { return 0 };
    let count = match toc & 3 {
        0 => 1,
        1 | 2 => 2,
        _ => packet.get(1).map_or(0, |c| c & 63) as usize,
    };
    (count * frame_size(toc)).min(MAX_SAMPLES)
}

fn frame_size(toc: u8) -> usize {
    let size = (toc >> 3 & 3) as usize;
    if toc & 0x80 != 0 {
        120 << size
    } else if toc & 0x60 == 0x60 {
        480 << (size & 1)
    } else {
        [480, 960, 1920, 2880][size]
    }
}

/// Split a packet into frames. With `delimited` it is followed by others:
/// returns what comes after it.
fn split(packet: &[u8], delimited: bool) -> Result<(Vec<&[u8]>, &[u8])> {
    let mut b = Bytes::new(packet);
    let toc = b.u8()?;
    let size = |b: &mut Bytes| -> Result<usize> {
        let n = b.u8()? as usize;
        Ok(if n < 252 { n } else { n + 4 * b.u8()? as usize })
    };
    let mut padding = 0;
    let mut sizes = Vec::new();
    let mut even = false;
    let count = match toc & 3 {
        0 => 1,
        1 => {
            even = true;
            2
        }
        2 => {
            sizes.push(size(&mut b)?);
            2
        }
        _ => {
            let c = b.u8()?;
            let count = (c & 63) as usize;
            if count == 0 || count * frame_size(toc) > MAX_SAMPLES {
                return Err(Error::Invalid("Opus frame count"));
            }
            if c & 0x40 != 0 {
                loop {
                    let p = b.u8()? as usize;
                    padding += p.min(254);
                    if p != 255 {
                        break;
                    }
                }
            }
            even = c & 0x80 == 0;
            if !even {
                for _ in 1..count {
                    sizes.push(size(&mut b)?);
                }
            }
            count
        }
    };
    let bad = Error::Invalid("Opus frame sizes");
    if delimited {
        let last = size(&mut b)?;
        sizes.resize(count, last);
    }
    let rest = b.data;
    let data = &rest[..rest.len().checked_sub(padding).ok_or(bad.clone())?];
    if !delimited {
        if even {
            if data.len() % count != 0 {
                return Err(bad);
            }
            sizes = vec![data.len() / count; count];
        } else {
            let used: usize = sizes.iter().sum();
            sizes.push(data.len().checked_sub(used).ok_or(bad.clone())?);
        }
    }
    if sizes.iter().any(|&s| s > 1275) || sizes.iter().sum::<usize>() > data.len() {
        return Err(bad);
    }
    let mut left = data;
    let frames = sizes
        .iter()
        .map(|&s| {
            let (frame, after) = left.split_at(s);
            left = after;
            frame
        })
        .collect();
    let after = &rest[data.len() - left.len()..];
    Ok((frames, &after[padding.min(after.len())..]))
}

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Silk,
    Hybrid,
    Celt,
}

/// One mono or stereo stream.
struct Stream {
    channels: usize,
    silk: Silk,
    celt: Celt,
    mode: Option<Mode>,
    /// The last frame ended with a CELT copy of what followed.
    redundancy: bool,
    end: usize,
    coded: usize,
    speech: Vec<i16>,
}

impl Stream {
    fn new(channels: usize) -> Stream {
        Stream {
            channels,
            silk: Silk::new(channels),
            celt: Celt::new(channels),
            mode: None,
            redundancy: false,
            end: 21,
            coded: channels,
            speech: Vec::new(),
        }
    }

    fn shape(&self, start: usize) -> Shape {
        Shape {
            start,
            end: self.end,
            channels: self.coded,
        }
    }

    /// Make sound up for a missing frame of at most 20 ms.
    fn conceal(&mut self, pcm: &mut [f32]) {
        let mode = if self.redundancy {
            Some(Mode::Celt)
        } else {
            self.mode
        };
        pcm.fill(0.0);
        let start = match mode {
            None => return,
            Some(Mode::Celt) => 0,
            Some(_) => 17,
        };
        if mode != Some(Mode::Silk) {
            let shape = self.shape(start);
            self.celt.conceal(shape, pcm);
        }
        if mode != Some(Mode::Celt) {
            self.speech.clear();
            self.speech.resize(pcm.len(), 0);
            self.silk.conceal(&mut self.speech);
            for (p, s) in pcm.iter_mut().zip(&self.speech) {
                *p += *s as f32 / 32768.0;
            }
        }
    }

    fn decode_frame(&mut self, toc: u8, data: &[u8], pcm: &mut [f32]) -> Result<()> {
        let ch = self.channels;
        let samples = pcm.len() / ch;
        if data.len() <= 1 {
            // Silence is not sent at all.
            for pcm in pcm.chunks_mut(960 * ch) {
                self.conceal(pcm);
            }
            return Ok(());
        }
        let (mode, bandwidth) = if toc & 0x80 != 0 {
            (Mode::Celt, [0, 2, 3, 4][(toc >> 5 & 3) as usize])
        } else if toc & 0x60 == 0x60 {
            (Mode::Hybrid, 3 + (toc >> 4 & 1))
        } else {
            (Mode::Silk, toc >> 5 & 3)
        };
        let coded = 1 + (toc >> 2 & 1) as usize;
        let celt_before = self.mode == Some(Mode::Celt);
        let mut transition = self.mode.is_some()
            && match mode {
                Mode::Celt => !celt_before && !self.redundancy,
                _ => celt_before,
            };
        let mut bridge = vec![0.0; FRAME_5MS.min(samples) * ch];
        if transition && mode == Mode::Celt {
            self.conceal(&mut bridge);
        }

        let mut dec = Range::new(data);
        if mode != Mode::Celt {
            if celt_before {
                self.silk = Silk::new(ch);
            }
            let khz = match (mode, bandwidth) {
                (Mode::Silk, 0) => 8,
                (Mode::Silk, 1) => 12,
                _ => 16,
            };
            self.speech.clear();
            self.speech.resize(pcm.len(), 0);
            self.silk
                .decode(&mut dec, khz, samples / 48, coded, &mut self.speech);
        }

        // The frame may end with 5 ms of CELT that bridges a mode change.
        let hybrid = mode == Mode::Hybrid;
        let mut extra: Option<(&[u8], bool)> = None;
        if mode != Mode::Celt
            && dec.tell() + 17 + 20 * hybrid as i32 <= 8 * data.len() as i32
            && (!hybrid || dec.bit_logp(false, 12))
        {
            let to_silk = dec.bit_logp(false, 1);
            let bytes = if hybrid {
                dec.uint(0, 256) as usize + 2
            } else {
                data.len() - (dec.tell() as usize).div_ceil(8)
            };
            if let Some(left) = data.len().checked_sub(bytes) {
                if left * 8 >= dec.tell() as usize {
                    dec.cut(bytes);
                    extra = Some((&data[left..], to_silk));
                }
            }
        }
        if extra.is_some() {
            transition = false;
        }
        if transition && mode != Mode::Celt {
            self.conceal(&mut bridge);
        }

        self.end = [13, 17, 17, 19, 21][bandwidth as usize];
        self.coded = coded;
        let full = self.shape(0);
        let mut redundant = vec![0.0; if extra.is_some() { FRAME_5MS * ch } else { 0 }];
        let mut result = Ok(());
        if let Some((data, true)) = extra {
            result = self
                .celt
                .decode(&mut Range::new(data), full, &mut redundant);
        }
        pcm.fill(0.0);
        if mode != Mode::Silk {
            if self.mode.is_some() && self.mode != Some(mode) && !self.redundancy {
                self.celt.reset();
            }
            let shape = self.shape(if hybrid { 17 } else { 0 });
            result = result.and(self.celt.decode(&mut dec, shape, pcm));
        } else if self.mode == Some(Mode::Hybrid)
            && !(self.redundancy && matches!(extra, Some((_, true))))
        {
            // Let the upper band fade out.
            let mut silence = Range::new(&[0xff, 0xff]);
            let _ = self
                .celt
                .decode(&mut silence, full, &mut pcm[..FRAME_2_5MS * ch]);
        }
        if mode != Mode::Celt {
            for (p, s) in pcm.iter_mut().zip(&self.speech) {
                *p += *s as f32 / 32768.0;
            }
        }
        let half = FRAME_2_5MS * ch;
        match extra {
            Some((data, false)) => {
                self.celt.reset();
                result = result.and(
                    self.celt
                        .decode(&mut Range::new(data), full, &mut redundant),
                );
                let at = pcm.len() - half;
                fade(&mut pcm[at..], &redundant[half..], ch, true);
            }
            Some((_, true)) if self.mode != Some(Mode::Silk) || self.redundancy => {
                pcm[..half].copy_from_slice(&redundant[..half]);
                fade(&mut pcm[half..2 * half], &redundant[half..], ch, false);
            }
            _ => {}
        }
        if transition {
            if samples >= FRAME_5MS {
                pcm[..half].copy_from_slice(&bridge[..half]);
                fade(&mut pcm[half..2 * half], &bridge[half..], ch, false);
            } else {
                fade(&mut pcm[..half], &bridge, ch, false);
            }
        }
        self.mode = Some(mode);
        self.redundancy = matches!(extra, Some((_, false)));
        result
    }
}

/// Fade 2.5 ms of `pcm` to (`out`) or from `other`.
fn fade(pcm: &mut [f32], other: &[f32], channels: usize, out: bool) {
    for (i, (p, o)) in pcm
        .chunks_exact_mut(channels)
        .zip(other.chunks_exact(channels))
        .enumerate()
    {
        let w = tables::WINDOW[i] * tables::WINDOW[i];
        let w = if out { 1.0 - w } else { w };
        for (p, o) in p.iter_mut().zip(o) {
            *p = w * *p + (1.0 - w) * o;
        }
    }
}

pub struct OpusDecoder {
    head: Head,
    channels: usize,
    streams: Vec<Stream>,
    gain: f32,
}

impl OpusDecoder {
    pub fn new(extra: &[u8], channels: u32) -> Result<OpusDecoder> {
        let head = Head::parse(extra)?;
        let mut d = OpusDecoder {
            channels: channels as usize,
            streams: Vec::new(),
            gain: 10f32.powf(head.gain_q8 as f32 / 256.0 / 20.0),
            head,
        };
        d.streams = d.new_streams();
        Ok(d)
    }

    fn new_streams(&self) -> Vec<Stream> {
        (0..self.head.streams)
            .map(|i| Stream::new(1 + (i < self.head.coupled) as usize))
            .collect()
    }
}

impl super::Decoder for OpusDecoder {
    fn decode(&mut self, packet: &[u8], out: &mut Vec<f32>) -> Result<()> {
        let n = duration(packet);
        if n == 0 {
            return Err(Error::Invalid("Opus packet"));
        }
        let decoded = self.head.streams + self.head.coupled;
        let mut planes = vec![0.0f32; decoded * n];
        let mut rest = packet;
        let mut at = 0;
        let mut result = Ok(());
        let mut pcm = Vec::new();
        for (i, s) in self.streams.iter_mut().enumerate() {
            let &toc = rest.first().ok_or(Error::Eof)?;
            let (frames, after) = split(rest, i + 1 < self.head.streams)?;
            rest = after;
            let size = frame_size(toc);
            if frames.len() * size != n {
                return Err(Error::Invalid("Opus stream lengths differ"));
            }
            pcm.clear();
            pcm.resize(n * s.channels, 0.0);
            for (frame, pcm) in frames.iter().zip(pcm.chunks_exact_mut(size * s.channels)) {
                result = result.and(s.decode_frame(toc, frame, pcm));
            }
            for c in 0..s.channels {
                let from = pcm[c..].iter().step_by(s.channels);
                for (p, x) in planes[at * n..(at + 1) * n].iter_mut().zip(from) {
                    *p = x * self.gain;
                }
                at += 1;
            }
        }
        let channels = self.head.channels as usize;
        let mut mixed = Vec::with_capacity(n * channels);
        for i in 0..n {
            for &m in &self.head.mapping {
                mixed.push(planes.get(m as usize * n + i).copied().unwrap_or(0.0));
            }
        }
        super::reorder(&mut mixed, channels);
        super::remix(&mixed, channels, self.channels, out);
        result
    }

    fn reset(&mut self) {
        self.streams = self.new_streams();
    }
}
