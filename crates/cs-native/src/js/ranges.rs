//! Natives behind `Range`, `Selection`, editing and the clipboard
//! (`range.js`, `edit.js`): live ranges are Rust's ([`cs_dom::LiveRange`]),
//! so every change to the document moves them.

use std::any::Any;
use std::cmp::Ordering;
use std::sync::Arc;

use cs_dom::{LiveIter, LiveRange, NodeData, Point, Selection};
use kelp::{Call, HostData, JsResult, Kind, ObjRef, Object, Value, Vm};

use super::natives::{
    arg_node, arg_num, arg_str, array_of, doc, flush, node_type, nums, observed, page_mut,
    push_action, record, s, wrap,
};
use super::{host, Action, RawMutation};
use crate::fields;
use crate::selection::{self, Flow, Places, Step};

struct RangeRef(Arc<LiveRange>);

impl HostData for RangeRef {
    fn as_any(&self) -> &dyn Any {
        self
    }
    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
    fn class_name(&self) -> &'static str {
        "Range"
    }
}

struct IterRef(Arc<LiveIter>);

impl HostData for IterRef {
    fn as_any(&self) -> &dyn Any {
        self
    }
    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
    fn class_name(&self) -> &'static str {
        "NodeIterator"
    }
}

fn arg_iter(vm: &mut Vm, c: &Call) -> Result<Arc<LiveIter>, Value> {
    if let Value::Obj(o) = c.arg(0) {
        if let Kind::Host(h) = &vm.heap.get(o).kind {
            if let Some(r) = h.as_any().downcast_ref::<IterRef>() {
                return Ok(r.0.clone());
            }
        }
    }
    vm.type_error("parameter is not of type 'NodeIterator'")
}

/// `iter(root)`: what is behind a `NodeIterator`.
fn n_iter(vm: &mut Vm, c: &Call) -> JsResult {
    let root = arg_node(vm, c, 0)?;
    let it = doc(vm).new_iter(root);
    let kind = Kind::Host(Box::new(IterRef(it)));
    Ok(Value::Obj(vm.alloc(Object::new(None, kind))))
}

/// `iterStep(iter, whatToShow, forward, start)`: the next node to show, or
/// null; from the reference with `start`, else from where the last call
/// ended.
fn n_iter_step(vm: &mut Vm, c: &Call) -> JsResult {
    let it = arg_iter(vm, c)?;
    let what = arg_num(vm, c, 1)? as u32;
    let forward = kelp::vm::truthy(&c.arg(2));
    if kelp::vm::truthy(&c.arg(3)) {
        it.looking.set(it.at.get());
    }
    let d = doc(vm);
    while let Some(n) = d.iter_step(&it, forward) {
        if what & 1 << (node_type(&d.node(n).data) - 1) != 0 {
            return Ok(wrap(vm, n));
        }
    }
    Ok(Value::Null)
}

/// `iterKeep(iter)`: the reference is where the last step ended.
fn n_iter_keep(vm: &mut Vm, c: &Call) -> JsResult {
    let it = arg_iter(vm, c)?;
    it.at.set(it.looking.get());
    Ok(Value::Undefined)
}

/// `iterAt(iter, before)`: the reference node, or if the place is before it.
fn n_iter_at(vm: &mut Vm, c: &Call) -> JsResult {
    let p = arg_iter(vm, c)?.at.get();
    Ok(match kelp::vm::truthy(&c.arg(1)) {
        true => Value::Bool(p.offset == 1),
        false => wrap(vm, p.node),
    })
}

fn arg_range(vm: &mut Vm, c: &Call, i: usize) -> Result<Arc<LiveRange>, Value> {
    if let Value::Obj(o) = c.arg(i) {
        if let Kind::Host(h) = &vm.heap.get(o).kind {
            if let Some(r) = h.as_any().downcast_ref::<RangeRef>() {
                return Ok(r.0.clone());
            }
        }
    }
    vm.type_error("parameter is not of type 'Range'")
}

fn arg_point(vm: &mut Vm, c: &Call, i: usize) -> Result<Point, Value> {
    let node = arg_node(vm, c, i)?;
    let offset = arg_num(vm, c, i + 1)?.max(0.0) as usize;
    Ok(Point::new(node, offset.min(doc(vm).length(node))))
}

fn range_value(vm: &mut Vm, r: Arc<LiveRange>) -> Value {
    Value::Obj(vm.alloc(Object::new(None, Kind::Host(Box::new(RangeRef(r))))))
}

fn point_value(vm: &mut Vm, p: Point) -> Value {
    let node = wrap(vm, p.node);
    array_of(vm, vec![node, Value::Num(p.offset as f64)])
}

/// `range(startNode, startOffset, endNode, endOffset)`: a live range.
fn n_range(vm: &mut Vm, c: &Call) -> JsResult {
    let (a, b) = (arg_point(vm, c, 0)?, arg_point(vm, c, 2)?);
    let r = doc(vm).new_range(a, b);
    Ok(range_value(vm, r))
}

/// `rangeGet(range, 0 | 1 | 2 | 3)`: start node, start offset, end node,
/// end offset.
fn n_range_get(vm: &mut Vm, c: &Call) -> JsResult {
    let r = arg_range(vm, c, 0)?;
    let what = arg_num(vm, c, 1)? as u32;
    let p = if what < 2 { &r.start } else { &r.end }.get();
    Ok(match what % 2 {
        0 => wrap(vm, p.node),
        _ => Value::Num(p.offset as f64),
    })
}

/// `rangeSet(range, startNode, startOffset, endNode, endOffset)`
fn n_range_set(vm: &mut Vm, c: &Call) -> JsResult {
    let r = arg_range(vm, c, 0)?;
    let (a, b) = (arg_point(vm, c, 1)?, arg_point(vm, c, 3)?);
    r.start.set(a);
    r.end.set(b);
    Ok(Value::Undefined)
}

/// `cmpPoints(nodeA, offsetA, nodeB, offsetB)`: -1, 0, 1, or NaN when they
/// are in different trees.
fn n_cmp(vm: &mut Vm, c: &Call) -> JsResult {
    let (a, b) = (arg_point(vm, c, 0)?, arg_point(vm, c, 2)?);
    Ok(Value::Num(match doc(vm).cmp_points(a, b) {
        Some(Ordering::Less) => -1.0,
        Some(Ordering::Equal) => 0.0,
        Some(Ordering::Greater) => 1.0,
        None => f64::NAN,
    }))
}

fn n_length(vm: &mut Vm, c: &Call) -> JsResult {
    let n = arg_node(vm, c, 0)?;
    Ok(Value::Num(doc(vm).length(n) as f64))
}

fn n_index(vm: &mut Vm, c: &Call) -> JsResult {
    let n = arg_node(vm, c, 0)?;
    Ok(Value::Num(doc(vm).index(n) as f64))
}

/// `replaceData(node, offset, count, text)`
fn n_replace_data(vm: &mut Vm, c: &Call) -> JsResult {
    let p = arg_point(vm, c, 0)?;
    let count = arg_num(vm, c, 2)?.max(0.0) as usize;
    let with = arg_str(vm, c, 3)?;
    let watch = observed(vm);
    let d = doc(vm);
    let count = count.min(d.length(p.node) - p.offset);
    let old = match &d.node(p.node).data {
        NodeData::Text(t) | NodeData::Comment(t) | NodeData::Pi { data: t, .. } if watch => {
            Some(t.clone())
        }
        _ => None,
    };
    d.replace_data(p.node, p.offset, count, &with);
    if let Some(old) = old {
        let target = p.node;
        record(vm, target, RawMutation::CharacterData { target, old });
    }
    Ok(Value::Undefined)
}

/// `splitText(text, offset)`: the new text after it.
fn n_split(vm: &mut Vm, c: &Call) -> JsResult {
    let p = arg_point(vm, c, 0)?;
    let watch = observed(vm);
    let d = doc(vm);
    let Some(old) = d.text(p.node).map(str::to_string) else {
        return vm.type_error("parameter is not of type 'Text'");
    };
    let next = d.node(p.node).next_sibling;
    let new = d.split_text(p.node, p.offset);
    if watch {
        if let Some(target) = doc(vm).parent(p.node) {
            let m = RawMutation::ChildList {
                target,
                added: vec![new],
                removed: Vec::new(),
                prev: Some(p.node),
                next,
            };
            record(vm, target, m);
        }
        let target = p.node;
        record(vm, target, RawMutation::CharacterData { target, old });
    }
    Ok(wrap(vm, new))
}

/// `joinText(text, next)`: the next text goes to the end of this one.
fn n_join(vm: &mut Vm, c: &Call) -> JsResult {
    let (n, next) = (arg_node(vm, c, 0)?, arg_node(vm, c, 1)?);
    let watch = observed(vm);
    let d = doc(vm);
    let (Some(old), Some(_)) = (d.text(n).map(str::to_string), d.text(next)) else {
        return vm.type_error("parameter is not of type 'Text'");
    };
    let (parent, after) = (d.parent(next), d.node(next).next_sibling);
    d.join_text(n, next);
    if watch {
        record(vm, n, RawMutation::CharacterData { target: n, old });
        if let Some(target) = parent {
            let m = RawMutation::ChildList {
                target,
                added: Vec::new(),
                removed: vec![next],
                prev: Some(n),
                next: after,
            };
            record(vm, target, m);
        }
    }
    Ok(Value::Undefined)
}

// ------------------------------------------------------------ selection

/// `selection()`: `[range, backward]`, or null when nothing is selected.
fn n_selection(vm: &mut Vm, _c: &Call) -> JsResult {
    let Some(sel) = doc(vm).selection.clone() else {
        return Ok(Value::Null);
    };
    if !doc(vm).is_connected(sel.range.start.get().node) {
        return Ok(Value::Null);
    }
    let r = range_value(vm, sel.range);
    Ok(array_of(vm, vec![r, Value::Bool(sel.backward)]))
}

/// `setSelection(range | null, backward)`
fn n_set_selection(vm: &mut Vm, c: &Call) -> JsResult {
    let sel = match c.arg(0) {
        Value::Obj(_) => Some(Selection {
            range: arg_range(vm, c, 0)?,
            backward: matches!(c.arg(1), Value::Bool(true)),
        }),
        _ => None,
    };
    doc(vm).selection = sel;
    Ok(Value::Undefined)
}

fn n_same_range(vm: &mut Vm, c: &Call) -> JsResult {
    let (a, b) = (arg_range(vm, c, 0)?, arg_range(vm, c, 1)?);
    Ok(Value::Bool(Arc::ptr_eq(&a, &b)))
}

/// `selectedText(range)`: as copying it gives.
fn n_text_of(vm: &mut Vm, c: &Call) -> JsResult {
    let r = arg_range(vm, c, 0)?;
    flush(vm);
    let t = selection::text_between(page_mut(vm), r.start.get(), r.end.get());
    Ok(s(&t))
}

fn step_named(name: &str) -> Option<Step> {
    Some(match name {
        "character" => Step::Character,
        "word" => Step::Word,
        "line" => Step::Line,
        "lineboundary" => Step::LineEdge,
        "sentence" | "paragraph" => Step::Paragraph,
        "sentenceboundary" | "paragraphboundary" => Step::ParagraphEdge,
        "documentboundary" => Step::Document,
        _ => return None,
    })
}

/// `moveCaret(node, offset, granularity, forward)`: `[node, offset]` from
/// there, or null if there is no such granularity.
fn n_move(vm: &mut Vm, c: &Call) -> JsResult {
    let p = arg_point(vm, c, 0)?;
    let by = arg_str(vm, c, 2)?;
    let forward = matches!(c.arg(3), Value::Bool(true));
    let Some(by) = step_named(&by) else {
        return Ok(Value::Null);
    };
    flush(vm);
    let to = selection::step_from(page_mut(vm), p, by, forward, &mut None);
    Ok(point_value(vm, to.unwrap_or(p)))
}

/// `around(node, offset)`: what is before and after a caret, `[before,
/// after]`: "" at the edge of the block, "\n" at a line break, "box" next
/// to an image or a control, else the character.
fn n_around(vm: &mut Vm, c: &Call) -> JsResult {
    let p = arg_point(vm, c, 0)?;
    flush(vm);
    let page = page_mut(vm);
    let Some(styles) = page.styles.as_ref() else {
        return Ok(Value::Null);
    };
    let block = selection::block_of(&page.doc, styles, p.node);
    let flow = Flow::new(&page.doc, styles, block, &[p]);
    let (a, b) = flow.around(flow.marks[0]);
    Ok(array_of(vm, vec![s(&a), s(&b)]))
}

/// `block(node)`: the block it is in, as it is styled.
fn n_block(vm: &mut Vm, c: &Call) -> JsResult {
    let n = arg_node(vm, c, 0)?;
    flush(vm);
    let page = page_mut(vm);
    let block = match page.styles.as_ref() {
        Some(st) => selection::block_of(&page.doc, st, n),
        None => n,
    };
    Ok(wrap(vm, block))
}

/// `caretAt(x, y)`: the point under a place in the viewport, or null.
fn n_caret_at(vm: &mut Vm, c: &Call) -> JsResult {
    let (x, y) = (arg_num(vm, c, 0)? as f32, arg_num(vm, c, 1)? as f32);
    flush(vm);
    let page = page_mut(vm);
    let (x, y) = (x + page.scroll_x, y + page.scroll_y);
    match selection::point_at(page, x, y) {
        Some(p) => Ok(point_value(vm, p)),
        None => Ok(Value::Null),
    }
}

/// `rangeRects(range)`: x, y, width and height of each piece of it in the
/// viewport, or of the caret.
fn n_range_rects(vm: &mut Vm, c: &Call) -> JsResult {
    let r = arg_range(vm, c, 0)?;
    flush(vm);
    let page = page_mut(vm);
    let (a, b) = (r.start.get(), r.end.get());
    let rects = match Places::new(page) {
        Some(p) if a != b => p.rects(a, b),
        Some(p) => p
            .caret_at(a)
            .into_iter()
            .map(|mut r| {
                r.translate(-page.scroll_x, -page.scroll_y);
                r
            })
            .collect(),
        None => Vec::new(),
    };
    let v: Vec<f64> = rects
        .iter()
        .flat_map(|r| [r.x, r.y, r.w, r.h].map(f64::from))
        .collect();
    Ok(nums(vm, &v))
}

/// `editingHost(node)`: the outermost editable element around it, or null.
fn n_host(vm: &mut Vm, c: &Call) -> JsResult {
    let n = arg_node(vm, c, 0)?;
    match selection::editing_host(doc(vm), n) {
        Some(h) => Ok(wrap(vm, h)),
        None => Ok(Value::Null),
    }
}

/// `designMode()` / `designMode(on)`
fn n_design(vm: &mut Vm, c: &Call) -> JsResult {
    if let Value::Bool(on) = c.arg(0) {
        doc(vm).design_mode = on;
    }
    Ok(Value::Bool(doc(vm).design_mode))
}

// ------------------------------------------------------------ text fields

/// `fieldSelection(control)`: `[start, end, backward]`
fn n_field(vm: &mut Vm, c: &Call) -> JsResult {
    let n = arg_node(vm, c, 0)?;
    let (a, b, back) = fields::utf16(page_mut(vm), n);
    let v = vec![
        Value::Num(a as f64),
        Value::Num(b as f64),
        Value::Bool(back),
    ];
    Ok(array_of(vm, v))
}

/// `setFieldSelection(control, start, end, backward)`; did it change?
fn n_set_field(vm: &mut Vm, c: &Call) -> JsResult {
    let n = arg_node(vm, c, 0)?;
    let (a, b) = (
        arg_num(vm, c, 1)?.max(0.0) as usize,
        arg_num(vm, c, 2)?.max(0.0) as usize,
    );
    let back = matches!(c.arg(3), Value::Bool(true));
    Ok(Value::Bool(fields::set_utf16(page_mut(vm), n, a, b, back)))
}

// ------------------------------------------------------------ clipboard

/// `copy(text)`: put it on the user's clipboard, if the user just did
/// something in this page. Pages can't read the clipboard.
fn n_copy(vm: &mut Vm, c: &Call) -> JsResult {
    let text = arg_str(vm, c, 0)?;
    if !activated(vm) {
        return Ok(Value::Bool(false));
    }
    // (only the last of many counts)
    let actions = &mut host(vm).actions;
    actions.retain(|a| !matches!(a, Action::Copy(_)));
    push_action(vm, Action::Copy(text));
    Ok(Value::Bool(true))
}

fn activated(vm: &mut Vm) -> bool {
    let env = host(vm).env.as_ref();
    env.is_some_and(|e| e.tree.borrow().activated(e.win))
}

/// `mayCopy()`: would [`n_copy`] work, and is this the tab's own site?
fn n_may_copy(vm: &mut Vm, _c: &Call) -> JsResult {
    let own = host(vm)
        .env
        .as_ref()
        .is_some_and(|e| e.tree.borrow().same(e.win, crate::frame::TOP));
    Ok(Value::Bool(own && activated(vm)))
}

/// `editor()`: the function that sets up edit.js.
fn n_editor(vm: &mut Vm, _c: &Call) -> JsResult {
    match super::edit_code() {
        Ok(code) => vm.run_code(code),
        Err(e) => vm.type_error(e),
    }
}

pub(super) fn install(vm: &mut Vm, o: ObjRef) {
    let fns: &[(&str, u32, kelp::NativeFn)] = &[
        ("range", 4, n_range),
        ("rangeGet", 2, n_range_get),
        ("rangeSet", 5, n_range_set),
        ("sameRange", 2, n_same_range),
        ("iter", 1, n_iter),
        ("iterStep", 4, n_iter_step),
        ("iterKeep", 1, n_iter_keep),
        ("iterAt", 2, n_iter_at),
        ("cmpPoints", 4, n_cmp),
        ("length", 1, n_length),
        ("index", 1, n_index),
        ("replaceData", 4, n_replace_data),
        ("splitText", 2, n_split),
        ("joinText", 2, n_join),
        ("selection", 0, n_selection),
        ("setSelection", 2, n_set_selection),
        ("textOf", 1, n_text_of),
        ("moveCaret", 4, n_move),
        ("around", 2, n_around),
        ("block", 1, n_block),
        ("caretAt", 2, n_caret_at),
        ("rangeRects", 1, n_range_rects),
        ("editingHost", 1, n_host),
        ("designMode", 1, n_design),
        ("fieldSelection", 1, n_field),
        ("setFieldSelection", 4, n_set_field),
        ("copy", 1, n_copy),
        ("mayCopy", 0, n_may_copy),
        ("editor", 0, n_editor),
    ];
    for &(name, len, f) in fns {
        vm.method(o, name, len, f);
    }
}
