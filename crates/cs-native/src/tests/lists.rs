//! `NodeList` and `HTMLCollection`: live and static ones, and a form's
//! controls.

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
