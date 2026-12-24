//! Custom elements, IntersectionObserver and ResizeObserver in pages that
//! use them the way sites do. The details are compared with Chromium in
//! `tests/differential/dom`.

use super::*;

fn wheel(h: &mut H, dy: i32) {
    h.mouse(
        MouseKind::Wheel {
            dx: 0.0,
            dy: dy as f32 * 100.0,
        },
        400.0,
        300.0,
        0,
    );
}

/// Images get their `src` when they come near the viewport, not before.
#[test]
fn lazy_loading_images() {
    let svg = "<svg xmlns='http://www.w3.org/2000/svg' width='10' height='10'/>";
    let page = r#"<!doctype html><body style="margin:0">
<style>img { display: block; width: 100px; height: 100px; margin-bottom: 700px }</style>
<img data-src=/1.svg><img data-src=/2.svg><img data-src=/3.svg>
<script>
window.loaded = [];
const io = new IntersectionObserver((entries) => {
  for (const e of entries) {
    if (!e.isIntersecting) continue;
    loaded.push(e.target.dataset.src);
    e.target.src = e.target.dataset.src;
    io.unobserve(e.target);
  }
}, { rootMargin: '50px' });
document.querySelectorAll('img').forEach((i) => io.observe(i));
</script>"#;
    let (port, seen) = serve(vec![
        route("/", "text/html", "", page),
        route("/1.svg", "image/svg+xml", "", svg),
        route("/2.svg", "image/svg+xml", "", svg),
        route("/3.svg", "image/svg+xml", "", svg),
    ]);
    let url = format!("http://127.0.0.1:{port}/");
    let mut h = H::open_url(&url, fixture(&[]), NativeOptions::default());
    h.wait_js("loaded.join()", "/1.svg");
    h.run_for(Duration::from_millis(100));
    assert_eq!(h.js("loaded.join()"), "/1.svg");
    // the second starts at 800: within 50px from a scroll position of 150
    wheel(&mut h, 1);
    h.run_for(Duration::from_millis(100));
    assert_eq!(h.js("scrollY + ' ' + loaded.join()"), "100 /1.svg");
    wheel(&mut h, 1);
    h.wait_js("loaded.join()", "/1.svg,/2.svg");
    h.js("document.images[2].scrollIntoView()");
    h.wait_js("loaded.join()", "/1.svg,/2.svg,/3.svg");
    h.wait_js(
        "[...document.images].every((i) => i.complete && i.naturalWidth === 10)",
        "true",
    );
    let lines: Vec<String> = seen
        .lock()
        .unwrap()
        .iter()
        .map(|r| r.line.clone())
        .collect();
    let images = lines.iter().filter(|l| l.ends_with(".svg")).count();
    assert_eq!(images, 3, "{lines:?}");
}

/// A sentinel after the list asks for the next page each time it shows up.
#[test]
fn infinite_scroll() {
    let mut h = H::open(&[(
        "index.html",
        r#"<!doctype html><body style="margin:0"><div id=list></div><div id=more style="height:20px"></div>
<script>
window.pages = 0;
const add = () => {
  pages++;
  for (let i = 0; i < 10; i++) {
    const d = document.createElement('div');
    d.style.height = '100px';
    list.append(d);
  }
};
new IntersectionObserver(([e]) => { if (e.isIntersecting && pages < 5) setTimeout(add, 1); }).observe(more);
</script>"#,
    )]);
    h.wait_js("pages", "1");
    h.run_for(Duration::from_millis(150));
    assert_eq!(h.js("pages"), "1", "1000px of items hide the sentinel");
    for page in 2..=5 {
        for _ in 0..10 {
            wheel(&mut h, 1);
        }
        h.wait_js("pages", &page.to_string());
        h.run_for(Duration::from_millis(60));
        assert_eq!(h.js("pages"), page.to_string());
    }
    // nothing left to report: the tab goes to sleep
    h.run_for(Duration::from_millis(100));
    assert_eq!(h.core.borrow().next_wakeup(), None);
}

/// Elements the parser made before and after the definition, elements a
/// script adds later, and what they render.
#[test]
fn custom_elements_upgrade_and_render() {
    let mut h = H::open(&[
        (
            "index.html",
            r#"<!doctype html><style>user-card:not(:defined) { display: none } user-card { display: block }</style>
<user-card name=Ada></user-card><not-yet>waiting</not-yet>
<script src=card.js></script>
<user-card name=Grace></user-card>"#,
        ),
        (
            "card.js",
            r#"window.log = [];
customElements.define('user-card', class extends HTMLElement {
  static observedAttributes = ['name'];
  connectedCallback() { log.push('+' + this.getAttribute('name')); this.addEventListener('click', () => this.setAttribute('name', 'clicked')); }
  disconnectedCallback() { log.push('-' + this.getAttribute('name')); }
  attributeChangedCallback(k, old, v) { log.push(old + '>' + v); this.textContent = 'I am ' + v; }
});"#,
        ),
    ]);
    assert_eq!(h.js("log.join()"), "null>Ada,+Ada,null>Grace,+Grace");
    let dump = h.core.borrow().layout_dump();
    assert!(
        dump.contains("Ada") && dump.contains("Grace") && dump.contains("waiting"),
        "{dump}"
    );
    h.click("user-card");
    assert_eq!(
        h.js("document.querySelector('user-card').textContent"),
        "I am clicked"
    );
    h.js("log.length = 0; document.body.innerHTML = '<user-card name=Joan></user-card>'");
    assert_eq!(h.js("log.join()"), "-clicked,-Grace,null>Joan,+Joan");
    h.js("customElements.whenDefined('not-yet').then((C) => log.push(C.name)); customElements.define('not-yet', class Late extends HTMLElement {})");
    h.wait_js("log.at(-1)", "Late");
    assert_eq!(h.console(), Vec::<String>::new());
}

#[test]
fn custom_elements_that_fail() {
    let mut h = H::open(&[(
        "index.html",
        r#"<!doctype html><style>:not(:defined) { display: none }</style>
<x-throws id=t>gone</x-throws><x-shadow id=s>unslotted</x-shadow><x-loop id=l></x-loop>
<script>
window.log = [];
customElements.define('x-throws', class extends HTMLElement { constructor() { super(); throw new Error('ctor'); } connectedCallback() { log.push('never'); } });
customElements.define('x-shadow', class extends HTMLElement { constructor() { super(); this.attachShadow({ mode: 'open' }).innerHTML = '<b>private</b>'; } });
customElements.define('x-callback', class extends HTMLElement { connectedCallback() { throw new Error('callback'); } });
customElements.define('x-attrs', class extends HTMLElement { constructor() { super(); this.id = 'x'; } });
customElements.define('x-again', class A extends HTMLElement { constructor(again) { super(); if (!again) new A(true); } });
log.push(document.createElement('x-attrs') instanceof HTMLUnknownElement);
document.body.append(document.createElement('x-callback'));
document.body.insertAdjacentHTML('beforeend', '<x-again></x-again>');
log.push(document.querySelector('x-callback').matches(':defined'), t.matches(':defined'));
</script>"#,
    )]);
    assert_eq!(h.js("log.join()"), "true,true,false");
    let dump = h.core.borrow().layout_dump();
    // a component with a shadow tree shows that, not its unslotted content
    assert!(
        !dump.contains("gone") && !dump.contains("unslotted") && dump.contains("private"),
        "{dump}"
    );
    let console = h.console().join("\n");
    for what in [
        "ctor",
        "callback",
        "attributes",
        "already constructed",
    ] {
        assert!(console.contains(what), "{what}: {console}");
    }
    // a callback that never ends is stopped, and the next one runs
    crate::js::set_task_budget(Duration::from_millis(200));
    let e = h.eval("customElements.define('x-loop', class extends HTMLElement { connectedCallback() { if (window.done) log.push('ran'); else for (;;); } })");
    crate::js::set_task_budget(crate::js::TASK_BUDGET);
    assert!(e.unwrap_err().contains("too long"));
    h.js("done = true; document.body.append(l)");
    assert_eq!(h.js("log.at(-1)"), "ran");
}

/// A component that lays itself out from its own size.
#[test]
fn resize_observer_follows_the_layout() {
    let mut h = H::open(&[(
        "index.html",
        r#"<!doctype html><body style="margin:0"><div id=box style="width:50%"><p id=p style="margin:0">text</p></div>
<script>
window.sizes = [];
const ro = new ResizeObserver((es) => { for (const e of es) { sizes.push(e.contentRect.width); box.className = e.contentRect.width < 300 ? 'small' : 'wide'; } });
ro.observe(box);
</script>"#,
    )]);
    h.wait_js("sizes.join() + box.className", "400wide");
    h.tab.resize(Viewport {
        width: 500,
        height: 600,
        scale: 1.0,
    });
    h.wait_js("sizes.join() + box.className", "400,250small");
    // taller, not wider: an entry; repainting: none
    h.js("p.style.height = '90px'");
    h.wait_js("sizes.join()", "400,250,250");
    h.js("p.style.color = 'red'");
    h.run_for(Duration::from_millis(100));
    assert_eq!(h.js("sizes.length"), "3");
    h.js("ro.disconnect(); box.style.width = '10px'");
    h.run_for(Duration::from_millis(100));
    assert_eq!(h.js("sizes.length"), "3");
}

/// Observers that change what they observe run once per frame.
#[test]
fn observers_that_change_the_page_do_not_spin() {
    let mut h = H::open(&[(
        "index.html",
        r#"<!doctype html><div id=box style="width:10px;height:10px"></div><script>
window.n = 0; window.errors = 0;
addEventListener('error', (e) => { if (/ResizeObserver loop/.test(e.message)) errors++; });
new ResizeObserver(() => { n++; box.style.height = 10 + n + 'px'; }).observe(box);
</script>"#,
    )]);
    h.wait_js("n > 3 && errors > 3", "true");
    let before: u32 = h.js("n").parse().unwrap();
    h.run_for(Duration::from_millis(330));
    let ran = h.js("n").parse::<u32>().unwrap() - before;
    assert!((2..=12).contains(&ran), "{ran} runs in 330 ms");
}
