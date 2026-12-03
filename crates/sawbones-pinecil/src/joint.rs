//! A pure detector for a solder joint being made.
//!
//! A joint shows up on the iron as a power surge (the PID pushes harder to
//! replace the heat the joint soaks up) together with the tip temperature
//! dipping below where it was, then recovering. [`JointWatch`] is fed one
//! [`JointSample`] at a time and reports a [`JointReport`] when a joint
//! ends. It reads no clock, keeps no floats and does no I/O.
//!
//! How it decides:
//!
//! 1. While idle it tracks a baseline power: an integer moving average,
//!    `baseline += (watts - baseline) / 8`, updated only on samples that are
//!    not part of a surge.
//! 2. A surge starts when power reaches `baseline + surge_rise_w_x10`. The
//!    highest tip temperature seen from the last idle sample onward is the
//!    reference. Heating up from cold is a surge too, but the tip rises, so
//!    it never dips and is never called a joint.
//! 3. The surge becomes a joint when the tip is `dip_c` below the
//!    reference (a drop from the running peak, so a rising tip never
//!    counts). The joint's start time is the first surge sample.
//! 4. A surge that ends (power back under half the rise) without a dip is
//!    dropped as noise. So is one that outlasts `max_duration_ms` with no
//!    dip.
//! 5. A joint ends when the tip is back within `recovery_band_c` of the
//!    lower of the setpoint at the start and the reference, or at
//!    `max_duration_ms`, which reports it as not recovered.
//!
//! The power input is the iron's *estimated watts*, a smoothed average, so
//! a surge is stretched and delayed by about a second on the real iron (see
//! the `bulk` module notes). All thresholds are guesses written before the
//! iron arrived.

use sawbones_reading::UtcNanos;

use crate::BulkData;

/// Tunable limits. The defaults are **to tune on the real iron**.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JointThresholds {
    /// Power above the idle baseline that starts a surge, in tenths of a
    /// watt. Default 150 (15.0 W): a joint on a tinned pad asks for far more
    /// than an iron holding temperature, but how much is to tune.
    pub surge_rise_w_x10: u32,
    /// Tip temperature fall below the reference that makes a surge a joint,
    /// in degrees C. Default 15. Must be larger than `recovery_band_c`.
    pub dip_c: u32,
    /// How close to the target counts as recovered, in degrees C. Default 5.
    pub recovery_band_c: u32,
    /// Longest a surge or joint may run before it is dropped or reported as
    /// not recovered, in milliseconds. Default 30 000.
    pub max_duration_ms: u64,
}

impl Default for JointThresholds {
    fn default() -> Self {
        Self {
            surge_rise_w_x10: 150,
            dip_c: 15,
            recovery_band_c: 5,
            max_duration_ms: 30_000,
        }
    }
}

/// Why a set of thresholds was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ThresholdError {
    /// `surge_rise_w_x10` was zero: every sample would be a surge.
    #[error("surge rise must be above zero")]
    ZeroSurge,
    /// `dip_c` was not larger than `recovery_band_c`: a joint would count as
    /// recovered the moment it began.
    #[error("dip must be larger than the recovery band")]
    DipNotAboveBand,
    /// `max_duration_ms` was zero.
    #[error("maximum duration must be above zero")]
    ZeroDuration,
}

/// One observation of the iron. Build it from a decoded bulk read with
/// [`JointSample::from_bulk`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JointSample {
    /// When the sample was received.
    pub at: UtcNanos,
    /// Tip temperature, whole degrees C.
    pub tip_c: u32,
    /// Setpoint, whole degrees C.
    pub setpoint_c: u32,
    /// Estimated power, tenths of a watt.
    pub watts_x10: u32,
}

impl JointSample {
    /// The sample a bulk read gives at time `at`.
    pub const fn from_bulk(at: UtcNanos, data: &BulkData) -> Self {
        Self {
            at,
            tip_c: data.tip_temp_c,
            setpoint_c: data.setpoint_c,
            watts_x10: data.est_watts_x10,
        }
    }
}

/// Whether the tip came back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JointOutcome {
    /// The tip got back within the recovery band.
    Recovered,
    /// `max_duration_ms` passed first.
    NotRecovered,
}

/// A finished joint.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JointReport {
    /// First sample of the power surge.
    pub started_at: UtcNanos,
    /// From `started_at` to the sample that ended the joint, in milliseconds.
    pub duration_ms: u64,
    /// Lowest tip temperature seen, degrees C.
    pub min_tip_c: u32,
    /// When the lowest tip temperature was seen.
    pub min_tip_at: UtcNanos,
    /// From the lowest point to recovery, in milliseconds. `None` when not
    /// recovered.
    pub recovery_ms: Option<u64>,
    /// Highest estimated power during the joint, tenths of a watt.
    pub peak_watts_x10: u32,
    /// Whether the tip recovered.
    pub outcome: JointOutcome,
}

/// Why a sample was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum WatchError {
    /// The sample is earlier than the previous one. The detector dropped
    /// any joint in progress and starts again from the next sample.
    #[error("sample time went backwards")]
    TimeWentBackwards,
}

#[derive(Debug, Clone, Copy)]
enum State {
    /// No baseline yet.
    Empty,
    Idle {
        last_tip: u32,
    },
    Surge {
        started_at: UtcNanos,
        reference_tip: u32,
        setpoint_c: u32,
        peak_watts: u32,
    },
    Joint {
        started_at: UtcNanos,
        target: u32,
        min_tip: u32,
        min_at: UtcNanos,
        peak_watts: u32,
    },
}

/// The joint detector. See the module docs.
#[derive(Debug, Clone)]
pub struct JointWatch {
    thresholds: JointThresholds,
    state: State,
    baseline_w_x10: u32,
    last_at: Option<UtcNanos>,
}

fn millis_between(later: UtcNanos, earlier: UtcNanos) -> u64 {
    u64::try_from(later.nanos_since(earlier) / 1_000_000).unwrap_or(0)
}

impl JointWatch {
    /// A detector with the given thresholds.
    pub fn new(thresholds: JointThresholds) -> Result<Self, ThresholdError> {
        if thresholds.surge_rise_w_x10 == 0 {
            return Err(ThresholdError::ZeroSurge);
        }
        if thresholds.dip_c <= thresholds.recovery_band_c {
            return Err(ThresholdError::DipNotAboveBand);
        }
        if thresholds.max_duration_ms == 0 {
            return Err(ThresholdError::ZeroDuration);
        }
        Ok(Self {
            thresholds,
            state: State::Empty,
            baseline_w_x10: 0,
            last_at: None,
        })
    }

    /// The idle power baseline the detector is using, tenths of a watt.
    pub fn baseline_w_x10(&self) -> u32 {
        self.baseline_w_x10
    }

    /// Whether a joint (a surge with a confirmed dip) is in progress.
    pub fn in_joint(&self) -> bool {
        matches!(self.state, State::Joint { .. })
    }

    /// The state after a surge sample: a joint if the tip is already
    /// `dip_c` below the reference, otherwise still a surge.
    fn surge_or_joint(
        &self,
        started_at: UtcNanos,
        reference_tip: u32,
        setpoint_c: u32,
        peak_watts: u32,
        s: &JointSample,
    ) -> State {
        let t = self.thresholds;
        if reference_tip.saturating_sub(s.tip_c) >= t.dip_c {
            State::Joint {
                started_at,
                target: setpoint_c
                    .min(reference_tip)
                    .saturating_sub(t.recovery_band_c),
                min_tip: s.tip_c,
                min_at: s.at,
                peak_watts,
            }
        } else {
            State::Surge {
                started_at,
                reference_tip,
                setpoint_c,
                peak_watts,
            }
        }
    }

    fn update_baseline(&mut self, watts: u32) {
        let b = i64::from(self.baseline_w_x10);
        let diff = i64::from(watts) - b;
        // A step of one unit at least, so the average reaches the value
        // instead of stalling a few units short of it.
        let step = match diff / 8 {
            0 => diff.signum(),
            n => n,
        };
        let next = b + step;
        self.baseline_w_x10 = u32::try_from(next).unwrap_or(0);
    }

    /// Feeds one sample. Returns a report when a joint has just ended.
    ///
    /// A sample with the same time as the previous one is ignored. A sample
    /// earlier than the previous one is an error and resets the detector
    /// (any joint in progress is dropped, and the baseline is learnt again).
    pub fn observe(&mut self, s: JointSample) -> Result<Option<JointReport>, WatchError> {
        if let Some(last) = self.last_at {
            if s.at < last {
                self.state = State::Empty;
                self.baseline_w_x10 = 0;
                self.last_at = None;
                return Err(WatchError::TimeWentBackwards);
            }
            if s.at == last {
                return Ok(None);
            }
        }
        self.last_at = Some(s.at);
        let t = self.thresholds;
        let surge_level = self.baseline_w_x10.saturating_add(t.surge_rise_w_x10);
        let release_level = self.baseline_w_x10.saturating_add(t.surge_rise_w_x10 / 2);

        match self.state {
            State::Empty => {
                self.baseline_w_x10 = s.watts_x10;
                self.state = State::Idle { last_tip: s.tip_c };
                Ok(None)
            }
            State::Idle { last_tip } => {
                if s.watts_x10 >= surge_level {
                    self.state = self.surge_or_joint(
                        s.at,
                        last_tip.max(s.tip_c),
                        s.setpoint_c,
                        s.watts_x10,
                        &s,
                    );
                } else {
                    self.update_baseline(s.watts_x10);
                    self.state = State::Idle { last_tip: s.tip_c };
                }
                Ok(None)
            }
            State::Surge {
                started_at,
                reference_tip,
                setpoint_c,
                peak_watts,
            } => {
                // The reference is the highest tip temperature seen since
                // the last idle sample.
                let reference_tip = reference_tip.max(s.tip_c);
                let peak_watts = peak_watts.max(s.watts_x10);
                let next =
                    self.surge_or_joint(started_at, reference_tip, setpoint_c, peak_watts, &s);
                if matches!(next, State::Joint { .. }) {
                    self.state = next;
                    return Ok(None);
                }
                let too_long = millis_between(s.at, started_at) > t.max_duration_ms;
                if s.watts_x10 < release_level || too_long {
                    if too_long {
                        self.baseline_w_x10 = s.watts_x10;
                    }
                    self.state = State::Idle { last_tip: s.tip_c };
                } else {
                    self.state = next;
                }
                Ok(None)
            }
            State::Joint {
                started_at,
                target,
                mut min_tip,
                mut min_at,
                peak_watts,
            } => {
                let peak_watts = peak_watts.max(s.watts_x10);
                if s.tip_c < min_tip {
                    min_tip = s.tip_c;
                    min_at = s.at;
                }
                let duration_ms = millis_between(s.at, started_at);
                let recovered = s.tip_c >= target;
                if recovered || duration_ms > t.max_duration_ms {
                    self.state = State::Idle { last_tip: s.tip_c };
                    return Ok(Some(JointReport {
                        started_at,
                        duration_ms,
                        min_tip_c: min_tip,
                        min_tip_at: min_at,
                        recovery_ms: recovered.then(|| millis_between(s.at, min_at)),
                        peak_watts_x10: peak_watts,
                        outcome: if recovered {
                            JointOutcome::Recovered
                        } else {
                            JointOutcome::NotRecovered
                        },
                    }));
                }
                self.state = State::Joint {
                    started_at,
                    target,
                    min_tip,
                    min_at,
                    peak_watts,
                };
                Ok(None)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: i64 = 1_000_000;

    fn at(ms: i64) -> UtcNanos {
        UtcNanos::from_unix_nanos(10_000 * MS + ms * MS)
    }

    fn s(ms: i64, tip: u32, set: u32, w10: u32) -> JointSample {
        JointSample {
            at: at(ms),
            tip_c: tip,
            setpoint_c: set,
            watts_x10: w10,
        }
    }

    fn watch() -> JointWatch {
        JointWatch::new(JointThresholds::default()).unwrap()
    }

    /// Feeds `(tip, watts_x10)` samples every 100 ms from `start_ms` with
    /// setpoint 350. Returns the reports.
    fn feed(w: &mut JointWatch, start_ms: i64, trace: &[(u32, u32)]) -> Vec<JointReport> {
        let mut out = Vec::new();
        for (i, &(tip, watts)) in trace.iter().enumerate() {
            let t = start_ms + 100 * i as i64;
            if let Some(r) = w.observe(s(t, tip, 350, watts)).unwrap() {
                out.push(r);
            }
        }
        out
    }

    fn idle(n: usize) -> Vec<(u32, u32)> {
        vec![(350, 100); n]
    }

    /// One joint: surge to 40 W, tip falls to 320, then climbs back.
    fn joint_trace() -> Vec<(u32, u32)> {
        vec![
            (349, 400), // surge starts (index 0 of the joint)
            (340, 420),
            (330, 400),
            (320, 380), // minimum
            (325, 300),
            (335, 250),
            (345, 200), // within 5 C of 350: recovered
            (350, 100),
        ]
    }

    #[test]
    fn one_joint_is_reported_with_its_numbers() {
        let mut w = watch();
        assert!(feed(&mut w, 0, &idle(20)).is_empty());
        let start = 2000;
        let reports = feed(&mut w, start, &joint_trace());
        assert_eq!(reports.len(), 1);
        let r = reports[0];
        assert_eq!(r.started_at, at(start));
        assert_eq!(r.min_tip_c, 320);
        assert_eq!(r.min_tip_at, at(start + 300));
        // Recovery sample is index 6: 600 ms after the start.
        assert_eq!(r.duration_ms, 600);
        assert_eq!(r.recovery_ms, Some(300));
        assert_eq!(r.peak_watts_x10, 420);
        assert_eq!(r.outcome, JointOutcome::Recovered);
        assert!(!w.in_joint());
    }

    #[test]
    fn two_joints_are_two_reports() {
        let mut w = watch();
        let mut trace = idle(20);
        trace.extend(joint_trace());
        trace.extend(idle(10));
        trace.extend(joint_trace());
        trace.extend(idle(5));
        let reports = feed(&mut w, 0, &trace);
        assert_eq!(reports.len(), 2);
        assert!(reports[1].started_at > reports[0].started_at);
        assert_eq!(reports[1].min_tip_c, 320);
    }

    #[test]
    fn noise_below_the_thresholds_is_not_a_joint() {
        let mut w = watch();
        // Power wobbles by 10 W (under the 15 W rise); tip wobbles 10 C
        // (under the 15 C dip), both together.
        let trace: Vec<(u32, u32)> = (0..200)
            .map(|i| if i % 2 == 0 { (345, 190) } else { (355, 100) })
            .collect();
        assert!(feed(&mut w, 0, &trace).is_empty());
        assert!(!w.in_joint());
    }

    #[test]
    fn a_big_power_surge_without_a_dip_is_not_a_joint() {
        let mut w = watch();
        let mut trace = idle(20);
        trace.extend(vec![(350, 450); 10]);
        trace.extend(idle(10));
        assert!(feed(&mut w, 0, &trace).is_empty());
    }

    #[test]
    fn a_dip_without_a_surge_is_not_a_joint() {
        let mut w = watch();
        let mut trace = idle(20);
        trace.extend([(330, 100), (310, 100), (300, 100), (340, 100)]);
        trace.extend(idle(5));
        assert!(feed(&mut w, 0, &trace).is_empty());
    }

    #[test]
    fn heating_up_from_cold_is_not_a_joint() {
        let mut w = watch();
        let mut trace = vec![(25, 0); 5];
        for i in 0..30u32 {
            trace.push((25 + i * 11, 500));
        }
        trace.extend(vec![(350, 100); 10]);
        assert!(feed(&mut w, 0, &trace).is_empty());
    }

    #[test]
    fn a_joint_that_never_recovers_is_reported_as_not_recovered() {
        let mut w = JointWatch::new(JointThresholds {
            max_duration_ms: 1000,
            ..JointThresholds::default()
        })
        .unwrap();
        let mut trace = idle(10);
        trace.extend([(340, 400), (320, 400)]);
        trace.extend(vec![(300, 400); 20]);
        let reports = feed(&mut w, 0, &trace);
        assert_eq!(reports.len(), 1);
        let r = reports[0];
        assert_eq!(r.outcome, JointOutcome::NotRecovered);
        assert_eq!(r.recovery_ms, None);
        assert_eq!(r.min_tip_c, 300);
        assert!(r.duration_ms > 1000);
        assert!(!w.in_joint());
    }

    #[test]
    fn time_going_backwards_is_an_error_and_resets() {
        let mut w = watch();
        assert_eq!(w.observe(s(1000, 350, 350, 100)), Ok(None));
        assert_eq!(w.observe(s(1100, 340, 350, 400)), Ok(None));
        assert_eq!(w.observe(s(1200, 320, 350, 400)), Ok(None));
        assert!(w.in_joint());
        assert_eq!(
            w.observe(s(1150, 320, 350, 400)),
            Err(WatchError::TimeWentBackwards)
        );
        assert!(!w.in_joint());
        // Starts again cleanly, including from an earlier time.
        assert_eq!(w.observe(s(1000, 350, 350, 100)), Ok(None));
        assert_eq!(w.baseline_w_x10(), 100);
    }

    #[test]
    fn a_repeated_timestamp_is_ignored() {
        let mut w = watch();
        w.observe(s(1000, 350, 350, 100)).unwrap();
        assert_eq!(w.observe(s(1000, 100, 350, 999)), Ok(None));
        assert_eq!(w.baseline_w_x10(), 100);
        assert!(!w.in_joint());
    }

    #[test]
    fn the_baseline_follows_idle_power_but_not_a_surge() {
        let mut w = watch();
        feed(&mut w, 0, &vec![(350, 80); 40]);
        assert_eq!(w.baseline_w_x10(), 80);
        feed(&mut w, 4000, &vec![(350, 120); 80]);
        let b = w.baseline_w_x10();
        assert!((118..=120).contains(&b), "{b}");
        // A surge sample does not drag the baseline up.
        w.observe(s(20_000, 350, 350, 600)).unwrap();
        assert_eq!(w.baseline_w_x10(), b);
    }

    #[test]
    fn thresholds_must_make_sense() {
        let d = JointThresholds::default();
        assert_eq!(
            JointWatch::new(JointThresholds {
                surge_rise_w_x10: 0,
                ..d
            })
            .unwrap_err(),
            ThresholdError::ZeroSurge
        );
        assert_eq!(
            JointWatch::new(JointThresholds { dip_c: 5, ..d }).unwrap_err(),
            ThresholdError::DipNotAboveBand
        );
        assert_eq!(
            JointWatch::new(JointThresholds { dip_c: 4, ..d }).unwrap_err(),
            ThresholdError::DipNotAboveBand
        );
        assert_eq!(
            JointWatch::new(JointThresholds {
                max_duration_ms: 0,
                ..d
            })
            .unwrap_err(),
            ThresholdError::ZeroDuration
        );
        assert!(JointWatch::new(JointThresholds { dip_c: 6, ..d }).is_ok());
    }

    #[test]
    fn exact_threshold_boundaries() {
        // Power exactly baseline + 150 starts a surge; 149 does not.
        let mut w = watch();
        w.observe(s(0, 350, 350, 100)).unwrap();
        w.observe(s(100, 350, 350, 249)).unwrap();
        w.observe(s(200, 330, 350, 249)).unwrap();
        assert!(!w.in_joint());
        let mut w = watch();
        w.observe(s(0, 350, 350, 100)).unwrap();
        w.observe(s(100, 350, 350, 250)).unwrap();
        // Dip exactly 15 C below the reference confirms; 14 does not.
        w.observe(s(200, 336, 350, 250)).unwrap();
        assert!(!w.in_joint());
        w.observe(s(300, 335, 350, 250)).unwrap();
        assert!(w.in_joint());
    }

    #[test]
    fn a_joint_is_recovered_at_exactly_the_band_edge() {
        let mut w = watch();
        w.observe(s(0, 350, 350, 100)).unwrap();
        w.observe(s(100, 350, 350, 400)).unwrap();
        w.observe(s(200, 330, 350, 400)).unwrap();
        assert!(w.in_joint());
        assert_eq!(w.observe(s(300, 344, 350, 400)), Ok(None));
        let r = w.observe(s(400, 345, 350, 400)).unwrap().unwrap();
        assert_eq!(r.outcome, JointOutcome::Recovered);
        assert_eq!(r.min_tip_c, 330);
        assert_eq!(r.recovery_ms, Some(200));
    }

    #[test]
    fn the_sample_is_built_from_bulk_data() {
        let mut d = [0u8; 56];
        d[0..4].copy_from_slice(&321u32.to_le_bytes());
        d[4..8].copy_from_slice(&350u32.to_le_bytes());
        d[52..56].copy_from_slice(&77u32.to_le_bytes());
        let b = crate::parse_bulk(&d).unwrap();
        let sample = JointSample::from_bulk(at(5), &b);
        assert_eq!(sample, s(5, 321, 350, 77));
    }

    #[test]
    fn extreme_values_do_not_overflow() {
        let mut w = watch();
        w.observe(s(0, u32::MAX, u32::MAX, u32::MAX)).unwrap();
        w.observe(s(100, 0, 0, u32::MAX)).unwrap();
        w.observe(s(200, u32::MAX, u32::MAX, 0)).unwrap();
        w.observe(s(300, 0, 0, 0)).unwrap();
        let _ = w.baseline_w_x10();
    }
}
