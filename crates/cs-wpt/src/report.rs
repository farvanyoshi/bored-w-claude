//! The score, the baseline and what dropped below it.

use std::collections::BTreeMap;

use crate::protocol::Outcome;

/// The areas run by default, one per standard.
pub const AREAS: [(&str, &str); 5] = [
    ("DOM", "dom"),
    ("Shadow DOM", "shadow-dom"),
    ("Flexbox", "css/css-flexbox"),
    ("Grid", "css/css-grid"),
    ("Fetch", "fetch"),
];

/// Test name to outcome.
pub type Results = BTreeMap<String, Outcome>;

#[derive(Default)]
struct Counts {
    tests: usize,
    complete: usize,
    subtests: u64,
    passed: u64,
}

impl Counts {
    fn add(&mut self, o: &Outcome) {
        self.tests += 1;
        self.complete += usize::from(o.complete());
        self.subtests += u64::from(o.total);
        self.passed += u64::from(o.passed);
    }

    /// The share of each test passed, averaged, so that one file with
    /// thousands of subtests does not decide the score.
    fn score(results: &Results, dir: &str) -> (Counts, f64) {
        let mut c = Counts::default();
        let mut sum = 0.0;
        for (_, o) in in_dir(results, dir) {
            c.add(o);
            sum += f64::from(o.passed) / f64::from(o.total.max(1));
        }
        let score = 100.0 * sum / c.tests.max(1) as f64;
        (c, score)
    }
}

fn in_dir<'a>(results: &'a Results, dir: &str) -> impl Iterator<Item = (&'a String, &'a Outcome)> {
    let prefix = format!("{dir}/");
    results
        .iter()
        .filter(move |(name, _)| name.starts_with(&prefix))
}

/// A Markdown table: one row per area.
pub fn table(results: &Results) -> String {
    let mut out = String::from(
        "| Standard | Score | Tests passing fully | Subtests passing |\n|---|---|---|---|\n",
    );
    for (title, dir) in AREAS {
        let (c, score) = Counts::score(results, dir);
        if c.tests > 0 {
            out.push_str(&format!(
                "| {title} (`{dir}`) | {score:.1}% | {} of {} | {} of {} |\n",
                c.complete, c.tests, c.passed, c.subtests
            ));
        }
    }
    out
}

/// The runner stopped the test: how far it got depends on the machine.
fn cut_off(o: &Outcome) -> bool {
    o.message.split(" | ").next() == Some("timeout") || o.message.starts_with("timeout: worker")
}

/// One line per test that passes anything, leaving out those cut off.
pub fn baseline(results: &Results) -> String {
    let mut out = String::from("# test\tsubtests passed (written by `wpt --write-baseline`)\n");
    for (name, o) in results {
        if o.passed > 0 && !cut_off(o) {
            out.push_str(&format!("{name}\t{}\n", o.passed));
        }
    }
    out
}

pub fn parse_baseline(text: &str) -> Result<BTreeMap<String, u32>, String> {
    text.lines()
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(|l| {
            let (name, passed) = l
                .split_once('\t')
                .ok_or(format!("bad baseline line: {l}"))?;
            let passed = passed
                .parse()
                .map_err(|_| format!("bad baseline line: {l}"))?;
            Ok((name.to_string(), passed))
        })
        .collect()
}

/// Tests that pass less than the baseline says. `selected` says whether a
/// test was meant to run at all (a run may be narrowed by a filter).
pub fn regressions(
    results: &Results,
    baseline: &BTreeMap<String, u32>,
    selected: impl Fn(&str) -> bool,
) -> Vec<(String, u32, u32)> {
    baseline
        .iter()
        .filter(|(name, _)| selected(name))
        .filter_map(|(name, &want)| {
            let got = results.get(name).map_or(0, |o| o.passed);
            (got < want).then(|| (name.clone(), got, want))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn baseline_round_trip_and_drops() {
        let mut results = Results::new();
        results.insert("dom/a.html".into(), Outcome::pass());
        results.insert("dom/b.html".into(), Outcome::fail("no".into()));
        let mut slow = Outcome::fail("timeout".into());
        (slow.passed, slow.total) = (3, 4);
        assert!(cut_off(&slow) && !cut_off(&Outcome::fail("no".into())));
        let base = parse_baseline(&baseline(&results)).unwrap();
        assert!(regressions(&results, &base, |_| true).is_empty());
        results.insert("dom/a.html".into(), Outcome::fail("broke".into()));
        assert_eq!(
            regressions(&results, &base, |_| true),
            [("dom/a.html".to_string(), 0, 1)]
        );
        assert!(regressions(&results, &base, |_| false).is_empty());
        assert!(table(&results).contains("| 0.0% | 0 of 2 |"));
    }
}
