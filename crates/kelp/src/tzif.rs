//! UTC offsets of IANA zones, read from the host's TZif files
//! (RFC 8536) under `/usr/share/zoneinfo`. Times after the last
//! transition come from the file's POSIX TZ footer.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

const DIR: &str = "/usr/share/zoneinfo/";

/// A POSIX TZ rule date: `Mm.w.d`, `Jn` (no leap day) or `n` (zero-based).
#[derive(Clone, Copy, Debug)]
enum Day {
    Month(i64, i64, i64),
    Julian(i64),
    Zero(i64),
}

#[derive(Clone, Debug)]
struct Dst {
    off: i64,
    start: (Day, i64),
    end: (Day, i64),
}

#[derive(Debug)]
pub struct Zone {
    /// Transition times (seconds) and the index of each one's type.
    trans: Vec<i64>,
    idx: Vec<usize>,
    /// Offsets (seconds east of UTC) of the types.
    types: Vec<i64>,
    std: i64,
    dst: Option<Dst>,
}

thread_local! {
    static CACHE: RefCell<HashMap<String, Option<Rc<Zone>>>> = RefCell::new(HashMap::new());
}

/// Offset in minutes east of UTC of `name` at `ms` (epoch milliseconds),
/// or `None` for an unknown zone.
pub fn offset_minutes(name: &str, ms: f64) -> Option<i64> {
    let zone = CACHE.with(|c| {
        c.borrow_mut()
            .entry(name.to_owned())
            .or_insert_with(|| load(name).map(Rc::new))
            .clone()
    })?;
    let secs = (ms / 1000.0).floor() as i64;
    Some((zone.offset(secs) as f64 / 60.0).round() as i64)
}

fn load(name: &str) -> Option<Zone> {
    if name.is_empty() || name.starts_with('/') || name.contains("..") || name.contains('\0') {
        return None;
    }
    let bytes = std::fs::read(format!("{DIR}{name}")).ok()?;
    parse(&bytes)
}

fn be(b: &[u8], at: usize, n: usize) -> Option<i64> {
    let s = b.get(at..at + n)?;
    Some(
        s.iter()
            .fold(if s[0] & 0x80 != 0 { -1 } else { 0 }, |acc, &x| {
                (acc << 8) | i64::from(x)
            }),
    )
}

/// The six header counts: isut, isstd, leap, time, type, char.
fn counts(b: &[u8], at: usize) -> Option<[usize; 6]> {
    if b.get(at..at + 4)? != b"TZif" {
        return None;
    }
    let mut out = [0; 6];
    for (i, v) in out.iter_mut().enumerate() {
        *v = be(b, at + 20 + 4 * i, 4)? as usize;
    }
    Some(out)
}

/// Parse one data block of `[isut, isstd, leap, time, type, char]` counts
/// with `w`-byte times. Returns the zone and the block's size in bytes.
fn block(b: &[u8], at: usize, c: [usize; 6], w: usize) -> Option<(Zone, usize)> {
    let [isut, isstd, leap, time, ty, chars] = c;
    let size = time * (w + 1) + ty * 6 + chars + leap * (w + 4) + isstd + isut;
    let mut p = at + 44;
    let mut trans = Vec::with_capacity(time);
    for _ in 0..time {
        trans.push(be(b, p, w)?);
        p += w;
    }
    let mut idx = Vec::with_capacity(time);
    for _ in 0..time {
        let i = *b.get(p)? as usize;
        if i >= ty {
            return None;
        }
        idx.push(i);
        p += 1;
    }
    let mut types = Vec::with_capacity(ty);
    for _ in 0..ty {
        types.push(be(b, p, 4)?);
        p += 6;
    }
    let zone = Zone {
        trans,
        idx,
        types,
        std: 0,
        dst: None,
    };
    Some((zone, size))
}

fn parse(b: &[u8]) -> Option<Zone> {
    let c1 = counts(b, 0)?;
    let (mut zone, size1) = block(b, 0, c1, 4)?;
    let mut footer = "";
    if b[4] >= b'2' {
        let at = 44 + size1;
        let c2 = counts(b, at)?;
        let (z, size2) = block(b, at, c2, 8)?;
        zone = z;
        let tail = b.get(at + 44 + size2..)?;
        let tail = tail.strip_prefix(b"\n")?;
        footer = std::str::from_utf8(tail.split(|&x| x == b'\n').next()?).ok()?;
    }
    if zone.types.is_empty() {
        return None;
    }
    if let Some(rule) = (!footer.is_empty()).then(|| parse_rule(footer)).flatten() {
        zone.std = rule.std;
        zone.dst = rule.dst;
    } else {
        zone.std = zone.types[0];
    }
    Some(zone)
}

impl Zone {
    fn offset(&self, t: i64) -> i64 {
        let last = self.trans.last().copied();
        match (last, &self.dst) {
            (Some(l), Some(_)) if t >= l => self.rule_offset(t),
            (None, Some(_)) => self.rule_offset(t),
            _ => {
                let n = self.trans.partition_point(|&x| x <= t);
                match n.checked_sub(1) {
                    Some(i) => self.types[self.idx[i]],
                    // Before the first transition: the first type.
                    None => self.types.first().copied().unwrap_or(self.std),
                }
            }
        }
    }

    fn rule_offset(&self, t: i64) -> i64 {
        let Some(dst) = &self.dst else {
            return self.std;
        };
        let year = civil_year((t + self.std).div_euclid(86400));
        let start = day_seconds(dst.start, year) - self.std;
        let end = day_seconds(dst.end, year) - dst.off;
        let in_dst = if start < end {
            start <= t && t < end
        } else {
            !(end <= t && t < start)
        };
        if in_dst {
            dst.off
        } else {
            self.std
        }
    }
}

fn day_seconds((day, secs): (Day, i64), year: i64) -> i64 {
    let days = match day {
        Day::Zero(n) => days_from_civil(year, 1, 1) + n,
        Day::Julian(n) => days_from_civil(year, 1, 1) + n - 1 + i64::from(is_leap(year) && n >= 60),
        Day::Month(m, w, d) => {
            let first = days_from_civil(year, m, 1);
            let next = days_from_civil(year + i64::from(m == 12), m % 12 + 1, 1);
            let mut day = first + (d - (first + 4).rem_euclid(7)).rem_euclid(7) + 7 * (w - 1);
            while day >= next {
                day -= 7;
            }
            day
        }
    };
    days * 86400 + secs
}

fn is_leap(y: i64) -> bool {
    y % 4 == 0 && (y % 100 != 0 || y % 400 == 0)
}

/// Days since 1970-01-01 of a proleptic Gregorian date.
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

/// The year of a day number since 1970-01-01.
fn civil_year(z: i64) -> i64 {
    let z = z + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    yoe + era * 400 + i64::from(m <= 2)
}

struct Rule {
    std: i64,
    dst: Option<Dst>,
}

/// Parse a POSIX TZ string such as `EST5EDT,M3.2.0,M11.1.0`.
fn parse_rule(s: &str) -> Option<Rule> {
    let mut p = Tz {
        s: s.as_bytes(),
        i: 0,
    };
    p.name()?;
    let std = -p.time()?;
    if p.done() {
        return Some(Rule { std, dst: None });
    }
    p.name()?;
    let off = if p.done() || p.peek() == Some(b',') {
        std + 3600
    } else {
        -p.time()?
    };
    let (start, end) = if p.done() {
        // No rule given: the US rules.
        ((Day::Month(3, 2, 0), 7200), (Day::Month(11, 1, 0), 7200))
    } else {
        p.eat(b',')?;
        let start = p.rule()?;
        p.eat(b',')?;
        (start, p.rule()?)
    };
    if !p.done() {
        return None;
    }
    Some(Rule {
        std,
        dst: Some(Dst { off, start, end }),
    })
}

struct Tz<'a> {
    s: &'a [u8],
    i: usize,
}

impl Tz<'_> {
    fn done(&self) -> bool {
        self.i >= self.s.len()
    }

    fn peek(&self) -> Option<u8> {
        self.s.get(self.i).copied()
    }

    fn eat(&mut self, c: u8) -> Option<()> {
        (self.peek()? == c).then(|| self.i += 1)
    }

    fn name(&mut self) -> Option<()> {
        if self.peek() == Some(b'<') {
            let end = self.s[self.i..].iter().position(|&c| c == b'>')?;
            self.i += end + 1;
            return Some(());
        }
        let start = self.i;
        while self.peek().is_some_and(|c| c.is_ascii_alphabetic()) {
            self.i += 1;
        }
        (self.i - start >= 3).then_some(())
    }

    fn num(&mut self) -> Option<i64> {
        let start = self.i;
        while self.peek().is_some_and(|c| c.is_ascii_digit()) {
            self.i += 1;
        }
        std::str::from_utf8(&self.s[start..self.i])
            .ok()?
            .parse()
            .ok()
    }

    /// `[+-]hh[:mm[:ss]]` in seconds; the sign is as written.
    fn time(&mut self) -> Option<i64> {
        let sign = match self.peek() {
            Some(b'-') => {
                self.i += 1;
                -1
            }
            Some(b'+') => {
                self.i += 1;
                1
            }
            _ => 1,
        };
        let mut secs = self.num()? * 3600;
        if self.eat(b':').is_some() {
            secs += self.num()? * 60;
            if self.eat(b':').is_some() {
                secs += self.num()?;
            }
        }
        Some(sign * secs)
    }

    fn rule(&mut self) -> Option<(Day, i64)> {
        let day = match self.peek()? {
            b'M' => {
                self.i += 1;
                let m = self.num()?;
                self.eat(b'.')?;
                let w = self.num()?;
                self.eat(b'.')?;
                Day::Month(m, w, self.num()?)
            }
            b'J' => {
                self.i += 1;
                Day::Julian(self.num()?)
            }
            _ => Day::Zero(self.num()?),
        };
        let secs = if self.peek() == Some(b'/') {
            self.i += 1;
            self.time()?
        } else {
            7200
        };
        Some((day, secs))
    }
}
