//! CEF `App` and `BrowserProcessHandler`: command-line switches and the
//! external message pump scheduling.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use cef::*;

/// Shared between the CEF callback (any thread) and the engine.
pub struct PumpState {
    pub next: Mutex<Option<Instant>>,
    pub waker: Option<cs_api::Waker>,
}

impl PumpState {
    pub fn schedule(&self, delay_ms: i64) {
        let when = Instant::now() + Duration::from_millis(delay_ms.max(0) as u64);
        {
            let mut next = self.next.lock().unwrap();
            *next = Some(next.map_or(when, |n| n.min(when)));
        }
        if let Some(w) = &self.waker {
            w();
        }
    }
}

#[derive(Clone, Default)]
pub struct AppConfig {
    /// Use Chromium's headless Ozone platform (no X11/Wayland needed).
    pub headless: bool,
    /// Extra `--switch[=value]` arguments for Chromium.
    pub extra_switches: Vec<(String, Option<String>)>,
}

wrap_app! {
    struct CellsurfApp {
        config: AppConfig,
        process_handler: Option<BrowserProcessHandler>,
    }

    impl App {
        fn on_before_command_line_processing(
            &self,
            process_type: Option<&CefString>,
            command_line: Option<&mut CommandLine>
        ) {
            let is_browser = process_type.map(|p| p.to_string().is_empty()).unwrap_or(true);
            let Some(cl) = command_line else { return };
            if !is_browser {
                return;
            }
            let add = |k: &str, v: Option<&str>| match v {
                Some(v) => cl.append_switch_with_value(Some(&CefString::from(k)), Some(&CefString::from(v))),
                None => cl.append_switch(Some(&CefString::from(k))),
            };
            // Software output: every frame arrives through OnPaint.
            add("disable-gpu", None);
            add("disable-gpu-compositing", None);
            // No keyring prompts, no background update traffic.
            add("password-store", Some("basic"));
            add("use-mock-keychain", None);
            add("disable-component-update", None);
            add("no-first-run", None);
            add("no-default-browser-check", None);
            if self.config.headless {
                add("ozone-platform", Some("headless"));
            }
            for (k, v) in &self.config.extra_switches {
                add(k, v.as_deref());
            }
        }

        fn browser_process_handler(&self) -> Option<BrowserProcessHandler> {
            self.process_handler.clone()
        }
    }
}

wrap_browser_process_handler! {
    struct ProcessHandler {
        pump: Arc<PumpState>,
    }

    impl BrowserProcessHandler {
        fn on_schedule_message_pump_work(&self, delay_ms: i64) {
            self.pump.schedule(delay_ms);
        }
    }
}

pub fn make_app(config: AppConfig, pump: Option<Arc<PumpState>>) -> App {
    let handler = pump.map(ProcessHandler::new);
    CellsurfApp::new(config, handler)
}
