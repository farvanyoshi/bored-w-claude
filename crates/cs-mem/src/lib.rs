//! # cs-mem — heap accounting and the memory budget (F9)
//!
//! See the crate README. In short: [`Counting`] counts live heap bytes;
//! the engine calls [`check`] / [`check_grow`] at points where stopping a
//! page is safe, and a page over the limit is ended by a panic carrying
//! [`OOM`], which the tab's panic containment turns into a failure page.

mod sort;
pub use sort::LeanSort;

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::sync::atomic::{AtomicIsize, AtomicUsize, Ordering::Relaxed};

/// The panic message (and console text) for a page stopped by the budget.
pub const OOM: &str = "the page used too much memory";

/// The browser's default heap limit: 1 GiB. A tab step that would grow
/// the heap past it stops the page. The `cellsurf` binary sets it at
/// start-up; any other program that installs [`Counting`] (a test binary
/// running many pages on parallel threads) has no process-wide limit until
/// it calls [`set_limit`].
pub const DEFAULT_LIMIT: usize = 1 << 30;

static LIVE: AtomicIsize = AtomicIsize::new(0);
static LIMIT: AtomicUsize = AtomicUsize::new(0);

/// A thread adds its allocations to [`LIVE`] once they reach this much
/// either way, so the shared counter is touched rarely: the process count
/// is off by at most this much per thread.
const BATCH: isize = 256 << 10;

struct ThreadCount {
    /// not yet added to `LIVE`
    pending: Cell<isize>,
    /// net bytes allocated minus freed on this thread (frees of memory
    /// allocated elsewhere make it smaller, so it is signed)
    live: Cell<isize>,
    /// 0 = no per-thread limit
    limit: Cell<usize>,
}

thread_local! {
    static THREAD: ThreadCount = const {
        ThreadCount { pending: Cell::new(0), live: Cell::new(0), limit: Cell::new(0) }
    };
}

/// The global allocator that counts. Install it in a binary with
/// `#[global_allocator] static A: cs_mem::Counting = cs_mem::Counting;`.
pub struct Counting;

#[inline]
fn count(n: isize) {
    let done = THREAD.try_with(|t| {
        t.live.set(t.live.get().wrapping_add(n));
        let p = t.pending.get().wrapping_add(n);
        if p.unsigned_abs() >= BATCH as usize {
            LIVE.fetch_add(p, Relaxed);
            t.pending.set(0);
        } else {
            t.pending.set(p);
        }
    });
    if done.is_err() {
        // a thread being torn down
        LIVE.fetch_add(n, Relaxed);
    }
}

#[inline]
fn add(n: usize) {
    count(n as isize);
}

#[inline]
fn sub(n: usize) {
    count((n as isize).wrapping_neg());
}

// SAFETY: every method forwards to `System` with the caller's arguments
// unchanged; the counters are only arithmetic on atomics and
// const-initialized thread locals, which never allocate or unwind.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        let p = unsafe { System.alloc(l) };
        if !p.is_null() {
            add(l.size());
        }
        p
    }
    unsafe fn alloc_zeroed(&self, l: Layout) -> *mut u8 {
        let p = unsafe { System.alloc_zeroed(l) };
        if !p.is_null() {
            add(l.size());
        }
        p
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        unsafe { System.dealloc(p, l) };
        sub(l.size());
    }
    unsafe fn realloc(&self, p: *mut u8, l: Layout, new: usize) -> *mut u8 {
        let q = unsafe { System.realloc(p, l, new) };
        if !q.is_null() {
            add(new);
            sub(l.size());
        }
        q
    }
}

/// Live heap bytes of the process (0 without [`Counting`]).
pub fn live() -> usize {
    LIVE.load(Relaxed).max(0) as usize
}

/// Set the process-wide limit in bytes; 0 turns it off.
pub fn set_limit(bytes: usize) {
    LIMIT.store(bytes, Relaxed);
}

pub fn limit() -> usize {
    LIMIT.load(Relaxed)
}

/// Set a limit for the calling thread's own net allocations, counted from
/// now; 0 removes it. For threads that run a script (workers), and for
/// tests, which run in parallel in one process.
pub fn set_thread_limit(bytes: usize) {
    THREAD.with(|t| {
        t.live.set(0);
        t.limit.set(bytes);
    });
}

/// Would `extra` more bytes take the heap over a limit?
pub fn would_exceed(extra: usize) -> bool {
    let lim = limit();
    if lim != 0 && live().saturating_add(extra) > lim {
        return true;
    }
    THREAD.with(|t| {
        let tl = t.limit.get();
        tl != 0 && (t.live.get().max(0) as usize).saturating_add(extra) > tl
    })
}

/// Is the heap over a limit now?
pub fn over_budget() -> bool {
    would_exceed(0)
}

/// End the current page if the heap is over its limit. Call only where a
/// panic is contained (page work, scripts' natives).
#[track_caller]
pub fn check() {
    if over_budget() {
        panic!("{OOM}");
    }
}

/// End the current page if allocating `bytes` more would go over the
/// limit. For single allocations whose size the page controls (a copy of
/// a long text, a vector about to double): one of those can be larger
/// than all the memory left, and must be refused before it is attempted.
#[track_caller]
pub fn check_grow(bytes: usize) {
    if would_exceed(bytes) {
        panic!("{OOM}");
    }
}

/// [`check_grow`] for pushing one more item onto `v`: if the push would
/// make it reallocate, the new buffer is checked first.
#[track_caller]
pub fn check_push<T>(v: &Vec<T>) {
    if v.len() == v.capacity() {
        let size = std::mem::size_of::<T>();
        check_grow(v.capacity().max(4).saturating_mul(2).saturating_mul(size));
    }
}

/// Is this panic payload the budget's?
pub fn is_oom(msg: &str) -> bool {
    msg.contains(OOM)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[global_allocator]
    static A: Counting = Counting;

    #[test]
    fn counts_and_limits() {
        set_thread_limit(64 << 20);
        assert!(!over_budget());
        let v: Vec<u8> = vec![1; 80 << 20];
        assert!(over_budget());
        assert!(std::panic::catch_unwind(check).is_err());
        drop(v);
        assert!(!over_budget());
        assert!(would_exceed(65 << 20));
        assert!(std::panic::catch_unwind(|| check_grow(65 << 20)).is_err());
        check_grow(1 << 20);
        set_thread_limit(0);
        assert!(live() > 0);
    }

    #[test]
    fn push_check() {
        set_thread_limit(1 << 20);
        let v: Vec<u64> = Vec::with_capacity(100_000);
        // doubling 100k u64s = 1.6 MB > 1 MiB, but only when full
        check_push(&v);
        let full: Vec<u64> = vec![0; 50_000];
        assert!(std::panic::catch_unwind(|| check_push(&full)).is_err());
        set_thread_limit(0);
    }
}
