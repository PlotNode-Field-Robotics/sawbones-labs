//! The serial capture reader (JSON Lines): any bytes read back as a capture
//! or a typed error, never a panic, and an accepted capture always keeps
//! within the limits it was read with. The reader takes only the canonical
//! form, so writing an accepted capture again gives the same bytes.
#![no_main]

use libfuzzer_sys::fuzz_target;
use sawbones_serial_tap::{Capture, CaptureReader, Limits};

/// The first four bytes choose the limits, small enough that the fuzzer
/// reaches every cap.
fn limits(b: [u8; 4]) -> Limits {
    Limits {
        max_line_bytes: 64 + usize::from(b[0]) * 64,
        max_chunk_bytes: 1 + usize::from(b[1]) * 16,
        max_chunks: u64::from(b[2]),
        max_total_bytes: u64::from(b[3]) * 64,
    }
}

fuzz_target!(|data: &[u8]| {
    let Some((head, file)) = data.split_first_chunk::<4>() else {
        return;
    };
    let limits = limits(*head);

    // Chunk by chunk: the reader stops for good after its first error.
    if let Ok(mut reader) = CaptureReader::new(file, limits) {
        let mut chunks = 0u64;
        let mut total = 0u64;
        let mut last = None;
        loop {
            match reader.next_chunk() {
                Ok(Some(chunk)) => {
                    chunks += 1;
                    total += chunk.bytes.len() as u64;
                    assert!(!chunk.bytes.is_empty(), "no empty chunk");
                    assert!(chunk.bytes.len() <= limits.max_chunk_bytes, "chunk cap");
                    assert!(chunks <= limits.max_chunks, "chunk count cap");
                    assert!(total <= limits.max_total_bytes, "total cap");
                    if let Some(prev) = last {
                        assert!(chunk.received_at >= prev, "time never goes backwards");
                    }
                    last = Some(chunk.received_at);
                }
                Ok(None) => break,
                Err(_) => {
                    assert!(
                        matches!(reader.next_chunk(), Ok(None)),
                        "done after an error"
                    );
                    break;
                }
            }
        }
    }

    // The whole capture at once, then written back.
    if let Ok(capture) = Capture::read_jsonl(file, limits) {
        assert!(
            capture.chunks.len() as u64 <= limits.max_chunks,
            "chunk count cap"
        );
        assert!(capture.total_bytes() <= limits.max_total_bytes, "total cap");
        let written = capture
            .write_jsonl(Vec::new(), limits)
            .expect("an accepted capture writes back under the same limits");
        assert_eq!(written, file, "canonical form round trip");
    }
});
