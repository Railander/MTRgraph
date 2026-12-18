use super::*;
use crate::ui::canvas::Canvas;
use crate::ui::header::Control;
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
        app.tabs[0].zoom_range, None,
        "big graph Reset also clears the dragged focus region"
    );
    assert_eq!(app.tabs[0].zoom_anchor_range, None);
    assert!(
        app.layout.zoom_graph.is_empty(),
        "big graph Reset collapses the focus panel back out"
    );
}

#[test]
fn zoomed_graph_reset_restores_brushed_focus_without_collapsing() {
    let mut snapshot = snapshot_with_hops(4);
    snapshot.started_unix_ms = 1_000_000;
    snapshot.now_unix_ms = 1_600_000;
    let mut app = UiApp::new(Arc::new(StaticSource { snapshot }), UiOptions::default());
    app.handle(UiEvent::Resize {
        width: 1280,
        height: 820,
    });
    assert!(
        app.layout.zoom_reset.is_empty(),
        "zoom header is hidden before brushing a focus window"
    );

    // Brush a focus range on the big graph.
    let main_y = app.layout.data.y + 40;
    assert!(app.handle(UiEvent::MouseDown {
        x: app.layout.data.x + 80,
        y: main_y,
        button: MouseButton::Left,
    }));
    assert!(app.handle(UiEvent::MouseMove {
        x: app.layout.data.x + 260,
        y: main_y,
    }));
    assert!(app.handle(UiEvent::MouseUp {
        x: app.layout.data.x + 260,
        y: main_y,
        button: MouseButton::Left,
    }));
    let brushed = app.tabs[0].zoom_range.expect("brushed focus range");
    assert_eq!(app.tabs[0].zoom_anchor_range, Some(brushed));
    assert!(
        !app.layout.zoom_reset.is_empty(),
        "zoom header exposes Reset once a focus window is active"
    );

    // Zoom inside the small graph so zoom_range diverges from the brushed anchor.
    let zx = app.layout.zoom_data.x + app.layout.zoom_data.width / 2;
    let zy = app.layout.zoom_data.y + app.layout.zoom_data.height / 2;
    assert!(app.handle(UiEvent::Wheel {
        x: zx,
        y: zy,
        delta: 1,
    }));
    assert_ne!(app.tabs[0].zoom_range, Some(brushed));
    assert_eq!(app.tabs[0].zoom_anchor_range, Some(brushed));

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
    assert_eq!(
        app.tabs[0].zoom_range,
        Some(brushed),
        "small graph Reset restores the dragged focus region instead of clearing it"
    );
    assert_eq!(app.tabs[0].zoom_anchor_range, Some(brushed));
    assert_eq!(app.tabs[0].zoom_span_ms, None);
    assert!(app.tabs[0].zoom_view_cache.is_none());
    assert!(
        !app.layout.zoom_graph.is_empty(),
        "small graph Reset keeps the focus panel open"
    );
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
fn tab_key_scrolls_hop_offset_to_keep_selection_visible() {
    let mut app = UiApp::new(
        Arc::new(StaticSource {
            snapshot: snapshot_with_hops(30),
        }),
        UiOptions {
            selected_hops: vec![SavedSelection::Cleared],
            ..UiOptions::default()
        },
    );
    app.handle(UiEvent::Resize {
        width: 1280,
        height: 820,
    });
    assert_eq!(app.tabs[0].selected_hop, None);
    assert_eq!(app.tabs[0].hop_offset, 0);

    // Cycle Tab 20 times; hop_offset and table_offset must track the selected hop.
    for _ in 0..20 {
        assert!(app.handle(UiEvent::Key { key: Key::Tab }));
    }
    assert_eq!(app.tabs[0].selected_hop, Some(19));
    assert!(
        app.tabs[0].table_offset > 0,
        "Tab must scroll table_offset to keep hop 19 visible"
    );
}

#[test]
fn stacked_layout_zoom_brush_stays_anchored_to_original_timestamp() {
    let mut snapshot = snapshot_with_hops(4);
    snapshot.started_unix_ms = 1_000_000;
    snapshot.now_unix_ms = 1_300_000;
    let mut app = UiApp::new(Arc::new(StaticSource { snapshot }), UiOptions::default());
    app.handle(UiEvent::Resize {
        width: 1280,
        height: 820,
    });
    let mut canvas = Canvas::new(1, 1);
    app.draw(&mut canvas);
    assert!(app.tabs[0].zoom_range.is_none());

    let start_x = app.layout.data.x + app.layout.data.width / 4;
    let mid_x = app.layout.data.x + app.layout.data.width / 2;
    let data_y = app.layout.data.y + 40;
    let v1 = app.tabs[0].view_end_ms;
    let v0 = v1.saturating_sub(app.tabs[0].view_span_ms);
    let expected_start_ms =
        v0 + ((start_x - app.layout.data.x) as u64 * (v1 - v0)) / (app.layout.data.width as u64);

    // Drag across the main graph: the first move opens the stacked zoomed graph
    // and shrinks `layout.data`, so subsequent moves must stay anchored to
    // `expected_start_ms` rather than re-reading `start_x` in the resized rect.
    assert!(app.handle(UiEvent::MouseDown {
        x: start_x,
        y: data_y,
        button: MouseButton::Left,
    }));
    assert!(app.handle(UiEvent::MouseMove {
        x: mid_x,
        y: data_y,
    }));
    let (z0, z1) = app.tabs[0].zoom_range.expect("zoom range created");
    assert!(z1 > z0);
    assert!(
        z0.abs_diff(expected_start_ms) <= 1_500,
        "brush start drifted: z0={z0}, expected={expected_start_ms}"
    );
    assert!(app.handle(UiEvent::MouseUp {
        x: mid_x,
        y: data_y,
        button: MouseButton::Left,
    }));
}

#[test]
fn table_scrollbar_click_and_drag_scrolls_without_selecting_hop_row() {
    let mut app = UiApp::new(
        Arc::new(StaticSource {
            snapshot: snapshot_with_hops(30),
        }),
        UiOptions::default(),
    );
    app.handle(UiEvent::Resize {
        width: 1280,
        height: 820,
    });
    let mut canvas = Canvas::new(1, 1);
    app.draw(&mut canvas);

    let initial_selected = app.tabs[0].selected_hop;
    assert_eq!(app.tabs[0].table_offset, 0);
    let (track, _thumb, max_offset) =
        table::table_scrollbar_rects(&app.layout, app.tabs[0].table_offset, &app.tabs[0].snapshot)
            .expect("30 hops must display a table scrollbar");
    assert!(max_offset > 0);

    // Click near the bottom of the scrollbar track: scrolls down, never toggles row selection.
    let click_x = track.x + track.width / 2;
    let bottom_y = track.bottom() - 4;
    assert!(app.handle(UiEvent::MouseDown {
        x: click_x,
        y: bottom_y,
        button: MouseButton::Left,
    }));
    assert!(app.tabs[0].table_offset > 0);
    assert_eq!(app.tabs[0].selected_hop, initial_selected);
    assert_eq!(app.cursor_shape(), CursorShape::Grabbing);

    // Drag back to the top of the track.
    assert!(app.handle(UiEvent::MouseMove {
        x: click_x,
        y: track.y + 2,
    }));
    assert_eq!(app.tabs[0].table_offset, 0);
    assert!(app.handle(UiEvent::MouseUp {
        x: click_x,
        y: track.y + 2,
        button: MouseButton::Left,
    }));
    assert_eq!(app.tabs[0].selected_hop, initial_selected);
}

#[test]
fn mouse_leave_clears_hover_and_cursor_shape_matches_widgets() {
    let (factory, _stops) = counting_factory(false);
    let mut app = UiApp::with_factory(
        Some(Arc::new(StaticSource {
            snapshot: snapshot_with_hops(6),
        })),
        UiOptions::default(),
        Some(factory),
    );
    app.handle(UiEvent::Resize {
        width: 1280,
        height: 820,
    });
    let mut canvas = Canvas::new(1, 1);
    app.draw(&mut canvas);

    assert_eq!(app.cursor_shape(), CursorShape::Default);

    // Vertical divider -> ResizeEw.
    let vdiv_x = app.layout.graph.right();
    let vdiv_y = app.layout.graph.y + 40;
    assert!(app.handle(UiEvent::MouseMove {
        x: vdiv_x,
        y: vdiv_y,
    }));
    assert_eq!(app.cursor_shape(), CursorShape::ResizeEw);

    // Graph plot -> Crosshair.
    let plot_x = app.layout.data.x + 20;
    let plot_y = app.layout.data.y + 20;
    assert!(app.handle(UiEvent::MouseMove {
        x: plot_x,
        y: plot_y,
    }));
    assert_eq!(app.cursor_shape(), CursorShape::Crosshair);

    // Host input -> Text.
    let input = app.host_input_rect();
    assert!(app.handle(UiEvent::MouseMove {
        x: input.x + 10,
        y: input.y + input.height / 2,
    }));
    assert_eq!(app.cursor_shape(), CursorShape::Text);

    // Header Pause button -> Pointer.
    let pause = app.layout.buttons[0].expect("pause button").rect;
    assert!(app.handle(UiEvent::MouseMove {
        x: pause.x + 4,
        y: pause.y + 4,
    }));
    assert_eq!(app.cursor_shape(), CursorShape::Pointer);

    // MouseLeave clears hover and resets cursor shape to Default.
    assert!(app.handle(UiEvent::MouseLeave));
    assert_eq!(app.hover, None);
    assert_eq!(app.cursor_shape(), CursorShape::Default);
    assert!(
        !app.handle(UiEvent::MouseLeave),
        "second MouseLeave is a no-op"
    );
}

#[test]
fn unchanged_hover_target_skips_redundant_redraw() {
    let mut app = UiApp::new(
        Arc::new(StaticSource {
            snapshot: snapshot_with_hops(6),
        }),
        UiOptions::default(),
    );
    app.handle(UiEvent::Resize {
        width: 1280,
        height: 820,
    });
    let mut canvas = Canvas::new(1, 1);
    app.draw(&mut canvas);

    // Moving within the same button changes target once, then skips redraws.
    let pause = app.layout.buttons[0].expect("pause button").rect;
    assert!(app.handle(UiEvent::MouseMove {
        x: pause.x + 2,
        y: pause.y + 2,
    }));
    assert!(!app.handle(UiEvent::MouseMove {
        x: pause.x + 4,
        y: pause.y + 3,
    }));

    // Moving across the graph plot must still repaint (crosshair tracks pointer).
    let plot_x = app.layout.data.x + 30;
    let plot_y = app.layout.data.y + 30;
    assert!(app.handle(UiEvent::MouseMove {
        x: plot_x,
        y: plot_y,
    }));
    assert!(app.handle(UiEvent::MouseMove {
        x: plot_x + 4,
        y: plot_y,
    }));
}

#[test]
fn right_click_resets_each_graph_independently_while_right_drag_still_pans() {
    let mut snapshot = snapshot_with_hops(4);
    snapshot.started_unix_ms = 1_000_000;
    snapshot.now_unix_ms = 1_600_000;
    let mut app = UiApp::new(Arc::new(StaticSource { snapshot }), UiOptions::default());
    app.handle(UiEvent::Resize {
        width: 1280,
        height: 820,
    });
    let mut canvas = Canvas::new(1, 1);
    app.draw(&mut canvas);

    let default_span = app.tabs[0].view_span_ms;
    assert_eq!(default_span, SpanPreset::Minute5.span_ms());

    // Zoom in and pan into scrollback on the main graph, and brush a zoom focus window.
    let main_x = app.layout.data.x + app.layout.data.width / 2;
    let main_y = app.layout.data.y + 40;
    assert!(app.handle(UiEvent::Wheel {
        x: main_x,
        y: main_y,
        delta: 1,
    }));
    assert!(app.tabs[0].view_span_ms < default_span);

    // Right-drag on main graph pans into scrollback (must NOT reset on release).
    assert!(app.handle(UiEvent::MouseDown {
        x: main_x,
        y: main_y,
        button: MouseButton::Right,
    }));
    assert!(app.handle(UiEvent::MouseMove {
        x: main_x + 40,
        y: main_y,
    }));
    assert!(app.handle(UiEvent::MouseUp {
        x: main_x + 40,
        y: main_y,
        button: MouseButton::Right,
    }));
    assert!(!app.tabs[0].follow, "right-drag must pan into scrollback");
    assert!(app.tabs[0].view_span_ms < default_span);

    // Brush a focus range so the zoomed graph opens.
    assert!(app.handle(UiEvent::MouseDown {
        x: app.layout.data.x + 60,
        y: main_y,
        button: MouseButton::Left,
    }));
    assert!(app.handle(UiEvent::MouseMove {
        x: app.layout.data.x + 220,
        y: main_y,
    }));
    assert!(app.handle(UiEvent::MouseUp {
        x: app.layout.data.x + 220,
        y: main_y,
        button: MouseButton::Left,
    }));
    app.draw(&mut canvas);
    let brushed = app.tabs[0].zoom_range.expect("zoom range open");
    assert_eq!(app.tabs[0].zoom_anchor_range, Some(brushed));
    assert!(!app.layout.zoom_graph.is_empty());

    // Zoom inside the small graph, then right-click the small graph:
    // restores the dragged focus region without collapsing it and leaves the main graph intact.
    let zoomed_main_span = app.tabs[0].view_span_ms;
    assert!(zoomed_main_span < default_span);
    let zx = app.layout.zoom_data.x + app.layout.zoom_data.width / 2;
    let zy = app.layout.zoom_data.y + app.layout.zoom_data.height / 2;
    assert!(app.handle(UiEvent::Wheel {
        x: zx,
        y: zy,
        delta: 1,
    }));
    assert_ne!(app.tabs[0].zoom_range, Some(brushed));

    assert!(app.handle(UiEvent::MouseDown {
        x: zx,
        y: zy,
        button: MouseButton::Right,
    }));
    assert_eq!(
        app.tabs[0].zoom_range,
        Some(brushed),
        "right-clicking small graph restores the dragged focus region"
    );
    assert!(
        !app.layout.zoom_graph.is_empty(),
        "right-clicking small graph must not collapse the dragged focus region"
    );
    assert_eq!(
        app.tabs[0].view_span_ms, zoomed_main_span,
        "right-clicking small graph must leave main graph intact"
    );
    assert!(!app.tabs[0].follow);

    // Plain right-click on the main graph resets BOTH timeframe/follow AND the dragged focus region.
    let click_x = app.layout.data.x + 100;
    let click_y = app.layout.data.y + 30;
    assert!(app.handle(UiEvent::MouseDown {
        x: click_x,
        y: click_y,
        button: MouseButton::Right,
    }));
    assert!(app.handle(UiEvent::MouseUp {
        x: click_x,
        y: click_y,
        button: MouseButton::Right,
    }));
    assert_eq!(app.tabs[0].view_span_ms, default_span);
    assert!(app.tabs[0].follow);
    assert_eq!(
        app.tabs[0].zoom_range, None,
        "right-clicking big graph clears the dragged focus region"
    );
    assert_eq!(app.tabs[0].zoom_anchor_range, None);
    assert!(app.layout.zoom_graph.is_empty());

    // Zoom main graph again, then right-click the main graph's X-axis strip outside `data`.
    assert!(app.handle(UiEvent::Wheel {
        x: click_x,
        y: click_y,
        delta: 1,
    }));
    assert!(app.tabs[0].view_span_ms < default_span);
    let axis_x = app.layout.graph.x + app.layout.graph.width / 2;
    let axis_y = app.layout.graph.bottom() - 4;
    assert!(!app.layout.in_plot(axis_x, axis_y));
    assert!(app.layout.graph.contains(axis_x, axis_y));
    assert!(app.handle(UiEvent::MouseDown {
        x: axis_x,
        y: axis_y,
        button: MouseButton::Right,
    }));
    assert_eq!(app.tabs[0].view_span_ms, default_span);
    assert!(app.tabs[0].follow);
}
