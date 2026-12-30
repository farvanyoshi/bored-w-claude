//! Unicode normalization for `String.prototype.normalize` (UAX #15): the
//! four forms NFC, NFD, NFKC and NFKD over UTF-16 code units.
//!
//! The decomposition, composition and combining-class tables are generated
//! by `tools/gen_normalize.py` into `normalize_data.rs`.

/// A normalization form.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Form {
    Nfc,
    Nfd,
    Nfkc,
    Nfkd,
}

impl Form {
    /// The form named by a `normalize` argument, or `None` if it is not one
    /// of the four names.
    pub fn parse(name: &str) -> Option<Form> {
        match name {
            "NFC" => Some(Form::Nfc),
            "NFD" => Some(Form::Nfd),
            "NFKC" => Some(Form::Nfkc),
            "NFKD" => Some(Form::Nfkd),
            _ => None,
        }
    }
}

use crate::normalize_data::tables;

// Hangul syllables are composed and decomposed by arithmetic (UAX #15, 3.12).
const SBASE: u32 = 0xAC00;
const LBASE: u32 = 0x1100;
const VBASE: u32 = 0x1161;
const TBASE: u32 = 0x11A7;
const LCOUNT: u32 = 19;
const VCOUNT: u32 = 21;
const TCOUNT: u32 = 28;
const NCOUNT: u32 = VCOUNT * TCOUNT;
const SCOUNT: u32 = LCOUNT * NCOUNT;

/// Normalizes a JavaScript string (UTF-16 code units). Lone surrogates are
/// kept as they are.
pub fn normalize(units: &[u16], form: Form) -> Vec<u16> {
    if units.iter().all(|&u| u < 0x80) {
        // ASCII is stable under every form
        return units.to_vec();
    }
    let compat = matches!(form, Form::Nfkc | Form::Nfkd);
    let mut cps = Vec::with_capacity(units.len());
    for cp in code_points(units) {
        decompose(cp, compat, &mut cps);
    }
    reorder(&mut cps);
    if matches!(form, Form::Nfc | Form::Nfkc) {
        cps = compose(&cps);
    }
    encode(&cps)
}

/// The code points of a UTF-16 string. A lone surrogate is yielded as its
/// own value, which no table lists, so it passes through unchanged.
fn code_points(units: &[u16]) -> impl Iterator<Item = u32> + '_ {
    let mut i = 0;
    std::iter::from_fn(move || {
        let u = *units.get(i)? as u32;
        i += 1;
        if (0xD800..0xDC00).contains(&u) {
            if let Some(&lo) = units.get(i) {
                let lo = lo as u32;
                if (0xDC00..0xE000).contains(&lo) {
                    i += 1;
                    return Some(0x10000 + ((u - 0xD800) << 10) + (lo - 0xDC00));
                }
            }
        }
        Some(u)
    })
}

fn encode(cps: &[u32]) -> Vec<u16> {
    let mut out = Vec::with_capacity(cps.len());
    for &cp in cps {
        if cp < 0x10000 {
            out.push(cp as u16);
        } else {
            let c = cp - 0x10000;
            out.push(0xD800 + (c >> 10) as u16);
            out.push(0xDC00 + (c & 0x3FF) as u16);
        }
    }
    out
}

/// The canonical combining class of `cp` (0 for a starter).
fn ccc(cp: u32) -> u8 {
    let t = &tables().ccc;
    let i = t.partition_point(|&(_, hi, _)| hi < cp);
    match t.get(i) {
        Some(&(lo, _, class)) if lo <= cp => class,
        _ => 0,
    }
}

/// The decomposition mapping of `cp` in `table`, if it has one.
fn mapping(table: &[(u32, u32, u8)], cp: u32) -> Option<&'static [u32]> {
    let i = table.binary_search_by_key(&cp, |&(c, _, _)| c).ok()?;
    let (_, off, len) = table[i];
    Some(&tables().mappings[off as usize..off as usize + len as usize])
}

/// Appends the full decomposition of `cp`: canonical only, or canonical
/// and compatibility for the K forms.
fn decompose(cp: u32, compat: bool, out: &mut Vec<u32>) {
    if (SBASE..SBASE + SCOUNT).contains(&cp) {
        let s = cp - SBASE;
        out.push(LBASE + s / NCOUNT);
        out.push(VBASE + (s % NCOUNT) / TCOUNT);
        let t = s % TCOUNT;
        if t != 0 {
            out.push(TBASE + t);
        }
        return;
    }
    let t = tables();
    let seq = mapping(&t.canon, cp).or_else(|| if compat { mapping(&t.compat, cp) } else { None });
    match seq {
        Some(seq) => {
            for &c in seq {
                decompose(c, compat, out);
            }
        }
        None => out.push(cp),
    }
}

/// Canonical ordering: each run of non-starters is sorted by combining
/// class. The sort is stable, so equal classes keep their order.
fn reorder(cps: &mut [u32]) {
    let mut i = 0;
    while i < cps.len() {
        if ccc(cps[i]) == 0 {
            i += 1;
            continue;
        }
        let start = i;
        while i < cps.len() && ccc(cps[i]) != 0 {
            i += 1;
        }
        cps[start..i].sort_by_key(|&c| ccc(c));
    }
}

/// The primary composite of `a` followed by `b`, if there is one.
fn compose_pair(a: u32, b: u32) -> Option<u32> {
    if (LBASE..LBASE + LCOUNT).contains(&a) && (VBASE..VBASE + VCOUNT).contains(&b) {
        return Some(SBASE + ((a - LBASE) * VCOUNT + (b - VBASE)) * TCOUNT);
    }
    if (SBASE..SBASE + SCOUNT).contains(&a)
        && (a - SBASE) % TCOUNT == 0
        && (TBASE + 1..TBASE + TCOUNT).contains(&b)
    {
        return Some(a + (b - TBASE));
    }
    let t = &tables().compose;
    let i = t.binary_search_by(|&(x, y, _)| (x, y).cmp(&(a, b))).ok()?;
    Some(t[i].2)
}

/// Canonical composition of a canonically ordered sequence. A character
/// is blocked from the last starter if a character between them is a
/// starter or has a combining class at least as large as its own.
fn compose(cps: &[u32]) -> Vec<u32> {
    let mut out: Vec<u32> = Vec::with_capacity(cps.len());
    let mut starter: Option<usize> = None;
    let mut last_ccc = 0u8; // class of the last character in `out`
    for &c in cps {
        let cc = ccc(c);
        if let Some(s) = starter {
            let adjacent = out.len() - 1 == s;
            let blocked = !adjacent && (last_ccc == 0 || last_ccc >= cc);
            if !blocked {
                if let Some(comp) = compose_pair(out[s], c) {
                    out[s] = comp;
                    continue;
                }
            }
        }
        if cc == 0 {
            starter = Some(out.len());
        }
        out.push(c);
        last_ccc = cc;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn nf(s: &str, form: Form) -> String {
        let units: Vec<u16> = s.encode_utf16().collect();
        String::from_utf16(&normalize(&units, form)).expect("well-formed result")
    }

    #[test]
    fn long_s_with_dot_above_and_dot_below() {
        let s = "\u{1E9B}\u{0323}";
        assert_eq!(nf(s, Form::Nfd), "\u{017F}\u{0323}\u{0307}");
        assert_eq!(nf(s, Form::Nfc), "\u{1E9B}\u{0323}");
        assert_eq!(nf(s, Form::Nfkd), "s\u{0323}\u{0307}");
        assert_eq!(nf(s, Form::Nfkc), "\u{1E69}");
    }

    #[test]
    fn hangul_syllable_decomposes_to_jamo() {
        assert_eq!(nf("\u{AC00}", Form::Nfd), "\u{1100}\u{1161}");
        assert_eq!(nf("\u{1100}\u{1161}", Form::Nfc), "\u{AC00}");
    }

    #[test]
    fn hangul_jamo_compose_with_trailing_consonant() {
        assert_eq!(nf("\u{1100}\u{1161}\u{11A8}", Form::Nfc), "\u{AC01}");
    }

    #[test]
    fn combining_acute_composes() {
        assert_eq!(nf("e\u{0301}", Form::Nfc), "é");
    }

    #[test]
    fn ligature_is_compatibility_decomposed() {
        assert_eq!(nf("\u{FB01}", Form::Nfkc), "fi");
        assert_eq!(nf("\u{FB01}", Form::Nfc), "\u{FB01}");
    }

    #[test]
    fn angstrom_sign_is_a_singleton() {
        assert_eq!(nf("\u{212B}", Form::Nfc), "\u{00C5}");
    }

    #[test]
    fn combining_marks_are_reordered_by_class() {
        assert_eq!(nf("a\u{0301}\u{0316}", Form::Nfd), "a\u{0316}\u{0301}");
    }

    #[test]
    fn lone_surrogates_pass_through() {
        let units = [0x61, 0xD800, 0x301, 0xDC00, 0x62];
        assert_eq!(
            normalize(&units, Form::Nfc),
            vec![0x61, 0xD800, 0x301, 0xDC00, 0x62]
        );
        // a valid pair next to a lone surrogate still normalizes
        let units = [0xD835, 0xDC00, 0xDC00];
        assert_eq!(normalize(&units, Form::Nfkc), vec![0x41, 0xDC00]);
    }

    #[test]
    fn form_names() {
        assert_eq!(Form::parse("NFC"), Some(Form::Nfc));
        assert_eq!(Form::parse("NFKD"), Some(Form::Nfkd));
        assert_eq!(Form::parse("nfc"), None);
        assert_eq!(Form::parse(""), None);
    }

    fn cps_to_string(field: &str) -> String {
        field
            .split_whitespace()
            .map(|h| char::from_u32(u32::from_str_radix(h, 16).expect("hex")).expect("scalar"))
            .collect()
    }

    /// Every data line of NormalizationTest.txt must meet the invariants in
    /// the file's header, and every assigned code point the file does not
    /// list must normalize to itself. Ignored because it needs the UCD files
    /// in `.cache` (see tools/gen_normalize.py). Run it with:
    /// `cargo test --release -p kelp -- --ignored conformance`
    #[test]
    #[ignore]
    fn conformance_normalization_test() {
        let dir = format!(
            "{}/../../.cache/ucd-{}",
            env!("CARGO_MANIFEST_DIR"),
            crate::normalize_data::VERSION
        );
        let Ok(text) = std::fs::read_to_string(format!("{dir}/NormalizationTest.txt")) else {
            eprintln!("skipped: no NormalizationTest.txt in {dir} (see tools/gen_normalize.py)");
            return;
        };
        let version = crate::normalize_data::VERSION;
        assert!(
            text.contains(&format!("NormalizationTest-{version}.txt")),
            "NormalizationTest.txt is not version {version}"
        );

        let mut failures: Vec<String> = Vec::new();
        let mut listed = std::collections::HashSet::new();
        let mut lines = 0;
        let mut checks = 0;
        let mut check = |label: &str, src: &str, got: String, want: &str| {
            checks += 1;
            if got != want {
                failures.push(format!("{label} of {src}: got {got:?}, want {want:?}"));
            }
        };
        for line in text.lines() {
            let data = line.split('#').next().unwrap_or("").trim();
            if data.is_empty() || data.starts_with('@') {
                continue;
            }
            let cols: Vec<&str> = data.split(';').take(5).collect();
            if cols.len() != 5 {
                continue;
            }
            for col in &cols {
                for h in col.split_whitespace() {
                    listed.insert(u32::from_str_radix(h, 16).expect("hex"));
                }
            }
            lines += 1;
            let [c1, c2, c3, c4, c5] = [0, 1, 2, 3, 4].map(|i| cps_to_string(cols[i]));
            let src = cols[0];
            let nfc = |s: &str| nf(s, Form::Nfc);
            let nfd = |s: &str| nf(s, Form::Nfd);
            // NFC: c2 == toNFC(c1) == toNFC(c2) == toNFC(c3); c4 == toNFC(c4) == toNFC(c5)
            check("NFC c2", src, nfc(&c1), &c2);
            check("NFC c2", src, nfc(&c2), &c2);
            check("NFC c2", src, nfc(&c3), &c2);
            check("NFC c4", src, nfc(&c4), &c4);
            check("NFC c4", src, nfc(&c5), &c4);
            // NFD: c3 == toNFD(c1) == toNFD(c2) == toNFD(c3); c5 == toNFD(c4) == toNFD(c5)
            check("NFD c3", src, nfd(&c1), &c3);
            check("NFD c3", src, nfd(&c2), &c3);
            check("NFD c3", src, nfd(&c3), &c3);
            check("NFD c5", src, nfd(&c4), &c5);
            check("NFD c5", src, nfd(&c5), &c5);
            // NFKC: c4 == toNFKC(c1..c5); NFKD: c5 == toNFKD(c1..c5)
            for c in [&c1, &c2, &c3, &c4, &c5] {
                check("NFKC c4", src, nf(c, Form::Nfkc), &c4);
                check("NFKD c5", src, nf(c, Form::Nfkd), &c5);
            }
        }

        // Part 2: an assigned code point the file does not list is unchanged
        let data = std::fs::read_to_string(format!("{dir}/UnicodeData.txt"))
            .expect("UnicodeData.txt in .cache");
        let mut assigned = 0;
        let mut range_start = 0;
        for line in data.lines() {
            let f: Vec<&str> = line.split(';').collect();
            let cp = u32::from_str_radix(f[0], 16).expect("hex");
            let range = if f[1].ends_with(", First>") {
                range_start = cp;
                continue;
            } else if f[1].ends_with(", Last>") {
                range_start..=cp
            } else {
                cp..=cp
            };
            for cp in range {
                if (0xD800..0xE000).contains(&cp) || listed.contains(&cp) {
                    continue;
                }
                assigned += 1;
                let s = char::from_u32(cp).expect("scalar").to_string();
                for form in [Form::Nfc, Form::Nfd, Form::Nfkc, Form::Nfkd] {
                    checks += 1;
                    if nf(&s, form) != s {
                        failures.push(format!("U+{cp:04X} is not stable under {form:?}"));
                    }
                }
            }
        }

        println!(
            "NormalizationTest {version}: {lines} lines, {checks} checks, \
             {assigned} unlisted assigned code points, {} failures",
            failures.len()
        );
        assert!(
            failures.is_empty(),
            "{} failures, first: {:#?}",
            failures.len(),
            &failures[..failures.len().min(20)]
        );
    }
}
