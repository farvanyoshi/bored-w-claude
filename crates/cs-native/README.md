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
| `src/lib.rs` | `NativeEngine` (shared HTTP client, fonts, options; pumps every tab), `NativeOptions`, private tabs (a second set of the shared state, in memory only), the image `Decoder` pool, `dump_layout`, `load_settled` (a headless load with its own fonts and JS counters, for `cs-bench`) |
| `src/tab.rs` | `TabCore`: navigation and history, the per-tab loop (`process`), rendering, hover/click/keys/forms, find, hints; `NativeTab` (the `cs_api::Tab` wrapper) |
| `src/tab/scripting.rs` | the JavaScript side of a tab: `js_task` (lend the page to the VM, contain panics, apply the actions scripts queued), the script pipeline (parser-blocking/defer/async/inserted scripts, `DOMContentLoaded`/`load`), timers, animation frames |
| `src/tab/frames.rs` | the frames of a page, each a `TabCore` of its own: loading, size and place, drawing, input, focus, messages, find and hints |
| `src/tab/editing.rs` | selecting and editing by the user: presses and drags, keys, copy, cut and paste, the caret of keyboard selection, `selectionchange` |
| `src/selection.rs` | the text model of a laid-out page (`Flow`): which place is under a point, where a caret goes from there, what a selection copies and where it is drawn |
| `src/fields.rs` | selection, scrolling and undo in `<input>` and `<textarea>` |
| `src/forms.rs`, `src/tab/forms.rs`, `src/js/forms.rs` | forms: what is submitted; validating, submitting, resetting, the pickers and the keys of controls; the natives behind the form interfaces and `ElementInternals` |
| `src/tab/asking.rs`, `src/js/asking.rs`, `src/js/asking.js` | questions to the user: script dialogs, permissions, files, sign-in (see below); the script part is set up when a page first uses it |
| `src/frame.rs` | `Tree`, what the windows of a tab know of each other: origins, policies, names, who may navigate whom, messages, clicks, and the limits on all of it |
| `src/origin.rs`, `src/csp.rs` | the origin and sandbox of a document; its Content-Security-Policy (header and `<meta>`; not `style=` attributes, Trusted Types or reports), `integrity`, and `X-Frame-Options` |
| `src/textruns.rs` | text mode (terminals without graphics): the cell-grid fonts, the runs of the last paint, room between table cells |
| `src/anim.rs` | animated GIF/WebP: frame budget, loop counts, per-URL `Player`s, `FrameClock` |
| `src/css_anim.rs`, `src/js/motion.rs`, `src/js/animate.js` | CSS animations, transitions and `element.animate()`: timing, events and frame pacing; only elements in view ask for frames, and `animate.js` is compiled when a page first uses it. `getAnimations()` lists only `animate()` ones |
| `src/page.rs` | one loaded document: subresources (stylesheets with `@import`, images, scripts) through `Page::submit`/`on_fetch` (counted in load progress; while the parser waits for a script, `load_ahead` asks for the scripts and sheets after it), cascade → layout → paint, `script_kind` |
| `src/stale.rs`, `src/geometry.rs` | which elements to lay out again after a change; where each element's fragments are, for scripts |
| `src/js/mod.rs` | `Js`: the VM per document, `HostState` (what natives can reach), `Env` (tab facts), `Action` (effects outside the page), task budget, event hooks into dom.js |
| `build.rs` | packs the scripts of `src/js` into the program: without comment lines, compressed |
| `src/js/natives.rs` | about 110 Rust primitives that dom.js builds the DOM on (tree, attributes, mutation, queries, layout queries, forms, URL, cookies, timers, storage, requests, …), registered in one table in `natives::install` |
| `src/js/dom.js` | the DOM and window, self-hosted: Node/Element/Document classes, events and dispatch, forms, `location`/`history`, `URL`, `Storage` (backed by `storage.rs`), `MutationObserver`, `customElements`, `IntersectionObserver`, `ResizeObserver`, …; returns the hooks the tab calls |
| `src/js/custom.rs` | custom elements: definitions, which elements are upgraded, and the queue of reactions the mutating primitives fill and `dom.js` runs (`runReactions`) |
| `src/js/shadow.rs`, `src/js/shadow.js` | `attachShadow`, `ShadowRoot`, slots and `slotchange`, `adoptedStyleSheets`, and the path of events through shadow trees |
| `src/page/shadow.rs` | which style sheets each shadow root and the document's `adoptedStyleSheets` give the cascade |
| `src/js/geometry.rs` | `IntersectionObserver` and `ResizeObserver`: one layout walk measures all targets (`measure`), when the observers are due (`Schedule`), the rounds of a frame (`Js::run_observers`) |
| `src/js/modules.rs` | module scripts: import maps, module graphs, `import()` / `import.meta` hooks, module script evaluation |
| `src/webfont.rs` | `@font-face`: a small parser for the rules, and `WebFonts`, a page's font files, fetched when a layout first needs them |
| `src/cors.rs` | the network policy for requests pages make themselves: mixed content, the `file:` rule, same-origin, the CORS check and preflight check, forbidden and safelisted headers, module request/response helpers |
| `src/fetch.rs` | one script request as a state machine without I/O (`FetchPlan`): preflight, hop-by-hop redirects, credentials, what the script may see |
| `src/js/net.rs` | natives behind `fetch` and XHR (`fetchStart`, `fetchPull`, `fetchCollect`, `fetchCancel`, the blocking `fetchSync`, `blobUrl`, `formEntries`, `randomBytes`, UTF-8 and charset helpers) and what tells the page about its requests |
| `src/js/requests.rs` | a page's requests under way: one thread each, which follows the `FetchPlan` and reads the body ahead of the script by at most 1 MiB |
| `src/js/net.js` | `Headers`, `Request`, `Response`, `fetch`, `XMLHttpRequest`, `Blob`/`File`, `FormData` (multipart), `FileReader`, `TextEncoder`/`TextDecoder`, `sendBeacon`; compiled together with `dom.js` |
| `src/js/canvas/` | the 2D canvas: `mod.rs` (the bitmap, state, shadows, limits, tainting), `ctx.rs` (the context's methods and properties, `Path2D`), `image.rs` (`drawImage`, patterns, `ImageBitmap`, `ImageData`, PNG export), `path.rs`, `text.rs`; the pixels are cs-gfx's `canvas2d` |
| `src/js/canvas/webgl.rs`, `src/js/webgl.js` | WebGL: between scripts and the crate `cs-gl`; the interfaces, constants and extensions |
| `src/js/canvas.js` | the canvas interfaces around those natives, `OffscreenCanvas`, `createImageBitmap`, `DOMMatrix`, `DOMPoint`; compiled together with `dom.js` |
| `src/images.rs` | `<img>` beyond showing it: `crossorigin` requests, images outside the document (`new Image()`), `load`/`error` events, which images a canvas may read |
| `src/media/` | `<video>` and `<audio>`: `mod.rs` (the elements' state, events, limits), `load.rs` (requests with byte ranges, local files), `controls.rs` (mouse and keys on the controls cs-paint draws), `captions.rs` (subtitles), `record.rs` (recordings, encoded on a thread each), `source.rs` (Media Source Extensions: which element plays which `MediaSource`); cs-player plays |
| `src/js/media.rs`, `src/js/media.js` | the interfaces of the two, the promises of `play()`, text tracks; compiled together with `dom.js` |
| `src/js/media-source.js` | `MediaSource`, `SourceBuffer`; set up when a page first uses one |
| `src/js/record.js` | `MediaRecorder`, `MediaStream` and its tracks, `captureStream()`; set up when a page first uses one |
| `src/js/streams.js` | the Streams Standard and the text codec streams, set up when a page first uses them |
| `src/js/crypto.js` | `crypto.getRandomValues` and `crypto.randomUUID` |
| `src/js/ranges.rs`, `src/js/range.js` | `Range`, `Selection`, the clipboard; the ends of a range live in cs-dom (`LiveRange`) and follow changes to the document |
| `src/js/edit.js` | `contenteditable`: typing, deleting, splitting and joining blocks, pasting, `execCommand` and the `beforeinput`/`input` events; set up on first use |
| `src/js/clone.rs` | structured clone: a value as a flat list of nodes that can go to another realm or thread, and transfers |
| `src/js/messaging.rs` | message ports: the channels behind `MessageChannel`, `BroadcastChannel` and workers, and the queue of ports with messages to deliver |
| `src/js/messaging.js` | `structuredClone`, `MessageChannel`, `MessagePort`, `BroadcastChannel`, and receiving messages |
| `src/js/sockets.rs` | a page's WebSocket connections: one thread each, and the queue of what they received |
| `src/js/worker.rs` | dedicated workers: a thread with a VM each, its event loop, and what its owner hears of it |
| `src/js/worker.js` | `Worker`, and the globals of a worker |
| `src/js/websocket.js` | `WebSocket`, `CloseEvent` |
| `src/js/eventsource.js` | `EventSource`, over the requests of `net.js` |
| `src/js/frames.rs`, `src/js/frames.js` | the `window` of another frame and messages to it; compiled together with `dom.js` |
| `src/storage.rs` | Web Storage: per-origin areas with the 5 MiB quota, the shared `Store` (files in `storage_dir`, the change log for `storage` events) |
| `src/js/store.rs` | natives behind `localStorage` and `sessionStorage` |
| `src/idb.rs` | the IndexedDB store: databases per origin, ordered keys, indexes, undo on abort, the 50 MiB quota, one file per origin |
| `src/js/idb.js`, `idb.rs` | the `indexedDB` API (key and value encoding, transactions, cursors, upgrades) and the native behind it |
| `src/tests.rs`, `src/tests/components.rs`, `src/tests/selection.rs`, `src/tests/canvas.rs` | headless tests: fixture pages in a temp dir or on loopback HTTP servers (`serve`), a harness `H` (open, `open_url`, `js`, `wait_js`, `click`, `key`, `console`, `wait`) |
| `src/tests/streaming.rs` | tests of streams, streamed bodies, blob URLs and `crypto`, with servers that decide when each byte is sent |
| `src/tests/asking.rs` | questions to the user, and that pages can't answer, repeat or fake them |
| `src/tests/forms.rs` | validation, the pickers, the keys of controls, form-associated elements |
| `src/tests/messaging.rs`, `src/tests/sockets.rs`, `src/tests/workers.rs` | tests of message ports and structured clone; of `WebSocket` and `EventSource`; of workers |
| `src/tests/frames.rs` | tests of frames: two loopback servers are two sites (`127.0.0.1` and `localhost`) |
| `src/tests/media.rs` | tests of video and audio: the clips in `tests/fixtures/media`, with a mixer that the test moves in place of the speakers |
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
  unhandled-rejection reporting;
- custom elements (autonomous and `is=`), `IntersectionObserver` and
  `ResizeObserver`, compared with Chromium in `tests/differential/dom`;
- the 2D canvas (see below), `load` and `error` on images;
- `<iframe>`s (see below).

**Next:** see the order of work in [HANDOFF.md §4](../../HANDOFF.md).
Inner scrolling, CSS grid, transforms and WebP are done; SVG remains.

**Custom elements.** A primitive that changes the tree queues reactions
(upgrade, connected, disconnected, attribute, adopted) and runs them before
it returns to the script; `together` in `dom.js` holds them for methods made
of several primitives. Differences from browsers:
- elements the parser makes are upgraded when it pauses for a script or
  ends, so constructors and `connectedCallback` already see attributes and
  children;

**Forms.** What a form holds and what is wrong with it is in cs-dom
`forms.rs`, one answer for scripts, `:invalid` and submitting, with and
without scripts.
- Submitting (a button, Enter, `requestSubmit()`) stops at the first field
  that is wrong: it takes the focus, the status line says why, and `invalid`
  and `:user-invalid` follow. `novalidate`, `formnovalidate` and `submit()`
  skip this.
- `<select>`, the date and time inputs and colours open a picker that the
  shell draws (`DialogKind::Choose` and `Value`), once per click or key and
  never for a script alone. On a focused field the arrows move a select (and
  letters find an option), a slider (which also drags), a number and a date.
- Elements of a page's own with `formAssociated` submit their
  `setFormValue`, take part in validation and hear of reset and disabling.
- Missing: the list of `<datalist>` suggestions, and
  `formStateRestoreCallback`.

**Shadow trees.** The tree is cs-dom's: a shadow root is a fragment with no
parent, tied to its host, so queries and `getElementById` stay inside one
tree. Layout, painting, the keyboard, find, selection and pointer hits follow
the flat tree (`Document::flat_children`), where a host shows its shadow tree
and a slot the nodes assigned to it. Events go from a node to its slot, then
up to the shadow root and on to the host if `composed`; `eventPath`
(`js/shadow.rs`) says what each step sees as `target` and `relatedTarget`.
`<style>`, `<link>` and `adoptedStyleSheets` of a shadow root apply to its
tree (`page/shadow.rs`). Missing: `innerText` and copying across the edge of
a tree follow the DOM order, `getHTML` leaves shadow trees out, and
`:focus` does not match a host whose tree holds the focus.

**Observers.** `TabCore::render` runs them between layout and paint, when a
layout, a scroll or the viewport changed (`Page::moves` and the scroll
position), at most once per frame.

**Inner scrolling.** `Page::scroll_offsets` holds the offset of each
scrolled container, copied into the layout after every relayout
(`LayoutResult::apply_scroll`, which clamps them). The wheel and the
arrow and page keys scroll the innermost scroll container around the
pointer (keys: around the focus or the last click) that the user may
scroll (`auto`/`scroll`) and that can still move that way, else the page.
A container that moved gets a `scroll` event that does not bubble.

**Frames.** An `<iframe>` holds a whole `TabCore` with a VM of its own, and
draws into the page's picture. What needs both sides goes through the
`Tree`, which checks origins in Rust: a page never holds an object of
another one.
- Same-origin frames can read each other's `location`, `name` and
  `document.URL`, and write a document (`document.open`, `write`). Built-ins
  (`JSON`, `Array`, `setTimeout`, …) read from such a frame are the page's own,
  as they were before its scripts ran. There is no other access to another
  frame's DOM or globals, which browsers would allow within one origin. Use
  `postMessage`.
- `srcdoc` and `about:blank` have the origin and policies of the page around
  them; `sandbox`, `data:` and refused pages get an origin like no other.
  `X-Frame-Options`, `frame-ancestors`, `frame-src` and mixed content are
  enforced after every redirect too.
- Cookies, storage and the HTTP cache of another site's frame are apart from
  what that site has in a tab of its own, and `SameSite` cookies stay home.
- A frame of another site can't show dialogs or take the focus. It may
  navigate the tab, open one or save a file only within 5 s of a click in it.
- All frames of a tab share the 3 s of a task and the browser's memory limit;
  a panic ends only the frame. Frames without scripts have no VM (about
  80 KiB each; with one, 2 to 4 MiB).
- Missing: pages in `<object>`, `<embed>` and `<frameset>`, `allow`
  (permissions), and an `IntersectionObserver` that sees past its own frame.

**Selection and copying.** Dragging, double and triple clicks, Shift and
the arrow keys, Ctrl-A and the shell's `v` select across elements, and text
modes show it reversed. Copied text is laid out as the page shows it (a line
for a block, a tab between table cells, nothing hidden or `user-select:
none`), and becomes a `TabEvent::Copy`: the engine never touches a clipboard
itself.
- A page may write to the clipboard only just after a click or a key, and
  only the last of many writes counts (the shell also takes at most two a
  second). Reading it is always refused. It sees pasted text in the `paste` event, as
  that is the user's action.
- Missing: a selection that spans frames, dragging selected text, and rich
  formats (only `text/plain` is copied and pasted).

**Questions to the user.**
- `alert()`, `confirm()` and `prompt()` wait for the answer (the shell's
  `Ask`); the wait isn't charged to the task, and other tabs pause. In a tab in
  the background `confirm()` and `prompt()` are cancelled at once and an alert
  waits until the tab is shown.
- The rest are `Question`s kept in Rust with their number: only the shell can
  answer, once, and they go with the page or the frame that asked.
- Location and notifications: https (or loopback) pages, and frames of the
  tab's own site. The place is `NativeOptions::location`. A page may ask to
  send notifications only after a click. Decisions are `Asking::decided`.
- `<input type=file>` opens the picker once per click or key press, and never
  for a script alone. The page gets the names and contents, not the paths; at
  most 64 MiB and 10,000 files at once, and links in a folder are left out.
- A page behind HTTP Basic asks for a sign-in; `401` answers to a page's own
  requests, images and frames never do. The question comes with the server's
  page for strangers on show, which stays when it is cancelled.
- A refused certificate gives a page that says why, with no way past it.
- Missing: cameras and microphones (a hint to use Chromium instead), Digest
  sign-in, `beforeunload`.

**Video and audio.** `<video>`, `<audio>` and `new Audio()` play WebM, MP4,
Ogg, MP3, FLAC and WAV files with VP8, 8-bit VP9, AV1, Opus, Vorbis, FLAC
and MP3 (cs-media decodes, cs-player keeps time, cs-audio is the sound). Not H.264,
H.265 and AAC, which are patented, nor HLS or DRM. Until the user has clicked or typed in the page it may
start only what is muted or has no sound; else `play()` rejects with
`NotAllowedError`. `controls` are drawn by cs-paint, in text mode with
characters; with the focus, Space or `k` plays and pauses, the arrows skip
5 s and change the volume, `m` mutes, `c` changes the subtitles. A file that can't be played says why
in its place and in the console. Pictures nobody sees aren't decoded, and
visible ones only as large as they are shown.

**Subtitles.** The WebVTT files of `<track>` elements and the cues of scripts
(`addTextTrack`, `VTTCue`) are shown over the picture, by cs-paint, at the
place their settings say; `enter`, `exit` and `cuechange` come on time. The CC
button and `c` go through the tracks, the one in the browser's language first,
and then turn them off. media.js has the tracks and says which cues are on;
`media/captions.rs` keeps what is shown and asks again when that changes. So
there are no subtitles without scripts (`--no-js`). Missing: `::cue` and
`STYLE` blocks, regions, vertical text (written across instead), and tracks
inside media files.

**Media Source Extensions.** `MediaSource` and `SourceBuffer` take WebM and
fragmented MP4 with those codecs in pieces, as sites that stream do: both
append modes, offsets, windows, `remove`, live ranges. All source buffers
have to be there before the first one's set-up data is complete, a source
buffer keeps its codecs, and there are no tracks to choose from
(`audioTracks`). A `Content-Security-Policy` that has `media-src` must name
`blob:`, as in other browsers.

`MediaRecorder` records what `captureStream()` of a canvas, a video or an
audio element gives to WebM with VP8 and Opus: at most 30 pictures a second,
unchanged ones once a second, and left out when the encoder can't keep up.
A track is only a source for recordings (`srcObject` doesn't take streams),
and there is no camera or microphone.

**Canvas.** `getContext("2d")` on `<canvas>` and `OffscreenCanvas`: paths,
text, images, patterns, gradients, transforms, clips, shadows, all 26
compositing modes, pixel access and PNG export. A canvas gets its pixels on
the first drawing, and the page repaints only when a canvas in the document
was drawn on. An image makes a canvas unreadable (`SecurityError`) unless it
is the page's own, a `data:` URL, or passed a CORS check; a redirect or a
`file:` URL never counts as the page's own. Missing: `filter`,
`captureStream`, `direction: inherit`, and JPEG or WebP export (a PNG comes
instead, as the standard asks). A canvas element is kept as long as its page,
like every node, so scripts that make many should reuse them or use
`OffscreenCanvas`, which is collected.

**WebGL.** `getContext("webgl")` and `"webgl2"` draw in software (crate
`cs-gl`), on several cores. A drawing that lasts past its script's time loses
the context. `failIfMajorPerformanceCaveat` gets `null`, `antialias` is always
false. Missing: transform feedback, compressed textures, pixel buffers.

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
| IndexedDB per origin | 50 MiB, 64 databases | `idb.rs` `QUOTA`, `MAX_DATABASES` |
| a canvas | 32767 pixels a side, 32 Mpx; past them it stays blank | `js/canvas/mod.rs` `MAX_SIDE`, `MAX_PIXELS` |
| all bitmaps of a page (canvases, `ImageBitmap`s, patterns, WebGL's textures and buffers) | 256 MiB | `js/canvas/mod.rs` `MAX_PAGE_BYTES` |
| a canvas path / its stroke | 1 M segments / 512 K points | `js/canvas/path.rs` |
| a canvas string | 65,536 characters | `js/canvas/text.rs` `MAX_CHARS` |
| media files open at once | 16; the ones paused longest close, and open again when they play | `media/mod.rs` `MAX_PLAYERS` |
| a media file | 48 MiB kept, 12 MiB read ahead | cs-player `source.rs` |
| subtitles | 10 at once, 1,000 characters and 12 lines each; a file: 4 MiB, 20,000 cues | `js/media.rs`, `media/captions.rs`, cs-media `webvtt.rs` |
| media elements of a page | 2,000 | `media/mod.rs` `MAX_ELEMENTS` |
| `MediaSource`s of a page / source buffers of one / their media | 100 / 16 / 160 MiB | `media/source.rs`, cs-player `feed.rs` |
| recordings at once / waiting for the page | 8 / 256 MiB each | `media/record.rs` |
| undo in a text field | 200 changes, 1 MiB | `fields.rs` `MAX_UNDO` |
| undo in a rich text box | 300 changes | `js/edit.js` `MAX` |
| files a page is given at once | 64 MiB, 10,000 files | `tab/asking.rs` |
| frames | 8 deep, 100 a tab, none when less than 16 MiB of memory is left | `frame.rs` `MAX_DEPTH`, `MAX_FRAMES`, `ROOM` |
| messages between frames waiting in a tab | 10,000 and 64 MiB | `frame.rs` `MAX_MAIL`, `MAX_MAIL_BYTES` |

Every response is also bounded by cs-net (256 MiB), and the parsers and
decoders below have their own limits (see their READMEs).

## Tests

```bash
cargo test --release -p cs-native
KELP_GC_STRESS=7 cargo test --release -p cs-native
CAMPAIGN=400 cargo test --release -p cs-native --test campaign   # a longer parser campaign
```
