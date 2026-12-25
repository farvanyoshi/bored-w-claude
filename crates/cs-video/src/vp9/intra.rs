//! Intra prediction: filling a square from the pixels around it.

pub const DC: u8 = 0;
pub const VERTICAL: u8 = 1;
pub const HORIZONTAL: u8 = 2;
pub const D45: u8 = 3;
pub const D135: u8 = 4;
pub const D117: u8 = 5;
// 6 is D153, the last case of `square`
pub const D207: u8 = 7;
pub const D63: u8 = 8;
/// Left plus above minus corner.
pub const GRADIENT: u8 = 9;

/// The largest square.
const MAX: usize = 32;

/// The pixels around a square.
pub struct Edges {
    /// The corner, then the row above, up to twice as long as the square.
    pub above: [u8; 1 + 2 * MAX],
    pub left: [u8; MAX],
    pub has_above: bool,
    pub has_left: bool,
}

#[inline(always)]
fn avg2(a: u8, b: u8) -> u8 {
    ((a as u16 + b as u16 + 1) >> 1) as u8
}

#[inline(always)]
fn avg3(a: u8, b: u8, c: u8) -> u8 {
    ((a as u16 + 2 * b as u16 + c as u16 + 2) >> 2) as u8
}

/// Fill the `4 << size` square at the start of `dst`.
pub fn predict(size: u8, mode: u8, e: &Edges, dst: &mut [u8], stride: usize) {
    let s = 4 << size.min(3);
    let corner = e.above[0];
    let above = &e.above[1..];
    let (a, l) = (&above[..s], &e.left[..s]);
    let mut rows = dst.chunks_mut(stride).take(s).map(|r| &mut r[..s]);
    match mode {
        DC => {
            let sum = |v: &[u8]| v.iter().map(|&v| v as u32).sum::<u32>();
            let s = s as u32;
            let v = match (e.has_above, e.has_left) {
                (true, true) => (sum(a) + sum(l) + s) / (2 * s),
                (true, false) => (sum(a) + s / 2) / s,
                (false, true) => (sum(l) + s / 2) / s,
                (false, false) => 128,
            };
            rows.for_each(|r| r.fill(v as u8));
        }
        VERTICAL => rows.for_each(|r| r.copy_from_slice(a)),
        HORIZONTAL => rows.zip(l).for_each(|(r, &l)| r.fill(l)),
        GRADIENT => {
            for (r, &l) in rows.zip(l) {
                let d = l as i16 - corner as i16;
                for (r, &a) in r.iter_mut().zip(a) {
                    *r = (a as i16 + d).clamp(0, 255) as u8;
                }
            }
        }
        D45 => {
            // down along the row above and to the right
            let end = above[2 * s - 1];
            let mut v = [end; 2 * MAX];
            for x in 0..2 * s - 2 {
                v[x] = avg3(above[x], above[x + 1], above[x + 2]);
            }
            for (y, r) in rows.enumerate() {
                r.copy_from_slice(&v[y..y + s]);
            }
        }
        D63 => {
            let mut v = [[0; MAX]; 2];
            for x in 0..s {
                v[0][x] = avg2(above[x], above[x + 1]);
                v[1][x] = avg3(above[x], above[x + 1], above[x + 2]);
            }
            if s == 4 {
                // small squares look further along the row
                for (y, r) in rows.enumerate() {
                    for (x, r) in r.iter_mut().enumerate() {
                        let x = x + y / 2;
                        *r = if y % 2 == 0 {
                            avg2(above[x], above[x + 1])
                        } else {
                            avg3(above[x], above[x + 1], above[x + 2])
                        };
                    }
                }
                return;
            }
            for (y, r) in rows.enumerate() {
                let n = s - y / 2 - (y > 1) as usize;
                r[..n].copy_from_slice(&v[y % 2][y / 2..][..n]);
                r[n..].fill(a[s - 1]);
            }
        }
        D207 => {
            // the averages along the left column, two for each row
            let mut v = [l[s - 1]; 3 * MAX];
            for y in 0..s - 1 {
                v[2 * y] = avg2(l[y], l[y + 1]);
                v[2 * y + 1] = avg3(l[y], l[y + 1], l[(y + 2).min(s - 1)]);
            }
            for (y, r) in rows.enumerate() {
                r.copy_from_slice(&v[2 * y..2 * y + s]);
            }
        }
        D135 => {
            // around the corner, from the bottom left to the top right
            let mut b = [0; 2 * MAX + 1];
            for y in 0..s {
                b[s - 1 - y] = l[y];
            }
            b[s] = corner;
            b[s + 1..2 * s + 1].copy_from_slice(a);
            let mut v = [0; 2 * MAX];
            for x in 0..2 * s - 1 {
                v[x] = avg3(b[x], b[x + 1], b[x + 2]);
            }
            for (y, r) in rows.enumerate() {
                r.copy_from_slice(&v[s - 1 - y..][..s]);
            }
        }
        D117 => {
            // two rows from above, then each is the one two up, moved right
            // with the left column moving in
            let c = |i: usize| e.above[i];
            let mut v = [[0; 2 * MAX]; 2];
            for x in 0..s {
                v[0][MAX + x] = avg2(c(x), c(x + 1));
            }
            v[1][MAX] = avg3(l[0], corner, a[0]);
            for x in 1..s {
                v[1][MAX + x] = avg3(c(x - 1), c(x), c(x + 1));
            }
            let from = |y: usize| if y == 0 { corner } else { l[y - 1] };
            for y in 2..s {
                let side = avg3(from(y - 2), from(y - 1), from(y));
                v[y % 2][MAX - y / 2] = side;
            }
            for (y, r) in rows.enumerate() {
                r.copy_from_slice(&v[y % 2][MAX - y / 2..][..s]);
            }
        }
        _ => {
            // D153: two columns from the left, then the row above
            let from = |y: usize| if y == 0 { corner } else { l[y - 1] };
            let mut v = [0; 3 * MAX];
            for y in 0..s {
                let at = 2 * (s - 1 - y);
                v[at] = avg2(from(y), l[y]);
                v[at + 1] = if y == 0 {
                    avg3(l[0], corner, a[0])
                } else {
                    avg3(from(y - 1), from(y), l[y])
                };
            }
            for x in 0..s - 2 {
                v[2 * s + x] = avg3(e.above[x], a[x], a[x + 1]);
            }
            for y in 0..s {
                let r = rows.next().unwrap();
                r.copy_from_slice(&v[2 * (s - 1 - y)..][..s]);
            }
        }
    }
}
