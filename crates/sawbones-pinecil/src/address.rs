//! Validated Bluetooth device address and adapter name.
//!
//! Both become parts of a D-Bus object path
//! (`/org/bluez/hci0/dev_00_00_5E_00_53_01`) that is passed to `busctl` as
//! one argument. Nothing but hexadecimal digits, colons and the adapter
//! pattern can get through, so a hostile or mistyped string cannot change
//! which object a call goes to.
//!
//! Object path format: BlueZ `org.bluez.Device.rst`,
//! `[variable prefix]/{hci0,hci1,...}/dev_{BDADDR}`
//! (<https://github.com/bluez/bluez/blob/master/doc/org.bluez.Device.rst>).
//! That BlueZ writes the address in upper case with underscores is from its
//! `device.c` and the common `bluetoothctl` listings; to verify on the bench
//! computer.

use std::fmt;

/// Why an address or adapter name was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum AddressError {
    /// The Bluetooth address is not six pairs of hexadecimal digits
    /// separated by single colons.
    #[error("Bluetooth address must be six hexadecimal pairs separated by colons")]
    BadAddress,
    /// The adapter name is not `hci` followed by one to three digits.
    #[error("adapter name must be hci followed by one to three digits")]
    BadAdapter,
}

/// A 48-bit Bluetooth device address.
///
/// **Private data.** A device address identifies the owner's hardware. It
/// never appears in a fixture, a log line or a `Debug` print: `Debug` shows
/// a placeholder. [`fmt::Display`] writes it (for the operator and for the
/// endpoint field of provenance, which the host chooses to keep or not).
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct BluetoothAddress([u8; 6]);

impl BluetoothAddress {
    /// Parses `XX:XX:XX:XX:XX:XX`, upper or lower case. Exactly 17 bytes, no
    /// spaces, no dashes, no other characters.
    pub fn parse(s: &str) -> Result<Self, AddressError> {
        let b = s.as_bytes();
        if b.len() != 17 {
            return Err(AddressError::BadAddress);
        }
        let mut out = [0u8; 6];
        for (i, slot) in out.iter_mut().enumerate() {
            let at = i * 3;
            let hi = hex_digit(*b.get(at).ok_or(AddressError::BadAddress)?)?;
            let lo = hex_digit(*b.get(at + 1).ok_or(AddressError::BadAddress)?)?;
            *slot = (hi << 4) | lo;
            if i < 5 && b.get(at + 2) != Some(&b':') {
                return Err(AddressError::BadAddress);
            }
        }
        Ok(Self(out))
    }

    /// The six bytes, most significant first, as written.
    pub fn octets(&self) -> [u8; 6] {
        self.0
    }

    /// The form BlueZ uses inside object paths: `00_00_5E_00_53_01`.
    pub(crate) fn path_form(&self) -> String {
        let o = self.0;
        format!(
            "{:02X}_{:02X}_{:02X}_{:02X}_{:02X}_{:02X}",
            o[0], o[1], o[2], o[3], o[4], o[5]
        )
    }
}

fn hex_digit(c: u8) -> Result<u8, AddressError> {
    match c {
        b'0'..=b'9' => Ok(c - b'0'),
        b'a'..=b'f' => Ok(c - b'a' + 10),
        b'A'..=b'F' => Ok(c - b'A' + 10),
        _ => Err(AddressError::BadAddress),
    }
}

impl fmt::Display for BluetoothAddress {
    /// Upper-case `XX:XX:XX:XX:XX:XX`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let o = self.0;
        write!(
            f,
            "{:02X}:{:02X}:{:02X}:{:02X}:{:02X}:{:02X}",
            o[0], o[1], o[2], o[3], o[4], o[5]
        )
    }
}

impl fmt::Debug for BluetoothAddress {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("BluetoothAddress(<private>)")
    }
}

/// A Bluetooth adapter name: `hci` and one to three digits (`hci0`).
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct AdapterName(String);

impl AdapterName {
    /// Validates an adapter name.
    pub fn new(s: &str) -> Result<Self, AddressError> {
        match s.strip_prefix("hci") {
            Some(digits)
                if (1..=3).contains(&digits.len())
                    && digits.bytes().all(|c| c.is_ascii_digit()) =>
            {
                Ok(Self(s.to_owned()))
            }
            _ => Err(AddressError::BadAdapter),
        }
    }

    /// The name, for example `hci0`.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// `/org/bluez/<adapter>`.
    pub(crate) fn object_path(&self) -> String {
        format!("/org/bluez/{}", self.0)
    }

    /// `/org/bluez/<adapter>/dev_<ADDR>`.
    pub(crate) fn device_path(&self, address: &BluetoothAddress) -> String {
        format!("{}/dev_{}", self.object_path(), address.path_form())
    }
}

impl fmt::Display for AdapterName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FAKE: &str = "00:00:5E:00:53:01";

    #[test]
    fn parses_and_formats_both_cases() {
        let a = BluetoothAddress::parse(FAKE).unwrap();
        assert_eq!(a.octets(), [0, 0, 0x5e, 0, 0x53, 1]);
        assert_eq!(a.to_string(), FAKE);
        assert_eq!(a.path_form(), "00_00_5E_00_53_01");
        let lower = BluetoothAddress::parse("aa:bb:cc:dd:ee:ff").unwrap();
        assert_eq!(lower.to_string(), "AA:BB:CC:DD:EE:FF");
        assert_eq!(lower, BluetoothAddress::parse("AA:BB:CC:DD:EE:FF").unwrap());
    }

    #[test]
    fn debug_never_shows_the_address() {
        let a = BluetoothAddress::parse(FAKE).unwrap();
        assert!(!format!("{a:?}").contains("5E"));
    }

    #[test]
    fn rejects_path_injection_and_every_other_shape() {
        for bad in [
            "",
            "00:00:5E:00:53",
            "00:00:5E:00:53:01:02",
            "00:00:5E:00:53:0",
            "00-00-5E-00-53-01",
            "00_00_5E_00_53_01",
            "00:00:5E:00:53:0G",
            "00:00:5E:00:53:01 ",
            " 00:00:5E:00:53:01",
            "00:00:5E:00:53:01\n",
            "00:00:5E:00:53:01\0",
            "0:0:5E:00:53:01:::",
            "000:0:5E:00:53:01:",
            "::::::::::::::::::",
            "00:00:5E:00:53:/1",
            "../../../etc/passw",
            "/org/bluez/hci0/dev",
            "00:00:5E:00:53:0é",
            "\u{ff10}0:00:5E:00:53:01",
            "00:00:5E;00:53:01",
            "00:00:5E:00:53:0-",
            "-00:00:5E:00:53:0",
        ] {
            assert_eq!(
                BluetoothAddress::parse(bad),
                Err(AddressError::BadAddress),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn adapter_names_are_strict() {
        for good in ["hci0", "hci1", "hci12", "hci999"] {
            assert_eq!(AdapterName::new(good).unwrap().as_str(), good);
        }
        for bad in [
            "", "hci", "hci1000", "HCI0", "hci0 ", "hci0/", "hci-1", "hci+1", "hci٣", "hc0",
            "/hci0", "hci0\n", "hci0_dev",
        ] {
            assert_eq!(
                AdapterName::new(bad),
                Err(AddressError::BadAdapter),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn object_paths_are_built_from_validated_parts() {
        let adapter = AdapterName::new("hci0").unwrap();
        let a = BluetoothAddress::parse(FAKE).unwrap();
        assert_eq!(adapter.object_path(), "/org/bluez/hci0");
        assert_eq!(
            adapter.device_path(&a),
            "/org/bluez/hci0/dev_00_00_5E_00_53_01"
        );
    }
}
