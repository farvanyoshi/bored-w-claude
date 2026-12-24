//! Forms: what blocks a submission, the pickers, the keys of controls, and
//! elements of a page's own that take part.

use cs_api::{ChoiceItem, DialogKind, DialogRequest, DialogResponse, ValueKind};

use super::*;

impl H {
    /// The last question a picker asked.
    fn picker(&mut self) -> DialogRequest {
        let asked = |h: &H| {
            h.events.iter().rev().find_map(|e| match e {
                TabEvent::Dialog(d) => Some(Some(d.clone())),
                TabEvent::DialogGone(_) => Some(None),
                _ => None,
            })
        };
        self.wait("a picker", |h| asked(h).flatten().is_some());
        asked(self).flatten().unwrap()
    }

    fn pick(&mut self, id: u64, r: DialogResponse) {
        self.tab.respond_dialog(id, r);
        self.events.push(TabEvent::DialogGone(id));
        self.pump();
    }

    fn notices(&self) -> Vec<String> {
        let notice = |e: &TabEvent| match e {
            TabEvent::Notice(s) => Some(s.clone()),
            _ => None,
        };
        self.events.iter().filter_map(notice).collect()
    }

    fn sent(&mut self, to: &str) -> String {
        let to = to.to_string();
        self.wait("the form to be sent", |h| h.url().contains(&to));
        let url = self.url();
        url.split_once('?').map_or("", |(_, q)| q).to_string()
    }
}

#[test]
fn an_empty_required_field_blocks_submitting() {
    // with scripts on the page and without: two ways to the same checks
    for script in ["", "<script>var log = [];</script>"] {
        let page = format!(
            "<form action=done.html><label for=n>Name</label><input id=n name=n required>\
             <input type=email name=e value=nope><button>Send</button></form>{script}"
        );
        let mut h = H::open(&[("index.html", &page), ("done.html", "done")]);
        h.click("button");
        h.run_for(Duration::from_millis(100));
        assert!(h.url().ends_with("index.html"), "{}", h.url());
        assert_eq!(
            h.notices().last().map(String::as_str),
            Some("Form not sent, Name: Please fill out this field.")
        );
        assert_eq!(
            h.js("String(document.querySelector('#n').matches(':user-invalid'))"),
            "true"
        );
        // it has the focus: typing goes there
        h.key(Key::Char('a'));
        h.key(Key::Enter);
        h.run_for(Duration::from_millis(100));
        assert!(h.url().ends_with("index.html"), "{}", h.url());
        assert!(h.notices().last().unwrap().contains("email"));
        h.js("document.querySelector('[name=e]').value = 'a@b.example'; 1");
        h.click("button");
        assert_eq!(h.sent("done.html"), "n=a&e=a%40b.example");
    }
}

#[test]
fn scripts_see_why_a_field_is_wrong() {
    let page = r#"<form id=f action=done.html>
<input id=req name=r required><input id=num type=number min=2 max=9 step=3 value=4>
<input id=pat pattern="[a-z]{3}" value=ab><input id=url type=url value=x>
<select id=sel required><option value="">-</option><option value=1>one</option></select>
<fieldset disabled><input id=off required></fieldset>
<input id=go type=submit></form>
<input form=f name=far value=1>
<style>input:invalid { width: 111px } form:invalid { margin-left: 7px }</style>
<script>var log = [], f = document.getElementById('f');
f.addEventListener('invalid', e => log.push(e.target.id), true);
f.addEventListener('submit', e => { log.push('submit ' + (e.submitter && e.submitter.id)); e.preventDefault(); });
const v = id => { const e = document.getElementById(id); return Object.keys(ValidityState.prototype)
  .filter(k => k !== 'valid' && e.validity[k]).join() };</script>"#;
    let mut h = H::open(&[("index.html", page)]);
    assert_eq!(h.js("v('req')"), "valueMissing");
    assert_eq!(h.js("v('num')"), "stepMismatch");
    assert_eq!(h.js("v('pat')"), "patternMismatch");
    assert_eq!(h.js("v('url')"), "typeMismatch");
    assert_eq!(h.js("v('sel')"), "valueMissing");
    assert_eq!(
        h.js("v('off') + document.getElementById('off').willValidate"),
        "false"
    );
    assert_eq!(h.js("String(f.checkValidity())"), "false");
    assert_eq!(h.js("log.splice(0).join()"), "req,num,pat,url,sel");
    assert_eq!(
        h.js("getComputedStyle(req).width + getComputedStyle(f).marginLeft"),
        "111px7px"
    );
    assert_eq!(
        h.js("[num.matches(':in-range'), go.matches(':default'), req.matches(':user-invalid')].join()"),
        "true,true,false"
    );
    // requestSubmit checks, submit() doesn't
    assert_eq!(
        h.js("f.requestSubmit(); String(log.includes('submit null'))"),
        "false"
    );
    assert_eq!(h.js("req.value = 'x'; num.value = 5; pat.value = 'abc'; url.value = 'a:b'; sel.value = 1; log.length = 0; String(f.checkValidity())"), "true");
    assert_eq!(h.js("getComputedStyle(req).width !== '111px'"), "true");
    assert_eq!(h.js("f.requestSubmit(go); log.join()"), "submit go");
    assert_eq!(h.js("req.setCustomValidity('taken'); [req.validationMessage, req.validity.customError, req.matches(':invalid')].join()"), "taken,true,true");
    assert_eq!(h.js("req.value = ''; req.setCustomValidity(''); log.length = 0; f.noValidate = true; f.requestSubmit(); log.join()"), "submit null");
    // dates, numbers and steps
    assert_eq!(
        h.js("num.value = 2; num.stepUp(); num.value + ' ' + num.valueAsNumber"),
        "5 5"
    );
    assert_eq!(h.js("const d = document.createElement('input'); d.type = 'date'; d.value = '2026-12-24'; d.stepUp(8); d.value + ' ' + d.valueAsDate.toISOString()"), "2027-01-01 2027-01-01T00:00:00.000Z");
    assert_eq!(h.js("d.value = '2026-02-30'; '[' + d.value + ']'"), "[]");
}

/// What a `:has()` sees of a field changes as one types, not only by scripts.
#[test]
fn has_follows_what_a_field_holds() {
    let page = r#"<!doctype html><style>
p { width: 50px } main:has(:invalid) p { width: 111px } label:has(+ :placeholder-shown) { width: 70px }
</style><main><label style="display:block">l</label><input id=i placeholder=a required autofocus>
<p id=p>x</p></main><script>i.focus();
const w = () => p.offsetWidth + ' ' + document.querySelector('label').offsetWidth</script>"#;
    let mut h = H::open(&[("index.html", page)]);
    assert_eq!(h.js("w()"), "111 70");
    h.key(Key::Char('a'));
    let wide = h.js("w()");
    assert!(wide.starts_with("50 ") && !wide.ends_with(" 70"), "{wide}");
    h.key(Key::Backspace);
    assert_eq!(h.js("w()"), "111 70");
    let set = h.js("i.value = 'b'; w()");
    assert!(set.starts_with("50 ") && !set.ends_with(" 70"), "{set}");
    assert_eq!(h.js("i.value = ''; w()"), "111 70");
}

#[test]
fn elements_of_the_pages_own_take_part_in_forms() {
    let page = r#"<form id=f action=done.html><fieldset id=set><x-field name=x></x-field></fieldset>
<button>Send</button></form>
<script>var log = [];
class Field extends HTMLElement {
  static formAssociated = true;
  constructor() { super(); this.i = this.attachInternals(); }
  formAssociatedCallback(form) { log.push('in ' + (form && form.id)) }
  formDisabledCallback(off) { log.push('disabled ' + off) }
  formResetCallback() { log.push('reset') }
  set value(v) { this.i.setFormValue(v); this.i.setValidity(v ? {} : {valueMissing: true}, v ? '' : 'Say something') }
}
customElements.define('x-field', Field);
var x = document.querySelector('x-field'), f = document.getElementById('f');
x.value = '';
f.addEventListener('formdata', e => e.formData.append('added', 'yes'));</script>"#;
    let mut h = H::open(&[("index.html", page), ("done.html", "done")]);
    assert_eq!(h.js("log.join()"), "in f");
    assert_eq!(h.js("[x.i.form.id, x.i.willValidate, x.i.validity.valueMissing, f.checkValidity(), x.matches(':invalid')].join()"), "f,true,true,false,true");
    h.click("button");
    h.run_for(Duration::from_millis(100));
    assert!(h.notices().last().unwrap().contains("Say something"));
    assert_eq!(
        h.js("set.disabled = true; String(f.checkValidity())"),
        "true"
    );
    assert_eq!(
        h.js("set.disabled = false; f.reset(); log.join()"),
        "in f,disabled true,disabled false,reset"
    );
    assert_eq!(
        h.js("x.value = 'hi'; [...new FormData(f)].join(';')"),
        "x,hi;added,yes"
    );
    h.click("button");
    assert_eq!(h.sent("done.html"), "x=hi&added=yes");
}

#[test]
fn a_select_and_dates_open_pickers() {
    let page = r#"<form action=done.html>
<label>Fruit <select name=s><option>Apple<optgroup label=Sour><option>Lime<option disabled>Sloe</optgroup></select></label>
<label>Many <select name=m multiple><option selected>a<option>b<option>c</select></label>
<label>Day <input type=date name=d min=2026-01-01></label>
<input type=color name=c>
<button>Send</button></form>
<script>var log = [];
for (const t of ['input', 'change']) document.addEventListener(t, e => log.push(t + ' ' + e.target.name));</script>"#;
    let mut h = H::open(&[("index.html", page), ("done.html", "done")]);
    h.click("[name=s]");
    let q = h.picker();
    let item = |label: &str, group: Option<&str>, disabled, selected| ChoiceItem {
        label: label.into(),
        group: group.map(str::to_string),
        disabled,
        selected,
    };
    let items = vec![
        item("Apple", None, false, true),
        item("Lime", Some("Sour"), false, false),
        item("Sloe", Some("Sour"), true, false),
    ];
    assert_eq!(
        q.kind,
        DialogKind::Choose {
            items,
            multiple: false
        }
    );
    assert_eq!(q.message, "Fruit");
    // an answer for what can't be chosen changes nothing
    h.pick(q.id, DialogResponse::Chosen(vec![2]));
    assert_eq!(h.js("document.querySelector('[name=s]').value"), "Apple");
    h.click("[name=s]");
    let q = h.picker();
    h.pick(q.id, DialogResponse::Chosen(vec![1]));
    assert_eq!(h.js("log.splice(0).join()"), "input s,change s");

    h.click("[name=m]");
    let q = h.picker();
    assert!(matches!(q.kind, DialogKind::Choose { multiple: true, .. }));
    h.pick(q.id, DialogResponse::Chosen(vec![1, 2, 99]));

    h.click("[name=d]");
    let q = h.picker();
    let kind = DialogKind::Value {
        of: ValueKind::Date,
        value: String::new(),
        min: "2026-01-01".into(),
        max: String::new(),
    };
    assert_eq!(q.kind, kind);
    h.pick(q.id, DialogResponse::Accept(Some("2026-12-24".into())));

    h.click("[name=c]");
    let q = h.picker();
    h.pick(q.id, DialogResponse::Accept(Some("#FF8800".into())));
    h.click("button");
    assert_eq!(
        h.sent("done.html"),
        "s=Lime&m=b&m=c&d=2026-12-24&c=%23ff8800"
    );
}

#[test]
fn keys_move_selects_and_ranges() {
    let page = r#"<select id=s><option>a<option disabled>b<option>c</select>
<input id=r type=range min=0 max=10 step=2 value=4 style="position:absolute;left:0;top:50px;width:200px;margin:0">
<script>var log = [];
document.addEventListener('change', e => log.push(e.target.id + '=' + e.target.value));</script>"#;
    let mut h = H::open(&[("index.html", page)]);
    h.js("s.focus(); 1");
    h.key(Key::Down);
    assert_eq!(h.js("s.value"), "c");
    h.key(Key::Up);
    h.key(Key::Char('c'));
    assert_eq!(h.js("s.value + ' ' + log.join()"), "c s=c,s=a,s=c");
    h.js("log.length = 0; r.focus(); 1");
    h.key(Key::Right);
    h.key(Key::Right);
    h.key(Key::Left);
    assert_eq!(h.js("r.value + ' ' + log.join()"), "6 r=6,r=8,r=6");
    h.key(Key::End);
    assert_eq!(h.js("r.value"), "10");
    // dragging along it
    let y = h.js("const b = r.getBoundingClientRect(); String(b.top + b.height / 2)");
    let y: f32 = y.parse().unwrap();
    h.js("r.value = 4; log.length = 0; 1");
    h.mouse(MouseKind::Move, 1.0, y, 0);
    h.mouse(MouseKind::Down(MouseButton::Left), 1.0, y, 1);
    assert_eq!(h.js("r.value"), "0");
    h.tab.mouse(&MouseInput {
        kind: MouseKind::Move,
        x: 190.0,
        y: y + 30.0,
        mods: Modifiers::NONE,
        click_count: 0,
        buttons: 1,
    });
    h.mouse(MouseKind::Up(MouseButton::Left), 190.0, y + 30.0, 1);
    assert_eq!(h.js("r.value + ' ' + log.join()"), "10 r=10");
}

#[test]
fn a_dialog_form_closes_its_dialog() {
    let page = r#"<dialog open id=d><form method=dialog><input id=i required>
<button id=ok value=yes>OK</button></form></dialog>"#;
    let mut h = H::open(&[("index.html", page)]);
    h.click("#ok");
    h.run_for(Duration::from_millis(100));
    assert_eq!(h.js("String(document.getElementById('d').open)"), "true");
    h.js("document.getElementById('i').value = 'x'; 1");
    h.click("#ok");
    h.run_for(Duration::from_millis(100));
    assert_eq!(
        h.js("const d = document.getElementById('d'); d.open + ' ' + d.returnValue"),
        "false yes"
    );
}
