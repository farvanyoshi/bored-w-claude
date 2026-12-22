//! Audio decoders. All of them produce interleaved `f32` samples.

pub mod flac;
mod mdct;
pub mod mp3;
mod mp3_tables;
pub mod opus;
mod pcm;
pub mod vorbis;

use crate::util::scale;
use crate::{Codec, Error, Kind, Packet, Result, Track};

pub trait Decoder: Send {
    /// Decode one packet and append its samples to `out`. After an error
    /// the next packet may still decode.
    fn decode(&mut self, packet: &[u8], out: &mut Vec<f32>) -> Result<()>;
    /// Forget the past (after a seek).
    fn reset(&mut self);
}

/// The decoder for a track. Its sample rate and channels are the track's.
pub fn open(track: &Track) -> Result<Box<dyn Decoder>> {
    let Kind::Audio { rate, channels } = track.kind else {
        return Err(Error::Invalid("not an audio track"));
    };
    super::demux::audio(rate, channels)?;
    Ok(match &track.codec {
        Codec::Pcm(format) => Box::new(pcm::PcmDecoder {
            format: *format,
            channels: channels as usize,
        }),
        Codec::Flac => Box::new(flac::FlacDecoder::new(&track.extra, channels)?),
        Codec::Mp3 => Box::new(mp3::Mp3Decoder::new(channels)),
        Codec::Vorbis => Box::new(vorbis::VorbisDecoder::new(&track.extra, channels)?),
        Codec::Opus => Box::new(opus::OpusDecoder::new(&track.extra, channels)?),
        c => return Err(Error::Unsupported(c.name().into())),
    })
}

/// Turn `from`-channel frames into `to`-channel frames where they differ
/// (a file whose header and stream disagree).
fn remix(samples: &[f32], from: usize, to: usize, out: &mut Vec<f32>) {
    if from == to {
        out.extend_from_slice(samples);
        return;
    }
    for f in samples.chunks_exact(from) {
        for c in 0..to {
            out.push(if to == 1 {
                f.iter().sum::<f32>() / from as f32
            } else {
                f[c.min(from - 1)]
            });
        }
    }
}

/// Channels in the order Vorbis and Opus store them, put into the usual one
/// (left, right, centre, low, back, side).
fn reorder(pcm: &mut [f32], channels: usize) {
    let order: &[usize] = match channels {
        3 => &[0, 2, 1],
        5 => &[0, 2, 1, 3, 4],
        6 => &[0, 2, 1, 5, 3, 4],
        7 => &[0, 2, 1, 6, 5, 3, 4],
        8 => &[0, 2, 1, 7, 5, 6, 3, 4],
        _ => return,
    };
    for f in pcm.chunks_exact_mut(channels) {
        let mut t = [0f32; 8];
        for (t, &i) in t.iter_mut().zip(order) {
            *t = f[i];
        }
        f.copy_from_slice(&t[..channels]);
    }
}

/// A decoder that knows the time: it drops the samples a file has before
/// its start and after its end, and smooths over rounded packet times.
pub struct Stream {
    decoder: Box<dyn Decoder>,
    pub rate: u32,
    pub channels: usize,
    /// The frame that comes next.
    next: Option<i64>,
    end: Option<i64>,
}

impl Stream {
    /// `duration_us` is the length of the whole track, if known.
    pub fn new(track: &Track, duration_us: Option<i64>) -> Result<Stream> {
        let decoder = open(track)?;
        let Kind::Audio { rate, channels } = track.kind else {
            return Err(Error::Invalid("not an audio track"));
        };
        let mut s = Stream {
            decoder,
            rate,
            channels: channels as usize,
            next: None,
            end: None,
        };
        s.end = duration_us.map(|d| s.frames(d));
        Ok(s)
    }

    fn frames(&self, us: i64) -> i64 {
        scale(us, self.rate as i64, 1_000_000)
    }

    /// Continue at a new place.
    pub fn reset(&mut self) {
        self.decoder.reset();
        self.next = None;
    }

    /// Decode a packet, appending its samples to `out`. Returns the frame
    /// number (counted from the start of the file) of the first of them.
    pub fn decode(&mut self, p: &Packet, out: &mut Vec<f32>) -> Result<i64> {
        /// Times closer than this are the same, rounded.
        const JITTER_US: i64 = 40_000;
        let from = out.len();
        let result = self.decoder.decode(&p.data, out);
        let mut start = match (p.pts.map(|t| self.frames(t)), self.next) {
            (Some(t), Some(n)) if (t - n).abs() < self.frames(JITTER_US) => n,
            (Some(t), _) => t,
            (None, n) => n.unwrap_or(0),
        };
        let decoded = ((out.len() - from) / self.channels) as i64;
        self.next = Some(start.saturating_add(decoded));
        let mut keep = decoded - self.frames(p.trim_end_us).clamp(0, decoded);
        if let Some(end) = self.end {
            keep = keep.min(end.saturating_sub(start)).max(0);
        }
        out.truncate(from + keep as usize * self.channels);
        let before = (-start).clamp(0, keep);
        out.drain(from..from + before as usize * self.channels);
        start += before;
        result.map(|()| start)
    }
}
