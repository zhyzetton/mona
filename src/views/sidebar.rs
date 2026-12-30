use gpui_kit::assets::IconName;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::Icon;
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::{
    AnyElement, Context, Entity, InteractiveElement, IntoElement, ParentElement, Render,
    StatefulInteractiveElement, Styled, Window, div, px,
};

use crate::models::MediaType;
use crate::nav::{Navigation, Route};
use crate::state::NavState;
use crate::theme::{self, M3Type, nav, shape, state};

/// 一个导航入口。
pub struct MenuEntry {
    pub route: Route,
    pub label: &'static str,
    pub icon: IconName,
}

pub fn main_entries() -> Vec<MenuEntry> {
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
    ]
}

/// 固定在导航底部的入口。
pub fn bottom_entries() -> Vec<MenuEntry> {
    vec![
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

fn tooltip_view(label: &'static str) -> impl Fn(&mut Window, &mut gpui_kit::App) -> gpui_kit::AnyView + 'static
{
    move |window, cx| Tooltip::new(label).build(window, cx)
}

/// 展开抽屉里的紧凑条目：40px 行高、20px 图标。
pub fn drawer_item(
    entry: &MenuEntry,
    active: bool,
    scope: &'static str,
    nav: &Entity<Navigation>,
) -> AnyElement {
    let tokens = theme::tokens();
    let background = if active {
        tokens.secondary_container
    } else {
        tokens.surface.alpha(0.0)
    };
    let foreground = if active {
        tokens.on_secondary_container
    } else {
        tokens.on_surface_variant
    };
    let hover = theme::state_layer(tokens.surface_container_high, tokens.on_surface, state::HOVER);
    let pressed = theme::state_layer(tokens.secondary_container, tokens.on_surface, state::PRESSED);
    let route = entry.route;
    let nav = nav.clone();
    div()
        .id(format!("{scope}-{}", entry.label))
        .w_full()
        .flex()
        .flex_row()
        .items_center()
        .gap_3()
        .h(px(40.0))
        .px(px(14.0))
        .rounded(px(shape::FULL))
        .bg(background)
        .text_color(foreground)
        .cursor_pointer()
        .hover(move |style| style.bg(hover))
        .active(move |style| style.bg(pressed))
        .on_click(move |_, _, cx| {
            nav.update(cx, |nav, cx| nav.go_root(route, cx));
        })
        .child(Icon::new(entry.icon).size(px(20.0)).text_color(foreground))
        .child(div().label_large().child(entry.label))
        .into_any_element()
}

/// 收起态：48×48 纯图标按钮，悬停显示名称提示。
fn icon_nav_item(
    entry: &MenuEntry,
    active: bool,
    scope: &'static str,
    nav: &Entity<Navigation>,
) -> AnyElement {
    let tokens = theme::tokens();
    let background = if active {
        tokens.secondary_container
    } else {
        tokens.surface.alpha(0.0)
    };
    let icon_color = if active {
        tokens.on_secondary_container
    } else {
        tokens.on_surface_variant
    };
    let hover = theme::state_layer(tokens.surface_container_high, tokens.on_surface, state::HOVER);
    let pressed = theme::state_layer(tokens.secondary_container, tokens.on_surface, state::PRESSED);
    let route = entry.route;
    let nav = nav.clone();
    div()
        .id(format!("{scope}-{}", entry.label))
        .size(px(48.0))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(shape::LARGE))
        .bg(background)
        .cursor_pointer()
        .hover(move |style| style.bg(hover))
        .active(move |style| style.bg(pressed))
        .tooltip(tooltip_view(entry.label))
        .on_click(move |_, _, cx| {
            nav.update(cx, |nav, cx| nav.go_root(route, cx));
        })
        .child(Icon::new(entry.icon).size(px(20.0)).text_color(icon_color))
        .into_any_element()
}

pub struct SideMenu {
    nav: Entity<Navigation>,
    nav_state: Entity<NavState>,
}

impl SideMenu {
    pub fn new(
        nav: Entity<Navigation>,
        nav_state: Entity<NavState>,
        _cx: &mut Context<Self>,
    ) -> Self {
        Self { nav, nav_state }
    }
}

impl Render for SideMenu {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let tokens = theme::tokens();
        let rail = self.nav_state.read(cx).rail();
        let current = self.nav.read(cx).route();

        let entries = main_entries();
        let mut main_list = div().flex().flex_col().gap_0p5();
        let mut bottom_list = div().flex().flex_col().gap_0p5().pt_2();

        if rail {
            main_list = div().flex().flex_col().items_center().gap_1();
            bottom_list = div().flex().flex_col().items_center().gap_1().pt_2();
            for entry in &entries {
                main_list = main_list.child(icon_nav_item(entry, current == entry.route, "rail", &self.nav));
            }
            for entry in bottom_entries() {
                bottom_list = bottom_list.child(icon_nav_item(
                    &entry,
                    current == entry.route,
                    "rail",
                    &self.nav,
                ));
            }
        } else {
            for entry in &entries {
                main_list = main_list.child(drawer_item(
                    entry,
                    current == entry.route,
                    "drawer",
                    &self.nav,
                ));
            }
            for entry in bottom_entries() {
                bottom_list = bottom_list.child(drawer_item(
                    &entry,
                    current == entry.route,
                    "drawer",
                    &self.nav,
                ));
            }
        }

        div()
            .w(px(if rail {
                nav::RAIL_WIDTH
            } else {
                nav::DRAWER_WIDTH
            }))
            .h_full()
            .flex_none()
            .flex()
            .flex_col()
            .bg(tokens.surface)
            .when(rail, |this| this.items_center().py_2())
            .when(!rail, |this| this.p(px(12.0)))
            .when(!rail, |this| {
                this.child(
                    div()
                        .px(px(14.0))
                        .pt(px(8.0))
                        .pb(px(8.0))
                        .label_large()
                        .text_color(tokens.on_surface_variant)
                        .child("媒体库"),
                )
            })
            .child(
                div()
                    .id("nav-menu")
                    .w_full()
                    .flex()
                    .flex_col()
                    .when(rail, |this| this.items_center())
                    .flex_1()
                    .min_h(px(0.0))
                    .overflow_y_scroll()
                    .child(main_list),
            )
            .child(bottom_list)
    }
}

