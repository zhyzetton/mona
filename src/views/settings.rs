use std::collections::HashMap;

use gpui_kit::AppContext;
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::dialog::DialogFooter;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::menu::{DropdownMenu, PopupMenuItem};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::{ActiveTheme, Disableable, Icon, ThemeColor, WindowExt};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::{
    AnyElement, App, Context, Entity, FontWeight, InteractiveElement, IntoElement, ParentElement,
    Render, ScrollHandle, StatefulInteractiveElement, Styled, Subscription, Task, Window, div, img, px,
};

use crate::models::{Library, StorageType, WebDavSource};
use crate::repository::libraries;
use crate::repository::settings::{self, ScrapeSettings};
use crate::repository::sources;
use crate::state::AppState;
use crate::storage::StorageBackend;
use crate::storage::webdav::WebDavStorage;
use crate::theme::{self, M3Type};
use crate::views::widgets::vertical_scrollbar;

const APP_VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Clone, Copy, PartialEq, Eq)]
enum ToastKind {
    Success,
    Error,
}

/// 设置页的分组：左侧导航选一个，右侧只显示这一组。
#[derive(Clone, Copy, PartialEq, Eq)]
enum Section {
    Network,
    Sources,
    Appearance,
    About,
}

/// 连接测试的结果状态。
#[derive(Clone, Copy, PartialEq, Eq)]
enum PingKind {
    Loading,
    Ok,
    Failed,
    /// 需要用户先做点什么（如先保存令牌），不是错误。
    Info,
}

struct Ping {
    kind: PingKind,
    message: String,
}

impl Ping {
    fn new(kind: PingKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }
}

/// 统计每个源下已添加的媒体目录数：按 URL 最长前缀归属。
fn count_source_dirs(sources: &[WebDavSource], libraries: &[Library]) -> HashMap<i64, i64> {
    let mut counts: HashMap<i64, i64> = HashMap::new();
    for library in libraries {
        if library.storage_type != StorageType::WebDav {
            continue;
        }
        let path = library.path.trim_end_matches('/');
        let mut best: Option<&WebDavSource> = None;
        for source in sources {
            let root = source.url.trim_end_matches('/');
            let inside = path == root
                || path
                    .strip_prefix(root)
                    .is_some_and(|rest| rest.starts_with('/'));
            if inside && best.is_none_or(|prev| root.len() > prev.url.trim_end_matches('/').len()) {
                best = Some(source);
            }
        }
        if let Some(source) = best {
            *counts.entry(source.id).or_insert(0) += 1;
        }
    }
    counts
}

/// 设置页：网络代理 + TMDB 令牌 + WebDAV 源。
pub struct SettingsPage {
    state: AppState,
    scroll: ScrollHandle,
    section: Section,
    scrape: ScrapeSettings,
    token_input: Option<Entity<InputState>>,
    proxy_input: Option<Entity<InputState>>,
    _subscriptions: Vec<Subscription>,
    /// TMDB 连接测试结果。
    ping: Option<Ping>,
    /// Bangumi 连接测试结果。
    bangumi_ping: Option<Ping>,
    pending_toasts: Vec<(ToastKind, String)>,
    /// 已配置的 WebDAV 源（供资源库添加文件夹时选择）。
    sources: Vec<WebDavSource>,
    /// 每个源下已添加的媒体目录数量。
    source_dirs: HashMap<i64, i64>,
    /// 首次读取配置是否已完成；输入框要等它，避免用空默认值建好后被库里的值覆盖不到。
    loaded: bool,
    load_task: Option<Task<()>>,
    sources_task: Option<Task<()>>,
    action_task: Option<Task<()>>,
    ping_task: Option<Task<()>>,
    bangumi_ping_task: Option<Task<()>>,
}

impl SettingsPage {
    pub fn new(cx: &mut Context<Self>, state: AppState) -> Self {
        let mut page = Self {
            state,
            scroll: ScrollHandle::new(),
            section: Section::Network,
            scrape: ScrapeSettings::default(),
            token_input: None,
            proxy_input: None,
            _subscriptions: Vec::new(),
            ping: None,
            bangumi_ping: None,
            pending_toasts: Vec::new(),
            sources: Vec::new(),
            source_dirs: HashMap::new(),
            loaded: false,
            load_task: None,
            sources_task: None,
            action_task: None,
            ping_task: None,
            bangumi_ping_task: None,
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
                    let library_list = libraries::list(&pool).await?;
                    Ok::<_, sqlx::Error>((scrape, source_list, library_list))
                })
                .await;
            let _ = this.update(cx, |page, cx| {
                page.loaded = true;
                match result {
                    Ok(Ok((scrape, sources, libraries))) => {
                        page.scrape = scrape;
                        page.source_dirs = count_source_dirs(&sources, &libraries);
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

    /// 只刷新 WebDAV 源与目录统计，不覆盖正在编辑的令牌/代理输入框。
    pub fn refresh_sources(&mut self, cx: &mut Context<Self>) {
        let pool = self.state.pool.clone();
        let rt = self.state.rt.clone();
        self.sources_task = Some(cx.spawn(async move |this, cx| {
            let result = rt
                .spawn(async move {
                    let source_list = sources::list(&pool).await?;
                    let library_list = libraries::list(&pool).await?;
                    Ok::<_, sqlx::Error>((source_list, library_list))
                })
                .await;
            let _ = this.update(cx, |page, cx| {
                if let Ok(Ok((sources, libraries))) = result {
                    page.source_dirs = count_source_dirs(&sources, &libraries);
                    page.sources = sources;
                    cx.notify();
                }
            });
        }));
    }

    fn queue_toast(&mut self, kind: ToastKind, message: impl Into<String>, cx: &mut Context<Self>) {
        self.pending_toasts.push((kind, message.into()));
        cx.notify();
    }

    fn ensure_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.token_input.is_some() || !self.loaded {
            return;
        }
        // 访问令牌按密码输入处理：默认打码显示，右侧眼睛按钮可临时查看。
        let token = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("TMDB API 读取访问令牌（eyJ...）")
                .default_value(self.scrape.token.clone())
                .masked(true)
        });
        let proxy = self.scrape.proxy.clone().unwrap_or_default();
        let proxy = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("可选，例如 http://127.0.0.1:7890")
                .default_value(proxy)
        });
        // 输入变化要触发整页重绘，保存按钮的「有未保存修改」状态才跟得上。
        for input in [&token, &proxy] {
            self._subscriptions
                .push(cx.subscribe(input, |_page, _input, event: &InputEvent, cx| {
                    if matches!(event, InputEvent::Change) {
                        cx.notify();
                    }
                }));
        }
        self.token_input = Some(token);
        self.proxy_input = Some(proxy);
    }

    /// 输入框里的值与已保存的配置是否不一致。
    fn is_dirty(&self, cx: &App) -> bool {
        let token = self
            .token_input
            .as_ref()
            .map(|input| input.read(cx).value().to_string())
            .unwrap_or_default();
        let proxy = self
            .proxy_input
            .as_ref()
            .map(|input| input.read(cx).value().to_string())
            .unwrap_or_default();
        token != self.scrape.token || proxy != self.scrape.proxy.clone().unwrap_or_default()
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
                    Ok(Ok(())) => {
                        page.queue_toast(ToastKind::Success, "设置已保存", cx);
                        page.state.invalidate(cx);
                    }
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
        self.ping = Some(Ping::new(PingKind::Loading, "正在测试…"));
        self.ping_task = Some(cx.spawn(async move |this, cx| {
            let result = rt
                .spawn(async move {
                    let settings = settings::load_scrape_settings(&pool)
                        .await
                        .map_err(|err| format!("读取配置失败: {err}"))?;
                    if !settings.is_enabled() {
                        return Ok::<_, String>((
                            PingKind::Info,
                            "请先填写并保存 API 令牌".to_owned(),
                        ));
                    }
                    let client = crate::scrape::tmdb::TmdbClient::new(
                        &settings.token,
                        settings.proxy.as_deref(),
                        &settings.language,
                    );
                    match client.ping().await {
                        Ok(message) => Ok((PingKind::Ok, message)),
                        Err(err) => Err(format!("{err}")),
                    }
                })
                .await;
            let _ = this.update(cx, |page, cx| {
                page.ping = Some(match result {
                    Ok(Ok((kind, message))) => Ping::new(kind, message),
                    Ok(Err(err)) => Ping::new(PingKind::Failed, format!("连接失败：{err}")),
                    Err(err) => Ping::new(PingKind::Failed, format!("任务失败：{err}")),
                });
                cx.notify();
            });
        }));
    }

    fn test_bangumi(&mut self, cx: &mut Context<Self>) {
        let pool = self.state.pool.clone();
        let rt = self.state.rt.clone();
        self.bangumi_ping = Some(Ping::new(PingKind::Loading, "正在测试…"));
        self.bangumi_ping_task = Some(cx.spawn(async move |this, cx| {
            let result = rt
                .spawn(async move {
                    let settings = settings::load_scrape_settings(&pool)
                        .await
                        .map_err(|err| format!("读取配置失败: {err}"))?;
                    let client =
                        crate::scrape::bangumi::BangumiClient::new(settings.proxy.as_deref());
                    match client.ping().await {
                        Ok(message) => Ok::<_, String>((PingKind::Ok, message)),
                        Err(err) => Err(format!("{err}")),
                    }
                })
                .await;
            let _ = this.update(cx, |page, cx| {
                page.bangumi_ping = Some(match result {
                    Ok(Ok((kind, message))) => Ping::new(kind, message),
                    Ok(Err(err)) => Ping::new(PingKind::Failed, format!("连接失败：{err}")),
                    Err(err) => Ping::new(PingKind::Failed, format!("任务失败：{err}")),
                });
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
                        page.reload(cx);
                        page.state.invalidate(cx);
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
                .spawn(async move {
                    sources::update(&pool, id, &name, &url, &username, &password).await
                })
                .await;
            let _ = this.update(cx, |page, cx| {
                match result {
                    Ok(Ok(())) => {
                        page.queue_toast(ToastKind::Success, "WebDAV 源已更新", cx);
                        page.reload(cx);
                        page.state.invalidate(cx);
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
                        page.reload(cx);
                        page.state.invalidate(cx);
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

    fn confirm_delete_source(
        &mut self,
        source: &WebDavSource,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let id = source.id;
        let title = format!("删除「{}」？", source.name);
        let weak = cx.entity().downgrade();
        window.open_alert_dialog(cx, move |alert, _, _| {
            let weak = weak.clone();
            alert
                .confirm()
                .title(title.clone())
                .description("只会移除这个源；已添加到资源库的文件夹不受影响。")
                .ok_text("删除")
                .cancel_text("取消")
                .on_ok(move |_, _, cx| {
                    if let Some(page) = weak.upgrade() {
                        page.update(cx, |page, cx| page.delete_source(id, cx));
                    }
                    true
                })
        });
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
        let dirty = self.is_dirty(cx);
        let content = match self.section {
            Section::Network => self.render_network_card(colors, dirty, cx).into_any_element(),
            Section::Sources => self.render_sources_card(colors, cx).into_any_element(),
            Section::Appearance => self.render_appearance_card(cx).into_any_element(),
            Section::About => self.render_about_card(cx).into_any_element(),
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
                            .max_w(px(980.0))
                            .px_10()
                            .pt(px(32.0))
                            .pb(px(40.0))
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap_1()
                                    .child(
                                        div()
                                            .headline_medium()
                                            .text_color(colors.foreground)
                                            .child("设置"),
                                    )
                                    .child(
                                        div()
                                            .body_medium()
                                            .text_color(colors.muted_foreground)
                                            .child("配置网络代理、影片信息源、WebDAV 源与外观"),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_start()
                                    .gap_6()
                                    .w_full()
                                    .child(self.render_section_nav(cx))
                                    .child(div().flex_1().min_w(px(0.0)).child(content)),
                            ),
                    ),
            )
            .child(vertical_scrollbar(&self.scroll))
    }
}

impl SettingsPage {
    /// 左侧分组导航：图标 + 名称 + 右侧配置状态圆点。
    fn render_section_nav(&self, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.theme().colors;
        let tokens = theme::tokens();
        let items = [
            (
                Section::Network,
                "网络与搜刮",
                IconName::Globe,
                Some(self.scrape.is_enabled()),
            ),
            (
                Section::Sources,
                "WebDAV 源",
                IconName::Cloud,
                Some(!self.sources.is_empty()),
            ),
            (Section::Appearance, "外观", IconName::Palette, None),
            (Section::About, "关于", IconName::Info, None),
        ];

        let mut list = div().flex().flex_col().gap_1().w(px(200.0)).flex_none();
        for (section, label, icon, configured) in items {
            let active = self.section == section;
            let (background, foreground) = if active {
                (colors.secondary, colors.secondary_foreground)
            } else {
                (colors.background, colors.muted_foreground)
            };
            let hover = theme::state_layer(background, foreground, theme::state::HOVER);
            list = list.child(
                div()
                    .id(format!("settings-nav-{label}"))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_3()
                    .h(px(48.0))
                    .pl(px(16.0))
                    .pr(px(16.0))
                    .rounded_full()
                    .bg(background)
                    .cursor_pointer()
                    .text_color(foreground)
                    .hover(move |this| this.bg(hover))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.section = section;
                        cx.notify();
                    }))
                    .child(Icon::new(icon).size(px(20.0)).text_color(foreground))
                    .child(div().label_large().flex_1().child(label))
                    .children(configured.map(|ok| {
                        div()
                            .w(px(6.0))
                            .h(px(6.0))
                            .rounded_full()
                            .bg(if ok {
                                colors.success
                            } else {
                                tokens.outline_variant
                            })
                    })),
            );
        }
        list.into_any_element()
    }

    /// 「外观」：明暗模式 + 动态配色种子色。改动立即生效并写回设置表。
    fn render_appearance_card(&self, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.theme().colors;
        let tokens = theme::tokens();
        let appearance = self.state.appearance.read(cx);
        let mode = appearance.mode();
        let seed = appearance.seed();

        let mode_button = |label: &'static str, target: theme::Mode, icon: IconName| {
            let selected = mode == target;
            let appearance = self.state.appearance.clone();
            let (background, foreground) = if selected {
                (colors.secondary, colors.secondary_foreground)
            } else {
                (colors.background, colors.muted_foreground)
            };
            let hover = theme::state_layer(background, foreground, theme::state::HOVER);
            div()
                .id(format!("appearance-mode-{label}"))
                .flex()
                .flex_row()
                .items_center()
                .justify_center()
                .gap_2()
                .h(px(40.0))
                .flex_1()
                .rounded_full()
                .border_1()
                .border_color(if selected {
                    colors.secondary
                } else {
                    tokens.outline
                })
                .bg(background)
                .text_color(foreground)
                .cursor_pointer()
                .hover(move |this| this.bg(hover))
                .on_click(move |_, _, cx| {
                    appearance.update(cx, |appearance, cx| appearance.set_mode(target, cx));
                })
                .child(Icon::new(icon).size(px(18.0)))
                .child(div().label_large().child(label))
                .into_any_element()
        };

        let mut swatches = div().flex().flex_row().flex_wrap().gap_3();
        for (label, value) in theme::SEED_PRESETS {
            let selected = seed == value;
            let appearance = self.state.appearance.clone();
            let swatch_color: gpui_kit::Hsla = gpui_kit::rgb(value).into();
            swatches = swatches.child(
                div()
                    .id(format!("appearance-seed-{label}"))
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap_1()
                    .cursor_pointer()
                    .on_click(move |_, _, cx| {
                        appearance.update(cx, |appearance, cx| appearance.set_seed(value, cx));
                    })
                    .child(
                        div()
                            .size(px(48.0))
                            .rounded_full()
                            .border_2()
                            .border_color(if selected {
                                colors.primary
                            } else {
                                tokens.outline_variant
                            })
                            .p(px(3.0))
                            .child(div().size_full().rounded_full().bg(swatch_color)),
                    )
                    .child(
                        div()
                            .label_medium()
                            .text_color(if selected {
                                colors.primary
                            } else {
                                colors.muted_foreground
                            })
                            .child(label),
                    ),
            );
        }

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
            .child(Self::card_header(
                IconName::Palette,
                "外观",
                "Material 3 动态配色：换一个种子色，整套界面颜色随之重算",
                None,
                colors,
            ))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .title_small()
                            .text_color(colors.foreground)
                            .child("明暗模式"),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .gap_3()
                            .child(mode_button("浅色", theme::Mode::Light, IconName::Sun))
                            .child(mode_button("深色", theme::Mode::Dark, IconName::Moon)),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(
                        div()
                            .title_small()
                            .text_color(colors.foreground)
                            .child("主题色"),
                    )
                    .child(swatches)
                    .child(
                        div()
                            .body_small()
                            .text_color(colors.muted_foreground)
                            .child(format!("当前种子色 #{seed:06X}")),
                    ),
            )
            .into_any_element()
    }

    /// 「关于」：应用版本与运行环境信息。
    fn render_about_card(&self, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.theme().colors;
        let tokens = theme::tokens();
        let os = match std::env::consts::OS {
            "windows" => "Windows",
            "macos" => "macOS",
            "linux" => "Linux",
            other => other,
        };
        let arch = match std::env::consts::ARCH {
            "x86_64" => "x86_64",
            "aarch64" => "ARM64",
            other => other,
        };
        let profile = if cfg!(debug_assertions) {
            "Debug"
        } else {
            "Release"
        };
        let platform = format!("{os} · {arch} · {profile}");

        let info_row = |label: &'static str, value: String, last: bool| {
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap_4()
                .w_full()
                .py(px(12.0))
                .when(!last, |this| {
                    this.border_b_1().border_color(colors.border)
                })
                .child(
                    div()
                        .body_medium()
                        .text_color(colors.muted_foreground)
                        .child(label),
                )
                .child(
                    div()
                        .label_large()
                        .text_color(colors.foreground)
                        .child(value),
                )
        };

        let version_card = div()
            .flex()
            .flex_col()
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
                    .gap_4()
                    .child(
                        div()
                            .size(px(64.0))
                            .flex_none()
                            .rounded_xl()
                            .overflow_hidden()
                            .child(img("assets/icon.png").size_full()),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        div()
                                            .title_large()
                                            .text_color(colors.foreground)
                                            .child("Mona"),
                                    )
                                    .child(
                                        div()
                                            .px(px(10.0))
                                            .py(px(2.0))
                                            .rounded_full()
                                            .bg(tokens.secondary_container)
                                            .text_color(tokens.on_secondary_container)
                                            .label_medium()
                                            .child(format!("v{APP_VERSION}")),
                                    )
                                    .child(
                                        div()
                                            .px(px(10.0))
                                            .py(px(2.0))
                                            .rounded_full()
                                            .bg(tokens.tertiary_container)
                                            .text_color(tokens.on_tertiary_container)
                                            .label_medium()
                                            .child("开发迭代中"),
                                    ),
                            )
                            .child(
                                div()
                                    .body_medium()
                                    .text_color(colors.muted_foreground)
                                    .child("个人媒体库管理器 · 本地与 WebDAV · TMDB / Bangumi 搜刮"),
                            ),
                    ),
            )
            .child(
                div()
                    .mt(px(20.0))
                    .flex()
                    .flex_col()
                    .border_t_1()
                    .border_color(colors.border)
                    .child(info_row("应用版本", APP_VERSION.to_owned(), false))
                    .child(info_row("运行环境", platform.clone(), false))
                    .child(info_row(
                        "数据来源",
                        "TMDB · Bangumi".to_owned(),
                        false,
                    ))
                    .child(info_row("界面与图标", "Material Design 3 · Lucide".to_owned(), true))
            );

        version_card.into_any_element()
    }

    /// 「网络与搜刮」：代理与令牌两张字段组，共用一个保存按钮。
    fn render_network_card(
        &self,
        colors: ThemeColor,
        dirty: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let token = self.token_input.as_ref().map(|input| {
            Input::new(input)
                .mask_toggle()
                .content_type(gpui_kit::component::input::InputContentType::Password)
        });
        let proxy = self.proxy_input.as_ref().map(|input| Input::new(input));

        let field = |label: &'static str, hint: &'static str, input: Option<Input>| {
            div()
                .flex()
                .flex_col()
                .gap_2()
                .child(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(colors.foreground)
                        .child(label),
                )
                .children(input)
                .child(
                    div()
                        .text_xs()
                        .text_color(colors.muted_foreground)
                        .child(hint),
                )
        };
        let divider = || div().w_full().h(px(1.0)).bg(colors.border);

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
            .child(Self::card_header(
                IconName::Globe,
                "网络与搜刮",
                "代理与 TMDB 令牌；修改后保存才会生效",
                Some(self.scrape.is_enabled()),
                colors,
            ))
            .child(field(
                "HTTP 代理",
                "可选，例如 http://127.0.0.1:7890；TMDB 与 Bangumi 的请求都会使用它",
                proxy,
            ))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .flex_wrap()
                    .gap_3()
                    .child(
                        Button::new("test-bangumi")
                            .secondary()
                            .icon(IconName::PlugZap)
                            .label("测试 Bangumi 连接")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.test_bangumi(cx);
                            })),
                    )
                    .children(self.bangumi_ping.as_ref().map(Self::ping_chip)),
            )
            .child(divider())
            .child(field(
                "TMDB API 读取访问令牌",
                "在 themoviedb.org 的「设置 → API」中获取；默认隐藏，点右侧眼睛可查看",
                token,
            ))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .flex_wrap()
                    .gap_3()
                    .child(
                        Button::new("test-scrape")
                            .secondary()
                            .icon(IconName::PlugZap)
                            .label("测试 TMDB 连接")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.test_connection(cx);
                            })),
                    )
                    .children(self.ping.as_ref().map(Self::ping_chip)),
            )
            .child(divider())
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_3()
                    .child(
                        Button::new("save-settings")
                            .primary()
                            .icon(IconName::Save)
                            .label("保存设置")
                            .disabled(!dirty)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.read_and_save_settings(cx);
                            })),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(if dirty {
                                colors.primary
                            } else {
                                colors.muted_foreground
                            })
                            .child(if dirty { "有未保存的修改" } else { "所有修改已保存" }),
                    ),
            )
            .into_any_element()
    }

    /// 「WebDAV 源」：排布与资源库一致——卡片头 + 分隔行 + 统计列 + 更多菜单。
    fn render_sources_card(&self, colors: ThemeColor, cx: &mut Context<Self>) -> AnyElement {
        let header = div()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap_4()
            .px_6()
            .py_5()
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
                            .size(px(24.0))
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
                                    .text_color(colors.foreground)
                                    .child("WebDAV 源"),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(colors.muted_foreground)
                                    .truncate()
                                    .child("配置 NAS / AList 等服务器，供资源库添加文件夹时选择"),
                            ),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_3()
                    .flex_shrink_0()
                    .child(
                        div()
                            .text_sm()
                            .text_color(colors.muted_foreground)
                            .child(format!("{} 个源", self.sources.len())),
                    )
                    .child(
                        Button::new("add-webdav-source")
                            .secondary()
                            .icon(IconName::Plus)
                            .label("添加源")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.open_source_dialog(window, cx);
                            })),
                    ),
            );

        let mut card = div()
            .flex()
            .flex_col()
            .w_full()
            .rounded_xl()
            .border_1()
            .border_color(colors.border)
            .bg(colors.background)
            .overflow_hidden()
            .child(header);

        if self.sources.is_empty() {
            card = card.child(
                div()
                    .flex()
                    .items_center()
                    .justify_center()
                    .w_full()
                    .px_6()
                    .py_6()
                    .border_t_1()
                    .border_color(colors.border)
                    .child(
                        div()
                            .text_sm()
                            .text_color(colors.muted_foreground)
                            .child("还没有 WebDAV 源，点击右上角「添加源」"),
                    ),
            );
        } else {
            let mut rows = div().flex().flex_col().w_full();
            for source in &self.sources {
                rows = rows.child(self.render_source_row(source, colors, cx));
            }
            card = card.child(rows);
        }

        card.into_any_element()
    }

    fn render_source_row(
        &self,
        source: &WebDavSource,
        colors: ThemeColor,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = source.id;
        let dirs = self.source_dirs.get(&id).copied().unwrap_or(0);
        let account = source
            .username
            .clone()
            .filter(|name| !name.trim().is_empty())
            .unwrap_or_else(|| "匿名".to_owned());
        let source_for_edit = source.clone();
        let source_for_delete = source.clone();
        let weak = cx.entity().downgrade();

        let menu = Button::new(format!("source-menu-{id}"))
            .ghost()
            .icon(IconName::Ellipsis)
            .dropdown_menu(move |menu, _window, _cx| {
                let edit_page = weak.clone();
                let delete_page = weak.clone();
                let source_for_edit = source_for_edit.clone();
                let source_for_delete = source_for_delete.clone();
                menu.min_w(px(176.0))
                    .item(PopupMenuItem::new("编辑").icon(IconName::Pencil).on_click(
                        move |_, window, cx| {
                            if let Some(page) = edit_page.upgrade() {
                                page.update(cx, |page, cx| {
                                    page.open_edit_source_dialog(&source_for_edit, window, cx);
                                });
                            }
                        },
                    ))
                    .separator()
                    .item(PopupMenuItem::new("删除").icon(IconName::Trash).on_click(
                        move |_, window, cx| {
                            if let Some(page) = delete_page.upgrade() {
                                page.update(cx, |page, cx| {
                                    page.confirm_delete_source(&source_for_delete, window, cx);
                                });
                            }
                        },
                    ))
            });

        let stat = |label: &'static str, value: String| {
            div()
                .w(px(72.0))
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .text_xs()
                        .text_color(colors.muted_foreground)
                        .child(label),
                )
                .child(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(colors.foreground)
                        .truncate()
                        .child(value),
                )
        };

        div()
            .flex()
            .flex_row()
            .items_center()
            .gap_4()
            .w_full()
            .px_6()
            .py_4()
            .border_t_1()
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
                        div()
                            .w(px(36.0))
                            .h(px(36.0))
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(
                                Icon::new(IconName::Server)
                                    .size(px(20.0))
                                    .text_color(colors.primary),
                            ),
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
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(colors.foreground)
                                    .truncate()
                                    .child(source.name.clone()),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(colors.muted_foreground)
                                    .truncate()
                                    .child(source.url.clone()),
                            ),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_5()
                    .flex_shrink_0()
                    .child(stat("媒体目录", dirs.to_string()))
                    .child(stat("账号", account))
                    .child(menu),
            )
            .into_any_element()
    }

    /// 卡片标题行：奶油底图标 + 标题/说明 + 右侧状态徽标。
    fn card_header(
        icon: IconName,
        title: &'static str,
        subtitle: &'static str,
        configured: Option<bool>,
        colors: ThemeColor,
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
                    .flex_1()
                    .min_w(px(0.0))
                    .child(
                        div()
                            .w(px(40.0))
                            .h(px(40.0))
                            .flex_shrink_0()
                            .rounded_xl()
                            .bg(colors.secondary)
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(
                                Icon::new(icon)
                                    .size(px(20.0))
                                    .text_color(colors.primary),
                            ),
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
                                    .text_color(colors.foreground)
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
            .children(configured.map(Self::status_chip))
    }

    fn status_chip(configured: bool) -> AnyElement {
        let tokens = theme::tokens();
        let (text, fg, bg) = if configured {
            (
                "已配置",
                tokens.on_success_container,
                tokens.success_container,
            )
        } else {
            (
                "未配置",
                tokens.on_surface_variant,
                tokens.surface_container_highest,
            )
        };
        div()
            .px(px(10.0))
            .py(px(4.0))
            .rounded_full()
            .bg(bg)
            .text_xs()
            .text_color(fg)
            .child(text)
            .into_any_element()
    }

    /// 连接测试结果：圆角胶囊 + 状态图标，不再是一行裸文字。
    fn ping_chip(ping: &Ping) -> AnyElement {
        let tokens = theme::tokens();
        let (icon, fg, bg) = match ping.kind {
            PingKind::Loading => (
                IconName::LoaderCircle,
                tokens.on_surface_variant,
                tokens.surface_container_highest,
            ),
            PingKind::Ok => (
                IconName::CircleCheck,
                tokens.on_success_container,
                tokens.success_container,
            ),
            PingKind::Failed => (
                IconName::CircleAlert,
                tokens.on_error_container,
                tokens.error_container,
            ),
            PingKind::Info => (
                IconName::CircleAlert,
                tokens.on_surface_variant,
                tokens.surface_container_highest,
            ),
        };
        div()
            .flex()
            .flex_row()
            .items_center()
            .gap_1p5()
            .px(px(10.0))
            .py(px(5.0))
            .rounded_full()
            .bg(bg)
            .child(Icon::new(icon).size(px(14.0)).text_color(fg))
            .child(
                div()
                    .text_xs()
                    .text_color(fg)
                    .child(ping.message.clone()),
            )
            .into_any_element()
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
                            .secondary()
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
