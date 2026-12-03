//! Under-voltage and throttle flags the firmware reports.
//!
//! The bit meanings are the Raspberry Pi documentation's `vcgencmd
//! get_throttled` table
//! (<https://www.raspberrypi.com/documentation/computers/os.html>, section
//! `vcgencmd`, `get_throttled`): bits 0 to 3 are conditions that hold now,
//! bits 16 to 19 record that the same condition has happened since boot.
//!
//! What the kernel exposes in `/sys` is narrower than that table, and this is
//! the main finding of the research for this crate:
//!
//! - **`hwmon` node `rpi_volt`, attribute `in0_lcrit_alarm`.** Mainline
//!   `drivers/hwmon/raspberrypi-hwmon.c` reads the firmware's throttled word
//!   every 2 seconds, asking it to clear the sticky bits, and exposes only
//!   [`ThrottleBit::UnderVoltageHasOccurred`] (bit 16) as `0` or `1`
//!   (<https://github.com/torvalds/linux/blob/master/drivers/hwmon/raspberrypi-hwmon.c>).
//!   Because the poll clears the sticky bits, this is "under-voltage since
//!   the last poll", which is **to verify** on the bench.
//! - **`get_throttled` file under the firmware platform device.** Older
//!   Raspberry Pi kernels had one (an OSMC forum thread reports it on
//!   4.19 and reading `0` while `vcgencmd` showed flags:
//!   <https://discourse.osmc.tv/t/sys-devices-platform-soc-soc-firmware-get-throttled-not-working/86639>).
//!   `rpi-6.12.y` `drivers/firmware/raspberrypi.c` has no such attribute. This
//!   crate still reads it if it exists, from
//!   `devices/platform/soc/soc:firmware/get_throttled`, as a hexadecimal
//!   word with or without `0x`. That format is unverified, and a file that
//!   reads `0` may be wrong, so it is the fallback only when no `rpi_volt`
//!   node exists.
//!
//! So on the target kernel (Raspberry Pi OS 64-bit, 6.12 or later) the
//! likely answer is one bit. A reading says which bits it actually knows
//! ([`ThrottleReading::known`]); a bit that was not reported is never
//! observed as `0`.

use serde::{Deserialize, Serialize};

/// One documented throttle bit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThrottleBit {
    /// Bit 0: under-voltage detected now.
    UnderVoltageNow,
    /// Bit 1: ARM frequency capped now.
    ArmFrequencyCappedNow,
    /// Bit 2: currently throttled.
    ThrottledNow,
    /// Bit 3: soft temperature limit active now.
    SoftTemperatureLimitNow,
    /// Bit 16: under-voltage has occurred.
    UnderVoltageHasOccurred,
    /// Bit 17: ARM frequency capping has occurred.
    ArmFrequencyCappingHasOccurred,
    /// Bit 18: throttling has occurred.
    ThrottlingHasOccurred,
    /// Bit 19: soft temperature limit has occurred.
    SoftTemperatureLimitHasOccurred,
}

impl ThrottleBit {
    /// Every documented bit, in bit order.
    pub const ALL: [ThrottleBit; 8] = [
        ThrottleBit::UnderVoltageNow,
        ThrottleBit::ArmFrequencyCappedNow,
        ThrottleBit::ThrottledNow,
        ThrottleBit::SoftTemperatureLimitNow,
        ThrottleBit::UnderVoltageHasOccurred,
        ThrottleBit::ArmFrequencyCappingHasOccurred,
        ThrottleBit::ThrottlingHasOccurred,
        ThrottleBit::SoftTemperatureLimitHasOccurred,
    ];

    /// The bit's position in the throttled word.
    pub const fn position(self) -> u32 {
        match self {
            ThrottleBit::UnderVoltageNow => 0,
            ThrottleBit::ArmFrequencyCappedNow => 1,
            ThrottleBit::ThrottledNow => 2,
            ThrottleBit::SoftTemperatureLimitNow => 3,
            ThrottleBit::UnderVoltageHasOccurred => 16,
            ThrottleBit::ArmFrequencyCappingHasOccurred => 17,
            ThrottleBit::ThrottlingHasOccurred => 18,
            ThrottleBit::SoftTemperatureLimitHasOccurred => 19,
        }
    }

    /// The bit as a mask.
    pub const fn mask(self) -> u32 {
        1 << self.position()
    }

    /// The observation channel for this bit: the instrument's `source_id`
    /// is `<id>/<channel>` and the quantity is `flag` (convention rule 2).
    /// Each name is at most 31 bytes, the channel limit.
    pub const fn channel(self) -> &'static str {
        match self {
            ThrottleBit::UnderVoltageNow => "undervoltage_now",
            ThrottleBit::ArmFrequencyCappedNow => "freq_capped_now",
            ThrottleBit::ThrottledNow => "throttled_now",
            ThrottleBit::SoftTemperatureLimitNow => "soft_temp_limit_now",
            ThrottleBit::UnderVoltageHasOccurred => "undervoltage_occurred",
            ThrottleBit::ArmFrequencyCappingHasOccurred => "freq_capped_occurred",
            ThrottleBit::ThrottlingHasOccurred => "throttled_occurred",
            ThrottleBit::SoftTemperatureLimitHasOccurred => "soft_temp_limit_occurred",
        }
    }
}

/// Mask of every documented bit.
pub const DOCUMENTED_MASK: u32 = {
    let mut mask = 0;
    let mut i = 0;
    while i < ThrottleBit::ALL.len() {
        mask |= ThrottleBit::ALL[i].mask();
        i += 1;
    }
    mask
};

/// The throttled word, with one accessor per documented bit.
///
/// Bits outside [`DOCUMENTED_MASK`] are kept in [`ThrottleFlags::raw`] and
/// reported by [`ThrottleFlags::undocumented_bits`], never dropped.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct ThrottleFlags {
    raw: u32,
}

impl ThrottleFlags {
    /// Wraps a throttled word.
    pub const fn from_raw(raw: u32) -> Self {
        Self { raw }
    }

    /// The word as read.
    pub const fn raw(self) -> u32 {
        self.raw
    }

    /// Whether `bit` is set.
    pub const fn is_set(self, bit: ThrottleBit) -> bool {
        self.raw & bit.mask() != 0
    }

    /// Bit 0: under-voltage detected now.
    pub const fn under_voltage_now(self) -> bool {
        self.is_set(ThrottleBit::UnderVoltageNow)
    }

    /// Bit 1: ARM frequency capped now.
    pub const fn arm_frequency_capped_now(self) -> bool {
        self.is_set(ThrottleBit::ArmFrequencyCappedNow)
    }

    /// Bit 2: currently throttled.
    pub const fn throttled_now(self) -> bool {
        self.is_set(ThrottleBit::ThrottledNow)
    }

    /// Bit 3: soft temperature limit active now.
    pub const fn soft_temperature_limit_now(self) -> bool {
        self.is_set(ThrottleBit::SoftTemperatureLimitNow)
    }

    /// Bit 16: under-voltage has occurred.
    pub const fn under_voltage_has_occurred(self) -> bool {
        self.is_set(ThrottleBit::UnderVoltageHasOccurred)
    }

    /// Bit 17: ARM frequency capping has occurred.
    pub const fn arm_frequency_capping_has_occurred(self) -> bool {
        self.is_set(ThrottleBit::ArmFrequencyCappingHasOccurred)
    }

    /// Bit 18: throttling has occurred.
    pub const fn throttling_has_occurred(self) -> bool {
        self.is_set(ThrottleBit::ThrottlingHasOccurred)
    }

    /// Bit 19: soft temperature limit has occurred.
    pub const fn soft_temperature_limit_has_occurred(self) -> bool {
        self.is_set(ThrottleBit::SoftTemperatureLimitHasOccurred)
    }

    /// Set bits that the Raspberry Pi documentation does not define.
    pub const fn undocumented_bits(self) -> u32 {
        self.raw & !DOCUMENTED_MASK
    }

    /// Whether any condition that holds now is set (bits 0 to 3).
    pub const fn any_current(self) -> bool {
        self.raw & 0xf != 0
    }
}

/// Where a [`ThrottleReading`] came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThrottleSource {
    /// The `rpi_volt` hwmon node's `in0_lcrit_alarm`: bit 16 only.
    HwmonRpiVolt,
    /// A `get_throttled` file under the firmware platform device: the whole
    /// word. Unverified format; older kernels only.
    FirmwareFile,
}

/// A throttle reading: the flags and which bits the source actually knows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThrottleReading {
    /// The flags. A bit that is not in [`ThrottleReading::known`] is `false`
    /// here because it was not reported, not because it was reported clear.
    pub flags: ThrottleFlags,
    /// Mask of the bits the source reports.
    pub known: u32,
    /// Where it came from.
    pub source: ThrottleSource,
}

impl ThrottleReading {
    /// Whether the source reports `bit`.
    pub const fn knows(&self, bit: ThrottleBit) -> bool {
        self.known & bit.mask() != 0
    }

    /// The state of `bit`, or `None` when the source does not report it.
    pub const fn get(&self, bit: ThrottleBit) -> Option<bool> {
        if self.knows(bit) {
            Some(self.flags.is_set(bit))
        } else {
            None
        }
    }
}

/// Parses a `get_throttled` file's text: hexadecimal, with or without a
/// `0x` prefix, at most eight digits. Anything else is `None`.
pub fn parse_throttled_word(text: &str) -> Option<u32> {
    let text = text.trim();
    let digits = text
        .strip_prefix("0x")
        .or_else(|| text.strip_prefix("0X"))
        .unwrap_or(text);
    if digits.is_empty() || digits.len() > 8 || !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    u32::from_str_radix(digits, 16).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bit_positions_match_the_raspberry_pi_table() {
        let positions: Vec<u32> = ThrottleBit::ALL.iter().map(|b| b.position()).collect();
        assert_eq!(positions, [0, 1, 2, 3, 16, 17, 18, 19]);
        assert_eq!(DOCUMENTED_MASK, 0x000f_000f);
        assert_eq!(ThrottleBit::UnderVoltageHasOccurred.mask(), 0x10000);
    }

    #[test]
    fn channel_names_are_unique_valid_and_within_the_channel_limit() {
        let mut seen = std::collections::HashSet::new();
        let id = sawbones_reading::Ident::new("brain").unwrap();
        for bit in ThrottleBit::ALL {
            assert!(seen.insert(bit.channel()));
            assert!(bit.channel().len() <= sawbones_instrument::vocab::CHANNEL_MAX_BYTES);
            assert!(sawbones_instrument::vocab::source_id(&id, bit.channel()).is_ok());
        }
        assert_eq!(
            ThrottleBit::UnderVoltageHasOccurred.channel(),
            "undervoltage_occurred"
        );
    }

    #[test]
    fn every_accessor_reads_its_own_bit_and_no_other() {
        type Accessor = fn(ThrottleFlags) -> bool;
        let table: [(ThrottleBit, Accessor); 8] = [
            (
                ThrottleBit::UnderVoltageNow,
                ThrottleFlags::under_voltage_now,
            ),
            (
                ThrottleBit::ArmFrequencyCappedNow,
                ThrottleFlags::arm_frequency_capped_now,
            ),
            (ThrottleBit::ThrottledNow, ThrottleFlags::throttled_now),
            (
                ThrottleBit::SoftTemperatureLimitNow,
                ThrottleFlags::soft_temperature_limit_now,
            ),
            (
                ThrottleBit::UnderVoltageHasOccurred,
                ThrottleFlags::under_voltage_has_occurred,
            ),
            (
                ThrottleBit::ArmFrequencyCappingHasOccurred,
                ThrottleFlags::arm_frequency_capping_has_occurred,
            ),
            (
                ThrottleBit::ThrottlingHasOccurred,
                ThrottleFlags::throttling_has_occurred,
            ),
            (
                ThrottleBit::SoftTemperatureLimitHasOccurred,
                ThrottleFlags::soft_temperature_limit_has_occurred,
            ),
        ];
        for (bit, accessor) in table {
            let only = ThrottleFlags::from_raw(bit.mask());
            let others = ThrottleFlags::from_raw(DOCUMENTED_MASK & !bit.mask());
            assert!(accessor(only), "{bit:?}");
            assert!(!accessor(others), "{bit:?}");
            assert!(!accessor(ThrottleFlags::from_raw(0)), "{bit:?}");
            assert!(only.is_set(bit));
        }
    }

    #[test]
    fn the_classic_word_decodes() {
        // 0x50005 is the value people paste in forum threads: under-voltage
        // and throttled, now and since boot.
        let f = ThrottleFlags::from_raw(0x50005);
        assert!(f.under_voltage_now() && f.throttled_now());
        assert!(f.under_voltage_has_occurred() && f.throttling_has_occurred());
        assert!(!f.arm_frequency_capped_now() && !f.soft_temperature_limit_now());
        assert!(f.any_current());
        assert_eq!(f.undocumented_bits(), 0);
    }

    #[test]
    fn undocumented_bits_are_kept_not_dropped() {
        let f = ThrottleFlags::from_raw(0x8000_0010);
        assert_eq!(f.undocumented_bits(), 0x8000_0010);
        assert!(!f.any_current());
        assert_eq!(f.raw(), 0x8000_0010);
    }

    #[test]
    fn a_reading_only_answers_for_the_bits_it_knows() {
        let r = ThrottleReading {
            flags: ThrottleFlags::from_raw(0x10000),
            known: ThrottleBit::UnderVoltageHasOccurred.mask(),
            source: ThrottleSource::HwmonRpiVolt,
        };
        assert_eq!(r.get(ThrottleBit::UnderVoltageHasOccurred), Some(true));
        assert_eq!(r.get(ThrottleBit::ThrottledNow), None);
        assert!(!r.knows(ThrottleBit::UnderVoltageNow));
    }

    #[test]
    fn the_firmware_file_word_parses_strictly() {
        assert_eq!(parse_throttled_word("0x50005\n"), Some(0x50005));
        assert_eq!(parse_throttled_word("50005"), Some(0x50005));
        assert_eq!(parse_throttled_word("0"), Some(0));
        assert_eq!(parse_throttled_word("0X0"), Some(0));
        assert_eq!(parse_throttled_word("ffffffff"), Some(u32::MAX));
        for bad in [
            "",
            "0x",
            "123456789",
            "0xg",
            "-1",
            "5 5",
            "0x 5",
            "throttled=0x5",
        ] {
            assert_eq!(parse_throttled_word(bad), None, "{bad:?}");
        }
    }
}
