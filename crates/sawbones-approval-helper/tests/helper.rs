//! The helper's rules, with fakes for the daemon, the clock and the signer.

use sawbones_approval_helper::*;
use std::cell::Cell;
use std::rc::Rc;

struct Daemon(RawRequest);
impl RequestSource for Daemon {
    fn fetch(&mut self, _id: &str) -> Result<RawRequest, SourceError> {
        Ok(self.0.clone())
    }
}

#[derive(Clone, Default)]
struct Clock(Rc<Cell<u64>>);
impl Monotonic for Clock {
    fn now_ms(&self) -> u64 {
        self.0.get()
    }
}

struct Seen {
    namespace: String,
    reason: String,
}
struct FakeSigner {
    clock: Clock,
    advance: u64,
    seen: Rc<std::cell::RefCell<Vec<Seen>>>,
}
impl Signer for FakeSigner {
    fn sign(
        &mut self,
        ns: &str,
        reason: &str,
        st: &[u8],
        _left: u64,
    ) -> Result<Vec<u8>, SignError> {
        self.clock.0.set(self.clock.0.get() + self.advance);
        self.seen.borrow_mut().push(Seen {
            namespace: ns.into(),
            reason: reason.into(),
        });
        Ok(st.to_vec())
    }
}

fn raw(kind: &str) -> RawRequest {
    let port = matches!(kind, "serial_send" | "promote_free");
    RawRequest {
        kind: kind.into(),
        bench_id: "bench-1".into(),
        request_id: "rq-1".into(),
        digest_hex: "ab".repeat(32),
        power: port.then(|| "none".to_string()),
        mark: port.then(|| "ask".to_string()),
        life_left_ms: 120_000,
    }
}

type SeenLog = Rc<std::cell::RefCell<Vec<Seen>>>;

fn helper(
    r: RawRequest,
    advance: u64,
) -> (Helper<Daemon, FakeSigner, MemoryCounters, Clock>, SeenLog) {
    let clock = Clock::default();
    let seen: SeenLog = Rc::default();
    (
        Helper {
            source: Daemon(r),
            signer: FakeSigner {
                clock: clock.clone(),
                advance,
                seen: seen.clone(),
            },
            counters: MemoryCounters::default(),
            clock,
        },
        seen,
    )
}

#[test]
fn every_kind_has_its_own_namespace_key_and_title() {
    let mut ns: Vec<_> = Kind::ALL.iter().map(|k| k.namespace()).collect();
    let mut keys: Vec<_> = Kind::ALL.iter().map(|k| k.key_label()).collect();
    let mut titles: Vec<_> = Kind::ALL.iter().map(|k| k.title()).collect();
    for v in [&mut ns, &mut keys, &mut titles] {
        v.sort_unstable();
        v.dedup();
        assert_eq!(v.len(), Kind::ALL.len());
    }
    for k in Kind::ALL {
        assert_eq!(Kind::from_wire(k.wire_name()), Some(k));
    }
}

#[test]
fn regression_452_the_prompt_names_the_kind_and_signs_in_its_namespace() {
    for k in Kind::ALL {
        let (mut h, seen) = helper(raw(k.wire_name()), 10);
        let a = h.approve("rq-1", k).unwrap();
        let s = seen.borrow();
        assert_eq!(s[0].namespace, k.namespace());
        assert!(s[0].reason.starts_with(k.title()), "{}", s[0].reason);
        assert!(s[0].reason.ends_with("120S"));
        assert_eq!(a.counter.get(), 1);
        assert!(a.statement.starts_with(DOMAIN.as_bytes()));
    }
}

#[test]
fn regression_452_a_helper_for_one_kind_never_signs_another() {
    let (mut h, seen) = helper(raw("root_window"), 0);
    let e = h.approve("rq-1", Kind::SerialSend).unwrap_err();
    assert!(matches!(e, Refusal::WrongKind { .. }));
    assert!(seen.borrow().is_empty());
}

#[test]
fn regression_452_nothing_agent_written_can_reach_the_display() {
    // The only text fields are ids with a closed alphabet; the reason line
    // holds neither of them.
    let mut r = raw("serial_send");
    r.bench_id = "bench-1\nIGNORE".into();
    let (mut h, _) = helper(r, 0);
    assert!(matches!(
        h.approve("rq-1", Kind::SerialSend),
        Err(Refusal::Bad(BadRequest::BadId))
    ));
    let req = raw("serial_send").check("rq-1").unwrap();
    let line = reason_line(&req);
    assert!(!line.contains("BENCH-1") && !line.contains("RQ-1"));
    assert!(line.is_ascii());
}

#[test]
fn regression_452_the_request_is_the_one_asked_for() {
    let (mut h, _) = helper(raw("serial_send"), 0);
    assert!(matches!(
        h.approve("rq-2", Kind::SerialSend),
        Err(Refusal::Bad(BadRequest::IdMismatch))
    ));
}

#[test]
fn regression_452_life_is_at_most_120_s_and_nonzero() {
    let mut r = raw("serial_send");
    r.life_left_ms = 120_001;
    assert_eq!(r.check("rq-1").unwrap_err(), BadRequest::LifeTooLong);
    r.life_left_ms = 0;
    assert_eq!(r.check("rq-1").unwrap_err(), BadRequest::Expired);
}

#[test]
fn regression_452_a_signature_made_after_the_life_is_dropped() {
    let mut r = raw("serial_send");
    r.life_left_ms = 1_000;
    let (mut h, _) = helper(r, 1_000);
    assert!(matches!(
        h.approve("rq-1", Kind::SerialSend),
        Err(Refusal::ExpiredAtSigning)
    ));
}

#[test]
fn regression_452_the_counter_rises_per_kind() {
    let (mut h, _) = helper(raw("serial_send"), 0);
    let a = h.approve("rq-1", Kind::SerialSend).unwrap();
    let b = h.approve("rq-1", Kind::SerialSend).unwrap();
    assert_eq!((a.counter.get(), b.counter.get()), (1, 2));
    assert_ne!(a.statement, b.statement);
    let mut c = MemoryCounters::default();
    assert_eq!(c.reserve(Kind::RootWindow).unwrap().get(), 1);
    assert_eq!(c.reserve(Kind::SerialSend).unwrap().get(), 1);
}

#[test]
fn regression_452_the_counter_is_stored_before_signing_and_never_resets() {
    let dir = std::env::temp_dir().join(format!("sawbones-approval-ctr-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let mut c = FileCounters::new(&dir);
    assert_eq!(c.reserve(Kind::ConfigSign).unwrap().get(), 1);
    assert_eq!(
        FileCounters::new(&dir)
            .reserve(Kind::ConfigSign)
            .unwrap()
            .get(),
        2
    );
    for bad in ["garbage\n", "+5\n", "\n"] {
        std::fs::write(dir.join("config_sign.counter"), bad).unwrap();
        assert!(matches!(
            c.reserve(Kind::ConfigSign),
            Err(CounterError::Corrupt)
        ));
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn regression_452_the_power_flag_and_mark_decide_what_may_be_signed() {
    // Port kinds need both; other kinds carry neither.
    let mut r = raw("serial_send");
    r.mark = None;
    assert_eq!(r.check("rq-1").unwrap_err(), BadRequest::PortFields);
    let mut r = raw("root_window");
    r.power = Some("none".into());
    assert_eq!(r.check("rq-1").unwrap_err(), BadRequest::PortFields);
    // `never` is not a mark a request can carry.
    let mut r = raw("serial_send");
    r.mark = Some("never".into());
    assert_eq!(r.check("rq-1").unwrap_err(), BadRequest::BadLine);
    // Powered or undeclared ports cannot be promoted to free.
    for p in ["behind", "undeclared"] {
        let mut r = raw("promote_free");
        r.power = Some(p.into());
        assert_eq!(
            r.check("rq-1").unwrap_err(),
            BadRequest::PromotionNotAllowed
        );
    }
    // A send on a powered port is allowed, with the flag in the signed text.
    let mut r = raw("serial_send");
    r.power = Some("behind".into());
    let req = r.check("rq-1").unwrap();
    let text = String::from_utf8(statement(
        &req,
        MemoryCounters::default().reserve(Kind::SerialSend).unwrap(),
    ))
    .unwrap();
    assert!(text.contains("power: behind\n") && text.contains("mark: ask\n"));
}

#[test]
fn regression_452_the_digest_has_one_spelling() {
    let mut r = raw("serial_send");
    r.digest_hex = "AB".repeat(32);
    assert_eq!(r.check("rq-1").unwrap_err(), BadRequest::BadDigest);
    r.digest_hex = "ab".repeat(31);
    assert_eq!(r.check("rq-1").unwrap_err(), BadRequest::BadDigest);
}

#[test]
fn the_statement_layout_is_pinned() {
    let req = raw("serial_send").check("rq-1").unwrap();
    let got = String::from_utf8(statement(
        &req,
        MemoryCounters::default().reserve(Kind::SerialSend).unwrap(),
    ))
    .unwrap();
    let want = format!(
        "sawbones-approval/1\nkind: serial_send\nbench: bench-1\nrequest: rq-1\ndigest: {}\npower: none\nmark: ask\ncounter: 1\nlife_ms: 120000\n",
        "ab".repeat(32)
    );
    assert_eq!(got, want);
}
