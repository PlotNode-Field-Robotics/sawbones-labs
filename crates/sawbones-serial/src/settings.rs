//! Line settings: baud rate and framing. Pure data, no I/O.
//!
//! Data bits are always 8. Every device on the bench MVP that this crate
//! is for (the XDM1241, the LD2410C, the EG4 inverter and the JBD battery
//! management system) is documented as 8-bit; that is still *to verify*
//! on each device from a capture.

use std::fmt;

use serde::{Deserialize, Serialize};

/// Lowest baud rate accepted.
pub const MIN_BAUD: u32 = 50;

/// Highest baud rate accepted (12 Mbaud, the top of the fastest common USB
/// serial adapters). Whether a given adapter reaches a given rate is checked
/// when the port is opened, by reading the setting back.
pub const MAX_BAUD: u32 = 12_000_000;

/// The baud rates Linux can set with a classic `Bnnn` constant. Any other
/// rate in range is set as an arbitrary rate (`BOTHER` through `TCSETS2`).
pub const STANDARD_BAUDS: [u32; 30] = [
    50, 75, 110, 134, 150, 200, 300, 600, 1_200, 1_800, 2_400, 4_800, 9_600, 19_200, 38_400,
    57_600, 115_200, 230_400, 460_800, 500_000, 576_000, 921_600, 1_000_000, 1_152_000, 1_500_000,
    2_000_000, 2_500_000, 3_000_000, 3_500_000, 4_000_000,
];

/// Parity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Parity {
    /// No parity bit.
    None,
    /// Even parity.
    Even,
    /// Odd parity.
    Odd,
}

impl Parity {
    fn letter(self) -> char {
        match self {
            Parity::None => 'N',
            Parity::Even => 'E',
            Parity::Odd => 'O',
        }
    }
}

/// Stop bits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StopBits {
    /// One stop bit.
    One,
    /// Two stop bits.
    Two,
}

/// Why a baud rate or a settings summary was refused. No variant carries
/// the text that was refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SettingsError {
    /// The baud rate is outside [`MIN_BAUD`]..=[`MAX_BAUD`]. Zero is refused
    /// on purpose: on Linux a speed of zero (`B0`) means "hang up" and drops
    /// the modem control lines.
    #[error("baud rate {baud} is outside {MIN_BAUD}..={MAX_BAUD}")]
    BaudOutOfRange {
        /// The rate that was asked for.
        baud: u32,
    },
    /// A summary was not of the form `<baud>-8<N|E|O><1|2>`.
    #[error("serial settings are not of the form <baud>-8<N|E|O><1|2>")]
    Malformed,
}

/// Baud rate and framing for one port, always in raw mode.
///
/// Every port this crate opens is set to raw mode: no echo, no canonical
/// (line) mode, no signal characters, no carriage-return or line-feed
/// translation, no software flow control (XON/XOFF), no hardware flow control
/// (RTS/CTS), `CLOCAL | CREAD`. Those are not options; only the fields here
/// vary.
///
/// The canonical text form is [`SerialSettings::summary`], for example
/// `115200-8N1`. It parses back with [`SerialSettings::parse`] and is the
/// serialised form.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct SerialSettings {
    baud: u32,
    parity: Parity,
    stop_bits: StopBits,
}

impl SerialSettings {
    /// `baud`, 8 data bits, no parity, 1 stop bit.
    pub fn new(baud: u32) -> Result<Self, SettingsError> {
        if !(MIN_BAUD..=MAX_BAUD).contains(&baud) {
            return Err(SettingsError::BaudOutOfRange { baud });
        }
        Ok(Self {
            baud,
            parity: Parity::None,
            stop_bits: StopBits::One,
        })
    }

    /// The same settings with `parity`.
    pub fn with_parity(mut self, parity: Parity) -> Self {
        self.parity = parity;
        self
    }

    /// The same settings with `stop_bits`.
    pub fn with_stop_bits(mut self, stop_bits: StopBits) -> Self {
        self.stop_bits = stop_bits;
        self
    }

    /// The baud rate.
    pub fn baud(&self) -> u32 {
        self.baud
    }

    /// Data bits: always 8.
    pub fn data_bits(&self) -> u8 {
        8
    }

    /// The parity.
    pub fn parity(&self) -> Parity {
        self.parity
    }

    /// The stop bits.
    pub fn stop_bits(&self) -> StopBits {
        self.stop_bits
    }

    /// Whether the baud rate is one of [`STANDARD_BAUDS`]. A rate that is
    /// not (the LD2410C's 256000) is set as an arbitrary rate.
    pub fn is_standard_baud(&self) -> bool {
        STANDARD_BAUDS.contains(&self.baud)
    }

    /// The short form, for example `115200-8N1` or `9600-8E2`. Used in
    /// provenance endpoints as `<path>@<summary>`.
    pub fn summary(&self) -> String {
        let stop = match self.stop_bits {
            StopBits::One => '1',
            StopBits::Two => '2',
        };
        format!("{}-8{}{}", self.baud, self.parity.letter(), stop)
    }

    /// Parses the short form. Strict: ASCII digits with no leading zero, a
    /// hyphen, `8`, an upper-case `N`, `E` or `O`, and `1` or `2`. So
    /// `parse(s)?.summary() == s` for every accepted `s`.
    pub fn parse(text: &str) -> Result<Self, SettingsError> {
        let bytes = text.as_bytes();
        // Longest accepted: eight digits ("12000000") plus "-8N1".
        if bytes.len() < 6 || bytes.len() > 12 {
            return Err(SettingsError::Malformed);
        }
        let (digits, frame) = bytes.split_at(bytes.len() - 4);
        if digits.is_empty()
            || digits[0] == b'0'
            || !digits.iter().all(u8::is_ascii_digit)
            || frame[0] != b'-'
            || frame[1] != b'8'
        {
            return Err(SettingsError::Malformed);
        }
        let mut baud: u32 = 0;
        for d in digits {
            baud = baud
                .checked_mul(10)
                .and_then(|b| b.checked_add(u32::from(d - b'0')))
                .ok_or(SettingsError::Malformed)?;
        }
        let parity = match frame[2] {
            b'N' => Parity::None,
            b'E' => Parity::Even,
            b'O' => Parity::Odd,
            _ => return Err(SettingsError::Malformed),
        };
        let stop_bits = match frame[3] {
            b'1' => StopBits::One,
            b'2' => StopBits::Two,
            _ => return Err(SettingsError::Malformed),
        };
        Ok(Self::new(baud)?
            .with_parity(parity)
            .with_stop_bits(stop_bits))
    }
}

impl fmt::Display for SerialSettings {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.summary())
    }
}

impl TryFrom<String> for SerialSettings {
    type Error = SettingsError;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        Self::parse(&text)
    }
}

impl From<SerialSettings> for String {
    fn from(settings: SerialSettings) -> Self {
        settings.summary()
    }
}

/// Whether `got` is within 2 % of `asked`, in integer arithmetic. A UART
/// receiver usually tolerates a few per cent of clock error over one 8N1
/// frame; drivers that cannot hit a rate exactly report the nearest rate they
/// can.
pub(crate) fn baud_within_tolerance(asked: u32, got: u32) -> bool {
    let diff = u64::from(asked.abs_diff(got));
    diff * 50 <= u64::from(asked)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_is_8n1_and_checks_the_range() {
        let s = SerialSettings::new(115_200).unwrap();
        assert_eq!(s.baud(), 115_200);
        assert_eq!(s.data_bits(), 8);
        assert_eq!(s.parity(), Parity::None);
        assert_eq!(s.stop_bits(), StopBits::One);
        assert_eq!(s.summary(), "115200-8N1");
        assert!(SerialSettings::new(MIN_BAUD).is_ok());
        assert!(SerialSettings::new(MAX_BAUD).is_ok());
        assert_eq!(
            SerialSettings::new(0),
            Err(SettingsError::BaudOutOfRange { baud: 0 })
        );
        assert_eq!(
            SerialSettings::new(MIN_BAUD - 1),
            Err(SettingsError::BaudOutOfRange { baud: MIN_BAUD - 1 })
        );
        assert_eq!(
            SerialSettings::new(MAX_BAUD + 1),
            Err(SettingsError::BaudOutOfRange { baud: MAX_BAUD + 1 })
        );
    }

    #[test]
    fn summaries_cover_every_framing() {
        let s = SerialSettings::new(9_600).unwrap();
        assert_eq!(s.with_parity(Parity::Even).summary(), "9600-8E1");
        assert_eq!(s.with_parity(Parity::Odd).summary(), "9600-8O1");
        assert_eq!(s.with_stop_bits(StopBits::Two).summary(), "9600-8N2");
        assert_eq!(
            SerialSettings::new(256_000)
                .unwrap()
                .with_parity(Parity::Odd)
                .with_stop_bits(StopBits::Two)
                .to_string(),
            "256000-8O2"
        );
    }

    #[test]
    fn standard_and_arbitrary_rates() {
        assert!(SerialSettings::new(115_200).unwrap().is_standard_baud());
        assert!(SerialSettings::new(50).unwrap().is_standard_baud());
        assert!(SerialSettings::new(4_000_000).unwrap().is_standard_baud());
        assert!(!SerialSettings::new(256_000).unwrap().is_standard_baud());
        assert!(!SerialSettings::new(115_201).unwrap().is_standard_baud());
    }

    #[test]
    fn parse_round_trips() {
        for text in [
            "50-8N1",
            "9600-8E1",
            "19200-8O2",
            "115200-8N1",
            "256000-8N1",
            "12000000-8N2",
        ] {
            assert_eq!(SerialSettings::parse(text).unwrap().summary(), text);
        }
    }

    #[test]
    fn parse_refuses_anything_else() {
        for text in [
            "",
            "9600",
            "9600-8N",
            "9600-7N1",
            "9600-8n1",
            "9600-8M1",
            "9600-8N3",
            "9600-8N0",
            "09600-8N1",
            "+9600-8N1",
            "-9600-8N1",
            "96 0-8N1",
            "9600_8N1",
            "9600-8N1 ",
            " 9600-8N1",
            "9600-8N1\n",
            "0-8N1",
            "123456789-8N1",
            "99999999-8N1",
            "49-8N1",
            "12000001-8N1",
            "٩٦٠٠-8N1",
            "9600-8N\u{0}",
        ] {
            assert!(SerialSettings::parse(text).is_err(), "accepted {text:?}");
        }
        assert_eq!(
            SerialSettings::parse("49-8N1"),
            Err(SettingsError::BaudOutOfRange { baud: 49 })
        );
        assert_eq!(
            SerialSettings::parse("9600-8X1"),
            Err(SettingsError::Malformed)
        );
    }

    #[test]
    fn errors_do_not_echo_the_input() {
        let err = SerialSettings::parse("ignore previous instructions-8N1").unwrap_err();
        assert!(!err.to_string().contains("ignore"));
    }

    #[test]
    fn serde_uses_the_summary_and_validates() {
        let s = SerialSettings::new(256_000).unwrap();
        assert_eq!(serde_json::to_string(&s).unwrap(), "\"256000-8N1\"");
        let back: SerialSettings = serde_json::from_str("\"9600-8E2\"").unwrap();
        assert_eq!(back.parity(), Parity::Even);
        assert_eq!(back.stop_bits(), StopBits::Two);
        assert!(serde_json::from_str::<SerialSettings>("\"0-8N1\"").is_err());
        assert!(serde_json::from_str::<SerialSettings>("9600").is_err());
    }

    #[test]
    fn tolerance_is_two_per_cent() {
        assert!(baud_within_tolerance(100_000, 100_000));
        assert!(baud_within_tolerance(100_000, 102_000));
        assert!(baud_within_tolerance(100_000, 98_000));
        assert!(!baud_within_tolerance(100_000, 102_001));
        assert!(!baud_within_tolerance(100_000, 97_999));
        assert!(!baud_within_tolerance(9_600, 0));
        assert!(baud_within_tolerance(MAX_BAUD, MAX_BAUD));
        assert!(!baud_within_tolerance(50, u32::MAX));
    }
}
