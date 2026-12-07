//! Platform-neutral UI state machine and software rendering.
//!
//! The frozen surface is [`UiOptions`], [`UiEvent`], [`MouseButton`], [`Key`],
//! and the [`UiApp`] methods. Platform loops translate OS events into
//! [`UiEvent`], call [`UiApp::update`], draw into a [`Canvas`], and call
//! [`UiApp::after_draw`].
//!
//! Layout uses integer metrics from [`theme::Metrics`]; the graph and table
//! modules draw only through [`Canvas`]. The render path allocates only on user
//! actions (status text), never per frame.

pub mod canvas;
pub mod font;
mod font_outlines;
pub mod graph;
pub mod screenshot;
pub mod table;
pub mod tabs;
pub mod theme;

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use crate::config::{
    DEFAULT_DSCP, DEFAULT_PACKET_SIZE, DEFAULT_WINDOW_HEIGHT, DEFAULT_WINDOW_WIDTH, IpVersion,
    MAX_DSCP, MAX_INTERVAL_MS, MAX_PACKET_SIZE, MIN_INTERVAL_MS, MIN_PACKET_SIZE,
    MIN_WINDOW_HEIGHT, MIN_WINDOW_WIDTH,
};
use crate::i18n::{self, Lang};
use crate::model::{MonitorSource, RunState, Snapshot, ViewData, WindowHopStats};
use crate::state::{self, SavedSelection, SavedState, SavedTab};
use crate::timefmt::{MS_PER_DAY, MS_PER_HOUR, MS_PER_MINUTE};
use crate::ui::canvas::{Canvas, MAX_DIMENSION, MAX_PIXELS, Rect};
use crate::ui::table::{ButtonRect, CONTROL_COUNT, Control, FooterStatus, StatusKind};
use crate::ui::theme::{Metrics, Theme};
pub use theme::ThemeChoice;

/// Maximum number of host tabs in one process.
pub const MAX_TABS: usize = 8;

/// Hard bound on finished-tab stop threads retained while they finish.
///
/// Closing a tab stops its monitor on a background thread so a blocked probe
/// cannot freeze the window. Completed threads are reaped every UI tick; this
/// cap only matters if more than sixteen stops are still running at once (for
/// example a user closing tabs faster than a disk-bound history writer can
/// finalize), in which case the oldest is joined before another is spawned.
/// Without it a long-lived window could accumulate one thread handle per tab
/// ever closed.
const MAX_PENDING_STOPS: usize = 2 * MAX_TABS;

/// How long a transient status toast stays on screen.
const STATUS_TTL: Duration = Duration::from_secs(5);

/// How long the visual highlight halo around a clicked IP/PTR/ASN cell lasts.
const COPY_FLASH_DURATION: Duration = Duration::from_millis(550);

/// Wait this long after the last settings/tab change before writing the state
/// file, so dragging a divider or typing a font size does not write per frame.
const STATE_SAVE_DEBOUNCE: Duration = Duration::from_millis(600);

/// Host launcher used by the GUI to build a monitor for a new tab.
///
/// The closure receives a validated host string and returns the monitor source
/// for that tab. `main` supplies it so the UI never constructs engine configs.
pub type HostFactory = Arc<dyn Fn(&str) -> Result<Arc<dyn MonitorSource>, String> + Send + Sync>;

/// Window-management action requested by the custom titlebar controls.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowCommand {
    /// Minimize the OS window.
    Minimize,
    /// Toggle between maximized and restored state.
    ToggleMaximize,
    /// Restore the default client size.
    ResetSize(u32, u32),
    /// Close the OS window.
    Close,
}

/// Mouse button identifier shared by all platforms.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MouseButton {
    /// Primary button.
    Left,
    /// Secondary button.
    Right,
    /// Middle button.
    Middle,
}

/// Platform-neutral key identity.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    /// Escape.
    Escape,
    /// Space bar.
    Space,
    /// Left arrow.
    Left,
    /// Right arrow.
    Right,
    /// Up arrow.
    Up,
    /// Down arrow.
    Down,
    /// Help.
    F1,
    /// Printable character.
    Char(char),
    /// Plus (`+` or keypad plus).
    Plus,
    /// Minus (`-` or keypad minus).
    Minus,
    /// Enter/Return.
    Enter,
    /// Tab.
    Tab,
    /// Backspace; removes the character before the caret.
    Backspace,
    /// Delete; removes the character at the caret (the host field edits at the
    /// end, so it behaves like Backspace there).
    Delete,
}

/// One platform input event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UiEvent {
    /// Window resized to physical pixels.
    Resize {
        /// New width.
        width: u32,
        /// New height.
        height: u32,
    },
    /// Pointer moved.
    MouseMove {
        /// X coordinate.
        x: i32,
        /// Y coordinate.
        y: i32,
    },
    /// Pointer button pressed.
    MouseDown {
        /// X coordinate.
        x: i32,
        /// Y coordinate.
        y: i32,
        /// Button.
        button: MouseButton,
    },
    /// Pointer button released.
    MouseUp {
        /// X coordinate.
        x: i32,
        /// Y coordinate.
        y: i32,
        /// Button.
        button: MouseButton,
    },
    /// Wheel scrolled.
    Wheel {
        /// X coordinate.
        x: i32,
        /// Y coordinate.
        y: i32,
        /// Signed wheel delta.
        delta: i32,
    },
    /// Key pressed.
    Key {
        /// Key identity.
        key: Key,
    },
    /// Window close requested.
    Close,
    /// Window focus changed.
    Focus(bool),
}

/// Startup options passed to [`UiApp::new`].
#[derive(Clone, Debug)]
pub struct UiOptions {
    /// Dark or light theme.
    pub theme: ThemeChoice,
    /// Preferred IP protocol family (`auto`, `ipv4`, `ipv6`).
    pub ip_version: IpVersion,
    /// UI language.
    pub lang: crate::i18n::Lang,
    /// Integer UI scale: 1 or 2. Used only when `font_px` is `None`.
    pub scale: u32,
    /// Explicit font pixel height (`8..=32`); overrides `scale`.
    pub font_px: Option<u32>,
    /// Explicit layout zoom percentage (`75..=200`); defaults with `scale`.
    pub zoom_pct: Option<u32>,
    /// Restored main-graph split fraction, clamped to `0.20..=0.80`.
    pub split_x_ratio: Option<f32>,
    /// Restored table split fraction, clamped to `0.20..=0.80`.
    pub split_y_ratio: Option<f32>,
    /// Start in the full-window MTR table instead of the graph split.
    pub mtr_only: bool,
    /// Restored MTR-view state for each source, aligned with `sources`.
    ///
    /// Missing entries use [`Self::mtr_only`].
    pub mtr_only_tabs: Vec<bool>,
    /// Restored last integer timeframe in milliseconds.
    pub timeframe_ms: Option<u64>,
    /// Restored client-area width in physical pixels.
    pub window_width: Option<u32>,
    /// Restored client-area height in physical pixels.
    pub window_height: Option<u32>,
    /// Index of the initially active tab among `sources`.
    pub active_tab: usize,
    /// Restored hop selection for each source, aligned with `sources`.
    ///
    /// Missing entries and [`SavedSelection::Unspecified`] keep the normal
    /// target-hop default; `Cleared` restores the multi-hop view.
    pub selected_hops: Vec<SavedSelection>,
    /// When set, the UI writes pending settings and live tab state here.
    ///
    /// Loading happens in `main` before the UI is constructed; `None` disables
    /// automatic saving (used by tests, replay, demo, and screenshot modes).
    pub state_path: Option<PathBuf>,
    /// When set, the platform should write one PPM at this path.
    pub screenshot: Option<PathBuf>,
    /// Screenshot/auto-exit deadline.
    pub exit_after: Option<Duration>,
}

impl Default for UiOptions {
    fn default() -> Self {
        Self {
            theme: ThemeChoice::default(),
            ip_version: IpVersion::Auto,
            lang: crate::i18n::Lang::En,
            scale: 1,
            font_px: None,
            zoom_pct: None,
            split_x_ratio: None,
            split_y_ratio: None,
            mtr_only: false,
            mtr_only_tabs: Vec::new(),
            timeframe_ms: None,
            window_width: None,
            window_height: None,
            active_tab: 0,
            selected_hops: Vec::new(),
            state_path: None,
            screenshot: None,
            exit_after: None,
        }
    }
}

/// The six visible time-range presets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SpanPreset {
    /// One minute.
    Minute1,
    /// Five minutes.
    Minute5,
    /// One hour.
    Hour1,
    /// Six hours.
    Hour6,
    /// Twenty-four hours.
    Hour24,
    /// Seven days.
    Day7,
}

impl SpanPreset {
    /// Time span in milliseconds.
    pub(crate) const fn span_ms(self) -> u64 {
        match self {
            Self::Minute1 => MS_PER_MINUTE,
            Self::Minute5 => 5 * MS_PER_MINUTE,
            Self::Hour1 => MS_PER_HOUR,
            Self::Hour6 => 6 * MS_PER_HOUR,
            Self::Hour24 => 24 * MS_PER_HOUR,
            Self::Day7 => 7 * MS_PER_DAY,
        }
    }

    /// Match a span exactly against a preset.
    pub(crate) fn from_span(span_ms: u64) -> Option<Self> {
        [
            Self::Minute1,
            Self::Minute5,
            Self::Hour1,
            Self::Hour6,
            Self::Hour24,
            Self::Day7,
        ]
        .into_iter()
        .find(|preset| preset.span_ms() == span_ms)
    }
}

const DEFAULT_SPAN_MS: u64 = 5 * MS_PER_MINUTE;
const MIN_SPAN_MS: u64 = MS_PER_MINUTE;
const MIN_ZOOM_SPAN_MS: u64 = 2_000;
const DEFAULT_SPLIT_X: f32 = 0.50;
const DEFAULT_SPLIT_Y: f32 = 0.50;
// Keep the 7-day preset independent of the engine's retention configuration:
// the UI can display a week as soon as the core retains it.
const MAX_SPAN_MS: u64 = 7 * MS_PER_DAY;
const INTERVALS_MS: [u64; 10] = [100, 200, 250, 500, 1000, 2000, 2500, 5000, 7500, 10_000];
const PACKET_SIZES: [u16; 10] = [16, 32, 56, 64, 128, 256, 512, 1024, 1400, 1472];
const DSCP_PRESETS: [u8; 13] = [0, 8, 10, 16, 18, 24, 26, 32, 34, 40, 46, 48, 56];

fn ip_version_index(version: IpVersion) -> usize {
    match version {
        IpVersion::Auto => 0,
        IpVersion::V4 => 1,
        IpVersion::V6 => 2,
    }
}

fn compute_sub_graph(panel: Rect, metrics: Metrics, scale: u32) -> (Rect, Rect, Rect) {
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
    /// Content region between the header and the footer.
    pub(crate) body: Rect,
    /// Footer rectangle (always empty; reclaimed for graph/table real estate).
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) footer: Rect,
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
        // Leave room on the right for the host field and the interval/MTR
        // controls; wrapping a trailing button is cheaper than truncating the
        // host placeholder.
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
        let footer = Rect::EMPTY;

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

        // At 2x and at the narrow 1x minimum the nine-column table cannot fit
        // beside the graph: stack it across the full width and put the two
        // graphs side by side below it.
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
            Rect::new(zoom_header.x, zoom_header.y, 0, 0)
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
            footer,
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
            mtr_only: false,
        }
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
    ///
    /// In the desktop side-by-side layout the mini-MTR table expands vertically
    /// to reclaim the full right-hand height; in stacked/narrow layouts the main
    /// graph expands horizontally to reclaim the full bottom width.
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

    /// Width reserved for the inline ICMP packet-size pill.
    fn packet_size_width(scale: u32) -> i32 {
        let s = font::ui_scale(scale);
        font::text_width("1472 B", scale) as i32 + 8 * s
    }

    /// Width reserved for the inline DSCP/ToS pill.
    fn dscp_width(scale: u32) -> i32 {
        let s = font::ui_scale(scale);
        font::text_width("DSCP 63", scale) as i32 + 8 * s
    }

    /// Width reserved to the left of the host field for the MTR toggle.
    fn mtr_toggle_width(scale: u32) -> i32 {
        let s = font::ui_scale(scale);
        let label = font::text_width("MTR", scale) as i32;
        (label + 16 * s).max(30 * s)
    }

    /// Width reserved for the sampling-interval readout.
    fn interval_text_width(scale: u32) -> i32 {
        let s = font::ui_scale(scale);
        // `interval_ms` renders at most `10.0 s` or `250 ms`.
        font::text_width("10.0 s", scale) as i32 + 4 * s
    }

    /// Width of one stacked interval arrow button.
    fn interval_arrow_width(scale: u32) -> i32 {
        let s = font::ui_scale(scale);
        16 * s
    }

    /// Space the header must keep free to the left of the host field:
    /// packet size, DSCP, interval arrows, interval text, and the MTR toggle.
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

    /// The interactive tab-bar geometry for uniform tab count (used by tests).
    #[allow(dead_code)]
    pub(crate) fn tab_layout(&self, count: usize) -> tabs::TabBarLayout {
        tabs::TabBarLayout::compute(self.tab_bar, self.metrics, self.scale, count)
    }

    /// Host-entry input box positioned on the far-right of the control header bar.
    pub(crate) fn header_input_rect(&self, scale: u32) -> Rect {
        let header = self.header;
        if header.is_empty() {
            return Rect::EMPTY;
        }
        let s = font::ui_scale(scale);
        let h_pad = 5 * s;
        let v_pad = 4 * s;
        let h = self
            .metrics
            .button_h
            .min((header.height - 2 * v_pad).max(1));
        let one_row = header.height <= self.metrics.button_h + 2 * v_pad;
        let y = if one_row {
            header.y + (header.height - h) / 2
        } else {
            // Multi-row control bars keep the input and the interval/MTR
            // controls on the first row, above the wrapped trailing buttons.
            header.y + v_pad + (self.metrics.button_h - h) / 2
        };
        let buttons_right = self
            .buttons
            .iter()
            .flatten()
            .filter(|b| b.rect.y < header.y + self.metrics.button_h + 2 * v_pad)
            .map(|b| b.rect.right())
            .max()
            .unwrap_or(header.x + h_pad);
        let min_x = buttons_right + 12 * s;
        let avail = (header.right() - h_pad - min_x).max(0);
        let extras = Self::header_right_extras(scale);
        if avail < 60 * s + extras {
            return Rect::EMPTY;
        }
        // Give up field width before hiding the interval controls or the MTR
        // toggle; both stay visible whenever the header has room for them.
        let w = (240 * s).min(avail - extras);
        Rect::new(header.right() - h_pad - w, y, w, h)
    }

    /// The sampling-interval readout, immediately left of the MTR toggle.
    pub(crate) fn header_interval_text_rect(&self, scale: u32) -> Rect {
        let input = self.header_input_rect(scale);
        let mtr = self.header_mtr_rect(scale);
        if input.is_empty() || mtr.is_empty() {
            return Rect::EMPTY;
        }
        let gap = Self::header_gap(scale);
        let width = Self::interval_text_width(scale);
        Rect::new(mtr.x - gap - width, input.y, width, input.height)
    }

    /// The stacked interval-increase button, left of the interval readout.
    pub(crate) fn header_interval_up_rect(&self, scale: u32) -> Rect {
        let text = self.header_interval_text_rect(scale);
        if text.is_empty() {
            return Rect::EMPTY;
        }
        let width = Self::interval_arrow_width(scale);
        let height = (text.height / 2).max(1);
        Rect::new(
            text.x - Self::header_gap(scale) - width,
            text.y,
            width,
            height,
        )
    }

    /// The stacked interval-decrease button, left of the interval readout.
    pub(crate) fn header_interval_down_rect(&self, scale: u32) -> Rect {
        let up = self.header_interval_up_rect(scale);
        if up.is_empty() {
            return Rect::EMPTY;
        }
        let text = self.header_interval_text_rect(scale);
        Rect::new(
            up.x,
            up.bottom(),
            up.width,
            (text.height - up.height).max(1),
        )
    }

    /// Inline DSCP/ToS selector, immediately left of the interval arrows.
    pub(crate) fn header_dscp_rect(&self, scale: u32) -> Rect {
        let up = self.header_interval_up_rect(scale);
        let input = self.header_input_rect(scale);
        if up.is_empty() || input.is_empty() {
            return Rect::EMPTY;
        }
        let width = Self::dscp_width(scale);
        let x = up.x - Self::header_gap(scale) - width;
        if x < self.header.x {
            return Rect::EMPTY;
        }
        Rect::new(x, input.y, width, input.height)
    }

    /// Inline ICMP packet-size selector, immediately left of the DSCP selector.
    pub(crate) fn header_packet_size_rect(&self, scale: u32) -> Rect {
        let dscp = self.header_dscp_rect(scale);
        if dscp.is_empty() {
            return Rect::EMPTY;
        }
        let width = Self::packet_size_width(scale);
        let x = dscp.x - Self::header_gap(scale) - width;
        if x < self.header.x {
            return Rect::EMPTY;
        }
        Rect::new(x, dscp.y, width, dscp.height)
    }

    /// The `MTR` view toggle, immediately left of the host field.
    pub(crate) fn header_mtr_rect(&self, scale: u32) -> Rect {
        let input = self.header_input_rect(scale);
        if input.is_empty() {
            return Rect::EMPTY;
        }
        let s = font::ui_scale(scale);
        let width = Self::mtr_toggle_width(scale);
        let gap = 4 * s;
        let x = input.x - gap - width;
        let buttons_right = self
            .buttons
            .iter()
            .flatten()
            .filter(|b| b.rect.y < self.header.y + self.metrics.button_h + 8 * s)
            .map(|b| b.rect.right())
            .max()
            .unwrap_or(self.header.x);
        if x < buttons_right + 6 * s {
            return Rect::EMPTY;
        }
        Rect::new(x, input.y, width, input.height)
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
    ///
    /// The main graph owns its whole visible area: when the pointer is already
    /// showing the graph crosshair, the divider neither highlights nor accepts
    /// a drag. It can still be grabbed from the right-hand pane.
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

struct ViewKey {
    generation: u64,
    t0_ms: u64,
    t1_ms: u64,
    width: u32,
    hop_count: usize,
}

impl ViewKey {
    fn matches(&self, other: &Self) -> bool {
        self.generation == other.generation
            && self.t0_ms == other.t0_ms
            && self.t1_ms == other.t1_ms
            && self.width == other.width
            && self.hop_count == other.hop_count
    }
}

struct ViewCache {
    key: ViewKey,
    data: ViewData,
    /// Coarse minute counter used to re-check eviction for frozen windows.
    eviction_check: u64,
}

#[derive(Clone, Copy, Debug)]
enum DragMode {
    VDivider,
    HDivider,
    BothDividers,
    ZoomBrush {
        start_x: i32,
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
}

struct FocusStatsCache {
    generation: u64,
    t0_ms: u64,
    t1_ms: u64,
    stats: Vec<WindowHopStats>,
}

/// Per-tab monitor source plus that tab's own snapshot, view window, and
/// scroll state. Switching tabs never transfers view state between hosts.
struct Tab {
    source: Arc<dyn MonitorSource>,
    name: String,
    snapshot: Snapshot,
    last_generation: u64,
    view_cache: Option<ViewCache>,
    zoom_view_cache: Option<ViewCache>,
    focus_stats_cache: Option<FocusStatsCache>,
    view_end_ms: u64,
    view_span_ms: u64,
    zoom_range: Option<(u64, u64)>,
    /// Wheel-adjustable span for the live-tail detail window. Unlike
    /// `zoom_range`, this stays pinned to the view's right edge so the zoomed
    /// graph keeps advancing.
    zoom_span_ms: Option<u64>,
    follow: bool,
    selected_preset: Option<SpanPreset>,
    last_preset: SpanPreset,
    interval_request: Option<u64>,
    packet_size_request: Option<u16>,
    dscp_request: Option<u8>,
    hop_offset: usize,
    table_offset: usize,
    selected_row: Option<usize>,
    selected_hop: Option<usize>,
    auto_select_last: bool,
    /// This tab's full-window MTR table view instead of the graph/table split.
    mtr_only: bool,
    /// Selection restored from disk and not yet applicable (the deferred
    /// source can still have zero hop rows).
    pending_selection: Option<SavedSelection>,
    paused_override: Option<bool>,
    /// Last history error already shown as a toast for this tab.
    reported_history_error: Option<String>,
}

impl Tab {
    fn new(source: Arc<dyn MonitorSource>, timeframe_ms: u64) -> Self {
        // Read the generation before the snapshot: if a tick lands between the
        // two reads, the stale generation makes the next `update` refresh
        // again. Taking the snapshot first could record the newer generation
        // against older data and hide that tick until the next one.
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
            view_end_ms: end,
            view_span_ms: preset.span_ms(),
            zoom_range: None,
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
            reported_history_error: None,
        }
    }

    /// Apply a selection restored from `ui-state.conf`.
    ///
    /// A deferred tab initially has zero hop rows; keep a `Hop` selection
    /// pending until the first snapshot supplies the route. `Cleared` is
    /// applicable immediately because it does not depend on the hop list.
    fn apply_saved_selection(&mut self, selection: SavedSelection) {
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

    /// Re-read the source after activation or a generation change and
    /// reconcile every piece of state that depends on the new snapshot.
    fn refresh(&mut self, layout: &Layout) {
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

    /// Drop a pending interval/probe-param request once the monitor reports it.
    fn sync_interval_request(&mut self) {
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

    fn effective_packet_size(&self) -> u16 {
        self.packet_size_request
            .unwrap_or(self.snapshot.packet_size)
            .clamp(MIN_PACKET_SIZE, MAX_PACKET_SIZE)
    }

    fn effective_dscp(&self) -> u8 {
        self.dscp_request
            .unwrap_or(self.snapshot.dscp)
            .min(MAX_DSCP)
    }

    /// Drop cached aggregations after an explicit view change.
    fn invalidate_views(&mut self) {
        self.view_cache = None;
        self.zoom_view_cache = None;
    }

    /// Select an integer timeframe and return to the live edge.
    fn set_timeframe(&mut self, preset: SpanPreset) {
        self.invalidate_views();
        self.last_preset = preset;
        self.view_span_ms = preset.span_ms();
        self.selected_preset = Some(preset);
        self.follow = true;
        self.view_end_ms = clamp_end(&self.snapshot, self.snapshot.now_unix_ms);
        // Keep a custom zoom range only when it still overlaps the timeframe.
        if let Some((zt0, zt1)) = self.zoom_range {
            let t1 = self.view_end_ms;
            let t0 = t1.saturating_sub(self.view_span_ms);
            if zt1 <= t0 || zt0 >= t1 {
                self.zoom_range = None;
            } else {
                let clamped_t0 = zt0.max(t0);
                let clamped_t1 = zt1.min(t1);
                if clamped_t1.saturating_sub(clamped_t0) < MIN_ZOOM_SPAN_MS {
                    self.zoom_range = None;
                } else {
                    self.zoom_range = Some((clamped_t0, clamped_t1));
                }
            }
        }
    }

    fn sync_selected_hop(&mut self) {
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

    /// Effective `(t0_ms, t1_ms)` shown in the bottom-right zoomed graph.
    ///
    /// An explicit brush range wins. Otherwise the graph shows a live-tail
    /// detail window (20% of the main span, clamped to 10s..60s) whose span can
    /// be adjusted with the wheel without freezing the live edge.
    fn effective_zoom_range(&self) -> (u64, u64) {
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

fn default_selected_hop(snapshot: &Snapshot) -> Option<usize> {
    snapshot
        .target_index()
        .or_else(|| snapshot.hops.len().checked_sub(1))
}

/// UI application state; owns tabs, caches, the active view window, and the
/// shared window chrome.
pub struct UiApp {
    tabs: Vec<Tab>,
    closing: std::sync::Mutex<Vec<std::thread::JoinHandle<()>>>,
    active: Option<usize>,
    factory: Option<HostFactory>,
    input: String,
    input_active: bool,
    input_error: Option<String>,
    theme: ThemeChoice,
    ip_version: IpVersion,
    ip_menu_open: bool,
    ip_menu_index: usize,
    lang: Lang,
    language_menu_open: bool,
    language_menu_index: usize,
    scale: u32,
    font_px: u32,
    font_input: String,
    font_input_active: bool,
    size_input: String,
    size_input_active: bool,
    dscp_input: String,
    dscp_input_active: bool,
    clipboard_pending: Option<String>,
    copy_flash: Option<(table::CopyFlash, Instant)>,
    context_menu: Option<table::ContextMenuState>,
    whois: Option<table::WhoisModalState>,
    whois_rx: Option<mpsc::Receiver<crate::whois::WhoisResult>>,
    zoom_pct: u32,
    metrics: Metrics,
    split_x_ratio: f32,
    split_y_ratio: f32,
    layout: Layout,
    width: u32,
    height: u32,
    wants_quit: bool,
    window_command: Option<WindowCommand>,
    maximized: bool,
    needs_redraw: bool,
    hover: Option<(i32, i32)>,
    drag: Option<DragMode>,
    table_hover: Option<usize>,
    help_open: bool,
    settings_open: bool,
    /// Timeframe restored by `Reset` and inherited by new tabs.
    default_span_ms: u64,
    /// When set, settings and live host tabs are written here after changes.
    state_path: Option<PathBuf>,
    /// Set after any persisted change; cleared by a successful save.
    state_dirty: AtomicBool,
    /// When the last persisted change happened, for the write debounce.
    state_dirty_at: Option<Instant>,
    /// Last state write error, reported by `main` after shutdown.
    state_error: std::sync::Mutex<Option<String>>,
    footer_status: Option<FooterStatus>,
    /// When the current transient status was posted, for toast expiry.
    footer_status_at: Option<Instant>,
    screenshot: Option<PathBuf>,
    screenshot_written: bool,
    screenshot_result: Option<Result<(), String>>,
    exit_after: Option<Duration>,
    started: Instant,
    title_dirty: bool,
}

impl UiApp {
    /// Create the UI around one monitor source.
    pub fn new(source: Arc<dyn MonitorSource>, opts: UiOptions) -> Self {
        Self::with_factory(Some(source), opts, None)
    }

    /// Create the UI with an optional initial tab and an optional host factory.
    ///
    /// `None` for `initial` opens the empty launcher. `None` for `factory`
    /// disables host entry; the tab strip and input remain visible but inert.
    pub fn with_factory(
        initial: Option<Arc<dyn MonitorSource>>,
        opts: UiOptions,
        factory: Option<HostFactory>,
    ) -> Self {
        Self::with_sources(initial.into_iter().collect(), opts, factory)
    }

    /// Create the UI with zero or more initial tabs.
    ///
    /// Used at startup to restore the tabs recorded in `ui-state.conf`; the
    /// active index is clamped to the number of sources. `ui::MAX_TABS` caps
    /// the list, matching the tab strip.
    pub fn with_sources(
        initial: Vec<Arc<dyn MonitorSource>>,
        opts: UiOptions,
        factory: Option<HostFactory>,
    ) -> Self {
        let scale_hint = if opts.scale == 2 { 2 } else { 1 };
        let font_px = opts
            .font_px
            .unwrap_or(if scale_hint == 2 { 28 } else { 14 })
            .clamp(font::MIN_FONT_PX, font::MAX_FONT_PX);
        let scale = if font_px >= 22 { 2 } else { 1 };
        let zoom_pct = opts
            .zoom_pct
            .unwrap_or(if scale_hint == 2 { 200 } else { 100 })
            .clamp(75, 200);
        let metrics = Metrics::for_zoom(zoom_pct, font_px);
        let (width, height) = clamp_size(
            opts.window_width
                .unwrap_or(DEFAULT_WINDOW_WIDTH)
                .max(MIN_WINDOW_WIDTH),
            opts.window_height
                .unwrap_or(DEFAULT_WINDOW_HEIGHT)
                .max(MIN_WINDOW_HEIGHT),
        );
        let split_x_ratio = opts
            .split_x_ratio
            .unwrap_or(DEFAULT_SPLIT_X)
            .clamp(0.20, 0.80);
        let split_y_ratio = opts
            .split_y_ratio
            .unwrap_or(DEFAULT_SPLIT_Y)
            .clamp(0.20, 0.80);
        let default_span_ms = opts
            .timeframe_ms
            .and_then(SpanPreset::from_span)
            .map_or(DEFAULT_SPAN_MS, SpanPreset::span_ms);
        let persist = opts.state_path.is_some();
        let mut layout = Layout::compute(
            width,
            height,
            font_px,
            metrics,
            split_x_ratio,
            split_y_ratio,
        );
        let tabs: Vec<Tab> = initial
            .into_iter()
            .take(MAX_TABS)
            .enumerate()
            .map(|(index, source)| {
                let mut tab = Tab::new(source, default_span_ms);
                tab.mtr_only = opts
                    .mtr_only_tabs
                    .get(index)
                    .copied()
                    .unwrap_or(opts.mtr_only);
                if let Some(selection) = opts.selected_hops.get(index) {
                    tab.apply_saved_selection(*selection);
                }
                tab
            })
            .collect();
        let active = if tabs.is_empty() {
            None
        } else {
            Some(opts.active_tab.min(tabs.len() - 1))
        };
        if let Some(index) = active {
            layout.set_mtr_only(tabs[index].mtr_only);
            layout.set_zoom_visible(tabs[index].zoom_range.is_some(), font_px);
        }
        let input_active = active.is_none() && factory.is_some();
        Self {
            tabs,
            closing: std::sync::Mutex::new(Vec::new()),
            active,
            factory,
            input: String::new(),
            input_active,
            input_error: None,
            theme: opts.theme,
            ip_version: opts.ip_version,
            ip_menu_open: false,
            ip_menu_index: ip_version_index(opts.ip_version),
            lang: opts.lang,
            language_menu_open: false,
            language_menu_index: match opts.lang {
                Lang::En => 0,
                Lang::PtBr => 1,
            },
            scale,
            font_px,
            font_input: font_px.to_string(),
            font_input_active: false,
            size_input: DEFAULT_PACKET_SIZE.to_string(),
            size_input_active: false,
            dscp_input: DEFAULT_DSCP.to_string(),
            dscp_input_active: false,
            clipboard_pending: None,
            copy_flash: None,
            context_menu: None,
            whois: None,
            whois_rx: None,
            zoom_pct,
            metrics,
            split_x_ratio,
            split_y_ratio,
            layout,
            width,
            height,
            wants_quit: false,
            window_command: None,
            maximized: false,
            needs_redraw: true,
            hover: None,
            drag: None,
            table_hover: None,
            help_open: false,
            settings_open: false,
            default_span_ms,
            state_path: opts.state_path,
            state_dirty: AtomicBool::new(persist),
            state_dirty_at: persist.then(Instant::now),
            state_error: std::sync::Mutex::new(None),
            footer_status: None,
            footer_status_at: None,
            screenshot: opts.screenshot,
            screenshot_written: false,
            screenshot_result: None,
            exit_after: opts.exit_after,
            started: Instant::now(),
            title_dirty: true,
        }
    }

    /// Create the empty host launcher.
    pub fn empty(opts: UiOptions, factory: Option<HostFactory>) -> Self {
        Self::with_factory(None, opts, factory)
    }

    /// Handle one platform event; returns whether a redraw is needed.
    pub fn handle(&mut self, event: UiEvent) -> bool {
        match event {
            UiEvent::Resize { width, height } => {
                let (min_width, min_height) = self.minimum_window_size();
                let (width, height) = clamp_size(width.max(min_width), height.max(min_height));
                let changed = width != self.width || height != self.height;
                self.width = width;
                self.height = height;
                self.recompute_layout();
                self.clamp_scroll();
                self.needs_redraw = true;
                if changed {
                    self.mark_state_dirty();
                }
                true
            }
            UiEvent::MouseMove { x, y } => self.on_mouse_move(x, y),
            UiEvent::MouseDown { x, y, button } => self.on_mouse_down(x, y, button),
            UiEvent::MouseUp { x, y, button } => self.on_mouse_up(x, y, button),
            UiEvent::Wheel { x, y, delta } => self.on_wheel(x, y, delta),
            UiEvent::Key { key } => self.on_key(key),
            UiEvent::Close => {
                self.wants_quit = true;
                false
            }
            UiEvent::Focus(focused) => {
                if !focused {
                    self.hover = None;
                    self.table_hover = None;
                    self.drag = None;
                    self.input_active = false;
                    self.input_error = None;
                    self.context_menu = None;
                    self.blur_probe_inputs();
                    if self.font_input_active {
                        self.font_input_active = false;
                        self.commit_font_input();
                    }
                }
                self.needs_redraw = true;
                true
            }
        }
    }

    /// Poll every tab's monitor generation and the deadline; returns whether a
    /// redraw is needed.
    ///
    /// Polling all tabs (not just the active one) keeps every tab's elapsed
    /// timer ticking live in the tab strip and keeps background snapshots fresh
    /// so switching tabs swaps instantly without waiting for a reload.
    pub fn update(&mut self) -> bool {
        self.reap_stop_threads();
        let lang = self.lang;
        let mut history_status: Option<(String, StatusKind)> = None;
        for tab in &mut self.tabs {
            let generation = tab.source.generation();
            if generation != tab.last_generation {
                tab.refresh(&self.layout);
                self.needs_redraw = true;
            }
            // Recording/replay failures are toast-only. Compare by reference so
            // steady-state ticks never allocate when a persistent error is set.
            if tab.snapshot.history_error != tab.reported_history_error {
                if let Some(error) = tab.snapshot.history_error.as_deref() {
                    let text = if tab.snapshot.state.is_replay() {
                        i18n::replay_error(lang, error)
                    } else {
                        i18n::recording_stopped(lang, error)
                    };
                    history_status = Some((text, StatusKind::Error));
                }
                tab.reported_history_error
                    .clone_from(&tab.snapshot.history_error);
            }
        }
        if let Some((text, kind)) = history_status {
            self.set_status(text, kind);
            self.needs_redraw = true;
        }
        // Poll an in-flight WHOIS lookup without blocking the UI thread.
        if let Some(rx) = self.whois_rx.as_ref() {
            match rx.try_recv() {
                Ok(result) => {
                    if let Some(modal) = self.whois.as_mut() {
                        if modal.ip == result.ip {
                            modal.server = result.server;
                            modal.lines = result.lines;
                            modal.is_error = result.is_error;
                            modal.loading = false;
                            modal.scroll = 0;
                        }
                    }
                    self.whois_rx = None;
                    self.needs_redraw = true;
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    if let Some(modal) = self.whois.as_mut() {
                        if modal.loading {
                            modal.loading = false;
                            modal.is_error = true;
                            modal.lines = vec!["WHOIS lookup cancelled".to_string()];
                        }
                    }
                    self.whois_rx = None;
                    self.needs_redraw = true;
                }
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
        // Drive the brief copy-to-clipboard highlight halo fade smoothly.
        if let Some((_, started)) = self.copy_flash {
            if started.elapsed() >= COPY_FLASH_DURATION {
                self.copy_flash = None;
            }
            self.needs_redraw = true;
        }
        // The platform only calls `after_draw` after a blit. Keep a frame
        // pending near the deadline so screenshot/auto-exit timers fire even
        // when no data changes; away from the deadline this costs nothing.
        if self.exit_after.is_some_and(|deadline| {
            self.started
                .elapsed()
                .saturating_add(Duration::from_millis(100))
                >= deadline
        }) {
            self.needs_redraw = true;
        }
        // Expire a transient status toast even if no other event arrives.
        if self
            .footer_status_at
            .is_some_and(|posted| posted.elapsed() >= STATUS_TTL)
        {
            self.footer_status = None;
            self.footer_status_at = None;
            self.needs_redraw = true;
        }
        // Persist settings and the current tab list after a short quiet period.
        // The timer tick keeps running while the window is idle, so a change
        // made just before the user walks away is still written.
        if self.state_path.is_some()
            && self.state_dirty.load(Ordering::SeqCst)
            && self
                .state_dirty_at
                .is_some_and(|changed| changed.elapsed() >= STATE_SAVE_DEBOUNCE)
        {
            // Attempt once per dirty cycle; a permanently unwritable config
            // path is retried on the next user edit or on shutdown rather than
            // hammering disk every 600 ms.
            let _ = self.save_state();
            self.state_dirty_at = None;
        }
        self.needs_redraw
    }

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
        let overlay_open = self.help_open
            || self.settings_open
            || self.whois.is_some()
            || self.context_menu.is_some();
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
            let zoom_highlight = tab.zoom_range;
            let (zoom_t0, zoom_t1) = tab.effective_zoom_range();
            let paused = tab
                .paused_override
                .unwrap_or(tab.snapshot.state == RunState::Paused);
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
                    view,
                    zoom_view,
                    focus_stats,
                    copy_flash,
                    zoom_highlight,
                    zoom_t0,
                    zoom_t1,
                    hover: if overlay_open { None } else { self.hover },
                    dragging_v: matches!(
                        self.drag,
                        Some(DragMode::VDivider | DragMode::BothDividers)
                    ),
                    dragging_h: matches!(
                        self.drag,
                        Some(DragMode::HDivider | DragMode::BothDividers)
                    ),
                    hop_offset: tab.hop_offset,
                    table_offset: tab.table_offset,
                    selected_row: tab.selected_row,
                    selected_hop: tab.selected_hop,
                    table_hover: if overlay_open { None } else { self.table_hover },
                    paused,
                    follow: tab.follow,
                    selected_preset: tab.selected_preset,
                    help_open: self.help_open,
                };
                let outcome = frame.draw();
                // The MTR table replaces the graph without touching per-tab
                // view state. Its frame outcome has no graph geometry, so keep
                // the graph scroll offset for the round-trip back.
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
            // Host-entry box on the far-right of the second (control) bar.
            let input_rect = self.host_input_rect();
            tabs::draw_input(
                canvas,
                theme,
                self.layout.metrics,
                self.font_px,
                input_rect,
                self.input.as_str(),
                self.input_active,
                self.input_error.is_some(),
                self.factory.is_some(),
                self.lang,
            );
            let active_hover = (!overlay_open).then_some(self.hover).flatten();
            let mtr_rect = self.layout.header_mtr_rect(self.font_px);
            tabs::draw_mtr_toggle(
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
            tabs::draw_interval_controls(
                canvas,
                theme,
                self.layout.header_interval_text_rect(self.font_px),
                self.layout.header_interval_up_rect(self.font_px),
                self.layout.header_interval_down_rect(self.font_px),
                interval_ms,
                self.font_px,
                active_hover,
            );
            {
                use std::fmt::Write as _;
                let size_rect = self.layout.header_packet_size_rect(self.font_px);
                let mut size_buf = font::TextBuf::<16>::new();
                let _ = write!(size_buf, "{packet_size} B");
                tabs::draw_probe_param_box(
                    canvas,
                    theme,
                    size_rect,
                    self.font_px,
                    size_buf.as_str(),
                    self.size_input.as_str(),
                    self.size_input_active,
                    packet_size != DEFAULT_PACKET_SIZE,
                    active_hover.is_some_and(|(hx, hy)| size_rect.contains(hx, hy)),
                );
                let dscp_rect = self.layout.header_dscp_rect(self.font_px);
                let mut dscp_buf = font::TextBuf::<16>::new();
                let _ = write!(dscp_buf, "DSCP {dscp}");
                tabs::draw_probe_param_box(
                    canvas,
                    theme,
                    dscp_rect,
                    self.font_px,
                    dscp_buf.as_str(),
                    self.dscp_input.as_str(),
                    self.dscp_input_active,
                    dscp != DEFAULT_DSCP,
                    active_hover.is_some_and(|(hx, hy)| dscp_rect.contains(hx, hy)),
                );
            }
        } else {
            let launcher_area = self.launcher_area();
            tabs::draw_launcher(
                canvas,
                theme,
                launcher_area,
                self.layout.metrics,
                self.font_px,
                self.factory.is_some(),
                self.lang,
            );
            let input_rect = self.host_input_rect();
            tabs::draw_input(
                canvas,
                theme,
                self.layout.metrics,
                self.font_px,
                input_rect,
                self.input.as_str(),
                self.input_active,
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
                    table::draw_tooltip(canvas, theme, hx, hy, tip, self.font_px);
                } else if self.active.is_some()
                    && self
                        .layout
                        .header_packet_size_rect(self.font_px)
                        .contains(hx, hy)
                {
                    table::draw_tooltip(
                        canvas,
                        theme,
                        hx,
                        hy,
                        i18n::PACKET_SIZE_TIP.get(self.lang),
                        self.font_px,
                    );
                } else if self.active.is_some()
                    && self.layout.header_dscp_rect(self.font_px).contains(hx, hy)
                {
                    table::draw_tooltip(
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
                                table::draw_tooltip(canvas, theme, hx, hy, tip, self.font_px);
                            }
                        }
                        table::TableTooltip::Ecmp(hop) => {
                            let mut tip = font::TextBuf::<256>::new();
                            if let Some(text) = self.ecmp_tooltip_text(hop, &mut tip) {
                                table::draw_tooltip(canvas, theme, hx, hy, text, self.font_px);
                            }
                        }
                    }
                }
            }
        }
        table::draw_status_toast(
            canvas,
            theme,
            &self.layout,
            self.font_px,
            self.footer_status.as_ref(),
        );
        if let Some(menu) = self.context_menu.as_ref() {
            table::draw_context_menu(canvas, theme, menu, self.font_px, self.hover, self.lang);
        }
        if self.settings_open {
            let popover = self.settings_popover();
            tabs::draw_settings_popover(
                canvas,
                theme,
                self.font_px,
                popover,
                self.font_input.as_str(),
                self.font_input_active,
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
            table::draw_help(
                canvas,
                theme,
                &self.layout,
                self.font_px,
                self.hover,
                self.lang,
            );
        }
        if let Some(modal) = self.whois.as_ref() {
            table::draw_whois_modal(
                canvas,
                theme,
                &self.layout,
                self.font_px,
                modal,
                self.hover,
                self.lang,
            );
        }
        self.needs_redraw = false;
    }

    /// Record a transient status toast shown over the body for a few seconds.
    fn set_status(&mut self, text: String, kind: StatusKind) {
        self.footer_status = Some(FooterStatus { text, kind });
        self.footer_status_at = Some(Instant::now());
    }

    /// Mark settings or the tab set as changed for the next state write.
    fn mark_state_dirty(&mut self) {
        if self.state_path.is_some() {
            self.state_dirty.store(true, Ordering::SeqCst);
            self.state_dirty_at = Some(Instant::now());
        }
    }

    /// Build the persisted subset: settings and live tab targets only.
    fn persisted_state(&self) -> SavedState {
        let active_index = self.active.unwrap_or(0);
        let mut tabs = Vec::with_capacity(self.tabs.len().min(MAX_TABS));
        let mut active_tab = 0;
        for (index, tab) in self.tabs.iter().enumerate() {
            if tabs.len() >= MAX_TABS {
                break;
            }
            if tab.source.is_replay() {
                continue;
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

    /// Write the pending state once; returns whether nothing remains pending.
    fn save_state(&self) -> bool {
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
    ///
    /// `main` reports this once after shutdown; monitoring itself continues
    /// normally when the settings file cannot be written.
    pub fn state_error(&self) -> Option<String> {
        crate::util::lock_recover(&self.state_error).clone()
    }

    fn launcher_area(&self) -> Rect {
        Rect::new(
            0,
            self.layout.tab_bar.bottom(),
            self.layout.width,
            (self.layout.height - self.layout.tab_bar.bottom()).max(0),
        )
    }

    fn host_input_rect(&self) -> Rect {
        if self.active.is_some() {
            self.layout.header_input_rect(self.font_px)
        } else {
            tabs::LauncherLayout::compute(self.launcher_area(), self.layout.metrics, self.font_px)
                .input
        }
    }

    fn tab_bar_geometry(&self) -> tabs::TabBarLayout {
        let count = self.tabs.len().min(MAX_TABS);
        let mut desired = [0_i32; MAX_TABS];
        let mut timer_buf = font::TextBuf::<32>::new();
        for (i, tab) in self.tabs.iter().take(count).enumerate() {
            let elapsed_ms = tab
                .snapshot
                .now_unix_ms
                .saturating_sub(tab.snapshot.started_unix_ms);
            let timer = timer_buf.duration(elapsed_ms);
            desired[i] = tabs::TabBarLayout::preferred_tab_width(
                self.layout.metrics,
                self.font_px,
                &tab.name,
                timer,
            );
        }
        tabs::TabBarLayout::compute_with_widths(
            self.layout.tab_bar,
            self.layout.metrics,
            self.font_px,
            &desired[..count],
        )
    }

    fn settings_popover(&self) -> tabs::SettingsPopoverLayout {
        let geometry = self.tab_bar_geometry();
        tabs::SettingsPopoverLayout::compute(
            geometry.settings,
            self.layout.tab_bar,
            self.layout.width,
            self.layout.height,
            self.font_px,
        )
    }

    /// Recompute the integer layout for the current size, font, and view mode.
    fn recompute_layout(&mut self) {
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

    fn apply_display_settings(&mut self) {
        self.scale = if self.font_px >= 22 { 2 } else { 1 };
        self.metrics = Metrics::for_zoom(self.zoom_pct, self.font_px);
        self.recompute_layout();
        self.clamp_scroll();
        self.needs_redraw = true;
        self.mark_state_dirty();
    }

    /// Restore every persisted UI preference to its compiled default.
    ///
    /// Monitors keep running: this does not close tabs or discard their
    /// measured data. It resets the shared display settings, each tab's
    /// timeframe/zoom, and the window back to the default size.
    fn reset_settings(&mut self) -> bool {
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
        self.size_input_active = false;
        self.dscp_input_active = false;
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

    fn commit_font_input(&mut self) {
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

    /// Take any pending OS window command requested by the custom titlebar buttons.
    pub fn take_window_command(&mut self) -> Option<WindowCommand> {
        self.window_command.take()
    }

    /// Take any pending plain-text clipboard write requested by a copy action.
    pub fn take_clipboard_text(&mut self) -> Option<String> {
        self.clipboard_pending.take()
    }

    /// Update whether the OS window is currently maximized (for the restore icon).
    pub fn set_maximized(&mut self, maximized: bool) {
        if self.maximized != maximized {
            self.maximized = maximized;
            self.needs_redraw = true;
        }
    }

    /// Whether a client-area coordinate lies in an empty draggable caption area
    /// (either the top tab bar or the second control bar).
    pub fn is_draggable_caption(&self, x: i32, y: i32) -> bool {
        // Blocking overlays must receive clicks that dismiss them. Text input
        // focus (including the fresh launcher's auto-focused host field) does
        // NOT block dragging empty titlebar space so the very first click can
        // move the window natively.
        if self.settings_open
            || self.help_open
            || self.whois.is_some()
            || self.context_menu.is_some()
        {
            return false;
        }
        if self.layout.tab_bar.contains(x, y) {
            let geometry = self.tab_bar_geometry();
            return geometry.is_draggable(x, y);
        }
        if self.active.is_some() && self.layout.header.contains(x, y) {
            return self.layout.hit_button(x, y).is_none()
                && !self.host_input_rect().contains(x, y)
                && !self.layout.header_mtr_rect(self.font_px).contains(x, y)
                && !self
                    .layout
                    .header_packet_size_rect(self.font_px)
                    .contains(x, y)
                && !self.layout.header_dscp_rect(self.font_px).contains(x, y)
                && !self
                    .layout
                    .header_interval_text_rect(self.font_px)
                    .contains(x, y)
                && !self
                    .layout
                    .header_interval_up_rect(self.font_px)
                    .contains(x, y)
                && !self
                    .layout
                    .header_interval_down_rect(self.font_px)
                    .contains(x, y);
        }
        false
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
        let active_hover = (!self.help_open
            && !self.settings_open
            && self.whois.is_none()
            && self.context_menu.is_none())
        .then_some(self.hover)
        .flatten();
        let mut tooltip: Option<usize> = None;
        let mut timer_buf = font::TextBuf::<32>::new();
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

    /// Result of the most recent screenshot attempt, if one was requested.
    pub fn screenshot_result(&self) -> Option<Result<(), String>> {
        self.screenshot_result.clone()
    }

    /// Whether the platform loop should terminate.
    pub fn wants_quit(&self) -> bool {
        self.wants_quit
    }

    /// Whether the next frame needs painting.
    pub fn needs_redraw(&self) -> bool {
        self.needs_redraw
    }

    /// The validated integer UI scale (1 or 2).
    pub fn scale(&self) -> u32 {
        self.scale
    }

    /// Current client-area size in physical pixels.
    pub fn window_size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    /// The language currently shown by the interface.
    pub fn language(&self) -> Lang {
        self.lang
    }

    /// Smallest usable window size in physical pixels for the current scale.
    ///
    /// The tab strip is added on top of the documented content minimum, so a
    /// 900x600 window still has 600 pixels below the strip at 1x and 1280x820
    /// at 2x. The graph and eleven-column table stack vertically at 2x rather
    /// than being crushed.
    pub fn minimum_window_size(&self) -> (u32, u32) {
        let strip = u32::try_from(self.layout.tab_bar.height).unwrap_or(0);
        if self.scale == 2 {
            (
                DEFAULT_WINDOW_WIDTH,
                DEFAULT_WINDOW_HEIGHT.saturating_add(strip),
            )
        } else {
            (MIN_WINDOW_WIDTH, MIN_WINDOW_HEIGHT.saturating_add(strip))
        }
    }

    /// Current active tab name for the OS window title (ASCII-safe, bounded).
    ///
    /// Control characters are removed, surrounding whitespace is trimmed, and
    /// the result is capped at 120 UTF-8 bytes without splitting a character.
    /// With no tab open (the empty launcher) this returns an empty string and
    /// the platform uses the product name alone.
    pub fn target_name(&self) -> String {
        const MAX_BYTES: usize = 120;
        let target = match self.active_tab() {
            Some(tab) => tab.snapshot.target.as_str(),
            None => return String::new(),
        };
        let mut name = String::with_capacity(target.len().min(MAX_BYTES));
        for character in target.chars() {
            if character.is_control() {
                continue;
            }
            if name.len() + character.len_utf8() > MAX_BYTES {
                break;
            }
            name.push(character);
        }
        name.trim().to_string()
    }

    /// Return a new window title once after the active tab changes.
    ///
    /// Platform loops call this on their timer tick and only touch the OS
    /// window when the title actually changed, so a static session performs no
    /// per-frame title allocation.
    pub fn take_title_update(&mut self) -> Option<String> {
        if !self.title_dirty {
            return None;
        }
        self.title_dirty = false;
        Some(self.target_name())
    }

    /// Number of open host tabs.
    pub fn tab_count(&self) -> usize {
        self.tabs.len()
    }

    /// Stop every tab's monitor concurrently with one overall wait.
    ///
    /// `Monitor::stop` joins workers with its own bounded budget (~2 s). A
    /// sequential loop would multiply that budget by the tab count (up to 16 s
    /// at `MAX_TABS`), so one scoped thread per tab runs the stops in parallel
    /// and the process exit stays near a single budget. Safe to call more than
    /// once.
    pub fn stop_all(&self) {
        // Capture the final settings/tab list even when the window closes
        // before the debounce timer fires or a route shrink cleared a hop
        // selection without another dirty event. A write failure is reported
        // by `state_error()` and never blocks shutdown.
        if self.state_path.is_some() {
            self.state_dirty.store(true, Ordering::SeqCst);
        }
        let _ = self.save_state();
        std::thread::scope(|scope| {
            let mut handles = Vec::with_capacity(self.tabs.len());
            let mut fallback = Vec::new();
            for tab in &self.tabs {
                // `Scope::spawn` panics when the OS refuses another thread.
                // Shutdown must still finalize every tab, so use the fallible
                // builder and stop any tab whose thread could not be created
                // synchronously instead.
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
        // Tabs closed earlier are already stopping on their own threads. Join
        // them here so a history file is finalized before process exit; the
        // stops overlap, so this does not multiply the worker budget.
        let closing = {
            let mut closing = crate::util::lock_recover(&self.closing);
            std::mem::take(&mut *closing)
        };
        for handle in closing {
            let _ = handle.join();
        }
    }

    /// Join completed stop threads without blocking on running ones.
    ///
    /// Called on every UI tick; a normal close finishes in milliseconds, so
    /// this is usually a no-op on an empty vector and always non-blocking.
    fn reap_stop_threads(&self) {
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

    /// Retain a closed tab's stop thread under the bounded pending cap.
    ///
    /// Already-finished handles are reaped first without blocking. If the cap
    /// is still full, the oldest still-running stop is joined before the new
    /// handle is stored; that can wait for at most one stop thread's own
    /// bounded shutdown, and only in the pathological case where many closes
    /// overlap.
    fn record_stop_thread(&self, handle: std::thread::JoinHandle<()>) {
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

    fn active_tab(&self) -> Option<&Tab> {
        self.active.and_then(|index| self.tabs.get(index))
    }

    fn active_tab_mut(&mut self) -> Option<&mut Tab> {
        self.active.and_then(move |index| self.tabs.get_mut(index))
    }

    fn ensure_view(&mut self, width: u32) {
        let Some(tab) = self.active_tab_mut() else {
            return;
        };
        let span = if tab.follow {
            tab.view_span_ms.max(MIN_SPAN_MS)
        } else {
            // Historical windows use a whole number of output columns so a
            // pixel drag can shift cached buckets exactly (see `view_reusing`).
            column_aligned_span(tab.view_span_ms.max(MIN_SPAN_MS), width)
        };
        let quantized = tab.follow && span >= VIEW_SNAP_MIN_SPAN_MS;
        let t1 = if tab.follow {
            snapped_view_end(tab, tab.view_end_ms, span, width)
        } else {
            tab.view_end_ms
        };
        let t0 = t1.saturating_sub(span);
        // Long following views only change when a pixel column is filled;
        // short views are cheap to rebuild per tick and keep generation-based
        // invalidation. Frozen views only need a periodic eviction check while
        // their left edge can still be overtaken by the retained ring.
        let generation = if quantized || !tab.follow {
            0
        } else {
            tab.last_generation
        };
        // A frozen window entirely inside the retained span cannot change:
        // only the oldest samples can be evicted, so re-checking every minute
        // would rebuild identical pixels. Once the window start crosses the
        // retention boundary, the periodic check picks up the shrinking edge.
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
            // Follow views only reuse buckets while their left edge is still
            // inside the measured retention window; otherwise an evicted tick
            // would linger in the shifted copy. Frozen views already carry a
            // per-minute eviction epoch in the cache key.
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

    fn ensure_zoom_view(&mut self, width: u32) {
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

    fn ensure_focus_stats(&mut self) {
        let Some(tab) = self.active_tab_mut() else {
            return;
        };
        let Some((t0, t1)) = tab.zoom_range else {
            tab.focus_stats_cache = None;
            return;
        };
        let generation = tab.last_generation;
        let hit = tab.focus_stats_cache.as_ref().is_some_and(|cache| {
            cache.generation == generation && cache.t0_ms == t0 && cache.t1_ms == t1
        });
        if !hit {
            if let Some(stats) = tab.source.window_stats(t0, t1) {
                tab.focus_stats_cache = Some(FocusStatsCache {
                    generation,
                    t0_ms: t0,
                    t1_ms: t1,
                    stats,
                });
            } else {
                tab.focus_stats_cache = None;
            }
        }
    }

    fn apply_zoom_brush(&mut self, x0: i32, x1: i32) {
        let data = self.layout.data;
        let Some(tab) = self.active_tab_mut() else {
            return;
        };
        if data.width <= 1 {
            return;
        }
        let was_hidden = tab.zoom_range.is_none();
        let left = x0.min(x1).clamp(data.x, data.right());
        let right = x0.max(x1).clamp(data.x, data.right());
        let span = tab.view_span_ms.max(MIN_SPAN_MS);
        let t1 = tab.view_end_ms;
        let t0 = t1.saturating_sub(span);
        let width = i64::from(data.width.max(1));
        let f0 = i64::from((left - data.x).clamp(0, data.width));
        let f1 = i64::from((right - data.x).clamp(0, data.width));
        let mut zt0 = t0.saturating_add((u128::from(span) * f0 as u128 / width as u128) as u64);
        let mut zt1 = t0.saturating_add((u128::from(span) * f1 as u128 / width as u128) as u64);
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

    fn on_mouse_move(&mut self, x: i32, y: i32) -> bool {
        self.hover = Some((x, y));
        self.table_hover = self.active_tab().and_then(|tab| {
            table::table_row_at(&self.layout, tab.table_offset, &tab.snapshot, x, y)
        });
        if let Some(drag) = self.drag {
            match drag {
                DragMode::VDivider => {
                    let body_w = self.layout.body.width.max(1) as f32;
                    self.split_x_ratio = (x as f32 / body_w).clamp(0.20, 0.80);
                    self.recompute_layout();
                    self.clamp_scroll();
                    self.mark_state_dirty();
                }
                DragMode::HDivider => {
                    let body_h = self.layout.body.height.max(1) as f32;
                    let rel_y = (i64::from(y) - i64::from(self.layout.body.y)) as f32;
                    self.split_y_ratio = (rel_y / body_h).clamp(0.20, 0.80);
                    self.recompute_layout();
                    self.clamp_scroll();
                    self.mark_state_dirty();
                }
                DragMode::BothDividers => {
                    let body_w = self.layout.body.width.max(1) as f32;
                    let body_h = self.layout.body.height.max(1) as f32;
                    let rel_y = (i64::from(y) - i64::from(self.layout.body.y)) as f32;
                    self.split_x_ratio = (x as f32 / body_w).clamp(0.20, 0.80);
                    self.split_y_ratio = (rel_y / body_h).clamp(0.20, 0.80);
                    self.recompute_layout();
                    self.clamp_scroll();
                    self.mark_state_dirty();
                }
                DragMode::ZoomBrush { start_x, mut moved } => {
                    let delta_pixels = i64::from(x) - i64::from(start_x);
                    if delta_pixels.unsigned_abs() >= 4 {
                        moved = true;
                    }
                    if moved {
                        self.apply_zoom_brush(start_x, x);
                    }
                    self.drag = Some(DragMode::ZoomBrush { start_x, moved });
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
                            tab.zoom_view_cache = None;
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
                        // Swap with an adjacent slot as soon as the pointer
                        // crosses its midpoint. Guard against empty rects on
                        // ultra-narrow strips and bound iterations to `count`
                        // so a degenerate layout can never loop forever.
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
            }
        }
        self.needs_redraw = true;
        true
    }

    fn on_mouse_down(&mut self, x: i32, y: i32, button: MouseButton) -> bool {
        // A new press ends any previous tab gesture even if its release was
        // lost (focus changes, platform quirks, automated tests).
        if matches!(self.drag, Some(DragMode::TabDrag { .. })) {
            self.drag = None;
        }
        let input_rect = self.host_input_rect();
        if self.input_active && !input_rect.contains(x, y) {
            self.input_active = false;
            self.input_error = None;
            self.needs_redraw = true;
        }
        let size_rect = self.layout.header_packet_size_rect(self.font_px);
        let dscp_rect = self.layout.header_dscp_rect(self.font_px);
        if self.size_input_active && !size_rect.contains(x, y) {
            self.commit_size_input();
        }
        if self.dscp_input_active && !dscp_rect.contains(x, y) {
            self.commit_dscp_input();
        }
        if button == MouseButton::Right {
            if self.whois.is_some() {
                self.whois = None;
                self.whois_rx = None;
                self.needs_redraw = true;
                return true;
            }
            if self.help_open || self.settings_open {
                if self.font_input_active {
                    self.font_input_active = false;
                    self.commit_font_input();
                }
                self.help_open = false;
                self.settings_open = false;
                self.ip_menu_open = false;
                self.language_menu_open = false;
                self.needs_redraw = true;
                return true;
            }
            if self.active.is_some() && self.layout.stats.contains(x, y) {
                if let Some(tab) = self.active_tab() {
                    if let Some((hop_index, responder)) = table::table_row_responder_at(
                        &self.layout,
                        tab.table_offset,
                        &tab.snapshot,
                        x,
                        y,
                    ) {
                        if let Some(hop) = tab.snapshot.hops.get(hop_index) {
                            let ip = if responder == 0 {
                                hop.addr
                            } else {
                                hop.alternates.get(responder - 1).copied()
                            };
                            self.context_menu = Some(table::ContextMenuState {
                                x,
                                y,
                                hop_index,
                                responder,
                                ip,
                                ptr: (responder == 0).then(|| hop.name.clone()).flatten(),
                                asn: (responder == 0).then_some(hop.asn).flatten(),
                                is_focused: tab.selected_hop == Some(hop_index),
                            });
                            self.needs_redraw = true;
                            return true;
                        }
                    }
                }
            }
            if self.context_menu.take().is_some() {
                self.needs_redraw = true;
                return true;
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
        if let Some(modal) = self.whois.as_ref() {
            let (card, copy_btn, close_btn, _) =
                table::whois_modal_rects(&self.layout, self.font_px, self.lang);
            if copy_btn.contains(x, y) && !modal.loading && !modal.lines.is_empty() {
                let text = modal.lines.join("\n");
                self.copy_to_clipboard(text, None);
                return true;
            }
            if close_btn.contains(x, y) || !card.contains(x, y) {
                self.whois = None;
                self.whois_rx = None;
                self.needs_redraw = true;
            }
            return true;
        }
        if let Some(menu) = self.context_menu.clone() {
            let hit = table::context_menu_hit(
                &menu,
                self.layout.width,
                self.layout.height,
                self.font_px,
                self.lang,
                x,
                y,
            );
            self.context_menu = None;
            self.needs_redraw = true;
            if let Some(Some(action)) = hit {
                self.execute_context_action(&menu, action);
            }
            return true;
        }
        let geometry = self.tab_bar_geometry();
        if self.help_open {
            let (card, close_btn) =
                table::help_card_and_close(&self.layout, self.font_px, self.lang);
            if close_btn.contains(x, y) || !card.contains(x, y) {
                self.help_open = false;
                self.needs_redraw = true;
            }
            return true;
        }
        if self.settings_open {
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
                // Any other click dismisses the menu. Inside the card it still
                // reaches the control under the pointer; outside it closes the
                // whole popover below.
                self.language_menu_open = false;
                self.needs_redraw = true;
            }
            match popover.hit(x, y) {
                Some(tabs::SettingsHit::FontInput) => {
                    self.font_input_active = true;
                    self.needs_redraw = true;
                    return true;
                }
                Some(tabs::SettingsHit::ZoomPct(new_zoom)) => {
                    if self.font_input_active {
                        self.font_input_active = false;
                        self.commit_font_input();
                    }
                    self.zoom_pct = new_zoom;
                    self.apply_display_settings();
                    return true;
                }
                Some(tabs::SettingsHit::ThemeToggle) => {
                    if self.font_input_active {
                        self.font_input_active = false;
                        self.commit_font_input();
                    }
                    self.theme = self.theme.toggled();
                    self.needs_redraw = true;
                    self.mark_state_dirty();
                    return true;
                }
                Some(tabs::SettingsHit::IpVersionToggle) => {
                    if self.font_input_active {
                        self.font_input_active = false;
                        self.commit_font_input();
                    }
                    self.language_menu_open = false;
                    self.ip_menu_open = !self.ip_menu_open;
                    if self.ip_menu_open {
                        self.ip_menu_index = ip_version_index(self.ip_version);
                    }
                    self.needs_redraw = true;
                    return true;
                }
                Some(tabs::SettingsHit::LanguageToggle) => {
                    if self.font_input_active {
                        self.font_input_active = false;
                        self.commit_font_input();
                    }
                    self.ip_menu_open = false;
                    self.language_menu_open = !self.language_menu_open;
                    if self.language_menu_open {
                        self.language_menu_index = match self.lang {
                            Lang::En => 0,
                            Lang::PtBr => 1,
                        };
                    }
                    self.needs_redraw = true;
                    return true;
                }
                Some(tabs::SettingsHit::RestoreDefaults) => {
                    if self.font_input_active {
                        self.font_input_active = false;
                        self.commit_font_input();
                    }
                    self.reset_settings();
                    return true;
                }
                Some(tabs::SettingsHit::Close) => {
                    if self.font_input_active {
                        self.font_input_active = false;
                        self.commit_font_input();
                    }
                    self.settings_open = false;
                    self.ip_menu_open = false;
                    self.language_menu_open = false;
                    self.needs_redraw = true;
                    return true;
                }
                Some(tabs::SettingsHit::Inside) => {
                    if self.font_input_active {
                        self.font_input_active = false;
                        self.commit_font_input();
                    }
                    return true;
                }
                None => {
                    if self.font_input_active {
                        self.font_input_active = false;
                        self.commit_font_input();
                    }
                    self.settings_open = false;
                    self.ip_menu_open = false;
                    self.language_menu_open = false;
                    self.needs_redraw = true;
                    // The dismissing click is consumed: it must not also close
                    // a tab, a window control, or a header button underneath.
                    return true;
                }
            }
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
                self.context_menu = None;
                self.whois = None;
                self.whois_rx = None;
                self.input_active = false;
                self.blur_probe_inputs();
                self.font_input = self.font_px.to_string();
                self.font_input_active = true;
                self.ip_menu_index = ip_version_index(self.ip_version);
                self.language_menu_index = match self.lang {
                    Lang::En => 0,
                    Lang::PtBr => 1,
                };
                self.table_hover = None;
            } else {
                self.font_input_active = false;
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
            // A left press activates the tab and arms a reorder drag. A plain
            // click still behaves as before; the tab only moves once the
            // pointer crosses an adjacent tab's midpoint.
            if button == MouseButton::Left {
                self.drag = Some(DragMode::TabDrag {
                    index,
                    start_x: x,
                    moved: false,
                });
            }
            self.needs_redraw = true;
            return true;
        }
        if self.active.is_some() && self.layout.header_mtr_rect(self.font_px).contains(x, y) {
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
                if let Some(tab) = self.active_tab() {
                    if tab.source.is_replay() || tab.snapshot.state == RunState::Replay {
                        self.set_status(
                            i18n::REPLAY_READ_ONLY.get(self.lang).to_string(),
                            StatusKind::Info,
                        );
                    } else {
                        self.size_input = tab.effective_packet_size().to_string();
                        self.size_input_active = true;
                        self.dscp_input_active = false;
                        self.input_active = false;
                    }
                    self.needs_redraw = true;
                    return true;
                }
            }
            if dscp_rect.contains(x, y) {
                if let Some(tab) = self.active_tab() {
                    if tab.source.is_replay() || tab.snapshot.state == RunState::Replay {
                        self.set_status(
                            i18n::REPLAY_READ_ONLY.get(self.lang).to_string(),
                            StatusKind::Info,
                        );
                    } else {
                        self.dscp_input = tab.effective_dscp().to_string();
                        self.dscp_input_active = true;
                        self.size_input_active = false;
                        self.input_active = false;
                    }
                    self.needs_redraw = true;
                    return true;
                }
            }
            if self
                .layout
                .header_interval_up_rect(self.font_px)
                .contains(x, y)
            {
                return self.step_interval(1);
            }
            if self
                .layout
                .header_interval_down_rect(self.font_px)
                .contains(x, y)
            {
                return self.step_interval(-1);
            }
        }
        if self.host_input_rect().contains(x, y) {
            return self.focus_input();
        }
        if self.active.is_none() {
            return false;
        }
        if let Some(control) = self.layout.hit_button(x, y) {
            return self.activate(control);
        }
        // Check draggable dividers first so edges and their intersection are
        // always easy to grab; grabbing the intersection moves both at once.
        let hit_v = self.layout.hit_v_divider(x, y);
        let hit_h = self.layout.hit_h_divider(x, y);
        if hit_v && hit_h {
            self.drag = Some(DragMode::BothDividers);
            self.needs_redraw = true;
            return true;
        }
        if hit_v {
            self.drag = Some(DragMode::VDivider);
            self.needs_redraw = true;
            return true;
        }
        if hit_h {
            self.drag = Some(DragMode::HDivider);
            self.needs_redraw = true;
            return true;
        }
        // Reset button in the zoomed graph header clears the brushed focus
        // range and collapses the zoom panel back out.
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
        // Clicking directly on an IP, PTR, or ASN value copies it to clipboard
        // with a brief visual highlight; clicking anywhere else on a row
        // toggles hop selection for the dedicated graph.
        if self.layout.stats.contains(x, y) {
            let Some(index) = self.active else {
                return false;
            };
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
                    Some(table::CopyFlash {
                        hop_index: hit.hop_index,
                        responder: hit.responder,
                        field: hit.field,
                        alpha: 255,
                    }),
                );
                return true;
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
        // Left-dragging inside the zoomed graph pans the zoom window.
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
        // Left-dragging inside the main graph brushes a zoom range for the zoomed view.
        if self.layout.in_plot(x, y) && !self.layout.data.is_empty() {
            self.drag = Some(DragMode::ZoomBrush {
                start_x: x,
                moved: false,
            });
            self.needs_redraw = true;
            return true;
        }
        false
    }

    fn on_mouse_up(&mut self, _x: i32, _y: i32, button: MouseButton) -> bool {
        if !matches!(button, MouseButton::Left | MouseButton::Right) || self.drag.is_none() {
            return false;
        }
        let drag = self.drag.take();
        // A plain click (without dragging) in the main graph clears custom
        // focus and collapses the zoom panel back out.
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

    fn on_wheel(&mut self, x: i32, y: i32, delta: i32) -> bool {
        if delta == 0 || self.help_open || self.settings_open || self.context_menu.is_some() {
            return false;
        }
        if let Some(modal) = self.whois.as_mut() {
            let (_, _, _, body) = table::whois_modal_rects(&self.layout, self.font_px, self.lang);
            let line_h = font::line_height(self.font_px) as i32 + 2 * font::ui_scale(self.font_px);
            let visible = (body.height / line_h.max(1)).max(1) as usize;
            let max_scroll = modal.lines.len().saturating_sub(visible);
            if delta > 0 {
                modal.scroll = modal.scroll.saturating_sub(3);
            } else {
                modal.scroll = (modal.scroll + 3).min(max_scroll);
            }
            self.needs_redraw = true;
            return true;
        }
        if self.active.is_none() {
            return false;
        }
        if self
            .layout
            .header_packet_size_rect(self.font_px)
            .contains(x, y)
        {
            return self.step_packet_size(if delta > 0 { 1 } else { -1 });
        }
        if self.layout.header_dscp_rect(self.font_px).contains(x, y) {
            return self.step_dscp(if delta > 0 { 1 } else { -1 });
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
            // A brushed range is already frozen; keep the cursor time fixed
            // inside it and clamp to the visible main-graph window.
            let cursor_time =
                zt0.saturating_add((u128::from(span) * frac as u128 / width as u128) as u64);
            let new_frac = u128::from(new_span) * frac as u128 / width as u128;
            let raw_end = cursor_time.saturating_add(new_span.saturating_sub(new_frac as u64));
            let (new_start, new_end) = clamp_zoom_to_view(tab, new_span, raw_end);
            tab.zoom_range = Some((new_start, new_end));
        } else {
            // The live-tail window stays pinned to the right edge, so it keeps
            // progressing after the wheel changes its span.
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
            // A live view keeps its right edge pinned to now: the wheel only
            // changes the span, so the graph keeps advancing instead of
            // freezing where the cursor happened to be.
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
        // A cursor in the last column is "at the right edge" even though the
        // integer mapping leaves a sub-column gap; resume follow there.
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

    fn on_key(&mut self, key: Key) -> bool {
        if let Some(modal) = self.whois.as_mut() {
            let (_, _, _, body) = table::whois_modal_rects(&self.layout, self.font_px, self.lang);
            let line_h = font::line_height(self.font_px) as i32 + 2 * font::ui_scale(self.font_px);
            let visible = (body.height / line_h.max(1)).max(1) as usize;
            let max_scroll = modal.lines.len().saturating_sub(visible);
            return match key {
                Key::Escape => {
                    self.whois = None;
                    self.whois_rx = None;
                    self.needs_redraw = true;
                    true
                }
                Key::Up => {
                    modal.scroll = modal.scroll.saturating_sub(1);
                    self.needs_redraw = true;
                    true
                }
                Key::Down => {
                    modal.scroll = (modal.scroll + 1).min(max_scroll);
                    self.needs_redraw = true;
                    true
                }
                _ => false,
            };
        }
        if self.context_menu.is_some() {
            if key == Key::Escape {
                self.context_menu = None;
                self.needs_redraw = true;
                return true;
            }
            return false;
        }
        // Hop focus follows the arrow keys from anywhere, including while the
        // host field or settings text entry has keyboard focus. Open settings
        // dropdown menus keep their own up/down navigation.
        if matches!(key, Key::Up | Key::Down)
            && !(self.settings_open && (self.language_menu_open || self.ip_menu_open))
            && self.active.is_some()
        {
            return self.move_hop_focus(if key == Key::Up { -1 } else { 1 });
        }
        if self.settings_open {
            if self.ip_menu_open {
                match key {
                    Key::Escape => {
                        self.ip_menu_open = false;
                        self.needs_redraw = true;
                        return true;
                    }
                    Key::Up => {
                        let count = tabs::IP_VERSION_OPTIONS.len();
                        self.ip_menu_index = (self.ip_menu_index + count - 1) % count;
                        self.needs_redraw = true;
                        return true;
                    }
                    Key::Down => {
                        let count = tabs::IP_VERSION_OPTIONS.len();
                        self.ip_menu_index = (self.ip_menu_index + 1) % count;
                        self.needs_redraw = true;
                        return true;
                    }
                    Key::Enter => {
                        if let Some(version) =
                            tabs::IP_VERSION_OPTIONS.get(self.ip_menu_index).copied()
                        {
                            self.ip_menu_open = false;
                            self.set_ip_version(version);
                        } else {
                            self.ip_menu_open = false;
                            self.needs_redraw = true;
                        }
                        return true;
                    }
                    _ => {
                        self.ip_menu_open = false;
                        self.needs_redraw = true;
                    }
                }
            }
            if self.language_menu_open {
                match key {
                    Key::Escape => {
                        self.language_menu_open = false;
                        self.needs_redraw = true;
                        return true;
                    }
                    Key::Up | Key::Down => {
                        self.language_menu_index = 1_usize.saturating_sub(self.language_menu_index);
                        self.needs_redraw = true;
                        return true;
                    }
                    Key::Enter => {
                        if let Some(lang) = tabs::LANGUAGE_OPTIONS
                            .get(self.language_menu_index)
                            .copied()
                        {
                            self.lang = lang;
                            self.mark_state_dirty();
                        }
                        self.language_menu_open = false;
                        self.needs_redraw = true;
                        return true;
                    }
                    _ => {
                        self.language_menu_open = false;
                        self.needs_redraw = true;
                    }
                }
            }
            match key {
                Key::Escape => {
                    if self.font_input_active {
                        self.font_input_active = false;
                        self.commit_font_input();
                    }
                    self.settings_open = false;
                    self.ip_menu_open = false;
                    self.language_menu_open = false;
                    self.needs_redraw = true;
                    return true;
                }
                Key::Enter if self.font_input_active => {
                    self.commit_font_input();
                    return true;
                }
                Key::Backspace | Key::Delete if self.font_input_active => {
                    self.font_input.pop();
                    if let Ok(parsed) = self.font_input.parse::<u32>() {
                        if (font::MIN_FONT_PX..=font::MAX_FONT_PX).contains(&parsed) {
                            self.font_px = parsed;
                            self.apply_display_settings();
                            return true;
                        }
                    }
                    self.needs_redraw = true;
                    return true;
                }
                Key::Char(ch) if self.font_input_active && ch.is_ascii_digit() => {
                    if self.font_input.len() < 2 {
                        self.font_input.push(ch);
                    } else {
                        self.font_input.clear();
                        self.font_input.push(ch);
                    }
                    if let Ok(parsed) = self.font_input.parse::<u32>() {
                        if (font::MIN_FONT_PX..=font::MAX_FONT_PX).contains(&parsed) {
                            self.font_px = parsed;
                            self.apply_display_settings();
                            return true;
                        }
                    }
                    self.needs_redraw = true;
                    return true;
                }
                _ => return false,
            }
        }
        if self.help_open {
            return match key {
                Key::F1 | Key::Escape => {
                    self.help_open = false;
                    self.needs_redraw = true;
                    true
                }
                _ => false,
            };
        }
        if self.size_input_active {
            return match key {
                Key::Escape => {
                    self.size_input_active = false;
                    self.needs_redraw = true;
                    true
                }
                Key::Enter => {
                    self.commit_size_input();
                    true
                }
                Key::Backspace | Key::Delete => {
                    self.size_input.pop();
                    self.needs_redraw = true;
                    true
                }
                Key::Char(ch) if ch.is_ascii_digit() => {
                    if self.size_input.len() < 4 {
                        self.size_input.push(ch);
                    } else {
                        self.size_input.clear();
                        self.size_input.push(ch);
                    }
                    self.needs_redraw = true;
                    true
                }
                _ => false,
            };
        }
        if self.dscp_input_active {
            return match key {
                Key::Escape => {
                    self.dscp_input_active = false;
                    self.needs_redraw = true;
                    true
                }
                Key::Enter => {
                    self.commit_dscp_input();
                    true
                }
                Key::Backspace | Key::Delete => {
                    self.dscp_input.pop();
                    self.needs_redraw = true;
                    true
                }
                Key::Char(ch) if ch.is_ascii_digit() => {
                    if self.dscp_input.len() < 2 {
                        self.dscp_input.push(ch);
                    } else {
                        self.dscp_input.clear();
                        self.dscp_input.push(ch);
                    }
                    self.needs_redraw = true;
                    true
                }
                _ => false,
            };
        }
        if self.input_active {
            if key == Key::F1 {
                return self.toggle_help();
            }
            return self.on_input_key(key);
        }
        if self.active.is_none() {
            return match key {
                Key::Escape => {
                    self.wants_quit = true;
                    false
                }
                Key::F1 => self.toggle_help(),
                Key::Char(character) if self.factory.is_some() => {
                    self.input_active = true;
                    self.push_input_char(character)
                }
                Key::Minus if self.factory.is_some() => {
                    self.input_active = true;
                    self.push_input_char('-')
                }
                Key::Plus if self.factory.is_some() => {
                    self.input_active = true;
                    self.push_input_char('+')
                }
                Key::Enter if self.factory.is_some() => self.focus_input(),
                _ => false,
            };
        }
        match key {
            Key::Escape => {
                self.wants_quit = true;
                false
            }
            Key::Space | Key::Char(' ') => self.activate(Control::Pause),
            Key::F1 => self.toggle_help(),
            Key::Left => {
                let step = self
                    .active_tab()
                    .map_or(1000, |tab| (tab.view_span_ms / 10).max(1000) as i64);
                self.pan(-step);
                true
            }
            Key::Right => {
                let step = self
                    .active_tab()
                    .map_or(1000, |tab| (tab.view_span_ms / 10).max(1000) as i64);
                self.pan(step);
                true
            }
            Key::Tab => self.select_next_row(),
            Key::Char(ch) => match ch.to_ascii_lowercase() {
                'r' => self.reset_graphs(),
                '1' => self.activate(Control::Span1m),
                '2' => self.activate(Control::Span5m),
                '3' => self.activate(Control::Span1h),
                '4' => self.activate(Control::Span6h),
                '5' => self.activate(Control::Span24h),
                '6' => self.activate(Control::Span7d),
                't' => {
                    self.theme = self.theme.toggled();
                    self.needs_redraw = true;
                    self.mark_state_dirty();
                    true
                }
                'w' => match self.active {
                    Some(index) => self.close_tab(index),
                    None => false,
                },
                '+' | '=' => self.step_interval(1),
                '-' | '_' => self.step_interval(-1),
                ' ' => self.activate(Control::Pause),
                _ => false,
            },
            Key::Plus => self.step_interval(1),
            Key::Minus => self.step_interval(-1),
            Key::Enter => self.focus_input(),
            Key::Backspace | Key::Delete => false,
            Key::Up | Key::Down => false,
        }
    }

    /// Text-entry key handling; only reached while the host field is focused.
    fn on_input_key(&mut self, key: Key) -> bool {
        match key {
            Key::Escape => {
                self.input.clear();
                self.input_error = None;
                // The launcher has nowhere to go back to, so it keeps focus.
                if !self.tabs.is_empty() {
                    self.input_active = false;
                }
                self.needs_redraw = true;
                true
            }
            Key::Enter => self.submit_input(),
            Key::Backspace | Key::Delete => {
                let changed = self.input.pop().is_some();
                if changed {
                    self.input_error = None;
                }
                self.needs_redraw = true;
                true
            }
            Key::Char(character) => self.push_input_char(character),
            Key::Space => self.push_input_char(' '),
            Key::Minus => self.push_input_char('-'),
            Key::Plus => self.push_input_char('+'),
            _ => false,
        }
    }

    fn push_input_char(&mut self, character: char) -> bool {
        if self.factory.is_none() {
            return false;
        }
        if !character.is_ascii() {
            self.set_input_error(i18n::INPUT_ASCII_ONLY.get(self.lang));
            return true;
        }
        if character.is_ascii_whitespace() || character.is_ascii_control() {
            self.set_input_error(i18n::INPUT_NO_SPACES.get(self.lang));
            return true;
        }
        if !character.is_ascii_alphanumeric() && !matches!(character, '.' | '-' | '_' | ':') {
            self.set_input_error(i18n::INPUT_CHARSET.get(self.lang));
            return true;
        }
        if self.input.len() >= crate::config::MAX_TARGET_LEN {
            self.set_input_error(i18n::INPUT_TOO_LONG.get(self.lang));
            return true;
        }
        self.input.push(character);
        self.input_error = None;
        self.needs_redraw = true;
        true
    }

    fn set_input_error(&mut self, message: &str) {
        let message = message.to_string();
        self.set_status(message.clone(), StatusKind::Error);
        self.input_error = Some(message);
        self.needs_redraw = true;
    }

    fn focus_input(&mut self) -> bool {
        if self.factory.is_none() {
            self.set_input_error(i18n::INPUT_FACTORY_MISSING.get(self.lang));
            return true;
        }
        if self.tabs.len() >= MAX_TABS {
            self.set_input_error(i18n::TAB_LIMIT.get(self.lang));
            return true;
        }
        self.input_active = true;
        self.input_error = None;
        self.needs_redraw = true;
        true
    }

    /// Validate the field and start a monitor through the host factory.
    fn submit_input(&mut self) -> bool {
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

    /// Swap two adjacent tabs in place, keeping the active selection on the
    /// same monitor.
    fn swap_tabs(&mut self, a: usize, b: usize) {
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

    fn switch_tab(&mut self, index: usize) -> bool {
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
        self.input_error = None;
        self.blur_probe_inputs();
        self.context_menu = None;
        self.copy_flash = None;
        self.footer_status = None;
        self.footer_status_at = None;
        self.table_hover = None;
        self.drag = None;
        self.title_dirty = true;
        self.needs_redraw = true;
        self.mark_state_dirty();
        true
    }

    fn close_tab(&mut self, index: usize) -> bool {
        if index >= self.tabs.len() {
            return false;
        }
        // Closing is asynchronous so a blocked worker or fsync cannot freeze
        // the window; finished handles are reaped on the next UI tick and the
        // pending list is bounded, so a long-lived session that opens and
        // closes many tabs does not keep one handle per closed tab.
        let removed = self.tabs.remove(index);
        let source = removed.source;
        // Stop in the background so a blocked worker or fsync cannot freeze
        // the window. `stop_all` joins these handles on exit, so a history
        // file is still finalized. If spawning fails, dropping the source
        // falls back to the engine's synchronous Drop path.
        if let Ok(handle) = std::thread::Builder::new()
            .name("mtrg-tab-stop".to_string())
            .spawn(move || source.stop())
        {
            self.record_stop_thread(handle);
        }
        if self.tabs.is_empty() {
            self.active = None;
            self.input.clear();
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
        }
        self.recompute_layout();
        let layout = self.layout;
        if let Some(tab) = self.active_tab_mut() {
            tab.refresh(&layout);
        }
        self.drag = None;
        self.table_hover = None;
        self.blur_probe_inputs();
        self.context_menu = None;
        self.copy_flash = None;
        self.title_dirty = true;
        self.needs_redraw = true;
        self.mark_state_dirty();
        true
    }

    fn pan(&mut self, delta: i64) {
        if let Some(tab) = self.active_tab_mut() {
            let end = i64::try_from(tab.view_end_ms)
                .unwrap_or(i64::MAX)
                .saturating_add(delta);
            set_tab_end(tab, end.max(0) as u64);
        }
        self.needs_redraw = true;
    }

    /// Move the selected hop (table focus) by one and scroll both views to it.
    fn move_hop_focus(&mut self, direction: i32) -> bool {
        let layout = self.layout;
        let Some(tab) = self.active_tab_mut() else {
            return false;
        };
        let count = tab.snapshot.hops.len();
        if count == 0 {
            return false;
        }
        let next = match tab.selected_hop {
            Some(current) if direction < 0 => current.saturating_sub(1),
            Some(current) => (current + 1).min(count - 1),
            None if direction < 0 => count - 1,
            None => 0,
        };
        tab.selected_hop = Some(next);
        tab.selected_row = Some(next);
        tab.auto_select_last = false;
        tab.pending_selection = None;

        let row = table::table_row_for_hop(&layout, &tab.snapshot, next);
        let visible_rows = table::table_visible_rows(&layout).max(1);
        if row < tab.table_offset {
            tab.table_offset = row;
        } else if row >= tab.table_offset + visible_rows {
            tab.table_offset = row + 1 - visible_rows;
        }

        let visible_hops = hop_visible_count(&layout, count).max(1);
        if next < tab.hop_offset {
            tab.hop_offset = next;
        } else if next >= tab.hop_offset + visible_hops {
            tab.hop_offset = next + 1 - visible_hops;
        }
        self.mark_state_dirty();
        self.needs_redraw = true;
        true
    }

    /// Restore the last integer timeframe in the main graph.
    fn reset_timeframe(&mut self) -> bool {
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

    /// Restore the main timeframe and clear the zoomed graph's range.
    fn reset_graphs(&mut self) -> bool {
        if !self.reset_timeframe() {
            return false;
        }
        let had_zoom = if let Some(tab) = self.active_tab_mut() {
            let had = tab.zoom_range.is_some();
            tab.zoom_range = None;
            tab.zoom_span_ms = None;
            tab.zoom_view_cache = None;
            tab.focus_stats_cache = None;
            had
        } else {
            false
        };
        if had_zoom {
            self.recompute_layout();
            self.clamp_scroll();
        }
        true
    }

    fn select_next_row(&mut self) -> bool {
        let layout = self.layout;
        let Some(tab) = self.active_tab_mut() else {
            return false;
        };
        let count = tab.snapshot.hops.len();
        if count == 0 {
            return false;
        }
        let next = tab.selected_row.map_or(0, |row| (row + 1) % count);
        tab.selected_row = Some(next);
        tab.selected_hop = Some(next);
        tab.auto_select_last = false;
        tab.pending_selection = None;
        let row = table::table_row_for_hop(&layout, &tab.snapshot, next);
        let visible = table::table_visible_rows(&layout).max(1);
        if row < tab.table_offset {
            tab.table_offset = row;
        } else if row >= tab.table_offset + visible {
            tab.table_offset = row + 1 - visible;
        }
        self.mark_state_dirty();
        self.needs_redraw = true;
        true
    }

    fn step_interval(&mut self, direction: i32) -> bool {
        let Some(tab) = self.active_tab() else {
            return false;
        };
        // Step from the last request, not the last tick's snapshot: the
        // monitor applies interval changes between probes, so repeated
        // presses must still walk the whole ladder immediately.
        let current = tab.interval_request.unwrap_or(tab.snapshot.interval_ms);
        let source = Arc::clone(&tab.source);
        let next = if direction > 0 {
            INTERVALS_MS
                .iter()
                .copied()
                .find(|interval| *interval > current)
                .unwrap_or(MAX_INTERVAL_MS)
        } else {
            INTERVALS_MS
                .iter()
                .rev()
                .copied()
                .find(|interval| *interval < current)
                .unwrap_or(MIN_INTERVAL_MS)
        };
        let next = next.clamp(MIN_INTERVAL_MS, MAX_INTERVAL_MS);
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

    fn activate(&mut self, control: Control) -> bool {
        match control {
            Control::Pause => {
                let Some(tab) = self.active_tab_mut() else {
                    return false;
                };
                if tab.source.is_replay() || tab.snapshot.state == RunState::Replay {
                    self.set_status(
                        i18n::REPLAY_READ_ONLY.get(self.lang).to_string(),
                        StatusKind::Info,
                    );
                } else {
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
            }
            Control::Reset => {
                self.reset_timeframe();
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

    fn clamp_scroll(&mut self) {
        let layout = self.layout;
        if let Some(tab) = self.active_tab_mut() {
            clamp_tab_scroll(tab, &layout);
        }
    }

    fn toggle_help(&mut self) -> bool {
        self.help_open = !self.help_open;
        self.settings_open = false;
        self.ip_menu_open = false;
        self.language_menu_open = false;
        self.context_menu = None;
        self.whois = None;
        self.whois_rx = None;
        self.input_active = false;
        self.blur_probe_inputs();
        self.table_hover = None;
        self.needs_redraw = true;
        true
    }

    fn set_ip_version(&mut self, version: IpVersion) {
        self.ip_version = version;
        self.ip_menu_index = ip_version_index(version);
        for tab in &self.tabs {
            tab.source.set_ip_version(version);
        }
        self.mark_state_dirty();
        self.needs_redraw = true;
    }

    fn blur_probe_inputs(&mut self) {
        if self.size_input_active {
            self.commit_size_input();
        }
        if self.dscp_input_active {
            self.commit_dscp_input();
        }
    }

    fn apply_packet_size(&mut self, bytes: u16) -> bool {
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

    fn step_packet_size(&mut self, direction: i32) -> bool {
        let Some(tab) = self.active_tab() else {
            return false;
        };
        let current = tab.effective_packet_size();
        let next = if direction > 0 {
            PACKET_SIZES
                .iter()
                .copied()
                .find(|&v| v > current)
                .unwrap_or(MAX_PACKET_SIZE)
        } else {
            PACKET_SIZES
                .iter()
                .rev()
                .copied()
                .find(|&v| v < current)
                .unwrap_or(MIN_PACKET_SIZE)
        };
        self.apply_packet_size(next)
    }

    fn commit_size_input(&mut self) {
        self.size_input_active = false;
        if let Ok(parsed) = self.size_input.trim().parse::<u16>() {
            let clamped = parsed.clamp(MIN_PACKET_SIZE, MAX_PACKET_SIZE);
            self.apply_packet_size(clamped);
        } else {
            self.needs_redraw = true;
        }
    }

    fn apply_dscp(&mut self, dscp: u8) -> bool {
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

    fn step_dscp(&mut self, direction: i32) -> bool {
        let Some(tab) = self.active_tab() else {
            return false;
        };
        let current = tab.effective_dscp();
        let next = if direction > 0 {
            DSCP_PRESETS
                .iter()
                .copied()
                .find(|&v| v > current)
                .unwrap_or(MAX_DSCP)
        } else {
            DSCP_PRESETS
                .iter()
                .rev()
                .copied()
                .find(|&v| v < current)
                .unwrap_or(0)
        };
        self.apply_dscp(next)
    }

    fn commit_dscp_input(&mut self) {
        self.dscp_input_active = false;
        if let Ok(parsed) = self.dscp_input.trim().parse::<u8>() {
            let clamped = parsed.min(MAX_DSCP);
            self.apply_dscp(clamped);
        } else {
            self.needs_redraw = true;
        }
    }

    fn copy_to_clipboard(&mut self, text: String, flash: Option<table::CopyFlash>) {
        let preview = text.lines().next().unwrap_or(&text).trim();
        let status = i18n::copied_status(self.lang, preview);
        self.clipboard_pending = Some(text);
        self.copy_flash = flash.map(|f| (f, Instant::now()));
        self.set_status(status, StatusKind::Success);
        self.needs_redraw = true;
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

    fn execute_context_action(
        &mut self,
        menu: &table::ContextMenuState,
        action: table::ContextAction,
    ) {
        match action {
            table::ContextAction::CopyIp => {
                if let Some(ip) = menu.ip {
                    self.copy_to_clipboard(
                        ip.to_string(),
                        Some(table::CopyFlash {
                            hop_index: menu.hop_index,
                            responder: menu.responder,
                            field: table::CopyField::Ip,
                            alpha: 255,
                        }),
                    );
                }
            }
            table::ContextAction::CopyPtr => {
                if let Some(ptr) = menu.ptr.clone() {
                    self.copy_to_clipboard(
                        ptr,
                        Some(table::CopyFlash {
                            hop_index: menu.hop_index,
                            responder: 0,
                            field: table::CopyField::Ptr,
                            alpha: 255,
                        }),
                    );
                }
            }
            table::ContextAction::CopyAsn => {
                if let Some(asn) = menu.asn {
                    self.copy_to_clipboard(
                        asn.to_string(),
                        Some(table::CopyFlash {
                            hop_index: menu.hop_index,
                            responder: 0,
                            field: table::CopyField::Asn,
                            alpha: 255,
                        }),
                    );
                }
            }
            table::ContextAction::CopyRow => {
                let text = self.active_tab().and_then(|tab| {
                    let hop = tab.snapshot.hops.get(menu.hop_index)?;
                    let focus = tab
                        .focus_stats_cache
                        .as_ref()
                        .filter(|_| tab.zoom_range.is_some())
                        .map(|c| c.stats.as_slice());
                    Some(table::format_hop_row_text(hop, focus))
                });
                if let Some(text) = text {
                    self.copy_to_clipboard(text, None);
                }
            }
            table::ContextAction::CopyTable => {
                let text = self.active_tab().map(|tab| {
                    let focus = tab
                        .focus_stats_cache
                        .as_ref()
                        .filter(|_| tab.zoom_range.is_some())
                        .map(|c| c.stats.as_slice());
                    table::format_mtr_table_text(&tab.snapshot, focus)
                });
                if let Some(text) = text {
                    self.copy_to_clipboard(text, None);
                }
            }
            table::ContextAction::Whois => {
                if let Some(ip) = menu.ip {
                    self.start_whois(ip);
                }
            }
            table::ContextAction::ToggleFocus => {
                if let Some(tab) = self.active_tab_mut() {
                    tab.auto_select_last = false;
                    tab.pending_selection = None;
                    if tab.selected_hop == Some(menu.hop_index) {
                        tab.selected_hop = None;
                    } else if menu.hop_index < tab.snapshot.hops.len() {
                        tab.selected_hop = Some(menu.hop_index);
                    }
                    tab.selected_row = tab.selected_hop;
                }
                self.mark_state_dirty();
                self.needs_redraw = true;
            }
        }
    }

    fn start_whois(&mut self, ip: std::net::IpAddr) {
        self.context_menu = None;
        self.settings_open = false;
        self.help_open = false;
        self.whois = Some(table::WhoisModalState {
            ip,
            server: String::new(),
            loading: true,
            lines: Vec::new(),
            is_error: false,
            scroll: 0,
        });
        self.whois_rx = Some(crate::whois::spawn_lookup(ip));
        self.needs_redraw = true;
    }
}

impl Drop for UiApp {
    fn drop(&mut self) {
        // Covers error paths where the platform loop never returns the app:
        // every host tab is finalized before its process exits.
        self.stop_all();
    }
}

/// Clamp a tab's band/table offsets after a resize or snapshot change.
fn clamp_tab_scroll(tab: &mut Tab, layout: &Layout) {
    let n = tab.snapshot.hops.len();
    let visible = hop_visible_count(layout, n).max(1);
    tab.hop_offset = tab.hop_offset.min(n.saturating_sub(visible));
    let rows = table::table_visible_rows(layout).max(1);
    let display_rows = table::table_row_count(layout, &tab.snapshot);
    tab.table_offset = tab.table_offset.min(display_rows.saturating_sub(rows));
}

/// Clamp a zoom window to the visible main-graph window while preserving `span`.
fn clamp_zoom_to_view(tab: &Tab, span: u64, end: u64) -> (u64, u64) {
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
fn set_tab_end(tab: &mut Tab, end: u64) {
    // Keep the previous aggregation: `view_reusing` shifts its buckets when the
    // new window is column-aligned and falls back to a full rebuild otherwise.
    let clamped = clamp_end(&tab.snapshot, end);
    tab.view_end_ms = clamped;
    tab.follow = clamped >= tab.snapshot.now_unix_ms;
    if tab.follow {
        tab.view_end_ms = clamp_end(&tab.snapshot, tab.snapshot.now_unix_ms);
    }
}

/// A bounded, control-free tab label derived from the monitor target.
fn tab_name(snapshot: &Snapshot) -> String {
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

struct Frame<'a> {
    canvas: &'a mut Canvas,
    theme: &'a Theme,
    layout: &'a Layout,
    scale: u32,
    lang: Lang,
    snapshot: &'a Snapshot,
    view: Option<&'a ViewData>,
    zoom_view: Option<&'a ViewData>,
    focus_stats: Option<&'a [WindowHopStats]>,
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
    paused: bool,
    follow: bool,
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
        table::draw_header(
            self.canvas,
            self.theme,
            self.layout,
            self.scale,
            self.snapshot,
            self.paused,
        );
        table::draw_buttons(
            self.canvas,
            self.theme,
            self.layout,
            self.scale,
            self.paused,
            self.follow,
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
                self.focus_stats,
                self.copy_flash,
                self.table_offset,
                self.selected_row,
                self.table_hover,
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
            self.focus_stats,
            self.copy_flash,
            self.table_offset,
            self.selected_row,
            self.table_hover,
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

fn hop_visible_count(layout: &Layout, count: usize) -> usize {
    if count == 0 || layout.data.height <= 0 {
        return 0;
    }
    let capacity = (layout.data.height / layout.metrics.min_band_h.max(1)).max(1) as usize;
    count.min(capacity).max(1)
}

fn clamp_size(width: u32, height: u32) -> (u32, u32) {
    let width = width.clamp(1, MAX_DIMENSION);
    let max_height = (MAX_PIXELS / width.max(1) as usize).max(1) as u32;
    let height = height.clamp(1, MAX_DIMENSION).min(max_height);
    (width, height)
}

fn clamp_end(snapshot: &Snapshot, end: u64) -> u64 {
    let low = snapshot.started_unix_ms.min(snapshot.now_unix_ms);
    let high = snapshot.started_unix_ms.max(snapshot.now_unix_ms);
    end.clamp(low, high)
}

/// Longest span still aggregated on every tick.
///
/// A five-minute view is a few hundred ticks; rebuilding it is cheaper than the
/// bookkeeping needed to skip a frame. One hour and above are column-quantized.
const VIEW_SNAP_MIN_SPAN_MS: u64 = MS_PER_HOUR;

/// Quantize a following view's end to the pixel-column grid.
///
/// Re-aggregating a 7-day window on every tick is wasteful: the graph cannot
/// show a change finer than one column. Snapping the end to `span / width`
/// means a new aggregation only runs when a new column is actually due (about
/// once every 6 minutes at 7 days and 1600 columns, every six seconds at one
/// hour). Short and frozen windows keep their exact end.
/// Round a historical span to a whole number of output columns.
///
/// Panning moves the window by whole pixel columns; an aligned span makes the
/// shift exact, so `Timeline::view_reusing` can copy every overlapping bucket.
/// Spans under a minute keep their exact duration because a sub-pixel
/// adjustment would be a visible fraction of the zoomed window.
fn column_aligned_span(span: u64, width: u32) -> u64 {
    if width == 0 || span < MS_PER_MINUTE {
        return span.max(1);
    }
    let width = u64::from(width);
    let columns = (span.saturating_add(width / 2)) / width;
    columns.saturating_mul(width).max(1)
}

fn snapped_view_end(tab: &Tab, end: u64, span: u64, width: u32) -> u64 {
    let low = tab.snapshot.started_unix_ms.min(tab.snapshot.now_unix_ms);
    let high = tab.snapshot.started_unix_ms.max(tab.snapshot.now_unix_ms);
    snapped_view_end_bounds(low, high, end, span, width)
}

/// Pure form of [`snapped_view_end`] for tests and non-tab callers.
fn snapped_view_end_bounds(low: u64, high: u64, end: u64, span: u64, width: u32) -> u64 {
    if span < VIEW_SNAP_MIN_SPAN_MS {
        return end;
    }
    let column_ms = (span / u64::from(width.max(1))).max(1);
    let offset = end.saturating_sub(low) / column_ms * column_ms;
    low.saturating_add(offset).clamp(low, high)
}

#[cfg(test)]
mod tests;
