//! When to check: one initial delay, a steady interval, and capped
//! exponential backoff after failures. All values carry jitter so many
//! sessions that start together do not query the server together.
use std::time::Duration;

const INITIAL_DELAY: Duration = Duration::from_secs(5 * 60);
const INTERVAL: Duration = Duration::from_secs(6 * 60 * 60);
const RETRY_BASE: Duration = Duration::from_secs(10 * 60);
/// Failures never wait longer than this, however many there were.
pub const MAX_BACKOFF: Duration = Duration::from_secs(6 * 60 * 60);
/// Jitter is up to this fraction of the delay.
const JITTER_FRACTION: f64 = 0.1;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Timing {
    pub initial: Duration,
    pub interval: Duration,
    /// First wait after a failure; each further failure doubles it.
    pub retry_base: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            initial: INITIAL_DELAY,
            interval: INTERVAL,
            retry_base: RETRY_BASE,
        }
    }
}

impl Timing {
    /// Test overrides, in whole seconds. A short interval also shortens
    /// the retry base so failures are exercised quickly.
    pub fn from_environment() -> Self {
        let seconds = |name: &str| {
            std::env::var(name)
                .ok()
                .and_then(|value| value.parse::<u64>().ok())
                .filter(|seconds| *seconds > 0)
                .map(Duration::from_secs)
        };
        let mut timing = Self::default();
        if let Some(initial) = seconds("KNAVE_UPDATE_INITIAL_DELAY") {
            timing.initial = initial;
        }
        if let Some(interval) = seconds("KNAVE_UPDATE_INTERVAL") {
            timing.interval = interval;
            timing.retry_base = interval;
        }
        timing
    }
}

#[derive(Debug)]
pub struct Schedule {
    timing: Timing,
    failures: u32,
}

impl Schedule {
    pub fn new(timing: Timing) -> Self {
        Self {
            timing,
            failures: 0,
        }
    }

    /// Delay before the first check after (re)enabling checks.
    pub fn first(&mut self, random: f64) -> Duration {
        self.failures = 0;
        jittered(self.timing.initial, random)
    }

    pub fn after_success(&mut self, random: f64) -> Duration {
        self.failures = 0;
        jittered(self.timing.interval, random)
    }

    pub fn after_failure(&mut self, random: f64) -> Duration {
        self.failures = self.failures.saturating_add(1);
        let doublings = (self.failures - 1).min(16);
        let base = self
            .timing
            .retry_base
            .saturating_mul(1 << doublings)
            .min(MAX_BACKOFF);
        jittered(base, random)
    }

    #[cfg(test)]
    fn failures(&self) -> u32 {
        self.failures
    }
}

/// `random` is in `[0, 1)`.
fn jittered(base: Duration, random: f64) -> Duration {
    base + base.mul_f64(JITTER_FRACTION * random.clamp(0.0, 1.0))
}

/// A uniform value in `[0, 1)` from the kernel. Jitter is not security
/// sensitive, so a failed call falls back to the clock.
pub fn random_unit() -> f64 {
    let mut bytes = [0_u8; 8];
    let filled = unsafe { libc::getrandom(bytes.as_mut_ptr().cast(), bytes.len(), 0) };
    let bits = if filled == bytes.len() as isize {
        u64::from_le_bytes(bytes)
    } else {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| {
                u64::from(d.subsec_nanos()).wrapping_mul(0x9E37_79B9_7F4A_7C15)
            })
    };
    (bits >> 11) as f64 / (1_u64 << 53) as f64
}

#[cfg(test)]
mod tests {
    use super::*;

    const MINUTE: Duration = Duration::from_secs(60);

    #[test]
    fn first_check_is_about_five_minutes_out() {
        let mut schedule = Schedule::new(Timing::default());
        assert_eq!(schedule.first(0.0), 5 * MINUTE);
        let late = schedule.first(0.999_999);
        assert!(late > 5 * MINUTE && late < 5 * MINUTE + Duration::from_secs(31));
    }

    #[test]
    fn steady_state_is_six_hours_with_bounded_jitter() {
        let mut schedule = Schedule::new(Timing::default());
        assert_eq!(schedule.after_success(0.0), 360 * MINUTE);
        let late = schedule.after_success(0.999_999);
        assert!(late > 360 * MINUTE && late <= 396 * MINUTE);
    }

    #[test]
    fn failures_double_and_are_capped_at_six_hours() {
        let mut schedule = Schedule::new(Timing::default());
        let waits: Vec<_> = (0..9)
            .map(|_| schedule.after_failure(0.0).as_secs() / 60)
            .collect();
        assert_eq!(waits, [10, 20, 40, 80, 160, 320, 360, 360, 360]);
        // Jitter on a capped wait may exceed the cap only by its own fraction.
        assert!(schedule.after_failure(0.999_999) <= 396 * MINUTE);
        // Many failures never overflow.
        for _ in 0..200 {
            schedule.after_failure(0.5);
        }
        assert!(schedule.after_failure(0.0) == MAX_BACKOFF);
    }

    #[test]
    fn success_and_reenabling_reset_the_backoff() {
        let mut schedule = Schedule::new(Timing::default());
        schedule.after_failure(0.0);
        schedule.after_failure(0.0);
        assert_eq!(schedule.failures(), 2);
        schedule.after_success(0.0);
        assert_eq!(schedule.after_failure(0.0), 10 * MINUTE);
        schedule.first(0.0);
        assert_eq!(schedule.failures(), 0);
    }

    #[test]
    fn random_values_stay_in_the_unit_interval() {
        for _ in 0..1000 {
            let value = random_unit();
            assert!((0.0..1.0).contains(&value));
        }
    }
}
