//! Exact decimal helpers. No float is parsed, formatted or stored.

use sawbones_reading::DecimalValue;

/// Decimal text for an unsigned integer. A `u64` is at most 20 digits, so
/// this only returns `None` if `DecimalValue` ever tightens its rules.
pub(crate) fn from_u64(n: u64) -> Option<DecimalValue> {
    DecimalValue::parse(&n.to_string()).ok()
}

/// Signed hundredths as decimal text with exactly two places: `-5200` is
/// `"-52.00"`.
pub(crate) fn from_signed_hundredths(h: i64) -> Option<DecimalValue> {
    let sign = if h < 0 { "-" } else { "" };
    let a = h.unsigned_abs();
    DecimalValue::parse(&format!("{sign}{}.{:02}", a / 100, a % 100)).ok()
}

/// Hundredths as decimal text with exactly two places: `1234` is `"12.34"`.
pub(crate) fn from_hundredths(h: u64) -> Option<DecimalValue> {
    DecimalValue::parse(&format!("{}.{:02}", h / 100, h % 100)).ok()
}

/// Rounds a plain non-negative decimal (digits, optional point, optional
/// exponent, as DecimalValue accepts) to whole hundredths, half up, with
/// integer arithmetic only. `None` for a negative number, a number that does
/// not fit `u64` hundredths or an exponent outside 60.
pub(crate) fn to_hundredths(text: &str) -> Option<u64> {
    let bytes = text.as_bytes();
    let (mantissa, exp) = match text.find(['e', 'E']) {
        Some(i) => (&text[..i], text[i + 1..].parse::<i32>().ok()?),
        None => (text, 0),
    };
    if exp.abs() > 60 || bytes.first() == Some(&b'-') {
        return None;
    }
    let mantissa = mantissa.strip_prefix('+').unwrap_or(mantissa);
    let (int_part, frac_part) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    if int_part.is_empty() && frac_part.is_empty() {
        return None;
    }
    if !int_part
        .bytes()
        .chain(frac_part.bytes())
        .all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let digits: String = format!("{int_part}{frac_part}");
    let digits = digits.trim_start_matches('0');
    // value = digits * 10^(exp - frac_len); we want value * 100 rounded.
    let shift = i64::from(exp) - frac_part.len() as i64 + 2;
    if digits.is_empty() {
        return Some(0);
    }
    if shift >= 0 {
        let total = digits.len() as i64 + shift;
        if total > 19 {
            return None;
        }
        let mut s = digits.to_owned();
        s.extend(std::iter::repeat_n('0', shift as usize));
        s.parse().ok()
    } else {
        let drop = (-shift) as usize;
        if drop > digits.len() {
            return Some(0);
        }
        let (head, tail) = digits.split_at(digits.len() - drop);
        let base: u64 = if head.is_empty() {
            0
        } else {
            head.parse().ok()?
        };
        let round_up = tail.as_bytes().first().is_some_and(|d| *d >= b'5');
        base.checked_add(u64::from(round_up))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hundredths_round_half_up() {
        for (text, want) in [
            ("0", 0),
            ("1", 100),
            ("1.00", 100),
            ("1.234", 123),
            ("1.235", 124),
            ("0.005", 1),
            ("0.004", 0),
            ("0.1", 10),
            ("12.5", 1250),
            ("1e1", 1000),
            ("1.5e-1", 15),
            ("123456e-3", 12346),
            ("0.0049999", 0),
            ("100000000000000", 10_000_000_000_000_000),
            (".5", 50),
            ("+2.5", 250),
        ] {
            assert_eq!(to_hundredths(text), Some(want), "{text}");
        }
    }

    #[test]
    fn hundredths_refuse_what_does_not_fit_or_is_not_a_number() {
        for bad in [
            "-1",
            "-0.5",
            "",
            ".",
            "e5",
            "1e99",
            "1e-99x",
            "abc",
            "1.2.3",
            "99999999999999999999",
            "1e30",
        ] {
            assert_eq!(to_hundredths(bad), None, "{bad}");
        }
    }

    #[test]
    fn hundredths_text_has_two_places() {
        assert_eq!(from_hundredths(0).unwrap().text(), "0.00");
        assert_eq!(from_hundredths(5).unwrap().text(), "0.05");
        assert_eq!(from_hundredths(123).unwrap().text(), "1.23");
        assert_eq!(
            from_hundredths(u64::MAX).unwrap().text(),
            "184467440737095516.15"
        );
    }

    #[test]
    fn integers_are_decimal_text() {
        assert_eq!(from_u64(0).unwrap().text(), "0");
        assert_eq!(from_u64(u64::MAX).unwrap().text(), "18446744073709551615");
        assert_eq!(from_signed_hundredths(-5200).unwrap().text(), "-52.00");
        assert_eq!(from_signed_hundredths(-5).unwrap().text(), "-0.05");
        assert_eq!(from_signed_hundredths(5).unwrap().text(), "0.05");
        assert_eq!(from_signed_hundredths(0).unwrap().text(), "0.00");
        assert_eq!(
            from_signed_hundredths(i64::MIN).unwrap().text(),
            "-92233720368547758.08"
        );
    }
}
