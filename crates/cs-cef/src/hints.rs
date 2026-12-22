//! Link hints for a page and the pages embedded in it.
//!
//! [`crate::bridge::HINTS`] runs in the isolated world of every frame and
//! finds what can be clicked there. Frames of other sites live in processes
//! of their own, which the DevTools protocol reaches through a session each
//! (`Target.setAutoAttach`). The place of a frame comes from the browser
//! (the box of its element in the page around it), not from a script, so a
//! page can't move another one's hints.

use std::time::{Duration, Instant};

use cef::*;
use cs_api::{HintTarget, Rect, TabEvent};

use crate::bridge;
use crate::cdp::{get, number, send, text, world_params, Call};
use crate::client::Shared;

/// Hints of frames that haven't answered by then are left out.
const PATIENCE: Duration = Duration::from_millis(800);
const MAX_FRAMES: usize = 60;
const MAX_HINTS: usize = 800;

/// The next thing to learn, with an index into the sessions or frames.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Step {
    /// Of a session: its frames in other processes (they come as events),
    /// then its own.
    Attach(usize),
    Tree(usize),
    /// Of a frame: its element, that one's place, and its links.
    Owner(usize),
    Quads(usize),
    World(usize),
    Links(usize),
}

struct Session {
    /// The protocol's name for it; empty for the tab's own.
    id: String,
    /// The session with the element that holds this one's outermost frame,
    /// and that frame's id.
    owner: Option<(usize, String)>,
    root: Option<usize>,
}

struct Frame {
    id: String,
    session: usize,
    parent: Option<String>,
    /// Its element's box, in the coordinates of the process that has it.
    place: Option<Area>,
    links: Vec<HintTarget>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Area {
    left: f64,
    top: f64,
    right: f64,
    bottom: f64,
}

impl Area {
    fn moved(self, x: f64, y: f64) -> Area {
        Area {
            left: self.left + x,
            top: self.top + y,
            right: self.right + x,
            bottom: self.bottom + y,
        }
    }

    fn within(self, o: Area) -> Area {
        Area {
            left: self.left.max(o.left),
            top: self.top.max(o.top),
            right: self.right.min(o.right),
            bottom: self.bottom.min(o.bottom),
        }
    }

    /// In device pixels.
    fn rect(self, dpr: f64) -> Rect {
        let px = |v: f64| (v * dpr).round() as i32;
        let (l, t) = (px(self.left), px(self.top));
        Rect::new(
            l,
            t,
            (px(self.right) - l).max(0),
            (px(self.bottom) - t).max(0),
        )
    }
}

/// The search for hints under way in a tab.
pub struct Scan {
    started: Instant,
    /// Replies to come.
    waiting: usize,
    sessions: Vec<Session>,
    frames: Vec<Frame>,
}

impl Scan {
    fn new() -> Scan {
        let page = Session {
            id: String::new(),
            owner: None,
            root: None,
        };
        Scan {
            started: Instant::now(),
            waiting: 0,
            sessions: vec![page],
            frames: Vec::new(),
        }
    }

    fn add_frames(&mut self, tree: &DictionaryValue, session: usize) {
        let Some(id) = text(tree, &["frame", "id"]) else {
            return;
        };
        if self.frames.len() >= MAX_FRAMES {
            return;
        }
        let i = self.frames.len();
        self.sessions[session].root.get_or_insert(i);
        self.frames.push(Frame {
            id,
            session,
            parent: text(tree, &["frame", "parentId"]),
            place: None,
            links: Vec::new(),
        });
        let children = get(tree, &["childFrames"]).and_then(|v| v.list());
        if let Some(children) = children {
            for c in 0..children.size() {
                if let Some(child) = children.dictionary(c) {
                    self.add_frames(&child, session);
                }
            }
        }
    }

    /// The session that has frame `i`'s element; None for the page itself.
    fn owner(&self, i: usize) -> Option<usize> {
        let s = &self.sessions[self.frames[i].session];
        match &s.owner {
            _ if s.root != Some(i) => Some(self.frames[i].session),
            Some((session, _)) => Some(*session),
            None => None,
        }
    }

    /// Where frame `i` is in the page (its left top corner), and the part of
    /// it that shows.
    fn place(&self, i: usize, page: Area) -> Option<(f64, f64, Area)> {
        let Some(owner) = self.owner(i) else {
            return Some((0.0, 0.0, page));
        };
        let f = &self.frames[i];
        let around = self.sessions[owner].root.filter(|r| *r != i)?;
        let (x, y, _) = self.place(around, page)?;
        let place = f.place?.moved(x, y);
        // (a frame's own scrolled parent may cut it off)
        let parent = f.parent.as_ref();
        let parent = parent.and_then(|p| self.frames.iter().position(|f| f.id == *p));
        let (_, _, clip) = self.place(parent.filter(|p| *p < i).unwrap_or(around), page)?;
        Some((place.left, place.top, place.within(clip)))
    }

    fn targets(self, width: f64, height: f64, dpr: f64) -> Vec<HintTarget> {
        let page = Area {
            left: 0.0,
            top: 0.0,
            right: width,
            bottom: height,
        };
        let mut out = Vec::new();
        for (i, f) in self.frames.iter().enumerate() {
            let Some((x, y, clip)) = self.place(i, page) else {
                continue;
            };
            let clip = clip.rect(dpr);
            let (x, y) = ((x * dpr).round() as i32, (y * dpr).round() as i32);
            for link in &f.links {
                let rect = link.rect.translate(x, y).intersect(&clip);
                if rect.w >= 2 && rect.h >= 2 && out.len() < MAX_HINTS {
                    out.push(HintTarget {
                        rect,
                        ..link.clone()
                    });
                }
            }
        }
        out
    }
}

fn step(shared: &Shared, session: usize, step: Step, method: &str, params: &str) {
    let id = {
        let mut sh = shared.borrow_mut();
        let Some(scan) = sh.cdp.scan.as_mut() else {
            return;
        };
        scan.waiting += 1;
        scan.sessions[session].id.clone()
    };
    if !send(shared, &id, Call::Scan(step), method, params) {
        done(shared);
    }
}

const ATTACH: &str = r#""autoAttach":true,"waitForDebuggerOnStart":false,"flatten":true"#;

/// Find the hints; they come as [`TabEvent::HintTargets`].
pub fn find(shared: &Shared) {
    if shared.borrow().cdp.scan.is_some() {
        return; // its answer is on the way
    }
    shared.borrow_mut().cdp.scan = Some(Scan::new());
    step(shared, 0, Step::Attach(0), "Target.setAutoAttach", ATTACH);
}

/// A process with a frame of the page in `parent` can be spoken to.
pub fn on_attached(shared: &Shared, parent: &str, params: &DictionaryValue) {
    if text(params, &["targetInfo", "type"]).as_deref() != Some("iframe") {
        return;
    }
    let (Some(id), Some(frame)) = (
        text(params, &["sessionId"]),
        text(params, &["targetInfo", "targetId"]),
    ) else {
        return;
    };
    let new = {
        let mut sh = shared.borrow_mut();
        let Some(scan) = sh.cdp.scan.as_mut() else {
            return;
        };
        let Some(owner) = scan.sessions.iter().position(|s| s.id == parent) else {
            return;
        };
        if scan.sessions.len() >= MAX_FRAMES {
            return;
        }
        scan.sessions.push(Session {
            id,
            owner: Some((owner, frame)),
            root: None,
        });
        scan.sessions.len() - 1
    };
    let next = Step::Attach(new);
    step(shared, new, next, "Target.setAutoAttach", ATTACH);
}

pub fn on_reply(shared: &Shared, at: Step, reply: Option<DictionaryValue>) {
    match (at, reply) {
        (Step::Attach(s), _) => step(shared, s, Step::Tree(s), "Page.getFrameTree", ""),
        (Step::Tree(s), Some(r)) => {
            let new: Vec<(usize, String, Option<usize>)> = {
                let mut sh = shared.borrow_mut();
                let Some(scan) = sh.cdp.scan.as_mut() else {
                    return;
                };
                let first = scan.frames.len();
                let tree = get(&r, &["frameTree"]).and_then(|v| v.dictionary());
                if let Some(tree) = tree {
                    scan.add_frames(&tree, s);
                }
                let all = first..scan.frames.len();
                all.map(|i| (i, scan.frames[i].id.clone(), scan.owner(i)))
                    .collect()
            };
            for (i, id, owner) in new {
                if let Some(owner) = owner {
                    let params = format!(r#""frameId":{}"#, bridge::js_string(&id));
                    step(shared, owner, Step::Owner(i), "DOM.getFrameOwner", &params);
                }
                let params = world_params(&id);
                step(
                    shared,
                    s,
                    Step::World(i),
                    "Page.createIsolatedWorld",
                    &params,
                );
            }
        }
        (Step::Owner(i), Some(r)) => {
            let owner = shared.borrow().cdp.scan.as_ref().and_then(|s| s.owner(i));
            if let (Some(node), Some(owner)) = (number(&r, &["backendNodeId"]), owner) {
                let params = format!(r#""backendNodeId":{node}"#);
                step(
                    shared,
                    owner,
                    Step::Quads(i),
                    "DOM.getContentQuads",
                    &params,
                );
            }
        }
        (Step::Quads(i), Some(r)) => {
            let quad = get(&r, &["quads"])
                .and_then(|v| v.list())
                .and_then(|l| l.list(0))
                .map(|q| (0..q.size()).filter_map(|i| number_in(&q, i)).collect());
            if let Some(scan) = shared.borrow_mut().cdp.scan.as_mut() {
                scan.frames[i].place = quad.and_then(area);
            }
        }
        (Step::World(i), Some(r)) => {
            let session = {
                let sh = shared.borrow();
                sh.cdp.scan.as_ref().map(|s| s.frames[i].session)
            };
            if let (Some(world), Some(s)) = (number(&r, &["executionContextId"]), session) {
                let params = format!(
                    r#""expression":{},"contextId":{world},"returnByValue":true"#,
                    bridge::js_string(bridge::HINTS)
                );
                step(shared, s, Step::Links(i), "Runtime.evaluate", &params);
            }
        }
        (Step::Links(i), Some(r)) => {
            let links = text(&r, &["result", "value"]).unwrap_or_default();
            if let Some(scan) = shared.borrow_mut().cdp.scan.as_mut() {
                scan.frames[i].links = bridge::parse_hints(&links);
            }
        }
        (_, None) => {} // the frame went away: the others still count
    }
    done(shared);
}

/// One reply less to wait for.
fn done(shared: &Shared) {
    let last = match shared.borrow_mut().cdp.scan.as_mut() {
        Some(scan) => {
            scan.waiting -= 1;
            scan.waiting == 0
        }
        None => false,
    };
    if last {
        finish(shared);
    }
}

/// Go on without the frames that take too long.
pub fn give_up_waiting(shared: &Shared) {
    let late = {
        let sh = shared.borrow();
        let scan = sh.cdp.scan.as_ref();
        scan.is_some_and(|s| s.started.elapsed() > PATIENCE)
    };
    if late {
        finish(shared);
    }
}

fn finish(shared: &Shared) {
    {
        let mut sh = shared.borrow_mut();
        let Some(scan) = sh.cdp.scan.take() else {
            return;
        };
        sh.cdp.forget_scan();
        let dpr = f64::from(sh.viewport.scale * sh.zoom).max(0.01);
        let (w, h) = (sh.viewport.width, sh.viewport.height);
        let targets = scan.targets(f64::from(w) / dpr, f64::from(h) / dpr, dpr);
        sh.events.push(TabEvent::HintTargets(targets));
    }
    let off = r#""autoAttach":false,"waitForDebuggerOnStart":false,"flatten":true"#;
    send(shared, "", Call::Ignore, "Target.setAutoAttach", off);
}

fn number_in(list: &ListValue, i: usize) -> Option<f64> {
    let t = list.get_type(i);
    match t {
        ValueType::INT => Some(f64::from(list.int(i))),
        ValueType::DOUBLE => Some(list.double(i)),
        _ => None,
    }
}

/// The box around a quad's four corners.
fn area(quad: Vec<f64>) -> Option<Area> {
    if quad.len() != 8 {
        return None;
    }
    let min = |from: usize| {
        quad.iter()
            .skip(from)
            .step_by(2)
            .copied()
            .fold(f64::MAX, f64::min)
    };
    let max = |from: usize| {
        quad.iter()
            .skip(from)
            .step_by(2)
            .copied()
            .fold(f64::MIN, f64::max)
    };
    Some(Area {
        left: min(0),
        top: min(1),
        right: max(0),
        bottom: max(1),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use cs_api::HintKind;

    fn frame(id: &str, session: usize, parent: Option<&str>, place: Option<[f64; 4]>) -> Frame {
        let link = HintTarget {
            rect: Rect::new(10, 10, 20, 10),
            kind: HintKind::Link,
            url: None,
            text: id.into(),
        };
        Frame {
            id: id.into(),
            session,
            parent: parent.map(str::to_string),
            place: place.map(|[left, top, w, h]| Area {
                left,
                top,
                right: left + w,
                bottom: top + h,
            }),
            links: vec![link],
        }
    }

    #[test]
    fn hints_go_where_the_frames_are() {
        let mut scan = Scan::new();
        scan.sessions[0].root = Some(0);
        scan.sessions.push(Session {
            id: "x".into(),
            owner: Some((0, "other".into())),
            root: Some(3),
        });
        scan.frames = vec![
            frame("page", 0, None, None),
            frame("a", 0, Some("page"), Some([100.0, 50.0, 200.0, 100.0])),
            // in `a`, but in the page's coordinates; `a` shows 5 px of its link
            frame("b", 0, Some("a"), Some([275.0, 60.0, 100.0, 50.0])),
            frame("other", 1, None, Some([0.0, 300.0, 100.0, 100.0])),
            frame("inner", 1, Some("other"), Some([40.0, 40.0, 100.0, 10.0])),
            frame("lost", 1, Some("other"), None),
        ];
        let got = scan.targets(400.0, 400.0, 2.0);
        let got: Vec<_> = got.iter().map(|t| (t.text.as_str(), t.rect)).collect();
        assert_eq!(
            got,
            [
                ("page", Rect::new(10, 10, 20, 10)),
                ("a", Rect::new(210, 110, 20, 10)),
                ("b", Rect::new(560, 130, 20, 10)),
                ("other", Rect::new(10, 610, 20, 10)),
                ("inner", Rect::new(90, 690, 20, 10)),
            ]
        );
    }

    #[test]
    fn a_frame_that_is_cut_off_gives_no_hints() {
        let mut scan = Scan::new();
        scan.sessions[0].root = Some(0);
        scan.frames = vec![
            frame("page", 0, None, None),
            frame("below", 0, Some("page"), Some([0.0, 395.0, 100.0, 100.0])),
        ];
        assert_eq!(scan.targets(400.0, 400.0, 1.0).len(), 1);
    }
}
