//! Opt-in X11 platform smoke test.
//!
//! Run only on a private X server:
//!
//! ```sh
//! Xvfb :99 -screen 0 1400x1000x24 >/tmp/mtrg-xvfb.log 2>&1 &
//! DISPLAY=:99 MTRG_GUI_TESTS=1 \
//!     cargo test --test x11_smoke -- --ignored --nocapture
//! ```
//!
//! The test refuses display `:0` so a mistaken invocation skips instead of
//! opening a window on an active desktop session. `MTRG_X11_SCREENSHOT`
//! optionally asks the UI layer for its PPM
//! frame; `MTRG_X11_EXIT_MS` extends the default 300 ms lifetime for manual
//! event/resize smoke runs. The shell smoke run additionally uses
//! `xdotool`/`import` externally.

#![cfg(target_os = "linux")]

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

impl Fixture {
    fn new() -> Self {
        Self {
            generation: AtomicU64::new(1),
        }
    }
}

impl MonitorSource for Fixture {
    fn snapshot(&self) -> Snapshot {
        let mut snapshot = Snapshot::empty();
        snapshot.target = "smoke.example".to_string();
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
        // A fresh generation every call keeps the render loop active for the
        // short smoke window; this fixture sends no packets and allocates no
        // per-frame state beyond the UI's own canvas.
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

/// `DISPLAY` values safe to open: a non-zero local display number such as
/// `:99` or `:99.0`. `:0`, `:0.0`, empty, and unparsable values are refused.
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

fn smoke(width: u32, height: u32) {
    if std::env::var("MTRG_GUI_TESTS").as_deref() != Ok("1") {
        eprintln!("x11_smoke: skipped (set MTRG_GUI_TESTS=1 and DISPLAY=:NN)");
        return;
    }
    let display = std::env::var("DISPLAY").unwrap_or_default();
    if !private_display(&display) {
        eprintln!("x11_smoke: skipped (DISPLAY={display:?} is not a private non-zero display)");
        return;
    }

    let exit_ms = std::env::var("MTRG_X11_EXIT_MS")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .filter(|millis| (100..=10_000).contains(millis))
        .unwrap_or(300);
    let screenshot = std::env::var_os("MTRG_X11_SCREENSHOT").map(PathBuf::from);
    let source = Arc::new(Fixture::new());
    let app = UiApp::new(
        Arc::clone(&source) as Arc<dyn MonitorSource>,
        UiOptions {
            theme: ThemeChoice::Dark,
            lang: mtrg::i18n::Lang::En,
            scale: 1,
            screenshot,
            exit_after: Some(Duration::from_millis(exit_ms)),
            ..UiOptions::default()
        },
    );
    let app = platform::run_gui(app, width, height).expect("X11 event loop");
    // The loop returns the app after a normal (deadline-driven) close.
    assert!(app.wants_quit(), "X11 loop returned without a close");
}

#[test]
#[ignore = "opt-in X11 smoke test; requires MTRG_GUI_TESTS=1 and a private DISPLAY"]
fn x11_window_opens_and_exits_at_default_size() {
    smoke(1280, 820);
}

#[test]
#[ignore = "opt-in X11 smoke test; requires MTRG_GUI_TESTS=1 and a private DISPLAY"]
fn x11_window_opens_and_exits_at_minimum_size() {
    smoke(900, 600);
}
