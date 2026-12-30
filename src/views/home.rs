use std::collections::HashMap;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::{
    div, px, AnyElement, Context, Entity, InteractiveElement, IntoElement, ParentElement, Pixels,
    Render, ScrollHandle, StatefulInteractiveElement, Styled, Task, Window,
};

use crate::models::{MediaType, PosterItem, RecentWatchedRow, CATEGORIES};
use crate::nav::{Navigation, Route};
use crate::repository::media;
use crate::state::{page_inner, AppState};
use crate::theme::{self, M3Type, nav};
use crate::views::widgets::{
    grid_columns, icon_button, poster_card, recent_card, section_header, text_button, top_app_bar,
    vertical_scrollbar,
};

struct Section {
    media_type: MediaType,
    count: i64,
    items: Vec<PosterItem>,
}

pub struct HomePage {
    state: AppState,
    nav: Entity<Navigation>,
    scroll: ScrollHandle,
    recent: Vec<RecentWatchedRow>,
    sections: Vec<Section>,
    loading: bool,
    error: Option<String>,
    task: Option<Task<()>>,
}

impl HomePage {
    pub fn new(cx: &mut Context<Self>, state: AppState, nav: Entity<Navigation>) -> Self {
        let page = Self {
            state,
            nav,
            scroll: ScrollHandle::new(),
            recent: Vec::new(),
            sections: Vec::new(),
            loading: true,
            error: None,
            task: None,
        };
        let nav_state = page.state.nav.clone();
        cx.observe(&nav_state, |_, _, cx| cx.notify()).detach();
        page
    }

    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        let pool = self.state.pool.clone();
        let rt = self.state.rt.clone();
        self.loading = true;

        self.task = Some(cx.spawn(async move |this, cx| {
            let result = rt
                .spawn(async move {
                    let recent = media::recent_watched(&pool, 4).await?;
                    let counts: HashMap<MediaType, i64> =
                        media::category_counts(&pool).await?.into_iter().collect();
                    let mut sections = Vec::new();
                    for media_type in CATEGORIES {
                        let count = counts.get(&media_type).copied().unwrap_or(0);
                        if count == 0 {
                            continue;
                        }
                        let items = media::top_by_type(&pool, media_type, 6).await?;
                        sections.push(Section {
                            media_type,
                            count,
                            items,
                        });
                    }
                    Ok::<_, sqlx::Error>((recent, sections))
                })
                .await;

            let _ = this.update(cx, |page, cx| {
                page.loading = false;
                match result {
                    Ok(Ok((recent, sections))) => {
                        page.recent = recent;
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

    fn render_recent_section(&self, _cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.recent.is_empty() {
            return None;
        }
        let nav = self.nav.clone();
        let header = section_header(
            "最近观看",
            Some(self.recent.len() as i64),
            Some(text_button(
                "home-recent-all",
                "查看全部",
                Some(IconName::ChevronRight),
                move |_, _, cx| {
                    nav.update(cx, |nav, cx| nav.go_root(Route::Recent, cx));
                },
            )),
        );
        let cards = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .gap_4()
            .px(px(nav::PAGE_MARGIN))
            .children(self.recent.iter().map(|item| recent_card(item, &self.nav)));
        Some(
            div()
                .flex()
                .flex_col()
                .child(header)
                .child(cards)
                .into_any_element(),
        )
    }

    fn render_section(&self, section: &Section, inner: Pixels) -> AnyElement {
        let label = section.media_type.category_label().unwrap_or_default();
        let nav = self.nav.clone();
        let media_type = section.media_type;

        let header = section_header(
            label,
            Some(section.count),
            Some(text_button(
                format!("home-all-{label}"),
                "查看全部",
                Some(IconName::ChevronRight),
                move |_, _, cx| {
                    nav.update(cx, |nav, cx| nav.go_root(Route::Category(media_type), cx));
                },
            )),
        );

        let cols = grid_columns(inner);
        let mut grid = div()
            .grid()
            .grid_cols(cols)
            .gap_4()
            .px(px(nav::PAGE_MARGIN));
        for item in section.items.iter().take(cols as usize) {
            grid = grid.child(poster_card(item, &self.nav));
        }

        div()
            .flex()
            .flex_col()
            .child(header)
            .child(grid)
            .into_any_element()
    }
}

impl Render for HomePage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let tokens = theme::tokens();
        let nav = self.nav.clone();
        let rail = self.state.nav.read(cx).rail();
        let inner = page_inner(window, rail);

        let actions = vec![icon_button("home-add", IconName::Plus, cx.listener(
            |this, _, _, cx| {
                this.nav
                    .update(cx, |nav, cx| nav.go_root(Route::Library, cx));
            },
        ))];

        let recent = self.render_recent_section(cx);

        let mut sections = div().flex().flex_col();
        for section in &self.sections {
            sections = sections.child(self.render_section(section, inner));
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
                            .body_medium()
                            .text_color(tokens.on_surface_variant)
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
                .px(px(nav::PAGE_MARGIN))
                .body_medium()
                .text_color(tokens.on_surface_variant)
                .child("加载中…")
                .into_any_element()
        });

        let error = self.error.as_ref().map(|message| {
            div()
                .mx(px(nav::PAGE_MARGIN))
                .p_2()
                .rounded(px(theme::shape::SMALL))
                .bg(tokens.error_container)
                .text_color(tokens.on_error_container)
                .body_medium()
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
                    .pb(px(36.0))
                    .child(top_app_bar("首页", None, actions))
                    .children(recent)
                    .children(error)
                    .children(loading)
                    .child(sections)
                    .children(empty),
            )
            .child(vertical_scrollbar(&self.scroll))
    }
}
