//! # sawbones-serial-tap: PROVISIONAL
//!
//! A **listen-only** tap on someone else's serial line, and the analysis of
//! what it heard. Written for the bench MVP's last bring-up step: hearing
//! the EG4 inverter's RS232 traffic beside Solar Assistant through a
//! pass-through tap, and the Eco-Worthy / JBD battery's RS485 traffic
//! through the isolated USB adapter.
//!
//! **Status.** Nothing here has been run against real hardware. Every fact
//! about the inverter or the battery comes from the repo research
//! (`research/round-1-portable-test-bench/solar_bms_comms.md`) and is
//! unverified on the owner's units. The design is under review.
//!
//! ## What is here
//!
//! - [`Tap`]: a bounded capture loop over a [`ListenLink`] (receive only;
//!   the trait has no write method), writing each read as a [`Chunk`] to a
//!   [`CaptureWriter`]. Bounded by time on the injected [`Clock`], by bytes
//!   and by reads. It is an [`Instrument`] of kind `SerialTap` whose `poll`
//!   returns counters only (`<id>/bytes`, `<id>/chunks`,
//!   `<id>/frames_crc_ok`, `<id>/quiet_reads`; quantity `count`, no unit),
//!   never decoded values, and whose claimed identity is `None`. A read
//!   that captured bytes is ok; a silent line is quiet (health unchanged),
//!   not a timeout.
//! - [`capture`]: the [`Capture`] model and its file format: plain,
//!   append-only, diff-able JSON Lines with integer nanoseconds and
//!   lower-case hex, read back with strict checks and caps.
//! - [`scan`] and [`segment`]: frames found by idle gap and by trying
//!   Modbus RTU and JBD frame lengths with CRC-16 checks, sliding one byte
//!   on failure.
//! - [`modbus`]: classification of each Modbus RTU frame and pairing of
//!   requests with responses. Register values stay raw words.
//! - [`jbd`]: the JBD UP-series framing, from a pinned open-source driver.
//!   Framing only; payloads stay raw.
//! - [`score`]: how much of a capture is CRC-valid frames, so the host can
//!   capture at several candidate bauds and keep the one that decodes.
//! - [`summary`]: who talks, which function codes, how requests fared and
//!   each poll's period, as typed data.
//! - [`synthetic`]: builders for synthetic frames and fixtures.
//!
//! ## What is not here
//!
//! - Opening a port. That is `sawbones-serial`, the one place real ports
//!   are opened; this crate takes any [`ListenLink`].
//! - Any way to transmit. Nothing in this crate holds a
//!   [`sawbones_instrument::Link`].
//! - Register meanings, JBD payload decoding and trust tiers. Observations
//!   carry no tier; only the host makes readings.
//!
//! ## Privacy: real captures never enter the repository
//!
//! A capture of a real line is a raw site recording. It can hold serial
//! numbers and the owner's system details. It must never be committed to
//! this public repository. The library has no default output path: it
//! writes to whatever [`std::io::Write`] the host passes in. The host must:
//!
//! - write real captures outside any git work tree (for example under the
//!   bench's data directory), and refuse a path inside one;
//! - give them a label without the word `synthetic`;
//! - keep only synthetic fixtures under `tests/fixtures/`, each made by a
//!   function in [`synthetic`] and labelled `synthetic`.
//!
//! ## Timing
//!
//! A chunk's time is when the host's read returned, by the injected clock.
//! USB adapters batch bytes, so these times are coarse (see [`segment`]).
//! The header records the operator's stated bound on that lag.

#![forbid(unsafe_code)]
#![deny(clippy::indexing_slicing)]

pub mod capture;
pub mod jbd;
pub mod line;
pub mod modbus;
pub mod scan;
pub mod score;
pub mod segment;
pub mod summary;
pub mod synthetic;
mod tap;

pub use capture::{
    Capture, CaptureError, CaptureErrorKind, CaptureHeader, CaptureReader, CaptureWriter, Chunk,
    Limits, CAPTURE_SCHEMA,
};
pub use line::{LineSettings, Parity};
pub use sawbones_instrument::{Clock, Instrument, ListenLink};
pub use tap::{channel, StopReason, Tap, TapConfig, TapCounters, TapError};
