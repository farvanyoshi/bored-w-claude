//! Math.

use std::cell::Cell;

use crate::value::*;
use crate::vm::{Call, JsResult, Vm};

fn nums(vm: &mut Vm, c: &Call) -> Result<Vec<f64>, Value> {
    let mut v = Vec::with_capacity(c.args.len());
    for a in c.args {
        v.push(vm.to_number(a)?);
    }
    Ok(v)
}

macro_rules! unary {
    ($name:ident, $f:expr) => {
        fn $name(vm: &mut Vm, c: &Call) -> JsResult {
            let x = vm.to_number(&c.arg(0))?;
            let f: fn(f64) -> f64 = $f;
            Ok(Value::Num(f(x)))
        }
    };
}

unary!(abs, f64::abs);
unary!(acos, f64::acos);
unary!(acosh, f64::acosh);
unary!(asin, f64::asin);
unary!(asinh, f64::asinh);
unary!(atan, f64::atan);
unary!(atanh, f64::atanh);
unary!(cbrt, f64::cbrt);
unary!(ceil, f64::ceil);
unary!(cos, f64::cos);
unary!(cosh, f64::cosh);
unary!(exp, f64::exp);
unary!(expm1, f64::exp_m1);
unary!(floor, f64::floor);
unary!(fround, |x| x as f32 as f64);
unary!(f16round, crate::binary::f16_round);
unary!(log, f64::ln);
unary!(log1p, f64::ln_1p);
unary!(log10, f64::log10);
unary!(log2, f64::log2);
unary!(sin, f64::sin);
unary!(sinh, f64::sinh);
unary!(sqrt, f64::sqrt);
unary!(tan, f64::tan);
unary!(tanh, f64::tanh);
unary!(trunc, f64::trunc);
unary!(sign, |x| if x.is_nan() || x == 0.0 {
    x
} else {
    x.signum()
});
unary!(round, |x| {
    if !x.is_finite() || x == 0.0 {
        return x;
    }
    if (-0.5..0.0).contains(&x) {
        return -0.0;
    }
    // adding 0.5 first would round, past 2^52
    let f = x.floor();
    if x - f >= 0.5 {
        f + 1.0
    } else {
        f
    }
});
unary!(clz32, |x| {
    let n = crate::conv::f64_to_int32(x) as u32;
    n.leading_zeros() as f64
});

fn atan2(vm: &mut Vm, c: &Call) -> JsResult {
    let y = vm.to_number(&c.arg(0))?;
    let x = vm.to_number(&c.arg(1))?;
    Ok(Value::Num(y.atan2(x)))
}

fn pow(vm: &mut Vm, c: &Call) -> JsResult {
    let a = vm.to_number(&c.arg(0))?;
    let b = vm.to_number(&c.arg(1))?;
    Ok(Value::Num(crate::vm::js_pow(a, b)))
}

fn imul(vm: &mut Vm, c: &Call) -> JsResult {
    let a = vm.to_int32(&c.arg(0))?;
    let b = vm.to_int32(&c.arg(1))?;
    Ok(Value::Num(a.wrapping_mul(b) as f64))
}

fn max(vm: &mut Vm, c: &Call) -> JsResult {
    let v = nums(vm, c)?;
    let mut r = f64::NEG_INFINITY;
    for x in v {
        if x.is_nan() {
            return Ok(Value::Num(f64::NAN));
        }
        if x > r || (x == 0.0 && r == 0.0 && !x.is_sign_negative()) {
            r = x;
        }
    }
    Ok(Value::Num(r))
}

fn min(vm: &mut Vm, c: &Call) -> JsResult {
    let v = nums(vm, c)?;
    let mut r = f64::INFINITY;
    for x in v {
        if x.is_nan() {
            return Ok(Value::Num(f64::NAN));
        }
        if x < r || (x == 0.0 && r == 0.0 && x.is_sign_negative()) {
            r = x;
        }
    }
    Ok(Value::Num(r))
}

fn hypot(vm: &mut Vm, c: &Call) -> JsResult {
    let v = nums(vm, c)?;
    if v.iter().any(|x| x.is_infinite()) {
        return Ok(Value::Num(f64::INFINITY));
    }
    // fold from +0: an empty sum is +0, not the -0 that iter().sum() yields
    Ok(Value::Num(v.iter().fold(0.0, |acc, x| acc + x * x).sqrt()))
}

/// Exact sum of finite doubles in units of 2^-1074, as signed 32-bit limbs.
struct ExactSum {
    limbs: [i64; 72],
    adds: u32,
}

impl ExactSum {
    fn add(&mut self, x: f64) {
        let bits = x.to_bits();
        let e = ((bits >> 52) & 0x7ff) as usize;
        let frac = bits & ((1 << 52) - 1);
        let (m, pos) = if e == 0 {
            (frac, 0)
        } else {
            (frac | 1 << 52, e - 1)
        };
        let sign = if x.is_sign_negative() { -1 } else { 1 };
        let wide = (m as u128) << (pos % 32);
        for k in 0..3 {
            self.limbs[pos / 32 + k] += sign * ((wide >> (32 * k)) & 0xffff_ffff) as i64;
        }
        self.adds += 1;
        if self.adds == 1 << 24 {
            self.adds = 0;
            self.carry();
        }
    }

    /// Propagate carries so every limb but the top is in 0..2^32.
    fn carry(&mut self) {
        let mut c = 0i64;
        let n = self.limbs.len();
        for l in &mut self.limbs[..n - 1] {
            let v = *l + c;
            *l = v & 0xffff_ffff;
            c = v >> 32;
        }
        self.limbs[n - 1] += c;
    }

    /// The sum rounded to nearest, ties to even. Zero comes back as +0.
    fn round(mut self) -> f64 {
        self.carry();
        let n = self.limbs.len();
        let neg = self.limbs[n - 1] < 0;
        let mut mag = [0u32; 72];
        if neg {
            // two's complement negate
            let mut c = 1u64;
            for i in 0..n {
                let v = (!(self.limbs[i] as u64) & 0xffff_ffff) + c;
                mag[i] = v as u32;
                c = v >> 32;
            }
        } else {
            for i in 0..n {
                mag[i] = self.limbs[i] as u32;
            }
        }
        let bit = |i: usize| (mag[i / 32] >> (i % 32)) & 1;
        let Some(top) = (0..n * 32).rev().find(|&i| bit(i) == 1) else {
            return 0.0;
        };
        let lsb = top.saturating_sub(52);
        let mut m = 0u64;
        for i in (lsb..=top).rev() {
            m = m << 1 | bit(i) as u64;
        }
        if lsb > 0 && bit(lsb - 1) == 1 && ((0..lsb - 1).any(|i| bit(i) == 1) || m & 1 == 1) {
            m += 1;
        }
        let k = lsb as i32 - 1074;
        let mut r = m as f64;
        // scale by 2^k in steps that stay representable
        let mut k = k;
        while k > 0 {
            let s = k.min(1000);
            r *= f64::from_bits(((1023 + s) as u64) << 52);
            k -= s;
        }
        while k < 0 {
            let s = (-k).min(500);
            r *= f64::from_bits(((1023 - s) as u64) << 52);
            k += s;
        }
        if neg {
            -r
        } else {
            r
        }
    }
}

fn sum_precise(vm: &mut Vm, c: &Call) -> JsResult {
    let it = vm.get_iterator(&c.arg(0))?;
    let mut acc = ExactSum {
        limbs: [0; 72],
        adds: 0,
    };
    let (mut nan, mut pinf, mut ninf, mut minus_zero) = (false, false, false, true);
    while let Some(v) = vm.iter_step(it)? {
        let Value::Num(x) = v else {
            let _ = vm.iter_close(it);
            return vm.type_error("Math.sumPrecise: iterable values must be numbers");
        };
        if x.is_nan() {
            nan = true;
        } else if x == f64::INFINITY {
            pinf = true;
        } else if x == f64::NEG_INFINITY {
            ninf = true;
        } else if !(x == 0.0 && x.is_sign_negative()) {
            minus_zero = false;
            acc.add(x);
        }
    }
    let r = if nan || (pinf && ninf) {
        f64::NAN
    } else if pinf {
        f64::INFINITY
    } else if ninf {
        f64::NEG_INFINITY
    } else if minus_zero {
        -0.0
    } else {
        acc.round()
    };
    Ok(Value::Num(r))
}

thread_local! {
    static SEED: Cell<u64> = Cell::new({
        let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(0x9E3779B97F4A7C15);
        t ^ 0x2545F4914F6CDD1D | 1
    });
}

fn random(_vm: &mut Vm, _c: &Call) -> JsResult {
    // xorshift64*
    let r = SEED.with(|s| {
        let mut x = s.get();
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        s.set(x);
        x.wrapping_mul(0x2545F4914F6CDD1D)
    });
    Ok(Value::Num((r >> 11) as f64 / (1u64 << 53) as f64))
}

pub fn install(vm: &mut Vm) {
    let m = vm.new_object();
    let fns: [(&str, u32, crate::vm::NativeFn); 38] = [
        ("abs", 1, abs),
        ("acos", 1, acos),
        ("acosh", 1, acosh),
        ("asin", 1, asin),
        ("asinh", 1, asinh),
        ("atan", 1, atan),
        ("atanh", 1, atanh),
        ("atan2", 2, atan2),
        ("cbrt", 1, cbrt),
        ("ceil", 1, ceil),
        ("clz32", 1, clz32),
        ("cos", 1, cos),
        ("cosh", 1, cosh),
        ("exp", 1, exp),
        ("expm1", 1, expm1),
        ("floor", 1, floor),
        ("fround", 1, fround),
        ("f16round", 1, f16round),
        ("hypot", 2, hypot),
        ("imul", 2, imul),
        ("log", 1, log),
        ("log1p", 1, log1p),
        ("log10", 1, log10),
        ("log2", 1, log2),
        ("max", 2, max),
        ("min", 2, min),
        ("pow", 2, pow),
        ("random", 0, random),
        ("round", 1, round),
        ("sumPrecise", 1, sum_precise),
        ("sign", 1, sign),
        ("sin", 1, sin),
        ("sinh", 1, sinh),
        ("sqrt", 1, sqrt),
        ("tan", 1, tan),
        ("tanh", 1, tanh),
        ("trunc", 1, trunc),
        ("random", 0, random),
    ];
    for (n, l, f) in fns {
        vm.method(m, n, l, f);
    }
    for (n, v) in [
        ("E", std::f64::consts::E),
        ("LN10", std::f64::consts::LN_10),
        ("LN2", std::f64::consts::LN_2),
        ("LOG10E", std::f64::consts::LOG10_E),
        ("LOG2E", std::f64::consts::LOG2_E),
        ("PI", std::f64::consts::PI),
        ("SQRT1_2", std::f64::consts::FRAC_1_SQRT_2),
        ("SQRT2", std::f64::consts::SQRT_2),
    ] {
        vm.constant(m, n, Value::Num(v));
    }
    vm.to_string_tag(m, "Math");
    let g = vm.global;
    vm.hidden(g, "Math", Value::Obj(m));
}
