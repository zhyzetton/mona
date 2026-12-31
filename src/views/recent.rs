use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::{
    div, point, px, AnyElement, Context, Entity, InteractiveElement, IntoElement, ParentElement,
    Render, ScrollHandle, StatefulInteractiveElement, Styled, Task, Window,
};

use crate::models::RecentWatchedRow;
use crate::nav::Navigation;
use crate::repository::media;
use crate::state::AppState;
use crate::theme::{self, M3Type, nav, shape};
use crate::views::widgets::{
    RECENT_PAGE_SIZE, icon_button, pagination_bar, recent_card, top_app_bar, vertical_scrollbar,
};

/// 最近观看页：展示播放过的电影/分集（真实观看记录来自 `media_items.last_watched_at`）。
pub struct RecentPage {
    state: AppState,
    nav: Entity<Navigation>,
    scroll: ScrollHandle,
    items: Vec<RecentWatchedRow>,
    page: u32,
    total: i64,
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
            page: 0,
            total: 0,
            loading: true,
            error: None,
            task: None,
        };
        let nav_state = page.state.nav.clone();
        cx.observe(&nav_state, |_, _, cx| cx.notify()).detach();
        page.refresh(cx);
        page
    }

    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        self.load(cx);
    }

    fn go_to_page(&mut self, page: u32, cx: &mut Context<Self>) {
        self.page = page;
        self.scroll.set_offset(point(px(0.0), px(0.0)));
        self.load(cx);
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        let pool = self.state.pool.clone();
        let rt = self.state.rt.clone();
        let page = self.page;
        self.loading = true;
        self.task = Some(cx.spawn(async move |this, cx| {
            let result = rt
                .spawn(async move {
                    media::recent_watched_paged(&pool, page, RECENT_PAGE_SIZE).await
                })
                .await;
            let _ = this.update(cx, |page_state, cx| {
                page_state.loading = false;
                match result {
                    Ok(Ok((items, total, effective_page))) => {
                        page_state.items = items;
                        page_state.total = total;
                        page_state.page = effective_page;
                        page_state.error = None;
                    }
                    Ok(Err(err)) => page_state.error = Some(format!("读取观看记录失败: {err}")),
                    Err(err) => page_state.error = Some(format!("任务失败: {err}")),
                }
                cx.notify();
            });
        }));
    }
}

impl Render for RecentPage {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let tokens = theme::tokens();

        let subtitle = format!("{} 条记录", self.total);
        let actions = vec![icon_button(
            "recent-refresh",
            IconName::RefreshCw,
            cx.listener(|this, _, _, cx| this.refresh(cx)),
        )];

        let error = self.error.as_ref().map(|message| {
            div()
                .mx(px(nav::PAGE_MARGIN))
                .mb(px(8.0))
                .p_2()
                .rounded(px(shape::SMALL))
                .bg(tokens.error_container)
                .text_color(tokens.on_error_container)
                .body_medium()
                .child(message.clone())
                .into_any_element()
        });

        let body: AnyElement = if self.items.is_empty() {
            if self.loading {
                div()
                    .px(px(nav::PAGE_MARGIN))
                    .py_16()
                    .body_medium()
                    .text_color(tokens.on_surface_variant)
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
                            .text_color(tokens.on_surface_variant),
                    )
                    .child(
                        div()
                            .body_medium()
                            .text_color(tokens.on_surface_variant)
                            .child("暂无观看记录，播放过的影片会显示在这里"),
                    )
                    .into_any_element()
            }
        } else {
            div()
                .flex()
                .flex_row()
                .flex_wrap()
                .gap_4()
                .px(px(nav::PAGE_MARGIN))
                .children(self.items.iter().map(|item| recent_card(item, &self.nav)))
                .into_any_element()
        };

        let weak = cx.entity().downgrade();
        let pager = pagination_bar(
            "recent-page",
            self.page,
            self.total,
            RECENT_PAGE_SIZE,
            self.loading,
            move |target_page, _window, cx| {
                let _ = weak.update(cx, |this, cx| this.go_to_page(target_page, cx));
            },
        );

        div()
            .relative()
            .flex()
            .flex_col()
            .size_full()
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h(px(0.0))
                    .child(
                        div()
                            .id("recent-scroll")
                            .flex()
                            .flex_col()
                            .size_full()
                            .track_scroll(&self.scroll)
                            .overflow_y_scroll()
                            .pb(px(36.0))
                            .child(top_app_bar("最近观看", Some(&subtitle), actions))
                            .children(error)
                            .child(body),
                    )
                    .child(vertical_scrollbar(&self.scroll)),
            )
            .children(pager)
    }
}
