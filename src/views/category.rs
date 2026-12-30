use std::collections::HashMap;

use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::{
    div, px, AnyElement, Context, Entity, InteractiveElement, IntoElement, ParentElement, Render,
    ScrollHandle, StatefulInteractiveElement, Styled, Task, Window,
};

use crate::models::{Library, MediaType, PosterItem};
use crate::nav::Navigation;
use crate::repository::{libraries, media};
use crate::state::{page_inner, AppState};
use crate::theme::{self, M3Type, nav, shape, state};
use crate::views::widgets::{
    empty_state, grid_columns, icon_button, poster_card, vertical_scrollbar,
};

pub struct CategoryPage {
    state: AppState,
    nav: Entity<Navigation>,
    media_type: MediaType,
    scroll: ScrollHandle,
    items: Vec<PosterItem>,
    /// 「本地」页：未隐藏的本地资源库，点进去之前先按文件夹展示。
    folders: Vec<Library>,
    folder_counts: HashMap<i64, i64>,
    /// 「本地」页：当前打开的文件夹。
    open_library: Option<Library>,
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
            folders: Vec::new(),
            folder_counts: HashMap::new(),
            open_library: None,
            loading: true,
            error: None,
            task: None,
        };
        let nav_state = page.state.nav.clone();
        cx.observe(&nav_state, |_, _, cx| cx.notify()).detach();
        page.load(cx);
        page
    }

    /// 数据变更后重新加载（扫描完成、媒体库增删）。
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        self.load(cx);
    }

    fn open_folder(&mut self, library: Library, cx: &mut Context<Self>) {
        self.open_library = Some(library);
        self.items.clear();
        self.load(cx);
    }

    fn close_folder(&mut self, cx: &mut Context<Self>) {
        self.open_library = None;
        self.items.clear();
        self.load(cx);
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        let pool = self.state.pool.clone();
        let rt = self.state.rt.clone();
        let media_type = self.media_type;
        let library_id = self.open_library.as_ref().map(|library| library.id);
        self.loading = true;

        self.task = Some(cx.spawn(async move |this, cx| {
            let result = rt
                .spawn(async move {
                    let loaded: Result<
                        (Vec<Library>, HashMap<i64, i64>, Vec<PosterItem>),
                        sqlx::Error,
                    > = match (media_type, library_id) {
                        (MediaType::Local, Some(id)) => {
                            let items = media::list_by_library(&pool, id).await?;
                            Ok((Vec::new(), HashMap::new(), items))
                        }
                        (MediaType::Local, None) => {
                            let folders = libraries::list_visible_local(&pool).await?;
                            let counts = media::item_counts_by_library(&pool)
                                .await?
                                .into_iter()
                                .collect();
                            Ok((folders, counts, Vec::new()))
                        }
                        (media_type, _) => {
                            let items = media::list_by_type(&pool, media_type).await?;
                            Ok((Vec::new(), HashMap::new(), items))
                        }
                    };
                    loaded
                })
                .await;
            let _ = this.update(cx, |page, cx| {
                page.loading = false;
                match result {
                    Ok(Ok((folders, counts, items))) => {
                        page.folders = folders;
                        page.folder_counts = counts;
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
        let tokens = theme::tokens();
        let rail = self.state.nav.read(cx).rail();
        let inner = page_inner(window, rail);
        let folder_list = self.media_type == MediaType::Local && self.open_library.is_none();

        let title = match &self.open_library {
            Some(library) => library.name.clone(),
            None => self.media_type.category_label().unwrap_or_default().to_owned(),
        };
        let subtitle = if folder_list {
            format!("{} 个文件夹", self.folders.len())
        } else {
            format!("{} 个条目", self.items.len())
        };

        let mut header = div()
            .flex()
            .flex_row()
            .items_center()
            .gap_2()
            .px(px(nav::PAGE_MARGIN))
            .pt(px(20.0))
            .pb(px(12.0));
        if self.open_library.is_some() {
            header = header.child(icon_button(
                "folder-back",
                IconName::ArrowLeft,
                cx.listener(|this, _, _, cx| this.close_folder(cx)),
            ));
        }
        let header = header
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
                            .child(title),
                    )
                    .child(
                        div()
                            .body_medium()
                            .text_color(tokens.on_surface_variant)
                            .child(subtitle),
                    ),
            )
            .child(icon_button(
                "category-refresh",
                IconName::RefreshCw,
                cx.listener(|this, _, _, cx| this.reload(cx)),
            ));

        let content: Option<AnyElement> = if folder_list {
            if self.folders.is_empty() {
                None
            } else {
                let mut grid = div()
                    .grid()
                    .grid_cols(4)
                    .gap_4()
                    .px(px(nav::PAGE_MARGIN));
                for library in &self.folders {
                    let id = library.id;
                    let name = library.name.clone();
                    let count = self.folder_counts.get(&id).copied().unwrap_or(0);
                    let to_open = library.clone();
                    let hover = theme::state_layer(tokens.surface, tokens.on_surface, state::HOVER);
                    grid = grid.child(
                        div()
                            .id(("folder", id as u64))
                            .flex()
                            .flex_col()
                            .gap_2()
                            .p_4()
                            .rounded(px(shape::MEDIUM))
                            .border_1()
                            .border_color(tokens.outline_variant)
                            .bg(tokens.surface)
                            .cursor_pointer()
                            .hover(move |this| this.bg(hover))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.open_folder(to_open.clone(), cx)
                            }))
                            .child(
                                Icon::new(IconName::Folder)
                                    .size(px(40.0))
                                    .text_color(tokens.primary),
                            )
                            .child(
                                div()
                                    .title_medium()
                                    .text_color(tokens.on_surface)
                                    .truncate()
                                    .child(name),
                            )
                            .child(
                                div()
                                    .body_small()
                                    .text_color(tokens.on_surface_variant)
                                    .child(format!("{count} 个视频")),
                            ),
                    );
                }
                Some(grid.into_any_element())
            }
        } else if self.items.is_empty() {
            None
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
            Some(grid.into_any_element())
        };

        let body = match content {
            None if self.loading => empty_state("加载中…"),
            None if folder_list => empty_state("还没有本地文件夹"),
            None => empty_state("这里还没有内容"),
            Some(grid) => div()
                .relative()
                .flex_1()
                .min_h(px(0.0))
                .child(
                    div()
                        .id("category-scroll")
                        .size_full()
                        .track_scroll(&self.scroll)
                        .overflow_y_scroll()
                        .child(div().pb(px(36.0)).child(grid)),
                )
                .child(vertical_scrollbar(&self.scroll))
                .into_any_element(),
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
