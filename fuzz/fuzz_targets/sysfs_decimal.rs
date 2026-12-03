//! The sysfs sensors' exact decimal text: the milli-unit conversion for
//! every `i64`, and an IIO scale string times a raw count. Scale parsing
//! never panics, and every product is exact decimal text that
//! `DecimalValue` accepts and that reads back as count times mantissa.
#![no_main]

use libfuzzer_sys::fuzz_target;
use sawbones_reading::DecimalValue;
use sawbones_sysfs_sensors::{milli_to_decimal, Scale};

/// The text's digits, without sign or point, as an integer.
fn digits(text: &str) -> u128 {
    let d: String = text.chars().filter(char::is_ascii_digit).collect();
    d.parse().expect("digits fit a u128")
}

fuzz_target!(|data: &[u8]| {
    // Eight bytes of count, then the scale text.
    let Some((bytes, scale_text)) = data.split_first_chunk::<8>() else {
        return;
    };
    let raw = i64::from_le_bytes(*bytes);

    let milli = milli_to_decimal(raw);
    assert!(DecimalValue::parse(&milli).is_ok(), "a DecimalValue");
    assert_eq!(milli.split_once('.').map(|(_, f)| f.len()), Some(3));
    assert_eq!(digits(&milli), u128::from(raw.unsigned_abs()), "same count");
    assert_eq!(milli.starts_with('-'), raw < 0, "sign");

    let Ok(scale_text) = std::str::from_utf8(scale_text) else {
        return;
    };
    let Ok(scale) = Scale::parse(scale_text) else {
        return;
    };
    let product = scale.times(raw);
    assert!(DecimalValue::parse(&product).is_ok(), "a DecimalValue");
    let mantissa = digits(scale_text);
    assert_eq!(
        digits(&product),
        u128::from(raw.unsigned_abs()) * mantissa,
        "exact product"
    );
    let frac = scale_text.split_once('.').map_or(0, |(_, f)| f.len());
    assert_eq!(
        product.split_once('.').map_or(0, |(_, f)| f.len()),
        frac,
        "every fractional digit of the scale kept"
    );
    assert_eq!(
        product.starts_with('-'),
        raw < 0 && digits(&product) != 0,
        "sign"
    );
});
