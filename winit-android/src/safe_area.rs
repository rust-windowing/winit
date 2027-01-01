use android_activity::AndroidApp;
use dpi::{PhysicalInsets, PhysicalSize};
use jni::errors::Result as JniResult;
#[cfg(feature = "game-activity")]
use jni::objects::JIntArray;
use jni::objects::Reference;
use jni::sys::jobject;
use jni::{Env, JavaVM, bind_java_type};
#[cfg(feature = "game-activity")]
use tracing::debug;
use tracing::warn;
use winit_core::window::SafeAreaRegions;

use crate::sdk_int;

bind_java_type! {
    WindowInsets => "android.view.WindowInsets",
}

bind_java_type! {
    View => "android.view.View",
    type_map {
        WindowInsets => "android.view.WindowInsets",
    },
    methods {
        fn get_root_window_insets() -> WindowInsets,
        fn get_width() -> i32,
        fn get_height() -> i32,
    }
}

bind_java_type! {
    Window => "android.view.Window",
    type_map {
        View => "android.view.View",
    },
    methods {
        fn get_decor_view() -> View,
    }
}

bind_java_type! {
    Activity => "android.app.Activity",
    type_map {
        Window => "android.view.Window",
    },
    methods {
        fn get_window() -> Window,
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct SafeAreaInsets {
    pub(crate) system: PhysicalInsets<u32>,
    pub(crate) keyboard: PhysicalInsets<u32>,
}

impl SafeAreaInsets {
    pub(crate) fn update(&mut self, new: Self) -> SafeAreaRegions {
        let mut changed = SafeAreaRegions::empty();
        if new.system != self.system {
            self.system = new.system;
            changed |= SafeAreaRegions::SYSTEM;
        }
        if new.keyboard != self.keyboard {
            self.keyboard = new.keyboard;
            changed |= SafeAreaRegions::KEYBOARD;
        }
        changed
    }

    pub(crate) fn for_regions(self, regions: SafeAreaRegions) -> PhysicalInsets<u32> {
        let mut insets = PhysicalInsets::new(0, 0, 0, 0);
        if regions.contains(SafeAreaRegions::SYSTEM) {
            insets = max_insets(insets, self.system);
        }
        if regions.contains(SafeAreaRegions::KEYBOARD) {
            insets = max_insets(insets, self.keyboard);
        }
        insets
    }

    /// Converts insets relative to the window into insets relative to a surface that is placed
    /// inside the window with the given margins.
    #[cfg(any(test, feature = "game-activity"))]
    fn relative_to_surface(self, margins: PhysicalInsets<u32>) -> Self {
        Self {
            system: subtract_insets(self.system, margins),
            keyboard: subtract_insets(self.keyboard, margins),
        }
    }

    /// Splits the insets available before API 30 into system and keyboard insets.
    ///
    /// `stable` excludes the keyboard, but includes system bars even while they are hidden.
    /// `system_window` only includes visible system bars, but also includes the keyboard.
    fn from_legacy(
        stable: PhysicalInsets<u32>,
        system_window: PhysicalInsets<u32>,
        cutout: PhysicalInsets<u32>,
    ) -> Self {
        let system = max_insets(min_insets(stable, system_window), cutout);
        let keyboard_edge = |window: u32, system: u32| if window > system { window } else { 0 };
        let keyboard = PhysicalInsets::new(
            keyboard_edge(system_window.top, system.top),
            keyboard_edge(system_window.left, system.left),
            keyboard_edge(system_window.bottom, system.bottom),
            keyboard_edge(system_window.right, system.right),
        );
        Self { system, keyboard }
    }
}

fn min_insets(a: PhysicalInsets<u32>, b: PhysicalInsets<u32>) -> PhysicalInsets<u32> {
    PhysicalInsets::new(
        a.top.min(b.top),
        a.left.min(b.left),
        a.bottom.min(b.bottom),
        a.right.min(b.right),
    )
}

#[cfg(any(test, feature = "game-activity"))]
fn subtract_insets(a: PhysicalInsets<u32>, b: PhysicalInsets<u32>) -> PhysicalInsets<u32> {
    PhysicalInsets::new(
        a.top.saturating_sub(b.top),
        a.left.saturating_sub(b.left),
        a.bottom.saturating_sub(b.bottom),
        a.right.saturating_sub(b.right),
    )
}

fn max_insets(a: PhysicalInsets<u32>, b: PhysicalInsets<u32>) -> PhysicalInsets<u32> {
    PhysicalInsets::new(
        a.top.max(b.top),
        a.left.max(b.left),
        a.bottom.max(b.bottom),
        a.right.max(b.right),
    )
}

fn insets_from_i32(top: i32, left: i32, bottom: i32, right: i32) -> PhysicalInsets<u32> {
    PhysicalInsets::new(
        top.max(0) as u32,
        left.max(0) as u32,
        bottom.max(0) as u32,
        right.max(0) as u32,
    )
}

/// The distance from each edge of `size` to the content rect.
fn insets_from_content_rect(app: &AndroidApp, size: PhysicalSize<u32>) -> PhysicalInsets<u32> {
    let rect = app.content_rect();
    if rect.right <= rect.left || rect.bottom <= rect.top {
        return PhysicalInsets::new(0, 0, 0, 0);
    }

    let top = rect.top.max(0) as u32;
    let left = rect.left.max(0) as u32;
    let bottom = (size.height as i32 - rect.bottom).max(0) as u32;
    let right = (size.width as i32 - rect.right).max(0) as u32;
    PhysicalInsets::new(top, left, bottom, right)
}

fn query_window_insets_api30(
    env: &mut Env<'_>,
    root_insets: WindowInsets<'_>,
) -> JniResult<SafeAreaInsets> {
    bind_java_type! {
        Insets => "android.graphics.Insets",
        fields {
            top: i32,
            left: i32,
            bottom: i32,
            right: i32,
        }
    }

    bind_java_type! {
        WindowInsetsType => "android.view.WindowInsets$Type",
        methods {
            static fn system_bars() -> i32,
            static fn display_cutout() -> i32,
            static fn ime() -> i32,
        }
    }

    bind_java_type! {
        WindowInsetsApi30 => "android.view.WindowInsets",
        type_map {
            Insets => "android.graphics.Insets",
        },
        methods {
            fn get_insets(type_mask: i32) -> Insets,
        }
    }

    let root_insets = WindowInsetsApi30::cast_local(env, root_insets)?;
    let system_mask = WindowInsetsType::system_bars(env)? | WindowInsetsType::display_cutout(env)?;
    let ime_mask = WindowInsetsType::ime(env)?;

    let system = root_insets.get_insets(env, system_mask)?;
    let system = insets_from_i32(
        system.top(env)?,
        system.left(env)?,
        system.bottom(env)?,
        system.right(env)?,
    );

    let keyboard = root_insets.get_insets(env, ime_mask)?;
    let keyboard = insets_from_i32(
        keyboard.top(env)?,
        keyboard.left(env)?,
        keyboard.bottom(env)?,
        keyboard.right(env)?,
    );

    Ok(SafeAreaInsets { system, keyboard })
}

// API 23..=29 fallback.
fn query_window_insets_legacy(
    env: &mut Env<'_>,
    root_insets: WindowInsets<'_>,
    sdk_int: i32,
) -> JniResult<SafeAreaInsets> {
    bind_java_type! {
        DisplayCutout => "android.view.DisplayCutout",
        methods {
            fn get_safe_inset_top() -> i32,
            fn get_safe_inset_left() -> i32,
            fn get_safe_inset_bottom() -> i32,
            fn get_safe_inset_right() -> i32,
        }
    }

    bind_java_type! {
        WindowInsetsLegacy => "android.view.WindowInsets",
        methods {
            fn get_system_window_inset_top() -> i32,
            fn get_system_window_inset_left() -> i32,
            fn get_system_window_inset_bottom() -> i32,
            fn get_system_window_inset_right() -> i32,
            fn get_stable_inset_top() -> i32,
            fn get_stable_inset_left() -> i32,
            fn get_stable_inset_bottom() -> i32,
            fn get_stable_inset_right() -> i32,
        }
    }

    bind_java_type! {
        WindowInsetsApi28 => "android.view.WindowInsets",
        type_map {
            DisplayCutout => "android.view.DisplayCutout",
        },
        methods {
            fn get_display_cutout() -> DisplayCutout,
        }
    }

    let root_insets = WindowInsetsLegacy::cast_local(env, root_insets)?;

    let stable = insets_from_i32(
        root_insets.get_stable_inset_top(env)?,
        root_insets.get_stable_inset_left(env)?,
        root_insets.get_stable_inset_bottom(env)?,
        root_insets.get_stable_inset_right(env)?,
    );

    let system_window = insets_from_i32(
        root_insets.get_system_window_inset_top(env)?,
        root_insets.get_system_window_inset_left(env)?,
        root_insets.get_system_window_inset_bottom(env)?,
        root_insets.get_system_window_inset_right(env)?,
    );

    let mut cutout_insets = PhysicalInsets::new(0, 0, 0, 0);
    if sdk_int >= 28 {
        let root_insets_28 = WindowInsetsApi28::cast_local(env, root_insets)?;
        let cutout = root_insets_28.get_display_cutout(env)?;
        if !cutout.is_null() {
            cutout_insets = insets_from_i32(
                cutout.get_safe_inset_top(env)?,
                cutout.get_safe_inset_left(env)?,
                cutout.get_safe_inset_bottom(env)?,
                cutout.get_safe_inset_right(env)?,
            );
        }
    }

    Ok(SafeAreaInsets::from_legacy(stable, system_window, cutout_insets))
}

/// Evaluates `$expr` and returns `Ok(None)` early if the resulting pointer or JNI reference is
/// null.
macro_rules! non_null {
    ($expr:expr) => {{
        let val = $expr;
        if val.is_null() {
            return Ok(None);
        }
        val
    }};
}

/// The distance from each edge of the window to the `SurfaceView` of a `GameActivity`.
#[cfg(feature = "game-activity")]
fn query_surface_margins(
    env: &mut Env<'_>,
    activity: &Activity<'_>,
    window_size: PhysicalSize<u32>,
) -> JniResult<Option<PhysicalInsets<u32>>> {
    bind_java_type! {
        SurfaceView => "com.google.androidgamesdk.GameActivity$InputEnabledSurfaceView",
        methods {
            fn get_width() -> i32,
            fn get_height() -> i32,
            fn get_location_in_window(location: jint[]),
        }
    }

    bind_java_type! {
        GameActivity => "com.google.androidgamesdk.GameActivity",
        type_map {
            SurfaceView => "com.google.androidgamesdk.GameActivity$InputEnabledSurfaceView",
        },
        fields {
            surface_view {
                sig = SurfaceView,
                name = "mSurfaceView",
            },
        }
    }

    let activity = env.as_cast::<GameActivity>(activity)?;
    let view = non_null!(activity.surface_view(env)?);
    let width = view.get_width(env)?;
    let height = view.get_height(env)?;
    if width <= 0 || height <= 0 {
        return Ok(None);
    }

    let location = JIntArray::new(env, 2)?;
    view.get_location_in_window(env, &location)?;
    let mut position = [0; 2];
    location.get_region(env, 0, &mut position)?;
    let [left, top] = position;

    Ok(Some(insets_from_i32(
        top,
        left,
        window_size.height as i32 - (top + height),
        window_size.width as i32 - (left + width),
    )))
}

fn query_window_insets(app: &AndroidApp) -> JniResult<Option<SafeAreaInsets>> {
    let vm_ptr = non_null!(app.vm_as_ptr());
    let activity_ptr: jobject = non_null!(app.activity_as_ptr()).cast();

    // SAFETY: `AndroidApp` provides a valid `JavaVM` pointer, which was checked to be non-null.
    let jvm = unsafe { JavaVM::from_raw(vm_ptr.cast()) };
    jvm.attach_current_thread(|env| -> JniResult<Option<SafeAreaInsets>> {
        let sdk_int = sdk_int(env);
        if sdk_int < 23 {
            return Ok(None);
        }

        // SAFETY: The pointer is a global reference that stays valid until the `AndroidApp` is
        // dropped, which outlives `activity` because it is borrowed for this whole function.
        let activity = unsafe { env.as_cast_raw::<Activity>(&activity_ptr)? };
        let window = non_null!(activity.get_window(env)?);
        let decor_view = non_null!(window.get_decor_view(env)?);
        let root_insets = non_null!(decor_view.get_root_window_insets(env)?);

        let insets = if sdk_int >= 30 {
            query_window_insets_api30(env, root_insets)?
        } else {
            query_window_insets_legacy(env, root_insets, sdk_int)?
        };

        // `GameActivity` renders to a `SurfaceView`, which the system may lay out inside the system
        // bars and above the keyboard.
        // `NativeActivity` renders to the whole window.
        #[cfg(feature = "game-activity")]
        let insets = {
            let width = decor_view.get_width(env)?.max(0) as u32;
            let height = decor_view.get_height(env)?.max(0) as u32;
            let window_size = PhysicalSize::new(width, height);
            // The content rect is updated after the surface is resized, so it can be out of date.
            let margins = match query_surface_margins(env, &activity, window_size) {
                Ok(Some(margins)) => margins,
                Ok(None) => insets_from_content_rect(app, window_size),
                Err(err) => {
                    debug!("Failed to query the position of the GameActivity surface: {err:?}");
                    insets_from_content_rect(app, window_size)
                },
            };
            insets.relative_to_surface(margins)
        };

        Ok(Some(insets))
    })
}

/// Approximates the insets when `WindowInsets` are unavailable.
///
/// The content rect doesn't tell the keyboard apart from system bars, so everything is reported as
/// system insets.
fn fallback_insets(app: &AndroidApp, screen_size: PhysicalSize<u32>) -> SafeAreaInsets {
    // The content rect of a `GameActivity` is the surface itself, so it has no insets.
    if cfg!(feature = "game-activity") {
        return SafeAreaInsets::default();
    }
    SafeAreaInsets { system: insets_from_content_rect(app, screen_size), ..Default::default() }
}

pub(crate) fn query_safe_area_insets(
    app: &AndroidApp,
    screen_size: PhysicalSize<u32>,
) -> SafeAreaInsets {
    match query_window_insets(app) {
        Ok(Some(insets)) => insets,
        Ok(None) => fallback_insets(app, screen_size),
        Err(err) => {
            warn!("Failed to query Android WindowInsets via JNI: {err:?}");
            fallback_insets(app, screen_size)
        },
    }
}

pub(crate) fn safe_area(
    app: &AndroidApp,
    screen_size: PhysicalSize<u32>,
    regions: SafeAreaRegions,
) -> PhysicalInsets<u32> {
    if regions.is_empty() {
        return PhysicalInsets::new(0, 0, 0, 0);
    }
    query_safe_area_insets(app, screen_size).for_regions(regions)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ZERO: PhysicalInsets<u32> = PhysicalInsets::new(0, 0, 0, 0);
    const BARS: PhysicalInsets<u32> = PhysicalInsets::new(80, 0, 130, 0);
    const KEYBOARD: PhysicalInsets<u32> = PhysicalInsets::new(0, 0, 800, 0);

    #[test]
    fn update_returns_changed_regions() {
        let mut insets = SafeAreaInsets::default();
        let bars = SafeAreaInsets { system: BARS, keyboard: ZERO };
        let both = SafeAreaInsets { system: BARS, keyboard: KEYBOARD };

        assert_eq!(insets.update(bars), SafeAreaRegions::SYSTEM);
        assert_eq!(insets.update(both), SafeAreaRegions::KEYBOARD);
        assert_eq!(insets.update(both), SafeAreaRegions::empty());
        assert_eq!(insets, both);
        assert_eq!(insets.update(SafeAreaInsets::default()), SafeAreaRegions::ALL);
    }

    #[test]
    fn for_regions_takes_maximum() {
        let insets = SafeAreaInsets { system: BARS, keyboard: KEYBOARD };
        assert_eq!(insets.for_regions(SafeAreaRegions::empty()), ZERO);
        assert_eq!(insets.for_regions(SafeAreaRegions::SYSTEM), BARS);
        assert_eq!(insets.for_regions(SafeAreaRegions::KEYBOARD), KEYBOARD);
        assert_eq!(insets.for_regions(SafeAreaRegions::ALL), PhysicalInsets::new(80, 0, 800, 0));
    }

    #[test]
    fn legacy_insets() {
        let visible = SafeAreaInsets::from_legacy(BARS, BARS, ZERO);
        assert_eq!(visible, SafeAreaInsets { system: BARS, keyboard: ZERO });

        let hidden = SafeAreaInsets::from_legacy(BARS, ZERO, ZERO);
        assert_eq!(hidden, SafeAreaInsets::default());

        let keyboard = SafeAreaInsets::from_legacy(BARS, PhysicalInsets::new(80, 0, 800, 0), ZERO);
        assert_eq!(keyboard, SafeAreaInsets { system: BARS, keyboard: KEYBOARD });

        let cutout = PhysicalInsets::new(100, 0, 0, 0);
        let hidden_with_cutout = SafeAreaInsets::from_legacy(BARS, ZERO, cutout);
        assert_eq!(hidden_with_cutout, SafeAreaInsets { system: cutout, keyboard: ZERO });
    }

    #[test]
    fn insets_relative_to_surface() {
        let insets = SafeAreaInsets { system: BARS, keyboard: KEYBOARD };
        assert_eq!(insets.relative_to_surface(ZERO), insets);
        // The surface is laid out inside the system bars, but is covered by the keyboard.
        assert_eq!(insets.relative_to_surface(BARS), SafeAreaInsets {
            system: ZERO,
            keyboard: PhysicalInsets::new(0, 0, 670, 0),
        });
    }
}
