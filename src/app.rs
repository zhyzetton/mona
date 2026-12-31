use std::collections::HashMap;

use gpui_kit::assets::IconName;
use gpui_kit::base::InteractiveElementExt;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::Icon;
use gpui_kit::{
    AnyElement, AppContext, Context, Entity, Focusable, InteractiveElement, IntoElement,
    MouseButton, MouseMoveEvent, ParentElement, Render, StatefulInteractiveElement, Styled,
    Subscription, Window, WindowControlArea, div, img, px,
};
use sqlx::SqlitePool;

use crate::image_cache::{DEFAULT_MAX_IMAGE_BYTES, LruImageCache};
use crate::nav::{Navigation, Route};
use crate::repository;
use crate::state::AppState;
use crate::theme::{self, M3Type, Mode, shape, state};
use crate::views::category::CategoryPage;
use crate::views::detail::DetailPage;
use crate::views::home::HomePage;
use crate::views::library::LibraryPage;
use crate::views::recent::RecentPage;
use crate::views::search::SearchPage;
use crate::views::settings::SettingsPage;
use crate::views::sidebar::SideMenu;

/// 详情页最多缓存多少个，避免长时间浏览后实体与图片引用无限增长。
const DETAIL_CACHE_LIMIT: usize = 3;

/// 标题栏高度。
const TITLE_BAR_HEIGHT: f32 = 56.0;

/// 详情页缓存的 LRU 顺序管理。
struct DetailOrder {
    order: Vec<i64>,
    limit: usize,
}

impl DetailOrder {
    fn new(limit: usize) -> Self {
        Self {
            order: Vec::new(),
            limit,
        }
    }

    /// 记录一次访问（移到最近使用位置）；返回超出容量需要淘汰的 id 列表。
    fn touch(&mut self, id: i64) -> Vec<i64> {
        if let Some(pos) = self.order.iter().position(|&item| item == id) {
            self.order.remove(pos);
        }
        self.order.push(id);
        if self.order.len() > self.limit {
            self.order.drain(..self.order.len() - self.limit).collect()
        } else {
            Vec::new()
        }
    }
}

pub struct MonaApp {
    state: AppState,
    nav: Entity<Navigation>,
    /// 全局共享的 LRU 图片缓存：必须强引用持有，否则绘制阶段一结束实体就会被释放。
    image_cache: Entity<LruImageCache>,
    side_menu: Entity<SideMenu>,
    search_input: Option<Entity<InputState>>,
    _search_subscription: Option<Subscription>,
    home_page: Entity<HomePage>,
    recent_page: Entity<RecentPage>,
    library_page: Entity<LibraryPage>,
    settings_page: Entity<SettingsPage>,
    search_page: Entity<SearchPage>,
    /// 按分类缓存页面实体，返回时复用，滚动位置与已加载数据都保留。
    category_pages: HashMap<crate::models::MediaType, Entity<CategoryPage>>,
    /// 详情页按 id 缓存（先进先出淘汰）。
    detail_pages: HashMap<i64, Entity<DetailPage>>,
    detail_order: DetailOrder,
    last_route: Option<Route>,
    last_revision: Option<u64>,
    /// macOS 自绘标题栏拖动：左键按下后，首次移动时启动原生窗口拖动。
    titlebar_should_move: bool,
}

impl Render for MonaApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.ensure_search_input(window, cx);

        let tokens = theme::tokens();
        let route = self.nav.read(cx).route();

        let content: AnyElement = match route {
            Route::Home => self.home_page.clone().into_any_element(),
            Route::Recent => self.recent_page.clone().into_any_element(),
            Route::Library => self.library_page.clone().into_any_element(),
            Route::Settings => self.settings_page.clone().into_any_element(),
            Route::Search => self.search_page.clone().into_any_element(),
            Route::Category(media_type) => match self.category_pages.get(&media_type) {
                Some(page) => page.clone().into_any_element(),
                None => self.home_page.clone().into_any_element(),
            },
            Route::Detail(id) => match self.detail_pages.get(&id) {
                Some(page) => page.clone().into_any_element(),
                None => self.home_page.clone().into_any_element(),
            },
        };

        div()
            .relative()
            .flex()
            .flex_col()
            .size_full()
            .bg(tokens.surface)
            // 所有页面共享同一个按字节限容的 LRU 图片缓存，替代 GPUI 默认的永久全局缓存。
            .image_cache(self.image_cache.clone())
            .child(self.render_title_bar(window, cx))
            .child(
                div()
                    .relative()
                    .flex()
                    .flex_row()
                    .flex_1()
                    .min_h(px(0.0))
                    .child(self.side_menu.clone())
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w(px(0.0))
                            .min_h(px(0.0))
                            .bg(tokens.surface)
                            .overflow_hidden()
                            .child(content),
                    ),
            )
    }
}

impl MonaApp {
    pub fn new(
        cx: &mut Context<Self>,
        pool_handle: SqlitePool,
        rt_handle: tokio::runtime::Handle,
        player: crate::player::Player,
        appearance: (Mode, u32),
    ) -> Self {
        let state = AppState::new(cx, pool_handle, rt_handle, player, appearance);
        let nav = cx.new(|_| Navigation::new());
        let side_menu = cx.new(|cx| SideMenu::new(nav.clone(), state.nav.clone(), cx));
        let nav_state = state.nav.clone();
        cx.observe(&nav_state, |_, _, cx| cx.notify()).detach();

        let home_page = cx.new(|cx| HomePage::new(cx, state.clone(), nav.clone()));
        let recent_page = cx.new(|cx| RecentPage::new(cx, state.clone(), nav.clone()));
        let library_page = cx.new(|cx| LibraryPage::new(cx, state.clone()));
        let settings_page = cx.new(|cx| SettingsPage::new(cx, state.clone()));
        let search_page = cx.new(|cx| SearchPage::new(cx, state.clone(), nav.clone()));

        let mut app = Self {
            state,
            nav: nav.clone(),
            image_cache: LruImageCache::new(DEFAULT_MAX_IMAGE_BYTES, cx),
            side_menu,
            search_input: None,
            _search_subscription: None,
            home_page,
            recent_page,
            library_page,
            settings_page,
            search_page,
            category_pages: HashMap::new(),
            detail_pages: HashMap::new(),
            detail_order: DetailOrder::new(DETAIL_CACHE_LIMIT),
            last_route: None,
            last_revision: None,
            titlebar_should_move: false,
        };
        app.sync_pages(cx);

        cx.observe(&nav, |this, _, cx| {
            this.sync_pages(cx);
            cx.notify();
        })
        .detach();

        // 扫描或增删媒体库后，所有已缓存的页面重新加载。
        app.reconcile_revision(cx);
        cx.observe(&app.state.revision.clone(), |this, _, cx| {
            this.reconcile_revision(cx);
            cx.notify();
        })
        .detach();

        // 标题栏搜索框更新关键词时，搜索页重新加载结果。
        cx.observe(&app.state.search.clone(), |this, _, cx| {
            this.search_page.update(cx, |page, cx| page.refresh(cx));
            cx.notify();
        })
        .detach();

        // 外观变化：重新应用主题、写回设置，并让所有已缓存页面重绘。
        let appearance = app.state.appearance.clone();
        cx.observe(&appearance, |this, appearance, cx| {
            let (mode, seed) = {
                let appearance = appearance.read(cx);
                (appearance.mode(), appearance.seed())
            };
            theme::apply(cx, mode, seed);
            let pool = this.state.pool.clone();
            this.state.rt.spawn(async move {
                let _ = repository::settings::save_appearance(&pool, mode, seed).await;
            });
            this.notify_pages(cx);
        })
        .detach();

        app
    }

    /// 惰性创建搜索输入框（InputState 需要 window，无法在 new() 里建）。
    fn ensure_search_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.search_input.is_some() {
            return;
        }
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("搜索影片名称")
                .clean_on_escape()
        });
        let subscription = cx.subscribe(&input, |this, input, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                let value = input.read(cx).value().to_string();
                this.state
                    .search
                    .update(cx, |search, cx| search.set(value.clone(), cx));
                if !value.trim().is_empty() {
                    this.nav.update(cx, |nav, cx| nav.go_root(Route::Search, cx));
                }
            }
        });
        self._search_subscription = Some(subscription);
        self.search_input = Some(input);
    }

    /// 主题或角色色变化后，让所有页面实体重绘（GPUI 不会因为父级重绘而重绘子实体）。
    fn notify_pages(&mut self, cx: &mut Context<Self>) {
        self.side_menu.update(cx, |_, cx| cx.notify());
        self.home_page.update(cx, |_, cx| cx.notify());
        self.recent_page.update(cx, |_, cx| cx.notify());
        self.library_page.update(cx, |_, cx| cx.notify());
        self.settings_page.update(cx, |_, cx| cx.notify());
        self.search_page.update(cx, |_, cx| cx.notify());
        for page in self.category_pages.values() {
            page.update(cx, |_, cx| cx.notify());
        }
        for page in self.detail_pages.values() {
            page.update(cx, |_, cx| cx.notify());
        }
        if let Some(input) = self.search_input.clone() {
            input.update(cx, |_, cx| cx.notify());
        }
        cx.notify();
    }

    /// 数据版本变化时刷新所有页面（含已缓存的分类页与详情页）。
    /// 各页面的 `reload`/`refresh` 只重读数据、不动 `ScrollHandle`，滚动位置保留。
    fn reconcile_revision(&mut self, cx: &mut Context<Self>) {
        let version = self.state.revision.read(cx).version();
        if self.last_revision == Some(version) {
            return;
        }
        self.last_revision = Some(version);

        self.home_page.update(cx, |page, cx| page.refresh(cx));
        self.recent_page.update(cx, |page, cx| page.refresh(cx));
        for page in self.category_pages.values() {
            page.update(cx, |page, cx| page.reload(cx));
        }
        for page in self.detail_pages.values() {
            page.update(cx, |page, cx| page.refresh(cx));
        }
        self.library_page.update(cx, |page, cx| page.reload(cx));
        self.settings_page
            .update(cx, |page, cx| page.refresh_sources(cx));
        self.search_page.update(cx, |page, cx| page.refresh(cx));
    }

    /// 路由变化时创建或复用页面实体；复用时重读数据但保留滚动位置。
    fn sync_pages(&mut self, cx: &mut Context<Self>) {
        let route = self.nav.read(cx).route();
        if self.last_route == Some(route) {
            return;
        }
        self.last_route = Some(route);

        match route {
            Route::Home => {
                self.home_page.update(cx, |page, cx| page.refresh(cx));
            }
            Route::Category(media_type) => {
                match self.category_pages.entry(media_type) {
                    std::collections::hash_map::Entry::Vacant(entry) => {
                        let page = cx.new(|cx| {
                            CategoryPage::new(cx, self.state.clone(), self.nav.clone(), media_type)
                        });
                        entry.insert(page);
                    }
                    std::collections::hash_map::Entry::Occupied(entry) => {
                        entry.get().update(cx, |page, cx| page.reload(cx));
                    }
                }
            }
            Route::Detail(id) => {
                if let Some(page) = self.detail_pages.get(&id).cloned() {
                    page.update(cx, |page, cx| page.refresh(cx));
                } else {
                    let page = cx.new(|cx| {
                        DetailPage::new(cx, self.state.clone(), self.nav.clone(), id)
                    });
                    self.detail_pages.insert(id, page);
                }
                for evicted in self.detail_order.touch(id) {
                    self.detail_pages.remove(&evicted);
                }
            }
            Route::Library => {
                self.library_page.update(cx, |page, cx| page.reload(cx));
            }
            Route::Search => {
                self.search_page.update(cx, |page, cx| page.refresh(cx));
            }
            Route::Recent => {
                self.recent_page.update(cx, |page, cx| page.refresh(cx));
            }
            Route::Settings => {
                self.settings_page
                    .update(cx, |page, cx| page.refresh_sources(cx));
            }
        }
    }

    /// 自绘窗口顶部标题栏：菜单按钮 + 应用名 + 搜索框 + 左侧拖拽区，
    /// 右侧是明暗切换与最小化/最大化/关闭。
    ///
    /// macOS 保留系统原生红黄绿按钮（位于左上角），因此左侧预留避让空间、右侧不再绘制
    /// 自绘控制按钮，拖动也由应用自己通过 `Window::start_window_move` 启动。
    fn render_title_bar(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let tokens = theme::tokens();
        let is_macos = cfg!(target_os = "macos");
        let nav_state = self.state.nav.clone();

        let menu_button = div()
            .id("nav-toggle")
            .size(px(40.0))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(shape::FULL))
            .cursor_pointer()
            .text_color(tokens.on_surface_variant)
            .hover(move |style| {
                style.bg(theme::state_layer(
                    tokens.surface,
                    tokens.on_surface,
                    state::HOVER,
                ))
            })
            .on_click(move |_, _, cx| {
                nav_state.update(cx, |state, cx| state.toggle(cx));
            })
            .child(Icon::new(IconName::Menu).size(px(20.0)));

        let app_name = div()
            .ml(px(4.0))
            .flex()
            .items_center()
            .gap_2()
            .child(
                img("assets/icon.png")
                    .w(px(22.0))
                    .h(px(22.0))
                    .flex_none(),
            )
            .child(
                div()
                    .title_small()
                    .text_color(tokens.on_surface_variant)
                    .child("Mona"),
            );

        let search = self.search_input.as_ref().map(|input| {
            let focus_handle = input.read(cx).focus_handle(cx);
            div()
                .ml(px(16.0))
                .w(px(420.0))
                .h(px(40.0))
                .flex()
                .items_center()
                .rounded(px(shape::FULL))
                .overflow_hidden()
                .bg(tokens.surface_container_high)
                // GPUI 只在点击带 track_focus 的元素时转移焦点，点击页面空白
                // 或导航菜单不会清除输入框焦点，键盘输入仍然落进搜索框。
                // 这里在点击搜索框以外区域时主动失焦。
                .on_mouse_down_out(move |_, window, cx| {
                    if focus_handle.is_focused(window) {
                        window.blur(cx);
                    }
                })
                .child(
                    Input::new(input)
                        .appearance(false)
                        .h(px(40.0))
                        .cleanable(true)
                        .prefix(
                            Icon::new(IconName::Search)
                                .size(px(18.0))
                                .text_color(tokens.on_surface_variant),
                        )
                        .pl(px(16.0))
                        .pr(px(12.0)),
                )
        });

        let mut drag_area = div()
            .id("titlebar-drag")
            .flex()
            .flex_row()
            .items_center()
            .flex_1()
            .min_w(px(0.0))
            .h_full()
            .window_control_area(WindowControlArea::Drag);
        if is_macos {
            // Windows 下 `window_control_area(Drag)` 交给系统命中测试（HTCAPTION）拖动窗口；
            // macOS 下该接口是空实现，且窗口声明了 `app_owns_titlebar_drag`，AppKit 不会再
            // 处理标题栏拖动，需要左键按下后的首次移动时主动启动原生窗口拖动。
            drag_area = drag_area
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, _| this.titlebar_should_move = true),
                )
                .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, window, _| {
                    if this.titlebar_should_move && event.pressed_button == Some(MouseButton::Left) {
                        this.titlebar_should_move = false;
                        window.start_window_move();
                    }
                }))
                .on_mouse_up(
                    MouseButton::Left,
                    cx.listener(|this, _, _, _| this.titlebar_should_move = false),
                )
                .on_mouse_down_out(cx.listener(|this, _, _, _| this.titlebar_should_move = false))
                // 跟随系统“双击标题栏”偏好（缩放/最小化/填充/无操作）。
                .on_double_click(|_, window, _| window.titlebar_double_click());
        } else if !cfg!(target_os = "windows") {
            drag_area = drag_area.on_double_click(|_, window, _| window.zoom_window());
        }

        let mode = self.state.appearance.read(cx).mode();
        let appearance = self.state.appearance.clone();
        let theme_toggle = div()
            .id("theme-toggle")
            .size(px(40.0))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(shape::FULL))
            .cursor_pointer()
            .text_color(tokens.on_surface_variant)
            .hover(move |style| {
                style.bg(theme::state_layer(
                    tokens.surface,
                    tokens.on_surface,
                    state::HOVER,
                ))
            })
            .on_click(move |_, _, cx| {
                appearance.update(cx, |appearance, cx| {
                    let next = if mode == Mode::Dark {
                        Mode::Light
                    } else {
                        Mode::Dark
                    };
                    appearance.set_mode(next, cx);
                });
            })
            .child(Icon::new(if mode == Mode::Dark {
                IconName::Sun
            } else {
                IconName::Moon
            }).size(px(20.0)));

        let mut title_bar = div()
            .flex()
            .flex_row()
            .items_center()
            .w_full()
            .h(px(TITLE_BAR_HEIGHT))
            .flex_none()
            // macOS 左上角原生红黄绿按钮约占 70px，需要预留避让空间。
            .pl(if is_macos { px(80.0) } else { px(8.0) })
            .bg(tokens.surface)
            .child(menu_button)
            .child(app_name)
            .children(search)
            .child(drag_area)
            .child(theme_toggle);
        if !is_macos {
            title_bar = title_bar.child(Self::render_window_controls(window));
        }
        title_bar.into_any_element()
    }

    /// 标题栏右侧的最小化/最大化/关闭按钮（macOS 使用系统原生按钮，不渲染）。
    fn render_window_controls(window: &mut Window) -> AnyElement {
        div()
            .flex()
            .flex_row()
            .h_full()
            .flex_none()
            .child(Self::window_control_button(
                "window-min",
                IconName::WindowMinimize,
                WindowControlArea::Min,
                false,
            ))
            .child(Self::window_control_button(
                "window-max",
                if window.is_maximized() {
                    IconName::WindowRestore
                } else {
                    IconName::WindowMaximize
                },
                WindowControlArea::Max,
                false,
            ))
            .child(Self::window_control_button(
                "window-close",
                IconName::WindowClose,
                WindowControlArea::Close,
                true,
            ))
            .into_any_element()
    }

    /// 窗口控制按钮（最小化/最大化/关闭）。
    ///
    /// Windows 下通过 `window_control_area` 交给系统命中测试处理（HTMINBUTTON /
    /// HTMAXBUTTON / HTCLOSE），系统负责点击、贴边吸附等行为；其他平台用点击事件兜底。
    fn window_control_button(
        id: &'static str,
        icon: IconName,
        area: WindowControlArea,
        close: bool,
    ) -> AnyElement {
        let tokens = theme::tokens();
        let hover_bg = if close {
            tokens.error
        } else {
            theme::state_layer(tokens.surface, tokens.on_surface, state::HOVER)
        };
        let hover_fg = if close {
            tokens.on_error
        } else {
            tokens.on_surface
        };
        let active_bg = if close {
            theme::state_layer(tokens.error, tokens.on_error, state::PRESSED)
        } else {
            theme::state_layer(tokens.surface, tokens.on_surface, state::PRESSED)
        };

        let button = div()
            .id(id)
            .flex()
            .w(px(46.0))
            .h_full()
            .flex_none()
            .items_center()
            .justify_center()
            .text_color(tokens.on_surface_variant)
            .hover(move |style| style.bg(hover_bg).text_color(hover_fg))
            .active(move |style| style.bg(active_bg).text_color(hover_fg))
            .child(Icon::new(icon).size(px(15.0)));

        if cfg!(target_os = "windows") {
            button.window_control_area(area).into_any_element()
        } else {
            button
                .cursor_pointer()
                .on_mouse_down(MouseButton::Left, |_, window, cx| {
                    window.prevent_default();
                    cx.stop_propagation();
                })
                .on_click(move |_, window, cx| {
                    cx.stop_propagation();
                    match area {
                        WindowControlArea::Min => window.minimize_window(),
                        WindowControlArea::Max => window.zoom_window(),
                        WindowControlArea::Close => window.remove_window(),
                        WindowControlArea::Drag => {}
                    }
                })
                .into_any_element()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::DetailOrder;

    #[test]
    fn detail_cache_evicts_in_lru_order() {
        let mut order = DetailOrder::new(3);
        assert!(order.touch(1).is_empty());
        assert!(order.touch(2).is_empty());
        assert!(order.touch(3).is_empty());
        // 重复访问会把 1 移到最近使用末尾，不触发淘汰。
        assert!(order.touch(1).is_empty());
        // 访问 4 时最久未使用的是 2（而非最先进入的 1）。
        assert_eq!(order.touch(4), vec![2]);
        assert_eq!(order.touch(5), vec![3]);
    }
}
