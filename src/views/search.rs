use gpui_kit::{
    Context, Entity, InteractiveElement, IntoElement, ParentElement, Render, ScrollHandle,
    StatefulInteractiveElement, Styled, Task, Window, div, px,
};

use crate::models::PosterItem;
use crate::nav::Navigation;
use crate::repository::media;
use crate::state::{page_inner, AppState};
use crate::theme::{self, M3Type, nav, shape};
use crate::views::widgets::{
    empty_state, grid_columns, poster_card, top_app_bar, vertical_scrollbar,
};

/// 搜索结果页：关键词来自标题栏搜索框（`AppState::search`）。
pub struct SearchPage {
    state: AppState,
    nav: Entity<Navigation>,
    scroll: ScrollHandle,
    keyword: String,
    items: Vec<PosterItem>,
    loading: bool,
    error: Option<String>,
    task: Option<Task<()>>,
}

impl SearchPage {
    pub fn new(cx: &mut Context<Self>, state: AppState, nav: Entity<Navigation>) -> Self {
        let keyword = state.search.read(cx).text().to_owned();
        let mut page = Self {
            state,
            nav,
            scroll: ScrollHandle::new(),
            keyword,
            items: Vec::new(),
            loading: true,
            error: None,
            task: None,
        };
        let nav_state = page.state.nav.clone();
        cx.observe(&nav_state, |_, _, cx| cx.notify()).detach();
        page.load(cx);
        page
    }

    /// 关键词变化或数据变更后重新加载。
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        let keyword = self.state.search.read(cx).text().to_owned();
        if keyword.trim() != self.keyword.trim() && !keyword.trim().is_empty() {
            self.scroll.set_offset(gpui_kit::point(px(0.0), px(0.0)));
        }
        self.keyword = keyword;
        self.load(cx);
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        let pool = self.state.pool.clone();
        let rt = self.state.rt.clone();
        let keyword = self.keyword.trim().to_owned();

        if keyword.is_empty() {
            self.items.clear();
            self.loading = false;
            self.error = None;
            cx.notify();
            return;
        }

        self.loading = true;
        self.task = Some(cx.spawn(async move |this, cx| {
            let result = rt
                .spawn(async move { media::search(&pool, &keyword).await })
                .await;
            let _ = this.update(cx, |page, cx| {
                page.loading = false;
                match result {
                    Ok(Ok(items)) => {
                        page.items = items;
                        page.error = None;
                    }
                    Ok(Err(err)) => page.error = Some(format!("搜索失败: {err}")),
                    Err(err) => page.error = Some(format!("任务失败: {err}")),
                }
                cx.notify();
            });
        }));
    }
}

impl Render for SearchPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let tokens = theme::tokens();
        let rail = self.state.nav.read(cx).rail();
        let inner = page_inner(window, rail);

        let subtitle = if self.keyword.trim().is_empty() {
            String::new()
        } else {
            format!("“{}” · {} 个结果", self.keyword.trim(), self.items.len())
        };
        let header = top_app_bar("搜索", Some(&subtitle), Vec::new());

        let body = if self.keyword.trim().is_empty() {
            empty_state("在顶部搜索框输入关键词")
        } else if self.items.is_empty() {
            if self.loading {
                empty_state("搜索中…")
            } else {
                empty_state("没有找到匹配的内容")
            }
        } else {
            let cols = grid_columns(inner);
            let mut grid = div()
                .grid()
                .grid_cols(cols)
                .gap_4()
                .px(px(nav::PAGE_MARGIN));
            for item in &self.items {
                grid = grid.child(poster_card(item, &self.nav));
            }
            div()
                .relative()
                .flex_1()
                .min_h(px(0.0))
                .child(
                    div()
                        .id("search-scroll")
                        .size_full()
                        .track_scroll(&self.scroll)
                        .overflow_y_scroll()
                        .child(div().pb(px(36.0)).child(grid)),
                )
                .child(vertical_scrollbar(&self.scroll))
                .into_any_element()
        };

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

        div()
            .flex()
            .flex_col()
            .size_full()
            .child(header)
            .children(error)
            .child(body)
    }
}
