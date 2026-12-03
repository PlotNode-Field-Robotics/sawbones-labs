//! `parse_frame` and `Decoder`, against hand-built and hostile input.

mod common;

use common::*;
use sawbones_ld2410::frame::{MAX_DATA_LEN, MAX_FRAME_LEN};
use sawbones_ld2410::{parse_frame, Decoder, FrameError, TargetState};

fn goods(items: &[Result<sawbones_ld2410::Report, FrameError>]) -> Vec<&sawbones_ld2410::Report> {
    items.iter().filter_map(|r| r.as_ref().ok()).collect()
}

fn errors(items: &[Result<sawbones_ld2410::Report, FrameError>]) -> Vec<FrameError> {
    items
        .iter()
        .filter_map(|r| r.as_ref().err().copied())
        .collect()
}

#[test]
fn vendor_basic_example_decodes_field_by_field() {
    let r = parse_frame(&VENDOR_BASIC).unwrap();
    assert_eq!(r.target_state, TargetState::Stationary);
    assert_eq!(r.moving_distance_cm, 81);
    assert_eq!(r.moving_energy, 0);
    assert_eq!(r.stationary_distance_cm, 0);
    assert_eq!(r.stationary_energy, 59);
    assert_eq!(r.detection_distance_cm, 0);
    assert!(r.gates.is_none());
    assert!(!r.is_engineering());
    assert_eq!(r.raw(), &VENDOR_BASIC[..]);
    assert_eq!(
        r.raw_hex(),
        "F4 F3 F2 F1 0D 00 02 AA 02 51 00 00 00 00 3B 00 00 55 00 F8 F7 F6 F5"
    );
}

#[test]
fn vendor_engineering_example_decodes_field_by_field() {
    let r = parse_frame(&VENDOR_ENGINEERING).unwrap();
    assert_eq!(r.target_state, TargetState::Both);
    assert_eq!(r.moving_distance_cm, 30);
    assert_eq!(r.moving_energy, 60);
    assert_eq!(r.stationary_distance_cm, 0);
    assert_eq!(r.stationary_energy, 57);
    assert_eq!(r.detection_distance_cm, 0);
    let g = r.gates.as_ref().unwrap();
    assert_eq!(g.moving, vec![0x3C, 0x22, 5, 3, 3, 4, 3, 6, 5]);
    assert_eq!(g.stationary, vec![0, 0, 0x39, 0x10, 0x13, 6, 6, 8, 4]);
    assert!(r.is_engineering());
}

#[test]
fn builder_reproduces_the_vendor_basic_bytes() {
    assert_eq!(basic(2, 81, 0, 0, 59, 0), VENDOR_BASIC.to_vec());
}

#[test]
fn builder_reproduces_the_vendor_engineering_bytes() {
    let built = frame(&engineering_data(
        3,
        30,
        60,
        0,
        57,
        0,
        8,
        8,
        &[0x3C, 0x22, 5, 3, 3, 4, 3, 6, 5],
        &[0, 0, 0x39, 0x10, 0x13, 6, 6, 8, 4],
        &[3, 5],
    ));
    assert_eq!(built, VENDOR_ENGINEERING.to_vec());
}

#[test]
fn every_target_state_decodes() {
    for (byte, want) in [
        (0u8, TargetState::None),
        (1, TargetState::Moving),
        (2, TargetState::Stationary),
        (3, TargetState::Both),
    ] {
        let r = parse_frame(&basic(byte, 10, 20, 30, 40, 50)).unwrap();
        assert_eq!(r.target_state, want);
        assert_eq!(r.target_state.has_moving(), byte & 1 == 1);
        assert_eq!(r.target_state.has_stationary(), byte & 2 == 2);
        assert_eq!(r.target_state.is_present(), byte != 0);
    }
}

#[test]
fn target_states_above_three_are_malformed() {
    for byte in [4u8, 5, 6, 0x7F, 0xFF] {
        assert_eq!(
            parse_frame(&basic(byte, 1, 1, 1, 1, 1)),
            Err(FrameError::BadTargetState)
        );
    }
}

#[test]
fn distances_are_little_endian_and_span_the_full_range() {
    let r = parse_frame(&basic(3, 0x0102, 1, 0xFFFF, 2, 0x8000)).unwrap();
    assert_eq!(r.moving_distance_cm, 0x0102);
    assert_eq!(r.stationary_distance_cm, 0xFFFF);
    assert_eq!(r.detection_distance_cm, 0x8000);
}

#[test]
fn energy_boundaries() {
    assert!(parse_frame(&basic(3, 1, 0, 1, 100, 1)).is_ok());
    assert!(parse_frame(&basic(3, 1, 100, 1, 0, 1)).is_ok());
    assert_eq!(
        parse_frame(&basic(3, 1, 101, 1, 0, 1)),
        Err(FrameError::EnergyOutOfRange)
    );
    assert_eq!(
        parse_frame(&basic(3, 1, 0, 1, 101, 1)),
        Err(FrameError::EnergyOutOfRange)
    );
    assert_eq!(
        parse_frame(&basic(3, 1, 255, 1, 0, 1)),
        Err(FrameError::EnergyOutOfRange)
    );
}

#[test]
fn gate_energy_boundaries() {
    let ok = |m: &[u8], s: &[u8]| {
        parse_frame(&frame(&engineering_data(
            3,
            1,
            1,
            1,
            1,
            1,
            (m.len() - 1) as u8,
            (s.len() - 1) as u8,
            m,
            s,
            &[],
        )))
    };
    assert!(ok(&[100], &[100]).is_ok());
    assert_eq!(ok(&[101], &[0]), Err(FrameError::EnergyOutOfRange));
    assert_eq!(ok(&[0], &[101]), Err(FrameError::EnergyOutOfRange));
    assert_eq!(
        ok(&[0, 0, 0, 0, 0, 0, 0, 0, 200], &[0]),
        Err(FrameError::EnergyOutOfRange)
    );
}

#[test]
fn engineering_gate_counts_and_retained_bytes() {
    // N = 0: one gate each, no retained bytes.
    let r = parse_frame(&frame(&engineering_data(
        1,
        1,
        1,
        1,
        1,
        1,
        0,
        0,
        &[7],
        &[9],
        &[],
    )))
    .unwrap();
    let g = r.gates.unwrap();
    assert_eq!((g.moving, g.stationary), (vec![7], vec![9]));
    // Different N for moving and stationary.
    let r = parse_frame(&frame(&engineering_data(
        1,
        1,
        1,
        1,
        1,
        1,
        1,
        2,
        &[1, 2],
        &[3, 4, 5],
        &[0xEE; 4],
    )))
    .unwrap();
    let g = r.gates.unwrap();
    assert_eq!((g.moving, g.stationary), (vec![1, 2], vec![3, 4, 5]));
    // A maximum gate above 8 is malformed.
    assert_eq!(
        parse_frame(&frame(&engineering_data(
            1,
            1,
            1,
            1,
            1,
            1,
            9,
            8,
            &[0; 10],
            &[0; 9],
            &[]
        ))),
        Err(FrameError::BadGateCount)
    );
    assert_eq!(
        parse_frame(&frame(&engineering_data(
            1,
            1,
            1,
            1,
            1,
            1,
            8,
            255,
            &[0; 9],
            &[0; 9],
            &[]
        ))),
        Err(FrameError::BadGateCount)
    );
    // Gate counts that claim more energies than the frame holds.
    assert_eq!(
        parse_frame(&frame(&engineering_data(
            1,
            1,
            1,
            1,
            1,
            1,
            8,
            8,
            &[0; 5],
            &[0; 5],
            &[]
        ))),
        Err(FrameError::LengthMismatch)
    );
}

#[test]
fn every_truncation_is_reported_as_truncated() {
    for good in [&VENDOR_BASIC[..], &VENDOR_ENGINEERING[..]] {
        for cut in 0..good.len() {
            let got = parse_frame(&good[..cut]);
            assert!(
                matches!(got, Err(FrameError::Truncated)),
                "cut at {cut}: {got:?}"
            );
        }
    }
}

#[test]
fn bytes_after_the_frame_are_refused_by_the_one_shot_parser() {
    let mut f = VENDOR_BASIC.to_vec();
    f.push(0x00);
    assert_eq!(parse_frame(&f), Err(FrameError::TrailingBytes));
}

#[test]
fn wrong_header_trailer_head_tail_check_and_type() {
    let good = VENDOR_BASIC.to_vec();
    let with = |i: usize, v: u8| {
        let mut f = good.clone();
        f[i] = v;
        parse_frame(&f)
    };
    for i in 0..4 {
        assert_eq!(with(i, 0x00), Err(FrameError::BadHeader), "header {i}");
    }
    assert_eq!(with(6, 0x03), Err(FrameError::UnknownDataType));
    assert_eq!(with(6, 0x00), Err(FrameError::UnknownDataType));
    assert_eq!(with(7, 0xAB), Err(FrameError::BadHead));
    assert_eq!(with(17, 0x56), Err(FrameError::BadTail));
    assert_eq!(with(18, 0x01), Err(FrameError::BadCheck));
    for i in 19..23 {
        assert_eq!(with(i, 0x00), Err(FrameError::BadTrailer), "trailer {i}");
    }
}

#[test]
fn wrong_lengths() {
    // Basic data of 14 and 12 bytes, correctly wrapped: wrong for the type.
    let mut long = basic_data(1, 1, 1, 1, 1, 1);
    long.insert(11, 0x00);
    assert_eq!(parse_frame(&frame(&long)), Err(FrameError::LengthMismatch));
    let mut short = basic_data(1, 1, 1, 1, 1, 1);
    short.remove(11);
    assert_eq!(parse_frame(&frame(&short)), Err(FrameError::LengthMismatch));
    // Length field says 14 but the frame is the 13-byte one.
    let mut f = VENDOR_BASIC.to_vec();
    f[4] = 14;
    assert!(matches!(
        parse_frame(&f),
        Err(FrameError::Truncated | FrameError::BadTrailer)
    ));
    f[4] = 12;
    assert!(parse_frame(&f).is_err());
    // An engineering frame too short to hold any gate.
    let mut tiny = vec![0x01, 0xAA, 0x00];
    tiny.extend_from_slice(&[0; 8]);
    tiny.extend_from_slice(&[0x00, 0x00, 0x55, 0x00]);
    assert_eq!(parse_frame(&frame(&tiny)), Err(FrameError::LengthMismatch));
}

#[test]
fn oversize_and_zero_lengths() {
    for len in [0u16, (MAX_DATA_LEN + 1) as u16, 0x0100, 0xFFFF] {
        let mut f = HEADER.to_vec();
        f.extend_from_slice(&len.to_le_bytes());
        f.extend_from_slice(&[0u8; 8]);
        assert_eq!(
            parse_frame(&f),
            Err(FrameError::LengthOutOfRange),
            "length {len}"
        );
    }
    // The largest allowed length is not rejected for its size.
    let mut data = vec![0x01, 0xAA, 0, 0, 0, 0, 0, 0, 0, 0, 0, 8, 8];
    data.extend_from_slice(&[0u8; 18]);
    data.extend_from_slice(&[0xEE; MAX_DATA_LEN - 31 - 2]);
    data.extend_from_slice(&[0x55, 0x00]);
    assert_eq!(data.len(), MAX_DATA_LEN);
    assert!(parse_frame(&frame(&data)).is_ok());
    assert_eq!(frame(&data).len(), MAX_FRAME_LEN);
}

#[test]
fn no_single_byte_change_or_prefix_or_suffix_can_panic() {
    for good in [&VENDOR_BASIC[..], &VENDOR_ENGINEERING[..]] {
        for i in 0..good.len() {
            for v in 0..=255u8 {
                let mut f = good.to_vec();
                f[i] = v;
                let _ = parse_frame(&f);
                let mut d = Decoder::new();
                let _ = d.push(&f);
            }
        }
    }
}

#[test]
fn pseudo_random_input_never_panics_and_never_grows_the_buffer() {
    let mut state = 0x1234_5678_9ABC_DEF0u64;
    let mut next = || {
        state = state
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (state >> 33) as u8
    };
    let mut d = Decoder::new();
    for round in 0..2000 {
        let n = usize::from(next()) % 90;
        let mut chunk: Vec<u8> = (0..n).map(|_| next()).collect();
        // Seed lots of header-like and valid-ish bytes so the paths run.
        if round % 3 == 0 {
            chunk.extend_from_slice(&HEADER);
            chunk.push(next() % 60);
            chunk.push(0);
        }
        if round % 7 == 0 {
            chunk.extend_from_slice(&VENDOR_BASIC);
        }
        let items = d.push(&chunk);
        assert!(items.len() <= chunk.len() / 4 + 1);
        assert!(d.buffered_len() <= MAX_FRAME_LEN);
        let _ = parse_frame(&chunk);
    }
}

// ---- Decoder ----

#[test]
fn a_single_frame_in_one_push() {
    let mut d = Decoder::new();
    let items = d.push(&VENDOR_BASIC);
    assert_eq!(items.len(), 1);
    assert_eq!(goods(&items)[0].moving_distance_cm, 81);
    assert_eq!(d.buffered_len(), 0);
    assert_eq!(d.discarded_bytes(), 0);
}

#[test]
fn a_frame_split_at_every_byte_boundary() {
    for good in [VENDOR_BASIC.to_vec(), VENDOR_ENGINEERING.to_vec()] {
        for cut in 0..=good.len() {
            let mut d = Decoder::new();
            let mut items = d.push(&good[..cut]);
            items.extend(d.push(&good[cut..]));
            assert_eq!(items.len(), 1, "cut at {cut}");
            assert_eq!(goods(&items)[0].raw(), &good[..], "cut at {cut}");
            assert_eq!(d.buffered_len(), 0);
            assert_eq!(d.discarded_bytes(), 0, "cut at {cut}");
        }
    }
}

#[test]
fn byte_at_a_time_and_two_frames_split_everywhere() {
    let a = basic(1, 11, 21, 31, 41, 51);
    let b = engineering(2, 12, 22, 32, 42, 52);
    let mut stream = a.clone();
    stream.extend_from_slice(&b);
    let mut d = Decoder::new();
    let mut items = Vec::new();
    for byte in &stream {
        items.extend(d.push(std::slice::from_ref(byte)));
    }
    assert_eq!(goods(&items).len(), 2);
    assert_eq!(goods(&items)[0].raw(), &a[..]);
    assert_eq!(goods(&items)[1].raw(), &b[..]);
    for cut in 0..=stream.len() {
        let mut d = Decoder::new();
        let mut items = d.push(&stream[..cut]);
        items.extend(d.push(&stream[cut..]));
        assert_eq!(goods(&items).len(), 2, "cut at {cut}");
        assert!(errors(&items).is_empty(), "cut at {cut}");
    }
}

#[test]
fn junk_before_between_and_after() {
    let a = basic(1, 11, 21, 31, 41, 51);
    let b = basic(2, 12, 22, 32, 42, 52);
    let mut stream = vec![0x00, 0xFF, 0x12, 0x34, 0x56];
    stream.extend_from_slice(&a);
    stream.extend_from_slice(&[0xAA, 0x55, 0x00, 0xF8]);
    stream.extend_from_slice(&b);
    stream.extend_from_slice(&[0x01, 0x02, 0x03]);
    let mut d = Decoder::new();
    let items = d.push(&stream);
    assert_eq!(items.len(), 2, "{items:?}");
    assert_eq!(goods(&items)[0].raw(), &a[..]);
    assert_eq!(goods(&items)[1].raw(), &b[..]);
    // 5 before, 4 between and 3 after; none of it is held back.
    assert_eq!(d.discarded_bytes(), 5 + 4 + 3);
    assert_eq!(d.buffered_len(), 0);
}

#[test]
fn a_partial_header_in_junk_does_not_hide_the_real_header() {
    let a = basic(3, 100, 50, 200, 60, 250);
    for lookalike in [
        vec![0xF4],
        vec![0xF4, 0xF3],
        vec![0xF4, 0xF3, 0xF2],
        vec![0xF4, 0xF3, 0xF2, 0xF4, 0xF3],
    ] {
        let mut stream = vec![0x00];
        stream.extend_from_slice(&lookalike);
        stream.extend_from_slice(&a);
        let mut d = Decoder::new();
        let items = d.push(&stream);
        assert_eq!(items.len(), 1, "{lookalike:02X?}: {items:?}");
        assert_eq!(goods(&items)[0].raw(), &a[..]);
    }
}

#[test]
fn a_full_header_lookalike_in_junk_costs_one_error_not_the_next_frame() {
    let a = basic(1, 11, 21, 31, 41, 51);
    // A real header, a small plausible length, then garbage that is not a
    // frame, then a real frame.
    let mut stream = HEADER.to_vec();
    stream.extend_from_slice(&[0x05, 0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88]);
    stream.extend_from_slice(&a);
    let mut d = Decoder::new();
    let items = d.push(&stream);
    assert_eq!(goods(&items).len(), 1, "{items:?}");
    assert_eq!(goods(&items)[0].raw(), &a[..]);
    assert_eq!(errors(&items).len(), 1);
}

#[test]
fn an_oversize_length_in_junk_is_an_error_and_resyncs() {
    let a = basic(1, 11, 21, 31, 41, 51);
    for len in [0xFFFFu16, 49, 0] {
        let mut stream = HEADER.to_vec();
        stream.extend_from_slice(&len.to_le_bytes());
        stream.extend_from_slice(&[0x9A; 6]);
        stream.extend_from_slice(&a);
        let mut d = Decoder::new();
        let items = d.push(&stream);
        assert_eq!(errors(&items), vec![FrameError::LengthOutOfRange]);
        assert_eq!(goods(&items).len(), 1);
        assert!(d.buffered_len() <= MAX_FRAME_LEN);
    }
}

#[test]
fn a_truncated_frame_followed_by_a_good_one() {
    let a = basic(1, 11, 21, 31, 41, 51);
    let b = basic(2, 12, 22, 32, 42, 52);
    for keep in 6..a.len() {
        let mut stream = a[..keep].to_vec();
        stream.extend_from_slice(&b);
        stream.extend_from_slice(&b);
        let mut d = Decoder::new();
        let items = d.push(&stream);
        let g = goods(&items);
        assert_eq!(g.len(), 2, "keep {keep}: {items:?}");
        assert_eq!(g[0].raw(), &b[..]);
        assert_eq!(errors(&items).len(), 1, "keep {keep}");
    }
}

#[test]
fn a_wrong_tail_check_or_trailer_loses_only_that_frame() {
    let b = basic(2, 12, 22, 32, 42, 52);
    for (index, want) in [
        (17usize, FrameError::BadTail),
        (18, FrameError::BadCheck),
        (22, FrameError::BadTrailer),
    ] {
        let mut bad = basic(1, 11, 21, 31, 41, 51);
        bad[index] ^= 0x5A;
        let mut stream = bad;
        stream.extend_from_slice(&b);
        let mut d = Decoder::new();
        let items = d.push(&stream);
        assert_eq!(errors(&items), vec![want], "index {index}");
        assert_eq!(goods(&items).len(), 1);
        assert_eq!(goods(&items)[0].raw(), &b[..]);
    }
}

#[test]
fn a_wrong_length_field_loses_only_that_frame() {
    let good = basic(2, 12, 22, 32, 42, 52);
    // Declares 30 data bytes but holds 13: the decoder waits for 40 bytes,
    // then finds the frame bad and rescans, so both good frames survive.
    let mut bad = basic(1, 11, 21, 31, 41, 51);
    bad[4] = 30;
    let mut stream = bad;
    stream.extend_from_slice(&good);
    stream.extend_from_slice(&good);
    let mut d = Decoder::new();
    let items = d.push(&stream);
    assert_eq!(goods(&items).len(), 2, "{items:?}");
    assert_eq!(errors(&items).len(), 1);
    // A length field that understates the data.
    let mut short = basic(1, 11, 21, 31, 41, 51);
    short[4] = 12;
    let mut stream = short;
    stream.extend_from_slice(&good);
    let mut d = Decoder::new();
    let items = d.push(&stream);
    assert_eq!(goods(&items).len(), 1, "{items:?}");
    assert_eq!(goods(&items)[0].raw(), &good[..]);
}

#[test]
fn a_good_frame_buried_in_a_bad_one_is_found() {
    // The first frame's length field claims 40 data bytes, so its trailer
    // never lines up; a complete good frame sits inside what it swallows.
    let good = basic(3, 7, 7, 7, 7, 7);
    let mut stream = HEADER.to_vec();
    stream.extend_from_slice(&[40, 0]);
    stream.extend_from_slice(&good);
    stream.extend_from_slice(&[0u8; 30]);
    let mut d = Decoder::new();
    let items = d.push(&stream);
    assert_eq!(goods(&items).len(), 1, "{items:?}");
    assert_eq!(goods(&items)[0].raw(), &good[..]);
}

#[test]
fn an_out_of_range_energy_is_an_error_and_the_stream_goes_on() {
    let bad = basic(1, 11, 101, 31, 41, 51);
    let good = basic(2, 12, 22, 32, 42, 52);
    let mut stream = bad;
    stream.extend_from_slice(&good);
    let mut d = Decoder::new();
    let items = d.push(&stream);
    assert_eq!(errors(&items), vec![FrameError::EnergyOutOfRange]);
    assert_eq!(goods(&items).len(), 1);
}

#[test]
fn hostile_streams_keep_the_buffer_bounded() {
    let mut d = Decoder::new();
    // Nothing but header starts.
    for _ in 0..500 {
        d.push(&[0xF4, 0xF3, 0xF2, 0xF1, 0x30, 0x00]);
        assert!(d.buffered_len() <= MAX_FRAME_LEN);
    }
    // Nothing but the first header byte.
    let mut d = Decoder::new();
    let items = d.push(&[0xF4; 1000]);
    assert!(items.is_empty());
    assert!(d.buffered_len() <= 3);
    assert!(d.discarded_bytes() >= 997);
    // One enormous push.
    let mut d = Decoder::new();
    let big: Vec<u8> = (0..100_000u32).map(|i| (i % 251) as u8).collect();
    let _ = d.push(&big);
    assert!(d.buffered_len() <= MAX_FRAME_LEN);
    // Still decodes afterwards.
    let items = d.push(&VENDOR_BASIC);
    assert_eq!(goods(&items).len(), 1);
}

#[test]
fn reset_forgets_a_partial_frame() {
    let mut d = Decoder::new();
    assert!(d.push(&VENDOR_BASIC[..10]).is_empty());
    assert_eq!(d.buffered_len(), 10);
    d.reset();
    assert_eq!(d.buffered_len(), 0);
    // The tail of the old frame is now just junk.
    let items = d.push(&VENDOR_BASIC[10..]);
    assert!(items.is_empty());
    let items = d.push(&VENDOR_BASIC);
    assert_eq!(goods(&items).len(), 1);
}

#[test]
fn error_codes_are_fixed_text() {
    assert_eq!(FrameError::BadTail.code(), "bad_tail");
    assert_eq!(
        FrameError::EnergyOutOfRange.to_string(),
        "energy is out of range"
    );
}
