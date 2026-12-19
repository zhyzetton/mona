use gpui_kit::assets::IconName;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::Icon;
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::{
    AppContext, AnyElement, Context, Entity, Focusable, FontWeight, InteractiveElement,
    IntoElement, ParentElement, Render, StatefulInteractiveElement, Styled, Subscription, Window,
    div, px,
};

use crate::models::MediaType;
use crate::nav::{Navigation, Route};
use crate::state::SearchQuery;
use crate::theme;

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
        // 「资源库」与「设置」一起固定在侧边栏底部。
        MenuEntry {
            route: Route::Library,
            label: "资源库",
            icon: IconName::Library,
        },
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
                .placeholder("输入影片名称搜索")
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

impl SideMenu {
    fn nav_item(&self, entry: MenuEntry, active: bool, _cx: &mut Context<Self>) -> AnyElement {
        let nav = self.nav.clone();
        let route = entry.route;
        let text_color = if active {
            theme::color(theme::TEXT)
        } else {
            theme::color(0x4A433C)
        };
        div()
            .id(format!("nav-{}", entry.label))
            .relative()
            .flex()
            .flex_row()
            .items_center()
            .gap_3()
            .h(px(40.0))
            .px(px(12.0))
            .rounded_lg()
            .cursor_pointer()
            .text_color(text_color)
            .when(active, |this| {
                this.bg(theme::color(theme::ACTIVE_BG))
                    .font_weight(FontWeight::MEDIUM)
                    .child(
                        div()
                            .absolute()
                            .left(px(0.0))
                            .top(px(10.0))
                            .h(px(20.0))
                            .w(px(3.0))
                            .rounded_full()
                            .bg(theme::color(theme::ACCENT)),
                    )
            })
            .when(!active, |this| {
                this.hover(|this| this.bg(theme::color(theme::HOVER_BG)))
            })
            .on_click(move |_, _, cx| {
                nav.update(cx, |nav, cx| nav.go_root(route, cx));
            })
            .child(
                Icon::new(entry.icon)
                    .size(px(18.0))
                    .text_color(text_color),
            )
            .child(div().text_sm().child(entry.label))
            .into_any_element()
    }
}

impl Render for SideMenu {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.ensure_search_input(window, cx);

        let current_route = self.nav.read(cx).route();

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
                            .cleanable(true)
                            .suffix(
                                Icon::new(IconName::Search)
                                    .size(px(15.0))
                                    .text_color(theme::color(theme::MUTED_TEXT)),
                            ),
                    )
            });

        let mut menu_rows = div().flex().flex_col().gap_1().px(px(8.0));
        let mut bottom_rows: Vec<AnyElement> = Vec::new();
        for entry in menu_entries() {
            let active = current_route == entry.route;
            if matches!(entry.route, Route::Library | Route::Settings) {
                bottom_rows.push(self.nav_item(entry, active, cx));
            } else {
                menu_rows = menu_rows.child(self.nav_item(entry, active, cx));
            }
        }

        div()
            .w(px(crate::state::SIDEBAR_WIDTH))
            .h_full()
            .flex_none()
            .flex()
            .flex_col()
            .bg(theme::color(theme::SIDEBAR_BG))
            .child(
                div()
                    .w_full()
                    .px(px(16.0))
                    .pt(px(16.0))
                    .children(search),
            )
            .child(
                div()
                    .px(px(20.0))
                    .pt(px(22.0))
                    .pb(px(8.0))
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme::color(theme::TEXT))
                            .child("媒体库"),
                    ),
            )
            .child(
                div()
                    .id("sidebar-menu")
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h(px(0.0))
                    .overflow_y_scroll()
                    .child(menu_rows),
            )
            .when(!bottom_rows.is_empty(), |this| {
                this.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .px(px(8.0))
                        .pt(px(8.0))
                        .pb(px(12.0))
                        .children(bottom_rows),
                )
            })
    }
}
