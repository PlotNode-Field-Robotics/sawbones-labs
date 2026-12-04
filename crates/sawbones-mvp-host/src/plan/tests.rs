//! Unit tests of the planner over a synthetic bench view. Every value is
//! synthetic.

use std::collections::BTreeMap;

use super::*;

#[derive(Default)]
struct View {
    tripped: bool,
    instruments: BTreeMap<String, String>,
    handles: BTreeMap<String, String>,
    holds: Vec<HoldInfo>,
    unknown: Vec<String>,
    settled: BTreeMap<String, u64>,
}

impl BenchView for View {
    fn latch_clear(&self, _: &Principal) -> bool {
        !self.tripped
    }
    fn instrument_version(&self, id: &str) -> Option<String> {
        self.instruments.get(id).cloned()
    }
    fn handle_version(&self, _: &Principal, handle: &str) -> Option<String> {
        self.handles.get(handle).cloned()
    }
    fn hold_on(&self, instrument: &str) -> Option<HoldInfo> {
        self.holds
            .iter()
            .find(|h| h.instrument == instrument)
            .cloned()
    }
    fn hold(&self, id: &str) -> Option<HoldInfo> {
        self.holds.iter().find(|h| h.id == id).cloned()
    }
    fn outcome_unknown(&self, target: &str) -> bool {
        self.unknown.iter().any(|t| t == target)
    }
    fn last_settled(&self, target: &str) -> u64 {
        self.settled.get(target).copied().unwrap_or(0)
    }
}

fn bench() -> View {
    let mut v = View::default();
    v.instruments.insert("dmm1".into(), "v:8f2c".into());
    v.handles.insert("rd-4".into(), "v:11aa".into());
    v
}

fn me() -> Principal {
    Principal::new("agent-1").unwrap()
}

fn op(kind: &str, target: &str, args: Value) -> OpRequest {
    OpRequest {
        op: kind.into(),
        target: target.into(),
        args: args.as_object().cloned().unwrap_or_default(),
        if_version: None,
    }
}

fn note(text: &str) -> OpRequest {
    op("note.add", "bench", serde_json::json!({ "text": text }))
}

fn hold(target: &str) -> OpRequest {
    op("hold.acquire", target, serde_json::json!({}))
}

#[test]
fn a_valid_list_gets_a_plan_with_records_staged_last() {
    let mut p = Planner::new();
    let v = bench();
    let plan = p
        .plan(
            &me(),
            &[note("before the change"), hold("dmm1")],
            None,
            &v,
            0,
        )
        .unwrap();
    assert_eq!(plan.id(), "pl-1");
    assert_eq!(plan.guarantee, Guarantee::AllOrNothing);
    assert_eq!(plan.lane, Lane::Safe);
    // The note was first in the list; it runs after the hold.
    assert_eq!(plan.steps[0].kind, Some(OpKind::HoldAcquire));
    assert_eq!(
        plan.steps[0].relies_on,
        Some(("dmm1".into(), "v:8f2c".into()))
    );
    assert_eq!(plan.steps[1].kind, Some(OpKind::NoteAdd));
    assert!(plan.steps[1].staged);
    assert_eq!(plan.expires_ms, PLAN_TTL_MS);
    let call = plan.next_call();
    assert_eq!(call["tool"], "invoke_safe");
    assert_eq!(call["arguments"]["plan_id"], "pl-1");
    assert!(plan.suggested_key.starts_with("p-") && plan.suggested_key.ends_with("-0"));
    assert!(crate::journal::IdemKey::new(&plan.suggested_key).is_ok());
}

#[test]
fn a_stronger_guarantee_meets_a_weaker_floor_and_the_key_names_the_last_settled_entry() {
    let mut p = Planner::new();
    let plan = p
        .plan(
            &me(),
            &[note("first"), hold("dmm1")],
            Some(Guarantee::OrderedStop),
            &bench(),
            0,
        )
        .unwrap();
    // A stronger guarantee meets a weaker floor.
    assert_eq!(plan.guarantee, Guarantee::AllOrNothing);
    let mut v = bench();
    v.settled.insert("dmm1".into(), 41);
    let plan = p.plan(&me(), &[hold("dmm1")], None, &v, 0).unwrap();
    assert!(plan.suggested_key.ends_with("-41"));
}

#[test]
fn a_floor_of_compensated_is_met_by_all_or_nothing() {
    let mut p = Planner::new();
    let plan = p
        .plan(
            &me(),
            &[hold("dmm1")],
            Some(Guarantee::Compensated),
            &bench(),
            0,
        )
        .unwrap();
    assert_eq!(plan.guarantee, Guarantee::AllOrNothing);
}

#[test]
fn any_refused_step_means_no_plan_id_and_every_step_says_why() {
    let mut p = Planner::new();
    let r = p
        .plan(
            &me(),
            &[
                hold("dmm1"),
                op("rail.set", "rail-a", serde_json::json!({})),
                op(
                    "note.add",
                    "bench",
                    serde_json::json!({ "text": "x", "extra": 1 }),
                ),
            ],
            None,
            &bench(),
            0,
        )
        .unwrap_err();
    let PlanRefusal::Steps(steps) = &r else {
        panic!("{r:?}")
    };
    assert_eq!(steps[0].verdict, StepVerdict::WouldApply);
    assert!(matches!(
        steps[1].verdict,
        StepVerdict::Refused {
            code: "not_in_vocabulary",
            ..
        }
    ));
    assert!(matches!(
        steps[2].verdict,
        StepVerdict::Refused {
            code: "invalid_arguments",
            ..
        }
    ));
    assert_eq!(r.code(), "not_in_vocabulary");
    assert_eq!(p.live(), 0);
}

#[test]
fn targets_holds_versions_and_unknown_outcomes_are_checked() {
    let them = Principal::new("agent-2").unwrap();
    let mut v = bench();
    v.instruments.insert("dmm2".into(), "v:0001".into());
    v.holds.push(HoldInfo {
        id: "hd-3".into(),
        instrument: "dmm2".into(),
        principal: them.clone(),
    });
    v.unknown.push("dmm1".into());
    let mut p = Planner::new();
    let code = |p: &mut Planner, o: OpRequest| p.plan(&me(), &[o], None, &v, 0).unwrap_err().code();
    assert_eq!(code(&mut p, hold("dmm1")), "outcome_unknown");
    assert_eq!(code(&mut p, hold("dmm2")), "held");
    assert_eq!(code(&mut p, hold("nope")), "no_such_instrument");
    assert_eq!(
        code(&mut p, op("hold.release", "hd-3", serde_json::json!({}))),
        "not_permitted"
    );
    assert_eq!(
        code(&mut p, op("hold.release", "hd-9", serde_json::json!({}))),
        "no_such_hold"
    );
    assert_eq!(
        code(
            &mut p,
            op(
                "timemark.add",
                "rd-9",
                serde_json::json!({ "label": "start" })
            )
        ),
        "no_such_handle"
    );
    assert_eq!(
        code(
            &mut p,
            op(
                "timemark.add",
                "rd-04",
                serde_json::json!({ "label": "start" })
            )
        ),
        "bad_handle"
    );
    assert_eq!(
        code(
            &mut p,
            op("note.add", "dmm2", serde_json::json!({ "text": "x" }))
        ),
        "invalid_arguments"
    );
    assert_eq!(code(&mut p, note("bell\u{7}")), "invalid_arguments");
    assert_eq!(
        code(&mut p, note(&"n".repeat(MAX_NOTE_BYTES + 1))),
        "invalid_arguments"
    );
    let mut stale = op(
        "timemark.add",
        "rd-4",
        serde_json::json!({ "label": "start" }),
    );
    stale.if_version = Some("v:dead".into());
    assert_eq!(code(&mut p, stale), "version_conflict");
    let mut versionless = note("x");
    versionless.if_version = Some("v:1".into());
    assert_eq!(code(&mut p, versionless), "invalid_arguments");
    // The same op by the holder is a no-op, and still gets a plan.
    let plan = p.plan(&them, &[hold("dmm2")], None, &v, 0).unwrap();
    assert_eq!(plan.steps[0].verdict, StepVerdict::NoOp);
}

#[test]
fn a_list_is_one_to_64_operations() {
    let mut p = Planner::new();
    assert_eq!(
        p.plan(&me(), &[], None, &bench(), 0).unwrap_err().code(),
        "invalid_arguments"
    );
    let many: Vec<OpRequest> = (0..=MAX_STEPS).map(|_| note("x")).collect();
    assert_eq!(
        p.plan(&me(), &many, None, &bench(), 0).unwrap_err().code(),
        "invalid_arguments"
    );
}

#[test]
fn a_plan_is_single_use_bound_to_its_principal_and_expires() {
    let mut p = Planner::new();
    let v = bench();
    let them = Principal::new("agent-2").unwrap();
    let a = p.plan(&me(), &[hold("dmm1")], None, &v, 1_000).unwrap();
    assert_eq!(
        p.take(&a.id(), &them, 1_000).unwrap_err(),
        TakeError::NotYours
    );
    assert_eq!(TakeError::NotYours.code(), "no_such_plan");
    assert!(p.peek(&a.id(), &me(), 1_000).is_some());
    assert!(p.peek(&a.id(), &them, 1_000).is_none());
    assert_eq!(p.take(&a.id(), &me(), 1_000).unwrap(), a);
    assert_eq!(
        p.take(&a.id(), &me(), 1_000).unwrap_err(),
        TakeError::NoSuchPlan
    );
    let b = p.plan(&me(), &[hold("dmm1")], None, &v, 1_000).unwrap();
    assert_eq!(b.id(), "pl-2", "ids are never reused");
    assert_eq!(
        p.take(&b.id(), &me(), 1_000 + PLAN_TTL_MS).unwrap_err(),
        TakeError::Expired
    );
    for bad in ["pl-0", "pl-", "pl-01", "rd-2", "pl-2x"] {
        assert_eq!(
            p.take(bad, &me(), 0).unwrap_err(),
            TakeError::NoSuchPlan,
            "{bad}"
        );
    }
}

#[test]
fn a_principal_holds_a_bounded_number_of_live_plans() {
    let mut p = Planner::new();
    let v = bench();
    for _ in 0..MAX_PLANS_PER_PRINCIPAL {
        p.plan(&me(), &[note("x")], None, &v, 0).unwrap();
    }
    assert_eq!(
        p.plan(&me(), &[note("x")], None, &v, 0).unwrap_err().code(),
        "too_many_plans"
    );
    // Another principal is not held back, and expired plans make room.
    let them = Principal::new("agent-2").unwrap();
    assert!(p.plan(&them, &[note("x")], None, &v, 0).is_ok());
    assert!(p.plan(&me(), &[note("x")], None, &v, PLAN_TTL_MS).is_ok());
}

#[test]
fn the_digest_covers_steps_versions_guarantee_and_principal() {
    let mut p = Planner::new();
    let v = bench();
    let d = |p: &mut Planner, who: &Principal, ops: &[OpRequest], v: &View| {
        p.plan(who, ops, None, v, 0).unwrap().digest
    };
    let base = d(&mut p, &me(), &[hold("dmm1"), note("a")], &v);
    assert_eq!(
        base,
        d(&mut p, &me(), &[hold("dmm1"), note("a")], &v),
        "deterministic"
    );
    assert_ne!(base, d(&mut p, &me(), &[hold("dmm1"), note("b")], &v));
    assert_ne!(
        base,
        d(
            &mut p,
            &Principal::new("agent-2").unwrap(),
            &[hold("dmm1"), note("a")],
            &v
        )
    );
    let mut moved = bench();
    moved.instruments.insert("dmm1".into(), "v:9999".into());
    assert_ne!(base, d(&mut p, &me(), &[hold("dmm1"), note("a")], &moved));
    // The staged order is what is digested: list order of a record and a
    // hold does not change what runs.
    assert_eq!(base, d(&mut p, &me(), &[note("a"), hold("dmm1")], &v));
}
