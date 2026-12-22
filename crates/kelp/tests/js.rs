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
    intl,
    reflect,
    async_iteration,
    async_yield_star,
    tdz,
    arraybuffer,
    typedarrays,
    annexb,
    proxy,
    with_stmt,
    eval_code,
    bigint,
    completion,
    using,
    spec_edges,
    small_builtins,
    iterator_helpers,
    early_errors,
    arguments_binding,
    function_ctors,
    global_decls,
);

/// Every native that builds a string keeps to the VM's length limit
/// (lowered here, so the strings stay small): past it is a catchable
/// `RangeError: Invalid string length`, never a string over the limit or,
/// at the real limit, an allocation that aborts the process.
#[test]
fn string_builders_keep_to_the_length_limit() {
    const LIMIT: usize = 1 << 16;
    const OVER: &[&str] = &[
        "let s = 'x'; for (;;) s += s;",
        "let s = 'x'; for (;;) s = `${s}${s}`;",
        "let s = 'x'.repeat(1000); for (let i = 0; i < 8; i++) s = s.concat(s); s",
        "'x'.repeat(40000).concat('x'.repeat(40000))",
        "new Array(100).fill('x'.repeat(1000)).join('')",
        "new Array(100).join('x'.repeat(1000))",
        "let a = ['x'.repeat(1000)]; for (let i = 0; i < 8; i++) a = [a.join(''), a.join('')]; a[0]",
        "let a = ['y'.repeat(100)]; for (let i = 0; i < 12; i++) a = [a, a]; String(a)",
        "['x'.repeat(40000), 'x'.repeat(40000)].toString()",
        "['x'.repeat(40000), 'x'.repeat(40000)].toLocaleString()",
        "let o = 'y'.repeat(100); for (let i = 0; i < 12; i++) o = { a: o, b: o }; JSON.stringify(o)",
        "let o = [1]; for (let i = 0; i < 16; i++) o = [o, o]; JSON.stringify(o)",
        "JSON.stringify(['x'.repeat(40000), 'x'.repeat(40000)])",
        "JSON.stringify('\\u0001'.repeat(20000))",
        "JSON.stringify({ ['\\u0001'.repeat(20000)]: 1 })",
        "JSON.stringify(new Array(30000).fill([]), null, 10)",
        "'x'.repeat(1000).replaceAll('x', 'y'.repeat(100))",
        "'x'.repeat(1000).replace(/x/g, 'y'.repeat(100))",
        "'x'.repeat(1000).replace(/x/g, () => 'y'.repeat(100))",
        "'x'.repeat(1000).replaceAll('x', () => 'y'.repeat(100))",
        "'x'.repeat(1000).replace(/x/g, '$&'.repeat(70))",
        "encodeURIComponent('\\u0800'.repeat(10000))",
        "encodeURI('\\u0800'.repeat(10000))",
        "escape('\\u0800'.repeat(15000))",
        "String.raw({ raw: ['', '', ''] }, 'x'.repeat(40000), 'x'.repeat(40000))",
        "'x'.repeat(40000).padEnd(70000)",
        "'ab'.repeat(40000)",
    ];
    let mut failures = Vec::new();
    for code in OVER {
        let mut vm = kelp::Vm::new();
        vm.max_string_len = LIMIT;
        match vm.eval_script(code, "t.js", true) {
            Err(e) => {
                let t = vm.error_text(&e);
                if !t.contains("RangeError: Invalid string length") {
                    failures.push(format!("{code}: {t}"));
                }
            }
            Ok(kelp::Value::Str(s)) => {
                failures.push(format!("{code}: no error, a string of {} units", s.len()))
            }
            Ok(v) => failures.push(format!("{code}: no error, {}", vm.display(&v))),
        }
    }
    // what fits is built as before
    const FITS: &[(&str, &str)] = &[
        ("[1, [2, 3], null, 'a'].join('-')", "1-2,3--a"),
        ("new Array(3).join('ab')", "abab"),
        ("[, 'x', , ].join('')", "x"),
        ("[1, 'a', null].toLocaleString()", "1,a,"),
        ("'a'.concat('b', 1, null)", "ab1null"),
        (
            "JSON.stringify({ a: [1, 'b\\n'], c: { d: null } }, null, 1)",
            "{\n \"a\": [\n  1,\n  \"b\\n\"\n ],\n \"c\": {\n  \"d\": null\n }\n}",
        ),
        (
            "JSON.stringify('\\ud800\\u0001\"')",
            "\"\\ud800\\u0001\\\"\"",
        ),
        ("'x-x'.replaceAll('x', '$&$&')", "xx-xx"),
        ("'a1b2'.replace(/\\d/g, (d) => d * 2)", "a2b4"),
        ("encodeURIComponent('é ?')", "%C3%A9%20%3F"),
        ("escape('é\\u0800')", "%E9%u0800"),
        ("String.raw`a\\n${1}b`", "a\\n1b"),
    ];
    for (code, want) in FITS {
        let mut vm = kelp::Vm::new();
        vm.max_string_len = LIMIT;
        match vm.eval_script(code, "t.js", true) {
            Ok(kelp::Value::Str(s)) if s.to_rust() == *want => {}
            Ok(v) => failures.push(format!("{code}: got {}", vm.display(&v))),
            Err(e) => failures.push(format!("{code}: {}", vm.error_text(&e))),
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// Run `code` with a 200 ms deadline: it must be stopped ("Script timed
/// out") within a few seconds.
fn stopped_by_deadline(code: &str) -> Result<(), String> {
    let mut vm = kelp::Vm::new();
    let start = std::time::Instant::now();
    vm.deadline = Some(start + std::time::Duration::from_millis(200));
    let r = vm.eval_script(code, "t.js", false);
    let took = start.elapsed();
    match r {
        Err(e) if vm.error_text(&e).contains("timed out") && took.as_secs() < 5 => Ok(()),
        Err(e) => Err(format!("{code}: {} after {took:?}", vm.error_text(&e))),
        Ok(_) => Err(format!("{code}: ran to the end, {took:?}")),
    }
}

/// Natives meet the deadline too. Recursion through natives (`String()` of
/// nested arrays that share elements) and native loops over a length the
/// script chooses used to run for as long as they liked: hours, at a
/// length of 2^53 - 1, on the thread that runs the page. The lengths here
/// are small enough to end without the deadline.
#[test]
fn deadline_stops_natives() {
    const CASES: &[&str] = &[
        "let a = [1]; for (let i = 0; i < 24; i++) a = [a, a]; String(a)",
        "Array.prototype.indexOf.call({ length: 5e7 }, 1)",
        "Array.prototype.lastIndexOf.call({ length: 5e7 }, 1)",
        "Array.prototype.includes.call({ length: 5e7 }, 1)",
        "Array.prototype.join.call({ length: 5e7 }, '')",
        "Array.prototype.toLocaleString.call({ length: 5e7 })",
        "Array.prototype.fill.call({ length: 5e6 }, 1)",
        "Array.prototype.reverse.call({ length: 5e6 })",
        "Array.prototype.copyWithin.call({ length: 5e6 }, 1)",
        "Array.prototype.shift.call({ length: 5e6 })",
        "Array.prototype.unshift.call({ length: 2e7 }, 1)",
        "Array.prototype.slice.call({ length: 2e7 })",
        "Array.prototype.splice.call({ length: 2e7 }, 0, 2e7)",
        "[].concat({ length: 2e7, [Symbol.isConcatSpreadable]: true })",
        "String.raw({ raw: { length: 2e7 } })",
        "JSON.stringify(Object.assign([], { length: 3e7 }))",
        "Math.max.apply(null, { length: 3e7 })",
        "Reflect.apply(Math.max, null, { length: 3e7 })",
        "Object.assign({}, 'x'.repeat(2e7))",
        "const o = {}; for (let i = 0; i < 2e5; i++) o['k' + i] = i; for (;;) Object.assign({}, o)",
        "class R extends RegExp { exec() { return { length: 3e7, 0: 'a', index: 0 }; } } 'a'.replace(new R('a'), 'b')",
    ];
    let failures: Vec<String> = CASES
        .iter()
        .filter_map(|c| stopped_by_deadline(c).err())
        .collect();
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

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

/// The embedder's memory budget (F9): while `over_memory` says the process
/// is over, a script is given a few checks for a collection to help, then
/// stopped with "Out of memory", which `catch` can't hold back. The VM
/// works again afterwards.
#[test]
fn memory_budget_stops_scripts() {
    use std::sync::atomic::{AtomicBool, Ordering};
    static OVER: AtomicBool = AtomicBool::new(false);
    fn over() -> bool {
        OVER.load(Ordering::Relaxed)
    }
    let mut vm = kelp::Vm::new();
    vm.over_memory = Some(over);
    let v = vm.eval_script(
        "let n = 0; for (let i = 0; i < 1e5; i++) n++; n",
        "t.js",
        false,
    );
    assert!(v.is_ok(), "under the budget nothing happens");
    OVER.store(true, Ordering::Relaxed);
    let r = vm.eval_script("try { for (;;) {} } catch (e) { 'caught' }", "t.js", false);
    match r {
        Err(e) => assert!(vm.error_text(&e).contains("Out of memory")),
        Ok(v) => panic!("ran to the end: {v:?}"),
    }
    assert!(vm.terminating);
    vm.terminating = false;
    OVER.store(false, Ordering::Relaxed);
    let v = vm.eval_script("6 * 7", "t.js", true).expect("works again");
    assert_eq!(vm.inspect(&v, 0), "42");
}
