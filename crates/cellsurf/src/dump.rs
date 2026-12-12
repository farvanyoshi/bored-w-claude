//! Headless rendering: load a URL in an engine and save the viewport as
//! PNG. Used for testing and screenshots (`--dump-png`).

use std::time::{Duration, Instant};

use cs_api::{Engine, TabEvent, Viewport};

pub fn dump_png(
    engine: &mut dyn Engine,
    url: &str,
    viewport: Viewport,
    out: &str,
    settle: Duration,
    verbose: bool,
    say: &dyn Fn(&str),
) -> Result<(), String> {
    let mut tab = engine.create_tab(url, viewport)?;
    let start = Instant::now();
    let timeout = Duration::from_secs(30);
    let mut loaded = false;
    let mut last_change = Instant::now();
    let mut seen_paint = false;
    loop {
        engine.pump();
        for ev in tab.poll_events() {
            match ev {
                TabEvent::LoadingState { loading, .. } => {
                    loaded = !loading;
                    last_change = Instant::now();
                }
                TabEvent::LoadError { url, code, text } => say(&format!(
                    "load error {code} {}: {}",
                    cs_term::text::escape_controls(&text),
                    cs_term::text::escape_controls(&url)
                )),
                TabEvent::Console { level, message, .. } if verbose => {
                    // page text: never raw, it goes to the user's terminal
                    say(&format!(
                        "console[{level:?}] {}",
                        cs_term::text::escape_controls(&message)
                    ))
                }
                // a page stopped by the memory budget (F9) is not an
                // engine failure: its failure page is the screenshot
                TabEvent::Crashed(m) if cs_mem::is_oom(&m) => {
                    say(&format!("page stopped: {m}"));
                    last_change = Instant::now();
                }
                TabEvent::Crashed(m) => return Err(m),
                _ => {}
            }
        }
        if !tab.take_damage().is_empty() {
            seen_paint = true;
            last_change = Instant::now();
        }
        if (loaded && seen_paint && last_change.elapsed() >= settle) || start.elapsed() > timeout {
            break;
        }
        let wait = engine
            .next_wakeup()
            .map(|t| t.saturating_duration_since(Instant::now()))
            .unwrap_or(Duration::from_millis(10))
            .min(Duration::from_millis(10));
        std::thread::sleep(wait);
    }
    if !seen_paint {
        return Err("the page never painted".into());
    }
    let png = {
        let f = tab.frame();
        cs_codec::png::encode_rgba(
            f.width,
            f.height,
            &f.pixels,
            cs_codec::png::EncodeOptions {
                level: 6,
                filter: cs_codec::png::FilterStrategy::Adaptive,
                alpha: false,
            },
        )
    };
    std::fs::write(out, png).map_err(|e| format!("{out}: {e}"))?;
    tab.close();
    drop(tab);
    Ok(())
}
