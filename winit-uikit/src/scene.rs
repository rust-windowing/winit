//! Support for UIKit's scene-based life cycle.
//!
//! An application opts into it with a `UIApplicationSceneManifest` in its `Info.plist`, which
//! applications built with the iOS 27 SDK must do. UIKit then connects a [`UIWindowScene`] after
//! the application has finished launching, and only windows that belong to a scene are shown.
//!
//! Winit doesn't need a scene delegate for this, it observes the scene notifications instead, so
//! that the application is free to name its own delegate in the manifest.
//!
//! See [TN3187](https://developer.apple.com/documentation/technotes/tn3187-migrating-to-the-uikit-scene-based-life-cycle).

use std::cell::{Cell, RefCell};
use std::sync::OnceLock;

use dispatch2::MainThreadBound;
use objc2::rc::{Retained, Weak};
use objc2::{MainThreadMarker, MainThreadOnly};
use objc2_core_foundation::CGRect;
use objc2_foundation::{NSBundle, NSString, ns_string};
use objc2_ui_kit::{
    UIApplication, UICoordinateSpace, UIScreen, UIWindowScene, UIWindowSceneSessionRoleApplication,
};

use crate::app_state;
use crate::window::WinitUIWindow;

// SAFETY: Creating `MainThreadBound` in a `const` context,
// where there is no concept of the main thread.
static CONNECTED_SCENES: MainThreadBound<Cell<usize>> =
    MainThreadBound::new(Cell::new(0), unsafe { MainThreadMarker::new_unchecked() });

/// Windows that belong to no scene, because none was connected when they were created, or because
/// their scene disconnected. They are placed in the next scene that connects.
// SAFETY: As above.
static WINDOWS_WITHOUT_SCENE: MainThreadBound<RefCell<Vec<Weak<WinitUIWindow>>>> =
    MainThreadBound::new(RefCell::new(Vec::new()), unsafe { MainThreadMarker::new_unchecked() });

/// Whether the application declares a `UIApplicationSceneManifest` in its `Info.plist`, and thus
/// uses the scene-based life cycle.
///
/// Without it, UIKit still places windows in a scene it manages itself, which Winit leaves alone.
pub(crate) fn uses_scenes() -> bool {
    static USES_SCENES: OnceLock<bool> = OnceLock::new();
    *USES_SCENES.get_or_init(|| {
        NSBundle::mainBundle()
            .objectForInfoDictionaryKey(ns_string!("UIApplicationSceneManifest"))
            .is_some()
    })
}

/// Whether an application scene is connected, so that windows can be shown.
pub(crate) fn is_connected(mtm: MainThreadMarker) -> bool {
    CONNECTED_SCENES.get(mtm).get() > 0
}

/// The connected scene that new windows are placed in, if the application uses scenes.
pub(crate) fn application_scene(mtm: MainThreadMarker) -> Option<Retained<UIWindowScene>> {
    if !uses_scenes() {
        return None;
    }
    UIApplication::sharedApplication(mtm)
        .connectedScenes()
        .iter()
        .filter_map(|scene| scene.downcast::<UIWindowScene>().ok())
        .find(|scene| is_application_scene(scene))
}

/// Whether `scene` shows the application's windows.
///
/// The system may connect scenes of its own, for example an iOS application running on macOS gets
/// one with the role `FUWindowSceneSessionRoleSystemUI`. Windows placed in those never appear.
pub(crate) fn is_application_scene(scene: &UIWindowScene) -> bool {
    let application_role: &NSString = unsafe { UIWindowSceneSessionRoleApplication };
    *scene.session().role() == *application_role
}

/// The area that a window in `scene`, or on `screen` without scenes, can cover. A scene may be
/// smaller than its screen, for example in Split View or Stage Manager.
pub(crate) fn available_bounds(scene: Option<&UIWindowScene>, screen: &UIScreen) -> CGRect {
    match scene {
        #[allow(deprecated)]
        Some(scene) => scene.coordinateSpace().bounds(),
        None => screen.bounds(),
    }
}

/// Remembers `window` to place it in the next scene that connects.
pub(crate) fn add_window_without_scene(window: &WinitUIWindow) {
    WINDOWS_WITHOUT_SCENE.get(window.mtm()).borrow_mut().push(Weak::from(window));
}

pub(crate) fn scene_will_connect(mtm: MainThreadMarker, scene: &UIWindowScene) {
    let windows = WINDOWS_WITHOUT_SCENE.get(mtm).take();
    for window in windows.iter().filter_map(Weak::load) {
        window.setWindowScene(Some(scene));
        // The root view controller doesn't pick up the orientation of a scene that is set after it,
        // which gives landscape applications the safe area of a portrait one. Set it again, unless
        // it presents a dialog, which removing it would dismiss.
        if let Some(view_controller) = window.rootViewController()
            && view_controller.presentedViewController().is_none()
        {
            window.setRootViewController(None);
            window.setRootViewController(Some(&view_controller));
        }
        // Winit shows its windows when creating them, but that has no effect without a scene.
        if !window.isHidden() {
            window.makeKeyAndVisible();
        }
    }

    let connected = CONNECTED_SCENES.get(mtm);
    connected.set(connected.get() + 1);
    // With several scenes, surfaces can already be created while the first one is connected.
    if connected.get() == 1 {
        app_state::handle_can_create_surfaces(mtm);
    }
}

pub(crate) fn scene_did_disconnect(mtm: MainThreadMarker, scene: &UIWindowScene) {
    for window in scene.windows() {
        if let Ok(window) = window.downcast::<WinitUIWindow>() {
            add_window_without_scene(&window);
        }
    }

    let connected = CONNECTED_SCENES.get(mtm);
    connected.set(connected.get().saturating_sub(1));
    if connected.get() == 0 {
        app_state::handle_destroy_surfaces(mtm);
    }
}
