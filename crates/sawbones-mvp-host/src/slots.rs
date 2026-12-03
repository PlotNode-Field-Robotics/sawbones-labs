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
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use crate::daemon_config::Principal;

#[derive(Debug)]
struct Entry {
    conn: u64,
    last_ms: u64,
    evict: Arc<AtomicBool>,
}

/// What [`Slots::admit`] decided.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    /// Admitted into a free place.
    Admit,
    /// Admitted; this connection of the same principal was closed to make
    /// the place.
    Evict(u64),
    /// No place, and none of this principal's own to take.
    Refuse,
}

/// The connections held, by principal.
#[derive(Debug)]
pub struct Slots {
    max_total: usize,
    max_per: usize,
    principals: Vec<Principal>,
    by: BTreeMap<Principal, Vec<Entry>>,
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
        }
    }

    fn total(&self) -> usize {
        self.by.values().map(Vec::len).sum()
    }

    /// Decides for a new connection `conn` of `who` at time `now_ms`; when
    /// admitted it is held from now on, and `evict` is its flag to be told to
    /// close.
    pub fn admit(
        &mut self,
        who: &Principal,
        conn: u64,
        now_ms: u64,
        evict: Arc<AtomicBool>,
    ) -> Decision {
        let mine = self.by.get(who).map_or(0, Vec::len);
        let others_without = self
            .principals
            .iter()
            .filter(|p| *p != who && self.by.get(*p).is_none_or(Vec::is_empty))
            .count();
        let room = self.max_total.saturating_sub(self.total());
        let fits = room > others_without && mine < self.max_per;
        let new = Entry {
            conn,
            last_ms: now_ms,
            evict,
        };
        if fits {
            self.by.entry(who.clone()).or_default().push(new);
            return Decision::Admit;
        }
        // Closing one of its own gives back one place and one of its count.
        let after_fits = room + 1 > others_without && mine.saturating_sub(1) < self.max_per;
        if mine == 0 || !after_fits {
            return Decision::Refuse;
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
        list.push(new);
        Decision::Evict(victim.conn)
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

    /// Forgets `conn` (a connection that ended; a no-op for one already
    /// closed to make room).
    pub fn remove(&mut self, who: &Principal, conn: u64) {
        if let Some(l) = self.by.get_mut(who) {
            l.retain(|e| e.conn != conn);
            if l.is_empty() {
                self.by.remove(who);
            }
        }
    }

    /// How many connections are held in all.
    #[must_use]
    pub fn held(&self) -> usize {
        self.total()
    }

    /// How many `who` holds.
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

    #[test]
    fn review_369_11_a_quiet_connection_is_never_closed_for_being_quiet() {
        let mut s = Slots::new(vec![p("a"), p("b")], 4, 2);
        let f = flag();
        assert_eq!(s.admit(&p("a"), 1, 0, Arc::clone(&f)), Decision::Admit);
        // Hours of the manual clock pass with nothing else happening.
        s.touch(&p("b"), 9, 10 * 3600 * 1000);
        assert!(!f.load(Ordering::SeqCst));
        assert_eq!(s.held(), 1);
    }

    #[test]
    fn review_369_11_at_its_own_limit_a_principal_replaces_its_own_longest_idle() {
        let mut s = Slots::new(vec![p("a"), p("b")], 4, 2);
        let (f1, f2, f3) = (flag(), flag(), flag());
        assert_eq!(s.admit(&p("a"), 1, 0, Arc::clone(&f1)), Decision::Admit);
        assert_eq!(s.admit(&p("a"), 2, 10, Arc::clone(&f2)), Decision::Admit);
        // Connection 1 was used at 500: now 2 is the longest idle.
        s.touch(&p("a"), 1, 500);
        assert_eq!(
            s.admit(&p("a"), 3, 600, Arc::clone(&f3)),
            Decision::Evict(2)
        );
        assert!(f2.load(Ordering::SeqCst) && !f1.load(Ordering::SeqCst));
        assert_eq!(s.held_by(&p("a")), 2);
        // The evicted one ending later changes nothing.
        s.remove(&p("a"), 2);
        assert_eq!(s.held_by(&p("a")), 2);
    }

    #[test]
    fn review_369_11_another_principals_connection_is_never_closed_for_it() {
        // Three places, two principals: a holds 2, b holds 1 (its reserve).
        let mut s = Slots::new(vec![p("a"), p("b")], 3, 2);
        let fb = flag();
        assert_eq!(s.admit(&p("b"), 1, 0, Arc::clone(&fb)), Decision::Admit);
        assert_eq!(s.admit(&p("a"), 2, 1, flag()), Decision::Admit);
        assert_eq!(s.admit(&p("a"), 3, 2, flag()), Decision::Admit);
        // b has one and a third connection of b wants a place: b's own is
        // taken, a's is not.
        let fa = flag();
        assert_eq!(s.admit(&p("b"), 4, 3, flag()), Decision::Evict(1));
        assert!(fb.load(Ordering::SeqCst));
        assert!(!fa.load(Ordering::SeqCst));
        assert_eq!(s.held_by(&p("a")), 2);
        // A principal with nothing of its own and no room is refused, never
        // given another's place.
        let mut t = Slots::new(vec![p("a"), p("b"), p("c")], 3, 2);
        for (i, n) in ["a", "b", "c"].iter().enumerate() {
            assert_eq!(t.admit(&p(n), i as u64 + 1, 0, flag()), Decision::Admit);
        }
        let fa = flag();
        assert_eq!(t.admit(&p("z"), 9, 5, Arc::clone(&fa)), Decision::Refuse);
        assert!(!fa.load(Ordering::SeqCst));
        assert_eq!(t.held(), 3);
    }

    #[test]
    fn review_369_3_a_place_is_kept_free_for_every_principal_that_has_none() {
        let mut s = Slots::new(vec![p("a"), p("b"), p("c")], 4, 2);
        assert_eq!(s.admit(&p("a"), 1, 0, flag()), Decision::Admit);
        assert_eq!(s.admit(&p("a"), 2, 0, flag()), Decision::Admit);
        assert_eq!(s.admit(&p("b"), 3, 0, flag()), Decision::Admit);
        // b's second would take c's place: b replaces its own instead.
        assert_eq!(s.admit(&p("b"), 4, 1, flag()), Decision::Evict(3));
        // c is served.
        assert_eq!(s.admit(&p("c"), 5, 2, flag()), Decision::Admit);
        assert_eq!(s.held(), 4);
    }
}
