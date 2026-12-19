use gpui_kit::assets::IconName;
use gpui_kit::component::{ActiveTheme, Icon};
use gpui_kit::{
    div, px, AnyElement, Context, Entity, FontWeight, InteractiveElement, IntoElement,
    ParentElement, Render, ScrollHandle, StatefulInteractiveElement, Styled, Task, Window,
};

use crate::models::RecentWatchedRow;
use crate::nav::Navigation;
use crate::repository::media;
use crate::state::{page_inner, AppState, PAGE_MARGIN};
use crate::views::widgets::{recent_card, vertical_scrollbar};

/// 最近观看页：展示播放过的电影/分集（真实观看记录来自 `media_items.last_watched_at`）。
pub struct RecentPage {
    state: AppState,
    nav: Entity<Navigation>,
    scroll: ScrollHandle,
    items: Vec<RecentWatchedRow>,
    loading: bool,
    error: Option<String>,
    task: Option<Task<()>>,
}

impl RecentPage {
    pub fn new(cx: &mut Context<Self>, state: AppState, nav: Entity<Navigation>) -> Self {
        let mut page = Self {
            state,
            nav,
            scroll: ScrollHandle::new(),
            items: Vec::new(),
            loading: true,
            error: None,
            task: None,
        };
        let sidebar = page.state.sidebar.clone();
        cx.observe(&sidebar, |_, _, cx| cx.notify()).detach();
        page.refresh(cx);
        page
    }

    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        let pool = self.state.pool.clone();
        let rt = self.state.rt.clone();
        self.loading = true;
        self.task = Some(cx.spawn(async move |this, cx| {
            let result = rt
                .spawn(async move { media::recent_watched(&pool, 24).await })
                .await;
            let _ = this.update(cx, |page, cx| {
                page.loading = false;
                match result {
                    Ok(Ok(items)) => {
                        page.items = items;
                        page.error = None;
                    }
                    Ok(Err(err)) => page.error = Some(format!("读取观看记录失败: {err}")),
                    Err(err) => page.error = Some(format!("任务失败: {err}")),
                }
                cx.notify();
            });
        }));
    }
}

impl Render for RecentPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.theme().colors;
        let collapsed = self.state.sidebar.read(cx).collapsed();
        let inner = page_inner(window, collapsed);

        let header = div()
            .flex()
            .flex_row()
            .items_center()
            .gap_3()
            .w(inner)
            .child(
                div()
                    .text_3xl()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(colors.foreground)
                    .child("最近观看"),
            )
            .child(
                div()
                    .text_sm()
                    .text_color(colors.muted_foreground)
                    .child(format!("{} 条记录", self.items.len())),
            );

        let error = self.error.as_ref().map(|message| {
            div()
                .p_2()
                .rounded_md()
                .border_1()
                .border_color(colors.danger)
                .text_sm()
                .text_color(colors.danger)
                .child(message.clone())
                .into_any_element()
        });

        let body: AnyElement = if self.items.is_empty() {
            if self.loading {
                div()
                    .py_16()
                    .text_sm()
                    .text_color(colors.muted_foreground)
                    .child("加载中…")
                    .into_any_element()
            } else {
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap_3()
                    .py_20()
                    .child(
                        Icon::new(IconName::Clock)
                            .size(px(48.0))
                            .text_color(colors.muted_foreground),
                    )
                    .child(
                        div()
                            .text_sm()
                            .text_color(colors.muted_foreground)
                            .child("暂无观看记录，播放过的影片会显示在这里"),
                    )
                    .into_any_element()
            }
        } else {
            div()
                .flex()
                .flex_row()
                .flex_wrap()
                .gap_6()
                .w(inner)
                .children(
                    self.items
                        .iter()
                        .map(|item| recent_card(item, colors, &self.nav)),
                )
                .into_any_element()
        };

        div()
            .relative()
            .size_full()
            .child(
                div()
                    .id("recent-scroll")
                    .flex()
                    .flex_col()
                    .size_full()
                    .track_scroll(&self.scroll)
                    .overflow_y_scroll()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_6()
                            .w(inner)
                            .mx(px(PAGE_MARGIN))
                            .pt(px(32.0))
                            .pb(px(36.0))
                            .child(header)
                            .children(error)
                            .child(body),
                    ),
            )
            .child(vertical_scrollbar(&self.scroll, colors))
    }
}
