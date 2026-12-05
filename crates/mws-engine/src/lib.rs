//! # mws-engine (PROVISIONAL)
//!
//! The MCP write-safety (MWS) engine shared by S.A.W. and FlynnOS (#538).
//! It holds the generic half of phase B and nothing hardware-specific:
//!
//! - **plan, then commit**: an ordered list of steps is checked with no
//!   effect; a fully valid list gets a single-use plan id with an expiry,
//!   bound to the principal, and a digest over the steps, the versions read
//!   and the vocabulary. The commit checks the idempotency key first and
//!   refuses a stale read as a conflict carrying the current state, never a
//!   silent overwrite.
//! - **idempotency keys**, scoped per principal and bound to the request
//!   digest; a replay returns the first receipt.
//! - **a journal behind a trait**: intent before any effect, hash-chained,
//!   one writer, settled after a crash. A file journal is the default.
//! - **version tokens** (`v:` and `pv:`) and the **write-result/0.1**
//!   result and receipt shapes.
//! - **holds** with a time to live, for several agents.
//! - a **domain plug-in** trait the host implements per step kind, and a
//!   hook the host runs before and after each step (S.A.W.'s taint latch
//!   plugs in there).
//!
//! The modules move here from `sawbones-mvp-host` in staged pull requests;
//! this first one only creates the crate and the CI check that keeps it
//! free of S.A.W. dependencies.
//!
//! ## Stability
//!
//! The API is provisional. Breaking changes are announced in `CHANGELOG.md`
//! (and an issue) before they merge, and releases are tagged `mws-vX.Y.Z`
//! so that other projects can pin a commit or tag with a git dependency.

/// The crate's version, as built.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

#[cfg(test)]
mod tests {
    #[test]
    fn version_is_set() {
        assert!(!super::VERSION.is_empty());
    }
}
