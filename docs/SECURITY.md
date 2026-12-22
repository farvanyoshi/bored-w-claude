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
- **A page can't take over the window** (`cellsurf/src/shell/guard.rs`): one
  new tab per click or key, `http(s):` and `about:blank` only; it closes only
  tabs that a page opened; dialogs wait until their tab is in front, and the
  user can refuse all further ones.
- **The address tells the truth:** no user names, a long host keeps its end,
  the host is bold. Pasted `javascript:` loses its scheme.
- **The profile is private:** `~/.cellsurf` is 0700, temporary profiles come
  from `mkdtemp`, and the history has limits (`cellsurf/src/paths.rs`,
  `shell/store.rs`).
- **The internet is kept out of the local network** (`cs-net/src/space.rs`):
  the address connected to is judged, not its name, on every redirect, kept
  connection and cached copy. Ports of mail, chat and similar services are
  refused. Chromium has the same rule, and cellsurf grants no exceptions.
- **Cookies follow RFC 6265bis** (`cs-net/src/cookies.rs`, `psl.rs`): the
  public-suffix list, `SameSite` with Lax as the default, `__Host-` and
  `__Secure-` names; scripts can't replace `HttpOnly` cookies nor plain http
  `Secure` ones. A site can't fill the jar for others.
- **A host that asks for https gets nothing else** (`cs-net/src/hsts.rs`),
  also after a restart. There is no built-in list of such hosts: the first
  visit counts. An https page loads nothing over http, redirects included.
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

1. In the native engine a web page can reach services on this computer and
   the local network (`Request.from` is not set yet).
2. Requests of the native engine don't say yet which site makes them
   (`Request.site`), so `SameSite` has no effect there.
3. No Content-Security-Policy.
4. A local HTML file can read the other files in its directory.
5. The native engine runs with all of the user's rights.
6. On macOS Chromium's processes aren't confined yet.
