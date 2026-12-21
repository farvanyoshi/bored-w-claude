//! The golden screenshot tests run as part of `cargo test`: every page under
//! `tests/golden` must render to its committed PNG. To re-record the PNGs on
//! purpose: `CELLSURF_BLESS=1 cargo test --release -p cs-xdiff --test golden`
//! (then look at every changed image before committing it).

#[test]
fn native_engine_matches_golden_images() {
    let bless = std::env::var_os(cs_xdiff::golden::BLESS_VAR).is_some_and(|v| v == "1");
    let out = cs_xdiff::golden::check("", bless);
    assert!(
        out.pages > 0,
        "no pages found under {}",
        cs_xdiff::golden::root().display()
    );
    if bless {
        print!("{}", out.report());
    }
    assert!(out.passed(), "{}", out.report());
}
