//! Running one input in this process, and the outcome of a run.

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::Mutex;

use crate::targets::Target;

/// What running one input did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    Ok,
    /// A panic: where (`file:line`), and its message.
    Panic(String, String),
    /// The target's oracle found a wrong result.
    Wrong(String),
    /// The worker process died (a stack overflow, an abort, a signal).
    Crash(String),
    /// The worker did not answer in time.
    Hang,
}

impl Outcome {
    pub fn is_ok(&self) -> bool {
        *self == Outcome::Ok
    }

    /// What makes two findings the same: a panic's location, an oracle's
    /// kind of complaint (its text before the first `:`), a crash's cause.
    pub fn signature(&self) -> String {
        match self {
            Outcome::Ok => "ok".into(),
            Outcome::Panic(at, _) => format!("panic at {at}"),
            Outcome::Wrong(m) => format!("wrong: {}", m.split(':').next().unwrap_or(m)),
            Outcome::Crash(c) => format!("crash: {c}"),
            Outcome::Hang => "hang".into(),
        }
    }

    pub fn describe(&self) -> String {
        match self {
            Outcome::Panic(at, m) => format!("panic at {at}: {m}"),
            Outcome::Wrong(m) => format!("wrong: {m}"),
            o => o.signature(),
        }
    }

    /// One line of the worker protocol (no tabs or newlines inside fields).
    pub fn encode(&self) -> String {
        match self {
            Outcome::Ok => "ok".into(),
            Outcome::Panic(at, m) => format!("panic\t{}\t{}", clean(at), clean(m)),
            Outcome::Wrong(m) => format!("wrong\t{}", clean(m)),
            Outcome::Crash(c) => format!("crash\t{}", clean(c)),
            Outcome::Hang => "hang".into(),
        }
    }

    pub fn decode(s: &str) -> Outcome {
        let f: Vec<&str> = s.splitn(3, '\t').collect();
        match f[0] {
            "ok" => Outcome::Ok,
            "panic" => Outcome::Panic(
                f.get(1).unwrap_or(&"").to_string(),
                f.get(2).unwrap_or(&"").to_string(),
            ),
            "wrong" => Outcome::Wrong(f.get(1).unwrap_or(&"").to_string()),
            "crash" => Outcome::Crash(f.get(1).unwrap_or(&"").to_string()),
            "hang" => Outcome::Hang,
            other => Outcome::Crash(format!("bad worker reply {other:?}")),
        }
    }
}

/// Make text safe for one tab-separated line, and short.
pub fn clean(s: &str) -> String {
    let s: String = s
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .take(300)
        .collect();
    s.trim().to_string()
}

static PANIC: Mutex<Option<(String, String)>> = Mutex::new(None);

/// Record every panic, even one the code under test catches, and print
/// nothing. A panic the browser raises on purpose (over the memory
/// budget) is not recorded.
pub fn install_hook() {
    std::panic::set_hook(Box::new(|info| {
        let msg = if let Some(s) = info.payload().downcast_ref::<&str>() {
            s.to_string()
        } else if let Some(s) = info.payload().downcast_ref::<String>() {
            s.clone()
        } else {
            "(non-string panic)".into()
        };
        if cs_mem::is_oom(&msg) {
            return;
        }
        let at = info
            .location()
            .map(|l| format!("{}:{}", l.file().trim_start_matches("crates/"), l.line()))
            .unwrap_or_else(|| "?".into());
        let mut p = PANIC.lock().unwrap_or_else(|e| e.into_inner());
        if p.is_none() {
            *p = Some((at, msg));
        }
    }));
}

/// Run `input` through `target` here, with the hook installed.
pub fn run(target: &Target, input: &[u8]) -> Outcome {
    *PANIC.lock().unwrap_or_else(|e| e.into_inner()) = None;
    let r = catch_unwind(AssertUnwindSafe(|| (target.run)(input)));
    let seen = PANIC.lock().unwrap_or_else(|e| e.into_inner()).take();
    match (seen, r) {
        (Some((at, m)), _) => Outcome::Panic(at, m),
        (None, Err(_)) => Outcome::Panic("?".into(), "panic without a message".into()),
        (None, Ok(Err(m))) if m.starts_with("io:") => Outcome::Ok, // the harness, not the target
        (None, Ok(Err(m))) => Outcome::Wrong(m),
        (None, Ok(Ok(()))) => Outcome::Ok,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn outcomes_survive_the_protocol() {
        for o in [
            Outcome::Ok,
            Outcome::Panic("a.rs:1".into(), "x\ty\nz".into()),
            Outcome::Wrong("url round trip: a -> b".into()),
            Outcome::Crash("signal 11".into()),
            Outcome::Hang,
        ] {
            let back = Outcome::decode(&o.encode());
            assert_eq!(back.signature(), o.signature());
        }
        assert_eq!(
            Outcome::Wrong("url round trip: x".into()).signature(),
            "wrong: url round trip"
        );
    }
}
