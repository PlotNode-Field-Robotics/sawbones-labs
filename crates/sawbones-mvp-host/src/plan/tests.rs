//! Unit tests of the planner over a synthetic bench view. Every value is
//! synthetic.

use std::collections::BTreeMap;

use super::*;

#[derive(Default)]
struct View {
    tripped: bool,
    latch_turn: u64,
    instruments: Vec<String>,
    handles: BTreeMap<String, String>,
    holds: Vec<HoldInfo>,
    unknown: Vec<String>,
    settled: BTreeMap<String, u64>,
}

impl BenchView for View {
    fn latch_clear(&self, _: &Principal) -> bool {
        !self.tripped
    }
    fn latch_stamp(&self, _: &Principal) -> LatchStamp {
        LatchStamp {
            clear: !self.tripped,
            by: if self.tripped {
                "device_input"
            } else {
                "clear"
            },
            turn: self.latch_turn,
        }
    }
    fn instrument_enrolled(&self, id: &str) -> bool {
        self.instruments.iter().any(|i| i == id)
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
    v.instruments.push("dmm1".into());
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
    let mut p = Planner::new(0);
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
    // A hold relies on no reading version, but on the hold fact: nobody
    // holds dmm1 now (#501).
    assert_eq!(
        plan.steps[0].relies_on,
        Some(("dmm1".into(), "hold:none".into()))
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
    let mut p = Planner::new(0);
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
fn regression_501_a_floor_of_compensated_is_refused_even_when_all_or_nothing_is_possible() {
    let mut p = Planner::new(0);
    let r = p
        .plan(
            &me(),
            &[hold("dmm1")],
            Some(Guarantee::Compensated),
            &bench(),
            0,
        )
        .unwrap_err();
    assert_eq!(r.code(), "guarantee_unavailable");
    assert!(matches!(
        r,
        PlanRefusal::Guarantee {
            strongest: Guarantee::AllOrNothing,
            ..
        }
    ));
    assert_eq!(p.live(), 0, "no plan id was made");
}

#[test]
fn any_refused_step_means_no_plan_id_and_every_step_says_why() {
    let mut p = Planner::new(0);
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
    v.instruments.push("dmm2".into());
    v.holds.push(HoldInfo {
        id: "hd-3".into(),
        instrument: "dmm2".into(),
        principal: them.clone(),
    });
    v.unknown.push("dmm1".into());
    let mut p = Planner::new(0);
    let code = |p: &mut Planner, o: OpRequest| p.plan(&me(), &[o], None, &v, 0).unwrap_err().code();
    assert_eq!(code(&mut p, hold("dmm1")), "outcome_unknown");
    assert_eq!(code(&mut p, hold("dmm2")), "held");
    assert_eq!(code(&mut p, hold("nope")), "no_such_instrument");
    assert_eq!(
        code(&mut p, op("hold.release", "hd-3", serde_json::json!({}))),
        "no_such_hold"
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
    let mut p = Planner::new(0);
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
    let mut p = Planner::new(0);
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
    for bad in ["pl-0", "pl-", "pl-01", "rd-2", "pl-2x", "pl-+2"] {
        assert_eq!(
            p.take(bad, &me(), 0).unwrap_err(),
            TakeError::NoSuchPlan,
            "{bad}"
        );
    }
}

#[test]
fn a_principal_holds_a_bounded_number_of_live_plans() {
    let mut p = Planner::new(0);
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
    let mut p = Planner::new(0);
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
    // A relied-on version is in the digest.
    let mark = op(
        "timemark.add",
        "rd-4",
        serde_json::json!({ "label": "start" }),
    );
    let before = d(&mut p, &me(), std::slice::from_ref(&mark), &v);
    assert_eq!(
        p.plan(&me(), std::slice::from_ref(&mark), None, &v, 0)
            .unwrap()
            .steps[0]
            .relies_on,
        Some(("rd-4".into(), "v:11aa".into()))
    );
    let mut moved = bench();
    moved.handles.insert("rd-4".into(), "v:9999".into());
    assert_ne!(before, d(&mut p, &me(), &[mark], &moved));
    // The staged order is what is digested: list order of a record and a
    // hold does not change what runs.
    assert_eq!(base, d(&mut p, &me(), &[note("a"), hold("dmm1")], &v));
}

#[test]
fn two_hold_steps_on_one_instrument_are_refused() {
    let mut v = bench();
    v.holds.push(HoldInfo {
        id: "hd-3".into(),
        instrument: "dmm1".into(),
        principal: me(),
    });
    let mut p = Planner::new(0);
    let release = op("hold.release", "hd-3", serde_json::json!({}));
    for list in [
        vec![release.clone(), hold("dmm1")],
        vec![release.clone(), release.clone()],
        vec![hold("dmm1"), hold("dmm1")],
    ] {
        let r = p.plan(&me(), &list, None, &v, 0).unwrap_err();
        assert_eq!(r.code(), "conflicting_steps", "{list:?}");
    }
}

#[test]
fn a_release_can_only_be_compensated_so_its_plan_is_ordered_stop() {
    let mut v = bench();
    v.holds.push(HoldInfo {
        id: "hd-3".into(),
        instrument: "dmm1".into(),
        principal: me(),
    });
    let mut p = Planner::new(0);
    let list = [
        note("done"),
        op("hold.release", "hd-3", serde_json::json!({})),
    ];
    let plan = p.plan(&me(), &list, None, &v, 0).unwrap();
    assert_eq!(plan.guarantee, Guarantee::OrderedStop);
    // In the caller's order, nothing staged.
    assert_eq!(plan.steps[0].kind, Some(OpKind::NoteAdd));
    assert!(!plan.steps[0].staged);
    let r = p
        .plan(&me(), &list, Some(Guarantee::AllOrNothing), &v, 0)
        .unwrap_err();
    assert_eq!(r.code(), "guarantee_unavailable");
    assert!(matches!(
        r,
        PlanRefusal::Guarantee {
            strongest: Guarantee::OrderedStop,
            ..
        }
    ));
}

#[test]
fn ids_of_a_new_run_start_above_the_last_run() {
    let v = bench();
    let mut first = Planner::new(MAX_PLANS_PER_RUN + 1);
    let a = first.plan(&me(), &[note("x")], None, &v, 0).unwrap();
    let mut second = Planner::new(2 * (MAX_PLANS_PER_RUN + 1));
    let b = second.plan(&me(), &[note("x")], None, &v, 0).unwrap();
    assert_ne!(a.id(), b.id());
    // A plan id kept from before a restart is unknown afterwards.
    assert_eq!(
        second.take(&a.id(), &me(), 0).unwrap_err(),
        TakeError::NoSuchPlan
    );
    assert!(second.peek(&b.id(), &me(), 0).is_some());
}

#[test]
fn the_first_id_of_a_run_is_set_by_the_boot_count_or_a_random_start() {
    let span = MAX_PLANS_PER_RUN + 1;
    // A kept, non-negative boot count: count times the span.
    assert_eq!(first_after(1, true, 77), span);
    assert_eq!(first_after(5, true, 77), 5 * span);
    // Not kept, or negative (the random fallback epoch): the random start.
    assert_eq!(first_after(5, false, 77), 77 * span);
    assert_eq!(first_after(i64::MIN | 9, true, 77), 77 * span);
    // Runs never overlap: run N's ids stay below run N+1's first id.
    assert!(first_after(1, true, 0) + MAX_PLANS_PER_RUN < first_after(2, true, 0) + 1);
    // The largest random start still fits an id `plan_number` accepts.
    let top = first_after(0, false, u64::MAX) + MAX_PLANS_PER_RUN;
    assert!(top.to_string().len() <= 18);
}

fn step_codes(r: PlanRefusal) -> Vec<Option<&'static str>> {
    let PlanRefusal::Steps(steps) = r else {
        panic!("not a step refusal");
    };
    steps
        .iter()
        .map(|s| match s.verdict {
            StepVerdict::Refused { code, .. } => Some(code),
            _ => None,
        })
        .collect()
}

#[test]
fn regression_448_conflict_check_does_not_reveal_foreign_holds() {
    let them = Principal::new("agent-2").unwrap();
    let mut v = bench();
    v.holds.push(HoldInfo {
        id: "hd-5".into(),
        instrument: "dmm1".into(),
        principal: them,
    });
    let mut p = Planner::new(0);
    let release = || op("hold.release", "hd-5", serde_json::json!({}));
    // Another principal's hold reads as none in every order: never as a
    // conflict that would name its instrument.
    let r = p
        .plan(&me(), &[hold("dmm1"), release()], None, &v, 0)
        .unwrap_err();
    assert_eq!(step_codes(r), vec![Some("held"), Some("no_such_hold")]);
    let r = p
        .plan(&me(), &[release(), hold("dmm1")], None, &v, 0)
        .unwrap_err();
    assert_eq!(step_codes(r), vec![Some("no_such_hold"), Some("held")]);
    // The caller's own hold still conflicts with a second step on it.
    let mut v = bench();
    v.holds.push(HoldInfo {
        id: "hd-6".into(),
        instrument: "dmm1".into(),
        principal: me(),
    });
    let r = p
        .plan(
            &me(),
            &[
                op("hold.release", "hd-6", serde_json::json!({})),
                hold("dmm1"),
            ],
            None,
            &v,
            0,
        )
        .unwrap_err();
    assert_eq!(step_codes(r)[1], Some("conflicting_steps"));
}

#[test]
fn regression_448_outcome_unknown_does_not_reveal_foreign_ids() {
    let them = Principal::new("agent-2").unwrap();
    let mut v = bench();
    v.holds.push(HoldInfo {
        id: "hd-5".into(),
        instrument: "dmm1".into(),
        principal: them,
    });
    // Another principal has an unsettled change on its hold and on a handle
    // the caller cannot see.
    v.unknown.push("hd-5".into());
    v.unknown.push("rd-77".into());
    let mut p = Planner::new(0);
    let r = p
        .plan(
            &me(),
            &[op("hold.release", "hd-5", serde_json::json!({}))],
            None,
            &v,
            0,
        )
        .unwrap_err();
    assert_eq!(r.code(), "no_such_hold");
    let r = p
        .plan(
            &me(),
            &[op(
                "timemark.add",
                "rd-77",
                serde_json::json!({ "label": "start" }),
            )],
            None,
            &v,
            0,
        )
        .unwrap_err();
    assert_eq!(r.code(), "no_such_handle");
    // A target the caller can see still answers outcome_unknown.
    v.unknown.push("dmm1".into());
    let r = p.plan(&me(), &[hold("dmm1")], None, &v, 0).unwrap_err();
    assert_eq!(r.code(), "held");
    v.holds.clear();
    let r = p.plan(&me(), &[hold("dmm1")], None, &v, 0).unwrap_err();
    assert_eq!(r.code(), "outcome_unknown");
}

#[test]
fn regression_501_a_refusal_keeps_every_steps_verdict() {
    let mut p = Planner::new(0);
    let r = p
        .plan(&me(), &[hold("dmm1"), hold("nope")], None, &bench(), 0)
        .unwrap_err();
    let PlanRefusal::Steps(steps) = &r else {
        panic!("{r:?}")
    };
    assert_eq!(steps.len(), 2);
    assert_eq!(steps[0].verdict, StepVerdict::WouldApply);
    assert!(matches!(
        steps[1].verdict,
        StepVerdict::Refused {
            code: "no_such_instrument",
            ..
        }
    ));
}

#[test]
fn regression_501_the_latch_state_is_bound_into_the_plan_and_its_digest() {
    let mut p = Planner::new(0);
    let mut v = bench();
    let a = p.plan(&me(), &[note("x")], None, &v, 0).unwrap();
    assert_eq!(
        a.latch,
        LatchStamp {
            clear: true,
            by: "clear",
            turn: 0
        }
    );
    // The same list under a latch tripped in another turn is another plan.
    v.tripped = true;
    v.latch_turn = 3;
    let b = p.plan(&me(), &[note("x")], None, &v, 0).unwrap();
    assert!(!b.latch.clear && b.latch.turn == 3);
    assert_ne!(a.digest, b.digest);
    v.latch_turn = 4;
    let c = p.plan(&me(), &[note("x")], None, &v, 0).unwrap();
    assert_ne!(b.digest, c.digest);
}

#[test]
fn regression_501_hold_facts_are_relied_on_and_in_the_digest() {
    let mut p = Planner::new(0);
    let mut v = bench();
    let none = p.plan(&me(), &[hold("dmm1")], None, &v, 0).unwrap();
    assert_eq!(
        none.steps[0].relies_on,
        Some(("dmm1".into(), "hold:none".into()))
    );
    // The caller's own hold appears: the acquire is a no-op relying on it.
    v.holds.push(HoldInfo {
        id: "hd-3".into(),
        instrument: "dmm1".into(),
        principal: me(),
    });
    let own = p.plan(&me(), &[hold("dmm1")], None, &v, 0).unwrap();
    assert_eq!(
        own.steps[0].relies_on,
        Some(("dmm1".into(), "hold:self".into()))
    );
    assert_ne!(none.digest, own.digest);
    // A release relies on the hold id.
    let release = op("hold.release", "hd-3", serde_json::json!({}));
    let rel = p.plan(&me(), &[release], None, &v, 0).unwrap();
    assert_eq!(
        rel.steps[0].relies_on,
        Some(("hd-3".into(), "hold:hd-3".into()))
    );
}

#[test]
fn regression_501_stdio_and_sim_plan_ids_start_above_zero() {
    let span = MAX_PLANS_PER_RUN + 1;
    for _ in 0..8 {
        let start = random_start();
        assert!(start >= span, "{start}");
        assert_eq!(
            start % span,
            0,
            "a multiple of the span: a run's ids never overlap"
        );
    }
    let mut p = Planner::new(random_start());
    let plan = p.plan(&me(), &[note("x")], None, &bench(), 0).unwrap();
    assert_ne!(plan.id(), "pl-1");
}

#[test]
fn regression_489_the_daemon_holds_a_bounded_number_of_live_plans() {
    let mut p = Planner::new(0);
    let v = bench();
    // Fill the table across principals, each under its own cap.
    let mut made = 0;
    let mut i = 0;
    while made < MAX_LIVE_PLANS {
        let who = Principal::new(&format!("agent-{i}")).unwrap();
        for _ in 0..MAX_PLANS_PER_PRINCIPAL.min(MAX_LIVE_PLANS - made) {
            p.plan(&who, &[note("x")], None, &v, 0).unwrap();
            made += 1;
        }
        i += 1;
    }
    assert_eq!(p.live(), MAX_LIVE_PLANS);
    let fresh = Principal::new("agent-fresh").unwrap();
    let e = p.plan(&fresh, &[note("x")], None, &v, 0).unwrap_err();
    assert_eq!(e.code(), "too_many_plans");
    // A plan taken back in the same call (a direct invoke_safe, the check at
    // commit) holds no slot, so a table filled by others never refuses it,
    // and neither does the caller's own full quota.
    let t = p.plan_transient(&fresh, &[note("x")], None, &v, 0).unwrap();
    p.take(&t.id(), &fresh, 0).unwrap();
    let full = Principal::new("agent-0").unwrap();
    let t = p.plan_transient(&full, &[note("x")], None, &v, 0).unwrap();
    p.take(&t.id(), &full, 0).unwrap();
    assert_eq!(p.live(), MAX_LIVE_PLANS);
    // Expiry makes room.
    assert!(p.plan(&fresh, &[note("x")], None, &v, PLAN_TTL_MS).is_ok());
}

#[test]
fn regression_489_the_random_start_has_forty_bits_and_every_id_fits_the_pattern() {
    let span = MAX_PLANS_PER_RUN + 1;
    // More than the 32 bits of before.
    assert!(RANDOM_START_SLOTS > u64::from(u32::MAX));
    let top = first_after(0, false, u64::MAX) + MAX_PLANS_PER_RUN;
    assert!(top < 1_000_000_000_000_000_000, "{top}");
    assert!(top.to_string().len() <= 18);
    assert_eq!(first_after(0, false, RANDOM_START_SLOTS + 3), 3 * span);
    for _ in 0..16 {
        let s = random_start();
        assert!(s >= span && s % span == 0);
        assert!(s + MAX_PLANS_PER_RUN < 1_000_000_000_000_000_000);
    }
    // The id the largest start makes matches the schema's pattern.
    let mut p = Planner::new(first_after(0, false, RANDOM_START_SLOTS - 1) + MAX_PLANS_PER_RUN - 1);
    let id = p.plan(&me(), &[note("x")], None, &bench(), 0).unwrap().id();
    let digits = id.strip_prefix("pl-").unwrap();
    assert!(digits.len() <= 18 && !digits.starts_with('0'), "{id}");
}

#[test]
fn regression_489_an_expired_plan_is_plan_expired_even_after_it_was_pruned() {
    let mut p = Planner::new(0);
    let v = bench();
    let id = p.plan(&me(), &[note("x")], None, &v, 0).unwrap().id();
    // Another plan call after the expiry prunes the first plan from the table.
    let other = Principal::new("agent-2").unwrap();
    p.plan(&other, &[note("y")], None, &v, PLAN_TTL_MS).unwrap();
    assert_eq!(
        p.take(&id, &me(), PLAN_TTL_MS).unwrap_err(),
        TakeError::Expired
    );
    // Another principal still sees nothing of it.
    let id2 = p.plan(&me(), &[note("x")], None, &v, 0).unwrap().id();
    p.plan(&other, &[note("y")], None, &v, 2 * PLAN_TTL_MS)
        .unwrap();
    assert_eq!(
        p.take(&id2, &other, 2 * PLAN_TTL_MS).unwrap_err(),
        TakeError::NoSuchPlan
    );
}
