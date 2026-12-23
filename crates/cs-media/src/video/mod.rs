//! Video decoders. All of them produce 8-bit planar YUV [`Frame`]s.

mod edge;
mod mc;
pub mod vp8;
pub mod vp9;

use crate::{Codec, Error, Kind, Result, Track};
use std::sync::Arc;

/// Pictures larger than this (in either direction) are refused.
pub const MAX_SIDE: u32 = 8192;
/// Pictures with more pixels than this (a little over 4K) are refused.
pub const MAX_PIXELS: u64 = 4096 * 2304;

/// One plane of a picture.
#[derive(Clone, Debug, Default)]
pub struct Plane {
    pub data: Vec<u8>,
    pub stride: usize,
    pub width: usize,
    pub height: usize,
}

impl Plane {
    fn new(width: usize, height: usize) -> Plane {
        Plane {
            data: vec![0; width * height],
            stride: width,
            width,
            height,
        }
    }
}

/// How YUV maps to RGB.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Matrix {
    #[default]
    Bt601,
    Bt709,
    Bt2020,
    /// Not YUV at all: green, blue, red.
    Rgb,
}

/// A decoded picture. The planes can be larger than the picture.
#[derive(Clone, Debug, Default)]
pub struct Frame {
    pub width: usize,
    pub height: usize,
    pub planes: [Plane; 3],
    /// Whether the chroma planes are half as wide, and half as high.
    pub subsample: (bool, bool),
    pub matrix: Matrix,
    /// Black is 0 and white is 255, instead of 16 and 235.
    pub full_range: bool,
}

pub trait Decoder: Send {
    /// Decode one packet and append the pictures to show to `out`.
    fn decode(&mut self, packet: &[u8], out: &mut Vec<Arc<Frame>>) -> Result<()>;
    /// Forget the past (after a seek).
    fn reset(&mut self);
}

/// The decoder for a track.
pub fn open(track: &Track) -> Result<Box<dyn Decoder>> {
    if !matches!(track.kind, Kind::Video { .. }) {
        return Err(Error::Invalid("not a video track"));
    }
    for_codec(track.codec.clone())
}

pub fn for_codec(codec: Codec) -> Result<Box<dyn Decoder>> {
    Ok(match codec {
        Codec::Vp8 => Box::new(vp8::Vp8Decoder::default()),
        Codec::Vp9 => Box::new(vp9::Vp9Decoder::default()),
        c => return Err(Error::Unsupported(c.name().into())),
    })
}

impl Frame {
    /// The picture alone, as tightly packed planes one after the other.
    pub fn packed(&self) -> Vec<u8> {
        let mut out = Vec::new();
        for (i, p) in self.planes.iter().enumerate() {
            let (w, h) = self.plane_size(i);
            for row in p.data.chunks_exact(p.stride).take(h) {
                out.extend_from_slice(&row[..w]);
            }
        }
        out
    }

    /// The part of plane `i` that belongs to the picture.
    pub fn plane_size(&self, i: usize) -> (usize, usize) {
        let half = |v: usize, sub: bool| if i > 0 && sub { v.div_ceil(2) } else { v };
        (
            half(self.width, self.subsample.0),
            half(self.height, self.subsample.1),
        )
    }
}

fn check_size(width: u32, height: u32) -> Result<()> {
    if width == 0 || height == 0 {
        return Err(Error::Invalid("empty picture"));
    }
    if width > MAX_SIDE || height > MAX_SIDE || width as u64 * height as u64 > MAX_PIXELS {
        return Err(Error::Unsupported("picture size".into()));
    }
    Ok(())
}
