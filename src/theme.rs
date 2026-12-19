//! 全局暖色浅色主题与界面配色常量（参考网易爆米花布局）。

use gpui_kit::component::{Theme, ThemeMode};
use gpui_kit::{App, Hsla, px, rgb};

/// 窗口外壳（标题栏、侧边栏）背景：暖米白。
pub const SHELL_BG: u32 = 0xF6F1EB;
/// 侧边栏背景。
pub const SIDEBAR_BG: u32 = 0xF5F0EA;
/// 主内容面板背景。
pub const PANEL_BG: u32 = 0xFFFFFF;
/// 分割线 / 边框。
pub const BORDER: u32 = 0xE8E1D8;
/// 主要文字。
pub const TEXT: u32 = 0x241F1A;
/// 次要文字。
pub const MUTED_TEXT: u32 = 0x8E857B;
/// 侧边栏菜单悬停背景。
pub const HOVER_BG: u32 = 0xEDE7DF;
/// 侧边栏菜单选中背景。
pub const ACTIVE_BG: u32 = 0xE9E2D9;
/// 强调色（选中指示条、链接等）。
pub const ACCENT: u32 = 0x3B82F6;

pub fn color(hex: u32) -> Hsla {
    rgb(hex).into()
}

pub fn alpha(hex: u32) -> Hsla {
    gpui_kit::rgba(hex).into()
}

/// 应用暖色浅色主题（覆盖 gpui-component 的默认配色）。
pub fn apply(cx: &mut App) {
    Theme::change(ThemeMode::Light, None, cx);
    Theme::update(cx, |theme| {
        let c = &mut theme.colors;
        c.background = color(PANEL_BG);
        c.foreground = color(TEXT);
        c.border = color(BORDER);
        c.muted = color(0xF1ECE5);
        c.muted_foreground = color(MUTED_TEXT);
        c.secondary = color(0xF1ECE5);
        c.secondary_hover = color(HOVER_BG);
        c.secondary_active = color(ACTIVE_BG);
        c.secondary_foreground = color(TEXT);
        c.input = color(0xE5DED4);
        c.title_bar = color(SHELL_BG);
        c.title_bar_border = color(BORDER);
        c.sidebar = color(SIDEBAR_BG);
        c.sidebar_accent = color(ACTIVE_BG);
        c.sidebar_accent_foreground = color(TEXT);
        c.sidebar_foreground = color(0x3A342E);
        c.sidebar_border = color(BORDER);
        c.sidebar_primary = color(TEXT);
        c.sidebar_primary_foreground = color(0xFAF8F5);
        c.group_box = color(PANEL_BG);
        c.popover = color(PANEL_BG);
        c.popover_foreground = color(TEXT);
        c.list = color(PANEL_BG);
        c.list_hover = color(0xF6F1EB);
        c.list_active = color(ACTIVE_BG);
        c.list_active_border = color(0xD8CFC4);
        c.list_even = color(0xFBF9F6);
        c.list_head = color(0xF7F4EF);
        c.scrollbar_thumb = color(0xC9C0B4);
        c.scrollbar_thumb_hover = color(0xB3A89A);
        c.primary = color(0x2B2520);
        c.primary_hover = color(0x3A332C);
        c.primary_active = color(0x1F1A16);
        c.primary_foreground = color(0xFFFFFF);
        c.accent = color(ACTIVE_BG);
        c.accent_foreground = color(TEXT);
        c.selection = color(0xDCE8FF);
        theme.radius = px(8.0);
    });
}
