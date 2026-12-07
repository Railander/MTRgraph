#![deny(unsafe_code)]
// A GUI-subsystem executable keeps Explorer from creating a console window
// before `main` (there is no flash, and no conhost startup cost). Shells still
// get text output because `main` reattaches to the parent console before the
// first write. `--headless`, `--help`, and `--version` keep working.
#![windows_subsystem = "windows"]

//! Process entry point: parse arguments, start the monitor, and run either the
//! headless status loop or the platform GUI loop.
//!
//! Exit codes are part of the interface: `0` clean completion, `1` runtime
//! error, `2` usage or validation error.

use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use mtrg::cli::{self, Action, Args};
use mtrg::config::{
    IpVersion, MAX_DSCP, MAX_INTERVAL_MS, MAX_PACKET_SIZE, MIN_INTERVAL_MS, MIN_PACKET_SIZE,
    MonitorConfig,
};
use mtrg::deferred::DeferredSource;
use mtrg::engine::Monitor;
use mtrg::i18n::Lang;
use mtrg::model::{HopSnapshot, MonitorSource, Snapshot};
use mtrg::platform;
use mtrg::state::{self, SavedState};
use mtrg::timefmt;
use mtrg::ui::{HostFactory, UiApp, UiOptions};

/// A runtime failure or a closed stdout pipe.
///
/// Broken pipes are normal when output is piped into `head`: stop cleanly with
/// exit code 0 instead of treating the consumer's exit as a runtime error.
#[derive(Debug)]
enum RunFailure {
    Runtime(String),
    BrokenPipe,
}

impl From<String> for RunFailure {
    fn from(message: String) -> Self {
        Self::Runtime(message)
    }
}

/// Why the headless loop returned.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HeadlessEnd {
    /// Replay summary printed, or the loop ended normally.
    Completed,
    /// SIGINT/SIGTERM stop flag.
    Interrupted,
    /// `--duration-secs` deadline.
    Deadline,
    /// The consumer closed stdout.
    BrokenPipe,
}

fn main() -> ExitCode {
    // Explorer gives a GUI-subsystem process no console, so nothing flashes
    // before the window. A terminal launch still expects text: attach to the
    // parent console (when there is one) before any argument errors or
    // `--headless` output are written.
    platform::attach_parent_console();
    let arguments = std::env::args_os()
        .skip(1)
        .map(|argument| argument.to_string_lossy().into_owned());

    match cli::parse(arguments) {
        Ok(Action::Help) => finish_stdout(cli::usage()),
        Ok(Action::Version) => finish_stdout(&format!("{}\n", cli::version_line())),
        Ok(Action::Run(args)) => match run(args) {
            Ok(()) | Err(RunFailure::BrokenPipe) => ExitCode::SUCCESS,
            Err(RunFailure::Runtime(error)) => {
                stderr_line(&format!("error: {}", one_line(&error)));
                ExitCode::FAILURE
            }
        },
        Err(error) => {
            stderr_line(&format!("error: {error}"));
            stderr_line("hint: try 'mtrg --help' for usage");
            ExitCode::from(2)
        }
    }
}

/// Write stdout once; a closed pipe is success, other I/O errors are failures.
fn finish_stdout(text: &str) -> ExitCode {
    match stdout_write(text) {
        Ok(()) | Err(RunFailure::BrokenPipe) => ExitCode::SUCCESS,
        Err(RunFailure::Runtime(error)) => {
            stderr_line(&format!("error: {}", one_line(&error)));
            ExitCode::FAILURE
        }
    }
}

fn stdout_write(text: &str) -> Result<(), RunFailure> {
    let mut stdout = io::stdout().lock();
    let result = stdout
        .write_all(text.as_bytes())
        .and_then(|()| stdout.flush());
    output_result(result)
}

fn stdout_line(text: &str) -> Result<(), RunFailure> {
    let mut stdout = io::stdout().lock();
    let result = stdout
        .write_all(text.as_bytes())
        .and_then(|()| stdout.write_all(b"\n"))
        .and_then(|()| stdout.flush());
    output_result(result)
}

fn output_result(result: io::Result<()>) -> Result<(), RunFailure> {
    match result {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::BrokenPipe => Err(RunFailure::BrokenPipe),
        Err(error) => Err(RunFailure::Runtime(format!("cannot write stdout: {error}"))),
    }
}

/// Best-effort stderr diagnostics; a closed stderr must never panic.
fn stderr_line(text: &str) {
    let mut stderr = io::stderr().lock();
    let _ = stderr.write_all(text.as_bytes());
    let _ = stderr.write_all(b"\n");
}

/// Validate that the parsed arguments can become a monitor configuration.
fn monitor_config(args: &Args, ip_version: IpVersion) -> Result<MonitorConfig, String> {
    let target = args.target.clone().ok_or_else(|| {
        "no target was supplied (the parser should have rejected this)".to_string()
    })?;
    Ok(MonitorConfig {
        target,
        interval_ms: args.interval_ms,
        timeout_ms: args.timeout_ms,
        max_hops: args.max_hops,
        packet_size: args.packet_size,
        dscp: args.dscp,
        ip_version,
        retain_hours: args.retain_hours,
        history_path: args.history.clone(),
        no_save: args.no_save,
        history_max_bytes: args.history_max_bytes(),
        no_rdns: args.no_rdns,
        demo: args.demo,
    })
}

/// Build the monitor selected by the command line.
fn start_monitor(args: &Args, ip_version: IpVersion) -> Result<Arc<Monitor>, String> {
    if let Some(path) = args.replay.as_deref() {
        return Monitor::replay(path, args.retain_hours)
            .map_err(|error| format!("cannot open {}: {error}", status_path(path)));
    }
    let config = monitor_config(args, ip_version)?;
    Monitor::start(config).map_err(|error| format!("cannot start the monitor: {error}"))
}

/// Per-run probe options shared by new and restored GUI tabs.
///
/// GUI tabs are live and memory-only: `history_path` is always empty and
/// `no_save` is always true. Only the initial CLI tab can carry `--history`.
#[derive(Clone, Copy)]
struct TabDefaults {
    interval_ms: u64,
    timeout_ms: u64,
    max_hops: u8,
    packet_size: u16,
    dscp: u8,
    ip_version: IpVersion,
    retain_hours: u32,
    history_max_bytes: u64,
    no_rdns: bool,
}

impl TabDefaults {
    fn from_args(args: &Args, ip_version: IpVersion) -> Self {
        Self {
            interval_ms: args.interval_ms,
            timeout_ms: args.timeout_ms,
            max_hops: args.max_hops,
            packet_size: args.packet_size,
            dscp: args.dscp,
            ip_version,
            retain_hours: args.retain_hours,
            history_max_bytes: args.history_max_bytes(),
            no_rdns: args.no_rdns,
        }
    }

    fn config(self, host: &str, interval_ms: u64, packet_size: u16, dscp: u8) -> MonitorConfig {
        MonitorConfig {
            target: host.to_string(),
            interval_ms: interval_ms.clamp(MIN_INTERVAL_MS, MAX_INTERVAL_MS),
            timeout_ms: self.timeout_ms,
            max_hops: self.max_hops,
            packet_size: packet_size.clamp(MIN_PACKET_SIZE, MAX_PACKET_SIZE),
            dscp: dscp.min(MAX_DSCP),
            ip_version: self.ip_version,
            retain_hours: self.retain_hours,
            history_path: None,
            no_save: true,
            history_max_bytes: self.history_max_bytes,
            no_rdns: self.no_rdns,
            demo: false,
        }
    }
}

/// Choose the cadence for a restored tab, falling back to the launch default
/// when an older state file has no `tab_interval`.
fn restored_interval(tab: &mtrg::state::SavedTab, defaults: &TabDefaults) -> u64 {
    tab.interval_ms.unwrap_or(defaults.interval_ms)
}

/// Choose the MTR view for a restored tab, falling back to the legacy global
/// `mtr_only` value when the file predates per-tab `tab_mtr`.
fn restored_mtr_only(tab: &mtrg::state::SavedTab, fallback: bool) -> bool {
    tab.mtr_only.unwrap_or(fallback)
}

/// Build the GUI's host factory for new tabs.
///
/// Monitor creation is deferred to a background thread, so pressing Enter
/// opens the tab immediately even when the OS probe setup is slow.
fn host_factory(args: &Args, lang: Lang, ip_version: IpVersion) -> HostFactory {
    let defaults = TabDefaults::from_args(args, ip_version);
    Arc::new(move |host: &str| {
        let source: Arc<dyn MonitorSource> = DeferredSource::start_monitor(
            defaults.config(
                host,
                defaults.interval_ms,
                defaults.packet_size,
                defaults.dscp,
            ),
            lang,
        );
        Ok(source)
    })
}

/// Full run: install handlers, prepare the initial source, run the selected
/// loop, stop every tab, and print the final state.
fn run(args: Args) -> Result<(), RunFailure> {
    // Install the process stop flag before any monitor or GUI thread starts.
    // The GUI backend requests the same process-wide singleton.
    let stop = platform::install_stop_flag();
    let has_initial_monitor = args.target.is_some() || args.replay.is_some();
    let persisted = load_persisted_ui(&args);
    let effective_lang = if args.lang_explicit {
        args.lang
    } else {
        persisted
            .saved
            .as_ref()
            .map_or(Lang::default(), |saved| saved.lang)
    };

    let effective_ip_version = if args.ip_version_explicit {
        args.ip_version
    } else {
        persisted
            .saved
            .as_ref()
            .map_or(IpVersion::Auto, |saved| saved.ip_version)
    };

    // Headless, replay, and demo runs need a real monitor before the first
    // status line or frame: failures must be reported immediately and demo
    // screenshots must contain data. An ordinary interactive host tab starts
    // its monitor on a background thread after the window is already visible.
    let eager = args.headless || args.replay.is_some() || args.demo;
    let monitor = if has_initial_monitor && eager {
        Some(start_monitor(&args, effective_ip_version)?)
    } else {
        None
    };
    let gui_source: Option<Arc<dyn MonitorSource>> = if let Some(monitor) = monitor.as_ref() {
        Some(Arc::clone(monitor) as Arc<dyn MonitorSource>)
    } else if has_initial_monitor && !args.headless {
        let config = monitor_config(&args, effective_ip_version)?;
        Some(DeferredSource::start_monitor(config, effective_lang) as Arc<dyn MonitorSource>)
    } else {
        None
    };

    let mut stdout_closed = false;
    let mut headless_end = None;

    if let Some(source) = gui_source.as_ref() {
        let initial = source.snapshot();
        if args.headless {
            match print_header(&initial) {
                Ok(()) => {
                    if let Some(error) = &initial.history_error {
                        stderr_line(&format!("warning: {}", one_line(error)));
                    }
                }
                Err(RunFailure::BrokenPipe) => stdout_closed = true,
                Err(failure) => return Err(failure),
            }
        } else {
            report_gui_start(&initial);
        }
    }

    let replay = gui_source.as_ref().is_some_and(|source| source.is_replay());
    let outcome: Result<Option<UiApp>, RunFailure> = if args.headless {
        let Some(monitor) = monitor.as_ref() else {
            return Err(RunFailure::Runtime(
                "headless mode requires a target".to_string(),
            ));
        };
        if stdout_closed {
            headless_end = Some(HeadlessEnd::BrokenPipe);
            Ok(None)
        } else {
            match run_headless(monitor, &args, stop, replay) {
                Ok(end) => {
                    if end == HeadlessEnd::BrokenPipe {
                        stdout_closed = true;
                    }
                    headless_end = Some(end);
                    Ok(None)
                }
                Err(RunFailure::BrokenPipe) => {
                    stdout_closed = true;
                    headless_end = Some(HeadlessEnd::BrokenPipe);
                    Ok(None)
                }
                Err(failure) => Err(failure),
            }
        }
    } else {
        run_gui(gui_source.as_ref(), &args, &persisted)
            .map(Some)
            .map_err(RunFailure::Runtime)
    };

    // A GUI loop error still owns whatever tabs were created inside `UiApp`;
    // `UiApp::drop` stops them, and the explicit path below stops every tab on
    // a clean return.
    let gui_app = match outcome {
        Ok(app) => app,
        Err(failure) => {
            if let Some(source) = gui_source.as_ref() {
                source.stop();
            }
            if let Some(monitor) = monitor.as_ref() {
                monitor.stop();
            }
            return Err(failure);
        }
    };
    if let Some(app) = gui_app.as_ref() {
        app.stop_all();
        if let Some(error) = app.state_error() {
            stderr_line(&format!(
                "warning: cannot save UI settings: {}",
                one_line(&error)
            ));
        }
    }
    // Always finalize the initial recording too, even when its tab was closed.
    if let Some(source) = gui_source.as_ref() {
        source.stop();
    }
    if let Some(monitor) = monitor.as_ref() {
        monitor.stop();
    }

    let final_snapshot = if args.headless && !replay {
        monitor.as_ref().map(|monitor| monitor.snapshot())
    } else {
        None
    };

    if let Some(snapshot) = final_snapshot.as_ref() {
        if !stdout_closed {
            match print_final(snapshot) {
                Ok(()) => {}
                Err(RunFailure::BrokenPipe) => stdout_closed = true,
                Err(failure) => return Err(failure),
            }
        }
    }

    // The GUI loop hands back its final `UiApp`, which records the actual
    // screenshot outcome; do not trust the filesystem alone.
    if let Some(path) = args.screenshot.as_deref() {
        match gui_app.as_ref().and_then(UiApp::screenshot_result) {
            Some(Ok(())) => {}
            Some(Err(error)) => {
                return Err(RunFailure::Runtime(format!(
                    "cannot write screenshot to {}: {error}",
                    status_path(path)
                )));
            }
            None => {
                return Err(RunFailure::Runtime(format!(
                    "screenshot was not written to {}",
                    status_path(path)
                )));
            }
        }
    }

    // A deadline run that never resolved the target is a runtime error. A
    // broken stdout pipe or a user interrupt still exits cleanly.
    let unresolved_deadline = !stdout_closed
        && matches!(headless_end, Some(HeadlessEnd::Deadline))
        && !replay
        && final_snapshot
            .as_ref()
            .is_some_and(|snapshot| snapshot.resolved.is_none());

    if unresolved_deadline {
        let message = final_snapshot
            .as_ref()
            .and_then(|snapshot| snapshot.resolution_error.clone())
            .unwrap_or_else(|| "target did not resolve before the deadline".to_string());
        return Err(RunFailure::Runtime(message));
    }
    Ok(())
}

/// One-line startup header for headless mode.
fn print_header(snapshot: &Snapshot) -> Result<(), RunFailure> {
    let line = format!(
        "mtrg: target={} resolved={} transport={} state={} interval_ms={} max_hops={} history={}",
        snapshot.target,
        format_resolved(snapshot),
        snapshot.transport,
        snapshot.state,
        snapshot.interval_ms,
        snapshot.max_hops,
        format_history_path(snapshot),
    );
    stdout_line(&line)
}

/// Startup diagnostics for GUI mode (the window is the primary output).
fn report_gui_start(snapshot: &Snapshot) {
    match snapshot.history_path.as_deref() {
        Some(path) if snapshot.state.is_replay() => {
            stderr_line(&format!("replay: {}", status_path(path)));
        }
        Some(path) => stderr_line(&format!("recording: {}", status_path(path))),
        None => stderr_line("recording: not recording"),
    }
    if let Some(error) = &snapshot.history_error {
        stderr_line(&format!("warning: {}", one_line(error)));
    }
}

/// Replay + headless: print the loaded metadata and exit without starting a
/// status loop.
fn print_replay(snapshot: &Snapshot) -> Result<(), RunFailure> {
    let warnings = snapshot
        .history_error
        .as_deref()
        .map_or_else(|| "none".to_string(), one_line);
    let line = format!(
        "replay: path={} target={} created_utc={} interval_ms={} max_hops={} ticks={} span={} span_ms={} state={} warnings={}",
        format_history_path(snapshot),
        snapshot.target,
        timefmt::format_utc_iso8601(snapshot.started_unix_ms),
        snapshot.interval_ms,
        snapshot.max_hops,
        snapshot.ticks,
        timefmt::format_duration(snapshot.span),
        snapshot.span,
        snapshot.state,
        warnings,
    );
    stdout_line(&line)
}

fn format_resolved(snapshot: &Snapshot) -> String {
    snapshot
        .resolved
        .map_or_else(|| "resolving".to_string(), |address| address.to_string())
}

fn format_history_path(snapshot: &Snapshot) -> String {
    snapshot
        .history_path
        .as_deref()
        .map_or_else(|| "not recording".to_string(), status_path)
}

/// Render a user-supplied path for a one-line status or error message.
///
/// Paths are not host-validated and may legally contain control characters,
/// including newlines; interpolating one raw into a line-oriented message would
/// let it split or forge a status line. Controls become `?` and the output is
/// bounded like every other status field.
fn status_path(path: &Path) -> String {
    one_line(&path.display().to_string())
}

fn format_resolution_error(snapshot: &Snapshot) -> String {
    snapshot
        .resolution_error
        .as_deref()
        .map_or_else(|| "none".to_string(), one_line)
}

/// Headless live/demo loop. Prints a compact status line at most once per
/// second (or once per interval when the interval is slower), then returns when
/// the stop flag is set or the duration deadline passes.
fn run_headless(
    monitor: &Arc<Monitor>,
    args: &Args,
    stop: &AtomicBool,
    replay: bool,
) -> Result<HeadlessEnd, RunFailure> {
    if replay {
        print_replay(&monitor.snapshot())?;
        return Ok(HeadlessEnd::Completed);
    }

    let started = Instant::now();
    let deadline = args.duration_secs.map(Duration::from_secs);
    let mut next_status = Duration::ZERO;
    loop {
        let elapsed = started.elapsed();
        if stop.load(Ordering::SeqCst) {
            return Ok(HeadlessEnd::Interrupted);
        }
        if deadline.is_some_and(|limit| elapsed >= limit) {
            return Ok(HeadlessEnd::Deadline);
        }
        if elapsed >= next_status {
            let snapshot = monitor.snapshot();
            if let Err(failure) = print_status(&snapshot) {
                return match failure {
                    RunFailure::BrokenPipe => Ok(HeadlessEnd::BrokenPipe),
                    other => Err(other),
                };
            }
            let cadence_ms = snapshot.interval_ms.max(1000);
            next_status = elapsed + Duration::from_millis(cadence_ms);
        }
        let remaining = deadline
            .map(|limit| limit.saturating_sub(started.elapsed()))
            .unwrap_or(Duration::from_millis(100));
        std::thread::sleep(Duration::from_millis(100).min(remaining));
    }
}

struct HeadlessSummary {
    loss: String,
    last: String,
    average: String,
    history: String,
    history_error: Option<String>,
}

fn headless_summary(snapshot: &Snapshot) -> HeadlessSummary {
    let target = target_hop(snapshot);
    let loss = if target.is_some() {
        format!("{:.1}%", snapshot.recent_loss_pct)
    } else {
        "-".to_string()
    };
    let last = target
        .and_then(|hop| hop.last_ms)
        .map_or_else(|| "-".to_string(), |rtt| format!("{rtt:.1}ms"));
    let average = target
        .and_then(|hop| hop.avg_ms)
        .map_or_else(|| "-".to_string(), |rtt| format!("{rtt:.1}ms"));
    let (history, history_error) = history_status(snapshot);
    HeadlessSummary {
        loss,
        last,
        average,
        history,
        history_error,
    }
}

/// Compact one-line status for the headless loop.
fn print_status(snapshot: &Snapshot) -> Result<(), RunFailure> {
    let summary = headless_summary(snapshot);
    let mut line = format!(
        "state={} ticks={} active={} target_loss={} last={} avg={} history={} resolution_error={}",
        snapshot.state,
        snapshot.ticks,
        snapshot.active_hops,
        summary.loss,
        summary.last,
        summary.average,
        summary.history,
        format_resolution_error(snapshot),
    );
    if let Some(error) = summary.history_error {
        line.push_str(" history_error=");
        line.push_str(&error);
    }
    stdout_line(&line)
}

/// Final summary printed after `monitor.stop()` in headless mode.
fn print_final(snapshot: &Snapshot) -> Result<(), RunFailure> {
    let summary = headless_summary(snapshot);
    let line = format!(
        "final: state={} ticks={} active={} span={} target_loss={} last={} avg={} history={} path={} resolution_error={}",
        snapshot.state,
        snapshot.ticks,
        snapshot.active_hops,
        timefmt::format_duration(snapshot.span),
        summary.loss,
        summary.last,
        summary.average,
        summary.history,
        format_history_path(snapshot),
        format_resolution_error(snapshot),
    );
    stdout_line(&line)?;
    if let Some(error) = summary.history_error {
        stdout_line(&format!("final_warning: {error}"))?;
    }
    Ok(())
}

fn history_status(snapshot: &Snapshot) -> (String, Option<String>) {
    if snapshot.history_path.is_some() {
        (
            format!("{}B", snapshot.history_bytes),
            snapshot.history_error.as_deref().map(one_line),
        )
    } else if snapshot.history_error.is_some() {
        (
            "error".to_string(),
            snapshot.history_error.as_deref().map(one_line),
        )
    } else {
        ("off".to_string(), None)
    }
}

fn target_hop(snapshot: &Snapshot) -> Option<&HopSnapshot> {
    snapshot
        .target_index()
        .and_then(|index| snapshot.hops.get(index))
}

/// Persisted UI data loaded once for a normal GUI run.
struct PersistedUi {
    state_path: Option<PathBuf>,
    saved: Option<SavedState>,
}

/// Resolve and load `ui-state.conf` for an ordinary live GUI run.
///
/// Headless, replay, demo, and screenshot modes skip the file entirely so
/// their output stays deterministic and they never overwrite a user's tabs.
fn load_persisted_ui(args: &Args) -> PersistedUi {
    let persist =
        !args.headless && args.screenshot.is_none() && args.replay.is_none() && !args.demo;
    if !persist {
        return PersistedUi {
            state_path: None,
            saved: None,
        };
    }
    match platform::config_dir() {
        Ok(directory) => {
            let state_path = directory.join(state::FILE_NAME);
            let saved = state::load(&state_path);
            PersistedUi {
                state_path: Some(state_path),
                saved,
            }
        }
        Err(error) => {
            stderr_line(&format!(
                "warning: cannot locate the settings directory: {}",
                one_line(&error.to_string())
            ));
            PersistedUi {
                state_path: None,
                saved: None,
            }
        }
    }
}

/// GUI loop: build the UI options, restored tabs, and host factory, run the
/// platform window, and wait for the requested deadline (or the user) to close
/// it.
fn run_gui(
    initial_source: Option<&Arc<dyn MonitorSource>>,
    args: &Args,
    persisted: &PersistedUi,
) -> Result<UiApp, String> {
    // A screenshot always has a deadline. A plain GUI exits only when the user
    // supplied --exit-after-ms explicitly or chose --duration-secs; the
    // 1500 ms default must not close an ordinary interactive window.
    let exit_after = if args.screenshot.is_some() || args.exit_after_explicit {
        Some(Duration::from_millis(args.exit_after_ms))
    } else {
        args.duration_secs.map(Duration::from_secs)
    };

    let saved_settings = persisted.saved.clone().unwrap_or_default();

    // An explicit command-line display flag wins over the saved value; without
    // one, the last used choice is restored.
    let theme = if args.theme_explicit {
        args.theme
    } else {
        saved_settings.theme
    };
    let lang = if args.lang_explicit {
        args.lang
    } else {
        saved_settings.lang
    };
    let ip_version = if args.ip_version_explicit {
        args.ip_version
    } else {
        saved_settings.ip_version
    };
    let (font_px, zoom_pct) = if args.ui_scale_explicit {
        if args.ui_scale == 2 {
            (28_u32, 200_u32)
        } else {
            (14_u32, 100_u32)
        }
    } else {
        (saved_settings.font_px, saved_settings.zoom_pct)
    };

    let factory = host_factory(args, lang, ip_version);
    let defaults = TabDefaults::from_args(args, ip_version);
    let mut sources: Vec<Arc<dyn MonitorSource>> = Vec::new();
    let mut restored_selections = Vec::new();
    let mut restored_mtr = Vec::new();
    if let Some(source) = initial_source {
        sources.push(Arc::clone(source));
    } else if persisted.state_path.is_some() && args.target.is_none() {
        for saved_tab in &saved_settings.tabs {
            let interval_ms = restored_interval(saved_tab, &defaults);
            let packet_size = saved_tab.packet_size.unwrap_or(defaults.packet_size);
            let dscp = saved_tab.dscp.unwrap_or(defaults.dscp);
            let source: Arc<dyn MonitorSource> = DeferredSource::start_monitor(
                defaults.config(&saved_tab.target, interval_ms, packet_size, dscp),
                lang,
            );
            sources.push(source);
            restored_selections.push(saved_tab.selection);
            restored_mtr.push(restored_mtr_only(saved_tab, saved_settings.mtr_only));
        }
    }

    let options = UiOptions {
        theme,
        ip_version,
        scale: args.ui_scale,
        screenshot: args.screenshot.clone(),
        exit_after,
        lang,
        font_px: Some(font_px),
        zoom_pct: Some(zoom_pct),
        split_x_ratio: persisted.saved.as_ref().map(|saved| saved.split_x_ratio),
        split_y_ratio: persisted.saved.as_ref().map(|saved| saved.split_y_ratio),
        mtr_only: persisted.saved.as_ref().is_some_and(|saved| saved.mtr_only),
        timeframe_ms: persisted.saved.as_ref().map(|saved| saved.timeframe_ms),
        window_width: persisted.saved.as_ref().map(|saved| saved.window_width),
        window_height: persisted.saved.as_ref().map(|saved| saved.window_height),
        active_tab: persisted.saved.as_ref().map_or(0, |saved| saved.active_tab),
        selected_hops: restored_selections,
        mtr_only_tabs: restored_mtr,
        state_path: persisted.state_path.clone(),
    };
    let app = UiApp::with_sources(sources, options, Some(factory));
    let (window_width, window_height) = app.window_size();
    platform::run_gui(app, window_width, window_height).map_err(|error| {
        format!("cannot run the GUI window: {error}\nhint: use --headless to run without a display")
    })
}

/// Keep status/error text on one line with control and bidi characters replaced.
fn one_line(text: &str) -> String {
    let mut clean = String::with_capacity(text.len().min(200));
    for character in text.chars() {
        if clean.len() >= 200 {
            break;
        }
        clean.push(if mtrg::history::is_disallowed_target_char(character) {
            '?'
        } else {
            character
        });
    }
    clean
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_path_status_stays_on_one_line() {
        let mut snapshot = Snapshot::empty();
        snapshot.history_path = Some(std::path::PathBuf::from("bad\n\u{1b}name.mtrg"));
        let text = format_history_path(&snapshot);
        assert_eq!(text, "bad??name.mtrg");
        assert!(!text.contains('\n'), "path split the status line");
        assert!(!text.contains('\u{1b}'), "escape sequence reached stdout");
    }

    #[test]
    fn restored_tab_intervals_are_per_tab_with_a_fallback() {
        let args = Args {
            interval_ms: 1_000,
            ..Args::default()
        };
        let defaults = TabDefaults::from_args(&args, IpVersion::Auto);
        let tab = |interval_ms, mtr_only| mtrg::state::SavedTab {
            target: "example.com".to_string(),
            selection: mtrg::state::SavedSelection::Unspecified,
            interval_ms,
            packet_size: None,
            dscp: None,
            mtr_only,
        };
        assert_eq!(restored_interval(&tab(Some(250), None), &defaults), 250);
        assert_eq!(restored_interval(&tab(Some(5_000), None), &defaults), 5_000);
        assert_eq!(restored_interval(&tab(None, None), &defaults), 1_000);
        assert!(restored_mtr_only(&tab(None, Some(true)), false));
        assert!(!restored_mtr_only(&tab(None, Some(false)), true));
        assert!(restored_mtr_only(&tab(None, None), true));
        // Programmatic values stay inside the supported range.
        assert_eq!(
            defaults.config("example.com", 1, 16, 0).interval_ms,
            MIN_INTERVAL_MS
        );
        assert_eq!(
            defaults.config("example.com", 999_999, 16, 0).interval_ms,
            MAX_INTERVAL_MS
        );
    }
}
