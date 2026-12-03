//! Two instruments agreeing is what earns the measured tier.

use sawbones_reading::{Observation, Trust};
use serde::{Deserialize, Serialize};

/// How close two values must be to agree: within `relative_ppm` of the
/// larger magnitude, or within `absolute` (in the shared unit), whichever
/// allows more. The absolute floor keeps two readings near zero from
/// disagreeing over noise.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Tolerance {
    /// Relative tolerance in parts per million of the larger magnitude.
    pub relative_ppm: u32,
    /// Absolute tolerance, in the unit both observations share.
    pub absolute: f64,
}

/// Why two observations cannot be compared at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NotComparable {
    /// Both came from the same instrument. An instrument cannot vouch for
    /// itself.
    SameInstrument,
    /// One or both have no known unit.
    UnitUnknown,
    /// The units differ. This crate converts nothing.
    UnitMismatch,
    /// They were received further apart than the allowed skew.
    TooFarApartInTime,
}

/// The verdict on a pair of observations.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "verdict", content = "reason", rename_all = "snake_case")]
pub enum Agreement {
    /// The two values are within tolerance.
    Agree,
    /// The two values are comparable and differ by more than the tolerance.
    Disagree,
    /// The pair cannot be compared.
    NotComparable(NotComparable),
}

/// The result of [`corroborate`]: the verdict and the numbers behind it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Corroboration {
    /// The verdict.
    pub agreement: Agreement,
    /// `|a - b|`, in the shared unit. Zero when not comparable.
    pub difference: f64,
    /// The difference the tolerance allowed. Zero when not comparable.
    pub allowed: f64,
}

/// The instrument part of a `source_id`: everything before the first `/`.
fn instrument_of(o: &Observation) -> &str {
    let id = o.source_id.as_str();
    id.split('/').next().unwrap_or(id)
}

/// Compares two observations of the same physical quantity taken by two
/// different instruments.
///
/// The caller chooses the pair: this function does not know that a meter's
/// `volt_dc` and a power meter's `vbus` are the same node. It refuses a pair
/// from one instrument (same first `source_id` segment), a pair without a
/// shared known unit, and a pair received more than `max_skew_ns` apart.
pub fn corroborate(
    a: &Observation,
    b: &Observation,
    tolerance: Tolerance,
    max_skew_ns: u64,
) -> Corroboration {
    let refuse = |why| Corroboration {
        agreement: Agreement::NotComparable(why),
        difference: 0.0,
        allowed: 0.0,
    };
    if instrument_of(a) == instrument_of(b) {
        return refuse(NotComparable::SameInstrument);
    }
    match (&a.unit, &b.unit) {
        (Some(ua), Some(ub)) if ua == ub => {}
        (Some(_), Some(_)) => return refuse(NotComparable::UnitMismatch),
        _ => return refuse(NotComparable::UnitUnknown),
    }
    if a.received_at.nanos_since(b.received_at).unsigned_abs() > max_skew_ns {
        return refuse(NotComparable::TooFarApartInTime);
    }
    let (va, vb) = (a.value.as_f64(), b.value.as_f64());
    let difference = (va - vb).abs();
    let relative = va.abs().max(vb.abs()) * f64::from(tolerance.relative_ppm) / 1_000_000.0;
    let allowed = relative.max(tolerance.absolute.abs());
    Corroboration {
        agreement: if difference <= allowed {
            Agreement::Agree
        } else {
            Agreement::Disagree
        },
        difference,
        allowed,
    }
}

/// The tier a pair's verdict earns each of its two observations. Host code
/// passes the result to `Reading::from_observation_host_only`.
///
/// Only [`Agreement::Agree`] earns [`Trust::Measured`]. A disagreement or an
/// incomparable pair leaves both [`Trust::Unverified`]: the bench does not
/// know which instrument is wrong.
pub const fn tier_for(agreement: Agreement) -> Trust {
    match agreement {
        Agreement::Agree => Trust::Measured,
        Agreement::Disagree | Agreement::NotComparable(_) => Trust::Unverified,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provenance;
    use sawbones_reading::{
        DecimalValue, Ident, TimestampQuality, Transport, Unit, UnitBasis, UtcNanos,
    };

    const TOL: Tolerance = Tolerance {
        relative_ppm: 5_000,
        absolute: 0.005,
    };
    const SKEW: u64 = 2_000_000_000;

    fn obs(source: &str, value: &str, unit: Option<&str>, at: i64) -> Observation {
        Observation {
            source_id: Ident::new(source).unwrap(),
            quantity: Ident::new("volt_dc").unwrap(),
            value: DecimalValue::parse(value).unwrap(),
            unit: unit.map(|u| Unit::new(u).unwrap()),
            unit_basis: UnitBasis::DeclaredBySource,
            received_at: UtcNanos::from_unix_nanos(at),
            source_timestamp: None,
            timestamp_quality: TimestampQuality::HostReceive {
                uncertainty_ns: 100_000_000,
            },
            provenance: provenance(Transport::Serial, "test", "MEAS1?", value.as_bytes()),
        }
    }

    #[test]
    fn two_instruments_within_tolerance_agree_and_earn_measured() {
        let c = corroborate(
            &obs("xdm1241/ch1", "5.012", Some("V"), 0),
            &obs("km003c/vbus", "5.02", Some("V"), 1_000),
            TOL,
            SKEW,
        );
        assert_eq!(c.agreement, Agreement::Agree);
        assert_eq!(tier_for(c.agreement), Trust::Measured);
    }

    #[test]
    fn two_instruments_outside_tolerance_disagree_and_stay_unverified() {
        let c = corroborate(
            &obs("xdm1241/ch1", "5.012", Some("V"), 0),
            &obs("km003c/vbus", "4.80", Some("V"), 0),
            TOL,
            SKEW,
        );
        assert_eq!(c.agreement, Agreement::Disagree);
        assert!(c.difference > c.allowed);
        assert_eq!(tier_for(c.agreement), Trust::Unverified);
    }

    #[test]
    fn just_inside_agrees_and_just_outside_disagrees() {
        // 5 V and 5000 ppm allow 0.025 V. The values sit 1 mV either side,
        // well clear of binary rounding at the limit itself.
        let c = corroborate(
            &obs("a/x", "5.000", Some("V"), 0),
            &obs("b/x", "4.976", Some("V"), 0),
            TOL,
            SKEW,
        );
        assert_eq!(c.agreement, Agreement::Agree);
        let c = corroborate(
            &obs("a/x", "5.000", Some("V"), 0),
            &obs("b/x", "4.974", Some("V"), 0),
            TOL,
            SKEW,
        );
        assert_eq!(c.agreement, Agreement::Disagree);
    }

    #[test]
    fn the_absolute_floor_covers_readings_near_zero() {
        let c = corroborate(
            &obs("a/x", "0.001", Some("V"), 0),
            &obs("b/x", "-0.002", Some("V"), 0),
            TOL,
            SKEW,
        );
        assert_eq!(c.agreement, Agreement::Agree);
    }

    #[test]
    fn an_instrument_cannot_vouch_for_itself() {
        let c = corroborate(
            &obs("xdm1241/ch1", "5.0", Some("V"), 0),
            &obs("xdm1241/ch2", "5.0", Some("V"), 0),
            TOL,
            SKEW,
        );
        assert_eq!(
            c.agreement,
            Agreement::NotComparable(NotComparable::SameInstrument)
        );
        assert_eq!(tier_for(c.agreement), Trust::Unverified);
    }

    #[test]
    fn units_must_be_known_and_equal() {
        let c = corroborate(
            &obs("a/x", "5.0", Some("V"), 0),
            &obs("b/x", "5000", Some("mV"), 0),
            TOL,
            SKEW,
        );
        assert_eq!(
            c.agreement,
            Agreement::NotComparable(NotComparable::UnitMismatch)
        );
        let c = corroborate(
            &obs("a/x", "5.0", Some("V"), 0),
            &obs("b/x", "5.0", None, 0),
            TOL,
            SKEW,
        );
        assert_eq!(
            c.agreement,
            Agreement::NotComparable(NotComparable::UnitUnknown)
        );
    }

    #[test]
    fn readings_too_far_apart_in_time_are_not_compared() {
        let late = i64::try_from(SKEW).unwrap() + 1;
        let c = corroborate(
            &obs("a/x", "5.0", Some("V"), 0),
            &obs("b/x", "5.0", Some("V"), late),
            TOL,
            SKEW,
        );
        assert_eq!(
            c.agreement,
            Agreement::NotComparable(NotComparable::TooFarApartInTime)
        );
        let c = corroborate(
            &obs("a/x", "5.0", Some("V"), late),
            &obs("b/x", "5.0", Some("V"), 0),
            TOL,
            SKEW,
        );
        assert_eq!(
            c.agreement,
            Agreement::NotComparable(NotComparable::TooFarApartInTime)
        );
    }
}
