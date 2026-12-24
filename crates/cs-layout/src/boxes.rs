//! Box tree construction: DOM + computed styles → layout boxes, with
//! anonymous block boxes, `display: contents`, `::before`/`::after`,
//! replaced elements, form controls and list markers.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::sync::Arc;

use cs_css::style::{
    BgImage, BgRepeat, Content, ContentItem, Display, Float, ListStyleType, Position,
};
use cs_css::values::{Lp, LpAuto};
use cs_css::{ComputedStyle, StyleMap};
use cs_dom::{Document, NodeData, NodeId};

use crate::fragment::{Control, MeterZone};

/// What the embedder knows about an image.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ImageState {
    Loading,
    /// Natural size in CSS px.
    Loaded(f32, f32),
    Broken,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BlockKind {
    Flow,
    ListItem,
    Flex,
    Grid,
    Table,
    RowGroup,
    Row,
    Cell,
    Caption,
}

#[derive(Clone, Debug)]
pub enum BoxKind {
    Block(BlockKind),
    Inline,
    /// Text and the DOM text node it came from.
    Text(String, Option<NodeId>),
    Image {
        node: NodeId,
        natural: Option<(f32, f32)>,
    },
    Control(Control),
    /// iframe/video/embed placeholder.
    Embed,
    /// A `<math>` root: laid out by the math module (MathML Core).
    Math,
    LineBreak,
}

/// The (min-content, max-content) widths of a box, and the percentage basis
/// they were found with, if they depend on it.
pub(crate) type Intrinsic = ((f32, f32), Option<crate::Basis>);

#[derive(Debug)]
pub struct LBox {
    pub kind: BoxKind,
    pub node: Option<NodeId>,
    pub style: Arc<ComputedStyle>,
    pub children: Vec<LBox>,
    /// Inline-level box laid out as a block (inline-block, inline-flex, ...).
    pub atomic: bool,
    /// A broken image's box with its alt text: painted with the icon.
    pub broken_icon: bool,
    /// List marker text ("1.", "•").
    pub marker: Option<String>,
    /// A fieldset's rendered legend, taken out of its children: it is laid
    /// out over the top border.
    pub legend: Option<Box<LBox>>,
    pub(crate) intrinsic: Cell<Option<Intrinsic>>,
    /// Memo of "an empty block that margins collapse through" (a subtree
    /// walk; margin collapsing asks for it at every level).
    pub empty: Cell<Option<bool>>,
    /// This is all that [`Builder::element_box`] made for `node`, and its
    /// parent changed nothing but what `adapted` takes back.
    pub(crate) whole: bool,
    pub(crate) adapted: Option<Box<Adapted>>,
    pub(crate) memos: RefCell<Vec<crate::reuse::Memo>>,
}

/// The change to an inline-level box that became a flex or grid item.
#[derive(Debug)]
pub(crate) struct Adapted {
    atomic: bool,
    style: Arc<ComputedStyle>,
    item_style: Arc<ComputedStyle>,
}

impl LBox {
    pub fn new(kind: BoxKind, node: Option<NodeId>, style: Arc<ComputedStyle>) -> LBox {
        crate::stats::box_built();
        LBox {
            kind,
            node,
            style,
            children: Vec::new(),
            atomic: false,
            broken_icon: false,
            marker: None,
            legend: None,
            intrinsic: Cell::new(None),
            empty: Cell::new(None),
            whole: false,
            adapted: None,
            memos: RefCell::default(),
        }
    }

    /// Block-level (in or out of flow).
    pub fn is_block_level(&self) -> bool {
        match self.kind {
            BoxKind::Block(_) => !self.atomic,
            BoxKind::Image { .. } | BoxKind::Control(_) | BoxKind::Embed | BoxKind::Math => {
                !self.style.display.is_inline_level() && self.style.display != Display::Inline
            }
            _ => false,
        }
    }

    /// Floated or absolutely positioned.
    pub fn is_out_of_flow(&self) -> bool {
        !matches!(self.kind, BoxKind::Text(..)) && self.style.is_out_of_flow()
    }

    pub fn is_abs(&self) -> bool {
        !matches!(self.kind, BoxKind::Text(..))
            && matches!(self.style.position, Position::Absolute | Position::Fixed)
    }

    pub fn is_float(&self) -> bool {
        !matches!(self.kind, BoxKind::Text(..)) && !self.is_abs() && self.style.float != Float::None
    }

    /// Block-level and in normal flow.
    pub fn is_in_flow_block(&self) -> bool {
        self.is_block_level() && !self.is_out_of_flow()
    }

    pub fn is_inline_level(&self) -> bool {
        !self.is_block_level()
    }

    /// Text that is only collapsible whitespace?
    pub fn is_collapsible_ws(&self) -> bool {
        match &self.kind {
            BoxKind::Text(t, _) => {
                self.style.white_space.collapses_spaces()
                    && t.chars()
                        .all(|c| matches!(c, ' ' | '\t' | '\n' | '\r' | '\x0C'))
            }
            _ => false,
        }
    }

    /// Does it have the style of a flex or grid item now?
    pub(crate) fn is_adapted(&self) -> bool {
        let a = self.adapted.as_deref();
        a.is_some_and(|a| Arc::ptr_eq(&a.item_style, &self.style))
    }

    pub fn is_table_part(&self) -> bool {
        matches!(
            self.kind,
            BoxKind::Block(BlockKind::RowGroup | BlockKind::Row | BlockKind::Cell)
        )
    }

    pub fn is_replaced(&self) -> bool {
        matches!(
            self.kind,
            BoxKind::Image { .. } | BoxKind::Control(_) | BoxKind::Embed | BoxKind::Math
        )
    }
}

/// A `<select>` as drawn: the chosen option, or for a list box the options
/// it has room to show, from the top or far enough down to show the first
/// that is selected.
fn select_control(doc: &Document, el: NodeId) -> Control {
    let chosen = doc.selected_options(el);
    let multiple = doc.attr(el, "multiple").is_some();
    let size = match doc.select_size(el) {
        0 if multiple => 4,
        n => n.min(1000),
    };
    if !multiple && size <= 1 {
        let label = chosen.first().map(|&o| doc.option_text(o));
        return Control::Select(label.unwrap_or_default());
    }
    let options = doc.options(el);
    let first = chosen
        .first()
        .and_then(|c| options.iter().position(|o| o == c));
    let from = first.map_or(0, |i| (i + 1).saturating_sub(size));
    let rows = options.iter().skip(from).take(size);
    Control::List {
        rows: rows
            .map(|&o| (doc.option_text(o), chosen.contains(&o)))
            .collect(),
        size,
    }
}

/// The size of a canvas's bitmap: its `width` and `height` attributes by
/// HTML's rules for non-negative integers, 300 by 150 without them.
pub fn canvas_size(doc: &Document, n: NodeId) -> (u32, u32) {
    let side = |name: &str, default: u32| {
        let v = doc.attr(n, name).unwrap_or("");
        let v = v.trim_start_matches([' ', '\t', '\n', '\x0c', '\r']);
        let v = v.strip_prefix('+').unwrap_or(v);
        let end = v.bytes().take_while(u8::is_ascii_digit).count();
        match v[..end].parse::<u64>() {
            Ok(x) => x.min(i32::MAX as u64) as u32,
            Err(_) if end > 0 => i32::MAX as u32,
            Err(_) => default,
        }
    };
    (side("width", 300), side("height", 150))
}

pub struct Builder<'a> {
    pub doc: &'a Document,
    pub styles: &'a StyleMap,
    pub images: &'a dyn Fn(NodeId) -> ImageState,
    /// Boxes from the layout before that are still right.
    pub(crate) old: RefCell<crate::reuse::Store<LBox>>,
}

fn roman(mut n: u32, upper: bool) -> String {
    const T: &[(u32, &str)] = &[
        (1000, "m"),
        (900, "cm"),
        (500, "d"),
        (400, "cd"),
        (100, "c"),
        (90, "xc"),
        (50, "l"),
        (40, "xl"),
        (10, "x"),
        (9, "ix"),
        (5, "v"),
        (4, "iv"),
        (1, "i"),
    ];
    let mut s = String::new();
    for &(v, r) in T {
        while n >= v {
            s.push_str(r);
            n -= v;
        }
    }
    if upper {
        s.to_uppercase()
    } else {
        s
    }
}

fn alpha(n: u32, upper: bool, greek: bool) -> String {
    let (base, count) = if greek {
        ('α' as u32, 24)
    } else if upper {
        ('A' as u32, 26)
    } else {
        ('a' as u32, 26)
    };
    let mut n = n.max(1);
    let mut s = Vec::new();
    while n > 0 {
        n -= 1;
        let mut c = base + n % count;
        if greek && c >= 0x3C2 {
            c += 1; // skip final sigma
        }
        s.push(char::from_u32(c).unwrap_or('?'));
        n /= count;
    }
    s.iter().rev().collect()
}

/// Is this marker a shape that is drawn, not text?
pub(crate) fn drawn_marker(text: &str) -> Option<char> {
    match text {
        "•" | "◦" | "▪" | "▾" | "▸" => text.chars().next(),
        _ => None,
    }
}

/// The width of a drawn marker, for the font size `em`.
pub(crate) fn marker_size(shape: char, em: f32) -> f32 {
    match shape {
        '▾' | '▸' => em * 0.66,
        _ => (em * 0.33).max(3.0),
    }
}

/// The box of a `list-style-position: inside` marker, the first thing in
/// the item `el`: text, or an empty box wide enough for the shape.
// (styles are large: keep them out of `element_box`'s frame)
#[inline(never)]
fn inside_marker(el: NodeId, style: &Arc<ComputedStyle>, text: String) -> LBox {
    let Some(shape) = drawn_marker(&text) else {
        let text = match style.list_style_type {
            ListStyleType::Str(_) => text,
            _ => text + " ",
        };
        let mut b = LBox::new(BoxKind::Inline, None, anon(style, Display::Inline));
        let t = LBox::new(BoxKind::Text(text, None), Some(el), b.style.clone());
        b.children.push(t);
        return b;
    };
    let em = style.font_size;
    let mut s = ComputedStyle::anonymous(style);
    s.display = Display::InlineBlock;
    s.width = cs_css::LpAuto::Lp(cs_css::Lp::Px(match shape {
        '▾' | '▸' => em * 1.06,
        _ => em + marker_size(shape, em).floor() + 1.0,
    }));
    let mut b = LBox::new(BoxKind::Block(BlockKind::ListItem), None, Arc::new(s));
    b.atomic = true;
    b.marker = Some(text);
    b
}

/// Does `b` begin with the [`inside_marker`] for `text`?
fn has_inside_marker(b: &LBox, text: &str) -> bool {
    let mut at = b.children.first();
    while let Some(b) = at {
        if let Some(m) = &b.marker {
            return b.node.is_none() && m == text;
        }
        if let BoxKind::Text(t, None) = &b.kind {
            return t.trim_end() == text.trim_end();
        }
        at = b.children.first();
    }
    false
}

/// Marker text for a list item with ordinal `n`.
pub fn marker_text(t: &ListStyleType, n: i32) -> Option<String> {
    let un = n.max(0) as u32;
    Some(match t {
        ListStyleType::None => return None,
        ListStyleType::Disc => "•".into(),
        ListStyleType::Circle => "◦".into(),
        ListStyleType::Square => "▪".into(),
        ListStyleType::DisclosureOpen => "▾".into(),
        ListStyleType::DisclosureClosed => "▸".into(),
        ListStyleType::Decimal => format!("{n}."),
        ListStyleType::DecimalLeadingZero => format!("{n:02}."),
        ListStyleType::LowerAlpha => format!("{}.", alpha(un, false, false)),
        ListStyleType::UpperAlpha => format!("{}.", alpha(un, true, false)),
        ListStyleType::LowerRoman => format!("{}.", roman(un, false)),
        ListStyleType::UpperRoman => format!("{}.", roman(un, true)),
        ListStyleType::LowerGreek => format!("{}.", alpha(un, false, true)),
        ListStyleType::Str(s) => s.clone(),
    })
}

fn anon(parent: &ComputedStyle, display: Display) -> Arc<ComputedStyle> {
    let mut s = ComputedStyle::anonymous(parent);
    s.display = display;
    Arc::new(s)
}

impl<'a> Builder<'a> {
    /// Build the box for the root element.
    pub fn build_root(&self) -> Option<LBox> {
        let root = self.doc.document_element()?;
        let style = self.styles.get(root)?.clone();
        let mut b = self.element_box(root, style, None)?;
        if !b.is_block_level() {
            // the root is always a block container
            b.kind = BoxKind::Block(BlockKind::Flow);
            b.atomic = false;
        }
        Some(b)
    }

    // (styles are large: keep them out of `element_box`'s frame)
    #[inline(never)]
    fn generated(&self, el: NodeId, style: &Arc<ComputedStyle>) -> Option<LBox> {
        let Content::Items(items) = &style.content else {
            return None;
        };
        let mut text = String::new();
        let mut pictures = Vec::new();
        for it in items {
            match it {
                ContentItem::Text(t) => text.push_str(t),
                ContentItem::Attr(a) => text.push_str(self.doc.attr(el, a).unwrap_or("")),
                ContentItem::OpenQuote => text.push('“'),
                ContentItem::CloseQuote => text.push('”'),
                ContentItem::Picture(url, w, h) => pictures.push(picture(style, url, (*w, *h))),
                ContentItem::Counter(_, _) | ContentItem::Url(_) => {}
            }
        }
        let mut b = LBox::new(BoxKind::Inline, Some(el), style.clone());
        if !text.is_empty() {
            b.children.push(LBox::new(
                BoxKind::Text(text, None),
                Some(el),
                style.clone(),
            ));
        }
        // (text and pictures are not kept in their order)
        b.children.extend(pictures);
        match style.display {
            Display::Inline => Some(b),
            d => {
                let mut blk = LBox::new(
                    BoxKind::Block(match d {
                        Display::Flex | Display::InlineFlex => BlockKind::Flex,
                        Display::Grid | Display::InlineGrid => BlockKind::Grid,
                        _ => BlockKind::Flow,
                    }),
                    Some(el),
                    style.clone(),
                );
                blk.atomic = d.is_inline_level();
                blk.children = b.children;
                Some(blk)
            }
        }
    }

    fn children_of(&self, el: NodeId, parent_style: &Arc<ComputedStyle>, out: &mut Vec<LBox>) {
        // list numbering
        let tag = self.doc.tag(el).unwrap_or("");
        let reversed = tag == "ol" && self.doc.attr(el, "reversed").is_some();
        let item_count = if reversed {
            self.doc
                .flat_element_children(el)
                .filter(|&c| {
                    self.styles
                        .get(c)
                        .map(|s| s.display == Display::ListItem)
                        .unwrap_or(false)
                })
                .count() as i32
        } else {
            0
        };
        let mut counter: i32 = match self
            .doc
            .attr(el, "start")
            .and_then(|s| s.trim().parse::<i32>().ok())
        {
            Some(s) => s - if reversed { -1 } else { 1 },
            None => {
                if reversed {
                    item_count + 1
                } else {
                    0
                }
            }
        };
        let closed = tag == "details" && self.doc.attr(el, "open").is_none();
        for c in self.doc.flat_children(el) {
            match &self.doc.node(c).data {
                // ua.css hides the elements
                NodeData::Text(_) if closed => {}
                NodeData::Text(t) => out.push(LBox::new(
                    BoxKind::Text(t.clone(), Some(c)),
                    Some(el),
                    parent_style.clone(),
                )),
                NodeData::Element(_) => {
                    let Some(style) = self.styles.get(c).cloned() else {
                        continue;
                    };
                    match style.display {
                        Display::None => {}
                        Display::Contents => self.children_of(c, &style, out),
                        _ => {
                            let li = style.display == Display::ListItem;
                            if li {
                                if let Some(v) = self
                                    .doc
                                    .attr(c, "value")
                                    .and_then(|s| s.trim().parse::<i32>().ok())
                                {
                                    counter = v;
                                } else if reversed {
                                    counter -= 1;
                                } else {
                                    counter += 1;
                                }
                            }
                            let marker = li
                                .then(|| marker_text(&style.list_style_type, counter))
                                .flatten();
                            let (inside, outside) = match style.list_style_inside {
                                true => (marker, None),
                                false => (None, marker),
                            };
                            if let Some(mut b) = self.element_box(c, style.clone(), inside) {
                                if b.marker != outside {
                                    b.marker = outside;
                                    b.invalidate();
                                }
                                out.push(b);
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }

    /// `marker`: the text of a marker inside the box.
    fn element_box(
        &self,
        el: NodeId,
        style: Arc<ComputedStyle>,
        marker: Option<String>,
    ) -> Option<LBox> {
        let memos = match self.old_box(el, marker.as_deref()) {
            Ok(b) => return Some(b),
            Err(memos) => memos,
        };
        let mut b = self.new_box(el, style, marker)?;
        b.whole = true;
        *b.memos.get_mut() = memos;
        Some(b)
    }

    /// The box `el` had, if it can be used again; else what is left of it.
    // (its frame must not add to the recursion through `element_box`)
    #[inline(never)]
    fn old_box(&self, el: NodeId, marker: Option<&str>) -> Result<LBox, Vec<crate::reuse::Memo>> {
        let mut old = self.old.borrow_mut();
        let mut b = old.take(el.0).ok_or_else(Vec::new)?;
        if marker.is_none_or(|m| has_inside_marker(&b, m)) {
            if let Some(a) = &b.adapted {
                (b.style, b.atomic) = (a.style.clone(), a.atomic);
            }
            return Ok(b);
        }
        // another number: use what is in the box, not the box
        b.invalidate();
        let parts = b.children.drain(..).chain(b.legend.take().map(|l| *l));
        parts.for_each(|c| crate::reuse::dismantle(c, &HashSet::new(), &mut old));
        Err(b.memos.take())
    }

    fn new_box(
        &self,
        el: NodeId,
        style: Arc<ComputedStyle>,
        marker: Option<String>,
    ) -> Option<LBox> {
        cs_mem::check();
        let (mut b, done) = self.start_box(el, &style, marker)?;
        if !done {
            self.children_of(el, &style, &mut b.children);
            self.finish_box(el, &mut b);
        }
        Some(b)
    }

    /// The box of `el` up to its first child, and if that is all of it.
    // (its frame must not add to the recursion through `new_box`)
    #[inline(never)]
    fn start_box(
        &self,
        el: NodeId,
        style: &Arc<ComputedStyle>,
        marker: Option<String>,
    ) -> Option<(LBox, bool)> {
        let tag = self.doc.tag(el).unwrap_or("");
        let d = style.display;
        if d == Display::None {
            return None;
        }
        if let Some(b) = self.replaced(el, tag, style) {
            return b.map(|b| (b, true));
        }
        let kind = match d {
            Display::Inline => BoxKind::Inline,
            Display::Flex | Display::InlineFlex => BoxKind::Block(BlockKind::Flex),
            Display::Grid | Display::InlineGrid => BoxKind::Block(BlockKind::Grid),
            Display::Table | Display::InlineTable => BoxKind::Block(BlockKind::Table),
            Display::TableRowGroup | Display::TableHeaderGroup | Display::TableFooterGroup => {
                BoxKind::Block(BlockKind::RowGroup)
            }
            Display::TableRow => BoxKind::Block(BlockKind::Row),
            Display::TableCell => BoxKind::Block(BlockKind::Cell),
            Display::TableCaption => BoxKind::Block(BlockKind::Caption),
            Display::TableColumn | Display::TableColumnGroup => return None,
            Display::ListItem => BoxKind::Block(BlockKind::ListItem),
            _ => BoxKind::Block(BlockKind::Flow),
        };
        let mut b = LBox::new(kind, Some(el), style.clone());
        b.atomic = matches!(
            d,
            Display::InlineBlock | Display::InlineFlex | Display::InlineTable | Display::InlineGrid
        ) || (tag == "button" && d == Display::Inline);
        if tag == "button" && d == Display::Inline {
            b.kind = BoxKind::Block(BlockKind::Flow);
        }
        if let Some(text) = marker {
            b.children.push(inside_marker(el, style, text));
        }
        // children, with generated content
        if let Some(before) = self
            .styles
            .before
            .get(&el)
            .and_then(|s| self.generated(el, s))
        {
            b.children.push(before);
        }
        Some((b, false))
    }

    /// What follows the children of `el`, and what they need around them.
    // (its frame must not add to the recursion through `new_box`)
    #[inline(never)]
    fn finish_box(&self, el: NodeId, b: &mut LBox) {
        if self.doc.is(el, "fieldset") {
            // the first legend child that is in flow is "rendered": it is
            // laid out over the top border instead of inside the fieldset
            let at = b.children.iter().position(|c| {
                matches!(c.kind, BoxKind::Block(_))
                    && !c.is_out_of_flow()
                    && c.node.is_some_and(|n| {
                        self.doc.is(n, "legend") && self.doc.flat_parent(n) == Some(el)
                    })
            });
            if let Some(i) = at {
                b.legend = Some(Box::new(b.children.remove(i)));
            }
        }
        if let Some(after) = self
            .styles
            .after
            .get(&el)
            .and_then(|s| self.generated(el, s))
        {
            b.children.push(after);
        }
        fixup(b);
        if matches!(b.kind, BoxKind::Block(BlockKind::Table)) && b.style.border_collapse {
            crate::table::collapse_borders(self.doc, b);
        }
    }

    /// The box of a replaced or special element, or `Some(None)` for one
    /// without a box.
    #[inline(never)]
    fn replaced(&self, el: NodeId, tag: &str, style: &Arc<ComputedStyle>) -> Option<Option<LBox>> {
        let attr = |n: &str| self.doc.attr(el, n);
        let style = style.clone();
        let b = match tag {
            "br" => Some(LBox::new(BoxKind::LineBreak, Some(el), style)),
            "wbr" => {
                // a line may end here even in `nowrap` text
                let mut st = (*style).clone();
                st.white_space = cs_css::style::WhiteSpace::Normal;
                let space = BoxKind::Text("\u{200B}".into(), None);
                Some(LBox::new(space, Some(el), Arc::new(st)))
            }
            "img" => {
                let natural = match (self.images)(el) {
                    ImageState::Loaded(w, h) => Some((w, h)),
                    ImageState::Broken => {
                        // render the alt text instead
                        let alt = attr("alt").unwrap_or("").to_string();
                        // a box too small for the broken-image icon and the
                        // text keeps its size; any other becomes inline
                        let small = |l: &cs_css::values::LpAuto| matches!(l, cs_css::values::LpAuto::Lp(l) if l.fixed().is_some_and(|v| v < 16.0));
                        if !alt.is_empty() && !small(&style.width) && !small(&style.height) {
                            // room for the broken-image icon before the text
                            let mut st = (*style).clone();
                            st.width = cs_css::values::LpAuto::Auto;
                            st.height = cs_css::values::LpAuto::Auto;
                            st.padding[3] = cs_css::values::Lp::Px(16.0);
                            // the alt text sits in a shrink-to-fit box
                            let inline = st.display == Display::Inline;
                            if inline {
                                st.display = Display::InlineBlock;
                            }
                            let style = Arc::new(st);
                            let mut b =
                                LBox::new(BoxKind::Block(BlockKind::Flow), Some(el), style.clone());
                            b.atomic = inline;
                            b.broken_icon = true;
                            b.children
                                .push(LBox::new(BoxKind::Text(alt, None), Some(el), style));
                            fixup(&mut b);
                            return Some(Some(b));
                        }
                        None
                    }
                    ImageState::Loading => None,
                };
                Some(LBox::new(
                    BoxKind::Image { node: el, natural },
                    Some(el),
                    style,
                ))
            }
            "input" => {
                let ty = attr("type").unwrap_or("text").to_ascii_lowercase();
                let value = self
                    .doc
                    .values
                    .get(&el)
                    .cloned()
                    .unwrap_or_else(|| attr("value").unwrap_or("").to_string());
                let checked = self
                    .doc
                    .checked
                    .get(&el)
                    .copied()
                    .unwrap_or(attr("checked").is_some());
                let control = match ty.as_str() {
                    "hidden" => return Some(None),
                    "checkbox" => Control::Checkbox(checked),
                    "radio" => Control::Radio(checked),
                    "submit" => Control::Button(if attr("value").is_some() {
                        value
                    } else {
                        "Submit".into()
                    }),
                    "reset" => Control::Button(if attr("value").is_some() {
                        value
                    } else {
                        "Reset".into()
                    }),
                    "button" => Control::Button(value),
                    "image" => {
                        let natural = match (self.images)(el) {
                            ImageState::Loaded(w, h) => Some((w, h)),
                            _ => None,
                        };
                        return Some(Some(LBox::new(
                            BoxKind::Image { node: el, natural },
                            Some(el),
                            style,
                        )));
                    }
                    "file" => Control::Button(match self.doc.files.get(&el).map(Vec::as_slice) {
                        None | Some([]) => "Choose file…".into(),
                        Some([f]) => f.name.clone(),
                        Some(fs) => format!("{} files", fs.len()),
                    }),
                    "color" => {
                        let v = value.trim().strip_prefix('#').unwrap_or("");
                        let rgb = (v.len() == 6)
                            .then(|| u32::from_str_radix(v, 16).ok())
                            .flatten()
                            .unwrap_or(0);
                        let c = cs_css::Color {
                            r: (rgb >> 16) as u8,
                            g: (rgb >> 8) as u8,
                            b: rgb as u8,
                            a: 255,
                        };
                        Control::Color(c)
                    }
                    "range" => {
                        let num = |n: &str| {
                            attr(n)
                                .and_then(|v| v.trim().parse::<f32>().ok())
                                .filter(|v| v.is_finite())
                        };
                        let min = num("min").unwrap_or(0.0);
                        let max = num("max").unwrap_or(100.0).max(min);
                        let v = self
                            .doc
                            .values
                            .get(&el)
                            .and_then(|v| v.trim().parse::<f32>().ok())
                            .or_else(|| num("value"))
                            .unwrap_or(min + (max - min) / 2.0)
                            .clamp(min, max);
                        let frac = if max > min {
                            (v - min) / (max - min)
                        } else {
                            0.0
                        };
                        Control::Range(frac)
                    }
                    "date" | "time" | "datetime-local" | "month" | "week" => Control::Text {
                        value,
                        placeholder: false,
                        password: false,
                    },
                    _ => {
                        if value.is_empty() {
                            Control::Text {
                                value: attr("placeholder").unwrap_or("").to_string(),
                                placeholder: true,
                                password: false,
                            }
                        } else {
                            Control::Text {
                                value,
                                placeholder: false,
                                password: ty == "password",
                            }
                        }
                    }
                };
                Some(LBox::new(BoxKind::Control(control), Some(el), style))
            }
            "textarea" => {
                let v = self
                    .doc
                    .values
                    .get(&el)
                    .cloned()
                    .unwrap_or_else(|| self.doc.text_content(el));
                Some(LBox::new(
                    BoxKind::Control(Control::TextArea(v)),
                    Some(el),
                    style,
                ))
            }
            "select" => {
                let control = select_control(self.doc, el);
                Some(LBox::new(BoxKind::Control(control), Some(el), style))
            }
            "progress" => {
                let value = attr("value")
                    .and_then(|v| v.trim().parse::<f32>().ok())
                    .filter(|v| v.is_finite() && *v >= 0.0);
                let max = attr("max")
                    .and_then(|v| v.trim().parse::<f32>().ok())
                    .filter(|v| v.is_finite() && *v > 0.0)
                    .unwrap_or(1.0);
                let frac = value.map(|v| (v.min(max) / max).clamp(0.0, 1.0));
                let mut b = LBox::new(BoxKind::Control(Control::Progress(frac)), Some(el), style);
                b.atomic = true;
                Some(b)
            }
            "meter" => {
                let num = |n: &str| {
                    attr(n)
                        .and_then(|v| v.trim().parse::<f32>().ok())
                        .filter(|v| v.is_finite())
                };
                let min = num("min").unwrap_or(0.0);
                let max = num("max").unwrap_or(1.0).max(min);
                let v = num("value").unwrap_or(0.0).clamp(min, max);
                let low = num("low").unwrap_or(min).clamp(min, max);
                let high = num("high").unwrap_or(max).clamp(low, max);
                let opt = num("optimum")
                    .unwrap_or(min + (max - min) / 2.0)
                    .clamp(min, max);
                let zone = if opt < low {
                    if v < low {
                        MeterZone::Optimum
                    } else if v <= high {
                        MeterZone::Suboptimal
                    } else {
                        MeterZone::EvenLessGood
                    }
                } else if opt > high {
                    if v > high {
                        MeterZone::Optimum
                    } else if v >= low {
                        MeterZone::Suboptimal
                    } else {
                        MeterZone::EvenLessGood
                    }
                } else if (low..=high).contains(&v) {
                    MeterZone::Optimum
                } else {
                    MeterZone::Suboptimal
                };
                let frac = if max > min {
                    (v - min) / (max - min)
                } else {
                    0.0
                };
                let mut b = LBox::new(
                    BoxKind::Control(Control::Meter(frac, zone)),
                    Some(el),
                    style,
                );
                b.atomic = true;
                Some(b)
            }
            "canvas" => {
                // an image of the size its attributes say
                let (w, h) = canvas_size(self.doc, el);
                let natural = Some((w as f32, h as f32));
                Some(LBox::new(
                    BoxKind::Image { node: el, natural },
                    Some(el),
                    style,
                ))
            }
            "video" => {
                // the size of its picture or poster, once that is known
                let natural = match (self.images)(el) {
                    ImageState::Loaded(w, h) => Some((w, h)),
                    _ => Some((300.0, 150.0)),
                };
                Some(LBox::new(
                    BoxKind::Image { node: el, natural },
                    Some(el),
                    style,
                ))
            }
            "iframe" | "embed" | "object" | "audio" => {
                if tag == "audio" && attr("controls").is_none() {
                    return Some(None);
                }
                Some(LBox::new(BoxKind::Embed, Some(el), style))
            }
            "math" if matches!(style.display, Display::Math | Display::BlockMath) => {
                Some(LBox::new(BoxKind::Math, Some(el), style))
            }
            "svg" => {
                // a replaced box: block.rs builds its scene (crate::svg)
                Some(LBox::new(BoxKind::Embed, Some(el), style))
            }
            _ => return None,
        };
        Some(b)
    }
}

fn anon_block(
    parent: &ComputedStyle,
    kind: BlockKind,
    display: Display,
    children: Vec<LBox>,
) -> LBox {
    let mut a = LBox::new(BoxKind::Block(kind), None, anon(parent, display));
    a.children = children;
    a
}
/// The box of a picture in generated content: inline, of its own size.
fn picture(parent: &ComputedStyle, url: &str, (w, h): (u32, u32)) -> LBox {
    let mut st = ComputedStyle::inherit_from(parent);
    st.display = Display::InlineBlock;
    // (no border style: no border)
    st.border_width = [0.0; 4];
    st.width = LpAuto::Lp(Lp::Px(w as f32));
    st.height = LpAuto::Lp(Lp::Px(h as f32));
    st.background_image = BgImage::Url(url.to_string());
    st.background_repeat = BgRepeat::NoRepeat;
    let mut b = LBox::new(BoxKind::Block(BlockKind::Flow), None, Arc::new(st));
    b.atomic = true;
    b
}

/// Ensure block containers hold either only block-level or only
/// inline-level children (wrapping inline runs in anonymous blocks), turn
/// inline boxes that contain blocks into blocks, blockify flex items and
/// wrap stray table parts in anonymous tables.
pub fn fixup(b: &mut LBox) {
    // inline containing block-level descendants → behave as a block
    if matches!(b.kind, BoxKind::Inline) && b.children.iter().any(|c| c.is_in_flow_block()) {
        b.kind = BoxKind::Block(BlockKind::Flow);
        let mut s = (*b.style).clone();
        s.display = Display::Block;
        b.style = Arc::new(s);
    }
    let BoxKind::Block(kind) = b.kind else { return };
    let parent = b.style.clone();
    match kind {
        BlockKind::Flex | BlockKind::Grid => {
            // every child element is a flex or grid item; runs of text get anonymous blocks
            let kids = std::mem::take(&mut b.children);
            let mut run: Vec<LBox> = Vec::new();
            for mut c in kids {
                match c.kind {
                    BoxKind::Text(..) => run.push(c),
                    BoxKind::LineBreak => {}
                    _ => {
                        if !run.iter().all(|r| r.is_collapsible_ws()) {
                            b.children.push(anon_block(
                                &parent,
                                BlockKind::Flow,
                                Display::Block,
                                std::mem::take(&mut run),
                            ));
                        }
                        run.clear();
                        if matches!(c.kind, BoxKind::Inline) {
                            c.kind = BoxKind::Block(BlockKind::Flow);
                            let mut s = (*c.style).clone();
                            s.display = Display::Block;
                            c.style = Arc::new(s);
                            c.whole = false;
                            fixup(&mut c);
                        } else if let Some(a) = &c.adapted {
                            c.style = a.item_style.clone();
                        } else if c.atomic || c.style.display.is_inline_level() {
                            let style = c.style.clone();
                            if style.display.is_inline_level() {
                                Arc::make_mut(&mut c.style).display = style.display.blockify();
                            }
                            c.adapted = Some(Box::new(Adapted {
                                atomic: c.atomic,
                                style,
                                item_style: c.style.clone(),
                            }));
                        }
                        c.atomic = false;
                        b.children.push(c);
                    }
                }
            }
            if !run.iter().all(|r| r.is_collapsible_ws()) {
                b.children
                    .push(anon_block(&parent, BlockKind::Flow, Display::Block, run));
            }
        }
        BlockKind::Table | BlockKind::RowGroup | BlockKind::Row => {
            // whitespace between table parts is irrelevant
            b.children.retain(|c| !c.is_collapsible_ws());
        }
        _ => {
            // stray table parts → anonymous table
            if b.children.iter().any(|c| c.is_table_part()) {
                let kids = std::mem::take(&mut b.children);
                let mut run: Vec<LBox> = Vec::new();
                for c in kids {
                    if c.is_table_part() || (!run.is_empty() && c.is_collapsible_ws()) {
                        run.push(c);
                    } else {
                        if !run.is_empty() {
                            run.retain(|r| !r.is_collapsible_ws());
                            b.children.push(anon_block(
                                &parent,
                                BlockKind::Table,
                                Display::Table,
                                std::mem::take(&mut run),
                            ));
                        }
                        b.children.push(c);
                    }
                }
                if !run.is_empty() {
                    run.retain(|r| !r.is_collapsible_ws());
                    b.children
                        .push(anon_block(&parent, BlockKind::Table, Display::Table, run));
                }
            }
            let has_block = b.children.iter().any(|c| c.is_in_flow_block());
            let has_inline = b
                .children
                .iter()
                .any(|c| c.is_inline_level() && !c.is_collapsible_ws() && !c.is_out_of_flow());
            if has_block && has_inline {
                let kids = std::mem::take(&mut b.children);
                let mut run: Vec<LBox> = Vec::new();
                for c in kids {
                    if c.is_in_flow_block() {
                        if run
                            .iter()
                            .any(|r| !r.is_collapsible_ws() && !r.is_out_of_flow())
                        {
                            b.children.push(anon_block(
                                &parent,
                                BlockKind::Flow,
                                Display::Block,
                                std::mem::take(&mut run),
                            ));
                        } else {
                            // keep floats/abspos from a whitespace-only run
                            b.children
                                .extend(run.drain(..).filter(|r| r.is_out_of_flow()));
                        }
                        b.children.push(c);
                    } else {
                        run.push(c);
                    }
                }
                if run
                    .iter()
                    .any(|r| !r.is_collapsible_ws() && !r.is_out_of_flow())
                {
                    b.children
                        .push(anon_block(&parent, BlockKind::Flow, Display::Block, run));
                } else {
                    b.children
                        .extend(run.into_iter().filter(|r| r.is_out_of_flow()));
                }
            } else if has_block {
                b.children.retain(|c| !c.is_collapsible_ws());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn markers() {
        assert_eq!(marker_text(&ListStyleType::Decimal, 3).unwrap(), "3.");
        assert_eq!(marker_text(&ListStyleType::LowerRoman, 14).unwrap(), "xiv.");
        assert_eq!(marker_text(&ListStyleType::UpperAlpha, 28).unwrap(), "AB.");
        assert_eq!(marker_text(&ListStyleType::Disc, 1).unwrap(), "•");
    }
}
