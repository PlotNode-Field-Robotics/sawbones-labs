//! Unit tests of the reading store: format, rollover, torn tails, restarts,
//! the fence and the read API. Every name and value is synthetic.

use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::time::Duration;

use sawbones_instrument::{provenance, Identity, InstrumentKind};
use sawbones_reading::{
    DecimalValue, Ident, Observation, Reading, TimestampQuality, Transport, Trust, Unit, UnitBasis,
    UtcNanos, WorldText,
};

use super::*;
use crate::peer::current_uid;

const SEC: i64 = 1_000_000_000;

fn scratch(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("saw-store-{tag}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
    dir
}

fn small() -> StoreConfig {
    StoreConfig {
        max_bytes: 8 * 4096,
        segment_bytes: 4096,
        max_age: None,
        sync_every: Duration::from_millis(0),
    }
}

fn reading(source: &str, qty: &str, value: &str, at_s: i64, tier: Trust) -> Reading {
    Reading::from_observation_host_only(
        Observation {
            source_id: Ident::new(source).unwrap(),
            quantity: Ident::new(qty).unwrap(),
            value: DecimalValue::parse(value).unwrap(),
            unit: Some(Unit::new("V").unwrap()),
            unit_basis: UnitBasis::DeclaredBySource,
            received_at: UtcNanos::from_unix_nanos(at_s * SEC),
            source_timestamp: None,
            timestamp_quality: TimestampQuality::HostReceive {
                uncertainty_ns: 1_000_000,
            },
            provenance: provenance(Transport::Serial, "fake-label", "MEAS?", b"RAW-PAYLOAD-1"),
        },
        tier,
    )
}

fn key(source: &str, qty: &str) -> SeriesKey {
    SeriesKey {
        instrument: Ident::new(source.split('/').next().unwrap()).unwrap(),
        source: Ident::new(source).unwrap(),
        quantity: Ident::new(qty).unwrap(),
        unit: Some(Unit::new("V").unwrap()),
    }
}

fn put(store: &mut ReadingStore, r: &Reading, now_s: i64) {
    let inst = Ident::new(r.source_id().as_str().split('/').next().unwrap()).unwrap();
    store
        .record(&Entry {
            instrument: &inst,
            identity: 77,
            freshness: Freshness::Fresh,
            now: UtcNanos::from_unix_nanos(now_s * SEC),
            reading: r,
        })
        .unwrap();
}

fn open(dir: &Path, cfg: StoreConfig) -> ReadingStore {
    ReadingStore::open(dir, current_uid(), cfg, UtcNanos::from_unix_nanos(5 * SEC)).unwrap()
}

fn range_all(s: &ReadingStore, k: &SeriesKey) -> Rows {
    s.range(&RangeQuery {
        series: k.clone(),
        from: UtcNanos::from_unix_nanos(0),
        to: UtcNanos::from_unix_nanos(i64::MAX),
        as_of_version: None,
        after_version: None,
        limit: MAX_ROWS,
    })
    .unwrap()
}

fn segment_files(dir: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = fs::read_dir(dir.join(STORE_DIR))
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    v.sort();
    v
}

#[test]
fn readings_are_stored_with_a_version_per_series_and_read_back() {
    let dir = scratch("basic");
    let mut s = open(&dir, StoreConfig::default());
    let a = key("dmm1/main", "volt_dc");
    let b = key("pwr1/vbus", "volt_dc");
    put(
        &mut s,
        &reading("dmm1/main", "volt_dc", "5.001", 10, Trust::Measured),
        11,
    );
    put(
        &mut s,
        &reading("pwr1/vbus", "volt_dc", "5.0", 10, Trust::Unverified),
        11,
    );
    put(
        &mut s,
        &reading("dmm1/main", "volt_dc", "5.002", 11, Trust::Measured),
        12,
    );
    let rows = range_all(&s, &a);
    assert_eq!(rows.rows.len(), 2);
    assert_eq!(rows.rows[0].version, 1);
    assert_eq!(rows.rows[1].version, 2);
    assert_eq!(rows.version, 2);
    assert_eq!(rows.rows[1].value.text(), "5.002");
    assert_eq!(rows.rows[1].trust, Trust::Measured);
    assert_eq!(rows.rows[1].recorded_at.as_unix_nanos(), 12 * SEC);
    assert_eq!(rows.rows[1].received_at.as_unix_nanos(), 11 * SEC);
    assert_eq!(rows.rows[1].freshness, Freshness::Fresh);
    assert_eq!(rows.rows[1].time_quality, TimeQuality::HostReceive);
    assert_eq!(rows.rows[1].identity, 77);
    assert_eq!(range_all(&s, &b).rows[0].trust, Trust::Unverified);
    assert_eq!(range_all(&s, &b).version, 1);
    let latest = s.latest();
    assert_eq!(latest.len(), 2);
    assert_eq!(s.latest_of(&a).unwrap().version, 2);
    assert_eq!(s.latest_of(&key("nope/x", "volt_dc")), None);
    assert_eq!(s.series().len(), 2);
    assert_eq!(s.stats().appended, 3);
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn the_store_survives_a_restart_and_versions_continue() {
    let dir = scratch("restart");
    let a = key("dmm1/main", "volt_dc");
    let id;
    {
        let mut s = open(&dir, small());
        id = s.store_id();
        for n in 0..5 {
            put(
                &mut s,
                &reading(
                    "dmm1/main",
                    "volt_dc",
                    &format!("{n}.5"),
                    n,
                    Trust::Measured,
                ),
                n,
            );
        }
    }
    let mut s = ReadingStore::open(
        &dir,
        current_uid(),
        small(),
        UtcNanos::from_unix_nanos(999 * SEC),
    )
    .unwrap();
    assert_eq!(
        s.store_id(),
        id,
        "the id is the one on disk, not the new now"
    );
    assert_eq!(s.stats().recovered, 5);
    assert_eq!(s.stats().torn_tails, 0);
    assert_eq!(range_all(&s, &a).rows.len(), 5);
    assert_eq!(s.latest_of(&a).unwrap().value.text(), "4.5");
    put(
        &mut s,
        &reading("dmm1/main", "volt_dc", "9", 20, Trust::Unverified),
        20,
    );
    let rows = range_all(&s, &a);
    assert_eq!(rows.rows.len(), 6);
    assert_eq!(rows.rows[5].version, 6);
    // The same file is appended to, not a new one started.
    assert_eq!(segment_files(&dir).len(), 1);
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn as_of_a_version_and_paging_by_version() {
    let dir = scratch("asof");
    let mut s = open(&dir, StoreConfig::default());
    let a = key("dmm1/main", "volt_dc");
    for n in 1..=10 {
        put(
            &mut s,
            &reading("dmm1/main", "volt_dc", &n.to_string(), n, Trust::Measured),
            n,
        );
    }
    let q = |as_of, after, limit| RangeQuery {
        series: a.clone(),
        from: UtcNanos::from_unix_nanos(2 * SEC),
        to: UtcNanos::from_unix_nanos(9 * SEC),
        as_of_version: as_of,
        after_version: after,
        limit,
    };
    // from is included, to is not: receive times 2 to 8.
    let all = s.range(&q(None, None, 100)).unwrap();
    let got: Vec<u64> = all.rows.iter().map(|r| r.version).collect();
    assert_eq!(got, vec![2, 3, 4, 5, 6, 7, 8]);
    assert_eq!(all.version, 10);
    assert!(!all.truncated);
    let asof = s.range(&q(Some(5), None, 100)).unwrap();
    assert_eq!(asof.rows.last().unwrap().version, 5);
    assert_eq!(asof.version, 5);
    assert_eq!(s.range(&q(Some(500), None, 100)).unwrap().version, 10);
    let p1 = s.range(&q(None, None, 3)).unwrap();
    assert_eq!(p1.rows.len(), 3);
    assert!(p1.truncated);
    assert_eq!(p1.next_after, Some(4));
    let p2 = s.range(&q(None, p1.next_after, 3)).unwrap();
    assert_eq!(
        p2.rows.iter().map(|r| r.version).collect::<Vec<_>>(),
        vec![5, 6, 7]
    );
    let p3 = s.range(&q(None, p2.next_after, 3)).unwrap();
    assert_eq!(p3.rows.len(), 1);
    assert!(!p3.truncated);
    assert_eq!(p3.next_after, None);
    let bad = RangeQuery {
        from: UtcNanos::from_unix_nanos(9 * SEC),
        to: UtcNanos::from_unix_nanos(9 * SEC),
        ..q(None, None, 1)
    };
    assert!(matches!(s.range(&bad), Err(StoreError::BadQuery(_))));
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn downsampling_gives_exact_extremes_and_a_mean() {
    let dir = scratch("down");
    let mut s = open(&dir, StoreConfig::default());
    let a = key("dmm1/main", "volt_dc");
    // Two buckets of 10 s: 0..10 holds 1, 3, 2 and 10..20 holds 8.
    for (t, v) in [(1, "1"), (4, "3.0"), (9, "2"), (12, "8")] {
        put(
            &mut s,
            &reading("dmm1/main", "volt_dc", v, t, Trust::Measured),
            t,
        );
    }
    let b = s
        .downsample(&DownsampleQuery {
            series: a.clone(),
            from: UtcNanos::from_unix_nanos(0),
            to: UtcNanos::from_unix_nanos(20 * SEC),
            bucket_ns: 10 * SEC,
            as_of_version: None,
        })
        .unwrap();
    assert_eq!(b.buckets.len(), 2);
    let first = &b.buckets[0];
    assert_eq!(first.start.as_unix_nanos(), 0);
    assert_eq!(first.count, 3);
    assert_eq!(first.first.text(), "1");
    assert_eq!(first.last.text(), "2");
    assert_eq!(first.min.text(), "1");
    assert_eq!(
        first.max.text(),
        "3.0",
        "the exact text, not a reformatted double"
    );
    assert!((first.mean - 2.0).abs() < 1e-12);
    assert_eq!(first.versions, (1, 3));
    assert_eq!(b.buckets[1].start.as_unix_nanos(), 10 * SEC);
    assert_eq!(b.buckets[1].count, 1);
    // An as-of cut drops the fourth reading.
    let c = s
        .downsample(&DownsampleQuery {
            series: a.clone(),
            from: UtcNanos::from_unix_nanos(0),
            to: UtcNanos::from_unix_nanos(20 * SEC),
            bucket_ns: 10 * SEC,
            as_of_version: Some(3),
        })
        .unwrap();
    assert_eq!(c.buckets.len(), 1);
    let q = |bucket_ns, to_s| DownsampleQuery {
        series: a.clone(),
        from: UtcNanos::from_unix_nanos(0),
        to: UtcNanos::from_unix_nanos(to_s * SEC),
        bucket_ns,
        as_of_version: None,
    };
    assert!(matches!(
        s.downsample(&q(0, 20)),
        Err(StoreError::BadQuery(_))
    ));
    assert!(matches!(
        s.downsample(&q(-5, 20)),
        Err(StoreError::BadQuery(_))
    ));
    assert!(matches!(
        s.downsample(&q(1, 20)),
        Err(StoreError::BadQuery(_))
    ));
    assert!(matches!(
        s.downsample(&q(SEC, 0)),
        Err(StoreError::BadQuery(_))
    ));
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn rollover_deletes_the_oldest_segment_first_and_stays_in_budget() {
    let dir = scratch("roll");
    let cfg = small();
    let a = key("dmm1/main", "volt_dc");
    let mut s = open(&dir, cfg);
    let mut n = 0;
    while s.stats().rolled_segments < 3 {
        n += 1;
        put(
            &mut s,
            &reading(
                "dmm1/main",
                "volt_dc",
                &format!("{n}.25"),
                n,
                Trust::Measured,
            ),
            n,
        );
        assert!(n < 100_000, "rollover never happened");
    }
    let st = s.stats();
    assert!(
        st.segments >= 2 && st.segments <= cfg.max_bytes / cfg.segment_bytes + 1,
        "{st:?}"
    );
    assert!(st.bytes <= cfg.max_bytes + cfg.segment_bytes, "{st:?}");
    // What is kept is the newest: contiguous versions ending at n.
    let rows = range_all(&s, &a);
    let versions: Vec<u64> = rows.rows.iter().map(|r| r.version).collect();
    assert_eq!(*versions.last().unwrap(), n as u64);
    assert!(versions.windows(2).all(|w| w[1] == w[0] + 1));
    assert!(versions[0] > 1, "the oldest readings are gone");
    // The files on disk are the segments the store counts, and the names sort
    // in time order.
    let files = segment_files(&dir);
    assert_eq!(files.len() as u64, st.segments);
    // Every file is a plain 0600 file.
    for f in &files {
        let m = fs::metadata(f).unwrap();
        assert_eq!(m.permissions().mode() & 0o777, 0o600);
    }
    drop(s);
    let s2 = open(&dir, cfg);
    assert_eq!(range_all(&s2, &a).rows.len(), rows.rows.len());
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_series_keeps_counting_after_all_its_readings_have_rolled_away() {
    let dir = scratch("carry");
    let cfg = small();
    let quiet = key("dmm1/main", "volt_dc");
    let mut s = open(&dir, cfg);
    for n in 1..=3 {
        put(
            &mut s,
            &reading("dmm1/main", "volt_dc", "1", n, Trust::Measured),
            n,
        );
    }
    let mut n = 0;
    while s.stats().rolled_segments < 4 {
        n += 1;
        put(
            &mut s,
            &reading("pwr1/vbus", "volt_dc", "2", n, Trust::Unverified),
            n,
        );
        assert!(n < 100_000);
    }
    assert!(
        range_all(&s, &quiet).rows.is_empty(),
        "its readings are gone"
    );
    assert_eq!(
        s.series().iter().find(|i| i.key == quiet).unwrap().version,
        3
    );
    drop(s);
    let mut s = open(&dir, cfg);
    assert_eq!(
        s.series()
            .iter()
            .find(|i| i.key == quiet)
            .map(|i| i.version),
        Some(3),
        "the counter survived the restart"
    );
    put(
        &mut s,
        &reading("dmm1/main", "volt_dc", "7", 1_000, Trust::Measured),
        1_000,
    );
    assert_eq!(
        range_all(&s, &quiet).rows[0].version,
        4,
        "version 3 is never reused"
    );
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn the_age_budget_deletes_old_closed_segments_only() {
    let dir = scratch("age");
    let cfg = StoreConfig {
        max_age: Some(Duration::from_secs(100)),
        ..small()
    };
    let mut s = open(&dir, cfg);
    let mut n = 0;
    // Fill three segments at "recorded" times 0, 1, 2 ... seconds.
    while s.stats().segments < 3 {
        n += 1;
        put(
            &mut s,
            &reading("dmm1/main", "volt_dc", "1", n, Trust::Measured),
            n,
        );
    }
    assert_eq!(s.stats().rolled_segments, 0);
    // Much later, the idle housekeeping drops the closed ones and keeps the
    // newest, however old.
    s.maintain(UtcNanos::from_unix_nanos(1_000_000 * SEC));
    assert_eq!(s.stats().segments, 1);
    assert_eq!(s.stats().rolled_segments, 2);
    fs::remove_dir_all(&dir).unwrap();
}

/// Writes `n` readings and returns the store directory with the length of
/// the segment before and after the last one.
fn three_readings(tag: &str) -> (PathBuf, u64, u64) {
    let dir = scratch(tag);
    let mut s = open(&dir, StoreConfig::default());
    put(
        &mut s,
        &reading("dmm1/main", "volt_dc", "1", 1, Trust::Measured),
        1,
    );
    put(
        &mut s,
        &reading("dmm1/main", "volt_dc", "2", 2, Trust::Measured),
        2,
    );
    let before = fs::metadata(&segment_files(&dir)[0]).unwrap().len();
    put(
        &mut s,
        &reading("dmm1/main", "volt_dc", "3", 3, Trust::Measured),
        3,
    );
    drop(s);
    let after = fs::metadata(&segment_files(&dir)[0]).unwrap().len();
    (dir, before, after)
}

#[test]
fn a_write_cut_at_any_byte_leaves_a_readable_store() {
    let (src, before, after) = three_readings("tear-src");
    let a = key("dmm1/main", "volt_dc");
    let bytes = fs::read(&segment_files(&src)[0]).unwrap();
    for cut in before..=after {
        let dir = scratch("tear-run");
        fs::create_dir_all(dir.join(STORE_DIR)).unwrap();
        fs::set_permissions(dir.join(STORE_DIR), fs::Permissions::from_mode(0o700)).unwrap();
        let name = segment_files(&src)[0].file_name().unwrap().to_owned();
        let path = dir.join(STORE_DIR).join(name);
        fs::write(&path, &bytes[..usize::try_from(cut).unwrap()]).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        let mut s = open(&dir, StoreConfig::default());
        let want = if cut == after { 3 } else { 2 };
        let rows = range_all(&s, &a);
        assert_eq!(rows.rows.len(), want, "cut at {cut} of {after}");
        assert_eq!(rows.unreadable_bytes, 0);
        let st = s.stats();
        if cut == after || cut == before {
            assert_eq!((st.torn_tails, st.torn_bytes), (0, 0), "cut at {cut}");
        } else {
            assert_eq!(st.torn_tails, 1, "cut at {cut}");
            assert_eq!(st.torn_bytes, cut - before, "cut at {cut}");
            // The file was cut back to the last good record.
            assert_eq!(fs::metadata(&path).unwrap().len(), before);
        }
        assert_eq!(st.damaged_bytes, 0);
        // Never misread: what is there is exactly what was written.
        for (i, r) in rows.rows.iter().enumerate() {
            assert_eq!(r.value.text(), (i + 1).to_string());
            assert_eq!(r.version, (i + 1) as u64);
        }
        // And appending carries on with the next version.
        put(
            &mut s,
            &reading("dmm1/main", "volt_dc", "9", 9, Trust::Measured),
            9,
        );
        assert_eq!(
            range_all(&s, &a).rows.last().unwrap().version,
            (want + 1) as u64
        );
        drop(s);
        let s = open(&dir, StoreConfig::default());
        assert_eq!(range_all(&s, &a).rows.len(), want + 1);
        assert_eq!(s.stats().torn_tails, 0, "the repair was complete");
        fs::remove_dir_all(&dir).unwrap();
    }
    fs::remove_dir_all(&src).unwrap();
}

#[test]
fn a_zero_filled_tail_is_a_torn_tail_but_other_trailing_bytes_are_damage() {
    use std::io::Write as _;
    let a = key("dmm1/main", "volt_dc");
    // Zero fill, longer than any frame.
    let (dir, _, after) = three_readings("zero");
    let path = segment_files(&dir)[0].clone();
    fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap()
        .write_all(&[0u8; 4000])
        .unwrap();
    let s = open(&dir, StoreConfig::default());
    assert_eq!(range_all(&s, &a).rows.len(), 3);
    assert_eq!((s.stats().torn_tails, s.stats().torn_bytes), (1, 4000));
    assert_eq!(fs::metadata(&path).unwrap().len(), after);
    fs::remove_dir_all(&dir).unwrap();

    // 4000 bytes that are not zeros and not one frame cannot be one torn
    // write: counted as damage, the file left as it is, appends go elsewhere.
    let (dir, _, after) = three_readings("junk");
    let path = segment_files(&dir)[0].clone();
    fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap()
        .write_all(&[0xA5u8; 4000])
        .unwrap();
    let mut s = open(&dir, StoreConfig::default());
    assert_eq!(range_all(&s, &a).rows.len(), 3);
    assert_eq!(s.stats().torn_tails, 0);
    assert_eq!(s.stats().damaged_bytes, 4000);
    assert_eq!(fs::metadata(&path).unwrap().len(), after + 4000);
    put(
        &mut s,
        &reading("dmm1/main", "volt_dc", "4", 4, Trust::Measured),
        4,
    );
    assert_eq!(
        segment_files(&dir).len(),
        2,
        "a new segment, the damaged one untouched"
    );
    let rows = range_all(&s, &a);
    assert_eq!(rows.rows.len(), 4);
    assert_eq!(rows.rows[3].version, 4);
    assert_eq!(
        rows.unreadable_bytes, 4000,
        "reads say what they could not read"
    );
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_flipped_bit_in_the_middle_stops_the_read_there_and_never_misreads() {
    let (dir, before, _) = three_readings("flip");
    let a = key("dmm1/main", "volt_dc");
    let path = segment_files(&dir)[0].clone();
    let mut bytes = fs::read(&path).unwrap();
    // Inside the second data record (the third frame).
    let at = usize::try_from(before).unwrap() - 8;
    bytes[at] ^= 0x04;
    fs::write(&path, &bytes).unwrap();
    let s = open(&dir, StoreConfig::default());
    let rows = range_all(&s, &a);
    // Only the first reading survives; the two behind the damage are not read.
    assert_eq!(rows.rows.len(), 1);
    assert_eq!(rows.rows[0].value.text(), "1");
    assert!(s.stats().damaged_bytes > 0);
    assert_eq!(s.stats().torn_tails, 0);
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_failed_write_is_recovered_on_the_next_record() {
    use std::io::Write as _;
    let (dir, before, _) = three_readings("fail");
    let a = key("dmm1/main", "volt_dc");
    let mut s = open(&dir, StoreConfig::default());
    // A write that went half way: part of a frame at the end of the file.
    let path = segment_files(&dir)[0].clone();
    fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap()
        .write_all(&[7, 0, 1, 2, 3])
        .unwrap();
    s.needs_recovery = true;
    put(
        &mut s,
        &reading("dmm1/main", "volt_dc", "4", 4, Trust::Measured),
        4,
    );
    assert_eq!(s.stats().torn_tails, 1);
    assert_eq!(s.stats().torn_bytes, 5);
    assert!(before < fs::metadata(&path).unwrap().len());
    let rows = range_all(&s, &a);
    assert_eq!(rows.rows.len(), 4);
    assert_eq!(rows.unreadable_bytes, 0);
    drop(s);
    assert_eq!(
        range_all(&open(&dir, StoreConfig::default()), &a)
            .rows
            .len(),
        4
    );
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn the_fence_refuses_a_state_directory_that_is_not_private() {
    let dir = scratch("fence-state");
    let me = current_uid();
    let now = UtcNanos::from_unix_nanos(0);
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(
        ReadingStore::open(&dir, me, StoreConfig::default(), now).unwrap_err(),
        StoreError::StateDir
    );
    assert!(!dir.join(STORE_DIR).exists(), "nothing was created");
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
    // Another user's directory.
    assert_eq!(
        ReadingStore::open(&dir, me.wrapping_add(1), StoreConfig::default(), now).unwrap_err(),
        StoreError::StateDir
    );
    // A positive control: the same directory opens for its owner, and the
    // store directory it makes is 0700.
    let s = ReadingStore::open(&dir, me, StoreConfig::default(), now).unwrap();
    drop(s);
    let m = fs::metadata(dir.join(STORE_DIR)).unwrap();
    assert_eq!(m.permissions().mode() & 0o777, 0o700);
    // A link where the state directory should be.
    let link = dir.with_extension("link");
    let _ = fs::remove_file(&link);
    std::os::unix::fs::symlink(&dir, &link).unwrap();
    assert_eq!(
        ReadingStore::open(&link, me, StoreConfig::default(), now).unwrap_err(),
        StoreError::StateDir
    );
    fs::remove_file(&link).unwrap();
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn the_fence_refuses_a_store_directory_or_file_that_is_reachable_or_a_link() {
    let me = current_uid();
    let now = UtcNanos::from_unix_nanos(0);
    let cfg = StoreConfig::default();

    // The store directory with a group bit.
    let dir = scratch("fence-dir");
    drop(ReadingStore::open(&dir, me, cfg, now).unwrap());
    fs::set_permissions(dir.join(STORE_DIR), fs::Permissions::from_mode(0o710)).unwrap();
    assert_eq!(
        ReadingStore::open(&dir, me, cfg, now).unwrap_err(),
        StoreError::StoreDir
    );
    fs::remove_dir_all(&dir).unwrap();

    // The store directory a link.
    let dir = scratch("fence-dirlink");
    let elsewhere = scratch("fence-elsewhere");
    std::os::unix::fs::symlink(&elsewhere, dir.join(STORE_DIR)).unwrap();
    assert_eq!(
        ReadingStore::open(&dir, me, cfg, now).unwrap_err(),
        StoreError::StoreDir
    );
    fs::remove_dir_all(&dir).unwrap();
    fs::remove_dir_all(&elsewhere).unwrap();

    // The store directory a file.
    let dir = scratch("fence-dirfile");
    fs::write(dir.join(STORE_DIR), b"x").unwrap();
    assert_eq!(
        ReadingStore::open(&dir, me, cfg, now).unwrap_err(),
        StoreError::StoreDir
    );
    fs::remove_dir_all(&dir).unwrap();

    // A segment readable by others, and one that is a link.
    let (dir, _, _) = three_readings("fence-file");
    let seg = segment_files(&dir)[0].clone();
    fs::set_permissions(&seg, fs::Permissions::from_mode(0o644)).unwrap();
    assert!(matches!(
        ReadingStore::open(&dir, me, cfg, now).unwrap_err(),
        StoreError::Tree(_)
    ));
    fs::set_permissions(&seg, fs::Permissions::from_mode(0o600)).unwrap();
    drop(ReadingStore::open(&dir, me, cfg, now).unwrap());
    let moved = dir.join("moved");
    fs::rename(&seg, &moved).unwrap();
    std::os::unix::fs::symlink(&moved, &seg).unwrap();
    assert!(matches!(
        ReadingStore::open(&dir, me, cfg, now).unwrap_err(),
        StoreError::Tree(_)
    ));
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn unusable_budgets_are_refused() {
    let dir = scratch("cfg");
    let now = UtcNanos::from_unix_nanos(0);
    for cfg in [
        StoreConfig {
            segment_bytes: 100,
            ..StoreConfig::default()
        },
        StoreConfig {
            max_bytes: 4096,
            segment_bytes: 4096,
            ..StoreConfig::default()
        },
        StoreConfig {
            max_bytes: u64::MAX,
            ..StoreConfig::default()
        },
    ] {
        assert_eq!(
            ReadingStore::open(&dir, current_uid(), cfg, now).unwrap_err(),
            StoreError::Config
        );
    }
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn no_device_text_reaches_the_disk() {
    let dir = scratch("text");
    let mut s = open(&dir, StoreConfig::default());
    let id = Identity {
        instrument_id: Ident::new("dmm1").unwrap(),
        kind: InstrumentKind::Multimeter,
        endpoint: "/dev/ttyFAKE0".to_owned(),
        claimed: Some(WorldText::new("VENDOR,MODEL-XYZ,SN-SECRET-123,FW9", 256)),
        model: Some(WorldText::new("MODEL-XYZ", 64)),
        serial: Some(WorldText::new("SN-SECRET-123", 64)),
        firmware: Some(WorldText::new("FW9", 64)),
    };
    let fp = identity_fingerprint(Some(&id));
    assert_ne!(fp, 0);
    let mut other = id.clone();
    other.serial = Some(WorldText::new("SN-OTHER-999", 64));
    assert_ne!(
        identity_fingerprint(Some(&other)),
        fp,
        "another unit, another fingerprint"
    );
    assert_eq!(
        identity_fingerprint(Some(&id.clone())),
        fp,
        "and it is stable"
    );
    assert_eq!(identity_fingerprint(None), 0);
    let r = reading("dmm1/main", "volt_dc", "5", 1, Trust::Measured);
    let inst = Ident::new("dmm1").unwrap();
    s.record(&Entry {
        instrument: &inst,
        identity: fp,
        freshness: Freshness::Fresh,
        now: UtcNanos::from_unix_nanos(SEC),
        reading: &r,
    })
    .unwrap();
    drop(s);
    let bytes = fs::read(&segment_files(&dir)[0]).unwrap();
    for needle in [
        "MODEL-XYZ",
        "SN-SECRET-123",
        "FW9",
        "RAW-PAYLOAD-1",
        "MEAS?",
        "fake-label",
        "ttyFAKE0",
    ] {
        assert!(
            !bytes.windows(needle.len()).any(|w| w == needle.as_bytes()),
            "{needle} reached the disk"
        );
    }
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn freshness_is_classified_against_the_stale_bound_and_the_clock() {
    let r = reading("dmm1/main", "volt_dc", "5", 100, Trust::Measured);
    let inst = Ident::new("dmm1").unwrap();
    let at = |now_s: i64, bound: u64| {
        recorder::freshness_for_test(
            &crate::host::ReadingOrigin {
                instrument: &inst,
                identity: None,
                now: UtcNanos::from_unix_nanos(now_s * SEC),
                stale_after_ms: bound,
            },
            &r,
        )
    };
    assert_eq!(at(100, 5_000), Freshness::Fresh);
    assert_eq!(
        at(105, 5_000),
        Freshness::Fresh,
        "exactly the bound is fresh"
    );
    assert_eq!(at(106, 5_000), Freshness::Stale);
    assert_eq!(at(99, 5_000), Freshness::Future, "the clock stepped back");
}

#[test]
fn unrelated_files_in_the_store_directory_are_left_alone_and_counted() {
    let dir = scratch("foreign");
    drop(open(&dir, StoreConfig::default()));
    let f = dir.join(STORE_DIR).join("notes.txt");
    fs::write(&f, b"x").unwrap();
    fs::set_permissions(&f, fs::Permissions::from_mode(0o600)).unwrap();
    let s = open(&dir, StoreConfig::default());
    assert_eq!(s.stats().foreign_files, 1);
    assert!(f.exists());
    fs::remove_dir_all(&dir).unwrap();
}
