//! cellsurf — a mouse-aware terminal web browser.

mod args;
#[cfg(feature = "cef")]
mod chromium;
mod demo;
mod paths;
mod print;
mod session;
mod shell;
mod watch;

use std::os::fd::AsFd;
use std::sync::Arc;
use std::time::Duration;

use cs_api::{Engine, Viewport};
use session::{Session, SessionOptions};

// Counts heap bytes for the native engine's memory budget (F9).
#[global_allocator]
static ALLOC: cs_mem::Counting = cs_mem::Counting;

fn set_memory_limit(mib: usize) {
    cs_mem::set_limit(mib.saturating_mul(1 << 20));
}

fn main() {
    // the process that runs the native engine's pages
    if std::env::args_os()
        .nth(1)
        .is_some_and(|a| a == cs_remote::PAGE_PROCESS)
    {
        std::process::exit(cs_remote::page_process(cs_term::width::char_width));
    }

    // the process that runs the password manager
    let mut own = std::env::args().skip(1);
    if own.next().as_deref() == Some(shell::passwords::HELPER) {
        shell::passwords::serve(&own.next().unwrap_or_default());
        return;
    }

    // Chromium's sandbox does not hold the process that draws WebGL, so it
    // gets one of ours, before any of Chromium runs in it.
    #[cfg(all(feature = "cef", target_os = "linux"))]
    if cs_cef::draws_webgl() && !cs_remote::lock_up_drawing(&paths::chromium_dir()) {
        eprintln!("cellsurf: can't confine the process that draws WebGL");
        std::process::exit(1);
    }

    // Chromium re-executes this binary for its renderer/GPU/utility
    // processes; those must not run any of our code.
    #[cfg(feature = "cef")]
    if let Some(code) = cs_cef::run_subprocess_if_needed(&paths::chromium_dir()) {
        std::process::exit(code);
    }

    let args = match args::parse(std::env::args().skip(1)) {
        Ok(a) => a,
        Err(e) => {
            if !e.is_empty() {
                eprintln!("cellsurf: {e}\n");
            }
            eprint!("{}", args::USAGE);
            std::process::exit(if e.is_empty() { 0 } else { 2 });
        }
    };

    cs_mem::set_limit(cs_mem::DEFAULT_LIMIT);
    if let Some(m) = args.memory_limit {
        set_memory_limit(m);
    }
    paths::prepare_data_dir();
    // (before cellsurf confines itself: see shell/passwords.rs)
    let passwords = shell::store::Config::load()
        .get("passwords")
        .and_then(shell::passwords::Helper::start);
    confine(&args);

    #[cfg(feature = "cef")]
    if args.install_chromium {
        if let Err(e) = chromium::install(&|m| eprintln!("{m}")) {
            eprintln!("cellsurf: {e}");
            std::process::exit(1);
        }
        return;
    }

    if args.demo {
        let session = start_session(&args);
        if let Err(e) = demo::run(session) {
            eprintln!("cellsurf: {e}");
            std::process::exit(1);
        }
        return;
    }

    if let Some(out) = &args.dump_layout {
        let url = args::fixup_url(args.url.as_deref().unwrap_or("about:blank"));
        let vp = Viewport {
            width: args.size.0,
            height: args.size.1,
            scale: args.scale,
        };
        let timeout = Duration::from_secs(30);
        let dumped = cs_remote::dump_layout(remote_options(&args), &url, vp, timeout);
        match dumped {
            Ok(s) => {
                if let Err(e) = std::fs::write(out, s) {
                    eprintln!("cellsurf: {out}: {e}");
                    std::process::exit(1);
                }
            }
            Err(e) => {
                eprintln!("cellsurf: {e}");
                std::process::exit(1);
            }
        }
        return;
    }

    if args.dump_png.is_some()
        || args.dump_console.is_some()
        || args.dump_boxes.is_some()
        || args.dump_text.is_some()
        || args.print.is_some()
    {
        let url = args::fixup_url(args.url.as_deref().unwrap_or("about:blank"));
        // (kept from before the redirection below)
        let stdout = std::io::stdout().as_fd().try_clone_to_owned();
        // a script's user gets the engine and scripts they browse with
        let mut args = args;
        if args.print.is_some() {
            let config = shell::store::Config::load();
            args.engine = args.engine.or(config.get("engine").map(String::from));
            if args.no_js || config.flag("javascript") == Some(false) {
                let what = if args.watch.is_some() {
                    "--watch"
                } else {
                    "--print"
                };
                eprintln!("cellsurf: {what} needs JavaScript, which is turned off");
                std::process::exit(1);
            }
        }
        // Chromium and its child processes write their own diagnostics
        // (D-Bus, TLS, GPU notices) to stdout/stderr. Here they would bury
        // cellsurf's lines, so they go to the log file, as in interactive
        // mode; cellsurf's own messages still reach the real stderr.
        let real_stderr = if cfg!(feature = "cef") && engine_name(&args) == "cef" {
            paths::redirect_stdio(&paths::data_dir().join("cellsurf.log"))
        } else {
            None
        };
        let say = |m: &str| paths::report(&real_stderr, m);
        #[cfg(feature = "cef")]
        if engine_name(&args) == "cef" {
            if let Err(e) = chromium::ready(!args.no_sandbox) {
                say(&format!("cellsurf: {e}"));
                std::process::exit(1);
            }
        }
        // (a dump goes by the lists there are; it downloads none)
        start_blocking(&shell::store::Config::load(), false);
        let mut engine = match make_engine(&args, Arc::new(|| {})) {
            Ok(e) => e,
            Err(e) => {
                say(&format!("cellsurf: {e}"));
                std::process::exit(1);
            }
        };
        let opts = cs_xdiff::dump::Options {
            viewport: Viewport {
                width: args.size.0,
                height: args.size.1,
                scale: args.scale,
            },
            // (a page half filled in would look changed)
            settle: Duration::from_millis(match args.watch {
                Some(_) => args.wait_ms.max(2000),
                None => args.wait_ms,
            }),
            timeout: Duration::from_secs(30),
            patience: match args.print {
                Some(_) => Duration::from_millis(args.wait_ms.saturating_add(5000)),
                None => Duration::MAX,
            },
            probe: args.dump_boxes.is_some(),
            text: args.dump_text.is_some(),
            verbose: args.verbose,
            scripts: print::scripts(&args),
            pages_only: args.watch.is_some(),
        };
        if let Some(every) = args.watch {
            let r = stdout.map_err(|e| e.to_string()).and_then(|out| {
                let mut out = std::fs::File::from(out);
                watch::run(engine.as_mut(), &url, &opts, every, &mut out, &say)
            });
            engine.shutdown();
            paths::cleanup_temp_profile();
            if let Err(e) = r {
                say(&format!("cellsurf: {e}"));
                std::process::exit(1);
            }
            return;
        }
        let r = cs_xdiff::dump::render(engine.as_mut(), &url, &opts, &say).and_then(|d| {
            // each output is made only when asked for (PNG encoding is not free)
            let write = |out: &Option<String>, bytes: &dyn Fn() -> Vec<u8>| match out {
                Some(f) => std::fs::write(f, bytes()).map_err(|e| format!("{f}: {e}")),
                None => Ok(()),
            };
            write(&args.dump_png, &|| d.png())?;
            write(&args.dump_console, &|| d.console_text().into_bytes())?;
            write(&args.dump_boxes, &|| {
                d.boxes.clone().unwrap_or_default().into_bytes()
            })?;
            write(&args.dump_text, &|| {
                d.text.clone().unwrap_or_default().into_bytes()
            })?;
            let Some(format) = args.print else {
                return Ok(());
            };
            let out = stdout.map_err(|e| e.to_string())?;
            print::write(&mut std::fs::File::from(out), format, &d, &say)
        });
        engine.shutdown();
        paths::cleanup_temp_profile();
        if let Err(e) = r {
            say(&format!("cellsurf: {e}"));
            std::process::exit(1);
        }
        return;
    }

    // Interactive browsing. Chromium and its subprocesses write diagnostics
    // to stdout/stderr; send those to a log file so they can never draw over
    // the screen (our UI talks to /dev/tty directly).
    let real_stderr = if args.private {
        paths::redirect_nowhere()
    } else {
        paths::redirect_stdio(&paths::data_dir().join("cellsurf.log"))
    };
    let config = shell::store::Config::load();
    let mut args = args;
    if args.engine.is_none() {
        args.engine = config.get("engine").map(String::from);
    }
    if args.protocol.is_none() {
        args.protocol = config
            .get("protocol")
            .and_then(cs_term::probe::Protocol::parse);
    }
    // the command line wins over the config file
    if !args.fps_given {
        if let Some(f) = config.num::<u32>("fps") {
            args.fps = f;
        }
    }
    if args.memory_limit.is_none() {
        if let Some(m) = config.num::<usize>("memory_limit") {
            set_memory_limit(m);
        }
    }
    if config.flag("dither") == Some(false) {
        args.dither = false;
    }
    if args.low_data.is_none() && config.get("low_data") != Some("auto") {
        args.low_data = config.flag("low_data");
    }
    if config.flag("javascript") == Some(false) {
        args.no_js = true;
    }
    args.location = config.location();
    // (a private window writes nothing, lists included)
    start_blocking(&config, !args.private);
    #[allow(unused_mut)]
    let mut notice = None;
    #[cfg(feature = "cef")]
    if engine_name(&args) == "cef" {
        if let Err(e) = chromium::ready(!args.no_sandbox) {
            paths::report(&real_stderr, &format!("cellsurf: {e}"));
            // asked for by name: no substitute
            if args.engine.is_some() {
                std::process::exit(1);
            }
            args.engine = Some("native".into());
            notice = Some("no Chromium: using the native engine (quit to read why)".to_string());
        } else if webgl_refused(&args) {
            notice = Some("WebGL stays off: it can't be confined here".to_string());
        }
    }
    let session = start_session(&args);
    let waker: cs_api::Waker = Arc::new(cs_term::tty::wake);
    let engine = match make_engine(&args, waker.clone()) {
        Ok(e) => e,
        Err(e) => {
            drop(session);
            paths::report(&real_stderr, &format!("cellsurf: {e}"));
            std::process::exit(1);
        }
    };
    let search = config.get("search").unwrap_or("duckduckgo");
    let opts = shell::ShellOptions {
        start_url: args.url.as_deref().map(|u| args::fixup_url_with(u, search)),
        session_dir: (!args.temp_profile).then(paths::data_dir),
        private: args.private,
        fps: args.fps,
        zoom: args
            .zoom
            .or(config.num("zoom"))
            .map_or(1.0, shell::zoom_factor),
        scale: (args.scale != 1.0).then_some(args.scale),
        homepage: config.get("homepage").unwrap_or("start").to_string(),
        remember: !args.temp_profile,
        notice,
        passwords,
    };
    let args2 = args.clone();
    let make = Box::new(move |name: &str| {
        let mut a = args2.clone();
        a.engine = Some(name.to_string());
        make_engine(&a, waker.clone())
    });
    shell::Shell::new(session, engine, make, opts).run();
    paths::cleanup_temp_profile();
}

/// Read the ad and tracker lists, and with `fetch` download those that are
/// missing or old (see cs-block).
fn start_blocking(config: &shell::store::Config, fetch: bool) {
    let named = std::env::var("CELLSURF_BLOCK_LISTS")
        .ok()
        .or_else(|| config.get("block_lists").map(String::from));
    let lists = match &named {
        Some(l) => l.split_whitespace().map(String::from).collect(),
        None => cs_block::DEFAULT_LISTS.map(String::from).to_vec(),
    };
    let blocker = cs_block::shared();
    blocker.set_on(config.flag("block") != Some(false));
    blocker.start(paths::data_dir().join("block"), lists, fetch);
}

/// Write only where cellsurf keeps files, whatever happens to it (see
/// cs-remote's jail.rs). To be called before there are other threads. Not where
/// Chromium's sandbox takes a setuid helper, which would lose its rights.
fn confine(args: &args::Args) {
    #[cfg(target_os = "linux")]
    if !args.no_sandbox {
        #[cfg(feature = "cef")]
        if cs_cef::needs_helper() {
            return;
        }
        cs_remote::write_only_below(&paths::writable(args));
    }
    #[cfg(not(target_os = "linux"))]
    let _ = args;
}

fn start_session(args: &args::Args) -> Session {
    match Session::start(SessionOptions {
        protocol: args.protocol,
        cell_size: args.cell,
        dither: args.dither,
        low_data: args.low_data,
    }) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("cellsurf: cannot open terminal: {e}");
            std::process::exit(1);
        }
    }
}

/// The engine `--engine` names; without it, Chromium if it was installed.
fn engine_name(args: &args::Args) -> String {
    args.engine.clone().unwrap_or_else(|| {
        #[cfg(feature = "cef")]
        if chromium::installed() {
            return "cef".into();
        }
        "native".into()
    })
}

/// Create the engine selected on the command line.
fn make_engine(args: &args::Args, waker: cs_api::Waker) -> Result<Box<dyn Engine>, String> {
    let which = engine_name(args);
    match which.as_str() {
        #[cfg(feature = "cef")]
        "cef" => {
            // (the confined process that draws WebGL can't talk to a display)
            let headless = args.headless.unwrap_or_else(|| {
                args.webgl && !args.no_sandbox
                    || std::env::var_os("DISPLAY").is_none()
                        && std::env::var_os("WAYLAND_DISPLAY").is_none()
            });
            let profile = paths::cef_profile(args.profile.as_deref(), args.temp_profile)?;
            // (it names addresses)
            let log_file = if args.private {
                profile.join("cef.log")
            } else {
                paths::data_dir().join("cef.log")
            };
            let opts = cs_cef::CefOptions {
                chromium_dir: chromium::ready(!args.no_sandbox)?,
                profile_dir: profile,
                log_file,
                fps: args.fps,
                headless,
                sandbox: !args.no_sandbox,
                webgl: args.webgl && !webgl_refused(args),
                extra_switches: Vec::new(),
                download_dir: paths::download_dir(),
                user_agent: None,
                location: args.location,
            };
            Ok(Box::new(cs_cef::CefEngine::new(opts, waker)?))
        }
        "native" => {
            let engine = cs_remote::RemoteEngine::new(remote_options(args), waker)?;
            Ok(Box::new(engine))
        }
        other => Err(format!(
            "engine '{other}' is not available in this build (try 'native')"
        )),
    }
}

/// Was `--webgl` asked for where the Chromium engine can't have it? The
/// process that draws it has to be confined, which cellsurf can do on Linux
/// without a display; only `--no-sandbox` does without that.
#[cfg(feature = "cef")]
fn webgl_refused(args: &args::Args) -> bool {
    #[cfg(target_os = "linux")]
    let confined = args.headless != Some(false) && cs_remote::can_lock_up_drawing();
    #[cfg(not(target_os = "linux"))]
    let confined = false;
    args.webgl && !args.no_sandbox && !confined
}

fn native_options(args: &args::Args) -> cs_native::NativeOptions {
    // sites' localStorage, and cookies that have an expiry date (logins);
    // kept in memory only with --temp-profile
    let dir = (!args.temp_profile).then(paths::native_dir);
    cs_native::NativeOptions {
        download_dir: paths::download_dir(),
        user_agent: None,
        disable_javascript: args.no_js,
        storage_dir: dir.as_ref().map(|d| d.join("storage")),
        cookie_file: dir.map(|d| d.join("cookies")),
        location: args.location,
        file_access: args.file_access,
    }
}

/// The engine's process, confined unless the user said `--no-sandbox`.
fn remote_options(args: &args::Args) -> cs_remote::Options {
    cs_remote::Options {
        native: native_options(args),
        memory: cs_mem::limit(),
        confined: !args.no_sandbox,
    }
}
