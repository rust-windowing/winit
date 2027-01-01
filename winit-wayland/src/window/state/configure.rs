use std::sync::Arc;

use dpi::LogicalSize;
use sctk::reexports::csd_frame::{DecorationsFrame, WindowState as XdgWindowState};
use sctk::shell::xdg::popup::{ConfigureKind, PopupConfigure};
use sctk::shell::xdg::window::{DecorationMode, WindowConfigure};
use sctk::shm::Shm;
use sctk::subcompositor::SubcompositorState;
use tracing::warn;

#[cfg(feature = "sctk-adwaita")]
use super::create_sctk_adwaita_config;
use super::{MIN_WINDOW_SIZE, WindowState, WindowType, WinitFrame};

fn configure_is_stale(
    kind: &ConfigureKind,
    reposition_pending: bool,
    reposition_token: u32,
    requested: LogicalSize<u32>,
    configure_width: i32,
    configure_height: i32,
) -> bool {
    match kind {
        ConfigureKind::Initial => false,
        ConfigureKind::Reactive => {
            reposition_pending
                && (configure_width != requested.width as i32
                    || configure_height != requested.height as i32)
        },
        ConfigureKind::Reposition { token } => *token != reposition_token,
        _ => false,
    }
}

impl WindowState {
    pub fn configure_popup(&mut self, mut configure: PopupConfigure) -> bool {
        // NOTE: when using fractional scaling or wl_compositor@v6 the scaling
        // should be delivered before the first configure, thus apply it to
        // properly scale the physical sizes provided by the users.
        if let Some(initial_size) = self.initial_size.take() {
            self.size = initial_size.to_logical(self.scale_factor());
        }

        let kind = configure.kind.clone();
        let configure_width = configure.width;
        let configure_height = configure.height;
        let requested = self.size;

        // NOTE: Set the configure before doing a resize, since we query it during it.
        if let WindowType::Popup {
            last_configure,
            parent_origin,
            reposition_token,
            reposition_pending,
            ..
        } = &mut self.window
        {
            let stale = configure_is_stale(
                &kind,
                *reposition_pending,
                *reposition_token,
                requested,
                configure_width,
                configure_height,
            );
            if matches!(kind, ConfigureKind::Reposition { .. }) && !stale {
                *reposition_pending = false;
            }
            if stale {
                return false;
            }

            // Consider the frame
            configure.position.0 += parent_origin.x;
            configure.position.1 += parent_origin.y;
            *last_configure = Some(configure);

            // The popup was constrained to a different size by the compositor
            let constrained = requested.width != configure_width as u32
                || requested.height != configure_height as u32;
            let new_size =
                LogicalSize { width: configure_width as u32, height: configure_height as u32 };

            // Always resize on the initial configure to properly initialize the viewport
            // destination and window geometry. This is required for fractional scaling
            // to work correctly: without calling resize(), viewport.set_destination()
            // is never called, and the compositor would interpret the buffer size as
            // logical pixels, making the popup appear at the wrong size. Also resize
            // when the compositor constrained us to a different size than requested.
            if matches!(kind, ConfigureKind::Initial) || constrained {
                self.resize(new_size);
                true
            } else {
                false
            }
        } else {
            tracing::error!(
                "configure_popup called for window type unequal of popup. This should never \
                 happen, because we start configuring with a popup"
            );
            false
        }
    }

    /// Creates (or drops) the CSD frame per `configure`'s decoration mode, and computes the
    /// surface size to apply, accounting for borders, configure bounds, and resize increments.
    ///
    /// Used by [`Self::configure_xdg_toplevel`] to configure the `xdg_toplevel`-based `Window`
    /// and `Dialog` surfaces from the same [`WindowConfigure`] event shape.
    fn configure_frame_and_size(
        &mut self,
        configure: &WindowConfigure,
        shm: &Shm,
        subcompositor: &Option<Arc<SubcompositorState>>,
    ) -> LogicalSize<u32> {
        // NOTE: when using fractional scaling or wl_compositor@v6 the scaling
        // should be delivered before the first configure, thus apply it to
        // properly scale the physical sizes provided by the users.
        if let Some(initial_size) = self.initial_size.take() {
            self.size = initial_size.to_logical(self.scale_factor());
            self.stateless_size = self.size;
        }

        if let Some(subcompositor) = subcompositor.as_ref().filter(|_| {
            configure.decoration_mode == DecorationMode::Client
                && self.frame.is_none()
                && !self.csd_fails
        }) {
            match WinitFrame::new(
                &self.window,
                shm,
                #[cfg(feature = "sctk-adwaita")]
                self.compositor.clone(),
                subcompositor.clone(),
                self.queue_handle.clone(),
                #[cfg(feature = "sctk-adwaita")]
                create_sctk_adwaita_config(self.theme),
            ) {
                Ok(mut frame) => {
                    frame.set_title(&self.title);
                    frame.set_scaling_factor(self.scale_factor);
                    // Hide the frame if we were asked to not decorate.
                    frame.set_hidden(!self.decorate);
                    self.frame = Some(frame);
                },
                Err(err) => {
                    warn!("Failed to create client side decorations frame: {err}");
                    self.csd_fails = true;
                },
            }
        } else if configure.decoration_mode == DecorationMode::Server {
            // Drop the frame for server side decorations to save resources.
            self.frame = None;
        }

        let stateless = Self::is_stateless(configure);

        let (mut new_size, constrain) = if let Some(frame) = self.frame.as_mut() {
            // Configure the window states.
            frame.update_state(configure.state);

            match configure.new_size {
                (Some(width), Some(height)) => {
                    let (width, height) = frame.subtract_borders(width, height);
                    let width = width.map(|w| w.get()).unwrap_or(1);
                    let height = height.map(|h| h.get()).unwrap_or(1);
                    ((width, height).into(), false)
                },
                (..) if stateless => (self.stateless_size, true),
                _ => (self.size, true),
            }
        } else {
            match configure.new_size {
                (Some(width), Some(height)) => ((width.get(), height.get()).into(), false),
                _ if stateless => (self.stateless_size, true),
                _ => (self.size, true),
            }
        };

        // Apply configure bounds only when compositor let the user decide what size to pick.
        if constrain {
            let bounds = self.surface_size_bounds(configure);
            new_size.width =
                bounds.0.map(|bound_w| new_size.width.min(bound_w.get())).unwrap_or(new_size.width);
            new_size.height = bounds
                .1
                .map(|bound_h| new_size.height.min(bound_h.get()))
                .unwrap_or(new_size.height);
        }

        // Apply size increments.
        //
        // We conditionally apply increments to avoid conflicts with the compositor's layout rules:
        // 1. If the window is floating (constrain == true), we snap to increments to ensure the
        //    app's grid alignment.
        // 2. If the user is interactively resizing (is_resizing), we snap the size to provide
        //    feedback.
        //
        // However, we MUST NOT snap if the compositor enforces a specific size (constrain == false,
        // or states like Maximized/Tiled). Snapping in these cases (e.g. corner tiling) would
        // shrink the window below the allocated area, creating visible gaps between valid
        // windows or screen edges.
        let was_resizing = matches!(
            &self.window,
            WindowType::Window { last_configure: Some(last), .. }
            | WindowType::Dialog { last_configure: Some(last), .. }
                if last.is_resizing()
        );
        if (constrain || configure.is_resizing() || was_resizing)
            && !configure.is_maximized()
            && !configure.is_fullscreen()
            && !configure.is_tiled()
            && let Some(increments) = self.resize_increments
        {
            // We use min size as a base size for the increments, similar to how X11 does it.
            //
            // This ensures that we can always reach the min size and the increments are
            // calculated from it.
            let increments = LogicalSize::new(increments.width.max(1), increments.height.max(1));
            let snap = |size: u32, min: u32, increment: u32, floor: u32| {
                let steps = size.saturating_sub(min) / increment;
                let floor_steps = floor.saturating_sub(min).div_ceil(increment);
                min + steps.max(floor_steps) * increment
            };
            let min = self.min_surface_size;
            let (width, height) = (
                snap(new_size.width, min.width, increments.width, MIN_WINDOW_SIZE.width),
                snap(new_size.height, min.height, increments.height, MIN_WINDOW_SIZE.height),
            );

            new_size = (width, height).into();
        }

        new_size
    }

    /// Update the last-received configure and resize if necessary.
    ///
    /// Used for both `Window` and `Dialog`, since both are backed by an `xdg_toplevel` and
    /// receive the same [`WindowConfigure`] event shape (unlike `Popup`, handled by
    /// [`Self::configure_popup`]).
    pub fn configure_xdg_toplevel(
        &mut self,
        configure: WindowConfigure,
        shm: &Shm,
        subcompositor: &Option<Arc<SubcompositorState>>,
    ) -> bool {
        let new_size = self.configure_frame_and_size(&configure, shm, subcompositor);

        let new_state = configure.state;
        let last_configure = match &mut self.window {
            WindowType::Window { last_configure, .. }
            | WindowType::Dialog { last_configure, .. } => last_configure,
            WindowType::Popup { .. } => {
                tracing::error!(
                    "configure_xdg_toplevel called for a `Popup`. This should never happen, \
                     because popups are configured through `configure_popup`"
                );
                return false;
            },
        };

        let old_state = last_configure.as_ref().map(|configure| configure.state);
        let decoration_mode_changed = last_configure
            .as_ref()
            .is_some_and(|last| last.decoration_mode != configure.decoration_mode);

        let state_change_requires_resize = old_state
            .map(|old_state| {
                !old_state
                    .symmetric_difference(new_state)
                    .difference(XdgWindowState::ACTIVATED | XdgWindowState::SUSPENDED)
                    .is_empty()
            })
            // NOTE: `None` is present for the initial configure, thus we must always resize.
            .unwrap_or(true);

        // NOTE: Set the configure before doing a resize, since we query it during it.
        *last_configure = Some(configure);

        if state_change_requires_resize
            || new_size != self.surface_size()
            || decoration_mode_changed
        {
            self.resize(new_size);
            true
        } else {
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stale_popup_configures_are_ignored() {
        let requested = LogicalSize::new(100, 80);
        assert!(!configure_is_stale(&ConfigureKind::Initial, true, 2, requested, 10, 10));
        assert!(configure_is_stale(
            &ConfigureKind::Reposition { token: 1 },
            true,
            2,
            requested,
            100,
            80
        ));
        assert!(!configure_is_stale(
            &ConfigureKind::Reposition { token: 2 },
            true,
            2,
            requested,
            100,
            80
        ));
        assert!(configure_is_stale(&ConfigureKind::Reactive, true, 2, requested, 90, 80));
        assert!(!configure_is_stale(&ConfigureKind::Reactive, true, 2, requested, 100, 80));
        assert!(!configure_is_stale(&ConfigureKind::Reactive, false, 2, requested, 90, 80));
    }
}
