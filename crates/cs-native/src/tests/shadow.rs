//! Shadow trees in pages: the scripts, events and what is shown.

use super::*;

/// A component the way sites write them: an open root, an adopted sheet, a
/// slot, and a button in the shadow tree.
const CARD: &str = r#"<!doctype html><body style="margin:0">
<user-card id=card><span slot=name id=who>Ada</span><i id=rest>more</i></user-card>
<template id=unused><p>no</p></template>
<div id=decl><template shadowrootmode=open><p>declared <slot></slot></p></template>light</div>
<script>
window.log = [];
const sheet = new CSSStyleSheet();
sheet.replaceSync(':host { display: block; color: rgb(1, 2, 3) } ::slotted(span) { font-weight: 700 } .hidden { display: none }');
class UserCard extends HTMLElement {
  constructor() {
    super();
    const root = this.attachShadow({ mode: 'open' });
    root.adoptedStyleSheets = [sheet];
    root.innerHTML = '<h2><slot name=name>nobody</slot></h2><div><slot></slot></div><button style="display:block;width:200px;height:50px">Follow</button><p class=hidden>secret</p>';
    root.addEventListener('slotchange', (e) => log.push('slotchange ' + (e.target.name || '-') + ' ' + e.target.assignedNodes().length));
    root.querySelector('button').addEventListener('click', (e) => log.push('inner ' + e.target.localName + ' ' + e.composedPath().length));
  }
}
customElements.define('user-card', UserCard);
document.addEventListener('click', (e) => log.push('outer ' + e.target.localName + ' ' + e.composedPath()[0].localName));
</script>"#;

#[test]
fn shadow_trees_from_script() {
    let mut h = H::open(&[("index.html", CARD)]);
    let dump = h.core.borrow().layout_dump();
    for shown in ["Ada", "more", "Follow", "declared", "light"] {
        assert!(dump.contains(shown), "{shown}: {dump}");
    }
    for gone in ["nobody", "secret"] {
        assert!(!dump.contains(gone), "{gone}: {dump}");
    }
    assert_eq!(
        h.js("log.sort().join()"),
        "slotchange - 1,slotchange name 1"
    );
    let checks = [
        ("card.shadowRoot.mode + ' ' + (card.shadowRoot.host === card)", "open true"),
        ("card.shadowRoot instanceof ShadowRoot && card.shadowRoot instanceof DocumentFragment", "true"),
        ("document.querySelector('button')", "null"),
        ("who.assignedSlot.name + ' ' + rest.assignedSlot.parentNode.localName", "name div"),
        ("card.shadowRoot.querySelector('slot').assignedElements().map((e) => e.id).join()", "who"),
        ("getComputedStyle(who).color + ' ' + getComputedStyle(who).fontWeight", "rgb(1, 2, 3) 700"),
        ("const b = card.shadowRoot.querySelector('button'); b.isConnected + ' ' + (b.getRootNode() === card.shadowRoot) + ' ' + (b.getRootNode({ composed: true }) === document)", "true true true"),
        ("decl.shadowRoot.querySelector('p').textContent.trim() + ' ' + decl.childElementCount", "declared 0"),
        ("decl.attachShadow({ mode: 'open' }).childNodes.length", "0"),
        ("try { decl.attachShadow({ mode: 'open' }) } catch (e) { e.name }", "NotSupportedError"),
        ("try { document.createElement('input').attachShadow({ mode: 'open' }) } catch (e) { e.name }", "NotSupportedError"),
        ("const d = document.createElement('div'); d.attachShadow({ mode: 'closed' }); d.shadowRoot", "null"),
        ("'adoptedStyleSheets' in Document.prototype && 'shadowRootMode' in HTMLTemplateElement.prototype", "true"),
    ];
    for (code, want) in checks {
        assert_eq!(h.js(code), want, "{code}");
    }
    // the sheet changes what is shown after it was adopted
    h.js("sheet.replaceSync('p { display: block }')");
    let dump = h.core.borrow().layout_dump();
    assert!(dump.contains("secret"), "{dump}");
}

#[test]
fn css_rules_is_one_list_that_follows_the_sheet() {
    let h = &mut H::open(&[("index.html", "<style id=s>p { color: red }</style>")]);
    h.js("var sheet = document.getElementById('s').sheet, list = sheet.cssRules");
    h.js("sheet.insertRule('b { color: blue }', list.length)");
    assert_eq!(
        h.js("(list === sheet.cssRules) + ' ' + list.length + ' ' + list[0].cssText"),
        "true 1 b { color: blue }"
    );
    h.js("sheet.deleteRule(0)");
    assert_eq!(h.js("list.length"), "0");
}

#[test]
fn events_leave_shadow_trees_retargeted() {
    let mut h = H::open(&[("index.html", CARD)]);
    h.js("log.length = 0");
    let y = h.js(
        "const r = card.shadowRoot.querySelector('button').getBoundingClientRect(); r.top + 25",
    );
    let y: f32 = y.parse().unwrap();
    h.mouse(MouseKind::Down(MouseButton::Left), 20.0, y, 1);
    h.mouse(MouseKind::Up(MouseButton::Left), 20.0, y, 1);
    // inside: the button, through root, host, body, html, document, window
    assert_eq!(h.js("log.join()"), "inner button 7,outer user-card button");
    assert_eq!(
        h.js("document.elementFromPoint(20, r.top + 25).id + ' ' + card.shadowRoot.elementFromPoint(20, r.top + 25).localName"),
        "card button"
    );
    h.js("log.length = 0; card.shadowRoot.querySelector('button').focus()");
    assert_eq!(
        h.js("document.activeElement.id + ' ' + card.shadowRoot.activeElement.localName"),
        "card button"
    );
    // a new child is assigned, and the slot says so
    h.js("card.append(document.createElement('b'))");
    assert_eq!(h.js("log.join()"), "slotchange - 2");
    assert_eq!(h.console(), Vec::<String>::new());
}

/// A menu a component keeps to itself: keys, labels, links and selecting.
#[test]
fn the_keyboard_and_labels_work_inside_shadow_trees() {
    let mut h = H::open(&[(
        "index.html",
        r#"<!doctype html><body style="margin:0"><x-menu id=menu></x-menu>
<script>
const root = menu.attachShadow({ mode: 'open', delegatesFocus: true });
root.innerHTML = '<label for=c style="display:block;height:40px">Remember me</label><input type=checkbox id=c><button id=go>Go</button>';
</script>"#,
    )]);
    h.key(Key::Tab);
    assert_eq!(h.js("menu.shadowRoot.activeElement.id"), "c");
    h.key(Key::Tab);
    assert_eq!(h.js("menu.shadowRoot.activeElement.id"), "go");
    h.mouse(MouseKind::Down(MouseButton::Left), 10.0, 20.0, 1);
    h.mouse(MouseKind::Up(MouseButton::Left), 10.0, 20.0, 1);
    assert_eq!(h.js("menu.shadowRoot.getElementById('c').checked"), "true");
    // the host delegates the focus to the first thing that takes it
    h.js("document.activeElement && document.body.focus(); menu.focus()");
    assert_eq!(h.js("menu.shadowRoot.activeElement.id"), "c");
    assert_eq!(h.console(), Vec::<String>::new());
}
