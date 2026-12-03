//! DHT22 (AM2302) through the kernel's IIO `dht11` driver.
//!
//! Sources (read on 2 December 2026):
//!
//! - <https://raw.githubusercontent.com/torvalds/linux/master/drivers/iio/humidity/dht11.c>:
//!   temperature and humidity are processed values in milli-units (a DHT22
//!   is multiplied by 100, so 0.1 resolution); a DHT22 is told from a DHT11
//!   by the decoded bytes; a lost edge, a checksum mismatch or undecodable
//!   data is `-EIO`; too few edges is `-ETIMEDOUT`; a coarse system timer is
//!   `-EAGAIN`; values are cached for 2 seconds after a good read.
//! - <https://raw.githubusercontent.com/torvalds/linux/master/Documentation/ABI/testing/sysfs-bus-iio>:
//!   `in_temp_input` is milli degrees Celsius and `in_humidityrelative_input`
//!   is milli percent.
//!
//! Failed reads are expected. The driver bit-bangs a timing-critical protocol
//! with GPIO interrupts, so an `EIO` or `ETIMEDOUT` from the attribute is a
//! counted link error, never a panic and never a reading.
//!
//! To verify on the device: the IIO `name` the overlay gives (it is the
//! platform device's name, which this reader only requires to start with
//! `dht11`) and whether the attribute names are exactly the ones above.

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

/// The IIO `name` of a DHT sensor must start with this.
pub const DHT_NAME_PREFIX: &str = "dht11";

/// Sanity bounds for a DHT22 temperature, in millidegrees. The AM2302
/// datasheet range is -40 to 80 degrees (to verify); the upper bound here is
/// looser so a hot sensor is still reported. Anything outside is malformed.
pub const TEMP_BOUNDS_MILLI: (i64, i64) = (-40_000, 125_000);
/// Sanity bounds for relative humidity, in milli-percent.
pub const HUMIDITY_BOUNDS_MILLI: (i64, i64) = (0, 100_000);

/// A read-only DHT22 behind the `dht11` IIO driver.
///
/// The default time bound is two seconds, the driver's cache window.
pub struct Dht22 {
    core: Core,
}

impl Dht22 {
    /// `dir` is the IIO device directory (`/sys/bus/iio/devices/iio:deviceN`;
    /// find it with [`crate::discover_dht22`]). `endpoint` is the operator's
    /// label for the sensor. `InvalidId` if `id` breaks the instrument id
    /// rules.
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
        // No serial or firmware exists. The driver does not say whether the
        // part is a DHT11 or a DHT22 here, only in the value resolution, so a
        // swap cannot be detected.
        self.core
            .name_identity(|name| name.starts_with(DHT_NAME_PREFIX))
    }
}

impl Instrument for Dht22 {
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
                "in_temp_input",
                (CHANNEL_TEMP, quantity::TEMP, unit::CELSIUS),
                TEMP_BOUNDS_MILLI,
            ),
            self.core.milli_channel(
                now,
                "in_humidityrelative_input",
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
