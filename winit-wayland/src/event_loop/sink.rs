//! An event loop's sink to deliver events from the Wayland event callbacks.

use std::time::{Duration, Instant};
use std::vec::Drain;

use winit_common::timestamp::MillisClock;
use winit_core::event::{DeviceEvent, WindowEvent};
use winit_core::window::WindowId;

use super::Event;

/// An event loop's sink to deliver events from the Wayland event callbacks
/// to the winit's user.
#[derive(Default, Debug)]
pub struct EventSink {
    window_events: Vec<(Event, Option<Instant>)>,
    input_clock: Option<MillisClock>,
    // Relative motion has a separate, 64-bit microsecond time base.
    relative_clock: Option<(u64, Instant)>,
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
        let (origin, instant) =
            *self.relative_clock.get_or_insert_with(|| (micros, Instant::now()));
        let delta = Duration::from_micros(micros.abs_diff(origin));
        let timestamp =
            if micros >= origin { instant.checked_add(delta) } else { instant.checked_sub(delta) };
        self.window_events.push((Event::DeviceEvent { event }, timestamp));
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
        let timestamp = time.and_then(|time| {
            let now = Instant::now();
            self.input_clock.get_or_insert_with(|| MillisClock::new(time, now)).timestamp(time, now)
        });
        self.window_events.push((Event::WindowEvent { event, window_id }, timestamp));
    }

    #[inline]
    pub fn append(&mut self, other: &mut Self) {
        self.window_events.append(&mut other.window_events);
    }

    #[inline]
    pub(crate) fn drain(&mut self) -> Drain<'_, (Event, Option<Instant>)> {
        self.window_events.drain(..)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queued_events_keep_independent_time_bases() {
        let mut input = EventSink::new();
        let mut buffer = EventSink::new();
        let window = WindowId::from_raw(1);
        let motion = DeviceEvent::PointerMotion { delta: (1., 0.) };
        input.push_window_event_at(WindowEvent::Focused(true), window, Some(u32::MAX));
        input.push_device_event(motion, 50_000_000);
        buffer.append(&mut input);
        input.push_window_event(WindowEvent::RedrawRequested, window);
        input.push_device_event(motion, 50_000_125);
        input.push_window_event_at(WindowEvent::Focused(false), window, Some(1));
        buffer.append(&mut input);

        let times: Vec<_> = buffer.drain().map(|(_, time)| time).collect();
        assert_eq!(times[2], None);
        assert_eq!(times[3].unwrap() - times[1].unwrap(), Duration::from_micros(125));
        assert_eq!(times[4].unwrap() - times[0].unwrap(), Duration::from_millis(2));
    }
}
