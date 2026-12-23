// Runs before a page's own scripts when Chromium has no display (see
// `ask_without_display` in cdp.rs). All it can do is have the shell ask the
// user: what holds is Chromium's setting for the site, which only the shell
// changes, and the page's call then goes on to Chromium as it was.
((token) => {
  if (window !== top || !isSecureContext) return;
  const debug = console.debug.bind(console);
  const ask = (name) => debug(`${token}|ask|${name}`);
  const permissions = navigator.permissions;
  const decided = async (descriptor, name) => {
    const status = await permissions.query(descriptor);
    if (status.state !== 'prompt') return;
    await new Promise((resolve) => {
      status.onchange = resolve;
      ask(name);
    });
  };
  // `later` is what the call returns: a promise, or nothing
  const wrap = (object, method, descriptor, name, needed = () => true, later = (p) => p) => {
    if (!object?.[method]) return;
    object[method] = new Proxy(object[method], {
      apply: (f, self, args) =>
        needed(args) ? later(decided(descriptor, name).then(() => f.apply(self, args)))
          : f.apply(self, args),
    });
  };
  const nothing = () => {};
  const place = { name: 'geolocation' };
  const geo = window.Geolocation?.prototype;
  wrap(geo, 'getCurrentPosition', place, 'location', undefined, nothing);
  // (a watch has a number at once, by which it can be ended)
  if (geo) {
    const { watchPosition, clearWatch } = geo;
    const watches = new Map();
    let last = 1e9;
    geo.watchPosition = new Proxy(watchPosition, {
      apply(f, self, args) {
        const id = ++last;
        watches.set(id, null);
        decided(place, 'location').then(() => {
          if (watches.has(id)) watches.set(id, f.apply(self, args));
        });
        return id;
      },
    });
    geo.clearWatch = new Proxy(clearWatch, {
      apply(f, self, [id]) {
        const real = watches.get(id);
        watches.delete(id);
        if (real != null) f.call(self, real);
      },
    });
  }
  wrap(window.Notification, 'requestPermission', { name: 'notifications' }, 'notifications');
  const clipboard = window.Clipboard?.prototype;
  for (const method of ['read', 'readText'])
    wrap(clipboard, method, { name: 'clipboard-read' }, 'clipboard',
      () => navigator.userActivation.isActive);
  wrap(window.Navigator?.prototype, 'requestMIDIAccess', { name: 'midi', sysex: true }, 'midi',
    ([options]) => options?.sysex);
})
