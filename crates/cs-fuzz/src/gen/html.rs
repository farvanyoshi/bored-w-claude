//! Random HTML: trees of real elements with attributes, entities,
//! comments, tables, forms, templates, foreign content, and (in whole
//! pages) `<style>` and `<script>` from the CSS and JS generators.

use crate::rng::Rng;

const TAGS: &[&str] = &[
    "div",
    "p",
    "span",
    "a",
    "b",
    "i",
    "em",
    "strong",
    "u",
    "s",
    "code",
    "pre",
    "h1",
    "h2",
    "h3",
    "ul",
    "ol",
    "li",
    "dl",
    "dt",
    "dd",
    "table",
    "caption",
    "colgroup",
    "col",
    "thead",
    "tbody",
    "tfoot",
    "tr",
    "td",
    "th",
    "form",
    "input",
    "button",
    "select",
    "option",
    "optgroup",
    "textarea",
    "label",
    "fieldset",
    "legend",
    "img",
    "br",
    "hr",
    "wbr",
    "blockquote",
    "q",
    "sub",
    "sup",
    "small",
    "big",
    "font",
    "center",
    "nobr",
    "marquee",
    "template",
    "svg",
    "math",
    "details",
    "summary",
    "section",
    "article",
    "nav",
    "header",
    "footer",
    "main",
    "aside",
    "figure",
    "figcaption",
    "iframe",
    "object",
    "embed",
    "video",
    "audio",
    "canvas",
    "noscript",
    "ruby",
    "rt",
    "rp",
    "bdi",
    "bdo",
    "abbr",
    "mark",
    "meter",
    "progress",
    "output",
    "dialog",
    "slot",
    "frameset",
    "frame",
    "plaintext",
    "xmp",
    "listing",
    "textarea",
    "title",
    "base",
    "link",
    "meta",
    "x-el",
    "image",
    "isindex",
    "keygen",
    "head",
    "body",
    "html",
    "menu",
    "dir",
    "applet",
    "search",
];

const VOID: &[&str] = &[
    "input", "img", "br", "hr", "wbr", "col", "embed", "link", "meta", "base", "frame", "image",
    "keygen", "isindex",
];

const ATTRS: &[&str] = &[
    "id",
    "class",
    "style",
    "title",
    "lang",
    "dir",
    "hidden",
    "href",
    "src",
    "alt",
    "type",
    "name",
    "value",
    "checked",
    "selected",
    "disabled",
    "colspan",
    "rowspan",
    "width",
    "height",
    "size",
    "cols",
    "rows",
    "start",
    "reversed",
    "span",
    "align",
    "valign",
    "bgcolor",
    "color",
    "face",
    "border",
    "cellpadding",
    "cellspacing",
    "nowrap",
    "tabindex",
    "contenteditable",
    "draggable",
    "open",
    "multiple",
    "placeholder",
    "maxlength",
    "srcset",
    "xmlns",
    "xlink:href",
    "viewBox",
    "d",
    "x",
    "y",
    "r",
    "fill",
    "charset",
    "http-equiv",
    "content",
    "for",
    "form",
    "action",
    "method",
    "target",
    "rel",
    "data-x",
    "aria-label",
    "onclick",
    "onload",
    "is",
    "slot",
    "popover",
    "inert",
];

const VALUES: &[&str] = &[
    "",
    "a",
    "b c",
    "1",
    "0",
    "-1",
    "2",
    "1000",
    "99999999999",
    "50%",
    "10px",
    "auto",
    "javascript:void(0)",
    "#",
    "x.png",
    "data:image/gif;base64,R0lGODlhAQABAAAAACw=",
    "https://e.x/",
    "text",
    "checkbox",
    "radio",
    "submit",
    "hidden",
    "number",
    "color",
    "date",
    "file",
    "rtl",
    "ltr",
    "true",
    "false",
    "utf-8",
    "refresh",
    "0; url=x",
    "red",
    "\u{0}",
    "&amp;",
    "&#x0;",
    "&#xD800;",
    "'\"",
    "<b>",
    "\u{202e}",
    "M0 0L10 10z",
];

const TEXT: &[&str] = &[
    "hello",
    "world",
    " ",
    "  \n\t ",
    "a b c",
    "&amp;",
    "&lt;",
    "&gt;",
    "&nbsp;",
    "&copy",
    "&#65;",
    "&#x1F600;",
    "&#0;",
    "&#xD800;",
    "&#x110000;",
    "&#128;",
    "&notin;",
    "&noti",
    "&AMP",
    "&",
    "<",
    ">",
    "\u{0}",
    "\r\n",
    "\u{feff}",
    "é",
    "中文字",
    "😀",
    "ﷺ",
    "\u{202e}",
    "x\u{301}",
    "averyveryverylongwordwithoutanybreakopportunityatall",
    "1 2 3 4 5 6 7 8",
    "\u{ad}",
    "\u{200b}",
    "<!-- c -->",
    "<!-->",
    "<!---->",
    "<!doctype html>",
    "<![CDATA[x]]>",
    "</p>",
    "</br>",
    "</td>",
    "</ table>",
    "<?pi?>",
    "<p/>",
    "<a<b>",
    "</>",
];

/// A fragment of `depth` levels at most.
pub fn fragment(rng: &mut Rng, depth: usize) -> String {
    let mut out = String::new();
    nodes(rng, depth, &mut out);
    out
}

fn nodes(rng: &mut Rng, depth: usize, out: &mut String) {
    for _ in 0..rng.range(1, 5) {
        match rng.below(10) {
            0..=2 => out.push_str(rng.pick(TEXT)),
            3 if depth > 0 && rng.chance(1, 4) => nest(rng, out),
            _ if depth > 0 => element(rng, depth - 1, out),
            _ => out.push_str(rng.pick(TEXT)),
        }
    }
}

fn attrs(rng: &mut Rng, out: &mut String) {
    for _ in 0..rng.small() {
        let name = *rng.pick(ATTRS);
        out.push(' ');
        out.push_str(name);
        match rng.below(6) {
            0 => {}
            1 => {
                out.push('=');
                out.push_str(&rng.pick(VALUES).replace([' ', '>', '"', '\''], ""));
            }
            2 if name == "style" => {
                out.push_str("=\"");
                out.push_str(&crate::gen::css::declarations(rng).replace('"', "'"));
                out.push('"');
            }
            _ => {
                let q = *rng.pick(&["\"", "'"]);
                out.push('=');
                out.push_str(q);
                out.push_str(&rng.pick(VALUES).replace(q, ""));
                out.push_str(q);
            }
        }
    }
}

fn element(rng: &mut Rng, depth: usize, out: &mut String) {
    let tag = *rng.pick(TAGS);
    let upper = rng.chance(1, 20);
    let name = if upper {
        tag.to_ascii_uppercase()
    } else {
        tag.to_string()
    };
    out.push('<');
    out.push_str(&name);
    attrs(rng, out);
    if rng.chance(1, 20) {
        out.push_str(" /");
    }
    out.push('>');
    if VOID.contains(&tag) {
        return;
    }
    match tag {
        "style" => out.push_str(&crate::gen::css::stylesheet(rng)),
        "textarea" | "title" | "xmp" => out.push_str(rng.pick(TEXT)),
        "plaintext" => {
            out.push_str(rng.pick(TEXT));
            return;
        }
        _ => nodes(rng, depth, out),
    }
    // sometimes no end tag, sometimes a wrong one
    match rng.below(10) {
        0 => {}
        1 => {
            out.push_str("</");
            out.push_str(rng.pick(TAGS));
            out.push('>');
        }
        _ => {
            out.push_str("</");
            out.push_str(&name);
            out.push('>');
        }
    }
}

/// The structures the tree builder finds hardest: misnested formatting,
/// tables with stray content, nested forms, select contents, foreign
/// content with breakout tags.
fn nest(rng: &mut Rng, out: &mut String) {
    let s = *rng.pick(&[
        "<b><i></b></i>",
        "<a><p><a>x</a></p></a>",
        "<table>x<tr>y<td>z</table>",
        "<table><td><table><td>",
        "<p><table><p>",
        "<form><form><input></form>",
        "<select><option>a<option>b<optgroup><option><select>",
        "<svg><p>x</svg>",
        "<math><mi><svg><foreignObject><p>",
        "<svg><title><b></title></svg>",
        "<template><tr><td>t</td></template>",
        "<template><template><col></template></template>",
        "<frameset><frame></frameset>",
        "<ul><li><ul><li></ul>",
        "<dl><dt><dd><dt>",
        "<h1><h2>x</h1></h2>",
        "<b><b><b><b><p>x</b>",
        "<font><table></font><tr><td></table>",
        "<button><button>",
        "<noscript><p></noscript>",
        "<ruby>a<rt>b<rp>c</ruby>",
        "<caption><div></caption>",
        "<isindex prompt=x>",
        "<image src=x>",
        "<script>document.write('<p>w')</script>",
        "</br></p></x>",
        "<math><annotation-xml encoding=text/html><div>",
        "<head><body><head>",
        "<html lang=x><html dir=y>",
    ]);
    out.push_str(s);
}

/// A whole page: doctype or not, head with style, body, script.
pub fn page(rng: &mut Rng) -> String {
    let mut out = String::new();
    if rng.chance(3, 4) {
        out.push_str("<!DOCTYPE html>");
    }
    out.push_str("<html><head><meta charset=utf-8><style>");
    out.push_str(&crate::gen::css::stylesheet(rng));
    out.push_str("</style></head><body>");
    out.push_str(&fragment(rng, 6));
    for _ in 0..rng.range(1, 3) {
        out.push_str("<script>");
        let js = crate::gen::js::program(rng, true);
        out.push_str(&js.replace("</script", "<\\/script"));
        out.push_str("</script>");
        out.push_str(&fragment(rng, 3));
    }
    out
}
