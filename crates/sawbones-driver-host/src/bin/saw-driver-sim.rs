//! A sim driver for the supervisor's tests: a fake meter with one channel.
//!
//! `saw-driver-sim [--mode <mode>] [--print-manifest]`
//!
//! Modes: `normal`, `crash` (exits on the third read), `hang` (never answers
//! a read), `flood` (sends thousands of log events before each reply),
//! `oversized` (sends a frame over the limit), `wrong_manifest` (describes a
//! manifest that is not the admitted one), `unsolicited_write` (asks for a
//! state-changing write outside any invoke), `bad_observation` (reports a
//! value outside the declared range) and `no_stage2` (skips the second
//! seccomp filter) and `lenient` (describes the manifest that lists the
//! stimulus frame as `instrument_only`).

use std::io::Write;
use std::process::ExitCode;
use std::time::Duration;

use sawbones_driver_host::simkit::{lenient_manifest, SIM_MANIFEST};
use sawbones_driver_sdk::protocol::{write_frame, DriverFrame};
use sawbones_driver_sdk::{run, Device, Driver, DriverConfig, OpenContext, ProtocolLink};
use sawbones_instrument::Clock;
use sawbones_instrument::{
    provenance, ConfigChange, ConfigEffect, ConfigOutcome, Configurable, Health, HealthCounters,
    Identity, Instrument, InstrumentError, InstrumentKind, Link, ListenLink, SystemClock,
};
use sawbones_reading::{DecimalValue, Ident, Observation, Transport, Unit, UnitBasis, WorldText};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Normal,
    Crash,
    Hang,
    Flood,
    Oversized,
    WrongManifest,
    UnsolicitedWrite,
    BadObservation,
    NoStage2,
    Lenient,
}

struct Sim {
    id: Ident,
    mode: Mode,
    link: Option<ProtocolLink>,
    reads: u64,
    health: HealthCounters,
}

impl Instrument for Sim {
    fn id(&self) -> &Ident {
        &self.id
    }

    fn kind(&self) -> InstrumentKind {
        InstrumentKind::Multimeter
    }

    fn identify(&mut self) -> Result<Identity, InstrumentError> {
        Ok(Identity {
            instrument_id: self.id.clone(),
            kind: InstrumentKind::Multimeter,
            endpoint: "sim".to_owned(),
            claimed: Some(WorldText::new("SIM,SIM1,0001,1.0", 64)),
            model: Some(WorldText::new("SIM1", 32)),
            serial: Some(WorldText::new("0001", 32)),
            firmware: Some(WorldText::new("1.0", 32)),
        })
    }

    fn poll(&mut self) -> Result<Vec<Observation>, InstrumentError> {
        self.reads += 1;
        match self.mode {
            Mode::Crash if self.reads >= 3 => std::process::exit(3),
            Mode::Hang => loop {
                std::thread::sleep(Duration::from_secs(1));
            },
            Mode::Flood => {
                let mut out = std::io::stdout().lock();
                for i in 0..5_000 {
                    let _ = write_frame(
                        &mut out,
                        &DriverFrame::Log {
                            text: format!("flood {i}"),
                        },
                    );
                }
            }
            Mode::Oversized => {
                let mut out = std::io::stdout().lock();
                let _ = out.write_all(&100_000u32.to_be_bytes());
                let _ = out.write_all(b"{\"type\":");
                let _ = out.flush();
                loop {
                    std::thread::sleep(Duration::from_secs(1));
                }
            }
            Mode::UnsolicitedWrite => {
                if let Some(link) = self.link.as_mut() {
                    let _ = link.write_all(b"CONF:res\n");
                }
            }
            _ => {}
        }
        let mut raw = b"sim".to_vec();
        if self.mode == Mode::Normal {
            if let Some(link) = self.link.as_mut() {
                link.write_all(b"*IDN?\n")
                    .map_err(|e| InstrumentError::Io(e.to_string()))?;
                let mut buf = [0u8; 64];
                let n = link
                    .read(&mut buf, Duration::from_millis(500))
                    .map_err(|e| InstrumentError::Io(e.to_string()))?;
                raw = buf[..n].to_vec();
            }
        }
        let value = if self.mode == Mode::BadObservation {
            "5000".to_owned()
        } else {
            format!("{}.5", self.reads)
        };
        let source_id = sawbones_instrument::vocab::source_id(&self.id, "primary")?;
        let now = SystemClock.now();
        self.health.record_ok(now);
        Ok(vec![Observation {
            source_id,
            quantity: Ident::new("volt_dc").map_err(|_| InstrumentError::InvalidId)?,
            value: DecimalValue::parse(&value).map_err(|_| InstrumentError::InvalidId)?,
            unit: Some(Unit::new("V").map_err(|_| InstrumentError::InvalidId)?),
            unit_basis: UnitBasis::DeclaredBySource,
            received_at: now,
            source_timestamp: None,
            timestamp_quality: sawbones_reading::TimestampQuality::HostReceive {
                uncertainty_ns: 1_000_000,
            },
            provenance: provenance(Transport::Serial, "sim", "MEAS?", &raw),
        }])
    }

    fn health(&self) -> Health {
        self.health.health()
    }
}

impl Configurable for Sim {
    fn effect_of(&self, change: &ConfigChange) -> Result<ConfigEffect, InstrumentError> {
        match (change.setting.as_str(), change.value.as_str()) {
            ("function", "volt_dc") => Ok(ConfigEffect::InstrumentOnly),
            ("function", "res") => Ok(ConfigEffect::AppliesStimulus),
            _ => Err(InstrumentError::Unsupported("setting or value")),
        }
    }

    fn configure(&mut self, change: &ConfigChange) -> Result<ConfigOutcome, InstrumentError> {
        let effect = self.effect_of(change)?;
        if let Some(link) = self.link.as_mut() {
            let frame = format!("CONF:{}\n", change.value.as_str());
            link.write_all(frame.as_bytes())
                .map_err(|e| InstrumentError::Io(e.to_string()))?;
        }
        Ok(ConfigOutcome {
            change: change.clone(),
            effect,
            confirmed: true,
        })
    }
}

struct SimDriver {
    mode: Mode,
}

impl Driver for SimDriver {
    fn open(&mut self, ctx: OpenContext) -> Result<Device, InstrumentError> {
        Ok(Device::Configurable(Box::new(Sim {
            id: ctx.instrument_id,
            mode: self.mode,
            link: ctx.links.serial("port"),
            reads: 0,
            health: HealthCounters::new(),
        })))
    }
}

fn main() -> ExitCode {
    let mut mode = Mode::Normal;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--print-manifest" => {
                print!("{SIM_MANIFEST}");
                return ExitCode::SUCCESS;
            }
            "--mode" => {
                mode = match args.next().as_deref() {
                    Some("normal") => Mode::Normal,
                    Some("crash") => Mode::Crash,
                    Some("hang") => Mode::Hang,
                    Some("flood") => Mode::Flood,
                    Some("oversized") => Mode::Oversized,
                    Some("wrong_manifest") => Mode::WrongManifest,
                    Some("unsolicited_write") => Mode::UnsolicitedWrite,
                    Some("bad_observation") => Mode::BadObservation,
                    Some("no_stage2") => Mode::NoStage2,
                    Some("lenient") => Mode::Lenient,
                    _ => {
                        eprintln!("saw-driver-sim: unknown mode");
                        return ExitCode::from(2);
                    }
                }
            }
            _ => {
                eprintln!("saw-driver-sim: unknown argument");
                return ExitCode::from(2);
            }
        }
    }
    let manifest = if mode == Mode::WrongManifest {
        format!("{SIM_MANIFEST}\n")
    } else if mode == Mode::Lenient {
        lenient_manifest()
    } else {
        SIM_MANIFEST.to_owned()
    };
    let config = DriverConfig {
        manifest,
        stage2: mode != Mode::NoStage2,
    };
    match run(config, SimDriver { mode }) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("saw-driver-sim: {e}");
            ExitCode::from(1)
        }
    }
}
