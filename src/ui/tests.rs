use super::*;
use crate::model::{RunState, Snapshot, ViewData};
use crate::state::{self, SavedTab};
use crate::ui::canvas::{Canvas, MAX_DIMENSION, MAX_PIXELS, Rect};
use crate::ui::header::{CONTROL_COUNT, Control, StatusKind};
use crate::ui::tab_state::{
    ViewCache, ViewKey, clamp_end, clamp_zoom_to_view, column_aligned_span, snapped_view_end_bounds,
};

#[test]
fn long_views_snap_to_pixel_columns_and_short_views_stay_exact() {
    let low = 1_000_000;
    let high = low + 604_800_000;
    let width = 1600;
    let span = 604_800_000_u64;
    let column = span / u64::from(width);
    assert!(column > 300_000);
    // A short view is never quantized, so live-follow stays exact.
    assert_eq!(
        snapped_view_end_bounds(low, high, high - 1, 300_000, width),
        high - 1
    );
    // A week view advances in whole columns and never leaves the session.
    let snapped = snapped_view_end_bounds(low, high, high - 1, span, width);
    assert_eq!(snapped % column, low % column);
    assert!(snapped < high);
    assert!(snapped >= low);
    assert_eq!(snapped_view_end_bounds(low, high, high, span, width), high);
    assert_eq!(snapped_view_end_bounds(low, high, low, span, width), low);
}

#[test]
fn historical_pan_spans_are_whole_output_columns() {
    // 5-minute preset in the reference split (data width 594).
    let span = 300_000_u64;
    let width = 594_u32;
    let aligned = column_aligned_span(span, width);
    assert_eq!(aligned % u64::from(width), 0);
    assert!(aligned.abs_diff(span) <= u64::from(width) / 2 + 1);
    assert_eq!(aligned / u64::from(width), 505);
    // A seven-day span already divides exactly.
    assert_eq!(column_aligned_span(604_800_000, 1600), 604_800_000);
    // Short zoom windows keep their exact duration.
    assert_eq!(column_aligned_span(30_000, 594), 30_000);
    assert_eq!(column_aligned_span(1_000, 0), 1_000);
}

#[test]
fn reference_layout_has_documented_metrics() {
    let layout = Layout::compute(1280, 820, 1, Metrics::for_scale(1), 0.5, 0.5);
    assert_eq!((layout.width, layout.height), (1280, 820));
    assert_eq!(layout.tab_bar.height, 40);
    assert_eq!(layout.header.y, 40);
    assert_eq!(layout.header.height, 40);
    assert_eq!(layout.body.y, 80);
    assert_eq!(layout.body.height, 740);
    assert_eq!(layout.body.bottom(), 820);
    assert_eq!(layout.graph.x, 0);
    assert_eq!(layout.graph.width, 640);
    assert_eq!(layout.stats.x, 640);
    assert_eq!(layout.stats.width, 640);
    assert_eq!(layout.stats.x, 640);
    assert_eq!(layout.stats.y, 80);
    assert_eq!(layout.stats.height, 370);
    assert_eq!(layout.zoom_graph.x, 640);
    assert_eq!(layout.zoom_graph.y, 450);
    assert_eq!(layout.zoom_graph.height, 370);
    assert_eq!(layout.axis.height, 24);
    assert_eq!(layout.axis.y, 796);
    assert_eq!(layout.plot.x, 0);
    assert_eq!(layout.plot.y, 80);
    assert_eq!(layout.data.x, 46);
    assert_eq!(layout.data.width, 594);
    assert_eq!(layout.buttons.iter().flatten().count(), CONTROL_COUNT);
}

#[test]
fn minimum_layout_and_scale_two_remain_usable() {
    let small = Layout::compute(900, 600, 1, Metrics::for_scale(1), 0.5, 0.5);
    assert_eq!(small.tab_bar.height, 40);
    assert_eq!(small.header.y, 40);
    assert_eq!(small.header.height, 40);
    assert_eq!(small.graph.width, 450);
    assert_eq!(small.stats.x, 0);
    assert_eq!(small.stats.width, 900);
    assert_eq!(small.zoom_graph.width, 450);
    assert_eq!(small.buttons.iter().flatten().count(), CONTROL_COUNT);
    assert!(small.graph.y >= small.stats.bottom());
    assert!(small.zoom_graph.y >= small.stats.bottom());
    assert_eq!(small.graph.bottom(), 600);

    let scaled = Layout::compute(1280, 900, 2, Metrics::for_scale(2), 0.5, 0.5);
    assert_eq!(scaled.tab_bar.height, 80);
    assert!(scaled.header.height >= 80);
    assert!(scaled.buttons.iter().flatten().count() == CONTROL_COUNT);
    assert_eq!(scaled.stats.x, 0);
    assert_eq!(scaled.stats.width, 1280);
    assert_eq!(scaled.graph.width, 640);
    assert_eq!(scaled.zoom_graph.width, 640);
    assert!(scaled.graph.y >= scaled.stats.bottom());
    assert!(scaled.zoom_graph.y >= scaled.stats.bottom());
    assert!(scaled.graph.height >= 300);
    assert!(scaled.stats.height >= 180);

    let tiny = Layout::compute(900, 600, 2, Metrics::for_scale(2), 0.5, 0.5);
    assert!(tiny.zoom_graph.y >= tiny.stats.bottom());
    assert_eq!(tiny.zoom_graph.bottom(), 600);
}

#[test]
fn button_hit_rects_exist_before_the_first_draw() {
    let layout = Layout::compute(1280, 820, 1, Metrics::for_scale(1), 0.5, 0.5);
    assert_eq!(layout.hit_button(10, 56), Some(Control::Pause));
    let help = layout
        .buttons
        .iter()
        .flatten()
        .find(|button| button.control == Control::Help)
        .expect("help button");
    let center_x = help.rect.x + help.rect.width / 2;
    let center_y = help.rect.y + help.rect.height / 2;
    assert_eq!(layout.hit_button(center_x, center_y), Some(Control::Help));
    assert_eq!(layout.hit_button(1279, 819), None);
}

#[test]
fn resize_clamps_huge_and_zero_sizes() {
    assert_eq!(clamp_size(0, 0), (1, 1));
    assert_eq!(clamp_size(u32::MAX, u32::MAX), (MAX_DIMENSION, 2048));
    let (width, height) = clamp_size(1000, 100_000);
    assert_eq!(width, 1000);
    assert!(height <= (MAX_PIXELS / 1000) as u32);
}

#[test]
fn view_end_is_clamped_to_the_session() {
    let mut snapshot = Snapshot::empty();
    snapshot.started_unix_ms = 1_000;
    snapshot.now_unix_ms = 5_000;
    assert_eq!(clamp_end(&snapshot, 0), 1_000);
    assert_eq!(clamp_end(&snapshot, 3_000), 3_000);
    assert_eq!(clamp_end(&snapshot, 99_000), 5_000);
    snapshot.now_unix_ms = 0;
    assert_eq!(clamp_end(&snapshot, 4_000), 1_000);
}

#[test]
fn presets_round_trip_and_scale() {
    for preset in [
        SpanPreset::Minute1,
        SpanPreset::Minute5,
        SpanPreset::Hour1,
        SpanPreset::Hour6,
        SpanPreset::Hour24,
        SpanPreset::Day7,
    ] {
        assert_eq!(SpanPreset::from_span(preset.span_ms()), Some(preset));
    }
    assert_eq!(SpanPreset::Minute1.span_ms(), 60_000);
    assert_eq!(SpanPreset::Minute5.span_ms(), 300_000);
    assert_eq!(SpanPreset::Hour24.span_ms(), 86_400_000);
    assert_eq!(SpanPreset::Day7.span_ms(), 604_800_000);
    assert_eq!(MAX_SPAN_MS, SpanPreset::Day7.span_ms());
    assert!(MAX_SPAN_MS > SpanPreset::Hour24.span_ms());
    assert_eq!(SpanPreset::from_span(1234), None);
}

#[test]
fn seven_day_preset_sets_the_maximum_span() {
    let mut app = app_with_target("example.com");
    assert!(app.activate(Control::Span7d));
    assert_eq!(app.tabs[0].view_span_ms, MAX_SPAN_MS);
    assert_eq!(app.tabs[0].selected_preset, Some(SpanPreset::Day7));
}

#[test]
fn minimum_window_size_is_scale_aware_and_clamps_resizes() {
    let mut app = app_with_target("example.com");
    assert_eq!(app.minimum_window_size(), (900, 640));
    assert_eq!(app.scale(), 1);
    let mut canvas = Canvas::new(1, 1);
    assert!(app.handle(UiEvent::Resize {
        width: 320,
        height: 200,
    }));
    app.update();
    app.draw(&mut canvas);
    assert_eq!((canvas.width(), canvas.height()), (900, 640));

    let fixture = Arc::new(StaticSource {
        snapshot: Snapshot::empty(),
    });
    let mut app = UiApp::new(
        fixture,
        UiOptions {
            scale: 2,
            ..UiOptions::default()
        },
    );
    assert_eq!(app.minimum_window_size(), (1280, 900));
    let mut canvas = Canvas::new(1, 1);
    assert!(app.handle(UiEvent::Resize {
        width: 900,
        height: 600,
    }));
    app.update();
    app.draw(&mut canvas);
    assert_eq!((canvas.width(), canvas.height()), (1280, 900));
}

#[test]
fn footer_is_removed_and_reclaimed_by_body() {
    for scale in [1, 2] {
        let layout = Layout::compute(1280, 820, scale, Metrics::for_scale(scale), 0.5, 0.5);
        assert_eq!(layout.body.bottom(), 820);
    }
}

struct StaticSource {
    snapshot: Snapshot,
}

impl MonitorSource for StaticSource {
    fn snapshot(&self) -> Snapshot {
        self.snapshot.clone()
    }

    fn view(&self, t0_ms: u64, t1_ms: u64, width: u32) -> ViewData {
        ViewData::empty(t0_ms, t1_ms, width)
    }

    fn generation(&self) -> u64 {
        0
    }

    fn set_paused(&self, _paused: bool) {}

    fn set_interval(&self, _interval_ms: u64) -> Result<(), String> {
        Ok(())
    }

    fn stop(&self) {}
}

/// Mutable source used by the frozen-view and refresh-parity tests.
struct MutableViewSource {
    snapshot: std::sync::Mutex<Snapshot>,
    generation: std::sync::atomic::AtomicU64,
    views: std::sync::atomic::AtomicU64,
}

impl MutableViewSource {
    fn new(snapshot: Snapshot) -> Self {
        Self {
            snapshot: std::sync::Mutex::new(snapshot),
            generation: std::sync::atomic::AtomicU64::new(0),
            views: std::sync::atomic::AtomicU64::new(0),
        }
    }

    fn set_snapshot(&self, snapshot: Snapshot) {
        *crate::util::lock_recover(&self.snapshot) = snapshot;
        self.generation
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }

    fn set_now(&self, now_unix_ms: u64) {
        crate::util::lock_recover(&self.snapshot).now_unix_ms = now_unix_ms;
        self.generation
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }

    fn view_calls(&self) -> u64 {
        self.views.load(std::sync::atomic::Ordering::Relaxed)
    }
}

impl MonitorSource for MutableViewSource {
    fn snapshot(&self) -> Snapshot {
        crate::util::lock_recover(&self.snapshot).clone()
    }

    fn view(&self, t0_ms: u64, t1_ms: u64, width: u32) -> ViewData {
        self.views
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        ViewData::empty(t0_ms, t1_ms, width)
    }

    fn generation(&self) -> u64 {
        self.generation.load(std::sync::atomic::Ordering::Relaxed)
    }

    fn set_paused(&self, _paused: bool) {}

    fn set_interval(&self, _interval_ms: u64) -> Result<(), String> {
        Ok(())
    }

    fn stop(&self) {}
}

fn app_with_target(target: &str) -> UiApp {
    let mut snapshot = Snapshot::empty();
    snapshot.target = target.to_string();
    UiApp::new(Arc::new(StaticSource { snapshot }), UiOptions::default())
}

fn state_test_path(label: &str) -> PathBuf {
    let directory =
        std::env::temp_dir().join(format!("mtrg-ui-state-{label}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&directory);
    std::fs::create_dir_all(&directory).expect("create state test directory");
    directory.join(crate::state::FILE_NAME)
}

fn source(target: &str) -> Arc<dyn MonitorSource> {
    let mut snapshot = Snapshot::empty();
    snapshot.target = target.to_string();
    Arc::new(StaticSource { snapshot })
}

fn snapshot_with_hops(count: usize) -> Snapshot {
    let mut snapshot = Snapshot::empty();
    snapshot.target = "example.com".to_string();
    snapshot.state = RunState::Live;
    snapshot.started_unix_ms = 1_000;
    snapshot.now_unix_ms = 10_000;
    snapshot.route_len = count as u8;
    for ttl in 1..=count {
        let mut hop = crate::model::HopSnapshot::empty(ttl as u8);
        hop.addr = Some(std::net::IpAddr::V4(std::net::Ipv4Addr::new(
            192, 0, 2, ttl as u8,
        )));
        snapshot.hops.push(hop);
    }
    snapshot
}

#[test]
fn startup_restores_saved_settings_and_tabs() {
    let app = UiApp::with_sources(
        vec![source("one.example"), source("192.0.2.1")],
        UiOptions {
            theme: ThemeChoice::default().toggled(),
            lang: Lang::PtBr,
            font_px: Some(18),
            zoom_pct: Some(125),
            split_x_ratio: Some(0.30),
            split_y_ratio: Some(0.70),
            mtr_only: true,
            timeframe_ms: Some(SpanPreset::Hour1.span_ms()),
            window_width: Some(1100),
            window_height: Some(700),
            active_tab: 1,
            ..UiOptions::default()
        },
        None,
    );
    assert_eq!(app.tab_count(), 2);
    assert_eq!(app.active, Some(1));
    assert_eq!(app.target_name(), "192.0.2.1");
    assert_eq!(app.theme, ThemeChoice::default().toggled());
    assert_eq!(app.language(), Lang::PtBr);
    assert_eq!(app.font_px, 18);
    assert_eq!(app.zoom_pct, 125);
    assert!((app.split_x_ratio - 0.30).abs() < 1e-6);
    assert!((app.split_y_ratio - 0.70).abs() < 1e-6);
    assert!(app.layout.mtr_only);
    assert!(app.layout.mtr_only);
    assert_eq!(app.default_span_ms, SpanPreset::Hour1.span_ms());
    assert_eq!(app.window_size(), (1100, 700));
    for tab in &app.tabs {
        assert_eq!(tab.view_span_ms, SpanPreset::Hour1.span_ms());
        assert_eq!(tab.selected_preset, Some(SpanPreset::Hour1));
    }
}

#[test]
fn restored_hop_selection_clamps_to_the_current_route() {
    let app = UiApp::with_sources(
        vec![Arc::new(StaticSource {
            snapshot: snapshot_with_hops(3),
        })],
        UiOptions {
            selected_hops: vec![SavedSelection::Hop(7)],
            ..UiOptions::default()
        },
        None,
    );
    assert_eq!(app.tabs[0].selected_hop, Some(2));
    assert_eq!(app.tabs[0].selected_row, Some(2));
    assert!(!app.tabs[0].auto_select_last);
    assert_eq!(app.tabs[0].pending_selection, None);
}

#[test]
fn restored_cleared_selection_keeps_the_multi_hop_view() {
    let mut app = UiApp::with_sources(
        vec![Arc::new(StaticSource {
            snapshot: snapshot_with_hops(3),
        })],
        UiOptions {
            selected_hops: vec![SavedSelection::Cleared],
            ..UiOptions::default()
        },
        None,
    );
    assert_eq!(app.tabs[0].selected_hop, None);
    assert_eq!(app.tabs[0].selected_row, None);
    assert!(!app.tabs[0].auto_select_last);
    // Later refreshes must not auto-select the target hop again.
    app.update();
    assert_eq!(app.tabs[0].selected_hop, None);
}

#[test]
fn restored_hop_selection_waits_for_a_deferred_route() {
    let source = Arc::new(MutableViewSource::new(Snapshot::empty()));
    let monitor: Arc<dyn MonitorSource> = Arc::clone(&source) as Arc<dyn MonitorSource>;
    let mut app = UiApp::with_sources(
        vec![monitor],
        UiOptions {
            selected_hops: vec![SavedSelection::Hop(2)],
            ..UiOptions::default()
        },
        None,
    );
    // The deferred source has no rows yet; the selection stays pending.
    assert_eq!(app.tabs[0].selected_hop, None);
    assert_eq!(app.tabs[0].pending_selection, Some(SavedSelection::Hop(2)));

    source.set_snapshot(snapshot_with_hops(4));
    assert!(app.update());
    assert_eq!(app.tabs[0].selected_hop, Some(2));
    assert_eq!(app.tabs[0].pending_selection, None);
    assert!(!app.tabs[0].auto_select_last);
}

#[test]
fn hop_selection_changes_are_persisted_after_clicks_and_arrows() {
    let path = state_test_path("selection");
    let mut app = UiApp::new(
        Arc::new(StaticSource {
            snapshot: snapshot_with_hops(4),
        }),
        UiOptions {
            state_path: Some(path.clone()),
            ..UiOptions::default()
        },
    );
    app.handle(UiEvent::Resize {
        width: 1280,
        height: 820,
    });
    let mut canvas = Canvas::new(1280, 820);
    app.draw(&mut canvas);

    // An untouched selection keeps the compatibility default.
    assert!(app.save_state());
    let saved = state::load(&path).expect("state file written");
    assert_eq!(saved.tabs[0].selection, SavedSelection::Unspecified);

    // Click the numeric side of the second table row to focus hop 1
    // (clicking directly on the IP text copies it instead of toggling focus).
    let x = app.layout.stats.right() - 40;
    let y = app.layout.stats.y
        + app.layout.metrics.table_header_h
        + table::data_row_height(&app.layout)
        + 4;
    assert!(app.handle(UiEvent::MouseDown {
        x,
        y,
        button: MouseButton::Left,
    }));
    let _ = app.handle(UiEvent::MouseUp {
        x,
        y,
        button: MouseButton::Left,
    });
    assert_eq!(app.tabs[0].selected_hop, Some(1));
    assert!(app.save_state());
    let saved = state::load(&path).expect("state file written");
    assert_eq!(saved.tabs[0].selection, SavedSelection::Hop(1));

    // Arrow-down focuses hop 2 and is persisted too.
    assert!(app.handle(UiEvent::Key { key: Key::Down }));
    assert_eq!(app.tabs[0].selected_hop, Some(2));
    assert!(app.save_state());
    let saved = state::load(&path).expect("state file written");
    assert_eq!(saved.tabs[0].selection, SavedSelection::Hop(2));

    // Clicking the focused row again clears the selection explicitly.
    assert!(app.handle(UiEvent::MouseDown {
        x: app.layout.stats.right() - 40,
        y: app.layout.stats.y
            + app.layout.metrics.table_header_h
            + 2 * table::data_row_height(&app.layout)
            + 4,
        button: MouseButton::Left,
    }));
    assert_eq!(app.tabs[0].selected_hop, None);
    assert!(app.save_state());
    let saved = state::load(&path).expect("state file written");
    assert_eq!(saved.tabs[0].selection, SavedSelection::Cleared);

    app.stop_all();
    let _ = std::fs::remove_dir_all(path.parent().expect("state parent"));
}

#[test]
fn interval_changes_are_persisted_independently_per_tab() {
    let path = state_test_path("interval");
    let mut first = snapshot_with_hops(3);
    first.interval_ms = 1_000;
    let mut second = snapshot_with_hops(3);
    second.target = "second.example".to_string();
    second.interval_ms = 5_000;
    let mut app = UiApp::with_sources(
        vec![
            Arc::new(StaticSource { snapshot: first }),
            Arc::new(StaticSource { snapshot: second }),
        ],
        UiOptions {
            active_tab: 0,
            state_path: Some(path.clone()),
            ..UiOptions::default()
        },
        None,
    );

    // The active tab steps from 1 s to 2 s; the other tab keeps 5 s.
    assert!(app.step_interval(1));
    assert_eq!(app.tabs[0].interval_request, Some(2_000));
    assert!(app.save_state());
    let saved = state::load(&path).expect("state file written");
    assert_eq!(saved.tabs[0].interval_ms, Some(2_000));
    assert_eq!(saved.tabs[1].interval_ms, Some(5_000));

    // Stepping the second tab changes only its saved interval.
    app.active = Some(1);
    assert!(app.step_interval(-1));
    assert_eq!(app.tabs[1].interval_request, Some(2_500));
    assert!(app.save_state());
    let saved = state::load(&path).expect("state file written");
    assert_eq!(saved.tabs[0].interval_ms, Some(2_000));
    assert_eq!(saved.tabs[1].interval_ms, Some(2_500));

    app.stop_all();
    let _ = std::fs::remove_dir_all(path.parent().expect("state parent"));
}

#[test]
fn shutdown_writes_settings_and_hosts_but_no_monitoring_data() {
    let path = state_test_path("write");
    let mut snapshot = Snapshot::empty();
    snapshot.target = "example.com".to_string();
    snapshot.ticks = 99;
    snapshot.recent_loss_pct = 12.5;
    let mut app = UiApp::new(
        Arc::new(StaticSource { snapshot }),
        UiOptions {
            theme: ThemeChoice::default().toggled(),
            lang: Lang::PtBr,
            font_px: Some(16),
            zoom_pct: Some(125),
            split_x_ratio: Some(0.40),
            split_y_ratio: Some(0.60),
            mtr_only: true,
            timeframe_ms: Some(SpanPreset::Hour6.span_ms()),
            state_path: Some(path.clone()),
            ..UiOptions::default()
        },
    );
    assert!(app.handle(UiEvent::Resize {
        width: 1150,
        height: 700,
    }));
    app.stop_all();

    let saved = state::load(&path).expect("state file was written");
    assert_eq!(saved.theme, ThemeChoice::default().toggled());
    assert_eq!(saved.lang, Lang::PtBr);
    assert_eq!(saved.font_px, 16);
    assert_eq!(saved.zoom_pct, 125);
    assert!(saved.mtr_only);
    assert_eq!(saved.timeframe_ms, SpanPreset::Hour6.span_ms());
    assert_eq!((saved.window_width, saved.window_height), (1150, 700));
    assert_eq!(
        saved.tabs,
        vec![SavedTab {
            target: "example.com".to_string(),
            selection: SavedSelection::Unspecified,
            interval_ms: Some(crate::config::DEFAULT_INTERVAL_MS),
            mtr_only: Some(true),
            packet_size: Some(crate::config::DEFAULT_PACKET_SIZE),
            dscp: Some(crate::config::DEFAULT_DSCP),
        }]
    );
    assert_eq!(saved.active_tab, 0);

    let text = std::fs::read_to_string(&path).expect("read state file");
    for forbidden in ["rtt", "loss", "tick", "route", "sent", "recv"] {
        assert!(
            !text.contains(forbidden),
            "state file must not contain monitored data key {forbidden:?}:\n{text}"
        );
    }
    let _ = std::fs::remove_dir_all(path.parent().expect("state parent"));
}

#[test]
fn target_name_is_sanitized_bounded_and_empty_for_the_launcher() {
    assert_eq!(app_with_target("").target_name(), "");
    assert_eq!(app_with_target(" \t\r\n").target_name(), "");
    assert_eq!(app_with_target("\u{0}\u{7}").target_name(), "");
    assert_eq!(
        app_with_target("  bad\u{7}\u{1b}name.example  ").target_name(),
        "badname.example"
    );

    let long = "a".repeat(200);
    let name = app_with_target(&long).target_name();
    assert_eq!(name.len(), 120);
    assert!(name.bytes().all(|byte| byte == b'a'));

    // 119 ASCII bytes plus a two-byte character cannot fit; the getter
    // stops before the character instead of splitting its UTF-8 encoding.
    let boundary = format!("{}\u{e9}", "a".repeat(119));
    let name = app_with_target(&boundary).target_name();
    assert_eq!(name.len(), 119);
    assert_eq!(name, "a".repeat(119));
}

struct CountingSource {
    snapshot: Snapshot,
    generation: std::sync::atomic::AtomicU64,
    stops: Arc<std::sync::atomic::AtomicU64>,
    stop_delay: Duration,
}

impl MonitorSource for CountingSource {
    fn snapshot(&self) -> Snapshot {
        self.snapshot.clone()
    }

    fn view(&self, t0_ms: u64, t1_ms: u64, width: u32) -> ViewData {
        ViewData::empty(t0_ms, t1_ms, width)
    }

    fn generation(&self) -> u64 {
        self.generation.load(std::sync::atomic::Ordering::Relaxed)
    }

    fn set_paused(&self, _paused: bool) {}

    fn set_interval(&self, _interval_ms: u64) -> Result<(), String> {
        Ok(())
    }

    fn stop(&self) {
        if !self.stop_delay.is_zero() {
            std::thread::sleep(self.stop_delay);
        }
        self.stops
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
}

fn counting_factory(fail: bool) -> (HostFactory, Arc<std::sync::atomic::AtomicU64>) {
    counting_factory_with_delay(fail, Duration::ZERO)
}

fn counting_factory_with_delay(
    fail: bool,
    stop_delay: Duration,
) -> (HostFactory, Arc<std::sync::atomic::AtomicU64>) {
    let stops = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let counter = Arc::clone(&stops);
    let factory: HostFactory = Arc::new(move |host: &str| {
        if fail && host.starts_with("fail") {
            return Err("no route to host".to_string());
        }
        let mut snapshot = Snapshot::empty();
        snapshot.target = host.to_string();
        snapshot.state = RunState::Live;
        snapshot.started_unix_ms = 1_000;
        snapshot.now_unix_ms = 10_000;
        let source: Arc<dyn MonitorSource> = Arc::new(CountingSource {
            snapshot,
            generation: std::sync::atomic::AtomicU64::new(0),
            stops: Arc::clone(&counter),
            stop_delay,
        });
        Ok(source)
    });
    (factory, stops)
}

fn type_host(app: &mut UiApp, host: &str) {
    for character in host.chars() {
        assert!(app.handle(UiEvent::Key {
            key: Key::Char(character)
        }));
    }
}

fn tab_targets(app: &UiApp) -> Vec<&str> {
    app.tabs
        .iter()
        .map(|tab| tab.snapshot.target.as_str())
        .collect()
}

#[test]
fn mtr_toggle_sits_left_of_host_entry_and_switches_the_view() {
    let (factory, _stops) = counting_factory(false);
    let mut snapshot = Snapshot::empty();
    snapshot.target = "example.test".to_string();
    snapshot.state = RunState::Live;
    let source: Arc<dyn MonitorSource> = Arc::new(StaticSource { snapshot });
    let mut app = UiApp::with_factory(Some(source), UiOptions::default(), Some(factory));
    let mut canvas = Canvas::new(1, 1);
    app.handle(UiEvent::Resize {
        width: 1280,
        height: 820,
    });
    app.draw(&mut canvas);
    let toggle = app.layout.header_mtr_rect(app.font_px);
    let input = app.layout.header_input_rect(app.font_px);
    assert!(!toggle.is_empty());
    assert!(!input.is_empty());
    assert!(toggle.right() < input.x);
    assert!(!app.layout.mtr_only);
    assert!(app.handle(UiEvent::MouseDown {
        x: toggle.x + toggle.width / 2,
        y: toggle.y + toggle.height / 2,
        button: MouseButton::Left,
    }));
    assert!(app.layout.mtr_only);
    assert_eq!(app.layout.stats, app.layout.body);
    assert!(app.layout.graph.is_empty());
    assert!(app.layout.zoom_graph.is_empty());
    assert!(app.handle(UiEvent::MouseDown {
        x: toggle.x + toggle.width / 2,
        y: toggle.y + toggle.height / 2,
        button: MouseButton::Left,
    }));
    assert!(!app.layout.mtr_only);
    assert!(!app.layout.graph.is_empty());

    let (factory, _stops) = counting_factory(false);
    let mut snapshot = Snapshot::empty();
    snapshot.target = "example.test".to_string();
    snapshot.state = RunState::Live;
    let source: Arc<dyn MonitorSource> = Arc::new(StaticSource { snapshot });
    let mut scaled = UiApp::with_factory(
        Some(source),
        UiOptions {
            scale: 2,
            ..UiOptions::default()
        },
        Some(factory),
    );
    let mut canvas = Canvas::new(1, 1);
    scaled.handle(UiEvent::Resize {
        width: 1280,
        height: 900,
    });
    scaled.draw(&mut canvas);
    let toggle = scaled.layout.header_mtr_rect(scaled.font_px);
    let input = scaled.layout.header_input_rect(scaled.font_px);
    assert!(!toggle.is_empty());
    assert!(toggle.right() < input.x);
    assert!(!app.layout.header_interval_text_rect(app.font_px).is_empty());
    assert!(!app.layout.header_interval_up_rect(app.font_px).is_empty());
    assert!(!app.layout.header_interval_down_rect(app.font_px).is_empty());
    assert!(input.width >= 100);
}

#[test]
fn startup_applies_per_tab_mtr_view() {
    let app = UiApp::with_sources(
        vec![source("one.example"), source("two.example")],
        UiOptions {
            active_tab: 1,
            mtr_only_tabs: vec![true, false],
            ..UiOptions::default()
        },
        None,
    );
    assert!(app.tabs[0].mtr_only);
    assert!(!app.tabs[1].mtr_only);
    assert!(!app.layout.mtr_only, "the active tab drives the layout");
}

#[test]
fn mtr_view_is_independent_per_tab_and_persisted() {
    let path = state_test_path("mtr-tabs");
    let mut app = UiApp::with_sources(
        vec![source("one.example"), source("two.example")],
        UiOptions {
            active_tab: 0,
            state_path: Some(path.clone()),
            ..UiOptions::default()
        },
        None,
    );
    app.handle(UiEvent::Resize {
        width: 1280,
        height: 820,
    });
    let mut canvas = Canvas::new(1280, 820);
    app.draw(&mut canvas);
    let toggle = app.layout.header_mtr_rect(app.font_px);
    let (tx, ty) = (toggle.x + toggle.width / 2, toggle.y + toggle.height / 2);
    let click = |app: &mut UiApp| {
        assert!(app.handle(UiEvent::MouseDown {
            x: tx,
            y: ty,
            button: MouseButton::Left,
        }));
    };

    // Tab 0 switches to MTR; tab 1 is still in the graph split.
    click(&mut app);
    assert!(app.tabs[0].mtr_only);
    assert!(app.layout.mtr_only);
    assert!(app.switch_tab(1));
    assert!(!app.tabs[1].mtr_only);
    assert!(!app.layout.mtr_only);

    // Tab 1 switches independently; tab 0 keeps its MTR view.
    click(&mut app);
    assert!(app.tabs[1].mtr_only);
    assert!(app.layout.mtr_only);
    assert!(app.switch_tab(0));
    assert!(app.tabs[0].mtr_only);
    assert!(app.layout.mtr_only);

    // Turning tab 0 off must not change tab 1.
    click(&mut app);
    assert!(!app.tabs[0].mtr_only);
    assert!(!app.layout.mtr_only);
    assert!(app.tabs[1].mtr_only);

    // The legacy global key mirrors the active tab; each tab keeps its own.
    assert!(app.switch_tab(1));
    assert!(app.save_state());
    let saved = state::load(&path).expect("state file written");
    assert_eq!(saved.tabs[0].mtr_only, Some(false));
    assert_eq!(saved.tabs[1].mtr_only, Some(true));
    assert!(saved.mtr_only);

    app.stop_all();
    let _ = std::fs::remove_dir_all(path.parent().expect("state parent"));
}

#[test]
fn mtr_toggle_preserves_graph_and_table_scroll() {
    let mut snapshot = Snapshot::empty();
    snapshot.target = "example.test".to_string();
    snapshot.state = RunState::Live;
    snapshot.started_unix_ms = 1_000;
    snapshot.now_unix_ms = 10_000;
    snapshot.route_len = 64;
    for ttl in 1..=64 {
        let mut hop = crate::model::HopSnapshot::empty(ttl);
        hop.addr = Some(std::net::IpAddr::V4(std::net::Ipv4Addr::new(
            192, 0, 2, ttl,
        )));
        snapshot.hops.push(hop);
    }
    let mut app = UiApp::new(Arc::new(StaticSource { snapshot }), UiOptions::default());
    app.handle(UiEvent::Resize {
        width: 1280,
        height: 820,
    });
    let mut canvas = Canvas::new(1, 1);
    app.draw(&mut canvas);
    let tab = &mut app.tabs[0];
    tab.selected_hop = None;
    tab.selected_row = None;
    tab.auto_select_last = false;
    tab.hop_offset = 3;
    tab.table_offset = 5;
    app.draw(&mut canvas);
    assert_eq!(app.tabs[0].hop_offset, 3);
    assert_eq!(app.tabs[0].table_offset, 5);

    let toggle = app.layout.header_mtr_rect(app.font_px);
    assert!(app.handle(UiEvent::MouseDown {
        x: toggle.x + toggle.width / 2,
        y: toggle.y + toggle.height / 2,
        button: MouseButton::Left,
    }));
    assert!(app.layout.mtr_only);
    app.draw(&mut canvas);
    assert_eq!(
        app.tabs[0].hop_offset, 3,
        "MTR on must not overwrite the graph offset"
    );
    assert_eq!(app.tabs[0].table_offset, 5);

    assert!(app.handle(UiEvent::MouseDown {
        x: toggle.x + toggle.width / 2,
        y: toggle.y + toggle.height / 2,
        button: MouseButton::Left,
    }));
    assert!(!app.layout.mtr_only);
    app.draw(&mut canvas);
    assert_eq!(app.tabs[0].hop_offset, 3);
    assert_eq!(app.tabs[0].table_offset, 5);
}

#[test]
fn frozen_views_inside_retention_skip_the_minute_eviction_recheck() {
    let mut snapshot = Snapshot::empty();
    snapshot.target = "example.test".to_string();
    snapshot.state = RunState::Live;
    snapshot.started_unix_ms = 1_000_000;
    snapshot.now_unix_ms = 10_000_000;
    snapshot.span = 5_000_000;
    let source = Arc::new(MutableViewSource::new(snapshot));
    let mut app = UiApp::new(
        Arc::clone(&source) as Arc<dyn MonitorSource>,
        UiOptions::default(),
    );
    // A frozen one-minute window ending at 9,000,000 starts at 8,000,000,
    // still above the oldest retained sample (now - span = 5,000,000).
    let tab = &mut app.tabs[0];
    tab.follow = false;
    tab.view_span_ms = 1_000_000;
    tab.view_end_ms = 9_000_000;
    app.ensure_view(640);
    assert_eq!(source.view_calls(), 1);
    for minute in 1..=5 {
        source.set_now(10_000_000 + minute * 60_000);
        app.update();
        app.ensure_view(640);
    }
    assert_eq!(
        source.view_calls(),
        1,
        "a fully retained frozen window must not rebuild every minute"
    );

    // Move the retention edge past the window start: the frozen view now
    // needs the periodic recheck so newly evicted columns stop painting.
    source.set_now(13_100_000);
    app.update();
    app.ensure_view(640);
    assert_eq!(source.view_calls(), 2);
    source.set_now(13_160_000);
    app.update();
    app.ensure_view(640);
    assert_eq!(source.view_calls(), 3);
}

#[test]
fn update_and_refresh_converge_after_a_generation_bump() {
    let mut snapshot = Snapshot::empty();
    snapshot.target = "example.test".to_string();
    snapshot.state = RunState::Live;
    snapshot.started_unix_ms = 1_000;
    snapshot.now_unix_ms = 10_000;
    snapshot.route_len = 4;
    for ttl in 1..=4 {
        let mut hop = crate::model::HopSnapshot::empty(ttl);
        hop.addr = Some(std::net::IpAddr::V4(std::net::Ipv4Addr::new(
            192, 0, 2, ttl,
        )));
        snapshot.hops.push(hop);
    }
    let source = Arc::new(MutableViewSource::new(snapshot));
    let monitor: Arc<dyn MonitorSource> = Arc::clone(&source) as Arc<dyn MonitorSource>;
    let mut updated = UiApp::new(Arc::clone(&monitor), UiOptions::default());
    let mut refreshed = UiApp::new(Arc::clone(&monitor), UiOptions::default());
    for app in [&mut updated, &mut refreshed] {
        let tab = &mut app.tabs[0];
        tab.follow = true;
        tab.view_span_ms = SpanPreset::Minute5.span_ms();
        tab.auto_select_last = false;
        tab.selected_hop = Some(0);
        tab.selected_row = Some(99);
        tab.hop_offset = 2;
        tab.table_offset = 3;
        tab.paused_override = Some(true);
        tab.interval_request = Some(2_000);
    }

    let mut next = source.snapshot();
    next.state = RunState::Paused;
    next.now_unix_ms = 30_000;
    next.route_len = 2;
    next.hops.truncate(2);
    next.interval_ms = 2_000;
    source.set_snapshot(next);

    assert!(updated.update());
    let layout = refreshed.layout;
    refreshed.tabs[0].refresh(&layout);

    let a = &updated.tabs[0];
    let b = &refreshed.tabs[0];
    assert_eq!(a.snapshot, b.snapshot);
    assert_eq!(a.last_generation, b.last_generation);
    assert_eq!(a.view_end_ms, b.view_end_ms);
    assert_eq!(a.selected_hop, b.selected_hop);
    assert_eq!(a.selected_row, b.selected_row);
    assert_eq!(a.hop_offset, b.hop_offset);
    assert_eq!(a.table_offset, b.table_offset);
    assert_eq!(a.paused_override, b.paused_override);
    assert_eq!(a.interval_request, b.interval_request);
    assert_eq!(a.follow, b.follow);
}

#[test]
fn next_click_outside_host_entry_blurs_it_and_anywhere_closes_settings() {
    let (factory, _stops) = counting_factory(false);
    let mut snapshot = Snapshot::empty();
    snapshot.target = "example.test".to_string();
    snapshot.state = RunState::Live;
    let source: Arc<dyn MonitorSource> = Arc::new(StaticSource { snapshot });
    let mut app = UiApp::with_factory(Some(source), UiOptions::default(), Some(factory));
    app.handle(UiEvent::Resize {
        width: 1280,
        height: 820,
    });
    let mut canvas = Canvas::new(1, 1);
    app.draw(&mut canvas);

    assert!(app.focus_input());
    assert!(app.input_active);
    assert!(app.handle(UiEvent::Focus(false)));
    assert!(
        !app.input_active,
        "leaving the window also removes host-entry focus"
    );
    assert!(app.focus_input());
    assert!(app.input_active);
    let data = app.layout.data;
    assert!(app.handle(UiEvent::MouseDown {
        x: data.x + data.width / 2,
        y: data.y + data.height / 2,
        button: MouseButton::Left,
    }));
    assert!(!app.input_active, "clicking the graph blurs host entry");
    assert!(app.handle(UiEvent::MouseUp {
        x: data.x + data.width / 2,
        y: data.y + data.height / 2,
        button: MouseButton::Left,
    }));

    // The settings card closes from a click on the otherwise draggable
    // top strip (Windows routes caption hits around the app otherwise).
    app.settings_open = true;
    app.font_input_active = false;
    app.needs_redraw = true;
    let geometry = app.tab_bar_geometry();
    let top_x = geometry.tabs[0].right() + 12;
    let top_y = app.layout.tab_bar.y + 8;
    assert!(
        !app.is_draggable_caption(top_x, top_y),
        "an open settings card must receive the dismissing top-bar click"
    );
    assert!(app.handle(UiEvent::MouseDown {
        x: top_x,
        y: top_y,
        button: MouseButton::Left,
    }));
    assert!(!app.settings_open);
}

#[test]
fn graph_hover_suppresses_the_vertical_divider_hot_zone() {
    let layout = Layout::compute(1280, 820, 1, Metrics::for_scale(1), 0.5, 0.5);
    let vx = layout.v_divider_x;
    let y = layout.data.y + 20;
    assert!(layout.data.contains(vx - 1, y));
    assert!(
        !layout.hit_v_divider(vx - 1, y),
        "inside the graph the crosshair owns the pointer"
    );
    assert!(layout.hit_v_divider(vx, y));
    assert!(
        layout.hit_v_divider(vx + 1, y),
        "the right pane may still grab the divider"
    );
    assert!(!layout.hit_v_divider(vx + 6, y));
}

#[test]
fn mtr_table_uses_compact_rows_and_full_body_width() {
    let mut layout = Layout::compute(900, 640, 1, Metrics::for_scale(1), 0.5, 0.5);
    layout.set_mtr_only(true);
    assert!(layout.mtr_only);
    assert_eq!(layout.stats, layout.body);
    assert!(layout.graph.is_empty());
    assert!(layout.zoom_graph.is_empty());
    assert!(!layout.hit_v_divider(layout.body.x + 4, layout.body.y + 4));
    assert_eq!(
        table::data_row_height(&layout),
        layout.metrics.table_header_h
    );
    assert!(table::table_visible_rows(&layout) > 10);

    let mut snapshot = Snapshot::empty();
    snapshot.target = "target.example".to_string();
    snapshot.resolved = Some(std::net::IpAddr::V4(std::net::Ipv4Addr::new(
        203, 0, 113, 12,
    )));
    snapshot.state = RunState::Live;
    snapshot.route_len = 2;
    snapshot.hops.push(crate::model::HopSnapshot::empty(1));
    snapshot.hops.push(crate::model::HopSnapshot::empty(2));
    let mut canvas = Canvas::new(900, 640);
    let mut cols_cache = table::TableColsCache::default();
    table::draw_table(
        &mut canvas,
        &crate::ui::theme::DARK,
        &layout,
        1,
        &snapshot,
        0,
        None,
        None,
        &mut cols_cache,
        None,
        0,
        None,
        None,
        false,
        None,
        Lang::En,
    );
    assert!(canvas.pixels().iter().any(|pixel| *pixel != 0));
}

#[test]
fn empty_launcher_renders_and_edits_the_host_field() {
    let (factory, _stops) = counting_factory(false);
    let mut app = UiApp::empty(UiOptions::default(), Some(factory));
    assert_eq!(app.tab_count(), 0);
    assert!(app.input_active);
    assert_eq!(app.target_name(), "");
    assert_eq!(app.take_title_update().as_deref(), Some(""));

    let mut canvas = Canvas::new(1, 1);
    app.handle(UiEvent::Resize {
        width: 900,
        height: 640,
    });
    app.draw(&mut canvas);
    assert_eq!((canvas.width(), canvas.height()), (900, 640));
    assert!(
        canvas
            .pixels()
            .iter()
            .any(|pixel| *pixel != crate::ui::theme::DARK.background),
        "empty launcher is not blank"
    );

    type_host(&mut app, "example");
    assert_eq!(app.input, "example");
    assert!(app.handle(UiEvent::Key {
        key: Key::Backspace
    }));
    assert_eq!(app.input, "exampl");
    type_host(&mut app, "e.com");
    assert!(app.handle(UiEvent::Key { key: Key::Enter }));
    assert_eq!(app.tab_count(), 1);
    assert!(!app.input_active);
    assert_eq!(app.target_name(), "example.com");
    assert_eq!(app.take_title_update().as_deref(), Some("example.com"));
    app.draw(&mut canvas);
    assert!(canvas.pixels().iter().any(|pixel| *pixel != 0));
}

#[test]
fn escape_cancels_input_and_rejects_bad_characters() {
    let (factory, _stops) = counting_factory(false);
    let mut app = UiApp::empty(UiOptions::default(), Some(factory));
    type_host(&mut app, "abc");
    assert_eq!(app.input, "abc");
    assert!(app.handle(UiEvent::Key {
        key: Key::Char(' ')
    }));
    assert_eq!(app.input, "abc");
    assert!(app.input_error.is_some());
    assert!(app.handle(UiEvent::Key { key: Key::Escape }));
    assert_eq!(app.input, "");
    assert!(app.input_active, "the launcher keeps focus");
    assert_eq!(app.tab_count(), 0);

    // Adding a second host from a tab cancels back to the tab view.
    type_host(&mut app, "one.example");
    assert!(app.handle(UiEvent::Key { key: Key::Enter }));
    assert_eq!(app.tab_count(), 1);
    assert!(app.focus_input());
    assert!(app.input_active);
    assert!(app.handle(UiEvent::Key { key: Key::Escape }));
    assert!(!app.input_active);
    assert_eq!(app.tab_count(), 1);
}

#[test]
fn enter_focuses_the_host_field_when_it_is_unselected() {
    let (factory, _stops) = counting_factory(false);
    let mut app = UiApp::empty(UiOptions::default(), Some(factory));
    type_host(&mut app, "one.example");
    assert!(app.handle(UiEvent::Key { key: Key::Enter }));
    assert_eq!(app.tab_count(), 1);
    assert!(!app.input_active);

    // With a tab showing and the field unselected, Enter moves focus into
    // the field so typing starts a new host.
    assert!(app.handle(UiEvent::Key { key: Key::Enter }));
    assert!(app.input_active, "Enter selects the new-host field");
    type_host(&mut app, "two.example");
    assert_eq!(app.input, "two.example");
    assert!(app.handle(UiEvent::Key { key: Key::Enter }));
    assert_eq!(app.tab_count(), 2, "Enter submits from the focused field");
    assert!(!app.input_active);
}

#[test]
fn factory_errors_are_visible_and_keep_the_field_open() {
    let (factory, _stops) = counting_factory(true);
    let mut app = UiApp::empty(UiOptions::default(), Some(factory));
    type_host(&mut app, "fail.example");
    assert!(app.handle(UiEvent::Key { key: Key::Enter }));
    assert_eq!(app.tab_count(), 0);
    assert!(app.input_active);
    let error = app.input_error.as_deref().unwrap_or("");
    assert!(error.contains("no route to host"), "{error}");
    let status = app.footer_status.as_ref().expect("footer error");
    assert_eq!(status.kind, StatusKind::Error);

    // Invalid hostnames are rejected by `cli::validate_target`.
    app.input.clear();
    type_host(&mut app, "-bad.example");
    assert!(app.handle(UiEvent::Key { key: Key::Enter }));
    assert_eq!(app.tab_count(), 0);
    assert!(
        app.input_error.as_deref().is_some_and(
            |error| error.contains(crate::i18n::TARGET_LEADING_DASH.get(app.language()))
        )
    );
}

#[test]
fn tab_limit_is_eight_and_stop_all_reaches_every_source() {
    let (factory, stops) = counting_factory(false);
    let mut app = UiApp::empty(UiOptions::default(), Some(factory));
    for index in 0..MAX_TABS {
        type_host(&mut app, &format!("host{index}.example"));
        assert!(app.handle(UiEvent::Key { key: Key::Enter }));
        assert_eq!(app.tab_count(), index + 1);
        if index + 1 < MAX_TABS {
            assert!(app.focus_input());
        }
    }
    assert!(app.focus_input());
    assert!(
        app.input_error
            .as_deref()
            .is_some_and(|error| error == crate::i18n::TAB_LIMIT.get(app.language()))
    );
    app.input = "host8.example".to_string();
    app.input_active = true;
    assert!(app.handle(UiEvent::Key { key: Key::Enter }));
    assert_eq!(app.tab_count(), MAX_TABS);
    assert!(
        app.input_error
            .as_deref()
            .is_some_and(|error| error == crate::i18n::TAB_LIMIT.get(app.language()))
    );
    app.stop_all();
    assert_eq!(
        stops.load(std::sync::atomic::Ordering::Relaxed),
        MAX_TABS as u64
    );
}

#[test]
fn stop_all_runs_tab_stops_concurrently() {
    let delay = Duration::from_millis(150);
    let (factory, stops) = counting_factory_with_delay(false, delay);
    let mut app = UiApp::empty(UiOptions::default(), Some(factory));
    for index in 0..MAX_TABS {
        type_host(&mut app, &format!("host{index}.example"));
        assert!(app.handle(UiEvent::Key { key: Key::Enter }));
        if index + 1 < MAX_TABS {
            assert!(app.focus_input());
        }
    }
    assert_eq!(app.tab_count(), MAX_TABS);

    let started = Instant::now();
    app.stop_all();
    let elapsed = started.elapsed();
    assert_eq!(
        stops.load(std::sync::atomic::Ordering::Relaxed),
        MAX_TABS as u64
    );
    // Eight sequential 150 ms stops would take 1.2 s. Concurrent stops
    // finish in one delay plus scheduling; leave generous CI headroom.
    assert!(
        elapsed < delay * 4,
        "stop_all took {elapsed:?}; expected close to one {delay:?} budget"
    );
}

#[test]
fn closed_tab_stop_threads_are_reaped_and_bounded() {
    let delay = Duration::from_millis(5);
    let (factory, stops) = counting_factory_with_delay(false, delay);
    let mut app = UiApp::empty(UiOptions::default(), Some(factory));
    for index in 0..MAX_TABS {
        type_host(&mut app, &format!("host{index}.example"));
        assert!(app.handle(UiEvent::Key { key: Key::Enter }));
        if index + 1 < MAX_TABS {
            assert!(app.focus_input());
        }
    }
    // Close and reopen enough tabs that some stop threads are still
    // running when the next ones start.
    for _ in 0..(MAX_PENDING_STOPS + 4) {
        assert!(app.close_tab(0));
        assert!(app.focus_input());
        type_host(&mut app, "again.example");
        assert!(app.handle(UiEvent::Key { key: Key::Enter }));
        let pending = crate::util::lock_recover(&app.closing).len();
        assert!(
            pending <= MAX_PENDING_STOPS,
            "{pending} pending stop threads exceed the cap"
        );
    }

    // The remaining stops finish, and the next UI tick joins every handle.
    std::thread::sleep(delay * 40);
    app.update();
    assert!(crate::util::lock_recover(&app.closing).is_empty());
    assert_eq!(
        stops.load(std::sync::atomic::Ordering::Relaxed),
        (MAX_PENDING_STOPS + 4) as u64
    );
}

#[test]
fn tab_creation_reads_the_generation_before_the_snapshot() {
    struct BumpingSource {
        generation: std::sync::atomic::AtomicU64,
    }
    impl MonitorSource for BumpingSource {
        fn snapshot(&self) -> Snapshot {
            // Simulate a tick that lands just after the snapshot is read:
            // the returned data belongs to the old generation while the
            // counter has already advanced.
            let value = self.generation.load(std::sync::atomic::Ordering::SeqCst);
            self.generation
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let mut snapshot = Snapshot::empty();
            snapshot.target = format!("v{value}");
            snapshot
        }
        fn view(&self, t0_ms: u64, t1_ms: u64, width: u32) -> ViewData {
            ViewData::empty(t0_ms, t1_ms, width)
        }
        fn generation(&self) -> u64 {
            self.generation.load(std::sync::atomic::Ordering::SeqCst)
        }
        fn set_paused(&self, _paused: bool) {}
        fn set_interval(&self, _interval_ms: u64) -> Result<(), String> {
            Ok(())
        }
        fn stop(&self) {}
    }

    let source = Arc::new(BumpingSource {
        generation: std::sync::atomic::AtomicU64::new(0),
    });
    let mut app = UiApp::new(source, UiOptions::default());
    // The tab was created from generation 0; the next update must observe
    // generation 1 and refresh instead of treating the old data as current.
    assert!(app.update());
    assert_eq!(app.tabs[0].snapshot.target, "v1");
}

#[test]
fn switching_tabs_preserves_per_tab_view_state() {
    let (factory, _stops) = counting_factory(false);
    let mut app = UiApp::empty(UiOptions::default(), Some(factory));
    type_host(&mut app, "one.example");
    assert!(app.handle(UiEvent::Key { key: Key::Enter }));
    assert!(app.focus_input());
    type_host(&mut app, "two.example");
    assert!(app.handle(UiEvent::Key { key: Key::Enter }));
    assert_eq!(app.tab_count(), 2);
    assert_eq!(app.target_name(), "two.example");

    assert!(app.handle(UiEvent::Key { key: Key::Left }));
    let second_end = app.tabs[1].view_end_ms;
    assert!(second_end < 10_000);

    assert!(app.switch_tab(0));
    assert_eq!(app.target_name(), "one.example");
    assert_eq!(app.tabs[0].view_end_ms, 10_000);
    assert_eq!(app.tabs[0].hop_offset, 0);
    assert!(app.activate(Control::Span1m));
    assert_eq!(app.tabs[0].view_span_ms, SpanPreset::Minute1.span_ms());

    assert!(app.switch_tab(1));
    assert_eq!(app.tabs[1].view_end_ms, second_end);
    assert_eq!(app.tabs[1].view_span_ms, DEFAULT_SPAN_MS);

    // Closing the active tab returns to its neighbour, then to launcher.
    assert!(app.close_tab(1));
    assert_eq!(app.tab_count(), 1);
    assert_eq!(app.target_name(), "one.example");
    assert!(app.close_tab(0));
    assert_eq!(app.tab_count(), 0);
    assert!(app.input_active);
    assert_eq!(app.target_name(), "");
}

#[test]
fn dragging_a_tab_reorders_it_and_persists_the_order() {
    let path = state_test_path("tab-order");
    let mut app = UiApp::with_sources(
        vec![
            source("one.example"),
            source("two.example"),
            source("three.example"),
        ],
        UiOptions {
            active_tab: 1,
            state_path: Some(path.clone()),
            ..UiOptions::default()
        },
        None,
    );
    app.handle(UiEvent::Resize {
        width: 1280,
        height: 820,
    });
    let geometry = app.tab_bar_geometry();
    assert_eq!(geometry.count, 3);
    let first = geometry.tabs[0];
    let third = geometry.tabs[2];
    let y = first.y + first.height / 2;
    assert_eq!(app.active, Some(1));

    assert!(app.handle(UiEvent::MouseDown {
        x: first.x + first.width / 2,
        y,
        button: MouseButton::Left,
    }));
    assert_eq!(
        app.active,
        Some(0),
        "pressing a background tab activates it before the drag"
    );

    // A tiny wiggle is a click, not a reorder.
    assert!(app.handle(UiEvent::MouseMove {
        x: first.x + first.width / 2 + 3,
        y,
    }));
    assert_eq!(
        tab_targets(&app),
        ["one.example", "two.example", "three.example"]
    );

    // Crossing the third tab's midpoint moves the tab to the end in one
    // gesture, even when the pointer jumps over intermediate slots.
    assert!(app.handle(UiEvent::MouseMove {
        x: third.x + third.width / 2 + 1,
        y,
    }));
    assert_eq!(
        tab_targets(&app),
        ["two.example", "three.example", "one.example"]
    );
    assert_eq!(app.active, Some(2));
    assert_eq!(app.target_name(), "one.example");

    // The strip order and active index are part of the saved tab state.
    assert!(app.save_state());
    let saved = state::load(&path).expect("state file written");
    assert_eq!(
        saved
            .tabs
            .iter()
            .map(|tab| tab.target.as_str())
            .collect::<Vec<_>>(),
        ["two.example", "three.example", "one.example"]
    );
    assert_eq!(saved.active_tab, 2);

    // Dragging the same tab back restores the original order.
    assert!(app.handle(UiEvent::MouseMove {
        x: first.x + first.width / 2 - 1,
        y,
    }));
    assert_eq!(
        tab_targets(&app),
        ["one.example", "two.example", "three.example"]
    );
    assert_eq!(app.active, Some(0));
    assert!(app.handle(UiEvent::MouseUp {
        x: first.x,
        y,
        button: MouseButton::Left,
    }));

    app.stop_all();
    let _ = std::fs::remove_dir_all(path.parent().expect("state parent"));
}

#[test]
fn w_closes_the_current_tab_unless_the_host_field_is_focused() {
    let (factory, _stops) = counting_factory(false);
    let mut app = UiApp::empty(UiOptions::default(), Some(factory));
    type_host(&mut app, "one.example");
    assert!(app.handle(UiEvent::Key { key: Key::Enter }));
    assert_eq!(app.tab_count(), 1);
    assert!(!app.input_active);

    // While the host field is focused, 'w' is text, not a close command.
    assert!(app.focus_input());
    assert!(app.handle(UiEvent::Key {
        key: Key::Char('w')
    }));
    assert_eq!(app.input, "w");
    assert_eq!(app.tab_count(), 1);
    assert!(app.handle(UiEvent::Key { key: Key::Escape }));
    assert!(!app.input_active);

    // Uppercase and lowercase both close the active tab.
    assert!(app.handle(UiEvent::Key {
        key: Key::Char('W')
    }));
    assert_eq!(app.tab_count(), 0);
    assert!(
        app.input_active,
        "closing the last tab returns to the launcher"
    );

    type_host(&mut app, "two.example");
    assert!(app.handle(UiEvent::Key { key: Key::Enter }));
    assert!(app.handle(UiEvent::Key {
        key: Key::Char('w')
    }));
    assert_eq!(app.tab_count(), 0);
}

#[test]
fn uppercase_shortcuts_work() {
    let mut app = app_with_target("example.com");
    assert!(app.handle(UiEvent::Key {
        key: Key::Char('R')
    }));
    let before = app.theme;
    assert!(app.handle(UiEvent::Key {
        key: Key::Char('T')
    }));
    assert_ne!(app.theme, before, "uppercase T toggles the theme");

    let (factory, _stops) = counting_factory(false);
    let mut launcher = UiApp::empty(UiOptions::default(), Some(factory));
    type_host(&mut launcher, "abc");
    assert!(launcher.handle(UiEvent::Key { key: Key::Left }));
    assert!(launcher.handle(UiEvent::Key { key: Key::Delete }));
    assert_eq!(launcher.input, "ab");
    assert_eq!(launcher.tab_count(), 0);
}

#[test]
fn host_field_rejects_more_than_253_characters() {
    let (factory, _stops) = counting_factory(false);
    let mut app = UiApp::empty(UiOptions::default(), Some(factory));
    app.input = "a".repeat(253);
    assert!(app.handle(UiEvent::Key {
        key: Key::Char('b')
    }));
    assert_eq!(app.input.len(), 253);
    assert!(
        app.input_error
            .as_deref()
            .is_some_and(|error| error.contains("253"))
    );
}

#[test]
fn extreme_pointer_coordinates_during_a_drag_do_not_overflow() {
    let mut app = app_with_target("example.com");
    app.handle(UiEvent::Resize {
        width: 1280,
        height: 820,
    });
    let data = app.layout.data;
    let x = data.x + data.width / 2;
    let y = data.y + data.height / 2;
    assert!(app.handle(UiEvent::MouseDown {
        x,
        y,
        button: MouseButton::Left,
    }));
    // A drag may leave the plot before the button is released. The delta
    // must be computed without overflowing i32 for the full coordinate
    // range.
    for (x, y) in [
        (i32::MIN, i32::MIN),
        (i32::MAX, i32::MAX),
        (i32::MIN, y),
        (i32::MAX, y),
    ] {
        app.handle(UiEvent::MouseMove { x, y });
    }
    assert!(app.handle(UiEvent::MouseUp {
        x: i32::MAX,
        y: i32::MAX,
        button: MouseButton::Left,
    }));
    let mut canvas = Canvas::new(1280, 820);
    app.update();
    app.draw(&mut canvas);
    assert!(canvas.pixels().iter().any(|pixel| *pixel != 0));
}

#[test]
fn input_is_disabled_without_a_factory() {
    let mut app = UiApp::empty(UiOptions::default(), None);
    assert!(!app.input_active);
    assert!(!app.handle(UiEvent::Key {
        key: Key::Char('x')
    }));
    assert_eq!(app.input, "");
    assert!(app.focus_input());
    assert_eq!(app.tab_count(), 0);
    assert!(app.input_error.is_some());
}

#[test]
fn language_dropdown_switches_the_interface_to_ptbr() {
    let mut app = UiApp::empty(
        UiOptions {
            lang: Lang::En,
            ..UiOptions::default()
        },
        None,
    );
    assert_eq!(app.language(), Lang::En);
    app.settings_open = true;
    app.font_input_active = false;
    let mut canvas = Canvas::new(1280, 820);
    app.draw(&mut canvas);

    let popover = app.settings_popover();
    let button = popover.language_button;
    assert!(app.handle(UiEvent::MouseDown {
        x: button.x + button.width / 2,
        y: button.y + button.height / 2,
        button: MouseButton::Left,
    }));
    assert!(app.language_menu_open);
    app.draw(&mut canvas);

    let popover = app.settings_popover();
    let ptbr = popover.language_options[1];
    assert!(app.handle(UiEvent::MouseDown {
        x: ptbr.x + 4,
        y: ptbr.y + 4,
        button: MouseButton::Left,
    }));
    assert_eq!(app.language(), Lang::PtBr);
    assert!(!app.language_menu_open);
    assert!(app.settings_open, "choosing a language keeps settings open");
    app.draw(&mut canvas);
    assert!(canvas.pixels().iter().any(|pixel| *pixel != 0));

    // Escape closes settings without quitting the application.
    assert!(app.handle(UiEvent::Key { key: Key::Escape }));
    assert!(!app.settings_open);
    assert!(!app.wants_quit());
}

#[test]
fn language_menu_keyboard_selection_works() {
    let mut app = UiApp::empty(UiOptions::default(), None);
    app.settings_open = true;
    app.language_menu_open = true;
    app.language_menu_index = 0;
    assert!(app.handle(UiEvent::Key { key: Key::Down }));
    assert_eq!(app.language_menu_index, 1);
    assert!(app.handle(UiEvent::Key { key: Key::Enter }));
    assert_eq!(app.language(), Lang::PtBr);
    assert!(!app.language_menu_open);
}

#[test]
fn settings_button_toggles_popover_and_updates_font_and_zoom() {
    let mut app = UiApp::empty(UiOptions::default(), None);
    let mut canvas = Canvas::new(1280, 820);
    app.draw(&mut canvas);
    assert!(!app.settings_open);
    assert_eq!(app.font_px, 14);
    assert_eq!(app.zoom_pct, 100);

    let geometry = app.layout.tab_layout(0);
    let sx = geometry.settings.x + geometry.settings.width / 2;
    let sy = geometry.settings.y + geometry.settings.height / 2;
    assert!(app.handle(UiEvent::MouseDown {
        x: sx,
        y: sy,
        button: MouseButton::Left,
    }));
    assert!(app.settings_open);
    assert!(app.font_input_active);
    app.draw(&mut canvas);

    // Type "18" into the font size typebox and press Enter.
    assert!(app.handle(UiEvent::Key {
        key: Key::Backspace
    }));
    assert!(app.handle(UiEvent::Key {
        key: Key::Backspace
    }));
    assert!(app.handle(UiEvent::Key {
        key: Key::Char('1')
    }));
    assert!(app.handle(UiEvent::Key {
        key: Key::Char('8')
    }));
    assert!(app.handle(UiEvent::Key { key: Key::Enter }));
    assert_eq!(app.font_px, 18);

    let pop = app.settings_popover();
    let zoom125 = pop.zoom_buttons[2];
    assert!(app.handle(UiEvent::MouseDown {
        x: zoom125.x + 4,
        y: zoom125.y + 4,
        button: MouseButton::Left,
    }));
    assert_eq!(app.zoom_pct, 125);
    assert!(app.settings_open, "popover stays open while adjusting");

    // Theme toggle in the settings popover switches Dark <-> Light.
    let toggle = app.settings_popover().theme_toggle;
    let initial_theme = ThemeChoice::default();
    assert_eq!(app.theme, initial_theme);
    assert!(app.handle(UiEvent::MouseDown {
        x: toggle.x + toggle.width / 2,
        y: toggle.y + toggle.height / 2,
        button: MouseButton::Left,
    }));
    assert_eq!(app.theme, initial_theme.toggled());

    assert!(app.handle(UiEvent::Key { key: Key::Escape }));
    assert!(!app.settings_open);
    assert!(!app.wants_quit());

    // Reopen, then close with the header X control.
    let geometry = app.layout.tab_layout(0);
    assert!(app.handle(UiEvent::MouseDown {
        x: geometry.settings.x + geometry.settings.width / 2,
        y: geometry.settings.y + geometry.settings.height / 2,
        button: MouseButton::Left,
    }));
    let close = app.settings_popover().close;
    assert!(app.handle(UiEvent::MouseDown {
        x: close.x + close.width / 2,
        y: close.y + close.height / 2,
        button: MouseButton::Left,
    }));
    assert!(!app.settings_open);

    // Window control buttons emit WindowCommand.
    let geometry = app.layout.tab_layout(0);
    assert!(app.handle(UiEvent::MouseDown {
        x: geometry.win_min.x + 2,
        y: geometry.win_min.y + 2,
        button: MouseButton::Left,
    }));
    assert_eq!(app.take_window_command(), Some(WindowCommand::Minimize));
}

#[test]
fn settings_overlay_dims_the_background() {
    let mut app = UiApp::empty(UiOptions::default(), None);
    let mut canvas = Canvas::new(1280, 820);
    app.draw(&mut canvas);
    let before = canvas.get_pixel(4, 800).expect("background pixel");
    let geometry = app.layout.tab_layout(0);
    assert!(app.handle(UiEvent::MouseDown {
        x: geometry.settings.x + geometry.settings.width / 2,
        y: geometry.settings.y + geometry.settings.height / 2,
        button: MouseButton::Left,
    }));
    app.draw(&mut canvas);
    let after = canvas.get_pixel(4, 800).expect("background pixel");
    assert!(
        after < before,
        "settings scrim should darken the background: {before:#08x} -> {after:#08x}"
    );
}

#[test]
fn settings_restore_defaults_resets_window_and_views_but_keeps_tabs() {
    let path = state_test_path("reset-defaults");
    let mut app = UiApp::new(
        source("example.com"),
        UiOptions {
            theme: ThemeChoice::default().toggled(),
            lang: Lang::PtBr,
            font_px: Some(18),
            zoom_pct: Some(125),
            split_x_ratio: Some(0.35),
            split_y_ratio: Some(0.65),
            mtr_only: true,
            timeframe_ms: Some(SpanPreset::Hour1.span_ms()),
            window_width: Some(1100),
            window_height: Some(700),
            state_path: Some(path.clone()),
            ..UiOptions::default()
        },
    );
    let mut canvas = Canvas::new(1280, 820);
    app.draw(&mut canvas);
    let geometry = app.layout.tab_layout(0);
    assert!(app.handle(UiEvent::MouseDown {
        x: geometry.settings.x + geometry.settings.width / 2,
        y: geometry.settings.y + geometry.settings.height / 2,
        button: MouseButton::Left,
    }));
    assert!(app.settings_open);
    let restore = app.settings_popover().restore_defaults;
    assert!(app.handle(UiEvent::MouseDown {
        x: restore.x + restore.width / 2,
        y: restore.y + restore.height / 2,
        button: MouseButton::Left,
    }));

    assert_eq!(app.theme, ThemeChoice::default());
    assert_eq!(app.lang, Lang::default());
    assert_eq!(app.font_px, 14);
    assert_eq!(app.zoom_pct, 100);
    assert_eq!(app.scale, 1);
    assert!((app.split_x_ratio - DEFAULT_SPLIT_X).abs() < 1e-6);
    assert!((app.split_y_ratio - DEFAULT_SPLIT_Y).abs() < 1e-6);
    assert!(!app.layout.mtr_only);
    assert_eq!(app.default_span_ms, DEFAULT_SPAN_MS);
    assert_eq!(
        app.window_size(),
        (DEFAULT_WINDOW_WIDTH, DEFAULT_WINDOW_HEIGHT)
    );
    assert_eq!(
        app.take_window_command(),
        Some(WindowCommand::ResetSize(
            DEFAULT_WINDOW_WIDTH,
            DEFAULT_WINDOW_HEIGHT
        ))
    );
    assert_eq!(app.tab_count(), 1, "reset must not close monitored tabs");
    let tab = app.active_tab().expect("active tab");
    assert_eq!(tab.view_span_ms, DEFAULT_SPAN_MS);
    assert_eq!(tab.selected_preset, Some(SpanPreset::Minute5));
    assert_eq!(tab.zoom_range, None);
    assert!(app.settings_open, "the settings card stays open");
    assert_eq!(
        app.footer_status.as_ref().map(|status| status.kind),
        Some(StatusKind::Info)
    );

    app.stop_all();
    let saved = state::load(&path).expect("reset state was persisted");
    assert_eq!(saved.theme, ThemeChoice::default());
    assert_eq!(saved.lang, Lang::default());
    assert_eq!(saved.font_px, 14);
    assert_eq!(saved.zoom_pct, 100);
    assert!(!saved.mtr_only);
    assert_eq!(saved.timeframe_ms, DEFAULT_SPAN_MS);
    assert_eq!(
        (saved.window_width, saved.window_height),
        (DEFAULT_WINDOW_WIDTH, DEFAULT_WINDOW_HEIGHT)
    );
    assert_eq!(
        saved.tabs,
        vec![SavedTab {
            target: "example.com".to_string(),
            selection: SavedSelection::Unspecified,
            interval_ms: Some(crate::config::DEFAULT_INTERVAL_MS),
            mtr_only: Some(false),
            packet_size: Some(crate::config::DEFAULT_PACKET_SIZE),
            dscp: Some(crate::config::DEFAULT_DSCP),
        }]
    );
    let _ = std::fs::remove_dir_all(path.parent().expect("state parent"));
}

#[test]
fn draggable_dividers_brush_zoom_and_mtr_hop_selection() {
    let mut app = UiApp::empty(UiOptions::default(), None);
    let mut canvas = Canvas::new(1280, 820);
    app.draw(&mut canvas);

    // Verify divider hit zones at default split.
    let vx0 = app.layout.v_divider_x;
    let hy0 = app.layout.h_divider_y;
    assert!(app.layout.hit_v_divider(vx0, 250));
    assert!(app.layout.hit_h_divider(vx0 + 200, hy0));

    // Add a live demo tab so interactive body handlers are active.
    let config = crate::config::MonitorConfig {
        target: "demo.example".to_string(),
        interval_ms: crate::config::DEFAULT_INTERVAL_MS,
        timeout_ms: crate::config::DEFAULT_TIMEOUT_MS,
        max_hops: crate::config::DEFAULT_MAX_HOPS,
        packet_size: crate::config::DEFAULT_PACKET_SIZE,
        dscp: crate::config::DEFAULT_DSCP,
        ip_version: crate::config::IpVersion::Auto,
        retain_hours: crate::config::DEFAULT_RETAIN_HOURS,
        no_rdns: true,
        demo: true,
    };
    let demo = crate::engine::Monitor::demo(config, 42).expect("demo");
    let mut app = UiApp::new(demo, UiOptions::default());
    app.draw(&mut canvas);

    // Default auto-selects the last hop.
    let last_hop = app.active_tab().unwrap().snapshot.hops.len() - 1;
    assert_eq!(app.active_tab().unwrap().selected_hop, Some(last_hop));

    // By default the focus/zoom panel is collapsed so mini-MTR takes full right height.
    assert!(app.layout.zoom_graph.is_empty());
    assert_eq!(app.layout.stats.height, app.layout.body.height);
    assert_eq!(app.layout.h_divider_y, 0);

    // Drag vertical divider right to x = 800.
    assert!(app.handle(UiEvent::MouseDown {
        x: vx0,
        y: 300,
        button: MouseButton::Left,
    }));
    assert!(app.handle(UiEvent::MouseMove { x: 800, y: 300 }));
    assert!(app.handle(UiEvent::MouseUp {
        x: 800,
        y: 300,
        button: MouseButton::Left,
    }));
    assert!(app.layout.v_divider_x > 750);

    // Brush-zoom on the main graph sets zoom_range and reveals the focus panel + horizontal divider.
    let gx = app.layout.data.x + 40;
    let gy = app.layout.data.y + 80;
    assert!(app.handle(UiEvent::MouseDown {
        x: gx,
        y: gy,
        button: MouseButton::Left,
    }));
    assert!(app.handle(UiEvent::MouseMove { x: gx + 120, y: gy }));
    assert!(app.handle(UiEvent::MouseUp {
        x: gx + 120,
        y: gy,
        button: MouseButton::Left,
    }));
    assert!(app.active_tab().unwrap().zoom_range.is_some());
    assert!(!app.layout.zoom_graph.is_empty());
    assert!(app.layout.h_divider_y > app.layout.stats.y);

    // Drag horizontal divider down to y = 520.
    let hy = app.layout.h_divider_y;
    assert!(app.handle(UiEvent::MouseDown {
        x: app.layout.stats.x + 40,
        y: hy,
        button: MouseButton::Left,
    }));
    assert!(app.handle(UiEvent::MouseMove {
        x: app.layout.stats.x + 40,
        y: 520,
    }));
    assert!(app.handle(UiEvent::MouseUp {
        x: app.layout.stats.x + 40,
        y: 520,
        button: MouseButton::Left,
    }));
    assert!(app.layout.h_divider_y > 490);

    // Plain click in the main graph clears focus and collapses the zoom panel back out.
    assert!(app.handle(UiEvent::MouseDown {
        x: gx + 20,
        y: gy,
        button: MouseButton::Left,
    }));
    assert!(app.handle(UiEvent::MouseUp {
        x: gx + 20,
        y: gy,
        button: MouseButton::Left,
    }));
    assert!(app.active_tab().unwrap().zoom_range.is_none());
    assert!(app.layout.zoom_graph.is_empty());
    assert_eq!(app.layout.stats.height, app.layout.body.height);

    // Clicking the numeric area of row 0 in the MTR table selects hop 0; clicking again restores all hops.
    let row0_x = app.layout.stats.right() - 40;
    let row0_y =
        app.layout.stats.y + app.layout.metrics.margin + app.layout.metrics.table_header_h + 6;
    assert!(app.handle(UiEvent::MouseDown {
        x: row0_x,
        y: row0_y,
        button: MouseButton::Left,
    }));
    assert_eq!(app.active_tab().unwrap().selected_hop, Some(0));
    assert!(app.handle(UiEvent::MouseDown {
        x: row0_x,
        y: row0_y,
        button: MouseButton::Left,
    }));
    assert_eq!(app.active_tab().unwrap().selected_hop, None);

    app.stop_all();
}

#[test]
fn timeframe_hotkeys_and_reset_restore_the_last_integer_span() {
    let mut snapshot = Snapshot::empty();
    snapshot.target = "example.com".to_string();
    snapshot.state = RunState::Live;
    snapshot.started_unix_ms = 1_000;
    snapshot.now_unix_ms = 10_000;
    let mut app = UiApp::new(Arc::new(StaticSource { snapshot }), UiOptions::default());

    // A preset always resumes live-follow, even after a frozen pan.
    app.tabs[0].follow = false;
    app.tabs[0].view_end_ms = 2_000;
    assert!(app.handle(UiEvent::Key {
        key: Key::Char('3')
    }));
    assert_eq!(app.tabs[0].last_preset, SpanPreset::Hour1);
    assert_eq!(app.tabs[0].view_span_ms, SpanPreset::Hour1.span_ms());
    assert!(app.tabs[0].follow);
    assert_eq!(app.tabs[0].view_end_ms, 10_000);

    // Simulate a fully zoomed-out frozen view, then reset via R.
    app.tabs[0].view_span_ms = MAX_SPAN_MS;
    app.tabs[0].selected_preset = None;
    app.tabs[0].follow = false;
    app.tabs[0].view_end_ms = 2_000;
    app.tabs[0].zoom_range = Some((5_000, 7_000));
    app.tabs[0].zoom_span_ms = Some(10_000);
    assert!(app.handle(UiEvent::Key {
        key: Key::Char('r')
    }));
    assert_eq!(app.tabs[0].view_span_ms, SpanPreset::Hour1.span_ms());
    assert_eq!(app.tabs[0].selected_preset, Some(SpanPreset::Hour1));
    assert!(app.tabs[0].follow);
    assert_eq!(app.tabs[0].view_end_ms, 10_000);
    assert_eq!(app.tabs[0].zoom_range, None);
    assert_eq!(app.tabs[0].zoom_span_ms, None);

    // Every digit maps to its timeframe button.
    for (key, preset) in [
        ('1', SpanPreset::Minute1),
        ('2', SpanPreset::Minute5),
        ('3', SpanPreset::Hour1),
        ('4', SpanPreset::Hour6),
        ('5', SpanPreset::Hour24),
        ('6', SpanPreset::Day7),
    ] {
        assert!(app.handle(UiEvent::Key {
            key: Key::Char(key)
        }));
        assert_eq!(app.tabs[0].selected_preset, Some(preset));
    }
}

#[test]
fn reset_button_restores_the_last_integer_span() {
    let mut snapshot = Snapshot::empty();
    snapshot.target = "example.com".to_string();
    snapshot.state = RunState::Live;
    snapshot.started_unix_ms = 1_000;
    snapshot.now_unix_ms = 10_000;
    let mut app = UiApp::new(Arc::new(StaticSource { snapshot }), UiOptions::default());
    app.handle(UiEvent::Resize {
        width: 1280,
        height: 820,
    });
    let mut canvas = Canvas::new(1, 1);
    app.draw(&mut canvas);
    assert!(app.tabs[0].view_cache.is_some());
    assert!(app.tabs[0].zoom_view_cache.is_none());
    assert!(app.activate(Control::Span6h));
    app.tabs[0].view_span_ms = MAX_SPAN_MS;
    app.tabs[0].follow = false;
    app.tabs[0].view_end_ms = 2_000;
    app.tabs[0].zoom_range = Some((5_000, 7_000));
    app.recompute_layout();
    app.draw(&mut canvas);
    assert!(app.tabs[0].view_cache.is_some());
    assert!(app.tabs[0].zoom_view_cache.is_some());

    let reset = app
        .layout
        .buttons
        .iter()
        .flatten()
        .find(|button| button.control == Control::Reset)
        .expect("reset button")
        .rect;
    assert!(app.handle(UiEvent::MouseDown {
        x: reset.x + reset.width / 2,
        y: reset.y + reset.height / 2,
        button: MouseButton::Left,
    }));
    assert_eq!(app.tabs[0].view_span_ms, SpanPreset::Hour6.span_ms());
    assert!(app.tabs[0].follow);
    assert_eq!(app.tabs[0].view_end_ms, 10_000);
    assert!(
        app.tabs[0].view_cache.is_none() && app.tabs[0].zoom_view_cache.is_none(),
        "Reset must not reuse aggregations from the previous timeframe"
    );
    assert_eq!(
        app.tabs[0].zoom_range,
        Some((5_000, 7_000)),
        "the header Reset only changes the main timeframe"
    );
}

#[test]
fn zoomed_graph_reset_collapses_the_focus_panel_when_clicked() {
    let mut app = app_with_target("example.com");
    app.handle(UiEvent::Resize {
        width: 1280,
        height: 820,
    });
    assert!(
        app.layout.zoom_reset.is_empty(),
        "zoom header is hidden before brushing a focus window"
    );

    app.tabs[0].zoom_span_ms = Some(10_000);
    app.tabs[0].zoom_range = Some((5_000, 7_000));
    app.recompute_layout();
    assert!(
        !app.layout.zoom_reset.is_empty(),
        "zoom header exposes Reset once a focus window is active"
    );
    app.tabs[0].zoom_view_cache = Some(ViewCache {
        key: ViewKey {
            generation: 0,
            t0_ms: 5_000,
            t1_ms: 7_000,
            width: 10,
            hop_count: 0,
        },
        data: ViewData::empty(5_000, 7_000, 10),
        eviction_check: 0,
    });
    let reset = app.layout.zoom_reset;
    assert!(app.handle(UiEvent::MouseDown {
        x: reset.x + reset.width / 2,
        y: reset.y + reset.height / 2,
        button: MouseButton::Left,
    }));
    assert_eq!(app.tabs[0].zoom_range, None);
    assert_eq!(app.tabs[0].zoom_span_ms, None);
    assert!(app.tabs[0].zoom_view_cache.is_none());
    assert!(
        app.layout.zoom_graph.is_empty(),
        "Reset collapses the zoom panel back out"
    );
    assert_eq!(app.layout.stats.height, app.layout.body.height);
}

#[test]
fn wheel_zoom_keeps_live_views_advancing() {
    let mut snapshot = snapshot_with_hops(3);
    snapshot.now_unix_ms = 100_000;
    let source = Arc::new(MutableViewSource::new(snapshot));
    let mut app = UiApp::new(source.clone(), UiOptions::default());

    let data = app.layout.data;
    assert!(data.width > 0 && data.height > 0);
    assert!(app.handle(UiEvent::Wheel {
        x: data.x + data.width / 2,
        y: data.y + data.height / 2,
        delta: 1,
    }));
    {
        let tab = app.active_tab().unwrap();
        assert!(tab.follow, "wheel zoom must not freeze a live graph");
        assert_eq!(tab.view_end_ms, 100_000);
        assert!(tab.view_span_ms < SpanPreset::Minute5.span_ms());
    }

    source.set_now(130_000);
    assert!(app.update());
    assert_eq!(
        app.active_tab().unwrap().view_end_ms,
        130_000,
        "the live main graph keeps advancing after the wheel"
    );

    // Brush a focus range to reveal the zoom pane, then wheel-zoom inside it.
    let brush_y = data.y + data.height / 2;
    assert!(app.handle(UiEvent::MouseDown {
        x: data.x + 20,
        y: brush_y,
        button: MouseButton::Left,
    }));
    assert!(app.handle(UiEvent::MouseMove {
        x: data.x + 200,
        y: brush_y,
    }));
    assert!(app.handle(UiEvent::MouseUp {
        x: data.x + 200,
        y: brush_y,
        button: MouseButton::Left,
    }));
    let zoom = app.layout.zoom_data;
    assert!(zoom.width > 0 && zoom.height > 0);
    let before = app.active_tab().unwrap().zoom_range.unwrap();
    let before_span = before.1 - before.0;
    assert!(app.handle(UiEvent::Wheel {
        x: zoom.x + zoom.width / 2,
        y: zoom.y + zoom.height / 2,
        delta: 1,
    }));
    let after = app.active_tab().unwrap().zoom_range.unwrap();
    assert!(after.1 - after.0 < before_span);

    source.set_now(170_000);
    assert!(app.update());
    let tab = app.active_tab().unwrap();
    assert!(tab.follow);
    assert_eq!(tab.view_end_ms, 170_000);
}

#[test]
fn wheel_zoom_leaves_a_scrolled_back_view_in_scrollback() {
    let mut snapshot = snapshot_with_hops(3);
    snapshot.started_unix_ms = 1_000;
    snapshot.now_unix_ms = 1_000_000;
    let source = Arc::new(MutableViewSource::new(snapshot));
    let mut app = UiApp::new(source, UiOptions::default());
    {
        let tab = app.active_tab_mut().unwrap();
        tab.follow = false;
        tab.view_end_ms = 900_000;
    }

    let data = app.layout.data;
    assert!(app.handle(UiEvent::Wheel {
        x: data.x + data.width / 5,
        y: data.y + data.height / 2,
        delta: 1,
    }));
    let tab = app.active_tab().unwrap();
    assert!(
        !tab.follow,
        "wheel zoom must not pull a panned view back to the live edge"
    );
    assert!(tab.view_end_ms < 900_000);
}

#[test]
fn arrow_keys_move_hop_focus_and_scroll_the_table_from_any_focus() {
    let mut snapshot = Snapshot::empty();
    snapshot.target = "example.com".to_string();
    snapshot.state = RunState::Live;
    snapshot.started_unix_ms = 1_000;
    snapshot.now_unix_ms = 10_000;
    for ttl in 1..=40 {
        let mut hop = crate::model::HopSnapshot::empty(ttl);
        hop.addr = Some(std::net::IpAddr::V4(std::net::Ipv4Addr::new(
            192, 0, 2, ttl,
        )));
        snapshot.hops.push(hop);
    }
    let mut app = UiApp::new(Arc::new(StaticSource { snapshot }), UiOptions::default());
    app.handle(UiEvent::Resize {
        width: 1280,
        height: 820,
    });
    let mut canvas = Canvas::new(1, 1);
    app.draw(&mut canvas);
    app.tabs[0].selected_hop = None;
    app.tabs[0].selected_row = None;
    app.tabs[0].auto_select_last = false;
    app.input_active = true;

    assert!(app.handle(UiEvent::Key { key: Key::Down }));
    assert_eq!(app.tabs[0].selected_hop, Some(0));
    for _ in 0..20 {
        assert!(app.handle(UiEvent::Key { key: Key::Down }));
    }
    assert_eq!(app.tabs[0].selected_hop, Some(20));
    assert!(
        app.tabs[0].table_offset > 0,
        "the table followed the selected hop"
    );
    assert!(app.input_active, "host-entry focus was left untouched");

    let offset = app.tabs[0].table_offset;
    assert!(app.handle(UiEvent::Key { key: Key::Up }));
    assert_eq!(app.tabs[0].selected_hop, Some(19));
    assert!(app.tabs[0].table_offset <= offset);
}

#[test]
fn repeated_interval_steps_use_the_pending_request() {
    let mut app = app_with_target("example.com");
    assert!(app.step_interval(1));
    assert_eq!(app.tabs[0].interval_request, Some(2_000));
    assert!(app.step_interval(1));
    assert_eq!(app.tabs[0].interval_request, Some(2_500));
    assert!(app.step_interval(-1));
    assert_eq!(app.tabs[0].interval_request, Some(2_000));
}

/// Source with a real 30-lane view for the release frame-time measurement.
struct PerfSource {
    snapshot: Snapshot,
    view: ViewData,
    generation: std::sync::atomic::AtomicU64,
}

impl PerfSource {
    fn bump(&self) {
        self.generation
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
}

impl MonitorSource for PerfSource {
    fn snapshot(&self) -> Snapshot {
        self.snapshot.clone()
    }

    fn view(&self, t0_ms: u64, t1_ms: u64, width: u32) -> ViewData {
        let mut view = self.view.clone();
        view.t0_ms = t0_ms;
        view.t1_ms = t1_ms;
        view.width = width;
        view
    }

    fn generation(&self) -> u64 {
        self.generation.load(std::sync::atomic::Ordering::Relaxed)
    }

    fn set_paused(&self, _paused: bool) {}

    fn set_interval(&self, _interval_ms: u64) -> Result<(), String> {
        Ok(())
    }

    fn stop(&self) {}
}

fn perf_source(width: u32) -> PerfSource {
    use crate::model::{HopSnapshot, SampleAgg};
    let now = 1_700_000_000_000_u64;
    let span = SpanPreset::Day7.span_ms();
    let mut snapshot = Snapshot::empty();
    snapshot.target = "perf.example".to_string();
    snapshot.resolved = Some(std::net::IpAddr::V4(std::net::Ipv4Addr::new(192, 0, 2, 1)));
    snapshot.transport = "ICMP";
    snapshot.state = RunState::Live;
    snapshot.interval_ms = 1_000;
    snapshot.max_hops = 30;
    snapshot.started_unix_ms = now.saturating_sub(span);
    snapshot.now_unix_ms = now;
    snapshot.ticks = 604_800;
    snapshot.active_hops = 30;
    snapshot.route_len = 30;
    snapshot.span = span;
    snapshot.hops = (1..=30)
        .map(|ttl| {
            let mut hop = HopSnapshot::empty(ttl);
            hop.addr = Some(std::net::IpAddr::V4(std::net::Ipv4Addr::new(
                192, 0, 2, ttl,
            )));
            hop.name = Some(format!("hop{ttl}.perf.example"));
            hop.sent = 604_800;
            hop.recv = 600_000;
            hop.last_ms = Some(10.0 + f32::from(ttl));
            hop.min_ms = Some(8.0 + f32::from(ttl));
            hop.max_ms = Some(30.0 + f32::from(ttl));
            hop.avg_ms = Some(15.5 + f32::from(ttl));
            hop.stddev_ms = Some(3.5);
            hop.jitter_ms = Some(1.5);
            hop.route_changes = 0;
            hop
        })
        .collect();

    let mut lanes = Vec::with_capacity(30);
    let mut highest = 0_u16;
    for hop in 0..30_u64 {
        let mut lane = vec![SampleAgg::default(); width as usize];
        for (column, agg) in lane.iter_mut().enumerate() {
            if (column as u64 + hop * 11) % 211 == 0 {
                agg.push(None);
                continue;
            }
            let value = (100 + ((column as u64 * 7 + hop * 13) % 470)) as u16;
            agg.push(Some(value));
            agg.push(Some(value.saturating_add(30)));
            highest = highest.max(value.saturating_add(30));
        }
        lanes.push(lane);
    }

    PerfSource {
        snapshot,
        view: ViewData {
            t0_ms: now.saturating_sub(span),
            t1_ms: now,
            width,
            y_max_ms: crate::stats::nice_ceiling_tenths(highest),
            lanes,
        },
        generation: std::sync::atomic::AtomicU64::new(0),
    }
}

#[test]
#[ignore = "release-only frame-time measurement"]
fn perf_frame_p95_30hop_7day_scale2() {
    if cfg!(debug_assertions) {
        eprintln!("perf_frame_p95_30hop_7day_scale2: skipped in debug (use --release)");
        return;
    }
    let layout = Layout::compute(
        1280,
        820,
        28,
        Metrics::for_zoom(100, 28),
        DEFAULT_SPLIT_X,
        DEFAULT_SPLIT_Y,
    );
    let width = layout.data.width.max(1) as u32;
    let source = Arc::new(perf_source(width));
    let monitor: Arc<dyn MonitorSource> = Arc::clone(&source) as Arc<dyn MonitorSource>;
    let mut app = UiApp::new(
        monitor,
        UiOptions {
            font_px: Some(28),
            ..UiOptions::default()
        },
    );
    let mut canvas = Canvas::new(1, 1);
    app.handle(UiEvent::Resize {
        width: 1280,
        height: 820,
    });
    {
        let tab = &mut app.tabs[0];
        tab.view_span_ms = SpanPreset::Day7.span_ms();
        tab.selected_preset = Some(SpanPreset::Day7);
        tab.last_preset = SpanPreset::Day7;
        tab.follow = true;
        tab.view_end_ms = tab.snapshot.now_unix_ms;
        tab.auto_select_last = false;
        tab.selected_hop = None;
        tab.selected_row = None;
    }
    app.update();
    app.draw(&mut canvas);

    let mut samples = Vec::with_capacity(120);
    for _ in 0..120 {
        source.bump();
        app.update();
        app.tabs[0].view_cache = None;
        app.tabs[0].zoom_view_cache = None;
        let start = Instant::now();
        app.draw(&mut canvas);
        samples.push(start.elapsed());
    }
    samples.sort_unstable();
    let p50 = samples[samples.len() / 2];
    let p95 = samples[samples.len() * 95 / 100];
    eprintln!(
        "render 1280x820, 30 hops, 7-day span, 2x text, forced view refresh: p50={p50:?} p95={p95:?}"
    );
    assert!(p95 < Duration::from_millis(8), "P-4 budget: {p95:?}");
}

#[test]
#[ignore = "release-only frame-time measurement"]
fn perf_frame_p95_30hop_7day() {
    if cfg!(debug_assertions) {
        eprintln!("perf_frame_p95_30hop_7day: skipped in debug (use --release)");
        return;
    }
    let layout = Layout::compute(
        1280,
        820,
        14,
        Metrics::for_zoom(100, 14),
        DEFAULT_SPLIT_X,
        DEFAULT_SPLIT_Y,
    );
    let width = layout.data.width.max(1) as u32;
    let source = Arc::new(perf_source(width));
    let monitor: Arc<dyn MonitorSource> = Arc::clone(&source) as Arc<dyn MonitorSource>;
    let mut app = UiApp::new(monitor, UiOptions::default());
    let mut canvas = Canvas::new(1, 1);
    app.handle(UiEvent::Resize {
        width: 1280,
        height: 820,
    });
    {
        let tab = &mut app.tabs[0];
        tab.view_span_ms = SpanPreset::Day7.span_ms();
        tab.selected_preset = Some(SpanPreset::Day7);
        tab.last_preset = SpanPreset::Day7;
        tab.follow = true;
        tab.view_end_ms = tab.snapshot.now_unix_ms;
        tab.auto_select_last = false;
        tab.selected_hop = None;
        tab.selected_row = None;
    }
    app.update();
    app.draw(&mut canvas);
    assert_eq!(
        app.tabs[0]
            .view_cache
            .as_ref()
            .map(|cache| cache.data.lanes.len()),
        Some(30),
        "the perf frame must render the full 30-lane graph"
    );
    assert_eq!(app.tabs[0].selected_hop, None);

    let mut samples = Vec::with_capacity(120);
    for _ in 0..120 {
        source.bump();
        app.update();
        // A 7-day following view is column-quantized, so a generation bump
        // alone would keep the cached aggregation. Clear both caches so
        // every timed frame re-renders a fresh 30-lane view.
        app.tabs[0].view_cache = None;
        app.tabs[0].zoom_view_cache = None;
        let start = Instant::now();
        app.draw(&mut canvas);
        samples.push(start.elapsed());
    }
    samples.sort_unstable();
    let p50 = samples[samples.len() / 2];
    let p95 = samples[samples.len() * 95 / 100];
    let max = samples[samples.len() - 1];
    eprintln!(
        "render 1280x820, 30 hops, 7-day span, forced view refresh: p50={p50:?} p95={p95:?} max={max:?}"
    );
    assert!(p95 < Duration::from_millis(8), "P-4 budget: {p95:?}");
}

#[test]
fn tab_drag_does_not_hang_on_empty_tab_rects() {
    let mut s1 = Snapshot::empty();
    s1.target = "a.example".to_string();
    let mut s2 = Snapshot::empty();
    s2.target = "b.example".to_string();
    let first: Arc<dyn MonitorSource> = Arc::new(StaticSource { snapshot: s1 });
    let second: Arc<dyn MonitorSource> = Arc::new(StaticSource { snapshot: s2 });
    let mut app = UiApp::with_sources(vec![first, second], UiOptions::default(), None);
    // Force a tiny tab bar where `TabBarLayout::compute` leaves tab rects empty.
    app.layout.tab_bar = Rect::new(0, 0, 10, 10);
    app.drag = Some(DragMode::TabDrag {
        index: 0,
        start_x: 100,
        moved: true,
    });
    assert!(app.handle(UiEvent::MouseMove { x: 0, y: 5 }));
}

#[test]
fn f1_while_input_active_clears_input_and_escape_closes_help_on_launcher() {
    let mut app = UiApp::with_sources(Vec::new(), UiOptions::default(), None);
    app.input_active = true;
    assert!(app.handle(UiEvent::Key { key: Key::F1 }));
    assert!(app.help_open);
    assert!(!app.input_active);
    assert!(!app.wants_quit());

    // Escape closes Help on the empty launcher instead of quitting.
    assert!(app.handle(UiEvent::Key { key: Key::Escape }));
    assert!(!app.help_open);
    assert!(!app.wants_quit());
}

#[test]
fn clamp_zoom_to_view_preserves_span_at_left_edge() {
    let mut snapshot = Snapshot::empty();
    snapshot.target = "zoom.example".to_string();
    let source: Arc<dyn MonitorSource> = Arc::new(StaticSource { snapshot });
    let mut tab = Tab::new(source, 300_000);
    tab.snapshot.started_unix_ms = 1_000_000;
    tab.snapshot.now_unix_ms = 1_300_000;
    tab.view_end_ms = 1_300_000;
    tab.view_span_ms = 300_000;

    let (t0, t1) = clamp_zoom_to_view(&tab, 30_000, 900_000);
    assert_eq!(t0, 1_000_000);
    assert_eq!(t1, 1_030_000);
}

#[test]
fn fresh_launcher_allows_first_click_titlebar_drag_while_input_is_focused() {
    let (factory, _stops) = counting_factory(false);
    let mut app = UiApp::empty(UiOptions::default(), Some(factory));
    app.handle(UiEvent::Resize {
        width: 1280,
        height: 820,
    });
    assert!(
        app.input_active,
        "fresh launcher must start with host input focused"
    );
    let empty_x = app.layout.tab_bar.x + 80;
    let empty_y = app.layout.tab_bar.y + app.layout.tab_bar.height / 2;
    assert!(
        app.is_draggable_caption(empty_x, empty_y),
        "empty titlebar space must be draggable on 1st click even while host input is focused"
    );

    // Overlays still block caption hits so clicking the top bar dismisses them.
    app.settings_open = true;
    assert!(!app.is_draggable_caption(empty_x, empty_y));
    app.settings_open = false;
    app.help_open = true;
    assert!(!app.is_draggable_caption(empty_x, empty_y));
}

#[test]
fn header_packet_size_and_dscp_pills_sit_left_of_interval_and_edit_cleanly() {
    let mut snapshot = snapshot_with_hops(2);
    snapshot.interval_ms = 1_000;
    let mut app = UiApp::new(Arc::new(StaticSource { snapshot }), UiOptions::default());
    app.handle(UiEvent::Resize {
        width: 1280,
        height: 820,
    });
    let mut canvas = Canvas::new(1, 1);
    app.draw(&mut canvas);

    let size_rect = app.layout.header_packet_size_rect(app.font_px);
    let dscp_rect = app.layout.header_dscp_rect(app.font_px);
    let up_rect = app.layout.header_interval_up_rect(app.font_px);
    assert!(!size_rect.is_empty());
    assert!(!dscp_rect.is_empty());
    assert!(size_rect.right() <= dscp_rect.x);
    assert!(dscp_rect.right() <= up_rect.x);
    assert!(!app.is_draggable_caption(size_rect.x + 4, size_rect.y + 4));
    assert!(!app.is_draggable_caption(dscp_rect.x + 4, dscp_rect.y + 4));

    // Wheel stepping walks the preset ladders.
    assert!(app.handle(UiEvent::Wheel {
        x: size_rect.x + 4,
        y: size_rect.y + 4,
        delta: 1,
    }));
    assert_eq!(app.tabs[0].effective_packet_size(), 32);
    assert!(app.handle(UiEvent::Wheel {
        x: dscp_rect.x + 4,
        y: dscp_rect.y + 4,
        delta: 1,
    }));
    assert_eq!(app.tabs[0].effective_dscp(), 8);

    // Inline typing commits clamped values on Enter.
    assert!(app.handle(UiEvent::MouseDown {
        x: size_rect.x + 4,
        y: size_rect.y + 4,
        button: MouseButton::Left,
    }));
    assert!(app.size_input_active);
    app.size_input.clear();
    for ch in ['5', '1', '2'] {
        assert!(app.handle(UiEvent::Key { key: Key::Char(ch) }));
    }
    assert!(app.handle(UiEvent::Key { key: Key::Enter }));
    assert!(!app.size_input_active);
    assert_eq!(app.tabs[0].effective_packet_size(), 512);

    assert!(app.handle(UiEvent::MouseDown {
        x: dscp_rect.x + 4,
        y: dscp_rect.y + 4,
        button: MouseButton::Left,
    }));
    assert!(app.dscp_input_active);
    app.dscp_input.clear();
    for ch in ['4', '6'] {
        assert!(app.handle(UiEvent::Key { key: Key::Char(ch) }));
    }
    assert!(app.handle(UiEvent::Key { key: Key::Enter }));
    assert!(!app.dscp_input_active);
    assert_eq!(app.tabs[0].effective_dscp(), 46);
}

#[test]
fn settings_ip_protocol_dropdown_sits_above_language_and_switches_protocol() {
    let mut app = app_with_target("example.com");
    app.handle(UiEvent::Resize {
        width: 1280,
        height: 820,
    });
    assert_eq!(app.ip_version, crate::config::IpVersion::Auto);

    let geometry = app.tab_bar_geometry();
    assert!(app.handle(UiEvent::MouseDown {
        x: geometry.settings.x + 4,
        y: geometry.settings.y + 4,
        button: MouseButton::Left,
    }));
    assert!(app.settings_open);

    let popover = app.settings_popover();
    assert!(
        popover.ip_version_button.bottom() <= popover.language_button.y,
        "IP protocol dropdown must sit directly above Language"
    );

    // Open IP protocol menu and select IPv6 (index 2).
    assert!(app.handle(UiEvent::MouseDown {
        x: popover.ip_version_button.x + 6,
        y: popover.ip_version_button.y + 6,
        button: MouseButton::Left,
    }));
    assert!(app.ip_menu_open);
    let mut canvas = Canvas::new(1280, 820);
    app.draw(&mut canvas);

    let v6_rect = popover.ip_version_options[2];
    assert!(app.handle(UiEvent::MouseDown {
        x: v6_rect.x + 6,
        y: v6_rect.y + 6,
        button: MouseButton::Left,
    }));
    assert!(!app.ip_menu_open);
    assert_eq!(app.ip_version, crate::config::IpVersion::V6);

    // Host input accepts ':' for IPv6 literals.
    let (factory, _stops) = counting_factory(false);
    let mut launcher = UiApp::empty(UiOptions::default(), Some(factory));
    for ch in "2001:db8::1".chars() {
        assert!(launcher.handle(UiEvent::Key { key: Key::Char(ch) }));
    }
    assert_eq!(launcher.input, "2001:db8::1");
    assert!(launcher.input_error.is_none());
}

#[test]
fn right_click_copies_ip_ptr_asn_with_anchored_fading_popup_and_left_click_selects_hop() {
    let mut snapshot = snapshot_with_hops(2);
    snapshot.hops[0].name = Some("gw.example.net".to_string());
    snapshot.hops[0].asn = Some(64512);
    snapshot.hops[1].name = Some("target.example.net".to_string());
    snapshot.hops[1].asn = Some(13335);

    let mut app = UiApp::new(Arc::new(StaticSource { snapshot }), UiOptions::default());
    app.handle(UiEvent::Resize {
        width: 1280,
        height: 820,
    });
    let mut canvas = Canvas::new(1, 1);
    app.draw(&mut canvas);
    assert_eq!(app.tabs[0].selected_hop, Some(1));

    // Mini-MTR coordinates for row 0's IP, PTR, and ASN lines.
    let s = font::ui_scale(app.font_px);
    let line_h = font::line_height(app.font_px) as i32;
    let rows_top = app.layout.stats.y + app.layout.metrics.table_header_h;
    let row_h = table::data_row_height(&app.layout);
    let stack_h = 3 * line_h + 2 * s;
    let line1_y = rows_top + ((row_h - stack_h).max(0)) / 2;
    let line2_y = line1_y + line_h + s;
    let line3_y = line2_y + line_h + s;
    let click_x = app.layout.stats.x + 36 * s;

    // Left-clicking the IP text toggles hop selection instead of copying.
    assert!(app.handle(UiEvent::MouseDown {
        x: click_x,
        y: line1_y + 2,
        button: MouseButton::Left,
    }));
    assert_eq!(app.take_clipboard_text(), None);
    assert!(app.copy_flash.is_none());
    assert!(app.copy_popup.is_none());
    assert_eq!(app.tabs[0].selected_hop, Some(0));

    // Right-clicking IP copies it, flashes the cell, and anchors the pop-up right above the click.
    let click_y = line1_y + 2;
    assert!(app.handle(UiEvent::MouseDown {
        x: click_x,
        y: click_y,
        button: MouseButton::Right,
    }));
    assert_eq!(app.take_clipboard_text().as_deref(), Some("192.0.2.1"));
    assert!(app.copy_flash.is_some());
    assert!(
        app.footer_status.is_none(),
        "copy feedback uses anchored pop-up, not bottom status toast"
    );
    let (popup, alpha) = app.active_copy_popup().expect("anchored copy popup");
    assert_eq!(alpha, 255);
    assert_eq!((popup.x, popup.y), (click_x, click_y));
    assert!(popup.text.contains("192.0.2.1"));
    let rect = overlays::copy_popup_rect(&app.layout, app.font_px, popup);
    assert!(
        rect.bottom() <= click_y,
        "popup must sit directly above the click point: rect={rect:?}, click_y={click_y}"
    );
    assert!(rect.x >= 0 && rect.right() <= app.layout.width);
    assert!(rect.y >= 0 && rect.bottom() <= app.layout.height);
    assert_eq!(
        app.tabs[0].selected_hop,
        Some(0),
        "right-clicking IP must not toggle hop selection"
    );
    // Draw with copy_flash and copy_popup active.
    app.draw(&mut canvas);

    // Right-click PTR and ASN lines.
    assert!(app.handle(UiEvent::MouseDown {
        x: click_x,
        y: line2_y + 2,
        button: MouseButton::Right,
    }));
    assert_eq!(app.take_clipboard_text().as_deref(), Some("gw.example.net"));

    assert!(app.handle(UiEvent::MouseDown {
        x: click_x,
        y: line3_y + 2,
        button: MouseButton::Right,
    }));
    assert_eq!(app.take_clipboard_text().as_deref(), Some("64512"));

    // Right-clicking a numeric metric cell (not IP/PTR/ASN) does nothing (no context menu).
    assert!(!app.handle(UiEvent::MouseDown {
        x: app.layout.stats.right() - 20,
        y: rows_top + 10,
        button: MouseButton::Right,
    }));
    assert_eq!(app.take_clipboard_text(), None);

    // Switch to full-MTR view and verify right-click copy works there too.
    app.tabs[0].mtr_only = true;
    app.recompute_layout();
    app.draw(&mut canvas);
    let mtr_row_y = app.layout.stats.y + app.layout.metrics.table_header_h + 6;
    assert!(app.handle(UiEvent::MouseDown {
        x: app.layout.stats.x + 50,
        y: mtr_row_y,
        button: MouseButton::Right,
    }));
    assert_eq!(app.take_clipboard_text().as_deref(), Some("192.0.2.1"));
    assert!(app.copy_flash.is_some());
    assert!(app.active_copy_popup().is_some());
    app.draw(&mut canvas);

    // Verify exact 1 s hold + 1 s fade curve.
    assert_eq!(copy_popup_alpha(Duration::ZERO), Some(255));
    assert_eq!(copy_popup_alpha(Duration::from_millis(999)), Some(255));
    assert_eq!(copy_popup_alpha(Duration::from_millis(1_000)), Some(255));
    let mid = copy_popup_alpha(Duration::from_millis(1_500)).expect("mid fade");
    assert!(
        (120..=135).contains(&mid),
        "expected ~128 at 1.5s, got {mid}"
    );
    let late = copy_popup_alpha(Duration::from_millis(1_900)).expect("late fade");
    assert!(
        late > 0 && late < 40,
        "expected faint alpha at 1.9s, got {late}"
    );
    assert_eq!(copy_popup_alpha(Duration::from_millis(2_000)), None);
    assert_eq!(copy_popup_alpha(Duration::from_millis(2_500)), None);
}

#[test]
fn host_input_supports_paste_copy_cut_and_select_all() {
    let (factory, _created) = counting_factory(false);
    let mut app = UiApp::empty(UiOptions::default(), Some(factory));
    let mut canvas = Canvas::new(1280, 820);
    app.handle(UiEvent::Resize {
        width: 1280,
        height: 820,
    });

    // Even after losing window focus on the empty launcher, pasting re-focuses
    // the host field so Alt+Tab -> Ctrl+V works on the first press.
    assert!(app.handle(UiEvent::Focus(false)));
    assert!(!app.input_active);
    assert!(app.accepts_paste());
    assert!(app.paste("  2001:4860:4860::8888 \r\n"));
    assert!(app.input_active);
    assert_eq!(app.input, "2001:4860:4860::8888");
    assert!(app.input_error.is_none());

    // Ctrl+A selects the field; Ctrl+C copies selected text without clearing.
    assert!(app.handle(UiEvent::Key {
        key: Key::SelectAll,
    }));
    assert!(app.input_selected);
    app.draw(&mut canvas);
    assert!(!app.handle(UiEvent::Key { key: Key::Copy }));
    assert_eq!(
        app.take_clipboard_text().as_deref(),
        Some("2001:4860:4860::8888")
    );
    assert_eq!(app.input, "2001:4860:4860::8888");
    assert!(app.input_selected);

    // Pasting while selected replaces the selected value rather than appending.
    assert!(app.paste("1.1.1.1\n"));
    assert!(!app.input_selected);
    assert_eq!(app.input, "1.1.1.1");

    // Classic Ctrl+X without selection is a no-op (does not clear or copy).
    assert!(!app.handle(UiEvent::Key { key: Key::Cut }));
    assert_eq!(app.take_clipboard_text(), None);
    assert_eq!(app.input, "1.1.1.1");

    // Ctrl+A then Ctrl+X cuts (copies and clears the field).
    assert!(app.handle(UiEvent::Key {
        key: Key::SelectAll,
    }));
    assert!(app.handle(UiEvent::Key { key: Key::Cut }));
    assert_eq!(app.take_clipboard_text().as_deref(), Some("1.1.1.1"));
    assert!(app.input.is_empty());
    assert!(!app.input_selected);

    // Ctrl+C with no selection on the launcher clears the field without
    // overwriting the OS clipboard (same escape semantics as Esc on launcher).
    assert!(app.paste("1.1.1.1"));
    assert!(app.handle(UiEvent::Key { key: Key::Copy }));
    assert_eq!(app.take_clipboard_text(), None);
    assert!(app.input.is_empty());
    assert!(app.input_active, "the launcher keeps focus");

    // Pasting empty or whitespace-only text is a no-op.
    assert!(app.paste("example.com"));
    assert!(!app.paste("   \r\n\t "));
    assert_eq!(app.input, "example.com");

    // Malformed / oversized pastes report an error and leave existing text intact.
    assert!(app.paste("bad host"));
    assert!(app.input_error.is_some());
    assert_eq!(app.input, "example.com");

    assert!(app.paste("https://example.com"));
    assert!(app.input_error.is_some());
    assert_eq!(app.input, "example.com");

    assert!(app.paste("café.example"));
    assert!(app.input_error.is_some());
    assert_eq!(app.input, "example.com");

    let oversized = "a".repeat(crate::config::MAX_TARGET_LEN + 1);
    assert!(app.paste(&oversized));
    assert!(app.input_error.is_some());
    assert_eq!(app.input, "example.com");

    // Ctrl+A then Backspace clears the whole field; replacing 253 selected chars
    // with one pasted char is allowed.
    app.input = "a".repeat(crate::config::MAX_TARGET_LEN);
    assert!(app.handle(UiEvent::Key {
        key: Key::SelectAll,
    }));
    assert!(app.paste("8.8.8.8"));
    assert_eq!(app.input, "8.8.8.8");
    assert!(app.handle(UiEvent::Key {
        key: Key::SelectAll,
    }));
    assert!(app.handle(UiEvent::Key {
        key: Key::Backspace,
    }));
    assert!(app.input.is_empty());

    // Paste and Enter opens a tab; once a tab is open and the host box is not
    // focused, paste is ignored until the user focuses the host box.
    assert!(app.paste("1.1.1.1"));
    assert!(app.handle(UiEvent::Key { key: Key::Enter }));
    assert_eq!(app.tab_count(), 1);
    assert!(!app.input_active);
    assert!(!app.accepts_paste());
    assert!(!app.paste("9.9.9.9"));
    assert!(app.input.is_empty());

    // Focus the header host box: Ctrl+C with no selection escapes out (clears
    // and blurs) without touching the clipboard.
    assert!(app.handle(UiEvent::Key { key: Key::Enter }));
    assert!(app.input_active);
    assert!(app.paste("partial.host"));
    assert!(app.handle(UiEvent::Key { key: Key::Copy }));
    assert!(!app.input_active, "unselected Ctrl+C escapes the host box");
    assert!(app.input.is_empty());
    assert_eq!(app.take_clipboard_text(), None);

    // Refocus header host box, paste, select-all + copy, and submit.
    assert!(app.handle(UiEvent::Key { key: Key::Enter }));
    assert!(app.input_active);
    assert!(app.accepts_paste());
    assert!(app.paste("9.9.9.9"));
    assert!(app.handle(UiEvent::Key {
        key: Key::SelectAll,
    }));
    assert!(!app.handle(UiEvent::Key { key: Key::Copy }));
    assert_eq!(app.take_clipboard_text().as_deref(), Some("9.9.9.9"));
    assert!(app.input_active);
    assert!(app.handle(UiEvent::Key { key: Key::Enter }));
    assert_eq!(app.tab_count(), 2);

    // Numeric pill inputs also support paste/copy/cut.
    app.size_input_active = true;
    assert!(app.accepts_paste());
    assert!(app.paste(" 1400\n"));
    assert_eq!(app.size_input, "1400");
    assert!(!app.paste("not-digits"));
    assert!(!app.handle(UiEvent::Key { key: Key::Copy }));
    assert_eq!(app.take_clipboard_text().as_deref(), Some("1400"));
    assert!(app.handle(UiEvent::Key { key: Key::Cut }));
    assert_eq!(app.take_clipboard_text().as_deref(), Some("1400"));
    assert!(app.size_input.is_empty());
}

#[test]
fn help_overlay_fits_all_shortcuts_at_reference_sizes_in_both_languages() {
    for lang in [Lang::En, Lang::PtBr] {
        for (width, height, scale) in [(900, 640, 1), (1280, 820, 1), (1280, 900, 2)] {
            let mut app = UiApp::new(
                Arc::new(StaticSource {
                    snapshot: snapshot_with_hops(2),
                }),
                UiOptions {
                    lang,
                    scale,
                    ..UiOptions::default()
                },
            );
            let mut canvas = Canvas::new(width, height);
            app.handle(UiEvent::Resize { width, height });
            assert!(app.handle(UiEvent::Key { key: Key::F1 }));
            let (card, close) = overlays::help_card_and_close(&app.layout, app.font_px, app.lang);
            assert!(
                card.x >= 0
                    && card.y >= 0
                    && card.right() <= app.layout.width
                    && card.bottom() <= app.layout.height,
                "help card out of bounds at {width}x{height} scale={scale} lang={lang:?}: {card:?}"
            );
            assert!(card.contains(close.x + close.width / 2, close.y + close.height / 2));
            app.draw(&mut canvas);
        }
    }
}
