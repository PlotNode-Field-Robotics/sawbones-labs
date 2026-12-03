//! The per-node sequence and the checkpoint file that backs it.
//!
//! ## The durability rule
//!
//! The sequence is gap-free and never reused. A bench loses power at odd
//! moments, so the rule is written down in terms of what is on disk:
//!
//! 1. A sequence number is **used** only when its entry is durable: the
//!    outbox appended the record and called `sync_all` on the segment file
//!    before the append returned. A number handed to a record that was not
//!    synced was never used, and may be handed out again after a restart.
//!    Nothing outside the outbox has seen such a record, so no key is reused.
//! 2. On every start the next number is the larger of two sources:
//!    the entry after the **last record of the outbox** (found by scanning
//!    the last segment) and the **checkpoint**.
//! 3. The checkpoint is a 16-byte file in the state directory, replaced
//!    atomically (write, sync, rename, sync the directory) each time a
//!    segment is sealed, and holds the next number and the last `t_rx`. It is
//!    what keeps the sequence going if every segment has been removed after
//!    collection. Anything that prunes segments must keep the newest sealed
//!    segment or rely on the checkpoint written when it was sealed.
//! 4. The number `u64::MAX` is never issued; when the next number would be
//!    that, the sequence is exhausted and appends fail.
//!
//! A crash at any point therefore loses at most the one unsynced record, and
//! recovery gives the same next number whether the checkpoint is current,
//! one segment behind, or absent.

use std::fs;
use std::io;
use std::path::Path;

use thiserror::Error;

use crate::fsutil;

/// Name of the checkpoint file inside the state directory.
pub const CHECKPOINT_FILE: &str = "checkpoint";

/// The checkpoint is exactly this long.
pub const CHECKPOINT_BYTES: usize = 16;

/// Stands for "no `t_rx` yet" in the checkpoint file.
const FLOOR_NONE: i64 = i64::MIN;

/// Why the checkpoint could not be loaded or stored.
#[derive(Debug, Error)]
pub enum CheckpointError {
    /// The file exists but could not be read.
    #[error("the sequence checkpoint exists but cannot be read")]
    Unreadable(#[source] io::Error),
    /// The file is not 16 bytes. It is left untouched and nothing is guessed.
    #[error("the sequence checkpoint is not 16 bytes long")]
    WrongSize,
}

/// What the state directory remembers between segments.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Checkpoint {
    /// Every sequence number below this one is used.
    pub next_seq: u64,
    /// The last `t_rx` written, if any.
    pub floor: Option<i64>,
}

impl Checkpoint {
    /// Loads the checkpoint; `None` when the file does not exist.
    pub fn load(state_dir: &Path) -> Result<Option<Self>, CheckpointError> {
        let bytes = match fs::read(state_dir.join(CHECKPOINT_FILE)) {
            Ok(b) => b,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(CheckpointError::Unreadable(e)),
        };
        let array: [u8; CHECKPOINT_BYTES] = bytes
            .as_slice()
            .try_into()
            .map_err(|_| CheckpointError::WrongSize)?;
        let (seq, floor) = array.split_at(8);
        let next_seq = u64::from_be_bytes(seq.try_into().map_err(|_| CheckpointError::WrongSize)?);
        let floor = i64::from_be_bytes(floor.try_into().map_err(|_| CheckpointError::WrongSize)?);
        Ok(Some(Self {
            next_seq,
            floor: (floor != FLOOR_NONE).then_some(floor),
        }))
    }

    /// Stores the checkpoint atomically.
    pub fn store(&self, state_dir: &Path) -> io::Result<()> {
        let mut bytes = Vec::with_capacity(CHECKPOINT_BYTES);
        bytes.extend_from_slice(&self.next_seq.to_be_bytes());
        bytes.extend_from_slice(&self.floor.unwrap_or(FLOOR_NONE).to_be_bytes());
        fsutil::write_atomic(state_dir, CHECKPOINT_FILE, &bytes)
    }
}

/// All 2^64 - 1 numbers are used.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[error("the sequence is exhausted")]
pub struct SequenceExhausted;

/// The in-memory counter. It does no I/O: the outbox decides when a number
/// counts as used and calls [`Sequence::advance`] after the sync.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sequence {
    next: u64,
}

impl Sequence {
    /// A fresh sequence, starting at 0.
    pub const fn new() -> Self {
        Self { next: 0 }
    }

    /// The next number after recovery: the larger of the checkpoint's and the
    /// one after the last record in the outbox.
    pub fn recover(checkpoint_next: Option<u64>, last_in_outbox: Option<u64>) -> Self {
        let from_tail = last_in_outbox.map_or(0, |last| last.saturating_add(1));
        Self {
            next: checkpoint_next.unwrap_or(0).max(from_tail),
        }
    }

    /// The number the next entry gets, without using it.
    pub fn peek(&self) -> Result<u64, SequenceExhausted> {
        if self.next == u64::MAX {
            Err(SequenceExhausted)
        } else {
            Ok(self.next)
        }
    }

    /// The raw next value (for the checkpoint), exhausted or not.
    pub const fn next_value(&self) -> u64 {
        self.next
    }

    /// Marks the number from [`Sequence::peek`] as used.
    pub fn advance(&mut self) -> Result<(), SequenceExhausted> {
        self.peek()?;
        self.next += 1;
        Ok(())
    }
}

impl Default for Sequence {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unique_dir(name: &str) -> std::path::PathBuf {
        let dir =
            std::env::temp_dir().join(format!("sawbones-export-seq-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_new_sequence_is_gap_free_from_zero() {
        let mut s = Sequence::new();
        for expect in 0..1000u64 {
            assert_eq!(s.peek().unwrap(), expect);
            // Peeking does not use the number.
            assert_eq!(s.peek().unwrap(), expect);
            s.advance().unwrap();
        }
    }

    #[test]
    fn recovery_takes_the_larger_source() {
        assert_eq!(Sequence::recover(None, None).next_value(), 0);
        assert_eq!(Sequence::recover(Some(5), None).next_value(), 5);
        assert_eq!(Sequence::recover(None, Some(5)).next_value(), 6);
        assert_eq!(Sequence::recover(Some(5), Some(4)).next_value(), 5);
        assert_eq!(Sequence::recover(Some(5), Some(5)).next_value(), 6);
        assert_eq!(Sequence::recover(Some(3), Some(9)).next_value(), 10);
    }

    #[test]
    fn the_maximum_value_is_never_issued() {
        let mut s = Sequence::recover(Some(u64::MAX - 1), None);
        assert_eq!(s.peek().unwrap(), u64::MAX - 1);
        s.advance().unwrap();
        assert_eq!(s.peek(), Err(SequenceExhausted));
        assert_eq!(s.advance(), Err(SequenceExhausted));
        assert_eq!(
            Sequence::recover(None, Some(u64::MAX)).peek(),
            Err(SequenceExhausted)
        );
        assert_eq!(
            Sequence::recover(None, Some(u64::MAX - 1)).peek(),
            Err(SequenceExhausted)
        );
    }

    #[test]
    fn the_checkpoint_round_trips() {
        let dir = unique_dir("round");
        assert_eq!(Checkpoint::load(&dir).unwrap(), None);
        for cp in [
            Checkpoint {
                next_seq: 0,
                floor: None,
            },
            Checkpoint {
                next_seq: 77,
                floor: Some(1_795_631_400_000_000_000),
            },
            Checkpoint {
                next_seq: u64::MAX,
                floor: Some(-5),
            },
        ] {
            cp.store(&dir).unwrap();
            assert_eq!(Checkpoint::load(&dir).unwrap(), Some(cp));
            assert_eq!(
                fs::read(dir.join(CHECKPOINT_FILE)).unwrap().len(),
                CHECKPOINT_BYTES
            );
        }
        assert!(!dir.join("checkpoint.tmp").exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_wrong_sized_or_unreadable_checkpoint_is_refused() {
        for len in [0usize, 8, 15, 17] {
            let dir = unique_dir(&format!("bad{len}"));
            fs::write(dir.join(CHECKPOINT_FILE), vec![1u8; len]).unwrap();
            assert!(
                matches!(Checkpoint::load(&dir), Err(CheckpointError::WrongSize)),
                "{len}"
            );
            let _ = fs::remove_dir_all(&dir);
        }
        let dir = unique_dir("dir-as-file");
        fs::create_dir_all(dir.join(CHECKPOINT_FILE)).unwrap();
        assert!(matches!(
            Checkpoint::load(&dir),
            Err(CheckpointError::Unreadable(_))
        ));
        let _ = fs::remove_dir_all(&dir);
    }
}
