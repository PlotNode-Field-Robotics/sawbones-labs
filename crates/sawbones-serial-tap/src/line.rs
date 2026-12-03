//! Line settings as text, and the character times that follow from them.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

/// Lowest baud rate accepted in a line-settings text.
pub const MIN_BAUD: u32 = 50;
/// Highest baud rate accepted in a line-settings text.
pub const MAX_BAUD: u32 = 12_000_000;

/// Fixed inter-frame gap the Modbus serial-line specification sets for baud
/// rates above 19200, in nanoseconds (1.750 ms). Modbus over Serial Line
/// V1.02, section 2.5.1.1:
/// <https://www.modbus.org/docs/Modbus_over_serial_line_V1_02.pdf>
pub const MODBUS_FIXED_T35_NANOS: u64 = 1_750_000;

/// Parity of a serial line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Parity {
    /// No parity bit. Written `N`.
    None,
    /// Even parity. Written `E`.
    Even,
    /// Odd parity. Written `O`.
    Odd,
}

impl Parity {
    const fn letter(self) -> char {
        match self {
            Parity::None => 'N',
            Parity::Even => 'E',
            Parity::Odd => 'O',
        }
    }
}

/// Why a line-settings text was refused. The text itself is never echoed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum LineSettingsError {
    /// Not of the form `<baud>-<data bits><parity><stop bits>`.
    #[error("line settings are not of the form 9600-8N1")]
    Shape,
    /// The baud rate is outside [`MIN_BAUD`]..=[`MAX_BAUD`] or has a leading
    /// zero.
    #[error("baud rate out of range")]
    Baud,
    /// Data bits other than 5 to 8.
    #[error("data bits must be 5 to 8")]
    DataBits,
    /// Parity other than `N`, `E` or `O`.
    #[error("parity must be N, E or O")]
    Parity,
    /// Stop bits other than 1 or 2.
    #[error("stop bits must be 1 or 2")]
    StopBits,
}

/// Serial line settings, written as text such as `9600-8N1`.
///
/// This is the same summary form the bench's port opener writes into
/// provenance endpoints (`<path>@9600-8N1`). Only the canonical spelling is
/// accepted: no leading zeros, upper-case parity letter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct LineSettings {
    baud: u32,
    data_bits: u8,
    parity: Parity,
    stop_bits: u8,
}

impl LineSettings {
    /// Builds and checks line settings.
    pub fn new(
        baud: u32,
        data_bits: u8,
        parity: Parity,
        stop_bits: u8,
    ) -> Result<Self, LineSettingsError> {
        if !(MIN_BAUD..=MAX_BAUD).contains(&baud) {
            return Err(LineSettingsError::Baud);
        }
        if !(5..=8).contains(&data_bits) {
            return Err(LineSettingsError::DataBits);
        }
        if !(1..=2).contains(&stop_bits) {
            return Err(LineSettingsError::StopBits);
        }
        Ok(Self {
            baud,
            data_bits,
            parity,
            stop_bits,
        })
    }

    /// `9600-8N1`: the settings the repo research expects on the EG4 RS232
    /// port and the JBD RS485 port. Both are unverified on the real units.
    pub const fn common_9600_8n1() -> Self {
        Self {
            baud: 9600,
            data_bits: 8,
            parity: Parity::None,
            stop_bits: 1,
        }
    }

    /// Baud rate.
    pub const fn baud(&self) -> u32 {
        self.baud
    }

    /// Data bits, 5 to 8.
    pub const fn data_bits(&self) -> u8 {
        self.data_bits
    }

    /// Parity.
    pub const fn parity(&self) -> Parity {
        self.parity
    }

    /// Stop bits, 1 or 2.
    pub const fn stop_bits(&self) -> u8 {
        self.stop_bits
    }

    /// Bits on the wire per character: start bit, data bits, parity bit if
    /// any, stop bits.
    pub const fn bits_per_char(&self) -> u32 {
        let parity = match self.parity {
            Parity::None => 0,
            Parity::Even | Parity::Odd => 1,
        };
        1 + self.data_bits as u32 + parity + self.stop_bits as u32
    }

    /// Time one character takes on the wire, in nanoseconds, rounded up.
    pub const fn char_nanos(&self) -> u64 {
        div_ceil(
            self.bits_per_char() as u64 * 1_000_000_000,
            self.baud as u64,
        )
    }

    /// The Modbus RTU inter-frame gap (t3.5) for these settings, in
    /// nanoseconds: 3.5 character times, rounded up, or
    /// [`MODBUS_FIXED_T35_NANOS`] above 19200 baud as the specification sets.
    ///
    /// The character time uses the bits these settings actually put on the
    /// wire. The specification assumes 11-bit characters (it asks for two
    /// stop bits when there is no parity); a line run at 8N1 has 10.
    pub const fn modbus_t35_nanos(&self) -> u64 {
        if self.baud > 19_200 {
            return MODBUS_FIXED_T35_NANOS;
        }
        // 3.5 characters = 7 half-characters, all in integers.
        div_ceil(
            self.bits_per_char() as u64 * 7 * 1_000_000_000,
            2 * self.baud as u64,
        )
    }
}

const fn div_ceil(n: u64, d: u64) -> u64 {
    n.div_ceil(d)
}

impl fmt::Display for LineSettings {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}-{}{}{}",
            self.baud,
            self.data_bits,
            self.parity.letter(),
            self.stop_bits
        )
    }
}

impl FromStr for LineSettings {
    type Err = LineSettingsError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let (baud, frame) = s.split_once('-').ok_or(LineSettingsError::Shape)?;
        if baud.is_empty() || !baud.bytes().all(|b| b.is_ascii_digit()) {
            return Err(LineSettingsError::Shape);
        }
        if baud.starts_with('0') || baud.len() > 8 {
            return Err(LineSettingsError::Baud);
        }
        let baud: u32 = baud.parse().map_err(|_| LineSettingsError::Baud)?;
        let &[data, par, stop] = frame.as_bytes() else {
            return Err(LineSettingsError::Shape);
        };
        let data_bits = match data {
            b'5'..=b'8' => data - b'0',
            b'0'..=b'9' => return Err(LineSettingsError::DataBits),
            _ => return Err(LineSettingsError::Shape),
        };
        let parity = match par {
            b'N' => Parity::None,
            b'E' => Parity::Even,
            b'O' => Parity::Odd,
            _ => return Err(LineSettingsError::Parity),
        };
        let stop_bits = match stop {
            b'1' | b'2' => stop - b'0',
            b'0'..=b'9' => return Err(LineSettingsError::StopBits),
            _ => return Err(LineSettingsError::Shape),
        };
        Self::new(baud, data_bits, parity, stop_bits)
    }
}

impl TryFrom<String> for LineSettings {
    type Error = LineSettingsError;

    fn try_from(s: String) -> Result<Self, Self::Error> {
        s.parse()
    }
}

impl From<LineSettings> for String {
    fn from(l: LineSettings) -> Self {
        l.to_string()
    }
}

#[cfg(test)]
#[allow(clippy::indexing_slicing)]
mod tests {
    use super::*;

    #[test]
    fn canonical_texts_round_trip() {
        for text in ["9600-8N1", "19200-8E1", "2400-7O2", "256000-8N1", "50-5N1"] {
            let l: LineSettings = text.parse().unwrap();
            assert_eq!(l.to_string(), text);
        }
        let l: LineSettings = "19200-7E2".parse().unwrap();
        assert_eq!(
            (l.baud(), l.data_bits(), l.parity(), l.stop_bits()),
            (19200, 7, Parity::Even, 2)
        );
        assert_eq!(LineSettings::common_9600_8n1().to_string(), "9600-8N1");
    }

    #[test]
    fn every_malformed_text_is_refused_with_its_reason() {
        use LineSettingsError as E;
        let cases = [
            ("", E::Shape),
            ("9600", E::Shape),
            ("9600-", E::Shape),
            ("-8N1", E::Shape),
            ("96x0-8N1", E::Shape),
            ("+9600-8N1", E::Shape),
            ("09600-8N1", E::Baud),
            ("49-8N1", E::Baud),
            ("12000001-8N1", E::Baud),
            ("999999999-8N1", E::Baud),
            ("9600-9N1", E::DataBits),
            ("9600-4N1", E::DataBits),
            ("9600-8n1", E::Parity),
            ("9600-8M1", E::Parity),
            ("9600-8N0", E::StopBits),
            ("9600-8N3", E::StopBits),
            ("9600-8N1 ", E::Shape),
            ("9600-8N1\n", E::Shape),
            ("9600-xN1", E::Shape),
            ("9600-8Nx", E::Shape),
            ("9600-8N12", E::Shape),
        ];
        for (text, want) in cases {
            assert_eq!(text.parse::<LineSettings>(), Err(want), "{text:?}");
        }
        assert_eq!(
            LineSettings::new(9600, 8, Parity::None, 3),
            Err(E::StopBits)
        );
        assert_eq!(
            LineSettings::new(12_000_000, 8, Parity::None, 1)
                .unwrap()
                .baud(),
            12_000_000
        );
    }

    #[test]
    fn character_and_gap_times_are_exact_integers() {
        let l = LineSettings::common_9600_8n1();
        assert_eq!(l.bits_per_char(), 10);
        // 10 bits at 9600 baud = 1_041_666.67 ns, rounded up.
        assert_eq!(l.char_nanos(), 1_041_667);
        // 35 bits at 9600 baud = 3_645_833.33 ns, rounded up.
        assert_eq!(l.modbus_t35_nanos(), 3_645_834);
        let l: LineSettings = "19200-8E1".parse().unwrap();
        assert_eq!(l.bits_per_char(), 11);
        // 38.5 bits at 19200 baud = 2_005_208.33 ns.
        assert_eq!(l.modbus_t35_nanos(), 2_005_209);
        let l: LineSettings = "19201-8N1".parse().unwrap();
        assert_eq!(l.modbus_t35_nanos(), MODBUS_FIXED_T35_NANOS);
        let l: LineSettings = "2400-8N2".parse().unwrap();
        assert_eq!(l.bits_per_char(), 11);
        assert_eq!(l.char_nanos(), 4_583_334);
    }

    #[test]
    fn serialises_as_its_text() {
        let l: LineSettings = "9600-8N1".parse().unwrap();
        assert_eq!(serde_json::to_string(&l).unwrap(), "\"9600-8N1\"");
        assert!(serde_json::from_str::<LineSettings>("\"9600-8n1\"").is_err());
    }
}
