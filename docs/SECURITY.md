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
- **A page can't save a file on its own** (native engine): a download that a
  page or a link in it leads to is written only after the user says yes
  (`offer_download` in `cs-native/src/tab/asking.rs`). An address that the
  user types or picks is saved at once. The Chromium engine does not ask yet.
- **A watched page is loaded unattended** (`cellsurf/src/shell/watch.rs`) in a
  tab that is never in front: its questions are answered with no, a file the
  address has turned into is removed again, its text is made safe before it is
  kept or shown, and pages are looked at one at a time, a minute apart or more.
- **Other sites learn who asks, and no more than the page wants:** a form or
  other post to another site names its origin, so a server can refuse it. A
  page's referrer policy (header, `<meta>`, `rel=noreferrer`,
  `referrerpolicy`) is followed where it tells less than the default.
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
  start (`cs-cef/src/sandbox.rs`, on macOS `macos.rs`). On Linux the process
  that draws stops if its own sandbox can't be set up. `--no-sandbox` is the
  user's call.
- **WebGL in the Chromium engine is off** unless the user starts cellsurf with
  `--webgl`, on Linux. Chromium then draws it with SwiftShader, which turns a
  page's shaders into machine code in the process that draws, and Chromium's
  own sandbox can't hold that process. cellsurf confines it instead
  (`lock_up_drawing` in `cs-remote/src/jail.rs`), or it doesn't run: it reads
  Chromium, the system's libraries, what Linux says about the processors and
  PCI devices, and `/proc`, writes no file, and can't
  connect (not to an X or Wayland display either), start programs, or signal
  or trace others. This is weaker than leaving
  WebGL off. A page that took that process over would still be in the process
  that puts every tab's picture together, so it could likely see what other
  tabs show; it could read other programs' command lines in `/proc`; and it
  still talks to Chromium's main process, which is not confined. The native
  engine draws WebGL itself, in its page process.
- **The native engine runs in a page process that may do next to nothing**
  (`cs-remote`): it can open the fonts, the certificates and its own cookies
  and storage, but not connect, start programs or signal others. On Linux
  Landlock and a filter of system calls (seccomp) see to that, on macOS the
  system's sandbox, with a list of system calls as well. It asks cellsurf for
  connections, files, downloads and sound. What it sends is taken for hostile:
  its form, its meaning, and the addresses the shell would show or follow.
- **A page from the disk gets what pages are made of**
  (`cs-remote/src/files.rs`): files with an extension of the web, and none
  that are hidden or lie in a hidden directory. Any other file is shown only
  if the user types its address, opens its directory, or picks it for a page.
  `/proc`, `/sys` and `/dev`, where the memory of programs can be read, are
  never shown.
- **On Linux cellsurf can only write its own directories**
  (`cs-remote/src/jail.rs`, Landlock, kernel 5.13 or later): the profile,
  `~/Downloads`, the temporary directory, and those named on the command
  line. That holds for both engines and all they start, so taking one over
  doesn't change the user's other programs. Chromium's main process can
  still read the user's files and talk to local services such as D-Bus.
- **No program is started for a page**, not even for links such as `mailto:`.
  With the native engine cellsurf starts only `tmux`, asked for its settings,
  its own page process, and `pacat` or `pw-cat` where ALSA has no device.
  The user's editor starts only on the keys for it (`shell/edit.rs`), gets
  page text as a file with blank lines around it (no "modelines"), and is
  held to the same write rule. A page can't press those keys.
- **A login is filled only when the user picks it** (`gp`,
  `cellsurf/src/shell/passwords.rs`): for the exact origin of the page (https,
  or this computer's), in the tab's own document, not in frames, and only if
  the engine's own idea of that document's origin still matches when the
  password arrives (`cs-api/src/login.js`; a sandboxed page has nobody's).
  The password manager is run by a helper process that hands out one password
  per choice; `BW_SESSION` and `OP_SESSION_*` are kept from all others.
- **A page can't take over the window** (`cellsurf/src/shell/guard.rs`): one
  new tab per click or key, `http(s):` and `about:blank` only; it closes only
  tabs that a page opened; dialogs wait until their tab is in front, and the
  user can refuse all further ones.
- **The reader view works inside the page** (`cellsurf/src/shell/reader.js`),
  with the page's rights and under its address. The shell gets one word back,
  which only picks a message for the status line.
- **A page can ask, but not answer** (`cellsurf/src/shell/dialogs.rs`,
  `cs-native/src/tab/asking.rs`): questions are drawn outside the page and
  name the origin that asks. Permissions need https and are refused in frames
  of other sites; a file dialog needs a click and gives only the files picked;
  sign-ins stay in memory and go only to the part of the site that asked. A
  refused certificate can't be overridden.
- **The address tells the truth:** no user names, a long host keeps its end,
  the host is bold. An address that a page asks for is shown once its page is
  there, not while the old one still runs (native engine). Pasted `javascript:` loses its scheme.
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
`cs-fuzz` covers the parsers, frames and policies, and what a page process
may send. `cs-remote`'s tests attack its lock-up from inside.

## Open

Found in the audit of 2026-12-22 and not fixed yet, worst first:

1. All native tabs share one page process, which holds the cookies
   and storage of all sites. A page that takes it over gets those, and can
   ask for connections to the local network; the rule against that is kept
   in the page process, which alone knows who asks. It can also claim to
   show another site: a login the user then picks for that site would go to
   it. (The menu names the site; no login leaves without that choice.)
2. Following a link may lead to a device of the local network, as in other
   browsers; such a page's requests are its own.
3. Of a Content Security Policy these parts have no effect: `style=`
   attributes, Trusted Types and reports.
4. Certificates are not checked for having been revoked, and there is no list
   of sites that are https-only before the first visit (HSTS preload).
5. Chromium's own network process isn't confined on Linux. Its security fixes
   come only with a new release of cellsurf.
6. On macOS cellsurf doesn't confine itself, only the processes that run
   pages, of both engines: it would be unable to confine Chromium's, which may
   be started later.
7. On Linux before 5.13 there is no Landlock: cellsurf doesn't confine itself,
   and the page process, though it can't connect or start programs, can read
   the user's files. Chromium's processes are confined there too.
