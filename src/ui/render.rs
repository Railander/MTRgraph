//! Frame rendering, view cache validation, tab strip painting, and screenshot capture.

use std::time::Duration;

use crate::config::{DEFAULT_DSCP, DEFAULT_PACKET_SIZE};
use crate::i18n::{self, Lang};
use crate::model::{RunState, Snapshot, ViewData, WindowHopStats};
use crate::ui::canvas::{Canvas, Rect};
use crate::ui::font;
use crate::ui::graph;
use crate::ui::header::{self, StatusKind};
use crate::ui::launcher;
use crate::ui::layout::Layout;
use crate::ui::overlays;
use crate::ui::pointer::{DragMode, HoverTarget};
use crate::ui::screenshot;
use crate::ui::settings::{self, SettingsPopoverLayout};
use crate::ui::tab_state::{
    FocusStatsCache, VIEW_SNAP_MIN_SPAN_MS, ViewCache, ViewKey, column_aligned_span,
    snapped_view_end,
};
use crate::ui::table::{self, TableColsCache};
use crate::ui::tabs;
use crate::ui::theme::{Theme, ThemeChoice};
use crate::ui::{
    COPY_FLASH_DURATION, COPY_POPUP_FADE, COPY_POPUP_HOLD, MAX_TABS, MIN_SPAN_MS, STATUS_FADE,
    STATUS_HOLD, SpanPreset, UiApp,
};

/// Lightweight key for caching [`tabs::TabBarLayout`] across frames and mouse moves.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct TabBarCacheKey {
    bar: Rect,
    font_px: u32,
    button_h: i32,
    padding: i32,
    count: usize,
    names_hash: u64,
}

impl UiApp {
    /// Paint one frame.
    pub fn draw(&mut self, canvas: &mut Canvas) {
        canvas.resize(self.width, self.height);
        if canvas.width() != self.width || canvas.height() != self.height {
            self.width = canvas.width();
            self.height = canvas.height();
            self.recompute_layout();
        }
        let theme = self.theme.palette();
        canvas.clear(theme.background);
        tabs::draw_bar(canvas, theme, self.layout.tab_bar);
        let tab_tooltip = self.draw_tab_strip(canvas, theme);
        let mut table_tooltip: Option<table::TableTooltip> = None;
        let columns = self.layout.data.width.max(1) as u32;
        let zoom_columns = self.layout.zoom_data.width.max(1) as u32;
        let overlay_open = self.help_open || self.settings_open;
        let copy_flash = self.active_copy_flash();
        if let Some(index) = self.active {
            if !self.layout.mtr_only {
                if !self.layout.zoom_graph.is_empty() {
                    self.ensure_zoom_view(zoom_columns);
                }
                self.ensure_view(columns);
            }
            self.ensure_focus_stats();
            let tab = &mut self.tabs[index];
            let cache = tab.view_cache.take();
            let zoom_cache = tab.zoom_view_cache.take();
            let focus_cache = tab.focus_stats_cache.take();
            let mut cols_cache = tab.table_cols_cache;
            let tab_generation = tab.last_generation;
            let zoom_highlight = tab.zoom_range;
            let (zoom_t0, zoom_t1) = tab.effective_zoom_range();
            let paused = tab
                .paused_override
                .unwrap_or(tab.snapshot.state == RunState::Paused);
            let scrollbar_hot = matches!(self.drag, Some(DragMode::TableScrollbar { .. }))
                || (!overlay_open && self.hover_target == HoverTarget::TableScrollbar);
            {
                let view = cache.as_ref().map(|cache| &cache.data);
                let zoom_view = zoom_cache.as_ref().map(|cache| &cache.data);
                let focus_stats = focus_cache
                    .as_ref()
                    .filter(|_| zoom_highlight.is_some())
                    .map(|cache| cache.stats.as_slice());
                let mut frame = Frame {
                    canvas,
                    theme,
                    layout: &self.layout,
                    scale: self.font_px,
                    lang: self.lang,
                    snapshot: &tab.snapshot,
                    generation: tab_generation,
                    view,
                    zoom_view,
                    focus_stats,
                    cols_cache: &mut cols_cache,
                    copy_flash,
                    zoom_highlight,
                    zoom_t0,
                    zoom_t1,
                    hover: if overlay_open { None } else { self.hover },
                    dragging_v: matches!(
                        self.drag,
                        Some(DragMode::VDivider { .. } | DragMode::BothDividers { .. })
                    ),
                    dragging_h: matches!(
                        self.drag,
                        Some(DragMode::HDivider { .. } | DragMode::BothDividers { .. })
                    ),
                    hop_offset: tab.hop_offset,
                    table_offset: tab.table_offset,
                    selected_row: tab.selected_row,
                    selected_hop: tab.selected_hop,
                    table_hover: if overlay_open { None } else { self.table_hover },
                    scrollbar_hot,
                    paused,
                    selected_preset: tab.selected_preset,
                    help_open: self.help_open,
                };
                let outcome = frame.draw();
                if !self.layout.mtr_only {
                    tab.hop_offset = outcome.hop_offset;
                    tab.hop_offset = tab
                        .hop_offset
                        .min(tab.snapshot.hops.len().saturating_sub(outcome.visible_hops));
                }
                tab.table_offset = outcome.table_offset;
                table_tooltip = outcome.table_tooltip;
            }
            tab.view_cache = cache;
            tab.zoom_view_cache = zoom_cache;
            tab.focus_stats_cache = focus_cache;
            tab.table_cols_cache = cols_cache;

            let active_hover = (!overlay_open).then_some(self.hover).flatten();
            let input_rect = self.host_input_rect();
            header::draw_input(
                canvas,
                theme,
                self.layout.metrics,
                self.font_px,
                input_rect,
                self.input.as_str(),
                self.input_cursor,
                self.input_active,
                self.input_selected,
                active_hover.is_some_and(|(hx, hy)| input_rect.contains(hx, hy)),
                self.input_error.is_some(),
                self.factory.is_some(),
                self.lang,
            );
            let mtr_rect = self.layout.header_mtr;
            header::draw_mtr_toggle(
                canvas,
                theme,
                mtr_rect,
                self.font_px,
                self.layout.mtr_only,
                active_hover.is_some_and(|(hx, hy)| mtr_rect.contains(hx, hy)),
                self.lang,
            );
            let (interval_ms, packet_size, dscp) = self
                .active_tab()
                .map(|tab| {
                    (
                        tab.interval_request.unwrap_or(tab.snapshot.interval_ms),
                        tab.effective_packet_size(),
                        tab.effective_dscp(),
                    )
                })
                .unwrap_or((0, DEFAULT_PACKET_SIZE, DEFAULT_DSCP));
            header::draw_interval_controls(
                canvas,
                theme,
                self.layout.header_interval_text,
                self.layout.header_interval_up,
                self.layout.header_interval_down,
                interval_ms,
                self.font_px,
                active_hover,
            );
            {
                use std::fmt::Write as _;
                let size_rect = self.layout.header_packet_size;
                let mut size_buf = font::TextBuf::<16>::new();
                let _ = write!(size_buf, "{packet_size} B");
                header::draw_probe_param_box(
                    canvas,
                    theme,
                    size_rect,
                    self.font_px,
                    size_buf.as_str(),
                    self.size_input.as_str(),
                    self.size_input_active,
                    self.size_input_selected,
                    packet_size != DEFAULT_PACKET_SIZE,
                    active_hover.is_some_and(|(hx, hy)| size_rect.contains(hx, hy)),
                );
                let dscp_rect = self.layout.header_dscp;
                let mut dscp_buf = font::TextBuf::<16>::new();
                let _ = write!(dscp_buf, "DSCP {dscp}");
                header::draw_probe_param_box(
                    canvas,
                    theme,
                    dscp_rect,
                    self.font_px,
                    dscp_buf.as_str(),
                    self.dscp_input.as_str(),
                    self.dscp_input_active,
                    self.dscp_input_selected,
                    dscp != DEFAULT_DSCP,
                    active_hover.is_some_and(|(hx, hy)| dscp_rect.contains(hx, hy)),
                );
            }
        } else {
            let active_hover = (!overlay_open).then_some(self.hover).flatten();
            let launcher_area = self.launcher_area();
            launcher::draw_launcher(
                canvas,
                theme,
                launcher_area,
                self.layout.metrics,
                self.font_px,
                self.factory.is_some(),
                self.lang,
            );
            let input_rect = self.host_input_rect();
            header::draw_input(
                canvas,
                theme,
                self.layout.metrics,
                self.font_px,
                input_rect,
                self.input.as_str(),
                self.input_cursor,
                self.input_active,
                self.input_selected,
                active_hover.is_some_and(|(hx, hy)| input_rect.contains(hx, hy)),
                self.input_error.is_some(),
                self.factory.is_some(),
                self.lang,
            );
        }
        if !overlay_open {
            if let Some((hx, hy)) = self.hover {
                let tab_tip = tab_tooltip
                    .and_then(|index| self.tabs.get(index))
                    .map(|tab| tab.name.as_str());
                if let Some(tip) = tab_tip {
                    overlays::draw_tooltip(canvas, theme, hx, hy, tip, self.font_px);
                } else if self.active.is_some() && self.layout.header_packet_size.contains(hx, hy) {
                    overlays::draw_tooltip(
                        canvas,
                        theme,
                        hx,
                        hy,
                        i18n::PACKET_SIZE_TIP.get(self.lang),
                        self.font_px,
                    );
                } else if self.active.is_some() && self.layout.header_dscp.contains(hx, hy) {
                    overlays::draw_tooltip(
                        canvas,
                        theme,
                        hx,
                        hy,
                        i18n::DSCP_TIP.get(self.lang),
                        self.font_px,
                    );
                } else if let Some(target) = table_tooltip {
                    match target {
                        table::TableTooltip::Ptr(hop) => {
                            if let Some(tip) = self.ptr_tooltip_text(hop) {
                                overlays::draw_tooltip(canvas, theme, hx, hy, tip, self.font_px);
                            }
                        }
                        table::TableTooltip::Ecmp(hop) => {
                            let mut tip = font::TextBuf::<256>::new();
                            if let Some(text) = self.ecmp_tooltip_text(hop, &mut tip) {
                                overlays::draw_tooltip(canvas, theme, hx, hy, text, self.font_px);
                            }
                        }
                    }
                }
            }
        }
        let toast = self.footer_status.as_ref().and_then(|status| {
            let alpha = self
                .footer_status_at
                .map_or(Some(255), |posted| status_toast_alpha(posted.elapsed()))?;
            Some((status, alpha))
        });
        overlays::draw_status_toast(canvas, theme, &self.layout, self.font_px, toast);
        if !overlay_open {
            if let Some((popup, alpha)) = self.active_copy_popup() {
                overlays::draw_copy_popup(canvas, theme, &self.layout, self.font_px, popup, alpha);
            }
        }
        if self.settings_open {
            let popover = self.settings_popover();
            settings::draw_settings_popover(
                canvas,
                theme,
                self.font_px,
                popover,
                self.font_input.as_str(),
                self.font_input_active,
                self.font_input_selected,
                self.zoom_pct,
                self.theme == ThemeChoice::Dark,
                self.hover,
                self.ip_version,
                self.ip_menu_open,
                self.ip_menu_index,
                self.lang,
                self.language_menu_open,
                self.language_menu_index,
            );
        }
        if self.help_open {
            overlays::draw_help(
                canvas,
                theme,
                &self.layout,
                self.font_px,
                self.hover,
                self.lang,
            );
        }
        self.needs_redraw = false;
    }

    /// Post-blit hook: write a pending screenshot and honor the exit deadline.
    pub fn after_draw(&mut self, canvas: &Canvas) {
        if self.screenshot_written {
            return;
        }
        let deadline = match self.exit_after {
            Some(deadline) => deadline,
            None if self.screenshot.is_some() => Duration::ZERO,
            None => return,
        };
        if self.started.elapsed() < deadline {
            return;
        }
        if let Some(path) = self.screenshot.take() {
            match screenshot::write_ppm(&path, canvas) {
                Ok(()) => {
                    self.screenshot_written = true;
                    self.screenshot_result = Some(Ok(()));
                    self.set_status(
                        i18n::screenshot_written(self.lang, &path.display().to_string()),
                        StatusKind::Success,
                    );
                }
                Err(error) => {
                    self.screenshot_written = true;
                    self.screenshot_result = Some(Err(error.to_string()));
                    self.set_status(
                        i18n::screenshot_failed(self.lang, &error.to_string()),
                        StatusKind::Error,
                    );
                }
            }
        }
        self.wants_quit = true;
    }

    pub(super) fn launcher_area(&self) -> Rect {
        Rect::new(
            0,
            self.layout.tab_bar.bottom(),
            self.layout.width,
            (self.layout.height - self.layout.tab_bar.bottom()).max(0),
        )
    }

    pub(super) fn host_input_rect(&self) -> Rect {
        if self.active.is_some() {
            self.layout.header_input
        } else {
            launcher::LauncherLayout::compute(
                self.launcher_area(),
                self.layout.metrics,
                self.font_px,
            )
            .input
        }
    }

    pub(super) fn tab_bar_geometry(&self) -> tabs::TabBarLayout {
        let count = self.tabs.len().min(MAX_TABS);
        let mut names_hash = 0xcbf2_9ce4_8422_2325_u64;
        for tab in self.tabs.iter().take(count) {
            for &b in tab.name.as_bytes() {
                names_hash ^= u64::from(b);
                names_hash = names_hash.wrapping_mul(0x0100_0000_01b3);
            }
            names_hash ^= 0xff;
            names_hash = names_hash.wrapping_mul(0x0100_0000_01b3);
        }
        let key = TabBarCacheKey {
            bar: self.layout.tab_bar,
            font_px: self.font_px,
            button_h: self.layout.metrics.button_h,
            padding: self.layout.metrics.padding,
            count,
            names_hash,
        };
        if let Some((cached_key, cached_layout)) = self.tab_bar_cache.get() {
            if cached_key == key {
                return cached_layout;
            }
        }
        let mut desired = [0_i32; MAX_TABS];
        for (i, tab) in self.tabs.iter().take(count).enumerate() {
            desired[i] = tabs::TabBarLayout::preferred_tab_width(
                self.layout.metrics,
                self.font_px,
                &tab.name,
            );
        }
        let computed = tabs::TabBarLayout::compute_with_widths(
            self.layout.tab_bar,
            self.layout.metrics,
            self.font_px,
            &desired[..count],
        );
        self.tab_bar_cache.set(Some((key, computed)));
        computed
    }

    pub(super) fn settings_popover(&self) -> SettingsPopoverLayout {
        let geometry = self.tab_bar_geometry();
        SettingsPopoverLayout::compute(
            geometry.settings,
            self.layout.tab_bar,
            self.layout.width,
            self.layout.height,
            self.font_px,
        )
    }

    fn ptr_tooltip_text(&self, hop: usize) -> Option<&str> {
        let index = self.active?;
        self.tabs
            .get(index)?
            .snapshot
            .hops
            .get(hop)?
            .name
            .as_deref()
    }

    fn ecmp_tooltip_text<'a>(
        &'a self,
        hop: usize,
        buffer: &'a mut font::TextBuf<256>,
    ) -> Option<&'a str> {
        use std::fmt::Write as _;
        let index = self.active?;
        let hop = self.tabs.get(index)?.snapshot.hops.get(hop)?;
        buffer.clear();
        if let Some(addr) = hop.addr {
            let _ = write!(buffer, "{addr}");
        }
        for addr in &hop.alternates {
            let _ = write!(buffer, "\n{addr}");
        }
        Some(buffer.as_str())
    }

    fn draw_tab_strip(&self, canvas: &mut Canvas, theme: &Theme) -> Option<usize> {
        let geometry = self.tab_bar_geometry();
        let active_hover = (!self.help_open && !self.settings_open)
            .then_some(self.hover)
            .flatten();
        let mut tooltip: Option<usize> = None;
        let mut timer_buf = font::TextBuf::<32>::new();
        let dragged_tab = match self.drag {
            Some(DragMode::TabDrag {
                index, moved: true, ..
            }) => Some(index),
            _ => None,
        };
        for (index, tab) in self.tabs.iter().take(MAX_TABS).enumerate() {
            let rect = geometry.tabs[index];
            let close_rect = geometry.closes[index];
            let hovered = active_hover.is_some_and(|(x, y)| rect.contains(x, y));
            let close_hovered = active_hover.is_some_and(|(x, y)| close_rect.contains(x, y));
            let elapsed_ms = tab
                .snapshot
                .now_unix_ms
                .saturating_sub(tab.snapshot.started_unix_ms);
            let timer = timer_buf.duration(elapsed_ms);
            let clipped = tabs::draw_tab(
                canvas,
                theme,
                self.layout.metrics,
                self.font_px,
                rect,
                close_rect,
                &tab.name,
                timer,
                self.active == Some(index),
                hovered,
                close_hovered,
                dragged_tab == Some(index),
            );
            if clipped && hovered && !close_hovered {
                tooltip = Some(index);
            }
        }
        let settings_hovered = active_hover.is_some_and(|(x, y)| geometry.settings.contains(x, y));
        tabs::draw_settings_button(
            canvas,
            theme,
            self.font_px,
            geometry.settings,
            self.settings_open,
            settings_hovered,
        );
        tabs::draw_window_controls(
            canvas,
            theme,
            self.font_px,
            geometry.win_min,
            geometry.win_max,
            geometry.win_close,
            self.maximized,
            active_hover,
        );
        tooltip
    }

    pub(super) fn ensure_view(&mut self, width: u32) {
        let Some(tab) = self.active_tab_mut() else {
            return;
        };
        let span = if tab.follow {
            tab.view_span_ms.max(MIN_SPAN_MS)
        } else {
            column_aligned_span(tab.view_span_ms.max(MIN_SPAN_MS), width)
        };
        let quantized = tab.follow && span >= VIEW_SNAP_MIN_SPAN_MS;
        let t1 = if tab.follow {
            snapped_view_end(tab, tab.view_end_ms, span, width)
        } else {
            tab.view_end_ms
        };
        let t0 = t1.saturating_sub(span);
        let generation = if quantized || !tab.follow {
            0
        } else {
            tab.last_generation
        };
        let eviction_check =
            if tab.follow || t0 >= tab.snapshot.now_unix_ms.saturating_sub(tab.snapshot.span) {
                0
            } else {
                tab.snapshot.now_unix_ms / 60_000
            };
        let key = ViewKey {
            generation,
            t0_ms: t0,
            t1_ms: t1,
            width,
            hop_count: tab.snapshot.hops.len(),
        };
        let miss = match tab.view_cache.as_ref() {
            Some(cache) => !cache.key.matches(&key) || cache.eviction_check != eviction_check,
            None => true,
        };
        if miss {
            let within_retention = t0 >= tab.snapshot.now_unix_ms.saturating_sub(tab.snapshot.span);
            let reusable = tab.view_cache.as_ref().filter(|cache| {
                cache.eviction_check == eviction_check && (!tab.follow || within_retention)
            });
            let data = match reusable {
                Some(cache) => tab.source.view_reusing(&cache.data, t0, t1, width),
                None => tab.source.view(t0, t1, width),
            };
            tab.view_cache = Some(ViewCache {
                key,
                data,
                eviction_check,
            });
        }
    }

    pub(super) fn ensure_zoom_view(&mut self, width: u32) {
        let Some(tab) = self.active_tab_mut() else {
            return;
        };
        let (mut t0, mut t1) = tab.effective_zoom_range();
        let span = t1.saturating_sub(t0).max(1);
        let quantized = tab.zoom_range.is_none() && tab.follow && span >= VIEW_SNAP_MIN_SPAN_MS;
        if quantized {
            t1 = snapped_view_end(tab, t1, span, width);
            t0 = t1.saturating_sub(span);
        }
        let view_t1 = t1;
        let generation = if quantized || tab.zoom_range.is_some() || !tab.follow {
            0
        } else {
            tab.last_generation
        };
        let eviction_check = if (tab.zoom_range.is_some() || !tab.follow)
            && t0 < tab.snapshot.now_unix_ms.saturating_sub(tab.snapshot.span)
        {
            tab.snapshot.now_unix_ms / 60_000
        } else {
            0
        };
        let key = ViewKey {
            generation,
            t0_ms: t0,
            t1_ms: view_t1,
            width,
            hop_count: tab.snapshot.hops.len(),
        };
        let miss = match tab.zoom_view_cache.as_ref() {
            Some(cache) => !cache.key.matches(&key) || cache.eviction_check != eviction_check,
            None => true,
        };
        if miss {
            let within_retention = t0 >= tab.snapshot.now_unix_ms.saturating_sub(tab.snapshot.span);
            let reusable = tab.zoom_view_cache.as_ref().filter(|cache| {
                cache.eviction_check == eviction_check && (!tab.follow || within_retention)
            });
            let data = match reusable {
                Some(cache) => tab.source.view_reusing(&cache.data, t0, view_t1, width),
                None => tab.source.view(t0, view_t1, width),
            };
            tab.zoom_view_cache = Some(ViewCache {
                key,
                data,
                eviction_check,
            });
        }
    }

    pub(super) fn ensure_focus_stats(&mut self) {
        let Some(tab) = self.active_tab_mut() else {
            return;
        };
        let Some((t0, t1)) = tab.zoom_range else {
            tab.focus_stats_cache = None;
            return;
        };
        // A frozen historical window whose start is still inside retention
        // never receives new samples, so skip recomputing on every live tick.
        let frozen = t1 < tab.snapshot.now_unix_ms;
        let generation = if frozen { 0 } else { tab.last_generation };
        let eviction_check =
            if frozen && t0 < tab.snapshot.now_unix_ms.saturating_sub(tab.snapshot.span) {
                tab.snapshot.now_unix_ms / 60_000
            } else {
                0
            };
        let hit = tab.focus_stats_cache.as_ref().is_some_and(|cache| {
            cache.generation == generation
                && cache.t0_ms == t0
                && cache.t1_ms == t1
                && cache.eviction_check == eviction_check
        });
        if !hit {
            if let Some(stats) = tab.source.window_stats(t0, t1) {
                tab.focus_stats_cache = Some(FocusStatsCache {
                    generation,
                    t0_ms: t0,
                    t1_ms: t1,
                    eviction_check,
                    stats,
                });
            } else {
                tab.focus_stats_cache = None;
            }
        }
    }

    fn active_copy_flash(&self) -> Option<table::CopyFlash> {
        let (mut flash, started) = self.copy_flash?;
        let elapsed = started.elapsed();
        if elapsed >= COPY_FLASH_DURATION {
            return None;
        }
        let frac = 1.0 - (elapsed.as_secs_f32() / COPY_FLASH_DURATION.as_secs_f32());
        flash.alpha = (frac.clamp(0.0, 1.0) * 255.0).round() as u8;
        Some(flash)
    }

    pub(super) fn active_copy_popup(&self) -> Option<(&table::CopyPopup, u8)> {
        let (popup, started) = self.copy_popup.as_ref()?;
        let alpha = copy_popup_alpha(started.elapsed())?;
        Some((popup, alpha))
    }
}

/// Opacity of the anchored copy pop-up for a given age: full opacity for 1 s,
/// then a smooth 1 s linear fade to transparent.
pub(crate) fn copy_popup_alpha(elapsed: Duration) -> Option<u8> {
    let total = COPY_POPUP_HOLD + COPY_POPUP_FADE;
    if elapsed >= total {
        return None;
    }
    if elapsed < COPY_POPUP_HOLD {
        return Some(255);
    }
    let fade_elapsed = elapsed.saturating_sub(COPY_POPUP_HOLD);
    let frac = 1.0 - (fade_elapsed.as_secs_f32() / COPY_POPUP_FADE.as_secs_f32());
    let alpha = (frac.clamp(0.0, 1.0) * 255.0).round() as u8;
    (alpha > 0).then_some(alpha)
}

/// Opacity of the bottom-left status toast: full opacity for 4 s, then 1 s fade.
pub(crate) fn status_toast_alpha(elapsed: Duration) -> Option<u8> {
    let total = STATUS_HOLD + STATUS_FADE;
    if elapsed >= total {
        return None;
    }
    if elapsed < STATUS_HOLD {
        return Some(255);
    }
    let fade_elapsed = elapsed.saturating_sub(STATUS_HOLD);
    let frac = 1.0 - (fade_elapsed.as_secs_f32() / STATUS_FADE.as_secs_f32());
    let alpha = (frac.clamp(0.0, 1.0) * 255.0).round() as u8;
    (alpha > 0).then_some(alpha)
}

struct Frame<'a> {
    canvas: &'a mut Canvas,
    theme: &'a Theme,
    layout: &'a Layout,
    scale: u32,
    lang: Lang,
    snapshot: &'a Snapshot,
    generation: u64,
    view: Option<&'a ViewData>,
    zoom_view: Option<&'a ViewData>,
    focus_stats: Option<&'a [WindowHopStats]>,
    cols_cache: &'a mut TableColsCache,
    copy_flash: Option<table::CopyFlash>,
    zoom_highlight: Option<(u64, u64)>,
    zoom_t0: u64,
    zoom_t1: u64,
    hover: Option<(i32, i32)>,
    dragging_v: bool,
    dragging_h: bool,
    hop_offset: usize,
    table_offset: usize,
    selected_row: Option<usize>,
    selected_hop: Option<usize>,
    table_hover: Option<usize>,
    scrollbar_hot: bool,
    paused: bool,
    selected_preset: Option<SpanPreset>,
    help_open: bool,
}

struct FrameOutcome {
    hop_offset: usize,
    visible_hops: usize,
    table_offset: usize,
    table_tooltip: Option<table::TableTooltip>,
}

impl Frame<'_> {
    fn draw(&mut self) -> FrameOutcome {
        header::draw_header(self.canvas, self.theme, self.layout);
        header::draw_buttons(
            self.canvas,
            self.theme,
            self.layout,
            self.scale,
            self.paused,
            self.selected_preset,
            self.help_open,
            self.hover,
            self.lang,
        );
        if self.layout.mtr_only {
            let (table_offset, table_tooltip) = table::draw_table(
                self.canvas,
                self.theme,
                self.layout,
                self.scale,
                self.snapshot,
                self.generation,
                self.zoom_highlight,
                self.focus_stats,
                self.cols_cache,
                self.copy_flash,
                self.table_offset,
                self.selected_row,
                self.table_hover,
                self.scrollbar_hot,
                self.hover,
                self.lang,
            );
            return FrameOutcome {
                hop_offset: 0,
                visible_hops: 0,
                table_offset,
                table_tooltip,
            };
        }
        let graph = graph::draw_graph(
            self.canvas,
            self.theme,
            self.layout,
            self.scale,
            self.snapshot,
            self.view,
            self.hop_offset,
            self.selected_hop,
            self.hover,
            self.zoom_highlight,
            self.lang,
        );
        let (table_offset, table_tooltip) = table::draw_table(
            self.canvas,
            self.theme,
            self.layout,
            self.scale,
            self.snapshot,
            self.generation,
            self.zoom_highlight,
            self.focus_stats,
            self.cols_cache,
            self.copy_flash,
            self.table_offset,
            self.selected_row,
            self.table_hover,
            self.scrollbar_hot,
            self.hover,
            self.lang,
        );
        if !self.layout.zoom_graph.is_empty() {
            graph::draw_zoom_graph(
                self.canvas,
                self.theme,
                self.layout,
                self.scale,
                self.snapshot,
                self.zoom_view,
                self.hop_offset,
                self.selected_hop,
                self.hover,
                self.zoom_t0,
                self.zoom_t1,
                self.lang,
            );
        }
        graph::draw_dividers(
            self.canvas,
            self.theme,
            self.layout,
            self.scale,
            self.hover,
            self.dragging_v,
            self.dragging_h,
        );
        FrameOutcome {
            hop_offset: graph.hop_offset,
            visible_hops: graph.visible_hops,
            table_offset,
            table_tooltip,
        }
    }
}
