//! `plan`: the answer across the whole list, before anything moves (design
//! `docs/triage-ax-design.md`, sections 9.2 and 9.3).
//!
//! [`Planner::plan`] runs the real validation path for a list of operations
//! (kind, target, arguments, versions, latch, dependencies, limits, the
//! guarantee) with the effect stage removed. It changes nothing: it reads
//! the bench through a [`BenchView`] and, when every step would apply or be
//! a no-op, keeps a [`PlanRecord`] under a short id, `pl-N`.
//!
//! - A list in which any step would be refused gets **no plan id**; each
//!   step says what it would do, and a refused one carries its typed code
//!   and what would fix it.
//! - `guarantee` is a floor. The bench MVP builds `all_or_nothing` and
//!   `ordered_stop`; `compensated` is on paper only (owner decision 2), so a
//!   floor of `compensated` is always refused (`guarantee_unavailable`, 9.3),
//!   even when the list would get `all_or_nothing`, and so is any other floor
//!   the bench cannot meet; the refusal names the strongest it can. A
//!   stronger guarantee meets a weaker floor.
//! - In an `all_or_nothing` batch, records (notes, time marks) are staged
//!   after every other step, so there is never a record to take back.
//! - An irreversible step goes last, at most one per plan
//!   (`irreversible_not_last`).
//! - A target with an intent of unknown outcome in the journal is refused
//!   until that outcome is settled (`outcome_unknown`).
//! - A plan is single use, bound to its principal, valid 600 s on the
//!   daemon's monotonic clock and void at restart (it lives in memory only).
//!   Its digest covers the resolved steps in order, their arguments and
//!   versions, the guarantee, the lane, each relied-on version and hold fact,
//!   the principal's latch state when it was made and the vocabulary
//!   version. It binds the versions of the objects it touches, not the
//!   journal's head.
//! - `next_call` is the exact commit, with a key the bench suggests from the
//!   plan digest and the targets' last settled journal sequence.
//!
//! The commit (`invoke_safe`, #449) takes the record with [`Planner::take`],
//! checks every relied-on version again, and journals the intent with the
//! record's digest as its fingerprint (9.5).
//!
//! The `plan` tool serves this ([`crate::plan_tool`]) and `invoke_safe`
//! ([`crate::invoke`], #449) commits what it plans, over the bench's own
//! planner, journal and holds.

use std::collections::BTreeMap;

use sawbones_policy::ops::{ConflictPolicy, Lane, LatchNeed, OpKind, UndoKind};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use crate::journal::{Digest32, Guarantee, Principal, Target};
use crate::shape::hex;

#[cfg(test)]
mod tests;

/// How long a plan stays valid, in milliseconds of the monotonic clock.
pub const PLAN_TTL_MS: u64 = 600_000;
/// The most steps one plan may hold (the journal's own limit).
pub const MAX_STEPS: usize = crate::journal::MAX_STEPS;
/// The most live plans one principal may hold.
pub const MAX_PLANS_PER_PRINCIPAL: usize = 32;
/// The most live plans the daemon holds across every principal (#489). A
/// plan is a few kilobytes at most; this bounds the table whoever fills it.
pub const MAX_LIVE_PLANS: usize = 256;
/// The most plans that expired (not committed) are remembered by id, so a
/// late commit says `plan_expired` and not `no_such_plan` (#489). The oldest
/// are forgotten first.
pub const MAX_LAPSED_IDS: usize = 1024;
/// The longest note, in bytes.
pub const MAX_NOTE_BYTES: usize = 500;
/// The most plans one run of the daemon makes. Ids of a run start above
/// every id an earlier run could have made (see [`Planner::new`]).
pub const MAX_PLANS_PER_RUN: u64 = 999_999;
/// The vocabulary version every digest carries; a change to the kinds, their
/// arguments or their declarations bumps it.
pub const VOCAB_VERSION: &str = "saw-ops/1";
/// The domain tag hashed in front of a plan's canonical form.
const DIGEST_TAG: &str = "saw-plan/1";

/// How many random starts there are: about 40 bits. The largest start plus
/// [`MAX_PLANS_PER_RUN`] stays below 10^18, so every id is at most the 18
/// digits `plan_number` and the schemas' `pl-` pattern accept (#489).
pub const RANDOM_START_SLOTS: u64 = 999_999_999_999;

/// The id a run's planner starts after (see [`Planner::new`]): the boot
/// count times `MAX_PLANS_PER_RUN + 1` when the boot counter is kept on disk
/// and not negative, else a random slot (from [`crate::epoch::random_u64`],
/// passed in, reduced below [`RANDOM_START_SLOTS`]) times the same. Stdio and
/// simulated modes keep no boot counter and use [`random_start`], so their
/// ids never restart at `pl-1` either.
#[must_use]
pub fn first_after(epoch: i64, persisted: bool, random: u64) -> u64 {
    let span = MAX_PLANS_PER_RUN + 1;
    let random_start = random % RANDOM_START_SLOTS * span;
    if persisted && epoch >= 0 {
        u64::try_from(epoch)
            .ok()
            .and_then(|c| c.checked_mul(span))
            .unwrap_or(random_start)
    } else {
        random_start
    }
}

/// The first id of a stdio or simulated run, which has no boot counter: a
/// random start above zero, so an id kept from an earlier run does not name a
/// new plan (#501).
#[must_use]
pub fn random_start() -> u64 {
    // Slot 0 would start at `pl-1`: a start above zero.
    first_after(
        0,
        false,
        (crate::epoch::random_u64() % RANDOM_START_SLOTS).max(1),
    )
}

/// The state of a principal's latch when a plan was made (design 8). The
/// design binds a plan to the latch epoch, a counter that rises at each arm
/// cycle; the bench has no arm cycle yet, so the state and the turn of the
/// last taint stand in for it: any change to either changes the digest.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LatchStamp {
    /// Whether the latch was clear.
    pub clear: bool,
    /// What tripped it last (a word of the latch's closed vocabulary).
    pub by: &'static str,
    /// The turn it was tripped in, 0 if none was open.
    pub turn: u64,
}

/// One operation as the caller sent it (design 9.1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpRequest {
    /// The kind, by name.
    pub op: String,
    /// What it acts on.
    pub target: String,
    /// Typed arguments.
    pub args: Map<String, Value>,
    /// The version the caller read the target at, if any.
    pub if_version: Option<String>,
}

/// A hold, as the bench knows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HoldInfo {
    /// The hold's id, `hd-N`.
    pub id: String,
    /// The instrument it holds.
    pub instrument: String,
    /// Who holds it.
    pub principal: Principal,
}

/// What the planner reads of the bench. The daemon implements it over its
/// instruments, stores, holds and journal; it changes nothing.
pub trait BenchView {
    /// Whether the principal's latch is clear now.
    fn latch_clear(&self, principal: &Principal) -> bool;
    /// The principal's latch state now, bound into the plan and its digest.
    fn latch_stamp(&self, principal: &Principal) -> LatchStamp;
    /// Whether an instrument with this id is enrolled. A hold relies on no
    /// version of the instrument's readings (they move with every poll); the
    /// hold state itself is checked again at commit.
    fn instrument_enrolled(&self, id: &str) -> bool;
    /// The content version of a stored set of readings (`rd-N`) the
    /// principal may see, if it exists.
    fn handle_version(&self, principal: &Principal, handle: &str) -> Option<String>;
    /// The hold on an instrument, if any.
    fn hold_on(&self, instrument: &str) -> Option<HoldInfo>;
    /// The hold with id `hd-N`, if it exists.
    fn hold(&self, id: &str) -> Option<HoldInfo>;
    /// Whether the journal has an intent of unknown outcome on `target`.
    fn outcome_unknown(&self, target: &str) -> bool;
    /// The journal sequence of the last settled outcome on `target` (0 if
    /// none).
    fn last_settled(&self, target: &str) -> u64;
}

/// What a step would do (design 9.2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StepVerdict {
    /// It would apply.
    WouldApply,
    /// It would change nothing.
    NoOp,
    /// It would be refused.
    Refused {
        /// The typed refusal code.
        code: &'static str,
        /// What would fix it, host-written.
        fix: &'static str,
    },
}

/// One step of a plan, resolved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedStep {
    /// Its index in the caller's list, from 0.
    pub index: usize,
    /// The kind, if it is in the vocabulary.
    pub kind: Option<OpKind>,
    /// The target, if it is well formed.
    pub target: Option<Target>,
    /// Whether the target passed its kind's own check (an `rd-N` the caller
    /// can see, an enrolled instrument, the caller's own hold, `bench`): only
    /// then is it a resolved target and not the caller's text, and only then
    /// may a refusal print it (#489).
    pub target_seen: bool,
    /// The canonical arguments.
    pub args: Map<String, Value>,
    /// The version the caller sent.
    pub if_version: Option<String>,
    /// What it relies on: (subject, version or hold fact), checked again at
    /// commit. A hold step relies on the hold fact: `hold:none` or
    /// `hold:self` on the instrument for an acquire, `hold:hd-N` for a
    /// release.
    pub relies_on: Option<(String, String)>,
    /// Whether it is a record staged after every other step.
    pub staged: bool,
    /// What it would do.
    pub verdict: StepVerdict,
}

/// A plan the bench can commit (design 9.2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanRecord {
    /// The plan's number: its id is `pl-<n>`.
    pub n: u64,
    /// Whose plan it is.
    pub principal: Principal,
    /// The steps, in the order they will run.
    pub steps: Vec<PlannedStep>,
    /// The guarantee it runs under.
    pub guarantee: Guarantee,
    /// The lane of its highest step.
    pub lane: Lane,
    /// The latch state of its principal when it was made.
    pub latch: LatchStamp,
    /// The digest over every field (the intent's fingerprint, 9.5).
    pub digest: Digest32,
    /// Monotonic milliseconds when it stops being valid.
    pub expires_ms: u64,
    /// The key the bench suggests for the commit.
    pub suggested_key: String,
}

impl PlanRecord {
    /// The plan's id, `pl-<n>`.
    #[must_use]
    pub fn id(&self) -> String {
        format!("pl-{}", self.n)
    }

    /// The exact commit (`next_call`, 9.2).
    #[must_use]
    pub fn next_call(&self) -> Value {
        serde_json::json!({
            "tool": self.lane.tool(),
            "arguments": { "plan_id": self.id(), "idempotency_key": self.suggested_key },
        })
    }
}

/// Why a list got no plan id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlanRefusal {
    /// The list as a whole is refused before any step is looked at.
    List {
        /// The typed code.
        code: &'static str,
        /// What would fix it.
        fix: &'static str,
    },
    /// One or more steps would be refused; every step says what it would do.
    Steps(Vec<PlannedStep>),
    /// Every step would apply, but not under the floor asked for.
    Guarantee {
        /// The strongest guarantee the bench could meet for this list.
        strongest: Guarantee,
        /// The steps, as they would run under it.
        steps: Vec<PlannedStep>,
    },
}

impl PlanRefusal {
    /// The refusal's typed code.
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            PlanRefusal::List { code, .. } => code,
            PlanRefusal::Steps(steps) => steps
                .iter()
                .find_map(|s| match s.verdict {
                    StepVerdict::Refused { code, .. } => Some(code),
                    _ => None,
                })
                .unwrap_or("invalid_arguments"),
            PlanRefusal::Guarantee { .. } => "guarantee_unavailable",
        }
    }
}

/// Why a plan id could not be taken for a commit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TakeError {
    /// No such plan: never made, already used, or void after a restart.
    NoSuchPlan,
    /// Its 600 s passed.
    Expired,
    /// It belongs to another principal. Reported as `no_such_plan` to the
    /// caller, so one principal cannot probe another's ids.
    NotYours,
}

impl TakeError {
    /// The typed code shown to the caller.
    #[must_use]
    pub const fn code(self) -> &'static str {
        match self {
            TakeError::NoSuchPlan | TakeError::NotYours => "no_such_plan",
            TakeError::Expired => "plan_expired",
        }
    }
}

/// The daemon's live plans. In memory only: a restart voids every plan.
#[derive(Debug)]
pub struct Planner {
    start: u64,
    next: u64,
    plans: BTreeMap<u64, PlanRecord>,
    /// Ids of plans that expired unused, with their principal, so a late
    /// commit is `plan_expired` (#489). At most [`MAX_LAPSED_IDS`].
    lapsed: BTreeMap<u64, Principal>,
}

const fn strength(g: Guarantee) -> u8 {
    match g {
        Guarantee::OrderedStop => 0,
        Guarantee::Compensated => 1,
        Guarantee::AllOrNothing => 2,
    }
}

/// The word for a guarantee.
#[must_use]
pub const fn guarantee_word(g: Guarantee) -> &'static str {
    match g {
        Guarantee::AllOrNothing => "all_or_nothing",
        Guarantee::Compensated => "compensated",
        Guarantee::OrderedStop => "ordered_stop",
    }
}

fn refused(code: &'static str, fix: &'static str) -> StepVerdict {
    StepVerdict::Refused { code, fix }
}

fn is_id(s: &str, prefix: &str) -> bool {
    s.strip_prefix(prefix).is_some_and(|n| {
        !n.is_empty()
            && n.len() <= 9
            && !n.starts_with('0')
            && n.bytes().all(|b| b.is_ascii_digit())
    })
}

/// A plan id's number: `pl-` then 1 to 18 digits, no leading zero.
fn plan_number(id: &str) -> Option<u64> {
    let n = id.strip_prefix("pl-")?;
    if n.is_empty() || n.len() > 18 || n.starts_with('0') || !n.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    n.parse().ok()
}

fn label_ok(s: &str) -> bool {
    (1..=48).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-'))
}

fn note_ok(s: &str) -> bool {
    !s.is_empty() && s.len() <= MAX_NOTE_BYTES && !s.chars().any(|c| c.is_control() && c != '\n')
}

/// Only the named argument keys, each checked; anything else is refused.
fn check_args(kind: OpKind, args: &Map<String, Value>) -> Result<Map<String, Value>, StepVerdict> {
    let bad = |fix| Err(refused("invalid_arguments", fix));
    let mut out = Map::new();
    match kind {
        OpKind::NoteAdd => {
            if args.keys().any(|k| k != "text") {
                return bad("note.add takes one argument, text");
            }
            match args.get("text") {
                Some(Value::String(t)) if note_ok(t) => {
                    out.insert("text".into(), Value::String(t.clone()));
                }
                _ => return bad("text: 1 to 500 bytes, no control characters but newline"),
            }
        }
        OpKind::TimemarkAdd => {
            if args.keys().any(|k| k != "label") {
                return bad("timemark.add takes one argument, label");
            }
            match args.get("label") {
                Some(Value::String(l)) if label_ok(l) => {
                    out.insert("label".into(), Value::String(l.clone()));
                }
                _ => return bad("label: 1 to 48 of a-z, 0-9, '_' and '-'"),
            }
        }
        OpKind::HoldAcquire | OpKind::HoldRelease => {
            if !args.is_empty() {
                return bad("hold.acquire and hold.release take no arguments");
            }
        }
    }
    Ok(out)
}

/// Checks one step against the bench. Returns the step with its verdict.
fn check_step(
    index: usize,
    op: &OpRequest,
    principal: &Principal,
    view: &dyn BenchView,
) -> PlannedStep {
    let mut step = PlannedStep {
        index,
        kind: OpKind::parse(&op.op),
        target: Target::new(&op.target).ok(),
        target_seen: false,
        args: Map::new(),
        if_version: op.if_version.clone(),
        relies_on: None,
        staged: false,
        verdict: StepVerdict::WouldApply,
    };
    let Some(kind) = step.kind else {
        step.verdict = refused(
            "not_in_vocabulary",
            "op: one of note.add, timemark.add, hold.acquire, hold.release",
        );
        return step;
    };
    let decl = kind.declaration();
    step.staged = decl.staged_record;
    if step.target.is_none() {
        step.verdict = refused(
            "invalid_arguments",
            "target: 1 to 64 of A-Z, a-z, 0-9, '_', '.', '/' and '-'",
        );
        return step;
    }
    match check_args(kind, &op.args) {
        Ok(a) => step.args = a,
        Err(v) => {
            step.verdict = v;
            return step;
        }
    }
    if decl.latch == LatchNeed::Clear && !view.latch_clear(principal) {
        step.verdict = refused("replan_after_clear", "clear the latch, then plan again");
        return step;
    }
    // The target and the version the step relies on; a hold step relies on
    // the hold fact instead (a hold has no version).
    let mut hold_fact: Option<(String, String)> = None;
    let current = match kind {
        OpKind::NoteAdd => {
            if op.target != "bench" {
                step.verdict = refused("invalid_arguments", "note.add target: bench");
                return step;
            }
            step.target_seen = true;
            None
        }
        OpKind::TimemarkAdd => {
            if !is_id(&op.target, "rd-") {
                step.verdict = refused(
                    "bad_handle",
                    "timemark.add target: a handle from read, rd-N",
                );
                return step;
            }
            match view.handle_version(principal, &op.target) {
                Some(v) => {
                    step.target_seen = true;
                    Some(v)
                }
                None => {
                    step.verdict = refused(
                        "no_such_handle",
                        "read the instrument for a handle you can see",
                    );
                    return step;
                }
            }
        }
        OpKind::HoldAcquire => {
            if !view.instrument_enrolled(&op.target) {
                step.verdict = refused(
                    "no_such_instrument",
                    "target: an instrument id from inventory",
                );
                return step;
            }
            step.target_seen = true;
            let fact = if let Some(h) = view.hold_on(&op.target) {
                if &h.principal == principal {
                    step.verdict = StepVerdict::NoOp;
                    "hold:self"
                } else {
                    step.verdict = refused("held", "wait for the other hold to be released");
                    return step;
                }
            } else {
                "hold:none"
            };
            hold_fact = Some((op.target.clone(), fact.to_owned()));
            None
        }
        OpKind::HoldRelease => {
            if !is_id(&op.target, "hd-") {
                step.verdict = refused("invalid_arguments", "hold.release target: a hold id, hd-N");
                return step;
            }
            match view.hold(&op.target) {
                None => {
                    step.verdict = refused("no_such_hold", "session_query lists your holds");
                    return step;
                }
                // Another principal's hold reads as no hold at all, so hold
                // ids cannot be probed.
                Some(h) if &h.principal != principal => {
                    step.verdict = refused("no_such_hold", "session_query lists your holds");
                    return step;
                }
                Some(h) => {
                    step.target_seen = true;
                    hold_fact = Some((op.target.clone(), format!("hold:{}", h.id)));
                    None
                }
            }
        }
    };
    // Only after the target is one the caller can see: another principal's
    // handle or hold reads as none, never as outcome_unknown, so an unsettled
    // change cannot reveal that an id exists.
    if view.outcome_unknown(&op.target) {
        step.verdict = refused(
            "outcome_unknown",
            "settle the earlier change on this target first",
        );
        return step;
    }
    match (&op.if_version, &current) {
        (Some(_), None) => {
            step.verdict = refused(
                "invalid_arguments",
                "this target has no version: leave if_version out",
            );
            return step;
        }
        (Some(sent), Some(now)) if sent != now => {
            step.verdict = refused("version_conflict", "read the target again, then plan again");
            return step;
        }
        (None, Some(_)) if decl.conflict == ConflictPolicy::RejectIfStale => {
            step.verdict = refused(
                "version_required",
                "read the target and send its version as if_version",
            );
            return step;
        }
        _ => {}
    }
    step.relies_on = current.map(|v| (op.target.clone(), v)).or(hold_fact);
    step
}

/// The strongest guarantee the steps allow, and whether an irreversible step
/// breaks the ordering rule.
fn strongest(kinds: &[OpKind]) -> Result<Guarantee, (&'static str, &'static str)> {
    let undo: Vec<UndoKind> = kinds.iter().map(|k| k.declaration().undo).collect();
    let irreversible = undo
        .iter()
        .filter(|u| **u == UndoKind::Irreversible)
        .count();
    if irreversible > 1 || (irreversible == 1 && undo.last() != Some(&UndoKind::Irreversible)) {
        return Err((
            "irreversible_not_last",
            "put the one step that cannot be taken back last, in a plan of its own if there are two",
        ));
    }
    if undo
        .iter()
        .all(|u| matches!(u, UndoKind::Additive | UndoKind::Restorable))
    {
        Ok(Guarantee::AllOrNothing)
    } else {
        // `compensated` is not built (owner decision 2): such a list is
        // offered `ordered_stop`.
        Ok(Guarantee::OrderedStop)
    }
}

fn digest_of(
    principal: &Principal,
    guarantee: Guarantee,
    lane: Lane,
    latch: LatchStamp,
    steps: &[PlannedStep],
) -> Digest32 {
    let steps: Vec<Value> = steps
        .iter()
        .map(|s| {
            serde_json::json!({
                "op": s.kind.map(OpKind::name),
                "target": s.target.as_ref().map(Target::as_str),
                "args": Value::Object(s.args.clone()),
                "if_version": s.if_version,
                "relies_on": s.relies_on,
                "staged": s.staged,
                "verdict": match s.verdict {
                    StepVerdict::NoOp => "no_op",
                    _ => "would_apply",
                },
            })
        })
        .collect();
    let canonical = serde_json::json!({
        "vocab": VOCAB_VERSION,
        "principal": principal.as_str(),
        "guarantee": guarantee_word(guarantee),
        "lane": lane.word(),
        "latch": { "clear": latch.clear, "by": latch.by, "turn": latch.turn },
        "steps": steps,
    });
    let mut h = Sha256::new();
    h.update(DIGEST_TAG.as_bytes());
    h.update([0]);
    // serde_json's map is ordered by key, so this encoding is canonical.
    h.update(serde_json::to_vec(&canonical).unwrap_or_default());
    Digest32(h.finalize().into())
}

impl Planner {
    /// An empty planner (every plan of an earlier run is void). Its ids
    /// start above `first_after`: the daemon passes a value above every id
    /// an earlier run could have made (its persisted boot count times
    /// [`MAX_PLANS_PER_RUN`] + 1, or a random start when the count is not
    /// kept), so an id kept from before a restart never names a new plan.
    #[must_use]
    pub fn new(first_after: u64) -> Self {
        Planner {
            start: first_after,
            next: first_after,
            plans: BTreeMap::new(),
            lapsed: BTreeMap::new(),
        }
    }

    fn prune(&mut self, now_ms: u64) {
        let expired: Vec<u64> = self
            .plans
            .iter()
            .filter(|(_, p)| p.expires_ms <= now_ms)
            .map(|(n, _)| *n)
            .collect();
        for n in expired {
            if let Some(p) = self.plans.remove(&n) {
                self.lapsed.insert(n, p.principal);
            }
        }
        while self.lapsed.len() > MAX_LAPSED_IDS {
            self.lapsed.pop_first();
        }
    }

    /// Plans `ops` for `principal` with an optional guarantee floor. Changes
    /// nothing on the bench.
    ///
    /// # Errors
    ///
    /// A [`PlanRefusal`]: then no plan id exists for this list.
    pub fn plan(
        &mut self,
        principal: &Principal,
        ops: &[OpRequest],
        floor: Option<Guarantee>,
        view: &dyn BenchView,
        now_ms: u64,
    ) -> Result<PlanRecord, PlanRefusal> {
        self.plan_capped(principal, ops, floor, view, now_ms, true)
    }

    /// A plan that is taken back out of the table in the same call (the
    /// direct path of `invoke_safe` and the check at commit). It never holds
    /// a slot, so the live-plan caps do not apply: a table filled by other
    /// principals cannot refuse this principal's direct writes (#489
    /// review). The per-run id budget still applies.
    pub fn plan_transient(
        &mut self,
        principal: &Principal,
        ops: &[OpRequest],
        floor: Option<Guarantee>,
        view: &dyn BenchView,
        now_ms: u64,
    ) -> Result<PlanRecord, PlanRefusal> {
        self.plan_capped(principal, ops, floor, view, now_ms, false)
    }

    fn plan_capped(
        &mut self,
        principal: &Principal,
        ops: &[OpRequest],
        floor: Option<Guarantee>,
        view: &dyn BenchView,
        now_ms: u64,
        live_caps: bool,
    ) -> Result<PlanRecord, PlanRefusal> {
        self.prune(now_ms);
        if ops.is_empty() || ops.len() > MAX_STEPS {
            return Err(PlanRefusal::List {
                code: "invalid_arguments",
                fix: "ops: 1 to 64 operations",
            });
        }
        if (live_caps
            && (self
                .plans
                .values()
                .filter(|p| &p.principal == principal)
                .count()
                >= MAX_PLANS_PER_PRINCIPAL
                || self.plans.len() >= MAX_LIVE_PLANS))
            || self.next - self.start >= MAX_PLANS_PER_RUN
        {
            return Err(PlanRefusal::List {
                code: "too_many_plans",
                fix: "commit or let earlier plans expire (600 s); a principal holds 32 live plans, the daemon 256, and after a million plans it needs a restart",
            });
        }
        let mut steps: Vec<PlannedStep> = ops
            .iter()
            .enumerate()
            .map(|(i, op)| check_step(i, op, principal, view))
            .collect();
        // Each step is judged against the bench as it is now, so two steps
        // on one instrument's hold would be judged against a state the
        // first changes. Such a list is refused: one hold step per
        // instrument per plan.
        let mut seen: Vec<String> = Vec::new();
        for (s, op) in steps.iter_mut().zip(ops) {
            // A refused step keeps its own refusal, and only the caller's own
            // hold names an instrument, so this pass cannot reveal another
            // principal's hold.
            if matches!(s.verdict, StepVerdict::Refused { .. }) {
                continue;
            }
            let instrument = match s.kind {
                Some(OpKind::HoldAcquire) => Some(op.target.clone()),
                Some(OpKind::HoldRelease) => view
                    .hold(&op.target)
                    .filter(|h| &h.principal == principal)
                    .map(|h| h.instrument),
                _ => None,
            };
            if let Some(i) = instrument {
                if seen.contains(&i) {
                    s.verdict = refused(
                        "conflicting_steps",
                        "one hold step per instrument in a plan; plan the next after this one commits",
                    );
                } else {
                    seen.push(i);
                }
            }
        }
        if steps
            .iter()
            .any(|s| matches!(s.verdict, StepVerdict::Refused { .. }))
        {
            return Err(PlanRefusal::Steps(steps));
        }
        let kinds: Vec<OpKind> = steps.iter().filter_map(|s| s.kind).collect();
        let best = strongest(&kinds).map_err(|(code, fix)| PlanRefusal::List { code, fix })?;
        // `compensated` is on paper only (9.3): a floor of it is refused even
        // when the list would get `all_or_nothing`.
        let guarantee = match floor {
            None => best,
            Some(f) if f != Guarantee::Compensated && strength(best) >= strength(f) => best,
            Some(_) => {
                return Err(PlanRefusal::Guarantee {
                    strongest: best,
                    steps,
                })
            }
        };
        // Records are staged after every other step under all_or_nothing,
        // keeping each group's own order.
        if guarantee == Guarantee::AllOrNothing {
            steps.sort_by_key(|s| s.staged);
        } else {
            for s in &mut steps {
                s.staged = false;
            }
        }
        let lane = kinds
            .iter()
            .map(|k| k.declaration().lane)
            .max()
            .unwrap_or(Lane::Safe);
        let latch = view.latch_stamp(principal);
        let digest = digest_of(principal, guarantee, lane, latch, &steps);
        let settled = steps
            .iter()
            .filter_map(|s| s.target.as_ref())
            .map(|t| view.last_settled(t.as_str()))
            .max()
            .unwrap_or(0);
        self.next += 1;
        let record = PlanRecord {
            n: self.next,
            principal: principal.clone(),
            steps,
            guarantee,
            lane,
            latch,
            digest,
            expires_ms: now_ms.saturating_add(PLAN_TTL_MS),
            suggested_key: format!("p-{}-{settled}", &hex(&digest.0)[..16]),
        };
        self.plans.insert(record.n, record.clone());
        Ok(record)
    }

    /// Looks at a live plan of `principal` without using it.
    #[must_use]
    pub fn peek(&self, id: &str, principal: &Principal, now_ms: u64) -> Option<&PlanRecord> {
        let n = plan_number(id)?;
        self.plans
            .get(&n)
            .filter(|p| &p.principal == principal && p.expires_ms > now_ms)
    }

    /// Takes a plan for its one commit. Single use: it is gone afterwards,
    /// whatever the commit's outcome.
    ///
    /// # Errors
    ///
    /// [`TakeError`].
    pub fn take(
        &mut self,
        id: &str,
        principal: &Principal,
        now_ms: u64,
    ) -> Result<PlanRecord, TakeError> {
        let n = plan_number(id).ok_or(TakeError::NoSuchPlan)?;
        // A plan the planner already dropped as expired is still expired.
        if self.lapsed.get(&n) == Some(principal) {
            self.lapsed.remove(&n);
            return Err(TakeError::Expired);
        }
        let p = self.plans.get(&n).ok_or(TakeError::NoSuchPlan)?;
        if &p.principal != principal {
            return Err(TakeError::NotYours);
        }
        let p = self.plans.remove(&n).ok_or(TakeError::NoSuchPlan)?;
        if p.expires_ms <= now_ms {
            return Err(TakeError::Expired);
        }
        Ok(p)
    }

    /// How many plans are live.
    #[must_use]
    pub fn live(&self) -> usize {
        self.plans.len()
    }
}
