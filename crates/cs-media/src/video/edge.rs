//! Loop filters that smooth block edges. VP8 and VP9 share the test for
//! what to smooth and the narrow filter. Eight pixels of an edge are
//! filtered at a time, in a form the compiler turns into vector code.

/// The strength of an edge.
#[derive(Clone, Copy, Default)]
pub struct Limits {
    /// Bound on the step across the edge.
    pub edge: i16,
    /// Bound on the steps next to it.
    pub inner: i16,
    /// Steps above this keep more of their sharpness.
    pub high: i16,
}

const N: usize = 8;
type Lane = [i16; N];

/// Pixels on both sides of an edge: `t[T / 2]` is the first after it.
/// `across` steps over the edge and `along` moves on it.
#[inline(always)]
fn load<const T: usize>(b: &[u8], at: usize, across: usize, along: usize) -> [Lane; T] {
    let first = at - T / 2 * across;
    let mut t = [[0; N]; T];
    if along == 1 {
        for (k, lane) in t.iter_mut().enumerate() {
            let row = &b[first + k * across..][..N];
            for (l, &v) in lane.iter_mut().zip(row) {
                *l = v as i16;
            }
        }
    } else {
        for i in 0..N {
            let row = &b[first + i * along..][..T];
            for (lane, &v) in t.iter_mut().zip(row) {
                lane[i] = v as i16;
            }
        }
    }
    t
}

/// Put back lanes `FROM..FROM + T` of an edge loaded with `load`.
#[inline(always)]
fn store<const T: usize>(b: &mut [u8], at: usize, across: usize, along: usize, t: [Lane; T]) {
    let first = at - T / 2 * across;
    if along == 1 {
        for (k, lane) in t.iter().enumerate() {
            let row = &mut b[first + k * across..][..N];
            for (&l, v) in lane.iter().zip(row) {
                *v = l as u8;
            }
        }
    } else {
        for i in 0..N {
            let row = &mut b[first + i * along..][..T];
            for (lane, v) in t.iter().zip(row) {
                *v = lane[i] as u8;
            }
        }
    }
}

#[inline(always)]
fn s8(v: i16) -> i16 {
    v.clamp(-128, 127)
}

/// All ones where true.
#[inline(always)]
fn mask(b: bool) -> i16 {
    -(b as i16)
}

/// Which pixels to filter, and which of those have a high step. `None`
/// when there are none.
#[inline(always)]
fn tests(t: &[Lane; 8], l: Limits) -> Option<(Lane, Lane)> {
    let [p3, p2, p1, p0, q0, q1, q2, q3] = t;
    let (mut on, mut high) = ([0; N], [0; N]);
    let mut any = 0;
    for i in 0..N {
        let d = |a: &Lane, b: &Lane| (a[i] - b[i]).abs();
        let near = d(p1, p0).max(d(q1, q0));
        let steps = d(p3, p2)
            .max(d(p2, p1))
            .max(near)
            .max(d(q2, q1))
            .max(d(q3, q2));
        let edge = d(p0, q0) * 2 + d(p1, q1) / 2;
        on[i] = mask(steps <= l.inner) & mask(edge <= l.edge);
        high[i] = mask(near > l.high);
        any |= on[i];
    }
    (any != 0).then_some((on, high))
}

/// The narrow filter: changes up to two pixels on each side.
#[inline(always)]
fn narrow(p1: i16, p0: i16, q0: i16, q1: i16, on: i16, high: i16) -> [i16; 4] {
    let (p1, p0, q0, q1) = (p1 - 128, p0 - 128, q0 - 128, q1 - 128);
    let a = s8((s8(p1 - q1) & high) + 3 * (q0 - p0)) & on;
    let f1 = s8(a + 4) >> 3;
    let f2 = s8(a + 3) >> 3;
    let outer = ((f1 + 1) >> 1) & !high;
    [
        s8(p1 + outer) + 128,
        s8(p0 + f2) + 128,
        s8(q0 - f1) + 128,
        s8(q1 - outer) + 128,
    ]
}

/// Eight pixels of an inner edge (VP8) or a 4×4 transform edge (VP9).
pub fn filter4(b: &mut [u8], at: usize, across: usize, along: usize, l: Limits) {
    let t = load::<8>(b, at, across, along);
    let Some((on, high)) = tests(&t, l) else {
        return;
    };
    let mut o = [[0; N]; 4];
    for i in 0..N {
        let r = narrow(t[2][i], t[3][i], t[4][i], t[5][i], on[i], high[i]);
        for (o, r) in o.iter_mut().zip(r) {
            o[i] = r;
        }
    }
    store(b, at, across, along, o);
}

/// Eight pixels of a VP8 macroblock edge.
pub fn vp8_macroblock(b: &mut [u8], at: usize, across: usize, along: usize, l: Limits) {
    let t = load::<8>(b, at, across, along);
    let Some((on, high)) = tests(&t, l) else {
        return;
    };
    let mut o = [[0; N]; 6];
    for i in 0..N {
        let [p2, p1, p0, q0, q1, q2] = std::array::from_fn(|k| t[k + 1][i] - 128);
        let a = s8(s8(p1 - q1) + 3 * (q0 - p0)) & on[i];
        let h = a & high[i];
        let (p0, q0) = (s8(p0 + (s8(h + 3) >> 3)), s8(q0 - (s8(h + 4) >> 3)));
        let w = a & !high[i];
        let [u0, u1, u2] = [27, 18, 9].map(|k| (63 + w * k) >> 7);
        o[0][i] = s8(p2 + u2) + 128;
        o[1][i] = s8(p1 + u1) + 128;
        o[2][i] = s8(p0 + u0) + 128;
        o[3][i] = s8(q0 - u0) + 128;
        o[4][i] = s8(q1 - u1) + 128;
        o[5][i] = s8(q2 - u2) + 128;
    }
    store(b, at, across, along, o);
}

/// Eight pixels of an edge with VP8's simple filter.
pub fn vp8_simple(b: &mut [u8], at: usize, across: usize, along: usize, limit: i16) {
    let t = load::<4>(b, at, across, along);
    let mut o = [[0; N]; 2];
    for i in 0..N {
        let [p1, p0, q0, q1] = std::array::from_fn(|k| t[k][i]);
        let on = mask((p0 - q0).abs() * 2 + (p1 - q1).abs() / 2 <= limit);
        let r = narrow(p1, p0, q0, q1, on, -1);
        o[0][i] = r[1];
        o[1][i] = r[2];
    }
    store(b, at, across, along, o);
}

/// Which pixels are flat: within 1 of the edge's own pixel on its side.
#[inline(always)]
fn flat<const T: usize>(t: &[Lane; T], from: usize, to: usize, on: &Lane) -> (Lane, bool) {
    let (p0, q0) = (&t[T / 2 - 1], &t[T / 2]);
    let mut flat = *on;
    let mut any = 0;
    for i in 0..N {
        for k in from..to {
            flat[i] &= mask((t[T / 2 - 1 - k][i] - p0[i]).abs() <= 1);
            flat[i] &= mask((t[T / 2 + k][i] - q0[i]).abs() <= 1);
        }
        any |= flat[i];
    }
    (flat, any != 0)
}

/// `flat` where it is set, else `other`.
#[inline(always)]
fn pick(set: i16, flat: i16, other: i16) -> i16 {
    (flat & set) | (other & !set)
}

/// The narrow filter, and the 8-wide one where the pixels are flat. Changes
/// the middle six of `t`.
#[inline(always)]
fn medium(t: &mut [Lane; 8], on: &Lane, high: &Lane, flat: &Lane) {
    for i in 0..N {
        let [p3, p2, p1, p0, q0, q1, q2, q3] = std::array::from_fn(|k| t[k][i]);
        let n = narrow(p1, p0, q0, q1, on[i], high[i]);
        let f = flat[i];
        t[1][i] = pick(f, (3 * p3 + 2 * p2 + p1 + p0 + q0 + 4) >> 3, p2);
        t[2][i] = pick(f, (2 * p3 + p2 + 2 * p1 + p0 + q0 + q1 + 4) >> 3, n[0]);
        t[3][i] = pick(f, (p3 + p2 + p1 + 2 * p0 + q0 + q1 + q2 + 4) >> 3, n[1]);
        t[4][i] = pick(f, (p2 + p1 + p0 + 2 * q0 + q1 + q2 + q3 + 4) >> 3, n[2]);
        t[5][i] = pick(f, (p1 + p0 + q0 + 2 * q1 + q2 + 2 * q3 + 4) >> 3, n[3]);
        t[6][i] = pick(f, (p0 + q0 + q1 + 2 * q2 + 3 * q3 + 4) >> 3, q2);
    }
}

/// Eight pixels of an 8×8 transform edge.
pub fn filter8(b: &mut [u8], at: usize, across: usize, along: usize, l: Limits) {
    let mut t = load::<8>(b, at, across, along);
    let Some((on, high)) = tests(&t, l) else {
        return;
    };
    let (flat, _) = flat(&t, 1, 4, &on);
    medium(&mut t, &on, &high, &flat);
    store(b, at, across, along, t);
}

/// Eight pixels of a larger transform's edge.
pub fn filter16(b: &mut [u8], at: usize, across: usize, along: usize, l: Limits) {
    let mut t = load::<8>(b, at, across, along);
    let Some((on, high)) = tests(&t, l) else {
        return;
    };
    let (flat1, any) = flat(&t, 1, 4, &on);
    let wide = if any {
        let w = load::<16>(b, at, across, along);
        let (flat2, any) = flat(&w, 4, 8, &flat1);
        any.then_some((w, flat2))
    } else {
        None
    };
    medium(&mut t, &on, &high, &flat1);
    let Some((w, flat2)) = wide else {
        return store(b, at, across, along, t);
    };
    let mut o = w;
    o[4..12].copy_from_slice(&t);
    for i in 0..N {
        // a sum over 15 pixels that slides along, repeating the ends
        let v: [i16; 16] = std::array::from_fn(|k| w[k][i]);
        let mut sum = 7 * v[0] + v[1..8].iter().sum::<i16>() + 8;
        for k in 1..15 {
            // the pixel itself counts twice
            sum += v[(k + 7).min(15)] - if k > 1 { v[k.saturating_sub(8)] } else { 0 };
            o[k][i] = pick(flat2[i], (sum + v[k]) >> 4, o[k][i]);
        }
    }
    store(b, at, across, along, o);
}
