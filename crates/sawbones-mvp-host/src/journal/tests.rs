//! Unit tests of the intent journal: the chain, torn tails, damage, the head
//! mirror, poisoning, unsettled intents and the fence. Every value is
//! synthetic.

use std::os::unix::fs::PermissionsExt;

use super::*;
use crate::peer::current_uid;

fn scratch(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("saw-journal-{tag}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
    dir
}

fn t(s: i64) -> UtcNanos {
    UtcNanos::from_unix_nanos(s * 1_000_000_000)
}

fn intent(key: &str, steps: usize) -> Intent {
    Intent {
        key: IdemKey::new(key).unwrap(),
        principal: Principal::new("agent-1").unwrap(),
        plan_digest: Digest32([7; 32]),
        guarantee: Guarantee::AllOrNothing,
        steps: (0..steps)
            .map(|i| Step {
                op: OpKind::new("meter.configure").unwrap(),
                target: Target::new(&format!("dmm{i}")).unwrap(),
            })
            .collect(),
        latch: LatchState::Clear,
    }
}

fn open(dir: &Path) -> Journal {
    Journal::open(dir, current_uid()).unwrap()
}

fn journal_bytes(dir: &Path) -> Vec<u8> {
    fs::read(dir.join(JOURNAL_DIR).join(JOURNAL_FILE)).unwrap()
}

fn write_journal(dir: &Path, bytes: &[u8]) {
    fs::write(dir.join(JOURNAL_DIR).join(JOURNAL_FILE), bytes).unwrap();
}

#[test]
fn an_intent_its_effects_and_its_outcome_survive_a_restart() {
    let dir = scratch("roundtrip");
    {
        let mut j = open(&dir);
        let tok = j.record_intent(intent("b-7f3a91c2", 2), t(1)).unwrap();
        assert_eq!(tok.handle(), "jr-1");
        j.record_effect(&tok, 0, Effect::WriteStarted, t(2))
            .unwrap();
        j.record_effect(&tok, 1, Effect::WriteStarted, t(2))
            .unwrap();
        for step in 0..2 {
            j.record_effect(
                &tok,
                step,
                Effect::Proof {
                    verdict: Verdict::VerifiedSelfReported,
                    source: None,
                    age_ms: 40,
                    from: None,
                    to: None,
                },
                t(3),
            )
            .unwrap();
        }
        let out = j.record_outcome(tok, Outcome::Applied, None, t(4)).unwrap();
        assert_eq!(out, 6);
        assert!(j.unsettled().is_empty());
    }
    let j = open(&dir);
    assert_eq!(j.entries().len(), 6);
    assert_eq!(j.get(6).unwrap().handle(), "jr-6");
    assert!(matches!(
        j.get(6).unwrap().body,
        Body::Outcome {
            intent: 1,
            outcome: Outcome::Applied,
            settlement: Settlement::Live,
            ..
        }
    ));
    assert!(j.unsettled().is_empty());
    assert_eq!(j.stats().torn_bytes, 0);
    assert!(!j.stats().mirror_lagged);
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn an_intent_with_no_outcome_is_unsettled_after_a_restart_never_failed() {
    let dir = scratch("unsettled");
    {
        let mut j = open(&dir);
        let tok = j.record_intent(intent("key-unsettled", 1), t(1)).unwrap();
        j.record_effect(&tok, 0, Effect::WriteStarted, t(2))
            .unwrap();
        // The process dies here: the token is dropped with no outcome.
        drop(tok);
    }
    let mut j = open(&dir);
    let u = j.unsettled();
    assert_eq!(u.len(), 1);
    assert_eq!(u[0].seq, 1);
    assert_eq!(u[0].effects, vec![(0, Effect::WriteStarted)]);
    // Started, never drained: only the owner can settle it.
    assert_eq!(
        Journal::driver_settlement(&u[0]),
        DriverSettlement::NeedsOwner
    );
    // The same key cannot be bound again while it is unsettled.
    assert_eq!(
        j.record_intent(intent("key-unsettled", 1), t(3))
            .unwrap_err(),
        JournalError::KeyInFlight
    );
    j.settle(
        1,
        Outcome::Unknown,
        None,
        Settlement::OwnerAssumedNotSent,
        t(4),
    )
    .unwrap();
    assert!(j.unsettled().is_empty());
    assert_eq!(
        j.settle(1, Outcome::Applied, None, Settlement::Live, t(5))
            .unwrap_err(),
        JournalError::NoOpenIntent
    );
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn driver_settlement_follows_the_write_and_drain_records() {
    let base = Unsettled {
        seq: 1,
        intent: intent("key-driver", 2),
        effects: vec![],
    };
    assert_eq!(Journal::driver_settlement(&base), DriverSettlement::NotSent);
    let drained = Unsettled {
        effects: vec![
            (0, Effect::WriteStarted),
            (0, Effect::WriteDrained),
            (1, Effect::WriteStarted),
            (1, Effect::WriteDrained),
        ],
        ..base.clone()
    };
    assert_eq!(
        Journal::driver_settlement(&drained),
        DriverSettlement::SettledByDriver
    );
    let failed = Unsettled {
        effects: vec![(0, Effect::WriteStarted), (0, Effect::WriteFailed)],
        ..base.clone()
    };
    assert_eq!(
        Journal::driver_settlement(&failed),
        DriverSettlement::NeedsOwner
    );
    let one_of_two = Unsettled {
        effects: vec![
            (0, Effect::WriteStarted),
            (0, Effect::WriteDrained),
            (1, Effect::WriteStarted),
        ],
        ..base
    };
    assert_eq!(
        Journal::driver_settlement(&one_of_two),
        DriverSettlement::NeedsOwner
    );
    // A second write after a drain, never drained: the first drain does not
    // settle it.
    let again = Unsettled {
        effects: vec![
            (0, Effect::WriteStarted),
            (0, Effect::WriteDrained),
            (0, Effect::WriteStarted),
        ],
        ..one_of_two
    };
    assert_eq!(
        Journal::driver_settlement(&again),
        DriverSettlement::NeedsOwner
    );
}

#[test]
fn a_token_kept_past_its_settlement_cannot_append_an_effect() {
    let dir = scratch("stale-token");
    {
        let mut j = open(&dir);
        let tok = j.record_intent(intent("key-stale-1", 1), t(1)).unwrap();
        j.settle(
            tok.seq(),
            Outcome::Unknown,
            None,
            Settlement::ReadAtRestart,
            t(2),
        )
        .unwrap();
        assert_eq!(
            j.record_effect(&tok, 0, Effect::WriteStarted, t(3))
                .unwrap_err(),
            JournalError::NoOpenIntent
        );
        drop(tok);
    }
    // The journal still opens for writing.
    let j = open(&dir);
    assert_eq!(j.entries().len(), 2);
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_write_cut_at_any_byte_reopens_with_the_tail_cut_and_the_intent_gone() {
    let dir = scratch("cut");
    {
        let mut j = open(&dir);
        let tok = j.record_intent(intent("key-first-1", 1), t(1)).unwrap();
        j.record_outcome(tok, Outcome::Unknown, None, t(2)).unwrap();
    }
    let good = journal_bytes(&dir);
    let mirror = fs::read(dir.join(MIRROR_FILE)).unwrap();
    {
        let mut j = open(&dir);
        let _tok = j.record_intent(intent("key-second", 1), t(3)).unwrap();
    }
    let full = journal_bytes(&dir);
    for cut in good.len()..full.len() {
        write_journal(&dir, &full[..cut]);
        // The mirror as it was before the cut-off line was synced.
        fs::write(dir.join(MIRROR_FILE), &mirror).unwrap();
        let j = open(&dir);
        assert_eq!(j.entries().len(), 2, "cut at {cut}");
        assert_eq!(j.stats().torn_bytes, (cut - good.len()) as u64);
        assert!(j.unsettled().is_empty(), "a torn intent never happened");
        drop(j);
        assert_eq!(journal_bytes(&dir), good, "the tail is cut on disk");
    }
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_zero_filled_tail_is_torn_but_other_damage_refuses_the_journal() {
    let dir = scratch("damage");
    {
        let mut j = open(&dir);
        for k in ["key-damage-1", "key-damage-2"] {
            let tok = j.record_intent(intent(k, 1), t(1)).unwrap();
            j.record_outcome(tok, Outcome::Unknown, None, t(2)).unwrap();
        }
    }
    let good = journal_bytes(&dir);
    let mut zeros = good.clone();
    zeros.extend_from_slice(&[0u8; 300]);
    write_journal(&dir, &zeros);
    let j = open(&dir);
    assert_eq!(j.stats().torn_bytes, 300);
    drop(j);

    // A flipped byte in the first line's JSON: the chain breaks there.
    let mut flipped = good.clone();
    let i = flipped.iter().position(|b| *b == b'{').unwrap() + 3;
    flipped[i] ^= 0x01;
    write_journal(&dir, &flipped);
    assert_eq!(
        Journal::open(&dir, current_uid()).unwrap_err(),
        JournalError::Damaged(1)
    );

    // A line dropped from the middle: the chain breaks at the next one.
    let lines: Vec<&[u8]> = good.split_inclusive(|b| *b == b'\n').collect();
    let mut dropped = Vec::new();
    for (n, l) in lines.iter().enumerate() {
        if n != 1 {
            dropped.extend_from_slice(l);
        }
    }
    write_journal(&dir, &dropped);
    assert_eq!(
        Journal::open(&dir, current_uid()).unwrap_err(),
        JournalError::Damaged(2)
    );

    // Garbage after the last good line that ends in a newline is damage,
    // not a torn tail.
    let mut garbage = good.clone();
    garbage.extend_from_slice(b"not a journal line\n");
    write_journal(&dir, &garbage);
    assert!(matches!(
        Journal::open(&dir, current_uid()).unwrap_err(),
        JournalError::Damaged(_)
    ));

    // Positive control.
    write_journal(&dir, &good);
    assert_eq!(open(&dir).entries().len(), 4);
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_journal_rolled_back_or_forked_against_its_mirror_is_refused() {
    let dir = scratch("mirror");
    {
        let mut j = open(&dir);
        for k in ["key-mirror-1", "key-mirror-2"] {
            let tok = j.record_intent(intent(k, 1), t(1)).unwrap();
            j.record_outcome(tok, Outcome::Unknown, None, t(2)).unwrap();
        }
    }
    let good = journal_bytes(&dir);
    let lines: Vec<&[u8]> = good.split_inclusive(|b| *b == b'\n').collect();

    // An older copy of the journal (a restored card): the head went back.
    write_journal(&dir, &lines[..2].concat());
    assert_eq!(
        Journal::open(&dir, current_uid()).unwrap_err(),
        JournalError::HeadWentBackwards
    );

    // A different history of the same length: forked.
    {
        let other = scratch("mirror-other");
        let mut j = open(&other);
        for k in ["key-other-1", "key-other-2"] {
            let tok = j.record_intent(intent(k, 1), t(1)).unwrap();
            j.record_outcome(tok, Outcome::Unknown, None, t(2)).unwrap();
        }
        drop(j);
        write_journal(&dir, &journal_bytes(&other));
        fs::remove_dir_all(&other).unwrap();
    }
    assert_eq!(
        Journal::open(&dir, current_uid()).unwrap_err(),
        JournalError::Forked
    );

    // The mirror removed while the journal holds more than one entry.
    write_journal(&dir, &good);
    fs::remove_file(dir.join(MIRROR_FILE)).unwrap();
    assert_eq!(
        Journal::open(&dir, current_uid()).unwrap_err(),
        JournalError::MirrorStale
    );

    // A damaged mirror.
    fs::write(dir.join(MIRROR_FILE), b"saw-journal-head/1\nx y\n").unwrap();
    fs::set_permissions(dir.join(MIRROR_FILE), fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(
        Journal::open(&dir, current_uid()).unwrap_err(),
        JournalError::MirrorDamaged
    );
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_failed_write_poisons_the_journal_and_no_effect_can_follow() {
    for at in [FailAt::HalfLine, FailAt::Sync, FailAt::Mirror] {
        let dir = scratch("poison");
        {
            let mut j = open(&dir);
            j.fail_next(at);
            assert!(j.record_intent(intent("key-poison", 1), t(1)).is_err());
            assert!(j.is_poisoned());
            // Nothing more is written, refusals included.
            assert_eq!(
                j.record_intent(intent("key-poison-2", 1), t(2))
                    .unwrap_err(),
                JournalError::Poisoned
            );
            assert_eq!(
                j.record_refusal(
                    Principal::new("agent-1").unwrap(),
                    None,
                    Code::new("wrong_tool").unwrap(),
                    LatchState::Clear,
                    t(3)
                )
                .unwrap_err(),
                JournalError::Poisoned
            );
        }
        // Reopening recovers. A half line is cut; a written but unsynced or
        // unmirrored intent is listed as unsettled (it may be on disk), and
        // the mirror lags by at most one.
        let j = open(&dir);
        match at {
            FailAt::HalfLine => {
                assert!(j.entries().is_empty());
                assert!(j.stats().torn_bytes > 0);
            }
            FailAt::Sync | FailAt::Mirror => {
                assert_eq!(j.unsettled().len(), 1, "{at:?}");
            }
        }
        fs::remove_dir_all(&dir).unwrap();
    }
}

#[test]
fn effects_need_a_real_step_and_values_are_checked() {
    let dir = scratch("fields");
    let mut j = open(&dir);
    assert_eq!(
        j.record_intent(intent("key-none", 0), t(1)).unwrap_err(),
        JournalError::Field(FieldError::Steps)
    );
    let tok = j.record_intent(intent("key-fields", 1), t(1)).unwrap();
    assert_eq!(
        j.record_effect(&tok, 1, Effect::WriteStarted, t(2))
            .unwrap_err(),
        JournalError::NoSuchStep
    );
    j.record_outcome(
        tok,
        Outcome::NotApplied,
        Some(Code::new("rolled_back").unwrap()),
        t(3),
    )
    .unwrap();
    assert_eq!(IdemKey::new("short").unwrap_err(), FieldError::Key);
    assert_eq!(IdemKey::new(&"k".repeat(129)).unwrap_err(), FieldError::Key);
    assert_eq!(IdemKey::new("has space!").unwrap_err(), FieldError::Key);
    assert!(IdemKey::new("b-7f3a91c2:retry.1_x").is_ok());
    assert_eq!(
        Principal::new("agent one").unwrap_err(),
        FieldError::Principal
    );
    assert_eq!(
        OpKind::new("meter configure").unwrap_err(),
        FieldError::OpKind
    );
    assert_eq!(Target::new("").unwrap_err(), FieldError::Target);
    assert_eq!(Code::new("Not-A-Code").unwrap_err(), FieldError::Code);
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_hand_edited_value_that_breaks_a_rule_is_damage_even_with_a_good_hash() {
    // Rebuild a valid chain around a line whose key breaks the key rule:
    // the hash checks, the value does not, and the journal is refused.
    let dir = scratch("handedit");
    drop(open(&dir));
    let json = br#"{"seq":1,"at":0,"body":{"kind":"intent","key":"bad key","principal":"agent-1","plan_digest":"0707070707070707070707070707070707070707070707070707070707070707","guarantee":"all_or_nothing","steps":[{"op":"meter.configure","target":"dmm0"}],"latch":"clear"}}"#;
    let hash = chain(&[0u8; 32], json);
    let mut line = hex(&hash).into_bytes();
    line.push(b' ');
    line.extend_from_slice(json);
    line.push(b'\n');
    write_journal(&dir, &line);
    fs::write(dir.join(MIRROR_FILE), mirror_text(1, &hash)).unwrap();
    assert_eq!(
        Journal::open(&dir, current_uid()).unwrap_err(),
        JournalError::Damaged(1)
    );
    fs::remove_dir_all(&dir).unwrap();
}

fn with_digest(key: &str, d: u8) -> Intent {
    Intent {
        plan_digest: Digest32([d; 32]),
        ..intent(key, 1)
    }
}

#[test]
fn a_key_replays_its_first_outcome_and_refuses_a_different_request() {
    let dir = scratch("idem");
    let p = Principal::new("agent-1").unwrap();
    let k = IdemKey::new("key-idem-1").unwrap();
    let same = Digest32([7; 32]);
    let other = Digest32([9; 32]);
    {
        let mut j = open(&dir);
        assert_eq!(j.key_status(&p, &k, &same), KeyStatus::Free);
        assert_eq!(j.key_binding(&p, &k), None);
        let tok = j.record_intent(with_digest("key-idem-1", 7), t(1)).unwrap();
        // In flight: the same request waits, a different one is refused.
        assert_eq!(
            j.key_status(&p, &k, &same),
            KeyStatus::InFlight { intent: 1 }
        );
        assert_eq!(
            j.key_status(&p, &k, &other),
            KeyStatus::Reused { intent: 1 }
        );
        assert_eq!(
            j.record_intent(with_digest("key-idem-1", 9), t(2))
                .unwrap_err(),
            JournalError::KeyReused
        );
        j.record_effect(&tok, 0, Effect::WriteStarted, t(3))
            .unwrap();
        j.record_effect(&tok, 0, Effect::WriteDrained, t(3))
            .unwrap();
        j.record_outcome(tok, Outcome::Unknown, None, t(4)).unwrap();
        assert_eq!(
            j.key_status(&p, &k, &same),
            KeyStatus::Replay {
                intent: 1,
                outcome: 4
            }
        );
        // At most one effect: the journal will not bind the key again.
        assert_eq!(
            j.record_intent(with_digest("key-idem-1", 7), t(5))
                .unwrap_err(),
            JournalError::KeyBound
        );
        assert_eq!(
            j.record_intent(with_digest("key-idem-1", 9), t(5))
                .unwrap_err(),
            JournalError::KeyReused
        );
    }
    // The index is rebuilt from the journal at open.
    let j = open(&dir);
    assert_eq!(
        j.key_status(&p, &k, &same),
        KeyStatus::Replay {
            intent: 1,
            outcome: 4
        }
    );
    assert_eq!(
        j.key_status(&p, &k, &other),
        KeyStatus::Reused { intent: 1 }
    );
    // Keys are per principal.
    let q = Principal::new("agent-2").unwrap();
    assert_eq!(j.key_status(&q, &k, &other), KeyStatus::Free);
    assert_eq!(j.key_binding(&q, &k), None);
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_refusal_before_any_effect_releases_the_key_and_an_effect_keeps_it() {
    let dir = scratch("idem-release");
    let p = Principal::new("agent-1").unwrap();
    let k = IdemKey::new("key-release").unwrap();
    {
        let mut j = open(&dir);
        // Refused at commit, nothing done: the key is free again, for any
        // request.
        let tok = j
            .record_intent(with_digest("key-release", 7), t(1))
            .unwrap();
        j.record_outcome(
            tok,
            Outcome::NotApplied,
            Some(Code::new("approval_declined").unwrap()),
            t(2),
        )
        .unwrap();
        let b = j.key_binding(&p, &k).unwrap();
        assert!(b.released);
        assert_eq!(j.key_status(&p, &k, &Digest32([9; 32])), KeyStatus::Free);
        // Bound again to a new request; this one lands, then is put back.
        let tok = j
            .record_intent(with_digest("key-release", 9), t(3))
            .unwrap();
        assert_eq!(tok.seq(), 3);
        j.record_effect(&tok, 0, Effect::WriteStarted, t(4))
            .unwrap();
        j.record_effect(&tok, 0, Effect::Undone, t(4)).unwrap();
        j.record_outcome(
            tok,
            Outcome::NotApplied,
            Some(Code::new("rolled_back").unwrap()),
            t(5),
        )
        .unwrap();
    }
    // Rolled back after an effect: the key stays bound, also after a restart.
    let j = open(&dir);
    let b = j.key_binding(&p, &k).unwrap();
    assert_eq!((b.intent, b.outcome, b.released), (3, Some(6), false));
    assert_eq!(
        j.key_status(&p, &k, &Digest32([9; 32])),
        KeyStatus::Replay {
            intent: 3,
            outcome: 6
        }
    );
    assert_eq!(
        j.key_status(&p, &k, &Digest32([7; 32])),
        KeyStatus::Reused { intent: 3 }
    );
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_journal_that_binds_a_held_key_twice_is_damage() {
    let dir = scratch("idem-damage");
    let a = {
        let mut j = open(&dir);
        let tok = j.record_intent(intent("key-twice-1", 1), t(1)).unwrap();
        j.record_outcome(tok, Outcome::Unknown, None, t(2)).unwrap();
        journal_bytes(&dir)
    };
    // Append a second, validly chained intent with the same key by hand.
    let (entries, hashes, _) = parse(&a).unwrap();
    let e = Entry {
        seq: entries.len() as u64 + 1,
        at: t(3),
        body: Body::Intent(intent("key-twice-1", 1)),
    };
    let json = serde_json::to_vec(&e).unwrap();
    let h = chain(hashes.last().unwrap(), &json);
    let mut bytes = a.clone();
    bytes.extend_from_slice(hex(&h).as_bytes());
    bytes.push(b' ');
    bytes.extend_from_slice(&json);
    bytes.push(b'\n');
    // The mirror is left one behind, as a crash can leave it.
    write_journal(&dir, &bytes);
    assert_eq!(
        Journal::open(&dir, current_uid()).unwrap_err(),
        JournalError::Damaged(3)
    );
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn the_fence_refuses_a_reachable_state_directory_or_journal() {
    let dir = scratch("fence");
    let me = current_uid();
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(Journal::open(&dir, me).unwrap_err(), JournalError::StateDir);
    assert!(!dir.join(JOURNAL_DIR).exists(), "nothing was created");
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(
        Journal::open(&dir, me.wrapping_add(1)).unwrap_err(),
        JournalError::StateDir
    );
    // Positive control: 0700 directory, 0600 file and mirror.
    drop(open(&dir));
    let d = fs::metadata(dir.join(JOURNAL_DIR)).unwrap();
    assert_eq!(d.permissions().mode() & 0o777, 0o700);
    let f = fs::metadata(dir.join(JOURNAL_DIR).join(JOURNAL_FILE)).unwrap();
    assert_eq!(f.permissions().mode() & 0o777, 0o600);
    let m = fs::metadata(dir.join(MIRROR_FILE)).unwrap();
    assert_eq!(m.permissions().mode() & 0o777, 0o600);
    // A journal file readable by others.
    fs::set_permissions(
        dir.join(JOURNAL_DIR).join(JOURNAL_FILE),
        fs::Permissions::from_mode(0o644),
    )
    .unwrap();
    assert!(Journal::open(&dir, me).is_err());
    fs::set_permissions(
        dir.join(JOURNAL_DIR).join(JOURNAL_FILE),
        fs::Permissions::from_mode(0o600),
    )
    .unwrap();
    // A link in place of the journal file.
    let target = dir.join("elsewhere");
    fs::write(&target, b"").unwrap();
    fs::set_permissions(&target, fs::Permissions::from_mode(0o600)).unwrap();
    fs::remove_file(dir.join(JOURNAL_DIR).join(JOURNAL_FILE)).unwrap();
    std::os::unix::fs::symlink(&target, dir.join(JOURNAL_DIR).join(JOURNAL_FILE)).unwrap();
    assert!(Journal::open(&dir, me).is_err());
    fs::remove_dir_all(&dir).unwrap();
}

// ---------------------------------------------------------------------------
// #499: consistent settlement, per-step driver settlement, the started
// marker, the file lock
// ---------------------------------------------------------------------------

fn proof(v: Verdict) -> Effect {
    Effect::Proof {
        verdict: v,
        source: None,
        age_ms: 0,
        from: None,
        to: None,
    }
}

fn code(c: &str) -> Option<Code> {
    Some(Code::new(c).unwrap())
}

/// Runs `effects` (step, effect) on a fresh intent of `steps` steps, adding
/// the started marker before each step's first effect, and returns the
/// journal and the intent's sequence.
fn with_effects(tag: &str, steps: usize, effects: &[(u32, Effect)]) -> (PathBuf, Journal, u64) {
    let dir = scratch(tag);
    let mut j = open(&dir);
    let tok = j
        .record_intent(intent("key-499-check", steps), t(1))
        .unwrap();
    let mut marked = vec![false; steps];
    for (step, e) in effects {
        if !marked[*step as usize] && *e != Effect::WriteStarted {
            j.record_effect(&tok, *step, Effect::WriteStarted, t(2))
                .unwrap();
        }
        marked[*step as usize] = true;
        j.record_effect(&tok, *step, e.clone(), t(2)).unwrap();
    }
    let seq = tok.seq();
    (dir, j, seq)
}

/// Settles and, on a refusal, checks that nothing was written and the
/// journal is not poisoned.
fn refused(
    tag: &str,
    steps: usize,
    effects: &[(u32, Effect)],
    outcome: Outcome,
    settlement: Settlement,
    why: Inconsistency,
) {
    let (dir, mut j, seq) = with_effects(tag, steps, effects);
    let before = journal_bytes(&dir);
    assert_eq!(
        j.settle(seq, outcome, None, settlement, t(9)).unwrap_err(),
        JournalError::Inconsistent(why),
        "{tag}"
    );
    assert_eq!(journal_bytes(&dir), before, "{tag}: nothing written");
    assert!(!j.is_poisoned(), "{tag}: not poisoned");
    assert_eq!(j.unsettled().len(), 1, "{tag}: still open");
    // The journal still works.
    j.record_refusal(
        Principal::new("agent-1").unwrap(),
        None,
        Code::new("wrong_tool").unwrap(),
        LatchState::Clear,
        t(10),
    )
    .unwrap();
    drop(j);
    fs::remove_dir_all(&dir).unwrap();
}

fn accepted(
    tag: &str,
    steps: usize,
    effects: &[(u32, Effect)],
    outcome: Outcome,
    settlement: Settlement,
) {
    let (dir, mut j, seq) = with_effects(tag, steps, effects);
    j.settle(seq, outcome, None, settlement, t(9))
        .unwrap_or_else(|e| panic!("{tag}: {e}"));
    assert!(j.unsettled().is_empty(), "{tag}");
    drop(j);
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn regression_499_owner_assumed_not_sent_cannot_be_applied() {
    use Effect::*;
    use Inconsistency as I;
    let ok = proof(Verdict::VerifiedSelfReported);
    for (tag, outcome) in [("onsa", Outcome::Applied), ("onsp", Outcome::Partial)] {
        refused(
            tag,
            1,
            &[(0, WriteStarted)],
            outcome,
            Settlement::OwnerAssumedNotSent,
            I::OwnerNotSentOutcome,
        );
    }
    refused(
        "onsproof",
        1,
        &[(0, ok)],
        Outcome::Unknown,
        Settlement::OwnerAssumedNotSent,
        I::OwnerNotSentButProof,
    );
    // A started marker is allowed: the write began and its fate is unknown.
    accepted(
        "onsu",
        1,
        &[(0, WriteStarted)],
        Outcome::Unknown,
        Settlement::OwnerAssumedNotSent,
    );
    accepted(
        "onsn",
        1,
        &[(0, WriteStarted)],
        Outcome::NotApplied,
        Settlement::OwnerAssumedNotSent,
    );
}

#[test]
fn regression_499_owner_assumed_sent_cannot_be_not_applied_or_applied() {
    use Effect::*;
    use Inconsistency as I;
    for (tag, outcome) in [("osna", Outcome::NotApplied), ("osa", Outcome::Applied)] {
        refused(
            tag,
            1,
            &[(0, WriteStarted)],
            outcome,
            Settlement::OwnerAssumedSent,
            I::OwnerSentOutcome,
        );
    }
    accepted(
        "osu",
        1,
        &[(0, WriteStarted)],
        Outcome::Unknown,
        Settlement::OwnerAssumedSent,
    );
    accepted(
        "osp",
        1,
        &[(0, WriteStarted)],
        Outcome::Partial,
        Settlement::OwnerAssumedSent,
    );
}

#[test]
fn regression_499_settle_refuses_an_outcome_that_disagrees_with_the_effects() {
    use Effect::*;
    use Inconsistency as I;
    let ok = || proof(Verdict::VerifiedSelfReported);
    // not_sent
    refused(
        "nsa",
        1,
        &[],
        Outcome::Applied,
        Settlement::NotSent,
        I::NotSentOutcome,
    );
    refused(
        "nsu",
        1,
        &[],
        Outcome::Unknown,
        Settlement::NotSent,
        I::NotSentOutcome,
    );
    refused(
        "nsd",
        1,
        &[(0, WriteStarted), (0, WriteDrained)],
        Outcome::NotApplied,
        Settlement::NotSent,
        I::NotSentButSent,
    );
    refused(
        "nsp",
        1,
        &[(0, ok())],
        Outcome::NotApplied,
        Settlement::NotSent,
        I::NotSentButSent,
    );
    refused(
        "nss",
        1,
        &[(0, WriteStarted)],
        Outcome::NotApplied,
        Settlement::NotSent,
        I::NotSentButSent,
    );
    accepted("nsok", 2, &[], Outcome::NotApplied, Settlement::NotSent);
    // not_applied
    refused(
        "nad",
        1,
        &[(0, WriteDrained)],
        Outcome::NotApplied,
        Settlement::Live,
        I::NotAppliedButEffect,
    );
    refused(
        "nap",
        2,
        &[(0, Undone), (1, ok())],
        Outcome::NotApplied,
        Settlement::Live,
        I::NotAppliedButEffect,
    );
    refused(
        "naundo",
        1,
        &[(0, WriteDrained), (0, Undone), (0, WriteDrained)],
        Outcome::NotApplied,
        Settlement::ReadAtRestart,
        I::NotAppliedButEffect,
    );
    refused(
        "nauf",
        1,
        &[(0, WriteDrained), (0, UndoFailed)],
        Outcome::NotApplied,
        Settlement::Live,
        I::NotAppliedButEffect,
    );
    refused(
        "nauf2",
        1,
        &[(0, UndoFailed)],
        Outcome::NotApplied,
        Settlement::Live,
        I::NotAppliedUndoFailed,
    );
    accepted(
        "naok",
        1,
        &[(0, WriteDrained), (0, ok()), (0, Undone)],
        Outcome::NotApplied,
        Settlement::Live,
    );
    accepted(
        "naok2",
        1,
        &[(0, WriteFailed)],
        Outcome::NotApplied,
        Settlement::Live,
    );
    // applied
    refused(
        "apn",
        1,
        &[],
        Outcome::Applied,
        Settlement::Live,
        I::AppliedWithoutProof,
    );
    refused(
        "app",
        2,
        &[(0, ok())],
        Outcome::Applied,
        Settlement::Live,
        I::AppliedWithoutProof,
    );
    refused(
        "apns",
        1,
        &[(0, proof(Verdict::NotShown))],
        Outcome::Applied,
        Settlement::Live,
        I::AppliedWithoutProof,
    );
    refused(
        "apc",
        1,
        &[(0, ok()), (0, proof(Verdict::Contradicted))],
        Outcome::Applied,
        Settlement::Live,
        I::AppliedContradicted,
    );
    refused(
        "apc2",
        1,
        &[(0, proof(Verdict::Contradicted))],
        Outcome::Applied,
        Settlement::ReadAtRestart,
        I::AppliedContradicted,
    );
    refused(
        "apu",
        1,
        &[(0, ok()), (0, Undone)],
        Outcome::Applied,
        Settlement::Live,
        I::AppliedStepNotLanded,
    );
    refused(
        "apf",
        1,
        &[(0, WriteDrained), (0, WriteFailed)],
        Outcome::Applied,
        Settlement::ReadAtRestart,
        I::AppliedStepNotLanded,
    );
    accepted(
        "apok",
        2,
        &[(0, ok()), (1, proof(Verdict::SettledByDriver))],
        Outcome::Applied,
        Settlement::Live,
    );
    accepted(
        "aprestart",
        1,
        &[(0, WriteStarted)],
        Outcome::Applied,
        Settlement::ReadAtRestart,
    );
    accepted(
        "apdriver",
        2,
        &[(0, WriteDrained), (1, WriteDrained)],
        Outcome::Applied,
        Settlement::SettledByDriver,
    );
    // settled_by_driver
    refused(
        "sdn",
        2,
        &[(0, WriteDrained)],
        Outcome::Applied,
        Settlement::SettledByDriver,
        I::DriverNeedsDrain,
    );
    refused(
        "sdu",
        1,
        &[(0, WriteStarted)],
        Outcome::Unknown,
        Settlement::SettledByDriver,
        I::DriverNeedsDrain,
    );
    refused(
        "sdagain",
        1,
        &[(0, WriteDrained), (0, WriteStarted)],
        Outcome::Unknown,
        Settlement::SettledByDriver,
        I::DriverNeedsDrain,
    );
    // Other outcomes and the owner's words are recorded as given.
    accepted(
        "pu",
        1,
        &[(0, WriteStarted)],
        Outcome::Partial,
        Settlement::Live,
    );
    accepted(
        "unk",
        1,
        &[(0, WriteStarted)],
        Outcome::Unknown,
        Settlement::OwnerAssumedSent,
    );
}

#[test]
fn regression_499_record_outcome_refuses_a_live_outcome_that_disagrees() {
    let dir = scratch("499-live");
    let mut j = open(&dir);
    let tok = j.record_intent(intent("key-499-live", 1), t(1)).unwrap();
    j.record_effect(&tok, 0, Effect::WriteStarted, t(2))
        .unwrap();
    let seq = tok.seq();
    let before = journal_bytes(&dir);
    assert_eq!(
        j.record_outcome(tok, Outcome::Applied, None, t(3))
            .unwrap_err(),
        JournalError::Inconsistent(Inconsistency::AppliedWithoutProof)
    );
    assert_eq!(journal_bytes(&dir), before);
    assert!(!j.is_poisoned());
    // The intent is still open and settles with an outcome that agrees.
    j.settle(
        seq,
        Outcome::Unknown,
        code("in_progress"),
        Settlement::Live,
        t(4),
    )
    .unwrap();
    drop(j);
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn regression_499_driver_settlement_is_per_step() {
    let base = Unsettled {
        seq: 1,
        intent: intent("key-499-driver", 3),
        effects: vec![],
    };
    let step = |k: u32, drained: bool| {
        let mut v = vec![(k, Effect::WriteStarted)];
        if drained {
            v.push((k, Effect::WriteDrained));
        }
        v
    };
    // Step 0 drained; steps 1 and 2 never started: part sent, not settled.
    let one_of_three = Unsettled {
        effects: step(0, true),
        ..base.clone()
    };
    assert_eq!(
        Journal::driver_settlement(&one_of_three),
        DriverSettlement::Partial
    );
    // Two of three.
    let two_of_three = Unsettled {
        effects: [step(0, true), step(2, true)].concat(),
        ..base.clone()
    };
    assert_eq!(
        Journal::driver_settlement(&two_of_three),
        DriverSettlement::Partial
    );
    // All three drained.
    let all = Unsettled {
        effects: [step(0, true), step(1, true), step(2, true)].concat(),
        ..base.clone()
    };
    assert_eq!(
        Journal::driver_settlement(&all),
        DriverSettlement::SettledByDriver
    );
    // A pending step beats a partial one.
    let pending = Unsettled {
        effects: [step(0, true), step(1, false)].concat(),
        ..base.clone()
    };
    assert_eq!(
        Journal::driver_settlement(&pending),
        DriverSettlement::NeedsOwner
    );
    assert_eq!(Journal::driver_settlement(&base), DriverSettlement::NotSent);
}

#[test]
fn regression_499_every_effect_needs_the_started_marker_first() {
    let dir = scratch("499-marker");
    let mut j = open(&dir);
    let tok = j.record_intent(intent("key-499-marker", 2), t(1)).unwrap();
    let before = journal_bytes(&dir);
    let others = [
        Effect::WriteDrained,
        Effect::WriteFailed,
        proof(Verdict::VerifiedIndependent),
        Effect::Undone,
        Effect::UndoFailed,
    ];
    for e in others.clone() {
        assert_eq!(
            j.record_effect(&tok, 0, e.clone(), t(2)).unwrap_err(),
            JournalError::NoStartMarker,
            "{e:?}"
        );
    }
    assert_eq!(journal_bytes(&dir), before, "nothing written");
    assert!(!j.is_poisoned());
    // The marker is per step: step 0's marker does not cover step 1.
    j.record_effect(&tok, 0, Effect::WriteStarted, t(3))
        .unwrap();
    for e in others {
        j.record_effect(&tok, 0, e, t(4)).unwrap();
    }
    assert_eq!(
        j.record_effect(&tok, 1, Effect::Undone, t(5)).unwrap_err(),
        JournalError::NoStartMarker
    );
    // The serialized name is unchanged.
    let text = String::from_utf8(journal_bytes(&dir)).unwrap();
    assert!(text.contains(r#""effect":"write_started""#));
    // A refusal before the marker still releases the key.
    let tok2 = j
        .record_intent(intent("key-499-marker-2", 1), t(6))
        .unwrap();
    let p = Principal::new("agent-1").unwrap();
    let k2 = IdemKey::new("key-499-marker-2").unwrap();
    j.record_outcome(tok2, Outcome::NotApplied, code("not_permitted"), t(7))
        .unwrap();
    assert!(j.key_binding(&p, &k2).unwrap().released);
    drop(tok);
    drop(j);
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn regression_499_a_second_open_of_a_held_journal_is_locked_out() {
    let dir = scratch("499-lock");
    let mut first = open(&dir);
    let tok = first
        .record_intent(intent("key-499-lock", 1), t(1))
        .unwrap();
    let bytes = journal_bytes(&dir);
    let mirror = fs::read(dir.join(MIRROR_FILE)).unwrap();
    assert_eq!(
        Journal::open(&dir, current_uid()).unwrap_err(),
        JournalError::Locked
    );
    // The file and the mirror were not touched.
    assert_eq!(journal_bytes(&dir), bytes);
    assert_eq!(fs::read(dir.join(MIRROR_FILE)).unwrap(), mirror);
    // The first journal still works.
    first
        .record_effect(&tok, 0, Effect::WriteStarted, t(2))
        .unwrap();
    drop(tok);
    drop(first);
    // Once it is dropped the lock is free.
    let second = open(&dir);
    assert_eq!(second.entries().len(), 2);
    drop(second);
    fs::remove_dir_all(&dir).unwrap();
}

// ---------------------------------------------------------------------------
// #500: the data a receipt needs
// ---------------------------------------------------------------------------

fn settle_one(j: &mut Journal, key: &str, targets: &[&str], at: i64) -> u64 {
    let mut i = intent(key, 0);
    i.steps = targets
        .iter()
        .map(|x| Step {
            op: OpKind::new("meter.configure").unwrap(),
            target: Target::new(x).unwrap(),
        })
        .collect();
    let tok = j.record_intent(i, t(at)).unwrap();
    let seq = tok.seq();
    j.record_outcome(tok, Outcome::NotApplied, None, t(at + 1))
        .unwrap();
    seq
}

#[test]
fn regression_500_entry_hash_matches_the_chain_before_and_after_a_reopen() {
    let dir = scratch("entryhash");
    let mut expected = Vec::new();
    {
        let mut j = open(&dir);
        assert_eq!(j.entry_hash(1), None);
        settle_one(&mut j, "key-hash-0001", &["dmm0"], 1);
        for seq in 1..=2 {
            expected.push(j.entry_hash(seq).unwrap());
        }
        assert_eq!(j.head(), (2, expected[1]));
    }
    let mut j = open(&dir);
    settle_one(&mut j, "key-hash-0002", &["dmm0"], 5);
    assert_eq!(j.entry_hash(0), None);
    assert_eq!(j.entry_hash(5), None);
    // What the chain check computes, from the file's own JSON, and what the
    // line starts with.
    let bytes = journal_bytes(&dir);
    let mut prev = [0u8; 32];
    for (i, line) in bytes
        .split(|b| *b == b'\n')
        .filter(|l| !l.is_empty())
        .enumerate()
    {
        let h = chain(&prev, &line[65..]);
        assert_eq!(j.entry_hash(i as u64 + 1), Some(h), "entry {}", i + 1);
        assert_eq!(&line[..64], hex(&h).as_bytes());
        prev = h;
    }
    assert_eq!(j.entry_hash(1), Some(expected[0]));
    assert_eq!(j.entry_hash(2), Some(expected[1]));
    assert_eq!(j.head(), (4, j.entry_hash(4).unwrap()));
}

#[test]
fn regression_500_every_host_latch_state_maps_to_a_journal_word() {
    use crate::latch::Tripped;
    use sawbones_supervisor::Origin as O;
    let tripped = |origin| LatchState::Tripped { origin };
    assert_eq!(
        LatchState::from(Tripped::HostStart),
        tripped(TaintOrigin::HostStart)
    );
    assert_eq!(
        LatchState::from(Tripped::Carried),
        tripped(TaintOrigin::Carried)
    );
    for (origin, want) in [
        (O::Device, TaintOrigin::Device),
        (O::Plugin, TaintOrigin::Plugin),
        (O::File, TaintOrigin::File),
        (O::Page, TaintOrigin::Page),
        (O::Image, TaintOrigin::Image),
        (O::Speech, TaintOrigin::Speech),
        (O::Note, TaintOrigin::Note),
    ] {
        assert_eq!(
            LatchState::from(Tripped::Input { origin, turn: 3 }),
            tripped(want)
        );
    }
    // An intent written right after the daemon starts can be recorded.
    let dir = scratch("latchhoststart");
    let mut j = open(&dir);
    let mut i = intent("key-host-start", 1);
    i.latch = Tripped::HostStart.into();
    let _ = j.record_intent(i, t(1)).unwrap();
    drop(j);
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn regression_500_the_latch_record_names_the_taint() {
    let dir = scratch("latchorigin");
    let origins = [
        (TaintOrigin::Device, "device"),
        (TaintOrigin::Plugin, "plugin"),
        (TaintOrigin::File, "file"),
        (TaintOrigin::Page, "page"),
        (TaintOrigin::Image, "image"),
        (TaintOrigin::Speech, "speech"),
        (TaintOrigin::Note, "note"),
        (TaintOrigin::HostStart, "host_start"),
        (TaintOrigin::Carried, "carried"),
    ];
    {
        let mut j = open(&dir);
        for (n, (origin, _)) in origins.iter().enumerate() {
            let mut i = intent(&format!("key-latch-{n:04}"), 1);
            i.latch = LatchState::Tripped { origin: *origin };
            let _ = j.record_intent(i, t(1)).unwrap();
            j.record_refusal(
                Principal::new("agent-1").unwrap(),
                None,
                Code::new("latched").unwrap(),
                LatchState::Tripped { origin: *origin },
                t(2),
            )
            .unwrap();
        }
    }
    let text = String::from_utf8(journal_bytes(&dir)).unwrap();
    for (_, word) in &origins {
        assert!(text.contains(&format!("\"tripped\":{{\"origin\":\"{word}\"}}")));
    }
    let j = open(&dir);
    for (n, (origin, _)) in origins.iter().enumerate() {
        let want = LatchState::Tripped { origin: *origin };
        match &j.get(n as u64 * 2 + 1).unwrap().body {
            Body::Intent(i) => assert_eq!(i.latch, want),
            b => panic!("{b:?}"),
        }
        match &j.get(n as u64 * 2 + 2).unwrap().body {
            Body::Refusal { latch, .. } => assert_eq!(*latch, want),
            b => panic!("{b:?}"),
        }
    }
    // An origin outside the closed set, and a bare `tripped`, are damage.
    assert!(serde_json::from_str::<LatchState>("{\"tripped\":{\"origin\":\"radio\"}}").is_err());
    assert!(serde_json::from_str::<LatchState>("\"tripped\"").is_err());
    assert_eq!(
        serde_json::to_string(&LatchState::Clear).unwrap(),
        "\"clear\""
    );
}

#[test]
fn regression_500_proof_carries_source_age_and_values_in_a_closed_grammar() {
    for ok in [
        "0",
        "12",
        "-3",
        "+4",
        "1.5",
        "-0.25",
        "00.10",
        &"9".repeat(MAX_DECIMAL),
    ] {
        assert_eq!(DecimalText::new(ok).unwrap().as_str(), ok);
    }
    for bad in [
        "",
        "+",
        "-",
        ".",
        "1.",
        ".5",
        "1.2.3",
        "1e5",
        "0x10",
        " 1",
        "1 ",
        "--1",
        "+-1",
        "1,5",
        "NaN",
        "inf",
        "1\n",
        "\u{0661}",
        "1.5V",
        &"9".repeat(MAX_DECIMAL + 1),
    ] {
        assert_eq!(
            DecimalText::new(bad).unwrap_err(),
            FieldError::Decimal,
            "{bad:?}"
        );
        assert!(serde_json::from_value::<DecimalText>(serde_json::json!(bad)).is_err());
    }

    let dir = scratch("proofdetail");
    let want = Effect::Proof {
        verdict: Verdict::VerifiedIndependent,
        source: Some(Target::new("dmm1").unwrap()),
        age_ms: 40,
        from: Some(DecimalText::new("1.25").unwrap()),
        to: Some(DecimalText::new("-2").unwrap()),
    };
    {
        let mut j = open(&dir);
        let tok = j.record_intent(intent("key-proof-0001", 1), t(1)).unwrap();
        j.record_effect(&tok, 0, Effect::WriteStarted, t(2))
            .unwrap();
        j.record_effect(&tok, 0, want.clone(), t(3)).unwrap();
        j.record_outcome(tok, Outcome::Applied, None, t(4)).unwrap();
    }
    let j = open(&dir);
    match &j.get(3).unwrap().body {
        Body::Effect { effect, .. } => assert_eq!(effect, &want),
        b => panic!("{b:?}"),
    }
    // A hand-written line with a value outside the grammar is damage, and a
    // valid-looking line is only accepted when canonical.
    let text = String::from_utf8(journal_bytes(&dir)).unwrap();
    assert!(text.contains("\"source\":\"dmm1\",\"age_ms\":40,\"from\":\"1.25\",\"to\":\"-2\""));
    let bad = r#"{"seq":1,"at":0,"body":{"kind":"effect","intent":1,"step":0,"effect":{"proof":{"verdict":"not_shown","source":null,"age_ms":0,"from":"1e5","to":null}}}}"#;
    assert!(serde_json::from_str::<Entry>(bad).is_err());
}

#[test]
fn regression_500_last_settled_for_tracks_the_latest_settled_intent_per_target() {
    let dir = scratch("lastsettled");
    let (a, b, open_seq);
    {
        let mut j = open(&dir);
        let dmm0 = Target::new("dmm0").unwrap();
        let dmm1 = Target::new("dmm1").unwrap();
        let psu = Target::new("psu").unwrap();
        assert_eq!(j.last_settled_for(&dmm0), None);
        a = settle_one(&mut j, "key-settled-01", &["dmm0", "dmm1"], 1);
        assert_eq!(j.last_settled_for(&dmm0), Some(a));
        assert_eq!(j.last_settled_for(&dmm1), Some(a));
        assert_eq!(j.last_settled_for(&psu), None);
        b = settle_one(&mut j, "key-settled-02", &["dmm1"], 5);
        assert_eq!(j.last_settled_for(&dmm0), Some(a));
        assert_eq!(j.last_settled_for(&dmm1), Some(b));
        // An intent still open does not count until it settles.
        let mut i = intent("key-settled-03", 0);
        i.steps = vec![Step {
            op: OpKind::new("meter.configure").unwrap(),
            target: psu.clone(),
        }];
        let tok = j.record_intent(i, t(9)).unwrap();
        open_seq = tok.seq();
        assert_eq!(j.last_settled_for(&psu), None);
        // A refusal touches no target.
        j.record_refusal(
            Principal::new("agent-1").unwrap(),
            None,
            Code::new("latched").unwrap(),
            LatchState::Clear,
            t(10),
        )
        .unwrap();
        assert_eq!(j.last_settled_for(&psu), None);
    }
    // Rebuilt at open from the file; the open intent is settled by `settle`.
    let mut j = open(&dir);
    let dmm0 = Target::new("dmm0").unwrap();
    let dmm1 = Target::new("dmm1").unwrap();
    let psu = Target::new("psu").unwrap();
    assert_eq!(j.last_settled_for(&dmm0), Some(a));
    assert_eq!(j.last_settled_for(&dmm1), Some(b));
    assert_eq!(j.last_settled_for(&psu), None);
    j.settle(
        open_seq,
        Outcome::NotApplied,
        None,
        Settlement::NotSent,
        t(20),
    )
    .unwrap();
    assert_eq!(j.last_settled_for(&psu), Some(open_seq));
    drop(j);
    let j = open(&dir);
    assert_eq!(j.last_settled_for(&psu), Some(open_seq));
    assert_eq!(j.last_settled_for(&dmm1), Some(b));
}

#[test]
fn regression_474_a_missing_mirror_is_refused_once_the_journal_has_an_entry() {
    let dir = scratch("474");
    {
        let mut j = open(&dir);
        j.record_refusal(
            Principal::new("agent-1").unwrap(),
            None,
            Code::new("wrong_tool").unwrap(),
            LatchState::Clear,
            t(1),
        )
        .unwrap();
    }
    // Exactly one entry, mirror deleted: this used to be accepted.
    fs::remove_file(dir.join(MIRROR_FILE)).unwrap();
    assert_eq!(
        Journal::open(&dir, current_uid()).unwrap_err(),
        JournalError::MirrorStale
    );
    fs::remove_dir_all(&dir).unwrap();

    // An empty journal with no mirror (a crash between creating the file and
    // writing the mirror) still opens, and writes the mirror.
    let dir = scratch("474-empty");
    drop(open(&dir));
    fs::remove_file(dir.join(MIRROR_FILE)).unwrap();
    let j = open(&dir);
    assert!(j.entries().is_empty());
    assert!(dir.join(MIRROR_FILE).exists());
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn regression_475_a_poisoned_journal_is_unavailable_and_that_refusal_is_not_journaled() {
    let dir = scratch("475");
    let mut j = open(&dir);
    j.fail_next = Some(FailAt::Sync);
    let err = j.record_intent(intent("key-475-a", 1), t(1)).unwrap_err();
    assert!(err.is_unavailable());
    assert_eq!(err.refusal_code(), Some(JOURNAL_UNAVAILABLE));
    assert!(j.is_poisoned());
    // Every later write answers Poisoned, which is the same one code.
    let err = j.record_intent(intent("key-475-b", 1), t(2)).unwrap_err();
    assert_eq!(err, JournalError::Poisoned);
    assert_eq!(err.refusal_code(), Some("journal_unavailable"));
    // The refusal itself is never journaled, poisoned or not.
    let n = j.entries().len();
    let refusal = |j: &mut Journal| {
        j.record_refusal(
            Principal::new("agent-1").unwrap(),
            None,
            Code::new(JOURNAL_UNAVAILABLE).unwrap(),
            LatchState::Clear,
            t(3),
        )
    };
    assert_eq!(refusal(&mut j).unwrap_err(), JournalError::NotJournaled);
    drop(j);
    let mut j = open(&dir);
    let n2 = j.entries().len();
    assert!(n2 >= n);
    assert_eq!(refusal(&mut j).unwrap_err(), JournalError::NotJournaled);
    assert_eq!(j.entries().len(), n2);
    // A caller's own fault is not "unavailable".
    assert!(!JournalError::KeyReused.is_unavailable());
    assert!(!JournalError::Field(FieldError::Steps).is_unavailable());
    assert_eq!(JournalError::NotJournaled.refusal_code(), None);
    fs::remove_dir_all(&dir).unwrap();
}
