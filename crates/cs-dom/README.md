# cs-dom: the document tree

`src/lib.rs` is the tree; `src/range.rs` has points in it, live ranges
(kept in place by every mutation) and the selection; `src/shadow.rs` has
shadow trees, slot assignment and the flat tree.

- A shadow root is a fragment with no parent, tied to its host. The ordinary
  walks stay inside one tree; `flat_children`/`flat_parent` are the tree as
  rendered, `composed_ancestors` and `shadow_including_descendants` cross
  into shadow trees.
- Nodes live in a `Vec` and refer to each other by `NodeId(u32)`; the
  document is `ROOT`.
- Removed nodes stay allocated but detached, because JavaScript may still
  hold them.
- Every mutation bumps `Document::version`, so the engine knows when to
  restyle and relayout; `take_changes` lists what they were.
- `is_defined` is the `:defined` state: the embedder calls `set_defined` when
  a custom element is upgraded.
- It provides tree navigation (`children`, `descendants`, ancestors),
  mutation (insert, remove), attributes, text content, iterative
  `deep_clone`, and cross-document `import`.

It's used by cs-html (building), cs-css (matching), cs-layout, and
cs-native's JS natives.

`cargo test -p cs-dom`
