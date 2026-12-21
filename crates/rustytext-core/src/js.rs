//! JavaScript value semantics that the Rust port must reproduce.
//!
//! These helpers exist so that behaviour compared against the TypeScript
//! reference (rust-anything recorded cases) does not diverge on JS quirks:
//! - `String.prototype.trim()` whitespace set (includes U+FEFF, excludes U+0085)
//! - `Number.prototype.toString()` / template-literal number formatting
//!   (`Infinity`, `NaN`, `-0`, scientific notation thresholds)

/// Characters removed by JS `String.prototype.trim()`:
/// WhiteSpace + LineTerminator as defined by ECMAScript.
fn is_js_whitespace(c: char) -> bool {
    matches!(
        c,
        '\u{0009}'..='\u{000D}'
            | '\u{0020}'
            | '\u{00A0}'
            | '\u{1680}'
            | '\u{2000}'..='\u{200A}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{202F}'
            | '\u{205F}'
            | '\u{3000}'
            | '\u{FEFF}'
    )
}

/// JS `String.prototype.trim()`.
///
/// Differs from `str::trim()` on two code points:
/// - U+FEFF (BOM) is whitespace in JS but not in Unicode `White_Space`;
/// - U+0085 (NEL) is Unicode whitespace but not JS whitespace.
pub fn js_trim(s: &str) -> &str {
    s.trim_matches(is_js_whitespace)
}

/// JS `String.prototype.trimStart()`.
pub fn js_trim_start(s: &str) -> &str {
    s.trim_start_matches(is_js_whitespace)
}

/// JS `String.prototype.trimEnd()`.
pub fn js_trim_end(s: &str) -> &str {
    s.trim_end_matches(is_js_whitespace)
}

/// JS `String(n)` / template-literal number formatting.
///
/// Follows ECMAScript `Number::toString(10)`: `NaN`, `Infinity`, `-Infinity`,
/// `0` for `-0`, fixed notation for 1e-6 <= |x| < 1e21 and scientific notation
/// (with explicit `+`/`-` exponent) outside that range, using the shortest
/// decimal digits that round-trip.
pub fn js_number_to_string(x: f64) -> String {
    if x.is_nan() {
        return "NaN".into();
    }
    if x.is_infinite() {
        return if x > 0.0 { "Infinity" } else { "-Infinity" }.into();
    }
    if x == 0.0 {
        return "0".into();
    }
    if x.fract() == 0.0 && x.abs() < 9_007_199_254_740_992.0 {
        return (x as i64).to_string();
    }
    let json = serde_json::to_string(&x).unwrap_or_default();
    let (sign, json) = match json.strip_prefix('-') {
        Some(rest) => ("-", rest),
        None => ("", json.as_str()),
    };
    let (mantissa, exponent) = match json.find(['e', 'E']) {
        Some(i) => (&json[..i], json[i + 1..].parse::<i64>().unwrap_or(0)),
        None => (json, 0),
    };
    let (int, frac) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    let all = format!("{int}{frac}");
    let lead = all.len() - all.trim_start_matches('0').len();
    let digits = all[lead..].trim_end_matches('0');
    let k = digits.len() as i64;
    let n = int.len() as i64 - lead as i64 + exponent;
    let mut out = String::with_capacity(digits.len() + 8);
    out.push_str(sign);
    if k <= n && n <= 21 {
        out.push_str(digits);
        out.extend(std::iter::repeat_n('0', (n - k) as usize));
    } else if 0 < n && n <= 21 {
        out.push_str(&digits[..n as usize]);
        out.push('.');
        out.push_str(&digits[n as usize..]);
    } else if -6 < n && n <= 0 {
        out.push_str("0.");
        out.extend(std::iter::repeat_n('0', (-n) as usize));
        out.push_str(digits);
    } else {
        let e = n - 1;
        out.push_str(&digits[..1]);
        if k > 1 {
            out.push('.');
            out.push_str(&digits[1..]);
        }
        out.push('e');
        out.push(if e < 0 { '-' } else { '+' });
        out.push_str(&e.abs().to_string());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn js_trim_matches_ecmascript_whitespace() {
        assert_eq!(js_trim("  a b \t\r\n"), "a b");
        assert_eq!(js_trim("\u{FEFF}bom\u{FEFF}"), "bom");
        assert_eq!(js_trim("\u{00A0}\u{3000}x"), "x");
        // U+0085 is not JS whitespace and must be preserved.
        assert_eq!(js_trim("\u{0085}x"), "\u{0085}x");
        assert_eq!(js_trim("\u{FEFF}   \u{FEFF}"), "");
    }

    #[test]
    fn js_number_to_string_matches_v8() {
        for (x, js) in [
            (0.0, "0"),
            (-0.0, "0"),
            (1.0, "1"),
            (-1.0, "-1"),
            (1000000.0, "1000000"),
            (2147483648.0, "2147483648"),
            (9007199254740992.0, "9007199254740992"),
            (-2.5, "-2.5"),
            (0.5, "0.5"),
            (0.1, "0.1"),
            (0.30000000000000004, "0.30000000000000004"),
            (1e21, "1e+21"),
            (1e-7, "1e-7"),
            (1e-6, "0.000001"),
            (5e-324, "5e-324"),
            (1.7976931348623157e308, "1.7976931348623157e+308"),
            (f64::NAN, "NaN"),
            (f64::INFINITY, "Infinity"),
            (f64::NEG_INFINITY, "-Infinity"),
        ] {
            assert_eq!(js_number_to_string(x), js, "{x:?}");
        }
    }
}
