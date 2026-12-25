//! Interactive refresh scheduling. Guest time advances on absolute
//! deadlines, independent of window updates and audio device availability.
use std::time::Duration;

// A common denominator lets 60 and 70 Hz share the same timeline without
// rounding each frame down to a whole number of nanoseconds.
const UNITS_PER_SECOND: u64 = 420;

#[derive(Default)]
pub struct Pacer {
    units: u64,
}

impl Pacer {
    pub fn deadline(&self) -> Duration {
        Duration::new(
            self.units / UNITS_PER_SECOND,
            ((self.units % UNITS_PER_SECOND) * 1_000_000_000).div_ceil(UNITS_PER_SECOND) as u32,
        )
    }

    pub fn take_due(&mut self, now: Duration, high_rate: bool) -> Option<Duration> {
        let late = now.checked_sub(self.deadline())?;
        self.units += if high_rate { 6 } else { 7 };
        Some(late)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slow_presentation_never_discards_guest_time() {
        let mut clock = Pacer::default();
        let mut steps = 0;
        for ms in (0..9000).step_by(25) {
            // Include a blocked window, then continue drawing at only 40 Hz.
            if (3000..3185).contains(&ms) {
                continue;
            }
            let now = Duration::from_millis(ms);
            while clock.take_due(now, false).is_some() {
                steps += 1;
            }
            assert_eq!(steps, ms * 60 / 1000 + 1);
        }
        let last = Duration::from_secs(9) - Duration::from_nanos(1);
        while clock.take_due(last, false).is_some() {
            steps += 1;
        }
        assert_eq!(steps, 540);
        assert_eq!(clock.deadline(), Duration::from_secs(9));
    }

    #[test]
    fn no_drift_at_rate_changes_or_fast_presentations() {
        let mut clock = Pacer::default();
        for second in 0..600 {
            let now = Duration::from_secs(second);
            let high = second % 2 != 0;
            assert_eq!(clock.deadline(), now);
            assert_eq!(clock.take_due(now, high), Some(Duration::ZERO));
            assert_eq!(clock.take_due(now, high), None);
            let end = now + Duration::from_secs(1) - Duration::from_nanos(1);
            let mut count = 1;
            while clock.take_due(end, high).is_some() {
                count += 1;
            }
            assert_eq!(count, if high { 70 } else { 60 });
        }
        assert_eq!(clock.deadline(), Duration::from_secs(600));
    }
}
