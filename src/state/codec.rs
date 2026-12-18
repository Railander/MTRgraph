//! Key/value codec and normalization for `ui-state.conf`.

use std::fmt::Write as _;

use crate::config::{
    IpVersion, MAX_DSCP, MAX_HOPS, MAX_INTERVAL_MS, MAX_PACKET_SIZE, MIN_INTERVAL_MS,
    MIN_PACKET_SIZE, MIN_WINDOW_HEIGHT, MIN_WINDOW_WIDTH,
};
use crate::i18n::Lang;
use crate::ui::canvas::{MAX_DIMENSION, MAX_PIXELS};
use crate::ui::font::{MAX_FONT_PX, MIN_FONT_PX};
use crate::ui::{MAX_TABS, theme::ThemeChoice};

use super::{
    DEFAULT_SPLIT, DEFAULT_TIMEFRAME_MS, MAGIC, MAX_ZOOM_PCT, MIN_ZOOM_PCT, SavedSelection,
    SavedState, SavedTab,
};

pub(super) fn normalize(mut state: SavedState) -> SavedState {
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

    let original_active = state.active_tab;
    let mut active_shift = 0usize;
    let mut tabs = Vec::with_capacity(state.tabs.len().min(MAX_TABS));
    for (orig_index, tab) in state.tabs.into_iter().enumerate() {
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
        } else if orig_index < original_active {
            active_shift += 1;
        }
    }
    state.active_tab = if tabs.is_empty() {
        0
    } else {
        original_active
            .saturating_sub(active_shift)
            .min(tabs.len() - 1)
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

pub(super) fn parse(text: &str) -> Option<SavedState> {
    let mut lines = text.lines();
    if lines.next().map(str::trim_end) != Some(MAGIC) {
        return None;
    }
    let mut state = SavedState::default();
    let mut tabs = Vec::new();
    let mut raw_tab_index = 0usize;
    let mut dropped_indices = Vec::new();
    // Whether the most recent `tab` line was accepted, so a `tab_*` line after
    // a rejected host cannot attach to an earlier tab.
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
                } else {
                    dropped_indices.push(raw_tab_index);
                }
                raw_tab_index += 1;
            }
            "tab_selected" if last_tab_ok => {
                let selection = if value.eq_ignore_ascii_case("none") {
                    Some(SavedSelection::Cleared)
                } else {
                    value
                        .parse::<usize>()
                        .ok()
                        .filter(|index| *index < MAX_HOPS)
                        .map(SavedSelection::Hop)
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

    let shift = dropped_indices
        .iter()
        .filter(|&&idx| idx < state.active_tab)
        .count();
    state.active_tab = state.active_tab.saturating_sub(shift);
    state.tabs = tabs;
    Some(normalize(state))
}

fn parse_bool(value: &str) -> Option<bool> {
    if value == "1"
        || value.eq_ignore_ascii_case("true")
        || value.eq_ignore_ascii_case("yes")
        || value.eq_ignore_ascii_case("on")
    {
        Some(true)
    } else if value == "0"
        || value.eq_ignore_ascii_case("false")
        || value.eq_ignore_ascii_case("no")
        || value.eq_ignore_ascii_case("off")
    {
        Some(false)
    } else {
        None
    }
}

pub(super) fn encode(state: &SavedState) -> String {
    let mut out = String::with_capacity(288 + state.tabs.len() * 64);
    let _ = writeln!(out, "{MAGIC}");
    out.push_str("# UI settings and open host tabs only; no monitoring data.\n");
    let _ = writeln!(out, "theme={}", state.theme.as_str());
    let _ = writeln!(out, "ip_version={}", state.ip_version.as_str());
    let _ = writeln!(out, "lang={}", state.lang.as_str());
    let _ = writeln!(out, "font_px={}", state.font_px);
    let _ = writeln!(out, "zoom_pct={}", state.zoom_pct);
    let _ = writeln!(out, "split_x={:.4}", state.split_x_ratio);
    let _ = writeln!(out, "split_y={:.4}", state.split_y_ratio);
    let _ = writeln!(out, "mtr_only={}", u8::from(state.mtr_only));
    let _ = writeln!(out, "timeframe_ms={}", state.timeframe_ms);
    let _ = writeln!(out, "window_w={}", state.window_width);
    let _ = writeln!(out, "window_h={}", state.window_height);
    let _ = writeln!(out, "active_tab={}", state.active_tab);
    for tab in &state.tabs {
        let _ = writeln!(out, "tab={}", tab.target);
        match tab.selection {
            SavedSelection::Unspecified => {}
            SavedSelection::Cleared => out.push_str("tab_selected=none\n"),
            SavedSelection::Hop(index) => {
                let _ = writeln!(out, "tab_selected={index}");
            }
        }
        if let Some(interval_ms) = tab.interval_ms {
            let _ = writeln!(out, "tab_interval={interval_ms}");
        }
        if let Some(packet_size) = tab.packet_size {
            let _ = writeln!(out, "tab_packet_size={packet_size}");
        }
        if let Some(dscp) = tab.dscp {
            let _ = writeln!(out, "tab_dscp={dscp}");
        }
        if let Some(mtr_only) = tab.mtr_only {
            let _ = writeln!(out, "tab_mtr={}", u8::from(mtr_only));
        }
    }
    out
}
