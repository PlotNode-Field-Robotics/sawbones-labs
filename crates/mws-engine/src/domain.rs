//! The domain plug-in (#538).
//!
//! The host implements [`Domain`] once. For each step kind it supplies the
//! validation, the current version of what the step touches, the effect, any
//! warnings, whether the step only tightens, and (optionally) its inverse.
//! The engine owns the order, the digest, idempotency, holds, the journal and
//! the receipts. [`HostHook`] runs host-side checks (S.A.W.'s taint latch)
//! before and after each step.
//!
//! ## The staged view
//!
//! Validation sees the batch as it builds: each step is checked against a
//! [`Staged`] view that already holds the effects of the earlier steps in the
//! same plan, so a child can name a parent created two steps before. After
//! every step passes, [`Domain::validate_batch`] sees the whole list once
//! (cycle checks and the like).

use crate::principal::Principal;
use crate::step::Step;
use crate::version::Version;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

/// One problem with a step or with the list, and where it is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Problem {
    /// The step's index, from 0, or `None` for the list as a whole.
    pub step: Option<usize>,
    /// A JSON pointer into the step, such as `/args/parent`; empty for the
    /// whole step.
    pub at: String,
    /// The typed refusal code from the closed vocabulary.
    pub code: String,
    /// What would fix it, host-written.
    pub fix: String,
}

/// What a staged target looks like after the earlier steps of the batch.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum StagedState {
    /// No earlier step touched it: read the domain's own store.
    Untouched,
    /// An earlier step created it (under a batch-local handle) or changed it;
    /// this is its state afterwards, as the domain described it.
    Present(Value),
    /// An earlier step removed or closed it.
    Gone,
}

/// The batch so far: the effects of the steps already validated.
pub trait Staged {
    /// The state of `target` (a real id or a batch-local handle) after the
    /// earlier steps.
    fn state(&self, target: &str) -> StagedState;
    /// Whether a batch-local handle was bound by an earlier step.
    fn has_handle(&self, handle: &str) -> bool;
}

/// A simple [`Staged`] the engine keeps while it walks a plan.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct StagedMap {
    states: BTreeMap<String, Option<Value>>,
}

impl StagedMap {
    /// Records what a step left `target` as (`None` for gone).
    pub fn record(&mut self, target: impl Into<String>, after: Option<Value>) {
        self.states.insert(target.into(), after);
    }
}

impl Staged for StagedMap {
    fn state(&self, target: &str) -> StagedState {
        match self.states.get(target) {
            None => StagedState::Untouched,
            Some(Some(v)) => StagedState::Present(v.clone()),
            Some(None) => StagedState::Gone,
        }
    }

    fn has_handle(&self, handle: &str) -> bool {
        crate::step::is_handle(handle) && self.states.contains_key(handle)
    }
}

/// The domain's verdict on one step at plan time.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum Check {
    /// It would apply.
    WouldApply {
        /// What it relies on: each target it reads and the version read. The
        /// engine binds these into the plan digest and checks them again at
        /// commit.
        reads: Vec<(String, Version)>,
        /// The target's state afterwards, for the staged view (`None` if it
        /// would be gone). Ignored when the step has no target or binding.
        after: Option<Value>,
        /// Host-written warnings shown with the plan.
        warnings: Vec<String>,
    },
    /// It would change nothing.
    NoOp,
    /// It would be refused.
    Refused(Vec<Problem>),
}

/// A step with its batch-local handles replaced by real ids.
#[derive(Debug, Clone, PartialEq)]
pub struct Resolved {
    /// The step's index in the plan.
    pub index: usize,
    /// The step, every handle replaced.
    pub step: Step,
}

/// What one applied step did (ordered mode).
#[derive(Debug, Clone, PartialEq)]
pub struct Applied {
    /// The target's real id, which is the new id for a step that created
    /// something; the engine binds it to the step's handle.
    pub target: Option<String>,
    /// The target's state before, kept in the journal and the receipt for
    /// undo.
    pub before: Option<Value>,
    /// The target's version afterwards.
    pub version: Option<Version>,
    /// A short, host-written description of the effect for the receipt.
    pub summary: String,
}

/// What one step will do, prepared but not applied (atomic mode). The
/// journal writes these records as the effect itself.
#[derive(Debug, Clone, PartialEq)]
pub struct Prepared {
    /// As in [`Applied`]; for a created item the domain chooses the id.
    pub target: Option<String>,
    /// The target's state before, after the earlier steps of the batch.
    pub before: Option<Value>,
    /// The version it will have once written, if the domain knows it now.
    /// `None` when the store mints it inside the append; the journal then
    /// returns it in [`crate::journal::AtomicResult`].
    pub version: Option<Version>,
    /// The domain's effect records, opaque to the engine.
    pub records: Vec<Value>,
    /// A short, host-written description for the receipt.
    pub summary: String,
}

/// The caller and the time, as the engine sees them.
#[derive(Debug, Clone, PartialEq)]
pub struct Ctx<'a> {
    /// Who is planning or committing.
    pub principal: &'a Principal,
    /// Milliseconds on the host's monotonic or ledger clock.
    pub now_ms: u64,
}

/// The vocabulary a domain serves, bound into every plan digest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Vocabulary {
    /// A name and version, such as `sawbones-ops/3` or `flynnos-tickets/1`.
    pub id: String,
    /// The step kinds, sorted.
    pub kinds: Vec<String>,
}

/// The host's side of the engine.
pub trait Domain {
    /// The vocabulary served.
    fn vocabulary(&self) -> Vocabulary;

    /// The current version of `target`, if it exists.
    fn current_version(&self, target: &str) -> Option<Version>;

    /// Checks one step against the batch so far. Handles in the step are
    /// still handles; `staged` knows which are bound.
    fn validate(&self, ctx: &Ctx<'_>, index: usize, step: &Step, staged: &dyn Staged) -> Check;

    /// Checks the whole list once every step passed. Default: nothing.
    fn validate_batch(&self, ctx: &Ctx<'_>, steps: &[Step], staged: &dyn Staged) -> Vec<Problem> {
        let _ = (ctx, steps, staged);
        Vec::new()
    }

    /// Whether the step only tightens (stop, off, cancel, restore). Such a
    /// step is never blocked by another principal's hold.
    fn only_tightens(&self, step: &Step) -> bool;

    /// Applies one step (ordered journal mode). Called after the intent is
    /// written and the step's reads and fence were checked again.
    fn apply(&mut self, ctx: &Ctx<'_>, step: &Resolved) -> Result<Applied, Problem>;

    /// Prepares one step's effect without applying it (atomic journal mode).
    /// `staged` holds the prepared effects of the earlier steps, so a batch
    /// that touches one item twice sees its own first write (and its
    /// `before` values are right for undo). Default: refused, for domains
    /// that only run in ordered mode.
    fn prepare(
        &self,
        ctx: &Ctx<'_>,
        step: &Resolved,
        staged: &dyn Staged,
    ) -> Result<Prepared, Problem> {
        let _ = (ctx, staged);
        Err(Problem {
            step: Some(step.index),
            at: String::new(),
            code: "not_supported".into(),
            fix: "this domain runs with an ordered journal only".into(),
        })
    }

    /// The step that would undo `step`, given the target's state before it.
    /// Default: none. The engine builds a reverse plan from these, which then
    /// goes through plan and commit like any other.
    fn inverse(&self, step: &Step, before: Option<&Value>) -> Option<Step> {
        let _ = (step, before);
        None
    }
}

/// Host-side checks around each step (S.A.W.'s taint latch). Both default to
/// doing nothing.
pub trait HostHook {
    /// Runs before a step is applied or prepared; an error refuses it.
    fn before_step(&mut self, ctx: &Ctx<'_>, step: &Resolved) -> Result<(), Problem> {
        let _ = (ctx, step);
        Ok(())
    }

    /// Runs after a step was applied or prepared.
    fn after_step(&mut self, ctx: &Ctx<'_>, step: &Resolved, summary: &str) {
        let _ = (ctx, step, summary);
    }
}

/// A hook that does nothing.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoHook;

impl HostHook for NoHook {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn staged_map_reports_earlier_effects() {
        let mut s = StagedMap::default();
        assert_eq!(s.state("$e1"), StagedState::Untouched);
        s.record("$e1", Some(serde_json::json!({"title": "Epic"})));
        s.record("T-9", None);
        assert!(s.has_handle("$e1"));
        assert!(!s.has_handle("T-9"));
        assert!(matches!(s.state("$e1"), StagedState::Present(_)));
        assert_eq!(s.state("T-9"), StagedState::Gone);
    }
}
