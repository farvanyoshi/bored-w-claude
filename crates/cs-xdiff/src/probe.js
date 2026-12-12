// The box probe of the differential suite (cs-xdiff). Both engines run
// exactly this code after the page has settled. One line per element of
// the body's subtree:
//   path <TAB> x <TAB> y <TAB> width <TAB> height <TAB> display
// path is tag[index among element siblings] from <body>; numbers are CSS
// pixels in document coordinates, rounded to 0.01.
(function () {
  var out = [];
  var sx = window.scrollX || 0, sy = window.scrollY || 0;
  function num(v) { return String(Math.round(v * 100) / 100); }
  function walk(e, p) {
    var r = e.getBoundingClientRect();
    var d = getComputedStyle(e).display;
    out.push([p, num(r.left + sx), num(r.top + sy), num(r.width), num(r.height), d].join('\t'));
    var i = 0;
    for (var c = e.firstElementChild; c; c = c.nextElementSibling) {
      var t = c.localName;
      if (t === 'script' || t === 'style' || t === 'link' || t === 'meta' || t === 'template') continue;
      walk(c, p + '/' + t + '[' + (i++) + ']');
    }
  }
  if (document.body) walk(document.body, 'body');
  return out.join('\n');
})()
