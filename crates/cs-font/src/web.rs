//! A page's `@font-face` fonts: matching (CSS Fonts 4 §5) and the order in
//! which fonts are tried for each character. Loading is up to the page:
//! shaping text notes which fonts it lacked ([`FontDb::take_wanted`]).

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

use crate::db::{family_name, generic_candidates, FontDb, Pick, Synthesis};
use crate::ttf::Font;
use crate::unicode::Presentation;
use crate::FontSpec;

/// The descriptors of an `@font-face` rule, `src` aside.
#[derive(Clone, Debug, PartialEq)]
pub struct WebFace {
    pub family: String,
    /// The range of weights it is for; `None` (`auto`) is what the font
    /// has, taken for 400 when faces are compared.
    pub weights: Option<(u16, u16)>,
    pub italic: bool,
    /// For `font-style: oblique`, its angle in degrees.
    pub angle: f32,
    /// The range of widths it is for, in percent.
    pub stretch: (f32, f32),
    /// `unicode-range`; empty means every character.
    pub ranges: Vec<(u32, u32)>,
    /// `font-variation-settings`.
    pub settings: Vec<([u8; 4], f32)>,
    /// Metric overrides, as shares of the font size.
    pub size_adjust: f32,
    pub ascent: Option<f32>,
    pub descent: Option<f32>,
    pub line_gap: Option<f32>,
}

impl WebFace {
    /// A face with every descriptor at its initial value.
    pub fn new(family: &str) -> WebFace {
        WebFace {
            family: family.to_string(),
            weights: None,
            italic: false,
            angle: 14.0,
            stretch: (100.0, 100.0),
            ranges: Vec::new(),
            settings: Vec::new(),
            size_adjust: 1.0,
            ascent: None,
            descent: None,
            line_gap: None,
        }
    }

    fn covers(&self, c: char) -> bool {
        let c = c as u32;
        self.ranges.is_empty() || self.ranges.iter().any(|r| (r.0..=r.1).contains(&c))
    }

    /// How badly this face fits `spec`: width first, then style, weight.
    fn distance(&self, spec: &FontSpec) -> (u32, bool, u32) {
        let (lo, hi) = self.stretch;
        let stretch = (100f32.clamp(lo, hi.max(lo)) - 100.0).abs() as u32;
        (
            stretch,
            self.italic != spec.italic,
            self.weight_rank(spec.weight),
        )
    }

    /// The order CSS tries weights in: from 400 to 500 first up to 500,
    /// then lighter, then bolder; else lighter ones first below 400, and
    /// bolder ones first above 500.
    fn weight_rank(&self, want: u16) -> u32 {
        let (lo, hi) = self.weights.unwrap_or((400, 400));
        let got = want.clamp(lo, hi.max(lo));
        let gap = got.abs_diff(want) as u32;
        let first = match want {
            400..=500 if got > want && got <= 500 => return gap,
            0..=500 => got < want,
            _ => got > want,
        };
        match gap {
            0 => 0,
            _ if first => 1000 + gap,
            _ => 3000 + gap,
        }
    }

    /// The axis values that text of `spec` gets.
    fn axis_settings(&self, font: &Font, spec: &FontSpec) -> Vec<([u8; 4], f32)> {
        let clamp = |v: f32, (lo, hi): (f32, f32)| v.clamp(lo, hi.max(lo));
        let weights = self.weights.unwrap_or((1, 1000));
        let weights = (weights.0 as f32, weights.1 as f32);
        let mut s = vec![
            (*b"wght", clamp(spec.weight as f32, weights)),
            (*b"wdth", clamp(100.0, self.stretch)),
            (*b"opsz", spec.size.round()),
        ];
        if self.italic {
            s.extend([(*b"ital", 1.0), (*b"slnt", -self.angle)]);
        }
        s.extend(&self.settings);
        s.retain(|s| font.axis(&s.0).is_some());
        s
    }
}

/// Where the font file of a [`WebFace`] is.
#[derive(Clone)]
pub enum WebState {
    /// Not asked for: text that needs it puts it on the wanted list.
    Unloaded,
    Loading,
    Failed,
    Ready(Arc<Font>),
}

pub(crate) struct Web {
    pub base: Arc<FontDb>,
    /// Every face with its family name as compared.
    faces: Vec<(String, WebFace)>,
    states: Mutex<Vec<WebState>>,
    wanted: Mutex<BTreeSet<usize>>,
}

/// The fonts to try for each character, in order.
pub(crate) struct Chain<'a> {
    links: Vec<Link<'a>>,
    web: &'a Web,
    spec: &'a FontSpec,
}

enum Link<'a> {
    /// A web font: the font when it is loaded.
    Web(&'a WebFace, usize, Option<Pick>),
    System(Pick),
}

impl FontDb {
    /// A database for a page with these `@font-face` rules, in order, on
    /// top of `base`. Their fonts start unloaded.
    pub fn with_web_faces(base: Arc<FontDb>, faces: Vec<WebFace>) -> FontDb {
        let web = Web {
            base,
            states: Mutex::new(vec![WebState::Unloaded; faces.len()]),
            faces: faces
                .into_iter()
                .map(|f| (family_name(&f.family), f))
                .collect(),
            wanted: Mutex::default(),
        };
        FontDb::new(Vec::new(), Some(web))
    }

    pub fn set_web_state(&self, face: usize, state: WebState) {
        if let Some(w) = &self.web {
            if let Some(s) = w.states.lock().unwrap().get_mut(face) {
                *s = state;
            }
        }
    }

    /// The unloaded web faces that text has needed since the last call, by
    /// index in the list given to [`FontDb::with_web_faces`].
    pub fn take_wanted(&self) -> Vec<usize> {
        let Some(w) = &self.web else {
            return Vec::new();
        };
        std::mem::take(&mut *w.wanted.lock().unwrap())
            .into_iter()
            .collect()
    }

    /// The fonts to try for `spec`; `None` when it names no web font.
    pub(crate) fn web_chain<'a>(&'a self, spec: &'a FontSpec) -> Option<Chain<'a>> {
        let web = self.web.as_ref()?;
        let mut links = Vec::new();
        let mut any = false;
        for name in &spec.families {
            let name = family_name(name);
            // `serif` and the like never mean a web font
            let named = generic_candidates(&name).is_empty();
            let family = || web.faces.iter().filter(|f| named && f.0 == name);
            let Some(best) = family().map(|f| f.1.distance(spec)).min() else {
                let i = web.base.in_family(&name, spec.weight, spec.italic);
                links.extend(
                    i.and_then(|i| web.base.pick_system(i, spec))
                        .map(Link::System),
                );
                continue;
            };
            any = true;
            // faces that differ only in their unicode-range act as one, the
            // last rule first
            let states = web.states.lock().unwrap().clone();
            for (i, (_, f)) in web.faces.iter().enumerate().rev() {
                if web.faces[i].0 == name && f.distance(spec) == best {
                    let pick = match &states[i] {
                        WebState::Ready(font) => Some(self.pick_web(i, f, font, spec)),
                        WebState::Failed => continue,
                        _ => None,
                    };
                    links.push(Link::Web(f, i, pick));
                }
            }
        }
        any.then_some(Chain { links, web, spec })
    }

    fn pick_web(&self, i: usize, f: &WebFace, font: &Arc<Font>, spec: &FontSpec) -> Pick {
        let settings = f.axis_settings(font, spec);
        let (face, font) = self.instance(i, &settings, || {
            let mut font = font.instance(&settings);
            font.adjust(f.size_adjust, f.ascent, f.descent, f.line_gap);
            font
        });
        // a font with a weight axis is as bold as the rule lets it be
        let bold = f.weights.is_some_and(|w| w.1 >= 600) || font.axis(b"wght").is_some();
        Pick {
            face,
            synth: Synthesis {
                bold: spec.weight >= 600 && !bold,
                italic: spec.italic && !f.italic,
            },
            monospace: font.monospace,
            font,
        }
    }
}

impl Chain<'_> {
    /// The font that sets the line's metrics: the first one there is that
    /// is for the space character.
    pub fn primary(&self) -> Option<Pick> {
        let first = self.links.iter().find_map(|l| match l {
            Link::Web(f, _, Some(p)) if f.covers(' ') => Some(p.clone()),
            Link::System(p) => Some(p.clone()),
            _ => None,
        });
        let base = &self.web.base;
        first.or_else(|| {
            base.pick_system(
                base.query(&[], self.spec.weight, self.spec.italic)?,
                self.spec,
            )
        })
    }

    /// The font for `c`; `None` leaves it to the primary font.
    pub fn pick(&self, c: char, look: Presentation) -> Option<Pick> {
        let fits =
            |p: &Pick| p.font.has_glyph(c) && (look != Presentation::Color || p.font.is_color());
        for l in &self.links {
            match l {
                Link::Web(f, i, None) if f.covers(c) => {
                    let states = self.web.states.lock().unwrap();
                    if matches!(states[*i], WebState::Unloaded) {
                        self.web.wanted.lock().unwrap().insert(*i);
                    }
                }
                Link::Web(f, _, Some(p)) if f.covers(c) && fits(p) => return Some(p.clone()),
                Link::System(p) if fits(p) => return Some(p.clone()),
                _ => {}
            }
        }
        let base = &self.web.base;
        base.fallback(c, look, self.spec, &self.primary()?)
    }
}
