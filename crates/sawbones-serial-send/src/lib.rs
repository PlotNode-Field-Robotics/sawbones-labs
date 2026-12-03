//! # sawbones-serial-send: PROVISIONAL
//!
//! Sends one message on a serial port, and only after the owner has
//! approved that exact message with his Touch ID key. The design, every
//! check and its order are in `docs/serial-send.md`.
//!
//! **Status.** Tested against Linux pseudo-terminals, synthetic signatures
//! and, through the real `ssh-keygen` (required under CI), throwaway
//! software keys: an Ed25519 key and a software key in the P-256
//! security-key format. **Not
//! yet run against a real adapter, a real device or the owner's Mac key.**
//! Everything about those is *to verify*.
//!
//! ## What is here
//!
//! - [`SendRequest`]: port name and its configured device path, line
//!   settings, the exact bytes, a purpose
//!   and an expiry, with a fresh [`Nonce`] and this bench's [`NodeId`]. One
//!   canonical text encoding; its SHA-256 is the [`RequestDigest`].
//! - [`Approval`]: the digest and the armoured OpenSSH signature over
//!   [`RequestDigest::statement`], made in the namespace [`NAMESPACE`].
//! - [`SendConfig`] and [`SendPolicy`]: the operator's per-port config.
//!   Ports are listen-only unless marked `send_with_approval`; inverter and
//!   battery ports can never be.
//! - [`Verifier`] (sealed) and [`SshKeygenVerifier`]: `ssh-keygen -Y
//!   verify` through a fixed-argument runner.
//! - [`NonceStore`] and [`AuditLog`]: the persisted used-nonce file and the
//!   append-only audit log.
//! - [`ApprovedSender`]: [`ApprovedSender::send`] is the only way this
//!   crate transmits. It returns [`Sent`] with the [`Reply`] as outside
//!   data, or a typed [`Refused`].
//!
//! ## What is not here
//!
//! No MCP tool (the host's job, see the docs), no standing approvals, no
//! script or class approvals, no modem-line control, no protocol decoding of
//! replies. The crate builds on Unix only (file modes and locks); off Linux
//! every port open fails (see `sawbones-serial`).
//!
//! ## What it trusts
//!
//! The `ssh-keygen` binary on the brain, the integrity of the
//! allowed-signers file, the Mac's key policy (presence needed for every
//! signature), and the bench's clock for expiry. It checks the
//! security-key *format* and the presence flag; whether the key is held
//! in hardware is a property of how it was made, and is not checked. It does not stop root on
//! the brain: that is what the physical wiring of the solar taps (RX and
//! ground only) is for.

#![forbid(unsafe_code)]

mod approval;
mod audit;
mod config;
mod hex;
mod nonce_store;
mod request;
mod sender;
pub mod sshsig;
mod verify;

#[cfg(test)]
mod test_sk;
#[cfg(test)]
mod tests_common;

#[cfg(all(test, target_os = "linux"))]
mod sender_tests;

pub use approval::{Approval, ApprovalError, APPROVAL_TAG};
pub use audit::{AuditError, AuditEvent, AuditLog, AuditRecord, AUDIT_SCHEMA};
pub use config::{
    ConfigError, PortEnergy, PortMode, PortRole, SendConfig, SendPolicy, BY_ID_DIR,
    MAX_APPROVAL_LIFETIME, MAX_PORTS, MAX_REPLY_BYTES, MAX_REPLY_WINDOW,
};
pub use nonce_store::{Adopted, NonceStore, NonceStoreError, MAX_STORE_BYTES};
pub use request::{
    NodeId, Nonce, PortName, RequestDigest, RequestError, SendRequest, APPROVE_TAG, ENERGY_LINE,
    MAX_CANONICAL_BYTES, MAX_DEVICE_BYTES, MAX_MESSAGE_BYTES, MAX_PORT_NAME_BYTES,
    MAX_PURPOSE_BYTES, NAMESPACE, REQUEST_TAG,
};
pub use sender::{
    ApprovedSender, Refusal, Refused, Reply, ReplyChunk, ReplyEnd, Sent, CLOCK_FLOOR_UNIX_NANOS,
};
pub use verify::{
    SetupError, SshKeygenVerifier, Verified, Verifier, VerifyError, DEFAULT_VERIFY_DEADLINE,
    MAX_ALLOWED_SIGNERS_BYTES, MAX_TOOL_OUTPUT_BYTES,
};
