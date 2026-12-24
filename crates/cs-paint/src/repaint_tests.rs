use std::sync::Arc;

use cs_api::Frame;

use crate::tests::laid_out;
use crate::{paint, repaint, Raster};

const SIZE: (u32, u32) = (420, 300);

/// What a box can have.
const STYLES: &[&str] = &[
    "background:#fa0",
    "background:rgba(0,80,200,.5);border-radius:9px",
    "background:linear-gradient(30deg,red,blue);border-radius:50%/20%",
    "background:repeating-radial-gradient(circle at 20% 30%,#fff 0 5px,#08f 5px 9px)",
    "background:conic-gradient(from 40deg,red,lime,red)",
    "border:5px ridge #28c",
    "border:3px dotted red;border-top:7px solid blue",
    "border:2px dashed #333;border-radius:12px",
    "border:4px solid green;border-left-color:red;border-radius:14px 3px",
    "box-shadow:3px 4px 9px 2px #000",
    "box-shadow:inset 0 0 12px red,-20px 0 0 -4px blue;border-radius:8px",
    "text-shadow:2px 3px 4px red,9px 0 blue",
    "outline:3px solid lime;outline-offset:4px",
    "transform:rotate(11deg)",
    "transform:translate(30px,-12px)",
    "transform:scale(1.4,.7)",
    "opacity:.4",
    "opacity:.7;transform:skewX(20deg)",
    "filter:blur(3px)",
    "filter:drop-shadow(5px 5px 2px red)",
    "backdrop-filter:invert(1);height:40px",
    "mix-blend-mode:difference;background:#8cf",
    "clip-path:circle(40%)",
    "clip-path:polygon(0 0,100% 30%,60% 100%)",
    "mask-image:linear-gradient(black,transparent)",
    "overflow:hidden;height:22px;border-radius:9px",
    "overflow:auto;height:20px;width:120px",
    "position:absolute;right:9px;bottom:20px;width:90px;background:#dfd",
    "position:relative;left:-14px;z-index:-1;background:#ddd",
    "position:fixed;left:250px;top:200px;background:#fdd",
    "margin-top:-9px",
    "font:italic bold 31px serif",
    "text-decoration:underline wavy red",
    "color:rgba(200,0,90,.6)",
    "display:none",
    "",
];

const INSIDE: &[&str] = &[
    "Some text that wraps when the box is narrow enough for that",
    "<img width=50 height=30>",
    "<img width=20 height=20 style='object-fit:none;border-radius:6px'> i",
    "<svg width=60 height=40><circle cx=20 cy=20 r=15 fill=red stroke=blue /></svg>",
    "<svg width=40 height=30 overflow=visible><path d='M5 5h90v9z' fill='#0808'/></svg>",
    "<svg width=50 height=30><linearGradient id=g><stop stop-color=red /><stop offset=1 \
     stop-color=blue /></linearGradient><g opacity=.5><rect width=30 height=20 \
     fill='url(#g)'/><rect x=9 y=9 width=30 height=20 /></g></svg>",
    "<input value=abc> <input type=checkbox checked> <progress value=.4></progress>",
    "<ul><li>one<li>two</ul>",
    "<table border=1><tr><td>a<td>b</table>",
    "\u{5d0}\u{5d1} caf\u{e9} fi e\u{301}\u{301}\u{301}",
];

/// Painting only what changed gives the same frame as painting everything.
#[test]
fn repainting_gives_the_whole_picture() {
    let mut seed = 5u32;
    let mut rnd = |n: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        seed as usize % n
    };
    let px = |i: u32| [(i * 40) as u8, 90, (i * 7) as u8, 255 - (i % 3) as u8 * 100];
    let image = || {
        Arc::new(Raster {
            width: 8,
            height: 5,
            rgba: (0..40).flat_map(px).collect(),
            svg: None,
            id: Default::default(),
        })
    };
    let (mut parts, mut all) = (0, 0);
    for round in 0..40 {
        let mut boxes = [(0, 0, 0); 7].map(|_| (rnd(STYLES.len()), rnd(STYLES.len()), rnd(99)));
        let scale = [1.0, 1.0, 1.5][rnd(3)];
        let img = image();
        let mut frame = Frame::new(SIZE.0, SIZE.1);
        let mut last = None;
        for step in 0..6 {
            let mut html = String::from("<!doctype html><style>div{margin:6px;width:60%}</style>");
            for (i, (a, b, c)) in boxes.iter().enumerate() {
                let (a, b, c) = (STYLES[*a], STYLES[*b], INSIDE[*c % INSIDE.len()]);
                html += &format!("<div style=\"{a};{b}\">{c}");
                html += ["", "</div>"][i % 2];
            }
            let img = Some(img.clone());
            laid_out(&html, SIZE, img, scale, 0.0, &[], &mut |l, o| {
                let changed = repaint(l, &mut frame, o, &mut last);
                let area: i32 = changed.iter().map(|r| r.w * r.h).sum();
                if step > 0 {
                    all += 1;
                    parts += (area < (SIZE.0 * SIZE.1) as i32 / 2) as i32;
                }
                let mut want = Frame::new(SIZE.0, SIZE.1);
                paint(l, &mut want, o);
                // the sums that shapes are filled by are rounded
                let wrong = |i: &usize| frame.pixels[*i].abs_diff(want.pixels[*i]) > 2;
                if let Some(i) = (0..want.pixels.len()).find(wrong) {
                    let (x, y) = (i / 4 % SIZE.0 as usize, i / 4 / SIZE.0 as usize);
                    let (a, b) = (frame.pixels[i], want.pixels[i]);
                    panic!("{round}.{step} at {x},{y}: {a} for {b}, repainted {changed:?}\n{html}");
                }
            });
            let b = &mut boxes[rnd(7)];
            match rnd(3) {
                0 => b.0 = rnd(STYLES.len()),
                1 => b.1 = rnd(STYLES.len()),
                _ => b.2 = rnd(99),
            }
        }
    }
    assert!(parts * 4 > all, "{parts} of {all}");
}
