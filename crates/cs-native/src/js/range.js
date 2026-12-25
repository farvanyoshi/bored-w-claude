// `Range`, `Selection` and the clipboard. A range is Rust's (it follows
// changes to the document), these classes are its interface. Compiled
// together with dom.js; editing is in edit.js, set up on first use.

function installRange(N, G, D) {
  "use strict";
  const { I, hidden, domError, illegal, fire, isNode, Event, EventTarget, DOMRect, Attr, edit } = D;
  const fail = (name, what, why) => domError(name, "Failed to execute '" + what + "': " + why);
  const isText = (n) => { const t = N.type(n); return t === 3 || t === 4; };
  const isData = (n) => isText(n) || N.type(n) === 8;

  // Attributes aren't in Rust's tree: the ranges in one. It has no children,
  // so there is one place in it.
  const inAttr = new WeakMap();
  const isAttr = (n) => n instanceof Attr;

  const node = (n, what, i = 1) => {
    if (!isNode(n) && !isAttr(n)) throw new TypeError("Failed to execute '" + what + "': parameter " + i + " is not of type 'Node'.");
    return n;
  };
  const checked = (n, o, what) => {
    node(n, what);
    o >>>= 0;
    if (isAttr(n)) {
      if (o) throw fail("IndexSizeError", what, "The offset " + o + " is larger than the node's length (0).");
      return 0;
    }
    if (N.type(n) === 10) throw fail("InvalidNodeTypeError", what, "The node provided is of type '" + N.name(n) + "'.");
    if (o > N.length(n)) throw fail("IndexSizeError", what, "The offset " + o + " is larger than the node's length (" + N.length(n) + ").");
    return o;
  };
  const parentOf = (n, what) => {
    const p = isAttr(node(n, what)) ? null : N.parent(n);
    if (!p) throw fail("InvalidNodeTypeError", what, "the given Node has no parent.");
    return p;
  };
  const child = (n, i) => {
    let c = N.first(n);
    while (c && i-- > 0) c = N.next(c);
    return c;
  };

  // ---------------------------------------------------------- Range

  class AbstractRange {
    constructor() { illegal(); }
    get startContainer() { return inAttr.get(this) || N.rangeGet(this[I], 0); }
    get startOffset() { return inAttr.has(this) ? 0 : N.rangeGet(this[I], 1); }
    get endContainer() { return inAttr.get(this) || N.rangeGet(this[I], 2); }
    get endOffset() { return inAttr.has(this) ? 0 : N.rangeGet(this[I], 3); }
    get collapsed() { return this.startContainer === this.endContainer && this.startOffset === this.endOffset; }
  }

  class StaticRange extends AbstractRange {
    constructor(init) {
      if (init === null || typeof init !== "object") throw new TypeError("Failed to construct 'StaticRange': parameter 1 is not of type 'StaticRangeInit'.");
      for (const k of ["startContainer", "endContainer"]) {
        if (!isNode(init[k])) throw new TypeError("Failed to construct 'StaticRange': Failed to read the '" + k + "' property from 'StaticRangeInit'.");
        if (N.type(init[k]) === 10) throw domError("InvalidNodeTypeError", "Failed to construct 'StaticRange': The node provided is of an invalid type.");
      }
      const o = Object.create(new.target.prototype);
      hidden(o, I, [init.startContainer, init.startOffset >>> 0, init.endContainer, init.endOffset >>> 0]);
      return o;
    }
    get startContainer() { return this[I][0]; }
    get startOffset() { return this[I][1]; }
    get endContainer() { return this[I][2]; }
    get endOffset() { return this[I][3]; }
  }

  // Move the ends of `r`.
  function put(r, a, ao, b, bo) {
    if (isAttr(a)) return void inAttr.set(r, a);
    inAttr.delete(r);
    N.rangeSet(r[I], a, ao, b, bo);
  }

  // Compare two places; NaN if they are in different trees.
  const compare = (a, ao, b, bo) => isAttr(a) || isAttr(b) ? (a === b ? 0 : NaN) : N.cmpPoints(a, ao, b, bo);
  const sameRoot = (a, b) => isAttr(a) || isAttr(b) ? a === b : N.root(a) === N.root(b);

  // Take what is in the range out of the document (`take`), or a copy of
  // it, or nothing but remove it.
  function contents(r, take, copy) {
    const frag = take || copy ? N.createFragment() : null;
    const [a, ao, b, bo] = [r.startContainer, r.startOffset, r.endContainer, r.endOffset];
    if (a === b && ao === bo) return frag;
    // the part of a text from `from` to `to`
    const part = (n, from, to, into) => {
      if (into) {
        const c = N.clone(n, false);
        N.setText(c, N.text(n).slice(from, to));
        N.insert(into, c, null);
      }
      if (!copy) N.replaceData(n, from, to - from, "");
    };
    if (a === b && isData(a)) {
      part(a, ao, bo, frag);
      return frag;
    }
    let common = a;
    while (!N.contains(common, b)) common = N.parent(common);
    // the children of `common` that hold the ends, if they aren't its own
    const under = (n) => {
      if (n === common) return null;
      while (N.parent(n) !== common) n = N.parent(n);
      return n;
    };
    const first = under(a), last = under(b);
    const from = first ? N.next(first) : child(common, ao);
    const end = last || child(common, bo);
    const inside = [];
    for (let n = from; n && n !== end; n = N.next(n)) inside.push(n);
    if (take || copy) {
      for (const n of inside) if (N.type(n) === 10) throw fail("HierarchyRequestError", take ? "extractContents" : "cloneContents", "A doctype can't be in the range.");
    }
    let to = null;
    if (!copy && a !== b && !N.contains(a, b)) {
      let n = a;
      while (N.parent(n) && !N.contains(N.parent(n), b)) n = N.parent(n);
      to = [N.parent(n), N.index(n) + 1];
    }
    const partly = (n, sc, so, ec, eo) => {
      let into = null;
      if (frag) {
        into = N.clone(n, false);
        N.insert(frag, into, null);
      }
      const sub = make(sc, so, ec, eo);
      const f = contents(sub, take, copy);
      if (into) N.insert(into, f, null);
    };
    if (first) {
      if (isData(first)) part(first, ao, N.length(first), frag);
      else partly(first, a, ao, first, N.length(first));
    }
    for (const n of inside) {
      if (copy) N.insert(frag, N.clone(n, true), null);
      else if (take) N.insert(frag, n, null);
      else N.remove(n);
    }
    if (last) {
      if (isData(last)) part(last, 0, bo, frag);
      else partly(last, last, 0, b, bo);
    }
    if (!copy) to ? N.rangeSet(r[I], to[0], to[1], to[0], to[1]) : N.rangeSet(r[I], a, ao, a, ao);
    return frag;
  }

  class Range extends AbstractRange {
    constructor() {
      const o = Object.create(new.target.prototype);
      const d = N.document();
      hidden(o, I, N.range(d, 0, d, 0));
      return o;
    }
    get commonAncestorContainer() {
      let n = this.startContainer;
      const e = this.endContainer;
      if (isAttr(n)) return n;
      while (!N.contains(n, e)) n = N.parent(n);
      return n;
    }
    setStart(n, o) {
      o = checked(n, o, "setStart' on 'Range");
      const [e, eo] = [this.endContainer, this.endOffset];
      if (compare(n, o, e, eo) <= 0) put(this, n, o, e, eo);
      else put(this, n, o, n, o);
    }
    setEnd(n, o) {
      o = checked(n, o, "setEnd' on 'Range");
      const [s, so] = [this.startContainer, this.startOffset];
      if (compare(s, so, n, o) <= 0) put(this, s, so, n, o);
      else put(this, n, o, n, o);
    }
    setStartBefore(n) { this.setStart(parentOf(n, "setStartBefore' on 'Range"), N.index(n)); }
    setStartAfter(n) { this.setStart(parentOf(n, "setStartAfter' on 'Range"), N.index(n) + 1); }
    setEndBefore(n) { this.setEnd(parentOf(n, "setEndBefore' on 'Range"), N.index(n)); }
    setEndAfter(n) { this.setEnd(parentOf(n, "setEndAfter' on 'Range"), N.index(n) + 1); }
    collapse(toStart = false) {
      const [n, o] = toStart ? [this.startContainer, this.startOffset] : [this.endContainer, this.endOffset];
      put(this, n, o, n, o);
    }
    selectNode(n) {
      const p = parentOf(n, "selectNode' on 'Range"), i = N.index(n);
      put(this, p, i, p, i + 1);
    }
    selectNodeContents(n) {
      checked(n, 0, "selectNodeContents' on 'Range");
      put(this, n, 0, n, isAttr(n) ? 0 : N.length(n));
    }
    compareBoundaryPoints(how, other) {
      if (!(other instanceof Range)) throw new TypeError("Failed to execute 'compareBoundaryPoints' on 'Range': parameter 2 is not of type 'Range'.");
      how &= 0xffff;
      if (how > 3) throw fail("NotSupportedError", "compareBoundaryPoints' on 'Range", "The comparison method provided must be one of 'START_TO_START', 'START_TO_END', 'END_TO_END', or 'END_TO_START'.");
      const start = (r) => [r.startContainer, r.startOffset];
      const end = (r) => [r.endContainer, r.endOffset];
      const [a, b] = [[start, start], [end, start], [end, end], [start, end]][how];
      const c = compare(...a(this), ...b(other));
      if (c !== c) throw fail("WrongDocumentError", "compareBoundaryPoints' on 'Range", "The two Ranges are not in the same tree.");
      return c;
    }
    comparePoint(n, o) {
      node(n, "comparePoint' on 'Range");
      if (!sameRoot(n, this.startContainer)) throw fail("WrongDocumentError", "comparePoint' on 'Range", "The node provided and the Range are not in the same tree.");
      o = checked(n, o, "comparePoint' on 'Range");
      if (compare(n, o, this.startContainer, this.startOffset) < 0) return -1;
      return compare(n, o, this.endContainer, this.endOffset) > 0 ? 1 : 0;
    }
    isPointInRange(n, o) {
      node(n, "isPointInRange' on 'Range");
      return sameRoot(n, this.startContainer) && this.comparePoint(n, o) === 0;
    }
    intersectsNode(n) {
      node(n, "intersectsNode' on 'Range");
      if (!sameRoot(n, this.startContainer)) return false;
      const p = isAttr(n) ? null : N.parent(n);
      if (!p) return true;
      const i = N.index(n);
      return compare(p, i, this.endContainer, this.endOffset) < 0 && compare(p, i + 1, this.startContainer, this.startOffset) > 0;
    }
    deleteContents() { contents(this, false, false); }
    extractContents() { return contents(this, true, false); }
    cloneContents() { return contents(this, false, true); }
    insertNode(n) {
      node(n, "insertNode' on 'Range");
      const s = this.startContainer, o = this.startOffset;
      if (isAttr(s) || isAttr(n)) throw fail("HierarchyRequestError", "insertNode' on 'Range", "An attribute can't hold a node, or be put in one.");
      const t = N.type(s);
      if (t === 7 || t === 8 || isText(s) && !N.parent(s) || s === n) throw fail("HierarchyRequestError", "insertNode' on 'Range", "The node can't be inserted there.");
      const p = isText(s) ? N.parent(s) : s;
      if (N.contains(n, p)) throw fail("HierarchyRequestError", "insertNode' on 'Range", "The new child element contains the parent.");
      const collapsed = this.collapsed;
      let ref = isText(s) ? N.splitText(s, o) : child(s, o);
      if (ref === n) ref = N.next(n);
      if (N.parent(n)) N.remove(n);
      let at = ref ? N.index(ref) : N.length(p);
      at += N.type(n) === 11 ? N.length(n) : 1;
      N.insert(p, n, ref);
      if (collapsed) put(this, this.startContainer, this.startOffset, p, at);
    }
    surroundContents(n) {
      node(n, "surroundContents' on 'Range");
      const c = this.commonAncestorContainer;
      if (isAttr(c) || isAttr(n)) throw fail("HierarchyRequestError", "surroundContents' on 'Range", "An attribute can't hold a node, or be put in one.");
      for (const end of [this.startContainer, this.endContainer]) {
        const p = isText(end) ? N.parent(end) : end;
        if (p !== c && end !== c) throw fail("InvalidStateError", "surroundContents' on 'Range", "The Range has partially selected a non-Text node.");
      }
      const t = N.type(n);
      if (t === 9 || t === 10 || t === 11) throw fail("InvalidNodeTypeError", "surroundContents' on 'Range", "The node provided is of an invalid type.");
      const f = this.extractContents();
      while (N.first(n)) N.remove(N.first(n));
      this.insertNode(n);
      N.insert(n, f, null);
      this.selectNode(n);
    }
    cloneRange() { return make(this.startContainer, this.startOffset, this.endContainer, this.endOffset); }
    detach() {}
    createContextualFragment(html) {
      let n = this.startContainer;
      if (isAttr(n)) n = null;
      else if (N.type(n) !== 1) n = N.parent(n);
      if (!n || N.type(n) !== 1 || N.local(n) === "html") n = N.document().body || N.document();
      return N.fragmentHTML(n, String(html));
    }
    getClientRects() {
      if (this.collapsed) return [];
      return rects(this);
    }
    getBoundingClientRect() {
      const rs = rects(this);
      if (!rs.length) return new DOMRect(0, 0, 0, 0);
      const x = Math.min(...rs.map((r) => r.left)), y = Math.min(...rs.map((r) => r.top));
      return new DOMRect(x, y, Math.max(...rs.map((r) => r.right)) - x, Math.max(...rs.map((r) => r.bottom)) - y);
    }
    toString() {
      const [a, ao, b, bo] = [this.startContainer, this.startOffset, this.endContainer, this.endOffset];
      if (isAttr(a)) return "";
      if (a === b && isText(a)) return N.text(a).slice(ao, bo);
      let out = isText(a) ? N.text(a).slice(ao) : "";
      const next = (n, down) => {
        if (down && N.first(n)) return N.first(n);
        while (n && !N.next(n)) n = N.parent(n);
        return n && N.next(n);
      };
      const stop = isData(b) ? b : child(b, bo) || next(b, false);
      let n = isData(a) ? next(a, false) : child(a, ao) || next(a, false);
      for (; n && n !== stop; n = next(n, true)) if (isText(n)) out += N.text(n);
      if (isText(b)) out += N.text(b).slice(0, bo);
      return out;
    }
  }
  ["START_TO_START", "START_TO_END", "END_TO_END", "END_TO_START"].forEach((k, i) => {
    Object.defineProperty(Range, k, { value: i, enumerable: true });
    Object.defineProperty(Range.prototype, k, { value: i, enumerable: true });
  });
  const over = (native) => {
    const r = Object.create(Range.prototype);
    hidden(r, I, native);
    return r;
  };
  const make = (a, ao, b, bo) => {
    if (!isAttr(a)) return over(N.range(a, ao, b, bo));
    const r = new Range();
    inAttr.set(r, a);
    return r;
  };
  const rects = (r) => {
    const v = inAttr.has(r) ? [] : N.rangeRects(r[I]), out = [];
    for (let i = 0; i < v.length; i += 4) out.push(new DOMRect(v[i], v[i + 1], v[i + 2], v[i + 3]));
    return out;
  };

  // ---------------------------------------------------------- Selection

  // the Range object given out for the native range selected now
  let given = null;
  const current = () => {
    const s = N.selection();
    if (!s) return null;
    if (!given || !N.sameRange(given[I], s[0])) given = over(s[0]);
    return given;
  };
  const inDocument = (n) => !isAttr(n) && N.root(n) === N.document();
  // the end the user (or a script) moves, and the other one
  const ends = () => {
    const s = N.selection();
    if (!s) return null;
    const at = (i) => [N.rangeGet(s[0], i), N.rangeGet(s[0], i + 1)];
    return s[1] ? [at(2), at(0)] : [at(0), at(2)];
  };
  function select(a, ao, f, fo) {
    const back = N.cmpPoints(a, ao, f, fo) > 0;
    given = back ? make(f, fo, a, ao) : make(a, ao, f, fo);
    N.setSelection(given[I], back);
    // the caret goes to the editable box it is in
    const host = N.editingHost(f);
    if (host && host !== N.active() && !N.contains(host, N.active() || N.document())) D.focus(host);
  }

  class Selection {
    constructor() { illegal(); }
    get anchorNode() { const e = ends(); return e && e[0][0]; }
    get anchorOffset() { const e = ends(); return e ? e[0][1] : 0; }
    get focusNode() { const e = ends(); return e && e[1][0]; }
    get focusOffset() { const e = ends(); return e ? e[1][1] : 0; }
    get baseNode() { return this.anchorNode; }
    get baseOffset() { return this.anchorOffset; }
    get extentNode() { return this.focusNode; }
    get extentOffset() { return this.focusOffset; }
    get isCollapsed() { const r = current(); return !r || r.collapsed; }
    get rangeCount() { return N.selection() ? 1 : 0; }
    get type() { const r = current(); return !r ? "None" : r.collapsed ? "Caret" : "Range"; }
    get direction() {
      const s = N.selection();
      return !s || this.isCollapsed ? "none" : s[1] ? "backward" : "forward";
    }
    getRangeAt(i) {
      const r = i >>> 0 === 0 && current();
      if (!r) throw fail("IndexSizeError", "getRangeAt' on 'Selection", (i >>> 0) + " is not a valid index.");
      return r;
    }
    addRange(r) {
      if (!(r instanceof Range)) throw new TypeError("Failed to execute 'addRange' on 'Selection': parameter 1 is not of type 'Range'.");
      if (!inDocument(r.startContainer) || N.selection()) return;
      given = r;
      N.setSelection(r[I], false);
    }
    removeRange(r) {
      if (!(r instanceof Range)) throw new TypeError("Failed to execute 'removeRange' on 'Selection': parameter 1 is not of type 'Range'.");
      const c = current();
      if (!c || !N.sameRange(c[I], r[I])) throw fail("NotFoundError", "removeRange' on 'Selection", "The given range isn't selected.");
      this.removeAllRanges();
    }
    removeAllRanges() {
      given = null;
      N.setSelection(null, false);
    }
    empty() { this.removeAllRanges(); }
    collapse(n, o = 0) {
      if (n == null) return this.removeAllRanges();
      o = checked(n, o, "collapse' on 'Selection");
      if (inDocument(n)) select(n, o, n, o);
    }
    setPosition(n, o = 0) { this.collapse(n, o); }
    collapseToStart() { this[I]("collapseToStart", true); }
    collapseToEnd() { this[I]("collapseToEnd", false); }
    extend(n, o = 0) {
      o = checked(n, o, "extend' on 'Selection");
      if (!inDocument(n)) return;
      const e = ends();
      if (!e) throw fail("InvalidStateError", "extend' on 'Selection", "This Selection object doesn't have any Ranges.");
      select(...e[0], n, o);
    }
    setBaseAndExtent(a, ao, f, fo) {
      ao = checked(a, ao, "setBaseAndExtent' on 'Selection");
      fo = checked(f, fo, "setBaseAndExtent' on 'Selection");
      if (inDocument(a) && inDocument(f)) select(a, ao, f, fo);
    }
    selectAllChildren(n) {
      checked(n, 0, "selectAllChildren' on 'Selection");
      if (inDocument(n)) select(n, 0, n, N.kids(n, false).length);
    }
    modify(alter, direction, by) {
      const e = ends();
      [alter, direction, by] = [alter, direction, by].map((s) => String(s).toLowerCase());
      if (!e || !["move", "extend"].includes(alter) || !["forward", "backward", "left", "right"].includes(direction)) return;
      const forward = direction === "forward" || direction === "right";
      let from = e[1];
      if (alter === "move" && by === "character" && !this.isCollapsed) {
        const r = current();
        from = forward ? [r.endContainer, r.endOffset] : [r.startContainer, r.startOffset];
        return select(...from, ...from);
      }
      const to = N.moveCaret(...from, by, forward);
      if (to) select(...(alter === "move" ? to : e[0]), ...to);
    }
    deleteFromDocument() {
      const r = current();
      if (r) r.deleteContents();
    }
    containsNode(n, partly = false) {
      node(n, "containsNode' on 'Selection");
      const r = current();
      if (!r || !inDocument(n)) return false;
      const p = N.parent(n);
      if (!p) return partly;
      const i = N.index(n);
      if (partly) return r.intersectsNode(n);
      return N.cmpPoints(r.startContainer, r.startOffset, p, i) <= 0 && N.cmpPoints(p, i + 1, r.endContainer, r.endOffset) <= 0;
    }
    toString() {
      const r = current();
      return r ? N.textOf(r[I]) : "";
    }
  }
  hidden(Selection.prototype, I, function (what, start) {
    const r = current();
    if (!r) throw fail("InvalidStateError", what + "' on 'Selection", "there is no selection.");
    const p = start ? [r.startContainer, r.startOffset] : [r.endContainer, r.endOffset];
    select(...p, ...p);
  });
  const selection = Object.create(Selection.prototype);

  // ---------------------------------------------------------- clipboard

  const mime = (t) => {
    t = String(t).toLowerCase();
    return t === "text" ? "text/plain" : t === "url" ? "text/uri-list" : t;
  };

  class DataTransfer {
    constructor() {
      hidden(this, I, { data: new Map(), locked: false });
      this.dropEffect = "none";
      this.effectAllowed = "none";
    }
    get types() { return [...this[I].data.keys()]; }
    get files() { return D.noFiles(); }
    get items() {
      const items = this.types.map((type) => ({ kind: "string", type, getAsString: (f) => { const s = this.getData(type); if (f) N.setTimer(() => f(s), 0, false); }, getAsFile: () => null }));
      items.add = (s, type) => this.setData(type, s);
      items.remove = (i) => { if (items[i]) this.clearData(items[i].type); };
      items.clear = () => this.clearData();
      return items;
    }
    getData(t) { return this[I].data.get(mime(t)) || ""; }
    setData(t, v) { if (!this[I].locked) this[I].data.set(mime(t), String(v)); }
    clearData(t) {
      if (this[I].locked) return;
      if (t === undefined) this[I].data.clear();
      else this[I].data.delete(mime(t));
    }
    setDragImage() {}
  }

  class ClipboardEvent extends Event {
    constructor(type, init) {
      super(type, init);
      this[I].data = (init && init.clipboardData) || null;
    }
    get clipboardData() { return this[I].data; }
  }
  for (const k of ["clipboardData"]) Object.defineProperty(ClipboardEvent.prototype, k, { enumerable: true });

  // A `copy`, `cut` or `paste` event for the user's action, or for
  // execCommand. Null unless a listener canceled it, else the text it left.
  function clipboardEvent(target, type, text, html) {
    const data = new DataTransfer();
    if (type === "paste") {
      data.setData("text/plain", text);
      if (html) data.setData("text/html", html);
      data[I].locked = true;
    }
    const d = N.document();
    const s = current();
    let t = target || (s && (N.type(s.startContainer) === 1 ? s.startContainer : N.parent(s.startContainer)));
    t = t || d.body || d;
    const go = fire(t, new ClipboardEvent(type, { bubbles: true, cancelable: true, composed: true, clipboardData: data }));
    data[I].locked = true;
    return go ? null : data.getData("text/plain");
  }

  const refuse = (what, why) => Promise.reject(fail("NotAllowedError", what + "' on 'Clipboard", why));
  const NO_READ = "Pages can't read the clipboard. Paste into the page instead.";
  const NO_WRITE = "Write permission denied: the user has to do something in the page first.";

  class ClipboardItem {
    constructor(items) {
      const types = items && typeof items === "object" ? Object.keys(items) : [];
      if (!types.length) throw new TypeError("Failed to construct 'ClipboardItem': Empty dictionary argument");
      hidden(this, I, items);
    }
    get types() { return Object.keys(this[I]); }
    getType(t) {
      if (!Object.hasOwn(this[I], t)) return Promise.reject(domError("NotFoundError", "Failed to execute 'getType' on 'ClipboardItem': The type was not found"));
      return Promise.resolve(this[I][t]).then((v) => (typeof v === "string" ? new G.Blob([v], { type: t }) : v));
    }
    static supports(t) { return t === "text/plain"; }
  }

  class Clipboard extends EventTarget {
    constructor() { super(); illegal(); }
    writeText(text) {
      if (!arguments.length) return Promise.reject(new TypeError("Failed to execute 'writeText' on 'Clipboard': 1 argument required, but only 0 present."));
      text = String(text);
      return N.mayCopy() && N.copy(text) ? Promise.resolve() : refuse("writeText", NO_WRITE);
    }
    write(items) {
      const item = Array.from(items)[0];
      if (!(item instanceof ClipboardItem)) return Promise.reject(new TypeError("Failed to execute 'write' on 'Clipboard': The items aren't of type 'ClipboardItem'."));
      if (!N.mayCopy()) return refuse("write", NO_WRITE);
      if (!item.types.includes("text/plain")) return refuse("write", "Only text can be copied.");
      return item.getType("text/plain").then((b) => b.text()).then((t) => { if (!N.copy(t)) return refuse("write", NO_WRITE); });
    }
    readText() { return refuse("readText", NO_READ); }
    read() { return refuse("read", NO_READ); }
  }
  const clipboard = Object.create(Clipboard.prototype);

  // ---------------------------------------------------------- text fields

  // The selection of <input>s with text, and <textarea>
  const TEXT = new Set(["text", "search", "tel", "url", "password"]);
  const editable = (el) => N.local(el) !== "input" || TEXT.has(el.type);
  const need = (el, what) => {
    if (!editable(el)) throw domError("InvalidStateError", "Failed to execute '" + what + "' on 'HTMLInputElement': The input element's type ('" + el.type + "') does not support selection.");
  };
  const setField = (el, s, e, dir) => {
    N.setFieldSelection(el, Math.min(s, e), e, dir === "backward");
  };
  const fieldProps = {
    get selectionStart() { return editable(this) ? N.fieldSelection(this)[0] : null; },
    set selectionStart(v) {
      need(this, "selectionStart");
      const [, e, back] = N.fieldSelection(this);
      v >>>= 0;
      setField(this, v, Math.max(v, e), back ? "backward" : "none");
    },
    get selectionEnd() { return editable(this) ? N.fieldSelection(this)[1] : null; },
    set selectionEnd(v) {
      need(this, "selectionEnd");
      const [s, , back] = N.fieldSelection(this);
      setField(this, s, v >>> 0, back ? "backward" : "none");
    },
    get selectionDirection() {
      if (!editable(this)) return null;
      const [s, e, back] = N.fieldSelection(this);
      return back ? "backward" : s === e ? "none" : "forward";
    },
    set selectionDirection(v) {
      need(this, "selectionDirection");
      const [s, e] = N.fieldSelection(this);
      setField(this, s, e, String(v));
    },
    select() {
      if (!editable(this)) return;
      setField(this, 0, N.value(this).length, "none");
      D.focus(this);
    },
    setSelectionRange(s, e, dir) {
      need(this, "setSelectionRange");
      setField(this, s >>> 0, e >>> 0, dir);
    },
    setRangeText(text, s, e, mode = "preserve") {
      need(this, "setRangeText");
      text = String(text);
      let [a, b] = N.fieldSelection(this);
      if (arguments.length === 1) [s, e] = [a, b];
      [s, e] = [s >>> 0, e >>> 0];
      if (s > e) throw domError("IndexSizeError", "Failed to execute 'setRangeText': The provided start value (" + s + ") is larger than the provided end value (" + e + ").");
      const v = N.value(this);
      [s, e] = [Math.min(s, v.length), Math.min(e, v.length)];
      N.setValue(this, v.slice(0, s) + text + v.slice(e));
      const end = s + text.length, delta = text.length - (e - s);
      if (mode === "select") [a, b] = [s, end];
      else if (mode === "start") [a, b] = [s, s];
      else if (mode === "end") [a, b] = [end, end];
      else {
        a = a > e ? a + delta : a > s ? s : a;
        b = b > e ? b + delta : b > s ? end : b;
      }
      setField(this, a, b, "none");
    },
  };

  // ---------------------------------------------------------- the document

  const docProps = {
    createRange() { return make(this, 0, this, 0); },
    getSelection() { return selection; },
    caretRangeFromPoint(x, y) {
      const p = N.caretAt(+x || 0, +y || 0);
      return p && make(...p, ...p);
    },
    caretPositionFromPoint(x, y) {
      const p = N.caretAt(+x, +y);
      return p && { offsetNode: p[0], offset: p[1], getClientRect: () => make(...p, ...p).getBoundingClientRect() };
    },
    get designMode() { return N.designMode() ? "on" : "off"; },
    set designMode(v) {
      v = String(v).toLowerCase();
      if (v === "on" || v === "off") N.designMode(v === "on");
    },
    execCommand(name, ui, value) { return edit().exec(String(name).toLowerCase(), value); },
    queryCommandSupported(name) { return edit().supported(String(name).toLowerCase()); },
    queryCommandEnabled(name) { return edit().enabled(String(name).toLowerCase()); },
    queryCommandState(name) { return edit().state(String(name).toLowerCase()); },
    queryCommandIndeterm(name) { return edit().mixed(String(name).toLowerCase()); },
    queryCommandValue(name) { return edit().value(String(name).toLowerCase()); },
  };

  return {
    classes: { AbstractRange, Range, StaticRange, Selection, DataTransfer, ClipboardEvent, Clipboard, ClipboardItem },
    selection, clipboard, fieldProps, docProps, current, select, make, clipboardEvent, DataTransfer,
  };
}
