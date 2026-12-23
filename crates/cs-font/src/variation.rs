//! OpenType font variations: axes (`fvar`, `avar`), glyph deltas (`gvar`)
//! and item variation stores (`HVAR`, CFF2).
//!
//! Coordinates are normalized to -1..=1 (F2Dot14 in the file, `f32` here),
//! one per axis; an empty list is the default instance.

use crate::bytes::{i16_at, u16_at, u32_at, u8_at, Reader};

fn f2dot14(v: i16) -> f32 {
    v as f32 / 16384.0
}

#[derive(Clone, Debug, PartialEq)]
pub struct Axis {
    pub tag: [u8; 4],
    pub min: f32,
    pub default: f32,
    pub max: f32,
}

pub(crate) fn axes(fvar: &[u8]) -> Option<Vec<Axis>> {
    let start = u16_at(fvar, 4)? as usize;
    let count = u16_at(fvar, 8)? as usize;
    let size = u16_at(fvar, 10)? as usize;
    let fixed = |o| Some(u32_at(fvar, o)? as i32 as f32 / 65536.0);
    (0..count.min(64))
        .map(|i| {
            let o = start + i * size;
            let (min, default, max) = (fixed(o + 4)?, fixed(o + 8)?, fixed(o + 12)?);
            Some(Axis {
                tag: fvar.get(o..o + 4)?.try_into().ok()?,
                min: min.min(default),
                default,
                max: max.max(default),
            })
        })
        .collect()
}

/// Normalized coordinates for `settings` (user-space axis values; an axis
/// not named stays at its default). Empty when that is the default instance.
pub(crate) fn normalize(
    axes: &[Axis],
    avar: Option<&[u8]>,
    settings: &[([u8; 4], f32)],
) -> Vec<f32> {
    let mut coords: Vec<f32> = axes
        .iter()
        .map(|a| {
            let set = settings.iter().rev().find(|(t, _)| *t == a.tag);
            let v = set.map_or(a.default, |s| s.1).clamp(a.min, a.max);
            let span = if v < a.default {
                a.default - a.min
            } else {
                a.max - a.default
            };
            if span > 0.0 {
                (v - a.default) / span
            } else {
                0.0
            }
        })
        .collect();
    if let Some(t) = avar {
        let _ = apply_avar(t, &mut coords);
    }
    for c in &mut coords {
        *c = (*c * 16384.0).round() / 16384.0;
    }
    if coords.iter().all(|&c| c == 0.0) {
        coords.clear();
    }
    coords
}

fn apply_avar(t: &[u8], coords: &mut [f32]) -> Option<()> {
    let mut r = Reader::at(t, 6);
    let n = r.u16()? as usize;
    for c in coords.iter_mut().take(n) {
        let pairs = r.u16()? as usize;
        let mut prev = (-1.0, -1.0);
        let mut out = None;
        for _ in 0..pairs {
            let (from, to) = (f2dot14(r.i16()?), f2dot14(r.i16()?));
            if out.is_none() && *c <= from {
                out = Some(if from > prev.0 {
                    prev.1 + (to - prev.1) * (*c - prev.0) / (from - prev.0)
                } else {
                    to
                });
            }
            prev = (from, to);
        }
        if let Some(v) = out {
            *c = v.clamp(-1.0, 1.0);
        }
    }
    Some(())
}

/// How much one region axis (start, peak, end) contributes at `coord`.
fn axis_scalar(coord: f32, start: f32, peak: f32, end: f32) -> f32 {
    if peak == 0.0 || coord == peak || start > peak || peak > end || (start < 0.0 && end > 0.0) {
        1.0
    } else if coord <= start || coord >= end {
        0.0
    } else if coord < peak {
        (coord - start) / (peak - start)
    } else {
        (end - coord) / (end - peak)
    }
}

// ---------------------------------------------------- item variation store

/// The scalar of every region of data set `index`, at `coords`.
pub(crate) fn region_scalars(store: &[u8], index: usize, coords: &[f32]) -> Option<Vec<f32>> {
    let regions = store.get(u32_at(store, 2)? as usize..)?;
    let axes = coords.len();
    if u16_at(regions, 0)? as usize != axes {
        return None;
    }
    let data = item_data(store, index)?;
    (0..u16_at(data, 4)? as usize)
        .map(|i| {
            let region = u16_at(data, 6 + 2 * i)? as usize;
            let mut s = 1.0;
            for a in 0..axes {
                let o = 4 + (region * axes + a) * 6;
                let v = |k| i16_at(regions, o + k).map(f2dot14);
                s *= axis_scalar(coords[a], v(0)?, v(2)?, v(4)?);
            }
            Some(s)
        })
        .collect()
}

fn item_data(store: &[u8], index: usize) -> Option<&[u8]> {
    if index >= u16_at(store, 6)? as usize {
        return None;
    }
    store.get(u32_at(store, 8 + 4 * index)? as usize..)
}

/// The delta of item (`outer`, `inner`) at `coords`.
pub(crate) fn item_delta(store: &[u8], outer: usize, inner: usize, coords: &[f32]) -> Option<f32> {
    let data = item_data(store, outer)?;
    if inner >= u16_at(data, 0)? as usize {
        return None;
    }
    let word_field = u16_at(data, 2)?;
    let (long, words) = (word_field & 0x8000 != 0, (word_field & 0x7FFF) as usize);
    let regions = u16_at(data, 4)? as usize;
    let words = words.min(regions);
    let unit = if long { 2 } else { 1 };
    let row = unit * (regions + words);
    let mut r = Reader::at(data, 6 + 2 * regions + row * inner);
    let mut sum = 0.0;
    for (i, s) in region_scalars(store, outer, coords)?.iter().enumerate() {
        let d = match (long, i < words) {
            (true, true) => r.u32()? as i32 as f32,
            (false, false) => r.u8()? as i8 as f32,
            _ => r.i16()? as f32,
        };
        sum += s * d;
    }
    Some(sum)
}

/// The change of glyph `gid`'s advance at `coords`, from `HVAR`.
pub(crate) fn advance_delta(hvar: &[u8], gid: u16, coords: &[f32]) -> Option<f32> {
    let store = hvar.get(u32_at(hvar, 4)? as usize..)?;
    let map = u32_at(hvar, 8)? as usize;
    let (mut outer, mut inner) = (0, gid as usize);
    if map != 0 {
        let m = hvar.get(map..)?;
        let entry = u8_at(m, 1)?;
        let (count, start) = if u8_at(m, 0)? == 0 {
            (u16_at(m, 2)? as usize, 4)
        } else {
            (u32_at(m, 2)? as usize, 6)
        };
        let size = (entry >> 4 & 3) as usize + 1;
        let i = inner.min(count.checked_sub(1)?);
        let bytes = Reader::at(m, start + i * size).take(size)?;
        let v = bytes.iter().fold(0usize, |v, &b| v << 8 | b as usize);
        let bits = (entry & 15) + 1;
        (outer, inner) = (v >> bits, v & ((1 << bits) - 1));
    }
    item_delta(store, outer, inner, coords)
}

// ------------------------------------------------------------------- gvar

/// Point numbers of a tuple; `None` means every point.
fn packed_points(r: &mut Reader) -> Option<Option<Vec<u16>>> {
    let b = r.u8()? as usize;
    let count = if b & 0x80 != 0 {
        (b & 0x7F) << 8 | r.u8()? as usize
    } else {
        b
    };
    if count == 0 {
        return Some(None);
    }
    let mut out = Vec::with_capacity(count);
    let mut p = 0u16;
    while out.len() < count {
        let c = r.u8()?;
        for _ in 0..(c & 0x7F) + 1 {
            let d = if c & 0x80 != 0 {
                r.u16()?
            } else {
                r.u8()? as u16
            };
            p = p.wrapping_add(d);
            out.push(p);
        }
    }
    out.truncate(count);
    Some(Some(out))
}

fn packed_deltas(r: &mut Reader, count: usize) -> Option<Vec<f32>> {
    let mut out = Vec::with_capacity(count);
    while out.len() < count {
        let c = r.u8()?;
        for _ in 0..(c & 0x3F) + 1 {
            out.push(match c >> 6 {
                0 => r.u8()? as i8 as f32,
                1 => r.i16()? as f32,
                2 => 0.0,
                _ => r.u32()? as i32 as f32,
            });
        }
    }
    out.truncate(count);
    Some(out)
}

/// Move the points of glyph `gid` to where `coords` puts them. `points`
/// ends with the four phantom points; `ends` holds the last point of each
/// contour (empty for a composite glyph, whose points are its components'
/// offsets).
pub(crate) fn vary_glyph(
    gvar: &[u8],
    gid: u16,
    coords: &[f32],
    points: &mut [(f32, f32)],
    ends: &[usize],
) -> Option<()> {
    let axes = coords.len();
    let shared_count = u16_at(gvar, 6)? as usize;
    let shared = u32_at(gvar, 8)? as usize;
    if u16_at(gvar, 4)? as usize != axes || gid >= u16_at(gvar, 12)? {
        return None;
    }
    let array = u32_at(gvar, 16)? as usize;
    let offset = |i: usize| -> Option<usize> {
        Some(if u16_at(gvar, 14)? & 1 != 0 {
            u32_at(gvar, 20 + 4 * i)? as usize
        } else {
            u16_at(gvar, 20 + 2 * i)? as usize * 2
        })
    };
    let (a, b) = (offset(gid as usize)?, offset(gid as usize + 1)?);
    if a >= b {
        return Some(()); // this glyph does not vary
    }
    let d = gvar.get(array + a..array + b)?;
    let mut header = Reader::new(d);
    let count = header.u16()?;
    let mut data = Reader::at(d, header.u16()? as usize);
    let shared_points = if count & 0x8000 != 0 {
        packed_points(&mut data)?
    } else {
        None
    };
    // a hostile font could ask for hours of work in a few bytes
    if (count & 0xFFF) as usize * points.len() > 1 << 25 {
        return None;
    }
    let original = points.to_vec();
    for _ in 0..count & 0xFFF {
        let size = header.u16()? as usize;
        let index = header.u16()?;
        let tuple = |r: &mut Reader| -> Option<Vec<f32>> {
            (0..axes).map(|_| r.i16().map(f2dot14)).collect()
        };
        let peak = if index & 0x8000 != 0 {
            tuple(&mut header)?
        } else {
            let i = (index & 0xFFF) as usize;
            if i >= shared_count {
                return None;
            }
            tuple(&mut Reader::at(gvar, shared + i * axes * 2))?
        };
        let region = if index & 0x4000 != 0 {
            Some((tuple(&mut header)?, tuple(&mut header)?))
        } else {
            None
        };
        let mut scalar = 1.0;
        for (i, &p) in peak.iter().enumerate() {
            let (start, end) = match &region {
                Some((s, e)) => (s[i], e[i]),
                None => (p.min(0.0), p.max(0.0)),
            };
            scalar *= axis_scalar(coords[i], start, p, end);
        }
        let mut r = Reader::new(data.take(size)?);
        if scalar == 0.0 {
            continue;
        }
        let private = if index & 0x2000 != 0 {
            Some(packed_points(&mut r)?)
        } else {
            None
        };
        match private.as_ref().unwrap_or(&shared_points) {
            None => {
                let dx = packed_deltas(&mut r, points.len())?;
                let dy = packed_deltas(&mut r, points.len())?;
                for (p, (dx, dy)) in points.iter_mut().zip(dx.iter().zip(&dy)) {
                    p.0 += scalar * dx;
                    p.1 += scalar * dy;
                }
            }
            Some(which) => {
                let dx = packed_deltas(&mut r, which.len())?;
                let dy = packed_deltas(&mut r, which.len())?;
                let mut moved: Vec<Option<(f32, f32)>> = vec![None; points.len()];
                for (&i, (&dx, &dy)) in which.iter().zip(dx.iter().zip(&dy)) {
                    if let Some(m) = moved.get_mut(i as usize) {
                        let m = m.get_or_insert((0.0, 0.0));
                        *m = (m.0 + dx, m.1 + dy);
                    }
                }
                let mut start = 0;
                for &end in ends {
                    interpolate(&original[start..=end], &mut moved[start..=end]);
                    start = end + 1;
                }
                for (p, m) in points.iter_mut().zip(&moved) {
                    if let Some((dx, dy)) = m {
                        p.0 += scalar * dx;
                        p.1 += scalar * dy;
                    }
                }
            }
        }
    }
    Some(())
}

/// Infer the deltas of a contour's untouched points from the nearest
/// touched ones on either side.
fn interpolate(points: &[(f32, f32)], moved: &mut [Option<(f32, f32)>]) {
    let touched: Vec<usize> = (0..moved.len()).filter(|&i| moved[i].is_some()).collect();
    if touched.is_empty() {
        return;
    }
    let n = points.len();
    for (k, &a) in touched.iter().enumerate() {
        let b = touched[(k + 1) % touched.len()];
        let (Some(da), Some(db)) = (moved[a], moved[b]) else {
            continue;
        };
        let mut i = (a + 1) % n;
        while i != b && moved[i].is_none() {
            moved[i] = Some((
                infer(points[i].0, (points[a].0, da.0), (points[b].0, db.0)),
                infer(points[i].1, (points[a].1, da.1), (points[b].1, db.1)),
            ));
            i = (i + 1) % n;
        }
    }
}

/// One coordinate of [`interpolate`]: `a` and `b` are (position, delta).
fn infer(v: f32, a: (f32, f32), b: (f32, f32)) -> f32 {
    let (lo, hi) = if a.0 <= b.0 { (a, b) } else { (b, a) };
    if lo.0 == hi.0 {
        if a.1 == b.1 {
            a.1
        } else {
            0.0
        }
    } else if v <= lo.0 {
        lo.1
    } else if v >= hi.0 {
        hi.1
    } else {
        lo.1 + (hi.1 - lo.1) * (v - lo.0) / (hi.0 - lo.0)
    }
}
