//! Mapping native input clocks to Rust instants.

use std::time::{Duration, Instant};

/// A sample pairing a wrapping millisecond counter with a local instant.
#[derive(Clone, Copy, Debug)]
pub struct MillisClock {
    ticks: u32,
    instant: Instant,
}

impl MillisClock {
    pub fn new(ticks: u32, instant: Instant) -> Self {
        Self { ticks, instant }
    }

    /// Select the wrap period nearest to receipt, even after long periods without input.
    /// This assumes the event was generated within half a period (~24.9 days) of receipt.
    pub fn timestamp(self, ticks: u32, received: Instant) -> Option<Instant> {
        let elapsed = received.saturating_duration_since(self.instant).as_millis();
        let expected = self.ticks.wrapping_add(elapsed as u32);
        let offset = ticks.wrapping_sub(expected) as i32;
        let millis = elapsed as i128 + i128::from(offset);
        let delta = Duration::from_millis(millis.unsigned_abs().try_into().ok()?);
        if millis < 0 { self.instant.checked_sub(delta) } else { self.instant.checked_add(delta) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
