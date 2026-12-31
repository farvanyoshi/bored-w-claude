// The DOM for the native engine, self-hosted on kelp (like kelp's own
// prelude.js). Evaluated once per page as a function of `N`, the native
// primitives (crates/cs-native/src/js/natives.rs), which only this file
// can reach, and `G`, the global object. Returns the hooks the tab calls
// to dispatch events.
//
// Nodes are host objects created by the engine with one of the prototypes
// registered below; their state lives in the document, so every accessor
// asks `N`. Listeners and handlers live on the wrapper under private
// symbols. Objects with named properties (`dataset`, Storage, the
// WindowProperties object behind `window`) are Proxies over the engine's
// state, so they are live in both directions.

(function (N, G) {
  "use strict";

  const builtins = Object.getOwnPropertyNames(G);
  const I = Symbol("internal");
  const LISTENERS = Symbol("listeners");
  const HANDLERS = Symbol("handlers");
  // what a target outside the tree bubbles to
  const PARENT = Symbol("parent");
  const COMPILED = Symbol("compiled");
  const CACHE = Symbol("cache");
  const hidden = N.hide;
  const define = (proto, props) => {
    for (const k of Reflect.ownKeys(props)) {
      const d = Object.getOwnPropertyDescriptor(props, k);
      d.enumerable = false;
      Object.defineProperty(proto, k, d);
    }
  };
  const illegal = () => {
    throw new TypeError("Illegal constructor");
  };
  const str = (v) => (v == null ? "" : String(v));

  // ---------------------------------------------------------- errors

  const CODES = {
    IndexSizeError: 1, HierarchyRequestError: 3, WrongDocumentError: 4, InvalidCharacterError: 5,
    NoModificationAllowedError: 7, NotFoundError: 8, NotSupportedError: 9, InUseAttributeError: 10, InvalidStateError: 11,
    SyntaxError: 12, InvalidModificationError: 13, NamespaceError: 14, InvalidAccessError: 15,
    TypeMismatchError: 17, SecurityError: 18, NetworkError: 19, AbortError: 20, URLMismatchError: 21,
    QuotaExceededError: 22, TimeoutError: 23, InvalidNodeTypeError: 24, DataCloneError: 25,
  };
  class DOMException extends Error {
    constructor(message, name) {
      super(message === undefined ? "" : String(message));
      hidden(this, "name", name === undefined ? "Error" : String(name));
      if (typeof this.stack === "string") hidden(this, "stack", this.stack.replace(/^Error/, this.name));
    }
    get code() {
      return CODES[this.name] || 0;
    }
  }
  for (const [k, v] of Object.entries(CODES)) {
    const c = k.replace(/([a-z])([A-Z])/g, "$1_$2").toUpperCase().replace(/_ERROR$/, "_ERR");
    DOMException[c] = v;
  }
  const domError = (name, msg) => new DOMException(msg, name);

  const errorText = (e) => {
    if (e && typeof e === "object" && typeof e.stack === "string" && e.stack) return e.stack;
    try {
      return String(e);
    } catch (_) {
      return "<error>";
    }
  };
  // An error nobody caught (`init` is for its ErrorEvent): `error` fires at
  // the global object, and unless a handler prevents it, it goes on to a
  // worker's owner or the console. An error in such a handler doesn't get
  // another `error` event.
  let unhandled = null, reporting = false;
  const raise = (init, text) => {
    if (!reporting) {
      reporting = true;
      try {
        if (!fire(G, new ErrorEvent("error", init))) return;
      } finally {
        reporting = false;
      }
    }
    if (unhandled) unhandled(init);
    else N.log("error", text());
  };
  const reportError = (e) => {
    const stack = e && typeof e === "object" && typeof e.stack === "string" ? e.stack : "";
    const at = /(?:\(| at )([^\s()]+?):(\d+)(?::(\d+))?\)?$/m.exec(stack) || ["", "", 0, 0];
    const text = "Uncaught " + errorText(e);
    raise({ message: text.split("\n    at ")[0], filename: at[1], lineno: +at[2], colno: +(at[3] || 0), error: e, cancelable: true }, () => text);
  };

  // ---------------------------------------------------------- events

  const eventState = (type, init) => ({
    type: String(type),
    bubbles: !!(init && init.bubbles),
    cancelable: !!(init && init.cancelable),
    composed: !!(init && init.composed),
    target: null,
    current: null,
    phase: 0,
    canceled: false,
    stop: false,
    stopNow: false,
    trusted: false,
    passive: false,
    dispatching: false,
    ready: true,
    path: null,
    time: N.now(),
  });

  class Event {
    constructor(type, init) {
      if (arguments.length < 1) throw new TypeError("Failed to construct 'Event': 1 argument required, but only 0 present.");
      hidden(this, I, eventState(type, init));
    }
    get type() { return this[I].type; }
    get target() { return this[I].target; }
    get srcElement() { return this[I].target; }
    get currentTarget() { return this[I].current; }
    get eventPhase() { return this[I].phase; }
    get bubbles() { return this[I].bubbles; }
    get cancelable() { return this[I].cancelable; }
    get composed() { return this[I].composed; }
    get defaultPrevented() { return this[I].canceled; }
    get isTrusted() { return this[I].trusted; }
    get timeStamp() { return this[I].time; }
    get returnValue() { return !this[I].canceled; }
    set returnValue(v) { if (!v) this.preventDefault(); }
    get cancelBubble() { return this[I].stop; }
    set cancelBubble(v) { if (v) this[I].stop = true; }
    preventDefault() {
      const s = this[I];
      if (s.cancelable && !s.passive) s.canceled = true;
    }
    stopPropagation() { this[I].stop = true; }
    stopImmediatePropagation() { this[I].stop = this[I].stopNow = true; }
    composedPath() {
      const s = this[I];
      if (!s.path || !s.dispatching) return [];
      // nodes of closed shadow trees are hidden from listeners outside them
      return s.closed ? s.path.filter((n) => !N.closedTo(n, s.current)) : s.path.slice();
    }
    initEvent(type, bubbles, cancelable) {
      need(arguments, 1, "initEvent", "Event");
      initEvent(this, type, bubbles, cancelable);
    }
  }
  const need = (args, n, what, of) => {
    if (args.length < n) throw new TypeError("Failed to execute '" + what + "' on '" + of + "': " + n + " argument" + (n > 1 ? "s" : "") + " required, but only " + args.length + " present.");
  };
  // what the old `init…Event()` methods do: nothing while the event is on
  // its way
  function initEvent(ev, type, bubbles, cancelable, more) {
    const s = ev[I];
    if (s.dispatching) return;
    Object.assign(s, { type: String(type), bubbles: !!bubbles, cancelable: !!cancelable, ready: true, stop: false, stopNow: false, canceled: false, trusted: false, target: null }, more);
  }
  for (const [k, v] of [["NONE", 0], ["CAPTURING_PHASE", 1], ["AT_TARGET", 2], ["BUBBLING_PHASE", 3]]) {
    Event[k] = v;
    Event.prototype[k] = v;
  }

  class CustomEvent extends Event {
    constructor(type, init) {
      super(type, init);
      this[I].detail = init && init.detail !== undefined ? init.detail : null;
    }
    get detail() { return this[I].detail; }
    initCustomEvent(type, bubbles, cancelable, detail = null) {
      need(arguments, 1, "initCustomEvent", "CustomEvent");
      initEvent(this, type, bubbles, cancelable, { detail });
    }
  }

  class UIEvent extends Event {
    constructor(type, init) {
      super(type, init);
      const view = (init && init.view) || null;
      if (view && !view.window) throw new TypeError("Failed to construct 'UIEvent': member view is not of type Window.");
      this[I].view = view;
      this[I].detail = (init && init.detail) | 0;
    }
    get view() { return this[I].view; }
    get detail() { return this[I].detail; }
    get which() { return 0; }
    initUIEvent(type, bubbles, cancelable, view = null, detail = 0) {
      need(arguments, 1, "initUIEvent", "UIEvent");
      initEvent(this, type, bubbles, cancelable, { view, detail: detail | 0 });
    }
  }

  const MODS = ["shiftKey", "ctrlKey", "altKey", "metaKey"];
  const modsInit = (s, init) => {
    for (const m of MODS) s[m] = !!(init && init[m]);
  };
  const modifierState = (s, key) => ({ Shift: s.shiftKey, Control: s.ctrlKey, Alt: s.altKey, Meta: s.metaKey })[key] || false;

  class MouseEvent extends UIEvent {
    constructor(type, init) {
      super(type, init);
      const s = this[I];
      init = init || {};
      s.clientX = +init.clientX || 0;
      s.clientY = +init.clientY || 0;
      s.screenX = +init.screenX || s.clientX;
      s.screenY = +init.screenY || s.clientY;
      s.button = init.button | 0;
      s.buttons = init.buttons | 0;
      s.related = init.relatedTarget || null;
      modsInit(s, init);
    }
    get clientX() { return this[I].clientX; }
    get clientY() { return this[I].clientY; }
    get x() { return this[I].clientX; }
    get y() { return this[I].clientY; }
    get screenX() { return this[I].screenX; }
    get screenY() { return this[I].screenY; }
    get pageX() { return this[I].clientX + N.viewport()[3]; }
    get pageY() { return this[I].clientY + N.viewport()[4]; }
    get offsetX() {
      const t = this[I].target;
      return t && t instanceof Element ? this[I].clientX - t.getBoundingClientRect().left : this[I].clientX;
    }
    get offsetY() {
      const t = this[I].target;
      return t && t instanceof Element ? this[I].clientY - t.getBoundingClientRect().top : this[I].clientY;
    }
    get movementX() { return 0; }
    get movementY() { return 0; }
    get button() { return this[I].button; }
    get buttons() { return this[I].buttons; }
    get relatedTarget() { return this[I].related; }
    get shiftKey() { return this[I].shiftKey; }
    get ctrlKey() { return this[I].ctrlKey; }
    get altKey() { return this[I].altKey; }
    get metaKey() { return this[I].metaKey; }
    get which() { return this[I].button + 1; }
    getModifierState(k) { return modifierState(this[I], k); }
    initMouseEvent(type, bubbles, cancelable, view = null, detail = 0, screenX = 0, screenY = 0, clientX = 0, clientY = 0, ctrlKey = false, altKey = false, shiftKey = false, metaKey = false, button = 0, related = null) {
      need(arguments, 1, "initMouseEvent", "MouseEvent");
      initEvent(this, type, bubbles, cancelable, {
        view, detail: detail | 0, screenX: +screenX, screenY: +screenY, clientX: +clientX, clientY: +clientY,
        ctrlKey: !!ctrlKey, altKey: !!altKey, shiftKey: !!shiftKey, metaKey: !!metaKey, button: button | 0, related,
      });
    }
  }

  class PointerEvent extends MouseEvent {
    constructor(type, init) {
      super(type, init);
      const s = this[I];
      init = init || {};
      s.pointerId = init.pointerId === undefined ? 1 : init.pointerId;
      s.pointerType = init.pointerType === undefined ? "mouse" : String(init.pointerType);
      s.isPrimary = init.isPrimary === undefined ? true : !!init.isPrimary;
      s.pressure = init.pressure === undefined ? (s.buttons ? 0.5 : 0) : +init.pressure;
    }
    get pointerId() { return this[I].pointerId; }
    get pointerType() { return this[I].pointerType; }
    get isPrimary() { return this[I].isPrimary; }
    get pressure() { return this[I].pressure; }
    get width() { return 1; }
    get height() { return 1; }
    get tiltX() { return 0; }
    get tiltY() { return 0; }
    getCoalescedEvents() { return [this]; }
  }

  class DragEvent extends MouseEvent {
    constructor(type, init) {
      super(type, init);
      this[I].data = (init && init.dataTransfer) || null;
    }
    get dataTransfer() { return this[I].data; }
  }

  class WheelEvent extends MouseEvent {
    constructor(type, init) {
      super(type, init);
      const s = this[I];
      s.deltaX = +(init && init.deltaX) || 0;
      s.deltaY = +(init && init.deltaY) || 0;
      s.deltaZ = +(init && init.deltaZ) || 0;
      s.deltaMode = (init && init.deltaMode) | 0;
    }
    get deltaX() { return this[I].deltaX; }
    get deltaY() { return this[I].deltaY; }
    get deltaZ() { return this[I].deltaZ; }
    get deltaMode() { return this[I].deltaMode; }
    get wheelDelta() { return -this[I].deltaY * 1.2; }
  }
  WheelEvent.DOM_DELTA_PIXEL = 0;
  WheelEvent.DOM_DELTA_LINE = 1;
  WheelEvent.DOM_DELTA_PAGE = 2;

  const KEY_CODES = {
    Backspace: 8, Tab: 9, Enter: 13, Shift: 16, Control: 17, Alt: 18, Pause: 19, CapsLock: 20, Escape: 27,
    " ": 32, PageUp: 33, PageDown: 34, End: 35, Home: 36, ArrowLeft: 37, ArrowUp: 38, ArrowRight: 39,
    ArrowDown: 40, Insert: 45, Delete: 46, Meta: 91, F1: 112, F2: 113, F3: 114, F4: 115, F5: 116, F6: 117,
    F7: 118, F8: 119, F9: 120, F10: 121, F11: 122, F12: 123,
  };
  const keyCodeOf = (key) => {
    if (key in KEY_CODES) return KEY_CODES[key];
    if (key.length === 1) {
      const c = key.toUpperCase().charCodeAt(0);
      if ((c >= 65 && c <= 90) || (c >= 48 && c <= 57)) return c;
      return ({ ";": 186, "=": 187, ",": 188, "-": 189, ".": 190, "/": 191, "`": 192, "[": 219, "\\": 220, "]": 221, "'": 222 })[key] || 0;
    }
    return 0;
  };

  class KeyboardEvent extends UIEvent {
    constructor(type, init) {
      super(type, init);
      const s = this[I];
      init = init || {};
      s.key = init.key === undefined ? "" : String(init.key);
      s.code = init.code === undefined ? "" : String(init.code);
      s.location = init.location | 0;
      s.repeat = !!init.repeat;
      s.isComposing = !!init.isComposing;
      s.keyCode = init.keyCode !== undefined ? init.keyCode | 0 : keyCodeOf(s.key);
      s.charCode = init.charCode !== undefined ? init.charCode | 0 : 0;
      modsInit(s, init);
    }
    get key() { return this[I].key; }
    get code() { return this[I].code; }
    get location() { return this[I].location; }
    get repeat() { return this[I].repeat; }
    get isComposing() { return this[I].isComposing; }
    get keyCode() { return this[I].keyCode; }
    get charCode() { return this[I].charCode; }
    get which() { return this[I].keyCode || this[I].charCode; }
    get shiftKey() { return this[I].shiftKey; }
    get ctrlKey() { return this[I].ctrlKey; }
    get altKey() { return this[I].altKey; }
    get metaKey() { return this[I].metaKey; }
    getModifierState(k) { return modifierState(this[I], k); }
    initKeyboardEvent(type, bubbles, cancelable, view = null, key = "", location = 0, ctrlKey = false, altKey = false, shiftKey = false, metaKey = false) {
      need(arguments, 1, "initKeyboardEvent", "KeyboardEvent");
      key = String(key);
      initEvent(this, type, bubbles, cancelable, { view, key, keyCode: keyCodeOf(key), location: location | 0, ctrlKey: !!ctrlKey, altKey: !!altKey, shiftKey: !!shiftKey, metaKey: !!metaKey });
    }
  }
  for (const [k, v] of [["DOM_KEY_LOCATION_STANDARD", 0], ["DOM_KEY_LOCATION_LEFT", 1], ["DOM_KEY_LOCATION_RIGHT", 2], ["DOM_KEY_LOCATION_NUMPAD", 3]]) KeyboardEvent[k] = v;

  class FocusEvent extends UIEvent {
    constructor(type, init) {
      super(type, init);
      this[I].related = (init && init.relatedTarget) || null;
    }
    get relatedTarget() { return this[I].related; }
  }

  class InputEvent extends UIEvent {
    constructor(type, init) {
      super(type, init);
      this[I].data = init && init.data !== undefined ? init.data : null;
      this[I].inputType = init && init.inputType ? String(init.inputType) : "";
      this[I].dataTransfer = (init && init.dataTransfer) || null;
      this[I].composing = !!(init && init.isComposing);
      this[I].ranges = (init && init.targetRanges) || [];
    }
    get data() { return this[I].data; }
    get inputType() { return this[I].inputType; }
    get isComposing() { return this[I].composing; }
    get dataTransfer() { return this[I].dataTransfer; }
    getTargetRanges() { return this[I].dispatching ? [...this[I].ranges] : []; }
  }

  class CompositionEvent extends UIEvent {
    constructor(type, init) {
      super(type, init);
      this[I].data = str(init && init.data);
    }
    get data() { return this[I].data; }
    initCompositionEvent(type, bubbles, cancelable, view = null, data = "") {
      need(arguments, 1, "initCompositionEvent", "CompositionEvent");
      initEvent(this, type, bubbles, cancelable, { view, data: String(data) });
    }
  }

  // (`document.createEvent()` makes one; what a page's listeners say about
  // leaving isn't asked)
  class BeforeUnloadEvent extends Event {
    constructor() { super(""); illegal(); }
    get returnValue() { return str(this[I].answer); }
    set returnValue(v) { this[I].answer = String(v); }
  }

  class SubmitEvent extends Event {
    constructor(type, init) {
      super(type, init);
      this[I].submitter = (init && init.submitter) || null;
    }
    get submitter() { return this[I].submitter; }
  }

  class FormDataEvent extends Event {
    constructor(type, init) {
      super(type, init);
      if (!init || !init.formData) throw new TypeError("Failed to construct 'FormDataEvent': required member formData is undefined.");
      this[I].formData = init.formData;
    }
    get formData() { return this[I].formData; }
  }

  class MessageEvent extends Event {
    constructor(type, init) {
      super(type, init);
      init = init || {};
      Object.assign(this[I], { data: init.data === undefined ? null : init.data, origin: str(init.origin), lastEventId: str(init.lastEventId), source: init.source || null, ports: init.ports || [] });
    }
    get data() { return this[I].data; }
    get origin() { return this[I].origin; }
    get lastEventId() { return this[I].lastEventId; }
    get source() { return this[I].source; }
    get ports() { return this[I].ports; }
  }

  class ErrorEvent extends Event {
    constructor(type, init) {
      super(type, init);
      init = init || {};
      Object.assign(this[I], { message: str(init.message), filename: str(init.filename), lineno: init.lineno | 0, colno: init.colno | 0, error: init.error === undefined ? null : init.error });
    }
    get message() { return this[I].message; }
    get filename() { return this[I].filename; }
    get lineno() { return this[I].lineno; }
    get colno() { return this[I].colno; }
    get error() { return this[I].error; }
  }

  class PopStateEvent extends Event {
    constructor(type, init) {
      super(type, init);
      this[I].state = init && init.state !== undefined ? init.state : null;
    }
    get state() { return this[I].state; }
  }

  class HashChangeEvent extends Event {
    constructor(type, init) {
      super(type, init);
      this[I].oldURL = str(init && init.oldURL);
      this[I].newURL = str(init && init.newURL);
    }
    get oldURL() { return this[I].oldURL; }
    get newURL() { return this[I].newURL; }
  }

  // CSS animations and transitions starting and ending
  class AnimationEvent extends Event {
    constructor(type, init) {
      super(type, init);
      Object.assign(this[I], { name: str(init && init.animationName), elapsed: +(init && init.elapsedTime) || 0, pseudo: str(init && init.pseudoElement) });
    }
    get animationName() { return this[I].name; }
    get elapsedTime() { return this[I].elapsed; }
    get pseudoElement() { return this[I].pseudo; }
  }

  class TransitionEvent extends Event {
    constructor(type, init) {
      super(type, init);
      Object.assign(this[I], { name: str(init && init.propertyName), elapsed: +(init && init.elapsedTime) || 0, pseudo: str(init && init.pseudoElement) });
    }
    get propertyName() { return this[I].name; }
    get elapsedTime() { return this[I].elapsed; }
    get pseudoElement() { return this[I].pseudo; }
  }

  class ProgressEvent extends Event {
    constructor(type, init) {
      super(type, init);
      init = init || {};
      Object.assign(this[I], { lengthComputable: !!init.lengthComputable, loaded: +init.loaded || 0, total: +init.total || 0 });
    }
    get lengthComputable() { return this[I].lengthComputable; }
    get loaded() { return this[I].loaded; }
    get total() { return this[I].total; }
  }

  const orNull = (v) => (v === undefined || v === null ? null : String(v));
  class StorageEvent extends Event {
    constructor(type, init) {
      super(type, init);
      init = init || {};
      Object.assign(this[I], { key: orNull(init.key), oldValue: orNull(init.oldValue), newValue: orNull(init.newValue), url: init.url === undefined ? "" : String(init.url), storageArea: init.storageArea || null });
    }
    get key() { return this[I].key; }
    get oldValue() { return this[I].oldValue; }
    get newValue() { return this[I].newValue; }
    get url() { return this[I].url; }
    get storageArea() { return this[I].storageArea; }
  }
  class PromiseRejectionEvent extends Event {
    constructor(type, init) {
      super(type, init);
      init = init || {};
      Object.assign(this[I], { promise: init.promise, reason: init.reason });
    }
    get promise() { return this[I].promise; }
    get reason() { return this[I].reason; }
  }
  class MediaQueryListEvent extends Event {
    constructor(type, init) {
      super(type, init);
      init = init || {};
      Object.assign(this[I], { media: init.media === undefined ? "" : String(init.media), matches: !!init.matches });
    }
    get media() { return this[I].media; }
    get matches() { return this[I].matches; }
  }

  // What an event says is enumerable, as in every browser: libraries copy
  // events with `for in` (video.js loses every media event otherwise).
  // Events declared in other files do the same there.
  for (const C of [Event, CustomEvent, UIEvent, MouseEvent, PointerEvent, DragEvent, WheelEvent, KeyboardEvent, FocusEvent, InputEvent, CompositionEvent, BeforeUnloadEvent, SubmitEvent, MessageEvent, ErrorEvent, PopStateEvent, HashChangeEvent, ProgressEvent, StorageEvent, PromiseRejectionEvent, MediaQueryListEvent]) {
    for (const k of Object.getOwnPropertyNames(C.prototype)) if (k !== "constructor") Object.defineProperty(C.prototype, k, { enumerable: true });
  }

  // ---------------------------------------------------------- EventTarget

  const isNode = (v) => v instanceof Node;

  // The old names of these events still have listeners in old scripts, and
  // `on…` attributes: one gets the event where nothing listens to the new name.
  const OLD_NAMES = { animationstart: "webkitAnimationStart", animationiteration: "webkitAnimationIteration", animationend: "webkitAnimationEnd", transitionend: "webkitTransitionEnd" };
  const NEW_NAMES = Object.fromEntries(Object.entries(OLD_NAMES).map(([k, v]) => [v, k]));
  const want = (type, n) => N.want(NEW_NAMES[type] || type, n);
  const captures = (opts) => !!(opts !== null && (typeof opts === "object" || typeof opts === "function") ? opts.capture : opts);
  // Scrolling doesn't wait for listeners up here, unless they say
  // `passive: false`.
  const SCROLLING = new Set(["touchstart", "touchmove", "wheel", "mousewheel"]);
  const passiveHere = (t, type) => {
    if (!SCROLLING.has(type)) return false;
    const doc = N.document();
    return t === G || t === doc || (doc && (t === doc.documentElement || t === doc.body));
  };
  // stands in the list for the handler set with `on…`
  const HANDLER = Symbol("handler");
  const listenersOf = (t, type) => {
    let map = t[LISTENERS];
    if (!map) hidden(t, LISTENERS, (map = new Map()));
    let list = map.get(type);
    if (!list) map.set(type, (list = []));
    return list;
  };

  class EventTarget {
    addEventListener(type, cb, opts) {
      if (this == null) return G.addEventListener(type, cb, opts);
      const capture = captures(opts);
      const { once, passive, signal } = opts && typeof opts === "object" ? opts : {};
      if (signal !== undefined && !(signal instanceof AbortSignal)) throw new TypeError("Failed to execute 'addEventListener' on 'EventTarget': member signal is not of type AbortSignal.");
      if (cb == null) return;
      if (typeof cb !== "function" && typeof cb !== "object") throw new TypeError("Failed to execute 'addEventListener' on 'EventTarget': parameter 2 is not of type 'Object'.");
      if (signal && signal.aborted) return;
      type = String(type);
      const list = listenersOf(this, type);
      if (list.some((l) => l.cb === cb && l.capture === capture)) return;
      list.push({ cb, capture, once: !!once, passive: passive === undefined ? passiveHere(this, type) : !!passive, removed: false });
      want(type, 1);
      if (signal) signal.addEventListener("abort", () => this.removeEventListener(type, cb, capture));
    }
    removeEventListener(type, cb, opts) {
      if (this == null) return G.removeEventListener(type, cb, opts);
      const capture = captures(opts);
      type = String(type);
      if (dropListener(this, type, cb, capture)) want(type, -1);
    }
    dispatchEvent(ev) {
      if (this == null) return G.dispatchEvent(ev);
      if (!(ev instanceof Event)) throw new TypeError("Failed to execute 'dispatchEvent' on 'EventTarget': parameter 1 is not of type 'Event'.");
      const s = ev[I];
      if (s.dispatching || !s.ready) throw domError("InvalidStateError", s.ready ? "The event is already being dispatched." : "The event provided is uninitialized.");
      s.trusted = false;
      return s.type === "click" && ev instanceof MouseEvent && this instanceof Element ? dispatchClick(this, ev) : dispatch(this, ev);
    }
  }
  function dropListener(t, type, cb, capture) {
    const list = t[LISTENERS] && t[LISTENERS].get(type);
    const i = list ? list.findIndex((l) => l.cb === cb && l.capture === capture) : -1;
    if (i < 0) return false;
    list[i].removed = true;
    list.splice(i, 1);
    return true;
  }

  // events on a document element reach window unless they're `load`
  function parentTarget(t, ev) {
    if (t === G) return null;
    if (t[PARENT] !== undefined) return t[PARENT];
    if (isNode(t)) {
      const p = N.parent(t);
      if (p) return p;
      if (N.type(t) === 9 && ev[I].type !== "load") return G;
    }
    return null;
  }

  // set by shadow.js: the path of an event where there are shadow trees,
  // and what each step of it sees as the target
  let shadowPath = null;

  function dispatch(target, ev) {
    const s = ev[I];
    s.dispatching = true;
    s.target = target;
    s.closed = false;
    let path = [target];
    const seen = isNode(target) && N.hasShadows() ? shadowPath(target, ev) : null;
    if (seen) path = seen.path;
    else for (let p = parentTarget(target, ev); p; p = parentTarget(p, ev)) path.push(p);
    s.path = path;
    s.shadows = !!seen;
    // what step `i` sees; a shadow host is "at the target" for events from
    // inside its tree
    const step = (i, phase) => {
      s.target = seen.targets[i];
      if (seen.relateds) s.related = seen.relateds[i];
      const host = seen.targets[i] === path[i];
      s.phase = i === 0 || host ? 2 : phase;
      return host;
    };
    try {
      s.phase = 1;
      for (let i = path.length - 1; i > 0 && !s.stop; i--) {
        if (seen) step(i, 1);
        invoke(path[i], ev, 1);
      }
      if (!s.stop && path.length) {
        if (seen) step(0, 2);
        else s.phase = 2;
        invoke(path[0], ev, 1);
        if (!s.stop) invoke(path[0], ev, 2);
      }
      if (!seen) {
        if (s.bubbles) {
          s.phase = 3;
          for (let i = 1; i < path.length && !s.stop; i++) invoke(path[i], ev, 3);
        }
      } else {
        for (let i = 1; i < path.length && !s.stop; i++) {
          if (step(i, 3) || s.bubbles) invoke(path[i], ev, 3);
        }
      }
    } finally {
      s.phase = 0;
      s.current = null;
      s.dispatching = s.stop = s.stopNow = false;
      // what was inside a shadow tree stays private
      if (seen && seen.forget) {
        s.target = null;
        if (seen.relateds) s.related = null;
      }
    }
    return !s.canceled;
  }

  // `window.event`: what is being handled, but not in shadow trees
  let current;

  // phase 1: capture listeners; 2: the others at the target; 3: the others
  function invoke(node, ev, phase) {
    const s = ev[I];
    s.current = node;
    const before = current;
    current = s.shadows && isNode(node) && N.root(node) instanceof ShadowRoot ? undefined : ev;
    try {
      if (callListeners(node, ev, phase) || !s.trusted) return;
      const old = OLD_NAMES[s.type];
      if (!old) return;
      const type = s.type;
      s.type = old;
      callListeners(node, ev, phase);
      s.type = type;
    } finally {
      current = before;
    }
  }

  // were there any?
  function callListeners(node, ev, phase) {
    const s = ev[I], type = s.type;
    const list = node[LISTENERS] && node[LISTENERS].get(type);
    let found = false;
    // an attribute's handler was there before any script's listener
    if (phase !== 1 && !(list && list.some((l) => l.cb === HANDLER))) {
      found = callHandler(node, ev);
      if (s.stopNow) return true;
    }
    if (!list || !list.length) return found;
    for (const l of list.slice()) {
      if (l.removed || l.capture !== (phase === 1)) continue;
      found = true;
      if (l.cb === HANDLER) callHandler(node, ev);
      else {
        if (l.once) node.removeEventListener(type, l.cb, l.capture);
        s.passive = l.passive;
        try {
          if (typeof l.cb === "function") l.cb.call(node, ev);
          else {
            const f = l.cb.handleEvent;
            if (typeof f !== "function") throw new TypeError("EventListener's 'handleEvent' is not a function");
            f.call(l.cb, ev);
          }
        } catch (e) {
          s.threw = true;
          reportError(e);
        }
        s.passive = false;
      }
      if (s.stopNow) break;
    }
    return found;
  }

  function callHandler(node, ev) {
    const s = ev[I];
    const h = handlerFor(node, s.type);
    if (!h) return false;
    let r;
    try {
      // window.onerror gets five arguments, and `true` means handled
      if (node === G && ev instanceof ErrorEvent && s.type === "error") r = h.call(node, ev.message, ev.filename, ev.lineno, ev.colno, ev.error) !== true;
      else r = h.call(node, ev);
    } catch (e) {
      s.threw = true;
      reportError(e);
    }
    if (r === false && s.type !== "mouseover") ev.preventDefault();
    return true;
  }

  const fire = (target, ev, trusted = true) => {
    ev[I].trusted = trusted;
    return dispatch(target, ev);
  };

  // ---------------------------------------------------------- event handlers

  const EVENT_NAMES = [
    "abort", "auxclick", "beforeinput", "blur", "cancel", "change", "click", "close", "contextmenu", "copy", "cut",
    "dblclick", "drag", "dragend", "dragenter", "dragleave", "dragover", "dragstart", "drop", "error", "focus",
    "focusin", "focusout", "input", "invalid", "keydown", "keypress", "keyup", "load", "loadend", "loadstart",
    "mousedown", "mouseenter", "mouseleave", "mousemove", "mouseout", "mouseover", "mouseup", "paste",
    "pointercancel", "pointerdown", "pointerenter", "pointerleave", "pointermove", "pointerout", "pointerover",
    "pointerup", "progress", "reset", "resize", "scroll", "select", "selectionchange", "selectstart", "submit", "toggle",
    "wheel", ...Object.values(OLD_NAMES),
    "animationcancel", "animationend", "animationiteration", "animationstart", "transitioncancel", "transitionend", "transitionrun", "transitionstart",
    "canplay", "canplaythrough", "durationchange", "emptied", "ended", "loadeddata", "loadedmetadata", "pause", "play",
    "playing", "ratechange", "seeked", "seeking", "stalled", "suspend", "timeupdate", "volumechange", "waiting",
  ];
  const WINDOW_EVENTS = ["afterprint", "beforeprint", "beforeunload", "hashchange", "languagechange", "message", "messageerror", "offline", "online", "pagehide", "pageshow", "popstate", "rejectionhandled", "storage", "unhandledrejection", "unload"];
  const BODY_WINDOW = new Set(["load", "error", "resize", "scroll", "focus", "blur", ...WINDOW_EVENTS]);

  function compileAttr(node, type, src) {
    let cache = node[COMPILED];
    if (!cache) hidden(node, COMPILED, (cache = new Map()));
    const c = cache.get(type);
    if (c && c.src === src) return c.fn;
    let fn = null;
    try {
      const scoped = N.handler(src);
      // Names in the attribute are looked up on the element, its form and
      // its document before the window.
      const none = Object.create(null);
      if (scoped) fn = scoped(node.ownerDocument || none, node.form || none, node);
    } catch (e) {
      reportError(e);
    }
    cache.set(type, { src, fn });
    return fn;
  }

  function handlerFor(node, type) {
    const hs = node[HANDLERS];
    if (hs && Object.prototype.hasOwnProperty.call(hs, type)) return hs[type];
    if (node instanceof Element) {
      if (BODY_WINDOW.has(type) && isBody(node)) return null;
      const src = N.attr(node, "on" + type);
      return src == null ? null : compileAttr(node, type, src);
    }
    if (node === G && BODY_WINDOW.has(type)) {
      const doc = N.document();
      const b = doc && doc.body;
      if (b) {
        const src = N.attr(b, "on" + type);
        if (src != null) return compileAttr(b, type, src);
      }
    }
    return null;
  }

  // the window has some handlers of the body
  const isBody = (t) => t instanceof Element && (N.local(t) === "body" || N.local(t) === "frameset");
  const handled = (t, type) => (BODY_WINDOW.has(type) && isBody(t) ? G : t);

  function defineHandlers(proto, names) {
    for (const t of names) {
      Object.defineProperty(proto, "on" + t.toLowerCase(), {
        configurable: true,
        enumerable: true,
        get() {
          return handlerFor(handled(this, t), t) || null;
        },
        set(v) {
          const on = handled(this, t);
          let hs = on[HANDLERS];
          if (!hs) hidden(on, HANDLERS, (hs = Object.create(null)));
          const had = !!hs[t];
          // where an attribute has a handler it stays in its place, first
          const first = !had && handlerFor(on, t);
          hs[t] = typeof v === "function" ? v : null;
          if (had === !!hs[t]) return;
          want(t, had ? -1 : 1);
          if (had) dropListener(on, t, HANDLER, false);
          else if (!first) listenersOf(on, t).push({ cb: HANDLER, capture: false, removed: false });
        },
      });
    }
  }

  // ---------------------------------------------------------- collections

  class NodeList {
    constructor() { illegal(); }
    get length() { return N.listLen(this); }
    item(i) { return this[i >>> 0] || null; }
    forEach(cb, thisArg) {
      for (let i = 0; i < this.length; i++) cb.call(thisArg, this[i], i, this);
    }
  }
  NodeList.prototype[Symbol.iterator] = Array.prototype.values;
  NodeList.prototype.entries = Array.prototype.entries;
  NodeList.prototype.keys = Array.prototype.keys;
  NodeList.prototype.values = Array.prototype.values;

  class HTMLCollection {
    constructor() { illegal(); }
    get length() { return N.listLen(this); }
    item(i) { return this[i >>> 0] || null; }
    namedItem(name) {
      name = String(name);
      for (let i = 0; name && i < this.length; i++) {
        const e = this[i];
        if (N.attr(e, "id") === name || N.attr(e, "name") === name) return e;
      }
      return null;
    }
  }
  HTMLCollection.prototype[Symbol.iterator] = Array.prototype.values;

  // a list of the elements of an array, or a live one of what a function returns
  const nodeList = (nodes) => N.list(NodeList.prototype, nodes);
  const htmlCollection = (nodes) => N.list(HTMLCollection.prototype, nodes);
  // the list at `o[k]`, made the first time
  const once = (o, k, make) => o[k] || (hidden(o, k, make()), o[k]);
  const KIDS = Symbol("childNodes");
  const ELEMENTS = Symbol("children");

  // `form.elements` and `document.forms` also get the ids and names their
  // elements have now as properties (not over built-ins); several
  // elements of one name are a RadioNodeList, as in HTMLFormControlsCollection.
  class RadioNodeList extends NodeList {
    constructor() { illegal(); }
    get value() {
      for (let i = 0; i < this.length; i++) {
        const e = this[i];
        if (N.local(e) === "input" && inputType(e) === "radio" && N.checked(e)) return e.value;
      }
      return "";
    }
    set value(v) {
      v = String(v);
      for (let i = 0; i < this.length; i++) {
        const e = this[i];
        if (N.local(e) === "input" && inputType(e) === "radio" && e.value === v) { e.checked = true; return; }
      }
    }
  }
  const radioList = (arr) => N.list(RadioNodeList.prototype, arr);
  const byName = (arr, name) => {
    const m = arr.filter((e) => N.attr(e, "id") === name || N.attr(e, "name") === name);
    return m.length === 0 ? null : m.length === 1 ? m[0] : radioList(m);
  };
  const namedCollection = (find, multi) => {
    const l = htmlCollection(find);
    const arr = Array.from(l);
    const seen = new Set();
    for (const e of arr) {
      for (const k of [N.attr(e, "id"), N.attr(e, "name")]) {
        if (!k || seen.has(k) || /^\d+$/.test(k) || k in l) continue;
        seen.add(k);
        Object.defineProperty(l, k, { value: multi ? byName(arr, k) : e, enumerable: false, configurable: true });
      }
    }
    return l;
  };

  // ---------------------------------------------------------- Node

  const NODE_TYPES = [
    ["ELEMENT_NODE", 1], ["ATTRIBUTE_NODE", 2], ["TEXT_NODE", 3], ["CDATA_SECTION_NODE", 4], ["ENTITY_REFERENCE_NODE", 5],
    ["ENTITY_NODE", 6], ["PROCESSING_INSTRUCTION_NODE", 7], ["COMMENT_NODE", 8], ["DOCUMENT_NODE", 9],
    ["DOCUMENT_TYPE_NODE", 10], ["DOCUMENT_FRAGMENT_NODE", 11], ["NOTATION_NODE", 12],
    ["DOCUMENT_POSITION_DISCONNECTED", 1], ["DOCUMENT_POSITION_PRECEDING", 2], ["DOCUMENT_POSITION_FOLLOWING", 4],
    ["DOCUMENT_POSITION_CONTAINS", 8], ["DOCUMENT_POSITION_CONTAINED_BY", 16], ["DOCUMENT_POSITION_IMPLEMENTATION_SPECIFIC", 32],
  ];

  // ------------------------------------------------------- namespaces

  const XHTML = "http://www.w3.org/1999/xhtml";
  const XML = "http://www.w3.org/XML/1998/namespace";
  const XMLNS = "http://www.w3.org/2000/xmlns/";
  const badName = (name) => domError("InvalidCharacterError", "'" + name + "' is not a valid name.");
  // DOM, "validate and extract": the namespace, prefix and local name of
  // the element (`kind` 1) or attribute (2) `q`
  function splitName(ns, q, kind) {
    ns = str(ns) || null;
    const i = q.indexOf(":");
    const prefix = i < 0 ? null : q.slice(0, i), local = q.slice(i + 1);
    if ((prefix !== null && !N.validName(prefix, 3)) || !N.validName(local, kind)) throw badName(q);
    if ((prefix && !ns) || (prefix === "xml" && ns !== XML) || (q === "xmlns" || prefix === "xmlns") !== (ns === XMLNS)) {
      throw domError("NamespaceError", "The name '" + q + "' does not go with the namespace '" + str(ns) + "'.");
    }
    return [ns, prefix, local];
  }
  // whose declarations `n` goes by
  const namingElement = (n) => {
    const t = n.nodeType;
    return t === 1 ? n : t === 9 ? n.documentElement : t === 2 ? n.ownerElement : t === 10 || t === 11 ? null : n.parentElement;
  };
  function namespaceOf(n, prefix) {
    if (n.nodeType === 11 || n.nodeType === 10) return null;
    let e = namingElement(n);
    if (e && prefix === "xml") return XML;
    if (e && prefix === "xmlns") return XMLNS;
    for (; e; e = e.parentElement) {
      if (N.ns(e) !== null && str(N.prefix(e)) === prefix) return N.ns(e);
      const a = N.attrs(e).find(([name, , uri]) => uri === XMLNS && name === (prefix ? "xmlns:" + prefix : "xmlns"));
      if (a) return a[1] || null;
    }
    return null;
  }
  const inHTML = (n) => N.kind(n) === "text/html";
  // `n`, made by a script for the document `d`
  const own = (d, n) => (d === N.document() ? n : N.own(n, d));

  class Node extends EventTarget {
    constructor() { super(); illegal(); }
    get nodeType() { return N.type(this); }
    get nodeName() { return N.name(this); }
    get baseURI() { return N.base(); }
    get isConnected() { return N.connected(this); }
    get ownerDocument() { return N.type(this) === 9 ? null : N.owner(this); }
    getRootNode(opts) { return opts && opts.composed ? N.composedRoot(this) : N.root(this); }
    get parentNode() { return N.parent(this); }
    get parentElement() {
      const p = N.parent(this);
      return p && N.type(p) === 1 ? p : null;
    }
    hasChildNodes() { return N.first(this) !== null; }
    get childNodes() { return once(this, KIDS, () => nodeList(() => N.kids(this, false))); }
    get firstChild() { return N.first(this); }
    get lastChild() { return N.last(this); }
    get previousSibling() { return N.prev(this); }
    get nextSibling() { return N.next(this); }
    get nodeValue() {
      const t = N.type(this);
      return t === 3 || t === 7 || t === 8 ? N.text(this) : null;
    }
    set nodeValue(v) {
      const t = N.type(this);
      if (t === 3 || t === 7 || t === 8) N.setText(this, str(v));
    }
    get textContent() {
      const t = N.type(this);
      return t === 9 || t === 10 ? null : N.text(this);
    }
    set textContent(v) {
      const t = N.type(this);
      if (t !== 9 && t !== 10) N.setText(this, str(v));
    }
    appendChild(c) { return N.insert(this, c, null); }
    insertBefore(c, ref) {
      need(arguments, 2, "insertBefore", "Node");
      if (ref != null && !isNode(ref)) throw new TypeError("Failed to execute 'insertBefore' on 'Node': parameter 2 is not of type 'Node'.");
      return N.insert(this, c, ref == null ? null : ref);
    }
    removeChild(c) {
      if (!isNode(c) || N.parent(c) !== this) throw domError("NotFoundError", "The node to be removed is not a child of this node.");
      N.remove(c);
      return c;
    }
    replaceChild(nc, oc) {
      if (!isNode(nc) || !isNode(oc)) throw new TypeError("Failed to execute 'replaceChild' on 'Node': parameter " + (isNode(nc) ? 2 : 1) + " is not of type 'Node'.");
      if (nc !== oc || N.parent(oc) !== this) N.insert(this, nc, oc, true);
      return oc;
    }
    cloneNode(deep) { return N.clone(this, !!deep); }
    contains(o) { return o == null ? false : N.contains(this, o); }
    isSameNode(o) { return this === o; }
    isEqualNode(o) {
      return isNode(o) && N.equal(this, o);
    }
    compareDocumentPosition(o) {
      if (o === this) return 0;
      const r = N.order(this, o);
      if (r === 2 || r === -2) return 1 | 32 | (r < 0 ? 4 : 2);
      let f = r < 0 ? 4 : 2;
      if (N.contains(this, o)) f |= 16;
      if (N.contains(o, this)) f |= 8;
      return f;
    }
    normalize() {
      for (let c = N.first(this); c; ) {
        const next = N.next(c);
        if (N.type(c) === 3) {
          if (N.text(c) === "") {
            N.remove(c);
            c = next;
            continue;
          }
          let n;
          while ((n = N.next(c)) && N.type(n) === 3) N.joinText(c, n);
          c = n;
          continue;
        }
        if (N.type(c) === 1) c.normalize();
        c = next;
      }
    }
    lookupNamespaceURI(prefix) { return namespaceOf(this, str(prefix)); }
    lookupPrefix(ns) {
      if (ns == null || ns === "") return null;
      for (let e = namingElement(this); e; e = e.parentElement) {
        if (N.ns(e) === ns && N.prefix(e) !== null) return N.prefix(e);
        const a = N.attrs(e).find(([name, value, uri]) => uri === XMLNS && name !== "xmlns" && value === ns);
        if (a) return a[0].slice(6);
      }
      return null;
    }
    isDefaultNamespace(ns) { return namespaceOf(this, "") === (str(ns) || null); }
  }
  for (const [k, v] of NODE_TYPES) {
    Node[k] = v;
    Node.prototype[k] = v;
  }

  const toNode = (nodes) => {
    if (nodes.length === 1 && isNode(nodes[0])) return nodes[0];
    const f = N.createFragment();
    for (const n of nodes) N.insert(f, isNode(n) ? n : N.createText(String(n)), null);
    return f;
  };

  const byTag = (root, t) => htmlCollection(() => N.byTag(root, t));
  const parentNodeMixin = {
    get children() { return once(this, ELEMENTS, () => htmlCollection(() => N.kids(this, true))); },
    get childElementCount() { return N.kids(this, true).length; },
    get firstElementChild() { return N.kids(this, true)[0] || null; },
    get lastElementChild() {
      const k = N.kids(this, true);
      return k[k.length - 1] || null;
    },
    append(...nodes) { together(() => N.insert(this, toNode(nodes), null)); },
    prepend(...nodes) { together(() => N.insert(this, toNode(nodes), N.first(this))); },
    replaceChildren(...nodes) {
      together(() => {
        const f = toNode(nodes);
        for (let c; (c = N.first(this)); ) N.remove(c);
        N.insert(this, f, null);
      });
    },
    querySelector(s) { return N.query(this, String(s), false); },
    querySelectorAll(s) { return nodeList(N.query(this, String(s), true)); },
    getElementsByTagName(t) { return byTag(this, String(t)); },
    getElementsByTagNameNS(ns, t) {
      ns = str(ns) || null;
      t = String(t);
      return htmlCollection(() => N.byTagNS(this, ns, t));
    },
    getElementsByClassName(c) { c = String(c); return htmlCollection(() => N.byClass(this, c)); },
  };

  const childNodeMixin = {
    before(...nodes) {
      const p = N.parent(this);
      if (!p) return;
      let prev = N.prev(this);
      while (prev && nodes.includes(prev)) prev = N.prev(prev);
      together(() => {
        const f = toNode(nodes);
        N.insert(p, f, prev ? N.next(prev) : N.first(p));
      });
    },
    after(...nodes) {
      const p = N.parent(this);
      if (!p) return;
      let next = N.next(this);
      while (next && nodes.includes(next)) next = N.next(next);
      together(() => N.insert(p, toNode(nodes), next));
    },
    replaceWith(...nodes) {
      const p = N.parent(this);
      if (!p) return;
      let next = N.next(this);
      while (next && nodes.includes(next)) next = N.next(next);
      together(() => {
        const f = toNode(nodes);
        if (f === this) return;
        if (N.parent(this) === p) N.insert(p, f, this, true);
        else N.insert(p, f, next);
      });
    },
    remove() {
      if (N.parent(this)) N.remove(this);
    },
    get previousElementSibling() {
      let n = N.prev(this);
      while (n && N.type(n) !== 1) n = N.prev(n);
      return n;
    },
    get nextElementSibling() {
      let n = N.next(this);
      while (n && N.type(n) !== 1) n = N.next(n);
      return n;
    },
  };

  // ---------------------------------------------------------- geometry

  class DOMRectReadOnly {
    constructor(x = 0, y = 0, width = 0, height = 0) {
      hidden(this, I, { x: +x, y: +y, width: +width, height: +height });
    }
    get x() { return this[I].x; }
    get y() { return this[I].y; }
    get width() { return this[I].width; }
    get height() { return this[I].height; }
    get top() { return Math.min(this[I].y, this[I].y + this[I].height); }
    get left() { return Math.min(this[I].x, this[I].x + this[I].width); }
    get bottom() { return Math.max(this[I].y, this[I].y + this[I].height); }
    get right() { return Math.max(this[I].x, this[I].x + this[I].width); }
    toJSON() {
      const { x, y, width, height, top, right, bottom, left } = this;
      return { x, y, width, height, top, right, bottom, left };
    }
    static fromRect(r) { return new this(r && r.x, r && r.y, r && r.width, r && r.height); }
  }
  class DOMRect extends DOMRectReadOnly {
    set x(v) { this[I].x = +v; }
    set y(v) { this[I].y = +v; }
    set width(v) { this[I].width = +v; }
    set height(v) { this[I].height = +v; }
    get x() { return this[I].x; }
    get y() { return this[I].y; }
    get width() { return this[I].width; }
    get height() { return this[I].height; }
  }

  const isRootScroller = N.isRootScroller;

  // ---------------------------------------------------------- tokens, style, dataset

  class DOMTokenList {
    constructor() { illegal(); }
    get value() { return N.attr(this[I].el, this[I].attr) || ""; }
    set value(v) { N.setAttr(this[I].el, this[I].attr, String(v)); }
    get length() { return parsed(this).length; }
    item(i) { return parsed(this)[i >>> 0] || null; }
    contains(t) { return parsed(this).includes(String(t)); }
    add(...ts) {
      const l = toks(this);
      for (const t of ts) if (!l.includes(check(t))) l.push(String(t));
      write(this, l);
    }
    remove(...ts) {
      const rm = ts.map(check);
      write(this, toks(this).filter((x) => !rm.includes(x)));
    }
    toggle(t, force) {
      check(t);
      t = String(t);
      const l = toks(this);
      const has = l.includes(t);
      if (has && force !== true) {
        write(this, l.filter((x) => x !== t));
        return false;
      }
      if (!has && force !== false) {
        l.push(t);
        write(this, l);
        return true;
      }
      return has;
    }
    replace(a, b) {
      check(a);
      check(b);
      const l = toks(this);
      const i = l.indexOf(String(a));
      if (i < 0) return false;
      l[i] = String(b);
      write(this, l.filter((x, j) => l.indexOf(x) === j));
      return true;
    }
    supports() {
      if (this[I].attr === "class") throw new TypeError("Failed to execute 'supports' on 'DOMTokenList': DOMTokenList has no supported tokens.");
      return true;
    }
    forEach(cb, thisArg) { parsed(this).forEach((t, i) => cb.call(thisArg, t, i, this)); }
    entries() { return toks(this).entries(); }
    keys() { return toks(this).keys(); }
    values() { return toks(this).values(); }
    [Symbol.iterator]() { return toks(this).values(); }
    toString() { return this.value; }
  }
  // the tokens, split again only when the attribute has changed; not to be
  // changed by the caller
  const parsed = (l) => {
    const st = l[I];
    const v = N.attr(st.el, st.attr) || "";
    if (v !== st.v) {
      const out = [];
      for (const t of v.split(/[ \t\n\f\r]+/)) if (t && !out.includes(t)) out.push(t);
      st.v = v;
      st.list = out;
    }
    return st.list;
  };
  const toks = (l) => parsed(l).slice();
  const check = (t) => {
    t = String(t);
    if (t === "") throw domError("SyntaxError", "The token provided must not be empty.");
    if (/[ \t\n\f\r]/.test(t)) throw domError("InvalidCharacterError", "The token provided ('" + t + "') contains HTML space characters, which are not valid in tokens.");
    return t;
  };
  const write = (l, list) => N.setAttr(l[I].el, l[I].attr, list.join(" "));
  function tokenList(el, attr) {
    let cache = el[CACHE];
    if (!cache) hidden(el, CACHE, (cache = {}));
    let l = cache[attr];
    if (!l) {
      l = Object.create(DOMTokenList.prototype);
      hidden(l, I, { el, attr, n: 0, v: null, list: null, indexed: null });
      cache[attr] = l;
    }
    // indexed snapshot (no Proxy for live indexes)
    const t = parsed(l);
    if (t !== l[I].indexed) {
      for (let i = t.length; i < l[I].n; i++) delete l[i];
      for (let i = 0; i < t.length; i++) Object.defineProperty(l, i, { value: t[i], configurable: true, enumerable: true });
      l[I].n = t.length;
      l[I].indexed = t;
    }
    return l;
  }

  const CSS_PROPS = [
    "align-content", "align-items", "align-self", "all", "animation", "animation-delay", "animation-direction", "animation-duration",
    "animation-fill-mode", "animation-iteration-count", "animation-name", "animation-play-state", "animation-timing-function",
    "appearance", "aspect-ratio", "backdrop-filter", "backface-visibility", "background", "background-attachment", "background-clip",
    "background-color", "background-image", "background-origin", "background-position", "background-position-x",
    "background-position-y", "background-repeat", "background-size", "block-size", "border", "border-bottom", "border-bottom-color",
    "border-bottom-left-radius", "border-bottom-right-radius", "border-bottom-style", "border-bottom-width", "border-collapse",
    "border-color", "border-image", "border-left", "border-left-color", "border-left-style", "border-left-width", "border-radius",
    "border-right", "border-right-color", "border-right-style", "border-right-width", "border-spacing", "border-style", "border-top",
    "border-top-color", "border-top-left-radius", "border-top-right-radius", "border-top-style", "border-top-width", "border-width",
    "bottom", "box-shadow", "box-sizing", "break-after", "break-before", "break-inside", "caption-side", "caret-color", "clear", "clip", "clip-path",
    "color", "column-count", "column-fill", "column-gap", "column-rule", "column-rule-color", "column-rule-style",
    "column-rule-width", "column-span", "column-width", "columns", "contain", "container", "container-name", "container-type", "content", "content-visibility", "counter-increment", "counter-reset",
    "cursor", "direction", "display", "empty-cells", "fill", "filter", "flex", "flex-basis", "flex-direction", "flex-flow", "flex-grow",
    "flex-shrink", "flex-wrap", "float", "font", "font-family", "font-feature-settings", "font-size", "font-stretch", "font-style",
    "font-variant", "font-weight", "gap", "grid", "grid-area", "grid-auto-columns", "grid-auto-flow", "grid-auto-rows", "grid-column",
    "grid-column-end", "grid-column-start", "grid-gap", "grid-row", "grid-row-end", "grid-row-start", "grid-template",
    "grid-template-areas", "grid-template-columns", "grid-template-rows", "height", "hyphens", "inline-size", "inset", "inset-block", "inset-inline", "isolation",
    "justify-content", "justify-items", "justify-self", "left", "letter-spacing", "line-height", "list-style", "list-style-image",
    "list-style-position", "list-style-type", "margin", "margin-block", "margin-bottom", "margin-inline", "margin-left", "margin-right",
    "margin-top", "mask", "max-block-size", "max-height", "max-inline-size", "max-width", "min-block-size", "min-height",
    "min-inline-size", "min-width", "mix-blend-mode", "object-fit", "object-position", "opacity", "order", "outline", "outline-color",
    "outline-offset", "outline-style", "outline-width", "overflow", "overflow-wrap", "overflow-x", "overflow-y", "overscroll-behavior",
    "padding", "padding-block", "padding-bottom", "padding-inline", "padding-left", "padding-right", "padding-top", "page-break-after",
    "page-break-before", "perspective", "place-content", "place-items", "place-self", "pointer-events", "position", "quotes", "resize",
    "right", "rotate", "row-gap", "scale", "scroll-behavior", "scroll-margin", "scroll-padding", "scroll-snap-type", "scrollbar-width",
    "stroke", "stroke-width", "tab-size", "table-layout", "text-align", "text-align-last", "text-decoration", "text-decoration-color",
    "text-decoration-line", "text-decoration-style", "text-indent", "text-overflow", "text-rendering", "text-shadow", "text-transform",
    "text-underline-offset", "top", "touch-action", "transform", "transform-origin", "transform-style", "transition", "transition-behavior", "transition-delay",
    "transition-duration", "transition-property", "transition-timing-function", "translate", "unicode-bidi", "user-select",
    "vertical-align", "visibility", "-webkit-box-orient", "-webkit-line-clamp", "white-space", "width", "will-change", "word-break", "word-spacing", "word-wrap", "writing-mode",
    "z-index", "zoom",
  ];
  const camel = (p) => p.replace(/-([a-z])/g, (_, c) => c.toUpperCase());
  const dashed = (p) => (p.startsWith("--") ? p : p.replace(/[A-Z]/g, (c) => "-" + c.toLowerCase()).replace(/^(webkit|moz|ms)-/, "-$1-"));

  const styleName = (p) => (isCssProp(p) ? p : (p = dashed(String(p))).startsWith("--") ? p : p.toLowerCase());

  // the style attribute as an ordered map of declarations
  function parseStyle(text) {
    const m = new Map();
    const flat = N.parseStyle(text);
    for (let i = 0; i < flat.length; i += 3) {
      m.delete(flat[i]);
      m.set(flat[i], { value: flat[i + 1], important: flat[i + 2] });
    }
    return m;
  }
  const serializeOne = (k, d) => k + ": " + d.value + (d.important ? " !important;" : ";");
  function serializeStyle(m) {
    let text = "";
    for (const [k, d] of m) text += (text && " ") + serializeOne(k, d);
    return text;
  }

  let KNOWN = null;
  const isCssProp = (p) => (KNOWN || (KNOWN = new Set(CSS_PROPS))).has(p);

  // Shorthands: `el.style` stores longhands (as Chromium does), so a
  // longhand reads back from a shorthand and a shorthand reads back (and
  // serializes) when all its longhands are set.
  const SIDES = ["top", "right", "bottom", "left"];
  const box = (pre, post = "") => SIDES.map((x) => pre + x + post);
  const SHORT = {
    "margin": { kind: "box", longs: box("margin-") },
    "padding": { kind: "box", longs: box("padding-") },
    "inset": { kind: "box", longs: SIDES.slice() },
    "border-width": { kind: "box", longs: box("border-", "-width") },
    "border-style": { kind: "box", longs: box("border-", "-style") },
    "border-color": { kind: "box", longs: box("border-", "-color") },
    "border-radius": { kind: "box", longs: ["border-top-left-radius", "border-top-right-radius", "border-bottom-right-radius", "border-bottom-left-radius"] },
    "overflow": { kind: "pair", longs: ["overflow-x", "overflow-y"] },
    "gap": { kind: "pair", longs: ["row-gap", "column-gap"] },
  };
  for (const x of SIDES) SHORT["border-" + x] = { kind: "side", longs: ["border-" + x + "-width", "border-" + x + "-style", "border-" + x + "-color"] };
  SHORT.border = { kind: "border", longs: SIDES.flatMap((x) => SHORT["border-" + x].longs) };
  // the order groups are tried in when serializing
  const GROUPS = ["border", "margin", "padding", "inset", "border-width", "border-style", "border-color", "border-radius", "overflow", "gap",
    "border-top", "border-right", "border-bottom", "border-left"];
  // the groups each longhand is in, in that order
  const GROUPS_OF = new Map();
  for (const g of GROUPS) for (const l of SHORT[g].longs) GROUPS_OF.set(l, [...(GROUPS_OF.get(l) || []), g]);
  // the shorthands that setting one replaces: itself and those within it
  // (they stand in a declaration list when they can't be expanded)
  const within = (g) => (SHORT[g].within ??= GROUPS.filter((h) => SHORT[h].longs.every((l) => SHORT[g].longs.includes(l))));
  const WIDE = /^(inherit|initial|unset|revert|revert-layer)$/i;
  const isWide = (v) => v.length > 4 && WIDE.test(v);
  const BSTYLE = /^(none|hidden|dotted|dashed|solid|double|groove|ridge|inset|outset)$/i;
  const BWIDTH = /^(thin|medium|thick)$|^[-+.\d]/i;

  function splitValue(v) {
    if (!/["'()]/.test(v)) return v.trim().split(/\s+/);
    const out = [];
    let depth = 0, quote = "", cur = "";
    for (const ch of v.trim()) {
      if (quote) { cur += ch; if (ch === quote) quote = ""; }
      else if (ch === '"' || ch === "'") { quote = ch; cur += ch; }
      else if (ch === "(") { depth++; cur += ch; }
      else if (ch === ")") { depth--; cur += ch; }
      else if (/\s/.test(ch) && depth <= 0) { if (cur) out.push(cur); cur = ""; }
      else cur += ch;
    }
    if (cur) out.push(cur);
    return out;
  }
  // longhand [name, value] pairs of a shorthand declaration, or null
  function expand(name, value) {
    const def = SHORT[name];
    if (!def) return null;
    if (isWide(value.trim())) return def.longs.map((l) => [l, value.trim()]);
    if (/var\(|\//.test(value)) return null;
    const t = splitValue(value);
    if (def.kind === "box") {
      if (t.length < 1 || t.length > 4) return null;
      const [a, b = a, c = a, d = b] = t;
      const v = t.length === 1 ? [a, a, a, a] : t.length === 2 ? [a, b, a, b] : t.length === 3 ? [a, b, c, b] : [a, b, c, d];
      return def.longs.map((l, i) => [l, v[i]]);
    }
    if (def.kind === "pair") {
      if (t.length < 1 || t.length > 2) return null;
      return def.longs.map((l, i) => [l, t[i] === undefined ? t[0] : t[i]]);
    }
    let w, st, c;
    for (const x of t) {
      if (BSTYLE.test(x) && st === undefined) st = x;
      else if (BWIDTH.test(x) && w === undefined) w = x;
      else if (c === undefined) c = x;
      else return null;
    }
    const trio = [w === undefined ? "medium" : w, st === undefined ? "none" : st, c === undefined ? "currentcolor" : c];
    if (def.kind === "side") return def.longs.map((l, i) => [l, trio[i]]);
    return def.longs.map((l, i) => [l, trio[i % 3]]);
  }
  function longhands(m) {
    const L = new Map();
    for (const [k, d] of m) {
      const e = expand(k, d.value);
      if (e) for (const [l, v] of e) L.set(l, { value: v, important: d.important });
      else L.set(k, d);
    }
    return L;
  }
  // the shorthand value for a complete group of longhands, or null
  function compose(g, L) {
    const def = SHORT[g];
    const ds = def.longs.map((l) => L.get(l));
    if (ds.some((d) => !d) || ds.some((d) => d.important !== ds[0].important)) return null;
    const v = ds.map((d) => d.value);
    // a shorthand with var() could not be read back into its longhands
    if (v.some((x) => x.includes("var("))) return null;
    if (v.some(isWide)) return v.every((x) => x === v[0]) ? v[0] : null;
    if (def.kind === "box") {
      const [t, r, b, l] = v;
      return l === r ? (t === b ? (t === r ? t : t + " " + r) : t + " " + r + " " + b) : v.join(" ");
    }
    if (def.kind === "pair") return v[0] === v[1] ? v[0] : v.join(" ");
    const trio = (x) => [x[0] === "medium" ? null : x[0], x[1] === "none" ? null : x[1], x[2] === "currentcolor" ? null : x[2]].filter((y) => y !== null);
    // all defaults but the style (`border: none`): the style alone
    if (def.kind === "side") return trio(v).join(" ") || v[1];
    for (let i = 3; i < 12; i++) if (v[i] !== v[i % 3]) return null;
    return trio(v.slice(0, 3)).join(" ") || v[1];
  }
  // longhands back into declarations, shorthands where a group is complete;
  // `longs`, if given, gets the longhands in the order these declare them
  function compact(L, longs) {
    if (L.size < 2) return L;
    let grouped = 0;
    for (const k of L.keys()) if (GROUPS_OF.has(k)) grouped++;
    if (grouped < 2) return L;
    const out = new Map();
    const used = new Set();
    for (const [k, d] of L) {
      if (used.has(k)) continue;
      let done = false;
      for (const g of GROUPS_OF.get(k) || []) {
        const def = SHORT[g];
        if (def.longs.some((l) => !L.has(l) || used.has(l))) continue;
        const v = compose(g, L);
        if (v === null) continue;
        out.set(g, { value: v, important: d.important });
        for (const l of def.longs) {
          used.add(l);
          if (longs) longs.set(l, L.get(l));
        }
        done = true;
        break;
      }
      if (!done) {
        out.set(k, d);
        if (longs) longs.set(k, d);
      }
    }
    return out;
  }
  // the longhands an element declares; a style object keeps those it read
  // or wrote last, with the attribute's text at that time
  const declared = (style) => {
    const s = style[I];
    const text = N.attr(s.el, "style") || "";
    if (s.text !== text) {
      s.text = text;
      s.longs = longhands(parseStyle(text));
      s.written = text === "";
    }
    return s.longs;
  };
  const writeStyle = (style, L, simple) => {
    const s = style[I];
    const longs = new Map();
    const out = compact(L, longs);
    const text = serializeStyle(out);
    // what reading `text` would give, if nothing in it can be read otherwise
    s.text = simple && L.size ? text : null;
    s.longs = out.size === L.size ? L : longs;
    s.written = true;
    if (text) N.setAttr(s.el, "style", text);
    else N.removeAttr(s.el, "style");
  };
  const canCompose = (L, long) => {
    const groups = GROUPS_OF.get(long);
    return groups !== undefined && groups.some((g) => SHORT[g].longs.every((l) => L.has(l)));
  };
  function setDeclaration(style, p, v, prio) {
    const L = declared(style);
    const s = style[I];
    v = v == null ? "" : String(v).trim();
    const custom = p.startsWith("--");
    const simple = !(custom ? /[^\w\s.,#%+-]/ : /["';!]/).test(v);
    const important = !!prio && String(prio).toLowerCase() === "important";
    const old = L.get(p);
    // the same again: only observers can tell
    if (old && old.value === v && old.important === important && s.written && s.text) return void N.setAttr(s.el, "style", s.text);
    if (v === "") {
      if (SHORT[p]) for (const l of [...SHORT[p].longs, ...within(p)]) L.delete(l);
      L.delete(p);
    }
    // an unknown property, or an invalid value, is ignored and the valid
    // one stays (F92); a value with var() is checked when it is used,
    // but only for a property that exists
    else if (!(custom || isCssProp(p)) || !N.cssSupports(p, v)) return;
    else {
      const e = expand(p, v);
      if (e) {
        for (const g of within(p)) L.delete(g);
        for (const [l, x] of e) L.set(l, { value: x, important });
      } else {
        // a shorthand that can't be expanded (var(), a slash) replaces
        // the longhands it covers
        if (SHORT[p]) for (const l of [...SHORT[p].longs, ...within(p)]) L.delete(l);
        const more = simple && s.written && !SHORT[p] && !L.has(p);
        L.set(p, { value: v, important });
        // one more at the end of what was written here before
        if (more && !canCompose(L, p)) {
          s.text += (s.text && " ") + serializeOne(p, L.get(p));
          return void N.setAttr(s.el, "style", s.text);
        }
      }
    }
    writeStyle(style, L, simple);
  }
  // a property's value in the longhand map: the shorthand composed from its longhands
  function lookup(L, p) {
    const d = L.get(p);
    if (d) return d;
    if (SHORT[p]) {
      const v = compose(p, L);
      if (v !== null) return { value: v, important: L.get(SHORT[p].longs[0]).important };
    }
    return null;
  }

  class CSSStyleDeclaration {
    constructor() { illegal(); }
    get cssText() { return N.attr(this[I].el, "style") === null ? "" : serializeStyle(compact(declared(this))); }
    set cssText(v) { N.setAttr(this[I].el, "style", str(v)); }
    get length() { return declared(this).size; }
    item(i) { return [...declared(this).keys()][i >>> 0] || ""; }
    getPropertyValue(p) {
      const d = lookup(declared(this), styleName(p));
      return d ? d.value : "";
    }
    getPropertyPriority(p) {
      const d = lookup(declared(this), styleName(p));
      return d && d.important ? "important" : "";
    }
    setProperty(p, v, prio) {
      setDeclaration(this, styleName(p), v, prio);
    }
    removeProperty(p) {
      const old = this.getPropertyValue(p);
      this.setProperty(p, "");
      return old;
    }
    get parentRule() { return null; }
    get cssFloat() { return this.getPropertyValue("float"); }
    set cssFloat(v) { this.setProperty("float", v); }
  }
  const styleOf = (el) => {
    let cache = el[CACHE];
    if (!cache) hidden(el, CACHE, (cache = {}));
    if (!cache.style) {
      cache.style = Object.create(CSSStyleDeclaration.prototype);
      hidden(cache.style, I, { el });
    }
    return cache.style;
  };

  class CSSComputedStyle {
    constructor() { illegal(); }
    getPropertyValue(p) {
      return N.computed(this[I].el, styleName(p), this[I].pseudo);
    }
    getPropertyPriority() { return ""; }
    setProperty() { throw domError("NoModificationAllowedError", "These styles are computed, and therefore read-only."); }
    removeProperty() { throw domError("NoModificationAllowedError", "These styles are computed, and therefore read-only."); }
    get cssText() { return ""; }
    get length() { return CSS_PROPS.length; }
    item(i) { return CSS_PROPS[i >>> 0] || ""; }
    get cssFloat() { return this.getPropertyValue("float"); }
  }
  // one loop for both classes: this runs on every page
  for (const p of CSS_PROPS) {
    const get = function () { return this.getPropertyValue(p); };
    const set = function (v) { setDeclaration(this, p, v); };
    const c = camel(p);
    const style = { configurable: true, enumerable: true, get, set };
    const computed = { configurable: true, enumerable: true, get };
    Object.defineProperty(CSSStyleDeclaration.prototype, c, style);
    Object.defineProperty(CSSComputedStyle.prototype, c, computed);
    if (c !== p) {
      Object.defineProperty(CSSStyleDeclaration.prototype, p, style);
      Object.defineProperty(CSSComputedStyle.prototype, p, computed);
    }
  }

  // dataset: a DOMStringMap ([LegacyOverrideBuiltIns], named getter,
  // setter and deleter) as a Proxy over the element's data-* attributes,
  // live in both directions. The target holds the element (under I) and
  // the proxy (under CACHE); the name conversions are natives (N.dataAttr,
  // N.dataGet, N.dataKeys).
  const dataAttrOf = (el, k) => {
    const a = N.dataAttr(k);
    return a === null || N.attr(el, a) === null ? null : a;
  };
  class DOMStringMap {
    constructor() { illegal(); }
  }
  const datasetTraps = {
    get(t, k, r) {
      if (typeof k === "string") {
        const v = N.dataGet(t[I], k);
        if (v !== null) return v;
      }
      return Reflect.get(t, k, r);
    },
    set(t, k, v, r) {
      if (typeof k !== "string" || r !== t[CACHE]) return Reflect.set(t, k, v, r);
      setDataItem(t[I], k, v);
      return true;
    },
    has(t, k) {
      if (typeof k === "string" && N.dataGet(t[I], k) !== null) return true;
      return Reflect.has(t, k);
    },
    deleteProperty(t, k) {
      if (typeof k === "string") {
        const a = dataAttrOf(t[I], k);
        if (a !== null) {
          N.removeAttr(t[I], a);
          return true;
        }
      }
      return Reflect.deleteProperty(t, k);
    },
    getOwnPropertyDescriptor(t, k) {
      if (typeof k === "string") {
        const v = N.dataGet(t[I], k);
        if (v !== null) return { value: v, writable: true, enumerable: true, configurable: true };
      }
      if (k === I || k === CACHE) return undefined;
      return Reflect.getOwnPropertyDescriptor(t, k);
    },
    defineProperty(t, k, desc) {
      if (typeof k !== "string") return k === I || k === CACHE ? false : Reflect.defineProperty(t, k, desc);
      if ("get" in desc || "set" in desc) return false;
      setDataItem(t[I], k, desc.value);
      return true;
    },
    ownKeys(t) {
      const keys = N.dataKeys(t[I]);
      for (const k of Reflect.ownKeys(t)) if (k !== I && k !== CACHE && !keys.includes(k)) keys.push(k);
      return keys;
    },
    preventExtensions() { return false; },
    setPrototypeOf(t, p) { return Reflect.setPrototypeOf(t, p); },
  };
  function setDataItem(el, k, v) {
    const a = N.dataAttr(k);
    if (a === null) throw domError("SyntaxError", "Failed to set a named property '" + k + "' on 'DOMStringMap': '" + k + "' is not a valid property name.");
    N.setAttr(el, a, String(v));
  }
  function datasetOf(el) {
    let cache = el[CACHE];
    if (!cache) hidden(el, CACHE, (cache = {}));
    let d = cache.dataset;
    if (!d) {
      const t = Object.create(DOMStringMap.prototype);
      hidden(t, I, el);
      d = new Proxy(t, datasetTraps);
      // the proxy itself, to tell a direct [[Set]] from one through the prototype chain
      hidden(t, CACHE, d);
      cache.dataset = d;
    }
    return d;
  }

  // Attributes as objects. The engine only has names, values and
  // namespaces: `el[ATTRS]`
  // is made when a script asks for the first of these, and keeps
  // the one object of each attribute.
  const ATTRS = Symbol("attributes");
  const alone = () => {
    throw domError("HierarchyRequestError", "This node type does not support this method.");
  };
  class Attr extends Node {
    get name() { return this[I].name; }
    get localName() { return this[I].ns === null ? this[I].name : this[I].name.replace(/^.*?:/, ""); }
    get nodeName() { return this[I].name; }
    get value() {
      const s = this[I];
      if (attrOwner(this)) s.value = N.attr(s.el, s.name, true);
      return s.value;
    }
    set value(v) {
      const s = this[I];
      v = String(v);
      if (attrOwner(this)) N.setAttr(s.el, s.name, v, true);
      s.value = v;
    }
    get nodeValue() { return this.value; }
    set nodeValue(v) { this.value = str(v); }
    get textContent() { return this.value; }
    set textContent(v) { this.value = str(v); }
    get ownerElement() { return attrOwner(this); }
    get ownerDocument() { return attrOwner(this) ? N.owner(this[I].el) : this[I].doc || N.document(); }
    get specified() { return true; }
    get namespaceURI() { return this[I].ns; }
    get prefix() { return this[I].ns !== null && this[I].name.includes(":") ? this[I].name.split(":")[0] : null; }
    get nodeType() { return 2; }
    get isConnected() { return false; }
    getRootNode() { return this; }
    get parentNode() { return null; }
    get parentElement() { return null; }
    get firstChild() { return null; }
    get lastChild() { return null; }
    get previousSibling() { return null; }
    get nextSibling() { return null; }
    hasChildNodes() { return false; }
    get childNodes() { return once(this, KIDS, () => nodeList([])); }
    appendChild() { alone(); }
    insertBefore() { alone(); }
    replaceChild() { alone(); }
    cloneNode() { return makeAttr(null, this.name, this.value, this[I].ns, this.ownerDocument); }
    contains(o) { return o === this; }
    isEqualNode(o) { return o instanceof Attr && o[I].ns === this[I].ns && o.localName === this.localName && o.value === this.value; }
    normalize() {}
  }
  const makeAttr = (el, name, value, ns = null, doc = null) => {
    const a = Object.create(Attr.prototype);
    hidden(a, I, { el, name, value, ns, doc });
    return a;
  };
  // the element that has it, if it still does
  const attrOwner = (a) => {
    const s = a[I];
    if (s.el && N.attr(s.el, s.name, true) === null) {
      s.doc = N.owner(s.el);
      s.el = null;
    }
    return s.el;
  };
  class NamedNodeMap {
    constructor() { illegal(); }
    get length() { return N.listLen(this); }
    item(i) { return this[i >>> 0] || null; }
    getNamedItem(n) { return attrNode(this[I], n); }
    getNamedItemNS(ns, n) { return attrNodeNS(this[I], ns, n); }
    setNamedItem(a) { return setAttrNode(this[I], a); }
    setNamedItemNS(a) { return setAttrNode(this[I], a); }
    removeNamedItem(n) {
      const a = attrNode(this[I], n);
      if (!a) throw domError("NotFoundError", "No item with name '" + n + "' was found.");
      return removeAttr(this[I], a.name, true), a;
    }
    removeNamedItemNS(ns, n) {
      const a = attrNodeNS(this[I], ns, n);
      if (!a) throw domError("NotFoundError", "No item with name '" + n + "' was found.");
      return removeAttr(this[I], a.name, true), a;
    }
  }
  NamedNodeMap.prototype[Symbol.iterator] = Array.prototype.values;
  function attributesOf(el) {
    let c = el[ATTRS];
    if (!c) {
      hidden(el, ATTRS, (c = { map: null, nodes: new Map() }));
      c.map = N.list(NamedNodeMap.prototype, () => readAttrs(el));
      hidden(c.map, I, el);
    }
    // (looks if the document has changed, which gives it its names)
    N.listLen(c.map);
    return c.map;
  }
  // the objects of the attributes `el` has now
  function readAttrs(el) {
    const { map, nodes } = el[ATTRS];
    const now = N.attrs(el);
    const names = new Set();
    const list = now.map(([name, value, ns]) => {
      names.add(name);
      let a = nodes.get(name);
      if (a) a[I].value = value;
      else {
        nodes.set(name, (a = makeAttr(el, name, value, ns)));
        if (/^[a-z_][\w-]*$/i.test(name) && !(name in map)) hidden(map, name, a);
      }
      return a;
    });
    for (const name of nodes.keys()) if (!names.has(name)) forgetAttr(el, name);
    return list;
  }
  // the object for `name` is no longer the element's
  function forgetAttr(el, name) {
    const { map, nodes } = el[ATTRS];
    const a = nodes.get(name);
    if (!a) return;
    a[I].doc = N.owner(el);
    a[I].el = null;
    nodes.delete(name);
    if (hasOwn(map, name)) delete map[name];
  }
  // (names of HTML elements' attributes are in lower case, but not where
  // the whole name is known: `exact`)
  const attrCase = (el, n) => (N.ns(el) === XHTML && inHTML(el) ? n.toLowerCase() : n);
  function removeAttr(el, name, exact) {
    if (el[ATTRS]) {
      attributesOf(el);
      forgetAttr(el, exact ? name : attrCase(el, name));
    }
    N.removeAttr(el, name, exact);
  }
  function attrNode(el, n) {
    attributesOf(el);
    return el[ATTRS].nodes.get(attrCase(el, String(n))) || null;
  }
  function attrNodeNS(el, ns, n) {
    const name = N.attrNS(el, str(ns) || null, String(n));
    if (name === null) return null;
    attributesOf(el);
    return el[ATTRS].nodes.get(name) || null;
  }
  const needAttr = (a, what) => {
    if (!(a instanceof Attr)) throw new TypeError("Failed to execute '" + what + "': parameter 1 is not of type 'Attr'.");
  };
  function setAttrNode(el, a) {
    needAttr(a, "setAttributeNode");
    const owner = attrOwner(a);
    if (owner === el) return a;
    if (owner) throw domError("InUseAttributeError", "The node provided is an attribute node that is already an attribute of another Element; attribute nodes must be explicitly cloned.");
    const old = attrNodeNS(el, a[I].ns, a.localName);
    if (old && old.name !== a.name) removeAttr(el, old.name, true);
    else if (old) forgetAttr(el, old.name);
    const { map, nodes } = (attributesOf(el), el[ATTRS]);
    nodes.set(a.name, a);
    N.setAttrNS(el, a.name, a.value, a[I].ns);
    a[I].el = el;
    if (!(a.name in map)) hidden(map, a.name, a);
    return old;
  }

  // ---------------------------------------------------------- Element

  const ADJ = ["beforebegin", "afterbegin", "beforeend", "afterend"];
  function adjacent(el, where, node) {
    where = String(where).toLowerCase();
    const p = N.parent(el);
    switch (where) {
      case "beforebegin":
        if (!p) return null;
        N.insert(p, node, el);
        return node;
      case "afterbegin":
        N.insert(el, node, N.first(el));
        return node;
      case "beforeend":
        N.insert(el, node, null);
        return node;
      case "afterend":
        if (!p) return null;
        N.insert(p, node, N.next(el));
        return node;
    }
    throw domError("SyntaxError", "The value provided ('" + where + "') is not one of '" + ADJ.join("', '") + "'.");
  }

  class Element extends Node {
    get tagName() { return N.name(this); }
    get localName() { return N.local(this); }
    get namespaceURI() { return N.ns(this); }
    get prefix() { return N.prefix(this); }
    get id() { return N.attr(this, "id") || ""; }
    set id(v) { N.setAttr(this, "id", String(v)); }
    get className() { return N.attr(this, "class") || ""; }
    set className(v) { N.setAttr(this, "class", String(v)); }
    get classList() { return tokenList(this, "class"); }
    set classList(v) { N.setAttr(this, "class", String(v)); }
    get attributes() { return attributesOf(this); }
    getAttribute(n) { return N.attr(this, String(n)); }
    getAttributeNS(ns, n) {
      const name = N.attrNS(this, str(ns) || null, String(n));
      return name === null ? null : N.attr(this, name, true);
    }
    getAttributeNode(n) { return attrNode(this, n); }
    getAttributeNodeNS(ns, n) { return attrNodeNS(this, ns, n); }
    setAttributeNode(a) { return setAttrNode(this, a); }
    setAttributeNodeNS(a) { return setAttrNode(this, a); }
    removeAttributeNode(a) {
      needAttr(a, "removeAttributeNode");
      if (attrOwner(a) !== this) throw domError("NotFoundError", "The node provided is owned by another element.");
      return removeAttr(this, a.name, true), a;
    }
    setAttribute(n, v) { N.setAttr(this, String(n), String(v)); }
    setAttributeNS(ns, n, v) {
      const [uri, , local] = splitName(ns, String(n), 2);
      const name = N.attrNS(this, uri, local);
      if (name === null) N.setAttrNS(this, String(n), String(v), uri);
      else N.setAttr(this, name, String(v), true);
    }
    removeAttribute(n) { removeAttr(this, String(n)); }
    removeAttributeNS(ns, n) {
      const name = N.attrNS(this, str(ns) || null, String(n));
      if (name !== null) removeAttr(this, name, true);
    }
    hasAttribute(n) { return N.attr(this, String(n)) !== null; }
    hasAttributeNS(ns, n) { return N.attrNS(this, str(ns) || null, String(n)) !== null; }
    hasAttributes() { return N.attrs(this).length > 0; }
    getAttributeNames() { return N.attrs(this).map((p) => p[0]); }
    toggleAttribute(n, force) {
      n = String(n);
      if (!N.validName(n, 2)) throw badName(n);
      const has = N.attr(this, n) !== null;
      if (has && force !== true) {
        removeAttr(this, n);
        return false;
      }
      if (!has && force !== false) {
        N.setAttr(this, n, "");
        return true;
      }
      return has;
    }
    get innerHTML() { return N.innerHTML(this); }
    set innerHTML(v) { N.setInnerHTML(this, str(v)); }
    get outerHTML() { return N.outerHTML(this); }
    set outerHTML(v) {
      const p = N.parent(this);
      if (!p) return;
      if (N.type(p) === 9) throw domError("NoModificationAllowedError", "Failed to set the 'outerHTML' property on 'Element': This element's parent is of type '#document'.");
      together(() => N.insert(p, N.fragmentHTML(p, str(v)), this, true));
    }
    insertAdjacentHTML(where, html) {
      const lw = String(where).toLowerCase();
      const ctx = lw === "beforebegin" || lw === "afterend" ? N.parent(this) || this : this;
      together(() => adjacent(this, where, N.fragmentHTML(ctx, str(html))));
    }
    insertAdjacentElement(where, el) { return adjacent(this, where, el); }
    insertAdjacentText(where, t) { adjacent(this, where, N.createText(str(t))); }
    matches(s) { return N.matches(this, String(s)); }
    webkitMatchesSelector(s) { return N.matches(this, String(s)); }
    closest(s) { return N.closest(this, String(s)); }
    getBoundingClientRect() {
      const rs = N.rects(this);
      if (!rs.length) return new DOMRect(0, 0, 0, 0);
      let [x0, y0, w, h] = rs[0];
      if (rs.length === 1) return new DOMRect(x0, y0, w, h);
      let x1 = x0 + w, y1 = y0 + h;
      for (const [x, y, rw, rh] of rs) {
        x0 = Math.min(x0, x);
        y0 = Math.min(y0, y);
        x1 = Math.max(x1, x + rw);
        y1 = Math.max(y1, y + rh);
      }
      return new DOMRect(x0, y0, x1 - x0, y1 - y0);
    }
    getClientRects() { return N.rects(this).map(([x, y, w, h]) => new DOMRect(x, y, w, h)); }
    scrollIntoView(arg) {
      const b = N.box(this);
      if (!b) return;
      const vp = N.viewport();
      const alignEnd = arg === false || (arg && typeof arg === "object" && (arg.block === "end" || arg.block === "nearest"));
      const center = arg && typeof arg === "object" && arg.block === "center";
      const y = alignEnd ? b[1] + b[3] - vp[1] : center ? b[1] + b[3] / 2 - vp[1] / 2 : b[1];
      N.scrollTo(vp[3], y);
    }
    // scroll, scrollTo and scrollBy don't call one another through the
    // object: polyfills replace one and have it call the old other
    scroll(x, y) { elementScrollTo(this, x, y); }
    scrollTo(x, y) { elementScrollTo(this, x, y); }
    scrollBy(x, y) {
      if (isRootScroller(this)) return windowScrollBy(x, y);
      const s = N.elScroll(this);
      if (!s) return;
      const [a, b] = normScroll(x, y, [0, 0]);
      N.elScrollTo(this, s[0] + a, s[1] + b);
    }
    get scrollTop() {
      if (isRootScroller(this)) return N.viewport()[4];
      const s = N.elScroll(this);
      return s ? s[1] : 0;
    }
    set scrollTop(v) {
      if (isRootScroller(this)) return N.scrollTo(N.viewport()[3], +v);
      N.elScrollTo(this, NaN, +v);
    }
    get scrollLeft() {
      if (isRootScroller(this)) return N.viewport()[3];
      const s = N.elScroll(this);
      return s ? s[0] : 0;
    }
    set scrollLeft(v) {
      if (isRootScroller(this)) return N.scrollTo(+v, N.viewport()[4]);
      N.elScrollTo(this, +v, NaN);
    }
    get scrollWidth() {
      if (this === N.document().documentElement) return Math.round(N.viewport()[5]);
      const b = N.box(this);
      return b ? Math.round(b[6]) : 0;
    }
    get scrollHeight() {
      if (this === N.document().documentElement) return Math.round(N.viewport()[6]);
      const b = N.box(this);
      return b ? Math.round(b[7]) : 0;
    }
    get clientWidth() {
      if (this === N.document().documentElement) return Math.round(N.viewport()[0]);
      const b = N.box(this);
      return b ? Math.round(b[4]) : 0;
    }
    get clientHeight() {
      if (this === N.document().documentElement) return Math.round(N.viewport()[1]);
      const b = N.box(this);
      return b ? Math.round(b[5]) : 0;
    }
    get clientLeft() {
      const b = N.box(this);
      return b ? Math.round(b[8]) : 0;
    }
    get clientTop() {
      const b = N.box(this);
      return b ? Math.round(b[9]) : 0;
    }
    animate(keyframes, options) { return animations().animate(this, keyframes, options); }
    getAnimations(options) { return animationApi ? animationApi.animationsOf(this, !!(options && options.subtree)) : []; }
    requestFullscreen() { return Promise.reject(domError("NotSupportedError", "Fullscreen is not supported.")); }
    requestPointerLock() {}
    setPointerCapture() {}
    releasePointerCapture() {}
    hasPointerCapture() { return false; }
  }
  define(Element.prototype, parentNodeMixin);
  define(Element.prototype, childNodeMixin);
  // What `with` and event handler attributes don't take from an element.
  const unscopable = (names) => ({ value: Object.fromEntries(names.map((n) => [n, true])), configurable: true });
  Object.defineProperty(Element.prototype, Symbol.unscopables, unscopable(["after", "append", "before", "prepend", "remove", "replaceChildren", "replaceWith", "slot"]));

  // ---------------------------------------------------------- focus and activation

  function focusElement(el) {
    if (el && N.hasShadows()) el = N.focusDelegate(el);
    const prev = N.active();
    if (prev === el) return;
    if (el && !N.focusable(el)) return;
    N.focus(el);
    if (prev) {
      fire(prev, new FocusEvent("blur", { composed: true, relatedTarget: el, view: G }));
      fire(prev, new FocusEvent("focusout", { bubbles: true, composed: true, relatedTarget: el, view: G }));
    }
    if (el) {
      fire(el, new FocusEvent("focus", { composed: true, relatedTarget: prev, view: G }));
      fire(el, new FocusEvent("focusin", { bubbles: true, composed: true, relatedTarget: prev, view: G }));
    }
  }

  const inputType = (el) => (N.attr(el, "type") || "text").toLowerCase();
  const isCheckable = (el) => N.local(el) === "input" && N.ns(el) === "http://www.w3.org/1999/xhtml" && ["checkbox", "radio"].includes(inputType(el));
  const disabled = (el) => N.disabled(el);
  const formOf = (el) => {
    const id = N.attr(el, "form");
    if (id) {
      const f = N.byId(id, null);
      if (f && N.local(f) === "form") return f;
    }
    for (let p = N.parent(el); p; p = N.parent(p)) if (N.type(p) === 1 && N.local(p) === "form") return p;
    return null;
  };

  // the default action of an unprevented click on `el`, or on what it is in
  function activate(el, ev) {
    for (const n of ev.bubbles ? ev[I].path : [el]) {
      if (!isNode(n) || N.type(n) !== 1) continue;
      const tag = N.local(n);
      if ((tag === "a" || tag === "area") && N.attr(n, "href") !== null) {
        N.activate(n, modBits(ev));
        return;
      }
      if (tag === "label") {
        const c = labelControl(n);
        if (c && c !== el && !c.contains(el)) {
          focusElement(c);
          clickElement(c, ev);
        }
        return;
      }
      if (tag === "video" || tag === "audio") {
        if (N.attr(n, "controls") === null) continue;
        N.activate(n, modBits(ev));
        return;
      }
      if (tag === "summary") {
        const d = N.parent(n);
        if (d && N.local(d) === "details") {
          d.toggleAttribute("open");
          G.setTimeout(() => fire(d, new Event("toggle")), 0);
        }
        return;
      }
      if (tag === "button" || (tag === "input" && ["submit", "image", "reset"].includes(inputType(n)))) {
        if (disabled(n)) return;
        const ty = tag === "button" ? (N.attr(n, "type") || "submit").toLowerCase() : inputType(n);
        const form = formOf(n);
        if (!form) return;
        if (ty === "reset") G.HTMLFormElement.prototype.reset.call(form);
        else if (ty === "submit" || ty === "image") requestSubmit(form, n);
        return;
      }
      if (tag === "select" || tag === "input" || tag === "textarea") {
        if (tag === "select" || (tag === "input" && PICKED.includes(inputType(n)))) N.activate(n, 0);
        return;
      }
    }
  }
  const modBits = (ev) => (ev ? (ev.shiftKey ? 1 : 0) | (ev.ctrlKey ? 2 : 0) | (ev.altKey ? 4 : 0) | (ev.metaKey ? 8 : 0) : 0);

  let clicking = null;
  // a click by the user or `click()`; `init` carries coordinates for those
  // from the mouse
  function clickElement(el, init, trusted = false) {
    if (clicking === el || disabled(el)) return true;
    const prevClicking = clicking;
    clicking = el;
    try {
      const ev = new PointerEvent("click", Object.assign({ bubbles: true, cancelable: true, composed: true, view: G, detail: 1, pointerId: trusted ? 1 : -1 }, init && !(init instanceof Event) ? init : {}));
      ev[I].trusted = trusted;
      return dispatchClick(el, ev);
    } finally {
      clicking = prevClicking;
    }
  }
  // the other radio button that is on in the group of `el`
  const radioOn = (el) => {
    const name = N.attr(el, "name");
    return name ? N.byTag(N.root(el), "input").find((r) => r !== el && inputType(r) === "radio" && N.checked(r) && N.attr(r, "name") === name && formOf(r) === formOf(el)) : null;
  };
  // legacy pre-activation (checkbox toggle), dispatch, then the default
  // action unless prevented
  function dispatchClick(el, ev) {
    const toggle = isCheckable(el);
    let old, other;
    if (toggle) {
      const radio = inputType(el) === "radio";
      old = N.checked(el);
      if (radio && !old) other = radioOn(el);
      N.setChecked(el, radio || !old);
    }
    if (!dispatch(el, ev)) {
      if (toggle) N.setChecked(el, old);
      if (other) N.setChecked(other, true);
      return false;
    }
    if (!toggle) activate(el, ev);
    else if (N.checked(el) !== old && N.connected(el)) {
      fire(el, new Event("input", { bubbles: true, composed: true }));
      fire(el, new Event("change", { bubbles: true }));
    }
    return true;
  }

  // the inputs a click opens a picker for
  const PICKED = ["file", "date", "month", "week", "time", "datetime-local", "color"];

  // fire `invalid` at each control; show the user the first whose listeners
  // didn't take care of it (when `show`)
  function checkAll(controls, show) {
    let first = null;
    for (const c of controls) {
      if (fire(c, new Event("invalid", { cancelable: true })) && !first) first = c;
    }
    if (show && first) N.reportInvalid(first);
    return controls.length === 0;
  }
  const checkOne = (el, show) => checkAll(N.willValidate(el) && N.validity(el) ? [el] : [], show);

  // forms whose submission events are running
  const submitting = new Set();
  // a submission the user (or `requestSubmit()`) asked for: validation, the
  // `submit` event, then the submission
  function requestSubmit(form, submitter) {
    if (!N.connected(form) || submitting.has(form)) return false;
    submitting.add(form);
    try {
      N.touchForm(form);
      const skip = N.attr(form, "novalidate") !== null || (submitter && N.attr(submitter, "formnovalidate") !== null);
      if (!skip && !checkAll(N.invalidControls(form), true)) return false;
      const by = submitter && submitter !== form ? submitter : null;
      if (!fire(form, new SubmitEvent("submit", { bubbles: true, cancelable: true, submitter: by }))) return false;
    } finally {
      submitting.delete(form);
    }
    submitNow(form, submitter || null);
    return true;
  }
  function submitNow(form, submitter) {
    if (!N.connected(form)) return;
    const method = (submitter && N.attr(submitter, "formmethod")) ?? N.attr(form, "method") ?? "";
    if (method.toLowerCase() !== "dialog") return void N.submit(form, submitter);
    for (let p = N.parent(form); p && N.type(p) === 1; p = N.parent(p)) {
      if (N.local(p) === "dialog") {
        const value = submitter && N.attr(submitter, "value");
        p.close(value === null ? undefined : value);
        return;
      }
    }
  }

  function labelControl(label) {
    const f = N.attr(label, "for");
    if (f !== null) {
      const c = N.byId(f, N.root(label));
      return c && LABELABLE.includes(N.local(c)) ? c : null;
    }
    const all = N.query(label, LABELABLE.join(","), true);
    return all[0] || null;
  }
  const LABELABLE = ["button", "input", "meter", "output", "progress", "select", "textarea"];

  // ---------------------------------------------------------- HTMLElement

  const reflect = (proto, specs) => {
    for (const spec of specs) {
      const [prop, attr = prop.toLowerCase(), kind = "string", def] = spec;
      let get, set;
      if (kind === "bool") {
        get = function () { return N.attr(this, attr) !== null; };
        set = function (v) {
          if (v) N.setAttr(this, attr, "");
          else N.removeAttr(this, attr);
        };
      } else if (kind === "url") {
        get = function () {
          const v = N.attr(this, attr);
          return v === null ? "" : N.resolve(v);
        };
        set = function (v) { N.setAttr(this, attr, String(v)); };
      } else if (kind === "int") {
        get = function () {
          const v = parseInt(N.attr(this, attr), 10);
          return isNaN(v) ? (def === undefined ? 0 : def) : v;
        };
        set = function (v) { N.setAttr(this, attr, String(v | 0)); };
      } else if (kind === "enum") {
        get = function () { return (N.attr(this, attr) || def || "").toLowerCase(); };
        set = function (v) { N.setAttr(this, attr, String(v)); };
      } else {
        get = function () { return N.attr(this, attr) ?? (def === undefined ? "" : def); };
        set = function (v) { N.setAttr(this, attr, String(v)); };
      }
      Object.defineProperty(proto, prop, { get, set, configurable: true, enumerable: true });
    }
  };

  // ---------------------------------------------------------- custom elements
  // The engine (custom.rs) knows the definitions and queues reactions as
  // the tree changes; when the DOM method that caused them ends it calls
  // `runReactions`.

  // on an element: { def, state } with state "custom" or "failed"
  const CE = Symbol("custom element");
  const REACTIONS = Symbol("reactions");
  const ceNames = new Map(), ceCtors = new Map(), ceWaiting = new Map();
  const INTERFACES = new Map();
  const isKnownTag = (tag) => {
    const proto = Object.getPrototypeOf(N.create(tag));
    return proto !== G.HTMLUnknownElement.prototype && (proto !== HTMLElement.prototype || PLAIN_TAGS.has(tag));
  };
  // elements whose interface is HTMLElement itself
  const PLAIN_TAGS = new Set(("abbr acronym address article aside b basefont bdi bdo big center cite code dd dfn dt em figcaption figure footer " +
    "header hgroup i kbd main mark nav nobr noembed noframes noscript plaintext rb rp rt rtc ruby s samp search section small strike strong sub summary sup tt u var wbr").split(" "));

  // `new HTMLElement()` and its subclasses: only for defined custom
  // elements, either a new one or the one being upgraded
  function constructHTMLElement(target) {
    const def = ceCtors.get(target);
    let C = target;
    while (C && C !== HTMLElement && !INTERFACES.has(C)) C = Object.getPrototypeOf(C);
    if (!def || target === HTMLElement || C !== (def.name === def.local ? HTMLElement : interfaceOf(def.local))) illegal();
    const p = target.prototype;
    const proto = p !== null && (typeof p === "object" || typeof p === "function") ? p : C.prototype;
    const n = def.stack.length;
    if (!n) {
      const el = N.create(def.local);
      if (def.name !== def.local) N.ceIs(el, def.name);
      Object.setPrototypeOf(el, proto);
      hidden(el, CE, { def, state: "custom" });
      N.ceMark(el, def.name);
      if (def.formAssociated) N.formAssociate(el);
      return el;
    }
    const el = def.stack[n - 1];
    if (!el) throw new TypeError("This instance is already constructed");
    Object.setPrototypeOf(el, proto);
    def.stack[n - 1] = null;
    return el;
  }
  const interfaceOf = (tag) => {
    for (const [C, tags] of INTERFACES) if (tags.includes(tag)) return C;
    return HTMLElement;
  };

  function upgradeElement(el, def) {
    if (el[CE]) return;
    const s = { def, state: "failed" };
    hidden(el, CE, s);
    const queue = el[REACTIONS] || [];
    if (def.observed.length) for (const [k, v] of N.attrs(el)) if (def.observed.includes(k)) queue.push([3, el, k, null, v]);
    if (N.connected(el)) queue.push([1, el]);
    def.stack.push(el);
    try {
      if (new def.ctor() !== el) throw new TypeError("The custom element constructor did not produce the element being upgraded.");
      s.state = "custom";
      N.ceMark(el, def.name);
      if (def.formAssociated) {
        N.formAssociate(el);
        queue.push([5, el]);
      }
    } catch (e) {
      queue.length = 0;
      reportError(e);
    } finally {
      def.stack.pop();
    }
  }

  // `createElement` of an autonomous custom element
  function createCustom(def) {
    try {
      const el = new def.ctor();
      if (!(el instanceof HTMLElement)) throw new TypeError("The result must implement HTMLElement interface");
      const bad = N.attrs(el).length ? "attributes" : N.first(el) ? "children" : N.parent(el) ? "a parent" : "";
      if (bad) throw domError("NotSupportedError", "The result must not have " + bad);
      if (N.local(el) !== def.local) throw domError("NotSupportedError", "The result must have the same localName");
      return el;
    } catch (e) {
      const el = N.create(def.local);
      Object.setPrototypeOf(el, G.HTMLUnknownElement.prototype);
      hidden(el, CE, { def, state: "failed" });
      reportError(e);
      return el;
    }
  }

  function runReactions() {
    const els = new Set();
    for (const r of N.ceTake()) {
      const el = r[1];
      if (!el[REACTIONS]) hidden(el, REACTIONS, []);
      el[REACTIONS].push(r);
      els.add(el);
    }
    for (const el of els) {
      const queue = el[REACTIONS];
      while (queue.length) {
        const [kind, , ...args] = queue.shift();
        if (kind === 0) {
          upgradeElement(el, ceNames.get(args[0]));
          continue;
        }
        const s = el[CE];
        if (!s || s.state !== "custom") continue;
        if (s.def.formAssociated && (kind === 1 || kind === 2 || kind === 5)) {
          // (after `connectedCallback`, which the standard runs first)
          if (kind === 5) syncForm(el, s);
          else queue.push([5, el]);
        }
        if (kind === 5) continue;
        const f = s.def.callbacks[CE_CALLBACKS_BY_KIND[kind]];
        if (!f) continue;
        if (kind === 3) args.push(null); // the namespace
        try {
          f.apply(el, args);
        } catch (e) {
          reportError(e);
        }
      }
    }
  }
  const CE_CALLBACKS_BY_KIND = [null, "connectedCallback", "disconnectedCallback", "attributeChangedCallback", "adoptedCallback"];
  N.ceInit(runReactions);
  // a method made of several primitives: its reactions run at its end
  const together = (f) => {
    if (!ceNames.size) return f();
    N.ceHold(1);
    try {
      return f();
    } finally {
      N.ceHold(-1);
    }
  };

  class CustomStateSet extends Set {}

  // a live `ValidityState` of each element that was asked for one
  const validities = new Map();
  const VALIDITY = ["valueMissing", "typeMismatch", "patternMismatch", "tooLong", "tooShort", "rangeUnderflow", "rangeOverflow", "stepMismatch", "badInput", "customError"];
  class ValidityState {
    constructor() { illegal(); }
    get valid() { return N.validity(this[I]) === 0; }
  }
  VALIDITY.forEach((name, bit) => {
    Object.defineProperty(ValidityState.prototype, name, {
      get() { return (N.validity(this[I]) & (1 << bit)) !== 0; },
      configurable: true, enumerable: true,
    });
  });
  const validityFor = (el) => {
    let v = validities.get(el);
    if (!v) {
      v = Object.create(ValidityState.prototype);
      hidden(v, I, el);
      validities.set(el, v);
    }
    return v;
  };

  // what elements ask for in their constructor
  class ElementInternals {
    constructor() { illegal(); }
    get shadowRoot() { return N.shadowRootOf(this[I].el); }
    get states() { return this[I].states; }
    get form() { return formOf(internalsTarget(this)); }
    get labels() { return Object.getOwnPropertyDescriptor(formProps, "labels").get.call(internalsTarget(this)); }
    get willValidate() { return N.willValidate(internalsTarget(this)); }
    get validity() { return validityFor(internalsTarget(this)); }
    get validationMessage() { return N.validationMessage(internalsTarget(this)); }
    setFormValue(value) {
      const el = internalsTarget(this);
      if (value === null || value === undefined) return N.setFormValue(el, []);
      const entries = value instanceof FormDataClass() ? [...value] : [[null, value]];
      N.setFormValue(el, entries.map(([k, v]) => [k, handOver(v)]));
    }
    setValidity(flags, message) {
      const el = internalsTarget(this);
      let bits = 0;
      VALIDITY.forEach((k, i) => { if (flags && flags[k]) bits |= 1 << i; });
      if (bits && !message) throw failOn("ElementInternals", "setValidity", "The second argument should not be empty if one or more flags in the first argument are true.");
      N.setInternalValidity(el, bits, bits ? String(message) : "");
    }
    checkValidity() { return checkOne(internalsTarget(this), false); }
    reportValidity() { return checkOne(internalsTarget(this), true); }
  }
  const FormDataClass = () => G.FormData;
  // a form value as natives take it: a string, or a file in pieces
  const handOver = (v) => (v instanceof G.Blob ? [v.name ?? "blob", v.type, v[I].bin, v.lastModified ?? Date.now()] : String(v));
  const internalsTarget = (n) => {
    const el = n[I].el;
    if (!el[CE].def.formAssociated) throw domError("NotSupportedError", "The target element is not a form-associated custom element.");
    return el;
  };
  // the callbacks of form-associated elements: a new form owner, and being
  // disabled or not
  function syncForm(el, s) {
    const run = (name, arg) => {
      const f = s.def.callbacks[name];
      if (!f) return;
      try {
        f.call(el, arg);
      } catch (e) {
        reportError(e);
      }
    };
    const form = formOf(el);
    if ((s.form || null) !== form) {
      s.form = form;
      run("formAssociatedCallback", form);
    }
    const off = N.disabled(el);
    if (!!s.disabled !== off) {
      s.disabled = off;
      run("formDisabledCallback", off);
    }
  }
  function attachInternals(el) {
    const fail = (why) => domError("NotSupportedError", "Failed to execute 'attachInternals' on 'HTMLElement': " + why);
    const s = el[CE];
    if (!s || s.def.name !== s.def.local) throw fail("Unable to attach ElementInternals to non-custom elements.");
    if (!s.def.internals) throw fail("ElementInternals is disabled by disabledFeature static field.");
    if (s.internals) throw fail("ElementInternals for the specified element was already attached.");
    s.internals = Object.create(ElementInternals.prototype);
    hidden(s.internals, I, { el, states: new CustomStateSet() });
    return s.internals;
  }

  class HTMLElement extends Element {
    constructor() { return constructHTMLElement(new.target); }
    attachInternals() { return attachInternals(this); }
    get innerText() { const t = N.innerText(this); return t === null ? N.text(this) : t; }
    set innerText(v) {
      const lines = (v === null ? "" : str(v)).split(/\r\n|\r|\n/);
      N.setText(this, "");
      if (lines.length === 1 && lines[0] === "") return;
      const f = N.createFragment();
      lines.forEach((l, i) => {
        if (i) N.insert(f, N.create("br"), null);
        if (l !== "") N.insert(f, N.createText(l), null);
      });
      N.insert(this, f, null);
    }
    get outerText() { return this.innerText; }
    get style() { return styleOf(this); }
    set style(v) { N.setAttr(this, "style", str(v)); }
    get dataset() { return datasetOf(this); }
    get tabIndex() {
      const v = parseInt(N.attr(this, "tabindex"), 10);
      return isNaN(v) ? (N.focusable(this) ? 0 : -1) : v;
    }
    set tabIndex(v) { N.setAttr(this, "tabindex", String(v | 0)); }
    get isContentEditable() { return N.editingHost(this) !== null; }
    get contentEditable() {
      const v = N.attr(this, "contenteditable");
      if (v === null) return "inherit";
      return { "": "true", true: "true", false: "false", "plaintext-only": "plaintext-only" }[v.toLowerCase()] || "inherit";
    }
    set contentEditable(v) {
      v = String(v).toLowerCase();
      if (v === "inherit") return N.removeAttr(this, "contenteditable");
      if (!["true", "false", "plaintext-only"].includes(v)) throw domError("SyntaxError", "Failed to set the 'contentEditable' property on 'HTMLElement': The value provided ('" + v + "') is not one of 'true', 'false', 'plaintext-only', or 'inherit'.");
      N.setAttr(this, "contenteditable", v);
    }
    get offsetParent() { return N.offsetParent(this); }
    get offsetTop() { return Math.round(N.offset(this)[1]); }
    get offsetLeft() { return Math.round(N.offset(this)[0]); }
    get offsetWidth() {
      const b = N.box(this);
      return b ? Math.round(b[2]) : 0;
    }
    get offsetHeight() {
      const b = N.box(this);
      return b ? Math.round(b[3]) : 0;
    }
    click() { clickElement(this, null, false); }
    focus() { focusElement(this); }
    blur() {
      if (N.active() === this) focusElement(null);
    }
    showPopover() {}
    hidePopover() {}
  }
  reflect(HTMLElement.prototype, [["inert", "inert", "bool"], ["title"], ["lang"], ["dir"], ["accessKey", "accesskey"], ["hidden", "hidden", "bool"], ["draggable", "draggable", "bool"], ["spellcheck", "spellcheck", "bool"], ["translate", "translate", "bool"], ["autofocus", "autofocus", "bool"], ["nonce"], ["popover"], ["enterKeyHint", "enterkeyhint"], ["inputMode", "inputmode"]]);
  defineHandlers(HTMLElement.prototype, EVENT_NAMES);

  // ---- SVG DOM: matrices, points, rects, lengths (work package 4)
  class SVGMatrix {
    constructor(a = 1, b = 0, c = 0, d = 1, e = 0, f = 0) { this.a = a; this.b = b; this.c = c; this.d = d; this.e = e; this.f = f; }
    multiply(m) {
      return new SVGMatrix(this.a * m.a + this.c * m.b, this.b * m.a + this.d * m.b, this.a * m.c + this.c * m.d,
        this.b * m.c + this.d * m.d, this.a * m.e + this.c * m.f + this.e, this.b * m.e + this.d * m.f + this.f);
    }
    inverse() {
      const det = this.a * this.d - this.b * this.c;
      if (!Number.isFinite(det) || Math.abs(det) < 1e-12) throw domError("InvalidStateError", "The matrix is not invertible.");
      return new SVGMatrix(this.d / det, -this.b / det, -this.c / det, this.a / det,
        (this.c * this.f - this.d * this.e) / det, (this.b * this.e - this.a * this.f) / det);
    }
    translate(x, y) { return this.multiply(new SVGMatrix(1, 0, 0, 1, x, y)); }
    scale(k) { return this.multiply(new SVGMatrix(k, 0, 0, k, 0, 0)); }
    scaleNonUniform(x, y) { return this.multiply(new SVGMatrix(x, 0, 0, y, 0, 0)); }
    rotate(deg) {
      const r = (deg * Math.PI) / 180, s = Math.sin(r), c = Math.cos(r);
      return this.multiply(new SVGMatrix(c, s, -s, c, 0, 0));
    }
    flipX() { return this.multiply(new SVGMatrix(-1, 0, 0, 1, 0, 0)); }
    flipY() { return this.multiply(new SVGMatrix(1, 0, 0, -1, 0, 0)); }
    skewX(deg) { return this.multiply(new SVGMatrix(1, 0, Math.tan((deg * Math.PI) / 180), 1, 0, 0)); }
    skewY(deg) { return this.multiply(new SVGMatrix(1, Math.tan((deg * Math.PI) / 180), 0, 1, 0, 0)); }
  }
  class SVGPoint {
    constructor(x = 0, y = 0) { this.x = x; this.y = y; }
    matrixTransform(m) { return new SVGPoint(m.a * this.x + m.c * this.y + m.e, m.b * this.x + m.d * this.y + m.f); }
  }
  class SVGRect {
    constructor(x = 0, y = 0, width = 0, height = 0) { this.x = x; this.y = y; this.width = width; this.height = height; }
  }
  const matrixOf = (v) => (v ? new SVGMatrix(v[0], v[1], v[2], v[3], v[4], v[5]) : null);
  const SVG_GEOMETRY = new Set(["path", "rect", "circle", "ellipse", "line", "polyline", "polygon"]);
  const SVG_VIEWBOX = new Set(["svg", "symbol", "marker", "pattern", "view"]);
  const SVG_TRANSFORMABLE = new Set(["svg", "g", "a", "switch", "use", "image", "foreignObject", "text", "path", "rect", "circle", "ellipse", "line", "polyline", "polygon"]);
  // a `transform` list as matrices, in order ([] when it does not parse)
  function parseTransformList(str) {
    const out = [];
    const re = /\s*,?\s*(matrix|translate|scale|rotate|skewX|skewY)\s*\(([^)]*)\)/gy;
    str = String(str || "");
    let m, end = 0;
    while ((m = re.exec(str))) {
      end = re.lastIndex;
      const a = m[2].trim().split(/[\s,]+/).filter(Boolean).map(Number);
      if (a.some((n) => !Number.isFinite(n))) return [];
      const I = new SVGMatrix();
      let t;
      switch (m[1]) {
        case "matrix": if (a.length !== 6) return []; t = new SVGMatrix(...a); break;
        case "translate": if (a.length < 1 || a.length > 2) return []; t = I.translate(a[0], a[1] || 0); break;
        case "scale": if (a.length < 1 || a.length > 2) return []; t = I.scaleNonUniform(a[0], a.length > 1 ? a[1] : a[0]); break;
        case "rotate": if (a.length !== 1 && a.length !== 3) return []; t = a.length === 3 ? I.translate(a[1], a[2]).rotate(a[0]).translate(-a[1], -a[2]) : I.rotate(a[0]); break;
        case "skewX": if (a.length !== 1) return []; t = I.skewX(a[0]); break;
        default: if (a.length !== 1) return []; t = I.skewY(a[0]);
      }
      out.push(t);
    }
    return str.slice(end).trim() ? [] : out;
  }
  // which elements have which length attributes, and the axis a percentage uses
  const SVG_LENGTHS = {
    x: ["x", ["svg", "rect", "image", "use", "foreignObject", "text", "mask", "pattern", "filter"]],
    y: ["y", ["svg", "rect", "image", "use", "foreignObject", "text", "mask", "pattern", "filter"]],
    width: ["x", ["svg", "rect", "image", "use", "foreignObject", "mask", "pattern", "filter", "symbol"]],
    height: ["y", ["svg", "rect", "image", "use", "foreignObject", "mask", "pattern", "filter", "symbol"]],
    rx: ["x", ["rect", "ellipse"]], ry: ["y", ["rect", "ellipse"]],
    cx: ["x", ["circle", "ellipse"]], cy: ["y", ["circle", "ellipse"]], r: ["d", ["circle"]],
    x1: ["x", ["line"]], y1: ["y", ["line"]], x2: ["x", ["line"]], y2: ["y", ["line"]],
  };
  const SVG_UNIT_PX = { "": 1, px: 1, pt: 4 / 3, pc: 16, mm: 96 / 25.4, cm: 96 / 2.54, in: 96, q: 96 / 101.6 };
  const SVG_UNIT_TYPE = { "": 1, "%": 2, em: 3, ex: 4, px: 5, cm: 6, mm: 7, in: 8, pt: 9, pc: 10 };
  // the size percentages resolve against: the nearest svg's viewBox, else its width and height
  function svgViewport(el) {
    for (let p = N.parent(el); p; p = N.parent(p)) {
      if (N.type(p) !== 1 || N.local(p) !== "svg") continue;
      const v = (N.attr(p, "viewBox") || "").trim().split(/[\s,]+/).map(Number);
      if (v.length === 4 && v[2] > 0 && v[3] > 0 && v.every(Number.isFinite)) return [v[2], v[3]];
      return [parseFloat(N.attr(p, "width")) || 0, parseFloat(N.attr(p, "height")) || 0];
    }
    return [0, 0];
  }
  function svgLengthValue(el, name, axis, str) {
    const m = /^\s*([+-]?(?:\d+\.?\d*|\.\d+)(?:e[+-]?\d+)?)\s*([a-z%]*)\s*$/i.exec(str || "");
    if (!m) return 0;
    const n = parseFloat(m[1]), u = m[2].toLowerCase();
    if (u === "%") {
      const [w, h] = svgViewport(el);
      return (n / 100) * (axis === "x" ? w : axis === "y" ? h : Math.hypot(w, h) / Math.SQRT2);
    }
    if (u === "em" || u === "ex") {
      let fs = 16;
      try { fs = parseFloat(window.getComputedStyle(el).fontSize) || 16; } catch (e) { /* default size */ }
      return n * fs * (u === "ex" ? 0.5 : 1);
    }
    return u in SVG_UNIT_PX ? n * SVG_UNIT_PX[u] : 0;
  }
  function animatedLength(el, name, axis) {
    const len = {
      get value() { return svgLengthValue(el, name, axis, N.attr(el, name)); },
      set value(v) { N.setAttr(el, name, String(Number(v))); },
      get valueAsString() { return N.attr(el, name) || "0"; },
      set valueAsString(v) { N.setAttr(el, name, String(v)); },
      get valueInSpecifiedUnits() { return parseFloat(N.attr(el, name)) || 0; },
      get unitType() { const m = /[a-z%]+\s*$/i.exec(N.attr(el, name) || ""); return SVG_UNIT_TYPE[m ? m[0].toLowerCase() : ""] || 0; },
    };
    return { baseVal: len, animVal: len };
  }

  class SVGElement extends Element {
    get style() { return styleOf(this); }
    get dataset() { return datasetOf(this); }
    get className() {
      const el = this;
      return { get baseVal() { return N.attr(el, "class") || ""; }, set baseVal(v) { N.setAttr(el, "class", String(v)); }, get animVal() { return N.attr(el, "class") || ""; } };
    }
    get ownerSVGElement() {
      for (let p = N.parent(this); p; p = N.parent(p)) if (N.type(p) === 1 && N.local(p) === "svg") return p;
      return null;
    }
    getBBox() {
      // user space (N.svgBBox); zeros for what draws nothing
      const b = N.svgBBox(this);
      return b ? new SVGRect(b[0], b[1], b[2], b[3]) : new SVGRect();
    }
    getCTM() { return matrixOf(N.svgCTM(this, false)); }
    getScreenCTM() { return matrixOf(N.svgCTM(this, true)); }
    createSVGPoint() { return new SVGPoint(); }
    createSVGMatrix() { return new SVGMatrix(); }
    createSVGRect() { return new SVGRect(); }
    getTotalLength() {
      if (!SVG_GEOMETRY.has(N.local(this))) throw new TypeError("getTotalLength is not a function");
      return N.svgLength(this) || 0;
    }
    getPointAtLength(d) {
      if (!SVG_GEOMETRY.has(N.local(this))) throw new TypeError("getPointAtLength is not a function");
      const p = N.svgPointAt(this, Number(d));
      return p ? new SVGPoint(p[0], p[1]) : new SVGPoint();
    }
    get transform() {
      const el = this;
      if (!SVG_TRANSFORMABLE.has(N.local(el))) return undefined;
      const list = () => parseTransformList(N.attr(el, "transform"));
      const baseVal = {
        get numberOfItems() { return list().length; },
        consolidate() {
          const l = list();
          if (!l.length) return null;
          return { type: 1, angle: 0, matrix: l.reduce((a, m) => a.multiply(m)) };
        },
      };
      return { baseVal, animVal: baseVal };
    }
    get viewBox() {
      const el = this;
      if (!SVG_VIEWBOX.has(N.local(el))) return undefined;
      const get = () => (N.attr(el, "viewBox") || "").trim().split(/[\s,]+/).map(Number);
      const baseVal = new SVGRect();
      ["x", "y", "width", "height"].forEach((k, i) => {
        Object.defineProperty(baseVal, k, {
          get() { const v = get(); return v.length === 4 && v.every(Number.isFinite) ? v[i] : 0; },
          set(x) {
            const v = get();
            const c = v.length === 4 && v.every(Number.isFinite) ? v : [0, 0, 0, 0];
            c[i] = Number(x);
            N.setAttr(el, "viewBox", c.join(" "));
          },
          enumerable: true, configurable: true,
        });
      });
      return { baseVal, animVal: baseVal };
    }
    focus() { focusElement(this); }
    blur() {
      if (N.active() === this) focusElement(null);
    }
  }
  defineHandlers(SVGElement.prototype, EVENT_NAMES);
  for (const [name, [axis, tags]] of Object.entries(SVG_LENGTHS)) {
    const set = new Set(tags);
    Object.defineProperty(SVGElement.prototype, name, {
      get() { return set.has(N.local(this)) ? animatedLength(this, name, axis) : undefined; },
      configurable: true, enumerable: true,
    });
  }

  // Frameworks ask `instanceof SVGAElement` and the like. These elements
  // share SVGElement's prototype, so the answer comes from the tag.
  const SVG_CLASSES = {};
  for (const [name, tag] of [
    ["SVGSVGElement", "svg"], ["SVGAElement", "a"], ["SVGGElement", "g"], ["SVGPathElement", "path"],
    ["SVGRectElement", "rect"], ["SVGCircleElement", "circle"], ["SVGLineElement", "line"],
    ["SVGTextElement", "text"], ["SVGUseElement", "use"], ["SVGImageElement", "image"],
  ]) {
    const C = class extends SVGElement {};
    Object.defineProperty(C, "name", { value: name, configurable: true });
    Object.defineProperty(C, Symbol.hasInstance, { value: (o) => o instanceof SVGElement && N.local(o) === tag });
    SVG_CLASSES[name] = C;
  }

  // ---------------------------------------------------------- element classes

  const TAGS = [];
  function html(name, tags, Base = HTMLElement, body) {
    const C = body ? body(Base) : class extends Base {};
    Object.defineProperty(C, "name", { value: name });
    G[name] = C;
    INTERFACES.set(C, tags);
    for (const t of tags) TAGS.push([t, C.prototype]);
    return C;
  }
  const formReflect = [["name"], ["disabled", "disabled", "bool"], ["autofocus", "autofocus", "bool"]];
  const formProps = {
    get form() { return formOf(this); },
    get labels() {
      const id = N.attr(this, "id");
      const out = [];
      for (const l of N.byTag(N.document(), "label")) if ((id && N.attr(l, "for") === id) || (N.attr(l, "for") === null && l.contains(this))) out.push(l);
      return nodeList(out);
    },
    get validity() { return validityFor(this); },
    get validationMessage() { return N.validationMessage(this); },
    get willValidate() { return N.willValidate(this); },
    checkValidity() { return checkOne(this, false); },
    reportValidity() { return checkOne(this, true); },
    setCustomValidity(message) { N.setCustomValidity(this, str(message)); },
  };
  const textProps = {
    get value() { return N.value(this); },
    set value(v) { N.setValue(this, str(v)); },
  };

  html("HTMLHtmlElement", ["html"], HTMLElement, (B) => class extends B { get version() { return ""; } });
  html("HTMLHeadElement", ["head"]);
  html("HTMLTitleElement", ["title"], HTMLElement, (B) => class extends B { get text() { return N.text(this); } set text(v) { N.setText(this, str(v)); } });
  html("HTMLBodyElement", ["body"], HTMLElement, (B) => {
    const C = class extends B {};
    defineHandlers(C.prototype, WINDOW_EVENTS);
    return C;
  });
  const Anchor = html("HTMLAnchorElement", ["a"], HTMLElement, (B) => class extends B {
    get text() { return N.text(this); }
    set text(v) { N.setText(this, str(v)); }
    get relList() { return tokenList(this, "rel"); }
    toString() { return this.href; }
  });
  html("HTMLAreaElement", ["area"], HTMLElement, (B) => class extends B { toString() { return this.href; } get relList() { return tokenList(this, "rel"); } });
  // URL parts of href (a, area)
  const URL_PARTS = ["href", "protocol", "username", "password", "host", "hostname", "port", "pathname", "search", "hash", "origin"];
  for (const C of [G.HTMLAnchorElement, G.HTMLAreaElement]) {
    reflect(C.prototype, [["href", "href", "url"], ["target"], ["rel"], ["download"], ["hreflang"], ["type"], ["referrerPolicy", "referrerpolicy"], ["ping"]]);
    URL_PARTS.forEach((part, i) => {
      if (i === 0) return;
      Object.defineProperty(C.prototype, part, {
        configurable: true,
        enumerable: true,
        get() {
          const href = N.attr(this, "href");
          const p = href === null ? null : N.urlParse(href, N.base());
          return p ? p[i] : "";
        },
        set(v) {
          const href = N.attr(this, "href");
          const u = new URL(href === null ? "" : href, N.base());
          u[part] = v;
          N.setAttr(this, "href", u.href);
        },
      });
    });
  }
  void Anchor;

  html("HTMLDivElement", ["div"], HTMLElement, (B) => class extends B {});
  reflect(G.HTMLDivElement.prototype, [["align"]]);
  html("HTMLSpanElement", ["span"]);
  html("HTMLParagraphElement", ["p"]);
  html("HTMLHeadingElement", ["h1", "h2", "h3", "h4", "h5", "h6"]);
  html("HTMLPreElement", ["pre", "listing", "xmp"]);
  html("HTMLBRElement", ["br"]);
  html("HTMLHRElement", ["hr"]);
  html("HTMLQuoteElement", ["blockquote", "q"]);
  reflect(G.HTMLQuoteElement.prototype, [["cite", "cite", "url"]]);
  html("HTMLModElement", ["ins", "del"]);
  html("HTMLUListElement", ["ul"]);
  html("HTMLOListElement", ["ol"]);
  reflect(G.HTMLOListElement.prototype, [["start", "start", "int", 1], ["reversed", "reversed", "bool"], ["type"]]);
  html("HTMLLIElement", ["li"]);
  reflect(G.HTMLLIElement.prototype, [["value", "value", "int", 0]]);
  html("HTMLDListElement", ["dl"]);
  html("HTMLPictureElement", ["picture"]);
  html("HTMLSourceElement", ["source"]);
  reflect(G.HTMLSourceElement.prototype, [["src", "src", "url"], ["srcset"], ["sizes"], ["media"], ["type"]]);
  html("HTMLTimeElement", ["time"]);
  reflect(G.HTMLTimeElement.prototype, [["dateTime", "datetime"]]);
  html("HTMLDataElement", ["data"]);
  html("HTMLMeterElement", ["meter"]);
  html("HTMLProgressElement", ["progress"], HTMLElement, (B) => class extends B {
    get value() { return parseFloat(N.attr(this, "value")) || 0; }
    set value(v) { N.setAttr(this, "value", String(+v)); }
    get max() { return parseFloat(N.attr(this, "max")) || 1; }
    set max(v) { N.setAttr(this, "max", String(+v)); }
    get position() { return this.value / this.max; }
  });
  html("HTMLMapElement", ["map"]);
  html("HTMLParamElement", ["param"]);
  html("HTMLEmbedElement", ["embed"]);
  html("HTMLObjectElement", ["object"], HTMLElement, (B) => class extends B { get contentDocument() { return null; } get contentWindow() { return null; } });
  html("HTMLSlotElement", ["slot"]);
  html("HTMLMenuElement", ["menu"]);
  html("HTMLFieldSetElement", ["fieldset"], HTMLElement, (B) => class extends B { get elements() { return htmlCollection(() => N.query(this, "button,fieldset,input,object,output,select,textarea", true)); } get type() { return "fieldset"; } });
  define(G.HTMLFieldSetElement.prototype, formProps);
  reflect(G.HTMLFieldSetElement.prototype, formReflect);
  html("HTMLLegendElement", ["legend"], HTMLElement, (B) => class extends B { get form() { const f = N.parent(this); return f ? formOf(f) : null; } });
  html("HTMLOutputElement", ["output"], HTMLElement, (B) => class extends B { get value() { return N.text(this); } set value(v) { N.setText(this, str(v)); } });
  define(G.HTMLOutputElement.prototype, formProps);
  html("HTMLDataListElement", ["datalist"], HTMLElement, (B) => class extends B { get options() { return byTag(this, "option"); } });
  html("HTMLOptGroupElement", ["optgroup"]);
  reflect(G.HTMLOptGroupElement.prototype, [["label"], ["disabled", "disabled", "bool"]]);

  html("HTMLImageElement", ["img"], HTMLElement, (B) => class extends B {
    get naturalWidth() { return N.natural(this)[0]; }
    get naturalHeight() { return N.natural(this)[1]; }
    get complete() { return N.attr(this, "src") === null || N.natural(this)[2] === 1; }
    get currentSrc() { return this.src; }
    get width() {
      const a = parseInt(N.attr(this, "width"), 10);
      if (!isNaN(a)) return a;
      const b = N.box(this);
      return b ? Math.round(b[2]) : N.natural(this)[0];
    }
    set width(v) { N.setAttr(this, "width", String(v | 0)); }
    get height() {
      const a = parseInt(N.attr(this, "height"), 10);
      if (!isNaN(a)) return a;
      const b = N.box(this);
      return b ? Math.round(b[3]) : N.natural(this)[1];
    }
    set height(v) { N.setAttr(this, "height", String(v | 0)); }
    get x() { const b = N.box(this); return b ? b[0] : 0; }
    get y() { const b = N.box(this); return b ? b[1] : 0; }
    decode() {
      return new Promise((resolve, reject) => {
        const done = () => (this.naturalWidth ? resolve() : reject(domError("EncodingError", "The source image cannot be decoded.")));
        if (this.complete) return done();
        for (const t of ["load", "error"]) this.addEventListener(t, done, { once: true });
      });
    }
  });
  reflect(G.HTMLImageElement.prototype, [["src", "src", "url"], ["alt"], ["srcset"], ["sizes"], ["crossOrigin", "crossorigin"], ["useMap", "usemap"], ["isMap", "ismap", "bool"], ["loading", "loading", "enum", "eager"], ["decoding", "decoding", "enum", "auto"], ["referrerPolicy", "referrerpolicy"], ["fetchPriority", "fetchpriority", "enum", "auto"]]);
  G.Image = function Image(w, h) {
    const img = N.create("img");
    if (w !== undefined) N.setAttr(img, "width", String(w | 0));
    if (h !== undefined) N.setAttr(img, "height", String(h | 0));
    return img;
  };
  G.Image.prototype = G.HTMLImageElement.prototype;

  html("HTMLInputElement", ["input"], HTMLElement, (B) => class extends B {
    get type() {
      const t = inputType(this);
      return ["hidden", "text", "search", "tel", "url", "email", "password", "date", "month", "week", "time", "datetime-local", "number", "range", "color", "checkbox", "radio", "file", "submit", "image", "reset", "button"].includes(t) ? t : "text";
    }
    set type(v) { N.setAttr(this, "type", String(v)); }
    get value() {
      if (isCheckable(this)) return N.attr(this, "value") ?? "on";
      if (inputType(this) === "file") return this.files.length ? "C:\\fakepath\\" + this.files[0].name : "";
      return N.value(this);
    }
    set value(v) {
      if (isCheckable(this)) N.setAttr(this, "value", str(v));
      else if (inputType(this) === "file") {
        if (str(v) !== "") throw domError("InvalidStateError", "Failed to set the 'value' property on 'HTMLInputElement': This input element accepts a filename, which may only be programmatically set to the empty string.");
        N.clearFiles(this);
      }
      else N.setValue(this, str(v));
    }
    get defaultValue() { return N.attr(this, "value") || ""; }
    set defaultValue(v) { N.setAttr(this, "value", String(v)); }
    get checked() { return N.checked(this); }
    set checked(v) { N.setChecked(this, !!v); }
    get defaultChecked() { return N.attr(this, "checked") !== null; }
    set defaultChecked(v) {
      if (v) N.setAttr(this, "checked", "");
      else N.removeAttr(this, "checked");
    }
    get indeterminate() { return !!(this[CACHE] && this[CACHE].indeterminate); }
    set indeterminate(v) {
      if (!this[CACHE]) hidden(this, CACHE, {});
      this[CACHE].indeterminate = !!v;
    }
    get valueAsNumber() { return N.valueAsNumber(this); }
    set valueAsNumber(v) {
      v = Number(v);
      const type = this.type;
      if (!NUMERIC.includes(type)) throw domError("InvalidStateError", "Failed to set the 'valueAsNumber' property on 'HTMLInputElement': This input element does not support Number values.");
      if (v === Infinity || v === -Infinity) throw new TypeError("Failed to set the 'valueAsNumber' property on 'HTMLInputElement': The value provided is infinite.");
      N.setValue(this, N.fromNumber(type, v));
    }
    get valueAsDate() {
      const type = this.type;
      if (!["date", "month", "week", "time"].includes(type)) return null;
      const v = N.valueAsNumber(this);
      if (isNaN(v)) return null;
      return new Date(type === "month" ? Date.UTC(1970, v, 1) : v);
    }
    set valueAsDate(d) {
      const type = this.type;
      if (!["date", "month", "week", "time"].includes(type)) throw domError("InvalidStateError", "Failed to set the 'valueAsDate' property on 'HTMLInputElement': This input element does not support Date values.");
      if (d !== null && d !== undefined && !(d instanceof Date)) throw new TypeError("Failed to set the 'valueAsDate' property on 'HTMLInputElement': The provided value is not a Date.");
      const t = d ? d.getTime() : NaN;
      N.setValue(this, N.fromNumber(type, type === "month" ? (d.getUTCFullYear() - 1970) * 12 + d.getUTCMonth() : t));
    }
    get files() { return inputType(this) === "file" ? asking().files(this) : null; }
    // (only the user picks files)
    set files(v) {}
    get list() {
      const id = N.attr(this, "list");
      return id ? N.byId(id, null) : null;
    }
    stepUp(n = 1) {
      const v = N.stepped(this, n | 0);
      if (v === null) throw domError("InvalidStateError", "Failed to execute 'stepUp' on 'HTMLInputElement': This form element is not steppable.");
      N.setValue(this, v);
    }
    stepDown(n = 1) { this.stepUp(-n); }
    showPicker() {
      if (!N.activated()) throw domError("NotAllowedError", "HTMLInputElement::showPicker() requires a user gesture.");
      if (PICKED.includes(inputType(this)) && !disabled(this)) N.activate(this, 0);
    }
  });
  define(G.HTMLInputElement.prototype, formProps);
  reflect(G.HTMLInputElement.prototype, [...formReflect, ["placeholder"], ["readOnly", "readonly", "bool"], ["required", "required", "bool"], ["multiple", "multiple", "bool"], ["min"], ["max"], ["step"], ["pattern"], ["size", "size", "int", 20], ["maxLength", "maxlength", "int", -1], ["minLength", "minlength", "int", -1], ["accept"], ["alt"], ["autocomplete"], ["src", "src", "url"], ["formAction", "formaction", "url"], ["formMethod", "formmethod"], ["formTarget", "formtarget"], ["formNoValidate", "formnovalidate", "bool"], ["dirName", "dirname"]]);

  const NUMERIC = ["number", "range", "date", "month", "week", "time", "datetime-local"];

  html("HTMLTextAreaElement", ["textarea"], HTMLElement, (B) => class extends B {
    get type() { return "textarea"; }
    get defaultValue() { return N.text(this); }
    set defaultValue(v) { N.setText(this, str(v)); }
    get textLength() { return N.value(this).length; }
  });
  define(G.HTMLTextAreaElement.prototype, formProps);
  define(G.HTMLTextAreaElement.prototype, textProps);
  reflect(G.HTMLTextAreaElement.prototype, [...formReflect, ["placeholder"], ["readOnly", "readonly", "bool"], ["required", "required", "bool"], ["rows", "rows", "int", 2], ["cols", "cols", "int", 20], ["wrap"], ["maxLength", "maxlength", "int", -1], ["minLength", "minlength", "int", -1], ["autocomplete"]]);

  html("HTMLButtonElement", ["button"], HTMLElement, (B) => class extends B {
    get type() {
      const t = (N.attr(this, "type") || "submit").toLowerCase();
      return ["submit", "reset", "button"].includes(t) ? t : "submit";
    }
    set type(v) { N.setAttr(this, "type", String(v)); }
  });
  define(G.HTMLButtonElement.prototype, formProps);
  reflect(G.HTMLButtonElement.prototype, [...formReflect, ["value"], ["formAction", "formaction", "url"], ["formMethod", "formmethod"], ["formTarget", "formtarget"], ["formNoValidate", "formnovalidate", "bool"], ["popoverTargetAction", "popovertargetaction"]]);

  const optionsOf = (sel) => N.byTag(sel, "option");
  html("HTMLSelectElement", ["select"], HTMLElement, (B) => class extends B {
    get type() { return N.attr(this, "multiple") !== null ? "select-multiple" : "select-one"; }
    get value() { return N.value(this); }
    set value(v) { N.setValue(this, str(v)); }
    get selectedIndex() { return N.selIndex(this); }
    set selectedIndex(i) { N.setSelIndex(this, i | 0); }
    get options() {
      const c = htmlCollection(() => optionsOf(this));
      const sel = this;
      Object.defineProperty(c, "selectedIndex", { get: () => N.selIndex(sel), set: (i) => N.setSelIndex(sel, i | 0) });
      return c;
    }
    get selectedOptions() { return htmlCollection(() => N.selectedOptions(this)); }
    showPicker() {
      if (!N.activated()) throw domError("NotAllowedError", "HTMLSelectElement::showPicker() requires a user gesture.");
      if (!disabled(this)) N.activate(this, 0);
    }
    get length() { return optionsOf(this).length; }
    set length(n) {
      const o = optionsOf(this);
      for (let i = o.length - 1; i >= n; i--) N.remove(o[i]);
    }
    item(i) { return optionsOf(this)[i >>> 0] || null; }
    namedItem(n) { return htmlCollection(optionsOf(this)).namedItem(n); }
    add(opt, before) {
      const ref = typeof before === "number" ? optionsOf(this)[before] || null : before || null;
      N.insert(ref ? N.parent(ref) : this, opt, ref);
    }
    remove(i) {
      if (arguments.length === 0) {
        if (N.parent(this)) N.remove(this);
        return;
      }
      const o = optionsOf(this)[i | 0];
      if (o) N.remove(o);
    }
  });
  define(G.HTMLSelectElement.prototype, formProps);
  reflect(G.HTMLSelectElement.prototype, [...formReflect, ["multiple", "multiple", "bool"], ["required", "required", "bool"], ["size", "size", "int", 0], ["autocomplete"]]);

  const selectOf = (opt) => {
    for (let p = N.parent(opt); p; p = N.parent(p)) if (N.type(p) === 1 && N.local(p) === "select") return p;
    return null;
  };
  html("HTMLOptionElement", ["option"], HTMLElement, (B) => class extends B {
    get value() { return N.value(this); }
    set value(v) { N.setAttr(this, "value", String(v)); }
    get text() { return N.text(this).replace(/[ \t\n\f\r]+/g, " ").trim(); }
    set text(v) { N.setText(this, str(v)); }
    get label() { return N.attr(this, "label") ?? this.text; }
    set label(v) { N.setAttr(this, "label", String(v)); }
    get index() {
      const s = selectOf(this);
      return s ? optionsOf(s).indexOf(this) : 0;
    }
    get selected() { return N.optionSelected(this); }
    set selected(v) { N.setOptionSelected(this, !!v); }
    get defaultSelected() { return N.attr(this, "selected") !== null; }
    set defaultSelected(v) {
      if (v) N.setAttr(this, "selected", "");
      else N.removeAttr(this, "selected");
    }
    get form() {
      const s = selectOf(this);
      return s ? formOf(s) : null;
    }
  });
  reflect(G.HTMLOptionElement.prototype, [["disabled", "disabled", "bool"]]);
  G.Option = function Option(text, value, defaultSelected, selected) {
    const o = N.create("option");
    if (text !== undefined) N.setText(o, str(text));
    if (value !== undefined) N.setAttr(o, "value", String(value));
    if (defaultSelected) N.setAttr(o, "selected", "");
    if (selected) hidden(o, CACHE, Object.assign(o[CACHE] || {}, { selected: true }));
    return o;
  };
  G.Option.prototype = G.HTMLOptionElement.prototype;

  const controlsOf = (form) => N.controls(form);
  // the control with that id or name, or a list of several
  const controlNamed = (form, name) => {
    const m = N.controls(form, name);
    return m.length > 1 ? radioList(m) : m[0] || null;
  };
  const formElements = (form) => {
    const l = namedCollection(() => controlsOf(form), true);
    hidden(l, "namedItem", (n) => controlNamed(form, String(n)));
    return l;
  };
  html("HTMLFormElement", ["form"], HTMLElement, (B) => class extends B {
    get elements() { return formElements(this); }
    get length() { return controlsOf(this).length; }
    get action() {
      const a = N.attr(this, "action");
      return a ? N.resolve(a) : N.url();
    }
    set action(v) { N.setAttr(this, "action", String(v)); }
    get method() {
      const m = (N.attr(this, "method") || "get").toLowerCase();
      return m === "post" || m === "dialog" ? m : "get";
    }
    set method(v) { N.setAttr(this, "method", String(v)); }
    get enctype() { return (N.attr(this, "enctype") || "application/x-www-form-urlencoded").toLowerCase(); }
    set enctype(v) { N.setAttr(this, "enctype", String(v)); }
    get encoding() { return this.enctype; }
    get relList() { return tokenList(this, "rel"); }
    submit() { submitNow(this, null); }
    requestSubmit(submitter) {
      const what = "Failed to execute 'requestSubmit' on 'HTMLFormElement': ";
      if (submitter !== undefined && submitter !== null) {
        const tag = N.local(submitter);
        const type = tag === "button" ? (N.attr(submitter, "type") || "submit").toLowerCase() : tag === "input" ? inputType(submitter) : "";
        if (!(type === "submit" || type === "image" || (tag === "button" && type !== "reset" && type !== "button"))) throw new TypeError(what + "The specified element is not a submit button.");
        if (formOf(submitter) !== this) throw domError("NotFoundError", what + "The specified element is not owned by this form element.");
      }
      requestSubmit(this, submitter || null);
    }
    reset() {
      if (!fire(this, new Event("reset", { bubbles: true, cancelable: true }))) return;
      N.reset(this);
      for (const el of N.controls(this)) {
        const s = el[CE];
        const f = s && s.state === "custom" && s.def.formAssociated && s.def.callbacks.formResetCallback;
        if (f) {
          try {
            f.call(el);
          } catch (e) {
            reportError(e);
          }
        }
      }
    }
    checkValidity() { return checkAll(N.invalidControls(this), false); }
    reportValidity() { return checkAll(N.invalidControls(this), true); }
    item(i) { return controlsOf(this)[i >>> 0] || null; }
    namedItem(n) { return controlNamed(this, String(n)); }
  });
  // named properties of a form: indexed controls, then ids and names
  // (they shadow the prototype, e.g. `<input name=action>`)
  N.namedGetter((form, key) => {
    if (typeof key !== "string") return undefined;
    if (/^\d+$/.test(key)) return controlsOf(form)[+key];
    return controlNamed(form, key) || undefined;
  });
  reflect(G.HTMLFormElement.prototype, [["name"], ["target"], ["acceptCharset", "accept-charset"], ["autocomplete"], ["noValidate", "novalidate", "bool"], ["rel"]]);

  html("HTMLLabelElement", ["label"], HTMLElement, (B) => class extends B {
    get htmlFor() { return N.attr(this, "for") || ""; }
    set htmlFor(v) { N.setAttr(this, "for", String(v)); }
    get control() { return labelControl(this); }
    get form() {
      const c = labelControl(this);
      return c ? formOf(c) : null;
    }
  });

  html("HTMLScriptElement", ["script"], HTMLElement, (B) => class extends B {
    get text() { return N.text(this); }
    set text(v) { N.setText(this, str(v)); }
    get async() { return N.attr(this, "async") !== null || !(this[CACHE] && this[CACHE].parserInserted); }
    set async(v) {
      if (v) N.setAttr(this, "async", "");
      else N.removeAttr(this, "async");
    }
    static supports(t) { return t === "classic"; }
  });
  reflect(G.HTMLScriptElement.prototype, [["src", "src", "url"], ["type"], ["charset"], ["defer", "defer", "bool"], ["crossOrigin", "crossorigin"], ["integrity"], ["noModule", "nomodule", "bool"], ["referrerPolicy", "referrerpolicy"], ["event"], ["htmlFor", "for"]]);

  html("HTMLLinkElement", ["link"], HTMLElement, (B) => class extends B {
    get relList() { return tokenList(this, "rel"); }
    get sheet() { return null; }
  });
  reflect(G.HTMLLinkElement.prototype, [["href", "href", "url"], ["rel"], ["media"], ["type"], ["as"], ["crossOrigin", "crossorigin"], ["hreflang"], ["integrity"], ["sizes"], ["disabled", "disabled", "bool"], ["referrerPolicy", "referrerpolicy"], ["imageSrcset", "imagesrcset"], ["imageSizes", "imagesizes"], ["fetchPriority", "fetchpriority"]]);

  // CSSOM for <style>: rules inserted with insertRule are appended to the
  // element's text, which the cascade reads
  // `el`: a <style> sheet writes its rules back; `adopters`: a constructed
  // one tells the roots that adopted it (shadow.js)
  const sheetChanged = (st) => {
    if (st.el) N.setText(st.el, st.base + "\n" + st.rules.join("\n"));
    if (st.adopters) for (const tell of st.adopters.values()) tell();
  };
  // `list`, once a script has asked for cssRules, is kept up to date rather
  // than made again: scripts read its length before every insertRule
  const cssRule = (cssText) => ({ cssText, type: 1 });
  class CSSStyleSheet {
    constructor() {
      hidden(this, I, { el: null, rules: [] });
    }
    get cssRules() { return this[I].list || (this[I].list = this[I].rules.map(cssRule)); }
    get rules() { return this.cssRules; }
    get ownerNode() { return this[I].el; }
    get disabled() { return false; }
    get href() { return null; }
    get media() { return { mediaText: "", length: 0 }; }
    insertRule(rule, index) {
      const st = this[I];
      index = index === undefined ? 0 : index >>> 0;
      const at = Math.min(index, st.rules.length);
      st.rules.splice(at, 0, String(rule));
      if (st.list) st.list.splice(at, 0, cssRule(st.rules[at]));
      sheetChanged(st);
      return index;
    }
    deleteRule(index) {
      const st = this[I];
      st.rules.splice(index >>> 0, 1);
      if (st.list) st.list.splice(index >>> 0, 1);
      sheetChanged(st);
    }
    addRule(sel, style, index) { return this.insertRule(sel + "{" + style + "}", index === undefined ? this[I].rules.length : index); }
    replaceSync(text) {
      this[I].rules = [String(text)];
      this[I].list = null;
      sheetChanged(this[I]);
    }
    replace(text) {
      this.replaceSync(text);
      return Promise.resolve(this);
    }
  }
  html("HTMLStyleElement", ["style"], HTMLElement, (B) => class extends B {
    get sheet() {
      let cache = this[CACHE];
      if (!cache) hidden(this, CACHE, (cache = {}));
      if (!cache.sheet) {
        const s = new CSSStyleSheet();
        Object.assign(s[I], { el: this, base: N.text(this) });
        cache.sheet = s;
      }
      return cache.sheet;
    }
  });
  reflect(G.HTMLStyleElement.prototype, [["media"], ["type"], ["disabled", "disabled", "bool"]]);

  html("HTMLMetaElement", ["meta"]);
  reflect(G.HTMLMetaElement.prototype, [["name"], ["content"], ["httpEquiv", "http-equiv"], ["charset"], ["media"]]);
  html("HTMLBaseElement", ["base"]);
  reflect(G.HTMLBaseElement.prototype, [["href", "href", "url"], ["target"]]);
  html("HTMLIFrameElement", ["iframe"], HTMLElement, (B) => class extends B {
    get contentWindow() { return frames.windowOf(N.frameWindow(this)); }
    get contentDocument() { return frames.contentDocument(N.frameWindow(this)); }
    get sandbox() { return tokenList(this, "sandbox"); }
    set sandbox(v) { this.setAttribute("sandbox", v); }
  });
  reflect(G.HTMLIFrameElement.prototype, [["src", "src", "url"], ["srcdoc"], ["name"], ["width"], ["height"], ["allow"], ["loading"], ["referrerPolicy", "referrerpolicy"], ["allowFullscreen", "allowfullscreen", "bool"]]);
  html("HTMLCanvasElement", ["canvas"]);
  // <video> and <audio>, in media.js
  let mediaSource, mediaSourceApi = null;
  const media = installMedia(N, G, { I, hidden, domError, illegal, fire, Event, EventTarget, defineHandlers, html, reflect, HTMLElement, source: () => mediaSource(), fetchFor: (d, done) => net.fetchFor(d, done), MutationObserver: () => MutationObserver });
  for (const [k, v] of Object.entries(media.classes)) Object.defineProperty(G, k, { value: v, writable: true, configurable: true });
  html("HTMLDetailsElement", ["details"]);
  reflect(G.HTMLDetailsElement.prototype, [["open", "open", "bool"], ["name"]]);
  html("HTMLDialogElement", ["dialog"], HTMLElement, (B) => class extends B {
    show() { N.setAttr(this, "open", ""); }
    showModal() { N.setAttr(this, "open", ""); }
    close(rv) {
      if (N.attr(this, "open") === null) return;
      if (rv !== undefined) this.returnValue = String(rv);
      N.removeAttr(this, "open");
      fire(this, new Event("close"));
    }
  });
  reflect(G.HTMLDialogElement.prototype, [["open", "open", "bool"]]);
  html("HTMLTemplateElement", ["template"], HTMLElement, (B) => class extends B {
    get content() { return N.templateContent(this); }
  });
  const Table = html("HTMLTableElement", ["table"], HTMLElement, (B) => class extends B {
    get rows() { return htmlCollection(() => N.query(this, "tr", true).filter((r) => tableOf(r) === this)); }
    get tBodies() { return htmlCollection(() => N.kids(this, true).filter((e) => N.local(e) === "tbody")); }
    get tHead() { return N.kids(this, true).find((e) => N.local(e) === "thead") || null; }
    get tFoot() { return N.kids(this, true).find((e) => N.local(e) === "tfoot") || null; }
    get caption() { return N.kids(this, true).find((e) => N.local(e) === "caption") || null; }
    insertRow(i = -1) {
      const rows = this.rows;
      const tr = N.create("tr");
      if (i === -1 || i === rows.length) {
        const parent = rows.length ? N.parent(rows[rows.length - 1]) : this.tBodies[0] || N.insert(this, N.create("tbody"), null);
        N.insert(parent, tr, null);
      } else {
        const ref = rows[i];
        if (!ref) throw domError("IndexSizeError", "The index provided (" + i + ") is greater than the number of rows in the table (" + rows.length + ").");
        N.insert(N.parent(ref), tr, ref);
      }
      return tr;
    }
    deleteRow(i) {
      const rows = this.rows;
      const r = rows[i === -1 ? rows.length - 1 : i];
      if (r) N.remove(r);
    }
    createTBody() { return N.insert(this, N.create("tbody"), null); }
    createTHead() { return this.tHead || N.insert(this, N.create("thead"), N.first(this)); }
    createTFoot() { return this.tFoot || N.insert(this, N.create("tfoot"), null); }
    createCaption() { return this.caption || N.insert(this, N.create("caption"), N.first(this)); }
  });
  const tableOf = (n) => {
    for (let p = N.parent(n); p; p = N.parent(p)) if (N.type(p) === 1 && N.local(p) === "table") return p;
    return null;
  };
  void Table;
  html("HTMLTableSectionElement", ["thead", "tbody", "tfoot"], HTMLElement, (B) => class extends B {
    get rows() { return htmlCollection(() => N.kids(this, true).filter((e) => N.local(e) === "tr")); }
    insertRow(i = -1) {
      const rows = this.rows;
      const tr = N.create("tr");
      N.insert(this, tr, i === -1 ? null : rows[i] || null);
      return tr;
    }
    deleteRow(i) {
      const r = this.rows[i === -1 ? this.rows.length - 1 : i];
      if (r) N.remove(r);
    }
  });
  html("HTMLTableRowElement", ["tr"], HTMLElement, (B) => class extends B {
    get cells() { return htmlCollection(() => N.kids(this, true).filter((e) => N.local(e) === "td" || N.local(e) === "th")); }
    get rowIndex() {
      const t = tableOf(this);
      return t ? Array.prototype.indexOf.call(t.rows, this) : -1;
    }
    get sectionRowIndex() {
      const p = N.parent(this);
      return p ? N.kids(p, true).filter((e) => N.local(e) === "tr").indexOf(this) : -1;
    }
    insertCell(i = -1) {
      const td = N.create("td");
      const cells = this.cells;
      N.insert(this, td, i === -1 ? null : cells[i] || null);
      return td;
    }
    deleteCell(i) {
      const c = this.cells[i === -1 ? this.cells.length - 1 : i];
      if (c) N.remove(c);
    }
  });
  html("HTMLTableCellElement", ["td", "th"], HTMLElement, (B) => class extends B {
    get cellIndex() {
      const p = N.parent(this);
      return p ? N.kids(p, true).filter((e) => N.local(e) === "td" || N.local(e) === "th").indexOf(this) : -1;
    }
  });
  reflect(G.HTMLTableCellElement.prototype, [["colSpan", "colspan", "int", 1], ["rowSpan", "rowspan", "int", 1], ["headers"], ["scope"], ["abbr"]]);
  html("HTMLTableCaptionElement", ["caption"]);
  html("HTMLTableColElement", ["col", "colgroup"]);
  reflect(G.HTMLTableColElement.prototype, [["span", "span", "int", 1]]);
  html("HTMLUnknownElement", ["applet", "bgsound", "blink", "isindex", "keygen", "multicol", "nextid", "spacer"]);

  // ---------------------------------------------------------- character data, fragments

  // Offsets and counts are WebIDL unsigned longs (undefined and NaN are 0,
  // -1 is 2^32 - 1): an offset past the end is an IndexSizeError, and a
  // count past the end stops there (DOM "replace data", "substring data").
  const dataOffset = (t, o) => {
    o >>>= 0;
    if (o > t.length) throw domError("IndexSizeError", "The offset " + o + " is larger than the node's length (" + t.length + ").");
    return o;
  };
  const replaceCharData = (node, o, c, s) => N.replaceData(node, dataOffset(N.text(node), o), c >>> 0, s);

  class CharacterData extends Node {
    get data() { return N.text(this); }
    set data(v) { N.setText(this, v === null ? "" : String(v)); }
    get length() { return N.text(this).length; }
    substringData(o, c) {
      need(arguments, 2, "substringData", "CharacterData");
      const t = N.text(this);
      o = dataOffset(t, o);
      return t.slice(o, o + Math.min(c >>> 0, t.length - o));
    }
    appendData(s) {
      need(arguments, 1, "appendData", "CharacterData");
      N.replaceData(this, N.length(this), 0, String(s));
    }
    insertData(o, s) {
      need(arguments, 2, "insertData", "CharacterData");
      replaceCharData(this, o, 0, String(s));
    }
    deleteData(o, c) {
      need(arguments, 2, "deleteData", "CharacterData");
      replaceCharData(this, o, c, "");
    }
    replaceData(o, c, s) {
      need(arguments, 3, "replaceData", "CharacterData");
      replaceCharData(this, o, c, String(s));
    }
  }
  define(CharacterData.prototype, childNodeMixin);

  class Text extends CharacterData {
    constructor(data) {
      return N.createText(data === undefined ? "" : String(data));
    }
    get wholeText() {
      let t = N.text(this);
      for (let p = N.prev(this); p && N.type(p) === 3; p = N.prev(p)) t = N.text(p) + t;
      for (let n = N.next(this); n && N.type(n) === 3; n = N.next(n)) t += N.text(n);
      return t;
    }
    splitText(off) {
      return N.splitText(this, dataOffset(N.text(this), off));
    }
  }
  class CDATASection extends Text {}
  class ProcessingInstruction extends CharacterData {
    constructor() { super(); illegal(); }
    get target() { return N.name(this); }
    get sheet() { return null; }
  }
  class Comment extends CharacterData {
    constructor(data) {
      return N.createComment(data === undefined ? "" : String(data));
    }
  }
  class DocumentFragment extends Node {
    constructor() {
      return N.createFragment();
    }
    getElementById(id) { return N.byId(String(id), this); }
  }
  define(DocumentFragment.prototype, parentNodeMixin);
  class ShadowRoot extends DocumentFragment {
    constructor() { illegal(); }
  }
  class DocumentType extends Node {
    get name() { return N.name(this); }
    get publicId() { return N.doctypeIds(this)[0]; }
    get systemId() { return N.doctypeIds(this)[1]; }
  }
  define(DocumentType.prototype, childNodeMixin);

  // ---------------------------------------------------------- Document

  // a document that a script made; `BLANK`: not from the page's address
  const BLANK = Symbol("about:blank");
  const newDocument = (kind) => {
    const d = N.createDocument(kind);
    hidden(d, BLANK, true);
    return d;
  };
  const IMPL = Symbol("implementation");
  const NAME = /^[:A-Z_a-z\u00c0-\u00d6\u00d8-\u00f6\u00f8-\u02ff\u0370-\u037d\u037f-\u1fff\u200c\u200d\u2070-\u218f\u2c00-\u2fef\u3001-\udbff\udc00-\udfff\uf900-\ufdcf\ufdf0-\ufffd][-.0-9:A-Z_a-z\u00b7\u00c0-\u00d6\u00d8-\u00f6\u00f8-\u037d\u037f-\u1fff\u200c\u200d\u203f\u2040\u2070-\u218f\u2c00-\u2fef\u3001-\udbff\udc00-\udfff\uf900-\ufdcf\ufdf0-\ufffd]*$/;

  class Document extends Node {
    constructor() {
      const d = newDocument("application/xml");
      Object.setPrototypeOf(d, new.target.prototype);
      return d;
    }
    get documentElement() { return N.kid(this); }
    get head() { return N.kid(this.documentElement, "head"); }
    get body() {
      const h = this.documentElement;
      return N.kid(h, "body") || N.kid(h, "frameset");
    }
    set body(v) {
      const h = this.documentElement;
      if (!h) return;
      const old = this.body;
      if (old) N.insert(h, v, old, true);
      else N.insert(h, v, null);
    }
    get title() {
      if (this === N.document()) return N.title();
      const t = N.query(this, "title", true).find((e) => N.ns(e) === XHTML);
      return t ? N.text(t).trim().replace(/\s+/g, " ") : "";
    }
    set title(v) {
      if (this === N.document()) return N.setTitle(str(v));
      let t = N.query(this, "title", true).find((e) => N.ns(e) === XHTML);
      if (!t && this.head) t = N.insert(this.head, own(this, N.create("title")), null);
      if (t) N.setText(t, str(v));
    }
    get URL() { return this[BLANK] ? "about:blank" : N.url(); }
    get documentURI() { return this.URL; }
    get baseURI() { return N.base(); }
    get location() { return this === N.document() ? location : null; }
    set location(v) { if (this === N.document()) location.href = v; }
    get domain() { return location.hostname; }
    set domain(v) {}
    get referrer() { return N.referrer(); }
    get cookie() { return N.cookie(); }
    set cookie(v) { N.setCookie(str(v)); }
    get readyState() { return N.readyState(); }
    get characterSet() { return "UTF-8"; }
    get charset() { return "UTF-8"; }
    get inputEncoding() { return "UTF-8"; }
    get contentType() { return N.kind(this); }
    get compatMode() { return "CSS1Compat"; }
    get dir() { return this.documentElement ? N.attr(this.documentElement, "dir") || "" : ""; }
    get doctype() { return N.kids(this, false).find((n) => N.type(n) === 10) || null; }
    get activeElement() {
      const a = N.active();
      return a ? N.retarget(a, this) : this.body;
    }
    get defaultView() { return this === N.document() ? G : null; }
    get visibilityState() { return "visible"; }
    get hidden() { return false; }
    get fullscreenElement() { return null; }
    get fullscreenEnabled() { return false; }
    get pointerLockElement() { return null; }
    get scrollingElement() { return this.documentElement; }
    get currentScript() { return N.currentScript(); }
    get forms() { return namedCollection(() => N.byTag(this, "form"), false); }
    get images() { return byTag(this, "img"); }
    get links() { return htmlCollection(() => N.query(this, "a[href],area[href]", true)); }
    get anchors() { return htmlCollection(() => N.query(this, "a[name]", true)); }
    get scripts() { return byTag(this, "script"); }
    get embeds() { return byTag(this, "embed"); }
    get plugins() { return byTag(this, "embed"); }
    get styleSheets() { return []; }
    get fonts() { return fontSet; }
    get timeline() { return { currentTime: N.now() }; }
    getAnimations() { return animationApi ? animationApi.animationsOf(this.documentElement, true) : []; }
    get lastModified() { return new Date().toLocaleString(); }
    get implementation() { return once(this, IMPL, () => Object.create(DOMImplementation.prototype)); }
    hasFocus() { return N.hasFocus(); }
    createElement(t, opts) {
      t = String(t);
      const is = opts != null && typeof opts === "object" && opts.is !== undefined ? String(opts.is) : null;
      if (!inHTML(this)) return own(this, N.create(t, N.kind(this) === "application/xhtml+xml"));
      const local = t.toLowerCase();
      const def = ceNames.size && this === N.document() ? ceNames.get(is === null || local.includes("-") ? local : is) : undefined;
      if (def && def.local === local && def.name === local) return createCustom(def);
      const el = N.create(t);
      if (is !== null) N.ceIs(el, is);
      if (def && def.local === local) upgradeElement(el, def);
      return own(this, el);
    }
    createElementNS(ns, q, opts) {
      q = String(q);
      if (ns === XHTML && (ceNames.has(q) || opts != null)) return this.createElement(q, opts);
      return own(this, N.createNS(...splitName(ns, q, 1)));
    }
    createTextNode(t) { return own(this, N.createText(String(t))); }
    createComment(t) { return own(this, N.createComment(String(t))); }
    createCDATASection(t) {
      if (inHTML(this)) throw domError("NotSupportedError", "This operation is not supported for HTML documents.");
      if (String(t).includes("]]>")) throw domError("InvalidCharacterError", "String cannot contain ']]>' since that is the end delimiter of a CData section.");
      return this.createTextNode(t);
    }
    createProcessingInstruction(target, data) {
      target = String(target);
      data = String(data);
      if (!NAME.test(target)) throw badName(target);
      if (data.includes("?>")) throw domError("InvalidCharacterError", "The data provided ('" + data + "') contains '?>'.");
      return own(this, N.createPi(target, data));
    }
    createDocumentFragment() { return own(this, N.createFragment()); }
    createAttribute(n) {
      n = String(n);
      if (!N.validName(n, 2)) throw badName(n);
      return makeAttr(null, inHTML(this) ? n.toLowerCase() : n, "", null, this);
    }
    createAttributeNS(ns, n) {
      const [uri] = splitName(ns, String(n), 2);
      return makeAttr(null, String(n), "", uri, this);
    }
    createEvent(kind) {
      const C = {
        beforeunloadevent: BeforeUnloadEvent, compositionevent: CompositionEvent, customevent: CustomEvent, dragevent: DragEvent, event: Event, events: Event,
        focusevent: FocusEvent, hashchangeevent: HashChangeEvent, htmlevents: Event, keyboardevent: KeyboardEvent, messageevent: MessageEvent,
        mouseevent: MouseEvent, mouseevents: MouseEvent, storageevent: StorageEvent, svgevents: Event, uievent: UIEvent, uievents: UIEvent,
      }[String(kind).toLowerCase()];
      if (!C) throw domError("NotSupportedError", "The provided event type ('" + kind + "') is invalid.");
      const e = C === BeforeUnloadEvent ? Object.create(C.prototype) : new C("");
      if (C === BeforeUnloadEvent) hidden(e, I, eventState("", null));
      e[I].ready = false;
      return e;
    }
    createTreeWalker(root, what, filter) { return new TreeWalker(root, what, filter); }
    createNodeIterator(root, what, filter) { return new NodeIterator(root, what, filter); }
    getElementById(id) { return N.byId(String(id), this); }
    getElementsByName(n) { n = String(n); return nodeList(() => N.byName(n)); }
    elementFromPoint(x, y) {
      const n = N.hit(+x, +y);
      return n && N.retarget(n, this);
    }
    elementsFromPoint(x, y) {
      const out = [];
      for (let n = N.hit(+x, +y); n && N.type(n) === 1; n = N.flatParent(n)) {
        const seen = N.retarget(n, this);
        if (!out.includes(seen)) out.push(seen);
      }
      return out;
    }
    write(...s) { N.write(s.join("")); }
    writeln(...s) { N.write(s.join("") + "\n"); }
    open() { return this; }
    close() {}
    adoptNode(n) {
      if (n instanceof Attr) {
        if (attrOwner(n)) n.ownerElement.removeAttributeNode(n);
        n[I].doc = this;
        return n;
      }
      if (N.type(n) === 9) throw domError("NotSupportedError", "The node provided is of type '#document', which may not be adopted.");
      if (n instanceof ShadowRoot) throw domError("HierarchyRequestError", "The node provided is a shadow root, which may not be adopted.");
      if (N.parent(n)) N.remove(n);
      return N.own(n, this);
    }
    importNode(n, deep) {
      if (n instanceof Attr) return makeAttr(null, n.name, n.value, n[I].ns, this);
      if (N.type(n) === 9 || n instanceof ShadowRoot) throw domError("NotSupportedError", "The node provided is a document or a shadow root, which may not be imported.");
      return own(this, N.clone(n, !!deep, this === N.document()));
    }
    exitFullscreen() { return Promise.resolve(); }
    exitPointerLock() {}
    startViewTransition(cb) {
      const done = Promise.resolve().then(() => cb && cb());
      return { finished: done, ready: done, updateCallbackDone: done, skipTransition() {} };
    }
  }
  define(Document.prototype, parentNodeMixin);
  Object.defineProperty(Document.prototype, Symbol.unscopables, unscopable(["append", "prepend", "replaceChildren"]));
  defineHandlers(Document.prototype, [...EVENT_NAMES, "readystatechange", "visibilitychange", "fullscreenchange", "pointerlockchange"]);
  class HTMLDocument extends Document {
    constructor() { illegal(); }
  }
  class XMLDocument extends Document {
    constructor() { illegal(); }
  }

  // detached documents live in the same node arena but are never rendered
  class DOMImplementation {
    constructor() { illegal(); }
    hasFeature() { return true; }
    createHTMLDocument(title) {
      const d = newDocument("text/html");
      N.insert(d, N.createDoctype("html", "", ""), null);
      const html = N.create("html"), head = N.create("head"), body = N.create("body");
      N.insert(d, html, null);
      N.insert(html, head, null);
      if (title !== undefined) {
        const t = N.create("title");
        N.setText(t, String(title));
        N.insert(head, t, null);
      }
      N.insert(html, body, null);
      return d;
    }
    createDocument(ns, qname, doctype) {
      need(arguments, 2, "createDocument", "DOMImplementation");
      if (doctype != null && !(doctype instanceof DocumentType)) throw new TypeError("Failed to execute 'createDocument' on 'DOMImplementation': parameter 3 is not of type 'DocumentType'.");
      const name = qname === null ? "" : String(qname);
      const root = name && N.createNS(...splitName(ns, name, 1));
      ns = str(ns);
      const d = newDocument(ns === XHTML ? "application/xhtml+xml" : ns === "http://www.w3.org/2000/svg" ? "image/svg+xml" : "application/xml");
      if (doctype) N.insert(d, doctype, null);
      if (root) N.insert(d, root, null);
      return d;
    }
    createDocumentType(name, publicId, systemId) {
      need(arguments, 3, "createDocumentType", "DOMImplementation");
      name = String(name);
      if (name && !N.validName(name, 3)) throw badName(name);
      return N.createDoctype(name, String(publicId), String(systemId));
    }
  }
  class DOMParser {
    parseFromString(text, type) {
      type = String(type);
      if (!["text/html", "text/xml", "application/xml", "application/xhtml+xml", "image/svg+xml"].includes(type)) {
        throw new TypeError("Failed to execute 'parseFromString' on 'DOMParser': The provided value '" + type + "' is not a valid enum value of type DOMParserSupportedType.");
      }
      return N.parseDocument(String(text), type);
    }
  }
  class XMLSerializer {
    serializeToString(n) {
      if (!isNode(n)) throw new TypeError("Failed to execute 'serializeToString' on 'XMLSerializer': parameter 1 is not of type 'Node'.");
      return n instanceof Attr ? "" : N.xml(n);
    }
  }

  const fontSet = Object.assign(new EventTarget(), {
    status: "loaded",
    size: 0,
    check: () => true,
    load: () => Promise.resolve([]),
    forEach() {},
    add() {},
    delete() {},
    has: () => false,
  });
  // `ready` settles once the page is laid out and the fonts its text needs
  // are here (or failed). After changes that may need others it is a new one.
  let fontsReady = Promise.resolve(fontSet);
  let settleFonts = null;
  Object.defineProperty(fontSet, "ready", {
    get() {
      if (!settleFonts && N.awaitFonts()) fontsReady = new Promise((r) => { settleFonts = r; });
      return fontsReady;
    },
    enumerable: true,
    configurable: true,
  });

  // ---------------------------------------------------------- traversal

  // what `whatToShow` and the filter say of `n`: 1 take it, 2 leave it out
  // with all that is in it, 3 only itself
  function acceptNode(w, n) {
    const s = w[I];
    if (s.active) throw domError("InvalidStateError", "The filter is already running.");
    if (!(s.what & (1 << (N.type(n) - 1)))) return 3;
    return s.filter ? askFilter(s, n) : 1;
  }
  function askFilter(s, n) {
    const f = s.filter;
    s.active = true;
    try {
      return (typeof f === "function" ? f(n) : f.acceptNode(n)) & 0xffff;
    } finally {
      s.active = false;
    }
  }
  const walkState = (what, root, show, filter) => {
    if (!isNode(root)) throw new TypeError("Failed to execute '" + what + "': parameter 1 is not of type 'Node'.");
    if (filter != null && typeof filter !== "object" && typeof filter !== "function") throw new TypeError("Failed to execute '" + what + "': parameter 3 is not of type 'NodeFilter'.");
    return { root, what: show === undefined ? 0xffffffff : show >>> 0, filter: filter || null, active: false };
  };
  // the first child (or last, with `last` and `prev`) to take, looking into
  // those left out by themselves
  function walkChild(w, first, next) {
    const s = w[I];
    for (let n = first(s.cur); n; ) {
      const r = acceptNode(w, n);
      if (r === 1) return (s.cur = n);
      const c = r === 3 ? first(n) : null;
      if (c) {
        n = c;
        continue;
      }
      for (;;) {
        const b = next(n);
        if (b) {
          n = b;
          break;
        }
        n = N.parent(n);
        if (!n || n === s.root || n === s.cur) return null;
      }
    }
    return null;
  }
  function walkSibling(w, first, next) {
    const s = w[I];
    let n = s.cur;
    if (n === s.root) return null;
    for (;;) {
      for (let b = next(n); b; ) {
        n = b;
        const r = acceptNode(w, n);
        if (r === 1) return (s.cur = n);
        b = r === 2 ? null : first(n);
        if (!b) b = next(n);
      }
      n = N.parent(n);
      if (!n || n === s.root || acceptNode(w, n) === 1) return null;
    }
  }
  class TreeWalker {
    constructor(root, what, filter) {
      const s = walkState("createTreeWalker", root, what, filter);
      s.cur = root;
      hidden(this, I, s);
    }
    get root() { return this[I].root; }
    get whatToShow() { return this[I].what; }
    get filter() { return this[I].filter; }
    get currentNode() { return this[I].cur; }
    set currentNode(n) {
      if (!isNode(n)) throw new TypeError("Failed to set the 'currentNode' property on 'TreeWalker': The provided value is not of type 'Node'.");
      this[I].cur = n;
    }
    nextNode() {
      const s = this[I];
      let n = s.cur, r = 1;
      for (;;) {
        for (let c; r !== 2 && (c = N.first(n)); ) {
          n = c;
          r = acceptNode(this, n);
          if (r === 1) return (s.cur = n);
        }
        let b = null;
        for (let t = n; t && !b; t = N.parent(t)) {
          if (t === s.root) return null;
          b = N.next(t);
        }
        if (!b) return null;
        n = b;
        r = acceptNode(this, n);
        if (r === 1) return (s.cur = n);
      }
    }
    previousNode() {
      const s = this[I];
      let n = s.cur;
      while (n !== s.root) {
        for (let b = N.prev(n); b; b = N.prev(n)) {
          n = b;
          let r = acceptNode(this, n);
          for (let c; r !== 2 && (c = N.last(n)); ) {
            n = c;
            r = acceptNode(this, n);
          }
          if (r === 1) return (s.cur = n);
        }
        if (n === s.root) return null;
        n = N.parent(n);
        if (!n) return null;
        if (acceptNode(this, n) === 1) return (s.cur = n);
      }
      return null;
    }
    parentNode() {
      const s = this[I];
      for (let n = s.cur; n && n !== s.root; ) {
        n = N.parent(n);
        if (n && acceptNode(this, n) === 1) return (s.cur = n);
      }
      return null;
    }
    firstChild() { return walkChild(this, N.first, N.next); }
    lastChild() { return walkChild(this, N.last, N.prev); }
    nextSibling() { return walkSibling(this, N.first, N.next); }
    previousSibling() { return walkSibling(this, N.last, N.prev); }
  }
  // Where it is lives in Rust, which moves it when its node is removed.
  function iterate(it, forward) {
    const s = it[I];
    if (s.active) throw domError("InvalidStateError", "The filter is already running.");
    for (let start = true, n; (n = N.iterStep(s.at, s.what, forward, start)); start = false) {
      if (s.filter && askFilter(s, n) !== 1) continue;
      N.iterKeep(s.at);
      return n;
    }
    return null;
  }
  class NodeIterator {
    constructor(root, what, filter) {
      const s = walkState("createNodeIterator", root, what, filter);
      s.at = N.iter(root);
      hidden(this, I, s);
    }
    get root() { return this[I].root; }
    get referenceNode() { return N.iterAt(this[I].at, false); }
    get pointerBeforeReferenceNode() { return N.iterAt(this[I].at, true); }
    get whatToShow() { return this[I].what; }
    get filter() { return this[I].filter; }
    nextNode() { return iterate(this, true); }
    previousNode() { return iterate(this, false); }
    detach() {}
  }
  const NodeFilter = { FILTER_ACCEPT: 1, FILTER_REJECT: 2, FILTER_SKIP: 3, SHOW_ALL: 0xffffffff, SHOW_ELEMENT: 0x1, SHOW_ATTRIBUTE: 0x2, SHOW_TEXT: 0x4, SHOW_CDATA_SECTION: 0x8, SHOW_ENTITY_REFERENCE: 0x10, SHOW_ENTITY: 0x20, SHOW_PROCESSING_INSTRUCTION: 0x40, SHOW_COMMENT: 0x80, SHOW_DOCUMENT: 0x100, SHOW_DOCUMENT_TYPE: 0x200, SHOW_DOCUMENT_FRAGMENT: 0x400, SHOW_NOTATION: 0x800 };

  // ---------------------------------------------------------- URL

  const WWW_FORM = /[^*\-._0-9A-Za-z]/g;
  const formEncode = (s) => {
    let out = "";
    for (const ch of String(s)) {
      if (ch === " ") out += "+";
      else if (/[*\-._0-9A-Za-z]/.test(ch)) out += ch;
      else out += encodeURIComponent(ch).replace(/[!'()~]/g, (c) => "%" + c.charCodeAt(0).toString(16).toUpperCase());
    }
    return out;
  };
  void WWW_FORM;
  const formDecode = (s) => {
    try {
      return decodeURIComponent(s.replace(/\+/g, " "));
    } catch (_) {
      return s.replace(/\+/g, " ");
    }
  };

  class URLSearchParams {
    constructor(init) {
      hidden(this, I, { list: [], url: null });
      const l = this[I].list;
      if (init == null) return;
      if (typeof init === "object" && !(init instanceof URLSearchParams) && typeof init[Symbol.iterator] !== "function") {
        for (const k of Object.keys(init)) l.push([String(k), String(init[k])]);
      } else if (typeof init === "object") {
        for (const pair of init) {
          const p = [...pair];
          if (p.length !== 2) throw new TypeError("Failed to construct 'URLSearchParams': Sequence initializer must only contain pair elements");
          l.push([String(p[0]), String(p[1])]);
        }
      } else {
        parseQuery(l, String(init));
      }
    }
    get size() { return this[I].list.length; }
    append(k, v) {
      this[I].list.push([String(k), String(v)]);
      update(this);
    }
    delete(k, v) {
      k = String(k);
      this[I].list = this[I].list.filter(([a, b]) => a !== k || (v !== undefined && b !== String(v)));
      update(this);
    }
    get(k) {
      const p = this[I].list.find(([a]) => a === String(k));
      return p ? p[1] : null;
    }
    getAll(k) { return this[I].list.filter(([a]) => a === String(k)).map((p) => p[1]); }
    has(k, v) { return this[I].list.some(([a, b]) => a === String(k) && (v === undefined || b === String(v))); }
    set(k, v) {
      k = String(k);
      const l = this[I].list;
      const i = l.findIndex(([a]) => a === k);
      if (i < 0) l.push([k, String(v)]);
      else {
        l[i][1] = String(v);
        this[I].list = l.filter(([a], j) => a !== k || j === i);
      }
      update(this);
    }
    sort() {
      this[I].list.sort((a, b) => (a[0] < b[0] ? -1 : a[0] > b[0] ? 1 : 0));
      update(this);
    }
    forEach(cb, thisArg) {
      for (const [k, v] of this[I].list.slice()) cb.call(thisArg, v, k, this);
    }
    keys() { return this[I].list.map((p) => p[0]).values(); }
    values() { return this[I].list.map((p) => p[1]).values(); }
    entries() { return this[I].list.map((p) => [p[0], p[1]]).values(); }
    [Symbol.iterator]() { return this.entries(); }
    toString() { return this[I].list.map(([k, v]) => formEncode(k) + "=" + formEncode(v)).join("&"); }
  }
  function parseQuery(l, s) {
    if (s.startsWith("?")) s = s.slice(1);
    for (const part of s.split("&")) {
      if (!part) continue;
      const i = part.indexOf("=");
      l.push(i < 0 ? [formDecode(part), ""] : [formDecode(part.slice(0, i)), formDecode(part.slice(i + 1))]);
    }
  }
  function update(p) {
    const u = p[I].url;
    if (u) {
      const q = p.toString();
      setUrl(u, splitHref(u.href).base + (q ? "?" + q : "") + u.hash, true);
    }
  }
  const splitHref = (href) => {
    const h = href.indexOf("#");
    const noHash = h < 0 ? href : href.slice(0, h);
    const q = noHash.indexOf("?");
    return { base: q < 0 ? noHash : noHash.slice(0, q) };
  };

  const PARTS = ["href", "protocol", "username", "password", "host", "hostname", "port", "pathname", "search", "hash", "origin"];
  function setUrl(u, href, keepParams) {
    const p = N.urlParse(href, null);
    if (!p) throw new TypeError("Failed to construct 'URL': Invalid URL");
    u[I].parts = p;
    if (!keepParams && u[I].params) {
      const l = [];
      parseQuery(l, p[8]);
      u[I].params[I].list = l;
    }
  }
  class URL {
    constructor(url, base) {
      hidden(this, I, { parts: null, params: null });
      const b = base === undefined ? null : String(base instanceof URL ? base.href : base);
      if (b !== null && !N.urlParse(b, null)) throw new TypeError("Failed to construct 'URL': Invalid base URL");
      const p = N.urlParse(String(url instanceof URL ? url.href : url), b);
      if (!p) throw new TypeError("Failed to construct 'URL': Invalid URL");
      this[I].parts = p;
    }
    get searchParams() {
      if (!this[I].params) {
        const sp = new URLSearchParams(this[I].parts[8]);
        sp[I].url = this;
        this[I].params = sp;
      }
      return this[I].params;
    }
    toString() { return this.href; }
    toJSON() { return this.href; }
    static canParse(url, base) {
      try {
        new URL(url, base);
        return true;
      } catch (_) {
        return false;
      }
    }
    static parse(url, base) {
      try {
        return new URL(url, base);
      } catch (_) {
        return null;
      }
    }
    static createObjectURL(o) { return mediaSourceApi?.is(o) ? mediaSourceApi.url(o) : net.createObjectURL(o); }
    static revokeObjectURL(url) { N.blobRevoke(String(url)); }
  }
  PARTS.forEach((part, i) => {
    Object.defineProperty(URL.prototype, part, {
      configurable: true,
      enumerable: true,
      get() { return this[I].parts[i]; },
      set(v) {
        if (part === "origin") return;
        v = String(v);
        const p = this[I].parts;
        if (part === "href") return setUrl(this, v, false);
        let { protocol, username, password, host, pathname, search, hash } = { protocol: p[1], username: p[2], password: p[3], host: p[4], pathname: p[7], search: p[8], hash: p[9] };
        if (part === "protocol") protocol = v.replace(/:?$/, ":");
        else if (part === "username") username = encodeURIComponent(v);
        else if (part === "password") password = encodeURIComponent(v);
        else if (part === "host") host = v;
        else if (part === "hostname") host = v + (p[6] ? ":" + p[6] : "");
        else if (part === "port") host = p[5] + (v ? ":" + v : "");
        else if (part === "pathname") pathname = v.startsWith("/") ? v : "/" + v;
        else if (part === "search") search = v === "" ? "" : v.startsWith("?") ? v : "?" + v;
        else if (part === "hash") hash = v === "" ? "" : v.startsWith("#") ? v : "#" + v;
        const auth = username || password ? username + (password ? ":" + password : "") + "@" : "";
        const special = host !== "" || protocol === "file:";
        setUrl(this, protocol + (special ? "//" : "") + auth + host + pathname + search + hash, false);
      },
    });
  });

  // ---------------------------------------------------------- window

  class Window extends EventTarget {
    constructor() { super(); illegal(); }
  }
  Object.setPrototypeOf(G, Window.prototype);
  defineHandlers(Window.prototype, [...EVENT_NAMES, ...WINDOW_EVENTS]);

  // Named access on window: the WindowProperties object (HTML's "named
  // properties object") sits between Window.prototype and
  // EventTarget.prototype. Elements with an id, and named embed, form,
  // iframe, img and object elements, show up as properties; real
  // properties and global variables on the way win (the named property
  // visibility algorithm). Several matches give an HTMLCollection. The
  // frames of the page come first: by name, and by number.
  const hasOwn = (o, k) => Object.prototype.hasOwnProperty.call(o, k);
  const windowNamed = (t, k) => {
    if (typeof k !== "string" || k in t || hasOwn(G, k) || hasOwn(Window.prototype, k)) return undefined;
    const v = N.windowNamed(k);
    if (typeof v === "number") return frames.windowOf(v);
    return Array.isArray(v) ? htmlCollection(v) : v;
  };
  const windowPropsTarget = Object.create(EventTarget.prototype);
  Object.defineProperty(windowPropsTarget, Symbol.toStringTag, { value: "WindowProperties", configurable: true });
  const windowProps = new Proxy(windowPropsTarget, {
    get(t, k, r) {
      const v = windowNamed(t, k);
      return v === undefined ? Reflect.get(t, k, r) : v;
    },
    has(t, k) { return Reflect.has(t, k) || windowNamed(t, k) !== undefined; },
    getOwnPropertyDescriptor(t, k) {
      const v = windowNamed(t, k);
      if (v !== undefined) return { value: v, writable: true, enumerable: false, configurable: true };
      return Reflect.getOwnPropertyDescriptor(t, k);
    },
    ownKeys(t) {
      const keys = N.windowNames();
      for (const k of Reflect.ownKeys(t)) if (!keys.includes(k)) keys.push(k);
      return keys;
    },
    defineProperty() { return false; },
    deleteProperty(t, k) { return windowNamed(t, k) === undefined && Reflect.deleteProperty(t, k); },
    preventExtensions() { return false; },
    setPrototypeOf(t, p) { return p === Reflect.getPrototypeOf(t); },
  });
  Object.setPrototypeOf(Window.prototype, windowProps);

  const vp = () => N.viewport();
  class Location {
    constructor() { illegal(); }
    get href() { return N.url(); }
    set href(v) { N.navigate(String(v), false); }
    assign(u) { N.navigate(String(u), false); }
    replace(u) { N.navigate(String(u), true); }
    reload() { N.reload(); }
    toString() { return N.url(); }
    get ancestorOrigins() { return N.ancestorOrigins(); }
  }
  PARTS.forEach((part, i) => {
    if (i === 0) return;
    Object.defineProperty(Location.prototype, part, {
      configurable: true,
      enumerable: true,
      get() {
        const p = N.urlParse(N.url(), null);
        return p ? p[i] : "";
      },
      set(v) {
        if (part === "origin") return;
        const u = new URL(N.url());
        u[part] = v;
        N.navigate(u.href, false);
      },
    });
  });
  const location = Object.create(Location.prototype);

  const historyStates = new Map();
  class History {
    constructor() { illegal(); }
    get length() { return N.historyLength(); }
    get state() { return historyStates.has(N.url()) ? historyStates.get(N.url()) : null; }
    get scrollRestoration() { return "auto"; }
    set scrollRestoration(v) {}
    back() { N.historyGo(-1); }
    forward() { N.historyGo(1); }
    go(n) { N.historyGo(n | 0); }
    pushState(state, title, url) {
      N.pushState(url === undefined || url === null ? null : String(url), false);
      historyStates.set(N.url(), state === undefined ? null : state);
    }
    replaceState(state, title, url) {
      N.pushState(url === undefined || url === null ? null : String(url), true);
      historyStates.set(N.url(), state === undefined ? null : state);
    }
  }
  const history = Object.create(History.prototype);

  class Navigator {
    constructor() { illegal(); }
    get userAgent() { return N.ua(); }
    get appVersion() { return N.ua().replace(/^Mozilla\//, ""); }
    get appName() { return "Netscape"; }
    get appCodeName() { return "Mozilla"; }
    get product() { return "Gecko"; }
    get productSub() { return "20030107"; }
    get vendor() { return ""; }
    get vendorSub() { return ""; }
    get platform() { return "Linux x86_64"; }
    get language() { return "en-US"; }
    get languages() { return ["en-US", "en"]; }
    get onLine() { return true; }
    get cookieEnabled() { return true; }
    get doNotTrack() { return null; }
    get hardwareConcurrency() { return 4; }
    get maxTouchPoints() { return 0; }
    get webdriver() { return false; }
    get pdfViewerEnabled() { return false; }
    get plugins() { return []; }
    get mimeTypes() { return []; }
    get permissions() { return asking().permissions; }
    get geolocation() { return asking().geolocation; }
    get mediaDevices() { return N.secure() ? asking().mediaDevices : undefined; }
    get clipboard() { return ranges.clipboard; }
    javaEnabled() { return false; }
    sendBeacon() { return false; }
    vibrate() { return false; }
  }
  const navigator = Object.create(Navigator.prototype);

  class Screen {
    constructor() { illegal(); }
    get width() { return Math.round(vp()[0]); }
    get height() { return Math.round(vp()[1]); }
    get availWidth() { return Math.round(vp()[0]); }
    get availHeight() { return Math.round(vp()[1]); }
    get availLeft() { return 0; }
    get availTop() { return 0; }
    get colorDepth() { return 24; }
    get pixelDepth() { return 24; }
    get orientation() { return { type: vp()[0] >= vp()[1] ? "landscape-primary" : "portrait-primary", angle: 0, addEventListener() {}, removeEventListener() {} }; }
  }
  const screen = Object.create(Screen.prototype);

  // localStorage (per site, shared by tabs, saved to disk) and
  // sessionStorage (per tab) live in the engine; `this[I]` is "local" or
  // "session".
  //
  // The objects scripts see are Proxies: stored keys are named properties
  // (named getter, setter and deleter, without [LegacyOverrideBuiltIns], so
  // `storage.key` and `storage.length` stay the methods), live at once.
  const OPENED = Symbol("opened");
  class Storage {
    constructor() { illegal(); }
    get length() { return N.storageLength(this[I]); }
    key(i) { return N.storageKey(this[I], i >>> 0); }
    getItem(k) { return N.storageGet(this[I], String(k)); }
    setItem(k, v) { N.storageSet(this[I], String(k), String(v)); }
    removeItem(k) { N.storageRemove(this[I], String(k)); }
    clear() { N.storageClear(this[I]); }
  }
  // the stored value when `k` is a visible named property, else null
  const storageNamed = (t, k) => (typeof k !== "string" || k in t ? null : N.storageGet(t[I], k));
  const storageTraps = {
    get(t, k, r) {
      const v = storageNamed(t, k);
      return v === null ? Reflect.get(t, k, r) : v;
    },
    set(t, k, v, r) {
      if (typeof k !== "string" || r !== t[OPENED]) return Reflect.set(t, k, v, r);
      N.storageSet(t[I], k, String(v));
      return true;
    },
    has(t, k) { return Reflect.has(t, k) || storageNamed(t, k) !== null; },
    deleteProperty(t, k) {
      if (storageNamed(t, k) !== null) {
        N.storageRemove(t[I], k);
        return true;
      }
      return Reflect.deleteProperty(t, k);
    },
    getOwnPropertyDescriptor(t, k) {
      const v = storageNamed(t, k);
      if (v !== null) return { value: v, writable: true, enumerable: true, configurable: true };
      if (k === I || k === OPENED) return undefined;
      return Reflect.getOwnPropertyDescriptor(t, k);
    },
    defineProperty(t, k, desc) {
      if (typeof k !== "string") return k === I || k === OPENED ? false : Reflect.defineProperty(t, k, desc);
      if (hasOwn(t, k)) return Reflect.defineProperty(t, k, desc);
      if ("get" in desc || "set" in desc) return false;
      N.storageSet(t[I], k, String(desc.value));
      return true;
    },
    ownKeys(t) {
      const keys = N.storageKeys(t[I]);
      for (const k of Reflect.ownKeys(t)) if (k !== I && k !== OPENED && !keys.includes(k)) keys.push(k);
      return keys;
    },
    preventExtensions() { return false; },
  };
  const storage = (kind) => {
    const t = Object.create(Storage.prototype);
    hidden(t, I, kind);
    return t;
  };
  const localStorage = storage("local");
  const sessionStorage = storage("session");
  // first use: throws SecurityError for documents without an origin
  const openStorage = (t) => {
    if (!t[OPENED]) {
      N.storageLength(t[I]);
      hidden(t, OPENED, new Proxy(t, storageTraps));
    }
    return t[OPENED];
  };

  const performance = Object.assign(new EventTarget(), {
    now: () => N.now(),
    timeOrigin: Date.now() - N.now(),
    mark: (name) => ({ name, entryType: "mark", startTime: N.now(), duration: 0 }),
    measure: (name) => ({ name, entryType: "measure", startTime: 0, duration: N.now() }),
    clearMarks() {},
    clearMeasures() {},
    clearResourceTimings() {},
    setResourceTimingBufferSize() {},
    getEntries: () => [],
    getEntriesByName: () => [],
    getEntriesByType: () => [],
    toJSON() { return { timeOrigin: this.timeOrigin }; },
  });
  performance.timing = { navigationStart: performance.timeOrigin, fetchStart: performance.timeOrigin, domLoading: performance.timeOrigin, domInteractive: 0, domContentLoadedEventStart: 0, domContentLoadedEventEnd: 0, domComplete: 0, loadEventStart: 0, loadEventEnd: 0, responseStart: performance.timeOrigin, responseEnd: performance.timeOrigin };
  performance.navigation = { type: 0, redirectCount: 0 };

  const timerFn = (f, what) => {
    if (typeof f === "function") return f;
    const src = String(f);
    return () => (0, eval)(src);
  };
  const normScroll = (x, y, cur) => {
    if (x && typeof x === "object") {
      const o = x;
      return [o.left === undefined ? cur[0] : +o.left, o.top === undefined ? cur[1] : +o.top];
    }
    return [x === undefined ? cur[0] : +x, y === undefined ? cur[1] : +y];
  };
  function windowScrollTo(x, y) {
    const v = N.viewport();
    const [a, b] = normScroll(x, y, [v[3], v[4]]);
    N.scrollTo(a, b);
  }
  function windowScrollBy(x, y) {
    const v = N.viewport();
    const [a, b] = normScroll(x, y, [0, 0]);
    N.scrollTo(v[3] + a, v[4] + b);
  }
  function elementScrollTo(el, x, y) {
    if (isRootScroller(el)) return windowScrollTo(x, y);
    const s = N.elScroll(el);
    if (!s) return;
    const [a, b] = normScroll(x, y, [s[0], s[1]]);
    N.elScrollTo(el, a, b);
  }

  // the lists made last, re-checked when the viewport changes
  const mediaLists = [];
  class MediaQueryList extends EventTarget {
    constructor() { super(); illegal(); }
    get media() { return this[I].q; }
    get matches() { return N.media(this[I].q); }
    addListener(cb) {
      if (typeof cb === "function") this.addEventListener("change", cb);
    }
    removeListener(cb) { this.removeEventListener("change", cb); }
  }
  defineHandlers(MediaQueryList.prototype, ["change"]);

  // MutationObserver: the engine records what the mutating primitives do
  // inside watched subtrees (`N.observing` names the watched nodes), with
  // the watched nodes each change concerned when it happened. Records are
  // sorted into the observers' queues and delivered after each task's
  // microtasks.
  const observers = new Set();
  class MutationRecord {
    constructor() { illegal(); }
  }
  const mutationRecord = (m, withOld) => {
    const r = Object.create(MutationRecord.prototype);
    const kind = m[0];
    const ns = kind === 1 ? N.attrUri(m[1], m[3]) : null;
    return Object.assign(r, {
      type: kind === 0 ? "childList" : kind === 1 ? "attributes" : "characterData",
      target: m[1],
      addedNodes: kind === 0 ? m[3] : [],
      removedNodes: kind === 0 ? m[4] : [],
      previousSibling: kind === 0 ? m[5] : null,
      nextSibling: kind === 0 ? m[6] : null,
      attributeName: kind !== 1 ? null : ns === null ? m[3] : m[3].replace(/^.*?:/, ""),
      attributeNamespace: ns,
      oldValue: withOld ? (kind === 1 ? m[4] : m[3]) : null,
    });
  };
  class MutationObserver {
    constructor(cb) {
      if (typeof cb !== "function") throw new TypeError("Failed to construct 'MutationObserver': parameter 1 is not of type 'MutationCallback'.");
      hidden(this, I, { cb, regs: [], queue: [] });
    }
    observe(target, options) {
      const fail = (why) => new TypeError("Failed to execute 'observe' on 'MutationObserver': " + why);
      if (!isNode(target)) throw fail("parameter 1 is not of type 'Node'.");
      const o = options === undefined || options === null ? {} : options;
      let attributes = o.attributes, characterData = o.characterData;
      if (attributes === undefined && (o.attributeOldValue !== undefined || o.attributeFilter !== undefined)) attributes = true;
      if (characterData === undefined && o.characterDataOldValue !== undefined) characterData = true;
      if (!o.childList && !attributes && !characterData) throw fail("The options object must set at least one of 'attributes', 'characterData', or 'childList' to true.");
      if (o.attributeOldValue && !attributes) throw fail("The options object may only set 'attributeOldValue' to true when 'attributes' is true or not present.");
      if (o.attributeFilter !== undefined && !attributes) throw fail("The options object may only set 'attributeFilter' when 'attributes' is true or not present.");
      if (o.characterDataOldValue && !characterData) throw fail("The options object may only set 'characterDataOldValue' to true when 'characterData' is true or not present.");
      const reg = {
        target, childList: !!o.childList, attributes: !!attributes, characterData: !!characterData, subtree: !!o.subtree,
        attributeOldValue: !!o.attributeOldValue, characterDataOldValue: !!o.characterDataOldValue,
        attributeFilter: o.attributeFilter === undefined ? null : [...o.attributeFilter].map(String),
      };
      const s = this[I];
      const i = s.regs.findIndex((r) => r.target === target);
      if (i >= 0) s.regs[i] = reg;
      else {
        s.regs.push(reg);
        N.observing(target, 1);
      }
      observers.add(this);
    }
    disconnect() {
      const s = this[I];
      for (const r of s.regs) N.observing(r.target, -1);
      s.regs = [];
      s.queue = [];
      observers.delete(this);
    }
    takeRecords() {
      distributeMutations();
      const s = this[I];
      const q = s.queue;
      s.queue = [];
      return q;
    }
  }
  // sort what the engine recorded into the observers' queues
  const distributeMutations = () => {
    for (const m of N.takeMutations()) {
      const kind = m[0], target = m[1], scope = m[2];
      for (const ob of observers) {
        let matched = false, withOld = false;
        for (const r of ob[I].regs) {
          if (r.target !== target && !(r.subtree && scope.includes(r.target))) continue;
          if (kind === 0 ? !r.childList : kind === 1 ? !r.attributes || (r.attributeFilter && !r.attributeFilter.includes(m[3])) : !r.characterData) continue;
          matched = true;
          if (kind === 1 ? r.attributeOldValue : kind === 2 && r.characterDataOldValue) withOld = true;
        }
        if (matched) ob[I].queue.push(mutationRecord(m, withOld));
      }
    }
  };
  const deliverMutations = () => {
    distributeMutations();
    for (const ob of [...observers]) {
      const s = ob[I];
      if (!s.queue.length) continue;
      const q = s.queue;
      s.queue = [];
      try {
        s.cb.call(ob, q, ob);
      } catch (e) {
        reportError(e);
      }
    }
  };

  // IntersectionObserver and ResizeObserver: after a layout that moved or
  // resized something the tab calls the hooks gatherResizes and
  // gatherIntersections, which queue entries, and notifyObserver until
  // every observer with entries was called. `N.measure` measures all
  // targets at once.
  const intersectionObservers = new Set(), resizeObservers = new Set();
  const watchGeometry = (fresh) => N.watchGeometry(intersectionObservers.size + resizeObservers.size > 0, fresh);
  const failOn = (cls, method, why) => new TypeError("Failed to execute '" + method + "' on '" + cls + "': " + why);
  const checkTarget = (cls, method, el) => {
    if (!(el instanceof Element)) throw failOn(cls, method, "parameter 1 is not of type 'Element'.");
  };
  const stopObserving = (all, ob) => {
    const s = ob[I];
    if (!s.targets.size) all.delete(ob);
    watchGeometry(false);
  };

  // "10px 5%" as [px, %] for top, right, bottom, left (absolute units only)
  function parseMargin(v, what) {
    const parts = String(v).trim().split(/\s+/).filter(Boolean).map((p) => {
      const m = /^([+-]?(?:\d*\.)?\d+(?:e[+-]?\d+)?)(px|%|pt|pc|mm|cm|in|q)$/i.exec(p);
      if (!m) throw domError("SyntaxError", "Failed to construct 'IntersectionObserver': " + what + " must be specified in pixels or percent.");
      return m[2] === "%" ? [0, +m[1]] : [m[1] * SVG_UNIT_PX[m[2].toLowerCase()], 0];
    });
    if (parts.length > 4) throw domError("SyntaxError", "Failed to construct 'IntersectionObserver': Extra text found at the end of " + what + ".");
    const [t = [0, 0], r = t, b = t, l = r] = parts;
    return [...t, ...r, ...b, ...l];
  }
  const marginText = (m) => [0, 2, 4, 6].map((i) => (m[i + 1] ? m[i + 1] + "%" : m[i] + "px")).join(" ");
  const readOnlyRect = (v, i) => new DOMRectReadOnly(v[i], v[i + 1], v[i + 2], v[i + 3]);

  class IntersectionObserverEntry {
    constructor(init) {
      hidden(this, I, Object.assign({ isVisible: false }, init));
    }
    get time() { return this[I].time; }
    get rootBounds() { return this[I].rootBounds; }
    get boundingClientRect() { return this[I].boundingClientRect; }
    get intersectionRect() { return this[I].intersectionRect; }
    get isIntersecting() { return this[I].isIntersecting; }
    get isVisible() { return this[I].isVisible; }
    get intersectionRatio() { return this[I].intersectionRatio; }
    get target() { return this[I].target; }
  }
  class IntersectionObserver {
    constructor(cb, opts) {
      if (typeof cb !== "function") throw new TypeError("Failed to construct 'IntersectionObserver': parameter 1 is not of type 'IntersectionObserverCallback'.");
      opts = opts == null ? {} : opts;
      const root = opts.root == null ? null : opts.root;
      if (root && !(root instanceof Element || root instanceof Document)) throw new TypeError("Failed to construct 'IntersectionObserver': Failed to read the 'root' property from 'IntersectionObserverInit': The provided value is not of type '(Document or Element)'.");
      const margin = parseMargin(opts.rootMargin === undefined ? "" : opts.rootMargin, "rootMargin");
      const scrollMargin = parseMargin(opts.scrollMargin === undefined ? "" : opts.scrollMargin, "scrollMargin");
      const th = opts.threshold === undefined ? 0 : opts.threshold;
      const thresholds = (typeof th === "object" && th !== null ? [...th] : [th]).map(Number);
      if (!thresholds.length) thresholds.push(0);
      if (!thresholds.every(Number.isFinite)) throw new TypeError("Failed to construct 'IntersectionObserver': The provided double value is non-finite.");
      if (thresholds.some((x) => x < 0 || x > 1)) throw new RangeError("Failed to construct 'IntersectionObserver': Threshold values must be numbers between 0 and 1");
      thresholds.sort((a, b) => a - b);
      // targets: element -> index of the threshold last reported (0: not
      // intersecting, -1: never reported)
      hidden(this, I, { cb, root, margin, scrollMargin, thresholds: Object.freeze(thresholds), targets: new Map(), queue: [] });
    }
    get root() { return this[I].root; }
    get rootMargin() { return marginText(this[I].margin); }
    get scrollMargin() { return marginText(this[I].scrollMargin); }
    get thresholds() { return this[I].thresholds; }
    get delay() { return 0; }
    get trackVisibility() { return false; }
    observe(el) {
      checkTarget("IntersectionObserver", "observe", el);
      const s = this[I];
      if (s.targets.has(el)) return;
      s.targets.set(el, -1);
      intersectionObservers.add(this);
      watchGeometry(true);
    }
    unobserve(el) {
      checkTarget("IntersectionObserver", "unobserve", el);
      this[I].targets.delete(el);
      stopObserving(intersectionObservers, this);
    }
    disconnect() {
      this[I].targets.clear();
      this[I].queue = [];
      stopObserving(intersectionObservers, this);
    }
    takeRecords() {
      const q = this[I].queue;
      this[I].queue = [];
      return q;
    }
  }
  function gatherIntersections() {
    if (!intersectionObservers.size) return;
    const targets = new Set(), roots = new Set();
    for (const ob of intersectionObservers) {
      for (const el of ob[I].targets.keys()) targets.add(el);
      if (ob[I].root instanceof Element) roots.add(ob[I].root);
    }
    N.measure([...targets], [...roots]);
    const time = N.now();
    for (const ob of intersectionObservers) {
      const s = ob[I];
      for (const [el, last] of s.targets) {
        const v = N.intersect(el, s.root instanceof Element ? s.root : null, s.margin, s.scrollMargin);
        const area = v[3] * v[4];
        const ratio = !v[0] ? 0 : area ? Math.min((v[7] * v[8]) / area, 1) : 1;
        let i = 0;
        if (v[0]) while (i < s.thresholds.length && s.thresholds[i] <= ratio) i++;
        if (i === last) continue;
        s.targets.set(el, i);
        s.queue.push(new IntersectionObserverEntry({
          target: el, time, isIntersecting: i > 0, intersectionRatio: ratio,
          boundingClientRect: readOnlyRect(v, 1), intersectionRect: readOnlyRect(v, 5), rootBounds: readOnlyRect(v, 9),
        }));
      }
    }
  }

  class ResizeObserverSize {
    constructor() { illegal(); }
    get inlineSize() { return this[I][0]; }
    get blockSize() { return this[I][1]; }
  }
  const observerSize = (w, h) => {
    const s = Object.create(ResizeObserverSize.prototype);
    hidden(s, I, [w, h]);
    return Object.freeze([s]);
  };
  class ResizeObserverEntry {
    constructor() { illegal(); }
    get target() { return this[I].target; }
    get contentRect() { return this[I].contentRect; }
    get borderBoxSize() { return this[I].borderBoxSize; }
    get contentBoxSize() { return this[I].contentBoxSize; }
    get devicePixelContentBoxSize() { return this[I].devicePixelContentBoxSize; }
  }
  const RESIZE_BOXES = ["border-box", "content-box", "device-pixel-content-box"];
  class ResizeObserver {
    constructor(cb) {
      if (typeof cb !== "function") throw new TypeError("Failed to construct 'ResizeObserver': parameter 1 is not of type 'ResizeObserverCallback'.");
      hidden(this, I, { cb, targets: new Map(), queue: [] });
    }
    observe(el, opts) {
      checkTarget("ResizeObserver", "observe", el);
      const box = opts == null || opts.box === undefined ? "content-box" : String(opts.box);
      if (!RESIZE_BOXES.includes(box)) throw failOn("ResizeObserver", "observe", "Failed to read the 'box' property from 'ResizeObserverOptions': The provided value '" + box + "' is not a valid enum value of type ResizeObserverBoxOptions.");
      const s = this[I];
      const old = s.targets.get(el);
      if (old && old.box === box) return;
      s.targets.delete(el);
      s.targets.set(el, { box, w: -1, h: -1 });
      resizeObservers.add(this);
      watchGeometry(true);
    }
    unobserve(el) {
      checkTarget("ResizeObserver", "unobserve", el);
      const s = this[I];
      s.targets.delete(el);
      s.queue = s.queue.filter((e) => e.target !== el);
      stopObserving(resizeObservers, this);
    }
    disconnect() {
      this[I].targets.clear();
      this[I].queue = [];
      stopObserving(resizeObservers, this);
    }
  }
  function gatherResizes(depth) {
    if (!resizeObservers.size) return -1;
    const targets = new Set();
    for (const ob of resizeObservers) for (const el of ob[I].targets.keys()) targets.add(el);
    N.measure([...targets], []);
    const dpr = N.viewport()[2];
    let shallowest = Infinity, skipped = false;
    for (const ob of resizeObservers) {
      for (const [el, o] of ob[I].targets) {
        const [cw, ch, left, top, bw, bh, d] = N.boxSize(el);
        const pw = Math.round(cw * dpr), ph = Math.round(ch * dpr);
        const [w, h] = o.box === "border-box" ? [bw, bh] : o.box === "content-box" ? [cw, ch] : [pw, ph];
        if (w === o.w && h === o.h) continue;
        if (d <= depth) {
          skipped = true;
          continue;
        }
        o.w = w;
        o.h = h;
        shallowest = Math.min(shallowest, d);
        const e = Object.create(ResizeObserverEntry.prototype);
        hidden(e, I, {
          target: el, contentRect: new DOMRectReadOnly(left, top, cw, ch), borderBoxSize: observerSize(bw, bh),
          contentBoxSize: observerSize(cw, ch), devicePixelContentBoxSize: observerSize(pw, ph),
        });
        ob[I].queue.push(e);
      }
    }
    return shallowest < Infinity ? shallowest : skipped ? -2 : -1;
  }
  // call one observer that has entries; 0 when none has
  function notifyObserver() {
    for (const all of [resizeObservers, intersectionObservers]) {
      for (const ob of all) {
        const s = ob[I];
        if (!s.queue.length) continue;
        const q = s.queue;
        s.queue = [];
        try {
          s.cb.call(ob, q, ob);
        } catch (e) {
          reportError(e);
        }
        return 1;
      }
    }
    return 0;
  }

  // performance entries aren't recorded; observers never fire
  class PerformanceObserver {
    constructor(cb) {
      if (typeof cb !== "function") throw new TypeError("Failed to construct 'PerformanceObserver': parameter 1 is not of type 'PerformanceObserverCallback'.");
    }
    observe() {}
    disconnect() {}
    takeRecords() { return []; }
    static get supportedEntryTypes() { return []; }
  }

  class AbortSignal extends EventTarget {
    constructor() { super(); illegal(); }
    get aborted() { return this[I].aborted; }
    get reason() { return this[I].reason; }
    throwIfAborted() {
      if (this[I].aborted) throw this[I].reason;
    }
    static abort(reason) {
      const c = new AbortController();
      c.abort(reason);
      return c.signal;
    }
    static timeout(ms) {
      const c = new AbortController();
      G.setTimeout(() => c.abort(domError("TimeoutError", "signal timed out")), ms);
      return c.signal;
    }
    static any(signals) {
      const c = new AbortController();
      for (const s of signals) {
        if (s.aborted) {
          c.abort(s.reason);
          break;
        }
        s.addEventListener("abort", () => c.abort(s.reason));
      }
      return c.signal;
    }
  }
  defineHandlers(AbortSignal.prototype, ["abort"]);
  const newSignal = () => {
    const s = Object.create(AbortSignal.prototype);
    hidden(s, I, { aborted: false, reason: undefined });
    return s;
  };
  class AbortController {
    constructor() {
      hidden(this, I, newSignal());
    }
    get signal() { return this[I]; }
    abort(reason) {
      const s = this[I];
      if (s[I].aborted) return;
      s[I].aborted = true;
      s[I].reason = reason === undefined ? domError("AbortError", "signal is aborted without reason") : reason;
      fire(s, new Event("abort"));
    }
  }

  const B64 = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
  function btoa(s) {
    s = String(s);
    let out = "";
    for (let i = 0; i < s.length; i += 3) {
      const a = s.charCodeAt(i), b = s.charCodeAt(i + 1), c = s.charCodeAt(i + 2);
      if (a > 255 || b > 255 || c > 255) throw domError("InvalidCharacterError", "Failed to execute 'btoa' on 'Window': The string to be encoded contains characters outside of the Latin1 range.");
      const n = (a << 16) | ((b || 0) << 8) | (c || 0);
      out += B64[(n >> 18) & 63] + B64[(n >> 12) & 63] + (i + 1 < s.length ? B64[(n >> 6) & 63] : "=") + (i + 2 < s.length ? B64[n & 63] : "=");
    }
    return out;
  }
  function atob(s) {
    s = String(s).replace(/[ \t\n\f\r]/g, "");
    if (s.length % 4 === 0) s = s.replace(/==?$/, "");
    if (s.length % 4 === 1 || /[^A-Za-z0-9+/]/.test(s)) throw domError("InvalidCharacterError", "Failed to execute 'atob' on 'Window': The string to be decoded is not correctly encoded.");
    let out = "", bits = 0, acc = 0;
    for (const ch of s) {
      acc = (acc << 6) | B64.indexOf(ch);
      bits += 6;
      if (bits >= 8) {
        bits -= 8;
        out += String.fromCharCode((acc >> bits) & 255);
      }
    }
    return out;
  }

  const known = (p) => p.startsWith("--") || isCssProp(p.toLowerCase());
  const CSS = {
    supports(p, v) {
      if (v === undefined) {
        const m = /^\s*\(\s*([\w-]+)\s*:([^]*)\)\s*$/.exec(String(p));
        return !!m && known(m[1]) && N.cssSupports(m[1], m[2].trim());
      }
      return known(String(p)) && N.cssSupports(String(p), String(v));
    },
    escape(s) {
      s = String(s);
      let out = "";
      for (let i = 0; i < s.length; i++) {
        const c = s.charCodeAt(i), ch = s[i];
        if (c === 0) out += "�";
        else if ((c >= 1 && c <= 31) || c === 127 || (i === 0 && c >= 48 && c <= 57) || (i === 1 && c >= 48 && c <= 57 && s.charCodeAt(0) === 45)) out += "\\" + c.toString(16) + " ";
        else if (i === 0 && c === 45 && s.length === 1) out += "\\-";
        else if (c >= 128 || c === 45 || c === 95 || (c >= 48 && c <= 57) || (c >= 65 && c <= 90) || (c >= 97 && c <= 122)) out += ch;
        else out += "\\" + ch;
      }
      return out;
    },
  };

  // names with a hyphen that SVG and MathML took first
  const RESERVED_NAMES = new Set(["annotation-xml", "color-profile", "font-face", "font-face-src", "font-face-uri", "font-face-format", "font-face-name", "missing-glyph"]);
  const isCustomName = (n) => /^[a-z][^\0\t\n\f\r />A-Z]*$/.test(n) && n.includes("-") && !RESERVED_NAMES.has(n);
  const isConstructor = (f) => {
    try {
      // asks for [[Construct]] without running it
      new (new Proxy(f, { construct: () => ({}) }))();
      return true;
    } catch (_) {
      return false;
    }
  };
  const CE_CALLBACKS = ["connectedCallback", "disconnectedCallback", "adoptedCallback", "attributeChangedCallback"];
  const FORM_CALLBACKS = ["formAssociatedCallback", "formResetCallback", "formDisabledCallback", "formStateRestoreCallback"];
  let defining = false;
  class CustomElementRegistry {
    constructor() { illegal(); }
    define(name, ctor, options) {
      const fail = (type, why) => domError(type, "Failed to execute 'define' on 'CustomElementRegistry': " + why);
      if (!isConstructor(ctor)) throw failOn("CustomElementRegistry", "define", "The provided value is not a constructor.");
      name = String(name);
      if (!isCustomName(name)) throw fail("SyntaxError", "\"" + name + "\" is not a valid custom element name");
      if (ceNames.has(name)) throw fail("NotSupportedError", "the name \"" + name + "\" has already been used with this registry");
      if (ceCtors.has(ctor)) throw fail("NotSupportedError", "this constructor has already been used with this registry");
      let local = name;
      if (options != null && options.extends !== undefined) {
        local = String(options.extends);
        if (isCustomName(local)) throw fail("NotSupportedError", "\"" + local + "\" is a valid custom element name");
        if (!isKnownTag(local)) throw fail("NotSupportedError", "\"" + local + "\" is an HTMLUnknownElement");
      }
      if (defining) throw fail("NotSupportedError", "an element definition is already being processed");
      const def = { name, local, ctor, callbacks: {}, stack: [], observed: [], internals: true, formAssociated: false };
      defining = true;
      try {
        const proto = ctor.prototype;
        if (proto === null || (typeof proto !== "object" && typeof proto !== "function")) throw failOn("CustomElementRegistry", "define", "constructor prototype is not an object");
        for (const k of CE_CALLBACKS) {
          const f = proto[k];
          if (f === undefined) continue;
          if (typeof f !== "function") throw failOn("CustomElementRegistry", "define", "\"" + k + "\" is not a callable object");
          def.callbacks[k] = f;
        }
        const list = (v) => (v === undefined ? [] : Array.from(v, String));
        if (def.callbacks.attributeChangedCallback) def.observed = list(ctor.observedAttributes);
        const disabled = list(ctor.disabledFeatures);
        def.internals = !disabled.includes("internals");
        def.shadow = !disabled.includes("shadow");
        def.formAssociated = !!ctor.formAssociated;
        for (const k of def.formAssociated ? FORM_CALLBACKS : []) {
          const f = proto[k];
          if (f === undefined) continue;
          if (typeof f !== "function") throw failOn("CustomElementRegistry", "define", "\"" + k + "\" is not a callable object");
          def.callbacks[k] = f;
        }
      } finally {
        defining = false;
      }
      ceNames.set(name, def);
      ceCtors.set(ctor, def);
      const waiting = ceWaiting.get(name);
      ceWaiting.delete(name);
      // upgrades what is in the document already
      N.ceDefine(name, local, def.observed);
      if (waiting) waiting.resolve(ctor);
    }
    get(name) {
      const d = ceNames.get(String(name));
      return d && d.ctor;
    }
    getName(ctor) {
      const d = ceCtors.get(ctor);
      return d ? d.name : null;
    }
    whenDefined(name) {
      name = String(name);
      if (!isCustomName(name)) return Promise.reject(domError("SyntaxError", "Failed to execute 'whenDefined' on 'CustomElementRegistry': Invalid element name '" + name + "'"));
      if (ceNames.has(name)) return Promise.resolve(ceNames.get(name).ctor);
      let w = ceWaiting.get(name);
      if (!w) {
        w = {};
        w.promise = new Promise((r) => { w.resolve = r; });
        ceWaiting.set(name, w);
      }
      return w.promise;
    }
    upgrade(root) {
      if (!isNode(root)) throw failOn("CustomElementRegistry", "upgrade", "parameter 1 is not of type 'Node'.");
      N.ceUpgrade(root);
    }
  }
  const customElements = Object.create(CustomElementRegistry.prototype);

  const props = {
    window: { get: () => G },
    self: { get: () => G, set() {} },
    frames: { get: () => G },
    parent: { get: () => frames.windowOf(N.winParent(N.winSelf())) },
    top: { get: () => frames.windowOf(1) },
    opener: { get: () => null, set() {} },
    frameElement: { get: () => null },
    length: { get: () => N.winLength(N.winSelf()) },
    closed: { get: () => false },
    origin: { get: () => N.docOrigin() },
    isSecureContext: { get: () => N.secure() },
    crossOriginIsolated: { get: () => false },
    document: { get: () => N.document() },
    location: { get: () => location, set: (v) => { location.href = v; } },
    history: { get: () => history },
    navigator: { get: () => navigator },
    clientInformation: { get: () => navigator },
    screen: { get: () => screen },
    localStorage: { get: () => openStorage(localStorage) },
    sessionStorage: { get: () => openStorage(sessionStorage) },
    performance: { get: () => performance },
    customElements: { get: () => customElements },
    innerWidth: { get: () => Math.round(vp()[0]) },
    innerHeight: { get: () => Math.round(vp()[1]) },
    outerWidth: { get: () => Math.round(vp()[0]) },
    outerHeight: { get: () => Math.round(vp()[1]) },
    devicePixelRatio: { get: () => vp()[2] },
    scrollX: { get: () => vp()[3] },
    scrollY: { get: () => vp()[4] },
    pageXOffset: { get: () => vp()[3] },
    pageYOffset: { get: () => vp()[4] },
    screenX: { get: () => 0 },
    screenY: { get: () => 0 },
    screenLeft: { get: () => 0 },
    screenTop: { get: () => 0 },
    visualViewport: { get: () => ({ width: vp()[0], height: vp()[1], scale: 1, offsetLeft: 0, offsetTop: 0, pageLeft: vp()[3], pageTop: vp()[4], addEventListener() {}, removeEventListener() {} }) },
    event: { get: () => current },
  };
  let winStatus = "";
  props.name = { get: () => N.winName(N.winSelf()), set: (v) => N.setWinName(String(v)) };
  props.status = { get: () => winStatus, set: (v) => { winStatus = String(v); } };
  const UNFORGEABLE = new Set(["window", "document", "location", "top", "name", "status"]);
  for (const [k, d] of Object.entries(props)) {
    if (!d.set && !UNFORGEABLE.has(k)) {
      d.set = (v) => Object.defineProperty(G, k, { value: v, writable: true, configurable: true, enumerable: true });
    }
    Object.defineProperty(G, k, Object.assign({ configurable: true, enumerable: true }, d));
  }

  const methods = {
    setTimeout: (f, ms, ...args) => {
      const fn = timerFn(f);
      return N.setTimer(args.length ? () => fn(...args) : fn, +ms || 0, false);
    },
    setInterval: (f, ms, ...args) => {
      const fn = timerFn(f);
      return N.setTimer(args.length ? () => fn(...args) : fn, +ms || 0, true);
    },
    clearTimeout: (id) => N.clearTimer(+id || 0),
    clearInterval: (id) => N.clearTimer(+id || 0),
    requestAnimationFrame: (cb) => N.raf(cb),
    cancelAnimationFrame: (id) => N.cancelRaf(+id || 0),
    requestIdleCallback: (cb) => N.setTimer(() => cb({ didTimeout: false, timeRemaining: () => 10 }), 1, false),
    cancelIdleCallback: (id) => N.clearTimer(+id || 0),
    getComputedStyle(el, pseudo) {
      if (!(el instanceof Element)) throw new TypeError("Failed to execute 'getComputedStyle' on 'Window': parameter 1 is not of type 'Element'.");
      const s = Object.create(CSSComputedStyle.prototype);
      hidden(s, I, { el, pseudo: pseudo == null ? null : String(pseudo) });
      return s;
    },
    matchMedia(q) {
      const m = Object.create(MediaQueryList.prototype);
      q = String(q);
      hidden(m, I, { q, last: N.media(q) });
      mediaLists.push(m);
      if (mediaLists.length > 256) mediaLists.shift();
      return m;
    },
    alert() { N.dialog(0, arguments.length ? String(arguments[0]) : "", ""); },
    confirm(message = "") { return N.dialog(1, String(message), "") === true; },
    prompt(message = "", initial = "") { return N.dialog(2, String(message), String(initial)); },
    print() {},
    open(url = "", target = "_blank") { return frames.windowOf(N.openWindow(String(url), String(target))); },
    close: () => N.close(),
    stop() {},
    focus() {},
    blur() {},
    moveTo() {},
    moveBy() {},
    resizeTo() {},
    resizeBy() {},
    scrollTo(x, y) { windowScrollTo(x, y); },
    scroll(x, y) { windowScrollTo(x, y); },
    scrollBy(x, y) { windowScrollBy(x, y); },
    getSelection: () => ranges.selection,
    postMessage(message, target, transfer) { frames.postMessage(...arguments); },
    reportError,
    atob,
    btoa,
  };
  for (const [k, f] of Object.entries(methods)) Object.defineProperty(G, k, { value: f, writable: true, configurable: true, enumerable: true });

  const classes = {
    DOMException, Event, CustomEvent, UIEvent, MouseEvent, PointerEvent, DragEvent, WheelEvent, KeyboardEvent, FocusEvent, InputEvent, CompositionEvent, BeforeUnloadEvent,
    SubmitEvent, FormDataEvent, MessageEvent, ErrorEvent, PopStateEvent, HashChangeEvent, ProgressEvent, AnimationEvent, TransitionEvent, StorageEvent, PromiseRejectionEvent,
    MediaQueryListEvent, MutationRecord, EventTarget, Node, Element,
    HTMLElement, SVGElement, SVGMatrix, SVGPoint, SVGRect, CharacterData, Text, CDATASection, ProcessingInstruction, Comment, DocumentFragment, ShadowRoot, DocumentType, Document, XMLDocument, DOMImplementation,
    HTMLDocument, NodeList, RadioNodeList, HTMLCollection, DOMTokenList, CSSStyleDeclaration, CSSStyleSheet, DOMStringMap, Attr, NamedNodeMap,
    DOMRect, DOMRectReadOnly, TreeWalker, NodeIterator, NodeFilter, URL, URLSearchParams, Window, Location,
    History, Navigator, Screen, Storage, MediaQueryList, MutationObserver, IntersectionObserver, IntersectionObserverEntry,
    ResizeObserver, ResizeObserverEntry, ResizeObserverSize, CustomElementRegistry, CustomStateSet, ElementInternals, ValidityState, AbortController,
    AbortSignal, CSS, DOMParser, XMLSerializer, PerformanceObserver, ...SVG_CLASSES,
  };
  for (const [k, v] of Object.entries(classes)) {
    Object.defineProperty(G, k, { value: v, writable: true, configurable: true });
    if (v.prototype && !Object.hasOwn(v.prototype, Symbol.toStringTag)) Object.defineProperty(v.prototype, Symbol.toStringTag, { value: k, configurable: true });
  }
  G.webkitURL = URL;

  // fetch and friends live in net.js, streams (set up on first use) in
  // streams.js, random numbers in crypto.js
  let streamsApi = null;
  const streams = () => streamsApi || (streamsApi = installStreams(N, G, D));
  streams.used = () => streamsApi !== null;
  // (pages may replace `Promise` and its methods before then)
  const then = Reflect.apply.bind(null, Promise.prototype.then);
  const D = { I, hidden, Promise, then: (p, f, g) => then(p, [f, g]), define, domError, illegal, fire, Event, FormDataEvent, ProgressEvent, EventTarget, defineHandlers, URL, URLSearchParams, streams };
  const net = installNet(N, G, D);
  const { Crypto, crypto } = installCrypto(N, D);
  const canvas = installCanvas(N, G, { I, hidden, define, domError, illegal, EventTarget, Blob: net.classes.Blob, webgl: () => webgl() });
  const messaging = installMessaging(N, G, Object.assign({ MessageEvent, DOMException, isNode, classes: net.classes, blobOf: net.blobOf, ImageData: canvas.ImageData }, D));
  D.clone = messaging.clone;
  const websocket = installWebSocket(N, G, Object.assign({ MessageEvent, classes: net.classes, blobOf: net.blobOf }, D));
  const eventsource = installEventSource(N, G, Object.assign({ MessageEvent, streaming: net.streaming }, D));
  const worker = installWorker(N, G, Object.assign({ ErrorEvent, Navigator, classes: messaging.classes, ports: messaging.ports, builtins, streamClasses: STREAM_CLASSES, raise, onUnhandled: (f) => { unhandled = f; } }, D));
  Object.defineProperty(G, "Crypto", { value: Crypto, writable: true, configurable: true });
  Object.defineProperty(G, "crypto", { get: () => crypto, configurable: true, enumerable: true });
  // classes that are set up when a page first uses one of them
  const lazily = (names, classes) => {
    for (const k of names) {
      const become = (value) => Object.defineProperty(G, k, { value, writable: true, configurable: true });
      Object.defineProperty(G, k, { get: () => become(classes()[k])[k], set: become, configurable: true });
    }
  };
  lazily(STREAM_CLASSES, () => streams().classes);
  for (const [k, f] of Object.entries(Object.assign({}, net.methods, messaging.methods))) Object.defineProperty(G, k, { value: f, writable: true, configurable: true, enumerable: true });
  for (const [k, v] of Object.entries(Object.assign({}, net.classes, messaging.classes, websocket.classes, eventsource.classes, canvas))) Object.defineProperty(G, k, { value: v, writable: true, configurable: true });
  // what a page asks the user for, in asking.js
  let askingApi = null;
  const asking = () => askingApi || (askingApi = installAsking(N, G, { I, hidden, Promise: D.Promise, domError, illegal, fire, Event, EventTarget, defineHandlers, makeFile: net.makeFile, reportError }));
  lazily(["PermissionStatus", "Permissions", "Geolocation", "GeolocationCoordinates", "GeolocationPosition", "GeolocationPositionError", "Notification", "FileList", "MediaDevices"], () => asking().classes);
  // element.animate() (set up on first use), in animate.js
  let animationApi = null;
  const animations = () => animationApi || (animationApi = N.animations()(N, G, Object.assign({ Element }, D)));

  // selecting, in range.js, and editing (set up on first use), in edit.js
  let editor = null;
  const edit = () => editor || (editor = N.editor()(N, G, { I, fire, InputEvent, StaticRange: ranges.classes.StaticRange, DataTransfer: ranges.DataTransfer, selection: ranges.selection, ranges, domError }));
  const ranges = installRange(N, G, { I, hidden, define, domError, illegal, fire, isNode, Event, EventTarget, DOMRect, Attr, edit, focus: focusElement, noFiles: () => N.list(NodeList.prototype, []) });
  for (const [k, v] of Object.entries(ranges.classes)) Object.defineProperty(G, k, { value: v, writable: true, configurable: true });
  define(Document.prototype, ranges.docProps);
  define(G.HTMLInputElement.prototype, ranges.fieldProps);
  define(G.HTMLTextAreaElement.prototype, ranges.fieldProps);
  // and other windows, in frames.js
  const frames = installFrames(N, G, Object.assign({ MessageEvent, messaging }, D));
  define(Navigator.prototype, { sendBeacon(url, data) { return net.sendBeacon(url, data); } });
  // media handed over in pieces, in media-source.js
  mediaSource = () => (mediaSourceApi ||= installMediaSource(N, G, { I, hidden, domError, illegal, fire, Event, EventTarget, defineHandlers, ranges: media.ranges }));
  lazily(["MediaSource", "SourceBuffer", "SourceBufferList"], () => mediaSource().classes);
  // drawing in 3D, in webgl.js
  let webglApi = null;
  const webgl = () => (webglApi ||= installWebGL(N, G, { I, hidden, illegal, Event, fire }));
  lazily(["WebGLRenderingContext", "WebGL2RenderingContext", "WebGLObject", "WebGLActiveInfo", "WebGLShaderPrecisionFormat", "WebGLContextEvent", "WebGLBuffer", "WebGLTexture", "WebGLShader", "WebGLProgram", "WebGLFramebuffer", "WebGLRenderbuffer", "WebGLVertexArrayObject", "WebGLSampler", "WebGLQuery", "WebGLSync", "WebGLTransformFeedback", "WebGLUniformLocation"], () => webgl().classes);
  // recording, in record.js
  let recording = null;
  const record = () => (recording ||= installRecord(N, G, { I, hidden, domError, illegal, fire, Event, EventTarget, defineHandlers, Blob: net.classes.Blob }));
  lazily(["MediaStream", "MediaStreamTrack", "CanvasCaptureMediaStreamTrack", "MediaRecorder", "BlobEvent"], () => record().classes);
  define(G.HTMLCanvasElement.prototype, { captureStream(rate) { return record().canvas(this, rate); } });
  define(G.HTMLMediaElement.prototype, { captureStream() { return record().element(this); } });
  // IndexedDB, in idb.js
  let database = null;
  const idb = () => (database ||= installIdb(N, { I, PARENT, hidden, domError, illegal, fire, Event, EventTarget, defineHandlers, Blob: net.classes.Blob, File: net.classes.File }));
  lazily(["DOMStringList", "IDBCursor", "IDBCursorWithValue", "IDBDatabase", "IDBFactory", "IDBIndex", "IDBKeyRange", "IDBObjectStore", "IDBOpenDBRequest", "IDBRequest", "IDBTransaction", "IDBVersionChangeEvent"], () => idb().classes);
  Object.defineProperty(G, "indexedDB", { get: () => idb().indexedDB, configurable: true, enumerable: true });

  // shadow trees, in shadow.js
  shadowPath = installShadow(N, G, { I, hidden, define, domError, fire, isNode, Event, Element, Text, Document, ShadowRoot, CSSStyleSheet, tokenList, reflect, defineHandlers, sheetChanged, shadowAllowed: (el) => (ceNames.get(N.local(el)) || {}).shadow !== false });

  N.registerProtos(HTMLElement.prototype, SVGElement.prototype, Text.prototype, Comment.prototype, HTMLDocument.prototype, DocumentFragment.prototype, DocumentType.prototype, TAGS, domError, ShadowRoot.prototype, XMLDocument.prototype, Element.prototype, ProcessingInstruction.prototype);

  // ---------------------------------------------------------- hooks for the tab

  const MOUSE_BUTTONS = (bits) => bits;
  const modsInitFrom = (m) => ({ shiftKey: !!(m & 1), ctrlKey: !!(m & 2), altKey: !!(m & 4), metaKey: !!(m & 8) });
  const POINTER = { mousedown: "pointerdown", mouseup: "pointerup", mousemove: "pointermove" };
  return {
    // `click` runs the activation behaviour too
    mouse(target, type, x, y, button, buttons, mods, detail, related) {
      const init = Object.assign({ bubbles: true, cancelable: true, composed: true, view: G, detail, clientX: x, clientY: y, button, buttons: MOUSE_BUTTONS(buttons), relatedTarget: related }, modsInitFrom(mods));
      if (type === "click") return clickElement(target, init, true);
      let ok = true;
      const pt = POINTER[type];
      if (pt) ok = fire(target, new PointerEvent(pt, Object.assign({}, init, { pointerId: 1, isPrimary: true, pointerType: "mouse" }))) && ok;
      const C = type === "auxclick" || type === "contextmenu" ? PointerEvent : MouseEvent;
      return fire(target, new C(type, init)) && ok;
    },
    hover(old, nu, x, y, mods) {
      const base = Object.assign({ composed: true, view: G, clientX: x, clientY: y }, modsInitFrom(mods));
      const chain = (n) => {
        const out = [];
        for (; n && N.type(n) === 1; n = N.flatParent(n)) out.push(n);
        return out;
      };
      const oldChain = chain(old), newChain = chain(nu);
      if (old) {
        fire(old, new PointerEvent("pointerout", Object.assign({ bubbles: true, cancelable: true, relatedTarget: nu }, base)));
        fire(old, new MouseEvent("mouseout", Object.assign({ bubbles: true, cancelable: true, relatedTarget: nu }, base)));
        for (const n of oldChain) {
          if (newChain.includes(n)) break;
          fire(n, new PointerEvent("pointerleave", Object.assign({ relatedTarget: nu }, base, { composed: false })));
          fire(n, new MouseEvent("mouseleave", Object.assign({ relatedTarget: nu }, base, { composed: false })));
        }
      }
      if (nu) {
        fire(nu, new PointerEvent("pointerover", Object.assign({ bubbles: true, cancelable: true, relatedTarget: old }, base)));
        fire(nu, new MouseEvent("mouseover", Object.assign({ bubbles: true, cancelable: true, relatedTarget: old }, base)));
        const entered = [];
        for (const n of newChain) {
          if (oldChain.includes(n)) break;
          entered.push(n);
        }
        for (const n of entered.reverse()) {
          fire(n, new PointerEvent("pointerenter", Object.assign({ relatedTarget: old }, base, { composed: false })));
          fire(n, new MouseEvent("mouseenter", Object.assign({ relatedTarget: old }, base, { composed: false })));
        }
      }
    },
    key(target, type, key, code, mods, repeat) {
      const d = N.document();
      const t = target || N.active() || d.body || d.documentElement || d;
      const init = Object.assign({ bubbles: true, cancelable: true, composed: true, view: G, key, code, repeat }, modsInitFrom(mods));
      if (type === "keypress") init.charCode = key.length === 1 ? key.charCodeAt(0) : key === "Enter" ? 13 : 0;
      return fire(t, new KeyboardEvent(type, init));
    },
    focus(target, type, related) {
      const bubbles = type === "focusin" || type === "focusout";
      return fire(target, new FocusEvent(type, { bubbles, composed: true, view: G, relatedTarget: related }));
    },
    simple(target, type, bubbles, cancelable) {
      return fire(target || G, new Event(type, { bubbles, cancelable }));
    },
    media(el, type) { media.event(el, type); },
    motion(target, type, name, elapsedTime, pseudoElement) {
      const css = type.startsWith("animation");
      const init = { bubbles: true, cancelable: false, elapsedTime, pseudoElement };
      init[css ? "animationName" : "propertyName"] = name;
      fire(target, css ? new AnimationEvent(type, init) : new TransitionEvent(type, init));
    },
    animationDone: (id) => void (animationApi && animationApi.hooks.done(id)),
    wheel(target, dx, dy, x, y, mods) {
      return fire(target, new WheelEvent("wheel", Object.assign({ bubbles: true, cancelable: true, composed: true, view: G, deltaX: dx, deltaY: dy, deltaMode: 0, clientX: x, clientY: y }, modsInitFrom(mods))));
    },
    // `before`: `beforeinput`, which a listener may cancel
    input(target, data, inputType, before) {
      return fire(target, new InputEvent(before ? "beforeinput" : "input", { bubbles: true, composed: true, cancelable: !!before, data, inputType }));
    },
    edit(target, inputType, data) {
      return edit().edit(target, inputType, data);
    },
    clipboard: ranges.clipboardEvent,
    submit(form, submitter) {
      return requestSubmit(form, submitter);
    },
    // what the form sends, after the `formdata` listeners had their say
    formData(form, submitter) {
      return [...new G.FormData(form, submitter)].map(([k, v]) => [k, handOver(v)]);
    },
    jsUrl(code) {
      const r = (0, eval)(code);
      return r;
    },
    popstate(hashChanged) {
      fire(G, new PopStateEvent("popstate", { state: historyStates.has(N.url()) ? historyStates.get(N.url()) : null }));
      if (hashChanged) fire(G, new HashChangeEvent("hashchange", { newURL: N.url() }));
    },
    fontsReady() {
      const settle = settleFonts;
      settleFonts = null;
      if (settle) settle(fontSet);
    },
    deliverMutations,
    gatherResizes,
    gatherIntersections,
    notifyObserver,
    resizeLoopError() {
      fire(G, new ErrorEvent("error", { message: "ResizeObserver loop completed with undelivered notifications." }));
    },
    // another tab changed this site's localStorage (key null: clear())
    storageEvent(key, oldValue, newValue, url) {
      fire(G, new StorageEvent("storage", { key, oldValue, newValue, url, storageArea: openStorage(localStorage) }));
    },
    // the viewport changed: tell media query lists whose answer flipped
    mediaChanged() {
      for (const m of [...mediaLists]) {
        const matches = N.media(m[I].q);
        if (matches === m[I].last) continue;
        m[I].last = matches;
        fire(m, new MediaQueryListEvent("change", { media: m[I].q, matches }));
      }
    },
    // a promise was rejected and nobody handles it; true when a listener
    // called preventDefault()
    unhandledRejection(promise, reason) {
      return !fire(G, new PromiseRejectionEvent("unhandledrejection", { promise, reason, cancelable: true }));
    },
    permissionAnswered: (name, allowed) => asking().hooks.permissionAnswered(name, allowed),
    permissionsChanged: () => void (askingApi && askingApi.hooks.permissionsChanged()),
    windowMessage: frames.windowMessage,
    fetchDone: net.hooks.fetchDone,
    fetchBody: net.hooks.fetchBody,
    message: messaging.message,
    socket: websocket.socket,
    worker: worker.worker,
    enterWorker: worker.enterWorker,
    reportError,
    // import.meta for a module: its URL and resolve() through the import map
    importMeta(meta, url, base) {
      Object.defineProperty(meta, "url", { value: url, writable: true, enumerable: true, configurable: true });
      Object.defineProperty(meta, "resolve", {
        value: function resolve(specifier) {
          return N.resolveModule(String(specifier), base);
        },
        writable: true, enumerable: true, configurable: true,
      });
    },
  };
});
