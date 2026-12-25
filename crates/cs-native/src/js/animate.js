// `element.animate()` and the objects around it, for the native engine.
// Compiled on first use (see `animate_code` in mod.rs). The times are kept
// in Rust (css_anim.rs); this file reads keyframes and timing and is the
// interface to them.

function installAnimations(N, G, D) {
  "use strict";
  const { I, hidden, define, domError, illegal, fire, Event, EventTarget, Element, defineHandlers } = D;

  // the animations the engine runs, to tell them when they finish
  const live = new Map();
  const names = new WeakMap(); // element -> the Animations on it

  const OWN = new Set(["offset", "easing", "composite"]);
  // `cssFloat`, `backgroundColor` -> `float`, `background-color`
  const cssName = (k) => {
    if (k.startsWith("--")) return k;
    if (k === "cssFloat") return "float";
    if (k === "cssOffset") return "offset";
    return k.replace(/[A-Z]/g, (c) => "-" + c.toLowerCase());
  };

  const offsetOf = (v) => {
    if (v === null || v === undefined) return null;
    const n = +v;
    if (!(n >= 0 && n <= 1)) throw new TypeError("Failed to execute 'animate' on 'Element': Offsets must be null or in the range [0,1].");
    return n;
  };

  // both forms of keyframes: a list of objects, or an object of lists
  function readFrames(keyframes) {
    const out = [];
    if (keyframes === null || keyframes === undefined) return out;
    if (typeof keyframes !== "object") throw new TypeError("Failed to execute 'animate' on 'Element': Keyframes must be an object.");
    const one = (values, offset, easing) => {
      const f = { offset, easing: easing === undefined ? "linear" : String(easing), values };
      out.push(f);
      return f;
    };
    if (typeof keyframes[Symbol.iterator] === "function") {
      for (const k of keyframes) {
        if (out.length >= 256) break;
        const values = Object.create(null);
        for (const p in k) if (!OWN.has(p) && k[p] !== undefined) values[p] = String(k[p]);
        one(values, offsetOf(k && k.offset), k && k.easing);
      }
    } else {
      const lists = Object.create(null);
      for (const p in keyframes) {
        if (!OWN.has(p)) lists[p] = [].concat(keyframes[p]).slice(0, 256);
      }
      const offsets = [].concat(keyframes.offset === undefined ? [] : keyframes.offset);
      const easings = [].concat(keyframes.easing === undefined ? [] : keyframes.easing);
      // each property's values are spread over 0..1 by themselves
      const at = new Map();
      for (const p in lists) {
        const n = lists[p].length;
        lists[p].forEach((v, i) => {
          const o = n === 1 ? 1 : i / (n - 1);
          let values = at.get(o);
          if (!values) at.set(o, (values = Object.create(null)));
          values[p] = String(v);
        });
      }
      [...at.keys()].sort((a, b) => a - b).forEach((o, i) => {
        const given = offsetOf(offsets[i]);
        one(at.get(o), given === null ? o : given, easings.length ? easings[i % easings.length] : undefined);
      });
    }
    // missing offsets are spread between the ones given
    if (out.length) {
      let last = -Infinity;
      for (const f of out) {
        if (f.offset === null) continue;
        if (f.offset < last) throw new TypeError("Failed to execute 'animate' on 'Element': Offsets must be monotonically non-decreasing.");
        last = f.offset;
      }
      const n = out.length;
      if (out[n - 1].offset === null) out[n - 1].offset = 1;
      if (n > 1 && out[0].offset === null) out[0].offset = 0;
      for (let i = 0; i < n; ) {
        if (out[i].offset !== null) { i++; continue; }
        let j = i;
        while (out[j].offset === null) j++;
        const a = out[i - 1].offset, b = out[j].offset;
        for (let k = i; k < j; k++) out[k].offset = a + (b - a) * (k - i + 1) / (j - i + 1);
        i = j;
      }
    }
    return out;
  }

  function readTiming(options) {
    const t = { delay: 0, duration: 0, iterations: 1, direction: "normal", fill: "auto", easing: "linear", endDelay: 0, iterationStart: 0 };
    if (typeof options === "number") t.duration = options;
    else if (options && typeof options === "object") {
      for (const k of Object.keys(t)) if (options[k] !== undefined) t[k] = options[k];
    }
    t.delay = +t.delay;
    t.iterations = +t.iterations;
    if (t.duration === "auto") t.duration = 0;
    t.duration = +t.duration;
    const bad = (what) => new TypeError("Failed to execute 'animate' on 'Element': " + what);
    if (!(t.duration >= 0)) throw bad("duration must be non-negative or auto.");
    if (!(t.iterations >= 0)) throw bad("iterations must be non-negative.");
    if (!isFinite(t.delay)) throw bad("delay must be finite.");
    t.direction = String(t.direction);
    if (!["normal", "reverse", "alternate", "alternate-reverse"].includes(t.direction)) throw bad("unknown direction.");
    t.fill = String(t.fill);
    if (!["none", "forwards", "backwards", "both", "auto"].includes(t.fill)) throw bad("unknown fill mode.");
    t.easing = String(t.easing);
    if (!N.easing(t.easing)) throw bad("'" + t.easing + "' is not a valid value for easing.");
    return t;
  }

  class KeyframeEffect {
    constructor(target, keyframes, options) {
      const pseudo = options && typeof options === "object" && options.pseudoElement ? String(options.pseudoElement) : null;
      hidden(this, I, { target: target || null, pseudo, frames: readFrames(keyframes), timing: readTiming(options), animation: null });
    }
    get target() { return this[I].target; }
    get pseudoElement() { return this[I].pseudo; }
    get composite() { return "replace"; }
    getKeyframes() {
      return this[I].frames.map((f) => Object.assign({ offset: f.offset, computedOffset: f.offset, easing: f.easing, composite: "auto" }, f.values));
    }
    setKeyframes(k) {
      this[I].frames = readFrames(k);
      restart(this[I].animation);
    }
    getTiming() { return Object.assign({}, this[I].timing); }
    updateTiming(o) {
      this[I].timing = readTiming(Object.assign({}, this[I].timing, o));
      restart(this[I].animation);
    }
    getComputedTiming() {
      const t = this[I].timing;
      const active = t.duration * t.iterations || 0;
      const a = this[I].animation;
      const local = a ? a.currentTime : null;
      let progress = null, iteration = null;
      if (local !== null) {
        const forwards = t.fill === "forwards" || t.fill === "both";
        const backwards = t.fill === "backwards" || t.fill === "both";
        let overall = null;
        if (local < t.delay) overall = backwards ? 0 : null;
        else if (local >= t.delay + active) overall = forwards ? t.iterations : null;
        else overall = (local - t.delay) / t.duration;
        if (overall !== null) {
          iteration = Math.floor(overall);
          progress = overall - iteration;
          if (progress === 0 && overall > 0 && local >= t.delay + active) { iteration -= 1; progress = 1; }
        }
      }
      return Object.assign({}, t, { fill: t.fill === "auto" ? "none" : t.fill, activeDuration: active, endTime: Math.max(0, t.delay + active + t.endDelay), localTime: local, progress, currentIteration: iteration });
    }
  }

  class AnimationPlaybackEvent extends Event {
    constructor(type, init) {
      super(type, init);
      this[I].currentTime = init && init.currentTime !== undefined ? init.currentTime : null;
      this[I].timelineTime = init && init.timelineTime !== undefined ? init.timelineTime : null;
    }
    get currentTime() { return this[I].currentTime; }
    get timelineTime() { return this[I].timelineTime; }
  }

  // add the animation to the engine
  function start(a) {
    const s = a[I];
    const e = s.effect && s.effect[I];
    if (!e || !e.target) return null;
    const t = e.timing;
    const offsets = [], styles = [], easings = [];
    for (const f of e.frames) {
      offsets.push(f.offset);
      let css = "";
      for (const k in f.values) css += cssName(k) + ":" + f.values[k] + ";";
      styles.push(css);
      easings.push(f.easing);
    }
    s.id = N.animate(e.target, e.pseudo, offsets, styles, easings, t.delay, t.duration, t.iterations, t.direction, t.fill, t.easing);
    if (s.id === null) return null;
    live.set(s.id, a);
    if (s.rate !== 1) N.animSet(s.id, "rate", s.rate);
    let on = names.get(e.target);
    if (!on) names.set(e.target, (on = new Set()));
    on.add(a);
    return s.id;
  }

  // [state, currentTime, rate], adding it to the engine again if it was
  // dropped there
  function stateOf(a) {
    const s = a[I];
    if (s.id === null) return null;
    return N.animGet(s.id);
  }

  function control(a, op, value) {
    const s = a[I];
    if (s.id === null || !N.animSet(s.id, op, value === undefined ? 0 : value)) {
      // never started, or dropped after it finished
      if (start(a) === null) return;
      N.animSet(s.id, op, value === undefined ? 0 : value);
    }
    live.set(s.id, a);
  }

  function restart(a) {
    if (!a || a[I].id === null) return;
    const was = stateOf(a);
    N.animSet(a[I].id, "drop", 0);
    live.delete(a[I].id);
    a[I].id = null;
    if (start(a) === null || !was) return;
    if (was[1] !== null) N.animSet(a[I].id, "time", was[1]);
    if (was[0] === "paused") N.animSet(a[I].id, "pause", 0);
    if (was[0] === "idle") N.animSet(a[I].id, "cancel", 0);
  }

  function promise(a) {
    const s = a[I];
    if (!s.finished) {
      s.finished = new Promise((resolve, reject) => { s.resolve = resolve; s.reject = reject; });
      s.finished.catch(() => {});
    }
    return s.finished;
  }

  function finished(a) {
    const s = a[I];
    promise(a);
    if (s.done) return;
    s.done = true;
    s.resolve(a);
    const now = N.now();
    fire(a, new AnimationPlaybackEvent("finish", { currentTime: a.currentTime, timelineTime: now }));
  }

  // a new promise once it plays again
  function replay(a) {
    const s = a[I];
    if (s.done) {
      s.done = false;
      s.finished = null;
    }
  }

  class Animation extends EventTarget {
    constructor(effect = null, timeline) {
      super();
      hidden(this, I, { effect, id: null, rate: 1, finished: null, resolve: null, reject: null, done: false, name: "", timeline });
      if (effect) effect[I].animation = this;
    }
    get effect() { return this[I].effect; }
    set effect(e) {
      this[I].effect = e;
      if (e) e[I].animation = this;
      restart(this);
    }
    get id() { return this[I].name; }
    set id(v) { this[I].name = String(v); }
    get timeline() { return this[I].timeline || G.document.timeline; }
    get playState() {
      const s = stateOf(this);
      return s ? s[0] : this[I].done ? "finished" : "idle";
    }
    get replaceState() { return "active"; }
    get pending() { return false; }
    get ready() { return Promise.resolve(this); }
    get finished() { return promise(this); }
    get currentTime() {
      const s = stateOf(this);
      if (s) return s[1];
      return this[I].done && this[I].effect ? this[I].effect[I].timing.delay + this[I].effect[I].timing.duration * this[I].effect[I].timing.iterations : null;
    }
    set currentTime(v) {
      if (v === null) return;
      replay(this);
      control(this, "time", +v);
    }
    get startTime() {
      const s = stateOf(this);
      return s && s[0] === "running" && s[2] ? N.now() - s[1] / s[2] : null;
    }
    set startTime(v) {
      if (v === null) return this.pause();
      replay(this);
      control(this, "time", (N.now() - +v) * this[I].rate);
    }
    get playbackRate() { return this[I].rate; }
    set playbackRate(v) {
      this[I].rate = +v;
      if (this[I].id !== null) control(this, "rate", +v);
    }
    updatePlaybackRate(v) { this.playbackRate = v; }
    play() {
      replay(this);
      if (this[I].id === null) start(this);
      else control(this, "play");
    }
    pause() {
      replay(this);
      control(this, "pause");
    }
    reverse() {
      replay(this);
      this[I].rate = -this[I].rate;
      if (this[I].id === null) start(this);
      else control(this, "rate", this[I].rate);
      control(this, "play");
    }
    finish() {
      const e = this[I].effect && this[I].effect[I];
      if (this[I].rate === 0 || (e && this[I].rate > 0 && !isFinite(e.timing.duration * e.timing.iterations))) {
        throw domError("InvalidStateError", "Failed to execute 'finish' on 'Animation': Cannot finish Animation with a playbackRate of 0 or an infinite end.");
      }
      control(this, "finish");
    }
    cancel() {
      const s = this[I];
      if (this.playState === "idle") return;
      if (s.id !== null) N.animSet(s.id, "cancel", 0);
      live.delete(s.id);
      if (s.finished && !s.done) s.reject(domError("AbortError", "The user aborted a request."));
      s.finished = null;
      s.done = false;
      fire(this, new AnimationPlaybackEvent("cancel", { currentTime: null, timelineTime: N.now() }));
    }
    persist() {}
    // write what it shows now into the element's style
    commitStyles() {
      const e = this[I].effect && this[I].effect[I];
      if (!e || !e.target || e.pseudo || !e.frames.length) throw domError("NoModificationAllowedError", "Failed to execute 'commitStyles' on 'Animation': there is nothing to commit.");
      const c = this[I].effect.getComputedTiming();
      let p = c.progress;
      if (p === null) return;
      if (e.timing.direction === "reverse" || (e.timing.direction.startsWith("alternate") && ((c.currentIteration % 2 === 1) !== (e.timing.direction === "alternate-reverse")))) p = 1 - p;
      // the keyframe nearest to where it is
      const best = new Map();
      for (const f of e.frames) {
        for (const k in f.values) {
          const d = Math.abs(f.offset - p);
          if (!best.has(k) || d <= best.get(k)[0]) best.set(k, [d, f.values[k]]);
        }
      }
      for (const [k, [, v]] of best) e.target.style.setProperty(cssName(k), v);
    }
  }
  defineHandlers(Animation.prototype, ["finish", "cancel", "remove"]);

  const animationsOf = (el, subtree) =>
    N.animList(el, subtree).map((id) => live.get(id)).filter((a) => a);

  for (const [k, v] of Object.entries({ Animation, KeyframeEffect, AnimationPlaybackEvent })) {
    Object.defineProperty(G, k, { value: v, writable: true, configurable: true });
  }

  return {
    animate(el, keyframes, options) {
      const effect = new KeyframeEffect(el, keyframes, options);
      const a = new Animation(effect);
      if (options && typeof options === "object" && options.id !== undefined) a.id = options.id;
      start(a);
      return a;
    },
    animationsOf,
    hooks: {
      done(id) {
        const a = live.get(id);
        if (!a) return;
        const e = a[I].effect && a[I].effect[I];
        // one that leaves nothing behind need not be kept
        const fill = e && e.timing.fill;
        if (fill !== "forwards" && fill !== "both") live.delete(id);
        finished(a);
      },
    },
  };
}
