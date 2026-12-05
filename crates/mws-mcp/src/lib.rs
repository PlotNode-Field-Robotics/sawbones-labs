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

/// The version of the engine this surface was built against.
pub const ENGINE_VERSION: &str = mws_engine::VERSION;

#[cfg(test)]
mod tests {
    #[test]
    fn engine_version_is_visible() {
        assert_eq!(super::ENGINE_VERSION, mws_engine::VERSION);
    }
}
