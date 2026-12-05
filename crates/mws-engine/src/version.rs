//! Versions (#538).
//!
//! A [`Version`] is opaque to the engine: it compares two of them and echoes
//! them, nothing else. The domain supplies them
//! ([`crate::domain::Domain::current_version`]). FlynnOS returns its ledger's
//! per-item counter; S.A.W. uses the minted `v:`/`pv:` tokens, which move here
//! as a helper in a later pull request.

use serde::{Deserialize, Serialize};
use std::fmt;

/// An opaque version of whatever a step touches.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Version(pub String);

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}
