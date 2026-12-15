//! Mapping native input clocks to Rust instants.

use std::cell::Cell;
use std::time::{Duration, Instant};

/// Maps a non-wrapping platform clock to local instants.
#[derive(Clone, Copy, Debug)]
pub struct UptimeClock {
    uptime: Duration,
    instant: Instant,
}

impl UptimeClock {
    pub fn new(uptime: Duration, instant: Instant) -> Self {
        Self { uptime, instant }
    }

    pub fn calibrate(mut uptime: impl FnMut() -> Option<Duration>) -> Option<Self> {
        Self::from_samples(|| {
            let before = Instant::now();
            let elapsed = uptime()?;
            Some((before, elapsed, Instant::now()))
        })
    }

    fn from_samples(
        mut sample: impl FnMut() -> Option<(Instant, Duration, Instant)>,
    ) -> Option<Self> {
        // Bracket the uptime read and use the tightest interval, so a single
        // preemption at startup doesn't shift all subsequent input timestamps.
        let (before, uptime, after) =
            (0..3).filter_map(|_| sample()).min_by_key(|(before, _, after)| *after - *before)?;
        Some(Self::new(uptime, before + (after - before) / 2))
    }

    pub fn timestamp(self, elapsed: Duration) -> Option<Instant> {
        let delta = elapsed.abs_diff(self.uptime);
        if elapsed < self.uptime {
            self.instant.checked_sub(delta)
        } else {
            self.instant.checked_add(delta)
        }
    }

    pub fn timestamp_secs(self, seconds: f64) -> Option<Instant> {
        self.timestamp(Duration::try_from_secs_f64(seconds).ok()?)
    }

    /// For servers with an unknown epoch, learn a tighter offset whenever
    /// an event arrives sooner than the current mapping predicts.
    pub fn observe(&mut self, elapsed: Duration, received: Instant) -> Option<Instant> {
        let mapped = self.timestamp(elapsed)?;
        if mapped > received {
            *self = Self::new(elapsed, received);
            return Some(received);
        }
        Some(mapped)
    }
}

/// A sample pairing a wrapping millisecond counter with a local instant.
#[derive(Debug)]
pub struct MillisClock {
    anchor: Cell<(u32, Instant)>,
}

impl MillisClock {
    pub fn new(ticks: u32, instant: Instant) -> Self {
        Self { anchor: Cell::new((ticks, instant)) }
    }

    /// Update the offset if this sample has a smaller delivery delay.
    /// For queued input, observe the entire batch before calling `project`
    /// so that all events use the same offset.
    pub fn timestamp(&self, ticks: u32, received: Instant) -> Option<Instant> {
        let mapped = self.project(ticks, received)?;
        if mapped > received {
            self.anchor.set((ticks, received));
            return Some(received);
        }
        Some(mapped)
    }

    /// Select the wrap period nearest to receipt, even after long periods without input.
    /// This assumes the event was generated within half a period (~24.9 days) of receipt.
    pub fn project(&self, ticks: u32, received: Instant) -> Option<Instant> {
        let (origin, instant) = self.anchor.get();
        let elapsed = received.saturating_duration_since(instant).as_millis();
        let expected = origin.wrapping_add(elapsed as u32);
        let offset = ticks.wrapping_sub(expected) as i32;
        let millis = elapsed as i128 + i128::from(offset);
        let delta = Duration::from_millis(millis.unsigned_abs().try_into().ok()?);
        if millis < 0 {
            return instant.checked_sub(delta);
        }
        instant.checked_add(delta)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uptime_uses_the_tightest_sample() {
        let start = Instant::now();
        let ms = Duration::from_millis;
        let mut samples = [
            (start, ms(9949), start + ms(50)),
            (start + ms(50), ms(10000), start + ms(52)),
            (start + ms(52), ms(10050), start + ms(101)),
        ]
        .into_iter();
        let clock = UptimeClock::from_samples(|| samples.next()).unwrap();
        let midpoint = start + ms(51);
        assert_eq!(clock.timestamp_secs(9.875), Some(midpoint - ms(125)));
        assert_eq!(clock.timestamp_secs(10.0), Some(midpoint));
        assert_eq!(clock.timestamp_secs(10.125), Some(midpoint + ms(125)));
    }

    #[test]
    fn invalid_uptime_is_unavailable() {
        let clock = UptimeClock::new(Duration::from_secs(10), Instant::now());
        for invalid in [-1.0, f64::NAN, f64::INFINITY, f64::MAX] {
            assert_eq!(clock.timestamp_secs(invalid), None);
        }
    }

    #[test]
    fn delayed_first_sample_does_not_shift_later_events() {
        let start = Instant::now();
        let ms = Duration::from_millis;
        let clock = MillisClock::new(0, start + ms(150));
        assert_eq!(clock.timestamp(200, start + ms(200)), Some(start + ms(200)));
        assert_eq!(clock.timestamp(210, start + ms(250)), Some(start + ms(210)));
        assert_eq!(clock.timestamp(205, start + ms(260)), Some(start + ms(205)));
    }

    #[test]
    fn queued_batch_uses_one_offset_while_converging() {
        let start = Instant::now();
        let ms = Duration::from_millis;
        let received = start + ms(900);
        for clock in [MillisClock::new(950, received), MillisClock::new(100, start + ms(150))] {
            // An out-of-order sample at the end must not displace the tightest offset.
            let ticks = [950, 960, 970, 955];
            for time in ticks {
                clock.timestamp(time, received);
            }
            assert_eq!(
                ticks.map(|time| clock.project(time, received)),
                [20, 10, 0, 15].map(|delay| Some(received - ms(delay))),
            );
        }
    }

    #[test]
    fn relative_motion_recovers_after_a_delayed_first_sample() {
        let start = Instant::now();
        let us = Duration::from_micros;
        let mut clock = UptimeClock::new(us(0), start + us(150_000));
        assert_eq!(clock.observe(us(200_000), start + us(200_000)), Some(start + us(200_000)));
        assert_eq!(clock.observe(us(200_125), start + us(210_000)), Some(start + us(200_125)));
    }

    #[test]
    fn queued_and_out_of_order() {
        let start = Instant::now();
        let clock = MillisClock::new(100, start);
        let received = start + Duration::from_millis(50);
        assert_eq!(clock.timestamp(115, received), Some(start + Duration::from_millis(15)));
        assert_eq!(clock.timestamp(100, received), Some(start));
        assert_eq!(clock.timestamp(98, received), start.checked_sub(Duration::from_millis(2)));
        assert_eq!(clock.timestamp(100, received + Duration::from_micros(800)), Some(start));
    }

    #[test]
    fn wraps_while_idle() {
        let start = Instant::now();
        let clock = MillisClock::new(u32::MAX, start);
        for wraps in [0, 1, 3] {
            let event = start + Duration::from_millis((wraps << 32) + 1);
            let received = event + Duration::from_millis(10);
            assert_eq!(clock.timestamp(0, received), Some(event));
            assert_eq!(clock.timestamp(u32::MAX, received), Some(event - Duration::from_millis(1)));
        }
    }
}
