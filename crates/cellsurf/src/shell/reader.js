// The reader view: shows only the page's article, or the page again. It runs
// in the page, in either engine, so all it can touch or be fooled by is that
// page. Answers 'open', 'closed' or 'nothing' (no article found).
(function () {
  var doc = document, page = doc.documentElement;
  if (page.cellsurfLeave) return page.cellsurfLeave();

  var MAX_NODES = 60000, MAX_DEPTH = 200;
  var DROP = /^(script|style|link|meta|noscript|template|nav|aside|footer|form|button|input|select|textarea|iframe|object|embed|canvas|svg|video|audio|dialog|menu)$/;
  var ROLES = /^(navigation|complementary|search|contentinfo|dialog|alertdialog|menu|menubar|toolbar|tablist)$/;
  var JUNK = /(^|[\s_-])(ads?|advert\w*|banner|breadcrumbs?|comments?|cookies?|disqus|editsection|footer|menu|nav|navbox|newsletter|noprint|outbrain|pagination|popup|promo|related|share|sharing|sidebar|social|sponsored|subscribe|taboola|toolbar)([\s_-]|$)/i;
  var KEEP = /^(p|h[1-6]|ul|ol|li|dl|dt|dd|blockquote|pre|code|kbd|samp|var|table|caption|thead|tbody|tfoot|tr|td|th|figure|figcaption|em|strong|b|i|u|s|del|ins|mark|small|sub|sup|q|cite|abbr|time|br|hr|ruby|rt|rp|bdi|bdo|div)$/;
  var BLOCK = /^(section|article|main|header|center|details|summary|fieldset|address|hgroup)$/;
  var INLINE = /^(br|hr|td|th)$/;

  function tag(e) { return e.localName || ''; }
  function clean(s) { return (s || '').replace(/\s+/g, ' ').trim(); }
  function junk(e) {
    var names = (e.getAttribute('class') || '') + ' ' + (e.id || '');
    return JUNK.test(names) || ROLES.test(e.getAttribute('role') || '');
  }
  // How much of the text of `e` is in links, 0 to 1.
  function linked(e) {
    var all = clean(e.textContent).length, sum = 0;
    if (!all) return 0;
    e.querySelectorAll('a').forEach(function (a) { sum += clean(a.textContent).length; });
    return sum / all;
  }

  // The characters of running text in each element: those outside links, in
  // pieces of some length (a menu has only short ones).
  var sizes = new Map(), junkSize = 0;
  function measure(e, depth, inJunk) {
    var size = 0, starts = !inJunk && junk(e);
    if (depth > MAX_DEPTH || left-- <= 0 || DROP.test(tag(e))) return 0;
    for (var n = e.firstChild; n; n = n.nextSibling) {
      if (n.nodeType === 1 && tag(n) !== 'a') size += measure(n, depth + 1, inJunk || starts);
      if (n.nodeType === 3 && n.length > 24) size += clean(n.data).length;
    }
    if (size && size > 100 && hidden(getComputedStyle(e))) size = 0;
    if (size) sizes.set(e, size);
    if (starts) junkSize += size;
    return size;
  }
  function hidden(style) { return style.display === 'none' || style.visibility === 'hidden'; }
  var left = MAX_NODES, all = doc.body ? measure(doc.body, 0, false) : 0;
  if (all < 250) return 'nothing';
  // What is named like junk may be the article, or all there is (a page of
  // comments).
  function unwanted(e) { return junkSize < all / 2 && junk(e); }

  // Go down for as long as one element has nearly all of the text.
  var best = doc.body;
  for (var next = best; next;) {
    best = next;
    var inside = Array.from(best.children).filter(function (e) { return sizes.has(e) && !unwanted(e); });
    var sum = inside.reduce(function (n, e) { return n + sizes.get(e); }, 0);
    next = inside.find(function (e) { return sizes.get(e) > sum * 0.8 && sizes.get(e) > sizes.get(best) / 2; });
  }
  best = best.closest('[itemprop~=articleBody],article') || best.closest('main,[role=main]') || best;

  function meta(names) {
    for (var i = 0; i < names.length; i++) {
      var e = doc.querySelector('meta[property="' + names[i] + '"],meta[name="' + names[i] + '"]');
      if (e && clean(e.content)) return clean(e.content);
    }
    return '';
  }
  var heading = doc.querySelectorAll('h1');
  var title = heading.length === 1 && clean(heading[0].textContent) || meta(['og:title']) || clean(doc.title);
  var author = meta(['author', 'article:author']);
  if (/^https?:/.test(author)) author = '';

  // Copy what an article is made of, and none of what it looks like.
  left = MAX_NODES;
  var tables = new Set();
  function source(img) {
    var src = img.currentSrc || img.src || '';
    if (!src || /^data:/.test(src)) {
      var later = img.getAttribute('data-src') || img.getAttribute('data-lazy-src') || img.getAttribute('data-original');
      src = later || (img.getAttribute('srcset') || img.getAttribute('data-srcset') || '').trim().split(/[\s,]+/)[0] || src;
    }
    return src;
  }
  function copy(from, to, depth, pre) {
    for (var n = from.firstChild; n && left > 0; n = n.nextSibling) {
      if (n.nodeType === 3) {
        left--;
        if (pre || n.data.trim() || to.lastChild) to.appendChild(doc.createTextNode(n.data));
      } else if (n.nodeType === 1) {
        add(n, to, depth + 1, pre);
      }
    }
  }
  function add(e, to, depth, pre) {
    var name = tag(e);
    if (depth > MAX_DEPTH || left-- <= 0 || DROP.test(name)) return;
    if (unwanted(e) || e.getAttribute('aria-hidden') === 'true') return;
    var style = getComputedStyle(e);
    if (hidden(style)) return;
    if (name === 'h1' && clean(e.textContent) === title) return;
    var out;
    if (name === 'img') {
      var src = source(e);
      if (!src || e.naturalWidth && e.naturalWidth < 50) return;
      out = doc.createElement('img');
      out.alt = e.alt || '';
      out.src = src;
      to.appendChild(out);
      return;
    }
    // (a table without headings that holds paragraphs is there for the layout)
    if (name === 'table' && (e.querySelector('th,caption') || !e.querySelector('table,p,div'))) tables.add(e);
    if (name === 'a' && /^https?:/.test(e.href)) {
      if (e.hash && e.closest('h1,h2,h3,h4,h5,h6')) return copy(e, to, depth, pre);
      out = doc.createElement('a');
      out.href = e.href;
    } else if (/^t(able|head|body|foot|r|d|h)$/.test(name) && !tables.has(e.closest('table')) || BLOCK.test(name)) {
      out = doc.createElement('div');
    } else if (KEEP.test(name)) {
      out = doc.createElement(name);
    } else if (/^(block|flex|grid)$/.test(style.display)) {
      out = doc.createElement('div');
    } else {
      return copy(e, to, depth, pre);
    }
    if (out.localName === 'div' && clean(e.textContent).length > 150 && linked(e) > 0.8) return;
    if (e.id) out.id = e.id; // (footnotes link to it)
    ['colspan', 'rowspan', 'start', 'dir', 'lang'].forEach(function (a) {
      if (e.hasAttribute(a)) out.setAttribute(a, e.getAttribute(a));
    });
    copy(e, out, depth, pre || name === 'pre');
    if (INLINE.test(name) || out.id || out.querySelector('img') || (pre ? out.textContent : out.textContent.trim())) to.appendChild(out);
  }

  var html = doc.createElement('html'), head = doc.createElement('head'), body = doc.createElement('body');
  var main = doc.createElement('article');
  copy(best, main, 0, false);
  if (clean(main.textContent).length < 250) return 'nothing';
  ['lang', 'dir'].forEach(function (a) {
    if (page.hasAttribute(a)) html.setAttribute(a, page.getAttribute(a));
  });
  main.dir = getComputedStyle(best).direction;
  function line(name, text, to) {
    var e = doc.createElement(name);
    e.textContent = text;
    to.appendChild(e);
  }
  line('title', doc.title, head);
  line('h1', title, body);
  line('address', (author ? author + ' · ' : '') + location.hostname, body);
  body.appendChild(main);
  html.appendChild(head);
  html.appendChild(body);

  // Put it in the place of the whole page, which stays as it is meanwhile.
  var sheet = new CSSStyleSheet();
  sheet.replaceSync('html{background:#fbfaf7;color:#222}' +
    'body{max-width:42em;margin:0 auto;padding:24px 20px 60px;font:18px/1.6 Georgia,serif}' +
    'h1,h2,h3,h4,h5,h6{line-height:1.25;margin:1.3em 0 .5em}h1{font-size:1.7em;margin-top:0}h2{font-size:1.35em}h3{font-size:1.15em}' +
    'address{font-style:normal;color:#666;font-size:.85em;border-bottom:1px solid #ccc;padding-bottom:12px;margin-bottom:20px}' +
    'a{color:#1a55c4}img{display:block;max-width:100%;height:auto;margin:12px auto}figure{margin:16px 0}' +
    'figcaption,small{color:#555;font-size:.85em}blockquote{margin:16px 0;padding-left:16px;border-left:3px solid #bbb}' +
    'pre,code,kbd,samp{font-family:monospace;font-size:.9em}pre{white-space:pre-wrap;background:#efede6;padding:10px}' +
    'table{border-collapse:collapse;margin:16px 0}td,th{border:1px solid #ccc;padding:4px 8px;text-align:start}');
  var sheets = Array.from(doc.adoptedStyleSheets), x = scrollX, y = scrollY;
  var here = location.pathname + location.search;
  html.cellsurfLeave = function () {
    removeEventListener('popstate', moved);
    if (doc.documentElement === html) {
      doc.replaceChild(page, html);
      doc.adoptedStyleSheets = sheets;
      scrollTo(x, y);
    }
    return 'closed';
  };
  function moved() { if (location.pathname + location.search !== here) html.cellsurfLeave(); }
  addEventListener('popstate', moved);
  // (the page's own scripts would follow a link inside the page put away)
  html.addEventListener('click', function (e) { e.stopPropagation(); });
  doc.adoptedStyleSheets = [sheet];
  doc.replaceChild(html, page);
  scrollTo(0, 0);
  return 'open';
})()
