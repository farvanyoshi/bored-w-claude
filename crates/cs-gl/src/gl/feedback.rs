//! Transform feedback: what the vertex shader writes, into buffers.

use super::*;

/// Where it goes.
#[derive(Default)]
pub struct Feedback {
    pub(super) buffers: [Option<(Ref<Buffer>, usize, usize)>; 4],
    pub(super) on: bool,
    pub(super) paused: bool,
    pub(super) bound: bool,
    /// points, lines or triangles
    mode: u32,
    /// vertices written so far
    count: usize,
    pub(super) program: Option<Ref<ProgramObj>>,
}

impl Feedback {
    pub(super) fn going(&self) -> bool {
        self.on && !self.paused
    }
}

impl Gl {
    pub(super) fn begin_feedback(&mut self, mode: u32) -> Ret {
        if !matches!(mode, 0 | 1 | 4) {
            return self.fail(ENUM);
        }
        let need = self.program.as_ref().and_then(|p| {
            let p = p.data.borrow();
            let l = p.linked.as_ref()?;
            let one = if p.capture.1 { 1 } else { l.taken.len() };
            Some(if l.taken.is_empty() { 0 } else { one })
        });
        let f = self.feedback.clone();
        let mut f = f.data.borrow_mut();
        let ready = |n: usize| n > 0 && f.buffers.iter().take(n).all(Option::is_some);
        if f.on || !need.is_some_and(ready) {
            return self.fail(OPERATION);
        }
        (f.on, f.paused, f.mode, f.count) = (true, false, mode, 0);
        f.program = self.program.clone();
        Ret::Undefined
    }

    pub(super) fn end_feedback(&mut self, m: M) -> Ret {
        let f = self.feedback.clone();
        let mut f = f.data.borrow_mut();
        let same = match (&f.program, &self.program) {
            (Some(a), Some(b)) => Rc::ptr_eq(a, b),
            _ => false,
        };
        let ok = match m {
            M::endTransformFeedback => f.on,
            M::pauseTransformFeedback => f.on && !f.paused,
            _ => f.on && f.paused && same,
        };
        if !ok {
            return self.fail(OPERATION);
        }
        match m {
            M::endTransformFeedback => (f.on, f.paused, f.program) = (false, false, None),
            _ => f.paused = m == M::pauseTransformFeedback,
        }
        Ret::Undefined
    }

    /// Write the vertices of a drawing. `Err(true)`: there is no room (or
    /// it isn't one to capture), `Err(false)`: the time is over.
    pub(super) fn capture(
        &self,
        d: &Drawing,
        mode: u32,
        joined: bool,
        next: &mut dyn FnMut() -> Option<([u32; 3], u32)>,
        vertices: usize,
    ) -> Result<(), bool> {
        let mut f = self.feedback.data.borrow_mut();
        if mode != f.mode {
            return Err(true);
        }
        let taken = &d.program.taken;
        let sizes: Vec<usize> = taken.iter().map(|t| t.size * 4).collect();
        let whole: usize = sizes.iter().sum();
        // for each: which buffer, where in a vertex, and how far it is to
        // the next
        let mut at = 0;
        let places: Vec<(usize, usize, usize)> = sizes
            .iter()
            .enumerate()
            .map(|(i, n)| {
                at += n;
                if joined {
                    (0, at - n, whole)
                } else {
                    (i, 0, *n)
                }
            })
            .collect();
        for ((b, _, step), _) in places.iter().zip(&sizes) {
            let Some((b, from, n)) = &f.buffers[*b] else {
                return Err(true);
            };
            let room = b.data.borrow().data.len().saturating_sub(*from).min(*n);
            if (f.count + vertices).saturating_mul(*step) > room {
                return Err(true);
            }
        }
        let first = f.count;
        let mut count = first;
        let buffers = f.buffers.clone();
        let ok = capture(d, next, &mut |vertex: &[f32]| {
            let mut from = 0;
            for ((b, at, step), n) in places.iter().zip(&sizes) {
                let Some((b, base, _)) = &buffers[*b] else {
                    continue;
                };
                let to = base + count * step + at;
                let part = &vertex[from..from + n / 4];
                from += n / 4;
                if let Some(to) = b.data.borrow_mut().data.get_mut(to..to + n) {
                    for (to, v) in to.chunks_exact_mut(4).zip(part) {
                        to.copy_from_slice(&v.to_le_bytes());
                    }
                }
            }
            count += 1;
        });
        f.count = count;
        if let Some(q) = &self.written {
            let each = [1, 2, 1, 1, 3][mode as usize % 5];
            q.data.borrow_mut().count += ((count - first) / each) as u64;
        }
        ok.ok_or(false)
    }
}
