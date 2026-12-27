// What to open in $EDITOR, or what to do with the text box it came from.
// Answers "1" and the text ("2": of a box of one line), or "0". (A page can
// make up any of it: it is only text.)
(what => {
  let e = document.activeElement
  while (e && e.shadowRoot && e.shadowRoot.activeElement) e = e.shadowRoot.activeElement
  const line = e && e.tagName == 'INPUT' && /^(text|search|url|email|tel)$/.test(e.type)
  const box = e && !e.readOnly && !e.disabled &&
    (line || e.tagName == 'TEXTAREA' || e.isContentEditable)
  const plain = box && !line && e.tagName != 'TEXTAREA'
  if (what == 'box') {
    if (!box) return '0'
    window.cellsurfBox = e
    return (line ? '2' : '1') + (plain ? e.innerText : e.value)
  }
  if (what == 'select' || what == 'clear') {
    if (!box || e !== window.cellsurfBox) return '0'
    if (what == 'clear') {
      if (plain) e.textContent = ''
      else e.value = ''
      e.dispatchEvent(new Event('input', { bubbles: true }))
    } else if (plain) {
      const r = document.createRange()
      r.selectNodeContents(e)
      getSelection().removeAllRanges()
      getSelection().addRange(r)
    } else e.select()
    return '1'
  }
  if (what == 'code') {
    const all = [...document.querySelectorAll('pre')]
    const at = all.filter(p => p.matches(':hover'))
    const show = at.length ? at : all
    return show.length ? '1' + show.map(p => p.textContent).join('\n\n----\n\n') : '0'
  }
  const body = document.body || document.documentElement
  return '1' + document.title + '\n' + location.href + '\n\n' + body.innerText
})
