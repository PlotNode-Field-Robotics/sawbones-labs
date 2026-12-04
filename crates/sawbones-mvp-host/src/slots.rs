//! Which connections the daemon holds, and who gets a place.
//!
//! Pure bookkeeping, with the time passed in as a number, so the rules are
//! tested with a manual clock and no waiting.
//!
//! The rules:
//! - at most `max_total` connections, and `max_per` for one principal;
//! - one place is kept free for every configured principal that has none, so
//!   no principal can take the places another needs;
//! - a connection is never closed for being quiet: a client that says
//!   nothing for hours keeps its session;
//! - when a principal that already holds a connection needs another place
//!   (it is at its own limit, or the bench has no room left for it), its own
//!   longest-idle connection is closed with a host-written reason and the new
//!   one takes the place, so a crashed client cannot lock its owner out.
//!   Another principal's connection is never closed for it;
//! - the replaced connection's place passes to its successor at once, even in
//!   a full bench, so a restarted client is not refused for its own old
//!   session. Only one such hand-over per principal is outstanding, so the
//!   bench holds at most one thread more than its total per principal;
//! - a principal "holds a place" for the reserve exactly when it has a live
//!   connection. A replaced connection that is still ending reserves nothing:
//!   counting it would refuse a principal with no live connection while its
//!   own old one is ending (R375-6), and a handed-on one is not even counted
//!   in the total (R375-3).

use std::collections::BTreeMap;
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use crate::daemon_config::Principal;

/// Replacements one principal may make per [`REPLACE_WINDOW_MS`]. A reconnect
/// loop beyond it is refused with a fixed line instead of costing the daemon
/// a thread and three file descriptors each time.
pub const REPLACE_BUDGET: usize = 4;
/// The window of [`REPLACE_BUDGET`], in milliseconds.
pub const REPLACE_WINDOW_MS: u64 = 1000;

#[derive(Debug)]
struct Entry {
    conn: u64,
    last_ms: u64,
    evict: Arc<AtomicBool>,
    /// A second handle on the connection's socket, so the accept path can
    /// shut it down whatever its thread is doing.
    handle: Option<UnixStream>,
}

/// What [`Slots::admit`] decided.
#[derive(Debug)]
pub enum Decision {
    /// Admitted into a free place.
    Admit,
    /// Admitted; this connection of the same principal is to be closed at
    /// once by the caller (reason line, then shutdown both ways), to make the
    /// place. It stays counted until its thread has ended.
    Evict {
        /// The replaced connection.
        conn: u64,
        /// Its socket, to close from the caller's thread.
        handle: Option<UnixStream>,
    },
    /// No place for it, and closing one of the principal's own would not
    /// make one (nothing is closed), or the principal has none to close.
    Refuse,
    /// This principal has replaced too many connections too fast.
    TooFast,
}

/// A connection closed to make room whose thread has not ended yet.
#[derive(Debug)]
struct Lingering {
    who: Principal,
    conn: u64,
    /// Its place was handed to the connection that replaced it, so it does
    /// not count against the bench-wide total (at most one per principal).
    handed_on: bool,
}

/// The connections held, by principal.
#[derive(Debug)]
pub struct Slots {
    max_total: usize,
    max_per: usize,
    principals: Vec<Principal>,
    by: BTreeMap<Principal, Vec<Entry>>,
    /// Connections closed to make room whose threads have not ended yet:
    /// counted against the bench-wide total, except one per principal whose
    /// place was handed to its successor.
    lingering: Vec<Lingering>,
    /// Per principal, the start of the current replacement window and the
    /// replacements made in it.
    replaced: BTreeMap<Principal, (u64, usize)>,
}

impl Slots {
    /// Slots for `principals` with the two limits.
    #[must_use]
    pub fn new(principals: Vec<Principal>, max_total: usize, max_per: usize) -> Self {
        Slots {
            max_total,
            max_per,
            principals,
            by: BTreeMap::new(),
            lingering: Vec::new(),
            replaced: BTreeMap::new(),
        }
    }

    fn total(&self) -> usize {
        self.by.values().map(Vec::len).sum::<usize>()
            + self.lingering.iter().filter(|l| !l.handed_on).count()
    }

    /// Whether `who` may make one more replacement at `now_ms`; counts it.
    fn replacement_allowed(&mut self, who: &Principal, now_ms: u64) -> bool {
        let slot = self.replaced.entry(who.clone()).or_insert((now_ms, 0));
        if now_ms.saturating_sub(slot.0) >= REPLACE_WINDOW_MS {
            *slot = (now_ms, 0);
        }
        if slot.1 >= REPLACE_BUDGET {
            return false;
        }
        slot.1 += 1;
        true
    }

    /// Decides for a new connection `conn` of `who` at time `now_ms`; when
    /// admitted it is held from now on, `evict` is its flag to be told to
    /// close, and `handle` a second handle on its socket.
    pub fn admit(
        &mut self,
        who: &Principal,
        conn: u64,
        now_ms: u64,
        evict: Arc<AtomicBool>,
        handle: Option<UnixStream>,
    ) -> Decision {
        let mine = self.by.get(who).map_or(0, Vec::len);
        let new = Entry {
            conn,
            last_ms: now_ms,
            evict,
            handle,
        };
        if self.fits(who, mine) {
            self.by.entry(who.clone()).or_default().push(new);
            return Decision::Admit;
        }
        if mine == 0 {
            return Decision::Refuse;
        }
        // Decide whether the newcomer can be admitted at all BEFORE choosing
        // a victim: closing a working session for a connection that is then
        // refused helps nobody (R375-2). The victim's place may pass to the
        // newcomer (R369-22) unless this principal has another hand-over still
        // waiting for its thread to end, at most one per principal, so a loop
        // cannot pile up threads.
        let can_hand_over = !self.lingering.iter().any(|l| l.handed_on && l.who == *who);
        let admissible = self.fits_after(who, mine - 1, false)
            || (can_hand_over && self.fits_after(who, mine - 1, true));
        if !admissible {
            return Decision::Refuse;
        }
        if !self.replacement_allowed(who, now_ms) {
            return Decision::TooFast;
        }
        // The victim still holds its place until its thread ends; it passes
        // the place on only when the newcomer does not fit without that.
        let hand_over = !self.fits_after(who, mine - 1, false);
        let list = self.by.entry(who.clone()).or_default();
        let idx = list
            .iter()
            .enumerate()
            .min_by_key(|(_, e)| (e.last_ms, e.conn))
            .map(|(i, _)| i)
            .unwrap_or(0);
        let victim = list.remove(idx);
        victim.evict.store(true, Ordering::SeqCst);
        self.lingering.push(Lingering {
            who: who.clone(),
            conn: victim.conn,
            handed_on: hand_over,
        });
        self.by.entry(who.clone()).or_default().push(new);
        Decision::Evict {
            conn: victim.conn,
            handle: victim.handle,
        }
    }

    /// [`Self::fits`] as it would stand with `who` holding `mine_after` live
    /// connections after one of them is replaced; `hand_over`: the replaced
    /// connection's place does not count against the total.
    fn fits_after(&self, who: &Principal, mine_after: usize, hand_over: bool) -> bool {
        // The replaced connection moves from live to lingering: still counted
        // unless handed on. It is already in the total as a live connection.
        let counted = self.total().saturating_sub(usize::from(hand_over));
        let room = self.max_total.saturating_sub(counted);
        let others_without = self
            .principals
            .iter()
            .filter(|p| *p != who && !self.holds_a_place(p))
            .count();
        room > others_without && mine_after < self.max_per
    }

    /// Whether `who`, holding `mine` live connections, may take one more
    /// place now: there is room beyond one place kept for every other
    /// principal that holds none, and `who` is under its own limit.
    fn fits(&self, who: &Principal, mine: usize) -> bool {
        let room = self.max_total.saturating_sub(self.total());
        let others_without = self
            .principals
            .iter()
            .filter(|p| *p != who && !self.holds_a_place(p))
            .count();
        room > others_without && mine < self.max_per
    }

    /// Whether `p` has a live connection. A lingering one (replaced, thread
    /// not yet ended) reserves nothing: handed-on ones are not counted in the
    /// total (R375-3), and counting the others would refuse a principal with
    /// no live connection while its own old one ends (R375-6).
    fn holds_a_place(&self, p: &Principal) -> bool {
        self.by.get(p).is_some_and(|l| !l.is_empty())
    }

    /// Records that `conn` of `who` completed a message at `now_ms`.
    pub fn touch(&mut self, who: &Principal, conn: u64, now_ms: u64) {
        if let Some(e) = self
            .by
            .get_mut(who)
            .and_then(|l| l.iter_mut().find(|e| e.conn == conn))
        {
            e.last_ms = now_ms;
        }
    }

    /// Forgets `conn` (a connection whose thread has ended, replaced or not).
    pub fn remove(&mut self, who: &Principal, conn: u64) {
        self.lingering.retain(|l| l.conn != conn);
        if let Some(l) = self.by.get_mut(who) {
            l.retain(|e| e.conn != conn);
            if l.is_empty() {
                self.by.remove(who);
            }
        }
    }

    /// How many connections are held in all, those closed to make room and
    /// not yet ended included.
    #[must_use]
    pub fn held(&self) -> usize {
        self.total()
    }

    /// How many live connections `who` holds.
    #[must_use]
    pub fn held_by(&self, who: &Principal) -> usize {
        self.by.get(who).map_or(0, Vec::len)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(n: &str) -> Principal {
        Principal::new(n).unwrap()
    }

    fn flag() -> Arc<AtomicBool> {
        Arc::new(AtomicBool::new(false))
    }

    fn admit(s: &mut Slots, who: &str, conn: u64, now: u64, f: &Arc<AtomicBool>) -> Decision {
        s.admit(&p(who), conn, now, Arc::clone(f), None)
    }

    fn evicted(d: &Decision) -> Option<u64> {
        match d {
            Decision::Evict { conn, .. } => Some(*conn),
            _ => None,
        }
    }

    #[test]
    fn review_369_11_a_quiet_connection_is_never_closed_for_being_quiet() {
        let mut s = Slots::new(vec![p("a"), p("b")], 4, 2);
        let f = flag();
        assert!(matches!(admit(&mut s, "a", 1, 0, &f), Decision::Admit));
        // Hours of the manual clock pass with nothing else happening.
        s.touch(&p("b"), 9, 10 * 3600 * 1000);
        assert!(!f.load(Ordering::SeqCst));
        assert_eq!(s.held(), 1);
    }

    #[test]
    fn review_369_11_at_its_own_limit_a_principal_replaces_its_own_longest_idle() {
        let mut s = Slots::new(vec![p("a"), p("b")], 4, 2);
        let (f1, f2, f3) = (flag(), flag(), flag());
        assert!(matches!(admit(&mut s, "a", 1, 0, &f1), Decision::Admit));
        assert!(matches!(admit(&mut s, "a", 2, 10, &f2), Decision::Admit));
        // Connection 1 was used at 500: now 2 is the longest idle.
        s.touch(&p("a"), 1, 500);
        let d = admit(&mut s, "a", 3, 600, &f3);
        assert_eq!(evicted(&d), Some(2));
        assert!(f2.load(Ordering::SeqCst) && !f1.load(Ordering::SeqCst));
        assert_eq!(s.held_by(&p("a")), 2);
        // The replaced one still counts until its thread ends.
        assert_eq!(s.held(), 3);
        s.remove(&p("a"), 2);
        assert_eq!(s.held_by(&p("a")), 2);
        assert_eq!(s.held(), 2);
    }

    #[test]
    fn review_369_11_another_principals_connection_is_never_closed_for_it() {
        // Four places, two principals: a holds 2 and b holds 1.
        let mut s = Slots::new(vec![p("a"), p("b")], 4, 2);
        let (fa1, fa2, fb) = (flag(), flag(), flag());
        assert!(matches!(admit(&mut s, "b", 1, 0, &fb), Decision::Admit));
        assert!(matches!(admit(&mut s, "a", 2, 1, &fa1), Decision::Admit));
        assert!(matches!(admit(&mut s, "a", 3, 2, &fa2), Decision::Admit));
        // b is at no limit of its own but a would like more: a replaces its
        // own, whatever b's age.
        let d = admit(&mut s, "a", 4, 3, &flag());
        assert!(evicted(&d).is_some_and(|c| c == 2 || c == 3));
        assert!(!fb.load(Ordering::SeqCst), "b's connection was flagged");
        assert_eq!(s.held_by(&p("b")), 1);
        // A name outside the configuration with no room is refused and no
        // flag moves (Refuse is reachable only for such names: a configured
        // principal with no connection always has its reserved place).
        let mut t = Slots::new(vec![p("a"), p("b"), p("c")], 3, 2);
        let flags: Vec<_> = (0..3).map(|_| flag()).collect();
        for (i, n) in ["a", "b", "c"].iter().enumerate() {
            assert!(matches!(
                admit(&mut t, n, i as u64 + 1, 0, &flags[i]),
                Decision::Admit
            ));
        }
        assert!(matches!(
            admit(&mut t, "z", 9, 5, &flag()),
            Decision::Refuse
        ));
        assert!(flags.iter().all(|f| !f.load(Ordering::SeqCst)));
        assert_eq!(t.held(), 3);
    }

    #[test]
    fn review_369_3_a_place_is_kept_free_for_every_principal_that_has_none() {
        let mut s = Slots::new(vec![p("a"), p("b"), p("c")], 4, 2);
        assert!(matches!(admit(&mut s, "a", 1, 0, &flag()), Decision::Admit));
        assert!(matches!(admit(&mut s, "a", 2, 0, &flag()), Decision::Admit));
        assert!(matches!(admit(&mut s, "b", 3, 0, &flag()), Decision::Admit));
        // b's second would take c's place: b replaces its own instead, and
        // the new one takes the replaced one's place (R369-22), leaving c's
        // place alone.
        let d = admit(&mut s, "b", 4, 1, &flag());
        assert!(matches!(d, Decision::Evict { conn: 3, .. }), "{d:?}");
        // c is served with its place while b's old thread is still ending.
        assert!(matches!(admit(&mut s, "c", 5, 2, &flag()), Decision::Admit));
        s.remove(&p("b"), 3);
        assert_eq!(s.held_by(&p("b")), 1);
    }

    #[test]
    fn review_369_17_a_replaced_connection_counts_until_it_ends_and_replacements_are_rationed() {
        // Plenty of room: a at its own limit of 2 of 8 places.
        let mut s = Slots::new(vec![p("a"), p("b")], 8, 2);
        assert!(matches!(admit(&mut s, "a", 1, 0, &flag()), Decision::Admit));
        assert!(matches!(admit(&mut s, "a", 2, 0, &flag()), Decision::Admit));
        let mut next = 3;
        let mut made = 0;
        let mut refused = 0;
        // A reconnect loop within one window of the manual clock.
        for _ in 0..50 {
            match admit(&mut s, "a", next, 100, &flag()) {
                Decision::Evict { .. } => made += 1,
                Decision::TooFast => refused += 1,
                other => panic!("{other:?}"),
            }
            next += 1;
        }
        assert_eq!(made, REPLACE_BUDGET);
        assert_eq!(refused, 50 - REPLACE_BUDGET);
        // Replaced connections whose threads have not ended count in the
        // total: the bench never holds more than its limit.
        assert_eq!(s.held(), 2 + REPLACE_BUDGET);
        assert!(s.held() <= 8);
        // The window moves on: a few more are allowed again.
        assert!(matches!(
            admit(&mut s, "a", next, 100 + REPLACE_WINDOW_MS, &flag()),
            Decision::Evict { .. }
        ));
        // Ending threads frees their places.
        for c in 1..next {
            s.remove(&p("a"), c);
        }
        assert!(s.held() <= 2);
    }

    #[test]
    fn review_369_17_a_flood_never_makes_the_bench_hold_more_than_its_total() {
        let mut s = Slots::new(vec![p("a"), p("b")], 4, 4);
        let mut ending: Vec<u64> = Vec::new();
        for t in 0..200u64 {
            let next = t + 1;
            // A replaced connection's thread ends one step after it was told.
            for c in ending.drain(..) {
                s.remove(&p("a"), c);
            }
            if let Decision::Evict { conn, .. } = admit(&mut s, "a", next, t * 300, &flag()) {
                ending.push(conn);
            }
            assert!(s.held() <= 4, "held {} at step {t}", s.held());
        }
        // b still has its place after the flood.
        for c in ending.drain(..) {
            s.remove(&p("a"), c);
        }
        assert!(matches!(
            admit(&mut s, "b", 9999, 60_000, &flag()),
            Decision::Admit
        ));
    }

    #[test]
    fn regression_374_a_replacement_loop_does_not_get_another_principal_refused() {
        // R369-20. Three principals, three places in all, b holds one. This
        // is the scenario of the issue (a loop of replacements must not get
        // another principal refused); the rule that keeps it true is the
        // hand-over, tested above, and the model check below.
        let mut s = Slots::new(vec![p("a"), p("b"), p("c")], 3, 3);
        assert!(matches!(admit(&mut s, "b", 1, 0, &flag()), Decision::Admit));
        assert!(matches!(admit(&mut s, "a", 2, 0, &flag()), Decision::Admit));
        // a's loop: the first replacement hands the place on; the second is
        // refused for now (a hand-over is still outstanding) and closes
        // nothing.
        let d = admit(&mut s, "a", 3, 1, &flag());
        assert!(matches!(d, Decision::Evict { conn: 2, .. }), "{d:?}");
        let d = admit(&mut s, "a", 4, 2, &flag());
        assert!(matches!(d, Decision::Refuse), "{d:?}");
        assert_eq!(s.held_by(&p("a")), 1);
        // c, holding nothing, is not refused because of a's loop.
        assert!(matches!(admit(&mut s, "c", 5, 3, &flag()), Decision::Admit));
        assert!(s.held() <= 3, "held {}", s.held());
    }

    #[test]
    fn regression_374_a_handed_on_lingering_connection_reserves_no_ghost_place() {
        // R375-3. Three places, three principals, up to three each.
        let mut s = Slots::new(vec![p("a"), p("b"), p("c")], 3, 3);
        assert!(matches!(admit(&mut s, "b", 1, 0, &flag()), Decision::Admit));
        assert!(matches!(admit(&mut s, "a", 2, 0, &flag()), Decision::Admit));
        // a restarts: 2 is replaced and its place handed on to 3.
        let d = admit(&mut s, "a", 3, 10, &flag());
        assert!(matches!(d, Decision::Evict { conn: 2, .. }), "{d:?}");
        // a's new client goes away at once while 2's thread is still ending.
        s.remove(&p("a"), 3);
        // b opens a second session. a's handed-on lingering connection is not
        // counted, so it reserves nothing: b may take that room only if a's
        // place is kept some other way.
        let d = admit(&mut s, "b", 4, 20, &flag());
        // 2's thread ends.
        s.remove(&p("a"), 2);
        // c and a hold nothing: both must be served, whatever b was told.
        let dc = admit(&mut s, "c", 5, 30, &flag());
        assert!(
            matches!(dc, Decision::Admit),
            "c, holding nothing, was refused: {dc:?} (b's second was {d:?})"
        );
        let da = admit(&mut s, "a", 6, 40, &flag());
        assert!(
            matches!(da, Decision::Admit),
            "a, holding nothing, was refused: {da:?}"
        );
    }

    #[test]
    fn regression_374_a_principal_with_no_live_connection_is_not_refused_while_its_old_one_ends() {
        // R375-6. Two principals, three places, one each.
        let mut s = Slots::new(vec![p("a"), p("b")], 3, 1);
        assert!(matches!(admit(&mut s, "a", 1, 0, &flag()), Decision::Admit));
        assert!(matches!(admit(&mut s, "b", 2, 0, &flag()), Decision::Admit));
        // a's restart: room to spare, so 1 stays counted while it ends.
        let d = admit(&mut s, "a", 3, 10, &flag());
        assert!(matches!(d, Decision::Evict { conn: 1, .. }), "{d:?}");
        // a's new client quits; a has no live connection, 1 still ending.
        s.remove(&p("a"), 3);
        // b restarts: a, holding no live connection, needs its place kept,
        // so b's old connection must pass its place on rather than stay
        // counted too.
        let d = admit(&mut s, "b", 4, 20, &flag());
        assert!(matches!(d, Decision::Evict { conn: 2, .. }), "{d:?}");
        // a reconnects while both old threads are still ending: served.
        let d = admit(&mut s, "a", 5, 30, &flag());
        assert!(
            matches!(d, Decision::Admit),
            "a, with no live connection, was refused: {d:?}"
        );
    }

    /// A seeded random model check of the reserve (fixed seed): 5000 runs of
    /// 40 steps over 2 to 4 principals with random admits, hang-ups and
    /// replaced threads ending. Properties: a principal with no LIVE
    /// connection is never refused, and threads (live plus every lingering
    /// one) never exceed the total plus one per principal. Measured with
    /// this test by mutating the code it tests: 0 on the code as it is; 344
    /// violations when any non-handed lingering connection holds a place
    /// (the rule of b491a95); 1413 when any lingering connection does (the
    /// rule of c43d8b6); 20874 with no reserve at all; and 26325 thread-bound
    /// breaks with unlimited hand-overs.
    #[test]
    fn regression_374_model_check_a_principal_without_a_live_connection_is_never_refused() {
        let mut seed: u64 = 0x9e37_79b9_7f4a_7c15;
        let mut rnd = move |n: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % n
        };
        let names = ["a", "b", "c", "d"];
        let mut first: Option<String> = None;
        let (mut violations, mut bound_breaks) = (0u64, 0u64);
        for _ in 0..5000 {
            let np = 2 + usize::try_from(rnd(3)).unwrap();
            // The configuration requires max_connections >= principals.
            let max_total = np + usize::try_from(rnd(4)).unwrap();
            let max_per = 1 + usize::try_from(rnd(u64::try_from(max_total).unwrap())).unwrap();
            let ps: Vec<Principal> = names[..np].iter().map(|n| p(n)).collect();
            let mut s = Slots::new(ps.clone(), max_total, max_per);
            let mut live: Vec<(usize, u64)> = Vec::new();
            let mut ling: Vec<(usize, u64)> = Vec::new();
            let mut next = 1u64;
            let mut t = 0u64;
            let mut trace = format!("np={np} total={max_total} per={max_per}:");
            for _ in 0..40 {
                t += 1 + rnd(400);
                match rnd(4) {
                    0 | 1 => {
                        let w = usize::try_from(rnd(u64::try_from(np).unwrap())).unwrap();
                        // No LIVE connection (lingering ones are allowed).
                        let none = !live.iter().any(|x| x.0 == w);
                        let c = next;
                        next += 1;
                        let d = s.admit(&ps[w], c, t, flag(), None);
                        trace.push_str(&format!(" admit({},{c})={d:?}", names[w]));
                        match d {
                            Decision::Admit => live.push((w, c)),
                            Decision::Evict { conn, .. } => {
                                live.retain(|x| x.1 != conn);
                                ling.push((w, conn));
                                live.push((w, c));
                            }
                            Decision::Refuse | Decision::TooFast => {
                                if none {
                                    violations += 1;
                                    first.get_or_insert_with(|| trace.clone());
                                }
                            }
                        }
                    }
                    2 if !live.is_empty() => {
                        let i = usize::try_from(rnd(u64::try_from(live.len()).unwrap())).unwrap();
                        let (w, c) = live.remove(i);
                        s.remove(&ps[w], c);
                        trace.push_str(&format!(" hangup({},{c})", names[w]));
                    }
                    3 if !ling.is_empty() => {
                        let i = usize::try_from(rnd(u64::try_from(ling.len()).unwrap())).unwrap();
                        let (w, c) = ling.remove(i);
                        s.remove(&ps[w], c);
                        trace.push_str(&format!(" ends({},{c})", names[w]));
                    }
                    _ => {}
                }
                if live.len() + ling.len() > max_total + np {
                    bound_breaks += 1;
                }
            }
        }
        assert_eq!(violations, 0, "first: {first:?}");
        assert_eq!(bound_breaks, 0);
    }

    #[test]
    fn regression_374_two_back_to_back_restarts_in_a_full_bench_leave_a_session() {
        // R375-2. Three places, three principals, one place each: a full bench.
        let mut s = Slots::new(vec![p("a"), p("b"), p("c")], 3, 3);
        let (f1, f2, f3) = (flag(), flag(), flag());
        assert!(matches!(admit(&mut s, "a", 1, 0, &f1), Decision::Admit));
        assert!(matches!(admit(&mut s, "b", 2, 0, &flag()), Decision::Admit));
        assert!(matches!(admit(&mut s, "c", 3, 0, &flag()), Decision::Admit));
        // First restart: a's old session is replaced, the newcomer served.
        let d = admit(&mut s, "a", 4, 10, &f2);
        assert!(matches!(d, Decision::Evict { conn: 1, .. }), "{d:?}");
        // Second restart before the old thread has ended: it cannot be
        // admitted, so it is refused and NOTHING is closed: a keeps the
        // session it has.
        let d = admit(&mut s, "a", 5, 11, &f3);
        assert!(matches!(d, Decision::Refuse), "{d:?}");
        assert!(!f2.load(Ordering::SeqCst), "the working session was closed");
        assert!(!f3.load(Ordering::SeqCst));
        assert_eq!(s.held_by(&p("a")), 1);
        // The old thread ends; the retry is admitted, replacing the session.
        s.remove(&p("a"), 1);
        let d = admit(&mut s, "a", 6, 12, &flag());
        assert!(matches!(d, Decision::Evict { conn: 4, .. }), "{d:?}");
        assert_eq!(s.held_by(&p("a")), 1);
        // The other principals were never touched.
        assert_eq!(s.held_by(&p("b")) + s.held_by(&p("c")), 2);
    }

    #[test]
    fn regression_374_a_replacement_blocked_only_by_its_own_lingering_connection_is_admitted() {
        // R369-22. Two principals, two places, one each, a full bench.
        // a's client is restarted: its new connection is served at once.
        let f_old = flag();
        let mut t = Slots::new(vec![p("a"), p("b")], 2, 1);
        assert!(matches!(admit(&mut t, "a", 1, 0, &f_old), Decision::Admit));
        assert!(matches!(admit(&mut t, "b", 2, 0, &flag()), Decision::Admit));
        let d = admit(&mut t, "a", 3, 10, &flag());
        assert!(matches!(d, Decision::Evict { conn: 1, .. }), "{d:?}");
        assert!(f_old.load(Ordering::SeqCst));
        assert_eq!(t.held_by(&p("a")), 1);
        // b's place was never touched, and the bench is not over its total
        // once the old thread has ended.
        assert_eq!(t.held_by(&p("b")), 1);
        t.remove(&p("a"), 1);
        assert_eq!(t.held(), 2);
        // Another principal's connection is still not closed for it: b, at
        // its own limit, replaces its own.
        let d = admit(&mut t, "b", 9, 20, &flag());
        assert!(matches!(d, Decision::Evict { conn: 2, .. }), "{d:?}");
    }

    #[test]
    fn regression_374_only_one_hand_over_per_principal_is_outstanding() {
        // The place a replaced connection leaves passes on only once at a
        // time, so a loop cannot pile up threads. Threads are counted
        // honestly here: live plus EVERY lingering connection, handed on or
        // not (`held()` leaves handed-on ones out).
        let mut s = Slots::new(vec![p("a"), p("b")], 2, 1);
        assert!(matches!(admit(&mut s, "a", 1, 0, &flag()), Decision::Admit));
        assert!(matches!(admit(&mut s, "b", 2, 0, &flag()), Decision::Admit));
        let mut max_threads = 0;
        for t in 0..40u64 {
            // The replaced thread of two steps ago has ended by now.
            if t >= 2 {
                s.remove(&p("a"), t + 1);
            }
            let _ = admit(&mut s, "a", t + 3, t * 300, &flag());
            let threads = s.by.values().map(Vec::len).sum::<usize>() + s.lingering.len();
            max_threads = max_threads.max(threads);
        }
        // The total is 2; one hand-over adds one thread.
        assert!(max_threads <= 3, "threads {max_threads}");
    }
}
