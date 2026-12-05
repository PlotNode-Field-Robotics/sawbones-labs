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

/// Defaults, but every record is synced at once, so it can be read at once.
fn quick() -> StoreConfig {
    StoreConfig {
        sync_every: Duration::ZERO,
        ..StoreConfig::default()
    }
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
    let mut s = open(&dir, quick());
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
    let mut s = open(&dir, quick());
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
    let mut s = open(&dir, quick());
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
    assert!((first.mean.unwrap() - 2.0).abs() < 1e-12);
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
    let mut s = open(&dir, quick());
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
        let mut s = open(&dir, quick());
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
        let s = open(&dir, quick());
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
    let s = open(&dir, quick());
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
    let mut s = open(&dir, quick());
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
    let s = open(&dir, quick());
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
    let mut s = open(&dir, quick());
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
    assert_eq!(range_all(&open(&dir, quick()), &a).rows.len(), 4);
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn the_fence_refuses_a_state_directory_that_is_not_private() {
    let dir = scratch("fence-state");
    let me = current_uid();
    let now = UtcNanos::from_unix_nanos(0);
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(
        ReadingStore::open(&dir, me, quick(), now).unwrap_err(),
        StoreError::StateDir
    );
    assert!(!dir.join(STORE_DIR).exists(), "nothing was created");
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
    // Another user's directory.
    assert_eq!(
        ReadingStore::open(&dir, me.wrapping_add(1), quick(), now).unwrap_err(),
        StoreError::StateDir
    );
    // A positive control: the same directory opens for its owner, and the
    // store directory it makes is 0700.
    let s = ReadingStore::open(&dir, me, quick(), now).unwrap();
    drop(s);
    let m = fs::metadata(dir.join(STORE_DIR)).unwrap();
    assert_eq!(m.permissions().mode() & 0o777, 0o700);
    // A link where the state directory should be.
    let link = dir.with_extension("link");
    let _ = fs::remove_file(&link);
    std::os::unix::fs::symlink(&dir, &link).unwrap();
    assert_eq!(
        ReadingStore::open(&link, me, quick(), now).unwrap_err(),
        StoreError::StateDir
    );
    fs::remove_file(&link).unwrap();
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn the_fence_refuses_a_store_directory_or_file_that_is_reachable_or_a_link() {
    let me = current_uid();
    let now = UtcNanos::from_unix_nanos(0);
    let cfg = quick();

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
    let mut s = open(&dir, quick());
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
    drop(open(&dir, quick()));
    let f = dir.join(STORE_DIR).join("notes.txt");
    fs::write(&f, b"x").unwrap();
    fs::set_permissions(&f, fs::Permissions::from_mode(0o600)).unwrap();
    let s = open(&dir, quick());
    assert_eq!(s.stats().foreign_files, 1);
    assert!(f.exists());
    fs::remove_dir_all(&dir).unwrap();
}

// ---- round 2 (review of PR #377) ----

use std::cell::RefCell;
use std::rc::Rc;

/// A copy of the store under `state` as a power cut would leave it: only the
/// segments in `keep` (by position, oldest first), the last of them cut to
/// `newest_len` bytes. Returns the new state directory.
fn power_cut_copy(state: &Path, tag: &str, skip_oldest: bool, newest_len: u64) -> PathBuf {
    let dst = scratch(tag);
    let out = dst.join(STORE_DIR);
    fs::create_dir_all(&out).unwrap();
    fs::set_permissions(&out, fs::Permissions::from_mode(0o700)).unwrap();
    let files = segment_files(state);
    let kept: Vec<&PathBuf> = files.iter().skip(usize::from(skip_oldest)).collect();
    for (n, f) in kept.iter().enumerate() {
        let mut bytes = fs::read(f).unwrap();
        if n + 1 == kept.len() {
            bytes.truncate(usize::try_from(newest_len).unwrap());
        }
        let to = out.join(f.file_name().unwrap());
        fs::write(&to, bytes).unwrap();
        fs::set_permissions(&to, fs::Permissions::from_mode(0o600)).unwrap();
    }
    dst
}

#[test]
fn a_power_cut_just_after_a_rollover_never_restarts_a_series() {
    // R377-1. The carried-forward definition of a quiet series must be on disk
    // before the segment that held its only other definition is removed. The
    // hook runs at the moment of the unlink and builds the disk a cut right
    // after it would leave: the oldest segment gone, the newest cut back to
    // what had been synced.
    let dir = scratch("cut-roll");
    let cfg = StoreConfig {
        // Never due on its own: only the rollover's own sync can make the
        // definitions durable.
        sync_every: Duration::from_secs(3600),
        ..small()
    };
    let quiet = key("dmm1/main", "volt_dc");
    let mut s = open(&dir, cfg);
    for n in 1..=3 {
        put(
            &mut s,
            &reading("dmm1/main", "volt_dc", "1", n, Trust::Measured),
            n,
        );
    }
    let cuts: Rc<RefCell<Vec<(PathBuf, u64, u64)>>> = Rc::default();
    let seen = Rc::clone(&cuts);
    let state = dir.clone();
    s.before_unlink = Some(Box::new(move |st: &ReadingStore| {
        let synced = st.segments.back().unwrap().synced_len;
        let valid = st.segments.back().unwrap().valid_len;
        let n = seen.borrow().len();
        let copy = power_cut_copy(&state, &format!("cut-roll-{n}"), true, synced);
        seen.borrow_mut().push((copy, synced, valid));
    }));
    let mut n = 0;
    while s.stats().rolled_segments < 2 {
        n += 1;
        put(
            &mut s,
            &reading("pwr1/vbus", "volt_dc", "2", n, Trust::Unverified),
            n,
        );
        assert!(n < 100_000);
    }
    let cuts = cuts.borrow();
    assert!(!cuts.is_empty(), "no segment was removed");
    for (copy, synced, valid) in cuts.iter() {
        assert_eq!(
            synced, valid,
            "the newest segment was not synced before the unlink"
        );
        let mut after = open(copy, cfg);
        assert_eq!(
            after
                .series()
                .iter()
                .find(|i| i.key == quiet)
                .map(|i| i.version),
            Some(3),
            "the quiet series lost its counter in a cut after the unlink"
        );
        put(
            &mut after,
            &reading("dmm1/main", "volt_dc", "7", 99, Trust::Measured),
            99,
        );
        after.flush();
        assert_eq!(range_all(&after, &quiet).rows.last().unwrap().version, 4);
        fs::remove_dir_all(copy).unwrap();
    }
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_version_is_served_only_once_it_is_synced_and_then_survives_a_cut() {
    // R377-3.
    let dir = scratch("served");
    let cfg = StoreConfig {
        sync_every: Duration::from_secs(3600),
        ..StoreConfig::default()
    };
    let a = key("dmm1/main", "volt_dc");
    let mut s = open(&dir, cfg);
    put(
        &mut s,
        &reading("dmm1/main", "volt_dc", "1.000", 1, Trust::Measured),
        1,
    );
    // The first record is synced (nothing was synced before it). The second
    // is inside the sync window.
    put(
        &mut s,
        &reading("dmm1/main", "volt_dc", "2.000", 2, Trust::Measured),
        2,
    );
    assert_eq!(s.latest_of(&a).unwrap().version, 1, "v2 is not on disk yet");
    assert_eq!(s.latest().len(), 1);
    assert_eq!(s.series()[0].version, 1);
    let rows = range_all(&s, &a);
    assert_eq!((rows.rows.len(), rows.version), (1, 1));
    assert_eq!(rows.rows[0].value.text(), "1.000");
    // A cut now loses v2. Nothing that was served changes: v1 is v1, and v2
    // was never shown.
    let synced = s.segments.back().unwrap().synced_len;
    let copy = power_cut_copy(&dir, "served-cut", false, synced);
    let mut after = open(&copy, cfg);
    assert_eq!(range_all(&after, &a).rows[0].value.text(), "1.000");
    put(
        &mut after,
        &reading("dmm1/main", "volt_dc", "9.999", 3, Trust::Measured),
        3,
    );
    after.flush();
    assert_eq!(after.latest_of(&a).unwrap().version, 2);
    assert_eq!(after.latest_of(&a).unwrap().value.text(), "9.999");
    drop(after);
    fs::remove_dir_all(&copy).unwrap();
    // The sync makes v2 readable, and from then on it is on disk: a cut at
    // any later point keeps it, with the same value.
    s.flush();
    assert_eq!(s.latest_of(&a).unwrap().version, 2);
    assert_eq!(s.latest_of(&a).unwrap().value.text(), "2.000");
    assert_eq!(range_all(&s, &a).rows.len(), 2);
    let synced = s.segments.back().unwrap().synced_len;
    let copy = power_cut_copy(&dir, "served-cut2", false, synced);
    let after = open(&copy, cfg);
    let rows = range_all(&after, &a);
    assert_eq!(rows.rows.len(), 2);
    assert_eq!(
        rows.rows[1].value.text(),
        "2.000",
        "a served version came back different"
    );
    fs::remove_dir_all(&copy).unwrap();
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn what_is_found_at_open_is_synced_before_it_is_shown() {
    let (dir, _, _) = three_readings("open-sync");
    let s = open(&dir, quick());
    assert_eq!(
        s.latest_of(&key("dmm1/main", "volt_dc")).unwrap().version,
        3
    );
    assert_eq!(s.series()[0].version, 3);
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn reads_after_a_version_agree_with_a_full_listing() {
    // R377-5: the index may only change how much is read, never the answer.
    let dir = scratch("index");
    let cfg = StoreConfig {
        max_bytes: 64 * 65_536,
        segment_bytes: 65_536,
        ..quick()
    };
    let a = key("dmm1/main", "volt_dc");
    let mut s = open(&dir, cfg);
    for n in 1..=3_000 {
        put(
            &mut s,
            &reading("dmm1/main", "volt_dc", &format!("{n}"), n, Trust::Measured),
            n,
        );
        put(
            &mut s,
            &reading("pwr1/vbus", "volt_dc", "5", n, Trust::Measured),
            n,
        );
    }
    assert!(s.stats().segments >= 3, "{:?}", s.stats());
    let all = range_all(&s, &a);
    assert_eq!(all.rows.len(), 3_000);
    for after in [0u64, 1, 126, 127, 128, 129, 500, 1_000, 2_999, 3_000, 5_000] {
        let want: Vec<u64> = (1..=3_000).filter(|v| *v > after).collect();
        let got = s
            .range(&RangeQuery {
                series: a.clone(),
                from: UtcNanos::from_unix_nanos(0),
                to: UtcNanos::from_unix_nanos(i64::MAX),
                as_of_version: None,
                after_version: Some(after),
                limit: MAX_ROWS,
            })
            .unwrap();
        let got: Vec<u64> = got.rows.iter().map(|r| r.version).collect();
        assert_eq!(got, want, "after {after}");
    }
    // A time window and an as-of cut together.
    let got = s
        .range(&RangeQuery {
            series: a.clone(),
            from: UtcNanos::from_unix_nanos(1_000 * SEC),
            to: UtcNanos::from_unix_nanos(2_000 * SEC),
            as_of_version: Some(1_500),
            after_version: Some(1_200),
            limit: MAX_ROWS,
        })
        .unwrap();
    let got: Vec<u64> = got.rows.iter().map(|r| r.version).collect();
    assert_eq!(got, (1_201..=1_500).collect::<Vec<u64>>());
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn paging_across_a_rollover_says_it_skipped() {
    // R377-6.
    let dir = scratch("gap");
    let cfg = small();
    let a = key("dmm1/main", "volt_dc");
    let mut s = open(&dir, cfg);
    for n in 1..=20 {
        put(
            &mut s,
            &reading("dmm1/main", "volt_dc", "1", n, Trust::Measured),
            n,
        );
    }
    let q = |after| RangeQuery {
        series: a.clone(),
        from: UtcNanos::from_unix_nanos(0),
        to: UtcNanos::from_unix_nanos(i64::MAX),
        as_of_version: None,
        after_version: after,
        limit: 10,
    };
    let p1 = s.range(&q(None)).unwrap();
    assert_eq!(p1.next_after, Some(10));
    assert!(!p1.gap);
    let p2 = s.range(&q(p1.next_after)).unwrap();
    assert!(!p2.gap, "nothing has rolled yet: {p2:?}");
    // Roll everything of the series away, then ask for the next page.
    let mut n = 20;
    while s.stats().rolled_segments < 6 {
        n += 1;
        put(
            &mut s,
            &reading("dmm1/main", "volt_dc", "1", n, Trust::Measured),
            n,
        );
        assert!(n < 100_000);
    }
    let p3 = s.range(&q(p1.next_after)).unwrap();
    assert!(p3.oldest_version > 11, "{p3:?}");
    assert!(p3.gap, "the skipped versions were not reported: {p3:?}");
    assert_eq!(p3.rows[0].version, p3.oldest_version);
    // From the oldest version on there is no gap.
    let p4 = s.range(&q(Some(p3.oldest_version - 1))).unwrap();
    assert!(!p4.gap);
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_failed_directory_sync_does_not_stop_later_appends() {
    // R377-7.
    let dir = scratch("dirsync");
    let a = key("dmm1/main", "volt_dc");
    let mut s = open(&dir, small());
    put(
        &mut s,
        &reading("dmm1/main", "volt_dc", "1", 1, Trust::Measured),
        1,
    );
    s.fail_dir_syncs = 1;
    let mut n = 1;
    while s.stats().segments < 2 {
        n += 1;
        put(
            &mut s,
            &reading("dmm1/main", "volt_dc", "1", n, Trust::Measured),
            n,
        );
        assert!(n < 10_000);
    }
    assert_eq!(s.stats().sync_failures, 1, "the failure is counted");
    assert_eq!(s.stats().write_failures, 0, "and is not a failed append");
    for k in 1..=50 {
        put(
            &mut s,
            &reading("dmm1/main", "volt_dc", "1", n + k, Trust::Measured),
            n + k,
        );
    }
    assert!(
        !s.dir_dirty,
        "the directory entry was synced at a later sync"
    );
    let total = n + 50;
    let rows = range_all(&s, &a);
    assert_eq!(rows.rows.len(), usize::try_from(total).unwrap());
    drop(s);
    let s = open(&dir, small());
    assert_eq!(
        range_all(&s, &a).rows.len(),
        usize::try_from(total).unwrap()
    );
    fs::remove_dir_all(&dir).unwrap();
}

/// Writes a segment holding a header, the given definition and any further
/// frames, as a store would, into a new state directory.
fn forged(tag: &str, def_next_seq: u64, extra: &[format::DataRec]) -> PathBuf {
    let dir = scratch(tag);
    let out = dir.join(STORE_DIR);
    fs::create_dir_all(&out).unwrap();
    fs::set_permissions(&out, fs::Permissions::from_mode(0o700)).unwrap();
    let mut buf = Vec::new();
    format::push_frame(
        &mut buf,
        &format::encode_header(&Header {
            store_id: 5,
            first_gseq: 1,
            created_ns: 0,
        }),
    );
    format::push_frame(
        &mut buf,
        &format::encode_series(&SeriesDef {
            sidx: 0,
            next_seq: def_next_seq,
            key: key("dmm1/main", "volt_dc"),
        }),
    );
    for d in extra {
        format::push_frame(&mut buf, &format::encode_data(d));
    }
    let path = out.join(segment_name(1));
    fs::write(&path, buf).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    dir
}

fn data(seq: u64) -> format::DataRec {
    format::DataRec {
        sidx: 0,
        seq,
        recorded_at: UtcNanos::from_unix_nanos(SEC),
        received_at: UtcNanos::from_unix_nanos(SEC),
        identity: 1,
        trust: Trust::Measured,
        freshness: Freshness::Fresh,
        time_quality: TimeQuality::HostReceive,
        value: DecimalValue::parse("1").unwrap(),
    }
}

#[test]
fn a_series_at_the_end_of_its_versions_refuses_instead_of_repeating() {
    // R377-8.
    let a = key("dmm1/main", "volt_dc");
    let dir = forged("full", u64::MAX, &[]);
    let mut s = open(&dir, quick());
    let inst = Ident::new("dmm1").unwrap();
    let r = reading("dmm1/main", "volt_dc", "1", 1, Trust::Measured);
    let e = Entry {
        instrument: &inst,
        identity: 1,
        freshness: Freshness::Fresh,
        now: UtcNanos::from_unix_nanos(SEC),
        reading: &r,
    };
    assert_eq!(s.record(&e), Err(StoreError::SeriesFull));
    assert_eq!(s.record(&e), Err(StoreError::SeriesFull));
    assert_eq!(s.stats().appended, 0);
    assert_eq!(
        s.stats().write_failures,
        0,
        "a refusal is not a failed write"
    );
    assert!(range_all(&s, &a).rows.is_empty());
    // Other series are not affected.
    put(
        &mut s,
        &reading("pwr1/vbus", "volt_dc", "1", 1, Trust::Measured),
        1,
    );
    fs::remove_dir_all(&dir).unwrap();

    // A stored version at the very end cannot have been given out: damage.
    let dir = forged("full2", 1, &[data(1), data(u64::MAX)]);
    let s = open(&dir, quick());
    assert_eq!(range_all(&s, &a).rows.len(), 1);
    assert!(s.stats().damaged_bytes > 0);
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn downsample_compares_values_exactly_and_the_mean_cannot_overflow() {
    // R377-9.
    let dir = scratch("exact");
    let mut s = open(&dir, quick());
    let a = key("dmm1/main", "volt_dc");
    for (t, v) in [
        (1, "9007199254740992"),
        (2, "9007199254740993"),
        (3, "9007199254740991"),
    ] {
        put(
            &mut s,
            &reading("dmm1/main", "volt_dc", v, t, Trust::Measured),
            t,
        );
    }
    let q = |from_s: i64, to_s: i64| DownsampleQuery {
        series: a.clone(),
        from: UtcNanos::from_unix_nanos(from_s * SEC),
        to: UtcNanos::from_unix_nanos(to_s * SEC),
        bucket_ns: 100 * SEC,
        as_of_version: None,
    };
    let b = s.downsample(&q(0, 100)).unwrap();
    assert_eq!(b.buckets[0].max.text(), "9007199254740993");
    assert_eq!(b.buckets[0].min.text(), "9007199254740991");
    for (t, v) in [(101, "1e308"), (102, "1e308"), (103, "1e308")] {
        put(
            &mut s,
            &reading("dmm1/main", "volt_dc", v, t, Trust::Measured),
            t,
        );
    }
    for (t, v) in [
        (201, "1e308"),
        (202, "-1e308"),
        (203, "1e308"),
        (204, "-1e308"),
    ] {
        put(
            &mut s,
            &reading("dmm1/main", "volt_dc", v, t, Trust::Measured),
            t,
        );
    }
    let b = s.downsample(&q(100, 300)).unwrap();
    let m = b.buckets[0].mean.expect("finite");
    assert!(m.is_finite() && (m - 1e308).abs() < 1e293, "{m}");
    assert_eq!(b.buckets[0].max.text(), "1e308");
    let m = b.buckets[1].mean.expect("finite");
    assert!(m.abs() < 1e300, "{m}");
    assert_eq!(b.buckets[1].min.text(), "-1e308");
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn peek_has_the_fence_of_open_and_agrees_with_the_store() {
    // R377-10.
    let me = current_uid();
    let dir = scratch("peek");
    assert!(peek_versions(&dir, me).unwrap().is_empty(), "no store yet");
    assert!(!dir.join(STORE_DIR).exists(), "a peek creates nothing");
    let mut s = open(&dir, quick());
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
    let peeked = peek_versions(&dir, me).unwrap();
    assert_eq!(peeked.get(&key("dmm1/main", "volt_dc")), Some(&2));
    drop(s);
    // Another user's state directory, one with a group bit, a store
    // directory that is a link: all refused, as open refuses them.
    assert_eq!(
        peek_versions(&dir, me.wrapping_add(1)).unwrap_err(),
        StoreError::StateDir
    );
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(peek_versions(&dir, me).unwrap_err(), StoreError::StateDir);
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
    let other = scratch("peek-other");
    drop(open(&other, quick()));
    fs::remove_dir_all(dir.join(STORE_DIR)).unwrap();
    std::os::unix::fs::symlink(other.join(STORE_DIR), dir.join(STORE_DIR)).unwrap();
    assert_eq!(peek_versions(&dir, me).unwrap_err(), StoreError::StoreDir);
    assert_eq!(
        ReadingStore::open(&dir, me, quick(), UtcNanos::from_unix_nanos(0)).unwrap_err(),
        StoreError::StoreDir
    );
    fs::remove_dir_all(&dir).unwrap();
    fs::remove_dir_all(&other).unwrap();
}

// ---- round 3 (second review of PR #377) ----

fn try_put(s: &mut ReadingStore, r: &Reading, now_s: i64) -> Result<(), StoreError> {
    let inst = Ident::new(r.source_id().as_str().split('/').next().unwrap()).unwrap();
    s.record(&Entry {
        instrument: &inst,
        identity: 77,
        freshness: Freshness::Fresh,
        now: UtcNanos::from_unix_nanos(now_s * SEC),
        reading: r,
    })
}

fn slow() -> StoreConfig {
    StoreConfig {
        sync_every: Duration::from_secs(3600),
        ..StoreConfig::default()
    }
}

#[test]
fn nothing_is_served_as_durable_after_a_failed_write_without_a_real_sync() {
    // R377-12, the reviewer's sequence: v1 synced, v2 inside the sync window,
    // v3's write fails, a tick, then a power cut. A served version must be on
    // disk whatever the failure did to the file handle.
    let dir = scratch("r3-failed-write");
    let a = key("dmm1/main", "volt_dc");
    let mut s = open(&dir, slow());
    put(
        &mut s,
        &reading("dmm1/main", "volt_dc", "1.000", 1, Trust::Measured),
        1,
    );
    put(
        &mut s,
        &reading("dmm1/main", "volt_dc", "2.000", 2, Trust::Measured),
        2,
    );
    assert_eq!(s.latest_of(&a).unwrap().version, 1);
    s.fail_writes = 1;
    let r = reading("dmm1/main", "volt_dc", "3.000", 3, Trust::Measured);
    assert!(try_put(&mut s, &r, 3).is_err());
    // The tick: the recovery's sync fails, so v2 stays unserved.
    s.fail_active_syncs = 1;
    s.maintain(UtcNanos::from_unix_nanos(10_000 * SEC));
    assert_eq!(
        s.latest_of(&a).unwrap().version,
        1,
        "v2 was shown with no sync"
    );
    assert_eq!(range_all(&s, &a).rows.len(), 1);
    assert_eq!(s.series()[0].version, 1);
    // A cut here: v2 may be lost, and it was never shown.
    let synced = s.segments.back().map_or(0, |g| g.synced_len);
    let copy = power_cut_copy(&dir, "r3-failed-write-cut", false, synced);
    let mut after = open(&copy, slow());
    put(
        &mut after,
        &reading("dmm1/main", "volt_dc", "9.999", 4, Trust::Measured),
        4,
    );
    after.flush();
    assert_eq!(after.latest_of(&a).unwrap().value.text(), "9.999");
    drop(after);
    fs::remove_dir_all(&copy).unwrap();
    // The next tick recovers, syncs for real and only then shows v2, and from
    // then on a cut keeps it.
    s.maintain(UtcNanos::from_unix_nanos(20_000 * SEC));
    assert_eq!(s.latest_of(&a).unwrap().version, 2);
    let synced = s.segments.back().unwrap().synced_len;
    assert_eq!(synced, s.segments.back().unwrap().valid_len);
    let copy = power_cut_copy(&dir, "r3-failed-write-cut2", false, synced);
    let after = open(&copy, slow());
    assert_eq!(range_all(&after, &a).rows[1].value.text(), "2.000");
    fs::remove_dir_all(&copy).unwrap();
    // The failed write cost the third reading nothing but the attempt.
    put(
        &mut s,
        &reading("dmm1/main", "volt_dc", "3.000", 3, Trust::Measured),
        30_000,
    );
    s.flush();
    assert_eq!(s.latest_of(&a).unwrap().version, 3);
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn what_is_found_at_open_is_not_shown_until_every_segment_is_synced() {
    // R377-12, the open path: a damaged newest segment has no file to
    // append to, and what it holds must still be synced before it is shown.
    let (dir, before, _) = three_readings("r3-open");
    let seg = &segment_files(&dir)[0];
    let mut bytes = fs::read(seg).unwrap();
    // Inside the second reading, with a third behind it: damage, not a torn
    // tail.
    let mid = usize::try_from(before).unwrap() - 10;
    bytes[mid] ^= 0x40;
    fs::write(seg, bytes).unwrap();
    let a = key("dmm1/main", "volt_dc");
    FAIL_PATH_SYNCS.with(|c| c.set(1000));
    let mut s = open(&dir, quick());
    FAIL_PATH_SYNCS.with(|c| c.set(0));
    assert!(s.stats().damaged_bytes > 0);
    assert!(
        s.active.is_none(),
        "a damaged newest segment is not appended to"
    );
    assert!(s.latest().is_empty(), "shown with no successful sync");
    assert!(s.latest_of(&a).is_none());
    assert_eq!(s.series()[0].version, 0);
    assert!(s.stats().sync_failures > 0);
    // The syncs succeed later: now it is shown.
    s.flush();
    assert_eq!(s.latest_of(&a).unwrap().version, 1);
    fs::remove_dir_all(&dir).unwrap();

    // And a normal open does sync them (and the directory) first.
    let (dir, _, _) = three_readings("r3-open2");
    PATH_SYNCS.with(|c| c.set(0));
    let s = open(&dir, quick());
    assert!(
        PATH_SYNCS.with(std::cell::Cell::get) >= 1,
        "no segment was synced"
    );
    assert!(!s.dir_dirty);
    assert_eq!(s.latest_of(&a).unwrap().version, 3);
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_segment_whose_sync_failed_at_rollover_is_synced_before_anything_is_shown() {
    // R377-12: a seal whose sync failed drops its file handle; the next
    // segment's good sync must not vouch for it.
    let dir = scratch("r3-seal");
    let a = key("dmm1/main", "volt_dc");
    let cfg = StoreConfig {
        sync_every: Duration::from_secs(3600),
        ..small()
    };
    let mut s = open(&dir, cfg);
    put(
        &mut s,
        &reading("dmm1/main", "volt_dc", "1", 1, Trust::Measured),
        1,
    );
    // The first record was synced; from here only the rollover syncs.
    s.fail_active_syncs = 1;
    FAIL_PATH_SYNCS.with(|c| c.set(1000));
    let mut n = 1;
    while s.stats().segments < 2 {
        n += 1;
        let _ = try_put(
            &mut s,
            &reading("dmm1/main", "volt_dc", "1", n, Trust::Measured),
            n,
        );
        assert!(n < 10_000);
    }
    s.maintain(UtcNanos::from_unix_nanos(1_000_000 * SEC));
    assert!(
        s.latest_of(&a).is_none_or(|l| l.version <= 1),
        "the old segment's readings were shown without its sync"
    );
    FAIL_PATH_SYNCS.with(|c| c.set(0));
    s.maintain(UtcNanos::from_unix_nanos(2_000_000 * SEC));
    s.flush();
    assert!(s.latest_of(&a).unwrap().version + 1 >= u64::try_from(n).unwrap());
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_series_whose_rows_have_all_rolled_away_says_so() {
    // R377-6, the remainder.
    let dir = scratch("r3-gap-all");
    let a = key("dmm1/main", "volt_dc");
    let mut s = open(&dir, small());
    for n in 1..=20 {
        put(
            &mut s,
            &reading("dmm1/main", "volt_dc", "1", n, Trust::Measured),
            n,
        );
    }
    let mut n = 20;
    while s
        .segments
        .iter()
        .any(|g| g.series.get(&0).is_some_and(|x| x.count > 0))
    {
        n += 1;
        put(
            &mut s,
            &reading("pwr1/vbus", "volt_dc", "2", n, Trust::Measured),
            n,
        );
        assert!(n < 200_000);
    }
    let q = |after| RangeQuery {
        series: a.clone(),
        from: UtcNanos::from_unix_nanos(0),
        to: UtcNanos::from_unix_nanos(i64::MAX),
        as_of_version: None,
        after_version: after,
        limit: 10,
    };
    let p = s.range(&q(Some(10))).unwrap();
    assert!(p.rows.is_empty());
    assert!(p.gap, "{p:?}");
    assert_eq!(p.version, 20);
    assert_eq!(p.oldest_version, 21);
    assert!(s.range(&q(None)).unwrap().gap);
    // Caught up: nothing was skipped.
    assert!(!s.range(&q(Some(20))).unwrap().gap);
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_cut_right_after_a_definition_does_not_hide_the_series_after_recovery() {
    // R377-14.
    let dir = scratch("r3-def-cut");
    let b = key("pwr1/vbus", "volt_dc");
    let mut s = open(&dir, quick());
    put(
        &mut s,
        &reading("dmm1/main", "volt_dc", "1", 1, Trust::Measured),
        1,
    );
    let mut def = Vec::new();
    push_frame(
        &mut def,
        &encode_series(&SeriesDef {
            sidx: 1,
            next_seq: 1,
            key: b.clone(),
        }),
    );
    // The failed write leaves the whole definition and none of the reading.
    s.fail_write_keep = Some(def.len());
    assert!(try_put(
        &mut s,
        &reading("pwr1/vbus", "volt_dc", "5", 2, Trust::Measured),
        2
    )
    .is_err());
    put(
        &mut s,
        &reading("pwr1/vbus", "volt_dc", "6", 3, Trust::Measured),
        3,
    );
    put(
        &mut s,
        &reading("pwr1/vbus", "volt_dc", "7", 4, Trust::Measured),
        4,
    );
    s.flush();
    let rows = range_all(&s, &b);
    assert_eq!(rows.rows.len(), 2, "rows hidden until a restart: {rows:?}");
    assert_eq!(rows.rows[0].version, 1);
    assert_eq!(rows.unreadable_bytes, 0);
    assert_eq!(s.stats().damaged_bytes, 0);
    drop(s);
    let s = open(&dir, quick());
    assert_eq!(range_all(&s, &b).rows.len(), 2);
    assert_eq!(
        s.stats().damaged_bytes,
        0,
        "a duplicate definition is damage"
    );
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn the_age_budget_does_not_define_a_series_twice_in_one_segment() {
    // R377-14, the duplicate: the series is defined in the active segment (by
    // a definition the failed write left), so it is not an orphan of the
    // oldest segment and is not defined again.
    let dir = scratch("r3-dup");
    let cfg = StoreConfig {
        max_age: Some(Duration::from_secs(10)),
        ..small()
    };
    let b = key("pwr1/vbus", "volt_dc");
    let mut s = open(&dir, cfg);
    put(
        &mut s,
        &reading("pwr1/vbus", "volt_dc", "1", 1, Trust::Measured),
        1,
    );
    let mut n = 1;
    while s.stats().segments < 2 {
        n += 1;
        put(
            &mut s,
            &reading("dmm1/main", "volt_dc", "1", n, Trust::Measured),
            n,
        );
    }
    // Next record of B opens its definition in the new segment; the write
    // fails after the definition.
    s.fail_write_keep = Some({
        let mut d = Vec::new();
        push_frame(
            &mut d,
            &encode_series(&SeriesDef {
                sidx: 1,
                next_seq: 2,
                key: b.clone(),
            }),
        );
        d.len()
    });
    let _ = try_put(
        &mut s,
        &reading("pwr1/vbus", "volt_dc", "2", n + 1, Trust::Measured),
        n + 1,
    );
    // Age out the oldest segment while the active one holds B's definition.
    s.maintain(UtcNanos::from_unix_nanos(10_000 * SEC));
    put(
        &mut s,
        &reading("pwr1/vbus", "volt_dc", "3", n + 2, Trust::Measured),
        n + 2,
    );
    s.flush();
    drop(s);
    let s = open(&dir, cfg);
    assert_eq!(
        s.stats().damaged_bytes,
        0,
        "a duplicate definition was written"
    );
    assert!(range_all(&s, &b).rows.iter().any(|r| r.value.text() == "3"));
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn damage_in_another_series_frame_after_open_is_counted_not_skipped() {
    // R377-15.
    let dir = scratch("r3-crc");
    let a = key("dmm1/main", "volt_dc");
    let mut s = open(&dir, quick());
    for n in 1..=10 {
        put(
            &mut s,
            &reading("dmm1/main", "volt_dc", "1", n, Trust::Measured),
            n,
        );
        put(
            &mut s,
            &reading("pwr1/vbus", "volt_dc", "5", n, Trust::Measured),
            n,
        );
    }
    assert_eq!(range_all(&s, &a).rows.len(), 10);
    // Flip a bit in the body of the fifth frame of the other series, after
    // the store is open.
    let seg = segment_files(&dir).remove(0);
    let mut bytes = fs::read(&seg).unwrap();
    let mut seen = 0;
    let mut at = None;
    scan(&bytes, |off, rec| {
        if let Record::Data(d) = rec {
            if d.sidx == 1 {
                seen += 1;
                if seen == 5 && at.is_none() {
                    at = Some(off);
                }
            }
        }
        true
    });
    let off = usize::try_from(at.expect("frame")).unwrap() + format::FRAME_OVERHEAD + 12;
    bytes[off] ^= 0x01;
    fs::write(&seg, bytes).unwrap();
    let rows = range_all(&s, &a);
    assert!(
        rows.unreadable_bytes > 0,
        "the damage was stepped over: {rows:?}"
    );
    assert!(rows.rows.len() < 10);
    assert!(rows
        .rows
        .iter()
        .enumerate()
        .all(|(i, r)| r.version == i as u64 + 1));
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn every_instrument_kind_has_its_own_fixed_identity_code() {
    use super::recorder::kind_code;
    let kinds = [
        InstrumentKind::Multimeter,
        InstrumentKind::UsbPowerMeter,
        InstrumentKind::SysfsSensor,
        InstrumentKind::SerialSensor,
        InstrumentKind::SerialTap,
        InstrumentKind::BrainHealth,
        InstrumentKind::IronTelemetry,
        InstrumentKind::NetworkCheck,
        InstrumentKind::RemoteScreen,
    ];
    let mut codes: Vec<u8> = kinds.iter().map(|k| kind_code(*k)).collect();
    assert!(!codes.contains(&255));
    codes.sort_unstable();
    codes.dedup();
    assert_eq!(codes.len(), kinds.len());
}

#[test]
fn a_retry_after_a_failed_sync_shows_nothing_until_the_file_is_recovered() {
    // R377-16: after a failed sync the open handle is not trusted (a second
    // fsync can report success after the kernel dropped the dirty pages), so
    // `flush()` must not mark anything durable until recovery has re-read and
    // synced the file.
    let dir = scratch("r4-gate");
    let a = key("dmm1/main", "volt_dc");
    let mut s = open(&dir, slow());
    put(
        &mut s,
        &reading("dmm1/main", "volt_dc", "1.000", 1, Trust::Measured),
        1,
    );
    put(
        &mut s,
        &reading("dmm1/main", "volt_dc", "2.000", 2, Trust::Measured),
        2,
    );
    assert_eq!(s.latest_of(&a).unwrap().version, 1);
    s.fail_active_syncs = 1;
    s.flush();
    assert!(s.needs_recovery);
    assert_eq!(s.latest_of(&a).unwrap().version, 1);
    // The retry's own sync succeeds, but the handle is not trusted.
    s.flush();
    assert_eq!(
        s.latest_of(&a).unwrap().version,
        1,
        "shown on a retried sync"
    );
    assert_eq!(range_all(&s, &a).rows.len(), 1);
    assert_eq!(s.series()[0].version, 1);
    // Recovery re-reads the file, syncs it, and only then shows v2.
    s.maintain(UtcNanos::from_unix_nanos(10_000 * SEC));
    assert!(!s.needs_recovery);
    assert_eq!(s.latest_of(&a).unwrap().version, 2);
    fs::remove_dir_all(&dir).unwrap();
}

// ---- round 5: the bench thread never waits for the disk ----

/// Calls `maintain` (the bench thread's tick) until `cond` holds, a few
/// milliseconds apart, for at most five seconds.
fn tick_until(s: &mut ReadingStore, mut cond: impl FnMut(&ReadingStore) -> bool) {
    let started = std::time::Instant::now();
    let mut t = 100_000;
    while !cond(s) {
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "gave up waiting"
        );
        t += 1;
        s.maintain(UtcNanos::from_unix_nanos(t * SEC));
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn gated(dir: &Path, cfg: StoreConfig) -> (ReadingStore, Arc<AtomicBool>) {
    let mut s = open(dir, cfg);
    let gate = Arc::new(AtomicBool::new(false));
    s.spawn_sync_thread(Some(Arc::clone(&gate)), Duration::ZERO)
        .unwrap();
    (s, gate)
}

#[test]
fn recording_and_ticking_never_wait_for_a_slow_sync() {
    // The daemon's bench thread owns the instruments and keeps its schedule
    // while calls are answered: a slow disk must not stop it (on GitHub the
    // unprivileged job saw two calls in two seconds with the sync made on the
    // bench thread). The sync thread is held here, standing in for a disk
    // that takes seconds; nothing the caller does may wait for it.
    let dir = scratch("r5-slow");
    let a = key("dmm1/main", "volt_dc");
    let (mut s, gate) = gated(&dir, quick());
    let started = std::time::Instant::now();
    for n in 1..=400 {
        // R377-20: the bound is checked at every step, so a record or tick
        // that waits for the held sync fails here, at the first wait, and
        // the test never runs on for minutes.
        let step = std::time::Instant::now();
        put(
            &mut s,
            &reading("dmm1/main", "volt_dc", "1", n, Trust::Measured),
            n,
        );
        s.maintain(UtcNanos::from_unix_nanos(n * SEC));
        assert!(
            step.elapsed() < Duration::from_secs(1),
            "record {n} and its tick waited for the sync: {:?}",
            step.elapsed()
        );
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "the caller waited for the sync: {:?} after {n} records",
            started.elapsed()
        );
    }
    assert!(
        !gate.load(Ordering::SeqCst),
        "the gate was not what ended the wait"
    );
    // Nothing is shown while the sync that holds it has not finished.
    assert!(s.latest_of(&a).is_none());
    assert!(range_all(&s, &a).rows.is_empty());
    assert_eq!(s.series()[0].version, 0);
    // The disk answers: what the job covered is shown, and then the rest.
    gate.store(true, Ordering::SeqCst);
    tick_until(&mut s, |s| {
        s.latest_of(&a).is_some_and(|l| l.version == 400)
    });
    assert_eq!(range_all(&s, &a).rows.len(), 400);
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_version_is_shown_only_after_the_sync_that_holds_it_with_a_sync_thread() {
    let dir = scratch("r5-shown");
    let a = key("dmm1/main", "volt_dc");
    let (mut s, gate) = gated(&dir, quick());
    put(
        &mut s,
        &reading("dmm1/main", "volt_dc", "1.000", 1, Trust::Measured),
        1,
    );
    // Job 1 (v1) is out and held. v2 and v3 are recorded after it was sent.
    put(
        &mut s,
        &reading("dmm1/main", "volt_dc", "2.000", 2, Trust::Measured),
        2,
    );
    put(
        &mut s,
        &reading("dmm1/main", "volt_dc", "3.000", 3, Trust::Measured),
        3,
    );
    gate.store(true, Ordering::SeqCst);
    tick_until(&mut s, |s| s.latest_of(&a).is_some());
    // The first job covered v1 only, and that is all it may show; a cut now
    // (to what that job synced) keeps exactly what was shown.
    let shown = s.latest_of(&a).unwrap();
    assert!(shown.version >= 1);
    let copy = power_cut_copy(
        &dir,
        "r5-shown-cut",
        false,
        s.segments.back().unwrap().valid_len,
    );
    let after = open(&copy, quick());
    assert!(after.latest_of(&a).unwrap().version >= shown.version);
    fs::remove_dir_all(&copy).unwrap();
    tick_until(&mut s, |s| s.latest_of(&a).is_some_and(|l| l.version == 3));
    assert_eq!(s.latest_of(&a).unwrap().value.text(), "3.000");
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_failed_background_sync_shows_nothing_and_is_retried_after_recovery() {
    let dir = scratch("r5-fail");
    let a = key("dmm1/main", "volt_dc");
    let (mut s, gate) = gated(&dir, quick());
    gate.store(true, Ordering::SeqCst);
    s.bg_fail = 1;
    put(
        &mut s,
        &reading("dmm1/main", "volt_dc", "1", 1, Trust::Measured),
        1,
    );
    // The failed job's answer: nothing shown, recovery pending.
    let started = std::time::Instant::now();
    while s.stats().sync_failures == 0 {
        assert!(started.elapsed() < Duration::from_secs(5));
        s.maintain(UtcNanos::from_unix_nanos(2 * SEC));
        std::thread::sleep(Duration::from_millis(2));
    }
    // The tick that took the failure also recovered and sent a new job, whose
    // answer cannot have been applied in the same call.
    assert!(s.latest_of(&a).is_none());
    // The next tick recovers, a real sync follows, and then it is shown.
    tick_until(&mut s, |s| s.latest_of(&a).is_some_and(|l| l.version == 1));
    assert!(!s.needs_recovery);
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn rollover_with_a_sync_thread_still_syncs_before_it_unlinks() {
    // R377-1 holds with the sync thread: the oldest segment goes only after
    // the newest (with the carried-forward definitions) was synced.
    let dir = scratch("r5-roll");
    let quiet = key("dmm1/main", "volt_dc");
    let (mut s, gate) = gated(&dir, small());
    gate.store(true, Ordering::SeqCst);
    for n in 1..=3 {
        put(
            &mut s,
            &reading("dmm1/main", "volt_dc", "1", n, Trust::Measured),
            n,
        );
    }
    let cuts: Rc<RefCell<Vec<(PathBuf, u64, u64)>>> = Rc::default();
    let seen = Rc::clone(&cuts);
    let state = dir.clone();
    s.before_unlink = Some(Box::new(move |st: &ReadingStore| {
        let synced = st.segments.back().unwrap().synced_len;
        let valid = st.segments.back().unwrap().valid_len;
        let n = seen.borrow().len();
        // The hook runs at the unlink: build the disk a cut right after it
        // would leave, with the newest segment cut to what was synced.
        let copy = power_cut_copy(&state, &format!("r5-roll-{n}"), true, synced);
        seen.borrow_mut().push((copy, synced, valid));
    }));
    let mut n = 0;
    let started = std::time::Instant::now();
    while s.stats().rolled_segments < 2 {
        n += 1;
        put(
            &mut s,
            &reading("pwr1/vbus", "volt_dc", "2", n, Trust::Unverified),
            n,
        );
        s.maintain(UtcNanos::from_unix_nanos((1_000 + n) * SEC));
        if n % 8 == 0 {
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(started.elapsed() < Duration::from_secs(20), "no rollover");
    }
    let cuts = cuts.borrow();
    assert!(!cuts.is_empty());
    for (copy, synced, valid) in cuts.iter() {
        // The barrier is the length at the time it was set; the file may have
        // grown since, but what the cut keeps holds the quiet series' counter.
        assert!(synced <= valid);
        let mut after = open(copy, small());
        assert_eq!(
            after
                .series()
                .iter()
                .find(|i| i.key == quiet)
                .map(|i| i.version),
            Some(3),
            "the quiet series lost its counter in a cut after the unlink"
        );
        put(
            &mut after,
            &reading("dmm1/main", "volt_dc", "7", 99, Trust::Measured),
            99,
        );
        after.flush();
        assert_eq!(range_all(&after, &quiet).rows.last().unwrap().version, 4);
        fs::remove_dir_all(copy).unwrap();
    }
    fs::remove_dir_all(&dir).unwrap();
}

// ---- round 6: rollover judged by what is synced (R377-18 to R377-21) ----

/// The disk a power cut at this moment would leave, built from the log of
/// syncs that returned success (not from what the store believes): a segment
/// whose directory entry no directory sync covered is gone; every other one is
/// cut to the most bytes a sync covered (empty if none did). The segment
/// numbered `unlinked` is the one being removed and is left out.
fn durable_cut(state: &Path, unlinked: Option<u64>, tag: &str) -> PathBuf {
    let view = durable_log::view(&state.join(STORE_DIR));
    let dst = scratch(tag);
    let out = dst.join(STORE_DIR);
    fs::create_dir_all(&out).unwrap();
    fs::set_permissions(&out, fs::Permissions::from_mode(0o700)).unwrap();
    for f in segment_files(state) {
        let name = f.file_name().unwrap().to_str().unwrap().to_owned();
        let Some(g) = parse_segment_name(&name) else {
            continue;
        };
        if Some(g) == unlinked || !view.entries.contains(&name) {
            continue;
        }
        let mut bytes = fs::read(&f).unwrap();
        let keep = view.files.get(&name).copied().unwrap_or(0);
        bytes.truncate(usize::try_from(keep).unwrap());
        let to = out.join(&name);
        fs::write(&to, bytes).unwrap();
        fs::set_permissions(&to, fs::Permissions::from_mode(0o600)).unwrap();
    }
    dst
}

/// Installs a hook that, at every unlink, builds the disk a power cut right
/// after it would leave and checks that no series would hand out a version
/// it had already served. Returns the unlinks seen and the failures.
type Seen = Rc<RefCell<(u32, Vec<String>)>>;

fn check_every_unlink(s: &mut ReadingStore, state: &Path, cfg: StoreConfig, tag: &str) -> Seen {
    let seen: Seen = Rc::default();
    let log = Rc::clone(&seen);
    let state = state.to_path_buf();
    let tag = tag.to_owned();
    s.before_unlink = Some(Box::new(move |st: &ReadingStore| {
        let n = log.borrow().0;
        log.borrow_mut().0 += 1;
        let oldest = st.segments.front().map(|g| g.first_gseq);
        let copy = durable_cut(&state, oldest, &format!("{tag}-{n}"));
        let after = open(&copy, cfg);
        for served in st.series() {
            if served.version == 0 {
                continue;
            }
            let kept = after
                .series()
                .iter()
                .find(|i| i.key == served.key)
                .map_or(0, |i| i.version);
            if kept < served.version {
                log.borrow_mut().1.push(format!(
                    "unlink {n}: {:?} served version {} but a cut would restart it after {kept}",
                    served.key.source, served.version
                ));
            }
        }
        drop(after);
        fs::remove_dir_all(&copy).unwrap();
    }));
    seen
}

#[test]
fn regression_377_every_unlink_follows_the_sync_of_what_it_depends_on() {
    // R377-19. A quiet series is served at v1 in the first segment, records
    // once more (its newest definition) in the second, and goes quiet; the
    // first segment is then rolled away. With the sync thread, closing the
    // second segment no longer syncs it, and syncs are not due for an hour:
    // the unlink must still wait until the second segment (entry and
    // definition) is on disk. Checked at every unlink against the log of
    // syncs that really happened, with and without the sync thread.
    for threaded in [true, false] {
        let tag = format!("r6-order-{threaded}");
        let dir = scratch(&tag);
        durable_log::watch(&dir.join(STORE_DIR));
        let cfg = StoreConfig {
            sync_every: Duration::from_secs(3600),
            ..small()
        };
        let quiet = key("dmm1/main", "volt_dc");
        let mut s = open(&dir, cfg);
        if threaded {
            s.spawn_sync_thread(None, Duration::ZERO).unwrap();
        }
        put(
            &mut s,
            &reading("dmm1/main", "volt_dc", "1", 1, Trust::Measured),
            1,
        );
        // The first sync is due at once (none was made before). The clock
        // stays at the record's time: a tick on an earlier clock would make a
        // sync due.
        let started = std::time::Instant::now();
        while s.latest_of(&quiet).is_none() {
            assert!(started.elapsed() < Duration::from_secs(5), "v1 never shown");
            s.maintain(UtcNanos::from_unix_nanos(SEC));
            std::thread::sleep(Duration::from_millis(1));
        }
        let seen = check_every_unlink(&mut s, &dir, cfg, &tag);
        let mut n = 1;
        let mut quiet_again = false;
        while s.stats().rolled_segments < 3 {
            n += 1;
            // Below an hour of the first sync: no sync is due on its own.
            assert!(n < 3_000, "no rollover");
            if !quiet_again && s.segments.len() >= 2 {
                put(
                    &mut s,
                    &reading("dmm1/main", "volt_dc", "2", n, Trust::Measured),
                    n,
                );
                quiet_again = true;
                continue;
            }
            put(
                &mut s,
                &reading("pwr1/vbus", "volt_dc", "2", n, Trust::Unverified),
                n,
            );
            s.maintain(UtcNanos::from_unix_nanos(n * SEC));
        }
        let seen = seen.borrow();
        assert!(seen.0 >= 3, "{threaded}: the hook saw {} unlinks", seen.0);
        assert!(seen.1.is_empty(), "{threaded}: {:#?}", seen.1);
        drop(seen);
        drop(s);
        fs::remove_dir_all(&dir).unwrap();
    }
}

#[test]
fn regression_377_continuous_recording_rolls_over_within_budget() {
    // R377-18. One quiet series forces a carry-forward; a loud one then
    // records without a pause, a tick after each record, with `sync_every`
    // 0 and the sync thread taking 0, 20 or 500 ms a job. The rollover used
    // to wait for a moment with no job in flight, which continuous recording
    // never gives: the store grew without bound. Now it is judged by what
    // was synced, with a sync on the calling thread once the store is more
    // than two segments over its budget. Every unlink is also checked
    // against the log of real syncs (R377-19).
    let cfg = small();
    let bound = cfg.max_bytes + (BACKSTOP_SEGMENTS + 1) * cfg.segment_bytes;
    for delay_ms in [0, 20, 500] {
        let tag = format!("r6-cont-{delay_ms}");
        let dir = scratch(&tag);
        durable_log::watch(&dir.join(STORE_DIR));
        let quiet = key("dmm1/main", "volt_dc");
        let mut s = open(&dir, cfg);
        s.spawn_sync_thread(None, Duration::from_millis(delay_ms))
            .unwrap();
        put(
            &mut s,
            &reading("dmm1/main", "volt_dc", "1", 1, Trust::Measured),
            1,
        );
        let seen = check_every_unlink(&mut s, &dir, cfg, &tag);
        let mut n = 1;
        let mut most = 0;
        while s.stats().rolled_segments < 6 {
            n += 1;
            assert!(
                n < 20_000,
                "{delay_ms} ms: no rollover after {n} records ({} rolled)",
                s.stats().rolled_segments
            );
            put(
                &mut s,
                &reading("pwr1/vbus", "volt_dc", "2", n, Trust::Unverified),
                n,
            );
            s.maintain(UtcNanos::from_unix_nanos(n * SEC));
            let bytes = s.stats().bytes;
            most = most.max(bytes);
            assert!(
                bytes <= bound,
                "{delay_ms} ms: {bytes} bytes on disk after {n} records, over the budget of \
                 {} plus the margin ({bound})",
                cfg.max_bytes
            );
        }
        let seen = seen.borrow();
        assert!(seen.1.is_empty(), "{delay_ms} ms: {:#?}", seen.1);
        drop(seen);
        // The quiet series' counter survived its carry-forward.
        s.flush();
        assert_eq!(
            s.series()
                .iter()
                .find(|i| i.key == quiet)
                .map(|i| i.version),
            Some(1),
            "{delay_ms} ms"
        );
        assert!(
            most > cfg.max_bytes,
            "{delay_ms} ms: the budget was never reached"
        );
        drop(s);
        fs::remove_dir_all(&dir).unwrap();
    }
}

#[test]
fn regression_377_recovery_claims_only_what_was_synced() {
    // R377-21. Opening or recovering a segment that ends cleanly must not
    // mark it synced: the rollover trusts that mark.
    //
    // At open, with every sync failing: nothing is marked.
    let (dir, _, _) = three_readings("r6-open-claim");
    FAIL_PATH_SYNCS.with(|c| c.set(1000));
    let s = open(&dir, quick());
    FAIL_PATH_SYNCS.with(|c| c.set(0));
    let back = s.segments.back().unwrap();
    assert!(back.valid_len > 0);
    assert_eq!(back.synced_len, 0, "open claimed a sync that failed");
    drop(s);
    fs::remove_dir_all(&dir).unwrap();

    // After a failed write that left the file clean, with the only sync
    // held: recovery keeps the mark where the last real sync left it.
    let dir = scratch("r6-recover-claim");
    let (mut s, gate) = gated(&dir, quick());
    put(
        &mut s,
        &reading("dmm1/main", "volt_dc", "1", 1, Trust::Measured),
        1,
    );
    s.fail_writes = 1;
    assert!(try_put(
        &mut s,
        &reading("dmm1/main", "volt_dc", "2", 2, Trust::Measured),
        2,
    )
    .is_err());
    assert!(s.needs_recovery);
    put(
        &mut s,
        &reading("dmm1/main", "volt_dc", "3", 3, Trust::Measured),
        3,
    );
    assert!(!s.needs_recovery, "the record did not recover");
    let back = s.segments.back().unwrap();
    assert!(back.valid_len > 0);
    assert_eq!(
        back.synced_len, 0,
        "recovery claimed a sync that has not happened"
    );
    assert!(s.latest_of(&key("dmm1/main", "volt_dc")).is_none());
    gate.store(true, Ordering::SeqCst);
    tick_until(&mut s, |s| {
        let b = s.segments.back().unwrap();
        b.synced_len == b.valid_len
    });
    drop(s);
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn regression_377_rollover_is_judged_by_what_was_synced_not_by_a_job_in_flight() {
    // R377-18. At a daemon-like pace (a burst of records, a tick, a pause)
    // the sync thread always has a job out when the rollover looks, because
    // every tick sends the next one. The rollover must still go ahead on
    // what the finished jobs covered, without the calling thread's backstop.
    let cfg = small();
    for delay_ms in [0, 20] {
        let tag = format!("r6-paced-{delay_ms}");
        let dir = scratch(&tag);
        let mut s = open(&dir, cfg);
        s.spawn_sync_thread(None, Duration::from_millis(delay_ms))
            .unwrap();
        put(
            &mut s,
            &reading("dmm1/main", "volt_dc", "1", 1, Trust::Measured),
            1,
        );
        let started = std::time::Instant::now();
        let mut n = 1;
        while s.unlinks_by_jobs < 3 {
            assert!(
                started.elapsed() < Duration::from_secs(20),
                "{delay_ms} ms: {} unlinks, {} of them without a sync on the calling thread",
                s.stats().rolled_segments,
                s.unlinks_by_jobs
            );
            for _ in 0..8 {
                n += 1;
                put(
                    &mut s,
                    &reading("pwr1/vbus", "volt_dc", "2", n, Trust::Unverified),
                    n,
                );
            }
            s.maintain(UtcNanos::from_unix_nanos(n * SEC));
            std::thread::sleep(Duration::from_millis(delay_ms + 5));
        }
        drop(s);
        fs::remove_dir_all(&dir).unwrap();
    }
}

/// #386: while syncs keep failing the store fails closed and also stops
/// taking appends (a named refusal), so disk use is bounded; the first sync
/// that succeeds lifts it, and nothing refused was stored.
#[test]
fn regression_386_appends_are_refused_while_syncs_keep_failing() {
    let dir = scratch("r386-stalled");
    let a = key("dmm1/main", "volt_dc");
    let mut s = open(&dir, quick());
    s.fail_active_syncs = 100_000;
    let mut stalled_at = None;
    for n in 1..=200_i64 {
        let r = reading("dmm1/main", "volt_dc", "1.000", n, Trust::Measured);
        match try_put(&mut s, &r, n) {
            Ok(()) => {}
            Err(StoreError::SyncStalled) => {
                stalled_at = Some(n);
                break;
            }
            Err(e) => panic!("unexpected {e:?}"),
        }
    }
    let n = stalled_at.expect("appends were never refused");
    let appended = s.stats().appended;
    assert!(appended <= 2 * MAX_SYNC_FAILURES + 2, "grew to {appended}");
    assert!(
        s.latest_of(&a).is_none(),
        "something was served with no sync"
    );
    let r = reading("dmm1/main", "volt_dc", "2.000", n + 1, Trust::Measured);
    assert_eq!(try_put(&mut s, &r, n + 1), Err(StoreError::SyncStalled));
    assert_eq!(s.stats().appended, appended, "a refused reading was stored");
    assert!(s.stats().refused_appends >= 2);
    // The disk heals: a retry syncs, the refusal lifts, appends go on.
    s.fail_active_syncs = 0;
    let mut t = n + 2;
    let mut ok = false;
    for _ in 0..10 {
        let r = reading("dmm1/main", "volt_dc", "3.000", t, Trust::Measured);
        if try_put(&mut s, &r, t).is_ok() {
            ok = true;
            break;
        }
        t += 1;
    }
    assert!(ok, "the refusal never lifted after syncs succeeded");
    s.flush();
    assert!(s.latest_of(&a).is_some());
    drop(s);
    fs::remove_dir_all(&dir).unwrap();
}

/// #386: a segment file that is gone but still the store's is not credited
/// as synced.
#[test]
fn regression_386_a_missing_segment_file_is_not_credited_as_synced() {
    let dir = scratch("r386-missing");
    let mut s = open(&dir, small());
    let mut n = 0;
    while s.stats().segments < 2 {
        n += 1;
        put(
            &mut s,
            &reading("dmm1/main", "volt_dc", "1", n, Trust::Measured),
            n,
        );
        assert!(n < 10_000);
    }
    let g = s.segments.front().unwrap().first_gseq;
    fs::remove_file(s.path_of(g)).unwrap();
    s.segments.front_mut().unwrap().synced_len = 0;
    s.unsynced.push(g);
    let before = s.stats().sync_failures;
    s.flush();
    assert!(s.stats().sync_failures > before, "the missing file passed");
    assert_eq!(
        s.segments.front().unwrap().synced_len,
        0,
        "a missing file was credited as synced"
    );
    assert!(
        s.unsynced.contains(&g),
        "it was dropped from the retry list"
    );
    s.fail_active_syncs = 0;
    std::mem::forget(s);
    fs::remove_dir_all(&dir).unwrap();
}
