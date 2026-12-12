//! # cs-bench: benchmarks with deterministic counters (audit A3)
//!
//! Every benchmark does a fixed amount of work on generated input and
//! reports two kinds of numbers:
//!
//! * **counters**: work done (JavaScript steps, collections, nodes styled,
//!   boxes built…), read from the engine crates. Two runs give identical
//!   counters, on any machine, so CI gates on them ([`check`]);
//! * **wall time**: min, median and median absolute deviation over N
//!   samples ([`Timing`]). Informational only.
//!
//! * [`workloads`]: the benchmark list
//! * [`gen`] and [`font`]: generated inputs and the built-in font
//! * [`json`]: reading and writing `bench/baseline.json`
//!
//! See `BENCHMARKS.md`.

pub mod font;
pub mod gen;
pub mod json;
pub mod workloads;

use std::collections::BTreeMap;
use std::time::Instant;

pub use json::Baseline;

/// Counter name → value, for one run of one benchmark.
pub type Counters = BTreeMap<String, u64>;

/// One run of a prepared benchmark: does the work, returns the counters.
pub type Job = Box<dyn FnMut() -> Result<Counters, String>>;

/// A named benchmark. `prepare` builds the input (not timed) and returns
/// the job that is timed.
pub struct Bench {
    pub name: String,
    pub prepare: Box<dyn Fn() -> Result<Job, String>>,
}

/// Allowed rise of a counter over the baseline, in percent.
pub const TOLERANCE_PERCENT: u64 = 2;

/// Wall-time statistics of one benchmark, in milliseconds.
#[derive(Clone, Debug)]
pub struct Timing {
    pub min: f64,
    pub median: f64,
    /// Median absolute deviation from the median.
    pub mad: f64,
}

impl Timing {
    pub fn of(samples_ms: &[f64]) -> Timing {
        let median = median(samples_ms);
        let devs: Vec<f64> = samples_ms.iter().map(|s| (s - median).abs()).collect();
        Timing {
            min: samples_ms.iter().copied().fold(f64::INFINITY, f64::min),
            median,
            mad: self::median(&devs),
        }
    }
}

fn median(v: &[f64]) -> f64 {
    if v.is_empty() {
        return 0.0;
    }
    let mut s = v.to_vec();
    s.sort_by(|a, b| a.total_cmp(b));
    let n = s.len();
    if n % 2 == 1 {
        s[n / 2]
    } else {
        (s[n / 2 - 1] + s[n / 2]) / 2.0
    }
}

/// The result of running one benchmark.
#[derive(Clone, Debug)]
pub struct Measure {
    pub name: String,
    pub timing: Timing,
    pub counters: Counters,
}

/// Run `bench`: prepare, optionally warm up once, then take `samples`
/// timed runs. Every run must report the same counters; a difference is an
/// error (the determinism gate).
pub fn measure(bench: &Bench, samples: usize, warmup: bool) -> Result<Measure, String> {
    let fail = |e: String| format!("{}: {e}", bench.name);
    let mut job = (bench.prepare)().map_err(fail)?;
    let mut reference: Option<Counters> = None;
    if warmup {
        reference = Some(job().map_err(fail)?);
    }
    let mut times = Vec::new();
    for i in 0..samples.max(1) {
        let start = Instant::now();
        let counters = job().map_err(fail)?;
        times.push(start.elapsed().as_secs_f64() * 1000.0);
        match &reference {
            None => reference = Some(counters),
            Some(r) if *r != counters => {
                return Err(format!(
                    "{}: counters differ between runs (sample {i}): {}",
                    bench.name,
                    describe_difference(r, &counters)
                ))
            }
            Some(_) => {}
        }
    }
    Ok(Measure {
        name: bench.name.clone(),
        timing: Timing::of(&times),
        counters: reference.unwrap_or_default(),
    })
}

fn describe_difference(a: &Counters, b: &Counters) -> String {
    let mut parts = Vec::new();
    for (k, v) in a {
        if b.get(k) != Some(v) {
            parts.push(format!("{k}: {v} then {:?}", b.get(k)));
        }
    }
    for k in b.keys().filter(|k| !a.contains_key(*k)) {
        parts.push(format!("{k}: new in the second run"));
    }
    parts.join(", ")
}

/// Run `f` on a thread with a big stack: deep documents recurse in layout,
/// and test threads have only 2 MB.
pub fn on_big_stack<T: Send + 'static>(
    f: impl FnOnce() -> T + Send + 'static,
) -> Result<T, String> {
    std::thread::Builder::new()
        .name("cs-bench".into())
        .stack_size(256 << 20)
        .spawn(f)
        .map_err(|e| format!("cannot start the benchmark thread: {e}"))?
        .join()
        .map_err(|_| "the benchmark thread panicked".to_string())
}

/// Run every benchmark whose name contains `filter` (all when empty).
pub fn run(filter: &str, samples: usize, warmup: bool) -> Result<Vec<Measure>, String> {
    let filter = filter.to_string();
    on_big_stack(move || {
        let benches: Vec<Bench> = workloads::all()
            .into_iter()
            .filter(|b| b.name.contains(&filter))
            .collect();
        if benches.is_empty() {
            return Err(format!("no benchmark matches {filter:?}"));
        }
        benches
            .iter()
            .map(|b| measure(b, samples, warmup))
            .collect()
    })?
}

/// The counters of `measures`, in the baseline's shape.
pub fn baseline_of(measures: &[Measure]) -> Baseline {
    measures
        .iter()
        .map(|m| (m.name.clone(), m.counters.clone()))
        .collect()
}

/// What [`compare`] found.
#[derive(Debug, Default)]
pub struct Report {
    /// One line per benchmark and counter that changed or is missing.
    pub lines: Vec<String>,
    /// Problems that fail the check.
    pub failures: usize,
    /// Counters that fell by more than the tolerance (the baseline should
    /// be re-recorded).
    pub improvements: usize,
}

impl Report {
    pub fn ok(&self) -> bool {
        self.failures == 0
    }
}

/// Compare `current` counters with the `baseline`. A counter more than
/// [`TOLERANCE_PERCENT`] above its baseline fails; one that fell by more
/// than that passes but is reported; a benchmark or counter on only one
/// side fails.
pub fn compare(baseline: &Baseline, current: &Baseline) -> Report {
    let mut r = Report::default();
    let fail = |r: &mut Report, line: String| {
        r.failures += 1;
        r.lines.push(format!("FAIL  {line}"));
    };
    for (name, base) in baseline {
        let Some(cur) = current.get(name) else {
            fail(&mut r, format!("{name}: in the baseline but not run"));
            continue;
        };
        for (k, &b) in base {
            let Some(&c) = cur.get(k) else {
                fail(
                    &mut r,
                    format!("{name} {k}: in the baseline but not reported"),
                );
                continue;
            };
            let (c128, b128, tol) = (c as u128, b as u128, TOLERANCE_PERCENT as u128);
            if c128 * 100 > b128 * (100 + tol) {
                fail(
                    &mut r,
                    format!("{name} {k}: {b} -> {c} ({})", percent(b, c)),
                );
            } else if c128 * 100 < b128 * (100 - tol) {
                r.improvements += 1;
                r.lines
                    .push(format!("down  {name} {k}: {b} -> {c} ({})", percent(b, c)));
            }
        }
        for k in cur.keys().filter(|k| !base.contains_key(*k)) {
            fail(
                &mut r,
                format!("{name} {k}: reported but not in the baseline"),
            );
        }
    }
    for name in current.keys().filter(|n| !baseline.contains_key(*n)) {
        fail(&mut r, format!("{name}: run but not in the baseline"));
    }
    r
}

fn percent(base: u64, cur: u64) -> String {
    if base == 0 {
        return "from 0".into();
    }
    format!("{:+.1}%", (cur as f64 - base as f64) * 100.0 / base as f64)
}

/// Where `bench/baseline.json` is, from the repository root.
pub fn default_baseline_path() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../bench/baseline.json")
}

/// Run the benchmarks matching `filter` and compare their counters with the
/// baseline file. With a filter only the baseline's matching entries count.
pub fn check(
    path: &std::path::Path,
    filter: &str,
    samples: usize,
) -> Result<(Report, Vec<Measure>), String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut baseline = json::parse(&text)?;
    baseline.retain(|name, _| name.contains(filter));
    let measures = run(filter, samples, false)?;
    let report = compare(&baseline, &baseline_of(&measures));
    Ok((report, measures))
}

/// The table `cs-bench run` prints.
pub fn table(measures: &[Measure]) -> String {
    let width = measures
        .iter()
        .map(|m| m.name.len())
        .max()
        .unwrap_or(5)
        .max(5);
    let mut out = format!(
        "{:<width$}  {:>9}  {:>9}  {:>8}  counters\n",
        "bench", "min ms", "median ms", "MAD ms"
    );
    for m in measures {
        let counters: Vec<String> = m.counters.iter().map(|(k, v)| format!("{k}={v}")).collect();
        out.push_str(&format!(
            "{:<width$}  {:>9.2}  {:>9.2}  {:>8.2}  {}\n",
            m.name,
            m.timing.min,
            m.timing.median,
            m.timing.mad,
            counters.join(" ")
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn one(name: &str, k: &str, v: u64) -> Baseline {
        let mut b = Baseline::new();
        b.entry(name.into()).or_default().insert(k.into(), v);
        b
    }

    #[test]
    fn timing_statistics() {
        let t = Timing::of(&[5.0, 1.0, 3.0, 9.0, 3.0]);
        assert_eq!((t.min, t.median, t.mad), (1.0, 3.0, 2.0));
        assert_eq!(Timing::of(&[1.0, 2.0]).median, 1.5);
    }

    #[test]
    fn tolerance_is_two_percent() {
        let base = one("b", "c", 1000);
        assert!(compare(&base, &one("b", "c", 1020)).ok());
        assert!(!compare(&base, &one("b", "c", 1021)).ok());
        let down = compare(&base, &one("b", "c", 979));
        assert!(down.ok() && down.improvements == 1);
        assert_eq!(compare(&base, &one("b", "c", 980)).improvements, 0);
        assert!(!compare(&one("b", "c", 0), &one("b", "c", 1)).ok());
    }

    #[test]
    fn missing_and_extra_fail() {
        let base = one("b", "c", 5);
        assert!(!compare(&base, &one("other", "c", 5)).ok());
        assert!(!compare(&base, &one("b", "d", 5)).ok());
        let mut two = base.clone();
        two.insert("extra".into(), Counters::new());
        assert!(!compare(&base, &two).ok());
    }
}
