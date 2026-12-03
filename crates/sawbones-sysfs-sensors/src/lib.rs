//! # sawbones-sysfs-sensors: PROVISIONAL
//!
//! Read-only readers for the sensors on the bench computer's 40-pin header,
//! through the stock Linux drivers that expose them under `/sys`. There is no
//! I2C or GPIO code here: each reader opens attribute files through
//! [`sawbones_instrument::sysfs`] and implements
//! [`sawbones_instrument::Instrument`] with kind `SysfsSensor`.
//!
//! What is here:
//!
//! | Reader | Sensor | Kernel driver | Quantities |
//! |---|---|---|---|
//! | [`Sht45`] | Sensirion SHT45 | hwmon `sht4x` | `temp`, `humidity_relative` |
//! | [`Ds18b20`] | DS18B20 probe | `w1_therm` | `temp` |
//! | [`Dht22`] | DHT22 / AM2302 | IIO `dht11` | `temp`, `humidity_relative` |
//! | [`KionixAccel`] | KXTJ3-1057 | IIO `kxcjk-1013` | `accel_x`, `accel_y`, `accel_z` |
//!
//! Discovery helpers ([`discover_ds18b20`], [`discover_sht4x`],
//! [`discover_dht22`], [`discover_accelerometers`]) list devices in a
//! directory that is passed in.
//!
//! What is not here: any write to any attribute (the readers call read
//! functions only, so the SHT45 heater and the DS18B20 resolution and EEPROM
//! writes are out of reach), any trust tier (observations carry none; only
//! the host builds a `Reading`), binding the drivers (see the README for the
//! `config.txt` lines), and any reading of the system clock (time is a
//! [`sawbones_instrument::Clock`] passed in).
//!
//! # Conventions
//!
//! - `source_id` is `<instrument_id>/<quantity>`.
//! - Units: `°C`, `%` and `m/s^2`. Temperature uses the same spelling as the
//!   Solar Assistant reader, so two instruments' temperatures are comparable.
//! - Values are exact decimal text made by integer arithmetic
//!   ([`milli_to_decimal`], [`Scale`]). No floats are stored or hashed.
//! - Provenance is `Transport::Sysfs`: the device directory, the attribute
//!   name, and the bytes as read.
//! - `UnitBasis::DeclaredBySource` here means the unit is the one the
//!   kernel's documented attribute interface fixes, not a declaration sent at
//!   run time.
//! - One poll is one health event. If some channels fail and some read, the
//!   readings are returned and the first failure is counted.
//! - Identity is the driver `name` attribute (and for a DS18B20 the 1-Wire id
//!   as serial). None of these parts exposes a firmware version. A swapped
//!   sensor of the same type behind the same driver name cannot be told apart
//!   except for the DS18B20.
//! - Text from the kernel is untrusted: it is parsed first, then kept only as
//!   [`sawbones_reading::WorldText`] in errors, identity and provenance.
//!
//! # Status
//!
//! Nothing here has run against real hardware (it arrives 8 to 12 December
//! 2026). Every statement about a device's behaviour is either cited to the
//! kernel source or documentation next to it, or marked "to verify".

#![forbid(unsafe_code)]

mod accel;
mod core;
mod decimal;
mod dht22;
mod discover;
mod ds18b20;
mod sht45;

pub use crate::accel::{
    KionixAccel, ACCEL_DRIVER_NAMES, ACCEL_UNCERTAINTY_NS, RAW_BOUNDS as ACCEL_RAW_BOUNDS,
};
pub use crate::core::{DEFAULT_UNCERTAINTY_NS, UNIT_ACCEL, UNIT_CELSIUS, UNIT_PERCENT};
pub use crate::decimal::{milli_to_decimal, Scale, ScaleError};
pub use crate::dht22::{
    Dht22, DHT_NAME_PREFIX, HUMIDITY_BOUNDS_MILLI as DHT22_HUMIDITY_BOUNDS_MILLI,
    TEMP_BOUNDS_MILLI as DHT22_TEMP_BOUNDS_MILLI,
};
pub use crate::discover::{
    discover_accelerometers, discover_dht22, discover_ds18b20, discover_sht4x, ds18b20_default_id,
    is_ds18b20_dir_name, HWMON_CLASS_DIR, IIO_DEVICES_DIR, W1_DEVICES_DIR,
};
pub use crate::ds18b20::{
    crc8_maxim, parse_w1_slave, Ds18b20, Ds18b20Source, DS18B20_UNCERTAINTY_NS, POWER_ON_MILLI,
    RANGE_MILLI as DS18B20_RANGE_MILLI,
};
pub use crate::sht45::{
    Sht45, HUMIDITY_BOUNDS_MILLI as SHT45_HUMIDITY_BOUNDS_MILLI, SHT4X_DRIVER_NAME,
    TEMP_BOUNDS_MILLI as SHT45_TEMP_BOUNDS_MILLI,
};
