use std::time::Duration;

use dpi::PhysicalPosition;
use winit_core::application::ApplicationHandler;
use winit_core::event::WindowEvent;
use winit_core::event_loop::ActiveEventLoop;
use winit_core::event_loop::pump_events::EventLoopExtPumpEvents;
use winit_core::monitor::Fullscreen;
use winit_core::window::{WindowAttributes, WindowId};
use winit_x11::EventLoop;
use x11rb::connection::Connection;
use x11rb::protocol::Event;
use x11rb::protocol::xproto::{
    AtomEnum, ChangeWindowAttributesAux, ConnectionExt as _, EventMask, PropMode,
};
use x11rb::wrapper::ConnectionExt as _;

struct App;

impl ApplicationHandler for App {
    fn can_create_surfaces(&mut self, _: &dyn ActiveEventLoop) {}

    fn window_event(&mut self, _: &dyn ActiveEventLoop, _: WindowId, _: WindowEvent) {}
}

#[test]
#[ignore = "requires an isolated X server without a window manager"]
fn fullscreen_follows_window_manager() {
    let mut event_loop = EventLoop::new().unwrap();
    let position = PhysicalPosition::new(50, 60);
    let attributes = WindowAttributes::default().with_position(position);
    let window = event_loop.window_target().create_window(attributes).unwrap();
    let xwindow = window.id().into_raw() as u32;

    // Take the role of the window manager.
    let (conn, screen) = x11rb::connect(None).unwrap();
    let root = conn.setup().roots[screen].root;
    let mask = ChangeWindowAttributesAux::new().event_mask(EventMask::SUBSTRUCTURE_NOTIFY);
    conn.change_window_attributes(root, &mask).unwrap().check().unwrap();
    let atom = |name: &[u8]| conn.intern_atom(false, name).unwrap().reply().unwrap().atom;
    let wm_state = atom(b"_NET_WM_STATE");
    let wm_state_focused = atom(b"_NET_WM_STATE_FOCUSED");
    let wm_state_fullscreen = atom(b"_NET_WM_STATE_FULLSCREEN");

    let mut dispatch = || {
        for _ in 0..10 {
            event_loop.pump_app_events(Some(Duration::from_millis(10)), &mut App);
        }
    };
    let set_wm_state = |state: &[u32]| {
        conn.change_property32(PropMode::REPLACE, xwindow, wm_state, AtomEnum::ATOM, state)
            .unwrap()
            .check()
            .unwrap();
    };
    // Whether the application asked to enter (`Some(true)`) or leave (`Some(false)`) fullscreen.
    let requested = || {
        conn.sync().unwrap();
        let mut requested = None;
        while let Some(event) = conn.poll_for_event().unwrap() {
            if let Event::ClientMessage(event) = event {
                let data = event.data.as_data32();
                if event.window == xwindow
                    && event.type_ == wm_state
                    && data[1] == wm_state_fullscreen
                {
                    requested = Some(data[0] == 1);
                }
            }
        }
        requested
    };

    // The window has to be visible to become fullscreen.
    dispatch();
    let borderless = Some(Fullscreen::Borderless(None));
    assert_eq!(window.fullscreen(), None);

    // The window manager makes the window fullscreen, and the application leaves it.
    set_wm_state(&[wm_state_fullscreen]);
    dispatch();
    assert_eq!(window.fullscreen(), borderless);
    window.set_fullscreen(None);
    assert_eq!(requested(), Some(false));
    set_wm_state(&[]);
    dispatch();
    assert_eq!(window.fullscreen(), None);

    // A change of another state doesn't cancel a request that is still pending.
    window.set_fullscreen(borderless.clone());
    assert_eq!(requested(), Some(true));
    set_wm_state(&[wm_state_focused]);
    dispatch();
    assert_eq!(window.fullscreen(), borderless);

    // The window manager takes the window out of fullscreen, and the application enters it again.
    set_wm_state(&[wm_state_focused, wm_state_fullscreen]);
    dispatch();
    assert_eq!(window.fullscreen(), borderless);
    assert_ne!(window.outer_position().unwrap(), position);
    set_wm_state(&[wm_state_focused]);
    dispatch();
    assert_eq!(window.fullscreen(), None);
    assert_eq!(window.outer_position().unwrap(), position);
    assert_eq!(requested(), None);
    window.set_fullscreen(borderless.clone());
    assert_eq!(requested(), Some(true));
    set_wm_state(&[wm_state_focused, wm_state_fullscreen]);
    dispatch();
    assert_eq!(window.fullscreen(), borderless);

    // The application leaves fullscreen and enters it again before the window manager responds.
    window.set_fullscreen(None);
    window.set_fullscreen(borderless.clone());
    assert_eq!(requested(), Some(true));
    set_wm_state(&[wm_state_focused]);
    dispatch();
    assert_eq!(window.fullscreen(), borderless);
    set_wm_state(&[wm_state_focused, wm_state_fullscreen]);
    dispatch();
    assert_eq!(window.fullscreen(), borderless);
    assert_eq!(requested(), None);
}
