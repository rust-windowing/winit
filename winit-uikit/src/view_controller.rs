use std::cell::Cell;

use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
#[cfg(not(target_os = "tvos"))]
use objc2::sel;
use objc2::{DefinedClass, MainThreadMarker, define_class, msg_send};
use objc2_core_foundation::CGFloat;
#[cfg(not(target_os = "tvos"))]
use objc2_core_foundation::CGRect;
#[cfg(not(target_os = "tvos"))]
use objc2_foundation::{NSNotification, NSNotificationCenter, NSValue};
use objc2_foundation::{NSObject, NSObjectProtocol};
use objc2_ui_kit::{
    UIAdaptivePresentationControllerDelegate, UIDevice, UIInterfaceOrientationMask,
    UIModalPresentationStyle, UIPresentationController, UIRectEdge, UIResponder, UIStatusBarStyle,
    UIUserInterfaceIdiom, UIView, UIViewController,
};
#[cfg(not(target_os = "tvos"))]
use objc2_ui_kit::{
    UICoordinateSpace, UIKeyboardDidChangeFrameNotification, UIKeyboardFrameEndUserInfoKey,
    UIKeyboardWillChangeFrameNotification, UISheetPresentationControllerDetentIdentifierLarge,
};
use tracing::{debug_span, trace_span};
use winit_core::event::WindowEvent;
use winit_core::window::{SafeAreaRegions, WindowId};

use crate::app_state::{self, EventWrapper};
use crate::view::WinitView;
use crate::{ScreenEdge, StatusBarStyle, ValidOrientations, WindowAttributesIos};

pub struct ViewControllerState {
    prefers_status_bar_hidden: Cell<bool>,
    preferred_status_bar_style: Cell<UIStatusBarStyle>,
    prefers_home_indicator_auto_hidden: Cell<bool>,
    supported_orientations: Cell<UIInterfaceOrientationMask>,
    preferred_screen_edges_deferring_system_gestures: Cell<UIRectEdge>,
    /// How far the on-screen keyboard extends over the bottom of the view, in logical points.
    keyboard_inset: Cell<CGFloat>,
    /// Whether this view controller backs a [`WindowType::Dialog`], i.e. is presented on its
    /// parent's view controller instead of being the root of its own `UIWindow`.
    ///
    /// [`WindowType::Dialog`]: winit_core::window::WindowType::Dialog
    is_dialog: Cell<bool>,
    /// Set while the application hides the dialog (`Window::set_visible(false)`), so that the
    /// resulting dismissal isn't reported as [`WindowEvent::Destroyed`].
    hiding: Cell<bool>,
}

define_class!(
    #[unsafe(super(UIViewController, UIResponder, NSObject))]
    #[name = "WinitUIViewController"]
    #[ivars = ViewControllerState]
    pub(crate) struct WinitViewController;

    /// This documentation attribute makes rustfmt work for some reason?
    impl WinitViewController {
        #[unsafe(method(shouldAutorotate))]
        fn should_autorotate(&self) -> bool {
            let _entered = trace_span!("shouldAutorotate").entered();
            true
        }

        #[unsafe(method(prefersStatusBarHidden))]
        fn prefers_status_bar_hidden(&self) -> bool {
            let _entered = trace_span!("prefersStatusBarHidden").entered();
            self.ivars().prefers_status_bar_hidden.get()
        }

        #[unsafe(method(preferredStatusBarStyle))]
        fn preferred_status_bar_style(&self) -> UIStatusBarStyle {
            let _entered = trace_span!("preferredStatusBarStyle").entered();
            self.ivars().preferred_status_bar_style.get()
        }

        #[unsafe(method(prefersHomeIndicatorAutoHidden))]
        fn prefers_home_indicator_auto_hidden(&self) -> bool {
            let _entered = trace_span!("prefersHomeIndicatorAutoHidden").entered();
            self.ivars().prefers_home_indicator_auto_hidden.get()
        }

        #[unsafe(method(supportedInterfaceOrientations))]
        fn supported_orientations(&self) -> UIInterfaceOrientationMask {
            let _entered = trace_span!("supportedInterfaceOrientations").entered();
            self.ivars().supported_orientations.get()
        }

        #[unsafe(method(preferredScreenEdgesDeferringSystemGestures))]
        fn preferred_screen_edges_deferring_system_gestures(&self) -> UIRectEdge {
            let _entered = trace_span!("preferredScreenEdgesDeferringSystemGestures").entered();
            self.ivars().preferred_screen_edges_deferring_system_gestures.get()
        }

        #[unsafe(method(viewDidAppear:))]
        fn view_did_appear(&self, animated: bool) {
            let _entered = debug_span!("viewDidAppear:").entered();
            let _: () = unsafe { msg_send![super(self), viewDidAppear: animated] };
            if !self.ivars().is_dialog.get() {
                return;
            }
            // The dialog takes the focus from the view controller it is presented on.
            let mut events = Vec::new();
            if let Some(presenter) = self.presentingViewController().and_then(|vc| winit_id(&vc)) {
                events.push(focused(presenter, false));
            }
            if let Some(id) = winit_id(self) {
                events.push(focused(id, true));
            }
            app_state::handle_nonuser_events(MainThreadMarker::from(self), events);
        }

        #[unsafe(method(viewWillDisappear:))]
        fn view_will_disappear(&self, animated: bool) {
            let _entered = debug_span!("viewWillDisappear:").entered();
            let _: () = unsafe { msg_send![super(self), viewWillDisappear: animated] };
            if !self.ivars().is_dialog.get() {
                return;
            }
            // Hand the focus back to the view controller the dialog is presented on.
            let mut events = Vec::new();
            if let Some(id) = winit_id(self) {
                events.push(focused(id, false));
            }
            if let Some(presenter) = self.presentingViewController() {
                let presenter_is_key = presenter
                    .viewIfLoaded()
                    .and_then(|view| view.window())
                    .is_some_and(|window| window.isKeyWindow());
                if let Some(presenter) = winit_id(&presenter).filter(|_| presenter_is_key) {
                    events.push(focused(presenter, true));
                }
            }
            app_state::handle_nonuser_events(MainThreadMarker::from(self), events);
        }

        #[unsafe(method(viewDidDisappear:))]
        fn view_did_disappear(&self, animated: bool) {
            let _entered = debug_span!("viewDidDisappear:").entered();
            let _: () = unsafe { msg_send![super(self), viewDidDisappear: animated] };
            if !self.ivars().is_dialog.get() {
                return;
            }
            // Keyboard notifications are ignored while the dialog isn't in a window, so the inset
            // would otherwise be stale when it is shown again.
            self.set_keyboard_inset(0.0);
            if self.ivars().hiding.replace(false) {
                return;
            }
            // The dialog was dismissed without the application hiding it: either it was dropped,
            // or a dialog (or window) below it was dismissed and took it along.
            let in_window = self.viewIfLoaded().is_some_and(|view| view.window().is_some());
            if (self.isBeingDismissed() || !in_window)
                && let Some(id) = winit_id(self)
            {
                app_state::handle_nonuser_event(
                    MainThreadMarker::from(self),
                    EventWrapper::Window { window_id: id, event: WindowEvent::Destroyed },
                );
            }
        }

        #[cfg(not(target_os = "tvos"))]
        #[unsafe(method(keyboardFrameChanged:))]
        fn keyboard_frame_changed(&self, notification: &NSNotification) {
            let _entered = debug_span!("keyboardFrameChanged:").entered();
            if let Some(inset) = self.keyboard_inset_from_notification(notification) {
                self.set_keyboard_inset(inset);
            }
        }
    }

    unsafe impl NSObjectProtocol for WinitViewController {}

    unsafe impl UIAdaptivePresentationControllerDelegate for WinitViewController {
        /// Never let UIKit dismiss a dialog by itself (e.g. by swiping it down): the application
        /// decides, see `presentationControllerDidAttemptToDismiss:`.
        #[unsafe(method(presentationControllerShouldDismiss:))]
        fn presentation_controller_should_dismiss(
            &self,
            _presentation_controller: &UIPresentationController,
        ) -> bool {
            let _entered = trace_span!("presentationControllerShouldDismiss:").entered();
            false
        }

        #[unsafe(method(presentationControllerDidAttemptToDismiss:))]
        fn presentation_controller_did_attempt_to_dismiss(
            &self,
            _presentation_controller: &UIPresentationController,
        ) {
            let _entered = debug_span!("presentationControllerDidAttemptToDismiss:").entered();
            if let Some(id) = winit_id(self) {
                app_state::handle_nonuser_event(
                    MainThreadMarker::from(self),
                    EventWrapper::Window { window_id: id, event: WindowEvent::CloseRequested },
                );
            }
        }
    }
);

/// The id of the winit window backed by the given view controller, if it is one of ours.
fn winit_id(view_controller: &UIViewController) -> Option<WindowId> {
    let view = view_controller.viewIfLoaded()?;
    view.downcast_ref::<WinitView>().map(|view| view.id())
}

fn focused(window_id: WindowId, focused: bool) -> EventWrapper {
    EventWrapper::Window { window_id, event: WindowEvent::Focused(focused) }
}

impl WinitViewController {
    pub(crate) fn set_prefers_status_bar_hidden(&self, val: bool) {
        self.ivars().prefers_status_bar_hidden.set(val);
        self.setNeedsStatusBarAppearanceUpdate();
    }

    pub(crate) fn set_preferred_status_bar_style(&self, val: StatusBarStyle) {
        let val = match val {
            StatusBarStyle::Default => UIStatusBarStyle::Default,
            StatusBarStyle::LightContent => UIStatusBarStyle::LightContent,
            StatusBarStyle::DarkContent => UIStatusBarStyle::DarkContent,
        };
        self.ivars().preferred_status_bar_style.set(val);
        self.setNeedsStatusBarAppearanceUpdate();
    }

    pub(crate) fn set_prefers_home_indicator_auto_hidden(&self, val: bool) {
        self.ivars().prefers_home_indicator_auto_hidden.set(val);
        // Not available on tvOS.
        #[cfg(not(target_os = "tvos"))]
        self.setNeedsUpdateOfHomeIndicatorAutoHidden();
    }

    pub(crate) fn set_preferred_screen_edges_deferring_system_gestures(&self, val: ScreenEdge) {
        let val = {
            assert_eq!(val.bits() & !ScreenEdge::ALL.bits(), 0, "invalid `ScreenEdge`");
            UIRectEdge(val.bits().into())
        };
        self.ivars().preferred_screen_edges_deferring_system_gestures.set(val);
        // Not available on tvOS.
        #[cfg(not(target_os = "tvos"))]
        self.setNeedsUpdateOfScreenEdgesDeferringSystemGestures();
    }

    pub(crate) fn set_supported_interface_orientations(
        &self,
        mtm: MainThreadMarker,
        valid_orientations: ValidOrientations,
    ) {
        let mask = match (valid_orientations, UIDevice::currentDevice(mtm).userInterfaceIdiom()) {
            (ValidOrientations::LandscapeAndPortrait, UIUserInterfaceIdiom::Phone) => {
                UIInterfaceOrientationMask::AllButUpsideDown
            },
            (ValidOrientations::LandscapeAndPortrait, _) => UIInterfaceOrientationMask::All,
            (ValidOrientations::Landscape, _) => UIInterfaceOrientationMask::Landscape,
            (ValidOrientations::Portrait, UIUserInterfaceIdiom::Phone) => {
                UIInterfaceOrientationMask::Portrait
            },
            (ValidOrientations::Portrait, _) => {
                UIInterfaceOrientationMask::Portrait
                    | UIInterfaceOrientationMask::PortraitUpsideDown
            },
        };
        self.ivars().supported_orientations.set(mask);
        #[allow(deprecated)]
        UIViewController::attemptRotationToDeviceOrientation(mtm);
    }

    pub(crate) fn new(
        mtm: MainThreadMarker,
        ios_attributes: &WindowAttributesIos,
        view: &UIView,
    ) -> Retained<Self> {
        // These are set properly below, we just to set them to something in the meantime.
        let this = mtm.alloc().set_ivars(ViewControllerState {
            prefers_status_bar_hidden: Cell::new(false),
            preferred_status_bar_style: Cell::new(UIStatusBarStyle::Default),
            prefers_home_indicator_auto_hidden: Cell::new(false),
            supported_orientations: Cell::new(UIInterfaceOrientationMask::All),
            preferred_screen_edges_deferring_system_gestures: Cell::new(UIRectEdge::empty()),
            keyboard_inset: Cell::new(0.0),
            is_dialog: Cell::new(false),
            hiding: Cell::new(false),
        });
        let this: Retained<Self> = unsafe { msg_send![super(this), init] };

        this.set_prefers_status_bar_hidden(ios_attributes.prefers_status_bar_hidden);

        this.set_preferred_status_bar_style(ios_attributes.preferred_status_bar_style);

        this.set_supported_interface_orientations(mtm, ios_attributes.valid_orientations);

        this.set_prefers_home_indicator_auto_hidden(ios_attributes.prefers_home_indicator_hidden);

        this.set_preferred_screen_edges_deferring_system_gestures(
            ios_attributes.preferred_screen_edges_deferring_system_gestures,
        );

        this.setView(Some(view));

        // The "did" notification is also needed because a dialog may move to make room for the
        // keyboard after the "will" one. Observers are unregistered automatically when deallocated.
        #[cfg(not(target_os = "tvos"))]
        for name in
            // SAFETY: These are constants provided by UIKit.
            unsafe {
                [UIKeyboardWillChangeFrameNotification, UIKeyboardDidChangeFrameNotification]
            }
        {
            // SAFETY: The observer implements `keyboardFrameChanged:`, which takes the notification
            // as its only argument. There is no sender filter that could have the wrong type.
            unsafe {
                NSNotificationCenter::defaultCenter().addObserver_selector_name_object(
                    &this,
                    sel!(keyboardFrameChanged:),
                    Some(name),
                    None,
                );
            }
        }

        this
    }

    pub(crate) fn keyboard_inset(&self) -> CGFloat {
        self.ivars().keyboard_inset.get()
    }

    /// Returns `None` if the view isn't in a window.
    #[cfg(not(target_os = "tvos"))]
    fn keyboard_inset_from_notification(&self, notification: &NSNotification) -> Option<CGFloat> {
        let view = self.viewIfLoaded()?;
        let screen = view.window()?.screen();
        // SAFETY: This is a constant provided by UIKit.
        let frame_key = unsafe { UIKeyboardFrameEndUserInfoKey };
        let frame = notification
            .userInfo()?
            .objectForKey(frame_key)?
            .downcast::<NSValue>()
            .ok()?
            .get_rect()?;
        // The frame is in screen coordinates.
        let coordinate_space = screen.coordinateSpace();
        let frame = view.convertRect_fromCoordinateSpace(frame, &coordinate_space);
        let screen = view.convertRect_fromCoordinateSpace(screen.bounds(), &coordinate_space);
        Some(keyboard_inset(view.bounds(), frame, screen))
    }

    fn set_keyboard_inset(&self, inset: CGFloat) {
        if self.ivars().keyboard_inset.replace(inset) == inset {
            return;
        }
        if let Some(window_id) = winit_id(self) {
            app_state::handle_nonuser_event(MainThreadMarker::from(self), EventWrapper::Window {
                window_id,
                event: WindowEvent::SafeAreaChanged(SafeAreaRegions::KEYBOARD),
            });
        }
        if let Some(view) = self.viewIfLoaded() {
            view.setNeedsDisplay();
        }
    }
}

// Dialogs
impl WinitViewController {
    /// Configures this view controller to be presented as a dialog on its parent.
    ///
    /// A modal dialog dims and blocks its parent. A non-modal dialog leaves its parent
    /// interactive by presenting an undimmed sheet, except on tvOS, where sheets are unavailable
    /// and it is presented like a modal one.
    pub(crate) fn configure_as_dialog(&self, modal: bool) {
        self.ivars().is_dialog.set(true);
        self.setModalPresentationStyle(UIModalPresentationStyle::FormSheet);

        // Swiping a dialog down only requests closing it, see
        // `presentationControllerDidAttemptToDismiss:`.
        self.setModalInPresentation(modal);

        // Accessing `presentationController` creates it from `modalPresentationStyle`, which is
        // why it must be set first.
        if let Some(presentation_controller) = self.presentationController() {
            // SAFETY: The delegate is a weak reference, and this view controller outlives its
            // presentation.
            unsafe { presentation_controller.setDelegate(Some(ProtocolObject::from_ref(self))) };
        }

        // Sheets are not available on tvOS.
        #[cfg(not(target_os = "tvos"))]
        if !modal && let Some(sheet) = self.sheetPresentationController() {
            let large = unsafe { UISheetPresentationControllerDetentIdentifierLarge };
            sheet.setLargestUndimmedDetentIdentifier(Some(large));
        }
    }

    pub(crate) fn is_dialog(&self) -> bool {
        self.ivars().is_dialog.get()
    }

    /// Marks the next dismissal of this dialog as hiding it rather than destroying it.
    pub(crate) fn set_hiding(&self, hiding: bool) {
        self.ivars().hiding.set(hiding);
    }
}

/// How far `keyboard` extends over the bottom of `view`. All rectangles use the same coordinate
/// space.
///
/// This is zero for floating and undocked keyboards, which don't reach the bottom of the screen.
/// They can still cover the bottom of a view that ends above it, such as a dialog.
#[cfg(not(target_os = "tvos"))]
fn keyboard_inset(view: CGRect, keyboard: CGRect, screen: CGRect) -> CGFloat {
    let overlaps = keyboard.min().x < view.max().x && keyboard.max().x > view.min().x;
    // Allow for rounding errors from the coordinate conversion.
    let docked = keyboard.max().y >= screen.max().y - 1.0;
    if overlaps && docked {
        (view.max().y - keyboard.min().y).clamp(0.0, view.size.height)
    } else {
        0.0
    }
}

#[cfg(all(test, not(target_os = "tvos")))]
mod tests {
    use objc2_core_foundation::{CGPoint, CGSize};

    use super::*;

    fn rect(x: CGFloat, y: CGFloat, width: CGFloat, height: CGFloat) -> CGRect {
        CGRect::new(CGPoint::new(x, y), CGSize::new(width, height))
    }

    /// The view fills the screen.
    fn fullscreen_inset(keyboard: CGRect) -> CGFloat {
        let screen = rect(0.0, 0.0, 400.0, 800.0);
        keyboard_inset(screen, keyboard, screen)
    }

    /// The view is surrounded by 100 points of the screen on each side.
    fn dialog_inset(keyboard: CGRect) -> CGFloat {
        let screen = rect(-100.0, -100.0, 600.0, 1000.0);
        keyboard_inset(rect(0.0, 0.0, 400.0, 800.0), keyboard, screen)
    }

    #[test]
    fn docked_keyboard() {
        assert_eq!(fullscreen_inset(rect(0.0, 500.0, 400.0, 300.0)), 300.0);
        assert_eq!(dialog_inset(rect(-100.0, 600.0, 600.0, 300.0)), 200.0);
        // The keyboard covers the whole view.
        assert_eq!(dialog_inset(rect(-100.0, -50.0, 600.0, 950.0)), 800.0);
    }

    #[test]
    fn keyboard_without_inset() {
        // Offscreen.
        assert_eq!(fullscreen_inset(rect(0.0, 800.0, 400.0, 300.0)), 0.0);
        // Below the view.
        assert_eq!(dialog_inset(rect(-100.0, 850.0, 600.0, 50.0)), 0.0);
        // Floating.
        assert_eq!(fullscreen_inset(rect(50.0, 400.0, 300.0, 200.0)), 0.0);
        // Floating over the bottom edge of the view.
        assert_eq!(dialog_inset(rect(50.0, 700.0, 300.0, 150.0)), 0.0);
        // Beside the view.
        assert_eq!(fullscreen_inset(rect(400.0, 500.0, 400.0, 300.0)), 0.0);
    }
}
