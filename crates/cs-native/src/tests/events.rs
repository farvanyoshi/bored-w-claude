//! How events travel: what a script's own click does, the order of
//! handlers, `window.event` and the flags of an event.

use super::*;

const PAGE: &str = "<!DOCTYPE html><body><a id=a href='#there'>a</a><input type=checkbox id=c>\
<input type=radio name=r id=r1 checked><input type=radio name=r id=r2>\
<form id=f onsubmit='log.push(\"submit\"); return false'><button id=b>s</button></form>\
<label id=l for=c>label</label><details id=d><summary><b id=s>x</b></summary>t</details>\
<script>var log = [], $ = (i) => document.getElementById(i);\
var click = () => new MouseEvent('click', { bubbles: true, cancelable: true });\
var take = () => log.splice(0).join();</script>";

#[test]
fn clicks_of_scripts_have_their_effect() {
    let mut h = H::open(&[("index.html", PAGE)]);
    h.js("for (const t of ['click', 'input', 'change']) $('c').addEventListener(t, () => log.push(t + $('c').checked))");
    assert_eq!(
        h.js("$('c').dispatchEvent(click()); take()"),
        "clicktrue,inputtrue,changetrue"
    );
    assert_eq!(
        h.js("$('l').dispatchEvent(click()); take()"),
        "clickfalse,inputfalse,changefalse"
    );
    // only a MouseEvent is a click
    assert_eq!(
        h.js("$('c').dispatchEvent(new Event('click')); take()"),
        "clickfalse"
    );
    h.js("$('a').dispatchEvent(click())");
    assert_eq!(h.js("location.hash"), "#there");
    assert_eq!(
        h.js("$('b').dispatchEvent(click()); $('s').dispatchEvent(click()); take() + $('d').open"),
        "submittrue"
    );
    // what a cancelled click did is undone
    h.js("addEventListener('click', (e) => { log.push($('r1').checked, $('r2').checked); e.preventDefault(); })");
    assert_eq!(
        h.js("$('r2').dispatchEvent(click()); take() + ' ' + [$('r1').checked, $('r2').checked]"),
        "false,true true,false"
    );
    assert_eq!(
        h.js("var x = document.createElement('input'); x.type = 'checkbox'; x.onchange = () => log.push('change'); x.click(); x.checked + take()"),
        "true"
    );
}

#[test]
fn handlers_run_in_the_order_they_were_set() {
    let mut h = H::open(&[("index.html", PAGE)]);
    h.js("var e = document.createElement('div'), add = (n) => e.addEventListener('x', () => log.push(n)); var fire = () => (e.dispatchEvent(new Event('x')), take())");
    h.js("e.addEventListener('click', () => log.push(1)); e.onclick = () => log.push(2); e.addEventListener('click', () => log.push(3))");
    assert_eq!(h.js("e.click(); take()"), "1,2,3");
    assert_eq!(
        h.js("e.onclick = () => log.push(4); e.click(); take()"),
        "1,4,3"
    );
    assert_eq!(
        h.js("e.onclick = null; e.onclick = () => log.push(5); e.click(); take()"),
        "1,3,5"
    );
    assert_eq!(
        h.js("document.body.onhashchange = () => {}; typeof onhashchange"),
        "function"
    );
}

#[test]
fn window_event_is_what_is_being_handled() {
    let mut h = H::open(&[("index.html", PAGE)]);
    assert_eq!(h.js("typeof event"), "undefined");
    h.js("$('d').addEventListener('x', (e) => { log.push(event === e); $('a').dispatchEvent(new Event('y')); log.push(event === e); })");
    h.js("$('a').addEventListener('y', () => log.push(event.type))");
    assert_eq!(
        h.js("$('d').dispatchEvent(new Event('x')); take() + typeof event"),
        "true,y,trueundefined"
    );
    // not in a shadow tree
    h.js("var s = document.createElement('div'); document.body.append(s); var i = s.attachShadow({ mode: 'open' }).appendChild(document.createElement('i')); i.addEventListener('z', () => log.push(typeof event)); s.addEventListener('z', () => log.push(typeof event))");
    assert_eq!(
        h.js("i.dispatchEvent(new Event('z', { bubbles: true, composed: true })); take()"),
        "undefined,object"
    );
}

#[test]
fn flags_of_events() {
    let mut h = H::open(&[("index.html", PAGE)]);
    h.js("$('f').addEventListener('x', () => log.push('f')); document.body.addEventListener('x', () => log.push('body'))");
    h.js("var e = new Event('x', { bubbles: true }); e.stopPropagation()");
    // stopped before it starts, then as new
    assert_eq!(
        h.js("$('f').dispatchEvent(e); take() + '|' + e.cancelBubble + ($('f').dispatchEvent(e), take())"),
        "|falsef,body"
    );
    assert_eq!(
        h.js("e = document.createEvent('Event'); try { $('f').dispatchEvent(e) } catch (x) { x.name }"),
        "InvalidStateError"
    );
    assert_eq!(
        h.js("e.initEvent('x', false, true); $('f').dispatchEvent(e); take() + e.cancelable"),
        "ftrue"
    );
    // touches and the wheel on the page itself don't wait for scripts
    h.js("for (const t of [window, $('f')]) t.addEventListener('wheel', (e) => { e.preventDefault(); log.push(e.defaultPrevented) })");
    assert_eq!(
        h.js("$('f').dispatchEvent(new WheelEvent('wheel', { cancelable: true })); window.dispatchEvent(new WheelEvent('wheel', { cancelable: true })); take()"),
        "true,false"
    );
}
