//! Sensirion SHT45 through the kernel's `sht4x` hwmon driver.
//!
//! Sources (read on 2 December 2026):
//!
//! - <https://docs.kernel.org/hwmon/sht4x.html>: `temp1_input` is
//!   millidegrees Celsius, `humidity1_input` is relative humidity scaled by
//!   1000, the address is 0x44.
//! - <https://raw.githubusercontent.com/torvalds/linux/master/drivers/hwmon/sht4x.c>:
//!   the hwmon `name` is the I2C client name (`sht4x`, or `sts4x` for the
//!   temperature-only part); temperature is `((21875 * ticks) >> 13) - 45000`
//!   and humidity `((15625 * ticks) >> 13) - 6000`, which bounds the values
//!   to -45000..=129997 and -6000..=118998; a CRC mismatch is `-EIO`.
//!
//! This reader never touches `heater_enable`, `heater_power`, `heater_time`
//! or `update_interval`. It cannot, because it only calls read functions.
//!
//! The default time bound is two seconds: the `update_interval` attribute has
//! a documented minimum of 2000 ms, which suggests the driver may serve a
//! value that old. To verify against the source and on the device.

use std::sync::Arc;

use sawbones_instrument::sysfs::SysfsDir;
use sawbones_instrument::{Clock, Health, Identity, Instrument, InstrumentError, InstrumentKind};
use sawbones_reading::{Ident, Observation};

use crate::core::{
    malformed, read_name, world, Core, DEFAULT_UNCERTAINTY_NS, UNIT_CELSIUS, UNIT_PERCENT,
};

/// The hwmon driver name this reader accepts.
pub const SHT4X_DRIVER_NAME: &str = "sht4x";

/// Temperature bounds implied by the driver's formula, in millidegrees.
pub const TEMP_BOUNDS_MILLI: (i64, i64) = (-45_000, 130_000);
/// Humidity bounds implied by the driver's formula, in milli-percent.
pub const HUMIDITY_BOUNDS_MILLI: (i64, i64) = (-6_000, 119_000);

/// A read-only SHT45 behind the `sht4x` hwmon driver.
pub struct Sht45 {
    core: Core,
}

impl Sht45 {
    /// `dir` is the hwmon directory (`/sys/class/hwmon/hwmonN`; find it with
    /// [`crate::discover_sht4x`], because `N` changes between boots).
    /// Errors only if `id` is too long to build source ids from.
    pub fn new(id: Ident, dir: SysfsDir, clock: Arc<dyn Clock>) -> Result<Self, InstrumentError> {
        Ok(Self {
            core: Core::new(id, dir, clock, DEFAULT_UNCERTAINTY_NS)?,
        })
    }

    /// Sets the stated bound on how old a reading may be on receipt.
    pub fn with_uncertainty_ns(mut self, uncertainty_ns: u64) -> Self {
        self.core.uncertainty_ns = uncertainty_ns;
        self
    }

    fn read_identity(&self) -> Result<Identity, InstrumentError> {
        let (raw, name) = read_name(&self.core.dir)?;
        if name != SHT4X_DRIVER_NAME {
            return Err(malformed(&raw));
        }
        // The kernel exposes no serial number or firmware for this part.
        Ok(self
            .core
            .identity(Some(world(&name)), Some(world(&name)), None))
    }
}

impl Instrument for Sht45 {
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
        let now = self.core.now();
        let results = vec![
            self.core
                .milli_channel(now, "temp1_input", "temp", UNIT_CELSIUS, TEMP_BOUNDS_MILLI),
            self.core.milli_channel(
                now,
                "humidity1_input",
                "humidity_relative",
                UNIT_PERCENT,
                HUMIDITY_BOUNDS_MILLI,
            ),
        ];
        self.core.finish(now, results)
    }

    fn health(&self) -> Health {
        self.core.health()
    }
}
