#![deny(unused_results)]

use std::cell::{Cell, OnceCell};
use std::collections::HashSet;
use std::mem::MaybeUninit;
use std::os::raw::c_void;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use std::{fmt, ptr};

use dispatch2::MainThreadBound;
use dpi::PhysicalSize;
use objc2::MainThreadMarker;
use objc2::rc::Retained;
use objc2_core_foundation::{
    CFAbsoluteTimeGetCurrent, CFRetained, CFRunLoop, CFRunLoopTimer, CGRect, CGSize,
    kCFRunLoopCommonModes,
};
use objc2_ui_kit::{UIApplication, UICoordinateSpace, UIEvent, UIView, UIWindow};
use winit_common::core_foundation::EventLoopProxy;
use winit_common::event_handler::EventHandler;
use winit_core::application::ApplicationHandler;
use winit_core::event::{StartCause, SurfaceSizeWriter, WindowEvent};
use winit_core::event_loop::ControlFlow;
use winit_core::window::WindowId;

use crate::event_loop::ActiveEventLoop;
use crate::view::WinitView;
use crate::window::WinitUIWindow;

macro_rules! bug {
    ($($msg:tt)*) => {
        panic!("winit iOS bug, file an issue: {}", format!($($msg)*))
    };
}

/// Get the global event handler for the application.
///
/// This is stored separately from AppState, since AppState needs to be accessible while the handler
/// is executing.
fn get_handler(mtm: MainThreadMarker) -> &'static EventHandler {
    // SAFETY: Creating `StaticMainThreadBound` in a `const` context, where there is no concept
    // of the main thread.
    static GLOBAL: MainThreadBound<OnceCell<EventHandler>> =
        MainThreadBound::new(OnceCell::new(), unsafe { MainThreadMarker::new_unchecked() });

    GLOBAL.get(mtm).get_or_init(EventHandler::new)
}

#[derive(Debug)]
pub(crate) enum EventWrapper {
    Window { window_id: WindowId, event: WindowEvent },
    ScaleFactorChanged(ScaleFactorChanged),
}

#[derive(Debug)]
pub struct ScaleFactorChanged {
    pub(super) view: Retained<WinitView>,
    pub(super) suggested_size: PhysicalSize<u32>,
    pub(super) scale_factor: f64,
}

impl EventWrapper {
    fn is_redraw(&self) -> bool {
        matches!(self, Self::Window { event: WindowEvent::RedrawRequested, .. })
    }
}

#[derive(Debug)]
struct PendingEvent {
    event: EventWrapper,
    timestamp: Option<Instant>,
}

struct InputClock {
    uptime: f64,
    instant: Instant,
}

impl InputClock {
    fn new() -> Option<Self> {
        // UIKit event timestamps and Rust's Apple Instant both use awake system uptime.
        let mut uptime = MaybeUninit::<libc::timespec>::uninit();
        // SAFETY: The pointer refers to writable storage for a timespec.
        if unsafe { libc::clock_gettime(libc::CLOCK_UPTIME_RAW, uptime.as_mut_ptr()) } != 0 {
            return None;
        }
        let instant = Instant::now();
        // SAFETY: A successful clock_gettime initialized the timespec.
        let uptime = unsafe { uptime.assume_init() };
        let uptime = uptime.tv_sec as f64 + uptime.tv_nsec as f64 * 1e-9;
        Some(Self { uptime, instant })
    }

    fn timestamp(&self, uptime: Option<f64>) -> Option<Instant> {
        let offset = uptime? - self.uptime;
        let delta = Duration::try_from_secs_f64(offset.abs()).ok()?;
        if offset < 0.0 { self.instant.checked_sub(delta) } else { self.instant.checked_add(delta) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn input_timestamps_can_precede_or_follow_calibration() {
        let instant = Instant::now();
        let clock = InputClock { uptime: 10.0, instant };
        let delta = Duration::from_millis(125);

        assert_eq!(clock.timestamp(Some(9.875)), Some(instant - delta));
        assert_eq!(clock.timestamp(Some(10.0)), Some(instant));
        assert_eq!(clock.timestamp(Some(10.125)), Some(instant + delta));
    }

    #[test]
    fn missing_or_invalid_input_timestamps_are_unavailable() {
        let clock = InputClock { uptime: 10.0, instant: Instant::now() };

        assert_eq!(clock.timestamp(None), None);
        assert_eq!(clock.timestamp(Some(f64::NAN)), None);
        assert_eq!(clock.timestamp(Some(f64::INFINITY)), None);
        assert_eq!(clock.timestamp(Some(f64::MAX)), None);
    }
}

// this is the state machine for the app lifecycle
#[derive(Clone, Copy, Debug)]
#[must_use = "dropping `AppStateImpl` without inspecting it is probably a bug"]
enum AppStateImpl {
    Initial,
    ProcessingEvents { active_control_flow: ControlFlow },
    ProcessingRedraws { active_control_flow: ControlFlow },
    Waiting { start: Instant },
    PollFinished,
    Terminated,
}

pub(crate) struct AppState {
    state: Cell<AppStateImpl>,
    control_flow: Cell<ControlFlow>,
    waker: EventLoopWaker,
    event_loop_proxy: Arc<EventLoopProxy>,
    queued_events: Cell<Vec<PendingEvent>>,
    input_clock: Option<InputClock>,
    queued_gpu_redraws: Cell<HashSet<WindowId>>,
}

impl fmt::Debug for AppState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AppState")
            .field("control_flow", &self.control_flow)
            .field("waker", &self.waker)
            .field("event_loop_proxy", &self.event_loop_proxy)
            .field("queued_events", &"Cell<...>")
            .field("queued_gpu_redraws", &"Cell<...>")
            .finish_non_exhaustive()
    }
}

// SAFETY: Creating `MainThreadBound` in a `const` context,
// where there is no concept of the main thread.
static GLOBAL: MainThreadBound<OnceCell<AppState>> =
    MainThreadBound::new(OnceCell::new(), unsafe { MainThreadMarker::new_unchecked() });

impl AppState {
    pub(crate) fn setup_global(mtm: MainThreadMarker) -> bool {
        let event_loop_proxy = Arc::new(EventLoopProxy::new(mtm, move || {
            get_handler(mtm).handle(|app| app.proxy_wake_up(&ActiveEventLoop::new(mtm)));
        }));
        GLOBAL
            .get(mtm)
            .set(Self {
                state: Cell::new(AppStateImpl::Initial),
                control_flow: Cell::new(ControlFlow::default()),
                waker: EventLoopWaker::new(CFRunLoop::main().unwrap()),
                event_loop_proxy,
                queued_events: Cell::new(Vec::new()),
                input_clock: InputClock::new(),
                queued_gpu_redraws: Cell::new(HashSet::new()),
            })
            .is_ok()
    }

    pub(crate) fn get(mtm: MainThreadMarker) -> &'static Self {
        GLOBAL.get(mtm).get().expect("tried to get application state before it was registered")
    }

    fn has_launched(&self) -> bool {
        !matches!(self.state.get(), AppStateImpl::Initial)
    }

    fn has_terminated(&self) -> bool {
        matches!(self.state.get(), AppStateImpl::Terminated)
    }

    fn did_finish_launching_transition(&self) {
        match self.state.get() {
            AppStateImpl::Initial => {},
            s => bug!("unexpected state {:?}", s),
        }
        self.state
            .set(AppStateImpl::ProcessingEvents { active_control_flow: self.control_flow.get() });
    }

    fn wakeup_transition(&self) -> Option<StartCause> {
        // before `AppState::did_finish_launching` is called, pretend there is no running
        // event loop.
        if !self.has_launched() || self.has_terminated() {
            return None;
        }

        let start_cause = match (self.control_flow.get(), self.state.get()) {
            (ControlFlow::Poll, AppStateImpl::PollFinished) => StartCause::Poll,
            (ControlFlow::Wait, AppStateImpl::Waiting { start }) => {
                StartCause::WaitCancelled { start, requested_resume: None }
            },
            (ControlFlow::WaitUntil(requested_resume), AppStateImpl::Waiting { start }) => {
                if Instant::now() >= requested_resume {
                    StartCause::ResumeTimeReached { start, requested_resume }
                } else {
                    StartCause::WaitCancelled { start, requested_resume: Some(requested_resume) }
                }
            },
            s => bug!("`EventHandler` unexpectedly woke up {:?}", s),
        };

        self.state
            .set(AppStateImpl::ProcessingEvents { active_control_flow: self.control_flow.get() });
        Some(start_cause)
    }

    fn main_events_cleared_transition(&self) {
        let active_control_flow = match self.state.get() {
            AppStateImpl::ProcessingEvents { active_control_flow } => active_control_flow,
            s => bug!("unexpected state {:?}", s),
        };
        self.state.set(AppStateImpl::ProcessingRedraws { active_control_flow });
    }

    fn events_cleared_transition(&self) {
        if !self.has_launched() || self.has_terminated() {
            return;
        }
        let old = match self.state.get() {
            AppStateImpl::ProcessingRedraws { active_control_flow } => active_control_flow,
            s => bug!("unexpected state {:?}", s),
        };

        let new = self.control_flow.get();
        match (old, new) {
            (ControlFlow::Wait, ControlFlow::Wait) => {
                let start = Instant::now();
                self.state.set(AppStateImpl::Waiting { start });
                self.waker.stop()
            },
            (ControlFlow::WaitUntil(old_instant), ControlFlow::WaitUntil(new_instant))
                if old_instant == new_instant =>
            {
                let start = Instant::now();
                self.state.set(AppStateImpl::Waiting { start });
            },
            (_, ControlFlow::Wait) => {
                let start = Instant::now();
                self.state.set(AppStateImpl::Waiting { start });
                self.waker.stop()
            },
            (_, ControlFlow::WaitUntil(new_instant)) => {
                let start = Instant::now();
                self.state.set(AppStateImpl::Waiting { start });
                self.waker.start_at(new_instant)
            },
            // Unlike on macOS, handle Poll to Poll transition here to call the waker
            (_, ControlFlow::Poll) => {
                self.state.set(AppStateImpl::PollFinished);
                self.waker.start()
            },
        }
    }

    fn terminated_transition(&self) {
        match self.state.replace(AppStateImpl::Terminated) {
            AppStateImpl::ProcessingEvents { .. } => {},
            s => bug!("terminated while not processing events {:?}", s),
        }
    }

    pub fn event_loop_proxy(&self) -> &Arc<EventLoopProxy> {
        &self.event_loop_proxy
    }

    pub(crate) fn set_control_flow(&self, control_flow: ControlFlow) {
        self.control_flow.set(control_flow);
    }

    pub(crate) fn control_flow(&self) -> ControlFlow {
        self.control_flow.get()
    }
}

pub(crate) fn queue_gl_or_metal_redraw(mtm: MainThreadMarker, window_id: WindowId) {
    let this = AppState::get(mtm);
    match this.state.get() {
        AppStateImpl::Initial | AppStateImpl::ProcessingEvents { .. } => {
            let mut queued_gpu_redraws = this.queued_gpu_redraws.take();
            let _ = queued_gpu_redraws.insert(window_id);
            this.queued_gpu_redraws.set(queued_gpu_redraws);
        },
        s @ AppStateImpl::ProcessingRedraws { .. }
        | s @ AppStateImpl::Waiting { .. }
        | s @ AppStateImpl::PollFinished => bug!("unexpected state {:?}", s),
        AppStateImpl::Terminated => {
            panic!("Attempt to create a `Window` after the app has terminated")
        },
    }
}

pub(crate) fn launch<R>(
    mtm: MainThreadMarker,
    app: Box<dyn ApplicationHandler>,
    run: impl FnOnce() -> R,
) -> R {
    get_handler(mtm).set(app, run)
}

pub fn did_finish_launching(mtm: MainThreadMarker) {
    let this = AppState::get(mtm);

    this.waker.start();
    this.did_finish_launching_transition();

    get_handler(mtm).handle(|app| app.new_events(&ActiveEventLoop::new(mtm), StartCause::Init));
    get_handler(mtm).handle(|app| app.can_create_surfaces(&ActiveEventLoop::new(mtm)));
    handle_nonuser_events(mtm, []);
}

// AppState::did_finish_launching handles the special transition `Init`
pub fn handle_wakeup_transition(mtm: MainThreadMarker) {
    let this = AppState::get(mtm);
    let cause = match this.wakeup_transition() {
        None => return,
        Some(cause) => cause,
    };

    get_handler(mtm).handle(|app| app.new_events(&ActiveEventLoop::new(mtm), cause));
    handle_nonuser_events(mtm, []);
}

pub(crate) fn handle_nonuser_event(mtm: MainThreadMarker, event: EventWrapper) {
    handle_nonuser_events(mtm, std::iter::once(event))
}

pub(crate) fn handle_nonuser_events<I: IntoIterator<Item = EventWrapper>>(
    mtm: MainThreadMarker,
    events: I,
) {
    handle_events(mtm, events.into_iter().map(|event| PendingEvent { event, timestamp: None }));
}

pub(crate) fn handle_input_events(
    mtm: MainThreadMarker,
    source: Option<&UIEvent>,
    events: impl IntoIterator<Item = EventWrapper>,
) {
    let timestamp = AppState::get(mtm)
        .input_clock
        .as_ref()
        .and_then(|clock| clock.timestamp(source.map(UIEvent::timestamp)));
    handle_events(mtm, events.into_iter().map(|event| PendingEvent { event, timestamp }));
}

fn handle_events(mtm: MainThreadMarker, events: impl IntoIterator<Item = PendingEvent>) {
    let this = AppState::get(mtm);
    if this.has_terminated() {
        return;
    }

    if !get_handler(mtm).ready() {
        // Prevent re-entrancy; queue the events up for once we're done handling the event instead.
        let mut queued_events = this.queued_events.take();
        queued_events.extend(events);
        this.queued_events.set(queued_events);
        return;
    }

    let processing_redraws = matches!(this.state.get(), AppStateImpl::ProcessingRedraws { .. });

    for event in events {
        if !processing_redraws && event.event.is_redraw() {
            tracing::info!("processing `RedrawRequested` during the main event loop");
        } else if processing_redraws && !event.event.is_redraw() {
            tracing::warn!(
                "processing non `RedrawRequested` event after the main event loop: {:#?}",
                event
            );
        }
        handle_wrapped_event(mtm, event)
    }

    loop {
        let queued_events = this.queued_events.take();
        if queued_events.is_empty() {
            break;
        }

        for event in queued_events {
            if !processing_redraws && event.event.is_redraw() {
                tracing::info!("processing `RedrawRequested` during the main event loop");
            } else if processing_redraws && !event.event.is_redraw() {
                tracing::warn!(
                    "processing non-`RedrawRequested` event after the main event loop: {:#?}",
                    event
                );
            }
            handle_wrapped_event(mtm, event);
        }
    }
}

fn handle_user_events(mtm: MainThreadMarker) {
    let this = AppState::get(mtm);
    if matches!(this.state.get(), AppStateImpl::ProcessingRedraws { .. }) {
        bug!("user events attempted to be sent out while `ProcessingRedraws`");
    }

    loop {
        let queued_events = this.queued_events.take();
        if queued_events.is_empty() {
            break;
        }

        for event in queued_events {
            handle_wrapped_event(mtm, event);
        }
    }
}

pub(crate) fn send_occluded_event_for_all_windows(application: &UIApplication, occluded: bool) {
    let mtm = MainThreadMarker::from(application);

    let events = winit_views(application).into_iter().map(|view| EventWrapper::Window {
        window_id: view.id(),
        event: WindowEvent::Occluded(occluded),
    });
    handle_nonuser_events(mtm, events);
}

/// All views backing a winit window: the root view of every `WinitUIWindow`, and the views of
/// the dialogs presented on top of it (the chain of presented view controllers).
fn winit_views(application: &UIApplication) -> Vec<Retained<WinitView>> {
    let mut views = Vec::new();
    #[allow(deprecated)]
    for window in application.windows().iter() {
        if window.downcast_ref::<WinitUIWindow>().is_none() {
            continue;
        }
        let mut view_controller = window.rootViewController();
        while let Some(vc) = view_controller {
            if let Some(view) = vc.viewIfLoaded().and_then(|view| view.downcast::<WinitView>().ok())
            {
                views.push(view);
            }
            view_controller = vc.presentedViewController();
        }
    }
    views
}

pub fn handle_main_events_cleared(mtm: MainThreadMarker) {
    let this = AppState::get(mtm);
    if !this.has_launched() || this.has_terminated() {
        return;
    }
    match this.state.get() {
        AppStateImpl::ProcessingEvents { .. } => {},
        _ => bug!("`ProcessingRedraws` happened unexpectedly"),
    };

    handle_user_events(mtm);

    this.main_events_cleared_transition();
    let queued_gpu_redraws = this.queued_gpu_redraws.take();
    let redraw_events = queued_gpu_redraws
        .into_iter()
        .map(|window_id| EventWrapper::Window { window_id, event: WindowEvent::RedrawRequested });

    handle_nonuser_events(mtm, redraw_events);
    get_handler(mtm).handle(|app| app.about_to_wait(&ActiveEventLoop::new(mtm)));
    handle_nonuser_events(mtm, []);
}

pub fn handle_events_cleared(mtm: MainThreadMarker) {
    AppState::get(mtm).events_cleared_transition();
}

pub(crate) fn handle_resumed(mtm: MainThreadMarker) {
    get_handler(mtm).handle(|app| app.resumed(&ActiveEventLoop::new(mtm)));
    handle_nonuser_events(mtm, []);
}

pub(crate) fn handle_suspended(mtm: MainThreadMarker) {
    get_handler(mtm).handle(|app| app.suspended(&ActiveEventLoop::new(mtm)));
    handle_nonuser_events(mtm, []);
}

pub(crate) fn handle_memory_warning(mtm: MainThreadMarker) {
    get_handler(mtm).handle(|app| app.memory_warning(&ActiveEventLoop::new(mtm)));
    handle_nonuser_events(mtm, []);
}

pub(crate) fn terminated(application: &UIApplication) {
    let mtm = MainThreadMarker::from(application);

    let events = winit_views(application)
        .into_iter()
        .map(|view| EventWrapper::Window { window_id: view.id(), event: WindowEvent::Destroyed });
    handle_nonuser_events(mtm, events);

    let this = AppState::get(mtm);
    this.terminated_transition();
    // Prevent EventLoopProxy from firing again.
    this.event_loop_proxy.invalidate();

    get_handler(mtm).terminate();
}

fn handle_wrapped_event(mtm: MainThreadMarker, PendingEvent { event, timestamp }: PendingEvent) {
    match event {
        EventWrapper::Window { window_id, event } => {
            let event_loop = ActiveEventLoop { mtm, event_timestamp: timestamp };
            get_handler(mtm).handle(|app| app.window_event(&event_loop, window_id, event));
        },
        EventWrapper::ScaleFactorChanged(event) => handle_hidpi_proxy(mtm, event),
    }
}

fn handle_hidpi_proxy(mtm: MainThreadMarker, event: ScaleFactorChanged) {
    let ScaleFactorChanged { suggested_size, scale_factor, view } = event;
    let new_surface_size = Arc::new(Mutex::new(suggested_size));
    get_handler(mtm).handle(|app| {
        app.window_event(&ActiveEventLoop::new(mtm), view.id(), WindowEvent::ScaleFactorChanged {
            scale_factor,
            surface_size_writer: SurfaceSizeWriter::new(Arc::downgrade(&new_surface_size)),
        });
    });
    let physical_size = *new_surface_size.lock().unwrap();
    drop(new_surface_size);
    let logical_size = physical_size.to_logical(scale_factor);
    let size = CGSize::new(logical_size.width, logical_size.height);
    let origin = match view.window() {
        // The root view of a `WinitUIWindow` covers the window.
        Some(window)
            if window.downcast_ref::<WinitUIWindow>().is_some() && is_root_view(&window, &view) =>
        {
            let bounds = window.bounds();
            let screen_space = window.screen().coordinateSpace();
            window.convertRect_toCoordinateSpace(bounds, &screen_space).origin
        },
        // A dialog's view is placed by its presentation controller.
        _ => view.frame().origin,
    };
    view.setFrame(CGRect::new(origin, size));
}

fn is_root_view(window: &UIWindow, view: &WinitView) -> bool {
    window
        .rootViewController()
        .and_then(|vc| vc.viewIfLoaded())
        .is_some_and(|root| ptr::eq(&*root, view.as_ref() as &UIView))
}

#[derive(Debug)]
struct EventLoopWaker {
    timer: CFRetained<CFRunLoopTimer>,
}

impl Drop for EventLoopWaker {
    fn drop(&mut self) {
        self.timer.invalidate();
    }
}

impl EventLoopWaker {
    fn new(rl: CFRetained<CFRunLoop>) -> EventLoopWaker {
        extern "C-unwind" fn wakeup_main_loop(_timer: *mut CFRunLoopTimer, _info: *mut c_void) {}
        unsafe {
            // Create a timer with a 0.1µs interval (1ns does not work) to mimic polling.
            // It is initially setup with a first fire time really far into the
            // future, but that gets changed to fire immediately in did_finish_launching
            let timer = CFRunLoopTimer::new(
                None,
                f64::MAX,
                0.000_000_1,
                0,
                0,
                Some(wakeup_main_loop),
                ptr::null_mut(),
            )
            .unwrap();
            rl.add_timer(Some(&timer), kCFRunLoopCommonModes);

            EventLoopWaker { timer }
        }
    }

    fn stop(&self) {
        self.timer.set_next_fire_date(f64::MAX);
    }

    fn start(&self) {
        self.timer.set_next_fire_date(f64::MIN);
    }

    fn start_at(&self, instant: Instant) {
        let now = Instant::now();
        if now >= instant {
            self.start();
        } else {
            let current = CFAbsoluteTimeGetCurrent();
            let duration = instant - now;
            let fsecs =
                duration.subsec_nanos() as f64 / 1_000_000_000.0 + duration.as_secs() as f64;
            self.timer.set_next_fire_date(current + fsecs);
        }
    }
}
