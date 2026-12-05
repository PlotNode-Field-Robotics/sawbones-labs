//! # sawbones-instrument: PROVISIONAL
//!
//! The contract every bench MVP instrument reader implements. The bench MVP
//! (see `docs/bench-mvp-parts.md`) is read-only and low-voltage, sits ahead
//! of P1 and does **not** follow the module standard. This crate is the small
//! shared shape that lets its readers (a SCPI meter, a USB power meter, sysfs
//! sensors, a listen-only serial tap) be driven by one host loop and served
//! through T.R.I.A.G.E. the same way.
//!
//! What is here:
//!
//! - [`Instrument`]: identify, poll into [`Observation`]s, report [`Health`].
//!   There is no method that acts on the thing under test. An instrument
//!   reader cannot switch anything.
//! - [`Configurable`]: changing the instrument's own settings (a meter's
//!   function or range). Every change is classed by its [`ConfigEffect`],
//!   because some meter functions (ohms, continuity, diode, capacitance) put a
//!   small test current into whatever the probes touch.
//! - [`HealthCounters`]: the bookkeeping behind [`Health`], so every reader
//!   counts timeouts, refusals and malformed replies the same way.
//! - [`Clock`]: time is passed in, never read from the system inside a
//!   reader, so tests are exact and the time source is a stated one.
//! - [`ListenLink`] and [`Link`]: the byte links readers speak over. A reader
//!   never opens a device itself; a listen-only tap takes a [`ListenLink`],
//!   which has no write method. [`ScriptedLink`] is the test double.
//! - [`sysfs`]: bounded reads of kernel attribute files, with the directory
//!   passed in so tests use a temporary one.
//! - [`vocab`]: the one list of quantity names and unit spellings, and the
//!   rules for instrument ids. Readers take theirs from here so two
//!   instruments on one node can be compared.
//! - [`corroborate`]: compares two observations of the same quantity from two
//!   different instruments. Only an agreeing pair earns [`Trust::Measured`];
//!   a lone instrument stays [`Trust::Unverified`]. The host applies the tier
//!   with `Reading::from_observation_host_only`, never a reader.
//! - [`provenance`]: builds a [`Provenance`] for the non-MQTT transports.

#![forbid(unsafe_code)]

mod clock;
mod corroborate;
mod health;
mod link;
pub mod sysfs;
pub mod vocab;

use sawbones_reading::{Ident, Observation, Provenance, Transport, WorldText};
use serde::{Deserialize, Serialize};

pub use clock::{Clock, ManualClock, SystemClock, TimeSource};
pub use corroborate::{
    corroborate, corroborate_fresh, tier_for, Agreement, Corroboration, NotComparable, Tolerance,
};
pub use health::{Health, HealthCounters, HealthState, FAULTED_AFTER_FAILURES};
pub use link::{Link, ListenLink, ScriptedLink, Step};
pub use sawbones_reading::Trust;

/// Most bytes of raw device text kept in a provenance record or an identity.
pub const RAW_TEXT_MAX_BYTES: usize = 256;

/// The reason carried by the [`InstrumentError::Unsupported`] that a meter's
/// function, range or rate change returns when the dial has moved since the
/// last successful poll (#332, #462). It lives here so a driver process and
/// the host that talks to it agree on it across the wire (#534).
pub const DIAL_MOVED: &str =
    "the dial moved since the last reading; nothing was changed; read again";

/// What kind of instrument a reader fronts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum InstrumentKind {
    /// A multimeter read over a data link (the OWON XDM1241).
    Multimeter,
    /// An in-line USB power meter (the POWER-Z KM003C).
    UsbPowerMeter,
    /// A sensor the kernel exposes under `/sys` (hwmon, IIO, 1-Wire).
    SysfsSensor,
    /// A sensor read over its own serial protocol (the LD2410C radar).
    SerialSensor,
    /// A listen-only tap on someone else's serial bus.
    SerialTap,
    /// The bench computer's own health (temperature, fan, clock, USB).
    BrainHealth,
    /// A soldering iron's telemetry (the Pinecil over Bluetooth).
    IronTelemetry,
    /// A network or cable check run with a local tool.
    NetworkCheck,
    /// A remote screen (the PiKVM field module), read only.
    RemoteScreen,
}

/// Who an instrument says it is.
///
/// Everything the device itself reported is [`WorldText`]: it came from
/// outside and is data, never instructions. `instrument_id` and `endpoint`
/// are ours.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Identity {
    /// Our name for this instrument, for example `xdm1241`.
    pub instrument_id: Ident,
    /// What kind of instrument it is.
    pub kind: InstrumentKind,
    /// Where the operator pointed the reader (a serial port, a sysfs
    /// directory). Operator configuration; never credentials.
    pub endpoint: String,
    /// The identity text exactly as the device returned it, if it returns any
    /// (a `*IDN?` reply, a hwmon `name` file).
    pub claimed: Option<WorldText>,
    /// Model, parsed from `claimed` where the format allows.
    pub model: Option<WorldText>,
    /// Serial number, parsed from `claimed` where the format allows.
    pub serial: Option<WorldText>,
    /// Firmware version, parsed from `claimed` where the format allows.
    pub firmware: Option<WorldText>,
}

impl Identity {
    /// Whether `later` is still the same physical instrument with the same
    /// firmware: model, serial and firmware all match. A swapped or reflashed
    /// instrument fails this, and the reader must report
    /// [`InstrumentError::IdentityChanged`] and stop serving readings.
    pub fn same_instrument(&self, later: &Identity) -> bool {
        self.model == later.model && self.serial == later.serial && self.firmware == later.firmware
    }
}

/// Why an instrument call failed. Every variant maps to one health counter.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum InstrumentError {
    /// The instrument is not there: no device node, no sysfs directory.
    #[error("instrument is absent: {0}")]
    Absent(String),
    /// The instrument did not answer in time.
    #[error("instrument did not answer within {waited_ms} ms")]
    Timeout {
        /// How long the reader waited, in milliseconds.
        waited_ms: u64,
    },
    /// The instrument answered and refused (a SCPI `nOK`).
    #[error("instrument refused the request")]
    Rejected(WorldText),
    /// The instrument answered with something the reader could not parse.
    #[error("instrument reply could not be parsed")]
    Malformed(WorldText),
    /// The instrument's identity no longer matches the one seen at start.
    #[error("instrument identity changed since start")]
    IdentityChanged,
    /// An operating-system error on the link.
    #[error("link error: {0}")]
    Io(String),
    /// The reader does not support this request.
    #[error("not supported: {0}")]
    Unsupported(&'static str),
    /// An instrument id or channel name breaks the rules in [`vocab`]: too
    /// long, or containing a `/`. A configuration mistake, not a fault of
    /// the instrument.
    #[error("instrument id or channel name is not valid")]
    InvalidId,
}

/// A read-only instrument.
///
/// A reader owns its link and its own health counters. `poll` returns
/// observations, which carry no trust tier: only the host turns one into a
/// reading. Readers never read the system clock; they are built with a
/// [`Clock`].
pub trait Instrument {
    /// Our name for this instrument. Stable for the life of the reader and
    /// used as the first segment of every observation's `source_id`.
    fn id(&self) -> &Ident;

    /// What kind of instrument it is.
    fn kind(&self) -> InstrumentKind;

    /// Asks the instrument who it is. The host calls this at every start and
    /// before trusting a reconnect. The first success is remembered; a later
    /// answer that fails [`Identity::same_instrument`] is
    /// [`InstrumentError::IdentityChanged`].
    fn identify(&mut self) -> Result<Identity, InstrumentError>;

    /// Takes one round of readings. An empty vector is a valid answer (the
    /// instrument is present and has nothing new).
    fn poll(&mut self) -> Result<Vec<Observation>, InstrumentError>;

    /// The reader's health, from its own counters. Cheap; touches no link.
    fn health(&self) -> Health;

    /// The identity that failed the same-instrument check, kept by a reader
    /// that has latched [`InstrumentError::IdentityChanged`], so the host can
    /// show what the device actually gave and not the identity it pinned
    /// (#347). `None` (the default) when the reader does not keep it or has
    /// not seen a change. Everything in it from the device is outside text.
    fn refused_identity(&self) -> Option<Identity> {
        None
    }
}

/// What changing an instrument setting does beyond the instrument itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConfigEffect {
    /// Changes only how the instrument measures or reports: range, rate, a
    /// voltage or frequency function with a high-impedance input.
    InstrumentOnly,
    /// The new setting makes the instrument drive a small test current or
    /// voltage into whatever the probes touch (ohms, continuity, diode,
    /// capacitance), or lowers its input resistance (a current function).
    AppliesStimulus,
}

/// One requested change to an instrument's own settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigChange {
    /// The setting, in the reader's own vocabulary, for example `function`.
    pub setting: Ident,
    /// The value to set, in the reader's own vocabulary, for example `volt_dc`.
    pub value: Ident,
}

/// The outcome of an applied [`ConfigChange`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigOutcome {
    /// The change that was asked for.
    pub change: ConfigChange,
    /// What the change does beyond the instrument.
    pub effect: ConfigEffect,
    /// Whether the reader read the setting back and it matched. `false`
    /// means the instrument accepted the command but could not confirm it.
    pub confirmed: bool,
}

/// An instrument whose own settings can be changed.
///
/// This is a change to the instrument, not a switch on the thing under test.
/// It is still classed: the host asks [`Configurable::effect_of`] first, so
/// the policy layer can treat a change that [`ConfigEffect::AppliesStimulus`]
/// differently from one that does not.
pub trait Configurable: Instrument {
    /// Classes a change without applying it.
    /// [`InstrumentError::Unsupported`] for a setting or value the reader
    /// does not know.
    fn effect_of(&self, change: &ConfigChange) -> Result<ConfigEffect, InstrumentError>;

    /// Applies a change and reads it back.
    fn configure(&mut self, change: &ConfigChange) -> Result<ConfigOutcome, InstrumentError>;
}

/// Builds the [`Provenance`] for an observation from a non-MQTT transport.
///
/// `endpoint` is operator configuration (a port and its settings, a sysfs
/// directory) and must never contain credentials. `address` is the request
/// or attribute within it, and `raw` is the reply exactly as received.
pub fn provenance(transport: Transport, endpoint: &str, address: &str, raw: &[u8]) -> Provenance {
    Provenance {
        transport,
        broker: endpoint.to_owned(),
        topic: WorldText::new(address, RAW_TEXT_MAX_BYTES),
        raw_payload: WorldText::from_bytes_lossy(raw, RAW_TEXT_MAX_BYTES),
        retained: false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn identity(serial: &str, firmware: &str) -> Identity {
        Identity {
            instrument_id: Ident::new("xdm1241").unwrap(),
            kind: InstrumentKind::Multimeter,
            endpoint: "/dev/ttyUSB0@115200".to_owned(),
            claimed: None,
            model: Some(WorldText::new("XDM1241", 32)),
            serial: Some(WorldText::new(serial, 32)),
            firmware: Some(WorldText::new(firmware, 32)),
        }
    }

    #[test]
    fn a_swapped_or_reflashed_instrument_is_not_the_same_instrument() {
        let first = identity("24120001", "V4.3.0");
        assert!(first.same_instrument(&identity("24120001", "V4.3.0")));
        assert!(!first.same_instrument(&identity("24129999", "V4.3.0")));
        assert!(!first.same_instrument(&identity("24120001", "V9.9.9")));
    }

    #[test]
    fn provenance_keeps_the_raw_reply_and_is_never_retained() {
        let p = provenance(
            Transport::Serial,
            "/dev/ttyUSB0@115200",
            "MEAS1?",
            b"5.0123E+00\r\n",
        );
        assert_eq!(p.transport, Transport::Serial);
        assert_eq!(p.broker, "/dev/ttyUSB0@115200");
        assert!(!p.retained);
        assert!(!p.raw_payload.is_empty());
    }

    #[test]
    fn kinds_and_effects_serialise_as_snake_case() {
        assert_eq!(
            serde_json::to_string(&InstrumentKind::UsbPowerMeter).unwrap(),
            "\"usb_power_meter\""
        );
        assert_eq!(
            serde_json::to_string(&ConfigEffect::AppliesStimulus).unwrap(),
            "\"applies_stimulus\""
        );
        assert_eq!(
            serde_json::to_string(&Transport::Sysfs).unwrap(),
            "\"sysfs\""
        );
    }
}
