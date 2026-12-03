use std::collections::HashMap;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::{ActiveTheme, Icon};
use gpui_kit::{
    div, px, Context, Entity, FontWeight, InteractiveElement, IntoElement, ParentElement, Pixels,
    Render, ScrollHandle, StatefulInteractiveElement, Styled, Task, Window,
};

use crate::models::{MediaType, PosterItem, CATEGORIES};
use crate::nav::{Navigation, Route};
use crate::repository::media;
use crate::state::{page_inner, AppState};
use crate::views::widgets::{poster_card, vertical_scrollbar};

struct Section {
    media_type: MediaType,
    count: i64,
    items: Vec<PosterItem>,
}

pub struct HomePage {
    state: AppState,
    nav: Entity<Navigation>,
    scroll: ScrollHandle,
    sections: Vec<Section>,
    loading: bool,
    error: Option<String>,
    task: Option<Task<()>>,
}

impl HomePage {
    pub fn new(_cx: &mut Context<Self>, state: AppState, nav: Entity<Navigation>) -> Self {
        Self {
            state,
            nav,
            scroll: ScrollHandle::new(),
            sections: Vec::new(),
            loading: true,
            error: None,
            task: None,
        }
    }

    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        let pool = self.state.pool.clone();
        let rt = self.state.rt.clone();
        self.loading = true;

        self.task = Some(cx.spawn(async move |this, cx| {
            let result = rt
                .spawn(async move {
                    let counts: HashMap<MediaType, i64> =
                        media::category_counts(&pool).await?.into_iter().collect();
                    let mut sections = Vec::new();
                    for media_type in CATEGORIES {
                        let count = counts.get(&media_type).copied().unwrap_or(0);
                        if count == 0 {
                            continue;
                        }
                        let items = media::top_by_type(&pool, media_type, 5).await?;
                        sections.push(Section {
                            media_type,
                            count,
                            items,
                        });
                    }
                    Ok::<_, sqlx::Error>(sections)
                })
                .await;

            let _ = this.update(cx, |page, cx| {
                page.loading = false;
                match result {
                    Ok(Ok(sections)) => {
                        page.sections = sections;
                        page.error = None;
                    }
                    Ok(Err(err)) => page.error = Some(format!("读取媒体库失败: {err}")),
                    Err(err) => page.error = Some(format!("任务失败: {err}")),
                }
                cx.notify();
            });
        }));
    }

    fn render_section(
        &self,
        section: &Section,
        inner: Pixels,
        cx: &mut Context<Self>,
    ) -> gpui_kit::AnyElement {
        let colors = cx.theme().colors;
        let label = section.media_type.category_label().unwrap_or_default();
        let nav = self.nav.clone();
        let media_type = section.media_type;

        let header = div()
            .id(format!("home-section-{label}"))
            .flex()
            .flex_row()
            .items_center()
            .gap_2()
            .w(inner)
            .cursor_pointer()
            .hover(|this| this.opacity(0.8))
            .on_click(move |_, _, cx| {
                nav.update(cx, |nav, cx| nav.go_root(Route::Category(media_type), cx));
            })
            .child(
                div()
                    .text_xl()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(colors.foreground)
                    .child(format!("{label} {}", section.count)),
            )
            .child(
                Icon::new(IconName::ChevronRight)
                    .size(px(20.0))
                    .text_color(colors.muted_foreground),
            );

        let mut grid = div().grid().grid_cols(5).gap_5().w(inner);
        for item in &section.items {
            grid = grid.child(poster_card(item, colors, &self.nav));
        }

        div()
            .flex()
            .flex_col()
            .gap_3()
            .w(inner)
            .child(header)
            .child(grid)
            .into_any_element()
    }
}

impl Render for HomePage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.theme().colors;
        let nav = self.nav.clone();
        let inner = page_inner(window);

        let mut sections = div().flex().flex_col().gap_8();
        for section in &self.sections {
            sections = sections.child(self.render_section(section, inner, cx));
        }

        let empty = if self.sections.is_empty() && !self.loading {
            Some(
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap_3()
                    .py_16()
                    .child(
                        div()
                            .text_sm()
                            .text_color(colors.muted_foreground)
                            .child("还没有任何媒体内容"),
                    )
                    .child(
                        Button::new("goto-settings")
                            .primary()
                            .label("前往设置添加媒体库")
                            .on_click(move |_, _, cx| {
                                nav.update(cx, |nav, cx| nav.go_root(Route::Settings, cx));
                            }),
                    )
                    .into_any_element(),
            )
        } else {
            None
        };

        let loading = (self.loading && self.sections.is_empty()).then(|| {
            div()
                .text_sm()
                .text_color(colors.muted_foreground)
                .child("加载中…")
                .into_any_element()
        });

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

        // 滚动条必须放在滚动容器之外，否则会被内容一起滚走。
        div()
            .relative()
            .size_full()
            .child(
                div()
                    .id("home-scroll")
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
                            .mx_8()
                            .my_8()
                            .child(
                                div()
                                    .text_2xl()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(colors.foreground)
                                    .child("首页"),
                            )
                            .children(error)
                            .children(loading)
                            .child(sections)
                            .children(empty),
                    ),
            )
            .child(vertical_scrollbar(&self.scroll, colors))
    }
}
