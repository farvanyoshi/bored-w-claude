// The interfaces of `<video>` and `<audio>` for the native engine. Compiled
// together with dom.js (see `dom_code` in mod.rs), which calls
// `installMedia` once per page. The elements' state is Rust
// (media/mod.rs); this file is the interface around it and the promises
// of `play()`.

function installMedia(N, G, D) {
  "use strict";
  const { I, hidden, domError, illegal, fire, Event, EventTarget, defineHandlers, html, reflect, HTMLElement } = D;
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
    get textTracks() { return textTracks(this); }
    addTextTrack(kind, label = "", language = "") {
      kind = String(kind);
      if (!KINDS.includes(kind)) throw new TypeError("Failed to execute 'addTextTrack' on 'HTMLMediaElement': The provided value '" + kind + "' is not a valid enum value of type TextTrackKind.");
      const list = textTracks(this);
      const track = newTrack({ kind, label: String(label), language: String(language), mode: "hidden", media: this });
      list[I].added.push(track);
      trackEvent(list, "addtrack", track);
      return track;
    }
    get remote() { return undefined; }
  });
  const rate = (v, what) => {
    v = number(v, what);
    if (v < 0.0625 || v > 16) throw domError("NotSupportedError", "Failed to set the '" + what + "' property on 'HTMLMediaElement': The provided playback rate (" + v + ") is not in the supported playback range.");
    return v;
  };

  // Text tracks. The cues are kept here; `march` tells scripts which of
  // them are on, and the Rust side what to draw and when to ask again.
  const KINDS = ["subtitles", "captions", "descriptions", "chapters", "metadata"];
  const TRACKS = Symbol("text tracks");
  const later = (f) => G.setTimeout(f, 0);
  const make = (proto, state) => {
    const o = Object.create(proto);
    hidden(o, I, state);
    return o;
  };
  // `list[0]`: as many getters as a list is likely to be asked for
  const indexed = (proto, items) => {
    for (let i = 0; i < 64; i++) Object.defineProperty(proto, i, { get() { return items(this)[i]; }, configurable: true });
    Object.defineProperty(proto, "length", { get() { return items(this).length; }, configurable: true, enumerable: true });
    Object.defineProperty(proto, Symbol.iterator, { value() { return items(this)[Symbol.iterator](); }, writable: true, configurable: true });
  };

  class TextTrackCue extends EventTarget {
    constructor() { super(); if (new.target !== VTTCue && !(new.target.prototype instanceof VTTCue)) illegal(); }
    get track() { return this[I].track; }
    get id() { return this[I].id; }
    set id(v) { this[I].id = String(v); }
    get startTime() { return this[I].startTime; }
    set startTime(v) {
      this[I].startTime = number(v, "startTime");
      const { track } = this[I];
      if (track) track[I].cues.sort(byTime);
      touched(track);
    }
    get endTime() { return this[I].endTime; }
    set endTime(v) { this[I].endTime = +v; touched(this[I].track); }
    get pauseOnExit() { return this[I].pauseOnExit; }
    set pauseOnExit(v) { this[I].pauseOnExit = !!v; }
  }
  defineHandlers(TextTrackCue.prototype, ["enter", "exit"]);
  class VTTCue extends TextTrackCue {
    constructor(startTime, endTime, text) {
      super();
      if (arguments.length < 3) throw new TypeError("Failed to construct 'VTTCue': 3 arguments required, but only " + arguments.length + " present.");
      hidden(this, I, { track: null, id: "", startTime: number(startTime, "startTime"), endTime: +endTime, pauseOnExit: false, text: String(text), region: null, vertical: "", snapToLines: true, line: "auto", lineAlign: "start", position: "auto", positionAlign: "auto", size: 100, align: "center" });
    }
    // (without its styles and voices)
    getCueAsHTML() {
      const f = G.document.createDocumentFragment();
      f.appendChild(G.document.createTextNode(N.mediaCueText(this.text)));
      return f;
    }
  }
  const SIDES = ["start", "center", "end"];
  const oneOf = (...all) => (v, old) => (all.includes(v = String(v)) ? v : old);
  const percent = (v, old, k) => {
    v = +v;
    if (!isFinite(v)) throw new TypeError("Failed to set the '" + k + "' property on 'VTTCue': The provided double value is non-finite.");
    if (v < 0 || v > 100) throw domError("IndexSizeError", "Failed to set the '" + k + "' property on 'VTTCue': The value provided (" + v + ") is outside the range [0, 100].");
    return v;
  };
  const orAuto = (f) => (v, old, k) => (v === "auto" ? v : f(v, old, k));
  const settings = {
    text: String, region: (v) => v, vertical: oneOf("", "rl", "lr"), snapToLines: Boolean,
    line: orAuto((v) => number(v, "line")), lineAlign: oneOf(...SIDES),
    position: orAuto(percent), positionAlign: oneOf("line-left", "center", "line-right", "auto"),
    size: percent, align: oneOf(...SIDES, "left", "right"),
  };
  for (const [k, checked] of Object.entries(settings)) {
    Object.defineProperty(VTTCue.prototype, k, {
      get() { return this[I][k]; },
      set(v) { this[I][k] = checked(v, this[I][k], k); touched(this[I].track); },
      configurable: true, enumerable: true,
    });
  }

  class TextTrackCueList {
    constructor() { illegal(); }
    getCueById(id) {
      id = String(id);
      return (id && this[I]().find((c) => c.id === id)) || null;
    }
  }
  indexed(TextTrackCueList.prototype, (l) => l[I]());
  const byTime = (a, b) => a[I].startTime - b[I].startTime || b[I].endTime - a[I].endTime;

  class TextTrack extends EventTarget {
    constructor() { super(); illegal(); }
    get kind() { const s = this[I]; return s.element ? s.element.kind : s.kind; }
    get label() { const s = this[I]; return s.element ? s.element.label : s.label; }
    get language() { const s = this[I]; return s.element ? s.element.srclang : s.language; }
    get id() { const s = this[I]; return s.element ? s.element.id : ""; }
    get inBandMetadataTrackDispatchType() { return ""; }
    get mode() { return this[I].mode; }
    set mode(v) {
      v = String(v);
      const s = this[I];
      if (!["disabled", "hidden", "showing"].includes(v) || v === s.mode) return;
      s.mode = v;
      const media = playerOf(this);
      if (media && media[TRACKS]) later(() => fire(media[TRACKS], new Event("change")));
      touched(this);
    }
    get cues() {
      const s = this[I];
      if (s.mode === "disabled") return null;
      return (s.cueList ||= make(TextTrackCueList.prototype, () => s.cues));
    }
    get activeCues() {
      const s = this[I];
      if (s.mode === "disabled") return null;
      const media = playerOf(this);
      return (s.activeList ||= make(TextTrackCueList.prototype, () => {
        const t = media ? media.currentTime : 0;
        return s.cues.filter((c) => c.startTime <= t && t < c.endTime);
      }));
    }
    addCue(cue) {
      if (!(cue instanceof TextTrackCue)) throw new TypeError("Failed to execute 'addCue' on 'TextTrack': parameter 1 is not of type 'TextTrackCue'.");
      if (cue[I].track) cue[I].track.removeCue(cue);
      cue[I].track = this;
      const { cues } = this[I];
      const last = cues[cues.length - 1];
      cues.push(cue);
      if (last && byTime(last, cue) > 0) cues.sort(byTime);
      touched(this);
    }
    removeCue(cue) {
      const i = this[I].cues.indexOf(cue);
      if (i < 0) throw domError("NotFoundError", "Failed to execute 'removeCue' on 'TextTrack': The specified cue is not listed in the TextTrack's list of cues.");
      this[I].cues.splice(i, 1);
      cue[I].track = null;
      touched(this);
    }
  }
  defineHandlers(TextTrack.prototype, ["cuechange"]);
  const newTrack = (more) => make(TextTrack.prototype, { element: null, media: null, cues: [], active: [], cueList: null, activeList: null, src: null, ready: 0, ...more });

  const mediaOf = (trackElement) => {
    const p = trackElement.parentNode;
    return p instanceof Media ? p : null;
  };
  const playerOf = (track) => (track[I].element ? mediaOf(track[I].element) : track[I].media);
  class TextTrackList extends EventTarget {
    constructor() { super(); illegal(); }
    getTrackById(id) {
      id = String(id);
      return items(this).find((t) => t.id === id) || null;
    }
  }
  // those of the `<track>` children, then those scripts added
  const items = (list) => choose(own(list));
  const own = (list) => {
    const out = [];
    for (let c = list[I].media.firstElementChild; c; c = c.nextElementSibling) if (c.localName === "track") out.push(c.track);
    return out.concat(list[I].added);
  };
  indexed(TextTrackList.prototype, items);
  defineHandlers(TextTrackList.prototype, ["change", "addtrack", "removetrack"]);
  const trackEvent = (list, type, track) => later(() => {
    const e = new Event(type);
    Object.defineProperty(e, "track", { value: track, enumerable: true });
    fire(list, e);
  });
  function textTracks(media) {
    if (media[TRACKS]) return media[TRACKS];
    const list = make(TextTrackList.prototype, { media, added: [] });
    hidden(media, TRACKS, list);
    // `<track>` elements that come and go from now on
    const Observer = D.MutationObserver();
    new Observer((records) => {
      for (const r of records) {
        for (const [nodes, type] of [[r.removedNodes, "removetrack"], [r.addedNodes, "addtrack"]]) {
          for (const n of nodes) if (n.localName === "track") trackEvent(list, type, n.track);
        }
      }
      follow(media);
    }).observe(media, { childList: true });
    return list;
  }

  // the ones people read
  const isText = (track) => ["subtitles", "captions"].includes(track.kind);
  // The tracks that `default` turns on: one to read and one of
  // descriptions, unless there is one. Each track is looked at once.
  const choose = (tracks) => {
    const fresh = tracks.filter((t) => t[I].element && !t[I].seen);
    if (!fresh.length) return tracks;
    for (const t of fresh) {
      const s = t[I], alike = tracks.filter((o) => (isText(t) ? isText(o) : o.kind === t.kind));
      s.seen = true;
      if (s.mode !== "disabled" || N.attr(s.element, "default") === null) continue;
      if (!isText(t) && t.kind !== "descriptions") s.mode = "hidden";
      else if (!alike.some((o) => o.mode === "showing")) s.mode = "showing";
    }
    return tracks;
  };
  // fetch the file of a `<track>`, if it is wanted
  const load = (track, media) => {
    const s = track[I], src = N.attr(s.element, "src");
    if (s.src !== src) {
      s.src = src;
      s.ready = 0;
      s.cues.length = 0;
    }
    if (s.mode === "disabled" || s.ready || src === null) return;
    s.ready = 1;
    const cors = N.attr(media, "crossorigin");
    const credentials = cors !== null && cors.toLowerCase() === "use-credentials" ? "include" : "same-origin";
    const fail = () => {
      s.ready = 3;
      fire(s.element, new Event("error"));
    };
    if (!s.element.src) return fail();
    D.fetchFor(["GET", s.element.src, [], null, cors === null ? "same-origin" : "cors", credentials, "follow", "default", false, false, true], (ok, status, statusText, url, redirected, type, headers, bin) => {
      if (s.src !== src || s.ready !== 1) return;
      const flat = ok && status >= 200 && status < 300 ? N.mediaCues(bin) : null;
      if (!flat) return fail();
      s.ready = 2;
      for (let i = 0; i < flat.length; i += 12) {
        const cue = new VTTCue(flat[i], flat[i + 1], flat[i + 2]);
        const c = cue[I];
        [c.id, c.vertical, c.line, c.snapToLines, c.lineAlign, c.position, c.positionAlign, c.size, c.align] = flat.slice(i + 3, i + 12);
        c.track = track;
        s.cues.push(cue);
      }
      s.cues.sort(byTime);
      fire(s.element, new Event("load"));
      march(media);
    });
  };
  // something about the tracks of `media` is new
  const WAITS = Symbol("tracks changed");
  const follow = (media) => {
    if (!media[WAITS]) later(() => {
      media[WAITS] = false;
      for (const t of items(textTracks(media))) if (t[I].element) load(t, media);
      march(media);
    });
    if (media[WAITS] === undefined) hidden(media, WAITS, true);
    media[WAITS] = true;
  };
  const touched = (track) => {
    const media = track && playerOf(track);
    if (media) follow(media);
  };
  // Where a cue goes, in percent of the picture: [text, left, width, line,
  // counted, which part of it is at the line, where its text is].
  const place = (cue) => {
    const c = cue[I];
    if (c.vertical) return [c.text, 0, 100, -1, 1, 0, 0.5];
    const text = { start: 0, left: 0, end: 1, right: 1 }[c.align] ?? 0.5;
    const at = c.position === "auto" ? 100 * text : c.position;
    const part = { "line-left": 0, center: 0.5, "line-right": 1 }[c.positionAlign] ?? text;
    const size = Math.min(c.size, part === 0 ? 100 - at : part === 1 ? at : 2 * Math.min(at, 100 - at));
    return [c.text, at - size * part, size, c.line === "auto" ? (c.snapToLines ? -1 : 100) : c.line, +c.snapToLines, SIDES.indexOf(c.lineAlign) / 2, text];
  };
  // HTML's "time marches on": the cues that begin and end by now. `notice`
  // is for the user.
  const march = (media, notice = null) => {
    if (!media[TRACKS]) return;
    const now = N.mediaGet(media, "ready") ? media.currentTime : -1;
    let next = Infinity, state = 0;
    const shown = [], news = [];
    for (const t of items(media[TRACKS])) {
      const s = t[I], active = [];
      if (s.mode !== "disabled" && now >= 0) {
        for (const cue of s.cues) {
          const { startTime, endTime } = cue[I];
          if (startTime > now) {
            next = Math.min(next, startTime);
            break;
          }
          if (endTime <= now) continue;
          next = Math.min(next, endTime);
          active.push(cue);
        }
      }
      if (isText(t)) {
        state = Math.max(state, s.mode === "showing" ? 2 : 1);
        if (s.mode === "showing") for (const cue of active) shown.push(...place(cue));
      }
      const gone = s.active.filter((c) => !active.includes(c)), come = active.filter((c) => !s.active.includes(c));
      s.active = active;
      if (gone.length + come.length) news.push([t, gone, come]);
    }
    N.mediaCaptions(media, state, next, shown, notice);
    for (const [t, gone, come] of news) {
      for (const c of gone) {
        const late = now - c[I].endTime;
        if (c[I].pauseOnExit && late >= 0 && late < 1) media.pause();
        fire(c, new Event("exit"));
      }
      for (const c of come) fire(c, new Event("enter"));
      fire(t, new Event("cuechange"));
      if (t[I].element) fire(t[I].element, new Event("cuechange"));
    }
  };
  // The user's button: the track in their language, then the others, then
  // none.
  const turn = (media) => {
    const tracks = items(textTracks(media)).filter(isText), n = tracks.length;
    if (!n) return;
    const mine = G.navigator.language.slice(0, 2);
    const first = Math.max(0, tracks.findIndex((t) => t.language.slice(0, 2).toLowerCase() === mine));
    const now = tracks.findIndex((t) => t.mode === "showing");
    const next = now < 0 ? first : (now + 1) % n;
    const on = now >= 0 && next === first ? null : tracks[next];
    for (const t of tracks) if (t === on || t.mode === "showing") t.mode = t === on ? "showing" : "disabled";
    march(media, on ? on.label || on.language || "Subtitles" : "Subtitles off");
  };

  const Track = html("HTMLTrackElement", ["track"], HTMLElement, (B) => class extends B {
    get kind() {
      const v = N.attr(this, "kind");
      if (v === null) return "subtitles";
      return KINDS.includes(v.toLowerCase()) ? v.toLowerCase() : "metadata";
    }
    set kind(v) { N.setAttr(this, "kind", String(v)); }
    get readyState() { return this.track[I].ready; }
    get track() {
      if (!this[TRACKS]) hidden(this, TRACKS, newTrack({ element: this, mode: "disabled" }));
      return this[TRACKS];
    }
  });
  defineHandlers(Track.prototype, ["cuechange"]);
  reflect(Track.prototype, [["src", "src", "url"], ["srclang"], ["label"], ["default", "default", "bool"]]);
  ["NONE", "LOADING", "LOADED", "ERROR"].forEach((k, value) => {
    for (const o of [Track, Track.prototype]) Object.defineProperty(o, k, { value, enumerable: true });
  });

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
    classes: { MediaError, TimeRanges, TextTrack, TextTrackList, TextTrackCue, TextTrackCueList, VTTCue },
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
        case "\0tracks": follow(el); return;
        case "\0cues": march(el); return;
        case "\0captions": turn(el); return;
        case "error": settle(el, unsupported()); break;
      }
      fire(el, new Event(type));
    },
  };
}
