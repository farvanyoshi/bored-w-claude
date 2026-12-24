//! Text mode in Chromium (see [`cs_api::text`]): `textmode.js` runs in the
//! page's isolated world (see [`crate::cdp`]) and reports its text by logging
//! `TOKEN|text|0|1|run;run;...` with its own `console.debug`; the token is
//! random, and the page never sees it.

use cs_api::{Rect, TextCells, TextRun};
use cs_font::arabic::visual_line;

use crate::bridge::{js_string, percent_decode};

/// The most runs taken from a page.
const MAX_RUNS: usize = 10_000;

/// JavaScript that turns text mode on, changes its grid, or turns it off.
pub fn snippet(token: &str, cells: Option<TextCells>) -> String {
    let (w, h) = cells.map_or((0, 0), |c| (c.width, c.height));
    let script = include_str!("textmode.js");
    format!("{}({},{w},{h});", script.trim_end(), js_string(token))
}

/// The runs in a bridge message (without its token), if it carries text.
pub fn parse(msg: &str) -> Option<Vec<TextRun>> {
    let list = msg.strip_prefix("|text|0|1|")?;
    let runs = list.split(';').filter_map(run);
    Some(runs.take(MAX_RUNS).collect())
}

fn run(item: &str) -> Option<TextRun> {
    let mut f = item.split(',');
    let mut num = || f.next()?.parse::<f32>().ok().filter(|v| v.is_finite());
    let (x, y, width) = (num()?, num()?, num()?);
    let (left, top, right, bottom) = (num()?, num()?, num()?, num()?);
    let color = [num()? as u8, num()? as u8, num()? as u8, num()? as u8];
    let flags = num()? as u8;
    let (l, t) = (left.floor() as i32, top.floor() as i32);
    Some(TextRun {
        x,
        y,
        width,
        // one word, or words that go from left to right
        text: visual_line(&percent_decode(f.next()?), false).into_owned(),
        clip: Rect::new(
            l,
            t,
            (right.ceil() as i32).saturating_sub(l),
            (bottom.ceil() as i32).saturating_sub(t),
        ),
        color,
        bold: flags & 1 != 0,
        italic: flags & 2 != 0,
        underline: flags & 4 != 0,
        strike: flags & 8 != 0,
        reverse: flags & 16 != 0,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_runs() {
        let r =
            parse("|text|0|1|10.5,20,80,0,0,800,600,1,2,3,255,5,a%20%E6%97%A5%2C;bad;1,2").unwrap();
        assert_eq!(r.len(), 1);
        assert_eq!((r[0].x, r[0].y, r[0].width), (10.5, 20.0, 80.0));
        assert_eq!(r[0].text, "a 日,");
        assert_eq!(r[0].clip, Rect::new(0, 0, 800, 600));
        assert_eq!(r[0].color, [1, 2, 3, 255]);
        assert!(r[0].bold && r[0].underline && !r[0].italic && !r[0].reverse);
        let r = parse("|text|0|1|0,0,80,0,0,800,600,1,2,3,255,0,(%D7%90%D7%91)").unwrap();
        assert_eq!(r[0].text, "(בא)", "in the order it shows in");
        assert_eq!(parse("|text|0|1|"), Some(vec![]));
        assert_eq!(parse("|eval|7|1|42"), None);
    }

    #[test]
    fn the_snippet_is_a_call() {
        let s = snippet("tok\"en", None);
        assert!(s.ends_with("})(\"tok\\\"en\",0,0);"), "{s}");
    }
}
