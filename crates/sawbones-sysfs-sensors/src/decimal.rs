//! Exact decimal text from integers, with no floating point anywhere.
//!
//! Kernel drivers report integers (milli-units) and, for IIO accelerometers,
//! an integer count plus a decimal scale string. Everything here is integer
//! arithmetic on `u64` and `u128`, so the text is exact and the same on every
//! machine.

use std::fmt;

/// Why a scale string was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScaleError {
    /// Not of the form `digits` or `digits.digits`.
    NotDecimal,
    /// More than [`Scale::MAX_DIGITS`] digits in total.
    TooLong,
    /// The scale is zero, which would turn every count into a false zero.
    Zero,
}

impl fmt::Display for ScaleError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::NotDecimal => "scale is not a plain unsigned decimal",
            Self::TooLong => "scale has too many digits",
            Self::Zero => "scale is zero",
        })
    }
}

impl std::error::Error for ScaleError {}

/// Formats a signed count of thousandths as decimal text with exactly three
/// decimals: `23456` is `23.456`, `-500` is `-0.500`, `0` is `0.000`.
///
/// Works for every `i64`, including `i64::MIN`.
pub fn milli_to_decimal(milli: i64) -> String {
    let abs = milli.unsigned_abs();
    let sign = if milli < 0 { "-" } else { "" };
    format!("{sign}{}.{:03}", abs / 1000, abs % 1000)
}

/// A positive decimal scale such as `0.019163`, held as an integer mantissa
/// and a count of fractional digits so that multiplying is exact.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Scale {
    mantissa: u64,
    frac_digits: u32,
}

impl Scale {
    /// Most digits (integer plus fractional) accepted in a scale. Keeps the
    /// mantissa inside a `u64` and the product inside a `u128`.
    pub const MAX_DIGITS: usize = 18;

    /// Parses `digits` or `digits.digits`. No sign, no exponent, no spaces:
    /// the IIO core prints scales as fixed decimals (for example
    /// `0.019163`). Trailing zeros are kept, so `0.019163000` keeps nine
    /// fractional digits.
    pub fn parse(text: &str) -> Result<Self, ScaleError> {
        let (int_part, frac_part) = match text.split_once('.') {
            Some((i, f)) => (i, f),
            None => (text, ""),
        };
        let all_digits = |s: &str| s.bytes().all(|b| b.is_ascii_digit());
        if int_part.is_empty()
            || !all_digits(int_part)
            || !all_digits(frac_part)
            || (text.contains('.') && frac_part.is_empty())
        {
            return Err(ScaleError::NotDecimal);
        }
        if int_part.len() + frac_part.len() > Self::MAX_DIGITS {
            return Err(ScaleError::TooLong);
        }
        let mut mantissa: u64 = 0;
        for b in int_part.bytes().chain(frac_part.bytes()) {
            // At most 18 digits, so this cannot overflow a u64.
            mantissa = mantissa * 10 + u64::from(b - b'0');
        }
        if mantissa == 0 {
            return Err(ScaleError::Zero);
        }
        Ok(Self {
            mantissa,
            frac_digits: u32::try_from(frac_part.len()).unwrap_or(0),
        })
    }

    /// `raw` times the scale as exact decimal text, with every fractional
    /// digit of the scale kept: `1000` times `0.019163` is `19.163000`.
    /// A zero count is `0.000000` (no minus sign on zero).
    pub fn times(&self, raw: i64) -> String {
        let product = u128::from(raw.unsigned_abs()) * u128::from(self.mantissa);
        let digits = product.to_string();
        let frac = self.frac_digits as usize;
        let sign = if raw < 0 && product != 0 { "-" } else { "" };
        if frac == 0 {
            return format!("{sign}{digits}");
        }
        // Left-pad so there is at least one integer digit.
        let padded = format!("{digits:0>width$}", width = frac + 1);
        let (int_part, frac_part) = padded.split_at(padded.len() - frac);
        format!("{sign}{int_part}.{frac_part}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn milli_conversion_is_exact_with_three_decimals() {
        for (milli, want) in [
            (0, "0.000"),
            (1, "0.001"),
            (-1, "-0.001"),
            (999, "0.999"),
            (1000, "1.000"),
            (-500, "-0.500"),
            (23456, "23.456"),
            (-45000, "-45.000"),
            (125000, "125.000"),
            (i64::MAX, "9223372036854775.807"),
            (i64::MIN, "-9223372036854775.808"),
        ] {
            assert_eq!(milli_to_decimal(milli), want, "{milli}");
        }
    }

    #[test]
    fn scale_times_count_is_exact() {
        let s = Scale::parse("0.019163").unwrap();
        assert_eq!(s.times(0), "0.000000");
        assert_eq!(s.times(1), "0.019163");
        assert_eq!(s.times(-1), "-0.019163");
        assert_eq!(s.times(1000), "19.163000");
        assert_eq!(s.times(2047), "39.226661");
        assert_eq!(s.times(-2048), "-39.245824");
        assert_eq!(s.times(32767), "627.914021");
        assert_eq!(s.times(-32768), "-627.933184");
    }

    #[test]
    fn the_three_driver_scales_at_the_twelve_bit_extremes() {
        // The kxcjk-1013 driver's table: 0.009582, 0.019163, 0.038326.
        assert_eq!(Scale::parse("0.009582").unwrap().times(2047), "19.614354");
        assert_eq!(Scale::parse("0.009582").unwrap().times(-2048), "-19.623936");
        assert_eq!(Scale::parse("0.038326").unwrap().times(2047), "78.453322");
        assert_eq!(Scale::parse("0.038326").unwrap().times(-2048), "-78.491648");
    }

    #[test]
    fn scale_forms_and_refusals() {
        assert_eq!(Scale::parse("1").unwrap().times(-7), "-7");
        assert_eq!(Scale::parse("2.5").unwrap().times(3), "7.5");
        assert_eq!(Scale::parse("0.5").unwrap().times(1), "0.5");
        assert_eq!(Scale::parse("0.000001").unwrap().times(1), "0.000001");
        assert_eq!(Scale::parse("0.019163000").unwrap().times(1), "0.019163000");
        for bad in [
            "", ".", "1.", ".5", "-0.5", "+0.5", "0.5e1", " 0.5", "0.5 ", "1,5", "0x10", "٣",
            "1.2.3",
        ] {
            assert_eq!(Scale::parse(bad), Err(ScaleError::NotDecimal), "{bad:?}");
        }
        assert_eq!(Scale::parse("0"), Err(ScaleError::Zero));
        assert_eq!(Scale::parse("0.000000"), Err(ScaleError::Zero));
        // Exactly 18 digits is fine, 19 is not.
        assert!(Scale::parse("0.99999999999999999").is_ok());
        assert_eq!(
            Scale::parse("0.9999999999999999999"),
            Err(ScaleError::TooLong)
        );
    }

    #[test]
    fn the_widest_product_fits_and_stays_short() {
        let s = Scale::parse("999999999999999999").unwrap();
        let text = s.times(i64::MIN);
        assert_eq!(text, "-9223372036854775798776627963145224192");
        assert!(text.len() < 64);
    }
}
