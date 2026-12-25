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
- **Web pages can't open local files**, and pages from the disk can't read
  the files next to them unless started with `--file-access`
  (`TabCore::page_may_open`, `cors.rs`). Pages can't fill a tab with a
  `data:` page either, whose address says nothing about who made it.
- **Sites are kept apart** (`cs-native/src/origin.rs`, `cors.rs`): the
  same-origin policy, CORS with preflights, sandboxed frames, and storage and
  cache of their own for frames of other sites. Scripts can't set headers
  that the browser controls.
- **A page's own rules hold** (`cs-native/src/csp.rs`): its Content Security
  Policy, from headers and `<meta>`, for scripts, `eval`, styles, images,
  fonts, connections, workers, frames, forms and `<base>`; `integrity`;
  `nosniff`.
- **Chromium's processes are confined** by its own sandbox, or it doesn't
  start (`cs-cef/src/sandbox.rs`, on macOS `macos.rs`). `--no-sandbox` is the
  user's call.
- **On Linux cellsurf can only write its own directories**
  (`cellsurf/src/confine.rs`, Landlock, kernel 5.13 or later): the profile,
  `~/Downloads`, the temporary directory, and those named on the command
  line. That holds for both engines and all they start, so taking one over
  doesn't change the user's other programs. It can still read the user's
  files and talk to local services such as D-Bus.
- **No program is started for a page**, not even for links such as `mailto:`.
  The only child process of the native engine is `tmux`, asked for its
  settings at start.
- **A page can't take over the window** (`cellsurf/src/shell/guard.rs`): one
  new tab per click or key, `http(s):` and `about:blank` only; it closes only
  tabs that a page opened; dialogs wait until their tab is in front, and the
  user can refuse all further ones.
- **A page can ask, but not answer** (`cellsurf/src/shell/dialogs.rs`,
  `cs-native/src/tab/asking.rs`): questions are drawn outside the page and
  name the origin that asks. Permissions need https and are refused in frames
  of other sites; a file dialog needs a click and gives only the files picked;
  sign-ins stay in memory and go only to the part of the site that asked. A
  refused certificate can't be overridden.
- **The address tells the truth:** no user names, a long host keeps its end,
  the host is bold. Pasted `javascript:` loses its scheme.
- **The profile is private:** `~/.cellsurf` is 0700, temporary profiles come
  from `mkdtemp`, and the history has limits (`cellsurf/src/paths.rs`,
  `shell/store.rs`).
- **The internet is kept out of the local network** (`cs-net/src/space.rs`):
  the address connected to is judged, not its name, on every redirect, kept
  connection and cached copy, for pages, frames, workers, sockets and
  downloads. Ports of mail, chat and similar services are refused. Chromium
  has the same rule, and cellsurf grants no exceptions.
- **Cookies follow RFC 6265bis** (`cs-net/src/cookies.rs`, `psl.rs`): the
  public-suffix list, `SameSite` with Lax as the default, `__Host-` and
  `__Secure-` names; scripts can't replace `HttpOnly` cookies nor plain http
  `Secure` ones. A site can't fill the jar for others.
- **A host that asks for https gets nothing else** (`cs-net/src/hsts.rs`),
  also after a restart. There is no built-in list of such hosts: the first
  visit counts. An https page loads nothing over http, redirects included.
- **TLS is always verified**, against the system's certificates.
- **Ads and trackers** named by the block lists are not asked for
  (`cs-block`). The lists are downloaded over https, can only block, and are
  read with limits on lines and rules.
- **Memory safety:** `kelp` forbids `unsafe`. The rest of the native engine
  has none, apart from the counting allocator (`cs-mem`).
- **Limits:** memory, time and sizes are bounded; the README's "Hostile
  pages" paragraph lists them.

Each rule has a regression test: `crates/cs-native/tests/security.rs` and
`src/tests/policy.rs`, `crates/cs-net/tests/policy.rs`, the unit tests next
to the code, and the terminal tests in `crates/cellsurf/tests/e2e.rs`.
`cs-fuzz` covers the parsers, and frames and policies.

## Open

Found in the audit of 2026-12-22 and not fixed yet, worst first:

1. The native engine runs pages in cellsurf's own process: on Linux it can't
   write elsewhere, but could still read the user's files.
2. On macOS cellsurf doesn't confine itself. (It would then be unable to
   confine Chromium's processes, which may be started later.)
3. Following a link may lead to a device of the local network, as in other
   browsers; such a page's requests are its own.
4. Of a Content Security Policy these parts have no effect: `style=`
   attributes, Trusted Types and reports.
5. Certificates are not checked for having been revoked, and there is no list
   of sites that are https-only before the first visit (HSTS preload).
6. Chromium's own network process isn't confined on Linux. Its security fixes
   come only with a new release of cellsurf.
7. On Linux before 5.13 cellsurf doesn't confine itself (no Landlock);
   Chromium's processes are confined there too.
