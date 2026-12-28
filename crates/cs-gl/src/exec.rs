//! The shader interpreter. A program runs on [`N`] vertices or pixels at
//! once: a register holds one 32-bit value for each of them, and every
//! instruction is a loop over a register that the compiler turns into SIMD.
//! Pixels come in groups of four (2 by 2), which is what derivatives and
//! the choice of a texture's mipmap need.
//!
//! Registers hold `f32`; integers and truth values are their bits (true is
//! all ones). Nothing here can fail on odd values: arithmetic wraps or
//! gives infinities, reads out of range give 0.

use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::time::Instant;

use crate::texture::{TexCall, View};

/// Vertices or pixels that run together.
pub const N: usize = 64;
pub type Lane = [f32; N];

/// True, as a register holds it.
pub const TRUE: u32 = !0;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
#[repr(u8)]
pub enum Op {
    /// (never run: a value that is there before the program starts)
    Input,
    /// (never run: a variable of a loop)
    Phi,
    /// (never run: a result of `Tex`)
    TexOut,
    /// `a` and `b`: the low and high half of the bits
    Const,
    /// the uniform `a`
    Uni,
    /// the uniform `b` + (the value of register `a`)
    UniAt,
    Mov,
    /// `a ? b : c`
    Sel,
    FAdd,
    FSub,
    FMul,
    FDiv,
    /// `a * b + c`
    FMad,
    /// `a * b - c`
    FMsub,
    /// `c - a * b`
    FNmsub,
    FNeg,
    FAbs,
    FMin,
    FMax,
    FFloor,
    FFract,
    FTrunc,
    FRound,
    FSign,
    FMod,
    FSqrt,
    FInvSqrt,
    FSin,
    FCos,
    FAsin,
    FAcos,
    FAtan,
    FAtan2,
    FExp2,
    FLog2,
    FPow,
    FEq,
    FNe,
    FLt,
    FLe,
    IAdd,
    ISub,
    IMul,
    IDiv,
    UDiv,
    IRem,
    URem,
    And,
    Or,
    Xor,
    Shl,
    Shr,
    UShr,
    IEq,
    INe,
    ILt,
    ILe,
    ULt,
    ULe,
    F2I,
    F2U,
    I2F,
    U2F,
    /// two halves to and from the two 16-bit floats of an integer
    PackHalf,
    UnpackHalfLo,
    UnpackHalfHi,
    Dx,
    Dy,
    /// texture call `a`
    Tex,
    /// go to `b` if no lane of `a` is true
    JumpNone,
    /// go back to `b` if any lane of `a` is true
    JumpAny,
}

#[derive(Clone, Copy, Debug)]
pub struct Ins {
    pub op: Op,
    pub d: u16,
    pub a: u16,
    pub b: u16,
    pub c: u16,
}

/// A program ready to run.
#[derive(Default, Debug)]
pub struct Code {
    /// Run once a drawing: what doesn't depend on the vertex or pixel.
    pub before: Vec<Ins>,
    pub main: Vec<Ins>,
    pub regs: usize,
    pub tex: Vec<TexCall>,
}

/// What a program can read besides its registers, and when it must stop.
#[derive(Clone, Copy)]
pub struct Env<'a> {
    pub uniforms: &'a [u32],
    pub textures: &'a [View<'a>],
    pub stop: &'a Stop,
}

/// Ends the work of all threads at a deadline.
#[derive(Default)]
pub struct Stop {
    pub deadline: Option<Instant>,
    pub late: AtomicBool,
}

impl Stop {
    /// Is the time up?
    pub fn check(&self) -> bool {
        if !self.late.load(Relaxed) && self.deadline.is_some_and(|d| Instant::now() > d) {
            self.late.store(true, Relaxed);
        }
        self.late.load(Relaxed)
    }
}

/// The registers of one thread. (An empty slot is one being written.)
#[derive(Default)]
pub struct Regs(Vec<Option<Box<Lane>>>);

impl Regs {
    /// Make room for `n` registers.
    pub fn fit(&mut self, n: usize) {
        while self.0.len() < n {
            self.0.push(Some(Box::new([0.0; N])));
        }
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    #[inline(always)]
    pub fn get(&self, r: u16) -> &Lane {
        self.0[r as usize].as_ref().expect("a register")
    }

    #[inline(always)]
    pub fn get_mut(&mut self, r: u16) -> &mut Lane {
        self.0[r as usize].as_mut().expect("a register")
    }

    /// Write register `d` with the others in reach. (The allocator never
    /// gives an instruction the same register to read and write.)
    #[inline(always)]
    pub fn write(&mut self, d: u16, f: impl FnOnce(&mut Lane, &Regs)) {
        let mut out = self.0[d as usize].take().expect("a register");
        f(&mut out, self);
        self.0[d as usize] = Some(out);
    }

    #[inline(always)]
    fn un(&mut self, i: &Ins, f: impl Fn(f32) -> f32) {
        self.write(i.d, |d, r| {
            let a = r.get(i.a);
            for k in 0..N {
                d[k] = f(a[k]);
            }
        });
    }

    #[inline(always)]
    fn bin(&mut self, i: &Ins, f: impl Fn(f32, f32) -> f32) {
        self.write(i.d, |d, r| {
            let (a, b) = (r.get(i.a), r.get(i.b));
            for k in 0..N {
                d[k] = f(a[k], b[k]);
            }
        });
    }

    #[inline(always)]
    fn tri(&mut self, i: &Ins, f: impl Fn(f32, f32, f32) -> f32) {
        self.write(i.d, |d, r| {
            let (a, b, c) = (r.get(i.a), r.get(i.b), r.get(i.c));
            for k in 0..N {
                d[k] = f(a[k], b[k], c[k]);
            }
        });
    }

    #[inline(always)]
    fn ints(&mut self, i: &Ins, f: impl Fn(u32, u32) -> u32) {
        self.bin(i, |a, b| f32::from_bits(f(a.to_bits(), b.to_bits())));
    }

    #[inline(always)]
    fn test(&mut self, i: &Ins, f: impl Fn(f32, f32) -> bool) {
        self.bin(i, |a, b| f32::from_bits(if f(a, b) { TRUE } else { 0 }));
    }

    #[inline(always)]
    fn int_test(&mut self, i: &Ins, f: impl Fn(u32, u32) -> bool) {
        self.test(i, |a, b| f(a.to_bits(), b.to_bits()));
    }

    #[inline(always)]
    fn any(&self, r: u16) -> bool {
        self.get(r).iter().fold(0, |o, v| o | v.to_bits()) != 0
    }
}

/// Run `code`; false when the time ran out.
pub fn run(code: &[Ins], tex: &[TexCall], r: &mut Regs, env: &Env) -> bool {
    let mut pc = 0;
    let mut turns = 0u32;
    while let Some(i) = code.get(pc) {
        pc += 1;
        match i.op {
            Op::Input | Op::Phi | Op::TexOut => {}
            Op::Const => {
                let v = f32::from_bits(i.a as u32 | (i.b as u32) << 16);
                r.get_mut(i.d).fill(v);
            }
            Op::Uni => {
                let v = env.uniforms.get(i.a as usize).copied().unwrap_or(0);
                r.get_mut(i.d).fill(f32::from_bits(v));
            }
            Op::UniAt => {
                let u = env.uniforms.get(i.b as usize..).unwrap_or_default();
                r.un(i, |a| {
                    f32::from_bits(u.get(a.to_bits() as usize).copied().unwrap_or(0))
                });
            }
            Op::Mov => r.un(i, |a| a),
            Op::Sel => r.tri(i, |a, b, c| {
                let m = a.to_bits();
                f32::from_bits((b.to_bits() & m) | (c.to_bits() & !m))
            }),
            Op::FAdd => r.bin(i, |a, b| a + b),
            Op::FSub => r.bin(i, |a, b| a - b),
            Op::FMul => r.bin(i, |a, b| a * b),
            Op::FDiv => r.bin(i, |a, b| a / b),
            Op::FMad => r.tri(i, |a, b, c| a * b + c),
            Op::FMsub => r.tri(i, |a, b, c| a * b - c),
            Op::FNmsub => r.tri(i, |a, b, c| c - a * b),
            Op::FNeg => r.un(i, |a| -a),
            Op::FAbs => r.un(i, f32::abs),
            Op::FMin => r.bin(i, |a, b| if b < a { b } else { a }),
            Op::FMax => r.bin(i, |a, b| if a < b { b } else { a }),
            Op::FFloor => r.un(i, floor),
            Op::FFract => r.un(i, |a| a - floor(a)),
            Op::FTrunc => r.un(i, |a| floor(a.abs()).copysign(a)),
            Op::FRound => r.un(i, round),
            Op::FSign => r.un(i, |a| {
                (if a > 0.0 { 1.0 } else { 0.0 }) - (if a < 0.0 { 1.0 } else { 0.0 })
            }),
            Op::FMod => r.bin(i, |a, b| a - b * floor(a / b)),
            Op::FSqrt => r.un(i, f32::sqrt),
            Op::FInvSqrt => r.un(i, |a| 1.0 / a.sqrt()),
            Op::FSin => r.un(i, sin),
            Op::FCos => r.un(i, cos),
            Op::FAsin => r.un(i, asin),
            Op::FAcos => r.un(i, acos),
            Op::FAtan => r.un(i, atan),
            Op::FAtan2 => r.bin(i, atan2),
            Op::FExp2 => r.un(i, exp2),
            Op::FLog2 => r.un(i, log2),
            Op::FPow => r.bin(i, |a, b| exp2(b * log2(a))),
            Op::FEq => r.test(i, |a, b| a == b),
            Op::FNe => r.test(i, |a, b| a != b),
            Op::FLt => r.test(i, |a, b| a < b),
            Op::FLe => r.test(i, |a, b| a <= b),
            Op::IAdd => r.ints(i, u32::wrapping_add),
            Op::ISub => r.ints(i, u32::wrapping_sub),
            Op::IMul => r.ints(i, u32::wrapping_mul),
            Op::IDiv => r.ints(i, |a, b| match b {
                0 => 0,
                b => (a as i32).wrapping_div(b as i32) as u32,
            }),
            Op::UDiv => r.ints(i, |a, b| a.checked_div(b).unwrap_or(0)),
            Op::IRem => r.ints(i, |a, b| match b {
                0 => 0,
                b => (a as i32).wrapping_rem(b as i32) as u32,
            }),
            Op::URem => r.ints(i, |a, b| a.checked_rem(b).unwrap_or(0)),
            Op::And => r.ints(i, |a, b| a & b),
            Op::Or => r.ints(i, |a, b| a | b),
            Op::Xor => r.ints(i, |a, b| a ^ b),
            Op::Shl => r.ints(i, u32::wrapping_shl),
            Op::Shr => r.ints(i, |a, b| (a as i32).wrapping_shr(b) as u32),
            Op::UShr => r.ints(i, u32::wrapping_shr),
            Op::IEq => r.int_test(i, |a, b| a == b),
            Op::INe => r.int_test(i, |a, b| a != b),
            Op::ILt => r.int_test(i, |a, b| (a as i32) < b as i32),
            Op::ILe => r.int_test(i, |a, b| a as i32 <= b as i32),
            Op::ULt => r.int_test(i, |a, b| a < b),
            Op::ULe => r.int_test(i, |a, b| a <= b),
            Op::F2I => r.un(i, |a| f32::from_bits(a as i32 as u32)),
            // (a negative number wraps, as it does on most hardware)
            Op::F2U => r.un(i, |a| f32::from_bits(a as i64 as u32)),
            Op::I2F => r.un(i, |a| a.to_bits() as i32 as f32),
            Op::U2F => r.un(i, |a| a.to_bits() as f32),
            Op::PackHalf => r.bin(i, |a, b| {
                f32::from_bits(to_half(a) as u32 | (to_half(b) as u32) << 16)
            }),
            Op::UnpackHalfLo => r.un(i, |a| from_half(a.to_bits() as u16)),
            Op::UnpackHalfHi => r.un(i, |a| from_half((a.to_bits() >> 16) as u16)),
            Op::Dx => r.write(i.d, |d, r| {
                for (d, a) in d.chunks_exact_mut(4).zip(r.get(i.a).chunks_exact(4)) {
                    d.fill(a[1] - a[0]);
                }
            }),
            Op::Dy => r.write(i.d, |d, r| {
                for (d, a) in d.chunks_exact_mut(4).zip(r.get(i.a).chunks_exact(4)) {
                    d.fill(a[2] - a[0]);
                }
            }),
            Op::Tex => {
                if let Some(t) = tex.get(i.a as usize) {
                    crate::texture::call(t, r, env);
                }
            }
            Op::JumpNone => {
                if !r.any(i.a) {
                    pc = i.b as usize;
                }
            }
            Op::JumpAny => {
                if r.any(i.a) {
                    pc = i.b as usize;
                    turns += 1;
                    if turns & 63 == 0 && env.stop.check() {
                        return false;
                    }
                }
            }
        }
    }
    true
}

// ------------------------------------------------------------ mathematics
//
// Branchless, so that the loops above vectorize without a mathematics
// library: good to about 1e-6, more than shaders are promised.

/// Numbers from here on have no fraction.
const WHOLE: f32 = 8388608.0;

#[inline(always)]
pub fn floor(x: f32) -> f32 {
    let near = ((x.abs() + WHOLE) - WHOLE).copysign(x);
    let down = if near > x { near - 1.0 } else { near };
    if x.abs() < WHOLE {
        down
    } else {
        x
    }
}

/// To the nearest whole number; halves to the even one.
#[inline(always)]
pub fn round(x: f32) -> f32 {
    let near = ((x.abs() + WHOLE) - WHOLE).copysign(x);
    if x.abs() < WHOLE {
        near
    } else {
        x
    }
}

const PI: f32 = std::f32::consts::PI;

/// `x - n * pi`, keeping the digits.
#[inline(always)]
fn less_pi(x: f32, n: f32) -> f32 {
    ((x - n * 3.140_625) - n * 9.675_026e-4) - n * 1.509_958e-7
}

/// The sine between -pi/2 and pi/2.
#[inline(always)]
fn sin_near(r: f32) -> f32 {
    let q = r * r;
    let p = ((2.718_311_5e-6 * q - 1.983_931e-4) * q + 8.333_293e-3) * q - 0.166_666_57;
    r + r * q * p
}

/// -1 if `n` is odd.
#[inline(always)]
fn parity(n: f32) -> f32 {
    let half = n * 0.5;
    1.0 - 4.0 * (half - floor(half))
}

#[inline(always)]
pub fn sin(x: f32) -> f32 {
    let n = round(x * (1.0 / PI));
    sin_near(less_pi(x, n)) * parity(n)
}

#[inline(always)]
pub fn cos(x: f32) -> f32 {
    let n = floor(x * (1.0 / PI)) + 0.5;
    -sin_near(less_pi(x, n)) * parity(n - 0.5)
}

#[inline(always)]
pub fn atan(x: f32) -> f32 {
    let a = x.abs();
    let (far, mid) = (a > 2.414_213_5, a > 0.414_213_57);
    let r = if far {
        -1.0 / a
    } else if mid {
        (a - 1.0) / (a + 1.0)
    } else {
        a
    };
    let base = if far {
        PI / 2.0
    } else if mid {
        PI / 4.0
    } else {
        0.0
    };
    let z = r * r;
    let p = ((8.053_744_6e-2 * z - 0.138_776_85) * z + 0.199_777_1) * z - 0.333_329_5;
    (base + (r + r * z * p)).copysign(x)
}

#[inline(always)]
pub fn atan2(y: f32, x: f32) -> f32 {
    let zero = x == 0.0 && y == 0.0;
    let a = atan(if zero { 0.0 } else { y / x });
    let turn = if x < 0.0 { PI.copysign(y) } else { 0.0 };
    a + turn
}

/// The arc sine up to a half.
#[inline(always)]
fn asin_near(a: f32) -> f32 {
    let z = a * a;
    let p = (((4.216_32e-2 * z + 2.418_131e-2) * z + 4.547_002_6e-2) * z + 7.495_3e-2) * z;
    a + a * z * (p + 0.166_667_52)
}

#[inline(always)]
pub fn asin(x: f32) -> f32 {
    let a = x.abs();
    let big = a > 0.5;
    let half = asin_near(if big { ((1.0 - a) * 0.5).sqrt() } else { a });
    (if big { PI / 2.0 - 2.0 * half } else { half }).copysign(x)
}

#[inline(always)]
pub fn acos(x: f32) -> f32 {
    let a = x.abs();
    let big = a > 0.5;
    let half = asin_near(if big { ((1.0 - a) * 0.5).sqrt() } else { a });
    if !big {
        PI / 2.0 - half.copysign(x)
    } else if x < 0.0 {
        PI - 2.0 * half
    } else {
        2.0 * half
    }
}

#[inline(always)]
pub fn exp2(x: f32) -> f32 {
    let v = if x > -126.0 { x } else { -126.0 };
    let v = if v < 127.99 { v } else { 127.99 };
    let whole = floor(v);
    let f = v - whole;
    let p = ((((1.877_576_7e-3 * f + 8.989_34e-3) * f + 5.582_631_8e-2) * f + 0.240_153_62) * f
        + 0.693_153_1)
        * f
        + 0.999_999_94;
    // the whole part goes into the exponent
    let scale = f32::from_bits(((whole + 127.0 + WHOLE).to_bits() & 0xff) << 23);
    let y = p * scale;
    let y = if x < -126.0 { 0.0 } else { y };
    let y = if x >= 128.0 { f32::INFINITY } else { y };
    if x.is_nan() {
        x
    } else {
        y
    }
}

#[inline(always)]
pub fn log2(x: f32) -> f32 {
    let bits = x.to_bits();
    let e = ((bits >> 23) & 0xff) as i32 as f32 - 127.0;
    let m = f32::from_bits(bits & 0x7f_ffff | 0x3f80_0000);
    let up = m > std::f32::consts::SQRT_2;
    let m = if up { m * 0.5 } else { m };
    let e = if up { e + 1.0 } else { e };
    let s = (m - 1.0) / (m + 1.0);
    let q = s * s;
    let y = e + s * (((0.434_259_7 * q + 0.576_584_34) * q + 0.961_801_2) * q + 2.885_39);
    let y = if x > 0.0 { y } else { f32::NAN };
    let y = if x == f32::INFINITY { x } else { y };
    if x == 0.0 {
        f32::NEG_INFINITY
    } else {
        y
    }
}

pub fn from_half(h: u16) -> f32 {
    let sign = (h as u32 & 0x8000) << 16;
    let (e, m) = ((h >> 10) as u32 & 31, h as u32 & 0x3ff);
    let v = match e {
        0 => return (m as f32 * 5.960_464_5e-8).copysign(f32::from_bits(sign | 0x3f80_0000)),
        31 => 0x7f80_0000 | m << 13,
        _ => (e + 112) << 23 | m << 13,
    };
    f32::from_bits(sign | v)
}

pub fn to_half(v: f32) -> u16 {
    let bits = v.to_bits();
    let sign = (bits >> 16) as u16 & 0x8000;
    let a = v.abs();
    sign | if a.is_nan() {
        0x7e00
    } else if a >= 65520.0 {
        0x7c00
    } else if a < 6.103_515_6e-5 {
        round(a * 16_777_216.0) as u16
    } else {
        // round to even at the 13 bits that go
        let b = a.to_bits();
        let r = b + 0xfff + ((b >> 13) & 1);
        ((r >> 13) - (112 << 10)) as u16
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mathematics_is_close() {
        let mut worst = [0f64; 9];
        for k in -20000..20000 {
            let x = k as f32 * 0.00317;
            let y = x as f64;
            let u = k as f32 / 20000.0;
            let e = |a: f32, b: f64| (a as f64 - b).abs() / b.abs().max(1.0);
            let errs = [
                e(sin(x), y.sin()),
                e(cos(x), y.cos()),
                e(atan(x), y.atan()),
                e(exp2(x), y.exp2()),
                e(log2(x.abs() + 1e-3), ((x.abs() + 1e-3) as f64).log2()),
                e(asin(u), (u as f64).asin()),
                e(acos(u), (u as f64).acos()),
                e(floor(x), y.floor()),
                e(atan2(x, 1.0 - x), y.atan2(1.0 - x as f64)),
            ];
            for (w, e) in worst.iter_mut().zip(errs) {
                *w = w.max(e);
            }
        }
        for (i, w) in worst.iter().enumerate() {
            assert!(*w < 2e-6, "function {i}: {w}");
        }
        assert_eq!(exp2(f32::NEG_INFINITY), 0.0);
        assert_eq!(log2(0.0), f32::NEG_INFINITY);
        assert_eq!(floor(-0.5), -1.0);
        assert_eq!(floor(1e10), 1e10);
        assert_eq!(atan2(0.0, -1.0), PI);
    }

    #[test]
    fn halves_go_both_ways() {
        for h in 0..=u16::MAX {
            let v = from_half(h);
            if !v.is_nan() {
                assert_eq!(to_half(v), h);
            }
        }
        assert_eq!(to_half(1.0 + 1.0 / 2048.0), 0x3c00);
        assert_eq!(to_half(1e6), 0x7c00);
    }
}
