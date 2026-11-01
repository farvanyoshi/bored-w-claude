//! Decoders for our own output: used by unit tests and by the end-to-end
//! harness's virtual terminal ([`VirtualScreen`]) to "see" what a real
//! terminal would display.

use std::collections::HashMap;

use cs_codec::RgbaImage;

/// Decode one Sixel image (the whole `ESC P ... q ... ESC \` sequence, or
/// just the part after `q`). Returns width, height and RGBA pixels; pixels
/// never painted are transparent (alpha 0).
pub fn decode_sixel(data: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    let start = data.iter().position(|&b| b == b'q')? + 1;
    let body = &data[start..];
    let end = body.windows(2).position(|w| w == b"\x1b\\").unwrap_or(body.len());
    let body = &body[..end];
    let mut regs: HashMap<u32, [u8; 3]> = HashMap::new();
    let (mut w, mut h) = (0usize, 0usize);
    let mut pixels: Vec<u8> = Vec::new();
    let (mut x, mut band) = (0usize, 0usize);
    let mut color = [0u8; 3];
    let mut i = 0;
    let num = |i: &mut usize| -> u32 {
        let mut v = 0u32;
        while *i < body.len() && body[*i].is_ascii_digit() {
            v = v * 10 + (body[*i] - b'0') as u32;
            *i += 1;
        }
        v
    };
    let mut ensure = |pixels: &mut Vec<u8>, w: &mut usize, h: &mut usize, nw: usize, nh: usize| {
        if nw > *w || nh > *h {
            let (ow, oh) = (*w, *h);
            let (cw, chh) = (nw.max(ow), nh.max(oh));
            let mut next = vec![0u8; cw * chh * 4];
            for y in 0..oh {
                next[y * cw * 4..y * cw * 4 + ow * 4].copy_from_slice(&pixels[y * ow * 4..(y + 1) * ow * 4]);
            }
            *pixels = next;
            *w = cw;
            *h = chh;
        }
    };
    while i < body.len() {
        let c = body[i];
        match c {
            b'"' => {
                i += 1;
                let mut v = Vec::new();
                loop {
                    v.push(num(&mut i));
                    if i < body.len() && body[i] == b';' {
                        i += 1;
                    } else {
                        break;
                    }
                }
                if v.len() >= 4 {
                    ensure(&mut pixels, &mut w, &mut h, v[2] as usize, v[3] as usize);
                }
            }
            b'#' => {
                i += 1;
                let n = num(&mut i);
                if i < body.len() && body[i] == b';' {
                    let mut v = Vec::new();
                    while i < body.len() && body[i] == b';' {
                        i += 1;
                        v.push(num(&mut i));
                    }
                    if v.len() >= 4 && v[0] == 2 {
                        let s = |p: u32| ((p.min(100) * 255 + 50) / 100) as u8;
                        regs.insert(n, [s(v[1]), s(v[2]), s(v[3])]);
                    }
                }
                color = regs.get(&n).copied().unwrap_or([0, 0, 0]);
            }
            b'!' => {
                i += 1;
                let n = num(&mut i) as usize;
                if i < body.len() {
                    let ch = body[i];
                    i += 1;
                    if (0x3F..=0x7E).contains(&ch) {
                        paint(&mut pixels, &mut w, &mut h, &mut ensure, x, band, n, ch - 0x3F, color);
                        x += n;
                    }
                }
            }
            b'$' => {
                x = 0;
                i += 1;
            }
            b'-' => {
                x = 0;
                band += 1;
                i += 1;
            }
            0x3F..=0x7E => {
                paint(&mut pixels, &mut w, &mut h, &mut ensure, x, band, 1, c - 0x3F, color);
                x += 1;
                i += 1;
            }
            _ => i += 1,
        }
    }
    Some((w as u32, h as u32, pixels))
}

#[allow(clippy::too_many_arguments)]
fn paint(
    pixels: &mut Vec<u8>,
    w: &mut usize,
    h: &mut usize,
    ensure: &mut impl FnMut(&mut Vec<u8>, &mut usize, &mut usize, usize, usize),
    x: usize,
    band: usize,
    n: usize,
    bits: u8,
    color: [u8; 3],
) {
    if bits == 0 {
        return;
    }
    let top = (0..6).rev().find(|r| bits & (1 << r) != 0).unwrap_or(0);
    // Raster attributes fix the image size; only grow if painting beyond it.
    let need_w = x + n;
    let need_h = band * 6 + top + 1;
    if need_w > *w || need_h > *h {
        ensure(pixels, w, h, need_w, need_h);
    }
    for r in 0..6 {
        if bits & (1 << r) != 0 {
            let y = band * 6 + r;
            if y >= *h {
                continue;
            }
            for xx in x..x + n {
                let i = (y * *w + xx) * 4;
                pixels[i..i + 4].copy_from_slice(&[color[0], color[1], color[2], 255]);
            }
        }
    }
}

/// Decode an iTerm2 `OSC 1337 ; File=...` sequence into its parameters
/// and the decoded (PNG) image.
pub fn decode_iterm2(data: &[u8]) -> Option<(HashMap<String, String>, RgbaImage)> {
    let start = data.windows(10).position(|w| w == b"1337;File=")? + 10;
    let colon = start + data[start..].iter().position(|&b| b == b':')?;
    let params = std::str::from_utf8(&data[start..colon])
        .ok()?
        .split(';')
        .filter_map(|kv| kv.split_once('=').map(|(k, v)| (k.to_string(), v.to_string())))
        .collect();
    let end = colon + data[colon..].iter().position(|&b| b == 0x07 || b == 0x1b).unwrap_or(data.len() - colon);
    let bytes = cs_codec::base64::decode(&data[colon + 1..end])?;
    let img = cs_codec::png::decode(&bytes).ok()?;
    Some((params, img))
}

/// A minimal terminal emulator that understands exactly what cellsurf
/// emits: cursor positioning, SGR colors, erase, text, Sixel and iTerm2
/// images. Text cells are rendered as solid blocks of their background
/// color (no font), with the character recorded in a text grid. Used to
/// turn captured output into a screenshot for end-to-end tests.
pub struct VirtualScreen {
    pub cols: usize,
    pub rows: usize,
    pub cell_w: usize,
    pub cell_h: usize,
    pub pixels: Vec<u8>,
    pub text: Vec<char>,
    cur_row: usize,
    cur_col: usize,
    bg: [u8; 3],
    buf: Vec<u8>,
}

impl VirtualScreen {
    pub fn new(cols: usize, rows: usize, cell_w: usize, cell_h: usize) -> Self {
        VirtualScreen {
            cols,
            rows,
            cell_w,
            cell_h,
            pixels: vec![0; cols * cell_w * rows * cell_h * 4],
            text: vec![' '; cols * rows],
            cur_row: 0,
            cur_col: 0,
            bg: [0, 0, 0],
            buf: Vec::new(),
        }
    }

    pub fn width_px(&self) -> usize {
        self.cols * self.cell_w
    }

    pub fn height_px(&self) -> usize {
        self.rows * self.cell_h
    }

    /// Text of one row (trailing spaces trimmed).
    pub fn row_text(&self, row: usize) -> String {
        self.text[row * self.cols..(row + 1) * self.cols].iter().collect::<String>().trim_end().to_string()
    }

    pub fn pixel(&self, x: usize, y: usize) -> [u8; 4] {
        let i = (y * self.width_px() + x) * 4;
        [self.pixels[i], self.pixels[i + 1], self.pixels[i + 2], self.pixels[i + 3]]
    }

    fn fill_cell(&mut self, row: usize, col: usize, rgb: [u8; 3]) {
        if row >= self.rows || col >= self.cols {
            return;
        }
        let wpx = self.width_px();
        for y in row * self.cell_h..(row + 1) * self.cell_h {
            for x in col * self.cell_w..(col + 1) * self.cell_w {
                let i = (y * wpx + x) * 4;
                self.pixels[i..i + 4].copy_from_slice(&[rgb[0], rgb[1], rgb[2], 255]);
            }
        }
    }

    fn blit(&mut self, px: &[u8], w: usize, h: usize, sx: f32, sy: f32) {
        let (ox, oy) = (self.cur_col * self.cell_w, self.cur_row * self.cell_h);
        let (tw, th) = ((w as f32 * sx) as usize, (h as f32 * sy) as usize);
        let wpx = self.width_px();
        for y in 0..th {
            for x in 0..tw {
                let (dx, dy) = (ox + x, oy + y);
                if dx >= wpx || dy >= self.height_px() {
                    continue;
                }
                let (u, v) = (((x as f32) / sx) as usize, ((y as f32) / sy) as usize);
                let si = (v.min(h - 1) * w + u.min(w - 1)) * 4;
                if px[si + 3] == 0 {
                    continue;
                }
                let di = (dy * wpx + dx) * 4;
                self.pixels[di..di + 4].copy_from_slice(&px[si..si + 4]);
            }
        }
        // text under the image is gone
        let rows = th.div_ceil(self.cell_h);
        let cols = tw.div_ceil(self.cell_w);
        for r in self.cur_row..(self.cur_row + rows).min(self.rows) {
            for c in self.cur_col..(self.cur_col + cols).min(self.cols) {
                self.text[r * self.cols + c] = ' ';
            }
        }
    }

    pub fn feed(&mut self, data: &[u8]) {
        self.buf.extend_from_slice(data);
        let buf = std::mem::take(&mut self.buf);
        let mut i = 0;
        while i < buf.len() {
            let b = buf[i];
            if b == 0x1b {
                match self.escape(&buf[i..]) {
                    Some(n) => i += n,
                    None => break, // incomplete
                }
            } else if b < 0x20 {
                if b == b'\r' {
                    self.cur_col = 0;
                } else if b == b'\n' {
                    self.cur_row = (self.cur_row + 1).min(self.rows - 1);
                }
                i += 1;
            } else {
                let len = match b {
                    0xc0..=0xdf => 2,
                    0xe0..=0xef => 3,
                    0xf0..=0xf7 => 4,
                    _ => 1,
                };
                if i + len > buf.len() {
                    break;
                }
                let ch = std::str::from_utf8(&buf[i..i + len]).ok().and_then(|s| s.chars().next()).unwrap_or('?');
                if self.cur_row < self.rows && self.cur_col < self.cols {
                    self.text[self.cur_row * self.cols + self.cur_col] = ch;
                    let bg = self.bg;
                    self.fill_cell(self.cur_row, self.cur_col, bg);
                }
                self.cur_col += crate::width::char_width(ch).max(1);
                i += len;
            }
        }
        self.buf = buf[i..].to_vec();
    }

    fn escape(&mut self, b: &[u8]) -> Option<usize> {
        if b.len() < 2 {
            return None;
        }
        match b[1] {
            b'[' => {
                let mut j = 2;
                while j < b.len() && !(0x40..=0x7e).contains(&b[j]) {
                    j += 1;
                }
                if j >= b.len() {
                    return None;
                }
                let params = &b[2..j];
                let nums: Vec<u32> = std::str::from_utf8(params)
                    .unwrap_or("")
                    .trim_start_matches('?')
                    .split(';')
                    .map(|s| s.parse().unwrap_or(0))
                    .collect();
                match b[j] {
                    b'H' | b'f' => {
                        self.cur_row = (nums.first().copied().unwrap_or(1).max(1) - 1) as usize;
                        self.cur_col = (nums.get(1).copied().unwrap_or(1).max(1) - 1) as usize;
                    }
                    b'J' if nums.first() == Some(&2) => {
                        self.text.fill(' ');
                        self.pixels.fill(0);
                    }
                    b'K' => {
                        let bg = self.bg;
                        for c in self.cur_col..self.cols {
                            self.text[self.cur_row * self.cols + c] = ' ';
                            self.fill_cell(self.cur_row, c, bg);
                        }
                    }
                    b'm' => {
                        let mut k = 0;
                        while k < nums.len() {
                            match nums[k] {
                                0 => self.bg = [0, 0, 0],
                                48 if nums.get(k + 1) == Some(&2) && k + 4 < nums.len() => {
                                    self.bg = [nums[k + 2] as u8, nums[k + 3] as u8, nums[k + 4] as u8];
                                    k += 4;
                                }
                                38 if nums.get(k + 1) == Some(&2) => k += 4,
                                38 | 48 if nums.get(k + 1) == Some(&5) => k += 2,
                                _ => {}
                            }
                            k += 1;
                        }
                    }
                    _ => {}
                }
                Some(j + 1)
            }
            b'P' | b']' | b'_' => {
                // find terminator
                let mut j = 2;
                loop {
                    if j >= b.len() {
                        return None;
                    }
                    if b[j] == 0x07 && b[1] == b']' {
                        break;
                    }
                    if b[j] == 0x1b && j + 1 < b.len() && b[j + 1] == b'\\' {
                        break;
                    }
                    if b[j] == 0x1b && j + 1 >= b.len() {
                        return None;
                    }
                    j += 1;
                }
                let end = if b[j] == 0x07 { j + 1 } else { j + 2 };
                let seq = &b[..end];
                if b[1] == b'P' {
                    if let Some((w, h, px)) = decode_sixel(seq) {
                        self.blit(&px, w as usize, h as usize, 1.0, 1.0);
                    }
                } else if b[1] == b']' {
                    if let Some((params, img)) = decode_iterm2(seq) {
                        let cols: f32 = params.get("width").and_then(|v| v.parse().ok()).unwrap_or(1.0);
                        let rows: f32 = params.get("height").and_then(|v| v.parse().ok()).unwrap_or(1.0);
                        let sx = cols * self.cell_w as f32 / img.width as f32;
                        let sy = rows * self.cell_h as f32 / img.height as f32;
                        self.blit(&img.data, img.width as usize, img.height as usize, sx, sy);
                    }
                }
                Some(end)
            }
            _ => Some(2),
        }
    }

    /// Encode the screen as PNG (for inspection).
    pub fn to_png(&self) -> Vec<u8> {
        cs_codec::png::encode_rgba(
            self.width_px() as u32,
            self.height_px() as u32,
            &self.pixels,
            cs_codec::png::EncodeOptions { level: 6, filter: cs_codec::png::FilterStrategy::Adaptive, alpha: false },
        )
    }
}
