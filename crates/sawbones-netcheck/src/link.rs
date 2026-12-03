//! Check 2: link state from the kernel's `/sys/class/net/<interface>/`.
//!
//! Reads `operstate`, `carrier`, `speed` and `duplex`. Documented in the
//! kernel's ABI file
//! <https://www.kernel.org/doc/Documentation/ABI/testing/sysfs-class-net>:
//! `speed` is an integer in Mbit/s, `duplex` is `half`, `full` or `unknown`,
//! `carrier` is `0` or `1`, and `operstate` is one of the RFC 2863 names
//! (`up`, `down`, `unknown`, `dormant`, `lowerlayerdown`, `notpresent`,
//! `testing`). Per the same file, `speed`, `duplex` and `carrier` can fail to
//! read (the kernel returns an error) while the interface is down; that is
//! reported as "unreadable", not as a failure of the check. A speed of `-1`
//! means the driver does not know it. Both behaviours are to verify on the
//! CM4's `end0` and the Pi 5's `eth0`.
//!
//! The root (`/sys/class/net` on a real machine) is injectable so tests use a
//! temporary directory.

use std::path::PathBuf;

use sawbones_instrument::sysfs::SysfsDir;
use sawbones_instrument::vocab::{quantity, unit};
use sawbones_instrument::InstrumentError;
use sawbones_reading::{Observation, Provenance, Transport, UnitBasis, WorldText};

use crate::args::Interface;
use crate::error::CheckError;
use crate::observe::{decimal_u64, pending, Context};

/// Where the kernel exposes network interfaces.
pub const DEFAULT_NET_ROOT: &str = "/sys/class/net";

/// RFC 2863 operational state, as the kernel names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OperState {
    /// Ready to pass packets.
    Up,
    /// Not ready.
    Down,
    /// The driver does not report a state.
    Unknown,
    /// Waiting for an external event.
    Dormant,
    /// Down because a lower layer is down.
    LowerLayerDown,
    /// The interface is not present.
    NotPresent,
    /// In test mode.
    Testing,
}

impl OperState {
    fn parse(text: &str) -> Option<Self> {
        Some(match text {
            "up" => OperState::Up,
            "down" => OperState::Down,
            "unknown" => OperState::Unknown,
            "dormant" => OperState::Dormant,
            "lowerlayerdown" => OperState::LowerLayerDown,
            "notpresent" => OperState::NotPresent,
            "testing" => OperState::Testing,
            _ => return None,
        })
    }
}

/// Duplex as the kernel names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Duplex {
    /// Full duplex.
    Full,
    /// Half duplex.
    Half,
    /// The driver does not know.
    Unknown,
}

impl Duplex {
    fn parse(text: &str) -> Option<Self> {
        Some(match text {
            "full" => Duplex::Full,
            "half" => Duplex::Half,
            "unknown" => Duplex::Unknown,
            _ => return None,
        })
    }
}

/// One attribute's state after a read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Attr<T> {
    /// Read and understood.
    Value(T),
    /// The file is not there.
    Missing,
    /// The kernel returned a read error (normal for some attributes while the
    /// interface is down).
    Unreadable,
    /// The file held something this parser does not understand.
    Unrecognised(WorldText),
}

impl<T> Attr<T> {
    /// The value, if there is one.
    pub fn value(&self) -> Option<&T> {
        match self {
            Attr::Value(v) => Some(v),
            _ => None,
        }
    }
}

/// The link as read at one moment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkState {
    /// The interface.
    pub interface: Interface,
    /// `operstate`.
    pub operstate: Attr<OperState>,
    /// `carrier`: whether a cable with a live partner is detected.
    pub carrier: Attr<bool>,
    /// `speed`, in Mbit/s. `Value(None)` is the driver's "unknown" (`-1`).
    pub speed_mbit: Attr<Option<u32>>,
    /// `duplex`.
    pub duplex: Attr<Duplex>,
    dir: PathBuf,
    raw_speed: Vec<u8>,
    raw_carrier: Vec<u8>,
}

/// Something worth telling the owner about a link.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum LinkFinding {
    /// No carrier: no cable, or nothing at the far end.
    NoCarrier,
    /// The link is up but slower than the port should negotiate. For a
    /// gigabit port this is the classic bad-pair signature (a cable with a
    /// broken pair falls back to 100 Mbit/s).
    SlowerThanExpected {
        /// What the port should negotiate, in Mbit/s.
        expected_mbit: u32,
        /// What it negotiated, in Mbit/s.
        negotiated_mbit: u32,
    },
    /// The link negotiated half duplex.
    HalfDuplex,
    /// Carrier is present but the speed could not be determined.
    SpeedUnknown,
}

impl LinkState {
    /// Findings for a port that should negotiate `expected_mbit`.
    /// Pure. A port with no carrier reports only [`LinkFinding::NoCarrier`].
    pub fn assess(&self, expected_mbit: u32) -> Vec<LinkFinding> {
        let mut findings = Vec::new();
        let carrier_up = self.carrier.value().copied();
        let operstate_up = self.operstate.value().map(|s| *s == OperState::Up);
        if carrier_up == Some(false) || (carrier_up.is_none() && operstate_up == Some(false)) {
            findings.push(LinkFinding::NoCarrier);
            return findings;
        }
        match self.speed_mbit.value() {
            Some(Some(speed)) if *speed < expected_mbit => {
                findings.push(LinkFinding::SlowerThanExpected {
                    expected_mbit,
                    negotiated_mbit: *speed,
                });
            }
            Some(Some(_)) => {}
            Some(None) | None => {
                if carrier_up == Some(true) {
                    findings.push(LinkFinding::SpeedUnknown);
                }
            }
        }
        if self.duplex.value() == Some(&Duplex::Half) {
            findings.push(LinkFinding::HalfDuplex);
        }
        findings
    }

    /// Observations: channel `link_speed` (quantity pending, unit `Mbit/s`,
    /// inferred: the kernel's documented unit) when known, and channel
    /// `carrier` (`flag`, no unit) when read. Duplex and operstate are words,
    /// not numbers, and stay in the typed state. Provenance is the sysfs
    /// directory and attribute name, with the attribute's own text.
    pub(crate) fn observations(
        &self,
        ctx: &Context<'_>,
    ) -> Result<Vec<Observation>, InstrumentError> {
        let prov = |attr: &str, raw: &[u8]| Provenance {
            transport: Transport::Sysfs,
            broker: self.dir.display().to_string(),
            topic: WorldText::new(attr, 64),
            raw_payload: WorldText::from_bytes_lossy(raw, 64),
            retained: false,
        };
        let mut out = Vec::new();
        if let Attr::Value(Some(speed)) = &self.speed_mbit {
            out.push(ctx.make(
                "link_speed",
                pending::LINK_SPEED,
                decimal_u64(u64::from(*speed))?,
                Some((unit::MEGABIT_PER_SECOND, UnitBasis::InferredFromName)),
                prov("speed", &self.raw_speed),
            )?);
        }
        if let Attr::Value(up) = &self.carrier {
            out.push(ctx.make(
                "carrier",
                quantity::FLAG,
                decimal_u64(u64::from(*up))?,
                None,
                prov("carrier", &self.raw_carrier),
            )?);
        }
        Ok(out)
    }
}

/// Reads link state under an injectable root.
#[derive(Debug, Clone)]
pub struct LinkProbe {
    root: PathBuf,
}

impl Default for LinkProbe {
    fn default() -> Self {
        Self::new(DEFAULT_NET_ROOT)
    }
}

fn read_attr<T>(
    dir: &SysfsDir,
    name: &str,
    parse: impl Fn(&str) -> Option<T>,
) -> (Attr<T>, Vec<u8>) {
    match dir.read_bytes(name) {
        Err(InstrumentError::Absent(_)) => (Attr::Missing, Vec::new()),
        Err(_) => (Attr::Unreadable, Vec::new()),
        Ok(raw) => {
            let attr = match std::str::from_utf8(&raw)
                .map(str::trim)
                .ok()
                .and_then(&parse)
            {
                Some(v) => Attr::Value(v),
                None => Attr::Unrecognised(WorldText::from_bytes_lossy(&raw, 64)),
            };
            (attr, raw)
        }
    }
}

fn parse_speed(text: &str) -> Option<Option<u32>> {
    if text == "-1" {
        return Some(None);
    }
    // Digits only: no sign, no space, no exponent. Bounded to u32.
    if text.is_empty() || text.len() > 9 || !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    text.parse().ok().map(Some)
}

fn parse_carrier(text: &str) -> Option<bool> {
    match text {
        "0" => Some(false),
        "1" => Some(true),
        _ => None,
    }
}

impl LinkProbe {
    /// A probe that looks under `net_root` (normally [`DEFAULT_NET_ROOT`]).
    pub fn new(net_root: impl Into<PathBuf>) -> Self {
        Self {
            root: net_root.into(),
        }
    }

    /// Reads the four attributes. [`CheckError::Sysfs`] with
    /// [`InstrumentError::Absent`] if the interface directory does not exist.
    pub fn read(&self, interface: &Interface) -> Result<LinkState, CheckError> {
        let path = self.root.join(interface.as_str());
        if !path.is_dir() {
            return Err(CheckError::Sysfs(InstrumentError::Absent(
                "network interface".to_owned(),
            )));
        }
        let dir = SysfsDir::new(&path);
        let (operstate, _) = read_attr(&dir, "operstate", OperState::parse);
        let (carrier, raw_carrier) = read_attr(&dir, "carrier", parse_carrier);
        let (speed_mbit, raw_speed) = read_attr(&dir, "speed", parse_speed);
        let (duplex, _) = read_attr(&dir, "duplex", Duplex::parse);
        Ok(LinkState {
            interface: interface.clone(),
            operstate,
            carrier,
            speed_mbit,
            duplex,
            dir: path,
            raw_speed,
            raw_carrier,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sawbones_instrument::ManualClock;
    use sawbones_reading::{Ident, UtcNanos};
    use std::fs;
    use std::path::Path;

    fn scratch(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "sawbones-netcheck-link-{tag}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn make_iface(root: &Path, name: &str, attrs: &[(&str, &str)]) {
        let d = root.join(name);
        fs::create_dir_all(&d).unwrap();
        for (k, v) in attrs {
            fs::write(d.join(k), v).unwrap();
        }
    }

    fn eth() -> Interface {
        Interface::new("eth0").unwrap()
    }

    fn ctx<'a>(id: &'a Ident, clock: &'a ManualClock) -> Context<'a> {
        Context {
            instrument: id,
            clock,
            endpoint: "eth0",
            uncertainty_ns: 1_000_000_000,
        }
    }

    fn state(root: &PathBuf) -> LinkState {
        LinkProbe::new(root).read(&eth()).unwrap()
    }

    #[test]
    fn a_healthy_gigabit_link_has_no_findings() {
        let root = scratch("ok");
        make_iface(
            &root,
            "eth0",
            &[
                ("operstate", "up\n"),
                ("carrier", "1\n"),
                ("speed", "1000\n"),
                ("duplex", "full\n"),
            ],
        );
        let s = state(&root);
        assert_eq!(s.operstate, Attr::Value(OperState::Up));
        assert_eq!(s.carrier, Attr::Value(true));
        assert_eq!(s.speed_mbit, Attr::Value(Some(1000)));
        assert_eq!(s.duplex, Attr::Value(Duplex::Full));
        assert!(s.assess(1000).is_empty());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_gigabit_port_that_negotiated_100_is_a_finding() {
        let root = scratch("slow");
        make_iface(
            &root,
            "eth0",
            &[
                ("operstate", "up"),
                ("carrier", "1"),
                ("speed", "100"),
                ("duplex", "full"),
            ],
        );
        assert_eq!(
            state(&root).assess(1000),
            [LinkFinding::SlowerThanExpected {
                expected_mbit: 1000,
                negotiated_mbit: 100
            }]
        );
        assert!(state(&root).assess(100).is_empty());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn boundary_speed_equal_to_expected_is_fine_and_one_below_is_not() {
        let root = scratch("edge");
        make_iface(&root, "eth0", &[("carrier", "1"), ("speed", "999")]);
        assert_eq!(state(&root).assess(1000).len(), 1);
        make_iface(&root, "eth0", &[("carrier", "1"), ("speed", "1000")]);
        assert!(state(&root).assess(1000).is_empty());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn half_duplex_is_a_finding() {
        let root = scratch("half");
        make_iface(
            &root,
            "eth0",
            &[("carrier", "1"), ("speed", "100"), ("duplex", "half")],
        );
        let f = state(&root).assess(100);
        assert_eq!(f, [LinkFinding::HalfDuplex]);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn no_carrier_is_the_only_finding_when_the_cable_is_out() {
        let root = scratch("down");
        make_iface(
            &root,
            "eth0",
            &[
                ("operstate", "down"),
                ("carrier", "0"),
                ("speed", "-1"),
                ("duplex", "unknown"),
            ],
        );
        let s = state(&root);
        assert_eq!(s.speed_mbit, Attr::Value(None));
        assert_eq!(s.assess(1000), [LinkFinding::NoCarrier]);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn unreadable_attributes_while_down_are_not_an_error() {
        // A directory where the file should be makes the read fail with an
        // I/O error, standing in for the kernel's EINVAL.
        let root = scratch("unreadable");
        make_iface(&root, "eth0", &[("operstate", "down")]);
        for attr in ["carrier", "speed", "duplex"] {
            fs::create_dir_all(root.join("eth0").join(attr)).unwrap();
        }
        let s = state(&root);
        assert_eq!(s.carrier, Attr::Unreadable);
        assert_eq!(s.speed_mbit, Attr::Unreadable);
        assert_eq!(s.duplex, Attr::Unreadable);
        assert_eq!(s.assess(1000), [LinkFinding::NoCarrier]);
        let clock = ManualClock::new(UtcNanos::from_unix_nanos(0));
        let id = Ident::new("netcheck").unwrap();
        assert!(s.observations(&ctx(&id, &clock)).unwrap().is_empty());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn carrier_with_unknown_speed_is_flagged() {
        let root = scratch("unknown");
        make_iface(&root, "eth0", &[("carrier", "1"), ("speed", "-1")]);
        assert_eq!(state(&root).assess(1000), [LinkFinding::SpeedUnknown]);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn missing_attributes_are_missing_and_a_missing_interface_is_absent() {
        let root = scratch("missing");
        make_iface(&root, "eth0", &[]);
        let s = state(&root);
        assert_eq!(s.operstate, Attr::Missing);
        assert!(s.assess(1000).is_empty());
        let err = LinkProbe::new(&root)
            .read(&Interface::new("nope0").unwrap())
            .unwrap_err();
        assert!(matches!(err, CheckError::Sysfs(InstrumentError::Absent(_))));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn hostile_attribute_contents_are_unrecognised_not_trusted() {
        let root = scratch("hostile");
        make_iface(
            &root,
            "eth0",
            &[
                ("operstate", "up; rm -rf /\n"),
                ("carrier", "2"),
                ("speed", "1e3"),
                ("duplex", "FULL"),
            ],
        );
        let s = state(&root);
        assert!(matches!(s.operstate, Attr::Unrecognised(_)));
        assert!(matches!(s.carrier, Attr::Unrecognised(_)));
        assert!(matches!(s.speed_mbit, Attr::Unrecognised(_)));
        assert!(matches!(s.duplex, Attr::Unrecognised(_)));
        for speed in ["-5", "+100", " ", "", "99999999999", "0x10", "1 000"] {
            fs::write(root.join("eth0/speed"), speed).unwrap();
            assert!(
                matches!(state(&root).speed_mbit, Attr::Unrecognised(_)),
                "{speed:?}"
            );
        }
        fs::write(root.join("eth0/speed"), [0xffu8, 0xfe]).unwrap();
        assert!(matches!(state(&root).speed_mbit, Attr::Unrecognised(_)));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn speed_zero_is_a_value_below_any_expectation() {
        let root = scratch("zero");
        make_iface(&root, "eth0", &[("carrier", "1"), ("speed", "0")]);
        assert_eq!(
            state(&root).assess(10),
            [LinkFinding::SlowerThanExpected {
                expected_mbit: 10,
                negotiated_mbit: 0
            }]
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn observations_carry_speed_and_carrier_with_sysfs_provenance() {
        let root = scratch("obs");
        make_iface(&root, "eth0", &[("carrier", "1"), ("speed", "1000\n")]);
        let clock = ManualClock::new(UtcNanos::from_unix_nanos(42));
        let id = Ident::new("netcheck").unwrap();
        let obs = state(&root).observations(&ctx(&id, &clock)).unwrap();
        assert_eq!(obs.len(), 2);
        assert_eq!(obs[0].source_id.as_str(), "netcheck/link_speed");
        assert_eq!(obs[0].unit_basis, UnitBasis::InferredFromName);
        assert_eq!(obs[1].source_id.as_str(), "netcheck/carrier");
        assert_eq!(obs[1].quantity.as_str(), "flag");
        assert_eq!(obs[1].unit_basis, UnitBasis::Unknown);
        assert!(matches!(
            obs[0].timestamp_quality,
            sawbones_reading::TimestampQuality::HostReceive {
                uncertainty_ns: 1_000_000_000
            }
        ));
        assert_eq!(obs[0].quantity.as_str(), pending::LINK_SPEED);
        assert_eq!(obs[0].value.text(), "1000");
        assert_eq!(obs[0].unit.as_ref().unwrap().as_str(), "Mbit/s");
        assert_eq!(obs[0].provenance.transport, Transport::Sysfs);
        assert_eq!(obs[0].provenance.topic, WorldText::new("speed", 64));
        assert_eq!(obs[0].received_at.as_unix_nanos(), 42);
        assert_eq!(obs[1].quantity.as_str(), "flag");
        assert_eq!(obs[1].value.text(), "1");
        assert!(obs[1].unit.is_none());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn the_default_probe_looks_under_sys_class_net() {
        assert_eq!(LinkProbe::default().root, PathBuf::from("/sys/class/net"));
    }
}
