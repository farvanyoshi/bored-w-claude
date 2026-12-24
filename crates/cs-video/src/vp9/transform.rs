//! Inverse transforms: DCTs and ADSTs of 4 to 32 points and the lossless
//! Walsh-Hadamard. `N` rows or columns are transformed at a time, in a form
//! the compiler turns into vector code. Values wrap at 16 bits, as only
//! broken streams go beyond.

/// `N` rows or columns side by side.
type V<const N: usize> = [i16; N];

/// `COS[i]` is cos(iπ/64) in 14 bits.
const COS: [i32; 32] = [
    16384, 16364, 16305, 16207, 16069, 15893, 15679, 15426, 15137, 14811, 14449, 14053, 13623,
    13160, 12665, 12140, 11585, 11003, 10394, 9760, 9102, 8423, 7723, 7005, 6270, 5520, 4756, 3981,
    3196, 2404, 1606, 804,
];
/// sin(iπ/9) * √2 * 2/3 in 14 bits.
const SIN: [i32; 5] = [0, 5283, 9929, 13377, 15212];

#[inline(always)]
fn round(v: i32) -> i16 {
    ((v + (1 << 13)) >> 14) as i16
}

#[inline(always)]
fn add<const N: usize>(a: V<N>, b: V<N>) -> V<N> {
    std::array::from_fn(|i| a[i].wrapping_add(b[i]))
}

#[inline(always)]
fn sub<const N: usize>(a: V<N>, b: V<N>) -> V<N> {
    std::array::from_fn(|i| a[i].wrapping_sub(b[i]))
}

#[inline(always)]
fn neg<const N: usize>(a: V<N>) -> V<N> {
    a.map(i16::wrapping_neg)
}

/// `a * x + b * y`, not rounded yet.
#[inline(always)]
fn mix<const N: usize>(a: V<N>, x: i32, b: V<N>, y: i32) -> [i32; N] {
    std::array::from_fn(|i| a[i] as i32 * x + b[i] as i32 * y)
}

/// Turn (a, b) by the angle `x`: `COS[x]` with `COS[32 - x]` as its sine.
#[inline(never)]
fn turn<const N: usize>(a: V<N>, b: V<N>, x: usize) -> (V<N>, V<N>) {
    let (c, s) = (COS[x], COS[32 - x]);
    (mix(a, c, b, -s).map(round), mix(a, s, b, c).map(round))
}

/// The same with both of the first result's signs flipped.
#[inline(never)]
fn turn_neg<const N: usize>(a: V<N>, b: V<N>, x: usize) -> (V<N>, V<N>) {
    let (c, s) = (COS[x], COS[32 - x]);
    (mix(a, -c, b, -s).map(round), mix(a, -s, b, c).map(round))
}

/// Put an even and an odd half together.
#[inline(always)]
fn join<const N: usize, const H: usize, const S: usize>(e: [V<N>; H], o: [V<N>; H]) -> [V<N>; S] {
    std::array::from_fn(|i| {
        if i < H {
            add(e[i], o[H - 1 - i])
        } else {
            sub(e[S - 1 - i], o[i - H])
        }
    })
}

#[inline(always)]
fn dct4<const N: usize>(i: [V<N>; 4]) -> [V<N>; 4] {
    let (b, a) = turn(i[0], i[2], 16);
    let (c, d) = turn(i[1], i[3], 24);
    join([a, b], [c, d])
}

#[inline(never)]
fn dct8<const N: usize>(i: [V<N>; 8]) -> [V<N>; 8] {
    let (a4, a7) = turn(i[1], i[7], 28);
    let (a5, a6) = turn(i[5], i[3], 12);
    let (b4, b5, b6, b7) = (add(a4, a5), sub(a4, a5), sub(a7, a6), add(a6, a7));
    let (c5, c6) = turn(b6, b5, 16);
    join(dct4([i[0], i[2], i[4], i[6]]), [b4, c5, c6, b7])
}

#[inline(never)]
fn dct16<const N: usize>(i: [V<N>; 16]) -> [V<N>; 16] {
    let (a8, a15) = turn(i[1], i[15], 30);
    let (a9, a14) = turn(i[9], i[7], 14);
    let (a10, a13) = turn(i[5], i[11], 22);
    let (a11, a12) = turn(i[13], i[3], 6);
    let (b8, b9, b10, b11) = (add(a8, a9), sub(a8, a9), sub(a11, a10), add(a10, a11));
    let (b12, b13, b14, b15) = (add(a12, a13), sub(a12, a13), sub(a15, a14), add(a14, a15));
    let (c9, c14) = turn(b14, b9, 24);
    let (c10, c13) = turn_neg(b10, b13, 24);
    let (d8, d9, d10, d11) = (add(b8, b11), add(c9, c10), sub(c9, c10), sub(b8, b11));
    let (d12, d13, d14, d15) = (sub(b15, b12), sub(c14, c13), add(c13, c14), add(b12, b15));
    let (e10, e13) = turn(d13, d10, 16);
    let (e11, e12) = turn(d12, d11, 16);
    join(
        dct8(std::array::from_fn(|k| i[k * 2])),
        [d8, d9, e10, e11, e12, e13, d14, d15],
    )
}

#[inline(always)]
fn dct32<const N: usize>(i: [V<N>; 32]) -> [V<N>; 32] {
    let (a16, a31) = turn(i[1], i[31], 31);
    let (a17, a30) = turn(i[17], i[15], 15);
    let (a18, a29) = turn(i[9], i[23], 23);
    let (a19, a28) = turn(i[25], i[7], 7);
    let (a20, a27) = turn(i[5], i[27], 27);
    let (a21, a26) = turn(i[21], i[11], 11);
    let (a22, a25) = turn(i[13], i[19], 19);
    let (a23, a24) = turn(i[29], i[3], 3);
    let (b16, b17, b18, b19) = (add(a16, a17), sub(a16, a17), sub(a19, a18), add(a18, a19));
    let (b20, b21, b22, b23) = (add(a20, a21), sub(a20, a21), sub(a23, a22), add(a22, a23));
    let (b24, b25, b26, b27) = (add(a24, a25), sub(a24, a25), sub(a27, a26), add(a26, a27));
    let (b28, b29, b30, b31) = (add(a28, a29), sub(a28, a29), sub(a31, a30), add(a30, a31));
    let (c17, c30) = turn(b30, b17, 28);
    let (c18, c29) = turn_neg(b18, b29, 28);
    let (c21, c26) = turn(b26, b21, 12);
    let (c22, c25) = turn_neg(b22, b25, 12);
    let (d16, d17, d18, d19) = (add(b16, b19), add(c17, c18), sub(c17, c18), sub(b16, b19));
    let (d20, d21, d22, d23) = (sub(b23, b20), sub(c22, c21), add(c21, c22), add(b20, b23));
    let (d24, d25, d26, d27) = (add(b24, b27), add(c25, c26), sub(c25, c26), sub(b24, b27));
    let (d28, d29, d30, d31) = (sub(b31, b28), sub(c30, c29), add(c29, c30), add(b28, b31));
    let (e18, e29) = turn(d29, d18, 24);
    let (e19, e28) = turn(d28, d19, 24);
    let (e20, e27) = turn_neg(d20, d27, 24);
    let (e21, e26) = turn_neg(d21, d26, 24);
    let (f16, f17, f18, f19) = (add(d16, d23), add(d17, d22), add(e18, e21), add(e19, e20));
    let (f20, f21, f22, f23) = (sub(e19, e20), sub(e18, e21), sub(d17, d22), sub(d16, d23));
    let (f24, f25, f26, f27) = (sub(d31, d24), sub(d30, d25), sub(e29, e26), sub(e28, e27));
    let (f28, f29, f30, f31) = (add(e27, e28), add(e26, e29), add(d25, d30), add(d24, d31));
    let (g20, g27) = turn(f27, f20, 16);
    let (g21, g26) = turn(f26, f21, 16);
    let (g22, g25) = turn(f25, f22, 16);
    let (g23, g24) = turn(f24, f23, 16);
    join(
        dct16(std::array::from_fn(|k| i[k * 2])),
        [
            f16, f17, f18, f19, g20, g21, g22, g23, g24, g25, g26, g27, f28, f29, f30, f31,
        ],
    )
}

#[inline(always)]
fn adst4<const N: usize>(i: [V<N>; 4]) -> [V<N>; 4] {
    let mut o = [[0; N]; 4];
    for k in 0..N {
        let [x0, x1, x2, x3] = i.map(|v| v[k] as i32);
        let a = SIN[1] * x0 + SIN[4] * x2 + SIN[2] * x3;
        let b = SIN[2] * x0 - SIN[1] * x2 - SIN[4] * x3;
        let c = SIN[3] * x1;
        let d = SIN[3] * (x0 - x2 + x3) as i16 as i32;
        o[0][k] = round(a + c);
        o[1][k] = round(b + c);
        o[2][k] = round(d);
        o[3][k] = round(a.wrapping_add(b).wrapping_sub(c));
    }
    o
}

/// Two turned pairs, added and subtracted before rounding.
#[inline(never)]
fn cross<const N: usize>(a: [i32; N], b: [i32; N]) -> (V<N>, V<N>) {
    (
        std::array::from_fn(|i| round(a[i].wrapping_add(b[i]))),
        std::array::from_fn(|i| round(a[i].wrapping_sub(b[i]))),
    )
}

/// `(a, b)` reflected at the angle `x`.
#[inline(never)]
fn reflect<const N: usize>(a: V<N>, b: V<N>, x: usize) -> ([i32; N], [i32; N]) {
    let (c, s) = (COS[x], COS[32 - x]);
    (mix(a, c, b, s), mix(a, s, b, -c))
}

/// `a * x + b * y`, times cos(π/4). `x` and `y` are signs.
#[inline(never)]
fn halves<const N: usize>(a: V<N>, b: V<N>, x: i32, y: i32) -> V<N> {
    mix(a, x * COS[16], b, y * COS[16]).map(round)
}

/// The end both larger ADSTs share.
#[inline(never)]
fn adst_quad<const N: usize>(x: [V<N>; 4]) -> [V<N>; 4] {
    let (a0, a1) = reflect(x[0], x[1], 8);
    let (a2, a3) = (
        mix(x[2], -COS[24], x[3], COS[8]),
        mix(x[2], COS[8], x[3], COS[24]),
    );
    let (y0, y2) = cross(a0, a2);
    let (y1, y3) = cross(a1, a3);
    [y0, y1, y2, y3]
}

#[inline(always)]
fn adst8<const N: usize>(i: [V<N>; 8]) -> [V<N>; 8] {
    let (s0, s1) = reflect(i[7], i[0], 2);
    let (s2, s3) = reflect(i[5], i[2], 10);
    let (s4, s5) = reflect(i[3], i[4], 18);
    let (s6, s7) = reflect(i[1], i[6], 26);
    let (x0, x4) = cross(s0, s4);
    let (x1, x5) = cross(s1, s5);
    let (x2, x6) = cross(s2, s6);
    let (x3, x7) = cross(s3, s7);
    let [y4, y5, y6, y7] = adst_quad([x4, x5, x6, x7]);
    let (y0, y1, y2, y3) = (add(x0, x2), add(x1, x3), sub(x0, x2), sub(x1, x3));
    [
        y0,
        neg(y4),
        halves(y6, y7, 1, 1),
        neg(halves(y2, y3, 1, 1)),
        halves(y2, y3, 1, -1),
        neg(halves(y6, y7, 1, -1)),
        y5,
        neg(y1),
    ]
}

#[inline(always)]
fn adst16<const N: usize>(i: [V<N>; 16]) -> [V<N>; 16] {
    let (s0, s1) = reflect(i[15], i[0], 1);
    let (s2, s3) = reflect(i[13], i[2], 5);
    let (s4, s5) = reflect(i[11], i[4], 9);
    let (s6, s7) = reflect(i[9], i[6], 13);
    let (s8, s9) = reflect(i[7], i[8], 17);
    let (s10, s11) = reflect(i[5], i[10], 21);
    let (s12, s13) = reflect(i[3], i[12], 25);
    let (s14, s15) = reflect(i[1], i[14], 29);
    let (x0, x8) = cross(s0, s8);
    let (x1, x9) = cross(s1, s9);
    let (x2, x10) = cross(s2, s10);
    let (x3, x11) = cross(s3, s11);
    let (x4, x12) = cross(s4, s12);
    let (x5, x13) = cross(s5, s13);
    let (x6, x14) = cross(s6, s14);
    let (x7, x15) = cross(s7, s15);
    let (s8, s9) = reflect(x8, x9, 4);
    let (s10, s11) = reflect(x10, x11, 20);
    let (s12, s13) = (
        mix(x12, -COS[28], x13, COS[4]),
        mix(x12, COS[4], x13, COS[28]),
    );
    let (s14, s15) = (
        mix(x14, -COS[12], x15, COS[20]),
        mix(x14, COS[20], x15, COS[12]),
    );
    let (y0, y1, y2, y3) = (add(x0, x4), add(x1, x5), add(x2, x6), add(x3, x7));
    let quad = adst_quad([sub(x0, x4), sub(x1, x5), sub(x2, x6), sub(x3, x7)]);
    let (y8, y12) = cross(s8, s12);
    let (y9, y13) = cross(s9, s13);
    let (y10, y14) = cross(s10, s14);
    let (y11, y15) = cross(s11, s15);
    let [z4, z5, z6, z7] = quad;
    let [z12, z13, z14, z15] = adst_quad([y12, y13, y14, y15]);
    let (z0, z1, z2, z3) = (add(y0, y2), add(y1, y3), sub(y0, y2), sub(y1, y3));
    let (z8, z9, z10, z11) = (add(y8, y10), add(y9, y11), sub(y8, y10), sub(y9, y11));
    [
        z0,
        neg(z8),
        z12,
        neg(z4),
        halves(z6, z7, 1, 1),
        halves(z14, z15, -1, -1),
        halves(z10, z11, 1, 1),
        halves(z2, z3, -1, -1),
        halves(z2, z3, 1, -1),
        halves(z10, z11, -1, 1),
        halves(z14, z15, 1, -1),
        halves(z6, z7, -1, 1),
        z5,
        neg(z13),
        z9,
        neg(z1),
    ]
}

/// Transform the rows and then the columns of a block, `N` at a time, and
/// add the result to `dst`. Only the first `rows` rows hold anything.
// (one copy for each size, whatever the transforms)
#[inline(never)]
fn both<const S: usize, const N: usize>(
    coefs: &mut [i16; 1024],
    rows: usize,
    dst: &mut [u8],
    stride: usize,
    row: fn([V<N>; S]) -> [V<N>; S],
    col: fn([V<N>; S]) -> [V<N>; S],
) {
    let shift = [4, 5, 6, 6][S.trailing_zeros() as usize - 2];
    // by column, then row
    let mut mid = [[0i16; S]; S];
    for first in (0..rows).step_by(N) {
        let block = &mut coefs[first * S..][..N * S];
        let i = std::array::from_fn(|k| std::array::from_fn(|n| block[n * S + k]));
        block.fill(0);
        for (m, o) in mid.iter_mut().zip(row(i)) {
            m[first..][..N].copy_from_slice(&o);
        }
    }
    for first in (0..S).step_by(N) {
        let cols: &[[i16; S]; N] = mid[first..].first_chunk().unwrap();
        let o = col(std::array::from_fn(|k| std::array::from_fn(|n| cols[n][k])));
        for (o, d) in o.iter().zip(dst[first..].chunks_mut(stride)) {
            let d: &mut [u8; N] = d.first_chunk_mut().unwrap();
            for (d, &o) in d.iter_mut().zip(o) {
                let v = (o as i32 + (1 << (shift - 1))) >> shift;
                *d = (*d as i32 + v).clamp(0, 255) as u8;
            }
        }
    }
}

/// The lossless transform.
fn wht4(coefs: &mut [i16; 1024], dst: &mut [u8], stride: usize) {
    let step = |[a, c, d, b]: [i32; 4]| {
        let (a, d) = (a + c, d - b);
        let e = (a - d) >> 1;
        let (b, c) = (e - b, e - c);
        [a - b, b, c, d + c]
    };
    let mut mid = [[0; 4]; 4];
    for (m, row) in mid.iter_mut().zip(coefs.chunks_exact_mut(4)) {
        *m = step(std::array::from_fn(|k| row[k] as i32 >> 2)).map(|v| v as i16 as i32);
        row.fill(0);
    }
    for x in 0..4 {
        let o = step(std::array::from_fn(|y| mid[y][x]));
        for (y, o) in o.into_iter().enumerate() {
            let d = &mut dst[y * stride + x];
            *d = (*d as i32 + o as i16 as i32).clamp(0, 255) as u8;
        }
    }
}

/// Add a block with only its first coefficient set.
#[inline(always)]
fn flat<const S: usize>(coefs: &mut [i16; 1024], dst: &mut [u8], stride: usize) {
    let shift = [4, 5, 6, 6][S.trailing_zeros() as usize - 2];
    let v = round(coefs[0] as i32 * COS[16]);
    let v = round(v as i32 * COS[16]) as i32;
    let v = ((v + (1 << (shift - 1))) >> shift) as i16;
    coefs[0] = 0;
    for d in dst.chunks_mut(stride).take(S) {
        let d: &mut [u8; S] = d.first_chunk_mut().unwrap();
        for d in d {
            *d = (*d as i16).saturating_add(v).clamp(0, 255) as u8;
        }
    }
}

/// How a block was transformed: DCT, or ADST of the columns, the rows or
/// both.
pub const DCT: usize = 0;
/// Not one of the bitstream's: for lossless pictures.
pub const LOSSLESS: usize = 4;

/// Add a block of size `4 << size` to `dst` and clear its coefficients, of
/// which `last` is the last one set.
pub fn add_block(
    size: u8,
    kind: usize,
    coefs: &mut [i16; 1024],
    last: usize,
    dst: &mut [u8],
    stride: usize,
) {
    let rows = last / (4 << size) + 1;
    match (size, kind) {
        (_, LOSSLESS) => wht4(coefs, dst, stride),
        (0, DCT) if last == 0 => flat::<4>(coefs, dst, stride),
        (1, DCT) if last == 0 => flat::<8>(coefs, dst, stride),
        (2, DCT) if last == 0 => flat::<16>(coefs, dst, stride),
        (3, _) if last == 0 => flat::<32>(coefs, dst, stride),
        (0, 0) => both(coefs, rows, dst, stride, dct4::<4>, dct4),
        (0, 1) => both(coefs, rows, dst, stride, dct4::<4>, adst4),
        (0, 2) => both(coefs, rows, dst, stride, adst4::<4>, dct4),
        (0, _) => both(coefs, rows, dst, stride, adst4::<4>, adst4),
        (1, 0) => both(coefs, rows, dst, stride, dct8::<8>, dct8),
        (1, 1) => both(coefs, rows, dst, stride, dct8::<8>, adst8),
        (1, 2) => both(coefs, rows, dst, stride, adst8::<8>, dct8),
        (1, _) => both(coefs, rows, dst, stride, adst8::<8>, adst8),
        (2, 0) => both(coefs, rows, dst, stride, dct16::<8>, dct16),
        (2, 1) => both(coefs, rows, dst, stride, dct16::<8>, adst16),
        (2, 2) => both(coefs, rows, dst, stride, adst16::<8>, dct16),
        (2, _) => both(coefs, rows, dst, stride, adst16::<8>, adst16),
        _ => both(coefs, rows, dst, stride, dct32::<8>, dct32),
    }
}
