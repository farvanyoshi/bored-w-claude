# cs-css: CSS from scratch

| File | Contents |
|---|---|
| `src/tokenizer.rs`, `src/parser.rs` | CSS Syntax Level 3 (with nesting): rules, at-rules, declarations |
| `src/selector.rs` | Selectors Level 4 subset: all combinators, common pseudo-classes (incl. `:is/:where/:not/:has`, state pseudo-classes via `ElementState`), `::before`/`::after`, specificity |
| `src/values.rs` | lengths, percentages, `calc()`, colours |
| `src/media.rs` | media queries (`MediaContext`) and `@supports` |
| `src/style.rs` | `ComputedStyle`: every supported property, parsing and computing values |
| `src/cascade.rs` | the cascade: UA sheet (`src/ua.css`), presentational hints, author sheets, inline styles, `var()`, inheritance → `StyleMap`; `MAX_RENDER_DEPTH` (512) |

**Parsed but not applied yet:**
- `transform`, `transition`, `animation` and `box-shadow`. `cascade.rs`
  lists them as "supported" so `@supports` answers truthfully about
  parsing.
- `grid-template-*` and grid placement: `display: grid` is parsed, but
  grid layout doesn't exist yet. See HANDOFF.md §4.6.

`cargo test -p cs-css`
