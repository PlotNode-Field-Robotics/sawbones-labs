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
//!   Another principal's connection is never closed for it.

use std::collections::BTreeMap;
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use crate::daemon_config::Principal;

/// Replacements one principal may make per [`REPLACE_WINDOW_MS`]. A reconnect
/// loop beyond it is refused with a fixed line instead of costing the daemon
/// a thread and two file descriptors each time.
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
    /// The principal's own connection was closed to make room but the bench
    /// has no spare place for the new one until that one has ended: the new
    /// connection is refused, and a retry succeeds.
    Retry {
        /// The replaced connection.
        conn: u64,
        /// Its socket, to close from the caller's thread.
        handle: Option<UnixStream>,
    },
    /// No place, and none of this principal's own to take.
    Refuse,
    /// This principal has replaced too many connections too fast.
    TooFast,
}

/// The connections held, by principal.
#[derive(Debug)]
pub struct Slots {
    max_total: usize,
    max_per: usize,
    principals: Vec<Principal>,
    by: BTreeMap<Principal, Vec<Entry>>,
    /// Connections closed to make room whose threads have not ended yet:
    /// still counted against the bench-wide total.
    lingering: Vec<(Principal, u64)>,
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
        self.by.values().map(Vec::len).sum::<usize>() + self.lingering.len()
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
        let others_without = self
            .principals
            .iter()
            .filter(|p| *p != who && self.by.get(*p).is_none_or(Vec::is_empty))
            .count();
        let room = self.max_total.saturating_sub(self.total());
        let new = Entry {
            conn,
            last_ms: now_ms,
            evict,
            handle,
        };
        if room > others_without && mine < self.max_per {
            self.by.entry(who.clone()).or_default().push(new);
            return Decision::Admit;
        }
        if mine == 0 {
            return Decision::Refuse;
        }
        if !self.replacement_allowed(who, now_ms) {
            return Decision::TooFast;
        }
        let list = self.by.entry(who.clone()).or_default();
        let idx = list
            .iter()
            .enumerate()
            .min_by_key(|(_, e)| (e.last_ms, e.conn))
            .map(|(i, _)| i)
            .unwrap_or(0);
        let victim = list.remove(idx);
        victim.evict.store(true, Ordering::SeqCst);
        self.lingering.push((who.clone(), victim.conn));
        // The victim still holds its place until its thread ends, so the
        // new connection needs a spare place besides.
        let room = self.max_total.saturating_sub(self.total());
        let others_without = self
            .principals
            .iter()
            .filter(|p| *p != who && self.by.get(*p).is_none_or(Vec::is_empty))
            .count();
        let mine_now = self.by.get(who).map_or(0, Vec::len);
        if room > others_without && mine_now < self.max_per {
            self.by.entry(who.clone()).or_default().push(new);
            Decision::Evict {
                conn: victim.conn,
                handle: victim.handle,
            }
        } else {
            Decision::Retry {
                conn: victim.conn,
                handle: victim.handle,
            }
        }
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
        self.lingering.retain(|(_, c)| *c != conn);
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
        // the replaced one, still counted, leaves c's place alone.
        let d = admit(&mut s, "b", 4, 1, &flag());
        assert!(matches!(d, Decision::Retry { conn: 3, .. }), "{d:?}");
        // The replaced connection's thread ends; b retries and c is served,
        // each with its place.
        s.remove(&p("b"), 3);
        assert!(matches!(admit(&mut s, "b", 6, 2, &flag()), Decision::Admit));
        assert!(matches!(admit(&mut s, "c", 5, 2, &flag()), Decision::Admit));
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
            match admit(&mut s, "a", next, t * 300, &flag()) {
                Decision::Evict { conn, .. } | Decision::Retry { conn, .. } => ending.push(conn),
                _ => {}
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
}
