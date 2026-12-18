//! Win32 window, GDI blit, and input backend.
//!
//! # Safety
//!
//! This module is on the crate's `unsafe` allowlist (see `PURPOSE.md` §9).
//! All Win32/GDI entry points are declared with the documented `extern
//! "system"` ABI. Handles are stored in RAII guards where ownership is ours;
//! the `WindowState` pointer parked in `GWLP_USERDATA` points at a stack value
//! that outlives the message loop and is cleared by an unwind-safe RAII guard
//! before the window is destroyed. Message-supplied pointers are only
//! dereferenced after a null check and only for the duration of the call.
//! `StretchDIBits` reads the canvas pixels in place; no per-frame copy exists.

#![allow(unsafe_code)]

use std::io;

use crate::ui::UiApp;

/// Run the Win32 message loop until the app asks to quit, returning the final
/// UI state so the caller can inspect the screenshot outcome.
pub fn run(app: UiApp, width: u32, height: u32) -> io::Result<UiApp> {
    #[cfg(target_os = "windows")]
    {
        imp::run(app, width, height)
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (app, width, height);
        Err(super::unsupported("Win32 window"))
    }
}

#[cfg(target_os = "windows")]
mod imp {
    use std::any::Any;
    use std::cell::RefCell;
    use std::ffi::c_void;
    use std::io;
    use std::panic::{self, AssertUnwindSafe};
    use std::ptr;
    use std::sync::OnceLock;
    use std::sync::atomic::Ordering;
    use std::thread;
    use std::time::Duration;

    use crate::platform::common::win32_decode::{
        char_from_wparam, client_size_from_lparam, minimum_track_size, to_wide, vk_to_action,
        wheel_delta, x_from_lparam, y_from_lparam,
    };
    use crate::platform::common::{
        KeyAction, LIVE_TICK_MS, MAX_CLIPBOARD_BYTES, adaptive_poll_ms, clamped_client_size,
        window_title,
    };
    use crate::ui::canvas::Canvas;
    use crate::ui::{CursorShape, MouseButton, UiApp, UiEvent, WindowCommand};

    type Hwnd = *mut c_void;
    type Hinstance = *mut c_void;
    type Hicon = *mut c_void;
    type Hcursor = *mut c_void;
    type Hbrush = *mut c_void;
    type Hmenu = *mut c_void;
    type Hdc = *mut c_void;
    type Hmonitor = *mut c_void;
    // SAFETY: Declares the documented `WNDPROC` ABI; `window_proc` is the only
    // function stored in this type.
    type WndProc = unsafe extern "system" fn(Hwnd, u32, usize, isize) -> isize;

    const WM_DESTROY: u32 = 0x0002;
    const WM_SIZE: u32 = 0x0005;
    const WM_SETFOCUS: u32 = 0x0007;
    const WM_KILLFOCUS: u32 = 0x0008;
    const SIZE_MINIMIZED: usize = 1;
    const WM_PAINT: u32 = 0x000f;
    const WM_CLOSE: u32 = 0x0010;
    const WM_ERASEBKGND: u32 = 0x0014;
    const WM_SETCURSOR: u32 = 0x0020;
    const WM_GETMINMAXINFO: u32 = 0x0024;
    const WM_NCCALCSIZE: u32 = 0x0083;
    const WM_NCHITTEST: u32 = 0x0084;
    const WM_NCMOUSEMOVE: u32 = 0x00a0;
    const WM_NCLBUTTONDOWN: u32 = 0x00a1;
    const WM_KEYDOWN: u32 = 0x0100;
    const WM_CHAR: u32 = 0x0102;
    const VK_SHIFT: i32 = 0x10;
    const VK_CONTROL: i32 = 0x11;
    const VK_MENU: i32 = 0x12;
    const WM_TIMER: u32 = 0x0113;
    const WM_MOUSEMOVE: u32 = 0x0200;
    const WM_LBUTTONDOWN: u32 = 0x0201;
    const WM_LBUTTONUP: u32 = 0x0202;
    const WM_RBUTTONDOWN: u32 = 0x0204;
    const WM_RBUTTONUP: u32 = 0x0205;
    const WM_MBUTTONDOWN: u32 = 0x0207;
    const WM_MBUTTONUP: u32 = 0x0208;
    const WM_MOUSEWHEEL: u32 = 0x020a;
    const WM_CAPTURECHANGED: u32 = 0x0215;
    const WM_MOUSELEAVE: u32 = 0x02a3;

    const TME_LEAVE: u32 = 0x0000_0002;
    const MONITOR_DEFAULTTONEAREST: u32 = 2;

    const CS_HREDRAW: u32 = 0x0002;
    const CS_VREDRAW: u32 = 0x0001;
    const WS_OVERLAPPEDWINDOW: u32 = 0x00cf_0000;
    const CW_USEDEFAULT: i32 = i32::MIN;
    const SW_MAXIMIZE: i32 = 3;
    const SW_SHOW: i32 = 5;
    const SW_MINIMIZE: i32 = 6;
    const SW_RESTORE: i32 = 9;

    const SWP_NOSIZE: u32 = 0x0001;
    const SWP_NOMOVE: u32 = 0x0002;
    const SWP_NOZORDER: u32 = 0x0004;
    const SWP_FRAMECHANGED: u32 = 0x0020;

    const SM_CXSIZEFRAME: i32 = 32;
    const SM_CYSIZEFRAME: i32 = 33;
    const SM_CXPADDEDBORDER: i32 = 92;

    const IDC_ARROW: usize = 32512;
    const IDC_IBEAM: usize = 32513;
    const IDC_CROSS: usize = 32515;
    const IDC_SIZEWE: usize = 32644;
    const IDC_SIZENS: usize = 32645;
    const IDC_SIZEALL: usize = 32646;
    const IDC_HAND: usize = 32649;
    const IDI_APPLICATION: usize = 32512;
    const APP_ICON_RESOURCE_ID: usize = 1;

    const HTCLIENT: i32 = 1;
    const HTCAPTION: i32 = 2;
    const HTLEFT: i32 = 10;
    const HTRIGHT: i32 = 11;
    const HTTOP: i32 = 12;
    const HTTOPLEFT: i32 = 13;
    const HTTOPRIGHT: i32 = 14;
    const HTBOTTOM: i32 = 15;
    const HTBOTTOMLEFT: i32 = 16;
    const HTBOTTOMRIGHT: i32 = 17;

    const GWLP_USERDATA: i32 = -21;
    const TIMER_ID: usize = 1;

    const DIB_RGB_COLORS: u32 = 0;
    const BI_RGB: u32 = 0;
    const SRCCOPY: u32 = 0x00cc_0020;
    const ERROR_CLASS_ALREADY_EXISTS: i32 = 1410;

    const CAP_LEFT: u8 = 1 << 0;
    const CAP_MIDDLE: u8 = 1 << 1;
    const CAP_RIGHT: u8 = 1 << 2;

    #[repr(C)]
    #[derive(Clone, Copy, PartialEq, Eq)]
    struct Rect {
        left: i32,
        top: i32,
        right: i32,
        bottom: i32,
    }

    #[repr(C)]
    struct Point {
        x: i32,
        y: i32,
    }

    #[repr(C)]
    struct TrackMouseEventStruct {
        cb_size: u32,
        dw_flags: u32,
        hwnd_track: Hwnd,
        dw_hover_time: u32,
    }

    #[repr(C)]
    struct MonitorInfo {
        cb_size: u32,
        rc_monitor: Rect,
        rc_work: Rect,
        dw_flags: u32,
    }

    #[repr(C)]
    #[allow(dead_code)]
    struct Msg {
        hwnd: Hwnd,
        message: u32,
        w_param: usize,
        l_param: isize,
        time: u32,
        point: Point,
    }

    #[repr(C)]
    #[allow(dead_code)]
    struct WndClassExW {
        size: u32,
        style: u32,
        wnd_proc: Option<WndProc>,
        class_extra: i32,
        window_extra: i32,
        instance: Hinstance,
        icon: Hicon,
        cursor: Hcursor,
        background: Hbrush,
        menu_name: *const u16,
        class_name: *const u16,
        icon_small: Hicon,
    }

    #[repr(C)]
    #[allow(dead_code)]
    struct PaintStruct {
        hdc: Hdc,
        erase: i32,
        paint_rect: Rect,
        restore: i32,
        inc_update: i32,
        reserved: [u8; 32],
    }

    #[repr(C)]
    #[allow(dead_code)]
    struct MinMaxInfo {
        reserved: Point,
        max_size: Point,
        max_position: Point,
        min_track_size: Point,
        max_track_size: Point,
    }

    #[repr(C)]
    #[allow(dead_code)]
    struct BitmapInfoHeader {
        size: u32,
        width: i32,
        height: i32,
        planes: u16,
        bit_count: u16,
        compression: u32,
        size_image: u32,
        x_pels_per_meter: i32,
        y_pels_per_meter: i32,
        colors_used: u32,
        colors_important: u32,
    }

    #[repr(C)]
    #[allow(dead_code)]
    struct BitmapInfo {
        header: BitmapInfoHeader,
        colors: [u32; 1],
    }

    // SAFETY: Documented user32 C-ABI entry points with Windows scalar widths
    // and system calling convention; callers pass owned stack/heap pointers.
    #[link(name = "user32")]
    unsafe extern "system" {
        fn RegisterClassExW(class: *const WndClassExW) -> u16;
        fn CreateWindowExW(
            ex_style: u32,
            class_name: *const u16,
            window_name: *const u16,
            style: u32,
            x: i32,
            y: i32,
            width: i32,
            height: i32,
            parent: Hwnd,
            menu: Hmenu,
            instance: Hinstance,
            parameter: *mut c_void,
        ) -> Hwnd;
        fn DefWindowProcW(window: Hwnd, message: u32, wparam: usize, lparam: isize) -> isize;
        fn ShowWindow(window: Hwnd, command: i32) -> i32;
        fn UpdateWindow(window: Hwnd) -> i32;
        fn GetMessageW(message: *mut Msg, window: Hwnd, filter_min: u32, filter_max: u32) -> i32;
        fn TranslateMessage(message: *const Msg) -> i32;
        fn DispatchMessageW(message: *const Msg) -> isize;
        fn PostQuitMessage(exit_code: i32);
        fn SetTimer(
            window: Hwnd,
            id: usize,
            interval: u32,
            // SAFETY: Documented `TIMERPROC` ABI; callers pass `None`.
            callback: Option<unsafe extern "system" fn(Hwnd, u32, usize, u32)>,
        ) -> usize;
        fn KillTimer(window: Hwnd, id: usize) -> i32;
        fn InvalidateRect(window: Hwnd, rect: *const Rect, erase: i32) -> i32;
        fn BeginPaint(window: Hwnd, paint: *mut PaintStruct) -> Hdc;
        fn EndPaint(window: Hwnd, paint: *const PaintStruct) -> i32;
        fn DestroyWindow(window: Hwnd) -> i32;
        fn IsWindow(window: Hwnd) -> i32;
        fn SetWindowLongPtrW(window: Hwnd, index: i32, value: isize) -> isize;
        fn GetWindowLongPtrW(window: Hwnd, index: i32) -> isize;
        fn LoadCursorW(instance: Hinstance, name: *const u16) -> Hcursor;
        fn SetCursor(cursor: Hcursor) -> Hcursor;
        fn LoadIconW(instance: Hinstance, name: *const u16) -> Hicon;
        fn SetWindowTextW(window: Hwnd, text: *const u16) -> i32;
        fn ScreenToClient(window: Hwnd, point: *mut Point) -> i32;
        fn GetClientRect(window: Hwnd, rect: *mut Rect) -> i32;
        fn IsZoomed(window: Hwnd) -> i32;
        fn GetSystemMetrics(index: i32) -> i32;
        fn MonitorFromWindow(window: Hwnd, flags: u32) -> Hmonitor;
        fn GetMonitorInfoW(monitor: Hmonitor, info: *mut MonitorInfo) -> i32;
        fn TrackMouseEvent(event_track: *mut TrackMouseEventStruct) -> i32;
        fn SetWindowPos(
            window: Hwnd,
            insert_after: Hwnd,
            x: i32,
            y: i32,
            cx: i32,
            cy: i32,
            flags: u32,
        ) -> i32;
        fn SetCapture(window: Hwnd) -> Hwnd;
        fn ReleaseCapture() -> i32;
        fn SetProcessDPIAware() -> i32;
        fn GetKeyState(vkey: i32) -> i16;
        fn OpenClipboard(window: Hwnd) -> i32;
        fn EmptyClipboard() -> i32;
        fn GetClipboardData(format: u32) -> *mut c_void;
        fn SetClipboardData(format: u32, handle: *mut c_void) -> *mut c_void;
        fn CloseClipboard() -> i32;
    }

    // SAFETY: Documented kernel32 C-ABI entry points for module handle & CF_UNICODETEXT.
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetModuleHandleW(name: *const u16) -> Hinstance;
        fn GlobalAlloc(flags: u32, bytes: usize) -> *mut c_void;
        fn GlobalSize(handle: *mut c_void) -> usize;
        fn GlobalLock(handle: *mut c_void) -> *mut c_void;
        fn GlobalUnlock(handle: *mut c_void) -> i32;
        fn GlobalFree(handle: *mut c_void) -> *mut c_void;
    }

    // SAFETY: Documented gdi32 C-ABI entry point reading the live canvas buffer.
    #[link(name = "gdi32")]
    unsafe extern "system" {
        fn StretchDIBits(
            hdc: Hdc,
            dest_x: i32,
            dest_y: i32,
            dest_width: i32,
            dest_height: i32,
            src_x: i32,
            src_y: i32,
            src_width: i32,
            src_height: i32,
            bits: *const c_void,
            bitmap_info: *const BitmapInfo,
            usage: u32,
            rop: u32,
        ) -> i32;
    }

    struct WindowState {
        app: UiApp,
        canvas: Canvas,
        error: Option<io::Error>,
        capture_mask: u8,
        mouse_tracked: bool,
        timer_ms: u32,
        published_min: (u32, u32),
    }

    struct WindowSlot {
        state: RefCell<WindowState>,
        panic: RefCell<Option<Box<dyn Any + Send>>>,
    }

    /// Unwind-safe RAII guard ensuring `KillTimer`, `GWLP_USERDATA = 0`, and
    /// `DestroyWindow` always execute before `WindowSlot` drops.
    struct WindowGuard {
        hwnd: Hwnd,
        has_timer: bool,
    }

    impl Drop for WindowGuard {
        fn drop(&mut self) {
            if self.hwnd.is_null() {
                return;
            }
            if self.has_timer {
                // SAFETY: `hwnd` is live or already destroyed; KillTimer tolerates both.
                unsafe {
                    KillTimer(self.hwnd, TIMER_ID);
                }
            }
            clear_userdata(self.hwnd);
            // SAFETY: GWLP_USERDATA is cleared; destroy the window if it still exists.
            unsafe {
                if IsWindow(self.hwnd) != 0 {
                    DestroyWindow(self.hwnd);
                }
            }
        }
    }

    pub(super) fn run(app: UiApp, width: u32, height: u32) -> io::Result<UiApp> {
        init_dpi();

        let (min_width, min_height) = app.minimum_window_size();
        let requested_width = width.max(min_width).max(1);
        let requested_height = height.max(min_height).max(1);
        let width = i32::try_from(requested_width).map_err(|_| {
            io::Error::new(io::ErrorKind::InvalidInput, "window width is too large")
        })?;
        let height = i32::try_from(requested_height).map_err(|_| {
            io::Error::new(io::ErrorKind::InvalidInput, "window height is too large")
        })?;
        let (outer_width, outer_height) = outer_size(width, height);

        // SAFETY: Null requests the current executable's module handle.
        let instance = unsafe { GetModuleHandleW(ptr::null()) };
        if instance.is_null() {
            return Err(last_error("GetModuleHandleW"));
        }

        let class_name = to_wide("MTRgraphWndClass");
        let app_icon = load_app_icon(instance);
        let class = WndClassExW {
            size: std::mem::size_of::<WndClassExW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            wnd_proc: Some(window_proc),
            class_extra: 0,
            window_extra: 0,
            instance,
            icon: app_icon,
            cursor: load_cursor(IDC_ARROW),
            background: ptr::null_mut(),
            menu_name: ptr::null(),
            class_name: class_name.as_ptr(),
            icon_small: app_icon,
        };
        // SAFETY: `class` and `class_name` are live for the duration of the call.
        let atom = unsafe { RegisterClassExW(&class) };
        if atom == 0 {
            let error = io::Error::last_os_error();
            if error.raw_os_error() != Some(ERROR_CLASS_ALREADY_EXISTS) {
                return Err(context_error("RegisterClassExW", error));
            }
        }

        let title = to_wide(&window_title(Some(&app.target_name()), " \u{2014} "));
        // SAFETY: Class and title pointers are NUL-terminated UTF-16 buffers.
        let hwnd = unsafe {
            CreateWindowExW(
                0,
                class_name.as_ptr(),
                title.as_ptr(),
                WS_OVERLAPPEDWINDOW,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                outer_width,
                outer_height,
                ptr::null_mut(),
                ptr::null_mut(),
                instance,
                ptr::null_mut(),
            )
        };
        if hwnd.is_null() {
            return Err(last_error("CreateWindowExW"));
        }

        let initial_timer_ms = adaptive_poll_ms(app.has_active_animation(), app.tab_count() > 0);
        let slot = WindowSlot {
            state: RefCell::new(WindowState {
                app,
                canvas: Canvas::new(requested_width, requested_height),
                error: None,
                capture_mask: 0,
                mouse_tracked: false,
                timer_ms: initial_timer_ms.max(LIVE_TICK_MS.min(initial_timer_ms)),
                published_min: (min_width, min_height),
            }),
            panic: RefCell::new(None),
        };
        // Guard declared AFTER `slot` so it drops BEFORE `slot`, clearing
        // GWLP_USERDATA and destroying `hwnd` on every exit or unwind path.
        let mut guard = WindowGuard {
            hwnd,
            has_timer: false,
        };

        // SAFETY: `slot` outlives `guard` and `hwnd`; SWP_FRAMECHANGED activates
        // WM_NCCALCSIZE before ShowWindow.
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, &slot as *const WindowSlot as isize);
            SetWindowPos(
                hwnd,
                ptr::null_mut(),
                0,
                0,
                0,
                0,
                SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER,
            );
        }
        {
            let mut state = slot.state.borrow_mut();
            let _ = state.app.handle(UiEvent::Resize {
                width: requested_width,
                height: requested_height,
            });
        }

        // SAFETY: `hwnd` is live; ShowWindow + UpdateWindow paint the initial frame.
        unsafe {
            ShowWindow(hwnd, SW_SHOW);
            UpdateWindow(hwnd);
        }

        // SAFETY: `hwnd` is live; a null timer callback requests WM_TIMER messages.
        let timer = unsafe { SetTimer(hwnd, TIMER_ID, initial_timer_ms, None) };
        if timer == 0 {
            return Err(last_error("SetTimer"));
        }
        guard.has_timer = true;

        let stop = super::super::install_stop_flag();
        let result = message_loop(&slot, stop);

        drop(guard);
        let mut state = slot.state.into_inner();
        if let Some(payload) = slot.panic.into_inner() {
            drop(state);
            panic::resume_unwind(payload);
        }
        if let Some(error) = state.error.take() {
            return Err(error);
        }
        result?;
        Ok(state.app)
    }

    fn message_loop(slot: &WindowSlot, stop: &std::sync::atomic::AtomicBool) -> io::Result<()> {
        loop {
            if stop.load(Ordering::Relaxed) {
                return Ok(());
            }
            let mut message = Msg {
                hwnd: ptr::null_mut(),
                message: 0,
                w_param: 0,
                l_param: 0,
                time: 0,
                point: Point { x: 0, y: 0 },
            };
            // SAFETY: `message` is owned writable stack storage.
            let result = unsafe { GetMessageW(&mut message, ptr::null_mut(), 0, 0) };
            if result == 0 {
                return Ok(());
            }
            if result == -1 {
                return Err(last_error("GetMessageW"));
            }
            // SAFETY: `message` was filled by GetMessageW; no RefCell borrow is held.
            unsafe {
                TranslateMessage(&message);
                DispatchMessageW(&message);
            }
            if slot.panic.borrow().is_some() {
                return Ok(());
            }
            let mut state = slot.state.borrow_mut();
            if let Some(error) = state.error.take() {
                return Err(error);
            }
            if state.app.wants_quit() {
                return Ok(());
            }
        }
    }

    fn clear_userdata(hwnd: Hwnd) {
        // SAFETY: `hwnd` is a live or just-destroyed handle; zeroing GWLP_USERDATA is safe.
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        }
    }

    fn init_dpi() {
        static DPI: OnceLock<()> = OnceLock::new();
        DPI.get_or_init(|| {
            // SAFETY: Process-level DPI awareness; failure (already set) is harmless.
            unsafe {
                SetProcessDPIAware();
            }
        });
    }

    fn load_cursor(id: usize) -> Hcursor {
        // SAFETY: Predefined system cursor IDs return shared handles that must not be freed.
        unsafe { LoadCursorW(ptr::null_mut(), id as *const u16) }
    }

    fn cursor_for_shape(shape: CursorShape) -> Hcursor {
        let id = match shape {
            CursorShape::Default => IDC_ARROW,
            CursorShape::Pointer => IDC_HAND,
            CursorShape::Text => IDC_IBEAM,
            CursorShape::ResizeEw => IDC_SIZEWE,
            CursorShape::ResizeNs => IDC_SIZENS,
            CursorShape::ResizeAll | CursorShape::Grabbing => IDC_SIZEALL,
            CursorShape::Crosshair => IDC_CROSS,
        };
        load_cursor(id)
    }

    fn load_icon(id: usize) -> Hicon {
        // SAFETY: System icon ID returns a shared handle.
        unsafe { LoadIconW(ptr::null_mut(), id as *const u16) }
    }

    fn load_app_icon(instance: Hinstance) -> Hicon {
        // SAFETY: `instance` is our module handle and resource 1 is the embedded icon.
        let icon = unsafe { LoadIconW(instance, APP_ICON_RESOURCE_ID as *const u16) };
        if icon.is_null() {
            load_icon(IDI_APPLICATION)
        } else {
            icon
        }
    }

    fn open_clipboard_retry(hwnd: Hwnd) -> bool {
        for attempt in 0..3 {
            // SAFETY: `hwnd` is a live window owned by this thread.
            if unsafe { OpenClipboard(hwnd) } != 0 {
                return true;
            }
            if attempt < 2 {
                thread::sleep(Duration::from_millis(2));
            }
        }
        false
    }

    fn read_from_clipboard(hwnd: Hwnd) -> Option<String> {
        const CF_UNICODETEXT: u32 = 13;
        const MAX_CLIPBOARD_UNITS: usize = MAX_CLIPBOARD_BYTES / 2;
        if !open_clipboard_retry(hwnd) {
            return None;
        }
        // SAFETY: OpenClipboard succeeded; CloseClipboard runs unconditionally.
        // Reads are bounded by both GlobalSize and MAX_CLIPBOARD_UNITS.
        unsafe {
            let result = (|| {
                let hmem = GetClipboardData(CF_UNICODETEXT);
                if hmem.is_null() {
                    return None;
                }
                let byte_size = GlobalSize(hmem);
                let max_units = (byte_size / std::mem::size_of::<u16>()).min(MAX_CLIPBOARD_UNITS);
                if max_units == 0 {
                    return None;
                }
                let ptr = GlobalLock(hmem).cast::<u16>();
                if ptr.is_null() {
                    return None;
                }
                let mut units = Vec::new();
                for offset in 0..max_units {
                    let unit = ptr::read_unaligned(ptr.add(offset));
                    if unit == 0 {
                        break;
                    }
                    units.push(unit);
                }
                GlobalUnlock(hmem);
                Some(String::from_utf16_lossy(&units))
            })();
            CloseClipboard();
            result
        }
    }

    fn copy_to_clipboard(hwnd: Hwnd, text: &str) {
        const CF_UNICODETEXT: u32 = 13;
        const GMEM_MOVEABLE: u32 = 0x0002;
        const MAX_CLIPBOARD_UNITS: usize = MAX_CLIPBOARD_BYTES / 2;
        let utf16: Vec<u16> = text
            .encode_utf16()
            .take(MAX_CLIPBOARD_UNITS)
            .chain(std::iter::once(0))
            .collect();
        let Some(byte_len) = utf16.len().checked_mul(std::mem::size_of::<u16>()) else {
            return;
        };
        if !open_clipboard_retry(hwnd) {
            return;
        }
        // SAFETY: OpenClipboard succeeded; CloseClipboard runs on every exit path,
        // and `hmem` is handed to SetClipboardData or freed on error.
        unsafe {
            if EmptyClipboard() == 0 {
                CloseClipboard();
                return;
            }
            let hmem = GlobalAlloc(GMEM_MOVEABLE, byte_len);
            if hmem.is_null() {
                CloseClipboard();
                return;
            }
            let ptr = GlobalLock(hmem).cast::<u16>();
            if ptr.is_null() {
                GlobalFree(hmem);
                CloseClipboard();
                return;
            }
            ptr::copy_nonoverlapping(utf16.as_ptr(), ptr, utf16.len());
            GlobalUnlock(hmem);
            if SetClipboardData(CF_UNICODETEXT, hmem).is_null() {
                GlobalFree(hmem);
            }
            CloseClipboard();
        }
    }

    fn sync_timer(hwnd: Hwnd, slot: &WindowSlot) {
        let next_ms = {
            let Ok(mut state) = slot.state.try_borrow_mut() else {
                return;
            };
            let desired =
                adaptive_poll_ms(state.app.has_active_animation(), state.app.tab_count() > 0);
            if desired == state.timer_ms {
                return;
            }
            state.timer_ms = desired;
            desired
        };
        // SAFETY: `hwnd` is live; SetTimer with an existing TIMER_ID updates its period.
        unsafe {
            SetTimer(hwnd, TIMER_ID, next_ms, None);
        }
    }

    fn enforce_min_size(hwnd: Hwnd, slot: &WindowSlot) {
        let grow_to = {
            let Ok(mut state) = slot.state.try_borrow_mut() else {
                return;
            };
            let current_min = state.app.minimum_window_size();
            if current_min == state.published_min {
                return;
            }
            state.published_min = current_min;
            let (cur_w, cur_h) = state.app.window_size();
            let clamped = clamped_client_size(cur_w, cur_h, current_min);
            if clamped == (cur_w, cur_h) {
                return;
            }
            clamped
        };
        let (Ok(w), Ok(h)) = (i32::try_from(grow_to.0), i32::try_from(grow_to.1)) else {
            return;
        };
        let (outer_w, outer_h) = outer_size(w, h);
        // SAFETY: `hwnd` is live and no RefCell borrow is held across SetWindowPos.
        unsafe {
            SetWindowPos(
                hwnd,
                ptr::null_mut(),
                0,
                0,
                outer_w,
                outer_h,
                SWP_NOMOVE | SWP_NOZORDER,
            );
        }
    }

    fn apply_window_command(hwnd: Hwnd, slot: &WindowSlot) {
        let (cmd, clipboard, min_size) = {
            let Ok(mut state) = slot.state.try_borrow_mut() else {
                return;
            };
            let cmd = state.app.take_window_command();
            let clipboard = state.app.take_clipboard_text();
            let min_size = state.app.minimum_window_size();
            (cmd, clipboard, min_size)
        };
        if let Some(text) = clipboard {
            copy_to_clipboard(hwnd, &text);
        }
        enforce_min_size(hwnd, slot);
        sync_timer(hwnd, slot);
        let Some(cmd) = cmd else {
            return;
        };
        match cmd {
            WindowCommand::Minimize => {
                // SAFETY: `hwnd` is live; no RefCell borrow is held.
                unsafe {
                    ShowWindow(hwnd, SW_MINIMIZE);
                }
            }
            WindowCommand::ToggleMaximize => {
                // SAFETY: `hwnd` is live; no RefCell borrow is held.
                let zoomed_after = unsafe {
                    let zoomed = IsZoomed(hwnd) != 0;
                    ShowWindow(hwnd, if zoomed { SW_RESTORE } else { SW_MAXIMIZE });
                    IsZoomed(hwnd) != 0
                };
                if let Ok(mut state) = slot.state.try_borrow_mut() {
                    state.app.set_maximized(zoomed_after);
                }
                invalidate(hwnd);
            }
            WindowCommand::ResetSize(width, height) => {
                let (min_width, min_height) = min_size;
                let client_width = width.max(min_width).max(1);
                let client_height = height.max(min_height).max(1);
                let (Ok(client_width_i), Ok(client_height_i)) =
                    (i32::try_from(client_width), i32::try_from(client_height))
                else {
                    return;
                };
                let (outer_width, outer_height) = outer_size(client_width_i, client_height_i);
                // SAFETY: `hwnd` is live; no RefCell borrow is held across SetWindowPos.
                unsafe {
                    if IsZoomed(hwnd) != 0 {
                        ShowWindow(hwnd, SW_RESTORE);
                    }
                    SetWindowPos(
                        hwnd,
                        ptr::null_mut(),
                        0,
                        0,
                        outer_width,
                        outer_height,
                        SWP_NOMOVE | SWP_NOZORDER,
                    );
                }
                if let Ok(mut state) = slot.state.try_borrow_mut() {
                    state.app.set_maximized(false);
                    let _ = state.app.handle(UiEvent::Resize {
                        width: client_width,
                        height: client_height,
                    });
                }
                invalidate(hwnd);
            }
            WindowCommand::Close => {
                // SAFETY: Thread-affine quit request from the owning thread.
                unsafe {
                    PostQuitMessage(0);
                }
            }
        }
    }

    fn slot_from(hwnd: Hwnd) -> *const WindowSlot {
        // SAFETY: Reads opaque GWLP_USERDATA slot without dereferencing.
        (unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) }) as *const WindowSlot
    }

    // SAFETY: Win32 `WNDPROC` callback on the owning UI thread; catches Rust
    // panics before returning across the FFI boundary.
    unsafe extern "system" fn window_proc(
        hwnd: Hwnd,
        message: u32,
        wparam: usize,
        lparam: isize,
    ) -> isize {
        let slot_ptr = slot_from(hwnd);
        if slot_ptr.is_null() {
            // SAFETY: Default window procedure for pre-init / post-teardown messages.
            return unsafe { DefWindowProcW(hwnd, message, wparam, lparam) };
        }
        // SAFETY: `slot_ptr` points to the live stack `WindowSlot` in `run`.
        let slot = unsafe { &*slot_ptr };
        match panic::catch_unwind(AssertUnwindSafe(|| {
            dispatch_window_message(hwnd, slot, message, wparam, lparam)
        })) {
            Ok(result) => result,
            Err(payload) => {
                if let Ok(mut slot_panic) = slot.panic.try_borrow_mut() {
                    if slot_panic.is_none() {
                        *slot_panic = Some(payload);
                    }
                }
                // SAFETY: Thread-affine quit request for clean unwind in `run`.
                unsafe {
                    PostQuitMessage(0);
                }
                0
            }
        }
    }

    fn handle_button_down(
        hwnd: Hwnd,
        slot: &WindowSlot,
        lparam: isize,
        button: MouseButton,
        cap_bit: u8,
    ) {
        let (acquire_capture, redraw) = slot
            .state
            .try_borrow_mut()
            .map(|mut state| {
                let acquire = state.capture_mask == 0;
                state.capture_mask |= cap_bit;
                let redraw = state.app.handle(UiEvent::MouseDown {
                    x: x_from_lparam(lparam),
                    y: y_from_lparam(lparam),
                    button,
                });
                (acquire, redraw)
            })
            .unwrap_or((false, false));
        if acquire_capture {
            // SAFETY: `hwnd` is live and owned by this thread.
            unsafe {
                SetCapture(hwnd);
            }
        }
        if redraw {
            invalidate(hwnd);
        }
        apply_window_command(hwnd, slot);
    }

    fn handle_button_up(
        hwnd: Hwnd,
        slot: &WindowSlot,
        lparam: isize,
        button: MouseButton,
        cap_bit: u8,
    ) {
        let (release_capture, redraw) = slot
            .state
            .try_borrow_mut()
            .map(|mut state| {
                let was_nonempty = state.capture_mask != 0;
                state.capture_mask &= !cap_bit;
                let release = was_nonempty && state.capture_mask == 0;
                let redraw = state.app.handle(UiEvent::MouseUp {
                    x: x_from_lparam(lparam),
                    y: y_from_lparam(lparam),
                    button,
                });
                (release, redraw)
            })
            .unwrap_or((false, false));
        if release_capture {
            // SAFETY: Releases capture previously acquired by this thread.
            unsafe {
                ReleaseCapture();
            }
        }
        if redraw {
            invalidate(hwnd);
        }
        sync_timer(hwnd, slot);
    }

    fn dispatch_window_message(
        hwnd: Hwnd,
        slot: &WindowSlot,
        message: u32,
        wparam: usize,
        lparam: isize,
    ) -> isize {
        match message {
            WM_NCCALCSIZE => {
                if wparam != 0 && lparam != 0 {
                    // SAFETY: `lparam` points to writable `NCCALCSIZE_PARAMS` whose
                    // first field is the proposed client `Rect`.
                    unsafe {
                        if IsZoomed(hwnd) != 0 {
                            let pad = GetSystemMetrics(SM_CXPADDEDBORDER);
                            let fx = GetSystemMetrics(SM_CXSIZEFRAME) + pad;
                            let fy = GetSystemMetrics(SM_CYSIZEFRAME) + pad;
                            let rect = &mut *(lparam as *mut Rect);
                            rect.left += fx;
                            rect.top += fy;
                            rect.right -= fx;
                            rect.bottom -= fy;
                            // Leave a 1px strip when an auto-hide taskbar occupies
                            // the full monitor so hovering the edge can still reveal it.
                            let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
                            if !monitor.is_null() {
                                let mut info = MonitorInfo {
                                    cb_size: std::mem::size_of::<MonitorInfo>() as u32,
                                    rc_monitor: Rect {
                                        left: 0,
                                        top: 0,
                                        right: 0,
                                        bottom: 0,
                                    },
                                    rc_work: Rect {
                                        left: 0,
                                        top: 0,
                                        right: 0,
                                        bottom: 0,
                                    },
                                    dw_flags: 0,
                                };
                                if GetMonitorInfoW(monitor, &mut info) != 0
                                    && info.rc_work == info.rc_monitor
                                {
                                    rect.bottom -= 1;
                                }
                            }
                        }
                    }
                }
                0
            }
            WM_NCHITTEST => {
                let mut pt = Point {
                    x: x_from_lparam(lparam),
                    y: y_from_lparam(lparam),
                };
                let mut client = Rect {
                    left: 0,
                    top: 0,
                    right: 0,
                    bottom: 0,
                };
                // SAFETY: `hwnd` is live and `pt`/`client` are owned stack structs.
                let zoomed = unsafe {
                    ScreenToClient(hwnd, &mut pt);
                    GetClientRect(hwnd, &mut client);
                    IsZoomed(hwnd) != 0
                };
                let scale = slot
                    .state
                    .try_borrow()
                    .map_or(1, |state| state.app.scale() as i32);
                if !zoomed {
                    // Align top/side resize bands with the tab strip's outer margins
                    // (5*s horizontal, 4*s top) so no close/max/min button pixel is stolen.
                    let border_x = 5 * scale;
                    let border_top = 4 * scale;
                    let border_bottom = 6 * scale;
                    let left = pt.x < border_x;
                    let right = pt.x >= client.right - border_x;
                    let top = pt.y < border_top;
                    let bottom = pt.y >= client.bottom - border_bottom;
                    let hit = match (left, right, top, bottom) {
                        (true, _, true, _) => Some(HTTOPLEFT),
                        (_, true, true, _) => Some(HTTOPRIGHT),
                        (true, _, _, true) => Some(HTBOTTOMLEFT),
                        (_, true, _, true) => Some(HTBOTTOMRIGHT),
                        (true, _, _, _) => Some(HTLEFT),
                        (_, true, _, _) => Some(HTRIGHT),
                        (_, _, true, _) => Some(HTTOP),
                        (_, _, _, true) => Some(HTBOTTOM),
                        _ => None,
                    };
                    if let Some(code) = hit {
                        return code as isize;
                    }
                }
                let draggable = slot
                    .state
                    .try_borrow()
                    .is_ok_and(|state| state.app.is_draggable_caption(pt.x, pt.y));
                if draggable {
                    HTCAPTION as isize
                } else {
                    HTCLIENT as isize
                }
            }
            WM_SETCURSOR => {
                let hit_test = (lparam as u16) as i16 as i32;
                if hit_test == HTCLIENT {
                    let shape = slot
                        .state
                        .try_borrow()
                        .map_or(CursorShape::Default, |state| state.app.cursor_shape());
                    let cursor = cursor_for_shape(shape);
                    if !cursor.is_null() {
                        // SAFETY: `cursor` is a shared system cursor handle.
                        unsafe {
                            SetCursor(cursor);
                        }
                        return 1;
                    }
                }
                // SAFETY: Non-client areas keep standard OS resize/arrow cursors.
                unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
            }
            WM_PAINT => {
                paint(hwnd, slot);
                0
            }
            WM_ERASEBKGND => 1,
            WM_SIZE => {
                let (width, height) = client_size_from_lparam(lparam);
                // SAFETY: `hwnd` is a live window handle.
                let zoomed = unsafe { IsZoomed(hwnd) != 0 };
                let Ok(mut state) = slot.state.try_borrow_mut() else {
                    return 0;
                };
                state.app.set_maximized(zoomed);
                if wparam == SIZE_MINIMIZED {
                    return 0;
                }
                let _ = state.app.handle(UiEvent::Resize { width, height });
                drop(state);
                invalidate(hwnd);
                0
            }
            WM_SETFOCUS => {
                let redraw = slot
                    .state
                    .try_borrow_mut()
                    .is_ok_and(|mut state| state.app.handle(UiEvent::Focus(true)));
                if redraw {
                    invalidate(hwnd);
                }
                0
            }
            WM_KILLFOCUS => {
                let redraw = slot.state.try_borrow_mut().is_ok_and(|mut state| {
                    state.capture_mask = 0;
                    state.mouse_tracked = false;
                    state.app.handle(UiEvent::Focus(false))
                });
                if redraw {
                    invalidate(hwnd);
                }
                0
            }
            WM_NCLBUTTONDOWN => {
                let redraw = slot
                    .state
                    .try_borrow_mut()
                    .is_ok_and(|mut state| state.app.handle(UiEvent::Focus(false)));
                if redraw {
                    invalidate(hwnd);
                }
                // SAFETY: Forward non-client press to OS move/resize loop.
                unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
            }
            WM_CAPTURECHANGED => {
                let redraw = slot.state.try_borrow_mut().is_ok_and(|mut state| {
                    let mask = state.capture_mask;
                    state.capture_mask = 0;
                    let mut changed = false;
                    if (mask & CAP_LEFT) != 0 {
                        changed |= state.app.handle(UiEvent::MouseUp {
                            x: -1,
                            y: -1,
                            button: MouseButton::Left,
                        });
                    }
                    if (mask & CAP_MIDDLE) != 0 {
                        changed |= state.app.handle(UiEvent::MouseUp {
                            x: -1,
                            y: -1,
                            button: MouseButton::Middle,
                        });
                    }
                    if (mask & CAP_RIGHT) != 0 {
                        changed |= state.app.handle(UiEvent::MouseUp {
                            x: -1,
                            y: -1,
                            button: MouseButton::Right,
                        });
                    }
                    changed
                });
                if redraw {
                    invalidate(hwnd);
                }
                sync_timer(hwnd, slot);
                0
            }
            WM_TIMER => {
                if wparam == TIMER_ID {
                    let (redraw, wants_quit) = {
                        let Ok(mut state) = slot.state.try_borrow_mut() else {
                            return 0;
                        };
                        let redraw = state.app.update() || state.app.needs_redraw();
                        let state_ref = &mut *state;
                        state_ref.app.after_draw(&state_ref.canvas);
                        (redraw, state_ref.app.wants_quit())
                    };
                    if redraw {
                        invalidate(hwnd);
                    }
                    update_title(hwnd, slot);
                    apply_window_command(hwnd, slot);
                    if wants_quit {
                        // SAFETY: Thread-affine quit request from the owning thread.
                        unsafe {
                            PostQuitMessage(0);
                        }
                    }
                }
                0
            }
            WM_MOUSEMOVE => {
                let (arm_leave, redraw) = slot
                    .state
                    .try_borrow_mut()
                    .map(|mut state| {
                        let arm = !state.mouse_tracked;
                        state.mouse_tracked = true;
                        let redraw = state.app.handle(UiEvent::MouseMove {
                            x: x_from_lparam(lparam),
                            y: y_from_lparam(lparam),
                        });
                        (arm, redraw)
                    })
                    .unwrap_or((false, false));
                if arm_leave {
                    let mut tme = TrackMouseEventStruct {
                        cb_size: std::mem::size_of::<TrackMouseEventStruct>() as u32,
                        dw_flags: TME_LEAVE,
                        hwnd_track: hwnd,
                        dw_hover_time: 0,
                    };
                    // SAFETY: `tme` is an initialized stack struct for `hwnd`.
                    unsafe {
                        TrackMouseEvent(&mut tme);
                    }
                }
                if redraw {
                    invalidate(hwnd);
                }
                0
            }
            WM_MOUSELEAVE => {
                let redraw = slot.state.try_borrow_mut().is_ok_and(|mut state| {
                    state.mouse_tracked = false;
                    state.app.handle(UiEvent::MouseLeave)
                });
                if redraw {
                    invalidate(hwnd);
                }
                0
            }
            WM_NCMOUSEMOVE => {
                let mut pt = Point {
                    x: x_from_lparam(lparam),
                    y: y_from_lparam(lparam),
                };
                // SAFETY: `hwnd` is live and `pt` is owned stack storage.
                unsafe {
                    ScreenToClient(hwnd, &mut pt);
                }
                let redraw = slot.state.try_borrow_mut().is_ok_and(|mut state| {
                    state.app.handle(UiEvent::MouseMove { x: pt.x, y: pt.y })
                });
                if redraw {
                    invalidate(hwnd);
                }
                0
            }
            WM_LBUTTONDOWN => {
                handle_button_down(hwnd, slot, lparam, MouseButton::Left, CAP_LEFT);
                0
            }
            WM_LBUTTONUP => {
                handle_button_up(hwnd, slot, lparam, MouseButton::Left, CAP_LEFT);
                0
            }
            WM_MBUTTONDOWN => {
                handle_button_down(hwnd, slot, lparam, MouseButton::Middle, CAP_MIDDLE);
                0
            }
            WM_MBUTTONUP => {
                handle_button_up(hwnd, slot, lparam, MouseButton::Middle, CAP_MIDDLE);
                0
            }
            WM_RBUTTONDOWN => {
                handle_button_down(hwnd, slot, lparam, MouseButton::Right, CAP_RIGHT);
                0
            }
            WM_RBUTTONUP => {
                handle_button_up(hwnd, slot, lparam, MouseButton::Right, CAP_RIGHT);
                0
            }
            WM_MOUSEWHEEL => {
                let mut point = Point {
                    x: x_from_lparam(lparam),
                    y: y_from_lparam(lparam),
                };
                // SAFETY: `hwnd` is live; WM_MOUSEWHEEL reports screen coordinates.
                unsafe {
                    ScreenToClient(hwnd, &mut point);
                }
                let delta = wheel_delta(wparam);
                let redraw = slot.state.try_borrow_mut().is_ok_and(|mut state| {
                    state.app.handle(UiEvent::Wheel {
                        x: point.x,
                        y: point.y,
                        delta,
                    })
                });
                if redraw {
                    invalidate(hwnd);
                }
                0
            }
            WM_KEYDOWN => {
                // SAFETY: GetKeyState reads thread modifier state for documented VK constants.
                let (ctrl, shift, alt) = unsafe {
                    (
                        GetKeyState(VK_CONTROL) < 0,
                        GetKeyState(VK_SHIFT) < 0,
                        GetKeyState(VK_MENU) < 0,
                    )
                };
                match vk_to_action(wparam as u32, ctrl, shift, alt) {
                    Some(KeyAction::Key(key)) => {
                        let (redraw, wants_quit) = slot
                            .state
                            .try_borrow_mut()
                            .map(|mut state| {
                                let redraw = state.app.handle(UiEvent::Key { key });
                                (redraw, state.app.wants_quit())
                            })
                            .unwrap_or((false, false));
                        apply_window_command(hwnd, slot);
                        if redraw {
                            invalidate(hwnd);
                        }
                        if wants_quit {
                            // SAFETY: Thread-affine quit request.
                            unsafe {
                                PostQuitMessage(0);
                            }
                        }
                    }
                    Some(KeyAction::Paste) => {
                        let accepts = slot
                            .state
                            .try_borrow()
                            .is_ok_and(|state| state.app.accepts_paste());
                        if accepts {
                            if let Some(text) = read_from_clipboard(hwnd) {
                                let redraw = slot
                                    .state
                                    .try_borrow_mut()
                                    .is_ok_and(|mut state| state.app.paste(&text));
                                if redraw {
                                    invalidate(hwnd);
                                }
                                enforce_min_size(hwnd, slot);
                            }
                        }
                    }
                    None => {}
                }
                0
            }
            WM_CHAR => {
                if let Some(key) = char_from_wparam(wparam) {
                    let (redraw, wants_quit) = slot
                        .state
                        .try_borrow_mut()
                        .map(|mut state| {
                            let redraw = state.app.handle(UiEvent::Key { key });
                            (redraw, state.app.wants_quit())
                        })
                        .unwrap_or((false, false));
                    if redraw {
                        invalidate(hwnd);
                    }
                    if wants_quit {
                        // SAFETY: Thread-affine quit request.
                        unsafe {
                            PostQuitMessage(0);
                        }
                    }
                }
                0
            }
            WM_GETMINMAXINFO => {
                if lparam != 0 {
                    if let Ok(state) = slot.state.try_borrow() {
                        // SAFETY: Non-null `lparam` points to writable `MINMAXINFO`.
                        let info = unsafe { &mut *(lparam as *mut MinMaxInfo) };
                        let (min_width, min_height) =
                            minimum_track_size(state.app.minimum_window_size());
                        let (min_outer_width, min_outer_height) = outer_size(min_width, min_height);
                        info.min_track_size.x = min_outer_width;
                        info.min_track_size.y = min_outer_height;
                    }
                }
                0
            }
            WM_CLOSE => {
                if let Ok(mut state) = slot.state.try_borrow_mut() {
                    let _ = state.app.handle(UiEvent::Close);
                }
                // SAFETY: `hwnd` is live and no RefCell borrow is held across DestroyWindow.
                unsafe {
                    DestroyWindow(hwnd);
                }
                0
            }
            WM_DESTROY => {
                // SAFETY: Thread-affine quit notification.
                unsafe {
                    PostQuitMessage(0);
                }
                0
            }
            _ => {
                // SAFETY: Live window and documented default handling.
                unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
            }
        }
    }

    fn update_title(hwnd: Hwnd, slot: &WindowSlot) {
        let target = {
            let Ok(mut state) = slot.state.try_borrow_mut() else {
                return;
            };
            let Some(target) = state.app.take_title_update() else {
                return;
            };
            target
        };
        let title = to_wide(&window_title(Some(&target), " \u{2014} "));
        // SAFETY: `hwnd` is live and `title` is a NUL-terminated UTF-16 buffer.
        unsafe {
            SetWindowTextW(hwnd, title.as_ptr());
        }
    }

    fn paint(hwnd: Hwnd, slot: &WindowSlot) {
        let mut paint = PaintStruct {
            hdc: ptr::null_mut(),
            erase: 0,
            paint_rect: Rect {
                left: 0,
                top: 0,
                right: 0,
                bottom: 0,
            },
            restore: 0,
            inc_update: 0,
            reserved: [0; 32],
        };
        // SAFETY: `hwnd` is live and `paint` is owned writable storage.
        let hdc = unsafe { BeginPaint(hwnd, &mut paint) };
        if hdc.is_null() {
            return;
        }

        let (blit_failed, wants_quit) = if let Ok(mut state) = slot.state.try_borrow_mut() {
            let state_ref = &mut *state;
            state_ref.app.draw(&mut state_ref.canvas);
            let failed = if let Err(error) = blit(hdc, &state_ref.canvas) {
                state_ref.error = Some(error);
                true
            } else {
                false
            };
            state_ref.app.after_draw(&state_ref.canvas);
            (failed, state_ref.app.wants_quit())
        } else {
            (false, false)
        };
        // SAFETY: `paint` was filled by BeginPaint on this thread.
        unsafe {
            EndPaint(hwnd, &paint);
        }
        if blit_failed || wants_quit {
            // SAFETY: Thread-affine quit request.
            unsafe {
                PostQuitMessage(0);
            }
        }
    }

    fn blit(hdc: Hdc, canvas: &Canvas) -> io::Result<()> {
        if canvas.is_empty() {
            return Ok(());
        }
        if hdc.is_null() {
            return Err(io::Error::other("WM_PAINT produced a null device context"));
        }
        let width = i32::try_from(canvas.width())
            .map_err(|_| io::Error::other("canvas width does not fit GDI"))?;
        let height = i32::try_from(canvas.height())
            .map_err(|_| io::Error::other("canvas height does not fit GDI"))?;
        let size_image = u32::try_from(canvas.pixels().len())
            .ok()
            .and_then(|pixels| pixels.checked_mul(4))
            .ok_or_else(|| io::Error::other("canvas byte size does not fit GDI"))?;
        let info = BitmapInfo {
            header: BitmapInfoHeader {
                size: std::mem::size_of::<BitmapInfoHeader>() as u32,
                width,
                height: -height,
                planes: 1,
                bit_count: 32,
                compression: BI_RGB,
                size_image,
                x_pels_per_meter: 0,
                y_pels_per_meter: 0,
                colors_used: 0,
                colors_important: 0,
            },
            colors: [0],
        };
        // SAFETY: `hdc` comes from BeginPaint (which already clips to paint_rect);
        // `canvas.pixels()` holds `width * height` u32 words live for this call.
        let lines = unsafe {
            StretchDIBits(
                hdc,
                0,
                0,
                width,
                height,
                0,
                0,
                width,
                height,
                canvas.pixels().as_ptr().cast(),
                &info,
                DIB_RGB_COLORS,
                SRCCOPY,
            )
        };
        if lines <= 0 {
            return Err(last_error("StretchDIBits"));
        }
        Ok(())
    }

    fn invalidate(hwnd: Hwnd) {
        // SAFETY: `hwnd` is live; null invalidates the client area without erase.
        unsafe {
            InvalidateRect(hwnd, ptr::null(), 0);
        }
    }

    fn outer_size(client_width: i32, client_height: i32) -> (i32, i32) {
        (client_width, client_height)
    }

    fn last_error(operation: &str) -> io::Error {
        context_error(operation, io::Error::last_os_error())
    }

    fn context_error(operation: &str, error: io::Error) -> io::Error {
        io::Error::new(error.kind(), format!("{operation} failed: {error}"))
    }
}
