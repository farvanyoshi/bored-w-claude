# cs-html: HTML parsing from scratch

| File | Contents |
|---|---|
| `src/tokenizer.rs` | the WHATWG tokenizer states (tags, attributes, comments, doctypes, raw text/RCDATA/script data), character references |
| `src/entities.rs` | the named character reference table |
| `src/builder.rs` | tree construction into a `cs_dom::Document` (insertion modes, element scopes, implied end tags, foster parenting). `Parser` is **resumable**: `run()` stops at each `</script>` (`Step::Script(node)`) so the engine can run the script, and `write()` supports `document.write`. Nesting deeper than `MAX_TREE_DEPTH` (512) is flattened, as in Chromium |
| `src/serialize.rs` | `inner_html`/`outer_html` (iterative) and a debug `dump` |
| `src/lib.rs` | `parse_document(html, scripting)`, `parse_fragment` (for `innerHTML`) |

`cargo test -p cs-html`
