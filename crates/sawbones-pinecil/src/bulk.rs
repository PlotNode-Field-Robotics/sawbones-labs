//! The bulk live-data payload.
//!
//! Source: `ble_char_read_bulk_value_callback`, case 1, in IronOS
//! `source/Core/BSP/Pinecilv2/ble_handlers.cpp`
//! (<https://github.com/Ralim/IronOS/blob/dev/source/Core/BSP/Pinecilv2/ble_handlers.cpp>).
//! The same fourteen fields in the same order are in the `v2.21`, `v2.22`
//! and `v2.23` tags of that file. The handler builds a `uint32_t[14]` and
//! copies it out little-endian, so the payload is 56 bytes. `Bluetooth.md`
//! says "Unless otherwise noted, all data is sent and received as
//! Little-Endian" and that the bulk read is "one large single-read binary
//! blob".
//!
//! | Word | Bytes | Field | Source comment | Scaling |
//! |---|---|---|---|---|
//! | 0 | 0..4 | live tip temperature | "Current temp" | whole degrees C |
//! | 1 | 4..8 | setpoint | "Setpoint" | whole degrees C |
//! | 2 | 8..12 | DC input voltage | "Input voltage" (`getInputVoltageX10`) | x10 volts |
//! | 3 | 12..16 | handle temperature | "Handle X10 Temp in C" | x10 degrees C |
//! | 4 | 16..20 | power level | "Power as PWM level" (`X10WattsToPWM`, returns `uint8_t`) | 0 to 255 |
//! | 5 | 20..24 | power source | `getPowerSrc()` | enum, see [`PowerSource`] |
//! | 6 | 24..28 | tip resistance | "Tip resistance" (`getTipResistanceX10`) | x10 ohms |
//! | 7 | 28..32 | uptime | "uptime in deciseconds" | tenths of a second |
//! | 8 | 32..36 | last movement | "last movement time (deciseconds)" | tenths of a second |
//! | 9 | 36..40 | maximum tip temperature | "max temp" | whole degrees C |
//! | 10 | 40..44 | raw tip | "Raw tip in uV" | microvolts |
//! | 11 | 44..48 | hall sensor | `abs(getRawHallEffect())` | raw count |
//! | 12 | 48..52 | operating mode | `currentOperatingMode` | enum, see [`OperatingMode`] |
//! | 13 | 52..56 | estimated power | "Estimated Wattage *10" (`x10WattHistory.average()`) | x10 watts |
//!
//! Things to verify on the real iron (none of this has been run against
//! one):
//!
//! - The scalings come from source comments and from code that is not in
//!   the handler file (`getHandleTemperature`, `getTipResistanceX10`). The
//!   iron's own debug menu is the check: handle temperature should be near
//!   room temperature as `25x`, and a TIPU5-class tip should read a
//!   resistance of a few ohms as `x` times ten.
//! - "Power level" is the PWM duty the PID last chose, and "estimated
//!   power" is a smoothed average (`wattHistoryFilter` is 24 in
//!   `power.hpp`), so both lag a real change in heater power by a second or
//!   more. Whether 255 is a full duty cycle is to verify.
//! - The shipped firmware's operating-mode numbers match the `dev` branch
//!   enum used below for the tags `v2.21` and later. In `v2.21` the handler
//!   reads `currentMode` of another enum type. Unknown values decode to
//!   `Unknown(n)`, so a mismatch shows up as data, not as an error.
//! - A read with a default 23-byte ATT MTU returns only 22 bytes. The
//!   handler honours the read offset and length (`lenToCopy`), so the
//!   backend must perform a long read (read blob) to get all 56 bytes. A
//!   short read is [`DecodeError::TooShort`].
//!
//! Length rule: exactly 56 bytes. The IronOS documentation and handler do
//! not say that newer firmware appends fields, so a longer payload is
//! [`DecodeError::TooLong`] and a human decides whether the layout grew.

/// Bytes in the bulk live-data payload: fourteen little-endian `u32` words.
pub const BULK_LEN: usize = 56;

const WORDS: usize = BULK_LEN / 4;

/// Why a bulk payload could not be decoded. Carries only lengths: nothing
/// the device sent ends up in the message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum DecodeError {
    /// The payload was empty.
    #[error("bulk payload is empty")]
    Empty,
    /// The payload was shorter than [`BULK_LEN`] (a read clipped at the MTU
    /// looks like this).
    #[error("bulk payload is {actual} bytes, expected {expected}")]
    TooShort {
        /// Bytes expected.
        expected: usize,
        /// Bytes received.
        actual: usize,
    },
    /// The payload was longer than [`BULK_LEN`].
    #[error("bulk payload is {actual} bytes, expected {expected}")]
    TooLong {
        /// Bytes expected.
        expected: usize,
        /// Bytes received.
        actual: usize,
    },
}

/// Where the iron gets its power. From `getPowerSrc()` in `ble_handlers.cpp`:
/// 0 when `getIsPoweredByDCIN()`; otherwise 2 or 3 when USB PD negotiation
/// is complete (2 only on a build with the VBUS test modification), and 1 in
/// every other case.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PowerSource {
    /// 0: the DC barrel (or no USB negotiation).
    Dc,
    /// 1: not DC and not a completed PD negotiation (QC, or no negotiation).
    QcOrOther,
    /// 2: USB PD, VBUS-connected variant (`VBUS_MOD_TEST` builds only).
    PdVbusConnected,
    /// 3: USB PD negotiation complete.
    Pd,
    /// Any other value.
    Unknown(u32),
}

impl PowerSource {
    /// Decodes the raw word.
    pub const fn from_raw(raw: u32) -> Self {
        match raw {
            0 => Self::Dc,
            1 => Self::QcOrOther,
            2 => Self::PdVbusConnected,
            3 => Self::Pd,
            n => Self::Unknown(n),
        }
    }

    /// The raw word.
    pub const fn raw(self) -> u32 {
        match self {
            Self::Dc => 0,
            Self::QcOrOther => 1,
            Self::PdVbusConnected => 2,
            Self::Pd => 3,
            Self::Unknown(n) => n,
        }
    }
}

/// What the iron is doing. Values from `enum class OperatingMode` in
/// `source/Core/Threads/UI/logic/OperatingModes.h`
/// (<https://github.com/Ralim/IronOS/blob/dev/source/Core/Threads/UI/logic/OperatingModes.h>).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OperatingMode {
    /// 0: home screen, idle.
    HomeScreen,
    /// 1: soldering (heating to the setpoint).
    Soldering,
    /// 3: sleeping at the lower sleep temperature.
    Sleeping,
    /// 4: settings menu.
    SettingsMenu,
    /// 5: debug readout.
    DebugMenuReadout,
    /// 6: following a soldering profile.
    SolderingProfile,
    /// 7: adjusting the setpoint.
    TemperatureAdjust,
    /// 8: USB PD debug screen.
    UsbPdDebug,
    /// 9: thermal runaway warning.
    ThermalRunaway,
    /// 10: startup logo.
    StartupLogo,
    /// 11: cold junction calibration.
    CjcCalibration,
    /// 12: startup checks and warnings.
    StartupWarnings,
    /// 13: start-up finished, about to show the home screen.
    InitialisationDone,
    /// 14: hibernating, heater fully off until woken.
    Hibernating,
    /// Any other value.
    Unknown(u32),
}

impl OperatingMode {
    /// Decodes the raw word.
    pub const fn from_raw(raw: u32) -> Self {
        match raw {
            0 => Self::HomeScreen,
            1 => Self::Soldering,
            3 => Self::Sleeping,
            4 => Self::SettingsMenu,
            5 => Self::DebugMenuReadout,
            6 => Self::SolderingProfile,
            7 => Self::TemperatureAdjust,
            8 => Self::UsbPdDebug,
            9 => Self::ThermalRunaway,
            10 => Self::StartupLogo,
            11 => Self::CjcCalibration,
            12 => Self::StartupWarnings,
            13 => Self::InitialisationDone,
            14 => Self::Hibernating,
            n => Self::Unknown(n),
        }
    }

    /// The raw word.
    pub const fn raw(self) -> u32 {
        match self {
            Self::HomeScreen => 0,
            Self::Soldering => 1,
            Self::Sleeping => 3,
            Self::SettingsMenu => 4,
            Self::DebugMenuReadout => 5,
            Self::SolderingProfile => 6,
            Self::TemperatureAdjust => 7,
            Self::UsbPdDebug => 8,
            Self::ThermalRunaway => 9,
            Self::StartupLogo => 10,
            Self::CjcCalibration => 11,
            Self::StartupWarnings => 12,
            Self::InitialisationDone => 13,
            Self::Hibernating => 14,
            Self::Unknown(n) => n,
        }
    }
}

/// The fourteen raw words of a bulk payload, unscaled. The accessors give
/// the scaled value as exact decimal text, made with integer arithmetic.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct BulkData {
    /// Word 0: live tip temperature, whole degrees C.
    pub tip_temp_c: u32,
    /// Word 1: setpoint, whole degrees C.
    pub setpoint_c: u32,
    /// Word 2: DC input voltage, tenths of a volt.
    pub input_volt_x10: u32,
    /// Word 3: handle temperature, tenths of a degree C.
    pub handle_temp_x10: u32,
    /// Word 4: power level, PWM duty 0 to 255.
    pub power_level: u32,
    /// Word 5: power source, raw.
    pub power_source_raw: u32,
    /// Word 6: tip resistance, tenths of an ohm.
    pub tip_resistance_x10: u32,
    /// Word 7: uptime, tenths of a second.
    pub uptime_ds: u32,
    /// Word 8: time of last movement, tenths of a second of uptime.
    pub last_movement_ds: u32,
    /// Word 9: maximum settable tip temperature, whole degrees C.
    pub max_tip_temp_c: u32,
    /// Word 10: raw tip thermocouple reading, microvolts.
    pub raw_tip_uv: u32,
    /// Word 11: hall sensor, absolute raw count.
    pub hall_sensor: u32,
    /// Word 12: operating mode, raw.
    pub operating_mode_raw: u32,
    /// Word 13: estimated power, tenths of a watt.
    pub est_watts_x10: u32,
}

/// Parses a bulk live-data payload. Pure and panic-free; the length must be
/// exactly [`BULK_LEN`].
pub fn parse_bulk(bytes: &[u8]) -> Result<BulkData, DecodeError> {
    if bytes.is_empty() {
        return Err(DecodeError::Empty);
    }
    if bytes.len() < BULK_LEN {
        return Err(DecodeError::TooShort {
            expected: BULK_LEN,
            actual: bytes.len(),
        });
    }
    if bytes.len() > BULK_LEN {
        return Err(DecodeError::TooLong {
            expected: BULK_LEN,
            actual: bytes.len(),
        });
    }
    let mut w = [0u32; WORDS];
    for (slot, chunk) in w.iter_mut().zip(bytes.chunks_exact(4)) {
        if let [a, b, c, d] = *chunk {
            *slot = u32::from_le_bytes([a, b, c, d]);
        }
    }
    let [tip_temp_c, setpoint_c, input_volt_x10, handle_temp_x10, power_level, power_source_raw, tip_resistance_x10, uptime_ds, last_movement_ds, max_tip_temp_c, raw_tip_uv, hall_sensor, operating_mode_raw, est_watts_x10] =
        w;
    Ok(BulkData {
        tip_temp_c,
        setpoint_c,
        input_volt_x10,
        handle_temp_x10,
        power_level,
        power_source_raw,
        tip_resistance_x10,
        uptime_ds,
        last_movement_ds,
        max_tip_temp_c,
        raw_tip_uv,
        hall_sensor,
        operating_mode_raw,
        est_watts_x10,
    })
}

/// Exact decimal text of `value / 10`, always with one decimal place:
/// `201` is `20.1`, `5` is `0.5`, `0` is `0.0`.
pub fn x10_text(value: u32) -> String {
    format!("{}.{}", value / 10, value % 10)
}

impl BulkData {
    /// The payload these words encode. The inverse of [`parse_bulk`].
    pub fn to_bytes(&self) -> [u8; BULK_LEN] {
        let words = [
            self.tip_temp_c,
            self.setpoint_c,
            self.input_volt_x10,
            self.handle_temp_x10,
            self.power_level,
            self.power_source_raw,
            self.tip_resistance_x10,
            self.uptime_ds,
            self.last_movement_ds,
            self.max_tip_temp_c,
            self.raw_tip_uv,
            self.hall_sensor,
            self.operating_mode_raw,
            self.est_watts_x10,
        ];
        let mut out = [0u8; BULK_LEN];
        for (chunk, word) in out.chunks_exact_mut(4).zip(words) {
            chunk.copy_from_slice(&word.to_le_bytes());
        }
        out
    }

    /// Tip temperature in degrees C, whole numbers: `"320"`.
    pub fn tip_temp_c_text(&self) -> String {
        self.tip_temp_c.to_string()
    }

    /// Setpoint in degrees C, whole numbers.
    pub fn setpoint_c_text(&self) -> String {
        self.setpoint_c.to_string()
    }

    /// Input voltage in volts, one decimal place: `201` gives `"20.1"`.
    pub fn input_volts_text(&self) -> String {
        x10_text(self.input_volt_x10)
    }

    /// Handle temperature in degrees C, one decimal place.
    pub fn handle_temp_c_text(&self) -> String {
        x10_text(self.handle_temp_x10)
    }

    /// Tip resistance in ohms, one decimal place.
    pub fn tip_resistance_ohms_text(&self) -> String {
        x10_text(self.tip_resistance_x10)
    }

    /// Estimated power in watts, one decimal place.
    pub fn est_watts_text(&self) -> String {
        x10_text(self.est_watts_x10)
    }

    /// Uptime in seconds, one decimal place.
    pub fn uptime_s_text(&self) -> String {
        x10_text(self.uptime_ds)
    }

    /// Time of last movement in seconds of uptime, one decimal place.
    pub fn last_movement_s_text(&self) -> String {
        x10_text(self.last_movement_ds)
    }

    /// Maximum settable tip temperature in degrees C, whole numbers.
    pub fn max_tip_temp_c_text(&self) -> String {
        self.max_tip_temp_c.to_string()
    }

    /// Raw tip reading in microvolts.
    pub fn raw_tip_microvolts_text(&self) -> String {
        self.raw_tip_uv.to_string()
    }

    /// The power source.
    pub const fn power_source(&self) -> PowerSource {
        PowerSource::from_raw(self.power_source_raw)
    }

    /// The operating mode.
    pub const fn operating_mode(&self) -> OperatingMode {
        OperatingMode::from_raw(self.operating_mode_raw)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Synthetic payload, built by hand. Word i is `bytes[4i..4i+4]`,
    /// little-endian. Reading across, one word per group:
    ///
    /// ```text
    /// 40 01 00 00   tip 0x140 = 320 C
    /// 5e 01 00 00   setpoint 0x15e = 350 C
    /// c9 00 00 00   input 0xc9 = 201 -> 20.1 V
    /// fa 00 00 00   handle 0xfa = 250 -> 25.0 C
    /// 80 00 00 00   power level 128
    /// 03 00 00 00   power source 3 (PD)
    /// 3c 00 00 00   tip resistance 0x3c = 60 -> 6.0 ohm
    /// e8 03 00 00   uptime 0x3e8 = 1000 -> 100.0 s
    /// d0 07 00 00   last movement 0x7d0 = 2000 -> 200.0 s
    /// 90 01 00 00   max tip 0x190 = 400 C
    /// 10 27 00 00   raw tip 0x2710 = 10000 uV
    /// 05 00 00 00   hall 5
    /// 01 00 00 00   mode 1 (soldering)
    /// 2d 01 00 00   est power 0x12d = 301 -> 30.1 W
    /// ```
    const PAYLOAD: [u8; 56] = [
        0x40, 0x01, 0x00, 0x00, 0x5e, 0x01, 0x00, 0x00, 0xc9, 0x00, 0x00, 0x00, 0xfa, 0x00, 0x00,
        0x00, 0x80, 0x00, 0x00, 0x00, 0x03, 0x00, 0x00, 0x00, 0x3c, 0x00, 0x00, 0x00, 0xe8, 0x03,
        0x00, 0x00, 0xd0, 0x07, 0x00, 0x00, 0x90, 0x01, 0x00, 0x00, 0x10, 0x27, 0x00, 0x00, 0x05,
        0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x2d, 0x01, 0x00, 0x00,
    ];

    #[test]
    fn every_word_lands_in_its_own_field() {
        let d = parse_bulk(&PAYLOAD).unwrap();
        assert_eq!(d.tip_temp_c, 320);
        assert_eq!(d.setpoint_c, 350);
        assert_eq!(d.input_volt_x10, 201);
        assert_eq!(d.handle_temp_x10, 250);
        assert_eq!(d.power_level, 128);
        assert_eq!(d.power_source_raw, 3);
        assert_eq!(d.tip_resistance_x10, 60);
        assert_eq!(d.uptime_ds, 1000);
        assert_eq!(d.last_movement_ds, 2000);
        assert_eq!(d.max_tip_temp_c, 400);
        assert_eq!(d.raw_tip_uv, 10_000);
        assert_eq!(d.hall_sensor, 5);
        assert_eq!(d.operating_mode_raw, 1);
        assert_eq!(d.est_watts_x10, 301);
        assert_eq!(d.to_bytes(), PAYLOAD);
    }

    #[test]
    fn each_scaling_is_exact_decimal_text() {
        let d = parse_bulk(&PAYLOAD).unwrap();
        assert_eq!(d.tip_temp_c_text(), "320");
        assert_eq!(d.setpoint_c_text(), "350");
        assert_eq!(d.input_volts_text(), "20.1");
        assert_eq!(d.handle_temp_c_text(), "25.0");
        assert_eq!(d.tip_resistance_ohms_text(), "6.0");
        assert_eq!(d.est_watts_text(), "30.1");
        assert_eq!(d.uptime_s_text(), "100.0");
        assert_eq!(d.last_movement_s_text(), "200.0");
        assert_eq!(d.max_tip_temp_c_text(), "400");
        assert_eq!(d.raw_tip_microvolts_text(), "10000");
        assert_eq!(d.power_source(), PowerSource::Pd);
        assert_eq!(d.operating_mode(), OperatingMode::Soldering);
    }

    #[test]
    fn x10_text_boundaries() {
        assert_eq!(x10_text(0), "0.0");
        assert_eq!(x10_text(5), "0.5");
        assert_eq!(x10_text(9), "0.9");
        assert_eq!(x10_text(10), "1.0");
        assert_eq!(x10_text(201), "20.1");
        assert_eq!(x10_text(u32::MAX), "429496729.5");
    }

    #[test]
    fn byte_order_is_little_endian_not_big() {
        let mut p = PAYLOAD;
        p[0..4].copy_from_slice(&[0x01, 0x02, 0x00, 0x00]);
        assert_eq!(parse_bulk(&p).unwrap().tip_temp_c, 0x0201);
        p[0..4].copy_from_slice(&[0xff, 0xff, 0xff, 0xff]);
        assert_eq!(parse_bulk(&p).unwrap().tip_temp_c, u32::MAX);
    }

    #[test]
    fn length_is_exact() {
        assert_eq!(parse_bulk(&[]), Err(DecodeError::Empty));
        assert_eq!(
            parse_bulk(&PAYLOAD[..22]),
            Err(DecodeError::TooShort {
                expected: 56,
                actual: 22
            })
        );
        assert_eq!(
            parse_bulk(&PAYLOAD[..55]),
            Err(DecodeError::TooShort {
                expected: 56,
                actual: 55
            })
        );
        let mut long = PAYLOAD.to_vec();
        long.push(0);
        assert_eq!(
            parse_bulk(&long),
            Err(DecodeError::TooLong {
                expected: 56,
                actual: 57
            })
        );
        long.extend_from_slice(&[0; 3]);
        assert_eq!(
            parse_bulk(&long),
            Err(DecodeError::TooLong {
                expected: 56,
                actual: 60
            })
        );
        assert!(parse_bulk(&vec![0xff; 1_000_000]).is_err());
    }

    #[test]
    fn an_all_zero_payload_is_valid() {
        let d = parse_bulk(&[0; 56]).unwrap();
        assert_eq!(d.tip_temp_c_text(), "0");
        assert_eq!(d.input_volts_text(), "0.0");
        assert_eq!(d.operating_mode(), OperatingMode::HomeScreen);
        assert_eq!(d.power_source(), PowerSource::Dc);
    }

    #[test]
    fn enums_round_trip_and_keep_unknown_values() {
        for raw in 0..=40u32 {
            assert_eq!(PowerSource::from_raw(raw).raw(), raw);
            assert_eq!(OperatingMode::from_raw(raw).raw(), raw);
        }
        assert_eq!(PowerSource::from_raw(4), PowerSource::Unknown(4));
        assert_eq!(
            PowerSource::from_raw(u32::MAX),
            PowerSource::Unknown(u32::MAX)
        );
        assert_eq!(OperatingMode::from_raw(2), OperatingMode::Unknown(2));
        assert_eq!(OperatingMode::from_raw(15), OperatingMode::Unknown(15));
        assert_eq!(OperatingMode::from_raw(14), OperatingMode::Hibernating);
        assert_eq!(OperatingMode::from_raw(9), OperatingMode::ThermalRunaway);
        assert_eq!(OperatingMode::from_raw(6), OperatingMode::SolderingProfile);
        assert_eq!(PowerSource::from_raw(0), PowerSource::Dc);
        assert_eq!(PowerSource::from_raw(1), PowerSource::QcOrOther);
        assert_eq!(PowerSource::from_raw(2), PowerSource::PdVbusConnected);
    }

    #[test]
    fn unknown_enum_words_survive_a_parse() {
        let mut d = parse_bulk(&PAYLOAD).unwrap();
        d.power_source_raw = 77;
        d.operating_mode_raw = 99;
        let back = parse_bulk(&d.to_bytes()).unwrap();
        assert_eq!(back.power_source(), PowerSource::Unknown(77));
        assert_eq!(back.operating_mode(), OperatingMode::Unknown(99));
    }

    #[test]
    fn decode_errors_carry_only_numbers() {
        let msg = DecodeError::TooShort {
            expected: 56,
            actual: 22,
        }
        .to_string();
        assert_eq!(msg, "bulk payload is 22 bytes, expected 56");
    }
}
