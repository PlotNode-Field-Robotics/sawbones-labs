//! The journal behind a trait (#538).
//!
//! Two modes, declared by the implementation:
//!
//! - [`Mode::Ordered`]: the engine writes the intent, the domain applies the
//!   effect, the engine writes the outcome. A crash in between leaves an
//!   unsettled intent that the host settles after the restart. S.A.W.'s
//!   file journal (moving here later) runs in this mode.
//! - [`Mode::Atomic`]: the domain prepares the effects as records and the
//!   engine hands intent, effects and receipt to
//!   [`Journal::commit_atomic`] in one call, which lands all of it or none
//!   of it. The version and fence checks run **inside** that call, so no
//!   other writer can slip between the check and the append. For a store
//!   whose writes are the journal (FlynnOS's ledger).
//!
//! Either way the journal is hash-chained and has one writer, and the
//! idempotency index can be rebuilt from [`Journal::records`].

use crate::hold::Fence;
use crate::principal::Principal;
use crate::version::Version;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// How the journal relates to the effects.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Mode {
    /// Intent before effect, outcome after.
    Ordered,
    /// Intent, effects and outcome in one append.
    Atomic,
}

/// A journal sequence number, from 1.
pub type Seq = u64;

/// What the engine is about to do, written before any effect.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Intent {
    /// Who asked, with the session recorded.
    pub principal: Principal,
    /// The idempotency key, scoped to the agent.
    pub idempotency_key: String,
    /// The digest of the request (the plan digest), hex.
    pub request_digest: String,
    /// The plan id, if the commit came from a plan.
    pub plan_id: Option<String>,
    /// The steps, resolved as far as they can be before running.
    pub steps: Vec<Value>,
    /// Milliseconds on the host's clock.
    pub at_ms: u64,
}

/// How an intent ended.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Outcome {
    /// The intent's sequence number. `None` in an atomic batch, where intent
    /// and outcome are one append.
    pub intent: Option<Seq>,
    /// The receipt as returned to the caller (write-result/0.1), so a replay
    /// returns it unchanged.
    pub receipt: Value,
    /// Each step's state before, for undo; `None` where there was none.
    pub before: Vec<Option<Value>>,
}

/// The fence check for one target the batch writes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FenceExpect {
    /// The target.
    pub target: String,
    /// The fence the caller presented for it, if any.
    pub presented: Option<Fence>,
}

/// What [`Journal::commit_atomic`] must check before it appends anything.
///
/// The hold check needs the hold state in the same atomic store as the
/// writes (FlynnOS keeps its leases in the ledger). At the moment of the
/// append the journal refuses with [`JournalError::Fenced`] if, for any
/// target in `fences`: a live hold (not expired at `now_ms`) belongs to
/// another principal (agent and session); or a fence was presented and it
/// is not the current live hold's (the caller's lease lapsed, whether or not
/// someone else took the target since).
#[derive(Debug, Clone, PartialEq)]
pub struct Expect {
    /// Who is committing.
    pub principal: Principal,
    /// The host clock the hold expiries are compared with.
    pub now_ms: u64,
    /// Each target and the version the plan read.
    pub versions: Vec<(String, Version)>,
    /// Every target the batch writes, with the fence presented for it.
    pub fences: Vec<FenceExpect>,
}

/// One atomic commit.
#[derive(Debug, Clone, PartialEq)]
pub struct AtomicBatch {
    /// The intent.
    pub intent: Intent,
    /// The domain's effect records, step by step.
    pub effects: Vec<Vec<Value>>,
    /// The outcome. Its receipt lacks any version the store mints in the
    /// append; the journal records those versions in the same batch and
    /// returns them, and the engine adds them to the receipt it returns
    /// (and to a replayed one).
    pub outcome: Outcome,
    /// What must still hold at the moment of the append.
    pub expect: Expect,
}

/// What an atomic commit returns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AtomicResult {
    /// The batch's sequence number.
    pub seq: Seq,
    /// The versions the store minted in the append, by target.
    pub versions: Vec<(String, Version)>,
}

/// A record read back from the journal.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum Record {
    /// An intent.
    Intent(Seq, Intent),
    /// An outcome.
    Outcome(Seq, Outcome),
    /// An atomic batch: intent and outcome together, with the versions the
    /// store minted.
    Atomic(Seq, Intent, Outcome, Vec<(String, Version)>),
}

/// Why a journal call failed.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum JournalError {
    /// The journal cannot be read or written; nothing was written. Reported
    /// to the caller as `journal_unavailable`.
    Unavailable(String),
    /// A checked version changed: refused as `conflict`, with who changed it
    /// if the store knows.
    Conflict {
        /// The target.
        target: String,
        /// Its version now.
        current: Option<Version>,
        /// Who changed it, if known.
        changed_by: Option<String>,
    },
    /// A presented fence is stale: refused as `locked`.
    Fenced {
        /// The target.
        target: String,
        /// Who holds it now, if anyone.
        held_by: Option<String>,
    },
    /// The call does not fit this journal's mode.
    WrongMode,
}

/// A hash-chained, single-writer journal.
pub trait Journal {
    /// The mode this journal runs in.
    fn mode(&self) -> Mode;

    /// Ordered mode: appends an intent before any effect.
    fn append_intent(&mut self, intent: &Intent) -> Result<Seq, JournalError>;

    /// Ordered mode: appends the outcome of an earlier intent.
    fn append_outcome(&mut self, outcome: &Outcome) -> Result<Seq, JournalError>;

    /// Atomic mode: checks `batch.expect` and appends intent, effects and
    /// outcome as one unit, or nothing. Default: [`JournalError::WrongMode`].
    fn commit_atomic(&mut self, batch: &AtomicBatch) -> Result<AtomicResult, JournalError> {
        let _ = batch;
        Err(JournalError::WrongMode)
    }

    /// Intents with no outcome yet (ordered mode; always empty in atomic
    /// mode).
    fn unsettled(&self) -> Result<Vec<(Seq, Intent)>, JournalError>;

    /// Up to `limit` records from `from` on, in order, to rebuild the
    /// idempotency index after a restart. The caller pages by asking again
    /// from the last sequence plus one; an empty result is the end.
    fn records(&self, from: Seq, limit: usize) -> Result<Vec<Record>, JournalError>;
}
