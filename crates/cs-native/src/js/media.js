// The interfaces of `<video>` and `<audio>` for the native engine. Compiled
// together with dom.js (see `dom_code` in mod.rs), which calls
// `installMedia` once per page. The elements' state is Rust
// (media/mod.rs); this file is the interface around it and the promises
// of `play()`.

function installMedia(N, G, D) {
  "use strict";
  const { I, hidden, domError, illegal, fire, Event, html, reflect, HTMLElement } = D;
  const PLAYS = Symbol("play promises");
  const get = (name) => ({ get() { return N.mediaGet(this, name); }, configurable: true, enumerable: true });
  const number = (v, what) => {
    v = +v;
    if (!isFinite(v)) throw new TypeError("Failed to set the '" + what + "' property on 'HTMLMediaElement': The provided double value is non-finite.");
    return v;
  };

  class MediaError {
    constructor() { illegal(); }
    get code() { return this[I].code; }
    get message() { return this[I].message; }
  }
  ["MEDIA_ERR_ABORTED", "MEDIA_ERR_NETWORK", "MEDIA_ERR_DECODE", "MEDIA_ERR_SRC_NOT_SUPPORTED"].forEach((k, i) => {
    for (const o of [MediaError, MediaError.prototype]) Object.defineProperty(o, k, { value: i + 1, enumerable: true });
  });

  class TimeRanges {
    constructor() { illegal(); }
    get length() { return this[I].length / 2; }
    start(i) { return at(this, i, 0, "start"); }
    end(i) { return at(this, i, 1, "end"); }
  }
  const at = (r, i, k, what) => {
    i = i >>> 0;
    if (i >= r.length) throw domError("IndexSizeError", "Failed to execute '" + what + "' on 'TimeRanges': The index provided (" + i + ") is greater than or equal to the maximum bound (" + r.length + ").");
    return r[I][2 * i + k];
  };
  const ranges = (flat) => {
    const r = Object.create(TimeRanges.prototype);
    hidden(r, I, flat);
    return r;
  };

  // settle the promises of `play()` that wait; `old`: only those from
  // before the last `pause()` or `load()`
  const settle = (el, error, old) => {
    const list = el[PLAYS];
    if (!list || !list.length) return;
    const now = old ? N.mediaGet(el, "epoch") : Infinity;
    el[PLAYS] = list.filter((p) => p.epoch >= now);
    for (const p of list) if (p.epoch < now) error ? p.reject(error) : p.resolve();
  };

  const STATES = { HAVE_NOTHING: 0, HAVE_METADATA: 1, HAVE_CURRENT_DATA: 2, HAVE_FUTURE_DATA: 3, HAVE_ENOUGH_DATA: 4, NETWORK_EMPTY: 0, NETWORK_IDLE: 1, NETWORK_LOADING: 2, NETWORK_NO_SOURCE: 3 };

  const Media = html("HTMLMediaElement", [], HTMLElement, (B) => class extends B {
    play() {
      const why = N.mediaPlay(this);
      if (why !== null) {
        const i = why.indexOf(" ");
        return Promise.reject(domError(why.slice(0, i), why.slice(i + 1)));
      }
      if (N.mediaGet(this, "ready") >= 3) return Promise.resolve();
      return new Promise((resolve, reject) => {
        if (!this[PLAYS]) hidden(this, PLAYS, []);
        this[PLAYS].push({ resolve, reject, epoch: N.mediaGet(this, "epoch") });
      });
    }
    pause() { N.mediaPause(this); }
    load() { N.mediaLoad(this); }
    canPlayType(type) { return N.mediaCan(String(type)); }
    fastSeek(t) { this.currentTime = t; }
    get currentTime() { return N.mediaGet(this, "time"); }
    set currentTime(v) { N.mediaSet(this, "time", number(v, "currentTime")); }
    get volume() { return N.mediaGet(this, "volume"); }
    set volume(v) {
      v = number(v, "volume");
      if (v < 0 || v > 1) throw domError("IndexSizeError", "Failed to set the 'volume' property on 'HTMLMediaElement': The volume provided (" + v + ") is outside the range [0, 1].");
      N.mediaSet(this, "volume", v);
    }
    get muted() { return N.mediaGet(this, "muted"); }
    set muted(v) { N.mediaSet(this, "muted", v ? 1 : 0); }
    get playbackRate() { return N.mediaGet(this, "rate"); }
    set playbackRate(v) { N.mediaSet(this, "rate", rate(v, "playbackRate")); }
    get defaultPlaybackRate() { return N.mediaGet(this, "defaultRate"); }
    set defaultPlaybackRate(v) { N.mediaSet(this, "defaultRate", rate(v, "defaultPlaybackRate")); }
    get preservesPitch() { return true; }
    set preservesPitch(v) {}
    get error() {
      const code = N.mediaGet(this, "error");
      if (!code) return null;
      const e = Object.create(MediaError.prototype);
      hidden(e, I, { code, message: N.mediaGet(this, "problem") });
      return e;
    }
    get buffered() { return ranges(N.mediaBuffered(this)); }
    get seekable() {
      const d = this.duration;
      if (d === Infinity && N.mediaGet(this, "feed") !== null) return ranges(D.source().seekable(this, N.mediaBuffered(this)));
      return ranges(isFinite(d) ? [0, d] : []);
    }
    get played() {
      const t = this.currentTime;
      return ranges(t > 0 ? [0, t] : []);
    }
    get srcObject() { return null; }
    set srcObject(v) {
      if (v !== null) throw domError("NotSupportedError", "Media streams are not supported by the native engine.");
    }
    get textTracks() { return []; }
    get remote() { return undefined; }
  });
  const rate = (v, what) => {
    v = number(v, what);
    if (v < 0.0625 || v > 16) throw domError("NotSupportedError", "Failed to set the '" + what + "' property on 'HTMLMediaElement': The provided playback rate (" + v + ") is not in the supported playback range.");
    return v;
  };
  const props = { networkState: "network", readyState: "ready", paused: "paused", ended: "ended", seeking: "seeking", duration: "duration", currentSrc: "src" };
  for (const [k, name] of Object.entries(props)) Object.defineProperty(Media.prototype, k, get(name));
  for (const [k, value] of Object.entries(STATES)) for (const o of [Media, Media.prototype]) Object.defineProperty(o, k, { value, enumerable: true });
  reflect(Media.prototype, [["src", "src", "url"], ["autoplay", "autoplay", "bool"], ["loop", "loop", "bool"], ["controls", "controls", "bool"], ["defaultMuted", "muted", "bool"], ["crossOrigin", "crossorigin"]]);
  Object.defineProperty(Media.prototype, "preload", {
    get() {
      const v = (N.attr(this, "preload") ?? "metadata").toLowerCase();
      return v === "" ? "auto" : ["none", "metadata", "auto"].includes(v) ? v : "metadata";
    },
    set(v) { N.setAttr(this, "preload", String(v)); },
    configurable: true, enumerable: true,
  });

  const Video = html("HTMLVideoElement", ["video"], Media, (B) => class extends B {});
  Object.defineProperty(Video.prototype, "videoWidth", get("width"));
  Object.defineProperty(Video.prototype, "videoHeight", get("height"));
  reflect(Video.prototype, [["poster", "poster", "url"], ["width", "width", "int", 0], ["height", "height", "int", 0], ["playsInline", "playsinline", "bool"]]);
  html("HTMLAudioElement", ["audio"], Media);
  G.Audio = function Audio(src) {
    const a = N.create("audio");
    N.setAttr(a, "preload", "auto");
    if (src !== undefined) N.setAttr(a, "src", String(src));
    return a;
  };
  G.Audio.prototype = G.HTMLAudioElement.prototype;

  return {
    classes: { MediaError, TimeRanges },
    ranges,
    // the tab: `type` happened to `el`
    event(el, type) {
      const unsupported = () => domError("NotSupportedError", "Failed to load because no supported source was found.");
      switch (type) {
        case "playing": settle(el); break;
        case "pause": settle(el, domError("AbortError", "The play() request was interrupted by a call to pause()."), true); break;
        case "emptied": settle(el, domError("AbortError", "The play() request was interrupted by a new load request."), true); break;
        case "\0open": D.source().opened(el, N.mediaGet(el, "feed")); return;
        case "\0close": D.source().closed(el); return;
        case "\0failed": settle(el, unsupported()); return;
        case "error": settle(el, unsupported()); break;
      }
      fire(el, new Event(type));
    },
  };
}
