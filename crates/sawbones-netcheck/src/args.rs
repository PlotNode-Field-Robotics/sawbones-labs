//! Typed, validated inputs. No free-form string reaches an argument list:
//! every value that ends up in an argv is one of these types (or a fixed
//! token in this crate).

use std::fmt;
use std::net::Ipv4Addr;

use thiserror::Error;

/// Why an input was refused. The offending text is never part of the error.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[non_exhaustive]
pub enum ArgError {
    /// The interface name was empty.
    #[error("interface name is empty")]
    InterfaceEmpty,
    /// The interface name was longer than 15 bytes (the kernel limit).
    #[error("interface name is longer than 15 bytes")]
    InterfaceTooLong,
    /// The interface name held a character outside `A-Z a-z 0-9 _ . -`.
    #[error("interface name has a character outside A-Z a-z 0-9 _ . -")]
    InterfaceBadCharacter,
    /// The interface name was `.` or `..`, or began with `-` (which an
    /// argument parser would read as a flag).
    #[error("interface name is not allowed: dot name or leading dash")]
    InterfaceReserved,
    /// The target was empty.
    #[error("target is empty")]
    TargetEmpty,
    /// The target was longer than 253 bytes.
    #[error("target is longer than 253 bytes")]
    TargetTooLong,
    /// The target was neither an IPv4 literal nor a conservative hostname.
    #[error("target is not an IPv4 literal or a conservative hostname")]
    TargetBad,
    /// A port of 0.
    #[error("port must be 1 to 65535")]
    PortZero,
    /// A duration of 0 or above the cap.
    #[error("test duration must be 1 to {max} seconds", max = TestSeconds::MAX)]
    DurationOutOfRange,
    /// A UDP rate of 0 or above the cap.
    #[error("UDP rate must be 1 to {max} Mbit/s", max = UdpMbit::MAX)]
    RateOutOfRange,
}

/// A kernel network interface name.
///
/// Rules: 1 to 15 bytes of `A-Z a-z 0-9 _ . -`, not `.` or `..`, and not
/// starting with `-`. The kernel itself allows a leading dash; this type does
/// not, so a name can never look like a flag
/// (see `dev_valid_name` in the kernel's `net/core/dev.c`).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Interface(String);

impl Interface {
    /// Longest name, in bytes (the kernel's `IFNAMSIZ` minus the NUL).
    pub const MAX_BYTES: usize = 15;

    /// Validates a name.
    pub fn new(name: &str) -> Result<Self, ArgError> {
        if name.is_empty() {
            return Err(ArgError::InterfaceEmpty);
        }
        if name.len() > Self::MAX_BYTES {
            return Err(ArgError::InterfaceTooLong);
        }
        if !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
        {
            return Err(ArgError::InterfaceBadCharacter);
        }
        if name == "." || name == ".." || name.starts_with('-') {
            return Err(ArgError::InterfaceReserved);
        }
        Ok(Self(name.to_owned()))
    }

    /// The name.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for Interface {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Where an `iperf3` client connects: an IPv4 literal or a conservative
/// hostname. Whether the target is one of the owner's own hosts is not decided
/// here; that is the scope check's job (`docs/toolkit/README.md`, section 7).
///
/// Hostname rules: at most 253 bytes; dot-separated labels of 1 to 63 bytes of
/// `A-Z a-z 0-9 -`; no label starts or ends with `-`; no trailing dot; the
/// last label is not all digits and does not start with `0x` (resolvers read
/// `10.1` or `0x7f.1` as numeric addresses). The text is stored lower-case.
/// An IPv4 literal is stored in canonical dotted form.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Target(String);

impl Target {
    /// Longest hostname, in bytes.
    pub const MAX_BYTES: usize = 253;

    /// Validates a target.
    pub fn new(text: &str) -> Result<Self, ArgError> {
        if text.is_empty() {
            return Err(ArgError::TargetEmpty);
        }
        if text.len() > Self::MAX_BYTES {
            return Err(ArgError::TargetTooLong);
        }
        // An IPv4 literal: std rejects leading zeros, whitespace and short
        // forms, and the canonical rendering is what we keep.
        if text.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
            return text
                .parse::<Ipv4Addr>()
                .map(|ip| Self(ip.to_string()))
                .map_err(|_| ArgError::TargetBad);
        }
        let lower = text.to_ascii_lowercase();
        let labels: Vec<&str> = lower.split('.').collect();
        for label in &labels {
            let ok_len = (1..=63).contains(&label.len());
            let ok_chars = label
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
            if !ok_len || !ok_chars || label.starts_with('-') || label.ends_with('-') {
                return Err(ArgError::TargetBad);
            }
        }
        let last = labels.last().copied().unwrap_or("");
        if last.bytes().all(|b| b.is_ascii_digit()) || last.starts_with("0x") {
            return Err(ArgError::TargetBad);
        }
        Ok(Self(lower))
    }

    /// The target as it goes into an argument list.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for Target {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// A TCP or UDP port, 1 to 65535.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Port(u16);

impl Port {
    /// The `iperf3` default server port.
    pub const IPERF3_DEFAULT: Port = Port(5201);

    /// Validates a port number.
    pub fn new(port: u16) -> Result<Self, ArgError> {
        if port == 0 {
            Err(ArgError::PortZero)
        } else {
            Ok(Self(port))
        }
    }

    /// The number.
    pub fn get(self) -> u16 {
        self.0
    }
}

/// How long an `iperf3` run lasts: 1 to 60 seconds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TestSeconds(u16);

impl TestSeconds {
    /// Longest test, in seconds.
    pub const MAX: u16 = 60;

    /// Validates a duration.
    pub fn new(seconds: u16) -> Result<Self, ArgError> {
        if (1..=Self::MAX).contains(&seconds) {
            Ok(Self(seconds))
        } else {
            Err(ArgError::DurationOutOfRange)
        }
    }

    /// The seconds.
    pub fn get(self) -> u16 {
        self.0
    }
}

/// The offered rate of a UDP `iperf3` run, in whole Mbit/s, 1 to 1000. UDP
/// sends at the rate asked for whatever the path can carry, so it is capped
/// and always passed explicitly.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct UdpMbit(u16);

impl UdpMbit {
    /// Highest rate, in Mbit/s.
    pub const MAX: u16 = 1000;

    /// Validates a rate.
    pub fn new(mbit: u16) -> Result<Self, ArgError> {
        if (1..=Self::MAX).contains(&mbit) {
            Ok(Self(mbit))
        } else {
            Err(ArgError::RateOutOfRange)
        }
    }

    /// The rate in Mbit/s.
    pub fn get(self) -> u16 {
        self.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn real_interface_names_pass() {
        for ok in [
            "eth0",
            "wlan1",
            "enp1s0",
            "end0",
            "br-lan",
            "a.b_c",
            "x",
            "123456789012345",
        ] {
            assert!(Interface::new(ok).is_ok(), "{ok}");
        }
    }

    #[test]
    fn interface_injection_attempts_are_refused() {
        let cases: &[(&str, ArgError)] = &[
            ("", ArgError::InterfaceEmpty),
            ("1234567890123456", ArgError::InterfaceTooLong),
            ("eth0 ", ArgError::InterfaceBadCharacter),
            ("eth 0", ArgError::InterfaceBadCharacter),
            ("eth0;reboot", ArgError::InterfaceBadCharacter),
            ("eth0|id", ArgError::InterfaceBadCharacter),
            ("$(id)", ArgError::InterfaceBadCharacter),
            ("`id`", ArgError::InterfaceBadCharacter),
            ("eth0\n", ArgError::InterfaceBadCharacter),
            ("eth0\0", ArgError::InterfaceBadCharacter),
            ("../eth0", ArgError::InterfaceBadCharacter),
            ("a/b", ArgError::InterfaceBadCharacter),
            ("eth:0", ArgError::InterfaceBadCharacter),
            ("ethé", ArgError::InterfaceBadCharacter),
            ("--help", ArgError::InterfaceReserved),
            ("-S", ArgError::InterfaceReserved),
            ("-", ArgError::InterfaceReserved),
            (".", ArgError::InterfaceReserved),
            ("..", ArgError::InterfaceReserved),
        ];
        for (text, want) in cases {
            assert_eq!(Interface::new(text), Err(*want), "{text:?}");
        }
    }

    #[test]
    fn interface_length_boundary_is_fifteen_bytes() {
        assert!(Interface::new(&"a".repeat(15)).is_ok());
        assert_eq!(
            Interface::new(&"a".repeat(16)),
            Err(ArgError::InterfaceTooLong)
        );
    }

    #[test]
    fn target_accepts_ipv4_and_hostnames() {
        assert_eq!(Target::new("192.0.2.10").unwrap().as_str(), "192.0.2.10");
        assert_eq!(Target::new("0.0.0.0").unwrap().as_str(), "0.0.0.0");
        assert_eq!(
            Target::new("Bench-Pi5.local").unwrap().as_str(),
            "bench-pi5.local"
        );
        assert_eq!(Target::new("host").unwrap().as_str(), "host");
        assert_eq!(
            Target::new("a1.b2-c.example").unwrap().as_str(),
            "a1.b2-c.example"
        );
    }

    #[test]
    fn target_injection_and_oddities_are_refused() {
        for bad in [
            "",
            "--help",
            "-h",
            "host name",
            "host;id",
            "host|id",
            "$(id)",
            "host\n",
            "host\0",
            "host/path",
            "host:5201",
            "[::1]",
            "::1",
            "http://host",
            "user@host",
            "-leading.example",
            "trailing-.example",
            "a..b",
            ".host",
            "host.",
            "256.1.1.1",
            "1.2.3",
            "1.2.3.4.5",
            "010.0.0.1",
            "1.2.3.4 ",
            " 1.2.3.4",
            "10.1",
            "host.123",
            "0x7f.1",
            "0x7f000001",
            "2130706433",
            "hôst",
        ] {
            assert!(Target::new(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn target_length_boundaries() {
        let label = "a".repeat(63);
        assert!(Target::new(&label).is_ok());
        assert!(Target::new(&"a".repeat(64)).is_err());
        // 253 bytes: 3 labels of 63 and one of 61, with three dots.
        let max = format!("{label}.{label}.{label}.{}", "a".repeat(61));
        assert_eq!(max.len(), 253);
        assert!(Target::new(&max).is_ok());
        assert_eq!(
            Target::new(&format!("{max}a")),
            Err(ArgError::TargetTooLong)
        );
    }

    #[test]
    fn numbers_have_hard_caps() {
        assert_eq!(Port::new(0), Err(ArgError::PortZero));
        assert_eq!(Port::new(1).unwrap().get(), 1);
        assert_eq!(Port::new(65535).unwrap().get(), 65535);
        assert_eq!(TestSeconds::new(0), Err(ArgError::DurationOutOfRange));
        assert_eq!(TestSeconds::new(1).unwrap().get(), 1);
        assert_eq!(TestSeconds::new(60).unwrap().get(), 60);
        assert_eq!(TestSeconds::new(61), Err(ArgError::DurationOutOfRange));
        assert_eq!(UdpMbit::new(0), Err(ArgError::RateOutOfRange));
        assert_eq!(UdpMbit::new(1000).unwrap().get(), 1000);
        assert_eq!(UdpMbit::new(1001), Err(ArgError::RateOutOfRange));
    }

    #[test]
    fn errors_never_echo_the_input() {
        let msg = Interface::new("eth0;SECRET").unwrap_err().to_string();
        assert!(!msg.contains("SECRET"));
        let msg = Target::new("host;SECRET").unwrap_err().to_string();
        assert!(!msg.contains("SECRET"));
    }
}
