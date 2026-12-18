//! Platform-neutral UI state machine and software rendering.
//!
//! The public surface is [`UiOptions`], [`UiEvent`], [`MouseButton`], [`Key`],
//! and [`UiApp`]. Platform loops translate OS events into [`UiEvent`], call
//! [`UiApp::update`], draw into a [`canvas::Canvas`], and call
//! [`UiApp::after_draw`].
//!
//! Layout uses integer metrics from [`theme::Metrics`]; the graph and table
//! modules draw only through [`canvas::Canvas`]. The render path performs no
//! per-frame heap allocation.

mod actions;
pub mod canvas;
pub mod font;
mod font_outlines;
pub mod graph;
mod header;
mod input;
mod launcher;
mod layout;
mod overlays;
mod pointer;
mod render;
pub mod screenshot;
mod settings;
mod tab_state;
pub mod table;
pub mod tabs;
pub mod theme;

use std::cell::Cell;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::config::{
    DEFAULT_DSCP, DEFAULT_PACKET_SIZE, DEFAULT_WINDOW_HEIGHT, DEFAULT_WINDOW_WIDTH, IpVersion,
    MIN_WINDOW_HEIGHT, MIN_WINDOW_WIDTH,
};
use crate::i18n::Lang;
use crate::model::MonitorSource;
use crate::state::SavedSelection;
use crate::timefmt::{MS_PER_DAY, MS_PER_HOUR, MS_PER_MINUTE};
use crate::ui::header::FooterStatus;
pub(crate) use crate::ui::layout::Layout;
use crate::ui::layout::clamp_size;
use crate::ui::pointer::{DragMode, HoverTarget};
use crate::ui::render::{TabBarCacheKey, copy_popup_alpha, status_toast_alpha};
use crate::ui::tab_state::Tab;
use crate::ui::theme::Metrics;
pub use theme::ThemeChoice;

/// Maximum number of host tabs in one process.
pub const MAX_TABS: usize = 8;

/// Hard bound on finished-tab stop threads retained while they finish.
pub(crate) const MAX_PENDING_STOPS: usize = 2 * MAX_TABS;

/// How long a transient status toast stays at full opacity before fading.
pub(crate) const STATUS_HOLD: Duration = Duration::from_secs(4);

/// How long a transient status toast fades out after [`STATUS_HOLD`].
pub(crate) const STATUS_FADE: Duration = Duration::from_secs(1);

/// Total lifetime of a transient status toast.
const STATUS_TTL: Duration = Duration::from_secs(5);

/// How long the visual highlight halo around a right-clicked IP/PTR/ASN cell lasts.
pub(crate) const COPY_FLASH_DURATION: Duration = Duration::from_millis(550);

/// How long the anchored copy pop-up stays at full opacity before fading.
pub(crate) const COPY_POPUP_HOLD: Duration = Duration::from_secs(1);

/// How long the anchored copy pop-up fades out after the hold interval.
pub(crate) const COPY_POPUP_FADE: Duration = Duration::from_secs(1);

/// Wait this long after the last settings/tab change before writing the state file.
const STATE_SAVE_DEBOUNCE: Duration = Duration::from_millis(600);

/// Host launcher used by the GUI to build a monitor for a new tab.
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

/// Platform-neutral mouse cursor hint derived from hover and active drag state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CursorShape {
    /// Standard arrow cursor.
    Default,
    /// Clickable button, tab, link, or table row.
    Pointer,
    /// Editable text or numeric field.
    Text,
    /// Vertical pane divider (horizontal resize).
    ResizeEw,
    /// Horizontal pane divider (vertical resize).
    ResizeNs,
    /// Divider intersection (4-way resize).
    ResizeAll,
    /// Graph data plot or brush zoom.
    Crosshair,
    /// Active pan, tab reorder, or scrollbar drag.
    Grabbing,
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
    /// Move caret to start of input field.
    Home,
    /// Move caret to end of input field.
    End,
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
    /// Delete; removes the character at the caret.
    Delete,
    /// Copy (`Ctrl+C` or `Ctrl+Insert`) while an input field is focused.
    Copy,
    /// Cut (`Ctrl+X` or `Shift+Delete`) while an input field is focused.
    Cut,
    /// Select all (`Ctrl+A`) while an input field is focused.
    SelectAll,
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
    /// Pointer left the client window.
    MouseLeave,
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
    pub lang: Lang,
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
    pub selected_hops: Vec<SavedSelection>,
    /// When set, the UI writes pending settings and live tab state here.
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
            lang: Lang::default(),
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
    Minute1,
    Minute5,
    Hour1,
    Hour6,
    Hour24,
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

pub(crate) const DEFAULT_SPAN_MS: u64 = 5 * MS_PER_MINUTE;
pub(crate) const MIN_SPAN_MS: u64 = MS_PER_MINUTE;
pub(crate) const MIN_ZOOM_SPAN_MS: u64 = 2_000;
pub(crate) const DEFAULT_SPLIT_X: f32 = 0.50;
pub(crate) const DEFAULT_SPLIT_Y: f32 = 0.50;
pub(crate) const MAX_SPAN_MS: u64 = 7 * MS_PER_DAY;
pub(crate) const INTERVALS_MS: [u64; 10] =
    [100, 200, 250, 500, 1000, 2000, 2500, 5000, 7500, 10_000];
pub(crate) const PACKET_SIZES: [u16; 10] = [16, 32, 56, 64, 128, 256, 512, 1024, 1400, 1472];
pub(crate) const DSCP_PRESETS: [u8; 13] = [0, 8, 10, 16, 18, 24, 26, 32, 34, 40, 46, 48, 56];

pub(crate) fn ip_version_index(version: IpVersion) -> usize {
    match version {
        IpVersion::Auto => 0,
        IpVersion::V4 => 1,
        IpVersion::V6 => 2,
    }
}

/// UI application state; owns tabs, caches, the active view window, and the
/// shared window chrome.
pub struct UiApp {
    pub(crate) tabs: Vec<Tab>,
    pub(crate) closing: std::sync::Mutex<Vec<std::thread::JoinHandle<()>>>,
    pub(crate) active: Option<usize>,
    pub(crate) factory: Option<HostFactory>,
    pub(crate) input: String,
    pub(crate) input_cursor: usize,
    pub(crate) input_active: bool,
    pub(crate) input_selected: bool,
    pub(crate) input_error: Option<String>,
    pub(crate) theme: ThemeChoice,
    pub(crate) ip_version: IpVersion,
    pub(crate) ip_menu_open: bool,
    pub(crate) ip_menu_index: usize,
    pub(crate) lang: Lang,
    pub(crate) language_menu_open: bool,
    pub(crate) language_menu_index: usize,
    pub(crate) scale: u32,
    pub(crate) font_px: u32,
    pub(crate) font_input: String,
    pub(crate) font_input_active: bool,
    pub(crate) font_input_selected: bool,
    pub(crate) size_input: String,
    pub(crate) size_input_active: bool,
    pub(crate) size_input_selected: bool,
    pub(crate) dscp_input: String,
    pub(crate) dscp_input_active: bool,
    pub(crate) dscp_input_selected: bool,
    pub(crate) clipboard_pending: Option<String>,
    pub(crate) copy_flash: Option<(table::CopyFlash, Instant)>,
    pub(crate) copy_popup: Option<(table::CopyPopup, Instant)>,
    pub(crate) zoom_pct: u32,
    pub(crate) metrics: Metrics,
    pub(crate) split_x_ratio: f32,
    pub(crate) split_y_ratio: f32,
    pub(crate) layout: Layout,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) wants_quit: bool,
    pub(crate) window_command: Option<WindowCommand>,
    pub(crate) maximized: bool,
    pub(crate) needs_redraw: bool,
    pub(crate) hover: Option<(i32, i32)>,
    pub(crate) hover_target: HoverTarget,
    pub(crate) drag: Option<DragMode>,
    pub(crate) table_hover: Option<usize>,
    pub(crate) tab_bar_cache: Cell<Option<(TabBarCacheKey, tabs::TabBarLayout)>>,
    pub(crate) help_open: bool,
    pub(crate) settings_open: bool,
    pub(crate) default_span_ms: u64,
    pub(crate) state_path: Option<PathBuf>,
    pub(crate) state_dirty: AtomicBool,
    pub(crate) state_dirty_at: Option<Instant>,
    pub(crate) state_error: std::sync::Mutex<Option<String>>,
    pub(crate) footer_status: Option<FooterStatus>,
    pub(crate) footer_status_at: Option<Instant>,
    pub(crate) screenshot: Option<PathBuf>,
    pub(crate) screenshot_written: bool,
    pub(crate) screenshot_result: Option<Result<(), String>>,
    pub(crate) exit_after: Option<Duration>,
    pub(crate) started: Instant,
    pub(crate) title_dirty: bool,
}

impl UiApp {
    /// Create the UI around one monitor source.
    pub fn new(source: Arc<dyn MonitorSource>, opts: UiOptions) -> Self {
        Self::with_factory(Some(source), opts, None)
    }

    /// Create the UI with an optional initial tab and an optional host factory.
    pub fn with_factory(
        initial: Option<Arc<dyn MonitorSource>>,
        opts: UiOptions,
        factory: Option<HostFactory>,
    ) -> Self {
        Self::with_sources(initial.into_iter().collect(), opts, factory)
    }

    /// Create the UI with zero or more initial tabs.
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
            input_cursor: 0,
            input_active,
            input_selected: false,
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
            font_input_selected: false,
            size_input: DEFAULT_PACKET_SIZE.to_string(),
            size_input_active: false,
            size_input_selected: false,
            dscp_input: DEFAULT_DSCP.to_string(),
            dscp_input_active: false,
            dscp_input_selected: false,
            clipboard_pending: None,
            copy_flash: None,
            copy_popup: None,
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
            hover_target: HoverTarget::None,
            drag: None,
            table_hover: None,
            tab_bar_cache: Cell::new(None),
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
            UiEvent::MouseLeave => {
                let had_hover = self.hover.take().is_some()
                    | self.table_hover.take().is_some()
                    | (self.hover_target != HoverTarget::None);
                self.hover_target = HoverTarget::None;
                if had_hover {
                    self.needs_redraw = true;
                }
                had_hover
            }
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
                    self.hover_target = HoverTarget::None;
                    self.table_hover = None;
                    self.drag = None;
                    self.input_active = false;
                    self.input_selected = false;
                    self.input_error = None;
                    self.blur_probe_inputs();
                    if self.font_input_active {
                        self.font_input_active = false;
                        self.font_input_selected = false;
                        self.commit_font_input();
                    }
                }
                self.needs_redraw = true;
                true
            }
        }
    }

    /// Poll monitor generations and timers; returns whether a redraw is needed.
    pub fn update(&mut self) -> bool {
        self.reap_stop_threads();
        for (index, tab) in self.tabs.iter_mut().enumerate() {
            let generation = tab.source.generation();
            if generation != tab.last_generation {
                let is_active = self.active == Some(index);
                let prev_secs = tab.elapsed_secs();
                tab.refresh(&self.layout);
                if is_active || tab.elapsed_secs() != prev_secs {
                    self.needs_redraw = true;
                }
            }
        }
        if let Some((_, started)) = self.copy_flash {
            if started.elapsed() >= COPY_FLASH_DURATION {
                self.copy_flash = None;
            }
            self.needs_redraw = true;
        }
        if let Some((_, started)) = self.copy_popup.as_ref() {
            let elapsed = started.elapsed();
            if copy_popup_alpha(elapsed).is_none() {
                self.copy_popup = None;
                self.needs_redraw = true;
            } else if elapsed >= COPY_POPUP_HOLD {
                self.needs_redraw = true;
            }
        }
        if self.exit_after.is_some_and(|deadline| {
            self.started
                .elapsed()
                .saturating_add(Duration::from_millis(100))
                >= deadline
        }) {
            self.needs_redraw = true;
        }
        if let Some(posted) = self.footer_status_at {
            let elapsed = posted.elapsed();
            if elapsed >= STATUS_TTL || status_toast_alpha(elapsed).is_none() {
                self.footer_status = None;
                self.footer_status_at = None;
                self.needs_redraw = true;
            } else if elapsed >= STATUS_HOLD {
                self.needs_redraw = true;
            }
        }
        if self.state_path.is_some()
            && self.state_dirty.load(Ordering::SeqCst)
            && self
                .state_dirty_at
                .is_some_and(|changed| changed.elapsed() >= STATE_SAVE_DEBOUNCE)
        {
            let _ = self.save_state();
            self.state_dirty_at = None;
        }
        self.needs_redraw
    }

    /// Whether a short UI animation or pointer drag needs high-frequency frames.
    pub fn has_active_animation(&self) -> bool {
        self.drag.is_some()
            || self.copy_flash.is_some()
            || self
                .copy_popup
                .as_ref()
                .is_some_and(|(_, started)| started.elapsed() >= COPY_POPUP_HOLD)
            || self
                .footer_status_at
                .is_some_and(|posted| posted.elapsed() >= STATUS_HOLD)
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

    pub(crate) fn active_tab(&self) -> Option<&Tab> {
        self.active.and_then(|index| self.tabs.get(index))
    }

    pub(crate) fn active_tab_mut(&mut self) -> Option<&mut Tab> {
        self.active.and_then(move |index| self.tabs.get_mut(index))
    }
}

impl Drop for UiApp {
    fn drop(&mut self) {
        self.stop_all();
    }
}

#[cfg(test)]
mod tests;
