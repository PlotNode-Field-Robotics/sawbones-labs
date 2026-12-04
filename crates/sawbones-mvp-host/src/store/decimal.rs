//! Exact comparison of two decimal texts, as `DecimalValue` accepts them
//! (`[+-]? digits [. digits] ([eE] [+-]? digits)?`). A double cannot tell
//! `9007199254740992` from `9007199254740993`; this can.

use std::cmp::Ordering;

/// A decimal as sign, significant digits (no leading or trailing zero; empty
/// for zero) and the exponent `e` of `0.DIGITS x 10^e`.
pub(crate) struct Dec {
    neg: bool,
    digits: Vec<u8>,
    exp: i64,
}

pub(crate) fn parse(s: &str) -> Dec {
    let b = s.as_bytes();
    let mut i = 0;
    let mut neg = false;
    if matches!(b.first(), Some(b'+' | b'-')) {
        neg = b[0] == b'-';
        i = 1;
    }
    let mut digits: Vec<u8> = Vec::new();
    let mut int_len = 0usize;
    let mut seen_point = false;
    while i < b.len() && !matches!(b[i], b'e' | b'E') {
        if b[i] == b'.' {
            seen_point = true;
        } else {
            digits.push(b[i] - b'0');
            if !seen_point {
                int_len += 1;
            }
        }
        i += 1;
    }
    let mut exponent: i64 = 0;
    if i < b.len() {
        // The text after the `e`; `DecimalValue` guarantees it is an integer
        // that keeps the whole number finite as a double.
        let t = &s[i + 1..];
        exponent = t.parse::<i64>().unwrap_or(if t.starts_with('-') {
            i64::MIN / 4
        } else {
            i64::MAX / 4
        });
    }
    let lead = digits.iter().take_while(|d| **d == 0).count();
    let point = i64::try_from(int_len).unwrap_or(i64::MAX) - i64::try_from(lead).unwrap_or(0);
    let mut digits: Vec<u8> = digits.split_off(lead);
    while digits.last() == Some(&0) {
        digits.pop();
    }
    Dec {
        neg,
        exp: point.saturating_add(exponent),
        digits,
    }
}

/// Compares two decimal texts by value.
#[cfg(test)]
pub(crate) fn cmp(a: &str, b: &str) -> Ordering {
    cmp_dec(&parse(a), &parse(b))
}

/// Compares two parsed decimals by value.
pub(crate) fn cmp_dec(x: &Dec, y: &Dec) -> Ordering {
    match (x.digits.is_empty(), y.digits.is_empty()) {
        (true, true) => return Ordering::Equal,
        (true, false) => {
            return if y.neg {
                Ordering::Greater
            } else {
                Ordering::Less
            }
        }
        (false, true) => {
            return if x.neg {
                Ordering::Less
            } else {
                Ordering::Greater
            }
        }
        (false, false) => {}
    }
    if x.neg != y.neg {
        return if x.neg {
            Ordering::Less
        } else {
            Ordering::Greater
        };
    }
    let magnitude = x.exp.cmp(&y.exp).then_with(|| x.digits.cmp(&y.digits));
    if x.neg {
        magnitude.reverse()
    } else {
        magnitude
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cmp::Ordering::{Equal, Greater, Less};

    #[test]
    fn what_a_double_cannot_tell_apart() {
        assert_eq!(cmp("9007199254740993", "9007199254740992"), Greater);
        assert_eq!(cmp("9007199254740992", "9007199254740993"), Less);
        assert_eq!(cmp("-9007199254740993", "-9007199254740992"), Less);
        assert_eq!(cmp("0.1000000000000000000001", "0.1"), Greater);
    }

    #[test]
    fn equal_values_in_different_spellings() {
        for (a, b) in [
            ("1e3", "1000"),
            ("1.0", "1"),
            (".5", "0.50"),
            ("-0", "0"),
            ("+0.0e5", "0"),
            ("0012", "12"),
            ("12e-1", "1.2"),
            ("1E+2", "100"),
        ] {
            assert_eq!(cmp(a, b), Equal, "{a} {b}");
            assert_eq!(cmp(b, a), Equal, "{b} {a}");
        }
    }

    #[test]
    fn order_across_signs_sizes_and_exponents() {
        let ascending = [
            "-1e300", "-1000", "-12.5", "-0.001", "0", "0.001", "0.0011", "0.5", "1", "12.5",
            "12.51", "1000", "1e300",
        ];
        for (i, a) in ascending.iter().enumerate() {
            for (j, b) in ascending.iter().enumerate() {
                assert_eq!(cmp(a, b), i.cmp(&j), "{a} {b}");
            }
        }
    }
}
