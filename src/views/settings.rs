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

use crate::repository::settings::{self, ScrapeSettings};
use crate::state::AppState;
use crate::views::widgets::vertical_scrollbar;

#[derive(Clone, Copy, PartialEq, Eq)]
enum ToastKind {
    Success,
    Error,
}

/// 设置页：全局代理 + TMDB 访问令牌。
pub struct SettingsPage {
    state: AppState,
    scroll: ScrollHandle,
    scrape: ScrapeSettings,
    token_input: Option<Entity<InputState>>,
    proxy_input: Option<Entity<InputState>>,
    /// TMDB 连接测试结果。
    ping_result: Option<String>,
    /// Bangumi 连接测试结果。
    bangumi_ping_result: Option<String>,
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
            bangumi_ping_result: None,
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
                .spawn(async move { settings::load_scrape_settings(&pool).await })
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
        // 访问令牌按密码输入处理：默认打码显示，右侧眼睛按钮可临时查看。
        self.token_input = Some(cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("TMDB API 读取访问令牌（eyJ...）")
                .default_value(self.scrape.token.clone())
                .masked(true)
        }));
        let proxy = self.scrape.proxy.clone().unwrap_or_default();
        self.proxy_input = Some(cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("可选，例如 http://127.0.0.1:7890")
                .default_value(proxy)
        }));
    }

    fn save_settings(&mut self, cx: &mut Context<Self>) {
        let pool = self.state.pool.clone();
        let rt = self.state.rt.clone();
        let settings = self.scrape.clone();
        self.action_task = Some(cx.spawn(async move |this, cx| {
            let result = rt
                .spawn(async move { settings::save_scrape_settings(&pool, &settings).await })
                .await;
            let _ = this.update(cx, |page, cx| {
                match result {
                    Ok(Ok(())) => page.queue_toast(ToastKind::Success, "设置已保存", cx),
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
                    let settings = settings::load_scrape_settings(&pool)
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

    fn test_bangumi(&mut self, cx: &mut Context<Self>) {
        let pool = self.state.pool.clone();
        let rt = self.state.rt.clone();
        self.bangumi_ping_result = Some("正在测试…".to_owned());
        self.action_task = Some(cx.spawn(async move |this, cx| {
            let result = rt
                .spawn(async move {
                    let settings = settings::load_scrape_settings(&pool)
                        .await
                        .map_err(|err| format!("读取配置失败: {err}"))?;
                    let client =
                        crate::scrape::bangumi::BangumiClient::new(settings.proxy.as_deref());
                    match client.ping().await {
                        Ok(message) => Ok::<_, String>(message),
                        Err(err) => Err(format!("{err}")),
                    }
                })
                .await;
            let _ = this.update(cx, |page, cx| {
                page.bangumi_ping_result = Some(match result {
                    Ok(Ok(message)) => message,
                    Ok(Err(err)) => format!("连接失败：{err}"),
                    Err(err) => format!("任务失败：{err}"),
                });
                cx.notify();
            });
        }));
    }

    fn read_and_save_settings(&mut self, cx: &mut Context<Self>) {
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
        self.save_settings(cx);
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
        let proxy_configured = self.scrape.proxy.is_some();

        let token = self.token_input.as_ref().map(|input| {
            Input::new(input)
                .mask_toggle()
                .content_type(gpui_kit::component::input::InputContentType::Password)
        });
        let proxy = self.proxy_input.as_ref().map(|input| Input::new(input));
        let ping = self.ping_result.clone();
        let bangumi_ping = self.bangumi_ping_result.clone();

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
                                            .child("配置网络代理与影片信息源"),
                                    ),
                            )
                            .child(
                                // ===== 网络代理（独立卡片，TMDB 与 Bangumi 共用） =====
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap_6()
                                    .w_full()
                                    .p_6()
                                    .rounded_xl()
                                    .border_1()
                                    .border_color(colors.border)
                                    .bg(colors.background)
                                    .child(Self::section_header(
                                        IconName::Globe,
                                        "网络代理",
                                        "TMDB 与 Bangumi 的请求都会使用该代理",
                                        proxy_configured,
                                        colors,
                                    ))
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
                                                    .child(
                                                        "可选，例如 http://127.0.0.1:7890；访问 Bangumi 通常需要开启",
                                                    ),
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
                                                Button::new("save-proxy")
                                                    .primary()
                                                    .icon(IconName::Save)
                                                    .label("保存设置")
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        this.read_and_save_settings(cx);
                                                    })),
                                            )
                                            .child(
                                                Button::new("test-bangumi")
                                                    .outline()
                                                    .icon(IconName::PlugZap)
                                                    .label("测试 Bangumi 连接")
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        this.test_bangumi(cx);
                                                    })),
                                            )
                                            .children(bangumi_ping.map(|result| {
                                                div()
                                                    .text_sm()
                                                    .text_color(colors.muted_foreground)
                                                    .child(result)
                                            })),
                                    ),
                            )
                            .child(
                                // ===== TMDB 搜刮 =====
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap_6()
                                    .w_full()
                                    .p_6()
                                    .rounded_xl()
                                    .border_1()
                                    .border_color(colors.border)
                                    .bg(colors.background)
                                    .child(Self::section_header(
                                        IconName::Search,
                                        "TMDB 搜刮",
                                        "自动获取影片信息、演职员和海报",
                                        configured,
                                        colors,
                                    ))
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
                                                    .child(
                                                        "在 themoviedb.org 的「设置 → API」中获取；默认隐藏，点右侧眼睛可查看",
                                                    ),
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
                                                        this.read_and_save_settings(cx);
                                                    })),
                                            )
                                            .child(
                                                Button::new("test-scrape")
                                                    .outline()
                                                    .icon(IconName::PlugZap)
                                                    .label("测试 TMDB 连接")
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

impl SettingsPage {
    /// 卡片标题行：图标 + 标题/说明 + 右侧状态徽标。
    fn section_header(
        icon: IconName,
        title: &'static str,
        subtitle: &'static str,
        configured: bool,
        colors: gpui_kit::component::ThemeColor,
    ) -> impl IntoElement {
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
                    .child(Icon::new(icon).size(px(20.0)).text_color(colors.primary))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                div()
                                    .text_base()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(title),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(colors.muted_foreground)
                                    .child(subtitle),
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
                    .child(if configured { "已配置" } else { "未配置" }),
            )
    }
}
