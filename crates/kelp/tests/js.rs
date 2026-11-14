//! Runs every `tests/js/*.js` file in a fresh VM with `_harness.js`
//! loaded first. Each file is its own test; a file fails when any of its
//! `test(...)` blocks fails, it throws at top level, or an async test
//! never settles.

use std::cell::RefCell;
use std::path::Path;
use std::rc::Rc;

const HARNESS: &str = include_str!("js/_harness.js");

/// Run a file normally, then again collecting garbage every few
/// allocations to catch objects the collector can't see.
fn run(name: &str) {
    run_with(name, None);
    run_with(name, Some(97));
}

fn run_with(name: &str, gc_stress: Option<usize>) {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/js")
        .join(format!("{name}.js"));
    let src = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let mut vm = kelp::Vm::new();
    if let Some(n) = gc_stress {
        vm.heap.set_stress(n);
    }
    let out = Rc::new(RefCell::new(String::new()));
    let sink = out.clone();
    vm.host.console = Box::new(move |level, text| {
        let mut o = sink.borrow_mut();
        o.push_str(&format!("[{level}] {text}\n"));
    });
    vm.eval_script(HARNESS, "_harness.js", false)
        .unwrap_or_else(|e| panic!("harness: {}", vm.error_text(&e)));
    let file = format!("{name}.js");
    let mut failures = String::new();
    if let Err(e) = vm.eval_script(&src, &file, false) {
        failures.push_str(&format!("uncaught at top level: {}\n", vm.error_text(&e)));
    }
    vm.run_jobs();
    match vm.eval_script("__report()", "_report", true) {
        Ok(kelp::Value::Str(s)) => failures.push_str(&s.to_rust()),
        Ok(v) => failures.push_str(&format!("bad report value {}", vm.display(&v))),
        Err(e) => failures.push_str(&vm.error_text(&e)),
    }
    let count = match vm.eval_script("__results.count", "_report", true) {
        Ok(kelp::Value::Num(n)) => n as usize,
        _ => 0,
    };
    assert!(count > 0, "{file}: no tests ran");
    if !failures.trim().is_empty() {
        let mode = if gc_stress.is_some() {
            " (GC stress)"
        } else {
            ""
        };
        panic!(
            "{file}{mode}: failures:\n{failures}\n--- console output ---\n{}",
            out.borrow()
        );
    }
}

macro_rules! js_tests {
    ($($name:ident),* $(,)?) => {
        $(
            #[test]
            fn $name() {
                run(stringify!($name));
            }
        )*

        /// Every file in tests/js must be listed above.
        #[test]
        fn all_files_listed() {
            let listed = [$(stringify!($name)),*];
            let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/js");
            for e in std::fs::read_dir(dir).unwrap() {
                let n = e.unwrap().file_name().to_string_lossy().into_owned();
                if let Some(stem) = n.strip_suffix(".js") {
                    if !stem.starts_with('_') {
                        assert!(listed.contains(&stem), "tests/js/{n} is not listed in tests/js.rs");
                    }
                }
            }
        }
    };
}

js_tests!(
    basics,
    limits,
    functions,
    objects,
    classes,
    control,
    destructuring,
    iterators,
    async_await,
    builtins,
    strings_numbers,
    regexp,
    collections,
    date,
    reflect,
    async_iteration,
);

/// The deadline also stops code that has no loops. Each level here catches
/// the stack overflow below it and recurses again: a call tree far too
/// large to ever finish.
#[test]
fn deadline_stops_recursion_without_loops() {
    let mut vm = kelp::Vm::new();
    let start = std::time::Instant::now();
    vm.deadline = Some(start + std::time::Duration::from_millis(200));
    let r = vm.eval_script(
        "function f() { try { f(); } catch (e) { f(); } } f();",
        "t.js",
        false,
    );
    vm.deadline = None;
    let e = r.expect_err("the script must be stopped");
    assert!(
        vm.error_text(&e).contains("timed out"),
        "{}",
        vm.error_text(&e)
    );
    assert!(
        start.elapsed() < std::time::Duration::from_secs(5),
        "stopped after {:?}",
        start.elapsed()
    );
}
