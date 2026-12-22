//! The slices of JavaScript semantics the canonical indexer's validation
//! leans on: `JSON.parse`, `Number(string)`, `BigInt(string)`, `String.trim`.

pub mod json;

/// ECMA-262 WhiteSpace + LineTerminator, the set `trim`, `Number` and `BigInt` strip.
pub fn is_ws(c: char) -> bool {
    matches!(
        c,
        '\t' | '\n' | '\u{b}' | '\u{c}' | '\r' | ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200a}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202f}'
                | '\u{205f}'
                | '\u{3000}'
                | '\u{feff}'
    )
}

/// `String.prototype.trim`.
pub fn trim(s: &str) -> &str {
    s.trim_matches(is_ws)
}

fn radix_prefix(t: &str) -> Option<(u32, &str)> {
    let b = t.as_bytes();
    if b.len() >= 2 && b[0] == b'0' {
        let radix = match b[1] {
            b'x' | b'X' => 16,
            b'o' | b'O' => 8,
            b'b' | b'B' => 2,
            _ => return None,
        };
        return Some((radix, &t[2..]));
    }
    None
}

/// `BigInt(s)` restricted to the range a mezcal amount accepts.
///
/// `None` covers both a SyntaxError and a value outside `0..=u128::MAX`: the
/// schema rejects either way. Note what JS does accept: surrounding
/// whitespace, a whitespace-only string (0n), a sign on decimals, and
/// hex/octal/binary literals.
pub fn bigint_u128(s: &str) -> Option<u128> {
    let t = trim(s);
    if t.is_empty() {
        return Some(0);
    }
    if let Some((radix, digits)) = radix_prefix(t) {
        if digits.is_empty() {
            return None;
        }
        let mut v: u128 = 0;
        for c in digits.chars() {
            let d = c.to_digit(radix)? as u128;
            v = v.checked_mul(radix as u128)?.checked_add(d)?;
        }
        return Some(v);
    }
    let (negative, digits) = match t.as_bytes()[0] {
        b'-' => (true, &t[1..]),
        b'+' => (false, &t[1..]),
        _ => (false, t),
    };
    if digits.is_empty() || !digits.bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    if negative {
        // -0n is 0n; any other negative is out of range.
        return digits.bytes().all(|c| c == b'0').then_some(0);
    }
    let mut v: u128 = 0;
    for c in digits.bytes() {
        v = v.checked_mul(10)?.checked_add((c - b'0') as u128)?;
    }
    Some(v)
}

/// `Number(s)` (StringToNumber).
pub fn number(s: &str) -> f64 {
    let t = trim(s);
    if t.is_empty() {
        return 0.0;
    }
    if let Some((radix, digits)) = radix_prefix(t) {
        if digits.is_empty() {
            return f64::NAN;
        }
        let mut v = 0f64;
        for c in digits.chars() {
            match c.to_digit(radix) {
                Some(d) => v = v * radix as f64 + d as f64,
                None => return f64::NAN,
            }
        }
        return v;
    }
    let (sign, body) = match t.as_bytes()[0] {
        b'-' => (-1.0, &t[1..]),
        b'+' => (1.0, &t[1..]),
        _ => (1.0, t),
    };
    if body == "Infinity" {
        return sign * f64::INFINITY;
    }
    // StrUnsignedDecimalLiteral: digits [. [digits]] [exp] | . digits [exp]
    let b = body.as_bytes();
    let mut i = 0;
    let int_digits = b.iter().take_while(|c| c.is_ascii_digit()).count();
    i += int_digits;
    let mut frac_digits = 0;
    if b.get(i) == Some(&b'.') {
        i += 1;
        frac_digits = b[i..].iter().take_while(|c| c.is_ascii_digit()).count();
        i += frac_digits;
    }
    if int_digits == 0 && frac_digits == 0 {
        return f64::NAN;
    }
    if matches!(b.get(i), Some(b'e' | b'E')) {
        i += 1;
        if matches!(b.get(i), Some(b'+' | b'-')) {
            i += 1;
        }
        let exp_digits = b[i..].iter().take_while(|c| c.is_ascii_digit()).count();
        if exp_digits == 0 {
            return f64::NAN;
        }
        i += exp_digits;
    }
    if i != b.len() {
        return f64::NAN;
    }
    sign * body.parse::<f64>().unwrap_or(f64::NAN)
}

/// `parseInt(s, radix)`; `None` for NaN. Without a radix a `0x` prefix
/// selects hex, as in JS.
pub fn parse_int(s: &str, radix: Option<u32>) -> Option<f64> {
    let t = s.trim_start_matches(is_ws);
    let (sign, mut t) = match t.as_bytes().first() {
        Some(b'-') => (-1.0, &t[1..]),
        Some(b'+') => (1.0, &t[1..]),
        _ => (1.0, t),
    };
    let mut radix = radix.unwrap_or(0);
    if (radix == 0 || radix == 16) && (t.starts_with("0x") || t.starts_with("0X")) {
        t = &t[2..];
        radix = 16;
    }
    if radix == 0 {
        radix = 10;
    }
    let mut value = 0f64;
    let mut any = false;
    for c in t.chars() {
        match c.to_digit(radix) {
            Some(d) => {
                value = value * radix as f64 + d as f64;
                any = true;
            }
            None => break,
        }
    }
    any.then_some(sign * value)
}

/// `Number.isInteger`.
pub fn is_integer(n: f64) -> bool {
    n.is_finite() && n.fract() == 0.0
}

/// `Number.isSafeInteger`.
pub fn is_safe_integer(n: f64) -> bool {
    is_integer(n) && n.abs() <= 9_007_199_254_740_991.0
}

/// JS `/^\d+:\d+$/`: ASCII digits only, and `$` does not tolerate a trailing newline.
pub fn split_id(s: &str) -> Option<(&str, &str)> {
    let (a, b) = s.split_once(':')?;
    let digits = |x: &str| !x.is_empty() && x.bytes().all(|c| c.is_ascii_digit());
    (digits(a) && digits(b)).then_some((a, b))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bigint() {
        assert_eq!(bigint_u128("100"), Some(100));
        assert_eq!(bigint_u128("  7\n"), Some(7));
        assert_eq!(bigint_u128(" "), Some(0));
        assert_eq!(bigint_u128("+5"), Some(5));
        assert_eq!(bigint_u128("-0"), Some(0));
        assert_eq!(bigint_u128("-1"), None);
        assert_eq!(bigint_u128("0x1F"), Some(31));
        assert_eq!(bigint_u128("0b11"), Some(3));
        assert_eq!(bigint_u128("0o17"), Some(15));
        assert_eq!(bigint_u128("007"), Some(7));
        assert_eq!(bigint_u128("340282366920938463463374607431768211455"), Some(u128::MAX));
        for bad in
            ["340282366920938463463374607431768211456", "1e3", "1.0", "1_0", "0x", "-0x1", "a"]
        {
            assert_eq!(bigint_u128(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn numbers() {
        assert_eq!(number("970"), 970.0);
        assert_eq!(number(" 1e3 "), 1000.0);
        assert_eq!(number("0x10"), 16.0);
        assert_eq!(number("5."), 5.0);
        assert_eq!(number(".5e1"), 5.0);
        assert_eq!(number("-0"), 0.0);
        assert!(number("-0").is_sign_negative());
        assert_eq!(number("Infinity"), f64::INFINITY);
        for bad in ["1,0", "abc", "inf", "nan", "1e", ".", "+-1", "0x", "1 2", "infinity"] {
            assert!(number(bad).is_nan(), "{bad:?}");
        }
    }

    #[test]
    fn parse_ints() {
        assert_eq!(parse_int("12abc", Some(10)), Some(12.0));
        assert_eq!(parse_int("  -7", Some(10)), Some(-7.0));
        assert_eq!(parse_int("0x10", None), Some(16.0));
        assert_eq!(parse_int("0x10", Some(10)), Some(0.0));
        assert_eq!(parse_int("1.9", None), Some(1.0));
        assert_eq!(parse_int("abc", None), None);
        assert_eq!(parse_int("", None), None);
        assert_eq!(parse_int("undefined", Some(10)), None);
    }

    #[test]
    fn ids() {
        assert_eq!(split_id("898778:1"), Some(("898778", "1")));
        for bad in ["1:", ":1", "1:2:3", "1:2\n", " 1:2", "a:1", "1"] {
            assert_eq!(split_id(bad), None, "{bad:?}");
        }
    }
}
