//! Link-surface test for the Windows backends.
//!
//! On Windows the test binary must resolve the Win32/GDI and iphlpapi entry
//! points even though no window is opened here. On Linux the same references
//! keep the platform/probe dispatch honest without touching a display.

use mtrg::probe::Probe;
use mtrg::ui::UiApp;
use std::io;

#[test]
fn gui_and_probe_entry_points_are_linkable() {
    let _gui: fn(UiApp, u32, u32) -> io::Result<UiApp> = mtrg::platform::run_gui;
    let _probe: fn() -> io::Result<Box<dyn Probe>> = mtrg::probe::open;
    let _random: fn() -> u64 = mtrg::platform::random_u64;
}
