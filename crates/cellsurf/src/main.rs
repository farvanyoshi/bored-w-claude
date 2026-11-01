//! cellsurf — a mouse-aware terminal web browser.

mod demo;
mod session;

use cs_term::probe::Protocol;
use session::{Session, SessionOptions};

fn usage() -> ! {
    eprintln!(
        "usage: cellsurf [OPTIONS] [URL]\n\n\
         --demo                     terminal self-test (gradient + mouse box)\n\
         --protocol sixel|iterm2|blocks   force a graphics protocol\n\
         --cell WxH                 force the cell size in pixels\n\
         --no-dither                disable Sixel ordered dithering\n\
         -h, --help                 this help"
    );
    std::process::exit(2)
}

fn main() {
    let mut args = std::env::args().skip(1);
    let mut demo = false;
    let mut opts = SessionOptions { protocol: None, cell_size: None, dither: true };
    while let Some(a) = args.next() {
        match a.as_str() {
            "--demo" => demo = true,
            "--protocol" => {
                opts.protocol = Some(args.next().and_then(|p| Protocol::parse(&p)).unwrap_or_else(|| usage()))
            }
            "--cell" => {
                let v = args.next().unwrap_or_else(|| usage());
                let (w, h) = v.split_once('x').unwrap_or_else(|| usage());
                opts.cell_size = Some((w.parse().unwrap_or_else(|_| usage()), h.parse().unwrap_or_else(|_| usage())));
            }
            "--no-dither" => opts.dither = false,
            "-h" | "--help" => usage(),
            _ => {}
        }
    }
    if !demo {
        eprintln!("cellsurf: browser mode arrives in the next milestone; try --demo");
        std::process::exit(1);
    }
    let session = match Session::start(opts) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("cellsurf: cannot open terminal: {e}");
            std::process::exit(1);
        }
    };
    if let Err(e) = demo::run(session) {
        eprintln!("cellsurf: {e}");
        std::process::exit(1);
    }
}
