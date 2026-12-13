//! The counter gate and the determinism check (audit A3).

use cs_bench::{baseline_of, check, default_baseline_path, run};

/// Every counter is within 2% of `bench/baseline.json`, and no benchmark or
/// counter is missing or extra. When a change moves counters on purpose, run
/// `cargo run --release -p cs-bench -- record` and commit the baseline.
#[test]
fn counters_match_the_baseline() {
    // collecting every N allocations changes the collection counters of the
    // page benchmarks, by design
    if std::env::var_os("KELP_GC_STRESS").is_some() {
        eprintln!("KELP_GC_STRESS is set: counters not checked");
        return;
    }
    let (report, _) = check(&default_baseline_path(), "", 2).expect("the benchmarks run");
    for line in &report.lines {
        eprintln!("{line}");
    }
    assert!(
        report.ok(),
        "{} counter(s) moved: run `cargo run --release -p cs-bench -- record` if that is intended",
        report.failures
    );
    if report.improvements > 0 {
        eprintln!(
            "{} counter(s) fell by more than 2%: re-record the baseline",
            report.improvements
        );
    }
}

/// Two separate runs report identical counters.
#[test]
fn two_runs_give_identical_counters() {
    let a = baseline_of(&run("", 1, false).expect("first run"));
    let b = baseline_of(&run("", 1, false).expect("second run"));
    assert_eq!(a, b);
    assert!(a.len() >= 15, "only {} benchmarks", a.len());
}
