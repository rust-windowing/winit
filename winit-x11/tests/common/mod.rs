use std::time::{Duration, Instant};

use winit_core::application::ApplicationHandler;
use winit_core::event::WindowEvent;
use winit_core::event_loop::ActiveEventLoop;
use winit_core::event_loop::pump_events::EventLoopExtPumpEvents;
use winit_core::window::WindowId;
use winit_x11::EventLoop;

#[derive(Default)]
struct Events(Vec<WindowEvent>);

impl ApplicationHandler for Events {
    fn can_create_surfaces(&mut self, _: &dyn ActiveEventLoop) {}

    fn window_event(&mut self, _: &dyn ActiveEventLoop, _: WindowId, event: WindowEvent) {
        self.0.push(event);
    }
}

pub fn pump_until(
    event_loop: &mut EventLoop,
    done: impl Fn(&WindowEvent) -> bool,
) -> Vec<WindowEvent> {
    let mut events = Events::default();
    let deadline = Instant::now() + Duration::from_secs(3);
    while !events.0.iter().any(&done) {
        let remaining = deadline.saturating_duration_since(Instant::now());
        assert!(!remaining.is_zero(), "Timed out after receiving {:?}", events.0);
        event_loop.pump_app_events(Some(remaining), &mut events);
    }
    events.0
}
