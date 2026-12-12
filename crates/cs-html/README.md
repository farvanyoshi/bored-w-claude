# cs-html: HTML parsing from scratch

| File | Contents |
|---|---|
| `src/tokenizer.rs` | the WHATWG tokenizer states (tags, attributes, comments, doctypes, raw text/RCDATA/script data), character references; past 32 attributes on a tag, duplicates are found with a set, so the check stays linear |
| `src/entities.rs` | the named character reference table |
| `src/builder.rs` | tree construction into a `cs_dom::Document` (insertion modes, element scopes, implied end tags, foster parenting). `Parser` is **resumable**: `run()` stops at each `</script>` (`Step::Script(node)`) so the engine can run the script, and `write()` supports `document.write`. Nesting deeper than `MAX_TREE_DEPTH` (512) is flattened, as in Chromium. The list of active formatting elements keeps at most three identical entries after the last marker (the specification's "Noah's Ark clause") and at most 512 in all, so `<b><p>` repeated or `<b id=1><b id=2>…` stays linear |
| `src/stats.rs` | a thread-local counter of tree-builder steps for the benchmarks (`cs-bench`) |
| `src/serialize.rs` | `inner_html`/`outer_html` (iterative) and a debug `dump` |
| `src/lib.rs` | `parse_document(html, scripting)`, `parse_fragment` (for `innerHTML`) |

`cargo test -p cs-html`
