//! Win32 window, GDI blit, and input backend.
//!
//! # Safety
//!
//! This module is on the crate's `unsafe` allowlist (see `PURPOSE.md` §9).
//! All Win32/GDI entry points are declared with the documented `extern
//! "system"` ABI. Handles are stored in RAII guards where ownership is ours;
//! the `WindowState` pointer parked in `GWLP_USERDATA` points at a stack value
//! that outlives the message loop and is cleared before the window is
//! destroyed. Message-supplied pointers are only dereferenced after a null
//! check and only for the duration of the call. `StretchDIBits` reads the
//! canvas pixels in place; no per-frame copy exists.

#![allow(unsafe_code)]

use std::io;

use crate::ui::{Key, UiApp};

/// Extract the signed low 16-bit word of a message coordinate pair.
fn x_from_lparam(lparam: isize) -> i32 {
    (lparam as u16) as i16 as i32
}

/// Extract the signed high 16-bit word of a message coordinate pair.
fn y_from_lparam(lparam: isize) -> i32 {
    ((lparam as u64 >> 16) as u16) as i16 as i32
}

/// Extract the unsigned client dimensions from `WM_SIZE`'s `lParam`.
fn client_size_from_lparam(lparam: isize) -> (u32, u32) {
    let packed = lparam as u32;
    (packed & 0xffff, (packed >> 16) & 0xffff)
}

/// Extract the signed wheel delta from `WM_MOUSEWHEEL`'s `wParam`.
fn wheel_delta(wparam: usize) -> i32 {
    ((wparam >> 16) as u16) as i16 as i32
}

/// Convert the UI's scale-aware minimum client size to the `i32` dimensions
/// used by `MINMAXINFO` and `AdjustWindowRectEx`.
fn minimum_track_size((width, height): (u32, u32)) -> (i32, i32) {
    (
        i32::try_from(width).unwrap_or(i32::MAX),
        i32::try_from(height).unwrap_or(i32::MAX),
    )
}

/// Translated Win32 key-down action.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum KeyAction {
    /// Standard platform-neutral key event.
    Key(Key),
    /// Clipboard paste shortcut (`Ctrl+V`, `Ctrl+Shift+V`, or `Shift+Insert`).
    Paste,
}

/// Map a Windows virtual-key code plus modifier state to a UI key action.
///
/// Modifier shortcuts require `ctrl && !alt` so AltGr combinations on
/// international keyboard layouts (which report both Ctrl and Alt down on
/// Windows) pass through to `WM_CHAR` untouched.
fn vk_to_action(vk: u32, ctrl: bool, shift: bool, alt: bool) -> Option<KeyAction> {
    if ctrl && !alt {
        return match vk {
            0x41 => Some(KeyAction::Key(Key::SelectAll)), // Ctrl+A
            0x43 => Some(KeyAction::Key(Key::Copy)),      // Ctrl+C
            0x58 => Some(KeyAction::Key(Key::Cut)),       // Ctrl+X
            0x56 => Some(KeyAction::Paste),               // Ctrl+V
            0x2d if !shift => Some(KeyAction::Key(Key::Copy)), // Ctrl+Insert
            _ => None,
        };
    }
    if shift && !ctrl && !alt {
        return match vk {
            0x2d => Some(KeyAction::Paste),         // Shift+Insert
            0x2e => Some(KeyAction::Key(Key::Cut)), // Shift+Delete
            _ => vk_to_key(vk).map(KeyAction::Key),
        };
    }
    if alt {
        return None;
    }
    vk_to_key(vk).map(KeyAction::Key)
}

/// Map a Windows virtual-key code to the platform-neutral key set.
///
/// Text characters deliberately do not appear here: they arrive through
/// `WM_CHAR`, which honors the keyboard layout and Shift/Caps Lock. Space is
/// the one printable exception: Windows also sends `VK_SPACE` on `WM_KEYDOWN`,
/// so it is mapped here and excluded from `WM_CHAR` to keep a single event
/// path. Mapping other printables twice would fire shortcuts and text entry
/// twice.
fn vk_to_key(vk: u32) -> Option<Key> {
    let key = match vk {
        0x1b => Key::Escape,
        0x20 => Key::Space,
        0x25 => Key::Left,
        0x26 => Key::Up,
        0x27 => Key::Right,
        0x28 => Key::Down,
        0x70 => Key::F1,
        0x0d => Key::Enter,
        0x09 => Key::Tab,
        0x08 => Key::Backspace,
        0x2e => Key::Delete,
        _ => return None,
    };
    Some(key)
}

/// Map a `WM_CHAR` code point to a printable key, or `None`.
///
/// Only printable ASCII excluding Space (33..=126) is accepted. Space arrives
/// through `WM_KEYDOWN`; control characters such as Backspace (`0x08`), Enter
/// (`0x0d`), Tab (`0x09`), and Escape (`0x1b`) also arrive through
/// `WM_KEYDOWN` and must not be handled twice.
fn char_from_wparam(wparam: usize) -> Option<Key> {
    match wparam {
        0x21..=0x7e => Some(Key::Char(char::from(wparam as u8))),
        _ => None,
    }
}

/// Encode a Rust string as a NUL-terminated UTF-16 buffer.
fn to_wide(text: &str) -> Vec<u16> {
    let mut wide: Vec<u16> = text.encode_utf16().collect();
    wide.push(0);
    wide
}

/// Build the Win32 window title. The UI exposes the target name; this
/// sanitizer keeps the title ASCII and bounded, replacing control and
/// non-ASCII characters with `?`.
fn window_title(target: Option<&str>) -> String {
    const PRODUCT: &str = "MTRgraph";
    let Some(target) = target else {
        return PRODUCT.to_string();
    };
    let mut clean = String::with_capacity(target.len().min(80));
    for character in target.chars().take(80) {
        if character.is_ascii_graphic() || character == ' ' {
            clean.push(character);
        } else {
            clean.push('?');
        }
    }
    if clean.is_empty() {
        PRODUCT.to_string()
    } else {
        format!("{PRODUCT} \u{2014} {clean}")
    }
}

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

    use crate::ui::canvas::Canvas;
    use crate::ui::{MouseButton, UiApp, UiEvent, WindowCommand};

    use super::{
        KeyAction, char_from_wparam, client_size_from_lparam, minimum_track_size, to_wide,
        vk_to_action, wheel_delta, window_title, x_from_lparam, y_from_lparam,
    };

    type Hwnd = *mut c_void;
    type Hinstance = *mut c_void;
    type Hicon = *mut c_void;
    type Hcursor = *mut c_void;
    type Hbrush = *mut c_void;
    type Hmenu = *mut c_void;
    type Hdc = *mut c_void;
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
    const WM_GETMINMAXINFO: u32 = 0x0024;
    const WM_NCCALCSIZE: u32 = 0x0083;
    const WM_NCHITTEST: u32 = 0x0084;
    const WM_NCMOUSEMOVE: u32 = 0x00a0;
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
    const WM_MOUSEWHEEL: u32 = 0x020a;
    const WM_CAPTURECHANGED: u32 = 0x0215;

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
    const TIMER_MS: u32 = 33;

    const DIB_RGB_COLORS: u32 = 0;
    const BI_RGB: u32 = 0;
    const SRCCOPY: u32 = 0x00cc_0020;

    const ERROR_CLASS_ALREADY_EXISTS: i32 = 1410;

    #[repr(C)]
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

    // SAFETY: Every function below is a documented user32/gdi32/kernel32
    // C-ABI entry point. The declarations use Windows scalar widths and the
    // `system` calling convention; callers pass pointers to owned stack/heap
    // values that outlive each call.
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
            // SAFETY: The documented `TIMERPROC` ABI; the only call site
            // passes `None` and receives `WM_TIMER` messages instead.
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
        fn LoadIconW(instance: Hinstance, name: *const u16) -> Hicon;
        fn SetWindowTextW(window: Hwnd, text: *const u16) -> i32;
        fn ScreenToClient(window: Hwnd, point: *mut Point) -> i32;
        fn GetClientRect(window: Hwnd, rect: *mut Rect) -> i32;
        fn IsZoomed(window: Hwnd) -> i32;
        fn GetSystemMetrics(index: i32) -> i32;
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

    // SAFETY: `GetModuleHandleW` and `Global*` are documented kernel32 C-ABI
    // entry points for `CF_UNICODETEXT` clipboard transfers; owned handles are
    // unlocked and handed off or freed, and clipboard-owned handles are never freed.
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetModuleHandleW(name: *const u16) -> Hinstance;
        fn GlobalAlloc(flags: u32, bytes: usize) -> *mut c_void;
        fn GlobalSize(handle: *mut c_void) -> usize;
        fn GlobalLock(handle: *mut c_void) -> *mut c_void;
        fn GlobalUnlock(handle: *mut c_void) -> i32;
        fn GlobalFree(handle: *mut c_void) -> *mut c_void;
    }

    // SAFETY: `StretchDIBits` is a documented gdi32 C-ABI entry point; it
    // receives an owned BITMAPINFO and a pointer into the live canvas buffer.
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
        captured: bool,
    }

    /// Re-entrancy-safe wrapper stored in `GWLP_USERDATA`. Win32 APIs such as
    /// `DispatchMessageW`, `ShowWindow`, `SetWindowPos`, and `DestroyWindow`
    /// synchronously invoke `window_proc` on the same thread; wrapping the
    /// state in `RefCell` and dropping every borrow before calling back into
    /// Win32 guarantees there are never two live `&mut WindowState` references.
    struct WindowSlot {
        state: RefCell<WindowState>,
        panic: RefCell<Option<Box<dyn Any + Send>>>,
    }

    /// Run the message loop. Returns the first GDI/lifecycle error encountered
    /// by the window procedure, with context, or the final UI state on a clean
    /// close.
    pub(super) fn run(app: UiApp, width: u32, height: u32) -> io::Result<UiApp> {
        init_dpi();

        // Match X11: the requested size is the client area and is clamped to
        // the UI's scale-aware minimum before the window is created.
        let (min_width, min_height) = app.minimum_window_size();
        let requested_width = width.max(min_width).max(1);
        let requested_height = height.max(min_height).max(1);
        let width = i32::try_from(requested_width).map_err(|_| {
            io::Error::new(io::ErrorKind::InvalidInput, "window width is too large")
        })?;
        let height = i32::try_from(requested_height).map_err(|_| {
            io::Error::new(io::ErrorKind::InvalidInput, "window height is too large")
        })?;
        // X11 treats the requested size as the client area; make Win32 match so
        // a 1280x820 request yields a 1280x820 canvas and PPM on both systems.
        let (outer_width, outer_height) = outer_size(width, height);

        // SAFETY: A null module name requests the current executable's module;
        // the returned handle is process-lifetime and only used as an opaque
        // instance value.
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
        // SAFETY: `class` and `class_name` are owned, live stack/heap values
        // for the duration of the call; Windows copies the class name.
        let atom = unsafe { RegisterClassExW(&class) };
        if atom == 0 {
            let error = io::Error::last_os_error();
            if error.raw_os_error() != Some(ERROR_CLASS_ALREADY_EXISTS) {
                return Err(context_error("RegisterClassExW", error));
            }
        }

        let title = to_wide(&window_title(Some(&app.target_name())));
        // SAFETY: Class/title pointers refer to live NUL-terminated UTF-16
        // buffers; parent/menu/parameter are null as documented for a top-level
        // window; instance is the process module handle.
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

        let slot = WindowSlot {
            state: RefCell::new(WindowState {
                app,
                canvas: Canvas::new(requested_width, requested_height),
                error: None,
                captured: false,
            }),
            panic: RefCell::new(None),
        };
        // SAFETY: `slot` lives on this stack frame until after the message
        // loop and the final DestroyWindow; GWLP_USERDATA is an opaque pointer
        // slot owned by this window. It is cleared before `slot` drops.
        // SetWindowPos with SWP_FRAMECHANGED triggers WM_NCCALCSIZE so the
        // borderless custom chrome takes effect before the first show.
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
        // The window may have been created with the requested size before the
        // app was attached; forward the size explicitly so the first frame is
        // not clipped.
        {
            let mut state = slot.state.borrow_mut();
            let _ = state.app.handle(UiEvent::Resize {
                width: requested_width,
                height: requested_height,
            });
        }

        // SAFETY: hwnd is a live window created above; SW_SHOW is the
        // documented show command and UpdateWindow paints synchronously.
        unsafe {
            ShowWindow(hwnd, SW_SHOW);
            UpdateWindow(hwnd);
        }
        // Explorer starts a GUI-subsystem process without a console, so there
        // is no console window to hide or detach. A shell launch stays
        // attached to its console for diagnostics.

        // SAFETY: hwnd is live; a null timer callback requests WM_TIMER
        // messages on the owning thread.
        let timer = unsafe { SetTimer(hwnd, TIMER_ID, TIMER_MS, None) };
        if timer == 0 {
            clear_userdata(hwnd);
            // SAFETY: hwnd is live and owned by this function.
            unsafe {
                DestroyWindow(hwnd);
            }
            return Err(last_error("SetTimer"));
        }

        let stop = super::super::install_stop_flag();
        let result = message_loop(&slot, stop);

        // SAFETY: hwnd is live unless the window was already destroyed by
        // WM_CLOSE/WM_DESTROY; KillTimer tolerates a destroyed window.
        unsafe {
            KillTimer(hwnd, TIMER_ID);
        }
        clear_userdata(hwnd);
        // SAFETY: After clearing GWLP_USERDATA, the window procedure no longer
        // dereferences `slot`; DestroyWindow is only requested if the window
        // still exists.
        unsafe {
            if IsWindow(hwnd) != 0 {
                DestroyWindow(hwnd);
            }
        }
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
            // SAFETY: `message` is owned writable stack storage; a null window
            // filter retrieves messages for the whole thread.
            let result = unsafe { GetMessageW(&mut message, ptr::null_mut(), 0, 0) };
            if result == 0 {
                return Ok(());
            }
            if result == -1 {
                return Err(last_error("GetMessageW"));
            }
            // SAFETY: `message` was filled by GetMessageW and is valid for the
            // duration of these calls. No RefCell borrow is held here.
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
        // SAFETY: hwnd is a live (or just-destroyed) window handle; setting an
        // opaque pointer slot to zero cannot dereference anything.
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        }
    }

    fn init_dpi() {
        static DPI: OnceLock<()> = OnceLock::new();
        DPI.get_or_init(|| {
            // SAFETY: SetProcessDPIAware takes no arguments and only changes
            // the process DPI awareness; failure (already set) is harmless.
            unsafe {
                SetProcessDPIAware();
            }
        });
    }

    fn load_cursor(id: usize) -> Hcursor {
        // SAFETY: A null instance plus a system cursor resource id is the
        // documented way to load a predefined cursor; the returned handle is
        // shared and must not be destroyed.
        unsafe { LoadCursorW(ptr::null_mut(), id as *const u16) }
    }

    fn load_icon(id: usize) -> Hicon {
        // SAFETY: As with LoadCursorW, a system icon id with a null instance is
        // documented and returns a shared handle.
        unsafe { LoadIconW(ptr::null_mut(), id as *const u16) }
    }

    fn load_app_icon(instance: Hinstance) -> Hicon {
        // SAFETY: `instance` is the current module handle from GetModuleHandleW
        // and `APP_ICON_RESOURCE_ID` is an integer resource identifier
        // (MAKEINTRESOURCEW(1)); falls back to the system icon if absent.
        let icon = unsafe { LoadIconW(instance, APP_ICON_RESOURCE_ID as *const u16) };
        if icon.is_null() {
            load_icon(IDI_APPLICATION)
        } else {
            icon
        }
    }

    fn read_from_clipboard(hwnd: Hwnd) -> Option<String> {
        const CF_UNICODETEXT: u32 = 13;
        const MAX_CLIPBOARD_UNITS: usize = 2048; // 4096 bytes of UTF-16
        // SAFETY: `hwnd` is the live window handle owned by this thread. When
        // `OpenClipboard` succeeds, `CloseClipboard` runs unconditionally on
        // exit. `GetClipboardData` returns a clipboard-owned handle that we
        // never free; reads are strictly bounded by both `GlobalSize` and
        // `MAX_CLIPBOARD_UNITS`, and `GlobalUnlock` balances `GlobalLock`.
        unsafe {
            if OpenClipboard(hwnd) == 0 {
                return None;
            }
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
        let utf16: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
        let Some(byte_len) = utf16.len().checked_mul(std::mem::size_of::<u16>()) else {
            return;
        };
        // SAFETY: `hwnd` is the live window handle owned by this thread; if
        // OpenClipboard succeeds we close it on every exit path, and the
        // GlobalAlloc buffer is filled within `byte_len` bytes before handing
        // ownership to SetClipboardData (or freed if SetClipboardData fails).
        unsafe {
            if OpenClipboard(hwnd) == 0 {
                return;
            }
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
        let Some(cmd) = cmd else {
            return;
        };
        match cmd {
            WindowCommand::Minimize => {
                // SAFETY: `hwnd` is a live window owned by this thread; no
                // RefCell borrow is held across this re-entrant Win32 call.
                unsafe {
                    ShowWindow(hwnd, SW_MINIMIZE);
                }
            }
            WindowCommand::ToggleMaximize => {
                // SAFETY: `hwnd` is a live window owned by this thread; no
                // RefCell borrow is held across this re-entrant Win32 call.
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
                // SAFETY: `hwnd` is a live window owned by this thread; the new
                // size is a plain value and the flags keep position/z-order. No
                // RefCell borrow is held across these re-entrant Win32 calls.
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
        // SAFETY: GWLP_USERDATA is either null (during creation or after
        // cleanup) or the live stack pointer set in `run`; this only reads the
        // slot, never dereferences it.
        (unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) }) as *const WindowSlot
    }

    // SAFETY: This function is only used as a Win32 `WNDPROC` callback. It
    // receives the live window handle and message values from the OS on the
    // thread that created the window; it never escapes the OS boundary and
    // catches Rust panics before returning to Win32.
    unsafe extern "system" fn window_proc(
        hwnd: Hwnd,
        message: u32,
        wparam: usize,
        lparam: isize,
    ) -> isize {
        let slot_ptr = slot_from(hwnd);
        if slot_ptr.is_null() {
            // SAFETY: The window is live and this is the documented fallback
            // path for messages sent before the state pointer is installed.
            return unsafe { DefWindowProcW(hwnd, message, wparam, lparam) };
        }
        // SAFETY: `slot_ptr` points at the WindowSlot on `run`'s stack frame,
        // which outlives the message loop; messages are dispatched on the same
        // thread that created the window, and `WindowSlot` uses `RefCell` for
        // all interior mutation.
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
                // SAFETY: Thread-affine quit request so `run` can unwind
                // cleanly after tearing down the window.
                unsafe {
                    PostQuitMessage(0);
                }
                0
            }
        }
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
                    // SAFETY: When wParam is non-zero, Windows passes a
                    // writable `NCCALCSIZE_PARAMS` whose first field is the
                    // proposed client `Rect`. When maximized, inset by the
                    // OS frame thickness so content does not clip off-screen.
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
                // SAFETY: `hwnd` is live and `pt`/`client` are owned stack
                // structs valid for the duration of these Win32 calls.
                let zoomed = unsafe {
                    ScreenToClient(hwnd, &mut pt);
                    GetClientRect(hwnd, &mut client);
                    IsZoomed(hwnd) != 0
                };
                if !zoomed {
                    let border = 6;
                    let left = pt.x < border;
                    let right = pt.x >= client.right - border;
                    let top = pt.y < border;
                    let bottom = pt.y >= client.bottom - border;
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
                // A minimized window reports 0x0; keep the last real size so
                // closing while minimized does not save the minimum size.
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
                    state.captured = false;
                    state.app.handle(UiEvent::Focus(false))
                });
                if redraw {
                    invalidate(hwnd);
                }
                0
            }
            WM_CAPTURECHANGED => {
                let redraw = slot.state.try_borrow_mut().is_ok_and(|mut state| {
                    if state.captured {
                        state.captured = false;
                        state.app.handle(UiEvent::MouseUp {
                            x: -1,
                            y: -1,
                            button: MouseButton::Left,
                        })
                    } else {
                        false
                    }
                });
                if redraw {
                    invalidate(hwnd);
                }
                0
            }
            WM_TIMER => {
                if wparam == TIMER_ID {
                    let (redraw, wants_quit) = {
                        let Ok(mut state) = slot.state.try_borrow_mut() else {
                            return 0;
                        };
                        let redraw = state.app.update() || state.app.needs_redraw();
                        // Service the screenshot/auto-exit deadline even when a
                        // minimized window never receives WM_PAINT.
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
                        // SAFETY: PostQuitMessage is thread-affine and this is
                        // the window's owning thread.
                        unsafe {
                            PostQuitMessage(0);
                        }
                    }
                }
                0
            }
            WM_MOUSEMOVE => {
                let redraw = slot.state.try_borrow_mut().is_ok_and(|mut state| {
                    state.app.handle(UiEvent::MouseMove {
                        x: x_from_lparam(lparam),
                        y: y_from_lparam(lparam),
                    })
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
                // SAFETY: `hwnd` is live and `pt` is an owned stack struct
                // valid for the duration of the call.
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
                let redraw = slot.state.try_borrow_mut().is_ok_and(|mut state| {
                    state.captured = true;
                    state.app.handle(UiEvent::MouseDown {
                        x: x_from_lparam(lparam),
                        y: y_from_lparam(lparam),
                        button: MouseButton::Left,
                    })
                });
                // SAFETY: `hwnd` is a live window owned by this thread;
                // capturing ensures a drag released outside the window still
                // delivers WM_LBUTTONUP (or WM_CAPTURECHANGED).
                unsafe {
                    SetCapture(hwnd);
                }
                if redraw {
                    invalidate(hwnd);
                }
                apply_window_command(hwnd, slot);
                0
            }
            WM_LBUTTONUP => {
                let (was_captured, redraw) = slot
                    .state
                    .try_borrow_mut()
                    .map(|mut state| {
                        let was_captured = state.captured;
                        state.captured = false;
                        let redraw = state.app.handle(UiEvent::MouseUp {
                            x: x_from_lparam(lparam),
                            y: y_from_lparam(lparam),
                            button: MouseButton::Left,
                        });
                        (was_captured, redraw)
                    })
                    .unwrap_or((false, false));
                if was_captured {
                    // SAFETY: Releases capture previously acquired by this
                    // thread on WM_LBUTTONDOWN.
                    unsafe {
                        ReleaseCapture();
                    }
                }
                if redraw {
                    invalidate(hwnd);
                }
                0
            }
            WM_RBUTTONDOWN => {
                let redraw = slot.state.try_borrow_mut().is_ok_and(|mut state| {
                    state.captured = true;
                    state.app.handle(UiEvent::MouseDown {
                        x: x_from_lparam(lparam),
                        y: y_from_lparam(lparam),
                        button: MouseButton::Right,
                    })
                });
                // SAFETY: `hwnd` is a live window owned by this thread;
                // capturing ensures a right-drag released outside the window
                // still delivers WM_RBUTTONUP (or WM_CAPTURECHANGED).
                unsafe {
                    SetCapture(hwnd);
                }
                if redraw {
                    invalidate(hwnd);
                }
                apply_window_command(hwnd, slot);
                0
            }
            WM_RBUTTONUP => {
                let (was_captured, redraw) = slot
                    .state
                    .try_borrow_mut()
                    .map(|mut state| {
                        let was_captured = state.captured;
                        state.captured = false;
                        let redraw = state.app.handle(UiEvent::MouseUp {
                            x: x_from_lparam(lparam),
                            y: y_from_lparam(lparam),
                            button: MouseButton::Right,
                        });
                        (was_captured, redraw)
                    })
                    .unwrap_or((false, false));
                if was_captured {
                    // SAFETY: Releases capture previously acquired by this
                    // thread on WM_RBUTTONDOWN.
                    unsafe {
                        ReleaseCapture();
                    }
                }
                if redraw {
                    invalidate(hwnd);
                }
                0
            }
            WM_MOUSEWHEEL => {
                let mut point = Point {
                    x: x_from_lparam(lparam),
                    y: y_from_lparam(lparam),
                };
                // SAFETY: hwnd is live and `point` is owned writable storage;
                // WM_MOUSEWHEEL coordinates are screen coordinates that must be
                // converted to client coordinates for the UI.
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
                // SAFETY: `GetKeyState` reads the calling thread's message-queue
                // key state for documented virtual-key constants.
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
                            // SAFETY: Thread-affine quit request from the owning
                            // window thread.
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
                        // SAFETY: Thread-affine quit request from the owning
                        // window thread.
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
                        // SAFETY: Windows passes a writable MINMAXINFO pointer
                        // for this message; the null check above guards the
                        // cast, and the pointer is valid for the duration of
                        // the call.
                        let info = unsafe { &mut *(lparam as *mut MinMaxInfo) };
                        // The UI owns the scale-aware minimum (900x600 at 1x,
                        // 1280x820 at 2x); Win32 only converts the client size
                        // to the outer window rectangle.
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
                // SAFETY: hwnd is live and owned by this thread; DestroyWindow
                // sends WM_DESTROY, which posts the quit message. No RefCell
                // borrow is held across DestroyWindow.
                unsafe {
                    DestroyWindow(hwnd);
                }
                0
            }
            WM_DESTROY => {
                // SAFETY: Thread-affine quit notification from the owning
                // window thread.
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

    /// Apply a pending active-tab title change. The UI only marks the title
    /// dirty when tabs are added, switched, or closed, so this does not
    /// allocate on data-only frames.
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
        let title = to_wide(&window_title(Some(&target)));
        // SAFETY: hwnd is the live window and `title` is an owned,
        // NUL-terminated UTF-16 buffer that outlives this call.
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
        // SAFETY: hwnd is live and `paint` is owned writable storage.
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
            // SAFETY: Thread-affine quit request from the owning thread.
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
                // Negative height selects a top-down DIB, matching the canvas
                // row order.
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
        // SAFETY: `hdc` comes from BeginPaint; `info` is a live BITMAPINFO and
        // `canvas.pixels()` points at `width * height` initialized u32 pixels
        // that stay owned by the canvas for the whole call. The 32-bpp BI_RGB
        // layout matches 0x00RRGGBB words in little-endian memory (BGRA bytes).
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
        // SAFETY: hwnd is live; a null rectangle means the whole client area.
        unsafe {
            InvalidateRect(hwnd, ptr::null(), 0);
        }
    }

    /// Borderless custom chrome uses the full window rectangle as client area.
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

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use crate::model::{MonitorSource, Snapshot, ViewData};
    use crate::ui::{ThemeChoice, UiOptions};

    use super::*;

    struct EmptySource;

    impl MonitorSource for EmptySource {
        fn snapshot(&self) -> Snapshot {
            Snapshot::empty()
        }

        fn view(&self, t0_ms: u64, t1_ms: u64, width: u32) -> ViewData {
            ViewData::empty(t0_ms, t1_ms, width)
        }

        fn generation(&self) -> u64 {
            0
        }

        fn set_paused(&self, _paused: bool) {}

        fn set_interval(&self, _interval_ms: u64) -> Result<(), String> {
            Ok(())
        }

        fn stop(&self) {}
    }

    fn app_at_scale(scale: u32) -> UiApp {
        UiApp::new(
            Arc::new(EmptySource),
            UiOptions {
                theme: ThemeChoice::Dark,
                lang: crate::i18n::Lang::En,
                scale,
                screenshot: None,
                exit_after: None,
                ..UiOptions::default()
            },
        )
    }

    #[test]
    fn virtual_keys_map_non_printable_controls_to_ui_keys() {
        let cases = [
            (0x1b, Key::Escape),
            (0x20, Key::Space),
            (0x25, Key::Left),
            (0x26, Key::Up),
            (0x27, Key::Right),
            (0x28, Key::Down),
            (0x70, Key::F1),
            (0x0d, Key::Enter),
            (0x09, Key::Tab),
            (0x08, Key::Backspace),
            (0x2e, Key::Delete),
        ];
        for (vk, expected) in cases {
            assert_eq!(vk_to_key(vk), Some(expected), "VK {vk:#x}");
        }
        // Printable keys and keypad plus/minus are delivered by WM_CHAR
        // instead, so WM_KEYDOWN must not duplicate them. Space is handled on
        // WM_KEYDOWN only and is therefore excluded from WM_CHAR below.
        for vk in [0x41, 0x5a, 0x30, 0x39, 0x60, 0x69, 0x6b, 0xbb, 0x6d, 0xbd] {
            assert_eq!(vk_to_key(vk), None, "printable VK {vk:#x} must be None");
        }
        assert_eq!(vk_to_key(0x71), None);
        assert_eq!(vk_to_key(0x00), None);
    }

    #[test]
    fn modifier_shortcuts_map_clipboard_and_ignore_altgr() {
        assert_eq!(
            vk_to_action(0x56, true, false, false),
            Some(KeyAction::Paste)
        );
        assert_eq!(
            vk_to_action(0x56, true, true, false),
            Some(KeyAction::Paste)
        );
        assert_eq!(
            vk_to_action(0x2d, false, true, false),
            Some(KeyAction::Paste)
        );
        assert_eq!(
            vk_to_action(0x43, true, false, false),
            Some(KeyAction::Key(Key::Copy))
        );
        assert_eq!(
            vk_to_action(0x43, true, true, false),
            Some(KeyAction::Key(Key::Copy))
        );
        assert_eq!(
            vk_to_action(0x2d, true, false, false),
            Some(KeyAction::Key(Key::Copy))
        );
        assert_eq!(
            vk_to_action(0x58, true, false, false),
            Some(KeyAction::Key(Key::Cut))
        );
        assert_eq!(
            vk_to_action(0x2e, false, true, false),
            Some(KeyAction::Key(Key::Cut))
        );
        assert_eq!(
            vk_to_action(0x41, true, false, false),
            Some(KeyAction::Key(Key::SelectAll))
        );
        // AltGr on Windows reports Ctrl+Alt; never hijack it as a shortcut.
        assert_eq!(vk_to_action(0x43, true, false, true), None);
        assert_eq!(vk_to_action(0x56, true, false, true), None);
        // Unmapped Ctrl+key combinations must not fall through to normal keys.
        assert_eq!(vk_to_action(0x20, true, false, false), None);
        assert_eq!(vk_to_action(0x57, true, false, false), None);
        // Plain navigation/control keys still map normally.
        assert_eq!(
            vk_to_action(0x08, false, false, false),
            Some(KeyAction::Key(Key::Backspace))
        );
    }

    #[test]
    fn wm_char_maps_only_printable_ascii_except_space() {
        assert_eq!(char_from_wparam(0x20), None, "space is WM_KEYDOWN only");
        assert_eq!(char_from_wparam(0x21), Some(Key::Char('!')));
        assert_eq!(char_from_wparam(0x41), Some(Key::Char('A')));
        assert_eq!(char_from_wparam(0x61), Some(Key::Char('a')));
        assert_eq!(char_from_wparam(0x31), Some(Key::Char('1')));
        assert_eq!(char_from_wparam(0x2b), Some(Key::Char('+')));
        assert_eq!(char_from_wparam(0x7e), Some(Key::Char('~')));
        for code in [0x00, 0x08, 0x09, 0x0d, 0x1b, 0x7f, 0x100] {
            assert_eq!(char_from_wparam(code), None, "WM_CHAR {code:#x}");
        }
    }

    #[test]
    fn message_coordinates_sign_extend() {
        let lparam = ((7_u32 << 16) | 0xFFFB) as isize;
        assert_eq!(x_from_lparam(lparam), -5);
        assert_eq!(y_from_lparam(lparam), 7);
        assert_eq!(x_from_lparam(-1), -1);
        assert_eq!(y_from_lparam(-1), -1);
    }

    #[test]
    fn client_size_is_unsigned_and_packed() {
        let lparam = ((600_u32 << 16) | 900) as isize;
        assert_eq!(client_size_from_lparam(lparam), (900, 600));
        assert_eq!(client_size_from_lparam(0), (0, 0));
        assert_eq!(client_size_from_lparam(-1), (0xffff, 0xffff));
    }

    #[test]
    fn minmax_uses_the_ui_scale_aware_minimum() {
        // `WM_GETMINMAXINFO` must not multiply fixed constants by the UI scale:
        // 2x is 1280x900 (1280x820 of content plus the 80px tab strip).
        assert_eq!(
            minimum_track_size(app_at_scale(1).minimum_window_size()),
            (900, 640)
        );
        assert_eq!(
            minimum_track_size(app_at_scale(2).minimum_window_size()),
            (1280, 900)
        );
        // Wider than a C int is saturated, never wrapped negative.
        assert_eq!(
            minimum_track_size((u32::MAX, u32::MAX)),
            (i32::MAX, i32::MAX)
        );
    }

    #[test]
    fn wheel_delta_is_signed() {
        assert_eq!(wheel_delta(120_usize << 16), 120);
        assert_eq!(wheel_delta((0xFF88_u32 as usize) << 16), -120);
        assert_eq!(wheel_delta(0), 0);
    }

    #[test]
    fn wide_strings_are_nul_terminated() {
        let wide = to_wide("MTRgraph");
        assert_eq!(wide.last(), Some(&0));
        assert_eq!(wide.len(), 9);
        let empty = to_wide("");
        assert_eq!(empty, vec![0]);
    }

    #[test]
    fn window_titles_include_an_ascii_safe_target() {
        assert_eq!(window_title(None), "MTRgraph");
        assert_eq!(window_title(Some("")), "MTRgraph");
        assert_eq!(
            window_title(Some("example.com")),
            "MTRgraph \u{2014} example.com"
        );
        assert_eq!(
            window_title(Some("bad\u{0007}\u{00e9}name")),
            "MTRgraph \u{2014} bad??name"
        );
        let long = "a".repeat(200);
        let title = window_title(Some(&long));
        assert!(title.chars().count() <= "MTRgraph \u{2014} ".chars().count() + 80);
        assert!(title.is_ascii() || title.contains('\u{2014}'));
    }
}
