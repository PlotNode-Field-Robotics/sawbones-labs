//! The helper's one operation: fetch, check, count, show, sign, and refuse
//! to hand back a signature that outlived its request.

use crate::counter::{Counter, CounterError, CounterStore};
use crate::kind::Kind;
use crate::request::{BadRequest, RawRequest, Request};
use crate::statement::{reason_line, statement};

/// Where the request comes from: the daemon, never the agent.
pub trait RequestSource {
    /// Fetches the request with this id from the daemon.
    ///
    /// # Errors
    /// [`SourceError`] if the daemon cannot be reached or does not know it.
    fn fetch(&mut self, request_id: &str) -> Result<RawRequest, SourceError>;
}

/// The daemon could not give the request.
#[derive(Debug, thiserror::Error)]
#[error("daemon did not give the request: {0}")]
pub struct SourceError(pub String);

/// A monotonic clock in milliseconds. Not the wall clock: setting the wall
/// clock back must not stretch a request's life.
pub trait Monotonic {
    /// Milliseconds since some fixed point; never goes backwards.
    fn now_ms(&self) -> u64;
}

/// The real monotonic clock.
#[derive(Debug)]
pub struct SystemMonotonic(std::time::Instant);

impl Default for SystemMonotonic {
    fn default() -> Self {
        Self(std::time::Instant::now())
    }
}

impl Monotonic for SystemMonotonic {
    fn now_ms(&self) -> u64 {
        u64::try_from(self.0.elapsed().as_millis()).unwrap_or(u64::MAX)
    }
}

/// What a backend does: shows the prompt and signs. The Mac backend, which
/// holds the keys and shows the system prompt, is the part that must be
/// proven on the owner's Mac. The library only decides what it is given.
pub trait Signer {
    /// Signs `statement` with the key for `namespace`, showing `reason` on
    /// the prompt. Returns the OpenSSH signature. The backend must dismiss
    /// the prompt after `remaining_ms` milliseconds; the helper also drops
    /// any signature that arrives later.
    ///
    /// # Errors
    /// [`SignError`] if the owner declines, the prompt times out or the key
    /// cannot be used.
    fn sign(
        &mut self,
        namespace: &str,
        reason: &str,
        statement: &[u8],
        remaining_ms: u64,
    ) -> Result<Vec<u8>, SignError>;
}

/// The signer did not produce a signature.
#[derive(Debug, thiserror::Error)]
#[error("not signed: {0}")]
pub struct SignError(pub String);

/// A finished approval, ready to go back to the daemon.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Approval {
    /// The kind approved.
    pub kind: Kind,
    /// The request approved.
    pub request_id: String,
    /// The counter signed.
    pub counter: Counter,
    /// The bytes that were signed.
    pub statement: Vec<u8>,
    /// The OpenSSH signature over them.
    pub signature: Vec<u8>,
}

/// Why nothing was signed. Closed.
#[derive(Debug, thiserror::Error)]
pub enum Refusal {
    /// The daemon did not give the request.
    #[error(transparent)]
    Source(#[from] SourceError),
    /// The request failed a shape check.
    #[error("bad request: {0}")]
    Bad(#[from] BadRequest),
    /// The request is of another kind than the one this call is for. A
    /// helper started for a send never signs a root window.
    #[error("wrong kind: asked for {asked}, daemon says {got}")]
    WrongKind {
        /// The kind the caller expected.
        asked: &'static str,
        /// The kind the daemon's request has.
        got: &'static str,
    },
    /// The counter could not be taken.
    #[error(transparent)]
    Counter(#[from] CounterError),
    /// The signer gave no signature.
    #[error(transparent)]
    Sign(#[from] SignError),
    /// The 120 s ran out while the prompt was up. The signature is dropped.
    #[error("request expired while the prompt was open")]
    ExpiredAtSigning,
}

/// The helper, with its four collaborators.
#[derive(Debug)]
pub struct Helper<R, S, C, K> {
    /// Where requests come from.
    pub source: R,
    /// What shows the prompt and signs.
    pub signer: S,
    /// The counters.
    pub counters: C,
    /// The clock.
    pub clock: K,
}

impl<R: RequestSource, S: Signer, C: CounterStore, K: Monotonic> Helper<R, S, C, K> {
    /// Approves the daemon's request `request_id`, which must be of kind
    /// `expect`.
    ///
    /// # Errors
    /// A [`Refusal`]; nothing is returned that could be used after one.
    pub fn approve(&mut self, request_id: &str, expect: Kind) -> Result<Approval, Refusal> {
        // Read before the fetch: the daemon counted the life before it
        // replied, so the wait for the reply must not add to it.
        let fetched_at = self.clock.now_ms();
        let raw = self.source.fetch(request_id)?;
        let req: Request = raw.check(request_id)?;
        if req.kind != expect {
            return Err(Refusal::WrongKind {
                asked: expect.wire_name(),
                got: req.kind.wire_name(),
            });
        }
        let deadline = fetched_at.saturating_add(req.life_ms);
        // Stored before the signature is made; a failure after this burns
        // the number.
        let counter = self.counters.reserve(req.kind)?;
        let bytes = statement(&req, counter);
        let remaining_ms = deadline.saturating_sub(self.clock.now_ms());
        if remaining_ms == 0 {
            return Err(Refusal::ExpiredAtSigning);
        }
        let signature = self.signer.sign(
            req.kind.namespace(),
            &reason_line(&req),
            &bytes,
            remaining_ms,
        )?;
        if self.clock.now_ms() >= deadline {
            return Err(Refusal::ExpiredAtSigning);
        }
        Ok(Approval {
            kind: req.kind,
            request_id: req.request_id,
            counter,
            statement: bytes,
            signature,
        })
    }
}
