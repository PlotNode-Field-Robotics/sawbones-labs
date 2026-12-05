//! # sawbones-export: PROVISIONAL
//!
//! The export envelope `saw-obs/1`, and the bench-side parts around it. The
//! format is section 5 of `docs/flynnos-alignment.md`; the owner approved
//! writing readings in it from day one, kept on the bench until FlynnOS
//! collects them. **Nothing here has run on the real bench yet**, and the
//! format is a proposal that may change by a new version byte.
//!
//! ## What is here
//!
//! - [`Entry`]: one observation, 16 fields, with [`Entry::encode`] and
//!   [`Entry::decode`] (exactly one valid encoding; panic-free on any input;
//!   the function to fuzz) and [`Entry::from_reading`], the only path from a
//!   host `Reading` into the export.
//! - [`idempotency_key`], [`entry_digest`], [`segment_digest`]: SHA-256 with
//!   the document's tags.
//! - [`NodeId`]: 16 random bytes made on first start and kept in a state
//!   directory. Never derived from a hardware serial.
//! - [`Sequence`] and [`Checkpoint`]: the gap-free per-node sequence and its
//!   durability rule (see [`sequence`]).
//! - [`Outbox`] and [`read_outbox`]: append-only segment files, a monotonic
//!   hold on `t_rx`, rotation by size and age, segment digests, recovery of a
//!   torn tail (see [`outbox`]).
//! - [`ChangeFilter`]: send on change plus a heartbeat, as a pure type.
//!
//! ## What is not here
//!
//! No network, no sender, no signing, no FlynnOS code, no hardware access.
//! No wiring into a bench host: that crate decides which readings to offer
//! the filter and the outbox. The document puts the node id, sequence and
//! outbox in the host crate (`sawbones-mvp-host`); they are here so they can be tested alone and
//! reused by it.
//!
//! ## No outside text crosses
//!
//! An entry holds numbers, codes and short strings that were checked against
//! a character set. This crate never names the untrusted-text type and never
//! calls its raw accessor; `tests/no_world_text.rs` and the exhaustive
//! destructuring test in `entry.rs` keep it so.
//!
//! ## Choices where the document is silent
//!
//! | Question | Choice |
//! | --- | --- |
//! | Empty `src`, `qty`, `val` | Refused. Only `unit` may have length 0 |
//! | `src` must contain `/` | Not enforced; only the character set is |
//! | Non-ASCII unit such as `°C`, `Ω` | Accepted: `unit` follows `sawbones_reading::Unit` (UTF-8, 1 to 16 **bytes**, no whitespace, control character, angle bracket or backslash). Lead correction. `src`, `qty` and `val` stay ASCII |
//! | `val` syntax | The `DecimalValue` rule of `sawbones-reading`, ASCII only. Text is kept as sent: `3.30` and `3.3` are different entries |
//! | `tier` byte | An explicit map (`tier_code`), never a cast: `Trust` is declared highest first but the envelope numbers 4 to 0 |
//! | Uncertainty from nanoseconds | Rounded **up** to whole milliseconds; a value that does not fit below the reserved maximum becomes "unknown" |
//! | `Some(i64::MIN)` source time, `Some(u32::MAX)` uncertainty | Refused: they are the reserved "none" and "unknown" codes |
//! | `held` argument of `from_reading` | Sets flag bit 0 as given. The outbox does the hold itself and sets it |
//! | Tag then data in hashes | Raw tag bytes, then the data: no separator, no length prefix |
//! | Digest file | 64 lower-case hex characters and a newline, `seg-<first seq>.saw.sha256` |
//! | First sequence number | 0. `u64::MAX` is never issued |
//! | Fixed part | 51 bytes without the four length bytes; the minimum entry is 58 and the maximum 263 |
//!
//! ## Unverified
//!
//! Whether `fsync` on the bench's SD card or flash really reaches the medium,
//! and how a power cut leaves the final record on that file system. The
//! recovery code handles a cut-short record, a zero-filled tail and a
//! complete but undecodable last record; other shapes are reported as damage,
//! not repaired. To verify on the bench by pulling power during a write loop.

#![forbid(unsafe_code)]

pub mod digest;
pub mod entry;
pub mod filter;
mod fsutil;
mod hex;
pub mod node;
pub mod outbox;
pub mod sequence;

pub use digest::{entry_digest, idempotency_key, segment_digest, Digest};
pub use entry::{
    BuildError, DecodeError, Entry, EntryParts, Field, TimeQuality, FIXED_BYTES, MAX_ENTRY_BYTES,
    MIN_ENTRY_BYTES, VERSION,
};
pub use filter::{ChangeFilter, Decision, EmitReason, FilterConfig};
pub use node::{FixedRandom, NodeId, NodeIdError, RandomSource, UrandomSource};
pub use outbox::{
    read_outbox, Appended, CorruptKind, Entries, Outbox, OutboxConfig, OutboxError, Recovery,
    TornCause,
};
pub use sequence::{Checkpoint, CheckpointError, Sequence, SequenceExhausted};
