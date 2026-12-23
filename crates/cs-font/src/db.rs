//! Font discovery and matching (no fontconfig): scans font directories,
//! reads just the metadata tables, maps CSS family lists (including the
//! generic families) to faces, finds fallback faces for missing
//! characters, and caches parsed fonts and rasterized glyphs.

use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use crate::color::Colors;
use crate::raster;
use crate::ttf::{Cmap, Font};
use crate::variation;
use crate::web::Web;
use crate::FontSpec;

/// Glyphs whose bitmap would have more pixels than this (2048 × 2048) are
/// not drawn. No screen shows a bigger glyph whole, and a page can ask for
/// any size (`font-size: 1e9px`): the buffer would not fit in memory, and
/// an allocation that fails aborts the process.
pub const MAX_GLYPH_PIXELS: usize = 1 << 22;

/// The glyph cache starts over when its bitmaps would take more than this.
pub const GLYPH_CACHE_BYTES: usize = 64 << 20;

#[derive(Clone, Debug)]
pub struct FaceInfo {
    pub path: PathBuf,
    pub index: u32,
    pub family: String,
    pub weight: u16,
    /// The weights a variable face covers (else `weight` twice).
    pub weights: (u16, u16),
    pub italic: bool,
    pub monospace: bool,
    /// Has colour glyphs.
    pub color: bool,
    /// Full and PostScript names, lowercase (what `local()` matches).
    pub names: Vec<String>,
    /// Where the `cmap` table is in the file, and its length.
    cmap: (u64, usize),
}

/// A font chosen for some text: its face id, and what the text asked for
/// that the face lacks.
#[derive(Clone)]
pub(crate) struct Pick {
    pub face: usize,
    pub font: Arc<Font>,
    pub synth: Synthesis,
    pub monospace: bool,
}

/// Instances of variable fonts, by source face and axis settings.
#[derive(Default)]
struct Instances {
    ids: HashMap<(usize, Vec<([u8; 4], i32)>), usize>,
    fonts: Vec<Arc<Font>>,
}

/// Instances kept: past this many, a page animating an axis gets the
/// nearest thing at hand.
const MAX_INSTANCES: usize = 512;

/// An anti-aliased glyph image. `left`/`top` position the bitmap relative
/// to the pen position on the baseline (top = pixels above the baseline).
#[derive(Clone, Debug)]
pub struct GlyphBitmap {
    pub width: u32,
    pub height: u32,
    pub left: i32,
    pub top: i32,
    pub coverage: Vec<u8>,
    /// The colours of a colour glyph; `coverage` is then its alpha.
    pub colors: Option<Colors>,
}

impl GlyphBitmap {
    fn bytes(&self) -> usize {
        let colors = self.colors.as_ref();
        self.coverage.len() + colors.map_or(0, |c| 3 * c.rgb.len() + c.ink.len())
    }

    /// Premultiplied RGBA of pixel `i` of a colour glyph, in text of colour
    /// `text`.
    pub fn color_at(&self, i: usize, text: [u8; 3]) -> Option<[u8; 4]> {
        let c = self.colors.as_ref()?;
        let [mut r, mut g, mut b] = *c.rgb.get(i)?;
        if let Some(&ink) = c.ink.get(i) {
            let add = |v: u8, t: u8| v.saturating_add((t as u32 * ink as u32 / 255) as u8);
            (r, g, b) = (add(r, text[0]), add(g, text[1]), add(b, text[2]));
        }
        Some([r, g, b, self.coverage[i]])
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub struct Synthesis {
    pub bold: bool,
    pub italic: bool,
}

type GlyphKey = (usize, u16, u32, u8, Synthesis);

/// Rasterized glyphs and the bytes their bitmaps take.
#[derive(Default)]
struct GlyphCache {
    map: HashMap<GlyphKey, Arc<GlyphBitmap>>,
    bytes: usize,
}

/// Fonts by face id. The system's are shared by every page; a page with
/// `@font-face` rules has a database of its own on top
/// ([`FontDb::with_web_faces`]), which hands ids below `WEB_ID` on.
pub struct FontDb {
    pub faces: Vec<FaceInfo>,
    /// Indices of `faces` by lowercase family name.
    families: HashMap<String, Vec<usize>>,
    pub(crate) web: Option<Web>,
    instances: Mutex<Instances>,
    loaded: Mutex<HashMap<usize, Option<Arc<Font>>>>,
    glyphs: Mutex<GlyphCache>,
    fallback: Mutex<HashMap<(char, bool, bool), Option<usize>>>,
    /// The `cmap` tables that fallback has looked at, by face.
    cmaps: Mutex<HashMap<usize, Vec<u8>>>,
    pub(crate) grid: Option<Grid>,
}

/// Text mode: every character is one or two terminal cells wide.
#[derive(Clone)]
pub(crate) struct Grid {
    /// A cell's size in CSS px.
    pub width: f32,
    pub height: f32,
    pub char_width: fn(char) -> usize,
    /// The fonts for text that is drawn as shapes (SVG).
    pub outlines: Arc<FontDb>,
}

/// More of a `cmap` table than this is not read to look for a character.
const MAX_CMAP: usize = 4 << 20;

/// Face ids of a page's own fonts start here.
const WEB_ID: usize = 1 << 31;

fn read_at(f: &mut File, off: u64, len: usize) -> Option<Vec<u8>> {
    f.seek(SeekFrom::Start(off)).ok()?;
    let mut v = vec![0; len];
    f.read_exact(&mut v).ok()?;
    Some(v)
}

/// A file's bytes, read straight into the allocation that is shared.
fn read_shared(path: &Path) -> Option<Arc<[u8]>> {
    let mut f = File::open(path).ok()?;
    let len = f.metadata().ok()?.len() as usize;
    let mut data: Arc<[u8]> = std::iter::repeat_n(0, len).collect();
    f.read_exact(Arc::get_mut(&mut data)?).ok()?;
    Some(data)
}

fn be16(d: &[u8], o: usize) -> Option<u16> {
    Some(u16::from_be_bytes([*d.get(o)?, *d.get(o + 1)?]))
}
fn be32(d: &[u8], o: usize) -> Option<u32> {
    Some(u32::from_be_bytes([
        *d.get(o)?,
        *d.get(o + 1)?,
        *d.get(o + 2)?,
        *d.get(o + 3)?,
    ]))
}

/// Read only the metadata tables of one face (cheap: a few small reads).
fn scan_face(f: &mut File, path: &Path, index: u32, offset: u64) -> Option<FaceInfo> {
    let hdr = read_at(f, offset, 12)?;
    let n = be16(&hdr, 4)? as usize;
    let dir = read_at(f, offset + 12, 16 * n)?;
    let mut tables: HashMap<[u8; 4], (u64, usize)> = HashMap::new();
    for i in 0..n {
        let tag: [u8; 4] = dir.get(16 * i..16 * i + 4)?.try_into().ok()?;
        tables.insert(
            tag,
            (
                be32(&dir, 16 * i + 8)? as u64,
                be32(&dir, 16 * i + 12)? as usize,
            ),
        );
    }
    let outlines = [b"glyf", b"CFF ", b"CFF2"];
    let pictures = [b"CBDT", b"sbix"].iter().any(|t| tables.contains_key(*t));
    let color = pictures || tables.contains_key(b"COLR");
    if !(pictures || outlines.iter().any(|t| tables.contains_key(*t))) {
        return None; // black and white bitmap fonts are not supported
    }
    let cmap = *tables.get(b"cmap")?;
    let mut weight = 400;
    let mut italic = false;
    let mut monospace = false;
    if let Some(&(o, l)) = tables.get(b"OS/2") {
        let os2 = read_at(f, o, l.min(100))?;
        weight = be16(&os2, 4).unwrap_or(400);
        let sel = be16(&os2, 62).unwrap_or(0);
        italic = sel & 1 != 0 || sel & 0x200 != 0;
        monospace = os2.get(32) == Some(&2) && os2.get(35) == Some(&9);
    }
    if let Some(&(o, _)) = tables.get(b"post") {
        if let Some(post) = read_at(f, o, 16) {
            monospace |= be32(&post, 12).unwrap_or(0) != 0;
        }
    }
    let mut weights = (weight, weight);
    if let Some(&(o, l)) = tables.get(b"fvar") {
        let axes = variation::axes(&read_at(f, o, l.min(4096))?).unwrap_or_default();
        if let Some(a) = axes.iter().find(|a| &a.tag == b"wght") {
            weights = (a.min as u16, a.max as u16);
        }
    }
    let (o, l) = *tables.get(b"name")?;
    let name = read_at(f, o, l.min(256 * 1024))?;
    let count = be16(&name, 2)? as usize;
    let storage = be16(&name, 4)? as usize;
    let mut best: Option<(u8, String)> = None;
    let mut names = Vec::new();
    for i in 0..count {
        let r = 6 + 12 * i;
        let (pid, eid, lang, nid) = (
            be16(&name, r)?,
            be16(&name, r + 2)?,
            be16(&name, r + 4)?,
            be16(&name, r + 6)?,
        );
        if !matches!(nid, 1 | 4 | 6 | 16) {
            continue;
        }
        let (len, off) = (be16(&name, r + 8)? as usize, be16(&name, r + 10)? as usize);
        let Some(bytes) = name.get(storage + off..storage + off + len) else {
            continue;
        };
        let s = match (pid, eid) {
            (3, 1) | (3, 10) | (0, _) => {
                let u: Vec<u16> = bytes
                    .chunks_exact(2)
                    .map(|c| u16::from_be_bytes([c[0], c[1]]))
                    .collect();
                String::from_utf16_lossy(&u)
            }
            (1, 0) => bytes.iter().map(|&b| b as char).collect(),
            _ => continue,
        };
        if matches!(nid, 4 | 6) {
            names.push(s.to_lowercase());
            continue;
        }
        // typographic family (16) beats legacy family (1); English beats others
        let score = (if nid == 16 { 4 } else { 0 }) + if lang == 0x409 || pid == 1 { 2 } else { 1 };
        if best.as_ref().map(|b| score > b.0).unwrap_or(true) {
            best = Some((score, s));
        }
    }
    let family = best?.1;
    Some(FaceInfo {
        path: path.to_path_buf(),
        index,
        family,
        weight,
        weights,
        italic,
        monospace,
        color,
        names,
        cmap,
    })
}

fn scan_file(path: &Path, out: &mut Vec<FaceInfo>) {
    let Ok(mut f) = File::open(path) else { return };
    let Some(magic) = read_at(&mut f, 0, 12) else {
        return;
    };
    if &magic[0..4] == b"ttcf" {
        let n = be32(&magic, 8).unwrap_or(0).min(64);
        let Some(offs) = read_at(&mut f, 12, 4 * n as usize) else {
            return;
        };
        for i in 0..n {
            if let Some(o) = be32(&offs, 4 * i as usize) {
                if let Some(fi) = scan_face(&mut f, path, i, o as u64) {
                    out.push(fi);
                }
            }
        }
    } else if let Some(fi) = scan_face(&mut f, path, 0, 0) {
        out.push(fi);
    }
}

fn walk(dir: &Path, depth: u32, out: &mut Vec<PathBuf>) {
    if depth > 8 {
        return;
    }
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            walk(&p, depth + 1, out);
        } else if let Some(ext) = p.extension().and_then(|e| e.to_str()) {
            if matches!(
                ext.to_ascii_lowercase().as_str(),
                "ttf" | "ttc" | "otf" | "otc"
            ) {
                out.push(p);
            }
        }
    }
}

/// Parse a `:`-separated list of directories.
fn env_dirs(var: &str) -> Option<Vec<PathBuf>> {
    let v = std::env::var(var).ok()?;
    Some(
        v.split(':')
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .collect(),
    )
}

/// The font files the Chromium references under `tests/differential` were
/// recorded with: the DejaVu core set (no real DejaVu Sans oblique, so an
/// italic DejaVu Sans is a synthetic slant) and Liberation.
pub const REFERENCE_FONT_FILES: &[&str] = &[
    "DejaVuSans.ttf",
    "DejaVuSans-Bold.ttf",
    "DejaVuSerif.ttf",
    "DejaVuSerif-Bold.ttf",
    "DejaVuSansMono.ttf",
    "DejaVuSansMono-Bold.ttf",
    "DejaVuSansMono-Oblique.ttf",
    "DejaVuSansMono-BoldOblique.ttf",
    "LiberationSans-Regular.ttf",
    "LiberationSans-Bold.ttf",
    "LiberationSans-Italic.ttf",
    "LiberationSans-BoldItalic.ttf",
    "LiberationSerif-Regular.ttf",
    "LiberationSerif-Bold.ttf",
    "LiberationSerif-Italic.ttf",
    "LiberationSerif-BoldItalic.ttf",
    "LiberationMono-Regular.ttf",
    "LiberationMono-Bold.ttf",
    "LiberationMono-Italic.ttf",
    "LiberationMono-BoldItalic.ttf",
];

/// Default font directories for this platform.
///
/// `CELLSURF_FONT_DIRS_ONLY` (`:`-separated) replaces the whole list;
/// `CELLSURF_FONT_DIRS` adds directories in front of the defaults.
pub fn system_font_dirs() -> Vec<PathBuf> {
    if let Some(only) = env_dirs("CELLSURF_FONT_DIRS_ONLY") {
        return only;
    }
    let mut v = Vec::new();
    if let Some(extra) = env_dirs("CELLSURF_FONT_DIRS") {
        v.extend(extra);
    }
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_default();
    for d in [
        "/usr/share/fonts",
        "/usr/local/share/fonts",
        "/System/Library/Fonts",
        "/Library/Fonts",
    ] {
        v.push(PathBuf::from(d));
    }
    v.push(home.join(".fonts"));
    v.push(home.join(".local/share/fonts"));
    v.push(home.join("Library/Fonts"));
    v
}

/// Concrete families tried for each CSS generic family, in order.
pub fn generic_candidates(name: &str) -> &'static [&'static str] {
    match name {
        "serif" | "ui-serif" => &[
            "Liberation Serif",
            "Tinos",
            "Times New Roman",
            "DejaVu Serif",
            "Noto Serif",
            "FreeSerif",
            "Georgia",
            "Times",
        ],
        "monospace" | "ui-monospace" => &[
            "DejaVu Sans Mono",
            "Liberation Mono",
            "Noto Sans Mono",
            "JetBrains Mono",
            "Cousine",
            "FreeMono",
            "Menlo",
            "Courier New",
            "Courier",
        ],
        "emoji" => &[
            "Noto Color Emoji",
            "Apple Color Emoji",
            "Twemoji",
            "Twitter Color Emoji",
            "JoyPixels",
            "DejaVu Sans",
        ],
        "cursive" | "fantasy" | "sans-serif" | "system-ui" | "ui-sans-serif" | "-apple-system"
        | "blinkmacsystemfont" | "math" | "fangsong" | "ui-rounded" => &[
            "Liberation Sans",
            "Arimo",
            "Arial",
            "Helvetica",
            "DejaVu Sans",
            "Noto Sans",
            "FreeSans",
            "Verdana",
            "Carlito",
        ],
        _ => &[],
    }
}

/// Map common proprietary names to metric-compatible free families.
fn alias(name: &str) -> Option<&'static str> {
    Some(match name {
        "arial" | "helvetica" | "helvetica neue" | "segoe ui" | "roboto" | "open sans"
        | "inter" | "lato" => "Liberation Sans",
        "times new roman" | "times" | "georgia" | "cambria" => "Liberation Serif",
        "courier new" | "courier" | "consolas" | "monaco" | "menlo" | "sf mono" => {
            "Liberation Mono"
        }
        "calibri" => "Carlito",
        _ => return None,
    })
}

/// A family name as names are compared: unquoted, lowercase.
pub(crate) fn family_name(name: &str) -> String {
    name.trim().trim_matches(['"', '\'']).to_lowercase()
}

impl FontDb {
    /// Scan the system font directories.
    pub fn system() -> FontDb {
        FontDb::from_dirs(&system_font_dirs())
    }

    /// The system's fonts, restricted to [`REFERENCE_FONT_FILES`], so that
    /// tests compared against recorded Chromium output do not depend on
    /// which other fonts the machine has.
    pub fn reference() -> FontDb {
        FontDb::from_dirs_filtered(&system_font_dirs(), |p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| REFERENCE_FONT_FILES.contains(&n))
        })
    }

    pub fn from_dirs(dirs: &[PathBuf]) -> FontDb {
        FontDb::from_dirs_filtered(dirs, |_| true)
    }

    fn from_dirs_filtered(dirs: &[PathBuf], keep: impl Fn(&Path) -> bool) -> FontDb {
        let mut files = Vec::new();
        for d in dirs {
            walk(d, 0, &mut files);
        }
        files.retain(|f| keep(f));
        files.sort();
        files.dedup();
        let mut faces = Vec::new();
        for f in &files {
            scan_file(f, &mut faces);
        }
        FontDb::new(faces, None)
    }

    pub(crate) fn new(faces: Vec<FaceInfo>, web: Option<Web>) -> FontDb {
        let mut families: HashMap<String, Vec<usize>> = HashMap::new();
        for (i, f) in faces.iter().enumerate() {
            families.entry(f.family.to_lowercase()).or_default().push(i);
        }
        FontDb {
            faces,
            families,
            web,
            instances: Mutex::default(),
            loaded: Mutex::default(),
            glyphs: Mutex::default(),
            fallback: Mutex::default(),
            cmaps: Mutex::default(),
            grid: None,
        }
    }

    /// A stand-in for real fonts that lays text out on a terminal's cell
    /// grid: every character is `char_width` cells of `width` x `height`
    /// (CSS px) whatever its font and size. It has no glyphs to draw;
    /// `outlines` has those of SVG text.
    pub fn on_grid(
        width: f32,
        height: f32,
        char_width: fn(char) -> usize,
        outlines: Arc<FontDb>,
    ) -> FontDb {
        FontDb {
            grid: Some(Grid {
                width,
                height,
                char_width,
                outlines,
            }),
            ..FontDb::new(Vec::new(), None)
        }
    }

    /// The height of a line of text, if text is laid out on a cell grid.
    pub fn grid_line(&self) -> Option<f32> {
        self.grid.as_ref().map(|g| g.height)
    }

    /// The fonts to draw text as shapes with.
    pub fn outlines(&self) -> &FontDb {
        self.grid.as_ref().map_or(self, |g| &g.outlines)
    }

    /// The same, to keep: `db` itself unless it is a cell grid.
    pub fn real(db: &Arc<FontDb>) -> Arc<FontDb> {
        db.grid.as_ref().map_or(db, |g| &g.outlines).clone()
    }

    /// The database that `face` belongs to, when that is not this one.
    fn owner(&self, face: usize) -> Option<&FontDb> {
        self.web
            .as_ref()
            .filter(|_| face < WEB_ID)
            .map(|w| &*w.base)
    }

    /// The id of an instance made earlier, or of the one `make` returns.
    pub(crate) fn instance(
        &self,
        source: usize,
        settings: &[([u8; 4], f32)],
        make: impl FnOnce() -> Font,
    ) -> (usize, Arc<Font>) {
        let first = if self.web.is_some() {
            WEB_ID
        } else {
            self.faces.len()
        };
        let fixed = settings.iter().map(|&(t, v)| (t, (v * 100.0) as i32));
        let key = (source, fixed.collect());
        let mut all = self.instances.lock().unwrap();
        let known = all.ids.get(&key).copied().or_else(|| {
            let full = all.fonts.len() >= MAX_INSTANCES;
            let mut same = all.ids.iter().filter(|(k, _)| full && k.0 == source);
            same.next().map(|(_, &i)| i)
        });
        let i = known.unwrap_or_else(|| {
            all.fonts.push(Arc::new(make()));
            let i = all.fonts.len() - 1;
            all.ids.insert(key, i);
            i
        });
        (first + i, all.fonts[i].clone())
    }

    /// System face `i` for text of `spec`: the right instance, when it is
    /// variable.
    pub(crate) fn pick_system(&self, i: usize, spec: &FontSpec) -> Option<Pick> {
        let info = self.faces.get(i)?;
        let mut font = self.font(i)?;
        let mut face = i;
        let mut italic = info.italic;
        if !font.axes.is_empty() {
            let mut settings = vec![
                (*b"wght", spec.weight as f32),
                (*b"opsz", spec.size.round()),
            ];
            if spec.italic && !italic {
                settings.extend([(*b"ital", 1.0), (*b"slnt", -14.0)]);
                italic = font.axis(b"ital").or(font.axis(b"slnt")).is_some();
            }
            settings.retain(|s| font.axis(&s.0).is_some());
            (face, font) = self.instance(i, &settings, || font.instance(&settings));
        }
        Some(Pick {
            face,
            font,
            synth: Synthesis {
                bold: spec.weight >= 600 && info.weights.1 < 550,
                italic: spec.italic && !italic,
            },
            monospace: info.monospace,
        })
    }

    /// The system font `local(name)` names, by full or PostScript name (or
    /// one with the same metrics).
    pub fn local_font(&self, name: &str) -> Option<Arc<Font>> {
        let name = name.trim().to_lowercase();
        let named = |f: &FaceInfo| f.names.contains(&name);
        let i = self
            .faces
            .iter()
            .position(named)
            .or_else(|| self.best_in_family(alias(&name)?, 400, false))?;
        self.font(i)
    }

    /// Bytes of coverage held by the glyph cache.
    #[cfg(test)]
    pub(crate) fn cached_glyph_bytes(&self) -> usize {
        let cache = self.glyphs.lock().unwrap();
        cache.map.values().map(|g| g.coverage.len()).sum()
    }

    pub fn font(&self, face: usize) -> Option<Arc<Font>> {
        if let Some(db) = self.owner(face) {
            return db.font(face);
        }
        if let Some(i) = face.checked_sub(if self.web.is_some() {
            WEB_ID
        } else {
            self.faces.len()
        }) {
            return self.instances.lock().unwrap().fonts.get(i).cloned();
        }
        let mut loaded = self.loaded.lock().unwrap();
        if let Some(f) = loaded.get(&face) {
            return f.clone();
        }
        let info = self.faces.get(face)?;
        let font = read_shared(&info.path)
            .and_then(|d| Font::parse(d, info.index))
            .map(Arc::new);
        loaded.insert(face, font.clone());
        font
    }

    fn best_in_family(&self, family: &str, weight: u16, italic: bool) -> Option<usize> {
        let faces = self.families.get(&family.to_lowercase())?;
        faces
            .iter()
            .map(|&i| (i, &self.faces[i]))
            .min_by_key(|(_, f)| {
                let nearest = weight.clamp(f.weights.0, f.weights.1.max(f.weights.0));
                let w = (nearest as i32 - weight as i32).abs()
                    // CSS rule: for bold requests prefer heavier, for light prefer lighter
                    + if (weight >= 600) != (nearest >= 600) { 300 } else { 0 };
                w + if f.italic != italic { 1000 } else { 0 }
            })
            .map(|(i, _)| i)
    }

    /// The face for one name of a CSS font-family list.
    pub(crate) fn in_family(&self, name: &str, weight: u16, italic: bool) -> Option<usize> {
        let f = family_name(name);
        let generic = generic_candidates(&f);
        if !generic.is_empty() {
            return generic
                .iter()
                .find_map(|c| self.best_in_family(c, weight, italic));
        }
        self.best_in_family(&f, weight, italic)
            .or_else(|| self.best_in_family(alias(&f)?, weight, italic))
    }

    /// Resolve a CSS font-family list to a face.
    pub fn query(&self, families: &[String], weight: u16, italic: bool) -> Option<usize> {
        families
            .iter()
            .map(String::as_str)
            .chain(["sans-serif"])
            .find_map(|f| self.in_family(f, weight, italic))
            .or((!self.faces.is_empty()).then_some(0))
    }

    /// A face containing `c`, for when the primary face lacks it: if it can,
    /// one with colour glyphs for `color`, and one without them otherwise.
    pub fn fallback_for(&self, c: char, mono: bool, color: bool) -> Option<usize> {
        let key = (c, mono, color);
        if let Some(r) = self.fallback.lock().unwrap().get(&key) {
            return *r;
        }
        let mut order: Vec<usize> = (0..self.faces.len()).collect();
        // prefer regular-weight upright faces of common families
        order.sort_by_key(|&i| {
            let f = &self.faces[i];
            let fam = f.family.to_lowercase();
            let pref = if fam.starts_with("dejavu sans") {
                0
            } else if fam.starts_with("noto") {
                1
            } else if fam.contains("liberation") {
                2
            } else if fam.starts_with("wenquanyi") {
                3 // has Chinese, Japanese and Korean, so lines do not mix fonts
            } else {
                5
            };
            (
                (f.color != color) as u8,
                pref,
                f.italic as u8,
                (f.weight as i32 - 400).abs(),
                (f.monospace != mono) as u8,
            )
        });
        // only a face that has the character is worth loading
        let found = order
            .into_iter()
            .find(|&i| self.covers(i, c) && self.font(i).is_some_and(|f| f.has_glyph(c)));
        self.fallback.lock().unwrap().insert(key, found);
        found
    }

    /// Does system face `i` map `c` to a glyph? Reads just its `cmap`.
    fn covers(&self, i: usize, c: char) -> bool {
        let mut cmaps = self.cmaps.lock().unwrap();
        let table = cmaps.entry(i).or_insert_with(|| {
            let info = &self.faces[i];
            let (at, len) = info.cmap;
            let read = |mut f| read_at(&mut f, at, len.min(MAX_CMAP));
            let table = File::open(&info.path).ok().and_then(read);
            table.unwrap_or_default()
        });
        let glyph = Cmap::find(table).and_then(|m| m.lookup(table, c as u32));
        glyph.is_some_and(|g| g != 0)
    }

    /// Rasterize glyph `gid` of `face` at `px` pixels per em, with a
    /// horizontal sub-pixel offset quantized to quarters.
    pub fn glyph(
        &self,
        face: usize,
        gid: u16,
        px: f32,
        subpixel: f32,
        synth: Synthesis,
    ) -> Option<Arc<GlyphBitmap>> {
        if let Some(db) = self.owner(face) {
            return db.glyph(face, gid, px, subpixel, synth);
        }
        let q = ((subpixel.fract() * 4.0).round() as u8) % 4;
        let key = (face, gid, (px * 64.0).round() as u32, q, synth);
        if let Some(g) = self.glyphs.lock().unwrap().map.get(&key) {
            return Some(g.clone());
        }
        let font = self.font(face)?;
        if font.is_color() {
            if let Some(p) = font.color_glyph(gid, px) {
                return Some(self.keep_glyph(
                    key,
                    GlyphBitmap {
                        width: p.width,
                        height: p.height,
                        left: p.left,
                        top: p.top,
                        coverage: p.alpha,
                        colors: Some(p.colors),
                    },
                ));
            }
        }
        let outline = font.outline(gid)?;
        let scale = px / font.units_per_em as f32;
        let skew = if synth.italic { 0.2 } else { 0.0 };
        let bold_extra = if synth.bold {
            (px / 24.0).max(1.0).ceil()
        } else {
            0.0
        };
        let bmp = if outline.contours.is_empty() {
            GlyphBitmap {
                width: 0,
                height: 0,
                left: 0,
                top: 0,
                coverage: Vec::new(),
                colors: None,
            }
        } else {
            let xmin = outline.x_min * scale + outline.y_min.min(0.0) * scale * skew;
            let xmax = outline.x_max * scale + outline.y_max.max(0.0) * scale * skew + bold_extra;
            // The bitmap's extent in floating point first, so a huge, infinite
            // or NaN size (a negative one has negative extents) is refused
            // before anything is allocated or flattened; the outline's points
            // lie inside it, and extents that pass are small exact integers.
            let left = (xmin + q as f32 * 0.25).floor() - 1.0;
            let top = (outline.y_max * scale).ceil() + 1.0;
            let w = (xmax + q as f32 * 0.25).ceil() - left + 2.0;
            let h = top - (outline.y_min * scale).floor() + 2.0;
            let area = w.abs() * h.abs();
            if area.is_nan() || area > MAX_GLYPH_PIXELS as f32 {
                return None;
            }
            let (left, top) = (left as i32, top as i32);
            let (w, h) = (w.max(1.0) as usize, h.max(1.0) as usize);
            let mut cov = raster::rasterize(
                &outline,
                scale,
                -left as f32 + q as f32 * 0.25,
                top as f32,
                w,
                h,
                skew,
            );
            if bold_extra > 0.0 {
                // synthetic bold: dilate horizontally
                let shift = bold_extra as usize;
                for y in 0..h {
                    let row = &mut cov[y * w..(y + 1) * w];
                    for x in (0..w).rev() {
                        let mut m = row[x];
                        for s in 1..=shift {
                            if x >= s {
                                m = m.max(row[x - s]);
                            }
                        }
                        row[x] = m;
                    }
                }
            }
            GlyphBitmap {
                width: w as u32,
                height: h as u32,
                left,
                top,
                coverage: cov,
                colors: None,
            }
        };
        Some(self.keep_glyph(key, bmp))
    }

    fn keep_glyph(&self, key: GlyphKey, g: GlyphBitmap) -> Arc<GlyphBitmap> {
        let g = Arc::new(g);
        let size = g.bytes();
        let mut cache = self.glyphs.lock().unwrap();
        if cache.map.len() > 20_000 || cache.bytes + size > GLYPH_CACHE_BYTES {
            cache.map.clear();
            cache.bytes = 0;
        }
        if let Some(old) = cache.map.insert(key, g.clone()) {
            cache.bytes -= old.bytes();
        }
        cache.bytes += size;
        g
    }
}
