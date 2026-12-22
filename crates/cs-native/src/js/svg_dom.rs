//! Natives for the SVG DOM (`getBBox`, `getCTM`, `getScreenCTM`,
//! `getTotalLength`, `getPointAtLength`), over the geometry in
//! [`cs_layout::svg::dom`]. Work package 4 fills that module, the screen
//! origin here, and the JavaScript side (`SVGElement` and friends in
//! `dom.js`). Each returns `null` where it has no answer, and `dom.js`
//! falls back (`getBBox` to the client rect) or returns its default.

use kelp::{Call, JsResult, Value, Vm};

use super::host;
use super::natives::{arg_node, arg_num, flush, nums, page_mut};

/// `svgBBox(el)`: `[x, y, width, height]` in user space, or null.
pub(super) fn n_svg_bbox(vm: &mut Vm, c: &Call) -> JsResult {
    let n = arg_node(vm, c, 0)?;
    flush(vm);
    let Some(fonts) = host(vm).env.as_ref().map(|e| e.fonts.clone()) else {
        return Ok(Value::Null);
    };
    let p = page_mut(vm);
    let fonts = p.fonts.db(&fonts);
    let Some(styles) = p.styles.as_ref() else {
        return Ok(Value::Null);
    };
    match cs_layout::svg::dom::bbox(&p.doc, styles, &fonts, n) {
        Some((x, y, w, h)) => Ok(nums(vm, &[x, y, w, h])),
        None => Ok(Value::Null),
    }
}

/// `svgCTM(el, screen)`: `[a, b, c, d, e, f]`, or null.
pub(super) fn n_svg_ctm(vm: &mut Vm, c: &Call) -> JsResult {
    let n = arg_node(vm, c, 0)?;
    let screen = kelp::vm::truthy(&c.arg(1));
    flush(vm);
    let p = page_mut(vm);
    let Some(styles) = p.styles.as_ref() else {
        return Ok(Value::Null);
    };
    let Some(mut tf) = cs_layout::svg::dom::ctm(&p.doc, styles, n, screen) else {
        return Ok(Value::Null);
    };
    if screen {
        let (x, y) = screen_origin(p, n);
        tf.e += x;
        tf.f += y;
    }
    Ok(nums(vm, &[tf.a, tf.b, tf.c, tf.d, tf.e, tf.f]))
}

/// The viewport position (CSS px) of the content box of the outermost
/// `<svg>` holding `el`, for `getScreenCTM`: its box in the document, less
/// the page's scroll and that of the scroll containers around it.
fn screen_origin(p: &crate::page::Page, el: cs_dom::NodeId) -> (f64, f64) {
    let svg = std::iter::once(el)
        .chain(p.doc.ancestors(el))
        .filter(|&a| p.doc.tag(a) == Some("svg"))
        .last();
    let (Some(svg), Some(root)) = (svg, p.layout.root.as_ref()) else {
        return (0.0, 0.0);
    };
    // (x, y, fixed): the content box, and the scroll of the containers
    fn find(
        f: &cs_layout::Fragment,
        n: cs_dom::NodeId,
        sx: f32,
        sy: f32,
    ) -> Option<(f32, f32, bool)> {
        if f.node == Some(n) && matches!(f.kind, cs_layout::FragKind::Svg(_)) {
            let x = f.rect.x + f.border[3] + f.padding[3] - sx;
            let y = f.rect.y + f.border[0] + f.padding[0] - sy;
            return Some((x, y, f.fixed));
        }
        let (sx, sy) = (sx + f.scroll.0, sy + f.scroll.1);
        f.children.iter().find_map(|c| {
            let (sx, sy) = if c.fixed { (0.0, 0.0) } else { (sx, sy) };
            find(c, n, sx, sy).map(|(x, y, fx)| (x, y, fx || c.fixed))
        })
    }
    match find(root, svg, 0.0, 0.0) {
        Some((x, y, fixed)) if fixed => (x as f64, y as f64),
        Some((x, y, _)) => ((x - p.scroll_x) as f64, (y - p.scroll_y) as f64),
        None => (0.0, 0.0),
    }
}

/// `svgLength(el)`: `getTotalLength()`, or null.
pub(super) fn n_svg_length(vm: &mut Vm, c: &Call) -> JsResult {
    let n = arg_node(vm, c, 0)?;
    flush(vm);
    let p = page_mut(vm);
    let Some(styles) = p.styles.as_ref() else {
        return Ok(Value::Null);
    };
    Ok(match cs_layout::svg::dom::total_length(&p.doc, styles, n) {
        Some(l) => Value::Num(l),
        None => Value::Null,
    })
}

/// `svgPointAt(el, d)`: `[x, y]` for `getPointAtLength(d)`, or null.
pub(super) fn n_svg_point_at(vm: &mut Vm, c: &Call) -> JsResult {
    let n = arg_node(vm, c, 0)?;
    let d = arg_num(vm, c, 1)?;
    flush(vm);
    let p = page_mut(vm);
    let Some(styles) = p.styles.as_ref() else {
        return Ok(Value::Null);
    };
    match cs_layout::svg::dom::point_at_length(&p.doc, styles, n, d) {
        Some((x, y)) => Ok(nums(vm, &[x, y])),
        None => Ok(Value::Null),
    }
}
