// For `--print`: answers the page's title, its text or Markdown, and for
// JSON each link's text and address, with NULs between. (A page can make up
// any of it: it is only text.)
(format => {
  const MAX_NODES = 100000, MAX_DEPTH = 200
  const DROP = /^(head|script|style|noscript|template|svg|canvas|iframe|object|video|audio|select|textarea)$/
  const LINK = /^(https?|file|mailto):/
  // where one block of Markdown ends and the next begins
  const B = '\x02'
  let left = MAX_NODES

  const plain = s => String(s || '').replace(/[\0\x02]/g, '')
  const oneLine = s => plain(s).replace(/\s+/g, ' ').trim()
  const address = url => url.replace(/\(/g, '%28').replace(/\)/g, '%29')
  const escape = s => s.replace(/[\\`*\[\]]|\b_|_\b/g, '\\$&')
  const blocks = s => s.split(B).map(b => b.replace(/^\n+|\s+$/g, '')).filter(b => b.trim())
  const block = s => B + s + B
  // `**` and the like go inside the spaces around the text
  const wrap = (s, mark) => s.includes(B) || !s.trim() ? s :
    s.replace(/^(\s*)([\s\S]*?)(\s*)$/, (_, a, t, z) => a + mark + t + mark + z)

  function inside(node, depth) {
    let out = ''
    for (let n = node.firstChild; n && left > 0; n = n.nextSibling) {
      if (n.nodeType === 3) {
        left--
        const text = escape(plain(n.data).replace(/\s+/g, ' '))
        // no spaces at the start of a line
        out += /(^|[\n\x02 ])$/.test(out) ? text.replace(/^ /, '') : text
      } else if (n.nodeType === 1) out += element(n, depth + 1)
    }
    return out
  }

  function element(e, depth) {
    const name = e.localName
    if (depth > MAX_DEPTH || left-- <= 0 || DROP.test(name)) return ''
    const style = getComputedStyle(e)
    if (style.display === 'none' || style.visibility === 'hidden') return ''
    if (name === 'br') return '\n'
    if (name === 'hr') return block('---')
    if (name === 'pre') {
      const code = plain(e.textContent).replace(/\n$/, '')
      const fence = '`'.repeat(Math.max(3, ...(code.match(/`+/g) || []).map(t => t.length + 1)))
      return block(fence + '\n' + code + '\n' + fence)
    }
    if (name === 'img') {
      const alt = escape(oneLine(e.alt))
      return alt && /^https?:/.test(e.src) ? '![' + alt + '](' + address(e.src) + ')' : alt
    }
    if (name === 'code' || name === 'kbd') {
      const code = oneLine(e.textContent)
      return !code ? '' : code.includes('`') ? '`` ' + code + ' ``' : '`' + code + '`'
    }
    if (name === 'ul' || name === 'ol') {
      let number = name === 'ol' ? e.start : 0
      const items = []
      for (const li of e.children) {
        // a list in an item follows its text; a second paragraph stands apart
        const parts = blocks(element(li, depth + 1))
        const body = parts.reduce((all, p) => all + (/^(- |\d+\. )/.test(p) ? '\n' : '\n\n') + p, '').trimStart()
        if (!body) continue
        const mark = number ? number++ + '. ' : '- '
        items.push(mark + body.replace(/\n(?!\n)/g, '\n' + ' '.repeat(mark.length)))
      }
      return block(items.join('\n'))
    }
    if (name === 'table' && e.querySelector('th')) {
      const rows = Array.from(e.rows, row => Array.from(row.cells, cell =>
        oneLine(inside(cell, depth + 2).split(B).join(' ')).replace(/\|/g, '\\|')))
        .filter(cells => cells.some(c => c))
      if (rows.length) {
        const line = cells => '| ' + cells.join(' | ') + ' |'
        const rule = line(rows[0].map(() => '---'))
        return block([line(rows[0]), rule, ...rows.slice(1).map(line)].join('\n'))
      }
    }
    const text = inside(e, depth)
    if (/^h[1-6]$/.test(name)) {
      const heading = oneLine(text.split(B).join(' '))
      return heading ? block('#'.repeat(+name[1]) + ' ' + heading) : ''
    }
    if (name === 'a') {
      if (!LINK.test(e.href) || text.includes(B)) return text
      const label = text.trim()
      return label ? text.replace(label, () => '[' + label + '](' + address(e.href) + ')') : text
    }
    if (name === 'b' || name === 'strong') return wrap(text, '**')
    if (name === 'i' || name === 'em') return wrap(text, '*')
    if (name === 'blockquote') return block(blocks(text).join('\n\n').replace(/^/gm, '> ').replace(/^> $/gm, '>'))
    return /^(inline|contents|ruby)/.test(style.display) ? text : block(text)
  }

  const body = document.body || document.documentElement
  const out = [plain(document.title).replace(/\s+/g, ' ').trim()]
  if (format === 'md') out.push(blocks(element(body, 0)).join('\n\n'))
  else out.push(plain(body.innerText))
  if (format === 'json') {
    for (const a of document.querySelectorAll('a[href]')) {
      if (LINK.test(a.href) && a.getClientRects().length) out.push(oneLine(a.innerText), plain(a.href))
    }
  }
  return out.join('\0')
})
