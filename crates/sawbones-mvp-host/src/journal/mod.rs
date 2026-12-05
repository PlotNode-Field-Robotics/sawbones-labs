//! The intent journal (design `docs/triage-ax-design.md`, section 9.6).
//!
//! An append-only, hash-chained file owned by the daemon. Every change the
//! bench makes goes through it in three steps:
//!
//! 1. the **intent** (key, principal, plan digest, steps, guarantee, latch
//!    state) is written and synced **before the first effect**;
//! 2. each send and each proof is appended as an **effect**;
//! 3. the **outcome** is appended, and the receipt points at it (`jr-N`).
//!
//! A refusal before any effect is journaled too, with the principal and its
//! latch state (`docs/closed-vocabularies.md`, "Refusal shape").
//!
//! ## What it promises, and no more
//!
//! - If the journal cannot be written, no write happens: an effect needs an
//!   [`IntentToken`], and only [`Journal::record_intent`] makes one, after
//!   the intent line and the head mirror are both synced. After any failed
//!   write the journal refuses every further write until it is opened again,
//!   so the file never holds a line the daemon did not see land.
//! - After a crash, an intent with no outcome is listed by
//!   [`Journal::unsettled`]. It is never reported as failed and never retried
//!   here; the restart settles it ([`Journal::settle`]). For a step whose
//!   effect nothing can read back (a serial send), [`Journal::driver_settlement`]
//!   settles it from the driver's own write and drain records, as 9.6 says.
//! - "This key was never seen" means: nothing was attempted through this
//!   journal since its recorded head. It says nothing about a person at the
//!   front panel, another program on the same port, a restored storage card,
//!   or storage that acknowledged a sync and lost it. Those are the named
//!   residuals of 9.6.
//! - **The head is mirrored** to a second file outside the journal's
//!   directory (later the trust root's counter, 9.6). At open, the journal is
//!   refused for writing if its head has gone backwards against the mirror,
//!   or has forked from it. Deleting both files together is not caught here:
//!   that is what the trust root's counter is for. Two more gaps close the
//!   same way and are named here so nothing reads them as covered: a mirror
//!   that lags by exactly one entry is accepted (a crash between the journal's
//!   sync and the mirror's leaves exactly that, so a one-entry rollback with
//!   the mirror put back to match cannot be told from it, #473), and a
//!   journal with entries and no mirror is refused (#474).
//!
//! ## What it refuses (#499)
//!
//! - **One writer.** [`Journal::open`] takes an exclusive, non-blocking
//!   lock on the journal file and holds it until the journal is dropped. A
//!   second open of the same state directory while the first is alive fails
//!   with [`JournalError::Locked`] and does not touch the file, so two
//!   processes cannot interleave appends and fork the chain.
//! - **A started marker before every effect.** [`Effect::WriteStarted`]
//!   (serialized as `write_started`, unchanged on disk) is the *started*
//!   marker for every kind of effect, not only serial writes. A
//!   [`Journal::record_effect`] of anything else for step `k` is refused with
//!   [`JournalError::NoStartMarker`] unless step `k` already has the marker.
//!   This is what makes "not sent" true: no send can have happened without a
//!   marker in the journal first. The rule is checked at append, not when an
//!   existing file is read, so no journal written before it is refused.
//! - **A settlement that agrees with the effects.** [`Journal::settle`] and
//!   [`Journal::record_outcome`] refuse, with
//!   [`JournalError::Inconsistent`], an outcome and settlement that disagree
//!   with the effects recorded for the intent. The table is on
//!   [`check_settlement`].
//!
//! A refusal of any of these writes nothing and does not poison the journal.
//!
//! ## What a receipt reads from it (#500)
//!
//! - [`Journal::entry_hash`]: the chain hash of an entry (the receipt's
//!   `journal.sha256`).
//! - [`LatchState::Tripped`] names the taint, as a [`TaintOrigin`].
//! - [`Effect::Proof`] carries the source instrument, `age_ms` and the value
//!   before and after, as [`DecimalText`] (a closed grammar, checked in the
//!   constructor).
//! - [`Journal::last_settled_for`]: a target's last settled intent.
//!
//! **Format change, new-format only.** These change the entry format
//! (`latch` and `proof` lines). There are no deployed journals yet, so no
//! reader for the old lines exists: a journal written before #500 is refused
//! as damaged at open.
//!
//! ## Format
//!
//! One line per entry: 64 lowercase hex digits, a space, a JSON object, a
//! newline. The hex is SHA-256 over a domain tag, the previous entry's hash
//! (32 zero bytes for the first) and the JSON bytes exactly as written. The
//! JSON holds `seq` (1, 2, 3, ...: never reused), `at` (host clock, Unix
//! nanoseconds) and `body`, one of four closed kinds. Every string in it is
//! host-validated against a closed character set before it is written and
//! again when it is read; no outside text reaches the file.
//!
//! A last line with no newline, or a tail of zero bytes, is a torn write: it
//! is cut off at open and counted. Any other damage (a line that does not
//! parse, a hash that does not chain, a sequence out of order) refuses the
//! journal for writing; nothing is guessed or skipped.
//!
//! ## The fence
//!
//! The same bar as the reading store: the state directory must be a real
//! directory of the daemon's user with no group or other bit, `journal/` is
//! made 0700, the file and the mirror 0600 with `O_NOFOLLOW`, and the tree
//! must pass [`crate::peer::check_state_tree`].
//!
//! ## Idempotency keys (design 9.5)
//!
//! The journal keeps an index of every key it has bound, per principal,
//! built when it is opened and kept up to date by every append, so a lookup
//! never scans the file. A key is bound to a request when its intent reaches
//! the journal; the request's fingerprint is the intent's `plan_digest`.
//! [`Journal::key_status`] answers, for a principal, a key and a
//! fingerprint, one of four things ([`KeyStatus`]): the key is free, the
//! same request already settled (replay the first receipt, no new effect),
//! the same request is still in flight, or the key was bound to a different
//! request (`idempotency_key_reused`). [`Journal::record_intent`] refuses
//! anything but a free key, so a second effect for one key cannot be
//! journaled even by a caller that skipped the check.
//!
//! **A refusal before any effect releases the key**: an intent whose outcome
//! is `not_applied` with no effect journaled (refused at commit, approval
//! declined or expired) frees its key, so the retry after a conflict may use
//! the same key. An intent that had any effect keeps its key for good, even
//! when it was rolled back. Keys are kept for the life of the journal; the
//! index is rebuilt from the journal itself, so it cannot disagree with it.
//!
//! **PROVISIONAL**: nothing here has run on the real bench. No tool writes
//! through it yet; `plan` and `invoke_safe` (#448, #449) are its first
//! users.

use std::collections::{BTreeMap, HashMap};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use sawbones_reading::UtcNanos;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::peer::{check_state_tree, PathProblem};
use crate::shape::hex;
use crate::store::nofollow;

#[cfg(test)]
mod tests;

/// The journal's directory under the state directory.
pub const JOURNAL_DIR: &str = "journal";
/// The journal file in [`JOURNAL_DIR`].
pub const JOURNAL_FILE: &str = "intents.jrn";
/// The head mirror, in the state directory itself (a second place, outside
/// the journal's directory).
pub const MIRROR_FILE: &str = "journal-head";

/// The domain tag hashed in front of every entry.
const CHAIN_TAG: &[u8] = b"saw-journal/1\0";
/// The first line of the mirror file.
const MIRROR_MAGIC: &str = "saw-journal-head/1";
/// The longest line the journal writes or accepts, in bytes.
pub const MAX_LINE: usize = 16 * 1024;
/// The most steps one intent may carry.
pub const MAX_STEPS: usize = 64;

// ---------------------------------------------------------------------------
// Validated strings
// ---------------------------------------------------------------------------

/// Why a value could not go into the journal. Host-written; the refused
/// value is never repeated back.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum FieldError {
    /// An idempotency key outside 8 to 128 characters of `A-Z a-z 0-9 . _ : -`.
    #[error("an idempotency key is 8 to 128 characters of A-Z, a-z, 0-9, '.', '_', ':' and '-'")]
    Key,
    /// A principal name outside 1 to 64 characters of `A-Z a-z 0-9 _ - .`.
    #[error("a principal is 1 to 64 characters of A-Z, a-z, 0-9, '_', '-' and '.'")]
    Principal,
    /// An operation kind outside 1 to 48 characters of `a-z 0-9 _ .`.
    #[error("an operation kind is 1 to 48 characters of a-z, 0-9, '_' and '.'")]
    OpKind,
    /// A target outside 1 to 64 characters of `A-Z a-z 0-9 _ . / -`.
    #[error("a target is 1 to 64 characters of A-Z, a-z, 0-9, '_', '.', '/' and '-'")]
    Target,
    /// A refusal code outside 1 to 48 characters of `a-z 0-9 _`.
    #[error("a refusal code is 1 to 48 characters of a-z, 0-9 and '_'")]
    Code,
    /// A decimal value outside the closed grammar of [`DecimalText`].
    #[error("a decimal value is an optional sign, digits, and optionally a point and digits, in at most 32 characters")]
    Decimal,
    /// More than [`MAX_STEPS`] steps, or none.
    #[error("an intent has 1 to 64 steps")]
    Steps,
}

fn check(s: &str, min: usize, max: usize, ok: impl Fn(u8) -> bool) -> bool {
    (min..=max).contains(&s.len()) && s.bytes().all(ok)
}

macro_rules! checked_string {
    ($(#[$doc:meta])* $name:ident, $min:expr, $max:expr, $err:expr, $ok:expr) => {
        $(#[$doc])*
        #[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
        #[serde(transparent)]
        pub struct $name(String);

        impl $name {
            /// Checks `s` and keeps it.
            ///
            /// # Errors
            ///
            /// The [`FieldError`] for this kind of value.
            pub fn new(s: &str) -> Result<Self, FieldError> {
                if check(s, $min, $max, $ok) {
                    Ok($name(s.to_owned()))
                } else {
                    Err($err)
                }
            }

            /// The checked text.
            #[must_use]
            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
                let s = String::deserialize(d)?;
                $name::new(&s).map_err(serde::de::Error::custom)
            }
        }
    };
}

checked_string!(
    /// An idempotency key (design 9.5): 8 to 128 characters of
    /// `A-Z a-z 0-9 . _ : -`.
    IdemKey,
    8,
    128,
    FieldError::Key,
    |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b':' | b'-')
);
checked_string!(
    /// The principal a change is made for: the host's name for an agent
    /// login, never text the agent wrote. A superset of the daemon's
    /// principal names (`daemon_config::Principal`), so every one fits.
    Principal,
    1,
    64,
    FieldError::Principal,
    |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.')
);
checked_string!(
    /// An operation kind from the compiled vocabulary (design 9.1), for
    /// example `meter.configure`.
    OpKind,
    1,
    48,
    FieldError::OpKind,
    |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'.')
);
checked_string!(
    /// What an operation acts on: an instrument id, a port or a record path.
    Target,
    1,
    64,
    FieldError::Target,
    |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'/' | b'-')
);
checked_string!(
    /// A typed refusal code (design 9.4, closed vocabularies "Refusal shape").
    Code,
    1,
    48,
    FieldError::Code,
    |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_'
);

/// The longest [`DecimalText`], in characters.
pub const MAX_DECIMAL: usize = 32;

/// A measured value as a decimal string (design 9.4, the receipt's `values`
/// `from` and `to`): an optional `+` or `-`, one or more digits, and
/// optionally a `.` followed by one or more digits, in at most
/// [`MAX_DECIMAL`] characters. No exponent, no spaces, no unit, no text.
/// Checked by [`DecimalText::new`], so a value outside the grammar cannot be
/// journaled, and again when a journal is read.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(transparent)]
pub struct DecimalText(String);

impl DecimalText {
    /// Checks `s` against the grammar and keeps it.
    ///
    /// # Errors
    ///
    /// [`FieldError::Decimal`].
    pub fn new(s: &str) -> Result<Self, FieldError> {
        if s.len() > MAX_DECIMAL {
            return Err(FieldError::Decimal);
        }
        let body = s.strip_prefix(['+', '-']).unwrap_or(s);
        let (int, frac) = match body.split_once('.') {
            Some((i, f)) => (i, Some(f)),
            None => (body, None),
        };
        let digits = |t: &str| !t.is_empty() && t.bytes().all(|b| b.is_ascii_digit());
        if digits(int) && frac.is_none_or(digits) {
            Ok(DecimalText(s.to_owned()))
        } else {
            Err(FieldError::Decimal)
        }
    }

    /// The checked text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl<'de> Deserialize<'de> for DecimalText {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        DecimalText::new(&s).map_err(serde::de::Error::custom)
    }
}

/// A SHA-256 digest, written as 64 lowercase hex digits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Digest32(pub [u8; 32]);

impl Serialize for Digest32 {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&hex(&self.0))
    }
}

impl<'de> Deserialize<'de> for Digest32 {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        parse_hex32(&s)
            .map(Digest32)
            .ok_or_else(|| serde::de::Error::custom("a digest is 64 lowercase hex digits"))
    }
}

fn parse_hex32(s: &str) -> Option<[u8; 32]> {
    let b = s.as_bytes();
    if b.len() != 64 {
        return None;
    }
    let nib = |c: u8| match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        _ => None,
    };
    let mut out = [0u8; 32];
    for (i, o) in out.iter_mut().enumerate() {
        *o = (nib(b[2 * i])? << 4) | nib(b[2 * i + 1])?;
    }
    Some(out)
}

// ---------------------------------------------------------------------------
// Entry kinds (closed)
// ---------------------------------------------------------------------------

/// Where the outside content that tripped the latch came from (design 8:
/// "the receipt says which taint, if any, it saw"). A closed word that
/// mirrors the supervisor's `Origin` one for one (`sawbones_supervisor::latch`),
/// defined here so the journal does not depend on the supervisor. It holds
/// no text from the content.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaintOrigin {
    /// A device, module, broker or bus.
    Device,
    /// A plugin or decoder.
    Plugin,
    /// A file.
    File,
    /// A web page or any other fetched document.
    Page,
    /// An image.
    Image,
    /// Transcribed speech or other audio.
    Speech,
    /// A hand-off note or store card written by an agent.
    Note,
    /// The host started and nothing has cleared the latch since: no outside
    /// content has been seen, but nothing says what the agent's context
    /// already holds. This is the normal state right after the daemon starts.
    HostStart,
    /// The daemon restarted after outside content had reached this principal
    /// (or after the record of it could not be read), and nothing has cleared
    /// the latch since. The origin is not known.
    Carried,
}

impl From<sawbones_supervisor::Origin> for TaintOrigin {
    fn from(o: sawbones_supervisor::Origin) -> Self {
        use sawbones_supervisor::Origin as O;
        match o {
            O::Device => TaintOrigin::Device,
            O::Plugin => TaintOrigin::Plugin,
            O::File => TaintOrigin::File,
            O::Page => TaintOrigin::Page,
            O::Image => TaintOrigin::Image,
            O::Speech => TaintOrigin::Speech,
            O::Note => TaintOrigin::Note,
        }
    }
}

impl From<crate::latch::Tripped> for LatchState {
    /// A host latch is always tripped (it starts tripped and nothing in the
    /// bench MVP clears it), so this is always `Tripped`; the turn is dropped.
    fn from(t: crate::latch::Tripped) -> Self {
        use crate::latch::Tripped as T;
        LatchState::Tripped {
            origin: match t {
                T::HostStart => TaintOrigin::HostStart,
                T::Carried => TaintOrigin::Carried,
                T::Input { origin, .. } => origin.into(),
            },
        }
    }
}

/// The latch state at the time of an entry (design 8).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LatchState {
    /// Nothing outside has reached the agent's context.
    Clear,
    /// The latch was tripped, by content from `origin`.
    Tripped {
        /// Which kind of outside content it saw.
        origin: TaintOrigin,
    },
}

/// The guarantee a batch runs under (design 9.3). All three names are in the
/// closed vocabulary from the first release; `compensated` is not built.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Guarantee {
    /// Every step lands, or the bench's configuration and records equal
    /// those before.
    AllOrNothing,
    /// Every step lands, or each landed step's inverse runs (not built).
    Compensated,
    /// Steps run in order and stop at the first failure.
    OrderedStop,
}

/// One step of an intent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Step {
    /// The operation kind.
    pub op: OpKind,
    /// What it acts on.
    pub target: Target,
}

/// An intent: what is about to be attempted, written before the first effect.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Intent {
    /// The caller's idempotency key (design 9.5).
    pub key: IdemKey,
    /// Who it is for.
    pub principal: Principal,
    /// The plan digest, versions included; on the direct path, the digest of
    /// the canonical operations and the versions they carried (design 9.5).
    pub plan_digest: Digest32,
    /// The guarantee it runs under.
    pub guarantee: Guarantee,
    /// The steps, in order.
    pub steps: Vec<Step>,
    /// The principal's latch state when it was written.
    pub latch: LatchState,
}

/// How a step's proof was obtained (design 9.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    /// A different instrument shows the effect.
    VerifiedIndependent,
    /// The commanded device reports its own new state.
    VerifiedSelfReported,
    /// Nothing can show the effect; the OS confirms the bytes left.
    SettledByDriver,
    /// The read-back contradicted the command.
    Contradicted,
    /// No read-back could be had.
    NotShown,
}

/// One effect of a step, appended as it happens (design 9.6 step 2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Effect {
    /// The **started** marker, for every kind of effect, not only serial
    /// writes: journaled before the step's first effect of any kind, so
    /// that "never started" can be shown after a crash. The journal refuses
    /// any other effect of a step that has no marker (#499). The serialized
    /// name stays `write_started`.
    WriteStarted,
    /// The driver's write returned and its output drained.
    WriteDrained,
    /// The driver's write failed.
    WriteFailed,
    /// A proof of effect was taken.
    Proof {
        /// What kind of proof it was.
        verdict: Verdict,
        /// The instrument that showed the effect (the receipt's `source`);
        /// `None` for `settled_by_driver` and `not_shown`.
        source: Option<Target>,
        /// How old the reading was when it was taken, in milliseconds.
        age_ms: u64,
        /// The value before the change, if the step has one.
        from: Option<DecimalText>,
        /// The value after the change, if the step has one.
        to: Option<DecimalText>,
    },
    /// The step was put back (all-or-nothing undo).
    Undone,
    /// Putting the step back failed.
    UndoFailed,
}

/// The outcome words (design 9.4), used one way everywhere.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    /// Every step landed and was shown.
    Applied,
    /// Nothing was changed (refused, or landed and fully put back).
    NotApplied,
    /// Stopped mid-list, or a put-back failed.
    Partial,
    /// Sent, and no answer or a contradicted one.
    Unknown,
}

/// How an outcome that was not seen live was settled (design 9.6).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Settlement {
    /// Seen live: the daemon ran the steps and saw the outcome.
    Live,
    /// Settled at restart by reading the instruments.
    ReadAtRestart,
    /// Settled at restart from the driver's own drain record.
    SettledByDriver,
    /// Settled at restart: the write never started.
    NotSent,
    /// The owner's answer, recorded as an assumption, never a fact.
    OwnerAssumedSent,
    /// The owner's answer, recorded as an assumption, never a fact.
    OwnerAssumedNotSent,
    /// After a restart the daemon could not finish a journaled undo.
    IntermediateState,
}

/// The body of one journal entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum Body {
    /// An intent, written before the first effect.
    Intent(Intent),
    /// An effect of one step of the intent at sequence `intent`.
    Effect {
        /// The intent's sequence number.
        intent: u64,
        /// The step's index in the intent, from 0.
        step: u32,
        /// What happened.
        effect: Effect,
    },
    /// The outcome of the intent at sequence `intent`.
    Outcome {
        /// The intent's sequence number.
        intent: u64,
        /// The outcome word.
        outcome: Outcome,
        /// A typed code for the outcome, if it has one (`rolled_back`, ...).
        code: Option<Code>,
        /// How the outcome was settled.
        settlement: Settlement,
    },
    /// A refusal before any effect, with no intent.
    Refusal {
        /// Who asked.
        principal: Principal,
        /// The key, if the call carried a valid one.
        key: Option<IdemKey>,
        /// The typed refusal code.
        code: Code,
        /// The principal's latch state.
        latch: LatchState,
    },
}

/// One entry as it is on disk.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    /// Its sequence number, from 1; `jr-<seq>` is its handle.
    pub seq: u64,
    /// The host clock when it was written.
    pub at: UtcNanos,
    /// What it records.
    pub body: Body,
}

impl Entry {
    /// The entry's handle, `jr-<seq>` (design 6.3).
    #[must_use]
    pub fn handle(&self) -> String {
        format!("jr-{}", self.seq)
    }
}

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

/// Why the journal could not be opened or written. Host-written; no file
/// content.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum JournalError {
    /// The state directory is not a private directory of the daemon's user.
    #[error("the state directory is not a private directory of the daemon's user")]
    StateDir,
    /// The journal directory, file or mirror is not the daemon's private file.
    #[error("the journal or its head mirror is not the daemon's private regular file")]
    Fence,
    /// The state tree check refused.
    #[error("the journal directory failed the state tree check: {0}")]
    Tree(PathProblem),
    /// A line in the journal is damaged: it does not parse, does not chain or
    /// is out of order. The number is the 1-based line.
    #[error("the journal is damaged at line {0}; it is refused for writing")]
    Damaged(u64),
    /// The mirror says the journal had more entries than it has now.
    #[error("the journal's head has gone backwards against its mirror; it is refused for writing")]
    HeadWentBackwards,
    /// The mirror names an entry whose hash differs from the journal's.
    #[error("the journal has forked from its head mirror; it is refused for writing")]
    Forked,
    /// The mirror is missing while the journal holds any entry (#474: opening
    /// writes the mirror before anything can be appended, so a journal with
    /// entries and no mirror has had it removed), or lags by more than the
    /// one entry a crash can leave.
    #[error("the journal's head mirror is missing or stale; it is refused for writing")]
    MirrorStale,
    /// The mirror file does not parse.
    #[error("the journal's head mirror is damaged; the journal is refused for writing")]
    MirrorDamaged,
    /// An earlier write failed; nothing more is written until the journal is
    /// opened again.
    #[error("an earlier journal write failed; no write happens until the journal is reopened")]
    Poisoned,
    /// A file operation failed.
    #[error("a journal file operation failed: {0}")]
    Io(&'static str),
    /// A value could not be written.
    #[error("{0}")]
    Field(FieldError),
    /// An entry would be longer than [`MAX_LINE`].
    #[error("a journal entry would be longer than the journal accepts")]
    TooLong,
    /// The intent named has no open (unsettled) intent at that sequence.
    #[error("there is no unsettled intent at that journal entry")]
    NoOpenIntent,
    /// The step index is past the intent's steps.
    #[error("the step is not one of the intent's steps")]
    NoSuchStep,
    /// Another journal handle holds the lock on the journal file (#499).
    #[error("the journal file is locked by another open journal")]
    Locked,
    /// An effect other than the started marker for a step that has none
    /// (#499): the marker must be journaled before any effect.
    #[error("the step has no started marker; it must be journaled before any other effect")]
    NoStartMarker,
    /// The outcome and settlement disagree with the intent's recorded
    /// effects (#499).
    #[error("the outcome and settlement do not agree with the recorded effects: {0}")]
    Inconsistent(Inconsistency),
    /// A refusal with the code `journal_unavailable` was offered to the
    /// journal (#475). It cannot be journaled: it says the journal cannot be
    /// written, so it is returned to the caller and logged, never recorded.
    #[error("a journal_unavailable refusal is not journaled")]
    NotJournaled,
    /// The idempotency key is already bound to an unsettled intent of the
    /// same principal.
    #[error("the key is already bound to an intent whose outcome is not settled")]
    KeyInFlight,
    /// The idempotency key is bound to a settled intent of the same request:
    /// the caller replays its outcome and makes no new effect.
    #[error("the key is already bound to this request, whose outcome is settled")]
    KeyBound,
    /// The idempotency key is bound to a different request of the same
    /// principal (`idempotency_key_reused`).
    #[error("the key is already bound to a different request")]
    KeyReused,
}

/// The typed refusal code for every call that needs the journal while the
/// journal cannot be written (closed vocabularies, `journal_unavailable`).
pub const JOURNAL_UNAVAILABLE: &str = "journal_unavailable";

impl JournalError {
    /// Whether this error means the journal cannot be written (#475): it is
    /// poisoned, refused at open, locked or failed on disk. Every call that
    /// would write through the journal answers the one code
    /// [`JOURNAL_UNAVAILABLE`] for these, and that refusal is not itself
    /// journaled ([`JournalError::NotJournaled`]). The other errors are
    /// faults in the caller's request (a bad field, an unknown step, a key
    /// already bound) and keep their own codes.
    #[must_use]
    pub fn is_unavailable(&self) -> bool {
        matches!(
            self,
            JournalError::StateDir
                | JournalError::Fence
                | JournalError::Tree(_)
                | JournalError::Damaged(_)
                | JournalError::HeadWentBackwards
                | JournalError::Forked
                | JournalError::MirrorStale
                | JournalError::MirrorDamaged
                | JournalError::Poisoned
                | JournalError::Io(_)
                | JournalError::Locked
        )
    }

    /// The typed refusal code for this error when it means the journal is
    /// unavailable, else `None`.
    #[must_use]
    pub fn refusal_code(&self) -> Option<&'static str> {
        self.is_unavailable().then_some(JOURNAL_UNAVAILABLE)
    }
}

/// Which row of the [`check_settlement`] table an outcome broke.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Inconsistency {
    /// `not_sent` with an outcome other than `not_applied`.
    #[error("not_sent needs the outcome not_applied")]
    NotSentOutcome,
    /// `not_sent`, but a step has a started marker, a drain or a proof.
    #[error("not_sent, but a step has a started marker, a drain or a proof")]
    NotSentButSent,
    /// `not_applied`, but a step has a drain or a proof that was not undone.
    #[error("not_applied, but a step has a drain or a proof that was not undone")]
    NotAppliedButEffect,
    /// `not_applied`, but putting a step back failed.
    #[error("not_applied, but putting a step back failed")]
    NotAppliedUndoFailed,
    /// `applied`, but a step has a contradicted proof.
    #[error("applied, but a step's proof was contradicted")]
    AppliedContradicted,
    /// `applied`, but a step was put back, or its write failed.
    #[error("applied, but a step was put back or its write failed")]
    AppliedStepNotLanded,
    /// `applied`, and a step has no proof and the settlement does not say how.
    #[error("applied, but a step has no proof and the settlement does not stand in for one")]
    AppliedWithoutProof,
    /// `settled_by_driver`, but a step has no drain.
    #[error("settled_by_driver, but a step has no recorded drain")]
    DriverNeedsDrain,
    /// `owner_assumed_not_sent` with an outcome other than `not_applied` or
    /// `unknown`.
    #[error("owner_assumed_not_sent needs the outcome not_applied or unknown")]
    OwnerNotSentOutcome,
    /// `owner_assumed_not_sent`, but a step has a proof that stands.
    #[error("owner_assumed_not_sent, but a step has a proof")]
    OwnerNotSentButProof,
    /// `owner_assumed_sent` with an outcome other than `unknown` or
    /// `partial`: an assumption is never a shown fact.
    #[error("owner_assumed_sent needs the outcome unknown or partial")]
    OwnerSentOutcome,
}

impl From<FieldError> for JournalError {
    fn from(e: FieldError) -> Self {
        JournalError::Field(e)
    }
}

// ---------------------------------------------------------------------------
// The journal
// ---------------------------------------------------------------------------

/// Proof that an intent is in the journal and synced. Only
/// [`Journal::record_intent`] makes one; every effect needs one, and the
/// outcome consumes it, so an effect cannot happen before its intent is
/// durable and an intent cannot get two outcomes.
#[derive(Debug, PartialEq, Eq)]
#[must_use = "an intent with no outcome is reported as unknown"]
pub struct IntentToken {
    seq: u64,
    steps: u32,
}

impl IntentToken {
    /// The intent's sequence number.
    #[must_use]
    pub fn seq(&self) -> u64 {
        self.seq
    }

    /// The intent's handle, `jr-<seq>`.
    #[must_use]
    pub fn handle(&self) -> String {
        format!("jr-{}", self.seq)
    }
}

/// An intent with no outcome, as found at open or later.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unsettled {
    /// The intent's sequence number.
    pub seq: u64,
    /// The intent.
    pub intent: Intent,
    /// Its effects so far, in order: (step, effect).
    pub effects: Vec<(u32, Effect)>,
}

/// What the driver's own records say about an unsettled intent (design 9.6).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DriverSettlement {
    /// No write was started for any step: nothing was sent.
    NotSent,
    /// Every step of the intent was started and recorded as drained.
    SettledByDriver,
    /// Some steps drained and the rest never started, with nothing pending:
    /// the intent is part sent. The caller settles it `partial`, or asks
    /// the owner.
    Partial,
    /// A write started and neither a drain nor a failure was recorded: only
    /// the owner can settle it, and the answer is an assumption.
    NeedsOwner,
}

/// What opening the journal found.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct OpenStats {
    /// Entries read.
    pub entries: u64,
    /// Bytes cut off a torn tail.
    pub torn_bytes: u64,
    /// Whether the mirror lagged by one entry (a crash between the journal's
    /// sync and the mirror's).
    pub mirror_lagged: bool,
}

/// The intent journal. Owned by the daemon's bench thread alone.
pub struct Journal {
    path: PathBuf,
    mirror: PathBuf,
    state_dir: PathBuf,
    file: File,
    entries: Vec<Entry>,
    /// The chain hash of each entry, in step with `entries`.
    hashes: Vec<[u8; 32]>,
    head: [u8; 32],
    open: BTreeMap<u64, OpenIntent>,
    keys: KeyIndex,
    settled: SettledIndex,
    poisoned: bool,
    stats: OpenStats,
    #[cfg(test)]
    fail_next: Option<FailAt>,
}

#[derive(Debug, Clone)]
struct OpenIntent {
    principal: Principal,
    key: IdemKey,
    steps: u32,
    /// The target of each step, in order.
    targets: Vec<Target>,
    /// Its effects so far, in order: (step, effect).
    effects: Vec<(u32, Effect)>,
}

/// What a principal's key is bound to (design 9.5).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyBinding {
    /// The intent's sequence number: the latest intent journaled with the key.
    pub intent: u64,
    /// The request's fingerprint (the intent's `plan_digest`).
    pub fingerprint: Digest32,
    /// The outcome's sequence number, once settled.
    pub outcome: Option<u64>,
    /// Whether the outcome released the key: `not_applied` with no effect.
    pub released: bool,
}

/// What a key means for a new request (design 9.5).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyStatus {
    /// Never bound by this principal, or released by a refusal before any
    /// effect: the request may be journaled.
    Free,
    /// Bound to this same request, settled: return the first receipt
    /// (`replayed: true`), with no new effect.
    Replay {
        /// The intent's sequence number.
        intent: u64,
        /// The outcome's sequence number.
        outcome: u64,
    },
    /// Bound to this same request, not yet settled (`in_progress`, or
    /// `unknown` after a restart).
    InFlight {
        /// The intent's sequence number.
        intent: u64,
    },
    /// Bound to a different request: refused, `idempotency_key_reused`.
    Reused {
        /// The intent's sequence number.
        intent: u64,
    },
}

type KeyIndex = HashMap<(Principal, IdemKey), KeyBinding>;

/// Per target, the sequence of the latest settled intent with a step on it.
type SettledIndex = HashMap<Target, u64>;

/// Brings the open-intent and key indexes up to date with `e`. False if the
/// entry does not fit what came before (damage at open; never at append,
/// whose callers check first).
fn index_entry(
    open: &mut BTreeMap<u64, OpenIntent>,
    keys: &mut KeyIndex,
    settled: &mut SettledIndex,
    e: &Entry,
) -> bool {
    match &e.body {
        Body::Intent(i) => {
            let id = (i.principal.clone(), i.key.clone());
            if keys.get(&id).is_some_and(|b| !b.released) {
                // A key is bound again only once released.
                return false;
            }
            keys.insert(
                id,
                KeyBinding {
                    intent: e.seq,
                    fingerprint: i.plan_digest,
                    outcome: None,
                    released: false,
                },
            );
            open.insert(
                e.seq,
                OpenIntent {
                    principal: i.principal.clone(),
                    key: i.key.clone(),
                    steps: i.steps.len() as u32,
                    targets: i.steps.iter().map(|s| s.target.clone()).collect(),
                    effects: Vec::new(),
                },
            );
            true
        }
        Body::Effect {
            intent,
            step,
            effect,
        } => match open.get_mut(intent) {
            Some(o) if *step < o.steps => {
                o.effects.push((*step, effect.clone()));
                true
            }
            _ => false,
        },
        Body::Outcome {
            intent, outcome, ..
        } => {
            let Some(o) = open.remove(intent) else {
                return false;
            };
            match keys.get_mut(&(o.principal, o.key)) {
                Some(b) if b.intent == *intent => {
                    for t in o.targets {
                        settled.insert(t, *intent);
                    }
                    b.outcome = Some(e.seq);
                    b.released = *outcome == Outcome::NotApplied && o.effects.is_empty();
                    true
                }
                _ => false,
            }
        }
        Body::Refusal { .. } => true,
    }
}

/// What the effects recorded for one step add up to.
#[derive(Debug, Clone, Copy, Default)]
struct StepFacts {
    /// A started marker was ever journaled.
    started: bool,
    /// A drain or any proof was ever journaled, undone or not.
    ever_sent: bool,
    /// A drain stands (none since the last undo or new start).
    drained: bool,
    /// A proof of any verdict stands.
    proof_any: bool,
    /// A proof that can carry `applied` stands (not `contradicted`, not
    /// `not_shown`).
    proof_ok: bool,
    /// A contradicted proof stands.
    contradicted: bool,
    /// The step's last write failed.
    write_failed: bool,
    /// The step was put back and nothing landed after.
    undone: bool,
    /// A put-back failed and was not followed by a successful one.
    undo_failed: bool,
}

fn step_facts(effects: &[(u32, Effect)], steps: usize) -> Vec<StepFacts> {
    let mut v = vec![StepFacts::default(); steps];
    for (step, effect) in effects {
        let Some(f) = v.get_mut(*step as usize) else {
            continue;
        };
        match effect {
            Effect::WriteStarted => {
                f.started = true;
                f.drained = false;
                f.write_failed = false;
                f.undone = false;
            }
            Effect::WriteDrained => {
                f.ever_sent = true;
                f.drained = true;
            }
            Effect::WriteFailed => {
                f.write_failed = true;
                f.drained = false;
            }
            Effect::Proof { verdict, .. } => {
                f.ever_sent = true;
                f.proof_any = true;
                match verdict {
                    Verdict::Contradicted => f.contradicted = true,
                    Verdict::NotShown => {}
                    Verdict::VerifiedIndependent
                    | Verdict::VerifiedSelfReported
                    | Verdict::SettledByDriver => f.proof_ok = true,
                }
            }
            Effect::Undone => {
                f.drained = false;
                f.proof_any = false;
                f.proof_ok = false;
                f.contradicted = false;
                f.undo_failed = false;
                f.undone = true;
            }
            Effect::UndoFailed => f.undo_failed = true,
        }
    }
    v
}

/// The consistency rule for [`Journal::settle`] and
/// [`Journal::record_outcome`] (#499), checked before anything is written.
/// "Stands" means not cancelled by a later `undone` of the same step. Rows
/// are checked in this order; the first that fails is the error.
///
/// | Settlement or outcome | Requires | Error |
/// |---|---|---|
/// | `not_sent` | outcome `not_applied` | `NotSentOutcome` |
/// | `not_sent` | no step has a started marker, a drain or a proof, ever (design 9.6: "not_sent if the write never started") | `NotSentButSent` |
/// | outcome `not_applied` | no step has a drain or proof that stands | `NotAppliedButEffect` |
/// | outcome `not_applied` | no step has a failed put-back (9.4: that is `partial`) | `NotAppliedUndoFailed` |
/// | outcome `applied` | no step has a contradicted proof that stands | `AppliedContradicted` |
/// | outcome `applied` | no step was put back, has a failed write or a failed put-back | `AppliedStepNotLanded` |
/// | outcome `applied` | every step has a proof (`verified_independent`, `verified_self_reported`, `settled_by_driver`), unless the settlement is `settled_by_driver` (the drain says how) or `read_at_restart` (the instruments were read) | `AppliedWithoutProof` |
/// | settlement `settled_by_driver` | every step has a drain that stands | `DriverNeedsDrain` |
/// | settlement `owner_assumed_not_sent` | outcome `not_applied` or `unknown` | `OwnerNotSentOutcome` |
/// | settlement `owner_assumed_not_sent` | no step has a proof that stands (a started marker is allowed: the owner answers exactly when a write started and its fate is unknown) | `OwnerNotSentButProof` |
/// | settlement `owner_assumed_sent` | outcome `unknown` or `partial`; never `not_applied`, and never `applied` (an assumption is never a shown fact: 9.6, and 9.4 says applied means every step landed and was shown) | `OwnerSentOutcome` |
///
/// Outcomes `partial` and `unknown` need nothing beyond these rows, and
/// `intermediate_state` is recorded as given.
///
/// # Errors
///
/// The [`Inconsistency`] of the first row that fails.
pub fn check_settlement(
    steps: usize,
    effects: &[(u32, Effect)],
    outcome: Outcome,
    settlement: Settlement,
) -> Result<(), Inconsistency> {
    let facts = step_facts(effects, steps);
    if settlement == Settlement::NotSent {
        if outcome != Outcome::NotApplied {
            return Err(Inconsistency::NotSentOutcome);
        }
        if facts.iter().any(|f| f.started || f.ever_sent) {
            return Err(Inconsistency::NotSentButSent);
        }
    }
    if settlement == Settlement::OwnerAssumedNotSent {
        if !matches!(outcome, Outcome::NotApplied | Outcome::Unknown) {
            return Err(Inconsistency::OwnerNotSentOutcome);
        }
        if facts.iter().any(|f| f.proof_any) {
            return Err(Inconsistency::OwnerNotSentButProof);
        }
    }
    if settlement == Settlement::OwnerAssumedSent
        && !matches!(outcome, Outcome::Unknown | Outcome::Partial)
    {
        return Err(Inconsistency::OwnerSentOutcome);
    }
    match outcome {
        Outcome::NotApplied => {
            if facts.iter().any(|f| f.drained || f.proof_any) {
                return Err(Inconsistency::NotAppliedButEffect);
            }
            if facts.iter().any(|f| f.undo_failed) {
                return Err(Inconsistency::NotAppliedUndoFailed);
            }
        }
        Outcome::Applied => {
            if facts.iter().any(|f| f.contradicted) {
                return Err(Inconsistency::AppliedContradicted);
            }
            if facts
                .iter()
                .any(|f| f.undone || f.write_failed || f.undo_failed)
            {
                return Err(Inconsistency::AppliedStepNotLanded);
            }
            let stands_in = matches!(
                settlement,
                Settlement::SettledByDriver | Settlement::ReadAtRestart
            );
            if !stands_in && facts.iter().any(|f| !f.proof_ok) {
                return Err(Inconsistency::AppliedWithoutProof);
            }
        }
        Outcome::Partial | Outcome::Unknown => {}
    }
    if settlement == Settlement::SettledByDriver && facts.iter().any(|f| !f.drained) {
        return Err(Inconsistency::DriverNeedsDrain);
    }
    Ok(())
}

/// Tests only: where the next append fails.
#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FailAt {
    /// Half the line is written, then the write fails.
    HalfLine,
    /// The line is written; its sync fails.
    Sync,
    /// The line is synced; the mirror write fails.
    Mirror,
}

impl std::fmt::Debug for Journal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Journal")
            .field("entries", &self.entries.len())
            .field("poisoned", &self.poisoned)
            .field("stats", &self.stats)
            .finish_non_exhaustive()
    }
}

fn chain(prev: &[u8; 32], json: &[u8]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(CHAIN_TAG);
    h.update(prev);
    h.update(json);
    h.finalize().into()
}

fn sync_dir(dir: &Path) -> Result<(), JournalError> {
    File::open(dir)
        .and_then(|f| f.sync_all())
        .map_err(|_| JournalError::Io("sync a directory"))
}

/// The file must be a regular file of `me` with no group or other bit.
fn check_file(f: &File, me: u32) -> Result<(), JournalError> {
    let m = f
        .metadata()
        .map_err(|_| JournalError::Io("look at a file"))?;
    if !m.is_file() || m.uid() != me || m.mode() & 0o077 != 0 {
        return Err(JournalError::Fence);
    }
    Ok(())
}

fn open_existing(path: &Path, me: u32, write: bool) -> Result<Option<File>, JournalError> {
    match OpenOptions::new()
        .read(true)
        .append(write)
        .custom_flags(nofollow())
        .open(path)
    {
        Ok(f) => {
            check_file(&f, me)?;
            Ok(Some(f))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err(JournalError::Fence),
    }
}

/// What [`parse`] found: the entries, each entry's hash and the length of
/// the good part.
type Parsed = (Vec<Entry>, Vec<[u8; 32]>, usize);

/// Parses the journal's bytes. A torn tail is left for the caller to cut.
fn parse(bytes: &[u8]) -> Result<Parsed, JournalError> {
    let mut entries = Vec::new();
    let mut hashes = Vec::new();
    let mut head = [0u8; 32];
    let mut pos = 0;
    let mut line_no = 0u64;
    while pos < bytes.len() {
        let rest = &bytes[pos..];
        let Some(nl) = rest.iter().position(|b| *b == b'\n') else {
            // No newline: a torn last write, or a zero-filled tail.
            break;
        };
        line_no += 1;
        let line = &rest[..nl];
        let bad = JournalError::Damaged(line_no);
        if line.len() < 66 || line.len() > MAX_LINE || line[64] != b' ' {
            // A zero-filled tail with a stray newline in it is still damage:
            // only a tail with no newline is a torn write.
            return Err(bad);
        }
        let hash_text = std::str::from_utf8(&line[..64]).map_err(|_| bad.clone())?;
        let hash = parse_hex32(hash_text).ok_or_else(|| bad.clone())?;
        let json = &line[65..];
        if chain(&head, json) != hash {
            return Err(bad);
        }
        let entry: Entry = serde_json::from_slice(json).map_err(|_| bad.clone())?;
        // Written by this module, the JSON is canonical; anything else is
        // damage even if it parses.
        let again = serde_json::to_vec(&entry).map_err(|_| bad.clone())?;
        if again != json || entry.seq != line_no {
            return Err(bad);
        }
        entries.push(entry);
        hashes.push(hash);
        head = hash;
        pos += nl + 1;
    }
    Ok((entries, hashes, pos))
}

/// A tail with no newline is a torn last write (a zero-filled tail has none
/// either). Anything else after the last good line is damage.
fn is_torn_tail(rest: &[u8]) -> bool {
    !rest.contains(&b'\n')
}

fn mirror_text(seq: u64, head: &[u8; 32]) -> String {
    format!("{MIRROR_MAGIC}\n{seq} {}\n", hex(head))
}

fn parse_mirror(text: &str) -> Option<(u64, [u8; 32])> {
    let mut lines = text.split('\n');
    if lines.next()? != MIRROR_MAGIC {
        return None;
    }
    let (seq, hash) = lines.next()?.split_once(' ')?;
    if !lines.next()?.is_empty() || lines.next().is_some() {
        return None;
    }
    if seq.is_empty() || seq.len() > 20 || !seq.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some((seq.parse().ok()?, parse_hex32(hash)?))
}

impl Journal {
    /// Opens (or creates) the journal under `state_dir`, with the head mirror
    /// at `state_dir/journal-head`.
    ///
    /// Takes an exclusive, non-blocking lock on the journal file first, so a
    /// second open of the same state directory fails with
    /// [`JournalError::Locked`]. Then checks the fence, reads and verifies
    /// every entry, cuts a torn tail, checks the head against the mirror, then
    /// brings the mirror up to the head. Unsettled intents are then listed by
    /// [`Journal::unsettled`].
    ///
    /// # Errors
    ///
    /// [`JournalError::Locked`] if another journal holds the file;
    /// otherwise [`JournalError`]. A damaged journal, a head that went backwards or
    /// forked, or a missing or stale mirror refuse the journal: the daemon
    /// then makes no change at all (9.6, "if the journal cannot be written,
    /// no write happens").
    pub fn open(state_dir: &Path, me: u32) -> Result<Journal, JournalError> {
        let m = fs::symlink_metadata(state_dir).map_err(|_| JournalError::StateDir)?;
        if !m.is_dir() || m.uid() != me || m.mode() & 0o077 != 0 {
            return Err(JournalError::StateDir);
        }
        let dir = state_dir.join(JOURNAL_DIR);
        match fs::symlink_metadata(&dir) {
            Ok(m) => {
                if !m.is_dir() || m.uid() != me || m.mode() & 0o077 != 0 {
                    return Err(JournalError::Fence);
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                fs::DirBuilder::new()
                    .mode(0o700)
                    .create(&dir)
                    .map_err(|_| JournalError::Io("create the journal directory"))?;
                sync_dir(state_dir)?;
            }
            Err(_) => return Err(JournalError::Fence),
        }
        check_state_tree(&dir, me).map_err(JournalError::Tree)?;

        let path = dir.join(JOURNAL_FILE);
        let mirror = state_dir.join(MIRROR_FILE);
        let mut file = match open_existing(&path, me, true)? {
            Some(f) => f,
            None => {
                let f = OpenOptions::new()
                    .read(true)
                    .append(true)
                    .create_new(true)
                    .mode(0o600)
                    .custom_flags(nofollow())
                    .open(&path)
                    .map_err(|_| JournalError::Io("create the journal file"))?;
                f.sync_all()
                    .map_err(|_| JournalError::Io("sync the journal file"))?;
                sync_dir(&dir)?;
                check_state_tree(&dir, me).map_err(JournalError::Tree)?;
                f
            }
        };
        // One writer: held until the journal is dropped. Taken before the
        // file is read or cut, so a refused open touches nothing.
        file.try_lock().map_err(|e| match e {
            std::fs::TryLockError::WouldBlock => JournalError::Locked,
            std::fs::TryLockError::Error(_) => JournalError::Io("lock the journal file"),
        })?;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)
            .map_err(|_| JournalError::Io("read the journal file"))?;
        let (entries, hashes, good) = parse(&bytes)?;
        let head = hashes.last().copied().unwrap_or([0u8; 32]);
        let mut stats = OpenStats {
            entries: entries.len() as u64,
            ..OpenStats::default()
        };
        if good < bytes.len() {
            if !is_torn_tail(&bytes[good..]) {
                return Err(JournalError::Damaged(stats.entries + 1));
            }
            stats.torn_bytes = (bytes.len() - good) as u64;
            file.set_len(good as u64)
                .map_err(|_| JournalError::Io("cut the journal's torn tail"))?;
            file.sync_all()
                .map_err(|_| JournalError::Io("sync the journal file"))?;
        }

        // The head against its mirror.
        let last = stats.entries;
        let mirrored = match open_existing(&mirror, me, false)? {
            Some(f) => {
                let mut text = String::new();
                f.take(256)
                    .read_to_string(&mut text)
                    .map_err(|_| JournalError::MirrorDamaged)?;
                Some(parse_mirror(&text).ok_or(JournalError::MirrorDamaged)?)
            }
            None => None,
        };
        match mirrored {
            // Opening writes the mirror before the first entry can be
            // appended, so entries with no mirror mean it was removed (#474).
            None if last > 0 => return Err(JournalError::MirrorStale),
            None => {}
            Some((seq, _)) if seq > last => return Err(JournalError::HeadWentBackwards),
            Some((seq, _)) if seq + 1 < last => return Err(JournalError::MirrorStale),
            Some((seq, hash)) => {
                let at = match seq.checked_sub(1) {
                    None => [0u8; 32],
                    Some(i) => usize::try_from(i)
                        .ok()
                        .and_then(|i| hashes.get(i).copied())
                        .ok_or(JournalError::Forked)?,
                };
                if at != hash {
                    return Err(JournalError::Forked);
                }
                stats.mirror_lagged = seq < last;
            }
        }

        let mut open = BTreeMap::new();
        let mut keys = KeyIndex::new();
        let mut settled = SettledIndex::new();
        for e in &entries {
            if !index_entry(&mut open, &mut keys, &mut settled, e) {
                return Err(JournalError::Damaged(e.seq));
            }
        }

        let mut j = Journal {
            path,
            mirror,
            state_dir: state_dir.to_owned(),
            file,
            entries,
            hashes,
            head,
            open,
            keys,
            settled,
            poisoned: false,
            stats,
            #[cfg(test)]
            fail_next: None,
        };
        if j.stats.mirror_lagged || mirrored.is_none() {
            j.write_mirror()?;
        }
        Ok(j)
    }

    /// What opening found.
    #[must_use]
    pub fn stats(&self) -> OpenStats {
        self.stats
    }

    /// Every entry, oldest first.
    #[must_use]
    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    /// The entry with handle `jr-<seq>`.
    #[must_use]
    pub fn get(&self, seq: u64) -> Option<&Entry> {
        let i = usize::try_from(seq.checked_sub(1)?).ok()?;
        self.entries.get(i)
    }

    /// The chain hash of the entry `jr-<seq>`: what the chain check computes
    /// over the domain tag, the previous hash and the entry's JSON, and what
    /// the line starts with on disk (the receipt's `journal.sha256`, design
    /// 9.4). Kept from open and extended by every append. `None` for a
    /// sequence that is not in the journal.
    #[must_use]
    pub fn entry_hash(&self, seq: u64) -> Option<[u8; 32]> {
        let i = usize::try_from(seq.checked_sub(1)?).ok()?;
        self.hashes.get(i).copied()
    }

    /// The sequence of the latest settled intent that had a step on `target`
    /// (design 22: "Digest plus the target's last settled journal
    /// sequence"). "Settled" is any outcome, `not_applied` included; "latest"
    /// is by the order the outcomes were written. `None` if no settled intent
    /// touched the target. An intent still open does not count. The index is
    /// rebuilt from the journal at open and updated only after an outcome
    /// line has landed.
    #[must_use]
    pub fn last_settled_for(&self, target: &Target) -> Option<u64> {
        self.settled.get(target).copied()
    }

    /// The head: the last sequence number (0 when empty) and its hash.
    #[must_use]
    pub fn head(&self) -> (u64, [u8; 32]) {
        (self.entries.len() as u64, self.head)
    }

    /// Whether an earlier write failed. A poisoned journal refuses every
    /// write until it is opened again.
    #[must_use]
    pub fn is_poisoned(&self) -> bool {
        self.poisoned
    }

    /// The path of the journal file.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    fn write_mirror(&mut self) -> Result<(), JournalError> {
        #[cfg(test)]
        if self.fail_next == Some(FailAt::Mirror) {
            self.fail_next = None;
            return Err(JournalError::Io("write the head mirror"));
        }
        let (seq, head) = self.head();
        let tmp = self.state_dir.join(format!("{MIRROR_FILE}.tmp"));
        let _ = fs::remove_file(&tmp);
        let mut f = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(nofollow())
            .open(&tmp)
            .map_err(|_| JournalError::Io("write the head mirror"))?;
        f.write_all(mirror_text(seq, &head).as_bytes())
            .and_then(|()| f.sync_all())
            .map_err(|_| JournalError::Io("write the head mirror"))?;
        fs::rename(&tmp, &self.mirror).map_err(|_| JournalError::Io("write the head mirror"))?;
        sync_dir(&self.state_dir)
    }

    /// Appends one entry: the line, its sync, then the mirror. Any failure
    /// poisons the journal.
    fn append(&mut self, body: Body, at: UtcNanos) -> Result<u64, JournalError> {
        if self.poisoned {
            return Err(JournalError::Poisoned);
        }
        let seq = self.entries.len() as u64 + 1;
        let entry = Entry { seq, at, body };
        let json = serde_json::to_vec(&entry).map_err(|_| JournalError::Io("encode an entry"))?;
        if json.len() + 66 > MAX_LINE {
            return Err(JournalError::TooLong);
        }
        let hash = chain(&self.head, &json);
        let mut line = Vec::with_capacity(json.len() + 66);
        line.extend_from_slice(hex(&hash).as_bytes());
        line.push(b' ');
        line.extend_from_slice(&json);
        line.push(b'\n');

        self.poisoned = true;
        #[cfg(test)]
        match self.fail_next {
            Some(FailAt::HalfLine) => {
                self.fail_next = None;
                let _ = self.file.write_all(&line[..line.len() / 2]);
                return Err(JournalError::Io("append to the journal"));
            }
            Some(FailAt::Sync) => {
                self.fail_next = None;
                let _ = self.file.write_all(&line);
                return Err(JournalError::Io("sync the journal"));
            }
            _ => {}
        }
        self.file
            .write_all(&line)
            .map_err(|_| JournalError::Io("append to the journal"))?;
        self.file
            .sync_data()
            .map_err(|_| JournalError::Io("sync the journal"))?;
        if !index_entry(&mut self.open, &mut self.keys, &mut self.settled, &entry) {
            // An append its caller did not check: the line is on disk and
            // will read as damage at the next open. Stay poisoned.
            return Err(JournalError::Io("index a journal entry"));
        }
        self.entries.push(entry);
        self.hashes.push(hash);
        self.head = hash;
        self.write_mirror()?;
        self.poisoned = false;
        Ok(seq)
    }

    /// Writes and syncs an intent. Only after this returns may the first
    /// effect happen.
    ///
    /// # Errors
    ///
    /// Only a free key ([`KeyStatus::Free`]) may be bound: the caller checks
    /// [`Journal::key_status`] first and replays or refuses, and this check
    /// stands behind it.
    ///
    /// # Errors
    ///
    /// [`JournalError::KeyReused`] if the principal's key is bound to a
    /// different request; [`JournalError::KeyInFlight`] if it is bound to
    /// this request and not settled; [`JournalError::KeyBound`] if it is
    /// bound to this request and settled; [`JournalError::Field`] for no
    /// steps or too many; any write failure (and then no effect may happen).
    pub fn record_intent(
        &mut self,
        intent: Intent,
        at: UtcNanos,
    ) -> Result<IntentToken, JournalError> {
        if intent.steps.is_empty() || intent.steps.len() > MAX_STEPS {
            return Err(FieldError::Steps.into());
        }
        match self.key_status(&intent.principal, &intent.key, &intent.plan_digest) {
            KeyStatus::Free => {}
            KeyStatus::Reused { .. } => return Err(JournalError::KeyReused),
            KeyStatus::InFlight { .. } => return Err(JournalError::KeyInFlight),
            KeyStatus::Replay { .. } => return Err(JournalError::KeyBound),
        }
        let steps = intent.steps.len() as u32;
        let seq = self.append(Body::Intent(intent), at)?;
        Ok(IntentToken { seq, steps })
    }

    /// Appends an effect of step `step`.
    ///
    /// # Errors
    ///
    /// [`JournalError::NoSuchStep`]; [`JournalError::NoStartMarker`] for any
    /// effect but [`Effect::WriteStarted`] on a step that has no marker yet
    /// (nothing is written); or any write failure. A failed `WriteStarted`
    /// means the effect must not start.
    pub fn record_effect(
        &mut self,
        token: &IntentToken,
        step: u32,
        effect: Effect,
        at: UtcNanos,
    ) -> Result<u64, JournalError> {
        // The token's own intent must still be open: a token kept past its
        // intent's settlement (or from an earlier open) would otherwise
        // append an effect that replay rejects as damage.
        match self.open.get(&token.seq) {
            None => return Err(JournalError::NoOpenIntent),
            Some(o) if step >= o.steps || o.steps != token.steps => {
                return Err(JournalError::NoSuchStep)
            }
            Some(o) => {
                if effect != Effect::WriteStarted
                    && !o
                        .effects
                        .iter()
                        .any(|(s, e)| *s == step && *e == Effect::WriteStarted)
                {
                    return Err(JournalError::NoStartMarker);
                }
            }
        }
        self.append(
            Body::Effect {
                intent: token.seq,
                step,
                effect,
            },
            at,
        )
    }

    /// Appends the outcome seen live, consuming the token. On a write
    /// failure the intent stays unsettled and is settled at the next open.
    /// An outcome that disagrees with the recorded effects is refused (see
    /// [`check_settlement`]); the token is spent, the intent stays open, and
    /// [`Journal::settle`] with the right outcome settles it.
    ///
    /// # Errors
    ///
    /// [`JournalError::Inconsistent`] (nothing is written, the journal is not
    /// poisoned), or any write failure.
    pub fn record_outcome(
        &mut self,
        token: IntentToken,
        outcome: Outcome,
        code: Option<Code>,
        at: UtcNanos,
    ) -> Result<u64, JournalError> {
        self.settle(token.seq, outcome, code, Settlement::Live, at)
    }

    /// Settles an intent that has no outcome (after a restart, or when the
    /// live outcome could not be written).
    ///
    /// # Errors
    ///
    /// [`JournalError::NoOpenIntent`] if `seq` is not an unsettled intent;
    /// [`JournalError::Inconsistent`] if the outcome and settlement disagree
    /// with the intent's recorded effects ([`check_settlement`]): nothing is
    /// written and the journal is not poisoned; any write failure.
    pub fn settle(
        &mut self,
        seq: u64,
        outcome: Outcome,
        code: Option<Code>,
        settlement: Settlement,
        at: UtcNanos,
    ) -> Result<u64, JournalError> {
        let Some(o) = self.open.get(&seq) else {
            return Err(JournalError::NoOpenIntent);
        };
        check_settlement(o.steps as usize, &o.effects, outcome, settlement)
            .map_err(JournalError::Inconsistent)?;
        self.append(
            Body::Outcome {
                intent: seq,
                outcome,
                code,
                settlement,
            },
            at,
        )
    }

    /// Journals a refusal before any effect.
    ///
    /// # Errors
    ///
    /// Any write failure.
    pub fn record_refusal(
        &mut self,
        principal: Principal,
        key: Option<IdemKey>,
        code: Code,
        latch: LatchState,
        at: UtcNanos,
    ) -> Result<u64, JournalError> {
        if code.as_str() == JOURNAL_UNAVAILABLE {
            return Err(JournalError::NotJournaled);
        }
        self.append(
            Body::Refusal {
                principal,
                key,
                code,
                latch,
            },
            at,
        )
    }

    /// Every intent with no outcome, oldest first, with its effects.
    #[must_use]
    pub fn unsettled(&self) -> Vec<Unsettled> {
        self.open
            .iter()
            .filter_map(|(seq, o)| match self.get(*seq) {
                Some(Entry {
                    body: Body::Intent(intent),
                    ..
                }) => Some(Unsettled {
                    seq: *seq,
                    intent: intent.clone(),
                    effects: o.effects.clone(),
                }),
                _ => None,
            })
            .collect()
    }

    /// What the driver's own write and drain records say about `u` (design
    /// 9.6), for steps whose effect nothing can read back. Judged per step,
    /// against `u.intent.steps.len()`: [`DriverSettlement::SettledByDriver`]
    /// only if every step of the intent drained.
    #[must_use]
    pub fn driver_settlement(u: &Unsettled) -> DriverSettlement {
        // Each step is judged by its last write record, in order, so a second
        // write after a drain is not hidden by the first drain.
        let mut last: BTreeMap<u32, Effect> = BTreeMap::new();
        for (step, effect) in &u.effects {
            if matches!(
                effect,
                Effect::WriteStarted | Effect::WriteDrained | Effect::WriteFailed
            ) {
                last.insert(*step, effect.clone());
            }
        }
        let total = u.intent.steps.len();
        let drained = last
            .values()
            .filter(|e| **e == Effect::WriteDrained)
            .count();
        if last.is_empty() {
            DriverSettlement::NotSent
        } else if drained < last.len() {
            // A started write with no drain, or a failed one.
            DriverSettlement::NeedsOwner
        } else if drained == total {
            DriverSettlement::SettledByDriver
        } else {
            DriverSettlement::Partial
        }
    }

    /// The latest binding of a principal's key, released or not, for
    /// `session_query {idempotency_key}` (design 9.5). Keys are per
    /// principal: another principal's use of the same text is not seen.
    #[must_use]
    pub fn key_binding(&self, principal: &Principal, key: &IdemKey) -> Option<KeyBinding> {
        self.keys.get(&(principal.clone(), key.clone())).copied()
    }

    /// What a principal's key means for a request with `fingerprint`
    /// (design 9.5). Checked first on every invoke call, before the plan id.
    #[must_use]
    pub fn key_status(
        &self,
        principal: &Principal,
        key: &IdemKey,
        fingerprint: &Digest32,
    ) -> KeyStatus {
        match self.key_binding(principal, key) {
            None => KeyStatus::Free,
            Some(b) if b.released => KeyStatus::Free,
            Some(b) if b.fingerprint != *fingerprint => KeyStatus::Reused { intent: b.intent },
            Some(KeyBinding {
                intent,
                outcome: None,
                ..
            }) => KeyStatus::InFlight { intent },
            Some(KeyBinding {
                intent,
                outcome: Some(outcome),
                ..
            }) => KeyStatus::Replay { intent, outcome },
        }
    }

    #[cfg(test)]
    pub(crate) fn fail_next(&mut self, at: FailAt) {
        self.fail_next = Some(at);
    }
}
