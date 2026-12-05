//! The step format (#538).
//!
//! A plan is an ordered list of [`Step`]s. A step can name a batch-local
//! handle with `"as": "$e1"`; later steps in the same plan may use `"$e1"`
//! wherever an id goes, and the engine replaces it with the real id when the
//! step that made it has run.
//!
//! `for_each` is reserved: a step that carries it is refused with
//! `not_supported` until repetition is built, so adding it later is not a
//! breaking change.

use crate::hold::Fence;
use crate::version::Version;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::BTreeMap;

/// The prefix of a batch-local handle.
pub const HANDLE_PREFIX: char = '$';

/// One step of a plan, as the caller sent it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Step {
    /// The step kind, from the domain's vocabulary.
    pub kind: String,
    /// What the step touches, if anything. May be a batch-local handle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    /// The step's arguments. String values may be batch-local handles.
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub args: Map<String, Value>,
    /// The version the caller read; a different current version at commit is
    /// a conflict.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub if_version: Option<Version>,
    /// The batch-local handle this step's result is bound to (`$name`).
    #[serde(default, rename = "as", skip_serializing_if = "Option::is_none")]
    pub bind: Option<String>,
    /// The fences of holds the caller holds, by target, for every held
    /// target the step writes (a link step may write two).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub fences: BTreeMap<String, Fence>,
    /// Reserved: repeat the step once per value. Refused as `not_supported`
    /// until built.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub for_each: Option<Value>,
}

/// Whether a string is a batch-local handle (`$` and at least one of
/// `[A-Za-z0-9_-]`).
#[must_use]
pub fn is_handle(s: &str) -> bool {
    let mut chars = s.chars();
    chars.next() == Some(HANDLE_PREFIX)
        && !s[1..].is_empty()
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn as_field_round_trips_and_unknown_fields_are_refused() {
        let s: Step = serde_json::from_value(serde_json::json!({
            "kind": "item.create", "as": "$e1", "args": {"title": "Epic"}
        }))
        .unwrap();
        assert_eq!(s.bind.as_deref(), Some("$e1"));
        assert_eq!(serde_json::to_value(&s).unwrap()["as"], "$e1");
        assert!(serde_json::from_value::<Step>(serde_json::json!({
            "kind": "item.create", "bogus": 1
        }))
        .is_err());
    }

    #[test]
    fn handles() {
        assert!(is_handle("$e1"));
        assert!(is_handle("$child_2"));
        assert!(!is_handle("$"));
        assert!(!is_handle("e1"));
        assert!(!is_handle("$e 1"));
    }
}
