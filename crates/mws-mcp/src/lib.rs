//! # mws-mcp (PROVISIONAL)
//!
//! The MCP server surface for [`mws_engine`] (#538): the generic
//! write-safety tools (`plan`, `invoke_safe`, `session_query` by
//! idempotency key, `hold.acquire` and `hold.release`), generic over the
//! engine's domain plug-in.
//!
//! The server loop will be the official Rust MCP SDK (`rmcp`) with its
//! default features off (no `chrono`), behind an adapter so that the tool
//! logic stays SDK-free. It is never vendored: its build script sets git's
//! hooks path two folders above its manifest when `.git` and `.githooks`
//! exist there.
//!
//! This first pull request only creates the crate. The API is provisional;
//! see `CHANGELOG.md`.

use mws_engine::principal::{Assurance, Principal};
use serde_json::{Map, Value};

/// Where a request's [`Principal`] comes from. The host implements this per
/// transport: S.A.W. maps its socket peer to a configured agent name
/// ([`Assurance::Authenticated`]); [`SelfAsserted`] reads it from the request.
pub trait PrincipalSource {
    /// The principal for one request, given the transport's identity of the
    /// connection (if any) and the request's `_meta`. `None` refuses the
    /// request.
    fn principal(&self, connection: Option<&str>, meta: &Map<String, Value>) -> Option<Principal>;
}

/// The `_meta` key a self-asserted principal is read from:
/// `{"agent": "...", "session": "..."}`.
pub const PRINCIPAL_META_KEY: &str = "io.mws/principal";

/// Takes the agent and session the caller states in `_meta`, unchecked.
#[derive(Debug, Clone, Copy, Default)]
pub struct SelfAsserted;

impl PrincipalSource for SelfAsserted {
    fn principal(&self, _connection: Option<&str>, meta: &Map<String, Value>) -> Option<Principal> {
        let p = meta.get(PRINCIPAL_META_KEY)?.as_object()?;
        let field = |k: &str| {
            p.get(k)
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty() && s.len() <= 128)
                .map(str::to_owned)
        };
        Some(Principal {
            agent: field("agent")?,
            session: field("session")?,
            assurance: Assurance::SelfAsserted,
        })
    }
}

/// The version of the engine this surface was built against.
pub const ENGINE_VERSION: &str = mws_engine::VERSION;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn self_asserted_needs_both_fields() {
        let meta: Map<String, Value> = serde_json::from_value(serde_json::json!({
            "io.mws/principal": {"agent": "claude-main", "session": "s1"}
        }))
        .unwrap();
        let p = SelfAsserted.principal(None, &meta).unwrap();
        assert_eq!(p.agent, "claude-main");
        assert_eq!(p.assurance, Assurance::SelfAsserted);
        let partial: Map<String, Value> = serde_json::from_value(serde_json::json!({
            "io.mws/principal": {"agent": "claude-main"}
        }))
        .unwrap();
        assert!(SelfAsserted.principal(None, &partial).is_none());
    }

    #[test]
    fn engine_version_is_visible() {
        assert_eq!(super::ENGINE_VERSION, mws_engine::VERSION);
    }
}
