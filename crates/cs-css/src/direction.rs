//! Which way text runs (CSS Writing Modes 3 §2): `unicode-bidi`, the
//! `dir` attribute, and what `text-align: start` and `end` mean.

use cs_dom::{Document, NodeId};

/// `unicode-bidi`. Not inherited.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum UnicodeBidi {
    #[default]
    Normal,
    Embed,
    Isolate,
    Override,
    IsolateOverride,
    Plaintext,
}

impl UnicodeBidi {
    pub(crate) fn parse(keyword: &str) -> Option<UnicodeBidi> {
        Some(match keyword {
            "normal" => UnicodeBidi::Normal,
            "embed" => UnicodeBidi::Embed,
            "isolate" | "-webkit-isolate" => UnicodeBidi::Isolate,
            "bidi-override" => UnicodeBidi::Override,
            "isolate-override" | "-webkit-isolate-override" => UnicodeBidi::IsolateOverride,
            "plaintext" | "-webkit-plaintext" => UnicodeBidi::Plaintext,
            _ => return None,
        })
    }

    /// The characters that do the same as this property around the text of
    /// an inline box.
    pub fn controls(self, rtl: bool) -> (&'static str, &'static str) {
        match (self, rtl) {
            (UnicodeBidi::Normal, _) => ("", ""),
            (UnicodeBidi::Embed, false) => ("\u{202A}", "\u{202C}"),
            (UnicodeBidi::Embed, true) => ("\u{202B}", "\u{202C}"),
            (UnicodeBidi::Isolate, false) => ("\u{2066}", "\u{2069}"),
            (UnicodeBidi::Isolate, true) => ("\u{2067}", "\u{2069}"),
            (UnicodeBidi::Override, false) => ("\u{202D}", "\u{202C}"),
            (UnicodeBidi::Override, true) => ("\u{202E}", "\u{202C}"),
            (UnicodeBidi::IsolateOverride, false) => ("\u{2068}\u{202D}", "\u{202C}\u{2069}"),
            (UnicodeBidi::IsolateOverride, true) => ("\u{2068}\u{202E}", "\u{202C}\u{2069}"),
            (UnicodeBidi::Plaintext, _) => ("\u{2068}", "\u{2069}"),
        }
    }
}

/// More text than this is not searched for a letter.
const MAX_SEARCH: usize = 10_000;

/// What the `dir` attribute (and being a `<bdi>` or `<bdo>`) says.
pub(crate) fn hints(doc: &Document, el: NodeId, tag: &str, css: &mut String) {
    let dir = doc.attr(el, "dir").map(|d| d.trim().to_ascii_lowercase());
    let (rtl, auto) = match dir.as_deref() {
        Some("ltr") => (Some(false), false),
        Some("rtl") => (Some(true), false),
        Some("auto") => (first_strong(doc, el), true),
        _ if tag == "bdi" => (first_strong(doc, el), true),
        _ => return,
    };
    css.push_str(match rtl {
        Some(true) => "direction: rtl;",
        _ => "direction: ltr;",
    });
    css.push_str(match (tag, auto) {
        ("bdo", _) => "unicode-bidi: isolate-override;",
        ("pre" | "textarea", true) => "unicode-bidi: plaintext;",
        _ => "unicode-bidi: isolate;",
    });
}

/// The element around (or at) `n` whose direction its text decides.
pub(crate) fn depends_on_text(doc: &Document, n: NodeId) -> Option<NodeId> {
    let mut around = std::iter::once(n).chain(doc.ancestors(n));
    let el = around.find(|&a| doc.attr(a, "dir").is_some() || doc.is(a, "bdi"))?;
    let dir = doc.attr(el, "dir").map_or("auto", str::trim);
    let fixed = dir.eq_ignore_ascii_case("ltr") || dir.eq_ignore_ascii_case("rtl");
    let auto = dir.eq_ignore_ascii_case("auto") || doc.is(el, "bdi");
    (auto && !fixed).then_some(el)
}

/// Is the first letter in `el` one of a script that runs from the right?
fn first_strong(doc: &Document, el: NodeId) -> Option<bool> {
    let mut left = MAX_SEARCH;
    let mut stack = vec![el];
    while let Some(n) = stack.pop() {
        if let Some(text) = doc.text(n) {
            for c in text.chars().take(left) {
                if c.is_alphabetic() {
                    return Some(matches!(c as u32,
                        0x590..=0x8FF | 0xFB1D..=0xFDFF | 0xFE70..=0xFEFF
                        | 0x10800..=0x10FFF | 0x1E800..=0x1EFFF));
                }
            }
            left = left.saturating_sub(text.len().max(1));
        }
        left = left.saturating_sub(1);
        if left == 0 {
            return None;
        }
        let skipped = n != el
            && (doc.attr(n, "dir").is_some()
                || matches!(doc.tag(n), Some("bdi" | "script" | "style" | "textarea")));
        if !skipped {
            let from = stack.len();
            stack.extend(doc.children(n).take(left));
            stack[from..].reverse();
        }
    }
    None
}
