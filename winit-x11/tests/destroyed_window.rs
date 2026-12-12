use dpi::PhysicalSize;
use winit_core::error::RequestError;
use winit_core::window::WindowAttributes;
use winit_x11::EventLoop;
use x11rb::protocol::xproto::ConnectionExt;

#[test]
#[ignore = "requires an isolated X server without a window manager"]
fn geometry_after_destroy() {
    let event_loop = EventLoop::new().unwrap();
    let (conn, _) = x11rb::connect(None).unwrap();

    for cached in [false, true] {
        let window = event_loop.window_target().create_window(WindowAttributes::default()).unwrap();
        let size = window.surface_size();
        assert!(size.width > 0 && size.height > 0);
        if cached {
            window.outer_position().unwrap();
            assert_eq!(window.outer_size(), size);
        }

        // Wait for the server to destroy the window without dispatching DestroyNotify.
        conn.destroy_window(window.id().into_raw() as u32).unwrap().check().unwrap();
        assert!(matches!(window.outer_position(), Err(RequestError::Os(_))));
        assert_eq!(window.outer_size(), PhysicalSize::default());
        assert_eq!(window.surface_size(), PhysicalSize::default());
    }
}
