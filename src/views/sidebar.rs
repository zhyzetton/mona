use gpui_kit::assets::IconName;
use gpui_kit::component::ActiveTheme;
use gpui_kit::component::sidebar::{Sidebar, SidebarHeader, SidebarMenu, SidebarMenuItem};
use gpui_kit::{
    Context, Entity, IntoElement, ObjectFit, ParentElement, Render, Styled, StyledImage, Window,
    div, px,
};

use crate::models::MediaType;
use crate::nav::{Navigation, Route};

pub struct SideMenu {
    nav: Entity<Navigation>,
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
    pub fn new(nav: Entity<Navigation>, _cx: &mut Context<Self>) -> Self {
        Self { nav }
    }
}

impl Render for SideMenu {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let current_route = self.nav.read(cx).route();
        let colors = cx.theme().colors;
        let _ = colors;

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

        let icon_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("assets")
            .join("icon.png");

        Sidebar::new("sidebar")
            .header(
                SidebarHeader::new().child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap_2()
                        .child(
                            gpui_kit::img(icon_path)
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
                ),
            )
            .child(sidebar_menu)
    }
}
