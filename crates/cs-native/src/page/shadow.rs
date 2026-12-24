//! The style sheets of shadow trees: their `<style>` and `<link>` elements
//! and `adoptedStyleSheets`, handed to the cascade per shadow root.

use std::collections::HashMap;
use std::sync::Arc;

use cs_css::{MediaContext, ShadowSheet};
use cs_dom::{NodeId, ROOT};

use super::{media_matches, Page};

/// Most text of `adoptedStyleSheets` that one tree takes.
const MAX_ADOPTED: usize = 4 << 20;

#[derive(Default)]
pub(crate) struct ShadowStyles {
    /// The `adoptedStyleSheets` of the document (under `ROOT`) and of
    /// shadow roots: their texts.
    adopted: HashMap<NodeId, Vec<Arc<str>>>,
    /// Parsed sheets by text and base URL, so that the instances of a
    /// component share them.
    parsed: HashMap<(Arc<str>, String), Arc<ShadowSheet>>,
    /// The roots that have sheets in the cascade.
    styled: Vec<NodeId>,
    /// A shadow tree's sheets changed.
    pub dirty: bool,
    /// One of them has a `:hover` rule.
    pub hover: bool,
}

impl Page {
    /// Set the `adoptedStyleSheets` of the document (`ROOT`) or of a shadow
    /// root to these texts.
    pub fn adopt_sheets(&mut self, root: NodeId, sheets: Vec<String>) {
        let mut left = MAX_ADOPTED;
        let sheets: Vec<Arc<str>> = sheets
            .into_iter()
            .take_while(|s| {
                let fits = s.len() <= left;
                left = left.saturating_sub(s.len());
                fits
            })
            .map(Arc::from)
            .collect();
        let old = self.shadow_styles.adopted.get(&root);
        if old.map_or(sheets.is_empty(), |o| *o == sheets) {
            return;
        }
        if sheets.is_empty() {
            self.shadow_styles.adopted.remove(&root);
        } else {
            self.shadow_styles.adopted.insert(root, sheets);
        }
        if root == ROOT {
            self.sheets_dirty = true;
            self.style_dirty = true;
        } else {
            self.shadow_styles.dirty = true;
        }
    }

    pub(super) fn adopted(&self, root: NodeId) -> &[Arc<str>] {
        self.shadow_styles
            .adopted
            .get(&root)
            .map_or(&[], Vec::as_slice)
    }

    /// Give the cascade the sheets of every shadow tree. `order`: the
    /// page's sheets in cascade order.
    pub(super) fn sync_shadow_styles(&mut self, order: &[(usize, bool)], media: &MediaContext) {
        self.shadow_styles.dirty = false;
        let mut trees: HashMap<NodeId, Vec<(Arc<str>, String)>> = HashMap::new();
        let mut hover = false;
        for &(i, leading_layers_only) in order {
            let s = &self.sheets[i];
            let Some(root) = s.root.filter(|_| !leading_layers_only) else {
                continue;
            };
            let s = s.alias.map_or(s, |a| &self.sheets[a]);
            let Some(css) = &s.css else { continue };
            if !media_matches(&self.sheets[i].media, media) {
                continue;
            }
            let list = trees.entry(root).or_default();
            list.push((Arc::from(css.as_str()), s.base.to_string()));
        }
        let base = self.base.to_string();
        for (&root, sheets) in &self.shadow_styles.adopted {
            if root != ROOT {
                let list = trees.entry(root).or_default();
                list.extend(sheets.iter().map(|s| (s.clone(), base.clone())));
            }
        }
        let mut used = HashMap::new();
        let mut styled = Vec::with_capacity(trees.len());
        for (root, list) in trees {
            let sheets = list
                .into_iter()
                .map(|key| {
                    if let Some(s) = used.get(&key) {
                        return Arc::clone(s);
                    }
                    let parsed = self.shadow_styles.parsed.remove(&key).unwrap_or_else(|| {
                        let base = cs_net::url::Url::parse(&key.1).ok();
                        let resolve = |u: &str| match base.as_ref().map(|b| b.join(u)) {
                            Some(Ok(x)) => x.to_string(),
                            _ => u.to_string(),
                        };
                        Arc::new(ShadowSheet::new(&key.0, &resolve))
                    });
                    hover |= key.0.contains(":hover");
                    used.insert(key, parsed.clone());
                    parsed
                })
                .collect();
            styled.push(root);
            self.cascade.set_shadow_sheets(root, sheets);
        }
        // trees that have none any more
        for root in std::mem::replace(&mut self.shadow_styles.styled, styled) {
            if !self.shadow_styles.styled.contains(&root) {
                self.cascade.set_shadow_sheets(root, Vec::new());
            }
        }
        self.shadow_styles.parsed = used;
        self.shadow_styles.hover = hover;
    }
}
