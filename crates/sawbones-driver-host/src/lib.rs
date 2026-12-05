//! # sawbones-driver-host: PROVISIONAL
//!
//! The supervisor the daemon uses to run instrument drivers as separate
//! programs (`docs/driver-contract.md`, #534, step 1). What is here:
//!
//! - [`admit`]: a driver is admitted by the SHA-256 of its executable and of
//!   its manifest. The executable bytes are read once, hashed, and copied
//!   into a sealed memory file; that copy is what runs, never the path.
//! - [`sandbox`] and the `saw-driver-launch` binary: stage 1 of the sandbox,
//!   applied by the launcher to itself before it executes the driver (no
//!   `unsafe` is allowed in this workspace, so no `pre_exec`).
//! - [`remote`]: [`RemoteInstrument`] implements `Instrument` and
//!   `Configurable`, so the synchronous host loop uses a driver like any
//!   reader. It does `hello`, `describe` (the manifest must equal the
//!   admitted one byte for byte), `probe` and `open`; enforces deadlines;
//!   kills and restarts a faulty driver with back-off; counts everything.
//! - [`process`]: the child, with a reader thread, a writer thread, a token
//!   bucket and bounded queues, so a stuck, flooding or silent driver cannot
//!   stall the caller or grow memory without bound.
//! - [`broker`]: the host owns every link and forwards bytes. A write is
//!   refused unless the [`WriteCheck`] (the safety table, step 2) allows it
//!   and it is either a pure query or inside the running `invoke`.
//!
//! Not done in this step (follow-up before the first real driver): the root
//! spawner and the `saw-driver` user, `close_range`, the cgroup limits, and
//! the safety table itself.

#![forbid(unsafe_code)]

pub mod admit;
pub mod broker;
pub mod config;
pub mod launch;
pub mod process;
pub mod remote;
pub mod sandbox;
pub mod scpi;
pub mod simkit;
#[cfg(target_os = "linux")]
pub mod spawn_client;
#[cfg(target_os = "linux")]
pub mod spawn_wire;
#[cfg(target_os = "linux")]
pub mod spawner;

pub use admit::{Admission, AdmitError, AdmittedDriver};
pub use broker::{
    DenyAllWrites, HostLink, LinkSet, StaticWriteCheck, WriteCheck, WriteClass, WriteRequest,
};
pub use config::{Limits, ProcLimits, SpawnSpec};
pub use process::{CallError, Stats, StatsSnapshot};
pub use remote::{RemoteConfig, RemoteInstrument, RemoteState};
pub use scpi::ScpiMeterTable;

/// Lowercase hexadecimal SHA-256 of `bytes`.
pub fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest as _, Sha256};
    let digest: [u8; 32] = Sha256::digest(bytes).into();
    sawbones_driver_protocol::hex::to_hex(&digest)
}
