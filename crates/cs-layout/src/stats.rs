//! Deterministic work counters for the benchmarks (`cs-bench`): thread-local
//! integers, bumped on paths that already do work.

use std::cell::Cell;

thread_local! {
    static BOXES: Cell<u64> = const { Cell::new(0) };
    static FRAGMENTS: Cell<u64> = const { Cell::new(0) };
}

/// Count one box built.
#[inline]
pub(crate) fn box_built() {
    BOXES.with(|c| c.set(c.get() + 1));
}

/// Count one fragment produced.
#[inline]
pub(crate) fn fragment_made() {
    FRAGMENTS.with(|c| c.set(c.get() + 1));
}

/// Boxes built on this thread since the last [`reset`].
pub fn boxes_built() -> u64 {
    BOXES.with(|c| c.get())
}

/// Fragments produced on this thread since the last [`reset`].
pub fn fragments_made() -> u64 {
    FRAGMENTS.with(|c| c.get())
}

/// Zero the counters of this thread.
pub fn reset() {
    BOXES.with(|c| c.set(0));
    FRAGMENTS.with(|c| c.set(0));
}
