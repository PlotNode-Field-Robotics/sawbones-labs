# Changelog: mws-engine

The API is **provisional**. Breaking changes are listed here, and announced in an issue, before they merge. Releases are tagged `mws-vX.Y.Z` in this repository.

## Unreleased

- Added the provisional traits and types: `Domain` (staged view, batch check, ordered `apply` and atomic `prepare`, `only_tightens`, `inverse`), `HostHook`, `Journal` (`Mode::Ordered` and `Mode::Atomic` with `commit_atomic` checking versions and fences inside the append), `HoldStore` with `Fence` and the in-memory `MemoryHolds`, `Principal` (idempotency keys scoped to the agent; plans and holds to agent and session), `Step` (batch-local `$handles`, reserved `for_each`), opaque `Version`, and `EngineConfig` (#538).
- Created the crate, with no S.A.W. dependencies, checked in CI by `ci/check_mws_standalone.sh` (#538).
