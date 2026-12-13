//! The regression corpus: inputs that once failed, replayed on every test
//! run. `corpus/<target>/*.in` must come out Ok, except the files listed
//! in `corpus/known.tsv` (`target/file.in`, signature, reason), which must
//! still fail with that signature.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::exec::Outcome;
use crate::pool::{self, Job};
use crate::targets::{by_name, repo};

pub fn dir() -> PathBuf {
    repo().join("crates/cs-fuzz/corpus")
}

pub struct ReplayReport {
    pub files: usize,
    /// Files that failed, or failed differently than known.
    pub unexpected: Vec<(String, Outcome)>,
    /// Known files that no longer fail, or no longer exist.
    pub stale: Vec<String>,
    pub errors: Vec<String>,
}

impl ReplayReport {
    pub fn ok(&self) -> bool {
        self.unexpected.is_empty() && self.stale.is_empty() && self.errors.is_empty()
    }

    pub fn report(&self) -> String {
        let mut s = format!("corpus: {} files\n", self.files);
        for (f, o) in &self.unexpected {
            s += &format!("unexpected {f}: {}\n", o.describe());
        }
        for f in &self.stale {
            s += &format!("stale {f}: listed in known.tsv but it no longer fails or exists\n");
        }
        for e in &self.errors {
            s += &format!("error: {e}\n");
        }
        s += if self.ok() { "ok\n" } else { "FAILED\n" };
        s
    }
}

/// Replay every corpus file in workers.
pub fn replay(exe: &Path, workers: usize, timeout: Duration) -> ReplayReport {
    let root = dir();
    let mut r = ReplayReport {
        files: 0,
        unexpected: vec![],
        stale: vec![],
        errors: vec![],
    };
    let mut known: BTreeMap<String, String> = BTreeMap::new();
    if let Ok(text) = std::fs::read_to_string(root.join("known.tsv")) {
        for (n, line) in text.lines().enumerate() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let f: Vec<&str> = line.splitn(3, '\t').collect();
            if f.len() < 3 {
                r.errors.push(format!(
                    "known.tsv line {}: want file, signature, reason",
                    n + 1
                ));
                continue;
            }
            known.insert(f[0].to_string(), f[1].to_string());
        }
    }
    let mut names = Vec::new();
    let mut jobs = Vec::new();
    let mut dirs: Vec<PathBuf> = match std::fs::read_dir(&root) {
        Ok(rd) => rd
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.is_dir())
            .collect(),
        Err(e) => {
            r.errors
                .push(format!("cannot read {}: {e}", root.display()));
            return r;
        }
    };
    dirs.sort();
    for d in dirs {
        let tname = d
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_string();
        let Some(t) = by_name(&tname) else {
            r.errors.push(format!("corpus/{tname}: no such target"));
            continue;
        };
        let mut files: Vec<PathBuf> = std::fs::read_dir(&d)
            .map(|rd| rd.filter_map(|e| e.ok().map(|e| e.path())).collect())
            .unwrap_or_default();
        files.sort();
        for p in files {
            if p.extension().and_then(|e| e.to_str()) != Some("in") {
                continue;
            }
            let fname = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
            names.push(format!("{tname}/{fname}"));
            jobs.push(Job::File {
                target: t.name,
                path: p,
            });
        }
    }
    r.files = jobs.len();
    let outcomes = pool::run(exe, &jobs, workers, timeout, &|_| {});
    for (name, o) in names.iter().zip(outcomes) {
        match known.get(name) {
            None if !o.is_ok() => r.unexpected.push((name.clone(), o)),
            None => {}
            Some(_) if o.is_ok() => r.stale.push(name.clone()),
            Some(sig) if *sig != o.signature() => r.unexpected.push((name.clone(), o)),
            Some(_) => {}
        }
    }
    for k in known.keys() {
        if !names.contains(k) {
            r.stale.push(k.clone());
        }
    }
    r
}
