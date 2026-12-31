//! [`CefEngine`]: CEF initialization, the external message pump, tab
//! creation and orderly shutdown.

use std::cell::{Cell, RefCell};
use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::path::PathBuf;
use std::rc::{Rc, Weak};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use cef::*;
use cs_api::{Engine, Permission, Tab, Viewport, Waker};

use crate::app::{make_app, AppConfig, PumpState};
use crate::client::{make_client, Env, Stage, TabShared};
use crate::tab::{new_shared, CefTab};

/// Engine configuration.
#[derive(Clone)]
pub struct CefOptions {
    /// Where Chromium is, as [`crate::installed`] returned it.
    pub chromium_dir: PathBuf,
    /// Chromium profile directory (cookies, cache, local storage).
    pub profile_dir: PathBuf,
    /// Chromium's own log file.
    pub log_file: PathBuf,
    /// Maximum frames per second Chromium renders at.
    pub fps: u32,
    /// Use the headless Ozone platform (no X11/Wayland display needed).
    pub headless: bool,
    /// Confine Chromium's processes. Off only when the user says so.
    pub sandbox: bool,
    /// Draw WebGL, in software. With `sandbox`, the caller confines the
    /// process that does it ([`crate::draws_webgl`]).
    pub webgl: bool,
    pub extra_switches: Vec<(String, Option<String>)>,
    pub download_dir: PathBuf,
    pub user_agent: Option<String>,
    /// Where the user says they are (latitude, longitude): what sites that
    /// may know get. Nothing looks it up.
    pub location: Option<(f64, f64)>,
}

pub struct CefEngine {
    pump: Arc<PumpState>,
    last_pump: Instant,
    tabs: Vec<Weak<RefCell<TabShared>>>,
    env: Rc<Env>,
    /// The cookies and storage of private tabs, while there are any.
    private: Option<RequestContext>,
    shut_down: bool,
}

/// Longest time between message-loop iterations even if CEF schedules
/// nothing (CEF recommends a periodic call as a safety net).
const MAX_PUMP_INTERVAL: Duration = Duration::from_millis(50);

impl CefEngine {
    /// Initialize CEF. Must be called once, in the browser process, after
    /// [`crate::run_subprocess_if_needed`] returned `None`.
    pub fn new(opts: CefOptions, waker: Waker) -> Result<CefEngine, String> {
        if opts.sandbox {
            crate::sandbox::check()?;
        }
        // for `draws_webgl` in the processes to come
        match opts.webgl && opts.sandbox {
            true => std::env::set_var(crate::CONFINE_WEBGL, "1"),
            false => std::env::remove_var(crate::CONFINE_WEBGL),
        }
        crate::load(&opts.chromium_dir)?;
        #[cfg(target_os = "macos")]
        {
            crate::macos::set_main_bundle(&opts.chromium_dir)?;
            crate::macos::set_up_application();
        }
        use std::os::unix::fs::DirBuilderExt;
        let mut private = std::fs::DirBuilder::new();
        let _ = private
            .recursive(true)
            .mode(0o700)
            .create(&opts.profile_dir);
        if let Some(parent) = opts.log_file.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let pump = Arc::new(PumpState {
            next: Mutex::new(Some(Instant::now())),
            waker: Some(waker.clone()),
        });
        let mut app = make_app(
            AppConfig {
                headless: opts.headless,
                webgl: opts.webgl,
                extra_switches: opts.extra_switches.clone(),
            },
            Some(pump.clone()),
        );
        let exe = std::env::current_exe()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default();
        let profile = opts.profile_dir.to_string_lossy().into_owned();
        let chromium = opts.chromium_dir.to_string_lossy().into_owned();
        let log = opts.log_file.to_string_lossy().into_owned();
        let settings = Settings {
            no_sandbox: (!opts.sandbox).into(),
            browser_subprocess_path: CefString::from(exe.as_str()),
            multi_threaded_message_loop: 0,
            external_message_pump: 1,
            windowless_rendering_enabled: 1,
            command_line_args_disabled: 1,
            root_cache_path: CefString::from(profile.as_str()),
            cache_path: CefString::from(profile.as_str()),
            persist_session_cookies: 1,
            log_file: CefString::from(log.as_str()),
            log_severity: LogSeverity::WARNING,
            disable_signal_handlers: 1,
            background_color: 0xFFFF_FFFF,
            user_agent: CefString::from(opts.user_agent.as_deref().unwrap_or("")),
            #[cfg(target_os = "linux")]
            resources_dir_path: CefString::from(chromium.as_str()),
            #[cfg(target_os = "linux")]
            locales_dir_path: CefString::from(format!("{chromium}/locales").as_str()),
            #[cfg(target_os = "macos")]
            framework_dir_path: CefString::from(
                format!("{chromium}/Chromium Embedded Framework.framework").as_str(),
            ),
            ..Default::default()
        };
        let args = cef::args::Args::new();
        let ok = cef::initialize(
            Some(args.as_main_args()),
            Some(&settings),
            Some(&mut app),
            std::ptr::null_mut(),
        );
        if ok != 1 {
            return Err(format!("CEF failed to initialize (see {log})"));
        }
        // std's hash keys come from the system's random source
        let random = || RandomState::new().build_hasher().finish();
        let token = || format!("\u{1}cellsurf-{:016x}{:016x}", random(), random());
        Ok(CefEngine {
            pump,
            last_pump: Instant::now() - MAX_PUMP_INTERVAL,
            tabs: Vec::new(),
            private: None,
            env: Rc::new(Env {
                token: token(),
                copy_token: token(),
                download_dir: opts.download_dir,
                location: opts.location,
                // (a Mac always has a display; there Chromium asks by itself)
                headless: opts.headless && cfg!(target_os = "linux"),
                fps: opts.fps.clamp(1, 60),
                waker,
                popups: RefCell::default(),
                next_popup: Cell::new(1),
            }),
            shut_down: false,
        })
    }

    fn live_tabs(&mut self) -> Vec<Rc<RefCell<TabShared>>> {
        self.tabs
            .retain(|w| w.upgrade().map(|s| !s.borrow().closed).unwrap_or(false));
        self.tabs.iter().filter_map(|w| w.upgrade()).collect()
    }

    fn has_private_tabs(&mut self) -> bool {
        let popups = self.env.popups.borrow();
        let waiting = popups.iter().any(|p| p.1.borrow().private);
        drop(popups);
        // (one on its way out no longer counts)
        let open = |t: &TabShared| t.private && !t.closing;
        waiting || self.live_tabs().iter().any(|t| open(&t.borrow()))
    }

    fn open(
        &mut self,
        url: &str,
        viewport: Viewport,
        private: bool,
    ) -> Result<Box<dyn Tab>, String> {
        let shared = new_shared(viewport, url, self.env.clone());
        shared.borrow_mut().private = private;
        let mut client = make_client(&shared);
        let window_info = WindowInfo {
            windowless_rendering_enabled: 1,
            ..Default::default()
        };
        let settings = BrowserSettings {
            windowless_frame_rate: self.env.fps as i32,
            background_color: 0xFFFF_FFFF,
            ..Default::default()
        };
        let url = if url.is_empty() { "about:blank" } else { url };
        // The first page waits, behind an empty one, until the scripts that
        // run before a page's own are in place (see `cdp::Call::Ready`).
        {
            let mut sh = shared.borrow_mut();
            sh.stage = Stage::Blank;
            sh.pending_url = Some(url.to_string());
        }
        let context = if private { self.private.as_mut() } else { None };
        let ok = cef::browser_host_create_browser(
            Some(&window_info),
            Some(&mut client),
            Some(&CefString::from("about:blank")),
            Some(&settings),
            None,
            context,
        );
        if ok != 1 {
            return Err("CEF refused to create a browser".into());
        }
        self.tabs.push(Rc::downgrade(&shared));
        Ok(Box::new(CefTab::new(shared)))
    }
}

impl Engine for CefEngine {
    fn name(&self) -> &'static str {
        "cef"
    }

    fn create_tab(&mut self, url: &str, viewport: Viewport) -> Result<Box<dyn Tab>, String> {
        self.open(url, viewport, false)
    }

    fn create_private_tab(
        &mut self,
        url: &str,
        viewport: Viewport,
    ) -> Result<Box<dyn Tab>, String> {
        if !self.has_private_tabs() || self.private.is_none() {
            self.private = crate::app::private_context();
        }
        if self.private.is_none() {
            return Err("CEF refused to create a private context".into());
        }
        self.open(url, viewport, true)
    }

    fn take_popup(&mut self, id: u64) -> Option<Box<dyn Tab>> {
        let mut popups = self.env.popups.borrow_mut();
        let i = popups.iter().position(|p| p.0 == id)?;
        let (_, shared) = popups.remove(i);
        self.tabs.push(Rc::downgrade(&shared));
        Some(Box::new(CefTab::new(shared)))
    }

    fn set_permission(&mut self, origin: &str, what: Permission, allowed: Option<bool>) {
        crate::dialogs::set_permission(origin, what, allowed);
        // (what was allowed is asked for anew in private tabs)
        if let Some(private) = &self.private {
            crate::dialogs::set_content_setting(private, origin, what, allowed.filter(|a| !a));
        }
    }

    fn pump(&mut self) {
        if self.shut_down {
            return;
        }
        let now = Instant::now();
        let due = {
            let mut next = self.pump.next.lock().unwrap();
            let due = next.map(|t| t <= now).unwrap_or(false)
                || now.duration_since(self.last_pump) >= MAX_PUMP_INTERVAL;
            if due {
                *next = None;
            }
            due
        };
        if due {
            self.last_pump = now;
            cef::do_message_loop_work();
            if self.private.is_some() && !self.has_private_tabs() {
                self.private = None; // and its cookies with it
            }
        }
    }

    fn next_wakeup(&self) -> Option<Instant> {
        if self.shut_down {
            return None;
        }
        let safety = self.last_pump + MAX_PUMP_INTERVAL;
        let scheduled = *self.pump.next.lock().unwrap();
        Some(scheduled.map_or(safety, |s| s.min(safety)))
    }

    fn shutdown(&mut self) {
        if self.shut_down {
            return;
        }
        for (_, popup) in self.env.popups.take() {
            self.tabs.push(Rc::downgrade(&popup)); // never taken
        }
        for t in self.live_tabs() {
            t.borrow_mut().closing = true;
            let host = t.borrow().browser.as_ref().and_then(|b| b.host());
            if let Some(h) = host {
                h.close_browser(1);
            }
        }
        let deadline = Instant::now() + Duration::from_secs(3);
        while !self.live_tabs().is_empty() && Instant::now() < deadline {
            cef::do_message_loop_work();
            std::thread::sleep(Duration::from_millis(5));
        }
        for _ in 0..10 {
            cef::do_message_loop_work();
        }
        self.private = None;
        self.shut_down = true;
        cef::shutdown();
    }
}

impl Drop for CefEngine {
    fn drop(&mut self) {
        self.shutdown();
    }
}
