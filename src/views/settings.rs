use gpui_kit::AppContext;
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::{ActiveTheme, Icon, WindowExt};
use gpui_kit::{
    Context, Entity, FontWeight, InteractiveElement, IntoElement, ParentElement, Render,
    ScrollHandle, StatefulInteractiveElement, Styled, Task, Window, div, px,
};

use crate::repository::settings::ScrapeSettings;
use crate::state::AppState;
use crate::views::widgets::vertical_scrollbar;

#[derive(Clone, Copy, PartialEq, Eq)]
enum ToastKind {
    Success,
    Error,
}

/// 设置页：目前只有 TMDB 搜刮配置。
pub struct SettingsPage {
    state: AppState,
    scroll: ScrollHandle,
    scrape: ScrapeSettings,
    token_input: Option<Entity<InputState>>,
    proxy_input: Option<Entity<InputState>>,
    ping_result: Option<String>,
    pending_toasts: Vec<(ToastKind, String)>,
    load_task: Option<Task<()>>,
    action_task: Option<Task<()>>,
}

impl SettingsPage {
    pub fn new(cx: &mut Context<Self>, state: AppState) -> Self {
        let mut page = Self {
            state,
            scroll: ScrollHandle::new(),
            scrape: ScrapeSettings::default(),
            token_input: None,
            proxy_input: None,
            ping_result: None,
            pending_toasts: Vec::new(),
            load_task: None,
            action_task: None,
        };
        page.reload(cx);
        page
    }

    fn reload(&mut self, cx: &mut Context<Self>) {
        let pool = self.state.pool.clone();
        let rt = self.state.rt.clone();
        self.load_task = Some(cx.spawn(async move |this, cx| {
            let result = rt
                .spawn(
                    async move { crate::repository::settings::load_scrape_settings(&pool).await },
                )
                .await;
            let _ = this.update(cx, |page, cx| {
                match result {
                    Ok(Ok(scrape)) => page.scrape = scrape,
                    Ok(Err(err)) => {
                        page.queue_toast(ToastKind::Error, format!("读取配置失败: {err}"), cx);
                    }
                    Err(err) => {
                        page.queue_toast(ToastKind::Error, format!("任务失败: {err}"), cx);
                    }
                }
                cx.notify();
            });
        }));
    }

    fn queue_toast(&mut self, kind: ToastKind, message: impl Into<String>, cx: &mut Context<Self>) {
        self.pending_toasts.push((kind, message.into()));
        cx.notify();
    }

    fn ensure_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.token_input.is_some() {
            return;
        }
        self.token_input = Some(cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("TMDB API 读取访问令牌（eyJ...）")
                .default_value(self.scrape.token.clone())
        }));
        let proxy = self.scrape.proxy.clone().unwrap_or_default();
        self.proxy_input = Some(cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("可选，例如 http://127.0.0.1:7890")
                .default_value(proxy)
        }));
    }

    fn save_scrape(&mut self, cx: &mut Context<Self>) {
        let pool = self.state.pool.clone();
        let rt = self.state.rt.clone();
        let settings = self.scrape.clone();
        self.action_task = Some(cx.spawn(async move |this, cx| {
            let result = rt
                .spawn(async move {
                    crate::repository::settings::save_scrape_settings(&pool, &settings).await
                })
                .await;
            let _ = this.update(cx, |page, cx| {
                match result {
                    Ok(Ok(())) => page.queue_toast(ToastKind::Success, "TMDB 配置已保存", cx),
                    Ok(Err(err)) => {
                        page.queue_toast(ToastKind::Error, format!("保存配置失败: {err}"), cx);
                    }
                    Err(err) => {
                        page.queue_toast(ToastKind::Error, format!("任务失败: {err}"), cx);
                    }
                }
                cx.notify();
            });
        }));
    }

    fn test_connection(&mut self, cx: &mut Context<Self>) {
        let pool = self.state.pool.clone();
        let rt = self.state.rt.clone();
        self.ping_result = Some("正在测试…".to_owned());
        self.action_task = Some(cx.spawn(async move |this, cx| {
            let result = rt
                .spawn(async move {
                    let settings = crate::repository::settings::load_scrape_settings(&pool)
                        .await
                        .map_err(|err| format!("读取配置失败: {err}"))?;
                    if !settings.is_enabled() {
                        return Ok::<_, String>("请先填写并保存 API 令牌".to_owned());
                    }
                    let client = crate::scrape::tmdb::TmdbClient::new(
                        &settings.token,
                        settings.proxy.as_deref(),
                        &settings.language,
                    );
                    match client.ping().await {
                        Ok(message) => Ok(message),
                        Err(err) => Err(format!("{err}")),
                    }
                })
                .await;
            let _ = this.update(cx, |page, cx| {
                page.ping_result = Some(match result {
                    Ok(Ok(message)) => message,
                    Ok(Err(err)) => format!("连接失败：{err}"),
                    Err(err) => format!("任务失败：{err}"),
                });
                cx.notify();
            });
        }));
    }

    fn read_and_save_scrape(&mut self, cx: &mut Context<Self>) {
        if let Some(input) = &self.token_input {
            self.scrape.token = input.read(cx).value().to_string();
        }
        if let Some(input) = &self.proxy_input {
            let proxy = input.read(cx).value().to_string();
            self.scrape.proxy = if proxy.trim().is_empty() {
                None
            } else {
                Some(proxy)
            };
        }
        self.save_scrape(cx);
    }
}

impl Render for SettingsPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.ensure_inputs(window, cx);

        if !self.pending_toasts.is_empty() {
            let toasts = std::mem::take(&mut self.pending_toasts);
            for (kind, message) in toasts {
                let note = match kind {
                    ToastKind::Success => Notification::success(message),
                    ToastKind::Error => Notification::error(message),
                };
                window.push_notification(note, cx);
            }
        }

        let colors = cx.theme().colors;
        let surface = gpui_kit::rgb(0xf7f7f8);
        let configured = self.scrape.is_enabled();

        let token = self.token_input.as_ref().map(|input| Input::new(input));
        let proxy = self.proxy_input.as_ref().map(|input| Input::new(input));
        let ping = self.ping_result.clone();

        div()
            .relative()
            .size_full()
            .bg(surface)
            .child(
                div()
                    .id("settings-scroll")
                    .flex()
                    .flex_col()
                    .items_center()
                    .size_full()
                    .track_scroll(&self.scroll)
                    .overflow_y_scroll()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_6()
                            .w_full()
                            .max_w(px(860.0))
                            .px_10()
                            .pt_10()
                            .pb_20()
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap_2()
                                    .child(
                                        div()
                                            .text_2xl()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(colors.foreground)
                                            .child("设置"),
                                    )
                                    .child(
                                        div()
                                            .text_sm()
                                            .text_color(colors.muted_foreground)
                                            .child("配置影片信息与海报的自动匹配"),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap_12()
                                    .w_full()
                                    .p_6()
                                    .rounded_xl()
                                    .border_1()
                                    .border_color(colors.border)
                                    .bg(colors.background)
                                    .child(
                                        div()
                                            .flex()
                                            .flex_row()
                                            .items_center()
                                            .justify_between()
                                            .gap_4()
                                            .child(
                                                div()
                                                    .flex()
                                                    .flex_row()
                                                    .items_center()
                                                    .gap_3()
                                                    .child(
                                                        Icon::new(IconName::Search)
                                                            .size(px(20.0))
                                                            .text_color(colors.primary),
                                                    )
                                                    .child(
                                                        div()
                                                            .flex()
                                                            .flex_col()
                                                            .gap_1()
                                                            .child(
                                                                div()
                                                                    .text_base()
                                                                    .font_weight(FontWeight::SEMIBOLD)
                                                                    .child("TMDB 搜刮"),
                                                            )
                                                            .child(
                                                                div()
                                                                    .text_xs()
                                                                    .text_color(colors.muted_foreground)
                                                                    .child(
                                                                        "自动获取影片信息、演职员和海报",
                                                                    ),
                                                            ),
                                                    ),
                                            )
                                            .child(
                                                div()
                                                    .px_2()
                                                    .py_1()
                                                    .rounded_md()
                                                    .bg(colors.secondary)
                                                    .text_xs()
                                                    .text_color(if configured {
                                                        colors.success
                                                    } else {
                                                        colors.muted_foreground
                                                    })
                                                    .child(if configured {
                                                        "已配置"
                                                    } else {
                                                        "未配置"
                                                    }),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .flex_col()
                                            .gap_2()
                                            .child(
                                                div()
                                                    .text_sm()
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .child("API 读取访问令牌"),
                                            )
                                            .children(token)
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .text_color(colors.muted_foreground)
                                                    .child("在 themoviedb.org 的「设置 → API」中获取"),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .flex_col()
                                            .gap_2()
                                            .child(
                                                div()
                                                    .text_sm()
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .child("HTTP 代理"),
                                            )
                                            .children(proxy)
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .text_color(colors.muted_foreground)
                                                    .child("可选，API 请求与海报下载都会使用该代理"),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .flex_row()
                                            .items_center()
                                            .flex_wrap()
                                            .gap_3()
                                            .child(
                                                Button::new("save-scrape")
                                                    .primary()
                                                    .icon(IconName::Save)
                                                    .label("保存设置")
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        this.read_and_save_scrape(cx);
                                                    })),
                                            )
                                            .child(
                                                Button::new("test-scrape")
                                                    .outline()
                                                    .icon(IconName::PlugZap)
                                                    .label("测试连接")
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        this.test_connection(cx);
                                                    })),
                                            )
                                            .children(ping.map(|result| {
                                                div()
                                                    .text_sm()
                                                    .text_color(colors.muted_foreground)
                                                    .child(result)
                                            })),
                                    ),
                            ),
                    ),
            )
            .child(vertical_scrollbar(&self.scroll, colors))
    }
}
