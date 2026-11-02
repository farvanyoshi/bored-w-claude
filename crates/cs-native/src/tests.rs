//! Headless tests of the native engine with JavaScript: fixture pages are
//! loaded from a temp directory, pumped until settled, inspected through
//! the console's `eval_js` path and driven with synthetic input.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use cs_api::{
    Engine, Key, KeyInput, Modifiers, MouseButton, MouseInput, MouseKind, Tab, TabEvent, Viewport,
    Waker,
};

use crate::tab::TabCore;
use crate::{NativeEngine, NativeOptions, NativeTab};

struct H {
    engine: NativeEngine,
    core: Rc<RefCell<TabCore>>,
    tab: NativeTab,
    events: Vec<TabEvent>,
    dir: PathBuf,
}

fn fixture(files: &[(&str, &str)]) -> PathBuf {
    static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let k = N.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!("cs-native-js-{}-{k}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    for (name, body) in files {
        std::fs::write(dir.join(name), body).unwrap();
    }
    dir
}

impl H {
    fn open(files: &[(&str, &str)]) -> H {
        Self::open_with(files, NativeOptions::default())
    }

    fn open_with(files: &[(&str, &str)], opts: NativeOptions) -> H {
        let dir = fixture(files);
        let waker: Waker = Arc::new(|| {});
        let mut engine = NativeEngine::new(opts, waker);
        let vp = Viewport {
            width: 800,
            height: 600,
            scale: 1.0,
        };
        let core = Rc::new(RefCell::new(TabCore::new(engine.shared.clone(), vp)));
        engine.tabs.push(Rc::downgrade(&core));
        let mut tab = NativeTab::new(core.clone());
        tab.navigate(&format!("file://{}/{}", dir.display(), files[0].0));
        let mut h = H {
            engine,
            core,
            tab,
            events: Vec::new(),
            dir,
        };
        h.wait("page to settle", |h| h.core.borrow().is_settled());
        h
    }

    fn pump(&mut self) {
        self.engine.pump();
        let ev = self.tab.poll_events();
        self.events.extend(ev);
    }

    fn wait(&mut self, what: &str, cond: impl Fn(&H) -> bool) {
        let start = Instant::now();
        loop {
            self.pump();
            if cond(self) {
                return;
            }
            assert!(
                start.elapsed() < Duration::from_secs(10),
                "timed out waiting for {what}; console: {:?}",
                self.console()
            );
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    /// Pump for a while (timers, frames).
    fn run_for(&mut self, d: Duration) {
        let start = Instant::now();
        while start.elapsed() < d {
            self.pump();
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn eval(&mut self, code: &str) -> Result<String, String> {
        let id = self.tab.eval_js(code);
        let start = Instant::now();
        loop {
            self.pump();
            for e in &self.events {
                if let TabEvent::JsResult { id: i, result } = e {
                    if *i == id {
                        return result.clone();
                    }
                }
            }
            assert!(
                start.elapsed() < Duration::from_secs(10),
                "no result for {code}"
            );
        }
    }

    fn js(&mut self, code: &str) -> String {
        self.eval(code)
            .unwrap_or_else(|e| panic!("{code}: {e}\nconsole: {:?}", self.console()))
    }

    fn console(&self) -> Vec<String> {
        self.events
            .iter()
            .filter_map(|e| {
                if let TabEvent::Console { message, .. } = e {
                    Some(message.clone())
                } else {
                    None
                }
            })
            .collect()
    }

    fn mouse(&mut self, kind: MouseKind, x: f32, y: f32, count: u32) {
        let ev = MouseInput {
            kind,
            x,
            y,
            mods: Modifiers::NONE,
            click_count: count,
            buttons: if matches!(kind, MouseKind::Down(_)) {
                1
            } else {
                0
            },
        };
        self.tab.mouse(&ev);
        self.pump();
    }

    /// Click the centre of the first element matching `sel`.
    fn click(&mut self, sel: &str) {
        let at = self.js(&format!("(() => {{ const r = document.querySelector({sel:?}).getBoundingClientRect(); return (r.left + r.width / 2) + ',' + (r.top + r.height / 2); }})()"));
        let (x, y) = at
            .split_once(',')
            .map(|(a, b)| (a.parse::<f32>().unwrap(), b.parse::<f32>().unwrap()))
            .unwrap();
        self.mouse(MouseKind::Move, x, y, 0);
        self.mouse(MouseKind::Down(MouseButton::Left), x, y, 1);
        self.mouse(MouseKind::Up(MouseButton::Left), x, y, 1);
    }

    fn key(&mut self, key: Key) {
        self.tab.key(&KeyInput::new(key));
        self.pump();
    }

    fn url(&self) -> String {
        self.tab.url()
    }
}

impl Drop for H {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

#[test]
fn scripts_run_in_document_order() {
    let mut h = H::open(&[
        (
            "index.html",
            r#"<!doctype html><title>t</title>
<script>var log = ['inline ' + document.readyState];</script>
<script src="a.js"></script>
<script defer src="d.js"></script>
<script>log.push('after a: ' + (typeof fromA));</script>
<p id=p1>one</p>
<script>document.write('<p id=w>written ' + document.getElementsByTagName('p').length + '</p>'); document.write('<i>second write</i>');</script>
<script type="module">log.push('module ran');</script>
<script type="application/json" id=data>{"x": 1}</script>
<script>
document.addEventListener('DOMContentLoaded', () => log.push('DOMContentLoaded ' + document.readyState));
window.addEventListener('load', () => log.push('load ' + document.readyState));
</script>
<p>end</p>"#,
        ),
        (
            "a.js",
            "var fromA = 1; log.push('a.js ' + document.currentScript.getAttribute('src'));",
        ),
        (
            "d.js",
            "log.push('deferred sees ' + document.querySelectorAll('p').length + ' paragraphs');",
        ),
    ]);
    h.wait("load", |h| h.core.borrow().load_fired());
    assert_eq!(
        h.js("log.join(' | ')"),
        "inline loading | a.js a.js | after a: number | deferred sees 3 paragraphs | DOMContentLoaded interactive | load complete"
    );
    assert_eq!(
        h.js("document.getElementById('w').textContent"),
        "written 1"
    );
    assert_eq!(
        h.js("document.getElementById('w').nextElementSibling.tagName"),
        "I"
    );
    assert_eq!(
        h.js("JSON.parse(document.getElementById('data').textContent).x"),
        "1"
    );
    assert!(
        h.console().iter().any(|m| m.contains("modules")),
        "{:?}",
        h.console()
    );
}

#[test]
fn dom_changes_are_rendered() {
    let mut h = H::open(&[(
        "index.html",
        r#"<body><ul id=list></ul><script>
for (const t of ['alpha', 'beta']) { const li = document.createElement('li'); li.textContent = t; document.getElementById('list').appendChild(li); }
document.body.insertAdjacentHTML('beforeend', '<p class="note big">from <b>innerHTML</b></p>');
</script></body>"#,
    )]);
    let dump = h.core.borrow().layout_dump();
    assert!(
        dump.contains("\"alpha\"") && dump.contains("\"beta\"") && dump.contains("\"innerHTML\""),
        "{dump}"
    );
    h.js("document.querySelector('.note').remove(); document.getElementById('list').firstChild.textContent = 'gamma'");
    h.wait("relayout", |h| {
        !h.core.borrow().layout_dump().contains("\"alpha\"")
    });
    let dump = h.core.borrow().layout_dump();
    assert!(
        dump.contains("\"gamma\"") && !dump.contains("innerHTML"),
        "{dump}"
    );
}

#[test]
fn dom_api_basics() {
    let mut h = H::open(&[(
        "index.html",
        r#"<div id=a class="x y" data-user-id="7" style="color: red; margin: 1px"><span>s1</span><span class=k>s2</span>text</div>"#,
    )]);
    let a = "document.getElementById('a')";
    assert_eq!(
        h.js(&format!(
            "{a}.querySelectorAll('span').length + ',' + {a}.querySelector('.k').textContent"
        )),
        "2,s2"
    );
    assert_eq!(
        h.js(&format!(
            "{a}.classList.contains('y') + ',' + {a}.classList.length"
        )),
        "true,2"
    );
    h.js(&format!(
        "{a}.classList.add('z'); {a}.classList.remove('x'); {a}.classList.toggle('w')"
    ));
    assert_eq!(h.js(&format!("{a}.className")), "y z w");
    assert_eq!(h.js(&format!("{a}.dataset.userId")), "7");
    h.js(&format!("{a}.dataset.fresh = 'yes'"));
    assert_eq!(h.js(&format!("{a}.getAttribute('data-fresh')")), "yes");
    assert_eq!(
        h.js(&format!("{a}.style.color + ',' + {a}.style.margin")),
        "red,1px"
    );
    h.js(&format!(
        "{a}.style.backgroundColor = 'blue'; {a}.style.color = ''"
    ));
    assert_eq!(
        h.js(&format!("{a}.getAttribute('style')")),
        "margin: 1px; background-color: blue;"
    );
    assert_eq!(
        h.js(&format!(
            "{a}.childNodes.length + ',' + {a}.children.length + ',' + {a}.lastChild.nodeType"
        )),
        "3,2,3"
    );
    assert_eq!(
        h.js(&format!(
            "{a} === document.querySelector('#a') && {a}.firstChild.parentNode === {a}"
        )),
        "true"
    );
    assert_eq!(
        h.js("document.body.innerHTML.length > 10 && document.documentElement.tagName"),
        "HTML"
    );
    assert_eq!(
        h.js("[...document.querySelectorAll('span')].map(s => s.matches('.k')).join()"),
        "false,true"
    );
    assert_eq!(h.js("document.querySelector('.k').closest('div').id"), "a");
    let err = h.eval("document.querySelector('!!')").unwrap_err();
    assert!(err.contains("SyntaxError"), "{err}");
    assert_eq!(h.js("document.createElement('div') instanceof HTMLDivElement && document.createTextNode('x') instanceof Text"), "true");
    assert_eq!(
        h.js("try { document.body.appendChild(document.documentElement) } catch (e) { e.name }"),
        "HierarchyRequestError"
    );
    assert_eq!(h.js("getComputedStyle(document.getElementById('a')).backgroundColor + ' ' + getComputedStyle(document.getElementById('a')).color"), "rgb(0, 0, 255) rgb(0, 0, 0)");
    assert_eq!(
        h.js("getComputedStyle(document.querySelector('span')).display"),
        "inline"
    );
    assert_eq!(h.js("(() => { const r = document.getElementById('a').getBoundingClientRect(); return r.width > 100 && r.height > 5 })()"), "true");
    assert_eq!(h.js("innerWidth + 'x' + innerHeight"), "800x600");
    assert_eq!(
        h.js("new URL('../x?a=1#h', 'https://e.com/p/q').href"),
        "https://e.com/x?a=1#h"
    );
    assert_eq!(
        h.js("new URLSearchParams('a=1&b=2&a=3').getAll('a').join()"),
        "1,3"
    );
    assert_eq!(h.js("atob(btoa('hello'))"), "hello");
    assert_eq!(
        h.js("location.protocol + typeof navigator.userAgent"),
        "file:string"
    );
}

#[test]
fn clicks_dispatch_events_and_default_actions() {
    let mut h = H::open(&[
        (
            "index.html",
            r#"<body style="margin:0">
<button id=b style="width:200px;height:40px" onclick="log.push('inline ' + event.type)">count</button>
<div id=outer><a id=link href="other.html" style="display:block;height:30px">go</a></div>
<a id=real href="other.html">real link</a>
<script>
var log = [], n = 0;
document.getElementById('b').addEventListener('click', e => { n++; const r = e.target.getBoundingClientRect(); log.push('listener ' + (Math.abs(e.clientX - (r.left + r.width / 2)) < 1) + ' ' + e.isTrusted); });
document.getElementById('outer').addEventListener('click', e => { log.push('capture ' + e.eventPhase); }, true);
document.getElementById('outer').addEventListener('click', e => { log.push('bubble ' + e.target.id); e.preventDefault(); });
document.addEventListener('mousedown', e => log.push('down ' + e.button));
</script>"#,
        ),
        ("other.html", "<title>other</title>other page"),
    ]);
    h.click("#b");
    assert_eq!(h.js("n"), "1");
    assert_eq!(
        h.js("log.join(' | ')"),
        "down 0 | inline click | listener true true"
    );
    h.js("log.length = 0");
    h.click("#link");
    h.run_for(Duration::from_millis(50));
    assert_eq!(h.js("log.join(' | ')"), "down 0 | capture 1 | bubble link");
    assert!(
        h.url().ends_with("index.html"),
        "prevented link navigated: {}",
        h.url()
    );
    // el.click() runs listeners too
    h.js("document.getElementById('b').click()");
    assert_eq!(h.js("n"), "2");
    // an unprevented link navigates
    h.click("#real");
    h.wait("navigation", |h| {
        h.url().ends_with("other.html") && h.core.borrow().is_settled()
    });
    assert_eq!(h.tab.title(), "other");
}

#[test]
fn keyboard_and_forms() {
    let mut h = H::open(&[(
        "index.html",
        r#"<form id=f action="done.html"><input id=q name=q><input type=checkbox id=c><button id=go>go</button></form>
<script>
var log = [];
const q = document.getElementById('q');
q.addEventListener('keydown', e => { log.push('kd ' + e.key); if (e.key === 'x') e.preventDefault(); });
q.addEventListener('input', e => log.push('input ' + q.value));
q.addEventListener('change', () => log.push('change ' + q.value));
document.getElementById('c').addEventListener('change', e => log.push('checkbox ' + e.target.checked));
document.getElementById('f').addEventListener('submit', e => { e.preventDefault(); log.push('submit ' + new URLSearchParams([['q', q.value]])); });
</script>"#,
    )]);
    h.click("#q");
    h.key(Key::Char('h'));
    h.key(Key::Char('x'));
    h.key(Key::Char('i'));
    assert_eq!(h.js("q.value"), "hi");
    assert_eq!(h.js("document.activeElement.id"), "q");
    h.click("#c");
    assert_eq!(h.js("document.getElementById('c').checked"), "true");
    h.key(Key::Char(' '));
    h.key(Key::Char(' '));
    assert_eq!(h.js("document.getElementById('c').checked"), "true");
    h.click("#q");
    h.key(Key::Enter);
    h.run_for(Duration::from_millis(30));
    assert_eq!(h.js("log.join(' | ')"), "kd h | input h | kd x | kd i | input hi | change hi | checkbox true | checkbox false | checkbox true | kd Enter | submit q=hi");
    assert!(h.url().ends_with("index.html"), "{}", h.url());
    // setting value from script shows in the field
    h.js("q.value = 'set by js'");
    assert_eq!(h.js("q.value"), "set by js");
}

#[test]
fn timers_frames_and_promises() {
    let mut h = H::open(&[(
        "index.html",
        r#"<script>
var log = [], ticks = 0;
setTimeout(() => log.push('timeout 20'), 20);
setTimeout((a, b) => log.push('timeout 0 ' + a + b), 0, 'x', 'y');
const iv = setInterval(() => { if (++ticks === 3) { clearInterval(iv); log.push('interval done'); } }, 10);
const t = setTimeout(() => log.push('cleared!'), 5); clearTimeout(t);
requestAnimationFrame(ts => log.push('frame ' + (typeof ts)));
Promise.resolve().then(() => log.push('microtask'));
queueMicrotask(() => log.push('queued'));
</script>"#,
    )]);
    h.run_for(Duration::from_millis(250));
    let log = h.js("log.join(' | ')");
    for want in [
        "microtask",
        "queued",
        "timeout 0 xy",
        "timeout 20",
        "interval done",
        "frame number",
    ] {
        assert!(log.contains(want), "missing {want}: {log}");
    }
    assert!(!log.contains("cleared!"), "{log}");
    assert!(
        log.find("microtask").unwrap() < log.find("timeout 0").unwrap(),
        "{log}"
    );
}

#[test]
fn errors_and_runaway_scripts_are_contained() {
    crate::js::set_task_budget(Duration::from_millis(300));
    let mut h = H::open(&[(
        "index.html",
        r#"<script>var ok = []; throw new TypeError('boom');</script>
<script>ok.push('second'); while (true) {}</script>
<script>ok.push('third'); document.title = 'still alive';</script>
<p>content</p>"#,
    )]);
    assert_eq!(h.js("ok.join()"), "second,third");
    assert_eq!(h.tab.title(), "still alive");
    let c = h.console().join("\n");
    assert!(c.contains("Uncaught TypeError: boom"), "{c}");
    assert!(c.contains("ran too long"), "{c}");
    // a runaway timer is stopped too, and the page keeps working
    h.js("setTimeout(() => { for (;;) {} }, 0); 1");
    h.run_for(Duration::from_millis(500));
    assert_eq!(h.js("1 + 1"), "2");
    assert!(h.core.borrow().layout_dump().contains("\"content\""));
}

#[test]
fn history_and_location() {
    let mut h = H::open(&[(
        "index.html",
        r#"<script>var log = []; addEventListener('popstate', e => log.push('pop ' + JSON.stringify(e.state) + ' ' + location.pathname.split('/').pop()));</script>"#,
    )]);
    h.js("history.pushState({n: 1}, '', 'page2.html')");
    assert!(h.url().ends_with("/page2.html"), "{}", h.url());
    assert_eq!(
        h.js("location.href.endsWith('page2.html') && history.length"),
        "2"
    );
    h.tab.go_back();
    h.pump();
    assert!(h.url().ends_with("/index.html"), "{}", h.url());
    h.tab.go_forward();
    h.pump();
    assert_eq!(
        h.js("log.join(' | ')"),
        "pop null index.html | pop {\"n\":1} page2.html"
    );
    let err = h
        .eval("history.pushState(null, '', 'https://example.com/')")
        .unwrap_err();
    assert!(err.contains("SecurityError"), "{err}");
}

#[test]
fn javascript_can_be_turned_off() {
    let opts = NativeOptions {
        disable_javascript: true,
        ..NativeOptions::default()
    };
    let mut h = H::open_with(&[("index.html", "<p id=p>static</p><script>document.getElementById('p').textContent = 'scripted'</script><noscript>no js</noscript>")], opts);
    let dump = h.core.borrow().layout_dump();
    assert!(
        dump.contains("\"static\"") && dump.contains("\"no \"") && !dump.contains("scripted"),
        "{dump}"
    );
    let err = h.eval("1").unwrap_err();
    assert!(err.contains("turned off"), "{err}");
}

#[test]
fn detached_documents_and_deep_trees() {
    let mut h = H::open(&[("index.html", "<p id=main>main</p>")]);
    // jQuery's startup feature test
    assert_eq!(h.js("(() => { const b = document.implementation.createHTMLDocument('').body; b.innerHTML = '<form></form><form></form>'; return b.childNodes.length; })()"), "2");
    assert_eq!(h.js("(() => { const d = new DOMParser().parseFromString('<title>T</title><p id=x>hi<script>window.ran = 1</script>', 'text/html'); return d.title === undefined ? 'n/a' : [d.getElementById('x').textContent, d.body.children.length, typeof window.ran, d.getElementById('main')].join(); })()"), "hiwindow.ran = 1,1,undefined,");
    assert_eq!(
        h.js("new XMLSerializer().serializeToString(document.getElementById('main'))"),
        "<p id=\"main\">main</p>"
    );
    // nodes of a detached document aren't rendered or connected
    assert_eq!(
        h.js("document.implementation.createHTMLDocument('x').body.isConnected"),
        "false"
    );
    // a script-built tree deeper than the render limit doesn't crash anything
    let r = h.js("(() => { let root = document.createElement('div'), cur = root; for (let i = 0; i < 5000; i++) { const d = document.createElement('div'); cur.appendChild(d); cur = d; } cur.textContent = 'leaf'; document.body.appendChild(root); return [root.innerHTML.length, root.cloneNode(true).textContent, cur.getBoundingClientRect().width, root.getBoundingClientRect().width > 0].join(); })()");
    assert_eq!(r, "55004,leaf,0,true");
    h.run_for(Duration::from_millis(30));
    assert!(h.core.borrow().layout_dump().contains("\"main\""));
}
