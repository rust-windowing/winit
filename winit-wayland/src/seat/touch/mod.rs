//! Touch handling.

use std::time::Duration;

use dpi::LogicalPosition;
use sctk::compositor::SurfaceData;
use sctk::reexports::client::protocol::wl_seat::WlSeat;
use sctk::reexports::client::protocol::wl_surface::WlSurface;
use sctk::reexports::client::protocol::wl_touch::WlTouch;
use sctk::reexports::client::{Connection, Proxy, QueueHandle};
use sctk::reexports::csd_frame::FrameClick;
use sctk::seat::touch::{TouchData, TouchHandler};
use tracing::warn;
use winit_core::event::{
    ButtonSource, ElementState, FingerId, PointerKind, PointerSource, WindowEvent,
};
use winit_core::window::WindowId;

use crate::state::WinitState;

impl TouchHandler for WinitState {
    fn down(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        touch: &WlTouch,
        serial: u32,
        time: u32,
        surface: WlSurface,
        id: i32,
        position: (f64, f64),
    ) {
        let parent_surface =
            surface.data::<SurfaceData<()>>().and_then(|data| data.parent_surface().cloned());
        if let Some(parent_surface) = parent_surface.filter(|parent| *parent != surface) {
            let window_id = crate::make_wid(&parent_surface);
            let mut window = match self.windows.get_mut().get_mut(&window_id) {
                Some(window) => window.lock().unwrap(),
                None => return,
            };
            let seat = touch.seat();
            window.frame_point_moved(seat, &surface, Duration::ZERO, position.0, position.1);
            window.frame_click(
                FrameClick::Normal,
                true,
                seat,
                serial,
                Duration::from_millis(time as u64),
                window_id,
                &mut self.window_compositor_updates,
            );
            drop(window);

            let seat_state = match self.seats.get_mut(&touch.seat().id()) {
                Some(seat_state) => seat_state,
                None => {
                    warn!("Received wl_touch::down without seat");
                    return;
                },
            };
            seat_state.touch_map.insert(id, TouchPoint {
                surface,
                location: LogicalPosition::<f64>::from(position),
                frame_of: Some(window_id),
            });
            return;
        }

        let window_id = crate::make_wid(&surface);
        let scale_factor = match self.windows.get_mut().get(&window_id) {
            Some(window) => {
                let mut window = window.lock().unwrap();
                // Remember the serial so drag/resize requests can use it while the finger is down.
                window.touch_down = Some((touch.seat().clone(), serial));
                window.scale_factor()
            },
            None => return,
        };

        let seat_state = match self.seats.get_mut(&touch.seat().id()) {
            Some(seat_state) => seat_state,
            None => {
                warn!("Received wl_touch::down without seat");
                return;
            },
        };

        // Update the state of the point.
        let location = LogicalPosition::<f64>::from(position);
        // Only update primary finger once we don't have any touch on the main surface.
        if seat_state.touch_map.values().all(|point| point.frame_of.is_some()) {
            seat_state.first_touch_id = Some(id);
        }
        let primary = seat_state.first_touch_id == Some(id);
        seat_state.touch_map.insert(id, TouchPoint { surface, location, frame_of: None });

        let position = location.to_physical(scale_factor);
        let finger_id = FingerId::from_raw(id as usize);

        self.events_sink.push_window_event(
            WindowEvent::PointerEntered {
                device_id: None,
                primary,
                position,
                kind: PointerKind::Touch(finger_id),
            },
            window_id,
        );
        self.events_sink.push_window_event(
            WindowEvent::PointerButton {
                device_id: None,
                primary,
                state: ElementState::Pressed,
                position,
                button: ButtonSource::Touch { finger_id, force: None },
                is_macos_activation_click: false,
            },
            window_id,
        );
    }

    fn up(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        touch: &WlTouch,
        serial: u32,
        time: u32,
        id: i32,
    ) {
        let seat_state = match self.seats.get_mut(&touch.seat().id()) {
            Some(seat_state) => seat_state,
            None => {
                warn!("Received wl_touch::up without seat");
                return;
            },
        };

        // Remove the touch point.
        let touch_point = match seat_state.touch_map.remove(&id) {
            Some(touch_point) => touch_point,
            None => return,
        };

        if let Some(window_id) = touch_point.frame_of {
            if let Some(window) = self.windows.get_mut().get_mut(&window_id) {
                let mut window = window.lock().unwrap();
                window.frame_click(
                    FrameClick::Normal,
                    false,
                    touch.seat(),
                    serial,
                    Duration::from_millis(time as u64),
                    window_id,
                    &mut self.window_compositor_updates,
                );
                window.frame_point_left();
            }
            return;
        }

        // Update the primary touch point.
        let primary = seat_state.first_touch_id == Some(id);
        // Reset primary finger once all main-surface fingers are lifted to not transfer primary
        // finger to some other finger and still accept it when it's briefly moved between the
        // windows.
        if seat_state.touch_map.values().all(|point| point.frame_of.is_some()) {
            seat_state.first_touch_id = None;
        }

        let window_id = crate::make_wid(&touch_point.surface);
        let still_touched = seat_state.touch_map.values().any(|p| p.surface == touch_point.surface);
        let scale_factor = match self.windows.get_mut().get(&window_id) {
            Some(window) => {
                let mut window = window.lock().unwrap();
                if !still_touched {
                    window.touch_down = None;
                }
                window.scale_factor()
            },
            None => return,
        };

        let position = touch_point.location.to_physical(scale_factor);
        let finger_id = FingerId::from_raw(id as usize);

        self.events_sink.push_window_event(
            WindowEvent::PointerButton {
                device_id: None,
                primary,
                state: ElementState::Released,
                position,
                button: ButtonSource::Touch { finger_id, force: None },
                is_macos_activation_click: false,
            },
            window_id,
        );
        self.events_sink.push_window_event(
            WindowEvent::PointerLeft {
                device_id: None,
                primary,
                position: Some(position),
                kind: PointerKind::Touch(finger_id),
            },
            window_id,
        );
    }

    fn motion(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        touch: &WlTouch,
        time: u32,
        id: i32,
        position: (f64, f64),
    ) {
        let seat_state = match self.seats.get_mut(&touch.seat().id()) {
            Some(seat_state) => seat_state,
            None => {
                warn!("Received wl_touch::motion without seat");
                return;
            },
        };

        // Remove the touch point.
        let touch_point = match seat_state.touch_map.get_mut(&id) {
            Some(touch_point) => touch_point,
            None => return,
        };

        if let Some(window_id) = touch_point.frame_of {
            let surface = touch_point.surface.clone();
            if let Some(window) = self.windows.get_mut().get_mut(&window_id) {
                window.lock().unwrap().frame_point_moved(
                    touch.seat(),
                    &surface,
                    Duration::from_millis(time as u64),
                    position.0,
                    position.1,
                );
            }
            return;
        }

        let primary = seat_state.first_touch_id == Some(id);

        let window_id = crate::make_wid(&touch_point.surface);
        let scale_factor = match self.windows.get_mut().get(&window_id) {
            Some(window) => window.lock().unwrap().scale_factor(),
            None => return,
        };

        touch_point.location = LogicalPosition::<f64>::from(position);

        self.events_sink.push_window_event(
            WindowEvent::PointerMoved {
                device_id: None,
                primary,
                position: touch_point.location.to_physical(scale_factor),
                source: PointerSource::Touch {
                    finger_id: FingerId::from_raw(id as usize),
                    force: None,
                },
            },
            window_id,
        );
    }

    fn cancel(&mut self, _: &Connection, _: &QueueHandle<Self>, touch: &WlTouch) {
        let seat_state = match self.seats.get_mut(&touch.seat().id()) {
            Some(seat_state) => seat_state,
            None => {
                warn!("Received wl_touch::cancel without seat");
                return;
            },
        };

        for (id, touch_point) in seat_state.touch_map.drain() {
            if let Some(window_id) = touch_point.frame_of {
                if let Some(window) = self.windows.get_mut().get_mut(&window_id) {
                    window.lock().unwrap().frame_point_left();
                }
                continue;
            }

            let window_id = crate::make_wid(&touch_point.surface);
            let scale_factor = match self.windows.get_mut().get(&window_id) {
                Some(window) => {
                    let mut window = window.lock().unwrap();
                    window.touch_down = None;
                    window.scale_factor()
                },
                None => return,
            };

            let primary = seat_state.first_touch_id == Some(id);
            let position = touch_point.location.to_physical(scale_factor);

            self.events_sink.push_window_event(
                WindowEvent::PointerLeft {
                    device_id: None,
                    primary,
                    position: Some(position),
                    kind: PointerKind::Touch(FingerId::from_raw(id as usize)),
                },
                window_id,
            );
        }

        seat_state.first_touch_id = None;
    }

    fn shape(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &WlTouch,
        _: i32,
        _: f64,
        _: f64,
    ) {
        // Blank.
    }

    fn orientation(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlTouch, _: i32, _: f64) {
        // Blank.
    }
}

/// The state of the touch point.
#[derive(Debug)]
pub struct TouchPoint {
    /// The surface on which the point is present.
    pub surface: WlSurface,

    /// The location of the point on the surface.
    pub location: LogicalPosition<f64>,

    /// Window whose client-side decorations this touch point targets, if any.
    pub frame_of: Option<WindowId>,
}

pub trait TouchDataExt {
    fn seat(&self) -> &WlSeat;
}

impl TouchDataExt for WlTouch {
    fn seat(&self) -> &WlSeat {
        self.data::<TouchData<()>>().expect("failed to get touch data.").seat()
    }
}
