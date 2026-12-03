//! The XDM1241 meter's reply parsers: any line gives a value or a typed
//! error, never a panic, and every number accepted comes out as plain
//! decimal text that `DecimalValue` takes back unchanged and that converts
//! to itself again.
#![no_main]

use libfuzzer_sys::fuzz_target;
use sawbones_reading::DecimalValue;
use sawbones_xdm1241::number::MAX_NUMBER_BYTES;
use sawbones_xdm1241::protocol::MAX_IDN_FIELD_BYTES;
use sawbones_xdm1241::{
    parse_ack, parse_auto, parse_function, parse_idn, parse_measurement, parse_range, parse_rate,
    scientific_to_plain, Function, Measurement,
};

/// A plain decimal the converter produced must survive both round trips.
fn check_plain(value: &DecimalValue) {
    let text = value.text();
    let again = DecimalValue::parse(text).expect("converter output is a DecimalValue");
    assert_eq!(&again, value, "DecimalValue round trip");
    assert!(
        !text.contains(['e', 'E', '+']),
        "plain text has no exponent and no plus sign"
    );
    if text.len() <= MAX_NUMBER_BYTES {
        let twice = scientific_to_plain(text.as_bytes()).expect("plain text converts again");
        assert_eq!(&twice, value, "conversion is idempotent");
    }
}

fuzz_target!(|data: &[u8]| {
    if let Ok(value) = scientific_to_plain(data) {
        check_plain(&value);
    }
    if let Ok(Measurement::Value(value)) = parse_measurement(data) {
        check_plain(&value);
    }
    if let Ok(idn) = parse_idn(data) {
        // Each field is capped, and the model and serial are never empty.
        for field in [&idn.vendor, &idn.model, &idn.serial, &idn.firmware] {
            assert!(field.len() <= MAX_IDN_FIELD_BYTES, "identity field cap");
        }
        assert!(
            !idn.model.is_empty() && !idn.serial.is_empty(),
            "identity fields"
        );
    }
    let _ = parse_function(data);
    let _ = parse_ack(data);
    let _ = parse_auto(data);
    let _ = parse_rate(data);
    for function in Function::ALL {
        if let Some(range) = parse_range(data, function) {
            assert!(
                function.ranges().contains(&range),
                "a parsed range belongs to its function"
            );
        }
    }
});
