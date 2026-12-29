//! `CanvasRenderingContext2D`: its methods and properties, which
//! `canvas.js` puts on the prototypes. The path methods serve `Path2D` too.

use cs_css::parser::parse_component_values;
use cs_css::values::{parse_color, significant, CColor};
use cs_css::ComputedStyle;
use cs_font::FontDb;
use cs_gfx::canvas2d_paint::GradientShape;
use cs_gfx::raster::Poly;
use cs_gfx::FillRule;
use kelp::{Call, ErrKind, JsResult, NativeFn};

use super::text::{Align, Baseline, Direction, Line};
use super::*;
use crate::js::host;
use crate::js::natives::{arg_node, arg_num, arg_str, dom_err, flush, node_of, nums, page_mut};

/// Colours remembered by [`parse_css_color`].
const MAX_COLORS: usize = 512;
/// Entries of a dash list.
const MAX_DASH: usize = 1 << 12;
/// Stops of one gradient.
const MAX_STOPS: usize = 1 << 12;

/// (in error messages)
const NAME: &str = "CanvasRenderingContext2D";

// ------------------------------------------------------------ helpers

fn illegal<T>(vm: &mut Vm) -> Result<T, Value> {
    vm.type_error("Illegal invocation")
}

/// The canvas behind `this`, a context.
pub(super) fn this_canvas(vm: &mut Vm, c: &Call) -> Result<CanvasRc, Value> {
    match host_ref::<CtxRef>(vm, &c.this) {
        Some(r) => Ok(r.0.clone()),
        None => illegal(vm),
    }
}

pub(super) fn too_few(vm: &mut Vm, name: &str, want: usize, got: usize) -> JsResult {
    let s = if want == 1 { "" } else { "s" };
    vm.type_error(format!(
        "Failed to execute '{name}' on '{NAME}': {want} argument{s} required, but only {got} present."
    ))
}

/// The first `N` arguments as numbers; `None` when one isn't finite, in
/// which case the drawing methods do nothing.
fn finite<const N: usize>(vm: &mut Vm, c: &Call, name: &str) -> Result<Option<[f64; N]>, Value> {
    if c.args.len() < N {
        too_few(vm, name, N, c.args.len())?;
    }
    let mut out = [0.0; N];
    for (i, o) in out.iter_mut().enumerate() {
        *o = match c.args[i] {
            Value::Num(v) => v,
            _ => arg_num(vm, c, i)?,
        };
    }
    Ok(out.iter().all(|v| v.is_finite()).then_some(out))
}

pub(super) fn fonts(vm: &mut Vm) -> Arc<FontDb> {
    let env = host(vm).env.as_ref();
    FontDb::real(&env.expect("environment lent to the VM").fonts)
}

/// `fonts` and the page's web fonts. Text that needs one that isn't loaded
/// has it fetched, for the next drawing.
fn text_fonts(vm: &mut Vm) -> Arc<FontDb> {
    let system = fonts(vm);
    page_mut(vm).fonts.db(&system)
}

/// A number property of an object; `None` when it is undefined.
fn field(vm: &mut Vm, o: &Value, name: &str) -> Result<Option<f64>, Value> {
    match vm.get_str(o, name)? {
        Value::Undefined => Ok(None),
        v => vm.to_number(&v).map(Some),
    }
}

/// A `DOMMatrix2DInit` (undefined: the identity); `None` when it isn't
/// finite.
pub(super) fn matrix_arg(vm: &mut Vm, v: &Value) -> Result<Option<Tf>, Value> {
    if v.is_nullish() {
        return Ok(Some(Tf::ID));
    }
    if v.as_obj().is_none() {
        return vm.type_error("The provided value is not of type 'DOMMatrixInit'.");
    }
    let mut m = [0.0; 6];
    let names = [
        ("a", "m11", 1.0),
        ("b", "m12", 0.0),
        ("c", "m21", 0.0),
        ("d", "m22", 1.0),
        ("e", "m41", 0.0),
        ("f", "m42", 0.0),
    ];
    for (o, (short, long, default)) in m.iter_mut().zip(names) {
        *o = match field(vm, v, short)? {
            Some(x) => x,
            None => field(vm, v, long)?.unwrap_or(default),
        };
    }
    let [a, b, c, d, e, f] = m;
    let t = Tf { a, b, c, d, e, f };
    Ok(t.is_finite().then_some(t))
}

/// A colour as the canvas serializes it.
fn color_text(c: Color) -> String {
    if c.a == 255 {
        return format!("#{:02x}{:02x}{:02x}", c.r, c.g, c.b);
    }
    // two decimals when they tell the value apart, else three
    let a = c.a as f64 / 255.0;
    let two = (a * 100.0).round() / 100.0;
    let a = if (two * 255.0).round() == c.a as f64 {
        two
    } else {
        (a * 1000.0).round() / 1000.0
    };
    format!("rgba({}, {}, {}, {a})", c.r, c.g, c.b)
}

/// A CSS colour; `None` when it isn't one. `currentcolor` is the canvas
/// element's.
fn parse_css_color(vm: &mut Vm, s: &str, node: Option<NodeId>) -> Option<Color> {
    if let Some(&c) = page_mut(vm).canvases.colors.get(s) {
        return Some(c);
    }
    if s.len() > 1024 {
        return None;
    }
    let cvs = parse_component_values(s);
    let [cv] = significant(&cvs)[..] else {
        return None;
    };
    let conv = |c: cs_css::values::Color| Color {
        r: c.r,
        g: c.g,
        b: c.b,
        a: c.a,
    };
    match parse_color(cv)? {
        CColor::Rgba(c) => {
            let c = conv(c);
            let colors = &mut page_mut(vm).canvases.colors;
            if colors.len() >= MAX_COLORS {
                colors.clear();
            }
            colors.insert(s.to_string(), c);
            Some(c)
        }
        CColor::Current => {
            flush(vm);
            let styles = page_mut(vm).styles.as_ref();
            let st = node.and_then(|n| styles?.get(n));
            Some(st.map_or(Color::BLACK, |s| conv(s.color)))
        }
    }
}

// ------------------------------------------------------------ state

fn save(vm: &mut Vm, c: &Call) -> JsResult {
    let cv = this_canvas(vm, c)?;
    let mut cv = cv.borrow_mut();
    if cv.saved.len() < MAX_SAVED {
        cs_mem::check_push(&cv.saved);
        let st = cv.state.clone();
        cv.saved.push(st);
    }
    Ok(Value::Undefined)
}

fn restore(vm: &mut Vm, c: &Call) -> JsResult {
    let cv = this_canvas(vm, c)?;
    let mut cv = cv.borrow_mut();
    if let Some(st) = cv.saved.pop() {
        cv.state = st;
    }
    Ok(Value::Undefined)
}

fn reset(vm: &mut Vm, c: &Call) -> JsResult {
    let cv = this_canvas(vm, c)?;
    {
        let mut cv = cv.borrow_mut();
        if let Some(h) = &mut cv.held {
            h.pix.data.fill(0);
        }
        cv.reset_state();
    }
    touched(vm, &cv);
    Ok(Value::Undefined)
}

/// Apply `t` before the current transform.
fn concat(cv: &CanvasRc, t: Tf) -> JsResult {
    let st = &mut cv.borrow_mut().state;
    let t = st.tf.then_after(t);
    if t.is_finite() {
        st.tf = t;
    }
    Ok(Value::Undefined)
}

fn scale(vm: &mut Vm, c: &Call) -> JsResult {
    let cv = this_canvas(vm, c)?;
    match finite(vm, c, "scale")? {
        Some([x, y]) => concat(&cv, Tf::scale(x, y)),
        None => Ok(Value::Undefined),
    }
}

fn rotate(vm: &mut Vm, c: &Call) -> JsResult {
    let cv = this_canvas(vm, c)?;
    match finite(vm, c, "rotate")? {
        Some([a]) => {
            let (s, k) = f64::sin_cos(a);
            let t = Tf {
                a: k,
                b: s,
                c: -s,
                d: k,
                ..Tf::ID
            };
            concat(&cv, t)
        }
        None => Ok(Value::Undefined),
    }
}

fn translate(vm: &mut Vm, c: &Call) -> JsResult {
    let cv = this_canvas(vm, c)?;
    match finite(vm, c, "translate")? {
        Some([x, y]) => concat(&cv, Tf::translate(x, y)),
        None => Ok(Value::Undefined),
    }
}

fn transform(vm: &mut Vm, c: &Call) -> JsResult {
    let cv = this_canvas(vm, c)?;
    match finite(vm, c, "transform")? {
        Some([a, b, c, d, e, f]) => concat(&cv, Tf { a, b, c, d, e, f }),
        None => Ok(Value::Undefined),
    }
}

fn set_transform(vm: &mut Vm, c: &Call) -> JsResult {
    let cv = this_canvas(vm, c)?;
    let t = if c.args.len() < 2 {
        matrix_arg(vm, &c.arg(0))?
    } else {
        finite(vm, c, "setTransform")?.map(|[a, b, c, d, e, f]| Tf { a, b, c, d, e, f })
    };
    if let Some(t) = t {
        cv.borrow_mut().state.tf = t;
    }
    Ok(Value::Undefined)
}

fn reset_transform(vm: &mut Vm, c: &Call) -> JsResult {
    this_canvas(vm, c)?.borrow_mut().state.tf = Tf::ID;
    Ok(Value::Undefined)
}

/// `ctxTransform.call(ctx) -> [a, b, c, d, e, f]`.
fn n_transform(vm: &mut Vm, c: &Call) -> JsResult {
    let t = this_canvas(vm, c)?.borrow().state.tf;
    Ok(nums(vm, &affine(&t)))
}

fn set_line_dash(vm: &mut Vm, c: &Call) -> JsResult {
    let cv = this_canvas(vm, c)?;
    if c.args.is_empty() {
        return too_few(vm, "setLineDash", 1, 0);
    }
    let list = c.arg(0);
    if list.as_obj().is_none() {
        return vm.type_error(format!(
            "Failed to execute 'setLineDash' on '{NAME}': The provided value cannot be converted to a sequence."
        ));
    }
    let n = vm.length_of(&list)?.min(MAX_DASH);
    let mut dash = Vec::with_capacity(n * 2);
    for i in 0..n {
        let v = vm.get_elem(&list, &Value::Num(i as f64))?;
        dash.push(vm.to_number(&v)?);
    }
    if dash.iter().any(|v| !v.is_finite() || *v < 0.0) {
        return Ok(Value::Undefined);
    }
    if n % 2 == 1 {
        dash.extend_from_within(..);
    }
    cv.borrow_mut().state.line.dash = dash;
    Ok(Value::Undefined)
}

fn get_line_dash(vm: &mut Vm, c: &Call) -> JsResult {
    let dash = this_canvas(vm, c)?.borrow().state.line.dash.clone();
    Ok(nums(vm, &dash))
}

/// The getter and setter of a number that must pass `$ok`.
macro_rules! number {
    ($get:ident, $set:ident, $($field:tt).+, $ok:expr) => {
        fn $get(vm: &mut Vm, c: &Call) -> JsResult {
            Ok(Value::Num(this_canvas(vm, c)?.borrow().state.$($field).+))
        }
        fn $set(vm: &mut Vm, c: &Call) -> JsResult {
            let cv = this_canvas(vm, c)?;
            let v = arg_num(vm, c, 0)?;
            let ok: fn(f64) -> bool = $ok;
            if v.is_finite() && ok(v) {
                cv.borrow_mut().state.$($field).+ = v;
            }
            Ok(Value::Undefined)
        }
    };
}

number!(get_alpha, set_alpha, alpha, |v| (0.0..=1.0).contains(&v));
number!(get_line_width, set_line_width, line.width, |v| v > 0.0);
number!(get_miter, set_miter, line.miter, |v| v > 0.0);
number!(get_dash_offset, set_dash_offset, line.dash_offset, |_| true);
number!(get_blur, set_blur, blur, |v| v >= 0.0);
number!(get_shadow_x, set_shadow_x, offset.0, |_| true);
number!(get_shadow_y, set_shadow_y, offset.1, |_| true);

/// The getter and setter of a keyword; other values are ignored.
macro_rules! keyword {
    ($get:ident, $set:ident, $($field:tt).+, $table:expr) => {
        fn $get(vm: &mut Vm, c: &Call) -> JsResult {
            let v = this_canvas(vm, c)?.borrow().state.$($field).+;
            let name = $table.iter().find(|(_, x)| *x == v).map_or("", |(n, _)| *n);
            Ok(Value::str(name))
        }
        fn $set(vm: &mut Vm, c: &Call) -> JsResult {
            let cv = this_canvas(vm, c)?;
            let v = arg_str(vm, c, 0)?;
            if let Some((_, x)) = $table.iter().find(|(n, _)| *n == v) {
                cv.borrow_mut().state.$($field).+ = *x;
            }
            Ok(Value::Undefined)
        }
    };
}

const CAPS: [(&str, LineCap); 3] = [
    ("butt", LineCap::Butt),
    ("round", LineCap::Round),
    ("square", LineCap::Square),
];
const JOINS: [(&str, LineJoin); 3] = [
    ("miter", LineJoin::Miter),
    ("round", LineJoin::Round),
    ("bevel", LineJoin::Bevel),
];
const ALIGNS: [(&str, Align); 5] = [
    ("start", Align::Start),
    ("end", Align::End),
    ("left", Align::Left),
    ("right", Align::Right),
    ("center", Align::Center),
];
const BASELINES: [(&str, Baseline); 6] = [
    ("top", Baseline::Top),
    ("hanging", Baseline::Hanging),
    ("middle", Baseline::Middle),
    ("alphabetic", Baseline::Alphabetic),
    ("ideographic", Baseline::Ideographic),
    ("bottom", Baseline::Bottom),
];
const DIRECTIONS: [(&str, Direction); 3] = [
    ("inherit", Direction::Inherit),
    ("ltr", Direction::Ltr),
    ("rtl", Direction::Rtl),
];
const QUALITIES: [(&str, usize); 3] = [("low", 0), ("medium", 1), ("high", 2)];

keyword!(get_cap, set_cap, line.cap, CAPS);
keyword!(get_join, set_join, line.join, JOINS);
keyword!(get_align, set_align, text.align, ALIGNS);
keyword!(get_baseline, set_baseline, text.baseline, BASELINES);
keyword!(get_direction, set_direction, text.direction, DIRECTIONS);
keyword!(get_quality, set_quality, quality, QUALITIES);

fn get_op(vm: &mut Vm, c: &Call) -> JsResult {
    Ok(Value::str(this_canvas(vm, c)?.borrow().state.op.name()))
}

fn set_op(vm: &mut Vm, c: &Call) -> JsResult {
    let cv = this_canvas(vm, c)?;
    let v = arg_str(vm, c, 0)?;
    if let Some(op) = BlendOp::parse(&v) {
        cv.borrow_mut().state.op = op;
    }
    Ok(Value::Undefined)
}

fn get_smooth(vm: &mut Vm, c: &Call) -> JsResult {
    Ok(Value::Bool(this_canvas(vm, c)?.borrow().state.smooth))
}

fn set_smooth(vm: &mut Vm, c: &Call) -> JsResult {
    let on = kelp::vm::truthy(&c.arg(0));
    this_canvas(vm, c)?.borrow_mut().state.smooth = on;
    Ok(Value::Undefined)
}

fn get_shadow(vm: &mut Vm, c: &Call) -> JsResult {
    let color = this_canvas(vm, c)?.borrow().state.shadow;
    Ok(Value::str(&color_text(color)))
}

fn set_shadow(vm: &mut Vm, c: &Call) -> JsResult {
    let cv = this_canvas(vm, c)?;
    let v = arg_str(vm, c, 0)?;
    let node = cv.borrow().node;
    if let Some(color) = parse_css_color(vm, &v, node) {
        cv.borrow_mut().state.shadow = color;
    }
    Ok(Value::Undefined)
}

fn style_value(s: &Style) -> Value {
    match s {
        Style::Color(c) => Value::str(&color_text(*c)),
        Style::Gradient(_, o) | Style::Pattern(_, o) => Value::Obj(*o),
    }
}

fn style_arg(vm: &mut Vm, c: &Call, cv: &CanvasRc) -> Result<Option<Style>, Value> {
    let v = c.arg(0);
    if let Value::Obj(o) = v {
        if let Some(g) = host_ref::<GradientRef>(vm, &v) {
            return Ok(Some(Style::Gradient(g.0.clone(), o)));
        }
        if let Some(p) = host_ref::<PatternRef>(vm, &v) {
            return Ok(Some(Style::Pattern(p.0.clone(), o)));
        }
    }
    let s = arg_str(vm, c, 0)?;
    let node = cv.borrow().node;
    Ok(parse_css_color(vm, &s, node).map(Style::Color))
}

fn get_fill(vm: &mut Vm, c: &Call) -> JsResult {
    Ok(style_value(&this_canvas(vm, c)?.borrow().state.fill))
}

fn set_fill(vm: &mut Vm, c: &Call) -> JsResult {
    let cv = this_canvas(vm, c)?;
    if let Some(s) = style_arg(vm, c, &cv)? {
        cv.borrow_mut().state.fill = s;
    }
    Ok(Value::Undefined)
}

fn get_stroke(vm: &mut Vm, c: &Call) -> JsResult {
    Ok(style_value(&this_canvas(vm, c)?.borrow().state.stroke))
}

fn set_stroke(vm: &mut Vm, c: &Call) -> JsResult {
    let cv = this_canvas(vm, c)?;
    if let Some(s) = style_arg(vm, c, &cv)? {
        cv.borrow_mut().state.stroke = s;
    }
    Ok(Value::Undefined)
}

// ------------------------------------------------------------ gradients

fn gradient<const N: usize>(
    vm: &mut Vm,
    c: &Call,
    name: &str,
    shape: fn([f64; N]) -> GradientShape,
) -> JsResult {
    this_canvas(vm, c)?;
    let Some(v) = finite::<N>(vm, c, name)? else {
        return vm.type_error(format!(
            "Failed to execute '{name}' on '{NAME}': The provided double value is non-finite."
        ));
    };
    let shape = shape(v);
    if let GradientShape::Radial { r0, r1, .. } = shape {
        if r0 < 0.0 || r1 < 0.0 {
            let which = ["r1", "r0"][(r0 < 0.0) as usize];
            let msg = format!(
                "Failed to execute '{name}' on '{NAME}': The {which} provided is less than 0."
            );
            return Err(dom_err(vm, "IndexSizeError", &msg));
        }
    }
    // the function carries the prototype (see `n_parts`)
    let proto = match &vm.heap.get(c.callee).kind {
        Kind::Native(f) => f.data.clone(),
        _ => Value::Null,
    };
    let g = GradientRef(Rc::new(RefCell::new(Gradient::new(shape))));
    Ok(host_object(vm, &proto, Box::new(g)))
}

fn linear_gradient(vm: &mut Vm, c: &Call) -> JsResult {
    gradient(vm, c, "createLinearGradient", |[x0, y0, x1, y1]| {
        GradientShape::Linear { x0, y0, x1, y1 }
    })
}

fn radial_gradient(vm: &mut Vm, c: &Call) -> JsResult {
    gradient(vm, c, "createRadialGradient", |[x0, y0, r0, x1, y1, r1]| {
        GradientShape::Radial {
            x0,
            y0,
            r0,
            x1,
            y1,
            r1,
        }
    })
}

fn conic_gradient(vm: &mut Vm, c: &Call) -> JsResult {
    gradient(vm, c, "createConicGradient", |[angle, x, y]| {
        GradientShape::Conic { angle, x, y }
    })
}

/// `CanvasGradient.prototype.addColorStop(offset, color)`.
fn add_color_stop(vm: &mut Vm, c: &Call) -> JsResult {
    let Some(g) = host_ref::<GradientRef>(vm, &c.this) else {
        return illegal(vm);
    };
    let g = g.0.clone();
    let what = "Failed to execute 'addColorStop' on 'CanvasGradient'";
    if c.args.len() < 2 {
        return vm.type_error(format!(
            "{what}: 2 arguments required, but only {} present.",
            c.args.len()
        ));
    }
    let offset = arg_num(vm, c, 0)?;
    let color = arg_str(vm, c, 1)?;
    if !offset.is_finite() {
        return vm.type_error(format!("{what}: The provided double value is non-finite."));
    }
    if !(0.0..=1.0).contains(&offset) {
        let msg = format!("{what}: The provided value ({offset}) is outside the range (0.0, 1.0).");
        return Err(dom_err(vm, "IndexSizeError", &msg));
    }
    let Some(color) = parse_css_color(vm, &color, None) else {
        let msg = format!("{what}: The value provided ('{color}') could not be parsed as a color.");
        return Err(dom_err(vm, "SyntaxError", &msg));
    };
    let mut g = g.borrow_mut();
    if g.stop_count() < MAX_STOPS {
        g.add_stop(offset as f32, color);
    }
    Ok(Value::Undefined)
}

// ------------------------------------------------------------ paths

/// Change the path of a context (under its transform) or a `Path2D`.
fn with_path(vm: &mut Vm, c: &Call, f: impl FnOnce(&mut Path, &Tf)) -> JsResult {
    if let Some(r) = host_ref::<CtxRef>(vm, &c.this) {
        let cv = r.0.clone();
        let cv = &mut *cv.borrow_mut();
        f(&mut cv.path, &cv.state.tf);
    } else if let Some(r) = host_ref::<PathRef>(vm, &c.this) {
        let p = r.0.clone();
        f(&mut p.borrow_mut(), &Tf::ID);
    } else {
        return illegal(vm);
    }
    Ok(Value::Undefined)
}

fn begin_path(vm: &mut Vm, c: &Call) -> JsResult {
    this_canvas(vm, c)?.borrow_mut().path.clear();
    Ok(Value::Undefined)
}

fn close_path(vm: &mut Vm, c: &Call) -> JsResult {
    with_path(vm, c, |p, _| p.close())
}

/// Path methods that take `N` numbers.
macro_rules! path_method {
    ($name:ident, $js:literal, |$p:ident, $t:ident, $v:pat_param| $do:expr) => {
        fn $name(vm: &mut Vm, c: &Call) -> JsResult {
            match finite(vm, c, $js)? {
                Some($v) => with_path(vm, c, |$p, $t| $do),
                None => Ok(Value::Undefined),
            }
        }
    };
}

path_method!(move_to, "moveTo", |p, t, [x, y]| p.move_to(t, x, y));
path_method!(line_to, "lineTo", |p, t, [x, y]| p.line_to(t, x, y));
path_method!(quad_to, "quadraticCurveTo", |p, t, v @ [_, _, _, _]| p
    .quad_to(t, v));
path_method!(cubic_to, "bezierCurveTo", |p, t, v @ [_, _, _, _, _, _]| p
    .cubic_to(t, v));
path_method!(rect, "rect", |p, t, [x, y, w, h]| p.rect(t, x, y, w, h));

fn negative_radius(vm: &mut Vm, name: &str, which: &str, r: f64) -> JsResult {
    let msg =
        format!("Failed to execute '{name}' on '{NAME}': The {which} provided ({r}) is negative.");
    Err(dom_err(vm, "IndexSizeError", &msg))
}

fn arc_to(vm: &mut Vm, c: &Call) -> JsResult {
    let Some([x1, y1, x2, y2, r]) = finite(vm, c, "arcTo")? else {
        return Ok(Value::Undefined);
    };
    if r < 0.0 {
        return negative_radius(vm, "arcTo", "radius", r);
    }
    with_path(vm, c, |p, t| p.arc_to(t, [x1, y1, x2, y2], r))
}

fn arc(vm: &mut Vm, c: &Call) -> JsResult {
    let Some([x, y, r, from, to]) = finite(vm, c, "arc")? else {
        return Ok(Value::Undefined);
    };
    if r < 0.0 {
        return negative_radius(vm, "arc", "radius", r);
    }
    let ccw = kelp::vm::truthy(&c.arg(5));
    with_path(vm, c, |p, t| {
        p.ellipse(t, (x, y), (r, r), 0.0, from, to, ccw)
    })
}

fn ellipse(vm: &mut Vm, c: &Call) -> JsResult {
    let Some([x, y, rx, ry, turn, from, to]) = finite(vm, c, "ellipse")? else {
        return Ok(Value::Undefined);
    };
    if rx < 0.0 {
        return negative_radius(vm, "ellipse", "major-axis radius", rx);
    }
    if ry < 0.0 {
        return negative_radius(vm, "ellipse", "minor-axis radius", ry);
    }
    let ccw = kelp::vm::truthy(&c.arg(7));
    with_path(vm, c, |p, t| {
        p.ellipse(t, (x, y), (rx, ry), turn, from, to, ccw)
    })
}

fn round_rect(vm: &mut Vm, c: &Call) -> JsResult {
    let Some(rect) = finite::<4>(vm, c, "roundRect")? else {
        return Ok(Value::Undefined);
    };
    let what = format!("Failed to execute 'roundRect' on '{NAME}'");
    let v = c.arg(4);
    // one radius, or a list of one to four
    let is_list = v.as_obj().is_some() && {
        let sym = vm.get_str(&v, "length")?;
        !matches!(sym, Value::Undefined)
    };
    let list = match (&v, is_list) {
        (Value::Undefined, _) => vec![Value::Num(0.0)],
        (_, false) => vec![v],
        (_, true) => {
            let n = vm.length_of(&v)?;
            if !(1..=4).contains(&n) {
                return vm.throw(
                    ErrKind::Range,
                    format!(
                        "{what}: {n} radii provided. Between one and four radii are necessary."
                    ),
                );
            }
            let mut out = Vec::new();
            for i in 0..n {
                out.push(vm.get_elem(&v, &Value::Num(i as f64))?);
            }
            out
        }
    };
    let mut radii = Vec::new();
    for v in &list {
        radii.push(if v.as_obj().is_some() {
            let x = field(vm, v, "x")?.unwrap_or(0.0);
            (x, field(vm, v, "y")?.unwrap_or(0.0))
        } else {
            let r = vm.to_number(v)?;
            (r, r)
        });
    }
    if radii.iter().any(|r| !(r.0.is_finite() && r.1.is_finite())) {
        return Ok(Value::Undefined);
    }
    if let Some(r) = radii.iter().find(|r| r.0 < 0.0 || r.1 < 0.0) {
        let r = r.0.min(r.1);
        return vm.throw(
            ErrKind::Range,
            format!("{what}: Radius value {r} is negative."),
        );
    }
    let r = &radii;
    let radii = match r.len() {
        1 => [r[0]; 4],
        2 => [r[0], r[1], r[0], r[1]],
        3 => [r[0], r[1], r[2], r[1]],
        _ => [r[0], r[1], r[2], r[3]],
    };
    with_path(vm, c, |p, t| p.round_rect(t, rect, radii))
}

/// `path2d(proto, path | data | undefined) -> Path2D`.
fn n_path2d(vm: &mut Vm, c: &Call) -> JsResult {
    let from = c.arg(1);
    let p = if let Some(p) = host_ref::<PathRef>(vm, &from) {
        p.0.borrow().clone()
    } else if matches!(from, Value::Undefined) {
        Path::default()
    } else {
        Path::from_svg(&arg_str(vm, c, 1)?)
    };
    // (the collector doesn't see how heavy a path is)
    vm.heap.since_gc += p.bytes() >> 11;
    let p = PathRef(Rc::new(RefCell::new(p)));
    Ok(host_object(vm, &c.arg(0), Box::new(p)))
}

/// `Path2D.prototype.addPath(path, transform)`.
fn add_path(vm: &mut Vm, c: &Call) -> JsResult {
    let Some(to) = host_ref::<PathRef>(vm, &c.this) else {
        return illegal(vm);
    };
    let to = to.0.clone();
    let Some(from) = host_ref::<PathRef>(vm, &c.arg(0)) else {
        return vm.type_error(
            "Failed to execute 'addPath' on 'Path2D': parameter 1 is not of type 'Path2D'.",
        );
    };
    let from = from.0.borrow().clone();
    if let Some(t) = matrix_arg(vm, &c.arg(1))? {
        to.borrow_mut().add(&from, &t);
        vm.heap.since_gc += from.bytes() >> 11;
    }
    Ok(Value::Undefined)
}

/// The `Path2D` argument at `i`, if there is one.
fn path_arg(vm: &mut Vm, c: &Call, i: usize) -> Option<Rc<RefCell<Path>>> {
    host_ref::<PathRef>(vm, &c.arg(i)).map(|p| p.0.clone())
}

fn rule_arg(vm: &mut Vm, c: &Call, i: usize, name: &str) -> Result<FillRule, Value> {
    if matches!(c.arg(i), Value::Undefined) {
        return Ok(FillRule::NonZero);
    }
    match arg_str(vm, c, i)?.as_str() {
        "nonzero" => Ok(FillRule::NonZero),
        "evenodd" => Ok(FillRule::EvenOdd),
        v => vm.type_error(format!(
            "Failed to execute '{name}' on '{NAME}': The provided value '{v}' is not a valid enum value of type CanvasFillRule."
        )),
    }
}

/// The filled current path, or that of a `Path2D`, in device pixels.
fn fill_polys(cv: &Canvas, path: &Option<Rc<RefCell<Path>>>) -> Vec<Poly> {
    match path {
        Some(p) => p.borrow().fill_polys(&cv.state.tf),
        None => cv.path.fill_polys(&Tf::ID),
    }
}

fn stroke_polys(cv: &Canvas, path: &Option<Rc<RefCell<Path>>>) -> Vec<Poly> {
    let st = &cv.state;
    match path {
        Some(p) => p.borrow().stroke_polys(&st.tf, &st.tf, &st.line),
        None => cv.path.stroke_polys(&Tf::ID, &st.tf, &st.line),
    }
}

fn fill(vm: &mut Vm, c: &Call) -> JsResult {
    let cv = this_canvas(vm, c)?;
    let path = path_arg(vm, c, 0);
    let rule = rule_arg(vm, c, path.is_some() as usize, "fill")?;
    if ready(vm, &cv) {
        {
            let mut cv = cv.borrow_mut();
            let shape = Shape::Polys(fill_polys(&cv, &path), rule);
            let style = cv.state.fill.clone();
            cv.draw_styled(&shape, &style);
        }
        touched(vm, &cv);
    }
    Ok(Value::Undefined)
}

fn stroke(vm: &mut Vm, c: &Call) -> JsResult {
    let cv = this_canvas(vm, c)?;
    let path = path_arg(vm, c, 0);
    if path.is_none() && !matches!(c.arg(0), Value::Undefined) {
        return vm.type_error(format!(
            "Failed to execute 'stroke' on '{NAME}': parameter 1 is not of type 'Path2D'."
        ));
    }
    if ready(vm, &cv) {
        {
            let mut cv = cv.borrow_mut();
            let shape = Shape::Polys(stroke_polys(&cv, &path), FillRule::NonZero);
            let style = cv.state.stroke.clone();
            cv.draw_styled(&shape, &style);
        }
        touched(vm, &cv);
    }
    Ok(Value::Undefined)
}

fn clip(vm: &mut Vm, c: &Call) -> JsResult {
    let cv = this_canvas(vm, c)?;
    let path = path_arg(vm, c, 0);
    let rule = rule_arg(vm, c, path.is_some() as usize, "clip")?;
    let cv = &mut *cv.borrow_mut();
    if fits(cv.width, cv.height) {
        let r = cv.state.clip.rect;
        cs_mem::check_grow(r.w.max(0) as usize * r.h.max(0) as usize);
        let shape = Shape::Polys(fill_polys(cv, &path), rule);
        cv.state.clip = cv.state.clip.intersect(&shape);
    }
    Ok(Value::Undefined)
}

fn is_point_in_path(vm: &mut Vm, c: &Call) -> JsResult {
    let cv = this_canvas(vm, c)?;
    let path = path_arg(vm, c, 0);
    let i = path.is_some() as usize;
    let (x, y) = (arg_num(vm, c, i)?, arg_num(vm, c, i + 1)?);
    let rule = rule_arg(vm, c, i + 2, "isPointInPath")?;
    let polys = fill_polys(&cv.borrow(), &path);
    let hit = path::contains(&polys, rule == FillRule::EvenOdd, x, y);
    Ok(Value::Bool(hit && x.is_finite() && y.is_finite()))
}

fn is_point_in_stroke(vm: &mut Vm, c: &Call) -> JsResult {
    let cv = this_canvas(vm, c)?;
    let path = path_arg(vm, c, 0);
    let i = path.is_some() as usize;
    let (x, y) = (arg_num(vm, c, i)?, arg_num(vm, c, i + 1)?);
    let polys = stroke_polys(&cv.borrow(), &path);
    let hit = path::contains(&polys, false, x, y);
    Ok(Value::Bool(hit && x.is_finite() && y.is_finite()))
}

// ------------------------------------------------------------ rectangles

fn fill_rect(vm: &mut Vm, c: &Call) -> JsResult {
    let cv = this_canvas(vm, c)?;
    let Some(r) = finite::<4>(vm, c, "fillRect")? else {
        return Ok(Value::Undefined);
    };
    if r[2] != 0.0 && r[3] != 0.0 && ready(vm, &cv) {
        {
            let mut cv = cv.borrow_mut();
            let shape = image::quad(&cv.state.tf, r);
            let style = cv.state.fill.clone();
            cv.draw_styled(&shape, &style);
        }
        touched(vm, &cv);
    }
    Ok(Value::Undefined)
}

fn stroke_rect(vm: &mut Vm, c: &Call) -> JsResult {
    let cv = this_canvas(vm, c)?;
    let Some([x, y, w, h]) = finite(vm, c, "strokeRect")? else {
        return Ok(Value::Undefined);
    };
    if (w != 0.0 || h != 0.0) && ready(vm, &cv) {
        {
            let mut cv = cv.borrow_mut();
            let mut p = Path::default();
            if w == 0.0 || h == 0.0 {
                p.move_to(&Tf::ID, x, y);
                p.line_to(&Tf::ID, x + w, y + h);
                p.close();
            } else {
                p.rect(&Tf::ID, x, y, w, h);
            }
            let st = &cv.state;
            let polys = p.stroke_polys(&st.tf, &st.tf, &st.line);
            let style = st.stroke.clone();
            cv.draw_styled(&Shape::Polys(polys, FillRule::NonZero), &style);
        }
        touched(vm, &cv);
    }
    Ok(Value::Undefined)
}

fn clear_rect(vm: &mut Vm, c: &Call) -> JsResult {
    let cv = this_canvas(vm, c)?;
    let Some(r) = finite::<4>(vm, c, "clearRect")? else {
        return Ok(Value::Undefined);
    };
    // nothing drawn yet: nothing to clear
    if r[2] != 0.0 && r[3] != 0.0 && cv.borrow().held.is_some() {
        {
            let mut cv = cv.borrow_mut();
            let shape = image::quad(&cv.state.tf, r);
            cv.clear(&shape);
        }
        touched(vm, &cv);
    }
    Ok(Value::Undefined)
}

// ------------------------------------------------------------ text

fn get_font(vm: &mut Vm, c: &Call) -> JsResult {
    let css = this_canvas(vm, c)?.borrow().state.text.font.css.clone();
    Ok(Value::str(&css))
}

fn viewport(vm: &mut Vm) -> (f32, f32) {
    host(vm).env.as_ref().map_or((0.0, 0.0), |e| (e.vw, e.vh))
}

fn set_font(vm: &mut Vm, c: &Call) -> JsResult {
    let cv = this_canvas(vm, c)?;
    let v = arg_str(vm, c, 0)?;
    let node = {
        let cv = cv.borrow();
        if *cv.state.text.font.css == *v {
            return Ok(Value::Undefined);
        }
        cv.node
    };
    // relative sizes are relative to the canvas element's own font
    let low = v.to_ascii_lowercase();
    let relative = ["%", "em", "ex", "ch", "larger", "smaller"];
    let mut parent = ComputedStyle {
        font_size: 10.0,
        ..ComputedStyle::default()
    };
    if let (Some(n), true) = (node, relative.iter().any(|r| low.contains(r))) {
        flush(vm);
        if let Some(st) = page_mut(vm).styles.as_ref().and_then(|s| s.get(n)) {
            parent = (**st).clone();
        }
    }
    let (vw, vh) = viewport(vm);
    if let Some(f) = text::parse_font(&v, &parent, vw, vh) {
        cv.borrow_mut().state.text.font = f;
    }
    Ok(Value::Undefined)
}

macro_rules! spacing {
    ($get:ident, $set:ident, $field:ident) => {
        fn $get(vm: &mut Vm, c: &Call) -> JsResult {
            let css = this_canvas(vm, c)?.borrow().state.text.$field.0.clone();
            Ok(Value::str(&css))
        }
        fn $set(vm: &mut Vm, c: &Call) -> JsResult {
            let cv = this_canvas(vm, c)?;
            let v = arg_str(vm, c, 0)?;
            let (vw, vh) = viewport(vm);
            let text = &mut cv.borrow_mut().state.text;
            if let Some(px) = text::parse_length(&v, text.font.spec.size, vw, vh) {
                text.$field = (v.trim().into(), px);
            }
            Ok(Value::Undefined)
        }
    };
}

spacing!(get_letter_spacing, set_letter_spacing, letter);
spacing!(get_word_spacing, set_word_spacing, word);

/// `fillText` and `strokeText`.
fn draw_text(vm: &mut Vm, c: &Call, name: &str, stroked: bool) -> JsResult {
    let cv = this_canvas(vm, c)?;
    if c.args.len() < 3 {
        return too_few(vm, name, 3, c.args.len());
    }
    let s = arg_str(vm, c, 0)?;
    let (x, y) = (arg_num(vm, c, 1)?, arg_num(vm, c, 2)?);
    let max = match c.arg(3) {
        Value::Undefined => f64::MAX,
        _ => arg_num(vm, c, 3)?,
    };
    let usable = x.is_finite() && y.is_finite() && max.is_finite() && max > 0.0;
    if !usable || s.is_empty() || !ready(vm, &cv) {
        return Ok(Value::Undefined);
    }
    let db = text_fonts(vm);
    {
        let mut cv = cv.borrow_mut();
        let st = &cv.state;
        let line: Line = st.text.layout(&db, &s);
        let k = if line.width as f64 > max {
            max / line.width as f64
        } else {
            1.0
        };
        let left = st.text.align_offset(line.width) as f64 * k;
        let mut t = st
            .tf
            .then_after(Tf::translate(x - left, y + line.dy as f64));
        if k != 1.0 {
            t = t.then_after(Tf::scale(k, 1.0));
        }
        let spec = st.text.font.spec.clone();
        let (shape, style) = if stroked {
            (line.stroke(&db, &spec, &t, &st.line), st.stroke.clone())
        } else {
            (line.fill(&db, &spec, &t), st.fill.clone())
        };
        cv.draw_styled(&shape, &style);
    }
    touched(vm, &cv);
    Ok(Value::Undefined)
}

fn fill_text(vm: &mut Vm, c: &Call) -> JsResult {
    draw_text(vm, c, "fillText", false)
}

fn stroke_text(vm: &mut Vm, c: &Call) -> JsResult {
    draw_text(vm, c, "strokeText", true)
}

/// `ctxMeasure.call(ctx, text)`: the fields of `TextMetrics`, in the order
/// `canvas.js` lists them.
fn n_measure(vm: &mut Vm, c: &Call) -> JsResult {
    let cv = this_canvas(vm, c)?;
    if c.args.is_empty() {
        return too_few(vm, "measureText", 1, 0);
    }
    let s = arg_str(vm, c, 0)?;
    let db = text_fonts(vm);
    let text = cv.borrow().state.text.clone();
    let line = text.layout(&db, &s);
    let left = text.align_offset(line.width);
    let (x0, y0, x1, y1) = line.ink(&db, &text.font.spec).unwrap_or_default();
    let (m, dy) = (&line.metrics, line.dy);
    let v = [
        line.width,
        left - x0,
        x1 - left,
        m.ascent - dy,
        m.descent + dy,
        -y0 - dy,
        y1 + dy,
        m.em_ascent - dy,
        m.em_descent + dy,
        m.ascent * 0.8 - dy,
        -dy,
        -m.descent - dy,
    ];
    Ok(nums(vm, &v.map(|v| v as f64)))
}

// ------------------------------------------------------------ registration

/// `ctxOf(proto, canvas, alpha) -> CanvasRenderingContext2D`: the context
/// of a canvas element (made here) or an `OffscreenCanvas`.
fn n_ctx_of(vm: &mut Vm, c: &Call) -> JsResult {
    let cv = match image::canvas_arg(vm, &c.arg(1)) {
        Some(cv) => cv,
        None => {
            let Some(n) = node_of(vm, &c.arg(1)) else {
                return illegal(vm);
            };
            let page = page_mut(vm);
            let (w, h) = canvas_size(&page.doc, n);
            let cv = Canvas::new(Some(n), w, h, page.canvases.used.clone());
            let cv = Rc::new(RefCell::new(cv));
            page.canvases.nodes.insert(n, cv.clone());
            cv
        }
    };
    if !kelp::vm::truthy(&c.arg(2)) {
        // opaque from the start, so there are pixels to show
        cv.borrow_mut().alpha = false;
        if ready(vm, &cv) {
            touched(vm, &cv);
        }
    }
    Ok(host_object(vm, &c.arg(0), Box::new(CtxRef(cv))))
}

/// Shared by the context and `Path2D`.
const PATH_METHODS: [(&str, u32, NativeFn); 10] = [
    ("closePath", 0, close_path),
    ("moveTo", 2, move_to),
    ("lineTo", 2, line_to),
    ("quadraticCurveTo", 4, quad_to),
    ("bezierCurveTo", 6, cubic_to),
    ("arcTo", 5, arc_to),
    ("rect", 4, rect),
    ("roundRect", 4, round_rect),
    ("arc", 5, arc),
    ("ellipse", 7, ellipse),
];

const METHODS: [(&str, u32, NativeFn); 25] = [
    ("save", 0, save),
    ("restore", 0, restore),
    ("reset", 0, reset),
    ("scale", 2, scale),
    ("rotate", 1, rotate),
    ("translate", 2, translate),
    ("transform", 6, transform),
    ("setTransform", 0, set_transform),
    ("resetTransform", 0, reset_transform),
    ("setLineDash", 1, set_line_dash),
    ("getLineDash", 0, get_line_dash),
    ("createLinearGradient", 4, linear_gradient),
    ("createRadialGradient", 6, radial_gradient),
    ("createConicGradient", 3, conic_gradient),
    ("beginPath", 0, begin_path),
    ("fill", 0, fill),
    ("stroke", 0, stroke),
    ("clip", 0, clip),
    ("isPointInPath", 2, is_point_in_path),
    ("isPointInStroke", 2, is_point_in_stroke),
    ("fillRect", 4, fill_rect),
    ("strokeRect", 4, stroke_rect),
    ("clearRect", 4, clear_rect),
    ("fillText", 3, fill_text),
    ("strokeText", 3, stroke_text),
];

const PROPERTIES: [(&str, NativeFn, NativeFn); 21] = [
    ("globalAlpha", get_alpha, set_alpha),
    ("globalCompositeOperation", get_op, set_op),
    ("fillStyle", get_fill, set_fill),
    ("strokeStyle", get_stroke, set_stroke),
    ("lineWidth", get_line_width, set_line_width),
    ("lineCap", get_cap, set_cap),
    ("lineJoin", get_join, set_join),
    ("miterLimit", get_miter, set_miter),
    ("lineDashOffset", get_dash_offset, set_dash_offset),
    ("shadowColor", get_shadow, set_shadow),
    ("shadowBlur", get_blur, set_blur),
    ("shadowOffsetX", get_shadow_x, set_shadow_x),
    ("shadowOffsetY", get_shadow_y, set_shadow_y),
    ("font", get_font, set_font),
    ("textAlign", get_align, set_align),
    ("textBaseline", get_baseline, set_baseline),
    ("direction", get_direction, set_direction),
    ("letterSpacing", get_letter_spacing, set_letter_spacing),
    ("wordSpacing", get_word_spacing, set_word_spacing),
    ("imageSmoothingEnabled", get_smooth, set_smooth),
    ("imageSmoothingQuality", get_quality, set_quality),
];

/// Primitives only `canvas.js` calls.
const PRIMITIVES: [(&str, u32, NativeFn); 18] = [
    ("ctxOf", 3, n_ctx_of),
    ("ctxTransform", 0, n_transform),
    ("ctxMeasure", 1, n_measure),
    ("ctxPattern", 4, image::n_pattern),
    ("ctxRead", 5, image::n_read),
    ("ctxWrite", 10, image::n_write),
    ("path2d", 2, n_path2d),
    ("offscreen", 3, image::n_offscreen),
    ("offscreenSize", 3, image::n_offscreen_size),
    ("canvasPng", 2, image::n_png),
    ("bitmapOf", 10, image::n_bitmap),
    ("bitmapTake", 2, image::n_bitmap_take),
    ("isPath2D", 1, n_is_path2d),
    ("canvasSize", 1, n_canvas_size),
    ("glContext", 8, webgl::n_context),
    ("glState", 3, webgl::n_state),
    ("glKinds", 0, webgl::n_kinds),
    ("glMethods", 2, webgl::n_methods),
];

fn n_is_path2d(vm: &mut Vm, c: &Call) -> JsResult {
    let is = host_ref::<PathRef>(vm, &c.arg(0)).is_some();
    Ok(Value::Bool(is))
}

/// `canvasSize(canvas) -> [width, height]` of an element.
fn n_canvas_size(vm: &mut Vm, c: &Call) -> JsResult {
    let n = arg_node(vm, c, 0)?;
    let (w, h) = canvas_size(&page_mut(vm).doc, n);
    Ok(nums(vm, &[w as f64, h as f64]))
}

/// `canvasParts(CanvasGradient.prototype) -> { ctx, path, gradient, pattern,
/// bitmap }`: objects with the members of the canvas interfaces, for
/// `canvas.js` to move to the prototypes.
fn n_parts(vm: &mut Vm, c: &Call) -> JsResult {
    let mut parts: Vec<(&str, ObjRef)> = Vec::new();
    let o = vm.new_object();
    for (name, len, f) in METHODS.iter().chain(&PATH_METHODS) {
        // (`createLinearGradient` and its kin need the prototype)
        let f = vm.native_with_data(name, *len, *f, c.arg(0));
        let key = kelp::PropKey::Str(kelp::JsStr::new(name));
        vm.define_data(o, key, Value::Obj(f));
    }
    vm.method(o, "drawImage", 3, image::draw_image);
    for (name, get, set) in PROPERTIES {
        vm.getter(o, name, get, Some(set));
    }
    parts.push(("ctx", o));
    let o = vm.new_object();
    for (name, len, f) in PATH_METHODS {
        vm.method(o, name, len, f);
    }
    vm.method(o, "addPath", 1, add_path);
    parts.push(("path", o));
    let o = vm.new_object();
    vm.method(o, "addColorStop", 2, add_color_stop);
    parts.push(("gradient", o));
    let o = vm.new_object();
    vm.method(o, "setTransform", 0, image::pattern_set_transform);
    parts.push(("pattern", o));
    let o = vm.new_object();
    vm.getter(o, "width", image::bitmap_width, None);
    vm.getter(o, "height", image::bitmap_height, None);
    vm.method(o, "close", 0, image::bitmap_close);
    parts.push(("bitmap", o));
    let out = vm.new_object();
    for (name, o) in parts {
        let key = kelp::PropKey::Str(kelp::JsStr::new(name));
        vm.define_data(out, key, Value::Obj(o));
    }
    Ok(Value::Obj(out))
}

/// Add the primitives to the object `dom.js` receives.
pub(crate) fn install(vm: &mut Vm, o: ObjRef) {
    for (name, len, f) in PRIMITIVES {
        vm.method(o, name, len, f);
    }
    vm.method(o, "canvasParts", 1, n_parts);
}
