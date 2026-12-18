//! Per-tab monitor state, view caches, focus stats cache, and time-window helpers.

use std::sync::Arc;

use crate::config::{MAX_DSCP, MAX_PACKET_SIZE, MIN_PACKET_SIZE};
use crate::i18n::{self, Lang};
use crate::model::{MonitorSource, RunState, Snapshot, ViewData, WindowHopStats};
use crate::state::SavedSelection;
use crate::timefmt::{MS_PER_HOUR, MS_PER_MINUTE};
use crate::ui::layout::{Layout, hop_visible_count};
use crate::ui::table;
use crate::ui::{MIN_SPAN_MS, MIN_ZOOM_SPAN_MS, SpanPreset};

/// Longest span still aggregated on every tick.
pub(crate) const VIEW_SNAP_MIN_SPAN_MS: u64 = MS_PER_HOUR;

pub(crate) struct ViewKey {
    pub(crate) generation: u64,
    pub(crate) t0_ms: u64,
    pub(crate) t1_ms: u64,
    pub(crate) width: u32,
    pub(crate) hop_count: usize,
}

impl ViewKey {
    pub(crate) fn matches(&self, other: &Self) -> bool {
        self.generation == other.generation
            && self.t0_ms == other.t0_ms
            && self.t1_ms == other.t1_ms
            && self.width == other.width
            && self.hop_count == other.hop_count
    }
}

pub(crate) struct ViewCache {
    pub(crate) key: ViewKey,
    pub(crate) data: ViewData,
    /// Coarse minute counter used to re-check eviction for frozen windows.
    pub(crate) eviction_check: u64,
}

pub(crate) struct FocusStatsCache {
    pub(crate) generation: u64,
    pub(crate) t0_ms: u64,
    pub(crate) t1_ms: u64,
    pub(crate) eviction_check: u64,
    pub(crate) stats: Vec<WindowHopStats>,
}

/// Per-tab monitor source plus that tab's own snapshot, view window, and
/// scroll state. Switching tabs never transfers view state between hosts.
pub(crate) struct Tab {
    pub(crate) source: Arc<dyn MonitorSource>,
    pub(crate) name: String,
    pub(crate) snapshot: Snapshot,
    pub(crate) last_generation: u64,
    pub(crate) view_cache: Option<ViewCache>,
    pub(crate) zoom_view_cache: Option<ViewCache>,
    pub(crate) focus_stats_cache: Option<FocusStatsCache>,
    pub(crate) table_cols_cache: table::TableColsCache,
    pub(crate) view_end_ms: u64,
    pub(crate) view_span_ms: u64,
    pub(crate) zoom_range: Option<(u64, u64)>,
    pub(crate) zoom_anchor_range: Option<(u64, u64)>,
    pub(crate) zoom_span_ms: Option<u64>,
    pub(crate) follow: bool,
    pub(crate) selected_preset: Option<SpanPreset>,
    pub(crate) last_preset: SpanPreset,
    pub(crate) interval_request: Option<u64>,
    pub(crate) packet_size_request: Option<u16>,
    pub(crate) dscp_request: Option<u8>,
    pub(crate) hop_offset: usize,
    pub(crate) table_offset: usize,
    pub(crate) selected_row: Option<usize>,
    pub(crate) selected_hop: Option<usize>,
    pub(crate) auto_select_last: bool,
    pub(crate) mtr_only: bool,
    pub(crate) pending_selection: Option<SavedSelection>,
    pub(crate) paused_override: Option<bool>,
}

impl Tab {
    pub(crate) fn new(source: Arc<dyn MonitorSource>, timeframe_ms: u64) -> Self {
        let last_generation = source.generation();
        let snapshot = source.snapshot();
        let now = snapshot.now_unix_ms;
        let started_ms = snapshot.started_unix_ms;
        let end = clamp_end(&snapshot, now.max(started_ms));
        let selected_hop = default_selected_hop(&snapshot);
        let preset = SpanPreset::from_span(timeframe_ms).unwrap_or(SpanPreset::Minute5);
        Self {
            name: tab_name(&snapshot),
            source,
            snapshot,
            last_generation,
            view_cache: None,
            zoom_view_cache: None,
            focus_stats_cache: None,
            table_cols_cache: table::TableColsCache::default(),
            view_end_ms: end,
            view_span_ms: preset.span_ms(),
            zoom_range: None,
            zoom_anchor_range: None,
            zoom_span_ms: None,
            follow: true,
            selected_preset: Some(preset),
            last_preset: preset,
            interval_request: None,
            packet_size_request: None,
            dscp_request: None,
            hop_offset: 0,
            table_offset: 0,
            selected_row: selected_hop,
            selected_hop,
            auto_select_last: true,
            mtr_only: false,
            pending_selection: None,
            paused_override: None,
        }
    }

    pub(crate) fn apply_saved_selection(&mut self, selection: SavedSelection) {
        match selection {
            SavedSelection::Unspecified => {}
            SavedSelection::Cleared => {
                self.auto_select_last = false;
                self.selected_hop = None;
                self.selected_row = None;
                self.pending_selection = None;
            }
            SavedSelection::Hop(index) => {
                self.auto_select_last = false;
                if self.snapshot.hops.is_empty() {
                    self.selected_hop = None;
                    self.selected_row = None;
                    self.pending_selection = Some(selection);
                } else {
                    let index = index.min(self.snapshot.hops.len() - 1);
                    self.selected_hop = Some(index);
                    self.selected_row = Some(index);
                    self.pending_selection = None;
                }
            }
        }
    }

    /// Whole elapsed seconds displayed in this tab's strip timer.
    pub(crate) fn elapsed_secs(&self) -> u64 {
        self.snapshot
            .now_unix_ms
            .saturating_sub(self.snapshot.started_unix_ms)
            / 1000
    }

    pub(crate) fn refresh(&mut self, layout: &Layout) {
        self.last_generation = self.source.generation();
        self.snapshot = self.source.snapshot();
        if let Some(selection) = self.pending_selection {
            self.apply_saved_selection(selection);
        }
        self.sync_interval_request();
        if let Some(desired) = self.paused_override {
            if (self.snapshot.state == RunState::Paused) == desired {
                self.paused_override = None;
            }
        }
        if self.follow {
            self.view_end_ms = clamp_end(&self.snapshot, self.snapshot.now_unix_ms);
        } else {
            self.view_end_ms = clamp_end(&self.snapshot, self.view_end_ms);
        }
        if self
            .selected_row
            .is_some_and(|row| row >= self.snapshot.hops.len())
        {
            self.selected_row = None;
        }
        self.sync_selected_hop();
        clamp_tab_scroll(self, layout);
    }

    pub(crate) fn sync_interval_request(&mut self) {
        if self.interval_request == Some(self.snapshot.interval_ms) {
            self.interval_request = None;
        }
        if self.packet_size_request == Some(self.snapshot.packet_size) {
            self.packet_size_request = None;
        }
        if self.dscp_request == Some(self.snapshot.dscp) {
            self.dscp_request = None;
        }
    }

    pub(crate) fn effective_packet_size(&self) -> u16 {
        self.packet_size_request
            .unwrap_or(self.snapshot.packet_size)
            .clamp(MIN_PACKET_SIZE, MAX_PACKET_SIZE)
    }

    pub(crate) fn effective_dscp(&self) -> u8 {
        self.dscp_request
            .unwrap_or(self.snapshot.dscp)
            .min(MAX_DSCP)
    }

    pub(crate) fn invalidate_views(&mut self) {
        self.view_cache = None;
        self.zoom_view_cache = None;
    }

    pub(crate) fn set_timeframe(&mut self, preset: SpanPreset) {
        self.invalidate_views();
        self.last_preset = preset;
        self.view_span_ms = preset.span_ms();
        self.selected_preset = Some(preset);
        self.follow = true;
        self.view_end_ms = clamp_end(&self.snapshot, self.snapshot.now_unix_ms);
        let t1 = self.view_end_ms;
        let t0 = t1.saturating_sub(self.view_span_ms);
        let clamp_range = |(zt0, zt1): (u64, u64)| -> Option<(u64, u64)> {
            if zt1 <= t0 || zt0 >= t1 {
                return None;
            }
            let clamped_t0 = zt0.max(t0);
            let clamped_t1 = zt1.min(t1);
            (clamped_t1.saturating_sub(clamped_t0) >= MIN_ZOOM_SPAN_MS)
                .then_some((clamped_t0, clamped_t1))
        };
        self.zoom_range = self.zoom_range.and_then(clamp_range);
        self.zoom_anchor_range = if self.zoom_range.is_some() {
            self.zoom_anchor_range
                .and_then(clamp_range)
                .or(self.zoom_range)
        } else {
            None
        };
    }

    pub(crate) fn sync_selected_hop(&mut self) {
        if self.auto_select_last {
            self.selected_hop = default_selected_hop(&self.snapshot);
        } else if self
            .selected_hop
            .is_some_and(|idx| idx >= self.snapshot.hops.len())
        {
            self.selected_hop = None;
        }
        self.selected_row = self.selected_hop;
    }

    pub(crate) fn effective_zoom_range(&self) -> (u64, u64) {
        if let Some((zt0, zt1)) = self.zoom_range {
            if zt1 > zt0 {
                return (zt0, zt1);
            }
        }
        let main_t1 = self.view_end_ms;
        let main_span = self.view_span_ms.max(MIN_SPAN_MS);
        let default_zoom_span = (main_span / 5).clamp(10_000, MS_PER_MINUTE);
        let span = self
            .zoom_span_ms
            .unwrap_or(default_zoom_span)
            .clamp(MIN_ZOOM_SPAN_MS, main_span.max(MIN_ZOOM_SPAN_MS));
        let zt0 = main_t1.saturating_sub(span);
        (zt0, main_t1.max(zt0.saturating_add(1)))
    }
}

pub(crate) fn default_selected_hop(snapshot: &Snapshot) -> Option<usize> {
    snapshot
        .target_index()
        .or_else(|| snapshot.hops.len().checked_sub(1))
}

/// Clamp a tab's band/table offsets after a resize or snapshot change.
pub(crate) fn clamp_tab_scroll(tab: &mut Tab, layout: &Layout) {
    let n = tab.snapshot.hops.len();
    let visible = hop_visible_count(layout, n).max(1);
    tab.hop_offset = tab.hop_offset.min(n.saturating_sub(visible));
    let rows = table::table_visible_rows(layout).max(1);
    let display_rows = table::table_row_count(layout, &tab.snapshot);
    tab.table_offset = tab.table_offset.min(display_rows.saturating_sub(rows));
}

/// Clamp a zoom window to the visible main-graph window while preserving `span`.
pub(crate) fn clamp_zoom_to_view(tab: &Tab, span: u64, end: u64) -> (u64, u64) {
    let max_end = tab
        .view_end_ms
        .min(tab.snapshot.now_unix_ms)
        .max(tab.snapshot.started_unix_ms);
    let min_start = tab.view_end_ms.saturating_sub(tab.view_span_ms);
    let max_span = max_end.saturating_sub(min_start);
    let span = span.min(max_span).max(MIN_ZOOM_SPAN_MS.min(max_span));
    let min_end = min_start.saturating_add(span).min(max_end);
    let t1 = clamp_end(&tab.snapshot, end).clamp(min_end, max_end);
    let t0 = t1.saturating_sub(span).max(min_start);
    (t0, t1)
}

/// Set a tab's manual view end, resuming follow at the live edge.
pub(crate) fn set_tab_end(tab: &mut Tab, end: u64) {
    let clamped = clamp_end(&tab.snapshot, end);
    tab.view_end_ms = clamped;
    tab.follow = clamped >= tab.snapshot.now_unix_ms;
    if tab.follow {
        tab.view_end_ms = clamp_end(&tab.snapshot, tab.snapshot.now_unix_ms);
    }
}

/// A bounded, control-free tab label derived from the monitor target.
pub(crate) fn tab_name(snapshot: &Snapshot) -> String {
    const MAX_CHARS: usize = 80;
    let mut name = String::with_capacity(snapshot.target.len().min(MAX_CHARS));
    let mut count = 0_usize;
    for character in snapshot.target.chars() {
        if character.is_control() {
            continue;
        }
        if count >= MAX_CHARS {
            break;
        }
        name.push(character);
        count += 1;
    }
    let trimmed = name.trim();
    if trimmed.is_empty() {
        i18n::HOST_FALLBACK.get(Lang::En).to_string()
    } else if trimmed.len() == name.len() {
        name
    } else {
        trimmed.to_string()
    }
}

pub(crate) fn clamp_end(snapshot: &Snapshot, end: u64) -> u64 {
    let low = snapshot.started_unix_ms.min(snapshot.now_unix_ms);
    let high = snapshot.started_unix_ms.max(snapshot.now_unix_ms);
    end.clamp(low, high)
}

/// Round a historical span to a whole number of output columns.
pub(crate) fn column_aligned_span(span: u64, width: u32) -> u64 {
    if width == 0 || span < MS_PER_MINUTE {
        return span.max(1);
    }
    let width = u64::from(width);
    let columns = (span.saturating_add(width / 2)) / width;
    columns.saturating_mul(width).max(1)
}

pub(crate) fn snapped_view_end(tab: &Tab, end: u64, span: u64, width: u32) -> u64 {
    let low = tab.snapshot.started_unix_ms.min(tab.snapshot.now_unix_ms);
    let high = tab.snapshot.started_unix_ms.max(tab.snapshot.now_unix_ms);
    snapped_view_end_bounds(low, high, end, span, width)
}

pub(crate) fn snapped_view_end_bounds(low: u64, high: u64, end: u64, span: u64, width: u32) -> u64 {
    if span < VIEW_SNAP_MIN_SPAN_MS {
        return end;
    }
    let column_ms = (span / u64::from(width.max(1))).max(1);
    let offset = end.saturating_sub(low) / column_ms * column_ms;
    low.saturating_add(offset).clamp(low, high)
}
