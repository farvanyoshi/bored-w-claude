//! Natives behind the form controls of `dom.js`: values, checkedness and
//! selection, validation, and what form-associated custom elements say.

use cs_dom::{Entry, NodeId};
use kelp::{Call, JsResult, Value, Vm};

use super::natives::{arg_node, arg_num, arg_str, doc, page_mut, s, wrap_all};
use super::{net, Action};

fn done(vm: &mut Vm, n: NodeId) -> JsResult {
    let p = page_mut(vm);
    p.lay_out_again(n);
    p.paint_dirty = true;
    p.state_changed(n);
    Ok(Value::Undefined)
}

/// `value(el)`
pub(super) fn n_value(vm: &mut Vm, c: &Call) -> JsResult {
    let n = arg_node(vm, c, 0)?;
    Ok(s(&doc(vm).control_value(n)))
}

/// `setValue(el, value)`
pub(super) fn n_set_value(vm: &mut Vm, c: &Call) -> JsResult {
    let n = arg_node(vm, c, 0)?;
    let v = if c.arg(1).is_nullish() {
        String::new()
    } else {
        arg_str(vm, c, 1)?
    };
    let p = page_mut(vm);
    if p.doc.is(n, "select") {
        let found = p.doc.options(n);
        let found = found.into_iter().find(|&o| p.doc.option_value(o) == v);
        p.doc.select_options(n, found.as_slice());
    } else {
        let v = if p.doc.is(n, "input") {
            p.doc.sanitize_input(n, &v)
        } else {
            v
        };
        crate::fields::value_set(p, n, &v);
        p.doc.values.insert(n, v);
        p.doc.form.edited.remove(&n);
    }
    done(vm, n)
}

/// `checked(el)`
pub(super) fn n_checked(vm: &mut Vm, c: &Call) -> JsResult {
    let n = arg_node(vm, c, 0)?;
    Ok(Value::Bool(doc(vm).is_checked(n)))
}

/// `setChecked(el, on)`
pub(super) fn n_set_checked(vm: &mut Vm, c: &Call) -> JsResult {
    let n = arg_node(vm, c, 0)?;
    let on = !matches!(
        c.arg(1),
        Value::Undefined | Value::Null | Value::Bool(false)
    );
    let p = page_mut(vm);
    p.doc.set_checked(n, on);
    p.style_dirty = true;
    p.layout_dirty = true;
    Ok(Value::Undefined)
}

/// `selIndex(select)`
pub(super) fn n_sel_index(vm: &mut Vm, c: &Call) -> JsResult {
    let n = arg_node(vm, c, 0)?;
    Ok(Value::Num(doc(vm).selected_index(n) as f64))
}

/// `setSelIndex(select, index)`
pub(super) fn n_set_sel_index(vm: &mut Vm, c: &Call) -> JsResult {
    let n = arg_node(vm, c, 0)?;
    let i = arg_num(vm, c, 1)?;
    let d = doc(vm);
    let chosen = (i >= 0.0).then(|| d.options(n).get(i as usize).copied());
    d.select_options(n, chosen.flatten().as_slice());
    page_mut(vm).style_dirty = true;
    done(vm, n)
}

fn select_of(d: &cs_dom::Document, option: NodeId) -> Option<NodeId> {
    d.ancestors(option).find(|&a| d.is(a, "select"))
}

/// `optionSelected(option)`
pub(super) fn n_option_selected(vm: &mut Vm, c: &Call) -> JsResult {
    let n = arg_node(vm, c, 0)?;
    let d = doc(vm);
    Ok(Value::Bool(match select_of(d, n) {
        Some(sel) => d.selected_options(sel).contains(&n),
        None => d
            .checked
            .get(&n)
            .copied()
            .unwrap_or(d.attr(n, "selected").is_some()),
    }))
}

/// `setOptionSelected(option, on)`
pub(super) fn n_set_option_selected(vm: &mut Vm, c: &Call) -> JsResult {
    let n = arg_node(vm, c, 0)?;
    let on = !matches!(
        c.arg(1),
        Value::Undefined | Value::Null | Value::Bool(false)
    );
    let d = doc(vm);
    let Some(sel) = select_of(d, n) else {
        d.checked.insert(n, on);
        return Ok(Value::Undefined);
    };
    if d.attr(sel, "multiple").is_some() {
        d.checked.insert(n, on);
    } else if on {
        d.select_options(sel, &[n]);
    } else if d.selected_options(sel).contains(&n) {
        let first = d.options(sel).into_iter().find(|&o| !d.is_disabled(o));
        d.select_options(sel, first.as_slice());
    } else {
        d.checked.insert(n, false);
    }
    page_mut(vm).style_dirty = true;
    done(vm, sel)
}

/// `selectedOptions(select) -> [option, …]`
pub(super) fn n_selected_options(vm: &mut Vm, c: &Call) -> JsResult {
    let n = arg_node(vm, c, 0)?;
    let found = doc(vm).selected_options(n);
    Ok(wrap_all(vm, found))
}

/// `disabled(el)`: by itself or by the field set around it.
pub(super) fn n_disabled(vm: &mut Vm, c: &Call) -> JsResult {
    let n = arg_node(vm, c, 0)?;
    Ok(Value::Bool(doc(vm).is_disabled(n)))
}

/// `validity(el)`: the flags of its `ValidityState`, as bits.
pub(super) fn n_validity(vm: &mut Vm, c: &Call) -> JsResult {
    let n = arg_node(vm, c, 0)?;
    Ok(Value::Num(f64::from(doc(vm).validity(n))))
}

pub(super) fn n_will_validate(vm: &mut Vm, c: &Call) -> JsResult {
    let n = arg_node(vm, c, 0)?;
    Ok(Value::Bool(doc(vm).will_validate(n)))
}

pub(super) fn n_validation_message(vm: &mut Vm, c: &Call) -> JsResult {
    let n = arg_node(vm, c, 0)?;
    Ok(s(&doc(vm).validation_message(n)))
}

pub(super) fn n_set_custom_validity(vm: &mut Vm, c: &Call) -> JsResult {
    let n = arg_node(vm, c, 0)?;
    let message = arg_str(vm, c, 1)?;
    doc(vm).set_custom_validity(n, message);
    page_mut(vm).state_changed(n);
    Ok(Value::Undefined)
}

/// `invalidControls(form) -> [el, …]`
pub(super) fn n_invalid_controls(vm: &mut Vm, c: &Call) -> JsResult {
    let n = arg_node(vm, c, 0)?;
    let found = doc(vm).invalid_controls(n);
    Ok(wrap_all(vm, found))
}

/// `touchForm(form)`: the user tried to submit it.
pub(super) fn n_touch_form(vm: &mut Vm, c: &Call) -> JsResult {
    let n = arg_node(vm, c, 0)?;
    doc(vm).touch_form(n);
    page_mut(vm).state_changed(n);
    Ok(Value::Undefined)
}

/// `reportInvalid(el)`: show the user what is wrong with it.
pub(super) fn n_report_invalid(vm: &mut Vm, c: &Call) -> JsResult {
    let n = arg_node(vm, c, 0)?;
    super::natives::push_action(vm, Action::Invalid(n));
    Ok(Value::Undefined)
}

/// `formAssociate(el)`: a form-associated custom element.
pub(super) fn n_form_associate(vm: &mut Vm, c: &Call) -> JsResult {
    let n = arg_node(vm, c, 0)?;
    doc(vm).form.associated.entry(n).or_default();
    Ok(Value::Undefined)
}

fn item(vm: &mut Vm, list: &Value, i: usize) -> JsResult {
    vm.get_elem(list, &Value::Num(i as f64))
}

/// An entry's value as script hands it over: a string, or a file as
/// `[name, type, bytes, lastModified]`.
pub(super) fn entry_of(vm: &mut Vm, v: &Value) -> Result<Entry, Value> {
    if !matches!(v, Value::Obj(_)) {
        return Ok(Entry::Text(vm.to_string(v)?.to_rust()));
    }
    let name = item(vm, v, 0)?;
    let name = vm.to_string(&name)?.to_rust();
    let mime = item(vm, v, 1)?;
    let mime = vm.to_string(&mime)?.to_rust();
    let bytes = item(vm, v, 2)?;
    let bytes = net::bytes_of(vm, &bytes)?;
    let modified = item(vm, v, 3)?;
    let modified = vm.to_number(&modified)?;
    Ok(Entry::File(cs_dom::File {
        id: 0,
        name,
        path: String::new(),
        mime,
        modified,
        bytes: bytes.into(),
    }))
}

/// `setFormValue(el, [[name | null, value], …])`
pub(super) fn n_set_form_value(vm: &mut Vm, c: &Call) -> JsResult {
    let n = arg_node(vm, c, 0)?;
    let list = c.arg(1);
    let mut value = Vec::new();
    for i in 0..vm.length_of(&list)? {
        let pair = item(vm, &list, i)?;
        let name = item(vm, &pair, 0)?;
        let name = match name.is_nullish() {
            true => None,
            false => Some(vm.to_string(&name)?.to_rust()),
        };
        let v = item(vm, &pair, 1)?;
        value.push((name, entry_of(vm, &v)?));
    }
    doc(vm).form.associated.entry(n).or_default().value = value;
    Ok(Value::Undefined)
}

/// `setInternalValidity(el, flags, message)`
pub(super) fn n_set_internal_validity(vm: &mut Vm, c: &Call) -> JsResult {
    let n = arg_node(vm, c, 0)?;
    let flags = arg_num(vm, c, 1)? as u16;
    let message = arg_str(vm, c, 2)?;
    let a = doc(vm).form.associated.entry(n).or_default();
    (a.flags, a.message) = (flags, message);
    page_mut(vm).state_changed(n);
    Ok(Value::Undefined)
}

/// `valueAsNumber(input)`: NaN when it has none.
pub(super) fn n_value_as_number(vm: &mut Vm, c: &Call) -> JsResult {
    let n = arg_node(vm, c, 0)?;
    let d = doc(vm);
    let x = cs_dom::forms::as_number(d.input_type(n), &d.control_value(n));
    Ok(Value::Num(x.unwrap_or(f64::NAN)))
}

/// `fromNumber(type, x)`: the value string, `""` when there is none.
pub(super) fn n_from_number(vm: &mut Vm, c: &Call) -> JsResult {
    let ty = arg_str(vm, c, 0)?;
    let x = arg_num(vm, c, 1)?;
    Ok(s(&cs_dom::forms::from_number(&ty, x).unwrap_or_default()))
}

/// `stepped(input, n)`: the value `n` steps on, or null.
pub(super) fn n_stepped(vm: &mut Vm, c: &Call) -> JsResult {
    let n = arg_node(vm, c, 0)?;
    let by = arg_num(vm, c, 1)?;
    Ok(doc(vm).stepped(n, by).map_or(Value::Null, |v| s(&v)))
}

/// What the form would send, for the `formdata` event's listeners to
/// change: `[[name, value], …]` back from them.
pub(super) fn entries_of(vm: &mut Vm, list: &Value) -> Result<Vec<(String, Entry)>, Value> {
    let mut out = Vec::new();
    for i in 0..vm.length_of(list)? {
        let pair = item(vm, list, i)?;
        let name = item(vm, &pair, 0)?;
        let name = vm.to_string(&name)?.to_rust();
        let v = item(vm, &pair, 1)?;
        out.push((name, entry_of(vm, &v)?));
    }
    Ok(out)
}
