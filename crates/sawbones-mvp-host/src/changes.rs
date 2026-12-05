//! The bench's change log, for `orient`'s cursor (design 7.1) and for any
//! tool that waits for a change (`wait_for`).
//!
//! The log is fed from one place only: [`crate::tools::Bench::observe`], the
//! host's own look at every subject after a tick. It records a subject when
//! its content digest differs from the one the log last saw for it. So it is
//! bench-wide (never per principal), and **a read never moves it**: what one
//! caller does cannot change what another is told has changed.
//!
//! A cursor is `c-<8 hex of the version epoch>-<seq>`: the epoch says which
//! run of the host made it, the sequence says how far along the log it was.
//! It is built by the host, parsed strictly and echoed only in its parsed,
//! canonical form.

use std::collections::{BTreeMap, VecDeque};

use sawbones_reading::UtcNanos;

use crate::shape::{content_digest, hex};

/// The most entries the log keeps; the oldest are dropped first.
pub const LOG_CAP: usize = 512;

/// One recorded change.
#[derive(Debug, Clone)]
struct Entry {
    seq: u64,
    subject: String,
    at: UtcNanos,
}

/// A bounded log of which subject changed when.
#[derive(Debug, Default)]
pub struct ChangeLog {
    entries: VecDeque<Entry>,
    /// The sequence of the newest entry ever made (0 before the first).
    last_seq: u64,
    /// The digest the log last saw for each subject.
    last: BTreeMap<String, [u8; 32]>,
}

impl ChangeLog {
    /// An empty log.
    #[must_use]
    pub fn new() -> Self {
        ChangeLog::default()
    }

    /// The host saw `digest` as the content of `subject` at `at`. An entry is
    /// made when it is not the digest last seen for that subject.
    pub fn record(&mut self, subject: &str, digest: &[u8; 32], at: UtcNanos) {
        if self.last.get(subject) == Some(digest) {
            return;
        }
        self.last.insert(subject.to_owned(), *digest);
        self.last_seq = self.last_seq.saturating_add(1);
        self.entries.push_back(Entry {
            seq: self.last_seq,
            subject: subject.to_owned(),
            at,
        });
        while self.entries.len() > LOG_CAP {
            self.entries.pop_front();
        }
    }

    /// The sequence of the newest entry (0 when there is none).
    #[must_use]
    pub const fn last_seq(&self) -> u64 {
        self.last_seq
    }

    /// How many entries the log holds now.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether the log holds no entry.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// The entries made after `seq`, or `None` when some of them have been
    /// dropped (the log no longer reaches back that far). Returns the number
    /// of entries and, oldest first, each subject once with the time of its
    /// latest change.
    #[must_use]
    pub fn since(&self, seq: u64) -> Option<(usize, Vec<(String, UtcNanos)>)> {
        if let Some(first) = self.entries.front() {
            if first.seq > seq.saturating_add(1) {
                return None;
            }
        } else if self.last_seq > seq {
            return None;
        }
        Some(Self::fold(self.entries.iter().filter(|e| e.seq > seq)))
    }

    /// The entries whose time is within `window_ns` before `now`: as
    /// [`ChangeLog::since`].
    #[must_use]
    pub fn within(&self, now: UtcNanos, window_ns: i64) -> (usize, Vec<(String, UtcNanos)>) {
        Self::fold(
            self.entries
                .iter()
                .filter(|e| now.nanos_since(e.at) <= window_ns),
        )
    }

    /// Counts the entries and keeps each subject once, at its latest
    /// change, ordered by that change (oldest first). A map keyed by
    /// subject, so it is O(n log n) over at most [`LOG_CAP`] entries.
    fn fold<'a>(entries: impl Iterator<Item = &'a Entry>) -> (usize, Vec<(String, UtcNanos)>) {
        let mut count = 0usize;
        let mut latest: BTreeMap<&'a str, (u64, UtcNanos)> = BTreeMap::new();
        for e in entries {
            count += 1;
            latest.insert(e.subject.as_str(), (e.seq, e.at));
        }
        let mut subjects: Vec<(u64, String, UtcNanos)> = latest
            .into_iter()
            .map(|(s, (seq, at))| (seq, s.to_owned(), at))
            .collect();
        subjects.sort_unstable_by_key(|(seq, ..)| *seq);
        (
            count,
            subjects.into_iter().map(|(_, s, at)| (s, at)).collect(),
        )
    }
}

/// What changed since a cursor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Changes {
    /// Each subject that changed, with the time of its latest change, oldest
    /// first, one entry per subject.
    pub entries: Vec<(String, UtcNanos)>,
    /// The cursor now.
    pub to: String,
}

/// Why a cursor cannot be used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CursorError {
    /// Not a cursor this host makes (wrong shape, or one it never issued).
    Malformed,
    /// A cursor from another run of the host (the version epoch differs).
    OtherRun,
    /// A cursor from this run, older than the log keeps.
    TooOld,
}

/// The 8 hex characters of a run's version epoch that a cursor carries.
#[must_use]
pub fn epoch_tag(epoch: i64) -> String {
    let d = content_digest(&epoch.to_be_bytes());
    hex(&d[..4])
}

/// A cursor for this run at `seq`.
#[must_use]
pub fn make_cursor(epoch: i64, seq: u64) -> String {
    format!("c-{}-{seq}", epoch_tag(epoch))
}

/// The one cursor grammar, shared with the sterile half (#430).
pub use sawbones_mcp::sterile::parse_cursor;

#[cfg(test)]
mod tests {
    use super::*;

    fn t(n: i64) -> UtcNanos {
        UtcNanos::from_unix_nanos(n)
    }

    #[test]
    fn a_digest_that_did_not_change_makes_no_entry() {
        let mut log = ChangeLog::new();
        log.record("a", &[1; 32], t(1));
        log.record("a", &[1; 32], t(2));
        log.record("b", &[1; 32], t(3));
        assert_eq!(log.len(), 2);
        assert_eq!(log.last_seq(), 2);
        log.record("a", &[2; 32], t(4));
        assert_eq!(log.last_seq(), 3);
    }

    #[test]
    fn since_gives_each_subject_once_oldest_first() {
        let mut log = ChangeLog::new();
        log.record("a", &[1; 32], t(1));
        log.record("b", &[1; 32], t(2));
        log.record("a", &[2; 32], t(3));
        let (n, subjects) = log.since(1).unwrap();
        assert_eq!(n, 2);
        assert_eq!(
            subjects,
            vec![("b".to_owned(), t(2)), ("a".to_owned(), t(3))]
        );
        let (n, subjects) = log.since(3).unwrap();
        assert_eq!((n, subjects.len()), (0, 0));
    }

    #[test]
    fn the_log_is_bounded_and_says_when_a_cursor_is_too_old() {
        let mut log = ChangeLog::new();
        for i in 0..(LOG_CAP as u64 + 10) {
            log.record("a", &[u8::try_from(i % 250).unwrap(); 32], t(1));
            log.record("a", &[255; 32], t(1));
        }
        assert_eq!(log.len(), LOG_CAP);
        assert!(log.since(0).is_none());
        assert!(log.since(log.last_seq()).is_some());
    }

    #[test]
    fn cursors_parse_strictly() {
        let c = make_cursor(7, 12);
        let (tag, seq) = parse_cursor(&c).unwrap();
        assert_eq!(tag, epoch_tag(7));
        assert_eq!(seq, 12);
        for bad in [
            "",
            "c-",
            "c-1234567-1",
            "c-123456789-1",
            "c-1234567G-1",
            "c-12345678-",
            "c-12345678-01",
            "c-12345678--1",
            "C-12345678-1",
            "c-12345678-1x",
            "c-12345678-123456789012345678901",
        ] {
            assert!(parse_cursor(bad).is_none(), "{bad}");
        }
    }
}
