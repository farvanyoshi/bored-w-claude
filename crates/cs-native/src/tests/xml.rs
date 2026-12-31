//! Names, namespaces and documents that scripts make or parse.
//! Chromium gives the same answers.

use super::*;

const PAGE: &str = "<!DOCTYPE html><title>page</title><body><svg id=v><use id=u xlink:href='#a'></use></svg><p id=p xml:lang=en></p>\
<script>const $ = (id) => document.getElementById(id), X = 'http://www.w3.org/1999/xlink', H = 'http://www.w3.org/1999/xhtml';\
const T = (f) => { try { return f(); } catch (e) { return e.name; } };\
const xml = (t, type = 'text/xml') => new DOMParser().parseFromString(t, type), text = (n) => new XMLSerializer().serializeToString(n);</script>";

#[test]
fn attributes_have_namespaces() {
    let mut h = H::open(&[("index.html", PAGE)]);
    assert_eq!(
        h.js("[$('u').getAttributeNS(X, 'href'), $('u').getAttributeNS(null, 'href'), $('u').attributes[1].prefix, $('u').attributes[1].localName].join()"),
        "#a,,xlink,href"
    );
    h.js("$('u').setAttributeNS(X, 'href', '#b')");
    assert_eq!(
        h.js("$('u').getAttribute('xlink:href') + $('u').attributes.length"),
        "#b2"
    );
    h.js("$('u').removeAttributeNS(X, 'href')");
    assert_eq!(h.js("$('v').innerHTML"), "<use id=\"u\"></use>");
    // the HTML parser puts those of HTML elements in none
    assert_eq!(
        h.js("$('p').getAttributeNS(null, 'xml:lang') + $('p').attributes[1].namespaceURI"),
        "ennull"
    );
    assert_eq!(
        h.js("[T(() => $('p').setAttributeNS(null, 'a:b', 1)), T(() => $('p').setAttributeNS(X, 'xmlns', 1)), T(() => $('p').setAttribute('a b', 1)), T(() => $('p').toggleAttribute(''))].join()"),
        "NamespaceError,NamespaceError,InvalidCharacterError,InvalidCharacterError"
    );
    h.js("var a = document.createAttributeNS(X, 'xlink:href'); a.value = 'c'; $('u').setAttributeNode(a)");
    assert_eq!(
        h.js("[$('u').getAttributeNodeNS(X, 'href') === a, $('u').cloneNode().getAttributeNS(X, 'href')].join()"),
        "true,c"
    );
}

#[test]
fn elements_have_namespaces() {
    let mut h = H::open(&[("index.html", PAGE)]);
    assert_eq!(
        h.js("var e = document.createElementNS('urn:x', 'p:Foo'); [e.tagName, e.localName, e.prefix, e.namespaceURI, e instanceof SVGElement, e.outerHTML].join()"),
        "p:Foo,Foo,p,urn:x,false,<p:Foo></p:Foo>"
    );
    assert_eq!(
        h.js("var b = document.createElementNS(H, 'x:B'); [b.tagName, b.localName, document.createElementNS(null, 'q').namespaceURI].join()"),
        "X:B,B,"
    );
    h.js("$('p').append(e, b)");
    assert_eq!(
        h.js("[document.getElementsByTagName('p:Foo').length, document.getElementsByTagNameNS('urn:x', 'Foo').length, document.getElementsByTagNameNS('*', 'Foo').length, document.getElementsByTagNameNS(H, 'Foo').length].join()"),
        "1,1,1,0"
    );
    assert_eq!(
        h.js("[e.lookupNamespaceURI('p'), e.lookupPrefix('urn:x'), $('p').isDefaultNamespace(H), $('p').lookupNamespaceURI('q')].join()"),
        "urn:x,p,true,"
    );
    assert_eq!(
        h.js("[T(() => document.createElement('1')), T(() => document.createElementNS(null, 'a:b')), T(() => document.createElement('a\"b').localName)].join()"),
        "InvalidCharacterError,NamespaceError,a\"b"
    );
}

#[test]
fn xml_is_read_as_xml() {
    let mut h = H::open(&[("index.html", PAGE)]);
    h.js("var d = xml('<?xml version=\"1.0\"?><?s h?><!DOCTYPE rss PUBLIC \"p\" \"s\"><rss xmlns:m=\"urn:m\"><link>http://a/</link><m:link href=\"z\"/><item><m:c url=\"1\"/><pubDate>x &amp; y</pubDate></item></rss>')");
    assert_eq!(
        h.js("[d.constructor.name, d.contentType, d.documentElement.tagName, d.querySelector('link').textContent, d.querySelector('pubDate').textContent].join()"),
        "XMLDocument,text/xml,rss,http://a/,x & y"
    );
    assert_eq!(
        h.js("[d.getElementsByTagName('link').length, d.getElementsByTagName('m:link').length, d.querySelectorAll('link').length, d.getElementsByTagNameNS('urn:m', 'c')[0].getAttribute('url'), d.documentElement.namespaceURI].join()"),
        "1,1,2,1,"
    );
    assert_eq!(
        h.js("[d.firstChild.nodeType, d.firstChild.target, d.firstChild.data, d.doctype.publicId, d.doctype.systemId].join()"),
        "7,s,h,p,s"
    );
    assert_eq!(
        h.js("d.querySelector('item').outerHTML"),
        "<item><m:c xmlns:m=\"urn:m\" url=\"1\"/><pubDate>x &amp; y</pubDate></item>"
    );
    // what isn't well-formed says so
    assert_eq!(
        h.js("['<a><b></a>', '<a>', '', '<a/><b/>', '<a x=1/>', '<p:a/>', 'x', '<a b/>', '<a>&lt;<!-- x --></a> ', '<a xmlns:p=\"u\"><p:a p:b=\"\"/></a>'].map((t) => +!!xml(t).querySelector('parsererror')).join('')"),
        "1111111100"
    );
}

#[test]
fn xml_is_written_as_xml() {
    let mut h = H::open(&[("index.html", PAGE)]);
    assert_eq!(
        h.js("text($('v'))"),
        "<svg xmlns=\"http://www.w3.org/2000/svg\" id=\"v\"><use id=\"u\" xmlns:xlink=\"http://www.w3.org/1999/xlink\" xlink:href=\"#a\"/></svg>"
    );
    assert_eq!(
        h.js("$('p').innerHTML = 'a<br><b></b>&lt;'; text($('p'))"),
        "<p xmlns=\"http://www.w3.org/1999/xhtml\" id=\"p\" xml:lang=\"en\">a<br /><b></b>&lt;</p>"
    );
    assert_eq!(
        h.js("text(document.implementation.createDocument('http://www.w3.org/2000/svg', 'svg', null))"),
        "<svg xmlns=\"http://www.w3.org/2000/svg\"/>"
    );
}

#[test]
fn documents_of_scripts() {
    let mut h = H::open(&[("index.html", PAGE)]);
    assert_eq!(
        h.js("var d = new Document(); [d.contentType, d.URL, d.location, d.createElement('Div').tagName, T(() => d.append('text'))].join()"),
        "application/xml,about:blank,,Div,HierarchyRequestError"
    );
    // a node belongs to the document that made it, until it moves
    assert_eq!(
        h.js("var o = document.implementation.createHTMLDocument('other'), n = o.createElement('DIV'); [n.tagName, n.ownerDocument === o, (o.body.append(n), n.remove(), n.ownerDocument === o), (document.body.append(n), n.remove(), n.ownerDocument === document)].join()"),
        "DIV,true,true,true"
    );
    assert_eq!(
        h.js("o.title = 'new'; [o.title, document.title, xml('<title>t</title>', 'text/html').title].join()"),
        "new,page,t"
    );
    assert_eq!(
        h.js("[T(() => document.append(document.createElement('x'))), T(() => document.append('t')), T(() => $('p').append(o.doctype)), T(() => $('p').insertBefore(n, $('v')))].join()"),
        "HierarchyRequestError,HierarchyRequestError,HierarchyRequestError,NotFoundError"
    );
}

#[test]
fn text_changes_take_their_arguments() {
    let mut h = H::open(&[("index.html", PAGE)]);
    assert_eq!(
        h.js("var t = document.createTextNode('a'); t.appendData(null); t.data"),
        "anull"
    );
    assert_eq!(
        h.js("t.data = null; [t.length, T(() => t.appendData())].join()"),
        "0,TypeError"
    );
    assert_eq!(
        h.js("$('p').innerHTML = '<b></b><i></i>'; var b = $('p').firstChild; b.before('x', b); b.replaceWith(b, 'y'); $('p').innerHTML"),
        "x<b></b>y<i></i>"
    );
}

#[test]
fn xhr_reads_xml() {
    let mut h = H::open(&[
        ("index.html", PAGE),
        (
            "feed.xml",
            "<rss><link>http://l/</link><item/><item/></rss>",
        ),
        ("bad.xml", "<rss><item></rss>"),
    ]);
    h.js("var got = [], get = (u) => { const x = new XMLHttpRequest(); x.open('GET', u); x.overrideMimeType('text/xml'); x.onload = () => got.push(x.responseXML && x.responseXML.querySelector('link').textContent + x.responseXML.querySelectorAll('item').length); x.send(); }; get('feed.xml'); get('bad.xml')");
    h.wait_js("got.length", "2");
    assert_eq!(h.js("got.sort().join()"), "http://l/2,");
}
