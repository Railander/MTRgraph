//! Tab lifecycle, persisted state I/O, settings & probe actions, and clipboard.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Instant;

use crate::config::{
    DEFAULT_WINDOW_HEIGHT, DEFAULT_WINDOW_WIDTH, IpVersion, MAX_DSCP, MAX_INTERVAL_MS,
    MAX_PACKET_SIZE, MIN_INTERVAL_MS, MIN_PACKET_SIZE,
};
use crate::i18n::{self, Lang};
use crate::model::RunState;
use crate::state::{self, SavedSelection, SavedState, SavedTab};
use crate::ui::font;
use crate::ui::header::{Control, FooterStatus, StatusKind};
use crate::ui::layout::Layout;
use crate::ui::tab_state::{Tab, clamp_tab_scroll};
use crate::ui::table;
use crate::ui::theme::{Metrics, ThemeChoice};
use crate::ui::{
    DEFAULT_SPAN_MS, DEFAULT_SPLIT_X, DEFAULT_SPLIT_Y, DSCP_PRESETS, INTERVALS_MS,
    MAX_PENDING_STOPS, MAX_TABS, PACKET_SIZES, SpanPreset, UiApp, WindowCommand, ip_version_index,
};

/// Step to the next preset above or below `current` within `[min, max]`.
fn step_preset<T: Copy + Ord>(presets: &[T], current: T, direction: i32, min: T, max: T) -> T {
    if direction > 0 {
        presets
            .iter()
            .copied()
            .find(|&v| v > current)
            .unwrap_or(max)
    } else {
        presets
            .iter()
            .rev()
            .copied()
            .find(|&v| v < current)
            .unwrap_or(min)
    }
    .clamp(min, max)
}

impl UiApp {
    pub(super) fn set_status(&mut self, text: String, kind: StatusKind) {
        self.footer_status = Some(FooterStatus { text, kind });
        self.footer_status_at = Some(Instant::now());
    }

    pub(super) fn mark_state_dirty(&mut self) {
        if self.state_path.is_some() {
            self.state_dirty.store(true, Ordering::SeqCst);
            self.state_dirty_at = Some(Instant::now());
        }
    }

    pub(super) fn persisted_state(&self) -> SavedState {
        let active_index = self.active.unwrap_or(0);
        let mut tabs = Vec::with_capacity(self.tabs.len().min(MAX_TABS));
        let mut active_tab = 0;
        for (index, tab) in self.tabs.iter().enumerate() {
            if tabs.len() >= MAX_TABS {
                break;
            }
            let target = tab.snapshot.target.trim();
            if crate::cli::validate_target(target).is_err() {
                continue;
            }
            if index == active_index {
                active_tab = tabs.len();
            }
            let selection = tab.pending_selection.unwrap_or_else(|| {
                if tab.auto_select_last {
                    SavedSelection::Unspecified
                } else {
                    tab.selected_hop
                        .map_or(SavedSelection::Cleared, SavedSelection::Hop)
                }
            });
            let interval_ms = tab.interval_request.unwrap_or(tab.snapshot.interval_ms);
            let interval_ms =
                (interval_ms > 0).then(|| interval_ms.clamp(MIN_INTERVAL_MS, MAX_INTERVAL_MS));
            let packet_size = tab.effective_packet_size();
            let dscp = tab.effective_dscp();
            tabs.push(SavedTab {
                target: target.to_string(),
                selection,
                interval_ms,
                mtr_only: Some(tab.mtr_only),
                packet_size: Some(packet_size),
                dscp: Some(dscp),
            });
        }
        SavedState {
            theme: self.theme,
            ip_version: self.ip_version,
            lang: self.lang,
            font_px: self.font_px,
            zoom_pct: self.zoom_pct,
            split_x_ratio: self.split_x_ratio,
            split_y_ratio: self.split_y_ratio,
            mtr_only: self.active_tab().is_some_and(|tab| tab.mtr_only),
            timeframe_ms: self.default_span_ms,
            window_width: self.width,
            window_height: self.height,
            tabs,
            active_tab,
        }
    }

    pub(super) fn save_state(&self) -> bool {
        let Some(path) = self.state_path.as_deref() else {
            return true;
        };
        if !self.state_dirty.swap(false, Ordering::SeqCst) {
            return true;
        }
        match state::save(path, &self.persisted_state()) {
            Ok(()) => {
                *crate::util::lock_recover(&self.state_error) = None;
                true
            }
            Err(error) => {
                self.state_dirty.store(true, Ordering::SeqCst);
                *crate::util::lock_recover(&self.state_error) = Some(error.to_string());
                false
            }
        }
    }

    /// Last error from writing `ui-state.conf`, if any.
    pub fn state_error(&self) -> Option<String> {
        crate::util::lock_recover(&self.state_error).clone()
    }

    pub(super) fn recompute_layout(&mut self) {
        let mtr_only = self.active_tab().is_some_and(|tab| tab.mtr_only);
        let zoom_visible = self
            .active_tab()
            .is_some_and(|tab| tab.zoom_range.is_some());
        let mut layout = Layout::compute(
            self.width,
            self.height,
            self.font_px,
            self.metrics,
            self.split_x_ratio,
            self.split_y_ratio,
        );
        layout.set_mtr_only(mtr_only);
        layout.set_zoom_visible(zoom_visible, self.font_px);
        self.layout = layout;
    }

    pub(super) fn apply_display_settings(&mut self) {
        self.scale = if self.font_px >= 22 { 2 } else { 1 };
        self.metrics = Metrics::for_zoom(self.zoom_pct, self.font_px);
        self.recompute_layout();
        self.clamp_scroll();
        self.needs_redraw = true;
        self.mark_state_dirty();
    }

    pub(super) fn reset_settings(&mut self) -> bool {
        self.theme = ThemeChoice::default();
        self.ip_version = IpVersion::Auto;
        self.ip_menu_open = false;
        self.ip_menu_index = ip_version_index(self.ip_version);
        self.lang = Lang::default();
        self.language_menu_open = false;
        self.language_menu_index = match self.lang {
            Lang::En => 0,
            Lang::PtBr => 1,
        };
        self.font_px = 14;
        self.font_input = self.font_px.to_string();
        self.font_input_active = false;
        self.font_input_selected = false;
        self.size_input_active = false;
        self.size_input_selected = false;
        self.dscp_input_active = false;
        self.dscp_input_selected = false;
        self.zoom_pct = 100;
        self.scale = 1;
        self.metrics = Metrics::for_zoom(self.zoom_pct, self.font_px);
        self.split_x_ratio = DEFAULT_SPLIT_X;
        self.split_y_ratio = DEFAULT_SPLIT_Y;
        self.default_span_ms = DEFAULT_SPAN_MS;
        for tab in &mut self.tabs {
            tab.source.set_ip_version(self.ip_version);
            tab.mtr_only = false;
            tab.set_timeframe(SpanPreset::Minute5);
            tab.zoom_range = None;
            tab.zoom_anchor_range = None;
            tab.zoom_span_ms = None;
            tab.zoom_view_cache = None;
            tab.focus_stats_cache = None;
        }
        self.width = DEFAULT_WINDOW_WIDTH;
        self.height = DEFAULT_WINDOW_HEIGHT;
        self.maximized = false;
        self.window_command = Some(WindowCommand::ResetSize(self.width, self.height));
        self.recompute_layout();
        self.clamp_scroll();
        self.set_status(
            i18n::SETTINGS_RESET.get(self.lang).to_string(),
            StatusKind::Info,
        );
        self.needs_redraw = true;
        self.mark_state_dirty();
        true
    }

    pub(super) fn commit_font_input(&mut self) {
        self.font_input_active = false;
        self.font_input_selected = false;
        if let Ok(parsed) = self.font_input.trim().parse::<u32>() {
            let clamped = parsed.clamp(font::MIN_FONT_PX, font::MAX_FONT_PX);
            self.font_px = clamped;
            self.font_input = clamped.to_string();
            self.apply_display_settings();
        } else {
            self.font_input = self.font_px.to_string();
            self.needs_redraw = true;
        }
    }

    /// Stop every tab's monitor concurrently with one overall wait.
    pub fn stop_all(&self) {
        if self.state_path.is_some() {
            self.state_dirty.store(true, Ordering::SeqCst);
        }
        let _ = self.save_state();
        std::thread::scope(|scope| {
            let mut handles = Vec::with_capacity(self.tabs.len());
            let mut fallback = Vec::new();
            for tab in &self.tabs {
                match std::thread::Builder::new()
                    .name("mtrg-stop-all".to_string())
                    .spawn_scoped(scope, move || tab.source.stop())
                {
                    Ok(handle) => handles.push(handle),
                    Err(_) => fallback.push(tab),
                }
            }
            for handle in handles {
                let _ = handle.join();
            }
            for tab in fallback {
                tab.source.stop();
            }
        });
        let closing = {
            let mut closing = crate::util::lock_recover(&self.closing);
            std::mem::take(&mut *closing)
        };
        for handle in closing {
            let _ = handle.join();
        }
    }

    pub(super) fn reap_stop_threads(&self) {
        let mut closing = crate::util::lock_recover(&self.closing);
        let mut i = 0;
        while i < closing.len() {
            if closing[i].is_finished() {
                let handle = closing.remove(i);
                let _ = handle.join();
            } else {
                i += 1;
            }
        }
    }

    pub(super) fn record_stop_thread(&self, handle: std::thread::JoinHandle<()>) {
        self.reap_stop_threads();
        let mut closing = crate::util::lock_recover(&self.closing);
        while closing.len() >= MAX_PENDING_STOPS {
            let oldest = closing.remove(0);
            drop(closing);
            let _ = oldest.join();
            closing = crate::util::lock_recover(&self.closing);
        }
        closing.push(handle);
    }

    pub(super) fn submit_input(&mut self) -> bool {
        let host = self.input.trim();
        if host.is_empty() {
            self.set_input_error(i18n::ENTER_HOST.get(self.lang));
            return true;
        }
        if self.tabs.len() >= MAX_TABS {
            self.set_input_error(i18n::TAB_LIMIT.get(self.lang));
            return true;
        }
        let Some(factory) = self.factory.clone() else {
            self.set_input_error(i18n::INPUT_FACTORY_MISSING.get(self.lang));
            return true;
        };
        if let Err(error) = crate::cli::validate_target(host) {
            self.set_input_error(&error.localized(self.lang));
            return true;
        }
        let host_owned = host.to_string();
        match factory(&host_owned) {
            Ok(source) => {
                source.set_ip_version(self.ip_version);
                self.tabs.push(Tab::new(source, self.default_span_ms));
                self.active = Some(self.tabs.len() - 1);
                self.recompute_layout();
                self.input.clear();
                self.input_cursor = 0;
                self.input_selected = false;
                self.input_error = None;
                self.input_active = false;
                self.set_status(i18n::monitoring(self.lang, &host_owned), StatusKind::Info);
                self.title_dirty = true;
                self.needs_redraw = true;
                self.mark_state_dirty();
                true
            }
            Err(error) => {
                self.set_input_error(&i18n::cannot_monitor(self.lang, &host_owned, &error));
                true
            }
        }
    }

    pub(super) fn swap_tabs(&mut self, a: usize, b: usize) {
        if a == b || a >= self.tabs.len() || b >= self.tabs.len() {
            return;
        }
        self.tabs.swap(a, b);
        if self.active == Some(a) {
            self.active = Some(b);
        } else if self.active == Some(b) {
            self.active = Some(a);
        }
        self.needs_redraw = true;
        self.mark_state_dirty();
    }

    pub(super) fn switch_tab(&mut self, index: usize) -> bool {
        if index >= self.tabs.len() || self.active == Some(index) {
            return false;
        }
        self.active = Some(index);
        self.recompute_layout();
        let layout = self.layout;
        if let Some(tab) = self.active_tab_mut() {
            tab.refresh(&layout);
        }
        self.clamp_scroll();
        self.input_active = false;
        self.input_selected = false;
        self.input_error = None;
        self.blur_probe_inputs();
        self.copy_flash = None;
        self.copy_popup = None;
        self.footer_status = None;
        self.footer_status_at = None;
        self.table_hover = None;
        self.drag = None;
        self.title_dirty = true;
        self.needs_redraw = true;
        self.mark_state_dirty();
        true
    }

    pub(super) fn close_tab(&mut self, index: usize) -> bool {
        if index >= self.tabs.len() {
            return false;
        }
        let removed = self.tabs.remove(index);
        let source = removed.source;
        if let Ok(handle) = std::thread::Builder::new()
            .name("mtrg-tab-stop".to_string())
            .spawn(move || source.stop())
        {
            self.record_stop_thread(handle);
        }
        if self.tabs.is_empty() {
            self.active = None;
            self.input.clear();
            self.input_cursor = 0;
            self.input_selected = false;
            self.input_error = None;
            self.footer_status = None;
            self.footer_status_at = None;
            self.input_active = self.factory.is_some();
        } else {
            let active = self.active.unwrap_or(0);
            let next = if index < active {
                active - 1
            } else {
                active.min(self.tabs.len() - 1)
            };
            self.active = Some(next);
            self.input_active = false;
            self.input_selected = false;
        }
        self.recompute_layout();
        let layout = self.layout;
        if let Some(tab) = self.active_tab_mut() {
            tab.refresh(&layout);
        }
        self.drag = None;
        self.table_hover = None;
        self.blur_probe_inputs();
        self.copy_flash = None;
        self.copy_popup = None;
        self.title_dirty = true;
        self.needs_redraw = true;
        self.mark_state_dirty();
        true
    }

    pub(super) fn reset_timeframe(&mut self) -> bool {
        if let Some(tab) = self.active_tab_mut() {
            let preset = tab.last_preset;
            tab.set_timeframe(preset);
            self.default_span_ms = preset.span_ms();
            self.needs_redraw = true;
            self.mark_state_dirty();
            true
        } else {
            false
        }
    }

    pub(super) fn clear_zoom_focus(&mut self) -> bool {
        let had_zoom = if let Some(tab) = self.active_tab_mut() {
            let had = tab.zoom_range.is_some() || tab.zoom_anchor_range.is_some();
            tab.zoom_range = None;
            tab.zoom_anchor_range = None;
            tab.zoom_span_ms = None;
            tab.zoom_view_cache = None;
            tab.focus_stats_cache = None;
            had
        } else {
            return false;
        };
        if had_zoom {
            self.recompute_layout();
            self.clamp_scroll();
        }
        self.needs_redraw = true;
        true
    }

    pub(super) fn reset_zoom_graph(&mut self) -> bool {
        let Some(tab) = self.active_tab_mut() else {
            return false;
        };
        if let Some(anchor) = tab.zoom_anchor_range {
            tab.zoom_range = Some(anchor);
        }
        tab.zoom_span_ms = None;
        tab.zoom_view_cache = None;
        tab.focus_stats_cache = None;
        self.needs_redraw = true;
        true
    }

    pub(super) fn reset_graphs(&mut self) -> bool {
        if !self.reset_timeframe() {
            return false;
        }
        self.clear_zoom_focus()
    }

    pub(super) fn step_interval(&mut self, direction: i32) -> bool {
        let Some(tab) = self.active_tab() else {
            return false;
        };
        let current = tab.interval_request.unwrap_or(tab.snapshot.interval_ms);
        let source = Arc::clone(&tab.source);
        let next = step_preset(
            &INTERVALS_MS,
            current,
            direction,
            MIN_INTERVAL_MS,
            MAX_INTERVAL_MS,
        );
        match source.set_interval(next) {
            Ok(()) => {
                if let Some(tab) = self.active_tab_mut() {
                    tab.interval_request = Some(next);
                }
                self.mark_state_dirty();
                self.set_status(i18n::interval_set(self.lang, next), StatusKind::Info);
            }
            Err(error) => {
                if let Some(tab) = self.active_tab_mut() {
                    tab.interval_request = None;
                }
                self.set_status(i18n::interval_failed(self.lang, &error), StatusKind::Error);
            }
        }
        self.needs_redraw = true;
        true
    }

    pub(super) fn activate(&mut self, control: Control) -> bool {
        match control {
            Control::Pause => {
                let Some(tab) = self.active_tab_mut() else {
                    return false;
                };
                let desired = !tab
                    .paused_override
                    .unwrap_or(tab.snapshot.state == RunState::Paused);
                tab.source.set_paused(desired);
                tab.paused_override = Some(desired);
                self.set_status(
                    if desired {
                        i18n::PAUSED_MONITORING.get(self.lang).to_string()
                    } else {
                        i18n::RESUMED_MONITORING.get(self.lang).to_string()
                    },
                    StatusKind::Info,
                );
            }
            Control::Reset => {
                self.reset_graphs();
            }
            Control::Help => {
                return self.toggle_help();
            }
            preset => {
                if let Some(span) = preset.span() {
                    let zoom_changed = if let Some(tab) = self.active_tab_mut() {
                        let had = tab.zoom_range.is_some();
                        tab.set_timeframe(span);
                        tab.focus_stats_cache = None;
                        had != tab.zoom_range.is_some()
                    } else {
                        false
                    };
                    if zoom_changed {
                        self.recompute_layout();
                        self.clamp_scroll();
                    }
                    self.default_span_ms = span.span_ms();
                    self.mark_state_dirty();
                }
            }
        }
        self.needs_redraw = true;
        true
    }

    pub(super) fn clamp_scroll(&mut self) {
        let layout = self.layout;
        if let Some(tab) = self.active_tab_mut() {
            clamp_tab_scroll(tab, &layout);
        }
    }

    pub(super) fn toggle_help(&mut self) -> bool {
        self.help_open = !self.help_open;
        self.settings_open = false;
        self.ip_menu_open = false;
        self.language_menu_open = false;
        self.copy_popup = None;
        self.input_active = false;
        self.input_selected = false;
        self.blur_probe_inputs();
        self.table_hover = None;
        self.needs_redraw = true;
        true
    }

    pub(super) fn set_ip_version(&mut self, version: IpVersion) {
        self.ip_version = version;
        self.ip_menu_index = ip_version_index(version);
        for tab in &self.tabs {
            tab.source.set_ip_version(version);
        }
        self.mark_state_dirty();
        self.needs_redraw = true;
    }

    pub(super) fn blur_probe_inputs(&mut self) {
        if self.size_input_active {
            self.commit_size_input();
        }
        if self.dscp_input_active {
            self.commit_dscp_input();
        }
    }

    pub(super) fn apply_packet_size(&mut self, bytes: u16) -> bool {
        let Some(tab) = self.active_tab() else {
            return false;
        };
        let bytes = bytes.clamp(MIN_PACKET_SIZE, MAX_PACKET_SIZE);
        let source = Arc::clone(&tab.source);
        match source.set_packet_size(bytes) {
            Ok(()) => {
                if let Some(tab) = self.active_tab_mut() {
                    tab.packet_size_request = Some(bytes);
                }
                self.size_input = bytes.to_string();
                self.mark_state_dirty();
                self.set_status(i18n::packet_size_set(self.lang, bytes), StatusKind::Info);
            }
            Err(error) => {
                if let Some(tab) = self.active_tab_mut() {
                    tab.packet_size_request = None;
                }
                self.set_status(error, StatusKind::Error);
            }
        }
        self.needs_redraw = true;
        true
    }

    pub(super) fn step_packet_size(&mut self, direction: i32) -> bool {
        let Some(tab) = self.active_tab() else {
            return false;
        };
        let next = step_preset(
            &PACKET_SIZES,
            tab.effective_packet_size(),
            direction,
            MIN_PACKET_SIZE,
            MAX_PACKET_SIZE,
        );
        self.apply_packet_size(next)
    }

    pub(super) fn commit_size_input(&mut self) {
        self.size_input_active = false;
        self.size_input_selected = false;
        if let Ok(parsed) = self.size_input.trim().parse::<u16>() {
            let clamped = parsed.clamp(MIN_PACKET_SIZE, MAX_PACKET_SIZE);
            self.apply_packet_size(clamped);
        } else {
            self.needs_redraw = true;
        }
    }

    pub(super) fn apply_dscp(&mut self, dscp: u8) -> bool {
        let Some(tab) = self.active_tab() else {
            return false;
        };
        let dscp = dscp.min(MAX_DSCP);
        let source = Arc::clone(&tab.source);
        match source.set_dscp(dscp) {
            Ok(()) => {
                if let Some(tab) = self.active_tab_mut() {
                    tab.dscp_request = Some(dscp);
                }
                self.dscp_input = dscp.to_string();
                self.mark_state_dirty();
                self.set_status(i18n::dscp_set(self.lang, dscp), StatusKind::Info);
            }
            Err(error) => {
                if let Some(tab) = self.active_tab_mut() {
                    tab.dscp_request = None;
                }
                self.set_status(error, StatusKind::Error);
            }
        }
        self.needs_redraw = true;
        true
    }

    pub(super) fn step_dscp(&mut self, direction: i32) -> bool {
        let Some(tab) = self.active_tab() else {
            return false;
        };
        let next = step_preset(&DSCP_PRESETS, tab.effective_dscp(), direction, 0, MAX_DSCP);
        self.apply_dscp(next)
    }

    pub(super) fn commit_dscp_input(&mut self) {
        self.dscp_input_active = false;
        self.dscp_input_selected = false;
        if let Ok(parsed) = self.dscp_input.trim().parse::<u8>() {
            let clamped = parsed.min(MAX_DSCP);
            self.apply_dscp(clamped);
        } else {
            self.needs_redraw = true;
        }
    }

    pub(super) fn copy_to_clipboard(
        &mut self,
        text: String,
        flash: table::CopyFlash,
        x: i32,
        y: i32,
    ) {
        let preview = text.lines().next().unwrap_or(&text).trim();
        let label = i18n::copied_status(self.lang, preview);
        let now = Instant::now();
        self.clipboard_pending = Some(text);
        self.copy_flash = Some((flash, now));
        self.copy_popup = Some((table::CopyPopup { x, y, text: label }, now));
        self.needs_redraw = true;
    }
}
