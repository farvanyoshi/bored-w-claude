use super::*;

/// `req` and `done` turn requests and transactions into promises, the way
/// the libraries sites use do; `open` makes a version 1 database.
const PRELUDE: &str = r#"<!doctype html><script>
const req = (r) => new Promise((ok, no) => { r.onsuccess = () => ok(r.result); r.onerror = () => no(r.error); });
const done = (t) => new Promise((ok, no) => { t.oncomplete = () => ok('complete'); t.onabort = () => no(t.error ? t.error.name : 'abort'); });
const open = (name, version, upgrade) => new Promise((ok, no) => {
  const r = indexedDB.open(name, version);
  r.onupgradeneeded = (e) => upgrade && upgrade(r.result, e, r.transaction);
  r.onsuccess = () => ok(r.result);
  r.onerror = () => no(r.error);
});
const error = (f) => { try { f(); return 'ok'; } catch (e) { return e.name; } };
window.out = [];
const run = (f) => f().then(() => out.push('end'), (e) => out.push('failed: ' + (e && (e.stack || e.message || e.name) || e)));
</script>"#;

fn page(script: &str) -> H {
    let html = format!("{PRELUDE}<script>run(async () => {{ {script} }});</script>");
    let mut h = H::open(&[("index.html", &html)]);
    h.wait_js(
        "out.length > 0 && /^(end|failed)/.test(out[out.length - 1])",
        "true",
    );
    h
}

#[track_caller]
fn check(script: &str, want: &[&str]) {
    let mut h = page(script);
    let got = h.js("out.join('\\n')");
    let want = [want, &["end"]].concat().join("\n");
    assert_eq!(got, want, "console: {:?}", h.console());
}

const BOOKS: &str = r#"
const db = await open('lib', 1, (db) => {
  const s = db.createObjectStore('books', { keyPath: 'isbn' });
  s.createIndex('author', 'author');
  s.createIndex('tags', 'tags', { multiEntry: true });
  s.createIndex('title', 'title', { unique: true });
});
const seed = db.transaction('books', 'readwrite');
const s = seed.objectStore('books');
s.put({ isbn: 3, title: 'C', author: 'ann', tags: ['x', 'y'] });
s.put({ isbn: 1, title: 'A', author: 'bob', tags: ['y'] });
s.put({ isbn: 2, title: 'B', author: 'ann', tags: [] });
await done(seed);
const books = () => db.transaction('books').objectStore('books');
"#;

#[test]
fn stores_and_indexes_answer_queries() {
    check(
        &format!(
            "{BOOKS}
out.push((await req(books().get(2))).title);
out.push(String(await req(books().get(9))));
out.push((await req(books().getAllKeys())).join());
out.push((await req(books().getAll(IDBKeyRange.lowerBound(1, true), 1))).map((b) => b.title).join());
out.push(String(await req(books().count(IDBKeyRange.upperBound(2)))));
out.push((await req(books().index('author').getAll('ann'))).map((b) => b.isbn).join());
out.push(String(await req(books().index('author').getKey('bob'))));
out.push(String(await req(books().index('tags').count('y'))));
out.push((await req(books().index('title').get('C'))).isbn + '');
out.push([db.version, db.objectStoreNames.contains('books'), [...books().indexNames].join(), books().keyPath].join(' '));
out.push((await indexedDB.databases()).map((d) => d.name + d.version).join());
out.push(error(() => books().put({{ isbn: 4 }})));
out.push(error(() => books().get({{}})));
out.push(error(() => db.transaction('nothing')));
out.push(error(() => db.createObjectStore('late')));
"
        ),
        &[
            "B",
            "undefined",
            "1,2,3",
            "B",
            "2",
            "2,3",
            "1",
            "2",
            "3",
            "1 true author,tags,title isbn",
            "lib1",
            "ReadOnlyError",
            "DataError",
            "NotFoundError",
            "InvalidStateError",
        ],
    );
}

#[test]
fn cursors_walk_update_and_delete() {
    check(
        &format!(
            "{BOOKS}
const walk = (source, ...args) => new Promise((ok) => {{
  const seen = [];
  const r = source.openCursor(...args);
  r.onsuccess = () => {{
    const c = r.result;
    if (!c) return ok(seen.join(' '));
    seen.push(c.key + ':' + c.primaryKey);
    c.continue();
  }};
}});
out.push(await walk(books()));
out.push(await walk(books(), null, 'prev'));
out.push(await walk(books().index('author')));
out.push(await walk(books().index('author'), null, 'prev'));
out.push(await walk(books().index('author'), null, 'nextunique'));
out.push(await walk(books().index('author'), null, 'prevunique'));
out.push(await walk(books().index('tags'), 'y'));
const skip = books().openCursor();
let c = await req(skip);
c.advance(2);
c = await req(skip);
out.push(c.key + ' ' + c.value.title);
c.continue();
out.push(String(await req(skip)));
const w = db.transaction('books', 'readwrite');
const r = w.objectStore('books').openCursor();
r.onsuccess = () => {{
  const c = r.result;
  if (!c) return;
  if (c.key === 1) c.delete(); else c.update({{ ...c.value, title: c.value.title + '!' }});
  c.continue();
}};
await done(w);
out.push((await req(books().getAll())).map((b) => b.title).join());
"
        ),
        &[
            "1:1 2:2 3:3",
            "3:3 2:2 1:1",
            "ann:2 ann:3 bob:1",
            "bob:1 ann:3 ann:2",
            "ann:2 bob:1",
            "bob:1 ann:2",
            "y:1 y:3",
            "3 C",
            "null",
            "B!,C!",
        ],
    );
}

#[test]
fn failures_abort_the_transaction() {
    check(
        &format!(
            "{BOOKS}
// an unhandled error takes the whole transaction back
let w = db.transaction('books', 'readwrite');
w.objectStore('books').put({{ isbn: 4, title: 'D' }});
const bad = w.objectStore('books').add({{ isbn: 1, title: 'again' }});
const log = [];
w.onerror = (e) => log.push('bubbled ' + (e.target === bad));
db.onerror = () => log.push('to the database');
out.push(await done(w).catch((n) => n));
out.push(log.join(', '));
out.push((await req(books().getAllKeys())).join());
// a handled one does not
w = db.transaction('books', 'readwrite');
w.objectStore('books').put({{ isbn: 5, title: 'E' }});
w.objectStore('books').add({{ isbn: 6, title: 'A' }}).onerror = (e) => {{ out.push(e.target.error.name); e.preventDefault(); e.stopPropagation(); }};
out.push(await done(w));
// abort() and a handler that throws
w = db.transaction('books', 'readwrite');
const pending = w.objectStore('books').clear();
w.abort();
pending.onerror = () => out.push('request ' + pending.error.name);
out.push(await done(w).catch((n) => n));
w = db.transaction('books', 'readwrite');
w.objectStore('books').delete(1).onsuccess = () => {{ throw new Error('boom'); }};
out.push(await done(w).catch((n) => n));
out.push((await req(books().getAllKeys())).join());
out.push(error(() => w.objectStore('books')));
"
        ),
        &[
            "ConstraintError",
            "bubbled true, to the database",
            "1,2,3",
            "ConstraintError",
            "complete",
            "request AbortError",
            "abort",
            "AbortError",
            "1,2,3,5",
            "InvalidStateError",
        ],
    );
}

#[test]
fn versions_upgrade_in_turn() {
    check(
        "
const log = (s) => out.push(s);
const one = await open('v', 1, (db, e) => { log('up ' + e.oldVersion + ' ' + e.newVersion); db.createObjectStore('a', { autoIncrement: true }).put('first'); });
one.onversionchange = (e) => { log('versionchange ' + e.newVersion); one.close(); };
const two = await open('v', 2, (db, e, t) => {
  log('up ' + e.oldVersion + ' ' + e.newVersion + ' ' + t.mode);
  db.createObjectStore('b', { keyPath: 'at.id', autoIncrement: true });
  t.objectStore('a').createIndex('self', '');
});
log([...two.objectStoreNames].join() + ' ' + String(await req(two.transaction('a').objectStore('a').index('self').getKey('first'))));
const w = two.transaction('b', 'readwrite').objectStore('b');
log(String(await req(w.put({}))));
log(JSON.stringify(await req(two.transaction('b', 'readwrite').objectStore('b').put({ at: { id: 10 } }))));
log(String(await req(two.transaction('b', 'readwrite').objectStore('b').add({ n: 1 }))));
log(await open('v', 1).catch((e) => e.name));
// an aborted upgrade leaves what was there
two.close();
log(await open('v', 3, (db, e, t) => { db.deleteObjectStore('a'); t.abort(); }).catch((e) => e.name));
const again = await open('v');
log(again.version + ' ' + [...again.objectStoreNames].join());
const gone = indexedDB.deleteDatabase('v');
again.onversionchange = () => { log('delete'); };
gone.onblocked = () => { log('blocked'); again.close(); };
await req(gone);
log(String((await indexedDB.databases()).length));
const fresh = await open('v', 1, (db, e) => log('up ' + e.oldVersion));
",
        &[
            "up 0 1",
            "versionchange 2",
            "up 1 2 versionchange",
            "a,b 1",
            "1",
            "10",
            "11",
            "VersionError",
            "AbortError",
            "2 a,b",
            "delete",
            "blocked",
            "0",
            "up 0",
        ],
    );
}

#[test]
fn values_and_keys_keep_their_types() {
    check(
        "
const db = await open('t', 1, (db) => db.createObjectStore('s'));
const o = { n: [NaN, -0, Infinity, 1.5, null, undefined, 12n, true, 'a'], d: new Date(5), r: /a+/gi,
  m: new Map([[{ k: 1 }, new Set([1, 2])]]), e: new RangeError('no'), t: new Uint16Array([1, 65535]),
  b: new Blob(['hi'], { type: 'text/x' }), f: new File(['yo'], 'n.txt', { lastModified: 7 }) };
o.self = o;
o.sparse = [, 1];
await req(db.transaction('s', 'readwrite').objectStore('s').put(o, 'o'));
const g = await req(db.transaction('s').objectStore('s').get('o'));
out.push(g.n.map((x) => Object.is(x, -0) ? '-0' : typeof x + ':' + x).join(' '));
out.push([g.d.getTime(), g.r.source, g.r.flags, g.e instanceof RangeError, g.e.message, g.self === g, 0 in g.sparse, g.sparse.length].join(' '));
const [[k, set]] = g.m;
out.push([k.k, set instanceof Set, [...set].join(), g.t.constructor.name, [...g.t].join()].join(' '));
out.push([g.b.type, await g.b.text(), g.f.name, g.f.lastModified, g.f instanceof File, await g.f.text()].join(' '));
for (const v of [() => 1, document.body, window, new WeakMap(), Symbol('s'), Promise.resolve()]) {
  out.push(error(() => db.transaction('s', 'readwrite').objectStore('s').put({ v }, 1)));
}
// number < date < string < binary < array
const keys = [[1], new Uint8Array([0]).buffer, 'b', 'a\\u0000', 'a', '\\uffff', '\\ufffe', new Date(0), 2, -1, -Infinity, [[]], [], ''];
const w = db.transaction('s', 'readwrite').objectStore('s');
w.clear();
for (const k of keys) w.put(0, k);
const sorted = await req(w.getAllKeys());
out.push(sorted.map((k) => k instanceof Date ? 'date' : k instanceof ArrayBuffer ? 'bin' : JSON.stringify(k) || String(k)).join(' '));
out.push([indexedDB.cmp(1, 2), indexedDB.cmp('b', 'a'), indexedDB.cmp([1, 'x'], [1, 'x'])].join());
out.push(error(() => indexedDB.cmp(NaN, 1)));
",
        &[
            "number:NaN -0 number:Infinity number:1.5 object:null undefined:undefined bigint:12 boolean:true string:a",
            "5 a+ gi true no true false 2",
            "1 true 1,2 Uint16Array 1,65535",
            "text/x hi n.txt 7 true yo",
            "DataCloneError",
            "DataCloneError",
            "DataCloneError",
            "DataCloneError",
            "DataCloneError",
            "DataCloneError",
            "null -1 2 date \"\" \"a\" \"a\\u0000\" \"b\" \"\u{fffe}\" \"\u{ffff}\" bin [] [1] [[]]",
            "-1,1,0",
            "DataError",
        ],
    );
}

#[test]
fn readers_wait_for_writers() {
    check(
        "
const db = await open('o', 1, (db) => db.createObjectStore('s'));
const order = [];
const w = db.transaction('s', 'readwrite');
const r = db.transaction('s');
r.objectStore('s').get(1).onsuccess = (e) => order.push('read ' + e.target.result);
const put = (i) => { w.objectStore('s').put(i, 1).onsuccess = () => { if (i < 5) put(i + 1); }; };
put(0);
w.oncomplete = () => order.push('written');
await done(r);
out.push(order.join(', '));
// more requests after awaiting one
const t = db.transaction('s', 'readwrite');
const a = await req(t.objectStore('s').get(1));
await req(t.objectStore('s').put(a + 1, 1));
out.push(await done(t));
out.push(String(await req(db.transaction('s').objectStore('s').get(1))));
",
        &["written, read 5", "complete", "6"],
    );
}

#[test]
fn databases_are_kept_per_site_and_only_with_a_profile() {
    let store = std::env::temp_dir().join(format!("cs-native-idb-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&store);
    let opts = || NativeOptions {
        storage_dir: Some(store.clone()),
        ..NativeOptions::default()
    };
    let html = PRELUDE.to_string();
    let (port, _seen) = serve(vec![route("/", "text/html", "", &html)]);
    let (other_port, _other) = serve(vec![route("/", "text/html", "", &html)]);
    let url = format!("http://127.0.0.1:{port}/");
    let save = "run(async () => {
      const db = await open('keep', 2, (db) => db.createObjectStore('s', { autoIncrement: true }).createIndex('i', 'v'));
      await req(db.transaction('s', 'readwrite').objectStore('s').put({ v: 'saved' }));
    }); 0";
    let read = "run(async () => {
      const db = await open('keep');
      const s = db.transaction('s').objectStore('s');
      out.push(db.version + ' ' + (await req(s.index('i').get('saved'))).v + ' ' + await req(s.count()));
    }); 0";
    {
        let mut h = H::open_url(&url, fixture(&[]), opts());
        h.js(save);
        h.wait_js("out.join()", "end");
        // another site sees none of it
        let mut other = h.open_tab(&format!("http://127.0.0.1:{other_port}/"));
        h.js_in(
            &mut other,
            "indexedDB.databases().then((d) => { out.push(d.length); }); 0",
        );
        h.wait_js_in(&mut other, "out.join()", "0");
    }
    assert!(store
        .join(format!("http%3A%2F%2F127.0.0.1%3A{port}.idb"))
        .exists());
    let mut h = H::open_url(&url, fixture(&[]), opts());
    h.js(read);
    h.wait_js("out.join()", "2 saved 1,end");
    // without a storage directory it lasts as long as the engine
    let _ = std::fs::remove_dir_all(&store);
    let mut temp = H::open_url(&url, fixture(&[]), NativeOptions::default());
    temp.js(save);
    temp.wait_js("out.join()", "end");
    temp.js("out.length = 0; 0");
    temp.js(read);
    temp.wait_js("out.join()", "2 saved 1,end");
    drop((h, temp));
    assert!(!store.exists());
    // pages without an origin have no databases
    let mut data = H::open_url(
        "data:text/html,<p>x</p>",
        fixture(&[]),
        NativeOptions::default(),
    );
    assert_eq!(
        data.js("try { indexedDB.open('x'); 'allowed'; } catch (e) { e.name; }"),
        "SecurityError"
    );
}
