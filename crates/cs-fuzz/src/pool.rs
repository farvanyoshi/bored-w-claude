//! Worker processes, as in the test262 runner: each input runs in a
//! child process, so a stack overflow, an abort or a hang costs only that
//! input. A worker is reused until it dies, then started again.
//!
//! Protocol, one line each way: `G\t<target>\t<seed>\t<index>` (generate
//! the input and run it) or `F\t<target>\t<path>` (run a file); the
//! worker answers `R\t<outcome>` (see [`Outcome::encode`]).

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Mutex};
use std::time::Duration;

use crate::exec::Outcome;
use crate::rng::Rng;
use crate::targets::{by_name, Target};

#[derive(Clone, Debug)]
pub enum Job {
    Gen {
        target: &'static str,
        seed: u64,
        index: u64,
    },
    File {
        target: &'static str,
        path: PathBuf,
    },
}

impl Job {
    pub fn target(&self) -> &'static Target {
        let n = match self {
            Job::Gen { target, .. } | Job::File { target, .. } => target,
        };
        by_name(n).expect("known target")
    }

    fn line(&self) -> String {
        match self {
            Job::Gen {
                target,
                seed,
                index,
            } => format!("G\t{target}\t{seed}\t{index}"),
            Job::File { target, path } => format!("F\t{target}\t{}", path.display()),
        }
    }
}

/// The input of `index` in a campaign: a pure function of its arguments.
pub fn generate(target: &Target, seed: u64, index: u64) -> Vec<u8> {
    let mut rng = Rng::for_input(seed, target.name, index);
    (target.generate)(&mut rng)
}

// ---------------------------------------------------------------- worker

/// `cs-fuzz worker`: answer jobs from stdin until it closes. Each job runs
/// on a thread with the main thread's usual stack (8 MiB), so a stack
/// overflow is found where the browser would hit it.
pub fn worker() {
    crate::exec::install_hook();
    cs_mem::set_limit(cs_mem::DEFAULT_LIMIT);
    let stdin = std::io::stdin();
    let mut out = std::io::stdout().lock();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        let f: Vec<&str> = line.split('\t').collect();
        let job = match f.as_slice() {
            ["G", t, seed, index] => by_name(t)
                .and_then(|t| Some((t, generate(t, seed.parse().ok()?, index.parse().ok()?)))),
            ["F", t, path] => by_name(t).and_then(|t| Some((t, std::fs::read(path).ok()?))),
            _ => None,
        };
        let outcome = match job {
            Some((t, input)) => {
                let r = std::thread::Builder::new()
                    .stack_size(8 << 20)
                    .spawn(move || {
                        kelp::stack::set_limit(6 << 20);
                        crate::exec::run(t, &input)
                    })
                    .expect("spawn")
                    .join();
                r.unwrap_or_else(|_| Outcome::Panic("?".into(), "worker thread".into()))
            }
            None => Outcome::Crash(format!("bad job {line:?}")),
        };
        let _ = writeln!(out, "R\t{}", outcome.encode());
        let _ = out.flush();
    }
}

// ------------------------------------------------------------ supervisor

struct Proc {
    child: Child,
    stdin: ChildStdin,
    lines: mpsc::Receiver<String>,
}

fn spawn(exe: &Path) -> std::io::Result<Proc> {
    // a memory cap, so a runaway input aborts its worker, not the machine
    let mut child = Command::new("sh")
        .arg("-c")
        .arg("ulimit -v 6291456 2>/dev/null; exec \"$0\" worker")
        .arg(exe)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let stdin = child.stdin.take().expect("stdin");
    let stdout = child.stdout.take().expect("stdout");
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        for l in BufReader::new(stdout).lines() {
            let Ok(l) = l else { break };
            if tx.send(l).is_err() {
                break;
            }
        }
    });
    Ok(Proc {
        child,
        stdin,
        lines: rx,
    })
}

fn death(child: &mut Child) -> String {
    use std::os::unix::process::ExitStatusExt;
    match child.wait() {
        Ok(s) => match (s.signal(), s.code()) {
            (Some(6), _) => {
                "abort (SIGABRT: a stack overflow, or an allocation that failed)".into()
            }
            (Some(11), _) => "segmentation fault (SIGSEGV)".into(),
            (Some(n), _) => format!("signal {n}"),
            (None, Some(c)) => format!("exit code {c}"),
            _ => "exited".into(),
        },
        Err(e) => format!("lost: {e}"),
    }
}

/// Run `jobs` on `workers` worker processes; outcomes come back in job
/// order. `progress` is called with each finished job's number.
pub fn run(
    exe: &Path,
    jobs: &[Job],
    workers: usize,
    timeout: Duration,
    progress: &(dyn Fn(usize) + Sync),
) -> Vec<Outcome> {
    let next = AtomicUsize::new(0);
    let results: Mutex<Vec<Option<Outcome>>> = Mutex::new(vec![None; jobs.len()]);
    std::thread::scope(|s| {
        for _ in 0..workers.max(1) {
            s.spawn(|| {
                let mut w: Option<Proc> = None;
                loop {
                    let i = next.fetch_add(1, Ordering::SeqCst);
                    if i >= jobs.len() {
                        break;
                    }
                    let outcome = one(exe, &mut w, &jobs[i], timeout);
                    results.lock().unwrap()[i] = Some(outcome);
                    progress(i);
                }
                if let Some(mut p) = w {
                    drop(p.stdin);
                    let _ = p.child.wait();
                }
            });
        }
    });
    let r = results.into_inner().unwrap();
    r.into_iter()
        .map(|o| o.unwrap_or(Outcome::Crash("not run".into())))
        .collect()
}

fn one(exe: &Path, w: &mut Option<Proc>, job: &Job, timeout: Duration) -> Outcome {
    for _attempt in 0..2 {
        if w.is_none() {
            match spawn(exe) {
                Ok(p) => *w = Some(p),
                Err(e) => return Outcome::Crash(format!("could not start a worker: {e}")),
            }
        }
        let p = w.as_mut().expect("worker");
        if writeln!(p.stdin, "{}", job.line())
            .and_then(|_| p.stdin.flush())
            .is_err()
        {
            // it died after its last job: start another and try once more
            let mut dead = w.take().expect("worker");
            let _ = death(&mut dead.child);
            continue;
        }
        return match p.lines.recv_timeout(timeout) {
            Ok(line) => Outcome::decode(line.strip_prefix("R\t").unwrap_or(&line)),
            Err(mpsc::RecvTimeoutError::Timeout) => {
                let mut dead = w.take().expect("worker");
                let _ = dead.child.kill();
                let _ = dead.child.wait();
                Outcome::Hang
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                let mut dead = w.take().expect("worker");
                Outcome::Crash(death(&mut dead.child))
            }
        };
    }
    Outcome::Crash("the worker dies before reading a job".into())
}

/// Run one file through a target in a worker, for the minimiser.
pub fn run_file(exe: &Path, target: &'static str, data: &[u8], timeout: Duration) -> Outcome {
    static N: AtomicUsize = AtomicUsize::new(0);
    let path = std::env::temp_dir().join(format!(
        "cs-fuzz-min-{}-{}.in",
        std::process::id(),
        N.fetch_add(1, Ordering::SeqCst)
    ));
    if std::fs::write(&path, data).is_err() {
        return Outcome::Crash("could not write a temporary file".into());
    }
    let out = run(
        exe,
        &[Job::File {
            target,
            path: path.clone(),
        }],
        1,
        timeout,
        &|_| {},
    );
    let _ = std::fs::remove_file(&path);
    out.into_iter().next().unwrap_or(Outcome::Hang)
}

/// This executable, which the workers run.
pub fn exe() -> PathBuf {
    std::env::current_exe().expect("current exe")
}
