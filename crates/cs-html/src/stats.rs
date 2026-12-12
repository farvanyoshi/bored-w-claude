//! Deterministic work counters for the benchmarks (`cs-bench`): one
//! thread-local integer, bumped on a path that already does work.

use std::cell::Cell;

thread_local! {
    static TOKENS: Cell<u64> = const { Cell::new(0) };
}

/// Count one token handled by the tree builder.
#[inline]
pub(crate) fn token() {
    TOKENS.with(|c| c.set(c.get() + 1));
}

/// Tokens processed on this thread since the last [`reset`].
pub fn tokens() -> u64 {
    TOKENS.with(|c| c.get())
}

/// Zero the counters of this thread.
pub fn reset() {
    TOKENS.with(|c| c.set(0));
}
