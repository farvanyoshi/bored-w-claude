//! Comparing a native dump with a Chromium reference: console text
//! exactly, boxes within a tolerance, pixels by mean difference.

/// One difference between the reference and the native engine. `detail`
/// is what `expected-differences.tsv` patterns are matched against.
#[derive(Clone, Debug, PartialEq)]
pub struct Diff {
    pub kind: &'static str,
    pub detail: String,
}

fn diff(kind: &'static str, detail: String) -> Diff {
    Diff { kind, detail }
}

/// Console output, line by line. Lines are compared in order; the first
/// point where the two disagree is reported, with both sides.
pub fn console(reference: &str, native: &str) -> Vec<Diff> {
    let r: Vec<&str> = reference.lines().collect();
    let n: Vec<&str> = native.lines().collect();
    let mut out = Vec::new();
    if r == n && reference != native {
        // the same lines, but not the same text: a final newline differs
        out.push(diff(
            "console",
            format!(
                "final newline: chromium {} / native {}",
                reference.ends_with('\n'),
                native.ends_with('\n')
            ),
        ));
    }
    for i in 0..r.len().max(n.len()) {
        let (a, b) = (r.get(i), n.get(i));
        if a != b {
            out.push(diff(
                "console",
                format!(
                    "line {}: chromium {:?} / native {:?}",
                    i + 1,
                    a.copied().unwrap_or("(none)"),
                    b.copied().unwrap_or("(none)")
                ),
            ));
        }
    }
    out
}

struct BoxLine<'a> {
    rect: [f64; 4],
    display: &'a str,
}

/// Parse a box dump. A malformed line (a cut or damaged reference, a
/// changed probe) is an error, never a box that went missing.
fn parse_boxes<'a>(s: &'a str, side: &str) -> Result<Vec<(&'a str, BoxLine<'a>)>, String> {
    let mut out = Vec::new();
    for (i, l) in s.lines().enumerate() {
        let f: Vec<&str> = l.split('\t').collect();
        let bad = || format!("{side} boxes, line {}: malformed: {l:?}", i + 1);
        if f.len() != 6 || f[0].is_empty() || f[5].is_empty() {
            return Err(bad());
        }
        let mut rect = [0.0; 4];
        for (k, v) in rect.iter_mut().enumerate() {
            *v = f[k + 1]
                .parse::<f64>()
                .ok()
                .filter(|x| x.is_finite())
                .ok_or_else(bad)?;
        }
        out.push((
            f[0],
            BoxLine {
                rect,
                display: f[5],
            },
        ));
    }
    Ok(out)
}

/// Element boxes, matched by path. A box differs when any edge is more
/// than `tolerance` CSS pixels off, or its `display` differs; boxes on
/// one side only are reported too. A malformed dump is an error.
pub fn boxes(reference: &str, native: &str, tolerance: f64) -> Result<Vec<Diff>, String> {
    let r = parse_boxes(reference, "chromium")?;
    let n = parse_boxes(native, "native")?;
    let nmap: std::collections::HashMap<&str, &BoxLine> = n.iter().map(|(p, b)| (*p, b)).collect();
    let rset: std::collections::HashSet<&str> = r.iter().map(|(p, _)| *p).collect();
    let mut out = Vec::new();
    for (p, a) in &r {
        let Some(b) = nmap.get(p) else {
            out.push(diff("box", format!("{p}: missing in native")));
            continue;
        };
        if a.display != b.display {
            out.push(diff(
                "box",
                format!("{p}: display chromium {} / native {}", a.display, b.display),
            ));
        }
        let far = a
            .rect
            .iter()
            .zip(b.rect.iter())
            .any(|(x, y)| (x - y).abs() > tolerance);
        if far {
            let f = |r: &[f64; 4]| format!("{} {} {}x{}", r[0], r[1], r[2], r[3]);
            out.push(diff(
                "box",
                format!("{p}: chromium {} / native {}", f(&a.rect), f(&b.rect)),
            ));
        }
    }
    for (p, _) in &n {
        if !rset.contains(p) {
            out.push(diff("box", format!("{p}: only in native")));
        }
    }
    Ok(out)
}

/// Pixel comparison of two RGBA images of the same size.
pub struct PixelStats {
    /// Mean absolute difference over the R, G and B channels, 0 to 255.
    pub mean: f64,
    /// Share of pixels where some channel differs by more than 48.
    pub changed: f64,
}

pub fn pixel_stats(a: &[u8], b: &[u8]) -> PixelStats {
    let n = (a.len().min(b.len()) / 4).max(1);
    let mut sum = 0u64;
    let mut changed = 0usize;
    for (p, q) in a.chunks_exact(4).zip(b.chunks_exact(4)) {
        let mut far = false;
        for c in 0..3 {
            let d = p[c].abs_diff(q[c]);
            sum += d as u64;
            far |= d > 48;
        }
        changed += far as usize;
    }
    PixelStats {
        mean: sum as f64 / (n * 3) as f64,
        changed: changed as f64 / n as f64,
    }
}

/// An image of where `a` and `b` differ: `b` faded, with differing pixels
/// in red.
pub fn diff_image(a: &[u8], b: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(b.len());
    for (p, q) in a.chunks_exact(4).zip(b.chunks_exact(4)) {
        let far = (0..3).any(|c| p[c].abs_diff(q[c]) > 48);
        if far {
            out.extend_from_slice(&[230, 0, 0, 255]);
        } else {
            let g = (q[0] as u16 + q[1] as u16 + q[2] as u16) / 3;
            let g = (255 - (255 - g) / 4) as u8;
            out.extend_from_slice(&[g, g, g, 255]);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn console_lines() {
        assert!(console("info\ta\n", "info\ta\n").is_empty());
        let d = console("info\ta\ninfo\tb\n", "info\ta\n");
        assert_eq!(d.len(), 1);
        assert!(d[0].detail.contains("line 2"), "{:?}", d);
        let d = console("info\ta\n", "info\ta");
        assert_eq!(d.len(), 1);
        assert!(d[0].detail.contains("final newline"), "{:?}", d);
    }

    #[test]
    fn malformed_boxes_are_errors() {
        let good = "body\t8\t8\t784\t20\tblock";
        assert!(boxes(good, good, 1.0).unwrap().is_empty());
        for bad in [
            "body\t8\t8\t784",
            "body\t8\tx\t784\t20\tblock",
            "body\t8\tNaN\t784\t20\tblock",
            "\t8\t8\t784\t20\tblock",
        ] {
            let e = boxes(bad, good, 1.0).expect_err(bad);
            assert!(e.contains("chromium boxes, line 1"), "{e}");
            assert!(boxes(good, bad, 1.0).is_err(), "{bad}");
        }
    }

    #[test]
    fn box_tolerance() {
        let r = "body\t8\t8\t784\t20\tblock\nbody/p[0]\t8\t8\t784\t20\tblock";
        let n = "body\t8\t8\t784.6\t20\tblock\nbody/p[0]\t8\t10\t784\t20\tflex\nbody/i[1]\t0\t0\t1\t1\tinline";
        let d = boxes(r, n, 1.0).unwrap();
        let t: Vec<&str> = d.iter().map(|d| d.detail.as_str()).collect();
        assert_eq!(t.len(), 3, "{t:?}");
        assert!(t[0].contains("display chromium block / native flex"));
        assert!(t[1].starts_with("body/p[0]: chromium 8 8"));
        assert!(t[2].contains("only in native"));
    }

    #[test]
    fn pixels() {
        let a = [10u8, 10, 10, 255, 0, 0, 0, 255];
        let b = [10u8, 10, 10, 255, 255, 0, 0, 255];
        let s = pixel_stats(&a, &b);
        assert!((s.changed - 0.5).abs() < 1e-9);
        assert!((s.mean - 255.0 / 6.0).abs() < 1e-9);
    }
}
