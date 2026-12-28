# cellsurf (the binary)

The terminal browser itself: the shell around the page engines. It only
talks to engines through the [`cs-api`](../cs-api/) traits, so every
feature here works with both Chromium (`cs-cef`) and the native engine
(`cs-native`).

## Files

| File | Contents |
|---|---|
| `src/main.rs` | startup: args, config, CEF subprocess check, engine creation (`make_engine`), stdio redirection, run the shell |
| `src/args.rs` | hand-written CLI parsing (`--engine`, `--protocol`, `--no-js`, `--dump-png`, `--dump-console`, `--dump-boxes`, …); the dump modes themselves are `cs_xdiff::dump`; `USAGE` text |
| `src/paths.rs` | `~/.cellsurf` (or `$CELLSURF_HOME`), downloads dir, CEF profile (persistent or temporary) |
| `src/session.rs` | owns the tty: capabilities, geometry, renderer config, restore sequence (incl. Kitty teardown) |
| `src/shell/mod.rs` | the browser shell: tabs, URL bar, status line, vim-style modes, mouse routing, the frame loop |
| `src/shell/overlay.rs` | text overlays over the page: hint labels, menus, dialogs, JS console, help, URL suggestions |
| `src/shell/dialogs.rs` | questions to the user: scripts' dialogs, permissions, sign-in, the file picker; the list of decisions |
| `src/shell/pickers.rs` | what form fields open in the native engine: the list of a `<select>`, the calendar of a date, the palette of a colour |
| `src/shell/hints.rs` | hint-label generation (Vimium style) |
| `src/shell/keys.rs` | the keys of NORMAL mode and their commands, `:bind`, `:keys` |
| `src/shell/reader.js` | the reader view: finds the article and shows it alone |
| `src/shell/passwords.rs` | logins from `pass`, Bitwarden or 1Password (the script that fills them is cs-api's `login.js`) |
| `src/shell/lineedit.rs` | single-line editor (URL bar, find, prompts, console) with emacs keys |
| `src/shell/store.rs` | bookmarks, history, the `key = value` config file |
| `src/shell/restore.rs` | the open tabs, written as they change and reopened at the next start |
| `src/shell/settings.rs` | `:settings` and `:set` |
| `src/shell/import.rs` | `:import`: bookmarks from another browser |
| `src/shell/view.rs` | images or text mode: which renderer draws the page (`:protocol blocks` is text mode). The config key `colors = full\|256\|16` overrides the detected number of colours |
| `src/demo.rs` | `--demo`: terminal self-test without an engine |
| `src/chromium.rs` | loads Chromium, and downloads it for `--install-chromium` |
| `tests/e2e/dialogs.rs` | the questions to the user, each in both engines |
| `tests/e2e/reader.rs` | the reader view, in both engines |
| `tests/e2e/sessions.rs` | restored tabs, private tabs, settings, search, import |
| `tests/e2e/keys.rs` | keys of the user's own |
| `tests/e2e.rs` | end-to-end tests: the real binary in a pseudo-terminal, answering probes as xterm or kitty, injecting SGR mouse/key bytes, decoding the output into a `VirtualScreen` |

## Ads and trackers

Requests named by EasyList and EasyPrivacy are blocked in both engines.
`:block` counts them, `:block off` and `:block on` switch a site, `:set
block no` turns blocking off. More in [`cs-block`](../cs-block/README.md).

## Tabs that come back

- The open tabs are written to `~/.cellsurf/session` as they change, so they
  return after `q`, after the terminal closes and after a crash. A restored
  tab loads when it is first shown. An address on the command line opens
  after them.
- Addresses and titles come back, with each tab's engine and zoom. The page's
  scroll position and back/forward history do not.
- `restore = no` starts clean. `:restore` reopens the tabs found at the last
  start either way.
- If cellsurf dies twice in a row within 10 s of reopening them, it leaves
  them closed the third time.
- One running cellsurf has the session; a second one neither restores nor
  saves.

## Private tabs

`P` or `:private [address]` opens one; `ᵖ` marks it in the tab bar and the
status line says `PRIVATE`. What it opens is private too (`:normal` is the way
out). Private tabs have cookies and storage of their own, shared among them
and gone when the last one closes. Their addresses are not in the history,
suggestions from them, the session or `X`. A permission allowed for good is
asked for again, and "always" lasts for that tab only. `cellsurf --private`
makes every tab private and writes no history, session or log.

Files you download or bookmark from a private tab stay, and in an ordinary run
Chromium's and the engine's warnings in `~/.cellsurf/*.log` can name an
address a private tab loaded.

## Settings, search and bookmarks

- `:settings` lists the common settings; Enter changes one. `:set search
  brave` does the same from the command line. Both rewrite that line of
  `~/.cellsurf/config` and leave the rest.
- `search` is what typed words that are not an address go to: `duckduckgo`
  (default), `google`, `bing`, `brave`, `startpage`, or your own address with
  `%s` for the words.
- `:import FILE` adds the bookmarks of an HTML export, which Chrome, Firefox,
  Safari and Edge all make. Folders are not kept.

## Keys of your own

Every key of NORMAL mode runs a command, the same that `:` takes. `:keys`
lists them all. To change one, use `:bind KEYS COMMAND`, or a line in
`~/.cellsurf/config`:

```ini
key gn = next-tab
key ctrl+n = new-tab
key , space = open https://news.ycombinator.com
key x = none          # goes to the page
```

- **Keys** are typed one after the other (`gn`, up to 4). A space separates
  those with a name or with `ctrl+`, `alt+` or `shift+`. The names are
  `space`, `enter`, `tab`, `backspace`, `up`, `down`, `left`, `right`, `home`,
  `end`, `pageup`, `pagedown`, `insert`, `delete`, `f1` to `f12`, `hash` (`#`)
  and `equals` (`=`). `:bind` takes no spaces in its keys, so a line like the
  third above goes in the file.
- **Commands** besides those of `?`: `down`, `up`, `left`, `right`,
  `half-down`, `half-up`, `page-down`, `page-up`, `top`, `bottom`, `back`,
  `forward`, `reload`, `hard-reload`, `home`, `parent`, `hint`, `hint-tab`,
  `reader`,
  `new-tab`, `new-private-tab`, `next-tab`, `previous-tab`, `tab N`, `close`,
  `reopen`, `find`, `find-next`, `find-previous`, `zoom-in`, `zoom-out`,
  `zoom-reset`, `command`, `console`, `copy`, `select`, `insert`, `bookmark`,
  `other-engine`.
- `none` leaves a key to the page; `:bind KEYS default` takes your change back.
- Your key replaces every default that starts with it, or that it starts
  with: with `key g = top` there is no `gt`.
- Esc and Ctrl-Q always do what they do. In INSERT mode all other keys go to
  the page.

## Reader view

`gr`, `:reader` or the right-click menu shows only the article of a page, with
its title, author and site; the same again brings the page back as it was. It
works in both engines, with graphics and without.

`reader.js` runs in the page. It goes to where most of the running text is,
copies text, headings, lists, tables, code, pictures and links, and puts them
in the place of the page. Menus, forms, videos, side columns, sharing buttons,
comments and hidden parts stay out. It reads at most 60,000 nodes.

- It needs scripts: with `--no-js` the native engine has no reader view.
- Text inside a frame or a shadow root isn't found.
- A page's scripts can spoil their own page's reader view, and nothing else.

## Scripts and pipes

`--print text`, `md` or `json` loads a page without the interface, writes it
to stdout and exits:

```bash
cellsurf --print md https://example.com > page.md
cellsurf --print md --reader https://en.wikipedia.org/wiki/Terminal | less
cellsurf --print json https://news.ycombinator.com | jq -r '.links[].url'
```

- `text` is what the page shows. `md` keeps headings, lists, links, pictures'
  descriptions, code and tables with headings. `json` is `url` (after
  redirects), `title`, `text` and `links` (`text` and `url` of each that shows).
- `--reader` keeps only the article (see above). Without one you get the whole
  page and a note on stderr.
- The exit status is 1, with a message on stderr, if the page does not load.
  A server's own error page, such as a 404, is a page like any other.
- The page may take 30 seconds to load, and after that gets 5 to fall quiet.
  `--wait MS` gives content that comes late more time.
- It uses your cookies, so pages you are signed in to work; `--temp-profile`
  leaves them out.
- A page's alerts and questions are answered with no: nothing is downloaded.
- It needs scripts. Text inside a frame or a shadow root isn't found, and
  what one answer holds is cut at 4 MiB.
- Nothing in the output can act on a terminal: control characters are taken
  out (in `json`, written as `\u` escapes).

## Watching pages

To be told when a page changes, press `:` on it and type `watch`:

- `:watch` looks every 10 minutes, `:watch 60` every hour (1 minute is the
  least). `:watch 30 reader` compares only the article.
- While cellsurf runs, it loads the page again in a tab you don't see. A change
  shows on the status line (`1 changed (gw)`) and as a desktop notification, if
  your terminal passes those on.
- `gw` (or `:watches`) lists the pages: Enter shows what changed (`-` gone,
  `+` new), `x` stops watching. `:unwatch` stops watching the page in front.
- Watched pages are kept, with their text, in `~/.cellsurf/watched`, and
  looked at again the next time. Private pages can't be watched.

From the command line, `--watch` waits until the page changes, prints what did
and exits (`--every MIN`, `--reader`):

```bash
cellsurf --watch https://example.com/tickets --every 5 && notify-send "tickets changed"
```

Only the text the page shows is compared, so a picture that changes goes
unnoticed, and "5 minutes ago" is ignored. A page that shows something new on
every load (ads, counters) always counts as changed: try `reader`.

## Logins from a password manager

Put `passwords = pass`, `bitwarden` or `1password` in `~/.cellsurf/config` and
start cellsurf again. On a sign-in page, `gp` (or `:password`) lists the
logins for the site; Enter fills one in. cellsurf stores none, and nothing is
filled without that choice. It never submits the form.

- **The exact site only.** A login for `example.com` isn't offered on
  `www.example.com` or the other way round. Only https pages (and this
  computer's own, such as `http://localhost`) get any.
- **`pass`:** name entries after the site, as `example.com` (with a
  `user: NAME` line below the password) or `example.com/NAME`, in any folder.
  `gpg` can't ask for your passphrase inside cellsurf's terminal: use a
  graphical pinentry, or unlock the key first (`pass show` in a shell).
- **Bitwarden:** the `bw` command, unlocked: `export BW_SESSION=$(bw unlock
  --raw)` before starting cellsurf. Logins are matched by their URIs.
- **1Password:** the `op` command, signed in or linked to the desktop app.
  Items are matched by their websites.
- **Not filled:** forms inside frames or shadow roots. In sign-ins of two
  steps, the first `gp` fills the name (if the field says it is one) and the
  second the password.
- `bitwarden` and `1password` have only been tried against made-up answers of
  their commands, not against real accounts.

## Questions to the user

- The browser's own questions (permissions, sign-in, files) cover the toolbar,
  where no page can draw, name the site that asks, and ignore keys and clicks
  for half a second, so that input meant for the page can't answer them.
  Enter alone refuses a permission. A script's dialog stays off the toolbar.
- A question of a tab in the background marks the tab with `?` and waits
  until it is shown. From the second dialog on, `x` silences a site's scripts.
- "Always" and "never" are kept in `~/.cellsurf/permissions`, one line each
  (`allow location https://a.example`), and not with `--temp-profile`.
  `:permissions` lists them with those for this time; `x` takes one back.
- `location = 52.5, 13.4` in the config is what sites that may know your
  location are told; without it they get none.
- In the file picker type a path or part of a name, Tab marks several files,
  Enter opens a folder or takes the file.
- A site with a bad certificate is not opened, and there is no way around it.
- Native engine only: a `<select>` opens a list (type to find, Space marks in
  a multiple one), a date a calendar (arrows, PgUp/PgDn for months), a colour
  a palette. Each also takes the value typed (`2026-12-24`, `#ff8800`).

## Build, run, test

```bash
cargo build --release                         # both engines
cargo build --release --no-default-features   # native engine only
./target/release/cellsurf --engine native https://example.com
cargo test --release -p cellsurf --test e2e   # CELLSURF_E2E_CEF=1 adds the Chromium tests
cargo test --release -p cellsurf --no-default-features --test e2e   # without Chromium
```

The tests that drive Chromium have `chromium` in their names and return early
unless `CELLSURF_E2E_CEF=1` is set.

Keys, mouse, config and terminals are in the [main README](../../README.md).
