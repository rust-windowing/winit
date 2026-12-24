use std::cell::Cell;

use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2::{DefinedClass, MainThreadMarker, available, define_class, msg_send};
use objc2_foundation::{NSObject, NSObjectProtocol};
use objc2_ui_kit::{
    UIAdaptivePresentationControllerDelegate, UIDevice, UIInterfaceOrientationMask,
    UIModalPresentationStyle, UIPresentationController, UIRectEdge, UIResponder,
    UISheetPresentationControllerDetent, UIStatusBarStyle, UIUserInterfaceIdiom, UIView,
    UIViewController,
};
use tracing::{debug_span, trace_span};
use winit_core::event::WindowEvent;
use winit_core::window::WindowId;

use crate::app_state::{self, EventWrapper};
use crate::view::WinitView;
use crate::{ScreenEdge, StatusBarStyle, ValidOrientations, WindowAttributesIos};

pub struct ViewControllerState {
    prefers_status_bar_hidden: Cell<bool>,
    preferred_status_bar_style: Cell<UIStatusBarStyle>,
    prefers_home_indicator_auto_hidden: Cell<bool>,
    supported_orientations: Cell<UIInterfaceOrientationMask>,
    preferred_screen_edges_deferring_system_gestures: Cell<UIRectEdge>,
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
            if !self.ivars().is_dialog.get() || self.ivars().hiding.replace(false) {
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
        if available!(ios = 11.0, visionos = 1.0) {
            self.setNeedsUpdateOfHomeIndicatorAutoHidden();
        } else {
            tracing::warn!(
                "`setNeedsUpdateOfHomeIndicatorAutoHidden` requires iOS 11.0+ or visionOS. \
                 Ignoring"
            );
        }
    }

    pub(crate) fn set_preferred_screen_edges_deferring_system_gestures(&self, val: ScreenEdge) {
        let val = {
            assert_eq!(val.bits() & !ScreenEdge::ALL.bits(), 0, "invalid `ScreenEdge`");
            UIRectEdge(val.bits().into())
        };
        self.ivars().preferred_screen_edges_deferring_system_gestures.set(val);
        if available!(ios = 11.0, visionos = 1.0) {
            self.setNeedsUpdateOfScreenEdgesDeferringSystemGestures();
        } else {
            tracing::warn!(
                "`setNeedsUpdateOfScreenEdgesDeferringSystemGestures` requires iOS 11.0+ or \
                 visionOS. Ignoring"
            );
        }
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

        this
    }
}

// Dialogs
impl WinitViewController {
    /// Configures this view controller to be presented as a dialog on its parent.
    ///
    /// A modal dialog dims and blocks its parent. A non-modal dialog leaves its parent
    /// interactive where UIKit supports it (an undimmed sheet, iOS 16+), and is otherwise
    /// presented like a modal one.
    pub(crate) fn configure_as_dialog(&self, mtm: MainThreadMarker, modal: bool) {
        self.ivars().is_dialog.set(true);
        self.setModalPresentationStyle(UIModalPresentationStyle::FormSheet);

        if available!(ios = 13.0, tvos = 13.0, visionos = 1.0) {
            // Swiping a dialog down only requests closing it, see
            // `presentationControllerDidAttemptToDismiss:`.
            self.setModalInPresentation(modal);
        }

        // Accessing `presentationController` creates it from `modalPresentationStyle`, which is
        // why it must be set first.
        if let Some(presentation_controller) = self.presentationController() {
            // SAFETY: The delegate is a weak reference, and this view controller outlives its
            // presentation.
            unsafe { presentation_controller.setDelegate(Some(ProtocolObject::from_ref(self))) };
        }

        if !modal
            && available!(ios = 16.0, visionos = 1.0)
            && let Some(sheet) = self.sheetPresentationController()
        {
            let large = UISheetPresentationControllerDetent::largeDetent(mtm).identifier();
            sheet.setLargestUndimmedDetentIdentifier(Some(&large));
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
