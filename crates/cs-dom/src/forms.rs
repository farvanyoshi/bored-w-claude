//! What HTML says about form controls: their state (value, checkedness,
//! selectedness), who owns them, and constraint validation. The cascade
//! (`:invalid`, `:disabled`), layout and the engine share it.

use std::collections::{HashMap, HashSet};

use crate::{byte_at, utf16_len, Change, Document, File, Namespace, NodeId, ROOT};

/// The "attribute" a [`Change::Attr`] names when the state of a control
/// changed and no attribute did.
pub const STATE: &str = "\0state";

/// The flags of a `ValidityState`, in the order of [`VALIDITY_NAMES`].
pub const VALUE_MISSING: u16 = 1;
pub const TYPE_MISMATCH: u16 = 2;
pub const PATTERN_MISMATCH: u16 = 4;
pub const TOO_LONG: u16 = 8;
pub const TOO_SHORT: u16 = 16;
pub const RANGE_UNDERFLOW: u16 = 32;
pub const RANGE_OVERFLOW: u16 = 64;
pub const STEP_MISMATCH: u16 = 128;
pub const BAD_INPUT: u16 = 256;
pub const CUSTOM_ERROR: u16 = 512;

pub const VALIDITY_NAMES: [&str; 10] = [
    "valueMissing",
    "typeMismatch",
    "patternMismatch",
    "tooLong",
    "tooShort",
    "rangeUnderflow",
    "rangeOverflow",
    "stepMismatch",
    "badInput",
    "customError",
];

/// One entry of what a form submits.
#[derive(Clone, Debug, PartialEq)]
pub enum Entry {
    Text(String),
    File(File),
}

/// What a form-associated custom element told its `ElementInternals`.
#[derive(Clone, Debug, Default)]
pub struct Associated {
    /// `setFormValue`: each entry, under the element's own name if None.
    pub value: Vec<(Option<String>, Entry)>,
    /// `setValidity`: the flags that are set, and the message for them.
    pub flags: u16,
    pub message: String,
}

/// The state of a document's controls that is not their value or
/// checkedness.
#[derive(Default)]
pub struct FormState {
    /// `setCustomValidity` messages.
    custom: HashMap<NodeId, String>,
    /// Fields whose value the user typed (only these can be too long or too
    /// short).
    pub edited: HashSet<NodeId>,
    /// Controls the user has changed or tried to submit (`:user-invalid`).
    pub touched: HashSet<NodeId>,
    /// Form-associated custom elements.
    pub associated: HashMap<NodeId, Associated>,
    /// Does the value fail the `pattern` attribute? (It takes a JavaScript
    /// engine; without one the attribute says nothing.)
    pub pattern_mismatch: Option<fn(&str, &str) -> bool>,
    /// Is the value an absolute URL?
    pub valid_url: Option<fn(&str) -> bool>,
}

const ASCII_WS: &[char] = &[' ', '\t', '\n', '\x0c', '\r'];

const INPUT_TYPES: [&str; 22] = [
    "text",
    "hidden",
    "search",
    "tel",
    "url",
    "email",
    "password",
    "date",
    "month",
    "week",
    "time",
    "datetime-local",
    "number",
    "range",
    "color",
    "checkbox",
    "radio",
    "file",
    "submit",
    "image",
    "reset",
    "button",
];

/// Input types with a text the `pattern`, `maxlength` and `minlength`
/// attributes speak of.
fn textual(ty: &str) -> bool {
    matches!(ty, "text" | "search" | "url" | "tel" | "email" | "password")
}

/// Input types whose value is a number, a date or a time.
pub fn ordered(ty: &str) -> bool {
    matches!(
        ty,
        "number" | "range" | "date" | "month" | "week" | "time" | "datetime-local"
    )
}

impl Document {
    /// The type of an `<input>`: lower case, `text` when unknown.
    pub fn input_type(&self, n: NodeId) -> &'static str {
        let ty = self.attr(n, "type").unwrap_or("text");
        INPUT_TYPES
            .iter()
            .find(|t| t.eq_ignore_ascii_case(ty))
            .copied()
            .unwrap_or("text")
    }

    /// Note that the state of `n` changed, and with it what its form and
    /// field sets match.
    pub fn note_state(&mut self, n: NodeId) {
        let mut at = vec![n];
        at.extend(self.form_owner(n));
        at.extend(self.ancestors(n).filter(|&a| self.is(a, "fieldset")));
        for node in at {
            self.changed(Change::Attr {
                node,
                name: STATE.into(),
                old: None,
            });
        }
    }

    /// Is `n` disabled, by itself or by the `<fieldset>` or `<optgroup>`
    /// around it?
    pub fn is_disabled(&self, n: NodeId) -> bool {
        let Some(e) = self.element(n) else {
            return false;
        };
        let associated = self.form.associated.contains_key(&n);
        if !associated
            && !(e.ns == Namespace::Html
                && matches!(
                    e.name.as_str(),
                    "button" | "input" | "select" | "textarea" | "fieldset" | "optgroup" | "option"
                ))
        {
            return false;
        }
        if e.attr("disabled").is_some() {
            return true;
        }
        if e.name == "option" {
            return self
                .parent(n)
                .is_some_and(|p| self.is(p, "optgroup") && self.attr(p, "disabled").is_some());
        }
        if e.name == "optgroup" {
            return false;
        }
        // what is in the first <legend> of a disabled field set is not
        let mut below = n;
        for a in self.ancestors(n) {
            if self.is(a, "fieldset") && self.attr(a, "disabled").is_some() {
                let legend = self.element_children(a).find(|&c| self.is(c, "legend"));
                if legend != Some(below) {
                    return true;
                }
            }
            below = a;
        }
        false
    }

    /// The form `n` belongs to.
    pub fn form_owner(&self, n: NodeId) -> Option<NodeId> {
        if let Some(id) = self.attr(n, "form") {
            let root = self.ancestors(n).last().unwrap_or(n);
            return self
                .descendants(root)
                .find(|&f| self.attr(f, "id") == Some(id))
                .filter(|&f| self.is(f, "form"));
        }
        self.ancestors(n).find(|&a| self.is(a, "form"))
    }

    /// The elements `form` owns that are listed in `form.elements`, in tree
    /// order, and its image buttons if `images`.
    pub fn form_controls(&self, form: NodeId, images: bool) -> Vec<NodeId> {
        let root = self.ancestors(form).last().unwrap_or(form);
        let listed = |n: NodeId| match self.tag(n) {
            Some("input") => images || self.input_type(n) != "image",
            Some("button" | "fieldset" | "object" | "output" | "select" | "textarea") => true,
            Some(_) => self.form.associated.contains_key(&n),
            None => false,
        };
        self.descendants(root)
            .filter(|&n| listed(n) && self.form_owner(n) == Some(form))
            .collect()
    }

    /// The radio buttons that share `n`'s group (including `n`).
    pub fn radio_group(&self, n: NodeId) -> Vec<NodeId> {
        let name = self.attr(n, "name").unwrap_or("");
        if name.is_empty() {
            return vec![n];
        }
        let form = self.form_owner(n);
        let root = self.ancestors(n).last().unwrap_or(n);
        self.descendants(root)
            .filter(|&r| {
                self.is(r, "input")
                    && self.input_type(r) == "radio"
                    && self.attr(r, "name") == Some(name)
                    && self.form_owner(r) == form
            })
            .collect()
    }

    pub fn is_checked(&self, n: NodeId) -> bool {
        self.checked
            .get(&n)
            .copied()
            .unwrap_or(self.attr(n, "checked").is_some())
    }

    /// Check or uncheck a checkbox or radio button (which unchecks the rest
    /// of its group).
    pub fn set_checked(&mut self, n: NodeId, on: bool) {
        let radio = on && self.is(n, "input") && self.input_type(n) == "radio";
        let mut group = if radio { self.radio_group(n) } else { vec![n] };
        if !group.contains(&n) {
            group.push(n);
        }
        let was: Vec<bool> = group.iter().map(|&r| self.is_checked(r)).collect();
        for &r in &group {
            self.checked.insert(r, r == n && on);
        }
        if !group
            .iter()
            .zip(&was)
            .any(|(&r, &was)| self.is_checked(r) != was)
        {
            return;
        }
        for (r, was) in group.into_iter().zip(was) {
            if self.is_checked(r) != was {
                self.changed(Change::Attr {
                    node: r,
                    name: "checked".into(),
                    old: None,
                });
            }
            // one choice can make all of the group valid
            self.note_state(r);
        }
    }

    /// The `<option>`s of a `<select>`.
    pub fn options(&self, select: NodeId) -> Vec<NodeId> {
        self.descendants(select)
            .filter(|&o| self.is(o, "option"))
            .collect()
    }

    /// How many rows the `size` attribute gives a `<select>` (0: not said).
    pub fn select_size(&self, select: NodeId) -> usize {
        let size = self.attr(select, "size");
        size.and_then(|s| s.trim().parse().ok()).unwrap_or(0)
    }

    /// The selected options of a `<select>`: at most one unless it is
    /// `multiple`.
    pub fn selected_options(&self, select: NodeId) -> Vec<NodeId> {
        let all = self.options(select);
        let explicit = |o: &NodeId| self.checked.get(o).copied();
        let on = |o: &NodeId| explicit(o).unwrap_or(self.attr(*o, "selected").is_some());
        if self.attr(select, "multiple").is_some() {
            return all.into_iter().filter(on).collect();
        }
        if let Some(o) = all.iter().rev().find(|o| on(o)) {
            return vec![*o];
        }
        // a list box, or one that was told to select nothing
        let told = !all.is_empty() && all.iter().all(|o| explicit(o) == Some(false));
        if told || self.select_size(select) > 1 {
            return Vec::new();
        }
        let first = all.iter().find(|&&o| !self.is_disabled(o));
        first.copied().into_iter().collect()
    }

    /// Index of the first selected option (-1 when there is none).
    pub fn selected_index(&self, select: NodeId) -> i64 {
        let Some(&first) = self.selected_options(select).first() else {
            return -1;
        };
        let at = self.options(select).iter().position(|&o| o == first);
        at.map_or(-1, |i| i as i64)
    }

    /// Select exactly the options `chosen` of `select`.
    pub fn select_options(&mut self, select: NodeId, chosen: &[NodeId]) {
        for o in self.options(select) {
            self.checked.insert(o, chosen.contains(&o));
        }
    }

    /// The value of an `<option>`.
    pub fn option_value(&self, option: NodeId) -> String {
        match self.attr(option, "value") {
            Some(v) => v.to_string(),
            None => self.option_text(option),
        }
    }

    /// The text of an `<option>`, with its white space collapsed.
    pub fn option_text(&self, option: NodeId) -> String {
        self.text_content(option)
            .split_ascii_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// What a control holds as the user sees it: for a number, date or time
    /// this can be text that is not (yet) a valid one.
    pub fn raw_value(&self, n: NodeId) -> String {
        if self.is(n, "select") {
            let first = self.selected_options(n).first().copied();
            return first.map(|o| self.option_value(o)).unwrap_or_default();
        }
        if self.is(n, "option") {
            return self.option_value(n);
        }
        if let Some(v) = self.values.get(&n) {
            return v.clone();
        }
        if self.is(n, "textarea") {
            return self.text_content(n);
        }
        let raw = self.attr(n, "value").unwrap_or("");
        if self.is(n, "input") {
            return self.sanitize_input(n, raw);
        }
        raw.to_string()
    }

    /// The value of a control as scripts and servers get it.
    pub fn control_value(&self, n: NodeId) -> String {
        if self.is(n, "input") {
            return match self.values.get(&n) {
                Some(v) => self.sanitize_input(n, v),
                None => self.raw_value(n),
            };
        }
        self.raw_value(n)
    }

    /// The HTML value sanitization algorithm for an `input` element: the
    /// value as its type allows it (`""` for a number, date or time that is
    /// not valid, a clamped range, a lowercase colour, single-line text, ...).
    pub fn sanitize_input(&self, n: NodeId, v: &str) -> String {
        let single_line = || v.replace(['\r', '\n'], "");
        match self.input_type(n) {
            "text" | "search" | "tel" | "password" => single_line(),
            "url" => single_line().trim_matches(ASCII_WS).to_string(),
            "email" => {
                let v = single_line();
                if self.attr(n, "multiple").is_some() {
                    let parts: Vec<&str> = v.split(',').map(|p| p.trim_matches(ASCII_WS)).collect();
                    parts.join(",")
                } else {
                    v.trim_matches(ASCII_WS).to_string()
                }
            }
            ty @ ("number" | "date" | "month" | "week" | "time") => match as_number(ty, v) {
                Some(_) => v.to_string(),
                None => String::new(),
            },
            ty @ "datetime-local" => match as_number(ty, v) {
                Some(x) => from_number(ty, x).unwrap_or_default(),
                None => String::new(),
            },
            "range" => {
                let (min, max) = self.range_limits(n);
                let mut x = as_number("range", v).unwrap_or(min + (max - min) / 2.0);
                x = x.clamp(min, max);
                // onto a step
                if let Some(step) = self.step(n) {
                    let base = self.step_base(n);
                    let mut s = base + ((x - base) / step).round() * step;
                    if s > max + step * 1e-9 {
                        s -= step;
                    }
                    if s < min - step * 1e-9 {
                        s += step;
                    }
                    if s >= min - step * 1e-9 && s <= max + step * 1e-9 {
                        x = tidy(s);
                    }
                }
                format_number(x)
            }
            "color" => {
                let hex = v.strip_prefix('#').unwrap_or("");
                if hex.len() == 6 && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
                    v.to_ascii_lowercase()
                } else {
                    "#000000".into()
                }
            }
            _ => v.to_string(),
        }
    }

    /// The `min` or `max` attribute of a number, date, time or range.
    fn limit(&self, n: NodeId, name: &str) -> Option<f64> {
        as_number(self.input_type(n), self.attr(n, name)?)
    }

    /// The ends of a slider.
    pub fn range_limits(&self, n: NodeId) -> (f64, f64) {
        let min = self.limit(n, "min").unwrap_or(0.0);
        (min, self.limit(n, "max").unwrap_or(100.0).max(min))
    }

    /// The step of a number, date or time, in the units of [`as_number`];
    /// None for any.
    pub fn step(&self, n: NodeId) -> Option<f64> {
        let ty = self.input_type(n);
        let (scale, default) = step_units(ty);
        let step = self.attr(n, "step");
        if step.is_some_and(|s| s.eq_ignore_ascii_case("any")) {
            return None;
        }
        let given = step.and_then(|s| as_number("number", s));
        let mut steps = given.filter(|&s| s > 0.0).unwrap_or(default);
        if matches!(ty, "date" | "month" | "week") {
            steps = steps.round().max(1.0);
        }
        Some(steps * scale)
    }

    /// What the steps count from.
    pub fn step_base(&self, n: NodeId) -> f64 {
        let ty = self.input_type(n);
        self.limit(n, "min")
            .or_else(|| as_number(ty, self.attr(n, "value")?))
            // the Monday of 1970-W01
            .unwrap_or(if ty == "week" { -259_200_000.0 } else { 0.0 })
    }

    /// `stepUp(count)` (down for a negative count): the new value, or None
    /// when the input can't be stepped.
    pub fn stepped(&self, n: NodeId, count: f64) -> Option<String> {
        let ty = self.input_type(n);
        if !ordered(ty) {
            return None;
        }
        let step = self.step(n)?;
        let base = self.step_base(n);
        let (min, max) = match ty {
            "range" => {
                let (a, b) = self.range_limits(n);
                (Some(a), Some(b))
            }
            _ => (self.limit(n, "min"), self.limit(n, "max")),
        };
        let was = as_number(ty, &self.control_value(n));
        let mut x = was.unwrap_or(0.0);
        let at = (x - base) / step;
        x = if (at - at.round()).abs() > 1e-7 {
            // to the next step in that direction first
            let next = if count < 0.0 { at.floor() } else { at.ceil() };
            base + next * step
        } else {
            x + count * step
        };
        if let Some(min) = min.filter(|&m| x < m) {
            x = base + ((min - base) / step - 1e-9).ceil() * step;
        }
        if let Some(max) = max.filter(|&m| x > m) {
            x = base + ((max - base) / step + 1e-9).floor() * step;
        }
        from_number(ty, tidy(x))
    }

    // ------------------------------------------------------------ validation

    /// `setCustomValidity`.
    pub fn set_custom_validity(&mut self, n: NodeId, message: String) {
        if message.is_empty() {
            self.form.custom.remove(&n);
        } else {
            self.form.custom.insert(n, message);
        }
    }

    /// Is `n` something `willValidate` can be true for?
    fn validates(&self, n: NodeId) -> bool {
        self.form.associated.contains_key(&n)
            || matches!(
                self.tag(n),
                Some("input" | "select" | "textarea" | "button")
            ) && self.element(n).is_some_and(|e| e.ns == Namespace::Html)
    }

    /// `willValidate`: is `n` checked before its form is submitted?
    pub fn will_validate(&self, n: NodeId) -> bool {
        if !self.validates(n) || self.is_disabled(n) {
            return false;
        }
        let readonly = self.attr(n, "readonly").is_some();
        let barred = match self.tag(n) {
            Some("input") => {
                let ty = self.input_type(n);
                matches!(ty, "hidden" | "reset" | "button")
                    || readonly && (textual(ty) || ordered(ty) && ty != "range")
            }
            Some("button") => self.attr(n, "type").is_some_and(|t| {
                ["reset", "button"]
                    .iter()
                    .any(|k| t.eq_ignore_ascii_case(k))
            }),
            Some("textarea") => readonly,
            Some("select") => false,
            _ => readonly,
        };
        !barred && !self.ancestors(n).any(|a| self.is(a, "datalist"))
    }

    /// The flags of `n`'s `ValidityState`; 0 means valid.
    pub fn validity(&self, n: NodeId) -> u16 {
        if let Some(a) = self.form.associated.get(&n) {
            return a.flags;
        }
        if !self.validates(n) {
            return 0;
        }
        let mut flags = 0;
        if self.form.custom.contains_key(&n) {
            flags |= CUSTOM_ERROR;
        }
        let required = self.attr(n, "required").is_some();
        let mutable = !self.is_disabled(n) && self.attr(n, "readonly").is_none();
        match self.tag(n) {
            Some("select") if required => {
                let chosen = self.selected_options(n);
                // the first option, without a value, only asks to choose
                let placeholder = self.attr(n, "multiple").is_none()
                    && self.select_size(n) <= 1
                    && chosen.first() == self.options(n).first()
                    && chosen.first().is_some_and(|&o| {
                        self.parent(o) == Some(n) && self.option_value(o).is_empty()
                    });
                if chosen.is_empty() || placeholder {
                    flags |= VALUE_MISSING;
                }
            }
            Some("textarea") => {
                let v = self.raw_value(n).replace("\r\n", "\n");
                if required && mutable && v.is_empty() {
                    flags |= VALUE_MISSING;
                }
                flags |= self.length_flags(n, &v);
            }
            Some("input") => flags |= self.input_validity(n, required, mutable),
            _ => {}
        }
        flags
    }

    fn length_flags(&self, n: NodeId, v: &str) -> u16 {
        if !self.form.edited.contains(&n) || v.is_empty() {
            return 0;
        }
        let len = utf16_len(v);
        let limit = |name| {
            self.attr(n, name)
                .and_then(|a| a.trim().parse::<usize>().ok())
        };
        let mut flags = 0;
        if limit("maxlength").is_some_and(|m| len > m) {
            flags |= TOO_LONG;
        }
        if limit("minlength").is_some_and(|m| len < m) {
            flags |= TOO_SHORT;
        }
        flags
    }

    fn input_validity(&self, n: NodeId, required: bool, mutable: bool) -> u16 {
        let ty = self.input_type(n);
        match ty {
            "checkbox" => {
                return match required && !self.is_checked(n) {
                    true => VALUE_MISSING,
                    false => 0,
                };
            }
            "radio" => {
                let group = self.radio_group(n);
                let required = group.iter().any(|&r| self.attr(r, "required").is_some());
                let none = !group.iter().any(|&r| self.is_checked(r));
                return if required && none { VALUE_MISSING } else { 0 };
            }
            "file" => {
                let none = self.files.get(&n).is_none_or(|f| f.is_empty());
                return if required && none { VALUE_MISSING } else { 0 };
            }
            "hidden" | "submit" | "image" | "reset" | "button" | "color" => return 0,
            _ => {}
        }
        let value = self.control_value(n);
        let mut flags = 0;
        if required && mutable && value.is_empty() && ty != "range" {
            flags |= VALUE_MISSING;
        }
        if ordered(ty) && value.is_empty() {
            let typed = self.values.get(&n);
            if typed.is_some_and(|v| !v.is_empty()) {
                flags |= BAD_INPUT;
            }
            return flags;
        }
        if value.is_empty() {
            return flags;
        }
        if textual(ty) {
            let several = ty == "email" && self.attr(n, "multiple").is_some();
            let parts: Vec<&str> = match several {
                true => value.split(',').collect(),
                false => vec![&value],
            };
            if ty == "email" && !parts.iter().all(|p| valid_email(p)) {
                flags |= TYPE_MISMATCH;
            }
            if ty == "url" && !self.form.valid_url.is_none_or(|f| f(&value)) {
                flags |= TYPE_MISMATCH;
            }
            if let (Some(pattern), Some(mismatch)) =
                (self.attr(n, "pattern"), self.form.pattern_mismatch)
            {
                if parts.iter().any(|p| mismatch(pattern, p)) {
                    flags |= PATTERN_MISMATCH;
                }
            }
            return flags | self.length_flags(n, &value);
        }
        if let Some(x) = as_number(ty, &value) {
            let (min, max) = (self.limit(n, "min"), self.limit(n, "max"));
            match (min, max) {
                // a time range may go over midnight
                (Some(a), Some(b)) if ty == "time" && a > b => {
                    if x > b && x < a {
                        flags |= RANGE_UNDERFLOW | RANGE_OVERFLOW;
                    }
                }
                _ => {
                    if min.is_some_and(|m| x < m) {
                        flags |= RANGE_UNDERFLOW;
                    }
                    if max.is_some_and(|m| x > m) {
                        flags |= RANGE_OVERFLOW;
                    }
                }
            }
            if let Some(step) = self.step(n) {
                let at = (x - self.step_base(n)) / step;
                if (at - at.round()).abs() > 1e-7 {
                    flags |= STEP_MISMATCH;
                }
            }
        }
        flags
    }

    /// `validationMessage`: what to tell the user about `n`.
    pub fn validation_message(&self, n: NodeId) -> String {
        if !self.will_validate(n) {
            return String::new();
        }
        let flags = self.validity(n);
        if flags == 0 {
            return String::new();
        }
        if let Some(a) = self.form.associated.get(&n) {
            return a.message.clone();
        }
        if let Some(m) = self.form.custom.get(&n) {
            return m.clone();
        }
        let ty = match self.tag(n) {
            Some("input") => self.input_type(n),
            Some(tag) => tag,
            None => "",
        };
        let attr = |a: &str| self.attr(n, a).unwrap_or("").to_string();
        if flags & VALUE_MISSING != 0 {
            return match ty {
                "checkbox" => "Please check this box if you want to proceed.",
                "radio" => "Please select one of these options.",
                "file" => "Please select a file.",
                "select" => "Please select an item in the list.",
                _ => "Please fill out this field.",
            }
            .into();
        }
        if flags & BAD_INPUT != 0 {
            return match ty {
                "number" => "Please enter a number.".into(),
                _ => format!("Please enter a valid value ({}).", value_form(ty)),
            };
        }
        if flags & TYPE_MISMATCH != 0 {
            return match ty {
                "email" => "Please enter an email address.",
                _ => "Please enter a URL.",
            }
            .into();
        }
        if flags & TOO_LONG != 0 {
            return format!(
                "Please shorten this text to {} characters or less.",
                attr("maxlength").trim()
            );
        }
        if flags & TOO_SHORT != 0 {
            return format!(
                "Please lengthen this text to {} characters or more.",
                attr("minlength").trim()
            );
        }
        if flags & PATTERN_MISMATCH != 0 {
            let title: String = attr("title").chars().take(200).collect();
            return match title.is_empty() {
                true => "Please match the requested format.".into(),
                false => format!("Please match the requested format: {title}"),
            };
        }
        let time = ty == "time";
        if time && flags & RANGE_UNDERFLOW != 0 && flags & RANGE_OVERFLOW != 0 {
            return format!(
                "Value must be {} or later, or {} or earlier.",
                attr("min"),
                attr("max")
            );
        }
        if flags & RANGE_UNDERFLOW != 0 {
            return format!("Value must be {} or more.", attr("min"));
        }
        if flags & RANGE_OVERFLOW != 0 {
            return format!("Value must be {} or less.", attr("max"));
        }
        let (step, base) = (self.step(n), self.step_base(n));
        let x = as_number(ty, &self.control_value(n));
        match (step, x) {
            (Some(step), Some(x)) => {
                let low = base + ((x - base) / step).floor() * step;
                let show = |v: f64| from_number(ty, tidy(v)).unwrap_or_default();
                format!(
                    "Please enter a valid value. The nearest are {} and {}.",
                    show(low),
                    show(low + step)
                )
            }
            _ => "Please enter a valid value.".into(),
        }
    }

    /// Does `:valid` (true) or `:invalid` (false) match `n`? Neither does
    /// for what is not checked.
    pub fn validity_of(&self, n: NodeId) -> Option<bool> {
        if self.is(n, "form") {
            return Some(self.invalid_controls(n).is_empty());
        }
        if self.is(n, "fieldset") {
            let mut inside = self.descendants(n);
            return Some(!inside.any(|c| self.will_validate(c) && self.validity(c) != 0));
        }
        self.will_validate(n).then(|| self.validity(n) == 0)
    }

    /// The controls that keep `form` from being submitted.
    pub fn invalid_controls(&self, form: NodeId) -> Vec<NodeId> {
        let mut out = self.form_controls(form, true);
        out.retain(|&c| self.will_validate(c) && self.validity(c) != 0);
        out
    }

    /// Does `:in-range` (true) or `:out-of-range` (false) match `n`?
    pub fn in_range(&self, n: NodeId) -> Option<bool> {
        if !self.is(n, "input") || !self.will_validate(n) {
            return None;
        }
        let ty = self.input_type(n);
        let limited = self.limit(n, "min").is_some() || self.limit(n, "max").is_some();
        if !ordered(ty) || !(limited || ty == "range") {
            return None;
        }
        Some(self.validity(n) & (RANGE_UNDERFLOW | RANGE_OVERFLOW) == 0)
    }

    /// The user tried to submit `form`: what it holds may now be called
    /// wrong (`:user-invalid`).
    pub fn touch_form(&mut self, form: NodeId) {
        let controls = self.form_controls(form, true);
        self.form.touched.extend(controls);
    }

    /// `form.reset()`: every control the form owns goes back to its default
    /// state. The dirty value, checkedness or selection is dropped, so the
    /// value attribute, `checked` attribute, `selected` option or text
    /// content applies.
    pub fn reset_form(&mut self, form: NodeId) {
        for n in self.form_controls(form, false) {
            self.values.remove(&n);
            self.checked.remove(&n);
            self.files.remove(&n);
            self.form.edited.remove(&n);
            self.form.touched.remove(&n);
            if self.is(n, "select") {
                for o in self.options(n) {
                    self.checked.remove(&o);
                }
            }
        }
        self.note_state(form);
    }

    /// The first submit button of `form`: what Enter in a field presses.
    pub fn default_button(&self, form: NodeId) -> Option<NodeId> {
        self.form_controls(form, true)
            .into_iter()
            .find(|&c| self.is_submit_button(c))
    }

    pub fn is_submit_button(&self, n: NodeId) -> bool {
        match self.tag(n) {
            Some("button") => !self.attr(n, "type").is_some_and(|t| {
                ["reset", "button"]
                    .iter()
                    .any(|k| t.eq_ignore_ascii_case(k))
            }),
            Some("input") => matches!(self.input_type(n), "submit" | "image"),
            _ => false,
        }
    }

    /// May Enter in a field submit `form`, which has no submit button? Only
    /// if it is the one field to type in.
    pub fn submits_on_enter(&self, form: NodeId) -> bool {
        let fields = self.form_controls(form, false).into_iter().filter(|&c| {
            self.is(c, "input")
                && (textual(self.input_type(c)) || ordered(self.input_type(c)))
                && self.input_type(c) != "range"
        });
        fields.count() <= 1
    }

    /// Cut a value to what `maxlength` lets the user type.
    pub fn room_for<'t>(&self, n: NodeId, rest: usize, text: &'t str) -> &'t str {
        let max = self
            .attr(n, "maxlength")
            .and_then(|m| m.trim().parse::<usize>().ok());
        match max {
            Some(max) => &text[..byte_at(text, max.saturating_sub(rest))],
            None => text,
        }
    }

    /// The first element of the document with this id that is a `<datalist>`.
    pub fn datalist(&self, input: NodeId) -> Option<NodeId> {
        let id = self.attr(input, "list")?;
        self.descendants(ROOT)
            .find(|&d| self.attr(d, "id") == Some(id))
            .filter(|&d| self.is(d, "datalist"))
    }
}

/// Is `s` an email address, as HTML defines one?
fn valid_email(s: &str) -> bool {
    let Some((local, domain)) = s.split_once('@') else {
        return false;
    };
    let local_ok = !local.is_empty()
        && local
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || ".!#$%&'*+/=?^_`{|}~-".contains(c));
    let label_ok = |l: &str| {
        !l.is_empty()
            && l.len() <= 63
            && !l.starts_with('-')
            && !l.ends_with('-')
            // (browsers turn other scripts into ASCII first)
            && l.chars().all(|c| c.is_alphanumeric() || c == '-')
    };
    local_ok && domain.split('.').all(label_ok)
}

/// The units of the `step` attribute of a type: its size in the units of
/// [`as_number`], and the step when none is given.
fn step_units(ty: &str) -> (f64, f64) {
    match ty {
        "date" => (DAY, 1.0),
        "week" => (7.0 * DAY, 1.0),
        "time" | "datetime-local" => (1000.0, 60.0),
        _ => (1.0, 1.0),
    }
}

/// How the value of a date or time type is written.
pub fn value_form(ty: &str) -> &'static str {
    match ty {
        "date" => "YYYY-MM-DD",
        "month" => "YYYY-MM",
        "week" => "YYYY-Www",
        "time" => "HH:MM",
        "datetime-local" => "YYYY-MM-DD HH:MM",
        _ => "",
    }
}

const DAY: f64 = 86_400_000.0;

/// Round away what floating point left over.
fn tidy(x: f64) -> f64 {
    let y = (x * 1e9).round() / 1e9;
    if y.is_finite() {
        y
    } else {
        x
    }
}

/// A number as script sees it: whole numbers without a fraction.
pub fn format_number(x: f64) -> String {
    if x == 0.0 {
        "0".into() // (not "-0")
    } else if x.abs() >= 1e21 {
        format!("{x:e}")
    } else {
        format!("{x}")
    }
}

/// A valid floating-point number: `-?(digits | . digits)(e[+-]?digits)?`.
fn valid_float(s: &str) -> bool {
    let b = s.as_bytes();
    let digits = |i: &mut usize| {
        let start = *i;
        while *i < b.len() && b[*i].is_ascii_digit() {
            *i += 1;
        }
        *i - start
    };
    let mut i = 0;
    if b.first() == Some(&b'-') {
        i += 1;
    }
    let int_digits = digits(&mut i);
    let mut frac_digits = 0;
    if b.get(i) == Some(&b'.') {
        i += 1;
        frac_digits = digits(&mut i);
        if frac_digits == 0 {
            return false;
        }
    }
    if int_digits == 0 && frac_digits == 0 {
        return false;
    }
    if matches!(b.get(i), Some(b'e' | b'E')) {
        i += 1;
        if matches!(b.get(i), Some(b'-' | b'+')) {
            i += 1;
        }
        if digits(&mut i) == 0 {
            return false;
        }
    }
    i == b.len()
}

/// Exactly `len` digits, or at least that many when `more`.
fn digits(s: &str, len: usize, more: bool) -> Option<u32> {
    let right = s.len() == len || more && s.len() > len && s.len() <= 6;
    (right && s.bytes().all(|b| b.is_ascii_digit()))
        .then(|| s.parse().ok())
        .flatten()
}

pub fn month_days(year: i64, month: u32) -> u32 {
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    match month {
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => 31,
    }
}

/// Days from 1970-01-01 to a date of the Gregorian calendar.
pub fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (i64::from(month) + 9) % 12;
    let doy = (153 * mp + 2) / 5 + i64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// The date `days` after 1970-01-01.
pub fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

/// The day of the week, Monday = 0.
pub fn weekday(days: i64) -> u32 {
    (days + 3).rem_euclid(7) as u32
}

/// The Monday of week 1 of `year`: the week with the 4th of January.
fn first_monday(year: i64) -> i64 {
    let jan4 = days_from_civil(year, 1, 4);
    jan4 - i64::from(weekday(jan4))
}

/// `YYYY-MM-DD` as days since 1970.
fn parse_date(s: &str) -> Option<i64> {
    let mut parts = s.split('-');
    let y = digits(parts.next()?, 4, true)?;
    let m = digits(parts.next()?, 2, false)?;
    let d = digits(parts.next()?, 2, false)?;
    let y = i64::from(y);
    let ok =
        parts.next().is_none() && y > 0 && (1..=12).contains(&m) && d >= 1 && d <= month_days(y, m);
    ok.then(|| days_from_civil(y, m, d))
}

/// `HH:MM[:SS[.sss]]` as milliseconds since midnight.
fn parse_time(s: &str) -> Option<i64> {
    let mut parts = s.split(':');
    let h = digits(parts.next()?, 2, false).filter(|&h| h <= 23)?;
    let m = digits(parts.next()?, 2, false).filter(|&m| m <= 59)?;
    let mut ms = i64::from(h * 60 + m) * 60_000;
    if let Some(sec) = parts.next() {
        let (whole, frac) = match sec.split_once('.') {
            Some((w, f)) => (w, Some(f)),
            None => (sec, None),
        };
        ms += i64::from(digits(whole, 2, false).filter(|&s| s <= 59)?) * 1000;
        if let Some(f) = frac {
            if !(1..=3).contains(&f.len()) || !f.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            let scale = [100, 10, 1][f.len() - 1];
            ms += f.parse::<i64>().ok()? * scale;
        }
    }
    parts.next().is_none().then_some(ms)
}

/// The value of a number, date or time input as `valueAsNumber` has it:
/// the number; for dates, weeks and local times milliseconds since 1970;
/// for months, months since 1970; for times, milliseconds since midnight.
pub fn as_number(ty: &str, s: &str) -> Option<f64> {
    match ty {
        "number" | "range" => {
            let x = valid_float(s).then(|| s.parse::<f64>().ok()).flatten();
            x.filter(|x| x.is_finite())
        }
        "date" => Some(parse_date(s)? as f64 * DAY),
        "month" => {
            let (y, m) = s.split_once('-')?;
            let y = digits(y, 4, true).filter(|&y| y > 0)?;
            let m = digits(m, 2, false).filter(|m| (1..=12).contains(m))?;
            Some((f64::from(y) - 1970.0) * 12.0 + f64::from(m) - 1.0)
        }
        "week" => {
            let (y, w) = s.split_once("-W")?;
            let y = i64::from(digits(y, 4, true).filter(|&y| y > 0)?);
            let w = i64::from(digits(w, 2, false).filter(|&w| w >= 1)?);
            let monday = first_monday(y) + (w - 1) * 7;
            (monday < first_monday(y + 1)).then_some(monday as f64 * DAY)
        }
        "time" => Some(parse_time(s)? as f64),
        "datetime-local" => {
            let (d, t) = s.split_once('T').or_else(|| s.split_once(' '))?;
            Some(parse_date(d)? as f64 * DAY + parse_time(t)? as f64)
        }
        _ => None,
    }
}

fn time_string(ms: i64) -> String {
    let (h, m) = (ms / 3_600_000, ms / 60_000 % 60);
    let (s, milli) = (ms / 1000 % 60, ms % 1000);
    let mut out = format!("{h:02}:{m:02}");
    if s != 0 || milli != 0 {
        out += &format!(":{s:02}");
    }
    if milli != 0 {
        let f = format!("{milli:03}");
        out += &format!(".{}", f.trim_end_matches('0'));
    }
    out
}

/// The value string for a number of [`as_number`]; None when it has none.
pub fn from_number(ty: &str, x: f64) -> Option<String> {
    if !x.is_finite() {
        return None;
    }
    let date = |days: i64| {
        let (y, m, d) = civil_from_days(days);
        (1..=275_760)
            .contains(&y)
            .then(|| format!("{y:04}-{m:02}-{d:02}"))
    };
    // (far past the last date a script has)
    let in_time = x.abs() <= 8.64e15;
    match ty {
        "number" | "range" => Some(format_number(x)),
        "date" if in_time => date((x / DAY).floor() as i64),
        "month" if x.abs() < 1e7 => {
            let months = x.floor() as i64;
            let y = 1970 + months.div_euclid(12);
            let m = months.rem_euclid(12) + 1;
            (y >= 1).then(|| format!("{y:04}-{m:02}"))
        }
        "week" if in_time => {
            let days = (x / DAY).floor() as i64;
            // the year of a week is that of its Thursday
            let thursday = days - i64::from(weekday(days)) + 3;
            let y = civil_from_days(thursday).0;
            let w = (thursday - first_monday(y)) / 7 + 1;
            (y >= 1).then(|| format!("{y:04}-W{w:02}"))
        }
        "time" if in_time => Some(time_string((x as i64).rem_euclid(86_400_000))),
        "datetime-local" if in_time => {
            let ms = x as i64;
            let d = date(ms.div_euclid(86_400_000))?;
            Some(format!("{d}T{}", time_string(ms.rem_euclid(86_400_000))))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_and_times() {
        for (ty, s) in [
            ("date", "2026-12-24"),
            ("date", "2000-02-29"),
            ("month", "1969-12"),
            ("week", "2026-W53"),
            ("week", "2024-W01"),
            ("time", "23:59:59.5"),
            ("datetime-local", "1969-07-20T20:17"),
        ] {
            let x = as_number(ty, s).unwrap_or_else(|| panic!("{ty} {s}"));
            assert_eq!(from_number(ty, x).as_deref(), Some(s), "{ty}");
        }
        for (ty, s) in [
            ("date", "2026-02-29"),
            ("date", "26-01-01"),
            ("week", "2025-W53"),
            ("time", "24:00"),
            ("month", "2026-13"),
            ("number", "1."),
        ] {
            assert_eq!(as_number(ty, s), None, "{ty} {s}");
        }
        assert_eq!(
            weekday(as_number("date", "2026-12-24").unwrap() as i64 / 86_400_000),
            3
        );
    }

    #[test]
    fn email_addresses() {
        assert!(valid_email("a.b+c@example.co"));
        assert!(valid_email("a@localhost"));
        for bad in ["a", "a@", "@b.c", "a b@c.d", "a@b..c", "a@-b.c"] {
            assert!(!valid_email(bad), "{bad}");
        }
    }
}
