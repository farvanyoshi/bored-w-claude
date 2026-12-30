//! # cs-html — HTML parsing from scratch
//!
//! * [`tokenizer`]: the HTML tokenizer (tags, attributes, comments,
//!   doctypes, raw text, character references from [`entities`])
//! * [`doctype`]: the rendering mode (quirks or not) a doctype asks for
//! * [`builder`]: tree construction into a [`cs_dom::Document`]; resumable
//!   at every `</script>` so a JS engine can run scripts (and
//!   `document.write`) during parsing
//! * `ahead`: what the rest of a document will load ([`Parser::ahead`])
//! * [`serialize`]: `innerHTML` / `outerHTML` and a debug dump
//! * [`xml`]: a small lenient XML parser for XHTML pages and SVG files

mod ahead;
pub mod builder;
pub mod doctype;
pub mod entities;
pub mod serialize;
pub mod stats;
pub mod tokenizer;
pub mod xml;

pub use builder::{Parser, Step};
use cs_dom::{Document, NodeId};

/// Parse a whole document, ignoring scripts.
pub fn parse_document(html: &str, scripting: bool) -> Document {
    let mut doc = Document::new();
    let mut p = Parser::new(html, scripting);
    while let Step::Script(_) = p.run(&mut doc) {}
    doc
}

/// [`parse_document`] for markup that may not make shadow roots
/// (`DOMParser`).
pub fn parse_inert_document(html: &str) -> Document {
    let mut doc = Document::new();
    let mut p = Parser::new(html, false);
    p.declarative_shadows = false;
    while let Step::Script(_) = p.run(&mut doc) {}
    doc
}

/// Parse `html` in the context of element `context` (for `innerHTML`).
/// Returns the new (detached) top-level nodes.
pub fn parse_fragment(doc: &mut Document, context: NodeId, html: &str) -> Vec<NodeId> {
    let scripting = scripting(doc, context);
    Parser::parse_fragment(doc, context, html, scripting, false)
}

/// [`parse_fragment`] for markup that may make shadow roots
/// (`setHTMLUnsafe`).
pub fn parse_fragment_unsafe(doc: &mut Document, context: NodeId, html: &str) -> Vec<NodeId> {
    let scripting = scripting(doc, context);
    Parser::parse_fragment(doc, context, html, scripting, true)
}

/// Can scripts run in what `context` holds?
fn scripting(doc: &Document, context: NodeId) -> bool {
    doc.scripting && !doc.is(context, "template") && !doc.is_inert(context)
}

#[cfg(test)]
mod tests {
    use super::*;
    use cs_dom::ROOT;

    #[test]
    fn adoption_agency_spec_examples() {
        let cases = [
            ("<p>1<b>2<i>3</b>4</i>5</p>", "<p>1<b>2<i>3</i></b><i>4</i>5</p>"),
            ("<b>1<p>2</b>3</p>", "<b>1</b><p><b>2</b>3</p>"),
            (
                "<a><p>X<a>Y</a>Z</p></a>",
                "<a></a><p><a>X</a><a>Y</a>Z</p>",
            ),
            (
                "<table><a>1<p>2</a>3</p>",
                "<a>1</a><p><a>2</a>3</p><table></table>",
            ),
            (
                "<b><b><b><b>x</b></b></b></b>",
                "<b><b><b><b>x</b></b></b></b>",
            ),
            ("<div><b>a</div>b", "<div><b>a</b></div><b>b</b>"),
            (
                "<b><b s><figcaption><b><b><b><b><ul></figcaption><",
                "<b><b s=\"\"><figcaption><b><b><b><b><ul></ul></b></b></b></b></figcaption><b><b><b>&lt;</b></b></b></b></b>",
            ),
        ];
        for (input, want) in cases {
            let got = body_dump(input);
            assert_eq!(got, want, "input {input}");
            // serialize -> parse is stable
            assert_eq!(body_dump(&got), got, "unstable {input}");
        }
    }

    #[test]
    fn declarative_shadow_roots() {
        let doc = parse_document(
            "<body><x-a><template shadowrootmode=open><style>p{}</style><slot></slot>\
             <div><template shadowrootmode=closed>in</template></div></template>light</x-a>\
             <ul><template shadowrootmode=open>no</template></ul>\
             <template><span><template shadowrootmode=open>inert</template></span></template>",
            false,
        );
        let body = doc.body().unwrap();
        let host = doc.element_children(body).next().unwrap();
        let root = doc.shadow_root(host).expect("a shadow root");
        let info = doc.shadow_info(root).unwrap().init;
        assert!(info.open && info.declarative);
        let tags: Vec<_> = doc.element_children(root).map(|n| doc.tag(n)).collect();
        assert_eq!(tags, [Some("style"), Some("slot"), Some("div")]);
        let inner = doc.element_children(root).last().unwrap();
        let closed = doc.shadow_root(inner).expect("a nested one");
        assert!(!doc.shadow_info(closed).unwrap().init.open);
        assert_eq!(doc.text_content(closed), "in");
        assert_eq!(doc.text_content(host), "light");
        // `ul` can't have one: the template stays a template
        let ul = doc.element_children(body).nth(1).unwrap();
        assert!(doc.shadow_root(ul).is_none());
        assert_eq!(doc.element_children(ul).count(), 1);
    }

    fn body_dump(html: &str) -> String {
        let doc = parse_document(html, false);
        let body = doc.body().expect("body");
        let mut out = String::new();
        for c in doc.children(body) {
            out.push_str(&serialize::outer_html(&doc, c));
        }
        out
    }

    /// A document that ends before its body still gets one (a head-only
    /// page had no body in the differential suite; Chromium's has).
    #[test]
    fn eof_before_body_inserts_body() {
        for html in [
            "",
            "<title>t</title>",
            "<!doctype html><script>1</script>",
            "<html><head></head>",
        ] {
            let doc = parse_document(html, false);
            assert!(doc.body().is_some(), "{html:?}");
            let html_el = doc.document_element().expect("html");
            assert_eq!(doc.children(html_el).count(), 2, "{html:?}");
        }
    }

    #[test]
    fn implied_structure() {
        let doc = parse_document("<title>T</title><p>x", false);
        let d = serialize::dump(&doc, ROOT);
        assert_eq!(d, "| <html>\n|   <head>\n|     <title>\n|       \"T\"\n|   <body>\n|     <p>\n|       \"x\"\n");
        assert_eq!(doc.title(), "T");
    }

    #[test]
    fn implied_end_tags() {
        assert_eq!(body_dump("<p>One<p>Two"), "<p>One</p><p>Two</p>");
        assert_eq!(
            body_dump("<ul><li>a<li>b</ul>"),
            "<ul><li>a</li><li>b</li></ul>"
        );
        assert_eq!(
            body_dump("<dl><dt>t<dd>d<dt>u</dl>"),
            "<dl><dt>t</dt><dd>d</dd><dt>u</dt></dl>"
        );
        assert_eq!(body_dump("<p>a<div>b</div>"), "<p>a</p><div>b</div>");
        assert_eq!(body_dump("x</p>y"), "x<p></p>y");
        assert_eq!(body_dump("<h1>a<h2>b"), "<h1>a</h1><h2>b</h2>");
        assert_eq!(
            body_dump("<select><option>a<option>b</select>"),
            "<select><option>a</option><option>b</option></select>"
        );
    }

    #[test]
    fn tables() {
        assert_eq!(
            body_dump("<table><tr><td>1<td>2</tr></table>"),
            "<table><tbody><tr><td>1</td><td>2</td></tr></tbody></table>"
        );
        // text directly in a table is foster-parented before it
        assert_eq!(
            body_dump("<table>foo<tr><td>x</td></tr></table>"),
            "foo<table><tbody><tr><td>x</td></tr></tbody></table>"
        );
        assert_eq!(
            body_dump("<table><thead><tr><th>h</th></tr><tbody><tr><td>c</td></tr></table>"),
            "<table><thead><tr><th>h</th></tr></thead><tbody><tr><td>c</td></tr></tbody></table>"
        );
    }

    #[test]
    fn formatting_reconstruction() {
        assert_eq!(
            body_dump("<p><b>x</p><p>y"),
            "<p><b>x</b></p><p><b>y</b></p>"
        );
        assert_eq!(
            body_dump("<a href=1>a<a href=2>b"),
            "<a href=\"1\">a</a><a href=\"2\">b</a>"
        );
    }

    #[test]
    fn raw_text_and_entities() {
        assert_eq!(
            body_dump("<p title=\"a&amp;b\">&lt;x&gt; &copy;</p>"),
            "<p title=\"a&amp;b\">&lt;x&gt; ©</p>"
        );
        assert_eq!(
            body_dump("<textarea>\n<b>a</b></textarea>"),
            "<textarea>&lt;b&gt;a&lt;/b&gt;</textarea>"
        );
        assert_eq!(body_dump("<pre>\nline</pre>"), "<pre>line</pre>");
        let doc = parse_document("<style>p > a { }</style><body>", false);
        assert!(serialize::inner_html(&doc, doc.head().unwrap()).contains("p > a"));
    }

    #[test]
    fn scripts_pause_parsing_and_document_write() {
        let mut doc = Document::new();
        let mut p = Parser::new("<script>w()</script><p>after</p>", true);
        match p.run(&mut doc) {
            Step::Script(s) => {
                assert_eq!(doc.text_content(s), "w()");
                p.write("<b>written</b>");
                p.write("<i>in order</i>");
            }
            Step::Done => panic!("expected a script"),
        }
        assert_eq!(p.run(&mut doc), Step::Done);
        let body = doc.body().unwrap();
        assert_eq!(
            serialize::inner_html(&doc, body),
            "<b>written</b><i>in order</i><p>after</p>"
        );
    }

    #[test]
    fn multibyte_characters_at_token_edges() {
        // each of these used to slice a string inside a character
        let doc = parse_document("<p é=1 →>x</p>", false);
        let p = doc.descendants(ROOT).find(|&n| doc.is(n, "p")).unwrap();
        assert_eq!(doc.attr(p, "é"), Some("1"));
        assert_eq!(doc.attr(p, "→"), Some(""));
        for html in [
            "<!é→→→→→→ x>after",
            "<!doctyp€ html>after",
            "<title>a</é→→→→</title>b",
            "<script>x</→→→→→→→→</script>y",
            "<textarea></t€xtarea></textarea>",
            "<p \u{10ffff}\u{10ffff}=\u{10ffff}>",
            "<\u{fffd}>< \u{fffd}></\u{fffd}>",
        ] {
            let doc = parse_document(html, true);
            assert!(doc.descendants(ROOT).count() > 0, "{html}");
        }
        let doc = parse_document("<title>a</é→→→→</title>b", false);
        let t = doc.descendants(ROOT).find(|&n| doc.is(n, "title")).unwrap();
        assert_eq!(doc.text_content(t), "a</é→→→→");
    }

    #[test]
    fn hostile_markup_stays_linear() {
        // misnested formatting: each <p> may rebuild at most three <b>
        // (the "Noah's Ark clause"), not every <b> opened before it
        let n = 4000;
        let start = std::time::Instant::now();
        let doc = parse_document(&"<b><p>".repeat(n), false);
        let bs = doc.descendants(ROOT).filter(|&x| doc.is(x, "b")).count();
        assert!(bs <= 4 * n + 4, "{bs} <b> elements for {n} in the source");
        assert_eq!(doc.descendants(ROOT).filter(|&x| doc.is(x, "p")).count(), n);
        // three identical entries survive, as the specification says
        let d = parse_document("<b><b><b><b><p>x", false);
        let p = d.descendants(ROOT).find(|&x| d.is(x, "p")).unwrap();
        assert_eq!(d.ancestors(p).filter(|&x| d.is(x, "b")).count(), 4);
        let d = parse_document("<b><b><b><b><p></p></b></b></b></b><i>x", false);
        let i = d.descendants(ROOT).find(|&x| d.is(x, "i")).unwrap();
        assert_eq!(d.ancestors(i).filter(|&x| d.is(x, "b")).count(), 0);
        // different attributes are different entries
        let d = parse_document("<b id=1><b id=2><b id=3><b id=4></p><p>x", false);
        let p = d
            .descendants(ROOT)
            .filter(|&x| d.is(x, "p"))
            .last()
            .unwrap();
        assert_eq!(d.ancestors(p).filter(|&x| d.is(x, "b")).count(), 4);

        // a tag with very many attributes: the first of each name wins
        let attrs: String = (0..200_000)
            .map(|i| format!("a{}=v{i} ", i % 100_000))
            .collect();
        let d = parse_document(&format!("<p {attrs}>x"), false);
        let p = d.descendants(ROOT).find(|&x| d.is(x, "p")).unwrap();
        assert_eq!(d.attr(p, "a7"), Some("v7"));
        assert_eq!(d.attr(p, "a99999"), Some("v99999"));
        assert!(start.elapsed() < std::time::Duration::from_secs(10));
    }

    #[test]
    fn distinct_formatting_elements_stay_linear() {
        // Noah's Ark only merges identical entries: formatting elements that
        // all differ (here by id) were each compared with every earlier one,
        // so nesting them was quadratic. At most MAX_TREE_DEPTH of them are
        // kept active after the last marker (more could not be rebuilt as
        // nesting anyway, the depth limit flattens them)
        let n = 40_000;
        let html: String = (0..n).map(|i| format!("<b id=x{i}>")).collect();
        let start = std::time::Instant::now();
        let doc = parse_document(&format!("{html}text"), false);
        assert!(
            start.elapsed() < std::time::Duration::from_secs(5),
            "{n} nested formatting elements took {:?}",
            start.elapsed()
        );
        assert_eq!(doc.descendants(ROOT).filter(|&x| doc.is(x, "b")).count(), n);
        // a paragraph after them rebuilds at most MAX_TREE_DEPTH, the latest
        let html: String = (0..600).map(|i| format!("<b id=y{i}>")).collect();
        let d = parse_document(&format!("<p>{html}</p><p>x"), false);
        let p = d
            .descendants(ROOT)
            .filter(|&x| d.is(x, "p"))
            .last()
            .unwrap();
        let rebuilt: Vec<NodeId> = d.descendants(p).filter(|&x| d.is(x, "b")).collect();
        assert_eq!(rebuilt.len(), builder::MAX_TREE_DEPTH);
        assert_eq!(d.attr(rebuilt[0], "id"), Some("y88"));
    }

    #[test]
    fn nesting_is_capped() {
        // 100k unclosed divs: parsed in linear time, at most MAX_TREE_DEPTH deep
        let html = "<div>".repeat(100_000) + "x";
        let start = std::time::Instant::now();
        let doc = parse_document(&html, false);
        assert!(start.elapsed() < std::time::Duration::from_secs(5));
        let depth = doc
            .descendants(ROOT)
            .map(|n| doc.ancestors(n).count())
            .max()
            .unwrap();
        assert!(depth <= builder::MAX_TREE_DEPTH + 2, "{depth}");
        assert_eq!(
            doc.descendants(ROOT).filter(|&n| doc.is(n, "div")).count(),
            100_000
        );
        // serializing a deep tree doesn't recurse
        let mut d = Document::new();
        let mut cur = ROOT;
        for _ in 0..200_000 {
            let e = d.create_element("b", cs_dom::Namespace::Html, vec![]);
            d.append_child(cur, e);
            cur = e;
        }
        assert_eq!(
            serialize::outer_html(&d, d.node(ROOT).first_child.unwrap()).len(),
            7 * 200_000
        );
        let copy = d.deep_clone(ROOT);
        assert_eq!(d.descendants(copy).count(), 200_001);
    }

    #[test]
    fn noscript_serialization_follows_scripting() {
        // scripting on: noscript holds raw text, which serializes unescaped
        let doc = parse_document("<body><noscript>&amp;<b>", true);
        let body = doc.body().unwrap();
        assert_eq!(
            serialize::inner_html(&doc, body),
            "<noscript>&amp;<b></noscript>"
        );
        let again = parse_document(&serialize::outer_html(&doc, ROOT), true);
        assert_eq!(
            serialize::outer_html(&again, ROOT),
            serialize::outer_html(&doc, ROOT)
        );
        // scripting off: its children are ordinary nodes and text is escaped
        let doc = parse_document("<body><noscript>&amp;<b>", false);
        let body = doc.body().unwrap();
        assert_eq!(
            serialize::inner_html(&doc, body),
            "<noscript>&amp;<b></b></noscript>"
        );
    }

    #[test]
    fn end_tag_that_pops_foreign_content_resets_tokenizer() {
        // `</rt>` pops the open <svg>; the next tag name is lowercased again
        assert_eq!(
            body_dump("<rt><svg></rt><DIV>"),
            "<rt><svg></svg></rt><div></div>"
        );
        // `</br>` and `</p>` leave foreign content, like a start tag `<br>`
        assert_eq!(body_dump("<svg></br>x"), "<svg></svg><br>x");
        assert_eq!(body_dump("<svg></p>x"), "<svg></svg><p></p>x");
    }

    #[test]
    fn end_tag_ignores_formatting_before_a_marker() {
        // the outer <b> is not the caption's: the fourth `</b>` inside it
        // (the Noah's Ark clause dropped one) must not close the outer one
        let html = "<b><p><table><caption><b><b><b><b></b></b></b></b></caption></table></p></b>";
        let once = body_dump(html);
        assert_eq!(body_dump(&once), once);
    }

    #[test]
    fn fragments() {
        let mut doc = parse_document("<ul id=l></ul>", false);
        let ul = doc.get_element_by_id("l").unwrap();
        let kids = parse_fragment(&mut doc, ul, "<li>a<li>b <i>c</i>");
        for k in kids {
            doc.append_child(ul, k);
        }
        assert_eq!(
            serialize::inner_html(&doc, ul),
            "<li>a</li><li>b <i>c</i></li>"
        );
    }

    #[test]
    fn table_part_fragments_get_no_extra_wrappers() {
        for (tag, html, want) in [
            (
                "tbody",
                "<tr><td>a<tr><td>b",
                "<tr><td>a</td></tr><tr><td>b</td></tr>",
            ),
            ("thead", "<td>a", "<tr><td>a</td></tr>"),
            ("tr", "<td>a<th>b", "<td>a</td><th>b</th>"),
            ("table", "<tr><td>a", "<tbody><tr><td>a</td></tr></tbody>"),
        ] {
            let mut doc = parse_document("", false);
            let ctx = doc.create_element(tag, cs_dom::Namespace::Html, Vec::new());
            for k in parse_fragment(&mut doc, ctx, html) {
                doc.append_child(ctx, k);
            }
            assert_eq!(serialize::inner_html(&doc, ctx), want, "in <{tag}>");
        }
    }

    #[test]
    fn template_contents_are_a_fragment() {
        let doc = parse_document(
            "<body><template id=t><p>in<b>x</b></template><i>after</i>",
            false,
        );
        let t = doc.get_element_by_id("t").unwrap();
        // the template has no children of its own; its contents are apart
        assert_eq!(doc.children(t).count(), 0);
        let c = doc.template_content(t).expect("content");
        assert_eq!(doc.children(c).count(), 1);
        assert_eq!(serialize::inner_html(&doc, t), "<p>in<b>x</b></p>");
        // not reachable from the document
        assert!(!doc.descendants(ROOT).any(|n| doc.is(n, "p")));
        assert_eq!(
            body_dump("<body><template><p>in</template><i>after</i>"),
            "<template><p>in</p></template><i>after</i>"
        );
        // table parts need no table
        assert_eq!(
            body_dump("<body><template><tr><td>1<td>2</template>"),
            "<template><tr><td>1</td><td>2</td></tr></template>"
        );
        assert_eq!(
            body_dump("<body><template><col><td>x</template>"),
            "<template><col><td>x</td></template>"
        );
        assert_eq!(
            body_dump("<body><template><li>a<template><b>n</b></template></template>"),
            "<template><li>a<template><b>n</b></template></li></template>"
        );
        // in a table, and in the head
        assert_eq!(
            body_dump("<body><table><template><tr><td>z</template><tr><td>y</table>"),
            "<table><template><tr><td>z</td></tr></template><tbody><tr><td>y</td></tr></tbody></table>"
        );
        let d = parse_document("<head><template><meta></template><title>q</title>", false);
        assert_eq!(d.title(), "q");
        // as the context of a fragment, and when copied
        let mut d = parse_document("<template id=t></template>", false);
        let t = d.get_element_by_id("t").unwrap();
        let kids = parse_fragment(&mut d, t, "<tr><td>q</td></tr><p>r");
        assert_eq!(kids.len(), 2);
        let c = d.template_content(t).unwrap();
        for k in kids {
            d.append_child(c, k);
        }
        let copy = d.deep_clone(t);
        assert_eq!(
            serialize::outer_html(&d, copy),
            "<template id=\"t\"><tr><td>q</td></tr><p>r</p></template>"
        );
        assert_ne!(d.template_content(copy), d.template_content(t));
    }

    #[test]
    fn scripts_in_template_contents_do_not_pause_the_parser() {
        let mut doc = Document::new();
        let mut p = Parser::new(
            "<body><template><script>1</script></template><script>2</script>",
            true,
        );
        let Step::Script(s) = p.run(&mut doc) else {
            panic!("expected the document's script")
        };
        assert_eq!(doc.text_content(s), "2");
        assert_eq!(p.run(&mut doc), Step::Done);
    }

    #[test]
    fn template_nesting_is_capped_and_eof_is_clean() {
        let html = "<body>".to_string() + &"<template>".repeat(5000) + "x";
        let doc = parse_document(&html, false);
        // every level hangs under its host: depth through hosts is capped
        let mut depth = 0;
        let mut cur = doc.body().unwrap();
        while let Some(c) = doc
            .children(doc.template_content(cur).unwrap_or(cur))
            .find(|&k| doc.is(k, "template"))
        {
            depth += 1;
            cur = c;
        }
        assert!(depth <= builder::MAX_TREE_DEPTH + 2, "{depth}");
        // an unclosed template at the end of input leaves the parser sane
        assert_eq!(
            body_dump("<body><template><p>a"),
            "<template><p>a</p></template>"
        );
    }

    #[test]
    fn svg_and_comments() {
        assert_eq!(
            body_dump("<svg viewBox=\"0 0 1 1\"><circle r=1 /></svg><!--c--><p>x"),
            "<svg viewBox=\"0 0 1 1\"><circle r=\"1\"></circle></svg><!--c--><p>x</p>"
        );
    }

    #[test]
    fn foreign_end_tags_are_lowercased() {
        assert_eq!(body_dump("<svg></BR>x"), "<svg></svg><br>x");
        assert_eq!(body_dump("<svg></P>x"), "<svg></svg><p></p>x");
    }

    #[test]
    fn foreign_breakout_start_tag_is_lowercased() {
        assert_eq!(
            body_dump("<svg><DIV CLASS=a>x"),
            "<svg></svg><div class=\"a\">x</div>"
        );
    }

    #[test]
    fn foreign_end_tag_stops_at_integration_point() {
        assert_eq!(
            body_dump("<svg><foreignObject></p>"),
            "<svg><foreignObject><p></p></foreignObject></svg>"
        );
        assert_eq!(body_dump("<math><mi></p>"), "<math><mi><p></p></mi></math>");
    }

    #[test]
    fn other_documents_have_no_scripting() {
        use cs_dom::Namespace;
        let html = "<noscript><p>a&lt;</noscript>";
        let mut doc = Document::new();
        doc.scripting = true;
        let live = doc.create_element("div", Namespace::Html, vec![]);
        let template = doc.create_element("template", Namespace::Html, vec![]);
        let inert = doc.create_element("div", Namespace::Html, vec![]);
        let other = doc.create_document_node("text/html");
        doc.append_child(other, inert);
        for (context, text, out) in [
            (live, "<p>a&lt;", html),
            (template, "a<", "<noscript><p>a&lt;</p></noscript>"),
            (inert, "a<", "<noscript><p>a&lt;</p></noscript>"),
        ] {
            let k = parse_fragment(&mut doc, context, html)[0];
            doc.append_child(context, k);
            assert_eq!(doc.text_content(k), text);
            assert_eq!(serialize::outer_html(&doc, k), out);
        }
        // text in it is not markup when it's read again
        let k = parse_fragment(&mut doc, inert, "<noscript>&lt;b&gt;</noscript>")[0];
        doc.append_child(inert, k);
        assert_eq!(
            serialize::outer_html(&doc, k),
            "<noscript>&lt;b&gt;</noscript>"
        );
    }

    #[test]
    fn svg_is_not_serialized_like_html() {
        let mut doc = Document::new();
        let html = "<svg><style>a&lt;b</style><link>c</link></svg><style>a<b</style>";
        let nodes = parse_fragment(&mut doc, ROOT, html);
        let out: String = nodes
            .iter()
            .map(|&k| serialize::outer_html(&doc, k))
            .collect();
        assert_eq!(out, html);
    }

    #[test]
    fn attribute_values_are_escaped() {
        let mut doc = Document::new();
        let html = "<a title=\"&lt;b&gt; &amp;&nbsp;&quot;'\">x</a>";
        let k = parse_fragment(&mut doc, ROOT, html)[0];
        assert_eq!(serialize::outer_html(&doc, k), html);
    }

    #[test]
    fn noscript_fragment_with_scripting_is_rawtext() {
        let mut doc = Document::new();
        doc.scripting = true;
        let ns = doc.create_element("noscript", cs_dom::Namespace::Html, vec![]);
        let kids = parse_fragment(&mut doc, ns, "<b>x</b>&amp;");
        assert_eq!(kids.len(), 1);
        assert_eq!(doc.text(kids[0]), Some("<b>x</b>&amp;"));
        for k in kids {
            doc.append_child(ns, k);
        }
        assert_eq!(serialize::inner_html(&doc, ns), "<b>x</b>&amp;");
    }

    #[test]
    fn adoption_scope_respects_namespace_boundaries() {
        // svg title is a scope boundary: </b> inside it cannot close the outer b
        assert_eq!(
            body_dump("<b><svg><title></b>x"),
            "<b><svg><title>x</title></svg></b>"
        );
        // an HTML element named foreignObject is not a boundary
        assert_eq!(
            body_dump("<b><foreignObject></b>x"),
            "<b><foreignobject></foreignobject></b>x"
        );
    }

    #[test]
    fn integration_point_content_follows_html_rules() {
        assert_eq!(
            body_dump("<svg><foreignObject><SPAN CLASS=a>x</SPAN>"),
            "<svg><foreignObject><span class=\"a\">x</span></foreignObject></svg>"
        );
    }
}
