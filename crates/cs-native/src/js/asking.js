// What a page asks the user for, for the native engine: its dialogs,
// location, notifications, cameras, and the files of a form. Compiled
// together with dom.js (see `dom_code` in mod.rs), which calls
// `installAsking` once per page.
//
// Nothing here decides: what a page may do is looked up in Rust every time
// (js/asking.rs), and only the user's answer changes it.

function installAsking(N, G, D) {
  "use strict";
  const { I, hidden, define, domError, illegal, fire, Event, EventTarget, defineHandlers, makeFile } = D;
  const fn = (f, what) => {
    if (typeof f !== "function") throw new TypeError(what + " is not a function.");
    return f;
  };
  const optional = (f, what) => (f === undefined || f === null ? null : fn(f, what));
  const later = (f, ...args) => G.setTimeout(() => f(...args), 0);

  // questions the user has yet to answer: name -> what waits for it
  const waiting = new Map();
  // call `then` with "granted", "denied" or "prompt" (not asked after all)
  const ask = (name, then) => {
    const state = N.permission(name);
    if (state !== "prompt") return void then(state);
    const list = waiting.get(name);
    if (list) return void list.push(then);
    waiting.set(name, [then]);
    N.askPermission(name);
  };

  // ------------------------------------------------------------ permissions

  const NAMES = { geolocation: "location", notifications: "notifications", push: "notifications" };
  const REFUSED = ["camera", "microphone", "clipboard-read", "clipboard-write", "midi", "background-sync", "persistent-storage", "storage-access", "accelerometer", "gyroscope", "magnetometer", "screen-wake-lock", "display-capture"];
  const statuses = [];
  const stateOf = (name) => (NAMES[name] ? N.permission(NAMES[name]) : "denied");
  class PermissionStatus extends EventTarget {
    constructor() { illegal(); }
    get name() { return this[I].name; }
    get state() { return this[I].state; }
  }
  defineHandlers(PermissionStatus.prototype, ["change"]);
  class Permissions {
    constructor() { illegal(); }
    query(descriptor) {
      return new Promise((resolve) => {
        const name = String((descriptor || {}).name);
        if (!NAMES[name] && !REFUSED.includes(name)) throw new TypeError("Failed to execute 'query' on 'Permissions': '" + name + "' is not a valid enum value of type PermissionName.");
        const s = Object.create(PermissionStatus.prototype);
        hidden(s, I, { name, state: stateOf(name) });
        if (NAMES[name]) {
          statuses.push(s);
          if (statuses.length > 64) statuses.shift();
        }
        resolve(s);
      });
    }
  }
  const changed = () => {
    for (const s of [...statuses]) {
      const state = stateOf(s[I].name);
      if (state === s[I].state) continue;
      s[I].state = state;
      fire(s, new Event("change"));
    }
  };

  // ------------------------------------------------------------ location

  class GeolocationCoordinates {
    constructor() { illegal(); }
    get latitude() { return this[I][0]; }
    get longitude() { return this[I][1]; }
    // (what the user wrote down is a town, not a measurement)
    get accuracy() { return 1000; }
    get altitude() { return null; }
    get altitudeAccuracy() { return null; }
    get heading() { return null; }
    get speed() { return null; }
    toJSON() {
      const { latitude, longitude, accuracy, altitude, altitudeAccuracy, heading, speed } = this;
      return { latitude, longitude, accuracy, altitude, altitudeAccuracy, heading, speed };
    }
  }
  class GeolocationPosition {
    constructor() { illegal(); }
    get coords() { return this[I].coords; }
    get timestamp() { return this[I].timestamp; }
    toJSON() { return { coords: this.coords.toJSON(), timestamp: this.timestamp }; }
  }
  class GeolocationPositionError {
    constructor() { illegal(); }
    get code() { return this[I].code; }
    get message() { return this[I].message; }
  }
  for (const [i, k] of ["PERMISSION_DENIED", "POSITION_UNAVAILABLE", "TIMEOUT"].entries()) {
    for (const o of [GeolocationPositionError, GeolocationPositionError.prototype]) Object.defineProperty(o, k, { value: i + 1, enumerable: true });
  }
  const locate = (success, failure) => {
    const fail = (code, message) => {
      if (!failure) return;
      const e = Object.create(GeolocationPositionError.prototype);
      hidden(e, I, { code, message });
      later(failure, e);
    };
    ask("location", (state) => {
      if (state !== "granted") return fail(1, N.secure() ? "User denied Geolocation" : "Only secure origins are allowed");
      const at = N.position();
      if (!at) return fail(2, "Position unavailable");
      const coords = Object.create(GeolocationCoordinates.prototype);
      hidden(coords, I, at);
      const p = Object.create(GeolocationPosition.prototype);
      hidden(p, I, { coords, timestamp: Date.now() });
      later(success, p);
    });
  };
  let watches = 0;
  const watching = new Set();
  class Geolocation {
    constructor() { illegal(); }
    getCurrentPosition(success, error) {
      locate(fn(success, "The success callback"), optional(error, "The error callback"));
    }
    // (the place never changes, so a watch hears of it once)
    watchPosition(success, error) {
      fn(success, "The success callback");
      optional(error, "The error callback");
      const id = ++watches;
      watching.add(id);
      const on = (f) => f && ((x) => watching.has(id) && f(x));
      locate(on(success), on(error));
      return id;
    }
    clearWatch(id) { watching.delete(+id); }
  }

  // ------------------------------------------------------------ notifications

  const permission = () => {
    const state = N.permission("notifications");
    return state === "prompt" ? "default" : state;
  };
  class Notification extends EventTarget {
    constructor(title, options) {
      if (arguments.length < 1) throw new TypeError("Failed to construct 'Notification': 1 argument required, but only 0 present.");
      super();
      const o = options === undefined || options === null ? {} : options;
      if (typeof o !== "object" && typeof o !== "function") throw new TypeError("Failed to construct 'Notification': The provided value is not of type 'NotificationOptions'.");
      const text = (k, or = "") => (o[k] === undefined ? or : String(o[k]));
      const own = { title: String(title), body: text("body"), tag: text("tag"), icon: text("icon"), lang: text("lang"), dir: text("dir", "auto"), data: o.data === undefined ? null : o.data, silent: o.silent === undefined ? null : !!o.silent, requireInteraction: !!o.requireInteraction };
      hidden(this, I, own);
      const granted = permission() === "granted";
      if (granted) N.notify(own.title, own.body);
      later(() => fire(this, new Event(granted ? "show" : "error")));
    }
    static get permission() { return permission(); }
    static get maxActions() { return 0; }
    static requestPermission(callback) {
      optional(callback, "The callback");
      return new Promise((resolve) => {
        const done = () => {
          const p = permission();
          if (callback) callback(p);
          resolve(p);
        };
        // (as in Firefox: no question out of the blue)
        if (N.permission("notifications") === "prompt" && !N.activated()) {
          N.log("warn", "Notification.requestPermission() works only right after a click or a key press.");
          return done();
        }
        ask("notifications", done);
      });
    }
    close() {
      if (this[I].closed) return;
      this[I].closed = true;
      later(() => fire(this, new Event("close")));
    }
  }
  for (const k of ["title", "body", "tag", "icon", "lang", "dir", "data", "silent", "requireInteraction"]) {
    Object.defineProperty(Notification.prototype, k, { get() { return this[I][k]; }, enumerable: true, configurable: true });
  }
  defineHandlers(Notification.prototype, ["click", "show", "error", "close"]);

  // ------------------------------------------------------------ cameras

  class MediaDevices extends EventTarget {
    constructor() { illegal(); }
    enumerateDevices() { return Promise.resolve([]); }
    getSupportedConstraints() { return {}; }
    getUserMedia(wants) {
      if (!wants || (!wants.audio && !wants.video)) return Promise.reject(new TypeError("Failed to execute 'getUserMedia' on 'MediaDevices': At least one of audio and video must be requested"));
      N.noDevices();
      return Promise.reject(domError("NotFoundError", "Requested device not found"));
    }
    getDisplayMedia() { return Promise.reject(domError("NotAllowedError", "Permission denied")); }
  }
  defineHandlers(MediaDevices.prototype, ["devicechange"]);

  const [permissions, geolocation, mediaDevices] = [Permissions, Geolocation, MediaDevices].map((C) => Object.create(C.prototype));
  define(G.Navigator.prototype, {
    get permissions() { return permissions; },
    get geolocation() { return geolocation; },
    get mediaDevices() { return N.secure() ? mediaDevices : undefined; },
  });

  // ------------------------------------------------------------ files

  class FileList {
    constructor() { illegal(); }
    item(i) { return this[i >>> 0] || null; }
  }
  FileList.prototype[Symbol.iterator] = Array.prototype.values;
  Object.defineProperty(FileList.prototype, Symbol.toStringTag, { value: "FileList", configurable: true });
  const lists = new WeakMap();
  const files = (input) => {
    const key = N.filesKey(input);
    const known = lists.get(input);
    if (known && known.key === key) return known.list;
    const list = Object.create(FileList.prototype);
    const all = key ? N.files(input) : [];
    all.forEach((f, i) => (list[i] = makeFile(f)));
    Object.defineProperty(list, "length", { value: all.length });
    lists.set(input, { key, list });
    return list;
  };

  // ------------------------------------------------------------ dialogs

  const text = (args, or) => (args.length && args[0] !== undefined ? String(args[0]) : or);
  const dialogs = {
    alert() { N.dialog(0, arguments.length ? String(arguments[0]) : "", ""); },
    confirm() { return N.dialog(1, text(arguments, ""), "") === true; },
    prompt(message, initial) { return N.dialog(2, text(arguments, ""), initial === undefined ? "" : String(initial)); },
  };

  return {
    dialogs,
    files,
    classes: { PermissionStatus, Permissions, Geolocation, GeolocationCoordinates, GeolocationPosition, GeolocationPositionError, Notification, FileList, MediaDevices },
    hooks: {
      permissionAnswered(name, allowed) {
        const list = waiting.get(name) || [];
        waiting.delete(name);
        for (const then of list) {
          try {
            then(allowed ? "granted" : "denied");
          } catch (e) {
            G.reportError ? G.reportError(e) : N.log("error", String(e));
          }
        }
        changed();
      },
      permissionsChanged: changed,
    },
  };
}
