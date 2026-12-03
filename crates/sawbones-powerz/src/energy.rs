//! Charge and energy from samples, in integer arithmetic.
//!
//! Pure: no clock, no I/O, no floats, no panics. Feed it
//! (time, voltage, current) samples in time order and read typed totals back.
//!
//! ## Units
//!
//! | Input | Unit |
//! | --- | --- |
//! | time | nanoseconds, any fixed origin |
//! | voltage | millivolts |
//! | current | milliamps, signed |
//!
//! | Total | Unit | Why |
//! | --- | --- | --- |
//! | charge | picocoulombs (pC) | mA x ns = 1e-3 A x 1e-9 s = 1e-12 C |
//! | energy | femtojoules (fJ) | mV x mA x ns = 1e-3 V x 1e-3 A x 1e-9 s = 1e-15 J |
//!
//! So 1 A at 5 V for 1 s is 1e12 pC (1 C) and 5e15 fJ (5 J).
//!
//! ## Method
//!
//! The trapezoid rule on the current, and on the power `v * i` made from
//! each sample's own voltage and current. Current flowing in (positive) goes
//! to the import totals and current flowing back (negative) goes to the
//! export totals, both kept as non-negative magnitudes. When the current
//! changes sign between two samples the interval is split where the current
//! line crosses zero (linear interpolation, the crossing time rounded down
//! to a whole nanosecond), and each part goes to its own side. Power is
//! zero at that crossing whatever the voltage there, so no voltage is
//! interpolated.
//!
//! Arithmetic is `i128` and saturating. If a total would overflow it stops at
//! its maximum and [`EnergyTotals::saturated`] latches. Each total is kept
//! doubled internally and halved on read, so the trapezoid's one half never
//! loses a unit per interval; the halving rounds toward zero once, at read.

/// One sample.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sample {
    /// When the sample was taken, in nanoseconds from a fixed origin.
    pub time_ns: i64,
    /// Voltage in millivolts. Must not be negative.
    pub millivolts: i64,
    /// Current in milliamps. Negative means power flowing backwards.
    pub milliamps: i64,
}

/// Why a sample was refused. A refused sample changes nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum IntegratorError {
    /// The sample is earlier than the previous accepted one.
    #[error("sample time {got_ns} ns is before the previous sample at {last_ns} ns")]
    TimeWentBackwards {
        /// Time of the previous accepted sample.
        last_ns: i64,
        /// Time of the refused sample.
        got_ns: i64,
    },
    /// The sample's voltage is negative. Power sign follows current sign
    /// here, so a negative voltage cannot be integrated honestly.
    #[error("sample voltage {millivolts} mV is negative")]
    NegativeVoltage {
        /// The refused voltage.
        millivolts: i64,
    },
}

/// The running totals, as typed numbers (not observations).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EnergyTotals {
    /// Charge carried by positive current, in picocoulombs.
    pub import_charge_pc: i128,
    /// Charge carried by negative current, as a positive magnitude, in
    /// picocoulombs.
    pub export_charge_pc: i128,
    /// Energy moved while current was positive, in femtojoules.
    pub import_energy_fj: i128,
    /// Energy moved while current was negative, as a positive magnitude, in
    /// femtojoules.
    pub export_energy_fj: i128,
    /// Whether any total hit the `i128` limit and stopped counting. Latched
    /// until [`EnergyIntegrator::reset`].
    pub saturated: bool,
    /// Samples accepted since the last reset.
    pub samples: u64,
    /// Intervals skipped because they were longer than the configured
    /// maximum gap.
    pub gaps: u64,
}

impl EnergyTotals {
    /// Import minus export charge, in picocoulombs, saturating.
    pub fn net_charge_pc(&self) -> i128 {
        self.import_charge_pc.saturating_sub(self.export_charge_pc)
    }

    /// Import minus export energy, in femtojoules, saturating.
    pub fn net_energy_fj(&self) -> i128 {
        self.import_energy_fj.saturating_sub(self.export_energy_fj)
    }
}

/// Integrates (time, voltage, current) samples into charge and energy.
#[derive(Debug, Clone)]
pub struct EnergyIntegrator {
    last: Option<Sample>,
    max_gap_ns: Option<u64>,
    // Doubled accumulators: see the module docs.
    import_q2: i128,
    export_q2: i128,
    import_e2: i128,
    export_e2: i128,
    saturated: bool,
    samples: u64,
    gaps: u64,
}

impl Default for EnergyIntegrator {
    fn default() -> Self {
        Self::new()
    }
}

impl EnergyIntegrator {
    /// An empty integrator with no gap limit.
    pub const fn new() -> Self {
        Self {
            last: None,
            max_gap_ns: None,
            import_q2: 0,
            export_q2: 0,
            import_e2: 0,
            export_e2: 0,
            saturated: false,
            samples: 0,
            gaps: 0,
        }
    }

    /// An empty integrator that does not integrate across an interval longer
    /// than `max_gap_ns`: the meter was not being read, so nothing is known
    /// about what flowed. Such an interval adds nothing, counts in
    /// [`EnergyTotals::gaps`], and the new sample becomes the baseline.
    pub const fn with_max_gap_ns(max_gap_ns: u64) -> Self {
        let mut integrator = Self::new();
        integrator.max_gap_ns = Some(max_gap_ns);
        integrator
    }

    /// Clears the totals, the counters, the saturation flag and the baseline
    /// sample. The gap limit is kept. Never happens by itself.
    pub fn reset(&mut self) {
        *self = Self {
            max_gap_ns: self.max_gap_ns,
            ..Self::new()
        };
    }

    /// Adds one sample.
    ///
    /// The first sample after a reset only sets the baseline. A sample at the
    /// same time as the previous one adds nothing and replaces it as the
    /// baseline. A sample earlier than the previous one, or with a negative
    /// voltage, is refused and leaves everything as it was.
    pub fn push(&mut self, sample: Sample) -> Result<(), IntegratorError> {
        if sample.millivolts < 0 {
            return Err(IntegratorError::NegativeVoltage {
                millivolts: sample.millivolts,
            });
        }
        if let Some(prev) = self.last {
            if sample.time_ns < prev.time_ns {
                return Err(IntegratorError::TimeWentBackwards {
                    last_ns: prev.time_ns,
                    got_ns: sample.time_ns,
                });
            }
            // Cannot overflow in i128 and is never negative here.
            let dt = (i128::from(sample.time_ns) - i128::from(prev.time_ns)).unsigned_abs();
            if self.max_gap_ns.is_some_and(|max| dt > u128::from(max)) {
                self.gaps = self.gaps.saturating_add(1);
            } else {
                self.integrate(prev, sample, dt);
            }
        }
        self.last = Some(sample);
        self.samples = self.samples.saturating_add(1);
        Ok(())
    }

    /// The totals so far.
    pub fn totals(&self) -> EnergyTotals {
        EnergyTotals {
            import_charge_pc: self.import_q2 / 2,
            export_charge_pc: self.export_q2 / 2,
            import_energy_fj: self.import_e2 / 2,
            export_energy_fj: self.export_e2 / 2,
            saturated: self.saturated,
            samples: self.samples,
            gaps: self.gaps,
        }
    }

    /// The last accepted sample, if any.
    pub fn last_sample(&self) -> Option<Sample> {
        self.last
    }

    fn integrate(&mut self, a: Sample, b: Sample, dt: u128) {
        let (i0, i1) = (i128::from(a.milliamps), i128::from(b.milliamps));
        let (p0, p1) = (i128::from(a.millivolts) * i0, i128::from(b.millivolts) * i1);
        if i0 >= 0 && i1 >= 0 {
            self.add(Side::Import, i0, i1, p0, p1, dt);
        } else if i0 <= 0 && i1 <= 0 {
            self.add(Side::Export, -i0, -i1, -p0, -p1, dt);
        } else {
            // The current changes sign: split where the line crosses zero.
            let (ma, mb) = (i0.unsigned_abs(), i1.unsigned_abs());
            // dt < 2^64 and ma <= 2^63, so the product fits in u128.
            let t_cross = dt * ma / (ma + mb);
            let (first, second) = if i0 > 0 {
                (Side::Import, Side::Export)
            } else {
                (Side::Export, Side::Import)
            };
            self.add(first, i0.abs(), 0, p0.abs(), 0, t_cross);
            self.add(second, 0, i1.abs(), 0, p1.abs(), dt - t_cross);
        }
    }

    /// Adds one same-sign trapezoid with non-negative end values.
    fn add(&mut self, side: Side, i0: i128, i1: i128, p0: i128, p1: i128, len: u128) {
        // len < 2^64 so it fits in i128.
        let len = i128::try_from(len).unwrap_or(i128::MAX);
        let q = self.mul(i0.saturating_add(i1), len);
        let e = self.mul(p0.saturating_add(p1), len);
        let (q_acc, e_acc) = match side {
            Side::Import => (self.import_q2, self.import_e2),
            Side::Export => (self.export_q2, self.export_e2),
        };
        let (q_new, e_new) = (self.add_sat(q_acc, q), self.add_sat(e_acc, e));
        match side {
            Side::Import => {
                self.import_q2 = q_new;
                self.import_e2 = e_new;
            }
            Side::Export => {
                self.export_q2 = q_new;
                self.export_e2 = e_new;
            }
        }
    }

    fn mul(&mut self, a: i128, b: i128) -> i128 {
        a.checked_mul(b).unwrap_or_else(|| {
            self.saturated = true;
            i128::MAX
        })
    }

    fn add_sat(&mut self, a: i128, b: i128) -> i128 {
        a.checked_add(b).unwrap_or_else(|| {
            self.saturated = true;
            i128::MAX
        })
    }
}

#[derive(Clone, Copy)]
enum Side {
    Import,
    Export,
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: i64 = 1_000_000_000;

    fn s(time_ns: i64, millivolts: i64, milliamps: i64) -> Sample {
        Sample {
            time_ns,
            millivolts,
            milliamps,
        }
    }

    fn run(samples: &[Sample]) -> EnergyTotals {
        let mut e = EnergyIntegrator::new();
        for x in samples {
            e.push(*x).unwrap();
        }
        e.totals()
    }

    #[test]
    fn a_new_integrator_is_all_zero() {
        let t = EnergyIntegrator::new().totals();
        assert_eq!(
            (
                t.import_charge_pc,
                t.export_charge_pc,
                t.import_energy_fj,
                t.export_energy_fj
            ),
            (0, 0, 0, 0)
        );
        assert_eq!((t.samples, t.gaps, t.saturated), (0, 0, false));
    }

    #[test]
    fn one_sample_only_sets_the_baseline() {
        let t = run(&[s(5 * S, 5000, 1000)]);
        assert_eq!(t.import_charge_pc, 0);
        assert_eq!(t.samples, 1);
    }

    #[test]
    fn constant_one_amp_at_five_volts_for_one_second() {
        // 1000 mA x 1e9 ns = 1e12 pC; 5000 mV x 1000 mA x 1e9 ns = 5e15 fJ.
        let t = run(&[s(0, 5000, 1000), s(S, 5000, 1000)]);
        assert_eq!(t.import_charge_pc, 1_000_000_000_000);
        assert_eq!(t.import_energy_fj, 5_000_000_000_000_000);
        assert_eq!((t.export_charge_pc, t.export_energy_fj), (0, 0));
    }

    #[test]
    fn a_ramp_uses_the_trapezoid_rule() {
        // Current 0 -> 2000 mA over 2 s, 5000 mV: mean 1000 mA for 2 s.
        // Charge 1000 * 2e9 = 2e12 pC. Power 0 -> 10 W, mean 5 W for 2 s.
        let t = run(&[s(0, 5000, 0), s(2 * S, 5000, 2000)]);
        assert_eq!(t.import_charge_pc, 2_000_000_000_000);
        assert_eq!(t.import_energy_fj, 10_000_000_000_000_000);
    }

    #[test]
    fn voltage_changes_are_taken_at_each_end_of_the_interval() {
        // 1000 mA, voltage 4000 -> 6000 mV over 1 s: mean power 5 W, 5 J.
        let t = run(&[s(0, 4000, 1000), s(S, 6000, 1000)]);
        assert_eq!(t.import_energy_fj, 5_000_000_000_000_000);
    }

    #[test]
    fn three_samples_add_two_intervals() {
        let t = run(&[s(0, 1000, 100), s(S, 1000, 100), s(3 * S, 1000, 300)]);
        // First: 100 mA x 1e9 = 1e11. Second: mean 200 mA x 2e9 = 4e11.
        assert_eq!(t.import_charge_pc, 500_000_000_000);
        // 1 V: first 1e14 fJ-equivalent: 1000*100*1e9 = 1e14; second: mean
        // power (1000*100 + 1000*300)/2 = 200000 x 2e9 = 4e14.
        assert_eq!(t.import_energy_fj, 500_000_000_000_000);
        assert_eq!(t.samples, 3);
    }

    #[test]
    fn negative_current_goes_to_export_as_a_positive_magnitude() {
        let t = run(&[s(0, 5000, -500), s(S, 5000, -500)]);
        assert_eq!(t.export_charge_pc, 500_000_000_000);
        assert_eq!(t.export_energy_fj, 2_500_000_000_000_000);
        assert_eq!((t.import_charge_pc, t.import_energy_fj), (0, 0));
        assert_eq!(t.net_charge_pc(), -500_000_000_000);
        assert_eq!(t.net_energy_fj(), -2_500_000_000_000_000);
    }

    #[test]
    fn a_zero_crossing_splits_the_interval_at_the_crossing() {
        // +1000 mA to -1000 mA over 2 s crosses at 1 s. Each half is a
        // triangle: 0.5 x 1000 mA x 1 s = 5e11 pC.
        let t = run(&[s(0, 5000, 1000), s(2 * S, 5000, -1000)]);
        assert_eq!(t.import_charge_pc, 500_000_000_000);
        assert_eq!(t.export_charge_pc, 500_000_000_000);
        // Power 5 W falling to 0, 1 s: 2.5 J each way.
        assert_eq!(t.import_energy_fj, 2_500_000_000_000_000);
        assert_eq!(t.export_energy_fj, 2_500_000_000_000_000);
        assert_eq!(t.net_charge_pc(), 0);
    }

    #[test]
    fn an_uneven_crossing_and_a_negative_to_positive_crossing() {
        // +300 to -100 mA over 4 s: crosses at 3 s. Import 0.5 x 300 x 3e9 =
        // 4.5e11 pC; export 0.5 x 100 x 1e9 = 5e10 pC.
        let t = run(&[s(0, 1000, 300), s(4 * S, 1000, -100)]);
        assert_eq!(t.import_charge_pc, 450_000_000_000);
        assert_eq!(t.export_charge_pc, 50_000_000_000);
        // Same line mirrored: -300 to +100.
        let m = run(&[s(0, 1000, -300), s(4 * S, 1000, 100)]);
        assert_eq!(m.export_charge_pc, 450_000_000_000);
        assert_eq!(m.import_charge_pc, 50_000_000_000);
    }

    #[test]
    fn the_crossing_time_rounds_down_to_a_whole_nanosecond() {
        // +1 to -2 mA over 10 ns: crossing at 10 x 1 / 3 = 3 ns (rounded
        // down). Import 0.5 x 1 x 3 = 1.5 -> doubled 3 -> halved 1 (toward
        // zero). Export 0.5 x 2 x 7 = 7.
        let t = run(&[s(0, 1000, 1), s(10, 1000, -2)]);
        assert_eq!(t.import_charge_pc, 1);
        assert_eq!(t.export_charge_pc, 7);
    }

    #[test]
    fn a_touch_of_zero_current_is_not_a_crossing() {
        // +100 then 0 then -100: two same-side triangles, no split needed.
        let t = run(&[s(0, 1000, 100), s(S, 1000, 0), s(2 * S, 1000, -100)]);
        assert_eq!(t.import_charge_pc, 50_000_000_000);
        assert_eq!(t.export_charge_pc, 50_000_000_000);
    }

    #[test]
    fn zero_current_adds_nothing() {
        let t = run(&[s(0, 5000, 0), s(S, 5000, 0)]);
        assert_eq!(
            (
                t.import_charge_pc,
                t.export_charge_pc,
                t.import_energy_fj,
                t.export_energy_fj
            ),
            (0, 0, 0, 0)
        );
    }

    #[test]
    fn the_half_of_the_trapezoid_is_not_lost_per_interval() {
        // 1 mA, 1 mV, 1 ns steps: each interval is exactly 1 unit.
        let mut e = EnergyIntegrator::new();
        for k in 0..=10 {
            e.push(s(k, 1, 1)).unwrap();
        }
        assert_eq!(e.totals().import_charge_pc, 10);
        assert_eq!(e.totals().import_energy_fj, 10);
        // Odd doubled totals halve toward zero once, at read.
        let t = run(&[s(0, 1, 1), s(1, 1, 0)]);
        assert_eq!(t.import_charge_pc, 0); // 0.5 -> 0
    }

    #[test]
    fn time_going_backwards_is_refused_and_changes_nothing() {
        let mut e = EnergyIntegrator::new();
        e.push(s(10 * S, 5000, 1000)).unwrap();
        let before = e.totals();
        assert_eq!(
            e.push(s(10 * S - 1, 5000, 1000)),
            Err(IntegratorError::TimeWentBackwards {
                last_ns: 10 * S,
                got_ns: 10 * S - 1
            })
        );
        assert_eq!(e.totals(), before);
        assert_eq!(e.last_sample(), Some(s(10 * S, 5000, 1000)));
        // The next in-order sample still integrates from the old baseline.
        e.push(s(11 * S, 5000, 1000)).unwrap();
        assert_eq!(e.totals().import_charge_pc, 1_000_000_000_000);
    }

    #[test]
    fn equal_time_adds_nothing_and_replaces_the_baseline() {
        let mut e = EnergyIntegrator::new();
        e.push(s(0, 5000, 1000)).unwrap();
        e.push(s(0, 5000, 3000)).unwrap();
        assert_eq!(e.totals().import_charge_pc, 0);
        e.push(s(S, 5000, 3000)).unwrap();
        assert_eq!(e.totals().import_charge_pc, 3_000_000_000_000);
    }

    #[test]
    fn a_negative_voltage_is_refused_and_changes_nothing() {
        let mut e = EnergyIntegrator::new();
        e.push(s(0, 5000, 1000)).unwrap();
        assert_eq!(
            e.push(s(S, -1, 1000)),
            Err(IntegratorError::NegativeVoltage { millivolts: -1 })
        );
        assert_eq!(e.totals().samples, 1);
        assert_eq!(e.last_sample(), Some(s(0, 5000, 1000)));
        e.push(s(S, 0, 1000)).unwrap(); // zero volts is allowed
    }

    #[test]
    fn reset_clears_everything_but_keeps_the_gap_limit() {
        let mut e = EnergyIntegrator::with_max_gap_ns(2 * S as u64);
        e.push(s(0, 5000, 1000)).unwrap();
        e.push(s(S, 5000, 1000)).unwrap();
        e.push(s(100 * S, 5000, 1000)).unwrap();
        assert!(e.totals().import_charge_pc > 0);
        assert_eq!(e.totals().gaps, 1);
        e.reset();
        let t = e.totals();
        assert_eq!(
            (t.import_charge_pc, t.samples, t.gaps, t.saturated),
            (0, 0, 0, false)
        );
        assert_eq!(e.last_sample(), None);
        // Time may start over from any origin after a reset.
        e.push(s(-5 * S, 5000, 1000)).unwrap();
        e.push(s(-4 * S, 5000, 1000)).unwrap();
        assert_eq!(e.totals().import_charge_pc, 1_000_000_000_000);
        e.push(s(50 * S, 5000, 1000)).unwrap();
        assert_eq!(e.totals().gaps, 1, "the gap limit survived the reset");
    }

    #[test]
    fn a_gap_longer_than_the_limit_is_skipped_but_exactly_the_limit_is_not() {
        let mut e = EnergyIntegrator::with_max_gap_ns(1000);
        e.push(s(0, 1000, 1000)).unwrap();
        e.push(s(1000, 1000, 1000)).unwrap(); // exactly the limit: integrated
        assert_eq!(e.totals().gaps, 0);
        assert_eq!(e.totals().import_charge_pc, 1000 * 1000);
        e.push(s(2001, 1000, 1000)).unwrap(); // 1001 ns: skipped
        assert_eq!(e.totals().gaps, 1);
        assert_eq!(e.totals().import_charge_pc, 1000 * 1000);
        e.push(s(3001, 1000, 1000)).unwrap(); // baseline moved: integrated
        assert_eq!(e.totals().import_charge_pc, 2 * 1000 * 1000);
    }

    #[test]
    fn extreme_inputs_saturate_and_never_panic() {
        let mut e = EnergyIntegrator::new();
        e.push(s(i64::MIN, i64::MAX, i64::MAX)).unwrap();
        e.push(s(i64::MAX, i64::MAX, i64::MAX)).unwrap();
        let t = e.totals();
        assert!(t.saturated);
        // Both totals overflow here, so both stop at the limit (halved on read).
        assert_eq!(t.import_energy_fj, i128::MAX / 2);
        assert_eq!(t.import_charge_pc, i128::MAX / 2);
        // Keeps accepting samples afterwards.
        e.push(s(i64::MAX, 0, i64::MIN)).unwrap();
        assert!(e.totals().saturated, "the flag latches");
    }

    #[test]
    fn the_most_negative_current_does_not_overflow() {
        let t = run(&[s(0, 1, i64::MIN), s(1, 1, i64::MIN)]);
        assert_eq!(t.export_charge_pc, i128::from(i64::MIN).abs());
        assert!(!t.saturated);
        // Crossing with the extreme on either end.
        let c = run(&[s(0, 1, i64::MIN), s(S, 1, i64::MAX)]);
        assert!(c.export_charge_pc > 0 && c.import_charge_pc > 0);
        assert!(c.export_charge_pc > c.import_charge_pc);
    }

    #[test]
    fn extreme_time_span_has_a_well_defined_interval() {
        let t = run(&[s(i64::MIN, 0, 1), s(i64::MAX, 0, 1)]);
        // 1 mA x (2^64 - 1) ns
        assert_eq!(t.import_charge_pc, i128::from(u64::MAX));
        assert!(!t.saturated);
    }
}
