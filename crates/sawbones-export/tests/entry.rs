//! Round trips, refusals, hostile input and boundaries of the entry codec.
//! Every fixture is synthetic.

mod common;

use sawbones_export::entry::{DecodeError, Field};
use sawbones_export::{BuildError, Entry, EntryParts, NodeId, TimeQuality, MAX_ENTRY_BYTES};
use sawbones_instrument::TimeSource;
use sawbones_reading::{Reading, TimestampQuality, Transport, Trust, UnitBasis, UtcNanos};

fn parts() -> EntryParts {
    EntryParts {
        node: NodeId::from_bytes(*b"0123456789abcdef"),
        seq: 41,
        t_rx: UtcNanos::from_unix_nanos(1_795_631_400_000_000_000),
        t_dev: Some(UtcNanos::from_unix_nanos(1_795_631_399_000_000_000)),
        tq: TimeQuality::SourceClock,
        t_unc_ms: Some(250),
        tsrc: TimeSource::NetworkTime,
        held: true,
        tier: Trust::OperatorAttested,
        ub: UnitBasis::DeclaredBySource,
        tr: Transport::Ble,
        src: "xdm1241/dcv".to_owned(),
        qty: "voltage_dc".to_owned(),
        val: "3.3012".to_owned(),
        unit: Some("V".to_owned()),
    }
}

fn sample() -> Vec<u8> {
    Entry::new(parts()).unwrap().encode()
}

// Byte offsets in the encoding of a sample entry.
const OFF_VERSION: usize = 0;
const OFF_SEQ: usize = 17;
const OFF_TQ: usize = 41;
const OFF_TSRC: usize = 46;
const OFF_FLAGS: usize = 47;
const OFF_TIER: usize = 48;
const OFF_UB: usize = 49;
const OFF_TR: usize = 50;
const OFF_SRC_LEN: usize = 51;

fn with(offset: usize, value: u8) -> Vec<u8> {
    let mut b = sample();
    b[offset] = value;
    b
}

#[test]
fn the_layout_is_the_documented_table() {
    let b = sample();
    assert_eq!(b[OFF_VERSION], 1);
    assert_eq!(&b[1..17], b"0123456789abcdef");
    assert_eq!(&b[OFF_SEQ..25], &41u64.to_be_bytes());
    assert_eq!(&b[25..33], &1_795_631_400_000_000_000i64.to_be_bytes());
    assert_eq!(&b[33..41], &1_795_631_399_000_000_000i64.to_be_bytes());
    assert_eq!(b[OFF_TQ], 2);
    assert_eq!(&b[42..46], &250u32.to_be_bytes());
    assert_eq!(b[OFF_TSRC], 2);
    assert_eq!(b[OFF_FLAGS], 1);
    assert_eq!(b[OFF_TIER], 3);
    assert_eq!(b[OFF_UB], 2);
    assert_eq!(b[OFF_TR], 3);
    assert_eq!(b[OFF_SRC_LEN], 11);
    assert_eq!(&b[52..63], b"xdm1241/dcv");
    assert_eq!(b[63], 10);
    assert_eq!(&b[64..74], b"voltage_dc");
    assert_eq!(b[74], 6);
    assert_eq!(&b[75..81], b"3.3012");
    assert_eq!(b[81], 1);
    assert_eq!(&b[82..], b"V");
    assert_eq!(b.len(), 83);
}

#[test]
fn none_values_use_the_reserved_codes() {
    let mut p = parts();
    p.t_dev = None;
    p.t_unc_ms = None;
    p.unit = None;
    let b = Entry::new(p).unwrap().encode();
    assert_eq!(&b[33..41], &i64::MIN.to_be_bytes());
    assert_eq!(&b[42..46], &u32::MAX.to_be_bytes());
    assert_eq!(*b.last().unwrap(), 0, "unit length 0");
    let back = Entry::decode(&b).unwrap();
    assert_eq!(back.t_dev(), None);
    assert_eq!(back.t_unc_ms(), None);
    assert_eq!(back.unit(), None);
}

#[test]
fn every_code_round_trips() {
    for tq in [
        TimeQuality::HostReceive,
        TimeQuality::RetainedReplay,
        TimeQuality::SourceClock,
    ] {
        for tsrc in [
            TimeSource::Unknown,
            TimeSource::RealTimeClock,
            TimeSource::NetworkTime,
            TimeSource::Gnss,
        ] {
            for tier in [
                Trust::Unverified,
                Trust::AgentInferred,
                Trust::Documented,
                Trust::OperatorAttested,
                Trust::Measured,
            ] {
                for ub in [
                    UnitBasis::Unknown,
                    UnitBasis::InferredFromName,
                    UnitBasis::DeclaredBySource,
                ] {
                    for tr in [
                        Transport::Mqtt,
                        Transport::Serial,
                        Transport::Sysfs,
                        Transport::Ble,
                        Transport::Http,
                        Transport::Command,
                    ] {
                        for held in [false, true] {
                            let mut p = parts();
                            (p.tq, p.tsrc, p.tier, p.ub, p.tr, p.held) =
                                (tq, tsrc, tier, ub, tr, held);
                            let e = Entry::new(p).unwrap();
                            assert_eq!(Entry::decode(&e.encode()).unwrap(), e);
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn extreme_numbers_round_trip() {
    for seq in [0, 1, 255, 256, u64::MAX - 1, u64::MAX] {
        for t in [i64::MIN, -1, 0, 1, i64::MAX] {
            let mut p = parts();
            p.seq = seq;
            p.t_rx = UtcNanos::from_unix_nanos(t);
            p.t_dev = Some(UtcNanos::from_unix_nanos(t.saturating_add(1)));
            let e = Entry::new(p).unwrap();
            assert_eq!(Entry::decode(&e.encode()).unwrap(), e);
        }
    }
    for unc in [0u32, 1, u32::MAX - 1] {
        let mut p = parts();
        p.t_unc_ms = Some(unc);
        let e = Entry::new(p).unwrap();
        assert_eq!(Entry::decode(&e.encode()).unwrap().t_unc_ms(), Some(unc));
    }
}

#[test]
fn string_lengths_round_trip_at_every_boundary() {
    for n in [1usize, 2, 63, 64] {
        let mut p = parts();
        p.src = "s".repeat(n);
        p.qty = "q".repeat(n);
        p.val = format!("1{}", "0".repeat(n - 1));
        let e = Entry::new(p).unwrap();
        assert_eq!(e.encoded_len(), e.encode().len());
        assert_eq!(Entry::decode(&e.encode()).unwrap(), e);
    }
    for n in [0usize, 1, 15, 16] {
        let mut p = parts();
        p.unit = (n > 0).then(|| "u".repeat(n));
        let e = Entry::new(p).unwrap();
        assert_eq!(Entry::decode(&e.encode()).unwrap(), e);
    }
}

#[test]
fn the_smallest_and_largest_entries_have_the_documented_sizes() {
    let mut p = parts();
    p.src = "a".into();
    p.qty = "b".into();
    p.val = "0".into();
    p.unit = None;
    assert_eq!(Entry::new(p).unwrap().encode().len(), 58);

    let mut p = parts();
    p.src = "s".repeat(64);
    p.qty = "q".repeat(64);
    p.val = format!("0.{}", "1".repeat(62));
    p.unit = Some("u".repeat(16));
    let big = Entry::new(p).unwrap().encode();
    assert_eq!(big.len(), 263);
    assert_eq!(big.len(), MAX_ENTRY_BYTES);
}

#[test]
fn the_identifier_and_unit_character_sets_are_exact() {
    for c in (0u8..=127).map(char::from) {
        let ident_ok = c.is_ascii_alphanumeric() || "_-./".contains(c);
        let mut p = parts();
        p.src = format!("a{c}b");
        assert_eq!(Entry::new(p.clone()).is_ok(), ident_ok, "src {c:?}");
        p.src = "a/b".into();
        p.qty = format!("a{c}b");
        assert_eq!(Entry::new(p).is_ok(), ident_ok, "qty {c:?}");

        let unit_ok = c.is_ascii_graphic() && !"<>\\".contains(c);
        let mut p = parts();
        p.unit = Some(format!("a{c}b"));
        assert_eq!(Entry::new(p).is_ok(), unit_ok, "unit {c:?}");
    }
}

#[test]
fn building_refuses_what_does_not_fit() {
    let mut p = parts();
    p.src = "s".repeat(65);
    assert_eq!(Entry::new(p).unwrap_err(), BuildError::TooLong(Field::Src));
    let mut p = parts();
    p.qty = "q".repeat(65);
    assert_eq!(Entry::new(p).unwrap_err(), BuildError::TooLong(Field::Qty));
    let mut p = parts();
    p.val = "1".repeat(65);
    assert_eq!(Entry::new(p).unwrap_err(), BuildError::TooLong(Field::Val));
    let mut p = parts();
    p.unit = Some("u".repeat(17));
    assert_eq!(Entry::new(p).unwrap_err(), BuildError::TooLong(Field::Unit));
    let mut p = parts();
    p.src.clear();
    assert_eq!(Entry::new(p).unwrap_err(), BuildError::Empty(Field::Src));
    let mut p = parts();
    p.qty.clear();
    assert_eq!(Entry::new(p).unwrap_err(), BuildError::Empty(Field::Qty));
    let mut p = parts();
    p.val.clear();
    assert_eq!(Entry::new(p).unwrap_err(), BuildError::Empty(Field::Val));
    let mut p = parts();
    p.unit = Some(String::new());
    assert_eq!(Entry::new(p).unwrap_err(), BuildError::Empty(Field::Unit));
    for bad in ["NaN", "1e999", "abc", "1 2", " 1", "٣", "0x10", "1,5"] {
        let mut p = parts();
        p.val = bad.to_owned();
        assert_eq!(Entry::new(p).unwrap_err(), BuildError::BadValue, "{bad}");
    }
    let mut p = parts();
    p.t_dev = Some(UtcNanos::from_unix_nanos(i64::MIN));
    assert_eq!(Entry::new(p).unwrap_err(), BuildError::SourceTimeReserved);
    let mut p = parts();
    p.t_unc_ms = Some(u32::MAX);
    assert_eq!(Entry::new(p).unwrap_err(), BuildError::UncertaintyReserved);
}

#[test]
fn decoding_refuses_every_unknown_code_and_reserved_bit() {
    assert_eq!(
        Entry::decode(&with(OFF_VERSION, 0)),
        Err(DecodeError::UnknownVersion)
    );
    assert_eq!(
        Entry::decode(&with(OFF_VERSION, 2)),
        Err(DecodeError::UnknownVersion)
    );
    assert_eq!(
        Entry::decode(&with(OFF_VERSION, 255)),
        Err(DecodeError::UnknownVersion)
    );
    assert_eq!(
        Entry::decode(&with(OFF_TQ, 3)),
        Err(DecodeError::UnknownTimeQuality)
    );
    assert_eq!(
        Entry::decode(&with(OFF_TSRC, 4)),
        Err(DecodeError::UnknownTimeSource)
    );
    assert_eq!(
        Entry::decode(&with(OFF_TIER, 5)),
        Err(DecodeError::UnknownTier)
    );
    assert_eq!(
        Entry::decode(&with(OFF_UB, 3)),
        Err(DecodeError::UnknownUnitBasis)
    );
    assert_eq!(
        Entry::decode(&with(OFF_TR, 6)),
        Err(DecodeError::UnknownTransport)
    );
    for flags in [2u8, 3, 4, 0x80, 0xff] {
        assert_eq!(
            Entry::decode(&with(OFF_FLAGS, flags)),
            Err(DecodeError::ReservedFlagBits),
            "{flags}"
        );
    }
    for ok in [0u8, 1] {
        assert!(Entry::decode(&with(OFF_FLAGS, ok)).is_ok());
    }
}

#[test]
fn decoding_refuses_over_cap_empty_and_bad_strings() {
    // Over cap: the length byte alone is enough to refuse.
    assert_eq!(
        Entry::decode(&with(OFF_SRC_LEN, 65)),
        Err(DecodeError::TooLong(Field::Src))
    );
    assert_eq!(
        Entry::decode(&with(OFF_SRC_LEN, 255)),
        Err(DecodeError::TooLong(Field::Src))
    );
    // Empty src leaves the rest misaligned; build the bytes by hand instead.
    let hand = |src: &[u8], qty: &[u8], val: &[u8], unit: &[u8]| {
        let mut b = sample()[..OFF_SRC_LEN].to_vec();
        for s in [src, qty, val, unit] {
            b.push(s.len() as u8);
            b.extend_from_slice(s);
        }
        b
    };
    assert!(Entry::decode(&hand(b"a/b", b"q", b"1", b"V")).is_ok());
    assert_eq!(
        Entry::decode(&hand(b"", b"q", b"1", b"V")),
        Err(DecodeError::Empty(Field::Src))
    );
    assert_eq!(
        Entry::decode(&hand(b"a", b"", b"1", b"V")),
        Err(DecodeError::Empty(Field::Qty))
    );
    assert_eq!(
        Entry::decode(&hand(b"a", b"q", b"", b"V")),
        Err(DecodeError::Empty(Field::Val))
    );
    assert!(Entry::decode(&hand(b"a", b"q", b"1", b"")).is_ok());
    assert_eq!(
        Entry::decode(&hand(&[b'a'; 65], b"q", b"1", b"V")),
        Err(DecodeError::TooLong(Field::Src))
    );
    assert_eq!(
        Entry::decode(&hand(b"a", &[b'q'; 65], b"1", b"V")),
        Err(DecodeError::TooLong(Field::Qty))
    );
    assert_eq!(
        Entry::decode(&hand(b"a", b"q", &[b'1'; 65], b"V")),
        Err(DecodeError::TooLong(Field::Val))
    );
    assert_eq!(
        Entry::decode(&hand(b"a", b"q", b"1", &[b'u'; 17])),
        Err(DecodeError::TooLong(Field::Unit))
    );
    // Bad characters: space, newline, NUL, angle bracket, high bytes, UTF-8.
    for bad in [
        &b"a b"[..],
        b"a\nb",
        b"a\0b",
        b"a<b",
        b"a\x80b",
        b"\xff",
        "größe".as_bytes(),
        b"a\x7fb",
    ] {
        assert_eq!(
            Entry::decode(&hand(bad, b"q", b"1", b"V")),
            Err(DecodeError::BadCharacter(Field::Src)),
            "{bad:?}"
        );
        assert_eq!(
            Entry::decode(&hand(b"a", bad, b"1", b"V")),
            Err(DecodeError::BadCharacter(Field::Qty)),
            "{bad:?}"
        );
    }
    for bad in [
        &b"V W"[..],
        b"V\n",
        b"<V>",
        b"V\\",
        b"\x7f",
        b"\x00",
        b"\x1b[0m",
        // Not UTF-8: a lone high byte, a cut sequence, an overlong form.
        b"\xff",
        b"\xc2",
        b"\xc0\x80",
        // UTF-8 but whitespace or control: no-break space, line separator, next line.
        "\u{a0}".as_bytes(),
        "\u{2028}".as_bytes(),
        "\u{85}".as_bytes(),
    ] {
        assert_eq!(
            Entry::decode(&hand(b"a", b"q", b"1", bad)),
            Err(DecodeError::BadCharacter(Field::Unit)),
            "{bad:?}"
        );
    }
    for good in ["\u{b0}C", "\u{3a9}", "%", "m/s^2", "\u{b0}F", "kWh"] {
        assert!(
            Entry::decode(&hand(b"a", b"q", b"1", good.as_bytes())).is_ok(),
            "{good}"
        );
    }
    assert_eq!(
        Entry::decode(&hand(b"a", b"q", b"\xb2", b"V")),
        Err(DecodeError::BadCharacter(Field::Val))
    );
    for bad in [&b"NaN"[..], b"inf", b"1e999", b"1 2", b"0x10", b"--1", b"."] {
        assert_eq!(
            Entry::decode(&hand(b"a", b"q", bad, b"V")),
            Err(DecodeError::BadValue),
            "{bad:?}"
        );
    }
}

#[test]
fn decoding_refuses_trailing_bytes_and_every_truncation() {
    let good = sample();
    assert!(Entry::decode(&good).is_ok());
    let mut longer = good.clone();
    longer.push(0);
    assert_eq!(Entry::decode(&longer), Err(DecodeError::TrailingBytes));
    longer.extend_from_slice(&good);
    assert_eq!(Entry::decode(&longer), Err(DecodeError::TrailingBytes));
    assert_eq!(Entry::decode(&[]), Err(DecodeError::Truncated));
    for cut in 1..good.len() {
        let err = Entry::decode(&good[..cut]).unwrap_err();
        assert_eq!(err, DecodeError::Truncated, "cut at {cut}");
    }
}

#[test]
fn a_decoded_entry_always_re_encodes_to_the_same_bytes() {
    // Flip every byte to every value: whatever decodes must be canonical.
    let good = sample();
    let mut accepted = 0usize;
    for at in 0..good.len() {
        for value in 0..=255u8 {
            let mut b = good.clone();
            b[at] = value;
            if let Ok(e) = Entry::decode(&b) {
                accepted += 1;
                assert_eq!(e.encode(), b, "byte {at} = {value}");
            }
        }
    }
    // Plenty of single-byte changes are valid (numbers, text), so the loop is
    // not vacuous.
    assert!(accepted > 1000);
}

#[test]
fn random_and_structured_garbage_never_panics_and_is_canonical_when_accepted() {
    // Deterministic xorshift: no wall clock, no test-order dependence.
    let mut state = 0x9e37_79b9_7f4a_7c15u64;
    let mut next = move || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    let good = sample();
    for round in 0..20_000usize {
        let len = (next() % 300) as usize;
        let mut b: Vec<u8> = (0..len).map(|_| next() as u8).collect();
        if round % 2 == 0 {
            // Start from a valid prefix so the later fields get exercised.
            let keep = (next() as usize % (good.len() + 1)).min(len);
            b[..keep].copy_from_slice(&good[..keep]);
        }
        if let Ok(e) = Entry::decode(&b) {
            assert_eq!(e.encode(), b);
        }
    }
    for len in [0usize, 1, 2, 51, 55, 262, 263, 264, 1000, 65_535] {
        for fill in [0u8, 1, 0x7f, 0x80, 0xff] {
            let _ = Entry::decode(&vec![fill; len]);
        }
    }
}

fn from_reading(r: &Reading, tsrc: TimeSource, held: bool) -> Result<Entry, BuildError> {
    Entry::from_reading(NodeId::from_bytes([9; 16]), 7, r, tsrc, held)
}

#[test]
fn from_reading_copies_the_parsed_fields() {
    let mut obs = common::observation("xdm1241/dcv", "voltage_dc", "3.3012", Some("V"), 1_000_000);
    obs.source_timestamp = Some(UtcNanos::from_unix_nanos(999_000));
    obs.timestamp_quality = TimestampQuality::SourceClock {
        uncertainty_ns: Some(2_500_000),
    };
    obs.unit_basis = UnitBasis::InferredFromName;
    obs.provenance.transport = Transport::Sysfs;
    let r = Reading::from_observation_host_only(obs, Trust::OperatorAttested);
    let e = from_reading(&r, TimeSource::Gnss, false).unwrap();
    assert_eq!(e.node(), &NodeId::from_bytes([9; 16]));
    assert_eq!(e.seq(), 7);
    assert_eq!(e.t_rx().as_unix_nanos(), 1_000_000);
    assert_eq!(e.t_dev().map(UtcNanos::as_unix_nanos), Some(999_000));
    assert_eq!(e.tq(), TimeQuality::SourceClock);
    assert_eq!(e.t_unc_ms(), Some(3), "2.5 ms rounds up");
    assert_eq!(e.tsrc(), TimeSource::Gnss);
    assert!(!e.held());
    assert_eq!(e.tier(), Trust::OperatorAttested);
    assert_eq!(e.ub(), UnitBasis::InferredFromName);
    assert_eq!(e.tr(), Transport::Sysfs);
    assert_eq!(
        (e.src(), e.qty(), e.val(), e.unit()),
        ("xdm1241/dcv", "voltage_dc", "3.3012", Some("V"))
    );
    assert_eq!(Entry::decode(&e.encode()).unwrap(), e);
    assert!(from_reading(&r, TimeSource::Unknown, true).unwrap().held());
}

#[test]
fn from_reading_maps_time_quality_and_uncertainty() {
    let ms = |ns: Option<u64>| {
        let mut obs = common::observation("a/b", "q", "1", None, 5);
        obs.timestamp_quality = match ns {
            Some(n) => TimestampQuality::HostReceive { uncertainty_ns: n },
            None => TimestampQuality::SourceClock {
                uncertainty_ns: None,
            },
        };
        let r = Reading::from_observation_host_only(obs, Trust::Unverified);
        from_reading(&r, TimeSource::Unknown, false)
            .unwrap()
            .t_unc_ms()
    };
    assert_eq!(ms(Some(0)), Some(0));
    assert_eq!(ms(Some(1)), Some(1));
    assert_eq!(ms(Some(999_999)), Some(1));
    assert_eq!(ms(Some(1_000_000)), Some(1));
    assert_eq!(ms(Some(1_000_001)), Some(2));
    assert_eq!(ms(Some(5_000_000_000)), Some(5000));
    let max_ok = u64::from(u32::MAX - 1) * 1_000_000;
    assert_eq!(ms(Some(max_ok)), Some(u32::MAX - 1));
    assert_eq!(
        ms(Some(max_ok + 1)),
        None,
        "would round to the reserved value"
    );
    assert_eq!(ms(Some(u64::MAX)), None);
    assert_eq!(ms(None), None);

    let mut obs = common::observation("a/b", "q", "1", None, 5);
    obs.timestamp_quality = TimestampQuality::HostReceiveRetained;
    let r = Reading::from_observation_host_only(obs, Trust::Unverified);
    let e = from_reading(&r, TimeSource::Unknown, false).unwrap();
    assert_eq!((e.tq(), e.t_unc_ms()), (TimeQuality::RetainedReplay, None));
}

#[test]
fn from_reading_never_truncates_or_alters() {
    let long = "s".repeat(65);
    let r = common::reading(&long, "q", "1", None, 1);
    assert_eq!(
        from_reading(&r, TimeSource::Unknown, false).unwrap_err(),
        BuildError::TooLong(Field::Src)
    );
    let r = common::reading("a/b", &"q".repeat(65), "1", None, 1);
    assert_eq!(
        from_reading(&r, TimeSource::Unknown, false).unwrap_err(),
        BuildError::TooLong(Field::Qty)
    );
    // The longest ident and value the envelope takes pass untouched.
    let r = common::reading(
        &"s".repeat(64),
        &"q".repeat(64),
        &"1".repeat(64),
        Some(&"u".repeat(16)),
        1,
    );
    let e = from_reading(&r, TimeSource::Unknown, false).unwrap();
    assert_eq!(e.src().len(), 64);
    assert_eq!(e.val().len(), 64);
    assert_eq!(e.unit().unwrap().len(), 16);
    // A non-ASCII unit is carried as sent, in UTF-8.
    for unit in ["°C", "Ω", "%", "m/s^2"] {
        let r = common::reading("a/b", "temperature", "21.5", Some(unit), 1);
        let e = from_reading(&r, TimeSource::Unknown, false).unwrap();
        assert_eq!(e.unit(), Some(unit));
        assert_eq!(Entry::decode(&e.encode()).unwrap(), e);
    }
    // A source timestamp equal to the reserved none value is refused.
    let mut obs = common::observation("a/b", "q", "1", None, 1);
    obs.source_timestamp = Some(UtcNanos::from_unix_nanos(i64::MIN));
    let r = Reading::from_observation_host_only(obs, Trust::Unverified);
    assert_eq!(
        from_reading(&r, TimeSource::Unknown, false).unwrap_err(),
        BuildError::SourceTimeReserved
    );
}

#[test]
fn errors_name_fields_but_never_quote_text() {
    let secret = "SECRET-SERIAL-12345";
    let r = common::reading(&format!("{secret}{}", "x".repeat(60)), "q", "1", None, 1);
    let err = from_reading(&r, TimeSource::Unknown, false).unwrap_err();
    assert!(!format!("{err} {err:?}").contains("SECRET"));
    let mut b = sample();
    b[OFF_SRC_LEN + 1] = 0x80;
    let err = Entry::decode(&b).unwrap_err();
    assert!(!format!("{err} {err:?}").contains('\u{80}'));
}

#[test]
fn the_unit_length_counts_bytes_not_characters() {
    // The ohm sign is two bytes: eight fit, nine do not.
    let mut p = parts();
    p.unit = Some("\u{3a9}".repeat(8));
    let e = Entry::new(p.clone()).unwrap();
    let b = e.encode();
    assert_eq!(b[b.len() - 17], 16, "length byte counts bytes");
    assert_eq!(Entry::decode(&b).unwrap(), e);
    p.unit = Some("\u{3a9}".repeat(9));
    assert_eq!(Entry::new(p).unwrap_err(), BuildError::TooLong(Field::Unit));
    let mut p = parts();
    p.unit = Some("u".repeat(16));
    assert!(Entry::new(p).is_ok());
}

#[test]
fn building_refuses_units_the_unit_rule_refuses() {
    for bad in [
        "a b", "a\tb", "<", ">", "\\", "a\u{a0}b", "a\u{85}", "a\u{7f}",
    ] {
        let mut p = parts();
        p.unit = Some(bad.to_owned());
        assert_eq!(
            Entry::new(p).unwrap_err(),
            BuildError::BadCharacter(Field::Unit),
            "{bad:?}"
        );
    }
}

#[test]
fn the_tier_byte_is_an_explicit_map_pinned_both_ways() {
    use sawbones_export::entry::{tier_code, tier_from_code};
    // Trust is declared highest first; the envelope numbers 4 down to 0.
    let table = [
        (Trust::Measured, 4u8),
        (Trust::OperatorAttested, 3),
        (Trust::Documented, 2),
        (Trust::AgentInferred, 1),
        (Trust::Unverified, 0),
    ];
    for (tier, code) in table {
        assert_eq!(tier_code(tier), code, "{tier:?}");
        assert_eq!(tier_from_code(code), Some(tier), "{code}");
        let mut p = parts();
        p.tier = tier;
        let b = Entry::new(p).unwrap().encode();
        assert_eq!(b[OFF_TIER], code);
        assert_eq!(Entry::decode(&b).unwrap().tier(), tier);
    }
    for code in 5..=255u8 {
        assert_eq!(tier_from_code(code), None);
    }
}
