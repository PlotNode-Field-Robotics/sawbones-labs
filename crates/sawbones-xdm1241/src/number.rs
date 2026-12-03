//! Scientific notation to plain decimal text, exactly and without floats.
//!
//! The meter answers `MEAS1?` in scientific notation, for example
//! `5.0123E+00` or `-2.758856E-05`
//! (<https://kenosinc.github.io/sigrok-mcp-server/devices/owon-xdm1241>).
//! A reading is stored as a [`DecimalValue`], which keeps the exact text and
//! is never a float. This module moves the decimal point as text: every digit
//! the meter sent is kept, so `1.2300E+01` becomes `12.300` and the reading's
//! resolution survives.
//!
//! A hostile exponent such as `1E+999999999` cannot make this allocate: the
//! input is capped at [`MAX_NUMBER_BYTES`], the exponent at
//! [`MAX_EXPONENT`], and the result must fit [`DecimalValue::MAX_BYTES`].

use sawbones_reading::DecimalValue;

/// Longest number text accepted, in bytes.
pub const MAX_NUMBER_BYTES: usize = 64;

/// Largest exponent magnitude accepted. The meter's own readings sit between
/// about `1E-12` and `1E+08`; the SCPI overflow figure `9.9E+37` is inside
/// this bound so it can be recognised as an overload.
pub const MAX_EXPONENT: i32 = 99;

/// Why a number could not be converted. The messages are fixed text: they
/// never repeat the input.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum NumberError {
    /// There was nothing to convert.
    #[error("number is empty")]
    Empty,
    /// The text was longer than [`MAX_NUMBER_BYTES`].
    #[error("number text is too long")]
    TooLong,
    /// The text was not `[+-]digits[.digits][E[+-]digits]`.
    #[error("not a number in scientific or plain notation")]
    NotNumber,
    /// The exponent's magnitude was above [`MAX_EXPONENT`].
    #[error("exponent is out of range")]
    ExponentOutOfRange,
    /// The plain form would be longer than [`DecimalValue::MAX_BYTES`].
    #[error("plain decimal form is too long")]
    ResultTooLong,
}

/// A number parsed from scientific notation, held as digits and a point
/// position. No float anywhere.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SciNumber {
    negative: bool,
    /// ASCII digits, the integer and fraction parts run together.
    digits: Vec<u8>,
    /// Where the decimal point sits, counted in digits from the left of
    /// `digits` (may be negative or past the end).
    point: i32,
}

impl SciNumber {
    /// Parses `[+-]? (digits [. digits?] | . digits) ([eE] [+-]? digits)?`.
    /// No whitespace, no `NaN`, no `inf`, no hex.
    pub fn parse(text: &[u8]) -> Result<Self, NumberError> {
        if text.is_empty() {
            return Err(NumberError::Empty);
        }
        if text.len() > MAX_NUMBER_BYTES {
            return Err(NumberError::TooLong);
        }
        let mut i = 0;
        let negative = match text.first() {
            Some(b'-') => {
                i += 1;
                true
            }
            Some(b'+') => {
                i += 1;
                false
            }
            _ => false,
        };
        let mut digits = Vec::with_capacity(text.len());
        let int_start = i;
        while let Some(&b) = text.get(i) {
            if !b.is_ascii_digit() {
                break;
            }
            digits.push(b);
            i += 1;
        }
        let int_len = i - int_start;
        if text.get(i) == Some(&b'.') {
            i += 1;
            while let Some(&b) = text.get(i) {
                if !b.is_ascii_digit() {
                    break;
                }
                digits.push(b);
                i += 1;
            }
        }
        if digits.is_empty() {
            return Err(NumberError::NotNumber);
        }
        let mut exponent: i32 = 0;
        if matches!(text.get(i), Some(b'e' | b'E')) {
            i += 1;
            let exp_negative = match text.get(i) {
                Some(b'-') => {
                    i += 1;
                    true
                }
                Some(b'+') => {
                    i += 1;
                    false
                }
                _ => false,
            };
            let exp_start = i;
            let mut significant = 0usize;
            while let Some(&b) = text.get(i) {
                if !b.is_ascii_digit() {
                    break;
                }
                if significant > 0 || b != b'0' {
                    significant += 1;
                    // Three significant digits already exceed MAX_EXPONENT;
                    // stop accumulating so the value cannot overflow.
                    if significant > 3 {
                        return Err(NumberError::ExponentOutOfRange);
                    }
                    exponent = exponent * 10 + i32::from(b - b'0');
                }
                i += 1;
            }
            if i == exp_start {
                return Err(NumberError::NotNumber);
            }
            if exponent > MAX_EXPONENT {
                return Err(NumberError::ExponentOutOfRange);
            }
            if exp_negative {
                exponent = -exponent;
            }
        }
        if i != text.len() {
            return Err(NumberError::NotNumber);
        }
        // int_len <= MAX_NUMBER_BYTES, so this cannot overflow.
        let point = i32::try_from(int_len).map_err(|_| NumberError::TooLong)? + exponent;
        Ok(Self {
            negative,
            digits,
            point,
        })
    }

    /// Whether every digit is zero.
    pub fn is_zero(&self) -> bool {
        self.digits.iter().all(|&d| d == b'0')
    }

    /// The power of ten of the leading non-zero digit (`5.0E+00` is 0,
    /// `1E+9` is 9, `0.002` is -3), or `None` for zero.
    pub fn order_of_magnitude(&self) -> Option<i32> {
        let first = self.digits.iter().position(|&d| d != b'0')?;
        let first = i32::try_from(first).ok()?;
        Some(self.point - first - 1)
    }

    /// Whether the number was written with a leading minus sign.
    pub fn is_negative(&self) -> bool {
        self.negative
    }

    /// The number as plain decimal text, every digit kept.
    pub fn to_plain(&self) -> Result<DecimalValue, NumberError> {
        let len = self.digits.len();
        let len_i = i32::try_from(len).map_err(|_| NumberError::TooLong)?;
        let mut int_part: Vec<u8>;
        let frac_part: Vec<u8>;
        if self.point <= 0 {
            // The parse bounds keep -point small (<= MAX_EXPONENT).
            let zeros = usize::try_from(-self.point).map_err(|_| NumberError::ResultTooLong)?;
            int_part = vec![b'0'];
            let mut f = vec![b'0'; zeros];
            f.extend_from_slice(&self.digits);
            frac_part = f;
        } else if self.point < len_i {
            let p = usize::try_from(self.point).map_err(|_| NumberError::ResultTooLong)?;
            int_part = self.digits[..p].to_vec();
            frac_part = self.digits[p..].to_vec();
        } else {
            let p = usize::try_from(self.point).map_err(|_| NumberError::ResultTooLong)?;
            int_part = self.digits.clone();
            int_part.resize(p, b'0');
            frac_part = Vec::new();
        }
        let keep_from = int_part
            .iter()
            .position(|&d| d != b'0')
            .unwrap_or(int_part.len().saturating_sub(1));
        int_part.drain(..keep_from);

        let mut out = String::with_capacity(1 + int_part.len() + 1 + frac_part.len());
        if self.negative {
            out.push('-');
        }
        out.extend(int_part.iter().map(|&b| char::from(b)));
        if !frac_part.is_empty() {
            out.push('.');
            out.extend(frac_part.iter().map(|&b| char::from(b)));
        }
        if out.len() > DecimalValue::MAX_BYTES {
            return Err(NumberError::ResultTooLong);
        }
        DecimalValue::parse(&out).map_err(|_| NumberError::NotNumber)
    }
}

/// Converts a number in scientific (or plain) notation to plain decimal
/// text, keeping every digit: `5.0123E+00` is `5.0123`, `-2.758856E-05` is
/// `-0.00002758856`, `1.2300E+01` is `12.300`. Pure and panic-free.
pub fn scientific_to_plain(text: &[u8]) -> Result<DecimalValue, NumberError> {
    SciNumber::parse(text)?.to_plain()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plain(s: &str) -> Result<String, NumberError> {
        scientific_to_plain(s.as_bytes()).map(|v| v.text().to_owned())
    }

    #[test]
    fn converts_the_shapes_the_meter_sends() {
        for (input, want) in [
            ("5.0123E+00", "5.0123"),
            ("-2.758856E-05", "-0.00002758856"),
            ("1.2300E+01", "12.300"),
            ("1.000E+03", "1000"),
            ("1.0E+03", "1000"),
            ("4.99E+02", "499"),
            ("4.9912E+02", "499.12"),
            ("1E+9", "1000000000"),
            ("+3.3E+00", "3.3"),
            ("0.0E+00", "0.0"),
            ("-0.0000E+00", "-0.0000"),
            ("5", "5"),
            ("5.", "5"),
            (".5", "0.5"),
            ("-.5E1", "-5"),
            ("00012.50", "12.50"),
            ("0.5E+00", "0.5"),
            ("1e-3", "0.001"),
            ("1E-0", "1"),
            ("1E+0000000002", "100"),
            ("123.456E-2", "1.23456"),
            ("123.456E+3", "123456"),
            ("123.456E+5", "12345600"),
        ] {
            assert_eq!(plain(input).as_deref(), Ok(want), "{input}");
        }
    }

    #[test]
    fn the_result_is_a_valid_decimal_value_equal_in_value() {
        for input in ["5.0123E+00", "-2.758856E-05", "9.9E+37", "1E-62"] {
            let v = scientific_to_plain(input.as_bytes()).unwrap();
            let again = DecimalValue::parse(v.text()).unwrap();
            assert_eq!(again, v);
        }
    }

    #[test]
    fn rejects_non_numbers() {
        for bad in [
            "", " ", "NONe", "OK", "nOK", "NaN", "inf", "-", "+", ".", "E5", "1E", "1E+", "1E-",
            "1.2.3", "1,5", "0x10", " 5", "5 ", "5\r", "5\n", "--5", "+-5", "1E+5x", "1e5.0",
            "1E++5", "٣", "5\u{0}",
        ] {
            let got = scientific_to_plain(bad.as_bytes());
            assert!(
                matches!(got, Err(NumberError::NotNumber | NumberError::Empty)),
                "{bad:?} gave {got:?}"
            );
        }
        assert_eq!(
            scientific_to_plain(b"\xff\xfe"),
            Err(NumberError::NotNumber)
        );
    }

    #[test]
    fn exponent_bombs_are_refused_without_allocating() {
        for bomb in [
            "1E+999999999999999999999999",
            "1E-999999999999999999999999",
            "1E+100",
            "1E-100",
            "1E+1000",
            "1E+0001000",
        ] {
            assert_eq!(
                scientific_to_plain(bomb.as_bytes()),
                Err(NumberError::ExponentOutOfRange),
                "{bomb}"
            );
        }
    }

    #[test]
    fn exponent_boundaries() {
        assert!(SciNumber::parse(b"1E+99").is_ok());
        assert!(SciNumber::parse(b"1E-99").is_ok());
        assert!(SciNumber::parse(b"1E+099").is_ok());
        assert_eq!(
            SciNumber::parse(b"1E+100"),
            Err(NumberError::ExponentOutOfRange)
        );
        // 1E+63 is 64 characters as plain text, the most a value may hold.
        assert_eq!(plain("1E+63").unwrap().len(), 64);
        assert_eq!(plain("1E+64"), Err(NumberError::ResultTooLong));
        assert_eq!(plain("-1E+62").unwrap().len(), 64);
        assert_eq!(plain("-1E+63"), Err(NumberError::ResultTooLong));
        // 0. plus 61 zeros plus 1 is 64 characters.
        assert_eq!(plain("1E-62").unwrap().len(), 64);
        assert_eq!(plain("1E-63"), Err(NumberError::ResultTooLong));
        assert_eq!(plain("1E-99"), Err(NumberError::ResultTooLong));
    }

    #[test]
    fn input_length_boundary() {
        let ok = "1".repeat(MAX_NUMBER_BYTES);
        assert!(SciNumber::parse(ok.as_bytes()).is_ok());
        let long = "1".repeat(MAX_NUMBER_BYTES + 1);
        assert_eq!(SciNumber::parse(long.as_bytes()), Err(NumberError::TooLong));
        assert_eq!(SciNumber::parse(b""), Err(NumberError::Empty));
    }

    #[test]
    fn order_of_magnitude() {
        for (input, want) in [
            ("5.0E+00", Some(0)),
            ("1E+9", Some(9)),
            ("9.99E+08", Some(8)),
            ("0.002", Some(-3)),
            ("0012.5", Some(1)),
            ("-1E+9", Some(9)),
            ("9.9E+37", Some(37)),
            ("0.000E+00", None),
            ("0", None),
            ("0.0E+20", None),
        ] {
            let n = SciNumber::parse(input.as_bytes()).unwrap();
            assert_eq!(n.order_of_magnitude(), want, "{input}");
            assert_eq!(n.is_zero(), want.is_none(), "{input}");
        }
        assert!(SciNumber::parse(b"-1").unwrap().is_negative());
        assert!(!SciNumber::parse(b"+1").unwrap().is_negative());
        assert!(!SciNumber::parse(b"1").unwrap().is_negative());
    }

    #[test]
    fn never_panics_on_any_short_input() {
        // Every one- and two-byte input, and a spread of three-byte ones.
        let alphabet = b"0159+-.eE x\r\n\xff";
        for &a in alphabet {
            let _ = scientific_to_plain(&[a]);
            for &b in alphabet {
                let _ = scientific_to_plain(&[a, b]);
                for &c in alphabet {
                    let _ = scientific_to_plain(&[a, b, c]);
                }
            }
        }
    }
}
