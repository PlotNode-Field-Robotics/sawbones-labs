//! One vocabulary for every bench MVP reader.
//!
//! The host compares readings from different instruments, and
//! [`crate::corroborate`] converts nothing: two observations of one node
//! compare only if their `quantity` and unit strings are identical. So every
//! reader takes its quantity names and unit spellings from here.
//!
//! **Quantity is the physical kind; the channel says which point.** A meter's
//! main display reading DC volts is `xdm1241/primary` with quantity
//! [`quantity::VOLT_DC`]. A power meter's bus voltage is `km003c/vbus` with
//! the same quantity. A soldering iron's tip is `pinecil/tip` with quantity
//! [`quantity::TEMP`], not a quantity called `tip_temp`.
//!
//! Units follow `sawbones_reading::Unit`'s own examples (`°C`, `%`), one
//! spelling each.

use sawbones_reading::{Ident, IdentError, Unit, UnitError};

use crate::InstrumentError;

/// Longest instrument id, in bytes. With a `/` and a channel of up to 31
/// bytes, a `source_id` stays within the 64 bytes the export envelope allows.
pub const INSTRUMENT_ID_MAX_BYTES: usize = 32;

/// Longest channel name, in bytes.
pub const CHANNEL_MAX_BYTES: usize = 31;

/// Checks an instrument id: at most [`INSTRUMENT_ID_MAX_BYTES`] bytes and no
/// `/`, because the first `/` in a `source_id` is where the instrument's
/// name ends. Every reader's constructor calls this.
pub fn check_instrument_id(id: &Ident) -> Result<(), InstrumentError> {
    let text = id.as_str();
    if text.len() > INSTRUMENT_ID_MAX_BYTES || text.contains('/') {
        return Err(InstrumentError::InvalidId);
    }
    Ok(())
}

/// Builds `<instrument_id>/<channel>`. The id must pass
/// [`check_instrument_id`] and the channel must be 1 to
/// [`CHANNEL_MAX_BYTES`] bytes with no `/`. A reader that cannot build a
/// source id returns the error; it never drops the observation silently.
pub fn source_id(id: &Ident, channel: &str) -> Result<Ident, InstrumentError> {
    check_instrument_id(id)?;
    if channel.is_empty() || channel.len() > CHANNEL_MAX_BYTES || channel.contains('/') {
        return Err(InstrumentError::InvalidId);
    }
    Ident::new(&format!("{}/{channel}", id.as_str()))
        .map_err(|_: IdentError| InstrumentError::InvalidId)
}

/// Quantity names: the physical kind of a value.
pub mod quantity {
    /// DC voltage.
    pub const VOLT_DC: &str = "volt_dc";
    /// AC voltage (RMS).
    pub const VOLT_AC: &str = "volt_ac";
    /// DC current. Signed where the instrument reports direction.
    pub const CURR_DC: &str = "curr_dc";
    /// AC current (RMS).
    pub const CURR_AC: &str = "curr_ac";
    /// Resistance.
    pub const RES: &str = "res";
    /// Capacitance.
    pub const CAP: &str = "cap";
    /// Frequency.
    pub const FREQ: &str = "freq";
    /// Period.
    pub const PERIOD: &str = "period";
    /// Temperature.
    pub const TEMP: &str = "temp";
    /// Relative humidity.
    pub const HUMIDITY_RELATIVE: &str = "humidity_relative";
    /// Electrical power.
    pub const POWER: &str = "power";
    /// Distance.
    pub const DISTANCE: &str = "distance";
    /// Acceleration along one axis.
    pub const ACCEL: &str = "accel";
    /// Rotational speed.
    pub const SPEED_ROTATIONAL: &str = "speed_rotational";
    /// A yes/no state, reported as 0 or 1 with no unit.
    pub const FLAG: &str = "flag";
    /// A count of events or items, with no unit.
    pub const COUNT: &str = "count";
    /// A dimensionless level or ratio the device defines (a duty value, an
    /// energy score), with no unit.
    pub const LEVEL: &str = "level";
    /// The rate a network link negotiated (an Ethernet port's speed), in
    /// [`super::unit::MEGABIT_PER_SECOND`].
    pub const LINK_SPEED: &str = "link_speed";
    /// Data rate measured across a link, in [`super::unit::MEGABIT_PER_SECOND`]
    /// or [`super::unit::BIT_PER_SECOND`].
    pub const THROUGHPUT: &str = "throughput";
    /// Variation in delay between packets, in [`super::unit::MILLISECOND`].
    pub const JITTER: &str = "jitter";
    /// Share of packets lost, in [`super::unit::PERCENT`].
    pub const LOSS: &str = "loss";
    /// Received radio signal strength, in [`super::unit::DBM`].
    pub const SIGNAL_STRENGTH: &str = "signal_strength";
}

/// Unit spellings. One per unit.
pub mod unit {
    /// Volts.
    pub const VOLT: &str = "V";
    /// Amperes.
    pub const AMPERE: &str = "A";
    /// Watts.
    pub const WATT: &str = "W";
    /// Ohms.
    pub const OHM: &str = "Ω";
    /// Farads.
    pub const FARAD: &str = "F";
    /// Hertz.
    pub const HERTZ: &str = "Hz";
    /// Seconds.
    pub const SECOND: &str = "s";
    /// Milliseconds.
    pub const MILLISECOND: &str = "ms";
    /// Degrees Celsius.
    pub const CELSIUS: &str = "°C";
    /// Percent.
    pub const PERCENT: &str = "%";
    /// Metres.
    pub const METRE: &str = "m";
    /// Metres per second squared.
    pub const METRE_PER_SECOND_SQUARED: &str = "m/s^2";
    /// Revolutions per minute.
    pub const RPM: &str = "rpm";
    /// Bits per second.
    pub const BIT_PER_SECOND: &str = "bit/s";
    /// Megabits per second.
    pub const MEGABIT_PER_SECOND: &str = "Mbit/s";
    /// Decibels relative to one milliwatt.
    pub const DBM: &str = "dBm";
}

/// Wraps one of the [`mod@unit`] spellings. Infallible for those constants; the
/// `Result` is for a caller that passes something else.
pub fn unit_of(spelling: &str) -> Result<Unit, UnitError> {
    Unit::new(spelling)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_listed_unit_and_quantity_is_valid() {
        for u in [
            unit::VOLT,
            unit::AMPERE,
            unit::WATT,
            unit::OHM,
            unit::FARAD,
            unit::HERTZ,
            unit::SECOND,
            unit::MILLISECOND,
            unit::CELSIUS,
            unit::PERCENT,
            unit::METRE,
            unit::METRE_PER_SECOND_SQUARED,
            unit::RPM,
            unit::BIT_PER_SECOND,
            unit::MEGABIT_PER_SECOND,
            unit::DBM,
        ] {
            assert!(unit_of(u).is_ok(), "{u}");
        }
        for q in [
            quantity::VOLT_DC,
            quantity::VOLT_AC,
            quantity::CURR_DC,
            quantity::CURR_AC,
            quantity::RES,
            quantity::CAP,
            quantity::FREQ,
            quantity::PERIOD,
            quantity::TEMP,
            quantity::HUMIDITY_RELATIVE,
            quantity::POWER,
            quantity::DISTANCE,
            quantity::ACCEL,
            quantity::SPEED_ROTATIONAL,
            quantity::FLAG,
            quantity::COUNT,
            quantity::LEVEL,
            quantity::LINK_SPEED,
            quantity::THROUGHPUT,
            quantity::JITTER,
            quantity::LOSS,
            quantity::SIGNAL_STRENGTH,
        ] {
            assert!(Ident::new(q).is_ok(), "{q}");
        }
    }

    #[test]
    fn network_quantities_have_their_fixed_spellings() {
        assert_eq!(
            [
                quantity::LINK_SPEED,
                quantity::THROUGHPUT,
                quantity::JITTER,
                quantity::LOSS,
                quantity::SIGNAL_STRENGTH,
            ],
            [
                "link_speed",
                "throughput",
                "jitter",
                "loss",
                "signal_strength"
            ]
        );
    }

    #[test]
    fn an_instrument_id_is_short_and_has_no_slash() {
        let ok = Ident::new(&"a".repeat(INSTRUMENT_ID_MAX_BYTES)).unwrap();
        assert!(check_instrument_id(&ok).is_ok());
        let long = Ident::new(&"a".repeat(INSTRUMENT_ID_MAX_BYTES + 1)).unwrap();
        assert_eq!(check_instrument_id(&long), Err(InstrumentError::InvalidId));
        let slashed = Ident::new("bench/meter").unwrap();
        assert_eq!(
            check_instrument_id(&slashed),
            Err(InstrumentError::InvalidId)
        );
    }

    #[test]
    fn a_source_id_is_built_or_refused_never_dropped() {
        let id = Ident::new("xdm1241").unwrap();
        assert_eq!(
            source_id(&id, "primary").unwrap().as_str(),
            "xdm1241/primary"
        );
        let longest = "c".repeat(CHANNEL_MAX_BYTES);
        let built = source_id(
            &Ident::new(&"a".repeat(INSTRUMENT_ID_MAX_BYTES)).unwrap(),
            &longest,
        )
        .unwrap();
        assert_eq!(built.as_str().len(), 64);
        for bad in ["", "a/b", &"c".repeat(CHANNEL_MAX_BYTES + 1), "sp ace"] {
            assert_eq!(
                source_id(&id, bad),
                Err(InstrumentError::InvalidId),
                "{bad:?}"
            );
        }
    }
}
