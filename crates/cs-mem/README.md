# cs-mem: the memory budget, and small sorting

`src/lib.rs` (finding F9 in `VERIFICATION.md`).

Rust ends the process when an allocation fails, and nothing can catch
that. So the native engine stops a page *before* memory runs out:

- [`Counting`] is the global allocator of the `cellsurf` binary. It wraps
  the system allocator and counts live heap bytes, for the process and for
  each thread. It never fails or panics on its own account.
- The engine checks the count at safe points (parser, DOM growth, layout,
  scripts, the end of every tab step) with [`check`] and [`check_grow`].
  Over the limit they panic with [`OOM`]; the tab's panic containment
  (F26) turns that into a failure page, and dropping the page frees its
  memory. Scripts get a catchable-looking but terminating error instead.
- The limit is set with `--memory-limit` or the `memory_limit` config key
  (MiB, `0` = off); the binary's default is [`DEFAULT_LIMIT`]. Other
  programs that install `Counting` have no process-wide limit unless they
  set one: a test binary runs many pages on parallel threads, and their
  sum is not one page's use.

Without `Counting` installed (library users, most tests) the count stays
at zero and nothing is ever over budget. Tests install it and set a
per-thread limit with [`set_thread_limit`], so parallel tests don't see
each other.

`src/sort.rs` has nothing to do with that: [`LeanSort`] sorts like the
standard library, but with one copy of the code in the program instead of
about 6 KiB for each type and closure. Use it where a list is short or
rarely sorted. The matched rules of an element (`cs-css`) keep the fast one.

`cargo test -p cs-mem`
