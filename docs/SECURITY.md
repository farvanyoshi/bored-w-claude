# Security: threat model and open risks

## What is protected

1. **The device:** files, programs, the terminal and the shell behind it.
2. **Other sites' data:** cookies, storage, and what a signed-in page shows.
3. **The local network:** services on this computer and the router, which
   often trust whoever can reach them.
4. **The user's judgement:** the address bar, dialogs and names say the truth.

## Who attacks

| Attacker | Controls |
|---|---|
| A page | HTML, CSS, scripts, images, fonts, titles, URLs, console text, dialogs |
| A server | the above, response headers, file names, redirects, cookies, broken or endless responses |
| The network | anything not under TLS: injected pages, redirects, cookies |
| Another user of the computer | `/tmp`, and files that anyone may read |

Out of scope: someone who already runs programs as the user, a hostile
terminal emulator, and a hostile certificate authority.

## Rules

- **A server's text is never a path.** Downloads go through
  `cs_net::download`: one cleaned file name in the download directory, a new
  file each time, no links followed. `Content-Disposition: attachment` is
  saved, not shown.
- **Page text never reaches the terminal raw.** Everything drawn goes
  through `cs_term::text` (`safe_text`, `escape_controls`).
- **Web pages can't open local files** (`TabCore::page_may_open`, `cors.rs`).
- **On Linux Chromium's processes are confined** by its own sandbox, or it
  doesn't start (`cs-cef/src/sandbox.rs`). `--no-sandbox` is the user's call.
- **No program is started for a page**, not even for links such as `mailto:`.
  The only child process of the native engine is `tmux`, asked for its
  settings at start.
- **TLS is always verified**, against the system's certificates.
- **Memory safety:** `kelp` forbids `unsafe`. The rest of the native engine
  has none, apart from the counting allocator (`cs-mem`).
- **Limits:** memory, time and sizes are bounded; the README's "Hostile
  pages" paragraph lists them.

Each rule has a regression test: `crates/cs-native/tests/security.rs`, the
unit tests next to the code, and the terminal tests in
`crates/cellsurf/tests/e2e.rs`. `cs-fuzz` covers the parsers.

## Open

Found in the audit of 2026-12-22 and not fixed yet, worst first:

1. A web page can reach services on this computer and the local network.
2. Pages can open any number of tabs and dialogs.
3. Cookies: no public-suffix list, `SameSite` or name prefixes; plain HTTP
   and scripts can replace protected cookies.
4. No HSTS, no Content-Security-Policy.
5. The profile, history and logs are readable by other users; the fallback
   directories in `/tmp` have predictable names.
6. A long host name hides the end of the address.
7. A local HTML file can read the other files in its directory.
8. The native engine runs with all of the user's rights.
9. On macOS Chromium's processes aren't confined yet.
