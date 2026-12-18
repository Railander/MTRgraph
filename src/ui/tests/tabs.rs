use super::*;
use crate::state;
use crate::ui::canvas::Rect;
use crate::ui::header::Control;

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
    let _state_dir = StateTestDir::new("tab-order");
    let path = _state_dir.file();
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
fn middle_click_closes_hovered_tab() {
    let mut app = UiApp::with_sources(
        vec![
            source("one.example"),
            source("two.example"),
            source("three.example"),
        ],
        UiOptions::default(),
        None,
    );
    app.handle(UiEvent::Resize {
        width: 1280,
        height: 820,
    });
    assert_eq!(
        tab_targets(&app),
        ["one.example", "two.example", "three.example"]
    );
    assert_eq!(app.active, Some(0));

    // Middle-click tab 1 (inactive): closes it without changing active tab.
    let tab1 = app.tab_bar_geometry().tabs[1];
    assert!(app.handle(UiEvent::MouseDown {
        x: tab1.x + tab1.width / 2,
        y: tab1.y + tab1.height / 2,
        button: MouseButton::Middle,
    }));
    assert_eq!(tab_targets(&app), ["one.example", "three.example"]);
    assert_eq!(app.active, Some(0));

    // Middle-click active tab 0: switches to the remaining neighbour.
    let tab0 = app.tab_bar_geometry().tabs[0];
    assert!(app.handle(UiEvent::MouseDown {
        x: tab0.x + tab0.width / 2,
        y: tab0.y + tab0.height / 2,
        button: MouseButton::Middle,
    }));
    assert_eq!(tab_targets(&app), ["three.example"]);
    assert_eq!(app.active, Some(0));
}
