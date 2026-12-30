//! Pixels in and out: uploads, reading back, copies and blits.

use super::*;

/// What of a rectangle lies in a picture: where it starts there, how far
/// in the rectangle that is, and the size.
struct Part {
    from: [usize; 2],
    skip: [usize; 2],
    size: [usize; 2],
}

fn part(x: i32, y: i32, w: u32, h: u32, pw: u32, ph: u32) -> Part {
    let one = |at: i32, n: u32, of: u32| {
        let (at, end) = (at as i64, at as i64 + n as i64);
        let from = at.clamp(0, of as i64);
        let to = end.clamp(from, of as i64);
        (from as usize, (from - at) as usize, (to - from) as usize)
    };
    let (a, b) = (one(x, w, pw), one(y, h, ph));
    if a.2 == 0 || b.2 == 0 {
        // (nothing: places far outside must not be used)
        let none = [0, 0];
        return Part {
            from: none,
            skip: none,
            size: none,
        };
    }
    Part {
        from: [a.0, b.0],
        skip: [a.1, b.1],
        size: [a.2, b.2],
    }
}

/// Alpha multiplied into the colours of `n` pixels.
fn multiply(s: &mut Store, at: usize, n: usize) {
    match s {
        Store::U8(v) => {
            for p in &mut v[at..at + n] {
                let a = p[3] as u32;
                for c in &mut p[..3] {
                    *c = ((*c as u32 * a + 127) / 255) as u8;
                }
            }
        }
        Store::F32(v) => {
            for p in &mut v[at..at + n] {
                *p = [p[0] * p[3], p[1] * p[3], p[2] * p[3], p[3]];
            }
        }
        _ => {}
    }
}

/// `v` as bits of `n` steps up to 1.
fn steps(v: f32, n: u32) -> u32 {
    (v.clamp(0.0, 1.0) * n as f32 + 0.5) as u32
}

/// The numbers of a pixel in `format`.
fn chosen(format: u32) -> &'static [usize] {
    match format {
        0x1903 | 0x8d94 => &[0],
        0x8227 | 0x8228 => &[0, 1],
        0x1907 | 0x8d98 => &[0, 1, 2],
        _ => &[0, 1, 2, 3],
    }
}

impl Gl {
    pub(super) fn option(&self, name: u32, default: i32) -> i32 {
        self.store.get(&name).copied().unwrap_or(default)
    }

    /// May data of this kind be given? The error if not.
    fn data_wrong(&self, target: u32, internal: u32, fmt: u32, ty: u32) -> Option<u32> {
        let v = self.version;
        let ext = |ty: u32| match ty {
            0x1406 => self.ext("OES_texture_float"),
            0x8d61 => self.ext("OES_texture_half_float"),
            0x84fa => self.ext("WEBGL_depth_texture"),
            _ => true,
        };
        let deep = matches!(fmt, 0x1902 | 0x84f9);
        if !check::internal_known(internal, v) {
            return Some(if v == 1 { ENUM } else { VALUE });
        }
        if !check::format_known(fmt, v) || !check::type_known(ty, v) || !ext(ty) {
            return Some(ENUM);
        }
        if deep && !self.ext("WEBGL_depth_texture") {
            return Some(ENUM);
        }
        if !check::goes(internal, fmt, ty, v)
            || deep && (target == 0x806f || v == 1 && target != 0xde1)
        {
            return Some(OPERATION);
        }
        None
    }

    /// Is this a size that level `l` may have?
    fn fits(&self, target: u32, l: usize, w: u32, h: u32) -> bool {
        let odd = !w.is_power_of_two() && w > 0 || !h.is_power_of_two() && h > 0;
        l <= MAX_SIDE.ilog2() as usize
            && w.max(h) <= MAX_SIDE >> l
            && !(self.version == 1 && l > 0 && odd)
            && !((0x8515..0x851b).contains(&target) && w != h)
    }

    pub(super) fn upload(&mut self, m: M, a: &Args) -> Ret {
        let target = a.u(0);
        let sub = matches!(m, M::texSubImage2D | M::texSubImage3D);
        let deep = matches!(m, M::texImage3D | M::texSubImage3D);
        let known = match deep {
            true => matches!(target, 0x806f | 0x8c1a),
            false => matches!(target, 0xde1 | 0x8515..=0x851a),
        };
        if !known {
            return self.fail(ENUM);
        }
        let Some(o) = self.texture(target) else {
            return self.fail(OPERATION);
        };
        let face = target.wrapping_sub(0x8515) as usize;
        let face = if face < 6 { face } else { 0 };
        let level = a.u(1) as usize;
        // the picture is last, its size may be left out
        let image = a.0.iter().position(|v| matches!(v, Arg::Image(..)));
        let short = image == Some(5) && !sub || image == Some(6) && sub && !deep;
        let mut k = 2;
        let mut internal = 0;
        if !sub {
            internal = a.u(2);
            k = 3;
        }
        let mut at = [0; 3];
        if sub {
            for v in at.iter_mut().take(if deep { 3 } else { 2 }) {
                *v = a.u(k);
                k += 1;
            }
        }
        let (mut w, mut h, mut d) = (0, 0, 1);
        if !short {
            (w, h) = (a.u(k), a.u(k + 1));
            k += 2;
            if deep {
                d = a.u(k);
                k += 1;
            }
            if !sub {
                if a.i(k) != 0 {
                    return self.fail(VALUE);
                }
                k += 1;
            }
        } else if let Some(Arg::Image(iw, ih, ..)) = image.map(|i| &a.0[i]) {
            (w, h) = (*iw, *ih);
        }
        let (fmt, ty) = (a.u(k), a.u(k + 1));
        if self.version == 1 && !sub && level > 0 && matches!(fmt, 0x1902 | 0x84f9) {
            return self.fail(OPERATION);
        }
        if !self.fits(target, level, w, h) && !sub || w.max(h).max(d) > MAX_SIDE || level > 12 {
            return self.fail(VALUE);
        }
        let mut t = o.data.borrow_mut();
        let kind = if sub {
            let Some(l) = t.level(face, level) else {
                return self.fail(OPERATION);
            };
            if [(0, w, l.w), (1, h, l.h), (2, d, l.d)]
                .iter()
                .any(|(i, n, max)| at[*i] as u64 + *n as u64 > *max as u64)
            {
                return self.fail(VALUE);
            }
            if let Some(e) = self.data_wrong(target, l.internal, fmt, ty) {
                return self.fail(e);
            }
            // (one without a size keeps the type it was made with)
            let same = ty == l.ty || (l.ty, ty) == (0x140b, 0x1406);
            let deep = l.format.kind == Kind::Depth;
            if l.internal == fmt && !same || deep && self.version == 1 {
                return self.fail(OPERATION);
            }
            l.format
        } else {
            if let Some(e) = self.data_wrong(target, internal, fmt, ty) {
                return self.fail(e);
            }
            let Some(f) = format(internal, ty) else {
                return self.fail(VALUE);
            };
            if t.fixed {
                return self.fail(OPERATION);
            }
            f
        };

        // the data, checked before anything changes
        let raw = matches!(image.map(|i| &a.0[i]), Some(Arg::Image(.., true)));
        let flip = !raw && self.option(0x9240, 0) != 0;
        let times = !raw && self.option(0x9241, 0) != 0;
        let from_buffer = self.buffers.get(&0x88ec).cloned();
        let held = from_buffer.as_ref().map(|b| b.data.borrow());
        let skip = [0x0cf4, 0x0cf3, 0x806d].map(|s| self.option(s, 0).max(0) as usize);
        let mut row = self.option(0x0cf2, 0).max(0) as usize;
        if row == 0 {
            row = w as usize;
        }
        let align = self.option(0x0cf5, 4).clamp(1, 8) as usize;
        // a picture's height: it is turned as a whole, data piece by piece
        let mut whole = None;
        let mut data: &[u8] = &[];
        let (mut size, mut from) = (0, 0);
        let (mut stride, mut as_kind) = (0, (fmt, ty));
        let what = image.map(|i| &a.0[i]).or(a.0.get(k + 2));
        let mut empty = false;
        match what {
            Some(Arg::Image(..) | Arg::Bytes(..)) if held.is_some() => {
                return self.fail(OPERATION);
            }
            Some(Arg::Image(iw, ih, px, _)) => {
                // (rows of a picture are as long as it is)
                if skip[0] + w as usize > *iw as usize {
                    return self.fail(OPERATION);
                }
                (data, size, stride) = (px, 4, *iw as usize * 4);
                as_kind = (0x1908, 0x1401);
                whole = Some(*ih as usize);
            }
            Some(Arg::Bytes(b, each)) => {
                if check::element(ty) != *each || ty == 0x8dad {
                    return self.fail(OPERATION);
                }
                from = (a.u(k + 3) as usize).saturating_mul(*each);
                data = b;
            }
            Some(Arg::Num(n)) => {
                let Some(b) = &held else {
                    return self.fail(OPERATION);
                };
                if *n < 0.0 {
                    return self.fail(VALUE);
                }
                from = *n as usize;
                if from % check::element(ty) != 0 || flip || times {
                    return self.fail(OPERATION);
                }
                data = &b.data;
            }
            _ if sub => return self.fail(VALUE),
            _ => empty = true,
        }
        if size == 0 {
            let Some((n, _)) = pixel_size(fmt, ty) else {
                return self.fail(ENUM);
            };
            size = n;
            stride = row.saturating_mul(n).next_multiple_of(align);
        }
        if !empty && self.version == 1 && kind.kind == Kind::Depth {
            return self.fail(OPERATION);
        }
        let tall = match self.option(0x806e, 0) {
            0 => h as usize,
            n => n.max(0) as usize,
        };
        let n = w as usize;
        // where a row starts
        let start = |y: usize, z: usize| {
            let line = match whole {
                None if flip => h as usize - 1 - y,
                _ => y,
            };
            let mut rows = (z + skip[2])
                .saturating_mul(tall)
                .saturating_add(line + skip[1]);
            if let Some(all) = whole.filter(|_| flip) {
                rows = all
                    .checked_sub(rows.saturating_add(1))
                    .unwrap_or(usize::MAX);
            }
            let at = rows.saturating_mul(stride).saturating_add(from);
            at.saturating_add(skip[0] * size)
        };
        let some = w > 0 && h > 0 && d > 0 && !empty;
        if some {
            let last = (0..d as usize).flat_map(|z| [start(0, z), start(h as usize - 1, z)]);
            let last = last.max().unwrap_or(0);
            if data.len() < last.saturating_add(n * size) {
                return self.fail(OPERATION);
            }
        }

        if !sub {
            let old = t.level(face, level).map_or(0, Level::bytes);
            let need = w as usize * h as usize * d as usize * kind.bytes();
            if !self.room(&o, t.bytes() - old + need) {
                return Ret::Undefined;
            }
            while t.faces[face].len() <= level {
                t.faces[face].push(None);
            }
            t.faces[face][level] = Some(Level::new(w, h, d, kind, internal, ty));
        }
        let Some(Some(l)) = t.faces[face].get_mut(level) else {
            return self.fail(OPERATION);
        };
        if !some {
            return Ret::Undefined;
        }
        let coarse = check::coarse(l.internal, l.ty);
        for z in 0..d as usize {
            for y in 0..h as usize {
                let start = start(y, z);
                let Some(src) = data.get(start..start + n * size) else {
                    return self.fail(OPERATION);
                };
                let to = ((at[2] as usize + z) * l.h as usize + at[1] as usize + y) * l.w as usize
                    + at[0] as usize;
                unpack(&mut l.store, to, n, src, as_kind.0, as_kind.1);
                if times {
                    multiply(&mut l.store, to, n);
                }
                if let (Some(bits), Store::U8(v)) = (coarse, &mut l.store) {
                    for p in &mut v[to..to + n] {
                        *p = std::array::from_fn(|k| {
                            let max = (1 << bits[k]) - 1;
                            let v = steps(p[k] as f32 / 255.0, max);
                            to_u8(v as f32 / max as f32)
                        });
                    }
                }
                if ty == 0x84fa {
                    if let Some(s) = l.stencil.get_mut(to..to + n) {
                        s.iter_mut()
                            .zip(src.chunks_exact(4))
                            .for_each(|(s, p)| *s = p[0]);
                    }
                }
                if !l.format.has[3] || !l.format.has[1] || l.format.gray {
                    lack(&mut l.store, to, n, &l.format);
                }
            }
        }
        Ret::Undefined
    }

    /// The format and type that suit what is read best.
    pub(super) fn read_kind(&self) -> Option<(u32, u32)> {
        let Some(f) = &self.read_from else {
            return Some((0x1908, 0x1401));
        };
        let f = f.data.borrow();
        if f.status(self) != 0x8cd5 {
            return None;
        }
        let at = f.colors.get(f.read.wrapping_sub(0x8ce0) as usize)?;
        let (format, internal, ty) = at.about()?;
        let n = format.has.iter().filter(|h| **h).count();
        let names = if format.is_int() {
            [0x8d94, 0x8228, 0x8d99, 0x8d99]
        } else {
            [0x1903, 0x8227, 0x1908, 0x1908]
        };
        let ty = match (format.kind, internal) {
            (Kind::F32, 0x822d | 0x822f | 0x881a) => 0x140b,
            (Kind::F32, _) => 0x1406,
            (Kind::I32, 0x8231 | 0x8237 | 0x8d8e) => 0x1400,
            (Kind::I32, 0x8233 | 0x8239 | 0x8d88) => 0x1402,
            (Kind::I32, _) => 0x1404,
            (Kind::U32, 0x8232 | 0x8238 | 0x8d7c) => 0x1401,
            (Kind::U32, 0x8234 | 0x823a | 0x8d76) => 0x1403,
            (Kind::U32, _) => 0x1405,
            _ => ty,
        };
        let ty = match format.kind {
            Kind::U8 => 0x1401,
            _ if self.version == 1 => 0x1406,
            _ => ty,
        };
        let name = if self.version == 1 {
            0x1908
        } else {
            names[n.max(1) - 1]
        };
        Some((name, ty))
    }

    pub(super) fn read_pixels(&mut self, a: &Args) -> Ret {
        let (x, y, w, h) = (a.i(0), a.i(1), a.i(2), a.i(3));
        let (fmt, ty) = (a.u(4), a.u(5));
        let v = self.version;
        let gray = matches!(fmt, 0x1906 | 0x1909 | 0x190a);
        if !check::format_known(fmt, v)
            || !check::type_known(ty, v)
            || matches!(fmt, 0x1902 | 0x84f9)
            || matches!(ty, 0x84fa | 0x8dad)
        {
            return self.fail(ENUM);
        }
        if w < 0 || h < 0 {
            return self.fail(VALUE);
        }
        let complete = |f: &Ref<Framebuffer>| f.data.borrow().status(self) == 0x8cd5;
        if !self.read_from.as_ref().is_none_or(complete) {
            return self.fail(FRAMEBUFFER);
        }
        let (Some(best), Some((size, each))) = (self.read_kind(), pixel_size(fmt, ty)) else {
            return self.fail(OPERATION);
        };
        // where it goes
        let to_buffer = self.buffers.get(&0x88eb).cloned();
        let (room, from) = match (a.0.get(6), &to_buffer) {
            (Some(Arg::Num(n)), Some(b)) => {
                if *n < 0.0 {
                    return self.fail(VALUE);
                }
                if *n as usize % each != 0 {
                    return self.fail(OPERATION);
                }
                (b.data.borrow().data.len(), *n as usize)
            }
            (Some(Arg::Room(len, each, kind)), None) => {
                let ok = *kind == ty
                    || *kind == 0x1403 && check::element(ty) == 2
                    || *kind == 0x1405 && check::element(ty) == 4 && ty != 0x1406 && ty != 0x1404;
                if !ok {
                    return self.fail(OPERATION);
                }
                (*len, (a.u(7) as usize).saturating_mul(*each))
            }
            (None | Some(Arg::Null), None) => return self.fail(VALUE),
            _ => return self.fail(OPERATION),
        };
        let (w, h) = (w as usize, h as usize);
        let row = match self.option(0x0d02, 0) {
            0 => w,
            n => n as usize,
        };
        let skip = [0x0d04, 0x0d03].map(|s| self.option(s, 0) as usize);
        if skip[0] + w > row {
            return self.fail(OPERATION);
        }
        let align = self.option(0x0d05, 4) as usize;
        let stride = (row * size).next_multiple_of(align);
        let from = from.saturating_add(skip[1] * stride + skip[0] * size);
        if w > 0 && h > 0 {
            let end = (h - 1).saturating_mul(stride).saturating_add(w * size);
            if from.saturating_add(end) > room {
                return self.fail(OPERATION);
            }
        }
        let Some(t) = self.take(true) else {
            return self.fail(FRAMEBUFFER);
        };
        let mut out = Vec::new();
        let p = part(x, y, w as u32, h as u32, t.w, t.h);
        let mut good = false;
        if let Some((s, _, _, base)) = t.colors.iter().flatten().next() {
            // (whole numbers and others don't mix)
            let general = match s {
                Store::U8(_) => (0x1908, 0x1401),
                Store::F32(_) => (0x1908, 0x1406),
                Store::U32(_) if matches!(best.1, 0x1400 | 0x1402 | 0x1404) => (0x8d99, 0x1404),
                _ => (0x8d99, 0x1405),
            };
            good = !gray && ((fmt, ty) == general || (fmt, ty) == best);
            good |= matches!(s, Store::F32(_)) && fmt == 0x1908 && matches!(ty, 0x140b | 0x8d61);
            if good {
                out.reserve(p.size[0] * p.size[1] * size);
                let which = chosen(fmt);
                for j in 0..p.size[1] {
                    let at = base + (p.from[1] + j) * t.w as usize + p.from[0];
                    pack(s, at, p.size[0], which, ty, &mut out);
                }
            }
        }
        self.give(t, true);
        if !good {
            return self.fail(OPERATION);
        }
        let row = p.size[0] * size;
        let from = from + p.skip[1] * stride + p.skip[0] * size;
        if let Some(b) = to_buffer {
            let mut b = b.data.borrow_mut();
            for (i, r) in out.chunks_exact(row.max(1)).enumerate() {
                if let Some(to) = b.data.get_mut(from + i * stride..from + i * stride + row) {
                    to.copy_from_slice(r);
                }
            }
            return Ret::Undefined;
        }
        Ret::Into(6, from, out, row, stride)
    }

    pub(super) fn copy_texture(&mut self, m: M, a: &Args) -> Ret {
        let sub = m != M::copyTexImage2D;
        let (to, layer, from) = match m {
            M::copyTexSubImage3D => ([a.i(2), a.i(3)], a.i(4), 5),
            M::copyTexSubImage2D => ([a.i(2), a.i(3)], 0, 4),
            _ => ([0, 0], 0, 3),
        };
        let target = a.u(0);
        let known = match m {
            M::copyTexSubImage3D => matches!(target, 0x806f | 0x8c1a),
            _ => matches!(target, 0xde1 | 0x8515..=0x851a),
        };
        let internal = a.u(2);
        if !known || !sub && !check::internal_known(internal, self.version) {
            return self.fail(ENUM);
        }
        let (x, y, w, h) = (a.i(from), a.i(from + 1), a.u(from + 2), a.u(from + 3));
        let level = a.u(1) as usize;
        let bad = !sub && (!self.fits(target, level, w, h) || a.i(7) != 0);
        if w.max(h) > MAX_SIDE || level > 12 || to[0] < 0 || to[1] < 0 || layer < 0 || bad {
            return self.fail(VALUE);
        }
        let Some(o) = self.texture(target) else {
            return self.fail(OPERATION);
        };
        let face = target.wrapping_sub(0x8515) as usize;
        let face = if face < 6 { face } else { 0 };
        let new = {
            let t = o.data.borrow();
            match (sub, t.level(face, level)) {
                (true, None) => return self.fail(OPERATION),
                (true, Some(l)) => {
                    let end = |a: i32, n: u32, max: u32| a as i64 + n as i64 > max as i64;
                    if end(to[0], w, l.w) || end(to[1], h, l.h) || layer as u32 >= l.d {
                        return self.fail(VALUE);
                    }
                    l.format
                }
                _ if t.fixed => return self.fail(OPERATION),
                _ => match format(internal, 0x1401) {
                    Some(f) => f,
                    None => return self.fail(ENUM),
                },
            }
        };
        // (a picture isn't copied into itself)
        if let Some(f) = self.read_from.clone() {
            let f = f.data.borrow();
            let i = f.read.wrapping_sub(0x8ce0) as usize;
            if let Some(Attached::Tex(t, fa, l, z)) = f.colors.get(i) {
                if Rc::ptr_eq(t, &o) && (*fa, *l) == (face, level) && (*z == layer as usize || !sub)
                {
                    return self.fail(OPERATION);
                }
            }
        }
        let Some(t) = self.take(true) else {
            return self.fail(FRAMEBUFFER);
        };
        let p = part(x, y, w, h, t.w, t.h);
        let found = t
            .colors
            .iter()
            .flatten()
            .next()
            .and_then(|(s, has, f, base)| {
                // what is wanted must be there
                let need = match (new.gray, new.has) {
                    (true, [true, _, _, a]) => [true, false, false, a],
                    (_, h) => h,
                };
                let ok = (0..4).all(|k| has[k] || !need[k]);
                let small = |k| matches!(k, Kind::U8 | Kind::F32);
                let both = f.kind == new.kind || !sub && small(f.kind) && small(new.kind);
                if !ok || !both || f.srgb != new.srgb {
                    return None;
                }
                let mut out = Store::new(f.kind, p.size[0] * p.size[1]);
                for j in 0..p.size[1] {
                    let at = base + (p.from[1] + j) * t.w as usize + p.from[0];
                    out.copy(j * p.size[0], s, at, p.size[0]);
                }
                Some((out, *f))
            });
        self.give(t, true);
        let Some((s, f)) = found else {
            return self.fail(OPERATION);
        };
        let mut t = o.data.borrow_mut();
        if !sub {
            let new = Format {
                kind: f.kind,
                ..new
            };
            let old = t.level(face, level).map_or(0, Level::bytes);
            let need = w as usize * h as usize * new.bytes();
            if !self.room(&o, t.bytes() - old + need) {
                return Ret::Undefined;
            }
            while t.faces[face].len() <= level {
                t.faces[face].push(None);
            }
            t.faces[face][level] = Some(Level::new(w, h, 1, new, internal, 0x1401));
        }
        let Some(Some(d)) = t.faces[face].get_mut(level) else {
            return Ret::Undefined;
        };
        for j in 0..p.size[1] {
            let row = layer as usize * d.h as usize + to[1] as usize + p.skip[1] + j;
            let at = row * d.w as usize + to[0] as usize + p.skip[0];
            d.store.copy(at, &s, j * p.size[0], p.size[0]);
            lack(&mut d.store, at, p.size[0], &d.format);
        }
        Ret::Undefined
    }

    pub(super) fn blit(&mut self, a: &Args) -> Ret {
        let (bits, linear) = (a.u(8), a.u(9) == 0x2601);
        if bits & !0x4500 != 0 {
            return self.fail(VALUE);
        }
        if !matches!(a.u(9), 0x2600 | 0x2601) {
            return self.fail(ENUM);
        }
        if linear && bits & 0x500 != 0 {
            return self.fail(OPERATION);
        }
        if let (Some(x), Some(y)) = (self.read_from.clone(), self.draw_to.clone()) {
            let (x, y) = (x.data.borrow(), y.data.borrow());
            let i = x.read.wrapping_sub(0x8ce0) as usize;
            let on = |k: usize| match &y.draw {
                Some(d) => d.get(k).is_some_and(|d| *d != 0),
                None => k == 0,
            };
            let read = x.colors.get(i);
            let same = read.is_some_and(|r| (0..4).any(|k| on(k) && r.same(&y.colors[k])));
            if bits & 0x4000 != 0 && same
                || bits & 0x100 != 0 && x.depth.same(&y.depth)
                || bits & 0x400 != 0 && x.stencil.same(&y.stencil)
            {
                return self.fail(OPERATION);
            }
        } else if self.read_from.is_none() && self.draw_to.is_none() {
            return self.fail(OPERATION);
        }
        let status = |f: &Option<Ref<Framebuffer>>| {
            f.as_ref()
                .is_none_or(|f| f.data.borrow().status(self) == 0x8cd5)
        };
        if !status(&self.read_from) || !status(&self.draw_to) {
            return self.fail(FRAMEBUFFER);
        }
        // the pictures are taken out one after the other: what is in both
        // was refused above, but for planes that don't take part
        let Some(t) = self.take(true) else {
            return self.fail(FRAMEBUFFER);
        };
        let (w, h) = (t.w, t.h);
        let area = w as usize * h as usize;
        let mut from: Option<Level> = None;
        let (mut depth, mut stencil) = (None, None);
        let whole = |f: Format, s: &Store, base: usize| {
            let mut l = Level::new(w, h, 1, f, 0, 0);
            if s.len() >= base + area {
                l.store.copy(0, s, base, area);
            }
            l
        };
        if bits & 0x4000 != 0 {
            let c = t.colors.iter().flatten().next();
            from = c.map(|(s, _, f, base)| whole(*f, s, *base));
        }
        if let (true, Some((s, base))) = (bits & 0x100 != 0, &t.depth) {
            let f = format(0x1902, 0x1405).expect("there is");
            depth = Some(whole(f, s, *base));
        }
        if let (true, Some((s, base))) = (bits & 0x400 != 0, &t.stencil) {
            stencil = s.get(*base..*base + area).map(<[u8]>::to_vec);
        }
        self.give(t, true);
        let Some(mut t) = self.take(false) else {
            return self.fail(FRAMEBUFFER);
        };
        let c = self.clip(t.w, t.h);
        let kinds = |k: Kind| {
            if matches!(k, Kind::U8 | Kind::F32) {
                Kind::U8
            } else {
                k
            }
        };
        let good = from.as_ref().is_none_or(|l| {
            let to =
                |c: &(Store, [bool; 4], Format, usize)| kinds(c.2.kind) == kinds(l.format.kind);
            t.colors.iter().flatten().all(to) && !(linear && l.format.is_int())
        });
        if !good {
            self.give(t, false);
            return self.fail(OPERATION);
        }
        let s = [0, 1, 2, 3].map(|i| a.i(i) as f64);
        let d = [4, 5, 6, 7].map(|i| a.i(i) as f64);
        // for each column and row: where it comes from
        let line = |lo: i32, hi: i32, k: usize, n: u32| -> Vec<(i32, f64)> {
            let (a, b) = (d[k].min(d[k + 2]), d[k].max(d[k + 2]));
            let at = |v: i32| {
                let m = v as f64 + 0.5;
                let p = s[k] + (m - d[k]) / (d[k + 2] - d[k]) * (s[k + 2] - s[k]);
                (m > a && m < b && p >= 0.0 && p < n as f64).then_some((v, p))
            };
            (lo..hi).filter_map(at).collect()
        };
        let xs = line(c[0], c[2], 0, w);
        let ys = line(c[1], c[3], 1, h);
        let edge = [0, 1].map(|k| {
            let n = [w, h][k] as f64;
            (s[k].min(s[k + 2]).max(0.0), s[k].max(s[k + 2]).min(n))
        });
        let near = |p: f64, k: usize| {
            let v = (p - 0.5).clamp(edge[k].0, (edge[k].1 - 1.0).max(edge[k].0));
            let i = v.floor();
            let next = (i + 1.0).min(edge[k].1.ceil() - 1.0).max(i);
            (i as i32, next as i32, (v - i) as f32)
        };
        for (y, py) in &ys {
            let row = *y as usize * t.w as usize;
            let sy = *py as usize * w as usize;
            for (x, px) in &xs {
                let k = sy + *px as usize;
                let at = row + *x as usize;
                if let Some(l) = &from {
                    for (store, has, f, base) in t.colors.iter_mut().flatten() {
                        if !linear && f.kind == l.format.kind && f.srgb == l.format.srgb {
                            store.copy(*base + at, &l.store, k, 1);
                        } else {
                            let v = if linear {
                                let ((x0, x1, fx), (y0, y1, fy)) = (near(*px, 0), near(*py, 1));
                                let [a, b] = [y0, y1].map(|y| {
                                    let (a, b) = (l.texel(x0, y, 0), l.texel(x1, y, 0));
                                    [0, 1, 2, 3].map(|k| a[k] + (b[k] - a[k]) * fx)
                                });
                                [0, 1, 2, 3].map(|k| a[k] + (b[k] - a[k]) * fy)
                            } else {
                                l.texel(*px as i32, *py as i32, 0)
                            };
                            put(store, *base + at, v, f.srgb);
                        }
                        if !has[3] || !has[1] {
                            lack(store, *base + at, 1, f);
                        }
                    }
                }
                if let (Some(l), Some((to, base))) = (&depth, &mut t.depth) {
                    to.copy(*base + at, &l.store, k, 1);
                }
                if let (Some(s), Some((to, base))) = (&stencil, &mut t.stencil) {
                    if let Some(to) = to.get_mut(*base + at) {
                        *to = s[k];
                    }
                }
            }
        }
        self.give(t, false);
        Ret::Undefined
    }
}

fn put(s: &mut Store, at: usize, mut v: [f32; 4], srgb: bool) {
    match s {
        Store::U8(p) => {
            if srgb {
                v[..3].iter_mut().for_each(|c| *c = unlight(*c));
            }
            p[at] = v.map(to_u8);
        }
        Store::F32(p) => p[at] = v,
        _ => {}
    }
}

/// `n` pixels of `s` from `at` on, as bytes of `ty`.
fn pack(s: &Store, at: usize, n: usize, which: &[usize], ty: u32, out: &mut Vec<u8>) {
    if let (Store::U8(v), 0x1401, 4) = (s, ty, which.len()) {
        v[at..at + n].iter().for_each(|p| out.extend(p));
        return;
    }
    for i in at..at + n {
        match s {
            Store::U32(v) => {
                for k in which {
                    let v = v[i][*k].to_le_bytes();
                    out.extend(&v[..check::element(ty)]);
                }
            }
            Store::U8(v) => which.iter().for_each(|k| out.push(v[i][*k])),
            Store::F32(v) => {
                for k in which {
                    match ty {
                        0x1406 => out.extend(v[i][*k].to_le_bytes()),
                        0x140b | 0x8d61 => {
                            out.extend(crate::exec::to_half(v[i][*k]).to_le_bytes());
                        }
                        _ => out.push(to_u8(v[i][*k])),
                    }
                }
            }
            Store::Depth(_) => {}
        }
    }
}
