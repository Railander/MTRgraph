//! Persisted UI settings and open host tabs.
//!
//! The state file is deliberately small and human-readable: it contains only
//! interface preferences and the hostnames/addresses of the tabs that were
//! open. It never contains ticks, RTTs, routes, loss, history records, or any
//! other monitored data. The file is written under the per-user roaming
//! configuration directory (`%APPDATA%\MTRgraph` on Windows), can be deleted at
//! any time, and missing or damaged values fall back to defaults.
//!
//! Format (UTF-8, one `key=value` per line, `#` comments):
//!
//! ```text
//! mtrg-ui-state 1
//! theme=dark
//! lang=en
//! font_px=14
//! zoom_pct=100
//! split_x=0.5000
//! split_y=0.5000
//! mtr_only=0
//! timeframe_ms=300000
//! window_w=1280
//! window_h=820
//! active_tab=0
//! tab=example.com
//! tab_selected=3
//! tab_interval=1000
//! tab_mtr=1
//! tab=192.0.2.1
//! tab_selected=none
//! tab_interval=250
//! tab_mtr=0
//! ```
//!
//! `tab_selected`, `tab_interval`, and `tab_mtr` belong to the preceding `tab`
//! line and may appear in any order. A selection index is a zero-based position
//! in that tab's hop list; `none` means the user explicitly had no hop selected
//! (the multi-hop view). The interval is that tab's sampling cadence in
//! milliseconds, and `tab_mtr` selects that tab's full-window MTR view. Omitting
//! any of these lines uses the normal launch/default value, so older files keep
//! working unchanged; the legacy global `mtr_only` key is the fallback for tabs
//! written before `tab_mtr` existed.
//!
//! The first line is mandatory. Unknown keys, malformed lines, invalid hosts,
//! and out-of-range numbers are ignored. Tabs are capped at
//! [`crate::ui::MAX_TABS`] and reads are capped at [`MAX_STATE_BYTES`], so the
//! file cannot grow without bound even if it is edited or replaced.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use crate::config::{
    DEFAULT_WINDOW_HEIGHT, DEFAULT_WINDOW_WIDTH, IpVersion, MAX_DSCP, MAX_HOPS, MAX_INTERVAL_MS,
    MAX_PACKET_SIZE, MIN_INTERVAL_MS, MIN_PACKET_SIZE, MIN_WINDOW_HEIGHT, MIN_WINDOW_WIDTH,
};
use crate::i18n::Lang;
use crate::ui::canvas::{MAX_DIMENSION, MAX_PIXELS};
use crate::ui::font::{MAX_FONT_PX, MIN_FONT_PX};
use crate::ui::{MAX_TABS, theme::ThemeChoice};

/// File name inside the per-user configuration directory.
pub const FILE_NAME: &str = "ui-state.conf";

/// Hard cap for a state file read or written by this module.
pub const MAX_STATE_BYTES: u64 = 64 * 1024;

const MAGIC: &str = "mtrg-ui-state 1";
const MIN_ZOOM_PCT: u32 = 75;
const MAX_ZOOM_PCT: u32 = 200;
const DEFAULT_FONT_PX: u32 = 14;
const DEFAULT_ZOOM_PCT: u32 = 100;
const DEFAULT_SPLIT: f32 = 0.5;
const DEFAULT_TIMEFRAME_MS: u64 = 5 * 60 * 1000;

/// Restored hop-selection state for one tab.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SavedSelection {
    /// The file had no selection line; keep the normal default (usually the
    /// target hop). This is what older files produce.
    #[default]
    Unspecified,
    /// The user explicitly had no hop selected, so the multi-hop view was
    /// showing.
    Cleared,
    /// Zero-based index in the tab's hop list.
    Hop(usize),
}

/// One persisted live tab: its validated target, optional hop selection, and
/// optional sampling interval.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SavedTab {
    /// Validated hostname or IP address.
    pub target: String,
    /// Restored hop-selection state.
    pub selection: SavedSelection,
    /// That tab's sampling interval in milliseconds; `None` keeps the launch
    /// default (used by files written before per-tab intervals).
    pub interval_ms: Option<u64>,
    /// That tab's ICMP payload size in bytes (`16..=1472`); `None` keeps default.
    pub packet_size: Option<u16>,
    /// That tab's 6-bit DSCP code point (`0..=63`); `None` keeps default.
    pub dscp: Option<u8>,
    /// That tab's full-window MTR view state; `None` falls back to the legacy
    /// global `mtr_only` value.
    pub mtr_only: Option<bool>,
}

/// The persisted part of the UI: preferences plus the open tab targets.
#[derive(Clone, Debug, PartialEq)]
pub struct SavedState {
    /// Dark or light theme.
    pub theme: ThemeChoice,
    /// Preferred IP protocol family (`auto`, `ipv4`, `ipv6`).
    pub ip_version: IpVersion,
    /// Interface language.
    pub lang: Lang,
    /// Font pixel height (`8..=32`).
    pub font_px: u32,
    /// Layout zoom percentage (`75..=200`).
    pub zoom_pct: u32,
    /// Main-graph fraction of the split (`0.20..=0.80`).
    pub split_x_ratio: f32,
    /// Table fraction of the split (`0.20..=0.80`).
    pub split_y_ratio: f32,
    /// Whether the full-window MTR table was active.
    pub mtr_only: bool,
    /// Last integer timeframe, in milliseconds.
    pub timeframe_ms: u64,
    /// Last client-area width in physical pixels.
    pub window_width: u32,
    /// Last client-area height in physical pixels.
    pub window_height: u32,
    /// Live host tabs, in strip order. Replay tabs are never stored.
    pub tabs: Vec<SavedTab>,
    /// Index of the active tab in [`Self::tabs`].
    pub active_tab: usize,
}

impl Default for SavedState {
    fn default() -> Self {
        Self {
            theme: ThemeChoice::default(),
            ip_version: IpVersion::Auto,
            lang: Lang::default(),
            font_px: DEFAULT_FONT_PX,
            zoom_pct: DEFAULT_ZOOM_PCT,
            split_x_ratio: DEFAULT_SPLIT,
            split_y_ratio: DEFAULT_SPLIT,
            mtr_only: false,
            timeframe_ms: DEFAULT_TIMEFRAME_MS,
            window_width: DEFAULT_WINDOW_WIDTH,
            window_height: DEFAULT_WINDOW_HEIGHT,
            tabs: Vec::new(),
            active_tab: 0,
        }
    }
}

/// Load the saved state, or `None` when the file is absent, unreadable,
/// oversized, not UTF-8, or does not start with the expected version marker.
pub fn load(path: &Path) -> Option<SavedState> {
    let pre = fs::metadata(path).ok()?;
    if !pre.is_file() || pre.len() > MAX_STATE_BYTES {
        return None;
    }
    let mut file = File::open(path).ok()?;
    let opened = file.metadata().ok()?;
    if !opened.is_file() || opened.len() > MAX_STATE_BYTES {
        return None;
    }
    let mut bytes = Vec::with_capacity(opened.len() as usize);
    (&mut file)
        .take(MAX_STATE_BYTES.saturating_add(1))
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() as u64 > MAX_STATE_BYTES {
        return None;
    }
    let text = String::from_utf8(bytes).ok()?;
    parse(&text)
}

/// Write the state through a temporary file, creating the parent directory
/// when needed.
///
/// The previous file is not truncated in place: the new contents are complete
/// before the destination is replaced. Hosts that fail the normal CLI
/// validation are dropped rather than written.
pub fn save(path: &Path, state: &SavedState) -> io::Result<()> {
    let state = normalize(state.clone());
    let body = encode(&state);
    if body.len() as u64 > MAX_STATE_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "UI state exceeds the size cap",
        ));
    }
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        fs::create_dir_all(parent)?;
    }
    let (temp, mut file) = create_temp_file(path)?;
    if let Err(error) = file.write_all(body.as_bytes()).and_then(|()| file.flush()) {
        drop(file);
        let _ = fs::remove_file(&temp);
        return Err(error);
    }
    drop(file);
    replace_file(&temp, path)
}

fn create_temp_file(path: &Path) -> io::Result<(PathBuf, File)> {
    for _ in 0..32 {
        let temp = temp_path(path);
        match OpenOptions::new().write(true).create_new(true).open(&temp) {
            Ok(file) => return Ok((temp, file)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "could not allocate a unique temporary state file",
    ))
}

fn normalize(mut state: SavedState) -> SavedState {
    state.font_px = state.font_px.clamp(MIN_FONT_PX, MAX_FONT_PX);
    state.zoom_pct = state.zoom_pct.clamp(MIN_ZOOM_PCT, MAX_ZOOM_PCT);
    state.split_x_ratio = clamp_ratio(state.split_x_ratio);
    state.split_y_ratio = clamp_ratio(state.split_y_ratio);
    if state.timeframe_ms == 0 {
        state.timeframe_ms = DEFAULT_TIMEFRAME_MS;
    }
    state.window_width = state.window_width.clamp(MIN_WINDOW_WIDTH, MAX_DIMENSION);
    let max_height = u32::try_from(MAX_PIXELS / state.window_width.max(1) as usize)
        .unwrap_or(MAX_DIMENSION)
        .max(MIN_WINDOW_HEIGHT);
    state.window_height = state
        .window_height
        .clamp(MIN_WINDOW_HEIGHT, MAX_DIMENSION.min(max_height));
    let mut tabs = Vec::with_capacity(state.tabs.len().min(MAX_TABS));
    for tab in state.tabs {
        let host = tab.target.trim();
        if tabs.len() >= MAX_TABS {
            break;
        }
        if crate::cli::validate_target(host).is_ok() {
            let selection = match tab.selection {
                SavedSelection::Hop(index) if index < MAX_HOPS => SavedSelection::Hop(index),
                SavedSelection::Hop(_) => SavedSelection::Unspecified,
                other => other,
            };
            let interval_ms = tab
                .interval_ms
                .filter(|ms| (MIN_INTERVAL_MS..=MAX_INTERVAL_MS).contains(ms));
            let packet_size = tab
                .packet_size
                .filter(|sz| (MIN_PACKET_SIZE..=MAX_PACKET_SIZE).contains(sz));
            let dscp = tab.dscp.filter(|d| *d <= MAX_DSCP);
            tabs.push(SavedTab {
                target: host.to_string(),
                selection,
                interval_ms,
                packet_size,
                dscp,
                mtr_only: tab.mtr_only,
            });
        }
    }
    state.active_tab = if tabs.is_empty() {
        0
    } else {
        state.active_tab.min(tabs.len() - 1)
    };
    state.tabs = tabs;
    state
}

fn clamp_ratio(value: f32) -> f32 {
    if value.is_finite() {
        value.clamp(0.20, 0.80)
    } else {
        DEFAULT_SPLIT
    }
}

fn parse(text: &str) -> Option<SavedState> {
    let mut lines = text.lines();
    if lines.next().map(str::trim_end) != Some(MAGIC) {
        return None;
    }
    let mut state = SavedState::default();
    let mut tabs = Vec::new();
    // Whether the most recent `tab` line was accepted, so a `tab_selected`
    // line after a rejected host cannot attach to an earlier tab.
    let mut last_tab_ok = false;
    for line in lines {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim();
        let value = value.trim();
        match key {
            "theme" => {
                if let Some(theme) = ThemeChoice::parse(value) {
                    state.theme = theme;
                }
            }
            "ip_version" => {
                if let Some(ip_version) = IpVersion::parse(value) {
                    state.ip_version = ip_version;
                }
            }
            "lang" => {
                if let Some(lang) = Lang::parse(value) {
                    state.lang = lang;
                }
            }
            "font_px" => {
                if let Ok(parsed) = value.parse::<u32>() {
                    state.font_px = parsed.clamp(MIN_FONT_PX, MAX_FONT_PX);
                }
            }
            "zoom_pct" => {
                if let Ok(parsed) = value.parse::<u32>() {
                    state.zoom_pct = parsed.clamp(MIN_ZOOM_PCT, MAX_ZOOM_PCT);
                }
            }
            "split_x" => {
                if let Ok(parsed) = value.parse::<f32>() {
                    if parsed.is_finite() {
                        state.split_x_ratio = clamp_ratio(parsed);
                    }
                }
            }
            "split_y" => {
                if let Ok(parsed) = value.parse::<f32>() {
                    if parsed.is_finite() {
                        state.split_y_ratio = clamp_ratio(parsed);
                    }
                }
            }
            "mtr_only" => {
                if let Some(parsed) = parse_bool(value) {
                    state.mtr_only = parsed;
                }
            }
            "timeframe_ms" => {
                if let Ok(parsed) = value.parse::<u64>() {
                    if parsed > 0 {
                        state.timeframe_ms = parsed;
                    }
                }
            }
            "window_w" => {
                if let Ok(parsed) = value.parse::<u32>() {
                    state.window_width = parsed;
                }
            }
            "window_h" => {
                if let Ok(parsed) = value.parse::<u32>() {
                    state.window_height = parsed;
                }
            }
            "active_tab" => {
                if let Ok(parsed) = value.parse::<usize>() {
                    state.active_tab = parsed;
                }
            }
            "tab" => {
                last_tab_ok = tabs.len() < MAX_TABS && crate::cli::validate_target(value).is_ok();
                if last_tab_ok {
                    tabs.push(SavedTab {
                        target: value.to_string(),
                        selection: SavedSelection::Unspecified,
                        interval_ms: None,
                        packet_size: None,
                        dscp: None,
                        mtr_only: None,
                    });
                }
            }
            "tab_selected" if last_tab_ok => {
                let selection = match value.to_ascii_lowercase().as_str() {
                    "none" => Some(SavedSelection::Cleared),
                    _ => value
                        .parse::<usize>()
                        .ok()
                        .filter(|index| *index < MAX_HOPS)
                        .map(SavedSelection::Hop),
                };
                if let (Some(selection), Some(tab)) = (selection, tabs.last_mut()) {
                    tab.selection = selection;
                }
            }
            "tab_interval" if last_tab_ok => {
                if let Ok(interval_ms) = value.parse::<u64>() {
                    if (MIN_INTERVAL_MS..=MAX_INTERVAL_MS).contains(&interval_ms) {
                        if let Some(tab) = tabs.last_mut() {
                            tab.interval_ms = Some(interval_ms);
                        }
                    }
                }
            }
            "tab_packet_size" if last_tab_ok => {
                if let Ok(packet_size) = value.parse::<u16>() {
                    if (MIN_PACKET_SIZE..=MAX_PACKET_SIZE).contains(&packet_size) {
                        if let Some(tab) = tabs.last_mut() {
                            tab.packet_size = Some(packet_size);
                        }
                    }
                }
            }
            "tab_dscp" if last_tab_ok => {
                if let Ok(dscp) = value.parse::<u8>() {
                    if dscp <= MAX_DSCP {
                        if let Some(tab) = tabs.last_mut() {
                            tab.dscp = Some(dscp);
                        }
                    }
                }
            }
            "tab_mtr" if last_tab_ok => {
                if let Some(parsed) = parse_bool(value) {
                    if let Some(tab) = tabs.last_mut() {
                        tab.mtr_only = Some(parsed);
                    }
                }
            }
            _ => {}
        }
    }
    state.tabs = tabs;
    Some(normalize(state))
}

fn parse_bool(value: &str) -> Option<bool> {
    match value.to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Some(true),
        "0" | "false" | "no" | "off" => Some(false),
        _ => None,
    }
}

fn encode(state: &SavedState) -> String {
    let mut out = String::with_capacity(256 + state.tabs.len() * 32);
    out.push_str(MAGIC);
    out.push('\n');
    out.push_str("# UI settings and open host tabs only; no monitoring data.\n");
    out.push_str("theme=");
    out.push_str(state.theme.as_str());
    out.push('\n');
    out.push_str("ip_version=");
    out.push_str(state.ip_version.as_str());
    out.push('\n');
    out.push_str("lang=");
    out.push_str(state.lang.as_str());
    out.push('\n');
    out.push_str("font_px=");
    out.push_str(&state.font_px.to_string());
    out.push('\n');
    out.push_str("zoom_pct=");
    out.push_str(&state.zoom_pct.to_string());
    out.push('\n');
    out.push_str("split_x=");
    out.push_str(&format!("{:.4}", state.split_x_ratio));
    out.push('\n');
    out.push_str("split_y=");
    out.push_str(&format!("{:.4}", state.split_y_ratio));
    out.push('\n');
    out.push_str("mtr_only=");
    out.push_str(if state.mtr_only { "1\n" } else { "0\n" });
    out.push_str("timeframe_ms=");
    out.push_str(&state.timeframe_ms.to_string());
    out.push('\n');
    out.push_str("window_w=");
    out.push_str(&state.window_width.to_string());
    out.push('\n');
    out.push_str("window_h=");
    out.push_str(&state.window_height.to_string());
    out.push('\n');
    out.push_str("active_tab=");
    out.push_str(&state.active_tab.to_string());
    out.push('\n');
    for tab in &state.tabs {
        out.push_str("tab=");
        out.push_str(&tab.target);
        out.push('\n');
        match tab.selection {
            SavedSelection::Unspecified => {}
            SavedSelection::Cleared => out.push_str("tab_selected=none\n"),
            SavedSelection::Hop(index) => {
                out.push_str("tab_selected=");
                out.push_str(&index.to_string());
                out.push('\n');
            }
        }
        if let Some(interval_ms) = tab.interval_ms {
            out.push_str("tab_interval=");
            out.push_str(&interval_ms.to_string());
            out.push('\n');
        }
        if let Some(packet_size) = tab.packet_size {
            out.push_str("tab_packet_size=");
            out.push_str(&packet_size.to_string());
            out.push('\n');
        }
        if let Some(dscp) = tab.dscp {
            out.push_str("tab_dscp=");
            out.push_str(&dscp.to_string());
            out.push('\n');
        }
        if let Some(mtr_only) = tab.mtr_only {
            out.push_str("tab_mtr=");
            out.push_str(if mtr_only { "1\n" } else { "0\n" });
        }
    }
    out
}

fn temp_path(path: &Path) -> PathBuf {
    use std::sync::atomic::{AtomicU64, Ordering};

    static SEQ: AtomicU64 = AtomicU64::new(0);
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(FILE_NAME);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    parent.join(format!(".{name}.{}.{seq}.tmp", std::process::id()))
}

#[cfg(not(windows))]
fn replace_file(temp: &Path, path: &Path) -> io::Result<()> {
    match fs::rename(temp, path) {
        Ok(()) => Ok(()),
        Err(error) => {
            let _ = fs::remove_file(temp);
            Err(error)
        }
    }
}

#[cfg(windows)]
fn replace_file(temp: &Path, path: &Path) -> io::Result<()> {
    // Rust's `std::fs::rename` calls `MoveFileExW(..., MOVEFILE_REPLACE_EXISTING)`
    // on Windows, which atomically replaces an existing destination without
    // deleting it first. Retry briefly on transient sharing/AV locks and never
    // delete `path` on failure so a good previous copy is preserved.
    let mut last_error = None;
    for attempt in 0..4 {
        match fs::rename(temp, path) {
            Ok(()) => return Ok(()),
            Err(error) if error.kind() == io::ErrorKind::PermissionDenied && attempt < 3 => {
                last_error = Some(error);
                std::thread::sleep(std::time::Duration::from_millis(10 * (attempt + 1)));
            }
            Err(error) => {
                last_error = Some(error);
                break;
            }
        }
    }
    let _ = fs::remove_file(temp);
    Err(last_error.unwrap_or_else(|| io::Error::other("rename failed")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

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
        // Out-of-range and malformed values leave the tab's previous state.
        assert_eq!(state.tabs[2].selection, SavedSelection::Unspecified);
        // Repeated lines attach to the latest tab; the last valid one wins.
        assert_eq!(state.tabs[3].selection, SavedSelection::Hop(1));

        // A selection before any tab is ignored, and an old file without the
        // key keeps the normal default.
        let old = parse(concat!(
            "mtrg-ui-state 1\n",
            "tab_selected=1\n",
            "tab=old.example\n",
        ))
        .expect("valid header");
        assert_eq!(old.tabs.len(), 1);
        assert_eq!(old.tabs[0].selection, SavedSelection::Unspecified);

        // A rejected host does not let its selection leak onto an earlier tab.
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
        // Values outside the supported 100..=10000 ms range are ignored.
        assert_eq!(state.tabs[1].interval_ms, None);
        assert_eq!(state.tabs[2].interval_ms, None);
        // Repeated valid lines win; a rejected host cannot absorb its interval.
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
        // A malformed line keeps the fallback, not the previous tab's value.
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
}
