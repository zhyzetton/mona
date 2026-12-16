use gpui_kit::assets::IconName;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{ActiveTheme, Icon, Sizable};
use gpui_kit::component::sidebar::{Sidebar, SidebarMenu, SidebarMenuItem};
use gpui_kit::{
    AppContext, Context, Entity, Focusable, InteractiveElement, IntoElement, ObjectFit,
    ParentElement, Render, Styled, StyledImage, Subscription, Window, div, px,
};

use crate::models::MediaType;
use crate::nav::{Navigation, Route};
use crate::state::SearchQuery;

pub struct SideMenu {
    nav: Entity<Navigation>,
    search: Entity<SearchQuery>,
    search_input: Option<Entity<InputState>>,
    _subscriptions: Vec<Subscription>,
}

struct MenuEntry {
    route: Route,
    label: &'static str,
    icon: IconName,
}

fn menu_entries() -> Vec<MenuEntry> {
    vec![
        MenuEntry {
            route: Route::Home,
            label: "首页",
            icon: IconName::House,
        },
        MenuEntry {
            route: Route::Recent,
            label: "最近观看",
            icon: IconName::Clock,
        },
        MenuEntry {
            route: Route::Category(MediaType::Movie),
            label: "电影",
            icon: IconName::Film,
        },
        MenuEntry {
            route: Route::Category(MediaType::Series),
            label: "剧集",
            icon: IconName::Tv,
        },
        MenuEntry {
            route: Route::Category(MediaType::Anime),
            label: "动画",
            icon: IconName::Cat,
        },
        MenuEntry {
            route: Route::Category(MediaType::Variety),
            label: "综艺",
            icon: IconName::Sparkles,
        },
        MenuEntry {
            route: Route::Category(MediaType::Concert),
            label: "演唱会",
            icon: IconName::Music,
        },
        MenuEntry {
            route: Route::Category(MediaType::Documentary),
            label: "纪录片",
            icon: IconName::Camera,
        },
        MenuEntry {
            route: Route::Category(MediaType::Local),
            label: "本地",
            icon: IconName::HardDrive,
        },
        MenuEntry {
            route: Route::Category(MediaType::Video),
            label: "其他",
            icon: IconName::Play,
        },
        // 「资源库」独立成页：本地与 WebDAV 资源库的添加、扫描与管理。
        MenuEntry {
            route: Route::Library,
            label: "资源库",
            icon: IconName::Library,
        },
        // 「设置」作为普通菜单项放在最末尾：SidebarFooter 在当前组件版本里
        // 不随普通菜单一起渲染，用菜单项能保证一定可见。
        MenuEntry {
            route: Route::Settings,
            label: "设置",
            icon: IconName::Settings,
        },
    ]
}

impl SideMenu {
    pub fn new(nav: Entity<Navigation>, search: Entity<SearchQuery>, _cx: &mut Context<Self>) -> Self {
        Self {
            nav,
            search,
            search_input: None,
            _subscriptions: Vec::new(),
        }
    }

    /// 惰性创建搜索输入框（InputState 需要 window，无法在 new() 里建）。
    fn ensure_search_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.search_input.is_some() {
            return;
        }
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("搜索")
                .clean_on_escape()
        });
        let subscription = cx.subscribe(&input, |this, input, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                let value = input.read(cx).value().to_string();
                this.search.update(cx, |search, cx| search.set(value.clone(), cx));
                if !value.trim().is_empty() {
                    this.nav.update(cx, |nav, cx| nav.go_root(Route::Search, cx));
                }
            }
        });
        self._subscriptions.push(subscription);
        self.search_input = Some(input);
    }
}

impl Render for SideMenu {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.ensure_search_input(window, cx);

        let current_route = self.nav.read(cx).route();
        let colors = cx.theme().colors;

        let mut sidebar_menu = SidebarMenu::new();
        for entry in menu_entries() {
            let nav = self.nav.clone();
            let route = entry.route;
            sidebar_menu = sidebar_menu.child(
                SidebarMenuItem::new(entry.label)
                    .icon(entry.icon)
                    .active(current_route == route)
                    .on_click(move |_, _, cx| {
                        nav.update(cx, |nav, cx| nav.go_root(route, cx));
                    }),
            );
        }

        let search = self
            .search_input
            .as_ref()
            .map(|input| {
                let focus_handle = input.read(cx).focus_handle(cx);
                // GPUI 只在点击带 track_focus 的元素时转移焦点，点击页面空白
                // 或侧边栏菜单不会清除输入框焦点，键盘输入仍然落进搜索框。
                // 这里在点击搜索框以外区域时主动失焦。
                div()
                    .w_full()
                    .on_mouse_down_out(move |_, window, cx| {
                        if focus_handle.is_focused(window) {
                            window.blur(cx);
                        }
                    })
                    .child(
                        Input::new(input)
                            .small()
                            .cleanable(true)
                            .prefix(
                                Icon::new(IconName::Search)
                                    .size(px(14.0))
                                    .text_color(colors.muted_foreground),
                            ),
                    )
            });

        Sidebar::new("sidebar")
            .header(
                div()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .w_full()
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap_2()
                            .child(
                                gpui_kit::img("assets/icon.png")
                                    .w(px(22.0))
                                    .h(px(22.0))
                                    .rounded_md()
                                    .object_fit(ObjectFit::Contain),
                            )
                            .child(
                                div()
                                    .text_base()
                                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                    .child("Mona"),
                            ),
                    )
                    .children(search),
            )
            .child(sidebar_menu)
    }
}
