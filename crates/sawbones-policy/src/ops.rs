//! The operation kinds of a change, and what each declares (T.R.I.A.G.E.
//! design `docs/triage-ax-design.md`, section 9.1).
//!
//! A change is a list of operations: a kind from this compiled vocabulary, a
//! target and typed arguments. Every kind declares, in code, its class and
//! lane, how it is undone, how its effect is shown, its conflict policy,
//! what latch state it needs and whether it raises an owner approval. The
//! class of a bus effect comes from [`crate::classify`]; the kinds here act
//! on the bench's own records and holds, never on a device, so their class
//! is fixed in this table. Keeping the table in this crate keeps one place
//! that classifies (9.1, feasibility note): there is no second classifier in
//! the host.
//!
//! The first kinds are the safe lane's records and holds (phase B). The
//! other kinds 9.1 plans (`capture.start`, `meter.configure`,
//! `serial.exchange`, ...) are added here, each with its own declaration,
//! when the phase that builds them starts; an unknown kind is refused by the
//! planner with `not_in_vocabulary`.
//!
//! **PROVISIONAL**: the lane, undo and conflict values below are the lead's
//! reading of 9.1 to 9.3 for these four kinds, open to the owner's veto.

use crate::HazardClass;

/// The lane a step is committed through (design 9.7).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Lane {
    /// Class 0 to 1, and sends on a `free` port: `invoke_safe`.
    Safe,
    /// The owner's signature on the exact request: `invoke_signed`.
    Signed,
    /// The arm switch on and the latch clear: `invoke_armed`.
    Armed,
    /// A press at the bench, one action: `invoke_hazard`.
    Hazard,
}

impl Lane {
    /// The closed-vocabulary word.
    #[must_use]
    pub const fn word(self) -> &'static str {
        match self {
            Lane::Safe => "safe",
            Lane::Signed => "signed",
            Lane::Armed => "armed",
            Lane::Hazard => "hazard",
        }
    }

    /// The tool a plan whose highest step is in this lane is committed
    /// through.
    #[must_use]
    pub const fn tool(self) -> &'static str {
        match self {
            Lane::Safe => "invoke_safe",
            Lane::Signed => "invoke_signed",
            Lane::Armed => "invoke_armed",
            Lane::Hazard => "invoke_hazard",
        }
    }
}

/// How a step is taken back (design 9.1, 9.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum UndoKind {
    /// Adds a record; staged, so there is never one to take back.
    Additive,
    /// The bench's configuration can be put back exactly, shown by read-back.
    Restorable,
    /// An inverse can be run; the world passed through the change.
    Compensable,
    /// Cannot be taken back. Goes last, at most one per plan.
    Irreversible,
}

impl UndoKind {
    /// The closed-vocabulary word.
    #[must_use]
    pub const fn word(self) -> &'static str {
        match self {
            UndoKind::Additive => "additive",
            UndoKind::Restorable => "restorable",
            UndoKind::Compensable => "compensable",
            UndoKind::Irreversible => "irreversible",
        }
    }
}

/// How a step's effect is shown (design 9.1, 9.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ProofKind {
    /// A different instrument shows the effect.
    IndependentReadBack,
    /// The commanded device (or the daemon's own store) reports its new
    /// state.
    SelfReportedReadBack,
    /// Nothing can show it; the operating system confirms the bytes left.
    SettledByDriver,
}

impl ProofKind {
    /// The closed-vocabulary word.
    #[must_use]
    pub const fn word(self) -> &'static str {
        match self {
            ProofKind::IndependentReadBack => "independent",
            ProofKind::SelfReportedReadBack => "self_reported",
            ProofKind::SettledByDriver => "settled_by_driver",
        }
    }
}

/// What happens when the target changed since it was read (design 9.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ConflictPolicy {
    /// Refused unless the caller's version is the current one; the version
    /// is required on the direct path (9.4).
    RejectIfStale,
    /// Only the named fields change.
    MergeFields,
    /// Adds something new and never overwrites.
    Additive,
}

impl ConflictPolicy {
    /// The closed-vocabulary word.
    #[must_use]
    pub const fn word(self) -> &'static str {
        match self {
            ConflictPolicy::RejectIfStale => "reject_if_stale",
            ConflictPolicy::MergeFields => "merge_fields",
            ConflictPolicy::Additive => "additive",
        }
    }
}

/// The latch state a step needs (design 8, 9.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LatchNeed {
    /// Only while the principal's latch is clear.
    Clear,
    /// Under any latch state.
    Any,
}

/// An operation kind in the compiled vocabulary (design 9.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum OpKind {
    /// A note in the bench log, always agent-inferred.
    NoteAdd,
    /// A named time mark on stored readings.
    TimemarkAdd,
    /// A hold on an instrument's configuration.
    HoldAcquire,
    /// Releasing one of the principal's own holds.
    HoldRelease,
    /// Asking the person at the bench to place or remove a probe (design
    /// 9.8). It starts a job; it moves no energy.
    OperatorRequest,
}

/// What a kind declares (design 9.1, "Every operation kind declares, in
/// code").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct OpDeclaration {
    /// The kind.
    pub kind: OpKind,
    /// Its class. Context only raises it.
    pub class: HazardClass,
    /// Its lane, from the class.
    pub lane: Lane,
    /// How it is undone.
    pub undo: UndoKind,
    /// How its effect is shown.
    pub proof: ProofKind,
    /// Its conflict policy.
    pub conflict: ConflictPolicy,
    /// The latch state it needs.
    pub latch: LatchNeed,
    /// Whether it raises an owner approval (counts against the one
    /// outstanding request and the bench-wide rate limit).
    pub raises_approval: bool,
    /// Whether it is a record that an `all_or_nothing` batch stages after
    /// every other step (9.3, "Records are staged").
    pub staged_record: bool,
}

impl OpKind {
    /// Every kind, in a fixed order.
    pub const ALL: [OpKind; 5] = [
        OpKind::NoteAdd,
        OpKind::TimemarkAdd,
        OpKind::HoldAcquire,
        OpKind::HoldRelease,
        OpKind::OperatorRequest,
    ];

    /// The kind's name in the vocabulary.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            OpKind::NoteAdd => "note.add",
            OpKind::TimemarkAdd => "timemark.add",
            OpKind::HoldAcquire => "hold.acquire",
            OpKind::HoldRelease => "hold.release",
            OpKind::OperatorRequest => "operator.request",
        }
    }

    /// The kind named `name`, if it is in the vocabulary.
    #[must_use]
    pub fn parse(name: &str) -> Option<OpKind> {
        OpKind::ALL.into_iter().find(|k| k.name() == name)
    }

    /// What the kind declares.
    #[must_use]
    pub const fn declaration(self) -> OpDeclaration {
        // Records and holds act on the daemon's own state, never on a
        // device: class 0, the safe lane, shown by the daemon's own store.
        let base = OpDeclaration {
            kind: self,
            class: HazardClass::Class0,
            lane: Lane::Safe,
            undo: UndoKind::Additive,
            proof: ProofKind::SelfReportedReadBack,
            conflict: ConflictPolicy::Additive,
            latch: LatchNeed::Any,
            raises_approval: false,
            staged_record: false,
        };
        match self {
            OpKind::NoteAdd | OpKind::TimemarkAdd => OpDeclaration {
                staged_record: true,
                ..base
            },
            // A hold is put back by releasing it: the daemon's bench thread
            // runs a batch alone, so the bench afterwards equals the bench
            // before. A hold names a stable id (hd-N) that is never reused,
            // so a release has nothing to go stale; a hold that is gone is
            // refused.
            OpKind::HoldAcquire => OpDeclaration {
                undo: UndoKind::Restorable,
                ..base
            },
            // Taking a hold again makes a new id (hd-M), so the records
            // afterwards differ from those before: a release can only be
            // compensated, and a plan holding one gets `ordered_stop`.
            OpKind::HoldRelease => OpDeclaration {
                undo: UndoKind::Compensable,
                ..base
            },
            // A request is a job in the daemon's own state: class 0 (probe
            // placement changes no energy), and a request that a later step
            // of an `all_or_nothing` plan overtakes is cancelled, which
            // removes the job from the daemon's list of live requests.
            OpKind::OperatorRequest => OpDeclaration {
                undo: UndoKind::Restorable,
                ..base
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_kind_round_trips_its_name_and_declares_itself() {
        for k in OpKind::ALL {
            assert_eq!(OpKind::parse(k.name()), Some(k));
            assert_eq!(k.declaration().kind, k);
        }
        assert_eq!(OpKind::parse("rail.set"), None);
        assert_eq!(OpKind::parse("NOTE.ADD"), None);
    }

    #[test]
    fn the_first_kinds_are_safe_lane_class_0_and_raise_no_approval() {
        for k in OpKind::ALL {
            let d = k.declaration();
            assert_eq!(d.class, HazardClass::Class0, "{}", k.name());
            assert_eq!(d.lane, Lane::Safe);
            assert!(!d.raises_approval);
            assert_ne!(d.undo, UndoKind::Irreversible);
        }
        assert!(OpKind::NoteAdd.declaration().staged_record);
        assert!(!OpKind::HoldAcquire.declaration().staged_record);
    }

    #[test]
    fn a_lane_names_its_commit_tool() {
        assert_eq!(Lane::Safe.tool(), "invoke_safe");
        assert_eq!(Lane::Hazard.tool(), "invoke_hazard");
        assert!(Lane::Safe < Lane::Signed && Lane::Armed < Lane::Hazard);
    }
}
