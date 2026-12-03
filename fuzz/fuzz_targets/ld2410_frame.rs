//! The LD2410C report parsers: `parse_frame` never panics, and the streaming
//! `Decoder` gives the same items however the same bytes are split into
//! reads. A buffer that `parse_frame` accepts as one frame decodes to
//! exactly that report and nothing else.
#![no_main]

use libfuzzer_sys::fuzz_target;
use sawbones_ld2410::frame::MAX_FRAME_LEN;
use sawbones_ld2410::{parse_frame, Decoder};

fuzz_target!(|data: &[u8]| {
    // The first byte says how many split-size bytes follow (0 to 7). Each
    // split-size byte is one read length, used in turn until the stream ends.
    let Some((&head, rest)) = data.split_first() else {
        return;
    };
    let n_sizes = usize::from(head % 8).min(rest.len());
    let (sizes, stream) = rest.split_at(n_sizes);

    let mut whole = Decoder::new();
    let whole_items = whole.push(stream);
    assert!(whole.buffered_len() <= MAX_FRAME_LEN, "decoder buffer cap");
    assert!(
        whole_items.len() <= stream.len() / 4 + 1,
        "at most one item per four bytes plus one"
    );

    let mut split = Decoder::new();
    let mut split_items = Vec::new();
    let mut at = 0usize;
    let mut i = 0usize;
    while at < stream.len() {
        // A size byte of 0 means a one-byte read; no size bytes, one byte at a time.
        let size = sizes
            .get(i % sizes.len().max(1))
            .map_or(1, |&s| usize::from(s).max(1));
        let end = at.saturating_add(size).min(stream.len());
        split_items.extend(split.push(&stream[at..end]));
        assert!(split.buffered_len() <= MAX_FRAME_LEN, "decoder buffer cap");
        at = end;
        i += 1;
    }
    assert_eq!(whole_items, split_items, "same items for any split");
    assert_eq!(whole.buffered_len(), split.buffered_len(), "same tail held");
    assert_eq!(
        whole.discarded_bytes(),
        split.discarded_bytes(),
        "same junk count"
    );

    if let Ok(report) = parse_frame(stream) {
        assert_eq!(report.raw(), stream, "a report keeps its raw frame");
        assert_eq!(whole_items, vec![Ok(report)], "one frame, one report");
        assert_eq!(whole.buffered_len(), 0, "nothing held after a whole frame");
    }
});
