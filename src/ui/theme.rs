//! Dark and light palettes, hop colors, and integer-scaled layout metrics.

/// The two first-class UI themes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ThemeChoice {
    /// Dark theme (default unless `default-light` is enabled).
    Dark,
    /// Light theme.
    Light,
}

impl Default for ThemeChoice {
    fn default() -> Self {
        Self::DEFAULT
    }
}

impl ThemeChoice {
    /// Default theme compiled into this build.
    ///
    /// Defaults to dark unless the `default-light` feature is enabled. The
    /// settings toggle and `--theme` still select either theme at runtime.
    pub const DEFAULT: Self = if cfg!(feature = "default-light") {
        Self::Light
    } else {
        Self::Dark
    };
    /// Parse the value of `--theme`.
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "dark" => Some(Self::Dark),
            "light" => Some(Self::Light),
            _ => None,
        }
    }

    /// Lowercase name used by the CLI and settings.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Dark => "dark",
            Self::Light => "light",
        }
    }

    /// Palette for this choice.
    pub fn palette(self) -> &'static Theme {
        match self {
            Self::Dark => &DARK,
            Self::Light => &LIGHT,
        }
    }

    /// The other theme, used by the theme control.
    pub const fn toggled(self) -> Self {
        match self {
            Self::Dark => Self::Light,
            Self::Light => Self::Dark,
        }
    }
}

/// Colors used by the software renderer, all in `0x00RRGGBB`.
///
/// `hop_colors` holds twelve visually distinct lane colors; TTLs beyond the
/// twelfth reuse the palette in order. Text labels always accompany color, so
/// color is never the only carrier of meaning.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Theme {
    /// Window background.
    pub background: u32,
    /// Header, footer, gutter, and table background.
    pub panel: u32,
    /// Slightly raised control and row background.
    pub panel_alt: u32,
    /// Graph grid and separators.
    pub grid: u32,
    /// Primary text.
    pub text: u32,
    /// Secondary and disabled text (the "muted" role).
    pub muted: u32,
    /// Interactive accent.
    pub accent: u32,
    /// Loss marks, errors, and the degraded state.
    pub loss: u32,
    /// Recording stopped and other warning banners.
    pub warning: u32,
    /// Healthy status text.
    pub success: u32,
    /// Route-change marker and badge.
    pub route: u32,
    /// Target lane line and label.
    pub target: u32,
    /// Target lane background wash.
    pub target_bg: u32,
    /// Hovered table row / graph lane.
    pub row_hover: u32,
    /// Selected table row.
    pub row_selected: u32,
    /// Idle control background.
    pub button: u32,
    /// Selected/pressed control background.
    pub button_active: u32,
    /// Twelve distinct per-hop colors.
    pub hop_colors: [u32; 12],
}

impl Theme {
    /// Hop color for a 1-based TTL.
    pub fn hop_color(&self, ttl: u8) -> u32 {
        let index = usize::from(ttl.saturating_sub(1)) % self.hop_colors.len();
        self.hop_colors[index]
    }

    /// Alias for [`Self::muted`].
    pub const fn dim_text(&self) -> u32 {
        self.muted
    }
}

/// Dark theme palette (cool-slate neutrals).
pub const DARK: Theme = Theme {
    background: 0x000D_1117,
    panel: 0x0016_1B22,
    panel_alt: 0x001F_2631,
    grid: 0x0030_3846,
    text: 0x00E6_EDF3,
    muted: 0x008B_949E,
    accent: 0x0058_A6FF,
    loss: 0x00F8_5149,
    warning: 0x00D2_9922,
    success: 0x003F_B950,
    route: 0x00E3_B341,
    target: 0x0039_C5CF,
    target_bg: 0x0011_2A30,
    row_hover: 0x0023_2B38,
    row_selected: 0x0019_304D,
    button: 0x001C_222D,
    button_active: 0x001C_3657,
    hop_colors: [
        0x0058_A6FF,
        0x003F_B950,
        0x00E3_B341,
        0x00BC_8CFF,
        0x0039_C5CF,
        0x00FF_7B72,
        0x0079_C0FF,
        0x0056_D364,
        0x00FF_A657,
        0x00D2_A8FF,
        0x0056_D4DD,
        0x00F7_78BA,
    ],
};

/// Light theme with matched perceptual contrast and hue hierarchy.
pub const LIGHT: Theme = Theme {
    background: 0x00FF_FFFF,
    panel: 0x00F6_F8FA,
    panel_alt: 0x00EA_EFF5,
    grid: 0x00D0_D7DE,
    text: 0x001F_2328,
    muted: 0x0059_636E,
    accent: 0x0009_69DA,
    loss: 0x00CF_222E,
    warning: 0x009A_6700,
    success: 0x001A_7F37,
    route: 0x009A_6700,
    target: 0x000E_7490,
    target_bg: 0x00E6_F5F7,
    row_hover: 0x00E6_ECF3,
    row_selected: 0x00DD_F0FF,
    button: 0x00EE_F2F6,
    button_active: 0x00D4_E8FF,
    hop_colors: [
        0x0009_69DA,
        0x001A_7F37,
        0x009A_6700,
        0x0082_50DF,
        0x000E_7490,
        0x00CF_222E,
        0x0002_84C7,
        0x0015_803D,
        0x00BC_4C00,
        0x0066_39BA,
        0x000F_766E,
        0x00BF_3989,
    ],
};

/// Integer layout metrics at scale 1 and 2.
///
/// All values are physical pixels; the UI never uses fractional scaling.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Metrics {
    /// Header height (title line plus one control row).
    pub header_h: i32,
    /// Footer height.
    pub footer_h: i32,
    /// Left hop-label gutter width.
    pub gutter_w: i32,
    /// Statistics panel width.
    pub stats_w: i32,
    /// Time-axis height below the graph.
    pub axis_h: i32,
    /// General outer margin.
    pub margin: i32,
    /// Small padding between related items.
    pub padding: i32,
    /// Control button height.
    pub button_h: i32,
    /// Gap between controls.
    pub button_gap: i32,
    /// Horizontal button padding.
    pub button_pad_x: i32,
    /// Statistics header row height.
    pub table_header_h: i32,
    /// Statistics data row height.
    pub table_row_h: i32,
    /// Minimum graph band height before vertical scrolling.
    pub min_band_h: i32,
    /// Width of the shared Y-scale label strip inside the graph.
    pub y_axis_w: i32,
    /// Help overlay line spacing.
    pub help_line_h: i32,
}

impl Metrics {
    /// Metrics for a UI scale; only 1 and 2 are valid.
    pub const fn for_scale(scale: u32) -> Self {
        let s: i32 = if scale == 2 { 2 } else { 1 };
        Self {
            header_h: 40 * s,
            footer_h: 40 * s,
            gutter_w: 200 * s,
            stats_w: 500 * s,
            axis_h: 24 * s,
            margin: 8 * s,
            padding: 4 * s,
            button_h: 30 * s,
            button_gap: 6 * s,
            button_pad_x: 10 * s,
            table_header_h: 24 * s,
            table_row_h: 48 * s,
            min_band_h: 12 * s,
            y_axis_w: 38 * s,
            help_line_h: 15 * s,
        }
    }

    /// Metrics scaled by an integer zoom percentage (75..=200) while ensuring
    /// text rows and controls remain tall enough for `font_scale` (1, 2, or
    /// an explicit pixel height in `8..=32`).
    pub const fn for_zoom(zoom_pct: u32, font_scale: u32) -> Self {
        let px = crate::ui::font::pixel_height(font_scale);
        let px = if px == 0 { 13 } else { px } as i32;
        if zoom_pct == 100 && px == 13 {
            return Self::for_scale(1);
        }
        if zoom_pct == 200 && px == 26 {
            return Self::for_scale(2);
        }
        let fs: i32 = if px >= 22 { 2 } else { 1 };
        let z = if zoom_pct < 75 {
            75
        } else if zoom_pct > 200 {
            200
        } else {
            zoom_pct as i32
        };
        let line_h = px;
        let margin = scale_pct(8, z);
        let padding = scale_pct(4, z);
        let button_h = max_i32(scale_pct(30, z), line_h + 10 * fs);
        let header_h = max_i32(scale_pct(40, z), button_h + 8 * fs);
        let footer_h = max_i32(scale_pct(40, z), 2 * line_h + 2 * margin);
        let axis_h = max_i32(scale_pct(24, z), line_h + 8 * fs);
        let table_header_h = max_i32(scale_pct(24, z), line_h + 8 * fs);
        let table_row_h = max_i32(scale_pct(48, z), 3 * line_h + 8 * fs);
        let min_band_h = max_i32(scale_pct(12, z), 12 * fs);
        let adv = crate::ui::font::cell_advance(font_scale) as i32;
        let y_axis_w = max_i32(4 * adv + 6 * fs, 36 * fs);
        let help_line_h = max_i32(scale_pct(15, z), line_h + 2 * fs);
        Self {
            header_h,
            footer_h,
            gutter_w: scale_pct(200, z),
            stats_w: scale_pct(500, z),
            axis_h,
            margin,
            padding,
            button_h,
            button_gap: scale_pct(6, z),
            button_pad_x: scale_pct(8, z),
            table_header_h,
            table_row_h,
            min_band_h,
            y_axis_w,
            help_line_h,
        }
    }
}

const fn scale_pct(base: i32, z: i32) -> i32 {
    (base * z + 50) / 100
}

const fn max_i32(a: i32, b: i32) -> i32 {
    if a > b { a } else { b }
}

impl Default for Metrics {
    fn default() -> Self {
        Self::for_scale(1)
    }
}

/// Blend `src` into `dst` with an integer weight out of 8.
///
/// Used for range bars and lane washes without requiring alpha pixels.
pub fn blend(src: u32, dst: u32, weight: u32) -> u32 {
    let weight = weight.min(8);
    let inverse = 8 - weight;
    let mix = |shift: u32| {
        let src_part = ((src >> shift) & 0xFF) * weight;
        let dst_part = ((dst >> shift) & 0xFF) * inverse;
        (src_part + dst_part) / 8
    };
    (mix(16) << 16) | (mix(8) << 8) | mix(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn theme_names_and_defaults_are_stable() {
        let expected_default = if cfg!(feature = "default-light") {
            ThemeChoice::Light
        } else {
            ThemeChoice::Dark
        };
        assert_eq!(ThemeChoice::default(), expected_default);
        assert_eq!(ThemeChoice::parse("dark"), Some(ThemeChoice::Dark));
        assert_eq!(ThemeChoice::parse("light"), Some(ThemeChoice::Light));
        assert_eq!(ThemeChoice::parse("Dark"), None);
        assert_eq!(ThemeChoice::parse(""), None);
        assert_eq!(ThemeChoice::Dark.as_str(), "dark");
        assert_eq!(ThemeChoice::Light.as_str(), "light");
        assert_eq!(ThemeChoice::Dark.toggled(), ThemeChoice::Light);
        assert_eq!(ThemeChoice::Light.toggled(), ThemeChoice::Dark);
    }

    #[test]
    fn palettes_have_distinct_backgrounds_and_lane_colors() {
        assert_ne!(DARK.background, LIGHT.background);
        assert_ne!(DARK.loss, LIGHT.loss);
        assert_eq!(ThemeChoice::Dark.palette().background, DARK.background);
        assert_eq!(ThemeChoice::Light.palette().background, LIGHT.background);
        for color in [
            DARK.background,
            DARK.panel,
            DARK.panel_alt,
            DARK.text,
            DARK.muted,
            DARK.accent,
            DARK.loss,
            DARK.grid,
            DARK.route,
            DARK.warning,
            DARK.success,
            DARK.target,
            DARK.target_bg,
            DARK.row_hover,
            DARK.row_selected,
            DARK.button,
            DARK.button_active,
            LIGHT.background,
            LIGHT.panel,
            LIGHT.panel_alt,
            LIGHT.text,
            LIGHT.muted,
            LIGHT.accent,
            LIGHT.loss,
            LIGHT.grid,
            LIGHT.route,
            LIGHT.warning,
            LIGHT.success,
            LIGHT.target,
            LIGHT.target_bg,
            LIGHT.row_hover,
            LIGHT.row_selected,
            LIGHT.button,
            LIGHT.button_active,
        ] {
            assert_eq!(color & 0xFF00_0000, 0);
        }
        assert_eq!(DARK.dim_text(), DARK.muted);
    }

    #[test]
    fn hop_colors_are_distinct_and_cycle_safely() {
        for theme in [&DARK, &LIGHT] {
            let mut seen = [0_u32; 12];
            for (index, color) in theme.hop_colors.iter().enumerate() {
                assert_eq!(color & 0xFF00_0000, 0);
                assert!(!seen.contains(color), "duplicate hop color {color:08x}");
                seen[index] = *color;
                assert_eq!(theme.hop_color(index as u8 + 1), *color);
            }
            assert_eq!(theme.hop_color(0), theme.hop_colors[0]);
            assert_eq!(theme.hop_color(13), theme.hop_colors[0]);
            assert_eq!(theme.hop_color(24), theme.hop_colors[11]);
        }
    }

    #[test]
    fn metrics_double_with_scale() {
        let one = Metrics::for_scale(1);
        let two = Metrics::for_scale(2);
        for (a, b) in [
            (one.header_h, two.header_h),
            (one.footer_h, two.footer_h),
            (one.gutter_w, two.gutter_w),
            (one.stats_w, two.stats_w),
            (one.axis_h, two.axis_h),
            (one.button_h, two.button_h),
            (one.table_row_h, two.table_row_h),
        ] {
            assert_eq!(b, a * 2);
        }
        assert_eq!(Metrics::for_scale(0), one);
        assert_eq!(Metrics::for_scale(99), one);
        assert_eq!(one.header_h, 40);
        assert_eq!(one.footer_h, 40);
        assert_eq!(one.gutter_w, 200);
        assert_eq!(one.stats_w, 500);
        assert_eq!(one.axis_h, 24);
    }

    #[test]
    fn blend_moves_toward_source() {
        assert_eq!(blend(0x00FF_FFFF, 0x0000_0000, 8), 0x00FF_FFFF);
        assert_eq!(blend(0x00FF_FFFF, 0x0000_0000, 0), 0x0000_0000);
        assert_eq!(blend(0x00FF_FFFF, 0x0000_0000, 4), 0x007F_7F7F);
        assert_eq!(blend(0x00FF_0000, 0x0000_FF00, 4), 0x007F_7F00);
    }
}
