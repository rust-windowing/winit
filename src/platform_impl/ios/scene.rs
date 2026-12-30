//! Support for UIKit's scene-based life cycle, which apps built with the iOS 27 SDK must adopt.
//!
//! An app does so with a `UIApplicationSceneManifest` in its `Info.plist`. UIKit then connects a
//! `UIWindowScene` once the app has finished launching, and only shows windows that are in one.

use std::cell::RefCell;

use objc2::rc::{Retained, Weak};
use objc2::ClassType;
use objc2_foundation::{ns_string, MainThreadMarker, NSBundle, NSObject, NSObjectProtocol};
use objc2_ui_kit::{UIApplication, UIWindowScene};

use super::app_state;
use super::window::WinitUIWindow;

thread_local! {
    /// Windows that were created before a scene was connected.
    static WAITING: RefCell<Vec<Weak<WinitUIWindow>>> = const { RefCell::new(Vec::new()) };
}

/// Whether the app has adopted the scene-based life cycle. If not, UIKit takes care of its windows.
fn is_adopted() -> bool {
    app_state::os_capabilities().scenes
        && unsafe {
            NSBundle::mainBundle()
                .objectForInfoDictionaryKey(ns_string!("UIApplicationSceneManifest"))
                .is_some()
        }
}

fn as_window_scene(scene: &NSObject) -> Option<&UIWindowScene> {
    // SAFETY: Just checked that the scene is a `UIWindowScene`.
    scene
        .isKindOfClass(UIWindowScene::class())
        .then(|| unsafe { &*(scene as *const NSObject).cast::<UIWindowScene>() })
}

/// Puts a new window that has no root view controller yet into the connected scene, or into the
/// next one to connect.
pub(crate) fn attach(mtm: MainThreadMarker, window: &Retained<WinitUIWindow>) {
    if !is_adopted() || unsafe { window.windowScene() }.is_some() {
        return;
    }
    let scenes = unsafe { UIApplication::sharedApplication(mtm).connectedScenes() };
    match scenes.iter().find_map(|scene| as_window_scene(scene)) {
        Some(scene) => unsafe { window.setWindowScene(Some(scene)) },
        None => WAITING.with(|waiting| waiting.borrow_mut().push(Weak::from_retained(window))),
    }
}

pub(crate) fn will_connect(scene: &NSObject) {
    let Some(scene) = as_window_scene(scene).filter(|_| is_adopted()) else {
        return;
    };
    let waiting = WAITING.with(|waiting| waiting.take());
    for window in waiting.iter().filter_map(Weak::load) {
        // The root view controller only gets the scene's orientation if it's set afterwards.
        let controller = window.rootViewController();
        window.setRootViewController(None);
        unsafe { window.setWindowScene(Some(scene)) };
        window.setRootViewController(controller.as_deref());
        // Showing it had no effect without a scene.
        if !window.isHidden() {
            window.makeKeyAndVisible();
        }
    }
}
