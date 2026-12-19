use std::path::PathBuf;

use gpui_kit::assets::IconName;
use gpui_kit::component::scroll::{Scrollbar, ScrollbarMode};
use gpui_kit::component::{Icon, ThemeColor};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::{
    div, img, px, AnyElement, Entity, FontWeight, InteractiveElement, IntoElement, ObjectFit,
    ParentElement, ScrollHandle, StatefulInteractiveElement, Styled, StyledImage,
};
use crate::models::{PosterItem, RecentWatchedRow};
use crate::nav::{Navigation, Route};
use crate::theme;

/// 根据可用宽度计算海报网格列数（默认 1200 窗口 5 列，最大化后 6 列）。
pub fn grid_columns(inner: gpui_kit::Pixels) -> u16 {
    let width = f32::from(inner);
    if width >= 1040.0 {
        6
    } else if width >= 820.0 {
        5
    } else if width >= 620.0 {
        4
    } else {
        3
    }
}

/// 统一的海报卡片：2:3 封面 + 标题 + 副标题，点击进入详情页。
pub fn poster_card(
    item: &PosterItem,
    colors: ThemeColor,
    nav: &Entity<Navigation>,
) -> AnyElement {
    let id = item.id;
    let nav = nav.clone();
    let poster = item
        .poster_thumb_path
        .clone()
        .or_else(|| item.poster_path.clone())
        .filter(|path| !path.is_empty())
        .map(PathBuf::from);
    let subtitle = poster_subtitle(item);

    div()
        .id(format!("poster-{id}"))
        .flex()
        .flex_col()
        .gap_1()
        .min_w(px(0.0))
        .cursor_pointer()
        .hover(|this| this.opacity(0.88))
        .on_click(move |_, _, cx| {
            nav.update(cx, |nav, cx| nav.go(Route::Detail(id), cx));
        })
        .child(
            div()
                .relative()
                .w_full()
                .aspect_ratio(2.0 / 3.0)
                .rounded_lg()
                .overflow_hidden()
                .bg(colors.secondary)
                .child(match poster {
                    Some(path) => img(path)
                        .absolute()
                        .top_0()
                        .left_0()
                        .size_full()
                        .object_fit(ObjectFit::Cover)
                        // gpui 父容器圆角不裁剪子元素（content mask 是矩形），
                        // 圆角必须加在 img 自己身上才看得见。
                        .rounded_lg()
                        .into_any_element(),
                    None => div()
                        .size_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(
                            Icon::new(IconName::Film)
                                .size(px(36.0))
                                .text_color(colors.muted_foreground),
                        )
                        .into_any_element(),
                })
                .when_some(item.rating, |this, rating| {
                    this.child(
                        div()
                            .absolute()
                            .right(px(8.0))
                            .bottom(px(8.0))
                            .px(px(5.0))
                            .py(px(1.0))
                            .rounded_sm()
                            .bg(theme::alpha(0x00000099))
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme::color(0xFFFFFF))
                            .child(format!("{rating:.1}")),
                    )
                }),
        )
        .child(
            div()
                .text_sm()
                .font_weight(FontWeight::MEDIUM)
                .text_color(colors.foreground)
                .truncate()
                .child(item.title.clone()),
        )
        .child(
            div()
                .text_xs()
                .text_color(colors.muted_foreground)
                .truncate()
                .child(subtitle),
        )
        .into_any_element()
}

/// 最近观看横图卡片：16:9 剧照/背景图 + 单行标题。
pub fn recent_card(
    item: &RecentWatchedRow,
    colors: ThemeColor,
    nav: &Entity<Navigation>,
) -> AnyElement {
    let target = item.media_item_id;
    let nav = nav.clone();
    let image = item
        .image_path
        .clone()
        .filter(|path| !path.is_empty())
        .map(PathBuf::from);

    div()
        .id(format!("recent-{}", item.media_item_id))
        .flex()
        .flex_col()
        .gap_2()
        .w(px(420.0))
        .max_w_full()
        .min_w(px(0.0))
        .cursor_pointer()
        .hover(|this| this.opacity(0.9))
        .on_click(move |_, _, cx| {
            nav.update(cx, |nav, cx| nav.go(Route::Detail(target), cx));
        })
        .child(
            div()
                .relative()
                .w_full()
                .aspect_ratio(16.0 / 9.0)
                .rounded_lg()
                .overflow_hidden()
                .bg(colors.secondary)
                .child(match image {
                    Some(path) => img(path)
                        .absolute()
                        .top_0()
                        .left_0()
                        .size_full()
                        .object_fit(ObjectFit::Cover)
                        .rounded_lg()
                        .into_any_element(),
                    None => div()
                        .size_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(
                            Icon::new(IconName::Film)
                                .size(px(40.0))
                                .text_color(colors.muted_foreground),
                        )
                        .into_any_element(),
                }),
        )
        .child(
            div()
                .text_sm()
                .font_weight(FontWeight::MEDIUM)
                .text_color(colors.foreground)
                .truncate()
                .child(item.title.clone()),
        )
        .into_any_element()
}

/// 海报卡片下方的灰色副标题：有年份显示年份，否则显示时长/分辨率。
pub fn poster_subtitle(item: &PosterItem) -> String {
    if let Some(year) = item.year {
        return year.to_string();
    }
    if let Some(duration) = item.duration {
        return format_duration(duration);
    }
    match (item.width, item.height) {
        (Some(width), Some(height)) => format!("{width}x{height}"),
        _ => String::new(),
    }
}

pub fn format_duration(seconds: i64) -> String {
    let seconds = seconds.max(0);
    let hours = seconds / 3600;
    let minutes = (seconds % 3600) / 60;
    let secs = seconds % 60;
    if hours > 0 {
        format!("{hours}:{minutes:02}:{secs:02}")
    } else {
        format!("{minutes:02}:{secs:02}")
    }
}

/// 详情页用的长格式，例如 “1 小时 36 分钟”。
pub fn format_duration_long(seconds: i64) -> String {
    let seconds = seconds.max(0);
    let hours = seconds / 3600;
    let minutes = (seconds % 3600) / 60;
    if hours > 0 && minutes > 0 {
        format!("{hours} 小时 {minutes} 分钟")
    } else if hours > 0 {
        format!("{hours} 小时")
    } else if minutes > 0 {
        format!("{minutes} 分钟")
    } else {
        format!("{seconds} 秒")
    }
}

pub fn format_size(bytes: i64) -> String {
    const UNITS: [&str; 4] = ["B", "KB", "MB", "GB"];
    let mut value = bytes.max(0) as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{} {}", bytes.max(0), UNITS[0])
    } else {
        format!("{value:.2} {}", UNITS[unit])
    }
}

/// 评分来源对应的品牌图标资源路径（内嵌在二进制里，见 main.rs 的 AppAssets）。
pub fn rating_source_icon(source: &str) -> Option<&'static str> {
    match source {
        "tmdb" => Some("assets/brand/tmdb-icon.png"),
        "bangumi" => Some("assets/brand/bangumi-icon.png"),
        _ => None,
    }
}

pub fn empty_state(text: &str, colors: ThemeColor) -> AnyElement {
    div()
        .flex_1()
        .flex()
        .items_center()
        .justify_center()
        .child(div().text_sm().text_color(colors.muted_foreground).child(text.to_owned()))
        .into_any_element()
}

/// 覆盖在滚动容器上的常驻竖向滚动条。
///
/// 必须作为滚动容器的**兄弟节点**、放在一个 `relative` 父容器里，
/// 否则它会跟着内容一起滚动。
pub fn vertical_scrollbar(handle: &ScrollHandle, _colors: ThemeColor) -> AnyElement {
    div()
        .absolute()
        .inset_0()
        .child(Scrollbar::vertical(handle).mode(ScrollbarMode::Always))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_short_duration() {
        assert_eq!(format_duration(65), "01:05");
        assert_eq!(format_duration(3661), "1:01:01");
    }

    #[test]
    fn formats_long_duration() {
        assert_eq!(format_duration_long(5760), "1 小时 36 分钟");
        assert_eq!(format_duration_long(120), "2 分钟");
        assert_eq!(format_duration_long(30), "30 秒");
    }

    #[test]
    fn formats_size() {
        assert_eq!(format_size(512), "512 B");
        assert_eq!(format_size(1536), "1.50 KB");
        assert_eq!(format_size(1024 * 1024 * 3), "3.00 MB");
    }
}
