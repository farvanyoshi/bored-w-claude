//! Headless dumps: load a URL in any [`Engine`], wait until it settles,
//! and take its pixels, its console output and (optionally) the box probe.
//! `cellsurf --dump-png/--dump-console/--dump-boxes` and the differential
//! suite both use this, so a reference recorded with Chromium and a check
//! of the native engine come from the same code.

use std::time::{Duration, Instant};

use cs_api::{Engine, LogLevel, TabEvent, Viewport};

/// The box probe: see `probe.js`.
pub const PROBE: &str = include_str!("probe.js");

pub struct Options {
    pub viewport: Viewport,
    /// Quiet time after load before the page counts as settled.
    pub settle: Duration,
    pub timeout: Duration,
    /// Run [`PROBE`] after settling.
    pub probe: bool,
    /// Report console messages through `say` as they come.
    pub verbose: bool,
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
    let mut tab = engine.create_tab(url, opts.viewport)?;
    let start = Instant::now();
    let mut loaded = false;
    let mut last_change = Instant::now();
    let mut seen_paint = false;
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
            }
            TabEvent::Crashed(m) if m.contains("the page used too much memory") => {
                say(&format!("page stopped: {m}"));
                *last_change = Instant::now();
            }
            TabEvent::Crashed(m) => return Err(m),
            TabEvent::JsResult { id, result } => return Ok(Some((id, result))),
            _ => {}
        }
        Ok(None)
    };
    loop {
        engine.pump();
        for ev in tab.poll_events() {
            on_event(ev, &mut last_change, &mut loaded)?;
        }
        if !tab.take_damage().is_empty() {
            seen_paint = true;
            last_change = Instant::now();
        }
        if (loaded && seen_paint && last_change.elapsed() >= opts.settle)
            || start.elapsed() > opts.timeout
        {
            break;
        }
        nap(engine);
    }
    if !seen_paint {
        return Err("the page never painted".into());
    }
    let boxes = if opts.probe {
        let id = tab.eval_js(PROBE);
        let asked = Instant::now();
        let mut got = None;
        while got.is_none() {
            engine.pump();
            for ev in tab.poll_events() {
                if let Some((rid, r)) = on_event(ev, &mut last_change, &mut loaded)? {
                    if rid == id {
                        got = Some(r);
                    }
                }
            }
            if asked.elapsed() > Duration::from_secs(10) {
                return Err("the box probe did not answer".into());
            }
            nap(engine);
        }
        Some(
            got.expect("set above")
                .map_err(|e| format!("the box probe failed: {e}"))?,
        )
    } else {
        None
    };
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
    })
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
