//! Material Design 3 主题：动态配色与角色色。
//!
//! 颜色由种子色生成：先用 OKLCH 取种子色的色相与彩度，按 M3 的 tone（L*）梯度生成
//! tonal palette，再按 M3 规范的角色表映射成浅色 / 深色两套角色色。
//! gpui-component 的 `ThemeColor` 字段由这些角色色填充；视图里自绘的元素直接读
//! [`tokens`]，所以切换明暗或种子色不需要改视图代码。
//!
//! 规范里没有 success / warning 角色，这里用固定色相的 tonal palette 补上，
//! 供评分、成功提示这类语义使用。

use std::sync::{OnceLock, RwLock};

use gpui_kit::component::{Colorize, Theme, ThemeColor, ThemeMode};
use gpui_kit::{App, BoxShadow, FontWeight, Hsla, Styled, px, rgb};

/// 默认种子色：M3 基线紫。
pub const DEFAULT_SEED: u32 = 0x6750A4;

/// 设置页里可选的种子色。
pub const SEED_PRESETS: [(&str, u32); 5] = [
    ("紫", 0x6750A4),
    ("蓝", 0x0B57D0),
    ("青", 0x006874),
    ("绿", 0x146C2E),
    ("琥珀", 0x8B5000),
];

/// 明暗模式。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
    Light,
    Dark,
}

impl Mode {
    pub fn key(self) -> &'static str {
        match self {
            Mode::Light => "light",
            Mode::Dark => "dark",
        }
    }

    pub fn from_key(key: &str) -> Mode {
        if key.trim().eq_ignore_ascii_case("dark") {
            Mode::Dark
        } else {
            Mode::Light
        }
    }
}

/// M3 形状 token（圆角，px）。
#[allow(dead_code)]
pub mod shape {
    pub const EXTRA_SMALL: f32 = 4.0;
    pub const SMALL: f32 = 8.0;
    pub const MEDIUM: f32 = 12.0;
    pub const LARGE: f32 = 16.0;
    pub const EXTRA_LARGE: f32 = 28.0;
    pub const FULL: f32 = 9999.0;
}

/// M3 状态层不透明度。
pub mod state {
    pub const HOVER: f32 = 0.08;
    pub const PRESSED: f32 = 0.12;
}

/// 导航尺寸。
pub mod nav {
    /// 导航栏（rail）宽度。
    pub const RAIL_WIDTH: f32 = 80.0;
    /// 展开的导航抽屉宽度。
    pub const DRAWER_WIDTH: f32 = 280.0;
    /// 页面内容左右留白。
    pub const PAGE_MARGIN: f32 = 24.0;
}

/// M3 角色色。
#[allow(dead_code)]
#[derive(Clone, Copy)]
pub struct Tokens {
    pub primary: Hsla,
    pub on_primary: Hsla,
    pub primary_container: Hsla,
    pub on_primary_container: Hsla,
    pub secondary: Hsla,
    pub on_secondary: Hsla,
    pub secondary_container: Hsla,
    pub on_secondary_container: Hsla,
    pub tertiary: Hsla,
    pub on_tertiary: Hsla,
    pub tertiary_container: Hsla,
    pub on_tertiary_container: Hsla,
    pub error: Hsla,
    pub on_error: Hsla,
    pub error_container: Hsla,
    pub on_error_container: Hsla,
    pub success: Hsla,
    pub on_success: Hsla,
    pub success_container: Hsla,
    pub on_success_container: Hsla,
    pub warning: Hsla,
    pub on_warning: Hsla,
    pub background: Hsla,
    pub on_background: Hsla,
    pub surface: Hsla,
    pub on_surface: Hsla,
    pub surface_dim: Hsla,
    pub surface_bright: Hsla,
    pub surface_container_lowest: Hsla,
    pub surface_container_low: Hsla,
    pub surface_container: Hsla,
    pub surface_container_high: Hsla,
    pub surface_container_highest: Hsla,
    pub on_surface_variant: Hsla,
    pub surface_variant: Hsla,
    pub outline: Hsla,
    pub outline_variant: Hsla,
    pub inverse_surface: Hsla,
    pub inverse_on_surface: Hsla,
    pub inverse_primary: Hsla,
    pub shadow: Hsla,
    pub scrim: Hsla,
    pub surface_tint: Hsla,
}

fn hex(value: u32) -> Hsla {
    rgb(value).into()
}

fn srgb_to_linear(c: f32) -> f32 {
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

fn linear_to_srgb(c: f32) -> f32 {
    if c <= 0.0031308 {
        12.92 * c
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    }
}

struct Oklch {
    c: f32,
    h: f32,
}

fn hex_to_oklch(value: u32) -> Oklch {
    let channel = |shift: u32| srgb_to_linear(((value >> shift) & 0xFF) as f32 / 255.0);
    let (r, g, b) = (channel(16), channel(8), channel(0));
    let l = (0.4122214708 * r + 0.5363325363 * g + 0.0514459929 * b).cbrt();
    let m = (0.2119034982 * r + 0.6806995451 * g + 0.1073969566 * b).cbrt();
    let s = (0.0883024619 * r + 0.2817188376 * g + 0.6299787005 * b).cbrt();
    let a = 1.9779984951 * l - 2.4285922050 * m + 0.4505937099 * s;
    let b_axis = 0.0259040371 * l + 0.7827717662 * m - 0.8086757660 * s;
    Oklch {
        c: a.hypot(b_axis),
        h: (b_axis.atan2(a).to_degrees() + 360.0) % 360.0,
    }
}

fn oklch_to_linear_rgb(l: f32, c: f32, h: f32) -> [f32; 3] {
    let radians = h.to_radians();
    let (a, b) = (c * radians.cos(), c * radians.sin());
    let l_ = (l + 0.3963377774 * a + 0.2158037573 * b).powi(3);
    let m = (l - 0.1055613458 * a - 0.0638541728 * b).powi(3);
    let s = (l - 0.0894841775 * a - 1.2914855480 * b).powi(3);
    [
        4.0767416621 * l_ - 3.3077115913 * m + 0.2309699292 * s,
        -1.2684380046 * l_ + 2.6097574011 * m - 0.3413193965 * s,
        -0.0041960863 * l_ - 0.7034186147 * m + 1.7076147010 * s,
    ]
}

fn in_gamut(rgb: [f32; 3]) -> bool {
    rgb.iter().all(|v| (-1e-4..=1.0 + 1e-4).contains(v))
}

/// tonal palette 里某个 tone（L*，0–100）对应的 sRGB 颜色。
///
/// 彩度超出 sRGB 色域时按二分法收敛到色域边界，色相保持不变。
fn tone(h: f32, c: f32, t: f32) -> u32 {
    // tone 0 / 100 按定义就是纯黑与纯白，不走色域收敛，避免残留彩度。
    if t <= 0.0 {
        return 0x000000;
    }
    if t >= 100.0 {
        return 0xFFFFFF;
    }
    let y = if t <= 8.0 {
        t / 903.2962962
    } else {
        ((t + 16.0) / 116.0).powi(3)
    };
    let lightness = y.cbrt().min(1.0);
    let mut chroma = c;
    if !in_gamut(oklch_to_linear_rgb(lightness, c, h)) {
        let (mut low, mut high) = (0.0_f32, c);
        for _ in 0..20 {
            let mid = (low + high) / 2.0;
            if in_gamut(oklch_to_linear_rgb(lightness, mid, h)) {
                low = mid;
            } else {
                high = mid;
            }
        }
        chroma = low;
    }
    let to_byte = |v: f32| (linear_to_srgb(v.clamp(0.0, 1.0)) * 255.0).round().clamp(0.0, 255.0) as u32;
    let [r, g, b] = oklch_to_linear_rgb(lightness, chroma, h).map(to_byte);
    (r << 16) | (g << 8) | b
}

/// 固定色相与彩度的 tonal palette。
#[derive(Clone, Copy)]
struct TonalPalette {
    h: f32,
    c: f32,
}

impl TonalPalette {
    fn tone(self, t: f32) -> Hsla {
        hex(tone(self.h, self.c, t))
    }
}

struct Palettes {
    primary: TonalPalette,
    secondary: TonalPalette,
    tertiary: TonalPalette,
    neutral: TonalPalette,
    neutral_variant: TonalPalette,
    error: TonalPalette,
    success: TonalPalette,
    warning: TonalPalette,
}

fn palettes(seed: u32) -> Palettes {
    let source = hex_to_oklch(seed);
    // 彩度上限贴合 M3  tonal palette（约 48 对应 OKLCH 0.10~0.11），避免收敛到色域边界变成荧光色。
    let primary_chroma = source.c.clamp(0.085, 0.11);
    Palettes {
        primary: TonalPalette { h: source.h, c: primary_chroma },
        secondary: TonalPalette { h: source.h, c: primary_chroma / 3.0 },
        tertiary: TonalPalette { h: (source.h + 60.0) % 360.0, c: primary_chroma / 2.0 },
        neutral: TonalPalette { h: source.h, c: 0.012 },
        neutral_variant: TonalPalette { h: source.h, c: 0.03 },
        error: TonalPalette { h: 27.0, c: 0.19 },
        success: TonalPalette { h: 145.0, c: 0.085 },
        warning: TonalPalette { h: 70.0, c: 0.15 },
    }
}

/// 由种子色生成一套 M3 角色色。
pub fn scheme(seed: u32, dark: bool) -> Tokens {
    let p = palettes(seed);
    if dark {
        Tokens {
            primary: p.primary.tone(80.0),
            on_primary: p.primary.tone(20.0),
            primary_container: p.primary.tone(30.0),
            on_primary_container: p.primary.tone(90.0),
            secondary: p.secondary.tone(80.0),
            on_secondary: p.secondary.tone(20.0),
            secondary_container: p.secondary.tone(30.0),
            on_secondary_container: p.secondary.tone(90.0),
            tertiary: p.tertiary.tone(80.0),
            on_tertiary: p.tertiary.tone(20.0),
            tertiary_container: p.tertiary.tone(30.0),
            on_tertiary_container: p.tertiary.tone(90.0),
            error: p.error.tone(80.0),
            on_error: p.error.tone(20.0),
            error_container: p.error.tone(30.0),
            on_error_container: p.error.tone(90.0),
            success: p.success.tone(80.0),
            on_success: p.success.tone(20.0),
            success_container: p.success.tone(30.0),
            on_success_container: p.success.tone(90.0),
            warning: p.warning.tone(80.0),
            on_warning: p.warning.tone(20.0),
            background: p.neutral.tone(6.0),
            on_background: p.neutral.tone(90.0),
            surface: p.neutral.tone(6.0),
            on_surface: p.neutral.tone(90.0),
            surface_dim: p.neutral.tone(6.0),
            surface_bright: p.neutral.tone(24.0),
            surface_container_lowest: p.neutral.tone(4.0),
            surface_container_low: p.neutral.tone(10.0),
            surface_container: p.neutral.tone(12.0),
            surface_container_high: p.neutral.tone(17.0),
            surface_container_highest: p.neutral.tone(22.0),
            on_surface_variant: p.neutral_variant.tone(80.0),
            surface_variant: p.neutral_variant.tone(30.0),
            outline: p.neutral_variant.tone(60.0),
            outline_variant: p.neutral_variant.tone(30.0),
            inverse_surface: p.neutral.tone(90.0),
            inverse_on_surface: p.neutral.tone(20.0),
            inverse_primary: p.primary.tone(40.0),
            shadow: p.neutral.tone(0.0),
            scrim: p.neutral.tone(0.0),
            surface_tint: p.primary.tone(80.0),
        }
    } else {
        Tokens {
            primary: p.primary.tone(40.0),
            on_primary: p.primary.tone(100.0),
            primary_container: p.primary.tone(90.0),
            on_primary_container: p.primary.tone(10.0),
            secondary: p.secondary.tone(40.0),
            on_secondary: p.secondary.tone(100.0),
            secondary_container: p.secondary.tone(90.0),
            on_secondary_container: p.secondary.tone(10.0),
            tertiary: p.tertiary.tone(40.0),
            on_tertiary: p.tertiary.tone(100.0),
            tertiary_container: p.tertiary.tone(90.0),
            on_tertiary_container: p.tertiary.tone(10.0),
            error: p.error.tone(40.0),
            on_error: p.error.tone(100.0),
            error_container: p.error.tone(90.0),
            on_error_container: p.error.tone(10.0),
            success: p.success.tone(40.0),
            on_success: p.success.tone(100.0),
            success_container: p.success.tone(90.0),
            on_success_container: p.success.tone(10.0),
            warning: p.warning.tone(40.0),
            on_warning: p.warning.tone(100.0),
            background: p.neutral.tone(98.0),
            on_background: p.neutral.tone(10.0),
            surface: p.neutral.tone(98.0),
            on_surface: p.neutral.tone(10.0),
            surface_dim: p.neutral.tone(87.0),
            surface_bright: p.neutral.tone(99.0),
            surface_container_lowest: p.neutral.tone(100.0),
            surface_container_low: p.neutral.tone(96.0),
            surface_container: p.neutral.tone(94.0),
            surface_container_high: p.neutral.tone(92.0),
            surface_container_highest: p.neutral.tone(90.0),
            on_surface_variant: p.neutral_variant.tone(30.0),
            surface_variant: p.neutral_variant.tone(90.0),
            outline: p.neutral_variant.tone(50.0),
            outline_variant: p.neutral_variant.tone(80.0),
            inverse_surface: p.neutral.tone(20.0),
            inverse_on_surface: p.neutral.tone(95.0),
            inverse_primary: p.primary.tone(80.0),
            shadow: p.neutral.tone(0.0),
            scrim: p.neutral.tone(0.0),
            surface_tint: p.primary.tone(40.0),
        }
    }
}

static TOKENS: OnceLock<RwLock<Tokens>> = OnceLock::new();

fn store() -> &'static RwLock<Tokens> {
    TOKENS.get_or_init(|| RwLock::new(scheme(DEFAULT_SEED, false)))
}

/// 当前生效的角色色。
pub fn tokens() -> Tokens {
    *store().read().unwrap_or_else(|error| error.into_inner())
}

/// 在底色上叠一层状态层（hover / pressed）。
pub fn state_layer(base: Hsla, on: Hsla, opacity: f32) -> Hsla {
    base.mix_oklab(on, 1.0 - opacity)
}

/// M3 高度（阴影）。level 1–3，超出范围按 3 处理。
pub fn elevation(level: u8) -> Vec<BoxShadow> {
    let shadow = tokens().shadow;
    let key = shadow.alpha(0.30);
    let ambient = shadow.alpha(0.15);
    match level {
        1 => vec![
            BoxShadow::new(px(0.), px(1.), key).blur_radius(px(2.)),
            BoxShadow::new(px(0.), px(1.), ambient)
                .blur_radius(px(3.))
                .spread_radius(px(1.)),
        ],
        2 => vec![
            BoxShadow::new(px(0.), px(1.), key).blur_radius(px(2.)),
            BoxShadow::new(px(0.), px(2.), ambient)
                .blur_radius(px(6.))
                .spread_radius(px(2.)),
        ],
        _ => vec![
            BoxShadow::new(px(0.), px(1.), key).blur_radius(px(3.)),
            BoxShadow::new(px(0.), px(4.), ambient)
                .blur_radius(px(8.))
                .spread_radius(px(3.)),
        ],
    }
}

/// 应用 M3 主题：刷新角色色缓存，并把角色色映射到 gpui-component 的主题字段。
pub fn apply(cx: &mut App, mode: Mode, seed: u32) {
    let tokens = scheme(seed, mode == Mode::Dark);
    *store().write().unwrap_or_else(|error| error.into_inner()) = tokens;

    let gpui_mode = match mode {
        Mode::Light => ThemeMode::Light,
        Mode::Dark => ThemeMode::Dark,
    };
    Theme::change(gpui_mode, None, cx);
    Theme::update(cx, |theme| {
        map_colors(&mut theme.colors, &tokens);
        theme.radius = px(shape::SMALL);
        theme.radius_lg = px(shape::LARGE);
    });
}

fn map_colors(c: &mut ThemeColor, t: &Tokens) {
    let hover = state::HOVER;
    let pressed = state::PRESSED;

    c.background = t.surface;
    c.foreground = t.on_surface;
    c.border = t.outline_variant;
    c.muted = t.surface_container_high;
    c.muted_foreground = t.on_surface_variant;

    c.secondary = t.secondary_container;
    c.secondary_hover = state_layer(t.secondary_container, t.on_secondary_container, hover);
    c.secondary_active = state_layer(t.secondary_container, t.on_secondary_container, pressed);
    c.secondary_foreground = t.on_secondary_container;

    c.input = t.outline;
    c.title_bar = t.surface_container;
    c.title_bar_border = t.surface_container;

    c.sidebar = t.surface_container_low;
    c.sidebar_accent = t.secondary_container;
    c.sidebar_accent_foreground = t.on_secondary_container;
    c.sidebar_border = t.surface_container_low;
    c.sidebar_foreground = t.on_surface_variant;
    c.sidebar_primary = t.primary;
    c.sidebar_primary_foreground = t.on_primary;

    c.group_box = t.surface;
    c.group_box_foreground = t.on_surface;
    c.popover = t.surface_container;
    c.popover_foreground = t.on_surface;

    c.list = t.surface;
    c.list_hover = state_layer(t.surface, t.on_surface, hover);
    c.list_active = t.secondary_container;
    c.list_active_border = t.secondary_container;
    c.list_even = t.surface;
    c.list_head = t.surface_container;

    c.scrollbar_thumb = t.outline_variant;
    c.scrollbar_thumb_hover = t.outline;

    c.primary = t.primary;
    c.primary_hover = state_layer(t.primary, t.on_primary, hover);
    c.primary_active = state_layer(t.primary, t.on_primary, pressed);
    c.primary_foreground = t.on_primary;

    c.button_primary = t.primary;
    c.button_primary_hover = state_layer(t.primary, t.on_primary, hover);
    c.button_primary_active = state_layer(t.primary, t.on_primary, pressed);
    c.button_primary_foreground = t.on_primary;

    c.button_secondary = t.secondary_container;
    c.button_secondary_hover = state_layer(t.secondary_container, t.on_secondary_container, hover);
    c.button_secondary_active = state_layer(t.secondary_container, t.on_secondary_container, pressed);
    c.button_secondary_foreground = t.on_secondary_container;

    c.button = t.surface;
    c.button_hover = state_layer(t.surface, t.on_surface, hover);
    c.button_active = state_layer(t.surface, t.on_surface, pressed);
    c.button_foreground = t.on_surface;

    c.button_danger = t.error;
    c.button_danger_hover = state_layer(t.error, t.on_error, hover);
    c.button_danger_active = state_layer(t.error, t.on_error, pressed);
    c.button_danger_foreground = t.on_error;

    c.danger = t.error;
    c.danger_hover = state_layer(t.error, t.on_error, hover);
    c.danger_active = state_layer(t.error, t.on_error, pressed);
    c.danger_foreground = t.on_error;

    c.success = t.success;
    c.success_hover = state_layer(t.success, t.on_success, hover);
    c.success_active = state_layer(t.success, t.on_success, pressed);
    c.success_foreground = t.on_success;

    c.warning = t.warning;
    c.warning_hover = state_layer(t.warning, t.on_warning, hover);
    c.warning_active = state_layer(t.warning, t.on_warning, pressed);
    c.warning_foreground = t.on_warning;

    c.info = t.primary;
    c.info_hover = state_layer(t.primary, t.on_primary, hover);
    c.info_active = state_layer(t.primary, t.on_primary, pressed);
    c.info_foreground = t.on_primary;

    c.link = t.primary;
    c.link_hover = t.primary;
    c.link_active = t.primary;
    c.ring = t.primary;
    c.caret = t.primary;
    c.selection = t.primary_container;
    c.progress_bar = t.primary;
    c.accent = t.secondary_container;
    c.accent_foreground = t.on_secondary_container;

    c.switch = t.surface_container_highest;
    c.switch_thumb = t.surface;
    c.slider_bar = t.surface_container_highest;
    c.slider_thumb = t.primary;
    c.skeleton = t.surface_container_highest;
    c.overlay = t.scrim.alpha(0.32);
    c.window_border = t.outline_variant;
    c.drag_border = t.primary;
    c.drop_target = t.primary_container;

    c.tab = t.surface;
    c.tab_active = t.surface;
    c.tab_active_foreground = t.primary;
    c.tab_bar = t.surface;
    c.tab_bar_segmented = t.surface_container;
    c.tab_foreground = t.on_surface_variant;

    c.table = t.surface;
    c.table_active = t.secondary_container;
    c.table_active_border = t.outline_variant;
    c.table_even = t.surface;
    c.table_head = t.surface_container;
    c.table_head_foreground = t.on_surface_variant;
    c.table_hover = state_layer(t.surface, t.on_surface, hover);
    c.table_row_border = t.outline_variant;

    c.status_bar = t.surface_container;
    c.status_bar_border = t.surface_container;
}

/// M3 字体层级。名字与规范一致，尺寸与行高按 px 固定，不跟随 rem。
#[allow(dead_code)]
pub trait M3Type: Styled + Sized {
    fn display_small(self) -> Self {
        self.text_size(px(36.)).line_height(px(44.))
    }
    fn headline_large(self) -> Self {
        self.text_size(px(32.)).line_height(px(40.))
    }
    fn headline_medium(self) -> Self {
        self.text_size(px(28.)).line_height(px(36.))
    }
    fn headline_small(self) -> Self {
        self.text_size(px(24.)).line_height(px(32.))
    }
    fn title_large(self) -> Self {
        self.text_size(px(22.)).line_height(px(28.)).font_weight(FontWeight::MEDIUM)
    }
    fn title_medium(self) -> Self {
        self.text_size(px(16.)).line_height(px(24.)).font_weight(FontWeight::MEDIUM)
    }
    fn title_small(self) -> Self {
        self.text_size(px(14.)).line_height(px(20.)).font_weight(FontWeight::MEDIUM)
    }
    fn body_large(self) -> Self {
        self.text_size(px(16.)).line_height(px(24.))
    }
    fn body_medium(self) -> Self {
        self.text_size(px(14.)).line_height(px(20.))
    }
    fn body_small(self) -> Self {
        self.text_size(px(12.)).line_height(px(16.))
    }
    fn label_large(self) -> Self {
        self.text_size(px(14.)).line_height(px(20.)).font_weight(FontWeight::MEDIUM)
    }
    fn label_medium(self) -> Self {
        self.text_size(px(12.)).line_height(px(16.)).font_weight(FontWeight::MEDIUM)
    }
    fn label_small(self) -> Self {
        self.text_size(px(11.)).line_height(px(16.)).font_weight(FontWeight::MEDIUM)
    }
}

impl<T: Styled + Sized> M3Type for T {}

#[cfg(test)]
mod tests {
    use super::*;

    fn luminance(value: u32) -> f32 {
        let channel = |shift: u32| srgb_to_linear(((value >> shift) & 0xFF) as f32 / 255.0);
        0.2126 * channel(16) + 0.7152 * channel(8) + 0.0722 * channel(0)
    }

    fn contrast(a: u32, b: u32) -> f32 {
        let (high, low) = {
            let (x, y) = (luminance(a), luminance(b));
            if x > y { (x, y) } else { (y, x) }
        };
        (high + 0.05) / (low + 0.05)
    }

    fn to_hex(color: Hsla) -> u32 {
        let rgba = color.to_rgb();
        let byte = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u32;
        (byte(rgba.r) << 16) | (byte(rgba.g) << 8) | byte(rgba.b)
    }

    #[test]
    fn tone_endpoints_are_black_and_white() {
        assert_eq!(tone(296.0, 0.14, 0.0), 0x000000);
        assert_eq!(tone(296.0, 0.14, 100.0), 0xFFFFFF);
    }

    #[test]
    fn tone_is_deterministic_and_in_gamut() {
        for seed in [DEFAULT_SEED, 0x0B57D0, 0x006874, 0x146C2E, 0x8B5000] {
            let palette = palettes(seed).primary;
            for t in [0.0, 10.0, 20.0, 30.0, 40.0, 50.0, 60.0, 70.0, 80.0, 90.0, 95.0, 100.0] {
                let value = tone(palette.h, palette.c, t);
                assert_eq!(value, tone(palette.h, palette.c, t));
                assert!(value <= 0xFFFFFF);
            }
        }
    }

    #[test]
    fn text_pairs_meet_contrast_in_both_modes() {
        for seed in [DEFAULT_SEED, 0x0B57D0, 0x006874, 0x146C2E, 0x8B5000] {
            for dark in [false, true] {
                let t = scheme(seed, dark);
                let pairs = [
                    (t.on_surface, t.surface),
                    (t.on_surface_variant, t.surface),
                    (t.on_primary, t.primary),
                    (t.on_primary_container, t.primary_container),
                    (t.on_secondary_container, t.secondary_container),
                    (t.on_error, t.error),
                    (t.on_surface, t.surface_container_high),
                ];
                for (foreground, background) in pairs {
                    let ratio = contrast(to_hex(foreground), to_hex(background));
                    assert!(
                        ratio >= 4.5,
                        "seed {seed:#08X} dark {dark}: contrast {ratio:.2} too low"
                    );
                }
            }
        }
    }

    #[test]
    fn dark_scheme_is_darker_than_light_scheme() {
        let light = scheme(DEFAULT_SEED, false);
        let dark = scheme(DEFAULT_SEED, true);
        assert!(luminance(to_hex(dark.surface)) < luminance(to_hex(light.surface)));
        assert!(luminance(to_hex(dark.primary)) > luminance(to_hex(light.primary)));
    }

    #[test]
    fn dark_primary_stays_soft_not_neon() {
        for seed in [DEFAULT_SEED, 0x0B57D0, 0x006874, 0x146C2E, 0x8B5000] {
            let hex = to_hex(scheme(seed, true).primary);
            let channels = [(hex >> 16) & 0xFF, (hex >> 8) & 0xFF, hex & 0xFF];
            let min_channel = *channels.iter().min().unwrap();
            assert!(
                min_channel >= 90,
                "seed {seed:#08X}: dark primary too saturated ({hex:#08X})"
            );
        }
    }
}
