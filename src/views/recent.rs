use gpui_kit::assets::IconName;
use gpui_kit::component::{ActiveTheme, Icon};
use gpui_kit::{
    div, px, Context, FontWeight, IntoElement, ParentElement, Render, Styled, Window,
};

pub struct RecentPage;

impl Render for RecentPage {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.theme().colors;

        div()
            .flex()
            .flex_col()
            .size_full()
            .child(
                div()
                    .p_8()
                    .text_2xl()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(colors.foreground)
                    .child("最近观看"),
            )
            .child(
                div()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap_3()
                    .child(
                        Icon::new(IconName::Clock)
                            .size(px(48.0))
                            .text_color(colors.muted_foreground),
                    )
                    .child(
                        div()
                            .text_sm()
                            .text_color(colors.muted_foreground)
                            .child("暂无观看记录，播放功能接入后会在这里显示"),
                    ),
            )
    }
}
