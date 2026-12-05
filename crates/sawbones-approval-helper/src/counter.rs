//! The per-signer counter (HWS-APR-5): one strictly rising number for each
//! kind's key, stored **before** the signature is made, so a crash burns a
//! number and never reuses one.

use crate::kind::Kind;
use std::collections::HashMap;
use std::path::PathBuf;

/// A counter value. Starts at 1; 0 is never signed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Counter(u64);

impl Counter {
    /// The number.
    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }
}

/// Why a counter could not be reserved.
#[derive(Debug, thiserror::Error)]
pub enum CounterError {
    /// The stored value is not a number. It is never reset, since a reset
    /// would reopen old approvals.
    #[error("counter store is corrupt")]
    Corrupt,
    /// The counter is at its largest value.
    #[error("counter is exhausted")]
    Exhausted,
    /// Reading or writing the store failed.
    #[error("counter store io: {0}")]
    Io(String),
}

/// Where the counters live.
pub trait CounterStore {
    /// Takes the next number for `kind` and makes it durable before it
    /// returns. A failure gives no number.
    ///
    /// # Errors
    /// [`CounterError`] if the store is unreadable, corrupt or exhausted.
    fn reserve(&mut self, kind: Kind) -> Result<Counter, CounterError>;
}

/// Counters in memory, for tests and simulation. Lost on exit, so never for
/// a real bench.
#[derive(Debug, Default)]
pub struct MemoryCounters(HashMap<Kind, u64>);

impl CounterStore for MemoryCounters {
    fn reserve(&mut self, kind: Kind) -> Result<Counter, CounterError> {
        let slot = self.0.entry(kind).or_insert(0);
        *slot = slot.checked_add(1).ok_or(CounterError::Exhausted)?;
        Ok(Counter(*slot))
    }
}

/// One file per kind in a directory: the last number reserved, in decimal.
/// Written to a temporary file, synced, renamed over the old one, and the
/// directory synced.
#[derive(Debug)]
pub struct FileCounters {
    dir: PathBuf,
}

impl FileCounters {
    /// Counters under `dir`, which must exist.
    #[must_use]
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    fn io(e: &std::io::Error) -> CounterError {
        CounterError::Io(e.to_string())
    }
}

impl CounterStore for FileCounters {
    fn reserve(&mut self, kind: Kind) -> Result<Counter, CounterError> {
        use std::io::Write;
        // One reservation at a time per kind, across processes: two helpers
        // must never read the same last value.
        let lock = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(self.dir.join(format!("{}.lock", kind.wire_name())))
            .map_err(|e| Self::io(&e))?;
        lock.lock().map_err(|e| Self::io(&e))?;
        let path = self.dir.join(format!("{}.counter", kind.wire_name()));
        let last = match std::fs::read_to_string(&path) {
            Ok(text) => {
                let digits = text.strip_suffix('\n').unwrap_or(&text);
                if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
                    return Err(CounterError::Corrupt);
                }
                digits.parse::<u64>().map_err(|_| CounterError::Corrupt)?
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => 0,
            Err(e) => return Err(Self::io(&e)),
        };
        let next = last.checked_add(1).ok_or(CounterError::Exhausted)?;
        let tmp = self.dir.join(format!("{}.counter.tmp", kind.wire_name()));
        let mut file = std::fs::File::create(&tmp).map_err(|e| Self::io(&e))?;
        file.write_all(format!("{next}\n").as_bytes())
            .map_err(|e| Self::io(&e))?;
        file.sync_all().map_err(|e| Self::io(&e))?;
        drop(file);
        std::fs::rename(&tmp, &path).map_err(|e| Self::io(&e))?;
        std::fs::File::open(&self.dir)
            .and_then(|d| d.sync_all())
            .map_err(|e| Self::io(&e))?;
        Ok(Counter(next))
    }
}
