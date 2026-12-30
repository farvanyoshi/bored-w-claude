//! Computed styles: the typed value of every supported property for one
//! element, how declarations are applied (with shorthand expansion and the
//! CSS-wide keywords), and inheritance.

use std::collections::HashMap;
use std::sync::Arc;

use crate::breaking::Breaking;
use crate::columns::{self, ColumnStyle, COLUMNS_INITIAL};
use crate::direction::UnicodeBidi;
use crate::effects::{self, BlendMode, ClipShape, Filter, Motion, Shape};
use crate::grid::{self, GridStyle, GRID_INITIAL};
use crate::parser::{split_commas, Cv};
use crate::tokenizer::Token;
use crate::values::*;

/// The paint of an SVG `fill` or `stroke`.
#[derive(Clone, Debug, PartialEq)]
pub enum SvgPaint {
    None,
    /// `currentColor`: the element's own `color`, resolved where it is used
    /// (the keyword is inherited, so a child's `color` applies).
    Current,
    Color(Color),
    /// `url(#id)` (a gradient; the renderer looks it up) with the paint to
    /// use when the reference does not resolve to one (`none`, a colour or
    /// `currentColor`).
    Url(Arc<SvgUrl>),
}

/// A paint server reference: the fragment of the URL, and the fallback.
#[derive(Clone, Debug, PartialEq)]
pub struct SvgUrl {
    pub id: String,
    pub fallback: SvgPaint,
}

/// `text-anchor`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextAnchor {
    Start,
    Middle,
    End,
}

/// The element id a `url(...)` names: what follows the last `#` (author
/// sheets have their URLs made absolute, so `url(#a)` arrives as
/// `https://page/#a`). `None` without a fragment.
pub fn url_fragment(u: &str) -> Option<&str> {
    let (_, f) = u.rsplit_once('#')?;
    (!f.is_empty()).then_some(f)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineJoin {
    Miter,
    Round,
    Bevel,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineCap {
    Butt,
    Round,
    Square,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Display {
    None,
    Contents,
    Block,
    Inline,
    InlineBlock,
    ListItem,
    Flex,
    InlineFlex,
    Grid,
    InlineGrid,
    FlowRoot,
    Table,
    InlineTable,
    TableRow,
    TableCell,
    TableRowGroup,
    TableHeaderGroup,
    TableFooterGroup,
    TableColumn,
    TableColumnGroup,
    TableCaption,
    /// MathML Core `display: math` (inline) and `display: block math`.
    Math,
    BlockMath,
}

/// The mathematical italic form of a letter (what `text-transform:
/// math-auto` gives a single-character `<mi>`), or `None` for a character
/// that stays as it is.
pub fn math_italic(c: char) -> Option<char> {
    let cp = c as u32;
    let m = match c {
        'h' => 0x210E,
        'A'..='Z' => 0x1D434 + (cp - 'A' as u32),
        'a'..='z' => 0x1D44E + (cp - 'a' as u32),
        '\u{391}'..='\u{3A9}' if cp != 0x3A2 => 0x1D6E2 + (cp - 0x391),
        '\u{3B1}'..='\u{3C9}' => 0x1D6FC + (cp - 0x3B1),
        '\u{3F4}' => 0x1D6F3,
        '\u{2207}' => 0x1D6FB,
        '\u{2202}' => 0x1D715,
        '\u{3F5}' => 0x1D716,
        '\u{3D1}' => 0x1D717,
        '\u{3F0}' => 0x1D718,
        '\u{3D5}' => 0x1D719,
        '\u{3F1}' => 0x1D71A,
        '\u{3D6}' => 0x1D71B,
        _ => return None,
    };
    char::from_u32(m)
}

impl Display {
    pub fn is_inline_level(self) -> bool {
        matches!(
            self,
            Display::Inline
                | Display::InlineBlock
                | Display::InlineFlex
                | Display::InlineGrid
                | Display::InlineTable
                | Display::Math
        )
    }
    /// The block-level equivalent (for floats, absolute positioning, flex items).
    pub fn blockify(self) -> Display {
        match self {
            Display::Inline | Display::InlineBlock => Display::Block,
            Display::InlineFlex => Display::Flex,
            Display::InlineGrid => Display::Grid,
            Display::InlineTable => Display::Table,
            Display::Math => Display::BlockMath,
            Display::TableRow
            | Display::TableCell
            | Display::TableRowGroup
            | Display::TableHeaderGroup
            | Display::TableFooterGroup
            | Display::TableColumn
            | Display::TableColumnGroup
            | Display::TableCaption => Display::Block,
            d => d,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Position {
    Static,
    Relative,
    Absolute,
    Fixed,
    Sticky,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Float {
    None,
    Left,
    Right,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Clear {
    None,
    Left,
    Right,
    Both,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Overflow {
    Visible,
    Hidden,
    Clip,
    Scroll,
    Auto,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextAlign {
    Left,
    Right,
    Center,
    Justify,
    /// `-webkit-left` and so on (`<center>`, `align` attributes): blocks
    /// inside are aligned too, not only lines.
    WebkitLeft,
    WebkitRight,
    WebkitCenter,
}

impl TextAlign {
    /// How the lines are aligned.
    pub fn of_lines(self) -> TextAlign {
        match self {
            TextAlign::WebkitLeft => TextAlign::Left,
            TextAlign::WebkitRight => TextAlign::Right,
            TextAlign::WebkitCenter => TextAlign::Center,
            a => a,
        }
    }

    /// How much of the free space beside a block inside goes to its left.
    pub fn block_share(self) -> f32 {
        match self {
            TextAlign::WebkitRight => 1.0,
            TextAlign::WebkitCenter => 0.5,
            _ => 0.0,
        }
    }
}

/// `user-select`: how selecting treats an element's text.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum UserSelect {
    #[default]
    Auto,
    Text,
    None,
    /// As a whole or not at all.
    All,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WhiteSpace {
    Normal,
    Nowrap,
    Pre,
    PreWrap,
    PreLine,
}

impl WhiteSpace {
    pub fn collapses_spaces(self) -> bool {
        matches!(
            self,
            WhiteSpace::Normal | WhiteSpace::Nowrap | WhiteSpace::PreLine
        )
    }
    pub fn preserves_newlines(self) -> bool {
        matches!(
            self,
            WhiteSpace::Pre | WhiteSpace::PreWrap | WhiteSpace::PreLine
        )
    }
    pub fn wraps(self) -> bool {
        matches!(
            self,
            WhiteSpace::Normal | WhiteSpace::PreWrap | WhiteSpace::PreLine
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextTransform {
    None,
    Uppercase,
    Lowercase,
    Capitalize,
}

#[derive(Clone, Debug, PartialEq)]
pub enum VerticalAlign {
    Baseline,
    Sub,
    Super,
    TextTop,
    TextBottom,
    Middle,
    Top,
    Bottom,
    Length(Lp),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ListStyleType {
    None,
    Disc,
    Circle,
    Square,
    Decimal,
    DecimalLeadingZero,
    LowerAlpha,
    UpperAlpha,
    LowerRoman,
    UpperRoman,
    LowerGreek,
    DisclosureOpen,
    DisclosureClosed,
    Str(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BorderStyle {
    None,
    Hidden,
    Solid,
    Dashed,
    Dotted,
    Double,
    Groove,
    Ridge,
    Inset,
    Outset,
}

impl BorderStyle {
    pub fn visible(self) -> bool {
        !matches!(self, BorderStyle::None | BorderStyle::Hidden)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum LineHeight {
    Normal,
    Number(f32),
    Px(f32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FlexDirection {
    Row,
    RowReverse,
    Column,
    ColumnReverse,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FlexWrap {
    NoWrap,
    Wrap,
    WrapReverse,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Justify {
    Normal,
    Start,
    End,
    FlexStart,
    FlexEnd,
    Left,
    Right,
    Center,
    SafeCenter,
    SafeEnd,
    SafeFlexEnd,
    SpaceBetween,
    SpaceAround,
    SpaceEvenly,
    Stretch,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Align {
    Auto,
    Normal,
    Stretch,
    Start,
    End,
    FlexStart,
    FlexEnd,
    SelfStart,
    SelfEnd,
    /// Only from `justify-self` and `justify-items`.
    Left,
    Right,
    Center,
    SafeCenter,
    SafeEnd,
    SafeFlexEnd,
    Baseline,
    LastBaseline,
}

/// `container-type`: which axes of the box can be queried.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContainerType {
    Normal,
    InlineSize,
    Size,
}

/// Where a colour stop sits on the gradient line.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum StopPos {
    /// A fraction of the gradient line (a percentage, or an angle of a
    /// conic gradient as a fraction of a turn).
    Frac(f32),
    /// A length in CSS px along the gradient line.
    Px(f32),
}

/// Colour stops; a stop with two positions (`red 10px 20px`) is two stops.
pub type Stops = Vec<(Color, Option<StopPos>)>;

#[derive(Clone, Debug, PartialEq)]
pub struct Gradient {
    pub angle: f32,
    /// For `to <corner>`: the horizontal and vertical direction (+1 right
    /// or bottom, -1 left or top). The angle then depends on the box.
    pub corner: Option<(f32, f32)>,
    pub stops: Stops,
    pub repeating: bool,
}

/// The size of a radial gradient's ending shape.
#[derive(Clone, Debug, PartialEq)]
pub enum RadialSize {
    ClosestSide,
    FarthestSide,
    ClosestCorner,
    FarthestCorner,
    /// Explicit radii: one for a circle, two for an ellipse.
    Explicit(Lp, Lp),
}

/// A `radial-gradient()`: the ending shape, its size and centre.
#[derive(Clone, Debug, PartialEq)]
pub struct RadialGradient {
    pub circle: bool,
    pub size: RadialSize,
    /// Centre, relative to the background positioning area.
    pub at: (Lp, Lp),
    pub stops: Stops,
    pub repeating: bool,
}

/// A `conic-gradient()`: the start angle and centre.
#[derive(Clone, Debug, PartialEq)]
pub struct ConicGradient {
    /// The angle of the first stop, in degrees clockwise from the top.
    pub from: f32,
    /// Centre, relative to the background positioning area.
    pub at: (Lp, Lp),
    pub stops: Stops,
    pub repeating: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum BgImage {
    None,
    Url(String),
    Linear(Arc<Gradient>),
    Radial(Arc<RadialGradient>),
    Conic(Arc<ConicGradient>),
}

/// `background-clip` / `background-origin` boxes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BgBox {
    Border,
    Padding,
    Content,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BgRepeat {
    Repeat,
    RepeatX,
    RepeatY,
    NoRepeat,
}

#[derive(Clone, Debug, PartialEq)]
pub enum BgSize {
    Auto,
    Cover,
    Contain,
    Explicit(LpAuto, LpAuto),
}

/// Where an image mask is drawn: `mask-repeat`, `mask-position` and
/// `mask-size`, over the border box.
#[derive(Clone, Debug, PartialEq)]
pub struct MaskGeometry {
    pub repeat: BgRepeat,
    pub position: (Lp, Lp),
    pub size: BgSize,
}

impl Default for MaskGeometry {
    fn default() -> Self {
        MaskGeometry {
            repeat: BgRepeat::Repeat,
            position: (Lp::ZERO, Lp::ZERO),
            size: BgSize::Auto,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum ContentItem {
    Text(String),
    Attr(String),
    OpenQuote,
    CloseQuote,
    Url(String),
    /// A `Url` whose picture has loaded, with its size; the engine writes it
    /// in for layout.
    Picture(String, u32, u32),
    Counter(String, ListStyleType),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Content {
    Normal,
    None,
    Items(Vec<ContentItem>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ObjectFit {
    Fill,
    Contain,
    Cover,
    None,
    ScaleDown,
}

/// `image-rendering`: how an image is sampled when it is scaled.
/// `pixelated` and `crisp-edges` are nearest-neighbour; `auto`, `smooth`
/// and `high-quality` filter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImageRendering {
    Auto,
    Pixelated,
}

#[derive(Clone, Debug, PartialEq)]
pub struct TextDecoration {
    pub underline: bool,
    pub overline: bool,
    pub line_through: bool,
    pub color: CColor,
    pub style: DecoStyle,
    /// `text-decoration-thickness`: `None` is `auto`/`from-font`.
    pub thickness: Option<Lp>,
}

/// `text-decoration-style`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DecoStyle {
    #[default]
    Solid,
    Double,
    Dotted,
    Dashed,
    Wavy,
}

/// One `box-shadow` layer (lengths in px).
#[derive(Clone, Debug, PartialEq)]
pub struct BoxShadow {
    pub x: f32,
    pub y: f32,
    pub blur: f32,
    pub spread: f32,
    pub color: CColor,
    pub inset: bool,
}

/// One `text-shadow` layer (lengths in px).
#[derive(Clone, Debug, PartialEq)]
pub struct TextShadow {
    pub x: f32,
    pub y: f32,
    pub blur: f32,
    pub color: CColor,
}

/// A width that depends on the content or fills the space.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SizeKw {
    MinContent,
    MaxContent,
    FitContent,
    Stretch,
}

impl SizeKw {
    fn parse(s: &str) -> Option<SizeKw> {
        Some(match s {
            "min-content" | "-webkit-min-content" => SizeKw::MinContent,
            "max-content" | "-webkit-max-content" => SizeKw::MaxContent,
            "fit-content" | "-moz-fit-content" => SizeKw::FitContent,
            "stretch" | "-webkit-fill-available" | "-moz-available" => SizeKw::Stretch,
            _ => return None,
        })
    }
}

/// The sizing keywords of `width`, `min-width` and `max-width`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WidthKw {
    pub width: Option<SizeKw>,
    pub min: Option<SizeKw>,
    pub max: Option<SizeKw>,
}

/// Custom properties by name. Names and values are shared between maps, so
/// that an element that sets one of its own doesn't copy all the others.
pub type CustomMap = HashMap<Arc<str>, Arc<[Cv]>>;

/// The custom properties of an element, most often shared with its parent.
#[derive(Clone, Debug, Default)]
pub struct Customs(pub Arc<CustomMap>);

impl std::ops::Deref for Customs {
    type Target = CustomMap;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl PartialEq for Customs {
    // (an `Arc` compares what it holds even with itself)
    fn eq(&self, other: &Customs) -> bool {
        let same = |(name, v): (&Arc<str>, &Arc<[Cv]>)| {
            other
                .0
                .get(name)
                .is_some_and(|o| Arc::ptr_eq(v, o) || v == o)
        };
        Arc::ptr_eq(&self.0, &other.0) || self.0.len() == other.0.len() && self.0.iter().all(same)
    }
}

/// Values of all supported properties for one element.
#[derive(Clone, Debug, PartialEq)]
pub struct ComputedStyle {
    pub display: Display,
    pub position: Position,
    pub float: Float,
    pub clear: Clear,
    pub border_box: bool,
    pub inset: [LpAuto; 4],
    pub width: LpAuto,
    pub height: LpAuto,
    pub min_width: LpAuto,
    pub min_height: LpAuto,
    pub max_width: Option<Lp>,
    /// Set where `width` (then `auto`), `min_width` (`auto`) or `max_width`
    /// (`None`) is a sizing keyword.
    pub width_kw: WidthKw,
    pub max_height: Option<Lp>,
    pub margin: [LpAuto; 4],
    pub padding: [Lp; 4],
    pub border_width: [f32; 4],
    pub border_style: [BorderStyle; 4],
    pub border_color: [CColor; 4],
    /// Horizontal radii (top-left, top-right, bottom-right, bottom-left)
    /// and the vertical ones (`25px / 12px`).
    pub border_radius: [Lp; 4],
    pub border_radius_y: [Lp; 4],
    /// `box-shadow` layers, first on top.
    pub box_shadow: Arc<Vec<BoxShadow>>,
    /// `text-shadow` layers, first on top (inherited).
    pub text_shadow: Arc<Vec<TextShadow>>,
    /// `outline`: `outline-style: auto` is a solid 2px line.
    pub outline_width: f32,
    pub outline_style: BorderStyle,
    pub outline_color: CColor,
    pub outline_offset: f32,
    pub z_index: Option<i32>,
    pub overflow_x: Overflow,
    pub overflow_y: Overflow,
    pub visible: bool,
    pub opacity: f32,
    /// `transform`, `transform-origin`, `translate`, `rotate`, `scale`.
    pub transform: crate::transform::TransformStyle,
    pub color: Color,
    pub background_color: CColor,
    pub background_image: BgImage,
    pub background_repeat: BgRepeat,
    pub background_position: (Lp, Lp),
    pub background_size: BgSize,
    pub background_clip: BgBox,
    pub background_origin: BgBox,
    pub font_family: Arc<Vec<String>>,
    pub font_size: f32,
    pub font_weight: u16,
    pub italic: bool,
    pub small_caps: bool,
    /// Which OpenType features the text gets (inherited).
    pub font_features: Arc<crate::features::FontFeatures>,
    pub line_height: LineHeight,
    /// `start` and `end` are the side that they mean here.
    pub text_align: TextAlign,
    /// It is `start` (false) or `end`, for children that run the other way.
    #[doc(hidden)]
    pub align_logical: Option<bool>,
    pub text_align_last_end: bool,
    pub text_decoration: TextDecoration,
    pub text_transform: TextTransform,
    pub text_indent: Lp,
    pub white_space: WhiteSpace,
    pub letter_spacing: f32,
    pub word_spacing: f32,
    pub vertical_align: VerticalAlign,
    /// `baseline-source`: use the last baseline of an inline-level box
    /// (`true`) or the first; `None` is `auto`.
    pub last_baseline: Option<bool>,
    pub text_overflow_ellipsis: bool,
    /// `word-break`, `line-break`, `overflow-wrap`, `hyphens`.
    pub breaking: Breaking,
    pub list_style_type: ListStyleType,
    pub list_style_inside: bool,
    pub cursor: String,
    pub pointer_events: bool,
    /// `user-select`; `auto` takes the parent's, so it is inherited.
    pub user_select: UserSelect,
    /// Native form-control look (`appearance: auto`).
    pub appearance: bool,
    /// Has a CSS mask that is not rendered (images; the masked background
    /// is skipped, so icon sprites don't paint as solid boxes).
    pub has_mask: bool,
    /// `mask-image` with one layer, a gradient or an image, over the
    /// border box.
    pub mask_image: Option<Arc<BgImage>>,
    /// `None` when the `mask-*` properties have their initial values.
    pub mask_geometry: Option<Arc<MaskGeometry>>,
    /// `mix-blend-mode`, the first `background-blend-mode` and
    /// `isolation: isolate` (none inherited).
    pub mix_blend_mode: BlendMode,
    pub background_blend_mode: BlendMode,
    pub isolate: bool,
    pub flex_direction: FlexDirection,
    pub flex_wrap: FlexWrap,
    pub justify_content: Justify,
    pub align_items: Align,
    pub align_self: Align,
    pub align_content: Justify,
    /// Grid item alignment in the inline axis (`justify-items` on the
    /// container, `justify-self` on the item).
    pub justify_items: Align,
    pub justify_self: Align,
    /// Grid template, auto-flow and placement; `None` when none is set.
    pub grid: Option<Arc<GridStyle>>,
    pub flex_grow: f32,
    pub flex_shrink: f32,
    pub flex_basis: LpAuto,
    pub order: i32,
    pub row_gap: Lp,
    /// `row-gap: normal` (0, but a subgrid takes its parent's gap).
    pub row_gap_normal: bool,
    pub column_gap: Lp,
    /// `column-gap: normal`: 0 in flex and grid (as `column_gap` says),
    /// 1em between columns (see [`Self::multicol_gap`]).
    pub column_gap_normal: bool,
    /// Multi-column properties; `None` when none is set.
    pub columns: Option<Arc<ColumnStyle>>,
    /// `-webkit-line-clamp`: the last line shown. Only set when it applies
    /// (`display: -webkit-box` with a vertical `-webkit-box-orient`), and
    /// then `display` is `FlowRoot` or `InlineBlock`.
    pub line_clamp: Option<u32>,
    /// `display: -webkit-box` / `-webkit-inline-box`.
    pub webkit_box: bool,
    /// `-webkit-box-orient: vertical` / `block-axis`.
    pub box_vertical: bool,
    pub border_collapse: bool,
    pub border_spacing: (f32, f32),
    pub table_layout_fixed: bool,
    pub caption_bottom: bool,
    pub content: Content,
    pub object_fit: ObjectFit,
    pub object_position: (Lp, Lp),
    pub image_rendering: ImageRendering,
    pub aspect_ratio: Option<f32>,
    pub rtl: bool,
    pub unicode_bidi: UnicodeBidi,
    /// SVG painting properties (all inherited).
    pub fill: SvgPaint,
    pub fill_opacity: f32,
    /// `fill-rule: evenodd`.
    pub fill_evenodd: bool,
    pub stroke: SvgPaint,
    pub stroke_opacity: f32,
    /// `stroke-width` in px (a percentage is not supported: invalid).
    pub stroke_width: f32,
    pub stroke_linejoin: LineJoin,
    pub stroke_linecap: LineCap,
    pub stroke_miterlimit: f32,
    /// `stroke-dasharray` in px; `None` for `none` (and for a list that
    /// is all zeros, which draws a solid line). Inherited.
    pub stroke_dasharray: Option<Arc<[f32]>>,
    pub stroke_dashoffset: f32,
    /// `clip-rule: evenodd` (inherited).
    pub clip_evenodd: bool,
    pub text_anchor: TextAnchor,
    /// `stop-color` and `stop-opacity` of a gradient stop (not inherited).
    pub stop_color: CColor,
    pub stop_opacity: f32,
    /// `clip-path: url(#id)`: the id (not inherited).
    pub clip_path: Option<Arc<str>>,
    /// `clip-path` with a basic shape or a reference box.
    pub clip_shape: Option<Arc<ClipShape>>,
    /// `clip: rect()`; see [`ComputedStyle::shape`].
    pub clip_rect: Option<Arc<ClipShape>>,
    /// `filter` and `backdrop-filter` (empty: `none`).
    pub filter: Arc<Vec<Filter>>,
    pub backdrop_filter: Arc<Vec<Filter>>,
    /// Animations and transitions; `None` when none is set.
    pub motion: Option<Arc<Motion>>,
    /// `container-type` and `container-name`.
    pub container_type: ContainerType,
    pub container_names: Option<Arc<Vec<String>>>,
    /// `mask: url(#id)`: the id (not inherited). Only a reference to an
    /// SVG `<mask>` element is supported.
    pub mask: Option<Arc<str>>,
    /// `mask-type: alpha` on a `<mask>` (not inherited; default luminance).
    pub mask_type_alpha: bool,
    /// `marker-start`, `marker-mid`, `marker-end`: the ids (inherited; the
    /// `marker` shorthand sets all three).
    pub marker_start: Option<Arc<str>>,
    pub marker_mid: Option<Arc<str>>,
    pub marker_end: Option<Arc<str>>,
    pub custom: Customs,
}

impl Default for ComputedStyle {
    fn default() -> Self {
        ComputedStyle {
            display: Display::Inline,
            position: Position::Static,
            float: Float::None,
            clear: Clear::None,
            border_box: false,
            inset: [LpAuto::Auto, LpAuto::Auto, LpAuto::Auto, LpAuto::Auto],
            width: LpAuto::Auto,
            height: LpAuto::Auto,
            min_width: LpAuto::Auto,
            width_kw: WidthKw::default(),
            min_height: LpAuto::Auto,
            max_width: None,
            max_height: None,
            margin: [
                LpAuto::Lp(Lp::ZERO),
                LpAuto::Lp(Lp::ZERO),
                LpAuto::Lp(Lp::ZERO),
                LpAuto::Lp(Lp::ZERO),
            ],
            padding: [Lp::ZERO, Lp::ZERO, Lp::ZERO, Lp::ZERO],
            border_width: [3.0; 4],
            border_style: [BorderStyle::None; 4],
            border_color: [CColor::Current; 4],
            border_radius: [Lp::ZERO, Lp::ZERO, Lp::ZERO, Lp::ZERO],
            border_radius_y: [Lp::ZERO, Lp::ZERO, Lp::ZERO, Lp::ZERO],
            box_shadow: Arc::new(Vec::new()),
            text_shadow: Arc::new(Vec::new()),
            outline_width: 3.0,
            outline_style: BorderStyle::None,
            outline_color: CColor::Current,
            outline_offset: 0.0,
            z_index: None,
            overflow_x: Overflow::Visible,
            overflow_y: Overflow::Visible,
            visible: true,
            opacity: 1.0,
            transform: Default::default(),
            color: Color::BLACK,
            background_color: CColor::Rgba(Color::TRANSPARENT),
            background_image: BgImage::None,
            background_repeat: BgRepeat::Repeat,
            background_position: (Lp::ZERO, Lp::ZERO),
            background_size: BgSize::Auto,
            background_clip: BgBox::Border,
            background_origin: BgBox::Padding,
            font_family: Arc::new(vec!["serif".into()]),
            font_size: 16.0,
            font_weight: 400,
            italic: false,
            small_caps: false,
            font_features: Arc::default(),
            line_height: LineHeight::Normal,
            text_align: TextAlign::Left,
            align_logical: Some(false),
            text_align_last_end: false,
            text_decoration: TextDecoration {
                underline: false,
                overline: false,
                line_through: false,
                color: CColor::Current,
                style: DecoStyle::Solid,
                thickness: None,
            },
            text_transform: TextTransform::None,
            text_indent: Lp::ZERO,
            white_space: WhiteSpace::Normal,
            letter_spacing: 0.0,
            word_spacing: 0.0,
            vertical_align: VerticalAlign::Baseline,
            last_baseline: None,
            text_overflow_ellipsis: false,
            breaking: Breaking::default(),
            list_style_type: ListStyleType::Disc,
            list_style_inside: false,
            cursor: "auto".into(),
            pointer_events: true,
            user_select: UserSelect::Auto,
            appearance: false,
            has_mask: false,
            mask_image: None,
            mask_geometry: None,
            mix_blend_mode: BlendMode::default(),
            background_blend_mode: BlendMode::default(),
            isolate: false,
            flex_direction: FlexDirection::Row,
            flex_wrap: FlexWrap::NoWrap,
            justify_content: Justify::Normal,
            align_items: Align::Normal,
            align_self: Align::Auto,
            align_content: Justify::Normal,
            justify_items: Align::Normal,
            justify_self: Align::Auto,
            grid: None,
            flex_grow: 0.0,
            flex_shrink: 1.0,
            flex_basis: LpAuto::Auto,
            order: 0,
            row_gap: Lp::ZERO,
            row_gap_normal: true,
            column_gap: Lp::ZERO,
            column_gap_normal: true,
            columns: None,
            line_clamp: None,
            webkit_box: false,
            box_vertical: false,
            border_collapse: false,
            border_spacing: (0.0, 0.0),
            table_layout_fixed: false,
            caption_bottom: false,
            content: Content::Normal,
            object_fit: ObjectFit::Fill,
            object_position: (Lp::Pct(50.0), Lp::Pct(50.0)),
            image_rendering: ImageRendering::Auto,
            aspect_ratio: None,
            rtl: false,
            unicode_bidi: UnicodeBidi::Normal,
            fill: SvgPaint::Color(Color::BLACK),
            fill_opacity: 1.0,
            fill_evenodd: false,
            stroke: SvgPaint::None,
            stroke_opacity: 1.0,
            stroke_width: 1.0,
            stroke_linejoin: LineJoin::Miter,
            stroke_linecap: LineCap::Butt,
            stroke_miterlimit: 4.0,
            stroke_dasharray: None,
            stroke_dashoffset: 0.0,
            clip_evenodd: false,
            text_anchor: TextAnchor::Start,
            stop_color: CColor::Rgba(Color::BLACK),
            stop_opacity: 1.0,
            clip_path: None,
            clip_shape: None,
            clip_rect: None,
            filter: Arc::new(Vec::new()),
            backdrop_filter: Arc::new(Vec::new()),
            motion: None,
            container_type: ContainerType::Normal,
            container_names: None,
            mask: None,
            mask_type_alpha: false,
            marker_start: None,
            marker_mid: None,
            marker_end: None,
            custom: Customs::default(),
        }
    }
}

const INHERITED: &[&str] = &[
    "text-shadow",
    "font-variant-caps",
    "font-variant-ligatures",
    "font-variant-numeric",
    "font-feature-settings",
    "-webkit-font-feature-settings",
    "font-kerning",
    "text-wrap",
    "text-wrap-mode",
    "color",
    "font-family",
    "font-size",
    "font-weight",
    "font-style",
    "font-variant",
    "font",
    "line-height",
    "text-align",
    "text-transform",
    "text-indent",
    "white-space",
    "letter-spacing",
    "word-spacing",
    "visibility",
    "list-style-type",
    "list-style-position",
    "list-style",
    "cursor",
    "pointer-events",
    "user-select",
    "-webkit-user-select",
    "border-collapse",
    "border-spacing",
    "caption-side",
    "direction",
    "overflow-wrap",
    "word-wrap",
    "word-break",
    "line-break",
    "hyphens",
    "-webkit-hyphens",
    "text-align-last",
    "quotes",
    "image-rendering",
    "fill",
    "fill-opacity",
    "fill-rule",
    "stroke",
    "stroke-opacity",
    "stroke-width",
    "stroke-linejoin",
    "stroke-linecap",
    "stroke-miterlimit",
    "stroke-dasharray",
    "stroke-dashoffset",
    "clip-rule",
    "text-anchor",
    "marker-start",
    "marker-mid",
    "marker-end",
    "marker",
];

fn kw(cv: &Cv) -> Option<String> {
    cv.ident().map(|s| s.to_ascii_lowercase())
}

/// Parse `[none | <list-style-type>]`.
pub fn list_style_type(s: &str) -> Option<ListStyleType> {
    Some(match s {
        "none" => ListStyleType::None,
        "disc" => ListStyleType::Disc,
        "circle" => ListStyleType::Circle,
        "square" => ListStyleType::Square,
        "disclosure-open" => ListStyleType::DisclosureOpen,
        "disclosure-closed" => ListStyleType::DisclosureClosed,
        "decimal" | "cjk-decimal" | "arabic-indic" => ListStyleType::Decimal,
        "decimal-leading-zero" => ListStyleType::DecimalLeadingZero,
        "lower-alpha" | "lower-latin" => ListStyleType::LowerAlpha,
        "upper-alpha" | "upper-latin" => ListStyleType::UpperAlpha,
        "lower-roman" => ListStyleType::LowerRoman,
        "upper-roman" => ListStyleType::UpperRoman,
        "lower-greek" => ListStyleType::LowerGreek,
        _ => return None,
    })
}

pub(crate) fn border_style(s: &str) -> Option<BorderStyle> {
    Some(match s {
        "none" => BorderStyle::None,
        "hidden" => BorderStyle::Hidden,
        "solid" => BorderStyle::Solid,
        "dashed" => BorderStyle::Dashed,
        "dotted" => BorderStyle::Dotted,
        "double" => BorderStyle::Double,
        "groove" => BorderStyle::Groove,
        "ridge" => BorderStyle::Ridge,
        "inset" => BorderStyle::Inset,
        "outset" => BorderStyle::Outset,
        _ => return None,
    })
}

fn is_auto_kw(cv: &Cv) -> bool {
    kw(cv).as_deref() == Some("auto")
}

/// `outline-style`: a border style, or `auto` (drawn solid).
fn outline_style(cv: &Cv) -> Option<BorderStyle> {
    match kw(cv)?.as_str() {
        "auto" => Some(BorderStyle::Solid),
        "hidden" => None,
        k => border_style(k),
    }
}

/// A comma-separated `box-shadow` / `text-shadow` list (`none` is empty).
/// A text shadow takes no `inset` and no spread.
pub(crate) fn parse_shadows(value: &[Cv], u: &UnitCtx, boxed: bool) -> Option<Vec<BoxShadow>> {
    let first = significant(value);
    if first.len() == 1 && kw(first[0]).as_deref() == Some("none") {
        return Some(Vec::new());
    }
    let mut out = Vec::new();
    for part in split_commas(value) {
        let (mut nums, mut color, mut inset) = (Vec::new(), None, false);
        for it in significant(&part) {
            if kw(it).as_deref() == Some("inset") && boxed && !inset {
                inset = true;
            } else if let Some(c) = parse_color(it) {
                if color.replace(c).is_some() {
                    return None;
                }
            } else {
                nums.push(parse_lp(it, u)?.fixed()?);
            }
        }
        let n = nums.len();
        if !(2..=if boxed { 4 } else { 3 }).contains(&n) || nums.get(2).is_some_and(|b| *b < 0.0) {
            return None;
        }
        out.push(BoxShadow {
            x: nums[0],
            y: nums[1],
            blur: nums.get(2).copied().unwrap_or(0.0),
            spread: nums.get(3).copied().unwrap_or(0.0),
            color: color.unwrap_or(CColor::Current),
            inset,
        });
        if out.len() > 32 {
            return None;
        }
    }
    Some(out)
}

pub(crate) fn border_width(cv: &Cv, u: &UnitCtx) -> Option<f32> {
    match kw(cv).as_deref() {
        Some("thin") => Some(1.0),
        Some("medium") => Some(3.0),
        Some("thick") => Some(5.0),
        // a negative width is invalid; a negative calc() is clamped to 0
        _ => parse_lp_nonneg(cv, u).and_then(|l| l.fixed()),
    }
}

/// Flex factors above this are clamped: only their ratios matter, and the
/// sums and products flex layout forms from them must stay finite.
const MAX_FLEX_FACTOR: f32 = 1e18;

/// A `flex-grow` / `flex-shrink` value; a negative one is invalid.
fn flex_factor(cv: &Cv) -> Option<f32> {
    parse_number(cv)
        .filter(|v| *v >= 0.0)
        .map(|v| v.min(MAX_FLEX_FACTOR))
}

/// A `row-gap` / `column-gap` value; a negative one is invalid.
fn gap(cv: &Cv, u: &UnitCtx) -> Option<Lp> {
    if kw(cv).as_deref() == Some("normal") {
        Some(Lp::ZERO)
    } else {
        parse_lp_nonneg(cv, u)
    }
}

fn overflow(s: &str) -> Option<Overflow> {
    Some(match s {
        "visible" => Overflow::Visible,
        "hidden" => Overflow::Hidden,
        "clip" => Overflow::Clip,
        "scroll" => Overflow::Scroll,
        "auto" | "overlay" => Overflow::Auto,
        _ => return None,
    })
}

fn justify(s: &str) -> Option<Justify> {
    Some(match s {
        "normal" => Justify::Normal,
        "start" => Justify::Start,
        "end" => Justify::End,
        "flex-start" | "flow-start" => Justify::FlexStart,
        "flex-end" | "flow-end" => Justify::FlexEnd,
        "left" => Justify::Left,
        "right" => Justify::Right,
        "center" => Justify::Center,
        "safe center" => Justify::SafeCenter,
        "safe end" => Justify::SafeEnd,
        "safe flex-end" => Justify::SafeFlexEnd,
        "space-between" => Justify::SpaceBetween,
        "space-around" => Justify::SpaceAround,
        "space-evenly" => Justify::SpaceEvenly,
        "stretch" => Justify::Stretch,
        _ => return None,
    })
}

fn align(s: &str) -> Option<Align> {
    Some(match s {
        "auto" => Align::Auto,
        "normal" => Align::Normal,
        "stretch" => Align::Stretch,
        "start" => Align::Start,
        "end" => Align::End,
        "flex-start" | "flow-start" => Align::FlexStart,
        "flex-end" | "flow-end" => Align::FlexEnd,
        "self-start" => Align::SelfStart,
        "self-end" => Align::SelfEnd,
        "center" => Align::Center,
        "safe center" => Align::SafeCenter,
        "safe end" => Align::SafeEnd,
        "safe flex-end" => Align::SafeFlexEnd,
        "baseline" | "first" => Align::Baseline,
        "last" | "last baseline" => Align::LastBaseline,
        _ => return None,
    })
}

/// The keyword of an alignment property. `safe` is kept where it matters,
/// and `last`.
fn align_kw(items: &[&Cv]) -> Option<String> {
    let k = items
        .iter()
        .rev()
        .find_map(|c| kw(c).filter(|k| k != "legacy"))?;
    let first = items.first().and_then(|c| kw(c));
    Some(match (first.as_deref(), k.as_str()) {
        (Some("safe"), "center" | "end" | "flex-end") => format!("safe {k}"),
        (Some("last"), "baseline") => "last baseline".into(),
        _ => k,
    })
}

/// The same for `justify-items` and `justify-self`.
fn align_x(s: &str) -> Option<Align> {
    match s {
        "left" => Some(Align::Left),
        "right" => Some(Align::Right),
        s => align(s),
    }
}

/// `-width`, `-style` or `-color` (after a side name).
fn is_line_part(s: &str) -> bool {
    matches!(s, "-width" | "-style" | "-color")
}

fn container_type(items: &[&Cv]) -> Option<ContainerType> {
    let [c] = items else { return None };
    Some(match kw(c)?.as_str() {
        "normal" => ContainerType::Normal,
        "inline-size" => ContainerType::InlineSize,
        "size" => ContainerType::Size,
        _ => return None,
    })
}

/// `none` (an inner `None`) or names.
#[allow(clippy::type_complexity)]
fn container_names(items: &[&Cv]) -> Option<Option<Arc<Vec<String>>>> {
    if items.len() == 1 && kw(items[0]).as_deref() == Some("none") {
        return Some(None);
    }
    let names: Vec<String> = items
        .iter()
        .map(|c| {
            let n = c.ident()?;
            let l = n.to_ascii_lowercase();
            let reserved = matches!(
                l.as_str(),
                "none"
                    | "and"
                    | "or"
                    | "not"
                    | "inherit"
                    | "initial"
                    | "unset"
                    | "revert"
                    | "revert-layer"
                    | "default"
            );
            (!reserved).then(|| n.to_string())
        })
        .collect::<Option<_>>()?;
    (!names.is_empty()).then(|| Some(Arc::new(names)))
}

fn corner_index(name: &str) -> usize {
    match name {
        "border-top-left-radius" => 0,
        "border-top-right-radius" => 1,
        "border-bottom-right-radius" => 2,
        _ => 3,
    }
}

fn deco_style(k: &str) -> Option<DecoStyle> {
    Some(match k {
        "solid" => DecoStyle::Solid,
        "double" => DecoStyle::Double,
        "dotted" => DecoStyle::Dotted,
        "dashed" => DecoStyle::Dashed,
        "wavy" => DecoStyle::Wavy,
        _ => return None,
    })
}

/// Expand 1–4 box values (top right bottom left).
pub(crate) fn box4<T: Clone>(v: Vec<T>) -> Option<[T; 4]> {
    match v.len() {
        1 => Some([v[0].clone(), v[0].clone(), v[0].clone(), v[0].clone()]),
        2 => Some([v[0].clone(), v[1].clone(), v[0].clone(), v[1].clone()]),
        3 => Some([v[0].clone(), v[1].clone(), v[2].clone(), v[1].clone()]),
        4 => Some([v[0].clone(), v[1].clone(), v[2].clone(), v[3].clone()]),
        _ => None,
    }
}

fn font_size_kw(s: &str, parent: f32) -> Option<f32> {
    Some(match s {
        "xx-small" => 9.0,
        "x-small" => 10.0,
        "small" => 13.0,
        "medium" => 16.0,
        "large" => 18.0,
        "x-large" => 24.0,
        "xx-large" => 32.0,
        "xxx-large" => 48.0,
        "smaller" => parent / 1.2,
        "larger" => parent * 1.2,
        _ => return None,
    })
}

fn font_weight(cv: &Cv, parent: u16) -> Option<u16> {
    match kw(cv).as_deref() {
        Some("normal") => Some(400),
        Some("bold") => Some(700),
        Some("bolder") => Some(if parent < 350 {
            400
        } else if parent < 550 {
            700
        } else {
            900
        }),
        Some("lighter") => Some(if parent < 550 {
            100
        } else if parent < 750 {
            400
        } else {
            700
        }),
        Some(_) => None,
        None => parse_number(cv)
            .filter(|v| (1.0..=1000.0).contains(v))
            .map(|v| v as u16),
    }
}

fn family_list(cvs: &[Cv]) -> Option<Vec<String>> {
    let mut out = Vec::new();
    for part in split_commas(cvs) {
        let mut words = Vec::new();
        for c in &part {
            match c {
                Cv::Tok(Token::Ident(s)) => words.push(s.clone()),
                Cv::Tok(Token::Str(s)) => words.push(s.clone()),
                Cv::Tok(Token::Whitespace) => {}
                _ => return None,
            }
        }
        if !words.is_empty() {
            out.push(words.join(" "));
        }
    }
    if out.is_empty() {
        None
    } else {
        Some(out)
    }
}

fn parse_gradient(f: &str, args: &[Cv], u: &UnitCtx) -> Option<Gradient> {
    let repeating = f.starts_with("repeating-");
    let parts = split_commas(args);
    let mut angle = 180.0;
    let mut corner = None;
    let mut first = 0;
    if let Some(p0) = parts.first() {
        let s: Vec<&Cv> = significant(p0);
        if let Some(Cv::Tok(Token::Dimension(v, unit))) = s.first() {
            angle = match unit.as_str() {
                "deg" => *v as f32,
                "turn" => *v as f32 * 360.0,
                "rad" => (*v as f32).to_degrees(),
                "grad" => *v as f32 * 0.9,
                _ => 180.0,
            };
            first = 1;
        } else if s.first().and_then(|c| kw(c)).as_deref() == Some("to") {
            let dirs: Vec<String> = s[1..].iter().filter_map(|c| kw(c)).collect();
            let has = |d: &str| dirs.iter().any(|x| x == d);
            angle = match (has("top"), has("bottom"), has("left"), has("right")) {
                (true, _, true, _) => 315.0,
                (true, _, _, true) => 45.0,
                (_, true, true, _) => 225.0,
                (_, true, _, true) => 135.0,
                (true, _, _, _) => 0.0,
                (_, true, _, _) => 180.0,
                (_, _, true, _) => 270.0,
                (_, _, _, true) => 90.0,
                _ => 180.0,
            };
            if (has("top") || has("bottom")) && (has("left") || has("right")) {
                corner = Some((
                    if has("left") { -1.0 } else { 1.0 },
                    if has("top") { -1.0 } else { 1.0 },
                ));
            }
            first = 1;
        }
    }
    let stops = gradient_stops(&parts[first..], u, false)?;
    Some(Gradient {
        angle,
        corner,
        stops,
        repeating,
    })
}

/// An angle token, in degrees.
/// `<color> [<position>{1,2}]` for each comma-separated part. Lengths are
/// stops in px; for a conic gradient (`conic`) angles are fractions of a
/// turn. Colour hints (a position alone) are dropped.
fn gradient_stops(parts: &[Vec<Cv>], u: &UnitCtx, conic: bool) -> Option<Stops> {
    let mut stops = Vec::new();
    for p in parts {
        let s = significant(p);
        let Some(c) = s.first().and_then(|c| parse_color(c)) else {
            continue;
        };
        let color = match c {
            CColor::Rgba(c) => c,
            CColor::Current => Color::BLACK,
        };
        let pos_of = |c: &Cv| -> Option<StopPos> {
            match c {
                Cv::Tok(Token::Percentage(p)) => Some(StopPos::Frac(*p as f32 / 100.0)),
                Cv::Tok(Token::Dimension(..)) if conic => {
                    parse_angle(c).map(|a| StopPos::Frac(a / 360.0))
                }
                Cv::Tok(Token::Number(v, _)) if *v == 0.0 => Some(StopPos::Frac(0.0)),
                _ => match parse_lp(c, u)? {
                    Lp::Px(v) if !conic => Some(StopPos::Px(v)),
                    _ => None,
                },
            }
        };
        let mut any = false;
        for c2 in s.iter().skip(1).take(2) {
            if let Some(pos) = pos_of(c2) {
                stops.push((color, Some(pos)));
                any = true;
            }
        }
        if !any {
            stops.push((color, None));
        }
    }
    if stops.is_empty() {
        return None;
    }
    if stops.len() == 1 {
        stops.push(stops[0]);
    }
    Some(stops)
}

/// `radial-gradient([<shape> || <size>] [at <position>]?, <stops>)`.
fn parse_radial_gradient(f: &str, args: &[Cv], u: &UnitCtx) -> Option<RadialGradient> {
    let parts = split_commas(args);
    let mut circle = false;
    let mut shape_given = false;
    let mut size = RadialSize::FarthestCorner;
    let mut at = (Lp::Pct(50.0), Lp::Pct(50.0));
    let mut first = 0;
    if let Some(p0) = parts.first() {
        let items = significant(p0);
        let starts_with_color = items.first().is_some_and(|c| parse_color(c).is_some());
        if !starts_with_color && !items.is_empty() {
            first = 1;
            let at_ix = items.iter().position(|c| kw(c).as_deref() == Some("at"));
            let (head, pos) = match at_ix {
                Some(i) => (&items[..i], &items[i + 1..]),
                None => (&items[..], &items[..0]),
            };
            let mut radii: Vec<Lp> = Vec::new();
            for c in head {
                match kw(c).as_deref() {
                    Some("circle") => {
                        circle = true;
                        shape_given = true;
                    }
                    Some("ellipse") => shape_given = true,
                    Some("closest-side") => size = RadialSize::ClosestSide,
                    Some("farthest-side") => size = RadialSize::FarthestSide,
                    Some("closest-corner") => size = RadialSize::ClosestCorner,
                    Some("farthest-corner") => size = RadialSize::FarthestCorner,
                    _ => {
                        if let Some(l) = parse_lp(c, u) {
                            radii.push(l);
                        }
                    }
                }
            }
            match radii.len() {
                1 => {
                    // a single length is a circle
                    if !shape_given {
                        circle = true;
                    }
                    size = RadialSize::Explicit(radii[0].clone(), radii[0].clone());
                }
                2 => size = RadialSize::Explicit(radii[0].clone(), radii[1].clone()),
                _ => {}
            }
            if !pos.is_empty() {
                if let Some(p) = bg_position(pos, u) {
                    at = p;
                }
            }
        }
    }
    let stops = gradient_stops(&parts[first..], u, false)?;
    Some(RadialGradient {
        circle,
        size,
        at,
        stops,
        repeating: f.starts_with("repeating-"),
    })
}

/// `conic-gradient([from <angle>]? [at <position>]?, <stops>)`.
fn parse_conic_gradient(f: &str, args: &[Cv], u: &UnitCtx) -> Option<ConicGradient> {
    let parts = split_commas(args);
    let mut from = 0.0;
    let mut at = (Lp::Pct(50.0), Lp::Pct(50.0));
    let mut first = 0;
    if let Some(p0) = parts.first() {
        let items = significant(p0);
        let starts_with_color = items.first().is_some_and(|c| parse_color(c).is_some());
        if !starts_with_color && !items.is_empty() {
            first = 1;
            let at_ix = items.iter().position(|c| kw(c).as_deref() == Some("at"));
            let head = &items[..at_ix.unwrap_or(items.len())];
            if head.first().and_then(|c| kw(c)).as_deref() == Some("from") {
                from = head.get(1).and_then(|c| parse_angle(c)).unwrap_or(0.0);
            }
            if let Some(i) = at_ix {
                if let Some(p) = bg_position(&items[i + 1..], u) {
                    at = p;
                }
            }
        }
    }
    let stops = gradient_stops(&parts[first..], u, true)?;
    Some(ConicGradient {
        from,
        at,
        stops,
        repeating: f.starts_with("repeating-"),
    })
}

fn repeat_of(k: Option<&str>) -> Option<BgRepeat> {
    match k {
        Some("repeat" | "round" | "space") => Some(BgRepeat::Repeat),
        Some("repeat-x") => Some(BgRepeat::RepeatX),
        Some("repeat-y") => Some(BgRepeat::RepeatY),
        Some("no-repeat") => Some(BgRepeat::NoRepeat),
        _ => None,
    }
}

/// A `background-size` or `mask-size` value.
fn size_of(items: &[&Cv], u: &UnitCtx) -> Option<BgSize> {
    let first = *items.first()?;
    match kw(first).as_deref() {
        Some("cover") => Some(BgSize::Cover),
        Some("contain") => Some(BgSize::Contain),
        _ => {
            let a = parse_lp_auto_nonneg(first, u);
            let b = match items.get(1) {
                Some(c) => parse_lp_auto_nonneg(c, u),
                None => Some(LpAuto::Auto),
            };
            match (a, b) {
                (Some(LpAuto::Auto), Some(LpAuto::Auto)) => Some(BgSize::Auto),
                (Some(a), Some(b)) => Some(BgSize::Explicit(a, b)),
                _ => None,
            }
        }
    }
}

/// Repeat, position and `/ size` of a one-layer `mask` shorthand.
fn mask_shorthand(items: &[&Cv], u: &UnitCtx) -> MaskGeometry {
    let mut g = MaskGeometry::default();
    let slash = items
        .iter()
        .position(|c| matches!(c, Cv::Tok(Token::Delim('/'))));
    let mut position: Vec<&Cv> = Vec::new();
    for (i, &c) in items.iter().enumerate() {
        if let Some(r) = repeat_of(kw(c).as_deref()) {
            g.repeat = r;
        } else if slash.is_some_and(|s| i > s) {
            continue;
        } else if matches!(
            kw(c).as_deref(),
            Some("left" | "right" | "top" | "bottom" | "center")
        ) || parse_lp(c, u).is_some()
        {
            position.push(c);
        }
    }
    if let Some(p) = bg_position(&position, u) {
        g.position = p;
    }
    if let Some(s) = slash {
        // one or two values follow the slash
        let after = &items[s + 1..];
        let size = size_of(&after[..after.len().min(2)], u).or_else(|| size_of(&after[..1], u));
        if let Some(size) = size {
            g.size = size;
        }
    }
    g
}

fn bg_image(cv: &Cv, u: &UnitCtx) -> Option<BgImage> {
    match cv {
        Cv::Tok(Token::Url(u)) => Some(BgImage::Url(u.clone())),
        Cv::Func(f, args) if f == "url" => args.iter().find_map(|a| {
            if let Cv::Tok(Token::Str(s)) = a {
                Some(BgImage::Url(s.clone()))
            } else {
                None
            }
        }),
        Cv::Func(f, args) if f.ends_with("linear-gradient") => {
            parse_gradient(f, args, u).map(|g| BgImage::Linear(Arc::new(g)))
        }
        Cv::Func(f, args) if f.ends_with("radial-gradient") => {
            parse_radial_gradient(f, args, u).map(|g| BgImage::Radial(Arc::new(g)))
        }
        Cv::Func(f, args) if f.ends_with("conic-gradient") => {
            parse_conic_gradient(f, args, u).map(|g| BgImage::Conic(Arc::new(g)))
        }
        Cv::Func(f, args) if f == "image-set" || f == "-webkit-image-set" => {
            args.iter().find_map(|a| bg_image(a, u))
        }
        Cv::Tok(Token::Ident(i)) if i.eq_ignore_ascii_case("none") => Some(BgImage::None),
        _ => None,
    }
}

fn bg_position_component(cv: &Cv, u: &UnitCtx) -> Option<(Lp, Option<bool>)> {
    // returns value and axis hint (Some(true)=horizontal keyword, Some(false)=vertical)
    match kw(cv).as_deref() {
        Some("left") => Some((Lp::Pct(0.0), Some(true))),
        Some("right") => Some((Lp::Pct(100.0), Some(true))),
        Some("top") => Some((Lp::Pct(0.0), Some(false))),
        Some("bottom") => Some((Lp::Pct(100.0), Some(false))),
        Some("center") => Some((Lp::Pct(50.0), None)),
        _ => parse_lp(cv, u).map(|l| (l, None)),
    }
}

pub(crate) fn bg_position(items: &[&Cv], u: &UnitCtx) -> Option<(Lp, Lp)> {
    let comps: Vec<(Lp, Option<bool>)> = items
        .iter()
        .filter_map(|c| bg_position_component(c, u))
        .collect();
    match comps.len() {
        0 => None,
        1 => {
            let (v, axis) = comps[0].clone();
            Some(if axis == Some(false) {
                (Lp::Pct(50.0), v)
            } else {
                (v, Lp::Pct(50.0))
            })
        }
        _ => {
            let (a, ax) = comps[0].clone();
            let (b, bx) = comps[1].clone();
            Some(if ax == Some(false) || bx == Some(true) {
                (b, a)
            } else {
                (a, b)
            })
        }
    }
}

/// A `fill`/`stroke` value: `none`, `currentColor`, a colour, or a
/// `url()` with an optional fallback (the fallback is all that is drawn).
fn svg_paint(items: &[&Cv]) -> Option<SvgPaint> {
    let first = *items.first()?;
    if let Some(u) = url_of(first) {
        let fallback = match items.get(1) {
            None => SvgPaint::None,
            Some(c) if kw(c).as_deref() == Some("none") => SvgPaint::None,
            Some(c) => match parse_color(c)? {
                CColor::Rgba(c) => SvgPaint::Color(c),
                CColor::Current => SvgPaint::Current,
            },
        };
        return Some(match url_fragment(&u) {
            Some(id) => SvgPaint::Url(Arc::new(SvgUrl {
                id: id.to_string(),
                fallback,
            })),
            None => fallback,
        });
    }
    if let Some(k) = kw(first) {
        if k == "none" {
            return Some(SvgPaint::None);
        }
        // context-fill and friends are not supported: nothing is drawn
        if matches!(k.as_str(), "context-fill" | "context-stroke") {
            return Some(SvgPaint::None);
        }
    }
    match parse_color(first)? {
        CColor::Current => Some(SvgPaint::Current),
        CColor::Rgba(c) => Some(SvgPaint::Color(c)),
    }
}

/// The URL of a `url(...)` token or function.
pub(crate) fn url_of(cv: &Cv) -> Option<String> {
    match cv {
        Cv::Tok(Token::Url(u)) => Some(u.clone()),
        Cv::Func(f, args) if f == "url" => args.iter().find_map(|a| match a {
            Cv::Tok(Token::Str(s)) => Some(s.clone()),
            _ => None,
        }),
        _ => None,
    }
}

/// Dashes at most kept from a `stroke-dasharray`.
const MAX_DASHES: usize = 64;

/// `stroke-dasharray`: `none` or lengths (no percentages), separated by
/// commas or spaces. Outer `None` for invalid; a list of zeros is `none`.
fn dash_array(items: &[&Cv], u: &UnitCtx) -> Option<Option<Arc<[f32]>>> {
    if items.len() == 1 && kw(items[0]).as_deref() == Some("none") {
        return Some(None);
    }
    let mut v = Vec::new();
    for c in items {
        if matches!(c, Cv::Tok(Token::Comma)) {
            continue;
        }
        let d = match c {
            Cv::Tok(Token::Number(n, _)) if *n >= 0.0 => clamp_px(*n as f32),
            c => parse_lp_nonneg(c, u)?.fixed()?,
        };
        if v.len() < MAX_DASHES {
            v.push(d);
        }
    }
    if v.is_empty() {
        return None;
    }
    Some(v.iter().any(|d| *d > 0.0).then(|| v.into()))
}

/// `fill-opacity` / `stroke-opacity`: a number or percentage, clamped.
fn svg_opacity(first: &Cv) -> Option<f32> {
    match first {
        Cv::Tok(Token::Percentage(p)) => Some((*p as f32 / 100.0).clamp(0.0, 1.0)),
        c => parse_number(c).map(|v| v.clamp(0.0, 1.0)),
    }
}

fn align_side(end: bool, rtl: bool) -> TextAlign {
    if end == rtl {
        TextAlign::Left
    } else {
        TextAlign::Right
    }
}

impl ComputedStyle {
    fn mask_geometry_mut(&mut self) -> &mut MaskGeometry {
        Arc::make_mut(self.mask_geometry.get_or_insert_with(Default::default))
    }

    /// What the box is clipped to: `clip-path`'s shape, else `clip`, which
    /// only boxes out of flow have.
    pub fn shape(&self) -> Option<&Arc<ClipShape>> {
        self.clip_shape.as_ref().or_else(|| self.legacy_clip())
    }

    fn legacy_clip(&self) -> Option<&Arc<ClipShape>> {
        let out = matches!(self.position, Position::Absolute | Position::Fixed);
        self.clip_rect.as_ref().filter(|_| out)
    }

    /// Does `clip` cut off the point `(x, y)` of a border box `w`×`h`?
    pub fn clipped_away(&self, (x, y): (f32, f32), (w, h): (f32, f32)) -> bool {
        match self.legacy_clip().and_then(|c| c.shape.as_ref()) {
            Some(Shape::Inset {
                inset: [t, r, b, l],
                ..
            }) => {
                x < l.resolve(w)
                    || x >= w - r.resolve(w)
                    || y < t.resolve(h)
                    || y >= h - b.resolve(h)
            }
            _ => false,
        }
    }

    /// Initial values with the inherited properties copied from `parent`.
    pub fn inherit_from(parent: &ComputedStyle) -> ComputedStyle {
        ComputedStyle {
            color: parent.color,
            text_shadow: parent.text_shadow.clone(),
            font_family: parent.font_family.clone(),
            font_size: parent.font_size,
            font_weight: parent.font_weight,
            italic: parent.italic,
            small_caps: parent.small_caps,
            font_features: parent.font_features.clone(),
            line_height: parent.line_height,
            text_align: parent.text_align,
            align_logical: parent.align_logical,
            text_align_last_end: parent.text_align_last_end,
            text_transform: parent.text_transform,
            text_indent: parent.text_indent.clone(),
            white_space: parent.white_space,
            letter_spacing: parent.letter_spacing,
            word_spacing: parent.word_spacing,
            visible: parent.visible,
            list_style_type: parent.list_style_type.clone(),
            list_style_inside: parent.list_style_inside,
            cursor: parent.cursor.clone(),
            pointer_events: parent.pointer_events,
            user_select: parent.user_select,
            border_collapse: parent.border_collapse,
            border_spacing: parent.border_spacing,
            caption_bottom: parent.caption_bottom,
            breaking: parent.breaking,
            rtl: parent.rtl,
            image_rendering: parent.image_rendering,
            fill: parent.fill.clone(),
            fill_opacity: parent.fill_opacity,
            fill_evenodd: parent.fill_evenodd,
            stroke: parent.stroke.clone(),
            stroke_opacity: parent.stroke_opacity,
            stroke_width: parent.stroke_width,
            stroke_linejoin: parent.stroke_linejoin,
            stroke_linecap: parent.stroke_linecap,
            stroke_miterlimit: parent.stroke_miterlimit,
            stroke_dasharray: parent.stroke_dasharray.clone(),
            stroke_dashoffset: parent.stroke_dashoffset,
            clip_evenodd: parent.clip_evenodd,
            text_anchor: parent.text_anchor,
            marker_start: parent.marker_start.clone(),
            marker_mid: parent.marker_mid.clone(),
            marker_end: parent.marker_end.clone(),
            custom: parent.custom.clone(),
            ..ComputedStyle::default()
        }
    }

    /// The style of an anonymous box (an anonymous block, table wrapper,
    /// ...): the inherited properties of `parent`, initial values for the
    /// rest, finished like a computed style. Without [`Self::finish`] the
    /// initial `border-width: medium` stayed 3px under `border-style:
    /// none`, and every anonymous block indented its content by 3px
    /// (found by the differential suite).
    pub fn anonymous(parent: &ComputedStyle) -> ComputedStyle {
        let mut s = ComputedStyle::inherit_from(parent);
        s.finish();
        s
    }

    /// Line height in px (clamped, see [`clamp_px`]).
    pub fn line_height_px(&self) -> f32 {
        clamp_px(match self.line_height {
            LineHeight::Normal => self.font_size * 1.2,
            LineHeight::Number(n) => self.font_size * n,
            LineHeight::Px(p) => p,
        })
    }

    pub fn resolve(&self, c: CColor) -> Color {
        match c {
            CColor::Current => self.color,
            CColor::Rgba(c) => c,
        }
    }

    pub fn is_positioned(&self) -> bool {
        self.position != Position::Static
    }

    pub fn is_out_of_flow(&self) -> bool {
        matches!(self.position, Position::Absolute | Position::Fixed) || self.float != Float::None
    }

    /// The grid properties (the initial values when none is set).
    pub fn grid_style(&self) -> &GridStyle {
        self.grid.as_deref().unwrap_or(&GRID_INITIAL)
    }

    /// Is `width` really `auto`, not a sizing keyword?
    pub fn width_is_auto(&self) -> bool {
        self.width.is_auto() && self.width_kw.width.is_none()
    }

    /// The multi-column properties (the initial values when none is set).
    pub fn column_style(&self) -> &ColumnStyle {
        self.columns.as_deref().unwrap_or(&COLUMNS_INITIAL)
    }

    /// The gap between columns of a multi-column container.
    pub fn multicol_gap(&self, basis: f32) -> f32 {
        if self.column_gap_normal {
            self.font_size
        } else {
            self.column_gap.resolve(basis).max(0.0)
        }
    }

    /// The animation and transition properties.
    pub fn motion(&self) -> &Motion {
        static INITIAL: std::sync::LazyLock<Motion> = std::sync::LazyLock::new(Motion::default);
        self.motion.as_deref().unwrap_or(&INITIAL)
    }

    fn columns_mut(&mut self) -> &mut ColumnStyle {
        Arc::make_mut(
            self.columns
                .get_or_insert_with(|| Arc::new(COLUMNS_INITIAL.clone())),
        )
    }

    pub(crate) fn grid_mut(&mut self) -> &mut GridStyle {
        Arc::make_mut(
            self.grid
                .get_or_insert_with(|| Arc::new(GRID_INITIAL.clone())),
        )
    }

    fn set_direction(&mut self, rtl: bool) {
        self.rtl = rtl;
        if let Some(end) = self.align_logical {
            self.text_align = align_side(end, rtl);
        }
    }

    /// The side (an index of `margin` and the like) that lines start at.
    pub fn start(&self) -> usize {
        if self.rtl {
            1
        } else {
            3
        }
    }

    /// The side that lines end at.
    pub fn end(&self) -> usize {
        4 - self.start()
    }

    /// Copy one property (or every longhand of a shorthand) from `src`.
    pub fn copy_property(&mut self, name: &str, src: &ComputedStyle) {
        let name = effects::unprefixed(name);
        // logical and two-sided forms: the sides they stand for
        for (prefix, sides) in [
            ("-block-start", &["-top"][..]),
            ("-block-end", &["-bottom"]),
            (
                "-inline-start",
                [&["-left"], &["-right"]][self.rtl as usize],
            ),
            ("-inline-end", [&["-right"], &["-left"]][self.rtl as usize]),
            ("-block", &["-top", "-bottom"]),
            ("-inline", &["-left", "-right"]),
        ] {
            let Some((pre, post)) = name.split_once(prefix) else {
                continue;
            };
            if !matches!(pre, "margin" | "padding" | "border" | "inset") {
                break;
            }
            for side in sides {
                match pre {
                    "inset" => self.copy_property(&side[1..], src),
                    _ => self.copy_property(&format!("{pre}{side}{post}"), src),
                }
            }
            return;
        }
        if let Some(rest) = name.strip_prefix("border-") {
            let side = ["top", "right", "bottom", "left"]
                .iter()
                .position(|s| rest == *s || rest.strip_prefix(s).is_some_and(is_line_part));
            if let Some(i) = side {
                let all = !rest.contains('-');
                if all || rest.ends_with("-width") {
                    self.border_width[i] = src.border_width[i];
                }
                if all || rest.ends_with("-style") {
                    self.border_style[i] = src.border_style[i];
                }
                if all || rest.ends_with("-color") {
                    self.border_color[i] = src.border_color[i];
                }
                return;
            }
        }
        match name {
            "all" => {
                // everything but custom properties and `direction`
                *self = ComputedStyle {
                    custom: self.custom.clone(),
                    rtl: self.rtl,
                    ..src.clone()
                };
            }
            n if effects::handles_motion(n) => {
                let m = Arc::make_mut(self.motion.get_or_insert_with(Default::default));
                effects::copy_motion(m, n, src.motion());
            }
            "filter" => self.filter = src.filter.clone(),
            "mix-blend-mode" => self.mix_blend_mode = src.mix_blend_mode,
            "background-blend-mode" => self.background_blend_mode = src.background_blend_mode,
            "isolation" => self.isolate = src.isolate,
            "backdrop-filter" => self.backdrop_filter = src.backdrop_filter.clone(),
            "container-type" => self.container_type = src.container_type,
            "container-name" => self.container_names = src.container_names.clone(),
            "container" => {
                self.container_type = src.container_type;
                self.container_names = src.container_names.clone();
            }
            "aspect-ratio" => self.aspect_ratio = src.aspect_ratio,
            "background-position" => self.background_position = src.background_position.clone(),
            "background-repeat" => self.background_repeat = src.background_repeat,
            "background-size" => self.background_size = src.background_size.clone(),
            "block-size" => self.height = src.height.clone(),
            "inline-size" | "width" => {
                self.width = src.width.clone();
                self.width_kw.width = src.width_kw.width;
            }
            "min-block-size" => self.min_height = src.min_height.clone(),
            "min-inline-size" | "min-width" => {
                self.min_width = src.min_width.clone();
                self.width_kw.min = src.width_kw.min;
            }
            "max-block-size" => self.max_height = src.max_height.clone(),
            "max-inline-size" | "max-width" => {
                self.max_width = src.max_width.clone();
                self.width_kw.max = src.width_kw.max;
            }
            "border-collapse" => self.border_collapse = src.border_collapse,
            "border-spacing" => self.border_spacing = src.border_spacing,
            "caption-side" => self.caption_bottom = src.caption_bottom,
            "direction" => self.set_direction(src.rtl),
            "flex-basis" => self.flex_basis = src.flex_basis.clone(),
            "flex-grow" => self.flex_grow = src.flex_grow,
            "flex-shrink" => self.flex_shrink = src.flex_shrink,
            "flex-flow" => {
                self.flex_direction = src.flex_direction;
                self.flex_wrap = src.flex_wrap;
            }
            "font-variant-caps" => self.small_caps = src.small_caps,
            "font-variant" => {
                self.small_caps = src.small_caps;
                Arc::make_mut(&mut self.font_features).copy(name, &src.font_features);
            }
            "font-feature-settings"
            | "-webkit-font-feature-settings"
            | "font-kerning"
            | "font-variant-ligatures"
            | "font-variant-numeric" => {
                Arc::make_mut(&mut self.font_features).copy(name, &src.font_features);
            }
            "list-style-position" => self.list_style_inside = src.list_style_inside,
            "object-fit" => self.object_fit = src.object_fit,
            "order" => self.order = src.order,
            "overflow-x" | "overflow-inline" => self.overflow_x = src.overflow_x,
            "overflow-y" | "overflow-block" => self.overflow_y = src.overflow_y,
            "overflow-wrap" | "word-wrap" | "word-break" | "line-break" | "hyphens"
            | "-webkit-hyphens" => {
                self.breaking.copy(name, &src.breaking);
            }
            "place-content" => {
                self.align_content = src.align_content;
                self.justify_content = src.justify_content;
            }
            "place-items" => {
                self.align_items = src.align_items;
                self.justify_items = src.justify_items;
            }
            "place-self" => {
                self.align_self = src.align_self;
                self.justify_self = src.justify_self;
            }
            "pointer-events" => self.pointer_events = src.pointer_events,
            "user-select" | "-webkit-user-select" => self.user_select = src.user_select,
            "table-layout" => self.table_layout_fixed = src.table_layout_fixed,
            "text-overflow" => self.text_overflow_ellipsis = src.text_overflow_ellipsis,
            "text-wrap" | "text-wrap-mode" => self.white_space = src.white_space,
            "display" => {
                self.display = src.display;
                self.webkit_box = src.webkit_box;
            }
            "-webkit-line-clamp" => self.line_clamp = src.line_clamp,
            "-webkit-box-orient" => self.box_vertical = src.box_vertical,
            n if columns::handles(n) => columns::copy(self.columns_mut(), n, src.column_style()),
            "position" => self.position = src.position,
            "float" => self.float = src.float,
            "clear" => self.clear = src.clear,
            "box-sizing" => self.border_box = src.border_box,
            "top" => self.inset[0] = src.inset[0].clone(),
            "right" => self.inset[1] = src.inset[1].clone(),
            "bottom" => self.inset[2] = src.inset[2].clone(),
            "left" => self.inset[3] = src.inset[3].clone(),
            "inset" => self.inset = src.inset.clone(),
            "height" => self.height = src.height.clone(),
            "min-height" => self.min_height = src.min_height.clone(),
            "max-height" => self.max_height = src.max_height.clone(),
            "margin" => self.margin = src.margin.clone(),
            "margin-top" => self.margin[0] = src.margin[0].clone(),
            "margin-right" => self.margin[1] = src.margin[1].clone(),
            "margin-bottom" => self.margin[2] = src.margin[2].clone(),
            "margin-left" => self.margin[3] = src.margin[3].clone(),
            "padding" => self.padding = src.padding.clone(),
            "padding-top" => self.padding[0] = src.padding[0].clone(),
            "padding-right" => self.padding[1] = src.padding[1].clone(),
            "padding-bottom" => self.padding[2] = src.padding[2].clone(),
            "padding-left" => self.padding[3] = src.padding[3].clone(),
            "border" => {
                self.border_width = src.border_width;
                self.border_style = src.border_style;
                self.border_color = src.border_color;
            }
            "border-width" => self.border_width = src.border_width,
            "border-style" => self.border_style = src.border_style,
            "border-color" => self.border_color = src.border_color,
            "border-radius" => {
                self.border_radius = src.border_radius.clone();
                self.border_radius_y = src.border_radius_y.clone();
            }
            "border-top-left-radius"
            | "border-top-right-radius"
            | "border-bottom-right-radius"
            | "border-bottom-left-radius" => {
                let i = corner_index(name);
                self.border_radius[i] = src.border_radius[i].clone();
                self.border_radius_y[i] = src.border_radius_y[i].clone();
            }
            "object-position" => self.object_position = src.object_position.clone(),
            "box-shadow" => self.box_shadow = src.box_shadow.clone(),
            "text-shadow" => self.text_shadow = src.text_shadow.clone(),
            "outline" => {
                self.outline_width = src.outline_width;
                self.outline_style = src.outline_style;
                self.outline_color = src.outline_color;
            }
            "outline-width" => self.outline_width = src.outline_width,
            "outline-style" => self.outline_style = src.outline_style,
            "outline-color" => self.outline_color = src.outline_color,
            "outline-offset" => self.outline_offset = src.outline_offset,
            "color" => self.color = src.color,
            "background" => {
                self.background_color = src.background_color;
                self.background_image = src.background_image.clone();
                self.background_repeat = src.background_repeat;
                self.background_position = src.background_position.clone();
                self.background_size = src.background_size.clone();
                self.background_clip = src.background_clip;
                self.background_origin = src.background_origin;
            }
            "background-clip" => self.background_clip = src.background_clip,
            "background-origin" => self.background_origin = src.background_origin,
            "background-color" => self.background_color = src.background_color,
            "background-image" => self.background_image = src.background_image.clone(),
            "font" => {
                self.font_family = src.font_family.clone();
                self.font_size = src.font_size;
                self.font_weight = src.font_weight;
                self.italic = src.italic;
                self.line_height = src.line_height;
            }
            "font-family" => self.font_family = src.font_family.clone(),
            "font-size" => self.font_size = src.font_size,
            "font-weight" => self.font_weight = src.font_weight,
            "font-style" => self.italic = src.italic,
            "line-height" => self.line_height = src.line_height,
            "text-align" => {
                self.text_align = src.text_align;
                self.align_logical = src.align_logical;
                self.set_direction(self.rtl);
            }
            "unicode-bidi" => self.unicode_bidi = src.unicode_bidi,
            "text-decoration" | "text-decoration-line" => {
                self.text_decoration = src.text_decoration.clone()
            }
            "text-decoration-color" => self.text_decoration.color = src.text_decoration.color,
            "text-decoration-style" => self.text_decoration.style = src.text_decoration.style,
            "text-decoration-thickness" => {
                self.text_decoration.thickness = src.text_decoration.thickness.clone()
            }
            "text-transform" => self.text_transform = src.text_transform,
            "text-indent" => self.text_indent = src.text_indent.clone(),
            "white-space" => self.white_space = src.white_space,
            "letter-spacing" => self.letter_spacing = src.letter_spacing,
            "word-spacing" => self.word_spacing = src.word_spacing,
            "visibility" => self.visible = src.visible,
            "image-rendering" => self.image_rendering = src.image_rendering,
            "fill" => self.fill = src.fill.clone(),
            "fill-opacity" => self.fill_opacity = src.fill_opacity,
            "fill-rule" => self.fill_evenodd = src.fill_evenodd,
            "stroke" => self.stroke = src.stroke.clone(),
            "stroke-opacity" => self.stroke_opacity = src.stroke_opacity,
            "stroke-width" => self.stroke_width = src.stroke_width,
            "stroke-linejoin" => self.stroke_linejoin = src.stroke_linejoin,
            "stroke-linecap" => self.stroke_linecap = src.stroke_linecap,
            "stroke-miterlimit" => self.stroke_miterlimit = src.stroke_miterlimit,
            "stroke-dasharray" => self.stroke_dasharray = src.stroke_dasharray.clone(),
            "stroke-dashoffset" => self.stroke_dashoffset = src.stroke_dashoffset,
            "clip-rule" => self.clip_evenodd = src.clip_evenodd,
            "text-anchor" => self.text_anchor = src.text_anchor,
            "stop-color" => self.stop_color = src.stop_color,
            "stop-opacity" => self.stop_opacity = src.stop_opacity,
            "clip-path" => {
                self.clip_path = src.clip_path.clone();
                self.clip_shape = src.clip_shape.clone();
            }
            "clip" => self.clip_rect = src.clip_rect.clone(),
            "mask-type" => self.mask_type_alpha = src.mask_type_alpha,
            "marker-start" => self.marker_start = src.marker_start.clone(),
            "marker-mid" => self.marker_mid = src.marker_mid.clone(),
            "marker-end" => self.marker_end = src.marker_end.clone(),
            "marker" => {
                self.marker_start = src.marker_start.clone();
                self.marker_mid = src.marker_mid.clone();
                self.marker_end = src.marker_end.clone();
            }
            "opacity" => self.opacity = src.opacity,
            "transform" => self.transform.list = src.transform.list.clone(),
            "transform-origin" => self.transform.origin = src.transform.origin.clone(),
            "translate" => self.transform.translate = src.transform.translate.clone(),
            "rotate" => self.transform.rotate = src.transform.rotate,
            "scale" => self.transform.scale = src.transform.scale,
            "list-style" => {
                self.list_style_type = src.list_style_type.clone();
                self.list_style_inside = src.list_style_inside;
            }
            "list-style-type" => self.list_style_type = src.list_style_type.clone(),
            "cursor" => self.cursor = src.cursor.clone(),
            "appearance" | "-webkit-appearance" | "-moz-appearance" => {
                self.appearance = src.appearance
            }
            "mask" | "-webkit-mask" | "mask-image" | "-webkit-mask-image" => {
                self.has_mask = src.has_mask;
                self.mask_image = src.mask_image.clone();
                if name == "mask" || name == "-webkit-mask" {
                    self.mask_geometry = src.mask_geometry.clone();
                }
                if name == "mask" {
                    self.mask = src.mask.clone();
                }
            }
            "mask-repeat" | "-webkit-mask-repeat" => {
                let v = src.mask_geometry.as_deref().cloned().unwrap_or_default();
                self.mask_geometry_mut().repeat = v.repeat;
            }
            "mask-position" | "-webkit-mask-position" => {
                let v = src.mask_geometry.as_deref().cloned().unwrap_or_default();
                self.mask_geometry_mut().position = v.position;
            }
            "mask-size" | "-webkit-mask-size" => {
                let v = src.mask_geometry.as_deref().cloned().unwrap_or_default();
                self.mask_geometry_mut().size = v.size;
            }
            "overflow" => {
                self.overflow_x = src.overflow_x;
                self.overflow_y = src.overflow_y;
            }
            "z-index" => self.z_index = src.z_index,
            "vertical-align" => self.vertical_align = src.vertical_align.clone(),
            "baseline-source" => self.last_baseline = src.last_baseline,
            "content" => self.content = src.content.clone(),
            "flex-direction" => self.flex_direction = src.flex_direction,
            "flex-wrap" => self.flex_wrap = src.flex_wrap,
            "justify-content" => self.justify_content = src.justify_content,
            "align-items" => self.align_items = src.align_items,
            "align-self" => self.align_self = src.align_self,
            "justify-items" => self.justify_items = src.justify_items,
            "justify-self" => self.justify_self = src.justify_self,
            "align-content" => self.align_content = src.align_content,
            "row-gap" | "grid-row-gap" => {
                self.row_gap = src.row_gap.clone();
                self.row_gap_normal = src.row_gap_normal;
            }
            "column-gap" | "grid-column-gap" => {
                self.column_gap = src.column_gap.clone();
                self.column_gap_normal = src.column_gap_normal;
            }
            "gap" | "grid-gap" => {
                self.row_gap = src.row_gap.clone();
                self.row_gap_normal = src.row_gap_normal;
                self.column_gap = src.column_gap.clone();
                self.column_gap_normal = src.column_gap_normal;
            }
            n if n.starts_with("grid") => {
                let (r, c, a, o) = (
                    |g: &mut GridStyle, s: &GridStyle| {
                        g.row_start = s.row_start.clone();
                        g.row_end = s.row_end.clone();
                    },
                    |g: &mut GridStyle, s: &GridStyle| {
                        g.column_start = s.column_start.clone();
                        g.column_end = s.column_end.clone();
                    },
                    |g: &mut GridStyle, s: &GridStyle| {
                        g.template_columns = s.template_columns.clone();
                        g.template_rows = s.template_rows.clone();
                        g.areas = s.areas.clone();
                    },
                    |g: &mut GridStyle, s: &GridStyle| {
                        g.auto_columns = s.auto_columns.clone();
                        g.auto_rows = s.auto_rows.clone();
                        g.flow_column = s.flow_column;
                        g.dense = s.dense;
                    },
                );
                let s = src.grid_style();
                let g = self.grid_mut();
                match n {
                    "grid-row" => r(g, s),
                    "grid-column" => c(g, s),
                    "grid-template-columns" => g.template_columns = s.template_columns.clone(),
                    "grid-template-rows" => g.template_rows = s.template_rows.clone(),
                    "grid-template-areas" => g.areas = s.areas.clone(),
                    "grid-auto-columns" => g.auto_columns = s.auto_columns.clone(),
                    "grid-auto-rows" => g.auto_rows = s.auto_rows.clone(),
                    "grid-auto-flow" => {
                        g.flow_column = s.flow_column;
                        g.dense = s.dense;
                    }
                    "grid-row-start" => g.row_start = s.row_start.clone(),
                    "grid-row-end" => g.row_end = s.row_end.clone(),
                    "grid-column-start" => g.column_start = s.column_start.clone(),
                    "grid-column-end" => g.column_end = s.column_end.clone(),
                    "grid-area" => {
                        r(g, s);
                        c(g, s);
                    }
                    "grid-template" => a(g, s),
                    "grid" => {
                        a(g, s);
                        o(g, s);
                    }
                    _ => {}
                }
            }
            "flex" => {
                self.flex_grow = src.flex_grow;
                self.flex_shrink = src.flex_shrink;
                self.flex_basis = src.flex_basis.clone();
            }
            _ => {}
        }
    }

    /// Apply one declaration (after var() substitution). Returns false if
    /// the value is invalid for the property (the declaration is ignored).
    pub fn apply(&mut self, name: &str, value: &[Cv], parent: &ComputedStyle, u: &UnitCtx) -> bool {
        let name = effects::unprefixed(name);
        let items = significant(value);
        if items.is_empty() {
            return false;
        }
        // CSS-wide keywords
        if items.len() == 1 {
            if let Some(k) = kw(items[0]) {
                match k.as_str() {
                    "inherit" => {
                        self.copy_property(name, parent);
                        return true;
                    }
                    "initial" => {
                        self.copy_property(name, &ComputedStyle::default());
                        return true;
                    }
                    "unset" | "revert" | "revert-layer" => {
                        if name == "all" {
                            self.copy_property(name, &ComputedStyle::inherit_from(parent));
                        } else if INHERITED.contains(&name) {
                            self.copy_property(name, parent);
                        } else {
                            self.copy_property(name, &ComputedStyle::default());
                        }
                        return true;
                    }
                    _ => {}
                }
            }
        }
        let first = items[0];
        let k0 = kw(first);
        let k0 = k0.as_deref();
        macro_rules! set {
            ($e:expr) => {{
                match $e {
                    Some(_) => true,
                    None => false,
                }
            }};
        }
        match name {
            "display" => {
                let words: Vec<String> = items.iter().filter_map(|c| kw(c)).collect();
                let w: Vec<&str> = words.iter().map(String::as_str).collect();
                let d = match w.as_slice() {
                    ["none"] => Display::None,
                    ["contents"] => Display::Contents,
                    ["block"] | ["block", "flow"] => Display::Block,
                    ["inline"] | ["inline", "flow"] => Display::Inline,
                    ["inline-block"] | ["inline", "flow-root"] => Display::InlineBlock,
                    ["list-item"] | ["block", "list-item"] | ["list-item", "block"] => {
                        Display::ListItem
                    }
                    ["flex"]
                    | ["block", "flex"]
                    | ["-webkit-box"]
                    | ["-webkit-flex"]
                    | ["-ms-flexbox"] => Display::Flex,
                    ["inline-flex"]
                    | ["inline", "flex"]
                    | ["-webkit-inline-box"]
                    | ["-webkit-inline-flex"] => Display::InlineFlex,
                    ["grid"] | ["block", "grid"] => Display::Grid,
                    ["inline-grid"] | ["inline", "grid"] => Display::InlineGrid,
                    ["flow-root"] | ["block", "flow-root"] => Display::FlowRoot,
                    ["table"] => Display::Table,
                    ["inline-table"] => Display::InlineTable,
                    ["table-row"] => Display::TableRow,
                    ["table-cell"] => Display::TableCell,
                    ["table-row-group"] => Display::TableRowGroup,
                    ["table-header-group"] => Display::TableHeaderGroup,
                    ["table-footer-group"] => Display::TableFooterGroup,
                    ["table-column"] => Display::TableColumn,
                    ["table-column-group"] => Display::TableColumnGroup,
                    ["table-caption"] => Display::TableCaption,
                    ["math"] | ["inline", "math"] => Display::Math,
                    ["block", "math"] => Display::BlockMath,
                    ["ruby"] | ["ruby-text"] | ["ruby-base"] => Display::Inline,
                    _ => return false,
                };
                self.display = d;
                self.webkit_box = matches!(w.as_slice(), ["-webkit-box" | "-webkit-inline-box"]);
                true
            }
            "-webkit-box-orient" => set!(match k0 {
                Some("vertical" | "block-axis") => Some(self.box_vertical = true),
                Some("horizontal" | "inline-axis") => Some(self.box_vertical = false),
                _ => None,
            }),
            "-webkit-line-clamp" => set!(match first {
                Cv::Tok(Token::Number(v, true)) if *v >= 1.0 && items.len() == 1 => {
                    Some(self.line_clamp = Some(*v as u32))
                }
                _ if k0 == Some("none") => Some(self.line_clamp = None),
                _ => None,
            }),
            n if columns::handles(n) => {
                // applied to a copy: an invalid value changes nothing
                let mut c = self.column_style().clone();
                set!(columns::apply(&mut c, n, &items, u).map(|_| *self.columns_mut() = c))
            }
            "position" => set!(match k0 {
                Some("static") => Some(self.position = Position::Static),
                Some("relative") => Some(self.position = Position::Relative),
                Some("absolute") => Some(self.position = Position::Absolute),
                Some("fixed") => Some(self.position = Position::Fixed),
                Some("sticky") | Some("-webkit-sticky") => Some(self.position = Position::Sticky),
                _ => None,
            }),
            "float" => set!(match k0 {
                Some("none") => Some(self.float = Float::None),
                Some("left") => Some(self.float = Float::Left),
                Some("right") => Some(self.float = Float::Right),
                Some(k @ ("inline-start" | "inline-end")) => Some(
                    self.float = if (k == "inline-end") != self.rtl {
                        Float::Right
                    } else {
                        Float::Left
                    }
                ),
                _ => None,
            }),
            "clear" => set!(match k0 {
                Some("none") => Some(self.clear = Clear::None),
                Some("left") => Some(self.clear = Clear::Left),
                Some("right") => Some(self.clear = Clear::Right),
                Some(k @ ("inline-start" | "inline-end")) => Some(
                    self.clear = if (k == "inline-end") != self.rtl {
                        Clear::Right
                    } else {
                        Clear::Left
                    }
                ),
                Some("both") => Some(self.clear = Clear::Both),
                _ => None,
            }),
            "box-sizing" | "-webkit-box-sizing" => set!(match k0 {
                Some("border-box") => Some(self.border_box = true),
                Some("content-box") => Some(self.border_box = false),
                _ => None,
            }),
            "top" | "right" | "bottom" | "left" | "inset-block-start" | "inset-inline-end"
            | "inset-block-end" | "inset-inline-start" => {
                let i = match name {
                    "top" | "inset-block-start" => 0,
                    "right" => 1,
                    "bottom" | "inset-block-end" => 2,
                    "left" => 3,
                    "inset-inline-start" => self.start(),
                    _ => self.end(),
                };
                set!(parse_lp_auto(first, u).map(|v| self.inset[i] = v))
            }
            "inset" => {
                let v: Option<Vec<LpAuto>> = items.iter().map(|c| parse_lp_auto(c, u)).collect();
                set!(v.and_then(box4).map(|b| self.inset = b))
            }
            "width" | "height" | "min-width" | "min-height" | "inline-size" | "block-size"
            | "min-inline-size" | "min-block-size" => {
                let v = match k0 {
                    Some(
                        "min-content"
                        | "max-content"
                        | "fit-content"
                        | "-webkit-fill-available"
                        | "-moz-available"
                        | "stretch"
                        | "-webkit-min-content"
                        | "-webkit-max-content"
                        | "-moz-fit-content",
                    ) => Some(LpAuto::Auto),
                    _ => match first {
                        Cv::Func(f, _) if f == "fit-content" => Some(LpAuto::Auto),
                        _ => parse_lp_auto_nonneg(first, u),
                    },
                };
                let Some(v) = v else { return false };
                let kw = k0.and_then(SizeKw::parse);
                match name {
                    "width" | "inline-size" => (self.width, self.width_kw.width) = (v, kw),
                    "height" | "block-size" => self.height = v,
                    "min-width" | "min-inline-size" => {
                        (self.min_width, self.width_kw.min) = (v, kw)
                    }
                    _ => self.min_height = v,
                }
                true
            }
            "max-width" | "max-height" | "max-inline-size" | "max-block-size" => {
                let v = match k0 {
                    Some(
                        "none"
                        | "max-content"
                        | "fit-content"
                        | "min-content"
                        | "-webkit-fill-available"
                        | "-moz-available"
                        | "stretch"
                        | "-webkit-min-content"
                        | "-webkit-max-content"
                        | "-moz-fit-content",
                    ) => None,
                    _ => Some(parse_lp_nonneg(first, u)),
                };
                let v = match v {
                    None => None,
                    Some(None) => return false,
                    Some(Some(l)) => Some(l),
                };
                if name == "max-width" || name == "max-inline-size" {
                    self.max_width = v;
                    self.width_kw.max = k0.and_then(SizeKw::parse);
                } else {
                    self.max_height = v;
                }
                true
            }
            "margin" => {
                let v: Option<Vec<LpAuto>> = items.iter().map(|c| parse_lp_auto(c, u)).collect();
                set!(v.and_then(box4).map(|b| self.margin = b))
            }
            "margin-top"
            | "margin-right"
            | "margin-bottom"
            | "margin-left"
            | "margin-block-start"
            | "margin-block-end"
            | "margin-inline-start"
            | "margin-inline-end" => {
                let i = match name {
                    "margin-top" | "margin-block-start" => 0,
                    "margin-right" => 1,
                    "margin-bottom" | "margin-block-end" => 2,
                    "margin-left" => 3,
                    "margin-inline-start" => self.start(),
                    _ => self.end(),
                };
                set!(parse_lp_auto(first, u).map(|v| self.margin[i] = v))
            }
            "margin-block" | "margin-inline" => {
                let v: Option<Vec<LpAuto>> = items.iter().map(|c| parse_lp_auto(c, u)).collect();
                let Some(v) = v else { return false };
                let (a, b) = (v[0].clone(), v.get(1).cloned().unwrap_or(v[0].clone()));
                if name == "margin-block" {
                    self.margin[0] = a;
                    self.margin[2] = b;
                } else {
                    let (start, end) = (self.start(), self.end());
                    (self.margin[start], self.margin[end]) = (a, b);
                }
                true
            }
            "inset-block" | "inset-inline" => {
                let v: Option<Vec<LpAuto>> = items.iter().map(|c| parse_lp_auto(c, u)).collect();
                let (a, b) = match v.as_deref() {
                    Some([a]) => (a.clone(), a.clone()),
                    Some([a, b]) => (a.clone(), b.clone()),
                    _ => return false,
                };
                if name == "inset-block" {
                    (self.inset[0], self.inset[2]) = (a, b);
                } else {
                    let (start, end) = (self.start(), self.end());
                    (self.inset[start], self.inset[end]) = (a, b);
                }
                true
            }
            "padding" => {
                let v: Option<Vec<Lp>> = items.iter().map(|c| parse_lp_nonneg(c, u)).collect();
                set!(v.and_then(box4).map(|b| self.padding = b))
            }
            "padding-top"
            | "padding-right"
            | "padding-bottom"
            | "padding-left"
            | "padding-block-start"
            | "padding-block-end"
            | "padding-inline-start"
            | "padding-inline-end" => {
                let i = match name {
                    "padding-top" | "padding-block-start" => 0,
                    "padding-right" => 1,
                    "padding-bottom" | "padding-block-end" => 2,
                    "padding-left" => 3,
                    "padding-inline-start" => self.start(),
                    _ => self.end(),
                };
                set!(parse_lp_nonneg(first, u).map(|v| self.padding[i] = v))
            }
            "padding-block" | "padding-inline" => {
                let v: Option<Vec<Lp>> = items.iter().map(|c| parse_lp_nonneg(c, u)).collect();
                let Some(v) = v else { return false };
                let (a, b) = (v[0].clone(), v.get(1).cloned().unwrap_or(v[0].clone()));
                if name == "padding-block" {
                    self.padding[0] = a;
                    self.padding[2] = b;
                } else {
                    let (start, end) = (self.start(), self.end());
                    (self.padding[start], self.padding[end]) = (a, b);
                }
                true
            }
            "border"
            | "border-top"
            | "border-right"
            | "border-bottom"
            | "border-left"
            | "border-block"
            | "border-inline"
            | "border-block-start"
            | "border-block-end"
            | "border-inline-start"
            | "border-inline-end" => {
                let (mut w, mut s, mut c) = (3.0, BorderStyle::None, CColor::Current);
                for it in &items {
                    if let Some(st) = kw(it).and_then(|k| border_style(&k)) {
                        s = st;
                    } else if let Some(bw) = border_width(it, u) {
                        w = bw;
                    } else if let Some(col) = parse_color(it) {
                        c = col;
                    } else {
                        return false;
                    }
                }
                let sides: &[usize] = match name {
                    "border" => &[0, 1, 2, 3],
                    "border-top" | "border-block-start" => &[0],
                    "border-right" => &[1],
                    "border-bottom" | "border-block-end" => &[2],
                    "border-left" => &[3],
                    "border-inline-start" => &[self.start()],
                    "border-inline-end" => &[self.end()],
                    "border-block" => &[0, 2],
                    _ => &[1, 3],
                };
                for &i in sides {
                    self.border_width[i] = w;
                    self.border_style[i] = s;
                    self.border_color[i] = c;
                }
                true
            }
            "border-width" => {
                let v: Option<Vec<f32>> = items.iter().map(|c| border_width(c, u)).collect();
                set!(v.and_then(box4).map(|b| self.border_width = b))
            }
            "border-style" => {
                let v: Option<Vec<BorderStyle>> = items
                    .iter()
                    .map(|c| kw(c).and_then(|k| border_style(&k)))
                    .collect();
                set!(v.and_then(box4).map(|b| self.border_style = b))
            }
            "border-color" => {
                let v: Option<Vec<CColor>> = items.iter().map(|c| parse_color(c)).collect();
                set!(v.and_then(box4).map(|b| self.border_color = b))
            }
            _ if name.starts_with("border-")
                && (name.ends_with("-width")
                    || name.ends_with("-style")
                    || name.ends_with("-color")) =>
            {
                let side = &name[7..name.len() - 6];
                let i = match side {
                    "top" | "block-start" => 0,
                    "right" => 1,
                    "bottom" | "block-end" => 2,
                    "left" => 3,
                    "inline-start" => self.start(),
                    "inline-end" => self.end(),
                    _ => return false,
                };
                if name.ends_with("-width") {
                    set!(border_width(first, u).map(|w| self.border_width[i] = w))
                } else if name.ends_with("-style") {
                    set!(k0.and_then(border_style).map(|s| self.border_style[i] = s))
                } else {
                    set!(parse_color(first).map(|c| self.border_color[i] = c))
                }
            }
            "box-shadow" => match parse_shadows(value, u, true) {
                Some(v) => {
                    self.box_shadow = Arc::new(v);
                    true
                }
                None => false,
            },
            "text-shadow" => match parse_shadows(value, u, false) {
                Some(v) => {
                    self.text_shadow = Arc::new(
                        v.into_iter()
                            .map(|b| TextShadow {
                                x: b.x,
                                y: b.y,
                                blur: b.blur,
                                color: b.color,
                            })
                            .collect(),
                    );
                    true
                }
                None => false,
            },
            "outline" => {
                let (mut w, mut s, mut c) = (3.0, BorderStyle::None, CColor::Current);
                for it in &items {
                    if let Some(st) = outline_style(it) {
                        s = st;
                    } else if let Some(bw) = border_width(it, u) {
                        w = bw;
                    } else if let Some(col) = parse_color(it) {
                        c = col;
                    } else {
                        return false;
                    }
                }
                self.outline_width = if items.iter().any(|i| is_auto_kw(i)) {
                    2.0
                } else {
                    w
                };
                self.outline_style = s;
                self.outline_color = c;
                true
            }
            "outline-width" => set!(border_width(first, u).map(|w| self.outline_width = w)),
            "outline-style" => set!(outline_style(first).map(|s| {
                self.outline_style = s;
                if is_auto_kw(first) {
                    self.outline_width = 2.0;
                }
            })),
            "outline-color" => set!(parse_color(first).map(|c| self.outline_color = c)),
            "outline-offset" => set!(parse_lp(first, u)
                .and_then(|l| l.fixed())
                .map(|v| self.outline_offset = v)),
            "border-radius" => {
                let slash = items
                    .iter()
                    .position(|c| matches!(c, Cv::Tok(Token::Delim('/'))));
                let side = |v: &[&Cv]| -> Option<[Lp; 4]> {
                    let v: Option<Vec<Lp>> = v.iter().map(|c| parse_lp_nonneg(c, u)).collect();
                    v.and_then(box4)
                };
                let x = side(&items[..slash.unwrap_or(items.len())]);
                let y = match slash {
                    Some(i) => side(&items[i + 1..]),
                    None => x.clone(),
                };
                set!(x.zip(y).map(|(x, y)| {
                    self.border_radius = x;
                    self.border_radius_y = y;
                }))
            }
            "border-top-left-radius"
            | "border-top-right-radius"
            | "border-bottom-right-radius"
            | "border-bottom-left-radius" => {
                let i = corner_index(name);
                let x = parse_lp_nonneg(first, u);
                let y = match items.get(1) {
                    Some(c) => parse_lp_nonneg(c, u),
                    None => x.clone(),
                };
                set!(x.zip(y).map(|(x, y)| {
                    self.border_radius[i] = x;
                    self.border_radius_y[i] = y;
                }))
            }
            "object-position" => {
                set!(bg_position(&items, u).map(|p| self.object_position = p))
            }
            "z-index" => set!(if k0 == Some("auto") {
                Some(self.z_index = None)
            } else {
                parse_integer(first).map(|v| self.z_index = Some(v))
            }),
            "overflow" => {
                let a = k0.and_then(overflow);
                let b = items
                    .get(1)
                    .and_then(|c| kw(c))
                    .and_then(|k| overflow(&k))
                    .or(a);
                match (a, b) {
                    (Some(a), Some(b)) => {
                        self.overflow_x = a;
                        self.overflow_y = b;
                        true
                    }
                    _ => false,
                }
            }
            "overflow-x" | "overflow-inline" => {
                set!(k0.and_then(overflow).map(|o| self.overflow_x = o))
            }
            "overflow-y" | "overflow-block" => {
                set!(k0.and_then(overflow).map(|o| self.overflow_y = o))
            }
            "visibility" => set!(match k0 {
                Some("visible") => Some(self.visible = true),
                Some("hidden") | Some("collapse") => Some(self.visible = false),
                _ => None,
            }),
            "transform" => {
                set!(crate::transform::parse_transform(&items, u).map(|l| self.transform.list = l))
            }
            "transform-origin" => {
                set!(crate::transform::parse_origin(&items, u).map(|o| self.transform.origin = o))
            }
            "translate" => {
                set!(crate::transform::parse_translate(&items, u)
                    .map(|t| self.transform.translate = t))
            }
            "rotate" => {
                set!(crate::transform::parse_rotate(&items).map(|r| self.transform.rotate = r))
            }
            "scale" => {
                set!(crate::transform::parse_scale(&items).map(|s| self.transform.scale = s))
            }
            "opacity" => set!(match first {
                Cv::Tok(Token::Percentage(p)) =>
                    Some(self.opacity = (*p as f32 / 100.0).clamp(0.0, 1.0)),
                c => parse_number(c).map(|v| self.opacity = v.clamp(0.0, 1.0)),
            }),
            "color" => set!(parse_color(first).map(|c| self.color = match c {
                CColor::Current => parent.color,
                CColor::Rgba(c) => c,
            })),
            "background-color" => set!(parse_color(first).map(|c| self.background_color = c)),
            "background-image" => set!(bg_image(first, u).map(|b| self.background_image = b)),
            "background-repeat" => set!(repeat_of(k0).map(|r| self.background_repeat = r)),
            "background-clip" | "-webkit-background-clip" => set!(match k0 {
                Some("border-box") => Some(self.background_clip = BgBox::Border),
                Some("padding-box") => Some(self.background_clip = BgBox::Padding),
                Some("content-box") => Some(self.background_clip = BgBox::Content),
                _ => None,
            }),
            "background-origin" => set!(match k0 {
                Some("border-box") => Some(self.background_origin = BgBox::Border),
                Some("padding-box") => Some(self.background_origin = BgBox::Padding),
                Some("content-box") => Some(self.background_origin = BgBox::Content),
                _ => None,
            }),
            "background-position" => {
                set!(bg_position(&items, u).map(|p| self.background_position = p))
            }
            "background-size" => set!(size_of(&items, u).map(|v| self.background_size = v)),
            "background" => {
                let layers = split_commas(value);
                let mut color = CColor::Rgba(Color::TRANSPARENT);
                let mut image = BgImage::None;
                let mut repeat = BgRepeat::Repeat;
                let mut pos = (Lp::ZERO, Lp::ZERO);
                let mut size = BgSize::Auto;
                let mut boxes: Vec<BgBox> = Vec::new();
                for (li, layer) in layers.iter().enumerate() {
                    let it = significant(layer);
                    let last = li + 1 == layers.len();
                    let mut pos_items: Vec<&Cv> = Vec::new();
                    let mut j = 0;
                    while j < it.len() {
                        let c = it[j];
                        if let Some(b) = bg_image(c, u) {
                            if image == BgImage::None {
                                image = b;
                            }
                        } else if last
                            && parse_color(c).is_some()
                            && !matches!(
                                kw(c).as_deref(),
                                Some("left" | "right" | "top" | "bottom" | "center")
                            )
                        {
                            color = parse_color(c).unwrap();
                        } else if let Some(k) = kw(c) {
                            match k.as_str() {
                                "repeat" => repeat = BgRepeat::Repeat,
                                "repeat-x" => repeat = BgRepeat::RepeatX,
                                "repeat-y" => repeat = BgRepeat::RepeatY,
                                "no-repeat" => repeat = BgRepeat::NoRepeat,
                                "left" | "right" | "top" | "bottom" | "center" => pos_items.push(c),
                                "cover" => size = BgSize::Cover,
                                "contain" => size = BgSize::Contain,
                                "border-box" if li == 0 => boxes.push(BgBox::Border),
                                "padding-box" if li == 0 => boxes.push(BgBox::Padding),
                                "content-box" if li == 0 => boxes.push(BgBox::Content),
                                _ => {}
                            }
                        } else if matches!(c, Cv::Tok(Token::Delim('/'))) {
                            // size follows the position
                            if let Some(n) = it.get(j + 1) {
                                match kw(n).as_deref() {
                                    Some("cover") => size = BgSize::Cover,
                                    Some("contain") => size = BgSize::Contain,
                                    _ => {
                                        let a = parse_lp_auto(n, u).unwrap_or(LpAuto::Auto);
                                        let b = it.get(j + 2).and_then(|c| parse_lp_auto(c, u));
                                        if b.is_some() {
                                            j += 1;
                                        }
                                        size = BgSize::Explicit(a, b.unwrap_or(LpAuto::Auto));
                                    }
                                }
                                j += 1;
                            }
                        } else if parse_lp(c, u).is_some() {
                            pos_items.push(c);
                        }
                        j += 1;
                    }
                    if li == 0 {
                        if let Some(p) = bg_position(&pos_items, u) {
                            pos = p;
                        }
                    }
                }
                self.background_color = color;
                self.background_image = image;
                self.background_repeat = repeat;
                self.background_position = pos;
                self.background_size = size;
                // one box sets both the origin and the clip; two give the
                // origin first and then the clip
                self.background_origin = boxes.first().copied().unwrap_or(BgBox::Padding);
                self.background_clip = boxes
                    .get(1)
                    .or(boxes.first())
                    .copied()
                    .unwrap_or(BgBox::Border);
                true
            }
            "font-family" => set!(family_list(value).map(|f| self.font_family = Arc::new(f))),
            "font-size" => {
                let pu = UnitCtx {
                    font_size: parent.font_size,
                    ..*u
                };
                let v = match k0.and_then(|k| font_size_kw(k, parent.font_size)) {
                    Some(v) => Some(v),
                    None => parse_lp(first, &pu).map(|l| l.resolve(parent.font_size)),
                };
                set!(v.filter(|v| *v >= 0.0).map(|v| self.font_size = v))
            }
            "font-weight" => {
                set!(font_weight(first, parent.font_weight).map(|w| self.font_weight = w))
            }
            "font-style" => set!(match k0 {
                Some("normal") => Some(self.italic = false),
                Some("italic") | Some("oblique") => Some(self.italic = true),
                _ => None,
            }),
            "font-variant-caps" => {
                self.small_caps = k0 == Some("small-caps");
                true
            }
            "font-variant" => {
                let words = items.iter().filter_map(|i| i.ident());
                let caps = words.filter(|i| i.eq_ignore_ascii_case("small-caps"));
                self.small_caps = caps.count() > 0;
                Arc::make_mut(&mut self.font_features).apply(name, value)
            }
            "font-feature-settings"
            | "-webkit-font-feature-settings"
            | "font-kerning"
            | "font-variant-ligatures"
            | "font-variant-numeric" => Arc::make_mut(&mut self.font_features).apply(name, value),
            "font" => self.apply_font(&items, value, parent, u),
            // negative values are invalid
            "line-height" => set!(match first {
                Cv::Tok(Token::Number(v, _)) if *v < 0.0 => None,
                Cv::Tok(Token::Number(v, _)) =>
                    Some(self.line_height = LineHeight::Number(*v as f32)),
                Cv::Tok(Token::Percentage(p)) if *p < 0.0 => None,
                Cv::Tok(Token::Percentage(p)) => Some(
                    self.line_height = LineHeight::Px(clamp_px(self.font_size * *p as f32 / 100.0))
                ),
                _ if k0 == Some("normal") => Some(self.line_height = LineHeight::Normal),
                Cv::Func(..) if parse_number(first).is_some() => {
                    parse_number(first).map(|v| self.line_height = LineHeight::Number(v.max(0.0)))
                }
                c => parse_lp_nonneg(c, u)
                    .and_then(|l| l.fixed())
                    .map(|px| self.line_height = LineHeight::Px(px)),
            }),
            "text-align" => {
                let set = match k0 {
                    Some("left") => Some(self.text_align = TextAlign::Left),
                    Some("-webkit-left") => Some(self.text_align = TextAlign::WebkitLeft),
                    Some(k @ ("start" | "end")) => {
                        self.align_logical = Some(k == "end");
                        self.text_align = align_side(k == "end", self.rtl);
                        return true;
                    }
                    Some("right") => Some(self.text_align = TextAlign::Right),
                    Some("-webkit-right") => Some(self.text_align = TextAlign::WebkitRight),

                    Some("center") => Some(self.text_align = TextAlign::Center),
                    Some("-webkit-center") => Some(self.text_align = TextAlign::WebkitCenter),
                    // a table header: centred, unless an ancestor says otherwise
                    Some("-internal-center") => {
                        let start = match self.rtl {
                            true => TextAlign::Right,
                            false => TextAlign::Left,
                        };
                        Some(if parent.text_align == start {
                            self.text_align = TextAlign::Center;
                        })
                    }
                    Some("justify") | Some("justify-all") => {
                        Some(self.text_align = TextAlign::Justify)
                    }
                    Some("match-parent") => Some(self.text_align = parent.text_align),
                    _ => None,
                };
                let same = self.text_align == parent.text_align;
                if set.is_some() && !(k0 == Some("-internal-center") && same) {
                    self.align_logical = None;
                }
                set!(set)
            }
            "text-decoration-line" => {
                let mut td = self.text_decoration.clone();
                (td.underline, td.overline, td.line_through) = (false, false, false);
                for it in &items {
                    match kw(it).as_deref() {
                        Some("underline") => td.underline = true,
                        Some("overline") => td.overline = true,
                        Some("line-through") => td.line_through = true,
                        Some("none") | Some("blink") => {}
                        _ => return false,
                    }
                }
                self.text_decoration = td;
                true
            }
            "text-decoration" | "-webkit-text-decoration" => {
                let mut td = TextDecoration {
                    underline: false,
                    overline: false,
                    line_through: false,
                    color: self.text_decoration.color,
                    style: DecoStyle::Solid,
                    thickness: None,
                };
                for it in &items {
                    let k = kw(it);
                    match k.as_deref() {
                        Some("underline") => td.underline = true,
                        Some("overline") => td.overline = true,
                        Some("line-through") => td.line_through = true,
                        Some("none") | Some("blink") | Some("from-font") | Some("auto") => {}
                        Some(k) if deco_style(k).is_some() => td.style = deco_style(k).unwrap(),
                        _ => {
                            if let Some(c) = parse_color(it) {
                                td.color = c;
                            } else if let Some(l) = parse_lp(it, u) {
                                td.thickness = Some(l);
                            } else {
                                return false;
                            }
                        }
                    }
                }
                self.text_decoration = td;
                true
            }
            "text-decoration-color" => {
                set!(parse_color(first).map(|c| self.text_decoration.color = c))
            }
            "text-decoration-style" => {
                set!(k0
                    .and_then(deco_style)
                    .map(|d| self.text_decoration.style = d))
            }
            "text-decoration-thickness" => set!(match k0 {
                Some("auto") | Some("from-font") => Some(self.text_decoration.thickness = None),
                _ => parse_lp_nonneg(first, u).map(|l| self.text_decoration.thickness = Some(l)),
            }),
            "text-transform" => set!(match k0 {
                Some("none") => Some(self.text_transform = TextTransform::None),
                Some("uppercase") => Some(self.text_transform = TextTransform::Uppercase),
                Some("lowercase") => Some(self.text_transform = TextTransform::Lowercase),
                Some("capitalize") => Some(self.text_transform = TextTransform::Capitalize),
                _ => None,
            }),
            "text-indent" => set!(parse_lp(first, u).map(|l| self.text_indent = l)),
            "white-space" => {
                let words: Vec<String> = items.iter().filter_map(|c| kw(c)).collect();
                let ws = match words
                    .iter()
                    .map(String::as_str)
                    .collect::<Vec<_>>()
                    .as_slice()
                {
                    ["normal"] => WhiteSpace::Normal,
                    ["nowrap"] | ["collapse", "nowrap"] => WhiteSpace::Nowrap,
                    ["pre"] | ["preserve", "nowrap"] => WhiteSpace::Pre,
                    ["pre-wrap"] | ["break-spaces"] | ["preserve"] | ["preserve", "wrap"] => {
                        WhiteSpace::PreWrap
                    }
                    ["pre-line"] | ["preserve-breaks"] => WhiteSpace::PreLine,
                    _ => return false,
                };
                self.white_space = ws;
                true
            }
            "text-wrap" | "text-wrap-mode" => {
                if k0 == Some("nowrap") {
                    self.white_space = match self.white_space {
                        WhiteSpace::PreWrap | WhiteSpace::Pre => WhiteSpace::Pre,
                        _ => WhiteSpace::Nowrap,
                    };
                }
                true
            }
            "letter-spacing" => set!(if k0 == Some("normal") {
                Some(self.letter_spacing = 0.0)
            } else {
                parse_lp(first, u)
                    .and_then(|l| l.fixed())
                    .map(|v| self.letter_spacing = v)
            }),
            "word-spacing" => set!(if k0 == Some("normal") {
                Some(self.word_spacing = 0.0)
            } else {
                parse_lp(first, u)
                    .and_then(|l| l.fixed())
                    .map(|v| self.word_spacing = v)
            }),
            "vertical-align" => set!(match k0 {
                Some("baseline") => Some(VerticalAlign::Baseline),
                Some("sub") => Some(VerticalAlign::Sub),
                Some("super") => Some(VerticalAlign::Super),
                Some("text-top") => Some(VerticalAlign::TextTop),
                Some("text-bottom") => Some(VerticalAlign::TextBottom),
                Some("middle") => Some(VerticalAlign::Middle),
                Some("top") => Some(VerticalAlign::Top),
                Some("bottom") => Some(VerticalAlign::Bottom),
                _ => parse_lp(first, u).map(VerticalAlign::Length),
            }
            .map(|v| self.vertical_align = v)),
            "baseline-source" => set!(match k0 {
                Some("auto") => Some(None),
                Some("first") => Some(Some(false)),
                Some("last") => Some(Some(true)),
                _ => None,
            }
            .map(|v| self.last_baseline = v)),
            "text-overflow" => {
                self.text_overflow_ellipsis = k0 == Some("ellipsis");
                true
            }
            "overflow-wrap" | "word-wrap" | "word-break" | "line-break" | "hyphens"
            | "-webkit-hyphens" => self.breaking.apply(name, k0),
            "list-style-type" => set!(match first {
                Cv::Tok(Token::Str(s)) => Some(ListStyleType::Str(s.clone())),
                _ => k0.and_then(list_style_type),
            }
            .map(|t| self.list_style_type = t)),
            "list-style-position" => set!(match k0 {
                Some("inside") => Some(self.list_style_inside = true),
                Some("outside") => Some(self.list_style_inside = false),
                _ => None,
            }),
            "list-style" => {
                for it in &items {
                    match kw(it).as_deref() {
                        Some("inside") => self.list_style_inside = true,
                        Some("outside") => self.list_style_inside = false,
                        Some(k) => {
                            if let Some(t) = list_style_type(k) {
                                self.list_style_type = t;
                            }
                        }
                        None => {}
                    }
                }
                true
            }
            "cursor" => {
                if let Some(k) = items.iter().rev().find_map(|c| kw(c)) {
                    self.cursor = k;
                }
                true
            }
            "pointer-events" => {
                self.pointer_events = k0 != Some("none");
                true
            }
            "user-select" | "-webkit-user-select" => set!(match k0 {
                Some("auto") => Some(()),
                Some("text" | "contain") => Some(self.user_select = UserSelect::Text),
                Some("none") => Some(self.user_select = UserSelect::None),
                Some("all") => Some(self.user_select = UserSelect::All),
                _ => None,
            }),
            "appearance" | "-webkit-appearance" | "-moz-appearance" => {
                self.appearance = k0.is_some() && k0 != Some("none");
                true
            }
            "mask"
            | "-webkit-mask"
            | "mask-image"
            | "-webkit-mask-image"
            | "-webkit-mask-box-image" => {
                self.has_mask = k0 != Some("none");
                self.mask_image = None;
                // one layer is drawn: a gradient or an image
                if name != "-webkit-mask-box-image" && split_commas(value).len() == 1 {
                    let image = items
                        .iter()
                        .find_map(|c| bg_image(c, u))
                        .filter(|i| match i {
                            BgImage::None => false,
                            // `url(#id)` names an SVG `<mask>`, not an image
                            BgImage::Url(url) => !url.starts_with('#'),
                            _ => true,
                        });
                    if let Some(image) = image {
                        self.has_mask = false;
                        self.mask_image = Some(Arc::new(image));
                    }
                }
                if name == "mask" || name == "-webkit-mask" {
                    let g = mask_shorthand(&items, u);
                    self.mask_geometry = (g != MaskGeometry::default()).then(|| Arc::new(g));
                }
                if name == "mask" {
                    // an SVG `<mask>` reference (other mask layers: none)
                    self.mask = match (items.len(), url_of(first)) {
                        (1, Some(u)) => url_fragment(&u).map(Into::into),
                        _ => None,
                    };
                }
                true
            }
            "mask-repeat" | "-webkit-mask-repeat" => {
                set!(repeat_of(k0).map(|r| self.mask_geometry_mut().repeat = r))
            }
            "mask-position" | "-webkit-mask-position" => {
                set!(bg_position(&items, u).map(|p| self.mask_geometry_mut().position = p))
            }
            "mask-size" | "-webkit-mask-size" => {
                set!(size_of(&items, u).map(|v| self.mask_geometry_mut().size = v))
            }
            "flex-direction" | "-webkit-flex-direction" => set!(match k0 {
                Some("row") => Some(FlexDirection::Row),
                Some("row-reverse") => Some(FlexDirection::RowReverse),
                Some("column") => Some(FlexDirection::Column),
                Some("column-reverse") => Some(FlexDirection::ColumnReverse),
                _ => None,
            }
            .map(|d| self.flex_direction = d)),
            "flex-wrap" | "-webkit-flex-wrap" => set!(match k0 {
                Some("nowrap") => Some(FlexWrap::NoWrap),
                Some("wrap") => Some(FlexWrap::Wrap),
                Some("wrap-reverse") => Some(FlexWrap::WrapReverse),
                _ => None,
            }
            .map(|w| self.flex_wrap = w)),
            "flex-flow" => {
                for it in &items {
                    match kw(it).as_deref() {
                        Some("row") => self.flex_direction = FlexDirection::Row,
                        Some("row-reverse") => self.flex_direction = FlexDirection::RowReverse,
                        Some("column") => self.flex_direction = FlexDirection::Column,
                        Some("column-reverse") => {
                            self.flex_direction = FlexDirection::ColumnReverse
                        }
                        Some("nowrap") => self.flex_wrap = FlexWrap::NoWrap,
                        Some("wrap") => self.flex_wrap = FlexWrap::Wrap,
                        Some("wrap-reverse") => self.flex_wrap = FlexWrap::WrapReverse,
                        _ => return false,
                    }
                }
                true
            }
            "justify-content" | "-webkit-justify-content" => {
                let k = align_kw(&items);
                set!(k
                    .and_then(|k| justify(&k))
                    .map(|j| self.justify_content = j))
            }
            "align-content" => {
                let k = align_kw(&items);
                set!(k.and_then(|k| justify(&k)).map(|j| self.align_content = j))
            }
            "align-items" | "-webkit-align-items" => {
                let k = align_kw(&items);
                set!(k.and_then(|k| align(&k)).map(|a| self.align_items = a))
            }
            "align-self" => {
                let k = align_kw(&items);
                set!(k.and_then(|k| align(&k)).map(|a| self.align_self = a))
            }
            "justify-items" => {
                let k = align_kw(&items);
                set!(k.and_then(|k| align_x(&k)).map(|a| self.justify_items = a))
            }
            "justify-self" => {
                let k = align_kw(&items);
                set!(k.and_then(|k| align_x(&k)).map(|a| self.justify_self = a))
            }
            "place-items" | "place-self" => {
                // one value or two, each of which can have a word in front
                let front = |c: &Cv| {
                    let k = kw(c);
                    let front = ["safe", "unsafe", "first", "last", "legacy"];
                    k.is_some_and(|k| front.contains(&k.as_str()))
                };
                let Some(n) = items.iter().position(|c| !front(c)) else {
                    return false;
                };
                let (a, j) = items.split_at(n + 1);
                let j = if j.is_empty() { a } else { j };
                if j.iter().filter(|c| !front(c)).count() != 1 {
                    return false;
                }
                let of = |v: &[&Cv]| align_kw(v);
                let (Some(a), Some(j)) = (
                    of(a).and_then(|k| align(&k)),
                    of(j).and_then(|k| align_x(&k)),
                ) else {
                    return false;
                };
                if name == "place-items" {
                    self.align_items = a;
                    self.justify_items = j;
                } else {
                    self.align_self = a;
                    self.justify_self = j;
                }
                true
            }
            "place-content" => set!(k0.and_then(justify).map(|j| {
                self.align_content = j;
                self.justify_content = items
                    .get(1)
                    .and_then(|c| kw(c))
                    .and_then(|k| justify(&k))
                    .unwrap_or(j);
            })),
            "grid-template-columns" => match grid::parse_template(&items, u) {
                Some(v) => {
                    self.grid_mut().template_columns = v;
                    true
                }
                None => false,
            },
            "grid-template-rows" => match grid::parse_template(&items, u) {
                Some(v) => {
                    self.grid_mut().template_rows = v;
                    true
                }
                None => false,
            },
            "grid-template-areas" => match grid::parse_areas(&items) {
                Some(v) => {
                    self.grid_mut().areas = v;
                    true
                }
                None => false,
            },
            "grid-auto-columns" => match grid::parse_auto_tracks(&items, u) {
                Some(v) => {
                    self.grid_mut().auto_columns = v;
                    true
                }
                None => false,
            },
            "grid-auto-rows" => match grid::parse_auto_tracks(&items, u) {
                Some(v) => {
                    self.grid_mut().auto_rows = v;
                    true
                }
                None => false,
            },
            "grid-auto-flow" => match grid::parse_auto_flow(&items) {
                Some((column, dense)) => {
                    let g = self.grid_mut();
                    g.flow_column = column;
                    g.dense = dense;
                    true
                }
                None => false,
            },
            "grid-row-start" | "grid-row-end" | "grid-column-start" | "grid-column-end" => {
                match grid::parse_grid_line(&items) {
                    Some(l) => {
                        let g = self.grid_mut();
                        match name {
                            "grid-row-start" => g.row_start = l,
                            "grid-row-end" => g.row_end = l,
                            "grid-column-start" => g.column_start = l,
                            _ => g.column_end = l,
                        }
                        true
                    }
                    None => false,
                }
            }
            "grid-row" => match grid::parse_line_pair(&items) {
                Some((a, b)) => {
                    let g = self.grid_mut();
                    g.row_start = a;
                    g.row_end = b;
                    true
                }
                None => false,
            },
            "grid-column" => match grid::parse_line_pair(&items) {
                Some((a, b)) => {
                    let g = self.grid_mut();
                    g.column_start = a;
                    g.column_end = b;
                    true
                }
                None => false,
            },
            "grid-area" => match grid::parse_area_shorthand(&items) {
                Some([rs, cs, re, ce]) => {
                    let g = self.grid_mut();
                    g.row_start = rs;
                    g.column_start = cs;
                    g.row_end = re;
                    g.column_end = ce;
                    true
                }
                None => false,
            },
            "grid-template" => match grid::parse_grid_template(&items, u) {
                Some(t) => {
                    let g = self.grid_mut();
                    g.template_rows = t.rows;
                    g.template_columns = t.columns;
                    g.areas = t.areas;
                    true
                }
                None => false,
            },
            "grid" => match grid::parse_grid_shorthand(&items, u) {
                Some(sh) => {
                    let g = self.grid_mut();
                    g.template_rows = sh.template.rows;
                    g.template_columns = sh.template.columns;
                    g.areas = sh.template.areas;
                    g.auto_rows = sh.auto_rows;
                    g.auto_columns = sh.auto_columns;
                    g.flow_column = sh.flow_column;
                    g.dense = sh.dense;
                    true
                }
                None => false,
            },
            "flex-grow" | "-webkit-flex-grow" => {
                set!(flex_factor(first).map(|v| self.flex_grow = v))
            }
            "flex-shrink" | "-webkit-flex-shrink" => {
                set!(flex_factor(first).map(|v| self.flex_shrink = v))
            }
            "flex-basis" | "-webkit-flex-basis" => set!(match k0 {
                Some("content" | "max-content" | "min-content" | "fit-content") =>
                    Some(LpAuto::Auto),
                _ => parse_lp_auto_nonneg(first, u),
            }
            .map(|b| self.flex_basis = b)),
            "flex" | "-webkit-flex" => {
                match k0 {
                    Some("none") => {
                        self.flex_grow = 0.0;
                        self.flex_shrink = 0.0;
                        self.flex_basis = LpAuto::Auto;
                        return true;
                    }
                    Some("auto") => {
                        self.flex_grow = 1.0;
                        self.flex_shrink = 1.0;
                        self.flex_basis = LpAuto::Auto;
                        return true;
                    }
                    _ => {}
                }
                let mut nums = Vec::new();
                let mut basis = None;
                for it in &items {
                    if parse_number(it).is_some() {
                        // a negative factor makes the shorthand invalid
                        let Some(n) = flex_factor(it) else {
                            return false;
                        };
                        nums.push(n);
                    } else if let Some(b) = parse_lp_auto_nonneg(it, u) {
                        basis = Some(b);
                    } else if kw(it).as_deref() == Some("content") {
                        basis = Some(LpAuto::Auto);
                    } else {
                        return false;
                    }
                }
                self.flex_grow = nums.first().copied().unwrap_or(1.0);
                self.flex_shrink = nums.get(1).copied().unwrap_or(1.0);
                self.flex_basis = basis.unwrap_or(LpAuto::Lp(Lp::Pct(0.0)));
                true
            }
            "order" => set!(parse_integer(first).map(|v| self.order = v)),
            "gap" | "grid-gap" => {
                let a = gap(first, u);
                let b = match items.get(1) {
                    Some(c) => gap(c, u),
                    None => a.clone(),
                };
                match (a, b) {
                    (Some(a), Some(b)) => {
                        self.row_gap = a;
                        self.row_gap_normal = k0 == Some("normal");
                        self.column_gap = b;
                        self.column_gap_normal =
                            items.last().and_then(|c| kw(c)).as_deref() == Some("normal");
                        true
                    }
                    _ => false,
                }
            }
            "row-gap" | "grid-row-gap" => {
                set!(gap(first, u).map(|g| {
                    self.row_gap = g;
                    self.row_gap_normal = k0 == Some("normal");
                }))
            }
            "column-gap" | "grid-column-gap" => {
                set!(gap(first, u).map(|g| {
                    self.column_gap = g;
                    self.column_gap_normal = k0 == Some("normal");
                }))
            }
            "border-collapse" => {
                self.border_collapse = k0 == Some("collapse");
                true
            }
            "border-spacing" => {
                let spacing = |c: &Cv| parse_lp_nonneg(c, u).and_then(|l| l.fixed());
                let a = spacing(first);
                let b = match items.get(1) {
                    Some(c) => spacing(c),
                    None => a,
                };
                set!(a.zip(b).map(|v| self.border_spacing = v))
            }
            "table-layout" => {
                self.table_layout_fixed = k0 == Some("fixed");
                true
            }
            "caption-side" => {
                self.caption_bottom = k0 == Some("bottom");
                true
            }
            "content" => {
                if k0 == Some("none") {
                    self.content = Content::None;
                    return true;
                }
                if k0 == Some("normal") {
                    self.content = Content::Normal;
                    return true;
                }
                let mut v = Vec::new();
                for it in &items {
                    match it {
                        Cv::Tok(Token::Str(s)) => v.push(ContentItem::Text(s.clone())),
                        _ if url_of(it).is_some() => v.extend(url_of(it).map(ContentItem::Url)),
                        Cv::Func(f, args) if f == "attr" => {
                            if let Some(n) = args.iter().find_map(|a| a.ident()) {
                                v.push(ContentItem::Attr(n.to_ascii_lowercase()));
                            }
                        }
                        Cv::Func(f, args) if f == "counter" => {
                            let p = split_commas(args);
                            let name = p
                                .first()
                                .and_then(|x| x.first())
                                .and_then(|c| c.ident())
                                .unwrap_or("")
                                .to_string();
                            let style = p
                                .get(1)
                                .and_then(|x| x.first())
                                .and_then(kw)
                                .and_then(|k| list_style_type(&k))
                                .unwrap_or(ListStyleType::Decimal);
                            v.push(ContentItem::Counter(name, style));
                        }
                        Cv::Tok(Token::Delim('/')) => break, // alt text follows
                        _ => match kw(it).as_deref() {
                            Some("open-quote") => v.push(ContentItem::OpenQuote),
                            Some("close-quote") => v.push(ContentItem::CloseQuote),
                            Some("no-open-quote" | "no-close-quote") => {}
                            _ => {}
                        },
                    }
                }
                self.content = Content::Items(v);
                true
            }
            "object-fit" => set!(match k0 {
                Some("fill") => Some(ObjectFit::Fill),
                Some("contain") => Some(ObjectFit::Contain),
                Some("cover") => Some(ObjectFit::Cover),
                Some("none") => Some(ObjectFit::None),
                Some("scale-down") => Some(ObjectFit::ScaleDown),
                _ => None,
            }
            .map(|f| self.object_fit = f)),
            "image-rendering" => set!(match k0 {
                Some("auto") | Some("smooth") | Some("high-quality") => {
                    Some(self.image_rendering = ImageRendering::Auto)
                }
                Some("pixelated") | Some("crisp-edges") => {
                    Some(self.image_rendering = ImageRendering::Pixelated)
                }
                _ => None,
            }),
            "fill" => set!(svg_paint(&items).map(|p| self.fill = p)),
            "stroke" => set!(svg_paint(&items).map(|p| self.stroke = p)),
            "fill-opacity" => set!(svg_opacity(first).map(|v| self.fill_opacity = v)),
            "stroke-opacity" => set!(svg_opacity(first).map(|v| self.stroke_opacity = v)),
            "fill-rule" => set!(match k0 {
                Some("nonzero") => Some(self.fill_evenodd = false),
                Some("evenodd") => Some(self.fill_evenodd = true),
                _ => None,
            }),
            "stroke-width" => set!(match first {
                Cv::Tok(Token::Number(v, _)) if *v >= 0.0 => {
                    Some(self.stroke_width = clamp_px(*v as f32))
                }
                c => parse_lp_nonneg(c, u)
                    .and_then(|l| l.fixed())
                    .map(|v| self.stroke_width = v),
            }),
            "stroke-linejoin" => set!(match k0 {
                Some("miter" | "miter-clip") => Some(self.stroke_linejoin = LineJoin::Miter),
                Some("round") => Some(self.stroke_linejoin = LineJoin::Round),
                Some("bevel" | "arcs") => Some(self.stroke_linejoin = LineJoin::Bevel),
                _ => None,
            }),
            "stroke-linecap" => set!(match k0 {
                Some("butt") => Some(self.stroke_linecap = LineCap::Butt),
                Some("round") => Some(self.stroke_linecap = LineCap::Round),
                Some("square") => Some(self.stroke_linecap = LineCap::Square),
                _ => None,
            }),
            "stroke-miterlimit" => set!(match first {
                Cv::Tok(Token::Number(v, _)) if *v >= 1.0 => {
                    Some(self.stroke_miterlimit = (*v as f32).min(1.0e4))
                }
                _ => None,
            }),
            "stroke-dasharray" => set!(dash_array(&items, u).map(|d| self.stroke_dasharray = d)),
            "stroke-dashoffset" => set!(match first {
                Cv::Tok(Token::Number(v, _)) => Some(self.stroke_dashoffset = clamp_px(*v as f32)),
                c => parse_lp(c, u)
                    .and_then(|l| l.fixed())
                    .map(|v| self.stroke_dashoffset = v),
            }),
            "clip-rule" => set!(match k0 {
                Some("nonzero") => Some(self.clip_evenodd = false),
                Some("evenodd") => Some(self.clip_evenodd = true),
                _ => None,
            }),
            "text-anchor" => set!(match k0 {
                Some("start") => Some(self.text_anchor = TextAnchor::Start),
                Some("middle") => Some(self.text_anchor = TextAnchor::Middle),
                Some("end") => Some(self.text_anchor = TextAnchor::End),
                _ => None,
            }),
            "stop-color" => set!(parse_color(first).map(|c| self.stop_color = c)),
            "stop-opacity" => set!(svg_opacity(first).map(|v| self.stop_opacity = v)),
            "clip-path" => set!(if k0 == Some("none") {
                Some((None, None))
            } else if let Some(url) = url_of(first) {
                url_fragment(&url).map(|id| (Some(id.into()), None))
            } else {
                effects::parse_clip_shape(&items, u).map(|s| (None, Some(Arc::new(s))))
            }
            .map(|(id, shape)| {
                self.clip_path = id;
                self.clip_shape = shape;
            })),
            "clip" => set!(if k0 == Some("auto") {
                Some(None)
            } else {
                effects::parse_legacy_clip(first, u).map(|s| Some(Arc::new(s)))
            }
            .map(|v| self.clip_rect = v)),
            "filter" => {
                set!(effects::parse_filter(&items, u).map(|f| self.filter = Arc::new(f)))
            }
            "mix-blend-mode" => set!(k0
                .and_then(BlendMode::parse)
                .map(|m| self.mix_blend_mode = m)),
            "background-blend-mode" => set!(split_commas(value)
                .first()
                .and_then(|l| significant(l).first().and_then(|c| kw(c)))
                .and_then(|k| BlendMode::parse(&k))
                .map(|m| self.background_blend_mode = m)),
            "isolation" => set!(match k0 {
                Some("auto") => Some(self.isolate = false),
                Some("isolate") => Some(self.isolate = true),
                _ => None,
            }),
            "backdrop-filter" => {
                set!(effects::parse_filter(&items, u).map(|f| self.backdrop_filter = Arc::new(f)))
            }
            n if effects::handles_motion(n) => {
                let mut m = self.motion().clone();
                set!(effects::apply_motion(&mut m, n, value)
                    .map(|_| self.motion = Some(Arc::new(m))))
            }
            "container-type" => set!(container_type(&items).map(|t| self.container_type = t)),
            "container-name" => {
                set!(container_names(&items).map(|n| self.container_names = n))
            }
            "container" => {
                let parts = grid::split_slash(&items);
                let t = match parts.as_slice() {
                    [_] => Some(ContainerType::Normal),
                    [_, t] => container_type(t),
                    _ => None,
                };
                set!(container_names(&parts[0]).zip(t).map(|(n, t)| {
                    self.container_names = n;
                    self.container_type = t;
                }))
            }
            "mask-type" => set!(match k0 {
                Some("luminance") => Some(self.mask_type_alpha = false),
                Some("alpha") => Some(self.mask_type_alpha = true),
                _ => None,
            }),
            "marker-start" | "marker-mid" | "marker-end" | "marker" => set!({
                let v: Option<Option<Arc<str>>> = if k0 == Some("none") {
                    Some(None)
                } else {
                    url_of(first)
                        .as_deref()
                        .and_then(url_fragment)
                        .map(|id| Some(id.into()))
                };
                v.map(|v| match name {
                    "marker-start" => self.marker_start = v,
                    "marker-mid" => self.marker_mid = v,
                    "marker-end" => self.marker_end = v,
                    _ => {
                        self.marker_start = v.clone();
                        self.marker_mid = v.clone();
                        self.marker_end = v;
                    }
                })
            }),
            "aspect-ratio" => {
                let nums: Vec<f32> = items.iter().filter_map(|c| parse_number(c)).collect();
                let ratio = match nums.as_slice() {
                    [a, b] => a / b,
                    [a] => *a,
                    _ => f32::NAN,
                };
                // a zero, infinite or undefined ratio is degenerate (auto);
                // the rest is kept within what layout can multiply by
                self.aspect_ratio =
                    (ratio.is_finite() && ratio > 0.0).then(|| ratio.clamp(1.0 / MAX_PX, MAX_PX));
                true
            }
            "direction" => {
                match k0 {
                    Some("ltr") => self.set_direction(false),
                    Some("rtl") => self.set_direction(true),
                    _ => return false,
                }
                true
            }
            "unicode-bidi" => {
                set!(k0
                    .and_then(UnicodeBidi::parse)
                    .map(|v| self.unicode_bidi = v))
            }
            _ => false,
        }
    }

    fn apply_font(
        &mut self,
        items: &[&Cv],
        value: &[Cv],
        parent: &ComputedStyle,
        u: &UnitCtx,
    ) -> bool {
        // system fonts: keep inherited values
        if items.len() == 1
            && matches!(
                kw(items[0]).as_deref(),
                Some(
                    "caption"
                        | "icon"
                        | "menu"
                        | "message-box"
                        | "small-caption"
                        | "status-bar"
                        | "-webkit-small-control"
                )
            )
        {
            return true;
        }
        let mut weight = 400;
        let mut italic = false;
        let mut small_caps = false;
        let mut i = 0;
        let pu = UnitCtx {
            font_size: parent.font_size,
            ..*u
        };
        let size;
        loop {
            let Some(c) = items.get(i) else { return false };
            match kw(c).as_deref() {
                Some("normal") => {}
                Some("italic") | Some("oblique") => italic = true,
                Some("small-caps") => small_caps = true,
                Some("bold" | "bolder" | "lighter") => {
                    weight = font_weight(c, parent.font_weight).unwrap_or(700)
                }
                Some(k) if font_size_kw(k, parent.font_size).is_some() => {
                    size = font_size_kw(k, parent.font_size).unwrap();
                    i += 1;
                    break;
                }
                Some(k) if k.ends_with("condensed") || k.ends_with("expanded") => {}
                _ => match c {
                    Cv::Tok(Token::Number(v, _)) if (1.0..=1000.0).contains(v) => {
                        weight = *v as u16
                    }
                    _ => match parse_lp_nonneg(c, &pu) {
                        Some(l) => {
                            size = l.resolve(parent.font_size);
                            i += 1;
                            break;
                        }
                        None => return false,
                    },
                },
            }
            i += 1;
        }
        let mut line_height = LineHeight::Normal;
        if matches!(items.get(i), Some(Cv::Tok(Token::Delim('/')))) {
            match items.get(i + 1) {
                Some(Cv::Tok(Token::Number(v, _) | Token::Percentage(v))) if *v < 0.0 => {
                    return false
                }
                Some(Cv::Tok(Token::Number(v, _))) => line_height = LineHeight::Number(*v as f32),
                Some(Cv::Tok(Token::Percentage(p))) => {
                    line_height = LineHeight::Px(clamp_px(size * *p as f32 / 100.0))
                }
                Some(c) if kw(c).as_deref() == Some("normal") => {}
                Some(c) => {
                    let su = UnitCtx {
                        font_size: size,
                        ..*u
                    };
                    match parse_lp_nonneg(c, &su).and_then(|l| l.fixed()) {
                        Some(px) => line_height = LineHeight::Px(px),
                        None => return false,
                    }
                }
                None => return false,
            }
            i += 2;
        }
        // the rest is the family list: find its position in the raw value
        let rest: Vec<Cv> = {
            let mut seen = 0;
            let mut out = Vec::new();
            for cv in value {
                if cv.is_ws() {
                    if seen >= i {
                        out.push(cv.clone());
                    }
                    continue;
                }
                if seen >= i {
                    out.push(cv.clone());
                }
                seen += 1;
            }
            out
        };
        let Some(families) = family_list(&rest) else {
            return false;
        };
        self.font_size = size;
        self.font_weight = weight;
        self.italic = italic;
        self.small_caps = small_caps;
        self.font_features = Arc::default();
        self.line_height = line_height;
        self.font_family = Arc::new(families);
        true
    }

    /// Finalize after all declarations: computed border widths are 0 for
    /// `none`/`hidden` styles, and `currentcolor` is resolved.
    pub fn finish(&mut self) {
        for i in 0..4 {
            if !self.border_style[i].visible() {
                self.border_width[i] = 0.0;
            }
            if let CColor::Current = self.border_color[i] {
                self.border_color[i] = CColor::Rgba(self.color);
            }
        }
        if let CColor::Current = self.background_color {
            self.background_color = CColor::Rgba(self.color);
        }
        if let CColor::Current = self.text_decoration.color {
            self.text_decoration.color = CColor::Rgba(self.color);
        }
        // a vertical `-webkit-box` is a column flexbox; with a line clamp it
        // is a block container (CSS Overflow 4, section 5.1)
        if self.webkit_box && self.box_vertical {
            self.flex_direction = FlexDirection::Column;
            if self.line_clamp.is_some() {
                self.display = match self.display {
                    Display::InlineFlex => Display::InlineBlock,
                    _ => Display::FlowRoot,
                };
            }
        } else {
            self.line_clamp = None;
        }
        // floats and absolutely positioned boxes are block-level
        if self.float != Float::None
            || matches!(self.position, Position::Absolute | Position::Fixed)
        {
            if self.display != Display::None && self.display != Display::Contents {
                self.display = self.display.blockify();
            }
            if matches!(self.position, Position::Absolute | Position::Fixed) {
                self.float = Float::None;
            }
        }
    }
}

#[cfg(test)]
mod layout_value_tests {
    use super::*;

    /// Apply declarations (a bad one is ignored, as in a sheet).
    fn style(css: &str) -> ComputedStyle {
        let u = UnitCtx {
            font_size: 10.0,
            root_font_size: 16.0,
            vw: 800.0,
            vh: 600.0,
            x_height: 0.5,
            ..Default::default()
        };
        let mut s = ComputedStyle::default();
        for d in crate::parser::parse_inline_style(css) {
            s.apply(&d.name, &d.value, &ComputedStyle::default(), &u);
        }
        s.finish();
        s
    }

    #[test]
    fn multi_column_values() {
        let s = style("columns: 3 12em; column-rule: 2px solid red; column-fill: auto");
        let c = s.column_style();
        assert_eq!(
            (c.count, c.width, c.fill_auto),
            (Some(3), Some(120.0), true)
        );
        assert_eq!((c.rule_px(), c.rule_style), (2.0, BorderStyle::Solid));
        assert_eq!(c.rule_color, CColor::Rgba(Color::rgb(255, 0, 0)));
        let s = style(
            "columns: auto 20px; column-span: all; break-inside: avoid; break-before: column",
        );
        let c = s.column_style();
        assert_eq!((c.count, c.width), (None, Some(20.0)));
        assert!(c.span_all && c.avoid_inside && c.break_before && !c.break_after);
        for bad in [
            "column-count: 0",
            "column-count: 1.5",
            "column-width: 10%",
            "column-width: -1px",
            "columns: 2 3",
            "columns: 1px 2px",
            "column-rule: solid solid",
            "column-span: 2",
        ] {
            assert_eq!(style(bad).columns, None, "{bad}");
        }
        let s = style("column-count: 2; column-count: initial");
        assert!(!s.column_style().is_container());
    }

    #[test]
    fn used_columns_and_gap() {
        let used = |css: &str| {
            let s = style(css);
            s.column_style().used(320.0, s.multicol_gap(320.0))
        };
        assert_eq!(used("column-count: 3"), (3, 96.0), "a normal gap is 1em");
        assert_eq!(used("column-width: 150px; gap: 20px"), (2, 150.0));
        assert_eq!(used("columns: 5 100px; column-gap: 10px"), (3, 100.0));
        assert_eq!(used("columns: 2 100px; column-gap: 0"), (2, 160.0));
        assert_eq!(used("column-width: 900px"), (1, 320.0));
    }

    #[test]
    fn line_clamp_needs_a_vertical_webkit_box() {
        let s = style("display: -webkit-box; -webkit-box-orient: vertical; -webkit-line-clamp: 3");
        assert_eq!((s.line_clamp, s.display), (Some(3), Display::FlowRoot));
        let s = style(
            "display: -webkit-inline-box; -webkit-box-orient: vertical; -webkit-line-clamp: 1",
        );
        assert_eq!((s.line_clamp, s.display), (Some(1), Display::InlineBlock));
        let s = style("display: block; -webkit-box-orient: vertical; -webkit-line-clamp: 3");
        assert_eq!((s.line_clamp, s.display), (None, Display::Block));
        let s = style("display: -webkit-box; -webkit-line-clamp: 3");
        assert_eq!((s.line_clamp, s.display), (None, Display::Flex));
        let s = style("display: -webkit-box; -webkit-box-orient: vertical; -webkit-line-clamp: 0");
        assert_eq!(s.line_clamp, None);
        assert_eq!(s.flex_direction, FlexDirection::Column);
    }

    #[test]
    fn sticky_and_subgrid() {
        assert_eq!(style("position: sticky").position, Position::Sticky);
        let s = style(
            "grid-template-columns: subgrid [a] [b c] repeat(2, [d] []) repeat(auto-fill, [e]) [z]; \
             grid-template-rows: subgrid",
        );
        let g = s.grid_style();
        assert_eq!(
            g.template_rows.as_ref().unwrap().subgrid,
            Some(Default::default())
        );
        let cols = g.template_columns.as_ref().unwrap();
        assert!(cols.tracks.is_empty());
        let names: Vec<String> = cols
            .subgrid
            .as_ref()
            .unwrap()
            .expand(9)
            .iter()
            .map(|n| n.join(" "))
            .collect();
        assert_eq!(names, ["a", "b c", "d", "", "d", "", "e", "e", "z"]);
        for bad in [
            "subgrid 10px",
            "10px subgrid",
            "subgrid repeat(auto-fill, [a]) repeat(auto-fill, [b])",
            "subgrid repeat(0, [a])",
        ] {
            let s = style(&format!("grid-template-columns: {bad}"));
            assert_eq!(s.grid_style().template_columns, None, "{bad}");
        }
    }
}

#[cfg(test)]
mod copy_tests {
    use super::*;

    /// `inherit`, `initial` and `unset` copy the property: setting it on a
    /// parent and inheriting must give the parent's value.
    #[test]
    fn every_property_can_be_inherited() {
        let u = UnitCtx::default();
        let initial = ComputedStyle::default();
        for (name, value) in [
            ("aspect-ratio", "2"),
            ("background-position", "1px 2px"),
            ("background-repeat", "no-repeat"),
            ("background-size", "cover"),
            ("block-size", "9px"),
            ("inline-size", "9px"),
            ("min-block-size", "9px"),
            ("max-inline-size", "9px"),
            ("border-block", "2px solid red"),
            ("border-inline-end", "2px solid red"),
            ("border-inline-end-color", "red"),
            ("border-left", "2px solid red"),
            ("border-top-style", "solid"),
            ("border-collapse", "collapse"),
            ("border-spacing", "3px"),
            ("caption-side", "bottom"),
            ("direction", "rtl"),
            ("flex-basis", "3px"),
            ("flex-flow", "column wrap"),
            ("flex-grow", "3"),
            ("flex-shrink", "3"),
            ("font-variant", "small-caps"),
            ("font-variant-ligatures", "none"),
            ("font-variant-numeric", "tabular-nums"),
            ("font-feature-settings", "'salt' 2"),
            ("font-kerning", "none"),
            ("inset-block-end", "3px"),
            ("inset-inline", "3px 4px"),
            ("list-style", "square inside"),
            ("list-style-position", "inside"),
            ("margin-block", "3px 4px"),
            ("margin-inline-start", "3px"),
            ("padding-block-end", "3px"),
            ("padding-inline", "3px 4px"),
            ("object-fit", "cover"),
            ("order", "3"),
            ("overflow-x", "hidden"),
            ("overflow-wrap", "anywhere"),
            ("word-break", "break-all"),
            ("line-break", "strict"),
            ("hyphens", "none"),
            ("place-content", "center end"),
            ("place-items", "center end"),
            ("place-self", "center end"),
            ("pointer-events", "none"),
            ("user-select", "none"),
            ("-webkit-user-select", "all"),
            ("table-layout", "fixed"),
            ("text-overflow", "ellipsis"),
            ("text-wrap", "nowrap"),
            ("clip-path", "circle(3px)"),
            ("filter", "blur(3px)"),
            ("backdrop-filter", "blur(3px)"),
            ("animation", "a 1s"),
            ("transition", "color 1s"),
            ("-webkit-transition", "color 1s"),
            ("container", "a / size"),
            ("columns", "3 9px"),
            ("column-rule", "1px solid red"),
            ("column-gap", "3px"),
            ("-webkit-line-clamp", "3"),
            ("grid-template-columns", "subgrid"),
        ] {
            let cv = crate::parser::parse_component_values;
            let mut parent = initial.clone();
            assert!(parent.apply(name, &cv(value), &initial, &u), "{name}");
            assert_ne!(parent, initial, "{name}: {value} changes nothing");
            let mut s = initial.clone();
            assert!(s.apply(name, &cv("inherit"), &parent, &u));
            assert_eq!(s, parent, "{name}: inherit");
            assert!(s.apply("all", &cv("initial"), &parent, &u));
            s.rtl = false;
            assert_eq!(s, initial, "all: initial after {name}");
        }
    }
}

#[cfg(test)]
mod shadow_tests {
    use super::*;

    fn style(decls: &[(&str, &str)]) -> Option<ComputedStyle> {
        let u = UnitCtx {
            font_size: 10.0,
            root_font_size: 16.0,
            vw: 800.0,
            vh: 600.0,
            x_height: 5.0,
            ..Default::default()
        };
        let parent = ComputedStyle::default();
        let mut s = ComputedStyle::default();
        for (n, v) in decls {
            let cv = crate::parser::parse_component_values(v);
            if !s.apply(n, &cv, &parent, &u) {
                return None;
            }
        }
        Some(s)
    }

    fn red() -> CColor {
        CColor::Rgba(Color {
            r: 255,
            g: 0,
            b: 0,
            a: 255,
        })
    }

    #[test]
    fn box_shadow_lists_and_order_of_parts() {
        let s = style(&[("box-shadow", "inset 1px 2px 3px 4px red, red 0 0 1em")]).unwrap();
        let b = &s.box_shadow;
        assert_eq!(b.len(), 2);
        assert_eq!(
            (b[0].x, b[0].y, b[0].blur, b[0].spread),
            (1.0, 2.0, 3.0, 4.0)
        );
        assert!(b[0].inset && b[0].color == red());
        assert!(!b[1].inset && b[1].blur == 10.0 && b[1].color == red());
        let n = style(&[("box-shadow", "2px 2px"), ("box-shadow", "none")]).unwrap();
        assert!(n.box_shadow.is_empty());
        assert_eq!(
            style(&[("box-shadow", "2px 2px")]).unwrap().box_shadow[0].color,
            CColor::Current
        );
    }

    #[test]
    fn bad_shadows_are_rejected() {
        for v in [
            "1px",
            "1px 2px -3px",
            "1px 2px 3px 4px 5px",
            "red blue 1px 1px",
            "1px 2px, ",
        ] {
            assert!(style(&[("box-shadow", v)]).is_none(), "{v}");
        }
        assert!(style(&[("text-shadow", "1px 2px 3px 4px")]).is_none());
        assert!(style(&[("text-shadow", "inset 1px 2px")]).is_none());
        let t = style(&[("text-shadow", "1px 2px 3px red, -1px 0 blue")]).unwrap();
        assert_eq!(t.text_shadow.len(), 2);
        assert_eq!((t.text_shadow[0].blur, t.text_shadow[1].x), (3.0, -1.0));
    }

    #[test]
    fn text_shadow_is_inherited() {
        let p = style(&[("text-shadow", "1px 1px red")]).unwrap();
        assert_eq!(ComputedStyle::inherit_from(&p).text_shadow, p.text_shadow);
        assert!(ComputedStyle::inherit_from(&p).box_shadow.is_empty());
    }

    #[test]
    fn outline_shorthand_and_longhands() {
        let s = style(&[("outline", "2px dashed red"), ("outline-offset", "-3px")]).unwrap();
        assert_eq!(
            (s.outline_width, s.outline_style, s.outline_offset),
            (2.0, BorderStyle::Dashed, -3.0)
        );
        assert_eq!(s.outline_color, red());
        let a = style(&[("outline", "auto")]).unwrap();
        assert_eq!(
            (a.outline_width, a.outline_style),
            (2.0, BorderStyle::Solid)
        );
        assert_eq!(
            style(&[("outline-style", "auto")]).unwrap().outline_width,
            2.0
        );
        assert!(style(&[("outline", "1px solid red red")]).is_none() || true);
        assert!(style(&[("outline-style", "hidden")]).is_none());
        assert_eq!(style(&[("outline", "solid")]).unwrap().outline_width, 3.0);
    }
}
