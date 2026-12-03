//! The reading sink that writes the export outbox (`saw-obs/1`, in
//! `sawbones-export`): the node id kept in the state directory, the change
//! filter (send on change plus a heartbeat), and the append-only outbox.
//!
//! A failed write never stops readings being served: the sink counts it,
//! drops the outbox (an outbox that failed a write refuses the next one) and
//! reopens it on the next reading, which recovers a torn tail.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use sawbones_export::{
    ChangeFilter, Decision, FilterConfig, NodeId, Outbox, OutboxConfig, RandomSource, UrandomSource,
};
use sawbones_instrument::{Clock, TimeSource};
use sawbones_reading::{Reading, UtcNanos};

use crate::host::{ReadingSink, SinkStatus};

/// The outbox's directory under the state directory.
pub const OUTBOX_DIR: &str = "outbox";

/// A clock with the operator's stated time source, so each entry's `tsrc`
/// says what the host clock is disciplined by.
#[derive(Clone)]
pub struct StatedClock {
    inner: Arc<dyn Clock>,
    source: TimeSource,
}

impl StatedClock {
    /// `inner`, stated as disciplined by `source`.
    #[must_use]
    pub fn new(inner: Arc<dyn Clock>, source: TimeSource) -> Self {
        StatedClock { inner, source }
    }
}

impl std::fmt::Debug for StatedClock {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StatedClock")
            .field("source", &self.source)
            .finish_non_exhaustive()
    }
}

impl Clock for StatedClock {
    fn now(&self) -> UtcNanos {
        self.inner.now()
    }

    fn source(&self) -> TimeSource {
        self.source
    }
}

/// Why the outbox could not be opened. Host-written; no file content.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SinkError {
    /// The node id could not be read or made in the state directory.
    #[error("the node id could not be read or made in the state directory")]
    NodeId,
    /// The outbox could not be opened.
    #[error("the outbox could not be opened in the state directory")]
    Open,
}

/// The export outbox as a [`ReadingSink`].
pub struct OutboxSink {
    state_dir: PathBuf,
    node: NodeId,
    clock: StatedClock,
    outbox: Option<Outbox<StatedClock>>,
    filter: ChangeFilter,
    status: SinkStatus,
}

impl std::fmt::Debug for OutboxSink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OutboxSink")
            .field("status", &self.status)
            .finish_non_exhaustive()
    }
}

fn open(state_dir: &Path, node: NodeId, clock: &StatedClock) -> Option<Outbox<StatedClock>> {
    Outbox::open(
        state_dir,
        &state_dir.join(OUTBOX_DIR),
        node,
        clock.clone(),
        OutboxConfig::default(),
    )
    .ok()
    .map(|(outbox, _recovery)| outbox)
}

impl OutboxSink {
    /// Opens (or creates) the node id and the outbox in `state_dir`, with
    /// the operator's heartbeat.
    ///
    /// # Errors
    ///
    /// [`SinkError`] when the node id cannot be read or made, or the outbox
    /// cannot be opened.
    pub fn open(
        state_dir: &Path,
        clock: StatedClock,
        heartbeat: Duration,
    ) -> Result<Self, SinkError> {
        Self::open_with(state_dir, clock, heartbeat, &mut UrandomSource)
    }

    /// [`OutboxSink::open`] with a chosen random source for a new node id.
    ///
    /// # Errors
    ///
    /// As [`OutboxSink::open`].
    pub fn open_with(
        state_dir: &Path,
        clock: StatedClock,
        heartbeat: Duration,
        random: &mut dyn RandomSource,
    ) -> Result<Self, SinkError> {
        let node = NodeId::load_or_create(state_dir, random).map_err(|_| SinkError::NodeId)?;
        let outbox = open(state_dir, node, &clock).ok_or(SinkError::Open)?;
        Ok(OutboxSink {
            state_dir: state_dir.to_path_buf(),
            node,
            clock,
            outbox: Some(outbox),
            filter: ChangeFilter::new(FilterConfig {
                heartbeat,
                ..FilterConfig::default()
            }),
            status: SinkStatus {
                open: true,
                ..SinkStatus::default()
            },
        })
    }
}

impl ReadingSink for OutboxSink {
    fn on_reading(&mut self, reading: &Reading) {
        if self.filter.decide_reading(reading) == Decision::Skip {
            self.status.skipped = self.status.skipped.saturating_add(1);
            return;
        }
        if self.outbox.is_none() {
            self.outbox = open(&self.state_dir, self.node, &self.clock);
        }
        let Some(outbox) = self.outbox.as_mut() else {
            self.status.open = false;
            self.status.failures = self.status.failures.saturating_add(1);
            return;
        };
        match outbox.append_reading(reading) {
            Ok(appended) => {
                self.status.open = true;
                self.status.written = self.status.written.saturating_add(1);
                self.status.last_seq = Some(appended.seq);
                if appended.held {
                    self.status.held = self.status.held.saturating_add(1);
                }
            }
            Err(_) => {
                self.status.failures = self.status.failures.saturating_add(1);
                self.status.open = false;
                self.outbox = None;
            }
        }
    }

    fn status(&self) -> Option<SinkStatus> {
        Some(self.status)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sawbones_export::{read_outbox, FixedRandom};
    use sawbones_instrument::{provenance, ManualClock};
    use sawbones_reading::{
        DecimalValue, Ident, Observation, TimestampQuality, Transport, Trust, Unit, UnitBasis,
    };

    fn scratch(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "sawbones-mvp-host-outbox-{tag}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    fn reading(value: &str, at: i64) -> Reading {
        Reading::from_observation_host_only(
            Observation {
                source_id: Ident::new("meter/primary").unwrap(),
                quantity: Ident::new("volt_dc").unwrap(),
                value: DecimalValue::parse(value).unwrap(),
                unit: Some(Unit::new("V").unwrap()),
                unit_basis: UnitBasis::DeclaredBySource,
                received_at: UtcNanos::from_unix_nanos(at),
                source_timestamp: None,
                timestamp_quality: TimestampQuality::HostReceive {
                    uncertainty_ns: 1_000_000,
                },
                provenance: provenance(Transport::Serial, "sim-meter", "MEAS1?", b"5"),
            },
            Trust::Measured,
        )
    }

    #[test]
    fn readings_are_filtered_written_and_counted() {
        let dir = scratch("write");
        let manual = ManualClock::new(UtcNanos::from_unix_nanos(1_000_000_000));
        let clock = StatedClock::new(Arc::new(manual.clone()), TimeSource::RealTimeClock);
        let mut sink = OutboxSink::open_with(
            &dir,
            clock,
            Duration::from_secs(60),
            &mut FixedRandom::new(vec![7; 16]),
        )
        .unwrap();
        sink.on_reading(&reading("5.0", 1_000_000_000));
        sink.on_reading(&reading("5.0", 2_000_000_000));
        sink.on_reading(&reading("5.1", 3_000_000_000));
        let s = sink.status().unwrap();
        assert_eq!((s.written, s.skipped, s.failures), (2, 1, 0));
        assert_eq!(s.last_seq, Some(1));
        assert!(s.open);
        drop(sink);
        let entries: Vec<_> = read_outbox(&dir.join(OUTBOX_DIR))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(entries.len(), 2);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_state_dir_that_cannot_be_made_is_an_error() {
        let dir = scratch("blocked");
        std::fs::create_dir_all(dir.parent().unwrap()).unwrap();
        std::fs::write(&dir, b"a file, not a directory").unwrap();
        let clock = StatedClock::new(
            Arc::new(ManualClock::new(UtcNanos::from_unix_nanos(0))),
            TimeSource::Unknown,
        );
        assert!(OutboxSink::open(&dir, clock, Duration::from_secs(1)).is_err());
        std::fs::remove_file(&dir).unwrap();
    }
}
