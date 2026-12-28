//! The event-loop routines.

use std::cell::{Cell, RefCell};
use std::io::{ErrorKind, Result as IOResult};
use std::mem;
use std::os::fd::OwnedFd;
use std::os::unix::io::{AsFd, AsRawFd, BorrowedFd, RawFd};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use calloop::ping::Ping;
use dpi::LogicalSize;
use rustix::event::{PollFd, PollFlags};
use rustix::pipe::{self, PipeFlags};
use sctk::reexports::calloop_wayland_source::WaylandSource;
use sctk::reexports::client::backend::WaylandError;
use sctk::reexports::client::{Connection, QueueHandle, globals};
use tracing::warn;
use winit_core::application::ApplicationHandler;
use winit_core::cursor::{CustomCursor as CoreCustomCursor, CustomCursorSource};
use winit_core::data_transfer::{DataTransfer, DataTransferId, DataTransferSend, TransferType};
use winit_core::error::{
    CreateWindowError, CustomCursorError, EventLoopError, FetchError, OsError, TransferError,
    UnknownTransfer,
};
use winit_core::event::{DeviceEvent, StartCause, SurfaceSizeWriter, WindowEvent};
use winit_core::event_loop::never_return::EventLoopExtNeverReturn;
use winit_core::event_loop::primary_selection::PrimarySelectionExt;
use winit_core::event_loop::pump_events::{EventLoopExtPumpEvents, PumpStatus};
use winit_core::event_loop::register::EventLoopExtRegister;
use winit_core::event_loop::run_on_demand::EventLoopExtRunOnDemand;
use winit_core::event_loop::{
    ActiveEventLoop as RootActiveEventLoop, AsyncRequestSerial, ControlFlow, DeviceEvents,
    DndAction, DragIcon, EventLoopProvider, OwnedDisplayHandle as CoreOwnedDisplayHandle,
};
use winit_core::monitor::MonitorHandle as CoreMonitorHandle;
use winit_core::window::{Theme, WindowType};

use crate::types::cursor::WaylandCustomCursor;

mod proxy;
pub mod sink;

use proxy::EventLoopProxy;
use sink::EventSink;
pub use winit_core::event_loop::EventLoopProxy as CoreEventLoopProxy;

use super::WindowId;
use super::output::MonitorHandle;
use super::state::{WindowCompositorUpdate, WinitState};
use super::window::state::FrameCallbackState;

type WaylandDispatcher = calloop::Dispatcher<'static, WaylandSource<WinitState>, WinitState>;

#[derive(Debug)]
pub(crate) enum Event {
    WindowEvent { window_id: WindowId, event: WindowEvent },
    DeviceEvent { event: DeviceEvent },
}

/// The Wayland event loop.
#[derive(Debug)]
pub struct EventLoop {
    /// Has `run` or `run_on_demand` been called or a call to `pump_events` that starts the loop
    loop_running: bool,

    buffer_sink: EventSink,
    compositor_updates: Vec<WindowCompositorUpdate>,
    window_ids: Vec<WindowId>,

    /// The Wayland dispatcher to has raw access to the queue when needed, such as
    /// when creating a new window.
    wayland_dispatcher: WaylandDispatcher,

    /// Connection to the wayland server.
    handle: Arc<OwnedDisplayHandle>,

    /// Event loop window target.
    active_event_loop: ActiveEventLoop,

    // XXX drop after everything else, just to be safe.
    /// Calloop's event loop.
    event_loop: calloop::EventLoop<'static, WinitState>,

    pump_event_notifier: Option<PumpEventNotifier>,
}

impl EventLoop {
    pub fn new() -> Result<EventLoop, EventLoopError> {
        static EVENT_LOOP_CREATED: AtomicBool = AtomicBool::new(false);
        if EVENT_LOOP_CREATED.swap(true, Ordering::Relaxed) {
            // For better cross-platformness.
            return Err(EventLoopError::RecreationAttempt);
        }

        let connection = Connection::connect_to_env().map_err(|err| os_error!(err))?;

        let (globals, mut event_queue) =
            globals::registry_queue_init(&connection).map_err(|err| os_error!(err))?;
        let queue_handle = event_queue.handle();

        let event_loop =
            calloop::EventLoop::<WinitState>::try_new().map_err(|err| os_error!(err))?;

        let mut winit_state = WinitState::new(&globals, &queue_handle, event_loop.handle())?;

        // NOTE: do a roundtrip after binding the globals to prevent potential
        // races with the server.
        event_queue.roundtrip(&mut winit_state).map_err(|err| os_error!(err))?;

        // Register Wayland source.
        let wayland_source = WaylandSource::new(connection.clone(), event_queue);
        let wayland_dispatcher =
            calloop::Dispatcher::new(wayland_source, |_, queue, winit_state: &mut WinitState| {
                let result = queue.dispatch_pending(winit_state);
                if result.is_ok()
                    && (!winit_state.events_sink.is_empty()
                        || !winit_state.window_compositor_updates.is_empty())
                {
                    winit_state.dispatched_events = true;
                }
                result
            });

        event_loop
            .handle()
            .register_dispatcher(wayland_dispatcher.clone())
            .map_err(|err| os_error!(err))?;

        // Setup the user proxy.
        let (ping, ping_source) = calloop::ping::make_ping().unwrap();
        event_loop
            .handle()
            .insert_source(ping_source, move |_, _, winit_state: &mut WinitState| {
                winit_state.dispatched_events = true;
                winit_state.proxy_wake_up = true;
            })
            .map_err(|err| os_error!(err))?;

        // An event's loop awakener to wake up for window events from winit's windows.
        let (event_loop_awakener, event_loop_awakener_source) =
            calloop::ping::make_ping().map_err(|err| os_error!(err))?;

        event_loop
            .handle()
            .insert_source(event_loop_awakener_source, move |_, _, winit_state: &mut WinitState| {
                // Mark that we have something to dispatch.
                winit_state.dispatched_events = true;
            })
            .map_err(|err| os_error!(err))?;

        let handle = Arc::new(OwnedDisplayHandle::new(connection));
        let active_event_loop = ActiveEventLoop {
            handle: handle.clone(),
            wayland_dispatcher: wayland_dispatcher.clone(),
            event_loop_awakener,
            event_loop_proxy: EventLoopProxy::new(ping).into(),
            queue_handle,
            control_flow: Cell::new(ControlFlow::default()),
            exit: Cell::new(None),
            state: RefCell::new(winit_state),
        };

        let event_loop = Self {
            loop_running: false,
            compositor_updates: Vec::new(),
            buffer_sink: EventSink::default(),
            window_ids: Vec::new(),
            handle,
            wayland_dispatcher,
            event_loop,
            active_event_loop,
            pump_event_notifier: None,
        };

        Ok(event_loop)
    }

    fn poll_events_with_timeout(
        &mut self,
        mut timeout: Option<Duration>,
        app: &mut dyn ApplicationHandler,
    ) {
        let cause = loop {
            let start = Instant::now();

            timeout = {
                let control_flow_timeout = match self.control_flow() {
                    ControlFlow::Wait => None,
                    ControlFlow::Poll => Some(Duration::ZERO),
                    ControlFlow::WaitUntil(wait_deadline) => {
                        Some(wait_deadline.saturating_duration_since(start))
                    },
                };
                min_timeout(control_flow_timeout, timeout)
            };

            // NOTE Ideally we should flush as the last thing we do before polling
            // to wait for events, and this should be done by the calloop
            // WaylandSource but we currently need to flush writes manually.
            //
            // Checking for flush error is essential to perform an exit with error, since
            // once we have a protocol error, we could get stuck retrying...
            if self.handle.connection.flush().is_err() {
                self.set_exit_code(1);
                return;
            }

            if let Err(error) = self.loop_dispatch(timeout) {
                // NOTE We exit on errors from dispatches, since if we've got protocol error
                // libwayland-client/wayland-rs will inform us anyway, but crashing downstream is
                // not really an option. Instead we inform that the event loop got
                // destroyed. We may communicate an error that something was
                // terminated, but winit doesn't provide us with an API to do that
                // via some event. Still, we set the exit code to the error's OS
                // error code, or to 1 if not possible.
                let exit_code = error.raw_os_error().unwrap_or(1);
                self.set_exit_code(exit_code);
                return;
            }

            // NB: `StartCause::Init` is handled as a special case and doesn't need
            // to be considered here
            let cause = match self.control_flow() {
                ControlFlow::Poll => StartCause::Poll,
                ControlFlow::Wait => StartCause::WaitCancelled { start, requested_resume: None },
                ControlFlow::WaitUntil(deadline) => {
                    if Instant::now() < deadline {
                        StartCause::WaitCancelled { start, requested_resume: Some(deadline) }
                    } else {
                        StartCause::ResumeTimeReached { start, requested_resume: deadline }
                    }
                },
            };

            // Reduce spurious wake-ups.
            let dispatched_events = self.with_state(|state| state.dispatched_events);
            if matches!(cause, StartCause::WaitCancelled { .. })
                && !dispatched_events
                && timeout.is_none()
            {
                continue;
            }

            break cause;
        };

        self.single_iteration(app, cause);
    }

    fn single_iteration(&mut self, app: &mut dyn ApplicationHandler, cause: StartCause) {
        // NOTE currently just indented to simplify the diff

        // We retain these grow-only scratch buffers as part of the EventLoop
        // for the sake of avoiding lots of reallocs. We take them here to avoid
        // trying to mutably borrow `self` more than once and we swap them back
        // when finished.
        let mut compositor_updates = std::mem::take(&mut self.compositor_updates);
        let mut buffer_sink = std::mem::take(&mut self.buffer_sink);
        let mut window_ids = std::mem::take(&mut self.window_ids);

        app.new_events(&self.active_event_loop, cause);

        // NB: For consistency all platforms must call `can_create_surfaces` even though Wayland
        // applications don't themselves have a formal surface destroy/create lifecycle.
        if cause == StartCause::Init {
            app.can_create_surfaces(&self.active_event_loop);
        }

        // Indicate user wake up.
        if self.with_state(|state| mem::take(&mut state.proxy_wake_up)) {
            app.proxy_wake_up(&self.active_event_loop);
        }

        let destroyed_windows =
            self.with_state(|state| mem::take(&mut state.destroyed_windows_outside_event_loop));
        for window_id in destroyed_windows {
            app.window_event(&self.active_event_loop, window_id, WindowEvent::Destroyed);
        }

        // Drain the pending compositor updates.
        self.with_state(|state| compositor_updates.append(&mut state.window_compositor_updates));

        for mut compositor_update in compositor_updates.drain(..) {
            let window_id = compositor_update.window_id;

            // Never send events for a window the event loop no longer manages: it already got
            // `Destroyed`, and the lookups below expect the window to be present.
            if !self.with_state(|state| state.windows.get_mut().contains_key(&window_id)) {
                continue;
            }

            if compositor_update.scale_changed {
                let (physical_size, scale_factor) = self.with_state(|state| {
                    let windows = state.windows.get_mut();
                    let window = windows.get(&window_id).unwrap().lock().unwrap();
                    let size = window.surface_size_physical();
                    (size, window.scale_factor())
                });

                // Stash the old window size.
                let old_physical_size = physical_size;

                let new_surface_size = Arc::new(Mutex::new(physical_size));
                let event = WindowEvent::ScaleFactorChanged {
                    scale_factor,
                    surface_size_writer: SurfaceSizeWriter::new(Arc::downgrade(&new_surface_size)),
                };

                app.window_event(&self.active_event_loop, window_id, event);

                let physical_size = *new_surface_size.lock().unwrap();
                drop(new_surface_size);

                // Resize the window when user altered the size.
                if old_physical_size != physical_size {
                    self.with_state(|state| {
                        let windows = state.windows.get_mut();
                        let mut window = windows.get(&window_id).unwrap().lock().unwrap();

                        let new_logical_size: LogicalSize<f64> =
                            physical_size.to_logical(scale_factor);
                        window.request_surface_size(new_logical_size.into());
                    });

                    // Make it queue resize.
                    compositor_update.resized = true;
                }
            }

            // NOTE: Rescale changed the physical size which winit operates in, thus we should
            // resize.
            if compositor_update.resized || compositor_update.scale_changed {
                let physical_size = self.with_state(|state| {
                    let windows = state.windows.get_mut();
                    let window = windows.get(&window_id).unwrap().lock().unwrap();

                    let size = window.surface_size_physical();

                    // Mark the window as needed a redraw.
                    state
                        .window_requests
                        .get_mut()
                        .get_mut(&window_id)
                        .unwrap()
                        .redraw_requested
                        .store(true, Ordering::Relaxed);

                    size
                });

                let event = WindowEvent::SurfaceResized(physical_size);
                app.window_event(&self.active_event_loop, window_id, event);
            }

            if compositor_update.close_window {
                app.window_event(&self.active_event_loop, window_id, WindowEvent::CloseRequested);
            }
        }

        // Push the events directly from the window.
        self.with_state(|state| {
            buffer_sink.append(&mut state.window_events_sink.lock().unwrap());
        });
        for event in buffer_sink.drain() {
            match event {
                Event::WindowEvent { window_id, event } => {
                    // Never send events for a window the event loop no longer manages: it
                    // already got `Destroyed`, or its creation failed.
                    if self.with_state(|state| state.windows.get_mut().contains_key(&window_id)) {
                        app.window_event(&self.active_event_loop, window_id, event)
                    }
                },
                Event::DeviceEvent { event } => {
                    app.device_event(&self.active_event_loop, None, event)
                },
            }
        }

        // Handle non-synthetic events.
        self.with_state(|state| {
            buffer_sink.append(&mut state.events_sink);
        });
        for event in buffer_sink.drain() {
            match event {
                Event::WindowEvent { window_id, event } => {
                    // Never send events for a window the event loop no longer manages: it
                    // already got `Destroyed`, or its creation failed.
                    if self.with_state(|state| state.windows.get_mut().contains_key(&window_id)) {
                        app.window_event(&self.active_event_loop, window_id, event)
                    }
                },
                Event::DeviceEvent { event } => {
                    app.device_event(&self.active_event_loop, None, event)
                },
            }
        }

        // Data transfer per iteration bookkeeping
        self.with_state(|state| state.data_transfer_state.settle_drops());

        // Collect the window ids
        self.with_state(|state| {
            window_ids.extend(state.window_requests.get_mut().keys());
        });

        for window_id in window_ids.iter() {
            if self.with_state(|state| state.window_requests.get_mut().get(window_id).is_none()) {
                continue; // The element might not exist anymore so just ignore
            }
            let mut windows_to_close = Vec::new();
            if self
                .with_state(|state| state.find_windows_to_close(window_id, &mut windows_to_close))
            {
                for w in windows_to_close.into_iter().rev() {
                    self.with_state(|state| {
                        state.remove_window(&w);
                    });
                    app.window_event(&self.active_event_loop, w, WindowEvent::Destroyed);
                }
                continue;
            }

            let event = self.with_state(|state| {
                let mut window =
                    state.windows.get_mut().get_mut(window_id).unwrap().lock().unwrap();

                if window.frame_callback_state() == FrameCallbackState::Requested {
                    return None;
                }

                // Reset the frame callbacks state.
                window.frame_callback_reset();
                let window_requests = state.window_requests.get_mut();
                let mut redraw_requested =
                    window_requests.get(window_id).unwrap().take_redraw_requested();

                // Redraw the frame while at it.
                redraw_requested |= window.refresh_frame();

                redraw_requested.then_some(WindowEvent::RedrawRequested)
            });

            if let Some(event) = event {
                app.window_event(&self.active_event_loop, *window_id, event);
            }
        }

        // Reset the hint that we've dispatched events.
        self.with_state(|state| {
            state.dispatched_events = false;
        });

        // This is always the last event we dispatch before poll again
        app.about_to_wait(&self.active_event_loop);

        // Update the window frames and schedule redraws.
        let mut wake_up = false;
        for window_id in window_ids.drain(..) {
            wake_up |= self.with_state(|state| match state.windows.get_mut().get_mut(&window_id) {
                Some(window) => {
                    let refresh = window.lock().unwrap().refresh_frame();
                    if refresh {
                        state
                            .window_requests
                            .get_mut()
                            .get_mut(&window_id)
                            .unwrap()
                            .redraw_requested
                            .store(true, Ordering::Relaxed);
                    }

                    refresh
                },
                None => false,
            });
        }

        // Wakeup event loop if needed.
        //
        // If the user draws from the `AboutToWait` this is likely not required, however
        // we can't do much about it.
        if wake_up {
            self.active_event_loop.event_loop_awakener.ping();
        }

        std::mem::swap(&mut self.compositor_updates, &mut compositor_updates);
        std::mem::swap(&mut self.buffer_sink, &mut buffer_sink);
        std::mem::swap(&mut self.window_ids, &mut window_ids);
    }

    #[inline]
    pub fn window_target(&self) -> &dyn RootActiveEventLoop {
        &self.active_event_loop
    }

    fn with_state<'a, U: 'a, F: FnOnce(&'a mut WinitState) -> U>(&'a mut self, callback: F) -> U {
        let state = self.active_event_loop.state.get_mut();
        callback(state)
    }

    fn loop_dispatch<D: Into<Option<std::time::Duration>>>(&mut self, timeout: D) -> IOResult<()> {
        let state = &mut self.active_event_loop.state.get_mut();

        self.event_loop.dispatch(timeout, state).map_err(|error| {
            tracing::error!("Error dispatching event loop: {}", error);
            error.into()
        })
    }

    fn roundtrip(&mut self) -> Result<usize, OsError> {
        let state = &mut self.active_event_loop.state.get_mut();

        let mut wayland_source = self.wayland_dispatcher.as_source_mut();
        let event_queue = wayland_source.queue();
        event_queue.roundtrip(state).map_err(|err| os_error!(err))
    }

    fn control_flow(&self) -> ControlFlow {
        self.active_event_loop.control_flow()
    }

    fn exiting(&self) -> bool {
        self.active_event_loop.exiting()
    }

    fn set_exit_code(&self, code: i32) {
        self.active_event_loop.set_exit_code(code)
    }

    fn exit_code(&self) -> Option<i32> {
        self.active_event_loop.exit_code()
    }
}

impl EventLoopProvider for EventLoop {
    fn run_app(
        mut self: Box<Self>,
        mut app: Box<dyn ApplicationHandler>,
    ) -> Result<(), EventLoopError> {
        let result = self.run_app_on_demand(&mut *app);
        // SAFETY: ensure that the state is dropped before the exit from the event loop.
        drop(app);
        result
    }

    #[inline(always)]
    fn pump_events_ext(&mut self) -> Option<&mut dyn EventLoopExtPumpEvents> {
        Some(self)
    }

    #[inline(always)]
    fn run_on_demand_ext(&mut self) -> Option<&mut dyn EventLoopExtRunOnDemand> {
        Some(self)
    }

    fn into_register(
        self: Box<Self>,
    ) -> Result<Box<dyn EventLoopExtRegister>, Box<dyn EventLoopProvider>> {
        Err(self)
    }

    fn into_never_return(
        self: Box<Self>,
    ) -> Result<Box<dyn EventLoopExtNeverReturn>, Box<dyn EventLoopProvider>> {
        Err(self)
    }

    #[inline(always)]
    fn as_fd_ext(&self) -> Option<&dyn std::os::fd::AsFd> {
        Some(self)
    }

    fn create_proxy(&self) -> CoreEventLoopProxy {
        self.active_event_loop.create_proxy()
    }

    fn owned_display_handle(&self) -> CoreOwnedDisplayHandle {
        self.active_event_loop.owned_display_handle()
    }

    fn rwh_06_handle(&self) -> &dyn rwh_06::HasDisplayHandle {
        self.active_event_loop.rwh_06_handle()
    }

    fn listen_device_events(&self, allowed: DeviceEvents) {
        self.active_event_loop.listen_device_events(allowed);
    }

    fn set_control_flow(&self, control_flow: ControlFlow) {
        self.active_event_loop.set_control_flow(control_flow);
    }

    fn create_custom_cursor(
        &self,
        custom_cursor: CustomCursorSource,
    ) -> Result<CoreCustomCursor, CustomCursorError> {
        self.active_event_loop.create_custom_cursor(custom_cursor)
    }
}

impl EventLoopExtPumpEvents for EventLoop {
    fn pump_app_events(
        &mut self,
        timeout: Option<Duration>,
        app: &mut dyn ApplicationHandler,
    ) -> PumpStatus {
        if !self.loop_running {
            self.loop_running = true;

            // Run the initial loop iteration.
            self.single_iteration(app, StartCause::Init);
        }

        // Consider the possibility that the `StartCause::Init` iteration could
        // request to Exit.
        if !self.exiting() {
            self.poll_events_with_timeout(timeout, app);
        }

        if let Some(code) = self.exit_code() {
            self.loop_running = false;

            PumpStatus::Exit(code)
        } else {
            // NOTE: spawn a wake-up thread, thus if we have code reading the wayland connection
            // in parallel to winit, we ensure that the loop itself is marked as having events.
            if timeout.is_some() && self.pump_event_notifier.is_none() {
                self.pump_event_notifier = Some(PumpEventNotifier::spawn(
                    self.active_event_loop.handle.connection.clone(),
                    self.active_event_loop.event_loop_awakener.clone(),
                ));
            }

            if let Some(pump_event_notifier) = self.pump_event_notifier.as_ref() {
                // Notify that we don't have to wait, since we're out of winit.
                *pump_event_notifier.control.0.lock().unwrap() = PumpEventNotifierAction::Monitor;
                pump_event_notifier.control.1.notify_one();
            }

            PumpStatus::Continue
        }
    }
}

impl EventLoopExtRunOnDemand for EventLoop {
    fn run_app_on_demand(
        &mut self,
        app: &mut dyn ApplicationHandler,
    ) -> Result<(), EventLoopError> {
        self.active_event_loop.clear_exit();
        let exit = loop {
            match self.pump_app_events(None, app) {
                PumpStatus::Exit(0) => {
                    break Ok(());
                },
                PumpStatus::Exit(code) => {
                    break Err(EventLoopError::ExitFailure(code));
                },
                _ => {
                    continue;
                },
            }
        };

        // Applications aren't allowed to carry windows between separate
        // `run_on_demand` calls but if they have only just dropped their
        // windows we need to make sure those last requests are sent to the
        // compositor.
        let _ = self.roundtrip().map_err(EventLoopError::Os);

        exit
    }
}

impl AsFd for EventLoop {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.event_loop.as_fd()
    }
}

impl AsRawFd for EventLoop {
    fn as_raw_fd(&self) -> RawFd {
        self.event_loop.as_raw_fd()
    }
}

#[derive(Debug)]
pub struct ActiveEventLoop {
    /// Event loop proxy
    event_loop_proxy: CoreEventLoopProxy,

    /// The event loop wakeup source.
    pub event_loop_awakener: Ping,

    /// The main queue used by the event loop.
    pub queue_handle: QueueHandle<WinitState>,

    /// The application's latest control_flow state
    pub(crate) control_flow: Cell<ControlFlow>,

    /// The application's exit state.
    pub(crate) exit: Cell<Option<i32>>,

    // TODO remove that RefCell once we can pass `&mut` in `Window::new`.
    /// Winit state.
    pub state: RefCell<WinitState>,

    /// Dispatcher of Wayland events.
    pub wayland_dispatcher: WaylandDispatcher,

    /// Handle for the underlying event loop.
    pub handle: Arc<OwnedDisplayHandle>,
}

impl RootActiveEventLoop for ActiveEventLoop {
    fn create_proxy(&self) -> CoreEventLoopProxy {
        self.event_loop_proxy.clone()
    }

    fn set_control_flow(&self, control_flow: ControlFlow) {
        self.control_flow.set(control_flow)
    }

    fn control_flow(&self) -> ControlFlow {
        self.control_flow.get()
    }

    fn exit(&self) {
        self.exit.set(Some(0))
    }

    fn exiting(&self) -> bool {
        self.exit.get().is_some()
    }

    #[inline]
    fn listen_device_events(&self, _allowed: DeviceEvents) {}

    fn create_custom_cursor(
        &self,
        cursor: CustomCursorSource,
    ) -> Result<CoreCustomCursor, CustomCursorError> {
        let cursor_image = match cursor {
            CustomCursorSource::Image(cursor_image) => cursor_image,
            _ => {
                return Err(CustomCursorError::UnsupportedSource);
            },
        };

        Ok(CoreCustomCursor(Arc::new(WaylandCustomCursor(cursor_image))))
    }

    #[inline]
    fn system_theme(&self) -> Option<Theme> {
        None
    }

    // For `WindowType::Dialog`, falls back to a normal window with the same parent if the
    // compositor doesn't support `xdg_wm_dialog_v1`. This is documented for users on
    // `WindowType::Dialog` and `WindowAttributes::with_modal` in winit-core.
    fn create_window(
        &self,
        window_attributes: winit_core::window::WindowAttributes,
    ) -> Result<Box<dyn winit_core::window::Window>, CreateWindowError> {
        match window_attributes.window_type() {
            WindowType::Window => {
                let window = crate::Window::new(self, window_attributes)?;
                Ok(Box::new(window))
            },
            WindowType::Popup => {
                let popup = crate::Popup::new(self, window_attributes)?;
                Ok(Box::new(popup))
            },
            WindowType::Dialog => crate::dialog::Dialog::create(self, window_attributes),
            _ => panic!("Unknown WindowType"),
        }
    }

    fn available_monitors(&self) -> Box<dyn Iterator<Item = CoreMonitorHandle>> {
        Box::new(
            self.state
                .borrow()
                .output_state
                .outputs()
                .map(MonitorHandle::new)
                .map(|inner| CoreMonitorHandle(Arc::new(inner))),
        )
    }

    fn primary_monitor(&self) -> Option<CoreMonitorHandle> {
        // There's no primary monitor on Wayland.
        None
    }

    fn owned_display_handle(&self) -> CoreOwnedDisplayHandle {
        CoreOwnedDisplayHandle::new(self.handle.clone())
    }

    fn rwh_06_handle(&self) -> &dyn rwh_06::HasDisplayHandle {
        self
    }

    fn fetch_data_transfer(
        &self,
        id: DataTransferId,
        type_: &dyn TransferType,
    ) -> Result<AsyncRequestSerial, FetchError> {
        self.state.borrow_mut().fetch_data_transfer(id, type_)
    }

    fn data_transfer(&self, id: DataTransferId) -> Result<Box<dyn DataTransfer>, UnknownTransfer> {
        self.state.borrow_mut().data_transfer(id)
    }

    fn set_valid_dnd_actions(
        &self,
        id: DataTransferId,
        actions: &[DndAction],
    ) -> Result<(), UnknownTransfer> {
        self.state.borrow_mut().set_valid_dnd_actions(id, actions)
    }

    fn start_drag(
        &self,
        source: WindowId,
        send_data: Box<dyn DataTransferSend>,
        action_mask: &[DndAction],
        icon: Option<DragIcon>,
    ) -> Result<DataTransferId, TransferError> {
        self.state.borrow_mut().start_drag(&self.queue_handle, source, send_data, action_mask, icon)
    }

    fn clipboard(&self) -> Result<Option<DataTransferId>, TransferError> {
        self.state.borrow().clipboard()
    }

    fn set_clipboard(&self, send_data: Box<dyn DataTransferSend>) -> Result<(), TransferError> {
        self.state.borrow_mut().set_clipboard(&self.queue_handle, send_data)
    }

    fn primary_selection_ext(&self) -> Option<&dyn PrimarySelectionExt> {
        self.state
            .borrow()
            .primary_selection_manager_state
            .is_some()
            .then_some(self as &dyn PrimarySelectionExt)
    }
}

impl PrimarySelectionExt for ActiveEventLoop {
    fn primary_selection(&self) -> Result<Option<DataTransferId>, TransferError> {
        self.state.borrow().primary_selection()
    }

    fn set_primary_selection(
        &self,
        send_data: Box<dyn DataTransferSend>,
    ) -> Result<(), TransferError> {
        self.state.borrow_mut().set_primary_selection(&self.queue_handle, send_data)
    }
}

impl ActiveEventLoop {
    fn clear_exit(&self) {
        self.exit.set(None)
    }

    fn set_exit_code(&self, code: i32) {
        self.exit.set(Some(code))
    }

    fn exit_code(&self) -> Option<i32> {
        self.exit.get()
    }
}

impl rwh_06::HasDisplayHandle for ActiveEventLoop {
    fn display_handle(&self) -> Result<rwh_06::DisplayHandle<'_>, rwh_06::HandleError> {
        self.handle.display_handle()
    }
}

#[derive(Debug)]
pub struct OwnedDisplayHandle {
    pub(crate) connection: Connection,
}

impl OwnedDisplayHandle {
    fn new(connection: Connection) -> Self {
        Self { connection }
    }
}

impl rwh_06::HasDisplayHandle for OwnedDisplayHandle {
    fn display_handle(&self) -> Result<rwh_06::DisplayHandle<'_>, rwh_06::HandleError> {
        use sctk::reexports::client::Proxy;

        let raw = rwh_06::WaylandDisplayHandle::new({
            let ptr = self.connection.display().id().as_ptr();
            std::ptr::NonNull::new(ptr as *mut _).expect("wl_display should never be null")
        });

        Ok(unsafe { rwh_06::DisplayHandle::borrow_raw(raw.into()) })
    }
}

#[derive(Debug)]
struct PumpEventNotifier {
    /// Whether we're in winit or not.
    control: Arc<(Mutex<PumpEventNotifierAction>, Condvar)>,
    /// Waker handle for the working thread.
    worker_waker: Option<OwnedFd>,
    /// Thread handle.
    handle: Option<JoinHandle<()>>,
}

impl Drop for PumpEventNotifier {
    fn drop(&mut self) {
        // Wake-up the thread.
        if let Some(worker_waker) = self.worker_waker.as_ref() {
            let _ = rustix::io::write(worker_waker.as_fd(), &[0u8]);
        }
        *self.control.0.lock().unwrap() = PumpEventNotifierAction::Shutdown;
        self.control.1.notify_one();

        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl PumpEventNotifier {
    fn spawn(connection: Connection, awakener: Ping) -> Self {
        // Start from the waiting state.
        let control = Arc::new((Mutex::new(PumpEventNotifierAction::Pause), Condvar::new()));
        let control_thread = Arc::clone(&control);

        let (read, write) = match pipe::pipe_with(PipeFlags::CLOEXEC | PipeFlags::NONBLOCK) {
            Ok((read, write)) => (read, write),
            Err(_) => return Self { control, handle: None, worker_waker: None },
        };

        let handle =
            std::thread::Builder::new().name(String::from("pump_events mon")).spawn(move || {
                let (lock, cvar) = &*control_thread;
                'outer: loop {
                    let mut wait = lock.lock().unwrap();
                    while *wait == PumpEventNotifierAction::Pause {
                        wait = cvar.wait(wait).unwrap();
                    }

                    // Exit the loop when we're asked to. Given that we poll
                    // only once we can take the `prepare_read`, but in some cases
                    // it could be not possible, we may block on `join`.
                    if *wait == PumpEventNotifierAction::Shutdown {
                        break 'outer;
                    }

                    // Wake-up the main loop and put this one back to sleep.
                    *wait = PumpEventNotifierAction::Pause;
                    drop(wait);

                    while let Some(read_guard) = connection.prepare_read() {
                        // Once the connection is lost `poll` returns right away and every read
                        // fails, so stop monitoring and let the main loop handle the error.
                        if connection.flush().is_err_and(is_fatal) {
                            break;
                        }
                        let poll_fd = PollFd::from_borrowed_fd(connection.as_fd(), PollFlags::IN);
                        let pipe_poll_fd = PollFd::from_borrowed_fd(read.as_fd(), PollFlags::IN);
                        // Read from the `fd` before going back to poll.
                        if Ok(1) == rustix::io::read(read.as_fd(), &mut [0u8; 1]) {
                            break 'outer;
                        }
                        let _ = rustix::event::poll(&mut [poll_fd, pipe_poll_fd], None);
                        // Non-blocking read the connection.
                        if read_guard.read_without_dispatch().is_err_and(is_fatal) {
                            break;
                        }
                    }

                    awakener.ping();
                }
            });

        if let Some(err) = handle.as_ref().err() {
            warn!("failed to spawn pump_events wake-up thread: {err}");
        }

        PumpEventNotifier { control, handle: handle.ok(), worker_waker: Some(write) }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum PumpEventNotifierAction {
    /// Monitor the wayland queue.
    Monitor,
    /// Pause monitoring.
    Pause,
    /// Shutdown the thread.
    Shutdown,
}

/// Whether the connection is lost after the `error`.
fn is_fatal(error: WaylandError) -> bool {
    !matches!(error, WaylandError::Io(err) if err.kind() == ErrorKind::WouldBlock)
}

/// Returns the minimum `Option<Duration>`, taking into account that `None`
/// equates to an infinite timeout, not a zero timeout (so can't just use
/// `Option::min`)
fn min_timeout(a: Option<Duration>, b: Option<Duration>) -> Option<Duration> {
    a.map_or(b, |a_timeout| b.map_or(Some(a_timeout), |b_timeout| Some(a_timeout.min(b_timeout))))
}

#[cfg(test)]
mod tests {
    use std::io::Write;
    use std::os::unix::net::UnixStream;

    use sctk::reexports::client::delegate_noop;
    use sctk::reexports::client::protocol::wl_callback::WlCallback;

    use super::*;

    struct State;
    delegate_noop!(State: ignore WlCallback);

    /// Connect to a fake compositor, `None` when libwayland is not available.
    fn connect() -> Option<(Connection, UnixStream)> {
        let (client, server) = UnixStream::pair().unwrap();
        let connection = Connection::from_socket(client).ok()?;
        Some((connection, server))
    }

    /// Start monitoring the `connection`. The `bool` is set once the main loop is woken up.
    fn monitor(connection: &Connection) -> (PumpEventNotifier, calloop::EventLoop<'static, bool>) {
        let event_loop = calloop::EventLoop::try_new().unwrap();
        let (ping, ping_source) = calloop::ping::make_ping().unwrap();
        event_loop.handle().insert_source(ping_source, |_, _, woken_up| *woken_up = true).unwrap();

        let notifier = PumpEventNotifier::spawn(connection.clone(), ping);
        *notifier.control.0.lock().unwrap() = PumpEventNotifierAction::Monitor;
        notifier.control.1.notify_one();

        (notifier, event_loop)
    }

    #[test]
    fn pump_event_notifier_wakes_up_on_lost_connection() {
        // The loss is noticed when reading, or already when flushing the pending requests.
        for pending_request in [false, true] {
            let Some((connection, server)) = connect() else { return };
            if pending_request {
                let queue = connection.new_event_queue::<State>();
                connection.display().sync(&queue.handle(), ());
            }
            drop(server);

            let (_notifier, mut event_loop) = monitor(&connection);
            let mut woken_up = false;
            event_loop.dispatch(Duration::from_secs(5), &mut woken_up).unwrap();
            assert!(woken_up, "pending request: {pending_request}");
        }
    }

    #[test]
    fn pump_event_notifier_keeps_monitoring_when_flush_would_block() {
        let Some((connection, mut server)) = connect() else { return };

        // The compositor doesn't read, so its socket eventually fills up.
        let queue = connection.new_event_queue::<State>();
        let error = loop {
            connection.display().sync(&queue.handle(), ());
            if let Err(error) = connection.flush() {
                break error;
            }
        };
        assert!(!is_fatal(error));

        let (_notifier, mut event_loop) = monitor(&connection);
        let mut woken_up = false;
        event_loop.dispatch(Duration::from_millis(200), &mut woken_up).unwrap();
        assert!(!woken_up);

        // Send `wl_callback.done` for the first `sync`, which is the object 2.
        for word in [2u32, 12 << 16, 0] {
            server.write_all(&word.to_ne_bytes()).unwrap();
        }
        event_loop.dispatch(Duration::from_secs(5), &mut woken_up).unwrap();
        assert!(woken_up);
    }
}
