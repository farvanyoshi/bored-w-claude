//! The little JSON that `bench/baseline.json` needs: an object of objects
//! of non-negative integers. No other shapes are accepted.

use std::collections::BTreeMap;

/// Bench name → counter name → value.
pub type Baseline = BTreeMap<String, BTreeMap<String, u64>>;

/// Write `b` as pretty JSON with sorted keys and a final newline.
pub fn write(b: &Baseline) -> String {
    let mut out = String::from("{\n");
    for (i, (name, counters)) in b.iter().enumerate() {
        out.push_str(&format!("  {}: {{\n", quote(name)));
        for (j, (k, v)) in counters.iter().enumerate() {
            let comma = if j + 1 < counters.len() { "," } else { "" };
            out.push_str(&format!("    {}: {v}{comma}\n", quote(k)));
        }
        out.push_str(if i + 1 < b.len() { "  },\n" } else { "  }\n" });
    }
    out.push_str("}\n");
    out
}

fn quote(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Parse the format [`write()`] produces (whitespace is free).
pub fn parse(src: &str) -> Result<Baseline, String> {
    let mut p = Parser {
        s: src.as_bytes(),
        i: 0,
    };
    let mut out = Baseline::new();
    p.expect(b'{')?;
    if !p.eat(b'}') {
        loop {
            let name = p.string()?;
            p.expect(b':')?;
            let counters = p.counters()?;
            if out.insert(name.clone(), counters).is_some() {
                return Err(format!("duplicate bench {name:?}"));
            }
            if p.eat(b'}') {
                break;
            }
            p.expect(b',')?;
        }
    }
    p.ws();
    if p.i != p.s.len() {
        return Err(p.err("trailing text"));
    }
    Ok(out)
}

struct Parser<'a> {
    s: &'a [u8],
    i: usize,
}

impl Parser<'_> {
    fn err(&self, what: &str) -> String {
        let line = self.s[..self.i.min(self.s.len())]
            .iter()
            .filter(|&&b| b == b'\n')
            .count()
            + 1;
        format!("baseline.json line {line}: {what}")
    }

    fn ws(&mut self) {
        while self.i < self.s.len() && self.s[self.i].is_ascii_whitespace() {
            self.i += 1;
        }
    }

    fn eat(&mut self, c: u8) -> bool {
        self.ws();
        if self.s.get(self.i) == Some(&c) {
            self.i += 1;
            true
        } else {
            false
        }
    }

    fn expect(&mut self, c: u8) -> Result<(), String> {
        if self.eat(c) {
            Ok(())
        } else {
            Err(self.err(&format!("expected '{}'", c as char)))
        }
    }

    fn string(&mut self) -> Result<String, String> {
        self.expect(b'"')?;
        let mut out = Vec::new();
        loop {
            let Some(&c) = self.s.get(self.i) else {
                return Err(self.err("unterminated string"));
            };
            self.i += 1;
            match c {
                b'"' => break,
                b'\\' => {
                    let Some(&e) = self.s.get(self.i) else {
                        return Err(self.err("unterminated escape"));
                    };
                    self.i += 1;
                    match e {
                        b'"' | b'\\' | b'/' => out.push(e),
                        b'n' => out.push(b'\n'),
                        b't' => out.push(b'\t'),
                        b'u' => {
                            let hex = self.s.get(self.i..self.i + 4).unwrap_or(&[]);
                            let hex = std::str::from_utf8(hex).unwrap_or("");
                            let n = u32::from_str_radix(hex, 16)
                                .ok()
                                .and_then(char::from_u32)
                                .ok_or_else(|| self.err("bad \\u escape"))?;
                            self.i += 4;
                            let mut buf = [0u8; 4];
                            out.extend_from_slice(n.encode_utf8(&mut buf).as_bytes());
                        }
                        _ => return Err(self.err("unknown escape")),
                    }
                }
                c => out.push(c),
            }
        }
        String::from_utf8(out).map_err(|_| self.err("string is not UTF-8"))
    }

    fn number(&mut self) -> Result<u64, String> {
        self.ws();
        let start = self.i;
        while self.s.get(self.i).is_some_and(|b| b.is_ascii_digit()) {
            self.i += 1;
        }
        std::str::from_utf8(&self.s[start..self.i])
            .ok()
            .and_then(|t| t.parse().ok())
            .ok_or_else(|| self.err("expected a non-negative integer"))
    }

    fn counters(&mut self) -> Result<BTreeMap<String, u64>, String> {
        let mut out = BTreeMap::new();
        self.expect(b'{')?;
        if self.eat(b'}') {
            return Ok(out);
        }
        loop {
            let k = self.string()?;
            self.expect(b':')?;
            let v = self.number()?;
            if out.insert(k.clone(), v).is_some() {
                return Err(self.err(&format!("duplicate counter {k:?}")));
            }
            if self.eat(b'}') {
                return Ok(out);
            }
            self.expect(b',')?;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let mut b = Baseline::new();
        b.entry("a/b".into()).or_default().insert("x.y".into(), 12);
        b.entry("a/b".into()).or_default().insert("z".into(), 0);
        b.entry("q\"t".into()).or_default();
        let text = write(&b);
        assert_eq!(parse(&text).unwrap(), b);
    }

    #[test]
    fn rejects_bad_input() {
        for bad in [
            "",
            "{",
            "{\"a\": 1}",
            "{\"a\": {\"b\": -1}}",
            "{} x",
            "{\"a\": {\"b\": 1.5}}",
        ] {
            assert!(parse(bad).is_err(), "{bad}");
        }
        assert!(parse("{\"a\":{\"b\":1},\"a\":{}}").is_err());
        assert!(parse(" { } ").unwrap().is_empty());
    }
}
