//! `@font-face`: reading the rules out of style sheets, and the state of a
//! page's web fonts. A font file is fetched when text first needs it (see
//! [`FontDb::take_wanted`]); until it is there the next family in the list
//! is shown (as with `font-display: swap`).

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Arc;

use cs_css::parser::{parse_block_contents, parse_component_values, split_commas, Cv};
use cs_css::tokenizer::Token;
use cs_css::{media, MediaContext};
use cs_font::ttf::Font;
use cs_font::{FontDb, WebFace, WebState};
use cs_net::url::Url;

/// Rules a page may have, and font files it may load (a CJK family is
/// split into about 120 of each).
const MAX_RULES: usize = 4000;
const MAX_FILES: usize = 400;
/// Bytes of unpacked font files a page may hold.
const MAX_BYTES: usize = 128 << 20;

/// One entry of `src`.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Source {
    Local(String),
    Url(String),
}

/// An `@font-face` rule.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Rule {
    pub face: WebFace,
    pub sources: Vec<Source>,
}

// ----------------------------------------------------------------- parsing

/// Add the `@font-face` rules of a style sheet that apply to `media`.
pub(crate) fn collect(css: &str, base: &Url, media: &MediaContext, out: &mut Vec<Rule>) {
    let lower = css.to_ascii_lowercase();
    if lower.contains("@font-face") {
        walk(
            &parse_component_values(&quote_ranges(css, &lower)),
            base,
            media,
            out,
        );
    }
}

/// `css` with the value of every `unicode-range` in quotes: `U+1E00-1EFF`
/// is no token of its own, and as numbers its digits would be lost.
fn quote_ranges(css: &str, lower: &str) -> String {
    const NAME: &str = "unicode-range";
    let mut out = String::with_capacity(css.len() + 64);
    let mut at = 0;
    while let Some(i) = lower[at..].find(NAME) {
        let name_end = at + i + NAME.len();
        let rest = &css[name_end..];
        let value = rest.len() - rest.trim_start().len();
        let end = rest.find([';', '}']).unwrap_or(rest.len());
        out.push_str(&css[at..name_end]);
        at = name_end;
        if rest[value..].starts_with(':') && !rest[..end].contains(['"', '\n', '\\']) {
            out.push_str(&format!(":\"{}\"", &rest[value + 1..end]));
            at += end;
        }
    }
    out.push_str(&css[at..]);
    out
}

fn walk(cvs: &[Cv], base: &Url, ctx: &MediaContext, out: &mut Vec<Rule>) {
    let mut it = cvs.iter();
    while let Some(cv) = it.next() {
        let Cv::Tok(Token::AtKeyword(name)) = cv else {
            continue;
        };
        let mut prelude = Vec::new();
        let block = loop {
            match it.next() {
                None | Some(Cv::Tok(Token::Semicolon)) => break None,
                Some(Cv::Block('{', b)) => break Some(b),
                Some(c) => prelude.push(c.clone()),
            }
        };
        let Some(block) = block else { continue };
        let accepts = |name: &str, value: &[Cv]| {
            cs_css::cascade::supports_declaration(name, &cs_css::parser::to_css(value))
        };
        match name.to_ascii_lowercase().as_str() {
            "font-face" if out.len() < MAX_RULES => out.extend(rule(block, base)),
            "media" if media::evaluate(&prelude, ctx) => walk(block, base, ctx, out),
            "supports" if media::supports(&prelude, &accepts) => walk(block, base, ctx, out),
            "layer" | "container" => walk(block, base, ctx, out),
            _ => {}
        }
    }
}

/// Read a rule's descriptors; `None` without a family or a usable source.
fn rule(block: &[Cv], base: &Url) -> Option<Rule> {
    let mut face = WebFace::new("");
    let mut sources = Vec::new();
    for d in parse_block_contents(block).0 {
        let v: Vec<Cv> = d.value.into_iter().filter(|c| !c.is_ws()).collect();
        let Some(first) = v.first() else { continue };
        let word = first.ident().unwrap_or("").to_ascii_lowercase();
        let percent = || match first {
            Cv::Tok(Token::Percentage(p)) if *p >= 0.0 => Some(*p as f32 / 100.0),
            _ => None,
        };
        match d.name.as_str() {
            "font-family" => face.family = name(&v),
            "src" => {
                // a later `src` replaces an earlier one it can improve on
                // (the old trick for browsers without WOFF)
                let s: Vec<Source> = split_commas(&v)
                    .iter()
                    .filter_map(|c| source(c, base))
                    .collect();
                if !s.is_empty() {
                    sources = s;
                }
            }
            "font-weight" => {
                let w: Vec<u16> = v.iter().filter_map(weight).collect();
                if let (Some(&a), Some(&b)) = (w.first(), w.last()) {
                    face.weights = Some((a.min(b), a.max(b)));
                }
            }
            "font-style" => {
                face.italic = matches!(word.as_str(), "italic" | "oblique");
                let angles = v.iter().filter_map(|c| match c {
                    Cv::Tok(Token::Dimension(a, u)) if u.eq_ignore_ascii_case("deg") => {
                        Some(*a as f32)
                    }
                    _ => None,
                });
                face.angle = angles.reduce(f32::max).unwrap_or(14.0);
            }
            "font-stretch" | "font-width" => {
                let w: Vec<f32> = v.iter().filter_map(stretch).collect();
                if let (Some(&a), Some(&b)) = (w.first(), w.last()) {
                    face.stretch = (a.min(b), a.max(b));
                }
            }
            "unicode-range" => {
                if let Cv::Tok(Token::Str(s)) = first {
                    face.ranges = ranges(s).unwrap_or_default();
                }
            }
            "font-variation-settings" => {
                face.settings = split_commas(&v).iter().filter_map(|s| setting(s)).collect();
            }
            "size-adjust" => face.size_adjust = percent().unwrap_or(1.0),
            "ascent-override" => face.ascent = percent(),
            "descent-override" => face.descent = percent(),
            "line-gap-override" => face.line_gap = percent(),
            _ => {}
        }
    }
    (!face.family.is_empty() && !sources.is_empty()).then_some(Rule { face, sources })
}

/// A family or font name: a string, or identifiers.
fn name(v: &[Cv]) -> String {
    match v {
        [Cv::Tok(Token::Str(s))] => s.clone(),
        _ => v.iter().filter_map(Cv::ident).collect::<Vec<_>>().join(" "),
    }
}

/// An entry of `src`, unless it names a format we cannot read.
fn source(v: &[Cv], base: &Url) -> Option<Source> {
    let url = match v.first()? {
        Cv::Func(f, a) if f.eq_ignore_ascii_case("local") => {
            let a: Vec<Cv> = a.iter().filter(|c| !c.is_ws()).cloned().collect();
            return Some(Source::Local(name(&a)));
        }
        Cv::Tok(Token::Url(u)) => u,
        Cv::Func(f, a) if f.eq_ignore_ascii_case("url") => a.iter().find_map(|c| match c {
            Cv::Tok(Token::Str(s)) => Some(s),
            _ => None,
        })?,
        _ => return None,
    };
    for c in &v[1..] {
        match c {
            Cv::Func(f, a) if f.eq_ignore_ascii_case("format") => {
                let known = a.iter().any(|c| {
                    let s = match c {
                        Cv::Tok(Token::Str(s) | Token::Ident(s)) => s.to_ascii_lowercase(),
                        _ => return false,
                    };
                    matches!(
                        s.trim_end_matches("-variations"),
                        "woff2" | "woff" | "truetype" | "opentype" | "collection"
                    )
                });
                if !known {
                    return None;
                }
            }
            // colour fonts, Graphite, incremental transfer
            Cv::Func(f, a) if f.eq_ignore_ascii_case("tech") => {
                let known = |s: &str| {
                    ["variations", "features-opentype"]
                        .iter()
                        .any(|k| s.eq_ignore_ascii_case(k))
                };
                if a.iter().filter_map(Cv::ident).any(|s| !known(s)) {
                    return None;
                }
            }
            _ => {}
        }
    }
    Some(Source::Url(base.join(url).ok()?.to_string()))
}

fn weight(c: &Cv) -> Option<u16> {
    match c {
        Cv::Tok(Token::Number(n, _)) if (1.0..=1000.0).contains(n) => Some(*n as u16),
        _ => match c.ident()?.to_ascii_lowercase().as_str() {
            "normal" => Some(400),
            "bold" => Some(700),
            _ => None,
        },
    }
}

fn stretch(c: &Cv) -> Option<f32> {
    if let Cv::Tok(Token::Percentage(p)) = c {
        return Some(*p as f32);
    }
    Some(match c.ident()?.to_ascii_lowercase().as_str() {
        "ultra-condensed" => 50.0,
        "extra-condensed" => 62.5,
        "condensed" => 75.0,
        "semi-condensed" => 87.5,
        "normal" => 100.0,
        "semi-expanded" => 112.5,
        "expanded" => 125.0,
        "extra-expanded" => 150.0,
        "ultra-expanded" => 200.0,
        _ => return None,
    })
}

/// `"wght" 350`
fn setting(v: &[Cv]) -> Option<([u8; 4], f32)> {
    match v {
        [Cv::Tok(Token::Str(tag)), Cv::Tok(Token::Number(n, _))] => {
            Some((tag.as_bytes().try_into().ok()?, *n as f32))
        }
        _ => None,
    }
}

/// `U+26, U+0-7F, U+4??`; `None` when any part is invalid.
fn ranges(s: &str) -> Option<Vec<(u32, u32)>> {
    let hex = |h: &str| u32::from_str_radix(h, 16).ok();
    s.split(',')
        .map(|r| {
            let r = r.trim();
            let r = r.strip_prefix("U+").or_else(|| r.strip_prefix("u+"))?;
            let (a, b) = match r.split_once('-') {
                Some((a, b)) => (hex(a)?, hex(b)?),
                None => (hex(&r.replace('?', "0"))?, hex(&r.replace('?', "F"))?),
            };
            (a <= b && a <= 0x10FFFF).then_some((a, b))
        })
        .collect()
}

// ----------------------------------------------------------------- loading

thread_local! {
    static STYLING: RefCell<Option<Arc<FontDb>>> = const { RefCell::new(None) };
}

/// The fonts of the page being styled on this thread, for `ex` units (whose
/// lookup is global, see `cs_css::values::set_x_height_provider`).
pub(crate) fn styling_fonts() -> Option<Arc<FontDb>> {
    STYLING.with(|s| s.borrow().clone())
}

/// Makes `fonts` the [`styling_fonts`] until dropped.
pub(crate) struct Styling;

impl Styling {
    pub fn new(fonts: Option<Arc<FontDb>>) -> Styling {
        STYLING.with(|s| *s.borrow_mut() = fonts);
        Styling
    }
}

impl Drop for Styling {
    fn drop(&mut self) {
        STYLING.with(|s| *s.borrow_mut() = None);
    }
}

enum File {
    Loading,
    Failed,
    Ready(Arc<Font>),
}

/// A page's web fonts.
#[derive(Default)]
pub(crate) struct WebFonts {
    rules: Vec<Rule>,
    /// The page's font database; `None` until it is (re)built.
    db: Option<Arc<FontDb>>,
    /// The system's fonts, which `db` is on top of.
    system: Option<Arc<FontDb>>,
    /// Font files by URL. They outlive changes to the rules.
    files: HashMap<String, File>,
    /// The URL that each rule is waiting for.
    waiting: Vec<Option<String>>,
    bytes: usize,
    /// Text measures differently since [`Self::take_changed`].
    changed: bool,
}

impl WebFonts {
    /// Replace the page's rules. Returns whether they changed.
    pub fn set_rules(&mut self, rules: Vec<Rule>) -> bool {
        let changed = rules != self.rules;
        if changed {
            self.rules = rules;
            self.db = None;
        }
        changed
    }

    /// The fonts to lay out and paint the page with: in text mode always
    /// `system`, whose characters are the terminal's.
    pub fn db(&mut self, system: &Arc<FontDb>) -> Arc<FontDb> {
        if self.rules.is_empty() || system.grid_line().is_some() {
            return system.clone();
        }
        if let Some(db) = &self.db {
            return db.clone();
        }
        let faces = self.rules.iter().map(|r| r.face.clone()).collect();
        let db = Arc::new(FontDb::with_web_faces(system.clone(), faces));
        self.db = Some(db.clone());
        self.system = Some(system.clone());
        self.waiting = vec![None; self.rules.len()];
        // files already here need no second round
        for i in 0..self.rules.len() {
            let started = self.rules[i].sources.iter().any(|s| match s {
                Source::Url(u) => self.files.contains_key(u),
                Source::Local(_) => false,
            });
            if started {
                self.load(i, &mut |_| false);
            }
        }
        db
    }

    /// Is a font that text needs still on its way?
    pub fn loading(&self) -> bool {
        self.db.is_some() && self.waiting.iter().any(Option::is_some)
    }

    /// Did a font become usable since the last call?
    pub fn take_changed(&mut self) -> bool {
        std::mem::take(&mut self.changed)
    }

    /// The database as last built, if the page has web fonts.
    pub fn web(&self) -> Option<Arc<FontDb>> {
        self.db.clone()
    }

    /// The same as [`WebFonts::db`], as last built.
    pub fn current(&self, system: &Arc<FontDb>) -> Arc<FontDb> {
        let own = self.db.as_ref().filter(|_| system.grid_line().is_none());
        own.unwrap_or(system).clone()
    }

    /// Start loading the fonts that text has asked for. `fetch` requests a
    /// URL, or refuses. Returns whether a font became usable at once.
    pub fn load_wanted(&mut self, fetch: &mut dyn FnMut(&str) -> bool) -> bool {
        let wanted = self.db.as_ref().map(|d| d.take_wanted());
        let mut ready = false;
        for i in wanted.unwrap_or_default() {
            ready |= self.load(i, fetch);
        }
        ready
    }

    /// Settle rule `i` on its first source that is, or may come to be,
    /// usable. Returns whether its font is ready.
    fn load(&mut self, i: usize, fetch: &mut dyn FnMut(&str) -> bool) -> bool {
        let mut state = WebState::Failed;
        self.waiting[i] = None;
        for s in &self.rules[i].sources {
            let url = match s {
                Source::Local(name) => {
                    match self.system.as_ref().and_then(|d| d.local_font(name)) {
                        Some(f) => {
                            state = WebState::Ready(f);
                            break;
                        }
                        None => continue,
                    }
                }
                Source::Url(u) => u,
            };
            if !self.files.contains_key(url) {
                let ok = self.files.len() < MAX_FILES && fetch(url);
                let file = if ok { File::Loading } else { File::Failed };
                self.files.insert(url.clone(), file);
            }
            match &self.files[url] {
                File::Failed => continue,
                File::Loading => {
                    self.waiting[i] = Some(url.clone());
                    state = WebState::Loading;
                }
                File::Ready(f) => state = WebState::Ready(f.clone()),
            }
            break;
        }
        let ready = matches!(state, WebState::Ready(_));
        self.changed |= ready;
        if let Some(db) = &self.db {
            db.set_web_state(i, state);
        }
        ready
    }

    /// A font file arrived (`None`: it failed). Rules that waited for it
    /// use it, or go on to their next source.
    pub fn file_done(
        &mut self,
        url: &str,
        font: Option<Arc<Font>>,
        fetch: &mut dyn FnMut(&str) -> bool,
    ) {
        let size = font.as_ref().map_or(0, |f| f.byte_len());
        let font = font.filter(|_| self.bytes + size <= MAX_BYTES);
        let file = match font {
            Some(f) => {
                self.bytes += size;
                File::Ready(f)
            }
            None => File::Failed,
        };
        self.files.insert(url.to_string(), file);
        for i in 0..self.waiting.len() {
            if self.waiting[i].as_deref() == Some(url) {
                self.load(i, fetch);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rules(css: &str) -> Vec<Rule> {
        let base = Url::parse("https://a.example/css/site.css").unwrap();
        let mut out = Vec::new();
        collect(css, &base, &MediaContext::default(), &mut out);
        out
    }

    #[test]
    fn descriptors() {
        let r = rules(
            r#"@font-face { font-family: "My Font"; font-style: oblique 5deg 12deg;
                font-weight: 200 bold; font-stretch: condensed; font-display: swap;
                src: url(old.eot);
                src: url("old.eot?#iefix") format("embedded-opentype"), local(My Font Bold),
                     url(../f.woff2) format("woff2"), url(f.svg#x) format('svg'), url(f.ttf);
                UNICODE-RANGE: U+0025-00FF, u+4??, U+1E00-1E9F;
                font-variation-settings: "SOFT" 50, "opsz" 9.5;
                size-adjust: 90%; ascent-override: 80.5%; line-gap-override: normal }"#,
        );
        let [r] = &r[..] else {
            panic!("{r:?}");
        };
        let mut want = WebFace::new("My Font");
        want.italic = true;
        want.angle = 12.0;
        want.weights = Some((200, 700));
        want.stretch = (75.0, 75.0);
        want.ranges = vec![(0x25, 0xFF), (0x400, 0x4FF), (0x1E00, 0x1E9F)];
        want.settings = vec![(*b"SOFT", 50.0), (*b"opsz", 9.5)];
        want.size_adjust = 0.9;
        want.ascent = Some(0.805);
        assert_eq!(r.face, want);
        assert_eq!(
            r.sources,
            [
                Source::Local("My Font Bold".into()),
                Source::Url("https://a.example/f.woff2".into()),
                Source::Url("https://a.example/css/f.ttf".into()),
            ]
        );
    }

    #[test]
    fn which_rules_count() {
        let names =
            |css: &str| -> Vec<String> { rules(css).into_iter().map(|r| r.face.family).collect() };
        let face = |n: &str| format!("@font-face{{font-family:{n};src:url(x)}}");
        let css = format!(
            "{} p {{ color: red }} @media print {{ {} }} @media screen {{ {} }}
             @supports (display: grid) {{ {} }} @supports (display: nope) {{ {} }}
             @layer base {{ {} }} @font-face {{ font-family: None }}
             @font-face {{ src: url(x) }} @font-face {{ font-family: Eot; src: url(x) format(eot) }} {}",
            face("a"), face("b"), face("c"), face("d"), face("e"), face("f"), face("g"),
        );
        assert_eq!(names(&css), ["a", "c", "d", "f", "g"]);
        // a range that is cut off, or in the way
        assert_eq!(names("unicode-range"), [""; 0]);
        assert_eq!(
            names("@font-face{font-family:a;src:url(x);unicode-range:"),
            ["a"]
        );
    }
}
