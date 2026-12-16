mod common;

use dpi::{PhysicalPosition, PhysicalSize};
use winit_core::event::WindowEvent;
use winit_core::window::WindowAttributes;
use winit_x11::EventLoop;
use x11rb::connection::Connection;
use x11rb::protocol::xproto::{self, ConfigureWindowAux, ConnectionExt, EventMask};

#[test]
#[ignore = "requires an isolated X server without a window manager"]
fn move_root_child() {
    let mut event_loop = EventLoop::new().unwrap();
    let (conn, screen) = x11rb::connect(None).unwrap();
    let target = event_loop.window_target();
    let attrs = WindowAttributes::default().with_surface_size(PhysicalSize::new(400, 600));
    let window = target.create_window(attrs).unwrap();
    let frame = target.create_window(WindowAttributes::default()).unwrap();
    let id = window.id().into_raw() as u32;
    let configure = |changes: ConfigureWindowAux| {
        conn.configure_window(id, &changes).unwrap().check().unwrap();
    };

    // Prime the frame cache before the server changes the border.
    assert_eq!(window.outer_size(), window.surface_size());

    // A resize before or after the move should not generate an extra Moved.
    configure(ConfigureWindowAux::new().width(300));
    configure(ConfigureWindowAux::new().x(80).y(60));
    // A WM may also send the same coordinates in a synthetic notification.
    let notification = xproto::ConfigureNotifyEvent {
        response_type: xproto::CONFIGURE_NOTIFY_EVENT,
        window: id,
        event: id,
        x: 80,
        y: 60,
        width: 300,
        height: 600,
        ..Default::default()
    };
    conn.send_event(false, id, EventMask::STRUCTURE_NOTIFY, notification).unwrap().check().unwrap();
    configure(ConfigureWindowAux::new().border_width(3));
    configure(ConfigureWindowAux::new().width(310));

    let mut events = common::pump_until(
        &mut event_loop,
        |e| matches!(e, WindowEvent::SurfaceResized(size) if size.width == 310),
    );
    let size = window.surface_size();
    assert_eq!(window.outer_size(), PhysicalSize::new(size.width + 6, size.height + 6));

    assert_eq!(window.outer_position().unwrap(), PhysicalPosition::new(80, 60));
    assert_eq!(window.surface_position(), PhysicalPosition::new(3, 3));

    // Simulate a reparenting WM. The next position is relative to the frame.
    conn.reparent_window(id, frame.id().into_raw() as u32, 0, 0).unwrap().check().unwrap();
    configure(ConfigureWindowAux::new().x(5).y(10));
    configure(ConfigureWindowAux::new().width(320));
    conn.reparent_window(id, conn.setup().roots[screen].root, 30, 20).unwrap().check().unwrap();
    configure(ConfigureWindowAux::new().x(90).y(70));
    configure(ConfigureWindowAux::new().width(330));
    events.extend(common::pump_until(
        &mut event_loop,
        |e| matches!(e, WindowEvent::SurfaceResized(size) if size.width == 330),
    ));
    let positions: Vec<_> = events
        .into_iter()
        .filter_map(|e| match e {
            WindowEvent::Moved(pos) => Some(pos),
            _ => None,
        })
        .collect();
    assert_eq!(positions, [PhysicalPosition::new(80, 60), PhysicalPosition::new(90, 70)]);
}
