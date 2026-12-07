//! Opt-in Wine smoke test for the Win32 backend.
//!
//! This is compiled for Windows and run under a private Wine prefix on a
//! private Xvfb display; it is ignored by the normal suite:
//!
//! ```sh
//! Xvfb :99 -screen 0 1400x1000x24 &
//! DISPLAY=:99 WINEPREFIX=/tmp/mtrg-wine MTRG_GUI_TESTS=1 \
//!     wine target/x86_64-pc-windows-gnu/debug/.../windows_wine_smoke-*.exe \
//!     --ignored --nocapture --test-threads=1
//! ```
//!
//! A display numbered `:0` is refused so the test cannot put a Wine window on
//! an active desktop session.

#![cfg(target_os = "windows")]

use std::net::Ipv4Addr;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use mtrg::model::{HopSnapshot, MonitorSource, RunState, Snapshot, ViewData};
use mtrg::platform;
use mtrg::ui::{ThemeChoice, UiApp, UiOptions};

struct Fixture {
    generation: AtomicU64,
}

impl MonitorSource for Fixture {
    fn snapshot(&self) -> Snapshot {
        let mut snapshot = Snapshot::empty();
        snapshot.target = "wine-smoke.example".to_string();
        snapshot.resolved = Some(std::net::IpAddr::V4(Ipv4Addr::new(192, 0, 2, 80)));
        snapshot.transport = "DEMO".to_string();
        snapshot.state = RunState::Live;
        snapshot.interval_ms = 1_000;
        snapshot.started_unix_ms = 1_796_040_000_000;
        snapshot.now_unix_ms = 1_796_040_060_000;
        snapshot.ticks = self.generation.load(Ordering::Relaxed);
        snapshot.active_hops = 3;
        snapshot.route_len = 3;
        snapshot.hops = vec![
            HopSnapshot::empty(1),
            HopSnapshot::empty(2),
            HopSnapshot::empty(3),
        ];
        snapshot
    }

    fn view(&self, t0_ms: u64, t1_ms: u64, width: u32) -> ViewData {
        ViewData::empty(t0_ms, t1_ms, width)
    }

    fn generation(&self) -> u64 {
        self.generation.fetch_add(1, Ordering::Relaxed)
    }

    fn set_paused(&self, _paused: bool) {}

    fn set_interval(&self, _interval_ms: u64) -> Result<(), String> {
        Ok(())
    }

    fn history_path(&self) -> Option<PathBuf> {
        None
    }

    fn stop(&self) {}

    fn is_replay(&self) -> bool {
        false
    }
}

fn private_display(display: &str) -> bool {
    let Some((_, after_colon)) = display.rsplit_once(':') else {
        return false;
    };
    let number = after_colon.split('.').next().unwrap_or("");
    number
        .parse::<u32>()
        .map(|number| number != 0)
        .unwrap_or(false)
}

#[test]
#[ignore = "opt-in Wine smoke test; requires MTRG_GUI_TESTS=1 and a private DISPLAY"]
fn win32_window_opens_and_exits() {
    if std::env::var("MTRG_GUI_TESTS").as_deref() != Ok("1") {
        eprintln!("windows_wine_smoke: skipped (set MTRG_GUI_TESTS=1)");
        return;
    }
    let display = std::env::var("DISPLAY").unwrap_or_default();
    if !private_display(&display) {
        eprintln!("windows_wine_smoke: skipped (DISPLAY={display:?} is not private)");
        return;
    }

    let screenshot = std::env::var_os("MTRG_WIN_SCREENSHOT").map(PathBuf::from);
    let exit_ms = std::env::var("MTRG_WIN_EXIT_MS")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .filter(|millis| (100..=10_000).contains(millis))
        .unwrap_or(300);
    let source = Arc::new(Fixture {
        generation: AtomicU64::new(1),
    });
    let app = UiApp::new(
        Arc::clone(&source) as Arc<dyn MonitorSource>,
        UiOptions {
            theme: ThemeChoice::Dark,
            scale: 1,
            screenshot,
            exit_after: Some(Duration::from_millis(exit_ms)),
            ..UiOptions::default()
        },
    );
    let app = platform::run_gui(app, 900, 600).expect("Win32 message loop");
    assert!(app.wants_quit(), "Win32 loop returned without a close");
}
