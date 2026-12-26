use core::num::NonZeroU32;

use dpi::LogicalSize;
use sctk::reexports::csd_frame::{DecorationsFrame, FrameAction, WindowManagerCapabilities};
use winit_core::window::WindowButtons;

use super::{WindowState, WindowType};

/// The application policy must survive both decoration-mode and compositor capability changes.
#[derive(Debug)]
pub(super) struct FrameButtons {
    requested: WindowButtons,
    pub(super) advertised: WindowManagerCapabilities,
}

impl Default for FrameButtons {
    fn default() -> Self {
        Self { requested: WindowButtons::all(), advertised: WindowManagerCapabilities::all() }
    }
}

impl FrameButtons {
    pub(super) fn frame_capabilities(&self) -> WindowManagerCapabilities {
        let mut caps = self.advertised;
        if !self.requested.contains(WindowButtons::MINIMIZE) {
            caps.remove(WindowManagerCapabilities::MINIMIZE);
        }
        if !self.requested.contains(WindowButtons::MAXIMIZE) {
            caps.remove(WindowManagerCapabilities::MAXIMIZE);
        }
        caps
    }

    fn enabled(&self) -> WindowButtons {
        let caps = self.frame_capabilities();
        let mut enabled = self.requested & WindowButtons::CLOSE;
        enabled.set(WindowButtons::MINIMIZE, caps.contains(WindowManagerCapabilities::MINIMIZE));
        enabled.set(WindowButtons::MAXIMIZE, caps.contains(WindowManagerCapabilities::MAXIMIZE));
        enabled
    }

    pub(super) fn allows(&self, action: &FrameAction) -> bool {
        let required = match action {
            FrameAction::Close => WindowButtons::CLOSE,
            FrameAction::Minimize => WindowButtons::MINIMIZE,
            FrameAction::Maximize | FrameAction::UnMaximize => WindowButtons::MAXIMIZE,
            _ => return true,
        };
        self.enabled().contains(required)
    }
}

impl WindowState {
    fn supported_buttons(&self) -> WindowButtons {
        if matches!(self.window, WindowType::Dialog { .. }) {
            WindowButtons::CLOSE | WindowButtons::MAXIMIZE
        } else {
            WindowButtons::all()
        }
    }

    pub(crate) fn enabled_buttons(&self) -> WindowButtons {
        if self.frame.is_some() { self.buttons.enabled() } else { self.supported_buttons() }
    }

    pub(crate) fn set_enabled_buttons(&mut self, buttons: WindowButtons) -> bool {
        let previous = self.buttons.frame_capabilities();
        self.buttons.requested = buttons & self.supported_buttons();
        self.update_frame_buttons(Some(previous))
    }

    /// Reapply the effective capabilities only when needed: the Adwaita frame rebuilds (and
    /// needs to lay out) its buttons even when passed an identical set.
    pub(super) fn update_frame_buttons(
        &mut self,
        previous: Option<WindowManagerCapabilities>,
    ) -> bool {
        let caps = self.buttons.frame_capabilities();
        let Some(frame) = self.frame.as_mut() else { return false };
        if previous == Some(caps) {
            return false;
        }
        frame.update_wm_capabilities(caps);
        // A new frame is resized by configure_xdg_toplevel. A runtime button change need not
        // change the window geometry, but its new buttons must be positioned for hit testing.
        // Do not invent a size if the window has no usable dimensions yet. The ordinary
        // configure/resize path will lay out the frame once a valid size is available.
        if previous.is_some()
            && !frame.is_hidden()
            && let Some((width, height)) = nonzero_frame_size(self.size)
        {
            frame.resize(width, height);
        }
        true
    }
}

fn nonzero_frame_size(size: LogicalSize<u32>) -> Option<(NonZeroU32, NonZeroU32)> {
    NonZeroU32::new(size.width).zip(NonZeroU32::new(size.height))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn button_relayout_requires_nonzero_dimensions() {
        for size in [(0, 0), (0, 1), (1, 0), (0, u32::MAX), (u32::MAX, 0)] {
            assert!(nonzero_frame_size(size.into()).is_none());
        }

        for (width, height) in [(1, 1), (320, 240), (u32::MAX, u32::MAX)] {
            let (w, h) = nonzero_frame_size((width, height).into()).unwrap();
            assert_eq!((w.get(), h.get()), (width, height));
        }
    }

    #[test]
    fn close_only_filters_frame_controls_not_unrelated_capabilities() {
        let mut buttons = FrameButtons {
            requested: WindowButtons::CLOSE,
            advertised: WindowManagerCapabilities::all(),
        };
        assert_eq!(buttons.enabled(), WindowButtons::CLOSE);
        assert_eq!(
            buttons.frame_capabilities(),
            WindowManagerCapabilities::all()
                - (WindowManagerCapabilities::MAXIMIZE | WindowManagerCapabilities::MINIMIZE)
        );
        assert!(buttons.allows(&FrameAction::Close));
        assert!(!buttons.allows(&FrameAction::Maximize));
        assert!(!buttons.allows(&FrameAction::UnMaximize));
        assert!(!buttons.allows(&FrameAction::Minimize));

        buttons.requested = WindowButtons::empty();
        assert!(!buttons.allows(&FrameAction::Close));
        assert!(buttons.allows(&FrameAction::Move));
    }

    #[test]
    fn compositor_and_application_can_restore_controls_independently() {
        let mut buttons = FrameButtons::default();
        buttons.advertised.remove(WindowManagerCapabilities::MAXIMIZE);
        assert_eq!(buttons.enabled(), WindowButtons::CLOSE | WindowButtons::MINIMIZE);
        buttons.requested = WindowButtons::MAXIMIZE;
        assert!(buttons.enabled().is_empty());
        buttons.advertised.insert(WindowManagerCapabilities::MAXIMIZE);
        assert_eq!(buttons.enabled(), WindowButtons::MAXIMIZE);
        buttons.requested = WindowButtons::all();
        assert_eq!(buttons.enabled(), WindowButtons::all());
    }
}
