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
    /// Draw WebGL with SwiftShader.
    pub webgl: bool,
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
            if self.config.webgl {
                // SwiftShader draws WebGL. It starts threads before Chromium
                // can confine the process, so cellsurf does that
                // (`draws_webgl`).
                add("use-angle", Some("swiftshader"));
                add("enable-unsafe-swiftshader", None);
            } else {
                // The process that draws stops if its sandbox can't be set
                // up, instead of going on without one.
                add("gpu-sandbox-failures-fatal", Some("yes"));
            }
            // The terminal can move what it shows by whole rows only.
            add("disable-smooth-scrolling", None);
            // No keyring prompts, and as little traffic the user did not ask
            // for as Chromium allows: background fetches to Google services
            // are off (more in `turn_off_background_traffic`; `disable-sync`
            // stops a download from redirector.gvt1.com at start).
            add("password-store", Some("basic"));
            add("use-mock-keychain", None);
            add("disable-component-update", None);
            add("disable-background-networking", None);
            add("disable-domain-reliability", None);
            add("disable-sync", None);
            add("no-pings", None);
            add("no-first-run", None);
            // sign-ins go to `RequestHandler::auth_credentials`, not to a
            // window of Chrome's
            add("disable-chrome-login-prompt", None);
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
        fn on_context_initialized(&self) {
            turn_off_background_traffic();
            forget_permissions();
        }

        fn on_schedule_message_pump_work(&self, delay_ms: i64) {
            self.pump.schedule(delay_ms);
        }
    }
}

/// Turn off the network activity Chromium starts on its own, before any
/// page asks for anything (checked with a logging proxy: without these, a
/// local page made it contact update.googleapis.com, redirector.gvt1.com,
/// www.google.com and clients2.google.com within a second of starting, and
/// probe dns.google directly). The switches in
/// `on_before_command_line_processing` do not cover these; they are Local
/// State preferences:
/// - `component_updates.component_updates_enabled`: the component updater;
/// - `network_time.network_time_queries_enabled`: clock checks against
///   Google's time service;
/// - `dns_over_https.mode`: the default "automatic" mode recognizes a public
///   resolver in the system configuration (8.8.8.8, 1.1.1.1, ...) and probes
///   that provider's DNS-over-HTTPS server with direct connections, which
///   ignore a configured proxy. With it off, names are resolved by the system
///   resolver, as everywhere else in cellsurf.
///
/// And one preference of the profile, `safebrowsing.enabled`: with it, each
/// download's address, name and hash go to sb-ssl.google.com. This Chromium
/// has no Google API key, so that check can't protect anyone; it only tells
/// Google what was downloaded.
fn turn_off_background_traffic() {
    if let Some(profile) = request_context_get_global_context() {
        keep_downloads_private(&profile);
    }
    let Some(prefs) = preference_manager_get_global() else {
        return;
    };
    set(
        &prefs,
        "component_updates.component_updates_enabled",
        &|v| v.set_bool(0),
    );
    set(&prefs, "network_time.network_time_queries_enabled", &|v| {
        v.set_bool(0)
    });
    set(&prefs, "dns_over_https.mode", &|v| {
        v.set_string(Some(&CefString::from("off")))
    });
}

/// The profile's part of it, which every context has its own of.
fn keep_downloads_private(profile: &impl ImplPreferenceManager) {
    set(profile, "safebrowsing.enabled", &|v| v.set_bool(0));
}

wrap_request_context_handler! {
    struct PrivateContextHandler;

    impl RequestContextHandler {
        fn on_request_context_initialized(&self, context: Option<&mut RequestContext>) {
            if let Some(context) = context {
                keep_downloads_private(context);
            }
        }
    }
}

/// A context of its own that is kept in memory only: what private tabs share.
pub(crate) fn private_context() -> Option<RequestContext> {
    let mut handler = PrivateContextHandler::new();
    // (no `cache_path`: nothing of it goes to disk)
    request_context_create_context(Some(&RequestContextSettings::default()), Some(&mut handler))
}

fn set(prefs: &impl ImplPreferenceManager, name: &str, make: &dyn Fn(&Value) -> i32) {
    let Some(mut value) = value_create() else {
        return;
    };
    make(&value);
    let mut error = CefString::from("");
    let name = CefString::from(name);
    if prefs.set_preference(Some(&name), Some(&mut value), Some(&mut error)) != 1 {
        eprintln!("cellsurf: could not set the Chromium preference {name}: {error}");
    }
}

/// Chromium keeps every answer to a permission request in its profile. The
/// user's decisions are the shell's to keep (it tells them to the engine),
/// so answers meant for one visit end here at the latest.
fn forget_permissions() {
    let Some(profile) = request_context_get_global_context() else {
        return;
    };
    for name in [
        "geolocation",
        "geolocation_with_options",
        "notifications",
        "media_stream_mic",
        "media_stream_camera",
        "automatic_downloads",
        "midi_sysex",
        "clipboard",
        "storage_access",
        "top_level_storage_access",
        "local_network_access",
        "local_network",
        "loopback_network",
    ] {
        let name = format!("profile.content_settings.exceptions.{name}");
        set(&profile, &name, &|v| {
            v.set_dictionary(dictionary_value_create().as_mut())
        });
    }
}

pub fn make_app(config: AppConfig, pump: Option<Arc<PumpState>>) -> App {
    let handler = pump.map(ProcessHandler::new);
    CellsurfApp::new(config, handler)
}
