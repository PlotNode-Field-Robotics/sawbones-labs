//! # sawbones-approval-helper: PROVISIONAL
//!
//! The library side of the Mac approval helper (#452, design section 23
//! question 13, and #330's conditions for every signature kind).
//!
//! What it decides, in code:
//!
//! - **One key and namespace per kind** ([`Kind`]), the prompt opening with
//!   fixed words for that kind.
//! - **No agent-written purpose on the display.** A [`Request`] has no
//!   free-text field; the reason line is built from fixed words, closed
//!   power and mark words, and a digest prefix ([`reason_line`]).
//! - **The helper fetches the request from the daemon** ([`RequestSource`])
//!   and is told only an id and the kind it was started for.
//! - **120 s** on a monotonic clock, counted from the fetch; a signature
//!   made after that is dropped ([`Refusal::ExpiredAtSigning`]).
//! - **A per-kind counter**, stored before signing ([`CounterStore`]).
//! - **The energy line replaced by the power flag and the mark.** Nothing is
//!   signed for a `never` port or a promotion of a port that is not declared
//!   free of power.
//!
//! What it does not do, and what the proof on the owner's Mac must show: the
//! [`Signer`] that holds the keys, sets the prompt's reason line and is the
//! only thing that can use them; that the agent's client cannot use the keys
//! and cannot replace the helper. Verifying on the brain is a separate
//! change. Until that proof, the worst case in design section 9.7 stands.

mod counter;
mod helper;
mod kind;
mod request;
mod statement;

pub use counter::{Counter, CounterError, CounterStore, FileCounters, MemoryCounters};
pub use helper::{
    Approval, Helper, Monotonic, Refusal, RequestSource, SignError, Signer, SourceError,
    SystemMonotonic,
};
pub use kind::Kind;
pub use request::{
    BadRequest, MarkLine, PowerLine, RawRequest, Request, MAX_ID_BYTES, MAX_LIFE_MS,
};
pub use statement::{reason_line, statement, DOMAIN};
