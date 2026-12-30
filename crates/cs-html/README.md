# cs-html: HTML parsing from scratch

| File | Contents |
|---|---|
| `src/tokenizer.rs` | the WHATWG tokenizer states (tags, attributes, comments, doctypes, raw text/RCDATA/script data), character references; past 32 attributes on a tag, duplicates are found with a set, so the check stays linear |
| `src/doctype.rs` | the rendering mode a doctype asks for: standards, limited quirks or quirks (`Document::quirks`, `limited_quirks`) |
| `src/entities.rs` | the named character reference table |
| `src/xml.rs` | a small XML parser. `parse_strict`, for `DOMParser` and `responseXML`: namespaces, processing instructions, and a `parsererror` element where the document is not well-formed. `parse`, lenient, for SVG files used as images: elements in the SVG namespace (XHTML where `xmlns` says so), attributes, text, CDATA, character and HTML named references; the declaration, processing instructions, comments and the doctype (internal subset included, its entities not expanded) are skipped; a mismatched end tag closes up to its element, a syntax error stops parsing and keeps what was built; depth 256 and 200,000 nodes at most |
| `src/ahead.rs` | `Parser::ahead`: the scripts and links in the rest of a document, for a parser that waits for a script |
| `src/builder.rs` | tree construction into a `cs_dom::Document` (insertion modes, element scopes, implied end tags, foster parenting). `Parser` is **resumable**: `run()` stops at each `</script>` (`Step::Script(node)`) so the engine can run the script, and `write()` supports `document.write`. Nesting deeper than `MAX_TREE_DEPTH` (512) is flattened, as in Chromium. The list of active formatting elements keeps at most three identical entries after the last marker (the specification's "Noah's Ark clause") and at most 512 in all, so `<b><p>` repeated or `<b id=1><b id=2>…` stays linear. Misnested formatting elements are handled by the specification's adoption agency algorithm (a formatting end tag looks only after the last marker). `Document` records the scripting flag it was parsed with, so `<noscript>` serializes as raw text when it was parsed with scripting. After a foreign (svg/math) element is closed the tokenizer leaves foreign mode, and `</br>` and `</p>` leave foreign content as the specification says. Found by the fuzzer (`cs-fuzz`, F95 to F99 in VERIFICATION.md) |
| `src/stats.rs` | a thread-local counter of tree-builder steps for the benchmarks (`cs-bench`) |
| `src/serialize.rs` | `inner_html`/`outer_html` (iterative), the `xml` of `XMLSerializer`, and a debug `dump` |
| `src/lib.rs` | `parse_document(html, scripting)`, `parse_fragment` (for `innerHTML`) |

`cargo test -p cs-html`
