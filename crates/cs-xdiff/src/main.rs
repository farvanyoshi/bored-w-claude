//! `cs-xdiff`: record Chromium references, or check the native engine
//! against them. See the crate README.

use std::process::Command;

const USAGE: &str = "usage:
  cs-xdiff check [FILTER]                    check the native engine against the references
  cs-xdiff golden [--bless] [FILTER]         check the golden screenshots (CELLSURF_BLESS=1 or --bless re-records them)
  cs-xdiff record --cellsurf BIN [FILTER]    record references with Chromium (cellsurf built with CEF)
";

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("check") => {
            let filter = args.get(1).map(String::as_str).unwrap_or("");
            let out = cs_xdiff::suite::check(filter);
            print!("{}", out.report());
            println!(
                "\nreport and images: {}",
                cs_xdiff::suite::out_dir().display()
            );
            std::process::exit(if out.passed() { 0 } else { 1 });
        }
        Some("golden") => {
            let bless = args.iter().any(|a| a == "--bless")
                || std::env::var_os(cs_xdiff::golden::BLESS_VAR).is_some_and(|v| v == "1");
            let filter = args
                .iter()
                .skip(1)
                .find(|a| *a != "--bless")
                .map(String::as_str)
                .unwrap_or("");
            let out = cs_xdiff::golden::check(filter, bless);
            print!("{}", out.report());
            std::process::exit(if out.passed() { 0 } else { 1 });
        }
        Some("record") => {
            let (Some("--cellsurf"), Some(bin)) = (args.get(1).map(String::as_str), args.get(2))
            else {
                eprint!("{USAGE}");
                std::process::exit(2);
            };
            let filter = args.get(3).map(String::as_str).unwrap_or("");
            std::process::exit(record(bin, filter));
        }
        _ => {
            eprint!("{USAGE}");
            std::process::exit(2);
        }
    }
}

fn record(bin: &str, filter: &str) -> i32 {
    let vp = cs_xdiff::suite::VIEWPORT;
    let opts = cs_xdiff::suite::options();
    let mut failed = 0;
    for page in cs_xdiff::suite::pages(filter) {
        let p = |ext: &str| page.reference(ext).display().to_string();
        let status = Command::new(bin)
            .args(["--engine", "cef", "--temp-profile"])
            .args(["--size", &format!("{}x{}", vp.width, vp.height)])
            .args(["--scale", "1"])
            .args(["--wait", &opts.settle.as_millis().to_string()])
            .args(["--dump-png", &p("png")])
            .args(["--dump-console", &p("console")])
            .args(["--dump-boxes", &p("boxes")])
            .arg(page.url())
            .status();
        match status {
            Ok(s) if s.success() => println!("recorded {}", page.name),
            Ok(s) => {
                println!("FAILED   {} ({s})", page.name);
                failed += 1;
            }
            Err(e) => {
                eprintln!("cs-xdiff: {bin}: {e}");
                return 1;
            }
        }
    }
    (failed > 0) as i32
}
