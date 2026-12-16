use gpui_kit::Context;

use crate::models::MediaType;

/// 应用内的页面路由。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Route {
    Home,
    Recent,
    Library,
    Category(MediaType),
    Detail(i64),
    Settings,
    /// 搜索结果页：侧边栏搜索框输入内容后进入。
    Search,
}

/// 全局导航状态：侧边栏、海报、返回按钮都通过它跳转。
pub struct Navigation {
    route: Route,
    history: Vec<Route>,
}

impl Navigation {
    pub fn new() -> Self {
        Self {
            route: Route::Home,
            history: Vec::new(),
        }
    }

    pub fn route(&self) -> Route {
        self.route
    }

    /// 进入一个新页面，并记录返回栈。
    pub fn go(&mut self, route: Route, cx: &mut Context<Self>) {
        if self.route == route {
            return;
        }
        self.history.push(self.route);
        self.route = route;
        cx.notify();
    }

    /// 侧边栏跳转：清空返回栈。
    pub fn go_root(&mut self, route: Route, cx: &mut Context<Self>) {
        if self.route == route && self.history.is_empty() {
            return;
        }
        self.history.clear();
        self.route = route;
        cx.notify();
    }

    pub fn back(&mut self, cx: &mut Context<Self>) {
        let target = self.history.pop().unwrap_or(Route::Home);
        self.route = target;
        cx.notify();
    }
}

impl Default for Navigation {
    fn default() -> Self {
        Self::new()
    }
}
