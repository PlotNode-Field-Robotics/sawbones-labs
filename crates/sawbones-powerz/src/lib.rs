//! # sawbones-powerz: PROVISIONAL
//!
//! A **read-only** reader for the ChargerLAB POWER-Z KM003C USB-C power meter
//! as the Linux `powerz` hwmon driver exposes it, plus a pure charge and
//! energy integrator. Part of the bench MVP (`docs/bench-mvp-parts.md`):
//! low voltage, read-only, ahead of P1, not following the module standard.
//!
//! **Status.** Written from the upstream kernel source and documentation
//! (URLs in [`channel`]). **Nothing here has been run against a real meter.**
//! The meter arrives 8 to 12 December 2026. Every claim about the real
//! device's behaviour that is not in the kernel source is marked "to verify".
//!
//! ## What is here
//!
//! - [`Km003c`]: implements [`sawbones_instrument::Instrument`] (kind
//!   `UsbPowerMeter`) over a [`sawbones_instrument::sysfs::SysfsDir`]. One
//!   observation per channel: VBUS, IBUS (signed), CC1, CC2, D+, D-, internal
//!   supply, temperature. Values are exact decimal text made from integer
//!   milli-units; no float is used.
//! - [`discover`]: finds `powerz` directories under a hwmon class directory.
//! - [`EnergyIntegrator`]: pure, integer-only charge and energy totals from
//!   (time, voltage, current) samples, split by current direction.
//! - [`Channel`] and [`milli_to_decimal`]: the channel table and the
//!   conversion.
//!
//! ## Conventions applied
//!
//! Built as `Km003c::new(id, endpoint, dir, clock)` with an `Arc<dyn Clock>`.
//! Quantities and units come from `sawbones_instrument::vocab`. The unit
//! basis is `InferredFromName`: the unit is the one the kernel's hwmon
//! interface documents, and the meter sends none. A poll returns every
//! channel it could read with one health outcome (ok, or partial with the
//! first failure counted) and fails whole only when nothing is readable or
//! the `name` check fails.
//! An identity change latches. Provenance `broker` is the operator's
//! `endpoint` label, never a path through the `device` link, so no USB serial
//! number is stored in a reading; the serial lives in `Identity` only.
//!
//! ## What is not here
//!
//! - Any write, any switching, any configuration. The meter cannot be
//!   changed through this crate.
//! - USB Power Delivery data, e-marker data and the meter's own energy
//!   counters. The driver does not expose them.
//! - The `in0_average` and `curr1_average` attributes.
//! - Trust. Observations carry no tier; only host code makes a
//!   [`sawbones_reading::Reading`].
//!
//! ## Timing and resolution
//!
//! The driver does a fresh USB transfer for every attribute read, so the
//! channels of one poll are taken one after another, not together. The
//! driver divides integers (VBUS and IBUS to milli-units, the CC and D lines
//! from a finer raw unit), so resolution is 1 mV and 1 mA at best. Whether
//! the meter's real accuracy comes close to that is to verify.

#![forbid(unsafe_code)]

pub mod channel;
pub mod decimal;
pub mod energy;
pub mod reader;

pub use channel::Channel;
pub use decimal::milli_to_decimal;
pub use energy::{EnergyIntegrator, EnergyTotals, IntegratorError, Sample};
pub use reader::{discover, Km003c, DEFAULT_UNCERTAINTY_NS, HWMON_NAME};
