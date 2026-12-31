//! Only what changed is painted, and the frame is as if all of it were.

use super::*;

const PAGE: &str = r#"<!doctype html><style>body{margin:0}.c{display:inline-block;width:120px;
height:60px;margin:8px;border-radius:9px;box-shadow:0 2px 6px #888;overflow:auto}
.on{background:#fc8;filter:blur(1px)}</style><body>
<b id=n>0</b><div id=l></div><canvas id=v width=90 height=40></canvas>
<iframe id=f srcdoc="<b id=k>in</b>" width=200 height=70></iframe><input id=i value=x>
<p style="position:fixed;right:0;bottom:0;background:#8f8">fixed<p style="height:900px">
<script>l.innerHTML = '<div class=c>text<p>more<p>and more</div>'.repeat(12);</script>"#;

#[test]
fn a_change_paints_only_its_part() {
    let mut h = H::open(&[("index.html", PAGE)]);
    h.run_for(Duration::from_millis(100));
    // the script and how much of the frame it may change, in percent
    for (script, most) in [
        ("n.textContent = 7", 1),
        ("n.textContent = 7", 0),
        ("l.children[3].className = 'c on'", 9),
        ("l.children[3].style.background = 'red'", 9),
        ("l.children[5].scrollTop = 20", 5),
        ("v.getContext('2d').fillRect(5, 5, 30, 20)", 4),
        ("v.getContext('2d').fillRect(9, 9, 30, 20)", 4),
        ("i.focus()", 5),
        ("i.value = 'other'", 5),
        ("f.srcdoc = 'changed'", 5),
        ("n.style.fontSize = '30px'", 100),
        ("scrollTo(0, 100)", 100),
        ("n.style.position = 'relative'", 0),
        ("l.children[11].remove()", 40),
        ("document.body.style.background = '#eef'", 100),
    ] {
        h.tab.take_damage();
        h.js(&format!("{script}; 0"));
        h.run_for(Duration::from_millis(60));
        let damage = h.tab.take_damage();
        let area: i32 = damage.iter().map(|r| r.w * r.h).sum();
        assert!(area * 100 <= most * 800 * 600, "{script}: {damage:?}");
        let shown = h.tab.frame().clone();
        {
            let mut c = h.core.borrow_mut();
            c.painted = None;
            c.mark_paint();
        }
        h.engine.pump();
        assert!(!h.tab.take_damage().is_empty(), "{script}: not repainted");
        let whole = h.tab.frame();
        let wrong = |i: &usize| shown.pixels[*i] != whole.pixels[*i];
        let at = (0..shown.pixels.len()).find(wrong).map(|i| i / 4);
        assert_eq!(at.map(|i| (i % 800, i / 800)), None, "{script}: {damage:?}");
    }
}
