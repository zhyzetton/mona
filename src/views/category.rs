use gpui_kit::component::ActiveTheme;
use gpui_kit::{
    div, px, Context, Entity, FontWeight, InteractiveElement, IntoElement, ParentElement, Render,
    ScrollHandle, StatefulInteractiveElement, Styled, Task, Window,
};

use crate::models::{MediaType, PosterItem};
use crate::nav::Navigation;
use crate::repository::media;
use crate::state::{page_inner, AppState};
use crate::views::widgets::{empty_state, poster_card, vertical_scrollbar};

pub struct CategoryPage {
    state: AppState,
    nav: Entity<Navigation>,
    media_type: MediaType,
    scroll: ScrollHandle,
    items: Vec<PosterItem>,
    loading: bool,
    error: Option<String>,
    task: Option<Task<()>>,
}

impl CategoryPage {
    pub fn new(
        cx: &mut Context<Self>,
        state: AppState,
        nav: Entity<Navigation>,
        media_type: MediaType,
    ) -> Self {
        let mut page = Self {
            state,
            nav,
            media_type,
            scroll: ScrollHandle::new(),
            items: Vec::new(),
            loading: true,
            error: None,
            task: None,
        };
        page.load(cx);
        page
    }

    /// 数据变更后重新加载（扫描完成、媒体库增删）。
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        self.load(cx);
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        let pool = self.state.pool.clone();
        let rt = self.state.rt.clone();
        let media_type = self.media_type;
        self.loading = true;

        self.task = Some(cx.spawn(async move |this, cx| {
            let result = rt
                .spawn(async move { media::list_by_type(&pool, media_type).await })
                .await;
            let _ = this.update(cx, |page, cx| {
                page.loading = false;
                match result {
                    Ok(Ok(items)) => {
                        page.items = items;
                        page.error = None;
                    }
                    Ok(Err(err)) => page.error = Some(format!("读取分类失败: {err}")),
                    Err(err) => page.error = Some(format!("任务失败: {err}")),
                }
                cx.notify();
            });
        }));
    }
}

impl Render for CategoryPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.theme().colors;
        let label = self.media_type.category_label().unwrap_or_default();
        let inner = page_inner(window);

        let header = div()
            .flex()
            .flex_row()
            .items_center()
            .gap_3()
            .child(
                div()
                    .text_2xl()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(colors.foreground)
                    .child(label),
            )
            .child(
                div()
                    .text_sm()
                    .text_color(colors.muted_foreground)
                    .child(format!("{} 个条目", self.items.len())),
            );

        let body = if self.loading && self.items.is_empty() {
            empty_state("加载中…", colors)
        } else if self.items.is_empty() {
            empty_state("这个分类还没有内容", colors)
        } else {
            let mut grid = div().grid().grid_cols(5).gap_5().w(inner);
            for item in &self.items {
                grid = grid.child(poster_card(item, colors, &self.nav));
            }
            div()
                .relative()
                .flex_1()
                .min_h(px(0.0))
                .child(
                    div()
                        .id("category-scroll")
                        .size_full()
                        .track_scroll(&self.scroll)
                        .overflow_y_scroll()
                        .child(
                            div()
                                .w(inner)
                                .mx_8()
                                .pb_8()
                                .child(grid),
                        ),
                )
                .child(vertical_scrollbar(&self.scroll, colors))
                .into_any_element()
        };

        let error = self.error.as_ref().map(|message| {
            div()
                .mx_8()
                .w(inner)
                .p_2()
                .rounded_md()
                .border_1()
                .border_color(colors.danger)
                .text_sm()
                .text_color(colors.danger)
                .child(message.clone())
                .into_any_element()
        });

        div()
            .flex()
            .flex_col()
            .size_full()
            .child(div().flex_none().w(inner).mx_8().mt_8().child(header))
            .children(error)
            .child(body)
    }
}
