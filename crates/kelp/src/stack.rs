//! Native stack guard.
//!
//! The parser, the compiler, the RegExp engine and a few builtins recurse
//! on the Rust stack, so deeply nested input (`[[[[…`, a 100k-deep object
//! given to `JSON.stringify`) could overflow it and abort the whole
//! process, which an embedder running untrusted pages must never allow.
//! Recursive code calls [`ok`] and reports "Maximum call stack size
//! exceeded" instead.
//!
//! The budget is measured from the outermost kelp entry on this thread
//! ([`Entry`], taken by `parse`, `compile_program` and the VM's top-level
//! entry points) by comparing the address of a local variable with the
//! one recorded there. The default suits Rust's 2 MiB spawned threads;
//! embedders on bigger stacks raise it with [`set_limit`].

use std::cell::Cell;

/// Default budget: safe on a 2 MiB thread.
pub const DEFAULT_LIMIT: usize = 1 << 20;

thread_local! {
    static BASE: Cell<usize> = const { Cell::new(0) };
    static LIMIT: Cell<usize> = const { Cell::new(DEFAULT_LIMIT) };
}

/// Address of a local of the calling frame (roughly the stack pointer).
#[inline(never)]
fn here() -> usize {
    let marker = 0u8;
    std::hint::black_box(&marker) as *const u8 as usize
}

/// Set how many bytes of stack kelp may use on this thread, counted from
/// its outermost entry. Leave room for the embedder and for unguarded
/// leaf frames: e.g. 6 MiB on an 8 MiB main thread.
pub fn set_limit(bytes: usize) {
    LIMIT.with(|l| l.set(bytes.max(64 << 10)));
}

/// The current budget.
pub fn limit() -> usize {
    LIMIT.with(|l| l.get())
}

/// Marks the outermost kelp entry on this thread while alive (nested
/// entries keep the outer base).
pub struct Entry {
    outermost: bool,
}

impl Entry {
    pub fn new() -> Entry {
        let outermost = BASE.with(|b| {
            if b.get() == 0 {
                b.set(here());
                true
            } else {
                false
            }
        });
        Entry { outermost }
    }
}

impl Default for Entry {
    fn default() -> Self {
        Entry::new()
    }
}

impl Drop for Entry {
    fn drop(&mut self) {
        if self.outermost {
            BASE.with(|b| b.set(0));
        }
    }
}

/// Is there stack left for another level of recursion?
#[inline]
pub fn ok() -> bool {
    let base = BASE.with(|b| b.get());
    base == 0 || base.abs_diff(here()) < LIMIT.with(|l| l.get())
}

/// The message used when [`ok`] fails.
pub const MESSAGE: &str = "Maximum call stack size exceeded";

#[cfg(test)]
mod tests {
    use super::*;

    fn recurse(n: u32) -> u32 {
        if !ok() {
            return n;
        }
        // a frame of real size so the depth is finite
        let pad = std::hint::black_box([n; 64]);
        recurse(n + 1).max(pad[63])
    }

    #[test]
    fn stops_before_the_limit() {
        let _e = Entry::new();
        let depth = recurse(0);
        assert!(depth > 100, "{depth}");
        // a smaller budget stops sooner
        set_limit(128 << 10);
        let shallow = recurse(0);
        set_limit(DEFAULT_LIMIT);
        assert!(shallow < depth, "{shallow} vs {depth}");
    }

    #[test]
    fn nested_entries_keep_the_outer_base() {
        let outer = Entry::new();
        let base = BASE.with(|b| b.get());
        {
            let _inner = Entry::new();
            assert_eq!(BASE.with(|b| b.get()), base);
        }
        assert_eq!(BASE.with(|b| b.get()), base);
        drop(outer);
        assert_eq!(BASE.with(|b| b.get()), 0);
        assert!(ok());
    }
}
