//! The Pinecil bulk telemetry decoder: any bytes decode or give a typed
//! error, never a panic. A record that decodes is exactly 56 bytes and
//! encodes back to the same bytes, and every text view of it is plain
//! decimal text.
#![no_main]

use libfuzzer_sys::fuzz_target;
use sawbones_pinecil::{parse_bulk, x10_text, BULK_LEN};
use sawbones_reading::DecimalValue;

fn plain(text: &str) {
    assert!(
        DecimalValue::parse(text).is_ok(),
        "text view is a DecimalValue"
    );
}

fuzz_target!(|data: &[u8]| {
    let Ok(bulk) = parse_bulk(data) else {
        assert!(data.len() != BULK_LEN, "every 56-byte record decodes");
        return;
    };
    assert_eq!(data.len(), BULK_LEN);
    assert_eq!(&bulk.to_bytes()[..], data, "bulk round trip");
    assert_eq!(bulk.power_source().raw(), bulk.power_source_raw);
    assert_eq!(bulk.operating_mode().raw(), bulk.operating_mode_raw);
    for text in [
        bulk.tip_temp_c_text(),
        bulk.setpoint_c_text(),
        bulk.input_volts_text(),
        bulk.handle_temp_c_text(),
        bulk.tip_resistance_ohms_text(),
        bulk.est_watts_text(),
        bulk.uptime_s_text(),
        bulk.last_movement_s_text(),
        bulk.max_tip_temp_c_text(),
        bulk.raw_tip_microvolts_text(),
        x10_text(bulk.hall_sensor),
    ] {
        plain(&text);
    }
});
