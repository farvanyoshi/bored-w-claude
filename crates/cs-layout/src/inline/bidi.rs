//! Text of both directions (CSS Writing Modes 3 §2.4): a paragraph's text
//! gets levels, and the pieces of a line are put in the order they show in.

use cs_css::direction::UnicodeBidi;
use cs_font::bidi;

use super::*;

/// The level of the parts of each item, by where they start in its text;
/// `None` when everything runs from left to right.
pub(super) fn levels(raw: &[Raw], root: &LBox) -> Option<Vec<Vec<(usize, u8)>>> {
    let turns = |r: &Raw| match r {
        Raw::Text(t) => bidi::is_needed(&t.text),
        Raw::Other(Item::Open(b)) => b.style.unicode_bidi != UnicodeBidi::Normal && b.style.rtl,
        _ => false,
    };
    let s = &root.style;
    if !s.rtl && !raw.iter().any(turns) {
        return None;
    }
    let mut out = vec![Vec::new(); raw.len()];
    let base = (s.unicode_bidi != UnicodeBidi::Plaintext).then_some(s.rtl);
    // a paragraph's text, with characters for boxes, and where items are
    let mut text = String::new();
    let mut parts: Vec<(usize, usize)> = Vec::new();
    let mut open: Vec<&LBox> = Vec::new();
    let mut flush = |text: &mut String, parts: &mut Vec<(usize, usize)>| {
        let (_, runs) = bidi::levels(text, base);
        for (k, &(item, from)) in parts.iter().enumerate() {
            let to = parts.get(k + 1).map_or(text.len(), |p| p.1);
            let first = runs.partition_point(|r| r.0 <= from).saturating_sub(1);
            for &(at, level) in &runs[first.min(runs.len())..] {
                if at >= to {
                    break;
                }
                out[item].push((at.saturating_sub(from), level));
            }
        }
        text.clear();
        parts.clear();
    };
    let controls = |b: &LBox| b.style.unicode_bidi.controls(b.style.rtl);
    for (i, r) in raw.iter().enumerate() {
        cs_mem::check_grow(text.len());
        match r {
            Raw::Text(t) => {
                parts.push((i, text.len()));
                text.push_str(&t.text);
            }
            Raw::Other(Item::Atomic(..)) => {
                parts.push((i, text.len()));
                text.push('\u{FFFC}');
            }
            Raw::Other(Item::Open(b)) => {
                parts.push((i, text.len()));
                text.push_str(controls(b).0);
                open.push(b);
            }
            Raw::Other(Item::Close(b)) => {
                parts.push((i, text.len()));
                text.push_str(controls(b).1);
                open.pop();
            }
            Raw::Other(Item::Break(_)) => {
                flush(&mut text, &mut parts);
                for b in &open {
                    text.push_str(controls(b).0);
                }
            }
            Raw::Other(_) => {}
        }
    }
    flush(&mut text, &mut parts);
    Some(out)
}

/// An inline box on a line, or the line itself.
struct Node {
    parent: usize,
    depth: usize,
    /// The item that opens it.
    item: usize,
    /// It starts, or ends, on this line.
    opened: bool,
    closed: bool,
    used: bool,
    /// Its first and last piece of the result.
    first: usize,
    last: usize,
}

/// Something that takes its place on a line, in a box, at a level.
struct Leaf {
    piece: Piece,
    node: usize,
    level: u8,
}

impl<'a> Lines<'_, 'a, '_> {
    /// Put a line's pieces in the order they show in from left to right. A
    /// box comes apart where others get in between; every part has its own
    /// `Open` and `Close`. `self.open` is moved on to the next line.
    pub(super) fn reorder(&mut self, pieces: Vec<Piece>) -> Vec<Piece> {
        let base = u8::from(self.root.style.rtl);
        let node = |parent, depth, item, opened| Node {
            parent,
            depth,
            item,
            opened,
            closed: false,
            used: false,
            first: usize::MAX,
            last: 0,
        };
        let mut nodes = vec![node(0, 0, 0, false)];
        let mut at = 0;
        for &item in &self.open {
            nodes.push(node(at, nodes[at].depth + 1, item, false));
            at = nodes.len() - 1;
        }
        let mut leaves: Vec<Leaf> = Vec::with_capacity(pieces.len());
        // a box without content is content itself
        fn end(nodes: &mut [Node], at: usize, leaves: &mut Vec<Leaf>, base: u8) {
            if !std::mem::replace(&mut nodes[at].used, true) {
                leaves.push(Leaf {
                    piece: Piece::new(PieceKind::Empty, 0.0),
                    node: at,
                    level: leaves.last().map_or(base, |l| l.level),
                });
            }
            let parent = nodes[at].parent;
            nodes[parent].used = true;
        }
        for piece in pieces {
            let level = match piece.kind {
                PieceKind::Open { item } => {
                    nodes.push(node(at, nodes[at].depth + 1, item, true));
                    at = nodes.len() - 1;
                    continue;
                }
                PieceKind::Close { .. } => {
                    end(&mut nodes, at, &mut leaves, base);
                    nodes[at].closed = true;
                    at = nodes[at].parent;
                    continue;
                }
                PieceKind::Text { item, .. } => self.text(item).level,
                PieceKind::Atomic { item } => match self.items[item] {
                    Item::Atomic(_, _, level) => level,
                    _ => base,
                },
                PieceKind::Abs { .. } => leaves.last().map_or(base, |l| l.level),
                PieceKind::Break | PieceKind::Empty => base,
            };
            nodes[at].used = true;
            leaves.push(Leaf {
                piece,
                node: at,
                level,
            });
        }
        self.open.clear();
        while at != 0 {
            end(&mut nodes, at, &mut leaves, base);
            self.open.push(nodes[at].item);
            at = nodes[at].parent;
        }
        self.open.reverse();

        let levels: Vec<u8> = leaves.iter().map(|l| l.level).collect();
        let mut out: Vec<Piece> = Vec::with_capacity(leaves.len() * 2);
        let mut path = Vec::new();
        let put = |out: &mut Vec<Piece>, p: Piece| {
            if out.len() == out.capacity() {
                cs_mem::check_grow(2 * std::mem::size_of_val(&out[..]));
            }
            out.push(p);
        };
        let close = |nodes: &mut [Node], out: &mut Vec<Piece>, n: usize| {
            let item = nodes[n].item;
            nodes[n].last = out.len();
            put(out, Piece::new(PieceKind::Close { item }, 0.0));
        };
        for k in bidi::order(&levels) {
            let leaf = &leaves[k];
            path.clear();
            let mut to = leaf.node;
            while to != at {
                if nodes[to].depth > nodes[at].depth {
                    path.push(to);
                    to = nodes[to].parent;
                } else {
                    close(&mut nodes, &mut out, at);
                    at = nodes[at].parent;
                }
            }
            for &n in path.iter().rev() {
                let first = &mut nodes[n].first;
                *first = (*first).min(out.len());
                let item = nodes[n].item;
                put(&mut out, Piece::new(PieceKind::Open { item }, 0.0));
            }
            at = leaf.node;
            put(&mut out, leaf.piece);
        }
        while at != 0 {
            close(&mut nodes, &mut out, at);
            at = nodes[at].parent;
        }
        for p in &mut out {
            p.edge = !matches!(p.kind, PieceKind::Open { .. } | PieceKind::Close { .. });
        }
        for n in &nodes[1..] {
            let b = self.box_of(n.item);
            let (left, right) = edges(b, self.cw);
            let (starts, ends) = if b.style.rtl {
                (n.closed, n.opened)
            } else {
                (n.opened, n.closed)
            };
            if starts {
                (out[n.first].edge, out[n.first].w) = (true, left);
            }
            if ends {
                (out[n.last].edge, out[n.last].w) = (true, right);
            }
        }
        out
    }
}
