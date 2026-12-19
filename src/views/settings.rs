use gpui_kit::AppContext;
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::Disableable;
use gpui_kit::component::dialog::DialogFooter;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::{ActiveTheme, Icon, WindowExt};
use gpui_kit::{
    AnyElement, App, Context, Entity, FontWeight, InteractiveElement, IntoElement, ParentElement,
    Render, ScrollHandle, StatefulInteractiveElement, Styled, Task, Window, div, px,
};

use crate::models::WebDavSource;
use crate::repository::settings::{self, ScrapeSettings};
use crate::repository::sources;
use crate::state::AppState;
use crate::storage::StorageBackend;
use crate::storage::webdav::WebDavStorage;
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
    /// 已配置的 WebDAV 源（供资源库添加文件夹时选择）。
    sources: Vec<WebDavSource>,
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
            sources: Vec::new(),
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
                .spawn(async move {
                    let scrape = settings::load_scrape_settings(&pool).await?;
                    let source_list = sources::list(&pool).await?;
                    Ok::<_, sqlx::Error>((scrape, source_list))
                })
                .await;
            let _ = this.update(cx, |page, cx| {
                match result {
                    Ok(Ok((scrape, sources))) => {
                        page.scrape = scrape;
                        page.sources = sources;
                    }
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

    fn reload_sources(&mut self, cx: &mut Context<Self>) {
        let pool = self.state.pool.clone();
        let rt = self.state.rt.clone();
        self.action_task = Some(cx.spawn(async move |this, cx| {
            let result = rt.spawn(async move { sources::list(&pool).await }).await;
            let _ = this.update(cx, |page, cx| {
                match result {
                    Ok(Ok(list)) => page.sources = list,
                    Ok(Err(err)) => {
                        page.queue_toast(ToastKind::Error, format!("读取 WebDAV 源失败: {err}"), cx);
                    }
                    Err(err) => {
                        page.queue_toast(ToastKind::Error, format!("任务失败: {err}"), cx);
                    }
                }
                cx.notify();
            });
        }));
    }

    fn persist_source(
        &mut self,
        name: String,
        url: String,
        user: String,
        password: String,
        cx: &mut Context<Self>,
    ) {
        if url.is_empty() {
            self.queue_toast(ToastKind::Error, "请填写 WebDAV 地址", cx);
            return;
        }
        // 名称为空时取 URL 最后一段，如 .../QuarkDrive → QuarkDrive。
        let name = if name.trim().is_empty() {
            url.trim_end_matches('/')
                .rsplit('/')
                .find(|segment| !segment.is_empty())
                .map(|segment| segment.to_owned())
                .unwrap_or_else(|| "WebDAV".to_owned())
        } else {
            name
        };
        let url = url.trim_end_matches('/').to_owned();
        let pool = self.state.pool.clone();
        let rt = self.state.rt.clone();
        self.action_task = Some(cx.spawn(async move |this, cx| {
            let result = rt
                .spawn(async move { sources::create(&pool, &name, &url, &user, &password).await })
                .await;
            let _ = this.update(cx, |page, cx| {
                match result {
                    Ok(Ok(_)) => {
                        page.queue_toast(ToastKind::Success, "WebDAV 源已添加", cx);
                        page.reload_sources(cx);
                    }
                    Ok(Err(err)) => {
                        page.queue_toast(ToastKind::Error, format!("添加源失败: {err}"), cx);
                    }
                    Err(err) => {
                        page.queue_toast(ToastKind::Error, format!("任务失败: {err}"), cx);
                    }
                }
                cx.notify();
            });
        }));
    }

    fn update_source(
        &mut self,
        id: i64,
        name: String,
        url: String,
        username: String,
        password: String,
        cx: &mut Context<Self>,
    ) {
        let pool = self.state.pool.clone();
        let rt = self.state.rt.clone();
        self.action_task = Some(cx.spawn(async move |this, cx| {
            let result = rt
                .spawn(async move { sources::update(&pool, id, &name, &url, &username, &password).await })
                .await;
            let _ = this.update(cx, |page, cx| {
                match result {
                    Ok(Ok(())) => {
                        page.queue_toast(ToastKind::Success, "WebDAV 源已更新", cx);
                        page.reload_sources(cx);
                    }
                    Ok(Err(err)) => {
                        page.queue_toast(ToastKind::Error, format!("更新源失败: {err}"), cx);
                    }
                    Err(err) => {
                        page.queue_toast(ToastKind::Error, format!("任务失败: {err}"), cx);
                    }
                }
                cx.notify();
            });
        }));
    }

    fn delete_source(&mut self, id: i64, cx: &mut Context<Self>) {
        let pool = self.state.pool.clone();
        let rt = self.state.rt.clone();
        self.action_task = Some(cx.spawn(async move |this, cx| {
            let result = rt
                .spawn(async move { sources::delete(&pool, id).await })
                .await;
            let _ = this.update(cx, |page, cx| {
                match result {
                    Ok(Ok(())) => {
                        page.queue_toast(ToastKind::Success, "WebDAV 源已删除", cx);
                        page.reload_sources(cx);
                    }
                    Ok(Err(err)) => {
                        page.queue_toast(ToastKind::Error, format!("删除源失败: {err}"), cx);
                    }
                    Err(err) => {
                        page.queue_toast(ToastKind::Error, format!("任务失败: {err}"), cx);
                    }
                }
                cx.notify();
            });
        }));
    }

    /// 添加 WebDAV 源：填写信息、测试连接，保存后在列表展示。
    fn open_source_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let form = cx.new(|cx| SourceDialog::new(window, cx, self.state.clone()));
        let weak_page = cx.entity().downgrade();
        window.open_dialog(cx, move |dialog, _window, cx| {
            let weak_page = weak_page.clone();
            let form_for_ok = form.clone();
            let form_for_test = form.clone();
            let body = {
                let form = form_for_test.read(cx);
                form.render_fields(&form_for_test, cx)
            };

            let testing = form.read(cx).testing;
            let test_ok = form.read(cx).test_ok;
            let mut footer = DialogFooter::new().child(
                Button::new("source-cancel")
                    .outline()
                    .label("取消")
                    .on_click(|_, window, cx| window.close_dialog(cx)),
            );
            if testing {
                footer = footer.child(
                    Button::new("source-testing")
                        .outline()
                        .loading(true)
                        .label("正在测试"),
                );
            } else {
                footer = footer.child(
                    Button::new("source-save")
                        .primary()
                        .disabled(!test_ok)
                        .label("保存源")
                        .on_click(move |_, window, cx| {
                            let (name, url, username, password) = {
                                let form = form_for_ok.read(cx);
                                (
                                    form.name_value(cx),
                                    form.address_value(cx),
                                    form.username_value(cx),
                                    form.password_value(cx),
                                )
                            };
                            let Some(page) = weak_page.upgrade() else {
                                return;
                            };
                            window.close_dialog(cx);
                            page.update(cx, |page, cx| {
                                page.persist_source(name, url, username, password, cx);
                            });
                        }),
                );
            }

            dialog
                .title("添加 WebDAV 源")
                .w(px(480.0))
                .child(body)
                .footer(footer)
        });
    }

    /// 编辑源弹窗：修改名称、地址与凭据。
    fn open_edit_source_dialog(
        &mut self,
        source: &WebDavSource,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let source = source.clone();
        let form = cx.new(|cx| SourceEditDialog::new(window, cx, &source));
        let weak = cx.entity().downgrade();
        window.open_dialog(cx, move |dialog, _, cx| {
            let weak = weak.clone();
            let form_for_body = form.clone();
            let form_for_ok = form.clone();
            let body = form_for_body.read(cx).render_fields(&form_for_body, cx);
            dialog
                .title("编辑 WebDAV 源")
                .w(px(480.0))
                .child(body)
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("edit-source-cancel")
                                .outline()
                                .label("取消")
                                .on_click(|_, window, cx| window.close_dialog(cx)),
                        )
                        .child(
                            Button::new("edit-source-save")
                                .primary()
                                .label("保存")
                                .on_click(move |_, window, cx| {
                                    let (name, url, username, password) = {
                                        let form = form_for_ok.read(cx);
                                        (
                                            form.name_value(cx),
                                            form.url_value(cx),
                                            form.username_value(cx),
                                            form.password_value(cx),
                                        )
                                    };
                                    if url.is_empty() {
                                        return;
                                    }
                                    let Some(page) = weak.upgrade() else {
                                        return;
                                    };
                                    window.close_dialog(cx);
                                    page.update(cx, |page, cx| {
                                        page.update_source(
                                            source.id, name, url, username, password, cx,
                                        );
                                    });
                                }),
                        ),
                )
        });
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

        let webdav_card: AnyElement = {
            let mut list = div().flex().flex_col().gap_2().w_full();
            if self.sources.is_empty() {
                list = list.child(
                    div()
                        .p_4()
                        .w_full()
                        .rounded_lg()
                        .bg(colors.secondary)
                        .child(
                            div()
                                .text_sm()
                                .text_color(colors.muted_foreground)
                                .child("还没有配置 WebDAV 源。添加后可在「资源库」里选择其中的文件夹。"),
                        ),
                );
            } else {
                for source in &self.sources {
                    let id = source.id;
                    let source_for_edit = source.clone();
                    let name = source.name.clone();
                    let url = source.url.clone();
                    list = list.child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .gap_3()
                            .p_3()
                            .w_full()
                            .rounded_lg()
                            .border_1()
                            .border_color(colors.border)
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap_3()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .child(
                                        Icon::new(IconName::Cloud)
                                            .size(px(18.0))
                                            .text_color(colors.muted_foreground),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .flex_col()
                                            .gap_1()
                                            .min_w(px(0.0))
                                            .child(
                                                div()
                                                    .text_sm()
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(colors.foreground)
                                                    .child(name),
                                            )
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .text_color(colors.muted_foreground)
                                                    .truncate()
                                                    .child(url),
                                            ),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        Button::new(format!("edit-source-{id}"))
                                            .ghost()
                                            .icon(IconName::Pencil)
                                            .label("编辑")
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                this.open_edit_source_dialog(
                                                    &source_for_edit,
                                                    window,
                                                    cx,
                                                );
                                            })),
                                    )
                                    .child(
                                        div()
                                            .id(format!("delete-source-{id}"))
                                            .w(px(32.0))
                                            .h(px(32.0))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .rounded_md()
                                            .cursor_pointer()
                                            .hover(|this| this.bg(colors.secondary_hover))
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.delete_source(id, cx);
                                            }))
                                            .child(
                                                Icon::new(IconName::Trash)
                                                    .size(px(16.0))
                                                    .text_color(colors.muted_foreground),
                                            ),
                                    ),
                            ),
                    );
                }
            }
            div()
                .flex()
                .flex_col()
                .gap_5()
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
                                .flex_1()
                                .min_w(px(0.0))
                                .child(
                                    Icon::new(IconName::Cloud)
                                        .size(px(20.0))
                                        .text_color(colors.primary),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .flex_col()
                                        .gap_1()
                                        .min_w(px(0.0))
                                        .child(
                                            div()
                                                .text_base()
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .child("WebDAV 源"),
                                        )
                                        .child(
                                            div()
                                                .text_xs()
                                                .text_color(colors.muted_foreground)
                                                .child("配置 NAS / AList 等 WebDAV 服务器，供资源库添加文件夹时选择"),
                                        ),
                                ),
                        )
                        .child(
                            Button::new("add-webdav-source")
                                .outline()
                                .icon(IconName::Plus)
                                .label("添加 WebDAV 源")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.open_source_dialog(window, cx);
                                })),
                        ),
                )
                .child(list)
                .into_any_element()
        };

        div()
            .relative()
            .size_full()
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
                                            .text_3xl()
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
                            )
                            .child(webdav_card),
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

/// 编辑已有 WebDAV 源的弹窗状态。
pub struct SourceEditDialog {
    name: Entity<InputState>,
    address: Entity<InputState>,
    username: Entity<InputState>,
    password: Entity<InputState>,
}

impl SourceEditDialog {
    fn new(window: &mut Window, cx: &mut Context<Self>, source: &WebDavSource) -> Self {
        let name = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("源名称")
                .default_value(source.name.clone())
        });
        let address = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("WebDAV 服务器地址")
                .default_value(source.url.clone())
        });
        let username = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("用户名（可留空）")
                .default_value(source.username.clone().unwrap_or_default())
        });
        let password = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("密码（可留空）")
                .default_value(source.password.clone().unwrap_or_default())
                .masked(true)
        });
        Self {
            name,
            address,
            username,
            password,
        }
    }

    fn name_value(&self, cx: &App) -> String {
        self.name.read(cx).value().to_string().trim().to_owned()
    }

    fn url_value(&self, cx: &App) -> String {
        self.address
            .read(cx)
            .value()
            .to_string()
            .trim()
            .trim_end_matches('/')
            .to_owned()
    }

    fn username_value(&self, cx: &App) -> String {
        self.username.read(cx).value().to_string().trim().to_owned()
    }

    fn password_value(&self, cx: &App) -> String {
        self.password.read(cx).value().to_string()
    }

    fn render_fields(&self, _form: &Entity<SourceEditDialog>, _cx: &App) -> AnyElement {
        let field = |label: &'static str, input: &Entity<InputState>| {
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(div().text_sm().font_weight(FontWeight::MEDIUM).child(label))
                .child(Input::new(input))
        };
        div()
            .flex()
            .flex_col()
            .gap_4()
            .p_1()
            .child(field("源名称", &self.name))
            .child(field("服务器地址", &self.address))
            .child(field("用户名", &self.username))
            .child(field("密码", &self.password))
            .into_any_element()
    }
}

/// 「添加 WebDAV 源」弹窗的表单与连接测试状态。
pub struct SourceDialog {
    name: Entity<InputState>,
    address: Entity<InputState>,
    username: Entity<InputState>,
    password: Entity<InputState>,
    state: AppState,
    testing: bool,
    test_ok: bool,
    test_message: Option<String>,
    test_task: Option<Task<()>>,
}

impl SourceDialog {
    fn new(window: &mut Window, cx: &mut Context<Self>, state: AppState) -> Self {
        let name = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("例如：家里 NAS")
                .default_value("WebDAV")
        });
        let address = cx.new(|cx| {
            InputState::new(window, cx).placeholder("https://example.com:5006/dav/QuarkDrive")
        });
        let username = cx.new(|cx| InputState::new(window, cx).placeholder("用户名（可留空）"));
        let password = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("密码（可留空）")
                .masked(true)
        });
        Self {
            name,
            address,
            username,
            password,
            state,
            testing: false,
            test_ok: false,
            test_message: None,
            test_task: None,
        }
    }

    fn name_input(&self) -> &Entity<InputState> {
        &self.name
    }

    fn address_input(&self) -> &Entity<InputState> {
        &self.address
    }

    fn username_input(&self) -> &Entity<InputState> {
        &self.username
    }

    fn password_input(&self) -> &Entity<InputState> {
        &self.password
    }

    fn name_value(&self, cx: &App) -> String {
        self.name.read(cx).value().to_string().trim().to_owned()
    }

    fn address_value(&self, cx: &App) -> String {
        self.address
            .read(cx)
            .value()
            .to_string()
            .trim()
            .trim_end_matches('/')
            .to_owned()
    }

    fn username_value(&self, cx: &App) -> String {
        self.username.read(cx).value().to_string().trim().to_owned()
    }

    fn password_value(&self, cx: &App) -> String {
        self.password.read(cx).value().to_string()
    }

    fn test_connection(&mut self, cx: &mut Context<Self>) {
        if self.testing {
            return;
        }
        let url = self.address_value(cx);
        if url.is_empty() {
            self.test_ok = false;
            self.test_message = Some("请先填写服务器地址".to_owned());
            cx.notify();
            return;
        }
        let username = self.username_value(cx);
        let password = self.password_value(cx);
        let rt = self.state.rt.clone();
        self.testing = true;
        self.test_ok = false;
        self.test_message = None;
        self.test_task = Some(cx.spawn(async move |this, cx| {
            let result = rt
                .spawn(async move {
                    let storage = WebDavStorage::new(
                        url.clone(),
                        Some(username).filter(|value| !value.is_empty()),
                        Some(password),
                    );
                    storage.list_dir(&url).await
                })
                .await;
            let _ = this.update(cx, |form, cx| {
                form.testing = false;
                match result {
                    Ok(Ok(entries)) => {
                        let folders = entries.iter().filter(|entry| entry.is_dir).count();
                        form.test_ok = true;
                        form.test_message = Some(format!("连接成功，发现 {folders} 个文件夹"));
                    }
                    Ok(Err(err)) => {
                        form.test_ok = false;
                        form.test_message = Some(format!("连接失败：{err}"));
                    }
                    Err(err) => {
                        form.test_ok = false;
                        form.test_message = Some(format!("任务失败：{err}"));
                    }
                }
                cx.notify();
            });
        }));
    }

    /// 弹窗主体：字段 + 测试按钮 + 状态。
    fn render_fields(&self, form: &Entity<SourceDialog>, cx: &App) -> AnyElement {
        let colors = cx.theme().colors;
        let field = |label: &'static str, input: Entity<InputState>| {
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(colors.foreground)
                        .child(label),
                )
                .child(Input::new(&input))
        };

        let message = self.test_message.clone();
        div()
            .flex()
            .flex_col()
            .gap_4()
            .p_2()
            .child(
                div()
                    .text_xs()
                    .text_color(colors.muted_foreground)
                    .child("填写服务器信息并测试连接；保存后可在「资源库」中选择该源下的文件夹。"),
            )
            .child(field("源名称", self.name_input().clone()))
            .child(field("WebDAV 服务器地址", self.address_input().clone()))
            .child(field("用户名", self.username_input().clone()))
            .child(field("密码", self.password_input().clone()))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_3()
                    .child(
                        Button::new("test-source")
                            .outline()
                            .icon(IconName::PlugZap)
                            .label(if self.testing {
                                "正在测试…"
                            } else if self.test_ok {
                                "重新测试"
                            } else {
                                "测试连接"
                            })
                            .disabled(self.testing)
                            .on_click({
                                let form = form.clone();
                                move |_, _, cx| {
                                    form.update(cx, |form, cx| form.test_connection(cx));
                                }
                            }),
                    )
                    .children(message.map(|message| {
                        div()
                            .text_sm()
                            .text_color(if self.test_ok {
                                colors.success
                            } else {
                                colors.danger
                            })
                            .child(message)
                    })),
            )
            .into_any_element()
    }
}
