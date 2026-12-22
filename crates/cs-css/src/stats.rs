//! Deterministic work counters for the benchmarks (`cs-bench`): thread-local
//! integers, bumped on paths that already do work.

use std::cell::Cell;

thread_local! {
    static ELEMENTS: Cell<u64> = const { Cell::new(0) };
    static SELECTORS: Cell<u64> = const { Cell::new(0) };
    static BUILT: Cell<u64> = const { Cell::new(0) };
}

/// Count one element styled.
#[inline]
pub(crate) fn element_styled() {
    ELEMENTS.with(|c| c.set(c.get() + 1));
}

/// Count one style computed rather than shared with an equal element.
#[inline]
pub(crate) fn style_built() {
    BUILT.with(|c| c.set(c.get() + 1));
}

/// Count `n` candidate selectors matched against an element.
#[inline]
pub(crate) fn add_selectors_tried(n: usize) {
    SELECTORS.with(|c| c.set(c.get() + n as u64));
}

/// Elements styled on this thread since the last [`reset`].
pub fn elements_styled() -> u64 {
    ELEMENTS.with(|c| c.get())
}

/// Styles computed from declarations on this thread since the last
/// [`reset`]; the other elements shared one.
pub fn styles_built() -> u64 {
    BUILT.with(|c| c.get())
}

/// Candidate selectors tried (after the tag, id and class indexes narrowed
/// the rules) on this thread since the last [`reset`].
pub fn selectors_tried() -> u64 {
    SELECTORS.with(|c| c.get())
}

/// Zero the counters of this thread.
pub fn reset() {
    ELEMENTS.with(|c| c.set(0));
    SELECTORS.with(|c| c.set(0));
    BUILT.with(|c| c.set(0));
}
