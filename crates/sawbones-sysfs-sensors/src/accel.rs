//! Kionix accelerometer (KXTJ3-1057) through the kernel's IIO
//! `kxcjk-1013` driver.
//!
//! Sources (read on 2 December 2026):
//!
//! - <https://raw.githubusercontent.com/torvalds/linux/master/drivers/iio/accel/kxcjk-1013.c>:
//!   the channels are X, Y and Z with `in_accel_{x,y,z}_raw` (signed, 12 bit,
//!   in a 16-bit word) and a shared `in_accel_scale`; the scale table is
//!   `0.009582 0.019163 0.038326` for the 2 g, 4 g and 8 g ranges, 4 g after
//!   reset; the I2C ids include `kxcjk1013`, `kxtj21009` and `kxcj91008`;
//!   **there is no KXTJ3 id**; the driver reads the WHO_AM_I register but
//!   only logs it, it does not refuse a different value.
//! - <https://raw.githubusercontent.com/torvalds/linux/master/Documentation/ABI/testing/sysfs-bus-iio>:
//!   "Units after application of scale and offset are m/s^2".
//! - The KXTJ3-1057 datasheet
//!   (<https://cdn.sparkfun.com/assets/c/e/a/5/c/KXTJ3-1057.pdf>): the address
//!   is 0x0E (ADDR to GND) or 0x0F (ADDR to IO_VDD), WHO_AM_I is register 0x0F
//!   with value 0x35, output starts at register 0x06, supply is 1.71 to 3.6 V.
//!
//! Whether the KXTJ3 works under the `kxtj21009` or `kxcjk1013` id (same
//! register addresses for WHO_AM_I and the output, but a different WHO_AM_I
//! value) is **unverified**. Arrival-day check.
//!
//! # Units: exact metres per second squared
//!
//! Each axis is reported as `raw * in_accel_scale` in `m/s^2`, as exact
//! decimal text built by integer multiplication ([`crate::Scale`]). This was
//! chosen over "raw counts plus the scale" because:
//!
//! - it is exact: the scale is a fixed decimal with at most nine digits, so
//!   the product has no rounding at all;
//! - one number with one unit is what `corroborate` and the readings schema
//!   expect, and it stays correct if someone changes the range (the scale is
//!   read on every poll);
//! - nothing is lost: the provenance keeps the raw count and the scale text
//!   exactly as read.
//!
//! The product is exact arithmetic on the driver's stated scale. The scale
//! itself is the driver's rounded table value, so the result is not more
//! accurate than the sensor.
//!
//! A raw count outside the `i16` range is malformed (the driver's channel is
//! a 16-bit word holding a 12-bit sample, so real counts are -2048 to 2047).
//! The scale must be a positive plain decimal.

use std::sync::Arc;

use sawbones_instrument::sysfs::SysfsDir;
use sawbones_instrument::{Clock, Health, Identity, Instrument, InstrumentError, InstrumentKind};
use sawbones_reading::{Ident, Observation, UtcNanos};

use sawbones_instrument::vocab::{quantity, unit};

use crate::core::{malformed, parse_milli, utf8, Core};
use crate::decimal::Scale;

/// IIO driver names this reader accepts. The KXTJ3-1057 has no id of its own
/// in the driver, so these are the two that could plausibly be bound to it.
pub const ACCEL_DRIVER_NAMES: [&str; 2] = ["kxcjk1013", "kxtj21009"];

/// Default stated bound on a reading's age. An operator choice.
pub const ACCEL_UNCERTAINTY_NS: u64 = 1_000_000_000;

/// The raw count range accepted: the 16-bit storage word.
pub const RAW_BOUNDS: (i64, i64) = (-32_768, 32_767);

/// Axes in report order.
const AXES: [(&str, &str, &str); 3] = [
    ("x", "in_accel_x_raw", "in_accel_x_raw*in_accel_scale"),
    ("y", "in_accel_y_raw", "in_accel_y_raw*in_accel_scale"),
    ("z", "in_accel_z_raw", "in_accel_z_raw*in_accel_scale"),
];

/// A read-only Kionix accelerometer behind the `kxcjk-1013` IIO driver.
pub struct KionixAccel {
    core: Core,
}

impl KionixAccel {
    /// `dir` is the IIO device directory (find it with
    /// [`crate::discover_accelerometers`]). `endpoint` is the operator's
    /// label for the sensor. `InvalidId` if `id` breaks the instrument id
    /// rules.
    pub fn new(
        id: Ident,
        endpoint: impl Into<String>,
        dir: SysfsDir,
        clock: Arc<dyn Clock>,
    ) -> Result<Self, InstrumentError> {
        Ok(Self {
            core: Core::new(id, endpoint, dir, clock, ACCEL_UNCERTAINTY_NS)?,
        })
    }

    /// Sets the stated bound on how old a reading may be on receipt.
    pub fn with_uncertainty_ns(mut self, uncertainty_ns: u64) -> Self {
        self.core.uncertainty_ns = uncertainty_ns;
        self
    }

    fn read_identity(&self) -> Result<Identity, InstrumentError> {
        // No serial or firmware exists: a swap for the same driver name
        // cannot be detected.
        self.core
            .name_identity(|name| ACCEL_DRIVER_NAMES.contains(&name))
    }

    fn axis(
        &self,
        now: UtcNanos,
        scale: (&Scale, &[u8]),
        (channel, attr, address): (&str, &str, &str),
    ) -> Result<Observation, InstrumentError> {
        let raw = self.core.read_attr(attr)?;
        let count = parse_milli(&raw, RAW_BOUNDS)?;
        let value = scale.0.times(count);
        // Provenance keeps both attributes as read, one per line.
        let mut both = Vec::with_capacity(raw.len() + scale.1.len() + 1);
        both.extend_from_slice(raw.trim_ascii_end());
        both.push(b'\n');
        both.extend_from_slice(scale.1.trim_ascii_end());
        self.core.observation(
            now,
            (channel, quantity::ACCEL, unit::METRE_PER_SECOND_SQUARED),
            &value,
            address,
            &both,
        )
    }
}

impl Instrument for KionixAccel {
    fn id(&self) -> &Ident {
        &self.core.id
    }

    fn kind(&self) -> InstrumentKind {
        self.core.kind
    }

    fn identify(&mut self) -> Result<Identity, InstrumentError> {
        let now = self.core.now();
        let read = self.read_identity();
        self.core.settle_identity(now, read)
    }

    fn poll(&mut self) -> Result<Vec<Observation>, InstrumentError> {
        self.core.refuse_if_identity_changed()?;
        let identity = self.read_identity();
        let now = self.core.begin_poll(identity)?;
        let scale_bytes = match self.core.read_attr("in_accel_scale") {
            Ok(b) => b,
            Err(e) => return self.core.finish(now, vec![Err(e)]),
        };
        let scale = match utf8(&scale_bytes)
            .and_then(|t| Scale::parse(t.trim()).map_err(|_| malformed(&scale_bytes)))
        {
            Ok(s) => s,
            Err(e) => return self.core.finish(now, vec![Err(e)]),
        };
        let results = AXES
            .iter()
            .map(|axis| self.axis(now, (&scale, &scale_bytes), *axis))
            .collect();
        self.core.finish(now, results)
    }

    fn health(&self) -> Health {
        self.core.health()
    }
}
