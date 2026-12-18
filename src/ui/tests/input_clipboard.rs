use super::*;
use crate::ui::canvas::Canvas;
use crate::ui::header::StatusKind;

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
fn host_input_caret_navigation_mid_insert_forward_delete_and_click_to_place() {
    let (factory, _stops) = counting_factory(false);
    let mut app = UiApp::empty(UiOptions::default(), Some(factory));
    app.handle(UiEvent::Resize {
        width: 1280,
        height: 820,
    });

    type_host(&mut app, "abde");
    assert_eq!(app.input, "abde");
    assert_eq!(app.input_cursor, 4);

    // Move left twice and insert 'c' between 'b' and 'd'.
    assert!(app.handle(UiEvent::Key { key: Key::Left }));
    assert!(app.handle(UiEvent::Key { key: Key::Left }));
    assert_eq!(app.input_cursor, 2);
    assert!(app.handle(UiEvent::Key {
        key: Key::Char('c')
    }));
    assert_eq!(app.input, "abcde");
    assert_eq!(app.input_cursor, 3);

    // Forward Delete removes 'd' to the right of the caret.
    assert!(app.handle(UiEvent::Key { key: Key::Delete }));
    assert_eq!(app.input, "abce");
    assert_eq!(app.input_cursor, 3);

    // Home jumps to 0; Delete removes 'a'; End jumps to the tail; Backspace removes 'e'.
    assert!(app.handle(UiEvent::Key { key: Key::Home }));
    assert_eq!(app.input_cursor, 0);
    assert!(app.handle(UiEvent::Key { key: Key::Delete }));
    assert_eq!(app.input, "bce");
    assert_eq!(app.input_cursor, 0);

    assert!(app.handle(UiEvent::Key { key: Key::End }));
    assert_eq!(app.input_cursor, 3);
    assert!(app.handle(UiEvent::Key {
        key: Key::Backspace
    }));
    assert_eq!(app.input, "bc");
    assert_eq!(app.input_cursor, 2);

    // Right at end is a no-op; Left then Right walks back cleanly.
    assert!(!app.handle(UiEvent::Key { key: Key::Right }));
    assert!(app.handle(UiEvent::Key { key: Key::Left }));
    assert_eq!(app.input_cursor, 1);
    assert!(app.handle(UiEvent::Key { key: Key::Right }));
    assert_eq!(app.input_cursor, 2);

    // Clicking inside the launcher input box positions the caret near the click.
    let rect = app.host_input_rect();
    assert!(app.handle(UiEvent::MouseDown {
        x: rect.x + 2,
        y: rect.y + rect.height / 2,
        button: MouseButton::Left,
    }));
    assert_eq!(app.input_cursor, 0);
    assert!(app.handle(UiEvent::MouseDown {
        x: rect.right() - 2,
        y: rect.y + rect.height / 2,
        button: MouseButton::Left,
    }));
    assert_eq!(app.input_cursor, app.input.len());
}

#[test]
fn inline_numeric_inputs_select_all_replace_reclick_and_escape_cancel() {
    let mut snapshot = snapshot_with_hops(2);
    snapshot.interval_ms = 1_000;
    let mut app = UiApp::new(Arc::new(StaticSource { snapshot }), UiOptions::default());
    app.handle(UiEvent::Resize {
        width: 1280,
        height: 820,
    });
    let mut canvas = Canvas::new(1, 1);
    app.draw(&mut canvas);

    // Packet-size pill: click selects all, first digit replaces, re-click preserves, Esc cancels.
    let size_rect = app.layout.header_packet_size_rect(app.font_px);
    assert!(app.handle(UiEvent::MouseDown {
        x: size_rect.x + 4,
        y: size_rect.y + 4,
        button: MouseButton::Left,
    }));
    assert!(app.size_input_active);
    assert!(app.size_input_selected);
    assert!(app.handle(UiEvent::Key {
        key: Key::Char('2')
    }));
    assert_eq!(app.size_input, "2");
    assert!(!app.size_input_selected);
    assert!(app.handle(UiEvent::Key {
        key: Key::Char('5')
    }));
    assert_eq!(app.size_input, "25");

    // Re-clicking an already-active pill keeps the in-progress text instead of wiping it.
    assert!(app.handle(UiEvent::MouseDown {
        x: size_rect.x + 4,
        y: size_rect.y + 4,
        button: MouseButton::Left,
    }));
    assert_eq!(app.size_input, "25");

    // Esc cancels without committing.
    assert!(app.handle(UiEvent::Key { key: Key::Escape }));
    assert!(!app.size_input_active);
    assert_eq!(
        app.tabs[0].effective_packet_size(),
        crate::config::DEFAULT_PACKET_SIZE
    );

    // DSCP pill: select-all replacement + clamping on Enter.
    let dscp_rect = app.layout.header_dscp_rect(app.font_px);
    assert!(app.handle(UiEvent::MouseDown {
        x: dscp_rect.x + 4,
        y: dscp_rect.y + 4,
        button: MouseButton::Left,
    }));
    assert!(app.dscp_input_active);
    assert!(app.dscp_input_selected);
    for ch in ['9', '9'] {
        assert!(app.handle(UiEvent::Key { key: Key::Char(ch) }));
    }
    assert!(app.handle(UiEvent::Key { key: Key::Enter }));
    assert_eq!(app.tabs[0].effective_dscp(), crate::config::MAX_DSCP);

    // Settings font_input: select-all replace, does NOT resize UI mid-typing, commits on Enter.
    let settings_btn = app.tab_bar_geometry().settings;
    assert!(app.handle(UiEvent::MouseDown {
        x: settings_btn.x + 4,
        y: settings_btn.y + 4,
        button: MouseButton::Left,
    }));
    let popover = app.settings_popover();
    let before_font = app.font_px;
    assert!(app.handle(UiEvent::MouseDown {
        x: popover.font_input.x + 4,
        y: popover.font_input.y + 4,
        button: MouseButton::Left,
    }));
    assert!(app.font_input_active);
    assert!(app.font_input_selected);
    assert!(app.handle(UiEvent::Key {
        key: Key::Char('1')
    }));
    assert_eq!(app.font_input, "1");
    assert_eq!(
        app.font_px, before_font,
        "font_px must not jump mid-typing before Enter"
    );
    assert!(app.handle(UiEvent::Key {
        key: Key::Char('8')
    }));
    assert_eq!(app.font_input, "18");
    assert_eq!(app.font_px, before_font);
    assert!(app.handle(UiEvent::Key { key: Key::Enter }));
    assert!(!app.font_input_active);
    assert_eq!(app.font_px, 18);

    // Re-open font_input, type a value, and press Esc: font_px stays 18.
    let popover = app.settings_popover();
    assert!(app.handle(UiEvent::MouseDown {
        x: popover.font_input.x + 4,
        y: popover.font_input.y + 4,
        button: MouseButton::Left,
    }));
    assert!(app.handle(UiEvent::Key {
        key: Key::Char('9')
    }));
    assert!(app.handle(UiEvent::Key { key: Key::Escape }));
    assert!(!app.font_input_active);
    assert_eq!(app.font_px, 18);
}
