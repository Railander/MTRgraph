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
//! - `getrandom(2)` on Linux (with `/dev/urandom` fallback) and
//!   `BCryptGenRandom` on Windows;
//! - installing a signal/console handler that only stores to a lock-free
//!   atomic;
//! - attaching a GUI-subsystem process to its parent console and opening
//!   `CONOUT$` only when a standard handle is missing;
//! - `getnameinfo` through a fixed, owned `sockaddr_in`/`sockaddr_in6` and a
//!   fixed-size host buffer.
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

use crate::platform::common::sanitize_hostname;
#[cfg(target_os = "windows")]
use crate::platform::common::win32_decode::{
    WinFileTime, WinSystemTime, civil_from_win_system_time, unix_ms_to_filetime,
};
use crate::timefmt::{self, CivilTime};

/// Local civil time for a Unix timestamp in milliseconds.
///
/// Uses `localtime_r` on Linux and `SystemTimeToTzSpecificLocalTime` on
/// Windows. Any failure falls back to UTC so callers always get a displayable
/// value.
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
/// Linux uses `getrandom(2)` (falling back to `/dev/urandom`); Windows uses
/// `BCryptGenRandom` with the system-preferred RNG. A hashed clock/pid/counter
/// mix is used only if the OS path fails.
pub fn random_u64() -> u64 {
    os_random().unwrap_or_else(fallback_random)
}

/// Create (or return) the process-wide SIGINT/console stop flag.
///
/// Handlers only store `true` into the atomic; they never allocate, lock, or
/// touch the filesystem.
pub fn install_stop_flag() -> &'static AtomicBool {
    HANDLERS.call_once(install_handlers);
    &STOP_FLAG
}

/// Per-user roaming configuration directory for persisted UI settings.
///
/// Windows: `%APPDATA%\MTRgraph`. Unix: `$XDG_CONFIG_HOME/mtrg` when absolute,
/// otherwise `$HOME/.config/mtrg`. Only [`crate::state`] uses this directory.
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
// SAFETY: `localtime_r` and `getrandom` are libc functions with documented
// glibc/musl ABIs; callers pass valid pointers to owned stack storage.
#[link(name = "c")]
unsafe extern "C" {
    fn localtime_r(timep: *const i64, result: *mut Tm) -> *mut Tm;
    fn getrandom(buf: *mut std::ffi::c_void, buflen: usize, flags: std::ffi::c_uint) -> isize;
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

#[cfg(target_os = "linux")]
fn local_civil_seconds(seconds: i64) -> Option<(CivilTime, i32)> {
    let mut tm = std::mem::MaybeUninit::<Tm>::zeroed();
    // SAFETY: `tm` points to writable, correctly sized and aligned stack
    // storage for the duration of the call; `seconds` is a live local.
    let result = unsafe { localtime_r(&seconds, tm.as_mut_ptr()) };
    if result.is_null() {
        return None;
    }
    // SAFETY: `localtime_r` returned non-null, so it initialized all fields.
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

#[cfg(target_os = "windows")]
#[link(name = "kernel32")]
// SAFETY: Documented kernel32 C-ABI entry points with exact Windows types and
// system calling convention; callers pass pointers to owned stack values.
unsafe extern "system" {
    fn FileTimeToSystemTime(file_time: *const WinFileTime, system_time: *mut WinSystemTime) -> i32;
    fn SystemTimeToTzSpecificLocalTime(
        zone: *const std::ffi::c_void,
        universal: *const WinSystemTime,
        local: *mut WinSystemTime,
    ) -> i32;
    // SAFETY: The documented `PHANDLER_ROUTINE` ABI; `console_ctrl_handler`
    // matches this signature and stays valid for the process lifetime.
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

/// Attach a Windows GUI-subsystem process to its parent shell console without
/// allocating a new console window or replacing existing pipe/file redirects.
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
    const CONOUT: [u16; 8] = [0x43, 0x4f, 0x4e, 0x4f, 0x55, 0x54, 0x24, 0];

    fn usable(handle: *mut c_void) -> bool {
        !handle.is_null() && handle != INVALID_HANDLE_VALUE
    }

    // SAFETY: AttachConsole takes a process-id constant and dereferences no pointers.
    let attached = unsafe { AttachConsole(ATTACH_PARENT_PROCESS) } != 0;
    if !attached && io::Error::last_os_error().raw_os_error() != Some(ERROR_ACCESS_DENIED) {
        return;
    }
    // SAFETY: GetStdHandle takes constant selectors and dereferences no pointers.
    let stdout = unsafe { GetStdHandle(STD_OUTPUT_HANDLE) };
    let stderr = unsafe { GetStdHandle(STD_ERROR_HANDLE) };
    if usable(stdout) && usable(stderr) {
        return;
    }
    for (selector, current) in [(STD_OUTPUT_HANDLE, stdout), (STD_ERROR_HANDLE, stderr)] {
        if usable(current) {
            continue;
        }
        // SAFETY: CONOUT$ is a static NUL-terminated UTF-16 name; null security
        // and template pointers are documented for OPEN_EXISTING.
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
            // SAFETY: `handle` is valid and writable; close immediately if SetStdHandle fails.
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
    // SAFETY: both pointers refer to owned stack values for the duration of the call.
    if unsafe { FileTimeToSystemTime(&file_time, &mut universal) } == 0 {
        return None;
    }
    let mut local = WinSystemTime::default();
    // SAFETY: `universal` is initialized, `local` is writable stack storage,
    // and null selects the current time zone.
    if unsafe { SystemTimeToTzSpecificLocalTime(ptr::null(), &universal, &mut local) } == 0 {
        return None;
    }
    civil_from_win_system_time(local)
}

// ---------------------------------------------------------------------------
// Randomness
// ---------------------------------------------------------------------------

#[cfg(target_os = "linux")]
fn os_random() -> Option<u64> {
    let mut bytes = [0_u8; 8];
    // SAFETY: `bytes` is an owned 8-byte stack buffer; `getrandom(2)` writes at
    // most `bytes.len()` bytes and returns the count written or -1 on error.
    let n = unsafe { getrandom(bytes.as_mut_ptr().cast(), bytes.len(), 0) };
    if n == bytes.len() as isize {
        return Some(u64::from_ne_bytes(bytes));
    }
    let mut file = File::open("/dev/urandom").ok()?;
    file.read_exact(&mut bytes).ok()?;
    Some(u64::from_ne_bytes(bytes))
}

#[cfg(target_os = "windows")]
#[link(name = "bcrypt")]
// SAFETY: `BCryptGenRandom` is a documented bcrypt.dll C-ABI function.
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
    // SAFETY: `bytes` is owned, writable, and exactly the length passed.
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
        let action = SigAction::new(handle_stop_signal as extern "C" fn(std::ffi::c_int) as usize);
        // SAFETY: `action` is a fully initialized `struct sigaction` matching
        // the target libc ABI (glibc or musl); `handle_stop_signal` is a valid
        // `extern "C"` function and `old_action` is intentionally null.
        unsafe {
            sigaction(SIGINT, &action, ptr::null_mut());
            sigaction(SIGTERM, &action, ptr::null_mut());
        }
    }

    #[cfg(target_os = "windows")]
    {
        // SAFETY: `console_ctrl_handler` matches `PHANDLER_ROUTINE` and stays
        // valid for the process lifetime.
        unsafe {
            SetConsoleCtrlHandler(Some(console_ctrl_handler), 1);
        }
    }
}

#[cfg(target_os = "linux")]
#[repr(C)]
struct SigSet([u64; 16]);

#[cfg(all(target_os = "linux", not(target_env = "musl")))]
#[repr(C)]
struct SigAction {
    handler: usize,
    mask: SigSet,
    flags: std::ffi::c_int,
    // SAFETY: glibc's `struct sigaction` tail is an optional restorer with the
    // C ABI; null requests the library default at the only call site.
    restorer: Option<unsafe extern "C" fn()>,
}

#[cfg(all(target_os = "linux", target_env = "musl"))]
#[repr(C)]
struct SigAction {
    handler: usize,
    flags: std::ffi::c_ulong,
    // SAFETY: musl's `struct sigaction` places `sa_flags` and `sa_restorer`
    // before `sa_mask`; null requests the library default.
    restorer: Option<unsafe extern "C" fn()>,
    mask: SigSet,
}

#[cfg(target_os = "linux")]
impl SigAction {
    fn new(handler: usize) -> Self {
        Self {
            handler,
            flags: 0,
            restorer: None,
            mask: SigSet([0; 16]),
        }
    }
}

#[cfg(target_os = "linux")]
// SAFETY: `sigaction` is a libc C-ABI function; `SigAction` matches glibc or musl.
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
// SAFETY: Win32 `PHANDLER_ROUTINE` callback; only stores to a process-lifetime
// atomic and returns TRUE.
unsafe extern "system" fn console_ctrl_handler(_control: u32) -> i32 {
    store_stop();
    1
}

fn store_stop() {
    STOP_FLAG.store(true, Ordering::SeqCst);
}

// ---------------------------------------------------------------------------
// Reverse DNS
// ---------------------------------------------------------------------------

/// Reverse-DNS lookup used only for display (called from the core PTR worker).
pub fn reverse_dns(ip: IpAddr) -> Option<String> {
    lookup_ptr(ip)
}

#[cfg(any(target_os = "linux", target_os = "windows"))]
#[repr(C)]
struct SockAddrIn {
    family: u16,
    port: u16,
    address: u32,
    zero: [u8; 8],
}

#[cfg(any(target_os = "linux", target_os = "windows"))]
#[repr(C)]
struct SockAddrIn6 {
    family: u16,
    port: u16,
    flowinfo: u32,
    address: [u8; 16],
    scope_id: u32,
}

#[cfg(target_os = "linux")]
// SAFETY: `getnameinfo` is a libc resolver entry point with the POSIX signature.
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

#[cfg(target_os = "windows")]
#[repr(C)]
struct WsaData {
    words: [u64; 64],
}

#[cfg(target_os = "windows")]
#[link(name = "ws2_32")]
// SAFETY: Winsock C-ABI entry points; `WsaData` is an over-sized, 8-byte-aligned buffer.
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
        // SAFETY: `data` is owned, writable, 8-byte-aligned storage larger than `WSADATA`.
        unsafe { WSAStartup(0x0202, &mut data) == 0 }
    })
}

#[cfg(any(target_os = "linux", target_os = "windows"))]
fn lookup_ptr(ip: IpAddr) -> Option<String> {
    #[cfg(target_os = "linux")]
    const AF_INET6: u16 = 10;
    #[cfg(target_os = "windows")]
    const AF_INET6: u16 = 23;

    // Winsock `NI_NAMEREQD` is 0x04; Linux's is 8.
    #[cfg(target_os = "linux")]
    const NI_NAMEREQD: std::ffi::c_int = 8;
    #[cfg(target_os = "windows")]
    const NI_NAMEREQD: std::ffi::c_int = 0x04;

    #[cfg(target_os = "windows")]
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
            // SAFETY: `address` is a live `sockaddr_in` and `host` is owned writable storage.
            unsafe {
                getnameinfo(
                    (&address as *const SockAddrIn).cast(),
                    std::mem::size_of::<SockAddrIn>() as _,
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
                family: AF_INET6,
                port: 0,
                flowinfo: 0,
                address: v6.octets(),
                scope_id: 0,
            };
            // SAFETY: `address` is a live `sockaddr_in6` and `host` is owned writable storage.
            unsafe {
                getnameinfo(
                    (&address as *const SockAddrIn6).cast(),
                    std::mem::size_of::<SockAddrIn6>() as _,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    fn timezone_is(name: &str) -> bool {
        std::env::var("TZ").is_ok_and(|value| value == name)
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn local_time_matches_the_pure_formatter() {
        for unix_ms in [0, 1_000, 1_796_040_000_000, 4_102_444_800_000] {
            let seconds = (unix_ms / 1000) as i64;
            let Some((civil, offset)) = local_civil_seconds(seconds) else {
                continue;
            };
            assert_eq!(civil, timefmt::apply_offset(unix_ms, offset));
        }
    }

    #[cfg(all(target_os = "linux", not(target_env = "musl")))]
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
    fn reverse_dns_results_are_display_safe() {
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
