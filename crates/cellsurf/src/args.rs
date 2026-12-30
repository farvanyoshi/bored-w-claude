//! Command-line parsing (hand-written; no dependencies).

use cs_term::probe::Protocol;

#[derive(Clone, Debug)]
pub struct Args {
    pub url: Option<String>,
    pub engine: Option<String>,
    pub protocol: Option<Protocol>,
    pub cell: Option<(u32, u32)>,
    pub dither: bool,
    /// `--low-data` or `--no-low-data`; else low data over SSH.
    pub low_data: Option<bool>,
    pub fps: u32,
    /// `--fps` was given (it then wins over the config file's `fps`).
    pub fps_given: bool,
    pub zoom: Option<f32>,
    /// `--memory-limit` in MiB (0 = no limit).
    pub memory_limit: Option<usize>,
    pub demo: bool,
    pub dump_png: Option<String>,
    pub dump_console: Option<String>,
    pub dump_boxes: Option<String>,
    pub dump_text: Option<String>,
    pub dump_layout: Option<String>,
    /// `--print`: write the page to stdout.
    pub print: Option<Format>,
    /// `--reader`: with `--print` or `--watch`, only the page's article.
    pub reader: bool,
    /// `--watch`: minutes between two looks at the page (`--every`).
    pub watch: Option<u64>,
    pub size: (u32, u32),
    pub scale: f32,
    pub wait_ms: u64,
    pub temp_profile: bool,
    /// `--private`: nothing is read from or left on the disk about what was
    /// browsed.
    pub private: bool,
    pub profile: Option<String>,
    pub headless: Option<bool>,
    pub verbose: bool,
    pub no_js: bool,
    #[cfg(feature = "cef")]
    pub install_chromium: bool,
    pub no_sandbox: bool,
    /// `--webgl`: WebGL in the Chromium engine.
    #[cfg(feature = "cef")]
    pub webgl: bool,
    /// From the config file.
    pub location: Option<(f64, f64)>,
    pub file_access: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Format {
    Text,
    Markdown,
    Json,
}

pub const USAGE: &str = "\
cellsurf — a mouse-aware terminal web browser

usage: cellsurf [OPTIONS] [URL]

  --engine cef|native        page engine (default: cef if installed, else native)
  --protocol kitty|sixel|iterm2|blocks
                             force the graphics protocol (default: detect;
                             Kitty is preferred when the terminal supports it)
  --cell WxH                 force the terminal cell size in pixels
  --no-dither                disable Sixel ordered dithering
  --low-data, --no-low-data  send less, and no faster than the link takes it
                             (default: on over SSH)
  --fps N                    maximum frames per second (default 30)
  --zoom F                   initial page zoom, 0.25 to 5 or 25 to 500 (%)
  --memory-limit MIB         native engine: heap a page may grow the browser to
                             before it is stopped (default 1024, 0 = none)
                             (default 1.0)
  --profile DIR              Chromium profile directory
  --temp-profile             throw-away profile (deleted on exit)
  --private                  private browsing: a throw-away profile, no
                             history, no saved tabs, no log
  --no-js                    don't run page JavaScript (native engine)
  --install-chromium         download the Chromium engine and exit (nothing else
                             downloads it)
  --no-sandbox               run unconfined (only for pages you trust)
  --webgl                    WebGL in the Chromium engine (Linux; its drawing
                             process is then held less tightly; the native
                             engine always has WebGL)
  --file-access              let pages opened from disk read the files next to them
                             (native engine; for developing one)
  --print text|md|json       write the page to stdout and exit, for scripts
  --watch                    wait until the page changes, print what did, exit
  --every MIN                with --watch: minutes between looks (default 10)
  --reader                   with --print, --watch: only the page's article
  --headless / --no-headless force/forbid Chromium's headless display mode
  --dump-png FILE            render URL headlessly to a PNG and exit
  --dump-console FILE        also (or only) write its console messages, one per line
  --dump-boxes FILE          also (or only) write its element boxes (cs-xdiff's probe)
  --dump-text FILE           also (or only) write its title, visible link count
                             and visible text
  --dump-layout FILE         write the native engine's fragment tree for URL
  --size WxH                 viewport for --dump-png, --print (default 1280x800)
  --scale F                  device pixel ratio for --dump-png, --print (default 1)
  --wait MS                  extra settle time for --dump-png, --print (default 500)
  --demo                     terminal self-test (no web engine)
  -v, --verbose              print page console messages (dump mode)
  -h, --help                 show this help
  --version                  show the version
";

fn pair(v: &str) -> Option<(u32, u32)> {
    let (a, b) = v.split_once('x')?;
    Some((a.parse().ok()?, b.parse().ok()?))
}

pub fn parse(argv: impl Iterator<Item = String>) -> Result<Args, String> {
    let mut a = Args {
        url: None,
        engine: None,
        protocol: None,
        cell: None,
        dither: true,
        low_data: None,
        fps: 30,
        fps_given: false,
        zoom: None,
        memory_limit: None,
        demo: false,
        dump_png: None,
        dump_console: None,
        dump_boxes: None,
        dump_text: None,
        dump_layout: None,
        print: None,
        reader: false,
        watch: None,
        size: (1280, 800),
        scale: 1.0,
        wait_ms: 500,
        temp_profile: false,
        private: false,
        profile: None,
        headless: None,
        verbose: false,
        no_js: false,
        #[cfg(feature = "cef")]
        install_chromium: false,
        no_sandbox: false,
        #[cfg(feature = "cef")]
        webgl: false,
        location: None,
        file_access: false,
    };
    let (mut watch, mut every) = (false, None);
    let mut it = argv.peekable();
    while let Some(arg) = it.next() {
        let mut val = |name: &str| it.next().ok_or_else(|| format!("{name} needs a value"));
        match arg.as_str() {
            "--engine" => a.engine = Some(val("--engine")?),
            "--protocol" => {
                let v = val("--protocol")?;
                a.protocol =
                    Some(Protocol::parse(&v).ok_or_else(|| format!("unknown protocol {v}"))?)
            }
            "--cell" => a.cell = Some(pair(&val("--cell")?).ok_or("--cell expects WxH")?),
            "--no-dither" => a.dither = false,
            "--low-data" => a.low_data = Some(true),
            "--no-low-data" => a.low_data = Some(false),
            "--fps" => {
                a.fps = val("--fps")?
                    .parse()
                    .map_err(|_| "--fps expects a number")?;
                a.fps_given = true;
            }
            "--zoom" => {
                a.zoom = Some(
                    val("--zoom")?
                        .parse()
                        .map_err(|_| "--zoom expects a number")?,
                )
            }
            "--memory-limit" => {
                a.memory_limit = Some(
                    val("--memory-limit")?
                        .parse()
                        .map_err(|_| "--memory-limit expects a number of MiB")?,
                )
            }
            "--demo" => a.demo = true,
            "--dump-png" => a.dump_png = Some(val("--dump-png")?),
            "--dump-console" => a.dump_console = Some(val("--dump-console")?),
            "--dump-boxes" => a.dump_boxes = Some(val("--dump-boxes")?),
            "--dump-text" => a.dump_text = Some(val("--dump-text")?),
            "--dump-layout" => a.dump_layout = Some(val("--dump-layout")?),
            "--print" => {
                a.print = Some(match val("--print")?.as_str() {
                    "text" => Format::Text,
                    "md" | "markdown" => Format::Markdown,
                    "json" => Format::Json,
                    v => return Err(format!("--print expects text, md or json, not {v}")),
                })
            }
            "--reader" => a.reader = true,
            "--watch" => watch = true,
            "--every" => {
                every = Some(
                    val("--every")?
                        .parse::<u64>()
                        .map_err(|_| "--every expects a number of minutes")?,
                )
            }
            "--size" => a.size = pair(&val("--size")?).ok_or("--size expects WxH")?,
            "--scale" => {
                a.scale = val("--scale")?
                    .parse()
                    .map_err(|_| "--scale expects a number")?
            }
            "--wait" => {
                a.wait_ms = val("--wait")?
                    .parse()
                    .map_err(|_| "--wait expects milliseconds")?
            }
            "--temp-profile" => a.temp_profile = true,
            "--private" => (a.private, a.temp_profile) = (true, true),
            #[cfg(feature = "cef")]
            "--install-chromium" => a.install_chromium = true,
            "--no-js" => a.no_js = true,
            "--no-sandbox" => a.no_sandbox = true,
            #[cfg(feature = "cef")]
            "--webgl" => a.webgl = true,
            "--file-access" => a.file_access = true,
            "--profile" => a.profile = Some(val("--profile")?),
            "--headless" => a.headless = Some(true),
            "--no-headless" => a.headless = Some(false),
            "-v" | "--verbose" => a.verbose = true,
            "-h" | "--help" => return Err(String::new()),
            "--version" => {
                println!("cellsurf {}", env!("CARGO_PKG_VERSION"));
                std::process::exit(0);
            }
            s if s.starts_with('-') => return Err(format!("unknown option {s}")),
            s => a.url = Some(s.to_string()),
        }
    }
    if every.is_some() && !watch {
        return Err("--every goes with --watch".into());
    }
    if watch {
        if a.url.is_none() || a.print.is_some() {
            return Err("--watch needs a URL, and no --print".into());
        }
        let every = every.unwrap_or(crate::watch::USUAL_MINUTES);
        a.watch = Some(every.max(crate::watch::MIN_MINUTES));
        // (the page is read as for --print text)
        a.print = Some(Format::Text);
    }
    if a.print.is_some() && a.url.is_none() {
        return Err("--print needs a URL".into());
    }
    if a.reader && a.print.is_none() {
        return Err("--reader goes with --print or --watch (in the browser, press gr)".into());
    }
    Ok(a)
}

/// The address a search for `%s` goes to: of the engine `search` names, or
/// `search` itself if it is such an address.
pub fn search_template(search: &str) -> Option<&str> {
    Some(match search {
        "duckduckgo" => "https://duckduckgo.com/html/?q=%s",
        "google" => "https://www.google.com/search?q=%s",
        "bing" => "https://www.bing.com/search?q=%s",
        "brave" => "https://search.brave.com/search?q=%s",
        "startpage" => "https://www.startpage.com/do/dsearch?query=%s",
        own => {
            let web = own.starts_with("https://") || own.starts_with("http://");
            return (web && own.contains("%s")).then_some(own);
        }
    })
}

/// [`fixup_url_with`] and the default search engine.
pub fn fixup_url(input: &str) -> String {
    fixup_url_with(input, "duckduckgo")
}

/// Turn what the user typed into a URL: keep explicit schemes, add
/// https:// to things that look like hosts, search everything else with
/// `search` (see [`search_template`]).
pub fn fixup_url_with(input: &str, search: &str) -> String {
    let s = input.trim();
    if s.is_empty() {
        return "about:blank".into();
    }
    let lower = s.to_ascii_lowercase();
    for scheme in [
        "http://",
        "https://",
        "file://",
        "about:",
        "data:",
        "chrome:",
        "view-source:",
        "javascript:",
    ] {
        if lower.starts_with(scheme) {
            return s.to_string();
        }
    }
    if s.starts_with('/') || s.starts_with("./") || s.starts_with("~/") {
        let path = if let Some(rest) = s.strip_prefix("~/") {
            format!("{}/{rest}", crate::paths::home().display())
        } else if s.starts_with("./") {
            std::env::current_dir()
                .map(|d| d.join(&s[2..]).to_string_lossy().into_owned())
                .unwrap_or(s.into())
        } else {
            s.to_string()
        };
        return format!("file://{path}");
    }
    let looks_like_host = !s.contains(' ')
        && (s.contains('.') || s.starts_with("localhost") || s.contains(':'))
        && !s.ends_with('.');
    if looks_like_host {
        let local = s.starts_with("localhost") || s.starts_with("127.") || s.starts_with("[::1]");
        return format!("{}://{s}", if local { "http" } else { "https" });
    }
    let mut q = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                q.push(b as char)
            }
            b' ' => q.push('+'),
            _ => q.push_str(&format!("%{b:02X}")),
        }
    }
    let template = search_template(search).or_else(|| search_template("duckduckgo"));
    template.unwrap_or_default().replace("%s", &q)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn fixups() {
        assert_eq!(fixup_url("example.com"), "https://example.com");
        assert_eq!(fixup_url("localhost:8000/x"), "http://localhost:8000/x");
        assert_eq!(fixup_url("http://a.b"), "http://a.b");
        assert_eq!(
            fixup_url("rust lang"),
            "https://duckduckgo.com/html/?q=rust+lang"
        );
        assert_eq!(fixup_url("/tmp/a.html"), "file:///tmp/a.html");
        assert_eq!(
            fixup_url_with("a b&c", "brave"),
            "https://search.brave.com/search?q=a+b%26c"
        );
        assert_eq!(
            fixup_url_with("cats", "https://s.example/?find=%s&x=1"),
            "https://s.example/?find=cats&x=1"
        );
        // a setting nothing can be made of
        assert_eq!(fixup_url_with("cats", "file:///%s"), fixup_url("cats"));
    }
}
