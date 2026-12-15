//! An event loop's sink to deliver events from the Wayland event callbacks.

use std::time::{Duration, Instant};

use winit_common::timestamp::{MillisClock, UptimeClock};
use winit_core::event::{DeviceEvent, WindowEvent};
use winit_core::window::WindowId;

use super::Event;

#[derive(Debug)]
enum InputTime {
    Millis(u32),
    Relative(Duration),
}

/// An event loop's sink to deliver events from the Wayland event callbacks
/// to the winit's user.
#[derive(Default, Debug)]
pub struct EventSink {
    window_events: Vec<(Event, Option<InputTime>)>,
    input_clock: Option<MillisClock>,
    // Relative motion has a separate, 64-bit microsecond time base.
    relative_clock: Option<UptimeClock>,
}

impl EventSink {
    pub fn new() -> Self {
        Default::default()
    }

    /// Return `true` if there're pending events.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.window_events.is_empty()
    }

    /// Add new device event to a queue.
    #[inline]
    pub fn push_device_event(&mut self, event: DeviceEvent, micros: u64) {
        let now = Instant::now();
        let elapsed = Duration::from_micros(micros);
        self.relative_clock
            .get_or_insert_with(|| UptimeClock::new(elapsed, now))
            .observe(elapsed, now);
        self.window_events.push((Event::DeviceEvent { event }, Some(InputTime::Relative(elapsed))));
    }

    /// Add new window event to a queue.
    #[inline]
    pub fn push_window_event(&mut self, event: WindowEvent, window_id: WindowId) {
        self.push_window_event_at(event, window_id, None);
    }

    pub fn push_window_event_at(
        &mut self,
        event: WindowEvent,
        window_id: WindowId,
        time: Option<u32>,
    ) {
        let timestamp = time.map(|time| {
            let now = Instant::now();
            self.input_clock
                .get_or_insert_with(|| MillisClock::new(time, now))
                .timestamp(time, now);
            InputTime::Millis(time)
        });
        self.window_events.push((Event::WindowEvent { event, window_id }, timestamp));
    }

    pub(crate) fn drain(&mut self) -> impl Iterator<Item = (Event, Option<Instant>)> {
        // A later sample may have tightened the offset since an earlier one was queued.
        let now = Instant::now();
        let input_clock = self.input_clock.as_ref();
        let relative_clock = self.relative_clock;
        self.window_events.drain(..).map(move |(event, time)| {
            let timestamp = time.and_then(|time| match time {
                InputTime::Millis(ticks) => input_clock?.project(ticks, now),
                InputTime::Relative(elapsed) => relative_clock?.timestamp(elapsed),
            });
            (event, timestamp)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queued_events_keep_independent_time_bases() {
        let mut input = EventSink::new();
        // Simulate already queued events so the synthetic intervals below
        // can elapse before delivery, even on a very fast test machine.
        let origin = Instant::now() - Duration::from_millis(10);
        input.input_clock = Some(MillisClock::new(u32::MAX, origin));
        input.relative_clock = Some(UptimeClock::new(Duration::from_secs(50), origin));
        let mut buffer = Vec::new();
        let window = WindowId::from_raw(1);
        let motion = DeviceEvent::PointerMotion { delta: (1., 0.) };
        input.push_window_event_at(WindowEvent::Focused(true), window, Some(u32::MAX));
        input.push_device_event(motion, 50_000_000);
        buffer.extend(input.drain());
        input.push_window_event(WindowEvent::RedrawRequested, window);
        input.push_device_event(motion, 50_000_125);
        input.push_window_event_at(WindowEvent::Focused(false), window, Some(1));
        buffer.extend(input.drain());

        let times: Vec<_> = buffer.into_iter().map(|(_, time)| time).collect();
        assert_eq!(times[2], None);
        assert_eq!(times[3].unwrap() - times[1].unwrap(), Duration::from_micros(125));
        assert_eq!(times[4].unwrap() - times[0].unwrap(), Duration::from_millis(2));
    }

    #[test]
    fn first_batch_keeps_native_intervals() {
        let mut input = EventSink::new();
        for time in [950, 960, 970] {
            input.push_window_event_at(
                WindowEvent::Focused(true),
                WindowId::from_raw(1),
                Some(time),
            );
            input.push_device_event(
                DeviceEvent::PointerMotion { delta: (1., 0.) },
                u64::from(time) * 10,
            );
        }
        let now = Instant::now();
        let times: Vec<_> = input.drain().map(|(_, time)| time.unwrap()).collect();
        assert!(times.iter().all(|time| *time <= now));
        for i in [0, 2] {
            assert_eq!(times[i + 2] - times[i], Duration::from_millis(10));
            assert_eq!(times[i + 3] - times[i + 1], Duration::from_micros(100));
        }
    }
}
