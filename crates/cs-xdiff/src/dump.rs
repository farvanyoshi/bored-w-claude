//! Headless dumps: load a URL in any [`Engine`], wait until it settles,
//! and take its pixels, its console output and (optionally) the box probe
//! and visible text. `cellsurf --dump-png/--dump-console/--dump-boxes/
//! --dump-text` and the differential
//! suite both use this, so a reference recorded with Chromium and a check
//! of the native engine come from the same code.

use std::time::{Duration, Instant};

use cs_api::{DialogResponse, Engine, LogLevel, Tab, TabEvent, Viewport};

/// The box probe: see `probe.js`.
pub const PROBE: &str = include_str!("probe.js");

/// The title, then how many links can be seen, then the
/// text the page shows. A page script could ask the same, so nothing here
/// is a secret from it.
const TEXT: &str = r#"(function () {
  var links = Array.from(document.querySelectorAll('a[href]'));
  var seen = links.filter(function (a) {
    var r = a.getBoundingClientRect();
    return r.width > 0 && r.height > 0;
  });
  return document.title.replace(/\s+/g, ' ') + '\n' + seen.length + '\n' +
    (document.body ? document.body.innerText : '');
})()"#;

pub struct Options {
    pub viewport: Viewport,
    /// Quiet time after load before the page counts as settled.
    pub settle: Duration,
    pub timeout: Duration,
    /// Don't wait longer than this after load for the page to be quiet (a
    /// page with a moving part never is).
    pub patience: Duration,
    /// Run [`PROBE`] after settling.
    pub probe: bool,
    /// Read the title, link count and visible text after settling.
    pub text: bool,
    /// Report console messages through `say` as they come.
    pub verbose: bool,
    /// Scripts to run in turn after settling, for [`Dump::answers`].
    pub scripts: Vec<String>,
    /// An address that turns out to be a file is an error, and the copy the
    /// engine saved is removed.
    pub pages_only: bool,
}

pub struct Dump {
    pub width: u32,
    pub height: u32,
    /// RGBA, `width * height * 4`.
    pub pixels: Vec<u8>,
    /// One `level<TAB>text` line per message, control characters escaped.
    pub console: Vec<String>,
    /// The probe's output, when asked for.
    pub boxes: Option<String>,
    /// Title, visible link count and visible text, when asked for;
    /// control characters escaped.
    pub text: Option<String>,
    /// What each of [`Options::scripts`] answered, as it came: page text,
    /// with whatever is in it.
    pub answers: Vec<String>,
    /// The page's address at the end, after redirects.
    pub url: String,
    /// The engine shows its error page instead of the one asked for.
    pub failed: bool,
}

pub fn level_name(l: LogLevel) -> &'static str {
    match l {
        LogLevel::Debug => "debug",
        LogLevel::Info => "info",
        LogLevel::Warn => "warn",
        LogLevel::Error => "error",
    }
}

/// Load `url` and dump it. A page stopped by the memory budget (F9) is not
/// an error: its failure page is what gets dumped. Any other engine
/// failure is.
pub fn render(
    engine: &mut dyn Engine,
    url: &str,
    opts: &Options,
    say: &dyn Fn(&str),
) -> Result<Dump, String> {
    engine.chosen(url);
    let mut tab = engine.create_tab(url, opts.viewport)?;
    let start = Instant::now();
    let mut loaded = false;
    let mut last_change = Instant::now();
    let mut seen_paint = false;
    let mut loaded_at = None;
    let mut console = Vec::new();
    let mut on_event = |ev: TabEvent,
                        last_change: &mut Instant,
                        loaded: &mut bool|
     -> Result<Option<(u64, Result<String, String>)>, String> {
        match ev {
            TabEvent::LoadingState { loading, .. } => {
                *loaded = !loading;
                *last_change = Instant::now();
            }
            TabEvent::LoadError { url, code, text } => say(&format!(
                "load error {code} {}: {}",
                cs_term::text::escape_controls(&text),
                cs_term::text::escape_controls(&url)
            )),
            TabEvent::Console { level, message, .. } => {
                // page text: never raw, it may go to the user's terminal
                let line = format!(
                    "{}\t{}",
                    level_name(level),
                    cs_term::text::escape_controls(&message)
                );
                if opts.verbose {
                    say(&format!(
                        "console[{level:?}] {}",
                        cs_term::text::escape_controls(&message)
                    ));
                }
                console.push(line);
                // it may still be at work without showing anything new
                *last_change = Instant::now();
            }
            TabEvent::Crashed(m) if m.contains("the page used too much memory") => {
                say(&format!("page stopped: {m}"));
                *last_change = Instant::now();
            }
            TabEvent::Crashed(m) => return Err(m),
            TabEvent::Download(d) if opts.pages_only && d.complete => {
                let _ = std::fs::remove_file(d.path);
                return Err("that address is a file, not a page".into());
            }
            TabEvent::JsResult { id, result } => return Ok(Some((id, result))),
            _ => {}
        }
        Ok(None)
    };
    loop {
        engine.pump();
        for ev in tab.poll_events() {
            refuse(tab.as_mut(), &ev);
            on_event(ev, &mut last_change, &mut loaded)?;
        }
        if !tab.take_damage().is_empty() {
            seen_paint = true;
            last_change = Instant::now();
        }
        loaded_at = loaded.then(|| loaded_at.unwrap_or_else(Instant::now));
        let patient = loaded_at.is_none_or(|t| t.elapsed() < opts.patience);
        if (loaded && seen_paint && (last_change.elapsed() >= opts.settle || !patient))
            || start.elapsed() > opts.timeout
        {
            break;
        }
        nap(engine);
    }
    if !seen_paint {
        return Err("the page never painted".into());
    }
    let mut ask = |js: &str, what: &str| -> Result<String, String> {
        let id = tab.eval_js(js);
        let asked = Instant::now();
        loop {
            engine.pump();
            for ev in tab.poll_events() {
                refuse(tab.as_mut(), &ev);
                if let Some((rid, r)) = on_event(ev, &mut last_change, &mut loaded)? {
                    if rid == id {
                        return r.map_err(|e| format!("{what} failed: {e}"));
                    }
                }
            }
            if asked.elapsed() > Duration::from_secs(10) {
                return Err(format!("{what} did not answer"));
            }
            nap(engine);
        }
    };
    let boxes = match opts.probe {
        true => Some(ask(PROBE, "the box probe")?),
        false => None,
    };
    let text = match opts.text {
        true => Some(escape_lines(&ask(TEXT, "reading the text")?)),
        false => None,
    };
    let answers = opts
        .scripts
        .iter()
        .map(|js| ask(js, "reading the page"))
        .collect::<Result<_, _>>()?;
    let (url, failed) = (tab.url(), tab.failed());
    let (width, height, pixels) = {
        let f = tab.frame();
        (f.width, f.height, f.pixels.clone())
    };
    tab.close();
    drop(tab);
    Ok(Dump {
        width,
        height,
        pixels,
        console,
        boxes,
        text,
        answers,
        url,
        failed,
    })
}

/// No one is there to answer what a page asks (an alert, a download, a
/// sign-in), and its scripts may wait: the answer is always no.
fn refuse(tab: &mut dyn Tab, ev: &TabEvent) {
    if let TabEvent::Dialog(d) = ev {
        tab.respond_dialog(d.id, DialogResponse::Cancel);
    }
}

/// Page text may go to a terminal: keep its line breaks, escape the rest.
fn escape_lines(s: &str) -> String {
    s.split('\n')
        .map(|l| format!("{}\n", cs_term::text::escape_controls(l)))
        .collect()
}

fn nap(engine: &dyn Engine) {
    let wait = engine
        .next_wakeup()
        .map(|t| t.saturating_duration_since(Instant::now()))
        .unwrap_or(Duration::from_millis(10))
        .min(Duration::from_millis(10));
    std::thread::sleep(wait);
}

impl Dump {
    pub fn png(&self) -> Vec<u8> {
        cs_codec::png::encode_rgba(
            self.width,
            self.height,
            &self.pixels,
            cs_codec::png::EncodeOptions {
                level: 6,
                filter: cs_codec::png::FilterStrategy::Adaptive,
                alpha: false,
            },
        )
    }

    pub fn console_text(&self) -> String {
        let mut s = self.console.join("\n");
        if !s.is_empty() {
            s.push('\n');
        }
        s
    }
}
