use winit_core::window::WindowAttributes;
use winit_x11::EventLoop;
use x11rb::protocol::xproto::{ConnectionExt, MapState};

#[test]
#[ignore = "requires an isolated X server without a window manager"]
fn is_visible_without_visibility_notify() {
    let event_loop = EventLoop::new().unwrap();
    let (conn, _) = x11rb::connect(None).unwrap();

    for visible in [true, false] {
        let attributes = WindowAttributes::default().with_visible(visible);
        let window = event_loop.window_target().create_window(attributes).unwrap();
        let id = window.id().into_raw() as u32;

        // No events are dispatched, so the window never learns of its `VisibilityNotify`.
        for visible in [visible, !visible, visible] {
            window.set_visible(visible);
            let map_state = conn.get_window_attributes(id).unwrap().reply().unwrap().map_state;
            assert_eq!(map_state == MapState::VIEWABLE, visible);
            assert_eq!(window.is_visible(), if visible { None } else { Some(false) });
        }
    }
}
