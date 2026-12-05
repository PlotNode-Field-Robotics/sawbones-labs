# Standards

Versioned working standards that Sawbones Labs measures its work against. Everything under `standards/` is a protected path: changes need the `guards-change` label and the clean-room reviewer, and `ci/check_standards.py` checks the records.

| Standard | Versions | Latest | Status |
| --- | --- | --- | --- |
| Hardware Write Safety (HWS): requirements for agents that write to physical hardware | [0.1](hws/0.1/README.md) | 0.1 | working draft, not released |

Each standard keeps a `CHANGELOG.md`. Each version is immutable in its own folder once a `RELEASED` file is added.

## Driver write safety tables

`driver-safety-scpi-meter.toml` is not a versioned standard with requirement records. It is reviewed data the daemon compiles in (`crates/sawbones-driver-host/src/scpi.rs`): the SCPI commands an instrument driver may never ask the daemon to write, and which frames are pure queries (#534, `docs/driver-contract.md` section 3.2). It sits directly in `standards/` and not in a folder of its own because `ci/check_standards.py` treats every folder here as a versioned standard. A change to it needs the `guards-change` label and the clean-room reviewer.
