//! The child process: loads one test at a time in a headless native engine
//! and prints how it went.

use std::collections::HashMap;
use std::io::{BufRead, Write};
use std::sync::mpsc::{channel, Receiver};
use std::sync::Arc;
use std::time::{Duration, Instant};

use cs_api::{Engine, Frame, Tab, TabEvent, Viewport, Waker};
use cs_font::FontDb;
use cs_native::{NativeEngine, NativeOptions};

use crate::collect::{Kind, Ref};
use crate::protocol::{Job, Outcome};

/// WPT's reference window.
const VIEWPORT: Viewport = Viewport {
    width: 800,
    height: 600,
    scale: 1.0,
};

/// How long a finished page must stay unchanged before it is compared.
const QUIET: Duration = Duration::from_millis(100);

/// Reference pictures kept per worker (about 2 MiB each).
const REF_CACHE: usize = 32;

struct Page {
    engine: NativeEngine,
    tab: Box<dyn Tab>,
    woken: Receiver<()>,
    events: Vec<TabEvent>,
    loading: bool,
    changed: Instant,
}

impl Page {
    fn open(fonts: &Arc<FontDb>, url: &str) -> Result<Page, String> {
        let (tx, woken) = channel();
        let waker: Waker = Arc::new(move || {
            let _ = tx.send(());
        });
        let mut engine =
            NativeEngine::with_fonts(NativeOptions::default(), waker, Arc::clone(fonts));
        let tab = engine.create_tab(url, VIEWPORT)?;
        Ok(Page {
            engine,
            tab,
            woken,
            events: Vec::new(),
            loading: true,
            changed: Instant::now(),
        })
    }

    /// One turn of the engine's loop, after sleeping until there is work.
    /// Returns the new events.
    fn step(&mut self) -> Vec<TabEvent> {
        let nap = self
            .engine
            .next_wakeup()
            .map_or(Duration::from_millis(10), |at| {
                at.saturating_duration_since(Instant::now())
                    .min(Duration::from_millis(10))
            });
        if self.woken.recv_timeout(nap).is_ok() {
            while self.woken.try_recv().is_ok() {}
            self.changed = Instant::now();
        }
        self.engine.pump();
        let events = self.tab.poll_events();
        if !self.tab.take_damage().is_empty() {
            self.changed = Instant::now();
        }
        for e in &events {
            if let TabEvent::LoadingState { loading, .. } = e {
                self.loading = *loading;
                self.changed = Instant::now();
            }
        }
        events
    }

    fn eval(&mut self, code: &str) -> Option<String> {
        let id = self.tab.eval_js(code);
        for _ in 0..100 {
            let events = self.step();
            let found = events.iter().find_map(|e| match e {
                TabEvent::JsResult { id: i, result } if *i == id => Some(result.clone()),
                _ => None,
            });
            self.events.extend(events);
            if let Some(r) = found {
                return r.ok();
            }
        }
        None
    }

    fn crash(events: &[TabEvent]) -> Option<String> {
        events.iter().find_map(|e| match e {
            TabEvent::Crashed(why) => Some(why.clone()),
            _ => None,
        })
    }

    /// Wait until the page is loaded, has dropped `reftest-wait` and stopped
    /// changing. Err if the engine failed on it or it never got there.
    fn settle(&mut self, limit: Instant) -> Result<(), String> {
        const READY: &str = "document.readyState === 'complete' && \
            !(document.documentElement && \
              document.documentElement.classList.contains('reftest-wait')) ? 1 : 0";
        let mut announced = false;
        loop {
            let events = self.step();
            self.events.extend(events);
            if let Some(why) = Page::crash(&self.events) {
                return Err(format!("crash: {why}"));
            }
            if !self.loading {
                if !announced {
                    announced = true;
                    self.eval(
                        "document.documentElement.dispatchEvent(\
                         new Event('TestRendered', {bubbles: true}))",
                    );
                }
                if self.changed.elapsed() >= QUIET {
                    if self.eval(READY).as_deref() != Some("0") {
                        return Ok(());
                    }
                    self.changed = Instant::now();
                }
            }
            if Instant::now() > limit {
                return Err("timeout".into());
            }
        }
    }
}

struct Worker {
    base: String,
    fonts: Arc<FontDb>,
    refs: HashMap<String, Frame>,
}

impl Worker {
    fn run(&mut self, job: &Job) -> Outcome {
        let limit = Instant::now() + job.limit;
        let url = format!("{}{}", self.base, job.url);
        match job.kind {
            Kind::Harness => self.harness(&url, limit),
            Kind::Reftest => self.reftest(&url, &job.refs, job.fuzzy, limit),
            Kind::Crash => match Page::open(&self.fonts, &url).and_then(|mut p| p.settle(limit)) {
                Err(e) if e.starts_with("crash") => Outcome::fail(e),
                _ => Outcome::pass(),
            },
        }
    }

    /// The test reports through the console (see `REPORT` in main.rs).
    fn harness(&self, url: &str, limit: Instant) -> Outcome {
        let mut page = match Page::open(&self.fonts, url) {
            Ok(p) => p,
            Err(e) => return Outcome::fail(e),
        };
        let (mut passed, mut total) = (0, 0);
        let mut first_failure = String::new();
        let mut uncaught = String::new();
        let mut end = None;
        while end.is_none() {
            for event in page.step() {
                match event {
                    TabEvent::Console { message, .. } => {
                        if let Some(rest) = message.strip_prefix("__wpt_result ") {
                            total += 1;
                            let (status, text) = rest.split_once(' ').unwrap_or((rest, ""));
                            if status == "0" {
                                passed += 1;
                            } else if first_failure.is_empty() {
                                first_failure = text.to_string();
                            }
                        } else if let Some(rest) = message.strip_prefix("__wpt_done ") {
                            let (status, text) = rest.split_once(' ').unwrap_or((rest, ""));
                            end = Some(match status {
                                "0" => String::new(),
                                "2" => "timeout: the harness gave up waiting".into(),
                                _ => format!("harness error: {text}"),
                            });
                        } else if uncaught.is_empty() && message.starts_with("Uncaught") {
                            uncaught = message;
                        }
                    }
                    TabEvent::Crashed(why) => end = Some(format!("crash: {why}")),
                    TabEvent::LoadError { text, .. } => end = Some(format!("load error: {text}")),
                    _ => {}
                }
            }
            if end.is_none() && Instant::now() > limit {
                end = Some("timeout".into());
            }
        }
        let mut message = end.unwrap_or_default();
        // a test that did not finish counts as at least one failure
        if total == 0 || (!message.is_empty() && passed == total) {
            total += 1;
        }
        if passed < total {
            if message.is_empty() {
                message = first_failure;
            }
            if !uncaught.is_empty() {
                message = format!("{message} | {uncaught}");
            }
        }
        Outcome {
            passed,
            total,
            message,
        }
    }

    fn picture(&self, url: &str, limit: Instant) -> Result<Frame, String> {
        let mut page = Page::open(&self.fonts, url)?;
        page.settle(limit)?;
        let frame = page.tab.frame();
        Ok(Frame::clone(&frame))
    }

    fn reftest(&mut self, url: &str, refs: &[Ref], fuzzy: (u8, u64), limit: Instant) -> Outcome {
        let test = match self.picture(url, limit) {
            Ok(f) => f,
            Err(e) => return Outcome::fail(e),
        };
        let mut matched = None;
        for (matching, path) in refs {
            if *matching && matched == Some(true) {
                continue;
            }
            let url = format!("{}{path}", self.base);
            if !self.refs.contains_key(&url) {
                let frame = match self.picture(&url, limit) {
                    Ok(f) => f,
                    Err(e) => return Outcome::fail(format!("reference: {e}")),
                };
                if self.refs.len() >= REF_CACHE {
                    self.refs.clear();
                }
                self.refs.insert(url.clone(), frame);
            }
            let (difference, pixels) = compare(&test, &self.refs[&url]);
            let same = difference == 0 || (difference <= fuzzy.0 && pixels <= fuzzy.1);
            if *matching {
                matched = Some(same);
            } else if same {
                return Outcome::fail("matches its mismatch reference".into());
            }
            if *matching && !same {
                let message = format!("{pixels} pixels differ by up to {difference}");
                if refs.iter().filter(|r| r.0).count() == 1 {
                    return Outcome::fail(message);
                }
            }
        }
        match matched {
            Some(false) => Outcome::fail("matches none of its references".into()),
            _ => Outcome::pass(),
        }
    }
}

/// The largest channel difference and the number of differing pixels.
fn compare(a: &Frame, b: &Frame) -> (u8, u64) {
    if a.width != b.width || a.height != b.height {
        return (255, u64::MAX);
    }
    let (mut most, mut count) = (0, 0);
    for (p, q) in a.pixels.chunks_exact(4).zip(b.pixels.chunks_exact(4)) {
        if p != q {
            count += 1;
            for i in 0..4 {
                most = most.max(p[i].abs_diff(q[i]));
            }
        }
    }
    (most, count)
}

/// Run jobs from stdin until it closes.
pub fn run(base: &str, fonts: FontDb) {
    let mut worker = Worker {
        base: base.to_string(),
        fonts: Arc::new(fonts),
        refs: HashMap::new(),
    };
    let out = std::io::stdout();
    for line in std::io::stdin().lock().lines() {
        let Ok(line) = line else { return };
        let outcome = match Job::parse(&line) {
            Some(job) => worker.run(&job),
            None => Outcome::fail(format!("bad job line: {line}")),
        };
        let mut out = out.lock();
        if writeln!(out, "{}", outcome.line())
            .and_then(|()| out.flush())
            .is_err()
        {
            return;
        }
    }
}
