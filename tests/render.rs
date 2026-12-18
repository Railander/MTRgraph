//! Deterministic headless render tests for the platform-neutral UI.
//!
//! The fixture below implements `MonitorSource` directly, so these tests never
//! start the engine, send packets, or open a window. Frames are rendered into a
//! reusable software canvas and inspected pixel by pixel.

mod common;

use std::fs;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::TempDir;

use mtrg::model::{
    HopSnapshot, MonitorSource, RouteEvent, RunState, SampleAgg, Snapshot, ViewData,
};
use mtrg::state::SavedSelection;
use mtrg::stats::nice_ceiling_tenths;
use mtrg::ui::canvas::Canvas;
use mtrg::ui::font;
use mtrg::ui::screenshot::write_ppm;
use mtrg::ui::theme::{DARK, LIGHT};
use mtrg::ui::{HostFactory, Key, MouseButton, UiApp, UiEvent, UiOptions};

const BASE_MS: u64 = 1_796_040_000_000;
const SPAN_MS: u64 = 600_000;

fn addr(value: &str) -> IpAddr {
    value.parse().expect("test IP literal")
}

fn hop(
    ttl: u8,
    address: Option<&str>,
    name: Option<&str>,
    sent: u64,
    recv: u64,
    last: Option<u16>,
    route_changes: u32,
) -> HopSnapshot {
    let min = last.map(|value| f32::from(value.saturating_sub(4)));
    let max = last.map(|value| f32::from(value.saturating_add(6)));
    let avg = last.map(|value| f32::from(value) + 1.5);
    let last_f = last.map(f32::from);
    HopSnapshot {
        ttl,
        addr: address.map(addr),
        name: name.map(str::to_string),
        asn: address.and_then(|ip| {
            if ip.starts_with("198.51.100.") {
                Some(64512)
            } else if ip.starts_with("203.0.113.") {
                Some(64513)
            } else {
                None
            }
        }),
        sent,
        recv,
        loss_pct: if sent == 0 {
            0.0
        } else {
            (sent.saturating_sub(recv) as f32 / sent as f32) * 100.0
        },
        last_ms: last_f,
        min_ms: min,
        max_ms: max,
        avg_ms: avg,
        stddev_ms: last.map(|_| 1.7),
        jitter_ms: last.map(|_| 0.6),
        route_changes,
        alternates: Vec::new(),
    }
}

fn fixture_snapshot() -> Snapshot {
    let mut hops = vec![hop(
        1,
        Some("192.168.1.1"),
        Some("gateway.lan"),
        600,
        600,
        Some(1),
        0,
    )];
    hops.push(hop(2, Some("10.0.0.1"), None, 600, 598, Some(8), 0));
    hops.push(hop(3, None, None, 600, 0, None, 0)); // never answers
    hops.push(hop(
        4,
        Some("172.16.0.4"),
        Some("edge4.example"),
        600,
        540,
        Some(18),
        0,
    ));
    hops.push(hop(5, Some("172.16.0.5"), None, 600, 599, Some(22), 0));
    hops.push(hop(
        6,
        Some("10.0.0.6"),
        Some("core6.example"),
        600,
        596,
        Some(28),
        0,
    ));
    hops.push(hop(
        7,
        Some("10.0.0.9"),
        Some("edge7.example"),
        600,
        590,
        Some(34),
        1,
    ));
    hops.push(hop(8, Some("10.0.0.8"), None, 600, 597, Some(39), 0));
    hops.push(hop(9, Some("198.51.100.9"), None, 600, 599, Some(45), 0));
    hops.push(hop(10, Some("198.51.100.10"), None, 600, 598, Some(50), 0));
    hops.push(hop(
        11,
        Some("203.0.113.11"),
        Some("far.example"),
        600,
        595,
        Some(55),
        0,
    ));
    hops.push(hop(
        12,
        Some("203.0.113.12"),
        Some("target.example"),
        600,
        594,
        Some(60),
        0,
    ));

    Snapshot {
        target: "demo.example".to_string(),
        resolved: Some(addr("203.0.113.12")),
        transport: "DEMO",
        state: RunState::Live,
        interval_ms: 1000,
        max_hops: 30,
        packet_size: mtrg::config::DEFAULT_PACKET_SIZE,
        dscp: mtrg::config::DEFAULT_DSCP,
        ip_version: mtrg::config::IpVersion::Auto,
        started_unix_ms: BASE_MS,
        now_unix_ms: BASE_MS + SPAN_MS,
        ticks: 600,
        active_hops: 12,
        route_len: 12,
        hops,
        span: SPAN_MS,
        recent_loss_pct: 6.5,
        resolution_error: None,
        route_events: Arc::from([RouteEvent {
            unix_ms: BASE_MS + 480_000,
            ttl: 7,
            old: Some(addr("10.0.0.7")),
            new: Some(addr("10.0.0.9")),
        }]),
        generation: 0,
    }
}

struct FixtureState {
    snapshot: Snapshot,
    paused: bool,
    extra_view_lanes: usize,
    sparse_view_columns: Option<usize>,
}

struct Fixture {
    state: Mutex<FixtureState>,
    generation: AtomicU64,
    view_calls: AtomicU64,
    reuse_calls: AtomicU64,
    last_range: Mutex<Option<(u64, u64, u32)>>,
}

impl Fixture {
    fn new() -> Self {
        let snapshot = fixture_snapshot();
        Self {
            state: Mutex::new(FixtureState {
                snapshot,
                paused: false,
                extra_view_lanes: 0,
                sparse_view_columns: None,
            }),
            generation: AtomicU64::new(0),
            view_calls: AtomicU64::new(0),
            reuse_calls: AtomicU64::new(0),
            last_range: Mutex::new(None),
        }
    }

    fn bump(&self) {
        self.generation.fetch_add(1, Ordering::Relaxed);
    }

    fn view_calls(&self) -> u64 {
        self.view_calls.load(Ordering::Relaxed)
    }

    fn reuse_calls(&self) -> u64 {
        self.reuse_calls.load(Ordering::Relaxed)
    }

    fn last_range(&self) -> Option<(u64, u64, u32)> {
        *self.last_range.lock().expect("fixture range lock")
    }

    fn paused(&self) -> bool {
        self.state.lock().expect("fixture state lock").paused
    }

    fn set_state(&self, state: RunState) {
        let mut guard = self.state.lock().expect("fixture state lock");
        guard.snapshot.state = state;
        guard.paused = state == RunState::Paused;
        drop(guard);
        self.bump();
    }

    /// Shape the view independently of the current snapshot: append blank
    /// historical lanes and/or leave only the first `sparse_columns` sampled.
    fn set_view_shape(&self, extra_lanes: usize, sparse_columns: Option<usize>) {
        let mut guard = self.state.lock().expect("fixture state lock");
        guard.extra_view_lanes = extra_lanes;
        guard.sparse_view_columns = sparse_columns;
        drop(guard);
        self.bump();
    }
}

fn edit_snapshot(fixture: &Fixture, edit: impl FnOnce(&mut Snapshot)) {
    {
        let mut guard = fixture.state.lock().expect("fixture state lock");
        edit(&mut guard.snapshot);
    }
    fixture.bump();
}

impl MonitorSource for Fixture {
    fn snapshot(&self) -> Snapshot {
        self.state
            .lock()
            .expect("fixture state lock")
            .snapshot
            .clone()
    }

    fn view(&self, t0_ms: u64, t1_ms: u64, width: u32) -> ViewData {
        self.view_calls.fetch_add(1, Ordering::Relaxed);
        *self.last_range.lock().expect("fixture range lock") = Some((t0_ms, t1_ms, width));
        let snapshot = self.snapshot();
        let (extra_view_lanes, sparse_view_columns) = {
            let guard = self.state.lock().expect("fixture state lock");
            (guard.extra_view_lanes, guard.sparse_view_columns)
        };
        let width = width.max(1);
        let bases = [1_u16, 8, 0, 18, 22, 28, 34, 39, 45, 50, 55, 60];
        let mut lanes = Vec::with_capacity(snapshot.hops.len());
        let mut highest = 0_u16;
        for (hop_index, hop) in snapshot.hops.iter().enumerate() {
            let mut lane = vec![SampleAgg::default(); width as usize];
            for (column, agg) in lane.iter_mut().enumerate() {
                let percent = (column as u64 * 100 / u64::from(width)) as u32;
                let hop_loss_window = hop_index == 3 && (20..30).contains(&percent);
                let target_loss_window = hop_index == 11 && (58..63).contains(&percent);
                let periodic_loss = (column as u64 + hop_index as u64 * 3) % 197 == 0;
                let loss = hop_index == 2 || hop_loss_window || target_loss_window || periodic_loss;
                if loss {
                    agg.push(None);
                    agg.push(None);
                    continue;
                }
                let base = bases.get(hop_index).copied().unwrap_or(60);
                let wave = ((column as u64 * 7 + hop_index as u64 * 13) % 11) as u16;
                let spike = if hop_index == 11 && column % 53 == 0 {
                    280
                } else {
                    0
                };
                let value = base
                    .saturating_add(wave)
                    .saturating_add(spike)
                    .saturating_mul(10);
                highest = highest.max(value);
                let _ = hop;
                agg.push(Some(value));
                agg.push(Some(value.saturating_add(30)));
            }
            if let Some(limit) = sparse_view_columns {
                for agg in lane.iter_mut().skip(limit) {
                    *agg = SampleAgg::default();
                }
            }
            lanes.push(lane);
        }
        for _ in 0..extra_view_lanes {
            lanes.push(vec![SampleAgg::default(); width as usize]);
        }
        ViewData {
            t0_ms,
            t1_ms,
            width,
            y_max_ms: nice_ceiling_tenths(highest),
            lanes,
        }
    }

    fn generation(&self) -> u64 {
        self.generation.load(Ordering::Relaxed)
    }

    fn view_reusing(&self, previous: &ViewData, t0_ms: u64, t1_ms: u64, width: u32) -> ViewData {
        self.reuse_calls.fetch_add(1, Ordering::Relaxed);
        let _ = previous;
        self.view(t0_ms, t1_ms, width)
    }

    fn set_paused(&self, paused: bool) {
        let mut guard = self.state.lock().expect("fixture state lock");
        guard.paused = paused;
        guard.snapshot.state = if paused {
            RunState::Paused
        } else {
            RunState::Live
        };
        drop(guard);
        self.bump();
    }

    fn set_interval(&self, interval_ms: u64) -> Result<(), String> {
        if !(mtrg::config::MIN_INTERVAL_MS..=mtrg::config::MAX_INTERVAL_MS).contains(&interval_ms) {
            return Err("interval out of range".to_string());
        }
        let mut guard = self.state.lock().expect("fixture state lock");
        guard.snapshot.interval_ms = interval_ms;
        drop(guard);
        self.bump();
        Ok(())
    }

    fn stop(&self) {
        self.set_state(RunState::Stopped);
    }
}

fn make_app(theme: mtrg::ui::ThemeChoice) -> (Arc<Fixture>, UiApp) {
    let fixture = Arc::new(Fixture::new());
    let app = UiApp::new(
        Arc::clone(&fixture) as Arc<dyn MonitorSource>,
        UiOptions {
            theme,
            ..dark_options()
        },
    );
    (fixture, app)
}

/// Render tests assert dark-theme palette constants.
fn dark_options() -> UiOptions {
    UiOptions {
        theme: mtrg::ui::ThemeChoice::Dark,
        ..UiOptions::default()
    }
}

fn draw(app: &mut UiApp, width: u32, height: u32) -> Canvas {
    // The tab strip raises the enforced minimum; tests keep asking for the
    // documented content sizes and let the app grow the window to its minimum.
    let (min_width, min_height) = app.minimum_window_size();
    let width = width.max(min_width);
    let height = height.max(min_height);
    assert!(app.handle(UiEvent::Resize { width, height }));
    let mut canvas = Canvas::new(1, 1);
    app.update();
    app.draw(&mut canvas);
    assert_eq!((canvas.width(), canvas.height()), (width, height));
    canvas
}

fn count_color(canvas: &Canvas, color: u32) -> usize {
    canvas
        .pixels()
        .iter()
        .filter(|pixel| **pixel == color)
        .count()
}

fn distinct_colors(canvas: &Canvas) -> usize {
    let mut colors: Vec<u32> = canvas.pixels().to_vec();
    colors.sort_unstable();
    colors.dedup();
    colors.len()
}

fn pixel_at(canvas: &Canvas, x: u32, y: u32) -> u32 {
    canvas.pixels()[(y * canvas.width() + x) as usize]
}

fn header_pixels(canvas: &Canvas) -> &[u32] {
    &canvas.pixels()[..(canvas.width() * 56) as usize]
}

fn parse_ppm(bytes: &[u8]) -> (u32, u32, Vec<u32>) {
    let mut parts = bytes.splitn(4, |byte| *byte == b'\n');
    assert_eq!(parts.next(), Some(b"P6".as_slice()), "PPM magic");
    let dimensions = std::str::from_utf8(parts.next().expect("dimensions")).expect("utf8");
    let mut dimensions = dimensions.split_whitespace();
    let width: u32 = dimensions.next().expect("width").parse().expect("width");
    let height: u32 = dimensions.next().expect("height").parse().expect("height");
    assert_eq!(parts.next(), Some(b"255".as_slice()), "PPM max value");
    let data = parts.next().expect("pixel bytes");
    assert_eq!(data.len(), width as usize * height as usize * 3);
    let pixels = data
        .chunks_exact(3)
        .map(|rgb| (u32::from(rgb[0]) << 16) | (u32::from(rgb[1]) << 8) | u32::from(rgb[2]))
        .collect();
    (width, height, pixels)
}

#[test]
fn renders_both_reference_sizes_with_expected_colors() {
    for (width, height) in [(1280, 820), (900, 600)] {
        let (fixture, mut app) = make_app(mtrg::ui::ThemeChoice::Dark);
        let canvas = draw(&mut app, width, height);
        assert!(distinct_colors(&canvas) > 20, "frame looks flat");
        assert!(count_color(&canvas, DARK.background) > 1000, "background");
        assert!(count_color(&canvas, DARK.panel) > 1000, "panels");
        assert!(count_color(&canvas, DARK.text) > 100, "text pixels");
        assert!(count_color(&canvas, DARK.loss) > 20, "loss red");
        assert!(count_color(&canvas, DARK.target) > 10, "target waveform");
        assert!(count_color(&canvas, DARK.hop_color(7)) > 5, "route marker");
        // Target hop must not paint a tinted background in the graph area.
        if width == 1280 {
            let canvas_ref = &canvas;
            let graph_target_bg = (80..800_u32)
                .flat_map(|y| (60..630_u32).map(move |x| pixel_at(canvas_ref, x, y)))
                .filter(|&p| p == DARK.target_bg)
                .count();
            assert_eq!(
                graph_target_bg, 0,
                "target hop has no graph background tint"
            );
        }
        assert_eq!(
            fixture.view_calls(),
            1,
            "one main view aggregation per frame while focus panel is collapsed"
        );
        assert!(fixture.last_range().is_some());
        let darker = canvas.pixels().iter().filter(|pixel| **pixel == 0).count();
        assert_eq!(darker, 0, "no uninitialized pixels");
    }
}

#[test]
fn all_hops_view_labels_every_lane_with_its_responder() {
    let fixture = Arc::new(Fixture::new());
    let mut app = UiApp::new(
        Arc::clone(&fixture) as Arc<dyn MonitorSource>,
        UiOptions {
            theme: mtrg::ui::ThemeChoice::Dark,
            selected_hops: vec![SavedSelection::Cleared],
            ..dark_options()
        },
    );
    let canvas = draw(&mut app, 1280, 820);

    // Main graph: 12 hops over a 716 px plot make 59 px bands starting at
    // y = 80. Each one-line label sits 4 px into its band, and its top border
    // is the hop color blended into the theme grid.
    for (row, color) in [
        (0_u32, DARK.hop_color(1)),
        (1, DARK.hop_color(2)),
        (11, DARK.target),
    ] {
        let top = 80 + row * 59 + 4;
        assert_eq!(
            pixel_at(&canvas, 70, top),
            mtrg::ui::theme::blend(color, DARK.grid, 4),
            "main lane {row} label border"
        );
    }
    let canvas_ref = &canvas;
    let graph_target_bg = (80..800_u32)
        .flat_map(|y| (60..630_u32).map(move |x| pixel_at(canvas_ref, x, y)))
        .filter(|&p| p == DARK.target_bg)
        .count();
    assert_eq!(
        graph_target_bg, 0,
        "unselected target hop has no graph background tint"
    );

    // Brush a focus range on the main graph so the zoomed graph appears and labels its lanes.
    assert!(app.handle(UiEvent::MouseDown {
        x: 120,
        y: 140,
        button: MouseButton::Left,
    }));
    assert!(app.handle(UiEvent::MouseMove { x: 260, y: 140 }));
    assert!(app.handle(UiEvent::MouseUp {
        x: 260,
        y: 140,
        button: MouseButton::Left,
    }));
    let zoomed = draw(&mut app, 1280, 820);
    // The zoomed graph labels its 26 px bands from y = 476.
    assert_eq!(
        pixel_at(&zoomed, 710, 480),
        mtrg::ui::theme::blend(DARK.hop_color(1), DARK.grid, 4),
        "zoomed lane 0 label border"
    );
}

#[test]
fn route_len_zero_never_marks_a_last_hop_as_target() {
    let fixture = Arc::new(Fixture::new());
    let mut app = UiApp::new(
        Arc::clone(&fixture) as Arc<dyn MonitorSource>,
        UiOptions {
            theme: mtrg::ui::ThemeChoice::Dark,
            selected_hops: vec![SavedSelection::Cleared],
            ..dark_options()
        },
    );
    edit_snapshot(&fixture, |snapshot| {
        snapshot.route_len = 0;
        snapshot.ticks = 600;
        snapshot.recent_loss_pct = 42.0;
        snapshot.resolved = Some(addr("203.0.113.12"));
    });
    let unknown = draw(&mut app, 1280, 820);
    assert_eq!(
        count_color(&unknown, DARK.target_bg),
        0,
        "no target row highlight without route_len"
    );

    edit_snapshot(&fixture, |snapshot| {
        snapshot.route_len = 12;
        snapshot.recent_loss_pct = 100.0;
        if let Some(hop) = snapshot.hops.last_mut() {
            hop.recv = 0;
            hop.loss_pct = 100.0;
            hop.last_ms = None;
            hop.min_ms = None;
            hop.max_ms = None;
            hop.avg_ms = None;
            hop.stddev_ms = None;
            hop.jitter_ms = None;
        }
    });
    let lost = draw(&mut app, 1280, 820);
    assert!(
        count_color(&lost, DARK.target_bg) > 10,
        "known target remains highlighted at 100% loss"
    );
    assert!(count_color(&lost, DARK.loss) > 50, "loss rendering");
}

#[test]
fn resolution_error_and_transport_are_visible_while_resolving() {
    let (fixture, mut app) = make_app(mtrg::ui::ThemeChoice::Dark);
    edit_snapshot(&fixture, |snapshot| {
        snapshot.state = RunState::Resolving;
        snapshot.resolved = None;
        snapshot.ticks = 0;
        snapshot.active_hops = 0;
        snapshot.route_len = 0;
        snapshot.hops.clear();
        snapshot.route_events = Arc::from([]);
        snapshot.recent_loss_pct = 0.0;
        snapshot.transport = "ICMP";
        snapshot.resolution_error = None;
    });
    let with_transport = draw(&mut app, 900, 600);
    edit_snapshot(&fixture, |snapshot| {
        snapshot.transport = "";
    });
    let without_transport = draw(&mut app, 900, 600);
    assert_ne!(
        with_transport.pixels(),
        without_transport.pixels(),
        "transport is shown while resolving"
    );

    edit_snapshot(&fixture, |snapshot| {
        snapshot.transport = "ICMP";
        snapshot.resolution_error = Some("temporary failure in name resolution".to_string());
    });
    let failed = draw(&mut app, 900, 600);
    assert_ne!(
        with_transport.pixels(),
        failed.pixels(),
        "resolution error changes the frame"
    );
    assert!(
        count_color(&failed, DARK.loss) > count_color(&with_transport, DARK.loss),
        "error uses the loss color"
    );
}

#[test]
fn one_hop_snapshot_ignores_a_thirty_lane_historical_view() {
    let shrink = |snapshot: &mut Snapshot| {
        snapshot.hops.truncate(1);
        snapshot.active_hops = 1;
        snapshot.route_len = 1;
        snapshot.resolved = snapshot.hops[0].addr;
        snapshot.recent_loss_pct = 0.0;
        snapshot.route_events = Arc::from([]);
    };

    let (fixture, mut app) = make_app(mtrg::ui::ThemeChoice::Dark);
    edit_snapshot(&fixture, shrink);
    let one_lane = draw(&mut app, 1280, 820);

    let (fixture, mut app) = make_app(mtrg::ui::ThemeChoice::Dark);
    edit_snapshot(&fixture, shrink);
    fixture.set_view_shape(29, None);
    let thirty_lanes = draw(&mut app, 1280, 820);
    assert_eq!(
        one_lane.pixels(),
        thirty_lanes.pixels(),
        "historical view lanes must not create phantom bands"
    );
}

#[test]
fn header_shows_elapsed_timer() {
    let (fixture, mut app) = make_app(mtrg::ui::ThemeChoice::Dark);
    edit_snapshot(&fixture, |snapshot| {
        snapshot.now_unix_ms = snapshot.started_unix_ms + 61_000;
    });
    let first = draw(&mut app, 1280, 820);

    let (fixture, mut app) = make_app(mtrg::ui::ThemeChoice::Dark);
    edit_snapshot(&fixture, |snapshot| {
        snapshot.now_unix_ms = snapshot.started_unix_ms + 62_000;
    });
    let second = draw(&mut app, 1280, 820);
    assert_ne!(
        header_pixels(&first),
        header_pixels(&second),
        "elapsed timer is rendered in the header"
    );
}

#[test]
fn minimum_window_size_clamps_resize_events() {
    let (_fixture, mut app) = make_app(mtrg::ui::ThemeChoice::Dark);
    assert_eq!(app.minimum_window_size(), (900, 640));
    let mut canvas = Canvas::new(1, 1);
    app.handle(UiEvent::Resize {
        width: 320,
        height: 200,
    });
    app.update();
    app.draw(&mut canvas);
    assert_eq!((canvas.width(), canvas.height()), (900, 640));

    let fixture = Arc::new(Fixture::new());
    let mut app = UiApp::new(
        Arc::clone(&fixture) as Arc<dyn MonitorSource>,
        UiOptions {
            scale: 2,
            ..dark_options()
        },
    );
    assert_eq!(app.minimum_window_size(), (1280, 900));
    let mut canvas = Canvas::new(1, 1);
    app.handle(UiEvent::Resize {
        width: 900,
        height: 600,
    });
    app.update();
    app.draw(&mut canvas);
    assert_eq!((canvas.width(), canvas.height()), (1280, 900));
}

#[test]
fn body_reclaims_bottom_area_at_reference_sizes() {
    for (scale, width, height) in [(1, 1280, 820), (1, 900, 600), (2, 1280, 820)] {
        let fixture = Arc::new(Fixture::new());
        edit_snapshot(&fixture, |snapshot| {
            snapshot.state = RunState::Stopped;
        });
        let mut app = UiApp::new(
            Arc::clone(&fixture) as Arc<dyn MonitorSource>,
            UiOptions {
                scale,
                ..dark_options()
            },
        );
        let canvas = draw(&mut app, width, height);
        assert!(
            distinct_colors(&canvas) > 5,
            "renders cleanly at scale {scale} {width}x{height}"
        );
    }
}

#[test]
fn route_events_beyond_the_target_are_ignored() {
    let (fixture, mut app) = make_app(mtrg::ui::ThemeChoice::Dark);
    let base = draw(&mut app, 1280, 820);
    edit_snapshot(&fixture, |snapshot| {
        let mut events = snapshot.route_events.to_vec();
        events.push(RouteEvent {
            unix_ms: BASE_MS + 500_000,
            ttl: 15,
            old: Some(addr("10.9.0.1")),
            new: Some(addr("10.9.0.2")),
        });
        snapshot.route_events = events.into();
    });
    let beyond = draw(&mut app, 1280, 820);
    assert_eq!(
        base.pixels(),
        beyond.pixels(),
        "events past route_len affect neither markers nor footer"
    );

    edit_snapshot(&fixture, |snapshot| {
        let mut events = snapshot.route_events.to_vec();
        events.push(RouteEvent {
            unix_ms: BASE_MS + 510_000,
            ttl: 12,
            old: Some(addr("203.0.113.12")),
            new: Some(addr("203.0.113.99")),
        });
        snapshot.route_events = events.into();
    });
    let inside = draw(&mut app, 1280, 820);
    assert_ne!(
        beyond.pixels(),
        inside.pixels(),
        "an event at the target TTL is still drawn"
    );
}

#[test]
fn starter_route_events_are_not_drawn_and_changes_use_hop_color() {
    let (fixture, mut app) = make_app(mtrg::ui::ThemeChoice::Dark);
    edit_snapshot(&fixture, |snapshot| {
        snapshot.route_events = Arc::from([]);
    });
    let clean = draw(&mut app, 1280, 820);

    edit_snapshot(&fixture, |snapshot| {
        let mut events = snapshot.route_events.to_vec();
        events.push(RouteEvent {
            unix_ms: BASE_MS,
            ttl: 3,
            old: None,
            new: Some(addr("10.0.0.3")),
        });
        snapshot.route_events = events.into();
    });
    let with_starter = draw(&mut app, 1280, 820);
    assert_eq!(
        clean.pixels(),
        with_starter.pixels(),
        "initial discovery events (old == None) must not draw a starter line"
    );

    edit_snapshot(&fixture, |snapshot| {
        let mut events = snapshot.route_events.to_vec();
        events.push(RouteEvent {
            unix_ms: BASE_MS + 480_000,
            ttl: 4,
            old: Some(addr("10.0.0.4")),
            new: Some(addr("10.0.0.44")),
        });
        snapshot.route_events = events.into();
    });
    let with_change = draw(&mut app, 1280, 820);
    let hop_color = DARK.hop_color(4);
    assert!(
        count_color(&with_change, hop_color) > count_color(&clean, hop_color),
        "route-change marker should use the hop's color"
    );
    assert_eq!(
        count_color(&with_change, DARK.route),
        count_color(&clean, DARK.route),
        "route-change marker should not add yellow theme.route pixels"
    );
}

#[test]
fn selected_table_row_draws_one_pixel_four_side_border() {
    let (_fixture, mut app) = make_app(mtrg::ui::ThemeChoice::Dark);
    let mut canvas = draw(&mut app, 1280, 820);
    // Select the first visible table row.
    assert!(app.handle(UiEvent::MouseDown {
        x: 850,
        y: 150,
        button: MouseButton::Left,
    }));
    app.draw(&mut canvas);
    let mut min_x = u32::MAX;
    let mut max_x = 0_u32;
    let mut min_y = u32::MAX;
    let mut max_y = 0_u32;
    for y in 0..canvas.height() {
        for x in 0..canvas.width() {
            if pixel_at(&canvas, x, y) == DARK.row_selected {
                min_x = min_x.min(x);
                max_x = max_x.max(x);
                min_y = min_y.min(y);
                max_y = max_y.max(y);
            }
        }
    }
    assert!(min_x < max_x && min_y < max_y, "selected row visible");
    // The 1px 4-side border surrounds the row_selected fill.
    let left = min_x - 1;
    let right = max_x + 1;
    let top = min_y - 1;
    let bottom = max_y + 1;
    let border_color = DARK.accent;
    let mid_x = (left + right) / 2;
    let mid_y = (top + bottom) / 2;
    assert_eq!(
        pixel_at(&canvas, left, top),
        border_color,
        "top-left corner"
    );
    assert_eq!(
        pixel_at(&canvas, right, top),
        border_color,
        "top-right corner"
    );
    assert_eq!(
        pixel_at(&canvas, left, bottom),
        border_color,
        "bottom-left corner"
    );
    assert_eq!(
        pixel_at(&canvas, right, bottom),
        border_color,
        "bottom-right corner"
    );
    assert_eq!(pixel_at(&canvas, mid_x, top), border_color, "top edge");
    assert_eq!(
        pixel_at(&canvas, mid_x, bottom),
        border_color,
        "bottom edge"
    );
    assert_eq!(pixel_at(&canvas, left, mid_y), border_color, "left edge");
    assert_eq!(pixel_at(&canvas, right, mid_y), border_color, "right edge");
    assert_eq!(
        pixel_at(&canvas, left + 1, mid_y),
        DARK.row_selected,
        "no 3px left bar inside the 1px border"
    );
    assert_eq!(
        pixel_at(&canvas, left + 2, mid_y),
        DARK.row_selected,
        "no 3px left bar inside the 1px border"
    );
}

#[test]
fn hover_snaps_to_the_nearest_sampled_column() {
    let (fixture, mut app) = make_app(mtrg::ui::ThemeChoice::Dark);
    // 300 sampled columns out of 580, matching 5 minutes of 1 s ticks.
    fixture.set_view_shape(0, Some(300));
    let mut canvas = draw(&mut app, 1280, 820);
    // Main graph data starts at x = 46 with width = 594; x = 351 is column 305.
    assert!(app.handle(UiEvent::MouseMove { x: 351, y: 140 }));
    app.draw(&mut canvas);
    let guide = mtrg::ui::theme::blend(DARK.accent, DARK.background, 3);
    assert_eq!(
        pixel_at(&canvas, 345, 110),
        guide,
        "crosshair snaps six columns left to the nearest sample"
    );
    assert_ne!(
        pixel_at(&canvas, 351, 110),
        guide,
        "the empty hovered column is not used"
    );
    assert!(count_color(&canvas, DARK.panel_alt) > 0, "tooltip");
}

#[test]
fn light_theme_and_help_overlay_redraw() {
    let (_fixture, mut app) = make_app(mtrg::ui::ThemeChoice::Dark);
    let dark = draw(&mut app, 1280, 820);
    assert!(count_color(&dark, DARK.background) > 1000);

    assert!(app.handle(UiEvent::Key {
        key: Key::Char('t')
    }));
    let light = draw(&mut app, 1280, 820);
    assert!(count_color(&light, LIGHT.background) > 1000);
    assert!(count_color(&light, LIGHT.panel) > 1000);
    assert!(count_color(&light, LIGHT.text) > 100);
    assert!(count_color(&light, LIGHT.loss) > 10);

    assert!(app.handle(UiEvent::Key { key: Key::F1 }));
    let help = draw(&mut app, 1280, 820);
    assert_ne!(help.pixels(), light.pixels(), "help changes the frame");
    assert!(!app.wants_quit());
    assert!(app.handle(UiEvent::Key { key: Key::Escape }));
    assert!(!app.wants_quit(), "escape closes help first");
    assert!(!app.handle(UiEvent::Key { key: Key::Escape }));
    assert!(app.wants_quit());
}

#[test]
fn view_cache_reuses_aggregation_until_data_changes() {
    let (fixture, mut app) = make_app(mtrg::ui::ThemeChoice::Dark);
    let mut canvas = Canvas::new(1, 1);
    app.handle(UiEvent::Resize {
        width: 1280,
        height: 820,
    });
    app.update();
    app.draw(&mut canvas);
    assert_eq!(fixture.view_calls(), 1);
    app.draw(&mut canvas);
    assert_eq!(fixture.view_calls(), 1, "cache hit on unchanged frame");

    fixture.bump();
    assert!(app.update());
    app.draw(&mut canvas);
    assert_eq!(fixture.view_calls(), 2, "generation invalidates main view");
    app.draw(&mut canvas);
    assert_eq!(fixture.view_calls(), 2);
}

#[test]
fn live_reuse_stops_at_the_retention_edge() {
    let (fixture, mut app) = make_app(mtrg::ui::ThemeChoice::Dark);
    let mut canvas = Canvas::new(1, 1);
    app.handle(UiEvent::Resize {
        width: 1280,
        height: 820,
    });
    app.update();
    app.draw(&mut canvas);
    assert_eq!(fixture.reuse_calls(), 0, "the first frame has no cache");

    // The selected 5-minute window is now longer than the measured retention.
    edit_snapshot(&fixture, |snapshot| snapshot.span = 30_000);
    fixture.bump();
    assert!(app.update());
    app.draw(&mut canvas);
    assert_eq!(
        fixture.reuse_calls(),
        0,
        "a follow view beyond retention must rebuild instead of shifting evicted data"
    );

    // Once the window is inside retention again, the next refresh may reuse.
    edit_snapshot(&fixture, |snapshot| snapshot.span = SPAN_MS);
    fixture.bump();
    assert!(app.update());
    app.draw(&mut canvas);
    assert!(
        fixture.reuse_calls() > 0,
        "a follow view inside retention reuses the cached buckets"
    );
}

#[test]
fn wheel_zoom_drag_pan_and_live_follow() {
    let (fixture, mut app) = make_app(mtrg::ui::ThemeChoice::Dark);
    let mut canvas = draw(&mut app, 1280, 820);
    let initial = fixture.last_range().expect("initial range");
    assert_eq!(initial.2, 594);
    let initial_span = initial.1 - initial.0;

    // Wheel zoom on a live graph changes only the span: the right edge stays
    // pinned to the newest data, so the graph keeps advancing instead of
    // freezing where the cursor happened to be. One notch in is 1.25x.
    assert!(app.handle(UiEvent::Wheel {
        x: 300,
        y: 300,
        delta: 1,
    }));
    app.draw(&mut canvas);
    let zoomed = fixture.last_range().expect("zoomed range");
    assert_eq!(initial_span * 4 / 5, zoomed.1 - zoomed.0);
    assert_eq!(
        zoomed.1,
        BASE_MS + SPAN_MS,
        "a live wheel zoom keeps the live edge pinned"
    );
    assert!(zoomed.0 > initial.0);

    // R restores the last integer timeframe and returns to live-follow.
    assert!(app.handle(UiEvent::Key {
        key: Key::Char('r')
    }));
    app.draw(&mut canvas);
    let live = fixture.last_range().expect("live range");
    assert_eq!(live.1, BASE_MS + SPAN_MS);
    assert_eq!(live.1 - live.0, initial_span);

    // Right-drag moves the main window into the past; the span is unchanged.
    assert!(app.handle(UiEvent::MouseDown {
        x: 300,
        y: 300,
        button: MouseButton::Right,
    }));
    assert!(app.handle(UiEvent::MouseMove { x: 350, y: 300 }));
    assert!(app.handle(UiEvent::MouseUp {
        x: 350,
        y: 300,
        button: MouseButton::Right,
    }));
    app.draw(&mut canvas);
    let panned = fixture.last_range().expect("panned range");
    assert!(panned.1 < BASE_MS + SPAN_MS);
    let panned_span = panned.1 - panned.0;
    assert_eq!(
        panned_span % u64::from(panned.2),
        0,
        "a historical pan uses whole output columns"
    );
    assert!(
        panned_span.abs_diff(live.1 - live.0) <= u64::from(panned.2) / 2 + 1,
        "pan span stays within half a pixel of the live span"
    );
    assert!(
        fixture.reuse_calls() > 0,
        "a pan asks the source to reuse the cached view"
    );

    // R restores the last integer timeframe and both graphs' defaults.
    assert!(app.handle(UiEvent::Key {
        key: Key::Char('r')
    }));
    app.draw(&mut canvas);
    let ended = fixture.last_range().expect("end range");
    assert_eq!(ended.1, BASE_MS + SPAN_MS);
}

#[test]
fn controls_pause_resume_presets_interval_and_reset() {
    let fixture = Arc::new(Fixture::new());
    let mut app = UiApp::new(
        Arc::clone(&fixture) as Arc<dyn MonitorSource>,
        dark_options(),
    );
    let mut canvas = draw(&mut app, 1280, 820);

    assert!(app.handle(UiEvent::Key { key: Key::Space }));
    assert!(fixture.paused());
    assert!(app.update());
    app.draw(&mut canvas);
    assert!(app.handle(UiEvent::Key { key: Key::Space }));
    assert!(!fixture.paused());
    assert!(app.update());

    // Preset buttons are laid out before the first frame and remain hittable.
    assert!(app.handle(UiEvent::MouseDown {
        x: 175,
        y: 60,
        button: MouseButton::Left,
    }));
    app.draw(&mut canvas);
    assert!(!app.wants_quit());

    assert!(app.handle(UiEvent::Key { key: Key::Plus }));
    assert!(app.update());
    app.draw(&mut canvas);
    let interval = fixture.snapshot().interval_ms;
    assert!(interval > 1000);
    assert!(app.handle(UiEvent::Key { key: Key::Minus }));
    assert!(app.update());

    // Timeframe hotkeys and the reset control use the last integer span.
    assert!(app.handle(UiEvent::Key {
        key: Key::Char('3')
    }));
    assert!(app.handle(UiEvent::Key {
        key: Key::Char('r')
    }));
    assert!(!app.handle(UiEvent::Key {
        key: Key::Char('e')
    }));
}

#[test]
fn event_storms_and_extreme_sizes_do_not_panic() {
    let (_fixture, mut app) = make_app(mtrg::ui::ThemeChoice::Dark);
    let mut canvas = Canvas::new(1, 1);
    let sizes = [
        (900, 600),
        (1280, 820),
        (1, 1),
        (0, 0),
        (8, 8),
        (2000, 700),
        (u32::MAX, u32::MAX),
    ];
    let keys = [
        Key::Escape,
        Key::Space,
        Key::Left,
        Key::Right,
        Key::Up,
        Key::Down,
        Key::F1,
        Key::Char('r'),
        Key::Char('3'),
        Key::Char('x'),
        Key::Char('+'),
        Key::Char('-'),
        Key::Plus,
        Key::Minus,
        Key::Enter,
        Key::Tab,
    ];
    for (round, (width, height)) in sizes.iter().enumerate() {
        app.handle(UiEvent::Resize {
            width: *width,
            height: *height,
        });
        for step in 0..40_usize {
            let x = (step as i32 * 37 + round as i32 * 11) % 1400;
            let y = (step as i32 * 23 + round as i32 * 7) % 900;
            match step % 8 {
                0 => {
                    app.handle(UiEvent::MouseMove { x, y });
                }
                1 => {
                    app.handle(UiEvent::MouseDown {
                        x,
                        y,
                        button: MouseButton::Left,
                    });
                }
                2 => {
                    app.handle(UiEvent::MouseUp {
                        x,
                        y,
                        button: MouseButton::Left,
                    });
                }
                3 => {
                    app.handle(UiEvent::Wheel {
                        x,
                        y,
                        delta: if step % 16 == 3 { 1 } else { -1 },
                    });
                }
                4 => {
                    app.handle(UiEvent::Key {
                        key: keys[step % keys.len()],
                    });
                }
                5 => {
                    app.handle(UiEvent::Focus(step % 2 == 0));
                }
                _ => {}
            }
        }
        app.update();
        app.draw(&mut canvas);
        assert!(!canvas.is_empty());
    }
    assert!(!app.needs_redraw() || app.wants_quit());
}

#[test]
fn font_coverage_fit_text_and_control_sanitizing() {
    for code in font::FIRST_CHAR..=font::LAST_CHAR {
        let ch = char::from(code);
        assert!(font::has_glyph(ch), "missing glyph {ch:?}");
        assert_eq!(font::advance(&ch.to_string(), 1), font::ADVANCE);
    }
    assert!(!font::has_glyph('\n'));
    assert_eq!(font::text_width("abc", 2), 48);
    assert_eq!(font::line_height(2), 26);
    assert_eq!(font::fit_text("abcdef", 40, 1), "ab...");
    assert_eq!(font::fit_text("a\nb\tc", 80, 1), "abc");
    assert!(font::advance(&font::fit_text("long target.example", 37, 1), 1) <= 37);

    let mut control = Canvas::new(80, 20);
    font::draw_text(&mut control, 0, 0, "a\n\tb", 0x00FF_FFFF, 1);
    let mut plain = Canvas::new(80, 20);
    font::draw_text(&mut plain, 0, 0, "ab", 0x00FF_FFFF, 1);
    assert_eq!(control.pixels(), plain.pixels());
}

#[test]
fn ppm_round_trip_matches_canvas_pixels() {
    let temp = TempDir::new("render", "ppm");
    let path = temp.join("roundtrip.ppm");
    let mut canvas = Canvas::new(4, 3);
    let colors = [
        0x0011_2233,
        0x0044_5566,
        0x0077_8899,
        0x00AA_BBCC,
        0x00DD_EEFF,
        0x0000_0001,
        0x00FE_DCBA,
        0x0012_3456,
        0x0065_4321,
        0x00AB_CDEF,
        0x0010_2030,
        0x0040_5060,
    ];
    for (index, color) in colors.iter().enumerate() {
        canvas.pixel((index % 4) as i32, (index / 4) as i32, *color);
    }
    write_ppm(&path, &canvas).expect("write ppm");
    let bytes = fs::read(&path).expect("read ppm");
    let (width, height, pixels) = parse_ppm(&bytes);
    assert_eq!((width, height), (4, 3));
    assert_eq!(pixels, canvas.pixels());
}

#[test]
fn zero_exit_deadline_writes_one_screenshot_and_quits() {
    let temp = TempDir::new("render", "shot");
    let path = temp.join("frame.ppm");
    let fixture = Arc::new(Fixture::new());
    let mut app = UiApp::new(
        Arc::clone(&fixture) as Arc<dyn MonitorSource>,
        UiOptions {
            screenshot: Some(path.clone()),
            exit_after: Some(Duration::ZERO),
            ..dark_options()
        },
    );
    let canvas = draw(&mut app, 900, 600);
    assert!(!app.wants_quit(), "screenshot is written after a frame");
    assert_eq!(app.screenshot_result(), None);
    app.after_draw(&canvas);
    assert!(app.wants_quit(), "zero deadline quits after one frame");
    assert_eq!(app.screenshot_result(), Some(Ok(())));
    let bytes = fs::read(&path).expect("screenshot exists");
    let (width, height, pixels) = parse_ppm(&bytes);
    assert_eq!((width, height), (900, 640));
    assert!(pixels.iter().any(|pixel| *pixel != pixels[0]));
    app.after_draw(&canvas);
    assert!(path.is_file());
    assert_eq!(
        app.screenshot_result(),
        Some(Ok(())),
        "one attempt is recorded and not repeated"
    );
}

#[test]
fn screenshot_refuses_to_overwrite_an_existing_file() {
    let temp = TempDir::new("render", "shot-existing");
    let path = temp.join("existing.ppm");
    let original = b"existing file must survive";
    fs::write(&path, original).expect("seed existing file");
    let fixture = Arc::new(Fixture::new());
    let mut app = UiApp::new(
        Arc::clone(&fixture) as Arc<dyn MonitorSource>,
        UiOptions {
            screenshot: Some(path.clone()),
            exit_after: Some(Duration::ZERO),
            ..dark_options()
        },
    );
    let canvas = draw(&mut app, 900, 600);
    app.after_draw(&canvas);
    assert!(app.wants_quit());
    let result = app.screenshot_result().expect("attempt recorded");
    let message = result.expect_err("existing path must fail");
    assert!(
        message.contains("already exists"),
        "clear error message: {message}"
    );
    assert_eq!(fs::read(&path).expect("read replay source"), original);
    app.after_draw(&canvas);
    assert_eq!(fs::read(&path).expect("read replay source"), original);
}

#[test]
fn screenshot_with_default_deadline_needs_the_deadline_to_elapse() {
    let temp = TempDir::new("render", "deadline");
    let path = temp.join("later.ppm");
    let mut app = UiApp::new(
        Arc::new(Fixture::new()) as Arc<dyn MonitorSource>,
        UiOptions {
            screenshot: Some(path.clone()),
            exit_after: Some(Duration::from_secs(60)),
            ..dark_options()
        },
    );
    let canvas = draw(&mut app, 1280, 820);
    app.after_draw(&canvas);
    assert!(!app.wants_quit());
    assert!(!path.exists());
    assert_eq!(app.screenshot_result(), None);
}

#[test]
#[ignore = "manual visual PPM dump; set MTRG_RENDER_DEMO"]
fn optional_demo_artifact_for_visual_inspection() {
    let Some(path) = std::env::var_os("MTRG_RENDER_DEMO") else {
        return;
    };
    let (_fixture, mut app) = make_app(mtrg::ui::ThemeChoice::Dark);
    let canvas = draw(&mut app, 1280, 820);
    write_ppm(Path::new(&path), &canvas).expect("write demo artifact");
}

#[test]
fn hover_crosshair_table_highlight_and_selection_render() {
    let (_fixture, mut app) = make_app(mtrg::ui::ThemeChoice::Dark);
    let mut canvas = draw(&mut app, 1280, 820);
    let guide = mtrg::ui::theme::blend(DARK.accent, DARK.background, 3);
    let guides_before = count_color(&canvas, guide);

    assert!(app.handle(UiEvent::MouseMove { x: 500, y: 300 }));
    app.draw(&mut canvas);
    assert!(
        count_color(&canvas, guide) > guides_before,
        "crosshair guides"
    );
    let cross_x = (0..canvas.width())
        .find(|&x| pixel_at(&canvas, x, 150) == guide)
        .expect("vertical crosshair guide");
    assert_eq!(
        pixel_at(&canvas, cross_x, 300),
        guide,
        "vertical and horizontal crosshair guides share one color"
    );
    assert_eq!(pixel_at(&canvas, 200, 300), guide, "horizontal guide");
    assert!(count_color(&canvas, DARK.panel_alt) > 0, "tooltip panel");

    // Hover the first table row, then select it.
    assert!(app.handle(UiEvent::MouseMove { x: 850, y: 150 }));
    app.draw(&mut canvas);
    assert!(count_color(&canvas, DARK.row_hover) > 0, "row hover");
    assert!(app.handle(UiEvent::MouseDown {
        x: 850,
        y: 150,
        button: MouseButton::Left,
    }));
    app.draw(&mut canvas);
    assert!(count_color(&canvas, DARK.row_selected) > 0, "selected row");
}

#[test]
#[ignore = "manual visual PPM dump; set MTRG_RENDER_VARIANTS"]
fn optional_render_variants_for_visual_inspection() {
    let Some(directory) = std::env::var_os("MTRG_RENDER_VARIANTS") else {
        return;
    };
    let directory = PathBuf::from(directory);
    fs::create_dir_all(&directory).expect("variant directory");

    let (_fixture, mut app) = make_app(mtrg::ui::ThemeChoice::Dark);
    let canvas = draw(&mut app, 900, 600);
    write_ppm(&directory.join("mtrg-ui-900.ppm"), &canvas).expect("900 frame");

    let (_fixture, mut app) = make_app(mtrg::ui::ThemeChoice::Dark);
    let _ = draw(&mut app, 1280, 820);
    app.handle(UiEvent::MouseMove { x: 500, y: 300 });
    let mut canvas = Canvas::new(1280, 820);
    app.draw(&mut canvas);
    write_ppm(&directory.join("mtrg-ui-hover.ppm"), &canvas).expect("hover frame");

    let (_fixture, mut app) = make_app(mtrg::ui::ThemeChoice::Dark);
    let mut canvas = draw(&mut app, 1280, 820);
    app.handle(UiEvent::Key { key: Key::F1 });
    app.draw(&mut canvas);
    write_ppm(&directory.join("mtrg-ui-help.ppm"), &canvas).expect("help frame");

    let (_fixture, mut app) = make_app(mtrg::ui::ThemeChoice::Light);
    let canvas = draw(&mut app, 1280, 820);
    write_ppm(&directory.join("mtrg-ui-light.ppm"), &canvas).expect("light frame");

    let fixture = Arc::new(Fixture::new());
    let mut app = UiApp::new(
        Arc::clone(&fixture) as Arc<dyn MonitorSource>,
        UiOptions {
            scale: 2,
            ..dark_options()
        },
    );
    let canvas = draw(&mut app, 1280, 820);
    write_ppm(&directory.join("mtrg-ui-scale2.ppm"), &canvas).expect("scale 2 frame");

    let fixture = Arc::new(Fixture::new());
    let mut app = UiApp::new(
        Arc::clone(&fixture) as Arc<dyn MonitorSource>,
        UiOptions {
            scale: 2,
            ..dark_options()
        },
    );
    // 900x600 at 2x is below the enforced minimum; the app grows it to the
    // documented 1280x900 (1280x820 of content plus the 80px tab strip).
    assert!(app.handle(UiEvent::Resize {
        width: 900,
        height: 600,
    }));
    let mut canvas = Canvas::new(1, 1);
    app.update();
    app.draw(&mut canvas);
    assert_eq!((canvas.width(), canvas.height()), (1280, 900));
    write_ppm(&directory.join("mtrg-ui-scale2-min.ppm"), &canvas).expect("scale 2 minimum frame");

    let (fixture, mut app) = make_app(mtrg::ui::ThemeChoice::Dark);
    edit_snapshot(&fixture, |snapshot| {
        snapshot.route_len = 0;
        snapshot.recent_loss_pct = 42.0;
    });
    let canvas = draw(&mut app, 1280, 820);
    write_ppm(&directory.join("mtrg-ui-no-target.ppm"), &canvas).expect("no-target frame");

    let (fixture, mut app) = make_app(mtrg::ui::ThemeChoice::Dark);
    edit_snapshot(&fixture, |snapshot| {
        snapshot.state = RunState::Resolving;
        snapshot.resolved = None;
        snapshot.ticks = 0;
        snapshot.active_hops = 0;
        snapshot.route_len = 0;
        snapshot.hops.clear();
        snapshot.route_events = Arc::from([]);
        snapshot.transport = "ICMP";
        snapshot.resolution_error = Some("temporary failure in name resolution".to_string());
    });
    let canvas = draw(&mut app, 900, 600);
    write_ppm(&directory.join("mtrg-ui-resolving-error.ppm"), &canvas)
        .expect("resolving error frame");

    let fixture = Arc::new(Fixture::new());
    edit_snapshot(&fixture, |snapshot| {
        snapshot.state = RunState::Stopped;
    });
    let mut app = UiApp::new(
        Arc::clone(&fixture) as Arc<dyn MonitorSource>,
        dark_options(),
    );
    let _ = draw(&mut app, 1280, 820);
    app.handle(UiEvent::Key {
        key: Key::Char('e'),
    });
    let mut canvas = Canvas::new(1280, 820);
    app.draw(&mut canvas);
    write_ppm(&directory.join("mtrg-ui-footer.ppm"), &canvas).expect("footer frame");
}

#[test]
fn empty_launcher_renders_and_starts_a_host_tab() {
    let (factory, created) = fixture_factory();
    let mut app = UiApp::empty(dark_options(), Some(factory));
    let canvas = draw(&mut app, 900, 600);
    assert!(
        count_color(&canvas, DARK.background) > 1000,
        "launcher has a background"
    );
    assert!(count_color(&canvas, DARK.text) > 20, "launcher has text");
    assert!(count_color(&canvas, DARK.panel) > 1000);
    assert_eq!(app.tab_count(), 0);

    type_text(&mut app, "launcher.example");
    assert!(app.handle(UiEvent::Key {
        key: Key::Backspace
    }));
    type_text(&mut app, "e");
    assert!(app.handle(UiEvent::Key { key: Key::Enter }));
    assert_eq!(app.tab_count(), 1);
    assert_eq!(app.target_name(), "launcher.example");
    let list = fixture_list(&created);
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].snapshot().target, "launcher.example");

    let canvas = draw(&mut app, 900, 600);
    assert!(count_color(&canvas, DARK.button_active) > 20, "active tab");
    assert!(
        count_color(&canvas, mtrg::ui::theme::blend(DARK.accent, DARK.grid, 4)) > 20,
        "tab accent outline"
    );
}

#[test]
fn factory_error_is_visible_in_the_footer() {
    let factory: HostFactory = Arc::new(|_host: &str| Err("monitor unavailable".to_string()));
    let mut app = UiApp::empty(dark_options(), Some(factory));
    let before = draw(&mut app, 1280, 820);
    let accent_before = count_color(&before, DARK.loss);
    type_text(&mut app, "fail.example");
    assert!(app.handle(UiEvent::Key { key: Key::Enter }));
    assert_eq!(app.tab_count(), 0);
    let after = draw(&mut app, 1280, 820);
    assert!(
        count_color(&after, DARK.loss) > accent_before,
        "factory failure is drawn as an error"
    );
}

#[test]
fn tabs_switch_close_and_keep_their_own_view() {
    let (factory, created) = fixture_factory();
    let mut app = UiApp::empty(dark_options(), Some(factory));
    let _ = draw(&mut app, 1280, 820);

    type_text(&mut app, "one.example");
    assert!(app.handle(UiEvent::Key { key: Key::Enter }));
    let _ = draw(&mut app, 1280, 820);
    assert!(app.handle(UiEvent::Wheel {
        x: 400,
        y: 300,
        delta: 1,
    }));
    let _ = draw(&mut app, 1280, 820);
    let list = fixture_list(&created);
    let first_range = list[0].last_range().expect("first view");
    let first_span = first_range.1 - first_range.0;
    assert!(first_span < SPAN_MS);

    // Focus the input by clicking it in the second bar, then add a second host.
    assert!(app.handle(UiEvent::MouseDown {
        x: 1150,
        y: 60,
        button: MouseButton::Left,
    }));
    type_text(&mut app, "two.example");
    assert!(app.handle(UiEvent::Key { key: Key::Enter }));
    assert_eq!(app.tab_count(), 2);
    let _ = draw(&mut app, 1280, 820);
    let list = fixture_list(&created);
    let second_range = list[1].last_range().expect("second view");
    assert_eq!(
        second_range.1 - second_range.0,
        300_000,
        "new tab starts at the default five-minute span"
    );

    // The first tab kept its zoom after switching away and back.
    assert!(app.handle(UiEvent::MouseDown {
        x: 50,
        y: 20,
        button: MouseButton::Left,
    }));
    assert_eq!(app.target_name(), "one.example");
    let _ = draw(&mut app, 1280, 820);
    let restored = list[0].last_range().expect("restored view");
    assert_eq!(restored.1 - restored.0, first_span);

    // Per-tab close controls return to the neighbour, then to the launcher.
    assert!(app.handle(UiEvent::MouseDown {
        x: 197,
        y: 20,
        button: MouseButton::Left,
    }));
    assert_eq!(app.tab_count(), 1);
    assert_eq!(app.target_name(), "two.example");
    assert!(app.handle(UiEvent::MouseDown {
        x: 197,
        y: 20,
        button: MouseButton::Left,
    }));
    assert_eq!(app.tab_count(), 0);
    assert_eq!(app.target_name(), "");
    let canvas = draw(&mut app, 900, 600);
    assert!(
        count_color(&canvas, DARK.text) > 20,
        "back to launcher prompt"
    );
}

#[test]
fn dragging_a_tab_right_reorders_the_strip_and_keeps_it_active() {
    let mut sources: Vec<Arc<dyn MonitorSource>> = Vec::new();
    for target in ["one.example", "two.example", "three.example"] {
        let fixture = Arc::new(Fixture::new());
        edit_snapshot(&fixture, |snapshot| {
            snapshot.target = target.to_string();
        });
        sources.push(Arc::clone(&fixture) as Arc<dyn MonitorSource>);
    }
    let mut app = UiApp::with_sources(sources, dark_options(), None);
    let _ = draw(&mut app, 1280, 820);
    assert_eq!(app.target_name(), "one.example");

    // Press the first tab, drag past every later tab's midpoint, then release.
    assert!(app.handle(UiEvent::MouseDown {
        x: 50,
        y: 20,
        button: MouseButton::Left,
    }));
    assert!(app.handle(UiEvent::MouseMove { x: 800, y: 20 }));
    assert_eq!(
        app.target_name(),
        "one.example",
        "the dragged tab stays active"
    );
    let canvas = draw(&mut app, 1280, 820);
    assert!(
        count_color(&canvas, DARK.button_active) > 20,
        "the dragged tab still paints as active"
    );
    assert!(app.handle(UiEvent::MouseUp {
        x: 800,
        y: 20,
        button: MouseButton::Left,
    }));

    // The first slot now holds the host that used to be second.
    assert!(app.handle(UiEvent::MouseDown {
        x: 50,
        y: 20,
        button: MouseButton::Left,
    }));
    assert_eq!(app.target_name(), "two.example");
    assert!(app.handle(UiEvent::MouseUp {
        x: 50,
        y: 20,
        button: MouseButton::Left,
    }));
}

#[test]
fn stop_all_reaches_every_tab_source() {
    let (factory, created) = fixture_factory();
    let mut app = UiApp::empty(dark_options(), Some(factory));
    type_text(&mut app, "one.example");
    assert!(app.handle(UiEvent::Key { key: Key::Enter }));
    assert!(app.handle(UiEvent::MouseDown {
        x: 1150,
        y: 60,
        button: MouseButton::Left,
    }));
    type_text(&mut app, "two.example");
    assert!(app.handle(UiEvent::Key { key: Key::Enter }));
    let list = fixture_list(&created);
    assert_eq!(list.len(), 2);
    app.stop_all();
    for fixture in list.iter() {
        assert_eq!(
            fixture.snapshot().state,
            RunState::Stopped,
            "every tab's monitor is stopped"
        );
    }
}

#[test]
fn input_is_disabled_without_a_factory() {
    let mut app = UiApp::empty(dark_options(), None);
    assert!(!app.handle(UiEvent::Key {
        key: Key::Char('x')
    }));
    assert_eq!(app.tab_count(), 0);
    let canvas = draw(&mut app, 1280, 820);
    assert!(
        count_color(&canvas, DARK.background) > 1000,
        "disabled launcher still renders"
    );
}

fn fixture_factory() -> (HostFactory, Arc<Mutex<Vec<Arc<Fixture>>>>) {
    let created: Arc<Mutex<Vec<Arc<Fixture>>>> = Arc::new(Mutex::new(Vec::new()));
    let list = Arc::clone(&created);
    let factory: HostFactory = Arc::new(move |host: &str| {
        let fixture = Arc::new(Fixture::new());
        edit_snapshot(&fixture, |snapshot| {
            snapshot.target = host.to_string();
        });
        list.lock()
            .expect("factory list lock")
            .push(Arc::clone(&fixture));
        Ok(Arc::clone(&fixture) as Arc<dyn MonitorSource>)
    });
    (factory, created)
}

fn fixture_list(created: &Arc<Mutex<Vec<Arc<Fixture>>>>) -> Vec<Arc<Fixture>> {
    created.lock().expect("factory list lock").clone()
}

fn type_text(app: &mut UiApp, text: &str) {
    for character in text.chars() {
        assert!(app.handle(UiEvent::Key {
            key: Key::Char(character)
        }));
    }
}

#[test]
fn scale_two_renders_and_controls_are_hittable() {
    let fixture = Arc::new(Fixture::new());
    let mut app = UiApp::new(
        Arc::clone(&fixture) as Arc<dyn MonitorSource>,
        UiOptions {
            scale: 2,
            ..dark_options()
        },
    );
    let mut canvas = draw(&mut app, 1280, 820);
    assert!(distinct_colors(&canvas) > 20);
    assert!(count_color(&canvas, DARK.panel) > 1000);
    assert!(count_color(&canvas, DARK.loss) > 5);
    assert_eq!(app.scale(), 2);

    // Button rectangles exist before the first draw and use doubled metrics.
    assert!(app.handle(UiEvent::MouseDown {
        x: 30,
        y: 140,
        button: MouseButton::Left,
    }));
    assert!(fixture.paused());
    assert!(app.update());
    app.draw(&mut canvas);
    assert!(!app.wants_quit());
}

#[test]
fn ordinary_frame_never_quits_after_drawing() {
    let (_fixture, mut app) = make_app(mtrg::ui::ThemeChoice::Dark);
    let canvas = draw(&mut app, 1280, 820);
    app.after_draw(&canvas);
    assert!(!app.wants_quit());
    app.update();
    app.after_draw(&canvas);
    assert!(!app.wants_quit());
}

#[test]
fn resolving_state_renders_without_data() {
    let fixture = Arc::new(Fixture::new());
    {
        let mut guard = fixture.state.lock().expect("fixture state lock");
        guard.snapshot.state = RunState::Resolving;
        guard.snapshot.ticks = 0;
        guard.snapshot.hops.clear();
        guard.snapshot.resolved = None;
        guard.snapshot.route_events = Arc::from([]);
        guard.snapshot.recent_loss_pct = 0.0;
    }
    fixture.bump();
    let mut app = UiApp::new(
        Arc::clone(&fixture) as Arc<dyn MonitorSource>,
        dark_options(),
    );
    let canvas = draw(&mut app, 900, 600);
    assert!(distinct_colors(&canvas) > 5);
    assert!(count_color(&canvas, DARK.background) > 1000);
    assert!(count_color(&canvas, DARK.muted) > 20);
}

#[test]
#[ignore = "release-only frame-time measurement"]
fn perf_frame_p95_release() {
    if cfg!(debug_assertions) {
        eprintln!("perf_frame_p95_release: skipped in debug (use --release)");
        return;
    }
    for (label, theme) in [
        ("dark", mtrg::ui::ThemeChoice::Dark),
        ("light", mtrg::ui::ThemeChoice::Light),
    ] {
        let (fixture, mut app) = make_app(theme);
        let mut canvas = Canvas::new(1, 1);
        app.handle(UiEvent::Resize {
            width: 1280,
            height: 820,
        });
        app.update();
        app.draw(&mut canvas);
        let mut samples = Vec::with_capacity(120);
        for _ in 0..120 {
            fixture.bump();
            app.update();
            let start = std::time::Instant::now();
            app.draw(&mut canvas);
            samples.push(start.elapsed());
        }
        samples.sort_unstable();
        let p50 = samples[samples.len() / 2];
        let p95 = samples[samples.len() * 95 / 100];
        let max = samples[samples.len() - 1];
        eprintln!(
            "render {label} 1280x820, 12 hops, forced view refresh: p50={p50:?} p95={p95:?} max={max:?}"
        );
        assert!(
            p95 < Duration::from_millis(8),
            "P-4 budget ({label}): {p95:?}"
        );
    }
}

#[test]
#[ignore = "release-only frame-time measurement"]
fn perf_frame_wide_hop_counts_release() {
    if cfg!(debug_assertions) {
        eprintln!("perf_frame_wide_hop_counts_release: skipped in debug (use --release)");
        return;
    }
    for lanes in [30_usize, 64] {
        let fixture = Arc::new(Fixture::new());
        edit_snapshot(&fixture, |snapshot| {
            snapshot.hops.clear();
            for ttl in 1..=lanes {
                let ip = format!("198.51.100.{}", (ttl % 250).max(1));
                snapshot.hops.push(hop(
                    ttl as u8,
                    Some(&ip),
                    Some("hop.example"),
                    600,
                    595,
                    Some((ttl as u16) * 2),
                    0,
                ));
            }
            snapshot.active_hops = lanes as u8;
            snapshot.route_len = lanes as u8;
            snapshot.max_hops = lanes as u8;
        });
        let mut app = UiApp::new(
            Arc::clone(&fixture) as Arc<dyn MonitorSource>,
            UiOptions {
                theme: mtrg::ui::ThemeChoice::Dark,
                selected_hops: vec![SavedSelection::Cleared],
                ..dark_options()
            },
        );
        let mut canvas = Canvas::new(1, 1);
        app.handle(UiEvent::Resize {
            width: 1280,
            height: 820,
        });
        app.update();
        app.draw(&mut canvas);
        let mut samples = Vec::with_capacity(60);
        for _ in 0..60 {
            fixture.bump();
            app.update();
            let start = std::time::Instant::now();
            app.draw(&mut canvas);
            samples.push(start.elapsed());
        }
        samples.sort_unstable();
        let p50 = samples[samples.len() / 2];
        let p95 = samples[samples.len() * 95 / 100];
        eprintln!("render {lanes} active all-hops lanes 1280x820: p50={p50:?} p95={p95:?}");
        assert!(
            p95 < Duration::from_millis(8),
            "P-4 budget ({lanes} lanes): {p95:?}"
        );
    }
}

#[test]
fn ipv6_hops_and_focus_badge_render_cleanly() {
    let fixture = Arc::new(Fixture::new());
    edit_snapshot(&fixture, |snapshot| {
        snapshot.target = "2001:4860:4860::8888".to_string();
        snapshot.resolved = Some(addr("2001:4860:4860::8888"));
        snapshot.hops = vec![
            hop(
                1,
                Some("fe80::1"),
                Some("gw.ipv6.lan"),
                100,
                100,
                Some(1),
                0,
            ),
            hop(
                2,
                Some("2001:4860:4860::8888"),
                Some("dns.google"),
                100,
                99,
                Some(12),
                0,
            ),
        ];
        snapshot.active_hops = 2;
        snapshot.route_len = 2;
        snapshot.route_events = Arc::from([]);
    });
    let mut app = UiApp::new(
        Arc::clone(&fixture) as Arc<dyn MonitorSource>,
        dark_options(),
    );
    let base = draw(&mut app, 1280, 820);
    assert!(count_color(&base, DARK.text) > 100);
    assert!(count_color(&base, DARK.target) > 10);

    // Brush a zoom range so the FOCUS badge and stacked zoomed graph render over IPv6 hops.
    assert!(app.handle(UiEvent::MouseDown {
        x: 140,
        y: 200,
        button: MouseButton::Left,
    }));
    assert!(app.handle(UiEvent::MouseMove { x: 340, y: 200 }));
    assert!(app.handle(UiEvent::MouseUp {
        x: 340,
        y: 200,
        button: MouseButton::Left,
    }));
    let focused = draw(&mut app, 1280, 820);
    assert_ne!(base.pixels(), focused.pixels(), "focus panel must paint");
    assert!(count_color(&focused, DARK.accent) > count_color(&base, DARK.accent));
}

#[test]
fn extreme_numbers_and_nan_do_not_panic() {
    let fixture = Arc::new(Fixture::new());
    {
        let mut guard = fixture.state.lock().expect("fixture state lock");
        let mut snapshot = fixture_snapshot();
        snapshot.recent_loss_pct = f32::NAN;
        snapshot.ticks = u64::MAX;
        if let Some(hop) = snapshot.hops.first_mut() {
            hop.sent = u64::MAX;
            hop.recv = u64::MAX;
            hop.loss_pct = f32::NAN;
            hop.avg_ms = Some(f32::INFINITY);
            hop.stddev_ms = Some(f32::NAN);
            hop.jitter_ms = Some(f32::NEG_INFINITY);
            hop.route_changes = u32::MAX;
            hop.last_ms = Some(f32::from(u16::MAX - 1) / 10.0);
        }
        guard.snapshot = snapshot;
    }
    fixture.bump();
    let mut app = UiApp::new(
        Arc::clone(&fixture) as Arc<dyn MonitorSource>,
        dark_options(),
    );
    let canvas = draw(&mut app, 1280, 820);
    assert!(distinct_colors(&canvas) > 5);
    app.handle(UiEvent::MouseMove { x: 500, y: 300 });
    app.draw(&mut canvas.clone());
    assert!(!app.wants_quit());
}
