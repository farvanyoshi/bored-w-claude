# cs-remote: the native engine in a process of its own

The native engine runs in a second cellsurf (`cellsurf --page-process`), which
is locked up before it sees any page. A page that
finds a mistake in the engine is then in a process that can compute, and
little else. The first process has the terminal, the user's files and the
network, and hands out what the rules allow.

| File | Contents |
|---|---|
| `src/lib.rs` | the picture of it all, `Options` |
| `src/engine.rs` | first process: `RemoteEngine` and its tabs, the `cs-api` traits over messages; starts the page process and judges what it says |
| `src/broker.rs` | first process: answers requests for connections, files, downloads, sound and block lists |
| `src/files.rs` | first process: which of the user's files pages may have |
| `src/page.rs` | page process: its start, and the loop around `NativeEngine` |
| `src/ask.rs` | page process: asks where `cs-net`, `cs-audio` and `cs-block` would act by themselves |
| `src/jail.rs` | Linux: Landlock and the filter of system calls (seccomp); also `write_only_below`, which confines all of cellsurf |
| `src/jail_mac.rs` | macOS: the rules for the system's sandbox |
| `src/proto.rs` | the messages |
| `src/wire.rs` | messages to bytes and back |
| `src/sys.rs` | passing file descriptors, and what a page process gives up at its start |

## What the page process can do

- **Read** the system's fonts, certificates and time zones, and read and write
  `~/.cellsurf/native/` (its cookies and storage). Nothing else.
- **Ask** for a connection to a host and port, a file, a download, sound, and
  whether a request is on a block list. Each request comes with a socket of
  its own, on which the answer and, for a connection, a file or sound, the
  file descriptor or the samples go.
- **Not** connect by itself, start programs, signal or trace other processes,
  read their environment, or open the terminal. On Linux it can't make memory
  executable either.

TLS is spoken in the page process: the first one only opens the connection.

## Rules for new code

- What the page process sends is hostile. `wire.rs` checks its form and
  `engine.rs` what it means; a broken message ends the process.
- Code of the engine that opens a file or a connection goes through
  `cs_net::host`, or it fails when locked up. A new system call has to be in
  the list in `jail.rs`. `strace -f -e status=failed` shows what is missing.
  On macOS a new use of the system needs a rule, and a new system call a place
  in the list, in `jail_mac.rs`; `log show --last 5m --predicate
  'eventMessage CONTAINS "deny("'` shows what the sandbox refused.
- A URL that the shell takes from a page process passes
  `Files::may_name`, so that it can't lead the user to open a file for it.

## Limits

A page process that a page has taken over must not hold up the shell or fill
its memory:

- A message has at most 24 MiB, its lists take at most 16 MiB, and what waits
  for the shell about as much again. The page process looks at large events
  before it sends them, so that a page can't make one that ends it. Texts are
  cut at 4 MiB, titles and questions at 16 KiB.
- The shell takes messages in for 15 ms, then looks at the keyboard. It waits
  for an answer for 3 s at most.
- Pixels are read without the lock on the picture, and orders to the page
  process are written by a thread. A process that takes nothing for 5 s, or
  leaves 32 MiB, is ended.
- 256 requests at once, of 128 KiB each.

## Files

A page process gets a file if the user went to it, picked it for a page, or
if a page from the disk is made of it. The last means an extension of the
web (`.html`, `.css`, `.js`, pictures, fonts, sound, video), and no name
that starts with a dot on the way there. A directory the user looks at, and
with `--file-access` the directory of the page, allows all files but the
hidden ones. What the user typed or picked counts (`Engine::chosen`), not a
tab that a page opened or that comes back from the last run. Nothing in
`/proc`, `/sys` and `/dev` is given out, whoever asks. On macOS `Library`,
where programs keep their files, counts as hidden.

## What it doesn't do

- All tabs share one page process, which holds the cookies and storage of
  all sites. It protects the computer, not one site from another.
- If the kernel has no Landlock (before 5.13), only the filter of system
  calls holds: the process can still read files. Landlock's rules on
  connections and signals came with 6.7 and 6.12, but the filter covers both.
- On macOS there is no old system to make allowances for: if the sandbox can't
  be entered, the page process ends. (`--no-sandbox` does without.) The
  sandbox is the one that Chromium uses; Apple doesn't document its rules.
- On macOS a page process can use up the system's open files: the kernel never
  closes a descriptor that was sent if the message is read without room for
  it, and a process can do that to itself.

## Tests

`cargo test -p cs-remote` attacks the lock-up from inside and lets a
hostile process talk to the engine. `native_pages_run_in_a_locked_process`
in cellsurf's `tests/e2e.rs` looks at the real process: its files, its
filter, and that the browser outlives it. The fuzz target is `remote`.
