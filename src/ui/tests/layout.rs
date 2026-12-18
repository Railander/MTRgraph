use super::*;
use crate::ui::canvas::{Canvas, MAX_DIMENSION, MAX_PIXELS};
use crate::ui::header::{CONTROL_COUNT, Control};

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
    assert!(
        !scaled
            .layout
            .header_interval_text_rect(scaled.font_px)
            .is_empty()
    );
    assert!(
        !scaled
            .layout
            .header_interval_up_rect(scaled.font_px)
            .is_empty()
    );
    assert!(
        !scaled
            .layout
            .header_interval_down_rect(scaled.font_px)
            .is_empty()
    );
    assert!(input.width >= 100);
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
