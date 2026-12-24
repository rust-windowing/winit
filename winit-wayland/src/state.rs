use std::cell::RefCell;
use std::mem;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use foldhash::HashMap;
use sctk::compositor::{CompositorHandler, CompositorState};
use sctk::data_device_manager::DataDeviceManagerState;
use sctk::output::{OutputHandler, OutputState};
use sctk::primary_selection::PrimarySelectionManagerState;
use sctk::reexports::calloop::LoopHandle;
use sctk::reexports::client::backend::ObjectId;
use sctk::reexports::client::globals::GlobalList;
use sctk::reexports::client::protocol::wl_output::WlOutput;
use sctk::reexports::client::protocol::wl_surface::WlSurface;
use sctk::reexports::client::{Connection, Proxy, QueueHandle};
use sctk::registry::{ProvidesRegistryState, RegistryState};
use sctk::seat::SeatState;
use sctk::seat::pointer::ThemedPointer;
use sctk::shell::WaylandSurface;
use sctk::shell::xdg::XdgShell;
use sctk::shell::xdg::dialog::DialogHandler;
use sctk::shell::xdg::popup::{Popup as XdgPopup, PopupConfigure, PopupHandler};
use sctk::shell::xdg::window::{Window, WindowConfigure, WindowHandler};
use sctk::shm::slot::SlotPool;
use sctk::shm::{Shm, ShmHandler};
use sctk::subcompositor::SubcompositorState;
use winit_common::timestamp_handler::TimeStampExtender;
use winit_core::error::OsError;

use crate::WindowId;
use crate::data_transfer::DataTransferState;
use crate::event_loop::sink::EventSink;
use crate::output::MonitorHandle;
use crate::seat::{
    PointerConstraintsState, PointerGesturesState, RelativePointerState, TextInputState,
    WinitPointerData, WinitPointerDataExt, WinitSeatState,
};
use crate::types::bgr_effects::BgrEffectManager;
use crate::types::wp_fractional_scaling::FractionalScalingManager;
use crate::types::wp_tablet_input_v2::TabletManager;
use crate::types::wp_viewporter::ViewporterState;
use crate::types::xdg_activation::XdgActivationState;
use crate::types::xdg_toplevel_icon_manager::XdgToplevelIconManagerState;
use crate::window::WindowState;
use crate::window::handles::WindowRequests;

/// Winit's Wayland state.
#[derive(Debug)]
pub struct WinitState {
    /// The WlRegistry.
    pub registry_state: RegistryState,

    /// The state of the WlOutput handling.
    pub output_state: OutputState,

    /// The compositor state which is used to create new windows and regions.
    pub compositor_state: Arc<CompositorState>,

    /// The state of the subcompositor.
    pub subcompositor_state: Option<Arc<SubcompositorState>>,

    /// The seat state responsible for all sorts of input.
    pub seat_state: SeatState,

    /// The shm for software buffers, such as cursors.
    pub shm: Shm,

    /// The XDG shell that is used for windows.
    pub xdg_shell: XdgShell,

    /// The currently present windows.
    pub windows: RefCell<HashMap<WindowId, Arc<Mutex<WindowState>>>>,

    /// The requests from the `Window` to EventLoop, such as close operations and redraw requests.
    pub window_requests: RefCell<HashMap<WindowId, Arc<WindowRequests>>>,

    /// The events that were generated directly from the window.
    pub window_events_sink: Arc<Mutex<EventSink>>,

    /// The update for the `windows` coming from the compositor.
    pub window_compositor_updates: Vec<WindowCompositorUpdate>,

    /// Currently handled seats.
    pub seats: HashMap<ObjectId, WinitSeatState>,

    /// Currently present cursor surfaces.
    pub pointer_surfaces: HashMap<ObjectId, Arc<ThemedPointer<WinitPointerData>>>,

    /// The state of the text input on the client.
    pub text_input_state: Option<TextInputState>,

    /// Observed monitors.
    pub monitors: Arc<Mutex<Vec<MonitorHandle>>>,

    /// Sink to accumulate window events from the compositor, which is latter dispatched in
    /// event loop run.
    pub events_sink: EventSink,

    /// Xdg activation.
    pub xdg_activation: Option<XdgActivationState>,

    /// Xdg toplevel icon manager
    pub xdg_toplevel_icon_manager: Option<XdgToplevelIconManagerState>,

    /// The pool where images are allocated (used for window icons and custom cursors)
    pub image_pool: Arc<Mutex<SlotPool>>,

    /// Relative pointer.
    pub relative_pointer: Option<RelativePointerState>,

    /// Tablet manager.
    pub tablet_state: Option<TabletManager>,

    /// Pointer constraints to handle pointer locking and confining.
    pub pointer_constraints: Option<Arc<PointerConstraintsState>>,

    /// Pointer gestures to handle pinch, rotate, and pan
    pub pointer_gestures: Option<PointerGesturesState>,

    /// Viewporter state on the given window.
    pub viewporter_state: Option<ViewporterState>,

    /// Data device manager state on the given window.
    pub data_device_manager_state: Option<DataDeviceManagerState>,

    /// Primary selection manager state.
    pub primary_selection_manager_state: Option<PrimarySelectionManagerState>,

    /// Fractional scaling manager.
    pub fractional_scaling_manager: Option<FractionalScalingManager>,

    /// Blur manager.
    pub blur_manager: Option<BgrEffectManager>,

    /// Drag-and-drop and clipboard state.
    pub data_transfer_state: DataTransferState,

    /// Loop handle to re-register event sources, such as keyboard repeat.
    pub loop_handle: LoopHandle<'static, Self>,

    /// Whether we have dispatched events to the user thus we want to
    /// send `AboutToWait` and normally wakeup the user.
    pub dispatched_events: bool,

    /// Whether the user initiated a wake up.
    pub proxy_wake_up: bool,

    pub(crate) timestamp_extender: TimeStampExtender,

    /// The windows destroyed outside of the event loop iteration.
    /// The event loop must still send `WindowEvent::Destroyed` for them.
    pub destroyed_windows_outside_event_loop: Vec<WindowId>,
}

impl WinitState {
    pub fn new(
        globals: &GlobalList,
        queue_handle: &QueueHandle<Self>,
        loop_handle: LoopHandle<'static, WinitState>,
    ) -> Result<Self, OsError> {
        let registry_state = RegistryState::new(globals);
        let compositor_state =
            CompositorState::bind(globals, queue_handle).map_err(|err| os_error!(err))?;
        let subcompositor_state = match SubcompositorState::bind(
            compositor_state.wl_compositor().clone(),
            globals,
            queue_handle,
        ) {
            Ok(c) => Some(c),
            Err(e) => {
                tracing::warn!("Subcompositor protocol not available, ignoring CSD: {e:?}");
                None
            },
        };

        let output_state = OutputState::new(globals, queue_handle);
        let monitors = output_state.outputs().map(MonitorHandle::new).collect();

        let seat_state = SeatState::new(globals, queue_handle);

        let mut seats = HashMap::default();
        for seat in seat_state.seats() {
            seats.insert(seat.id(), WinitSeatState::new());
        }

        let (viewporter_state, fractional_scaling_manager) =
            if let Ok(fsm) = FractionalScalingManager::new(globals, queue_handle) {
                (ViewporterState::new(globals, queue_handle).ok(), Some(fsm))
            } else {
                (None, None)
            };

        let data_device_manager_state = match DataDeviceManagerState::bind(globals, queue_handle) {
            Ok(state) => Some(state),
            Err(e) => {
                tracing::warn!(
                    "Data device manager not available, clipboard and drag-and-drop disabled: \
                     {e:?}"
                );
                None
            },
        };

        let primary_selection_manager_state =
            PrimarySelectionManagerState::bind(globals, queue_handle).ok();

        let shm = Shm::bind(globals, queue_handle).map_err(|err| os_error!(err))?;
        let image_pool = Arc::new(Mutex::new(SlotPool::new(2, &shm).unwrap()));

        Ok(Self {
            registry_state,
            compositor_state: Arc::new(compositor_state),
            subcompositor_state: subcompositor_state.map(Arc::new),
            output_state,
            seat_state,
            shm,

            xdg_shell: XdgShell::bind(globals, queue_handle).map_err(|err| os_error!(err))?,
            xdg_activation: XdgActivationState::bind(globals, queue_handle).ok(),
            xdg_toplevel_icon_manager: XdgToplevelIconManagerState::bind(globals, queue_handle)
                .ok(),

            image_pool,

            windows: Default::default(),
            window_requests: Default::default(),
            window_compositor_updates: Vec::new(),
            window_events_sink: Default::default(),
            viewporter_state,
            data_device_manager_state,
            primary_selection_manager_state,
            fractional_scaling_manager,
            blur_manager: BgrEffectManager::new(globals, queue_handle).ok(),

            data_transfer_state: Default::default(),

            seats,
            text_input_state: TextInputState::new(globals, queue_handle).ok(),

            relative_pointer: RelativePointerState::new(globals, queue_handle).ok(),
            tablet_state: TabletManager::new(globals, queue_handle).ok(),
            pointer_constraints: PointerConstraintsState::new(globals, queue_handle)
                .map(Arc::new)
                .ok(),
            pointer_surfaces: Default::default(),
            pointer_gestures: PointerGesturesState::new(globals, queue_handle).ok(),

            monitors: Arc::new(Mutex::new(monitors)),
            events_sink: EventSink::new(),
            loop_handle,
            // Make it true by default.
            dispatched_events: true,
            proxy_wake_up: false,
            timestamp_extender: TimeStampExtender::default(),
            destroyed_windows_outside_event_loop: Vec::new(),
        })
    }

    /// Remove all windows when they are requested to close
    /// This can be used when not in sync with the eventloop a cleanup
    /// shall be done
    pub(crate) fn execute_close_window(&mut self) {
        for id in self
            .window_requests
            .get_mut()
            .iter()
            .filter_map(|p| if p.1.closed.load(Ordering::Relaxed) { Some(*p.0) } else { None })
            .collect::<Vec<_>>()
        {
            let mut out = Vec::new();
            if self.find_windows_to_close(&id, &mut out) {
                for window_id in out.into_iter().rev() {
                    self.destroyed_windows_outside_event_loop.push(window_id);
                    self.remove_window(&window_id);
                }
            }
        }
    }

    /// Drop the window from the window requests and the window list
    /// If no user application holds a pointer to the window the window will be closed
    pub(crate) fn remove_window(&mut self, w: &WindowId) {
        let parent = self.windows.get_mut().get_mut(w).unwrap().lock().unwrap().parent();

        if let Some(p) = parent.and_then(|p| self.windows.get_mut().get_mut(&p)) {
            p.lock().unwrap().remove_child(w)
        }

        let window_requests = self.window_requests.get_mut();
        window_requests.get(w).unwrap().take_closed();
        mem::drop(window_requests.remove(w));
        mem::drop(self.windows.get_mut().remove(w));
        // Creating a popup during an application callback can enqueue its
        // initial configure after this iteration has taken pending updates.
        // Remove updates for the destroyed window so the next iteration
        // cannot process them against the state we just removed.
        self.window_compositor_updates.retain(|update| update.window_id != *w);
    }

    /// Recursive closing all windows from the child to the parent
    pub(crate) fn find_windows_to_close(
        &mut self,
        window_id: &WindowId,
        out: &mut Vec<WindowId>,
    ) -> bool {
        if !self
            .window_requests
            .get_mut()
            .get(window_id)
            .is_some_and(|w| w.closed.load(Ordering::Relaxed))
        {
            return false;
        }

        out.push(*window_id);
        fn window_to_close(window_id: &WindowId, out: &mut Vec<WindowId>, state: &mut WinitState) {
            // We don't need to check here if it should be closed, because if the parent should
            // be closed all children must be closed as well
            let Some(window_state) = state.windows.get_mut().get(window_id) else {
                return;
            };
            let children = window_state.lock().unwrap().children().clone();
            // First all children and then all subchildren
            out.extend(&children);
            for child in children.clone() {
                window_to_close(&child, out, state);
            }
        }
        window_to_close(window_id, out, self);

        true
    }

    pub fn scale_factor_changed(
        &mut self,
        surface: &WlSurface,
        scale_factor: f64,
        is_legacy: bool,
    ) {
        // Check if the cursor surface.
        let window_id = super::make_wid(surface);

        if let Some(window) = self.windows.get_mut().get(&window_id) {
            // Don't update the scaling factor, when legacy method is used.
            if is_legacy && self.fractional_scaling_manager.is_some() {
                return;
            }

            // The scale factor change is for the window.
            let pos = if let Some(pos) = self
                .window_compositor_updates
                .iter()
                .position(|update| update.window_id == window_id)
            {
                pos
            } else {
                self.window_compositor_updates.push(WindowCompositorUpdate::new(window_id));
                self.window_compositor_updates.len() - 1
            };

            // Update the scale factor right away.
            window.lock().unwrap().set_scale_factor(scale_factor);
            self.window_compositor_updates[pos].scale_changed = true;
        } else if let Some(pointer) = self.pointer_surfaces.get(&surface.id()) {
            // Get the window, where the pointer resides right now.
            let focused_window = match pointer.pointer().winit_data().data().focused_window() {
                Some(focused_window) => focused_window,
                None => return,
            };

            if let Some(window_state) = self.windows.get_mut().get(&focused_window) {
                window_state.lock().unwrap().reload_cursor_style()
            }
        }
    }

    pub fn queue_close(updates: &mut Vec<WindowCompositorUpdate>, window_id: WindowId) {
        let pos = if let Some(pos) = updates.iter().position(|update| update.window_id == window_id)
        {
            pos
        } else {
            updates.push(WindowCompositorUpdate::new(window_id));
            updates.len() - 1
        };

        updates[pos].close_window = true;
    }

    /// Handle an `xdg_toplevel` configure event, shared by `Window` and `Dialog`
    fn configure_xdg_toplevel(&mut self, window_id: WindowId, configure: WindowConfigure) {
        let Some(window) = self.windows.get_mut().get_mut(&window_id) else {
            tracing::debug!("got configure for dead window {window_id:?}, ignoring it");
            return;
        };
        let index = if let Some(index) =
            self.window_compositor_updates.iter().position(|update| update.window_id == window_id)
        {
            index
        } else {
            self.window_compositor_updates.push(WindowCompositorUpdate::new(window_id));
            self.window_compositor_updates.len() - 1
        };

        // Populate the configure to the window.
        let (resized, was_suspended, suspended) = {
            let mut window = window.lock().unwrap();
            let was_suspended = window.is_suspended();
            let resized =
                window.configure_xdg_toplevel(configure, &self.shm, &self.subcompositor_state);
            (resized, was_suspended, window.is_suspended())
        };
        self.window_compositor_updates[index].resized |= resized;
        if suspended != was_suspended {
            self.window_compositor_updates[index].occluded = Some(suspended);
        }

        // NOTE: configure demands wl_surface::commit, however winit doesn't commit on behalf of
        // the users, since it can break a lot of things, thus it'll ask users to redraw instead.
        self.window_requests
            .get_mut()
            .get(&window_id)
            .unwrap()
            .redraw_requested
            .store(true, Ordering::Relaxed);

        // Manually mark that we've got an event, since configure may not generate a resize.
        self.dispatched_events = true;
    }
}

impl ShmHandler for WinitState {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}

impl WindowHandler for WinitState {
    fn request_close(&mut self, _: &Connection, _: &QueueHandle<Self>, window: &Window) {
        let window_id = super::make_wid(window.wl_surface());
        if !self.windows.get_mut().contains_key(&window_id) {
            tracing::debug!("got close request for dead window {window_id:?}, ignoring it");
            return;
        }
        Self::queue_close(&mut self.window_compositor_updates, window_id);
    }

    fn configure(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        window: &Window,
        configure: WindowConfigure,
        _serial: u32,
    ) {
        let window_id = super::make_wid(window.wl_surface());
        self.configure_xdg_toplevel(window_id, configure);
    }
}

impl PopupHandler for WinitState {
    fn configure(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        popup: &XdgPopup,
        configure: PopupConfigure,
    ) {
        let window_id = super::make_wid(popup.wl_surface());
        let Some(window) = self.windows.get_mut().get_mut(&window_id) else {
            tracing::debug!("got configure for dead window {window_id:?}, ignoring it");
            return;
        };

        let index = if let Some(index) =
            self.window_compositor_updates.iter().position(|update| update.window_id == window_id)
        {
            index
        } else {
            self.window_compositor_updates.push(WindowCompositorUpdate::new(window_id));
            self.window_compositor_updates.len() - 1
        };

        self.window_compositor_updates[index].resized |=
            window.lock().unwrap().configure_popup(configure);

        // NOTE: configure demands wl_surface::commit, however winit doesn't commit on behalf of the
        // users, since it can break a lot of things, thus it'll ask users to redraw instead
        self.window_requests
            .get_mut()
            .get(&window_id)
            .unwrap()
            .redraw_requested
            .store(true, Ordering::Relaxed);

        // Manually mark that we've got an event, since configure may not generate a resize.
        self.dispatched_events = true;
    }

    fn done(&mut self, _: &Connection, _: &QueueHandle<Self>, popup: &XdgPopup) {
        let window_id = super::make_wid(popup.wl_surface());
        if !self.windows.get_mut().contains_key(&window_id) {
            tracing::debug!("got popup_done for dead popup {window_id:?}, ignoring it");
            return;
        }
        if let Some(window_requests) = self.window_requests.get_mut().get(&window_id) {
            window_requests.closed.store(true, Ordering::Relaxed);
        }
        Self::queue_close(&mut self.window_compositor_updates, window_id);
    }
}

impl DialogHandler for WinitState {
    fn configure(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        dialog: &sctk::shell::xdg::dialog::Dialog,
        configure: sctk::shell::xdg::window::WindowConfigure,
        _serial: u32,
    ) {
        let window_id = super::make_wid(dialog.wl_surface());
        self.configure_xdg_toplevel(window_id, configure);
    }
    fn request_close(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        window: &sctk::shell::xdg::dialog::Dialog,
    ) {
        let window_id = super::make_wid(window.wl_surface());
        if !self.windows.get_mut().contains_key(&window_id) {
            tracing::debug!("got close request for dead dialog {window_id:?}, ignoring it");
            return;
        }
        Self::queue_close(&mut self.window_compositor_updates, window_id);
    }
}

impl OutputHandler for WinitState {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.output_state
    }

    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, output: WlOutput) {
        self.monitors.lock().unwrap().push(MonitorHandle::new(output));
    }

    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, updated: WlOutput) {
        let mut monitors = self.monitors.lock().unwrap();
        let updated = MonitorHandle::new(updated);
        if let Some(pos) = monitors.iter().position(|output| output == &updated) {
            monitors[pos] = updated
        } else {
            monitors.push(updated)
        }
    }

    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, removed: WlOutput) {
        let mut monitors = self.monitors.lock().unwrap();
        let removed = MonitorHandle::new(removed);
        if let Some(pos) = monitors.iter().position(|output| output == &removed) {
            monitors.remove(pos);
        }
    }
}

impl CompositorHandler for WinitState {
    fn transform_changed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &WlSurface,
        _: wayland_client::protocol::wl_output::Transform,
    ) {
        // TODO(kchibisov) we need to expose it somehow in winit.
    }

    fn surface_enter(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &WlSurface,
        _: &WlOutput,
    ) {
    }

    fn surface_leave(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &WlSurface,
        _: &WlOutput,
    ) {
    }

    fn scale_factor_changed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        surface: &WlSurface,
        scale_factor: i32,
    ) {
        self.scale_factor_changed(surface, scale_factor as f64, true)
    }

    fn frame(&mut self, _: &Connection, _: &QueueHandle<Self>, surface: &WlSurface, _: u32) {
        let window_id = super::make_wid(surface);
        let window = match self.windows.get_mut().get(&window_id) {
            Some(window) => window,
            None => return,
        };

        // In case we have a redraw requested we must indicate the wake up.
        if self
            .window_requests
            .get_mut()
            .get(&window_id)
            .unwrap()
            .redraw_requested
            .load(Ordering::Relaxed)
        {
            self.dispatched_events = true;
        }

        window.lock().unwrap().frame_callback_received();
    }
}

impl ProvidesRegistryState for WinitState {
    sctk::registry_handlers![OutputState, SeatState];

    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry_state
    }
}

// The window update coming from the compositor.
#[derive(Debug, Clone, Copy)]
pub struct WindowCompositorUpdate {
    /// The id of the window this updates belongs to.
    pub window_id: WindowId,

    /// New window size.
    pub resized: bool,

    /// New scale factor.
    pub scale_changed: bool,

    /// Close the window.
    pub close_window: bool,

    /// The window became suspended (`Some(true)`) or stopped being suspended (`Some(false)`).
    pub occluded: Option<bool>,
}

impl WindowCompositorUpdate {
    fn new(window_id: WindowId) -> Self {
        Self {
            window_id,
            resized: false,
            scale_changed: false,
            close_window: false,
            occluded: None,
        }
    }
}

sctk::delegate_dispatch2!(WinitState);
sctk::delegate_registry!(WinitState);
