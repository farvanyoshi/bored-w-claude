use std::path::PathBuf;
use std::time::Duration;

use cs_fuzz::campaign::{run, Campaign};
use cs_fuzz::exec::Outcome;
use cs_fuzz::targets::TARGETS;
use cs_fuzz::{corpus, pool};

const EXE: &str = env!("CARGO_BIN_EXE_cs-fuzz");

fn campaign(out: &str) -> Campaign {
    Campaign {
        seed: 7,
        iters: 20,
        targets: TARGETS.iter().collect(),
        workers: 4,
        timeout: Duration::from_secs(60),
        out: PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(out),
        minimize: false,
    }
}

#[test]
fn same_seed_same_log() {
    let a = run(&campaign("fuzz-a"), EXE.as_ref());
    let b = run(&campaign("fuzz-b"), EXE.as_ref());
    assert_eq!(a.log, b.log);
    assert!(a.findings.is_empty(), "{}", a.log);
}

#[test]
fn corpus_replays() {
    let r = corpus::replay(EXE.as_ref(), 4, Duration::from_secs(60));
    assert!(r.ok(), "{}", r.report());
}

#[test]
fn worker_isolation() {
    let t = Duration::from_secs(60);
    let o = pool::run_file(EXE.as_ref(), "js-run", b"for(;;){}", t);
    assert_eq!(o, Outcome::Ok, "{}", o.describe());
    let page = "<p>hello</p>".repeat(2000);
    let o = pool::run_file(
        EXE.as_ref(),
        "layout",
        page.as_bytes(),
        Duration::from_millis(1),
    );
    assert_eq!(o, Outcome::Hang);
}
