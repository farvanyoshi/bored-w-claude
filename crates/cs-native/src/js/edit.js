// Editing `contenteditable` content: what keys and `execCommand` do to the
// document, and undoing it. Compiled together with dom.js; set up when a
// page first edits.

function installEdit(N, G, D) {
  "use strict";
  const { fire, InputEvent, StaticRange, DataTransfer, ranges, domError } = D;
  const { select, current, clipboardEvent } = ranges;

  // ---------------------------------------------------------- the document

  const isEl = (n) => !!n && N.type(n) === 1;
  const isText = (n) => !!n && (N.type(n) === 3 || N.type(n) === 4);
  const tag = (n) => (isEl(n) ? N.local(n) : "");
  const BLOCKS = new Set(("address article aside blockquote body caption center dd details dialog dir div dl dt fieldset figcaption figure footer form h1 h2 h3 h4 h5 h6 " +
    "header hgroup hr li listing main menu nav ol p plaintext pre section summary table tbody td tfoot th thead tr ul xmp").split(" "));
  const CELLS = new Set(["td", "th", "caption"]);
  const LISTS = new Set(["ul", "ol", "menu", "dir"]);
  const ATOMS = new Set("img video audio canvas iframe object embed input select textarea button hr svg math meter progress".split(" "));
  const isBlock = (n) => BLOCKS.has(tag(n));
  const kids = (n) => N.kids(n, false);
  const css = (n, p) => {
    const e = isEl(n) ? n : N.parent(n);
    return e && isEl(e) ? N.computed(e, p, null) : "";
  };
  const attrs = (n) => N.attrs(n).map((a) => (Array.isArray(a) ? a[0] : a));

  // Every change goes through these, so that it can be taken back.
  let log = null;
  const did = (back, again) => { if (log) log.push([back, again]); };
  const insert = (p, n, ref) => {
    ref = ref || null;
    if (N.parent(n)) remove(n);
    const go = () => { N.insert(p, n, ref); };
    go();
    did(() => N.remove(n), go);
    return n;
  };
  function remove(n) {
    const p = N.parent(n), ref = N.next(n);
    if (!p) return;
    N.remove(n);
    did(() => { N.insert(p, n, ref); }, () => N.remove(n));
  }
  const splice = (t, at, count, text) => {
    const old = N.text(t).slice(at, at + count);
    if (old === text) return;
    N.replaceData(t, at, count, text);
    did(() => N.replaceData(t, at, text.length, old), () => N.replaceData(t, at, count, text));
  };
  const setAttr = (el, k, v) => {
    const old = N.attr(el, k);
    const put = (v) => (v === null ? N.removeAttr(el, k) : N.setAttr(el, k, v));
    put(v);
    did(() => put(old), () => put(v));
  };
  const create = (name, a) => {
    const el = N.create(name);
    for (const k in a || {}) N.setAttr(el, k, a[k]);
    return el;
  };
  const append = (p, n) => insert(p, n, null);
  const after = (n, ref) => insert(N.parent(ref), n, N.next(ref));
  const before = (n, ref) => insert(N.parent(ref), n, ref);
  const moveKids = (from, to, ref) => { for (const c of kids(from)) insert(to, c, ref); };
  const unwrap = (el) => {
    moveKids(el, N.parent(el), el);
    remove(el);
  };

  const inside = (a, n) => a !== n && N.contains(a, n);
  const nextNode = (n, root, down = true) => {
    if (down && N.first(n)) return N.first(n);
    while (n !== root && !N.next(n)) n = N.parent(n);
    return n === root ? null : N.next(n);
  };
  const prevNode = (n, root) => {
    if (n === root) return null;
    let p = N.prev(n);
    if (!p) return N.parent(n) === root ? null : N.parent(n);
    while (N.last(p)) p = N.last(p);
    return p;
  };
  // Something that shows: text, a break, a picture. White space of the
  // source between blocks isn't.
  const shows = (n) => {
    if (isText(n)) return /[^ \t\r\n]/.test(N.text(n)) || N.text(n) !== "" && (keepsSpace(n) || besideInline(n));
    return ATOMS.has(tag(n)) || tag(n) === "br";
  };
  const besideInline = (n) => {
    const inline = (x) => x && (isText(x) ? /[^ \t\r\n]/.test(N.text(x)) : isEl(x) && !isBlock(x));
    return !!(inline(N.prev(n)) || inline(N.next(n)));
  };
  const keepsSpace = (n) => css(n, "white-space").startsWith("pre");
  const leaves = (root) => {
    const out = [];
    for (let n = N.first(root) ? root : null; n; n = nextNode(n, root)) if (n !== root && shows(n)) out.push(n);
    if (!N.first(root) && shows(root)) out.push(root);
    return out;
  };
  const isEmpty = (n) => leaves(n).length === 0;
  // The nearest block around a node: the editing host at the latest.
  const blockOf = (n, host) => {
    while (n !== host && !isBlock(n)) n = N.parent(n);
    return n;
  };
  const point = (n, end) => (isText(n) ? [n, end ? N.length(n) : 0] : [N.parent(n), N.index(n) + (end ? 1 : 0)]);
  const childAt = (n, i) => kids(n)[i] || null;

  // Is the caret at the start (or the end) of `root`? The leaf before (or
  // after) it, if there is one.
  const beside = ([n, o], root, forward) => {
    if (isText(n) && (forward ? o < N.length(n) : o > 0)) return n;
    let x;
    if (forward) {
      x = isText(n) || !childAt(n, o) ? (n === root ? null : nextNode(n, root, false)) : childAt(n, o);
      if (!isText(n) && !childAt(n, o) && n === root) x = null;
      for (; x; x = nextNode(x, root)) if (shows(x)) return x;
      return null;
    }
    if (!isText(n) && o > 0) {
      x = childAt(n, o - 1);
      while (N.last(x)) x = N.last(x);
    } else x = prevNode(n, root);
    for (; x && x !== root; x = prevNode(x, root)) if (shows(x)) return x;
    return null;
  };

  // A line without anything on it needs a <br> to have a height.
  const fill = (block) => {
    if (!isEmpty(block)) return;
    let at = block;
    for (let f = N.first(at); f && isEl(f) && !isBlock(f) && !ATOMS.has(tag(f)); f = N.first(at)) at = f;
    for (const c of kids(at)) if (isText(c)) remove(c);
    append(at, create("br"));
  };
  // Remove a <br> that was only there for that.
  const unfill = (block) => {
    const l = leaves(block);
    const b = l[l.length - 1];
    if (tag(b) !== "br" || blockOf(b, block) !== block) return;
    const prior = l[l.length - 2];
    if (!prior || tag(prior) === "br" || blockOf(prior, block) !== block) remove(b);
  };

  // Split the tree at a point up to a child of `root`; the place in `root`.
  const split = ([n, o], root) => {
    if (n === root) return o;
    if (isText(n)) {
      const p = N.parent(n), i = N.index(n);
      if (o === 0) return split([p, i], root);
      if (o < N.length(n)) {
        const rest = N.text(n).slice(o);
        splice(n, o, rest.length, "");
        after(N.createText(rest), n);
      }
      return split([p, i + 1], root);
    }
    const p = N.parent(n), i = N.index(n), all = kids(n);
    if (o === 0) return split([p, i], root);
    if (o < all.length) {
      const twin = N.clone(n, false);
      if (N.attr(twin, "id") !== null) N.removeAttr(twin, "id");
      after(twin, n);
      for (const c of all.slice(o)) append(twin, c);
    }
    return split([p, i + 1], root);
  };

  // Spaces that wouldn't show become no-break spaces, and the other way
  // round where text was typed around them.
  const NB = "\u00a0";
  const rebalance = (t, at, host) => {
    if (!isText(t) || keepsSpace(t)) return;
    const s = N.text(t);
    let a = Math.min(at, s.length), b = a;
    while (a > 0 && (s[a - 1] === " " || s[a - 1] === NB)) a--;
    while (s[b] === " " || s[b] === NB) b++;
    if (a === b) return;
    const block = blockOf(t, host);
    const starts = a === 0 && !isText(beside([t, 0], block, false));
    const next = b === s.length ? beside([t, b], block, true) : t;
    const ends = !next || tag(next) === "br";
    let out = "";
    for (let i = b - 1, plain = !ends; i >= a; i--, plain = !plain) out = (ends || !plain || i === a && starts ? NB : " ") + out;
    if (out !== s.slice(a, b)) splice(t, a, b - a, out);
  };

  // ---------------------------------------------------------- deleting

  // Remove what is between two points and join the blocks they are in; the
  // caret afterwards.
  function cut(a, b, host) {
    const [sb, eb] = [blockOf(a[0], host), blockOf(b[0], host)];
    if (isText(a[0]) && a[0] === b[0]) {
      splice(a[0], a[1], b[1] - a[1], "");
    } else {
      // split first, so that whole nodes go
      const gone = [];
      const r = ranges.make(...a, ...b);
      let n = isText(a[0]) ? a[0] : childAt(...a) || nextNode(a[0], host, false);
      const stop = isText(b[0]) ? b[0] : childAt(...b) || nextNode(b[0], host, false);
      if (isText(a[0])) splice(a[0], a[1], N.length(a[0]) - a[1], "");
      if (isText(b[0])) splice(b[0], 0, b[1], "");
      if (n === a[0] && isText(n)) n = nextNode(n, host, false);
      while (n && n !== stop) {
        const whole = !(stop && N.contains(n, stop)) && !N.contains(n, a[0]) && !CELLS.has(tag(n)) && !(["tr", "tbody"].includes(tag(n)) && N.contains(blockOf(b[0], host), n));
        if (whole) gone.push(n);
        n = nextNode(n, host, !whole);
      }
      for (const x of gone) if (!gone.includes(N.parent(x))) remove(x);
      void r;
    }
    let at = a;
    if (!N.contains(host, at[0])) at = [host, 0];
    // empty inline elements and texts go
    for (let n of [a[0], b[0]]) {
      while (n !== host && N.contains(host, n) && !isBlock(n) && (isText(n) ? N.length(n) === 0 : !N.first(n) && !ATOMS.has(tag(n)) && tag(n) !== "br")) {
        const p = N.parent(n);
        if (at[0] === n) at = [p, N.index(n)];
        remove(n);
        n = p;
      }
    }
    if (sb !== eb && N.contains(host, eb) && N.contains(host, sb) && !CELLS.has(tag(eb)) && !CELLS.has(tag(sb))) {
      if (inside(eb, sb)) {
        // the rest of an outer block's line joins the inner one
        let x = sb;
        while (N.parent(x) !== eb) x = N.parent(x);
        unfill(sb);
        for (let c = N.next(x); c && !isBlock(c); c = N.next(x)) append(sb, c);
      } else {
        at = join(sb, eb, host, at);
      }
    }
    const block = blockOf(at[0], host);
    fill(block);
    if (isEmpty(block) || leaves(block).every((l) => tag(l) === "br" && leaves(block).length === 1)) {
      const br = leaves(block)[0];
      if (br) at = [N.parent(br), N.index(br)];
    }
    if (isText(at[0])) rebalance(at[0], at[1], host);
    return at;
  }

  // Put the content of block `eb` at the end of `sb`.
  function join(sb, eb, host, at) {
    unfill(sb);
    const only = leaves(eb);
    if (only.length === 1 && tag(only[0]) === "br") remove(only[0]);
    if (isText(at[0]) ? !N.contains(sb, at[0]) : at[0] === sb) at = [sb, kids(sb).length];
    const last = inside(sb, eb) ? null : N.last(sb);
    let ref = null;
    if (inside(sb, eb)) {
      ref = eb;
      while (N.parent(ref) !== sb) ref = N.parent(ref);
      at = [sb, N.index(ref)];
    }
    for (const c of kids(eb)) {
      if (isBlock(c)) break;
      insert(sb, c, ref);
    }
    let x = eb;
    while (x !== host && x !== sb && !inside(x, sb) && !kids(x).some((c) => isEl(c) || /\S/.test(N.text(c)))) {
      const p = N.parent(x);
      remove(x);
      x = p;
    }
    if (last && isText(last) && at[0] === sb) at = [last, N.length(last)];
    return at;
  }

  // ---------------------------------------------------------- inserting

  let typing = null; // inline styles for what is typed next

  // The caret after what is selected is gone.
  const caret = (host) => {
    const r = current();
    const a = [r.startContainer, r.startOffset], b = [r.endContainer, r.endOffset];
    return r.collapsed ? settle(a, host) : cut(...inner(a, b, host), host);
  };
  // A caret between two blocks is at the end of the first, or at the start
  // of the second.
  const settle = (at, host) => {
    const [n, o] = at;
    if (isText(n)) return at;
    const prev = o > 0 ? childAt(n, o - 1) : null, next = childAt(n, o);
    if (isBlock(prev) && tag(prev) !== "hr") {
      const l = leaves(prev), x = l[l.length - 1];
      return x ? point(x, tag(x) !== "br") : [prev, N.length(prev)];
    }
    if (isBlock(next) && tag(next) !== "hr" && !isText(prev)) return start(next);
    void host;
    return at;
  };
  // The ends of a selection, from the first to the last thing selected.
  const inner = (a, b, host) => {
    if (!N.contains(host, a[0])) a = [host, 0];
    if (!N.contains(host, b[0])) b = [host, kids(host).length];
    const x = beside(a, host, true), y = beside(b, host, false);
    if (!x || !y || N.cmpPoints(...point(x, false), ...point(y, true)) >= 0) return [a, b];
    if (!isText(a[0])) a = point(x, false);
    // (up to the start of a block means up to the end of the one before,
    // unless that is all there is)
    if (!isText(b[0]) && !(blockOf(b[0], host) !== blockOf(y, host) && blockOf(a[0], host) !== blockOf(y, host))) b = point(y, true);
    return [a, b];
  };

  function putText(at, text, host) {
    let [n, o] = at;
    if (!isText(n)) {
      const br = childAt(n, o);
      const prev = o > 0 ? childAt(n, o - 1) : null;
      if (isText(prev)) [n, o] = [prev, N.length(prev)];
      else if (isText(br)) [n, o] = [br, 0];
      else {
        const t = N.createText("");
        insert(n, t, br);
        [n, o] = [t, 0];
      }
    }
    if (!keepsSpace(n)) text = text.replace(/[ \t\r\n]/g, " ");
    splice(n, o, 0, text);
    const end = o + text.length;
    const block = blockOf(n, host);
    const br = beside([n, N.length(n)], block, true);
    if (tag(br) === "br") {
      const l = leaves(block);
      if (l[l.length - 1] === br && blockOf(br, host) === block) remove(br);
    }
    rebalance(n, end, host);
    rebalance(n, o, host);
    let to = [n, end];
    if (typing) {
      const r = ranges.make(n, o, n, end);
      for (const [name, v] of typing) inline(r, name, v, host);
      to = [r.endContainer, r.endOffset];
      typing = null;
    }
    return to;
  }

  const separator = { name: "div" };

  function insertBreak(at, host) {
    typing = null;
    const [n, o] = at;
    const p = isText(n) ? N.parent(n) : n;
    const i = split(at, p);
    const br = create("br");
    insert(p, br, childAt(p, i));
    const block = blockOf(p, host);
    const next = beside([p, i + 1], block, true);
    if (!next || blockOf(next, host) !== block) after(create("br"), br);
    void o;
    return [p, i + 1];
  }

  // Loose content of the host (or a cell) around a point goes into a new
  // block: from the point, or from the start of its line (`all`).
  function wrapLine(at, box, all) {
    let i = split(at, box);
    const list = kids(box);
    let end = i;
    while (list[end] && !isBlock(list[end]) && tag(list[end]) !== "br") end++;
    if (tag(list[end]) === "br") end++;
    if (all) while (i > 0 && !isBlock(list[i - 1]) && tag(list[i - 1]) !== "br") i--;
    const div = create(separator.name);
    insert(box, div, list[i]);
    for (const c of list.slice(i, end)) append(div, c);
    return div;
  }

  function insertParagraph(at, host) {
    typing = null;
    const block = blockOf(at[0], host);
    if (tag(block) === "pre" || N.attr(host, "contenteditable") === "plaintext-only" || !isBlock(host) && block === host && css(host, "display") === "inline") return insertBreak(at, host);
    if (block === host || CELLS.has(tag(block))) {
      const div = wrapLine(at, block, false);
      const prev = N.prev(div);
      if (!prev) before(create(separator.name), div), fill(N.prev(div));
      else if (tag(prev) === "br" && (!N.prev(prev) || tag(N.prev(prev)) === "br" || isBlock(N.prev(prev)))) {
        const line = create(separator.name);
        before(line, prev);
        append(line, prev);
      }
      fill(div);
      return start(div);
    }
    if (tag(block) === "li" && isEmpty(block) || tag(block) === "li" && leaves(block).length === 1 && tag(leaves(block)[0]) === "br") {
      const out = leaveList(block, host);
      return start(out);
    }
    const parent = N.parent(block);
    const atEnd = (() => { const x = beside(at, block, true); return !x || tag(x) === "br" && !beside(point(x, true), block, true); })();
    const i = split(at, parent);
    let next = childAt(parent, i);
    if (!beside(at, block, false) && N.index(block) === i) {
      // at the start: an empty one goes before
      const twin = N.clone(block, false);
      if (N.attr(twin, "id") !== null) N.removeAttr(twin, "id");
      before(twin, block);
      fill(twin);
      fill(block);
      return start(block);
    }
    if (atEnd) {
      if (next && next !== block && isEmpty(next) && tag(next) === tag(block) && N.index(block) === i - 1 && !N.first(next)) remove(next);
      next = /^h[1-6]$/.test(tag(block)) ? create(separator.name) : N.clone(block, false);
      if (N.attr(next, "id") !== null) N.removeAttr(next, "id");
      after(next, block);
      // styles of what was before go on
      if (tag(next) !== separator.name || tag(block) === separator.name) carry(at[0], block, next);
      const br = leaves(block);
      if (br.length > 1 && tag(br[br.length - 1]) === "br" && tag(br[br.length - 2]) !== "br") remove(br[br.length - 1]);
    }
    fill(block);
    fill(next);
    return start(next);
  }
  // Clones of the inline elements between `n` and `block`, in `into`.
  function carry(n, block, into) {
    const chain = [];
    for (let p = isText(n) ? N.parent(n) : n; p !== block && inside(block, p); p = N.parent(p)) if (tag(p) !== "a") chain.unshift(p);
    for (const c of chain) {
      const twin = N.clone(c, false);
      append(into, twin);
      into = twin;
    }
  }
  const start = (block) => {
    const l = leaves(block)[0];
    if (!l) return [block, 0];
    return point(l, false);
  };

  // Take a list item out of its list: to the list around that, or into a
  // block of its own.
  function leaveList(li, host) {
    const list = N.parent(li);
    const outer = N.parent(list);
    const rest = [];
    for (let n = N.next(li); n; n = N.next(n)) rest.push(n);
    if (rest.some(isEl)) {
      const twin = N.clone(list, false);
      after(twin, list);
      for (const n of rest) append(twin, n);
    }
    let to = li;
    if (tag(outer) === "li") after(li, outer);
    else if (LISTS.has(tag(outer))) after(li, list);
    else {
      after(li, list);
      to = kids(li).length === 1 && isBlock(N.first(li)) ? N.first(li) : create(separator.name);
      if (N.parent(to) !== li) {
        moveKids(li, to, null);
        before(to, li);
        remove(li);
      } else unwrap(li);
    }
    if (!kids(list).some(isEl)) remove(list);
    void host;
    return to;
  }

  const parse = (html, host) => N.fragmentHTML(isBlock(host) ? host : N.document().body, html);

  function putHTML(at, html, host) {
    typing = null;
    const f = parse(html, host);
    for (const s of N.query(f, "script,meta,link,title", true)) N.remove(s);
    const list = kids(f);
    if (!list.length) return at;
    let block = blockOf(at[0], host);
    const last = list[list.length - 1];
    if (list.some(isBlock)) {
      let i;
      if (block === host || CELLS.has(tag(block))) i = split(at, block);
      else if (tag(block) === "li" && !list.some((n) => tag(n) === "li")) i = split(at, block);
      else {
        const empty = leaves(block).every((l) => tag(l) === "br");
        const p = N.parent(block);
        i = empty ? N.index(block) + 1 : split(at, p);
        for (const x of [childAt(p, i - 1), childAt(p, i)]) if (x && x !== block && isBlock(x) && !N.first(x)) { if (N.index(x) < i) i--; remove(x); }
        if (empty) {
          remove(block);
          i--;
        }
        block = p;
      }
      const ref = childAt(block, i);
      if (tag(ref) === "br" && !N.next(ref)) remove(ref);
      for (const n of list) insert(block, n, N.parent(ref || n) === block ? ref : null);
    } else {
      const p = isText(at[0]) ? N.parent(at[0]) : at[0];
      const ref = childAt(p, split(at, p));
      for (const n of list) insert(p, n, ref);
      const br = beside(point(last, true), block, true);
      if (tag(br) === "br" && !beside(point(br, true), block, true)) remove(br);
    }
    const l = leaves(last);
    return l.length ? point(l[l.length - 1], true) : point(last, true);
  }

  const putLines = (at, text, host) => {
    const lines = text.replace(/\r\n?/g, "\n").split("\n");
    const pre = keepsSpace(at[0]) || N.attr(host, "contenteditable") === "plaintext-only";
    if (pre && keepsSpace(at[0])) return putText(at, lines.join("\n"), host);
    lines.forEach((l, i) => {
      if (i) at = pre ? insertBreak(at, host) : insertParagraph(at, host);
      if (l) at = putText(at, l, host);
    });
    return at;
  };

  // ---------------------------------------------------------- inline styles

  const color = (v) => {
    const el = create("i");
    el.style.color = v;
    return el.style.color ? v : null;
  };
  const hex = (v) => {
    const m = /^rgba?\((\d+), (\d+), (\d+)/.exec(N.color ? N.color(v) : v);
    return m ? "#" + m.slice(1).map((x) => (+x + 256).toString(16).slice(1)).join("") : v;
  };
  const has = (n, tags, host) => {
    for (; n && n !== N.parent(host); n = N.parent(n)) if (tags.includes(tag(n))) return n;
    return null;
  };
  // `tags`: elements that mean the style; `prop`: what else sets it; `on`:
  // is it on at a node; `make`: the element for it.
  const INLINE = {
    bold: { tags: ["b", "strong"], prop: "font-weight", on: (n) => +css(n, "font-weight") >= 600 || css(n, "font-weight") === "bold", make: () => create("b"), css: ["font-weight", "bold", "normal"] },
    italic: { tags: ["i", "em"], prop: "font-style", on: (n) => css(n, "font-style") !== "normal", make: () => create("i"), css: ["font-style", "italic", "normal"] },
    underline: { tags: ["u"], line: "underline", make: () => create("u") },
    strikethrough: { tags: ["strike", "s", "del"], line: "line-through", make: () => create("strike") },
    superscript: { tags: ["sup"], not: "subscript", make: () => create("sup") },
    subscript: { tags: ["sub"], not: "superscript", make: () => create("sub") },
    forecolor: { attr: "color", prop: "color", make: (v) => (cssMode ? null : create("font", { color: hex(v) })) },
    hilitecolor: { prop: "background-color", make: () => null },
    fontname: { attr: "face", prop: "font-family", make: (v) => (cssMode ? null : create("font", { face: v })) },
    fontsize: { attr: "size", prop: "font-size", make: (v) => create("font", { size: v }) },
    createlink: { tags: ["a"], make: (v) => create("a", { href: v }) },
  };
  INLINE.backcolor = INLINE.hilitecolor;
  let cssMode = false;

  const lined = (n, what, host) => {
    for (; n && n !== N.parent(host); n = N.parent(n)) if (isEl(n) && css(n, "text-decoration-line").includes(what)) return true;
    return false;
  };
  const isOn = (n, name, host) => {
    const d = INLINE[name];
    if (d.on) return d.on(n);
    if (d.line) return lined(n, d.line, host);
    return !!has(n, d.tags, host);
  };

  // The texts and pictures in a range, split at its ends.
  const covered = (r, host) => {
    if (r.collapsed) return [];
    let [a, ao, b, bo] = [r.startContainer, r.startOffset, r.endContainer, r.endOffset];
    if (isText(b) && bo > 0 && bo < N.length(b)) {
      split([b, bo], N.parent(b));
      if (a !== b) r.setEnd(b, bo);
    }
    if (isText(a) && ao > 0 && ao < N.length(a)) {
      const same = a === b;
      split([a, ao], N.parent(a));
      const t = N.next(a);
      if (same) r.setEnd(t, N.length(t));
      r.setStart(t, 0);
      a = t;
    }
    return leaves(host).filter((l) => {
      if (tag(l) === "br") return false;
      const [p, q] = [point(l, false), point(l, true)];
      return N.cmpPoints(...p, r.startContainer, r.startOffset) >= 0 && N.cmpPoints(...q, r.endContainer, r.endOffset) <= 0;
    });
  };

  // Take a style off the texts `list`: off the elements that give it.
  const strip = (list, d, host) => {
    const gives = (n) => isEl(n) && ((d.tags || []).includes(tag(n)) || d.attr && tag(n) === "font" && N.attr(n, d.attr) !== null || (d.prop || d.line) && (N.attr(n, "style") || "") && n.style.getPropertyValue(d.line ? "text-decoration" : d.prop) !== "");
    for (const l of list) {
      for (;;) {
        let e = null;
        for (let p = l; p !== host; p = N.parent(p)) if (gives(p) && !isBlock(p)) { e = p; break; }
        if (!e) break;
        // only the listed part of it
        const own = list.filter((x) => N.contains(e, x));
        const p = N.parent(e);
        split(point(own[own.length - 1], true), p);
        const i = split(point(own[0], false), p);
        const at = childAt(p, i);
        if (d.attr && tag(at) === "font") setAttr(at, d.attr, null);
        if ((d.prop || d.line) && N.attr(at, "style")) {
          const old = N.attr(at, "style");
          at.style.removeProperty(d.line ? "text-decoration" : d.prop);
          const now = N.attr(at, "style");
          N.setAttr(at, "style", old);
          setAttr(at, "style", now || null);
        }
        const bare = !attrs(at).length;
        if ((d.tags || []).includes(tag(at)) || (tag(at) === "font" || tag(at) === "span") && bare) unwrap(at);
      }
    }
  };

  const wrap = (list, make, host) => {
    const set = new Set(list);
    const groups = [];
    for (let l of list) {
      // as high as everything under it is meant, below the block
      for (let p = N.parent(l); p !== host && !isBlock(p) && list.length > leaves(p).filter((x) => set.has(x)).length && leaves(p).every((x) => set.has(x)); p = N.parent(p)) l = p;
      const g = groups[groups.length - 1];
      const prev = g && g[g.length - 1];
      if (prev === l) continue;
      if (prev && N.next(prev) === l) g.push(l);
      else groups.push([l]);
    }
    for (const g of groups) {
      const el = make();
      before(el, g[0]);
      for (const n of g) append(el, n);
    }
  };

  // Set (or with `v` false, unset) an inline style on a range.
  function inline(r, name, v, host) {
    const d = INLINE[name];
    const list = covered(r, host);
    if (!list.length) return;
    strip(list, d, host);
    if (d.not && v !== false) strip(list, INLINE[d.not], host);
    if (v !== false) {
      const off = d.on || d.line ? list.filter((l) => !isOn(l, name, host)) : list;
      const styled = (v) => () => {
        const s = create("span");
        s.style.setProperty(d.css ? d.css[0] : d.line ? "text-decoration" : d.prop, v);
        return s;
      };
      const el = !(cssMode && (d.css || d.line)) && d.make(v);
      wrap(off, el ? () => N.clone(el, false) : styled(d.css ? d.css[1] : d.line || v), host);
    } else if (d.css) {
      // still on: from the style of a block or a heading
      const on = list.filter((l) => isOn(l, name, host));
      wrap(on, () => {
        const s = create("span");
        s.style.setProperty(d.css[0], d.css[2]);
        return s;
      }, host);
    }
    const [x, y] = [list[0], list[list.length - 1]];
    r.setStart(...point(x, false));
    r.setEnd(...point(y, true));
  }

  // ---------------------------------------------------------- blocks

  // The lowest blocks with something of the selection in them; loose lines
  // get one.
  function blocks(r, host) {
    const out = [];
    let list = [];
    const [a, b] = inner([r.startContainer, r.startOffset], [r.endContainer, r.endOffset], host);
    if (!r.collapsed) {
      list = leaves(host).filter((l) => N.cmpPoints(...point(l, true), ...a) > 0 && N.cmpPoints(...point(l, false), ...b) < 0);
    }
    if (!list.length) {
      const near = beside(a, blockOf(a[0], host), true) || beside(a, blockOf(a[0], host), false);
      list = near ? [near] : [];
      if (!near) {
        const block = blockOf(a[0], host);
        if (block !== host) return [block];
        fill(host);
        list = leaves(host);
      }
    }
    for (const l of list) {
      let k = blockOf(l, host);
      if (k === host || CELLS.has(tag(k))) {
        if (out.some((o) => N.contains(o, l))) continue;
        k = wrapLine(point(l, false), k, true);
      }
      if (!out.includes(k)) out.push(k);
    }
    return out;
  }

  const rename = (el, name) => {
    if (tag(el) === name) return el;
    const to = create(name);
    for (const k of attrs(el)) N.setAttr(to, k, N.attr(el, k));
    before(to, el);
    moveKids(el, to, null);
    remove(el);
    return to;
  };

  const listOf = (b, host) => {
    for (let n = b; n !== host; n = N.parent(n)) if (tag(n) === "li" && LISTS.has(tag(N.parent(n)))) return n;
    return null;
  };

  function toggleList(r, name, host) {
    const items = blocks(r, host);
    const lis = items.map((b) => listOf(b, host));
    if (lis.every((l) => l && tag(N.parent(l)) === name)) {
      for (const l of new Set(lis)) leaveList(l, host);
      return;
    }
    let list = null;
    for (const [i, b] of items.entries()) {
      const li = lis[i];
      if (li) {
        const l = N.parent(li);
        if (tag(l) !== name) rename(l, name);
        continue;
      }
      const prev = N.prev(b);
      if (!list || N.next(list) !== b) {
        if (prev && tag(prev) === name) list = prev;
        else {
          list = create(name);
          before(list, b);
        }
      }
      const item = create("li");
      append(list, item);
      if (["p", "div"].includes(tag(b))) {
        moveKids(b, item, null);
        remove(b);
      } else append(item, b);
    }
    if (list && N.next(list) && tag(N.next(list)) === name) {
      moveKids(N.next(list), list, null);
      remove(N.next(list));
    }
  }

  function indent(r, host) {
    let quote = null;
    const seen = new Set();
    for (const b of blocks(r, host)) {
      const li = listOf(b, host);
      if (li) {
        if (seen.has(li)) continue;
        seen.add(li);
        const list = N.parent(li), prev = N.prev(li);
        let sub = prev && LISTS.has(tag(prev)) ? prev : null;
        if (!sub) {
          sub = N.clone(list, false);
          before(sub, li);
        }
        append(sub, li);
        continue;
      }
      if (!quote || N.next(quote) !== b) {
        quote = create("blockquote", { style: "margin: 0 0 0 40px; border: none; padding: 0px;" });
        before(quote, b);
      }
      append(quote, b);
    }
  }

  function outdent(r, host) {
    for (const b of blocks(r, host)) {
      const li = listOf(b, host);
      if (li) {
        leaveList(li, host);
        continue;
      }
      let q = b;
      while (q !== host && tag(q) !== "blockquote") q = N.parent(q);
      if (q === host) continue;
      if (q === b) {
        rename(b, separator.name);
        continue;
      }
      let top = b;
      while (N.parent(top) !== q) top = N.parent(top);
      const rest = kids(q).slice(N.index(top) + 1);
      if (rest.some(isEl)) {
        const twin = N.clone(q, false);
        after(twin, q);
        for (const n of rest) append(twin, n);
      }
      after(top, q);
      if (!kids(q).some(shows) && !kids(q).some(isEl)) remove(q);
    }
  }

  // ---------------------------------------------------------- undo

  const undone = [], redone = [];
  let group = null; // the typing that goes on in one step
  const MAX = 300;
  const where = () => {
    const s = D.selection;
    return s.anchorNode && [s.anchorNode, s.anchorOffset, s.focusNode, s.focusOffset];
  };
  const put = (w) => {
    if (w && N.connected(w[0]) && N.connected(w[2])) select(w[0], Math.min(w[1], N.length(w[0])), w[2], Math.min(w[3], N.length(w[2])));
  };
  // Run `f` as one step that can be undone; it returns the new caret.
  function step(kind, f) {
    const was = where();
    log = [];
    let at;
    const before = log;
    try {
      at = f();
    } finally {
      log = null;
      if (at) select(...at, ...(at.length === 4 ? [] : at));
      if (before.length) {
        redone.length = 0;
        const now = where();
        const same = group && group.kind === kind && kind !== "" && was && group.now && was.every((x, i) => x === group.now[i]);
        if (same) {
          group.ops.push(...before);
          group.now = now;
        } else {
          group = { kind, ops: before, was, now };
          undone.push(group);
          if (undone.length > MAX) undone.shift();
        }
      }
    }
  }
  function history(redo) {
    group = null;
    const s = (redo ? redone : undone).pop();
    if (!s) return false;
    try {
      if (redo) for (const o of s.ops) o[1]();
      else for (let i = s.ops.length - 1; i >= 0; i--) s.ops[i][0]();
    } catch (_) {
      // the page changed what this was about: the steps are worthless
      undone.length = redone.length = 0;
      return false;
    }
    put(redo ? s.now : s.was);
    (redo ? undone : redone).push(s);
    return true;
  }

  // ---------------------------------------------------------- what keys do

  const FORMAT = { formatBold: "bold", formatItalic: "italic", formatUnderline: "underline" };
  const DELETE = {
    deleteContentBackward: ["character", false], deleteContentForward: ["character", true],
    deleteWordBackward: ["word", false], deleteWordForward: ["word", true],
    deleteSoftLineBackward: ["lineboundary", false], deleteSoftLineForward: ["lineboundary", true],
  };

  function erase(type, host) {
    const r = current();
    if (!r.collapsed) return caret(host);
    const at = settle([r.startContainer, r.startOffset], host);
    const [by, forward] = DELETE[type];
    const block = blockOf(at[0], host);
    // nothing before it in its block: a list item leaves its list, an empty
    // block goes
    if (!forward && !beside(at, block, false)) {
      const li = tag(block) === "li" ? block : tag(N.parent(block)) === "li" && !N.prev(block) ? N.parent(block) : null;
      const prior = li && N.prev(li) && beside(point(li, false), host, false);
      if (li && !prior) return start(leaveList(li, host));
      if (block !== host && !beside(at, host, false)) {
        if (!leaves(block).every((l) => tag(l) === "br")) return at;
        const p = N.parent(block), i = N.index(block);
        if (CELLS.has(tag(block))) return at;
        remove(block);
        return p === host || N.first(p) ? [p, i] : (fill(p), start(p));
      }
    }
    let to = N.moveCaret(...at, by, forward);
    if (!to || to[0] === at[0] && to[1] === at[1]) return at;
    if (!N.contains(host, to[0])) return at;
    if (CELLS.has(tag(block)) && blockOf(to[0], host) !== block) return at;
    // over a break or a picture: exactly that
    const next = beside(at, host, forward);
    if (next && !isText(next) && by === "character" && blockOf(next, host) === block) to = point(next, forward);
    return forward ? cut(at, to, host) : cut(to, at, host);
  }

  function perform(type, data, host, html) {
    if (type in DELETE) return erase(type, host);
    switch (type) {
      case "insertText":
      case "insertCompositionText":
        return putText(caret(host), data || "", host);
      case "insertFromPaste":
        return html ? putHTML(caret(host), html, host) : putLines(caret(host), data || "", host);
      case "insertParagraph":
        return insertParagraph(caret(host), host);
      case "insertLineBreak":
        return insertBreak(caret(host), host);
      case "deleteByCut":
        return caret(host);
    }
    return null;
  }

  const hostNow = () => {
    const r = current();
    const h = r && N.editingHost(r.startContainer);
    return h && N.contains(h, r.endContainer) ? h : null;
  };
  // The `beforeinput` and `input` events.
  function event(type, host, inputType, data, cancelable) {
    const init = { bubbles: true, composed: true, cancelable, inputType, data };
    if (inputType === "insertFromPaste") {
      init.data = null;
      init.dataTransfer = new DataTransfer();
      init.dataTransfer.setData("text/plain", data || "");
    }
    if (cancelable) {
      const r = current();
      let [a, b] = [[r.startContainer, r.startOffset], [r.endContainer, r.endOffset]];
      if (r.collapsed && DELETE[inputType]) {
        const to = N.moveCaret(...a, ...DELETE[inputType]);
        if (to) DELETE[inputType][1] ? (b = to) : (a = to);
      }
      init.targetRanges = [new StaticRange({ startContainer: a[0], startOffset: a[1], endContainer: b[0], endOffset: b[1] })];
    }
    return fire(host, new InputEvent(type, init));
  }

  // The user's edit; false when a listener canceled it.
  function edit(host, type, data) {
    if (!hostNow()) {
      select(host, 0, host, 0);
      if (!hostNow()) return false;
    }
    if (!event("beforeinput", host, type, data, true)) return false;
    // (a listener may have moved the selection)
    const h = hostNow();
    if (!h) return false;
    if (type === "historyUndo" || type === "historyRedo") {
      if (!history(type === "historyRedo")) return true;
    } else if (type in FORMAT) toggle(FORMAT[type], h);
    else step(type === "insertText" || type.startsWith("deleteContent") ? type : "", () => perform(type, data, h));
    event("input", h, type, data, false);
    return true;
  }

  // ---------------------------------------------------------- execCommand

  const allOn = (name, host) => {
    const r = current();
    if (typing && typing.has(name)) return typing.get(name) !== false;
    const a = [r.startContainer, r.startOffset];
    if (r.collapsed) return isOn(a[0], name, host);
    const list = leaves(host).filter((l) => tag(l) !== "br" && N.cmpPoints(...point(l, true), ...a) > 0 && N.cmpPoints(...point(l, false), r.endContainer, r.endOffset) < 0);
    return list.length > 0 && list.every((l) => isOn(l, name, host));
  };
  function style(name, v, host) {
    const r = current();
    if (r.collapsed) {
      typing = typing || new Map();
      typing.set(name, v);
      return;
    }
    step("", () => {
      const w = ranges.make(r.startContainer, r.startOffset, r.endContainer, r.endOffset);
      inline(w, name, v, host);
      return [w.startContainer, w.startOffset, w.endContainer, w.endOffset];
    });
  }
  const toggle = (name, host) => style(name, allOn(name, host) ? false : true, host);

  // Keep the selection on the same text while blocks change around it.
  const around = (f) => (v, host) => {
    step("", () => {
      const r = current(), collapsed = r.collapsed;
      const w = ranges.make(r.startContainer, r.startOffset, r.endContainer, r.endOffset);
      const ends = [[r.startContainer, r.startOffset], [r.endContainer, r.endOffset]].map(([n, o]) => {
        const forward = n === r.startContainer && o === r.startOffset;
        return isText(n) ? [n, o] : [beside([n, o], host, forward) || n, forward ? 0 : -1];
      });
      f(w, v, host);
      const [a, b] = ends.map(([n, o]) => {
        if (!N.contains(host, n)) return start(host);
        return isText(n) ? [n, o < 0 ? N.length(n) : o] : isEl(n) && !shows(n) ? start(n) : point(n, o < 0);
      });
      return collapsed ? a : [...a, ...b];
    });
    return true;
  };
  const justify = (align) => around((r, v, host) => {
    for (const b of blocks(r, host)) {
      const old = N.attr(b, "style");
      b.style.textAlign = align;
      const now = N.attr(b, "style");
      old === null ? N.removeAttr(b, "style") : N.setAttr(b, "style", old);
      setAttr(b, "style", now);
    }
  });
  const put1 = (f) => (v, host) => {
    step("", () => f(caret(host), v, host));
    return true;
  };
  const FORMATS = new Set(["address", "article", "aside", "blockquote", "dd", "div", "dl", "dt", "footer", "h1", "h2", "h3", "h4", "h5", "h6", "header", "hgroup", "main", "nav", "p", "pre", "section"]);

  const COMMANDS = {
    delete: (v, host) => { step("", () => erase("deleteContentBackward", host)); return true; },
    forwarddelete: (v, host) => { step("", () => erase("deleteContentForward", host)); return true; },
    inserttext: put1((at, v, host) => putLines(at, v, host)),
    inserthtml: put1((at, v, host) => putHTML(at, v, host)),
    insertparagraph: put1((at, v, host) => insertParagraph(at, host)),
    insertlinebreak: put1((at, v, host) => insertBreak(at, host)),
    insertimage: put1((at, v, host) => {
      const img = N.outerHTML(create("img", { src: v }));
      return putHTML(at, img, host);
    }),
    inserthorizontalrule: put1((at, v, host) => putHTML(at, "<hr>", host)),
    insertunorderedlist: around((r, v, host) => toggleList(r, "ul", host)),
    insertorderedlist: around((r, v, host) => toggleList(r, "ol", host)),
    indent: around((r, v, host) => indent(r, host)),
    outdent: around((r, v, host) => outdent(r, host)),
    justifyleft: justify("left"),
    justifycenter: justify("center"),
    justifyright: justify("right"),
    justifyfull: justify("justify"),
    formatblock: (v, host) => {
      const name = v.toLowerCase().replace(/^<|>$/g, "");
      if (!FORMATS.has(name)) return false;
      return around((r) => {
        for (const b of blocks(r, host)) tag(b) === "li" ? wrap(leaves(b), () => create(name), b) : rename(b, name);
      })(v, host);
    },
    createlink: (v, host) => v !== "" && (style("createlink", v, host), true),
    unlink: (v, host) => {
      const r = current();
      const a = has(r.startContainer, ["a"], host);
      if (r.collapsed && a) step("", () => { const p = [r.startContainer, r.startOffset]; if (p[0] === a) return null; unwrap(a); return p; });
      else style("createlink", false, host);
      return true;
    },
    removeformat: (v, host) => {
      if (current().collapsed) typing = null;
      else {
        step("", () => {
          const r = current();
          const w = ranges.make(r.startContainer, r.startOffset, r.endContainer, r.endOffset);
          for (const k in INLINE) if (k !== "createlink") inline(w, k, false, host);
          const plain = { tags: ["span", "font", "code", "big", "small", "mark", "q", "tt", "var", "kbd", "samp", "ins", "dfn", "cite", "bdo", "abbr", "acronym"] };
          strip(covered(w, host), plain, host);
          return [w.startContainer, w.startOffset, w.endContainer, w.endOffset];
        });
      }
      return true;
    },
    undo: () => history(false),
    redo: () => history(true),
  };
  for (const k of ["bold", "italic", "underline", "strikethrough", "superscript", "subscript"]) COMMANDS[k] = (v, host) => (toggle(k, host), true);
  for (const k of ["forecolor", "hilitecolor", "backcolor"]) COMMANDS[k] = (v, host) => color(v) !== null && (style(k, v, host), true);
  COMMANDS.fontname = (v, host) => (style("fontname", v, host), true);
  COMMANDS.fontsize = (v, host) => {
    const n = parseInt(v, 10);
    if (!(n >= 0) && !/^[+-]/.test(v)) return false;
    const size = Math.max(1, Math.min(7, /^\s*[+-]/.test(v) ? 3 + n : n));
    style("fontsize", String(size), host);
    return true;
  };

  const INPUT_TYPES = {
    bold: "formatBold", italic: "formatItalic", underline: "formatUnderline", strikethrough: "formatStrikeThrough", superscript: "formatSuperscript", subscript: "formatSubscript",
    forecolor: "formatFontColor", backcolor: "formatBackColor", hilitecolor: "formatBackColor", fontname: "formatFontName", removeformat: "formatRemove",
    inserttext: "insertText", insertparagraph: "insertParagraph", insertlinebreak: "insertLineBreak", insertunorderedlist: "insertUnorderedList", insertorderedlist: "insertOrderedList",
    inserthorizontalrule: "insertHorizontalRule", createlink: "insertLink", delete: "deleteContentBackward", forwarddelete: "deleteContentForward", indent: "formatIndent", outdent: "formatOutdent",
    justifyleft: "formatJustifyLeft", justifycenter: "formatJustifyCenter", justifyright: "formatJustifyRight", justifyfull: "formatJustifyFull", undo: "historyUndo", redo: "historyRedo",
  };

  // `copy` and `cut` for a script: from a text field or the page.
  function copy(cutting) {
    const f = N.active();
    const field = f && (N.local(f) === "textarea" || N.local(f) === "input" && f.selectionStart !== null) ? f : null;
    const [a, b] = field ? N.fieldSelection(field) : [0, 0];
    const r = current();
    const text = field && a < b && N.attr(field, "type") !== "password" ? N.value(field).slice(a, b) : r ? N.textOf(r[D.I]) : "";
    const set = clipboardEvent(field, cutting ? "cut" : "copy", text);
    const out = set === null ? text : set;
    if (out === "" || !N.copy(out)) return false;
    if (cutting && set === null) {
      if (field && a < b) {
        field.setRangeText("", a, b, "end");
        fire(field, new InputEvent("input", { bubbles: true, composed: true, inputType: "deleteByCut" }));
      } else if (hostNow()) edit(hostNow(), "deleteByCut", null);
    }
    return true;
  }

  // Commands on a text field that has the focus.
  function inField(f, name, v) {
    const [a, b] = N.fieldSelection(f);
    const put = (s, e, text, type) => {
      if (s === e && text === "") return false;
      f.setRangeText(text, s, e, "end");
      fire(f, new InputEvent("input", { bubbles: true, composed: true, inputType: type, data: type === "insertText" ? text : null }));
      return true;
    };
    if (name === "inserttext") return put(a, b, v, "insertText");
    if (name === "delete") return put(a === b ? Math.max(0, a - 1) : a, b, "", "deleteContentBackward");
    if (name === "forwarddelete") return put(a, a === b ? b + 1 : b, "", "deleteContentForward");
    return false;
  }
  const field = () => {
    const f = N.active();
    return f && ["input", "textarea"].includes(N.local(f)) && f.selectionStart !== null && N.attr(f, "readonly") === null ? f : null;
  };

  const OTHER = ["copy", "cut", "paste", "selectall", "stylewithcss", "usecss", "defaultparagraphseparator", "enableobjectresizing", "enableinlinetableediting"];
  const supported = (name) => Object.hasOwn(COMMANDS, name) || OTHER.includes(name) && name !== "paste";
  const enabled = (name) => {
    if (name === "copy" || name === "cut") return N.mayCopy();
    if (name === "undo" || name === "redo") return (name === "undo" ? undone : redone).length > 0;
    return supported(name) && (OTHER.includes(name) || hostNow() !== null || field() !== null && ["inserttext", "delete", "forwarddelete"].includes(name));
  };
  let busy = false;
  function exec(name, value) {
    const v = value == null ? "" : String(value);
    switch (name) {
      case "copy": return copy(false);
      case "cut": return copy(true);
      case "selectall": {
        const f = field();
        if (f) return f.select(), true;
        const root = hostNow() || N.document().body;
        if (root) D.selection.selectAllChildren(root);
        return !!root;
      }
      case "stylewithcss": return (cssMode = v.toLowerCase() !== "false"), true;
      case "usecss": return (cssMode = v.toLowerCase() === "false"), true;
      case "defaultparagraphseparator":
        if (!["div", "p"].includes(v.toLowerCase())) return false;
        separator.name = v.toLowerCase();
        return true;
    }
    if (!Object.hasOwn(COMMANDS, name) || busy) return false;
    const f = field();
    if (f) return inField(f, name, v);
    const host = hostNow();
    if (!host) return false;
    busy = true;
    let ok;
    try {
      ok = COMMANDS[name](v, host);
    } finally {
      busy = false;
    }
    if (ok) fire(host, new InputEvent("input", { bubbles: true, composed: true, inputType: INPUT_TYPES[name] || "", data: name === "inserttext" ? v : null }));
    return ok;
  }
  function state(name) {
    const host = hostNow();
    if (name === "stylewithcss") return cssMode;
    if (!host) return false;
    const at = current().startContainer;
    if (name in INLINE && COMMANDS[name] && !["forecolor", "hilitecolor", "backcolor", "fontname", "fontsize", "createlink"].includes(name)) return allOn(name, host);
    if (name === "insertunorderedlist" || name === "insertorderedlist") {
      const li = listOf(at, host);
      return !!li && tag(N.parent(li)) === (name === "insertorderedlist" ? "ol" : "ul");
    }
    if (name.startsWith("justify")) {
      const v = css(blockOf(at, host), "text-align");
      return { justifyleft: ["left", "start"], justifycenter: ["center"], justifyright: ["right", "end"], justifyfull: ["justify"] }[name].includes(v);
    }
    return false;
  }
  function value(name) {
    if (name === "defaultparagraphseparator") return separator.name;
    const host = hostNow();
    if (!host) return "";
    const at = current().startContainer;
    switch (name) {
      case "forecolor": return css(at, "color");
      case "backcolor":
      case "hilitecolor": {
        let n = isText(at) ? N.parent(at) : at;
        while (n && isEl(n) && css(n, "background-color") === "rgba(0, 0, 0, 0)") n = N.parent(n);
        return n && isEl(n) ? css(n, "background-color") : "rgba(0, 0, 0, 0)";
      }
      case "fontname": return css(at, "font-family");
      case "fontsize": {
        const px = parseFloat(css(at, "font-size"));
        return String([10, 13, 16, 18, 24, 32, 48].reduce((b, s, i, l) => (Math.abs(s - px) < Math.abs(l[b - 1] - px) ? i + 1 : b), 1));
      }
      case "formatblock": {
        for (let n = at; n !== N.parent(host); n = N.parent(n)) if (FORMATS.has(tag(n)) && n !== host) return tag(n);
        return "";
      }
    }
    return Object.hasOwn(COMMANDS, name) ? String(state(name)) : "";
  }
  const mixed = (name) => {
    const host = hostNow();
    if (!host || !(name in INLINE) || current().collapsed) return false;
    const r = current();
    const list = leaves(host).filter((l) => tag(l) !== "br" && r.intersectsNode(l));
    return list.some((l) => isOn(l, name, host)) && !list.every((l) => isOn(l, name, host));
  };

  void domError;
  return { edit, exec, supported, enabled, state, value, mixed };
}
