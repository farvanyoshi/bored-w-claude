//! Packs the JavaScript of `src/js` into the program: without indentation
//! and comment lines (line numbers stay), and compressed.

use std::path::Path;

/// One function expression, and what else is compiled together with it: one
/// function declaration a file.
const DOM: &[&str] = &[
    "dom",
    "net",
    "canvas",
    "webgl",
    "media",
    "media-source",
    "record",
    "streams",
    "crypto",
    "idb",
    "frames",
    "asking",
    "range",
    "messaging",
    "websocket",
    "eventsource",
    "worker",
    "shadow",
];

fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    // Wrapped together, dom.js can call the others and nothing becomes a
    // global of the page. The start shares dom.js's first line (a comment),
    // so its line numbers stay exact; the others' follow after its last.
    pack("dom", "const dom = ", DOM, "dom");
    pack("edit", "", &["edit"], "installEdit");
    pack("animate", "", &["animate"], "installAnimations");
}

/// Write `$OUT_DIR/{name}.js.z`: a program whose value is `result`.
fn pack(name: &str, start: &str, files: &[&str], result: &str) {
    let mut js = format!("(function () {{ {start}");
    for file in files {
        let path = format!("src/js/{file}.js");
        println!("cargo::rerun-if-changed={path}");
        let text = std::fs::read_to_string(&path).expect("read the script");
        js += &lean(&text);
        js.push('\n');
    }
    js += &format!("return {result}; }})()");
    let out = std::env::var_os("OUT_DIR").expect("cargo sets OUT_DIR");
    let packed = cs_codec::zlib::compress(js.as_bytes(), 9);
    std::fs::write(Path::new(&out).join(format!("{name}.js.z")), packed).expect("write");
}

/// `js` without indentation and comment lines. (So it must not have a string
/// of several lines.)
fn lean(js: &str) -> String {
    let lines = js.split('\n').map(|l| l.trim_start_matches([' ', '\t']));
    let lines: Vec<&str> = lines
        .map(|l| if l.starts_with("//") { "" } else { l })
        .collect();
    lines.join("\n")
}
