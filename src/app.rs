use std::collections::HashMap;

use crate::models::MediaType;
use crate::nav::{Navigation, Route};
use crate::state::AppState;
use crate::theme;
use crate::views::category::CategoryPage;
use crate::views::detail::DetailPage;
use crate::views::home::HomePage;
use crate::views::library::LibraryPage;
use crate::views::recent::RecentPage;
use crate::views::search::SearchPage;
use crate::views::settings::SettingsPage;
use crate::views::sidebar::SideMenu;
use gpui_kit::assets::IconName;
use gpui_kit::base::InteractiveElementExt;
use gpui_kit::component::{ActiveTheme, Icon};
use gpui_kit::{
    AnyElement, AppContext, Context, Entity, InteractiveElement, IntoElement, MouseButton,
    MouseMoveEvent, ObjectFit, ParentElement, Render, StatefulInteractiveElement, Styled,
    StyledImage, Window, WindowControlArea, div, img, px,
};
use sqlx::SqlitePool;

/// 详情页最多缓存多少个，避免长时间浏览后实体无限增长。
const DETAIL_CACHE_LIMIT: usize = 8;

/// 详情页缓存的先进先出顺序管理。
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

    /// 记录一次访问；若超出上限，返回需要淘汰的 id。
    fn touch(&mut self, id: i64) -> Option<i64> {
        if self.order.contains(&id) {
            return None;
        }
        self.order.push(id);
        if self.order.len() > self.limit {
            return Some(self.order.remove(0));
        }
        None
    }
}

pub struct MonaApp {
    state: AppState,
    nav: Entity<Navigation>,
    side_menu: Entity<SideMenu>,
    home_page: Entity<HomePage>,
    recent_page: Entity<RecentPage>,
    library_page: Entity<LibraryPage>,
    settings_page: Entity<SettingsPage>,
    search_page: Entity<SearchPage>,
    /// 按分类缓存页面实体，返回时复用，滚动位置与已加载数据都保留。
    category_pages: HashMap<MediaType, Entity<CategoryPage>>,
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
            .flex()
            .flex_col()
            .size_full()
            .bg(theme::color(theme::SHELL_BG))
            .child(self.render_title_bar(window, cx))
            .child({
                let collapsed = self.state.sidebar.read(cx).collapsed();
                let mut body = div()
                    .flex()
                    .flex_row()
                    .flex_1()
                    .min_h(px(0.0));
                if !collapsed {
                    body = body.child(self.side_menu.clone());
                }
                body.child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_w(px(0.0))
                        .min_h(px(0.0))
                        .bg(theme::color(theme::PANEL_BG))
                        .rounded_tl(px(14.0))
                        .border_t_1()
                        .border_l_1()
                        .border_color(theme::color(theme::BORDER))
                        .overflow_hidden()
                        .child(content),
                )
            })
    }
}

impl MonaApp {
    pub fn new(
        cx: &mut Context<Self>,
        pool_handle: SqlitePool,
        rt_handle: tokio::runtime::Handle,
        player: crate::player::Player,
    ) -> Self {
        let state = AppState::new(cx, pool_handle, rt_handle, player);
        let nav = cx.new(|_| Navigation::new());
        let side_menu = cx.new(|cx| SideMenu::new(nav.clone(), state.search.clone(), cx));
        let sidebar_state = state.sidebar.clone();
        cx.observe(&sidebar_state, |_, _, cx| cx.notify()).detach();
        let home_page = cx.new(|cx| HomePage::new(cx, state.clone(), nav.clone()));
        let recent_page = cx.new(|cx| RecentPage::new(cx, state.clone(), nav.clone()));
        let library_page = cx.new(|cx| LibraryPage::new(cx, state.clone()));
        let settings_page = cx.new(|cx| SettingsPage::new(cx, state.clone()));
        let search_page = cx.new(|cx| SearchPage::new(cx, state.clone(), nav.clone()));

        let mut app = Self {
            state,
            nav: nav.clone(),
            side_menu,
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

        // 侧边栏搜索框更新关键词时，搜索页重新加载结果。
        cx.observe(&app.state.search.clone(), |this, _, cx| {
            this.search_page.update(cx, |page, cx| page.refresh(cx));
            cx.notify();
        })
        .detach();

        app
    }

    /// 数据版本变化时刷新所有页面（含已缓存的分类页）。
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
        self.library_page
            .update(cx, |page, cx| page.reload_counts(cx));
        self.search_page.update(cx, |page, cx| page.refresh(cx));
    }

    /// 路由变化时按需创建/刷新页面实体。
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
                if let std::collections::hash_map::Entry::Vacant(entry) =
                    self.category_pages.entry(media_type)
                {
                    let page = cx.new(|cx| {
                        CategoryPage::new(cx, self.state.clone(), self.nav.clone(), media_type)
                    });
                    entry.insert(page);
                }
            }
            Route::Detail(id) => {
                if let std::collections::hash_map::Entry::Vacant(entry) =
                    self.detail_pages.entry(id)
                {
                    let page =
                        cx.new(|cx| DetailPage::new(cx, self.state.clone(), self.nav.clone(), id));
                    entry.insert(page);
                    if let Some(evicted) = self.detail_order.touch(id) {
                        self.detail_pages.remove(&evicted);
                    }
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
            Route::Settings => {}
        }
    }

    /// 自绘窗口顶部标题栏：菜单按钮 + 左侧拖拽区（图标 + 应用名），右侧最小化/最大化/关闭。
    ///
    /// macOS 保留系统原生红黄绿按钮（位于左上角），因此左侧预留避让空间、右侧不再绘制
    /// 自绘控制按钮，拖动也由应用自己通过 `Window::start_window_move` 启动。
    fn render_title_bar(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let is_macos = cfg!(target_os = "macos");
        let sidebar_state = self.state.sidebar.clone();
        let menu_button = div()
            .id("sidebar-toggle")
            .flex()
            .w(px(32.0))
            .h(px(32.0))
            .flex_none()
            .items_center()
            .justify_center()
            .rounded_md()
            .cursor_pointer()
            .text_color(theme::color(0x4A433C))
            .hover(|style| style.bg(theme::color(theme::HOVER_BG)))
            .on_click(move |_, _, cx| {
                sidebar_state.update(cx, |state, cx| state.toggle(cx));
            })
            .child(Icon::new(IconName::Menu).size(px(19.0)));

        let mut drag_area = div()
            .id("titlebar-drag")
            .flex()
            .flex_row()
            .items_center()
            .gap_2()
            .flex_1()
            .min_w(px(0.0))
            .h_full()
            .pl(px(6.0))
            .window_control_area(WindowControlArea::Drag)
            .child(
                img("assets/icon.png")
                    .w(px(32.0))
                    .h(px(32.0))
                    .rounded(px(6.0))
                    .object_fit(ObjectFit::Contain),
            )
            .child(
                img("assets/logo.png")
                    .w(px(105.0))
                    .h(px(26.0))
                    .object_fit(ObjectFit::Contain),
            );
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
                .on_mouse_down_out(cx.listener(|this, _, _, _| {
                    this.titlebar_should_move = false
                }))
                // 跟随系统“双击标题栏”偏好（缩放/最小化/填充/无操作）。
                .on_double_click(|_, window, _| window.titlebar_double_click());
        } else if !cfg!(target_os = "windows") {
            drag_area = drag_area.on_double_click(|_, window, _| window.zoom_window());
        }

        let mut title_bar = div()
            .flex()
            .flex_row()
            .items_center()
            .w_full()
            .h(px(48.0))
            .flex_none()
            // macOS 左上角原生红黄绿按钮约占 70px，需要预留避让空间。
            .pl(if is_macos { px(80.0) } else { px(8.0) })
            .bg(theme::color(theme::SHELL_BG))
            .child(menu_button)
            .child(drag_area);
        if !is_macos {
            title_bar = title_bar.child(Self::render_window_controls(window, cx));
        }
        title_bar.into_any_element()
    }

    /// 标题栏右侧的最小化/最大化/关闭按钮（macOS 使用系统原生按钮，不渲染）。
    fn render_window_controls(window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        div()
            .flex()
            .flex_row()
            .items_center()
            .h_full()
            .flex_none()
            .child(Self::window_control_button(
                "window-min",
                IconName::WindowMinimize,
                WindowControlArea::Min,
                false,
                cx,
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
                cx,
            ))
            .child(Self::window_control_button(
                "window-close",
                IconName::WindowClose,
                WindowControlArea::Close,
                true,
                cx,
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
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let colors = cx.theme().colors;
        let hover_bg = if close {
            colors.danger
        } else {
            theme::color(theme::HOVER_BG)
        };
        let hover_fg = if close {
            colors.danger_foreground
        } else {
            theme::color(theme::TEXT)
        };
        let active_bg = if close {
            colors.danger_active
        } else {
            theme::color(theme::ACTIVE_BG)
        };

        let button = div()
            .id(id)
            .flex()
            .w(px(46.0))
            .h_full()
            .flex_none()
            .items_center()
            .justify_center()
            .text_color(theme::color(0x6B6259))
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
    fn detail_cache_evicts_in_fifo_order() {
        let mut order = DetailOrder::new(2);
        assert_eq!(order.touch(1), None);
        assert_eq!(order.touch(2), None);
        // 重复访问不算新条目。
        assert_eq!(order.touch(1), None);
        // 超出上限淘汰最早的条目。
        assert_eq!(order.touch(3), Some(1));
        assert_eq!(order.touch(4), Some(2));
    }
}
