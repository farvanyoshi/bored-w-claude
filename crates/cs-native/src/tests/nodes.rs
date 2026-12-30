//! Walking the document and attributes as objects (`dom.js`).
//! Chromium gives the same answers.

use super::*;

const PAGE: &str = "<body><div id=r><p id=a>1<b id=b>2</b></p><i id=c><u id=d>3</u><s id=e></s></i><q id=f></q></div>\
<script>const $ = (id) => document.getElementById(id), ids = (w, go) => { const l = []; for (let n; (n = w[go]()); ) l.push(n.id || n.nodeName); return l.join(' '); };</script>";

#[test]
fn node_iterators_follow_removals() {
    let mut h = H::open(&[("index.html", PAGE)]);
    h.js("var it = document.createNodeIterator($('r'), NodeFilter.SHOW_ELEMENT), seen = []");
    // each node leaves while the iterator is on it, or in it
    h.js("for (let n; (n = it.nextNode()); ) { seen.push(n.id); if (n.id === 'b' || n.id === 'c') n.remove(); }");
    assert_eq!(h.js("seen.join(' ')"), "r a b c f");
    assert_eq!(h.js("ids(it, 'previousNode')"), "f a r");
    assert_eq!(
        h.js("[it.referenceNode.id, it.pointerBeforeReferenceNode].join()"),
        "r,true"
    );
    // the next node leaves
    h.js("it.nextNode(); it.nextNode(); it.previousNode(); $('a').remove()");
    assert_eq!(
        h.js("[it.referenceNode.id, it.pointerBeforeReferenceNode].join()"),
        "f,true"
    );
    // by markup that replaces it
    h.js("$('r').innerHTML = '<p id=x></p>'");
    assert_eq!(
        h.js("[it.referenceNode.id, it.pointerBeforeReferenceNode].join()"),
        "r,false"
    );
    assert_eq!(h.js("ids(it, 'nextNode')"), "x");
}

#[test]
fn tree_walkers_obey_their_filter() {
    let mut h = H::open(&[("index.html", PAGE)]);
    h.js("var w = (r) => document.createTreeWalker($('r'), NodeFilter.SHOW_ELEMENT, (n) => n.id === 'c' ? r : NodeFilter.FILTER_ACCEPT)");
    assert_eq!(
        h.js("ids(w(NodeFilter.FILTER_SKIP), 'nextNode')"),
        "a b d e f"
    );
    // what is in a rejected node is left out with it
    assert_eq!(
        h.js("ids(w(NodeFilter.FILTER_REJECT), 'nextNode')"),
        "a b f"
    );
    let back = "(r) => { const t = w(r); t.currentNode = $('f'); return ids(t, 'previousNode'); }";
    assert_eq!(
        h.js(&format!("({back})(NodeFilter.FILTER_SKIP)")),
        "e d b a r"
    );
    assert_eq!(
        h.js(&format!("({back})(NodeFilter.FILTER_REJECT)")),
        "b a r"
    );
    // the children of a skipped node stand in for it
    let siblings =
        "(r) => { const t = w(r); return t.firstChild().id + ' ' + ids(t, 'nextSibling'); }";
    assert_eq!(
        h.js(&format!("({siblings})(NodeFilter.FILTER_SKIP)")),
        "a d e f"
    );
    assert_eq!(
        h.js(&format!("({siblings})(NodeFilter.FILTER_REJECT)")),
        "a f"
    );
    assert_eq!(h.js("document.createTreeWalker($('r'), NodeFilter.SHOW_ELEMENT, { acceptNode: (n) => n.id > 'c' || 3 }).firstChild().id"), "d");
    assert_eq!(h.js("(() => { const t = document.createTreeWalker($('r'), NodeFilter.SHOW_ALL, () => { try { t.nextNode(); } catch (e) { throw e.name; } }); try { t.nextNode(); } catch (e) { return e; } })()"), "InvalidStateError");
}

#[test]
fn attributes_are_objects() {
    let mut h = H::open(&[("index.html", PAGE)]);
    h.js("var p = $('a'); p.setAttribute('title', 'one'); var t = p.getAttributeNode('TITLE')");
    // one object each, on one live list
    assert_eq!(
        h.js("[t === p.attributes.title, t === p.attributes[1], p.attributes === p.attributes, t instanceof Node, t.nodeType, t.ownerElement === p].join()"),
        "true,true,true,true,2,true"
    );
    h.js("var l = p.attributes; p.setAttribute('title', 'two'); p.setAttribute('lang', 'en')");
    assert_eq!(
        h.js("[t.value, l.length, l[2].name, l.lang.value].join()"),
        "two,3,lang,en"
    );
    // taken off
    assert_eq!(h.js("[p.removeAttributeNode(t) === t, p.hasAttribute('title'), t.value, t.ownerElement, l.length, l.title].join()"), "true,false,two,,2,");
    assert_eq!(
        h.js("(() => { try { p.removeAttributeNode(t); } catch (e) { return e.name; } })()"),
        "NotFoundError"
    );
    // a value it has on its own stays there when it's put on
    h.js("t.value = 'three'");
    assert_eq!(
        h.js("[$('b').setAttributeNode(t), $('b').title, t.ownerElement.id].join()"),
        ",three,b"
    );
    assert_eq!(
        h.js("(() => { try { p.setAttributeNode(t); } catch (e) { return e.name; } })()"),
        "InUseAttributeError"
    );
    // it takes the place of another
    h.js("var n = document.createAttribute('title'); n.value = 'four'");
    assert_eq!(
        h.js("[$('b').setAttributeNode(n) === t, t.ownerElement, t.value, $('b').title].join()"),
        "true,,three,four"
    );
    // gone by other ways
    h.js("p.dataset.k = 1; var k = p.getAttributeNode('data-k'); delete p.dataset.k; var i = p.getAttributeNode('id'); p.removeAttribute('id')");
    assert_eq!(
        h.js(
            "[k.ownerElement, k.value, i.ownerElement, i.value, [...l].map((a) => a.name)].join()"
        ),
        ",1,,a,lang"
    );
}

#[test]
fn images_of_other_documents_do_not_load() {
    let page = "<body><script>
        const d = document.implementation.createHTMLDocument('');
        d.body.innerHTML = '<img src=1.png>';
        d.body.firstChild.setAttribute('src', '2.png');
        new Image().src = '3.png';
        document.body.append(d.body.firstChild.cloneNode());
        document.body.lastChild.src = '4.png';
        </script>";
    let (port, seen) = serve(vec![route("/", "text/html", "", page)]);
    let mut h = H::open_url(
        &format!("http://127.0.0.1:{port}/"),
        PathBuf::new(),
        NativeOptions::default(),
    );
    h.run_for(Duration::from_millis(300));
    let mut got: Vec<String> = seen
        .lock()
        .unwrap()
        .iter()
        .map(|h| h.line.clone())
        .collect();
    got.sort();
    assert_eq!(got, ["GET /", "GET /3.png", "GET /4.png"]);
}
