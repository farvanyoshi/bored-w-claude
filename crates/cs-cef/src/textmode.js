// Text mode, run in every document: sets text in a monospace font that fits
// the terminal's cells, makes it transparent and reports where it is.
// (T: bridge token; CW, CH: a cell in device pixels, 0 to turn it off)
(function (T, CW, CH) {
  'use strict';
  const KEY = Symbol.for('cellsurf.text');
  const debug = console.debug.bind(console);
  if (window[KEY]) return window[KEY](CW, CH);
  if (!CW) return;

  const FONT = '"DejaVu Sans Mono","Liberation Mono",Menlo,Consolas,monospace';
  // full-width characters are 1em wide; two cells are about 1.2em
  const CJK = ['Noto Sans CJK JP', 'Noto Sans CJK SC', 'Noto Sans Mono CJK JP',
    'WenQuanYi Zen Hei', 'WenQuanYi Micro Hei', 'IPAGothic', 'Droid Sans Fallback',
    'Hiragino Sans', 'PingFang SC', 'Unifont'].map(f => `local("${f}")`).join(',');
  const NOT_TEXT = /^(SCRIPT|STYLE|NOSCRIPT|TEMPLATE|TITLE|TEXTAREA|SELECT|OPTION|IFRAME|OBJECT)$/;
  const FIELD = /^(text|search|email|url|tel|password|number|date|time|month|week|datetime-local)$/;
  const PRIVATE = /[\ue000-\uf8ff]|[\u{f0000}-\u{10ffff}]/u;

  let cw, ch, step; // a cell in CSS px; the font's advance
  let sheets = new Map(); // window -> its style sheet
  let seen = new WeakSet(); // roots being watched
  let last = null, timer = 0, due = 0, dpr = 0;

  // ---- styles

  function css() {
    const ctx = document.createElement('canvas').getContext('2d');
    ctx.font = '100px ' + FONT;
    const size = cw / (ctx.measureText('0'.repeat(10)).width / 1000 || 0.6);
    step = cw;
    return `@font-face{font-family:cellsurf-wide;src:${CJK};size-adjust:${200 * cw / size}%;
        unicode-range:U+1100-115F,U+2E80-A4CF,U+AC00-D7A3,U+F900-FAFF,U+FE30-FE6F,U+FF00-FF60,U+FFE0-FFE6}
      *:not(:root),*::before,*::after,*::placeholder,*::marker{
        font-family:cellsurf-wide,${FONT}!important;font-size:${size}px!important;
        line-height:${ch}px!important;letter-spacing:0!important;word-spacing:0!important;
        font-variant-ligatures:none!important;font-kerning:none!important;
        font-size-adjust:none!important;font-stretch:normal!important;text-shadow:none!important;
        -webkit-text-fill-color:transparent!important;-webkit-text-stroke:0!important;
        text-decoration-color:transparent!important;caret-color:transparent!important}
      svg text,svg tspan{fill-opacity:0!important;stroke-opacity:0!important}`;
  }

  function adopt(root) {
    const win = (root.ownerDocument || root).defaultView;
    if (!win) return;
    let s = sheets.get(win);
    if (!s) {
      s = new win.CSSStyleSheet();
      s.replaceSync(css());
      sheets.set(win, s);
    }
    if (!root.adoptedStyleSheets.includes(s)) {
      root.adoptedStyleSheets = [...root.adoptedStyleSheets, s];
    }
    if (seen.has(root)) return;
    seen.add(root);
    new win.MutationObserver(soon).observe(root, {
      subtree: true, childList: true, characterData: true, attributes: true,
    });
    for (const e of ['scroll', 'input', 'focus', 'blur', 'load', 'toggle', 'mouseover', 'mouseup',
      'keyup', 'change', 'transitionend', 'animationend', 'selectionchange']) {
      root.addEventListener(e, soon, { capture: true, passive: true });
    }
    win.addEventListener('resize', soon);
  }

  // ---- collecting

  let out, styles, clips, fades, decos, colors;

  function style(e) {
    let s = styles.get(e);
    if (!s) styles.set(e, s = getComputedStyle(e));
    return s;
  }
  const up = e => e.parentElement || (e.getRootNode().host || null);

  // [r, g, b, a] of any CSS colour
  function color(c) {
    let v = colors.get(c);
    if (v) return v;
    const m = /^rgba?\(([\d.]+), ([\d.]+), ([\d.]+)(?:, ([\d.]+))?\)$/.exec(c);
    if (m) {
      v = [+m[1], +m[2], +m[3], m[4] === undefined ? 1 : +m[4]];
    } else {
      const x = document.createElement('canvas').getContext('2d', { willReadFrequently: true });
      x.fillStyle = c;
      x.fillRect(0, 0, 1, 1);
      const d = x.getImageData(0, 0, 1, 1).data;
      v = [d[0], d[1], d[2], d[3] / 255];
    }
    colors.set(c, v);
    return v;
  }

  // the product of the opacities around e
  function fade(e) {
    if (!e) return 1;
    let v = fades.get(e);
    if (v === undefined) fades.set(e, v = +style(e).opacity * fade(up(e)));
    return v;
  }

  // underline (1) and line-through (2) in effect on e
  function deco(e) {
    if (!e) return 0;
    let v = decos.get(e);
    if (v !== undefined) return v;
    const s = style(e), d = s.textDecorationLine;
    v = (d.includes('underline') ? 1 : 0) | (d.includes('line-through') ? 2 : 0);
    const own = /^inline-|absolute|fixed/.test(s.display + s.position) || s.float !== 'none';
    if (!own) v |= deco(up(e));
    decos.set(e, v);
    return v;
  }

  // the rectangle [l, t, r, b] that content of e shows in
  function clip(e, page) {
    if (!e) return page;
    let v = clips.get(e);
    if (v) return v;
    const s = style(e);
    const outer = s.position === 'fixed' ? page
      : clip(s.position === 'absolute' ? e.offsetParent : up(e), page);
    v = outer;
    if (s.overflowX !== 'visible' && s.display !== 'inline' && e !== e.ownerDocument.body
      && e !== e.ownerDocument.documentElement) {
      const r = e.getBoundingClientRect();
      v = [Math.max(v[0], r.left), Math.max(v[1], r.top),
        Math.min(v[2], r.right), Math.min(v[3], r.bottom)];
    }
    clips.set(e, v);
    return v;
  }

  function opaque(e) {
    if (/^(IMG|VIDEO|CANVAS|IFRAME|EMBED|OBJECT)$/.test(e.tagName)) return fade(e) > 0.9;
    return color(style(e).backgroundColor)[3] * fade(e) > 0.9;
  }

  // is something opaque in front of e at (x, y)?
  function covered(e, x, y) {
    for (const t of e.getRootNode().elementsFromPoint(x, y)) {
      if (t === e || t.contains(e) || e.contains(t)) return false;
      if (opaque(t)) return true;
    }
    return false;
  }

  // Report text whose middle is at height `mid`; `o` is the document's
  // offset. flags: 1 bold, 2 italic, 4 underline, 8 strike, 16 reverse
  function put(o, e, text, x, mid, width, flags, colour) {
    const s = style(e), c = clip(e, o.page);
    if (!text.trim() && !(flags & 20)) return;
    if (s.visibility !== 'visible' || mid < c[1] || mid >= c[3] || x >= c[2] || x + width <= c[0]) return;
    let k = color(colour || (e.namespaceURI.endsWith('/svg') ? s.fill : s.color));
    // text filled with its background
    if (k[3] === 0 && s.webkitBackgroundClip === 'text' && up(e)) k = color(style(up(e)).color);
    const a = Math.round(k[3] * fade(e) * 255);
    if (a < 8) return;
    if (+s.fontWeight >= 600) flags |= 1;
    if (s.fontStyle !== 'normal') flags |= 2;
    const n = v => Math.round(v * dpr * 100) / 100;
    out.push([n(x + o.x), n(mid + o.y - ch / 2), n(width),
      n(c[0] + o.x), n(c[1] + o.y), n(c[2] + o.x), n(c[3] + o.y),
      ...k.slice(0, 3).map(Math.round), a, flags,
      encodeURIComponent(text.toWellFormed())].join(','));
  }

  function transform(e, t) {
    switch (style(e).textTransform) {
      case 'uppercase': return t.toUpperCase();
      case 'lowercase': return t.toLowerCase();
      case 'capitalize': return t.replace(/(^|\s)(\p{L})/gu, (_, a, b) => a + b.toUpperCase());
      default: return t;
    }
  }

  function textNode(o, node, range) {
    const e = node.parentElement || node.parentNode.host;
    if (!e || NOT_TEXT.test(e.tagName)) return null;
    range.selectNodeContents(node);
    const all = range.getBoundingClientRect();
    if ((!all.width && !all.height) || all.bottom <= o.page[1] || all.top >= o.page[3]
      || all.right <= o.page[0] || all.left >= o.page[2]) return null;
    if (style(e).visibility !== 'visible' || fade(e) < 0.03) return null;
    // the words, then the words of each line together
    const data = node.data, lines = [];
    let line = null;
    const add = (text, r) => {
      const mid = (r.top + r.bottom) / 2;
      if (r.width <= 0) return;
      if (line && Math.abs(line.mid - mid) < 1) {
        const gap = Math.round((r.left - line.right) / step);
        if (gap >= 0 && gap < 60 && Math.abs(line.right + gap * step - r.left) < 1) {
          line.text += ' '.repeat(gap) + text;
          line.right = r.right;
          return;
        }
      }
      lines.push(line = { text, left: r.left, right: r.right, mid });
    };
    for (const m of data.matchAll(/\S+/g)) {
      range.setStart(node, m.index);
      range.setEnd(node, m.index + m[0].length);
      const rs = range.getClientRects();
      if (!rs.length || rs[0].top > o.page[3] || rs[rs.length - 1].bottom < o.page[1]) continue;
      if (rs.length === 1) {
        add(m[0], rs[0]);
      } else { // broken over lines
        let i = m.index;
        for (const c of m[0]) {
          range.setStart(node, i);
          range.setEnd(node, i += c.length);
          add(c, range.getBoundingClientRect());
        }
      }
    }
    const d = deco(e), flags = (d & 1 ? 4 : 0) | (d & 2 ? 8 : 0);
    const chosen = selected(node, range);
    for (const l of lines) {
      const show = (text, x, w) => {
        const s = chosen.find(r => r.top <= l.mid && r.bottom >= l.mid);
        const per = w / text.length;
        const at = v => Math.min(text.length, Math.max(0, Math.round((v - x) / per)));
        const [a, b] = s ? [at(s.left), at(s.right)] : [0, 0];
        if (a >= b) return part(text, x, w, flags);
        for (const [i, j, f] of [[0, a, flags], [a, b, flags | 16], [b, text.length, flags]]) {
          if (i < j) part(text.slice(i, j), x + i * per, (j - i) * per, f);
        }
      };
      const part = (text, x, w, flags) => {
        if (!covered(e, x + step / 2, l.mid) || !covered(e, x + w - step / 2, l.mid)) {
          put(o, e, transform(e, text), x, l.mid, w, flags);
        }
      };
      const a = covered(e, l.left + step / 2, l.mid), b = covered(e, l.right - step / 2, l.mid);
      if (a !== b) { // part of the line: word by word
        const per = (l.right - l.left) / l.text.length;
        for (const m of l.text.matchAll(/\S+/g)) {
          const x = l.left + m.index * per, w = m[0].length * per;
          if (!covered(e, x + w / 2, l.mid)) show(m[0], x, w);
        }
      } else if (!a) {
        show(l.text, l.left, l.right - l.left);
      }
    }
    return lines.length ? [e, lines[0], lines[lines.length - 1]] : null;
  }

  // where the selected part of a text node is
  function selected(node, range) {
    const s = node.ownerDocument.getSelection();
    if (!s || !s.rangeCount || s.isCollapsed || !s.containsNode(node, true)) return [];
    const r = s.getRangeAt(0);
    range.setStart(node, r.startContainer === node ? r.startOffset : 0);
    range.setEnd(node, r.endContainer === node ? r.endOffset : node.length);
    return range.collapsed || getComputedStyle(node.parentElement).userSelect === 'none' ? [] : [...range.getClientRects()];
  }

  // ::before and ::after with plain text, beside the text of e
  function pseudo(o, e, first, final) {
    for (const [which, l] of [['::before', first], ['::after', final]]) {
      const s = getComputedStyle(e, which);
      const m = /^"((?:[^"\\]|\\.)+)"$/.exec(s.content);
      if (!m || s.display !== 'inline' || s.position !== 'static' || PRIVATE.test(m[1])) continue;
      const text = m[1].replace(/\\(.)/g, '$1'), w = text.length * step;
      put(o, e, text, which === '::before' ? l.left - w : l.right, l.mid, w, 0, s.color);
    }
  }

  function marker(o, li) {
    const s = style(li);
    if (s.display !== 'list-item' || s.listStyleType === 'none' || s.listStylePosition === 'inside') return;
    const r = li.getBoundingClientRect();
    if (r.bottom < o.page[1] || r.top > o.page[3]) return;
    let t = { disc: '•', circle: '◦', square: '▪' }[s.listStyleType];
    if (!t) {
      const list = li.parentElement;
      let n = (list && list.start || 1) - 1;
      for (const x of list ? list.children : []) {
        if (x.tagName === 'LI') n = x.hasAttribute('value') ? x.value : n + 1;
        if (x === li) break;
      }
      const alpha = /^(lower|upper)-(alpha|latin)$/.exec(s.listStyleType);
      t = alpha && n > 0 && n < 27 ? String.fromCharCode((alpha[1] === 'lower' ? 96 : 64) + n) + '.' : n + '.';
    }
    const x = r.left + parseFloat(s.borderLeftWidth) + parseFloat(s.paddingLeft);
    const y = r.top + parseFloat(s.borderTopWidth) + parseFloat(s.paddingTop) + ch / 2;
    if (!covered(li, r.left + 1, y)) put(o, li, t, x - (t.length + 1) * step, y, t.length * step, 0);
  }

  function control(o, e) {
    const r = e.getBoundingClientRect(), s = style(e);
    if (!r.width || r.bottom < o.page[1] || r.top > o.page[3]) return;
    if (covered(e, (r.left + r.right) / 2, (r.top + r.bottom) / 2)) return;
    const px = k => parseFloat(s[k]) || 0;
    const left = r.left + px('borderLeftWidth') + px('paddingLeft');
    const right = r.right - px('borderRightWidth') - px('paddingRight');
    const top = r.top + px('borderTopWidth') + px('paddingTop');
    const bottom = r.bottom - px('borderBottomWidth') - px('paddingBottom');
    const mid = (top + bottom) / 2, cols = Math.max(1, Math.round((right - left) / step));
    const grey = 'rgb(117, 117, 117)';
    const focused = e.getRootNode().activeElement === e;
    const caretAt = () => {
      try { return e.selectionEnd === null ? e.value.length : e.selectionEnd; } catch { return e.value.length; }
    };
    const caret = (line, at, x, y) => put(o, e, line[at] || ' ', x, y, step, 16);
    // the selected part of a line that starts with character `i`
    const chosen = (line, i, x, y) => {
      if (!focused || !e.value) return;
      const a = Math.max(0, e.selectionStart - i), b = Math.min(line.length, e.selectionEnd - i);
      if (a < b) put(o, e, line.slice(a, b), x + a * step, y, (b - a) * step, 16);
    };
    const type = e.tagName === 'INPUT' ? e.type : e.tagName;
    if (type === 'checkbox' || type === 'radio') {
      const c = type === 'radio' ? (e.checked ? '◉' : '○') : (e.checked ? '☑' : '☐');
      put(o, e, c, (r.left + r.right - step) / 2, r.bottom - ch * 0.2, step, 0);
    } else if (type === 'SELECT') {
      if (e.multiple || e.size > 1) return;
      const t = e.selectedOptions[0] ? e.selectedOptions[0].label : '';
      const text = [...t.trim()].slice(0, Math.max(1, cols - 1)).join('');
      put(o, e, text, left, mid, text.length * step, 0);
      put(o, e, '▾', right - step, mid, step, 0);
    } else if (type === 'TEXTAREA') {
      const value = e.value || e.placeholder, at = focused ? caretAt() : -1;
      let i = 0, y = top + ch / 2 - e.scrollTop;
      for (const hard of value.split('\n')) {
        let rest = hard;
        for (;;) {
          let n = rest.length;
          if (n > cols) {
            const b = rest.lastIndexOf(' ', cols);
            n = b > 0 ? b + 1 : cols;
          }
          const more = n < rest.length, t = rest.slice(0, n);
          if (y > r.top && y < r.bottom) {
            put(o, e, t, left, y, t.length * step, 0, e.value ? '' : grey);
            chosen(t, i, left, y);
            if (at >= i && (at < i + n || (at === i + n && !more))) {
              caret(t, at - i, left + (at - i) * step, y);
            }
          }
          y += ch;
          i += n;
          rest = rest.slice(n);
          if (!more) break;
        }
        i += 1;
      }
    } else if (FIELD.test(type)) {
      let v = type === 'password' ? '•'.repeat(e.value.length) : e.value;
      const from = Math.round(e.scrollLeft / step);
      const text = (v || e.placeholder).slice(from, from + cols).padEnd(cols);
      put(o, e, text, left, mid, cols * step, 4, v ? '' : grey);
      try { chosen(text, from, left, mid); } catch { /* no selection in this type */ }
      const at = caretAt() - from;
      if (focused && at >= 0 && at <= cols) {
        caret(text, at, left + Math.min(at, cols - 1) * step, mid);
      }
    } else if (/^(submit|button|reset|file)$/.test(type)) {
      const t = type === 'file' ? 'Choose file' : e.value || { submit: 'Submit', reset: 'Reset' }[type] || '';
      put(o, e, t, (left + right - t.length * step) / 2, mid, t.length * step, 0);
    }
  }

  function walk(root, o) {
    adopt(root);
    const doc = root.ownerDocument || root, range = doc.createRange();
    const w = doc.createTreeWalker(root, NodeFilter.SHOW_TEXT | NodeFilter.SHOW_ELEMENT);
    for (let n = w.nextNode(); n && out.length < 5000; n = w.nextNode()) {
      if (n.nodeType === 3) {
        if (!/\S/.test(n.data)) continue;
        const t = textNode(o, n, range);
        if (t) pseudo(o, ...t);
        continue;
      }
      if (n.shadowRoot) walk(n.shadowRoot, o);
      const tag = n.tagName;
      if (tag === 'INPUT' || tag === 'SELECT' || tag === 'TEXTAREA') control(o, n);
      else if (tag === 'LI') marker(o, n);
      else if (tag === 'IFRAME') frame(o, n);
    }
  }

  // a same-origin frame (the others cannot be read)
  function frame(o, e) {
    let doc = null;
    try { doc = e.contentDocument; } catch { /* another origin */ }
    if (!doc || !doc.documentElement || style(e).visibility !== 'visible') return;
    const r = e.getBoundingClientRect(), c = clip(e, o.page);
    const x = r.left + e.clientLeft, y = r.top + e.clientTop;
    const page = [Math.max(c[0], x) - x, Math.max(c[1], y) - y,
      Math.min(c[2], x + e.clientWidth) - x, Math.min(c[3], y + e.clientHeight) - y];
    if (page[2] <= page[0] || page[3] <= page[1]) return;
    walk(doc, { x: o.x + x, y: o.y + y, page });
  }

  // the caret of editable content
  function editing() {
    const sel = document.getSelection(), a = document.activeElement;
    if (!a || !a.isContentEditable || !sel.rangeCount || !sel.isCollapsed) return;
    let r = sel.getRangeAt(0).getClientRects()[0];
    if (!r) {
      const n = sel.anchorNode, e = n.nodeType === 1 ? n : n.parentElement;
      const b = e.getBoundingClientRect();
      r = { left: b.left, top: b.top, bottom: b.top + ch };
    }
    put({ x: 0, y: 0, page: [0, 0, innerWidth, innerHeight] }, a, ' ', r.left, (r.top + r.bottom) / 2, step, 16);
  }

  function collect() {
    timer = 0;
    if (!CW || !document.documentElement) return;
    const start = performance.now();
    if (dpr !== devicePixelRatio) { // zoomed
      dpr = devicePixelRatio;
      cw = CW / dpr;
      ch = CH / dpr;
      for (const s of sheets.values()) s.replaceSync(css());
      last = null;
    }
    out = [];
    [styles, clips, fades, decos, colors] = [new Map(), new Map(), new Map(), new Map(), new Map()];
    try {
      walk(document, { x: 0, y: 0, page: [0, 0, innerWidth, innerHeight] });
      editing();
    } finally {
      const text = out.join(';');
      styles = clips = fades = decos = out = null;
      if (text !== last) {
        last = text;
        debug(T + '|text|0|1|' + text);
      }
      // busy pages: at most a third of the time goes to this
      due = performance.now() + Math.max(15, 2 * (performance.now() - start));
      if (document.getAnimations().some(a => a.playState === 'running')) soon();
    }
  }

  function soon() {
    if (!timer) timer = setTimeout(() => requestAnimationFrame(collect), Math.max(0, due - performance.now()));
  }

  Object.defineProperty(window, KEY, {
    value(w, h) {
      [CW, CH, dpr] = [w, h, 0];
      if (w) return soon();
      for (const s of sheets.values()) s.replaceSync('');
    },
  });
  if (document.fonts) document.fonts.addEventListener('loadingdone', soon);
  setInterval(soon, 1000);
  collect();
})
