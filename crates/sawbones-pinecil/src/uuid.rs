//! A 128-bit Bluetooth UUID and the Pinecil V2 UUIDs this crate reads.
//!
//! Every UUID below is from `ble_characteristics.h` in IronOS
//! (<https://github.com/Ralim/IronOS/blob/dev/source/Core/BSP/Pinecilv2/ble_characteristics.h>)
//! and is repeated in `Documentation/Bluetooth.md`
//! (<https://github.com/Ralim/IronOS/blob/dev/Documentation/Bluetooth.md>).

use std::fmt;

/// A 128-bit UUID in canonical (big-endian, as written) byte order.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Uuid128([u8; 16]);

/// Why a string is not a UUID.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum UuidParseError {
    /// Not 36 bytes, or the dashes are not at 8, 13, 18 and 23.
    #[error("UUID is not in 8-4-4-4-12 form")]
    Shape,
    /// A character that is not a hexadecimal digit.
    #[error("UUID contains a character that is not a hexadecimal digit")]
    BadDigit,
}

impl Uuid128 {
    /// Builds a UUID from its 128-bit value, for example
    /// `0x9eae1001_9d0d_48c5_aa55_33e27f9bc533`.
    pub const fn from_u128(value: u128) -> Self {
        Self(value.to_be_bytes())
    }

    /// The 128-bit value.
    pub const fn as_u128(self) -> u128 {
        u128::from_be_bytes(self.0)
    }

    /// The 16 bytes in canonical order.
    pub const fn as_bytes(&self) -> &[u8; 16] {
        &self.0
    }

    /// Parses the `8-4-4-4-12` form, upper or lower case.
    pub fn parse(s: &str) -> Result<Self, UuidParseError> {
        let b = s.as_bytes();
        if b.len() != 36 || [8, 13, 18, 23].iter().any(|&i| b.get(i) != Some(&b'-')) {
            return Err(UuidParseError::Shape);
        }
        let mut value: u128 = 0;
        for (i, &c) in b.iter().enumerate() {
            if [8, 13, 18, 23].contains(&i) {
                continue;
            }
            let digit = match c {
                b'0'..=b'9' => c - b'0',
                b'a'..=b'f' => c - b'a' + 10,
                b'A'..=b'F' => c - b'A' + 10,
                _ => return Err(UuidParseError::BadDigit),
            };
            value = (value << 4) | u128::from(digit);
        }
        Ok(Self::from_u128(value))
    }
}

impl fmt::Display for Uuid128 {
    /// Lower-case `8-4-4-4-12`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let v = self.as_u128();
        write!(
            f,
            "{:08x}-{:04x}-{:04x}-{:04x}-{:012x}",
            (v >> 96) as u32,
            (v >> 80) as u16,
            (v >> 64) as u16,
            (v >> 48) as u16,
            (v & 0xffff_ffff_ffff) as u64
        )
    }
}

impl fmt::Debug for Uuid128 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Uuid128({self})")
    }
}

/// Advertisement filter and bulk service: `9eae1000-...`. The Pinecil puts
/// this UUID in its advertisement, so scan for it rather than the name.
pub const SERVICE_BULK: Uuid128 = Uuid128::from_u128(0x9eae1000_9d0d_48c5_aa55_33e27f9bc533);
/// Live service (one characteristic per reading): `d85ef000-...`.
pub const SERVICE_LIVE: Uuid128 = Uuid128::from_u128(0xd85ef000_168e_4a71_aa55_33e27f9bc533);
/// Settings service: `f6d80000-...`. This crate never reads or writes it.
pub const SERVICE_SETTINGS: Uuid128 = Uuid128::from_u128(0xf6d80000_5a10_4eba_aa55_33e27f9bc533);
/// Bulk live data: all fourteen readings in one read. See [`crate::parse_bulk`].
pub const CHAR_BULK_LIVE_DATA: Uuid128 = Uuid128::from_u128(0x9eae1001_9d0d_48c5_aa55_33e27f9bc533);
/// Build (firmware version) string.
pub const CHAR_BUILD: Uuid128 = Uuid128::from_u128(0x9eae1003_9d0d_48c5_aa55_33e27f9bc533);
/// Device serial number: 8 bytes, little-endian, the MAC address on a
/// Pinecil V2 (IronOS `Bluetooth.md`).
pub const CHAR_DEVICE_SERIAL: Uuid128 = Uuid128::from_u128(0x9eae1004_9d0d_48c5_aa55_33e27f9bc533);
/// Device unique id: 4 bytes, little-endian, burned in at the factory.
pub const CHAR_DEVICE_ID: Uuid128 = Uuid128::from_u128(0x9eae1005_9d0d_48c5_aa55_33e27f9bc533);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_and_format_round_trip() {
        let text = "9eae1001-9d0d-48c5-aa55-33e27f9bc533";
        let u = Uuid128::parse(text).unwrap();
        assert_eq!(u, CHAR_BULK_LIVE_DATA);
        assert_eq!(u.to_string(), text);
        assert_eq!(
            Uuid128::parse("9EAE1001-9D0D-48C5-AA55-33E27F9BC533").unwrap(),
            u
        );
        assert_eq!(format!("{u:?}"), format!("Uuid128({text})"));
    }

    #[test]
    fn leading_zeros_survive_formatting() {
        let u = Uuid128::from_u128(1);
        assert_eq!(u.to_string(), "00000000-0000-0000-0000-000000000001");
        assert_eq!(Uuid128::parse(&u.to_string()).unwrap(), u);
        assert_eq!(u.as_bytes()[15], 1);
    }

    #[test]
    fn rejects_bad_shapes_and_digits() {
        for bad in [
            "",
            "9eae1001-9d0d-48c5-aa55-33e27f9bc53",
            "9eae1001-9d0d-48c5-aa55-33e27f9bc5333",
            "9eae10019d0d-48c5-aa55-33e27f9bc533-",
            "9eae1001_9d0d_48c5_aa55_33e27f9bc533",
            "{9eae1001-9d0d-48c5-aa55-33e27f9bc53}",
        ] {
            assert_eq!(Uuid128::parse(bad), Err(UuidParseError::Shape), "{bad:?}");
        }
        assert_eq!(
            Uuid128::parse("9eae100g-9d0d-48c5-aa55-33e27f9bc533"),
            Err(UuidParseError::BadDigit)
        );
        assert_eq!(
            Uuid128::parse("9eae1001-9d0d-48c5-aa55-33e27f9bc53é"),
            Err(UuidParseError::Shape)
        );
    }

    #[test]
    fn the_pinecil_uuids_match_the_ironos_text() {
        let table = [
            (SERVICE_BULK, "9eae1000-9d0d-48c5-aa55-33e27f9bc533"),
            (SERVICE_LIVE, "d85ef000-168e-4a71-aa55-33e27f9bc533"),
            (SERVICE_SETTINGS, "f6d80000-5a10-4eba-aa55-33e27f9bc533"),
            (CHAR_BULK_LIVE_DATA, "9eae1001-9d0d-48c5-aa55-33e27f9bc533"),
            (CHAR_BUILD, "9eae1003-9d0d-48c5-aa55-33e27f9bc533"),
            (CHAR_DEVICE_SERIAL, "9eae1004-9d0d-48c5-aa55-33e27f9bc533"),
            (CHAR_DEVICE_ID, "9eae1005-9d0d-48c5-aa55-33e27f9bc533"),
        ];
        for (uuid, text) in table {
            assert_eq!(uuid.to_string(), text);
        }
    }
}
