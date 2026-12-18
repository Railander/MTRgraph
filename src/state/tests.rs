use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::config::{MAX_INTERVAL_MS, MIN_WINDOW_WIDTH};
use crate::ui::MAX_TABS;
use crate::ui::canvas::MAX_DIMENSION;
use crate::ui::font::MAX_FONT_PX;

use super::codec::parse;
use super::*;

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        for _ in 0..100 {
            let serial = NEXT.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "mtrg-state-{label}-{}-{serial}",
                std::process::id()
            ));
            match fs::create_dir(&path) {
                Ok(()) => return Self(path),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => panic!("cannot create test directory: {error}"),
            }
        }
        panic!("cannot find a unique test directory");
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn sample() -> SavedState {
    SavedState {
        theme: ThemeChoice::Light,
        ip_version: IpVersion::V6,
        lang: Lang::PtBr,
        font_px: 18,
        zoom_pct: 125,
        split_x_ratio: 0.35,
        split_y_ratio: 0.65,
        mtr_only: true,
        timeframe_ms: 3_600_000,
        window_width: 1440,
        window_height: 900,
        tabs: vec![
            SavedTab {
                target: "example.com".to_string(),
                selection: SavedSelection::Hop(3),
                interval_ms: Some(2_000),
                mtr_only: Some(true),
                packet_size: Some(128),
                dscp: Some(46),
            },
            SavedTab {
                target: "192.0.2.1".to_string(),
                selection: SavedSelection::Cleared,
                interval_ms: Some(250),
                mtr_only: Some(false),
                packet_size: None,
                dscp: None,
            },
        ],
        active_tab: 1,
    }
}

#[test]
fn round_trip_preserves_settings_and_tabs() {
    let temp = TempDir::new("roundtrip");
    let path = temp.0.join(FILE_NAME);
    save(&path, &sample()).expect("save state");
    let loaded = load(&path).expect("load state");
    assert_eq!(loaded, sample());
}

#[test]
fn missing_file_is_none() {
    let temp = TempDir::new("missing");
    assert!(load(&temp.0.join(FILE_NAME)).is_none());
}

#[test]
fn bad_header_version_or_oversized_file_is_none() {
    let temp = TempDir::new("bad");
    let path = temp.0.join(FILE_NAME);
    fs::write(&path, b"not an mtrg state\n").expect("seed bad header");
    assert!(load(&path).is_none());
    fs::write(&path, b"mtrg-ui-state 99\ntheme=dark\n").expect("seed future version");
    assert!(load(&path).is_none());
    let big = vec![b'x'; MAX_STATE_BYTES as usize + 1];
    fs::write(&path, big).expect("seed oversized state");
    assert!(load(&path).is_none());
}

#[test]
fn invalid_values_fall_back_and_hosts_are_bounded() {
    let text = concat!(
        "mtrg-ui-state 1\n",
        "theme=blue\n",
        "lang=fr\n",
        "font_px=99\n",
        "zoom_pct=0\n",
        "split_x=NaN\n",
        "split_y=0.99\n",
        "mtr_only=maybe\n",
        "timeframe_ms=0\n",
        "window_w=1\n",
        "window_h=999999\n",
        "active_tab=99\n",
        "tab=bad host\n",
        "tab=example.com\n",
        "tab=192.0.2.1\n",
        "tab=third.example\n",
        "tab=fourth.example\n",
        "tab=fifth.example\n",
        "tab=sixth.example\n",
        "tab=seventh.example\n",
        "tab=eighth.example\n",
        "tab=ninth.example\n",
    );
    let state = parse(text).expect("valid header");
    assert_eq!(state.theme, ThemeChoice::default());
    assert_eq!(state.lang, Lang::default());
    assert_eq!(state.font_px, MAX_FONT_PX);
    assert_eq!(state.zoom_pct, MIN_ZOOM_PCT);
    assert_eq!(state.split_x_ratio, DEFAULT_SPLIT);
    assert_eq!(state.split_y_ratio, 0.80);
    assert!(!state.mtr_only);
    assert_eq!(state.timeframe_ms, DEFAULT_TIMEFRAME_MS);
    assert_eq!(state.window_width, MIN_WINDOW_WIDTH);
    assert!(state.window_height <= MAX_DIMENSION);
    assert_eq!(state.tabs.len(), MAX_TABS);
    assert_eq!(state.active_tab, MAX_TABS - 1);
    assert_eq!(state.tabs[0].target, "example.com");
    assert_eq!(state.tabs[0].selection, SavedSelection::Unspecified);
}

#[test]
fn dropping_invalid_tab_adjusts_active_tab_index() {
    let state = parse(concat!(
        "mtrg-ui-state 1\n",
        "active_tab=2\n",
        "tab=bad host\n",
        "tab=first.example\n",
        "tab=second.example\n",
    ))
    .expect("valid header");
    assert_eq!(state.tabs.len(), 2);
    assert_eq!(state.active_tab, 1);
    assert_eq!(state.tabs[state.active_tab].target, "second.example");
}

#[test]
fn save_drops_invalid_hosts_and_caps_tabs() {
    let temp = TempDir::new("normalize");
    let path = temp.0.join(FILE_NAME);
    let mut state = sample();
    state.tabs = (0..12)
        .map(|index| SavedTab {
            target: format!("host{index}.example"),
            selection: SavedSelection::Hop(index),
            interval_ms: Some(1_000 + index as u64),
            mtr_only: Some(index % 2 == 0),
            packet_size: None,
            dscp: None,
        })
        .collect();
    state.tabs.push(SavedTab {
        target: "bad host".to_string(),
        selection: SavedSelection::Cleared,
        interval_ms: Some(500),
        mtr_only: Some(false),
        packet_size: None,
        dscp: None,
    });
    state.tabs[1].interval_ms = Some(MAX_INTERVAL_MS + 1);
    state.active_tab = 10;
    save(&path, &state).expect("save normalized state");
    let loaded = load(&path).expect("load normalized state");
    assert_eq!(loaded.tabs.len(), MAX_TABS);
    assert_eq!(loaded.active_tab, MAX_TABS - 1);
    assert!(!loaded.tabs.iter().any(|tab| tab.target.contains(' ')));
    assert_eq!(loaded.tabs[0].interval_ms, Some(1_000));
    assert_eq!(loaded.tabs[1].interval_ms, None);
    assert_eq!(loaded.tabs[0].mtr_only, Some(true));
    assert_eq!(loaded.tabs[1].mtr_only, Some(false));
}

#[test]
fn save_creates_parent_and_replaces_previous_file() {
    let temp = TempDir::new("replace");
    let path = temp.0.join("nested").join(FILE_NAME);
    let first = sample();
    save(&path, &first).expect("save first state");
    let mut second = first.clone();
    second.theme = ThemeChoice::Dark;
    second.tabs.clear();
    second.active_tab = 0;
    save(&path, &second).expect("replace state");
    assert_eq!(load(&path).expect("load replacement"), second);
    let leftovers: Vec<_> = fs::read_dir(path.parent().expect("parent"))
        .expect("read parent")
        .filter_map(Result::ok)
        .filter(|entry| entry.file_name().to_string_lossy().ends_with(".tmp"))
        .collect();
    assert!(leftovers.is_empty(), "temporary state file was left behind");
}

#[test]
fn tab_selection_supports_explicit_none_and_ignores_bad_values() {
    let state = parse(concat!(
        "mtrg-ui-state 1\n",
        "tab=one.example\n",
        "tab_selected=2\n",
        "tab=two.example\n",
        "tab_selected=none\n",
        "tab=three.example\n",
        "tab_selected=999\n",
        "tab=four.example\n",
        "tab_selected=junk\n",
        "tab_selected=none\n",
        "tab_selected=1\n",
    ))
    .expect("valid header");
    assert_eq!(state.tabs.len(), 4);
    assert_eq!(state.tabs[0].selection, SavedSelection::Hop(2));
    assert_eq!(state.tabs[1].selection, SavedSelection::Cleared);
    assert_eq!(state.tabs[2].selection, SavedSelection::Unspecified);
    assert_eq!(state.tabs[3].selection, SavedSelection::Hop(1));

    let old = parse(concat!(
        "mtrg-ui-state 1\n",
        "tab_selected=1\n",
        "tab=old.example\n",
    ))
    .expect("valid header");
    assert_eq!(old.tabs.len(), 1);
    assert_eq!(old.tabs[0].selection, SavedSelection::Unspecified);

    let damaged = parse(concat!(
        "mtrg-ui-state 1\n",
        "tab=good.example\n",
        "tab=bad host\n",
        "tab_selected=none\n",
    ))
    .expect("valid header");
    assert_eq!(damaged.tabs.len(), 1);
    assert_eq!(damaged.tabs[0].target, "good.example");
    assert_eq!(damaged.tabs[0].selection, SavedSelection::Unspecified);
}

#[test]
fn tab_interval_is_per_tab_and_ignores_invalid_values() {
    let state = parse(concat!(
        "mtrg-ui-state 1\n",
        "tab=one.example\n",
        "tab_interval=250\n",
        "tab=two.example\n",
        "tab_interval=60000\n",
        "tab=three.example\n",
        "tab_interval=99\n",
        "tab=four.example\n",
        "tab_interval=junk\n",
        "tab_interval=5000\n",
        "tab=bad host\n",
        "tab_interval=1000\n",
    ))
    .expect("valid header");
    assert_eq!(state.tabs.len(), 4);
    assert_eq!(state.tabs[0].interval_ms, Some(250));
    assert_eq!(state.tabs[1].interval_ms, None);
    assert_eq!(state.tabs[2].interval_ms, None);
    assert_eq!(state.tabs[3].interval_ms, Some(5_000));
}

#[test]
fn tab_mtr_is_per_tab_and_ignores_bad_values() {
    let state = parse(concat!(
        "mtrg-ui-state 1\n",
        "mtr_only=1\n",
        "tab_mtr=0\n",
        "tab=one.example\n",
        "tab_mtr=0\n",
        "tab=two.example\n",
        "tab_mtr=junk\n",
        "tab=three.example\n",
        "tab_mtr=true\n",
        "tab=bad host\n",
        "tab_mtr=0\n",
    ))
    .expect("valid header");
    assert!(state.mtr_only);
    assert_eq!(state.tabs.len(), 3);
    assert_eq!(state.tabs[0].mtr_only, Some(false));
    assert_eq!(state.tabs[1].mtr_only, None);
    assert_eq!(state.tabs[2].mtr_only, Some(true));
}

#[test]
fn comments_and_unknown_keys_are_ignored() {
    let state = parse(
        "mtrg-ui-state 1\r\n\
         # comment\r\n\
         unknown=value\r\n\
         theme=light\r\n\
         tab=example.com\r\n",
    )
    .expect("valid header");
    assert_eq!(state.theme, ThemeChoice::Light);
    assert_eq!(
        state.tabs,
        vec![SavedTab {
            target: "example.com".to_string(),
            selection: SavedSelection::Unspecified,
            interval_ms: None,
            mtr_only: None,
            packet_size: None,
            dscp: None,
        }]
    );
}
