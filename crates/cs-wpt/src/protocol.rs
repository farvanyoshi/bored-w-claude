//! What the supervisor and a worker say to each other: one line each way,
//! fields separated by tabs.

use std::time::Duration;

use crate::collect::{Kind, Ref};

#[derive(Debug, PartialEq)]
pub struct Job {
    pub kind: Kind,
    pub url: String,
    pub limit: Duration,
    pub fuzzy: (u8, u64),
    pub refs: Vec<Ref>,
}

impl Job {
    pub fn line(&self) -> String {
        let mut out = format!(
            "{}\t{}\t{}\t{}\t{}",
            self.kind.name(),
            self.url,
            self.limit.as_millis(),
            self.fuzzy.0,
            self.fuzzy.1
        );
        for (matching, path) in &self.refs {
            out.push('\t');
            out.push(if *matching { '=' } else { '!' });
            out.push_str(path);
        }
        out
    }

    pub fn parse(line: &str) -> Option<Job> {
        let mut f = line.split('\t');
        Some(Job {
            kind: Kind::parse(f.next()?)?,
            url: f.next()?.to_string(),
            limit: Duration::from_millis(f.next()?.parse().ok()?),
            fuzzy: (f.next()?.parse().ok()?, f.next()?.parse().ok()?),
            refs: f
                .filter_map(|r| {
                    let matching = r.starts_with('=');
                    Some((matching, r.get(1..)?.to_string()))
                })
                .collect(),
        })
    }
}

/// How one test went: subtests passed out of those that ran (a reftest or a
/// crash test is one subtest).
#[derive(Clone, Debug, PartialEq)]
pub struct Outcome {
    pub passed: u32,
    pub total: u32,
    /// Why it did not pass everything.
    pub message: String,
}

impl Outcome {
    pub fn pass() -> Outcome {
        Outcome {
            passed: 1,
            total: 1,
            message: String::new(),
        }
    }

    pub fn fail(message: String) -> Outcome {
        Outcome {
            passed: 0,
            total: 1,
            message,
        }
    }

    /// All of it passed.
    pub fn complete(&self) -> bool {
        self.passed == self.total
    }

    pub fn line(&self) -> String {
        let message: String = self
            .message
            .chars()
            .take(300)
            .map(|c| if c.is_control() { ' ' } else { c })
            .collect();
        format!("{}\t{}\t{message}", self.passed, self.total)
    }

    pub fn parse(line: &str) -> Option<Outcome> {
        let mut f = line.splitn(3, '\t');
        Some(Outcome {
            passed: f.next()?.parse().ok()?,
            total: f.next()?.parse().ok()?,
            message: f.next()?.to_string(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_round_trip() {
        let job = Job {
            kind: Kind::Reftest,
            url: "a/b.html?x".into(),
            limit: Duration::from_secs(5),
            fuzzy: (1, 9),
            refs: vec![(true, "a/c.html".into()), (false, "d.html".into())],
        };
        assert_eq!(Job::parse(&job.line()), Some(job));
        let o = Outcome::fail("a\tb\nc".into());
        assert_eq!(
            Outcome::parse(&o.line()),
            Some(Outcome::fail("a b c".into()))
        );
    }
}
