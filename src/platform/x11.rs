//! X11 window and software-blit backend.
//!
//! # Safety
//!
//! This module is on the crate's `unsafe` allowlist (see `PURPOSE.md` §9).
//! Every Xlib entry point is resolved from `libX11.so.6` with `dlsym` and
//! stored with its documented C signature; all pointers refer to stack
//! values, to the `Display`/window/GC/cursor handles created in [`run`], or to
//! the canvas pixel vector, which outlives the `XImage` that borrows it. Event
//! buffers are fixed-size and every event cast is guarded by the Xlib event
//! type. No Xlib-owned pointer escapes the module.
//!
//! `libX11` is opened with `dlopen` only when [`run`] starts a GUI; headless
//! and `--stdio-ui` runs never load X11.

#![allow(unsafe_code)]

use std::ffi::{CStr, CString, c_char, c_int, c_long, c_uint, c_ulong, c_void};
use std::io;
use std::ptr;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::platform::common::x11_keys::{encode_latin1_bounded, keysym_to_action};
use crate::platform::common::{
    KeyAction, MAX_CLIPBOARD_BYTES, adaptive_poll_ms, clamped_client_size, copy_rect_pixels,
    dirty_bounds, window_title,
};
use crate::ui::canvas::Canvas;
use crate::ui::{CursorShape, MouseButton, UiApp, UiEvent, WindowCommand};

#[repr(C)]
#[allow(dead_code)]
struct Display {
    _private: [u8; 0],
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct XAspect {
    x: c_int,
    y: c_int,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct XSizeHints {
    flags: c_long,
    x: c_int,
    y: c_int,
    width: c_int,
    height: c_int,
    min_width: c_int,
    min_height: c_int,
    max_width: c_int,
    max_height: c_int,
    width_inc: c_int,
    height_inc: c_int,
    min_aspect: XAspect,
    max_aspect: XAspect,
    base_width: c_int,
    base_height: c_int,
    win_gravity: c_int,
}

#[repr(C)]
#[allow(dead_code)]
struct Visual {
    ext_data: *mut c_void,
    visualid: c_ulong,
    visual_class: c_int,
    red_mask: c_ulong,
    green_mask: c_ulong,
    blue_mask: c_ulong,
    bits_per_rgb: c_int,
    map_entries: c_int,
}

#[repr(C)]
#[allow(dead_code)]
struct XImage {
    width: c_int,
    height: c_int,
    xoffset: c_int,
    format: c_int,
    data: *mut c_char,
    byte_order: c_int,
    bitmap_unit: c_int,
    bitmap_bit_order: c_int,
    bitmap_pad: c_int,
    depth: c_int,
    bytes_per_line: c_int,
    bits_per_pixel: c_int,
    red_mask: c_ulong,
    green_mask: c_ulong,
    blue_mask: c_ulong,
    obdata: *mut c_void,
    functions: [usize; 6],
}

#[repr(C, align(8))]
struct XEvent {
    bytes: [u8; 192],
}

#[repr(C)]
#[allow(dead_code)]
struct XKeyEvent {
    event_type: c_int,
    serial: c_ulong,
    send_event: c_int,
    display: *mut Display,
    window: c_ulong,
    root: c_ulong,
    subwindow: c_ulong,
    time: c_ulong,
    x: c_int,
    y: c_int,
    x_root: c_int,
    y_root: c_int,
    state: c_uint,
    keycode: c_uint,
    same_screen: c_int,
}

#[repr(C)]
#[allow(dead_code)]
struct XButtonEvent {
    event_type: c_int,
    serial: c_ulong,
    send_event: c_int,
    display: *mut Display,
    window: c_ulong,
    root: c_ulong,
    subwindow: c_ulong,
    time: c_ulong,
    x: c_int,
    y: c_int,
    x_root: c_int,
    y_root: c_int,
    state: c_uint,
    button: c_uint,
    same_screen: c_int,
}

#[repr(C)]
#[allow(dead_code)]
struct XMotionEvent {
    event_type: c_int,
    serial: c_ulong,
    send_event: c_int,
    display: *mut Display,
    window: c_ulong,
    root: c_ulong,
    subwindow: c_ulong,
    time: c_ulong,
    x: c_int,
    y: c_int,
    x_root: c_int,
    y_root: c_int,
    state: c_uint,
    is_hint: c_char,
    same_screen: c_int,
}

#[repr(C)]
#[allow(dead_code)]
struct XFocusChangeEvent {
    event_type: c_int,
    serial: c_ulong,
    send_event: c_int,
    display: *mut Display,
    window: c_ulong,
    mode: c_int,
    detail: c_int,
}

#[repr(C)]
#[allow(dead_code)]
struct XConfigureEvent {
    event_type: c_int,
    serial: c_ulong,
    send_event: c_int,
    display: *mut Display,
    event: c_ulong,
    window: c_ulong,
    x: c_int,
    y: c_int,
    width: c_int,
    height: c_int,
    border_width: c_int,
    above: c_ulong,
    override_redirect: c_int,
}

#[repr(C)]
#[allow(dead_code)]
struct XClientMessageEvent {
    event_type: c_int,
    serial: c_ulong,
    send_event: c_int,
    display: *mut Display,
    window: c_ulong,
    message_type: c_ulong,
    format: c_int,
    data: [c_long; 5],
}

#[repr(C)]
#[allow(dead_code)]
struct XDestroyWindowEvent {
    event_type: c_int,
    serial: c_ulong,
    send_event: c_int,
    display: *mut Display,
    event: c_ulong,
    window: c_ulong,
}

#[repr(C)]
#[allow(dead_code)]
struct XSelectionClearEvent {
    event_type: c_int,
    serial: c_ulong,
    send_event: c_int,
    display: *mut Display,
    window: c_ulong,
    selection: c_ulong,
    time: c_ulong,
}

#[repr(C)]
#[allow(dead_code)]
struct XSelectionRequestEvent {
    event_type: c_int,
    serial: c_ulong,
    send_event: c_int,
    display: *mut Display,
    owner: c_ulong,
    requestor: c_ulong,
    selection: c_ulong,
    target: c_ulong,
    property: c_ulong,
    time: c_ulong,
}

#[repr(C)]
#[allow(dead_code)]
struct XSelectionEvent {
    event_type: c_int,
    serial: c_ulong,
    send_event: c_int,
    display: *mut Display,
    requestor: c_ulong,
    selection: c_ulong,
    target: c_ulong,
    property: c_ulong,
    time: c_ulong,
}

#[repr(C)]
#[allow(dead_code)]
struct XErrorEvent {
    event_type: c_int,
    display: *mut Display,
    resource_id: c_ulong,
    serial: c_ulong,
    error_code: u8,
    request_code: u8,
    minor_code: u8,
}

static LAST_X_ERROR: AtomicU64 = AtomicU64::new(0);

const BAD_WINDOW: u64 = 3;
const BAD_MATCH: u64 = 8;
const BAD_DRAWABLE: u64 = 9;

// SAFETY: Installed via XSetErrorHandler; only reads `event.error_code`, never
// allocates or unwinds, and returns 0 as required by Xlib.
unsafe extern "C" fn record_x_error(_display: *mut Display, event: *mut XErrorEvent) -> c_int {
    // SAFETY: Xlib passes a live XErrorEvent for the duration of the callback.
    let code = unsafe { event.as_ref() }.map_or(0, |event| u64::from(event.error_code));
    LAST_X_ERROR.store(code, Ordering::Relaxed);
    0
}

// SAFETY: Documented POSIX/glibc dynamic-loader entry points.
unsafe extern "C" {
    fn dlopen(filename: *const c_char, flags: c_int) -> *mut c_void;
    fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
    fn dlclose(handle: *mut c_void) -> c_int;
    fn dlerror() -> *mut c_char;
}

const RTLD_NOW: c_int = 2;
const RTLD_LOCAL: c_int = 0;
const LIBX11: &[u8] = b"libX11.so.6\0";

// SAFETY: Declares Xlib's `XErrorHandler` callback ABI.
type ErrorHandlerFn = unsafe extern "C" fn(*mut Display, *mut XErrorEvent) -> c_int;

/// Generate the `Xlib` function table and `dlopen`/`dlsym` loader from one
/// authoritative symbol list (no duplicate typedefs or field initializers).
macro_rules! define_xlib {
    ($($field:ident => $sym:literal : fn($($arg:ty),* $(,)?) -> $ret:ty),* $(,)?) => {
        struct Xlib {
            handle: *mut c_void,
            $(
                // SAFETY: Documented libX11 C prototype; calls carry their own SAFETY comments.
                $field: unsafe extern "C" fn($($arg),*) -> $ret,
            )*
        }

        impl Xlib {
            fn load() -> io::Result<Self> {
                Self::load_library(LIBX11, "libX11.so.6")
            }

            fn load_library(library: &[u8], library_name: &str) -> io::Result<Self> {
                // SAFETY: `library` is NUL-terminated; `handle` is closed once on error or Drop.
                let handle = unsafe { dlopen(library.as_ptr().cast(), RTLD_NOW | RTLD_LOCAL) };
                if handle.is_null() {
                    return Err(io::Error::new(
                        io::ErrorKind::NotFound,
                        format!(
                            "GUI mode needs {library_name}, which could not be loaded: {}. \
                             Install the X11 client library, or run with --headless, \
                             which does not need X11.",
                            dl_error_message()
                        ),
                    ));
                }
                $(
                    let $field = {
                        let name = concat!($sym, "\0");
                        // SAFETY: `handle` is live from `dlopen` and `name` is NUL-terminated.
                        let raw = unsafe { dlsym(handle, name.as_ptr().cast()) };
                        if raw.is_null() {
                            let error = missing_symbol($sym);
                            // SAFETY: Release `handle` on the missing-symbol error path.
                            unsafe { dlclose(handle); }
                            return Err(error);
                        }
                        // SAFETY: libX11 exports `$sym` with this exact C signature;
                        // function and data pointers share representation on Linux.
                        unsafe {
                            std::mem::transmute::<*mut c_void, unsafe extern "C" fn($($arg),*) -> $ret>(raw)
                        }
                    };
                )*
                Ok(Self { handle, $($field,)* })
            }
        }
    };
}

define_xlib! {
    open_display        => "XOpenDisplay"        : fn(*const c_char) -> *mut Display,
    close_display       => "XCloseDisplay"       : fn(*mut Display) -> c_int,
    default_screen      => "XDefaultScreen"      : fn(*mut Display) -> c_int,
    root_window         => "XRootWindow"         : fn(*mut Display, c_int) -> c_ulong,
    default_visual      => "XDefaultVisual"      : fn(*mut Display, c_int) -> *mut Visual,
    default_depth       => "XDefaultDepth"       : fn(*mut Display, c_int) -> c_int,
    create_simple_window => "XCreateSimpleWindow" : fn(*mut Display, c_ulong, c_int, c_int, c_uint, c_uint, c_uint, c_ulong, c_ulong) -> c_ulong,
    store_name          => "XStoreName"          : fn(*mut Display, c_ulong, *const c_char) -> c_int,
    select_input        => "XSelectInput"        : fn(*mut Display, c_ulong, c_long) -> c_int,
    set_wm_normal_hints => "XSetWMNormalHints"   : fn(*mut Display, c_ulong, *mut XSizeHints) -> (),
    map_window          => "XMapWindow"          : fn(*mut Display, c_ulong) -> c_int,
    resize_window       => "XResizeWindow"       : fn(*mut Display, c_ulong, c_uint, c_uint) -> c_int,
    set_input_focus     => "XSetInputFocus"      : fn(*mut Display, c_ulong, c_int, c_ulong) -> c_int,
    iconify_window      => "XIconifyWindow"      : fn(*mut Display, c_ulong, c_int) -> c_int,
    destroy_window      => "XDestroyWindow"      : fn(*mut Display, c_ulong) -> c_int,
    intern_atom         => "XInternAtom"         : fn(*mut Display, *const c_char, c_int) -> c_ulong,
    set_wm_protocols    => "XSetWMProtocols"     : fn(*mut Display, c_ulong, *mut c_ulong, c_int) -> c_int,
    create_gc           => "XCreateGC"           : fn(*mut Display, c_ulong, c_ulong, *mut c_void) -> *mut c_void,
    free_gc             => "XFreeGC"             : fn(*mut Display, *mut c_void) -> c_int,
    create_image        => "XCreateImage"        : fn(*mut Display, *mut Visual, c_uint, c_int, c_int, *mut c_char, c_uint, c_uint, c_int, c_int) -> *mut XImage,
    init_image          => "XInitImage"          : fn(*mut XImage) -> c_int,
    destroy_image       => "XDestroyImage"       : fn(*mut XImage) -> c_int,
    put_image           => "XPutImage"           : fn(*mut Display, c_ulong, *mut c_void, *mut XImage, c_int, c_int, c_int, c_int, c_uint, c_uint) -> c_int,
    pending             => "XPending"            : fn(*mut Display) -> c_int,
    next_event          => "XNextEvent"          : fn(*mut Display, *mut XEvent) -> c_int,
    connection_number   => "XConnectionNumber"   : fn(*mut Display) -> c_int,
    lookup_string       => "XLookupString"       : fn(*mut XKeyEvent, *mut c_char, c_int, *mut c_ulong, *mut c_void) -> c_int,
    flush               => "XFlush"              : fn(*mut Display) -> c_int,
    set_error_handler   => "XSetErrorHandler"    : fn(Option<ErrorHandlerFn>) -> Option<ErrorHandlerFn>,
    set_selection_owner => "XSetSelectionOwner"  : fn(*mut Display, c_ulong, c_ulong, c_ulong) -> c_int,
    get_selection_owner => "XGetSelectionOwner"  : fn(*mut Display, c_ulong) -> c_ulong,
    convert_selection   => "XConvertSelection"   : fn(*mut Display, c_ulong, c_ulong, c_ulong, c_ulong, c_ulong) -> c_int,
    get_window_property => "XGetWindowProperty"  : fn(*mut Display, c_ulong, c_ulong, c_long, c_long, c_int, c_ulong, *mut c_ulong, *mut c_int, *mut c_ulong, *mut c_ulong, *mut *mut u8) -> c_int,
    free                => "XFree"               : fn(*mut c_void) -> c_int,
    change_property     => "XChangeProperty"     : fn(*mut Display, c_ulong, c_ulong, c_ulong, c_int, c_int, *const u8, c_int) -> c_int,
    send_event          => "XSendEvent"          : fn(*mut Display, c_ulong, c_int, c_long, *mut XEvent) -> c_int,
    create_font_cursor  => "XCreateFontCursor"   : fn(*mut Display, c_uint) -> c_ulong,
    define_cursor       => "XDefineCursor"       : fn(*mut Display, c_ulong, c_ulong) -> c_int,
    free_cursor         => "XFreeCursor"         : fn(*mut Display, c_ulong) -> c_int,
}

impl Drop for Xlib {
    fn drop(&mut self) {
        if self.handle.is_null() {
            return;
        }
        // SAFETY: `handle` came from `dlopen` and every display borrowed from
        // this table has already dropped.
        unsafe {
            dlclose(self.handle);
        }
    }
}

fn dl_error_message() -> String {
    // SAFETY: `dlerror` returns null or a NUL-terminated loader error string.
    let message = unsafe { dlerror() };
    if message.is_null() {
        return "unknown dynamic-loader error".to_string();
    }
    // SAFETY: Checked non-null and immediately copied.
    unsafe { CStr::from_ptr(message) }
        .to_string_lossy()
        .into_owned()
}

fn missing_symbol(name: &str) -> io::Error {
    io::Error::new(
        io::ErrorKind::NotFound,
        format!(
            "libX11.so.6 is missing the required symbol {name} ({}); \
             MTRgraph needs a complete Xlib build",
            dl_error_message()
        ),
    )
}

// SAFETY: POSIX `poll` C-ABI function with standard `struct pollfd`.
#[link(name = "c")]
unsafe extern "C" {
    fn poll(fds: *mut PollFd, count: c_ulong, timeout: c_int) -> c_int;
}

#[repr(C)]
struct PollFd {
    fd: c_int,
    events: std::ffi::c_short,
    revents: std::ffi::c_short,
}

const POLLIN: std::ffi::c_short = 0x0001;
const POLLERR: std::ffi::c_short = 0x0008;
const POLLHUP: std::ffi::c_short = 0x0010;
const POLLNVAL: std::ffi::c_short = 0x0020;

const KEY_PRESS: c_int = 2;
const BUTTON_PRESS: c_int = 4;
const BUTTON_RELEASE: c_int = 5;
const MOTION_NOTIFY: c_int = 6;
const LEAVE_NOTIFY: c_int = 8;
const FOCUS_IN: c_int = 9;
const FOCUS_OUT: c_int = 10;
const EXPOSE: c_int = 12;
const DESTROY_NOTIFY: c_int = 17;
const MAP_NOTIFY: c_int = 19;
const CONFIGURE_NOTIFY: c_int = 22;
const SELECTION_CLEAR: c_int = 29;
const SELECTION_REQUEST: c_int = 30;
const SELECTION_NOTIFY: c_int = 31;
const CLIENT_MESSAGE: c_int = 33;

const KEY_PRESS_MASK: c_long = 1 << 0;
const BUTTON_PRESS_MASK: c_long = 1 << 2;
const BUTTON_RELEASE_MASK: c_long = 1 << 3;
const LEAVE_WINDOW_MASK: c_long = 1 << 5;
const POINTER_MOTION_MASK: c_long = 1 << 6;
const EXPOSURE_MASK: c_long = 1 << 15;
const STRUCTURE_NOTIFY_MASK: c_long = 1 << 17;
const SUBSTRUCTURE_REDIRECT_MASK: c_long = 1 << 20;
const SUBSTRUCTURE_NOTIFY_MASK: c_long = 1 << 19;
const FOCUS_CHANGE_MASK: c_long = 1 << 21;

const XA_ATOM: c_ulong = 4;
const XA_STRING: c_ulong = 31;
const XA_WM_CLASS: c_ulong = 67;
const PROP_MODE_REPLACE: c_int = 0;

const ZPIXMAP: c_int = 2;
const TRUE_COLOR: c_int = 4;
const PMIN_SIZE: c_long = 1 << 4;
const REVERT_TO_PARENT: c_int = 2;
const CURRENT_TIME: c_ulong = 0;
const LSB_FIRST: c_int = 0;
const MSB_FIRST: c_int = 1;
const NOTIFY_NORMAL: c_int = 0;

#[derive(Clone, Copy, Debug)]
struct XAtoms {
    wm_protocols: c_ulong,
    wm_delete: c_ulong,
    net_wm_name: c_ulong,
    net_wm_state: c_ulong,
    net_wm_state_max_h: c_ulong,
    net_wm_state_max_v: c_ulong,
    clipboard: c_ulong,
    utf8: c_ulong,
    targets: c_ulong,
    paste_prop: c_ulong,
    incr: c_ulong,
}

fn minimum_size_hints(width: u32, height: u32) -> XSizeHints {
    XSizeHints {
        flags: PMIN_SIZE,
        min_width: c_int::try_from(width).unwrap_or(c_int::MAX),
        min_height: c_int::try_from(height).unwrap_or(c_int::MAX),
        ..XSizeHints::default()
    }
}

fn cursor_shape_to_font_id(shape: CursorShape) -> (usize, c_uint) {
    match shape {
        CursorShape::Default => (0, 68),   // XC_left_ptr
        CursorShape::Pointer => (1, 60),   // XC_hand2
        CursorShape::Text => (2, 152),     // XC_xterm
        CursorShape::ResizeEw => (3, 108), // XC_sb_h_double_arrow
        CursorShape::ResizeNs => (4, 116), // XC_sb_v_double_arrow
        CursorShape::ResizeAll => (5, 52), // XC_fleur
        CursorShape::Crosshair => (6, 34), // XC_crosshair
        CursorShape::Grabbing => (7, 58),  // XC_hand1
    }
}

struct CursorCache<'a> {
    xlib: &'a Xlib,
    display: *mut Display,
    handles: [c_ulong; 8],
    current: CursorShape,
}

impl<'a> CursorCache<'a> {
    fn new(xlib: &'a Xlib, display: *mut Display) -> Self {
        Self {
            xlib,
            display,
            handles: [0; 8],
            current: CursorShape::Default,
        }
    }

    fn apply(&mut self, window: c_ulong, shape: CursorShape) {
        if shape == self.current {
            return;
        }
        let (slot, glyph) = cursor_shape_to_font_id(shape);
        let mut cursor = self.handles[slot];
        if cursor == 0 {
            // SAFETY: `display` is live and `glyph` is a standard X11 cursorfont id.
            cursor = unsafe { (self.xlib.create_font_cursor)(self.display, glyph) };
            self.handles[slot] = cursor;
        }
        if cursor != 0 {
            // SAFETY: `display`, `window`, and `cursor` are live X11 handles.
            unsafe {
                (self.xlib.define_cursor)(self.display, window, cursor);
            }
            self.current = shape;
        }
    }
}

impl Drop for CursorCache<'_> {
    fn drop(&mut self) {
        if self.display.is_null() {
            return;
        }
        for cursor in self.handles {
            if cursor != 0 {
                // SAFETY: `cursor` was created on `self.display` via XCreateFontCursor.
                unsafe {
                    (self.xlib.free_cursor)(self.display, cursor);
                }
            }
        }
    }
}

fn set_window_title(
    xlib: &Xlib,
    display: *mut Display,
    window: c_ulong,
    atoms: XAtoms,
    target: &str,
) {
    let ascii = window_title(Some(target), " - ");
    if let Ok(title) = CString::new(ascii) {
        // SAFETY: `display` and `window` are live; `title` is NUL-terminated.
        unsafe {
            (xlib.store_name)(display, window, title.as_ptr());
        }
    }
    if atoms.net_wm_name != 0 && atoms.utf8 != 0 {
        let utf8_title = window_title(Some(target), " \u{2014} ");
        let bytes = utf8_title.as_bytes();
        // SAFETY: `display` and `window` are live; `bytes` lives for the call.
        unsafe {
            (xlib.change_property)(
                display,
                window,
                atoms.net_wm_name,
                atoms.utf8,
                8,
                PROP_MODE_REPLACE,
                bytes.as_ptr(),
                bytes.len() as c_int,
            );
        }
    }
}

/// Run the X11 event loop until the app asks to quit, returning the final UI
/// state so the caller can inspect the screenshot outcome.
pub fn run(app: UiApp, width: u32, height: u32) -> io::Result<UiApp> {
    let xlib = Xlib::load()?;
    LAST_X_ERROR.store(0, Ordering::Relaxed);
    // SAFETY: `record_x_error` matches XErrorHandler and never allocates or unwinds.
    let previous_handler = unsafe { (xlib.set_error_handler)(Some(record_x_error)) };
    struct ErrorHandlerGuard<'a> {
        xlib: &'a Xlib,
        previous: Option<ErrorHandlerFn>,
    }
    impl Drop for ErrorHandlerGuard<'_> {
        fn drop(&mut self) {
            // SAFETY: Restores the previous handler while `xlib` is still loaded.
            unsafe {
                let _ = (self.xlib.set_error_handler)(self.previous);
            }
        }
    }
    let _error_handler_guard = ErrorHandlerGuard {
        xlib: &xlib,
        previous: previous_handler,
    };

    let display_name = std::env::var("DISPLAY").unwrap_or_default();
    let display_c = CString::new(display_name.as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "DISPLAY contains a NUL"))?;
    // SAFETY: `display_c` is a valid NUL-terminated string.
    let display = unsafe { (xlib.open_display)(display_c.as_ptr()) };
    if display.is_null() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!(
                "cannot open X display {display_name:?}: is DISPLAY set and an X server running?"
            ),
        ));
    }
    let display = DisplayHandle {
        xlib: &xlib,
        display,
    };

    // SAFETY: `display.display` is a live Display returned by XOpenDisplay.
    let screen = unsafe { (xlib.default_screen)(display.display) };
    // SAFETY: as above.
    let root = unsafe { (xlib.root_window)(display.display, screen) };
    // SAFETY: as above.
    let visual = unsafe { (xlib.default_visual)(display.display, screen) };
    // SAFETY: as above.
    let depth = unsafe { (xlib.default_depth)(display.display, screen) };
    check_visual(visual, depth)?;

    let (min_width, min_height) = app.minimum_window_size();
    let width = width.max(min_width).max(1);
    let height = height.max(min_height).max(1);
    // SAFETY: display/root are live handles; width/height are non-zero.
    let window =
        unsafe { (xlib.create_simple_window)(display.display, root, 0, 0, width, height, 0, 0, 0) };
    if window == 0 {
        return Err(io::Error::other(
            "XCreateSimpleWindow returned an invalid window",
        ));
    }
    let mut window = WindowHandle {
        xlib: &xlib,
        display: display.display,
        window,
    };

    let wm_protocols = intern_atom(&xlib, display.display, b"WM_PROTOCOLS\0")?;
    let wm_delete = intern_atom(&xlib, display.display, b"WM_DELETE_WINDOW\0")?;
    let atoms = XAtoms {
        wm_protocols,
        wm_delete,
        net_wm_name: intern_atom(&xlib, display.display, b"_NET_WM_NAME\0").unwrap_or(0),
        net_wm_state: intern_atom(&xlib, display.display, b"_NET_WM_STATE\0").unwrap_or(0),
        net_wm_state_max_h: intern_atom(&xlib, display.display, b"_NET_WM_STATE_MAXIMIZED_HORZ\0")
            .unwrap_or(0),
        net_wm_state_max_v: intern_atom(&xlib, display.display, b"_NET_WM_STATE_MAXIMIZED_VERT\0")
            .unwrap_or(0),
        clipboard: intern_atom(&xlib, display.display, b"CLIPBOARD\0").unwrap_or(0),
        utf8: intern_atom(&xlib, display.display, b"UTF8_STRING\0").unwrap_or(0),
        targets: intern_atom(&xlib, display.display, b"TARGETS\0").unwrap_or(0),
        paste_prop: intern_atom(&xlib, display.display, b"MTRG_CLIPBOARD\0").unwrap_or(0),
        incr: intern_atom(&xlib, display.display, b"INCR\0").unwrap_or(0),
    };

    set_window_title(
        &xlib,
        display.display,
        window.window,
        atoms,
        &app.target_name(),
    );
    let wm_class = b"mtrg\0MTRgraph\0";
    // SAFETY: `wm_class` is a static byte slice of ICCCM `res_name\0res_class\0`.
    unsafe {
        (xlib.change_property)(
            display.display,
            window.window,
            XA_WM_CLASS,
            XA_STRING,
            8,
            PROP_MODE_REPLACE,
            wm_class.as_ptr(),
            wm_class.len() as c_int,
        );
    }

    let mask = KEY_PRESS_MASK
        | BUTTON_PRESS_MASK
        | BUTTON_RELEASE_MASK
        | POINTER_MOTION_MASK
        | LEAVE_WINDOW_MASK
        | EXPOSURE_MASK
        | STRUCTURE_NOTIFY_MASK
        | FOCUS_CHANGE_MASK;
    // SAFETY: display and window are live handles.
    unsafe {
        (xlib.select_input)(display.display, window.window, mask);
    }

    let mut delete_atom = atoms.wm_delete;
    // SAFETY: `delete_atom` points to one initialized Atom and count is 1.
    let protocols_ok =
        unsafe { (xlib.set_wm_protocols)(display.display, window.window, &mut delete_atom, 1) };
    if protocols_ok == 0 {
        return Err(io::Error::other(
            "XSetWMProtocols failed; the window manager close button is unavailable",
        ));
    }

    // SAFETY: display and window are live handles; zero mask requests default GC.
    let gc = unsafe { (xlib.create_gc)(display.display, window.window, 0, ptr::null_mut()) };
    if gc.is_null() {
        return Err(io::Error::other(
            "XCreateGC returned a null graphics context",
        ));
    }
    let gc = GcHandle {
        xlib: &xlib,
        display: display.display,
        gc,
    };

    let mut hints = minimum_size_hints(min_width, min_height);
    // SAFETY: display/window are live; `hints` is an owned XSizeHints.
    unsafe {
        (xlib.set_wm_normal_hints)(display.display, window.window, &mut hints);
        (xlib.map_window)(display.display, window.window);
        (xlib.flush)(display.display);
    }

    let mut cursors = CursorCache::new(&xlib, display.display);
    let mut clipboard_text = String::new();
    let mut last_event_time: c_ulong = CURRENT_TIME;
    let mut published_minimum = (min_width, min_height);
    let mut current_size = (width, height);
    let mut last_clamped_request: Option<(u32, u32)> = None;
    let mut app = app;
    let _ = app.handle(UiEvent::Resize { width, height });

    let mut canvas = Canvas::new(width, height);
    let mut prev_pixels: Vec<u32> = Vec::new();
    let mut prev_size: (u32, u32) = (0, 0);
    let mut image: Option<ImageHandle<'_>> = None;
    let mut dirty = true;
    let mut force_full_blit = true;
    let mut window_destroyed = false;
    let stop = super::install_stop_flag();

    while !app.wants_quit() {
        if stop.load(Ordering::Relaxed) {
            break;
        }

        // SAFETY: display is live; XPending inspects its event queue without blocking.
        let pending = unsafe { (xlib.pending)(display.display) };
        if pending <= 0 && !dirty && !app.needs_redraw() {
            let timeout =
                adaptive_poll_ms(app.has_active_animation(), app.tab_count() > 0) as c_int;
            // SAFETY: connection_number belongs to the live display; `poll_fd` is owned.
            let fd = unsafe { (xlib.connection_number)(display.display) };
            let mut poll_fd = PollFd {
                fd,
                events: POLLIN,
                revents: 0,
            };
            // SAFETY: `poll_fd` points to one initialized pollfd.
            let ready = unsafe { poll(&mut poll_fd, 1, timeout) };
            if ready < 0 {
                let error = io::Error::last_os_error();
                if error.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(io::Error::new(
                    error.kind(),
                    format!("poll on the X11 connection failed: {error}"),
                ));
            }
            if ready > 0 && poll_fd.revents & (POLLERR | POLLHUP | POLLNVAL) != 0 {
                return Err(io::Error::new(
                    io::ErrorKind::ConnectionAborted,
                    "the X11 server closed the display connection",
                ));
            }
        }

        // Drain a bounded batch while coalescing consecutive MotionNotify and
        // ConfigureNotify bursts so pointer/resize storms stay responsive.
        let mut processed = 0_u32;
        let mut pending_motion: Option<(i32, i32)> = None;
        let mut pending_configure: Option<(u32, u32)> = None;
        while processed < 512 {
            // SAFETY: display is live; XPending reports queued events.
            if unsafe { (xlib.pending)(display.display) } <= 0 {
                break;
            }
            let mut event = XEvent { bytes: [0; 192] };
            // SAFETY: `event` is 8-byte-aligned 192-byte storage for XNextEvent.
            unsafe {
                (xlib.next_event)(display.display, &mut event);
            }
            // SAFETY: Every XEvent begins with a c_int event type.
            let event_type = unsafe { *(&event as *const XEvent as *const c_int) };
            if event_type == MOTION_NOTIFY {
                // SAFETY: `event_type == MOTION_NOTIFY` guarantees XMotionEvent layout.
                let motion = unsafe { &*(&event as *const XEvent as *const XMotionEvent) };
                last_event_time = motion.time;
                pending_motion = Some((motion.x, motion.y));
                processed += 1;
                continue;
            }
            if event_type == CONFIGURE_NOTIFY {
                // SAFETY: `event_type == CONFIGURE_NOTIFY` guarantees XConfigureEvent layout.
                let cfg = unsafe { &*(&event as *const XEvent as *const XConfigureEvent) };
                let cw = u32::try_from(cfg.width).unwrap_or(0);
                let ch = u32::try_from(cfg.height).unwrap_or(0);
                if cw > 0 && ch > 0 {
                    pending_configure = Some((cw, ch));
                }
                processed += 1;
                continue;
            }
            flush_x11_coalesced(
                &xlib,
                &mut app,
                display.display,
                window.window,
                &mut pending_motion,
                &mut pending_configure,
                &mut current_size,
                &mut last_clamped_request,
                &mut dirty,
                &mut force_full_blit,
            );
            let outcome = dispatch_event(
                &xlib,
                &mut app,
                display.display,
                window.window,
                &mut event,
                atoms,
                &mut clipboard_text,
                &mut last_event_time,
                &mut window_destroyed,
            );
            if outcome.dirty {
                dirty = true;
            }
            if outcome.full_blit {
                force_full_blit = true;
            }
            if let Some(text) = app.take_clipboard_text() {
                publish_clipboard(
                    &xlib,
                    display.display,
                    window.window,
                    atoms.clipboard,
                    last_event_time,
                    &mut clipboard_text,
                    text,
                );
            }
            processed += 1;
            if app.wants_quit() {
                break;
            }
        }
        flush_x11_coalesced(
            &xlib,
            &mut app,
            display.display,
            window.window,
            &mut pending_motion,
            &mut pending_configure,
            &mut current_size,
            &mut last_clamped_request,
            &mut dirty,
            &mut force_full_blit,
        );

        if app.wants_quit() {
            break;
        }

        if app.update() {
            dirty = true;
        }
        if let Some(text) = app.take_clipboard_text() {
            publish_clipboard(
                &xlib,
                display.display,
                window.window,
                atoms.clipboard,
                last_event_time,
                &mut clipboard_text,
                text,
            );
        }
        if apply_window_command(
            &xlib,
            &mut app,
            display.display,
            root,
            screen,
            window.window,
            atoms,
        ) {
            dirty = true;
            force_full_blit = true;
        }

        let current_minimum = app.minimum_window_size();
        if current_minimum != published_minimum {
            published_minimum = current_minimum;
            last_clamped_request = None;
            let mut hints = minimum_size_hints(current_minimum.0, current_minimum.1);
            // SAFETY: display/window are live; `hints` is an owned XSizeHints.
            unsafe {
                (xlib.set_wm_normal_hints)(display.display, window.window, &mut hints);
            }
            let clamped = clamped_client_size(canvas.width(), canvas.height(), current_minimum);
            if clamped != (canvas.width(), canvas.height()) {
                current_size = clamped;
                let _ = app.handle(UiEvent::Resize {
                    width: clamped.0,
                    height: clamped.1,
                });
                // SAFETY: display/window are live; clamped dimensions are non-zero.
                unsafe {
                    (xlib.resize_window)(display.display, window.window, clamped.0, clamped.1);
                    (xlib.flush)(display.display);
                }
                dirty = true;
                force_full_blit = true;
            }
        }

        cursors.apply(window.window, app.cursor_shape());

        if let Some(title) = app.take_title_update() {
            set_window_title(&xlib, display.display, window.window, atoms, &title);
        }

        if dirty || app.needs_redraw() {
            app.draw(&mut canvas);
            sync_image(&xlib, &mut image, display.display, visual, depth, &canvas)?;
            if let Some(image) = image.as_ref() {
                let w = canvas.width();
                let h = canvas.height();
                let pixels = canvas.pixels();
                let full_frame =
                    force_full_blit || prev_size != (w, h) || prev_pixels.len() != pixels.len();
                let blit_rect = if full_frame {
                    Some((0, 0, w, h))
                } else {
                    dirty_bounds(&prev_pixels, pixels, w, h)
                };
                if let Some((rx, ry, rw, rh)) = blit_rect {
                    // SAFETY: display/window/gc/image are live; `(rx, ry, rw, rh)` lies
                    // inside `0..w` x `0..h` verified by `sync_image`.
                    unsafe {
                        (xlib.put_image)(
                            display.display,
                            window.window,
                            gc.gc,
                            image.image,
                            rx as c_int,
                            ry as c_int,
                            rx as c_int,
                            ry as c_int,
                            rw,
                            rh,
                        );
                        (xlib.flush)(display.display);
                    }
                    if prev_size != (w, h) || prev_pixels.len() != pixels.len() {
                        prev_pixels.clear();
                        prev_pixels.extend_from_slice(pixels);
                        prev_size = (w, h);
                    } else {
                        copy_rect_pixels(&mut prev_pixels, pixels, w, (rx, ry, rw, rh));
                    }
                }
            }
            app.after_draw(&canvas);
            dirty = false;
            force_full_blit = false;
        } else {
            app.after_draw(&canvas);
        }
    }

    drop(image);
    drop(cursors);
    if window_destroyed {
        window.window = 0;
    }
    let last_error = LAST_X_ERROR.load(Ordering::Relaxed);
    if last_error != 0
        && last_error != BAD_WINDOW
        && last_error != BAD_DRAWABLE
        && last_error != BAD_MATCH
    {
        return Err(io::Error::other(format!(
            "X11 request failed with protocol error code {last_error}"
        )));
    }
    drop(gc);
    drop(window);
    drop(display);
    Ok(app)
}

#[allow(clippy::too_many_arguments)]
fn flush_x11_coalesced(
    xlib: &Xlib,
    app: &mut UiApp,
    display: *mut Display,
    window: c_ulong,
    pending_motion: &mut Option<(i32, i32)>,
    pending_configure: &mut Option<(u32, u32)>,
    current_size: &mut (u32, u32),
    last_clamped_request: &mut Option<(u32, u32)>,
    dirty: &mut bool,
    force_full_blit: &mut bool,
) {
    if let Some((width, height)) = pending_configure.take() {
        let min_size = app.minimum_window_size();
        let clamped = clamped_client_size(width, height, min_size);
        if clamped != (width, height) {
            if *last_clamped_request != Some(clamped) {
                *last_clamped_request = Some(clamped);
                // SAFETY: display/window are live; clamped dimensions are non-zero.
                unsafe {
                    (xlib.resize_window)(display, window, clamped.0, clamped.1);
                }
                return;
            }
            // A tiling WM refused our resize request; render at the granted size
            // without looping `XResizeWindow`.
        } else {
            *last_clamped_request = None;
        }
        if (width, height) != *current_size {
            *current_size = (width, height);
            let _ = app.handle(UiEvent::Resize { width, height });
            *dirty = true;
            *force_full_blit = true;
        }
    }
    if let Some((x, y)) = pending_motion.take() {
        if app.handle(UiEvent::MouseMove { x, y }) {
            *dirty = true;
        }
    }
}

fn intern_atom(xlib: &Xlib, display: *mut Display, name: &[u8]) -> io::Result<c_ulong> {
    // SAFETY: display is live and `name` is NUL-terminated.
    let atom = unsafe { (xlib.intern_atom)(display, name.as_ptr().cast(), 0) };
    if atom == 0 {
        let name = String::from_utf8_lossy(name);
        return Err(io::Error::other(format!(
            "XInternAtom failed for {:?}",
            name.trim_end_matches('\0')
        )));
    }
    Ok(atom)
}

fn check_visual(visual: *mut Visual, depth: c_int) -> io::Result<()> {
    if visual.is_null() {
        return Err(io::Error::other("XDefaultVisual returned null"));
    }
    // SAFETY: `visual` comes from XDefaultVisual on the live display.
    let visual = unsafe { &*visual };
    if visual.visual_class != TRUE_COLOR {
        return Err(io::Error::other(format!(
            "unsupported X11 visual class {}; MTRgraph requires TrueColor",
            visual.visual_class
        )));
    }
    if depth != 24 && depth != 32 {
        return Err(io::Error::other(format!(
            "unsupported X11 depth {depth}; MTRgraph requires a 24-bit or 32-bit TrueColor visual"
        )));
    }
    if visual.red_mask != 0x00ff_0000
        || visual.green_mask != 0x0000_ff00
        || visual.blue_mask != 0x0000_00ff
    {
        return Err(io::Error::other(format!(
            "unsupported X11 color masks R={:#x} G={:#x} B={:#x}; expected 0xff0000/0xff00/0xff",
            visual.red_mask, visual.green_mask, visual.blue_mask
        )));
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn apply_window_command(
    xlib: &Xlib,
    app: &mut UiApp,
    display: *mut Display,
    root: c_ulong,
    screen: c_int,
    window: c_ulong,
    atoms: XAtoms,
) -> bool {
    let Some(command) = app.take_window_command() else {
        return false;
    };
    match command {
        WindowCommand::ResetSize(width, height) => {
            let (min_width, min_height) = app.minimum_window_size();
            let width = width.max(min_width).max(1);
            let height = height.max(min_height).max(1);
            let _ = app.handle(UiEvent::Resize { width, height });
            // SAFETY: display/window are live; dimensions are non-zero.
            unsafe {
                (xlib.resize_window)(display, window, width, height);
                (xlib.flush)(display);
            }
            true
        }
        WindowCommand::Minimize => {
            // SAFETY: display/window/screen are live X11 handles.
            unsafe {
                (xlib.iconify_window)(display, window, screen);
                (xlib.flush)(display);
            }
            false
        }
        WindowCommand::ToggleMaximize => {
            if atoms.net_wm_state != 0
                && atoms.net_wm_state_max_h != 0
                && atoms.net_wm_state_max_v != 0
            {
                let mut event = XEvent { bytes: [0; 192] };
                // SAFETY: `event` is 192-byte aligned storage for XClientMessageEvent.
                unsafe {
                    let msg = &mut *(&mut event as *mut XEvent).cast::<XClientMessageEvent>();
                    msg.event_type = CLIENT_MESSAGE;
                    msg.window = window;
                    msg.message_type = atoms.net_wm_state;
                    msg.format = 32;
                    msg.data[0] = 2; // _NET_WM_STATE_TOGGLE
                    msg.data[1] = atoms.net_wm_state_max_h as c_long;
                    msg.data[2] = atoms.net_wm_state_max_v as c_long;
                    msg.data[3] = 1; // source indication: normal application
                    (xlib.send_event)(
                        display,
                        root,
                        0,
                        SUBSTRUCTURE_REDIRECT_MASK | SUBSTRUCTURE_NOTIFY_MASK,
                        &mut event,
                    );
                    (xlib.flush)(display);
                }
            }
            false
        }
        WindowCommand::Close => false,
    }
}

fn publish_clipboard(
    xlib: &Xlib,
    display: *mut Display,
    window: c_ulong,
    atom_clipboard: c_ulong,
    time: c_ulong,
    clipboard_text: &mut String,
    text: String,
) {
    let capped: String = if text.len() <= MAX_CLIPBOARD_BYTES {
        text
    } else {
        let mut end = MAX_CLIPBOARD_BYTES;
        while end > 0 && !text.is_char_boundary(end) {
            end -= 1;
        }
        text[..end].to_string()
    };
    *clipboard_text = capped;
    if atom_clipboard != 0 {
        // SAFETY: display and window are live handles; `time` is a valid X timestamp.
        unsafe {
            (xlib.set_selection_owner)(display, atom_clipboard, window, time);
            (xlib.flush)(display);
        }
    }
}

fn read_x11_property(
    xlib: &Xlib,
    display: *mut Display,
    window: c_ulong,
    property: c_ulong,
    atom_incr: c_ulong,
) -> Option<String> {
    const MAX_CLIPBOARD_WORDS: c_long = (MAX_CLIPBOARD_BYTES / 4) as c_long;
    let mut actual_type: c_ulong = 0;
    let mut actual_format: c_int = 0;
    let mut nitems: c_ulong = 0;
    let mut bytes_after: c_ulong = 0;
    let mut prop: *mut u8 = ptr::null_mut();
    // SAFETY: display/window are live; output pointers are owned stack locals;
    // `delete = 1` deletes the property on read and `prop` is freed via XFree.
    let status = unsafe {
        (xlib.get_window_property)(
            display,
            window,
            property,
            0,
            MAX_CLIPBOARD_WORDS,
            1,
            0,
            &mut actual_type,
            &mut actual_format,
            &mut nitems,
            &mut bytes_after,
            &mut prop,
        )
    };
    if prop.is_null() {
        return None;
    }
    let text = if status == 0
        && actual_format == 8
        && (atom_incr == 0 || actual_type != atom_incr)
        && nitems > 0
    {
        let len = usize::try_from(nitems)
            .unwrap_or(MAX_CLIPBOARD_BYTES)
            .min(MAX_CLIPBOARD_BYTES);
        // SAFETY: XGetWindowProperty returned `nitems` 8-bit items valid until XFree.
        let bytes = unsafe { std::slice::from_raw_parts(prop, len) };
        Some(String::from_utf8_lossy(bytes).into_owned())
    } else {
        None
    };
    // SAFETY: `prop` is non-null and owned by Xlib.
    unsafe {
        (xlib.free)(prop.cast());
    }
    text
}

struct DispatchOutcome {
    dirty: bool,
    full_blit: bool,
}

#[allow(clippy::too_many_arguments)]
fn dispatch_event(
    xlib: &Xlib,
    app: &mut UiApp,
    display: *mut Display,
    window: c_ulong,
    event: &mut XEvent,
    atoms: XAtoms,
    clipboard_text: &mut String,
    last_event_time: &mut c_ulong,
    window_destroyed: &mut bool,
) -> DispatchOutcome {
    // SAFETY: Every XEvent begins with a c_int event type.
    let event_type = unsafe { *(event as *const XEvent as *const c_int) };
    let mut dirty = false;
    let mut full_blit = false;
    match event_type {
        EXPOSE => {
            dirty = true;
            full_blit = true;
        }
        MAP_NOTIFY => {
            // Defer initial input focus until the window is actually mapped so
            // XSetInputFocus does not race XMapWindow with a BadMatch error.
            // SAFETY: display and window are live and now viewable.
            unsafe {
                (xlib.set_input_focus)(display, window, REVERT_TO_PARENT, CURRENT_TIME);
                (xlib.flush)(display);
            }
            dirty = true;
            full_blit = true;
        }
        LEAVE_NOTIFY => {
            dirty = app.handle(UiEvent::MouseLeave);
        }
        BUTTON_PRESS => {
            // SAFETY: XNextEvent wrote an XButtonEvent for this type.
            let button = unsafe { &*(event as *const XEvent as *const XButtonEvent) };
            *last_event_time = button.time;
            dirty = match button.button {
                1..=3 => app.handle(UiEvent::MouseDown {
                    x: button.x,
                    y: button.y,
                    button: mouse_button(button.button),
                }),
                4 | 5 => app.handle(UiEvent::Wheel {
                    x: button.x,
                    y: button.y,
                    delta: if button.button == 4 { 1 } else { -1 },
                }),
                _ => false,
            };
        }
        BUTTON_RELEASE => {
            // SAFETY: XNextEvent wrote an XButtonEvent for this type.
            let button = unsafe { &*(event as *const XEvent as *const XButtonEvent) };
            *last_event_time = button.time;
            dirty = (1..=3).contains(&button.button)
                && app.handle(UiEvent::MouseUp {
                    x: button.x,
                    y: button.y,
                    button: mouse_button(button.button),
                });
        }
        KEY_PRESS => {
            // SAFETY: XNextEvent wrote an XKeyEvent for this type.
            let (state, time) = unsafe {
                let ke = &*(event as *const XEvent as *const XKeyEvent);
                (ke.state, ke.time)
            };
            *last_event_time = time;
            let mut buffer = [0_u8; 8];
            let mut keysym: c_ulong = 0;
            // SAFETY: `event` is a unique mutable reference; `buffer`/`keysym` are owned.
            let count = unsafe {
                (xlib.lookup_string)(
                    (event as *mut XEvent).cast::<XKeyEvent>(),
                    buffer.as_mut_ptr().cast(),
                    buffer.len() as c_int,
                    &mut keysym,
                    ptr::null_mut(),
                )
            };
            let count = count.clamp(0, buffer.len() as c_int) as usize;
            dirty = match keysym_to_action(keysym, &buffer[..count], state) {
                Some(KeyAction::Key(key)) => app.handle(UiEvent::Key { key }),
                Some(KeyAction::Paste)
                    if app.accepts_paste() && atoms.clipboard != 0 && atoms.paste_prop != 0 =>
                {
                    // SAFETY: display is live and `atoms.clipboard` was interned on it.
                    let owner = unsafe { (xlib.get_selection_owner)(display, atoms.clipboard) };
                    if owner == window {
                        app.paste(clipboard_text)
                    } else {
                        if owner != 0 {
                            let target = if atoms.utf8 != 0 {
                                atoms.utf8
                            } else {
                                XA_STRING
                            };
                            // SAFETY: display, window, and atoms are live on this display.
                            unsafe {
                                (xlib.convert_selection)(
                                    display,
                                    atoms.clipboard,
                                    target,
                                    atoms.paste_prop,
                                    window,
                                    *last_event_time,
                                );
                                (xlib.flush)(display);
                            }
                        }
                        false
                    }
                }
                _ => false,
            };
        }
        FOCUS_IN | FOCUS_OUT => {
            // Ignore grab/ungrab focus flicker; only forward real window focus changes.
            // SAFETY: XNextEvent wrote an XFocusChangeEvent for this type.
            let mode = unsafe { (*(event as *const XEvent as *const XFocusChangeEvent)).mode };
            if mode == NOTIFY_NORMAL {
                dirty = app.handle(UiEvent::Focus(event_type == FOCUS_IN));
            }
        }
        CLIENT_MESSAGE => {
            // SAFETY: XNextEvent wrote an XClientMessageEvent for this type.
            let client = unsafe { &*(event as *const XEvent as *const XClientMessageEvent) };
            if client.message_type == atoms.wm_protocols
                && client.data[0] as c_ulong == atoms.wm_delete
            {
                app.handle(UiEvent::Close);
            }
        }
        DESTROY_NOTIFY => {
            // SAFETY: XNextEvent wrote an XDestroyWindowEvent for this type.
            let _destroy = unsafe { &*(event as *const XEvent as *const XDestroyWindowEvent) };
            *window_destroyed = true;
            app.handle(UiEvent::Close);
        }
        SELECTION_CLEAR => {
            // SAFETY: XNextEvent wrote an XSelectionClearEvent for this type.
            let clear = unsafe { &*(event as *const XEvent as *const XSelectionClearEvent) };
            if clear.selection == atoms.clipboard {
                clipboard_text.clear();
            }
        }
        SELECTION_REQUEST => {
            // SAFETY: XNextEvent wrote an XSelectionRequestEvent for this type.
            let req = unsafe { &*(event as *const XEvent as *const XSelectionRequestEvent) };
            let mut reply = XEvent { bytes: [0; 192] };
            let prop = if req.property == 0 {
                req.target
            } else {
                req.property
            };
            let mut served_prop = 0_u64;
            if req.selection == atoms.clipboard && prop != 0 {
                if req.target == atoms.targets && atoms.targets != 0 {
                    let targets: [c_ulong; 3] = [atoms.targets, atoms.utf8, XA_STRING];
                    // SAFETY: `targets` is a live 3-Atom stack array.
                    unsafe {
                        (xlib.change_property)(
                            display,
                            req.requestor,
                            prop,
                            XA_ATOM,
                            32,
                            PROP_MODE_REPLACE,
                            targets.as_ptr().cast::<u8>(),
                            targets.len() as c_int,
                        );
                    }
                    served_prop = prop;
                } else if atoms.utf8 != 0 && req.target == atoms.utf8 {
                    let bytes = clipboard_text.as_bytes();
                    let len = i32::try_from(bytes.len()).unwrap_or(i32::MAX);
                    // SAFETY: `bytes` is live UTF-8 owned by the event loop.
                    unsafe {
                        (xlib.change_property)(
                            display,
                            req.requestor,
                            prop,
                            req.target,
                            8,
                            PROP_MODE_REPLACE,
                            bytes.as_ptr(),
                            len,
                        );
                    }
                    served_prop = prop;
                } else if req.target == XA_STRING {
                    let latin1 = encode_latin1_bounded(clipboard_text, MAX_CLIPBOARD_BYTES);
                    let len = i32::try_from(latin1.len()).unwrap_or(i32::MAX);
                    // SAFETY: `latin1` is an owned buffer live for this synchronous call.
                    unsafe {
                        (xlib.change_property)(
                            display,
                            req.requestor,
                            prop,
                            XA_STRING,
                            8,
                            PROP_MODE_REPLACE,
                            latin1.as_ptr(),
                            len,
                        );
                    }
                    served_prop = prop;
                }
            }
            // SAFETY: `reply` is aligned 192-byte storage for XSelectionEvent.
            unsafe {
                let notify = &mut *(&mut reply as *mut XEvent).cast::<XSelectionEvent>();
                notify.event_type = SELECTION_NOTIFY;
                notify.display = display;
                notify.requestor = req.requestor;
                notify.selection = req.selection;
                notify.target = req.target;
                notify.property = served_prop;
                notify.time = req.time;
                (xlib.send_event)(display, req.requestor, 0, 0, &mut reply);
                (xlib.flush)(display);
            }
        }
        SELECTION_NOTIFY => {
            // SAFETY: XNextEvent wrote an XSelectionEvent for this type.
            let sel = unsafe { &*(event as *const XEvent as *const XSelectionEvent) };
            if sel.selection == atoms.clipboard {
                if sel.property == 0 {
                    if atoms.utf8 != 0 && sel.target == atoms.utf8 && atoms.paste_prop != 0 {
                        // SAFETY: display, window, and atoms are live on this display.
                        unsafe {
                            (xlib.convert_selection)(
                                display,
                                atoms.clipboard,
                                XA_STRING,
                                atoms.paste_prop,
                                window,
                                *last_event_time,
                            );
                            (xlib.flush)(display);
                        }
                    }
                } else if let Some(text) =
                    read_x11_property(xlib, display, window, sel.property, atoms.incr)
                {
                    dirty = app.paste(&text);
                }
            }
        }
        _ => {}
    }
    DispatchOutcome { dirty, full_blit }
}

fn mouse_button(button: c_uint) -> MouseButton {
    match button {
        1 => MouseButton::Left,
        2 => MouseButton::Middle,
        _ => MouseButton::Right,
    }
}

struct DisplayHandle<'a> {
    xlib: &'a Xlib,
    display: *mut Display,
}

impl Drop for DisplayHandle<'_> {
    fn drop(&mut self) {
        if self.display.is_null() {
            return;
        }
        // SAFETY: `display` came from XOpenDisplay and all child handles dropped earlier.
        unsafe {
            (self.xlib.close_display)(self.display);
        }
    }
}

struct WindowHandle<'a> {
    xlib: &'a Xlib,
    display: *mut Display,
    window: c_ulong,
}

impl Drop for WindowHandle<'_> {
    fn drop(&mut self) {
        if self.display.is_null() || self.window == 0 {
            return;
        }
        // SAFETY: display is live and window has not been destroyed elsewhere.
        unsafe {
            (self.xlib.destroy_window)(self.display, self.window);
        }
    }
}

struct GcHandle<'a> {
    xlib: &'a Xlib,
    display: *mut Display,
    gc: *mut c_void,
}

impl Drop for GcHandle<'_> {
    fn drop(&mut self) {
        if self.display.is_null() || self.gc.is_null() {
            return;
        }
        // SAFETY: `gc` was created on `self.display` and is freed once.
        unsafe {
            (self.xlib.free_gc)(self.display, self.gc);
        }
    }
}

struct ImageHandle<'a> {
    xlib: &'a Xlib,
    image: *mut XImage,
    width: u32,
    height: u32,
    data: *const u32,
}

impl ImageHandle<'_> {
    fn matches(&self, canvas: &Canvas) -> bool {
        !self.image.is_null()
            && self.width == canvas.width()
            && self.height == canvas.height()
            && self.data == canvas.pixels().as_ptr()
    }
}

impl Drop for ImageHandle<'_> {
    fn drop(&mut self) {
        if self.image.is_null() {
            return;
        }
        // SAFETY: Clear the Rust-owned `data` pointer before XDestroyImage so
        // Xlib never frees `Canvas` memory.
        unsafe {
            (*self.image).data = ptr::null_mut();
            (self.xlib.destroy_image)(self.image);
        }
    }
}

fn sync_image<'a>(
    xlib: &'a Xlib,
    slot: &mut Option<ImageHandle<'a>>,
    display: *mut Display,
    visual: *mut Visual,
    depth: c_int,
    canvas: &Canvas,
) -> io::Result<()> {
    if let Some(existing) = slot.as_ref() {
        if existing.matches(canvas) {
            return Ok(());
        }
    }
    *slot = None;
    if canvas.is_empty() {
        return Ok(());
    }

    let width = c_uint::try_from(canvas.width())
        .map_err(|_| io::Error::other("canvas width does not fit an X11 image"))?;
    let height = c_uint::try_from(canvas.height())
        .map_err(|_| io::Error::other("canvas height does not fit an X11 image"))?;
    let stride = canvas
        .width()
        .checked_mul(4)
        .and_then(|bytes| c_int::try_from(bytes).ok())
        .ok_or_else(|| io::Error::other("canvas stride does not fit an X11 image"))?;
    let data = canvas.pixels().as_ptr().cast_mut().cast::<c_char>();
    let byte_order = if cfg!(target_endian = "little") {
        LSB_FIRST
    } else {
        MSB_FIRST
    };
    // SAFETY: `data` points at `width * height` initialized u32 pixels owned by
    // `canvas`, which outlives `slot`; `ImageHandle::drop` clears `data` before destroy.
    let image = unsafe {
        (xlib.create_image)(
            display,
            visual,
            depth as c_uint,
            ZPIXMAP,
            0,
            data,
            width,
            height,
            32,
            stride,
        )
    };
    if image.is_null() {
        return Err(io::Error::other("XCreateImage failed"));
    }
    // SAFETY: `image` is live from XCreateImage with valid geometry and data pointer.
    let initialized = unsafe {
        (*image).byte_order = byte_order;
        (xlib.init_image)(image)
    };
    if initialized == 0 {
        // SAFETY: Clear Rust-owned `data` pointer before destroying `image`.
        unsafe {
            (*image).data = ptr::null_mut();
            (xlib.destroy_image)(image);
        }
        return Err(io::Error::other("XInitImage failed"));
    }
    *slot = Some(ImageHandle {
        xlib,
        image,
        width: canvas.width(),
        height: canvas.height(),
        data: canvas.pixels().as_ptr(),
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layouts_match_the_xlib_abi() {
        assert_eq!(std::mem::size_of::<XEvent>(), 192);
        assert_eq!(std::mem::align_of::<XEvent>(), 8);
        assert_eq!(std::mem::size_of::<XKeyEvent>(), 96);
        assert_eq!(std::mem::size_of::<XButtonEvent>(), 96);
        assert_eq!(std::mem::size_of::<XConfigureEvent>(), 88);
        assert_eq!(std::mem::size_of::<XClientMessageEvent>(), 96);
        assert_eq!(std::mem::size_of::<XSelectionEvent>(), 72);
        assert_eq!(std::mem::size_of::<Visual>(), 56);
        assert_eq!(std::mem::size_of::<XImage>(), 136);
        assert_eq!(std::mem::size_of::<XAspect>(), 8);
        assert_eq!(std::mem::size_of::<XSizeHints>(), 80);
        assert_eq!(std::mem::align_of::<XSizeHints>(), 8);
        assert_eq!(std::mem::offset_of!(XSizeHints, flags), 0);
        assert_eq!(std::mem::offset_of!(XSizeHints, min_width), 24);
        assert_eq!(std::mem::offset_of!(XSizeHints, min_aspect), 48);
        assert_eq!(std::mem::offset_of!(XSizeHints, base_width), 64);
        assert_eq!(std::mem::offset_of!(XSizeHints, win_gravity), 72);
    }

    #[test]
    fn minimum_hints_set_only_the_minimum_size() {
        let hints = minimum_size_hints(900, 600);
        assert_eq!(hints.flags, PMIN_SIZE);
        assert_eq!((hints.min_width, hints.min_height), (900, 600));
        assert_eq!((hints.max_width, hints.max_height), (0, 0));
        let wide = minimum_size_hints(u32::MAX, 600);
        assert_eq!((wide.min_width, wide.min_height), (c_int::MAX, 600));
    }

    #[test]
    fn missing_library_is_a_clear_not_found_error() {
        let error = Xlib::load_library(
            b"libMTRgraph-does-not-exist.so.0\0",
            "libMTRgraph-does-not-exist.so.0",
        )
        .err()
        .expect("a missing library must fail");
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
        let text = error.to_string();
        assert!(text.contains("GUI mode needs libMTRgraph-does-not-exist.so.0"));
        assert!(text.contains("--headless"));
    }
}
