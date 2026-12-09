//! X11 window and software-blit backend.
//!
//! # Safety
//!
//! This module is on the crate's `unsafe` allowlist (see `PURPOSE.md` §9).
//! Every Xlib entry point is resolved from `libX11.so.6` with `dlsym` and
//! stored with its documented C signature; all pointers refer to stack
//! values, to the `Display`/window/GC handles created in [`run`], or to the
//! canvas pixel vector, which outlives the `XImage` that borrows it. Event
//! buffers are fixed-size and every event cast is guarded by the Xlib event
//! type. No Xlib-owned pointer escapes the module.
//!
//! The `XImage` deliberately points at `Canvas::pixels()` instead of a copy.
//! Before the image is destroyed its `data` field is set to null so Xlib never
//! frees Rust-owned memory. The image is recreated whenever the canvas buffer
//! or dimensions change.
//!
//! libX11 is opened with `dlopen` only when [`run`] starts a GUI; it is not a
//! load-time dependency, so a headless process starts on a host without Xlib
//! and only GUI mode reports a missing library.

#![allow(unsafe_code)]

use std::ffi::{CStr, CString, c_char, c_int, c_long, c_uint, c_ulong, c_void};
use std::io;
use std::ptr;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::ui::canvas::Canvas;
use crate::ui::{Key, MouseButton, UiApp, UiEvent, WindowCommand};

#[repr(C)]
#[allow(dead_code)]
struct Display {
    _private: [u8; 0],
}

/// One half of an Xlib aspect ratio: `x` is the numerator, `y` the denominator.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct XAspect {
    x: c_int,
    y: c_int,
}

/// Xlib's `XSizeHints` from `X11/Xutil.h` (ICCCM version 1).
///
/// `flags` is a C `long`; every other field is an `int`. The structure is
/// followed by nothing in the client library ABI, but Xlib documents that it
/// may be extended in the future, so only the fields marked in `flags` are
/// consumed.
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

/// Opaque storage large enough for every core Xlib event (192 bytes on
/// 64-bit) and aligned for its pointer members.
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

const SELECTION_REQUEST: c_int = 30;
const SELECTION_NOTIFY: c_int = 31;
const XA_ATOM: c_ulong = 4;
const XA_STRING: c_ulong = 31;
const PROP_MODE_REPLACE: c_int = 0;

/// Xlib's error event, read only by the process-wide error handler.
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

/// Last X protocol error seen by [`record_x_error`]. Xlib's default handler
/// exits the process, which turns a window destroyed out from under us (or a
/// real drawing bug) into an abrupt non-zero exit. Recording the code lets the
/// loop finish teardown and report unexpected errors with context.
static LAST_X_ERROR: AtomicU64 = AtomicU64::new(0);

const BAD_WINDOW: u64 = 3;
const BAD_DRAWABLE: u64 = 9;

// SAFETY: This function is only installed through XSetErrorHandler. Xlib
// guarantees a live XErrorEvent pointer for the duration of the callback; the
// function only reads its error_code field, never allocates or unwinds, and
// returns 0 as the Xlib handler ABI requires.
unsafe extern "C" fn record_x_error(_display: *mut Display, event: *mut XErrorEvent) -> c_int {
    // SAFETY: Xlib passes a live XErrorEvent for the duration of this call;
    // the struct is repr(C) and only its error_code field is read.
    let code = unsafe { event.as_ref() }.map_or(0, |event| u64::from(event.error_code));
    LAST_X_ERROR.store(code, Ordering::Relaxed);
    0
}

// The dynamic loader is a system facility already provided by glibc (and by
// the Rust standard library's own libdl linkage), so no third-party crate or
// extra load-time library is needed. libX11 itself is never linked.
// SAFETY: These are the documented POSIX/glibc loader entry points with their
// C signatures; arguments are validated at each call site.
unsafe extern "C" {
    fn dlopen(filename: *const c_char, flags: c_int) -> *mut c_void;
    fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
    fn dlclose(handle: *mut c_void) -> c_int;
    fn dlerror() -> *mut c_char;
}

const RTLD_NOW: c_int = 2;
const RTLD_LOCAL: c_int = 0;
const LIBX11: &[u8] = b"libX11.so.6\0";

// SAFETY: libX11's documented C prototype; calls carry their own SAFETY comment.
type OpenDisplayFn = unsafe extern "C" fn(*const c_char) -> *mut Display;
// SAFETY: libX11's documented C prototype; calls carry their own SAFETY comment.
type CloseDisplayFn = unsafe extern "C" fn(*mut Display) -> c_int;
// SAFETY: libX11's documented C prototype; calls carry their own SAFETY comment.
type DefaultScreenFn = unsafe extern "C" fn(*mut Display) -> c_int;
// SAFETY: libX11's documented C prototype; calls carry their own SAFETY comment.
type RootWindowFn = unsafe extern "C" fn(*mut Display, c_int) -> c_ulong;
// SAFETY: libX11's documented C prototype; calls carry their own SAFETY comment.
type DefaultVisualFn = unsafe extern "C" fn(*mut Display, c_int) -> *mut Visual;
// SAFETY: libX11's documented C prototype; calls carry their own SAFETY comment.
type DefaultDepthFn = unsafe extern "C" fn(*mut Display, c_int) -> c_int;
// SAFETY: libX11's documented C prototype; calls carry their own SAFETY comment.
type CreateSimpleWindowFn = unsafe extern "C" fn(
    *mut Display,
    c_ulong,
    c_int,
    c_int,
    c_uint,
    c_uint,
    c_uint,
    c_ulong,
    c_ulong,
) -> c_ulong;
// SAFETY: libX11's documented C prototype; calls carry their own SAFETY comment.
type StoreNameFn = unsafe extern "C" fn(*mut Display, c_ulong, *const c_char) -> c_int;
// SAFETY: libX11's documented C prototype; calls carry their own SAFETY comment.
type SelectInputFn = unsafe extern "C" fn(*mut Display, c_ulong, c_long) -> c_int;
// SAFETY: libX11's documented C prototype; calls carry their own SAFETY comment.
type MapWindowFn = unsafe extern "C" fn(*mut Display, c_ulong) -> c_int;
// SAFETY: libX11's documented C prototype; calls carry their own SAFETY comment.
type SetWmNormalHintsFn = unsafe extern "C" fn(*mut Display, c_ulong, *mut XSizeHints);
// SAFETY: libX11's documented C prototype; calls carry their own SAFETY comment.
type ResizeWindowFn = unsafe extern "C" fn(*mut Display, c_ulong, c_uint, c_uint) -> c_int;
// SAFETY: libX11's documented C prototype; calls carry their own SAFETY comment.
type SetInputFocusFn = unsafe extern "C" fn(*mut Display, c_ulong, c_int, c_ulong) -> c_int;
// SAFETY: libX11's documented C prototype; calls carry their own SAFETY comment.
type DestroyWindowFn = unsafe extern "C" fn(*mut Display, c_ulong) -> c_int;
// SAFETY: libX11's documented C prototype; calls carry their own SAFETY comment.
type InternAtomFn = unsafe extern "C" fn(*mut Display, *const c_char, c_int) -> c_ulong;
// SAFETY: libX11's documented C prototype; calls carry their own SAFETY comment.
type SetWmProtocolsFn = unsafe extern "C" fn(*mut Display, c_ulong, *mut c_ulong, c_int) -> c_int;
// SAFETY: libX11's documented C prototype; calls carry their own SAFETY comment.
type CreateGcFn = unsafe extern "C" fn(*mut Display, c_ulong, c_ulong, *mut c_void) -> *mut c_void;
// SAFETY: libX11's documented C prototype; calls carry their own SAFETY comment.
type FreeGcFn = unsafe extern "C" fn(*mut Display, *mut c_void) -> c_int;
// SAFETY: libX11's documented C prototype; calls carry their own SAFETY comment.
type CreateImageFn = unsafe extern "C" fn(
    *mut Display,
    *mut Visual,
    c_uint,
    c_int,
    c_int,
    *mut c_char,
    c_uint,
    c_uint,
    c_int,
    c_int,
) -> *mut XImage;
// SAFETY: libX11's documented C prototype; calls carry their own SAFETY comment.
type InitImageFn = unsafe extern "C" fn(*mut XImage) -> c_int;
// SAFETY: libX11's documented C prototype; calls carry their own SAFETY comment.
type DestroyImageFn = unsafe extern "C" fn(*mut XImage) -> c_int;
// SAFETY: libX11's documented C prototype; calls carry their own SAFETY comment.
type PutImageFn = unsafe extern "C" fn(
    *mut Display,
    c_ulong,
    *mut c_void,
    *mut XImage,
    c_int,
    c_int,
    c_int,
    c_int,
    c_uint,
    c_uint,
) -> c_int;
// SAFETY: libX11's documented C prototype; calls carry their own SAFETY comment.
type PendingFn = unsafe extern "C" fn(*mut Display) -> c_int;
// SAFETY: libX11's documented C prototype; calls carry their own SAFETY comment.
type NextEventFn = unsafe extern "C" fn(*mut Display, *mut XEvent) -> c_int;
// SAFETY: libX11's documented C prototype; calls carry their own SAFETY comment.
type ConnectionNumberFn = unsafe extern "C" fn(*mut Display) -> c_int;
// SAFETY: libX11's documented C prototype; calls carry their own SAFETY comment.
type LookupStringFn =
    unsafe extern "C" fn(*mut XKeyEvent, *mut c_char, c_int, *mut c_ulong, *mut c_void) -> c_int;
// SAFETY: libX11's documented C prototype; calls carry their own SAFETY comment.
type FlushFn = unsafe extern "C" fn(*mut Display) -> c_int;
// SAFETY: libX11's documented C prototype; calls carry their own SAFETY comment.
type ErrorHandlerFn = unsafe extern "C" fn(*mut Display, *mut XErrorEvent) -> c_int;
// SAFETY: libX11's documented C prototype; calls carry their own SAFETY comment.
type SetErrorHandlerFn = unsafe extern "C" fn(Option<ErrorHandlerFn>) -> Option<ErrorHandlerFn>;
// SAFETY: libX11's documented C prototype; calls carry their own SAFETY comment.
type SetSelectionOwnerFn = unsafe extern "C" fn(*mut Display, c_ulong, c_ulong, c_ulong) -> c_int;
// SAFETY: libX11's documented C prototype; calls carry their own SAFETY comment.
type GetSelectionOwnerFn = unsafe extern "C" fn(*mut Display, c_ulong) -> c_ulong;
// SAFETY: libX11's documented C prototype; calls carry their own SAFETY comment.
type ConvertSelectionFn =
    unsafe extern "C" fn(*mut Display, c_ulong, c_ulong, c_ulong, c_ulong, c_ulong) -> c_int;
// SAFETY: libX11's documented C prototype; calls carry their own SAFETY comment.
type GetWindowPropertyFn = unsafe extern "C" fn(
    *mut Display,
    c_ulong,
    c_ulong,
    c_long,
    c_long,
    c_int,
    c_ulong,
    *mut c_ulong,
    *mut c_int,
    *mut c_ulong,
    *mut c_ulong,
    *mut *mut u8,
) -> c_int;
// SAFETY: libX11's documented C prototype; calls carry their own SAFETY comment.
type FreeFn = unsafe extern "C" fn(*mut c_void) -> c_int;
// SAFETY: libX11's documented C prototype; calls carry their own SAFETY comment.
type ChangePropertyFn = unsafe extern "C" fn(
    *mut Display,
    c_ulong,
    c_ulong,
    c_ulong,
    c_int,
    c_int,
    *const u8,
    c_int,
) -> c_int;
// SAFETY: libX11's documented C prototype; calls carry their own SAFETY comment.
type SendEventFn = unsafe extern "C" fn(*mut Display, c_ulong, c_int, c_long, *mut XEvent) -> c_int;

/// libX11 function table plus the `dlopen` handle that owns the library.
///
/// Handles created through the table ([`DisplayHandle`], [`WindowHandle`],
/// [`GcHandle`], [`ImageHandle`]) borrow it, so none can outlive the library.
struct Xlib {
    handle: *mut c_void,
    open_display: OpenDisplayFn,
    close_display: CloseDisplayFn,
    default_screen: DefaultScreenFn,
    root_window: RootWindowFn,
    default_visual: DefaultVisualFn,
    default_depth: DefaultDepthFn,
    create_simple_window: CreateSimpleWindowFn,
    store_name: StoreNameFn,
    select_input: SelectInputFn,
    set_wm_normal_hints: SetWmNormalHintsFn,
    map_window: MapWindowFn,
    resize_window: ResizeWindowFn,
    set_input_focus: SetInputFocusFn,
    destroy_window: DestroyWindowFn,
    intern_atom: InternAtomFn,
    set_wm_protocols: SetWmProtocolsFn,
    create_gc: CreateGcFn,
    free_gc: FreeGcFn,
    create_image: CreateImageFn,
    init_image: InitImageFn,
    destroy_image: DestroyImageFn,
    put_image: PutImageFn,
    pending: PendingFn,
    next_event: NextEventFn,
    connection_number: ConnectionNumberFn,
    lookup_string: LookupStringFn,
    flush: FlushFn,
    set_error_handler: SetErrorHandlerFn,
    set_selection_owner: SetSelectionOwnerFn,
    get_selection_owner: GetSelectionOwnerFn,
    convert_selection: ConvertSelectionFn,
    get_window_property: GetWindowPropertyFn,
    free: FreeFn,
    change_property: ChangePropertyFn,
    send_event: SendEventFn,
}

impl Xlib {
    /// Open libX11 for GUI mode. Headless code never calls this.
    fn load() -> io::Result<Self> {
        Self::load_library(LIBX11, "libX11.so.6")
    }

    fn load_library(library: &[u8], library_name: &str) -> io::Result<Self> {
        // SAFETY: `library` is a NUL-terminated system library name and the
        // flags are the documented dlopen bits. `handle` is closed exactly
        // once, by `Drop` or by the missing-symbol path below.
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

        macro_rules! symbol {
            ($field:ident, $name:literal, $ty:ty, $signature:literal) => {
                let $field: $ty = {
                    let symbol_name = concat!($name, "\0");
                    // SAFETY: `handle` is the live libX11 handle returned by
                    // `dlopen` above and `symbol_name` is a NUL-terminated
                    // symbol name.
                    let raw = unsafe { dlsym(handle, symbol_name.as_ptr().cast()) };
                    if raw.is_null() {
                        let error = missing_symbol($name);
                        // SAFETY: `handle` is still owned here and has not been
                        // closed; release libX11 on this error path.
                        unsafe {
                            dlclose(handle);
                        }
                        return Err(error);
                    }
                    // SAFETY: libX11 exports `$name` with the `$signature`
                    // C signature, which is exactly the `$ty` function-pointer
                    // type; `raw` is that symbol's address. Function pointers
                    // and data pointers share a representation on the
                    // supported targets.
                    unsafe { std::mem::transmute::<*mut c_void, $ty>(raw) }
                };
            };
        }

        symbol!(
            open_display,
            "XOpenDisplay",
            OpenDisplayFn,
            "Display *XOpenDisplay(const char *)"
        );
        symbol!(
            close_display,
            "XCloseDisplay",
            CloseDisplayFn,
            "int XCloseDisplay(Display *)"
        );
        symbol!(
            default_screen,
            "XDefaultScreen",
            DefaultScreenFn,
            "int XDefaultScreen(Display *)"
        );
        symbol!(
            root_window,
            "XRootWindow",
            RootWindowFn,
            "Window XRootWindow(Display *, int)"
        );
        symbol!(
            default_visual,
            "XDefaultVisual",
            DefaultVisualFn,
            "Visual *XDefaultVisual(Display *, int)"
        );
        symbol!(
            default_depth,
            "XDefaultDepth",
            DefaultDepthFn,
            "int XDefaultDepth(Display *, int)"
        );
        symbol!(
            create_simple_window,
            "XCreateSimpleWindow",
            CreateSimpleWindowFn,
            "Window XCreateSimpleWindow(Display *, Window, int, int, unsigned int, unsigned int, unsigned int, unsigned long, unsigned long)"
        );
        symbol!(
            store_name,
            "XStoreName",
            StoreNameFn,
            "int XStoreName(Display *, Window, const char *)"
        );
        symbol!(
            select_input,
            "XSelectInput",
            SelectInputFn,
            "int XSelectInput(Display *, Window, long)"
        );
        symbol!(
            set_wm_normal_hints,
            "XSetWMNormalHints",
            SetWmNormalHintsFn,
            "void XSetWMNormalHints(Display *, Window, XSizeHints *)"
        );
        symbol!(
            map_window,
            "XMapWindow",
            MapWindowFn,
            "int XMapWindow(Display *, Window)"
        );
        symbol!(
            resize_window,
            "XResizeWindow",
            ResizeWindowFn,
            "int XResizeWindow(Display *, Window, unsigned int, unsigned int)"
        );
        symbol!(
            set_input_focus,
            "XSetInputFocus",
            SetInputFocusFn,
            "int XSetInputFocus(Display *, Window, int, Time)"
        );
        symbol!(
            destroy_window,
            "XDestroyWindow",
            DestroyWindowFn,
            "int XDestroyWindow(Display *, Window)"
        );
        symbol!(
            intern_atom,
            "XInternAtom",
            InternAtomFn,
            "Atom XInternAtom(Display *, const char *, int)"
        );
        symbol!(
            set_wm_protocols,
            "XSetWMProtocols",
            SetWmProtocolsFn,
            "int XSetWMProtocols(Display *, Window, Atom *, int)"
        );
        symbol!(
            create_gc,
            "XCreateGC",
            CreateGcFn,
            "GC XCreateGC(Display *, Drawable, unsigned long, XGCValues *)"
        );
        symbol!(free_gc, "XFreeGC", FreeGcFn, "int XFreeGC(Display *, GC)");
        symbol!(
            create_image,
            "XCreateImage",
            CreateImageFn,
            "XImage *XCreateImage(Display *, Visual *, unsigned int, int, int, char *, unsigned int, unsigned int, int, int)"
        );
        symbol!(
            init_image,
            "XInitImage",
            InitImageFn,
            "int XInitImage(XImage *)"
        );
        symbol!(
            destroy_image,
            "XDestroyImage",
            DestroyImageFn,
            "int XDestroyImage(XImage *)"
        );
        symbol!(
            put_image,
            "XPutImage",
            PutImageFn,
            "int XPutImage(Display *, Drawable, GC, XImage *, int, int, int, int, unsigned int, unsigned int)"
        );
        symbol!(pending, "XPending", PendingFn, "int XPending(Display *)");
        symbol!(
            next_event,
            "XNextEvent",
            NextEventFn,
            "int XNextEvent(Display *, XEvent *)"
        );
        symbol!(
            connection_number,
            "XConnectionNumber",
            ConnectionNumberFn,
            "int XConnectionNumber(Display *)"
        );
        symbol!(
            lookup_string,
            "XLookupString",
            LookupStringFn,
            "int XLookupString(XKeyEvent *, char *, int, KeySym *, XComposeStatus *)"
        );
        symbol!(flush, "XFlush", FlushFn, "int XFlush(Display *)");
        symbol!(
            set_error_handler,
            "XSetErrorHandler",
            SetErrorHandlerFn,
            "XErrorHandler XSetErrorHandler(XErrorHandler)"
        );
        symbol!(
            set_selection_owner,
            "XSetSelectionOwner",
            SetSelectionOwnerFn,
            "int XSetSelectionOwner(Display *, Atom, Window, Time)"
        );
        symbol!(
            get_selection_owner,
            "XGetSelectionOwner",
            GetSelectionOwnerFn,
            "Window XGetSelectionOwner(Display *, Atom)"
        );
        symbol!(
            convert_selection,
            "XConvertSelection",
            ConvertSelectionFn,
            "int XConvertSelection(Display *, Atom, Atom, Atom, Window, Time)"
        );
        symbol!(
            get_window_property,
            "XGetWindowProperty",
            GetWindowPropertyFn,
            "int XGetWindowProperty(Display *, Window, Atom, long, long, Bool, Atom, Atom *, int *, unsigned long *, unsigned long *, unsigned char **)"
        );
        symbol!(free, "XFree", FreeFn, "int XFree(void *)");
        symbol!(
            change_property,
            "XChangeProperty",
            ChangePropertyFn,
            "int XChangeProperty(Display *, Window, Atom, Atom, int, int, const unsigned char *, int)"
        );
        symbol!(
            send_event,
            "XSendEvent",
            SendEventFn,
            "Status XSendEvent(Display *, Window, Bool, long, XEvent *)"
        );

        Ok(Self {
            handle,
            open_display,
            close_display,
            default_screen,
            root_window,
            default_visual,
            default_depth,
            create_simple_window,
            store_name,
            select_input,
            set_wm_normal_hints,
            map_window,
            resize_window,
            set_input_focus,
            destroy_window,
            intern_atom,
            set_wm_protocols,
            create_gc,
            free_gc,
            create_image,
            init_image,
            destroy_image,
            put_image,
            pending,
            next_event,
            connection_number,
            lookup_string,
            flush,
            set_error_handler,
            set_selection_owner,
            get_selection_owner,
            convert_selection,
            get_window_property,
            free,
            change_property,
            send_event,
        })
    }
}

impl Drop for Xlib {
    fn drop(&mut self) {
        if self.handle.is_null() {
            return;
        }
        // SAFETY: `handle` came from `dlopen` and is closed exactly once here;
        // every display created through the table is dropped before it.
        unsafe {
            dlclose(self.handle);
        }
    }
}

fn dl_error_message() -> String {
    // SAFETY: `dlerror` returns null or a NUL-terminated string owned by the
    // dynamic loader; it is copied before the next loader call.
    let message = unsafe { dlerror() };
    if message.is_null() {
        return "unknown dynamic-loader error".to_string();
    }
    // SAFETY: the pointer was checked non-null and `dlerror` promises a valid
    // NUL-terminated string; it is copied immediately.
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

// SAFETY: `poll` is the POSIX C-ABI function; `PollFd` matches `struct
// pollfd` (int, short, short) and the count/timeout are plain values.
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
const FOCUS_IN: c_int = 9;
const FOCUS_OUT: c_int = 10;
const EXPOSE: c_int = 12;
const DESTROY_NOTIFY: c_int = 17;
const CONFIGURE_NOTIFY: c_int = 22;
const CLIENT_MESSAGE: c_int = 33;

const KEY_PRESS_MASK: c_long = 1 << 0;
const BUTTON_PRESS_MASK: c_long = 1 << 2;
const BUTTON_RELEASE_MASK: c_long = 1 << 3;
const POINTER_MOTION_MASK: c_long = 1 << 6;
const EXPOSURE_MASK: c_long = 1 << 15;
const STRUCTURE_NOTIFY_MASK: c_long = 1 << 17;
const FOCUS_CHANGE_MASK: c_long = 1 << 21;

const ZPIXMAP: c_int = 2;
const TRUE_COLOR: c_int = 4;
/// `PMinSize` from `X11/Xutil.h`: the `min_width`/`min_height` fields are set.
const PMIN_SIZE: c_long = 1 << 4;
const REVERT_TO_PARENT: c_int = 2;
const CURRENT_TIME: c_ulong = 0;
const LSB_FIRST: c_int = 0;
const MSB_FIRST: c_int = 1;

const KEY_ESCAPE: c_ulong = 0xff1b;
const KEY_SPACE: c_ulong = 0x0020;
const KEY_LEFT: c_ulong = 0xff51;
const KEY_UP: c_ulong = 0xff52;
const KEY_RIGHT: c_ulong = 0xff53;
const KEY_DOWN: c_ulong = 0xff54;
const KEY_F1: c_ulong = 0xffbe;
const KEY_BACKSPACE: c_ulong = 0xff08;
const KEY_DELETE: c_ulong = 0xffff;
const KEY_RETURN: c_ulong = 0xff0d;
const KEY_KP_ENTER: c_ulong = 0xff8d;
const KEY_TAB: c_ulong = 0xff09;
const KEY_PLUS: c_ulong = 0x002b;
const KEY_MINUS: c_ulong = 0x002d;
const KEY_KP_ADD: c_ulong = 0xffab;
const KEY_KP_SUBTRACT: c_ulong = 0xffad;
const KEY_INSERT: c_ulong = 0xff63;

const SHIFT_MASK: c_uint = 1 << 0;
const CONTROL_MASK: c_uint = 1 << 2;
const MOD1_MASK: c_uint = 1 << 3;

#[derive(Clone, Copy, Debug)]
struct ClipboardAtoms {
    clipboard: c_ulong,
    utf8: c_ulong,
    targets: c_ulong,
    paste_prop: c_ulong,
    incr: c_ulong,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum KeyAction {
    Key(Key),
    Paste,
}

const WINDOW_TITLE: &str = "MTRgraph";

/// Build the window title. The UI exposes the target name; this sanitizer
/// keeps the X11 title ASCII and bounded, replacing control and non-ASCII
/// characters with `?`.
fn window_title(target: Option<&str>) -> String {
    let Some(target) = target else {
        return WINDOW_TITLE.to_string();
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
        WINDOW_TITLE.to_string()
    } else {
        format!("MTRgraph - {clean}")
    }
}

/// Clamp a client size up to the UI minimum without shrinking a dimension that
/// is already large enough.
fn clamped_client_size(width: u32, height: u32, minimum: (u32, u32)) -> (u32, u32) {
    (width.max(minimum.0), height.max(minimum.1))
}

/// Build the `WM_NORMAL_HINTS` minimum size for the UI's current scale.
fn minimum_size_hints(width: u32, height: u32) -> XSizeHints {
    XSizeHints {
        flags: PMIN_SIZE,
        min_width: c_int::try_from(width).unwrap_or(c_int::MAX),
        min_height: c_int::try_from(height).unwrap_or(c_int::MAX),
        ..XSizeHints::default()
    }
}

/// Run the X11 event loop until the app asks to quit, returning the final UI
/// state so the caller can inspect the screenshot outcome.
pub fn run(app: UiApp, width: u32, height: u32) -> io::Result<UiApp> {
    // GUI mode is the only place libX11 is loaded. Headless paths never reach
    // `run` and therefore never call `dlopen`.
    let xlib = Xlib::load()?;
    LAST_X_ERROR.store(0, Ordering::Relaxed);
    // SAFETY: XSetErrorHandler takes a process-wide Xlib callback with the
    // documented signature. `record_x_error` only reads the event's error code
    // and never allocates or unwinds; `ErrorHandlerGuard` restores the
    // previous handler before `xlib` is unloaded.
    let previous_handler = unsafe { (xlib.set_error_handler)(Some(record_x_error)) };
    struct ErrorHandlerGuard<'a> {
        xlib: &'a Xlib,
        previous: Option<ErrorHandlerFn>,
    }
    impl Drop for ErrorHandlerGuard<'_> {
        fn drop(&mut self) {
            // SAFETY: Restores the previous Xlib error handler while `xlib`
            // is still loaded.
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
    // SAFETY: `display_c` is a valid NUL-terminated string for the duration of
    // the call; null would mean the default display, which we never pass.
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
    // SAFETY: as above; screen is the display's default screen index.
    let root = unsafe { (xlib.root_window)(display.display, screen) };
    // SAFETY: as above.
    let visual = unsafe { (xlib.default_visual)(display.display, screen) };
    // SAFETY: as above.
    let depth = unsafe { (xlib.default_depth)(display.display, screen) };
    check_visual(visual, depth)?;

    let (min_width, min_height) = app.minimum_window_size();
    let width = width.max(min_width).max(1);
    let height = height.max(min_height).max(1);
    // SAFETY: display/root are live handles; width/height are plain values and
    // the colors are numeric pixel values.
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

    let title = CString::new(window_title(Some(&app.target_name())))
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "window title contains a NUL"))?;
    // SAFETY: title is a live NUL-terminated string and window is a live X11
    // window created above.
    unsafe {
        (xlib.store_name)(display.display, window.window, title.as_ptr());
    }

    let mask = KEY_PRESS_MASK
        | BUTTON_PRESS_MASK
        | BUTTON_RELEASE_MASK
        | POINTER_MOTION_MASK
        | EXPOSURE_MASK
        | STRUCTURE_NOTIFY_MASK
        | FOCUS_CHANGE_MASK;
    // SAFETY: display and window are live handles; the mask is a plain long.
    unsafe {
        (xlib.select_input)(display.display, window.window, mask);
    }

    let wm_protocols = intern_atom(&xlib, display.display, b"WM_PROTOCOLS\0")?;
    let wm_delete = intern_atom(&xlib, display.display, b"WM_DELETE_WINDOW\0")?;
    let mut delete_atom = wm_delete;
    // SAFETY: `delete_atom` points to one initialized Atom and the count is 1;
    // display/window are live handles.
    let protocols_ok =
        unsafe { (xlib.set_wm_protocols)(display.display, window.window, &mut delete_atom, 1) };
    if protocols_ok == 0 {
        return Err(io::Error::other(
            "XSetWMProtocols failed; the window manager close button is unavailable",
        ));
    }

    // SAFETY: display and window are live handles; zero mask and null values
    // request the default graphics context.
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

    // Publish the scale-aware minimum before the window becomes visible so a
    // window manager can enforce it. Under a bare X server the same minimum is
    // enforced from ConfigureNotify below.
    let mut hints = minimum_size_hints(min_width, min_height);
    // SAFETY: display/window are live handles; `hints` is an owned, correctly
    // aligned XSizeHints whose only flagged fields are min_width/min_height.
    // XSetWMNormalHints copies the values into the window's property.
    unsafe {
        (xlib.set_wm_normal_hints)(display.display, window.window, &mut hints);
    }

    // SAFETY: display and window are live handles.
    unsafe {
        (xlib.map_window)(display.display, window.window);
        // A bare X server has no window manager to assign focus; give the
        // single application window keyboard focus explicitly. Under a real WM
        // this is still a normal focus request for a newly mapped window.
        (xlib.set_input_focus)(
            display.display,
            window.window,
            REVERT_TO_PARENT,
            CURRENT_TIME,
        );
        (xlib.flush)(display.display);
    }

    let clipboard_atoms = ClipboardAtoms {
        clipboard: intern_atom(&xlib, display.display, b"CLIPBOARD\0").unwrap_or(0),
        utf8: intern_atom(&xlib, display.display, b"UTF8_STRING\0").unwrap_or(0),
        targets: intern_atom(&xlib, display.display, b"TARGETS\0").unwrap_or(0),
        paste_prop: intern_atom(&xlib, display.display, b"MTRG_CLIPBOARD\0").unwrap_or(0),
        incr: intern_atom(&xlib, display.display, b"INCR\0").unwrap_or(0),
    };
    let mut clipboard_text = String::new();
    let mut published_minimum = (min_width, min_height);
    let mut app = app;
    // Align the app's internal canvas size with the OS window even before the
    // first ConfigureNotify arrives.
    let _ = app.handle(UiEvent::Resize { width, height });

    let mut canvas = Canvas::new(width, height);
    let mut image: Option<ImageHandle<'_>> = None;
    let mut dirty = true;
    let mut window_destroyed = false;
    let stop = super::install_stop_flag();

    while !app.wants_quit() {
        if stop.load(std::sync::atomic::Ordering::Relaxed) {
            break;
        }

        // SAFETY: display is a live Display; XPending only inspects its queue.
        let pending = unsafe { (xlib.pending)(display.display) };
        let timeout = if pending > 0 { 0 } else { 33 };
        // SAFETY: the connection number belongs to the live display; `pfd` is
        // owned stack storage and the count is 1.
        let fd = unsafe { (xlib.connection_number)(display.display) };
        let mut poll_fd = PollFd {
            fd,
            events: POLLIN,
            revents: 0,
        };
        // SAFETY: `poll_fd` points to one initialized pollfd; the count is 1
        // and the timeout is milliseconds.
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
        if ready > 0 && poll_fd.revents & (POLLERR | POLLHUP | POLLNVAL) != 0 && pending == 0 {
            return Err(io::Error::new(
                io::ErrorKind::ConnectionAborted,
                "the X11 server closed the display connection",
            ));
        }

        // Drain a bounded batch so an event storm cannot starve timers or the
        // update/repaint path.
        let mut processed = 0u32;
        while processed < 512 {
            // SAFETY: display is live; XPending reports queued events.
            if unsafe { (xlib.pending)(display.display) } <= 0 {
                break;
            }
            let mut event = XEvent { bytes: [0; 192] };
            // SAFETY: `event` is owned, 8-byte-aligned storage of the size
            // Xlib writes for a core event; XNextEvent fills exactly one.
            unsafe {
                (xlib.next_event)(display.display, &mut event);
            }
            if dispatch_event(
                &xlib,
                &mut app,
                display.display,
                window.window,
                &mut event,
                wm_protocols,
                wm_delete,
                clipboard_atoms,
                &clipboard_text,
                &mut window_destroyed,
            ) {
                dirty = true;
            }
            if let Some(text) = app.take_clipboard_text() {
                publish_clipboard(
                    &xlib,
                    display.display,
                    window.window,
                    clipboard_atoms.clipboard,
                    &mut clipboard_text,
                    text,
                );
            }
            processed += 1;
            if app.wants_quit() {
                break;
            }
        }

        // A close event may arrive before this iteration's paint; never draw
        // into a window that a WM or another client already destroyed.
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
                clipboard_atoms.clipboard,
                &mut clipboard_text,
                text,
            );
        }
        if apply_window_command(&xlib, &mut app, display.display, window.window) {
            dirty = true;
        }

        // If the user changed font size / UI scale at runtime, update
        // WM_NORMAL_HINTS and enlarge the window if it is now below the new
        // minimum.
        let current_minimum = app.minimum_window_size();
        if current_minimum != published_minimum {
            published_minimum = current_minimum;
            let mut hints = minimum_size_hints(current_minimum.0, current_minimum.1);
            // SAFETY: display/window are live handles; `hints` is an owned
            // XSizeHints whose only flagged fields are min_width/min_height.
            unsafe {
                (xlib.set_wm_normal_hints)(display.display, window.window, &mut hints);
            }
            let clamped = clamped_client_size(canvas.width(), canvas.height(), current_minimum);
            if clamped != (canvas.width(), canvas.height()) {
                let _ = app.handle(UiEvent::Resize {
                    width: clamped.0,
                    height: clamped.1,
                });
                // SAFETY: display and window are live handles; clamped
                // dimensions are non-zero.
                unsafe {
                    (xlib.resize_window)(display.display, window.window, clamped.0, clamped.1);
                    (xlib.flush)(display.display);
                }
                dirty = true;
            }
        }

        // The UI marks the title dirty only when tabs are added, switched, or
        // closed; update the WM name then instead of allocating every frame.
        if let Some(title) = app.take_title_update() {
            if let Ok(title) = CString::new(window_title(Some(&title))) {
                // SAFETY: display/window are live handles and `title` is an
                // owned NUL-terminated buffer that outlives the call.
                unsafe {
                    (xlib.store_name)(display.display, window.window, title.as_ptr());
                }
            }
        }

        if dirty || app.needs_redraw() {
            app.draw(&mut canvas);
            sync_image(&xlib, &mut image, display.display, visual, depth, &canvas)?;
            if let Some(image) = image.as_ref() {
                // SAFETY: display/window/gc are live handles; the image points
                // at the canvas pixels, whose buffer/dimensions were just
                // verified by `sync_image`.
                unsafe {
                    (xlib.put_image)(
                        display.display,
                        window.window,
                        gc.gc,
                        image.image,
                        0,
                        0,
                        0,
                        0,
                        canvas.width(),
                        canvas.height(),
                    );
                    (xlib.flush)(display.display);
                }
            }
            app.after_draw(&canvas);
            dirty = false;
        } else {
            // Keep the screenshot/auto-exit deadline alive even when the
            // monitor has no new frames to show.
            app.after_draw(&canvas);
        }
    }

    drop(image);
    if window_destroyed {
        // The X server or another client destroyed the window; avoid a second
        // XDestroyWindow on a stale ID during teardown.
        window.window = 0;
    }
    let last_error = LAST_X_ERROR.load(Ordering::Relaxed);
    if last_error != 0 && last_error != BAD_WINDOW && last_error != BAD_DRAWABLE {
        return Err(io::Error::other(format!(
            "X11 request failed with protocol error code {last_error}"
        )));
    }
    drop(gc);
    drop(window);
    drop(display);
    Ok(app)
}

fn intern_atom(xlib: &Xlib, display: *mut Display, name: &[u8]) -> io::Result<c_ulong> {
    // SAFETY: display is a live Display and `name` is a NUL-terminated byte
    // string; only_if_exists is false so the atom is created as needed.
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
    // SAFETY: the pointer comes from XDefaultVisual and is owned by the live
    // Display; reading its immutable fields for this call is valid.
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

/// Apply a pending UI window command. Only `ResetSize` acts on X11; the
/// custom titlebar's minimize/maximize commands are Windows-only today.
fn apply_window_command(
    xlib: &Xlib,
    app: &mut UiApp,
    display: *mut Display,
    window: c_ulong,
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
            // SAFETY: display and window are live handles owned by `run`;
            // width/height are plain non-zero values.
            unsafe {
                (xlib.resize_window)(display, window, width, height);
                (xlib.flush)(display);
            }
            true
        }
        WindowCommand::Close | WindowCommand::Minimize | WindowCommand::ToggleMaximize => false,
    }
}

fn publish_clipboard(
    xlib: &Xlib,
    display: *mut Display,
    window: c_ulong,
    atom_clipboard: c_ulong,
    clipboard_text: &mut String,
    text: String,
) {
    *clipboard_text = text;
    if atom_clipboard != 0 {
        // SAFETY: display and window are live handles; setting the
        // CLIPBOARD selection owner is a core X11 request.
        unsafe {
            (xlib.set_selection_owner)(display, atom_clipboard, window, CURRENT_TIME);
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
    const MAX_CLIPBOARD_WORDS: c_long = 1024; // 4096 bytes
    const MAX_CLIPBOARD_BYTES: usize = 4096;
    let mut actual_type: c_ulong = 0;
    let mut actual_format: c_int = 0;
    let mut nitems: c_ulong = 0;
    let mut bytes_after: c_ulong = 0;
    let mut prop: *mut u8 = ptr::null_mut();
    // SAFETY: display and window are live handles; all output pointers refer
    // to owned stack locals; `delete = 1` removes the temporary property on
    // read, and any non-null Xlib buffer is freed via XFree below.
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
        // SAFETY: XGetWindowProperty succeeded with 8-bit format and returned
        // `nitems` bytes at `prop`; `len <= nitems` and `prop` remains valid
        // until XFree immediately below.
        let bytes = unsafe { std::slice::from_raw_parts(prop, len) };
        Some(String::from_utf8_lossy(bytes).into_owned())
    } else {
        None
    };
    // SAFETY: `prop` is non-null and was allocated by XGetWindowProperty.
    unsafe {
        (xlib.free)(prop.cast());
    }
    text
}

#[allow(clippy::too_many_arguments)]
fn dispatch_event(
    xlib: &Xlib,
    app: &mut UiApp,
    display: *mut Display,
    window: c_ulong,
    event: &mut XEvent,
    wm_protocols: c_ulong,
    wm_delete: c_ulong,
    atoms: ClipboardAtoms,
    clipboard_text: &str,
    window_destroyed: &mut bool,
) -> bool {
    // SAFETY: every XEvent starts with an int event type; the buffer is at
    // least as large and aligned as an int.
    let event_type = unsafe { *(event as *const XEvent as *const c_int) };
    match event_type {
        EXPOSE => true,
        CONFIGURE_NOTIFY => {
            // SAFETY: XNextEvent wrote an XConfigureEvent for this type; the
            // buffer is large and aligned enough and the struct is repr(C)
            // with Xlib's documented layout.
            let configure = unsafe { &*(event as *const XEvent as *const XConfigureEvent) };
            let width = u32::try_from(configure.width).unwrap_or(0);
            let height = u32::try_from(configure.height).unwrap_or(0);
            let (min_width, min_height) = app.minimum_window_size();
            // A bare X server has no window manager to honour WM_NORMAL_HINTS,
            // so clamp an undersized client area here. Never forward the
            // undersized dimensions to the UI and never repaint at them: the
            // server answers with a ConfigureNotify at the clamped size, which
            // is then handled normally. A zero size is an unmapped/withdrawn
            // window and must not be fought with a resize request.
            let clamped = clamped_client_size(width, height, (min_width, min_height));
            if width > 0 && height > 0 && clamped != (width, height) {
                // SAFETY: display and window are live X11 handles created by
                // `run`; the clamped dimensions come from the UI and fit the
                // unsigned-int arguments. XResizeWindow only queues a request.
                unsafe {
                    (xlib.resize_window)(display, window, clamped.0, clamped.1);
                }
                return false;
            }
            let _ = app.handle(UiEvent::Resize { width, height });
            true
        }
        MOTION_NOTIFY => {
            // SAFETY: XNextEvent wrote an XMotionEvent for this type; layout
            // mirrors Xlib's documented struct.
            let motion = unsafe { &*(event as *const XEvent as *const XMotionEvent) };
            app.handle(UiEvent::MouseMove {
                x: motion.x,
                y: motion.y,
            })
        }
        BUTTON_PRESS => {
            // SAFETY: XNextEvent wrote an XButtonEvent for this type; layout
            // mirrors Xlib's documented struct.
            let button = unsafe { &*(event as *const XEvent as *const XButtonEvent) };
            match button.button {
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
            }
        }
        BUTTON_RELEASE => {
            // SAFETY: XNextEvent wrote an XButtonEvent for this type.
            let button = unsafe { &*(event as *const XEvent as *const XButtonEvent) };
            (1..=3).contains(&button.button)
                && app.handle(UiEvent::MouseUp {
                    x: button.x,
                    y: button.y,
                    button: mouse_button(button.button),
                })
        }
        KEY_PRESS => {
            // SAFETY: XNextEvent wrote an XKeyEvent for this type; layout
            // mirrors Xlib's documented struct.
            let state = unsafe { (*(event as *const XEvent as *const XKeyEvent)).state };
            let mut buffer = [0_u8; 8];
            let mut keysym: c_ulong = 0;
            // SAFETY: `event` is a unique mutable reference to the owned event
            // buffer and `buffer`/`keysym` are owned stack values; the compose
            // status is intentionally null (no XIM in v1).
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
            match keysym_to_action(keysym, &buffer[..count], state) {
                Some(KeyAction::Key(key)) => app.handle(UiEvent::Key { key }),
                Some(KeyAction::Paste) => {
                    if app.accepts_paste() && atoms.clipboard != 0 && atoms.paste_prop != 0 {
                        // SAFETY: display is live and `atoms.clipboard` is an
                        // interned atom on it.
                        let owner = unsafe { (xlib.get_selection_owner)(display, atoms.clipboard) };
                        if owner == window {
                            return app.paste(clipboard_text);
                        }
                        if owner != 0 {
                            let target = if atoms.utf8 != 0 {
                                atoms.utf8
                            } else {
                                XA_STRING
                            };
                            // SAFETY: display and window are live handles and
                            // all atoms came from this display.
                            unsafe {
                                (xlib.convert_selection)(
                                    display,
                                    atoms.clipboard,
                                    target,
                                    atoms.paste_prop,
                                    window,
                                    CURRENT_TIME,
                                );
                                (xlib.flush)(display);
                            }
                        }
                    }
                    false
                }
                None => false,
            }
        }
        FOCUS_IN => app.handle(UiEvent::Focus(true)),
        FOCUS_OUT => app.handle(UiEvent::Focus(false)),
        CLIENT_MESSAGE => {
            // SAFETY: XNextEvent wrote an XClientMessageEvent for this type.
            let client = unsafe { &*(event as *const XEvent as *const XClientMessageEvent) };
            if client.message_type == wm_protocols && client.data[0] as c_ulong == wm_delete {
                app.handle(UiEvent::Close);
            }
            false
        }
        DESTROY_NOTIFY => {
            // SAFETY: XNextEvent wrote an XDestroyWindowEvent for this type.
            let _destroy = unsafe { &*(event as *const XEvent as *const XDestroyWindowEvent) };
            *window_destroyed = true;
            app.handle(UiEvent::Close);
            false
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
                    // SAFETY: `targets` is an owned stack array of 3 Atoms;
                    // `display` and `req.requestor` come from the live X event.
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
                } else if (atoms.utf8 != 0 && req.target == atoms.utf8) || req.target == XA_STRING {
                    let bytes = clipboard_text.as_bytes();
                    let len = i32::try_from(bytes.len()).unwrap_or(i32::MAX);
                    // SAFETY: `bytes` points to valid UTF-8 owned by the event
                    // loop for the duration of this synchronous XChangeProperty.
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
                }
            }
            // SAFETY: `reply` is an aligned 192-byte XEvent buffer large enough
            // for `XSelectionEvent`.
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
            false
        }
        SELECTION_NOTIFY => {
            // SAFETY: XNextEvent wrote an XSelectionEvent for this type.
            let sel = unsafe { &*(event as *const XEvent as *const XSelectionEvent) };
            if sel.selection != atoms.clipboard {
                return false;
            }
            if sel.property == 0 {
                // If the clipboard owner does not serve UTF8_STRING, retry once
                // with legacy XA_STRING.
                if atoms.utf8 != 0 && sel.target == atoms.utf8 && atoms.paste_prop != 0 {
                    // SAFETY: display and window are live handles and all atoms
                    // were interned on this display.
                    unsafe {
                        (xlib.convert_selection)(
                            display,
                            atoms.clipboard,
                            XA_STRING,
                            atoms.paste_prop,
                            window,
                            CURRENT_TIME,
                        );
                        (xlib.flush)(display);
                    }
                }
                return false;
            }
            if let Some(text) = read_x11_property(xlib, display, window, sel.property, atoms.incr) {
                return app.paste(&text);
            }
            false
        }
        _ => false,
    }
}

fn mouse_button(button: c_uint) -> MouseButton {
    match button {
        1 => MouseButton::Left,
        2 => MouseButton::Middle,
        _ => MouseButton::Right,
    }
}

/// Translate an X keysym, `XLookupString` text, and modifier mask into a UI key
/// action.
fn keysym_to_action(keysym: c_ulong, text: &[u8], state: c_uint) -> Option<KeyAction> {
    let ctrl = (state & CONTROL_MASK) != 0;
    let shift = (state & SHIFT_MASK) != 0;
    let alt = (state & MOD1_MASK) != 0;
    if ctrl && !alt {
        return match keysym {
            0x61 | 0x41 => Some(KeyAction::Key(Key::SelectAll)), // Ctrl+A
            0x63 | 0x43 => Some(KeyAction::Key(Key::Copy)),      // Ctrl+C
            0x78 | 0x58 => Some(KeyAction::Key(Key::Cut)),       // Ctrl+X
            0x76 | 0x56 => Some(KeyAction::Paste),               // Ctrl+V
            KEY_INSERT if !shift => Some(KeyAction::Key(Key::Copy)), // Ctrl+Insert
            _ => None,
        };
    }
    if shift && !ctrl && !alt {
        return match keysym {
            KEY_INSERT => Some(KeyAction::Paste),         // Shift+Insert
            KEY_DELETE => Some(KeyAction::Key(Key::Cut)), // Shift+Delete
            _ => keysym_to_key(keysym, text).map(KeyAction::Key),
        };
    }
    if alt {
        return None;
    }
    keysym_to_key(keysym, text).map(KeyAction::Key)
}

/// Translate an X keysym plus `XLookupString` text into the platform-neutral
/// key set.
fn keysym_to_key(keysym: c_ulong, text: &[u8]) -> Option<Key> {
    match keysym {
        KEY_ESCAPE => return Some(Key::Escape),
        KEY_SPACE => return Some(Key::Space),
        KEY_LEFT => return Some(Key::Left),
        KEY_RIGHT => return Some(Key::Right),
        KEY_UP => return Some(Key::Up),
        KEY_DOWN => return Some(Key::Down),
        KEY_F1 => return Some(Key::F1),
        KEY_BACKSPACE => return Some(Key::Backspace),
        KEY_DELETE => return Some(Key::Delete),
        KEY_RETURN | KEY_KP_ENTER => return Some(Key::Enter),
        KEY_TAB => return Some(Key::Tab),
        KEY_PLUS | KEY_KP_ADD => return Some(Key::Plus),
        KEY_MINUS | KEY_KP_SUBTRACT => return Some(Key::Minus),
        _ => {}
    }

    let byte = text.iter().copied().find(|byte| *byte != 0).or_else(|| {
        // Latin-1 printable keysyms for keys without a text translation.
        (0x20..=0x7e).contains(&keysym).then_some(keysym as u8)
    })?;
    if byte.is_ascii_control() {
        return None;
    }
    match byte {
        b'+' => Some(Key::Plus),
        b'-' => Some(Key::Minus),
        _ => Some(Key::Char(char::from(byte))),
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
        // SAFETY: the handle was returned by XOpenDisplay and is closed exactly
        // once here; all windows and GCs are dropped before this guard. The
        // borrowed table keeps libX11 loaded until after this drop.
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
        // SAFETY: display is live (DisplayHandle drops later) and window was
        // created on it and not destroyed elsewhere.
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
        // SAFETY: the GC was created on this display and is freed exactly once.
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
        // SAFETY: `image` was returned by XCreateImage. Its `data` field points
        // at Rust-owned canvas memory, which Xlib must never free, so it is
        // cleared before XDestroyImage. `XDestroyImage` then frees only the
        // XImage structure (and any Xlib-owned obdata).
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
    // Dropping the old image clears `data` first, so canvas reallocation is
    // safe even though the image wrapped the previous buffer.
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
    // The canvas stores native-endian 0x00RRGGBB words. On little-endian that
    // is B,G,R,0 byte order, which Xlib reads with LSBFirst.
    let byte_order = if cfg!(target_endian = "little") {
        LSB_FIRST
    } else {
        MSB_FIRST
    };
    // SAFETY: `data` points at `width * height` initialized u32 pixels owned
    // by `canvas`, which outlives this image (the image is dropped before the
    // canvas and recreated if the buffer moves). Width/height/stride are
    // checked conversions and the visual/depth came from the same display.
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
    // Some Xlib implementations normalize the image byte order field; set it
    // to the client buffer's native order and reinitialize the image functions
    // so XPutImage interprets the canvas bytes correctly.
    // SAFETY: `image` is a live XImage returned above with valid geometry and
    // an owned data pointer; XInitImage only initializes its function table.
    let initialized = unsafe {
        (*image).byte_order = byte_order;
        (xlib.init_image)(image)
    };
    if initialized == 0 {
        // SAFETY: Clear the Rust-owned data pointer before destroying the
        // image, exactly as in ImageHandle::drop.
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
    fn special_keysyms_map_to_named_keys() {
        let cases = [
            (KEY_ESCAPE, Key::Escape),
            (KEY_SPACE, Key::Space),
            (KEY_LEFT, Key::Left),
            (KEY_RIGHT, Key::Right),
            (KEY_UP, Key::Up),
            (KEY_DOWN, Key::Down),
            (KEY_F1, Key::F1),
            (KEY_BACKSPACE, Key::Backspace),
            (KEY_DELETE, Key::Delete),
            (KEY_RETURN, Key::Enter),
            (KEY_KP_ENTER, Key::Enter),
            (KEY_TAB, Key::Tab),
            (KEY_PLUS, Key::Plus),
            (KEY_KP_ADD, Key::Plus),
            (KEY_MINUS, Key::Minus),
            (KEY_KP_SUBTRACT, Key::Minus),
        ];
        for (keysym, expected) in cases {
            assert_eq!(keysym_to_key(keysym, &[]), Some(expected));
        }
    }

    #[test]
    fn printable_text_and_latin1_keysyms_map_to_chars() {
        assert_eq!(keysym_to_key(0x61, b"a"), Some(Key::Char('a')));
        assert_eq!(keysym_to_key(0x41, b"A"), Some(Key::Char('A')));
        assert_eq!(keysym_to_key(0x31, b"1"), Some(Key::Char('1')));
        assert_eq!(keysym_to_key(0x78, &[]), Some(Key::Char('x')));
        assert_eq!(keysym_to_key(0x3d, b"+"), Some(Key::Plus));
        assert_eq!(keysym_to_key(0x3d, b"-"), Some(Key::Minus));
        assert_eq!(keysym_to_key(KEY_BACKSPACE, b"\x08"), Some(Key::Backspace));
        assert_eq!(keysym_to_key(KEY_DELETE, &[]), Some(Key::Delete));
        assert_eq!(keysym_to_key(0x00, b"\x01"), None);
        assert_eq!(keysym_to_key(0xffbe, &[]), Some(Key::F1));
        assert_eq!(keysym_to_key(0xffbf, &[]), None);
    }

    #[test]
    fn modifier_shortcuts_map_clipboard_and_ignore_alt() {
        assert_eq!(
            keysym_to_action(0x76, b"\x16", CONTROL_MASK),
            Some(KeyAction::Paste)
        );
        assert_eq!(
            keysym_to_action(0x56, b"\x16", CONTROL_MASK | SHIFT_MASK),
            Some(KeyAction::Paste)
        );
        assert_eq!(
            keysym_to_action(KEY_INSERT, &[], SHIFT_MASK),
            Some(KeyAction::Paste)
        );
        assert_eq!(
            keysym_to_action(0x63, b"\x03", CONTROL_MASK),
            Some(KeyAction::Key(Key::Copy))
        );
        assert_eq!(
            keysym_to_action(KEY_INSERT, &[], CONTROL_MASK),
            Some(KeyAction::Key(Key::Copy))
        );
        assert_eq!(
            keysym_to_action(0x78, b"\x18", CONTROL_MASK),
            Some(KeyAction::Key(Key::Cut))
        );
        assert_eq!(
            keysym_to_action(KEY_DELETE, &[], SHIFT_MASK),
            Some(KeyAction::Key(Key::Cut))
        );
        assert_eq!(
            keysym_to_action(0x61, b"\x01", CONTROL_MASK),
            Some(KeyAction::Key(Key::SelectAll))
        );
        // Alt or Ctrl+Alt must not trigger clipboard shortcuts.
        assert_eq!(keysym_to_action(0x76, &[], CONTROL_MASK | MOD1_MASK), None);
        assert_eq!(keysym_to_action(0x61, b"a", MOD1_MASK), None);
        // Unmapped Ctrl+key must not fall back to a printable keysym.
        assert_eq!(keysym_to_action(0x72, &[], CONTROL_MASK), None);
        // Normal typing passes through untouched.
        assert_eq!(
            keysym_to_action(0x61, b"a", 0),
            Some(KeyAction::Key(Key::Char('a')))
        );
    }

    #[test]
    fn window_titles_are_ascii_sanitized() {
        assert_eq!(window_title(None), "MTRgraph");
        assert_eq!(window_title(Some("")), "MTRgraph");
        assert_eq!(window_title(Some("example.com")), "MTRgraph - example.com");
        assert_eq!(
            window_title(Some("bad\u{0007}\u{00e9}name")),
            "MTRgraph - bad??name"
        );
        let long = "a".repeat(200);
        let title = window_title(Some(&long));
        assert!(title.chars().count() <= "MTRgraph - ".chars().count() + 80);
        assert!(title.is_ascii());
    }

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
    fn client_size_clamps_only_undersized_dimensions() {
        assert_eq!(clamped_client_size(700, 500, (900, 600)), (900, 600));
        assert_eq!(clamped_client_size(1000, 500, (900, 600)), (1000, 600));
        assert_eq!(clamped_client_size(700, 700, (900, 600)), (900, 700));
        assert_eq!(clamped_client_size(900, 600, (900, 600)), (900, 600));
    }

    #[test]
    fn minimum_hints_set_only_the_minimum_size() {
        let hints = minimum_size_hints(900, 600);
        assert_eq!(hints.flags, PMIN_SIZE);
        assert_eq!((hints.min_width, hints.min_height), (900, 600));
        assert_eq!((hints.max_width, hints.max_height), (0, 0));
        assert_eq!((hints.base_width, hints.base_height), (0, 0));
        // Values wider than a C int saturate instead of wrapping negative.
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
