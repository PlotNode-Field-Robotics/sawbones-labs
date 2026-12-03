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

use sawbones_instrument::vocab::{quantity, unit};

use crate::core::{Core, DEFAULT_UNCERTAINTY_NS};

/// Channel of the temperature reading (`<id>/temp`).
pub const CHANNEL_TEMP: &str = "temp";
/// Channel of the humidity reading (`<id>/humidity_relative`).
pub const CHANNEL_HUMIDITY: &str = "humidity_relative";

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
    /// `endpoint` is the operator's label for the sensor; it goes in the
    /// identity and in provenance. `InvalidId` if `id` breaks the
    /// instrument id rules.
    pub fn new(
        id: Ident,
        endpoint: impl Into<String>,
        dir: SysfsDir,
        clock: Arc<dyn Clock>,
    ) -> Result<Self, InstrumentError> {
        Ok(Self {
            core: Core::new(id, endpoint, dir, clock, DEFAULT_UNCERTAINTY_NS)?,
        })
    }

    /// Sets the stated bound on how old a reading may be on receipt.
    pub fn with_uncertainty_ns(mut self, uncertainty_ns: u64) -> Self {
        self.core.uncertainty_ns = uncertainty_ns;
        self
    }

    fn read_identity(&self) -> Result<Identity, InstrumentError> {
        // The kernel exposes no serial number or firmware for this part, so
        // a swap for another SHT4x on the same driver cannot be detected.
        self.core.name_identity(|name| name == SHT4X_DRIVER_NAME)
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
        let identity = self.read_identity();
        let now = self.core.begin_poll(identity)?;
        let results = vec![
            self.core.milli_channel(
                now,
                "temp1_input",
                (CHANNEL_TEMP, quantity::TEMP, unit::CELSIUS),
                TEMP_BOUNDS_MILLI,
            ),
            self.core.milli_channel(
                now,
                "humidity1_input",
                (CHANNEL_HUMIDITY, quantity::HUMIDITY_RELATIVE, unit::PERCENT),
                HUMIDITY_BOUNDS_MILLI,
            ),
        ];
        self.core.finish(now, results)
    }

    fn health(&self) -> Health {
        self.core.health()
    }
}
