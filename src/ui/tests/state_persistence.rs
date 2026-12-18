use super::*;
use crate::state::{self, SavedTab};
use crate::ui::canvas::Canvas;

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
    let _state_dir = StateTestDir::new("selection");
    let path = _state_dir.file();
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
    let _state_dir = StateTestDir::new("interval");
    let path = _state_dir.file();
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
    let _state_dir = StateTestDir::new("write");
    let path = _state_dir.file();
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
    let _state_dir = StateTestDir::new("mtr-tabs");
    let path = _state_dir.file();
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
