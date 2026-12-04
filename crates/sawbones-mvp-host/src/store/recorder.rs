//! The adapter between the host and the store: classifies freshness, makes
//! the identity fingerprint and appends.

use sawbones_instrument::{Identity, InstrumentKind};
use sawbones_reading::{Reading, UtcNanos};
use sha2::{Digest as _, Sha256};

use super::{Entry, Freshness, ReadingStore, StoreStats};
use crate::host::{ReadingOrigin, ReadingRecorder};

const IDENTITY_TAG: &[u8] = b"saw/store/identity/1";

fn put(h: &mut Sha256, field: &[u8]) {
    h.update(u64::try_from(field.len()).unwrap_or(u64::MAX).to_le_bytes());
    h.update(field);
}

/// A fixed code for each instrument kind, so the fingerprint does not depend
/// on `Debug` text that a rename would change. A kind added later gets 255
/// until it is given a code here.
pub(super) fn kind_code(kind: InstrumentKind) -> u8 {
    match kind {
        InstrumentKind::Multimeter => 1,
        InstrumentKind::UsbPowerMeter => 2,
        InstrumentKind::SysfsSensor => 3,
        InstrumentKind::SerialSensor => 4,
        InstrumentKind::SerialTap => 5,
        InstrumentKind::BrainHealth => 6,
        InstrumentKind::IronTelemetry => 7,
        InstrumentKind::NetworkCheck => 8,
        InstrumentKind::RemoteScreen => 9,
        _ => 255,
    }
}

/// The identity fingerprint stored with each reading: the first 8 bytes of a
/// SHA-256 over the instrument kind and the model, serial and firmware text,
/// each with its length. The text itself is never stored, and this crate never
/// reads it as a string: it is fed to the hash through `WorldText::digest_into`.
/// The fingerprint is **unkeyed**: anyone who can guess a serial can confirm
/// it. It must become a keyed HMAC with a per-store key before any tool
/// returns it. 0 is kept for "no
/// identity pinned", so a real fingerprint of 0 is bumped to 1.
#[must_use]
pub fn identity_fingerprint(identity: Option<&Identity>) -> u64 {
    let Some(id) = identity else {
        return 0;
    };
    let mut h = Sha256::new();
    h.update(IDENTITY_TAG);
    put(&mut h, &[kind_code(id.kind)]);
    for field in [&id.model, &id.serial, &id.firmware] {
        match field {
            Some(t) => {
                h.update([1u8]);
                h.update(u64::try_from(t.len()).unwrap_or(u64::MAX).to_le_bytes());
                t.digest_into(&mut h);
            }
            None => h.update([0u8]),
        }
    }
    let d = h.finalize();
    let n = u64::from_le_bytes([d[0], d[1], d[2], d[3], d[4], d[5], d[6], d[7]]);
    n.max(1)
}

fn freshness(origin: &ReadingOrigin<'_>, reading: &Reading) -> Freshness {
    let age_ns = origin.now.nanos_since(reading.received_at());
    if age_ns < 0 {
        Freshness::Future
    } else if age_ns / 1_000_000 > i64::try_from(origin.stale_after_ms).unwrap_or(i64::MAX) {
        Freshness::Stale
    } else {
        Freshness::Fresh
    }
}

/// The store as the host's [`ReadingRecorder`].
#[derive(Debug)]
pub struct StoreRecorder {
    store: ReadingStore,
}

impl StoreRecorder {
    /// Wraps an open store.
    #[must_use]
    pub const fn new(store: ReadingStore) -> Self {
        StoreRecorder { store }
    }

    /// The store, for reads.
    #[must_use]
    pub const fn store(&self) -> &ReadingStore {
        &self.store
    }
}

impl ReadingRecorder for StoreRecorder {
    fn record(&mut self, origin: &ReadingOrigin<'_>, reading: &Reading) {
        // A failed append is counted inside the store; readings are served
        // regardless.
        let _ = self.store.record(&Entry {
            instrument: origin.instrument,
            identity: identity_fingerprint(origin.identity),
            freshness: freshness(origin, reading),
            now: origin.now,
            reading,
        });
    }

    fn on_tick(&mut self, now: UtcNanos) {
        self.store.maintain(now);
    }

    fn status(&self) -> Option<StoreStats> {
        Some(self.store.stats())
    }

    fn reading_store(&self) -> Option<&ReadingStore> {
        Some(&self.store)
    }
}

#[cfg(test)]
pub(super) fn freshness_for_test(origin: &ReadingOrigin<'_>, reading: &Reading) -> Freshness {
    freshness(origin, reading)
}
