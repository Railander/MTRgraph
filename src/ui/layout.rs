//! Integer window layout computed on resize, font/zoom change, or divider drag.

use crate::ui::canvas::{MAX_DIMENSION, MAX_PIXELS, Rect};
use crate::ui::font;
use crate::ui::header::{ButtonRect, CONTROL_COUNT, Control};
use crate::ui::theme::Metrics;

pub(crate) fn compute_sub_graph(panel: Rect, metrics: Metrics, scale: u32) -> (Rect, Rect, Rect) {
    let s = font::ui_scale(scale);
    let y_axis_needed = font::text_width("999.9", scale) as i32 + 6 * s;
    let plot_x = panel.x;
    let plot_y = panel.y;
    let plot_w = panel.width.max(0);
    let axis_h = metrics.axis_h.min(panel.height.max(0));
    let plot_h = (panel.height - axis_h).max(0);
    let plot = Rect::new(plot_x, plot_y, plot_w, plot_h);
    let axis = Rect::new(panel.x, panel.bottom() - axis_h, plot_w, axis_h);
    let y_axis_w = y_axis_needed.min(plot_w / 2).max(0);
    let data = Rect::new(
        plot.x + y_axis_w,
        plot.y,
        (plot.width - y_axis_w).max(0),
        plot.height.max(0),
    );
    (plot, data, axis)
}

/// Integer layout for one window size, computed on resize or divider drag.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Layout {
    /// Window width in physical pixels.
    pub(crate) width: i32,
    /// Window height in physical pixels.
    pub(crate) height: i32,
    /// Scaled metrics used to build this layout.
    pub(crate) metrics: Metrics,
    /// Validated integer UI scale (1 or 2).
    pub(crate) scale: u32,
    /// Tab strip at the top of the window, always visible.
    pub(crate) tab_bar: Rect,
    /// Header rectangle, including the control row.
    pub(crate) header: Rect,
    /// Content region below the header.
    pub(crate) body: Rect,
    /// Left big graph area (left half of the body at 1x; lower-left at 2x).
    pub(crate) graph: Rect,
    /// Classic MTR statistics panel (top-right at 1x; full-width top at 2x).
    pub(crate) stats: Rect,
    /// Bottom-right zoomed graph panel (lower-right in both layouts).
    pub(crate) zoom_graph: Rect,
    /// Header bar at the top of the zoomed graph panel.
    pub(crate) zoom_header: Rect,
    /// Reset zoom button inside `zoom_header`.
    pub(crate) zoom_reset: Rect,
    /// Body of the zoomed graph panel below `zoom_header`.
    pub(crate) zoom_graph_body: Rect,
    /// Zoomed graph plot including Y-axis strip.
    pub(crate) zoom_plot: Rect,
    /// Zoomed graph data area.
    pub(crate) zoom_data: Rect,
    /// Zoomed graph time-axis area.
    pub(crate) zoom_axis: Rect,
    /// X coordinate of the draggable vertical divider between the graphs.
    pub(crate) v_divider_x: i32,
    /// Y coordinate of the draggable horizontal divider between the table and graphs.
    pub(crate) h_divider_y: i32,
    /// Main graph plot including the Y-axis label strip.
    pub(crate) plot: Rect,
    /// Main lane drawing area after the Y-axis strip.
    pub(crate) data: Rect,
    /// Main time-axis rectangle.
    pub(crate) axis: Rect,
    /// Header control hit rectangles.
    pub(crate) buttons: [Option<ButtonRect>; CONTROL_COUNT],
    /// Precomputed header right-side control rectangles.
    pub(crate) header_input: Rect,
    pub(crate) header_mtr: Rect,
    pub(crate) header_interval_text: Rect,
    pub(crate) header_interval_up: Rect,
    pub(crate) header_interval_down: Rect,
    pub(crate) header_dscp: Rect,
    pub(crate) header_packet_size: Rect,
    /// Whether the body is the full-window MTR table instead of the graphs.
    pub(crate) mtr_only: bool,
}

impl Layout {
    /// Compute a layout for a window size, font pixel height, metrics, and split ratios.
    pub(crate) fn compute(
        width: u32,
        height: u32,
        scale: u32,
        metrics: Metrics,
        split_x_ratio: f32,
        split_y_ratio: f32,
    ) -> Self {
        let w = i32::try_from(width.min(MAX_DIMENSION))
            .unwrap_or(MAX_DIMENSION as i32)
            .max(1);
        let mut h = i32::try_from(height.min(MAX_DIMENSION))
            .unwrap_or(MAX_DIMENSION as i32)
            .max(1);
        let max_height = (MAX_PIXELS / w.max(1) as usize).max(1) as i32;
        h = h.min(max_height);

        let s = font::ui_scale(scale);
        let bar_vpad = 4 * s;
        let bar_hpad = 5 * s;
        let button_h = metrics.button_h;
        let gap = metrics.button_gap;
        let tab_bar_h = (button_h + 2 * bar_vpad).max(metrics.header_h).min(h);
        let content_top = tab_bar_h;
        let content_h = (h - tab_bar_h).max(0);
        let mut buttons = [None; CONTROL_COUNT];
        let controls = [
            Control::Pause,
            Control::Span1m,
            Control::Span5m,
            Control::Span1h,
            Control::Span6h,
            Control::Span24h,
            Control::Span7d,
            Control::Reset,
            Control::Help,
        ];
        let group_gap = 10 * s;
        let span_gap = 2 * s;
        let wrap_limit =
            (w - bar_hpad - Self::header_right_extras(scale) - 80 * s - 12 * s).max(bar_hpad);
        let mut row_y = content_top + bar_vpad;
        let mut x = bar_hpad;
        let mut rows = 1_i32;
        for (index, control) in controls.into_iter().enumerate() {
            if x > bar_hpad && matches!(control, Control::Span1m | Control::Reset | Control::Help) {
                x += group_gap;
            }
            let width = control.preferred_width(scale);
            if x > bar_hpad && x + width > wrap_limit {
                x = bar_hpad;
                row_y += button_h + gap;
                rows += 1;
            }
            buttons[index] = Some(ButtonRect {
                control,
                rect: Rect::new(x, row_y, width, button_h),
            });
            let step_gap = if control.span().is_some() && control != Control::Span7d {
                span_gap
            } else {
                gap
            };
            x += width + step_gap;
        }

        let base_header_h = (button_h + 2 * bar_vpad).max(metrics.header_h);
        let header_h = (base_header_h + (rows - 1) * (button_h + gap)).min(content_h);
        let body_y = content_top + header_h;
        let body_h = (content_h - header_h).max(0);
        let tab_bar = Rect::new(0, 0, w, tab_bar_h);
        let header = Rect::new(0, content_top, w, header_h);
        let body = Rect::new(0, body_y, w, body_h);

        let (
            header_input,
            header_mtr,
            header_interval_text,
            header_interval_up,
            header_interval_down,
            header_dscp,
            header_packet_size,
        ) = Self::compute_header_controls(header, metrics, &buttons, scale);

        let min_left = (180 * s).min(w / 2);
        let min_right = (220 * s).min((w - min_left).max(0));
        let desired_left = ((w as f32) * split_x_ratio.clamp(0.20, 0.80)).round() as i32;
        let left_w = desired_left.clamp(min_left, (w - min_right).max(min_left));
        let right_w = (w - left_w).max(0);
        let min_top = (90 * s).min(body_h / 2);
        let min_bottom = (90 * s).min((body_h - min_top).max(0));
        let desired_top = ((body_h as f32) * split_y_ratio.clamp(0.20, 0.80)).round() as i32;
        let top_h = desired_top.clamp(min_top, (body_h - min_bottom).max(min_top));
        let bottom_h = (body_h - top_h).max(0);

        let stacked = s == 2 || w < 1100;
        let (graph_rect, stats, zoom_graph, v_divider_x, h_divider_y) = if stacked {
            let stats = Rect::new(0, body_y, w, top_h);
            let graph_rect = Rect::new(0, body_y + top_h, left_w, bottom_h);
            let zoom_graph = Rect::new(left_w, body_y + top_h, right_w, bottom_h);
            (graph_rect, stats, zoom_graph, left_w, body_y + top_h)
        } else {
            let graph_rect = Rect::new(0, body_y, left_w, body_h);
            let stats = Rect::new(left_w, body_y, right_w, top_h);
            let zoom_graph = Rect::new(left_w, body_y + top_h, right_w, bottom_h);
            (graph_rect, stats, zoom_graph, left_w, body_y + top_h)
        };

        let line_h = font::line_height(scale) as i32;
        let zoom_header_h = (line_h + 12 * s).min(bottom_h);
        let zoom_header = Rect::new(zoom_graph.x, zoom_graph.y, zoom_graph.width, zoom_header_h);
        let reset_w = font::text_width("Redefinir", scale).max(font::text_width("Reset", scale))
            as i32
            + 16 * s;
        let reset_h = (zoom_header_h - 4 * s).max(1);
        let zoom_reset = if zoom_header.width > reset_w + 8 * s {
            Rect::new(
                zoom_header.right() - 4 * s - reset_w,
                zoom_header.y + (zoom_header_h - reset_h) / 2,
                reset_w,
                reset_h,
            )
        } else {
            Rect::EMPTY
        };
        let zoom_graph_body = Rect::new(
            zoom_graph.x,
            zoom_header.bottom(),
            zoom_graph.width,
            (zoom_graph.height - zoom_header_h).max(0),
        );

        let (plot, data, axis) = compute_sub_graph(graph_rect, metrics, scale);
        let (zoom_plot, zoom_data, zoom_axis) = compute_sub_graph(zoom_graph_body, metrics, scale);

        Self {
            width: w,
            height: h,
            metrics,
            scale: font::ui_scale(scale) as u32,
            tab_bar,
            header,
            body,
            graph: graph_rect,
            stats,
            zoom_graph,
            zoom_header,
            zoom_reset,
            zoom_graph_body,
            zoom_plot,
            zoom_data,
            zoom_axis,
            v_divider_x,
            h_divider_y,
            plot,
            data,
            axis,
            buttons,
            header_input,
            header_mtr,
            header_interval_text,
            header_interval_up,
            header_interval_down,
            header_dscp,
            header_packet_size,
            mtr_only: false,
        }
    }

    fn compute_header_controls(
        header: Rect,
        metrics: Metrics,
        buttons: &[Option<ButtonRect>; CONTROL_COUNT],
        scale: u32,
    ) -> (Rect, Rect, Rect, Rect, Rect, Rect, Rect) {
        if header.is_empty() {
            return (
                Rect::EMPTY,
                Rect::EMPTY,
                Rect::EMPTY,
                Rect::EMPTY,
                Rect::EMPTY,
                Rect::EMPTY,
                Rect::EMPTY,
            );
        }
        let s = font::ui_scale(scale);
        let h_pad = 5 * s;
        let v_pad = 4 * s;
        let h = metrics.button_h.min((header.height - 2 * v_pad).max(1));
        let one_row = header.height <= metrics.button_h + 2 * v_pad;
        let y = if one_row {
            header.y + (header.height - h) / 2
        } else {
            header.y + v_pad + (metrics.button_h - h) / 2
        };
        let buttons_right = buttons
            .iter()
            .flatten()
            .filter(|b| b.rect.y < header.y + metrics.button_h + 2 * v_pad)
            .map(|b| b.rect.right())
            .max()
            .unwrap_or(header.x + h_pad);
        let min_x = buttons_right + 12 * s;
        let avail = (header.right() - h_pad - min_x).max(0);
        let extras = Self::header_right_extras(scale);
        if avail < 60 * s + extras {
            return (
                Rect::EMPTY,
                Rect::EMPTY,
                Rect::EMPTY,
                Rect::EMPTY,
                Rect::EMPTY,
                Rect::EMPTY,
                Rect::EMPTY,
            );
        }
        let w = (240 * s).min(avail - extras);
        let input = Rect::new(header.right() - h_pad - w, y, w, h);

        let gap = Self::header_gap(scale);
        let mtr_w = Self::mtr_toggle_width(scale);
        let mtr_x = input.x - gap - mtr_w;
        let mtr = if mtr_x >= buttons_right + 6 * s {
            Rect::new(mtr_x, input.y, mtr_w, input.height)
        } else {
            Rect::EMPTY
        };

        let interval_text = if !mtr.is_empty() {
            let width = Self::interval_text_width(scale);
            Rect::new(mtr.x - gap - width, input.y, width, input.height)
        } else {
            Rect::EMPTY
        };

        let (interval_up, interval_down) = if !interval_text.is_empty() {
            let width = Self::interval_arrow_width(scale);
            let up_h = (interval_text.height / 2).max(1);
            let up = Rect::new(interval_text.x - gap - width, interval_text.y, width, up_h);
            let down = Rect::new(
                up.x,
                up.bottom(),
                up.width,
                (interval_text.height - up.height).max(1),
            );
            (up, down)
        } else {
            (Rect::EMPTY, Rect::EMPTY)
        };

        let dscp = if !interval_up.is_empty() {
            let width = Self::dscp_width(scale);
            let x = interval_up.x - gap - width;
            if x >= header.x {
                Rect::new(x, input.y, width, input.height)
            } else {
                Rect::EMPTY
            }
        } else {
            Rect::EMPTY
        };

        let packet_size = if !dscp.is_empty() {
            let width = Self::packet_size_width(scale);
            let x = dscp.x - gap - width;
            if x >= header.x {
                Rect::new(x, dscp.y, width, dscp.height)
            } else {
                Rect::EMPTY
            }
        } else {
            Rect::EMPTY
        };

        (
            input,
            mtr,
            interval_text,
            interval_up,
            interval_down,
            dscp,
            packet_size,
        )
    }

    /// Switch the body geometry between the split graph/table layout and the
    /// full-window MTR table.
    pub(crate) fn set_mtr_only(&mut self, mtr_only: bool) {
        self.mtr_only = mtr_only;
        if mtr_only {
            self.stats = self.body;
            self.graph = Rect::EMPTY;
            self.plot = Rect::EMPTY;
            self.data = Rect::EMPTY;
            self.axis = Rect::EMPTY;
            self.zoom_graph = Rect::EMPTY;
            self.zoom_header = Rect::EMPTY;
            self.zoom_reset = Rect::EMPTY;
            self.zoom_graph_body = Rect::EMPTY;
            self.zoom_plot = Rect::EMPTY;
            self.zoom_data = Rect::EMPTY;
            self.zoom_axis = Rect::EMPTY;
            self.v_divider_x = 0;
            self.h_divider_y = 0;
        }
    }

    /// Collapse the bottom-right zoom/focus panel when no focus range is active.
    pub(crate) fn set_zoom_visible(&mut self, zoom_visible: bool, font_px: u32) {
        if self.mtr_only || zoom_visible {
            return;
        }
        let stacked = self.stats.x == 0 && self.stats.width == self.body.width;
        self.zoom_graph = Rect::EMPTY;
        self.zoom_header = Rect::EMPTY;
        self.zoom_reset = Rect::EMPTY;
        self.zoom_graph_body = Rect::EMPTY;
        self.zoom_plot = Rect::EMPTY;
        self.zoom_data = Rect::EMPTY;
        self.zoom_axis = Rect::EMPTY;
        if stacked {
            self.graph = Rect::new(0, self.graph.y, self.body.width, self.graph.height);
            let (plot, data, axis) = compute_sub_graph(self.graph, self.metrics, font_px);
            self.plot = plot;
            self.data = data;
            self.axis = axis;
            self.v_divider_x = 0;
        } else {
            self.stats = Rect::new(
                self.stats.x,
                self.body.y,
                self.stats.width,
                self.body.height,
            );
            self.h_divider_y = 0;
        }
    }

    fn packet_size_width(scale: u32) -> i32 {
        let s = font::ui_scale(scale);
        font::text_width("1472 B", scale) as i32 + 8 * s
    }

    fn dscp_width(scale: u32) -> i32 {
        let s = font::ui_scale(scale);
        font::text_width("DSCP 63", scale) as i32 + 8 * s
    }

    fn mtr_toggle_width(scale: u32) -> i32 {
        let s = font::ui_scale(scale);
        let label = font::text_width("MTR", scale) as i32;
        (label + 16 * s).max(30 * s)
    }

    fn interval_text_width(scale: u32) -> i32 {
        let s = font::ui_scale(scale);
        font::text_width("10.0 s", scale) as i32 + 4 * s
    }

    fn interval_arrow_width(scale: u32) -> i32 {
        16 * font::ui_scale(scale)
    }

    fn header_right_extras(scale: u32) -> i32 {
        Self::packet_size_width(scale)
            + Self::header_gap(scale)
            + Self::dscp_width(scale)
            + Self::header_gap(scale)
            + Self::interval_arrow_width(scale)
            + Self::header_gap(scale)
            + Self::interval_text_width(scale)
            + Self::header_gap(scale)
            + Self::mtr_toggle_width(scale)
            + Self::header_gap(scale)
    }

    fn header_gap(scale: u32) -> i32 {
        4 * font::ui_scale(scale)
    }

    #[cfg(test)]
    pub(crate) fn tab_layout(&self, count: usize) -> crate::ui::tabs::TabBarLayout {
        crate::ui::tabs::TabBarLayout::compute(self.tab_bar, self.metrics, self.scale, count)
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn header_input_rect(&self, _scale: u32) -> Rect {
        self.header_input
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn header_interval_text_rect(&self, _scale: u32) -> Rect {
        self.header_interval_text
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn header_interval_up_rect(&self, _scale: u32) -> Rect {
        self.header_interval_up
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn header_interval_down_rect(&self, _scale: u32) -> Rect {
        self.header_interval_down
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn header_dscp_rect(&self, _scale: u32) -> Rect {
        self.header_dscp
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn header_packet_size_rect(&self, _scale: u32) -> Rect {
        self.header_packet_size
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn header_mtr_rect(&self, _scale: u32) -> Rect {
        self.header_mtr
    }

    /// The button under a point, if any.
    pub(crate) fn hit_button(&self, x: i32, y: i32) -> Option<Control> {
        self.buttons
            .iter()
            .flatten()
            .find(|button| button.rect.contains(x, y))
            .map(|button| button.control)
    }

    /// Whether a point lies in the main graph plot area (including the Y strip).
    pub(crate) fn in_plot(&self, x: i32, y: i32) -> bool {
        self.plot.contains(x, y)
    }

    /// Whether a point lies in the zoomed graph plot area.
    pub(crate) fn in_zoom_plot(&self, x: i32, y: i32) -> bool {
        self.zoom_plot.contains(x, y)
    }

    /// Whether a point hits the draggable vertical divider.
    pub(crate) fn hit_v_divider(&self, x: i32, y: i32) -> bool {
        if self.mtr_only
            || self.v_divider_x <= 0
            || self.data.contains(x, y)
            || self.zoom_data.contains(x, y)
        {
            return false;
        }
        let tol = u32::try_from(4 * self.scale as i32).unwrap_or(0);
        y >= self.graph.y && y < self.body.bottom() && x.abs_diff(self.v_divider_x) <= tol
    }

    /// Whether a point hits the draggable horizontal divider.
    pub(crate) fn hit_h_divider(&self, x: i32, y: i32) -> bool {
        if self.mtr_only || self.h_divider_y <= self.stats.y {
            return false;
        }
        let tol = u32::try_from(4 * self.scale as i32).unwrap_or(0);
        x >= self.stats.x && x < self.stats.right() && y.abs_diff(self.h_divider_y) <= tol
    }
}

pub(crate) fn hop_visible_count(layout: &Layout, count: usize) -> usize {
    if count == 0 || layout.data.height <= 0 {
        return 0;
    }
    let capacity = (layout.data.height / layout.metrics.min_band_h.max(1)).max(1) as usize;
    count.min(capacity).max(1)
}

pub(crate) fn clamp_size(width: u32, height: u32) -> (u32, u32) {
    let width = width.clamp(1, MAX_DIMENSION);
    let max_height = (MAX_PIXELS / width.max(1) as usize).max(1) as u32;
    let height = height.clamp(1, MAX_DIMENSION).min(max_height);
    (width, height)
}
