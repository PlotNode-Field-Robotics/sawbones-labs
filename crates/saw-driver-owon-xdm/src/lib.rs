//! # saw-driver-owon-xdm: PROVISIONAL
//!
//! The OWON XDM1241 (and XDM1041) bench multimeter as a driver program
//! (`docs/driver-contract.md`, #534, step 2). It wraps the
//! `sawbones-xdm1241` reader with the driver SDK: the reader is unchanged and
//! still sends only its own fixed commands; the SDK turns each write into a
//! `link_call` that names a frame on [`MANIFEST`]'s write list, and the
//! daemon builds the bytes, checks them against the SCPI safety table in
//! `standards/` and writes them. This process never holds a device.
//!
//! - [`OwonDriver`]: the SDK `Driver`. At `open` it takes the `port` serial
//!   link the daemon holds, or, in sim mode, ignores the links and runs the
//!   reader against the reader crate's own [`sawbones_xdm1241::SimMeter`].
//! - [`Meter`]: the reader plus the dial position (which function the meter
//!   was in at the last good poll), reported with every `read` so the daemon
//!   can class a range or rate change by the dial (#332).
//! - [`MANIFEST`]: channels, settings with their effect classes, and the
//!   write list as fixed commands with typed slots. Stimulus functions are
//!   settings with `applies_stimulus` but have no frame on the write list:
//!   the driver cannot ask for them at all.
//!
//! Operator settings at `open` (all optional): `temp_unit` (`celsius`) and
//! `endpoint` (the label put in provenance, printable, at most 64 bytes).
//!
//! **Not yet run against a real meter.**

#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::sync::Arc;

use sawbones_driver_sdk::{Device, DialReporting, Driver, OpenContext};
use sawbones_instrument::{
    ConfigChange, ConfigEffect, ConfigOutcome, Configurable, Health, Identity, Instrument,
    InstrumentError, InstrumentKind, Link, SystemClock,
};
use sawbones_reading::{Ident, Observation};
use sawbones_xdm1241::{ChannelStatus, Settings, SimMeter, TempUnit, Xdm1241};

/// The manifest, exactly as admitted (its SHA-256 is in the signed
/// configuration).
pub const MANIFEST: &str = include_str!("../manifest.json");

/// The name of the serial link the daemon offers.
pub const LINK_NAME: &str = "port";

/// The meter's reply the sim mode starts with, as the host's simulated bench
/// has it.
pub const SIM_PRIMARY_REPLY: &[u8] = b"5.0123E+00";

/// The reader plus the dial position.
pub struct Meter<L: Link> {
    inner: Xdm1241<L>,
}

impl<L: Link> Meter<L> {
    /// Wraps a reader.
    pub fn new(inner: Xdm1241<L>) -> Self {
        Self { inner }
    }

    /// The reader, read-only.
    pub fn reader(&self) -> &Xdm1241<L> {
        &self.inner
    }
}

impl<L: Link> Instrument for Meter<L> {
    fn id(&self) -> &Ident {
        self.inner.id()
    }

    fn kind(&self) -> InstrumentKind {
        self.inner.kind()
    }

    fn identify(&mut self) -> Result<Identity, InstrumentError> {
        self.inner.identify()
    }

    fn poll(&mut self) -> Result<Vec<Observation>, InstrumentError> {
        self.inner.poll()
    }

    fn health(&self) -> Health {
        self.inner.health()
    }

    fn refused_identity(&self) -> Option<Identity> {
        self.inner.refused_identity()
    }
}

impl<L: Link> Configurable for Meter<L> {
    fn effect_of(&self, change: &ConfigChange) -> Result<ConfigEffect, InstrumentError> {
        self.inner.effect_of(change)
    }

    fn configure(&mut self, change: &ConfigChange) -> Result<ConfigOutcome, InstrumentError> {
        self.inner.configure(change)
    }
}

impl<L: Link> DialReporting for Meter<L> {
    /// The function of the last successful poll. A poll in which the function
    /// changed, and a reader whose last poll did not read the main display
    /// at all, are unknown (#332): only a successful poll makes the dial
    /// known.
    fn dial(&self) -> Option<String> {
        let report = self.inner.last_poll();
        if report.primary == ChannelStatus::FunctionChanged
            || report.primary == ChannelStatus::NotRead
        {
            return None;
        }
        report.function.map(|f| f.name().to_owned())
    }
}

/// Reads the operator settings, refusing any key it does not know.
///
/// # Errors
///
/// [`InstrumentError::Unsupported`] for an unknown key or value.
pub fn parse_settings(
    operator: &BTreeMap<String, String>,
) -> Result<(Settings, String), InstrumentError> {
    let mut settings = Settings::default();
    let mut endpoint = "owon.xdm".to_owned();
    for (key, value) in operator {
        match key.as_str() {
            "temp_unit" if value == "celsius" => settings.temp_unit = Some(TempUnit::Celsius),
            "temp_unit" => return Err(InstrumentError::Unsupported("unknown temp_unit")),
            "endpoint"
                if (1..=64).contains(&value.len())
                    && value.bytes().all(|b| (0x20..=0x7e).contains(&b)) =>
            {
                endpoint.clone_from(value);
            }
            "endpoint" => return Err(InstrumentError::Unsupported("bad endpoint label")),
            _ => return Err(InstrumentError::Unsupported("unknown operator setting")),
        }
    }
    Ok((settings, endpoint))
}

/// The SDK driver for the meter.
#[derive(Debug, Clone, Copy, Default)]
pub struct OwonDriver {
    /// Run against the reader crate's simulated meter instead of the link.
    pub sim: bool,
}

impl Driver for OwonDriver {
    fn open(&mut self, ctx: OpenContext) -> Result<Device, InstrumentError> {
        let (settings, endpoint) = parse_settings(&ctx.settings)?;
        let clock = Arc::new(SystemClock);
        if self.sim {
            let meter = SimMeter::new();
            meter.control().set_primary_reply(SIM_PRIMARY_REPLY);
            let reader =
                Xdm1241::new(ctx.instrument_id, endpoint, meter, clock)?.with_settings(settings);
            return Ok(Device::Dialed(Box::new(Meter::new(reader))));
        }
        let link = ctx
            .links
            .serial(LINK_NAME)
            .ok_or(InstrumentError::Unsupported(
                "the meter needs a serial link named port",
            ))?;
        let reader =
            Xdm1241::new(ctx.instrument_id, endpoint, link, clock)?.with_settings(settings);
        Ok(Device::Dialed(Box::new(Meter::new(reader))))
    }
}

/// The program: `[--sim] [--print-manifest]`.
///
/// Serves the driver protocol on stdin and stdout. Started by the daemon (or
/// the root spawner) from a sealed copy, never from a path. `--sim` runs
/// against the reader crate's simulated meter and needs no link.
/// `--print-manifest` writes the manifest to stdout and exits, so an install
/// can hash exactly what the driver will answer `describe` with.
pub fn cli_main() -> std::process::ExitCode {
    use std::process::ExitCode;

    let mut sim = false;
    for a in std::env::args().skip(1) {
        match a.as_str() {
            "--sim" => sim = true,
            "--print-manifest" => {
                print!("{MANIFEST}");
                return ExitCode::SUCCESS;
            }
            _ => {
                eprintln!("saw-driver-owon-xdm: unknown argument");
                return ExitCode::from(2);
            }
        }
    }
    let config = sawbones_driver_sdk::DriverConfig {
        manifest: MANIFEST.to_owned(),
        stage2: true,
    };
    match sawbones_driver_sdk::run(config, OwonDriver { sim }) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("saw-driver-owon-xdm: {e}");
            ExitCode::from(1)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sawbones_driver_sdk::protocol::Manifest;
    use sawbones_xdm1241::protocol::{is_known_range, Function, Rate};

    fn manifest() -> Manifest {
        Manifest::parse(MANIFEST.as_bytes()).unwrap()
    }

    #[test]
    fn the_manifest_is_valid_and_names_the_driver() {
        let m = manifest();
        assert_eq!(m.driver.name, "owon.xdm");
        assert_eq!(m.channels.len(), 2);
    }

    #[test]
    fn the_function_setting_has_the_readers_classes() {
        let m = manifest();
        for f in Function::ALL {
            assert_eq!(
                m.setting_effect("function", f.name()),
                Some(f.effect()),
                "{}",
                f.name()
            );
        }
    }

    #[test]
    fn the_range_and_rate_settings_are_the_readers() {
        let m = manifest();
        let range = m.settings.iter().find(|s| s.name == "range").unwrap();
        let mut want: Vec<&str> = vec!["auto"];
        for f in Function::ALL {
            for r in f.ranges() {
                if !want.contains(r) {
                    want.push(r);
                }
            }
        }
        let mut have: Vec<&str> = range.values.iter().map(|v| v.value.as_str()).collect();
        want.sort_unstable();
        have.sort_unstable();
        assert_eq!(have, want);
        assert!(range
            .values
            .iter()
            .all(|v| v.value == "auto" || is_known_range(&v.value)));
        for r in Rate::ALL {
            assert_eq!(
                m.setting_effect("rate", r.name()),
                Some(ConfigEffect::InstrumentOnly)
            );
        }
    }

    #[test]
    fn no_stimulus_function_has_a_frame_on_the_write_list() {
        let m = manifest();
        for f in Function::ALL {
            let cmd = std::str::from_utf8(f.set_command()).unwrap();
            let listed = m.writes.iter().any(|w| w.template == cmd);
            assert_eq!(
                listed,
                f.effect() == ConfigEffect::InstrumentOnly,
                "{cmd} on the write list only if instrument-only"
            );
        }
    }

    #[test]
    fn every_command_the_reader_sends_maps_to_a_frame() {
        use sawbones_xdm1241::reader::{
            CMD_AUTO1, CMD_AUTO_ON, CMD_FUNC, CMD_FUNC2, CMD_IDN, CMD_MEAS1, CMD_MEAS2, CMD_RANGE1,
            CMD_RATE,
        };
        let m = manifest();
        let mut sent: Vec<Vec<u8>> = [
            CMD_IDN,
            CMD_FUNC,
            CMD_FUNC2,
            CMD_MEAS1,
            CMD_MEAS2,
            CMD_RANGE1,
            CMD_AUTO1,
            CMD_RATE,
            CMD_AUTO_ON,
        ]
        .iter()
        .map(|c| c.to_vec())
        .collect();
        for f in Function::ALL {
            if f.effect() == ConfigEffect::InstrumentOnly {
                sent.push(f.set_command().to_vec());
            }
        }
        for r in Rate::ALL {
            sent.push(r.set_command().to_vec());
        }
        for n in 1..=7 {
            sent.push(format!("RANGE {n}").into_bytes());
        }
        for cmd in sent {
            let mut line = cmd.clone();
            line.push(b'\n');
            assert!(
                m.writes.iter().any(|w| w.parse(&line).is_some()),
                "{}",
                String::from_utf8_lossy(&cmd)
            );
        }
    }

    #[test]
    fn operator_settings_are_checked() {
        let mut s = BTreeMap::new();
        assert!(parse_settings(&s).is_ok());
        s.insert("temp_unit".to_owned(), "celsius".to_owned());
        assert_eq!(
            parse_settings(&s).unwrap().0.temp_unit,
            Some(TempUnit::Celsius)
        );
        s.insert("temp_unit".to_owned(), "kelvin".to_owned());
        assert!(parse_settings(&s).is_err());
        let mut s = BTreeMap::new();
        s.insert("surprise".to_owned(), "x".to_owned());
        assert!(parse_settings(&s).is_err());
        let mut s = BTreeMap::new();
        s.insert("endpoint".to_owned(), "x".repeat(65));
        assert!(parse_settings(&s).is_err());
    }
}
