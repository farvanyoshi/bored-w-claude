//! One loaded document and its subresources: stylesheets (with
//! `@import`), images and background images; the cascade → layout → paint
//! pipeline with dirty flags.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use cs_api::Frame;
use cs_css::parser::{parse_stylesheet, Rule};
use cs_css::style::BgImage;
use cs_css::{Cascade, ElementState, MediaContext, StyleMap};
use cs_dom::{Document, NodeId, ROOT};
use cs_font::FontDb;
use cs_layout::{ImageState, LayoutResult, Rect};
use cs_net::fetch::{FetchResult, Fetcher};
use cs_net::http::Request;
use cs_net::url::Url;
use cs_paint::{PaintOptions, Raster};

use crate::Decoder;

/// Stylesheets may hold back the first render for this long.
const BLOCKING_TIMEOUT: Duration = Duration::from_millis(3000);
const MAX_SHEETS: usize = 120;
const MAX_IMAGES: usize = 400;

pub(crate) enum Res {
    Sheet(usize),
    Image(String),
}

pub(crate) struct Sheet {
    /// Base URL for the sheet's relative references.
    pub base: Url,
    pub css: Option<String>,
    /// `media` attribute / `@import` media list, as `@media` prelude text.
    pub media: Option<String>,
    pub pending: bool,
    pub imports: Vec<usize>,
    pub is_import: bool,
}

pub(crate) enum Img {
    Pending,
    Decoding,
    Loaded(Arc<Raster>),
    Failed,
}

pub(crate) struct Page {
    pub url: Url,
    pub base: Url,
    pub doc: Document,
    pub cascade: Cascade,
    pub sheets: Vec<Sheet>,
    pub sheets_dirty: bool,
    pub styles: Option<StyleMap>,
    pub layout: LayoutResult,
    pub images: HashMap<String, Img>,
    pub img_nodes: HashMap<NodeId, (String, f32)>,
    pub bg_urls: HashMap<String, String>,
    pub reqs: HashMap<u64, Res>,
    pub decodes: HashMap<u64, String>,
    pub scroll_x: f32,
    pub scroll_y: f32,
    pub rendered: bool,
    pub created: Instant,
    pub style_dirty: bool,
    pub layout_dirty: bool,
    pub paint_dirty: bool,
    pub total: usize,
    pub done: usize,
    pub has_hover_rules: bool,
    /// Scroll to restore (history navigation) or fragment to scroll to,
    /// applied after the first render.
    pub restore_scroll: Option<f32>,
    pub target: Option<NodeId>,
}

fn media_matches(media: &Option<String>, ctx: &MediaContext) -> bool {
    let Some(m) = media else { return true };
    let m = m.trim();
    if m.is_empty() || m.eq_ignore_ascii_case("all") || m.eq_ignore_ascii_case("screen") {
        return true;
    }
    match parse_stylesheet(&format!("@media {m} {{}}")).first() {
        Some(Rule::Media { query, .. }) => cs_css::media::evaluate(query, ctx),
        _ => true,
    }
}

fn css_request(url: Url) -> Request {
    let mut r = Request::get(url);
    r.headers.set("Accept", "text/css,*/*;q=0.1");
    r
}

fn image_request(url: Url) -> Request {
    let mut r = Request::get(url);
    // only formats cs-codec decodes, so content negotiation avoids WebP/AVIF
    r.headers.set(
        "Accept",
        "image/png,image/jpeg,image/gif,image/bmp;q=0.9,*/*;q=0.5",
    );
    r
}

/// Pick an `<img>` source: `srcset` density candidates nearest above
/// `dpr`, else `src`. Returns (url, density).
fn pick_src(doc: &Document, n: NodeId, dpr: f32) -> Option<(String, f32)> {
    let src = doc.attr(n, "src").map(str::trim).filter(|s| !s.is_empty());
    if let Some(ss) = doc.attr(n, "srcset") {
        let mut cands: Vec<(String, f32)> = Vec::new();
        for c in ss.split(", ") {
            let mut parts = c.split_whitespace();
            let Some(u) = parts.next() else { continue };
            match parts.next() {
                Some(d) if d.ends_with('x') => {
                    if let Ok(v) = d.trim_end_matches('x').parse::<f32>() {
                        cands.push((u.to_string(), v.max(0.1)));
                    }
                }
                Some(d) if d.ends_with('w') => {}
                _ => cands.push((u.to_string(), 1.0)),
            }
        }
        if let Some(s) = src {
            if !cands.iter().any(|c| c.1 == 1.0) {
                cands.push((s.to_string(), 1.0));
            }
        }
        cands.sort_by(|a, b| a.1.partial_cmp(&b.1).unwrap());
        if let Some(c) = cands.iter().find(|c| c.1 >= dpr - 0.01).or(cands.last()) {
            return Some(c.clone());
        }
    }
    src.map(|s| (s.to_string(), 1.0))
}

impl Page {
    pub fn new(url: Url, html: &str, fetcher: &Fetcher, dpr: f32) -> Page {
        let doc = cs_html::parse_document(html, false);
        let mut base = url.clone();
        if let Some(b) = doc
            .elements_by_tag(ROOT, "base")
            .into_iter()
            .find_map(|b| doc.attr(b, "href").map(str::to_string))
        {
            if let Ok(u) = url.join(&b) {
                base = u;
            }
        }
        let mut p = Page {
            url,
            base,
            doc,
            cascade: Cascade::new(),
            sheets: Vec::new(),
            sheets_dirty: true,
            styles: None,
            layout: LayoutResult::empty(),
            images: HashMap::new(),
            img_nodes: HashMap::new(),
            bg_urls: HashMap::new(),
            reqs: HashMap::new(),
            decodes: HashMap::new(),
            scroll_x: 0.0,
            scroll_y: 0.0,
            rendered: false,
            created: Instant::now(),
            style_dirty: true,
            layout_dirty: true,
            paint_dirty: true,
            total: 0,
            done: 0,
            has_hover_rules: false,
            restore_scroll: None,
            target: None,
        };
        p.discover(fetcher, dpr);
        p
    }

    pub fn title(&self) -> String {
        self.doc
            .title()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
    }

    fn submit(&mut self, fetcher: &Fetcher, req: Request, res: Res) {
        let id = fetcher.submit(req);
        self.reqs.insert(id, res);
        self.total += 1;
    }

    fn discover(&mut self, fetcher: &Fetcher, dpr: f32) {
        let nodes: Vec<NodeId> = self.doc.descendants(ROOT).collect();
        for n in nodes {
            let Some(tag) = self.doc.tag(n).map(str::to_string) else {
                continue;
            };
            match tag.as_str() {
                "style" => {
                    if self
                        .doc
                        .ancestors(n)
                        .any(|a| self.doc.is(a, "template") || self.doc.is(a, "svg"))
                    {
                        continue;
                    }
                    let css = self.doc.text_content(n);
                    let media = self.doc.attr(n, "media").map(str::to_string);
                    self.sheets.push(Sheet {
                        base: self.base.clone(),
                        css: Some(css),
                        media,
                        pending: false,
                        imports: Vec::new(),
                        is_import: false,
                    });
                    let i = self.sheets.len() - 1;
                    self.scan_imports(i, fetcher);
                }
                "link" => {
                    let rel = self.doc.attr(n, "rel").unwrap_or("").to_ascii_lowercase();
                    let rels: Vec<&str> = rel.split_whitespace().collect();
                    if !rels.contains(&"stylesheet")
                        || rels.contains(&"alternate")
                        || self.doc.attr(n, "disabled").is_some()
                    {
                        continue;
                    }
                    let Some(href) = self.doc.attr(n, "href") else {
                        continue;
                    };
                    let Ok(u) = self.base.join(href.trim()) else {
                        continue;
                    };
                    if self.sheets.len() >= MAX_SHEETS {
                        continue;
                    }
                    let media = self.doc.attr(n, "media").map(str::to_string);
                    self.sheets.push(Sheet {
                        base: u.clone(),
                        css: None,
                        media,
                        pending: true,
                        imports: Vec::new(),
                        is_import: false,
                    });
                    let i = self.sheets.len() - 1;
                    self.submit(fetcher, css_request(u), Res::Sheet(i));
                }
                "img" => {
                    if let Some((src, density)) = pick_src(&self.doc, n, dpr) {
                        self.want_image(n, &src, density, fetcher);
                    }
                }
                "input" => {
                    if self
                        .doc
                        .attr(n, "type")
                        .map(|t| t.eq_ignore_ascii_case("image"))
                        .unwrap_or(false)
                    {
                        if let Some(src) = self.doc.attr(n, "src").map(str::to_string) {
                            self.want_image(n, &src, 1.0, fetcher);
                        }
                    }
                }
                _ => {}
            }
        }
    }

    fn want_image(&mut self, n: NodeId, src: &str, density: f32, fetcher: &Fetcher) {
        let Ok(u) = self.base.join(src) else { return };
        let key = u.to_string();
        self.img_nodes.insert(n, (key.clone(), density));
        if !self.images.contains_key(&key) {
            if self.images.len() >= MAX_IMAGES {
                self.images.insert(key, Img::Failed);
                return;
            }
            self.images.insert(key.clone(), Img::Pending);
            self.submit(fetcher, image_request(u), Res::Image(key));
        }
    }

    fn want_background(&mut self, raw: &str, fetcher: &Fetcher) {
        if self.bg_urls.contains_key(raw) {
            return;
        }
        let Ok(u) = self.base.join(raw) else {
            self.bg_urls.insert(raw.to_string(), String::new());
            return;
        };
        let key = u.to_string();
        self.bg_urls.insert(raw.to_string(), key.clone());
        if !self.images.contains_key(&key)
            && self.images.len() < MAX_IMAGES
            && matches!(u.scheme.as_str(), "http" | "https" | "data" | "file")
        {
            self.images.insert(key.clone(), Img::Pending);
            self.submit(fetcher, image_request(u), Res::Image(key));
        }
    }

    fn scan_imports(&mut self, i: usize, fetcher: &Fetcher) {
        let Some(css) = self.sheets[i].css.as_ref() else {
            return;
        };
        if !css.contains("@import") && !css.contains("@IMPORT") {
            return;
        }
        let base = self.sheets[i].base.clone();
        let mut found = Vec::new();
        for r in parse_stylesheet(css) {
            match r {
                Rule::Import { url, media } => found.push((url, cs_css::parser::to_css(&media))),
                Rule::Style { .. } | Rule::Media { .. } | Rule::Supports { .. } => break,
                _ => {}
            }
        }
        for (url, media) in found {
            let Ok(u) = base.join(&url) else { continue };
            if self.sheets.len() >= MAX_SHEETS {
                break;
            }
            let media = (!media.trim().is_empty()).then_some(media);
            self.sheets.push(Sheet {
                base: u.clone(),
                css: None,
                media,
                pending: true,
                imports: Vec::new(),
                is_import: true,
            });
            let j = self.sheets.len() - 1;
            self.sheets[i].imports.push(j);
            self.submit(fetcher, css_request(u), Res::Sheet(j));
        }
    }

    /// Stylesheets still loading that should delay the first render.
    pub fn render_blocked(&self) -> bool {
        self.created.elapsed() < BLOCKING_TIMEOUT && self.sheets.iter().any(|s| s.pending)
    }

    pub fn loading(&self) -> bool {
        self.done < self.total
    }

    pub fn progress(&self) -> f32 {
        if self.total == 0 {
            1.0
        } else {
            self.done as f32 / self.total as f32
        }
    }

    /// Handle a finished subresource request; returns a console warning
    /// when it failed.
    pub fn on_fetch(
        &mut self,
        (id, result): FetchResult,
        fetcher: &Fetcher,
        decoder: &Decoder,
    ) -> Option<String> {
        let res = self.reqs.remove(&id)?;
        self.done += 1;
        let warn = match &result {
            Ok(r) if !r.ok() => Some(format!(
                "Failed to load resource: the server responded with a status of {} ({}) {}",
                r.status, r.status_text, r.url
            )),
            Err(e) => Some(format!(
                "Failed to load resource: {} ({})",
                e.message,
                match &res {
                    Res::Sheet(i) => self
                        .sheets
                        .get(*i)
                        .map(|s| s.base.to_string())
                        .unwrap_or_default(),
                    Res::Image(u) => u.clone(),
                }
            )),
            _ => None,
        };
        match res {
            Res::Sheet(i) => {
                let css = match result {
                    Ok(r) if r.ok() => Some(cs_net::charset::decode(
                        &r.body,
                        cs_net::charset::Encoding::Utf8,
                    )),
                    _ => None,
                };
                if let Some(s) = self.sheets.get_mut(i) {
                    s.css = css;
                    s.pending = false;
                }
                self.scan_imports(i, fetcher);
                self.sheets_dirty = true;
                self.style_dirty = true;
            }
            Res::Image(url) => match result {
                Ok(r) if r.ok() && !r.body.is_empty() => {
                    let did = decoder.submit(r.body);
                    self.decodes.insert(did, url.clone());
                    self.images.insert(url, Img::Decoding);
                    self.total += 1;
                }
                _ => {
                    self.images.insert(url, Img::Failed);
                    self.layout_dirty = true;
                }
            },
        }
        warn
    }

    /// Handle a decoded image; returns a console warning when decoding failed.
    pub fn on_decoded(
        &mut self,
        id: u64,
        result: Result<cs_codec::RgbaImage, String>,
    ) -> Option<String> {
        let url = self.decodes.remove(&id)?;
        self.done += 1;
        let (entry, warn) = match result {
            Ok(img) if img.width > 0 && img.height > 0 => (
                Img::Loaded(Arc::new(Raster {
                    width: img.width,
                    height: img.height,
                    rgba: img.data,
                })),
                None,
            ),
            Ok(_) => (Img::Failed, Some(format!("Empty image: {url}"))),
            Err(e) => (
                Img::Failed,
                Some(format!("Cannot decode image ({e}): {url}")),
            ),
        };
        self.images.insert(url, entry);
        self.layout_dirty = true;
        warn
    }

    fn sheet_order(&self) -> Vec<usize> {
        fn visit(p: &Page, i: usize, out: &mut Vec<usize>, seen: &mut HashSet<usize>) {
            if !seen.insert(i) {
                return;
            }
            for &j in &p.sheets[i].imports {
                visit(p, j, out, seen);
            }
            out.push(i);
        }
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        for i in 0..self.sheets.len() {
            if !self.sheets[i].is_import {
                visit(self, i, &mut out, &mut seen);
            }
        }
        out
    }

    fn rebuild_cascade(&mut self, media: &MediaContext) {
        self.cascade.clear_author_sheets();
        let mut hover = false;
        for i in self.sheet_order() {
            let s = &self.sheets[i];
            let Some(css) = &s.css else { continue };
            if !media_matches(&s.media, media) {
                continue;
            }
            hover |= css.contains(":hover");
            let base = s.base.clone();
            self.cascade.add_author_sheet(
                css,
                &|u: &str| {
                    base.join(u)
                        .map(|x| x.to_string())
                        .unwrap_or_else(|_| u.to_string())
                },
                media,
            );
        }
        self.has_hover_rules = hover;
    }

    /// Recompute styles; queues background images.
    pub fn restyle(&mut self, state: &ElementState, media: &MediaContext, fetcher: &Fetcher) {
        if self.sheets_dirty {
            self.rebuild_cascade(media);
            self.sheets_dirty = false;
        }
        let styles = self.cascade.compute(&self.doc, media, state);
        let mut bgs: Vec<String> = Vec::new();
        for s in styles
            .styles
            .iter()
            .flatten()
            .chain(styles.before.values())
            .chain(styles.after.values())
        {
            if let BgImage::Url(u) = &s.background_image {
                if !self.bg_urls.contains_key(u.as_str()) {
                    bgs.push(u.clone());
                }
            }
        }
        for u in bgs {
            self.want_background(&u, fetcher);
        }
        self.styles = Some(styles);
        self.style_dirty = false;
        self.layout_dirty = true;
    }

    pub fn relayout(&mut self, fonts: &FontDb, vw: f32, vh: f32) {
        let Some(styles) = &self.styles else { return };
        let images = &self.images;
        let nodes = &self.img_nodes;
        let state = |n: NodeId| -> ImageState {
            match nodes.get(&n) {
                Some((u, d)) => match images.get(u) {
                    Some(Img::Loaded(r)) => {
                        ImageState::Loaded(r.width as f32 / d, r.height as f32 / d)
                    }
                    Some(Img::Failed) => ImageState::Broken,
                    _ => ImageState::Loading,
                },
                None => ImageState::Broken,
            }
        };
        self.layout = cs_layout::layout(&self.doc, styles, fonts, &state, vw, vh);
        self.layout_dirty = false;
        self.paint_dirty = true;
        self.clamp_scroll(vw, vh);
    }

    pub fn max_scroll(&self, vw: f32, vh: f32) -> (f32, f32) {
        (
            (self.layout.width - vw).max(0.0),
            (self.layout.height - vh).max(0.0),
        )
    }

    pub fn clamp_scroll(&mut self, vw: f32, vh: f32) {
        let (mx, my) = self.max_scroll(vw, vh);
        self.scroll_x = self.scroll_x.clamp(0.0, mx);
        self.scroll_y = self.scroll_y.clamp(0.0, my);
    }

    #[allow(clippy::too_many_arguments)]
    pub fn paint(
        &mut self,
        frame: &mut Frame,
        fonts: &FontDb,
        scale: f32,
        focus: Option<NodeId>,
        caret: Option<usize>,
        highlights: &[Rect],
        current: Option<Rect>,
    ) {
        let images = &self.images;
        let nodes = &self.img_nodes;
        let bg_urls = &self.bg_urls;
        let img = |n: NodeId| -> Option<Arc<Raster>> {
            let (u, _) = nodes.get(&n)?;
            match images.get(u)? {
                Img::Loaded(r) => Some(r.clone()),
                _ => None,
            }
        };
        let bg = |u: &str| -> Option<Arc<Raster>> {
            let key = bg_urls.get(u).map(String::as_str).unwrap_or(u);
            match images.get(key)? {
                Img::Loaded(r) => Some(r.clone()),
                _ => None,
            }
        };
        let o = PaintOptions {
            fonts,
            scale,
            scroll_x: self.scroll_x,
            scroll_y: self.scroll_y,
            images: &img,
            backgrounds: &bg,
            focus,
            caret,
            highlights,
            current_highlight: current,
        };
        cs_paint::paint(&self.layout, frame, &o);
        self.paint_dirty = false;
    }

    /// The element a URL fragment points at.
    pub fn anchor(&self, frag: &str) -> Option<NodeId> {
        let frag = cs_net::url::percent_decode_str(frag);
        if frag.is_empty() {
            return None;
        }
        self.doc.get_element_by_id(&frag).or_else(|| {
            self.doc
                .descendants(ROOT)
                .find(|&n| self.doc.is(n, "a") && self.doc.attr(n, "name") == Some(frag.as_str()))
        })
    }

    /// Document rect of an element (union of its fragments).
    pub fn element_rect(&self, n: NodeId) -> Option<Rect> {
        let mut r: Option<Rect> = None;
        self.layout.walk(&mut |f| {
            if f.node == Some(n) {
                r = Some(match r {
                    Some(a) => a.union(&f.rect),
                    None => f.rect,
                });
            }
        });
        if r.is_none() {
            // an empty anchor: use the first descendant or following box
            for d in self.doc.descendants(n).skip(1) {
                if let Some(x) = self.element_rect_shallow(d) {
                    return Some(x);
                }
            }
        }
        r
    }

    fn element_rect_shallow(&self, n: NodeId) -> Option<Rect> {
        let mut r: Option<Rect> = None;
        self.layout.walk(&mut |f| {
            if r.is_none() && f.node == Some(n) {
                r = Some(f.rect);
            }
        });
        r
    }
}
