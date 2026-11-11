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
| `src/lib.rs` | `NativeEngine` (shared HTTP client, fonts, options; pumps every tab), `NativeOptions`, the image `Decoder` pool, `dump_layout` |
| `src/tab.rs` | `TabCore`: navigation and history, the per-tab loop (`process`), rendering, hover/click/keys/forms, find, hints; `NativeTab` (the `cs_api::Tab` wrapper) |
| `src/tab/scripting.rs` | the JavaScript side of a tab: `js_task` (lend the page to the VM, contain panics, apply the actions scripts queued), the script pipeline (parser-blocking/defer/async/inserted scripts, `DOMContentLoaded`/`load`), timers, animation frames |
| `src/page.rs` | one loaded document: subresources (stylesheets with `@import`, images, scripts) through `Page::submit`/`on_fetch` (counted in load progress), cascade → layout → paint, `script_kind` |
| `src/js/mod.rs` | `Js`: the VM per document, `HostState` (what natives can reach), `Env` (tab facts), `Action` (effects outside the page), task budget, event hooks into dom.js |
| `src/js/natives.rs` | ~80 Rust primitives that dom.js builds the DOM on (tree, attributes, mutation, queries, layout queries, forms, URL, cookies, timers, …) |
| `src/js/dom.js` | the DOM and window, self-hosted: Node/Element/Document classes, events and dispatch, forms, `location`/`history`, `URL`, storage (in-memory today), observers (stubs), …; returns the hooks the tab calls |
| `src/js/modules.rs` | module scripts: import maps, module graphs, `import()` / `import.meta` hooks, module script evaluation |
| `src/cors.rs` | the network policy for requests pages make themselves: mixed content, the `file:` rule, same-origin, the CORS check and preflight check, forbidden and safelisted headers, module request/response helpers |
| `src/fetch.rs` | one script request as a state machine without I/O (`FetchPlan`): preflight, hop-by-hop redirects, credentials, what the script may see |
| `src/js/net.rs` | natives behind `fetch` and XHR (`fetchStart`, `fetchCancel`, the blocking `fetchSync`, `formEntries`, UTF-8 and charset helpers) and `Js::fetch_done` |
| `src/js/net.js` | `Headers`, `Request`, `Response`, `fetch`, `XMLHttpRequest`, `Blob`/`File`, `FormData` (multipart), `FileReader`, `TextEncoder`/`TextDecoder`, `sendBeacon`; compiled together with `dom.js` |
| `src/storage.rs` | Web Storage: per-origin areas with the 5 MiB quota, the shared `Store` (files in `storage_dir`, the change log for `storage` events) |
| `src/js/store.rs` | natives behind `localStorage` and `sessionStorage` |
| `src/tests.rs` | headless tests: fixture pages in a temp dir or on loopback HTTP servers (`serve`), a harness `H` (open, `open_url`, `js`, `wait_js`, `click`, `key`, `console`, `wait`) |

How it works: ARCHITECTURE.md, "JavaScript in the native engine". The
headline ideas are lending, wrappers, the self-hosted DOM and
containment.

## Status

**Works:**
- HTML, CSS (cascade, `@media`, `var()`, `calc()`, nesting);
- block, inline, float, flex, table and positioned layout;
- images, forms, links, history, find, hints;
- scripts in document order, the DOM, events from the terminal, timers,
  `location`/`history`, cookies;
- module scripts, import maps, `import()` and `import.meta`, with CORS for
  cross-origin modules;
- `fetch` and `XMLHttpRequest` (async and sync) with the same-origin policy,

  CORS and preflights; `FormData`, `Blob`, `FileReader`, text codecs;
- `localStorage` (persistent, shared by tabs, `storage` events) and
  `sessionStorage`; `MutationObserver`; `matchMedia` change events;
  unhandled-rejection reporting.

**Next:** see the order of work in [HANDOFF.md §4](../../HANDOFF.md).
Layout comes after the JavaScript engine round: inner scrolling, CSS grid,
transforms, SVG, WebP.

## Rules for changes here

- Every JS entry goes through `TabCore::js_task`, which contains panics. A
  task runs between `Js::start_task`/`end_task` (3 s budget).
- Rust code that holds kelp objects across JS calls must root them
  (`natives::retain`/`release`).
- Test new features under GC stress too:
  `KELP_GC_STRESS=7 cargo test --release -p cs-native`.

## Tests

```bash
cargo test --release -p cs-native
KELP_GC_STRESS=7 cargo test --release -p cs-native
```
