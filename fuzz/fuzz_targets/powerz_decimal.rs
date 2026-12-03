//! The KM003C reader's milli-unit conversion: every `i64` gives exact
//! decimal text with three places that `DecimalValue` accepts and that reads
//! back as the same integer count.
#![no_main]

use libfuzzer_sys::fuzz_target;
use sawbones_powerz::milli_to_decimal;
use sawbones_reading::DecimalValue;

fuzz_target!(|data: &[u8]| {
    let Some(bytes) = data.first_chunk::<8>() else {
        return;
    };
    let raw = i64::from_le_bytes(*bytes);
    let text = milli_to_decimal(raw);
    assert!(DecimalValue::parse(&text).is_ok(), "a DecimalValue");
    let (int_part, frac) = text.split_once('.').expect("one decimal point");
    assert_eq!(frac.len(), 3, "three decimal places");
    let back: i128 = format!("{int_part}{frac}").parse().expect("integer digits");
    assert_eq!(back, i128::from(raw), "same count");
});
