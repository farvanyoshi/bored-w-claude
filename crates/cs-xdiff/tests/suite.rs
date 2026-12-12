//! The differential suite runs as part of `cargo test`: the native engine
//! must match Chromium's recorded references, up to the differences listed
//! in `tests/differential/expected-differences.tsv`.

#[test]
fn native_engine_matches_chromium_references() {
    let out = cs_xdiff::suite::check("");
    assert!(
        out.pages > 0,
        "no pages found under {}",
        cs_xdiff::suite::root().display()
    );
    assert!(out.passed(), "{}", out.report());
}
