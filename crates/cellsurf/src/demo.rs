//! `cellsurf --demo`: exercises the terminal layer without any web engine.
//! Draws a gradient with a grid and a box that follows the mouse with
//! whichever graphics protocol was picked (Kitty, Sixel, iTerm2 or
//! half-blocks); the title shows the protocol and cell size, the status line
//! the last input event.

use std::time::{Duration, Instant};

use cs_api::{Frame, Key, Rect};
use cs_term::input::Event;
use cs_term::mouse::TermMouseKind;
use cs_term::render::Renderer;
use cs_term::text::{self, Style};

use crate::session::{Session, SessionEvent};

fn background(w: u32, h: u32) -> Frame {
    let mut f = Frame::new(w, h);
    for y in 0..h {
        for x in 0..w {
            let r = (x * 255 / w.max(1)) as u8;
            let g = (y * 255 / h.max(1)) as u8;
            let b = 160u8;
            let grid = x % 64 == 0 || y % 64 == 0;
            f.put(
                x,
                y,
                if grid {
                    [255, 255, 255, 255]
                } else {
                    [r, g, b, 255]
                },
            );
        }
    }
    f
}

pub fn run(mut s: Session) -> std::io::Result<()> {
    let mut vp = s.viewport(1, 1);
    let mut renderer = Renderer::new(vp.clone());
    s.set_graphics_teardown(&renderer.teardown_bytes());
    let (w, h) = vp.viewport_px();
    let mut bg = background(w, h);
    let mut frame = bg.clone();
    let mut mouse = (w as f32 / 2.0, h as f32 / 2.0);
    let mut color = 0usize;
    let colors = [
        [255, 64, 64, 255],
        [64, 200, 64, 255],
        [255, 220, 0, 255],
        [30, 30, 30, 255],
    ];
    let mut last_event = String::from("move the mouse, click, scroll; q quits");
    let mut damage = vec![frame.bounds()];
    let mut box_rect = Rect::default();
    let mut dirty_text = true;
    let mut last_stats = String::new();
    let frame_interval = Duration::from_millis(33);
    let mut last_frame = Instant::now() - frame_interval;
    'outer: loop {
        // draw
        if (!damage.is_empty() || dirty_text) && last_frame.elapsed() >= frame_interval {
            let new_box = Rect::new(mouse.0 as i32 - 40, mouse.1 as i32 - 30, 80, 60);
            if new_box != box_rect {
                frame.blit(&bg.crop(box_rect), box_rect.x.max(0), box_rect.y.max(0));
                damage.push(box_rect);
                frame.fill_rect(new_box, colors[color]);
                frame.fill_rect(
                    new_box.intersect(&Rect::new(new_box.x + 8, new_box.y + 8, 64, 44)),
                    [255, 255, 255, 255],
                );
                damage.push(new_box);
                box_rect = new_box;
            }
            let mut out = Vec::new();
            out.extend_from_slice(b"\x1b[?2026h");
            if !damage.is_empty() {
                let st = renderer.render(&frame, &damage, &mut out);
                if st.tiles_encoded > 0 {
                    last_stats = format!(
                        "{} tiles, {} KiB, {:.1} ms",
                        st.tiles_encoded,
                        st.bytes / 1024,
                        st.micros as f64 / 1000.0
                    );
                }
                damage.clear();
            }
            if dirty_text {
                let title = format!(
                    " cellsurf demo — {} — cell {}x{} px — {}x{} cells — mouse: {}",
                    s.protocol.name(),
                    s.cell_w,
                    s.cell_h,
                    s.cols,
                    s.rows,
                    if s.pixel_mouse {
                        "SGR-Pixels"
                    } else {
                        "SGR cells"
                    }
                );
                text::write_field(
                    &mut out,
                    0,
                    0,
                    s.cols,
                    &title,
                    Style::new([255, 255, 255], [40, 60, 120]).bold(),
                );
                let status = format!(" {last_event}  |  {last_stats}");
                text::write_field(
                    &mut out,
                    s.rows - 1,
                    0,
                    s.cols,
                    &status,
                    Style::new([0, 0, 0], [220, 220, 220]),
                );
                dirty_text = false;
            }
            out.extend_from_slice(b"\x1b[?2026l");
            s.write(&out);
            last_frame = Instant::now();
        }
        let timeout = if damage.is_empty() && !dirty_text {
            None
        } else {
            Some(frame_interval.saturating_sub(last_frame.elapsed()))
        };
        for ev in s.poll(timeout) {
            match ev {
                SessionEvent::Terminate => break 'outer,
                SessionEvent::Resized => {
                    s.write(&renderer.teardown_bytes());
                    vp = s.viewport(1, 1);
                    renderer = Renderer::new(vp.clone());
                    s.set_graphics_teardown(&renderer.teardown_bytes());
                    let (w, h) = vp.viewport_px();
                    bg = background(w, h);
                    frame = bg.clone();
                    box_rect = Rect::default();
                    damage.push(frame.bounds());
                    s.write(b"\x1b[2J");
                    dirty_text = true;
                }
                SessionEvent::Wake => {}
                SessionEvent::Input(Event::Key(k)) => {
                    if k.is_char('q')
                        || k.key == Key::Escape
                        || (k.mods.ctrl && k.key == Key::Char('c'))
                    {
                        break 'outer;
                    }
                    last_event = format!("key {:?}", k);
                    dirty_text = true;
                }
                SessionEvent::Input(Event::Mouse(m)) => {
                    let (col, row, vx, vy) = s.mouse_position(&m, &vp);
                    mouse = (vx, vy);
                    match m.kind {
                        TermMouseKind::Press(_) => color = (color + 1) % colors.len(),
                        TermMouseKind::Wheel { dy, .. } => {
                            color = (color as i32 + dy).rem_euclid(colors.len() as i32) as usize
                        }
                        _ => {}
                    }
                    last_event = format!("mouse {:?} cell {col},{row} px {vx:.0},{vy:.0}", m.kind);
                    damage.push(Rect::new(0, 0, 0, 0));
                    box_rect = if matches!(
                        m.kind,
                        TermMouseKind::Press(_) | TermMouseKind::Wheel { .. }
                    ) {
                        // force recolor
                        frame.blit(&bg.crop(box_rect), box_rect.x.max(0), box_rect.y.max(0));
                        damage.push(box_rect);
                        Rect::default()
                    } else {
                        box_rect
                    };
                    dirty_text = true;
                }
                SessionEvent::Input(Event::Paste(p)) => {
                    last_event = format!("paste {} bytes", p.len());
                    dirty_text = true;
                }
                SessionEvent::Input(_) => {}
            }
        }
    }
    s.finish();
    Ok(())
}
