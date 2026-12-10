//! Helpers that reproduce Ruby's loose type coercions.
//!
//! The original control node was written in Ruby and stored everything in
//! Redis as strings, relying on `String#to_i`, `String#to_f` and `Float#to_s`
//! to read them back.  Messages sent to IRC and JSON served to the dashboard
//! depend on those exact conversions, so they are reproduced here.

use serde_json::Value;

/// Ruby's `String#to_i`: parses an optional sign and leading digits
/// (underscores allowed between digits), ignoring anything after them.
/// Returns 0 when there is no number.  Saturates instead of growing a bignum.
pub fn to_i(s: &str) -> i64 {
    let s = s.trim_start();
    let bytes = s.as_bytes();
    let mut i = 0;
    let mut negative = false;
    if let Some(&c) = bytes.first() {
        if c == b'-' || c == b'+' {
            negative = c == b'-';
            i = 1;
        }
    }
    let mut value: i64 = 0;
    let mut seen_digit = false;
    while i < bytes.len() {
        let c = bytes[i];
        if c.is_ascii_digit() {
            seen_digit = true;
            let d = i64::from(c - b'0');
            value = value.saturating_mul(10).saturating_add(d);
        } else if c == b'_' && seen_digit && bytes.get(i + 1).is_some_and(u8::is_ascii_digit) {
            // Ruby permits single underscores between digits.
        } else {
            break;
        }
        i += 1;
    }
    if negative { -value } else { value }
}

/// `to_i` for an optional string; `nil.to_i` is 0.
pub fn opt_to_i(s: Option<&str>) -> i64 {
    s.map(to_i).unwrap_or(0)
}

/// Ruby's `String#to_f`: parses the longest leading decimal float and
/// returns 0.0 when there is none.  Note that Ruby does not parse
/// `"inf"`/`"+inf"`, so neither do we.
pub fn to_f(s: &str) -> f64 {
    let s = s.trim_start();
    let b = s.as_bytes();
    let mut end = 0;
    let mut i = 0;
    if i < b.len() && (b[i] == b'+' || b[i] == b'-') {
        i += 1;
    }
    let int_start = i;
    while i < b.len() && b[i].is_ascii_digit() {
        i += 1;
    }
    let has_int = i > int_start;
    if has_int {
        end = i;
    }
    if i < b.len() && b[i] == b'.' {
        let frac_start = i + 1;
        let mut j = frac_start;
        while j < b.len() && b[j].is_ascii_digit() {
            j += 1;
        }
        if j > frac_start {
            end = j;
            i = j;
        }
    }
    if end > 0 && i < b.len() && (b[i] == b'e' || b[i] == b'E') {
        let mut j = i + 1;
        if j < b.len() && (b[j] == b'+' || b[j] == b'-') {
            j += 1;
        }
        let exp_start = j;
        while j < b.len() && b[j].is_ascii_digit() {
            j += 1;
        }
        if j > exp_start {
            end = j;
        }
    }
    if end == 0 {
        return 0.0;
    }
    s[..end].parse().unwrap_or(0.0)
}

/// `to_f` for an optional string; `nil.to_f` is 0.0.
pub fn opt_to_f(s: Option<&str>) -> f64 {
    s.map(to_f).unwrap_or(0.0)
}

/// Ruby's `Float#to_s`.
pub fn float_to_s(f: f64) -> String {
    if f.is_nan() {
        return "NaN".into();
    }
    if f.is_infinite() {
        return if f > 0.0 {
            "Infinity".into()
        } else {
            "-Infinity".into()
        };
    }
    let abs = f.abs();
    if abs != 0.0 && !(1e-4..1e16).contains(&abs) {
        // Ruby: 1.0e-05, 1.5e+20
        let formatted = format!("{f:e}");
        let (mantissa, exp) = formatted.split_once('e').expect("exponent");
        let mantissa = if mantissa.contains('.') {
            mantissa.to_string()
        } else {
            format!("{mantissa}.0")
        };
        let exp: i32 = exp.parse().expect("exponent digits");
        let sign = if exp < 0 { '-' } else { '+' };
        return format!("{mantissa}e{sign}{:02}", exp.abs());
    }
    let s = format!("{f}");
    if s.contains('.') { s } else { format!("{s}.0") }
}

/// Ruby's `Float#round(2)` (round half away from zero).
pub fn round2(f: f64) -> f64 {
    (f * 100.0).round() / 100.0
}

/// Ruby truthiness for a JSON value: everything except `nil` and `false`.
pub fn truthy(v: Option<&Value>) -> bool {
    !matches!(v, None | Some(Value::Null) | Some(Value::Bool(false)))
}

/// `#to_i` on a JSON value as Ruby would see it.
pub fn value_to_i(v: Option<&Value>) -> i64 {
    match v {
        Some(Value::Number(n)) => n
            .as_i64()
            .unwrap_or_else(|| n.as_f64().map(|f| f as i64).unwrap_or(0)),
        Some(Value::String(s)) => to_i(s),
        _ => 0,
    }
}

/// `#to_s` (string interpolation) on a JSON value as Ruby would see it.
pub fn value_to_s(v: Option<&Value>) -> String {
    match v {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => match n.as_i64() {
            Some(i) => i.to_string(),
            None => n.as_f64().map(float_to_s).unwrap_or_default(),
        },
        Some(other) => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn to_i_matches_ruby() {
        assert_eq!(to_i("123"), 123);
        assert_eq!(to_i("  -42abc"), -42);
        assert_eq!(to_i("1_000"), 1000);
        assert_eq!(to_i("12.9"), 12);
        assert_eq!(to_i("abc"), 0);
        assert_eq!(to_i(""), 0);
        assert_eq!(to_i("1420000000.123"), 1420000000);
    }

    #[test]
    fn to_f_matches_ruby() {
        assert_eq!(to_f("250"), 250.0);
        assert_eq!(to_f("1.5x"), 1.5);
        assert_eq!(to_f(".5"), 0.5);
        assert_eq!(to_f("1e3"), 1000.0);
        assert_eq!(to_f("+inf"), 0.0);
        assert_eq!(to_f("1."), 1.0);
        assert_eq!(to_f(""), 0.0);
    }

    #[test]
    fn float_to_s_matches_ruby() {
        assert_eq!(float_to_s(250.0), "250.0");
        assert_eq!(float_to_s(10.01), "10.01");
        assert_eq!(float_to_s(0.0), "0.0");
        assert_eq!(float_to_s(1420000000.0), "1420000000.0");
        assert_eq!(float_to_s(0.0001), "0.0001");
        assert_eq!(float_to_s(0.00001), "1.0e-05");
        assert_eq!(float_to_s(1.5e20), "1.5e+20");
        assert_eq!(float_to_s(0.1 + 0.2), "0.30000000000000004");
    }
}
