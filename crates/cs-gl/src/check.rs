//! What goes together: which formats, types and data a call accepts.

use crate::texture::{Format, Kind};

/// The format and types that go with a sized format of WebGL 2.
fn sized(internal: u32) -> Option<(u32, &'static [u32])> {
    const B: u32 = 0x1400;
    const UB: u32 = 0x1401;
    const S: u32 = 0x1402;
    const US: u32 = 0x1403;
    const I: u32 = 0x1404;
    const UI: u32 = 0x1405;
    const F: u32 = 0x1406;
    const H: u32 = 0x140b;
    let int = |i: u32| [0x8d94, 0x8228, 0x8d98, 0x8d99][i as usize];
    Some(match internal {
        0x8229 => (0x1903, &[UB]),
        0x822b => (0x8227, &[UB]),
        0x8051 | 0x8c41 => (0x1907, &[UB]),
        0x8058 | 0x8c43 => (0x1908, &[UB]),
        0x8d62 => (0x1907, &[UB, 0x8363]),
        0x8056 => (0x1908, &[UB, 0x8033]),
        0x8057 => (0x1908, &[UB, 0x8034, 0x8368]),
        0x8059 => (0x1908, &[0x8368]),
        0x906f => (0x8d99, &[0x8368]),
        0x8f94 => (0x1903, &[B]),
        0x8f95 => (0x8227, &[B]),
        0x8f96 => (0x1907, &[B]),
        0x8f97 => (0x1908, &[B]),
        0x822d => (0x1903, &[H, F]),
        0x822e => (0x1903, &[F]),
        0x822f => (0x8227, &[H, F]),
        0x8230 => (0x8227, &[F]),
        0x881b => (0x1907, &[H, F]),
        0x8815 => (0x1907, &[F]),
        0x881a => (0x1908, &[H, F]),
        0x8814 => (0x1908, &[F]),
        0x8c3a => (0x1907, &[0x8c3b, H, F]),
        0x8c3d => (0x1907, &[0x8c3e, H, F]),
        0x8231 => (int(0), &[B]),
        0x8232 => (int(0), &[UB]),
        0x8233 => (int(0), &[S]),
        0x8234 => (int(0), &[US]),
        0x8235 => (int(0), &[I]),
        0x8236 => (int(0), &[UI]),
        0x8237 => (int(1), &[B]),
        0x8238 => (int(1), &[UB]),
        0x8239 => (int(1), &[S]),
        0x823a => (int(1), &[US]),
        0x823b => (int(1), &[I]),
        0x823c => (int(1), &[UI]),
        0x8d8f => (int(2), &[B]),
        0x8d7d => (int(2), &[UB]),
        0x8d89 => (int(2), &[S]),
        0x8d77 => (int(2), &[US]),
        0x8d83 => (int(2), &[I]),
        0x8d71 => (int(2), &[UI]),
        0x8d8e => (int(3), &[B]),
        0x8d7c => (int(3), &[UB]),
        0x8d88 => (int(3), &[S]),
        0x8d76 => (int(3), &[US]),
        0x8d82 => (int(3), &[I]),
        0x8d70 => (int(3), &[UI]),
        0x81a5 => (0x1902, &[US, UI]),
        0x81a6 => (0x1902, &[UI]),
        0x8cac => (0x1902, &[F]),
        0x88f0 => (0x84f9, &[0x84fa]),
        0x8cad => (0x84f9, &[0x8dad]),
        _ => return None,
    })
}

/// Do data of `format` and `ty` go into a texture of `internal`?
pub fn goes(internal: u32, format: u32, ty: u32, version: u32) -> bool {
    if let (2, Some((f, types))) = (version, sized(internal)) {
        return f == format && types.contains(&ty);
    }
    if internal != format {
        return false;
    }
    let half = if version == 2 { 0x140b } else { 0x8d61 };
    let plain = ty == 0x1401 || ty == 0x1406 || ty == half;
    match format {
        0x1906 | 0x1909 | 0x190a => plain,
        0x1907 => plain || ty == 0x8363,
        0x1908 => plain || matches!(ty, 0x8033 | 0x8034),
        0x1902 => matches!(ty, 0x1403 | 0x1405),
        0x84f9 => ty == 0x84fa,
        _ => false,
    }
}

/// Is `format` (or `ty`) one that this version of WebGL knows at all?
pub fn format_known(format: u32, version: u32) -> bool {
    match format {
        0x1902 | 0x1906..=0x190a | 0x84f9 => true,
        0x1903 | 0x8227 | 0x8228 | 0x8d94 | 0x8d98 | 0x8d99 => version == 2,
        _ => false,
    }
}

pub fn type_known(ty: u32, version: u32) -> bool {
    match ty {
        0x1401 | 0x1403 | 0x1405 | 0x1406 | 0x8033 | 0x8034 | 0x8363 | 0x84fa => true,
        0x8d61 => version == 1,
        0x1400 | 0x1402 | 0x1404 | 0x140b | 0x8368 | 0x8c3b | 0x8c3e | 0x8dad => version == 2,
        _ => false,
    }
}

pub fn internal_known(internal: u32, version: u32) -> bool {
    format_known(internal, 1) || version == 2 && sized(internal).is_some()
}

/// Can one draw on pictures of this format? `floats`: also numbers beyond 1.
pub fn renderable(f: &Format, internal: u32, floats: bool, version: u32) -> bool {
    if f.gray || (0x8f94..=0x8f97).contains(&internal) {
        return false;
    }
    let rgb = f.has[2] && !f.has[3];
    match f.kind {
        Kind::Depth => false,
        Kind::U8 => !(f.srgb && rgb),
        Kind::F32 => floats && (version == 1 || !rgb || internal == 0x8c3a),
        _ => !rgb,
    }
}

/// The formats of renderbuffers.
pub fn buffer_known(internal: u32, version: u32) -> bool {
    match internal {
        0x8056 | 0x8057 | 0x8d62 | 0x81a5 | 0x8d48 | 0x84f9 | 0x881a | 0x8814 => true,
        0x8c3d | 0x8f94..=0x8f97 | 0x8c41 | 0x881b | 0x8815 => false,
        0x8d8f | 0x8d7d | 0x8d89 | 0x8d77 | 0x8d83 | 0x8d71 => false,
        _ => version == 2 && sized(internal).is_some(),
    }
}

/// Bits of the channels of a picture that is kept with 8 bits each: what
/// is uploaded as `ty` or into `internal` has no more of them.
pub fn coarse(internal: u32, ty: u32) -> Option<[u32; 4]> {
    match (internal, ty) {
        (0x8056, _) | (0x1908, 0x8033) => Some([4; 4]),
        (0x8057, _) | (0x1908, 0x8034) => Some([5, 5, 5, 1]),
        (0x8d62, _) | (0x1907, 0x8363) => Some([5, 6, 5, 8]),
        _ => None,
    }
}

/// Kinds of the bytes of a view that go with a type: elements of how many
/// bytes.
pub fn element(ty: u32) -> usize {
    match ty {
        0x1400 | 0x1401 => 1,
        0x1402 | 0x1403 | 0x140b | 0x8d61 | 0x8033 | 0x8034 | 0x8363 => 2,
        _ => 4,
    }
}
