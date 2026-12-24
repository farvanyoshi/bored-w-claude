// Media Source Extensions for the native engine. Compiled together with
// dom.js (see `dom_code` in mod.rs), which calls `installMediaSource` when
// a page first uses them. The media is kept by Rust (media/source.rs).

function installMediaSource(N, G, D) {
  "use strict";
  const { I, hidden, domError, illegal, fire, Event, EventTarget, defineHandlers, ranges } = D;
  const later = (f) => G.setTimeout(f, 0);
  const state = (what, C, why) => domError("InvalidStateError", "Failed to " + what + " on '" + C + "': " + why);

  const supported = (type) => /^\s*(audio|video)\/(webm|mp4)\s*;/i.test(type) && N.mediaCan(type) === "probably";

  class SourceBufferList extends EventTarget {
    constructor() { super(); illegal(); }
    get length() { return this[I].length; }
    [Symbol.iterator]() { return this[I][Symbol.iterator](); }
  }
  defineHandlers(SourceBufferList.prototype, ["addsourcebuffer", "removesourcebuffer"]);
  // `list[0]`: as many getters as there can be buffers
  for (let i = 0; i < 16; i++) Object.defineProperty(SourceBufferList.prototype, i, { get() { return this[I][i]; }, configurable: true });
  const list = () => {
    const l = Object.create(SourceBufferList.prototype);
    hidden(l, I, []);
    return l;
  };
  const add = (l, b) => { l[I].push(b); later(() => fire(l, new Event("addsourcebuffer"))); };
  const drop = (l, b) => {
    const i = l[I].indexOf(b);
    if (i < 0) return;
    l[I].splice(i, 1);
    later(() => fire(l, new Event("removesourcebuffer")));
  };

  // `b` can change: it is part of an open source and not at work
  const idle = (b, what) => {
    const s = b[I];
    if (!s.ms) throw state(what, "SourceBuffer", "This SourceBuffer has been removed from the parent media source.");
    if (s.updating) throw state(what, "SourceBuffer", "This SourceBuffer is still processing an 'appendBuffer' or 'remove' operation.");
  };
  const tell = (b, what, x, y) => N.sourceDo(b[I].ms[I].id, b[I].id, what, x, y);
  // it is changed after all has come: more comes
  const reopen = (ms) => {
    const s = ms[I];
    if (s.state !== "ended") return;
    s.state = "open";
    N.sourceDo(s.id, null, "ended", 0);
    later(() => fire(ms, new Event("sourceopen")));
  };
  // do `work` a little later, with the events around it
  const update = (b, work) => {
    const s = b[I], turn = ++s.turn;
    s.updating = true;
    later(() => { if (turn === s.turn) fire(b, new Event("updatestart")); });
    later(() => {
      if (turn !== s.turn) return;
      const why = work();
      s.updating = false;
      if (why !== null) {
        fire(b, new Event("error"));
        fire(b, new Event("updateend"));
        if (s.ms) finish(s.ms, "decode", why);
        return;
      }
      fire(b, new Event("update"));
      fire(b, new Event("updateend"));
    });
  };
  const stop = (b) => {
    const s = b[I];
    if (!s.updating) return;
    s.updating = false;
    s.turn++;
    later(() => { fire(b, new Event("abort")); fire(b, new Event("updateend")); });
  };
  const time = (v, what) => {
    v = +v;
    if (!isFinite(v)) throw new TypeError("Failed to set the '" + what + "' property on 'SourceBuffer': The provided double value is non-finite.");
    return v;
  };

  class SourceBuffer extends EventTarget {
    constructor() { super(); illegal(); }
    get updating() { return this[I].updating; }
    get mode() { return this[I].mode; }
    set mode(v) {
      if (v !== "segments" && v !== "sequence") return;
      idle(this, "set the 'mode' property");
      reopen(this[I].ms);
      this[I].mode = v;
      tell(this, "sequence", v === "sequence" ? 1 : 0);
    }
    get buffered() {
      const s = this[I];
      if (!s.ms) throw state("read the 'buffered' property", "SourceBuffer", "This SourceBuffer has been removed from the parent media source.");
      return ranges(N.sourceGet(s.ms[I].id, s.id, "buffered"));
    }
    get timestampOffset() { return this[I].ms ? N.sourceGet(this[I].ms[I].id, this[I].id, "offset") : 0; }
    set timestampOffset(v) {
      v = time(v, "timestampOffset");
      idle(this, "set the 'timestampOffset' property");
      reopen(this[I].ms);
      tell(this, "offset", v);
    }
    get appendWindowStart() { return this[I].from; }
    set appendWindowStart(v) {
      v = time(v, "appendWindowStart");
      idle(this, "set the 'appendWindowStart' property");
      if (v < 0 || v >= this[I].to) throw new TypeError("Failed to set the 'appendWindowStart' property on 'SourceBuffer': The value provided (" + v + ") is outside the range [0, " + this[I].to + ").");
      this[I].from = v;
      tell(this, "window", v, this[I].to);
    }
    get appendWindowEnd() { return this[I].to; }
    set appendWindowEnd(v) {
      v = +v;
      idle(this, "set the 'appendWindowEnd' property");
      if (!(v > this[I].from)) throw new TypeError("Failed to set the 'appendWindowEnd' property on 'SourceBuffer': The value provided (" + v + ") is not greater than the minimum bound (" + this[I].from + ").");
      this[I].to = v;
      tell(this, "window", this[I].from, v);
    }
    get audioTracks() { return []; }
    get videoTracks() { return []; }
    get textTracks() { return []; }
    appendBuffer(data) {
      const view = ArrayBuffer.isView(data);
      if (!view && !(data instanceof ArrayBuffer)) throw new TypeError("Failed to execute 'appendBuffer' on 'SourceBuffer': parameter 1 is not of type 'ArrayBuffer'.");
      idle(this, "execute 'appendBuffer'");
      const s = this[I], ms = s.ms;
      reopen(ms);
      if (!N.sourceRoom(ms[I].id, data.byteLength)) throw domError("QuotaExceededError", "Failed to execute 'appendBuffer' on 'SourceBuffer': The SourceBuffer is full, and cannot free space to append additional buffers.");
      // (the page may change it before its turn comes)
      const bytes = view ? new Uint8Array(data.buffer, data.byteOffset, data.byteLength).slice() : data.slice(0);
      update(this, () => N.sourceAppend(ms[I].id, s.id, bytes));
    }
    abort() {
      const s = this[I];
      if (!s.ms) throw state("execute 'abort'", "SourceBuffer", "This SourceBuffer has been removed from the parent media source.");
      if (s.ms[I].state !== "open") throw state("execute 'abort'", "SourceBuffer", "The parent media source is not open.");
      if (s.updating && s.removing) throw state("execute 'abort'", "SourceBuffer", "Aborting asynchronous remove() operation is disallowed.");
      stop(this);
      tell(this, "abort");
      s.from = 0;
      s.to = Infinity;
      tell(this, "window", 0, Infinity);
    }
    remove(from, to) {
      from = +from;
      to = +to;
      idle(this, "execute 'remove'");
      const s = this[I], ms = s.ms, d = ms.duration;
      if (!(from >= 0 && from <= d)) throw new TypeError("Failed to execute 'remove' on 'SourceBuffer': The start provided (" + from + ") is outside the range [0, " + d + "].");
      if (!(to > from)) throw new TypeError("Failed to execute 'remove' on 'SourceBuffer': The end value provided (" + to + ") must be greater than the start value provided (" + from + ").");
      reopen(ms);
      s.removing = true;
      update(this, () => { s.removing = false; tell(this, "remove", from, to); return null; });
    }
    changeType(type) {
      type = String(type);
      if (!type) throw new TypeError("Failed to execute 'changeType' on 'SourceBuffer': The type provided is empty.");
      idle(this, "execute 'changeType'");
      if (!supported(type)) throw domError("NotSupportedError", "Failed to execute 'changeType' on 'SourceBuffer': The type provided ('" + type + "') is not supported.");
      reopen(this[I].ms);
      tell(this, "abort");
    }
  }
  defineHandlers(SourceBuffer.prototype, ["updatestart", "update", "updateend", "error", "abort"]);

  // all has come, or `error`: it can't go on
  const finish = (ms, error, why) => {
    const s = ms[I];
    s.state = "ended";
    later(() => fire(ms, new Event("sourceended")));
    if (error === undefined) N.sourceDo(s.id, null, "ended", 1);
    else N.sourceFail(s.id, error === "network", why || "the page has ended it: " + error);
  };
  const open = (ms, what) => {
    if (ms[I].state !== "open") throw state(what, "MediaSource", "The MediaSource's readyState is not 'open'.");
    if (ms[I].buffers[I].some((b) => b[I].updating)) throw state(what, "MediaSource", "The 'updating' attribute is true on one or more of this MediaSource's SourceBuffers.");
  };

  class MediaSource extends EventTarget {
    constructor() {
      super();
      hidden(this, I, { id: N.sourceNew(), state: "closed", buffers: list(), active: list(), live: null });
    }
    static isTypeSupported(type) { return supported(String(type)); }
    static get canConstructInDedicatedWorker() { return false; }
    get readyState() { return this[I].state; }
    get sourceBuffers() { return this[I].buffers; }
    get activeSourceBuffers() { return this[I].active; }
    get duration() { return this[I].state === "closed" ? NaN : N.sourceGet(this[I].id, null, "duration"); }
    set duration(v) {
      v = +v;
      if (!(v >= 0)) throw new TypeError("Failed to set the 'duration' property on 'MediaSource': The value provided (" + v + ") is not valid.");
      open(this, "set the 'duration' property");
      if (v < N.sourceGet(this[I].id, null, "end") - 0.001) throw state("set the 'duration' property", "MediaSource", "Setting duration below highest presentation timestamp of any buffered coded frames is disallowed. Instead, first do asynchronous remove(newDuration, oldDuration) on all sourceBuffers, where newDuration < oldDuration.");
      N.sourceDo(this[I].id, null, "duration", v);
    }
    addSourceBuffer(type) {
      type = String(type);
      const s = this[I];
      if (!type) throw new TypeError("Failed to execute 'addSourceBuffer' on 'MediaSource': The type provided is empty.");
      if (!supported(type)) throw domError("NotSupportedError", "Failed to execute 'addSourceBuffer' on 'MediaSource': The type provided ('" + type + "') is unsupported.");
      if (s.state !== "open") throw state("execute 'addSourceBuffer'", "MediaSource", "The MediaSource's readyState is not 'open'.");
      const id = N.sourceAdd(s.id);
      if (id === null) throw domError("QuotaExceededError", "Failed to execute 'addSourceBuffer' on 'MediaSource': This MediaSource has reached the limit of SourceBuffer objects it can handle. No additional SourceBuffer objects may be added.");
      const b = Object.create(SourceBuffer.prototype);
      hidden(b, I, { ms: this, id, mode: "segments", from: 0, to: Infinity, updating: false, removing: false, turn: 0 });
      add(s.buffers, b);
      add(s.active, b);
      return b;
    }
    removeSourceBuffer(b) {
      const s = this[I];
      if (!s.buffers[I].includes(b)) throw domError("NotFoundError", "Failed to execute 'removeSourceBuffer' on 'MediaSource': The SourceBuffer provided is not contained in this MediaSource.");
      stop(b);
      N.sourceDo(s.id, b[I].id, "drop");
      b[I].ms = null;
      drop(s.active, b);
      drop(s.buffers, b);
    }
    endOfStream(error = undefined) {
      if (error !== undefined && error !== "network" && error !== "decode") throw new TypeError("Failed to execute 'endOfStream' on 'MediaSource': The provided value '" + error + "' is not a valid enum value of type EndOfStreamError.");
      open(this, "execute 'endOfStream'");
      finish(this, error);
    }
    setLiveSeekableRange(from, to) {
      open(this, "execute 'setLiveSeekableRange'");
      if (!(from >= 0 && from <= to)) throw new TypeError("Failed to execute 'setLiveSeekableRange' on 'MediaSource': The range is not valid.");
      this[I].live = [+from, +to];
    }
    clearLiveSeekableRange() {
      open(this, "execute 'clearLiveSeekableRange'");
      this[I].live = null;
    }
  }
  defineHandlers(MediaSource.prototype, ["sourceopen", "sourceended", "sourceclose"]);

  const all = new Map(); // those with an address, by number
  const playing = new WeakMap(); // by element
  return {
    classes: { MediaSource, SourceBuffer, SourceBufferList },
    is: (o) => o instanceof MediaSource,
    url(ms) {
      all.set(ms[I].id, ms);
      if (all.size > 100) all.delete(all.keys().next().value);
      return N.sourceUrl(ms[I].id);
    },
    // `el` begins to play the source `id`
    opened(el, id) {
      const ms = all.get(id);
      if (!ms) return;
      playing.set(el, ms);
      ms[I].state = "open";
      fire(ms, new Event("sourceopen"));
    },
    // `el` has something else to play
    closed(el) {
      const ms = playing.get(el);
      if (!ms) return;
      playing.delete(el);
      const s = ms[I];
      s.state = "closed";
      for (const b of [...s.buffers[I]]) {
        stop(b);
        b[I].ms = null;
        drop(s.active, b);
        drop(s.buffers, b);
      }
      fire(ms, new Event("sourceclose"));
    },
    // what can be sought in a live stream
    seekable(el, buffered) {
      const live = playing.get(el)?.[I].live, n = buffered.length;
      if (!live) return n ? [0, buffered[n - 1]] : [];
      return n ? [Math.min(live[0], buffered[0]), Math.max(live[1], buffered[n - 1])] : live;
    },
  };
}
