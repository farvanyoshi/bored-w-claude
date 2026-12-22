# cs-native: cellsurf's own page engine

Implements `cs_api::Engine`/`Tab` with the from-scratch stack.
- `cs-net` fetches and `cs-html` parses into a `cs-dom` document.
- `cs-css` computes styles, `cs-layout` builds fragments, and `cs-paint`
  draws them with `cs-gfx`/`cs-font`.
- Images are decoded by `cs-codec` on worker threads.
- Pages run JavaScript on [kelp](../kelp/): one VM per document, with the
  DOM written in JavaScript (`src/js/dom.js`). Terminal input arrives as
  DOM events.

## Files

| File | Contents |
|---|---|
| `src/lib.rs` | `NativeEngine` (shared HTTP client, fonts, options; pumps every tab), `NativeOptions`, the image `Decoder` pool, `dump_layout`, `load_settled` (a headless load with its own fonts and JS counters, for `cs-bench`) |
| `src/tab.rs` | `TabCore`: navigation and history, the per-tab loop (`process`), rendering, hover/click/keys/forms, find, hints; `NativeTab` (the `cs_api::Tab` wrapper) |
| `src/tab/scripting.rs` | the JavaScript side of a tab: `js_task` (lend the page to the VM, contain panics, apply the actions scripts queued), the script pipeline (parser-blocking/defer/async/inserted scripts, `DOMContentLoaded`/`load`), timers, animation frames |
| `src/textruns.rs` | text mode (terminals without graphics): the cell-grid fonts, the runs of the last paint, room between table cells |
| `src/anim.rs` | animated GIF/WebP: frame budget, loop counts, per-URL `Player`s, `FrameClock` |
| `src/page.rs` | one loaded document: subresources (stylesheets with `@import`, images, scripts) through `Page::submit`/`on_fetch` (counted in load progress), cascade → layout → paint, `script_kind` |
| `src/js/mod.rs` | `Js`: the VM per document, `HostState` (what natives can reach), `Env` (tab facts), `Action` (effects outside the page), task budget, event hooks into dom.js |
| `src/js/natives.rs` | about 110 Rust primitives that dom.js builds the DOM on (tree, attributes, mutation, queries, layout queries, forms, URL, cookies, timers, storage, requests, …), registered in one table in `natives::install` |
| `src/js/dom.js` | the DOM and window, self-hosted: Node/Element/Document classes, events and dispatch, forms, `location`/`history`, `URL`, `Storage` (backed by `storage.rs`), `MutationObserver`, a simplified `IntersectionObserver`/`ResizeObserver` (one entry per target when it is observed), …; returns the hooks the tab calls |
| `src/js/modules.rs` | module scripts: import maps, module graphs, `import()` / `import.meta` hooks, module script evaluation |
| `src/webfont.rs` | `@font-face`: a small parser for the rules, and `WebFonts`, a page's font files, fetched when a layout first needs them |
| `src/cors.rs` | the network policy for requests pages make themselves: mixed content, the `file:` rule, same-origin, the CORS check and preflight check, forbidden and safelisted headers, module request/response helpers |
| `src/fetch.rs` | one script request as a state machine without I/O (`FetchPlan`): preflight, hop-by-hop redirects, credentials, what the script may see |
| `src/js/net.rs` | natives behind `fetch` and XHR (`fetchStart`, `fetchPull`, `fetchCollect`, `fetchCancel`, the blocking `fetchSync`, `blobUrl`, `formEntries`, `randomBytes`, UTF-8 and charset helpers) and what tells the page about its requests |
| `src/js/requests.rs` | a page's requests under way: one thread each, which follows the `FetchPlan` and reads the body ahead of the script by at most 1 MiB |
| `src/js/net.js` | `Headers`, `Request`, `Response`, `fetch`, `XMLHttpRequest`, `Blob`/`File`, `FormData` (multipart), `FileReader`, `TextEncoder`/`TextDecoder`, `sendBeacon`; compiled together with `dom.js` |
| `src/js/streams.js` | the Streams Standard and the text codec streams, set up when a page first uses them |
| `src/js/crypto.js` | `crypto.getRandomValues` and `crypto.randomUUID` |
| `src/js/clone.rs` | structured clone: a value as a flat list of nodes that can go to another realm or thread, and transfers |
| `src/js/messaging.rs` | message ports: the channels behind `MessageChannel`, `BroadcastChannel` and `postMessage`, and the queue of ports with messages to deliver |
| `src/js/messaging.js` | `structuredClone`, `MessageChannel`, `MessagePort`, `BroadcastChannel`, `window.postMessage` |
| `src/js/sockets.rs` | a page's WebSocket connections: one thread each, and the queue of what they received |
| `src/js/worker.rs` | dedicated workers: a thread with a VM each, its event loop, and what its owner hears of it |
| `src/js/worker.js` | `Worker`, and the globals of a worker |
| `src/js/websocket.js` | `WebSocket`, `CloseEvent` |
| `src/js/eventsource.js` | `EventSource`, over the requests of `net.js` |
| `src/storage.rs` | Web Storage: per-origin areas with the 5 MiB quota, the shared `Store` (files in `storage_dir`, the change log for `storage` events) |
| `src/js/store.rs` | natives behind `localStorage` and `sessionStorage` |
| `src/tests/streaming.rs` | tests of streams, streamed bodies, blob URLs and `crypto`, with servers that decide when each byte is sent |
| `src/tests/messaging.rs`, `src/tests/sockets.rs`, `src/tests/workers.rs` | tests of message ports and structured clone; of `WebSocket` and `EventSource`; of workers |
| `src/tests.rs` | headless tests: fixture pages in a temp dir or on loopback HTTP servers (`serve`), a harness `H` (open, `open_url`, `js`, `wait_js`, `click`, `key`, `console`, `wait`) |
| `tests/campaign.rs` | seeded mutations through the parsers that read untrusted data (fonts, HTML, CSS, URLs, JavaScript): no panic, and every URL survives serialize-then-parse. 2 rounds per seed by default (a few seconds); `CAMPAIGN=n` for more, `ONLY=font\|html\|css\|url\|js` for one target |
| `tests/https.rs` | end to end over HTTPS (`openssl s_server` with a test certificate trusted through `SSL_CERT_FILE`, so it needs a process of its own): an https page can't fetch, XHR or load images over plain http. Skipped when `openssl` is missing |

How it works: ARCHITECTURE.md, "JavaScript in the native engine". The
headline ideas are lending, wrappers, the self-hosted DOM and
containment.

## Status

**Works:**
- HTML, CSS (cascade, `@media`, `var()`, `calc()`, nesting);
- block, inline, float, flex, table and positioned layout;
- web fonts (WOFF2, WOFF, TrueType, OpenType/CFF, variable), shown as with
  `font-display: swap`: at most 400 files and 128 MiB a page;
- images, forms, links, history, find, hints;
- scripts in document order, the DOM, events from the terminal, timers,
  `location`/`history`, cookies;
- module scripts, import maps, `import()` and `import.meta`, with CORS for
  cross-origin modules;
- `fetch` and `XMLHttpRequest` (async and sync) with the same-origin policy,
  CORS and preflights; bodies as streams, `FormData`, `Blob`, `FileReader`,
  text codecs; `blob:` URLs, `<a download>`;
- the Streams Standard (byte streams included); `crypto.getRandomValues`
  and `randomUUID`;
- `structuredClone` with transfers, `MessageChannel`, `BroadcastChannel`
  (between tabs of one origin), `window.postMessage`;
- `WebSocket` (cookies go only to hosts of the page's own site) and
  `EventSource`;
- dedicated workers, classic and module (no `SharedWorker`; credentials
  "include" doesn't reach a module worker's cross-origin imports);
- `localStorage` (persistent, shared by tabs, `storage` events) and
  `sessionStorage`; `MutationObserver`; `matchMedia` change events;
  unhandled-rejection reporting.

**Next:** see the order of work in [HANDOFF.md §4](../../HANDOFF.md).
Inner scrolling, CSS grid, transforms and WebP are done; SVG remains.

**Inner scrolling.** `Page::scroll_offsets` holds the offset of each
scrolled container, copied into the layout after every relayout
(`LayoutResult::apply_scroll`, which clamps them). The wheel and the
arrow and page keys scroll the innermost scroll container around the
pointer (keys: around the focus or the last click) that the user may
scroll (`auto`/`scroll`) and that can still move that way, else the page.
A container that moved gets a `scroll` event that does not bubble.

## Rules for changes here

- Every JS entry goes through `TabCore::js_task`, which contains panics. A
  task runs between `Js::start_task`/`end_task` (3 s budget).
- Every other entry point (parsing, style, layout, paint, input,
  navigation) runs inside `TabCore::contained`: a panic there ends the page
  (an error page replaces it), not the browser. An allocation failure is
  not a panic and still ends the process (F9 in VERIFICATION.md).
- Rust code that holds kelp objects across JS calls must root them
  (`natives::retain`/`release`).
- Test new features under GC stress too:
  `KELP_GC_STRESS=7 cargo test --release -p cs-native`.

## Limits

| What | Limit | Where |
|---|---|---|
| one task (script, listener, timer, module evaluation) | 3 s | `js::TASK_BUDGET` |
| a synchronous `XMLHttpRequest` | 10 s, not charged to the task | `js/net.rs` `SYNC_LIMIT` |
| the parser waiting for a blocking script | 15 s, then the script is skipped | `tab/scripting.rs` `SCRIPT_TIMEOUT` |
| style sheets holding back the first render | 3 s | `page.rs` `BLOCKING_TIMEOUT` |
| style sheets / images per page | 120 / 400 | `page.rs` `MAX_SHEETS`, `MAX_IMAGES` |
| script requests at once per page | 64; more wait, and beyond 1024 they fail (cs-net limits the connections to one server) | `js/requests.rs` |
| a response body the script isn't reading | 1 MiB is read ahead | `js/requests.rs` `READ_AHEAD` |
| `<a download>` at once | 10 | `tab.rs` `MAX_DOWNLOADS` |
| WebSockets per page | 100; messages up to 64 MiB; 1 MiB is read ahead of the script | `js/sockets.rs` |
| workers | 32 per page (or worker) and 128 in all; 512 MiB each; no time limit, as they don't block the page | `js/worker.rs` |
| message ports per page | 10,000; waiting messages count as the page's memory | `js/messaging.rs` `MAX_PORTS` |
| a `fetch` or XHR response body | 64 MiB | `fetch.rs` `MAX_BODY` |
| `localStorage` per origin | 5 MiB | `storage.rs` `QUOTA` |

Every response is also bounded by cs-net (256 MiB), and the parsers and
decoders below have their own limits (see their READMEs).

## Tests

```bash
cargo test --release -p cs-native
KELP_GC_STRESS=7 cargo test --release -p cs-native
CAMPAIGN=400 cargo test --release -p cs-native --test campaign   # a longer parser campaign
```
