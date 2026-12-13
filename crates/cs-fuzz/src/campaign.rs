//! A campaign: many generated inputs over many targets, one log.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use crate::exec::Outcome;
use crate::minimize::minimize;
use crate::pool::{self, Job};
use crate::rng::fnv;
use crate::targets::Target;

pub struct Campaign {
    pub seed: u64,
    pub iters: u64,
    pub targets: Vec<&'static Target>,
    pub workers: usize,
    pub timeout: Duration,
    pub out: PathBuf,
    pub minimize: bool,
}

/// One input that did not come out Ok.
pub struct Finding {
    pub target: &'static str,
    pub index: u64,
    pub outcome: Outcome,
}

pub struct Report {
    pub log: String,
    pub inputs: u64,
    pub findings: Vec<Finding>,
}

/// How many inputs a target gets for `iters` iterations.
pub fn inputs_for(t: &Target, iters: u64) -> u64 {
    (iters * t.weight / 10).max(1)
}

/// A file-name part from a signature.
fn slug(sig: &str) -> String {
    sig.chars()
        .take(60)
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect()
}

/// `pool::generate` with a panic in the generator caught: an error, not a
/// campaign abort.
fn generate_safely(t: &Target, seed: u64, index: u64) -> Result<Vec<u8>, String> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        pool::generate(t, seed, index)
    }))
    .map_err(|payload| {
        payload
            .downcast_ref::<&str>()
            .map(|s| s.to_string())
            .or_else(|| payload.downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "generator panicked".into())
    })
}

pub fn run(c: &Campaign, exe: &Path) -> Report {
    let mut jobs = Vec::new();
    // per target: (inputs, digest, the job of each input or None when its
    // generator panicked, so it has no input to run)
    let mut digests: Vec<(u64, u64, Vec<Option<usize>>)> = Vec::new();
    for t in &c.targets {
        let n = inputs_for(t, c.iters);
        let mut d = 0xcbf2_9ce4_8422_2325u64;
        let mut slots = Vec::new();
        for index in 0..n {
            match generate_safely(t, c.seed, index) {
                Ok(input) => {
                    d = fnv(&[d.to_le_bytes(), fnv(&input).to_le_bytes()].concat());
                    slots.push(Some(jobs.len()));
                    jobs.push(Job::Gen {
                        target: t.name,
                        seed: c.seed,
                        index,
                    });
                }
                Err(_) => {
                    d = fnv(&[d.to_le_bytes(), fnv(&[]).to_le_bytes()].concat());
                    slots.push(None);
                }
            }
        }
        digests.push((n, d, slots));
    }
    let total = jobs.len();
    let done = AtomicUsize::new(0);
    let step = (total / 20).max(1);
    let progress = |_: usize| {
        let n = done.fetch_add(1, Ordering::SeqCst) + 1;
        if n % step == 0 || n == total {
            eprintln!("cs-fuzz: {n}/{total} inputs");
        }
    };
    let outcomes = pool::run(exe, &jobs, c.workers, c.timeout, &progress);

    let mut findings = Vec::new();
    let mut log = format!("cs-fuzz: seed {}, {} iterations\n", c.seed, c.iters);
    for (t, (n, d, slots)) in c.targets.iter().zip(&digests) {
        let mut count = 0;
        for index in 0..*n {
            let o = match slots[index as usize] {
                Some(job) => outcomes[job].clone(),
                None => Outcome::Crash("generator panicked".into()),
            };
            if !o.is_ok() {
                count += 1;
                findings.push(Finding {
                    target: t.name,
                    index,
                    outcome: o,
                });
            }
        }
        let _ = writeln!(
            log,
            "{}: {n} inputs, digest {d:016x}, {count} findings",
            t.name
        );
    }
    for f in &findings {
        let _ = writeln!(
            log,
            "finding {} #{}: {}",
            f.target,
            f.index,
            f.outcome.describe()
        );
    }

    // distinct findings: the first of each (target, signature)
    let mut distinct: BTreeMap<(usize, String), &Finding> = BTreeMap::new();
    for f in &findings {
        let ti = c
            .targets
            .iter()
            .position(|t| t.name == f.target)
            .unwrap_or(0);
        distinct.entry((ti, f.outcome.signature())).or_insert(f);
    }
    let inputs = total as u64;
    let _ = writeln!(
        log,
        "total: {inputs} inputs, {} findings, {} distinct",
        findings.len(),
        distinct.len()
    );

    let _ = std::fs::create_dir_all(c.out.join("findings"));
    let _ = std::fs::write(c.out.join("log.txt"), &log);
    if !distinct.is_empty() {
        save(c, exe, &distinct);
    }
    Report {
        log,
        inputs,
        findings,
    }
}

fn save(c: &Campaign, exe: &Path, distinct: &BTreeMap<(usize, String), &Finding>) {
    let mut md = String::from("# cs-fuzz findings\n\n");
    let _ = writeln!(md, "Seed {}, {} iterations.\n", c.seed, c.iters);
    for ((_, sig), f) in distinct {
        let input = pool::generate(
            crate::targets::by_name(f.target).expect("target"),
            c.seed,
            f.index,
        );
        let base = format!("{}-{}", f.target, slug(sig));
        let _ = std::fs::write(c.out.join("findings").join(format!("{base}.in")), &input);
        let mut files = format!("`findings/{base}.in`");
        if c.minimize {
            let sig = sig.clone();
            let small = minimize(&input, 400, &mut |cand| {
                pool::run_file(exe, f.target, cand, c.timeout).signature() == sig
            });
            let _ = std::fs::write(
                c.out.join("findings").join(format!("{base}.min.in")),
                &small,
            );
            let _ = write!(files, ", `findings/{base}.min.in` ({} bytes)", small.len());
        }
        let _ = writeln!(md, "## {} #{}: {sig}\n", f.target, f.index);
        let _ = writeln!(md, "{}\n\nFiles: {files}\n", f.outcome.describe());
    }
    md.push_str(
        "## Reproduce\n\n```\ncs-fuzz show TARGET SEED INDEX > x.in\ncs-fuzz min TARGET x.in\n```\n",
    );
    let _ = std::fs::write(c.out.join("report.md"), md);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_panicking_generator_is_an_error_not_an_abort() {
        let boom = Target {
            name: "boom",
            about: "",
            weight: 10,
            generate: |_| panic!("generator bug"),
            run: |_| Ok(()),
        };
        assert!(generate_safely(&boom, 1, 0).is_err());

        let fine = Target {
            name: "fine",
            about: "",
            weight: 10,
            generate: |_| vec![1, 2],
            run: |_| Ok(()),
        };
        assert_eq!(generate_safely(&fine, 1, 0), Ok(vec![1, 2]));
    }
}
