//! Number ↔ string conversions with JavaScript's exact rules
//! (Number::toString, toFixed, toPrecision, toExponential, StringToNumber).

/// Shortest round-trip decimal digits and exponent: value = 0.d1d2... × 10^n.
fn shortest(x: f64) -> (Vec<u8>, i32) {
    // Rust's `{:e}` prints the shortest digits that round-trip.
    let s = format!("{:e}", x);
    let (mant, exp) = s.split_once('e').unwrap();
    let digits: Vec<u8> = mant
        .bytes()
        .filter(|b| b.is_ascii_digit())
        .map(|b| b - b'0')
        .collect();
    let e: i32 = exp.parse().unwrap();
    (digits, e + 1)
}

/// Number::toString(x) in base 10.
pub fn to_js_string(x: f64) -> String {
    if x.is_nan() {
        return "NaN".into();
    }
    if x == 0.0 {
        return "0".into();
    }
    if x.is_infinite() {
        return if x > 0.0 {
            "Infinity".into()
        } else {
            "-Infinity".into()
        };
    }
    if x < 0.0 {
        return format!("-{}", to_js_string(-x));
    }
    // fast path for safe integers (exact == shortest)
    if x.fract() == 0.0 && x < 9007199254740992.0 {
        return format!("{}", x as u64);
    }
    let (d, n) = shortest(x);
    let k = d.len() as i32;
    let ds = |v: &[u8]| v.iter().map(|b| (b + b'0') as char).collect::<String>();
    if k <= n && n <= 21 {
        let mut s = ds(&d);
        s.extend(std::iter::repeat('0').take((n - k) as usize));
        s
    } else if 0 < n && n <= 21 {
        format!("{}.{}", ds(&d[..n as usize]), ds(&d[n as usize..]))
    } else if -6 < n && n <= 0 {
        format!("0.{}{}", "0".repeat((-n) as usize), ds(&d))
    } else {
        let e = n - 1;
        let sign = if e >= 0 { '+' } else { '-' };
        if k == 1 {
            format!("{}e{}{}", ds(&d), sign, e.abs())
        } else {
            format!("{}.{}e{}{}", d[0], ds(&d[1..]), sign, e.abs())
        }
    }
}

/// Exact decimal expansion with `frac` fractional digits, rounding the
/// tie case up (JS semantics) instead of to even.
fn fixed_digits(x: f64, frac: usize) -> String {
    let extra = format!("{:.*}", frac + 60, x);
    let (int_part, frac_part) = extra.split_once('.').unwrap_or((&extra, ""));
    let mut digits: Vec<u8> = int_part
        .bytes()
        .chain(frac_part.bytes().take(frac))
        .map(|b| b - b'0')
        .collect();
    let rest = &frac_part.as_bytes()[frac.min(frac_part.len())..];
    let round_up = match rest.first() {
        Some(&c) if c > b'5' => true,
        Some(&b'5') => true, // ties (and anything above) round up
        _ => false,
    };
    if round_up {
        let mut i = digits.len();
        loop {
            if i == 0 {
                digits.insert(0, 1);
                break;
            }
            i -= 1;
            if digits[i] == 9 {
                digits[i] = 0;
            } else {
                digits[i] += 1;
                break;
            }
        }
    }
    let int_len = digits.len() - frac;
    let mut s: String = digits[..int_len]
        .iter()
        .map(|b| (b + b'0') as char)
        .collect();
    if s.is_empty() {
        s.push('0');
    }
    if frac > 0 {
        s.push('.');
        s.extend(digits[int_len..].iter().map(|b| (b + b'0') as char));
    }
    s
}

pub fn to_fixed(x: f64, frac: usize) -> String {
    if x.is_nan() {
        return "NaN".into();
    }
    if x.abs() >= 1e21 {
        return to_js_string(x);
    }
    // x < 0 keeps the sign even when it rounds to zero: (-0.0001).toFixed(2) is "-0.00"
    let s = fixed_digits(x.abs(), frac);
    if x < 0.0 {
        format!("-{s}")
    } else {
        s
    }
}

/// `p` significant digits: (digits, exponent n) with value ≈ 0.d × 10^n.
fn precision_digits(x: f64, p: usize) -> (Vec<u8>, i32) {
    // exponent of the leading digit
    let mut e = x.abs().log10().floor() as i32;
    // correct possible off-by-one of log10
    if 10f64.powi(e) > x.abs() {
        e -= 1;
    }
    if 10f64.powi(e + 1) <= x.abs() {
        e += 1;
    }
    let frac = (p as i32 - 1 - e).max(0) as usize;
    let s = if (p as i32 - 1 - e) >= 0 {
        fixed_digits(x.abs(), frac)
    } else {
        // round to a multiple of 10^(e-p+1)
        let scale = 10f64.powi(e - p as i32 + 1);
        let v = (x.abs() / scale).round() * scale;
        format!("{:.0}", v)
    };
    let mut digits: Vec<u8> = s
        .bytes()
        .filter(|b| b.is_ascii_digit())
        .map(|b| b - b'0')
        .collect();
    // strip leading zeros
    while digits.len() > 1 && digits[0] == 0 {
        digits.remove(0);
    }
    let int_len = s.split('.').next().unwrap().trim_start_matches('0').len() as i32;
    let n = if int_len > 0 {
        int_len
    } else {
        // 0.000ddd
        let f = s.split('.').nth(1).unwrap_or("");
        -(f.bytes().take_while(|b| *b == b'0').count() as i32)
    };
    digits.truncate(p);
    while digits.len() < p {
        digits.push(0);
    }
    (digits, n)
}

pub fn to_precision(x: f64, p: usize) -> String {
    if !x.is_finite() {
        return to_js_string(x);
    }
    if x == 0.0 {
        let mut s = "0".to_string();
        if p > 1 {
            s.push('.');
            s.extend(std::iter::repeat('0').take(p - 1));
        }
        return s;
    }
    let neg = x < 0.0;
    let (d, n) = precision_digits(x, p);
    let e = n - 1;
    let ds = |v: &[u8]| v.iter().map(|b| (b + b'0') as char).collect::<String>();
    let body = if e < -6 || e >= p as i32 {
        let mut s = d[0].to_string();
        if p > 1 {
            s.push('.');
            s.push_str(&ds(&d[1..]));
        }
        format!("{}e{}{}", s, if e >= 0 { '+' } else { '-' }, e.abs())
    } else if e >= 0 {
        let int = ds(&d[..(e + 1) as usize]);
        let frac = ds(&d[(e + 1) as usize..]);
        if frac.is_empty() {
            int
        } else {
            format!("{int}.{frac}")
        }
    } else {
        format!("0.{}{}", "0".repeat((-(e + 1)) as usize), ds(&d))
    };
    if neg {
        format!("-{body}")
    } else {
        body
    }
}

pub fn to_exponential(x: f64, frac: Option<usize>) -> String {
    if !x.is_finite() {
        return to_js_string(x);
    }
    let neg = x < 0.0;
    let ax = x.abs();
    let (d, n) = match frac {
        Some(f) => {
            if ax == 0.0 {
                (vec![0; f + 1], 1)
            } else {
                precision_digits(ax, f + 1)
            }
        }
        None => {
            if ax == 0.0 {
                (vec![0], 1)
            } else {
                shortest(ax)
            }
        }
    };
    let e = if ax == 0.0 { 0 } else { n - 1 };
    let mut s = d[0].to_string();
    if d.len() > 1 {
        s.push('.');
        s.extend(d[1..].iter().map(|b| (b + b'0') as char));
    }
    let body = format!("{}e{}{}", s, if e >= 0 { '+' } else { '-' }, e.abs());
    if neg {
        format!("-{body}")
    } else {
        body
    }
}

/// Number::toString(radix) for radix 2..=36 (V8's algorithm).
pub fn to_radix_string(x: f64, radix: u32) -> String {
    if radix == 10 || !x.is_finite() {
        return to_js_string(x);
    }
    if x == 0.0 {
        return "0".into();
    }
    let neg = x < 0.0;
    let v = x.abs();
    let mut int = v.floor();
    let mut frac = v - int;
    let chars = b"0123456789abcdefghijklmnopqrstuvwxyz";
    let mut frac_digits = String::new();
    // half the distance to the next double, at least the smallest denormal
    let next = f64::from_bits(v.to_bits() + 1);
    let mut delta = (0.5 * (next - v)).max(f64::from_bits(1));
    if frac >= delta {
        loop {
            frac *= radix as f64;
            delta *= radix as f64;
            let digit = frac.floor() as u32;
            frac -= digit as f64;
            let mut digit = digit;
            if frac > 0.5 || (frac == 0.5 && (digit & 1) == 1) {
                if frac + delta > 1.0 {
                    // round up and propagate
                    loop {
                        digit += 1;
                        if digit < radix {
                            frac_digits.push(chars[digit as usize] as char);
                            break;
                        }
                        // carry into previous digits
                        match frac_digits.pop() {
                            Some(c) => {
                                digit = (c as u8 as char).to_digit(36).unwrap();
                            }
                            None => {
                                int += 1.0;
                                break;
                            }
                        }
                    }
                    break;
                }
            }
            frac_digits.push(chars[digit as usize] as char);
            if frac < delta {
                break;
            }
            if frac_digits.len() > 1100 {
                break;
            }
        }
    }
    let mut int_digits = Vec::new();
    if int == 0.0 {
        int_digits.push(b'0');
    }
    while int >= 1.0 {
        let r = (int % radix as f64) as usize;
        int_digits.push(chars[r]);
        int = ((int - r as f64) / radix as f64).floor();
    }
    int_digits.reverse();
    let mut s = String::from_utf8(int_digits).unwrap();
    if !frac_digits.is_empty() {
        s.push('.');
        s.push_str(&frac_digits);
    }
    if neg {
        format!("-{s}")
    } else {
        s
    }
}

pub fn is_js_whitespace(c: char) -> bool {
    matches!(
        c,
        '\t' | '\n' | '\u{0B}' | '\u{0C}' | '\r' | ' ' | '\u{A0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200A}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202F}'
                | '\u{205F}'
                | '\u{3000}'
                | '\u{FEFF}'
    )
}

/// StringToNumber.
pub fn string_to_number(s: &str) -> f64 {
    let t = s.trim_matches(is_js_whitespace);
    if t.is_empty() {
        return 0.0;
    }
    let b = t.as_bytes();
    if b.len() > 2 && b[0] == b'0' {
        let radix = match b[1] {
            b'x' | b'X' => 16,
            b'o' | b'O' => 8,
            b'b' | b'B' => 2,
            _ => 0,
        };
        if radix != 0 {
            let mut v = 0f64;
            for c in t[2..].chars() {
                match c.to_digit(radix) {
                    Some(d) => v = v * radix as f64 + d as f64,
                    None => return f64::NAN,
                }
            }
            return v;
        }
    }
    let (sign, rest) = match t.as_bytes()[0] {
        b'+' => (1.0, &t[1..]),
        b'-' => (-1.0, &t[1..]),
        _ => (1.0, t),
    };
    if rest == "Infinity" {
        return sign * f64::INFINITY;
    }
    // validate StrDecimalLiteral: digits [. digits] [e[+-]digits]
    let rb = rest.as_bytes();
    let mut i = 0;
    let mut digits = 0;
    while i < rb.len() && rb[i].is_ascii_digit() {
        i += 1;
        digits += 1;
    }
    if i < rb.len() && rb[i] == b'.' {
        i += 1;
        while i < rb.len() && rb[i].is_ascii_digit() {
            i += 1;
            digits += 1;
        }
    }
    if digits == 0 {
        return f64::NAN;
    }
    if i < rb.len() && (rb[i] == b'e' || rb[i] == b'E') {
        i += 1;
        if i < rb.len() && (rb[i] == b'+' || rb[i] == b'-') {
            i += 1;
        }
        let s = i;
        while i < rb.len() && rb[i].is_ascii_digit() {
            i += 1;
        }
        if i == s {
            return f64::NAN;
        }
    }
    if i != rb.len() {
        return f64::NAN;
    }
    let mut num = rest.to_string();
    if num.starts_with('.') {
        num.insert(0, '0');
    }
    sign * num.parse::<f64>().unwrap_or(f64::NAN)
}

/// parseFloat: the longest prefix that is a decimal literal.
pub fn parse_float(s: &str) -> f64 {
    let t = s.trim_start_matches(is_js_whitespace);
    let b = t.as_bytes();
    let mut i = 0;
    let mut sign = 1.0;
    if i < b.len() && (b[i] == b'+' || b[i] == b'-') {
        if b[i] == b'-' {
            sign = -1.0;
        }
        i += 1;
    }
    if t[i..].starts_with("Infinity") {
        return sign * f64::INFINITY;
    }
    let start = i;
    let mut digits = 0;
    while i < b.len() && b[i].is_ascii_digit() {
        i += 1;
        digits += 1;
    }
    if i < b.len() && b[i] == b'.' {
        let save = i;
        i += 1;
        let mut fd = 0;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
            fd += 1;
        }
        digits += fd;
        if fd == 0 && digits == 0 {
            i = save;
        }
    }
    if digits == 0 {
        return f64::NAN;
    }
    if i < b.len() && (b[i] == b'e' || b[i] == b'E') {
        let save = i;
        i += 1;
        if i < b.len() && (b[i] == b'+' || b[i] == b'-') {
            i += 1;
        }
        let es = i;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        if i == es {
            i = save;
        }
    }
    let mut num = t[start..i].to_string();
    if num.starts_with('.') {
        num.insert(0, '0');
    }
    if num.ends_with('.') {
        num.pop();
    }
    sign * num.parse::<f64>().unwrap_or(f64::NAN)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn number_to_string() {
        assert_eq!(to_js_string(0.1), "0.1");
        assert_eq!(to_js_string(1e21), "1e+21");
        assert_eq!(
            to_js_string(123456789012345680000.0),
            "123456789012345680000"
        );
        assert_eq!(to_js_string(1e-7), "1e-7");
        assert_eq!(to_js_string(0.000001), "0.000001");
        assert_eq!(to_js_string(-1.5), "-1.5");
        assert_eq!(to_js_string(0.1 + 0.2), "0.30000000000000004");
        assert_eq!(
            to_js_string(1.7976931348623157e308),
            "1.7976931348623157e+308"
        );
        assert_eq!(to_js_string(5e-324), "5e-324");
        assert_eq!(to_js_string(-0.0), "0");
    }

    #[test]
    fn fixed_precision_exponential_radix() {
        assert_eq!(to_fixed(1.005, 2), "1.00");
        assert_eq!(to_fixed(2.5, 0), "3");
        assert_eq!(to_fixed(1.45, 1), "1.4");
        assert_eq!(to_fixed(0.0, 2), "0.00");
        assert_eq!(to_fixed(-1.5, 0), "-2");
        assert_eq!(to_fixed(123.456, 1), "123.5");
        assert_eq!(to_precision(123.456, 4), "123.5");
        assert_eq!(to_precision(0.000123, 2), "0.00012");
        assert_eq!(to_precision(123456.0, 2), "1.2e+5");
        assert_eq!(to_precision(1.0, 3), "1.00");
        assert_eq!(to_exponential(123456.0, Some(2)), "1.23e+5");
        assert_eq!(to_exponential(0.00015, None), "1.5e-4");
        assert_eq!(to_radix_string(255.0, 16), "ff");
        assert_eq!(to_radix_string(-10.0, 2), "-1010");
        assert_eq!(to_radix_string(0.5, 2), "0.1");
        assert_eq!(to_radix_string(3.75, 16), "3.c");
    }

    #[test]
    fn string_to_number_rules() {
        assert_eq!(string_to_number("  12  "), 12.0);
        assert_eq!(string_to_number(""), 0.0);
        assert_eq!(string_to_number("0x1f"), 31.0);
        assert!(string_to_number("12px").is_nan());
        assert!(string_to_number("inf").is_nan());
        assert_eq!(string_to_number("-Infinity"), f64::NEG_INFINITY);
        assert_eq!(string_to_number(".5"), 0.5);
        assert_eq!(string_to_number("5."), 5.0);
        assert_eq!(parse_float("3.14abc"), 3.14);
        assert_eq!(parse_float("  -.5e2x"), -50.0);
        assert!(parse_float("abc").is_nan());
    }
}
