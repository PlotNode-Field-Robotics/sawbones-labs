//! # sawbones-ld2410: PROVISIONAL
//!
//! A **listen-only** reader for the Hi-Link HLK-LD2410C, a 24 GHz presence
//! radar with a 3.3 V serial (UART) output. The bench has three.
//!
//! **Status.** Written from the vendor protocol document and ESPHome's
//! `ld2410` component (URLs in [`frame`]). **Not yet run against a real
//! module**; hardware arrives 8 to 12 December 2026. Anything about a real
//! module's behaviour that is not in those sources is marked "to verify".
//!
//! ## Why it never transmits
//!
//! The module streams report frames without being asked. Every configuration
//! command (engineering mode, sensitivity, gate limits, baud rate, factory
//! reset, restart) is a **transmit** to the module, and several change what
//! the module does until it is reset. This crate implements none of them. It
//! is built on [`sawbones_instrument::ListenLink`], which has no write
//! method, so code here cannot send a byte. Engineering mode is off after
//! power-on; to see per-gate energies, someone must switch it on outside
//! this crate. The decoder reads engineering frames if they arrive.
//!
//! ## What is here
//!
//! - [`parse_frame`]: one frame in, a [`Report`] or a [`FrameError`] out.
//!   Pure and panic-free; the fuzz entry point.
//! - [`Decoder`]: the streaming form. Resynchronises on junk, holds at most
//!   [`frame::MAX_FRAME_LEN`] bytes, and never loses a good frame that
//!   follows junk or a bad frame.
//! - [`Ld2410`]: an [`sawbones_instrument::Instrument`] of kind
//!   `SerialSensor`. A poll reads a bounded number of times and serves the
//!   latest good report as observations.
//!
//! ## What is not here
//!
//! - Opening the serial port. The reader takes a link; another crate opens
//!   ports. The module's default line settings are **256000 baud, 8 data
//!   bits, no parity, 1 stop bit** (vendor document; to verify).
//! - Any configuration command, as above.
//! - Trust tiers. Observations carry none; the host assigns them.
//!
//! ## Identity
//!
//! The module does not announce itself, and a listen-only reader cannot ask.
//! [`Ld2410::identify`](sawbones_instrument::Instrument::identify) therefore
//! returns `claimed: None` and no model, serial or firmware, and records
//! quiet: it learns nothing about the module. **A swapped module cannot be
//! detected**, so this reader never reports `IdentityChanged`. Well-formed
//! frames ([`Ld2410::frames_seen`]) are the only evidence of what is
//! attached, and they show a device that speaks this protocol, not which
//! module it is.
//!
//! ## Observations
//!
//! `source_id` is `<id>/<channel>`, built with `vocab::source_id`.
//!
//! | Channel | Quantity | Value | Unit | Basis |
//! |---|---|---|---|---|
//! | `presence` | `flag` | 1 if any target, else 0 | none | `Unknown` |
//! | `moving`, `stationary` | `flag` | 1 if that target is reported, else 0 | none | `Unknown` |
//! | `moving_distance`, `stationary_distance`, `detection_distance` | `distance` | metres, exact, two decimals, from integer centimetres | `m` | `InferredFromName` (the protocol document's unit; the module sends none) |
//! | `moving_energy`, `stationary_energy` | `level` | 0 to 100 as sent | none | `Unknown` |
//!
//! Provenance is [`sawbones_reading::Transport::Serial`], `broker` the
//! endpoint label the host passed, an empty topic, and the raw frame as hex
//! text.
//!
//! ## Health and silence
//!
//! A poll records exactly one health outcome. A poll with a good frame is
//! ok. Silence before the first frame ever seen is quiet, so a module that
//! has never sent a frame stays `Absent`. After frames have been seen,
//! silence is quiet (not a new success) until
//! [`PollConfig::silent_polls_before_timeout`] polls in a row have been
//! silent, then a `Timeout`. A link error whose kind is "not found" (or
//! `ENODEV`) is `Absent`; any other is `Io`. Frames that fail to parse are
//! counted by [`Ld2410::frames_rejected`], not as extra health events.
//! The default timestamp uncertainty is [`DEFAULT_UNCERTAINTY_NS`]; the
//! host can override it in [`PollConfig`].
//!
//! ## Unverified (arrival-day checks)
//!
//! - Default line settings and the 3.3 V level on a real unit.
//! - The reporting rate (about 10 frames a second is the usual claim).
//! - That energies in reports never exceed 100 (larger is treated as
//!   malformed, not clamped).
//! - That a basic frame is always 13 data bytes on this firmware.
//! - What the retained bytes in engineering frames mean (ESPHome reads a
//!   light level and an output-pin state; not decoded here).
//! - Target-state values above 3 (ESPHome notes calibration states in other
//!   frames); treated as malformed here.

#![forbid(unsafe_code)]

mod decoder;
pub mod frame;
mod reader;

pub use decoder::Decoder;
pub use frame::{parse_frame, FrameError, GateEnergies, Report, TargetState};
pub use reader::{Ld2410, PollConfig, DEFAULT_UNCERTAINTY_NS};
