//! Selecting, copying and editing. The expected values are Chromium's,
//! unless a test says otherwise.

use super::*;
use cs_api::Motion;

/// Check each expression against its value, and report all that differ.
fn check(h: &mut H, cases: &[(&str, &str)]) {
    let mut wrong = Vec::new();
    for (code, want) in cases {
        let got = h.eval(code).unwrap_or_else(|e| format!("threw {e}"));
        if got != *want {
            wrong.push(format!("{code}\n    is {got:?}\nwanted {want:?}"));
        }
    }
    assert!(wrong.is_empty(), "{}\n{:?}", wrong.join("\n"), h.console());
}

const HELPERS: &str = "const $ = (s) => document.querySelector(s);
const err = (f) => { try { f(); return 'none'; } catch (e) { return e.name; } };
const name = (n) => n === null ? 'null' : n.nodeType === 3 ? '#' + n.data : n.id || n.nodeName;
const at = (r) => [name(r.startContainer), r.startOffset, name(r.endContainer), r.endOffset].join();
const range = (a, ao, b, bo) => { const r = document.createRange(); r.setStart(a, ao); r.setEnd(b, bo); return r; };
const sel = () => { const s = getSelection(); return [name(s.anchorNode), s.anchorOffset, name(s.focusNode), s.focusOffset].join(); };
const html = (n) => { const d = document.createElement('div'); d.append(n); return d.innerHTML; };";

fn page(body: &str) -> H {
    let page = format!(
        "<!doctype html><style>body {{ margin: 0; font: 20px/30px monospace }} p, h1, ul {{ margin: 0 }}</style>\
         <script>{HELPERS}</script><body>{body}"
    );
    H::open(&[("index.html", &page)])
}

fn send(h: &mut H, keys: &str) {
    // keys: words are named keys with modifiers, "quoted" text is typed
    for k in keys.split_inclusive(' ').map(|k| k.trim_end_matches(' ')) {
        if let Some(t) = k.strip_prefix('"').and_then(|k| k.strip_suffix('"')) {
            for c in t.chars() {
                h.key(Key::Char(if c == '_' { ' ' } else { c }));
            }
            continue;
        }
        let mut mods = Modifiers::NONE;
        let mut rest = k;
        while let Some((m, r)) = rest.split_once('+') {
            match m {
                "Ctrl" => mods.ctrl = true,
                "Shift" => mods.shift = true,
                m => panic!("{m}"),
            }
            rest = r;
        }
        let key = match rest {
            "" => continue,
            "Enter" => Key::Enter,
            "Backspace" => Key::Backspace,
            "Delete" => Key::Delete,
            "Left" => Key::Left,
            "Right" => Key::Right,
            "Up" => Key::Up,
            "Down" => Key::Down,
            "Home" => Key::Home,
            "End" => Key::End,
            "Tab" => Key::Tab,
            c => Key::Char(c.chars().next().unwrap()),
        };
        h.tab.key(&KeyInput { key, mods });
        h.pump();
    }
}

fn drag(h: &mut H, from: (f32, f32), to: &[(f32, f32)], count: u32) {
    h.mouse(MouseKind::Down(MouseButton::Left), from.0, from.1, count);
    let mut last = from;
    for &(x, y) in to {
        let ev = MouseInput {
            kind: MouseKind::Move,
            x,
            y,
            mods: Modifiers::NONE,
            click_count: 0,
            buttons: 1,
        };
        h.tab.mouse(&ev);
        h.pump();
        last = (x, y);
    }
    h.mouse(MouseKind::Up(MouseButton::Left), last.0, last.1, count);
}

fn copied(h: &mut H) -> Option<String> {
    let at = h
        .events
        .iter()
        .position(|e| matches!(e, TabEvent::Copy(_)))?;
    match h.events.remove(at) {
        TabEvent::Copy(t) => Some(t),
        _ => None,
    }
}

#[test]
fn ranges() {
    let mut h = page("<div id=d><p id=a>one <b id=b>two</b> three</p><p id=c>four</p></div>");
    check(
        &mut h,
        &[
            ("var A = $('#a'), B = $('#b'), C = $('#c'), one = A.firstChild, two = B.firstChild, four = C.firstChild; at(new Range())", "#document,0,#document,0"),
            ("at(range(one, 1, two, 2))", "#one ,1,#two,2"),
            ("range(one, 1, two, 2).toString()", "ne tw"),
            ("name(range(one, 1, two, 2).commonAncestorContainer)", "a"),
            // the other end follows an end put past it
            ("var r = range(one, 1, two, 2); r.setStart(four, 1); at(r)", "#four,1,#four,1"),
            ("r.setEnd(one, 0); at(r)", "#one ,0,#one ,0"),
            ("err(() => r.setStart(one, 9)) + err(() => r.setStart(document.doctype, 0)) + err(() => r.setStart(null, 0)) + err(() => r.setStartBefore(document))", "IndexSizeErrorInvalidNodeTypeErrorTypeErrorInvalidNodeTypeError"),
            ("r.selectNode(B); at(r)", "a,1,a,2"),
            ("r.selectNodeContents(A); at(r) + r.collapsed", "a,0,a,3false"),
            ("r.collapse(true); at(r) + r.collapsed", "a,0,a,0true"),
            ("var q = range(one, 1, four, 1), w = range(one, 1, two, 1); [0, 1, 2, 3].map((i) => q.compareBoundaryPoints(i, w)).join()", "0,1,1,-1"),
            ("err(() => q.compareBoundaryPoints(4, w)) + err(() => q.compareBoundaryPoints(0, new DOMParser().parseFromString('x', 'text/html').createRange()))", "NotSupportedErrorWrongDocumentError"),
            ("[q.comparePoint(one, 0), q.comparePoint(two, 0), q.comparePoint(four, 2), q.isPointInRange(two, 1), q.intersectsNode(C), w.intersectsNode(C)].join()", "-1,0,1,true,true,false"),
            // copying and moving what is in it
            ("html(q.cloneContents())", "<p id=\"a\">ne <b id=\"b\">two</b> three</p><p id=\"c\">f</p>"),
            ("$('#d').innerHTML === '<p id=\"a\">one <b id=\"b\">two</b> three</p><p id=\"c\">four</p>'", "true"),
            ("w = range(one, 1, two, 1); html(w.extractContents()) + '|' + A.innerHTML + '|' + at(w)", "ne <b id=\"b\">t</b>|o<b id=\"b\">wo</b> three|a,1,a,1"),
            ("w.insertNode(document.createElement('i')); A.innerHTML + at(w)", "o<i></i><b id=\"b\">wo</b> threea,1,a,2"),
            ("r = range(two, 1, two, 1); r.insertNode(document.createTextNode('X')); B.innerHTML + B.childNodes.length", "wXo3"),
            ("r.selectNodeContents(B); r.surroundContents(document.createElement('u')); B.innerHTML + at(r)", "<u>wXo</u>b,0,b,1"),
            ("err(() => range(one, 0, B, 1).surroundContents(document.createElement('u')))", "InvalidStateError"),
            ("q = range(one, 0, four, 2); q.deleteContents(); $('#d').innerHTML + at(q)", "<p id=\"a\"></p><p id=\"c\">ur</p>d,1,d,1"),
            ("html(r.createContextualFragment('<i>x</i>y'))", "<i>x</i>y"),
            // they follow changes
            ("$('#d').innerHTML = 'abcdef'; var t = $('#d').firstChild; r = range(t, 2, t, 4); t.insertData(0, 'xy'); at(r)", "#xyabcdef,4,#xyabcdef,6"),
            ("t.splitText(5); at(r)", "#xyabc,4,#def,1"),
            ("$('#d').normalize(); at(r) + $('#d').childNodes.length", "#xyabcdef,4,#xyabcdef,61"),
            ("$('#d').textContent = ''; at(r)", "d,0,d,0"),
            ("const s = new StaticRange({ startContainer: document, startOffset: 0, endContainer: document, endOffset: 1 }); [s.collapsed, s instanceof AbstractRange, err(() => s.setStart)].join()", "false,true,none"),
        ],
    );
}

#[test]
fn selections() {
    let mut h = page("<p id=a>one <b id=b>two</b> three</p><p id=c>four</p><p id=u style='user-select:none'>no</p><script>
        var log = []; document.addEventListener('selectionchange', () => log.push(sel()));</script>");
    check(
        &mut h,
        &[
            ("var A = $('#a'), B = $('#b'), C = $('#c'), one = A.firstChild, four = C.firstChild, S = getSelection(); [S.rangeCount, S.type, S.isCollapsed, name(S.anchorNode), S === document.getSelection()].join()", "0,None,true,null,true"),
            ("err(() => S.getRangeAt(0)) + err(() => S.extend(one, 0)) + err(() => S.collapseToEnd()) + err(() => new Selection())", "IndexSizeErrorInvalidStateErrorInvalidStateErrorTypeError"),
            ("S.collapse(one, 1); sel() + S.type", "#one ,1,#one ,1Caret"),
            ("S.extend(four, 2); sel() + S.type + S.direction + S.toString()", "#one ,1,#four,2Rangeforwardne two three\n\nfo"),
            ("S.setBaseAndExtent(four, 2, one, 1); sel() + S.direction + at(S.getRangeAt(0))", "#four,2,#one ,1backward#one ,1,#four,2"),
            ("S.getRangeAt(0) === S.getRangeAt(0)", "true"),
            ("[S.containsNode(B), S.containsNode(C), S.containsNode(C, true)].join()", "true,false,true"),
            ("S.collapseToStart(); sel()", "#one ,1,#one ,1"),
            ("var r = document.createRange(); r.selectNodeContents(B); S.addRange(r); sel()", "#one ,1,#one ,1"),
            ("S.removeAllRanges(); S.addRange(r); sel() + (S.getRangeAt(0) === r)", "b,0,b,1true"),
            // the range given is the selection's
            ("r.setEnd(four, 1); sel()", "b,0,#four,1"),
            ("err(() => S.removeRange(new Range()))", "NotFoundError"),
            ("S.removeRange(r); S.rangeCount", "0"),
            ("S.selectAllChildren(document.body); S.toString().trimEnd()", "one two three\n\nfour"),
            ("S.collapse(one, 0); S.modify('extend', 'forward', 'word'); S.toString()", "one"),
            ("S.modify('extend', 'forward', 'word'); S.modify('extend', 'forward', 'character'); S.toString()", "one two "),
            ("S.modify('move', 'forward', 'line'); sel()", "#four,4,#four,4"),
            ("S.modify('move', 'backward', 'documentboundary'); S.modify('extend', 'forward', 'lineboundary'); S.toString()", "one two three"),
            ("S.deleteFromDocument(); A.textContent", ""),
            ("S.empty(); S.rangeCount", "0"),
        ],
    );
    assert_eq!(
        h.js("log = []; S.collapse(four, 1); S.collapse(four, 2); log.length"),
        "0"
    );
    h.wait_js("log.join(';')", "#four,2,#four,2");
}

#[test]
fn text_under_points_and_boxes_of_ranges() {
    let mut h = page("<p id=a>abcdefgh</p><p>x</p>");
    let w: f32 = h
        .js("var t = $('#a').firstChild; range(t, 0, t, 1).getBoundingClientRect().width")
        .parse()
        .unwrap();
    assert!((8.0..16.0).contains(&w), "{w}");
    check(
        &mut h,
        &[
            ("var r = range(t, 2, t, 5).getClientRects(), W = range(t, 0, t, 1).getBoundingClientRect().width; [r.length, Math.round(r[0].left / W), Math.round(r[0].width / W), r[0].top < 15 && r[0].bottom > 15].join()", "1,2,3,true"),
            ("at(document.caretRangeFromPoint(W * 3.2, 15))", "#abcdefgh,3,#abcdefgh,3"),
            ("at(document.caretRangeFromPoint(W * 3.8, 15))", "#abcdefgh,4,#abcdefgh,4"),
            ("document.caretPositionFromPoint(700, 15).offset", "8"),
            ("name(document.caretRangeFromPoint(3, 300).startContainer)", "#x"),
        ],
    );
}

#[test]
fn the_mouse_selects_and_keys_copy() {
    let mut h = page("<p id=a>one two-three <a href='other.html'>link here</a></p>\
        <p id=c>four five</p><p id=u style='user-select:none'>nope</p><p>end</p>\
        <script>var log = []; for (const t of ['copy', 'cut', 'paste', 'selectstart']) document.addEventListener(t, (e) => log.push(t));</script>");
    let w: f32 = h
        .js("var t = $('#a').firstChild; range(t, 0, t, 1).getBoundingClientRect().width")
        .parse()
        .unwrap();
    let x = |c: f32| c * w;
    let before = h.tab.frame().pixels.clone();
    // across elements, both ways
    drag(&mut h, (x(4.1), 15.0), &[(x(5.0), 15.0), (x(4.1), 45.0)], 1);
    assert_eq!(h.tab.selected_text(), "two-three link here\n\nfour");
    assert!(h.tab.frame().pixels != before, "the selection shows");
    drag(&mut h, (x(4.0), 45.0), &[(x(8.0), 15.0)], 1);
    assert_eq!(h.tab.selected_text(), "three link here\n\nfour");
    assert_eq!(h.js("getSelection().direction"), "backward");
    send(&mut h, "Shift+Left Ctrl+Shift+Left Ctrl+c");
    assert_eq!(
        copied(&mut h).as_deref(),
        Some("two-three link here\n\nfour")
    );
    assert_eq!(h.js("log.join()"), "selectstart,selectstart,copy");
    // what can't be selected is left out
    drag(&mut h, (x(5.0), 45.0), &[(x(3.0), 105.0)], 1);
    assert_eq!(h.tab.selected_text(), "five\n\nend");
    drag(&mut h, (x(1.0), 75.0), &[(x(3.0), 105.0)], 1);
    assert_eq!(h.tab.selected_text(), "five\n\nend");
    // words and paragraphs
    drag(&mut h, (x(5.0), 15.0), &[], 2);
    assert_eq!(h.tab.selected_text(), "two");
    drag(&mut h, (x(5.0), 15.0), &[(x(1.0), 45.0)], 2);
    assert_eq!(h.tab.selected_text(), "two-three link here\n\nfour");
    drag(&mut h, (x(5.0), 15.0), &[(x(1.0), 15.0)], 2);
    assert_eq!(h.tab.selected_text(), "one two");
    drag(&mut h, (x(5.0), 15.0), &[], 3);
    assert_eq!(h.tab.selected_text(), "one two-three link here");
    // dragging over a link selects its text, a click follows it
    drag(&mut h, (x(14.0), 15.0), &[(x(18.0), 15.0)], 1);
    assert_eq!(h.tab.selected_text(), "link");
    assert!(h.url().ends_with("index.html"));
    // a click ends the selection
    drag(&mut h, (x(1.0), 45.0), &[], 1);
    assert_eq!(h.tab.selected_text(), "");
    send(&mut h, "Ctrl+a");
    assert!(h
        .tab
        .selected_text()
        .starts_with("one two-three link here\n\nfour five"));
    // a page may put something else on the clipboard, or refuse
    h.js("document.oncopy = (e) => { e.clipboardData.setData('text/plain', 'mine'); e.preventDefault(); }");
    send(&mut h, "Ctrl+c");
    assert_eq!(copied(&mut h).as_deref(), Some("mine"));
    h.js("document.oncopy = null; document.onselectstart = (e) => e.preventDefault(); getSelection().empty()");
    drag(&mut h, (x(1.0), 15.0), &[(x(8.0), 15.0)], 1);
    assert_eq!(h.tab.selected_text(), "");
}

#[test]
fn dragging_past_the_edge_scrolls() {
    let lines: String = (0..100).map(|i| format!("<p>line{i}</p>")).collect();
    let mut h = page(&lines);
    let press = |kind, y| MouseInput {
        kind,
        x: 2.0,
        y,
        mods: Modifiers::NONE,
        click_count: 1,
        buttons: 1,
    };
    h.tab
        .mouse(&press(MouseKind::Down(MouseButton::Left), 15.0));
    h.tab.mouse(&press(MouseKind::Move, 620.0));
    h.wait("the page to scroll", |h| {
        h.tab.selected_text().contains("line30\n")
    });
    h.tab.mouse(&press(MouseKind::Up(MouseButton::Left), 620.0));
    let y = h.js("scrollY");
    h.run_for(Duration::from_millis(120));
    assert_eq!(h.js("scrollY"), y);
}

#[test]
fn the_keyboard_selects_without_a_mouse() {
    let mut h = page("<p>one two</p><p>three</p>");
    h.tab.caret_mode(true);
    h.tab.move_caret(Motion::Word, true, false);
    h.tab.move_caret(Motion::Line, true, true);
    assert_eq!(h.tab.selected_text(), " two\n\nthr");
    h.tab.move_caret(Motion::Document, true, true);
    assert_eq!(h.tab.selected_text(), " two\n\nthree");
    h.tab.move_caret(Motion::LineEdge, false, true);
    assert_eq!(h.tab.selected_text(), " two");
    h.tab.clear_selection();
    h.tab.caret_mode(false);
    assert_eq!(h.tab.selected_text(), "");
}

#[test]
fn pages_write_to_the_clipboard_only_after_a_gesture_and_never_read_it() {
    let mut h = page("<button id=w>write</button><button id=x>exec</button><button id=r>read</button><textarea id=t>from the field</textarea>
        <script>var log = [];
        const note = (p) => p.then(() => log.push('ok'), (e) => log.push(e.name));
        w.onclick = () => note(navigator.clipboard.writeText('written'));
        r.onclick = () => { note(navigator.clipboard.readText()); note(navigator.clipboard.read()); log.push(document.execCommand('paste')); };
        x.onclick = () => { t.select(); log.push(document.execCommand('copy')); };
        note(navigator.clipboard.writeText('early')); log.push(document.execCommand('copy'));
        </script>");
    h.wait_js("log.join()", "false,NotAllowedError");
    h.js("log = []");
    h.click("#w");
    h.wait_js("log.join()", "ok");
    h.click("#x");
    h.wait_js("log.join()", "ok,true");
    assert_eq!(copied(&mut h).as_deref(), Some("written"));
    assert_eq!(copied(&mut h).as_deref(), Some("from the field"));
    h.js("log = []");
    h.click("#r");
    h.wait_js("log.join()", "false,NotAllowedError,NotAllowedError");
    assert_eq!(copied(&mut h), None);
    // an item
    h.js("w.onclick = () => note(navigator.clipboard.write([new ClipboardItem({ 'text/plain': new Blob(['item']) })])); 1");
    h.click("#w");
    h.wait("the copy", |h| {
        h.events
            .iter()
            .any(|e| matches!(e, TabEvent::Copy(t) if t == "item"))
    });
}

#[test]
fn text_fields() {
    let mut h = page("<input id=i value='one two three'><input id=n type=number value=5><input id=p type=password value=secret>\
        <textarea id=t cols=10 rows=3>first line that wraps\nlast</textarea><input id=ro readonly value='read only'><input id=m maxlength=5>\
        <script>var log = []; for (const e of ['beforeinput', 'input', 'select']) document.addEventListener(e, (x) => log.push(e + ':' + (x.inputType || '') + ':' + x.data));
        const f = (e) => [e.selectionStart, e.selectionEnd, e.selectionDirection].join();</script>");
    check(
        &mut h,
        &[
            ("var I = $('#i'); f(I)", "0,0,none"),
            ("I.setSelectionRange(4, 7, 'backward'); f(I)", "4,7,backward"),
            ("I.selectionStart = 9; f(I)", "9,9,none"),
            ("I.select(); f(I)", "0,13,forward"),
            ("I.setRangeText('X', 4, 7); I.value + f(I)", "one X three0,11,forward"),
            ("I.setRangeText('two', 4, 5, 'select'); I.value + f(I)", "one two three4,7,forward"),
            ("I.value = 'abc'; f(I)", "3,3,none"),
            ("var N1 = $('#n'); N1.selectionStart + err(() => N1.setSelectionRange(0, 1)) + err(() => { N1.selectionEnd = 1; })", "nullInvalidStateErrorInvalidStateError"),
        ],
    );
    h.js("I.value = 'one two three'; I.focus(); I.setSelectionRange(7, 7); log = []");
    send(&mut h, "Ctrl+Shift+Left \"2\"");
    assert_eq!(h.js("I.value + f(I)"), "one 2 three5,5,none");
    h.wait_js(
        "log.join()",
        "select::undefined,beforeinput:insertText:2,input:insertText:2",
    );
    send(&mut h, "\"3\" Ctrl+z");
    assert_eq!(h.js("I.value + f(I)"), "one two three4,7,backward");
    send(&mut h, "Ctrl+Shift+z");
    assert_eq!(h.js("I.value + f(I)"), "one 23 three6,6,none");
    send(&mut h, "Shift+Home Ctrl+x");
    assert_eq!(copied(&mut h).as_deref(), Some("one 23"));
    assert_eq!(h.js("I.value"), " three");
    h.tab.insert_text("a\nb");
    assert_eq!(h.js("I.value + f(I)"), "a b three3,3,none");
    send(
        &mut h,
        "End Ctrl+Backspace Backspace Home Delete Right \"!\"",
    );
    assert_eq!(h.js("I.value"), " !b");
    // a canceled `beforeinput` changes nothing
    h.js("I.onbeforeinput = (e) => e.preventDefault(); 1");
    send(&mut h, "\"no\" Backspace");
    assert_eq!(h.js("I.value"), " !b");
    // nobody gets to copy a password
    h.js("$('#p').focus(); $('#p').select()");
    send(&mut h, "Ctrl+c");
    assert_eq!(copied(&mut h), None);
    // read-only text can be selected and copied
    h.click("#ro");
    send(&mut h, "Ctrl+a \"x\" Ctrl+c");
    assert_eq!(copied(&mut h).as_deref(), Some("read only"));
    h.js("$('#m').focus()");
    send(&mut h, "\"123\"");
    h.tab.insert_text("45678");
    assert_eq!(h.js("$('#m').value"), "12345");
}

#[test]
fn text_areas() {
    let mut h = page("<textarea id=t style='width:12ch;height:90px;padding:0;border:0;font:inherit'>first line that wraps\nlast</textarea>\
        <script>const f = (e) => [e.selectionStart, e.selectionEnd].join(); t.focus(); t.setSelectionRange(2, 2)</script>");
    // "first line " "that wraps" "last"
    send(&mut h, "Down");
    assert_eq!(h.js("f(t)"), "13,13");
    send(&mut h, "End");
    assert_eq!(h.js("f(t)"), "21,21");
    send(&mut h, "Down");
    assert_eq!(h.js("f(t)"), "26,26");
    send(&mut h, "Shift+Up Shift+Up");
    // (the column is the one the caret had when it began to go up)
    assert_eq!(h.js("f(t)"), "10,26");
    send(&mut h, "Right Enter \"x\"");
    assert_eq!(h.js("t.value"), "first line that wraps\nlast\nx");
    // the mouse, on the second line
    let w: f32 = h.js("t.clientWidth / 12").parse().unwrap();
    h.js("t.value = 'first line that wraps\\nlast'; t.setSelectionRange(0, 0)");
    drag(&mut h, (w * 1.0, 45.0), &[(w * 2.1, 75.0)], 1);
    assert_eq!(h.tab.selected_text(), "hat wraps\nla");
    drag(&mut h, (w * 1.5, 45.0), &[], 2);
    assert_eq!(h.tab.selected_text(), "that");
    drag(&mut h, (w * 1.5, 45.0), &[], 3);
    assert_eq!(h.tab.selected_text(), "first line that wraps");
    // a long text scrolls with the caret, and with the wheel
    h.js("t.value = Array.from({ length: 50 }, (_, i) => 'l' + i).join('\\n')");
    let end = h.tab.frame().pixels.clone();
    h.mouse(
        MouseKind::Wheel {
            dx: 0.0,
            dy: -500.0,
        },
        10.0,
        30.0,
        0,
    );
    h.run_for(Duration::from_millis(20));
    assert!(h.tab.frame().pixels != end);
    drag(&mut h, (0.0, 75.0), &[(w * 11.0, 75.0)], 1);
    let line = h.tab.selected_text();
    assert!(
        line.starts_with('l') && line != "l49" && line != "l2",
        "{line}"
    );
}

#[test]
fn typing_into_rich_text() {
    let mut h = page("<div id=e contenteditable></div><script>
        var log = []; e.onbeforeinput = (x) => log.push(x.inputType + '|' + x.data);
        const set = (h) => { e.innerHTML = h; e.focus(); const s = getSelection(); s.selectAllChildren(e); s.collapseToEnd(); log = []; };</script>");
    let cases = [
        (
            "<p>hello world</p>",
            "Enter \"a\"",
            "<p>hello world</p><p>a</p>",
            "insertParagraph|null insertText|a",
        ),
        (
            "",
            "\"ab\" Enter \"cd\" Enter",
            "ab<div>cd</div><div><br></div>",
            "",
        ),
        (
            "<p>hello world</p>",
            "\"_\"",
            "<p>hello world&nbsp;</p>",
            "",
        ),
        (
            "<p>hello world</p>",
            "\"__x__\"",
            "<p>hello world&nbsp; x&nbsp;&nbsp;</p>",
            "",
        ),
        (
            "<p>hello world</p>",
            "Left Left Enter",
            "<p>hello wor</p><p>ld</p>",
            "",
        ),
        (
            "<p>hello world</p>",
            "Shift+Enter \"x\"",
            "<p>hello world<br>x</p>",
            "insertLineBreak|null insertText|x",
        ),
        (
            "<p>a</p><p>b</p>",
            "Backspace Backspace",
            "<p>a</p>",
            "deleteContentBackward|null deleteContentBackward|null",
        ),
        (
            "<p>a</p><p>b</p>",
            "Backspace Backspace Backspace",
            "<p><br></p>",
            "",
        ),
        (
            "<p>a</p><p>b</p>",
            "Backspace Backspace Backspace Backspace \"x\"",
            "x",
            "",
        ),
        (
            "<ul><li>a</li></ul>",
            "Enter \"b\" Enter Enter \"c\"",
            "<ul><li>a</li><li>b</li></ul><div>c</div>",
            "",
        ),
        (
            "<ul><li>a</li><li>b</li></ul>",
            "Home Backspace",
            "<ul><li>ab</li></ul>",
            "",
        ),
        (
            "<h1>abc</h1>",
            "Enter \"x\"",
            "<h1>abc</h1><div>x</div>",
            "",
        ),
        (
            "<p>hello world</p>",
            "Ctrl+b \"xy\" Ctrl+b \"z\"",
            "<p>hello world<b>xy</b>z</p>",
            "formatBold|null insertText|x insertText|y formatBold|null insertText|z",
        ),
        (
            "<p>hello world</p>",
            "Ctrl+Shift+Left Ctrl+b",
            "<p>hello <b>world</b></p>",
            "",
        ),
        (
            "<p>hello <b>world</b></p>",
            "Ctrl+Shift+Left Ctrl+b",
            "<p>hello world</p>",
            "",
        ),
        (
            "<p>hello world</p>",
            "Ctrl+Backspace",
            "<p>hello&nbsp;</p>",
            "deleteWordBackward|null",
        ),
        (
            "<blockquote>q</blockquote>",
            "Enter Enter \"x\"",
            "<blockquote>q</blockquote><blockquote><br></blockquote><blockquote>x</blockquote>",
            "",
        ),
        ("ab", "Ctrl+a \"x\"", "x", ""),
        ("<p>ab</p><p>cd</p>", "Ctrl+a \"x\"", "<p>x</p>", ""),
        (
            "<p>ab</p><p>cd</p>",
            "Ctrl+a Backspace \"y\"",
            "<p>y</p>",
            "",
        ),
        ("<p>ab</p><p>cd</p>", "Ctrl+a Delete", "<p><br></p>", ""),
        ("<pre>ab</pre>", "Enter \"x\"", "<pre>ab<br>x</pre>", ""),
        (
            "<div>ab</div>",
            "\"xy\" Ctrl+z",
            "<div>ab</div>",
            "insertText|x insertText|y historyUndo|null",
        ),
        (
            "<div>ab</div>",
            "Enter \"xy\" Ctrl+z Ctrl+z Ctrl+Shift+z",
            "<div>ab</div><div><br></div>",
            "",
        ),
        (
            "<p>ab</p><p>cd</p>",
            "Up Down Up Home Delete",
            "<p>b</p><p>cd</p>",
            "",
        ),
        (
            "<p>ab</p><p>cd</p>",
            "Shift+Up Backspace \"!\"",
            "<p>ab!</p>",
            "",
        ),
    ];
    let mut wrong = Vec::new();
    for (html, keys, want, events) in cases {
        h.js(&format!("set({html:?})"));
        send(&mut h, keys);
        let got = h.js("e.innerHTML");
        let log = h.js("log.join(' ')");
        if got != want || !events.is_empty() && log != events {
            wrong.push(format!(
                "{html} {keys}\n    is {got} {log}\nwanted {want} {events}"
            ));
        }
    }
    assert!(wrong.is_empty(), "{}\n{:?}", wrong.join("\n"), h.console());
    // pasted lines become paragraphs
    h.js("set('<p>ab</p>')");
    h.tab.insert_text("x\ny");
    assert_eq!(h.js("e.innerHTML"), "<p>abx</p><p>y</p>");
    // a page can do its own thing with a paste
    h.js("e.onpaste = (x) => { x.preventDefault(); document.execCommand('insertText', false, '[' + x.clipboardData.getData('text') + ']'); }");
    h.tab.insert_text("p");
    assert_eq!(h.js("e.innerHTML"), "<p>abx</p><p>y[p]</p>");
    // and with every key
    h.js("e.onbeforeinput = (x) => x.preventDefault(); 1");
    send(&mut h, "\"z\" Enter Backspace");
    assert_eq!(h.js("e.innerHTML"), "<p>abx</p><p>y[p]</p>");
    assert!(h
        .events
        .iter()
        .any(|e| matches!(e, TabEvent::EditableFocus(true))));
    assert_eq!(h.js("[e.isContentEditable, e.firstChild.isContentEditable, document.body.isContentEditable, e.contentEditable].join()"), "true,true,false,true");
}

#[test]
fn commands_on_rich_text() {
    let mut h = page("<div id=e contenteditable></div><script>
        const ex = (h, q, ...c) => { e.innerHTML = h; e.focus(); const s = getSelection(); s.selectAllChildren(e.querySelector(q) || e); const r = document.execCommand(...c); return r + ' ' + e.innerHTML + ' [' + s + ']'; };</script>");
    // Where Chromium's result is odd (a list inside a <p>, two blocks made
    // one), this engine does the plain thing.
    check(
        &mut h,
        &[
            ("ex('<p>ab <i>cd</i> ef</p>', 'i', 'bold')", "true <p>ab <i><b>cd</b></i> ef</p> [cd]"),
            ("ex('<p>ab <i>cd</i> ef</p>', 'p', 'bold')", "true <p><b>ab <i>cd</i> ef</b></p> [ab cd ef]"),
            ("ex('<p>ab</p><p>cd</p>', 'x', 'bold')", "true <p><b>ab</b></p><p><b>cd</b></p> [ab\n\ncd]"),
            ("ex('<p><b>ab cd</b></p>', 'b', 'bold')", "true <p>ab cd</p> [ab cd]"),
            ("ex('<p>ab cd</p>', 'p', 'createLink', false, 'http://x/')", "true <p><a href=\"http://x/\">ab cd</a></p> [ab cd]"),
            ("ex('<p>a<a href=\"http://x/\">bc</a></p>', 'a', 'unlink')", "true <p>abc</p> [bc]"),
            ("ex('<p>ab</p><p>cd</p>', 'x', 'insertUnorderedList')", "true <ul><li>ab</li><li>cd</li></ul> [ab\ncd]"),
            ("ex('<ul><li>ab</li><li>cd</li></ul>', 'x', 'insertUnorderedList')", "true <div>ab</div><div>cd</div> [ab\ncd]"),
            ("ex('<ul><li>ab</li><li>cd</li></ul>', 'x', 'insertOrderedList')", "true <ol><li>ab</li><li>cd</li></ol> [ab\ncd]"),
            ("ex('<p>ab</p><p>cd</p>', 'x', 'formatBlock', false, 'h2')", "true <h2>ab</h2><h2>cd</h2> [ab\ncd]"),
            ("ex('<p>ab</p><p>cd</p>', 'p', 'formatBlock', false, '<blockquote>')", "true <blockquote>ab</blockquote><p>cd</p> [ab]"),
            ("ex('<p>ab</p>', 'p', 'indent')", "true <blockquote style=\"margin: 0 0 0 40px; border: none; padding: 0px;\"><p>ab</p></blockquote> [ab]"),
            ("ex('<ul><li>ab</li><li>cd</li></ul>', 'li+li', 'indent')", "true <ul><li>ab</li><ul><li>cd</li></ul></ul> [cd]"),
            ("ex('<blockquote><p>ab</p></blockquote>', 'p', 'outdent')", "true <p>ab</p> [ab]"),
            ("ex('<p>ab</p>', 'p', 'justifyCenter')", "true <p style=\"text-align: center;\">ab</p> [ab]"),
            ("ex('<p>ab</p>', 'p', 'foreColor', false, '#ff0000')", "true <p><font color=\"#ff0000\">ab</font></p> [ab]"),
            ("ex('<p>ab</p>', 'p', 'hiliteColor', false, 'yellow')", "true <p><span style=\"background-color: yellow;\">ab</span></p> [ab]"),
            ("ex('<p>ab</p>', 'p', 'fontSize', false, '5')", "true <p><font size=\"5\">ab</font></p> [ab]"),
            ("ex('<p>ab</p>', 'p', 'fontName', false, 'Arial')", "true <p><font face=\"Arial\">ab</font></p> [ab]"),
            ("ex('<p>a<b>b</b><i>c</i></p>', 'p', 'removeFormat')", "true <p>abc</p> [abc]"),
            ("ex('<p>ab</p>', 'p', 'insertHTML', false, '<b>x</b>y')", "true <p><b>x</b>y</p> []"),
            ("ex('<p>ab</p>', 'p', 'insertHTML', false, '<p>x</p><p>y</p>')", "true <p>x</p><p>y</p> []"),
            ("ex('<p>ab</p>', 'p', 'insertText', false, 'x\\ny')", "true <p>x</p><p>y</p> []"),
            ("ex('<p>ab</p>', 'p', 'insertHorizontalRule')", "true <hr> []"),
            ("ex('<p>ab</p>', 'p', 'underline')", "true <p><u>ab</u></p> [ab]"),
            ("ex('<p>ab</p>', 'p', 'strikeThrough')", "true <p><strike>ab</strike></p> [ab]"),
            ("ex('<p>ab</p>', 'p', 'superscript')", "true <p><sup>ab</sup></p> [ab]"),
            ("ex('ab', 'x', 'insertUnorderedList')", "true <ul><li>ab</li></ul> [ab]"),
            ("ex('ab', 'x', 'formatBlock', false, 'p')", "true <p>ab</p> [ab]"),
            ("ex('<p><b>ab</b></p>', 'p', 'nonsense')", "false <p><b>ab</b></p> [ab]"),
            ("[document.queryCommandState('bold'), document.queryCommandState('italic'), document.queryCommandValue('formatBlock'), document.queryCommandSupported('bold'), document.queryCommandSupported('paste'), document.queryCommandEnabled('bold')].join()", "true,false,p,true,false,true"),
            ("getSelection().empty(); document.queryCommandEnabled('bold')", "false"),
        ],
    );
}
