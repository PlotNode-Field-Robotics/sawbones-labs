//! Helpers shared by the integration tests. Every fixture is synthetic.
#![allow(dead_code)]

use std::path::PathBuf;

use sawbones_reading::{
    DecimalValue, Ident, Observation, Provenance, Reading, TimestampQuality, Transport, Trust,
    Unit, UnitBasis, UtcNanos, WorldText,
};

/// A unique empty directory under the system temporary directory.
pub fn unique_dir(name: &str) -> PathBuf {
    let dir =
        std::env::temp_dir().join(format!("sawbones-export-it-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// A synthetic reading with the given fields and a fixed provenance.
pub fn reading(src: &str, qty: &str, val: &str, unit: Option<&str>, t_ns: i64) -> Reading {
    Reading::from_observation_host_only(observation(src, qty, val, unit, t_ns), Trust::Measured)
}

/// A synthetic observation, for tests that change a field before stamping it.
pub fn observation(src: &str, qty: &str, val: &str, unit: Option<&str>, t_ns: i64) -> Observation {
    Observation {
        source_id: Ident::new(src).unwrap(),
        quantity: Ident::new(qty).unwrap(),
        value: DecimalValue::parse(val).unwrap(),
        unit: unit.map(|u| Unit::new(u).unwrap()),
        unit_basis: UnitBasis::DeclaredBySource,
        received_at: UtcNanos::from_unix_nanos(t_ns),
        source_timestamp: None,
        timestamp_quality: TimestampQuality::HostReceive {
            uncertainty_ns: 5_000_000_000,
        },
        provenance: Provenance {
            transport: Transport::Serial,
            broker: "synthetic-endpoint".to_owned(),
            topic: WorldText::new("synthetic/topic", 256),
            raw_payload: WorldText::new("SYNTHETIC RAW PAYLOAD", 256),
            retained: false,
        },
    }
}
