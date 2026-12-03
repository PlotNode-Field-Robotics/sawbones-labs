//! # sawbones-brain: PROVISIONAL
//!
//! A **read-only** view of the bench computer's own health, for the S.A.W.
//! bench MVP (`docs/bench-mvp-parts.md`): a Raspberry Pi Compute Module 4 on
//! a Waveshare CM4-IO-BASE-B carrier, Raspberry Pi OS Lite 64-bit. Everything
//! is a file read under an injectable `/sys` root and `/proc` root. Nothing
//! is written, switched or run.
//!
//! **Status.** Written from kernel and Raspberry Pi sources (cited next to
//! each fact). **Never run on the real board.** The hardware arrives 8 to 12
//! December 2026. Every claim about how the real board behaves that is not
//! confirmed in a cited primary source is marked "to verify" in the docs.
//!
//! ## What is here
//!
//! - [`BrainHealth`]: an [`sawbones_instrument::Instrument`] of kind
//!   `BrainHealth`. Each poll gives the SoC temperature, the fan controller's
//!   tachometer and duty (when there is a fan node), the firmware's
//!   under-voltage and throttle flags (as far as the kernel exposes them),
//!   and whether an RTC is present. [`BrainHealth::snapshot`] returns the
//!   same data typed ([`BrainSnapshot`]).
//! - [`BrainInfo`]: kernel release and board model as
//!   [`sawbones_reading::WorldText`], plus [`parse_kernel_release`] and
//!   [`KernelVersion`] for version comparisons (the in-kernel rtw88 driver
//!   for the RTL8812AU needs Linux 6.13 or later).
//! - [`ThrottleFlags`], [`ThrottleBit`], [`ThrottleReading`]: the
//!   `get_throttled` bits, one 0/1 observation each.
//! - [`usb`]: an inventory of `bus/usb/devices/*` with negotiated speed,
//!   port path, parent hub and serial device nodes, and [`usb::classify`],
//!   a sourced VID:PID table that returns candidates, never a verdict.
//!
//! ## What is not here
//!
//! No writes of any kind (fan duty, GPIO, overlays, `config.txt`). No
//! `vcgencmd` or other command is run. No network. No Interlock, relay or
//! approval. Missing optional parts (no fan node, no RTC) are not errors.
//!
//! ## Sources and what is unverified
//!
//! | Fact | Source | Status |
//! | --- | --- | --- |
//! | `thermal_zone0/temp` is millidegrees Celsius | kernel `Documentation/ABI/testing/sysfs-class-thermal` | cited; that zone 0 is the SoC on this image is to verify |
//! | Fan controller hwmon `name` is `emc2305`; `fan1_input` RPM, `pwm1` 0 to 255 | kernel `drivers/hwmon/emc2305.c` and `Documentation/hwmon/emc2305.rst` | cited; the Raspberry Pi tree may name it differently, to verify |
//! | `i2c-fan` overlay binds `microchip,emc2301` | `rpi-6.12.y` `i2c-fan-overlay.dts` | cited |
//! | Under-voltage bit via hwmon `rpi_volt` `in0_lcrit_alarm` | kernel `drivers/hwmon/raspberrypi-hwmon.c` | cited; sticky-bit timing to verify |
//! | A `get_throttled` file exists | OSMC forum thread, 4.19 only | unverified on 6.12; see [`throttle`] |
//! | RTC `name` is `<driver> <device>` | kernel `drivers/rtc/sysfs.c` | cited; exact text for the PCF85063 to verify |
//! | USB sysfs layout | kernel `sysfs-bus-usb` ABI, `usb-serial.c`, `cdc-acm.c` | cited; exact tty placement to verify |
//!
//! ## Untrusted text
//!
//! Strings the kernel or a USB device reports (kernel release, board model,
//! RTC name, USB manufacturer, product and serial) are kept as `WorldText`.
//! Parsing happens on the raw string first. No such text appears in an error
//! `Display`.

#![forbid(unsafe_code)]

mod attr;
mod brain;
mod kernel;
pub mod throttle;
pub mod usb;

pub use brain::{
    BrainHealth, BrainRoots, BrainSnapshot, FanStatus, RtcInfo, FAN_HWMON_NAMES,
    THROTTLE_FIRMWARE_FILE_DIR,
};
pub use kernel::{parse_kernel_release, BrainInfo, KernelVersion, RTW88_RTL8812AU_MIN_KERNEL};
pub use throttle::{
    parse_throttled_word, ThrottleBit, ThrottleFlags, ThrottleReading, ThrottleSource,
    DOCUMENTED_MASK,
};

use sawbones_instrument::InstrumentError;

/// Which part of the brain's state a [`Problem`] is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Piece {
    /// `thermal_zone0/temp`.
    SocTemperature,
    /// The fan controller's hwmon node.
    Fan,
    /// The throttle flags.
    Throttle,
    /// The RTC.
    Rtc,
    /// `proc/sys/kernel/osrelease`.
    KernelRelease,
    /// `proc/device-tree/model`.
    BoardModel,
}

/// An optional piece that was present but could not be read. These do not
/// fail a poll; see [`BrainHealth::last_problems`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Problem {
    /// What could not be read.
    pub piece: Piece,
    /// Why.
    pub error: InstrumentError,
}

impl Problem {
    pub(crate) fn new(piece: Piece, error: InstrumentError) -> Self {
        Self { piece, error }
    }
}

/// A fact about a poll that is not a failure.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Note {
    /// This identity file is not there, or this process cannot see it (for
    /// example `ProcSubset=pid` in the systemd unit hides
    /// `proc/sys/kernel/osrelease` and `proc/device-tree`). The matching
    /// identity field is `None`, and a change in it cannot be detected.
    Unavailable(Piece),
}
