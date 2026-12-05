//! The write-result receipt of the act tools (T.R.I.A.G.E. design, section
//! 9.4, "Commit and the receipt"; guarantees in 9.3, keys in 9.5).
//!
//! Pure: this module builds the receipt's JSON and its first line from what a
//! commit found. It reads no clock, writes no journal and talks to no
//! instrument; the tool that wires it in (`invoke_safe`, issue #449) hands it
//! the facts.
//!
//! ## One way to say what happened
//!
//! A [`Situation`] is a row of the design's outcome table. The constructor
//! [`Receipt::new`] derives `outcome`, `repeat`, the error flag and the
//! optional custom code from it, so a caller never names a pairing that the
//! table does not have (`applied` with `read_first`, say). What the items
//! and the rest of the input must look like for a row is checked too, and a
//! combination the table does not allow is a [`ReceiptError`], not a
//! receipt.
//!
//! ## Two vocabularies for a step
//!
//! `mws.items[].outcome` uses the MWS words. The bench's own, finer word is
//! [`ItemOutcome`]: a step that was sent and settled by the driver is
//! `sent_unverified` in `saw`, and the MWS word stays `applied` (the bytes
//! left, as the operation declares); a step that landed and was put back is
//! `rolled_back` in `saw`, and `not_applied` with the code `rolled_back` in
//! `mws`. `saw.step_outcomes` is written only when the two differ.
//!
//! ## `accepted`
//!
//! The outcome table has a fifth word, `accepted` (waiting for the owner,
//! code `awaiting_approval`). The lead's reading: it belongs to the closed
//! set of [`Outcome`] words, because the table uses it one way everywhere.

use serde::Serialize;
use serde_json::{json, Map, Value};

/// The shape tag of a write result.
pub const SHAPE: &str = "write-result/0.1";

/// What the call did, in MWS words.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    /// Every step landed and was shown.
    Applied,
    /// Nothing is in effect (refused, declined, or landed and fully put back).
    NotApplied,
    /// Some of it is in effect.
    Partial,
    /// Whether it took effect is not known.
    Unknown,
    /// Waiting for the owner's approval.
    Accepted,
}

/// Whether sending the same call again is safe, and with what.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Repeat {
    /// No: it already happened.
    No,
    /// Yes: nothing happened, a retry is a fresh attempt.
    Yes,
    /// Retry with the same idempotency key.
    SameKey,
    /// Read the named state first.
    ReadFirst,
}

/// What an `applied` step rests on.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProofVerdict {
    /// A different instrument shows the effect.
    VerifiedIndependent,
    /// The commanded device reports its own new state.
    VerifiedSelfReported,
    /// Nothing can show the effect; the operating system confirms the bytes
    /// left.
    SettledByDriver,
}

/// The bench's own word for one step.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ItemOutcome {
    /// The step landed and was shown.
    Applied,
    /// The step did not take effect.
    NotApplied,
    /// An earlier step stopped the list before this one.
    NotAttempted,
    /// The step landed and was then put back.
    RolledBack,
    /// Sent; what the device did with it is not shown.
    SentUnverified,
    /// Sent, and no answer or a contradicting one.
    Unknown,
}

impl ItemOutcome {
    /// Landed in the sense the operation declares.
    fn landed(self) -> bool {
        matches!(self, Self::Applied | Self::SentUnverified)
    }

    /// The MWS word and the code that goes with it.
    fn mws(self) -> (&'static str, Option<Code>) {
        match self {
            Self::Applied | Self::SentUnverified => ("applied", None),
            Self::NotApplied => ("not_applied", None),
            Self::NotAttempted => ("not_attempted", None),
            Self::RolledBack => ("not_applied", Some(Code::RolledBack)),
            Self::Unknown => ("unknown", None),
        }
    }
}

/// What the bench promises about its own settings and records (9.3).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Guarantee {
    /// Every step lands, or the bench's configuration equals what it was.
    AllOrNothing,
    /// Steps run in order and stop at the first failure; nothing is undone.
    OrderedStop,
    /// Every step lands, or each landed step's inverse runs in reverse
    /// order. On paper only for the bench MVP.
    Compensated,
}

impl Guarantee {
    /// Whether a landed step may be put back under this guarantee.
    fn undoes(self) -> bool {
        !matches!(self, Self::OrderedStop)
    }
}

/// The four lanes (9.7).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Lane {
    /// `invoke_safe`.
    Safe,
    /// `invoke_signed`.
    Signed,
    /// `invoke_armed`.
    Armed,
    /// `invoke_hazard`.
    Hazard,
}

/// The tool that took the commit.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Operation {
    /// Safe lane.
    InvokeSafe,
    /// Signed lane.
    InvokeSigned,
    /// Armed lane.
    InvokeArmed,
    /// Hazard lane.
    InvokeHazard,
}

impl Operation {
    /// The lane this tool serves.
    #[must_use]
    pub fn lane(self) -> Lane {
        match self {
            Self::InvokeSafe => Lane::Safe,
            Self::InvokeSigned => Lane::Signed,
            Self::InvokeArmed => Lane::Armed,
            Self::InvokeHazard => Lane::Hazard,
        }
    }
}

/// The custom codes declared in the output schema (9.4), and the ones the
/// outcome table and 9.5 add.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Code {
    /// A step landed and was put back (item code).
    RolledBack,
    /// Waiting for the owner.
    AwaitingApproval,
    /// The owner declined.
    ApprovalDeclined,
    /// 120 s passed.
    ApprovalExpired,
    /// A plan must be made again after a clear.
    ReplanAfterClear,
    /// Committed through the wrong tool.
    WrongTool,
    /// A version came from a partial read.
    VersionFromPartialRead,
    /// An irreversible step is not last.
    IrreversibleNotLast,
    /// `if_version` is required for this kind.
    VersionRequired,
    /// Same key, different request.
    IdempotencyKeyReused,
    /// Steps are running.
    InProgress,
    /// Approved, but a restart or new taint voided it.
    NotPermitted,
}

impl Code {
    /// The code as the design writes it.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::RolledBack => "rolled_back",
            Self::AwaitingApproval => "awaiting_approval",
            Self::ApprovalDeclined => "approval_declined",
            Self::ApprovalExpired => "approval_expired",
            Self::ReplanAfterClear => "replan_after_clear",
            Self::WrongTool => "wrong_tool",
            Self::VersionFromPartialRead => "version_from_partial_read",
            Self::IrreversibleNotLast => "irreversible_not_last",
            Self::VersionRequired => "version_required",
            Self::IdempotencyKeyReused => "idempotency_key_reused",
            Self::InProgress => "in_progress",
            Self::NotPermitted => "not_permitted",
        }
    }
}

/// The state of the bench's fault latch as the receipt reports it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LatchState {
    /// No fault is latched.
    Clear,
    /// The latch is tripped (the example in 9.4 shows this word).
    Tripped,
    /// A put-back failed: a fault is latched until a person clears it.
    Faulted,
}

/// One row of the outcome table.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Situation {
    /// Every step landed and was shown.
    Applied,
    /// Refused before any effect. `conflict`: the refusal is a version
    /// conflict, so the read comes first. The key is released.
    Refused {
        /// A conflict (`read_first`) rather than any other refusal.
        conflict: bool,
        /// The typed code, when one names the refusal.
        code: Option<Code>,
    },
    /// Waiting for the owner; code `awaiting_approval`.
    AwaitingApproval,
    /// The owner declined; nothing was sent; the key is released.
    ApprovalDeclined,
    /// 120 s passed; nothing was sent; the key is released.
    ApprovalExpired,
    /// Approved, then a restart or new taint came; the approval is void.
    NotPermitted,
    /// Steps are running; code `in_progress`.
    InProgress,
    /// Sent, and no answer or a contradicting one.
    Unknown,
    /// Stopped mid-list, nothing undone (`ordered_stop`).
    Partial,
    /// Landed, then fully put back.
    RolledBack,
    /// The put-back failed; a fault is latched.
    PutBackFailed,
    /// Same key, same request, again: the first outcome, `replayed: true`.
    Replay {
        /// When the original call ran, as the caller writes it.
        original_at: String,
        /// The first call's situation (a settled one).
        original: Box<Situation>,
    },
}

impl Situation {
    fn outcome(&self) -> Outcome {
        match self {
            Self::Applied => Outcome::Applied,
            Self::Refused { .. }
            | Self::ApprovalDeclined
            | Self::ApprovalExpired
            | Self::NotPermitted
            | Self::RolledBack => Outcome::NotApplied,
            Self::AwaitingApproval => Outcome::Accepted,
            Self::InProgress | Self::Unknown => Outcome::Unknown,
            Self::Partial | Self::PutBackFailed => Outcome::Partial,
            Self::Replay { original, .. } => original.outcome(),
        }
    }

    fn repeat(&self) -> Repeat {
        match self {
            Self::Applied => Repeat::No,
            Self::Refused { conflict, .. } => {
                if *conflict {
                    Repeat::ReadFirst
                } else {
                    Repeat::Yes
                }
            }
            Self::ApprovalDeclined | Self::ApprovalExpired | Self::NotPermitted => Repeat::Yes,
            Self::AwaitingApproval | Self::InProgress => Repeat::SameKey,
            Self::Unknown | Self::Partial | Self::RolledBack | Self::PutBackFailed => {
                Repeat::ReadFirst
            }
            Self::Replay { original, .. } => original.repeat(),
        }
    }

    fn code(&self) -> Option<Code> {
        match self {
            Self::Refused { code, .. } => *code,
            Self::AwaitingApproval => Some(Code::AwaitingApproval),
            Self::ApprovalDeclined => Some(Code::ApprovalDeclined),
            Self::ApprovalExpired => Some(Code::ApprovalExpired),
            Self::NotPermitted => Some(Code::NotPermitted),
            Self::InProgress => Some(Code::InProgress),
            Self::Replay { original, .. } => original.code(),
            _ => None,
        }
    }

    /// Whether any step may have taken effect (the first line then cannot
    /// say nothing changed).
    fn may_have_effect(&self) -> bool {
        matches!(
            self,
            Self::Applied
                | Self::InProgress
                | Self::Unknown
                | Self::Partial
                | Self::RolledBack
                | Self::PutBackFailed
        ) || matches!(self, Self::Replay { original, .. } if original.may_have_effect())
    }
}

/// What the receipt is about.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ObjectRef {
    /// `plan`, or the kind of the one object on the direct path.
    pub kind: String,
    /// Its id (`pl-7`).
    pub id: String,
    /// Its scope (`bench/dmm1`).
    pub scope: String,
}

/// One step of the list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Item {
    /// Position in the list, from 0.
    pub index: usize,
    /// The step's kind (`meter.configure`).
    pub step: String,
    /// The object id it made or touched.
    pub id: Option<String>,
    /// The object's version afterwards.
    pub version: Option<String>,
    /// What happened to it.
    pub outcome: ItemOutcome,
}

/// One value that moved, by pointer.
#[derive(Clone, Debug, PartialEq)]
pub struct ValueChange {
    /// JSON pointer of the value.
    pub pointer: String,
    /// What it was.
    pub from: Value,
    /// What it is.
    pub to: Value,
}

/// What one step's `applied` rests on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Proof {
    /// The index of the step.
    pub step: usize,
    /// The kind of evidence.
    pub verdict: ProofVerdict,
    /// The instrument that showed it.
    pub source: String,
    /// How old the evidence was.
    pub age_ms: Option<u64>,
}

/// The journal entry that holds the intent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Journal {
    /// Entry id (`jr-205`).
    pub entry: String,
    /// Its hash.
    pub sha256: String,
}

/// Everything [`Receipt::new`] needs.
#[derive(Clone, Debug, PartialEq)]
pub struct ReceiptInput {
    /// The tool that took the commit.
    pub operation: Operation,
    /// Which row of the outcome table this is.
    pub situation: Situation,
    /// What the call was about.
    pub object: ObjectRef,
    /// Pointers of the bench's state that changed.
    pub changed: Vec<String>,
    /// Every step, in order.
    pub items: Vec<Item>,
    /// The guarantee the plan was committed under.
    pub guarantee: Guarantee,
    /// The lane (must be the operation's own).
    pub lane: Lane,
    /// Values that moved.
    pub values: Vec<ValueChange>,
    /// What each landed step rests on.
    pub proof: Vec<Proof>,
    /// The journal entry; required when any step may have run.
    pub journal: Option<Journal>,
    /// The latch as it stands now.
    pub latch: LatchState,
    /// Whether any step touched an instrument (not only the bench's own
    /// records).
    pub touched_instrument: bool,
}

/// A combination the outcome table does not allow.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum ReceiptError {
    /// What was wrong, in a sentence.
    #[error("invalid receipt: {0}")]
    Invalid(&'static str),
}

fn bad<T>(why: &'static str) -> Result<T, ReceiptError> {
    Err(ReceiptError::Invalid(why))
}

/// A checked write-result receipt.
#[derive(Clone, Debug, PartialEq)]
pub struct Receipt {
    input: ReceiptInput,
    applied_count: usize,
}

impl Receipt {
    /// Check `input` against the outcome table and build the receipt.
    ///
    /// # Errors
    /// [`ReceiptError`] when the items, guarantee, latch, journal, lane or
    /// proof do not fit the situation.
    pub fn new(input: ReceiptInput) -> Result<Self, ReceiptError> {
        if input.operation.lane() != input.lane {
            return bad("the lane is not the operation's lane");
        }
        if input.items.iter().enumerate().any(|(i, it)| it.index != i) {
            return bad("item indexes must run 0, 1, 2 in order");
        }
        if input.proof.iter().any(|p| p.step >= input.items.len()) {
            return bad("a proof names a step that is not in the list");
        }
        if let Situation::Replay { original, .. } = &input.situation {
            let settled = matches!(
                **original,
                Situation::Applied
                    | Situation::Unknown
                    | Situation::Partial
                    | Situation::RolledBack
                    | Situation::PutBackFailed
            );
            if !settled {
                return bad("only a settled outcome is replayed; a released key is a fresh call");
            }
        }
        let core = match &input.situation {
            Situation::Replay { original, .. } => &**original,
            other => other,
        };
        check_core(core, &input)?;
        if core.may_have_effect() && input.journal.is_none() {
            return bad("a call that may have run a step has a journal entry");
        }
        let applied_count = input.items.iter().filter(|i| i.outcome.landed()).count();
        Ok(Self {
            input,
            applied_count,
        })
    }

    /// The outcome word.
    #[must_use]
    pub fn outcome(&self) -> Outcome {
        self.input.situation.outcome()
    }

    /// The repeat word.
    #[must_use]
    pub fn repeat(&self) -> Repeat {
        self.input.situation.repeat()
    }

    /// `isError`: true exactly for a refusal before any effect.
    #[must_use]
    pub fn is_error(&self) -> bool {
        matches!(self.input.situation, Situation::Refused { .. })
    }

    /// The first line of the result text (9.3, 9.4).
    #[must_use]
    pub fn first_line(&self) -> String {
        let core = match &self.input.situation {
            Situation::Replay { original, .. } => &**original,
            other => other,
        };
        let n = self.applied_count;
        let plural = if n == 1 { "step" } else { "steps" };
        let mut line = match &self.input.situation {
            Situation::Replay { original_at, .. } => format!(
                "Same key, same request: the original call ran at {original_at}; no new effect. {}",
                base_sentence(core, n, plural)
            ),
            s => base_sentence(s, n, plural),
        };
        let sent = self
            .input
            .items
            .iter()
            .any(|i| i.outcome == ItemOutcome::SentUnverified)
            || self
                .input
                .proof
                .iter()
                .any(|p| p.verdict == ProofVerdict::SettledByDriver);
        if sent {
            line.push_str(" Sent; what the device did with it is not shown.");
        }
        if self.input.touched_instrument && self.input.items.len() > 1 && core.may_have_effect() {
            line.push_str(
                " The guarantee covers the bench's settings and records; \
                 the world may have changed.",
            );
        }
        line
    }

    /// The receipt as JSON: the `mws` and `saw` blocks.
    #[must_use]
    pub fn to_json(&self) -> Value {
        let i = &self.input;
        let items: Vec<Value> = i
            .items
            .iter()
            .map(|it| {
                let (word, code) = it.outcome.mws();
                let mut m = Map::new();
                m.insert("index".into(), json!(it.index));
                m.insert("step".into(), json!(it.step));
                if let Some(id) = &it.id {
                    m.insert("id".into(), json!(id));
                }
                if let Some(v) = &it.version {
                    m.insert("version".into(), json!(v));
                }
                m.insert("outcome".into(), json!(word));
                if let Some(c) = code {
                    m.insert("code".into(), json!(c));
                }
                Value::Object(m)
            })
            .collect();
        let mut mws = Map::new();
        mws.insert("shape".into(), json!(SHAPE));
        mws.insert("outcome".into(), json!(self.outcome()));
        mws.insert("repeat".into(), json!(self.repeat()));
        if let Some(c) = i.situation.code() {
            mws.insert("code".into(), json!(c));
        }
        if matches!(i.situation, Situation::Replay { .. }) {
            mws.insert("replayed".into(), json!(true));
        }
        mws.insert("operation".into(), json!(i.operation));
        mws.insert("applied_count".into(), json!(self.applied_count));
        mws.insert(
            "object".into(),
            json!({"type": i.object.kind, "id": i.object.id, "scope": i.object.scope}),
        );
        mws.insert("changed".into(), json!(i.changed));
        mws.insert("items".into(), Value::Array(items));

        let mut saw = Map::new();
        saw.insert("guarantee".into(), json!(i.guarantee));
        saw.insert("lane".into(), json!(i.lane));
        saw.insert(
            "values".into(),
            Value::Array(
                i.values
                    .iter()
                    .map(|v| json!({"pointer": v.pointer, "from": v.from, "to": v.to}))
                    .collect(),
            ),
        );
        saw.insert(
            "proof".into(),
            Value::Array(
                i.proof
                    .iter()
                    .map(|p| {
                        let mut m = Map::new();
                        m.insert("step".into(), json!(p.step));
                        m.insert("verdict".into(), json!(p.verdict));
                        m.insert("source".into(), json!(p.source));
                        if let Some(a) = p.age_ms {
                            m.insert("age_ms".into(), json!(a));
                        }
                        Value::Object(m)
                    })
                    .collect(),
            ),
        );
        if let Some(j) = &i.journal {
            saw.insert(
                "journal".into(),
                json!({"entry": j.entry, "sha256": j.sha256}),
            );
        }
        saw.insert("latch".into(), json!(i.latch));
        if i.items.iter().any(|it| {
            matches!(
                it.outcome,
                ItemOutcome::SentUnverified | ItemOutcome::RolledBack
            )
        }) {
            saw.insert(
                "step_outcomes".into(),
                Value::Array(
                    i.items
                        .iter()
                        .map(|it| json!({"index": it.index, "outcome": it.outcome}))
                        .collect(),
                ),
            );
        }
        json!({"mws": Value::Object(mws), "saw": Value::Object(saw)})
    }
}

fn base_sentence(s: &Situation, n: usize, plural: &str) -> String {
    match s {
        Situation::Applied => format!("Applied: {n} {plural} landed and were shown."),
        Situation::Refused { code, .. } => match code {
            Some(c) => format!(
                "Nothing was changed: the call was refused before any step ran ({}).",
                c.as_str()
            ),
            None => "Nothing was changed: the call was refused before any step ran.".to_owned(),
        },
        Situation::AwaitingApproval => "Nothing was changed yet: waiting for the owner; \
             retry with the same key to get the same approval id."
            .to_owned(),
        Situation::ApprovalDeclined => {
            "Nothing was changed: the owner declined; nothing was sent.".to_owned()
        }
        Situation::ApprovalExpired => {
            "Nothing was changed: 120 s passed without an answer; nothing was sent.".to_owned()
        }
        Situation::NotPermitted => "Nothing was changed: the approval is void (a restart or \
             a new taint came before it ran); nothing was sent."
            .to_owned(),
        Situation::InProgress => {
            "Steps are running; the outcome is not known yet. Retry with the same key.".to_owned()
        }
        Situation::Unknown => "Sent, with no answer or a contradicting one: the outcome is \
             unknown. Read first to see what happened."
            .to_owned(),
        Situation::Partial => format!(
            "Stopped partway: {n} {plural} landed, later steps were not attempted and nothing \
             was undone. Read first."
        ),
        Situation::RolledBack => "Landed, then fully put back: the bench's settings and records \
             equal those before; the world passed through the intermediate state. Read first."
            .to_owned(),
        Situation::PutBackFailed => "Putting things back failed: part of the change remains and \
             a fault is latched until a person clears it. Read first."
            .to_owned(),
        Situation::Replay { original, .. } => base_sentence(original, n, plural),
    }
}

fn check_core(core: &Situation, i: &ReceiptInput) -> Result<(), ReceiptError> {
    let any = |f: fn(ItemOutcome) -> bool| i.items.iter().any(|it| f(it.outcome));
    let all = |f: fn(ItemOutcome) -> bool| i.items.iter().all(|it| f(it.outcome));
    let none_landed =
        |o: ItemOutcome| matches!(o, ItemOutcome::NotApplied | ItemOutcome::NotAttempted);
    match core {
        Situation::Applied => {
            if i.items.is_empty() || !all(ItemOutcome::landed) {
                return bad("applied needs at least one step and every step landed");
            }
            if i.latch == LatchState::Faulted {
                return bad("applied cannot carry a latched fault");
            }
        }
        Situation::Refused { .. }
        | Situation::AwaitingApproval
        | Situation::ApprovalDeclined
        | Situation::ApprovalExpired
        | Situation::NotPermitted => {
            if !all(none_landed) {
                return bad("before any effect every step is not_applied or not_attempted");
            }
            if !i.changed.is_empty() || !i.values.is_empty() || !i.proof.is_empty() {
                return bad("before any effect nothing changed and nothing is proved");
            }
        }
        Situation::InProgress => {
            if any(|o| matches!(o, ItemOutcome::RolledBack)) {
                return bad("a running call has put nothing back");
            }
        }
        Situation::Unknown => {
            if !any(|o| o == ItemOutcome::Unknown) {
                return bad("unknown needs a step whose outcome is unknown");
            }
        }
        Situation::Partial => {
            if i.guarantee != Guarantee::OrderedStop {
                return bad("partial with nothing undone is the ordered_stop guarantee");
            }
            if !any(|o| o == ItemOutcome::NotAttempted) || !any(ItemOutcome::landed) {
                return bad("partial needs a landed step and a step not attempted");
            }
        }
        Situation::RolledBack => {
            if !i.guarantee.undoes() {
                return bad("ordered_stop undoes nothing, so nothing is rolled back");
            }
            if !any(|o| o == ItemOutcome::RolledBack) || any(ItemOutcome::landed) {
                return bad("rolled back needs a rolled_back step and no step still landed");
            }
            if any(|o| o == ItemOutcome::Unknown) {
                return bad("a fully put-back batch has no unknown step");
            }
        }
        Situation::PutBackFailed => {
            if !i.guarantee.undoes() {
                return bad("ordered_stop undoes nothing, so it has no put-back to fail");
            }
            if i.latch != LatchState::Faulted {
                return bad("a failed put-back latches a fault");
            }
            if !any(ItemOutcome::landed) && !any(|o| o == ItemOutcome::Unknown) {
                return bad("a failed put-back leaves a landed or unknown step");
            }
        }
        Situation::Replay { .. } => return bad("a replay does not nest"),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(index: usize, outcome: ItemOutcome) -> Item {
        Item {
            index,
            step: "meter.configure".into(),
            id: Some("dmm1".into()),
            version: None,
            outcome,
        }
    }

    fn input(situation: Situation, outcomes: &[ItemOutcome]) -> ReceiptInput {
        let effect = situation.may_have_effect();
        ReceiptInput {
            operation: Operation::InvokeSafe,
            situation,
            object: ObjectRef {
                kind: "plan".into(),
                id: "pl-7".into(),
                scope: "bench/dmm1".into(),
            },
            changed: Vec::new(),
            items: outcomes
                .iter()
                .enumerate()
                .map(|(i, o)| item(i, *o))
                .collect(),
            guarantee: Guarantee::AllOrNothing,
            lane: Lane::Safe,
            values: Vec::new(),
            proof: Vec::new(),
            journal: effect.then(|| Journal {
                entry: "jr-205".into(),
                sha256: "5d1c".into(),
            }),
            latch: LatchState::Clear,
            touched_instrument: false,
        }
    }

    fn build(i: ReceiptInput) -> Receipt {
        Receipt::new(i).expect("valid receipt")
    }

    fn words(r: &Receipt) -> (Outcome, Repeat, bool) {
        (r.outcome(), r.repeat(), r.is_error())
    }

    use ItemOutcome as O;

    #[test]
    fn applied_row() {
        let r = build(input(
            Situation::Applied,
            &[O::Applied, O::Applied, O::Applied],
        ));
        assert_eq!(words(&r), (Outcome::Applied, Repeat::No, false));
        let j = r.to_json();
        assert_eq!(j["mws"]["shape"], "write-result/0.1");
        assert_eq!(j["mws"]["outcome"], "applied");
        assert_eq!(j["mws"]["repeat"], "no");
        assert_eq!(j["mws"]["applied_count"], 3);
        assert_eq!(j["mws"]["operation"], "invoke_safe");
        assert_eq!(j["mws"]["object"]["type"], "plan");
        assert!(j["mws"].get("replayed").is_none());
        assert!(j["mws"].get("code").is_none());
        assert_eq!(j["saw"]["guarantee"], "all_or_nothing");
        assert_eq!(j["saw"]["lane"], "safe");
        assert_eq!(j["saw"]["journal"]["entry"], "jr-205");
        assert_eq!(j["saw"]["latch"], "clear");
        assert!(j["saw"].get("step_outcomes").is_none());
    }

    #[test]
    fn applied_needs_every_step_landed_and_a_journal() {
        assert!(Receipt::new(input(Situation::Applied, &[])).is_err());
        assert!(Receipt::new(input(Situation::Applied, &[O::Applied, O::NotAttempted])).is_err());
        let mut i = input(Situation::Applied, &[O::Applied]);
        i.journal = None;
        assert!(Receipt::new(i).is_err());
    }

    #[test]
    fn refused_row_conflict_reads_first_else_yes() {
        let conflict = Situation::Refused {
            conflict: true,
            code: None,
        };
        let r = build(input(conflict, &[O::NotApplied]));
        assert_eq!(words(&r), (Outcome::NotApplied, Repeat::ReadFirst, true));
        let other = Situation::Refused {
            conflict: false,
            code: Some(Code::WrongTool),
        };
        let r = build(input(other, &[O::NotApplied]));
        assert_eq!(words(&r), (Outcome::NotApplied, Repeat::Yes, true));
        assert_eq!(r.to_json()["mws"]["code"], "wrong_tool");
    }

    #[test]
    fn refused_cannot_claim_a_landed_step() {
        let s = Situation::Refused {
            conflict: false,
            code: None,
        };
        assert!(Receipt::new(input(s, &[O::Applied])).is_err());
    }

    #[test]
    fn awaiting_approval_row() {
        let r = build(input(Situation::AwaitingApproval, &[O::NotAttempted]));
        assert_eq!(words(&r), (Outcome::Accepted, Repeat::SameKey, false));
        assert_eq!(r.to_json()["mws"]["code"], "awaiting_approval");
    }

    #[test]
    fn declined_expired_and_void_approval_rows() {
        for (s, code) in [
            (Situation::ApprovalDeclined, "approval_declined"),
            (Situation::ApprovalExpired, "approval_expired"),
            (Situation::NotPermitted, "not_permitted"),
        ] {
            let r = build(input(s, &[O::NotAttempted]));
            assert_eq!(words(&r), (Outcome::NotApplied, Repeat::Yes, false));
            assert_eq!(r.to_json()["mws"]["code"], code);
        }
    }

    #[test]
    fn in_progress_row() {
        let r = build(input(Situation::InProgress, &[O::Applied, O::NotAttempted]));
        assert_eq!(words(&r), (Outcome::Unknown, Repeat::SameKey, false));
        assert_eq!(r.to_json()["mws"]["code"], "in_progress");
    }

    #[test]
    fn unknown_row() {
        let r = build(input(Situation::Unknown, &[O::Unknown]));
        assert_eq!(words(&r), (Outcome::Unknown, Repeat::ReadFirst, false));
        assert!(Receipt::new(input(Situation::Unknown, &[O::Applied])).is_err());
    }

    #[test]
    fn partial_row_is_ordered_stop() {
        let mut i = input(Situation::Partial, &[O::Applied, O::NotAttempted]);
        i.guarantee = Guarantee::OrderedStop;
        let r = build(i);
        assert_eq!(words(&r), (Outcome::Partial, Repeat::ReadFirst, false));
        assert_eq!(r.to_json()["mws"]["items"][1]["outcome"], "not_attempted");
        let i = input(Situation::Partial, &[O::Applied, O::NotAttempted]);
        assert!(Receipt::new(i).is_err());
    }

    #[test]
    fn rolled_back_row() {
        let r = build(input(
            Situation::RolledBack,
            &[O::RolledBack, O::NotApplied],
        ));
        assert_eq!(words(&r), (Outcome::NotApplied, Repeat::ReadFirst, false));
        let j = r.to_json();
        assert_eq!(j["mws"]["items"][0]["outcome"], "not_applied");
        assert_eq!(j["mws"]["items"][0]["code"], "rolled_back");
        assert_eq!(j["saw"]["step_outcomes"][0]["outcome"], "rolled_back");
        assert_eq!(j["mws"]["applied_count"], 0);
        let mut i = input(Situation::RolledBack, &[O::RolledBack]);
        i.guarantee = Guarantee::OrderedStop;
        assert!(Receipt::new(i).is_err());
    }

    #[test]
    fn put_back_failed_row_latches() {
        let mut i = input(Situation::PutBackFailed, &[O::Applied, O::Unknown]);
        assert!(Receipt::new(i.clone()).is_err());
        i.latch = LatchState::Faulted;
        let r = build(i);
        assert_eq!(words(&r), (Outcome::Partial, Repeat::ReadFirst, false));
        assert_eq!(r.to_json()["saw"]["latch"], "faulted");
        assert!(r.first_line().contains("fault is latched"));
    }

    #[test]
    fn replay_keeps_the_first_outcome() {
        let s = Situation::Replay {
            original_at: "2026-12-03T10:00:00Z".into(),
            original: Box::new(Situation::Applied),
        };
        let r = build(input(s, &[O::Applied]));
        assert_eq!(words(&r), (Outcome::Applied, Repeat::No, false));
        assert_eq!(r.to_json()["mws"]["replayed"], true);
    }

    #[test]
    fn replay_of_a_released_or_unsettled_call_is_refused() {
        for original in [
            Situation::AwaitingApproval,
            Situation::InProgress,
            Situation::ApprovalDeclined,
            Situation::Refused {
                conflict: false,
                code: None,
            },
        ] {
            let s = Situation::Replay {
                original_at: "t".into(),
                original: Box::new(original),
            };
            assert!(Receipt::new(input(s, &[O::NotApplied])).is_err());
        }
        let nested = Situation::Replay {
            original_at: "t".into(),
            original: Box::new(Situation::Replay {
                original_at: "t".into(),
                original: Box::new(Situation::Applied),
            }),
        };
        assert!(Receipt::new(input(nested, &[O::Applied])).is_err());
    }

    #[test]
    fn lane_must_match_operation() {
        let mut i = input(Situation::Applied, &[O::Applied]);
        i.lane = Lane::Armed;
        assert!(Receipt::new(i).is_err());
        let mut i = input(Situation::Applied, &[O::Applied]);
        i.operation = Operation::InvokeArmed;
        i.lane = Lane::Armed;
        assert!(Receipt::new(i).is_ok());
    }

    #[test]
    fn first_line_says_nothing_was_changed_for_refusals() {
        let s = Situation::Refused {
            conflict: true,
            code: Some(Code::VersionRequired),
        };
        let line = build(input(s, &[O::NotApplied])).first_line();
        assert!(line.starts_with("Nothing was changed"), "{line}");
        for s in [
            Situation::ApprovalDeclined,
            Situation::ApprovalExpired,
            Situation::NotPermitted,
        ] {
            let line = build(input(s, &[O::NotAttempted])).first_line();
            assert!(line.starts_with("Nothing was changed"), "{line}");
        }
    }

    #[test]
    fn first_line_of_a_replay_gives_the_time_and_no_new_effect() {
        let s = Situation::Replay {
            original_at: "2026-12-03T10:00:00Z".into(),
            original: Box::new(Situation::Applied),
        };
        let line = build(input(s, &[O::Applied])).first_line();
        assert!(line.contains("2026-12-03T10:00:00Z"), "{line}");
        assert!(line.contains("no new effect"), "{line}");
    }

    #[test]
    fn first_line_of_a_driver_settled_step_says_sent_not_shown() {
        let mut i = input(Situation::Applied, &[O::SentUnverified]);
        i.proof = vec![Proof {
            step: 0,
            verdict: ProofVerdict::SettledByDriver,
            source: "uart0".into(),
            age_ms: None,
        }];
        let r = build(i);
        assert!(
            r.first_line()
                .contains("sent; what the device did with it is not shown")
                || r.first_line()
                    .contains("Sent; what the device did with it is not shown")
        );
        let j = r.to_json();
        assert_eq!(j["mws"]["items"][0]["outcome"], "applied");
        assert_eq!(j["saw"]["step_outcomes"][0]["outcome"], "sent_unverified");
        assert_eq!(j["mws"]["applied_count"], 1);
        assert_eq!(j["saw"]["proof"][0]["verdict"], "settled_by_driver");
    }

    #[test]
    fn first_line_of_an_instrument_batch_limits_the_guarantee() {
        let mut i = input(Situation::Applied, &[O::Applied, O::Applied]);
        i.touched_instrument = true;
        let line = build(i).first_line();
        assert!(line.contains("settings and records"), "{line}");
        assert!(line.contains("the world may have changed"), "{line}");
        // A single step, a refusal and a records-only batch do not say it.
        let mut one = input(Situation::Applied, &[O::Applied]);
        one.touched_instrument = true;
        assert!(!build(one).first_line().contains("world may have changed"));
        let mut refused = input(
            Situation::Refused {
                conflict: false,
                code: None,
            },
            &[O::NotApplied, O::NotApplied],
        );
        refused.touched_instrument = true;
        assert!(!build(refused)
            .first_line()
            .contains("world may have changed"));
        let records = input(Situation::Applied, &[O::Applied, O::Applied]);
        assert!(!build(records)
            .first_line()
            .contains("world may have changed"));
    }

    #[test]
    fn the_design_example_round_trips() {
        let mut i = input(Situation::Applied, &[O::Applied, O::Applied, O::Applied]);
        i.changed = vec![
            "/dmm1/function".into(),
            "/holds/hd-4".into(),
            "/notes/nt-13".into(),
        ];
        i.values = vec![ValueChange {
            pointer: "/dmm1/function".into(),
            from: json!("volt_dc"),
            to: json!("volt_ac"),
        }];
        i.proof = vec![Proof {
            step: 1,
            verdict: ProofVerdict::VerifiedSelfReported,
            source: "dmm1".into(),
            age_ms: Some(40),
        }];
        i.latch = LatchState::Tripped;
        let j = build(i).to_json();
        assert_eq!(j["saw"]["values"][0]["to"], "volt_ac");
        assert_eq!(j["saw"]["proof"][0]["age_ms"], 40);
        assert_eq!(j["saw"]["latch"], "tripped");
        assert_eq!(j["mws"]["changed"][2], "/notes/nt-13");
    }

    #[test]
    fn code_words_match_their_serialized_form() {
        for c in [
            Code::RolledBack,
            Code::AwaitingApproval,
            Code::ApprovalDeclined,
            Code::ApprovalExpired,
            Code::ReplanAfterClear,
            Code::WrongTool,
            Code::VersionFromPartialRead,
            Code::IrreversibleNotLast,
            Code::VersionRequired,
            Code::IdempotencyKeyReused,
            Code::InProgress,
            Code::NotPermitted,
        ] {
            assert_eq!(json!(c), json!(c.as_str()));
        }
    }
}
