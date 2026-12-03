//! Two instruments agreeing is what earns the measured tier.

use sawbones_reading::{Observation, Trust, UtcNanos};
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

impl Tolerance {
    /// Whether this tolerance can tell agreement from disagreement: the
    /// absolute part is finite and not negative, and the relative part is
    /// under 100%.
    pub fn is_usable(&self) -> bool {
        self.absolute.is_finite() && self.absolute >= 0.0 && self.relative_ppm < 1_000_000
    }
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
    /// They are different quantities (AC volts against DC volts, say), even
    /// if the unit is the same (#323).
    QuantityMismatch,
    /// The tolerance is not usable: an absolute part that is negative or not
    /// finite, or a relative part of 100% or more, would make any pair agree
    /// (#323).
    BadTolerance,
    /// One or both were received longer ago than the allowed age, or carry a
    /// time later than the clock. Only [`corroborate_fresh`] checks this.
    Stale,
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
    if !tolerance.is_usable() {
        return refuse(NotComparable::BadTolerance);
    }
    // Identifiers are compared without regard to case: `XDM1241/primary` and
    // `xdm1241/secondary` are one instrument.
    if instrument_of(a).eq_ignore_ascii_case(instrument_of(b)) {
        return refuse(NotComparable::SameInstrument);
    }
    if a.quantity != b.quantity {
        return refuse(NotComparable::QuantityMismatch);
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
    let allowed = relative.max(tolerance.absolute);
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

/// [`corroborate`], and both observations must also be fresh: received no
/// longer than `max_age_ns` before `now`, and not after it. A host comparing
/// live instruments uses this, so a stale or replayed value cannot earn the
/// measured tier by agreeing with a fresh one.
pub fn corroborate_fresh(
    a: &Observation,
    b: &Observation,
    tolerance: Tolerance,
    max_skew_ns: u64,
    now: UtcNanos,
    max_age_ns: u64,
) -> Corroboration {
    let fresh = |o: &Observation| {
        let age = now.nanos_since(o.received_at);
        age >= 0 && age.unsigned_abs() <= max_age_ns
    };
    if !fresh(a) || !fresh(b) {
        return Corroboration {
            agreement: Agreement::NotComparable(NotComparable::Stale),
            difference: 0.0,
            allowed: 0.0,
        };
    }
    corroborate(a, b, tolerance, max_skew_ns)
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

    fn obs_of(source: &str, quantity: &str, value: &str, at: i64) -> Observation {
        Observation {
            quantity: Ident::new(quantity).unwrap(),
            ..obs(source, value, Some("V"), at)
        }
    }

    #[test]
    fn regression_323_different_quantities_in_the_same_unit_do_not_agree() {
        let c = corroborate(
            &obs_of("xdm1241/primary", "volt_ac", "5.0", 0),
            &obs_of("km003c/vbus", "volt_dc", "5.0", 0),
            TOL,
            SKEW,
        );
        assert_eq!(
            c.agreement,
            Agreement::NotComparable(NotComparable::QuantityMismatch)
        );
        assert_eq!(tier_for(c.agreement), Trust::Unverified);
    }

    #[test]
    fn regression_323_a_tolerance_that_accepts_anything_is_refused() {
        let far = (
            obs("a/x", "5", Some("V"), 0),
            obs("b/x", "-999", Some("V"), 0),
        );
        for bad in [
            Tolerance {
                relative_ppm: 0,
                absolute: f64::INFINITY,
            },
            Tolerance {
                relative_ppm: 0,
                absolute: f64::NAN,
            },
            Tolerance {
                relative_ppm: 0,
                absolute: -0.5,
            },
            Tolerance {
                relative_ppm: 1_000_000,
                absolute: 0.0,
            },
            Tolerance {
                relative_ppm: 2_000_000,
                absolute: 0.0,
            },
        ] {
            assert!(!bad.is_usable());
            let c = corroborate(&far.0, &far.1, bad, SKEW);
            assert_eq!(
                c.agreement,
                Agreement::NotComparable(NotComparable::BadTolerance),
                "{bad:?}"
            );
        }
        assert!(Tolerance {
            relative_ppm: 999_999,
            absolute: 0.0
        }
        .is_usable());
    }

    #[test]
    fn regression_323_instrument_names_are_compared_without_case() {
        let c = corroborate(
            &obs("XDM1241/primary", "5.0", Some("V"), 0),
            &obs("xdm1241/secondary", "5.0", Some("V"), 0),
            TOL,
            SKEW,
        );
        assert_eq!(
            c.agreement,
            Agreement::NotComparable(NotComparable::SameInstrument)
        );
    }

    #[test]
    fn regression_323_a_stale_or_future_reading_cannot_earn_measured() {
        const AGE: u64 = 5_000_000_000;
        let now = UtcNanos::from_unix_nanos(100_000_000_000);
        let at = |ago: i64| now.as_unix_nanos() - ago;
        let fresh = |a: i64, b: i64| {
            corroborate_fresh(
                &obs("a/x", "5.0", Some("V"), at(a)),
                &obs("b/x", "5.0", Some("V"), at(b)),
                TOL,
                SKEW,
                now,
                AGE,
            )
            .agreement
        };
        assert_eq!(fresh(1_000, 2_000), Agreement::Agree);
        // Both old, and close to each other: the skew check alone would pass.
        assert_eq!(
            fresh(6_000_000_000, 6_000_000_001),
            Agreement::NotComparable(NotComparable::Stale)
        );
        // One from after the clock's now.
        assert_eq!(fresh(-1, 0), Agreement::NotComparable(NotComparable::Stale));
        // Exactly at the age limit is still fresh.
        assert_eq!(fresh(5_000_000_000, 4_000_000_000), Agreement::Agree);
    }

    /// The freshness and skew windows, as a table around each edge and then
    /// over many pseudo-random ages, against a model written separately: a
    /// pair is stale unless both ages are in `0..=AGE`, and otherwise too far
    /// apart unless the two receive times differ by at most `SKEW`. Agreeing
    /// values are used throughout, so only time decides (#346).
    #[test]
    fn regression_346_the_age_and_skew_windows_are_exact_at_every_edge() {
        const AGE: i64 = 5_000_000_000;
        const SK: i64 = 2_000_000_000;
        let now = UtcNanos::from_unix_nanos(1_800_000_000_000_000_000);
        let model = |age_a: i64, age_b: i64| {
            let fresh = |g: i64| (0..=AGE).contains(&g);
            if !fresh(age_a) || !fresh(age_b) {
                Agreement::NotComparable(NotComparable::Stale)
            } else if (age_a - age_b).abs() > SK {
                Agreement::NotComparable(NotComparable::TooFarApartInTime)
            } else {
                Agreement::Agree
            }
        };
        let run = |age_a: i64, age_b: i64| {
            corroborate_fresh(
                &obs("a/x", "5.0", Some("V"), now.as_unix_nanos() - age_a),
                &obs("b/x", "5.0", Some("V"), now.as_unix_nanos() - age_b),
                TOL,
                SK as u64,
                now,
                AGE as u64,
            )
            .agreement
        };
        // Both sides of every edge: the future, zero, the age limit, and the
        // skew limit measured from each.
        let edges = [
            -SK - 1,
            -1,
            0,
            1,
            SK - 1,
            SK,
            SK + 1,
            AGE - SK - 1,
            AGE - SK,
            AGE - 1,
            AGE,
            AGE + 1,
            AGE + SK,
        ];
        // Literal expectations, written out by hand and not derived from the
        // model: (age of a, age of b, verdict) with the windows above (age
        // 5 s, skew 2 s, times in nanoseconds).
        use NotComparable::{Stale, TooFarApartInTime};
        let nc = Agreement::NotComparable;
        let literals = [
            (0, 0, Agreement::Agree),
            (5_000_000_000, 5_000_000_000, Agreement::Agree),
            (5_000_000_001, 5_000_000_001, nc(Stale)),
            (0, 5_000_000_000, nc(TooFarApartInTime)),
            (3_000_000_000, 5_000_000_000, Agreement::Agree),
            (3_000_000_000, 5_000_000_001, nc(Stale)),
            (2_999_999_999, 5_000_000_000, nc(TooFarApartInTime)),
            (0, 2_000_000_000, Agreement::Agree),
            (0, 2_000_000_001, nc(TooFarApartInTime)),
            (-1, 0, nc(Stale)),
            (0, -1, nc(Stale)),
            (-1, -1, nc(Stale)),
        ];
        for (a, b, want) in literals {
            assert_eq!(run(a, b), want, "literal: ages {a} and {b}");
        }
        let mut agreed = 0;
        for &a in &edges {
            for &b in &edges {
                assert_eq!(run(a, b), model(a, b), "ages {a} and {b}");
                agreed += usize::from(model(a, b) == Agreement::Agree);
            }
        }
        assert!(agreed > 20, "the table must include pairs that agree");
        // A fixed-seed generator over a range wider than all the windows.
        let mut x: u64 = 0x2545_f491_4f6c_dd1d;
        let mut next = || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            i64::try_from(x % (2 * AGE as u64)).unwrap() - AGE / 2
        };
        for _ in 0..20_000 {
            let (a, b) = (next(), next());
            assert_eq!(run(a, b), model(a, b), "ages {a} and {b}");
        }
    }

    /// A reading from one instrument cannot be rescued by being fresh: the
    /// freshness check does not stand in for the other instrument (#346).
    #[test]
    fn regression_346_freshness_never_replaces_a_second_instrument() {
        let now = UtcNanos::from_unix_nanos(100_000_000_000);
        let at = now.as_unix_nanos();
        let c = corroborate_fresh(
            &obs("a/x", "5.0", Some("V"), at),
            &obs("A/y", "5.0", Some("V"), at),
            TOL,
            SKEW,
            now,
            5_000_000_000,
        );
        assert_eq!(
            c.agreement,
            Agreement::NotComparable(NotComparable::SameInstrument)
        );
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
