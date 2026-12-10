//! Signal Filtering: an optional Kalman filter on the raw input.
//!
//! The filter runs on the input in its own units (mA), before the level /
//! percentage / volume conversion, so a calibration change never disturbs its
//! state. `raw_level_reading` stays the unfiltered sample.
//!
//! It is a scalar Kalman filter on a random-walk model. Each profile is a
//! settled time constant rather than a pair of variances, so it means the same
//! thing at any Polling Frequency: the process noise for a step is derived
//! from the time since the last sample to give that time constant.
//!
//! Nothing is carried across a restart. The first sample after boot seeds the
//! estimate, and while the filter is still uncertain it weights new samples
//! heavily (1/2, 1/3, …, a running average), so a device that only wakes for
//! a minute or two publishes the average of what it has seen rather than a
//! ramp from a stale value.
//!
//! The first few seconds of that average are still close to single samples,
//! so the caller holds back what it publishes for [`WARM_UP`] after the filter
//! (re)starts.

use std::time::{Duration, Instant};

use crate::config::SignalFiltering;

/// Measurement variance. Only its ratio to the process noise matters, and the
/// process noise is derived from it, so it is fixed at one.
const MEASUREMENT_VARIANCE: f64 = 1.0;

/// How long after the filter (re)starts its output is held back from the
/// level, percentage and volume tags. Short enough to publish well inside the
/// shortest wake of a device that sleeps.
pub const WARM_UP: Duration = Duration::from_secs(10);

impl SignalFiltering {
    /// Seconds for the settled filter to cover ~63% of a step change; `None`
    /// when filtering is off.
    pub fn time_constant_secs(self) -> Option<f64> {
        match self {
            SignalFiltering::Off => None,
            SignalFiltering::Light => Some(10.0),
            SignalFiltering::Medium => Some(60.0),
            SignalFiltering::Heavy => Some(300.0),
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct State {
    profile: SignalFiltering,
    estimate: f64,
    variance: f64,
    at: Instant,
    /// When the sample that seeded this estimate was taken.
    since: Instant,
}

/// The filter state for one input. Starts, and after [`reset`](Self::reset)
/// restarts, from the next sample.
#[derive(Debug, Clone, Default)]
pub struct SignalFilter {
    state: Option<State>,
}

impl SignalFilter {
    /// Forget the estimate: the next sample seeds a fresh one.
    pub fn reset(&mut self) {
        self.state = None;
    }

    /// True for [`WARM_UP`] after the sample that (re)started the filter: the
    /// estimate is still too few samples to publish. Never true with
    /// filtering off.
    pub fn warming_up(&self, now: Instant) -> bool {
        self.state
            .is_some_and(|s| now.saturating_duration_since(s.since) < WARM_UP)
    }

    /// Feed one good sample taken at `now`; returns the filtered value (the
    /// sample itself when filtering is off). A change of profile restarts the
    /// filter from this sample.
    pub fn update(&mut self, profile: SignalFiltering, sample: f64, now: Instant) -> f64 {
        let Some(tau) = profile.time_constant_secs() else {
            self.state = None;
            return sample;
        };
        if !sample.is_finite() {
            // Not a number to average: pass it through and keep it out of the
            // estimate, which it would otherwise poison for good.
            self.state = None;
            return sample;
        }
        let seed = State {
            profile,
            estimate: sample,
            variance: MEASUREMENT_VARIANCE,
            at: now,
            since: now,
        };
        let Some(prev) = self.state.filter(|s| s.profile == profile) else {
            self.state = Some(seed);
            return sample;
        };

        // The settled gain for this step length, and the process noise that
        // settles the filter at it.
        let dt = now.saturating_duration_since(prev.at).as_secs_f64();
        let settled_gain = 1.0 - (-dt / tau).exp();
        let process = settled_gain * settled_gain * MEASUREMENT_VARIANCE / (1.0 - settled_gain);
        if !process.is_finite() {
            // A gap so long the old estimate says nothing: start again.
            self.state = Some(seed);
            return sample;
        }

        let predicted = prev.variance + process;
        let gain = predicted / (predicted + MEASUREMENT_VARIANCE);
        let estimate = prev.estimate + gain * (sample - prev.estimate);
        self.state = Some(State {
            profile,
            estimate,
            variance: (1.0 - gain) * predicted,
            at: now,
            since: prev.since,
        });
        estimate
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    /// Feed `samples` one second apart; returns each output.
    fn run(profile: SignalFiltering, samples: &[f64]) -> Vec<f64> {
        run_every(profile, samples, 1.0)
    }

    fn run_every(profile: SignalFiltering, samples: &[f64], period: f64) -> Vec<f64> {
        let start = Instant::now();
        let mut filter = SignalFilter::default();
        samples
            .iter()
            .enumerate()
            .map(|(i, s)| {
                let at = start + Duration::from_secs_f64(i as f64 * period);
                filter.update(profile, *s, at)
            })
            .collect()
    }

    /// A step from 4 to 20 after settling at 4: how far each output has got.
    fn step_response(profile: SignalFiltering, period: f64, secs: f64) -> f64 {
        let settle = (3600.0 / period) as usize;
        let after = (secs / period).round() as usize;
        let mut samples = vec![4.0; settle];
        samples.extend(vec![20.0; after]);
        let out = run_every(profile, &samples, period);
        (out[out.len() - 1] - 4.0) / 16.0
    }

    #[test]
    fn off_passes_every_sample_through() {
        let samples = [12.0, 4.0, 20.0, 13.7];
        assert_eq!(run(SignalFiltering::Off, &samples), samples);
    }

    #[test]
    fn the_first_sample_seeds_the_estimate() {
        for profile in [
            SignalFiltering::Light,
            SignalFiltering::Medium,
            SignalFiltering::Heavy,
        ] {
            assert_eq!(run(profile, &[13.7])[0], 13.7);
        }
    }

    #[test]
    fn a_steady_input_is_unchanged() {
        let out = run(SignalFiltering::Heavy, &[12.0; 50]);
        assert!(out.iter().all(|v| (v - 12.0).abs() < 1e-12));
    }

    #[test]
    fn early_samples_are_a_running_average() {
        // A short wake on the slowest profile: the output is close to the mean
        // of the samples so far, not stuck near the first one.
        let samples = [12.0, 14.0, 13.0, 15.0, 11.0, 13.0];
        let out = run(SignalFiltering::Heavy, &samples);
        for (i, value) in out.iter().enumerate() {
            let mean = samples[..=i].iter().sum::<f64>() / (i + 1) as f64;
            assert!((value - mean).abs() < 0.05, "sample {i}: {value} vs {mean}");
        }
    }

    #[test]
    fn noise_is_reduced_more_by_heavier_profiles() {
        // Alternating +-0.5 around 12: the settled ripple.
        let samples: Vec<f64> = (0..2000)
            .map(|i| if i % 2 == 0 { 12.5 } else { 11.5 })
            .collect();
        let ripple = |profile| {
            let out = run(profile, &samples);
            let tail = &out[out.len() - 100..];
            tail.iter().cloned().fold(f64::MIN, f64::max)
                - tail.iter().cloned().fold(f64::MAX, f64::min)
        };
        let (light, medium, heavy) = (
            ripple(SignalFiltering::Light),
            ripple(SignalFiltering::Medium),
            ripple(SignalFiltering::Heavy),
        );
        assert!(light < 0.1, "{light}");
        assert!(medium < light / 4.0, "{medium} vs {light}");
        assert!(heavy < medium / 4.0, "{heavy} vs {medium}");
    }

    #[test]
    fn a_settled_filter_follows_a_step_at_its_time_constant() {
        for profile in [
            SignalFiltering::Light,
            SignalFiltering::Medium,
            SignalFiltering::Heavy,
        ] {
            let tau = profile.time_constant_secs().unwrap();
            let at_tau = step_response(profile, 1.0, tau);
            assert!((at_tau - 0.632).abs() < 0.01, "{profile:?}: {at_tau}");
            assert!(step_response(profile, 1.0, 5.0 * tau) > 0.99);
        }
    }

    #[test]
    fn the_time_constant_does_not_depend_on_the_polling_frequency() {
        for period in [0.025, 0.5, 1.0, 5.0] {
            let got = step_response(SignalFiltering::Medium, period, 60.0);
            assert!((got - 0.632).abs() < 0.01, "{period} s: {got}");
        }
    }

    #[test]
    fn reset_reseeds_from_the_next_sample() {
        let start = Instant::now();
        let mut filter = SignalFilter::default();
        filter.update(SignalFiltering::Heavy, 4.0, start);
        filter.reset();
        let out = filter.update(SignalFiltering::Heavy, 20.0, start + Duration::from_secs(1));
        assert_eq!(out, 20.0);
    }

    #[test]
    fn changing_the_profile_reseeds() {
        let start = Instant::now();
        let mut filter = SignalFilter::default();
        filter.update(SignalFiltering::Heavy, 4.0, start);
        let out = filter.update(SignalFiltering::Light, 20.0, start + Duration::from_secs(1));
        assert_eq!(out, 20.0);
    }

    #[test]
    fn a_non_finite_sample_does_not_poison_the_estimate() {
        for bad in [f64::INFINITY, f64::NAN] {
            let start = Instant::now();
            let mut filter = SignalFilter::default();
            filter.update(SignalFiltering::Heavy, 12.0, start);
            filter.update(SignalFiltering::Heavy, bad, start + Duration::from_secs(1));
            let out = filter.update(SignalFiltering::Heavy, 12.0, start + Duration::from_secs(2));
            assert_eq!(out, 12.0);
            let out = filter.update(SignalFiltering::Heavy, 13.0, start + Duration::from_secs(3));
            assert!((out - 12.5).abs() < 0.01, "{out}");
        }
    }

    #[test]
    fn it_warms_up_for_ten_seconds_after_each_start() {
        let start = Instant::now();
        let at = |secs: f64| start + Duration::from_secs_f64(secs);
        let mut filter = SignalFilter::default();
        assert!(!filter.warming_up(at(0.0)));
        filter.update(SignalFiltering::Medium, 12.0, at(0.0));
        assert!(filter.warming_up(at(0.0)));
        filter.update(SignalFiltering::Medium, 12.0, at(9.9));
        assert!(filter.warming_up(at(9.9)));
        filter.update(SignalFiltering::Medium, 12.0, at(10.0));
        assert!(!filter.warming_up(at(10.0)));
        // A restart warms up again.
        filter.reset();
        filter.update(SignalFiltering::Medium, 12.0, at(20.0));
        assert!(filter.warming_up(at(25.0)));
        assert!(!filter.warming_up(at(30.0)));
        // So does a change of profile.
        filter.update(SignalFiltering::Heavy, 12.0, at(40.0));
        assert!(filter.warming_up(at(45.0)));
    }

    #[test]
    fn off_never_warms_up() {
        let now = Instant::now();
        let mut filter = SignalFilter::default();
        filter.update(SignalFiltering::Off, 12.0, now);
        assert!(!filter.warming_up(now));
    }

    #[test]
    fn a_very_long_gap_reseeds() {
        let start = Instant::now();
        let mut filter = SignalFilter::default();
        filter.update(SignalFiltering::Light, 4.0, start);
        let later = start + Duration::from_secs(7 * 24 * 3600);
        assert_eq!(filter.update(SignalFiltering::Light, 20.0, later), 20.0);
    }
}
