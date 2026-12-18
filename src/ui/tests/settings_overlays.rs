use super::*;
use crate::state::{self, SavedTab};
use crate::ui::canvas::Canvas;
use crate::ui::header::StatusKind;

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
    let _state_dir = StateTestDir::new("reset-defaults");
    let path = _state_dir.file();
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

#[test]
fn settings_dropdowns_sync_hover_and_confirm_with_space() {
    let mut app = UiApp::new(
        Arc::new(StaticSource {
            snapshot: snapshot_with_hops(2),
        }),
        UiOptions {
            lang: Lang::En,
            ..UiOptions::default()
        },
    );
    app.handle(UiEvent::Resize {
        width: 1280,
        height: 820,
    });
    let settings_btn = app.tab_bar_geometry().settings;
    assert!(app.handle(UiEvent::MouseDown {
        x: settings_btn.x + 4,
        y: settings_btn.y + 4,
        button: MouseButton::Left,
    }));
    assert!(app.settings_open);

    // Open IP dropdown, hover IPv4 (index 1), confirm with Space.
    let popover = app.settings_popover();
    assert!(app.handle(UiEvent::MouseDown {
        x: popover.ip_version_button.x + 6,
        y: popover.ip_version_button.y + 6,
        button: MouseButton::Left,
    }));
    assert!(app.ip_menu_open);
    let opt1 = popover.ip_version_options[1];
    assert!(app.handle(UiEvent::MouseMove {
        x: opt1.x + 6,
        y: opt1.y + 6,
    }));
    assert_eq!(app.ip_menu_index, 1);
    assert!(app.handle(UiEvent::Key { key: Key::Space }));
    assert!(!app.ip_menu_open);
    assert_eq!(app.ip_version, crate::config::IpVersion::V4);

    // Open Language dropdown, hover PT-BR (index 1), confirm with Space.
    let popover = app.settings_popover();
    assert!(app.handle(UiEvent::MouseDown {
        x: popover.language_button.x + 6,
        y: popover.language_button.y + 6,
        button: MouseButton::Left,
    }));
    assert!(app.language_menu_open);
    let lang1 = popover.language_options[1];
    assert!(app.handle(UiEvent::MouseMove {
        x: lang1.x + 6,
        y: lang1.y + 6,
    }));
    assert_eq!(app.language_menu_index, 1);
    assert!(app.handle(UiEvent::Key { key: Key::Space }));
    assert!(!app.language_menu_open);
    assert_eq!(app.lang, Lang::PtBr);
}
