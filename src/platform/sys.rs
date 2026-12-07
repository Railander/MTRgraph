//! Shared OS helpers: local civil time, randomness, stop flag, PTR lookups,
//! and the per-user state/configuration directories.
//!
//! # Safety
//!
//! This module is on the crate's `unsafe` allowlist (see `PURPOSE.md` §9). The
//! unsafe surface is limited to genuinely required OS interfaces:
//!
//! - reading `struct tm` filled by `localtime_r` on Linux and converting
//!   `SystemTimeToTzSpecificLocalTime` results on Windows;
//! - `BCryptGenRandom` on Windows (Linux reads `/dev/urandom` through safe
//!   `std::fs`/`std::io`);
//! - installing a signal/console handler that only stores to a lock-free
//!   atomic;
//! - attaching a GUI-subsystem process to its parent console and opening
//!   `CONOUT$` only when a standard handle is missing;
//! - `getnameinfo` through a fixed, owned `sockaddr_in` and a fixed-size host
//!   buffer.
//!
//! Every pointer passed to the OS points at owned stack or process-lifetime
//! storage, every length comes from `size_of`/`slice::len`, and every block
//! carries a `SAFETY:` comment. No OS-owned pointer escapes this module.

#![allow(unsafe_code)]

use std::env;
#[cfg(target_os = "linux")]
use std::fs::File;
use std::io;
#[cfg(target_os = "linux")]
use std::io::Read;
use std::net::IpAddr;
use std::path::PathBuf;
use std::ptr;
use std::sync::Once;
#[cfg(target_os = "windows")]
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::timefmt::{self, CivilTime};

/// Local civil time for a Unix timestamp in milliseconds.
///
/// Uses `localtime_r` on Linux and `SystemTimeToTzSpecificLocalTime` on
/// Windows. Any failure (missing zone data, a date outside the C `time_t` or
/// Windows `SYSTEMTIME` range, or an invalid zone result) falls back to UTC so
/// callers always get a displayable value.
pub fn local_civil(unix_ms: u64) -> CivilTime {
    #[cfg(target_os = "linux")]
    {
        linux_local_civil(unix_ms)
    }
    #[cfg(target_os = "windows")]
    {
        windows_local_civil(unix_ms)
    }
    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    {
        timefmt::civil_from_unix_ms(unix_ms)
    }
}

/// A random 64-bit value from the OS.
///
/// Linux reads `/dev/urandom` through safe `std::fs`/`std::io`; Windows uses
/// `BCryptGenRandom` with the system-preferred RNG. A hashed clock/pid/counter
/// mix is used only if the OS path fails; it is suitable for probe tokens but
/// is not a cryptographic guarantee beyond the OS source.
pub fn random_u64() -> u64 {
    os_random().unwrap_or_else(fallback_random)
}

/// Create (or return) the process-wide SIGINT/console stop flag.
///
/// The flag is a process-lifetime singleton. The first call installs SIGINT
/// and SIGTERM handlers on Linux, or a `SetConsoleCtrlHandler` callback on
/// Windows. Handlers only store `true` into the atomic; they never allocate,
/// lock, or touch the filesystem.
pub fn install_stop_flag() -> &'static AtomicBool {
    HANDLERS.call_once(install_handlers);
    &STOP_FLAG
}

/// Per-user state directory for history files.
///
/// Windows: `%LOCALAPPDATA%\MTRgraph`. Unix:
/// `$XDG_STATE_HOME/mtrg` when it is an absolute path, otherwise
/// `$HOME/.local/state/mtrg`.
pub fn state_dir() -> io::Result<PathBuf> {
    #[cfg(target_os = "windows")]
    {
        let base = env::var_os("LOCALAPPDATA").ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                "LOCALAPPDATA is not set; cannot locate the state directory",
            )
        })?;
        Ok(PathBuf::from(base).join("MTRgraph"))
    }
    #[cfg(not(target_os = "windows"))]
    {
        if let Some(base) = env::var_os("XDG_STATE_HOME") {
            let base = PathBuf::from(base);
            if !base.as_os_str().is_empty() && base.is_absolute() {
                return Ok(base.join("mtrg"));
            }
        }
        let home = env::var_os("HOME")
            .filter(|value| !value.is_empty())
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::NotFound,
                    "HOME is not set; cannot locate the state directory",
                )
            })?;
        Ok(PathBuf::from(home)
            .join(".local")
            .join("state")
            .join("mtrg"))
    }
}

/// Per-user roaming configuration directory for persisted UI settings.
///
/// Windows: `%APPDATA%\MTRgraph` (the roaming AppData folder). Unix:
/// `$XDG_CONFIG_HOME/mtrg` when it is an absolute path, otherwise
/// `$HOME/.config/mtrg`. Only [`crate::state`] uses this directory; monitoring
/// data never goes here.
pub fn config_dir() -> io::Result<PathBuf> {
    #[cfg(target_os = "windows")]
    {
        let base = env::var_os("APPDATA").ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                "APPDATA is not set; cannot locate the configuration directory",
            )
        })?;
        Ok(PathBuf::from(base).join("MTRgraph"))
    }
    #[cfg(not(target_os = "windows"))]
    {
        if let Some(base) = env::var_os("XDG_CONFIG_HOME") {
            let base = PathBuf::from(base);
            if !base.as_os_str().is_empty() && base.is_absolute() {
                return Ok(base.join("mtrg"));
            }
        }
        let home = env::var_os("HOME")
            .filter(|value| !value.is_empty())
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::NotFound,
                    "HOME is not set; cannot locate the configuration directory",
                )
            })?;
        Ok(PathBuf::from(home).join(".config").join("mtrg"))
    }
}

// ---------------------------------------------------------------------------
// Local time
// ---------------------------------------------------------------------------

#[cfg(target_os = "linux")]
#[repr(C)]
struct Tm {
    tm_sec: std::ffi::c_int,
    tm_min: std::ffi::c_int,
    tm_hour: std::ffi::c_int,
    tm_mday: std::ffi::c_int,
    tm_mon: std::ffi::c_int,
    tm_year: std::ffi::c_int,
    tm_wday: std::ffi::c_int,
    tm_yday: std::ffi::c_int,
    tm_isdst: std::ffi::c_int,
    tm_gmtoff: std::ffi::c_long,
    tm_zone: *const std::ffi::c_char,
}

#[cfg(target_os = "linux")]
// SAFETY: `localtime_r` is a libc function with the documented glibc/musl ABI.
// The `Tm` layout above matches both implementations on 64-bit Linux, including
// the non-POSIX `tm_gmtoff`/`tm_zone` tail that `localtime_r` writes.
#[link(name = "c")]
unsafe extern "C" {
    fn localtime_r(timep: *const i64, result: *mut Tm) -> *mut Tm;
}

#[cfg(target_os = "linux")]
fn linux_local_civil(unix_ms: u64) -> CivilTime {
    let Ok(seconds) = i64::try_from(unix_ms / 1000) else {
        return timefmt::civil_from_unix_ms(unix_ms);
    };
    local_civil_seconds(seconds).map_or_else(
        || timefmt::civil_from_unix_ms(unix_ms),
        |(civil, _offset)| civil,
    )
}

/// Convert whole `time_t` seconds through `localtime_r`.
///
/// Returns the civil fields plus the zone offset in seconds. Negative values
/// (pre-1970) are valid. `None` means the C library rejected the timestamp or
/// returned fields outside the calendar ranges used by [`CivilTime`].
#[cfg(target_os = "linux")]
fn local_civil_seconds(seconds: i64) -> Option<(CivilTime, i32)> {
    let mut tm = std::mem::MaybeUninit::<Tm>::zeroed();
    // SAFETY: `tm` points to writable, correctly sized and aligned stack
    // storage for the duration of the call; `seconds` is a live local.
    let result = unsafe { localtime_r(&seconds, tm.as_mut_ptr()) };
    if result.is_null() {
        return None;
    }
    // SAFETY: `localtime_r` returned non-null, so it initialized all fields of
    // the `Tm` it was given.
    let tm = unsafe { tm.assume_init() };

    let year = tm.tm_year.checked_add(1900)?;
    let month = u32::try_from(tm.tm_mon.checked_add(1)?)
        .ok()
        .filter(|v| (1..=12).contains(v))?;
    let day = u32::try_from(tm.tm_mday)
        .ok()
        .filter(|v| (1..=31).contains(v))?;
    let hour = u32::try_from(tm.tm_hour).ok().filter(|v| *v < 24)?;
    let minute = u32::try_from(tm.tm_min).ok().filter(|v| *v < 60)?;
    // A leap second is reported as 60 by some libcs; clamp it to 59 because
    // CivilTime documents 0..=59.
    let second = u32::try_from(tm.tm_sec).ok().filter(|v| *v <= 60)?;
    let weekday = u8::try_from(tm.tm_wday).ok().filter(|v| *v < 7)?;
    let offset = i32::try_from(tm.tm_gmtoff).ok()?;
    if !(-172_800..=172_800).contains(&offset) {
        return None;
    }

    Some((
        CivilTime {
            year,
            month,
            day,
            hour,
            minute,
            second: second.min(59),
            weekday,
        },
        offset,
    ))
}

#[cfg(any(target_os = "windows", test))]
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct WinFileTime {
    low: u32,
    high: u32,
}

#[cfg(any(target_os = "windows", test))]
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct WinSystemTime {
    year: u16,
    month: u16,
    day_of_week: u16,
    day: u16,
    hour: u16,
    minute: u16,
    second: u16,
    milliseconds: u16,
}

/// Convert Unix milliseconds to a Windows `FILETIME` (100 ns units since
/// 1601-01-01). Returns `None` when the value cannot be represented.
#[cfg(any(target_os = "windows", test))]
fn unix_ms_to_filetime(unix_ms: u64) -> Option<WinFileTime> {
    const EPOCH_OFFSET_100NS: u128 = 116_444_736_000_000_000;
    let total = u128::from(unix_ms)
        .checked_mul(10_000)?
        .checked_add(EPOCH_OFFSET_100NS)?;
    let total = u64::try_from(total).ok()?;
    Some(WinFileTime {
        low: total as u32,
        high: (total >> 32) as u32,
    })
}

#[cfg(target_os = "windows")]
#[link(name = "kernel32")]
// SAFETY: All functions below are documented kernel32 C-ABI entry points. The
// declarations use the exact Windows types (`FILETIME`, `SYSTEMTIME`) and the
// system calling convention; callers pass pointers to owned stack values.
unsafe extern "system" {
    fn FileTimeToSystemTime(file_time: *const WinFileTime, system_time: *mut WinSystemTime) -> i32;
    fn SystemTimeToTzSpecificLocalTime(
        zone: *const std::ffi::c_void,
        universal: *const WinSystemTime,
        local: *mut WinSystemTime,
    ) -> i32;
    // SAFETY: The documented `PHANDLER_ROUTINE` ABI; `console_ctrl_handler`
    // has exactly this signature and stays valid for the process lifetime.
    fn SetConsoleCtrlHandler(
        handler: Option<unsafe extern "system" fn(u32) -> i32>,
        add: i32,
    ) -> i32;
    fn AttachConsole(process_id: u32) -> i32;
    fn GetStdHandle(std_handle: u32) -> *mut std::ffi::c_void;
    fn SetStdHandle(std_handle: u32, handle: *mut std::ffi::c_void) -> i32;
    fn CreateFileW(
        file_name: *const u16,
        desired_access: u32,
        share_mode: u32,
        security_attributes: *mut std::ffi::c_void,
        creation_disposition: u32,
        flags_and_attributes: u32,
        template_file: *mut std::ffi::c_void,
    ) -> *mut std::ffi::c_void;
    fn CloseHandle(handle: *mut std::ffi::c_void) -> i32;
}

/// Give a GUI-subsystem process the text handles of the terminal that started
/// it.
///
/// Explorer starts the GUI with no console, so nothing is allocated and no
/// window flashes. A run from a shell attaches to the parent console and, only
/// where the standard handle is missing, opens `CONOUT$` so `--headless`,
/// `--help`, `--version`, and startup errors still print. Existing handles
/// (pipes, redirects, or a console) are never replaced. Any failure is
/// harmless: GUI output simply stays silent.
#[cfg(target_os = "windows")]
pub fn attach_parent_console() {
    use std::ffi::c_void;

    const ATTACH_PARENT_PROCESS: u32 = 0xFFFF_FFFF;
    const STD_OUTPUT_HANDLE: u32 = 0xFFFF_FFF5;
    const STD_ERROR_HANDLE: u32 = 0xFFFF_FFF4;
    const GENERIC_WRITE: u32 = 0x4000_0000;
    const FILE_SHARE_READ: u32 = 0x0000_0001;
    const FILE_SHARE_WRITE: u32 = 0x0000_0002;
    const OPEN_EXISTING: u32 = 3;
    const ERROR_ACCESS_DENIED: i32 = 5;
    const INVALID_HANDLE_VALUE: *mut c_void = usize::MAX as *mut c_void;
    // "CONOUT$" as a NUL-terminated UTF-16 literal.
    const CONOUT: [u16; 8] = [0x43, 0x4f, 0x4e, 0x4f, 0x55, 0x54, 0x24, 0];

    fn usable(handle: *mut c_void) -> bool {
        !handle.is_null() && handle != INVALID_HANDLE_VALUE
    }

    // SAFETY: AttachConsole takes a process-id constant and dereferences no
    // pointers. It fails with ERROR_ACCESS_DENIED if already attached, and
    // fails with another code when the parent has no console (Explorer launch).
    let attached = unsafe { AttachConsole(ATTACH_PARENT_PROCESS) } != 0;
    if !attached && std::io::Error::last_os_error().raw_os_error() != Some(ERROR_ACCESS_DENIED) {
        return;
    }
    // Read the handles after attaching: a shell may have passed non-null
    // console handles that only become usable once the attachment exists.
    // SAFETY: GetStdHandle takes a constant selector and returns an opaque
    // handle value; it dereferences no pointers.
    let stdout = unsafe { GetStdHandle(STD_OUTPUT_HANDLE) };
    let stderr = unsafe { GetStdHandle(STD_ERROR_HANDLE) };
    if usable(stdout) && usable(stderr) {
        return;
    }
    for (selector, current) in [(STD_OUTPUT_HANDLE, stdout), (STD_ERROR_HANDLE, stderr)] {
        if usable(current) {
            continue;
        }
        // SAFETY: CONOUT$ is a static NUL-terminated UTF-16 name; the security
        // and template pointers are documented null for OPEN_EXISTING. The
        // returned handle is process-owned and only passed back to Win32.
        let handle = unsafe {
            CreateFileW(
                CONOUT.as_ptr(),
                GENERIC_WRITE,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                ptr::null_mut(),
                OPEN_EXISTING,
                0,
                ptr::null_mut(),
            )
        };
        if usable(handle) {
            // SAFETY: the handle was just opened for writing and stays valid
            // for the process lifetime if stored; otherwise we close it
            // immediately so it does not leak.
            let stored = unsafe { SetStdHandle(selector, handle) } != 0;
            if !stored {
                // SAFETY: `handle` is owned here and not installed as a std handle.
                unsafe {
                    CloseHandle(handle);
                }
            }
        }
    }
}

#[cfg(not(target_os = "windows"))]
pub fn attach_parent_console() {}

#[cfg(target_os = "windows")]
fn windows_local_civil(unix_ms: u64) -> CivilTime {
    windows_civil(unix_ms).unwrap_or_else(|| timefmt::civil_from_unix_ms(unix_ms))
}

#[cfg(target_os = "windows")]
fn windows_civil(unix_ms: u64) -> Option<CivilTime> {
    let file_time = unix_ms_to_filetime(unix_ms)?;
    let mut universal = WinSystemTime::default();
    // SAFETY: both pointers refer to owned, correctly sized stack values for
    // the duration of the call; null zone means the current time zone.
    let ok = unsafe { FileTimeToSystemTime(&file_time, &mut universal) };
    if ok == 0 {
        return None;
    }
    let mut local = WinSystemTime::default();
    // SAFETY: `universal` is initialized and `local` is writable stack
    // storage; a null first argument selects the current time zone as
    // documented for SystemTimeToTzSpecificLocalTime.
    let ok = unsafe { SystemTimeToTzSpecificLocalTime(ptr::null(), &universal, &mut local) };
    if ok == 0 {
        return None;
    }
    civil_from_win_system_time(local)
}

#[cfg(any(target_os = "windows", test))]
fn civil_from_win_system_time(time: WinSystemTime) -> Option<CivilTime> {
    if !(1..=12).contains(&time.month)
        || !(1..=31).contains(&time.day)
        || time.hour > 23
        || time.minute > 59
        || time.second > 59
        || time.day_of_week > 6
    {
        return None;
    }
    Some(CivilTime {
        year: i32::from(time.year),
        month: u32::from(time.month),
        day: u32::from(time.day),
        hour: u32::from(time.hour),
        minute: u32::from(time.minute),
        second: u32::from(time.second),
        weekday: time.day_of_week as u8,
    })
}

// ---------------------------------------------------------------------------
// Randomness
// ---------------------------------------------------------------------------

#[cfg(target_os = "linux")]
fn os_random() -> Option<u64> {
    let mut bytes = [0_u8; 8];
    let mut file = File::open("/dev/urandom").ok()?;
    file.read_exact(&mut bytes).ok()?;
    Some(u64::from_ne_bytes(bytes))
}

#[cfg(target_os = "windows")]
#[link(name = "bcrypt")]
// SAFETY: `BCryptGenRandom` is a documented bcrypt.dll C-ABI function. The
// only call passes a null algorithm handle (system-preferred RNG), a pointer to
// an owned 8-byte buffer, its exact length, and the documented flag.
unsafe extern "system" {
    fn BCryptGenRandom(
        algorithm: *mut std::ffi::c_void,
        buffer: *mut u8,
        length: u32,
        flags: u32,
    ) -> i32;
}

#[cfg(target_os = "windows")]
fn os_random() -> Option<u64> {
    const BCRYPT_USE_SYSTEM_PREFERRED_RNG: u32 = 0x0000_0002;
    let mut bytes = [0_u8; 8];
    // SAFETY: `bytes` is owned, writable, and exactly the length passed; a null
    // algorithm handle is explicitly allowed with the system-preferred-RNG
    // flag.
    let status = unsafe {
        BCryptGenRandom(
            ptr::null_mut(),
            bytes.as_mut_ptr(),
            bytes.len() as u32,
            BCRYPT_USE_SYSTEM_PREFERRED_RNG,
        )
    };
    (status == 0).then_some(u64::from_ne_bytes(bytes))
}

#[cfg(not(any(target_os = "linux", target_os = "windows")))]
fn os_random() -> Option<u64> {
    None
}

fn fallback_random() -> u64 {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let counter = COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|duration| u64::try_from(duration.as_nanos()).ok())
        .unwrap_or(0);
    let pid = u64::from(std::process::id());
    let mut value = nanos ^ pid.rotate_left(17) ^ counter.wrapping_mul(0x9E37_79B9_7F4A_7C15);
    value ^= value >> 30;
    value = value.wrapping_mul(0xBF58_476D_1CE4_E5B9);
    value ^= value >> 27;
    value = value.wrapping_mul(0x94D0_49BB_1331_11EB);
    value ^ (value >> 31)
}

// ---------------------------------------------------------------------------
// Stop flag
// ---------------------------------------------------------------------------

static STOP_FLAG: AtomicBool = AtomicBool::new(false);
static HANDLERS: Once = Once::new();

fn install_handlers() {
    #[cfg(target_os = "linux")]
    {
        const SIGINT: std::ffi::c_int = 2;
        const SIGTERM: std::ffi::c_int = 15;
        let action = SigAction {
            handler: handle_stop_signal as extern "C" fn(std::ffi::c_int) as usize,
            mask: SigSet([0; 16]),
            flags: 0,
            restorer: None,
        };
        // SAFETY: `action` is a fully initialized `struct sigaction` for the
        // glibc ABI; its handler is a valid `extern "C"` function and the old
        // action pointer is intentionally null. Installing handlers is
        // idempotent through the `Once` in `install_stop_flag`.
        unsafe {
            sigaction(SIGINT, &action, ptr::null_mut());
            sigaction(SIGTERM, &action, ptr::null_mut());
        }
    }

    #[cfg(target_os = "windows")]
    {
        // SAFETY: The callback is a valid `extern "system"` function with the
        // documented `PHANDLER_ROUTINE` signature and remains valid for the
        // process lifetime; adding it is idempotent through the `Once`.
        unsafe {
            SetConsoleCtrlHandler(Some(console_ctrl_handler), 1);
        }
    }
}

#[cfg(target_os = "linux")]
#[repr(C)]
struct SigSet([u64; 16]);

#[cfg(target_os = "linux")]
#[repr(C)]
struct SigAction {
    handler: usize,
    mask: SigSet,
    flags: std::ffi::c_int,
    // SAFETY: glibc's `struct sigaction` tail is an optional restorer with the
    // C ABI; null requests the library default at the only call site.
    restorer: Option<unsafe extern "C" fn()>,
}

#[cfg(target_os = "linux")]
// SAFETY: `sigaction` is a libc C-ABI function. The `SigAction`/`SigSet`
// definitions mirror the glibc x86-64 layout (pointer-sized handler, 1024-bit
// mask, int flags plus padding, optional restorer pointer).
#[link(name = "c")]
unsafe extern "C" {
    fn sigaction(
        signal: std::ffi::c_int,
        action: *const SigAction,
        old_action: *mut SigAction,
    ) -> std::ffi::c_int;
}

#[cfg(target_os = "linux")]
extern "C" fn handle_stop_signal(_signal: std::ffi::c_int) {
    store_stop();
}

#[cfg(target_os = "windows")]
// SAFETY: This is a Win32 console-control callback with the documented
// `PHANDLER_ROUTINE` signature. It only stores to the process-lifetime atomic
// and returns TRUE; the OS calls it on a system thread.
unsafe extern "system" fn console_ctrl_handler(_control: u32) -> i32 {
    store_stop();
    1
}

fn store_stop() {
    // The handler must be async-signal-safe: only a lock-free atomic store
    // happens here. The flag is a process-lifetime static, so no pointer is
    // dereferenced and no allocation or lock is involved.
    STOP_FLAG.store(true, Ordering::SeqCst);
}

// ---------------------------------------------------------------------------
// Reverse DNS
// ---------------------------------------------------------------------------

/// Reverse-DNS lookup used only for display.
///
/// The lookup runs synchronously in the caller. The only production caller is
/// the core PTR worker: a single dedicated thread behind a capped queue and
/// cache. Spawning a helper thread per lookup (and abandoning it after a
/// deadline) would let hostile DNS accumulate unbounded threads; with this
/// shape a blocked `getnameinfo` ties up at most that one worker, while the
/// queue and cache stay bounded. The UI and engine never call this directly.
/// Results are UTF-8-lossy, control characters are stripped, and the name is
/// capped at 255 characters.
pub fn reverse_dns(ip: IpAddr) -> Option<String> {
    lookup_ptr(ip)
}

#[cfg(any(target_os = "linux", target_os = "windows", test))]
#[repr(C)]
struct SockAddrIn {
    family: u16,
    port: u16,
    address: u32,
    zero: [u8; 8],
}

#[cfg(any(target_os = "linux", target_os = "windows", test))]
#[repr(C)]
struct SockAddrIn6 {
    family: u16,
    port: u16,
    flowinfo: u32,
    address: [u8; 16],
    scope_id: u32,
}

#[cfg(target_os = "linux")]
// SAFETY: `getnameinfo` is a libc resolver entry point with the POSIX
// signature. Callers pass a properly sized `sockaddr_in` or `sockaddr_in6`,
// a writable host buffer with its exact capacity, and a null service buffer.
#[link(name = "c")]
unsafe extern "C" {
    fn getnameinfo(
        address: *const std::ffi::c_void,
        address_len: u32,
        host: *mut std::ffi::c_char,
        host_len: u32,
        service: *mut std::ffi::c_char,
        service_len: u32,
        flags: std::ffi::c_int,
    ) -> std::ffi::c_int;
}

#[repr(C)]
#[cfg(target_os = "windows")]
struct WsaData {
    words: [u64; 64],
}

#[cfg(target_os = "windows")]
#[link(name = "ws2_32")]
// SAFETY: Winsock functions are C-ABI entry points. `WsaData` is an opaque,
// over-sized, 8-byte-aligned buffer large enough for the documented `WSADATA`
// (which is never read), and `getnameinfo` receives owned pointers/lengths.
unsafe extern "system" {
    fn WSAStartup(version: u16, data: *mut WsaData) -> std::ffi::c_int;
    fn getnameinfo(
        address: *const std::ffi::c_void,
        address_len: std::ffi::c_int,
        host: *mut std::ffi::c_char,
        host_len: u32,
        service: *mut std::ffi::c_char,
        service_len: u32,
        flags: std::ffi::c_int,
    ) -> std::ffi::c_int;
}

#[cfg(target_os = "windows")]
static WSA_READY: OnceLock<bool> = OnceLock::new();

#[cfg(target_os = "windows")]
fn ensure_wsa() -> bool {
    *WSA_READY.get_or_init(|| {
        let mut data = WsaData { words: [0; 64] };
        // SAFETY: `data` is owned, writable, 8-byte-aligned storage larger
        // than `WSADATA`; the requested version is Winsock 2.2.
        unsafe { WSAStartup(0x0202, &mut data) == 0 }
    })
}

#[cfg(target_os = "linux")]
fn lookup_ptr(ip: IpAddr) -> Option<String> {
    const NI_NAMEREQD: std::ffi::c_int = 8;
    let mut host = [0_u8; 256];
    let result = match ip {
        IpAddr::V4(v4) => {
            let address = SockAddrIn {
                family: 2, // AF_INET
                port: 0,
                address: u32::from_ne_bytes(v4.octets()),
                zero: [0; 8],
            };
            // SAFETY: `address` is a live, initialized `sockaddr_in`; `host` is
            // owned writable storage of `host.len()` bytes; service is null.
            unsafe {
                getnameinfo(
                    (&address as *const SockAddrIn).cast(),
                    std::mem::size_of::<SockAddrIn>() as u32,
                    host.as_mut_ptr().cast(),
                    host.len() as u32,
                    ptr::null_mut(),
                    0,
                    NI_NAMEREQD,
                )
            }
        }
        IpAddr::V6(v6) => {
            let address = SockAddrIn6 {
                family: 10, // AF_INET6 on Linux
                port: 0,
                flowinfo: 0,
                address: v6.octets(),
                scope_id: 0,
            };
            // SAFETY: `address` is a live, initialized `sockaddr_in6`; `host`
            // is owned writable storage of `host.len()` bytes; service is null.
            unsafe {
                getnameinfo(
                    (&address as *const SockAddrIn6).cast(),
                    std::mem::size_of::<SockAddrIn6>() as u32,
                    host.as_mut_ptr().cast(),
                    host.len() as u32,
                    ptr::null_mut(),
                    0,
                    NI_NAMEREQD,
                )
            }
        }
    };
    if result != 0 {
        return None;
    }
    sanitize_hostname(&host)
}

#[cfg(target_os = "windows")]
fn lookup_ptr(ip: IpAddr) -> Option<String> {
    // Winsock `NI_NAMEREQD` is 0x04 (unlike Linux's 8, which is `NI_NUMERICSERV`
    // on Windows and would cause `getnameinfo` to return the numeric IP).
    const NI_NAMEREQD: std::ffi::c_int = 0x04;
    if !ensure_wsa() {
        return None;
    }
    let mut host = [0_u8; 256];
    let result = match ip {
        IpAddr::V4(v4) => {
            let address = SockAddrIn {
                family: 2, // AF_INET
                port: 0,
                address: u32::from_ne_bytes(v4.octets()),
                zero: [0; 8],
            };
            // SAFETY: `address` and `host` point to owned storage of declared sizes.
            unsafe {
                getnameinfo(
                    (&address as *const SockAddrIn).cast(),
                    std::mem::size_of::<SockAddrIn>() as std::ffi::c_int,
                    host.as_mut_ptr().cast(),
                    host.len() as u32,
                    ptr::null_mut(),
                    0,
                    NI_NAMEREQD,
                )
            }
        }
        IpAddr::V6(v6) => {
            let address = SockAddrIn6 {
                family: 23, // AF_INET6 on Windows
                port: 0,
                flowinfo: 0,
                address: v6.octets(),
                scope_id: 0,
            };
            // SAFETY: `address` and `host` point to owned storage of declared sizes.
            unsafe {
                getnameinfo(
                    (&address as *const SockAddrIn6).cast(),
                    std::mem::size_of::<SockAddrIn6>() as std::ffi::c_int,
                    host.as_mut_ptr().cast(),
                    host.len() as u32,
                    ptr::null_mut(),
                    0,
                    NI_NAMEREQD,
                )
            }
        }
    };
    if result != 0 {
        return None;
    }
    sanitize_hostname(&host)
}

#[cfg(not(any(target_os = "linux", target_os = "windows")))]
fn lookup_ptr(_ip: IpAddr) -> Option<String> {
    None
}

/// Decode a NUL-terminated host-name buffer without panicking.
///
/// Invalid UTF-8 is replaced lossily, control characters are removed, and the
/// result is capped at 255 characters. Empty or all-control names become
/// `None`.
fn sanitize_hostname(bytes: &[u8]) -> Option<String> {
    let end = bytes
        .iter()
        .position(|byte| *byte == 0)
        .unwrap_or(bytes.len());
    let text = String::from_utf8_lossy(&bytes[..end]);
    let cleaned: String = text
        .chars()
        .filter(|character| !character.is_control())
        .take(255)
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

#[cfg(all(test, target_os = "linux"))]
pub(crate) static TZ_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(all(test, target_os = "linux"))]
pub(crate) fn lock_tests() -> std::sync::MutexGuard<'static, ()> {
    TZ_TEST_LOCK
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    fn timezone_is(name: &str) -> bool {
        std::env::var("TZ").is_ok_and(|value| value == name)
    }

    #[test]
    fn filetime_epoch_and_overflow() {
        let epoch = unix_ms_to_filetime(0).expect("epoch is representable");
        assert_eq!(epoch.high, 0x019D_B1DE);
        assert_eq!(epoch.low, 0xD53E_8000);
        assert!(unix_ms_to_filetime(1_000).is_some());
        assert!(unix_ms_to_filetime(u64::MAX).is_none());
    }

    #[test]
    fn windows_system_time_validation() {
        let time = WinSystemTime {
            year: 2026,
            month: 11,
            day_of_week: 1,
            day: 30,
            hour: 21,
            minute: 5,
            second: 7,
            milliseconds: 999,
        };
        let civil = civil_from_win_system_time(time).expect("valid");
        assert_eq!(
            (
                civil.year,
                civil.month,
                civil.day,
                civil.hour,
                civil.minute,
                civil.second,
                civil.weekday
            ),
            (2026, 11, 30, 21, 5, 7, 1)
        );
        let mut invalid = time;
        invalid.month = 13;
        assert!(civil_from_win_system_time(invalid).is_none());
        let mut invalid = time;
        invalid.hour = 24;
        assert!(civil_from_win_system_time(invalid).is_none());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn local_time_matches_the_pure_formatter() {
        let _guard = lock_tests();
        for unix_ms in [0, 1_000, 1_796_040_000_000, 4_102_444_800_000] {
            let seconds = (unix_ms / 1000) as i64;
            let Some((civil, offset)) = local_civil_seconds(seconds) else {
                continue;
            };
            assert_eq!(civil, timefmt::apply_offset(unix_ms, offset));
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_ffi_layouts_match_glibc() {
        assert_eq!(std::mem::size_of::<Tm>(), 56);
        assert_eq!(std::mem::offset_of!(Tm, tm_gmtoff), 40);
        assert_eq!(std::mem::offset_of!(Tm, tm_zone), 48);
        assert_eq!(std::mem::size_of::<SigSet>(), 128);
        assert_eq!(std::mem::size_of::<SigAction>(), 152);
        assert_eq!(std::mem::offset_of!(SigAction, mask), 8);
        assert_eq!(std::mem::offset_of!(SigAction, flags), 136);
        assert_eq!(std::mem::offset_of!(SigAction, restorer), 144);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn local_time_known_utc_timestamp() {
        let _guard = lock_tests();
        let Some((_, offset)) = local_civil_seconds(1_796_040_000) else {
            return;
        };
        if offset != 0 {
            return;
        }
        let civil = local_civil(1_796_040_000_000);
        assert_eq!(
            (
                civil.year,
                civil.month,
                civil.day,
                civil.hour,
                civil.minute,
                civil.second
            ),
            (2026, 11, 30, 12, 0, 0)
        );
        assert_eq!(civil.weekday, 1);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn local_time_known_non_utc_timestamp() {
        let _guard = lock_tests();
        // Run the suite with TZ=XXX-9 (POSIX means UTC+09:00) to exercise the
        // non-UTC branch without mutating process-wide state from a test.
        if !timezone_is("XXX-9") {
            return;
        }
        let civil = local_civil(1_796_040_000_000);
        assert_eq!(
            (civil.year, civil.month, civil.day, civil.hour, civil.minute),
            (2026, 11, 30, 21, 0)
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn pre_1970_and_out_of_range_are_graceful() {
        let _guard = lock_tests();
        let Some((civil, offset)) = local_civil_seconds(-1) else {
            return;
        };
        if offset == 0 {
            assert_eq!(
                (
                    civil.year,
                    civil.month,
                    civil.day,
                    civil.hour,
                    civil.minute,
                    civil.second
                ),
                (1969, 12, 31, 23, 59, 59)
            );
        }
        // The public API cannot represent pre-1970 instants, but an absurd
        // upper bound must fall back to UTC instead of panicking.
        let huge = local_civil(u64::MAX);
        assert!(huge.year >= 1970);
        assert!((1..=12).contains(&huge.month));
    }

    #[test]
    fn random_values_are_produced_without_panicking() {
        let values: Vec<u64> = (0..16).map(|_| random_u64()).collect();
        assert!(values.iter().any(|value| *value != 0));
        assert!(values.windows(2).any(|pair| pair[0] != pair[1]));
    }

    #[test]
    fn fallback_random_is_stable_without_the_os_source() {
        let first = fallback_random();
        let second = fallback_random();
        assert_ne!(first, second);
    }

    #[test]
    fn stop_flag_is_shared_and_settable() {
        let flag = install_stop_flag();
        flag.store(true, Ordering::SeqCst);
        assert!(install_stop_flag().load(Ordering::SeqCst));
        flag.store(false, Ordering::SeqCst);
        assert!(!flag.load(Ordering::SeqCst));
    }

    #[test]
    fn hostname_sanitizer_is_bounded_and_control_free() {
        assert_eq!(
            sanitize_hostname(b"host.example\0rest"),
            Some("host.example".to_string())
        );
        assert_eq!(sanitize_hostname(b"a\x07b\0"), Some("ab".to_string()));
        assert_eq!(sanitize_hostname(b"\0"), None);
        assert_eq!(sanitize_hostname(b"\x01\0"), None);
        let long = vec![b'a'; 300];
        let sanitized = sanitize_hostname(&long).expect("non-empty");
        assert_eq!(sanitized.chars().count(), 255);
        let invalid = sanitize_hostname(&[0xFF, b'a', 0]).expect("lossy");
        assert!(!invalid.chars().any(char::is_control));
    }

    #[test]
    fn reverse_dns_results_are_display_safe() {
        // No timing assertion: the lookup deliberately runs in the caller so
        // hostile DNS can only occupy the dedicated PTR worker.
        let result = reverse_dns(IpAddr::V4(std::net::Ipv4Addr::LOCALHOST));
        if let Some(name) = result {
            assert!(!name.is_empty());
            assert!(name.chars().count() <= 255);
            assert!(!name.chars().any(char::is_control));
        }
        let v6_result = reverse_dns(IpAddr::V6(std::net::Ipv6Addr::LOCALHOST));
        if let Some(name) = v6_result {
            assert!(!name.is_empty());
            assert!(name.chars().count() <= 255);
            assert!(!name.chars().any(char::is_control));
        }
    }

    #[test]
    fn state_directory_has_the_expected_leaf() {
        if let Ok(path) = state_dir() {
            assert!(path.is_absolute());
            let expected = if cfg!(target_os = "windows") {
                "MTRgraph"
            } else {
                "mtrg"
            };
            assert_eq!(
                path.file_name().and_then(std::ffi::OsStr::to_str),
                Some(expected)
            );
        }
    }

    #[test]
    fn config_directory_has_the_expected_leaf() {
        if let Ok(path) = config_dir() {
            assert!(path.is_absolute());
            let expected = if cfg!(target_os = "windows") {
                "MTRgraph"
            } else {
                "mtrg"
            };
            assert_eq!(
                path.file_name().and_then(std::ffi::OsStr::to_str),
                Some(expected)
            );
        }
    }
}
