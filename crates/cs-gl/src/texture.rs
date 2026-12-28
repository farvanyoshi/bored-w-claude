//! Textures as shaders read them. (So far only the description of a call:
//! reading is the next step.)

use crate::exec::{Env, Regs};
use crate::glsl::types::Sampler;

/// How a call chooses the mipmap.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Pick {
    /// from the pixels next to it, plus a bias
    Near,
    /// as the shader says
    Level,
    /// from the slopes the shader gives
    Slopes,
    /// one texel, by its place
    Fetch,
    /// the size of a level
    Size,
}

/// A call of a texture function.
#[derive(Clone, Debug)]
pub struct TexCall {
    /// The sampler of the program.
    pub sampler: u32,
    pub kind: Sampler,
    pub pick: Pick,
    pub offset: [i8; 3],
    /// Registers: three of the place, the depth to compare with, then the
    /// bias, the level, or three slopes in x and three in y.
    pub args: Vec<u16>,
    pub out: [u16; 4],
}

/// A texture bound for a drawing.
#[derive(Clone, Copy, Default)]
pub struct View<'a> {
    pub data: &'a [[u8; 4]],
}

pub fn call(t: &TexCall, r: &mut Regs, _env: &Env) {
    for (o, v) in t.out.iter().zip([0.0, 0.0, 0.0, 1.0]) {
        r.get_mut(*o).fill(v);
    }
}
