//! The driver protocol's parsers (#534): frames split from any bytes, in any
//! chunking, give the same frames; every frame decodes as a host or driver
//! message or gives a typed error, and what decodes re-encodes to a message
//! that decodes to the same one; a manifest parses and re-checks or gives a
//! typed error. Never a panic.
#![no_main]

use libfuzzer_sys::fuzz_target;
use sawbones_driver_protocol::{
    decode_body, encode_frame, read_frame_bytes, DriverFrame, FrameBuffer, HostFrame, Manifest,
    MAX_FRAME_BYTES,
};

fn frames(data: &[u8], chunk: usize) -> Vec<Vec<u8>> {
    let mut buf = FrameBuffer::new();
    let mut out = Vec::new();
    for piece in data.chunks(chunk) {
        buf.push(piece);
        loop {
            match buf.next_frame() {
                Ok(Some(body)) => out.push(body),
                Ok(None) => break,
                // The buffer does not advance past a bad prefix: stop here.
                Err(_) => return out,
            }
        }
    }
    out
}

fuzz_target!(|data: &[u8]| {
    let chunk = data.first().map_or(1, |b| usize::from(*b) % 7 + 1);
    let whole = frames(data, data.len().max(1));
    let split = frames(data, chunk);
    assert_eq!(whole, split, "chunking must not change the frames");
    assert!(whole.iter().all(|f| !f.is_empty() && f.len() <= MAX_FRAME_BYTES));

    // The stream reader agrees with the buffer about the first frame.
    if let Ok(Some(first)) = read_frame_bytes(&mut &data[..]) {
        assert_eq!(Some(&first), whole.first());
    }

    for body in &whole {
        if let Ok(msg) = decode_body::<DriverFrame>(body) {
            if let Ok(again) = encode_frame(&msg) {
                let back: DriverFrame = decode_body(&again[4..]).expect("re-encoded frame decodes");
                assert_eq!(back, msg, "driver frame round trip");
            }
        }
        if let Ok(msg) = decode_body::<HostFrame>(body) {
            if let Ok(again) = encode_frame(&msg) {
                let back: HostFrame = decode_body(&again[4..]).expect("re-encoded frame decodes");
                assert_eq!(back, msg, "host frame round trip");
            }
        }
    }

    // A manifest that parses has passed every rule, and each write frame
    // that renders also parses back to the same slot values.
    if let Ok(m) = Manifest::parse(data) {
        assert!(m.validate().is_ok());
        for w in &m.writes {
            let args: Vec<String> = Vec::new();
            if let Ok(bytes) = w.render(&args) {
                assert_eq!(w.parse(&bytes), Some(args));
            }
        }
    }
});
