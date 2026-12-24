// Shadow trees: attachShadow, ShadowRoot, slots, adopted style sheets and
// the path of events. The tree itself is the engine's (js/shadow.rs).
// Returns what dom.js's `dispatch` uses where there are shadow trees.
function installShadow(N, G, D) {
  const { I, hidden, define, domError, fire, isNode, Event, Element, Text, Document, ShadowRoot, CSSStyleSheet, tokenList, reflect, defineHandlers, sheetChanged, shadowAllowed } = D;
  const fail = (on, name, why, kind = "NotSupportedError") => domError(kind, "Failed to execute '" + name + "' on '" + on + "': " + why);

  // ---------------------------------------------------------- hosts

  const openSlot = (node) => {
    const slot = N.assignedSlot(node);
    const info = slot && N.shadowInfo(N.root(slot));
    return info && info[1] ? slot : null;
  };
  define(Element.prototype, {
    attachShadow(init) {
      if (!init || (init.mode !== "open" && init.mode !== "closed")) {
        throw new TypeError("Failed to execute 'attachShadow' on 'Element': The provided value is not a valid ShadowRootInit: 'mode' must be 'open' or 'closed'.");
      }
      const assignment = init.slotAssignment === undefined ? "named" : String(init.slotAssignment);
      if (assignment !== "named" && assignment !== "manual") {
        throw new TypeError("Failed to execute 'attachShadow' on 'Element': '" + assignment + "' is not a valid enum value of type SlotAssignmentMode.");
      }
      if (!shadowAllowed(this)) throw fail("Element", "attachShadow", "attachShadow() is disabled by disabledFeatures static field.");
      return N.attachShadow(this, init.mode === "open", !!init.delegatesFocus, assignment === "manual", !!init.clonable, !!init.serializable);
    },
    get shadowRoot() {
      const root = N.shadowRootOf(this);
      return root && N.shadowInfo(root)[1] ? root : null;
    },
    get assignedSlot() { return openSlot(this); },
    set slot(v) { N.setAttr(this, "slot", String(v)); },
    get slot() { return N.attr(this, "slot") || ""; },
    get part() { return tokenList(this, "part"); },
    set part(v) { N.setAttr(this, "part", String(v)); },
    setHTMLUnsafe(html) { N.setHTMLUnsafe(this, String(html)); },
    getHTML() { return N.innerHTML(this); },
  });
  define(Text.prototype, {
    get assignedSlot() { return openSlot(this); },
  });

  // ---------------------------------------------------------- the root

  const info = (root) => {
    const i = N.shadowInfo(root);
    if (!i) throw new TypeError("Illegal invocation");
    return i;
  };
  define(ShadowRoot.prototype, {
    get host() { return info(this)[0]; },
    get mode() { return info(this)[1] ? "open" : "closed"; },
    get delegatesFocus() { return info(this)[2]; },
    get slotAssignment() { return info(this)[3] ? "manual" : "named"; },
    get clonable() { return info(this)[4]; },
    get serializable() { return info(this)[5]; },
    get innerHTML() { return N.innerHTML(this); },
    set innerHTML(v) { N.setInnerHTML(this, v === null ? "" : String(v)); },
    setHTMLUnsafe(html) { N.setHTMLUnsafe(this, String(html)); },
    getHTML() { return N.innerHTML(this); },
    cloneNode() { throw fail("Node", "cloneNode", "ShadowRoot nodes are not clonable."); },
    get activeElement() {
      const a = N.active();
      const seen = a && N.retarget(a, this);
      return seen && N.root(seen) === this ? seen : null;
    },
    elementFromPoint(x, y) {
      const n = N.hit(+x, +y);
      return n && N.retarget(n, this);
    },
    elementsFromPoint(x, y) {
      const n = this.elementFromPoint(x, y);
      return n ? [n] : [];
    },
    get styleSheets() { return []; },
    get fullscreenElement() { return null; },
    get pointerLockElement() { return null; },
    get pictureInPictureElement() { return null; },
    get adoptedStyleSheets() { return adoptedBy(this).list; },
    set adoptedStyleSheets(v) { adopt(this, v); },
  });
  define(Document.prototype, {
    get adoptedStyleSheets() { return adoptedBy(this).list; },
    set adoptedStyleSheets(v) { adopt(this, v); },
  });
  defineHandlers(ShadowRoot.prototype, ["slotchange"]);
  defineHandlers(Element.prototype, ["slotchange"]);

  // ---------------------------------------------------------- adopted sheets

  const ADOPTED = Symbol("adopted style sheets");
  // hand the sheets of `root` to the style engine, and hear about changes
  const apply = (root) => {
    const state = root[ADOPTED];
    for (const sheet of state.heard) sheet[I].adopters.delete(root);
    state.heard = state.list.filter((s) => s instanceof CSSStyleSheet);
    for (const sheet of state.heard) {
      (sheet[I].adopters ||= new Map()).set(root, () => send(root));
    }
    send(root);
  };
  const send = (root) => N.adoptSheets(root, root[ADOPTED].heard.map((s) => s[I].rules.join("\n")));
  // an array that reports what `push` and friends do to it
  const adoptedBy = (root) => {
    let state = root[ADOPTED];
    if (!state) {
      const list = [];
      for (const name of ["push", "pop", "shift", "unshift", "splice"]) {
        hidden(list, name, function (...args) {
          const result = Array.prototype[name].apply(this, args);
          apply(root);
          return result;
        });
      }
      hidden(root, ADOPTED, (state = { list, heard: [] }));
    }
    return state;
  };
  const adopt = (root, sheets) => {
    const next = Array.from(sheets);
    for (const s of next) {
      if (!(s instanceof CSSStyleSheet)) throw new TypeError("Failed to set the 'adoptedStyleSheets' property: Failed to convert value to 'CSSStyleSheet'.");
      if (s[I].el) throw domError("NotAllowedError", "Failed to set the 'adoptedStyleSheets' property: Can't adopt non-constructed stylesheets.");
    }
    const state = adoptedBy(root);
    state.list.length = 0;
    Array.prototype.push.apply(state.list, next);
    apply(root);
  };

  // ---------------------------------------------------------- slots

  define(G.HTMLSlotElement.prototype, {
    assignedNodes(options) { return N.assignedNodes(this, !!(options && options.flatten)); },
    assignedElements(options) { return this.assignedNodes(options).filter((n) => N.type(n) === 1); },
    assign(...nodes) { N.assignSlot(this, nodes); },
  });
  reflect(G.HTMLSlotElement.prototype, [["name"]]);
  N.slotHook(() => {
    for (const slot of N.takeSlotChanges()) fire(slot, new Event("slotchange", { bubbles: true }));
  });
  reflect(G.HTMLTemplateElement.prototype, [["shadowRootMode", "shadowrootmode"], ["shadowRootDelegatesFocus", "shadowrootdelegatesfocus", "bool"], ["shadowRootClonable", "shadowrootclonable", "bool"], ["shadowRootSerializable", "shadowrootserializable", "bool"]]);

  // ---------------------------------------------------------- events

  return (target, ev) => {
    const s = ev[I];
    const related = s.related && isNode(s.related) ? s.related : null;
    const [path, targets, relateds, closed, forget] = N.eventPath(target, s.composed, related);
    const last = path[path.length - 1];
    if (last && N.type(last) === 9 && s.type !== "load") {
      path.push(G);
      targets.push(targets[targets.length - 1]);
      if (relateds) relateds.push(relateds[relateds.length - 1]);
    }
    s.closed = closed;
    return { path, targets, relateds, forget };
  };
}
