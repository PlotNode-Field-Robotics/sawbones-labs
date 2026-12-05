//! Unit tests of `invoke_safe` over a synthetic bench and a real journal in a
//! scratch directory. Every value is synthetic.

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

use super::*;
use crate::journal::FailAt;
use crate::peer::current_uid;

#[derive(Default)]
struct Facts {
    tripped: bool,
    instruments: BTreeMap<String, String>,
    handles: BTreeMap<String, String>,
    nodes: BTreeMap<String, operator::NodeInfo>,
    seen: Option<operator::Seen>,
}

impl BenchFacts for Facts {
    fn latch_state(&self) -> JLatch {
        if self.tripped {
            JLatch::Tripped {
                origin: journal::TaintOrigin::HostStart,
            }
        } else {
            JLatch::Clear
        }
    }
    fn latch_stamp(&self) -> LatchStamp {
        LatchStamp {
            clear: !self.tripped,
            by: "host_start",
            turn: 0,
        }
    }
    fn instrument_enrolled(&self, id: &str) -> bool {
        self.instruments.contains_key(id)
    }
    fn handle_version(&self, handle: &str) -> Option<String> {
        self.handles.get(handle).cloned()
    }
    fn node(&self, name: &str) -> Option<operator::NodeInfo> {
        self.nodes.get(name).cloned()
    }
    fn seen(&self, _source: &str) -> Option<operator::Seen> {
        self.seen.clone()
    }
}

fn facts() -> Facts {
    let mut f = Facts::default();
    f.instruments.insert("dmm1".into(), "v:8f2c".into());
    f.instruments.insert("dmm2".into(), "v:77aa".into());
    f.handles.insert("rd-4".into(), "v:0123456789abcdef".into());
    f
}

fn scratch(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("saw-invoke-{tag}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
    dir
}

/// What the bench hands a call: its planner and its journal, next to the
/// lane's own holds and notes.
struct Rig {
    lane: SafeLane,
    planner: Planner,
    journal: Option<Journal>,
    ids: JobIds,
}

impl Rig {
    fn open(dir: &std::path::Path) -> Rig {
        Rig {
            lane: SafeLane::new(),
            planner: Planner::new(0),
            journal: Some(Journal::open(dir, current_uid()).unwrap()),
            ids: JobIds::new(),
        }
    }

    fn holds(&self) -> &HoldStore {
        self.lane.holds()
    }

    fn notes(&self) -> &NoteLog {
        self.lane.notes()
    }

    fn journal(&self) -> Option<&Journal> {
        self.journal.as_ref()
    }
}

fn lane(tag: &str) -> (Rig, PathBuf) {
    let dir = scratch(tag);
    (Rig::open(&dir), dir)
}

fn at() -> UtcNanos {
    UtcNanos::from_unix_nanos(1_000_000_000_000)
}

fn run(l: &mut Rig, who: &str, f: &Facts, args: Value) -> Reply {
    let call = Call {
        who,
        facts: f,
        now_ms: 1_000,
        at: at(),
    };
    l.lane
        .invoke(&mut l.planner, l.journal.as_mut(), &mut l.ids, &call, args)
}

fn one(op: &str, target: &str, key: &str) -> Value {
    json!({ "ops": [{ "op": op, "target": target }], "idempotency_key": key })
}

fn note_args(key: &str, text: &str) -> Value {
    json!({
        "ops": [{ "op": "note.add", "target": "bench", "args": { "text": text } }],
        "idempotency_key": key,
    })
}

fn me() -> Principal {
    Principal::new("agent-1").unwrap()
}

fn req(op: &str, target: &str) -> OpRequest {
    OpRequest {
        op: op.into(),
        target: target.into(),
        args: Map::new(),
        if_version: None,
    }
}

fn plan(l: &mut Rig, who: &Principal, f: &Facts, ops: &[OpRequest]) -> PlanRecord {
    let view = View {
        facts: f,
        holds: l.lane.holds(),
        journal: l.journal.as_ref().unwrap(),
    };
    l.planner.plan(who, ops, None, &view, 1_000).unwrap()
}

fn mws(r: &Reply) -> &Value {
    &r.receipt.as_ref().expect("a receipt")["mws"]
}

fn code(r: &Reply) -> &str {
    mws(r)["code"].as_str().unwrap_or("")
}

fn entries(l: &Rig) -> usize {
    l.journal().unwrap().entries().len()
}

#[test]
fn a_direct_hold_acquire_is_one_call_journaled_and_applied() {
    let (mut l, _d) = lane("direct-hold");
    let f = facts();
    let r = run(
        &mut l,
        "agent-1",
        &f,
        one("hold.acquire", "dmm1", "key-00000001"),
    );
    assert!(!r.is_error, "{r:?}");
    assert_eq!(mws(&r)["outcome"], "applied");
    assert_eq!(mws(&r)["repeat"], "no");
    assert_eq!(mws(&r)["operation"], "invoke_safe");
    assert_eq!(mws(&r)["changed"], json!(["/holds/hd-1"]));
    assert_eq!(mws(&r)["object"]["type"], "hold");
    assert_eq!(mws(&r)["items"][0]["id"], "hd-1");
    let saw = &r.receipt.as_ref().unwrap()["saw"];
    assert_eq!(saw["journal"]["entry"], "jr-1");
    assert_eq!(saw["proof"][0]["verdict"], "verified_self_reported");
    assert_eq!(l.holds().list().len(), 1);
    // Intent, the started marker, the proof, the outcome (#499).
    let j = l.journal().unwrap();
    assert_eq!(j.entries().len(), 4);
    assert!(matches!(j.entries()[0].body, Body::Intent(_)));
    assert!(matches!(
        j.entries()[1].body,
        Body::Effect {
            step: 0,
            effect: Effect::WriteStarted,
            ..
        }
    ));
    assert!(matches!(
        j.entries()[2].body,
        Body::Effect {
            step: 0,
            effect: Effect::Proof { .. },
            ..
        }
    ));
    assert!(matches!(
        j.entries()[3].body,
        Body::Outcome {
            outcome: JOutcome::Applied,
            ..
        }
    ));
}

/// #449, journal rule #499: the started marker is journaled before the step's
/// effect, and an `applied` outcome has a proof on every step, carrying the
/// source, the age and the values (#500).
#[test]
fn regression_449_every_step_is_marked_started_then_proved_in_the_journal() {
    let (mut l, _d) = lane("marker-proof");
    let f = facts();
    let mut note = req("note.add", "bench");
    note.args.insert("text".into(), json!("probe on the rail"));
    let p = plan(&mut l, &me(), &f, &[req("hold.acquire", "dmm1"), note]);
    let r = run(
        &mut l,
        "agent-1",
        &f,
        json!({ "plan_id": p.id(), "idempotency_key": "key-00000001" }),
    );
    assert_eq!(mws(&r)["outcome"], "applied");
    let effects: Vec<(u32, Effect)> = l
        .journal()
        .unwrap()
        .entries()
        .iter()
        .filter_map(|e| match &e.body {
            Body::Effect { step, effect, .. } => Some((*step, effect.clone())),
            _ => None,
        })
        .collect();
    let proof = Effect::Proof {
        verdict: Verdict::VerifiedSelfReported,
        source: Some(Target::new("bench").unwrap()),
        age_ms: 0,
        from: None,
        to: None,
    };
    assert_eq!(
        effects,
        [
            (0, Effect::WriteStarted),
            (0, proof.clone()),
            (1, Effect::WriteStarted),
            (1, proof),
        ]
    );
    // The journal's own rule agrees: the same effects settle as applied.
    journal::check_settlement(2, &effects, JOutcome::Applied, journal::Settlement::Live).unwrap();
}

/// #449, #500: the receipt's `journal.sha256` is the journal's chain hash of
/// the intent entry, not a hash the lane computes on its own.
#[test]
fn regression_449_the_receipts_journal_hash_is_the_journals_entry_hash() {
    let (mut l, _d) = lane("entry-hash");
    let f = facts();
    let r = run(
        &mut l,
        "agent-1",
        &f,
        one("hold.acquire", "dmm1", "key-00000001"),
    );
    let saw = &r.receipt.as_ref().unwrap()["saw"];
    let want = hex(&l.journal().unwrap().entry_hash(1).unwrap());
    assert_eq!(saw["journal"]["entry"], "jr-1");
    assert_eq!(saw["journal"]["sha256"], want.as_str());
    // A replay names the same entry and hash.
    let again = run(
        &mut l,
        "agent-1",
        &f,
        one("hold.acquire", "dmm1", "key-00000001"),
    );
    assert_eq!(
        again.receipt.as_ref().unwrap()["saw"]["journal"]["sha256"],
        want.as_str()
    );
}

/// #449, #499: a step that cannot run is refused before its started marker,
/// so a `not_applied` outcome has no effect and the key is released.
#[test]
fn regression_449_a_step_refused_before_its_marker_frees_the_key() {
    let (mut l, _d) = lane("pre-marker");
    let f = facts();
    let mut note = req("note.add", "bench");
    note.args.insert("text".into(), json!("x"));
    let p = plan(&mut l, &me(), &f, &[note]);
    for _ in 0..MAX_NOTES {
        l.lane.notes.add(&me(), "filler", false).unwrap();
    }
    let r = run(
        &mut l,
        "agent-1",
        &f,
        json!({ "plan_id": p.id(), "idempotency_key": "key-00000001" }),
    );
    assert_eq!(mws(&r)["outcome"], "not_applied");
    let j = l.journal().unwrap();
    assert!(
        j.entries()
            .iter()
            .all(|e| !matches!(e.body, Body::Effect { .. })),
        "no marker, drain or proof for a step that never started"
    );
    // The outcome released the key: the same key carries a new request.
    let ok = run(
        &mut l,
        "agent-1",
        &f,
        one("hold.acquire", "dmm1", "key-00000001"),
    );
    assert_eq!(mws(&ok)["outcome"], "applied");
}

/// #449, #499: if the started marker cannot be journaled, the effect does not
/// start.
#[test]
fn regression_449_a_marker_that_cannot_be_journaled_stops_the_step_before_its_effect() {
    let (mut l, _d) = lane("marker-fails");
    let f = facts();
    let p = plan(&mut l, &me(), &f, &[req("hold.acquire", "dmm1")]);
    let Rig {
        lane, journal, ids, ..
    } = &mut l;
    let SafeLane {
        holds, notes, jobs, ..
    } = lane;
    let journal = journal.as_mut().unwrap();
    let mut ops = Ops {
        jobs,
        ids,
        facts: &f,
        at: at(),
    };
    let token = journal
        .record_intent(
            Intent {
                key: IdemKey::new("key-00000001").unwrap(),
                principal: me(),
                plan_digest: p.digest,
                guarantee: p.guarantee,
                steps: vec![Step {
                    op: journal::OpKind::new("hold.acquire").unwrap(),
                    target: Target::new("dmm1").unwrap(),
                }],
                latch: JLatch::Clear,
            },
            at(),
        )
        .unwrap();
    journal.fail_next(FailAt::HalfLine);
    let (ex, _) = execute(
        journal,
        holds,
        notes,
        &mut ops,
        &p,
        &me(),
        false,
        token,
        at(),
    );
    assert!(matches!(ex.situation, Situation::Refused { .. }));
    assert!(holds.list().is_empty(), "the hold was never taken");
}

#[test]
fn exactly_one_of_plan_id_and_ops_is_required() {
    let (mut l, _d) = lane("one-of");
    let f = facts();
    for args in [
        json!({ "idempotency_key": "key-00000001" }),
        json!({ "plan_id": "pl-1", "ops": [{ "op": "note.add", "target": "bench" }], "idempotency_key": "key-00000001" }),
        json!({ "ops": [], "idempotency_key": "key-00000001" }),
        json!({ "plan_id": "pl-1" }),
        json!({ "plan_id": "pl-1", "idempotency_key": "key-00000001", "force": true }),
    ] {
        let r = run(&mut l, "agent-1", &f, args);
        assert!(r.is_error);
        assert_eq!(code(&r), "invalid_arguments");
        assert_eq!(mws(&r)["outcome"], "not_applied");
    }
    assert_eq!(entries(&l), 0);
}

#[test]
fn an_idempotency_key_outside_its_alphabet_or_length_is_refused() {
    let (mut l, _d) = lane("bad-key");
    let f = facts();
    for key in ["short", "has space in it", &"k".repeat(129)] {
        let r = run(&mut l, "agent-1", &f, one("hold.acquire", "dmm1", key));
        assert_eq!(code(&r), "invalid_arguments", "{key}");
    }
    assert!(l.holds().list().is_empty());
}

#[test]
fn regression_449_two_operations_in_ops_are_wrong_tool_and_point_to_plan() {
    let (mut l, _d) = lane("two-ops");
    let f = facts();
    let r = run(
        &mut l,
        "agent-1",
        &f,
        json!({ "ops": [
            { "op": "hold.acquire", "target": "dmm1" },
            { "op": "hold.acquire", "target": "dmm2" },
        ], "idempotency_key": "key-00000001" }),
    );
    assert!(r.is_error);
    assert_eq!(code(&r), "wrong_tool");
    assert!(r.line.contains("plan"), "{}", r.line);
    assert!(l.holds().list().is_empty());
}

#[test]
fn regression_449_a_lane_above_safe_is_wrong_tool_with_the_right_tools_name() {
    assert_eq!(lane_refusal(Lane::Safe), None);
    assert_eq!(
        lane_refusal(Lane::Signed),
        Some(("wrong_tool", "invoke_signed"))
    );
    assert_eq!(
        lane_refusal(Lane::Armed),
        Some(("wrong_tool", "invoke_armed"))
    );
    assert_eq!(
        lane_refusal(Lane::Hazard),
        Some(("wrong_tool", "invoke_hazard"))
    );
}

#[test]
fn a_plan_commits_all_its_steps_and_the_note_is_written_last() {
    let (mut l, _d) = lane("plan-commit");
    let mut f = facts();
    f.tripped = true;
    let mut note = req("note.add", "bench");
    note.args
        .insert("text".into(), json!("probe is on the 3v3 rail"));
    let p = plan(&mut l, &me(), &f, &[note, req("hold.acquire", "dmm1")]);
    let r = run(
        &mut l,
        "agent-1",
        &f,
        json!({ "plan_id": p.id(), "idempotency_key": p.suggested_key }),
    );
    assert!(!r.is_error, "{r:?}");
    assert_eq!(mws(&r)["outcome"], "applied");
    assert_eq!(mws(&r)["applied_count"], 2);
    assert_eq!(mws(&r)["object"]["id"], p.id());
    // The hold step ran first; the staged note after it.
    assert_eq!(mws(&r)["items"][0]["step"], "hold.acquire");
    assert_eq!(mws(&r)["items"][1]["step"], "note.add");
    let steps: Vec<u32> = l
        .journal()
        .unwrap()
        .entries()
        .iter()
        .filter_map(|e| match e.body {
            Body::Effect { step, .. } => Some(step),
            _ => None,
        })
        .collect();
    // Each step: its started marker, then its proof.
    assert_eq!(steps, [0, 0, 1, 1]);
    assert_eq!(l.notes().notes().len(), 1);
    assert_eq!(l.planner.live(), 0, "single use");
}

#[test]
fn a_note_is_flagged_written_under_taint_only_when_the_latch_was_tripped() {
    let (mut l, _d) = lane("taint-flag");
    let mut f = facts();
    f.tripped = true;
    run(&mut l, "agent-1", &f, note_args("key-00000001", "first"));
    f.tripped = false;
    run(&mut l, "agent-1", &f, note_args("key-00000002", "second"));
    let n = l.notes().notes();
    assert_eq!((n[0].id.as_str(), n[0].written_under_taint), ("nt-1", true));
    assert_eq!(
        (n[1].id.as_str(), n[1].written_under_taint),
        ("nt-2", false)
    );
    assert_eq!(n[0].principal, me());
}

#[test]
fn regression_449_the_key_is_checked_before_the_plan_id_and_a_replay_has_no_new_effect() {
    let (mut l, _d) = lane("replay");
    let f = facts();
    let p = plan(&mut l, &me(), &f, &[req("hold.acquire", "dmm1")]);
    let args = json!({ "plan_id": p.id(), "idempotency_key": "key-00000001" });
    let first = run(&mut l, "agent-1", &f, args.clone());
    assert_eq!(mws(&first)["outcome"], "applied");
    let before = entries(&l);
    // The plan is used up, yet the key finds its journaled intent.
    let again = run(&mut l, "agent-1", &f, args);
    assert!(!again.is_error, "{again:?}");
    assert_eq!(mws(&again)["replayed"], true);
    assert_eq!(mws(&again)["outcome"], "applied");
    assert_eq!(mws(&again)["items"][0]["id"], "hd-1");
    assert!(again.line.contains("no new effect"), "{}", again.line);
    assert_eq!(entries(&l), before);
    assert_eq!(l.holds().list().len(), 1);
    // Another principal's use of the same key text is its own key.
    let other = run(
        &mut l,
        "agent-2",
        &f,
        one("hold.acquire", "dmm2", "key-00000001"),
    );
    assert_eq!(mws(&other)["outcome"], "applied");
}

#[test]
fn regression_449_a_replay_after_a_restart_is_rebuilt_from_the_journal() {
    let (mut l, dir) = lane("restart");
    let f = facts();
    let args = one("hold.acquire", "dmm1", "key-00000001");
    run(&mut l, "agent-1", &f, args.clone());
    drop(l);
    let mut l2 = Rig::open(&dir);
    let r = run(&mut l2, "agent-1", &f, args);
    assert_eq!(mws(&r)["replayed"], true);
    assert_eq!(mws(&r)["outcome"], "applied");
    assert_eq!(mws(&r)["applied_count"], 1);
    assert!(
        l2.holds().list().is_empty(),
        "holds are not kept across a restart"
    );
    // A plan id that died in the restart does not hide the journaled key.
    let r = run(
        &mut l2,
        "agent-1",
        &f,
        json!({ "plan_id": "pl-1", "idempotency_key": "key-00000001" }),
    );
    assert_eq!(mws(&r)["replayed"], true);
}

#[test]
fn the_same_key_with_a_different_request_is_idempotency_key_reused() {
    let (mut l, _d) = lane("reused");
    let f = facts();
    run(
        &mut l,
        "agent-1",
        &f,
        one("hold.acquire", "dmm1", "key-00000001"),
    );
    let r = run(&mut l, "agent-1", &f, note_args("key-00000001", "other"));
    assert!(r.is_error);
    assert_eq!(code(&r), "idempotency_key_reused");
    assert_eq!(mws(&r)["outcome"], "not_applied");
    assert!(l.notes().notes().is_empty());
}

#[test]
fn the_same_operation_with_another_if_version_is_another_request() {
    let a = req("timemark.add", "rd-4");
    let mut b = a.clone();
    b.if_version = Some("v:0123456789abcdef".into());
    let mut c = a.clone();
    c.if_version = Some("v:0000".into());
    assert_ne!(direct_fingerprint(&a), direct_fingerprint(&b));
    assert_ne!(direct_fingerprint(&b), direct_fingerprint(&c));
    assert_eq!(direct_fingerprint(&a), direct_fingerprint(&a.clone()));

    // A different argument is another request under the same key.
    let (mut l, _d) = lane("fingerprint");
    let f = facts();
    let first = run(&mut l, "agent-1", &f, note_args("key-00000001", "one"));
    assert_eq!(mws(&first)["outcome"], "applied");
    let reuse = run(&mut l, "agent-1", &f, note_args("key-00000001", "two"));
    assert_eq!(code(&reuse), "idempotency_key_reused");
}

#[test]
fn a_key_whose_intent_has_no_outcome_is_unknown_and_in_progress_with_the_same_key() {
    let (mut l, _d) = lane("in-flight");
    let f = facts();
    let op = req("hold.acquire", "dmm1");
    let token = l
        .journal
        .as_mut()
        .unwrap()
        .record_intent(
            Intent {
                key: IdemKey::new("key-00000001").unwrap(),
                principal: me(),
                plan_digest: direct_fingerprint(&op),
                guarantee: journal::Guarantee::AllOrNothing,
                steps: vec![Step {
                    op: journal::OpKind::new("hold.acquire").unwrap(),
                    target: Target::new("dmm1").unwrap(),
                }],
                latch: JLatch::Tripped {
                    origin: journal::TaintOrigin::HostStart,
                },
            },
            at(),
        )
        .unwrap();
    // The intent stays open: its token is dropped without an outcome.
    let _unsettled = token;
    let r = run(
        &mut l,
        "agent-1",
        &f,
        one("hold.acquire", "dmm1", "key-00000001"),
    );
    assert!(!r.is_error);
    assert_eq!(mws(&r)["outcome"], "unknown");
    assert_eq!(mws(&r)["repeat"], "same_key");
    assert_eq!(code(&r), "in_progress");
    assert!(l.holds().list().is_empty(), "no second effect");
}

#[test]
fn a_refusal_before_any_effect_changes_nothing_and_frees_the_key() {
    let (mut l, _d) = lane("frees-key");
    let f = facts();
    let r = run(
        &mut l,
        "agent-1",
        &f,
        one("hold.acquire", "nope", "key-00000001"),
    );
    assert!(r.is_error);
    assert_eq!(code(&r), "no_such_instrument");
    assert_eq!(mws(&r)["outcome"], "not_applied");
    assert_eq!(mws(&r)["repeat"], "yes");
    assert!(r.line.starts_with("Nothing was changed"));
    assert_eq!(entries(&l), 0, "no intent was journaled");
    // The retry with the same key and a different request goes through.
    let ok = run(
        &mut l,
        "agent-1",
        &f,
        one("hold.acquire", "dmm1", "key-00000001"),
    );
    assert_eq!(mws(&ok)["outcome"], "applied");
}

#[test]
fn a_stale_if_version_is_a_conflict_that_says_read_first() {
    let (mut l, _d) = lane("stale-version");
    let f = facts();
    let r = run(
        &mut l,
        "agent-1",
        &f,
        json!({ "ops": [{ "op": "timemark.add", "target": "rd-4", "args": { "label": "step_one" },
                          "if_version": "v:0000" }],
                "idempotency_key": "key-00000001" }),
    );
    assert_eq!(code(&r), "version_conflict");
    assert_eq!(mws(&r)["repeat"], "read_first");
    assert_eq!(entries(&l), 0);
}

/// #449 finish line 3: the direct path goes through the planner's version
/// check. Every safe kind in the op table is `additive` today, so none needs
/// `if_version` (`version_required` waits for a `reject_if_stale` kind, #519);
/// `timemark.add`, with or without a version, is refused before any effect.
#[test]
fn regression_449_the_direct_path_plans_first_and_timemark_has_no_effect() {
    let (mut l, _d) = lane("version-required");
    let f = facts();
    let r = run(
        &mut l,
        "agent-1",
        &f,
        json!({ "ops": [{ "op": "timemark.add", "target": "rd-4", "args": { "label": "step_one" } }],
                "idempotency_key": "key-00000001" }),
    );
    assert!(r.is_error);
    assert_eq!(code(&r), "not_in_this_phase");
    assert_eq!(entries(&l), 0);
    // With the version the call is planned, and only then refused for this
    // phase (timemark.add has no effect yet).
    let r = run(
        &mut l,
        "agent-1",
        &f,
        json!({ "ops": [{ "op": "timemark.add", "target": "rd-4", "args": { "label": "step_one" },
                          "if_version": "v:0123456789abcdef" }],
                "idempotency_key": "key-00000001" }),
    );
    assert_eq!(code(&r), "not_in_this_phase");
}

#[test]
fn a_plan_whose_bound_state_changed_is_refused_at_commit() {
    let (mut l, _d) = lane("stale-plan");
    let mut f = facts();
    f.tripped = true;
    let p = plan(&mut l, &me(), &f, &[req("hold.acquire", "dmm1")]);
    // The latch state a plan is bound to moved on: its digest no longer holds.
    f.tripped = false;
    let r = run(
        &mut l,
        "agent-1",
        &f,
        json!({ "plan_id": p.id(), "idempotency_key": "key-00000001" }),
    );
    assert!(r.is_error);
    assert_eq!(code(&r), "version_conflict");
    assert_eq!(mws(&r)["repeat"], "read_first");
    assert!(l.holds().list().is_empty());
    assert_eq!(entries(&l), 0);
}

#[test]
fn a_plan_whose_hold_was_taken_by_another_is_refused_at_commit() {
    let (mut l, _d) = lane("hold-taken");
    let f = facts();
    let p = plan(&mut l, &me(), &f, &[req("hold.acquire", "dmm1")]);
    let r = run(
        &mut l,
        "agent-2",
        &f,
        one("hold.acquire", "dmm1", "key-00000009"),
    );
    assert_eq!(mws(&r)["outcome"], "applied");
    let r = run(
        &mut l,
        "agent-1",
        &f,
        json!({ "plan_id": p.id(), "idempotency_key": "key-00000001" }),
    );
    assert!(r.is_error);
    assert_eq!(code(&r), "held");
    assert_eq!(l.holds().list().len(), 1);
}

#[test]
fn a_plan_of_another_principal_or_a_missing_one_is_no_such_plan() {
    let (mut l, _d) = lane("no-plan");
    let f = facts();
    let p = plan(&mut l, &me(), &f, &[req("hold.acquire", "dmm1")]);
    let r = run(
        &mut l,
        "agent-2",
        &f,
        json!({ "plan_id": p.id(), "idempotency_key": "key-00000001" }),
    );
    assert_eq!(code(&r), "no_such_plan");
    let r = run(
        &mut l,
        "agent-1",
        &f,
        json!({ "plan_id": "pl-99", "idempotency_key": "key-00000002" }),
    );
    assert_eq!(code(&r), "no_such_plan");
    // The owner's plan is still there.
    assert_eq!(l.planner.live(), 1);
}

#[test]
fn regression_449_if_the_journal_cannot_be_written_nothing_happens() {
    let (mut l, _d) = lane("journal-down");
    let f = facts();
    l.journal.as_mut().unwrap().fail_next(FailAt::HalfLine);
    let r = run(
        &mut l,
        "agent-1",
        &f,
        one("hold.acquire", "dmm1", "key-00000001"),
    );
    assert!(r.is_error);
    assert_eq!(code(&r), "journal_unavailable");
    assert!(l.holds().list().is_empty(), "no effect without an intent");
    // The journal is poisoned: every later call is refused the same way.
    let r = run(
        &mut l,
        "agent-1",
        &f,
        one("hold.acquire", "dmm1", "key-00000002"),
    );
    assert_eq!(code(&r), "journal_unavailable");
    assert!(l.holds().list().is_empty());
}

#[test]
fn with_no_journal_installed_every_call_is_refused() {
    let mut l = Rig {
        lane: SafeLane::new(),
        planner: Planner::new(0),
        journal: None,
        ids: JobIds::new(),
    };
    let f = facts();
    let r = run(
        &mut l,
        "agent-1",
        &f,
        one("hold.acquire", "dmm1", "key-00000001"),
    );
    assert_eq!(code(&r), "journal_unavailable");
    assert!(l.holds().list().is_empty());
}

#[test]
fn a_failed_note_rolls_the_hold_back_and_the_receipt_says_so() {
    let (mut l, _d) = lane("note-full");
    let f = facts();
    let mut note = req("note.add", "bench");
    note.args.insert("text".into(), json!("x"));
    let p = plan(&mut l, &me(), &f, &[req("hold.acquire", "dmm1"), note]);
    for _ in 0..MAX_NOTES {
        l.lane.notes.add(&me(), "filler", false).unwrap();
    }
    let r = run(
        &mut l,
        "agent-1",
        &f,
        json!({ "plan_id": p.id(), "idempotency_key": "key-00000001" }),
    );
    assert!(!r.is_error);
    assert_eq!(mws(&r)["outcome"], "not_applied");
    assert_eq!(mws(&r)["repeat"], "read_first");
    assert_eq!(mws(&r)["items"][0]["code"], "rolled_back");
    assert!(l.holds().list().is_empty());
    assert_eq!(l.notes().notes().len(), MAX_NOTES);
    let last = l.journal().unwrap().entries().last().unwrap();
    assert!(matches!(
        &last.body,
        Body::Outcome { outcome: JOutcome::NotApplied, code: Some(c), .. } if c.as_str() == "rolled_back"
    ));
}

#[test]
fn holds_are_principal_bound_and_released_by_their_holder_only() {
    let (mut l, _d) = lane("holds");
    let f = facts();
    let r = run(
        &mut l,
        "agent-1",
        &f,
        one("hold.acquire", "dmm1", "key-00000001"),
    );
    let id = mws(&r)["items"][0]["id"].as_str().unwrap().to_owned();
    // Another principal can neither take the instrument nor release the hold.
    let r = run(
        &mut l,
        "agent-2",
        &f,
        one("hold.acquire", "dmm1", "key-00000002"),
    );
    assert_eq!(code(&r), "held");
    let r = run(
        &mut l,
        "agent-2",
        &f,
        one("hold.release", &id, "key-00000003"),
    );
    assert_eq!(code(&r), "no_such_hold");
    assert_eq!(l.holds().list().len(), 1);
    // The holder releases it; its id is not reused by the next hold.
    let r = run(
        &mut l,
        "agent-1",
        &f,
        one("hold.release", &id, "key-00000004"),
    );
    assert_eq!(mws(&r)["outcome"], "applied");
    assert!(l.holds().list().is_empty());
    let r = run(
        &mut l,
        "agent-2",
        &f,
        one("hold.acquire", "dmm1", "key-00000005"),
    );
    assert_eq!(mws(&r)["items"][0]["id"], "hd-2");
}

#[test]
fn timemark_add_is_refused_before_any_effect_and_the_plan_is_kept() {
    let (mut l, _d) = lane("timemark");
    let f = facts();
    let mut mark = req("timemark.add", "rd-4");
    mark.args.insert("label".into(), json!("step_one"));
    mark.if_version = Some("v:0123456789abcdef".into());
    let direct = json!({ "ops": [{ "op": "timemark.add", "target": "rd-4", "args": { "label": "step_one" },
                                  "if_version": "v:0123456789abcdef" }],
                         "idempotency_key": "key-00000001" });
    let r = run(&mut l, "agent-1", &f, direct);
    assert!(r.is_error);
    assert_eq!(code(&r), "not_in_this_phase");
    let p = plan(&mut l, &me(), &f, &[req("hold.acquire", "dmm1"), mark]);
    let r = run(
        &mut l,
        "agent-1",
        &f,
        json!({ "plan_id": p.id(), "idempotency_key": "key-00000002" }),
    );
    assert_eq!(code(&r), "not_in_this_phase");
    assert!(l.holds().list().is_empty(), "the hold step did not run");
    assert_eq!(entries(&l), 0);
    assert_eq!(l.planner.live(), 1, "the plan is not used up");
}

#[test]
fn invoke_safe_is_listed_with_its_arguments_and_served_through_the_bench() {
    use crate::latch::HostLatch;
    use crate::sim::SimWorld;
    use crate::tools::{self, Bench};
    use sawbones_mcp::store::Store;

    let list = tools::list();
    let tool = list["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == "invoke_safe")
        .expect("invoke_safe is listed");
    let props = &tool["inputSchema"]["properties"];
    assert!(props.get("plan_id").is_some());
    assert!(props.get("ops").is_some());
    assert_eq!(tool["inputSchema"]["required"], json!(["idempotency_key"]));
    assert_eq!(tool["inputSchema"]["additionalProperties"], false);
    assert_eq!(tool["annotations"]["readOnlyHint"], false);

    let dir = scratch("through-bench");
    let mut bench = Bench::sim(SimWorld::new().unwrap()).unwrap();
    let id = bench.host().slots()[0].id().as_str().to_owned();
    let mut latch = HostLatch::new();
    let mut store = Store::default();
    let args = one("hold.acquire", &id, "key-00000001");
    // No journal yet: nothing happens.
    let r = bench.call_tool_result_as(
        "agent-1",
        &mut latch,
        &mut store,
        "invoke_safe",
        args.clone(),
    );
    assert!(r.is_error, "{}", r.text);
    assert!(r.text.contains("journal_unavailable"), "{}", r.text);
    bench.set_journal(Ok(Journal::open(&dir, current_uid()).unwrap()));
    let r = bench.call_tool_result_as(
        "agent-1",
        &mut latch,
        &mut store,
        "invoke_safe",
        args.clone(),
    );
    assert!(!r.is_error, "{}", r.text);
    assert!(r.text.starts_with("Applied: 1 step landed"), "{}", r.text);
    assert_eq!(bench.safe_lane().holds().list().len(), 1);
    let again = bench.call_tool_result_as("agent-1", &mut latch, &mut store, "invoke_safe", args);
    assert!(again.text.contains("\"replayed\":true"), "{}", again.text);
    assert_eq!(bench.safe_lane().holds().list().len(), 1);
}

// ---------------------------------------------------------------------------
// operator.request (#450)
// ---------------------------------------------------------------------------

fn node_facts() -> Facts {
    let mut f = facts();
    f.nodes.insert(
        "rail_5v".into(),
        operator::NodeInfo {
            source: "meter/volts_dc".into(),
            noise_floor: "0.010".into(),
            hand_held: true,
            stimulus: operator::Stimulus::No,
        },
    );
    // A fresh reading with the probe on nothing.
    f.seen = Some(operator::Seen {
        fresh: true,
        value: Some("0.002".into()),
        received_ns: Some(999_000_000_000),
    });
    f
}

fn request_args() -> Value {
    json!({
        "instruction": "probe_on",
        "expect": {"source": "meter/volts_dc", "cmp": "between", "low": "4.75", "high": "5.25"},
        "timeout_s": 120
    })
}

fn request(target: &str, args: Value, key: &str) -> Value {
    json!({
        "ops": [{ "op": "operator.request", "target": target, "args": args }],
        "idempotency_key": key,
    })
}

#[test]
fn an_operator_request_starts_a_job_and_the_reply_carries_the_hosts_instruction() {
    let (mut l, _d) = lane("op-start");
    let f = node_facts();
    let r = run(
        &mut l,
        "agent-1",
        &f,
        request("rail_5v", request_args(), "key-00000001"),
    );
    assert!(!r.is_error, "{}", r.line);
    assert_eq!(mws(&r)["outcome"], "applied");
    assert_eq!(mws(&r)["object"]["type"], "job");
    assert_eq!(mws(&r)["object"]["id"], "job-1");
    assert_eq!(mws(&r)["changed"][0], "/jobs/job-1");
    assert!(
        r.line.contains(
            "Ask the person at the bench: Put a probe on rail_5v. It is done when meter/volts_dc reads from 4.75 to 5.25."
        ),
        "{}",
        r.line
    );
    let jobs = l.lane.jobs().jobs();
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].id, "job-1");
    assert_eq!(jobs[0].state, operator::JobState::Waiting);
    // Journaled like any change: intent, marker, proof, outcome.
    assert!(entries(&l) >= 3);
}

#[test]
fn regression_450_a_request_for_a_node_the_signed_configuration_lacks_is_refused() {
    let (mut l, _d) = lane("op-no-node");
    let f = node_facts();
    let r = run(
        &mut l,
        "agent-1",
        &f,
        request("rail_99v", request_args(), "key-00000001"),
    );
    assert!(r.is_error);
    assert_eq!(code(&r), "no_such_node");
    assert!(l.lane.jobs().jobs().is_empty());
    assert_eq!(entries(&l), 0, "no intent was journaled");
}

#[test]
fn regression_450_a_source_the_node_does_not_have_is_refused() {
    let (mut l, _d) = lane("op-other-source");
    let f = node_facts();
    let mut a = request_args();
    a["expect"]["source"] = json!("meter/ohms");
    let r = run(&mut l, "agent-1", &f, request("rail_5v", a, "key-00000001"));
    assert!(r.is_error);
    assert_eq!(code(&r), "source_not_on_node");
}

#[test]
fn regression_450_a_band_that_reaches_zero_or_the_noise_floor_is_refused() {
    let (mut l, _d) = lane("op-noise");
    let f = node_facts();
    for (i, (low, high)) in [("0", "5"), ("-1", "1"), ("0.005", "5"), ("0.010", "5")]
        .into_iter()
        .enumerate()
    {
        let mut a = request_args();
        a["expect"]["low"] = json!(low);
        a["expect"]["high"] = json!(high);
        let key = format!("key-0000000{i}");
        let r = run(&mut l, "agent-1", &f, request("rail_5v", a, &key));
        assert!(r.is_error, "{low} {high}");
        assert_eq!(code(&r), "band_reaches_noise", "{low} {high}");
    }
    assert!(l.lane.jobs().jobs().is_empty());
}

#[test]
fn regression_450_no_request_while_the_meter_is_or_may_be_on_a_stimulus_function() {
    for stimulus in [operator::Stimulus::Applied, operator::Stimulus::Unknown] {
        let (mut l, _d) = lane("op-stimulus");
        let mut f = node_facts();
        f.nodes.get_mut("rail_5v").unwrap().stimulus = stimulus;
        let r = run(
            &mut l,
            "agent-1",
            &f,
            request("rail_5v", request_args(), "key-00000001"),
        );
        assert!(r.is_error);
        assert_eq!(code(&r), "not_permitted");
        assert!(l.lane.jobs().jobs().is_empty());
    }
}

#[test]
fn regression_450_anything_outside_the_closed_vocabulary_is_refused_before_any_job() {
    let (mut l, _d) = lane("op-vocab");
    let f = node_facts();
    let mut a = request_args();
    a["instruction"] = json!("set_supply_20v");
    let r = run(&mut l, "agent-1", &f, request("rail_5v", a, "key-00000001"));
    assert_eq!(code(&r), "not_in_vocabulary");
    let mut a = request_args();
    a["timeout_s"] = json!(601);
    let r = run(&mut l, "agent-1", &f, request("rail_5v", a, "key-00000002"));
    assert_eq!(code(&r), "timeout_out_of_range");
    let mut a = request_args();
    a["expect"]["low"] = json!(4.75);
    let r = run(&mut l, "agent-1", &f, request("rail_5v", a, "key-00000003"));
    assert_eq!(code(&r), "bad_decimal");
    assert!(l.lane.jobs().jobs().is_empty());
}

#[test]
fn a_replayed_operator_request_makes_no_second_job() {
    let (mut l, _d) = lane("op-replay");
    let f = node_facts();
    let args = request("rail_5v", request_args(), "key-00000001");
    let first = run(&mut l, "agent-1", &f, args.clone());
    assert_eq!(mws(&first)["outcome"], "applied");
    let again = run(&mut l, "agent-1", &f, args);
    assert_eq!(mws(&again)["replayed"], true);
    assert_eq!(l.lane.jobs().jobs().len(), 1);
}

#[test]
fn an_operator_request_overtaken_by_a_failed_note_is_cancelled_with_the_plan() {
    let (mut l, _d) = lane("op-rollback");
    let f = node_facts();
    let mut op = req("operator.request", "rail_5v");
    op.args = request_args().as_object().unwrap().clone();
    let mut note = req("note.add", "bench");
    note.args.insert("text".into(), json!("x"));
    let p = plan(&mut l, &me(), &f, &[op, note]);
    for _ in 0..MAX_NOTES {
        l.lane.notes.add(&me(), "filler", false).unwrap();
    }
    let r = run(
        &mut l,
        "agent-1",
        &f,
        json!({ "plan_id": p.id(), "idempotency_key": "key-00000001" }),
    );
    assert_eq!(mws(&r)["outcome"], "not_applied");
    assert_eq!(mws(&r)["items"][0]["code"], "rolled_back");
    let jobs = l.lane.jobs().jobs();
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].state, operator::JobState::Cancelled);
    assert_eq!(l.lane.jobs().live(), 0);
}
