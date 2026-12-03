//! Exact decimal text from integer milli-units.

/// Writes a count of thousandths as exact decimal text with three places.
///
/// hwmon reports volts as millivolts, amps as milliamps and degrees as
/// millidegrees, always as integers. This turns `5012` into `5.012` and
/// `-250` into `-0.250` with integer arithmetic only, so no float is ever
/// involved. Every `i64` is handled, including `i64::MIN`.
pub fn milli_to_decimal(raw: i64) -> String {
    let magnitude = raw.unsigned_abs();
    let sign = if raw < 0 { "-" } else { "" };
    format!("{sign}{}.{:03}", magnitude / 1000, magnitude % 1000)
}

#[cfg(test)]
mod tests {
    use super::*;
    use sawbones_reading::DecimalValue;

    #[test]
    fn converts_boundary_values_exactly() {
        let cases: [(i64, &str); 13] = [
            (0, "0.000"),
            (1, "0.001"),
            (9, "0.009"),
            (10, "0.010"),
            (999, "0.999"),
            (1000, "1.000"),
            (1001, "1.001"),
            (5012, "5.012"),
            (-1, "-0.001"),
            (-250, "-0.250"),
            (-999, "-0.999"),
            (-1000, "-1.000"),
            (-5012, "-5.012"),
        ];
        for (raw, text) in cases {
            assert_eq!(milli_to_decimal(raw), text, "{raw}");
        }
    }

    #[test]
    fn converts_the_i64_extremes_without_overflow() {
        assert_eq!(milli_to_decimal(i64::MAX), "9223372036854775.807");
        assert_eq!(milli_to_decimal(i64::MIN), "-9223372036854775.808");
    }

    #[test]
    fn every_output_is_a_valid_decimal_value_within_the_length_limit() {
        for raw in [0, 1, -1, 999, -250, i64::MAX, i64::MIN] {
            let text = milli_to_decimal(raw);
            let value = DecimalValue::parse(&text).unwrap();
            assert_eq!(value.text(), text);
        }
    }
}
