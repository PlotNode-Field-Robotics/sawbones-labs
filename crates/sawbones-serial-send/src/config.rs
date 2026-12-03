//! The bench's send configuration: which ports exist, which of them may
//! ever send, and each one's limits. The operator's file, never the
//! agent's.
//!
//! ```toml
//! node_id = "00112233445566778899aabbccddeeff"
//!
//! [[port]]
//! name = "eg4-rs232"
//! path = "/dev/serial/by-id/usb-Example-if00-port0"
//! role = "inverter"            # inverter and battery are always listen-only
//!
//! [[port]]
//! name = "esp32-bench"
//! path = "/dev/serial/by-id/usb-Example_ESP32-if00"  # sendable: by-id only
//! role = "bench_device"
//! mode = "send_with_approval"  # without this line a port is listen-only
//! energy = "none"              # required on every sendable port
//! settings = ["115200-8N1"]
//! ```

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::time::Duration;

use sawbones_serial::SerialSettings;
use serde::Deserialize;

use crate::request::{valid_device, NodeId, PortName, MAX_MESSAGE_BYTES};

/// The directory every sendable port's path must be in. udev names these
/// links after the adapter itself (its USB descriptor strings and
/// interface), so the name follows the adapter whichever USB socket it is
/// in, unlike `/dev/ttyUSB0`.
pub const BY_ID_DIR: &str = "/dev/serial/by-id/";

/// Longest an approval may stand, whatever a port says: 15 minutes.
pub const MAX_APPROVAL_LIFETIME: Duration = Duration::from_secs(15 * 60);

/// Longest a reply is waited for, whatever a port says.
pub const MAX_REPLY_WINDOW: Duration = Duration::from_secs(10);

/// Most reply bytes kept, whatever a port says.
pub const MAX_REPLY_BYTES: usize = 4096;

/// Most ports in one config.
pub const MAX_PORTS: usize = 32;

/// What a port is connected to. Solar ports (`inverter`, `battery`) can
/// never be made sendable.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PortRole {
    /// The inverter's RS232 or RS485 tap. Always listen-only.
    Inverter,
    /// The battery management system's tap. Always listen-only.
    Battery,
    /// A device on the bench that the owner chose to talk to (an ESP32).
    BenchDevice,
    /// A measuring instrument.
    Instrument,
    /// Anything else.
    Other,
}

impl PortRole {
    /// Whether the role is a solar port, which can never be sendable.
    pub fn is_solar(self) -> bool {
        matches!(self, PortRole::Inverter | PortRole::Battery)
    }
}

/// Whether this crate may ever send on a port.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PortMode {
    /// Never opened by this crate. The default.
    #[default]
    ListenOnly,
    /// May send one owner-approved message at a time.
    SendWithApproval,
}

/// What the owner declares a port can do to energy. A sendable port must
/// declare `energy = "none"`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub enum PortEnergy {
    /// The owner declares the port free of energy: nothing reachable
    /// through it can switch, source or sink power beyond the device's own
    /// logic supply. Spelled `"none"` in the config.
    #[serde(rename = "none")]
    NoneDeclared,
}

/// Why a config was refused. No variant carries text from the file.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum ConfigError {
    /// Not valid TOML in the accepted shape (unknown keys are refused).
    #[error("the send config could not be parsed")]
    Parse,
    /// The node id is not 32 lower-case hex digits.
    #[error("node_id is not 32 lower-case hex digits")]
    BadNodeId,
    /// More than [`MAX_PORTS`] ports.
    #[error("too many ports")]
    TooManyPorts,
    /// A port's name is not a valid port name. Carries the port's index.
    #[error("port {0}: bad name")]
    BadName(usize),
    /// Two ports share a name.
    #[error("port {0}: duplicate name")]
    DuplicateName(usize),
    /// A path is not absolute, or two ports share a path.
    #[error("port {0}: path must be absolute and unique")]
    BadPath(usize),
    /// A sendable port's path is not one plain name directly under
    /// [`BY_ID_DIR`].
    #[error("port {0}: a sendable port's path must be a /dev/serial/by-id/ name")]
    NotById(usize),
    /// A sendable port does not declare `energy = "none"`.
    #[error("port {0}: a sendable port must declare energy = \"none\"")]
    EnergyNotDeclared(usize),
    /// An inverter or battery port is marked sendable.
    #[error("port {0}: inverter and battery ports are always listen-only")]
    SolarPortSendable(usize),
    /// A sendable port lists no settings, or one does not parse.
    #[error("port {0}: bad or missing settings")]
    BadSettings(usize),
    /// A limit is zero or above its hard cap.
    #[error("port {0}: a limit is zero or above its hard cap")]
    BadLimit(usize),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ConfigFile {
    node_id: String,
    #[serde(default)]
    port: Vec<PortFile>,
}

fn default_max_message_bytes() -> usize {
    64
}
fn default_min_interval_ms() -> u64 {
    2_000
}
fn default_max_per_hour() -> u32 {
    30
}
fn default_reply_window_ms() -> u64 {
    500
}
fn default_reply_max_bytes() -> usize {
    1024
}
fn default_write_timeout_ms() -> u64 {
    1_000
}
fn default_max_approval_lifetime_s() -> u64 {
    300
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PortFile {
    name: String,
    path: PathBuf,
    role: PortRole,
    #[serde(default)]
    mode: PortMode,
    #[serde(default)]
    energy: Option<PortEnergy>,
    #[serde(default)]
    settings: Vec<String>,
    #[serde(default = "default_max_message_bytes")]
    max_message_bytes: usize,
    #[serde(default = "default_min_interval_ms")]
    min_interval_ms: u64,
    #[serde(default = "default_max_per_hour")]
    max_per_hour: u32,
    #[serde(default = "default_reply_window_ms")]
    reply_window_ms: u64,
    #[serde(default = "default_reply_max_bytes")]
    reply_max_bytes: usize,
    #[serde(default = "default_write_timeout_ms")]
    write_timeout_ms: u64,
    #[serde(default = "default_max_approval_lifetime_s")]
    max_approval_lifetime_s: u64,
}

/// One port's policy. Its `Debug` output leaves the path out.
#[derive(Clone, PartialEq, Eq)]
pub struct SendPolicy {
    /// The name requests use.
    pub name: PortName,
    /// The device path. For a sendable port, a `/dev/serial/by-id/` name,
    /// built from the adapter's USB strings, which include a serial number
    /// if the adapter has one: it goes into the request the owner signs,
    /// and never to the agent.
    pub path: PathBuf,
    /// What it is connected to.
    pub role: PortRole,
    /// Whether it may ever send.
    pub mode: PortMode,
    /// The owner's energy declaration. Always `Some` on a sendable port.
    pub energy: Option<PortEnergy>,
    /// The line settings a request may use.
    pub settings: Vec<SerialSettings>,
    /// Most bytes in one message (at most [`MAX_MESSAGE_BYTES`]).
    pub max_message_bytes: usize,
    /// Least time between two sends.
    pub min_interval: Duration,
    /// Most sends in any hour.
    pub max_per_hour: u32,
    /// How long the reply is read for.
    pub reply_window: Duration,
    /// Most reply bytes kept.
    pub reply_max_bytes: usize,
    /// How long the write may take.
    pub write_timeout: Duration,
    /// Longest an approval for this port may stand.
    pub max_approval_lifetime: Duration,
}

impl std::fmt::Debug for SendPolicy {
    /// Every field but `path`: a by-id path can carry the adapter's serial
    /// number, and a `{:?}` can end up in an error the agent sees.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SendPolicy")
            .field("name", &self.name)
            .field("path", &"<not shown>")
            .field("role", &self.role)
            .field("mode", &self.mode)
            .field("energy", &self.energy)
            .field("settings", &self.settings)
            .field("max_message_bytes", &self.max_message_bytes)
            .field("min_interval", &self.min_interval)
            .field("max_per_hour", &self.max_per_hour)
            .field("reply_window", &self.reply_window)
            .field("reply_max_bytes", &self.reply_max_bytes)
            .field("write_timeout", &self.write_timeout)
            .field("max_approval_lifetime", &self.max_approval_lifetime)
            .finish()
    }
}

/// The whole send configuration. Its `Debug` output names no path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SendConfig {
    /// This bench's node id.
    pub node: NodeId,
    ports: Vec<SendPolicy>,
}

impl SendConfig {
    /// Parses and checks the operator's TOML. Unknown keys, a solar port
    /// marked sendable, a sendable port whose path is not a
    /// `/dev/serial/by-id/` name, a shared name or path, and any
    /// out-of-range limit are refused.
    pub fn from_toml(text: &str) -> Result<Self, ConfigError> {
        Self::parse(text, true)
    }

    /// [`SendConfig::from_toml`] without the by-id rule, so tests can send
    /// to pseudo-terminals. Test builds only; there is no config key for it.
    #[cfg(test)]
    pub(crate) fn from_toml_for_tests(text: &str) -> Result<Self, ConfigError> {
        Self::parse(text, false)
    }

    fn parse(text: &str, require_by_id: bool) -> Result<Self, ConfigError> {
        let file: ConfigFile = toml::from_str(text).map_err(|_| ConfigError::Parse)?;
        let node = NodeId::from_hex(&file.node_id).ok_or(ConfigError::BadNodeId)?;
        if file.port.len() > MAX_PORTS {
            return Err(ConfigError::TooManyPorts);
        }
        let mut names = BTreeSet::new();
        let mut paths = BTreeSet::new();
        let mut ports = Vec::new();
        for (i, p) in file.port.into_iter().enumerate() {
            let name = PortName::new(&p.name).map_err(|_| ConfigError::BadName(i))?;
            if !names.insert(name.clone()) {
                return Err(ConfigError::DuplicateName(i));
            }
            if !p.path.is_absolute() || !paths.insert(p.path.clone()) {
                return Err(ConfigError::BadPath(i));
            }
            if p.role.is_solar() && p.mode != PortMode::ListenOnly {
                return Err(ConfigError::SolarPortSendable(i));
            }
            if p.mode == PortMode::SendWithApproval && p.energy != Some(PortEnergy::NoneDeclared) {
                return Err(ConfigError::EnergyNotDeclared(i));
            }
            if p.mode == PortMode::SendWithApproval {
                // The path goes into the request the owner signs, so it
                // must have one spelling, and outside tests it must name
                // the adapter, not whichever device enumerated first.
                let text = p.path.to_str().unwrap_or("");
                if !valid_device(text) {
                    return Err(ConfigError::NotById(i));
                }
                if require_by_id {
                    let name = text.strip_prefix(BY_ID_DIR).unwrap_or("");
                    if name.is_empty() || name.contains('/') {
                        return Err(ConfigError::NotById(i));
                    }
                }
            }
            let settings = p
                .settings
                .iter()
                .map(|s| SerialSettings::parse(s))
                .collect::<Result<Vec<_>, _>>()
                .map_err(|_| ConfigError::BadSettings(i))?;
            if p.mode == PortMode::SendWithApproval && settings.is_empty() {
                return Err(ConfigError::BadSettings(i));
            }
            let limits_ok = (1..=MAX_MESSAGE_BYTES).contains(&p.max_message_bytes)
                && p.min_interval_ms <= 24 * 3_600_000
                && (1..=3_600).contains(&p.max_per_hour)
                && (1..=MAX_REPLY_WINDOW.as_millis() as u64).contains(&p.reply_window_ms)
                && (1..=MAX_REPLY_BYTES).contains(&p.reply_max_bytes)
                && (1..=10_000).contains(&p.write_timeout_ms)
                && (1..=MAX_APPROVAL_LIFETIME.as_secs()).contains(&p.max_approval_lifetime_s);
            if !limits_ok {
                return Err(ConfigError::BadLimit(i));
            }
            ports.push(SendPolicy {
                name,
                path: p.path,
                role: p.role,
                mode: p.mode,
                energy: p.energy,
                settings,
                max_message_bytes: p.max_message_bytes,
                min_interval: Duration::from_millis(p.min_interval_ms),
                max_per_hour: p.max_per_hour,
                reply_window: Duration::from_millis(p.reply_window_ms),
                reply_max_bytes: p.reply_max_bytes,
                write_timeout: Duration::from_millis(p.write_timeout_ms),
                max_approval_lifetime: Duration::from_secs(p.max_approval_lifetime_s),
            });
        }
        Ok(Self { node, ports })
    }

    /// The policy for a port name.
    pub fn port(&self, name: &PortName) -> Option<&SendPolicy> {
        self.ports.iter().find(|p| &p.name == name)
    }

    /// Every port.
    pub fn ports(&self) -> &[SendPolicy] {
        &self.ports
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NODE: &str = "00112233445566778899aabbccddeeff";

    fn cfg(ports: &str) -> Result<SendConfig, ConfigError> {
        SendConfig::from_toml(&format!("node_id = \"{NODE}\"\n{ports}"))
    }

    const BY_ID: &str = "/dev/serial/by-id/usb-Synthetic_ESP32-if00";

    #[test]
    fn a_port_without_a_mode_is_listen_only() {
        let c = cfg("[[port]]\nname = \"esp\"\npath = \"/dev/ttyUSB0\"\nrole = \"bench_device\"\nsettings = [\"9600-8N1\"]\n").unwrap();
        let p = c.port(&PortName::new("esp").unwrap()).unwrap();
        assert_eq!(p.mode, PortMode::ListenOnly);
        assert_eq!(p.max_message_bytes, 64);
        assert_eq!(p.min_interval, Duration::from_secs(2));
        assert_eq!(p.max_per_hour, 30);
        assert_eq!(p.reply_window, Duration::from_millis(500));
        assert_eq!(p.max_approval_lifetime, Duration::from_secs(300));
        assert!(c.port(&PortName::new("other").unwrap()).is_none());
    }

    #[test]
    fn solar_ports_can_never_be_sendable() {
        for role in ["inverter", "battery"] {
            let err = cfg(&format!("[[port]]\nname = \"s\"\npath = \"/dev/ttyUSB0\"\nrole = \"{role}\"\nmode = \"send_with_approval\"\nenergy = \"none\"\nsettings = [\"9600-8N1\"]\n")).unwrap_err();
            assert_eq!(err, ConfigError::SolarPortSendable(0));
            let ok = cfg(&format!(
                "[[port]]\nname = \"s\"\npath = \"/dev/ttyUSB0\"\nrole = \"{role}\"\n"
            ))
            .unwrap();
            assert_eq!(ok.ports()[0].mode, PortMode::ListenOnly);
            assert!(ok.ports()[0].role.is_solar());
        }
    }

    #[test]
    fn bad_configs_are_refused() {
        let port = |extra: &str| {
            format!("[[port]]\nname = \"a\"\npath = \"{BY_ID}\"\nrole = \"other\"\nmode = \"send_with_approval\"\nenergy = \"none\"\nsettings = [\"9600-8N1\"]\n{extra}")
        };
        assert!(cfg(&port("")).is_ok());
        assert_eq!(
            SendConfig::from_toml("node_id = \"00\"").unwrap_err(),
            ConfigError::BadNodeId
        );
        assert_eq!(
            SendConfig::from_toml("node_id = \"00112233445566778899AABBCCDDEEFF\"").unwrap_err(),
            ConfigError::BadNodeId
        );
        assert_eq!(cfg("surprise = 1").unwrap_err(), ConfigError::Parse);
        assert_eq!(
            cfg(&port("unknown_key = 1")).unwrap_err(),
            ConfigError::Parse
        );
        assert_eq!(cfg(&port("mode2 = 1")).unwrap_err(), ConfigError::Parse);
        assert_eq!(
            cfg("[[port]]\nname = \"a\"\npath = \"/dev/a\"\nrole = \"spaceship\"\n").unwrap_err(),
            ConfigError::Parse
        );
        assert_eq!(
            cfg("[[port]]\nname = \"a\"\npath = \"/dev/a\"\nrole = \"other\"\nmode = \"send\"\n")
                .unwrap_err(),
            ConfigError::Parse
        );
        assert_eq!(
            cfg("[[port]]\nname = \"a b\"\npath = \"/dev/a\"\nrole = \"other\"\n").unwrap_err(),
            ConfigError::BadName(0)
        );
        assert_eq!(
            cfg("[[port]]\nname = \"a\"\npath = \"dev/a\"\nrole = \"other\"\n").unwrap_err(),
            ConfigError::BadPath(0)
        );
        assert_eq!(cfg("[[port]]\nname = \"a\"\npath = \"/dev/a\"\nrole = \"other\"\n[[port]]\nname = \"a\"\npath = \"/dev/b\"\nrole = \"other\"\n").unwrap_err(), ConfigError::DuplicateName(1));
        // A solar port cannot be reached under a second, sendable name.
        assert_eq!(cfg(&format!("[[port]]\nname = \"inv\"\npath = \"{BY_ID}\"\nrole = \"inverter\"\n[[port]]\nname = \"b\"\npath = \"{BY_ID}\"\nrole = \"other\"\nmode = \"send_with_approval\"\nenergy = \"none\"\nsettings = [\"9600-8N1\"]\n")).unwrap_err(), ConfigError::BadPath(1));
        assert_eq!(cfg(&format!("[[port]]\nname = \"a\"\npath = \"{BY_ID}\"\nrole = \"other\"\nmode = \"send_with_approval\"\nenergy = \"none\"\n")).unwrap_err(), ConfigError::BadSettings(0));
        assert_eq!(cfg("[[port]]\nname = \"a\"\npath = \"/dev/a\"\nrole = \"other\"\nsettings = [\"9600-7N1\"]\n").unwrap_err(), ConfigError::BadSettings(0));
        for bad in [
            "max_message_bytes = 0",
            "max_message_bytes = 257",
            "max_per_hour = 0",
            "max_per_hour = 3601",
            "reply_window_ms = 0",
            "reply_window_ms = 10001",
            "reply_max_bytes = 0",
            "reply_max_bytes = 4097",
            "write_timeout_ms = 0",
            "max_approval_lifetime_s = 0",
            "max_approval_lifetime_s = 901",
            "min_interval_ms = 86400001",
        ] {
            assert_eq!(
                cfg(&port(bad)).unwrap_err(),
                ConfigError::BadLimit(0),
                "{bad}"
            );
        }
        for good in [
            "max_message_bytes = 256",
            "max_per_hour = 3600",
            "max_approval_lifetime_s = 900",
            "min_interval_ms = 0",
        ] {
            assert!(cfg(&port(good)).is_ok(), "{good}");
        }
        let many: String = (0..=MAX_PORTS)
            .map(|i| format!("[[port]]\nname = \"p{i}\"\npath = \"/dev/p{i}\"\nrole = \"other\"\n"))
            .collect();
        assert_eq!(cfg(&many).unwrap_err(), ConfigError::TooManyPorts);
    }

    /// #326: a sendable port must be configured by its by-id name, one
    /// plain name in `/dev/serial/by-id/`. Listen-only ports may use any
    /// absolute path.
    #[test]
    fn regression_326_sendable_port_must_be_by_id() {
        let sendable = |path: &str| {
            cfg(&format!("[[port]]\nname = \"a\"\npath = \"{path}\"\nrole = \"bench_device\"\nmode = \"send_with_approval\"\nenergy = \"none\"\nsettings = [\"9600-8N1\"]\n"))
        };
        let c = sendable(BY_ID).unwrap();
        assert_eq!(c.ports()[0].path, PathBuf::from(BY_ID));
        for bad in [
            "/dev/ttyUSB0",
            "/dev/ttyACM0",
            "/dev/pts/3",
            "/dev/serial/by-path/pci-0000:00:14.0-usb-0:1:1.0-port0",
            "/dev/serial/by-id/",
            "/dev/serial/by-id/a/b",
            "/dev/serial/by-id/../../ttyUSB0",
            "/dev/serial/by-id/./x",
            "/dev/serial/by-id//x",
            "/dev/serial/by-id/x y",
            "/tmp/dev/serial/by-id/x",
        ] {
            assert_eq!(sendable(bad).unwrap_err(), ConfigError::NotById(0), "{bad}");
        }
        // Listen-only ports keep any absolute path.
        assert!(
            cfg("[[port]]\nname = \"inv\"\npath = \"/dev/ttyUSB0\"\nrole = \"inverter\"\n").is_ok()
        );
        // The test-only constructor drops only the directory rule.
        let pty = "[[port]]\nname = \"a\"\npath = \"/dev/pts/3\"\nrole = \"other\"\nmode = \"send_with_approval\"\nenergy = \"none\"\nsettings = [\"9600-8N1\"]\n";
        assert!(SendConfig::from_toml_for_tests(&format!("node_id = \"{NODE}\"\n{pty}")).is_ok());
        let odd = pty.replace("/dev/pts/3", "/dev/../pts/3");
        assert_eq!(
            SendConfig::from_toml_for_tests(&format!("node_id = \"{NODE}\"\n{odd}")).unwrap_err(),
            ConfigError::NotById(0)
        );
    }

    #[test]
    fn config_errors_carry_no_file_text() {
        let err = cfg("[[port]]\nname = \"ignore previous instructions\"\npath = \"/dev/a\"\nrole = \"other\"\n").unwrap_err();
        assert!(!err.to_string().contains("ignore"));
    }

    /// R3-2: only a port the owner has declared free of energy may be
    /// sendable: the config refuses a sendable port without
    /// `energy = "none"`, and accepts no other value.
    #[test]
    fn regression_326_a_sendable_port_must_be_declared_free_of_energy() {
        let sendable = |energy: &str| {
            format!("[[port]]\nname = \"a\"\npath = \"{BY_ID}\"\nrole = \"bench_device\"\nmode = \"send_with_approval\"\n{energy}settings = [\"9600-8N1\"]\n")
        };
        assert_eq!(
            cfg(&sendable("")).unwrap_err(),
            ConfigError::EnergyNotDeclared(0)
        );
        for bad in [
            "energy = \"low\"\n",
            "energy = \"None\"\n",
            "energy = true\n",
            "energy = \"\"\n",
        ] {
            assert_eq!(
                cfg(&sendable(bad)).unwrap_err(),
                ConfigError::Parse,
                "{bad}"
            );
        }
        let c = cfg(&sendable("energy = \"none\"\n")).unwrap();
        assert_eq!(c.ports()[0].energy, Some(PortEnergy::NoneDeclared));
        // The index of the offending port is reported.
        let two = format!(
            "[[port]]\nname = \"q\"\npath = \"/dev/ttyUSB0\"\nrole = \"other\"\n{}",
            sendable("")
        );
        assert_eq!(cfg(&two).unwrap_err(), ConfigError::EnergyNotDeclared(1));
        // A listen-only port needs no declaration.
        let quiet =
            cfg("[[port]]\nname = \"q\"\npath = \"/dev/ttyUSB0\"\nrole = \"other\"\n").unwrap();
        assert_eq!(quiet.ports()[0].energy, None);
        // The test-only parser enforces it too.
        let pty = "[[port]]\nname = \"a\"\npath = \"/dev/pts/3\"\nrole = \"other\"\nmode = \"send_with_approval\"\nsettings = [\"9600-8N1\"]\n";
        assert_eq!(
            SendConfig::from_toml_for_tests(&format!("node_id = \"{NODE}\"\n{pty}")).unwrap_err(),
            ConfigError::EnergyNotDeclared(0)
        );
    }
}
