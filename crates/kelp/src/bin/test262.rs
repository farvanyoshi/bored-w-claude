//! `test262`: runs the official ECMAScript conformance suite (tc39/test262)
//! against kelp and reports pass rates per directory.
//!
//! ```text
//! test262 [--root DIR] [--jobs N] [--timeout SECS] [--json FILE]
//!         [--summary FILE.md] [--baseline FILE.tsv] [--write-baseline FILE.tsv]
//!         [-v] [FILTER…]
//! ```
//!
//! `--root` (or `$KELP_TEST262`) is a test262 checkout; FILTERs are path
//! substrings (`built-ins/Array`, `language/expressions/class`). With `-v`
//! each matching test runs in-process and prints its errors and output.
//!
//! The supervisor hands one test at a time to `--jobs` worker processes
//! (this binary with `--worker`), so a stack overflow or an allocation
//! failure only costs that test: the worker is respawned and the test is
//! reported as a crash. Inside a worker each test runs on a large-stack
//! thread under `catch_unwind` with a VM deadline; the supervisor also
//! enforces a wall-clock limit.
//!
//! Per the suite's INTERPRETING.md: tests run in sloppy and strict mode
//! (prefix `"use strict";\n`) unless flagged `onlyStrict`/`noStrict`/`raw`;
//! `assert.js` and `sta.js` (plus `doneprintHandle.js` for `async` tests and
//! the `includes`) are evaluated first; `negative` tests must fail in the
//! given phase with the given error type. Module tests and features kelp
//! doesn't implement are skipped and reported separately.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, ExitCode, Stdio};
use std::rc::Rc;
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use kelp::bytecode::Code;
use kelp::{Call, JsResult, Value, Vm};

/// Directories of the suite that are run (no Intl, no staging).
/// `test/harness` checks the harness helpers themselves.
const SUITE_DIRS: [&str; 4] = [
    "test/harness",
    "test/built-ins",
    "test/language",
    "test/annexB",
];

/// Feature tags kelp doesn't implement: tests needing them are skipped.
/// (Checked against the checkout's `features.txt`; any `Intl…` tag is
/// skipped too.)
const UNSUPPORTED_FEATURES: &[&str] = &[
    // binary data
    "immutable-arraybuffer",
    "SharedArrayBuffer",
    "Atomics",
    "Atomics.pause",
    "Atomics.waitAsync",
    // other unimplemented builtins and syntax
    "Temporal",
    "ShadowRealm",
    "decorators",
    "iterator-chunking",
    "iterator-includes",
    "Iterator.prototype.join",
    "joint-iteration",
    "json-parse-with-source",
    "await-dictionary",
    "error-stack-accessor",
    "regexp-duplicate-named-groups",
    "caller",
    "tail-call-optimization",
    "canonical-tz",
    // modules
    "source-phase-imports",
    "source-phase-imports-module-source",
    "import-defer",
    "export-defer",
    "import-text",
    "import-bytes",
    // host hooks we don't provide
    "cross-realm",
    "IsHTMLDDA",
];

// ------------------------------------------------------------ metadata

/// The frontmatter fields the runner needs.
#[derive(Clone, Debug, Default, PartialEq)]
struct Meta {
    includes: Vec<String>,
    flags: Vec<String>,
    features: Vec<String>,
    /// (phase, type)
    negative: Option<(String, String)>,
}

impl Meta {
    fn flag(&self, f: &str) -> bool {
        self.flags.iter().any(|x| x == f)
    }
}

fn unquote(s: &str) -> String {
    s.trim().trim_matches(|c| c == '"' || c == '\'').to_string()
}

/// Parse the YAML subset of test262 frontmatter (`/*--- … ---*/`): flow
/// lists (`[a, b]`, possibly over several lines), block lists (`- a`),
/// the `negative` map, and multi-line scalars (skipped).
fn parse_meta(src: &str) -> Meta {
    let mut meta = Meta::default();
    let Some(start) = src.find("/*---") else {
        return meta;
    };
    let Some(len) = src[start..].find("---*/") else {
        return meta;
    };
    let yaml = &src[start + 5..start + len].replace('\r', "\n");
    let lines: Vec<&str> = yaml.lines().collect();
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        i += 1;
        if line.trim().is_empty() || line.starts_with([' ', '\t']) {
            continue;
        }
        let Some((key, rest)) = line.split_once(':') else {
            continue;
        };
        let key = key.trim();
        let mut rest = rest.trim().to_string();
        let list = |rest: &mut String, i: &mut usize| -> Vec<String> {
            if rest.starts_with('[') {
                while !rest.contains(']') && *i < lines.len() {
                    rest.push(' ');
                    rest.push_str(lines[*i].trim());
                    *i += 1;
                }
                let inner = rest.trim_start_matches('[').split(']').next().unwrap_or("");
                return inner
                    .split(',')
                    .map(unquote)
                    .filter(|s| !s.is_empty())
                    .collect();
            }
            if rest.is_empty() {
                let mut out = Vec::new();
                while *i < lines.len() {
                    let t = lines[*i].trim();
                    if let Some(item) = t.strip_prefix("- ").or_else(|| t.strip_prefix('-')) {
                        out.push(unquote(item));
                        *i += 1;
                    } else if t.is_empty() {
                        *i += 1;
                    } else {
                        break;
                    }
                }
                return out;
            }
            vec![unquote(rest)]
        };
        match key {
            "includes" => meta.includes = list(&mut rest, &mut i),
            "flags" => meta.flags = list(&mut rest, &mut i),
            "features" => meta.features = list(&mut rest, &mut i),
            "negative" => {
                let (mut phase, mut ty) = (String::new(), String::new());
                while i < lines.len()
                    && (lines[i].starts_with([' ', '\t']) || lines[i].trim().is_empty())
                {
                    if let Some((k, v)) = lines[i].trim().split_once(':') {
                        match k.trim() {
                            "phase" => phase = unquote(v),
                            "type" => ty = unquote(v),
                            _ => {}
                        }
                    }
                    i += 1;
                }
                meta.negative = Some((phase, ty));
            }
            _ => {}
        }
    }
    meta
}

/// Why a test is not run, if it isn't.
fn skip_reason(meta: &Meta) -> Option<String> {
    if meta.flag("CanBlockIsTrue") {
        return Some("CanBlockIsTrue".into());
    }
    for f in &meta.features {
        if f.starts_with("Intl") || UNSUPPORTED_FEATURES.contains(&f.as_str()) {
            return Some(format!("feature {f}"));
        }
    }
    None
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    Sloppy,
    Strict,
    Raw,
    Module,
}

impl Mode {
    fn name(self) -> &'static str {
        match self {
            Mode::Sloppy => "sloppy",
            Mode::Strict => "strict",
            Mode::Raw => "raw",
            Mode::Module => "module",
        }
    }
}

fn modes(meta: &Meta) -> Vec<Mode> {
    if meta.flag("module") {
        vec![Mode::Module]
    } else if meta.flag("raw") {
        vec![Mode::Raw]
    } else if meta.flag("onlyStrict") {
        vec![Mode::Strict]
    } else if meta.flag("noStrict") {
        vec![Mode::Sloppy]
    } else {
        vec![Mode::Sloppy, Mode::Strict]
    }
}

// ------------------------------------------------------------ running

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum Status {
    Pass,
    Fail,
    Skip,
    Timeout,
    Crash,
}

impl Status {
    fn name(self) -> &'static str {
        match self {
            Status::Pass => "pass",
            Status::Fail => "fail",
            Status::Skip => "skip",
            Status::Timeout => "timeout",
            Status::Crash => "crash",
        }
    }
    fn parse(s: &str) -> Status {
        match s {
            "pass" => Status::Pass,
            "fail" => Status::Fail,
            "skip" => Status::Skip,
            "timeout" => Status::Timeout,
            _ => Status::Crash,
        }
    }
}

#[derive(Clone, Debug)]
struct Outcome {
    status: Status,
    message: String,
}

impl Outcome {
    fn pass() -> Outcome {
        Outcome {
            status: Status::Pass,
            message: String::new(),
        }
    }
    fn fail(m: impl Into<String>) -> Outcome {
        Outcome {
            status: Status::Fail,
            message: m.into(),
        }
    }
}

thread_local! {
    /// Compiled harness files, shared by every VM on this thread.
    static HARNESS: RefCell<HashMap<PathBuf, Result<Rc<Code>, String>>> = RefCell::new(HashMap::new());
}

fn compile(src: &str, file: &str) -> Result<Rc<Code>, String> {
    let prog = kelp::parser::parse(src)
        .map_err(|e| format!("SyntaxError: {} ({file}:{}:{})", e.msg, e.line, e.col))?;
    kelp::compiler::compile_program(&prog, file, false)
        .map_err(|e| format!("SyntaxError: {} ({file}:{})", e.msg, e.line))
}

fn harness_code(root: &Path, name: &str) -> Result<Rc<Code>, String> {
    let path = root.join("harness").join(name);
    HARNESS.with(|h| {
        h.borrow_mut()
            .entry(path.clone())
            .or_insert_with(|| {
                let src = std::fs::read_to_string(&path)
                    .map_err(|e| format!("{}: {e}", path.display()))?;
                compile(&src, name)
            })
            .clone()
    })
}

fn t262_eval_script(vm: &mut Vm, c: &Call) -> JsResult {
    let src = vm.to_string(&c.arg(0))?.to_rust();
    vm.eval_script(&src, "evalScript", true)
}

fn t262_gc(vm: &mut Vm, _c: &Call) -> JsResult {
    // collect at the next safepoint (a collection inside a native call
    // could miss values the interpreter holds in Rust locals)
    vm.heap.since_gc = vm.heap.threshold;
    Ok(Value::Undefined)
}

fn t262_detach(vm: &mut Vm, c: &Call) -> JsResult {
    if !vm.detach_array_buffer(&c.arg(0)) {
        return vm.type_error("detachArrayBuffer: not an ArrayBuffer");
    }
    Ok(Value::Null)
}

/// The `$262` host object (the parts kelp can provide).
fn install_262(vm: &mut Vm) {
    let o = vm.new_object();
    let g = vm.global;
    vm.hidden(o, "global", Value::Obj(g));
    vm.method(o, "evalScript", 1, t262_eval_script);
    vm.method(o, "gc", 0, t262_gc);
    vm.method(o, "detachArrayBuffer", 1, t262_detach);
    vm.hidden(g, "$262", Value::Obj(o));
}

/// `constructor.name` of a thrown value (e.g. "TypeError").
fn error_name(vm: &mut Vm, e: &Value) -> String {
    if let Value::Obj(_) = e {
        if let Ok(ctor) = vm.get_str(e, "constructor") {
            if let Ok(Value::Str(n)) = vm.get_str(&ctor, "name") {
                return n.to_rust();
            }
        }
    }
    String::new()
}

fn first_line(s: &str) -> String {
    s.lines().next().unwrap_or("").to_string()
}

/// Run one test file in one mode in a fresh VM.
fn run_one(
    root: &Path,
    rel: &str,
    src: &str,
    meta: &Meta,
    mode: Mode,
    timeout: Duration,
) -> Outcome {
    let mut vm = Vm::new();
    let out = Rc::new(RefCell::new(String::new()));
    let sink = out.clone();
    vm.host.console = Box::new(move |_level, text| {
        let mut o = sink.borrow_mut();
        if o.len() < 1 << 16 {
            o.push_str(text);
            o.push('\n');
        }
    });
    vm.deadline = Some(Instant::now() + timeout);
    // modules and import(): files relative to the importing file
    let base = root.to_path_buf();
    let mut files = kelp::module::file_loader();
    vm.host.load_module = Some(Box::new(move |spec: &str, referrer: &str| {
        let r = if std::path::Path::new(referrer).is_absolute() {
            referrer.to_string()
        } else {
            base.join(referrer).to_string_lossy().into_owned()
        };
        files(spec, &r)
    }));
    let is_async = meta.flag("async");
    if mode != Mode::Raw {
        install_262(&mut vm);
        let mut files: Vec<&str> = vec!["assert.js", "sta.js"];
        if is_async {
            files.push("doneprintHandle.js");
        }
        files.extend(meta.includes.iter().map(String::as_str));
        for f in files {
            let code = match harness_code(root, f) {
                Ok(c) => c,
                Err(e) => return Outcome::fail(format!("harness {f}: {e}")),
            };
            if let Err(e) = vm.run_code(code) {
                if vm.terminating {
                    return Outcome {
                        status: Status::Timeout,
                        message: format!("harness {f}"),
                    };
                }
                let t = vm.error_text(&e);
                return Outcome::fail(format!("harness {f}: {}", first_line(&t)));
            }
        }
    }
    let neg = meta
        .negative
        .as_ref()
        .map(|(p, t)| (p.as_str(), t.as_str()));
    if mode == Mode::Module {
        let path = std::fs::canonicalize(root.join(rel))
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|_| rel.to_string());
        let id = match vm.module_compile(src, &path) {
            Ok(id) => id,
            Err(e) => {
                let name = error_name(&mut vm, &e);
                let text = first_line(&vm.error_text(&e));
                return match neg {
                    Some(("parse", ty)) if name == ty => Outcome::pass(),
                    _ => Outcome::fail(format!("unexpected {text}")),
                };
            }
        };
        let linked = vm
            .load_module_graph(&path, "")
            .and_then(|_| vm.module_link(id));
        if let Err(e) = linked {
            let name = error_name(&mut vm, &e);
            let text = first_line(&vm.error_text(&e));
            return match neg {
                Some(("resolution", ty)) if name == ty => Outcome::pass(),
                _ => Outcome::fail(format!("unexpected {text}")),
            };
        }
        if let Some((phase @ ("parse" | "resolution"), ty)) = neg {
            return Outcome::fail(format!(
                "expected {ty} in the {phase} phase, but the module linked"
            ));
        }
        let result = vm.module_evaluate(id, Value::Undefined);
        return finish_run(&mut vm, result, neg, is_async, &out, true);
    }
    let source = if mode == Mode::Strict {
        format!("\"use strict\";\n{src}")
    } else {
        src.to_string()
    };
    let code = match compile(&source, rel) {
        Ok(c) => c,
        Err(msg) => {
            return match neg {
                Some(("parse", "SyntaxError")) => Outcome::pass(),
                Some(("parse", ty)) => Outcome::fail(format!("expected early {ty}, got {msg}")),
                _ => Outcome::fail(format!("unexpected {msg}")),
            };
        }
    };
    if let Some((phase @ ("parse" | "resolution"), ty)) = neg {
        return Outcome::fail(format!(
            "expected {ty} in the {phase} phase, but the test compiled"
        ));
    }
    let result = vm.run_code(code);
    finish_run(&mut vm, result, neg, is_async, &out, false)
}

/// After the test's code ran: negative runtime expectations, promise
/// jobs, the async `$DONE` protocol, and (for modules) the evaluation
/// promise.
fn finish_run(
    vm: &mut Vm,
    result: JsResult,
    neg: Option<(&str, &str)>,
    is_async: bool,
    out: &Rc<RefCell<String>>,
    module: bool,
) -> Outcome {
    if vm.terminating {
        return Outcome {
            status: Status::Timeout,
            message: "deadline".into(),
        };
    }
    let result = match result {
        Ok(Value::Obj(p)) if module => {
            vm.run_jobs();
            if vm.terminating {
                return Outcome {
                    status: Status::Timeout,
                    message: "deadline (jobs)".into(),
                };
            }
            match vm.promise_result(p) {
                Some(Err(e)) => {
                    vm.unhandled.retain(|&u| u != p);
                    Err(e)
                }
                Some(Ok(v)) => Ok(v),
                None if is_async => Ok(Value::Undefined),
                None => return Outcome::fail("module evaluation never finished"),
            }
        }
        r => r,
    };
    match result {
        Err(e) => {
            let name = error_name(vm, &e);
            let text = first_line(&vm.error_text(&e));
            match neg {
                Some((_, ty)) if name == ty => Outcome::pass(),
                Some((_, ty)) => Outcome::fail(format!("expected {ty}, got {text}")),
                None => Outcome::fail(text),
            }
        }
        Ok(_) => {
            if let Some((_, ty)) = neg {
                return Outcome::fail(format!("expected {ty} to be thrown"));
            }
            vm.run_jobs();
            if vm.terminating {
                return Outcome {
                    status: Status::Timeout,
                    message: "deadline (jobs)".into(),
                };
            }
            if !is_async {
                return Outcome::pass();
            }
            let printed = out.borrow();
            if printed.lines().any(|l| l == "Test262:AsyncTestComplete") {
                Outcome::pass()
            } else if let Some(l) = printed
                .lines()
                .find(|l| l.starts_with("Test262:AsyncTestFailure:"))
            {
                Outcome::fail(
                    l.trim_start_matches("Test262:AsyncTestFailure:")
                        .to_string(),
                )
            } else {
                Outcome::fail(format!(
                    "async test did not call $DONE{}",
                    printed
                        .lines()
                        .next()
                        .map(|l| format!(" ({l})"))
                        .unwrap_or_default()
                ))
            }
        }
    }
}

/// Run every mode of a test file; panics become crash outcomes.
fn run_file(root: &Path, rel: &str, timeout: Duration) -> Vec<(Mode, Outcome)> {
    let path = root.join(rel);
    let src = match std::fs::read_to_string(&path) {
        Ok(s) => s,
        Err(e) => return vec![(Mode::Sloppy, Outcome::fail(format!("read: {e}")))],
    };
    let meta = parse_meta(&src);
    // `intl402` runs only from a list, which says what kelp's `Intl` can do.
    let intl = rel.starts_with("test/intl402/");
    if let Some(r) = skip_reason(&meta).filter(|r| !(intl && r.starts_with("feature Intl"))) {
        return vec![(
            Mode::Sloppy,
            Outcome {
                status: Status::Skip,
                message: r,
            },
        )];
    }
    modes(&meta)
        .into_iter()
        .map(|m| {
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                run_one(root, rel, &src, &meta, m, timeout)
            }));
            let o = r.unwrap_or_else(|_| {
                let msg = LAST_PANIC
                    .with(|p| p.borrow_mut().take())
                    .unwrap_or_else(|| "panic".into());
                Outcome {
                    status: Status::Crash,
                    message: format!("panic: {msg}"),
                }
            });
            (m, o)
        })
        .collect()
}

thread_local! {
    static LAST_PANIC: RefCell<Option<String>> = const { RefCell::new(None) };
}

fn quiet_panics() {
    std::panic::set_hook(Box::new(|info| {
        let msg = match (
            info.payload().downcast_ref::<&str>(),
            info.payload().downcast_ref::<String>(),
        ) {
            (Some(s), _) => s.to_string(),
            (_, Some(s)) => s.clone(),
            _ => "panic".into(),
        };
        let loc = info
            .location()
            .map(|l| format!(" at {}:{}", l.file(), l.line()))
            .unwrap_or_default();
        LAST_PANIC.with(|p| *p.borrow_mut() = Some(format!("{msg}{loc}")));
    }));
}

fn clean(s: &str) -> String {
    let s: String = s
        .chars()
        .map(|c| {
            if c == '\t' || c == '\n' || c == '\r' {
                ' '
            } else {
                c
            }
        })
        .collect();
    if s.chars().count() > 300 {
        s.chars().take(300).collect::<String>() + "…"
    } else {
        s
    }
}

/// `--worker`: read test paths from stdin, write one `R` line per mode and
/// an `E` line per test.
fn worker(root: PathBuf, timeout: Duration) {
    quiet_panics();
    let t = std::thread::Builder::new()
        .stack_size(256 << 20)
        .spawn(move || {
            kelp::stack::set_limit(192 << 20);
            let stdin = std::io::stdin();
            let mut stdout = std::io::stdout().lock();
            for line in stdin.lock().lines() {
                let Ok(rel) = line else { break };
                for (m, o) in run_file(&root, &rel, timeout) {
                    let _ = writeln!(
                        stdout,
                        "R\t{rel}\t{}\t{}\t{}",
                        m.name(),
                        o.status.name(),
                        clean(&o.message)
                    );
                }
                let _ = writeln!(stdout, "E\t{rel}");
                let _ = stdout.flush();
            }
        })
        .expect("spawn worker thread");
    let _ = t.join();
}

// ------------------------------------------------------------ supervisor

#[derive(Clone, Debug)]
struct Record {
    rel: String,
    mode: String,
    status: Status,
    message: String,
}

struct WorkerProc {
    child: Child,
    stdin: ChildStdin,
    lines: mpsc::Receiver<String>,
}

fn spawn_worker(exe: &Path, root: &Path, timeout: Duration) -> std::io::Result<WorkerProc> {
    // cap memory so a runaway test aborts its worker instead of the machine
    let mut child = Command::new("sh")
        .arg("-c")
        .arg("ulimit -v 4194304 2>/dev/null; exec \"$0\" --worker --root \"$1\" --timeout \"$2\"")
        .arg(exe)
        .arg(root)
        .arg(timeout.as_secs_f64().to_string())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let stdin = child.stdin.take().expect("worker stdin");
    let stdout = child.stdout.take().expect("worker stdout");
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            match line {
                Ok(l) => {
                    if tx.send(l).is_err() {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
    });
    Ok(WorkerProc {
        child,
        stdin,
        lines: rx,
    })
}

/// Drive one worker process over the shared queue.
fn manage(
    exe: PathBuf,
    root: PathBuf,
    timeout: Duration,
    queue: Arc<Mutex<VecDeque<String>>>,
    results: mpsc::Sender<Vec<Record>>,
) {
    let limit = timeout * 2 + Duration::from_secs(10);
    let mut w: Option<WorkerProc> = None;
    loop {
        let Some(rel) = queue.lock().unwrap().pop_front() else {
            break;
        };
        if w.is_none() {
            w = spawn_worker(&exe, &root, timeout).ok();
        }
        let Some(proc_) = w.as_mut() else {
            let _ = results.send(vec![Record {
                rel,
                mode: "-".into(),
                status: Status::Crash,
                message: "could not start a worker".into(),
            }]);
            continue;
        };
        let mut recs: Vec<Record> = Vec::new();
        let sent = writeln!(proc_.stdin, "{rel}")
            .and_then(|_| proc_.stdin.flush())
            .is_ok();
        let mut done = false;
        let mut failure: Option<(Status, &str)> = if sent {
            None
        } else {
            Some((Status::Crash, "worker exited"))
        };
        let started = Instant::now();
        while failure.is_none() && !done {
            let left = limit.saturating_sub(started.elapsed());
            match proc_.lines.recv_timeout(left) {
                Ok(line) => {
                    let parts: Vec<&str> = line.splitn(5, '\t').collect();
                    match parts.first().copied() {
                        Some("R") if parts.len() == 5 => recs.push(Record {
                            rel: parts[1].to_string(),
                            mode: parts[2].to_string(),
                            status: Status::parse(parts[3]),
                            message: parts[4].to_string(),
                        }),
                        Some("E") => done = true,
                        _ => {}
                    }
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    failure = Some((Status::Timeout, "wall-clock limit"))
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    failure = Some((
                        Status::Crash,
                        "worker died (stack overflow, abort or out of memory)",
                    ))
                }
            }
        }
        if let Some((status, why)) = failure {
            if let Some(mut p) = w.take() {
                let _ = p.child.kill();
                let _ = p.child.wait();
            }
            recs.push(Record {
                rel: rel.clone(),
                mode: "-".into(),
                status,
                message: why.into(),
            });
        }
        if results.send(recs).is_err() {
            break;
        }
    }
    if let Some(mut p) = w {
        drop(p.stdin);
        let _ = p.child.wait();
    }
}

/// All test files under the suite directories, sorted.
fn collect_tests(root: &Path, filters: &[String]) -> Vec<String> {
    fn walk(dir: &Path, root: &Path, out: &mut Vec<String>) {
        let Ok(rd) = std::fs::read_dir(dir) else {
            return;
        };
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                walk(&p, root, out);
            } else if p.extension().is_some_and(|x| x == "js") {
                let name = p.file_name().unwrap().to_string_lossy();
                if name.ends_with("_FIXTURE.js") {
                    continue;
                }
                if let Ok(rel) = p.strip_prefix(root) {
                    out.push(rel.to_string_lossy().into_owned());
                }
            }
        }
    }
    let mut out = Vec::new();
    for d in SUITE_DIRS {
        walk(&root.join(d), root, &mut out);
    }
    out.retain(|r| filters.is_empty() || filters.iter().any(|f| r.contains(f.as_str())));
    out.sort();
    out
}

// ------------------------------------------------------------ reports

/// Per-file status: the worst of its modes (crash > timeout > fail > pass).
fn file_status(recs: &[Record]) -> Status {
    let mut s = Status::Pass;
    for r in recs {
        let rank = |x: Status| match x {
            Status::Pass => 0,
            Status::Skip => 1,
            Status::Fail => 2,
            Status::Timeout => 3,
            Status::Crash => 4,
        };
        if rank(r.status) > rank(s) {
            s = r.status;
        }
    }
    s
}

/// Directory key: `built-ins/Array`, `language/expressions/class`, …
fn group(rel: &str, depth: usize) -> String {
    let p: Vec<&str> = rel.trim_start_matches("test/").split('/').collect();
    let n = if p.first() == Some(&"language") {
        depth + 1
    } else {
        depth
    };
    p[..n.min(p.len() - 1)].join("/")
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Counts {
    pass: usize,
    fail: usize,
    skip: usize,
    timeout: usize,
    crash: usize,
}

impl Counts {
    fn add(&mut self, s: Status) {
        match s {
            Status::Pass => self.pass += 1,
            Status::Fail => self.fail += 1,
            Status::Skip => self.skip += 1,
            Status::Timeout => self.timeout += 1,
            Status::Crash => self.crash += 1,
        }
    }
    fn total(&self) -> usize {
        self.pass + self.fail + self.skip + self.timeout + self.crash
    }
    fn run(&self) -> usize {
        self.total() - self.skip
    }
    fn rate(&self) -> f64 {
        if self.run() == 0 {
            0.0
        } else {
            100.0 * self.pass as f64 / self.run() as f64
        }
    }
}

/// Failure message with file names and numbers blurred, for grouping.
fn message_key(m: &str) -> String {
    let mut out = String::new();
    // inside a word (`Test262Error`, `$262`) digits are kept
    let mut word = false;
    let mut blurred = false;
    let cut = m
        .find(" (test/")
        .or_else(|| m.find(" at test/"))
        .unwrap_or(m.len());
    for c in m[..cut].chars().take(110) {
        if c.is_ascii_digit() && !word {
            if !blurred {
                out.push('N');
            }
            blurred = true;
        } else {
            out.push(c);
            word = c.is_alphanumeric() || c == '_' || c == '$';
            blurred = false;
        }
    }
    out
}

struct Report {
    files: BTreeMap<String, Vec<Record>>,
    jobs: usize,
}

impl Report {
    fn statuses(&self) -> impl Iterator<Item = (&String, Status)> {
        self.files.iter().map(|(k, v)| (k, file_status(v)))
    }
    fn by_group(&self, depth: usize) -> BTreeMap<String, Counts> {
        let mut m: BTreeMap<String, Counts> = BTreeMap::new();
        for (rel, s) in self.statuses() {
            m.entry(group(rel, depth)).or_default().add(s);
        }
        m
    }
    /// Per top-level directory (`harness`, `built-ins`, `language`, `annexB`).
    fn by_area(&self) -> BTreeMap<String, Counts> {
        let mut m: BTreeMap<String, Counts> = BTreeMap::new();
        for (rel, s) in self.statuses() {
            let area = rel
                .trim_start_matches("test/")
                .split('/')
                .next()
                .unwrap_or("")
                .to_string();
            m.entry(area).or_default().add(s);
        }
        m
    }
    fn totals(&self) -> Counts {
        let mut c = Counts::default();
        for (_, s) in self.statuses() {
            c.add(s);
        }
        c
    }
    fn run_counts(&self) -> Counts {
        let mut c = Counts::default();
        for r in self.files.values().flatten() {
            c.add(r.status);
        }
        c
    }
    fn top_failures(&self, n: usize) -> Vec<(usize, String, String)> {
        let mut m: HashMap<String, (usize, String)> = HashMap::new();
        for r in self.files.values().flatten() {
            if matches!(r.status, Status::Fail | Status::Timeout | Status::Crash) {
                let e = m
                    .entry(message_key(&r.message))
                    .or_insert((0, r.rel.clone()));
                e.0 += 1;
            }
        }
        let mut v: Vec<(usize, String, String)> =
            m.into_iter().map(|(k, (c, ex))| (c, k, ex)).collect();
        v.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
        v.truncate(n);
        v
    }
    fn skips(&self) -> Vec<(usize, String)> {
        let mut m: HashMap<String, usize> = HashMap::new();
        for r in self.files.values().flatten() {
            if r.status == Status::Skip {
                *m.entry(r.message.clone()).or_default() += 1;
            }
        }
        let mut v: Vec<(usize, String)> = m.into_iter().map(|(k, c)| (c, k)).collect();
        v.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
        v
    }
}

// ------------------------------------------------------------ failure report

/// One line of `causes.tsv`: failing files whose path contains `path` and
/// whose message contains `message` (`*` matches anything) have this root
/// cause. The first matching line wins.
#[derive(Clone, Debug, PartialEq)]
struct Cause {
    path: String,
    message: String,
    cause: String,
    plan: String,
    note: String,
    line: usize,
}

impl Cause {
    fn matches(&self, rel: &str, message: &str) -> bool {
        let rel = rel.trim_start_matches("test/");
        (self.path == "*" || rel.contains(&self.path))
            && (self.message == "*" || message.contains(&self.message))
    }
}

/// Parse `causes.tsv`: tab-separated `path`, `message`, `cause`, `plan`
/// and an optional `note`; `#` starts a comment line.
fn parse_causes(text: &str) -> Result<Vec<Cause>, String> {
    let mut out = Vec::new();
    for (i, line) in text.lines().enumerate() {
        if line.trim().is_empty() || line.starts_with('#') {
            continue;
        }
        let f: Vec<&str> = line.split('\t').map(str::trim).collect();
        if f.len() < 4 || f[..4].iter().any(|x| x.is_empty()) {
            return Err(format!(
                "line {}: expected path<TAB>message<TAB>cause<TAB>plan[<TAB>note]",
                i + 1
            ));
        }
        out.push(Cause {
            path: f[0].into(),
            message: f[1].into(),
            cause: f[2].into(),
            plan: f[3].into(),
            note: f.get(4).copied().unwrap_or("").into(),
            line: i + 1,
        });
    }
    Ok(out)
}

/// The most frequent keys, largest first (ties by name).
fn top_counts(m: HashMap<String, usize>, n: usize) -> Vec<(String, usize)> {
    let mut v: Vec<(String, usize)> = m.into_iter().collect();
    v.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    v.truncate(n);
    v
}

/// What `--failures` writes: every failing file under its root cause.
struct Failures {
    markdown: String,
    failing: usize,
    unclassified: usize,
    unused_rules: usize,
}

fn failures_report(rep: &Report, causes: &[Cause]) -> Failures {
    // (rule index or None) -> files as (path, message)
    let mut by_rule: BTreeMap<Option<usize>, Vec<(&str, &str)>> = BTreeMap::new();
    for (rel, recs) in &rep.files {
        if !matches!(
            file_status(recs),
            Status::Fail | Status::Timeout | Status::Crash
        ) {
            continue;
        }
        let Some(r) = recs
            .iter()
            .find(|r| matches!(r.status, Status::Fail | Status::Timeout | Status::Crash))
        else {
            continue;
        };
        let rule = causes.iter().position(|c| c.matches(rel, &r.message));
        by_rule
            .entry(rule)
            .or_default()
            .push((rel.as_str(), r.message.as_str()));
    }
    let failing: usize = by_rule.values().map(Vec::len).sum();
    let unclassified = by_rule.get(&None).map_or(0, Vec::len);

    // several lines of the file may name the same cause
    struct Group<'a> {
        plan: &'a str,
        note: &'a str,
        files: Vec<(&'a str, &'a str)>,
    }
    let mut groups: BTreeMap<&str, Group> = BTreeMap::new();
    for (rule, files) in &by_rule {
        let Some(i) = rule else { continue };
        let c = &causes[*i];
        let g = groups.entry(c.cause.as_str()).or_insert(Group {
            plan: &c.plan,
            note: &c.note,
            files: Vec::new(),
        });
        if g.note.is_empty() {
            g.note = &c.note;
        }
        g.files.extend(files.iter().copied());
    }
    let mut order: Vec<(&str, &Group)> = groups.iter().map(|(k, g)| (*k, g)).collect();
    order.sort_by(|a, b| b.1.files.len().cmp(&a.1.files.len()).then(a.0.cmp(b.0)));
    let mut plans: BTreeMap<&str, usize> = BTreeMap::new();
    for (_, g) in &order {
        *plans.entry(g.plan).or_default() += g.files.len();
    }
    let unused: Vec<&Cause> = causes
        .iter()
        .enumerate()
        .filter(|(i, _)| !by_rule.contains_key(&Some(*i)))
        .map(|(_, c)| c)
        .collect();

    let mut md = String::new();
    md.push_str("# kelp on test262: why the failing files fail\n\n");
    md.push_str(&format!(
        "Generated by `test262 --failures` on {}, from the same run as [`RESULTS.md`](RESULTS.md). Don't edit by hand: the causes come from [`causes.tsv`](causes.tsv), which pairs a part of the path and a piece of the failure message with a root cause and a plan.\n\n",
        command_output(Command::new("date").arg("+%Y-%m-%d"))
    ));
    md.push_str(&format!(
        "**{failing} files fail** (a file fails when any of its modes does). {} have a root cause below; **{unclassified} are unclassified**.\n\n",
        failing - unclassified
    ));
    md.push_str("## By plan\n\n| plan | files |\n|---|---|\n");
    let mut pv: Vec<(&str, usize)> = plans.into_iter().collect();
    pv.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
    for (p, n) in &pv {
        md.push_str(&format!("| {p} | {n} |\n"));
    }
    if unclassified > 0 {
        md.push_str(&format!("| (unclassified) | {unclassified} |\n"));
    }
    md.push_str("\n## By root cause\n\n| root cause | files | plan |\n|---|---|---|\n");
    for (name, g) in &order {
        md.push_str(&format!("| {name} | {} | {} |\n", g.files.len(), g.plan));
    }
    md.push('\n');
    let describe = |md: &mut String, files: &[(&str, &str)]| {
        let mut dirs: HashMap<String, usize> = HashMap::new();
        let mut msgs: HashMap<String, usize> = HashMap::new();
        for (rel, m) in files {
            *dirs.entry(group(rel, 2)).or_default() += 1;
            *msgs.entry(message_key(m)).or_default() += 1;
        }
        md.push_str("Where:\n");
        for (d, n) in top_counts(dirs, 6) {
            md.push_str(&format!("- {n} in `{d}`\n"));
        }
        md.push_str("\nMessages:\n");
        for (m, n) in top_counts(msgs, 4) {
            md.push_str(&format!("- {n} × {}\n", cell(&m)));
        }
        md.push_str("\nExamples:\n");
        for (rel, _) in files.iter().take(3) {
            md.push_str(&format!("- `{}`\n", rel.trim_start_matches("test/")));
        }
        md.push('\n');
    };
    for (name, g) in &order {
        md.push_str(&format!("### {name}\n\n"));
        md.push_str(&format!("**{} files. Plan: {}.**", g.files.len(), g.plan));
        if !g.note.is_empty() {
            md.push_str(&format!(" {}", g.note));
        }
        md.push_str("\n\n");
        describe(&mut md, &g.files);
    }
    if let Some(files) = by_rule.get(&None) {
        md.push_str("## Unclassified\n\nNo line of `causes.tsv` matches these. Add one.\n\n");
        describe(&mut md, files);
    }
    if !unused.is_empty() {
        md.push_str("## Lines of `causes.tsv` that match nothing\n\nEither the failures are fixed (delete the line) or an earlier line catches them first.\n\n");
        for c in &unused {
            md.push_str(&format!(
                "- line {}: `{}` + {} → {}\n",
                c.line,
                c.path,
                cell(&c.message),
                c.cause
            ));
        }
        md.push('\n');
    }
    Failures {
        markdown: md,
        failing,
        unclassified,
        unused_rules: unused.len(),
    }
}

/// Output of a command, trimmed (empty if it can't run).
fn command_output(cmd: &mut Command) -> String {
    cmd.output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default()
}

/// kelp's commit, with `-dirty` when kelp has uncommitted changes.
fn kelp_version() -> String {
    let dir = env!("CARGO_MANIFEST_DIR");
    let sha = command_output(Command::new("git").args(["-C", dir, "rev-parse", "--short", "HEAD"]));
    let dirty = Command::new("git")
        .args(["-C", dir, "diff", "--quiet", "HEAD", "--", "."])
        .status()
        .map(|s| !s.success())
        .unwrap_or(false);
    if dirty {
        format!("{sha}-dirty")
    } else {
        sha
    }
}

/// `text` as inline code in a Markdown table cell.
fn cell(text: &str) -> String {
    format!("`{}`", text.replace('`', "'").replace('|', "\\|"))
}

fn counts_row(name: &str, c: &Counts) -> String {
    let rate = if c.run() == 0 {
        "–".to_string()
    } else {
        format!("{:.1}%", c.rate())
    };
    format!(
        "| {name} | {} | {} | {} | {} | {} | {} | {rate} |\n",
        c.total(),
        c.pass,
        c.fail,
        c.timeout,
        c.crash,
        c.skip,
    )
}

fn markdown(rep: &Report, root: &Path, elapsed: Duration) -> String {
    let sha = command_output(
        Command::new("git")
            .arg("-C")
            .arg(root)
            .args(["rev-parse", "HEAD"]),
    );
    let date = command_output(Command::new("date").args(["-u", "+%Y-%m-%d"]));
    let t = rep.totals();
    let r = rep.run_counts();
    let mut s = String::new();
    s.push_str("# kelp on test262\n\n");
    s.push_str(&format!(
        "Generated by `cargo run --release -p kelp --bin test262 -- --summary …` on {date}: kelp `{}`, test262 `{}` ({:.0} s on {} workers).\n\n",
        kelp_version(),
        sha.get(..12).unwrap_or(&sha),
        elapsed.as_secs_f64(),
        rep.jobs
    ));
    s.push_str("A file passes when every mode it runs in passes: sloppy and strict, unless it is flagged `onlyStrict`, `noStrict` or `raw`. ");
    s.push_str("Skipped files use features kelp doesn't implement (listed at the end). They are left out of the pass rate.\n\n");
    let head = "| | files | pass | fail | timeout | crash | skipped | pass rate |\n|---|---|---|---|---|---|---|---|\n";
    s.push_str(head);
    for (g, c) in rep.by_area() {
        s.push_str(&counts_row(&format!("`{g}`"), &c));
    }
    s.push_str(&counts_row("**total**", &t));
    let all = if t.total() == 0 {
        0.0
    } else {
        100.0 * t.pass as f64 / t.total() as f64
    };
    s.push_str(&format!(
        "\nCounting skipped files as failures, the pass rate is {all:.1}%. Individual runs (file × mode): {} pass, {} fail, {} timeout, {} crash.\n",
        r.pass, r.fail, r.timeout, r.crash
    ));
    s.push_str("\n## Crashes and timeouts\n\n");
    let bad: Vec<&Record> = rep
        .files
        .values()
        .flatten()
        .filter(|r| matches!(r.status, Status::Crash | Status::Timeout))
        .collect();
    if bad.is_empty() {
        s.push_str("None: no test panicked, overflowed the stack, ran out of memory or hit the time limit.\n");
    } else {
        s.push_str("| status | mode | test | message |\n|---|---|---|---|\n");
        for r in bad {
            s.push_str(&format!(
                "| {} | {} | {} | {} |\n",
                r.status.name(),
                r.mode,
                cell(&r.rel),
                cell(&r.message)
            ));
        }
    }
    s.push_str("\n## Most common failures\n\nMessages with numbers blurred to `N`, one example test each.\n\n| runs | message | example |\n|---|---|---|\n");
    for (n, k, ex) in rep.top_failures(30) {
        s.push_str(&format!("| {n} | {} | {} |\n", cell(&k), cell(&ex)));
    }
    s.push_str("\n## By directory\n\n");
    s.push_str(&head.replacen("| |", "| directory |", 1));
    for (g, c) in rep.by_group(2) {
        s.push_str(&counts_row(&format!("`{g}`"), &c));
    }
    s.push_str("\n## Skipped\n\n| files | reason |\n|---|---|\n");
    for (n, k) in rep.skips() {
        s.push_str(&format!("| {n} | {} |\n", cell(&k)));
    }
    s
}

fn baseline_tsv(rep: &Report) -> String {
    let mut s = String::from("# directory\tpass\tfail\tskip\ttimeout\tcrash\n");
    for (g, c) in rep.by_group(3) {
        s.push_str(&format!(
            "{g}\t{}\t{}\t{}\t{}\t{}\n",
            c.pass, c.fail, c.skip, c.timeout, c.crash
        ));
    }
    s
}

/// Directories whose pass count dropped below the baseline. With
/// `partial` (a filtered run), directories this run covers only in part
/// are left out.
fn regressions(rep: &Report, baseline: &str, partial: bool) -> Vec<String> {
    let now = rep.by_group(3);
    let mut out = Vec::new();
    for line in baseline
        .lines()
        .filter(|l| !l.starts_with('#') && !l.trim().is_empty())
    {
        let f: Vec<usize> = line
            .split('\t')
            .skip(1)
            .filter_map(|x| x.parse().ok())
            .collect();
        let dir = line.split('\t').next().unwrap_or("");
        let [pass, ..] = f[..] else { continue };
        let Some(c) = now.get(dir) else {
            if !partial && pass > 0 {
                out.push(format!("{dir}: not run (baseline {pass} pass)"));
            }
            continue;
        };
        if partial && c.total() < f.iter().sum::<usize>() {
            continue;
        }
        if c.pass < pass {
            out.push(format!("{dir}: {} pass (baseline {pass})", c.pass));
        }
    }
    out
}

fn json_escape(s: &str) -> String {
    let mut o = String::with_capacity(s.len() + 2);
    for c in s.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            c if (c as u32) < 0x20 => o.push_str(&format!("\\u{:04x}", c as u32)),
            c => o.push(c),
        }
    }
    o
}

// ------------------------------------------------------------ main

struct Opts {
    root: PathBuf,
    jobs: usize,
    timeout: Duration,
    json: Option<PathBuf>,
    summary: Option<PathBuf>,
    baseline: Option<PathBuf>,
    write_baseline: Option<PathBuf>,
    failures: Option<PathBuf>,
    causes: Option<PathBuf>,
    list: Option<PathBuf>,
    verbose: bool,
    filters: Vec<String>,
    worker: bool,
}

const USAGE: &str = "usage: test262 [--root DIR] [--jobs N] [--timeout SECS] [--json FILE] [--summary FILE.md] [--baseline FILE.tsv] [--write-baseline FILE.tsv] [--failures FILE.md [--causes FILE.tsv]] [--list FILE] [-v] [FILTER...]";

fn parse_args() -> Result<Opts, String> {
    let mut o = Opts {
        root: std::env::var_os("KELP_TEST262")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("test262")),
        jobs: std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(2),
        timeout: Duration::from_secs(10),
        json: None,
        summary: None,
        baseline: None,
        write_baseline: None,
        failures: None,
        causes: None,
        list: None,
        verbose: false,
        filters: Vec::new(),
        worker: false,
    };
    let mut it = std::env::args().skip(1);
    while let Some(a) = it.next() {
        let mut val = |name: &str| it.next().ok_or_else(|| format!("{name} needs a value"));
        match a.as_str() {
            "--root" => o.root = PathBuf::from(val("--root")?),
            "--jobs" | "-j" => {
                o.jobs = val("--jobs")?.parse().map_err(|_| "--jobs: not a number")?
            }
            "--timeout" => {
                o.timeout = Duration::from_secs_f64(
                    val("--timeout")?
                        .parse()
                        .map_err(|_| "--timeout: not a number")?,
                )
            }
            "--json" => o.json = Some(PathBuf::from(val("--json")?)),
            "--summary" => o.summary = Some(PathBuf::from(val("--summary")?)),
            "--baseline" => o.baseline = Some(PathBuf::from(val("--baseline")?)),
            "--write-baseline" => o.write_baseline = Some(PathBuf::from(val("--write-baseline")?)),
            "--failures" => o.failures = Some(PathBuf::from(val("--failures")?)),
            "--causes" => o.causes = Some(PathBuf::from(val("--causes")?)),
            "--list" => o.list = Some(PathBuf::from(val("--list")?)),
            "-v" | "--verbose" => o.verbose = true,
            "--worker" => o.worker = true,
            "-h" | "--help" => return Err(USAGE.into()),
            f if f.starts_with('-') => return Err(format!("unknown option {f}\n{USAGE}")),
            f => o.filters.push(f.to_string()),
        }
    }
    Ok(o)
}

fn main() -> ExitCode {
    let o = match parse_args() {
        Ok(o) => o,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::from(2);
        }
    };
    if o.worker {
        worker(o.root, o.timeout);
        return ExitCode::SUCCESS;
    }
    if !o.root.join("harness/assert.js").exists() {
        eprintln!(
            "test262: {} is not a test262 checkout (set --root or KELP_TEST262)",
            o.root.display()
        );
        return ExitCode::from(2);
    }
    let root = std::fs::canonicalize(&o.root).unwrap_or(o.root.clone());
    let tests = match &o.list {
        // Exactly these files, every one of which has to pass.
        Some(p) => match std::fs::read_to_string(p) {
            Ok(s) => s
                .lines()
                .filter(|l| !l.starts_with('#') && !l.is_empty())
                .filter(|l| {
                    o.filters.is_empty() || o.filters.iter().any(|f| l.contains(f.as_str()))
                })
                .map(String::from)
                .collect(),
            Err(e) => {
                eprintln!("{}: {e}", p.display());
                return ExitCode::from(2);
            }
        },
        None => collect_tests(&root, &o.filters),
    };
    if tests.is_empty() {
        eprintln!("test262: no tests match");
        return ExitCode::from(2);
    }
    if o.verbose {
        quiet_panics();
        kelp::stack::set_limit(6 << 20);
        let mut ok = true;
        for rel in &tests {
            for (m, out) in run_file(&root, rel, o.timeout) {
                println!(
                    "{:7} {:6} {rel}{}",
                    out.status.name(),
                    m.name(),
                    if out.message.is_empty() {
                        String::new()
                    } else {
                        format!("\n        {}", out.message)
                    }
                );
                ok &= matches!(out.status, Status::Pass | Status::Skip);
            }
        }
        return if ok {
            ExitCode::SUCCESS
        } else {
            ExitCode::from(1)
        };
    }
    let exe = std::env::current_exe().expect("current exe");
    let total = tests.len();
    let queue = Arc::new(Mutex::new(tests.into_iter().collect::<VecDeque<_>>()));
    let (tx, rx) = mpsc::channel::<Vec<Record>>();
    let start = Instant::now();
    let mut handles = Vec::new();
    for _ in 0..o.jobs.max(1) {
        let (exe, root, q, tx) = (exe.clone(), root.clone(), queue.clone(), tx.clone());
        let timeout = o.timeout;
        handles.push(std::thread::spawn(move || {
            manage(exe, root, timeout, q, tx)
        }));
    }
    drop(tx);
    let mut rep = Report {
        files: BTreeMap::new(),
        jobs: o.jobs.max(1),
    };
    let mut done = 0usize;
    let mut live = Counts::default();
    for recs in rx {
        done += 1;
        if let Some(r) = recs.first() {
            live.add(file_status(&recs));
            rep.files.entry(r.rel.clone()).or_default().extend(recs);
        }
        if done.is_multiple_of(2000) || done == total {
            eprintln!(
                "[{done}/{total}] pass {} fail {} skip {} timeout {} crash {}  ({:.0}s)",
                live.pass,
                live.fail,
                live.skip,
                live.timeout,
                live.crash,
                start.elapsed().as_secs_f64()
            );
        }
    }
    for h in handles {
        let _ = h.join();
    }
    let elapsed = start.elapsed();
    let t = rep.totals();
    println!(
        "\n{:<44} {:>6} {:>6} {:>6} {:>5} {:>5} {:>6} {:>7}",
        "directory", "files", "pass", "fail", "t/o", "crash", "skip", "rate"
    );
    for (g, c) in rep.by_group(2) {
        println!(
            "{:<44} {:>6} {:>6} {:>6} {:>5} {:>5} {:>6} {:>6.1}%",
            g,
            c.total(),
            c.pass,
            c.fail,
            c.timeout,
            c.crash,
            c.skip,
            c.rate()
        );
    }
    println!(
        "{:<44} {:>6} {:>6} {:>6} {:>5} {:>5} {:>6} {:>6.1}%",
        "TOTAL",
        t.total(),
        t.pass,
        t.fail,
        t.timeout,
        t.crash,
        t.skip,
        t.rate()
    );
    println!("\nmost common failures:");
    for (n, k, ex) in rep.top_failures(25) {
        println!("{n:>6}  {k}\n        e.g. {ex}");
    }
    println!("\n{} files in {:.0} s", t.total(), elapsed.as_secs_f64());
    if let Some(p) = &o.json {
        let mut s = String::from("[\n");
        let mut first = true;
        for r in rep.files.values().flatten() {
            if !first {
                s.push_str(",\n");
            }
            first = false;
            s.push_str(&format!(
                "{{\"path\":\"{}\",\"mode\":\"{}\",\"status\":\"{}\",\"message\":\"{}\"}}",
                json_escape(&r.rel),
                json_escape(&r.mode),
                r.status.name(),
                json_escape(&r.message)
            ));
        }
        s.push_str("\n]\n");
        if let Err(e) = std::fs::write(p, s) {
            eprintln!("{}: {e}", p.display());
        }
    }
    if let Some(p) = &o.summary {
        if let Err(e) = std::fs::write(p, markdown(&rep, &root, elapsed)) {
            eprintln!("{}: {e}", p.display());
        }
    }
    if let Some(p) = &o.write_baseline {
        if let Err(e) = std::fs::write(p, baseline_tsv(&rep)) {
            eprintln!("{}: {e}", p.display());
        }
    }
    if let Some(p) = &o.failures {
        // the causes sit next to the report unless --causes says otherwise
        let causes_path = o
            .causes
            .clone()
            .unwrap_or_else(|| p.with_file_name("causes.tsv"));
        let causes = match std::fs::read_to_string(&causes_path) {
            Ok(text) => match parse_causes(&text) {
                Ok(c) => c,
                Err(e) => {
                    eprintln!("{}: {e}", causes_path.display());
                    return ExitCode::from(2);
                }
            },
            Err(e) => {
                eprintln!("{}: {e}", causes_path.display());
                return ExitCode::from(2);
            }
        };
        let f = failures_report(&rep, &causes);
        println!(
            "\nfailure report: {} failing files, {} unclassified, {} unused lines in {}",
            f.failing,
            f.unclassified,
            f.unused_rules,
            causes_path.display()
        );
        if let Err(e) = std::fs::write(p, f.markdown) {
            eprintln!("{}: {e}", p.display());
        }
    }
    if let Some(p) = &o.baseline {
        match std::fs::read_to_string(p) {
            Ok(b) => {
                let regs = regressions(&rep, &b, !o.filters.is_empty());
                if !regs.is_empty() {
                    println!("\nregressions against {}:", p.display());
                    for r in &regs {
                        println!("  {r}");
                    }
                    return ExitCode::from(1);
                }
                println!("\nno regressions against {}", p.display());
            }
            Err(e) => {
                eprintln!("{}: {e}", p.display());
                return ExitCode::from(2);
            }
        }
    }
    if let Some(p) = &o.list {
        let failed: Vec<&String> = rep
            .files
            .iter()
            .filter(|(_, recs)| {
                file_status(recs) != Status::Pass || recs.iter().any(|r| r.status == Status::Skip)
            })
            .map(|(rel, _)| rel)
            .collect();
        if !failed.is_empty() {
            println!("\nlisted in {} but not passing:", p.display());
            for f in &failed {
                println!("  {f}");
            }
            return ExitCode::from(1);
        }
        println!("\nall {} listed files pass", rep.files.len());
    }
    ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frontmatter_forms() {
        let src = "// header\n/*---\nesid: x\ndescription: >\n  multi\n  line\nincludes: [compareArray.js, propertyHelper.js]\nflags:\n  - onlyStrict\n  - async\nfeatures: [Symbol.iterator,\n  generators]\nnegative:\n  phase: parse\n  type: SyntaxError\ninfo: |\n  includes: [nope.js]\n---*/\ncode();";
        let m = parse_meta(src);
        assert_eq!(m.includes, vec!["compareArray.js", "propertyHelper.js"]);
        assert_eq!(m.flags, vec!["onlyStrict", "async"]);
        assert_eq!(m.features, vec!["Symbol.iterator", "generators"]);
        assert_eq!(m.negative, Some(("parse".into(), "SyntaxError".into())));
        assert_eq!(modes(&m), vec![Mode::Strict]);
        assert_eq!(parse_meta("no frontmatter"), Meta::default());
        assert_eq!(modes(&Meta::default()), vec![Mode::Sloppy, Mode::Strict]);
    }

    #[test]
    fn skips() {
        let mut m = Meta {
            features: vec!["Temporal".into()],
            ..Meta::default()
        };
        assert_eq!(skip_reason(&m).as_deref(), Some("feature Temporal"));
        m.features = vec!["Intl.Segmenter".into()];
        assert!(skip_reason(&m).is_some());
        m.features = vec!["generators".into()];
        assert_eq!(skip_reason(&m), None);
        m.flags = vec!["module".into()];
        assert_eq!(skip_reason(&m), None);
        assert_eq!(modes(&m), vec![Mode::Module]);
    }

    /// A throw-away test262-like tree with a minimal harness.
    fn fixture(files: &[(&str, &str)]) -> PathBuf {
        let d =
            std::env::temp_dir().join(format!("kelp-t262-{}-{}", std::process::id(), files.len()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("harness")).unwrap();
        std::fs::create_dir_all(d.join("test/language")).unwrap();
        std::fs::write(d.join("harness/sta.js"), "function Test262Error(m) { this.message = m || ''; }\nTest262Error.prototype.toString = function () { return 'Test262Error: ' + this.message; };\nfunction $DONOTEVALUATE() { throw 'Test262: This statement should not be evaluated.'; }\n").unwrap();
        std::fs::write(d.join("harness/assert.js"), "function assert(c, m) { if (c !== true) throw new Test262Error(m); }\nassert.sameValue = function (a, b, m) { if (!Object.is(a, b)) throw new Test262Error((m || '') + ' Expected SameValue(' + a + ', ' + b + ')'); };\n").unwrap();
        std::fs::write(d.join("harness/doneprintHandle.js"), "function $DONE(e) { if (e) print('Test262:AsyncTestFailure:' + e); else print('Test262:AsyncTestComplete'); }\n").unwrap();
        for (name, src) in files {
            std::fs::write(d.join("test/language").join(name), src).unwrap();
        }
        d
    }

    fn statuses(root: &Path, name: &str) -> Vec<(Mode, Status)> {
        run_file(
            root,
            &format!("test/language/{name}"),
            Duration::from_secs(5),
        )
        .into_iter()
        .map(|(m, o)| (m, o.status))
        .collect()
    }

    #[test]
    fn runs_tests_like_the_suite_expects() {
        let root = fixture(&[
            ("pass.js", "/*---\n---*/\nassert.sameValue(1 + 1, 2);"),
            ("fail.js", "/*---\n---*/\nassert.sameValue(1, 2);"),
            ("strict-only.js", "/*---\nflags: [onlyStrict]\n---*/\nassert.sameValue((function () { return this; })(), undefined);"),
            ("sloppy-this.js", "/*---\n---*/\nassert.sameValue(typeof (function () { return this; })(), 'object');"),
            ("parse-neg.js", "/*---\nnegative:\n  phase: parse\n  type: SyntaxError\n---*/\n$DONOTEVALUATE();\nvar = ;"),
            ("parse-neg-wrong.js", "/*---\nnegative:\n  phase: parse\n  type: SyntaxError\n---*/\n$DONOTEVALUATE();"),
            ("runtime-neg.js", "/*---\nnegative:\n  phase: runtime\n  type: TypeError\n---*/\nnull.x;"),
            ("async-ok.js", "/*---\nflags: [async]\n---*/\nPromise.resolve(1).then(() => $DONE(), $DONE);"),
            ("async-bad.js", "/*---\nflags: [async]\n---*/\nPromise.reject(new Test262Error('nope')).then(() => $DONE(), $DONE);"),
            ("skipped.js", "/*---\nfeatures: [Temporal]\n---*/\nTemporal.Now;"),
            ("raw.js", "/*---\nflags: [raw]\n---*/\nif (typeof assert !== 'undefined') throw 1;"),
            ("loop.js", "/*---\nflags: [noStrict]\n---*/\nwhile (true) {}"),
            ("gc.js", "/*---\n---*/\n$262.gc(); assert.sameValue($262.global, this); assert.sameValue($262.evalScript('1 + 2'), 3);"),
            ("mod.js", "/*---\nflags: [module]\n---*/\nimport { v } from './dep_FIXTURE.js';\nassert.sameValue(v, 7);\nassert.sameValue(this, undefined);"),
            ("dep_FIXTURE.js", "export const v = 7;"),
            ("mod-missing.js", "/*---\nflags: [module]\nnegative:\n  phase: resolution\n  type: SyntaxError\n---*/\nimport { nope } from './dep_FIXTURE.js';"),
            ("dyn.js", "/*---\nflags: [async]\n---*/\nimport('./dep_FIXTURE.js').then(ns => assert.sameValue(ns.v, 7)).then($DONE, $DONE);"),
        ]);
        use Mode::*;
        use Status::*;
        assert_eq!(
            statuses(&root, "pass.js"),
            vec![(Sloppy, Pass), (Strict, Pass)]
        );
        assert_eq!(
            statuses(&root, "fail.js"),
            vec![(Sloppy, Fail), (Strict, Fail)]
        );
        assert_eq!(statuses(&root, "strict-only.js"), vec![(Strict, Pass)]);
        assert_eq!(
            statuses(&root, "sloppy-this.js"),
            vec![(Sloppy, Pass), (Strict, Fail)]
        );
        assert_eq!(
            statuses(&root, "parse-neg.js"),
            vec![(Sloppy, Pass), (Strict, Pass)]
        );
        assert_eq!(
            statuses(&root, "parse-neg-wrong.js"),
            vec![(Sloppy, Fail), (Strict, Fail)]
        );
        assert_eq!(
            statuses(&root, "runtime-neg.js"),
            vec![(Sloppy, Pass), (Strict, Pass)]
        );
        assert_eq!(
            statuses(&root, "async-ok.js"),
            vec![(Sloppy, Pass), (Strict, Pass)]
        );
        assert_eq!(
            statuses(&root, "async-bad.js"),
            vec![(Sloppy, Fail), (Strict, Fail)]
        );
        assert_eq!(statuses(&root, "skipped.js"), vec![(Sloppy, Skip)]);
        assert_eq!(statuses(&root, "raw.js"), vec![(Raw, Pass)]);
        let t = Instant::now();
        let r = run_file(&root, "test/language/loop.js", Duration::from_millis(300));
        assert_eq!(r[0].1.status, Timeout);
        assert!(t.elapsed() < Duration::from_secs(5));
        assert_eq!(
            statuses(&root, "gc.js"),
            vec![(Sloppy, Pass), (Strict, Pass)]
        );
        assert_eq!(statuses(&root, "mod.js"), vec![(Module, Pass)]);
        assert_eq!(statuses(&root, "mod-missing.js"), vec![(Module, Pass)]);
        assert_eq!(
            statuses(&root, "dyn.js"),
            vec![(Sloppy, Pass), (Strict, Pass)]
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn failure_causes() {
        let rec = |rel: &str, s: Status, m: &str| Record {
            rel: rel.into(),
            mode: "sloppy".into(),
            status: s,
            message: m.into(),
        };
        let mut rep = Report {
            files: BTreeMap::new(),
            jobs: 1,
        };
        for (rel, status, msg) in [
            (
                "test/built-ins/Array/a.js",
                Status::Fail,
                "Proxy is not defined",
            ),
            ("test/built-ins/Array/b.js", Status::Fail, "something else"),
            ("test/language/with/c.js", Status::Fail, "something else"),
            ("test/language/with/d.js", Status::Pass, ""),
            ("test/language/let/e.js", Status::Crash, "boom"),
        ] {
            rep.files.insert(rel.into(), vec![rec(rel, status, msg)]);
        }
        let causes = parse_causes(
            "# comment\n\n*\tProxy is not defined\tno Proxy\tstage 7\tnote here\n\
             language/with\t*\tno with\tnext\n\
             built-ins/\t*\tbuilt-in details\tlater\n\
             never/matches\t*\tunused\tlater\n",
        )
        .unwrap();
        assert_eq!(causes.len(), 4);
        assert_eq!(causes[0].note, "note here");
        // the first matching line wins; a path matches anywhere after `test/`
        assert!(causes[0].matches(
            "test/built-ins/Array/a.js",
            "ReferenceError: Proxy is not defined"
        ));
        assert!(!causes[1].matches("test/built-ins/Array/a.js", "x"));
        let f = failures_report(&rep, &causes);
        assert_eq!((f.failing, f.unclassified, f.unused_rules), (4, 1, 1));
        assert!(f.markdown.contains("| no Proxy | 1 | stage 7 |"));
        assert!(f.markdown.contains("| built-in details | 1 | later |"));
        assert!(f.markdown.contains("## Unclassified"));
        assert!(f.markdown.contains("`language/let/e.js`"));
        assert!(f.markdown.contains("line 6: `never/matches`"));
        assert!(parse_causes("only\ttwo\n").is_err());
    }

    #[test]
    fn reports() {
        let rec = |rel: &str, s: Status, m: &str| Record {
            rel: rel.into(),
            mode: "sloppy".into(),
            status: s,
            message: m.into(),
        };
        let mut rep = Report {
            files: BTreeMap::new(),
            jobs: 1,
        };
        rep.files.insert(
            "test/built-ins/Array/a.js".into(),
            vec![
                rec("test/built-ins/Array/a.js", Status::Pass, ""),
                rec(
                    "test/built-ins/Array/a.js",
                    Status::Fail,
                    "Expected SameValue(«1», «2»)",
                ),
            ],
        );
        rep.files.insert(
            "test/built-ins/Array/b.js".into(),
            vec![rec("test/built-ins/Array/b.js", Status::Pass, "")],
        );
        rep.files.insert(
            "test/language/expressions/class/c.js".into(),
            vec![rec(
                "test/language/expressions/class/c.js",
                Status::Skip,
                "feature Proxy",
            )],
        );
        let g = rep.by_group(2);
        assert_eq!(
            g["built-ins/Array"],
            Counts {
                pass: 1,
                fail: 1,
                ..Counts::default()
            }
        );
        assert_eq!(g["language/expressions/class"].skip, 1);
        assert_eq!(
            group("test/built-ins/Array/prototype/map/x.js", 3),
            "built-ins/Array/prototype"
        );
        assert_eq!(
            message_key("Expected SameValue(«12», «345») (test/x.js:3)"),
            "Expected SameValue(«N», «N»)"
        );
        assert_eq!(
            message_key("Test262Error: throw-arg-1, $262 x2"),
            "Test262Error: throw-arg-N, $262 x2"
        );
        let base = baseline_tsv(&rep);
        assert!(regressions(&rep, &base, false).is_empty());
        let worse = base.replace("built-ins/Array\t1", "built-ins/Array\t2");
        assert_eq!(regressions(&rep, &worse, false).len(), 1);
        // a filtered run that covers only part of a directory isn't compared
        let bigger = base.replace("built-ins/Array\t1\t1", "built-ins/Array\t2\t5");
        assert!(regressions(&rep, &bigger, true).is_empty());
        assert_eq!(regressions(&rep, &bigger, false).len(), 1);
        let missing = format!("{base}built-ins/Gone\t3\t0\t0\t0\t0\n");
        assert_eq!(
            regressions(&rep, &missing, false),
            vec!["built-ins/Gone: not run (baseline 3 pass)"]
        );
        assert!(regressions(&rep, &missing, true).is_empty());
        assert_eq!(rep.by_area()["built-ins"].pass, 1);
        let md = markdown(&rep, Path::new("/nonexistent"), Duration::from_secs(1));
        assert!(
            md.contains("| **total** | 3 | 1 | 1 | 0 | 0 | 1 | 50.0% |"),
            "{md}"
        );
        assert!(md.contains("`feature Proxy`"));
    }
}
