#![cfg(target_os = "windows")]

use winit::application::ApplicationHandler;
use winit::dpi::PhysicalSize;
use winit::event::WindowEvent;
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::monitor::Fullscreen;
use winit::platform::windows::EventLoopBuilderExtWindows;
use winit::window::{Window, WindowAttributes, WindowId};

#[test]
#[ignore = "requires an interactive Windows desktop"]
fn maximized_window_enters_and_leaves_borderless_fullscreen() {
    #[derive(Default)]
    struct App {
        window: Option<Box<dyn Window>>,
        maximized: Option<(PhysicalSize<u32>, PhysicalSize<u32>)>,
        step: u8,
    }

    impl ApplicationHandler for App {
        fn can_create_surfaces(&mut self, event_loop: &dyn ActiveEventLoop) {
            let attrs = WindowAttributes::default().with_decorations(false);
            let window = event_loop.create_window(attrs).unwrap();
            window.set_maximized(true);
            self.window = Some(window);
            event_loop.set_control_flow(ControlFlow::Poll);
        }

        fn window_event(&mut self, _: &dyn ActiveEventLoop, _: WindowId, _: WindowEvent) {}

        fn about_to_wait(&mut self, event_loop: &dyn ActiveEventLoop) {
            let Some(window) = self.window.as_ref() else { return };
            let bounds = (window.surface_size(), window.outer_size());

            match self.step {
                0 => {
                    assert!(window.is_maximized());
                    self.maximized = Some(bounds);
                    window.set_fullscreen(Some(Fullscreen::Borderless(None)));
                },
                1 => {
                    let monitor = window.current_monitor().unwrap();
                    assert_eq!(bounds.0, monitor.current_video_mode().unwrap().size());
                    window.set_fullscreen(Some(Fullscreen::Borderless(Some(monitor))));
                },
                2 => window.set_fullscreen(None),
                _ => {
                    assert!(window.is_maximized());
                    assert_eq!(Some(bounds), self.maximized);
                    event_loop.exit();
                },
            }
            self.step += 1;
        }
    }

    EventLoop::builder()
        .with_any_thread(true)
        .build()
        .unwrap()
        .run_app(Box::new(App::default()))
        .unwrap();
}
