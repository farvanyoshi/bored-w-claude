//! Date: time values, calendar math, parsing and formatting.
//!
//! Time values are milliseconds since 1970-01-01T00:00:00Z. Calendar
//! conversion uses Howard Hinnant's `days_from_civil`/`civil_from_days`.
//! The local time zone comes from the host (`Host::tz_offset`,
//! `Host::tz_name`); without one, local time is UTC.

use crate::object::*;
use crate::value::*;
use crate::vm::{Call, ErrKind, JsResult, Vm};

const MS_PER_DAY: f64 = 86_400_000.0;
const MAX_TIME: f64 = 8.64e15;

const DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

// ------------------------------------------------------------ calendar

/// Days since 1970-01-01 for a proleptic Gregorian date (month 1..=12).
pub fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// (year, month 1..=12, day) for days since 1970-01-01.
pub fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// MakeDay(year, month 0-based (any), date) → day number.
fn make_day(year: f64, month: f64, date: f64) -> f64 {
    if !year.is_finite() || !month.is_finite() || !date.is_finite() {
        return f64::NAN;
    }
    let (y, m, dt) = (year.trunc(), month.trunc(), date.trunc());
    let ym = y + (m / 12.0).floor();
    if ym.abs() > 400_000.0 {
        return f64::NAN;
    }
    let mn = m.rem_euclid(12.0);
    let day = days_from_civil(ym as i64, mn as i64 + 1, 1) as f64;
    day + dt - 1.0
}

fn make_time(h: f64, m: f64, s: f64, ms: f64) -> f64 {
    if !h.is_finite() || !m.is_finite() || !s.is_finite() || !ms.is_finite() {
        return f64::NAN;
    }
    h.trunc() * 3_600_000.0 + m.trunc() * 60_000.0 + s.trunc() * 1000.0 + ms.trunc()
}

fn make_date(day: f64, time: f64) -> f64 {
    if !day.is_finite() || !time.is_finite() {
        return f64::NAN;
    }
    let tv = day * MS_PER_DAY + time;
    if !tv.is_finite() {
        return f64::NAN;
    }
    tv
}

fn time_clip(t: f64) -> f64 {
    if !t.is_finite() || t.abs() > MAX_TIME {
        f64::NAN
    } else {
        t.trunc() + 0.0
    }
}

/// Broken-down time.
#[derive(Clone, Copy, Debug)]
struct Fields {
    year: i64,
    month: i64, // 0..=11
    day: i64,   // 1..=31
    hour: i64,
    min: i64,
    sec: i64,
    ms: i64,
    weekday: i64,
}

fn fields(t: f64) -> Fields {
    let day = (t / MS_PER_DAY).floor();
    let in_day = t - day * MS_PER_DAY;
    let (y, m, d) = civil_from_days(day as i64);
    let ms = in_day as i64;
    Fields {
        year: y,
        month: m - 1,
        day: d,
        hour: ms / 3_600_000,
        min: ms / 60_000 % 60,
        sec: ms / 1000 % 60,
        ms: ms % 1000,
        weekday: (day as i64 + 4).rem_euclid(7),
    }
}

// ------------------------------------------------------------ time zone

impl Vm {
    /// Local time zone offset in ms for UTC time `t` (local = t + offset).
    fn local_offset(&self, t: f64) -> f64 {
        -(self.host.tz_offset)(t) * 60_000.0
    }

    fn local_time(&self, t: f64) -> f64 {
        t + self.local_offset(t)
    }

    /// UTC(t) for a local time value.
    fn utc_time(&self, local: f64) -> f64 {
        if !local.is_finite() {
            return f64::NAN;
        }
        let guess = local - self.local_offset(local);
        local - self.local_offset(guess)
    }
}

// ------------------------------------------------------------ parsing

fn parse_iso(s: &str) -> Option<(f64, bool)> {
    // returns (time value, needs local→UTC conversion)
    let b = s.as_bytes();
    let mut i = 0;
    let num = |i: &mut usize, n: usize| -> Option<i64> {
        if *i + n > b.len() || !b[*i..*i + n].iter().all(|c| c.is_ascii_digit()) {
            return None;
        }
        let v = std::str::from_utf8(&b[*i..*i + n]).ok()?.parse().ok()?;
        *i += n;
        Some(v)
    };
    let year = match b.first()? {
        b'+' | b'-' => {
            let neg = b[0] == b'-';
            i = 1;
            let y = num(&mut i, 6)?;
            if neg && y == 0 {
                return None;
            }
            if neg {
                -y
            } else {
                y
            }
        }
        _ => num(&mut i, 4)?,
    };
    let (mut month, mut day) = (1, 1);
    if i < b.len() && b[i] == b'-' {
        i += 1;
        month = num(&mut i, 2)?;
        if i < b.len() && b[i] == b'-' {
            i += 1;
            day = num(&mut i, 2)?;
        }
    }
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let (mut h, mut mi, mut sec, mut ms) = (0, 0, 0, 0.0);
    let mut has_time = false;
    let mut offset: Option<i64> = None;
    if i < b.len() && (b[i] == b'T' || b[i] == b't' || b[i] == b' ') {
        i += 1;
        has_time = true;
        h = num(&mut i, 2)?;
        if i >= b.len() || b[i] != b':' {
            return None;
        }
        i += 1;
        mi = num(&mut i, 2)?;
        if i < b.len() && b[i] == b':' {
            i += 1;
            sec = num(&mut i, 2)?;
            if i < b.len() && (b[i] == b'.' || b[i] == b',') {
                i += 1;
                let st = i;
                while i < b.len() && b[i].is_ascii_digit() {
                    i += 1;
                }
                if i == st {
                    return None;
                }
                let mut m = 0u32;
                let mut scale = 100u32;
                for &d in b[st..i].iter().take(3) {
                    m += (d - b'0') as u32 * scale;
                    scale /= 10;
                }
                ms = m as f64;
            }
        }
        if h > 24 || mi > 59 || sec > 59 || (h == 24 && (mi > 0 || sec > 0 || ms > 0.0)) {
            return None;
        }
    }
    if i < b.len() {
        match b[i] {
            b'Z' | b'z' => {
                offset = Some(0);
                i += 1;
            }
            b'+' | b'-' => {
                let sign = if b[i] == b'-' { -1 } else { 1 };
                i += 1;
                let oh = num(&mut i, 2)?;
                if i < b.len() && b[i] == b':' {
                    i += 1;
                }
                let om = num(&mut i, 2)?;
                offset = Some(sign * (oh * 60 + om));
            }
            _ => return None,
        }
    }
    if i != b.len() {
        return None;
    }
    let dayn = make_day(year as f64, (month - 1) as f64, day as f64);
    let t = make_date(dayn, make_time(h as f64, mi as f64, sec as f64, ms));
    match offset {
        Some(o) => Some((t - (o * 60_000) as f64, false)),
        // date-only forms are UTC, date-time forms are local
        None => Some((t, has_time)),
    }
}

/// Lenient parsing of the formats browsers accept besides ISO: the
/// `toString`/`toUTCString` outputs, "March 5, 2024 10:00 PM",
/// "2024/03/05", "03/05/2024 GMT+0100" and similar.
fn parse_loose(s: &str) -> Option<(f64, bool)> {
    let mut year: Option<i64> = None;
    let mut month: Option<i64> = None;
    let mut day: Option<i64> = None;
    let (mut h, mut mi, mut sec, mut ms) = (0i64, 0i64, 0i64, 0i64);
    let mut pm: Option<bool> = None;
    let mut offset: Option<i64> = None;
    let mut has_time = false;
    let mut nums: Vec<i64> = Vec::new();
    let chars: Vec<char> = s.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c == '(' {
            // comment, e.g. "(Central European Standard Time)"
            let mut depth = 0;
            while i < chars.len() {
                if chars[i] == '(' {
                    depth += 1;
                } else if chars[i] == ')' {
                    depth -= 1;
                    if depth == 0 {
                        break;
                    }
                }
                i += 1;
            }
            i += 1;
            continue;
        }
        if c.is_ascii_alphabetic() {
            let st = i;
            while i < chars.len() && (chars[i].is_ascii_alphabetic() || chars[i] == '.') {
                i += 1;
            }
            let w: String = chars[st..i].iter().collect::<String>().to_ascii_lowercase();
            let w = w.trim_end_matches('.');
            if w == "am" || w == "a" || w == "pm" || w == "p" {
                pm = Some(w.starts_with('p'));
            } else if w == "z" || w == "gmt" || w == "utc" || w == "ut" {
                offset = Some(offset.unwrap_or(0));
            } else if w == "t" {
            } else if let Some(m) = MONTHS
                .iter()
                .position(|m| w.len() >= 3 && m.to_ascii_lowercase() == w[..3])
            {
                month = Some(m as i64);
            } else if DAYS
                .iter()
                .any(|d| w.len() >= 3 && d.to_ascii_lowercase() == w[..3])
            {
            } else {
                let o = match w {
                    "est" => Some(-300),
                    "edt" => Some(-240),
                    "cst" => Some(-360),
                    "cdt" => Some(-300),
                    "mst" => Some(-420),
                    "mdt" => Some(-360),
                    "pst" => Some(-480),
                    "pdt" => Some(-420),
                    _ => None,
                }?;
                offset = Some(o);
            }
            continue;
        }
        if (c == '+' || c == '-')
            && offset.is_some()
            && i + 1 < chars.len()
            && chars[i + 1].is_ascii_digit()
        {
            // GMT+0100 / UTC-05:00
            let sign = if c == '-' { -1 } else { 1 };
            i += 1;
            let st = i;
            while i < chars.len() && (chars[i].is_ascii_digit() || chars[i] == ':') {
                i += 1;
            }
            let digits: String = chars[st..i].iter().filter(|c| c.is_ascii_digit()).collect();
            let v: i64 = digits.parse().ok()?;
            let (oh, om) = if digits.len() <= 2 {
                (v, 0)
            } else {
                (v / 100, v % 100)
            };
            offset = Some(sign * (oh * 60 + om));
            continue;
        }
        if (c == '+' || c == '-')
            && i + 1 < chars.len()
            && chars[i + 1].is_ascii_digit()
            && has_time
        {
            // a bare offset after the time: "10:00 +0100", "00:00 +0100"
            offset = Some(0);
            continue;
        }
        if c.is_ascii_digit() {
            let st = i;
            while i < chars.len() && chars[i].is_ascii_digit() {
                i += 1;
            }
            let v: i64 = chars[st..i].iter().collect::<String>().parse().ok()?;
            if i < chars.len() && chars[i] == ':' {
                // time
                has_time = true;
                h = v;
                i += 1;
                let st = i;
                while i < chars.len() && chars[i].is_ascii_digit() {
                    i += 1;
                }
                mi = chars[st..i].iter().collect::<String>().parse().ok()?;
                if i < chars.len() && chars[i] == ':' {
                    i += 1;
                    let st = i;
                    while i < chars.len() && chars[i].is_ascii_digit() {
                        i += 1;
                    }
                    sec = chars[st..i].iter().collect::<String>().parse().ok()?;
                    if i < chars.len() && chars[i] == '.' {
                        i += 1;
                        let st = i;
                        while i < chars.len() && chars[i].is_ascii_digit() {
                            i += 1;
                        }
                        let f: String = chars[st..i].iter().take(3).collect();
                        ms = format!("{f:0<3}").parse().ok()?;
                    }
                }
                continue;
            }
            if i < chars.len()
                && (chars[i] == '/' || chars[i] == '-')
                && i + 1 < chars.len()
                && chars[i + 1].is_ascii_digit()
            {
                // numeric date: Y/M/D or M/D/Y
                let sep = chars[i];
                let mut parts = vec![v];
                let mut lens = vec![i - st];
                while i < chars.len()
                    && chars[i] == sep
                    && i + 1 < chars.len()
                    && chars[i + 1].is_ascii_digit()
                {
                    i += 1;
                    let st = i;
                    while i < chars.len() && chars[i].is_ascii_digit() {
                        i += 1;
                    }
                    parts.push(chars[st..i].iter().collect::<String>().parse().ok()?);
                    lens.push(i - st);
                }
                match parts.len() {
                    3 if lens[0] >= 3 => {
                        year = Some(parts[0]);
                        month = Some(parts[1] - 1);
                        day = Some(parts[2]);
                    }
                    3 => {
                        month = Some(parts[0] - 1);
                        day = Some(parts[1]);
                        year = Some(parts[2]);
                    }
                    2 => {
                        month = Some(parts[0] - 1);
                        day = Some(parts[1]);
                    }
                    _ => return None,
                }
                continue;
            }
            nums.push(v);
            continue;
        }
        i += 1;
    }
    // remaining loose numbers: day and year in either order
    for v in nums {
        if day.is_none()
            && v <= 31
            && (year.is_some() || month.is_some())
            && !(year.is_none() && v > 31)
        {
            day = Some(v);
        } else if year.is_none() {
            year = Some(v);
        } else if day.is_none() {
            day = Some(v);
        } else {
            return None;
        }
    }
    let mut year = year?;
    if (0..50).contains(&year) && year < 100 {
        year += 2000;
    } else if (50..100).contains(&year) {
        year += 1900;
    }
    let month = month.unwrap_or(0);
    let day = day.unwrap_or(1);
    if let Some(p) = pm {
        if h > 12 {
            return None;
        }
        if p && h < 12 {
            h += 12;
        } else if !p && h == 12 {
            h = 0;
        }
    }
    if !(0..12).contains(&month) || !(1..=31).contains(&day) || h > 24 || mi > 59 || sec > 59 {
        return None;
    }
    let t = make_date(
        make_day(year as f64, month as f64, day as f64),
        make_time(h as f64, mi as f64, sec as f64, ms as f64),
    );
    match offset {
        Some(o) => Some((t - (o * 60_000) as f64, false)),
        None => Some((t, true)),
    }
}

fn parse_date(vm: &Vm, s: &str) -> f64 {
    let s = s.trim();
    // "-000000" is not a valid extended year; the loose parser must not accept it either.
    if s.starts_with("-000000") {
        return f64::NAN;
    }
    let r = parse_iso(s).or_else(|| parse_loose(s));
    match r {
        Some((t, true)) => time_clip(vm.utc_time(t)),
        Some((t, false)) => time_clip(t),
        None => f64::NAN,
    }
}

// ------------------------------------------------------------ formatting

fn year_str(y: i64) -> String {
    if y < 0 {
        format!("-{:04}", -y)
    } else {
        format!("{y:04}")
    }
}

fn offset_str(vm: &Vm, t: f64) -> String {
    let off = (vm.local_offset(t) / 60_000.0).round() as i64;
    let (sign, a) = if off < 0 { ('-', -off) } else { ('+', off) };
    format!("GMT{sign}{:02}{:02}", a / 60, a % 60)
}

fn date_part(f: &Fields) -> String {
    format!(
        "{} {} {:02} {}",
        DAYS[f.weekday as usize],
        MONTHS[f.month as usize],
        f.day,
        year_str(f.year)
    )
}

fn time_part(vm: &Vm, t: f64, f: &Fields) -> String {
    let name = (vm.host.tz_name)(t);
    format!(
        "{:02}:{:02}:{:02} {} ({})",
        f.hour,
        f.min,
        f.sec,
        offset_str(vm, t),
        name
    )
}

pub fn iso_string(t: f64) -> String {
    let f = fields(t);
    let y = if (0..=9999).contains(&f.year) {
        format!("{:04}", f.year)
    } else if f.year < 0 {
        format!("-{:06}", -f.year)
    } else {
        format!("+{:06}", f.year)
    };
    format!(
        "{y}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
        f.month + 1,
        f.day,
        f.hour,
        f.min,
        f.sec,
        f.ms
    )
}

fn utc_string(t: f64) -> String {
    let f = fields(t);
    format!(
        "{}, {:02} {} {} {:02}:{:02}:{:02} GMT",
        DAYS[f.weekday as usize],
        f.day,
        MONTHS[f.month as usize],
        year_str(f.year),
        f.hour,
        f.min,
        f.sec
    )
}

fn locale_date(f: &Fields) -> String {
    format!("{}/{}/{}", f.month + 1, f.day, f.year)
}

fn locale_time(f: &Fields) -> String {
    let h12 = if f.hour % 12 == 0 { 12 } else { f.hour % 12 };
    format!(
        "{}:{:02}:{:02} {}",
        h12,
        f.min,
        f.sec,
        if f.hour < 12 { "AM" } else { "PM" }
    )
}

// ------------------------------------------------------------ builtins

fn this_time(vm: &mut Vm, c: &Call) -> Result<f64, Value> {
    if let Value::Obj(o) = &c.this {
        if let Kind::Date(t) = vm.heap.get(*o).kind {
            return Ok(t);
        }
    }
    vm.type_error("this is not a Date object.")
}

fn set_this_time(vm: &mut Vm, c: &Call, t: f64) -> JsResult {
    let t = time_clip(t);
    if let Value::Obj(o) = &c.this {
        if let Kind::Date(v) = &mut vm.heap.get_mut(*o).kind {
            *v = t;
        }
    }
    Ok(Value::Num(t))
}

fn now(vm: &Vm) -> f64 {
    (vm.host.now)().floor()
}

fn date_ctor(vm: &mut Vm, c: &Call) -> JsResult {
    let Some(nt) = c.new_target else {
        let t = now(vm);
        let lt = vm.local_time(t);
        let f = fields(lt);
        return Ok(Value::str(&format!(
            "{} {}",
            date_part(&f),
            time_part(vm, t, &f)
        )));
    };
    let t = match c.args.len() {
        0 => now(vm),
        1 => {
            let v = &c.args[0];
            if let Value::Obj(o) = v {
                if let Kind::Date(t) = vm.heap.get(*o).kind {
                    t
                } else {
                    let p = vm.to_primitive(v, crate::conv::Hint::Default)?;
                    date_from_primitive(vm, &p)?
                }
            } else {
                date_from_primitive(vm, v)?
            }
        }
        _ => {
            let mut n = [f64::NAN, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0];
            for (i, a) in c.args.iter().take(7).enumerate() {
                n[i] = vm.to_number(a)?;
            }
            let mut y = n[0];
            if y.is_finite() && (0.0..=99.0).contains(&y.trunc()) {
                y = 1900.0 + y.trunc();
            }
            let local = make_date(make_day(y, n[1], n[2]), make_time(n[3], n[4], n[5], n[6]));
            vm.utc_time(local)
        }
    };
    let dp = vm.realm.date_proto;
    let proto = vm.proto_from_ctor(nt, dp)?;
    Ok(Value::Obj(
        vm.alloc(Object::new(Some(proto), Kind::Date(time_clip(t)))),
    ))
}

fn date_from_primitive(vm: &mut Vm, v: &Value) -> Result<f64, Value> {
    if let Value::Str(s) = v {
        return Ok(parse_date(vm, &s.to_rust()));
    }
    Ok(time_clip(vm.to_number(v)?))
}

fn date_now(vm: &mut Vm, _c: &Call) -> JsResult {
    Ok(Value::Num(now(vm)))
}

fn date_parse(vm: &mut Vm, c: &Call) -> JsResult {
    let s = vm.to_string(&c.arg(0))?;
    Ok(Value::Num(parse_date(vm, &s.to_rust())))
}

fn date_utc(vm: &mut Vm, c: &Call) -> JsResult {
    let mut n = [f64::NAN, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0];
    for (i, a) in c.args.iter().take(7).enumerate() {
        n[i] = vm.to_number(a)?;
    }
    let mut y = n[0];
    if y.is_finite() && (0.0..=99.0).contains(&y.trunc()) {
        y = 1900.0 + y.trunc();
    }
    Ok(Value::Num(time_clip(make_date(
        make_day(y, n[1], n[2]),
        make_time(n[3], n[4], n[5], n[6]),
    ))))
}

/// The getters: data selects the field and local/UTC.
fn getter(vm: &mut Vm, c: &Call) -> JsResult {
    let t = this_time(vm, c)?;
    let which = native_data(vm, c);
    if t.is_nan() {
        return Ok(Value::Num(f64::NAN));
    }
    let utc = which >= 100;
    let field = which % 100;
    if field == 9 {
        return Ok(Value::Num(t));
    }
    if field == 10 {
        return Ok(Value::Num((vm.host.tz_offset)(t)));
    }
    let f = fields(if utc { t } else { vm.local_time(t) });
    Ok(Value::Num(match field {
        0 => f.year,
        1 => f.month,
        2 => f.day,
        3 => f.weekday,
        4 => f.hour,
        5 => f.min,
        6 => f.sec,
        7 => f.ms,
        8 => f.year - 1900,
        _ => 0,
    } as f64))
}

fn native_data(vm: &Vm, c: &Call) -> u32 {
    match &vm.heap.get(c.callee).kind {
        Kind::Native(n) => match n.data {
            Value::Num(x) => x as u32,
            _ => 0,
        },
        _ => 0,
    }
}

/// The setters: data = field index (0 year … 6 ms) + 100 for UTC.
fn setter(vm: &mut Vm, c: &Call) -> JsResult {
    let t = this_time(vm, c)?;
    let which = native_data(vm, c);
    let utc = which >= 100;
    let field = which % 100;
    let mut args = Vec::with_capacity(4);
    for a in c.args.iter().take(4) {
        args.push(vm.to_number(a)?);
    }
    if args.is_empty() {
        args.push(f64::NAN);
    }
    let base = if t.is_nan() {
        if field == 0 || field == 8 {
            0.0
        } else {
            return Ok(Value::Num(f64::NAN));
        }
    } else if utc {
        t
    } else {
        vm.local_time(t)
    };
    let f = fields(base);
    let mut v = [
        f.year as f64,
        f.month as f64,
        f.day as f64,
        f.hour as f64,
        f.min as f64,
        f.sec as f64,
        f.ms as f64,
    ];
    if field == 8 {
        // setYear (Annex B)
        let y = args[0];
        if y.is_nan() {
            return set_this_time(vm, c, f64::NAN);
        }
        let yi = y.trunc();
        v[0] = if (0.0..=99.0).contains(&yi) {
            1900.0 + yi
        } else {
            yi
        };
    } else {
        // setFullYear takes (y, m, d), setMonth (m, d), setHours (h, m, s, ms)…
        let start = field as usize;
        let max = match field {
            0 => 3,
            1 => 2,
            2 => 1,
            3 => 4,
            4 => 3,
            5 => 2,
            _ => 1,
        };
        let slot = |f: u32| -> usize {
            match f {
                0 => 0,
                1 => 1,
                2 => 2,
                3 => 3,
                4 => 4,
                5 => 5,
                _ => 6,
            }
        };
        for (k, a) in args.iter().take(max).enumerate() {
            v[slot(start as u32) + k] = *a;
        }
    }
    let nt = make_date(
        make_day(v[0], v[1], v[2]),
        make_time(v[3], v[4], v[5], v[6]),
    );
    let nt = if utc { nt } else { vm.utc_time(nt) };
    set_this_time(vm, c, nt)
}

fn set_time(vm: &mut Vm, c: &Call) -> JsResult {
    this_time(vm, c)?;
    let t = vm.to_number(&c.arg(0))?;
    set_this_time(vm, c, t)
}

fn invalid() -> Value {
    Value::str("Invalid Date")
}

fn to_string(vm: &mut Vm, c: &Call) -> JsResult {
    let t = this_time(vm, c)?;
    if t.is_nan() {
        return Ok(invalid());
    }
    let f = fields(vm.local_time(t));
    Ok(Value::str(&format!(
        "{} {}",
        date_part(&f),
        time_part(vm, t, &f)
    )))
}

fn to_date_string(vm: &mut Vm, c: &Call) -> JsResult {
    let t = this_time(vm, c)?;
    if t.is_nan() {
        return Ok(invalid());
    }
    Ok(Value::str(&date_part(&fields(vm.local_time(t)))))
}

fn to_time_string(vm: &mut Vm, c: &Call) -> JsResult {
    let t = this_time(vm, c)?;
    if t.is_nan() {
        return Ok(invalid());
    }
    let f = fields(vm.local_time(t));
    Ok(Value::str(&time_part(vm, t, &f)))
}

fn to_iso_string(vm: &mut Vm, c: &Call) -> JsResult {
    let t = this_time(vm, c)?;
    if t.is_nan() {
        return vm.throw(ErrKind::Range, "Invalid time value");
    }
    Ok(Value::str(&iso_string(t)))
}

fn to_utc_string(vm: &mut Vm, c: &Call) -> JsResult {
    let t = this_time(vm, c)?;
    if t.is_nan() {
        return Ok(invalid());
    }
    Ok(Value::str(&utc_string(t)))
}

/// With a locale or options, `Intl.DateTimeFormat` formats; `kind` is
/// 0 for date and time, 1 for the date, 2 for the time.
fn intl_date(vm: &mut Vm, c: &Call, t: f64, kind: u8) -> Option<JsResult> {
    if c.arg(0).is_undefined() && c.arg(1).is_undefined() {
        return None;
    }
    let args = [Value::Num(t), c.arg(0), c.arg(1), Value::Num(kind.into())];
    Some(super::intl::delegate(vm, "date", &args))
}

fn to_locale_string(vm: &mut Vm, c: &Call) -> JsResult {
    let t = this_time(vm, c)?;
    if t.is_nan() {
        return Ok(invalid());
    }
    if let Some(r) = intl_date(vm, c, t, 0) {
        return r;
    }
    let f = fields(vm.local_time(t));
    Ok(Value::str(&format!(
        "{}, {}",
        locale_date(&f),
        locale_time(&f)
    )))
}

fn to_locale_date_string(vm: &mut Vm, c: &Call) -> JsResult {
    let t = this_time(vm, c)?;
    if t.is_nan() {
        return Ok(invalid());
    }
    if let Some(r) = intl_date(vm, c, t, 1) {
        return r;
    }
    Ok(Value::str(&locale_date(&fields(vm.local_time(t)))))
}

fn to_locale_time_string(vm: &mut Vm, c: &Call) -> JsResult {
    let t = this_time(vm, c)?;
    if t.is_nan() {
        return Ok(invalid());
    }
    if let Some(r) = intl_date(vm, c, t, 2) {
        return r;
    }
    Ok(Value::str(&locale_time(&fields(vm.local_time(t)))))
}

fn to_json(vm: &mut Vm, c: &Call) -> JsResult {
    let o = Value::Obj(vm.to_object(&c.this)?);
    let tv = vm.to_primitive(&o, crate::conv::Hint::Number)?;
    if let Value::Num(n) = tv {
        if !n.is_finite() {
            return Ok(Value::Null);
        }
    }
    let f = vm.get_str(&o, "toISOString")?;
    vm.call(&f, o, &[])
}

fn value_of(vm: &mut Vm, c: &Call) -> JsResult {
    Ok(Value::Num(this_time(vm, c)?))
}

fn to_primitive(vm: &mut Vm, c: &Call) -> JsResult {
    if !matches!(c.this, Value::Obj(_)) {
        return vm.type_error("Date.prototype[Symbol.toPrimitive] called on non-object");
    }
    let hint = match &c.arg(0) {
        Value::Str(s) if s.eq_str("string") || s.eq_str("default") => crate::conv::Hint::String,
        Value::Str(s) if s.eq_str("number") => crate::conv::Hint::Number,
        _ => return vm.type_error("Invalid hint"),
    };
    let order: [&str; 2] = if matches!(hint, crate::conv::Hint::String) {
        ["toString", "valueOf"]
    } else {
        ["valueOf", "toString"]
    };
    for name in order {
        let f = vm.get_str(&c.this, name)?;
        if vm.is_callable(&f) {
            let r = vm.call(&f, c.this.clone(), &[])?;
            if !matches!(r, Value::Obj(_)) {
                return Ok(r);
            }
        }
    }
    vm.type_error("Cannot convert object to primitive value")
}

pub fn install(vm: &mut Vm) {
    let dp = vm.realm.date_proto;
    let ctor = vm.make_ctor("Date", 7, date_ctor, dp);
    vm.method(ctor, "now", 0, date_now);
    vm.method(ctor, "parse", 1, date_parse);
    vm.method(ctor, "UTC", 7, date_utc);
    let getters: [(&str, u32); 19] = [
        ("getFullYear", 0),
        ("getMonth", 1),
        ("getDate", 2),
        ("getDay", 3),
        ("getHours", 4),
        ("getMinutes", 5),
        ("getSeconds", 6),
        ("getMilliseconds", 7),
        ("getYear", 8),
        ("getTime", 9),
        ("getTimezoneOffset", 10),
        ("getUTCFullYear", 100),
        ("getUTCMonth", 101),
        ("getUTCDate", 102),
        ("getUTCDay", 103),
        ("getUTCHours", 104),
        ("getUTCMinutes", 105),
        ("getUTCSeconds", 106),
        ("getUTCMilliseconds", 107),
    ];
    for (name, which) in getters {
        let f = vm.native_with_data(name, 0, getter, Value::Num(which as f64));
        vm.heap.get_mut(dp).props.insert(
            PropKey::Str(JsStr::new(name)),
            Prop::data(Value::Obj(f), WC),
        );
    }
    let setters: [(&str, u32, u32); 15] = [
        ("setFullYear", 0, 3),
        ("setMonth", 1, 2),
        ("setDate", 2, 1),
        ("setHours", 3, 4),
        ("setMinutes", 4, 3),
        ("setSeconds", 5, 2),
        ("setMilliseconds", 6, 1),
        ("setYear", 8, 1),
        ("setUTCFullYear", 100, 3),
        ("setUTCMonth", 101, 2),
        ("setUTCDate", 102, 1),
        ("setUTCHours", 103, 4),
        ("setUTCMinutes", 104, 3),
        ("setUTCSeconds", 105, 2),
        ("setUTCMilliseconds", 106, 1),
    ];
    for (name, which, len) in setters {
        let f = vm.native_with_data(name, len, setter, Value::Num(which as f64));
        vm.heap.get_mut(dp).props.insert(
            PropKey::Str(JsStr::new(name)),
            Prop::data(Value::Obj(f), WC),
        );
    }
    vm.method(dp, "setTime", 1, set_time);
    vm.method(dp, "toString", 0, to_string);
    vm.method(dp, "toDateString", 0, to_date_string);
    vm.method(dp, "toTimeString", 0, to_time_string);
    vm.method(dp, "toISOString", 0, to_iso_string);
    let utc = vm.method(dp, "toUTCString", 0, to_utc_string);
    vm.heap.get_mut(dp).props.insert(
        PropKey::Str(JsStr::new("toGMTString")),
        Prop::data(Value::Obj(utc), WC),
    );
    vm.method(dp, "toLocaleString", 0, to_locale_string);
    vm.method(dp, "toLocaleDateString", 0, to_locale_date_string);
    vm.method(dp, "toLocaleTimeString", 0, to_locale_time_string);
    vm.method(dp, "toJSON", 1, to_json);
    vm.method(dp, "valueOf", 0, value_of);
    let tp = vm.sym.to_primitive.clone();
    let f = vm.method_sym(dp, tp.clone(), "[Symbol.toPrimitive]", 1, to_primitive);
    let _ = f;
    if let Some(p) = vm.heap.get_mut(dp).props.get_mut(&PropKey::Sym(tp)) {
        p.flags = CONFIGURABLE;
    }
    let g = vm.global;
    vm.hidden(g, "Date", Value::Obj(ctor));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn civil_round_trip() {
        for &(y, m, d) in &[
            (1970, 1, 1),
            (2000, 2, 29),
            (1969, 12, 31),
            (-1, 3, 1),
            (275760, 9, 13),
            (1600, 1, 1),
        ] {
            let z = days_from_civil(y, m, d);
            assert_eq!(civil_from_days(z), (y, m, d));
        }
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        assert_eq!(days_from_civil(2000, 1, 1), 10957);
    }

    #[test]
    fn iso_parsing() {
        assert_eq!(parse_iso("1970-01-01T00:00:00Z"), Some((0.0, false)));
        assert_eq!(
            parse_iso("2000-01-01").map(|x| x.0),
            Some(946_684_800_000.0)
        );
        assert_eq!(
            parse_iso("2000-01-01T00:00:00.5+01:00").map(|x| x.0),
            Some(946_681_200_500.0)
        );
        assert_eq!(
            parse_iso("2000-01-01T00:00"),
            Some((946_684_800_000.0, true))
        );
        assert_eq!(
            parse_iso("+275760-09-13T00:00:00.000Z").map(|x| x.0),
            Some(8.64e15)
        );
        assert!(parse_iso("2000-13-01").is_none());
        assert!(parse_iso("2000-01-01T25:00").is_none());
    }

    #[test]
    fn loose_parsing() {
        let utc = |s: &str| parse_loose(s).map(|(t, _)| t);
        assert_eq!(utc("Thu, 01 Jan 1970 00:00:00 GMT"), Some(0.0));
        assert_eq!(
            utc("Thu Jan 01 1970 01:00:00 GMT+0100 (Central European Standard Time)"),
            Some(0.0)
        );
        assert_eq!(utc("January 2, 1970 UTC"), Some(86_400_000.0));
        assert_eq!(utc("1970/01/02 00:00 Z"), Some(86_400_000.0));
        assert_eq!(utc("01/02/1970 12:00 AM GMT"), Some(86_400_000.0));
        assert_eq!(
            utc("2 Jan 1970 1:00 pm UTC"),
            Some(86_400_000.0 + 13.0 * 3_600_000.0)
        );
        assert!(parse_loose("hello").is_none());
    }
}
