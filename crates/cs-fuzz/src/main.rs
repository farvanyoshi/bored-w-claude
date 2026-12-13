//! The `cs-fuzz` command line.

use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use cs_fuzz::campaign::{self, Campaign};
use cs_fuzz::minimize::minimize;
use cs_fuzz::targets::{by_name, Target, TARGETS};
use cs_fuzz::{corpus, pool};

#[global_allocator]
static ALLOC: cs_mem::Counting = cs_mem::Counting;

const USAGE: &str = "cs-fuzz: deterministic fuzzer

usage:
  cs-fuzz run [--seed N] [--iters N] [--targets a,b] [--jobs N]
              [--timeout SECS] [--out DIR] [--no-minimize]
  cs-fuzz replay [--jobs N] [--timeout SECS]
  cs-fuzz min TARGET FILE [-o OUT]
  cs-fuzz show TARGET SEED INDEX
  cs-fuzz try TARGET FILE
  cs-fuzz list
";

struct Opts {
    seed: u64,
    iters: u64,
    targets: Vec<&'static Target>,
    jobs: usize,
    timeout: u64,
    out: PathBuf,
    minimize: bool,
    output: Option<PathBuf>,
    rest: Vec<String>,
}

fn parse(args: &[String]) -> Result<Opts, String> {
    let mut o = Opts {
        seed: 1,
        iters: 1000,
        targets: TARGETS.iter().collect(),
        jobs: std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(2),
        timeout: 20,
        out: PathBuf::from("target/fuzz"),
        minimize: true,
        output: None,
        rest: vec![],
    };
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let mut value = |name: &str| it.next().cloned().ok_or(format!("{name} needs a value"));
        let num = |s: String| s.parse::<u64>().map_err(|_| format!("not a number: {s}"));
        match a.as_str() {
            "--seed" => o.seed = num(value(a)?)?,
            "--iters" => o.iters = num(value(a)?)?,
            "--jobs" => o.jobs = num(value(a)?)? as usize,
            "--timeout" => o.timeout = num(value(a)?)?,
            "--out" => o.out = PathBuf::from(value(a)?),
            "-o" => o.output = Some(PathBuf::from(value(a)?)),
            "--no-minimize" => o.minimize = false,
            "--targets" => {
                o.targets = value(a)?
                    .split(',')
                    .map(|n| by_name(n).ok_or(format!("no such target: {n}")))
                    .collect::<Result<_, _>>()?;
            }
            s if s.starts_with("--") => return Err(format!("unknown option {s}")),
            _ => o.rest.push(a.clone()),
        }
    }
    Ok(o)
}

fn target(name: &str) -> Result<&'static Target, String> {
    by_name(name).ok_or(format!("no such target: {name}"))
}

fn go(args: &[String]) -> Result<ExitCode, String> {
    let Some(cmd) = args.first() else {
        print!("{USAGE}");
        return Ok(ExitCode::SUCCESS);
    };
    let o = parse(&args[1..])?;
    let exe = pool::exe();
    let timeout = Duration::from_secs(o.timeout);
    match cmd.as_str() {
        "run" => {
            let c = Campaign {
                seed: o.seed,
                iters: o.iters,
                targets: o.targets,
                workers: o.jobs,
                timeout,
                out: o.out,
                minimize: o.minimize,
            };
            let r = campaign::run(&c, &exe);
            print!("{}", r.log);
            Ok(if r.findings.is_empty() {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            })
        }
        "replay" => {
            let r = corpus::replay(&exe, o.jobs, timeout);
            print!("{}", r.report());
            Ok(if r.ok() {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            })
        }
        "min" => {
            let [t, file] = o.rest.as_slice() else {
                return Err("usage: min TARGET FILE [-o OUT]".into());
            };
            let t = target(t)?;
            let input = std::fs::read(file).map_err(|e| format!("{file}: {e}"))?;
            let first = pool::run_file(&exe, t.name, &input, timeout);
            if first.is_ok() {
                return Err("the input does not fail".into());
            }
            let sig = first.signature();
            let small = minimize(&input, 2000, &mut |c| {
                pool::run_file(&exe, t.name, c, timeout).signature() == sig
            });
            let out = o
                .output
                .unwrap_or_else(|| PathBuf::from(format!("{file}.min")));
            std::fs::write(&out, &small).map_err(|e| format!("{}: {e}", out.display()))?;
            println!(
                "{} -> {} bytes, {}: {sig}",
                input.len(),
                small.len(),
                out.display()
            );
            Ok(ExitCode::SUCCESS)
        }
        "show" => {
            let [t, seed, index] = o.rest.as_slice() else {
                return Err("usage: show TARGET SEED INDEX".into());
            };
            let t = target(t)?;
            let seed = seed.parse().map_err(|_| "bad seed")?;
            let index = index.parse().map_err(|_| "bad index")?;
            std::io::stdout()
                .write_all(&pool::generate(t, seed, index))
                .map_err(|e| e.to_string())?;
            Ok(ExitCode::SUCCESS)
        }
        "try" => {
            let [t, file] = o.rest.as_slice() else {
                return Err("usage: try TARGET FILE".into());
            };
            let t = target(t)?;
            let input = std::fs::read(file).map_err(|e| format!("{file}: {e}"))?;
            let r = pool::run_file(&exe, t.name, &input, timeout);
            println!("{}", r.describe());
            Ok(if r.is_ok() {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            })
        }
        "list" => {
            for t in TARGETS {
                println!("{:<10} {}", t.name, t.about);
            }
            Ok(ExitCode::SUCCESS)
        }
        "worker" => {
            pool::worker();
            Ok(ExitCode::SUCCESS)
        }
        "help" | "--help" | "-h" => {
            print!("{USAGE}");
            Ok(ExitCode::SUCCESS)
        }
        other => Err(format!("unknown command {other}\n\n{USAGE}")),
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match go(&args) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("cs-fuzz: {e}");
            ExitCode::from(2)
        }
    }
}
