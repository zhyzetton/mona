//! 全局暖色浅色主题与界面配色常量。
//!
//! 基调取自应用图标里的柴犬：毛色橙、奶油肚皮、深棕鼻头。
//! 背景与边框沿用原有的暖米白，只把按钮、选中态、链接这些强调色换成柴犬色系。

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

/// 柴犬毛色：主按钮底色、选中指示条、开关。
pub const SHIBA: u32 = 0xF2A65E;
pub const SHIBA_HOVER: u32 = 0xEB9550;
pub const SHIBA_ACTIVE: u32 = 0xDE8342;
/// 奶油色：次按钮、徽标、选中底。
pub const CREAM: u32 = 0xFCEBD9;
pub const CREAM_HOVER: u32 = 0xF8DDC3;
pub const CREAM_ACTIVE: u32 = 0xF3CFAF;
/// 鼻头深棕：橙底与奶油底上的文字。
pub const INK: u32 = 0x4A2E1A;
/// 项圈赤陶色：链接等需要对比度的强调文字。
pub const COLLAR: u32 = 0xB4613A;
pub const COLLAR_HOVER: u32 = 0x9E5230;
pub const COLLAR_ACTIVE: u32 = 0x8A4728;
/// 成功 / 失败提示的底色与文字色。
pub const OK_BG: u32 = 0xE9F4E4;
pub const OK_TEXT: u32 = 0x3F7A3A;
pub const BAD_BG: u32 = 0xFBE4DE;
pub const BAD_TEXT: u32 = 0xA8442F;

/// 强调色（选中指示条、链接等）。
pub const ACCENT: u32 = SHIBA;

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
        c.input = color(0xE6DACB);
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

        // 主按钮：柴犬橙底 + 深棕字，不用白字（橙底上白字对比度不足）。
        c.primary = color(SHIBA);
        c.primary_hover = color(SHIBA_HOVER);
        c.primary_active = color(SHIBA_ACTIVE);
        c.primary_foreground = color(INK);
        c.button_primary = color(SHIBA);
        c.button_primary_hover = color(SHIBA_HOVER);
        c.button_primary_active = color(SHIBA_ACTIVE);
        c.button_primary_foreground = color(INK);

        // 次按钮：奶油底。
        c.button_secondary = color(CREAM);
        c.button_secondary_hover = color(CREAM_HOVER);
        c.button_secondary_active = color(CREAM_ACTIVE);
        c.button_secondary_foreground = color(INK);

        // 默认按钮：白底 + 暖色描边。
        c.button = color(PANEL_BG);
        c.button_hover = color(CREAM);
        c.button_active = color(CREAM_HOVER);
        c.button_foreground = color(TEXT);

        c.link = color(COLLAR);
        c.link_hover = color(COLLAR_HOVER);
        c.link_active = color(COLLAR_ACTIVE);
        c.ring = color(SHIBA);
        c.caret = color(COLLAR);
        c.selection = color(0xFBE3CC);
        c.progress_bar = color(SHIBA);
        c.switch = color(0xE3D9CD);
        c.switch_thumb = color(0xFFFFFF);
        c.accent = color(ACTIVE_BG);
        c.accent_foreground = color(TEXT);

        // 圆角整体放大：按钮与输入框接近胶囊形，和图标里的圆润线条一致。
        theme.radius = px(14.0);
        theme.radius_lg = px(16.0);
    });
}
