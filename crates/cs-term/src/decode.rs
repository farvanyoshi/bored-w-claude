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
    let end = body
        .windows(2)
        .position(|w| w == b"\x1b\\")
        .unwrap_or(body.len());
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
                next[y * cw * 4..y * cw * 4 + ow * 4]
                    .copy_from_slice(&pixels[y * ow * 4..(y + 1) * ow * 4]);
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
                        paint(
                            &mut pixels,
                            &mut w,
                            &mut h,
                            &mut ensure,
                            x,
                            band,
                            n,
                            ch - 0x3F,
                            color,
                        );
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
                paint(
                    &mut pixels,
                    &mut w,
                    &mut h,
                    &mut ensure,
                    x,
                    band,
                    1,
                    c - 0x3F,
                    color,
                );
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
        .filter_map(|kv| {
            kv.split_once('=')
                .map(|(k, v)| (k.to_string(), v.to_string()))
        })
        .collect();
    let end = colon
        + data[colon..]
            .iter()
            .position(|&b| b == 0x07 || b == 0x1b)
            .unwrap_or(data.len() - colon);
    let bytes = cs_codec::base64::decode(&data[colon + 1..end])?;
    let img = cs_codec::png::decode(&bytes).ok()?;
    Some((params, img))
}

/// One complete Kitty graphics command: its control keys and, for
/// transmissions, the decoded image.
#[derive(Clone, Debug)]
pub struct KittyCommand {
    pub keys: HashMap<String, String>,
    pub image: Option<RgbaImage>,
}

fn kitty_keys(s: &[u8]) -> HashMap<String, String> {
    String::from_utf8_lossy(s)
        .split(',')
        .filter_map(|kv| {
            kv.split_once('=')
                .map(|(k, v)| (k.to_string(), v.to_string()))
        })
        .collect()
}

/// Decode the payload of a transmission (base64 → zlib → RGB/RGBA/PNG).
fn kitty_image(keys: &HashMap<String, String>, payload: &[u8]) -> Option<RgbaImage> {
    if payload.is_empty() {
        return None;
    }
    let mut bytes = cs_codec::base64::decode(payload)?;
    if keys.get("o").map(String::as_str) == Some("z") {
        bytes = cs_codec::zlib::decompress(&bytes).ok()?;
    }
    let num = |k: &str| keys.get(k).and_then(|v| v.parse::<u32>().ok());
    match num("f").unwrap_or(32) {
        100 => cs_codec::png::decode(&bytes).ok(),
        f @ (24 | 32) => {
            let (w, h) = (num("s")?, num("v")?);
            let bpp = if f == 24 { 3 } else { 4 };
            if bytes.len() < (w * h) as usize * bpp {
                return None;
            }
            let mut data = Vec::with_capacity((w * h * 4) as usize);
            for p in bytes.chunks_exact(bpp).take((w * h) as usize) {
                data.extend_from_slice(&[p[0], p[1], p[2], if bpp == 4 { p[3] } else { 255 }]);
            }
            Some(RgbaImage {
                width: w,
                height: h,
                data,
            })
        }
        _ => None,
    }
}

/// Split a Kitty APC body (`G` already removed) into keys and payload.
fn kitty_split(body: &[u8]) -> (HashMap<String, String>, &[u8]) {
    match body.iter().position(|&b| b == b';') {
        Some(i) => (kitty_keys(&body[..i]), &body[i + 1..]),
        None => (kitty_keys(body), &[][..]),
    }
}

/// Decode every complete Kitty graphics command in `data`, joining chunked
/// transmissions (`m=1` … `m=0`).
pub fn decode_kitty(data: &[u8]) -> Vec<KittyCommand> {
    let mut out = Vec::new();
    let mut pending: Option<(HashMap<String, String>, Vec<u8>)> = None;
    let mut i = 0;
    while let Some(off) = data[i..].windows(3).position(|w| w == b"\x1b_G") {
        let start = i + off + 3;
        let Some(len) = data[start..].windows(2).position(|w| w == b"\x1b\\") else {
            break;
        };
        let (keys, payload) = kitty_split(&data[start..start + len]);
        i = start + len + 2;
        let more = keys.get("m").map(String::as_str) == Some("1");
        let (keys, payload) = match pending.take() {
            Some((k, mut p)) => {
                p.extend_from_slice(payload);
                (k, p)
            }
            None => (keys, payload.to_vec()),
        };
        if more {
            pending = Some((keys, payload));
            continue;
        }
        let image = kitty_image(&keys, &payload);
        out.push(KittyCommand { keys, image });
    }
    out
}

/// Text foreground of a cell (Kitty placeholders encode an image id in it).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
enum Fg {
    #[default]
    Default,
    Index(u8),
    Rgb(u32),
}

/// A Kitty image shown at a cell rectangle.
#[derive(Clone, Debug)]
struct Placement {
    id: u32,
    pid: u32,
    row: usize,
    col: usize,
    cols: usize,
    rows: usize,
    /// The part of the image shown (x, y, width, height).
    source: (usize, usize, usize, usize),
    z: i64,
}

/// Images with z below this are drawn under cells with a background.
const Z_UNDER_BG: i64 = -1_073_741_824;

/// A minimal terminal emulator that understands exactly what cellsurf
/// emits: cursor positioning, SGR colors, erase, text (with combining
/// marks), scrolling a region, Sixel, iTerm2 and Kitty images (direct placements, virtual
/// placements shown through Unicode placeholders, deletion) and tmux
/// passthrough. Text cells are rendered as solid blocks of their background
/// color (no font), with the character recorded in a text grid. Used to
/// turn captured output into a screenshot for end-to-end tests.
pub struct VirtualScreen {
    pub cols: usize,
    pub rows: usize,
    pub cell_w: usize,
    pub cell_h: usize,
    /// The cell layer: text backgrounds and Sixel/iTerm2 pixels (alpha 0
    /// where a cell has the default background).
    pub pixels: Vec<u8>,
    pub text: Vec<char>,
    marks: Vec<Vec<char>>,
    cell_fg: Vec<Fg>,
    cur_row: usize,
    cur_col: usize,
    /// First and last row that scroll.
    region: (usize, usize),
    fg: Fg,
    bg: Option<[u8; 3]>,
    buf: Vec<u8>,
    images: HashMap<u32, RgbaImage>,
    placements: Vec<Placement>,
    /// Virtual placements: image id → (cols, rows).
    virtual_placements: HashMap<u32, (usize, usize)>,
    kitty_pending: Option<(HashMap<String, String>, Vec<u8>)>,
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
            marks: vec![Vec::new(); cols * rows],
            cell_fg: vec![Fg::Default; cols * rows],
            cur_row: 0,
            cur_col: 0,
            region: (0, rows - 1),
            fg: Fg::Default,
            bg: None,
            buf: Vec::new(),
            images: HashMap::new(),
            placements: Vec::new(),
            virtual_placements: HashMap::new(),
            kitty_pending: None,
        }
    }

    pub fn width_px(&self) -> usize {
        self.cols * self.cell_w
    }

    pub fn height_px(&self) -> usize {
        self.rows * self.cell_h
    }

    /// Text of one row (trailing spaces trimmed; image placeholders count
    /// as spaces).
    pub fn row_text(&self, row: usize) -> String {
        self.text[row * self.cols..(row + 1) * self.cols]
            .iter()
            .map(|&c| {
                if c == crate::kitty::PLACEHOLDER {
                    ' '
                } else {
                    c
                }
            })
            .collect::<String>()
            .trim_end()
            .to_string()
    }

    /// Number of Kitty images and placements currently held (tests).
    pub fn kitty_counts(&self) -> (usize, usize, usize) {
        (
            self.images.len(),
            self.placements.len(),
            self.virtual_placements.len(),
        )
    }

    /// The cells each Kitty placement covers: (col, row, cols, rows).
    pub fn kitty_placement_cells(&self) -> Vec<(usize, usize, usize, usize)> {
        self.placements
            .iter()
            .map(|p| (p.col, p.row, p.cols, p.rows))
            .collect()
    }

    /// The window was resized to `cols` × `rows` cells. Like a terminal,
    /// keep what still fits of the old screen (top left) and leave new
    /// cells empty; Kitty images and placements stay as they are.
    pub fn resize(&mut self, cols: usize, rows: usize) {
        let (cols, rows) = (cols.max(1), rows.max(1));
        let mut next = VirtualScreen::new(cols, rows, self.cell_w, self.cell_h);
        for r in 0..rows.min(self.rows) {
            for c in 0..cols.min(self.cols) {
                let (i, j) = (r * self.cols + c, r * cols + c);
                next.text[j] = self.text[i];
                next.marks[j] = std::mem::take(&mut self.marks[i]);
                next.cell_fg[j] = self.cell_fg[i];
            }
        }
        let (old_w, new_w) = (self.width_px() * 4, next.width_px() * 4);
        let row_bytes = old_w.min(new_w);
        for y in 0..self.height_px().min(next.height_px()) {
            next.pixels[y * new_w..y * new_w + row_bytes]
                .copy_from_slice(&self.pixels[y * old_w..y * old_w + row_bytes]);
        }
        next.cur_row = self.cur_row.min(rows - 1);
        next.cur_col = self.cur_col.min(cols);
        next.fg = self.fg;
        next.bg = self.bg;
        next.buf = std::mem::take(&mut self.buf);
        next.images = std::mem::take(&mut self.images);
        next.placements = std::mem::take(&mut self.placements);
        next.virtual_placements = std::mem::take(&mut self.virtual_placements);
        next.kitty_pending = self.kitty_pending.take();
        *self = next;
    }

    /// What the screen shows at pixel (x, y), compositing the cell layer
    /// with Kitty images.
    pub fn pixel(&self, x: usize, y: usize) -> [u8; 4] {
        let (row, col) = (y / self.cell_h, x / self.cell_w);
        let placeholders = self.resolve_row(row);
        self.composite(x, y, placeholders.get(col).copied().flatten())
    }

    fn base(&self, x: usize, y: usize) -> [u8; 4] {
        let i = (y * self.width_px() + x) * 4;
        [
            self.pixels[i],
            self.pixels[i + 1],
            self.pixels[i + 2],
            self.pixels[i + 3],
        ]
    }

    fn placement_pixel(&self, p: &Placement, x: usize, y: usize) -> Option<[u8; 4]> {
        let (x0, y0) = (p.col * self.cell_w, p.row * self.cell_h);
        let (w, h) = (p.cols * self.cell_w, p.rows * self.cell_h);
        if x < x0 || y < y0 || x >= x0 + w || y >= y0 + h {
            return None;
        }
        let img = self.images.get(&p.id)?;
        self.image_pixel(img, p.source, x - x0, y - y0, w, h)
    }

    /// Pixel (dx, dy) of a part of an image fitted into a `w` × `h` box (aspect
    /// preserved, centered: Kitty letterboxes when both c and r are given).
    fn image_pixel(
        &self,
        img: &RgbaImage,
        (sx, sy, iw, ih): (usize, usize, usize, usize),
        dx: usize,
        dy: usize,
        w: usize,
        h: usize,
    ) -> Option<[u8; 4]> {
        if iw == 0 || ih == 0 || sx + iw > img.width as usize || sy + ih > img.height as usize {
            return None;
        }
        let s = (w as f64 / iw as f64).min(h as f64 / ih as f64);
        let (sw, sh) = (iw as f64 * s, ih as f64 * s);
        let (ox, oy) = ((w as f64 - sw) / 2.0, (h as f64 - sh) / 2.0);
        let (fx, fy) = ((dx as f64 - ox) / s, (dy as f64 - oy) / s);
        if fx < 0.0 || fy < 0.0 || fx >= iw as f64 || fy >= ih as f64 {
            return None;
        }
        let i = ((sy + fy as usize) * img.width as usize + sx + fx as usize) * 4;
        let p = [
            img.data[i],
            img.data[i + 1],
            img.data[i + 2],
            img.data[i + 3],
        ];
        (p[3] > 0).then_some(p)
    }

    fn composite(&self, x: usize, y: usize, placeholder: Option<(u32, usize, usize)>) -> [u8; 4] {
        // images above cell backgrounds (cellsurf never uses these)
        let top = self
            .placements
            .iter()
            .filter(|p| p.z >= Z_UNDER_BG)
            .max_by_key(|p| (p.z, p.id));
        if let Some(px) = top.and_then(|p| self.placement_pixel(p, x, y)) {
            return px;
        }
        if let Some((id, prow, pcol)) = placeholder {
            if let (Some(img), Some(&(vc, vr))) =
                (self.images.get(&id), self.virtual_placements.get(&id))
            {
                let (w, h) = (vc * self.cell_w, vr * self.cell_h);
                let (dx, dy) = (
                    pcol * self.cell_w + x % self.cell_w,
                    prow * self.cell_h + y % self.cell_h,
                );
                let all = (0, 0, img.width as usize, img.height as usize);
                if let Some(px) = self.image_pixel(img, all, dx, dy, w, h) {
                    return px;
                }
            }
        }
        let b = self.base(x, y);
        if b[3] > 0 {
            return b;
        }
        let under = self
            .placements
            .iter()
            .filter(|p| p.z < Z_UNDER_BG && self.placement_pixel(p, x, y).is_some())
            .max_by_key(|p| (p.z, p.id));
        under
            .and_then(|p| self.placement_pixel(p, x, y))
            .unwrap_or(b)
    }

    /// Resolve Unicode placeholder cells of a row to (image id, row,
    /// column), applying Kitty's left-to-right inference for omitted
    /// diacritics.
    fn resolve_row(&self, row: usize) -> Vec<Option<(u32, usize, usize)>> {
        let mut out = vec![None; self.cols];
        if row >= self.rows {
            return out;
        }
        // (fg, row, col, msb) of the previous placeholder cell
        let mut prev: Option<(Fg, u32, u32, u32)> = None;
        for c in 0..self.cols {
            let i = row * self.cols + c;
            if self.text[i] != crate::kitty::PLACEHOLDER {
                prev = None;
                continue;
            }
            let fg = self.cell_fg[i];
            let d: Vec<u32> = self.marks[i]
                .iter()
                .filter_map(|&m| crate::kitty::diacritic_value(m))
                .collect();
            let same = prev.filter(|p| p.0 == fg);
            let (r, col, msb) = match (d.len(), same) {
                (0, Some(p)) => (p.1, p.2 + 1, p.3),
                (1, Some(p)) if p.1 == d[0] => (d[0], p.2 + 1, p.3),
                (2, Some(p)) if p.1 == d[0] && p.2 + 1 == d[1] => (d[0], d[1], p.3),
                _ => (
                    d.first().copied().unwrap_or(0),
                    d.get(1).copied().unwrap_or(0),
                    d.get(2).copied().unwrap_or(0),
                ),
            };
            prev = Some((fg, r, col, msb));
            let low = match fg {
                Fg::Index(n) => n as u32,
                Fg::Rgb(v) => v,
                Fg::Default => continue,
            };
            out[c] = Some(((msb << 24) | low, r as usize, col as usize));
        }
        out
    }

    fn fill_cell(&mut self, row: usize, col: usize, bg: Option<[u8; 3]>) {
        if row >= self.rows || col >= self.cols {
            return;
        }
        let px = match bg {
            Some(c) => [c[0], c[1], c[2], 255],
            None => [0, 0, 0, 0],
        };
        let wpx = self.width_px();
        for y in row * self.cell_h..(row + 1) * self.cell_h {
            for x in col * self.cell_w..(col + 1) * self.cell_w {
                let i = (y * wpx + x) * 4;
                self.pixels[i..i + 4].copy_from_slice(&px);
            }
        }
    }

    /// Put a character in a cell with the current attributes.
    fn put_cell(&mut self, row: usize, col: usize, ch: char) {
        if row >= self.rows || col >= self.cols {
            return;
        }
        let i = row * self.cols + col;
        self.text[i] = ch;
        self.marks[i].clear();
        self.cell_fg[i] = self.fg;
        let bg = self.bg;
        self.fill_cell(row, col, bg);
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
                let i = r * self.cols + c;
                self.text[i] = ' ';
                self.marks[i].clear();
                self.cell_fg[i] = Fg::Default;
            }
        }
    }

    pub fn feed(&mut self, data: &[u8]) {
        self.buf.extend_from_slice(data);
        let buf = std::mem::take(&mut self.buf);
        let n = self.process(&buf);
        self.buf = buf[n..].to_vec();
    }

    /// Interpret `buf`; returns how many bytes were consumed (the rest is
    /// an incomplete sequence).
    fn process(&mut self, buf: &[u8]) -> usize {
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
                let ch = std::str::from_utf8(&buf[i..i + len])
                    .ok()
                    .and_then(|s| s.chars().next())
                    .unwrap_or('?');
                let w = crate::width::char_width(ch);
                if w == 0 {
                    // combining mark: belongs to the previous cell
                    if self.cur_col > 0 && self.cur_row < self.rows && self.cur_col <= self.cols {
                        let idx = self.cur_row * self.cols + self.cur_col - 1;
                        self.marks[idx].push(ch);
                    }
                } else {
                    let (r, c) = (self.cur_row, self.cur_col);
                    self.put_cell(r, c, ch);
                    self.cur_col += w;
                }
                i += len;
            }
        }
        i
    }

    fn sgr(&mut self, nums: &[u32]) {
        let mut k = 0;
        if nums.is_empty() {
            self.fg = Fg::Default;
            self.bg = None;
        }
        while k < nums.len() {
            match nums[k] {
                0 => {
                    self.fg = Fg::Default;
                    self.bg = None;
                }
                39 => self.fg = Fg::Default,
                49 => self.bg = None,
                38 if nums.get(k + 1) == Some(&2) && k + 4 < nums.len() => {
                    self.fg = Fg::Rgb(nums[k + 2] << 16 | nums[k + 3] << 8 | nums[k + 4]);
                    k += 4;
                }
                38 if nums.get(k + 1) == Some(&5) && k + 2 < nums.len() => {
                    self.fg = Fg::Index(nums[k + 2] as u8);
                    k += 2;
                }
                48 if nums.get(k + 1) == Some(&2) && k + 4 < nums.len() => {
                    self.bg = Some([nums[k + 2] as u8, nums[k + 3] as u8, nums[k + 4] as u8]);
                    k += 4;
                }
                48 if nums.get(k + 1) == Some(&5) && k + 2 < nums.len() => {
                    let n = nums[k + 2] as u8;
                    self.bg = Some([n, n, n]);
                    k += 2;
                }
                _ => {}
            }
            k += 1;
        }
    }

    /// Delete `n` lines at the cursor (`up`), or insert them. What cells
    /// hold moves along, Kitty images stay where they are.
    fn shift_lines(&mut self, n: usize, up: bool) {
        let (top, end) = (self.cur_row, self.region.1 + 1);
        if top < self.region.0 || top >= end {
            return;
        }
        let n = n.min(end - top);
        fn shift<T>(v: &mut [T], n: usize, up: bool) {
            if up {
                v.rotate_left(n)
            } else {
                v.rotate_right(n)
            }
        }
        let (cells, line) = (self.cols, self.width_px() * self.cell_h * 4);
        shift(&mut self.text[top * cells..end * cells], n * cells, up);
        shift(&mut self.marks[top * cells..end * cells], n * cells, up);
        shift(&mut self.cell_fg[top * cells..end * cells], n * cells, up);
        shift(&mut self.pixels[top * line..end * line], n * line, up);
        let blank = if up { end - n..end } else { top..top + n };
        for row in blank {
            for col in 0..self.cols {
                self.put_cell(row, col, ' ');
            }
        }
        self.cur_col = 0;
    }

    fn clear_screen(&mut self) {
        self.text.fill(' ');
        self.pixels.fill(0);
        for m in self.marks.iter_mut() {
            m.clear();
        }
        self.cell_fg.fill(Fg::Default);
        // "the clear screen escape code should also clear all images";
        // virtual placements have no position and survive
        self.placements.clear();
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
                let private = params.first() == Some(&b'?');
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
                    b'J' if nums.first() == Some(&2) && !private => self.clear_screen(),
                    b'K' => {
                        let bg = self.bg;
                        for c in self.cur_col..self.cols {
                            let row = self.cur_row;
                            self.put_cell(row, c, ' ');
                            self.fill_cell(row, c, bg);
                        }
                    }
                    b'X' => {
                        // ECH: erase n cells from the cursor (cursor stays)
                        let n = nums.first().copied().unwrap_or(1).max(1) as usize;
                        let (row, col) = (self.cur_row, self.cur_col);
                        let fg = std::mem::take(&mut self.fg);
                        for c in col..(col + n).min(self.cols) {
                            self.put_cell(row, c, ' ');
                        }
                        self.fg = fg;
                    }
                    b'r' if !private => {
                        let top = nums.first().copied().unwrap_or(1).max(1) as usize;
                        let bottom = match nums.get(1) {
                            None | Some(0) => self.rows,
                            Some(&n) => (n as usize).min(self.rows),
                        };
                        if top < bottom {
                            self.region = (top - 1, bottom - 1);
                            (self.cur_row, self.cur_col) = (0, 0);
                        }
                    }
                    b'L' | b'M' => {
                        let n = nums.first().copied().unwrap_or(1).max(1) as usize;
                        self.shift_lines(n, b[j] == b'M');
                    }
                    b'm' if !private => self.sgr(&nums),
                    _ => {}
                }
                Some(j + 1)
            }
            b'P' | b']' | b'_' => {
                // find the terminator; inside tmux passthrough ESCs are doubled
                let tmux = b.len() >= 7 && &b[2..7] == b"tmux;";
                let mut j = 2;
                loop {
                    if j >= b.len() {
                        return None;
                    }
                    if b[j] == 0x07 && b[1] == b']' {
                        break;
                    }
                    if b[j] == 0x1b {
                        if j + 1 >= b.len() {
                            return None;
                        }
                        if tmux && b[j + 1] == 0x1b {
                            j += 2;
                            continue;
                        }
                        if b[j + 1] == b'\\' {
                            break;
                        }
                    }
                    j += 1;
                }
                let end = if b[j] == 0x07 { j + 1 } else { j + 2 };
                let seq = &b[..end];
                if tmux {
                    let inner = crate::tmux::unwrap_all(seq);
                    self.process(&inner);
                } else if b[1] == b'P' {
                    if let Some((w, h, px)) = decode_sixel(seq) {
                        self.blit(&px, w as usize, h as usize, 1.0, 1.0);
                    }
                } else if b[1] == b']' {
                    if let Some((params, img)) = decode_iterm2(seq) {
                        let cols: f32 = params
                            .get("width")
                            .and_then(|v| v.parse().ok())
                            .unwrap_or(1.0);
                        let rows: f32 = params
                            .get("height")
                            .and_then(|v| v.parse().ok())
                            .unwrap_or(1.0);
                        let sx = cols * self.cell_w as f32 / img.width as f32;
                        let sy = rows * self.cell_h as f32 / img.height as f32;
                        self.blit(&img.data, img.width as usize, img.height as usize, sx, sy);
                    }
                } else if seq.len() >= 5 && seq[2] == b'G' {
                    self.kitty_apc(&seq[3..seq.len() - 2]);
                }
                Some(end)
            }
            _ => Some(2),
        }
    }

    fn kitty_apc(&mut self, body: &[u8]) {
        let (keys, payload) = kitty_split(body);
        let more = keys.get("m").map(String::as_str) == Some("1");
        let (keys, payload) = match self.kitty_pending.take() {
            Some((k, mut p)) => {
                p.extend_from_slice(payload);
                (k, p)
            }
            None => (keys, payload.to_vec()),
        };
        if more {
            self.kitty_pending = Some((keys, payload));
            return;
        }
        self.kitty_execute(&keys, &payload);
    }

    fn kitty_execute(&mut self, keys: &HashMap<String, String>, payload: &[u8]) {
        let get = |k: &str| keys.get(k).map(String::as_str);
        let num = |k: &str| keys.get(k).and_then(|v| v.parse::<i64>().ok());
        let id = num("i").unwrap_or(0) as u32;
        let action = get("a").unwrap_or("t");
        match action {
            "t" | "T" | "p" => {
                if action != "p" {
                    let Some(img) = kitty_image(keys, payload) else {
                        return;
                    };
                    // re-transmitting deletes the old image and its placements
                    self.placements.retain(|p| p.id != id);
                    self.virtual_placements.remove(&id);
                    self.images.insert(id, img);
                    if action == "t" {
                        return;
                    }
                }
                let Some(img) = self.images.get(&id) else {
                    return;
                };
                let cols = num("c")
                    .map(|v| v as usize)
                    .unwrap_or_else(|| (img.width as usize).div_ceil(self.cell_w));
                let rows = num("r")
                    .map(|v| v as usize)
                    .unwrap_or_else(|| (img.height as usize).div_ceil(self.cell_h));
                if get("U") == Some("1") {
                    self.virtual_placements.insert(id, (cols, rows));
                    return;
                }
                let pid = num("p").unwrap_or(0) as u32;
                if pid != 0 {
                    self.placements.retain(|p| !(p.id == id && p.pid == pid));
                }
                self.placements.push(Placement {
                    id,
                    pid,
                    row: self.cur_row,
                    col: self.cur_col,
                    cols,
                    rows,
                    source: (
                        num("x").unwrap_or(0) as usize,
                        num("y").unwrap_or(0) as usize,
                        num("w").map_or(img.width as usize, |v| v as usize),
                        num("h").map_or(img.height as usize, |v| v as usize),
                    ),
                    z: num("z").unwrap_or(0),
                });
                if get("C") != Some("1") {
                    self.cur_col = (self.cur_col + cols).min(self.cols - 1);
                    self.cur_row = (self.cur_row + rows).min(self.rows - 1);
                }
            }
            "d" => {
                let what = get("d").unwrap_or("a");
                let free = what.chars().next().is_some_and(|c| c.is_ascii_uppercase());
                match what.to_ascii_lowercase().as_str() {
                    "a" => self.placements.clear(),
                    "i" => {
                        let pid = num("p").unwrap_or(0) as u32;
                        self.placements
                            .retain(|p| p.id != id || (pid != 0 && p.pid != pid));
                        if pid == 0 {
                            self.virtual_placements.remove(&id);
                        }
                    }
                    "z" => {
                        let z = num("z").unwrap_or(0);
                        self.placements.retain(|p| p.z != z);
                    }
                    _ => {}
                }
                if free {
                    let used: Vec<u32> = self
                        .placements
                        .iter()
                        .map(|p| p.id)
                        .chain(self.virtual_placements.keys().copied())
                        .collect();
                    self.images.retain(|k, _| used.contains(k));
                }
            }
            _ => {}
        }
    }

    /// Encode the screen as PNG (for inspection).
    pub fn to_png(&self) -> Vec<u8> {
        let (w, h) = (self.width_px(), self.height_px());
        let mut px = Vec::with_capacity(w * h * 4);
        for y in 0..h {
            let resolved = self.resolve_row(y / self.cell_h);
            for x in 0..w {
                px.extend_from_slice(&self.composite(x, y, resolved[x / self.cell_w]));
            }
        }
        cs_codec::png::encode_rgba(
            w as u32,
            h as u32,
            &px,
            cs_codec::png::EncodeOptions {
                level: 6,
                filter: cs_codec::png::FilterStrategy::Adaptive,
                alpha: false,
            },
        )
    }
}
