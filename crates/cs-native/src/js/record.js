// `MediaRecorder` and the streams of `captureStream()` for the native
// engine. Compiled together with dom.js (see `dom_code` in mod.rs), which
// calls `installRecord` when a page first uses one. The encoding is Rust
// (media/record.rs).

function installRecord(N, G, D) {
  "use strict";
  const { I, hidden, domError, illegal, fire, Event, EventTarget, defineHandlers, Blob } = D;
  const make = (C, state) => {
    const o = Object.create(C.prototype);
    hidden(o, I, state);
    return o;
  };
  const name = () => G.crypto.randomUUID();

  class MediaStreamTrack extends EventTarget {
    constructor() { super(); illegal(); }
    get kind() { return this[I].kind; }
    get id() { return this[I].id; }
    get label() { return ""; }
    get enabled() { return this[I].enabled; }
    set enabled(v) { this[I].enabled = !!v; }
    get muted() { return false; }
    get readyState() { return this[I].ended ? "ended" : "live"; }
    get contentHint() { return this[I].hint; }
    set contentHint(v) { this[I].hint = String(v); }
    stop() { end(this); }
    clone() { return track(this.constructor, this[I].kind, this[I].node, this[I].rate); }
    getSettings() { return this[I].kind === "video" ? { frameRate: this[I].rate } : { sampleRate: 48000, channelCount: 2 }; }
    getCapabilities() { return {}; }
    getConstraints() { return {}; }
    applyConstraints() { return Promise.resolve(); }
  }
  defineHandlers(MediaStreamTrack.prototype, ["ended", "mute", "unmute"]);
  class CanvasCaptureMediaStreamTrack extends MediaStreamTrack {
    get canvas() { return this[I].node; }
    requestFrame() {}
  }
  const track = (C, kind, node, rate) => make(C, { kind, node, rate, id: name(), enabled: true, ended: false, hint: "", users: new Set() });
  const end = (t) => {
    if (t[I].ended) return false;
    t[I].ended = true;
    for (const use of t[I].users) use();
    return true;
  };

  class MediaStream extends EventTarget {
    constructor(from = undefined) {
      super();
      const tracks = from === undefined ? [] : from instanceof MediaStream ? from.getTracks() : [...from];
      for (const t of tracks) check(t, "construct 'MediaStream'");
      hidden(this, I, { id: name(), tracks: [...new Set(tracks)] });
    }
    get id() { return this[I].id; }
    get active() { return this[I].tracks.some((t) => !t[I].ended); }
    getTracks() { return [...this[I].tracks]; }
    getAudioTracks() { return this[I].tracks.filter((t) => t[I].kind === "audio"); }
    getVideoTracks() { return this[I].tracks.filter((t) => t[I].kind === "video"); }
    getTrackById(id) { return this[I].tracks.find((t) => t[I].id === String(id)) ?? null; }
    addTrack(t) {
      check(t, "execute 'addTrack' on 'MediaStream'");
      if (!this[I].tracks.includes(t)) this[I].tracks.push(t);
    }
    removeTrack(t) {
      check(t, "execute 'removeTrack' on 'MediaStream'");
      this[I].tracks = this[I].tracks.filter((o) => o !== t);
    }
    clone() { return new MediaStream(this[I].tracks.map((t) => t.clone())); }
  }
  defineHandlers(MediaStream.prototype, ["addtrack", "removetrack", "active", "inactive"]);
  const check = (t, what) => {
    if (!(t instanceof MediaStreamTrack)) throw new TypeError("Failed to " + what + ": parameter 1 is not of type 'MediaStreamTrack'.");
  };

  class BlobEvent extends Event {
    constructor(type, init) {
      super(type, init);
      if (!init || !(init.data instanceof Blob)) throw new TypeError("Failed to construct 'BlobEvent': Failed to read the 'data' property from 'BlobEventInit': Required member is undefined.");
      this[I].data = init.data;
      this[I].timecode = init.timecode === undefined ? NaN : +init.timecode;
    }
    get data() { return this[I].data; }
    get timecode() { return this[I].timecode; }
  }
  for (const k of ["data", "timecode"]) Object.defineProperty(BlobEvent.prototype, k, { enumerable: true });

  // the codecs of a type, or null for one that can't be written
  const codecs = (type) => {
    const [, kind, rest] = /^\s*(video|audio)\/webm\s*(?:;(.*))?$/is.exec(type) || [];
    if (!kind) return null;
    const list = /codecs\s*=\s*"?([^";]*)"?/i.exec(rest || "");
    const names = list ? list[1].split(",").map((s) => s.trim().toLowerCase()).filter(Boolean) : [];
    const known = kind.toLowerCase() === "video" ? ["vp8", "vp8.0", "opus"] : ["opus"];
    return names.every((n) => known.includes(n)) ? names : null;
  };
  const bits = (v, fallback, most) => (v === undefined || !(+v > 0) ? fallback : Math.min(+v, most));

  class MediaRecorder extends EventTarget {
    constructor(stream, options = undefined) {
      super();
      if (!(stream instanceof MediaStream)) throw new TypeError("Failed to construct 'MediaRecorder': parameter 1 is not of type 'MediaStream'.");
      const o = options ?? {};
      const type = o.mimeType === undefined ? "" : String(o.mimeType);
      if (type && !codecs(type)) throw domError("NotSupportedError", "Failed to construct 'MediaRecorder': Failed to initialize native MediaRecorder the type provided (" + type + ") is not supported.");
      const all = o.bitsPerSecond === undefined ? 0 : +o.bitsPerSecond;
      const audio = bits(o.audioBitsPerSecond, all ? Math.min(128000, all / 10) : 128000, 510000);
      hidden(this, I, {
        stream, type, state: "inactive", id: 0, audio,
        video: bits(o.videoBitsPerSecond, all ? Math.max(all - audio, 10000) : 2500000, 1e8),
        timer: 0, parts: [], end: null, started: 0,
      });
    }
    static isTypeSupported(type) { return type === "" || codecs(String(type)) !== null; }
    get stream() { return this[I].stream; }
    get mimeType() { return this[I].type; }
    get state() { return this[I].state; }
    get videoBitsPerSecond() { return this[I].video; }
    get audioBitsPerSecond() { return this[I].audio; }
    get audioBitrateMode() { return "variable"; }
    start(slice = undefined) {
      const s = this[I];
      if (s.state !== "inactive") throw wrong(this, "start");
      const live = s.stream[I].tracks.filter((t) => !t[I].ended);
      const wants = codecs(s.type) || [];
      const audioOnly = /^\s*audio/i.test(s.type);
      const video = audioOnly ? undefined : live.find((t) => t[I].kind === "video");
      const audio = live.find((t) => t[I].kind === "audio");
      if (!video && !audio) throw domError("NotSupportedError", "Failed to execute 'start' on 'MediaRecorder': The MediaRecorder cannot start because there are no audio or video tracks available.");
      s.id = N.recordStart(video ? video[I].node : null, audio ? audio[I].node : null, video ? video[I].rate : 30, s.video, s.audio);
      if (!wants.length) s.type = video ? "video/webm;codecs=vp8" + (audio ? ",opus" : "") : "audio/webm;codecs=opus";
      s.state = "recording";
      s.started = G.performance.now();
      const tracks = [video, audio].filter(Boolean);
      const over = () => { if (tracks.every((t) => t[I].ended)) this.stop(); };
      for (const t of tracks) t[I].users.add(over);
      s.end = () => { for (const t of tracks) t[I].users.delete(over); };
      G.setTimeout(() => fire(this, new Event("start")), 0);
      if (slice !== undefined && +slice >= 0) s.timer = G.setInterval(() => { if (s.state === "recording") part(this, false); }, Math.max(+slice, 100));
    }
    stop() {
      const s = this[I];
      if (s.state === "inactive") return;
      s.state = "inactive";
      part(this, true);
    }
    pause() { change(this, "pause", "paused"); }
    resume() { change(this, "resume", "recording"); }
    requestData() {
      if (this[I].state === "inactive") throw wrong(this, "requestData");
      part(this, false);
    }
  }
  defineHandlers(MediaRecorder.prototype, ["start", "stop", "dataavailable", "pause", "resume", "error"]);
  const wrong = (r, what) => domError("InvalidStateError", "Failed to execute '" + what + "' on 'MediaRecorder': The MediaRecorder's state is '" + r[I].state + "'.");
  const change = (r, what, state) => {
    const s = r[I];
    if (s.state === "inactive") throw wrong(r, what);
    if (s.state === state) return;
    s.state = state;
    N.recordPause(s.id, state === "paused");
    G.setTimeout(() => fire(r, new Event(what)), 0);
  };
  // ask for what there is, and wait for the encoder to hand it over
  const part = (r, last) => {
    const s = r[I];
    N.recordPart(s.id, last);
    if (last) {
      G.clearInterval(s.timer);
      s.end();
    }
    s.parts.push(last);
    if (s.parts.length === 1) G.setTimeout(() => wait(r, s.id), 0);
  };
  const wait = (r, id) => {
    const s = r[I];
    const got = N.recordTake(id);
    if (got === null) return void G.setTimeout(() => wait(r, id), 5);
    if (typeof got === "string") {
      // it failed
      s.parts = [];
      s.state = "inactive";
      G.clearInterval(s.timer);
      s.end();
      const e = new Event("error");
      Object.defineProperty(e, "error", { value: domError("UnknownError", got), enumerable: true });
      fire(r, e);
      return void fire(r, new Event("stop"));
    }
    const last = s.parts.shift();
    if (s.parts.length) G.setTimeout(() => wait(r, id), 0);
    fire(r, new BlobEvent("dataavailable", { data: new Blob([got], { type: s.type }), timecode: G.performance.now() - s.started }));
    if (last) fire(r, new Event("stop"));
  };

  return {
    classes: { MediaStream, MediaStreamTrack, CanvasCaptureMediaStreamTrack, MediaRecorder, BlobEvent },
    canvas(el, rate) {
      if (rate !== undefined && !(+rate >= 0)) throw domError("NotSupportedError", "Failed to execute 'captureStream' on 'HTMLCanvasElement': The given frame rate is not supported.");
      N.recordable(el, "'captureStream' on 'HTMLCanvasElement': Canvas is not origin-clean.");
      return new MediaStream([track(CanvasCaptureMediaStreamTrack, "video", el, +rate || 30)]);
    },
    element(el) {
      N.recordable(el, "'captureStream' on 'HTMLMediaElement': Cannot capture from element with cross-origin data");
      const tracks = [track(MediaStreamTrack, "audio", el, 0)];
      if (el instanceof G.HTMLVideoElement) tracks.unshift(track(MediaStreamTrack, "video", el, 30));
      el.addEventListener("ended", () => { for (const t of tracks) if (end(t)) fire(t, new Event("ended")); }, { once: true });
      return new MediaStream(tracks);
    },
  };
}
