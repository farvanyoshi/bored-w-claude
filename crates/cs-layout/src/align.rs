//! What flexbox and grid share of CSS Box Alignment 3. Positions are from
//! the side where the lines, tracks or items start: `rev` says that this is
//! where the writing direction ends (`row-reverse`, `wrap-reverse`).

use cs_css::style::{Align, Justify};

use crate::boxes::{BoxKind, LBox};
use crate::fragment::Control;

/// Where the first of `n` lines, tracks or items starts when `free` space is
/// left over, and the extra space between them. `right`: they start on the
/// right.
pub(crate) fn space_content(j: Justify, free: f32, n: usize, rev: bool, right: bool) -> (f32, f32) {
    let edge = |far: bool| if far { free } else { 0.0 };
    let room = free > 0.0 && n > 0;
    let n = n as f32;
    let j = match j {
        Justify::SafeCenter | Justify::SafeEnd | Justify::SafeFlexEnd if free < 0.0 => {
            Justify::Start
        }
        Justify::SafeCenter => Justify::Center,
        Justify::SafeEnd => Justify::End,
        Justify::SafeFlexEnd => Justify::FlexEnd,
        j => j,
    };
    let start = match j {
        Justify::SpaceBetween if room && n > 1.0 => return (0.0, free / (n - 1.0)),
        Justify::SpaceAround if room => return (free / n / 2.0, free / n),
        Justify::SpaceEvenly if room => return (free / (n + 1.0), free / (n + 1.0)),
        // what doesn't fit must not start out of reach
        Justify::Start | Justify::SpaceAround | Justify::SpaceEvenly => edge(rev),
        Justify::End => edge(!rev),
        Justify::Left => edge(right),
        Justify::Right => edge(!right),
        Justify::FlexEnd => free,
        Justify::Center => free / 2.0,
        _ => 0.0,
    };
    (start, 0.0)
}

/// Where a box of `size` starts in `room`, with its margins on the side where
/// it starts and the other one (`None`: auto).
pub(crate) fn align_box(
    al: Align,
    room: f32,
    size: f32,
    margins: (Option<f32>, Option<f32>),
    rev: bool,
) -> f32 {
    let (start, end) = match margins {
        (None, None) => return ((room - size) / 2.0).max(0.0),
        (None, Some(me)) => return room - size - me,
        (Some(ms), None) => return ms,
        (Some(ms), Some(me)) => (ms, room - size - me),
    };
    let al = match al {
        a if end < start && is_safe(a) => Align::Start,
        Align::SafeCenter => Align::Center,
        Align::SafeEnd => Align::End,
        Align::SafeFlexEnd => Align::FlexEnd,
        a => a,
    };
    match al {
        Align::Center => (start + end) / 2.0,
        Align::FlexEnd => end,
        // (a last baseline that nothing shares is at the end)
        Align::Start if rev => end,
        Align::End | Align::LastBaseline if !rev => end,
        _ => start,
    }
}

/// `align` without the values that name a side in another way. `own`: the
/// box runs the other way than its container, which starts on the right if
/// `right`.
pub(crate) fn side(align: Align, own: bool, right: bool) -> Align {
    let pick = |end: bool| if end { Align::End } else { Align::Start };
    match align {
        Align::SelfStart => pick(own),
        Align::SelfEnd => pick(!own),
        Align::Left => pick(right),
        Align::Right => pick(!right),
        a => a,
    }
}

/// The baselines of a container: the one that items in its first or last
/// line or row are aligned to, else that of the first or last item in there
/// with one, else the bottom of the first or last item (CSS Grid 2, section
/// 11.6; CSS Flexbox 1, section 8.5).
#[derive(Default)]
pub(crate) struct Baselines {
    first: Option<(u8, (usize, usize), f32)>,
    last: Option<(u8, (usize, usize), f32)>,
}

impl Baselines {
    /// Note an item, `h` tall at `y`, with its first and last baseline.
    /// `order`: its line from the top and its place in it from the start;
    /// `ends`: whether that is the first line, and the last (neither for a
    /// column, where only the first and last item count); `one`: it is in
    /// no other line.
    pub(crate) fn item(
        &mut self,
        order: (usize, usize),
        al: Align,
        (y, h): (f32, f32),
        (first, last): (Option<f32>, Option<f32>),
        (ends, one): ((bool, bool), bool),
    ) {
        let rank = |there: bool, shared: Align, own: bool| match al {
            _ if !there => 0,
            al if al == shared => 3,
            Align::Baseline | Align::LastBaseline if one => 2,
            _ => own.into(),
        };
        let of = |r: u8, own: Option<f32>, other: Option<f32>| {
            y + if r == 2 { other } else { own }.unwrap_or(h)
        };
        let r = rank(ends.0, Align::Baseline, first.is_some());
        if self.first.is_none_or(|(s, o, _)| (r, o) > (s, order)) {
            self.first = Some((r, order, of(r, first, last)));
        }
        let r = rank(ends.1, Align::LastBaseline, last.is_some());
        if self.last.is_none_or(|(s, o, _)| (r, order) > (s, o)) {
            self.last = Some((r, order, of(r, last, first)));
        }
    }

    pub(crate) fn of_container(self) -> (Option<f32>, Option<f32>) {
        (self.first.map(|v| v.2), self.last.map(|v| v.2))
    }
}

/// Checkboxes and radio buttons have a size of their own.
pub(crate) fn never_stretches(b: &LBox) -> bool {
    matches!(
        b.kind,
        BoxKind::Control(Control::Checkbox(_) | Control::Radio(_))
    )
}

/// Does a box aligned like this start at the start when it doesn't fit?
pub(crate) fn is_safe(al: Align) -> bool {
    matches!(al, Align::SafeCenter | Align::SafeEnd | Align::SafeFlexEnd)
}
