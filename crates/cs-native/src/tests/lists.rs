//! `NodeList` and `HTMLCollection`: live and static ones, and a form's
//! controls. Also what writing to `element.style` makes of the attribute.

use super::*;

const PAGE: &str = r#"<!doctype html><body>
<ul id=u><li class=a>1<li>2<li class=a>3</ul>
<form id=f><input name=q><input type=image name=pic><input type=radio name=r value=1>
<input type=radio name=r value=2></form><button form=f id=b>go</button><input form=u name=lost>"#;

fn check(script: &str, want: &[(&str, &str)]) {
    let page = format!(
        "{PAGE}<script>{OUT}const $ = (i) => document.getElementById(i);\n{script}</script>"
    );
    let mut h = H::open(&[("index.html", &page)]);
    for (k, v) in want {
        assert_eq!(h.js(&format!("String(out.{k})")), *v, "{k}");
    }
}

#[test]
fn a_loop_can_empty_a_list_it_holds() {
    check(
        r#"
const box = () => { const d = document.createElement('div'); d.innerHTML = '<br>a<b>x</b><style></style>z'; return d; };
const drain = (l, step) => { let n = 0; for (; l.length && n < 50; n++) step(l); return n; };
const to = document.createDocumentFragment();
out.nodes = drain(box().childNodes, (l) => to.appendChild(l[0]));
out.last = drain(box().childNodes, (l) => l[l.length - 1].remove());
out.children = drain(box().children, (l) => to.appendChild(l.item(0)));
out.tags = drain(box().getElementsByTagName('b'), (l) => l[0].remove());
out.moved = to.childNodes.length;
"#,
        &[
            ("nodes", "5"),
            ("last", "5"),
            ("children", "3"),
            ("tags", "1"),
            ("moved", "8"),
        ],
    );
}

#[test]
fn lists_follow_the_document_or_do_not() {
    check(
        r#"
const u = $('u'), kids = u.childNodes, all = u.children, a = u.getElementsByClassName('a');
const still = u.querySelectorAll('.a'), before = [kids.length, all.length, a.length, still.length].join();
u.append('t', document.createElement('li'));
u.lastChild.className = 'a';
u.firstChild.remove();
out.live = [before, kids.length, all.length, a.length, still.length].join(' ');
out.same = u.childNodes === kids && u.children === all;
out.keys = [Object.keys(all).join(''), 3 in all, 4 in all, all[4], all.item(4), Object.hasOwn(all, 'length')].join();
out.type = [all, kids, still].map((l) => Object.prototype.toString.call(l)).join() + Array.isArray(all) + (still instanceof NodeList);
out.array = [Array.from(a).length, [...kids].length, Array.prototype.slice.call(all, 1).length, Array.prototype.map.call(all, (e) => e.tagName).join('')].join();
let n = 0; still.forEach((e, i, l) => { n += i + (l === still); });
out.each = n;
const strict = (f) => { 'use strict'; try { f(); return 'none'; } catch (e) { return e.name; } };
out.fixed = [strict(() => { 'use strict'; all[0] = 1; }), strict(() => { 'use strict'; all[9] = 1; }), strict(() => { 'use strict'; delete all[0]; }), delete all[9], strict(() => Object.defineProperty(all, 0, { value: 1 })), all[0].tagName].join();
const at = $('f').elements[0].attributes;
out.attributes = [at.length, at[0].name, at.name.value, at.getNamedItem('name').value, [...at].length, Object.keys(at)].join();
all.mine = 1;
out.expando = all.mine + Object.keys(all).join('');
"#,
        &[
            ("live", "3,3,2,2 4 3 2 2"),
            ("same", "true"),
            ("keys", "012,false,false,,,false"),
            (
                "type",
                "[object HTMLCollection],[object NodeList],[object NodeList]falsetrue",
            ),
            ("array", "2,4,2,LILILI"),
            ("each", "3"),
            ("fixed", "TypeError,TypeError,TypeError,true,TypeError,LI"),
            ("attributes", "1,name,q,q,1,0"),
            ("expando", "1012mine"),
        ],
    );
}

#[test]
fn a_form_knows_its_controls() {
    check(
        r#"
const f = $('f'), e = f.elements;
out.ids = Array.from(e, (x) => x.name || x.id).join();
out.named = [f.q === e.q, f.b === $('b'), f.r.length, f.pic, f.nope, e.namedItem('nope'), f[1] === e[1], f.length].join();
$('b').remove();
out.after = e.length;
out.lost = document.querySelector('[name=lost]').form;
"#,
        &[
            ("ids", "q,r,r,b"),
            ("named", "true,true,2,,,,true,4"),
            ("after", "3"),
            ("lost", "null"),
        ],
    );
}

#[test]
fn style_writes_keep_the_attribute_in_order() {
    let want = [
        r#"color: red;"#,
        r#"color: red; margin-top: 1px; z-index: 3;"#,
        r#"color: blue; margin-top: 1px; z-index: 3;"#,
        r#"color: blue; margin: 1px; z-index: 3;"#,
        r#"color: blue; margin: 1px; z-index: 3; width: 4px;"#,
        r#"1px"#,
        r#"7"#,
        r#"margin-top"#,
        r#"color: blue; margin-top: 1px; margin-right: 1px; margin-bottom: 1px; z-index: 3; width: 4px;"#,
        r#"color: blue; margin: 2px 3px; z-index: 3; width: 4px;"#,
        r#"color: blue; margin: 2px 3px; z-index: 3; width: 4px; height: 5px !important;"#,
        r#"important"#,
        r#"top: 1px; left: 2px; right: 3px;"#,
        r#"inset: 1px 3px 4px 2px;"#,
        r#"."#,
        r#"top: 1px;"#,
        r#"false"#,
        r#"--Some: a b; --x: "q;"; left: 1px;"#,
        r#"a b"#,
        r#"font-family: "A B", serif; top: 0px;"#,
        r#"font-family: "A B", serif; top: 0px; border: 1px solid red;"#,
        r#"font-family: "A B", serif; top: 0px; border-width: 2px 1px 1px; border-style: solid; border-color: red;"#,
        r#"background-image: url("a;b.png"); color: red;"#,
        r#"color: red;"#,
        r#"top: 1px;"#,
    ];
    check(
        r#"
const log = [], el = () => document.createElement('p'), show = (e) => log.push(e.getAttribute('style'));
let e = el(), s = e.style;
s.color = 'red'; show(e); s.marginTop = '1px'; s.zIndex = 3; show(e); s.color = 'blue'; show(e);
s.marginLeft = s.marginRight = s.marginBottom = ' 1px '; show(e); s.width = '4px'; show(e); log.push(s.margin, s.length, s.item(1));
s.marginLeft = ''; show(e); s.margin = '2px 3px'; s.color = 'nonsense'; s.nope = 1; show(e);
s.setProperty('height', '5px', 'important'); show(e); log.push(s.getPropertyPriority('height'));
e.setAttribute('style', 'top:1px;left:2px'); s.right = '3px'; show(e); s.bottom = '4px'; show(e);
e.removeAttribute('style'); log.push(s.cssText + '.'); s.top = '1px'; show(e); s.removeProperty('top'); log.push(e.hasAttribute('style'));
e = el(); s = e.style; s.setProperty('--Some', 'a b'); s.setProperty('--x', ' "q;" '); s.left = '1px'; show(e); log.push(s.getPropertyValue('--Some'));
e = el(); s = e.style; s.fontFamily = '"A B", serif'; s.top = '0px'; show(e); s.border = '1px solid red'; show(e); s.borderTopWidth = '2px'; show(e);
e = el(); s = e.style; s.backgroundImage = 'url("a;b.png")'; s.color = 'red'; show(e);
e = el(); const c = e.cloneNode(); e.style.color = 'red'; c.style.top = '1px'; show(e); show(c);
out.styles = log.join('|');
"#,
        &[("styles", &want.join("|"))],
    );
}

#[test]
fn a_style_kept_after_writing_is_the_one_its_attribute_gives() {
    check(
        r#"
let seed = 7;
const pick = (l) => l[(seed = (seed * 1103515245 + 12345) & 0x7fffffff) % 1009 % l.length];
const names = ['margin', 'margin-top', 'margin-left', 'padding', 'color', 'border', 'border-top', 'border-left-color',
  'border-width', 'width', '--x', 'overflow', 'overflow-y', 'gap', 'background-image', 'inset'];
const values = ['1px', '2px 3px', 'red', 'inherit', '1px solid blue', 'none', 'hidden', '', 'var(--x)', 'url("a;b")', 'solid', '0'];
const el = document.createElement('p'), other = document.createElement('p');
out.bad = [];
for (let i = 0; i < 1500; i++) {
  const n = pick(names), v = pick(values), before = el.getAttribute('style');
  // (a longhand takes more words than it should)
  if (v.includes(' ') && !['margin', 'padding', 'border', 'border-top', 'border-width', 'inset'].includes(n)) continue;
  el.style.setProperty(n, v, pick(['', '', 'important']));
  other.setAttribute('style', el.getAttribute('style') || '');
  const own = [...Array(el.style.length).keys()].map((i) => el.style.item(i) + '=' + el.style.getPropertyValue(el.style.item(i)));
  const read = [...Array(other.style.length).keys()].map((i) => other.style.item(i) + '=' + other.style.getPropertyValue(other.style.item(i)));
  if (own.join() !== read.join()) out.bad.push(before + ' | ' + n + ':' + v + ' | ' + own + ' | ' + read);
}
out.first = out.bad[0];
"#,
        &[("first", "undefined")],
    );
}
