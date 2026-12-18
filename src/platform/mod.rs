//! OS boundary: window loop dispatch, local time, randomness, shutdown, and
//! reverse DNS.
//!
//! The safe API in this module is the only OS-facing surface the rest of the
//! crate uses. `unsafe` is confined to `sys`, `x11`, and `win32` (each with a
//! module-level justification and `SAFETY:` comments) plus `probe/windows.rs`.

use std::io;
use std::net::IpAddr;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;

use crate::timefmt::CivilTime;
use crate::ui::UiApp;

pub(crate) mod common;
pub mod stdio_ui;
pub mod sys;

#[cfg(target_os = "linux")]
pub mod x11;

// `win32` is compiled for Windows and for the crate's unit-test harness so
// its pure key/message mapping can be tested on Linux. All FFI and window code
// is behind `cfg(target_os = "windows")` inside the module.
#[cfg(any(target_os = "windows", test))]
pub mod win32;

/// Run the GUI event loop until the app asks to quit.
///
/// The final [`UiApp`] is returned on a clean close (including a window-manager
/// close and the screenshot/auto-exit deadline) so the caller can inspect
/// state owned by the UI, such as the screenshot outcome.
pub fn run_gui(app: UiApp, width: u32, height: u32) -> io::Result<UiApp> {
    #[cfg(target_os = "linux")]
    {
        x11::run(app, width, height)
    }
    #[cfg(target_os = "windows")]
    {
        win32::run(app, width, height)
    }
    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    {
        let _ = (app, width, height);
        Err(unsupported("GUI window"))
    }
}

/// Run the GUI event loop over stdin/stdout (RLE framebuffer + ASCII events).
pub fn run_stdio_ui(app: UiApp, width: u32, height: u32) -> io::Result<UiApp> {
    stdio_ui::run(app, width, height)
}

/// Reattach a GUI-subsystem process to the console of the shell that started
/// it, so `--headless`, `--help`, `--version`, and startup errors still reach a
/// terminal. No-op on Linux, and on Windows when there is no parent console.
pub fn attach_parent_console() {
    sys::attach_parent_console();
}

/// Civil local time for a Unix timestamp.
pub fn local_civil(unix_ms: u64) -> CivilTime {
    sys::local_civil(unix_ms)
}

/// A random 64-bit value from the OS, with a hashed fallback.
pub fn random_u64() -> u64 {
    sys::random_u64()
}

/// Create the process-wide stop flag and install SIGINT/console handlers.
pub fn install_stop_flag() -> &'static AtomicBool {
    sys::install_stop_flag()
}

/// Per-user roaming configuration directory for persisted UI settings.
///
/// Windows uses `%APPDATA%\MTRgraph`; Unix uses `$XDG_CONFIG_HOME/mtrg` or
/// `$HOME/.config/mtrg`. The directory holds only `ui-state.conf` (settings
/// and open host tabs), never monitored data.
pub fn config_dir() -> io::Result<PathBuf> {
    sys::config_dir()
}

/// Reverse-DNS lookup used only for display; control-character stripped and
/// capped. Call only from the core's dedicated, queue-bounded PTR worker: a
/// missing name yields `None`, and a slow resolver blocks that worker alone.
pub fn reverse_dns(ip: IpAddr) -> Option<String> {
    sys::reverse_dns(ip)
}

/// Build the error used on hosts without a GUI backend. Kept for the portable
/// stub path; Linux and Windows now have real backends.
#[allow(dead_code)]
pub(crate) fn unsupported(what: &str) -> io::Error {
    io::Error::new(
        io::ErrorKind::Unsupported,
        format!("{what} is not implemented yet"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_civil_returns_a_plausible_year() {
        let epoch = local_civil(0);
        assert!(epoch.year == 1969 || epoch.year == 1970);
        assert!((1..=12).contains(&epoch.month));
        let current = local_civil(1_796_040_000_000);
        assert_eq!(current.year, 2026);
        assert!((1..=12).contains(&current.month));
    }

    #[test]
    fn stop_flag_is_a_shared_atomic() {
        let flag = install_stop_flag();
        let again = install_stop_flag();
        assert!(std::ptr::eq(flag, again));
    }

    #[test]
    fn reverse_dns_results_are_display_safe() {
        // Localhost resolution stays on the host; no public DNS is queried.
        let result = reverse_dns(IpAddr::V4(std::net::Ipv4Addr::LOCALHOST));
        if let Some(name) = result {
            assert!(!name.is_empty());
            assert!(name.chars().count() <= 255);
            assert!(!name.chars().any(char::is_control));
        }
    }

    #[test]
    fn random_values_are_produced_without_panicking() {
        let _first = random_u64();
        let _second = random_u64();
    }
}
