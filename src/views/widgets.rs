use std::path::PathBuf;

use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::component::scroll::{Scrollbar, ScrollbarMode};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::{
    div, img, px, AnyElement, App, ClickEvent, Entity, FontWeight, InteractiveElement, IntoElement,
    ObjectFit, ParentElement, ScrollHandle, StatefulInteractiveElement, Styled, StyledImage, Window,
};
use gpui_kit::component::Sizable;
use gpui_kit::component::button::Button;
use gpui_kit::base::Disableable;

use crate::models::{PosterItem, RecentWatchedRow};
use crate::nav::{Navigation, Route};
use crate::theme::{self, M3Type, nav, shape, state};

/// 根据可用宽度计算海报网格列数（默认 1200 窗口 6 列，最大化后 7 列）。
pub fn grid_columns(inner: gpui_kit::Pixels) -> u16 {
    let width = f32::from(inner);
    if width >= 1240.0 {
        7
    } else if width >= 1040.0 {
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
pub fn poster_card(item: &PosterItem, nav: &Entity<Navigation>) -> AnyElement {
    let tokens = theme::tokens();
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
        .hover(|this| this.opacity(0.9))
        .on_click(move |_, _, cx| {
            nav.update(cx, |nav, cx| nav.go(Route::Detail(id), cx));
        })
        .child(
            div()
                .relative()
                .w_full()
                .aspect_ratio(2.0 / 3.0)
                .rounded(px(shape::MEDIUM))
                .overflow_hidden()
                .bg(tokens.surface_container_highest)
                .child(match poster {
                    Some(path) => img(path)
                        .absolute()
                        .top_0()
                        .left_0()
                        .size_full()
                        .object_fit(ObjectFit::Cover)
                        // gpui 父容器圆角不裁剪子元素（content mask 是矩形），
                        // 圆角必须加在 img 自己身上才看得见。
                        .rounded(px(shape::MEDIUM))
                        .into_any_element(),
                    None => div()
                        .size_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(
                            Icon::new(IconName::Film)
                                .size(px(36.0))
                                .text_color(tokens.on_surface_variant),
                        )
                        .into_any_element(),
                })
                .when_some(item.rating, |this, rating| {
                    this.child(
                        div()
                            .absolute()
                            .right(px(8.0))
                            .top(px(8.0))
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap_1()
                            .px(px(6.0))
                            .py(px(2.0))
                            .rounded(px(shape::SMALL))
                            .bg(gpui_kit::hsla(0., 0., 0., 0.62))
                            .text_color(gpui_kit::hsla(0., 0., 1., 1.))
                            .child(Icon::new(IconName::Star).size(px(12.0)))
                            .child(
                                div()
                                    .label_small()
                                    .child(format!("{rating:.1}")),
                            ),
                    )
                }),
        )
        .child(
            div()
                .body_medium()
                .font_weight(FontWeight::MEDIUM)
                .text_color(tokens.on_surface)
                .truncate()
                .child(item.title.clone()),
        )
        .child(
            div()
                .body_small()
                .text_color(tokens.on_surface_variant)
                .truncate()
                .child(subtitle),
        )
        .into_any_element()
}

/// 最近观看横图卡片：16:9 剧照/背景图 + 单行标题。
pub fn recent_card(item: &RecentWatchedRow, nav: &Entity<Navigation>) -> AnyElement {
    let tokens = theme::tokens();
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
        .w(px(300.0))
        .max_w_full()
        .min_w(px(0.0))
        .cursor_pointer()
        .hover(|this| this.opacity(0.92))
        .on_click(move |_, _, cx| {
            nav.update(cx, |nav, cx| nav.go(Route::Detail(target), cx));
        })
        .child(
            div()
                .relative()
                .w_full()
                .aspect_ratio(16.0 / 9.0)
                .rounded(px(shape::LARGE))
                .overflow_hidden()
                .bg(tokens.surface_container_highest)
                .shadow(theme::elevation(1))
                .child(match image {
                    Some(path) => img(path)
                        .absolute()
                        .top_0()
                        .left_0()
                        .size_full()
                        .object_fit(ObjectFit::Cover)
                        .rounded(px(shape::LARGE))
                        .into_any_element(),
                    None => div()
                        .size_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(
                            Icon::new(IconName::Film)
                                .size(px(40.0))
                                .text_color(tokens.on_surface_variant),
                        )
                        .into_any_element(),
                })
                .child(
                    div()
                        .absolute()
                        .left(px(12.0))
                        .bottom(px(12.0))
                        .size(px(32.0))
                        .rounded(px(shape::FULL))
                        .flex()
                        .items_center()
                        .justify_center()
                        .bg(gpui_kit::hsla(0., 0., 0., 0.45))
                        .child(
                            Icon::new(IconName::Play)
                                .size(px(18.0))
                                .text_color(gpui_kit::hsla(0., 0., 1., 1.)),
                        ),
                ),
        )
        .child(
            div()
                .title_small()
                .text_color(tokens.on_surface)
                .truncate()
                .child(item.title.clone()),
        )
        .into_any_element()
}

/// M3 图标按钮：40px 圆形点击区 + 状态层。
pub fn icon_button(
    id: impl Into<gpui_kit::ElementId>,
    icon: IconName,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let tokens = theme::tokens();
    let hover = theme::state_layer(tokens.surface, tokens.on_surface, state::HOVER);
    let pressed = theme::state_layer(tokens.surface, tokens.on_surface, state::PRESSED);
    div()
        .id(id)
        .size(px(40.0))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(shape::FULL))
        .cursor_pointer()
        .text_color(tokens.on_surface_variant)
        .hover(move |style| style.bg(hover).text_color(tokens.on_surface))
        .active(move |style| style.bg(pressed))
        .on_click(on_click)
        .child(Icon::new(icon).size(px(20.0)))
        .into_any_element()
}

/// 分区标题：title-large + 数量，右侧可选「查看全部」之类的动作。
pub fn section_header(
    title: &str,
    count: Option<i64>,
    action: Option<AnyElement>,
) -> AnyElement {
    let tokens = theme::tokens();
    div()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .px(px(nav::PAGE_MARGIN))
        .pt(px(24.0))
        .pb(px(12.0))
        .child(
            div()
                .flex()
                .flex_row()
                .items_baseline()
                .gap_2()
                .child(
                    div()
                        .title_large()
                        .text_color(tokens.on_surface)
                        .child(title.to_owned()),
                )
                .when_some(count, |this, count| {
                    this.child(
                        div()
                            .body_medium()
                            .text_color(tokens.on_surface_variant)
                            .child(count.to_string()),
                    )
                }),
        )
        .children(action)
        .into_any_element()
}

/// M3 开关：52×32 轨道（不含边框盒计算），关闭时 16px 滑块贴左，打开时 24px 滑块贴右。
pub fn m3_switch(
    id: impl Into<gpui_kit::ElementId>,
    checked: bool,
    on_toggle: impl Fn(&bool, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let tokens = theme::tokens();
    let track_bg = if checked {
        tokens.primary
    } else {
        tokens.surface_container_highest
    };
    let border = if checked { tokens.primary } else { tokens.outline };
    let thumb_color = if checked { tokens.on_primary } else { tokens.outline };
    let (thumb_size, thumb_left) = if checked { (24.0, 24.0) } else { (16.0, 6.0) };
    let hover = theme::state_layer(track_bg, thumb_color, state::HOVER);
    div()
        .id(id)
        .relative()
        .w(px(52.0))
        .h(px(32.0))
        .flex_none()
        .cursor_pointer()
        .on_click(move |_, window, cx| on_toggle(&!checked, window, cx))
        // 描边单独画在最底层，轨道内盒严格保持 52×32，滑块坐标不受 border 影响。
        .child(
            div()
                .absolute()
                .inset_0()
                .rounded(px(shape::FULL))
                .border_2()
                .border_color(border)
                .bg(track_bg)
                .hover(move |style| style.bg(hover)),
        )
        .child(
            div()
                .absolute()
                .left(px(thumb_left))
                .top(px((32.0 - thumb_size) / 2.0))
                .w(px(thumb_size))
                .h(px(thumb_size))
                .rounded(px(shape::FULL))
                .bg(thumb_color)
                .flex()
                .items_center()
                .justify_center()
                .when(checked, |this| {
                    this.child(
                        Icon::new(IconName::Check)
                            .size(px(16.0))
                            .text_color(tokens.primary),
                    )
                }),
        )
        .into_any_element()
}

/// 页面顶部应用栏：大标题 + 可选副标题 + 右侧动作。
pub fn top_app_bar(title: &str, subtitle: Option<&str>, actions: Vec<AnyElement>) -> AnyElement {
    let tokens = theme::tokens();
    div()
        .flex()
        .flex_row()
        .items_center()
        .gap_2()
        .px(px(nav::PAGE_MARGIN))
        .pt(px(20.0))
        .pb(px(12.0))
        .child(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .flex_1()
                .min_w(px(0.0))
                .child(
                    div()
                        .headline_medium()
                        .text_color(tokens.on_surface)
                        .child(title.to_owned()),
                )
                .when_some(subtitle, |this, subtitle| {
                    this.child(
                        div()
                            .body_medium()
                            .text_color(tokens.on_surface_variant)
                            .child(subtitle.to_owned()),
                    )
                }),
        )
        .children(actions)
        .into_any_element()
}

/// M3 文字按钮，可带一个尾随图标。
pub fn text_button(
    id: impl Into<gpui_kit::ElementId>,
    label: &str,
    trailing: Option<IconName>,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let tokens = theme::tokens();
    let hover = theme::state_layer(tokens.surface, tokens.on_surface, state::HOVER);
    let pressed = theme::state_layer(tokens.surface, tokens.on_surface, state::PRESSED);
    div()
        .id(id)
        .h(px(40.0))
        .px(px(12.0))
        .flex_none()
        .flex()
        .flex_row()
        .items_center()
        .gap_1()
        .rounded(px(shape::FULL))
        .cursor_pointer()
        .text_color(tokens.primary)
        .hover(move |style| style.bg(hover))
        .active(move |style| style.bg(pressed))
        .on_click(on_click)
        .child(div().label_large().child(label.to_owned()))
        .children(trailing.map(|icon| Icon::new(icon).size(px(18.0))))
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

pub fn empty_state(text: &str) -> AnyElement {
    let tokens = theme::tokens();
    div()
        .flex_1()
        .flex()
        .items_center()
        .justify_center()
        .child(
            div()
                .body_medium()
                .text_color(tokens.on_surface_variant)
                .child(text.to_owned()),
        )
        .into_any_element()
}

/// 统一的海报网格每页条数：3~4 屏（7 列 × 8 行 = 56 张），
/// 既减少翻页频次，又保证单页图片解码量远在 LRU 预算之内。
pub const POSTER_PAGE_SIZE: u32 = 56;

/// 最近观看每页条数。
pub const RECENT_PAGE_SIZE: u32 = 24;

/// 计算总页数（至少为 1，便于页码展示）。
pub fn total_pages(total: i64, page_size: u32) -> u32 {
    if total <= 0 {
        return 1;
    }
    let size = i64::from(page_size.max(1));
    ((total.saturating_add(size - 1)) / size) as u32
}

/// 固定在页面底部的分页栏：仅当总页数大于 1 时显示。
///
/// `on_page` 接收目标页码（0 基）；翻页后是否重置滚动位置由调用方决定。
pub fn pagination_bar(
    id_prefix: &str,
    page: u32,
    total: i64,
    page_size: u32,
    loading: bool,
    on_page: impl Fn(u32, &mut Window, &mut App) + 'static,
) -> Option<AnyElement> {
    let pages = total_pages(total, page_size);
    if pages <= 1 {
        return None;
    }
    let tokens = theme::tokens();
    let current = page.min(pages - 1);
    let prev_page = current.saturating_sub(1);
    let next_page = (current + 1).min(pages - 1);

    let on_page = std::rc::Rc::new(on_page);
    let prev_cb = on_page.clone();

    Some(
        div()
            .flex()
            .flex_row()
            .items_center()
            .justify_center()
            .gap_4()
            .px(px(nav::PAGE_MARGIN))
            .py_3()
            .border_t_1()
            .border_color(tokens.outline_variant)
            .child(
                div()
                    .body_small()
                    .text_color(tokens.on_surface_variant)
                    .child(format!("共 {total} 项")),
            )
            .child(
                Button::new(format!("{id_prefix}-prev"))
                    .outline()
                    .small()
                    .label("上一页")
                    .disabled(loading || current == 0)
                    .on_click(move |_, window, cx| prev_cb(prev_page, window, cx)),
            )
            .child(
                div()
                    .body_medium()
                    .text_color(tokens.on_surface)
                    .child(format!("第 {} / {pages} 页", current + 1)),
            )
            .child(
                Button::new(format!("{id_prefix}-next"))
                    .outline()
                    .small()
                    .label("下一页")
                    .disabled(loading || current + 1 >= pages)
                    .on_click(move |_, window, cx| on_page(next_page, window, cx)),
            )
            .into_any_element(),
    )
}

/// 覆盖在滚动容器上的常驻竖向滚动条。
///
/// 必须作为滚动容器的**兄弟节点**、放在一个 `relative` 父容器里，
/// 否则它会跟着内容一起滚动。
pub fn vertical_scrollbar(handle: &ScrollHandle) -> AnyElement {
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

    #[test]
    fn computes_total_pages() {
        assert_eq!(total_pages(0, 56), 1);
        assert_eq!(total_pages(56, 56), 1);
        assert_eq!(total_pages(57, 56), 2);
        assert_eq!(total_pages(500, 56), 9);
    }
}
