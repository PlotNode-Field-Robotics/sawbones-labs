# mws-engine and mws-mcp

A shared MCP write-safety (MWS) engine for S.A.W. and FlynnOS (#538): plan then commit, idempotency keys, a hash-chained intent journal behind a trait, version tokens, holds and write-result/0.1 receipts, generic over a domain plug-in. `mws-mcp` serves it over the official Rust MCP SDK.

**Status: provisional, and being moved here in stages.** See each crate's `CHANGELOG.md`.

## Using it from another project

Neither crate depends on anything else in this repository, and neither manifest inherits from the workspace, so a git dependency builds them on their own:

```toml
[dependencies]
mws-engine = { git = "https://github.com/rafe-walker/sawbones-labs", tag = "mws-v0.1.0" }
```

Pin a tag or a `rev`. Until the first tag exists, pin a `rev` on `main`.

## What stays out

Anything specific to S.A.W.'s hardware: the taint latch, sterile fencing, the interlock, isolation, the supervisor, the module protocol and the instruments. Those live in S.A.W.'s own crates and plug in through the domain trait and the host hook.

## The CI check

`ci/check_mws_standalone.sh` fails if either crate depends on a `sawbones-*` crate or inherits a workspace field, then copies the two crates into an empty workspace and runs their tests there.

Licence: Apache-2.0.
