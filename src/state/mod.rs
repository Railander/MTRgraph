//! Persisted UI settings and open host tabs (`ui-state.conf`).
//!
//! Contains only interface preferences and open tab targets — never ticks,
//! RTTs, routes, loss, or any other monitored data. Written under the per-user
//! configuration directory (`%APPDATA%\MTRgraph` on Windows, XDG config on
//! Unix); missing or damaged values fall back to defaults.
//!
//! Format (UTF-8, one `key=value` per line, `#` comments):
//!
//! ```text
//! mtrg-ui-state 1
//! theme=dark
//! ip_version=auto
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
//! tab_packet_size=16
//! tab_dscp=0
//! tab_mtr=1
//! ```
//!
//! `tab_selected`, `tab_interval`, `tab_packet_size`, `tab_dscp`, and
//! `tab_mtr` attach to the preceding `tab` line in any order. Omitting any
//! per-tab key falls back to the launch default (or legacy global `mtr_only`).
//! Reads are capped at [`MAX_STATE_BYTES`] and tabs at [`crate::ui::MAX_TABS`].

mod codec;
#[cfg(test)]
mod tests;

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use crate::config::{DEFAULT_WINDOW_HEIGHT, DEFAULT_WINDOW_WIDTH, IpVersion};
use crate::i18n::Lang;
use crate::ui::theme::ThemeChoice;

/// File name inside the per-user configuration directory.
pub const FILE_NAME: &str = "ui-state.conf";

/// Hard cap for a state file read or written by this module.
pub const MAX_STATE_BYTES: u64 = 64 * 1024;

pub(super) const MAGIC: &str = "mtrg-ui-state 1";
pub(super) const MIN_ZOOM_PCT: u32 = 75;
pub(super) const MAX_ZOOM_PCT: u32 = 200;
const DEFAULT_FONT_PX: u32 = 14;
const DEFAULT_ZOOM_PCT: u32 = 100;
pub(super) const DEFAULT_SPLIT: f32 = 0.5;
pub(super) const DEFAULT_TIMEFRAME_MS: u64 = 5 * 60 * 1000;

/// Restored hop-selection state for one tab.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SavedSelection {
    /// No selection line was saved; keep the normal default (usually the target hop).
    #[default]
    Unspecified,
    /// The user explicitly had no hop selected (multi-hop view).
    Cleared,
    /// Zero-based index in the tab's hop list.
    Hop(usize),
}

/// One persisted live tab: its validated target and per-tab display/probe choices.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SavedTab {
    /// Validated hostname or IP address.
    pub target: String,
    /// Restored hop-selection state.
    pub selection: SavedSelection,
    /// Sampling interval in milliseconds (`None` keeps the launch default).
    pub interval_ms: Option<u64>,
    /// ICMP payload size in bytes (`16..=1472`; `None` keeps default).
    pub packet_size: Option<u16>,
    /// 6-bit DSCP code point (`0..=63`; `None` keeps default).
    pub dscp: Option<u8>,
    /// Full-window MTR view state (`None` falls back to legacy global `mtr_only`).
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
    /// Live host tabs, in strip order.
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
    codec::parse(&text)
}

/// Write the state through a temporary file, creating the parent directory
/// when needed.
pub fn save(path: &Path, state: &SavedState) -> io::Result<()> {
    let state = codec::normalize(state.clone());
    let body = codec::encode(&state);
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
    // on Windows, atomically replacing an existing destination without deleting
    // it first. Retry briefly on transient sharing/AV locks.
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
