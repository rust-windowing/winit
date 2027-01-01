#![allow(clippy::unnecessary_cast)]

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use dispatch2::MainThreadBound;
use dpi::{
    LogicalInsets, LogicalPosition, LogicalSize, PhysicalInsets, PhysicalPosition, PhysicalSize,
    Position, Size,
};
use objc2::rc::Retained;
use objc2::{MainThreadMarker, class, define_class, msg_send};
use objc2_core_foundation::{CGFloat, CGPoint, CGRect, CGSize};
use objc2_foundation::{NSObject, NSObjectProtocol};
use objc2_ui_kit::{
    UICoordinateSpace, UIResponder, UIScreen, UIScreenOverscanCompensation, UIView,
    UIViewController, UIWindow, UIWindowScene,
};
use tracing::{debug, debug_span, warn};
use winit_core::cursor::Cursor;
use winit_core::error::{CreateWindowError, InvalidInput, NotSupportedError, RequestError};
use winit_core::event::WindowEvent;
use winit_core::icon::Icon;
use winit_core::monitor::{Fullscreen, MonitorHandle as CoreMonitorHandle};
use winit_core::window::{
    CursorGrabMode, ImeCapabilities, ImeRequest, ImeRequestError, ResizeDirection, SafeAreaRegions,
    Theme, UserAttentionType, Window as CoreWindow, WindowAttributes, WindowButtons, WindowId,
    WindowLevel, WindowType,
};

use super::app_state::EventWrapper;
use super::view::WinitView;
use super::view_controller::WinitViewController;
use super::{app_state, monitor};
use crate::event_loop::ActiveEventLoop;
use crate::monitor::MonitorHandle;
use crate::{ScreenEdge, StatusBarStyle, ValidOrientations, WindowAttributesIos, scene};

define_class!(
    #[unsafe(super(UIWindow, UIResponder, NSObject))]
    #[name = "WinitUIWindow"]
    #[derive(Debug, PartialEq, Eq, Hash)]
    pub(crate) struct WinitUIWindow;

    /// This documentation attribute makes rustfmt work for some reason?
    impl WinitUIWindow {
        #[unsafe(method(becomeKeyWindow))]
        fn become_key_window(&self) {
            let _entered = debug_span!("becomeKeyWindow").entered();
            let mtm = MainThreadMarker::new().unwrap();
            if let Some(window_id) = self.focused_window_id() {
                app_state::handle_nonuser_event(mtm, EventWrapper::Window {
                    window_id,
                    event: WindowEvent::Focused(true),
                });
            }
            let _: () = unsafe { msg_send![super(self), becomeKeyWindow] };
        }

        #[unsafe(method(resignKeyWindow))]
        fn resign_key_window(&self) {
            let _entered = debug_span!("resignKeyWindow").entered();
            let mtm = MainThreadMarker::new().unwrap();
            if let Some(window_id) = self.focused_window_id() {
                app_state::handle_nonuser_event(mtm, EventWrapper::Window {
                    window_id,
                    event: WindowEvent::Focused(false),
                });
            }
            let _: () = unsafe { msg_send![super(self), resignKeyWindow] };
        }
    }
);

impl WinitUIWindow {
    pub(crate) fn new(
        mtm: MainThreadMarker,
        window_attributes: &WindowAttributes,
        frame: CGRect,
        view_controller: &UIViewController,
        scene: Option<&UIWindowScene>,
    ) -> Retained<Self> {
        // NOTE: This should only be created after the application has started launching,
        // (`application:willFinishLaunchingWithOptions:` at the earliest), otherwise you'll run
        // into very confusing issues with the window not being properly activated.
        //
        // Winit ensures this by not allowing access to `ActiveEventLoop` before handling events.
        let this: Retained<Self> = match scene {
            Some(scene) => {
                let this: Retained<Self> =
                    unsafe { msg_send![mtm.alloc(), initWithWindowScene: scene] };
                // The window initially covers the scene.
                this.setFrame(frame);
                this
            },
            None => {
                let this: Retained<Self> = unsafe { msg_send![mtm.alloc(), initWithFrame: frame] };
                if scene::uses_scenes() {
                    debug!("no scene is connected, the window is shown once one connects");
                    scene::add_window_without_scene(&this);
                }
                this
            },
        };

        this.setRootViewController(Some(view_controller));

        match window_attributes.fullscreen.clone() {
            Some(Fullscreen::Exclusive(monitor, ref video_mode)) => {
                let monitor = monitor.cast_ref::<MonitorHandle>().unwrap();
                let screen = monitor.ui_screen(mtm);
                if let Some(video_mode) =
                    monitor.video_modes_handles().find(|mode| &mode.mode == video_mode)
                {
                    screen.setCurrentMode(Some(video_mode.screen_mode(mtm)));
                }
                this.move_to_screen(screen);
            },
            Some(Fullscreen::Borderless(Some(ref monitor))) => {
                let monitor = monitor.cast_ref::<MonitorHandle>().unwrap();
                let screen = monitor.ui_screen(mtm);
                this.move_to_screen(screen);
            },
            _ => (),
        }

        this
    }

    /// The id of the winit window whose focus follows this `UIWindow`'s key status: the topmost
    /// view controller presented on the root view controller, i.e. the topmost dialog, or the root
    /// view controller itself if no dialog is presented.
    fn focused_window_id(&self) -> Option<WindowId> {
        let mut view_controller = self.rootViewController()?;
        while let Some(presented) = view_controller.presentedViewController() {
            view_controller = presented;
        }
        let view = view_controller.viewIfLoaded()?;
        view.downcast_ref::<WinitView>().map(|view| view.id())
    }

    /// Moves the window to `screen`, which is slow, so it is avoided if the window is already
    /// there.
    fn move_to_screen(&self, screen: &UIScreen) {
        if *self.screen() != *screen {
            self.setScreen(screen);
        }
    }

    /// The scene the window belongs to, if the application uses scenes.
    fn scene(&self) -> Option<Retained<UIWindowScene>> {
        if scene::uses_scenes() { self.windowScene() } else { None }
    }
}

/// Whether a window shown on `current` can be shown on `requested` instead.
///
/// With scenes, a window is shown on the screen of its scene, and showing it on another screen
/// needs a scene for that screen, which Winit doesn't support.
fn can_show_on(requested: &UIScreen, current: &UIScreen) -> bool {
    if !scene::uses_scenes() || *requested == *current {
        return true;
    }
    warn!("showing a window on another screen is not supported with scenes");
    false
}

pub struct Inner {
    /// The `UIWindow` this window is the root of, or `None` for a dialog, which is presented on
    /// its parent's view controller (inside the parent's `UIWindow`) instead.
    window: Option<Retained<WinitUIWindow>>,
    /// For a dialog: the view controller it is presented on.
    dialog_parent: Option<Retained<UIViewController>>,
    view_controller: Retained<WinitViewController>,
    view: Retained<WinitView>,
    gl_or_metal_backed: bool,
    ime_capabilities: Mutex<Option<ImeCapabilities>>,
}

impl Inner {
    pub fn set_title(&self, _title: &str) {
        debug!("`Window::set_title` is ignored on iOS")
    }

    pub fn set_transparent(&self, _transparent: bool) {
        debug!("`Window::set_transparent` is ignored on iOS")
    }

    pub fn set_blur(&self, _blur: bool) {
        debug!("`Window::set_blur` is ignored on iOS")
    }

    pub fn set_visible(&self, visible: bool) {
        match (&self.window, visible) {
            (Some(window), _) => window.setHidden(!visible),
            (None, true) => self.present_dialog(),
            (None, false) => self.dismiss_dialog(true),
        }
    }

    pub fn is_visible(&self) -> Option<bool> {
        if self.window.is_none() {
            return Some(self.view_controller.presentingViewController().is_some());
        }
        warn!("`Window::is_visible` is ignored on iOS");
        None
    }

    /// The `UIWindow` this window is shown in: its own, or for a dialog its parent's (if the
    /// dialog is currently presented).
    fn ui_window(&self) -> Option<Retained<UIWindow>> {
        match &self.window {
            Some(window) => Some(window.clone().into_super()),
            None => self.view.window(),
        }
    }

    /// Presents this dialog on its parent, unless it already is.
    fn present_dialog(&self) {
        let Some(parent) = &self.dialog_parent else { return };
        if self.view_controller.presentingViewController().is_some() {
            return;
        }
        // A view controller can only present one view controller at a time, so present on top of
        // whatever is already presented on the parent.
        let mut presenter = parent.clone();
        while let Some(presented) = presenter.presentedViewController() {
            presenter = presented;
        }
        if presenter.isBeingDismissed() {
            warn!("can't present a dialog on a dialog that is being dismissed");
            return;
        }
        presenter.presentViewController_animated_completion(&self.view_controller, true, None);
    }

    /// Dismisses this dialog (and the dialogs presented on it), if it is presented.
    fn dismiss_dialog(&self, hiding: bool) {
        // Dismissing goes through the presenting view controller: calling it on the dialog itself
        // would only dismiss the dialogs presented on top of it.
        let Some(presenter) = self.view_controller.presentingViewController() else { return };
        self.view_controller.set_hiding(hiding);
        presenter.dismissViewControllerAnimated_completion(true, None);
    }

    pub fn request_redraw(&self) {
        if self.gl_or_metal_backed {
            let mtm = MainThreadMarker::new().unwrap();
            // `setNeedsDisplay` does nothing on UIViews which are directly backed by CAEAGLLayer or
            // CAMetalLayer. Ordinarily the OS sets up a bunch of UIKit state before
            // calling drawRect: on a UIView, but when using raw or gl/metal for drawing
            // this work is completely avoided.
            //
            // The docs for `setNeedsDisplay` don't mention `CAMetalLayer`; however, this has been
            // confirmed via testing.
            //
            // https://developer.apple.com/documentation/uikit/uiview/1622437-setneedsdisplay?language=objc
            app_state::queue_gl_or_metal_redraw(mtm, self.view.id());
        } else {
            self.view.setNeedsDisplay();
        }
    }

    pub fn pre_present_notify(&self) {}

    pub fn surface_position(&self) -> PhysicalPosition<i32> {
        // A dialog has no decorations around its view.
        let Some(window) = &self.window else { return PhysicalPosition::new(0, 0) };
        let view_position = self.view.frame().origin;
        let position = window.convertPoint_fromView(view_position, Some(&self.view));
        let position = LogicalPosition::new(position.x, position.y);
        position.to_physical(self.scale_factor())
    }

    pub fn outer_position(&self) -> Result<PhysicalPosition<i32>, RequestError> {
        let screen_frame = self.screen_frame();
        let position =
            LogicalPosition { x: screen_frame.origin.x as f64, y: screen_frame.origin.y as f64 };
        Ok(position.to_physical(self.scale_factor()))
    }

    pub fn set_outer_position(&self, physical_position: Position) {
        let Some(window) = &self.window else {
            debug!("`Window::set_outer_position` is ignored for dialogs on iOS");
            return;
        };
        let scale_factor = self.scale_factor();
        let position = physical_position.to_logical::<f64>(scale_factor);
        let screen_frame = self.screen_frame();
        let new_screen_frame = CGRect {
            origin: CGPoint { x: position.x as _, y: position.y as _ },
            size: screen_frame.size,
        };
        let screen_space = window.screen().coordinateSpace();
        let bounds = window.convertRect_fromCoordinateSpace(new_screen_frame, &screen_space);
        window.setBounds(bounds);
    }

    pub fn surface_size(&self) -> PhysicalSize<u32> {
        let frame = self.view.frame();
        let size = LogicalSize::new(frame.size.width, frame.size.height);
        size.to_physical(self.scale_factor())
    }

    pub fn outer_size(&self) -> PhysicalSize<u32> {
        let Some(window) = &self.window else { return self.surface_size() };
        let frame = window.frame();
        let size = LogicalSize::new(frame.size.width, frame.size.height);
        size.to_physical(self.scale_factor())
    }

    pub fn request_surface_size(&self, _size: Size) -> Option<PhysicalSize<u32>> {
        Some(self.surface_size())
    }

    pub fn safe_area(&self, regions: SafeAreaRegions) -> PhysicalInsets<u32> {
        let mut insets = LogicalInsets::new(0.0, 0.0, 0.0, 0.0);
        if regions.contains(SafeAreaRegions::SYSTEM) {
            let system = self.view.safeAreaInsets();
            insets = LogicalInsets::new(system.top, system.left, system.bottom, system.right);
        }
        if regions.contains(SafeAreaRegions::KEYBOARD) {
            insets.bottom = insets.bottom.max(self.view_controller.keyboard_inset());
        }
        insets.to_physical(self.scale_factor())
    }

    pub fn set_min_surface_size(&self, _dimensions: Option<Size>) {
        warn!("`Window::set_min_surface_size` is ignored on iOS")
    }

    pub fn set_max_surface_size(&self, _dimensions: Option<Size>) {
        warn!("`Window::set_max_surface_size` is ignored on iOS")
    }

    pub fn surface_resize_increments(&self) -> Option<PhysicalSize<u32>> {
        None
    }

    #[inline]
    pub fn set_surface_resize_increments(&self, _increments: Option<Size>) {
        warn!("`Window::set_surface_resize_increments` is ignored on iOS")
    }

    pub fn set_resizable(&self, _resizable: bool) {
        warn!("`Window::set_resizable` is ignored on iOS")
    }

    pub fn is_resizable(&self) -> bool {
        warn!("`Window::is_resizable` is ignored on iOS");
        false
    }

    #[inline]
    pub fn set_enabled_buttons(&self, _buttons: WindowButtons) {
        warn!("`Window::set_enabled_buttons` is ignored on iOS");
    }

    #[inline]
    pub fn enabled_buttons(&self) -> WindowButtons {
        warn!("`Window::enabled_buttons` is ignored on iOS");
        WindowButtons::all()
    }

    pub fn scale_factor(&self) -> f64 {
        self.view.contentScaleFactor() as _
    }

    pub fn set_cursor(&self, _cursor: Cursor) {
        debug!("`Window::set_cursor` ignored on iOS")
    }

    pub fn set_cursor_position(&self, _position: Position) -> Result<(), NotSupportedError> {
        Err(NotSupportedError::new("set_cursor_position is not supported"))
    }

    pub fn set_cursor_grab(&self, _: CursorGrabMode) -> Result<(), NotSupportedError> {
        Err(NotSupportedError::new("set_cursor_grab is not supported"))
    }

    pub fn set_cursor_visible(&self, _visible: bool) {
        debug!("`Window::set_cursor_visible` is ignored on iOS")
    }

    pub fn drag_window(&self) -> Result<(), NotSupportedError> {
        Err(NotSupportedError::new("drag_window is not supported"))
    }

    pub fn drag_resize_window(&self, _direction: ResizeDirection) -> Result<(), NotSupportedError> {
        Err(NotSupportedError::new("drag_resize_window is not supported"))
    }

    #[inline]
    pub fn show_window_menu(&self, _position: Position) {}

    pub fn set_cursor_hittest(&self, _hittest: bool) -> Result<(), NotSupportedError> {
        Err(NotSupportedError::new("set_cursor_hittest is not supported"))
    }

    pub fn set_minimized(&self, _minimized: bool) {
        warn!("`Window::set_minimized` is ignored on iOS")
    }

    pub fn is_minimized(&self) -> Option<bool> {
        warn!("`Window::is_minimized` is ignored on iOS");
        None
    }

    pub fn set_maximized(&self, _maximized: bool) {
        warn!("`Window::set_maximized` is ignored on iOS")
    }

    pub fn is_maximized(&self) -> bool {
        warn!("`Window::is_maximized` is ignored on iOS");
        false
    }

    pub(crate) fn set_fullscreen(&self, monitor: Option<Fullscreen>) {
        let Some(window) = &self.window else {
            warn!("`Window::set_fullscreen` is ignored for dialogs on iOS");
            return;
        };
        let mtm = MainThreadMarker::new().unwrap();
        let current = window.screen();
        let uiscreen = match &monitor {
            Some(Fullscreen::Exclusive(monitor, video_mode)) => {
                let monitor = monitor.cast_ref::<MonitorHandle>().unwrap();
                let uiscreen = monitor.ui_screen(mtm);
                if !can_show_on(uiscreen, &current) {
                    current
                } else {
                    if let Some(video_mode) =
                        monitor.video_modes_handles().find(|mode| &mode.mode == video_mode)
                    {
                        uiscreen.setCurrentMode(Some(video_mode.screen_mode(mtm)));
                    }
                    uiscreen.clone()
                }
            },
            Some(Fullscreen::Borderless(Some(monitor))) => {
                let uiscreen = monitor.cast_ref::<MonitorHandle>().unwrap().ui_screen(mtm);
                if can_show_on(uiscreen, &current) { uiscreen.clone() } else { current }
            },
            Some(_) => current,
            None => {
                warn!("`Window::set_fullscreen(None)` ignored on iOS");
                return;
            },
        };

        window.move_to_screen(&uiscreen);

        let bounds = scene::available_bounds(window.scene().as_deref(), &uiscreen);
        window.setFrame(bounds);

        // For external displays, we must disable overscan compensation or
        // the displayed image will have giant black bars surrounding it on
        // each side
        uiscreen.setOverscanCompensation(UIScreenOverscanCompensation::None);
    }

    pub(crate) fn fullscreen(&self) -> Option<Fullscreen> {
        let window = self.window.as_ref()?;
        let mtm = MainThreadMarker::new().unwrap();
        let monitor = self.current_monitor_inner();
        let uiscreen = monitor.ui_screen(mtm);
        // With scenes, the window can cover its scene, in the scene's coordinates.
        let (screen_space_bounds, screen_bounds) = match window.scene() {
            Some(scene) => (window.frame(), scene::available_bounds(Some(&scene), uiscreen)),
            None => (self.screen_frame(), uiscreen.bounds()),
        };

        // TODO: track fullscreen instead of relying on brittle float comparisons
        if screen_space_bounds.origin.x == screen_bounds.origin.x
            && screen_space_bounds.origin.y == screen_bounds.origin.y
            && screen_space_bounds.size.width == screen_bounds.size.width
            && screen_space_bounds.size.height == screen_bounds.size.height
        {
            Some(Fullscreen::Borderless(Some(CoreMonitorHandle(Arc::new(monitor)))))
        } else {
            None
        }
    }

    pub fn set_decorations(&self, _decorations: bool) {}

    pub fn is_decorated(&self) -> bool {
        true
    }

    pub fn set_window_level(&self, _level: WindowLevel) {
        warn!("`Window::set_window_level` is ignored on iOS")
    }

    pub fn set_window_icon(&self, _icon: Option<Icon>) {
        warn!("`Window::set_window_icon` is ignored on iOS")
    }

    /// Show / hide the keyboard. To show the keyboard, we call `becomeFirstResponder`,
    /// requesting focus for the [WinitView]. Since [WinitView] implements
    /// [objc2_ui_kit::UIKeyInput], the keyboard will be shown.
    /// <https://developer.apple.com/documentation/uikit/uiresponder/1621113-becomefirstresponder>
    fn request_ime_update(&self, request: ImeRequest) -> Result<(), ImeRequestError> {
        let mut current_caps = self.ime_capabilities.lock().unwrap();
        match request {
            ImeRequest::Enable(enable) => {
                let (capabilities, _) = enable.into_raw();
                if current_caps.is_some() {
                    return Err(ImeRequestError::AlreadyEnabled);
                }
                *current_caps = Some(capabilities);

                self.view.becomeFirstResponder();
            },
            ImeRequest::Update(_) => {
                if current_caps.is_none() {
                    return Err(ImeRequestError::NotEnabled);
                }
            },
            ImeRequest::Disable => {
                *current_caps = None;
                self.view.resignFirstResponder();
            },
            _ => return Err(ImeRequestError::NotSupported),
        }

        Ok(())
    }

    fn ime_capabilities(&self) -> Option<ImeCapabilities> {
        *self.ime_capabilities.lock().unwrap()
    }

    pub fn focus_window(&self) {
        warn!("`Window::set_focus` is ignored on iOS")
    }

    pub fn request_user_attention(&self, _request_type: Option<UserAttentionType>) {
        warn!("`Window::request_user_attention` is ignored on iOS")
    }

    // Allow directly accessing the current monitor internally without unwrapping.
    fn current_monitor_inner(&self) -> MonitorHandle {
        match self.ui_window() {
            Some(window) => MonitorHandle::new(window.screen()),
            #[allow(deprecated)]
            None => MonitorHandle::new(UIScreen::mainScreen(MainThreadMarker::new().unwrap())),
        }
    }

    pub fn current_monitor(&self) -> Option<MonitorHandle> {
        Some(self.current_monitor_inner())
    }

    pub fn available_monitors(&self) -> VecDeque<MonitorHandle> {
        monitor::uiscreens(MainThreadMarker::new().unwrap())
    }

    pub fn primary_monitor(&self) -> Option<MonitorHandle> {
        #[allow(deprecated)]
        Some(MonitorHandle::new(UIScreen::mainScreen(MainThreadMarker::new().unwrap())))
    }

    pub fn id(&self) -> WindowId {
        self.view.id()
    }

    pub fn raw_window_handle_rwh_06(&self) -> rwh_06::RawWindowHandle {
        let mut window_handle = rwh_06::UiKitWindowHandle::new({
            let ui_view = Retained::as_ptr(&self.view) as _;
            std::ptr::NonNull::new(ui_view).expect("Retained<T> should never be null")
        });
        window_handle.ui_view_controller =
            std::ptr::NonNull::new(Retained::as_ptr(&self.view_controller) as _);
        rwh_06::RawWindowHandle::UiKit(window_handle)
    }

    pub fn theme(&self) -> Option<Theme> {
        warn!("`Window::theme` is ignored on iOS");
        None
    }

    pub fn set_content_protected(&self, _protected: bool) {}

    pub fn has_focus(&self) -> bool {
        // A view controller that presents a dialog has lost the focus to it.
        self.view_controller.presentedViewController().is_none()
            && self.ui_window().is_some_and(|window| window.isKeyWindow())
    }

    #[inline]
    pub fn set_theme(&self, _theme: Option<Theme>) {
        warn!("`Window::set_theme` is ignored on iOS");
    }

    pub fn title(&self) -> String {
        warn!("`Window::title` is ignored on iOS");
        String::new()
    }

    pub fn reset_dead_keys(&self) {
        // Noop
    }
}

#[derive(Debug)]
pub struct Window {
    inner: MainThreadBound<Inner>,
}

impl Window {
    pub(crate) fn new(
        event_loop: &ActiveEventLoop,
        mut window_attributes: WindowAttributes,
    ) -> Result<Window, CreateWindowError> {
        let mtm = event_loop.mtm;

        let dialog_parent = match window_attributes.window_type() {
            WindowType::Window => None,
            WindowType::Popup => return Err(CreateWindowError::PopupNotSupported),
            WindowType::Dialog => Some(dialog_parent(&window_attributes)?),
            _ => panic!("Unknown WindowType"),
        };

        if window_attributes.min_surface_size.is_some() {
            warn!("`WindowAttributes::min_surface_size` is ignored on iOS");
        }
        if window_attributes.max_surface_size.is_some() {
            warn!("`WindowAttributes::max_surface_size` is ignored on iOS");
        }

        let ios_attributes = window_attributes
            .platform
            .take()
            .and_then(|attrs| attrs.cast::<WindowAttributesIos>().ok())
            .unwrap_or_default();

        // TODO: transparency, visible

        let scene = scene::application_scene(mtm);
        #[allow(deprecated)]
        let default_screen = match &scene {
            Some(scene) => scene.screen(),
            None => UIScreen::mainScreen(mtm),
        };
        let fullscreen = window_attributes.fullscreen.clone();
        let screen = match fullscreen {
            Some(Fullscreen::Exclusive(ref monitor, _))
            | Some(Fullscreen::Borderless(Some(ref monitor))) => {
                let monitor = monitor.cast_ref::<MonitorHandle>().unwrap();
                monitor.ui_screen(mtm).clone()
            },
            _ => default_screen.clone(),
        };
        let screen = if can_show_on(&screen, &default_screen) {
            screen
        } else {
            // Neither move the window nor change the screen's video mode.
            window_attributes.fullscreen = Some(Fullscreen::Borderless(None));
            default_screen
        };

        let screen_bounds = scene::available_bounds(scene.as_deref(), &screen);

        let frame = match window_attributes.surface_size {
            Some(dim) => {
                let scale_factor = screen.scale();
                let size = dim.to_logical::<f64>(scale_factor as f64);
                CGRect {
                    origin: screen_bounds.origin,
                    size: CGSize { width: size.width as _, height: size.height as _ },
                }
            },
            None => screen_bounds,
        };

        let view = WinitView::new(mtm, ios_attributes.scale_factor, frame);

        let gl_or_metal_backed =
            view.isKindOfClass(class!(CAMetalLayer)) || view.isKindOfClass(class!(CAEAGLLayer));

        let view_controller = WinitViewController::new(mtm, &ios_attributes, &view);

        let window = if dialog_parent.is_some() {
            view_controller.configure_as_dialog(window_attributes.modal);
            if let Some(size) = window_attributes.surface_size {
                let size = size.to_logical::<f64>(screen.scale() as f64);
                view_controller.setPreferredContentSize(CGSize::new(size.width, size.height));
            }
            None
        } else {
            let window = WinitUIWindow::new(
                mtm,
                &window_attributes,
                frame,
                &view_controller,
                scene.as_deref(),
            );
            window.makeKeyAndVisible();
            Some(window)
        };

        let inner = Inner {
            window,
            dialog_parent,
            view_controller,
            view,
            gl_or_metal_backed,
            ime_capabilities: Default::default(),
        };
        if inner.window.is_none() && window_attributes.visible {
            inner.present_dialog();
        }
        Ok(Window { inner: MainThreadBound::new(inner, mtm) })
    }

    pub(crate) fn maybe_wait_on_main<R: Send>(&self, f: impl FnOnce(&Inner) -> R + Send) -> R {
        self.inner.get_on_main(|inner| f(inner))
    }

    #[inline]
    pub(crate) fn raw_window_handle_rwh_06(
        &self,
    ) -> Result<rwh_06::RawWindowHandle, rwh_06::HandleError> {
        if let Some(mtm) = MainThreadMarker::new() {
            Ok(self.inner.get(mtm).raw_window_handle_rwh_06())
        } else {
            Err(rwh_06::HandleError::Unavailable)
        }
    }

    #[inline]
    pub(crate) fn raw_display_handle_rwh_06(
        &self,
    ) -> Result<rwh_06::RawDisplayHandle, rwh_06::HandleError> {
        Ok(rwh_06::RawDisplayHandle::UiKit(rwh_06::UiKitDisplayHandle::new()))
    }
}

/// The view controller a dialog is presented on, from the parent window set via
/// `WindowAttributes::with_parent_window`.
fn dialog_parent(
    window_attributes: &WindowAttributes,
) -> Result<Retained<UIViewController>, CreateWindowError> {
    let handle = match window_attributes.parent_window() {
        Some(rwh_06::RawWindowHandle::UiKit(handle)) => handle,
        Some(raw) => panic!("invalid raw window handle {raw:?} on iOS"),
        None => return Err(InvalidInput::new("a dialog requires a parent window").into()),
    };

    if let Some(view_controller) = handle.ui_view_controller {
        // SAFETY: The caller of `with_parent_window` ensures the handle is valid.
        let view_controller =
            unsafe { Retained::retain(view_controller.as_ptr().cast::<UIViewController>()) };
        return view_controller.ok_or_else(|| InvalidInput::new("invalid parent window").into());
    }

    // The handle has no view controller: use the one owning the view (the first view controller
    // in its responder chain).
    // SAFETY: The caller of `with_parent_window` ensures the handle is valid.
    let view = unsafe { Retained::retain(handle.ui_view.as_ptr().cast::<UIView>()) }
        .ok_or_else(|| InvalidInput::new("invalid parent window"))?;
    let mut responder = view.nextResponder();
    while let Some(current) = responder {
        match current.downcast::<UIViewController>() {
            Ok(view_controller) => return Ok(view_controller),
            Err(current) => responder = current.nextResponder(),
        }
    }
    Err(InvalidInput::new("the parent window's view has no view controller").into())
}

impl rwh_06::HasDisplayHandle for Window {
    fn display_handle(&self) -> Result<rwh_06::DisplayHandle<'_>, rwh_06::HandleError> {
        let raw = self.raw_display_handle_rwh_06()?;
        unsafe { Ok(rwh_06::DisplayHandle::borrow_raw(raw)) }
    }
}

impl rwh_06::HasWindowHandle for Window {
    fn window_handle(&self) -> Result<rwh_06::WindowHandle<'_>, rwh_06::HandleError> {
        let raw = self.raw_window_handle_rwh_06()?;
        unsafe { Ok(rwh_06::WindowHandle::borrow_raw(raw)) }
    }
}

impl CoreWindow for Window {
    fn window_type(&self) -> WindowType {
        self.maybe_wait_on_main(|delegate| {
            if delegate.view_controller.is_dialog() {
                WindowType::Dialog
            } else {
                WindowType::Window
            }
        })
    }

    fn id(&self) -> winit_core::window::WindowId {
        self.maybe_wait_on_main(|delegate| delegate.id())
    }

    fn scale_factor(&self) -> f64 {
        self.maybe_wait_on_main(|delegate| delegate.scale_factor())
    }

    fn request_redraw(&self) {
        self.maybe_wait_on_main(|delegate| delegate.request_redraw());
    }

    fn pre_present_notify(&self) {
        self.maybe_wait_on_main(|delegate| delegate.pre_present_notify());
    }

    fn reset_dead_keys(&self) {
        self.maybe_wait_on_main(|delegate| delegate.reset_dead_keys());
    }

    fn surface_position(&self) -> PhysicalPosition<i32> {
        self.maybe_wait_on_main(|delegate| delegate.surface_position())
    }

    fn outer_position(&self) -> Result<PhysicalPosition<i32>, RequestError> {
        self.maybe_wait_on_main(|delegate| delegate.outer_position())
    }

    fn set_outer_position(&self, position: Position) {
        self.maybe_wait_on_main(|delegate| delegate.set_outer_position(position));
    }

    fn surface_size(&self) -> PhysicalSize<u32> {
        self.maybe_wait_on_main(|delegate| delegate.surface_size())
    }

    fn request_surface_size(&self, size: Size) -> Option<PhysicalSize<u32>> {
        self.maybe_wait_on_main(|delegate| delegate.request_surface_size(size))
    }

    fn outer_size(&self) -> PhysicalSize<u32> {
        self.maybe_wait_on_main(|delegate| delegate.outer_size())
    }

    fn safe_area(&self, regions: SafeAreaRegions) -> PhysicalInsets<u32> {
        self.maybe_wait_on_main(|delegate| delegate.safe_area(regions))
    }

    fn set_min_surface_size(&self, min_size: Option<Size>) {
        self.maybe_wait_on_main(|delegate| delegate.set_min_surface_size(min_size))
    }

    fn set_max_surface_size(&self, max_size: Option<Size>) {
        self.maybe_wait_on_main(|delegate| delegate.set_max_surface_size(max_size));
    }

    fn surface_resize_increments(&self) -> Option<PhysicalSize<u32>> {
        self.maybe_wait_on_main(|delegate| delegate.surface_resize_increments())
    }

    fn set_surface_resize_increments(&self, increments: Option<Size>) {
        self.maybe_wait_on_main(|delegate| delegate.set_surface_resize_increments(increments));
    }

    fn set_title(&self, title: &str) {
        self.maybe_wait_on_main(|delegate| delegate.set_title(title));
    }

    fn set_transparent(&self, transparent: bool) {
        self.maybe_wait_on_main(|delegate| delegate.set_transparent(transparent));
    }

    fn set_blur(&self, blur: bool) {
        self.maybe_wait_on_main(|delegate| delegate.set_blur(blur));
    }

    fn set_visible(&self, visible: bool) {
        self.maybe_wait_on_main(|delegate| delegate.set_visible(visible));
    }

    fn is_visible(&self) -> Option<bool> {
        self.maybe_wait_on_main(|delegate| delegate.is_visible())
    }

    fn set_resizable(&self, resizable: bool) {
        self.maybe_wait_on_main(|delegate| delegate.set_resizable(resizable))
    }

    fn is_resizable(&self) -> bool {
        self.maybe_wait_on_main(|delegate| delegate.is_resizable())
    }

    fn set_enabled_buttons(&self, buttons: WindowButtons) {
        self.maybe_wait_on_main(|delegate| delegate.set_enabled_buttons(buttons))
    }

    fn enabled_buttons(&self) -> WindowButtons {
        self.maybe_wait_on_main(|delegate| delegate.enabled_buttons())
    }

    fn set_minimized(&self, minimized: bool) {
        self.maybe_wait_on_main(|delegate| delegate.set_minimized(minimized));
    }

    fn is_minimized(&self) -> Option<bool> {
        self.maybe_wait_on_main(|delegate| delegate.is_minimized())
    }

    fn set_maximized(&self, maximized: bool) {
        self.maybe_wait_on_main(|delegate| delegate.set_maximized(maximized));
    }

    fn is_maximized(&self) -> bool {
        self.maybe_wait_on_main(|delegate| delegate.is_maximized())
    }

    fn set_fullscreen(&self, fullscreen: Option<Fullscreen>) {
        self.maybe_wait_on_main(|delegate| delegate.set_fullscreen(fullscreen))
    }

    fn fullscreen(&self) -> Option<Fullscreen> {
        self.maybe_wait_on_main(|delegate| delegate.fullscreen())
    }

    fn set_decorations(&self, decorations: bool) {
        self.maybe_wait_on_main(|delegate| delegate.set_decorations(decorations));
    }

    fn is_decorated(&self) -> bool {
        self.maybe_wait_on_main(|delegate| delegate.is_decorated())
    }

    fn set_window_level(&self, level: WindowLevel) {
        self.maybe_wait_on_main(|delegate| delegate.set_window_level(level));
    }

    fn set_window_icon(&self, window_icon: Option<Icon>) {
        self.maybe_wait_on_main(|delegate| delegate.set_window_icon(window_icon));
    }

    fn request_ime_update(&self, request: ImeRequest) -> Result<(), ImeRequestError> {
        self.maybe_wait_on_main(|delegate| delegate.request_ime_update(request))
    }

    fn ime_capabilities(&self) -> Option<ImeCapabilities> {
        self.maybe_wait_on_main(|delegate| delegate.ime_capabilities())
    }

    fn focus_window(&self) {
        self.maybe_wait_on_main(|delegate| delegate.focus_window());
    }

    fn has_focus(&self) -> bool {
        self.maybe_wait_on_main(|delegate| delegate.has_focus())
    }

    fn request_user_attention(&self, request_type: Option<UserAttentionType>) {
        self.maybe_wait_on_main(|delegate| delegate.request_user_attention(request_type));
    }

    fn set_theme(&self, theme: Option<Theme>) {
        self.maybe_wait_on_main(|delegate| delegate.set_theme(theme));
    }

    fn theme(&self) -> Option<Theme> {
        self.maybe_wait_on_main(|delegate| delegate.theme())
    }

    fn set_content_protected(&self, protected: bool) {
        self.maybe_wait_on_main(|delegate| delegate.set_content_protected(protected));
    }

    fn title(&self) -> String {
        self.maybe_wait_on_main(|delegate| delegate.title())
    }

    fn set_cursor(&self, cursor: Cursor) {
        self.maybe_wait_on_main(|delegate| delegate.set_cursor(cursor));
    }

    fn set_cursor_position(&self, position: Position) -> Result<(), RequestError> {
        Ok(self.maybe_wait_on_main(|delegate| delegate.set_cursor_position(position))?)
    }

    fn set_cursor_grab(
        &self,
        mode: winit_core::window::CursorGrabMode,
    ) -> Result<(), RequestError> {
        Ok(self.maybe_wait_on_main(|delegate| delegate.set_cursor_grab(mode))?)
    }

    fn set_cursor_visible(&self, visible: bool) {
        self.maybe_wait_on_main(|delegate| delegate.set_cursor_visible(visible))
    }

    fn drag_window(&self) -> Result<(), RequestError> {
        Ok(self.maybe_wait_on_main(|delegate| delegate.drag_window())?)
    }

    fn drag_resize_window(
        &self,
        direction: winit_core::window::ResizeDirection,
    ) -> Result<(), RequestError> {
        Ok(self.maybe_wait_on_main(|delegate| delegate.drag_resize_window(direction))?)
    }

    fn show_window_menu(&self, position: Position) {
        self.maybe_wait_on_main(|delegate| delegate.show_window_menu(position))
    }

    fn set_cursor_hittest(&self, hittest: bool) -> Result<(), RequestError> {
        Ok(self.maybe_wait_on_main(|delegate| delegate.set_cursor_hittest(hittest))?)
    }

    fn current_monitor(&self) -> Option<CoreMonitorHandle> {
        self.maybe_wait_on_main(|delegate| {
            delegate.current_monitor().map(|monitor| CoreMonitorHandle(Arc::new(monitor)))
        })
    }

    fn available_monitors(&self) -> Box<dyn Iterator<Item = CoreMonitorHandle>> {
        self.maybe_wait_on_main(|delegate| {
            Box::new(
                delegate
                    .available_monitors()
                    .into_iter()
                    .map(|monitor| CoreMonitorHandle(Arc::new(monitor))),
            )
        })
    }

    fn primary_monitor(&self) -> Option<CoreMonitorHandle> {
        self.maybe_wait_on_main(|delegate| {
            delegate.primary_monitor().map(|monitor| CoreMonitorHandle(Arc::new(monitor)))
        })
    }

    fn rwh_06_display_handle(&self) -> &dyn rwh_06::HasDisplayHandle {
        self
    }

    fn rwh_06_window_handle(&self) -> &dyn rwh_06::HasWindowHandle {
        self
    }
}

// WindowExtIOS
impl Inner {
    pub fn set_scale_factor(&self, scale_factor: f64) {
        assert!(
            dpi::validate_scale_factor(scale_factor),
            "`WindowExtIOS::set_scale_factor` received an invalid hidpi factor"
        );
        let scale_factor = scale_factor as CGFloat;
        self.view.setContentScaleFactor(scale_factor);
    }

    pub fn set_valid_orientations(&self, valid_orientations: ValidOrientations) {
        self.view_controller.set_supported_interface_orientations(
            MainThreadMarker::new().unwrap(),
            valid_orientations,
        );
    }

    pub fn set_prefers_home_indicator_hidden(&self, hidden: bool) {
        self.view_controller.set_prefers_home_indicator_auto_hidden(hidden);
    }

    pub fn set_preferred_screen_edges_deferring_system_gestures(&self, edges: ScreenEdge) {
        self.view_controller.set_preferred_screen_edges_deferring_system_gestures(edges);
    }

    pub fn set_prefers_status_bar_hidden(&self, hidden: bool) {
        self.view_controller.set_prefers_status_bar_hidden(hidden);
    }

    pub fn set_preferred_status_bar_style(&self, status_bar_style: StatusBarStyle) {
        self.view_controller.set_preferred_status_bar_style(status_bar_style);
    }

    pub fn recognize_pinch_gesture(&self, should_recognize: bool) {
        self.view.recognize_pinch_gesture(should_recognize);
    }

    pub fn recognize_pan_gesture(
        &self,
        should_recognize: bool,
        minimum_number_of_touches: u8,
        maximum_number_of_touches: u8,
    ) {
        self.view.recognize_pan_gesture(
            should_recognize,
            minimum_number_of_touches,
            maximum_number_of_touches,
        );
    }

    pub fn recognize_doubletap_gesture(&self, should_recognize: bool) {
        self.view.recognize_doubletap_gesture(should_recognize);
    }

    pub fn recognize_rotation_gesture(&self, should_recognize: bool) {
        self.view.recognize_rotation_gesture(should_recognize);
    }
}

impl Inner {
    fn screen_frame(&self) -> CGRect {
        let screen_space = self
            .current_monitor_inner()
            .ui_screen(MainThreadMarker::from(&*self.view))
            .coordinateSpace();
        match &self.window {
            Some(window) => window.convertRect_toCoordinateSpace(window.frame(), &screen_space),
            // A dialog's frame is its view's frame.
            None => self.view.convertRect_toCoordinateSpace(self.view.bounds(), &screen_space),
        }
    }
}

impl Drop for Inner {
    fn drop(&mut self) {
        // A presented dialog is retained by its presenter, so dismiss it explicitly. This is
        // reported as `WindowEvent::Destroyed` once the dialog is gone.
        if self.window.is_none() {
            self.dismiss_dialog(false);
        }
    }
}
