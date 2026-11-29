//! Seeded mutation campaign over the parsers that read untrusted data:
//! fonts, HTML, CSS, URLs and JavaScript. The same seed always gives the
//! same inputs, so a failure is reproducible from its name and round.
//!
//! By default it runs 2 rounds per seed (a few seconds). `CAMPAIGN=n` runs
//! `n` rounds per seed, `ONLY=font|html|css|url|js` one target. A failure is
//! either a panic or, for URLs, a serialization that doesn't parse back to
//! itself; the two are counted and reported separately, and both fail the
//! test. The font target is skipped when the system fonts it uses are
//! missing.
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::Arc;

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n.max(1) as u64) as usize
    }
}

const TOKENS: &[&str] = &[
    "<",
    ">",
    "</",
    "<!--",
    "-->",
    "<![CDATA[",
    "&",
    "&#x",
    ";",
    "\"",
    "'",
    "=",
    "{",
    "}",
    "(",
    ")",
    "[",
    "]",
    "<table>",
    "<tr>",
    "<td>",
    "<select>",
    "<template>",
    "<svg>",
    "<math>",
    "<b>",
    "<a>",
    "<p>",
    "<script>",
    "</script>",
    "<style>",
    "<form>",
    "<frameset>",
    "<caption>",
    "<col>",
    "<body>",
    "<html>",
    "<head>",
    "@media",
    "@import",
    "@supports",
    ":not(",
    ":is(",
    "var(",
    "calc(",
    "!important",
    "url(",
    "\\",
    "/*",
    "*/",
    "function",
    "=>",
    "yield",
    "await",
    "async",
    "class",
    "extends",
    "super",
    "`",
    "${",
    "...",
    "?.",
    "??",
    "\\u{",
    "\\p{",
    "(?<",
    "(?=",
    "(?<!",
    "+",
    "*",
    "?",
    "{1,",
    "|",
    "^",
    "$",
    "0x",
    "1e999",
    "-0",
    "\0",
    "\r",
    "\u{feff}",
    "\u{202e}",
    "\u{10ffff}",
    "://",
    "@",
    ":",
    "#",
    "?",
    "%",
    "%00",
    "..",
    "//",
    "[::1]",
    "xn--",
];

fn mutate(data: &[u8], rng: &mut Rng) -> Vec<u8> {
    let mut d = data.to_vec();
    if d.is_empty() {
        d.push(b'a');
    }
    for _ in 0..1 + rng.below(3) {
        if d.is_empty() {
            d.push(b'a');
        }
        match rng.below(7) {
            0 => {
                let i = rng.below(d.len());
                d[i] ^= 1 << rng.below(8);
            }
            1 => {
                let i = rng.below(d.len());
                d[i] = [0, 1, 0x7f, 0x80, 0xff][rng.below(5)];
            }
            2 => d.truncate(1 + rng.below(d.len())),
            3 => {
                let i = rng.below(d.len());
                let n = (1 + rng.below(64)).min(d.len() - i);
                d.drain(i..i + n);
            }
            4 => {
                let i = rng.below(d.len());
                let n = (1 + rng.below(64)).min(d.len() - i);
                let run = d[i..i + n].to_vec();
                let reps = 1 + rng.below(50);
                for _ in 0..reps {
                    d.splice(i..i, run.iter().copied());
                }
            }
            5 => {
                let t = TOKENS[rng.below(TOKENS.len())].as_bytes();
                let i = rng.below(d.len());
                let reps = 1 + rng.below(40);
                for _ in 0..reps {
                    d.splice(i..i, t.iter().copied());
                }
            }
            _ => {
                if d.len() >= 4 {
                    let i = rng.below(d.len() - 3);
                    d[i..i + 4].copy_from_slice(&[0xff, 0xff, 0xff, 0x7f]);
                }
            }
        }
    }
    d
}

fn campaign(name: &str, seeds: &[Vec<u8>], rounds: usize, f: impl Fn(&[u8])) -> usize {
    let mut rng = Rng(0x5EED_0000_0000_0001 ^ name.len() as u64);
    let mut fails = 0;
    for (si, seed) in seeds.iter().enumerate() {
        for round in 0..rounds {
            let bad = mutate(seed, &mut rng);
            if catch_unwind(AssertUnwindSafe(|| f(&bad))).is_err() {
                fails += 1;
                if fails <= 3 {
                    let p = std::env::temp_dir().join(format!("campaign-{name}-{si}-{round}"));
                    let _ = std::fs::write(&p, &bad);
                    eprintln!("FAIL {name} seed {si} round {round} -> {}", p.display());
                }
            }
        }
    }
    eprintln!("{name}: {} inputs, {fails} panics", seeds.len() * rounds);
    fails
}

fn read_dir(dir: &str, ext: &str) -> Vec<Vec<u8>> {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(dir);
    let mut v: Vec<std::path::PathBuf> = std::fs::read_dir(root)
        .map(|d| d.filter_map(|e| e.ok().map(|e| e.path())).collect())
        .unwrap_or_default();
    v.sort();
    v.into_iter()
        .filter(|p| p.extension().and_then(|e| e.to_str()) == Some(ext))
        .filter_map(|p| std::fs::read(p).ok())
        .collect()
}

#[test]
fn campaign_all() {
    let rounds: usize = std::env::var("CAMPAIGN")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(2);
    let only = std::env::var("ONLY").unwrap_or_default();
    let want = |n: &str| only.is_empty() || only == n;
    let mut total = 0;

    if want("font") {
        let fonts: Vec<Vec<u8>> = [
            "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
            "/usr/share/fonts/truetype/liberation/LiberationSerif-Regular.ttf",
        ]
        .iter()
        .filter_map(|p| std::fs::read(p).ok())
        .collect();
        total += campaign("font", &fonts, rounds, |d| {
            let data: Arc<[u8]> = d.into();
            let _ = cs_font::ttf::Font::face_count(&data);
            if let Some(f) = cs_font::ttf::Font::parse(data, 0) {
                for c in ['a', 'W', 'é', '中', '\u{1F600}', ' '] {
                    let g = f.glyph_index(c);
                    let _ = (f.advance(g), f.left_side_bearing(g), f.kerning(g, g));
                    let _ = f.outline(g);
                }
                for g in [0u16, 1, 2, 100, 1000, 65535] {
                    let _ = f.outline(g);
                    let _ = f.advance(g);
                }
            }
        });
    }
    let pages = read_dir("../../tests/fixtures/pages", "html");
    if want("html") {
        total += campaign("html", &pages, rounds * 4, |d| {
            let s = String::from_utf8_lossy(d);
            let doc = cs_html::parse_document(&s, true);
            let out = cs_html::serialize::outer_html(&doc, cs_dom::ROOT);
            let _ = cs_html::parse_document(&out, false);
        });
    }
    if want("css") {
        let mut css = Vec::new();
        for p in &pages {
            let s = String::from_utf8_lossy(p);
            if let (Some(a), Some(b)) = (s.find("<style>"), s.find("</style>")) {
                css.push(s[a + 7..b].as_bytes().to_vec());
            }
        }
        css.push(b"a > b ~ c + d e:not(.x):is(#y, [z=\"1\" i])::before { color: rgb(1 2 3 / 50%); width: calc(100% - var(--a, 2px) * 3); margin: 1px 2em 3% auto; font: italic bold 12px/1.5 \"A B\", serif; background: url(x.png) no-repeat; transform: none } @media (min-width: 10px) and (max-width: 99em) { p { display: grid } } @import url(a.css) screen; @supports (display: flex) { q { display: flex } }".to_vec());
        total += campaign("css", &css, rounds * 4, |d| {
            let s = String::from_utf8_lossy(d);
            let _ = cs_css::parser::parse_stylesheet(&s);
            let cvs = cs_css::parser::parse_component_values(&s);
            let _ = cs_css::selector::parse_selector_list(&cvs);
        });
    }
    if want("url") {
        let urls: Vec<Vec<u8>> = [
            "https://user:pw@example.com:8080/a/b/../c;d?x=1&y=%20#frag",
            "http://[2001:db8::1]:80/",
            "file:///C:/x/y",
            "data:text/html;base64,AAAA",
            "//host/path",
            "../../x?y#z",
            "http://xn--bcher-kva.example/%E2%82%AC",
            "javascript:alert(1)",
            "about:blank",
            "http://1.2.3.4.5/",
            "http://0x7f.1/",
        ]
        .iter()
        .map(|s| s.as_bytes().to_vec())
        .collect();
        let base = cs_net::url::Url::parse("https://example.com/a/b?c#d").unwrap();
        // a URL whose serialization doesn't parse back to itself is a defect,
        // but not a panic: counted on its own
        let unstable = std::cell::RefCell::new(Vec::new());
        total += campaign("url", &urls, rounds * 20, |d| {
            let s = String::from_utf8_lossy(d);
            let _ = cs_net::url::Url::parse(&s);
            if let Ok(u) = cs_net::url::Url::parse_with_base(&s, Some(&base)) {
                let t = u.to_string();
                let again = cs_net::url::Url::parse(&t).map(|x| x.to_string());
                if again.as_deref().ok() != Some(t.as_str()) {
                    unstable
                        .borrow_mut()
                        .push(format!("{s:?} -> {t:?} -> {again:?}"));
                }
            }
            let _ = cs_net::url::percent_decode(&s);
            let _ = cs_net::url::form_decode(&s);
        });
        let unstable = unstable.into_inner();
        eprintln!("url: {} unstable round trips", unstable.len());
        for u in unstable.iter().take(5) {
            eprintln!("  {u}");
        }
        assert!(
            unstable.is_empty(),
            "{} URLs don't survive serialize and parse",
            unstable.len()
        );
    }
    if want("js") {
        let js = read_dir("../kelp/tests/js", "js");
        total += campaign("js", &js, rounds / 4 + 1, |d| {
            let s = String::from_utf8_lossy(d);
            let mut vm = kelp::Vm::new();
            vm.host.console = Box::new(|_, _| {});
            vm.deadline = Some(std::time::Instant::now() + std::time::Duration::from_millis(100));
            let _ = vm.eval_script(&s, "c.js", false);
            vm.run_jobs();
        });
    }
    assert_eq!(total, 0, "panics found (see FAIL lines above)");
}
