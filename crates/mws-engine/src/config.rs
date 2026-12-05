//! Limits the host sets (#538).

/// The engine's limits. Every one is the host's choice; [`EngineConfig::default`]
/// gives S.A.W.'s values today.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EngineConfig {
    /// Most steps in one plan.
    pub max_steps: usize,
    /// How long a plan id stays valid, in milliseconds.
    pub plan_ttl_ms: u64,
    /// Most live plans per principal (agent and session).
    pub max_plans_per_principal: usize,
    /// Longest hold, in milliseconds.
    pub hold_max_ttl_ms: u64,
    /// Most holds per principal (agent and session).
    pub max_holds_per_principal: usize,
    /// Longest idempotency key, in bytes.
    pub max_key_len: usize,
}

impl Default for EngineConfig {
    fn default() -> Self {
        Self {
            max_steps: 64,
            plan_ttl_ms: 600_000,
            max_plans_per_principal: 16,
            hold_max_ttl_ms: 900_000,
            max_holds_per_principal: 4,
            max_key_len: 128,
        }
    }
}
