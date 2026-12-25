//! # cs-video — video codecs written from scratch
//!
//! Decoders of VP8, VP9 and AV1 and an encoder of VP8. All of them have
//! 8-bit planar YUV [`Frame`]s. `cs-media` reads the files packets come
//! from. This is a crate of its own because its loops over pixels are made
//! to be fast, and all else about media to be small.
//!
//! Packets are hostile input: no `unsafe`, sizes are checked before
//! anything is allocated, and the work for a packet is bounded.
#![forbid(unsafe_code)]

pub mod av1;
mod edge;
mod mc;
pub mod vp8;
pub mod vp9;

use std::sync::Arc;

/// Why something could not be decoded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    /// Structurally invalid data, with a short reason.
    Invalid(&'static str),
    /// Valid, but uses something we do not implement.
    Unsupported(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Invalid(s) => write!(f, "invalid data: {s}"),
            Error::Unsupported(s) => write!(f, "unsupported: {s}"),
        }
    }
}

impl std::error::Error for Error {}

pub type Result<T> = std::result::Result<T, Error>;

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

impl Frame {
    /// A 4:2:0 picture for an encoder, out of RGBA pixels without regard to
    /// their alpha. The planes are filled up to whole blocks of 16 pixels.
    pub fn from_rgba(width: usize, height: usize, rgba: &[u8]) -> Frame {
        let (w, h) = (width.next_multiple_of(16), height.next_multiple_of(16));
        let mut planes = [
            Plane::new(w, h),
            Plane::new(w / 2, h / 2),
            Plane::new(w / 2, h / 2),
        ];
        if rgba.len() >= width * height * 4 && width * height > 0 {
            let row = |y: usize| &rgba[y.min(height - 1) * width * 4..][..width * 4];
            let at = |r: &[u8], x: usize| {
                let p = x.min(width - 1) * 4;
                [r[p] as i32, r[p + 1] as i32, r[p + 2] as i32]
            };
            for (y, out) in planes[0].data.chunks_exact_mut(w).enumerate() {
                let r = row(y);
                for (o, p) in out.iter_mut().zip(r.chunks_exact(4)) {
                    let y = 16829 * p[0] as i32 + 33039 * p[1] as i32 + 6416 * p[2] as i32;
                    *o = ((y + (16 << 16) + (1 << 15)) >> 16) as u8;
                }
                let last = out[width - 1];
                out[width..].fill(last);
            }
            let [_, u, v] = &mut planes;
            for y in 0..h / 2 {
                let (a, b) = (row(2 * y), row(2 * y + 1));
                for x in 0..w / 2 {
                    let four = [
                        at(a, 2 * x),
                        at(a, 2 * x + 1),
                        at(b, 2 * x),
                        at(b, 2 * x + 1),
                    ];
                    let [r, g, b] = [0, 1, 2].map(|c| four.iter().map(|p| p[c]).sum::<i32>());
                    let put = |v: i32| ((v + (128 << 18) + (1 << 17)) >> 18) as u8;
                    u.data[y * w / 2 + x] = put(-9714 * r - 19070 * g + 28784 * b);
                    v.data[y * w / 2 + x] = put(28784 * r - 24103 * g - 4681 * b);
                }
            }
        }
        Frame {
            width,
            height,
            planes,
            subsample: (true, true),
            ..Default::default()
        }
    }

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
