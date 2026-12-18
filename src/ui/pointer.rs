//! Mouse, drag, brush, zoom, scroll-wheel, cursor-shape, and hit-test handlers for [`UiApp`].

use crate::i18n::Lang;
use crate::ui::font;
use crate::ui::header::{self, Control};
use crate::ui::layout::hop_visible_count;
use crate::ui::overlays;
use crate::ui::settings::{IP_VERSION_OPTIONS, LANGUAGE_OPTIONS, SettingsHit};
use crate::ui::tab_state::{clamp_end, clamp_zoom_to_view, column_aligned_span, set_tab_end};
use crate::ui::table;
use crate::ui::{
    CursorShape, MAX_SPAN_MS, MAX_TABS, MIN_SPAN_MS, MIN_ZOOM_SPAN_MS, MouseButton, SpanPreset,
    UiApp, WindowCommand, ip_version_index,
};

#[derive(Clone, Copy, Debug)]
pub(crate) enum DragMode {
    VDivider {
        offset_x: i32,
    },
    HDivider {
        offset_y: i32,
    },
    BothDividers {
        offset_x: i32,
        offset_y: i32,
    },
    ZoomBrush {
        start_x: i32,
        start_ms: u64,
        view_t0: u64,
        view_t1: u64,
        moved: bool,
    },
    ZoomPan {
        start_x: i32,
        start_t0: u64,
        start_t1: u64,
        moved: bool,
    },
    MainPan {
        start_x: i32,
        start_t0: u64,
        start_end: u64,
        moved: bool,
    },
    TabDrag {
        index: usize,
        start_x: i32,
        moved: bool,
    },
    TableScrollbar {
        grab_offset_y: i32,
    },
}

/// Coarse hover region used to skip redundant full-frame repaints on mouse moves
/// that change neither the hovered interactive control nor any crosshair/tooltip.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub(crate) enum HoverTarget {
    #[default]
    None,
    /// Crosshair or floating tooltip whose screen position tracks every pixel.
    Tracked(i32, i32),
    VDivider,
    HDivider,
    BothDividers,
    Tab(usize),
    TabClose(usize),
    SettingsBtn,
    WinMin,
    WinMax,
    WinClose,
    Button(Control),
    HeaderInput,
    HeaderMtr,
    HeaderIntervalUp,
    HeaderIntervalDown,
    ZoomReset,
    TableRow(usize),
    TableScrollbar,
    HelpClose,
    SettingsControl(Option<SettingsHit>, Option<usize>, Option<usize>),
}

impl UiApp {
    /// Platform-neutral mouse cursor hint for the current hover or drag state.
    pub fn cursor_shape(&self) -> CursorShape {
        if let Some(drag) = self.drag {
            return match drag {
                DragMode::VDivider { .. } => CursorShape::ResizeEw,
                DragMode::HDivider { .. } => CursorShape::ResizeNs,
                DragMode::BothDividers { .. } => CursorShape::ResizeAll,
                DragMode::ZoomBrush { .. } => CursorShape::Crosshair,
                DragMode::ZoomPan { .. }
                | DragMode::MainPan { .. }
                | DragMode::TabDrag { .. }
                | DragMode::TableScrollbar { .. } => CursorShape::Grabbing,
            };
        }
        let Some((x, y)) = self.hover else {
            return CursorShape::Default;
        };
        if self.help_open {
            let (_, close_btn) =
                overlays::help_card_and_close(&self.layout, self.font_px, self.lang);
            return if close_btn.contains(x, y) {
                CursorShape::Pointer
            } else {
                CursorShape::Default
            };
        }
        if self.settings_open {
            let popover = self.settings_popover();
            if self.ip_menu_open && popover.ip_version_option_at(x, y).is_some() {
                return CursorShape::Pointer;
            }
            if self.language_menu_open && popover.language_option_at(x, y).is_some() {
                return CursorShape::Pointer;
            }
            return match popover.hit(x, y) {
                Some(SettingsHit::FontInput) => CursorShape::Text,
                Some(
                    SettingsHit::ZoomPct(_)
                    | SettingsHit::ThemeToggle
                    | SettingsHit::IpVersionToggle
                    | SettingsHit::LanguageToggle
                    | SettingsHit::RestoreDefaults
                    | SettingsHit::Close,
                ) => CursorShape::Pointer,
                _ => CursorShape::Default,
            };
        }
        let geometry = self.tab_bar_geometry();
        if geometry.win_close_at(x, y)
            || geometry.win_max_at(x, y)
            || geometry.win_min_at(x, y)
            || geometry.settings_at(x, y)
            || geometry.close_at(x, y).is_some()
            || geometry.tab_at(x, y).is_some()
        {
            return CursorShape::Pointer;
        }
        if self.factory.is_some() && self.host_input_rect().contains(x, y) {
            return CursorShape::Text;
        }
        if self.active.is_none() {
            return CursorShape::Default;
        }
        if self.layout.header_packet_size.contains(x, y) {
            return if self.size_input_active {
                CursorShape::Text
            } else {
                CursorShape::Pointer
            };
        }
        if self.layout.header_dscp.contains(x, y) {
            return if self.dscp_input_active {
                CursorShape::Text
            } else {
                CursorShape::Pointer
            };
        }
        if self.layout.header_mtr.contains(x, y)
            || self.layout.header_interval_up.contains(x, y)
            || self.layout.header_interval_down.contains(x, y)
            || self.layout.hit_button(x, y).is_some()
            || self.layout.zoom_reset.contains(x, y)
        {
            return CursorShape::Pointer;
        }
        let hit_v = self.layout.hit_v_divider(x, y);
        let hit_h = self.layout.hit_h_divider(x, y);
        if hit_v && hit_h {
            return CursorShape::ResizeAll;
        }
        if hit_v {
            return CursorShape::ResizeEw;
        }
        if hit_h {
            return CursorShape::ResizeNs;
        }
        if self.layout.data.contains(x, y) || self.layout.zoom_data.contains(x, y) {
            return CursorShape::Crosshair;
        }
        if self.layout.stats.contains(x, y) {
            if let Some(tab) = self.active_tab() {
                if table::table_scrollbar_rects(&self.layout, tab.table_offset, &tab.snapshot)
                    .is_some_and(|(track, _, _)| track.contains(x, y))
                {
                    return CursorShape::Pointer;
                }
                if table::table_row_at(&self.layout, tab.table_offset, &tab.snapshot, x, y)
                    .is_some()
                {
                    return CursorShape::Pointer;
                }
            }
        }
        CursorShape::Default
    }

    /// Whether a client-area coordinate lies in an empty draggable caption area
    /// (either the top tab bar or the second control bar).
    pub fn is_draggable_caption(&self, x: i32, y: i32) -> bool {
        if self.settings_open || self.help_open {
            return false;
        }
        if self.layout.tab_bar.contains(x, y) {
            let geometry = self.tab_bar_geometry();
            return geometry.is_draggable(x, y);
        }
        if self.active.is_some() && self.layout.header.contains(x, y) {
            return self.layout.hit_button(x, y).is_none()
                && !self.host_input_rect().contains(x, y)
                && !self.layout.header_mtr.contains(x, y)
                && !self.layout.header_packet_size.contains(x, y)
                && !self.layout.header_dscp.contains(x, y)
                && !self.layout.header_interval_text.contains(x, y)
                && !self.layout.header_interval_up.contains(x, y)
                && !self.layout.header_interval_down.contains(x, y);
        }
        false
    }

    fn classify_hover(&self, x: i32, y: i32) -> HoverTarget {
        if self.help_open {
            let (_, close_btn) =
                overlays::help_card_and_close(&self.layout, self.font_px, self.lang);
            return if close_btn.contains(x, y) {
                HoverTarget::HelpClose
            } else {
                HoverTarget::None
            };
        }
        if self.settings_open {
            let popover = self.settings_popover();
            let ip_opt = self
                .ip_menu_open
                .then(|| {
                    popover
                        .ip_version_options
                        .iter()
                        .position(|r| r.contains(x, y))
                })
                .flatten();
            let lang_opt = self
                .language_menu_open
                .then(|| {
                    popover
                        .language_options
                        .iter()
                        .position(|r| r.contains(x, y))
                })
                .flatten();
            return HoverTarget::SettingsControl(popover.hit(x, y), ip_opt, lang_opt);
        }
        let geometry = self.tab_bar_geometry();
        if geometry.win_close_at(x, y) {
            return HoverTarget::WinClose;
        }
        if geometry.win_max_at(x, y) {
            return HoverTarget::WinMax;
        }
        if geometry.win_min_at(x, y) {
            return HoverTarget::WinMin;
        }
        if geometry.settings_at(x, y) {
            return HoverTarget::SettingsBtn;
        }
        if let Some(index) = geometry.close_at(x, y) {
            return HoverTarget::TabClose(index);
        }
        if let Some(index) = geometry.tab_at(x, y) {
            // Clipped tab names draw a floating tooltip that tracks the cursor.
            let tab_w = geometry.tabs[index].width;
            if let Some(tab) = self.tabs.get(index) {
                if font::text_width(&tab.name, self.font_px) as i32
                    + 40 * font::ui_scale(self.font_px)
                    > tab_w
                {
                    return HoverTarget::Tracked(x, y);
                }
            }
            return HoverTarget::Tab(index);
        }
        if self.host_input_rect().contains(x, y) {
            return HoverTarget::HeaderInput;
        }
        if self.active.is_none() {
            return HoverTarget::None;
        }
        if self.layout.header_packet_size.contains(x, y) || self.layout.header_dscp.contains(x, y) {
            // Both pills show a hover tooltip positioned relative to `(x, y)`.
            return HoverTarget::Tracked(x, y);
        }
        if self.layout.header_mtr.contains(x, y) {
            return HoverTarget::HeaderMtr;
        }
        if self.layout.header_interval_up.contains(x, y) {
            return HoverTarget::HeaderIntervalUp;
        }
        if self.layout.header_interval_down.contains(x, y) {
            return HoverTarget::HeaderIntervalDown;
        }
        if let Some(control) = self.layout.hit_button(x, y) {
            return HoverTarget::Button(control);
        }
        if self.layout.zoom_reset.contains(x, y) {
            return HoverTarget::ZoomReset;
        }
        let hit_v = self.layout.hit_v_divider(x, y);
        let hit_h = self.layout.hit_h_divider(x, y);
        if hit_v && hit_h {
            return HoverTarget::BothDividers;
        }
        if hit_v {
            return HoverTarget::VDivider;
        }
        if hit_h {
            return HoverTarget::HDivider;
        }
        if self.layout.data.contains(x, y) || self.layout.zoom_data.contains(x, y) {
            return HoverTarget::Tracked(x, y);
        }
        if self.layout.stats.contains(x, y) {
            if let Some(tab) = self.active_tab() {
                if table::table_scrollbar_rects(&self.layout, tab.table_offset, &tab.snapshot)
                    .is_some_and(|(track, _, _)| track.contains(x, y))
                {
                    return HoverTarget::TableScrollbar;
                }
                if let Some(row) = self.table_hover {
                    let needs_tooltip = tab.snapshot.hops.get(row).is_some_and(|hop| {
                        !hop.alternates.is_empty()
                            || hop.name.as_deref().is_some_and(|n| n.len() > 14)
                    });
                    if needs_tooltip {
                        return HoverTarget::Tracked(x, y);
                    }
                    return HoverTarget::TableRow(row);
                }
            }
        }
        HoverTarget::None
    }

    fn x_to_time_ms(x: i32, data: crate::ui::canvas::Rect, t0: u64, t1: u64) -> u64 {
        let span = t1.saturating_sub(t0);
        let width = i64::from(data.width.max(1));
        let clamped = x.clamp(data.x, data.right());
        let frac = i64::from((clamped - data.x).clamp(0, data.width));
        t0.saturating_add((u128::from(span) * frac as u128 / width as u128) as u64)
    }

    pub(super) fn apply_zoom_brush(&mut self, start_ms: u64, view_t0: u64, view_t1: u64, x1: i32) {
        let data = self.layout.data;
        let Some(tab) = self.active_tab_mut() else {
            return;
        };
        if data.width <= 1 {
            return;
        }
        let was_hidden = tab.zoom_range.is_none();
        let end_ms = Self::x_to_time_ms(x1, data, view_t0, view_t1);
        let mut zt0 = start_ms.min(end_ms);
        let mut zt1 = start_ms.max(end_ms);
        if zt1.saturating_sub(zt0) < MIN_ZOOM_SPAN_MS {
            let mid = zt0.saturating_add(zt1.saturating_sub(zt0) / 2);
            zt0 = mid.saturating_sub(MIN_ZOOM_SPAN_MS / 2);
            zt1 = zt0.saturating_add(MIN_ZOOM_SPAN_MS);
        }
        tab.zoom_range = Some((zt0, zt1));
        tab.zoom_view_cache = None;
        tab.focus_stats_cache = None;
        if was_hidden {
            self.recompute_layout();
            self.clamp_scroll();
        }
    }

    fn apply_scrollbar_drag(&mut self, y: i32, grab_offset_y: i32) {
        let layout = self.layout;
        let Some(tab) = self.active_tab_mut() else {
            return;
        };
        let Some((track, thumb, max_offset)) =
            table::table_scrollbar_rects(&layout, tab.table_offset, &tab.snapshot)
        else {
            return;
        };
        let travel = (track.height - thumb.height).max(1);
        let desired_top = (y - grab_offset_y - track.y).clamp(0, travel);
        let next = ((desired_top as usize * max_offset) + (travel as usize / 2)) / travel as usize;
        tab.table_offset = next.min(max_offset);
    }

    pub(super) fn on_mouse_move(&mut self, x: i32, y: i32) -> bool {
        self.hover = Some((x, y));
        if self.settings_open {
            let popover = self.settings_popover();
            if self.ip_menu_open {
                if let Some(version) = popover.ip_version_option_at(x, y) {
                    if let Some(idx) = IP_VERSION_OPTIONS.iter().position(|&v| v == version) {
                        self.ip_menu_index = idx;
                    }
                }
            }
            if self.language_menu_open {
                if let Some(lang) = popover.language_option_at(x, y) {
                    if let Some(idx) = LANGUAGE_OPTIONS.iter().position(|&l| l == lang) {
                        self.language_menu_index = idx;
                    }
                }
            }
        }
        self.table_hover = if self.layout.hit_h_divider(x, y) {
            None
        } else {
            self.active_tab().and_then(|tab| {
                table::table_row_at(&self.layout, tab.table_offset, &tab.snapshot, x, y)
            })
        };
        if let Some(drag) = self.drag {
            match drag {
                DragMode::VDivider { offset_x } => {
                    let body_w = self.layout.body.width.max(1) as f32;
                    let target_x = i64::from(x).saturating_add(i64::from(offset_x)) as f32;
                    self.split_x_ratio = (target_x / body_w).clamp(0.20, 0.80);
                    self.recompute_layout();
                    self.clamp_scroll();
                    self.mark_state_dirty();
                }
                DragMode::HDivider { offset_y } => {
                    let body_h = self.layout.body.height.max(1) as f32;
                    let rel_y = (i64::from(y)
                        .saturating_add(i64::from(offset_y))
                        .saturating_sub(i64::from(self.layout.body.y)))
                        as f32;
                    self.split_y_ratio = (rel_y / body_h).clamp(0.20, 0.80);
                    self.recompute_layout();
                    self.clamp_scroll();
                    self.mark_state_dirty();
                }
                DragMode::BothDividers { offset_x, offset_y } => {
                    let body_w = self.layout.body.width.max(1) as f32;
                    let body_h = self.layout.body.height.max(1) as f32;
                    let target_x = i64::from(x).saturating_add(i64::from(offset_x)) as f32;
                    let rel_y = (i64::from(y)
                        .saturating_add(i64::from(offset_y))
                        .saturating_sub(i64::from(self.layout.body.y)))
                        as f32;
                    self.split_x_ratio = (target_x / body_w).clamp(0.20, 0.80);
                    self.split_y_ratio = (rel_y / body_h).clamp(0.20, 0.80);
                    self.recompute_layout();
                    self.clamp_scroll();
                    self.mark_state_dirty();
                }
                DragMode::ZoomBrush {
                    start_x,
                    start_ms,
                    view_t0,
                    view_t1,
                    mut moved,
                } => {
                    let delta_pixels = i64::from(x) - i64::from(start_x);
                    if delta_pixels.unsigned_abs() >= 4 {
                        moved = true;
                    }
                    if moved {
                        self.apply_zoom_brush(start_ms, view_t0, view_t1, x);
                    }
                    self.drag = Some(DragMode::ZoomBrush {
                        start_x,
                        start_ms,
                        view_t0,
                        view_t1,
                        moved,
                    });
                }
                DragMode::ZoomPan {
                    start_x,
                    start_t0,
                    start_t1,
                    mut moved,
                } => {
                    let delta_pixels = i64::from(x) - i64::from(start_x);
                    if delta_pixels.unsigned_abs() >= 2 {
                        moved = true;
                    }
                    if moved {
                        let width = i64::from(self.layout.zoom_data.width.max(1));
                        let span = start_t1.saturating_sub(start_t0).max(MIN_ZOOM_SPAN_MS);
                        let delta_ms = delta_pixels.saturating_mul(span as i64) / width;
                        let new_t1 = i64::try_from(start_t1)
                            .unwrap_or(i64::MAX)
                            .saturating_sub(delta_ms)
                            .max(span as i64) as u64;
                        if let Some(tab) = self.active_tab_mut() {
                            let (clamped_t0, clamped_t1) = clamp_zoom_to_view(tab, span, new_t1);
                            tab.zoom_range = Some((clamped_t0, clamped_t1));
                            // Keep `zoom_view_cache` intact so `ensure_zoom_view`
                            // can reuse overlapping columns via `view_reusing`.
                            tab.focus_stats_cache = None;
                        }
                    }
                    self.drag = Some(DragMode::ZoomPan {
                        start_x,
                        start_t0,
                        start_t1,
                        moved,
                    });
                }
                DragMode::MainPan {
                    start_x,
                    start_t0,
                    start_end,
                    mut moved,
                } => {
                    let delta_pixels = i64::from(x) - i64::from(start_x);
                    if delta_pixels.unsigned_abs() >= 2 {
                        moved = true;
                    }
                    if moved {
                        let width = i64::from(self.layout.data.width.max(1));
                        let span = start_end.saturating_sub(start_t0);
                        let aligned =
                            column_aligned_span(span, self.layout.data.width.max(1) as u32);
                        let column_ms = (aligned / u64::try_from(width).unwrap_or(1)).max(1);
                        let delta_ms = delta_pixels.saturating_mul(column_ms as i64);
                        let target = i64::try_from(start_end)
                            .unwrap_or(i64::MAX)
                            .saturating_sub(delta_ms);
                        self.set_manual_end(target.max(0) as u64);
                    }
                    self.drag = Some(DragMode::MainPan {
                        start_x,
                        start_t0,
                        start_end,
                        moved,
                    });
                }
                DragMode::TabDrag {
                    mut index,
                    start_x,
                    mut moved,
                } => {
                    let drag_px = (4 * font::ui_scale(self.font_px)).max(0) as u32;
                    if x.abs_diff(start_x) >= drag_px {
                        moved = true;
                    }
                    if moved {
                        let count = self.tabs.len().min(MAX_TABS);
                        for _ in 0..count {
                            if index >= count {
                                break;
                            }
                            let geometry = self.tab_bar_geometry();
                            if index + 1 < count {
                                let next = geometry.tabs[index + 1];
                                if !next.is_empty() && x >= next.x + next.width / 2 {
                                    self.swap_tabs(index, index + 1);
                                    index += 1;
                                    continue;
                                }
                            }
                            if index > 0 {
                                let previous = geometry.tabs[index - 1];
                                if !previous.is_empty() && x <= previous.x + previous.width / 2 {
                                    self.swap_tabs(index, index - 1);
                                    index -= 1;
                                    continue;
                                }
                            }
                            break;
                        }
                    }
                    self.drag = Some(DragMode::TabDrag {
                        index,
                        start_x,
                        moved,
                    });
                }
                DragMode::TableScrollbar { grab_offset_y } => {
                    self.apply_scrollbar_drag(y, grab_offset_y);
                }
            }
            self.hover_target = HoverTarget::Tracked(x, y);
            self.needs_redraw = true;
            return true;
        }
        let next_target = self.classify_hover(x, y);
        let changed = next_target != self.hover_target;
        self.hover_target = next_target;
        if changed {
            self.needs_redraw = true;
        }
        changed
    }

    pub(super) fn on_mouse_down(&mut self, x: i32, y: i32, button: MouseButton) -> bool {
        if matches!(self.drag, Some(DragMode::TabDrag { .. })) {
            self.drag = None;
        }
        let input_rect = self.host_input_rect();
        if self.input_active && !input_rect.contains(x, y) {
            self.input_active = false;
            self.input_selected = false;
            self.input_error = None;
            self.needs_redraw = true;
        }
        let size_rect = self.layout.header_packet_size;
        let dscp_rect = self.layout.header_dscp;
        if self.size_input_active && !size_rect.contains(x, y) {
            self.commit_size_input();
        }
        if self.dscp_input_active && !dscp_rect.contains(x, y) {
            self.commit_dscp_input();
        }
        if button == MouseButton::Middle {
            if !self.help_open && !self.settings_open {
                let geometry = self.tab_bar_geometry();
                if let Some(index) = geometry.tab_at(x, y) {
                    return self.close_tab(index);
                }
            }
            return false;
        }
        if button == MouseButton::Right {
            if self.help_open || self.settings_open {
                if self.font_input_active {
                    self.font_input_active = false;
                    self.font_input_selected = false;
                    self.commit_font_input();
                }
                self.help_open = false;
                self.settings_open = false;
                self.ip_menu_open = false;
                self.language_menu_open = false;
                self.needs_redraw = true;
                return true;
            }
            if let Some(index) = self.active {
                if self.layout.stats.contains(x, y) {
                    let copy_hit = self.tabs.get(index).and_then(|tab| {
                        let focus_stats = tab
                            .focus_stats_cache
                            .as_ref()
                            .filter(|_| tab.zoom_range.is_some())
                            .map(|c| c.stats.as_slice());
                        table::table_copy_hit(
                            &self.layout,
                            self.font_px,
                            tab.table_offset,
                            &tab.snapshot,
                            focus_stats,
                            x,
                            y,
                            self.lang,
                        )
                    });
                    if let Some(hit) = copy_hit {
                        self.copy_to_clipboard(
                            hit.text,
                            table::CopyFlash {
                                hop_index: hit.hop_index,
                                responder: hit.responder,
                                field: hit.field,
                                alpha: 255,
                            },
                            x,
                            y,
                        );
                        return true;
                    }
                    return false;
                }
            }
            if self.active.is_some() && self.layout.in_plot(x, y) && !self.layout.data.is_empty() {
                if let Some(tab) = self.active_tab() {
                    let t1 = tab.view_end_ms;
                    let t0 = t1.saturating_sub(tab.view_span_ms);
                    self.drag = Some(DragMode::MainPan {
                        start_x: x,
                        start_t0: t0,
                        start_end: t1,
                        moved: false,
                    });
                    self.needs_redraw = true;
                    return true;
                }
            }
            return false;
        }
        if button != MouseButton::Left {
            return false;
        }
        let geometry = self.tab_bar_geometry();
        if self.help_open {
            let (card, close_btn) =
                overlays::help_card_and_close(&self.layout, self.font_px, self.lang);
            if close_btn.contains(x, y) || !card.contains(x, y) {
                self.help_open = false;
                self.needs_redraw = true;
            }
            return true;
        }
        if self.settings_open {
            return self.on_settings_mouse_down(x, y);
        }
        if geometry.win_close_at(x, y) {
            self.wants_quit = true;
            self.window_command = Some(WindowCommand::Close);
            self.needs_redraw = true;
            return true;
        }
        if geometry.win_max_at(x, y) {
            self.window_command = Some(WindowCommand::ToggleMaximize);
            self.needs_redraw = true;
            return true;
        }
        if geometry.win_min_at(x, y) {
            self.window_command = Some(WindowCommand::Minimize);
            self.needs_redraw = true;
            return true;
        }
        if geometry.settings_at(x, y) {
            self.settings_open = !self.settings_open;
            self.ip_menu_open = false;
            self.language_menu_open = false;
            if self.settings_open {
                self.help_open = false;
                self.copy_popup = None;
                self.input_active = false;
                self.input_selected = false;
                self.blur_probe_inputs();
                self.font_input = self.font_px.to_string();
                self.font_input_active = true;
                self.font_input_selected = true;
                self.ip_menu_index = ip_version_index(self.ip_version);
                self.language_menu_index = match self.lang {
                    Lang::En => 0,
                    Lang::PtBr => 1,
                };
                self.table_hover = None;
            } else {
                self.font_input_active = false;
                self.font_input_selected = false;
            }
            self.needs_redraw = true;
            return true;
        }
        if let Some(index) = geometry.close_at(x, y) {
            return self.close_tab(index);
        }
        if let Some(index) = geometry.tab_at(x, y) {
            if self.active != Some(index) {
                let _ = self.switch_tab(index);
            }
            self.drag = Some(DragMode::TabDrag {
                index,
                start_x: x,
                moved: false,
            });
            self.needs_redraw = true;
            return true;
        }
        if self.active.is_some() && self.layout.header_mtr.contains(x, y) {
            if let Some(tab) = self.active_tab_mut() {
                tab.mtr_only = !tab.mtr_only;
            }
            self.recompute_layout();
            self.clamp_scroll();
            self.needs_redraw = true;
            self.mark_state_dirty();
            return true;
        }
        if self.active.is_some() {
            if size_rect.contains(x, y) {
                if !self.size_input_active {
                    if let Some(tab) = self.active_tab() {
                        self.size_input = tab.effective_packet_size().to_string();
                        self.size_input_active = true;
                        self.size_input_selected = true;
                        self.dscp_input_active = false;
                        self.dscp_input_selected = false;
                        self.input_active = false;
                        self.input_selected = false;
                        self.needs_redraw = true;
                    }
                }
                return true;
            }
            if dscp_rect.contains(x, y) {
                if !self.dscp_input_active {
                    if let Some(tab) = self.active_tab() {
                        self.dscp_input = tab.effective_dscp().to_string();
                        self.dscp_input_active = true;
                        self.dscp_input_selected = true;
                        self.size_input_active = false;
                        self.size_input_selected = false;
                        self.input_active = false;
                        self.input_selected = false;
                        self.needs_redraw = true;
                    }
                }
                return true;
            }
            if self.layout.header_interval_up.contains(x, y) {
                return self.step_interval(1);
            }
            if self.layout.header_interval_down.contains(x, y) {
                return self.step_interval(-1);
            }
        }
        if input_rect.contains(x, y) {
            let was_active = self.input_active;
            if !self.focus_input() {
                return false;
            }
            if !self.input.is_empty() {
                let current = if was_active {
                    self.input_cursor
                } else {
                    self.input.len()
                };
                self.input_cursor = header::input_cursor_from_x(
                    self.layout.metrics,
                    self.font_px,
                    input_rect,
                    &self.input,
                    current,
                    x,
                );
            }
            return true;
        }
        if self.active.is_none() {
            return false;
        }
        if let Some(control) = self.layout.hit_button(x, y) {
            return self.activate(control);
        }
        let hit_v = self.layout.hit_v_divider(x, y);
        let hit_h = self.layout.hit_h_divider(x, y);
        if hit_v && hit_h {
            self.drag = Some(DragMode::BothDividers {
                offset_x: self.layout.v_divider_x - x,
                offset_y: self.layout.h_divider_y - y,
            });
            self.needs_redraw = true;
            return true;
        }
        if hit_v {
            self.drag = Some(DragMode::VDivider {
                offset_x: self.layout.v_divider_x - x,
            });
            self.needs_redraw = true;
            return true;
        }
        if hit_h {
            self.drag = Some(DragMode::HDivider {
                offset_y: self.layout.h_divider_y - y,
            });
            self.needs_redraw = true;
            return true;
        }
        if self.layout.zoom_reset.contains(x, y) {
            if let Some(tab) = self.active_tab_mut() {
                tab.zoom_range = None;
                tab.zoom_span_ms = None;
                tab.zoom_view_cache = None;
                tab.focus_stats_cache = None;
                self.recompute_layout();
                self.clamp_scroll();
                self.needs_redraw = true;
                return true;
            }
        }
        if self.layout.stats.contains(x, y) {
            let Some(index) = self.active else {
                return false;
            };
            let scrollbar = self.tabs.get(index).and_then(|tab| {
                table::table_scrollbar_rects(&self.layout, tab.table_offset, &tab.snapshot)
            });
            if let Some((track, thumb, _)) = scrollbar {
                if track.contains(x, y) {
                    let grab_offset_y = if thumb.contains(x, y) {
                        y - thumb.y
                    } else {
                        thumb.height / 2
                    };
                    self.drag = Some(DragMode::TableScrollbar { grab_offset_y });
                    self.apply_scrollbar_drag(y, grab_offset_y);
                    self.needs_redraw = true;
                    return true;
                }
            }
            let Some(tab) = self.tabs.get_mut(index) else {
                return false;
            };
            let row = table::table_row_at(&self.layout, tab.table_offset, &tab.snapshot, x, y);
            if let Some(clicked) = row {
                tab.auto_select_last = false;
                tab.pending_selection = None;
                if tab.selected_hop == Some(clicked) {
                    tab.selected_hop = None;
                } else {
                    tab.selected_hop = Some(clicked);
                }
                tab.selected_row = tab.selected_hop;
            }
            self.table_hover = row;
            self.needs_redraw = true;
            if row.is_some() {
                self.mark_state_dirty();
            }
            return true;
        }
        if self.layout.in_zoom_plot(x, y) && !self.layout.zoom_data.is_empty() {
            let Some(tab) = self.active_tab() else {
                return false;
            };
            let (zt0, zt1) = tab.effective_zoom_range();
            self.drag = Some(DragMode::ZoomPan {
                start_x: x,
                start_t0: zt0,
                start_t1: zt1,
                moved: false,
            });
            self.needs_redraw = true;
            return true;
        }
        if self.layout.in_plot(x, y) && !self.layout.data.is_empty() {
            let Some(tab) = self.active_tab() else {
                return false;
            };
            let span = tab.view_span_ms.max(MIN_SPAN_MS);
            let view_t1 = tab.view_end_ms;
            let view_t0 = view_t1.saturating_sub(span);
            let start_ms = Self::x_to_time_ms(x, self.layout.data, view_t0, view_t1);
            self.drag = Some(DragMode::ZoomBrush {
                start_x: x,
                start_ms,
                view_t0,
                view_t1,
                moved: false,
            });
            self.needs_redraw = true;
            return true;
        }
        false
    }

    fn on_settings_mouse_down(&mut self, x: i32, y: i32) -> bool {
        let popover = self.settings_popover();
        if self.ip_menu_open {
            if let Some(version) = popover.ip_version_option_at(x, y) {
                self.ip_menu_open = false;
                self.set_ip_version(version);
                return true;
            }
            if popover.ip_version_button.contains(x, y) {
                self.ip_menu_open = false;
                self.needs_redraw = true;
                return true;
            }
            self.ip_menu_open = false;
            self.needs_redraw = true;
        }
        if self.language_menu_open {
            if let Some(lang) = popover.language_option_at(x, y) {
                self.lang = lang;
                self.language_menu_index = match lang {
                    Lang::En => 0,
                    Lang::PtBr => 1,
                };
                self.language_menu_open = false;
                self.needs_redraw = true;
                self.mark_state_dirty();
                return true;
            }
            if popover.language_button.contains(x, y) {
                self.language_menu_open = false;
                self.needs_redraw = true;
                return true;
            }
            self.language_menu_open = false;
            self.needs_redraw = true;
        }
        let hit = popover.hit(x, y);
        if hit != Some(SettingsHit::FontInput) && self.font_input_active {
            self.font_input_active = false;
            self.font_input_selected = false;
            self.commit_font_input();
        }
        match hit {
            Some(SettingsHit::FontInput) => {
                if !self.font_input_active {
                    self.font_input = self.font_px.to_string();
                    self.font_input_active = true;
                    self.font_input_selected = true;
                }
                self.needs_redraw = true;
            }
            Some(SettingsHit::ZoomPct(new_zoom)) => {
                self.zoom_pct = new_zoom;
                self.apply_display_settings();
            }
            Some(SettingsHit::ThemeToggle) => {
                self.theme = self.theme.toggled();
                self.needs_redraw = true;
                self.mark_state_dirty();
            }
            Some(SettingsHit::IpVersionToggle) => {
                self.language_menu_open = false;
                self.ip_menu_open = !self.ip_menu_open;
                if self.ip_menu_open {
                    self.ip_menu_index = ip_version_index(self.ip_version);
                }
                self.needs_redraw = true;
            }
            Some(SettingsHit::LanguageToggle) => {
                self.ip_menu_open = false;
                self.language_menu_open = !self.language_menu_open;
                if self.language_menu_open {
                    self.language_menu_index = match self.lang {
                        Lang::En => 0,
                        Lang::PtBr => 1,
                    };
                }
                self.needs_redraw = true;
            }
            Some(SettingsHit::RestoreDefaults) => {
                self.reset_settings();
            }
            Some(SettingsHit::Close) | None => {
                self.settings_open = false;
                self.ip_menu_open = false;
                self.language_menu_open = false;
                self.needs_redraw = true;
            }
            Some(SettingsHit::Inside) => {}
        }
        true
    }

    pub(super) fn on_mouse_up(&mut self, _x: i32, _y: i32, button: MouseButton) -> bool {
        let Some(active_drag) = self.drag else {
            return false;
        };
        let matches_button = match active_drag {
            DragMode::MainPan { .. } => button == MouseButton::Right,
            _ => button == MouseButton::Left,
        };
        if !matches_button {
            return false;
        }
        let drag = self.drag.take();
        if let Some(DragMode::ZoomBrush { moved: false, .. }) = drag {
            let cleared = if let Some(tab) = self.active_tab_mut() {
                if tab.zoom_range.is_some() {
                    tab.zoom_range = None;
                    tab.zoom_span_ms = None;
                    tab.zoom_view_cache = None;
                    tab.focus_stats_cache = None;
                    true
                } else {
                    false
                }
            } else {
                false
            };
            if cleared {
                self.recompute_layout();
                self.clamp_scroll();
            }
        }
        self.needs_redraw = true;
        true
    }

    pub(super) fn on_wheel(&mut self, x: i32, y: i32, delta: i32) -> bool {
        if delta == 0 || self.help_open || self.settings_open {
            return false;
        }
        if self.active.is_none() {
            return false;
        }
        if self.layout.header_packet_size.contains(x, y) {
            return self.step_packet_size(if delta > 0 { 1 } else { -1 });
        }
        if self.layout.header_dscp.contains(x, y) {
            return self.step_dscp(if delta > 0 { 1 } else { -1 });
        }
        if self.layout.header_interval_text.contains(x, y)
            || self.layout.header_interval_up.contains(x, y)
            || self.layout.header_interval_down.contains(x, y)
        {
            return self.step_interval(if delta > 0 { 1 } else { -1 });
        }
        if self.layout.stats.contains(x, y) {
            let Some(index) = self.active else {
                return false;
            };
            let Some(tab) = self.tabs.get_mut(index) else {
                return false;
            };
            let visible = table::table_visible_rows(&self.layout).max(1);
            let max = table::table_row_count(&self.layout, &tab.snapshot).saturating_sub(visible);
            let step = 3;
            if delta > 0 {
                tab.table_offset = tab.table_offset.saturating_sub(step);
            } else {
                tab.table_offset = (tab.table_offset + step).min(max);
            }
            let offset = tab.table_offset;
            self.table_hover = table::table_row_at(&self.layout, offset, &tab.snapshot, x, y);
            self.needs_redraw = true;
            return true;
        }
        if self.layout.in_zoom_plot(x, y) {
            self.zoom_in_zoom_pane(x, delta);
            self.needs_redraw = true;
            return true;
        }
        if self.layout.in_plot(x, y) {
            // Wheel over the Y-axis strip in all-hops view scrolls the hop lanes.
            if !self.layout.data.contains(x, y) {
                let layout = self.layout;
                if let Some(tab) = self.active_tab_mut() {
                    if tab.selected_hop.is_none() {
                        let count = tab.snapshot.hops.len();
                        let visible = hop_visible_count(&layout, count).max(1);
                        let max_offset = count.saturating_sub(visible);
                        if max_offset > 0 {
                            let step = 2;
                            if delta > 0 {
                                tab.hop_offset = tab.hop_offset.saturating_sub(step);
                            } else {
                                tab.hop_offset = (tab.hop_offset + step).min(max_offset);
                            }
                            self.needs_redraw = true;
                            return true;
                        }
                    }
                }
            }
            self.zoom_at(x, delta);
            self.needs_redraw = true;
            return true;
        }
        false
    }

    fn zoom_in_zoom_pane(&mut self, x: i32, delta: i32) {
        let data = self.layout.zoom_data;
        let Some(tab) = self.active_tab_mut() else {
            return;
        };
        let (zt0, zt1) = tab.effective_zoom_range();
        let span = zt1.saturating_sub(zt0).max(MIN_ZOOM_SPAN_MS);
        let max_span = tab.view_span_ms.max(MIN_SPAN_MS);
        let width = i64::from(data.width.max(1));
        let frac = (i64::from(x) - i64::from(data.x)).clamp(0, width);
        let new_span = if delta > 0 {
            span.saturating_mul(3) / 4
        } else {
            span.saturating_mul(4) / 3
        }
        .clamp(MIN_ZOOM_SPAN_MS, max_span);
        if tab.zoom_range.is_some() {
            let cursor_time =
                zt0.saturating_add((u128::from(span) * frac as u128 / width as u128) as u64);
            let new_frac = u128::from(new_span) * frac as u128 / width as u128;
            let raw_end = cursor_time.saturating_add(new_span.saturating_sub(new_frac as u64));
            let (new_start, new_end) = clamp_zoom_to_view(tab, new_span, raw_end);
            tab.zoom_range = Some((new_start, new_end));
        } else {
            tab.zoom_span_ms = Some(new_span);
        }
        tab.zoom_view_cache = None;
        tab.focus_stats_cache = None;
    }

    fn zoom_at(&mut self, x: i32, delta: i32) {
        let data = self.layout.data;
        let Some(tab) = self.active_tab_mut() else {
            return;
        };
        let span = tab.view_span_ms.max(MIN_SPAN_MS);
        let width = i64::from(data.width.max(1));
        let frac = (i64::from(x) - i64::from(data.x)).clamp(0, width);
        let new_span = if delta > 0 {
            span.saturating_mul(4) / 5
        } else {
            span.saturating_mul(5) / 4
        }
        .clamp(MIN_SPAN_MS, MAX_SPAN_MS);
        tab.view_span_ms = new_span;
        tab.selected_preset = SpanPreset::from_span(new_span);
        if tab.follow {
            tab.invalidate_views();
            tab.view_end_ms = clamp_end(&tab.snapshot, tab.snapshot.now_unix_ms);
            return;
        }
        let t1 = tab.view_end_ms;
        let t0 = t1.saturating_sub(span);
        let cursor_time =
            t0.saturating_add((u128::from(span) * frac as u128 / width as u128) as u64);
        let new_frac = u128::from(new_span) * frac as u128 / width as u128;
        let new_end = cursor_time.saturating_add(new_span.saturating_sub(new_frac as u64));
        set_tab_end(tab, new_end);
        let edge_slack = new_span / (data.width.max(1) as u64);
        if !tab.follow
            && tab.view_end_ms >= tab.snapshot.now_unix_ms.saturating_sub(edge_slack.max(1))
        {
            tab.follow = true;
            tab.view_end_ms = clamp_end(&tab.snapshot, tab.snapshot.now_unix_ms);
        }
    }

    fn set_manual_end(&mut self, end: u64) {
        if let Some(tab) = self.active_tab_mut() {
            set_tab_end(tab, end);
        }
    }
}
