//! The channels the `powerz` driver exposes, and how they are named here.
//!
//! Source for every name below: the upstream driver
//! <https://raw.githubusercontent.com/torvalds/linux/master/drivers/hwmon/powerz.c>
//! (function `powerz_read_string` for the labels, `powerz_read` for the
//! scaling) and its documentation
//! <https://raw.githubusercontent.com/torvalds/linux/master/Documentation/hwmon/powerz.rst>.
//! Read on 2 December 2026. Nothing has been run against a real meter.
//!
//! | Attribute | Driver label | Channel here | Unit as hwmon reports it |
//! | --- | --- | --- | --- |
//! | `in0_input` | `VBUS` | [`Channel::Vbus`] | millivolts |
//! | `in1_input` | `VCC1` | [`Channel::Cc1`] | millivolts |
//! | `in2_input` | `VCC2` | [`Channel::Cc2`] | millivolts |
//! | `in3_input` | `VDP` | [`Channel::DPlus`] | millivolts |
//! | `in4_input` | `VDM` | [`Channel::DMinus`] | millivolts |
//! | `in5_input` | `VDD` | [`Channel::InternalSupply`] | millivolts |
//! | `curr1_input` | `IBUS` | [`Channel::Ibus`] | milliamps, signed |
//! | `temp1_input` | `TEMP` | [`Channel::Temperature`] | millidegrees Celsius |
//!
//! The driver also exposes `in0_average` and `curr1_average`. They are not
//! read here. That `VDD` is the meter's internal supply is this project's
//! reading of the label (to verify against the official POWER-Z software).

use sawbones_instrument::vocab;
use sawbones_reading::Unit;

/// Which kind of hwmon attribute a channel lives in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum AttrKind {
    /// `inN_*`, volts, counted from 0.
    In,
    /// `currN_*`, amps, counted from 1.
    Curr,
    /// `tempN_*`, degrees Celsius, counted from 1.
    Temp,
}

impl AttrKind {
    /// The attribute name prefix, for example `in`.
    pub(crate) const fn prefix(self) -> &'static str {
        match self {
            Self::In => "in",
            Self::Curr => "curr",
            Self::Temp => "temp",
        }
    }
}

/// One thing the KM003C measures. Declared in output order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Channel {
    /// Voltage on the USB-C bus.
    Vbus,
    /// Current on the bus. Signed: negative means power flows backwards,
    /// from the load side to the supply side.
    Ibus,
    /// Voltage on the CC1 pin.
    Cc1,
    /// Voltage on the CC2 pin.
    Cc2,
    /// Voltage on the D+ line.
    DPlus,
    /// Voltage on the D- line.
    DMinus,
    /// The meter's internal supply voltage (driver label `VDD`, to verify).
    InternalSupply,
    /// The meter's temperature.
    Temperature,
}

impl Channel {
    /// Every channel, in output order.
    pub const ALL: [Channel; 8] = [
        Channel::Vbus,
        Channel::Ibus,
        Channel::Cc1,
        Channel::Cc2,
        Channel::DPlus,
        Channel::DMinus,
        Channel::InternalSupply,
        Channel::Temperature,
    ];

    /// The lower snake case name used as the second `source_id` segment.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Vbus => "vbus",
            Self::Ibus => "ibus",
            Self::Cc1 => "cc1",
            Self::Cc2 => "cc2",
            Self::DPlus => "d_plus",
            Self::DMinus => "d_minus",
            Self::InternalSupply => "internal_supply",
            Self::Temperature => "temperature",
        }
    }

    /// The quantity name: `volt_dc`, `curr_dc` or `temp`.
    pub const fn quantity(self) -> &'static str {
        match self {
            Self::Ibus => vocab::quantity::CURR_DC,
            Self::Temperature => vocab::quantity::TEMP,
            _ => vocab::quantity::VOLT_DC,
        }
    }

    /// The unit symbol: `V`, `A` or `°C`.
    pub const fn unit_symbol(self) -> &'static str {
        match self {
            Self::Ibus => vocab::unit::AMPERE,
            Self::Temperature => vocab::unit::CELSIUS,
            _ => vocab::unit::VOLT,
        }
    }

    /// The unit as a validated [`Unit`].
    pub fn unit(self) -> Option<Unit> {
        vocab::unit_of(self.unit_symbol()).ok()
    }

    /// The label the upstream driver gives this channel.
    pub const fn driver_label(self) -> &'static str {
        match self {
            Self::Vbus => "VBUS",
            Self::Ibus => "IBUS",
            Self::Cc1 => "VCC1",
            Self::Cc2 => "VCC2",
            Self::DPlus => "VDP",
            Self::DMinus => "VDM",
            Self::InternalSupply => "VDD",
            Self::Temperature => "TEMP",
        }
    }

    pub(crate) const fn kind(self) -> AttrKind {
        match self {
            Self::Ibus => AttrKind::Curr,
            Self::Temperature => AttrKind::Temp,
            _ => AttrKind::In,
        }
    }

    /// The channel a label names, if it is one of ours and lives in an
    /// attribute of the right kind. Labels match exactly, case and all.
    pub(crate) fn from_label(label: &str, kind: AttrKind) -> Option<Channel> {
        Self::ALL
            .into_iter()
            .find(|c| c.kind() == kind && c.driver_label() == label)
    }

    /// The channel the driver puts at this attribute index, used only when
    /// there is no `*_label` file to say otherwise.
    pub(crate) fn default_for(kind: AttrKind, index: u32) -> Option<Channel> {
        match (kind, index) {
            (AttrKind::In, 0) => Some(Channel::Vbus),
            (AttrKind::In, 1) => Some(Channel::Cc1),
            (AttrKind::In, 2) => Some(Channel::Cc2),
            (AttrKind::In, 3) => Some(Channel::DPlus),
            (AttrKind::In, 4) => Some(Channel::DMinus),
            (AttrKind::In, 5) => Some(Channel::InternalSupply),
            (AttrKind::Curr, 1) => Some(Channel::Ibus),
            (AttrKind::Temp, 1) => Some(Channel::Temperature),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_distinct_lower_snake_case_and_valid_idents() {
        let mut seen = std::collections::HashSet::new();
        for c in Channel::ALL {
            assert!(seen.insert(c.name()));
            assert!(c
                .name()
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_'));
            assert!(sawbones_reading::Ident::new(c.name()).is_ok());
            assert!(sawbones_reading::Ident::new(c.quantity()).is_ok());
            assert!(c.unit().is_some(), "{}", c.name());
        }
    }

    #[test]
    fn labels_map_back_only_within_the_right_kind() {
        for c in Channel::ALL {
            assert_eq!(Channel::from_label(c.driver_label(), c.kind()), Some(c));
        }
        assert_eq!(Channel::from_label("IBUS", AttrKind::In), None);
        assert_eq!(Channel::from_label("VBUS", AttrKind::Curr), None);
        assert_eq!(Channel::from_label("vbus", AttrKind::In), None);
        assert_eq!(Channel::from_label("", AttrKind::In), None);
    }

    #[test]
    fn default_indexes_cover_exactly_the_eight_channels() {
        let mut found = Vec::new();
        for kind in [AttrKind::In, AttrKind::Curr, AttrKind::Temp] {
            for i in 0..16 {
                if let Some(c) = Channel::default_for(kind, i) {
                    assert_eq!(c.kind(), kind);
                    found.push(c);
                }
            }
        }
        found.sort();
        assert_eq!(found, Channel::ALL);
    }

    #[test]
    fn quantities_and_units_match_the_brief() {
        assert_eq!(Channel::Vbus.quantity(), "volt_dc");
        assert_eq!(Channel::DMinus.quantity(), "volt_dc");
        assert_eq!(Channel::Ibus.quantity(), "curr_dc");
        assert_eq!(Channel::Temperature.quantity(), "temp");
        assert_eq!(Channel::Vbus.unit_symbol(), "V");
        assert_eq!(Channel::Ibus.unit_symbol(), "A");
        assert_eq!(Channel::Temperature.unit_symbol(), "°C");
    }
}
