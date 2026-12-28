//! `wpt`: runs parts of web-platform-tests against cellsurf's native engine,
//! scores each standard and fails if a test passes less than the committed
//! baseline says.
//!
//! ```text
//! wpt [--root DIR] [--jobs N] [--port N] [--baseline FILE]
//!     [--write-baseline FILE] [--summary FILE] [--failures FILE]
//!     [--shard I/N] [FILTER…]
//! ```
//!
//! `--root` (or `$CS_WPT`) is a checkout made by `crates/cs-wpt/fetch.sh`.
//! FILTERs are path substrings.
//!
//! A supervisor hands one test at a time to each of `--jobs` worker
//! processes (this binary with `--worker`), so a test that takes the process
//! down only costs itself.

mod collect;
mod protocol;
mod report;
mod server;
mod worker;

use std::collections::{HashMap, VecDeque};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, ExitCode, Stdio};
use std::sync::mpsc::{channel, Receiver};
use std::sync::Mutex;
use std::time::Duration;

use cs_font::FontDb;

use collect::Test;
use protocol::{Job, Outcome};
use report::{Results, AREAS};

// counts heap bytes, so a page over the engine's memory budget is stopped
#[global_allocator]
static ALLOC: cs_mem::Counting = cs_mem::Counting;

/// How long a page may take (the harness gives up earlier on its own).
const LIMIT: Duration = Duration::from_secs(8);
const LONG_LIMIT: Duration = Duration::from_secs(35);
/// Extra time before the supervisor kills a worker that says nothing.
const GRACE: Duration = Duration::from_secs(10);

struct Options {
    root: PathBuf,
    jobs: usize,
    port: u16,
    baseline: Option<PathBuf>,
    write_baseline: Option<PathBuf>,
    summary: Option<PathBuf>,
    failures: Option<PathBuf>,
    shard: Option<(usize, usize)>,
    filters: Vec<String>,
}

fn options(args: &[String]) -> Result<Options, String> {
    let home = std::env::var("HOME").unwrap_or_default();
    let root = std::env::var("CS_WPT").unwrap_or(format!("{home}/w3c/wpt"));
    let cpus = std::thread::available_parallelism().map_or(4, |n| n.get());
    let mut o = Options {
        root: root.into(),
        // tests mostly wait, so more workers than processors pays
        jobs: cpus * 2,
        port: 8790,
        baseline: None,
        write_baseline: None,
        summary: None,
        failures: None,
        shard: None,
        filters: Vec::new(),
    };
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let mut value = || it.next().cloned().ok_or(format!("{a} needs a value"));
        match a.as_str() {
            "--root" => o.root = value()?.into(),
            "--jobs" => o.jobs = value()?.parse().map_err(|_| "bad --jobs")?,
            "--port" => o.port = value()?.parse().map_err(|_| "bad --port")?,
            "--baseline" => o.baseline = Some(value()?.into()),
            "--write-baseline" => o.write_baseline = Some(value()?.into()),
            "--summary" => o.summary = Some(value()?.into()),
            "--failures" => o.failures = Some(value()?.into()),
            "--shard" => {
                let v = value()?;
                let (i, n) = v.split_once('/').ok_or("--shard needs I/N")?;
                let (i, n): (usize, usize) = (
                    i.parse().map_err(|_| "bad --shard")?,
                    n.parse().map_err(|_| "bad --shard")?,
                );
                if n == 0 || i >= n {
                    return Err(format!("--shard {i}/{n} is out of range"));
                }
                o.shard = Some((i, n));
            }
            f if f.starts_with('-') => return Err(format!("unknown option {f}")),
            f => o.filters.push(f.to_string()),
        }
    }
    Ok(o)
}

/// Fonts for every machine alike: the reference set (DejaVu, Liberation).
/// Tests bring Ahem and others as web fonts.
fn fonts() -> FontDb {
    FontDb::reference()
}

struct Worker {
    child: Child,
    stdin: ChildStdin,
    lines: Receiver<String>,
}

impl Worker {
    fn spawn(base: &str) -> std::io::Result<Worker> {
        let mut command = Command::new(std::env::current_exe()?);
        command
            .args(["--worker", base])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        // the test server is local; a proxy must not get in the way
        for v in ["http_proxy", "https_proxy", "all_proxy"] {
            command.env_remove(v).env_remove(v.to_ascii_uppercase());
        }
        let mut child = command.spawn()?;
        let stdin = child.stdin.take().expect("piped");
        let stdout = child.stdout.take().expect("piped");
        let (tx, lines) = channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        Ok(Worker {
            child,
            stdin,
            lines,
        })
    }

    fn run(&mut self, job: &Job) -> Result<Outcome, &'static str> {
        writeln!(self.stdin, "{}", job.line()).map_err(|_| "crash: the worker died")?;
        match self.lines.recv_timeout(job.limit + GRACE) {
            Ok(line) => Outcome::parse(&line).ok_or("crash: garbled answer"),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => Err("timeout: worker killed"),
            Err(_) => Err("crash: the worker died"),
        }
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Run `tests` on `jobs` workers.
fn run_all(tests: &[Test], base: &str, jobs: usize) -> Results {
    let queue: Mutex<VecDeque<&Test>> = Mutex::new(tests.iter().collect());
    let results = Mutex::new(Results::new());
    std::thread::scope(|s| {
        for _ in 0..jobs.clamp(1, tests.len().max(1)) {
            s.spawn(|| {
                let mut worker = None;
                loop {
                    let Some(test) = queue.lock().unwrap().pop_front() else {
                        return;
                    };
                    let job = Job {
                        kind: test.kind,
                        url: test.url.clone(),
                        limit: if test.long { LONG_LIMIT } else { LIMIT },
                        fuzzy: test.fuzzy,
                        refs: test.refs.clone(),
                    };
                    if worker.is_none() {
                        worker = Worker::spawn(base).ok();
                    }
                    let outcome = match worker.as_mut() {
                        Some(w) => w.run(&job),
                        None => Err("crash: no worker process"),
                    };
                    let outcome = outcome.unwrap_or_else(|why| {
                        worker = None;
                        Outcome::fail(why.into())
                    });
                    let mut results = results.lock().unwrap();
                    results.insert(test.url.clone(), outcome);
                    if results.len() % 500 == 0 {
                        eprintln!("{} of {} tests", results.len(), tests.len());
                    }
                }
            });
        }
    });
    results.into_inner().unwrap()
}

fn write(path: &Path, text: &str) -> Result<(), String> {
    std::fs::write(path, text).map_err(|e| format!("{}: {e}", path.display()))
}

fn run(o: &Options) -> Result<bool, String> {
    let selected = |name: &str| o.filters.is_empty() || o.filters.iter().any(|f| name.contains(f));
    let mut tests = Vec::new();
    let mut unsupported = 0;
    for (_, dir) in AREAS {
        let (found, skipped) = collect::collect(&o.root, dir).map_err(|e| {
            format!(
                "{}/{dir}: {e}\nrun crates/cs-wpt/fetch.sh, or pass --root",
                o.root.display()
            )
        })?;
        tests.extend(found.into_iter().filter(|t| selected(&t.url)));
        unsupported += skipped;
    }
    // With --shard I/N this run takes every N-th test of the full list (in
    // the same order a single run uses), and the baseline names that no test
    // in the list has go to shard 0. So the shards split the work exactly.
    let index: HashMap<String, usize> = tests
        .iter()
        .enumerate()
        .map(|(k, t)| (t.url.clone(), k))
        .collect();
    let owner = |name: &str| match o.shard {
        None => true,
        Some((i, n)) => match index.get(name) {
            Some(&k) => k % n == i,
            None => i == 0,
        },
    };
    let mine = |name: &str| selected(name) && owner(name);
    let tests: Vec<Test> = tests.into_iter().filter(|t| owner(&t.url)).collect();
    let server = server::Server::start(&o.root, o.port)?;
    let mut results = run_all(&tests, &server.base, o.jobs);

    let baseline = match &o.baseline {
        Some(path) => {
            let text =
                std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
            Some(report::parse_baseline(&text)?)
        }
        None => None,
    };
    // A loaded machine can push a slow test over its time limit, so whatever
    // looks worse than the baseline gets two quieter tries.
    if let Some(baseline) = &baseline {
        for jobs in [2, 1] {
            let worse = report::regressions(&results, baseline, mine);
            let again: Vec<Test> = tests
                .iter()
                .filter(|t| worse.iter().any(|w| w.0 == t.url))
                .cloned()
                .collect();
            for (name, outcome) in run_all(&again, &server.base, jobs) {
                if results.get(&name).is_none_or(|o| o.passed < outcome.passed) {
                    results.insert(name, outcome);
                }
            }
        }
    }
    drop(server);

    let table = report::table(&results);
    println!(
        "{table}\n{} tests ran; {unsupported} files need HTTPS or a worker and were not run.",
        results.len()
    );
    if let Some(path) = &o.summary {
        write(path, &table)?;
    }
    if let Some(path) = &o.failures {
        let mut text = String::new();
        for t in &tests {
            let Some(r) = results.get(&t.url).filter(|r| !r.complete()) else {
                continue;
            };
            text.push_str(&format!("{}\t{}\t{}\n", t.url, t.kind.name(), r.line()));
        }
        write(path, &text)?;
    }
    if let Some(path) = &o.write_baseline {
        write(path, &report::baseline(&results))?;
    }
    let Some(baseline) = &baseline else {
        return Ok(true);
    };
    let worse = report::regressions(&results, baseline, mine);
    if worse.is_empty() {
        println!("no regressions");
        return Ok(true);
    }
    println!("{} tests pass less than the baseline:", worse.len());
    for (name, got, want) in &worse {
        let why = results.get(name).map_or("not run", |o| o.message.as_str());
        println!("  {name}: {got} (baseline {want}) {why}");
    }
    Ok(false)
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let [flag, base] = args.as_slice() {
        if flag == "--worker" {
            cs_mem::set_limit(cs_mem::DEFAULT_LIMIT);
            worker::run(base, fonts());
            return ExitCode::SUCCESS;
        }
    }
    match options(&args).and_then(|o| run(&o)) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(e) => {
            eprintln!("wpt: {e}");
            ExitCode::from(2)
        }
    }
}
