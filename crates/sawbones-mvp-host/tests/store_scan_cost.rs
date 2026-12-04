//! What a read costs at a full store (the default 64 MiB budget): open,
//! the first and the last page of a series, paging through the whole series,
//! a downsample over everything.
//!
//! **Only runs with `SAW_STORE_SCAN=1`** (it writes 64 MiB and is meant for an
//! optimised build: `cargo test --release -p sawbones-mvp-host --test
//! store_scan_cost -- --nocapture`). Without it the test prints `NOT RUN` and
//! passes. It states what it measured on whatever machine runs it; nothing
//! here has been measured on the Pi.

#![cfg(target_os = "linux")]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::time::Instant;

use sawbones_instrument::provenance;
use sawbones_mvp_host::peer::current_uid;
use sawbones_mvp_host::store::{
    DownsampleQuery, Entry, Freshness, RangeQuery, ReadingStore, SeriesKey, StoreConfig, MAX_ROWS,
};
use sawbones_reading::{
    DecimalValue, Ident, Observation, Reading, TimestampQuality, Transport, Trust, Unit, UnitBasis,
    UtcNanos,
};

fn reading(source: &str, at_ns: i64) -> Reading {
    Reading::from_observation_host_only(
        Observation {
            source_id: Ident::new(source).unwrap(),
            quantity: Ident::new("volt_dc").unwrap(),
            value: DecimalValue::parse("12.0431").unwrap(),
            unit: Some(Unit::new("V").unwrap()),
            unit_basis: UnitBasis::DeclaredBySource,
            received_at: UtcNanos::from_unix_nanos(at_ns),
            source_timestamp: None,
            timestamp_quality: TimestampQuality::HostReceive {
                uncertainty_ns: 1_000,
            },
            provenance: provenance(Transport::Serial, "fake", "MEAS?", b"12.0431"),
        },
        Trust::Measured,
    )
}

fn key(source: &str) -> SeriesKey {
    SeriesKey {
        instrument: Ident::new(source.split('/').next().unwrap()).unwrap(),
        source: Ident::new(source).unwrap(),
        quantity: Ident::new("volt_dc").unwrap(),
        unit: Some(Unit::new("V").unwrap()),
    }
}

#[test]
fn cost_of_reads_at_a_full_store() {
    if std::env::var_os("SAW_STORE_SCAN").is_none() {
        eprintln!("store_scan_cost: NOT RUN: set SAW_STORE_SCAN=1");
        return;
    }
    let dir = std::env::temp_dir().join(format!("saw-store-scan-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
    let cfg = StoreConfig::default();
    let me = current_uid();
    let mut s = ReadingStore::open(&dir, me, cfg, UtcNanos::from_unix_nanos(1)).unwrap();
    let mut n = 0i64;
    let t = Instant::now();
    while s.stats().rolled_segments == 0 {
        n += 1;
        let src = if n % 2 == 0 { "dmm1/main" } else { "pwr1/vbus" };
        let r = reading(src, n * 1_000_000);
        let inst = Ident::new(src.split('/').next().unwrap()).unwrap();
        s.record(&Entry {
            instrument: &inst,
            identity: 1,
            freshness: Freshness::Fresh,
            now: UtcNanos::from_unix_nanos(n * 1_000_000),
            reading: &r,
        })
        .unwrap();
    }
    s.flush();
    let fill = t.elapsed();
    let st = s.stats();
    let a = key("dmm1/main");
    let q = |after: Option<u64>, limit: usize| RangeQuery {
        series: a.clone(),
        from: UtcNanos::from_unix_nanos(i64::MIN),
        to: UtcNanos::from_unix_nanos(i64::MAX),
        as_of_version: None,
        after_version: after,
        limit,
    };
    let t = Instant::now();
    let first = s.range(&q(None, MAX_ROWS)).unwrap();
    let first_page = t.elapsed();
    let last = s.latest_of(&a).unwrap().version;
    let t = Instant::now();
    let last_rows = s.range(&q(Some(last - 10), 10)).unwrap();
    let last_page = t.elapsed();
    assert_eq!(last_rows.rows.len(), 10);
    let t = Instant::now();
    let mut pages = 0u32;
    let mut after = None;
    let mut rows = 0usize;
    loop {
        let p = s.range(&q(after, MAX_ROWS)).unwrap();
        pages += 1;
        rows += p.rows.len();
        match p.next_after {
            Some(v) => after = Some(v),
            None => break,
        }
    }
    let paging = t.elapsed();
    let t = Instant::now();
    let ds = s
        .downsample(&DownsampleQuery {
            series: a.clone(),
            from: UtcNanos::from_unix_nanos(0),
            to: UtcNanos::from_unix_nanos((n + 1) * 1_000_000),
            bucket_ns: ((n + 1) * 1_000_000) / 4000 + 1,
            as_of_version: None,
        })
        .unwrap();
    let ds_t = t.elapsed();
    drop(s);
    let t = Instant::now();
    let s = ReadingStore::open(&dir, me, cfg, UtcNanos::from_unix_nanos(2)).unwrap();
    let open_t = t.elapsed();
    eprintln!(
        "store_scan_cost: {n} readings, {} segments, {} bytes ({:.1} bytes per reading, {:.0} readings per MiB); fill {fill:?}; \
         first page ({} rows) {first_page:?}; last page (10 rows) {last_page:?}; paging all {rows} rows in {pages} pages {paging:?}; \
         downsample ({} buckets) {ds_t:?}; open {open_t:?}",
        st.segments,
        st.bytes,
        st.bytes as f64 / n as f64,
        n as f64 / (st.bytes as f64 / 1_048_576.0),
        first.rows.len(),
        ds.buckets.len(),
    );
    drop(s);
    fs::remove_dir_all(&dir).unwrap();
}
