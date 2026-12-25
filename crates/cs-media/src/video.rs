//! The video decoders and what they produce, from `cs-video`.

use crate::{Codec, Error, Kind, Result, Track};
pub use cs_video::{av1, vp8, vp9, Decoder, Frame, Matrix, Plane, MAX_PIXELS, MAX_SIDE};

impl From<cs_video::Error> for Error {
    fn from(e: cs_video::Error) -> Error {
        match e {
            cs_video::Error::Invalid(s) => Error::Invalid(s),
            cs_video::Error::Unsupported(s) => Error::Unsupported(s),
        }
    }
}

/// The decoder for a track.
pub fn open(track: &Track) -> Result<Box<dyn Decoder>> {
    if !matches!(track.kind, Kind::Video { .. }) {
        return Err(Error::Invalid("not a video track"));
    }
    match track.codec {
        Codec::Av1 => Ok(Box::new(av1::Av1Decoder::new(&track.extra)?)),
        _ => for_codec(track.codec.clone()),
    }
}

pub fn for_codec(codec: Codec) -> Result<Box<dyn Decoder>> {
    Ok(match codec {
        Codec::Vp8 => Box::new(vp8::Vp8Decoder::default()),
        Codec::Vp9 => Box::new(vp9::Vp9Decoder::default()),
        Codec::Av1 => Box::new(av1::Av1Decoder::default()),
        c => return Err(Error::Unsupported(c.name().into())),
    })
}
