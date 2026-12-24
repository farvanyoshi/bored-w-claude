//! `box-shadow`, `text-shadow` and `outline`.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;

use super::{col, Painter, St};
use cs_api::Rect as IRect;
use cs_css::style::{BorderStyle as CssBorder, BoxShadow};
use cs_font::{FontSpec, ShapedRun};
use cs_gfx::shadow::{blur_mask, shape_mask};
use cs_gfx::trace::Key;
use cs_gfx::{BorderStyle, Color, RectF};
use cs_layout::Fragment;

/// Horizontal and vertical corner radii (see `Painter::radii`).
pub(crate) type Radii = ([f32; 4], [f32; 4]);

/// The radii of the box `r`, which is the box with `radii` grown by `d` on
/// every side (shrunk if negative). Square corners stay square, and the
/// curves are scaled down together to fit `r`.
fn spread_radii((rx, ry): Radii, d: f32, r: RectF) -> Radii {
    let grown = |v: f32| if v > 0.0 { (v + d).max(0.0) } else { 0.0 };
    let (rx, ry) = (rx.map(grown), ry.map(grown));
    let fit = |len: f32, sum: f32| if sum > len { len.max(0.0) / sum } else { 1.0 };
    let k = fit(r.w, rx[0] + rx[1])
        .min(fit(r.w, rx[3] + rx[2]))
        .min(fit(r.h, ry[0] + ry[3]))
        .min(fit(r.h, ry[1] + ry[2]));
    (rx.map(|v| v * k), ry.map(|v| v * k))
}

/// An outline waiting for the end of its stacking context.
pub(crate) struct Outline {
    pub border_box: RectF,
    /// The border box's corner radii, horizontal and vertical.
    pub radii: ([f32; 4], [f32; 4]),
    pub width: f32,
    pub offset: f32,
    pub style: BorderStyle,
    pub color: Color,
}

const WHITE: Color = Color::rgba(255, 255, 255, 255);
const BLACK: Color = Color::rgba(0, 0, 0, 255);
/// The largest blur deviation (device px): keeps masks small.
const MAX_SIGMA: f32 = 100.0;

/// `r` grown by `d` on every side (device pixels).
fn grow(r: IRect, d: i32) -> IRect {
    IRect::new(r.x - d, r.y - d, r.w + 2 * d, r.h + 2 * d)
}

fn shifted(r: RectF, dx: i32, dy: i32) -> RectF {
    RectF::new(r.x - dx as f32, r.y - dy as f32, r.w, r.h)
}

/// An outer shadow, in the coordinates of its mask.
#[derive(Clone, PartialEq)]
struct Shape {
    w: usize,
    h: usize,
    shadow: RectF,
    shadow_radii: Radii,
    hole: RectF,
    hole_radii: Radii,
    sigma: f32,
}

/// How much [`Shape::mask`] keeps.
const KEPT_MASKS: usize = 64;
const KEPT_BYTES: usize = 4 << 20;

impl Shape {
    /// The coverage of the shadow. The boxes of a page often look alike, and
    /// it is painted again and again, so the last few masks are kept.
    fn mask(&self) -> Rc<[u8]> {
        thread_local!(static KEPT: RefCell<VecDeque<(Shape, Rc<[u8]>)>> = RefCell::default());
        KEPT.with(|kept| {
            let mut kept = kept.borrow_mut();
            if let Some((_, m)) = kept.iter().find(|(s, _)| s == self) {
                return m.clone();
            }
            let m: Rc<[u8]> = self.draw().into();
            kept.push_back((self.clone(), m.clone()));
            while kept.len() > KEPT_MASKS
                || kept.iter().map(|(_, m)| m.len()).sum::<usize>() > KEPT_BYTES
            {
                kept.pop_front();
            }
            m
        })
    }

    fn draw(&self) -> Vec<u8> {
        let (w, h) = (self.w, self.h);
        let mut m = shape_mask(w, h, |cv| {
            cv.fill_rounded_rect_xy(self.shadow, self.shadow_radii.0, self.shadow_radii.1, WHITE)
        });
        blur_mask(&mut m, w, h, self.sigma);
        // the box itself is cut out
        let hole = shape_mask(w, h, |cv| {
            cv.fill_rounded_rect_xy(self.hole, self.hole_radii.0, self.hole_radii.1, WHITE)
        });
        for (v, k) in m.iter_mut().zip(&hole) {
            *v = (*v as u32 * (255 - *k as u32) / 255) as u8;
        }
        m
    }
}

impl Painter<'_, '_> {
    /// The mask area for painting `area` (device px) under a blur of
    /// deviation `sigma`: the part on screen, grown by the blur's reach.
    fn mask_area(&self, area: IRect, sigma: f32) -> Option<IRect> {
        let seen = area.intersects(&self.canvas.clip());
        let vis = area.intersect(&self.canvas.whole_clip());
        seen.then(|| grow(vis, (sigma * 3.0).ceil() as i32))
    }

    /// Outer shadows of the box `r` (device px, with corner `radii`),
    /// painted below its background, outside its border box.
    pub(crate) fn outer_shadows(&mut self, f: &Fragment, r: RectF, radii: Radii, st: St) {
        let s = self.o.scale;
        for sh in f.style.box_shadow.iter().rev().filter(|b| !b.inset) {
            let c = col(f.style.resolve(sh.color), st.alpha);
            let sp = sh.spread * s;
            let sr = RectF::new(
                r.x + sh.x * s - sp,
                r.y + sh.y * s - sp,
                r.w + 2.0 * sp,
                r.h + 2.0 * sp,
            );
            if c.a == 0 || sr.w <= 0.0 || sr.h <= 0.0 {
                continue;
            }
            let sigma = (sh.blur * s / 2.0).min(MAX_SIGMA);
            let (srx, sry) = spread_radii(radii, sp, sr);
            let around = grow(sr.round_out(), (sigma * 3.0).ceil() as i32);
            let Some(a) = self.mask_area(around, sigma) else {
                continue;
            };
            let (w, h) = (a.w as usize, a.h as usize);
            let shape = Shape {
                w,
                h,
                shadow: shifted(sr, a.x, a.y),
                shadow_radii: (srx, sry),
                hole: shifted(r, a.x, a.y),
                hole_radii: radii,
                sigma,
            };
            let traced = self.canvas.note(a, |k| {
                k.rect(&shape.shadow).f(&srx).f(&sry).color(c);
                k.rect(&shape.hole).f(&radii.0).f(&radii.1).f(&[sigma]);
            });
            if !traced {
                self.canvas.fill_mask(a.x, a.y, w, h, &shape.mask(), c);
            }
        }
    }

    /// Inset shadows, painted inside the padding box `p` (device px) over
    /// the background and under the content and border.
    pub(crate) fn inset_shadows(&mut self, f: &Fragment, p: RectF, radii: Radii, st: St) {
        let s = self.o.scale;
        let list: Vec<&BoxShadow> = f
            .style
            .box_shadow
            .iter()
            .rev()
            .filter(|b| b.inset)
            .collect();
        for sh in list {
            let c = col(f.style.resolve(sh.color), st.alpha);
            if c.a == 0 || p.is_empty() {
                continue;
            }
            let sp = sh.spread * s;
            let hole = RectF::new(
                p.x + sh.x * s + sp,
                p.y + sh.y * s + sp,
                p.w - 2.0 * sp,
                p.h - 2.0 * sp,
            );
            let (hrx, hry) = spread_radii(radii, -sp, hole);
            let sigma = (sh.blur * s / 2.0).min(MAX_SIGMA);
            let Some(a) = self.mask_area(p.round_out(), sigma) else {
                continue;
            };
            let key = |k: &mut Key| {
                k.rect(&hole).f(&hrx).f(&hry).color(c);
                k.rect(&p).f(&radii.0).f(&radii.1).f(&[sigma]);
            };
            if self.canvas.note(p.round_out(), key) {
                continue;
            }
            let (w, h) = (a.w as usize, a.h as usize);
            let mut m = shape_mask(w, h, |cv| {
                cv.fill_rect(RectF::new(0.0, 0.0, w as f32, h as f32), WHITE);
                if hole.w > 0.0 && hole.h > 0.0 {
                    cv.fill_rounded_rect_xy(shifted(hole, a.x, a.y), hrx, hry, BLACK);
                }
            });
            if m.is_empty() {
                continue;
            }
            blur_mask(&mut m, w, h, sigma);
            // only inside the padding box
            let inside = shape_mask(w, h, |cv| {
                cv.fill_rounded_rect_xy(shifted(p, a.x, a.y), radii.0, radii.1, WHITE)
            });
            for (v, k) in m.iter_mut().zip(&inside) {
                *v = (*v as u32 * *k as u32 / 255) as u8;
            }
            self.canvas.fill_mask(a.x, a.y, w, h, &m, c);
        }
    }

    /// Text shadows of a run at (`x`, `by`) device px.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn text_shadows(
        &mut self,
        f: &Fragment,
        run: &ShapedRun,
        font: &FontSpec,
        r: RectF,
        x: f32,
        by: f32,
        st: St,
    ) {
        let s = self.o.scale;
        for sh in f.style.text_shadow.iter().rev() {
            let c = col(f.style.resolve(sh.color), st.alpha);
            if c.a == 0 {
                continue;
            }
            let (dx, dy) = (sh.x * s, sh.y * s);
            let sigma = (sh.blur * s / 2.0).min(MAX_SIGMA);
            if sigma < 0.3 {
                self.canvas
                    .draw_run_scaled(self.o.fonts, run, font, x + dx, by + dy, s, c, true);
                continue;
            }
            let reach = font.size * s;
            let area = RectF::new(
                r.x + dx - reach,
                r.y + dy - reach,
                r.w + 2.0 * reach,
                r.h + 2.0 * reach,
            );
            let Some(a) = self.mask_area(area.round_out(), sigma) else {
                continue;
            };
            let (w, h) = (a.w as usize, a.h as usize);
            let mut m = shape_mask(w, h, |cv| {
                cv.draw_run_scaled(
                    self.o.fonts,
                    run,
                    font,
                    x + dx - a.x as f32,
                    by + dy - a.y as f32,
                    s,
                    WHITE,
                    true,
                )
            });
            if m.is_empty() {
                continue;
            }
            blur_mask(&mut m, w, h, sigma);
            self.canvas.fill_mask(a.x, a.y, w, h, &m, c);
        }
    }

    /// Remember `f`'s outline (it paints above the content).
    pub(crate) fn queue_outline(
        &mut self,
        f: &Fragment,
        border_box: RectF,
        radii: ([f32; 4], [f32; 4]),
        st: St,
    ) {
        let s = &f.style;
        if !s.outline_style.visible() || s.outline_width <= 0.0 {
            return;
        }
        let sc = self.o.scale;
        let style = match s.outline_style {
            CssBorder::Dashed => BorderStyle::Dashed,
            CssBorder::Dotted => BorderStyle::Dotted,
            CssBorder::Double => BorderStyle::Double,
            _ => BorderStyle::Solid,
        };
        self.outlines.push(Outline {
            border_box,
            radii,
            width: (s.outline_width * sc).round().max(1.0),
            offset: s.outline_offset * sc,
            style,
            color: col(s.resolve(s.outline_color), st.alpha),
        });
    }

    /// Draw the outlines queued since `from`.
    pub(crate) fn flush_outlines(&mut self, from: usize) {
        let list: Vec<Outline> = self.outlines.drain(from..).collect();
        for o in list {
            let d = o.offset + o.width;
            let r = RectF::new(
                o.border_box.x - d,
                o.border_box.y - d,
                o.border_box.w + 2.0 * d,
                o.border_box.h + 2.0 * d,
            );
            if r.w >= 2.0 * o.width && r.h >= 2.0 * o.width {
                let (w, c, s) = ([o.width; 4], [o.color; 4], [o.style; 4]);
                // a rounded corner grows with the outline, a square one
                // stays square
                let grow = |v: f32| if v > 0.5 { (v + d).max(0.0) } else { 0.0 };
                let (rx, ry) = (o.radii.0.map(grow), o.radii.1.map(grow));
                if rx.iter().zip(&ry).any(|(x, y)| *x > 0.5 && *y > 0.5) {
                    self.canvas.draw_rounded_border(r, rx, ry, w, c, s);
                } else {
                    self.canvas.draw_border(r, w, c, s);
                }
            }
        }
    }
}
