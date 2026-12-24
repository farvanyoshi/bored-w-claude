//! From characters to positioned glyphs of one font: which features a
//! script gets ([`Plan`]), and applying them.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, OnceLock};

use crate::arabic;
use crate::bidi;
use crate::normalize::{normalize, Char};
use crate::otl::{self, Applier, Glyph, Position, Step, Tables, Tag, GLOBAL};
use crate::syllable::{self, Ask, Shaper};
use crate::ttf::Font;
use crate::ucd::SCRIPTS;
use crate::unicode::{self, Script};

/// Longer texts are shaped in parts: some of the work is quadratic.
pub(crate) const MAX_PART: usize = 2048;
/// Plans kept for a font.
const MAX_PLANS: usize = 64;

/// The layout tables of a font and the plans made from them.
#[derive(Clone, Default)]
pub(crate) struct Shaping {
    tables: Arc<OnceLock<Tables>>,
    plans: Arc<Mutex<Vec<(PlanKey, Arc<Plan>)>>>,
}

impl Shaping {
    /// For another instance of the same variable font.
    pub fn instance(&self) -> Shaping {
        Shaping {
            tables: self.tables.clone(),
            plans: Arc::default(),
        }
    }
}

#[derive(Clone, PartialEq)]
struct PlanKey {
    script: Script,
    rtl: bool,
    features: Vec<(Tag, u16)>,
}

// Mask bits of features that only some glyphs get: those of fractions.
const FRAC: u32 = 1 << 1;
const NUMR: u32 = 1 << 2;
const DNOM: u32 = 1 << 3;
/// Characters whose mirror image the font has no character for.
const RTLM: u32 = 1 << 4;
/// The first of the bits for [`arabic::FEATURES`].
pub(crate) const FORMS: u32 = 1 << 5;

/// A feature to apply.
pub(crate) struct Request {
    pub tag: Tag,
    /// Which pass of substitutions it belongs to.
    pub stage: usize,
    /// Only glyphs with this bit get it.
    pub mask: u32,
    pub value: u16,
    /// It sees zero width joiners and non-joiners.
    pub manual_zwj: bool,
    pub manual_zwnj: bool,
    /// It stays inside a syllable.
    pub per_syllable: bool,
}

/// The lookups that shape a script's text, in order.
pub(crate) struct Plan {
    stages: usize,
    gsub: Vec<Vec<Step>>,
    gpos: Vec<Step>,
    /// Use the `kern` table: `GPOS` has no kerning.
    kern: bool,
    /// Letters join; the font has features for that.
    joins: bool,
    has_forms: bool,
    /// For scripts that are shaped by syllable.
    shaper: Option<Box<dyn Shaper>>,
}

pub(crate) fn global(tag: &Tag, stage: usize) -> Request {
    Request {
        tag: *tag,
        stage,
        mask: GLOBAL,
        value: 1,
        manual_zwj: false,
        manual_zwnj: false,
        per_syllable: false,
    }
}

/// The script tags that a font may use for `script`, best first.
fn script_tags(script: Script) -> Vec<Tag> {
    let iso = SCRIPTS[script as usize];
    // these had two specifications
    let new = match &iso {
        b"deva" => Some(b"dev2"),
        b"beng" => Some(b"bng2"),
        b"guru" => Some(b"gur2"),
        b"gujr" => Some(b"gjr2"),
        b"orya" => Some(b"ory2"),
        b"taml" => Some(b"tml2"),
        b"telu" => Some(b"tel2"),
        b"knda" => Some(b"knd2"),
        b"mlym" => Some(b"mlm2"),
        b"mymr" => Some(b"mym2"),
        _ => None,
    };
    let old = match &iso {
        b"zyyy" | b"zinh" => *b"DFLT",
        b"hira" => *b"kana",
        b"laoo" => *b"lao ",
        b"nkoo" => *b"nko ",
        b"vaii" => *b"vai ",
        b"yiii" => *b"yi  ",
        _ => iso,
    };
    new.copied().into_iter().chain([old]).collect()
}

impl Plan {
    fn new(font: &Font, key: &PlanKey) -> Plan {
        let (d, tables) = (font.bytes(), font.layout_tables());
        let scripts = script_tags(key.script);
        let coords = font.coords();
        let gsub = tables.gsub.as_ref();
        let found = gsub.map(|l| l.find_script(d, &scripts, None));
        let langsys = found.map_or(0, |f| f.0);
        let has = |tag: &Tag| {
            gsub.is_some_and(|l| l.feature(d, langsys, Some(tag), coords, &mut Vec::new()))
        };
        let iso = &SCRIPTS[key.script as usize];
        let shaper = syllable::shaper(iso, found.map(|f| f.1), has);
        let mut requests = vec![global(b"rvrn", 0)];
        let direction: [&Tag; 2] = if key.rtl {
            [b"rtla", b"rtlm"]
        } else {
            [b"ltra", b"ltrm"]
        };
        requests.extend(direction.map(|t| global(t, 1)));
        if key.rtl {
            requests.last_mut().unwrap().mask = RTLM;
        }
        for (tag, mask) in [(b"frac", FRAC), (b"numr", NUMR), (b"dnom", DNOM)] {
            requests.push(Request {
                mask,
                ..global(tag, 1)
            });
        }
        let joins = arabic::joins(iso) && (shaper.is_some() || matches!(iso, b"arab" | b"syrc"));
        if joins && shaper.is_none() {
            // one after the other, as HarfBuzz does
            let mut add = |tag: &Tag, stage, mask| {
                requests.push(Request {
                    mask,
                    manual_zwj: true,
                    ..global(tag, stage)
                })
            };
            add(b"ccmp", 2, GLOBAL);
            add(b"locl", 2, GLOBAL);
            for (i, tag) in arabic::FEATURES.iter().enumerate() {
                add(tag, 3 + i, FORMS << i);
            }
            let stages: [(&Tag, usize); 6] = [
                (b"rlig", 10),
                (b"calt", 11),
                (b"rclt", 12),
                (b"liga", 12),
                (b"clig", 12),
                (b"mset", 12),
            ];
            for (tag, stage) in stages {
                add(tag, stage, GLOBAL);
            }
        }
        if let Some(shaper) = &shaper {
            requests.extend(shaper.requests());
        }
        let last = requests.iter().map(|r| r.stage).max().unwrap_or(1);
        for t in [
            b"abvm", b"blwm", b"ccmp", b"locl", b"mark", b"mkmk", b"rlig",
        ] {
            if !requests.iter().any(|r| r.tag == *t) {
                requests.push(Request {
                    manual_zwj: matches!(t, b"mark" | b"mkmk"),
                    ..global(t, last)
                });
            }
        }
        for t in [
            b"calt", b"clig", b"curs", b"dist", b"kern", b"liga", b"rclt",
        ] {
            let unwanted = t == b"liga" && shaper.as_ref().is_some_and(|s| !s.has_liga());
            if !unwanted && !requests.iter().any(|r| r.tag == *t) {
                requests.push(global(t, last));
            }
        }
        for &(tag, value) in &key.features {
            match requests.iter().position(|r| r.tag == tag) {
                Some(i) if value == 0 => {
                    requests.remove(i);
                }
                Some(i) => (requests[i].value, requests[i].mask) = (value, GLOBAL),
                None if value == 0 => {}
                None => requests.push(Request {
                    value,
                    ..global(&tag, last)
                }),
            }
        }
        let has_forms = joins && [b"init", b"medi", b"fina"].into_iter().any(has);
        let mut gsub = Vec::new();
        if let Some(layout) = &tables.gsub {
            for stage in 0..=last {
                let of_stage = requests.iter().filter(|r| r.stage == stage);
                let find = |tag: Option<&Tag>, out: &mut Vec<u16>| {
                    layout.feature(d, langsys, tag, coords, out)
                };
                gsub.push(steps(of_stage, stage == 0, find));
            }
        }
        let mut gpos = Vec::new();
        let mut kerns = false;
        if let Some(layout) = &tables.gpos {
            let (langsys, _) = layout.find_script(d, &scripts, None);
            let find = |tag: Option<&Tag>, out: &mut Vec<u16>| {
                layout.feature(d, langsys, tag, coords, out)
            };
            gpos = steps(requests.iter(), true, find);
            kerns = layout.feature(d, langsys, Some(b"kern"), coords, &mut Vec::new());
        }
        Plan {
            stages: last + 1,
            gsub,
            gpos,
            kern: !kerns && requests.iter().any(|r| &r.tag == b"kern"),
            joins,
            has_forms,
            shaper,
        }
    }
}

/// The lookups of some features, each once, in the font's order.
fn steps<'a>(
    requests: impl Iterator<Item = &'a Request>,
    required: bool,
    find: impl Fn(Option<&Tag>, &mut Vec<u16>) -> bool,
) -> Vec<Step> {
    let mut steps: BTreeMap<u16, Step> = BTreeMap::new();
    let mut found = Vec::new();
    // the feature that a script cannot do without has no name to ask for
    let always = global(b"    ", 0);
    let named = requests.map(|r| (r, true));
    for (r, named) in required
        .then_some((&always, false))
        .into_iter()
        .chain(named)
    {
        found.clear();
        find(named.then_some(&r.tag), &mut found);
        for &lookup in &found {
            let step = Step {
                lookup,
                mask: r.mask,
                value: r.value,
                manual_zwnj: r.manual_zwnj,
                manual_zwj: r.manual_zwj,
                per_syllable: r.per_syllable,
            };
            steps
                .entry(lookup)
                .and_modify(|s| {
                    s.mask |= step.mask;
                    s.value = step.value;
                    s.manual_zwnj |= step.manual_zwnj;
                    s.manual_zwj |= step.manual_zwj;
                })
                .or_insert(step);
        }
    }
    steps.into_values().collect()
}

impl Font {
    /// The font's layout tables, read at first use.
    fn layout_tables(&self) -> &Tables {
        self.shaping
            .tables
            .get_or_init(|| Tables::read(self.bytes(), |t| self.table_range(t)))
    }

    fn plan(&self, script: Script, rtl: bool, features: &[(Tag, u16)]) -> Arc<Plan> {
        let same = |k: &PlanKey| k.script == script && k.rtl == rtl && k.features == features;
        let mut plans = self.shaping.plans.lock().unwrap();
        if let Some((_, p)) = plans.iter().find(|(k, _)| same(k)) {
            return p.clone();
        }
        let key = PlanKey {
            script,
            rtl,
            features: features.to_vec(),
        };
        let plan = Arc::new(Plan::new(self, &key));
        if plans.len() >= MAX_PLANS {
            plans.clear();
        }
        plans.push((key, plan.clone()));
        plan
    }

    /// The glyphs for `text`, of one script in its order, and where they go.
    /// Each character comes with its byte offset and its usual glyph. At most [`MAX_PART`] characters.
    pub(crate) fn shape(
        &self,
        text: &[Char],
        script: Script,
        rtl: bool,
        features: &[(Tag, u16)],
    ) -> (Vec<Glyph>, Vec<Position>) {
        // Letters can be made to run the wrong way, but fonts only know the
        // right one: shape the text as it looks that way.
        let digits = || !text.iter().any(|t| t.1.is_alphabetic());
        if rtl == arabic::is_rtl(&SCRIPTS[script as usize]) || !rtl && digits() {
            return self.shape_native(text, script, rtl, rtl, features);
        }
        let mut turned = Vec::with_capacity(text.len());
        for letter in text.chunk_by(|a, b| a.0 == b.0).rev() {
            turned.extend_from_slice(letter);
        }
        let (mut glyphs, mut places) = self.shape_native(&turned, script, !rtl, rtl, features);
        glyphs.reverse();
        places.reverse();
        (glyphs, places)
    }

    /// `rtl` is how the script runs, and `mirrored` how the text does.
    fn shape_native(
        &self,
        text: &[Char],
        script: Script,
        rtl: bool,
        mirrored: bool,
        features: &[(Tag, u16)],
    ) -> (Vec<Glyph>, Vec<Position>) {
        let plan = self.plan(script, rtl, features);
        let (d, tables) = (self.bytes(), self.layout_tables());
        let gdef = &tables.gdef;
        let shaper = plan.shaper.as_ref();
        let parted = shaper.and_then(|s| s.prepare(self, text));
        let text = parted.as_deref().unwrap_or(text);
        let mut normal = match shaper {
            Some(s) => normalize(self, text, true, &|c| s.decompose(c), &|a, b| {
                s.compose(a, b)
            }),
            None => normalize(self, text, false, &unicode::decompose, &unicode::compose),
        };
        let mut unmirrored = Vec::new();
        if mirrored {
            let text = normal.get_or_insert_with(|| text.to_vec());
            for (i, t) in text.iter_mut().enumerate() {
                let c = bidi::mirror(t.1);
                if c != t.1 {
                    match self.glyph_index(c) {
                        0 => unmirrored.push(i),
                        gid => (t.1, t.2) = (c, gid),
                    }
                }
            }
        }
        let mut forms = Vec::new();
        if plan.joins {
            forms = arabic::forms(normal.as_deref().unwrap_or(text).iter().map(|t| t.1));
            if !plan.has_forms {
                let text = normal.get_or_insert_with(|| text.to_vec());
                arabic::use_presentation_forms(self, text, &forms);
                forms.clear();
            }
        }
        let text = normal.as_deref().unwrap_or(text);
        let mut buf: Vec<Glyph> = Vec::with_capacity(text.len());
        for &(cluster, ch, gid) in text {
            let mut kind = 0;
            if unicode::is_ignorable(ch) {
                kind = otl::IGNORABLE;
                kind |= match ch {
                    '\u{200C}' => otl::ZWNJ,
                    '\u{200D}' => otl::ZWJ,
                    '\u{34F}' | '\u{180B}'..='\u{180F}' | '\u{E0020}'..='\u{E007F}' => otl::HIDDEN,
                    _ => 0,
                };
            }
            let (props, mark_class) = match gdef.classes {
                0 if kind == 0 && unicode::is_nonspacing(ch) => (otl::MARK, 0),
                0 => (otl::BASE, 0),
                _ => gdef.props(d, gid),
            };
            buf.push(Glyph {
                gid,
                ch,
                cluster,
                mask: GLOBAL,
                props,
                mark_class,
                kind,
                ..Glyph::default()
            });
        }
        mask_fractions(&mut buf, rtl);
        for i in unmirrored {
            if let Some(g) = buf.get_mut(i) {
                g.mask |= RTLM;
            }
        }
        for (g, &form) in buf.iter_mut().zip(&forms) {
            if form != arabic::NONE {
                g.mask |= FORMS << form;
            }
        }
        let mut ops = otl::budget(buf.len());
        let mut pos = Vec::new();
        let mut left = otl::budget(buf.len());
        for i in 0..plan.stages {
            if let Some(shaper) = shaper {
                let ask = &mut Ask {
                    font: self,
                    layout: tables.gsub.as_ref(),
                    stages: &plan.gsub,
                    ops: &mut left,
                };
                shaper.before(i, &mut buf, ask);
            }
            if let (Some(layout), Some(stage)) = (&tables.gsub, plan.gsub.get(i)) {
                Applier::new(
                    d,
                    layout,
                    gdef,
                    self.coords(),
                    rtl,
                    &mut buf,
                    &mut pos,
                    &mut ops,
                )
                .run(stage);
            }
        }
        pos.extend(buf.iter().map(|g| Position {
            advance: self.advance(g.gid) as i32,
            ..Position::default()
        }));
        if buf.is_empty() {
            return (buf, pos);
        }
        if shaper.is_some_and(|s| !s.wide_marks()) {
            for (g, p) in buf.iter().zip(&mut pos) {
                p.advance *= !g.is_mark() as i32;
            }
        }
        let mut ops = otl::budget(buf.len());
        if let Some(layout) = &tables.gpos {
            Applier::new(
                d,
                layout,
                gdef,
                self.coords(),
                rtl,
                &mut buf,
                &mut pos,
                &mut ops,
            )
            .run(&plan.gpos);
        }
        if plan.kern && self.has_kerning() {
            self.kern_pairs(&buf, &mut pos, rtl);
        }
        for (g, p) in buf.iter_mut().zip(&mut pos) {
            let hidden = g.kind & otl::IGNORABLE != 0 && g.props & otl::SUBSTITUTED == 0;
            if g.is_mark() && shaper.is_none() || hidden {
                // a font without mark positions overlaps marks by itself
                if !rtl && !hidden && tables.gpos.is_none() {
                    p.x -= p.advance;
                }
                p.advance = 0;
            }
            if hidden {
                g.gid = u16::MAX; // no glyph: draws nothing
            }
        }
        otl::finish(&mut pos, rtl);
        (buf, pos)
    }

    /// Kerning from the `kern` table.
    fn kern_pairs(&self, buf: &[Glyph], pos: &mut [Position], rtl: bool) {
        let mut bases = (0..buf.len()).filter(|&i| !buf[i].is_mark());
        let Some(mut a) = bases.next() else { return };
        for next in bases {
            // as they stand from left to right
            let (l, r) = if rtl { (next, a) } else { (a, next) };
            let k = self.kerning(buf[l].gid, buf[r].gid) as i32;
            let half = k >> 1;
            pos[l].advance += half;
            pos[r].advance += k - half;
            pos[r].x += k - half;
            a = next;
        }
    }
}

/// Digits around a fraction slash make a fraction.
fn mask_fractions(buf: &mut [Glyph], rtl: bool) {
    let mut from = 0;
    while let Some(i) = buf[from..].iter().position(|g| g.ch == '\u{2044}') {
        let slash = from + i;
        let digit = |g: &&mut Glyph| g.ch.is_numeric();
        let (before, after) = buf.split_at_mut(slash);
        let (first, second) = if rtl { (DNOM, NUMR) } else { (NUMR, DNOM) };
        for g in before[from..].iter_mut().rev().take_while(digit) {
            g.mask |= FRAC | first;
        }
        after[0].mask |= FRAC;
        let mut n = 0;
        for g in after[1..].iter_mut().take_while(digit) {
            g.mask |= FRAC | second;
            n += 1;
        }
        from = slash + 1 + n;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fmt::Write;

    /// Shaping gives what HarfBuzz gave (`tools/gen_shaping.py`).
    /// `SHAPING_TSV` names another file of expectations to check.
    #[test]
    fn shapes_like_harfbuzz() {
        let fonts = concat!(env!("CARGO_MANIFEST_DIR"), "/../../tests/golden/fonts/");
        let more = std::env::var("SHAPING_TSV").ok();
        let file = more.unwrap_or(format!("{fonts}shaping.tsv"));
        let mut loaded = std::collections::HashMap::new();
        let (mut checked, mut wrong) = (0, 0);
        for line in std::fs::read_to_string(file).unwrap().lines() {
            let f: Vec<&str> = line.split('\t').collect();
            let font = loaded.entry(f[0].to_string()).or_insert_with(|| {
                let path = std::path::Path::new(fonts).join(f[0]);
                let data = crate::woff::unpack(std::fs::read(path).unwrap()).unwrap();
                Font::parse(data.into(), 0).unwrap()
            });
            let tag = |s: &str| -> Tag { s.as_bytes().try_into().unwrap() };
            let script = SCRIPTS.iter().position(|s| *s == tag(f[1])).unwrap() as Script;
            let features: Vec<(Tag, u16)> = (f[3].split(',').filter(|s| !s.is_empty()))
                .map(|s| (tag(&s[..4]), s[5..].parse().unwrap()))
                .collect();
            let (mut text, mut cluster, mut prev) = (Vec::new(), 0, None);
            for (i, c) in f[4].char_indices() {
                // (HarfBuzz starts a cluster at a ZWNJ)
                if c == '\u{200C}' || !unicode::continues(prev, c) {
                    cluster = i as u32;
                }
                prev = Some(c);
                text.push((cluster, c, font.glyph_index(c)));
            }
            let (glyphs, places) = font.shape(&text, script, f[2] == "rtl", &features);
            let mut got = String::new();
            // HarfBuzz gives the cluster of what it removes to the glyph on
            // its left, or to the one before in Latin (which has it here)
            let (mut removed, mut last) = (None, None);
            for (g, p) in glyphs.iter().zip(&places) {
                if g.gid == u16::MAX {
                    let before = last.is_some() && f[2] != "rtl" || last == Some(g.cluster);
                    removed = removed.or((!before).then_some(g.cluster));
                } else {
                    last = Some(g.cluster);
                    let cluster = removed.take().unwrap_or(g.cluster);
                    let at = (g.gid, cluster, p.advance, p.x, p.y);
                    let _ = write!(got, "{}={}+{}@{},{} ", at.0, at.1, at.2, at.3, at.4);
                }
            }
            checked += 1;
            if got.trim_end() != f[5] {
                wrong += 1;
                if wrong <= 60 {
                    eprintln!("{} {} {}\n  got  {got}\n  want {}", f[0], f[1], f[4], f[5]);
                }
            }
        }
        assert!(checked > 0 && wrong == 0, "{wrong} of {checked} differ");
    }
}
