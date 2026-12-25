//! WebVTT: files of subtitles, as the parser of the specification reads
//! them. Regions and style blocks are passed over.

/// Files longer than this are cut.
pub const MAX_FILE: usize = 4 << 20;
/// Most cues of a file.
pub const MAX_CUES: usize = 20_000;

/// Where a side of a cue is, or its text.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Align {
    Start,
    #[default]
    Center,
    End,
    Left,
    Right,
}

impl Align {
    pub fn name(self) -> &'static str {
        match self {
            Align::Start => "start",
            Align::Center => "center",
            Align::End => "end",
            Align::Left => "left",
            Align::Right => "right",
        }
    }

    pub fn named(s: &str) -> Option<Align> {
        use Align::*;
        let all = [Start, Center, End, Left, Right];
        all.into_iter().find(|a| a.name() == s)
    }
}

/// One subtitle.
#[derive(Clone, Debug, PartialEq)]
pub struct Cue {
    pub id: String,
    /// Seconds.
    pub start: f64,
    pub end: f64,
    /// With its tags, see [`spans`].
    pub text: String,
    /// "", "rl" or "lr".
    pub vertical: &'static str,
    /// A line, from the end if negative, or else a percentage; `None`: auto.
    pub line: Option<f64>,
    pub snap: bool,
    pub line_align: Align,
    /// Percent; `None`: auto.
    pub position: Option<f64>,
    /// "line-left", "center", "line-right" or "auto".
    pub position_align: &'static str,
    /// Percent.
    pub size: f64,
    pub align: Align,
}

impl Default for Cue {
    fn default() -> Cue {
        Cue {
            id: String::new(),
            start: 0.0,
            end: 0.0,
            text: String::new(),
            vertical: "",
            line: None,
            snap: true,
            line_align: Align::Start,
            position: None,
            position_align: "auto",
            size: 100.0,
            align: Align::Center,
        }
    }
}

/// The cues of a file, or `None` if it isn't WebVTT.
pub fn parse(file: &[u8]) -> Option<Vec<Cue>> {
    let text = String::from_utf8_lossy(&file[..file.len().min(MAX_FILE)]);
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
    let mut lines = Lines(Some(text)).peekable();
    let head = lines.next()?.strip_prefix("WEBVTT")?;
    if !(head.is_empty() || head.starts_with([' ', '\t'])) {
        return None;
    }
    let mut cues = Vec::new();
    // the rest of the header; a cue may follow at once
    while lines
        .next_if(|l| !l.is_empty() && !l.contains("-->"))
        .is_some()
    {}
    while cues.len() < MAX_CUES {
        while lines.next_if(|l| l.is_empty()).is_some() {}
        let Some(first) = lines.next() else { break };
        let mut cue = Cue::default();
        let mut timed = first.contains("-->").then(|| timing(first, &mut cue));
        if timed.is_none() {
            // its name, or a comment, or a style
            if let Some(line) = lines.next_if(|l| l.contains("-->")) {
                cue.id = first.replace('\0', "\u{fffd}");
                timed = Some(timing(line, &mut cue));
            }
        }
        // the text goes on up to an empty line, or the next cue
        while let Some(l) = lines.next_if(|l| !l.is_empty() && !l.contains("-->")) {
            if !cue.text.is_empty() {
                cue.text.push('\n');
            }
            cue.text += l;
        }
        if timed == Some(Some(())) {
            cues.push(cue);
        }
    }
    Some(cues)
}

/// Lines that end in LF, CR or both.
struct Lines<'a>(Option<&'a str>);

impl<'a> Iterator for Lines<'a> {
    type Item = &'a str;
    fn next(&mut self) -> Option<&'a str> {
        let s = self.0?;
        let Some((line, rest)) = s.split_once(['\n', '\r']) else {
            self.0 = None;
            return Some(s);
        };
        let crlf = s.as_bytes()[line.len()] == b'\r' && rest.starts_with('\n');
        self.0 = Some(&rest[crlf as usize..]);
        Some(line)
    }
}

/// "00:01.000 --> 00:02.000 line:0", into `cue`.
fn timing(line: &str, cue: &mut Cue) -> Option<()> {
    let (from, rest) = time(line.trim_start())?;
    let (to, rest) = time(rest.trim_start().strip_prefix("-->")?.trim_start())?;
    (cue.start, cue.end) = (from, to);
    for s in rest.split_ascii_whitespace() {
        if let Some((name, value)) = s.split_once(':') {
            setting(name, value, cue);
        }
    }
    Some(())
}

/// A time at the start of `s`, and what follows: "1:02:03.456".
fn time(s: &str) -> Option<(f64, &str)> {
    let number = |s: &str, least: usize, most: usize| -> Option<(u64, usize)> {
        let n = s.bytes().take_while(u8::is_ascii_digit).count();
        (least..=most).contains(&n).then_some(())?;
        Some((s[..n].parse().ok()?, n))
    };
    let mut parts = Vec::new();
    let mut rest = s;
    loop {
        // (only hours can have more than two digits)
        let (v, n) = number(rest, if parts.is_empty() { 1 } else { 2 }, 9)?;
        parts.push((v, n));
        rest = &rest[n..];
        match rest.strip_prefix(':') {
            Some(r) if parts.len() < 3 => rest = r,
            _ => break,
        }
    }
    let (ms, n) = number(rest.strip_prefix('.')?, 3, 3)?;
    rest = &rest[1 + n..];
    let (hours, minutes, seconds) = match parts[..] {
        [(m, 2), (s, 2)] => (0, m, s),
        [(h, _), (m, 2), (s, 2)] => (h, m, s),
        _ => return None,
    };
    if minutes > 59 || seconds > 59 {
        return None;
    }
    let whole = hours * 3600 + minutes * 60 + seconds;
    Some((whole as f64 + ms as f64 / 1000.0, rest))
}

fn percent(s: &str) -> Option<f64> {
    let s = s.strip_suffix('%')?;
    let plain = s.bytes().all(|b| b.is_ascii_digit() || b == b'.');
    let v = s.parse::<f64>().ok().filter(|_| plain && s.len() < 20)?;
    (0.0..=100.0).contains(&v).then_some(v)
}

fn setting(name: &str, value: &str, cue: &mut Cue) {
    let (first, side) = match value.split_once(',') {
        Some((a, b)) => (a, Some(b)),
        None => (value, None),
    };
    match name {
        "vertical" => match value {
            "rl" => cue.vertical = "rl",
            "lr" => cue.vertical = "lr",
            _ => {}
        },
        "line" => {
            let align = match side.map(Align::named) {
                None => cue.line_align,
                Some(Some(a @ (Align::Start | Align::Center | Align::End))) => a,
                Some(_) => return,
            };
            let digits = first.strip_prefix('-').unwrap_or(first);
            let whole = !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit());
            if let Some(p) = percent(first) {
                (cue.line, cue.snap) = (Some(p), false);
            } else if let Some(n) = first.parse::<i32>().ok().filter(|_| whole) {
                (cue.line, cue.snap) = (Some(n as f64), true);
            } else {
                return;
            }
            cue.line_align = align;
        }
        "position" => {
            let align = match side {
                None => cue.position_align,
                Some("line-left") => "line-left",
                Some("center") => "center",
                Some("line-right") => "line-right",
                Some(_) => return,
            };
            if let Some(p) = percent(first) {
                (cue.position, cue.position_align) = (Some(p), align);
            }
        }
        "size" => cue.size = percent(value).unwrap_or(cue.size),
        "align" => cue.align = Align::named(value).unwrap_or(cue.align),
        _ => {}
    }
}

/// Text that looks the same.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Span {
    pub text: String,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
}

/// The text of a cue without its tags, in lines.
pub fn spans(text: &str) -> Vec<Vec<Span>> {
    let mut lines = vec![Vec::new()];
    let mut now = Span::default();
    // how often each tag is open
    let mut open = [0u32; 3];
    let mut hidden = 0u32; // in `<rt>`
    let mut rest = text;
    fn flush(lines: &mut [Vec<Span>], now: &mut Span) {
        if !now.text.is_empty() {
            let done = now.clone();
            now.text.clear();
            if let Some(l) = lines.last_mut() {
                l.push(done);
            }
        }
    }
    while let Some(c) = rest.chars().next() {
        match c {
            '<' => {
                flush(&mut lines, &mut now);
                let tag = rest[1..].split('>').next().unwrap_or("");
                rest = rest.get(tag.len() + 2..).unwrap_or("");
                let (end, name) = match tag.strip_prefix('/') {
                    Some(name) => (true, name),
                    None => (false, tag),
                };
                let name = name.split(['.', ' ', '\t', '\n']).next().unwrap_or("");
                let count = match name {
                    "b" => &mut open[0],
                    "i" => &mut open[1],
                    "u" => &mut open[2],
                    "rt" => &mut hidden,
                    _ => continue,
                };
                *count = if end {
                    count.saturating_sub(1)
                } else {
                    *count + 1
                };
                [now.bold, now.italic, now.underline] = open.map(|n| n > 0);
                continue;
            }
            '&' => {
                const NAMES: [(&str, &str); 6] = [
                    ("&amp;", "&"),
                    ("&lt;", "<"),
                    ("&gt;", ">"),
                    ("&nbsp;", "\u{a0}"),
                    ("&lrm;", "\u{200e}"),
                    ("&rlm;", "\u{200f}"),
                ];
                let known = NAMES.iter().find(|(name, _)| rest.starts_with(name));
                if let Some((name, s)) = known {
                    if hidden == 0 {
                        now.text += s;
                    }
                    rest = &rest[name.len()..];
                    continue;
                }
                if hidden == 0 {
                    now.text.push('&');
                }
            }
            '\n' => {
                flush(&mut lines, &mut now);
                lines.push(Vec::new());
            }
            c if hidden == 0 => now.text.push(c),
            _ => {}
        }
        rest = &rest[c.len_utf8()..];
    }
    flush(&mut lines, &mut now);
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file() {
        let file = "\u{feff}WEBVTT - a title\nKind: captions\n\nNOTE this\nis --not-- shown\n\n\
            first\n00:01.500 --> 00:02.000 line:0 align:start\nHello,\nworld\n\n\
            STYLE\n::cue { color: red }\n\n\
            01:00:00.000 --> 100:00:01.250 position:10%,line-left size:50% line:90%,end\r\nlater\r\n\r\n\
            00:03.000 --> 00:04.000\nno line between\n00:05.000 --> 00:06.000\nthem\n\n\
            0:07.000 --> 00:08.000\nnot a time\n\n00:09.000 -> 00:10.000\nnor this";
        let cues = parse(file.as_bytes()).unwrap();
        let texts: Vec<&str> = cues.iter().map(|c| c.text.as_str()).collect();
        assert_eq!(texts, ["Hello,\nworld", "later", "no line between", "them"]);
        let c = &cues[0];
        assert_eq!((c.id.as_str(), c.start, c.end), ("first", 1.5, 2.0));
        assert_eq!((c.line, c.snap, c.align), (Some(0.0), true, Align::Start));
        let c = &cues[1];
        assert_eq!((c.start, c.end), (3600.0, 360001.25));
        assert_eq!((c.position, c.position_align), (Some(10.0), "line-left"));
        assert_eq!(
            (c.line, c.snap, c.line_align),
            (Some(90.0), false, Align::End)
        );
        assert_eq!(c.size, 50.0);
    }

    #[test]
    fn what_is_no_webvtt() {
        for file in ["", "WEBVTTX", "1\n00:01.000 --> 00:02.000\nx", " WEBVTT"] {
            assert_eq!(parse(file.as_bytes()), None, "{file}");
        }
        for file in ["WEBVTT", "WEBVTT\n\n-->", "WEBVTT\n00:00.000 -->"] {
            assert_eq!(parse(file.as_bytes()), Some(vec![]), "{file}");
        }
    }

    #[test]
    fn tags() {
        let lines = spans("<v Bob>Hi <i>you &amp; <b.loud>me</b></i> &x;\n<00:01.000>a &lt; b<ruby>c<rt>d</rt></ruby><u");
        let flat: Vec<Vec<(&str, bool, bool)>> = lines
            .iter()
            .map(|l| l.iter().map(|s| (&*s.text, s.bold, s.italic)).collect())
            .collect();
        assert_eq!(
            flat,
            [
                vec![
                    ("Hi ", false, false),
                    ("you & ", false, true),
                    ("me", true, true),
                    (" &x;", false, false)
                ],
                vec![("a < b", false, false), ("c", false, false)]
            ]
        );
    }
}
