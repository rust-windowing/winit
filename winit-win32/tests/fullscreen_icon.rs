#![cfg(target_os = "windows")]

use windows_sys::Win32::UI::WindowsAndMessaging::{
    SendMessageW, TITLEBARINFOEX, WM_GETTITLEBARINFOEX,
};
use winit_core::icon::{Icon, RgbaIcon};
use winit_core::monitor::Fullscreen;
use winit_core::window::WindowAttributes;
use winit_win32::{EventLoop, PlatformSpecificEventLoopAttributes, Window};

#[test]
#[ignore = "requires an interactive Windows desktop"]
fn title_bar_reserves_icon_space_after_starting_fullscreen() {
    let event_loop = EventLoop::new(&mut PlatformSpecificEventLoopAttributes {
        any_thread: true,
        ..Default::default()
    })
    .unwrap();
    let icon = Icon::from(RgbaIcon::new(vec![255; 16 * 16 * 4], 16, 16).unwrap());
    let attrs =
        WindowAttributes::default().with_window_icon(Some(icon.clone())).with_visible(false);
    let window = event_loop.window_target().create_window(attrs).unwrap();
    window.set_fullscreen(Some(Fullscreen::Borderless(None)));
    window.set_visible(true);
    window.set_fullscreen(None);

    let hwnd = window.cast_ref::<Window>().unwrap().hwnd();
    let title_start = || {
        let mut info =
            TITLEBARINFOEX { cbSize: size_of::<TITLEBARINFOEX>() as u32, ..Default::default() };
        unsafe { SendMessageW(hwnd, WM_GETTITLEBARINFOEX, 0, (&raw mut info) as isize) };
        assert!(info.rcTitleBar.right > info.rcTitleBar.left);
        info.rcTitleBar.left
    };
    let restored = title_start();
    window.set_window_icon(None);
    window.set_window_icon(Some(icon));
    assert_eq!(restored, title_start());
}
