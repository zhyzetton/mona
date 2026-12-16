use std::collections::HashMap;

use crate::models::MediaType;
use crate::nav::{Navigation, Route};
use crate::state::AppState;
use crate::views::category::CategoryPage;
use crate::views::detail::DetailPage;
use crate::views::home::HomePage;
use crate::views::library::LibraryPage;
use crate::views::recent::RecentPage;
use crate::views::search::SearchPage;
use crate::views::settings::SettingsPage;
use crate::views::sidebar::SideMenu;
use gpui_kit::{
    AnyElement, AppContext, Context, Entity, IntoElement, ParentElement, Render, Styled, Window,
    div, px,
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
}

impl Render for MonaApp {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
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
            .flex_row()
            .size_full()
            .child(self.side_menu.clone())
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w(px(0.0))
                    .min_h(px(0.0))
                    .child(content),
            )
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
        let home_page = cx.new(|cx| HomePage::new(cx, state.clone(), nav.clone()));
        let recent_page = cx.new(|_| RecentPage);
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
            Route::Recent | Route::Settings => {}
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
