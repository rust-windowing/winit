mod common;

use dpi::{PhysicalPosition, PhysicalSize};
use winit_core::event::{MouseScrollDelta, WindowEvent};
use winit_core::window::WindowAttributes;
use winit_x11::EventLoop;
use x11rb::protocol::xproto::{self, ConfigureWindowAux, ConnectionExt};
use x11rb::protocol::xtest::ConnectionExt as _;

#[test]
#[ignore = "injects input and requires an isolated X server with XTEST and no window manager"]
fn wheel_after_window_move() {
    let mut event_loop = EventLoop::new().unwrap();
    let (conn, _) = x11rb::connect(None).unwrap();
    let attrs = WindowAttributes::default()
        .with_position(PhysicalPosition::new(100, 100))
        .with_surface_size(PhysicalSize::new(200, 200));
    let window = event_loop.window_target().create_window(attrs).unwrap();
    let id = window.id().into_raw() as u32;
    conn.warp_pointer(0u32, id, 0, 0, 0, 0, 51, 51).unwrap().check().unwrap();
    common::pump_until(
        &mut event_loop,
        |e| matches!(e, WindowEvent::PointerMoved { position, .. } if *position == PhysicalPosition::new(51., 51.)),
    );

    // Keep the pointer stationary. Only the first wheel click needs a position update.
    conn.configure_window(id, &ConfigureWindowAux::new().x(130)).unwrap().check().unwrap();
    let scroll = |button| {
        for kind in [xproto::BUTTON_PRESS_EVENT, xproto::BUTTON_RELEASE_EVENT] {
            conn.xtest_fake_input(kind, button, 0, 0, 0, 0, 0).unwrap().check().unwrap();
        }
    };
    scroll(4);
    scroll(6);
    // A final resize marks the end of the input sequence.
    conn.configure_window(id, &ConfigureWindowAux::new().width(210)).unwrap().check().unwrap();
    let events = common::pump_until(
        &mut event_loop,
        |e| matches!(e, WindowEvent::SurfaceResized(size) if size.width == 210),
    );
    let mut moves = 0;
    let mut scrolls = Vec::new();
    for event in events {
        match event {
            WindowEvent::PointerMoved { position, .. } => {
                assert_eq!(position, PhysicalPosition::new(21., 51.));
                moves += 1;
            },
            WindowEvent::MouseWheel { delta, .. } => {
                assert_eq!(moves, 1);
                scrolls.push(delta);
            },
            _ => (),
        }
    }
    assert_eq!(moves, 1);
    assert_eq!(scrolls, [MouseScrollDelta::LineDelta(0., 1.), MouseScrollDelta::LineDelta(1., 0.)]);

    // Leave and re-enter at a different position, then return to the last
    // motion sample without generating any XI_Motion events.
    for x in [180, 100, 130] {
        conn.configure_window(id, &ConfigureWindowAux::new().x(x)).unwrap().check().unwrap();
    }
    scroll(5);
    let events =
        common::pump_until(&mut event_loop, |e| matches!(e, WindowEvent::MouseWheel { .. }));
    let mut last = None;
    for event in events {
        match event {
            WindowEvent::PointerEntered { position, .. }
            | WindowEvent::PointerMoved { position, .. } => last = Some(position),
            WindowEvent::MouseWheel { .. } => {
                assert_eq!(last, Some(PhysicalPosition::new(21., 51.)))
            },
            _ => (),
        }
    }
}
