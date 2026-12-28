//! The 2D canvas and the image events it leans on. The expected values
//! are Chromium's; what drawings look like is checked by the golden pages
//! `canvas-chart` and `canvas-game`.

use super::*;

/// `px(x, y)` reads a pixel of `#c`; `err(f)` names what `f` throws.
const HELPERS: &str = "const px = (x, y, k = g) => [...k.getImageData(x, y, 1, 1).data].join();
const err = (f) => { try { f(); return 'none'; } catch (e) { return e.name; } };";

fn canvas(size: &str) -> H {
    let page = format!(
        "<!doctype html><style>body {{ margin: 0 }}</style><canvas id=c {size}></canvas>
<script>const c = document.getElementById('c'), g = c.getContext('2d'); {HELPERS}</script>"
    );
    H::open(&[("index.html", &page)])
}

/// Check each expression against its value.
fn check(h: &mut H, cases: &[(&str, &str)]) {
    for (code, want) in cases {
        assert_eq!(h.js(code), *want, "{code}");
    }
}

#[test]
fn canvas_state() {
    let mut h = canvas("width=40 height=30");
    check(
        &mut h,
        &[
            ("c.getContext('2d') === g && g.canvas === c", "true"),
            ("c.getContext('webgl')", "null"),
            ("document.createElement('canvas').getContext('nonsense')", "null"),
            ("g.fillStyle = 'rgb(1 2 3 / 50%)'; g.fillStyle", "rgba(1, 2, 3, 0.5)"),
            ("g.fillStyle = 'nonsense'; g.fillStyle = 'inherit'; g.fillStyle", "rgba(1, 2, 3, 0.5)"),
            ("g.fillStyle = 'red'; g.fillStyle", "#ff0000"),
            ("g.lineWidth = 0; g.lineWidth = -1; g.lineWidth = NaN; g.lineWidth", "1"),
            ("g.globalAlpha = 2; g.globalAlpha", "1"),
            ("g.lineCap = 'round'; g.lineCap = 'x'; g.lineCap", "round"),
            ("g.globalCompositeOperation = 'xor'; g.globalCompositeOperation", "xor"),
            ("g.setLineDash([1, 2, 3]); g.getLineDash().join()", "1,2,3,1,2,3"),
            ("g.setLineDash([-1]); g.getLineDash().length", "6"),
            ("g.font", "10px sans-serif"),
            ("g.font = \"italic bold 20px/2 'My Font', serif\"; g.font", "italic bold 20px \"My Font\", serif"),
            ("g.font = 'inherit'; g.font = '12px'; g.font", "italic bold 20px \"My Font\", serif"),
            ("g.save(); g.lineWidth = 5; g.translate(3, 4); g.restore(); g.restore(); g.lineWidth", "1"),
            ("g.setTransform(1, 2, 3, 4, 5, 6); g.getTransform().toString()", "matrix(1, 2, 3, 4, 5, 6)"),
            ("g.setTransform(); g.getTransform().isIdentity", "true"),
            // a new size, even the same one, starts everything over
            ("c.width = c.width; [g.fillStyle, g.lineCap, g.font].join()", "#000000,butt,10px sans-serif"),
            ("c.width = -5; c.width", "300"),
            ("c.setAttribute('width', ' +7.9px'); c.width", "7"),
            ("c.removeAttribute('width'); c.width", "300"),
        ],
    );
}

#[test]
fn canvas_errors() {
    let mut h = canvas("width=40 height=30");
    check(
        &mut h,
        &[
            ("err(() => new CanvasRenderingContext2D())", "TypeError"),
            (
                "err(() => CanvasRenderingContext2D.prototype.fillRect.call({}, 1, 2, 3, 4))",
                "TypeError",
            ),
            (
                "err(() => CanvasRenderingContext2D.prototype.fillStyle)",
                "TypeError",
            ),
            ("err(() => g.fillRect(1, 2))", "TypeError"),
            ("err(() => g.fillRect(1, 2, NaN, Infinity))", "none"),
            ("err(() => g.arc(1, 2, -1, 0, 1))", "IndexSizeError"),
            ("err(() => g.roundRect(0, 0, 9, 9, -1))", "RangeError"),
            ("err(() => g.fill('odd'))", "TypeError"),
            (
                "err(() => g.createLinearGradient(0, 0, 1, NaN))",
                "TypeError",
            ),
            (
                "err(() => g.createRadialGradient(0, 0, -1, 0, 0, 1))",
                "IndexSizeError",
            ),
            (
                "err(() => g.createLinearGradient(0, 0, 1, 1).addColorStop(2, 'red'))",
                "IndexSizeError",
            ),
            (
                "err(() => g.createLinearGradient(0, 0, 1, 1).addColorStop(0, 'x'))",
                "SyntaxError",
            ),
            ("err(() => g.createPattern(c, 'x'))", "SyntaxError"),
            ("err(() => g.drawImage({}, 0, 0))", "TypeError"),
            ("err(() => g.drawImage(c, 0, 0, 1))", "TypeError"),
            (
                "err(() => g.drawImage(new OffscreenCanvas(0, 1), 0, 0))",
                "InvalidStateError",
            ),
            ("err(() => g.drawImage(new Image(), 0, 0))", "none"),
            ("err(() => g.getImageData(0, 0, 0, 1))", "IndexSizeError"),
            ("err(() => g.getImageData(0, 0, 1e5, 1e5))", "RangeError"),
            (
                "err(() => new ImageData(new Uint8ClampedArray(16), 3))",
                "IndexSizeError",
            ),
            ("err(() => new ImageData(1e5, 1e5))", "RangeError"),
        ],
    );
}

#[test]
fn canvas_pixels() {
    let mut h = canvas("width=40 height=30");
    check(
        &mut h,
        &[
            ("px(1, 1)", "0,0,0,0"),
            ("g.fillStyle = '#102030'; g.fillRect(0, 0, 20, 20); px(1, 1)", "16,32,48,255"),
            ("g.clearRect(5, 5, 5, 5); px(6, 6) + ' ' + px(4, 4)", "0,0,0,0 16,32,48,255"),
            // read back what was written, alpha and all, whatever the state
            ("g.globalAlpha = 0.1; g.translate(5, 5); const d = g.createImageData(2, 1); d.data.set([1, 2, 3, 255, 200, 100, 0, 128]); g.putImageData(d, 30, 20); px(30, 20) + ' ' + px(31, 20)", "1,2,3,255 199,100,0,128"),
            ("g.putImageData(d, 30, 25, 1, 0, 1, 1); px(30, 25) + ' ' + px(31, 25)", "0,0,0,0 199,100,0,128"),
            ("[...g.getImageData(1, 1, -2, -2).data].length + ' ' + px(-1, 0)", "16 0,0,0,0"),
            ("g.reset(); px(1, 1) + g.globalAlpha", "0,0,0,01"),
            // gradients, patterns, clips and modes
            ("const l = g.createLinearGradient(0, 0, 10, 0); l.addColorStop(0, '#000'); l.addColorStop(1, '#fff'); g.fillStyle = l; g.fillRect(0, 0, 40, 5); g.fillStyle === l && px(5, 1) + ' ' + px(20, 1)", "140,140,140,255 255,255,255,255"),
            ("const o = new OffscreenCanvas(2, 1), k = o.getContext('2d'); k.fillStyle = '#f00'; k.fillRect(0, 0, 1, 1); g.fillStyle = g.createPattern(o, 'repeat'); g.fillRect(0, 10, 9, 1); px(2, 10) + ' ' + px(3, 10)", "255,0,0,255 0,0,0,0"),
            ("g.save(); g.beginPath(); g.rect(0, 20, 5, 5); g.clip(); g.fillStyle = '#00f'; g.fillRect(0, 20, 9, 9); g.restore(); px(4, 21) + ' ' + px(6, 21)", "0,0,255,255 0,0,0,0"),
            ("g.fillStyle = '#000'; g.globalCompositeOperation = 'destination-out'; g.fillRect(0, 20, 2, 9); g.globalCompositeOperation = 'source-over'; px(1, 21) + ' ' + px(3, 21)", "0,0,0,0 0,0,255,255"),
            // a canvas drawn on itself
            ("g.drawImage(c, 2, 20, 3, 5, 3, 20, 3, 5); px(5, 21)", "0,0,255,255"),
            // text leaves ink where it is put, and measures
            ("g.reset(); g.font = '20px DejaVu Sans'; g.fillText('\\u2588', 2, 22); px(6, 15)", "0,0,0,255"),
            ("g.measureText('Hello').width > 30 && g.measureText('').width === 0", "true"),
            // hit tests
            ("g.beginPath(); g.rect(10, 10, 5, 5); [g.isPointInPath(12, 12), g.isPointInPath(16, 12), g.isPointInStroke(10, 12)].join()", "true,false,true"),
            // an opaque canvas
            ("const n = document.createElement('canvas').getContext('2d', { alpha: false }); n.clearRect(0, 0, 9, 9); px(1, 1, n)", "0,0,0,255"),
            // export
            ("const e = document.createElement('canvas'); e.width = e.height = 1; e.toDataURL().slice(0, 32)", "data:image/png;base64,iVBORw0KGg"),
            ("e.width = 0; e.toDataURL()", "data:,"),
        ],
    );
    h.js("window.r = []; (async () => { const b = await o.convertToBlob(); r.push(b.type); const m = await createImageBitmap(b, { resizeWidth: 4 }); r.push(m.width, m.height); g.reset(); g.imageSmoothingEnabled = false; g.drawImage(m, 0, 0); r.push(px(0, 0)); m.close(); r.push(m.width, err(() => g.drawImage(m, 0, 0))); })()");
    h.wait_js(
        "r.join(' ')",
        "image/png 4 2 255,0,0,255 0 InvalidStateError",
    );
}

/// What scripts draw shows on the page, at the size the page gives it.
#[test]
fn canvas_is_painted() {
    let mut h = canvas("width=40 height=20 style='width: 200px'");
    assert_eq!(h.js("c.offsetWidth + 'x' + c.offsetHeight"), "200x100");
    let at = |h: &H, x: usize, y: usize| {
        let c = h.tab.frame();
        let f = &*c;
        let i = (y * f.width as usize + x) * 4;
        f.pixels[i..i + 3].to_vec()
    };
    h.run_for(Duration::from_millis(20));
    assert_eq!(at(&h, 150, 50), [255, 255, 255]);
    h.js("requestAnimationFrame(() => { g.fillStyle = '#f00'; g.fillRect(20, 0, 20, 20); })");
    h.wait("the drawing", |h| at(h, 150, 50) == [255, 0, 0]);
    assert_eq!(at(&h, 50, 50), [255, 255, 255]);
    // a new size clears it and lays it out again
    h.js("c.width = 20");
    h.wait("the new size", |h| at(h, 150, 50) == [255, 255, 255]);
    assert_eq!(h.js("c.offsetHeight"), "200");
}

/// Too large a canvas, or too many, draws nothing; the page goes on.
#[test]
fn canvas_limits() {
    let mut h = canvas("width=40000 height=10");
    let probe = "(k) => { k.fillRect(0, 0, 9, 9); return k.getImageData(1, 1, 1, 1).data[3]; }";
    h.js(&format!("window.probe = {probe}; window.make = (w, h) => {{ const o = new OffscreenCanvas(w, h); return o.getContext('2d'); }}"));
    check(
        &mut h,
        &[
            ("probe(g) + c.toDataURL()", "0data:,"),
            ("c.width = 2e9; probe(g)", "0"),
            ("probe(make(8192, 4097))", "0"),
            // 256 MiB hold two canvases of 128 MiB
            ("window.a = make(8192, 4096); window.b = make(8192, 4096); probe(a) + probe(b)", "510"),
            ("window.d = make(100, 100); probe(d)", "0"),
            // what nobody can reach makes room
            ("window.a = null; 1", "1"),
            ("window.d = make(100, 100); probe(d)", "255"),
            ("window.b = window.d = null; let n = 0; for (let i = 0; i < 20; i++) n += probe(make(4096, 4096)); n / 255", "20"),
            // unbalanced saves, endless paths and texts
            ("c.width = 50; for (let i = 0; i < 1e5; i++) g.save(); for (let i = 0; i < 1e5; i++) g.restore(); probe(g)", "255"),
            ("g.fillText('x'.repeat(1e6), 0, 9); g.measureText('x'.repeat(1e6)).width > 1e5", "true"),
            ("g.lineWidth = 1e300; g.setLineDash([1e-300]); g.moveTo(-1e308, 0); g.lineTo(1e308, 1e308); g.stroke(); g.shadowBlur = 1e300; g.shadowColor = 'red'; g.shadowOffsetX = -1e300; g.fillRect(1e300, 0, 1e300, 1e300); g.scale(1e200, 1e200); g.fillRect(1e200, 1, 1, 1); g.setTransform(); probe(g)", "255"),
        ],
    );
}

/// A 1x1 red PNG.
fn red_png() -> Vec<u8> {
    let opts = cs_codec::png::EncodeOptions::default();
    cs_codec::png::encode_rgba(1, 1, &[255, 0, 0, 255], opts)
}

/// A page may show any image but read only its own, those another origin
/// lets it read, and `data:` ones.
#[test]
fn canvas_tainting() {
    let png = red_png();
    let image = |key, extra: &str| route(key, "image/png", extra, "").bytes(&png);
    let (own_listener, port) = bind();
    let (other, other_seen) = serve(vec![
        image("/plain.png", "Set-Cookie: other=1\r\n"),
        image("/open.png", "Access-Control-Allow-Origin: *\r\n"),
        image("/closed.png", ""),
        route(
            "/back.png",
            "image/png",
            &format!("Location: http://127.0.0.1:{port}/own.png\r\n"),
            "",
        )
        .status(302),
    ]);
    let page = format!(
        "<!doctype html><canvas id=c width=9 height=9></canvas><script>
const c = document.getElementById('c'); let g = c.getContext('2d'); {HELPERS}
window.r = {{}};
const B = 'http://127.0.0.1:{other}';
function t(name, src, cors) {{
  const i = new Image();
  if (cors) i.crossOrigin = cors;
  i.onerror = () => {{ r[name] = 'error'; }};
  i.onload = () => {{
    c.width = 9;
    g.drawImage(i, 0, 0);
    const p = document.createElement('canvas').getContext('2d');
    p.fillStyle = g.createPattern(i, 'repeat');
    p.fillRect(0, 0, 1, 1);
    const q = document.createElement('canvas').getContext('2d');
    q.drawImage(c, 0, 0);
    r[name] = [err(() => px(0, 0)), err(() => c.toDataURL()), err(() => c.toBlob(() => {{}})), err(() => px(0, 0, p)), err(() => px(0, 0, q))].join();
    createImageBitmap(i).then((b) => {{
      const k = new OffscreenCanvas(1, 1), kk = k.getContext('2d');
      kk.drawImage(b, 0, 0);
      return k.convertToBlob();
    }}).then(() => {{ r[name + ' bitmap'] = 'readable'; }}, (e) => {{ r[name + ' bitmap'] = e.name; }});
  }};
  i.src = src;
}}
t('own', '/own.png');
t('data', c.toDataURL());
t('plain', B + '/plain.png');
t('open', B + '/open.png', 'anonymous');
t('closed', B + '/closed.png', 'anonymous');
t('open with credentials', B + '/open.png', 'use-credentials');
t('away', '/away.png');
t('back', B + '/back.png');
</script>"
    );
    serve_on(
        own_listener,
        vec![
            route("/", "text/html", "", &page),
            image("/own.png", ""),
            route(
                "/away.png",
                "image/png",
                &format!("Location: http://127.0.0.1:{other}/plain.png\r\n"),
                "",
            )
            .status(302),
        ],
    );
    let url = format!("http://127.0.0.1:{port}/");
    let mut h = H::open_url(&url, fixture(&[]), NativeOptions::default());
    h.wait_js("Object.keys(r).length", "14");
    let clean = "none,none,none,none,none";
    let tainted = "SecurityError,SecurityError,SecurityError,SecurityError,SecurityError";
    for (name, want, bitmap) in [
        ("own", clean, "readable"),
        ("data", clean, "readable"),
        ("open", clean, "readable"),
        ("plain", tainted, "SecurityError"),
        ("away", tainted, "SecurityError"),
        ("back", tainted, "SecurityError"),
        ("closed", "error", "undefined"),
        ("open with credentials", "error", "undefined"),
    ] {
        assert_eq!(h.js(&format!("r['{name}']")), want, "{name}");
        assert_eq!(h.js(&format!("r['{name} bitmap']")), bitmap, "{name}");
    }
    let asked = hit(&other_seen, "GET /open.png").headers;
    assert!(
        asked.contains(&format!("origin: http://127.0.0.1:{port}\r\n")),
        "{asked}"
    );
    // a picture from the disk is nobody's to read, even for a local page
    let dir = fixture(&[
        (
            "index.html",
            "<!doctype html><img id=i src=a.svg><canvas id=c></canvas>",
        ),
        (
            "a.svg",
            "<svg xmlns='http://www.w3.org/2000/svg' width='5' height='5'/>",
        ),
    ]);
    let url = format!("file://{}/index.html", dir.display());
    let mut h = H::open_url(&url, dir, NativeOptions::default());
    h.wait_js("i.complete && i.naturalWidth", "5");
    h.js("window.g = c.getContext('2d'); g.drawImage(i, 0, 0); 1");
    assert!(h.eval("g.getImageData(0, 0, 1, 1)").is_err());
}

/// `load` and `error`: in the page, on images made by a script and never
/// inserted, from the cache, and for the same source set again.
#[test]
fn image_events() {
    let svg = "<svg xmlns='http://www.w3.org/2000/svg' width='10' height='10'/>";
    let mut h = H::open(&[
        (
            "index.html",
            r#"<!doctype html><script>window.log = []; addEventListener('load', () => log.push('window'));</script>
<img src=a.svg onload="log.push('inline')"><img src=no.svg onerror="log.push('broken')">"#,
        ),
        ("a.svg", svg),
        ("b.svg", svg),
    ]);
    h.wait_js("log.sort().join()", "broken,inline,window");
    h.js("log.length = 0; const i = new Image(); i.onload = () => log.push(i.naturalWidth); i.src = 'b.svg'; log.push(i.complete); window.i = i;");
    h.wait_js("log.join()", "false,10");
    h.js("i.src = 'b.svg'");
    h.wait_js("log.join()", "false,10,10");
    h.run_for(Duration::from_millis(50));
    assert_eq!(h.js("log.join()"), "false,10,10");
    h.js("log.length = 0; i.src = 'c.svg'; i.decode().catch((e) => log.push(e.name)); const j = new Image(); j.src = 'a.svg'; j.decode().then(() => log.push('decoded'));");
    h.wait_js("log.sort().join()", "EncodingError,decoded");
}

/// Text drawn on a canvas is pixels, also in text mode.
#[test]
fn canvas_text_keeps_its_fonts_in_text_mode() {
    let mut h = canvas("width=100 height=30");
    let measure = "g.font = '20px sans-serif'; g.measureText('illicit').width";
    let want = h.js(measure);
    h.tab.set_text_cells(Some(cs_api::TextCells {
        width: 10,
        height: 20,
        char_width: |_| 1,
    }));
    assert_eq!(h.js(measure), want);
    assert_ne!(want, "70");
    let ink = "g.fillText('illicit', 2, 22); \
        g.getImageData(0, 0, 100, 30).data.some(v => v) + ''";
    assert_eq!(h.js(ink), "true");
}

/// Canvas text uses the page's web fonts, which it has fetched when it
/// first needs them, and is drawn in text mode too.
#[test]
fn canvas_text_fonts() {
    let page = "<style>@font-face { font-family: Own; src: url(/own.otf) }</style>
<canvas id=c width=200 height=60></canvas><script>const g = c.getContext('2d');
g.font = '40px Own, monospace'; const w = () => g.measureText('Woof').width; const before = w();
const ink = () => { g.clearRect(0, 0, 200, 60); g.fillText('Woof', 5, 45);
  return g.getImageData(0, 0, 200, 60).data.filter((v, i) => i % 4 === 3 && v > 128).length; };</script>";
    let (port, _) = serve(vec![
        route("/", "text/html", "", page),
        route("/own.otf", "font/otf", "", "").bytes(CFF_FONT),
    ]);
    let url = format!("http://127.0.0.1:{port}/");
    let mut h = H::open_url(&url, fixture(&[]), NativeOptions::default());
    h.wait_js("w() !== before", "true");
    let drawn = h.js("ink()");
    assert!(drawn.parse::<u32>().unwrap() > 200, "{drawn}");
    h.tab.set_text_cells(Some(cs_api::TextCells {
        width: 10,
        height: 20,
        char_width: |_| 1,
    }));
    assert_eq!(h.js("ink()"), drawn);
}
