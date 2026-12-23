//! RIFF/WAVE files.

use super::{audio, plain, Demuxer, Reader};
use crate::util::{scale, Bytes};
use crate::{Codec, Error, Packet, Pcm, Result, Track};

pub(super) struct Wav {
    r: Reader,
    track: [Track; 1],
    start: u64,
    end: u64,
    /// Bytes per sample of all channels.
    align: u64,
    rate: u32,
    known: bool,
}

impl Wav {
    pub fn open(mut r: Reader) -> Result<Wav> {
        r.seek(12);
        let mut format = None;
        for _ in 0..1000 {
            let mut h = [0u8; 8];
            r.read_exact(&mut h)?;
            let size = u32::from_le_bytes([h[4], h[5], h[6], h[7]]) as u64;
            match &h[..4] {
                b"fmt " => {
                    let d = r.read_vec(size.min(64) as usize)?;
                    format = Some(parse_format(&d)?);
                    r.skip(size - size.min(64) + (size & 1));
                }
                b"data" => {
                    let (track, align, rate) = format.ok_or(Error::Invalid("WAV without fmt"))?;
                    let start = r.pos();
                    let file = r.size()?;
                    // a size of 0 or the maximum: written while recording
                    let open = size == 0 || size == u32::MAX as u64;
                    let mut end = if open { u64::MAX } else { start + size };
                    if let Some(len) = file {
                        end = end.min(len.max(start));
                    }
                    return Ok(Wav {
                        r,
                        track: [track],
                        start,
                        end,
                        align,
                        rate,
                        known: end != u64::MAX,
                    });
                }
                _ => r.skip(size + (size & 1)),
            }
        }
        Err(Error::Invalid("WAV without data"))
    }
}

fn parse_format(d: &[u8]) -> Result<(Track, u64, u32)> {
    let mut b = Bytes::new(d);
    let mut tag = b.le16()?;
    let channels = b.le16()? as u32;
    let rate = b.le32()?;
    let _ = b.le32()?;
    let align = b.le16()? as u64;
    let bits = b.le16()?;
    if tag == 0xfffe {
        // WAVE_FORMAT_EXTENSIBLE: the real tag starts the sub-format GUID
        let mut x = Bytes::new(d.get(24..).unwrap_or(&[]));
        tag = x.le16()?;
    }
    let pcm = match (tag, bits) {
        (1, 8) => Pcm::U8,
        (1, 16 | 24 | 32) => Pcm::Int {
            bytes: (bits / 8) as u8,
            big_endian: false,
        },
        (3, 32) => Pcm::F32 { big_endian: false },
        (3, 64) => Pcm::F64 { big_endian: false },
        (6, 8) => Pcm::ALaw,
        (7, 8) => Pcm::MuLaw,
        _ => return Err(Error::Unsupported(format!("WAV format {tag}, {bits} bits"))),
    };
    let kind = audio(rate, channels)?;
    if align != channels as u64 * (bits as u64 / 8) {
        return Err(Error::Invalid("WAV block size"));
    }
    Ok((plain(kind, Codec::Pcm(pcm)), align, rate))
}

impl Demuxer for Wav {
    fn tracks(&self) -> &[Track] {
        &self.track
    }
    fn duration_us(&self) -> Option<i64> {
        self.known.then(|| {
            scale(
                ((self.end - self.start) / self.align) as i64,
                1_000_000,
                self.rate as i64,
            )
        })
    }
    fn next(&mut self) -> Result<Option<Packet>> {
        let left = self.end.saturating_sub(self.r.pos());
        let want = (self.align * 2048).min(left / self.align * self.align) as usize;
        if want == 0 {
            return Ok(None);
        }
        let sample = (self.r.pos() - self.start) / self.align;
        let mut data = vec![0; want];
        let n = self.r.read_some(&mut data)?;
        data.truncate(n - n % self.align as usize);
        if data.is_empty() {
            return Ok(None);
        }
        Ok(Some(Packet {
            track: 0,
            pts: Some(scale(sample as i64, 1_000_000, self.rate as i64)),
            key: true,
            trim_end_us: 0,
            data,
        }))
    }
    fn seek(&mut self, us: i64) -> Result<()> {
        let sample = scale(us.max(0), self.rate as i64, 1_000_000) as u64;
        let at = self.start.saturating_add(sample.saturating_mul(self.align));
        self.r.seek(at.min(self.end));
        Ok(())
    }
}
