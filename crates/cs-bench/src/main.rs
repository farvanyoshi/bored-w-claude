//! `cs-bench`: run the benchmarks, record the counter baseline, check
//! against it. See `BENCHMARKS.md`.

use std::path::PathBuf;
use std::process::ExitCode;

use cs_bench::{baseline_of, check, default_baseline_path, json, run, table, workloads};

const USAGE: &str = "usage:
  cs-bench run [FILTER] [--samples N]   time every benchmark (default 10 samples) and print counters
  cs-bench record [FILTER] [--baseline FILE]
                                        write the counters to bench/baseline.json
  cs-bench check [FILTER] [--baseline FILE] [--samples N]
                                        compare counters with the baseline (default 2 samples)
  cs-bench list                         print the benchmark names";

struct Args {
    command: String,
    filter: String,
    samples: Option<usize>,
    baseline: PathBuf,
}

fn parse(args: &[String]) -> Result<Args, String> {
    let mut it = args.iter();
    let command = it.next().ok_or("missing command")?.clone();
    let mut a = Args {
        command,
        filter: String::new(),
        samples: None,
        baseline: default_baseline_path(),
    };
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--samples" => {
                let n = it.next().ok_or("--samples needs a number")?;
                let n = n.parse().map_err(|_| format!("bad sample count {n:?}"))?;
                a.samples = Some(n);
            }
            "--baseline" => a.baseline = PathBuf::from(it.next().ok_or("--baseline needs a file")?),
            f if !f.starts_with('-') => a.filter = f.to_string(),
            other => return Err(format!("unknown option {other}")),
        }
    }
    Ok(a)
}

fn go(a: &Args) -> Result<bool, String> {
    match a.command.as_str() {
        "list" => {
            for b in workloads::all() {
                println!("{}", b.name);
            }
            Ok(true)
        }
        "run" => {
            let measures = run(&a.filter, a.samples.unwrap_or(10), true)?;
            print!("{}", table(&measures));
            Ok(true)
        }
        "record" => {
            if !a.filter.is_empty() {
                return Err("record writes the whole baseline: no filter".into());
            }
            let measures = run("", 2, false)?;
            let text = json::write(&baseline_of(&measures));
            std::fs::write(&a.baseline, text)
                .map_err(|e| format!("{}: {e}", a.baseline.display()))?;
            println!(
                "recorded {} benchmarks in {}",
                measures.len(),
                a.baseline.display()
            );
            Ok(true)
        }
        "check" => {
            let (report, measures) = check(&a.baseline, &a.filter, a.samples.unwrap_or(2))?;
            print!("{}", table(&measures));
            println!();
            for line in &report.lines {
                println!("{line}");
            }
            if !report.ok() {
                println!(
                    "{} counter(s) over the baseline. If the change is meant, run `cargo run --release -p cs-bench -- record` and commit bench/baseline.json.",
                    report.failures
                );
            } else if report.improvements > 0 {
                println!(
                    "ok, but {} counter(s) fell by more than 2%: re-record the baseline (`cs-bench record`).",
                    report.improvements
                );
            } else {
                println!("ok: all counters within 2% of the baseline");
            }
            Ok(report.ok())
        }
        other => Err(format!("unknown command {other}")),
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let parsed = match parse(&args) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("cs-bench: {e}\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    match go(&parsed) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(e) => {
            eprintln!("cs-bench: {e}");
            ExitCode::from(2)
        }
    }
}
