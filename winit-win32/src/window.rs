use std::borrow::Cow;
use std::cell::Cell;
use std::ffi::c_void;
use std::mem::{self, MaybeUninit};
use std::rc::Rc;
use std::sync::mpsc::channel;
use std::sync::{Arc, Mutex, MutexGuard};
use std::{io, panic, ptr};

use dpi::{
    LogicalPosition, LogicalSize, PhysicalInsets, PhysicalPosition, PhysicalSize, Position, Size,
};
use tracing::warn;
use windows_sys::Win32::Foundation::{
    HWND, LPARAM, POINT, POINTS, RECT, RPC_E_CHANGED_MODE, S_FALSE, S_OK, WPARAM,
};
use windows_sys::Win32::Graphics::Dwm::{
    DWM_BB_BLURREGION, DWM_BB_ENABLE, DWM_BLURBEHIND, DWM_SYSTEMBACKDROP_TYPE,
    DWM_WINDOW_CORNER_PREFERENCE, DWMWA_BORDER_COLOR, DWMWA_CAPTION_COLOR,
    DWMWA_SYSTEMBACKDROP_TYPE, DWMWA_TEXT_COLOR, DWMWA_WINDOW_CORNER_PREFERENCE,
    DwmEnableBlurBehindWindow, DwmSetWindowAttribute,
};
use windows_sys::Win32::Graphics::Gdi::{
    CDS_FULLSCREEN, ChangeDisplaySettingsExW, ClientToScreen, CreateRectRgn, CreateSolidBrush,
    DISP_CHANGE_BADFLAGS, DISP_CHANGE_BADMODE, DISP_CHANGE_BADPARAM, DISP_CHANGE_FAILED,
    DISP_CHANGE_SUCCESSFUL, DeleteObject, InvalidateRgn, RDW_INTERNALPAINT, RedrawWindow,
    ScreenToClient,
};
use windows_sys::Win32::System::Com::{
    CLSCTX_ALL, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
};
use windows_sys::Win32::System::Ole::RegisterDragDrop;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    EnableWindow, GetActiveWindow, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT,
    KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, MAPVK_VK_TO_VSC, MapVirtualKeyW, ReleaseCapture,
    SendInput, ToUnicode, VIRTUAL_KEY, VK_LMENU, VK_MENU, VK_SPACE,
};
use windows_sys::Win32::UI::Input::Touch::{RegisterTouchWindow, TWF_WANTPALM};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AdjustWindowRectEx, CS_HREDRAW, CS_VREDRAW, CW_USEDEFAULT, CreateWindowExW, EnableMenuItem,
    FLASHW_ALL, FLASHW_STOP, FLASHW_TIMERNOFG, FLASHW_TRAY, FLASHWINFO, FlashWindowEx, GA_ROOT,
    GW_OWNER, GWLP_HINSTANCE, GetAncestor, GetClientRect, GetCursorPos, GetForegroundWindow,
    GetParent, GetPropW, GetSystemMenu, GetSystemMetrics, GetWindow, GetWindowPlacement,
    GetWindowTextLengthW, GetWindowTextW, HTBOTTOM, HTBOTTOMLEFT, HTBOTTOMRIGHT, HTCAPTION, HTLEFT,
    HTRIGHT, HTTOP, HTTOPLEFT, HTTOPRIGHT, IsWindowVisible, LoadCursorW, MENU_ITEM_STATE,
    MF_BYCOMMAND, MFS_DISABLED, MFS_ENABLED, NID_READY, PM_NOREMOVE, PeekMessageW, PostMessageW,
    RegisterClassExW, RemovePropW, SC_CLOSE, SC_MAXIMIZE, SC_MINIMIZE, SC_MOVE, SC_RESTORE,
    SC_SIZE, SM_DIGITIZER, SWP_ASYNCWINDOWPOS, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER,
    SendMessageW, SetCursor, SetCursorPos, SetForegroundWindow, SetMenuDefaultItem, SetPropW,
    SetWindowDisplayAffinity, SetWindowPlacement, SetWindowPos, SetWindowTextW, TPM_LEFTALIGN,
    TPM_RETURNCMD, TrackPopupMenu, WDA_EXCLUDEFROMCAPTURE, WDA_NONE, WM_NCLBUTTONDOWN, WM_SETICON,
    WM_SYSCOMMAND, WNDCLASSEXW, WS_CAPTION, WS_SIZEBOX,
};
use windows_sys::core::{HRESULT, PCWSTR};
use windows_sys::w;
use winit_common::positioner::place_window;
use winit_core::cursor::Cursor;
use winit_core::error::{CreateWindowError, InvalidInput, RequestError};
use winit_core::icon::{Icon, RgbaIcon};
use winit_core::monitor::{Fullscreen, MonitorHandle as CoreMonitorHandle, MonitorHandleProvider};
use winit_core::window::{
    CursorGrabMode, ImeCapabilities, ImeRequest, ImeRequestError, ResizeDirection, Theme,
    UserAttentionType, Window as CoreWindow, WindowAttributes, WindowButtons, WindowId,
    WindowLevel, WindowPositioner, WindowType,
};

use crate::dark_mode::try_theme;
use crate::data_transfer::FileDropHandler;
use crate::definitions::{
    CLSID_TaskbarList, IID_ITaskbarList, IID_ITaskbarList2, ITaskbarList, ITaskbarList2,
};
use crate::dpi::{dpi_to_scale_factor, enable_non_client_dpi_scaling, hwnd_dpi};
use crate::event_loop::{self, ActiveEventLoop, DESTROY_MSG_ID, Event, EventLoopRunner};
use crate::icon::{IconType, WinCursor};
use crate::ime::ImeContext;
use crate::keyboard::KeyEventBuilder;
use crate::monitor::MonitorHandle;
use crate::window_state::{CursorFlags, SavedWindow, WindowFlags, WindowState};
use crate::{
    BackdropType, Color, CornerPreference, SelectedCursor, WinIcon, WindowAttributesWindows,
    monitor, util,
};

#[derive(Clone, Copy, Debug)]
#[repr(transparent)]
/// We need to pass the window handle to the event loop thread, which means it needs to be
/// Send+Sync.
struct SyncWindowHandle(HWND);

unsafe impl Send for SyncWindowHandle {}
unsafe impl Sync for SyncWindowHandle {}

impl SyncWindowHandle {
    fn hwnd(&self) -> HWND {
        self.0
    }
}

/// The Win32 implementation of the main `Window` object.
#[derive(Debug)]
pub struct Window {
    /// Main handle for the window.
    window: SyncWindowHandle,

    /// The current window state.
    window_state: Arc<Mutex<WindowState>>,

    // The events loop proxy.
    thread_executor: event_loop::EventLoopThreadExecutor,
}

impl Window {
    pub(crate) fn new(
        event_loop: &ActiveEventLoop,
        w_attr: WindowAttributes,
    ) -> Result<Window, CreateWindowError> {
        // We dispatch an `init` function because of code style.
        // First person to remove the need for cloning here gets a cookie!
        //
        // done. you owe me -- ossi
        let window = unsafe { init(w_attr, &event_loop.0) }?;
        window.reposition();
        Ok(window)
    }

    fn window_state_lock(&self) -> MutexGuard<'_, WindowState> {
        self.window_state.lock().unwrap()
    }

    // If the window is anchored the position is relative to the parent window and not
    // relative to the screen. Therefore we have to translate it from the parent
    // coordinate system to the display coordinate system
    fn translate_outer_position(&self, position: Position) -> PhysicalPosition<i32> {
        translate_outer_position(self.hwnd(), &self.window_state, position, self.scale_factor())
    }

    // Inverse of `translate_outer_position`: if the window is anchored the position is
    // reported relative to the parent window instead of the screen. Therefore we
    // translate it from the display coordinate system back to the parent
    // coordinate system. Non-anchored windows are left in screen coordinates.
    fn translate_outer_position_to_parent(
        &self,
        position: PhysicalPosition<i32>,
    ) -> PhysicalPosition<i32> {
        let mut point = POINT { x: position.x, y: position.y };

        let window_flags = self.window_state_lock().window_flags;
        if window_flags.contains(WindowFlags::ANCHORED)
            && !window_flags.contains(WindowFlags::CHILD)
        {
            let parent = parent(self.hwnd());
            if !parent.is_null() {
                unsafe {
                    ScreenToClient(parent, &mut point);
                }
            }
        }

        PhysicalPosition::new(point.x, point.y)
    }

    /// Recomputes this window's position (and, if constrained, its size) from its positioner
    /// state, using [`winit_common::positioner::place_window`], and applies the result. No-op if
    /// this window isn't anchored. If it has no parent (which the Win32 backend never allows for
    /// a popup, see `init`), the positioner is resolved relative to the screen's work area
    /// instead of the parent's content area.
    fn reposition(&self) {
        let (anchored, positioner) = {
            let window_state = self.window_state_lock();
            (window_state.anchored, window_state.positioner)
        };
        let Some((origin, size, current_size)) =
            compute_anchored_placement(self.hwnd(), anchored, &positioner, self.scale_factor())
        else {
            return;
        };

        self.set_outer_position(Position::Logical(origin));
        if size != current_size {
            let _ = self.request_surface_size(Size::Logical(size));
        }
    }

    /// Returns the `hwnd` of this window.
    pub fn hwnd(&self) -> HWND {
        self.window.hwnd()
    }

    pub(crate) unsafe fn rwh_06_no_thread_check(
        &self,
    ) -> Result<rwh_06::RawWindowHandle, rwh_06::HandleError> {
        let mut window_handle = rwh_06::Win32WindowHandle::new(unsafe {
            // SAFETY: Handle will never be zero.
            std::num::NonZeroIsize::new_unchecked(self.window.hwnd() as isize)
        });
        let hinstance = unsafe { util::get_window_long(self.hwnd(), GWLP_HINSTANCE) };
        window_handle.hinstance = std::num::NonZeroIsize::new(hinstance);
        Ok(rwh_06::RawWindowHandle::Win32(window_handle))
    }

    pub fn raw_window_handle_rwh_06(&self) -> Result<rwh_06::RawWindowHandle, rwh_06::HandleError> {
        // TODO: Write a test once integration framework is ready to ensure that it holds.
        // If we aren't in the GUI thread, we can't return the window.
        if !self.thread_executor.in_event_loop_thread() {
            tracing::error!("tried to access window handle outside of the main thread");
            return Err(rwh_06::HandleError::Unavailable);
        }

        // SAFETY: We are on the correct thread.
        unsafe { self.rwh_06_no_thread_check() }
    }

    pub fn raw_display_handle_rwh_06(
        &self,
    ) -> Result<rwh_06::RawDisplayHandle, rwh_06::HandleError> {
        Ok(rwh_06::RawDisplayHandle::Windows(rwh_06::WindowsDisplayHandle::new()))
    }

    pub fn set_enable(&self, enabled: bool) {
        unsafe { EnableWindow(self.hwnd(), enabled.into()) };
    }

    pub fn set_skip_taskbar(&self, skip: bool) {
        self.window_state_lock().skip_taskbar = skip;
        unsafe { set_skip_taskbar(self.hwnd(), skip) };
    }

    pub fn set_undecorated_shadow(&self, shadow: bool) {
        let window = self.window;
        let window_state = Arc::clone(&self.window_state);

        self.thread_executor.execute_in_thread(move || {
            WindowState::set_window_flags(window_state.lock().unwrap(), window.hwnd(), |f| {
                f.set(WindowFlags::MARKER_UNDECORATED_SHADOW, shadow)
            });
        });
    }

    pub fn set_system_backdrop(&self, backdrop_type: BackdropType) {
        unsafe {
            DwmSetWindowAttribute(
                self.hwnd(),
                DWMWA_SYSTEMBACKDROP_TYPE as u32,
                &(backdrop_type as i32) as *const _ as _,
                mem::size_of::<DWM_SYSTEMBACKDROP_TYPE>() as _,
            );
        }
    }

    pub fn set_taskbar_icon(&self, taskbar_icon: Option<Icon>) {
        if let Some(taskbar_icon) = taskbar_icon {
            self.set_icon(taskbar_icon, IconType::Big);
        } else {
            self.unset_icon(IconType::Big);
        }
    }

    unsafe fn handle_os_dragging(&self, wparam: WPARAM) {
        let window = self.window;
        let window_state = self.window_state.clone();

        self.thread_executor.execute_in_thread(move || {
            {
                let mut guard = window_state.lock().unwrap();
                if !guard.dragging {
                    guard.dragging = true;
                } else {
                    return;
                }
            }

            let points = {
                let mut pos = unsafe { mem::zeroed() };
                unsafe { GetCursorPos(&mut pos) };
                pos
            };
            let points = POINTS { x: points.x as i16, y: points.y as i16 };

            // ReleaseCapture needs to execute on the main thread
            unsafe { ReleaseCapture() };

            unsafe {
                PostMessageW(window.hwnd(), WM_NCLBUTTONDOWN, wparam, &points as *const _ as LPARAM)
            };
        });
    }

    unsafe fn handle_showing_window_menu(&self, position: Position) {
        unsafe {
            let point = {
                let mut point = POINT { x: 0, y: 0 };
                let scale_factor = self.scale_factor();
                let (x, y) = position.to_physical::<i32>(scale_factor).into();
                point.x = x;
                point.y = y;
                if ClientToScreen(self.hwnd(), &mut point) == false.into() {
                    warn!(
                        "Can't convert client-area coordinates to screen coordinates when showing \
                         window menu."
                    );
                    return;
                }
                point
            };

            // get the current system menu
            let h_menu = GetSystemMenu(self.hwnd(), 0);
            if h_menu.is_null() {
                warn!("The corresponding window doesn't have a system menu");
                // This situation should not be treated as an error so just return without showing
                // menu.
                return;
            }

            fn enable(b: bool) -> MENU_ITEM_STATE {
                if b { MFS_ENABLED } else { MFS_DISABLED }
            }

            // Change the menu items according to the current window status.

            let restore_btn = enable(self.is_maximized() && self.is_resizable());
            let size_btn = enable(!self.is_maximized() && self.is_resizable());
            let maximize_btn = enable(!self.is_maximized() && self.is_resizable());

            EnableMenuItem(h_menu, SC_RESTORE, MF_BYCOMMAND | restore_btn);
            EnableMenuItem(h_menu, SC_MOVE, MF_BYCOMMAND | enable(!self.is_maximized()));
            EnableMenuItem(h_menu, SC_SIZE, MF_BYCOMMAND | size_btn);
            EnableMenuItem(h_menu, SC_MINIMIZE, MF_BYCOMMAND | MFS_ENABLED);
            EnableMenuItem(h_menu, SC_MAXIMIZE, MF_BYCOMMAND | maximize_btn);
            EnableMenuItem(h_menu, SC_CLOSE, MF_BYCOMMAND | MFS_ENABLED);

            // Set the default menu item.
            SetMenuDefaultItem(h_menu, SC_CLOSE, 0);

            // Popup the system menu at the position.
            let result = TrackPopupMenu(
                h_menu,
                TPM_RETURNCMD | TPM_LEFTALIGN, /* for now im using LTR, but we have to use user
                                                * layout direction */
                point.x,
                point.y,
                0,
                self.hwnd(),
                std::ptr::null_mut(),
            );

            if result == 0 {
                // User canceled the menu, no need to continue.
                return;
            }

            // Send the command that the user select to the corresponding window.
            if PostMessageW(self.hwnd(), WM_SYSCOMMAND, result as _, 0) == 0 {
                warn!("Can't post the system menu message to the window.");
            }
        }
    }

    #[inline]
    pub fn set_border_color(&self, color: Color) {
        unsafe {
            DwmSetWindowAttribute(
                self.hwnd(),
                DWMWA_BORDER_COLOR as u32,
                &color as *const _ as _,
                mem::size_of::<Color>() as _,
            );
        }
    }

    #[inline]
    pub fn set_title_background_color(&self, color: Color) {
        unsafe {
            DwmSetWindowAttribute(
                self.hwnd(),
                DWMWA_CAPTION_COLOR as u32,
                &color as *const _ as _,
                mem::size_of::<Color>() as _,
            );
        }
    }

    #[inline]
    pub fn set_title_text_color(&self, color: Color) {
        unsafe {
            DwmSetWindowAttribute(
                self.hwnd(),
                DWMWA_TEXT_COLOR as u32,
                &color as *const _ as _,
                mem::size_of::<Color>() as _,
            );
        }
    }

    #[inline]
    pub fn set_corner_preference(&self, preference: CornerPreference) {
        unsafe {
            DwmSetWindowAttribute(
                self.hwnd(),
                DWMWA_WINDOW_CORNER_PREFERENCE as u32,
                &(preference as DWM_WINDOW_CORNER_PREFERENCE) as *const _ as _,
                mem::size_of::<DWM_WINDOW_CORNER_PREFERENCE>() as _,
            );
        }
    }

    #[inline]
    pub fn set_use_system_scroll_speed(&self, should_use: bool) {
        self.window_state_lock().use_system_wheel_speed = should_use;
    }

    fn set_icon(&self, mut new_icon: Icon, icon_type: IconType) {
        if let Some(icon) = new_icon.cast_ref::<RgbaIcon>() {
            let icon = match WinIcon::from_rgba(icon) {
                Ok(icon) => icon,
                Err(err) => {
                    warn!("{}", err);
                    return;
                },
            };
            new_icon = Icon(Arc::new(icon));
        }

        if let Some(icon) = new_icon.cast_ref::<WinIcon>() {
            unsafe {
                SendMessageW(
                    self.hwnd(),
                    WM_SETICON,
                    icon_type as usize,
                    icon.as_raw_handle() as isize,
                );
            }

            match icon_type {
                IconType::Small => self.window_state_lock().window_icon = Some(new_icon),
                IconType::Big => self.window_state_lock().taskbar_icon = Some(new_icon),
            }
        }
    }

    fn unset_icon(&self, icon_type: IconType) {
        unsafe {
            SendMessageW(self.hwnd(), WM_SETICON, icon_type as usize, 0);
        }
        match icon_type {
            IconType::Small => self.window_state_lock().window_icon = None,
            IconType::Big => self.window_state_lock().taskbar_icon = None,
        }
    }
}

/// Window property on an owner window counting the modal dialogs currently disabling it.
const MODAL_COUNT_PROP: PCWSTR = w!("Winit::ModalDialogCount");

/// Disables `owner` on behalf of a new modal dialog.
unsafe fn acquire_modal_owner(owner: HWND) {
    unsafe {
        let count = GetPropW(owner, MODAL_COUNT_PROP) as usize;
        SetPropW(owner, MODAL_COUNT_PROP, (count + 1) as _);
        EnableWindow(owner, 0);
    }
}

/// Releases `owner` from a modal dialog, re-enabling it once no other modal dialog disables it
/// anymore, and reactivating it if `activate` is set.
unsafe fn release_modal_owner(owner: HWND, activate: bool) {
    unsafe {
        let count = (GetPropW(owner, MODAL_COUNT_PROP) as usize).saturating_sub(1);
        if count > 0 {
            SetPropW(owner, MODAL_COUNT_PROP, count as _);
            return;
        }
        RemovePropW(owner, MODAL_COUNT_PROP);
        EnableWindow(owner, 1);
        if activate {
            SetForegroundWindow(owner);
        }
    }
}

/// For a modal dialog, disables or releases its owner, unless it already is in that state. Must
/// be called on the event loop thread.
fn set_modal_owner_disabled(window_state: &Mutex<WindowState>, disabled: bool) {
    let owner = {
        let mut state = window_state.lock().unwrap();
        match state.modal_owner {
            Some(owner) if state.modal_owner_disabled != disabled => {
                state.modal_owner_disabled = disabled;
                owner as HWND
            },
            _ => return,
        }
    };
    // Don't hold the lock here: the owner's (re)activation sends messages to this window.
    match disabled {
        true => unsafe { acquire_modal_owner(owner) },
        false => unsafe { release_modal_owner(owner, true) },
    }
}

/// Called when a modal dialog is destroyed. A dialog can be destroyed without `Window::drop`,
/// e.g. by Win32 along with its owner, so this releases the owner if the dialog still holds it and
/// forgets it, so that a later drop doesn't touch a destroyed (or reused) owner HWND. The owner
/// isn't reactivated, since it may be the one being destroyed. Must be called on the event loop
/// thread.
pub(crate) fn forget_modal_owner(window_state: &Mutex<WindowState>) {
    let (owner, disabled) = {
        let mut state = window_state.lock().unwrap();
        let Some(owner) = state.modal_owner.take() else { return };
        (owner as HWND, std::mem::take(&mut state.modal_owner_disabled))
    };
    if disabled {
        unsafe { release_modal_owner(owner, false) };
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        // Restore fullscreen video mode on exit.
        if matches!(self.fullscreen(), Some(Fullscreen::Exclusive(_, _))) {
            self.set_fullscreen(None);
        }

        // Release the owner of a modal dialog before destroying this window, matching the order
        // Win32 modal dialogs are expected to close in. This runs on the event loop thread, so it
        // is ordered after any pending `set_visible`.
        let window_state = Arc::clone(&self.window_state);
        self.thread_executor
            .execute_in_thread(move || set_modal_owner_disabled(&window_state, false));

        unsafe {
            // The window must be destroyed from the same thread that created it, so we send a
            // custom message to be handled by our callback to do the actual work.
            PostMessageW(self.hwnd(), DESTROY_MSG_ID.get(), 0, 0);
        }
    }
}

impl rwh_06::HasDisplayHandle for Window {
    fn display_handle(&self) -> Result<rwh_06::DisplayHandle<'_>, rwh_06::HandleError> {
        let raw = self.raw_display_handle_rwh_06()?;
        unsafe { Ok(rwh_06::DisplayHandle::borrow_raw(raw)) }
    }
}

impl rwh_06::HasWindowHandle for Window {
    fn window_handle(&self) -> Result<rwh_06::WindowHandle<'_>, rwh_06::HandleError> {
        let raw = self.raw_window_handle_rwh_06()?;
        unsafe { Ok(rwh_06::WindowHandle::borrow_raw(raw)) }
    }
}

impl CoreWindow for Window {
    fn window_type(&self) -> WindowType {
        self.window_state_lock().window_type
    }

    fn positioner(&self) -> WindowPositioner {
        self.window_state_lock().positioner
    }

    fn set_positioner(&self, positioner: WindowPositioner) {
        self.window_state_lock().positioner = positioner;
        self.reposition();
    }

    fn set_title(&self, text: &str) {
        let wide_text = util::encode_wide(text);
        unsafe {
            SetWindowTextW(self.hwnd(), wide_text.as_ptr());
        }
    }

    fn set_transparent(&self, transparent: bool) {
        let window = self.window;
        let window_state = Arc::clone(&self.window_state);
        self.thread_executor.execute_in_thread(move || {
            let _ = &window;
            WindowState::set_window_flags(window_state.lock().unwrap(), window.hwnd(), |f| {
                f.set(WindowFlags::TRANSPARENT, transparent)
            });
        });
    }

    fn set_blur(&self, _blur: bool) {}

    fn set_visible(&self, visible: bool) {
        let window = self.window;
        let window_state = Arc::clone(&self.window_state);
        self.thread_executor.execute_in_thread(move || {
            let _ = &window;
            set_modal_owner_disabled(&window_state, visible);
            WindowState::set_window_flags(window_state.lock().unwrap(), window.hwnd(), |f| {
                f.set(WindowFlags::VISIBLE, visible)
            });
        });
    }

    fn is_visible(&self) -> Option<bool> {
        Some(unsafe { IsWindowVisible(self.window.hwnd()) == 1 })
    }

    fn request_redraw(&self) {
        // NOTE: mark that we requested a redraw to handle requests during `WM_PAINT` handling.
        self.window_state.lock().unwrap().redraw_requested = true;
        unsafe {
            RedrawWindow(self.hwnd(), ptr::null(), ptr::null_mut(), RDW_INTERNALPAINT);
        }
    }

    fn pre_present_notify(&self) {}

    fn outer_position(&self) -> Result<PhysicalPosition<i32>, RequestError> {
        util::WindowArea::Outer
            .get_rect(self.hwnd())
            .map(|rect| {
                Ok(self
                    .translate_outer_position_to_parent(PhysicalPosition::new(rect.left, rect.top)))
            })
            .expect(
                "Unexpected GetWindowRect failure; please report this error to \
                 rust-windowing/winit",
            )
    }

    fn surface_position(&self) -> PhysicalPosition<i32> {
        let mut rect: RECT = unsafe { mem::zeroed() };
        if unsafe { GetClientRect(self.hwnd(), &mut rect) } == false.into() {
            panic!(
                "Unexpected GetClientRect failure: please report this error to \
                 rust-windowing/winit"
            )
        }
        PhysicalPosition::new(rect.left, rect.top)
    }

    fn set_outer_position(&self, position: Position) {
        let position = self.translate_outer_position(position);

        let window_state = Arc::clone(&self.window_state);
        let window = self.window;
        self.thread_executor.execute_in_thread(move || {
            let _ = &window;
            WindowState::set_window_flags(window_state.lock().unwrap(), window.hwnd(), |f| {
                f.set(WindowFlags::MAXIMIZED, false)
            });
        });

        unsafe {
            SetWindowPos(
                self.hwnd(),
                ptr::null_mut(),
                position.x,
                position.y,
                0,
                0,
                SWP_ASYNCWINDOWPOS | SWP_NOZORDER | SWP_NOSIZE | SWP_NOACTIVATE,
            );
            InvalidateRgn(self.hwnd(), ptr::null_mut(), false.into());
        }
    }

    fn surface_size(&self) -> PhysicalSize<u32> {
        self.window_state_lock().surface_size
    }

    fn outer_size(&self) -> PhysicalSize<u32> {
        outer_size_of(self.hwnd())
    }

    fn request_surface_size(&self, size: Size) -> Option<PhysicalSize<u32>> {
        let scale_factor = self.scale_factor();
        let physical_size = size.to_physical::<u32>(scale_factor);

        let window_flags = self.window_state_lock().window_flags;
        window_flags.set_size(self.hwnd(), physical_size);

        if physical_size != self.surface_size() {
            let window_state = Arc::clone(&self.window_state);
            let window = self.window;
            self.thread_executor.execute_in_thread(move || {
                let _ = &window;
                WindowState::set_window_flags(window_state.lock().unwrap(), window.hwnd(), |f| {
                    f.set(WindowFlags::MAXIMIZED, false)
                });
            });
        }

        None
    }

    fn safe_area(&self) -> PhysicalInsets<u32> {
        PhysicalInsets::new(0, 0, 0, 0)
    }

    fn set_min_surface_size(&self, size: Option<Size>) {
        self.window_state_lock().min_size = size;
        // Make windows re-check the window size bounds.
        let size = self.surface_size();
        let _ = self.request_surface_size(size.into());
    }

    fn set_max_surface_size(&self, size: Option<Size>) {
        self.window_state_lock().max_size = size;
        // Make windows re-check the window size bounds.
        let size = self.surface_size();
        let _ = self.request_surface_size(size.into());
    }

    fn surface_resize_increments(&self) -> Option<PhysicalSize<u32>> {
        let w = self.window_state_lock();
        let scale_factor = w.scale_factor;
        w.surface_resize_increments.map(|size| size.to_physical(scale_factor))
    }

    fn set_surface_resize_increments(&self, increments: Option<Size>) {
        self.window_state_lock().surface_resize_increments = increments;
    }

    fn set_resizable(&self, resizable: bool) {
        let window = self.window;
        let window_state = Arc::clone(&self.window_state);

        self.thread_executor.execute_in_thread(move || {
            let _ = &window;
            WindowState::set_window_flags(window_state.lock().unwrap(), window.hwnd(), |f| {
                f.set(WindowFlags::RESIZABLE, resizable)
            });
        });
    }

    fn is_resizable(&self) -> bool {
        let window_state = self.window_state_lock();
        window_state.window_flags.contains(WindowFlags::RESIZABLE)
    }

    fn set_enabled_buttons(&self, buttons: WindowButtons) {
        let window = self.window;
        let window_state = Arc::clone(&self.window_state);

        self.thread_executor.execute_in_thread(move || {
            let _ = &window;
            let window_state = window_state.lock().unwrap();
            // A minimized modal dialog has no taskbar button to restore it from, while its owner
            // stays disabled, so the application would look frozen. Like a sheet on macOS, it
            // can't be minimized.
            let minimizable =
                buttons.contains(WindowButtons::MINIMIZE) && window_state.modal_owner.is_none();
            WindowState::set_window_flags(window_state, window.hwnd(), |f| {
                f.set(WindowFlags::MINIMIZABLE, minimizable);
                f.set(WindowFlags::MAXIMIZABLE, buttons.contains(WindowButtons::MAXIMIZE));
                f.set(WindowFlags::CLOSABLE, buttons.contains(WindowButtons::CLOSE))
            });
        });
    }

    fn enabled_buttons(&self) -> WindowButtons {
        let mut buttons = WindowButtons::empty();
        let window_state = self.window_state_lock();
        if window_state.window_flags.contains(WindowFlags::MINIMIZABLE) {
            buttons |= WindowButtons::MINIMIZE;
        }
        if window_state.window_flags.contains(WindowFlags::MAXIMIZABLE) {
            buttons |= WindowButtons::MAXIMIZE;
        }
        if window_state.window_flags.contains(WindowFlags::CLOSABLE) {
            buttons |= WindowButtons::CLOSE;
        }
        buttons
    }

    fn set_cursor(&self, cursor: Cursor) {
        match cursor {
            Cursor::Icon(icon) => {
                self.window_state_lock().mouse.selected_cursor = SelectedCursor::Named(icon);
                self.thread_executor.execute_in_thread(move || unsafe {
                    let cursor = LoadCursorW(ptr::null_mut(), util::to_windows_cursor(icon));
                    SetCursor(cursor);
                });
            },
            Cursor::Custom(cursor) => {
                let cursor = match cursor.cast_ref::<WinCursor>() {
                    Some(cursor) => cursor,
                    None => return,
                };
                self.window_state_lock().mouse.selected_cursor =
                    SelectedCursor::Custom(cursor.0.clone());
                let handle = cursor.0.clone();
                self.thread_executor.execute_in_thread(move || unsafe {
                    SetCursor(handle.as_raw_handle());
                });
            },
        }
    }

    fn set_cursor_grab(&self, mode: CursorGrabMode) -> Result<(), RequestError> {
        let window = self.window;
        let window_state = Arc::clone(&self.window_state);
        let (tx, rx) = channel();

        self.thread_executor.execute_in_thread(move || {
            let _ = &window;
            let result = window_state
                .lock()
                .unwrap()
                .mouse
                .set_cursor_flags(window.hwnd(), |f| {
                    f.set(CursorFlags::GRABBED, mode != CursorGrabMode::None);
                    f.set(CursorFlags::LOCKED, mode == CursorGrabMode::Locked);
                })
                .map_err(|err| os_error!(err).into());
            let _ = tx.send(result);
        });

        rx.recv().unwrap()
    }

    fn set_cursor_visible(&self, visible: bool) {
        let window = self.window;
        let window_state = Arc::clone(&self.window_state);
        let (tx, rx) = channel();

        self.thread_executor.execute_in_thread(move || {
            let _ = &window;
            let result = window_state
                .lock()
                .unwrap()
                .mouse
                .set_cursor_flags(window.hwnd(), |f| f.set(CursorFlags::HIDDEN, !visible))
                .map_err(|e| e.to_string());
            let _ = tx.send(result);
        });
        rx.recv().unwrap().ok();
    }

    fn scale_factor(&self) -> f64 {
        self.window_state_lock().scale_factor
    }

    fn set_cursor_position(&self, position: Position) -> Result<(), RequestError> {
        let scale_factor = self.scale_factor();
        let (x, y) = position.to_physical::<i32>(scale_factor).into();

        let mut point = POINT { x, y };
        unsafe {
            if ClientToScreen(self.hwnd(), &mut point) == false.into() {
                return Err(os_error!(io::Error::last_os_error()).into());
            }
            if SetCursorPos(point.x, point.y) == false.into() {
                return Err(os_error!(io::Error::last_os_error()).into());
            }
        }
        Ok(())
    }

    fn drag_window(&self) -> Result<(), RequestError> {
        unsafe {
            self.handle_os_dragging(HTCAPTION as WPARAM);
        }

        Ok(())
    }

    fn drag_resize_window(&self, direction: ResizeDirection) -> Result<(), RequestError> {
        unsafe {
            self.handle_os_dragging(match direction {
                ResizeDirection::East => HTRIGHT,
                ResizeDirection::North => HTTOP,
                ResizeDirection::NorthEast => HTTOPRIGHT,
                ResizeDirection::NorthWest => HTTOPLEFT,
                ResizeDirection::South => HTBOTTOM,
                ResizeDirection::SouthEast => HTBOTTOMRIGHT,
                ResizeDirection::SouthWest => HTBOTTOMLEFT,
                ResizeDirection::West => HTLEFT,
            } as WPARAM);
        }

        Ok(())
    }

    fn show_window_menu(&self, position: Position) {
        unsafe {
            self.handle_showing_window_menu(position);
        }
    }

    fn set_cursor_hittest(&self, hittest: bool) -> Result<(), RequestError> {
        let window = self.window;
        let window_state = Arc::clone(&self.window_state);
        self.thread_executor.execute_in_thread(move || {
            WindowState::set_window_flags(window_state.lock().unwrap(), window.hwnd(), |f| {
                f.set(WindowFlags::IGNORE_CURSOR_EVENT, !hittest)
            });
        });

        Ok(())
    }

    fn id(&self) -> WindowId {
        WindowId::from_raw(self.hwnd() as usize)
    }

    fn set_minimized(&self, minimized: bool) {
        // A modal dialog can't be minimized: it has no taskbar button to restore it from while its
        // owner stays disabled (see `WindowAttributes::with_modal`).
        if minimized && self.window_state_lock().modal_owner.is_some() {
            return;
        }

        let window = self.window;
        let window_state = Arc::clone(&self.window_state);

        let is_minimized = util::is_minimized(self.hwnd());

        self.thread_executor.execute_in_thread(move || {
            let _ = &window;
            WindowState::set_window_flags_in_place(&mut window_state.lock().unwrap(), |f| {
                f.set(WindowFlags::MINIMIZED, is_minimized)
            });
            WindowState::set_window_flags(window_state.lock().unwrap(), window.hwnd(), |f| {
                f.set(WindowFlags::MINIMIZED, minimized)
            });
        });
    }

    fn is_minimized(&self) -> Option<bool> {
        Some(util::is_minimized(self.hwnd()))
    }

    fn set_maximized(&self, maximized: bool) {
        let window = self.window;
        let window_state = Arc::clone(&self.window_state);

        self.thread_executor.execute_in_thread(move || {
            let _ = &window;
            WindowState::set_window_flags(window_state.lock().unwrap(), window.hwnd(), |f| {
                f.set(WindowFlags::MAXIMIZED, maximized)
            });
        });
    }

    fn is_maximized(&self) -> bool {
        let window_state = self.window_state_lock();
        window_state.window_flags.contains(WindowFlags::MAXIMIZED)
    }

    fn fullscreen(&self) -> Option<Fullscreen> {
        let window_state = self.window_state_lock();
        window_state.fullscreen.clone()
    }

    fn set_fullscreen(&self, fullscreen: Option<Fullscreen>) {
        let window = self.window;
        let window_state = Arc::clone(&self.window_state);

        let mut window_state_lock = window_state.lock().unwrap();
        let old_fullscreen = window_state_lock.fullscreen.clone();

        match (&old_fullscreen, &fullscreen) {
            // Return if we already are in the same fullscreen mode
            _ if old_fullscreen == fullscreen => return,
            // Return if saved Borderless(monitor) is the same as current monitor when requested
            // fullscreen is Borderless(None)
            (Some(Fullscreen::Borderless(Some(monitor))), Some(Fullscreen::Borderless(None)))
                if monitor.native_id() == monitor::current_monitor(window.hwnd()).native_id() =>
            {
                return;
            },
            _ => {},
        }

        window_state_lock.fullscreen.clone_from(&fullscreen);
        drop(window_state_lock);

        self.thread_executor.execute_in_thread(move || {
            let _ = &window;
            // Change video mode if we're transitioning to or from exclusive
            // fullscreen
            match (&old_fullscreen, &fullscreen) {
                (_, Some(Fullscreen::Exclusive(monitor, video_mode))) => {
                    let monitor = monitor.cast_ref::<MonitorHandle>().unwrap();
                    let video_mode =
                        match monitor.video_mode_handles().find(|mode| &mode.mode == video_mode) {
                            Some(monitor) => monitor,
                            None => return,
                        };
                    let monitor_info = monitor::get_monitor_info(monitor.native_id() as _).unwrap();

                    let res = unsafe {
                        ChangeDisplaySettingsExW(
                            monitor_info.szDevice.as_ptr(),
                            &*video_mode.native_video_mode,
                            ptr::null_mut(),
                            CDS_FULLSCREEN,
                            ptr::null(),
                        )
                    };

                    debug_assert!(res != DISP_CHANGE_BADFLAGS);
                    debug_assert!(res != DISP_CHANGE_BADMODE);
                    debug_assert!(res != DISP_CHANGE_BADPARAM);
                    debug_assert!(res != DISP_CHANGE_FAILED);
                    assert_eq!(res, DISP_CHANGE_SUCCESSFUL);
                },
                (Some(Fullscreen::Exclusive(..)), _) => {
                    let res = unsafe {
                        ChangeDisplaySettingsExW(
                            ptr::null(),
                            ptr::null(),
                            ptr::null_mut(),
                            CDS_FULLSCREEN,
                            ptr::null(),
                        )
                    };

                    debug_assert!(res != DISP_CHANGE_BADFLAGS);
                    debug_assert!(res != DISP_CHANGE_BADMODE);
                    debug_assert!(res != DISP_CHANGE_BADPARAM);
                    debug_assert!(res != DISP_CHANGE_FAILED);
                    assert_eq!(res, DISP_CHANGE_SUCCESSFUL);
                },
                _ => (),
            }

            unsafe {
                // There are some scenarios where calling `ChangeDisplaySettingsExW` takes long
                // enough to execute that the DWM thinks our program has frozen and takes over
                // our program's window. When that happens, the `SetWindowPos` call below gets
                // eaten and the window doesn't get set to the proper fullscreen position.
                //
                // Calling `PeekMessageW` here notifies Windows that our process is still running
                // fine, taking control back from the DWM and ensuring that the `SetWindowPos` call
                // below goes through.
                let mut msg = mem::zeroed();
                PeekMessageW(&mut msg, ptr::null_mut(), 0, 0, PM_NOREMOVE);
            }

            // Update window style
            WindowState::set_window_flags(window_state.lock().unwrap(), window.hwnd(), |f| {
                f.set(
                    WindowFlags::MARKER_EXCLUSIVE_FULLSCREEN,
                    matches!(fullscreen, Some(Fullscreen::Exclusive(_, _))),
                );
                f.set(
                    WindowFlags::MARKER_BORDERLESS_FULLSCREEN,
                    matches!(fullscreen, Some(Fullscreen::Borderless(_))),
                );
            });

            // Mark as fullscreen window wrt to z-order
            //
            // this needs to be called before the below fullscreen SetWindowPos as this itself
            // will generate WM_SIZE messages of the old window size that can race with what we set
            // below
            unsafe {
                taskbar_mark_fullscreen(window.hwnd(), fullscreen.is_some());
            }

            // Update window bounds
            match &fullscreen {
                Some(fullscreen) => {
                    // Save window bounds before entering fullscreen
                    let placement = unsafe {
                        let mut placement = mem::zeroed();
                        GetWindowPlacement(window.hwnd(), &mut placement);
                        placement
                    };

                    window_state.lock().unwrap().saved_window = Some(SavedWindow { placement });

                    let monitor = match &fullscreen {
                        Fullscreen::Exclusive(monitor, _)
                        | Fullscreen::Borderless(Some(monitor)) => {
                            Some(Cow::Borrowed(monitor.cast_ref::<MonitorHandle>().unwrap()))
                        },
                        _ => None,
                    };

                    let monitor = monitor
                        .unwrap_or_else(|| Cow::Owned(monitor::current_monitor(window.hwnd())));

                    let position: (i32, i32) = monitor.position().unwrap_or_default().into();
                    let size: (u32, u32) = monitor.size().into();

                    unsafe {
                        SetWindowPos(
                            window.hwnd(),
                            ptr::null_mut(),
                            position.0,
                            position.1,
                            size.0 as i32,
                            size.1 as i32,
                            SWP_ASYNCWINDOWPOS | SWP_NOZORDER,
                        );
                        InvalidateRgn(window.hwnd(), ptr::null_mut(), false.into());
                    }
                },
                None => {
                    let mut window_state_lock = window_state.lock().unwrap();
                    if let Some(SavedWindow { placement }) = window_state_lock.saved_window.take() {
                        drop(window_state_lock);
                        unsafe {
                            SetWindowPlacement(window.hwnd(), &placement);
                            InvalidateRgn(window.hwnd(), ptr::null_mut(), false.into());
                        }
                    }
                },
            }
        });
    }

    fn set_decorations(&self, decorations: bool) {
        let window = self.window;
        let window_state = Arc::clone(&self.window_state);

        self.thread_executor.execute_in_thread(move || {
            let _ = &window;
            WindowState::set_window_flags(window_state.lock().unwrap(), window.hwnd(), |f| {
                f.set(WindowFlags::MARKER_DECORATIONS, decorations)
            });
        });
    }

    fn is_decorated(&self) -> bool {
        let window_state = self.window_state_lock();
        window_state.window_flags.contains(WindowFlags::MARKER_DECORATIONS)
    }

    fn set_window_level(&self, level: WindowLevel) {
        let window = self.window;
        let window_state = Arc::clone(&self.window_state);

        self.thread_executor.execute_in_thread(move || {
            let _ = &window;
            WindowState::set_window_flags(window_state.lock().unwrap(), window.hwnd(), |f| {
                f.set(WindowFlags::ALWAYS_ON_TOP, level == WindowLevel::AlwaysOnTop);
                f.set(WindowFlags::ALWAYS_ON_BOTTOM, level == WindowLevel::AlwaysOnBottom);
            });
        });
    }

    fn current_monitor(&self) -> Option<CoreMonitorHandle> {
        Some(CoreMonitorHandle(Arc::new(monitor::current_monitor(self.hwnd()))))
    }

    fn available_monitors(&self) -> Box<dyn Iterator<Item = CoreMonitorHandle>> {
        Box::new(
            monitor::available_monitors()
                .into_iter()
                .map(|monitor| CoreMonitorHandle(Arc::new(monitor))),
        )
    }

    fn primary_monitor(&self) -> Option<CoreMonitorHandle> {
        Some(CoreMonitorHandle(Arc::new(monitor::primary_monitor())))
    }

    fn set_window_icon(&self, window_icon: Option<Icon>) {
        if let Some(window_icon) = window_icon {
            self.set_icon(window_icon, IconType::Small);
        } else {
            self.unset_icon(IconType::Small);
        }
    }

    fn ime_capabilities(&self) -> Option<ImeCapabilities> {
        self.window_state.lock().unwrap().ime_capabilities
    }

    fn request_ime_update(&self, request: ImeRequest) -> Result<(), ImeRequestError> {
        // NOTE: this is racy way of doing this, but unless we remove the `Send` from the `Window`
        // we can not do much about that.
        let cap = self.window_state.lock().unwrap().ime_capabilities;
        match &request {
            ImeRequest::Enable(..) if cap.is_some() => return Err(ImeRequestError::AlreadyEnabled),
            ImeRequest::Update(_) if cap.is_none() => return Err(ImeRequestError::NotEnabled),
            ImeRequest::Enable(..) | ImeRequest::Update(_) | ImeRequest::Disable => (),
            _ => return Err(ImeRequestError::NotSupported),
        }

        let window = self.window;
        let state = self.window_state.clone();
        self.thread_executor.execute_in_thread(move || unsafe {
            let hwnd = window.hwnd();
            let mut state = state.lock().unwrap();
            let (capabilities, request_data) = match &request {
                ImeRequest::Enable(enable) => {
                    let capabilities = *enable.capabilities();
                    state.ime_capabilities = Some(capabilities);
                    ImeContext::set_ime_allowed(hwnd, true);
                    (capabilities, enable.request_data())
                },
                ImeRequest::Update(request_data) => {
                    if let Some(capabilities) = state.ime_capabilities {
                        (capabilities, request_data)
                    } else {
                        warn!("ime update without IME enabled.");
                        return;
                    }
                },
                ImeRequest::Disable => {
                    state.ime_capabilities = None;
                    ImeContext::set_ime_allowed(window.hwnd(), false);
                    return;
                },
                _ => return,
            };

            if let Some((spot, size)) = request_data.cursor_area {
                if capabilities.cursor_area() {
                    let scale_factor = state.scale_factor;
                    ImeContext::current(window.hwnd()).set_ime_cursor_area(
                        spot,
                        size,
                        scale_factor,
                    );
                } else {
                    warn!("discarding IME cursor area update without capability enabled.");
                }
            }
        });

        Ok(())
    }

    fn request_user_attention(&self, request_type: Option<UserAttentionType>) {
        let window = self.window;
        let active_window_handle = unsafe { GetActiveWindow() };
        if window.hwnd() == active_window_handle {
            return;
        }

        self.thread_executor.execute_in_thread(move || unsafe {
            let (flags, count) = request_type
                .map(|ty| match ty {
                    UserAttentionType::Critical => (FLASHW_ALL | FLASHW_TIMERNOFG, u32::MAX),
                    UserAttentionType::Informational => (FLASHW_TRAY | FLASHW_TIMERNOFG, 0),
                })
                .unwrap_or((FLASHW_STOP, 0));

            let flash_info = FLASHWINFO {
                cbSize: mem::size_of::<FLASHWINFO>() as u32,
                hwnd: window.hwnd(),
                dwFlags: flags,
                uCount: count,
                dwTimeout: 0,
            };
            FlashWindowEx(&flash_info);
        });
    }

    fn set_theme(&self, theme: Option<Theme>) {
        self.window_state_lock().current_theme = try_theme(self.window.hwnd(), theme, true);
    }

    fn theme(&self) -> Option<Theme> {
        Some(self.window_state_lock().current_theme)
    }

    fn has_focus(&self) -> bool {
        let window_state = self.window_state.lock().unwrap();
        window_state.has_active_focus()
    }

    fn title(&self) -> String {
        let len = unsafe { GetWindowTextLengthW(self.window.hwnd()) } + 1;
        let mut buf = vec![0; len as usize];
        unsafe { GetWindowTextW(self.window.hwnd(), buf.as_mut_ptr(), len) };
        util::decode_wide(&buf).to_string_lossy().to_string()
    }

    #[inline]
    fn focus_window(&self) {
        let window_flags = self.window_state_lock().window_flags();

        let is_visible = window_flags.contains(WindowFlags::VISIBLE);
        let is_minimized = util::is_minimized(self.hwnd());
        let is_foreground = self.window.hwnd() == unsafe { GetForegroundWindow() };

        if is_visible && !is_minimized && !is_foreground {
            unsafe { force_window_active(self.window.hwnd()) };
        }
    }

    #[inline]
    fn set_content_protected(&self, protected: bool) {
        unsafe {
            SetWindowDisplayAffinity(
                self.hwnd(),
                if protected { WDA_EXCLUDEFROMCAPTURE } else { WDA_NONE },
            )
        };
    }

    #[inline]
    fn reset_dead_keys(&self) {
        // `ToUnicode` consumes the dead-key by default, so we are constructing a fake (but valid)
        // key input which we can call `ToUnicode` with.
        unsafe {
            let vk = VK_SPACE as VIRTUAL_KEY;
            let scancode = MapVirtualKeyW(vk as u32, MAPVK_VK_TO_VSC);
            let kbd_state = [0; 256];
            let mut char_buff = [MaybeUninit::uninit(); 8];
            ToUnicode(
                vk as u32,
                scancode,
                kbd_state.as_ptr(),
                char_buff[0].as_mut_ptr(),
                char_buff.len() as i32,
                0,
            );
        }
    }

    fn rwh_06_window_handle(&self) -> &dyn rwh_06::HasWindowHandle {
        self
    }

    fn rwh_06_display_handle(&self) -> &dyn rwh_06::HasDisplayHandle {
        self
    }
}

fn outer_size_of(hwnd: HWND) -> PhysicalSize<u32> {
    util::WindowArea::Outer
        .get_rect(hwnd)
        .map(|rect| {
            PhysicalSize::new((rect.right - rect.left) as u32, (rect.bottom - rect.top) as u32)
        })
        .unwrap()
}

/// Returns the screen position that centers a window with the given outer `size` over the content
/// area of `parent` (like on macOS), clamped to the monitor's work area.
fn centered_over_parent(parent: HWND, size: PhysicalSize<u32>) -> Option<(i32, i32)> {
    let parent_rect = util::WindowArea::Inner.get_rect(parent).ok()?;

    let mut x = parent_rect.left + ((parent_rect.right - parent_rect.left) - size.width as i32) / 2;
    let mut y = parent_rect.top + ((parent_rect.bottom - parent_rect.top) - size.height as i32) / 2;

    if let Some((work_pos, work_size)) = monitor::current_monitor(parent).work_area() {
        x = x.min(work_pos.x + work_size.width as i32 - size.width as i32).max(work_pos.x);
        y = y.min(work_pos.y + work_size.height as i32 - size.height as i32).max(work_pos.y);
    }

    Some((x, y))
}

fn surface_size_of(hwnd: HWND) -> PhysicalSize<u32> {
    util::WindowArea::Inner
        .get_rect(hwnd)
        .map(|rect| {
            PhysicalSize::new((rect.right - rect.left) as u32, (rect.bottom - rect.top) as u32)
        })
        .unwrap()
}

/// Returns the parent or owner of this window
/// Child Window (WS_CHILD) -> Parent
/// Popup (WS_POPUP) -> Owner
/// Dialog (Own Toplevel window) -> Owner
fn parent(hwnd: HWND) -> HWND {
    let parent = unsafe { GetParent(hwnd) };
    if !parent.is_null() { parent } else { unsafe { GetWindow(hwnd, GW_OWNER) } }
}

// If the window is anchored the position is relative to the parent window and not relative to
// the screen. Therefore we have to translate it from the parent coordinate system to the display
// coordinate system. Free function so it can be used both from `Window` and from an owned
// popup's `hwnd`/`WindowState` alone (see `reposition_owned_popup`).
fn translate_outer_position(
    hwnd: HWND,
    window_state: &Mutex<WindowState>,
    position: Position,
    scale_factor: f64,
) -> PhysicalPosition<i32> {
    let position = position.to_physical::<i32>(scale_factor);
    let mut point = POINT { x: position.x, y: position.y };

    let window_flags = window_state.lock().unwrap().window_flags;
    if window_flags.contains(WindowFlags::ANCHORED) && !window_flags.contains(WindowFlags::CHILD) {
        let parent = parent(hwnd);
        if !parent.is_null() {
            unsafe {
                ClientToScreen(parent, &mut point);
            }
        }
    }

    PhysicalPosition::new(point.x, point.y)
}

/// Computes an anchored window's new outer position and surface size from its positioner state,
/// using [`winit_common::positioner::place_window`]. Returns `None` if the window isn't anchored,
/// or its monitor's work area can't be determined.
///
/// On success, returns `(origin, size, current_size)`:
/// - `origin`: the window's new outer position, in logical coordinates relative to the parent's
///   content area, or to the screen if this window has no parent
/// - `size`: the window's new surface size, as constrained by [`place_window`] and converted back
///   from the outer size it operates on (see below)
/// - `current_size`: the window's surface size *before* this placement, i.e. `hwnd`'s current
///   surface size
fn compute_anchored_placement(
    hwnd: HWND,
    anchored: bool,
    positioner: &WindowPositioner,
    scale_factor: f64,
) -> Option<(LogicalPosition<f64>, LogicalSize<f64>, LogicalSize<f64>)> {
    if !anchored {
        return None;
    }

    let monitor = monitor::current_monitor(hwnd);
    // Clip to the monitor's work area rather than its full bounds, so anchored popups don't get
    // placed underneath the taskbar.
    let (work_area_position, work_area_size) = monitor.work_area()?;

    // The anchor rect's position is relative to the parent's content area (see
    // `Popup::set_anchor_rect`), and `set_outer_position` re-adds the parent's screen origin for
    // anchored windows (see `translate_outer_position`). To stay in the same coordinate space,
    // the clip region also needs to be expressed relative to the parent's content area. Without a
    // parent, both the anchor rect and `set_outer_position` operate directly in screen
    // coordinates instead, so the origin is left at zero and the clip region stays in screen
    // space.
    let parent = parent(hwnd);
    let mut parent_origin = POINT { x: 0, y: 0 };
    if !parent.is_null() {
        unsafe { ClientToScreen(parent, &mut parent_origin) };
    }

    let clip_position = PhysicalPosition::new(
        work_area_position.x - parent_origin.x,
        work_area_position.y - parent_origin.y,
    )
    .to_logical::<f64>(scale_factor);
    let clip_size = work_area_size.to_logical::<f64>(scale_factor);

    let current_outer_size = outer_size_of(hwnd).to_logical::<f64>(scale_factor);
    let current_size = surface_size_of(hwnd).to_logical::<f64>(scale_factor);

    let (origin, outer_size) =
        place_window(positioner, scale_factor, current_outer_size, (clip_position, clip_size));

    // The window's non-client insets (title bar, borders, ...), assumed constant regardless of
    // the window's size, to translate `outer_size` back into a surface size.
    let insets_width = current_outer_size.width - current_size.width;
    let insets_height = current_outer_size.height - current_size.height;
    let size = LogicalSize::new(
        (outer_size.width - insets_width).max(0.0),
        (outer_size.height - insets_height).max(0.0),
    );

    Some((origin, size, current_size))
}

/// Repositions (and, if constrained, resizes) the popup with the given `hwnd`, using its
/// positioner state stored in `window_state`
///
/// This is used to reposition a window when its parent moves, since Win32 does not do so
/// automatically for owned windows, this is only ever called from the event loop
/// thread (from a sibling window's message procedure while handling the parent's
/// `WM_WINDOWPOSCHANGED`), so it's safe to update the OS window and `WindowState` directly
/// instead of going through `EventLoopThreadExecutor`
pub(crate) fn reposition_owned_popup(hwnd: HWND, window_state: &Mutex<WindowState>) {
    let (anchored, positioner, scale_factor) = {
        let state = window_state.lock().unwrap();
        (state.anchored, state.positioner, state.scale_factor)
    };

    let Some((origin, size, current_size)) =
        compute_anchored_placement(hwnd, anchored, &positioner, scale_factor)
    else {
        return;
    };

    let position =
        translate_outer_position(hwnd, window_state, Position::Logical(origin), scale_factor);
    WindowState::set_window_flags(window_state.lock().unwrap(), hwnd, |f| {
        f.set(WindowFlags::MAXIMIZED, false)
    });
    unsafe {
        SetWindowPos(
            hwnd,
            ptr::null_mut(),
            position.x,
            position.y,
            0,
            0,
            SWP_ASYNCWINDOWPOS | SWP_NOZORDER | SWP_NOSIZE | SWP_NOACTIVATE,
        );
        InvalidateRgn(hwnd, ptr::null_mut(), false.into());
    }

    if size != current_size {
        let physical_size = Size::Logical(size).to_physical::<u32>(scale_factor);
        let window_flags = window_state.lock().unwrap().window_flags;
        window_flags.set_size(hwnd, physical_size);
    }
}

pub(super) struct InitData<'a> {
    // inputs
    pub runner: &'a Rc<EventLoopRunner>,
    pub attributes: WindowAttributes,
    pub win_attributes: Box<WindowAttributesWindows>,
    pub window_flags: WindowFlags,
    /// For a modal dialog: the owner window it disables while visible.
    pub modal_owner: Option<HWND>,
    // outputs
    pub window: Option<Window>,
}

impl InitData<'_> {
    unsafe fn create_window(&self, window: HWND) -> Window {
        // Register for touch events if applicable
        {
            let digitizer = unsafe { GetSystemMetrics(SM_DIGITIZER) as u32 };
            if digitizer & NID_READY != 0 {
                unsafe { RegisterTouchWindow(window, TWF_WANTPALM) };
            }
        }

        let dpi = unsafe { hwnd_dpi(window) };
        let scale_factor = dpi_to_scale_factor(dpi);

        // If the system theme is dark, we need to set the window theme now
        // before we update the window flags (and possibly show the
        // window for the first time).
        let current_theme = try_theme(window, self.attributes.preferred_theme, false);

        let window_state = {
            let window_state = WindowState::new(
                &self.attributes,
                &self.win_attributes,
                scale_factor,
                current_theme,
                self.attributes.preferred_theme,
            );
            let window_state = Arc::new(Mutex::new(window_state));
            WindowState::set_window_flags(window_state.lock().unwrap(), window, |f| {
                *f = self.window_flags
            });
            window_state
        };

        enable_non_client_dpi_scaling(window);

        unsafe { ImeContext::set_ime_allowed(window, false) };

        // If this is a modal dialog, remember its owner window; it's disabled while the dialog is
        // visible (see `set_modal_owner_disabled`).
        window_state.lock().unwrap().modal_owner = self.modal_owner.map(|owner| owner as isize);

        Window {
            window: SyncWindowHandle(window),
            window_state,
            thread_executor: self.runner.create_thread_executor(),
        }
    }

    unsafe fn create_window_data(&self, win: &Window) -> event_loop::WindowData {
        let file_drop_handler = if self.win_attributes.drag_and_drop {
            if let Err(err) = crate::data_transfer::ensure_ole_initialized() {
                panic!("{err}");
            }

            let file_drop_runner = self.runner.clone();
            let window_id = win.id();
            let mut file_drop_handler = FileDropHandler::new(
                win.window.hwnd(),
                self.runner.clone(),
                Box::new(move |event| {
                    file_drop_runner.send_event(Event::Window { window_id, event })
                }),
            );

            let handler_interface_ptr =
                unsafe { file_drop_handler.interface_unchecked_mut() as *mut _ as *mut c_void };

            assert_eq!(unsafe { RegisterDragDrop(win.window.hwnd(), handler_interface_ptr) }, S_OK);
            Some(file_drop_handler)
        } else {
            None
        };

        event_loop::WindowData {
            window_state: win.window_state.clone(),
            event_loop_runner: self.runner.clone(),
            key_event_builder: KeyEventBuilder::default(),
            _file_drop_handler: file_drop_handler,
            userdata_removed: Cell::new(false),
            recurse_depth: Cell::new(0),
            last_tablet_down_button_state: Cell::new(0),
        }
    }

    // Returns a pointer to window user data on success.
    // The user data will be registered for the window and can be accessed within the window event
    // callback.
    pub unsafe fn on_nccreate(&mut self, window: HWND) -> Option<isize> {
        let runner = self.runner.clone();
        let result = runner.catch_unwind(|| {
            let window = unsafe { self.create_window(window) };
            let window_data = unsafe { self.create_window_data(&window) };
            (window, window_data)
        });

        result.map(|(win, userdata)| {
            self.runner.register_window(win.id());
            self.window = Some(win);
            let userdata = Box::into_raw(Box::new(userdata));
            userdata as _
        })
    }

    pub unsafe fn on_create(&mut self) {
        let win = self.window.as_mut().expect("failed window creation");

        // making the window transparent
        if self.attributes.transparent && !self.win_attributes.no_redirection_bitmap {
            // Empty region for the blur effect, so the window is fully transparent
            let region = unsafe { CreateRectRgn(0, 0, -1, -1) };

            let bb = DWM_BLURBEHIND {
                dwFlags: DWM_BB_ENABLE | DWM_BB_BLURREGION,
                fEnable: true.into(),
                hRgnBlur: region,
                fTransitionOnMaximized: false.into(),
            };
            let hr = unsafe { DwmEnableBlurBehindWindow(win.hwnd(), &bb) };
            if hr < 0 {
                warn!("Setting transparent window is failed. HRESULT Code: 0x{:X}", hr);
            }
            unsafe { DeleteObject(region) };
        }

        win.set_skip_taskbar(self.win_attributes.skip_taskbar);
        win.set_window_icon(self.attributes.window_icon.clone());
        win.set_taskbar_icon(self.win_attributes.taskbar_icon.clone());
        win.set_use_system_scroll_speed(self.win_attributes.use_system_wheel_speed);

        let attributes = self.attributes.clone();

        if attributes.content_protected {
            win.set_content_protected(true);
        }

        win.set_cursor(attributes.cursor);

        // Set visible before setting the size to ensure the
        // attribute is correctly applied.
        win.set_visible(attributes.visible);

        // Removes the minimize button from a modal dialog, see `set_enabled_buttons`.
        win.set_enabled_buttons(attributes.enabled_buttons);

        let _ =
            win.request_surface_size(initial_surface_size(&self.attributes, win.scale_factor()));

        // let margins = MARGINS {
        //     cxLeftWidth: 1,
        //     cxRightWidth: 1,
        //     cyTopHeight: 1,
        //     cyBottomHeight: 1,
        // };
        // dbg!(DwmExtendFrameIntoClientArea(win.hwnd(), &margins as *const _));

        // Dialogs are already positioned at creation, see `init`.
        let is_dialog = attributes.window_type == WindowType::Dialog;
        if let Some(position) = attributes.position.filter(|_| !is_dialog) {
            win.set_outer_position(position);
        }

        win.set_system_backdrop(self.win_attributes.backdrop_type);

        if let Some(color) = self.win_attributes.border_color {
            win.set_border_color(color);
        }
        if let Some(color) = self.win_attributes.title_background_color {
            win.set_title_background_color(color);
        }
        if let Some(color) = self.win_attributes.title_text_color {
            win.set_title_text_color(color);
        }
        if let Some(corner) = self.win_attributes.corner_preference {
            win.set_corner_preference(corner);
        }
    }
}
unsafe fn init(
    mut attributes: WindowAttributes,
    runner: &Rc<EventLoopRunner>,
) -> Result<Window, CreateWindowError> {
    let title = util::encode_wide(&attributes.title);

    let win_attributes = attributes
        .platform
        .take()
        .and_then(|attrs| attrs.cast::<WindowAttributesWindows>().ok())
        .unwrap_or_default();

    let class_name = util::encode_wide(&win_attributes.class_name);
    unsafe { register_window_class(&class_name) };

    let is_popup = matches!(attributes.window_type, WindowType::Popup);
    let is_dialog = matches!(attributes.window_type, WindowType::Dialog);
    // Whether this window is positioned relative to its parent via the anchor/gravity/
    // positioner system -- either because it's a `WindowType::Popup`, or because anchor
    // attributes were explicitly set on a `WindowType::Window` (Windows supports both). Dialogs
    // only use the parent's coordinate frame; positioner auto-placement stays opt-in (see
    // `WindowState::anchored`).
    let anchored = is_popup || is_dialog || attributes.positioner.is_some();
    let mut window_flags = WindowFlags::empty();
    window_flags.set(WindowFlags::MARKER_DECORATIONS, attributes.decorations);
    window_flags.set(WindowFlags::POPUP, is_popup);
    window_flags.set(WindowFlags::ANCHORED, anchored);
    window_flags.set(WindowFlags::MARKER_UNDECORATED_SHADOW, win_attributes.decoration_shadow);
    window_flags
        .set(WindowFlags::ALWAYS_ON_TOP, attributes.window_level == WindowLevel::AlwaysOnTop);
    window_flags
        .set(WindowFlags::ALWAYS_ON_BOTTOM, attributes.window_level == WindowLevel::AlwaysOnBottom);
    window_flags.set(WindowFlags::NO_BACK_BUFFER, win_attributes.no_redirection_bitmap);
    window_flags.set(WindowFlags::MARKER_ACTIVATE, attributes.active);
    window_flags.set(WindowFlags::TRANSPARENT, attributes.transparent);
    // WindowFlags::VISIBLE and MAXIMIZED are set down below after the window has been configured.
    // Popups are never resizable, matching the Wayland and macOS backends (and avoiding the
    // thick `WS_SIZEBOX` resize frame).
    window_flags.set(WindowFlags::RESIZABLE, attributes.resizable && !is_popup);
    // Will be changed later using `window.set_enabled_buttons` but we need to set a default here
    // so the diffing later can work.
    window_flags.set(WindowFlags::CLOSABLE, true);
    window_flags.set(WindowFlags::CLIP_CHILDREN, win_attributes.clip_children);

    let mut fallback_parent = || match win_attributes.owner {
        Some(parent) => {
            window_flags.set(WindowFlags::POPUP, true);
            Some(parent)
        },
        None => {
            window_flags.set(WindowFlags::ON_TASKBAR, true);
            None
        },
    };

    let parent = match attributes.parent_window() {
        Some(rwh_06::RawWindowHandle::Win32(handle)) => {
            if !is_popup && !is_dialog {
                window_flags.set(WindowFlags::CHILD, true);
            }
            if win_attributes.menu.is_some() {
                warn!("Setting a menu on a child window is unsupported");
            }
            let parent = handle.hwnd.get() as HWND;
            // A dialog isn't a child window, so Win32 makes the top-level ancestor of the given
            // parent its owner. Use that as the parent, so the dialog is placed relative to the
            // same window that `outer_position` and `set_outer_position` use, and a modal dialog
            // disables the window that actually owns it.
            if is_dialog { Some(unsafe { GetAncestor(parent, GA_ROOT) }) } else { Some(parent) }
        },
        Some(raw) => unreachable!("Invalid raw window handle {raw:?} on Windows"),
        None => {
            if is_popup {
                return Err(InvalidInput::new("Popup without a parent is not supported!").into());
            }
            if is_dialog {
                return Err(InvalidInput::new("Dialog without a parent is not supported!").into());
            }
            fallback_parent()
        },
    };

    let menu = win_attributes.menu;
    let fullscreen = attributes.fullscreen.clone();
    let maximized = attributes.maximized;
    let (style, ex_style) = window_flags.to_window_styles();

    // Dialogs are placed at creation, relative to their parent (an explicit position is relative to
    // the parent's client area, otherwise the dialog is centered over the parent). This can't be
    // done afterwards: the parent isn't yet queryable via `GetParent` during `WM_CREATE`, and a
    // position set before the first show is overridden by the `CW_USEDEFAULT` cascade.
    let initial_position = parent.filter(|_| is_dialog).and_then(|parent| {
        let dpi = unsafe { hwnd_dpi(parent) };
        let scale_factor = dpi_to_scale_factor(dpi);
        if let Some(position) = attributes.position {
            let position = position.to_physical::<i32>(scale_factor);
            let mut point = POINT { x: position.x, y: position.y };
            unsafe { ClientToScreen(parent, &mut point) };
            return Some((point.x, point.y));
        }

        // The size the window gets in `on_create`.
        let size = initial_surface_size(&attributes, scale_factor).to_physical::<u32>(scale_factor);
        let mut rect =
            RECT { left: 0, top: 0, right: size.width as i32, bottom: size.height as i32 };

        // Like `WindowFlags::adjust_rect`, which needs an existing window: an undecorated window
        // has no frame, and the frame size depends on the DPI.
        let mut frame_style = style;
        if !window_flags.contains(WindowFlags::MARKER_DECORATIONS) {
            frame_style &= !(WS_CAPTION | WS_SIZEBOX);
        }
        let has_menu = menu.is_some().into();
        unsafe {
            match *util::ADJUST_WINDOW_RECT_EX_FOR_DPI {
                Some(adjust) => adjust(&mut rect, frame_style, has_menu, ex_style, dpi),
                None => AdjustWindowRectEx(&mut rect, frame_style, has_menu, ex_style),
            }
        };
        let outer =
            PhysicalSize::new((rect.right - rect.left) as u32, (rect.bottom - rect.top) as u32);
        centered_over_parent(parent, outer)
    });
    let (x, y) = initial_position.unwrap_or((CW_USEDEFAULT, CW_USEDEFAULT));

    let modal_owner = parent.filter(|_| is_dialog && attributes.modal);
    let mut initdata =
        InitData { runner, attributes, win_attributes, window_flags, modal_owner, window: None };

    let handle = unsafe {
        CreateWindowExW(
            ex_style,
            class_name.as_ptr(),
            title.as_ptr(),
            style,
            x,
            y,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            parent.unwrap_or_default(),
            menu.unwrap_or_default(),
            util::get_instance_handle(),
            &mut initdata as *mut _ as *mut _,
        )
    };

    // If the window creation in `InitData` panicked, then should resume panicking here
    if let Err(panic_error) = runner.take_panic_error() {
        panic::resume_unwind(panic_error)
    }

    if handle.is_null() {
        return Err(os_error!(io::Error::last_os_error()).into());
    }

    // If the handle is non-null, then window creation must have succeeded, which means
    // that we *must* have populated the `InitData.window` field.
    let win = initdata.window.unwrap();

    let mut state = win.window_state_lock();
    if state.modal_owner.is_some()
        && let Ok(rect) = util::WindowArea::Outer.get_rect(win.hwnd())
    {
        state.last_outer_position = Some((rect.left, rect.top));
    }
    drop(state);

    // Need to set FULLSCREEN or MAXIMIZED after CreateWindowEx
    // This is because if the size is changed in WM_CREATE, the restored size will be stored in that
    // size.
    if fullscreen.is_some() {
        win.set_fullscreen(fullscreen);
        unsafe { force_window_active(win.window.hwnd()) };
    } else if maximized {
        win.set_maximized(true);
    }

    Ok(win)
}

/// The surface size a new window gets in `InitData::on_create`: the requested size (800x600 by
/// default), clamped to the min and max size. Also used to center a dialog over its parent before
/// it is created, so both must agree.
fn initial_surface_size(attributes: &WindowAttributes, scale_factor: f64) -> Size {
    let size = attributes.surface_size.unwrap_or_else(|| PhysicalSize::new(800, 600).into());
    let min_size = attributes.min_surface_size.unwrap_or_else(|| PhysicalSize::new(0, 0).into());
    let max_size =
        attributes.max_surface_size.unwrap_or_else(|| PhysicalSize::new(f64::MAX, f64::MAX).into());
    Size::clamp(size, min_size, max_size, scale_factor)
}

unsafe fn register_window_class(class_name: &[u16]) {
    let class = WNDCLASSEXW {
        cbSize: mem::size_of::<WNDCLASSEXW>() as u32,
        style: CS_HREDRAW | CS_VREDRAW,
        lpfnWndProc: Some(super::event_loop::public_window_callback),
        cbClsExtra: 0,
        cbWndExtra: 0,
        hInstance: util::get_instance_handle(),
        hIcon: ptr::null_mut(),
        hCursor: ptr::null_mut(), // must be null in order for cursor state to work properly
        hbrBackground: unsafe { CreateSolidBrush(0x00000000) },
        lpszMenuName: ptr::null(),
        lpszClassName: class_name.as_ptr(),
        hIconSm: ptr::null_mut(),
    };

    // We ignore errors because registering the same window class twice would trigger
    //  an error, and because errors here are detected during CreateWindowEx anyway.
    // Also since there is no weird element in the struct, there is no reason for this
    //  call to fail.
    unsafe { RegisterClassExW(&class) };
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ComInitStatus {
    /// `CoInitializeEx` returned `S_OK` or `S_FALSE`; COM is usable and this thread owns one
    /// initialization that must be balanced with `CoUninitialize`.
    Owned,
    /// `CoInitializeEx` returned `RPC_E_CHANGED_MODE`; COM is already initialized in a different
    /// apartment and remains usable, but must not be uninitialized by us.
    AlreadyInitializedOtherMode,
    /// `CoInitializeEx` failed; COM must neither be used nor uninitialized.
    Failed,
}

impl ComInitStatus {
    fn from_hresult(hr: HRESULT) -> Self {
        match hr {
            S_OK | S_FALSE => Self::Owned,
            RPC_E_CHANGED_MODE => Self::AlreadyInitializedOtherMode,
            _ => Self::Failed,
        }
    }

    fn is_usable(self) -> bool {
        !matches!(self, Self::Failed)
    }

    fn owns_init(self) -> bool {
        matches!(self, Self::Owned)
    }
}

struct ComInitialized(ComInitStatus);

impl ComInitialized {
    fn new() -> Self {
        let hr = unsafe { CoInitializeEx(ptr::null(), COINIT_APARTMENTTHREADED as u32) };
        Self(ComInitStatus::from_hresult(hr))
    }

    fn is_usable(&self) -> bool {
        self.0.is_usable()
    }
}

impl Drop for ComInitialized {
    fn drop(&mut self) {
        if self.0.owns_init() {
            unsafe { CoUninitialize() };
        }
    }
}

struct TaskbarList(*mut ITaskbarList);

impl TaskbarList {
    unsafe fn new() -> Option<Self> {
        let mut ptr: *mut ITaskbarList = ptr::null_mut();
        let hr = unsafe {
            CoCreateInstance(
                &CLSID_TaskbarList,
                ptr::null_mut(),
                CLSCTX_ALL,
                &IID_ITaskbarList,
                &mut ptr as *mut _ as *mut _,
            )
        };
        if hr != S_OK || ptr.is_null() {
            // In Visual Studio retrieving the taskbar list fails.
            return None;
        }

        // Wrap immediately so an early return on `HrInit` failure still releases the interface.
        let list = Self(ptr);
        let hr_init = unsafe { (*(*list.0).lpVtbl).HrInit };
        if unsafe { hr_init(list.0) } != S_OK {
            // In some old Windows versions, the taskbar object could not be initialized.
            return None;
        }

        Some(list)
    }
}

impl Drop for TaskbarList {
    fn drop(&mut self) {
        unsafe {
            let release = (*(*self.0).lpVtbl).parent.Release;
            release(self.0.cast());
        }
    }
}

struct TaskbarList2(*mut ITaskbarList2);

impl TaskbarList2 {
    unsafe fn new() -> Option<Self> {
        let mut ptr: *mut ITaskbarList2 = ptr::null_mut();
        let hr = unsafe {
            CoCreateInstance(
                &CLSID_TaskbarList,
                ptr::null_mut(),
                CLSCTX_ALL,
                &IID_ITaskbarList2,
                &mut ptr as *mut _ as *mut _,
            )
        };
        if hr != S_OK || ptr.is_null() {
            // In Visual Studio retrieving the taskbar list fails.
            return None;
        }

        // Wrap immediately so an early return on `HrInit` failure still releases the interface.
        let list = Self(ptr);
        let hr_init = unsafe { (*(*list.0).lpVtbl).parent.HrInit };
        if unsafe { hr_init(list.0.cast()) } != S_OK {
            // In some old Windows versions, the taskbar object could not be initialized.
            return None;
        }

        Some(list)
    }
}

impl Drop for TaskbarList2 {
    fn drop(&mut self) {
        unsafe {
            let release = (*(*self.0).lpVtbl).parent.parent.Release;
            release(self.0.cast());
        }
    }
}

struct ComState {
    // Fields drop in declaration order: cached COM interfaces must be released before
    // `com_init` calls `CoUninitialize`.
    taskbar_list: Cell<Option<TaskbarList>>,
    taskbar_list2: Cell<Option<TaskbarList2>>,
    com_init: ComInitialized,
}

impl ComState {
    fn new() -> Self {
        Self {
            taskbar_list: Cell::new(None),
            taskbar_list2: Cell::new(None),
            com_init: ComInitialized::new(),
        }
    }
}

thread_local! {
    static COM_STATE: ComState = ComState::new();
}

// Reference Implementation:
// https://github.com/chromium/chromium/blob/f18e79d901f56154f80eea1e2218544285e62623/ui/views/win/fullscreen_handler.cc
//
// As per MSDN marking the window as fullscreen should ensure that the
// taskbar is moved to the bottom of the Z-order when the fullscreen window
// is activated. If the window is not fullscreen, the Shell falls back to
// heuristics to determine how the window should be treated, which means
// that it could still consider the window as fullscreen. :(
unsafe fn taskbar_mark_fullscreen(handle: HWND, fullscreen: bool) {
    COM_STATE.with(|state| {
        if !state.com_init.is_usable() {
            return;
        }

        let Some(taskbar_list2) =
            state.taskbar_list2.take().or_else(|| unsafe { TaskbarList2::new() })
        else {
            return;
        };

        let mark_fullscreen_window = unsafe { (*(*taskbar_list2.0).lpVtbl).MarkFullscreenWindow };
        unsafe { mark_fullscreen_window(taskbar_list2.0, handle, fullscreen.into()) };

        // `replace` drops any duplicate created during a re-entrant call.
        state.taskbar_list2.replace(Some(taskbar_list2));
    });
}

pub(crate) unsafe fn set_skip_taskbar(hwnd: HWND, skip: bool) {
    COM_STATE.with(|state| {
        if !state.com_init.is_usable() {
            return;
        }

        let Some(taskbar_list) =
            state.taskbar_list.take().or_else(|| unsafe { TaskbarList::new() })
        else {
            return;
        };

        if skip {
            let delete_tab = unsafe { (*(*taskbar_list.0).lpVtbl).DeleteTab };
            unsafe { delete_tab(taskbar_list.0, hwnd) };
        } else {
            let add_tab = unsafe { (*(*taskbar_list.0).lpVtbl).AddTab };
            unsafe { add_tab(taskbar_list.0, hwnd) };
        }

        // `replace` drops any duplicate created during a re-entrant call.
        state.taskbar_list.replace(Some(taskbar_list));
    });
}

unsafe fn force_window_active(handle: HWND) {
    // In some situation, calling SetForegroundWindow could not bring up the window,
    // This is a little hack which can "steal" the foreground window permission
    // We only call this function in the window creation, so it should be fine.
    // See : https://stackoverflow.com/questions/10740346/setforegroundwindow-only-working-while-visual-studio-is-open
    let alt_sc = unsafe { MapVirtualKeyW(VK_MENU as u32, MAPVK_VK_TO_VSC) };

    let inputs = [
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VK_LMENU,
                    wScan: alt_sc as u16,
                    dwFlags: KEYEVENTF_EXTENDEDKEY,
                    dwExtraInfo: 0,
                    time: 0,
                },
            },
        },
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VK_LMENU,
                    wScan: alt_sc as u16,
                    dwFlags: KEYEVENTF_EXTENDEDKEY | KEYEVENTF_KEYUP,
                    dwExtraInfo: 0,
                    time: 0,
                },
            },
        },
    ];

    // Simulate a key press and release
    unsafe { SendInput(inputs.len() as u32, inputs.as_ptr(), mem::size_of::<INPUT>() as i32) };

    unsafe { SetForegroundWindow(handle) };
}

#[cfg(test)]
mod com_tests {
    use std::cell::Cell;

    use windows_sys::Win32::Foundation::{E_FAIL, E_OUTOFMEMORY};
    use windows_sys::Win32::System::Com::COINIT_MULTITHREADED;

    use super::*;
    use crate::definitions::{ITaskbarList2Vtbl, ITaskbarListVtbl, IUnknown, IUnknownVtbl};

    unsafe extern "system" fn stub_query_interface(
        _this: *mut IUnknown,
        _riid: *const windows_sys::core::GUID,
        _ppv: *mut *mut c_void,
    ) -> HRESULT {
        E_FAIL
    }

    unsafe extern "system" fn stub_add_ref(_this: *mut IUnknown) -> u32 {
        1
    }

    unsafe extern "system" fn stub_hr_init(_this: *mut ITaskbarList) -> HRESULT {
        S_OK
    }

    unsafe extern "system" fn stub_hwnd_op(_this: *mut ITaskbarList, _hwnd: HWND) -> HRESULT {
        S_OK
    }

    unsafe extern "system" fn stub_mark_fullscreen(
        _this: *mut ITaskbarList2,
        _hwnd: HWND,
        _fullscreen: windows_sys::core::BOOL,
    ) -> HRESULT {
        S_OK
    }

    #[test]
    fn com_init_status_from_hresult() {
        assert_eq!(ComInitStatus::from_hresult(S_OK), ComInitStatus::Owned);
        assert!(ComInitStatus::from_hresult(S_OK).owns_init());
        assert!(ComInitStatus::from_hresult(S_OK).is_usable());

        assert_eq!(ComInitStatus::from_hresult(S_FALSE), ComInitStatus::Owned);
        assert!(ComInitStatus::from_hresult(S_FALSE).owns_init());
        assert!(ComInitStatus::from_hresult(S_FALSE).is_usable());

        assert_eq!(
            ComInitStatus::from_hresult(RPC_E_CHANGED_MODE),
            ComInitStatus::AlreadyInitializedOtherMode
        );
        assert!(!ComInitStatus::from_hresult(RPC_E_CHANGED_MODE).owns_init());
        assert!(ComInitStatus::from_hresult(RPC_E_CHANGED_MODE).is_usable());

        for err in [E_FAIL, E_OUTOFMEMORY] {
            assert_eq!(ComInitStatus::from_hresult(err), ComInitStatus::Failed);
            assert!(!ComInitStatus::from_hresult(err).owns_init());
            assert!(!ComInitStatus::from_hresult(err).is_usable());
        }
    }

    #[test]
    fn com_state_drops_taskbar_interfaces_and_releases_once() {
        thread_local! {
            static RELEASES: Cell<u32> = const { Cell::new(0) };
        }

        unsafe extern "system" fn count_release(_this: *mut IUnknown) -> u32 {
            RELEASES.with(|r| r.set(r.get() + 1));
            0
        }

        let vtbl1 = ITaskbarListVtbl {
            parent: IUnknownVtbl {
                QueryInterface: stub_query_interface,
                AddRef: stub_add_ref,
                Release: count_release,
            },
            HrInit: stub_hr_init,
            AddTab: stub_hwnd_op,
            DeleteTab: stub_hwnd_op,
            ActivateTab: stub_hwnd_op,
            SetActiveAlt: stub_hwnd_op,
        };
        let vtbl2 = ITaskbarList2Vtbl { parent: vtbl1, MarkFullscreenWindow: stub_mark_fullscreen };
        let mut obj1 = ITaskbarList { lpVtbl: &vtbl2.parent };
        let mut obj2 = ITaskbarList2 { lpVtbl: &vtbl2 };

        RELEASES.with(|r| r.set(0));
        let state = ComState {
            taskbar_list: Cell::new(Some(TaskbarList(&mut obj1))),
            taskbar_list2: Cell::new(Some(TaskbarList2(&mut obj2))),
            com_init: ComInitialized(ComInitStatus::Failed),
        };
        drop(state);

        assert_eq!(RELEASES.with(Cell::get), 2);
    }

    #[test]
    fn com_initialized_does_not_uninitialize_mta_apartment() {
        std::thread::spawn(|| {
            let hr_init = unsafe { CoInitializeEx(ptr::null(), COINIT_MULTITHREADED as u32) };
            assert!(hr_init == S_OK || hr_init == S_FALSE);

            let guard = ComInitialized::new();
            assert_eq!(guard.0, ComInitStatus::AlreadyInitializedOtherMode);
            assert!(guard.is_usable());
            drop(guard);

            // If `guard` wrongly called `CoUninitialize`, this would have returned `S_OK`
            // (after tearing down the caller's apartment) or succeeded on a fresh apartment.
            let hr_after = unsafe { CoInitializeEx(ptr::null(), COINIT_MULTITHREADED as u32) };
            assert_eq!(hr_after, S_FALSE);

            // Balance both MTA initializations from this test.
            unsafe {
                CoUninitialize();
                CoUninitialize();
            }
        })
        .join()
        .unwrap();
    }
}
