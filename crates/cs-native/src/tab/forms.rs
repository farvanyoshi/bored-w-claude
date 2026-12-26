//! What the user does with form controls: submitting (and being told what
//! is wrong), the pickers of `<select>`, dates and colours, sliders, and
//! the keys that step through values.

use cs_api::{
    ChoiceItem, DialogKind, Key, KeyInput, LogLevel, Modifiers, MouseButton, MouseInput, MouseKind,
    TabEvent, ValueKind,
};
use cs_dom::NodeId;

use super::asking::Question;
use super::TabCore;
use crate::csp::Use;
use crate::forms::{form_body, form_entries, FormType};

/// The most options a picker offers, and the most of a text of the page's
/// that a question or a message holds.
const MAX_OPTIONS: usize = 10_000;
const MAX_LABEL: usize = 120;

/// Text of the page's, fit to show: one line, and not too long.
fn plain(s: &str) -> String {
    let words = s.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut out: String = words.chars().filter(|c| !c.is_control()).collect();
    if let Some((end, _)) = out.char_indices().nth(MAX_LABEL) {
        out.truncate(end);
        out.push('…');
    }
    out
}

fn picker_kind(ty: &str) -> Option<ValueKind> {
    Some(match ty {
        "date" => ValueKind::Date,
        "month" => ValueKind::Month,
        "week" => ValueKind::Week,
        "time" => ValueKind::Time,
        "datetime-local" => ValueKind::DateTime,
        "color" => ValueKind::Color,
        _ => return None,
    })
}

impl TabCore {
    /// What the control `n` is called: its label, or what stands in for one.
    fn field_name(&self, n: NodeId) -> String {
        let Some(p) = self.page.as_ref() else {
            return String::new();
        };
        let d = &p.doc;
        let id = d.attr(n, "id");
        let label = d.descendants(cs_dom::ROOT).find(|&l| {
            d.is(l, "label")
                && match d.attr(l, "for") {
                    Some(f) => Some(f) == id,
                    None => d.ancestors(n).any(|a| a == l),
                }
        });
        // without the text of the controls inside it
        let text = |l: NodeId| {
            let own = d.descendants(l).filter(|&t| {
                !d.ancestors(t)
                    .take_while(|&a| a != l)
                    .any(|a| matches!(d.tag(a), Some("select" | "textarea")))
            });
            own.filter_map(|t| d.text(t)).collect::<String>()
        };
        let name = label
            .map(text)
            .filter(|t| !t.trim().is_empty())
            .or_else(|| {
                ["aria-label", "placeholder", "title", "name"]
                    .iter()
                    .find_map(|a| d.attr(n, a).map(str::to_string))
            })
            .unwrap_or_default();
        plain(name.trim().trim_end_matches([':', '*']))
    }

    // ------------------------------------------------------------ submitting

    /// Submit a form as the user asked: with JavaScript `dom.js` checks it,
    /// fires `submit` (which may cancel) and queues the submission.
    pub(super) fn request_submit(&mut self, form: Option<NodeId>, submitter: Option<NodeId>) {
        let Some(f) = form else { return };
        if self.js_on() {
            self.js_task(|js| js.submit(f, submitter));
            return;
        }
        let Some(p) = self.page.as_mut() else { return };
        p.doc.touch_form(f);
        p.state_changed(f);
        let skip = p.doc.attr(f, "novalidate").is_some()
            || submitter.is_some_and(|s| p.doc.attr(s, "formnovalidate").is_some());
        if !skip {
            if let Some(&bad) = p.doc.invalid_controls(f).first() {
                return self.report_invalid(bad);
            }
        }
        let method = submitter
            .and_then(|s| p.doc.attr(s, "formmethod"))
            .or_else(|| p.doc.attr(f, "method"));
        if method.is_some_and(|m| m.eq_ignore_ascii_case("dialog")) {
            let dialog = p.doc.ancestors(f).find(|&a| p.doc.is(a, "dialog"));
            if let Some(d) = dialog {
                p.doc.remove_attr(d, "open");
                p.style_dirty = true;
            }
            return;
        }
        self.submit_form(Some(f), submitter);
    }

    /// Enter in a field: press the form's submit button, or without one
    /// submit a form that has just this field.
    pub(super) fn implicit_submit(&mut self, field: NodeId) {
        let Some(p) = self.page.as_ref() else { return };
        let Some(form) = p.doc.form_owner(field) else {
            return;
        };
        let button = p.doc.default_button(form);
        let alone = p.doc.submits_on_enter(form);
        let disabled = button.is_some_and(|b| p.doc.is_disabled(b));
        self.commit_typing(field);
        match button {
            Some(b) if !disabled => self.activate(b, Modifiers::default()),
            None if alone => self.request_submit(Some(form), None),
            _ => {}
        }
    }

    /// The user is done with what they typed in `field`: `change`.
    fn commit_typing(&mut self, field: NodeId) {
        if self.focus != Some(field) {
            return;
        }
        let now = self.value_of(field);
        if self.focus_value.as_ref().is_some_and(|was| *was != now) {
            self.focus_value = Some(now);
            if self.js_on() {
                self.js_task(|js| js.simple(Some(field), "change", true, false));
            }
        }
    }

    /// Show the user what is wrong with the control `n`.
    pub(super) fn report_invalid(&mut self, n: NodeId) {
        let Some(p) = self.page.as_mut() else { return };
        let mut message = p.doc.validation_message(n);
        if message.is_empty() {
            return;
        }
        let theirs = p.doc.form.associated.contains_key(&n)
            || p.doc.validity(n) & cs_dom::forms::CUSTOM_ERROR != 0;
        message = plain(&message);
        if theirs {
            message = format!("the page says “{message}”");
        }
        p.doc.form.touched.insert(n);
        p.state_changed(n);
        if self.is_focusable(n) {
            self.set_focus(Some(n));
        }
        if !self.is_hidden() {
            self.lay_out();
        }
        self.scroll_into_view(n);
        let name = self.field_name(n);
        let text = match name.is_empty() {
            true => format!("Form not sent: {message}"),
            false => format!("Form not sent, {name}: {message}"),
        };
        self.events.push(TabEvent::Notice(text));
    }

    pub(super) fn reset_form(&mut self, form: NodeId) {
        let Some(p) = self.page.as_mut() else { return };
        p.doc.reset_form(form);
        p.style_dirty = true;
        p.layout_dirty = true;
    }

    pub(super) fn submit_form(&mut self, form: Option<NodeId>, submitter: Option<NodeId>) {
        let Some(form) = form else { return };
        let Some(p) = self.page.as_ref() else { return };
        let mut entries = form_entries(&p.doc, form, submitter);
        if self.js_wants("formdata") {
            let changed = self.js_task(|js| js.form_data(form, submitter));
            if let Some(changed) = changed.flatten() {
                entries = changed;
            }
        }
        let Some(p) = self.page.as_ref() else { return };
        let d = &p.doc;
        let attr = |k: &str| {
            submitter
                .and_then(|s| d.attr(s, &format!("form{k}")))
                .or_else(|| d.attr(form, k))
                .map(str::to_string)
        };
        let action = attr("action").filter(|a| !a.trim().is_empty());
        let target = match action {
            Some(a) => p.base.join(a.trim()),
            None => Ok(p.url.clone()),
        };
        let Ok(mut target) = target else { return };
        if p.csp.upgrades() && !target.is_potentially_trustworthy() {
            cs_net::hsts::to_https(&mut target);
        }
        let method = attr("method").unwrap_or_default().to_ascii_lowercase();
        let enctype = attr("enctype").unwrap_or_default();
        let name = attr("target")
            .or_else(|| p.base_target().map(str::to_string))
            .unwrap_or_default();
        if !p.sandbox.forms {
            return self.log(
                LogLevel::Error,
                "Blocked a form submission: the page is sandboxed.".into(),
            );
        }
        if let Err(why) = p.csp.allows(Use::Form, &p.origin, &target, false) {
            return self.log(LogLevel::Error, why);
        }
        if method == "post" {
            let how = match enctype.to_ascii_lowercase().as_str() {
                "multipart/form-data" => FormType::Multipart,
                "text/plain" => FormType::Plain,
                _ => FormType::UrlEncoded,
            };
            let post = form_body(&entries, how);
            self.under_policy_of(Some(form), |c| {
                c.go_to(&target.to_string(), Some(post), &name)
            });
        } else {
            let (query, _) = form_body(&entries, FormType::UrlEncoded);
            target.query = String::from_utf8(query).ok();
            target.fragment = None;
            self.under_policy_of(Some(form), |c| c.go_to(&target.to_string(), None, &name));
        }
    }

    // ------------------------------------------------------------ activation

    /// The default action of a click on a control, on pages without
    /// scripts.
    pub(super) fn activate_control(&mut self, n: NodeId) {
        let Some(p) = self.page.as_mut() else { return };
        if p.doc.is_disabled(n) {
            return;
        }
        let kind = match p.doc.tag(n) {
            Some("input") => p.doc.input_type(n),
            Some("button") if p.doc.is_submit_button(n) => "submit",
            Some("button") => match p.doc.attr(n, "type") {
                Some(t) if t.eq_ignore_ascii_case("reset") => "reset",
                _ => return,
            },
            Some("select") => "select",
            _ => return,
        };
        match kind {
            "checkbox" | "radio" => {
                let on = kind == "radio" || !p.doc.is_checked(n);
                p.doc.set_checked(n, on);
                p.doc.form.touched.insert(n);
                p.layout_dirty = true;
                p.style_dirty = true;
            }
            "submit" | "image" => {
                let f = p.doc.form_owner(n);
                self.request_submit(f, Some(n));
            }
            "reset" => {
                if let Some(f) = p.doc.form_owner(n) {
                    self.reset_form(f);
                }
            }
            "file" => self.pick_files(n),
            _ => self.open_picker(n),
        }
    }

    // ------------------------------------------------------------ pickers

    /// Ask the user to choose for the `<select>`, date, time or colour
    /// field `n`, which they just clicked or pressed a key on.
    pub(super) fn open_picker(&mut self, n: NodeId) {
        if !self.activated() {
            return self.log(
                LogLevel::Warn,
                "A picker opens only right after a click or a key press.".into(),
            );
        }
        let open = |q: &Question| matches!(q, Question::Choose(..) | Question::Value(_));
        if self.questions.iter().any(|(_, q)| open(q)) {
            return;
        }
        let label = self.field_name(n);
        let Some(p) = self.page.as_ref() else { return };
        let d = &p.doc;
        if d.is_disabled(n) {
            return;
        }
        let (kind, question) = if d.is(n, "select") {
            let mut options = d.options(n);
            options.retain(|&o| d.attr(o, "hidden").is_none());
            options.truncate(MAX_OPTIONS);
            if options.is_empty() {
                return;
            }
            let chosen = d.selected_options(n);
            let items = options.iter().map(|&o| {
                let label = d.attr(o, "label").filter(|l| !l.is_empty());
                let group = d.parent(o).filter(|&g| d.is(g, "optgroup"));
                ChoiceItem {
                    label: plain(&label.map_or_else(|| d.option_text(o), str::to_string)),
                    group: group.map(|g| plain(d.attr(g, "label").unwrap_or(""))),
                    disabled: d.is_disabled(o),
                    selected: chosen.contains(&o),
                }
            });
            let kind = DialogKind::Choose {
                items: items.collect(),
                multiple: d.attr(n, "multiple").is_some(),
            };
            (kind, Question::Choose(n, options))
        } else {
            let Some(of) = picker_kind(d.input_type(n)) else {
                return;
            };
            if d.attr(n, "readonly").is_some() {
                return;
            }
            let bound = |a| plain(d.attr(n, a).unwrap_or(""));
            let kind = DialogKind::Value {
                of,
                value: d.control_value(n),
                min: bound("min"),
                max: bound("max"),
            };
            (kind, Question::Value(n))
        };
        let origin = p.origin.serialized();
        // one click, one question
        self.frames.tree.borrow_mut().spend_touch();
        self.ask_user(kind, label, origin, question);
    }

    /// The user chose the options at `picked` of those offered.
    pub(super) fn chosen(&mut self, n: NodeId, offered: &[NodeId], picked: &[usize]) {
        let Some(p) = self.page.as_mut() else { return };
        let d = &mut p.doc;
        if !d.is(n, "select") || d.is_disabled(n) {
            return;
        }
        let there = d.options(n);
        let mut chosen: Vec<NodeId> = (there.iter().copied())
            .filter(|&o| {
                let asked = offered.iter().position(|&x| x == o);
                asked.is_some_and(|i| picked.contains(&i)) && !d.is_disabled(o)
            })
            .collect();
        if d.attr(n, "multiple").is_none() {
            chosen.truncate(1);
            if chosen.is_empty() {
                return;
            }
        }
        if chosen == d.selected_options(n) {
            return;
        }
        d.select_options(n, &chosen);
        self.committed(n);
    }

    /// The user picked a date, time or colour.
    pub(super) fn picked_value(&mut self, n: NodeId, value: &str) {
        let Some(p) = self.page.as_mut() else { return };
        let d = &mut p.doc;
        if d.is_disabled(n) || picker_kind(d.input_type(n)).is_none() {
            return;
        }
        let value = d.sanitize_input(n, value);
        if value == d.control_value(n) {
            return;
        }
        let end = value.len();
        d.values.insert(n, value);
        crate::fields::select(p, n, end, end);
        self.committed(n);
    }

    /// The user changed the control `n` in one go: `input` and `change`.
    fn committed(&mut self, n: NodeId) {
        let Some(p) = self.page.as_mut() else { return };
        p.doc.form.touched.insert(n);
        p.doc.form.edited.insert(n);
        p.style_dirty = true;
        p.paint_dirty = true;
        p.lay_out_again(n);
        p.state_changed(n);
        if self.focus == Some(n) {
            self.focus_value = Some(self.value_of(n));
        }
        if self.js_on() {
            self.js_task(|js| {
                js.simple(Some(n), "input", true, false);
                js.simple(Some(n), "change", true, false);
            });
        }
    }

    // ------------------------------------------------------------ keys

    /// Keys that change the focused control's value or open its picker.
    pub(super) fn control_key(&mut self, k: &KeyInput) -> bool {
        let Some(n) = self.focus else { return false };
        let Some(p) = self.page.as_ref() else {
            return false;
        };
        let d = &p.doc;
        let (select, ty) = match d.tag(n) {
            Some("select") => (true, ""),
            Some("input") => (false, d.input_type(n)),
            _ => return false,
        };
        if d.is_disabled(n) || d.attr(n, "readonly").is_some() || k.mods.ctrl || k.mods.meta {
            return false;
        }
        let picker = picker_kind(ty).is_some();
        if picker && (k.mods.alt && k.key == Key::Down || k.key == Key::Char(' ')) {
            self.open_picker(n);
            return true;
        }
        if k.mods.alt || k.mods.shift {
            return false;
        }
        if select {
            return self.select_key(n, k.key);
        }
        // how many steps, and the arrows that go along the line too?
        let by = match (ty, k.key) {
            ("range" | "number" | "date" | "month" | "week" | "time", Key::Up) => 1.0,
            ("range" | "number" | "date" | "month" | "week" | "time", Key::Down) => -1.0,
            ("range", Key::Right) => 1.0,
            ("range", Key::Left) => -1.0,
            ("range", Key::PageUp) => self.page_steps(n),
            ("range", Key::PageDown) => -self.page_steps(n),
            ("range", Key::End) => 1e12,
            ("range", Key::Home) => -1e12,
            _ => return false,
        };
        let value = self.page.as_ref().and_then(|p| p.doc.stepped(n, by));
        if let Some(value) = value {
            self.step_to(n, value);
            self.commit_typing(n);
        }
        true
    }

    /// A tenth of a slider, in steps.
    fn page_steps(&self, n: NodeId) -> f64 {
        let Some(p) = self.page.as_ref() else {
            return 1.0;
        };
        let (min, max) = p.doc.range_limits(n);
        let step = p.doc.step(n).unwrap_or(1.0);
        ((max - min) / 10.0 / step).round().max(1.0)
    }

    /// Set the value of a slider or a stepped field, with `input`.
    fn step_to(&mut self, n: NodeId, value: String) {
        let Some(p) = self.page.as_mut() else { return };
        if value == p.doc.control_value(n) {
            return;
        }
        let end = value.len();
        p.doc.values.insert(n, value);
        p.doc.form.edited.insert(n);
        p.doc.form.touched.insert(n);
        crate::fields::select(p, n, end, end);
        p.lay_out_again(n);
        p.paint_dirty = true;
        p.state_changed(n);
        if self.js_on() {
            self.js_task(|js| js.simple(Some(n), "input", true, false));
        }
    }

    /// The arrows walk through a closed `<select>`.
    fn select_key(&mut self, n: NodeId, key: Key) -> bool {
        let Some(p) = self.page.as_ref() else {
            return false;
        };
        let d = &p.doc;
        if d.attr(n, "multiple").is_some() {
            return false;
        }
        let all = d.options(n);
        let open = |i: &usize| !d.is_disabled(all[*i]) && d.attr(all[*i], "hidden").is_none();
        let now = usize::try_from(d.selected_index(n)).ok();
        let next = match key {
            Key::Down | Key::Right => (now.map_or(0, |i| i + 1)..all.len()).find(open),
            Key::Up | Key::Left => (0..now.unwrap_or(0)).rev().find(open),
            Key::Home => (0..all.len()).find(open),
            Key::End => (0..all.len()).rev().find(open),
            // a letter goes to the next option that starts with it
            Key::Char(c) if c != ' ' => {
                let from = now.map_or(0, |i| i + 1);
                let starts = |o: NodeId| {
                    let text = d.option_text(o);
                    let first = text.chars().next();
                    first.is_some_and(|f| f.to_lowercase().eq(c.to_lowercase()))
                };
                (0..all.len())
                    .map(|i| (from + i) % all.len())
                    .find(|i| open(i) && starts(all[*i]))
            }
            _ => return false,
        };
        if let Some(o) = next.map(|i| all[i]) {
            if let Some(p) = self.page.as_mut() {
                if p.doc.selected_options(n) != [o] {
                    p.doc.select_options(n, &[o]);
                    let label = plain(&p.doc.option_text(o));
                    self.events
                        .push(TabEvent::StatusText(Some(format!("selected: {label}"))));
                    self.committed(n);
                }
            }
        }
        true
    }

    // ------------------------------------------------------------ sliders

    /// Press on a slider and drag: its thumb follows the pointer.
    pub(super) fn slide(&mut self, ev: &MouseInput) {
        match ev.kind {
            MouseKind::Down(MouseButton::Left) => {
                let hit = self.hit(ev.x, ev.y);
                let Some(p) = self.page.as_ref() else { return };
                let slider = hit.filter(|&n| {
                    p.doc.is(n, "input") && p.doc.input_type(n) == "range" && !p.doc.is_disabled(n)
                });
                if let Some(n) = slider {
                    self.sliding = Some((n, p.doc.control_value(n)));
                    self.slide_to(n, ev.x);
                }
            }
            MouseKind::Move => {
                if let Some(&(n, _)) = self.sliding.as_ref() {
                    if ev.buttons & 1 != 0 {
                        self.slide_to(n, ev.x);
                    }
                }
            }
            MouseKind::Up(MouseButton::Left) => {
                let Some((n, was)) = self.sliding.take() else {
                    return;
                };
                let now = self.page.as_ref().map(|p| p.doc.control_value(n));
                if now.is_some_and(|now| now != was) && self.js_on() {
                    self.js_task(|js| js.simple(Some(n), "change", true, false));
                }
                if self.focus == Some(n) {
                    self.focus_value = Some(self.value_of(n));
                }
            }
            _ => {}
        }
    }

    fn slide_to(&mut self, n: NodeId, x: f32) {
        let at = x / self.scale();
        let Some(p) = self.page.as_mut() else { return };
        let scrolled = p.scroll_x;
        let found = p.geometry().0.rects(n).next();
        let Some((fixed, [left, _, width, _])) = found.map(|r| (r.fixed, r.rect)) else {
            return;
        };
        let x = at + if fixed { 0.0 } else { scrolled };
        // (the thumb's middle stops half a thumb from the ends)
        let room = (width - 16.0).max(1.0);
        let part = f64::from(((x - left - 8.0) / room).clamp(0.0, 1.0));
        let (min, max) = p.doc.range_limits(n);
        let wanted = cs_dom::forms::format_number(min + part * (max - min));
        let value = p.doc.sanitize_input(n, &wanted);
        self.step_to(n, value);
    }
}
