//! Terminals without 24-bit colour: how many colours there are, the
//! nearest of them, and rewriting finished output to use only those.

/// How many colours the terminal shows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ColorDepth {
    /// 24-bit.
    #[default]
    Full,
    /// xterm's 256-colour palette.
    Palette256,
    /// The 16 ANSI colours.
    Ansi16,
}

pub type Rgb = [u8; 3];

/// xterm's default values of the ANSI colours.
const ANSI: [Rgb; 16] = [
    [0, 0, 0],
    [205, 0, 0],
    [0, 205, 0],
    [205, 205, 0],
    [0, 0, 238],
    [205, 0, 205],
    [0, 205, 205],
    [229, 229, 229],
    [127, 127, 127],
    [255, 0, 0],
    [0, 255, 0],
    [255, 255, 0],
    [92, 92, 255],
    [255, 0, 255],
    [0, 255, 255],
    [255, 255, 255],
];

const CUBE: [u8; 6] = [0, 95, 135, 175, 215, 255];

fn distance(a: Rgb, b: Rgb) -> i32 {
    let d = |i: usize| a[i] as i32 - b[i] as i32;
    // the eye's sensitivity to red, green and blue, roughly
    3 * d(0) * d(0) + 6 * d(1) * d(1) + d(2) * d(2)
}

/// How bright `c` looks, 0 to 255.
pub fn luma(c: Rgb) -> i32 {
    (c[0] as i32 * 3 + c[1] as i32 * 6 + c[2] as i32) / 10
}

/// Black or white, whichever is easier to read on `bg`.
pub fn readable_on(bg: Rgb) -> Rgb {
    if luma(bg) > 127 {
        [0; 3]
    } else {
        [255; 3]
    }
}

impl ColorDepth {
    pub fn parse(s: &str) -> Option<ColorDepth> {
        match s {
            "full" | "truecolor" | "24bit" => Some(ColorDepth::Full),
            "256" => Some(ColorDepth::Palette256),
            "16" => Some(ColorDepth::Ansi16),
            _ => None,
        }
    }

    /// From `$TERM`, `$COLORTERM` and whether the terminal told its name
    /// and version (`XTVERSION`: only terminals with 24-bit colour do).
    pub fn detect(term: &str, colorterm: &str, named: bool) -> ColorDepth {
        const FULL: [&str; 7] = [
            "direct",
            "kitty",
            "ghostty",
            "alacritty",
            "foot",
            "wezterm",
            "contour",
        ];
        if named
            || matches!(colorterm, "truecolor" | "24bit")
            || FULL.iter().any(|t| term.contains(t))
        {
            ColorDepth::Full
        } else if term.contains("256") {
            ColorDepth::Palette256
        } else {
            ColorDepth::Ansi16
        }
    }

    /// The palette index nearest to `c` (24-bit colour has none).
    fn index(self, c: Rgb) -> Option<u8> {
        match self {
            ColorDepth::Full => None,
            ColorDepth::Ansi16 => (0..16u8).min_by_key(|&i| distance(ANSI[i as usize], c)),
            ColorDepth::Palette256 => {
                let near = |v: u8| (0..6u8).min_by_key(|&i| CUBE[i as usize].abs_diff(v));
                let [r, g, b] = c.map(|v| near(v).unwrap_or(0));
                let cube = [r, g, b].map(|i| CUBE[i as usize]);
                let grey = ((luma(c) - 3) / 10).clamp(0, 23) as u8;
                if distance([8 + 10 * grey; 3], c) < distance(cube, c) {
                    Some(232 + grey)
                } else {
                    Some(16 + 36 * r + 6 * g + b)
                }
            }
        }
    }

    /// The colour shown for `c`.
    pub fn shown(self, c: Rgb) -> Rgb {
        match self.index(c) {
            None => c,
            Some(i @ 0..=15) => ANSI[i as usize],
            Some(i @ 16..=231) => {
                let i = i as usize - 16;
                [CUBE[i / 36], CUBE[i / 6 % 6], CUBE[i % 6]]
            }
            Some(i) => [8 + 10 * (i - 232); 3],
        }
    }

    /// Append the SGR parameters that select `c` as the text colour, or as
    /// the background.
    pub fn sgr(self, c: Rgb, background: bool, out: &mut Vec<u8>) {
        let base = if background { 48 } else { 38 };
        let s = match self.index(c) {
            None => format!("{base};2;{};{};{}", c[0], c[1], c[2]),
            Some(i) if self == ColorDepth::Palette256 => format!("{base};5;{i}"),
            Some(i @ 0..=7) => format!("{}", base - 8 + i),
            Some(i) => format!("{}", base + 52 + i - 8),
        };
        out.extend_from_slice(s.as_bytes());
    }

    /// Rewrite the 24-bit colours of `text` (terminal output that is whole,
    /// not cut inside a sequence) to ones the terminal has.
    pub fn convert(self, text: Vec<u8>) -> Vec<u8> {
        if self == ColorDepth::Full {
            return text;
        }
        let mut out = Vec::with_capacity(text.len());
        let mut i = 0;
        while i < text.len() {
            let end = if text[i..].starts_with(b"\x1b[") {
                text[i + 2..]
                    .iter()
                    .position(|b| !matches!(b, b'0'..=b'9' | b';'))
                    .map(|n| i + 2 + n)
                    .filter(|&e| text[e] == b'm')
            } else {
                None
            };
            let Some(end) = end else {
                out.push(text[i]);
                i += 1;
                continue;
            };
            out.extend_from_slice(b"\x1b[");
            self.convert_sgr(&text[i + 2..end], &mut out);
            out.push(b'm');
            i = end + 1;
        }
        out
    }

    fn convert_sgr(self, params: &[u8], out: &mut Vec<u8>) {
        let p: Vec<&[u8]> = params.split(|&b| b == b';').collect();
        let num = |i: usize| -> Option<u8> { std::str::from_utf8(p.get(i)?).ok()?.parse().ok() };
        let rgb = |i: usize| -> Option<Rgb> {
            (matches!(num(i), Some(38 | 48)) && num(i + 1) == Some(2))
                .then(|| Some([num(i + 2)?, num(i + 3)?, num(i + 4)?]))?
        };
        // text and background that look different must stay so
        let find = |what: u8| (0..p.len()).find_map(|i| rgb(i).filter(|_| num(i) == Some(what)));
        let clash = match (find(38), find(48)) {
            (Some(f), Some(b)) if f != b && self.shown(f) == self.shown(b) => Some(readable_on(b)),
            _ => None,
        };
        let mut i = 0;
        while i < p.len() {
            if i > 0 {
                out.push(b';');
            }
            match rgb(i) {
                Some(c) => {
                    let background = num(i) == Some(48);
                    let c = clash.filter(|_| !background).unwrap_or(c);
                    self.sgr(c, background, out);
                    i += 5;
                }
                None => {
                    out.extend_from_slice(p[i]);
                    i += 1;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_by_name() {
        use ColorDepth::*;
        for (term, ct, named, want) in [
            ("xterm-256color", "", false, Palette256),
            ("xterm-256color", "truecolor", false, Full),
            ("xterm-256color", "", true, Full),
            ("xterm-kitty", "", false, Full),
            ("xterm-direct", "", false, Full),
            ("linux", "", false, Ansi16),
            ("", "", false, Ansi16),
        ] {
            assert_eq!(ColorDepth::detect(term, ct, named), want, "{term} {ct}");
        }
    }

    #[test]
    fn nearest_colors() {
        let p = ColorDepth::Palette256;
        for c in [
            [0, 0, 0],
            [255, 255, 255],
            [95, 135, 175],
            [8, 8, 8],
            [238, 238, 238],
        ] {
            assert_eq!(p.shown(c), c, "in the palette");
        }
        assert_eq!(ColorDepth::Ansi16.shown([250, 250, 252]), [255; 3]);
        assert_eq!(ColorDepth::Ansi16.shown([220, 10, 10]), [205, 0, 0]);
        // never far off
        for v in 0..=255u8 {
            let s = p.shown([v, v, v]);
            assert!(s[0].abs_diff(v) <= 8, "{v} -> {s:?}");
        }
    }

    #[test]
    fn converts_only_colors() {
        let conv =
            |d: ColorDepth, s: &str| String::from_utf8(d.convert(s.as_bytes().to_vec())).unwrap();
        let s = "\x1b[2;5H\x1b[0;1;38;2;255;0;0;48;2;0;0;0mhi 38;2;1;1;1m\x1b[0m\x1b]2;t\x1b\\é";
        assert_eq!(conv(ColorDepth::Full, s), s);
        assert_eq!(
            conv(ColorDepth::Palette256, s),
            "\x1b[2;5H\x1b[0;1;38;5;196;48;5;16mhi 38;2;1;1;1m\x1b[0m\x1b]2;t\x1b\\é"
        );
        assert_eq!(
            conv(ColorDepth::Ansi16, s),
            "\x1b[2;5H\x1b[0;1;91;40mhi 38;2;1;1;1m\x1b[0m\x1b]2;t\x1b\\é"
        );
        // cut off or malformed: left alone
        assert_eq!(conv(ColorDepth::Ansi16, "\x1b[38;2;1"), "\x1b[38;2;1");
        assert_eq!(conv(ColorDepth::Ansi16, "\x1b[38;2;1m"), "\x1b[38;2;1m");
    }

    #[test]
    fn converted_text_stays_readable() {
        let s = b"\x1b[38;2;20;20;20;48;2;0;0;0mx".to_vec();
        assert_eq!(ColorDepth::Ansi16.convert(s), b"\x1b[97;40mx");
    }
}
