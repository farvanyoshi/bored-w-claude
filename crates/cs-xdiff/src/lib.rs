//! # cs-xdiff — headless dumps and the differential suite (audit A4)
//!
//! * [`dump`]: load a page in any engine and take its pixels, console and
//!   element boxes; `cellsurf --dump-*` uses it.
//! * [`compare`]: console, box and pixel comparisons.
//! * [`golden`]: golden screenshot tests of the native engine against its own
//!   committed PNGs (`tests/golden`).
//! * [`suite`]: the pages under `tests/differential`, Chromium's recorded
//!   references, and the check of the native engine against them.
//!
//! See the crate README for how to record and check.

pub mod compare;
pub mod dump;
pub mod golden;
pub mod suite;
