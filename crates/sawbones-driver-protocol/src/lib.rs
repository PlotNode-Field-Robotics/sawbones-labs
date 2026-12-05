//! # sawbones-driver-protocol: PROVISIONAL
//!
//! The wire contract between the daemon and an instrument driver
//! (`docs/driver-contract.md`, #534). A driver is a separate program; the
//! daemon talks to it over the driver's standard input and output with
//! frames of a 4-byte big-endian length and that many bytes of UTF-8 JSON, at
//! most [`MAX_FRAME_BYTES`]. Unknown fields are refused, not ignored.
//!
//! - [`frame`]: framing, with the size limit checked before any allocation.
//! - [`message`]: what the daemon sends ([`HostFrame`]) and what a driver
//!   sends ([`DriverFrame`]), the verbs ([`Request`], [`Reply`]) and the link
//!   calls.
//! - [`manifest`]: the driver's manifest, with the name and version pattern
//!   checks, and the typed frames a driver may ask the daemon to write.
//! - [`hex`]: bytes as text, for link data.
//!
//! Everything a driver says is untrusted data. Observations carry no trust
//! tier; only the daemon makes a reading from one.

#![forbid(unsafe_code)]

pub mod frame;
pub mod hex;
pub mod manifest;
pub mod message;

pub use frame::{
    decode_body, encode_frame, read_frame, read_frame_bytes, write_frame, FrameBuffer, FrameError,
    MAX_FRAME_BYTES,
};
pub use hex::Bytes;
pub use manifest::{
    valid_name, valid_version, ChannelAlt, ChannelDecl, DriverInfo, FailureMode, Family, Manifest,
    ManifestError, SettingDecl, SettingValue, Slot, WriteDecl, LINE_ENDING, MANIFEST_SCHEMA,
    MAX_MANIFEST_BYTES,
};
pub use message::{
    DriverFrame, HostFrame, LinkKind, LinkRequest, LinkResult, LinkSpec, ProbeResult, Reply,
    Request, Version, WireError, PROTOCOL_MAJOR, PROTOCOL_MINOR,
};
