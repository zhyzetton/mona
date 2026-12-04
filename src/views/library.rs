use std::collections::HashMap;
use std::path::Path;

use gpui_kit::StyledImage;
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::dialog::DialogFooter;
use gpui_kit::component::menu::{DropdownMenu, PopupMenuItem};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::progress::Progress;
use gpui_kit::component::{ActiveTheme, Disableable, Icon, ThemeColor, WindowExt};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::{
    AnyElement, App, Context, FontWeight, InteractiveElement, IntoElement, ParentElement,
    PathPromptOptions, Render, ScrollHandle, StatefulInteractiveElement, Styled, Task, Window, div,
    px,
};
use tokio::sync::mpsc;

use crate::models::{Library, WebDavSource};
use crate::repository::{libraries, media, sources};
use crate::scan::{ScanEvent, ScanSummary, Scanner};
use crate::state::AppState;
use crate::storage::StorageBackend;
use crate::storage::webdav::WebDavStorage;
use crate::views::widgets::vertical_scrollbar;
use gpui_kit::AppContext;
use gpui_kit::Entity;
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::switch::Switch;

#[derive(Default)]
struct ScanUi {
    stage: &'static str,
    done: usize,
    total: usize,
    current: String,
    warnings: Vec<String>,
    failures: usize,
}

/// WebDAV 目录树节点。子目录按需加载，展开时才请求。
#[derive(Clone)]
struct BrowseNode {
    name: String,
    url: String,
    expanded: bool,
    loading: bool,
    error: Option<String>,
    /// `None` 表示还没加载过子目录。
    children: Option<Vec<BrowseNode>>,
}

/// 正在浏览的 WebDAV 源目录树。
struct BrowseState {
    source: WebDavSource,
    root: BrowseNode,
    /// 已勾选的目录 URL。
    selected: std::collections::HashSet<String>,
}

fn find_node<'a>(node: &'a mut BrowseNode, url: &str) -> Option<&'a mut BrowseNode> {
    if node.url.trim_end_matches('/') == url.trim_end_matches('/') {
        return Some(node);
    }
    if let Some(children) = node.children.as_mut() {
        for child in children.iter_mut() {
            if let Some(found) = find_node(child, url) {
                return Some(found);
            }
        }
    }
    None
}

/// 待弹出的通知。异步任务里拿不到 window，先记下来，下一次渲染时弹出。
#[derive(Clone, Copy, PartialEq, Eq)]
enum ToastKind {
    Success,
    Warning,
    Error,
}

pub struct LibraryPage {
    state: AppState,
    scroll: ScrollHandle,
    libraries: Vec<Library>,
    counts: HashMap<i64, i64>,
    folder_counts: HashMap<i64, i64>,
    summaries: HashMap<i64, ScanSummary>,
    scanning: HashMap<i64, ScanUi>,
    /// 最近一次扫描失败/连接失败的资源库，用于卡片状态标识。
    scan_failed: std::collections::HashSet<i64>,
    confirm_delete: Option<i64>,
    /// 展开的 WebDAV 源分组。
    expanded_sources: std::collections::HashSet<i64>,
    /// 本地资源库分组是否展开。
    local_expanded: bool,
    /// 已登记的 WebDAV 源。
    sources: Vec<WebDavSource>,
    /// 正在浏览的源目录。
    browsing: Option<BrowseState>,
    /// 新源保存成功后，在下一次渲染时打开目录选择弹窗。
    pending_browser: Option<WebDavSource>,
    /// 待弹出的通知条，渲染时取出并显示。
    pending_toasts: Vec<(ToastKind, String)>,
    load_task: Option<Task<()>>,
    action_task: Option<Task<()>>,
    background_tasks: Vec<Task<()>>,
}

impl LibraryPage {
    pub fn new(cx: &mut Context<Self>, state: AppState) -> Self {
        let mut page = Self {
            state,
            scroll: ScrollHandle::new(),
            libraries: Vec::new(),
            counts: HashMap::new(),
            folder_counts: HashMap::new(),
            summaries: HashMap::new(),
            scanning: HashMap::new(),
            scan_failed: std::collections::HashSet::new(),
            confirm_delete: None,
            expanded_sources: std::collections::HashSet::new(),
            local_expanded: true,
            sources: Vec::new(),
            browsing: None,
            pending_browser: None,
            pending_toasts: Vec::new(),
            load_task: None,
            action_task: None,
            background_tasks: Vec::new(),
        };
        page.reload(cx);
        page
    }

    /// 外部数据变更时只刷新统计数字。
    pub fn reload_counts(&mut self, cx: &mut Context<Self>) {
        let pool = self.state.pool.clone();
        let rt = self.state.rt.clone();
        let task = cx.spawn(async move |this, cx| {
            let result = rt
                .spawn(async move { media::video_counts_by_library(&pool).await })
                .await;
            let _ = this.update(cx, |page, cx| {
                if let Ok(Ok(counts)) = result {
                    page.counts = counts.into_iter().collect();
                    cx.notify();
                }
            });
        });
        self.background_tasks.push(task);
    }

    pub fn reload(&mut self, cx: &mut Context<Self>) {
        let pool = self.state.pool.clone();
        let rt = self.state.rt.clone();

        self.load_task = Some(cx.spawn(async move |this, cx| {
            let result = rt
                .spawn(async move {
                    let list = libraries::list(&pool).await?;
                    let counts: HashMap<i64, i64> = media::video_counts_by_library(&pool)
                        .await?
                        .into_iter()
                        .collect();
                    let folders: HashMap<i64, i64> = media::folder_counts_by_library(&pool)
                        .await?
                        .into_iter()
                        .collect();
                    let sources = sources::list(&pool).await?;
                    Ok::<_, sqlx::Error>((list, counts, folders, sources))
                })
                .await;

            let _ = this.update(cx, |page, cx| {
                match result {
                    Ok(Ok((list, counts, folders, sources))) => {
                        page.libraries = list;
                        page.counts = counts;
                        page.folder_counts = folders;
                        page.sources = sources;
                    }
                    Ok(Err(err)) => {
                        page.queue_toast(ToastKind::Error, format!("读取资源库失败: {err}"), cx);
                    }
                    Err(err) => {
                        page.queue_toast(ToastKind::Error, format!("任务失败: {err}"), cx);
                    }
                }
                cx.notify();
            });
        }));
    }

    /// 记录一条待弹出的通知，渲染时显示在右上角。
    fn queue_toast(&mut self, kind: ToastKind, message: impl Into<String>, cx: &mut Context<Self>) {
        self.pending_toasts.push((kind, message.into()));
        cx.notify();
    }

    /// 用弹窗确认后的名称与路径创建本地资源库。
    fn create_local_library(&mut self, name: String, path: String, cx: &mut Context<Self>) {
        let pool = self.state.pool.clone();
        let rt = self.state.rt.clone();
        self.action_task = Some(cx.spawn(async move |this, cx| {
            let result = rt
                .spawn(async move { libraries::create_local(&pool, &name, &path).await })
                .await;
            let _ = this.update(cx, |page, cx| {
                match result {
                    Ok(Ok(_)) => {
                        page.queue_toast(ToastKind::Success, "已添加本地资源库", cx);
                        page.reload(cx);
                        page.state.invalidate(cx);
                    }
                    Ok(Err(err)) => {
                        page.queue_toast(ToastKind::Error, format!("创建资源库失败: {err}"), cx);
                    }
                    Err(err) => {
                        page.queue_toast(ToastKind::Error, format!("任务失败: {err}"), cx);
                    }
                }
                cx.notify();
            });
        }));
    }

    /// 「添加资源库」入口：选择本地文件夹或 WebDAV。
    fn open_add_choice(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let weak = cx.entity().downgrade();
        window.open_dialog(cx, move |dialog, _, cx| {
            let colors = cx.theme().colors;
            let local = weak.clone();
            let webdav = weak.clone();
            dialog.title("添加资源库").w(px(460.0)).child(
                div()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .p_1()
                    .child(
                        Button::new("choose-local")
                            .outline()
                            .icon(IconName::FolderPlus)
                            .label("添加本地文件夹")
                            .on_click(move |_, window, cx| {
                                let Some(page) = local.upgrade() else {
                                    return;
                                };
                                window.close_dialog(cx);
                                page.update(cx, |page, cx| page.open_local_dialog(window, cx));
                            }),
                    )
                    .child(
                        Button::new("choose-webdav")
                            .outline()
                            .icon(IconName::Cloud)
                            .label("添加 WebDAV 源")
                            .on_click(move |_, window, cx| {
                                let Some(page) = webdav.upgrade() else {
                                    return;
                                };
                                window.close_dialog(cx);
                                page.update(cx, |page, cx| page.open_source_dialog(window, cx));
                            }),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(colors.muted_foreground)
                            .child("本地文件夹适合本机影片；WebDAV 适合 NAS、AList 等服务器。"),
                    ),
            )
        });
    }

    /// 本地文件夹添加弹窗：选目录、确认名称。
    fn open_local_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let form = cx.new(|cx| LocalDialog::new(window, cx));
        let weak = cx.entity().downgrade();
        window.open_dialog(cx, move |dialog, _, cx| {
            let weak = weak.clone();
            let form_for_body = form.clone();
            let form_for_ok = form.clone();
            let body = form_for_body.read(cx).render_fields(&form_for_body, cx);
            let has_path = form.read(cx).path.is_some();
            dialog
                .title("添加本地文件夹")
                .w(px(460.0))
                .child(body)
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("local-cancel")
                                .outline()
                                .label("取消")
                                .on_click(|_, window, cx| window.close_dialog(cx)),
                        )
                        .child(
                            Button::new("local-add")
                                .primary()
                                .label("添加资源库")
                                .disabled(!has_path)
                                .on_click(move |_, window, cx| {
                                    let (name, path) = {
                                        let form = form_for_ok.read(cx);
                                        (form.name_value(cx), form.path.clone())
                                    };
                                    let Some(path) = path else {
                                        return;
                                    };
                                    let Some(page) = weak.upgrade() else {
                                        return;
                                    };
                                    window.close_dialog(cx);
                                    page.update(cx, |page, cx| {
                                        page.create_local_library(name, path, cx);
                                    });
                                }),
                        ),
                )
        });
    }

    /// 把弹窗里填好的源保存入库，成功后直接进入它的目录浏览器。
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
        let source_name = name.clone();
        let source_url = url.clone();
        let source_user = user.clone();
        let source_password = password.clone();
        self.action_task = Some(cx.spawn(async move |this, cx| {
            let result = rt
                .spawn(async move { sources::create(&pool, &name, &url, &user, &password).await })
                .await;
            let _ = this.update(cx, |page, cx| {
                match result {
                    Ok(Ok(id)) => {
                        page.queue_toast(ToastKind::Success, "WebDAV 源已添加", cx);
                        page.expanded_sources.insert(id);
                        page.pending_browser = Some(WebDavSource {
                            id,
                            name: source_name,
                            url: source_url,
                            username: Some(source_user).filter(|value| !value.is_empty()),
                            password: Some(source_password).filter(|value| !value.is_empty()),
                            created_at: 0,
                        });
                        page.reload(cx);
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
                        // 正在浏览被删的源时关闭浏览器。
                        if page.browsing.as_ref().is_some_and(|b| b.source.id == id) {
                            page.browsing = None;
                        }
                        page.queue_toast(ToastKind::Success, "WebDAV 源已删除", cx);
                        page.reload(cx);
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

    /// 打开目录选择弹窗，从源根目录开始按需展开。
    fn open_browser(&mut self, source: WebDavSource, window: &mut Window, cx: &mut Context<Self>) {
        let root = source.url.trim_end_matches('/').to_owned();
        let source_name = source.name.clone();
        self.browsing = Some(BrowseState {
            source,
            root: BrowseNode {
                name: source_name,
                url: root.clone(),
                expanded: true,
                loading: true,
                error: None,
                children: None,
            },
            selected: std::collections::HashSet::new(),
        });
        self.load_children(&root, cx);

        let weak_page = cx.entity().downgrade();
        window.open_dialog(cx, move |dialog, _window, cx| {
            let weak_page = weak_page.clone();
            let page_state = weak_page.upgrade();
            let (body, selected, current_source) = match &page_state {
                Some(page) => {
                    let (body, selected, name) = page.update(cx, |page, cx| {
                        let body = page.render_browser(cx);
                        let name = page
                            .browsing
                            .as_ref()
                            .map(|browse| browse.source.name.clone())
                            .unwrap_or_default();
                        let selected = page
                            .browsing
                            .as_ref()
                            .map(|browse| browse.selected.len())
                            .unwrap_or(0);
                        (body, selected, name)
                    });
                    (body, selected, name)
                }
                None => (
                    div().child("源已不可用").into_any_element(),
                    0,
                    String::new(),
                ),
            };

            let Some(page) = page_state else {
                return dialog.title("选择资源库文件夹").child(body);
            };
            let add_page = page.clone();
            let cancel_page = page.clone();
            dialog
                .title(if current_source.is_empty() {
                    "选择资源库文件夹".to_owned()
                } else {
                    format!("选择资源库文件夹 · {current_source}")
                })
                .w(px(760.0))
                .child(body)
                .footer(
                    DialogFooter::new()
                        .child(
                            div()
                                .text_sm()
                                .text_color(cx.theme().colors.muted_foreground)
                                .child(format!("已选择 {selected} 个文件夹")),
                        )
                        .child(
                            Button::new("browser-cancel")
                                .outline()
                                .label("取消")
                                .on_click(move |_, window, cx| {
                                    cancel_page.update(cx, |page, _| page.browsing = None);
                                    window.close_dialog(cx);
                                }),
                        )
                        .child(
                            Button::new("browser-add")
                                .primary()
                                .icon(IconName::Plus)
                                .label("添加到资源库")
                                .disabled(selected == 0)
                                .on_click(move |_, window, cx| {
                                    add_page.update(cx, |page, cx| {
                                        page.add_selected_libraries(cx);
                                        page.browsing = None;
                                    });
                                    window.close_dialog(cx);
                                }),
                        ),
                )
        });
    }

    /// 展开/收起节点；首次展开时请求子目录。
    fn toggle_expand(&mut self, url: &str, cx: &mut Context<Self>) {
        let Some(browse) = self.browsing.as_mut() else {
            return;
        };
        let mut need_load = false;
        if let Some(node) = find_node(&mut browse.root, url) {
            if node.children.is_none() && !node.loading {
                node.loading = true;
                need_load = true;
            }
            node.expanded = !node.expanded;
        }
        if need_load {
            self.load_children(url, cx);
        } else {
            cx.notify();
        }
    }

    /// 列出某个目录的子目录（只保留目录，文件不展示）。
    fn load_children(&mut self, url: &str, cx: &mut Context<Self>) {
        let Some(browse) = self.browsing.as_ref() else {
            return;
        };
        let storage = WebDavStorage::new(
            browse.source.url.clone(),
            browse.source.username.clone(),
            browse.source.password.clone(),
        );
        let dir = url.to_owned();
        let dir_for_load = dir.clone();
        let rt = self.state.rt.clone();

        let task = cx.spawn(async move |this, cx| {
            let result = rt
                .spawn(async move { storage.list_dir(&dir_for_load).await })
                .await;
            let _ = this.update(cx, |page, cx| {
                let Some(browse) = page.browsing.as_mut() else {
                    return;
                };
                let Some(node) = find_node(&mut browse.root, &dir) else {
                    return;
                };
                node.loading = false;
                node.expanded = true;
                match result {
                    Ok(Ok(entries)) => {
                        let mut dirs: Vec<BrowseNode> = entries
                            .into_iter()
                            .filter(|entry| entry.is_dir)
                            .map(|entry| BrowseNode {
                                name: entry.name,
                                url: entry.path,
                                expanded: false,
                                loading: false,
                                error: None,
                                children: None,
                            })
                            .collect();
                        dirs.sort_by(|a, b| a.name.cmp(&b.name));
                        node.children = Some(dirs);
                        node.error = None;
                    }
                    Ok(Err(err)) => node.error = Some(err.to_string()),
                    Err(err) => node.error = Some(format!("任务失败: {err}")),
                }
                cx.notify();
            });
        });
        self.background_tasks.push(task);
    }

    /// 勾选/取消某个目录。
    fn toggle_selected(&mut self, url: &str, selected: bool, cx: &mut Context<Self>) {
        let Some(browse) = self.browsing.as_mut() else {
            return;
        };
        if selected {
            browse.selected.insert(url.to_owned());
        } else {
            browse.selected.remove(url);
        }
        cx.notify();
    }

    /// 把勾选的目录逐个添加为资源库。
    fn add_selected_libraries(&mut self, cx: &mut Context<Self>) {
        let Some(browse) = self.browsing.as_ref() else {
            return;
        };
        if browse.selected.is_empty() {
            self.queue_toast(ToastKind::Error, "请先勾选要添加的文件夹", cx);
            return;
        }

        let source = browse.source.clone();
        let targets: Vec<(String, String)> = browse
            .selected
            .iter()
            .map(|url| {
                let name = url
                    .trim_end_matches('/')
                    .rsplit('/')
                    .find(|segment| !segment.is_empty())
                    .map(|segment| segment.to_owned())
                    .unwrap_or_else(|| "WebDAV".to_owned());
                (name, url.trim_end_matches('/').to_owned())
            })
            .collect();

        let pool = self.state.pool.clone();
        let rt = self.state.rt.clone();
        self.action_task = Some(cx.spawn(async move |this, cx| {
            let result = rt
                .spawn(async move {
                    let mut added = 0usize;
                    for (name, url) in targets {
                        let user = source.username.clone().unwrap_or_default();
                        let password = source.password.clone().unwrap_or_default();
                        libraries::create_webdav(&pool, &name, &url, &user, &password).await?;
                        added += 1;
                    }
                    Ok::<_, sqlx::Error>(added)
                })
                .await;
            let _ = this.update(cx, |page, cx| {
                match result {
                    Ok(Ok(added)) => {
                        page.queue_toast(
                            ToastKind::Success,
                            format!("已添加 {added} 个资源库"),
                            cx,
                        );
                        page.reload(cx);
                        page.state.invalidate(cx);
                    }
                    Ok(Err(err)) => {
                        page.queue_toast(ToastKind::Error, format!("添加资源库失败: {err}"), cx);
                    }
                    Err(err) => {
                        page.queue_toast(ToastKind::Error, format!("任务失败: {err}"), cx);
                    }
                }
                cx.notify();
            });
        }));
    }

    /// 切换资源库的隐藏状态。
    fn toggle_hidden(&mut self, id: i64, hidden: bool, cx: &mut Context<Self>) {
        let pool = self.state.pool.clone();
        let rt = self.state.rt.clone();
        self.action_task = Some(cx.spawn(async move |this, cx| {
            let result = rt
                .spawn(async move { libraries::set_hidden(&pool, id, hidden).await })
                .await;
            let _ = this.update(cx, |page, cx| {
                match result {
                    Ok(Ok(())) => {
                        page.reload(cx);
                        // 隐藏状态影响首页/分类页，需要刷新。
                        page.state.invalidate(cx);
                    }
                    Ok(Err(err)) => {
                        page.queue_toast(ToastKind::Error, format!("更新失败: {err}"), cx);
                    }
                    Err(err) => {
                        page.queue_toast(ToastKind::Error, format!("任务失败: {err}"), cx);
                    }
                }
                cx.notify();
            });
        }));
    }

    /// 切换单个资源库的 TMDB 搜刮开关。
    fn toggle_scrape(&mut self, id: i64, scrape: bool, cx: &mut Context<Self>) {
        let pool = self.state.pool.clone();
        let rt = self.state.rt.clone();
        self.action_task = Some(cx.spawn(async move |this, cx| {
            let result = rt
                .spawn(async move { libraries::set_scrape(&pool, id, scrape).await })
                .await;
            let _ = this.update(cx, |page, cx| {
                match result {
                    Ok(Ok(())) => {
                        if let Some(library) = page.libraries.iter_mut().find(|l| l.id == id) {
                            library.scrape = scrape;
                        }
                    }
                    Ok(Err(err)) => {
                        page.queue_toast(ToastKind::Error, format!("更新失败: {err}"), cx);
                    }
                    Err(err) => {
                        page.queue_toast(ToastKind::Error, format!("任务失败: {err}"), cx);
                    }
                }
                cx.notify();
            });
        }));
    }

    fn delete_library(&mut self, id: i64, cx: &mut Context<Self>) {
        let pool = self.state.pool.clone();
        let rt = self.state.rt.clone();
        self.action_task = Some(cx.spawn(async move |this, cx| {
            let result = rt
                .spawn(async move { libraries::delete(&pool, id).await })
                .await;
            let _ = this.update(cx, |page, cx| {
                match result {
                    Ok(Ok(())) => {
                        page.confirm_delete = None;
                        page.summaries.remove(&id);
                        page.queue_toast(ToastKind::Success, "资源库已删除", cx);
                        page.reload(cx);
                        page.state.invalidate(cx);
                    }
                    Ok(Err(err)) => {
                        page.queue_toast(ToastKind::Error, format!("删除资源库失败: {err}"), cx);
                    }
                    Err(err) => {
                        page.queue_toast(ToastKind::Error, format!("任务失败: {err}"), cx);
                    }
                }
                cx.notify();
            });
        }));
    }

    fn start_scan(&mut self, library: Library, cx: &mut Context<Self>) {
        let library_id = library.id;
        if self.scanning.contains_key(&library_id) {
            return;
        }
        self.scanning.insert(library_id, ScanUi::default());

        let (events, mut receiver) = mpsc::unbounded_channel();
        let pool = self.state.pool.clone();
        self.state.rt.spawn(async move {
            Scanner::with_ffprobe(pool).run(&library, events).await;
        });

        let task = cx.spawn(async move |this, cx| {
            while let Some(event) = receiver.recv().await {
                let finished = matches!(event, ScanEvent::Finished(_) | ScanEvent::Failed(_));
                let _ = this.update(cx, |page, cx| {
                    page.apply_scan_event(library_id, event, cx);
                    cx.notify();
                });
                if finished {
                    break;
                }
            }

            let _ = this.update(cx, |page, cx| {
                if page.scanning.remove(&library_id).is_some() {
                    page.queue_toast(ToastKind::Error, "扫描意外结束", cx);
                }
            });
        });
        self.background_tasks.push(task);
    }

    fn apply_scan_event(&mut self, library_id: i64, event: ScanEvent, cx: &mut Context<Self>) {
        match event {
            ScanEvent::Scanning => {
                if let Some(scan) = self.scanning.get_mut(&library_id) {
                    scan.stage = "枚举目录";
                    scan.current = "正在查找视频文件…".to_owned();
                }
            }
            ScanEvent::Started { total } => {
                if let Some(scan) = self.scanning.get_mut(&library_id) {
                    scan.total = total;
                    scan.stage = "读取元数据";
                }
            }
            ScanEvent::Progress {
                stage,
                done,
                total,
                current,
            } => {
                if let Some(scan) = self.scanning.get_mut(&library_id) {
                    scan.stage = stage;
                    scan.done = done;
                    scan.total = total;
                    scan.current = current;
                }
            }
            ScanEvent::FileFailed { path, reason } => {
                if let Some(scan) = self.scanning.get_mut(&library_id) {
                    scan.failures += 1;
                    if scan.warnings.len() < 5 {
                        scan.warnings
                            .push(format!("{}: {reason}", short_name(&path)));
                    }
                }
            }
            ScanEvent::Warning(message) => {
                if let Some(scan) = self.scanning.get_mut(&library_id) {
                    if scan.warnings.len() < 20 {
                        scan.warnings.push(message);
                    }
                } else {
                    self.queue_toast(ToastKind::Warning, message, cx);
                }
            }
            ScanEvent::Finished(summary) => {
                self.scanning.remove(&library_id);
                self.summaries.insert(library_id, summary);
                self.scan_failed.remove(&library_id);
                self.refresh_count(library_id, cx);
                // 扫描结果影响首页/分类页，通知它们重新加载。
                self.state.invalidate(cx);
            }
            ScanEvent::Failed(message) => {
                self.scanning.remove(&library_id);
                self.scan_failed.insert(library_id);
                self.queue_toast(ToastKind::Error, format!("扫描失败: {message}"), cx);
            }
        }
    }

    fn refresh_count(&mut self, library_id: i64, cx: &mut Context<Self>) {
        let pool = self.state.pool.clone();
        let rt = self.state.rt.clone();
        let task = cx.spawn(async move |this, cx| {
            let result = rt
                .spawn(async move { media::count_videos_in_library(&pool, library_id).await })
                .await;
            let _ = this.update(cx, |page, cx| {
                if let Ok(Ok(count)) = result {
                    page.counts.insert(library_id, count);
                    cx.notify();
                }
            });
        });
        self.background_tasks.push(task);
    }

    fn asset_icon(name: &str) -> std::path::PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("assets")
            .join(name)
    }

    fn toggle_source_expanded(&mut self, id: i64, cx: &mut Context<Self>) {
        if !self.expanded_sources.remove(&id) {
            self.expanded_sources.insert(id);
        }
        cx.notify();
    }

    fn toggle_local_expanded(&mut self, cx: &mut Context<Self>) {
        self.local_expanded = !self.local_expanded;
        cx.notify();
    }

    fn render_scan_panel(
        &self,
        library_id: i64,
        colors: ThemeColor,
    ) -> Option<gpui_kit::AnyElement> {
        let scan = self.scanning.get(&library_id)?;
        let percent = if scan.total == 0 {
            0.0
        } else {
            (scan.done as f32 / scan.total as f32 * 100.0).min(100.0)
        };
        let stage = if scan.stage.is_empty() {
            "准备中"
        } else {
            scan.stage
        };
        let title = if scan.total == 0 {
            format!("{stage}…")
        } else {
            format!("{stage} {}/{}", scan.done, scan.total)
        };

        Some(
            div()
                .flex()
                .flex_col()
                .gap_2()
                .p_3()
                .w_full()
                .rounded_md()
                .border_1()
                .border_color(colors.border)
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .gap_3()
                        .child(div().text_sm().child(title))
                        .child(
                            div()
                                .text_xs()
                                .text_color(colors.muted_foreground)
                                .truncate()
                                .child(scan.current.clone()),
                        ),
                )
                .child(Progress::new("scan-progress").value(percent).w_full())
                .children(
                    scan.warnings
                        .iter()
                        .take(4)
                        .map(|warning| {
                            div()
                                .text_xs()
                                .text_color(colors.warning)
                                .child(warning.clone())
                        })
                        .collect::<Vec<_>>(),
                )
                .into_any_element(),
        )
    }

    /// 弹出二次确认后删除资源库。
    fn confirm_delete_library(
        &mut self,
        id: i64,
        name: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let weak = cx.entity().downgrade();
        let title = format!("删除「{name}」？");
        window.open_alert_dialog(cx, move |alert, _, _| {
            let weak = weak.clone();
            alert
                .confirm()
                .title(title.clone())
                .description("只会移除索引，不会删除磁盘或 WebDAV 上的原文件。")
                .ok_text("删除")
                .cancel_text("取消")
                .on_ok(move |_, _, cx| {
                    if let Some(page) = weak.upgrade() {
                        page.update(cx, |page, cx| page.delete_library(id, cx));
                    }
                    true
                })
        });
    }

    /// 重命名资源库。
    fn open_rename_dialog(
        &mut self,
        library: &Library,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let id = library.id;
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("资源库名称")
                .default_value(library.name.clone())
        });
        let weak = cx.entity().downgrade();
        window.open_dialog(cx, move |dialog, _, cx| {
            let weak = weak.clone();
            let colors = cx.theme().colors;
            let input_for_ok = input.clone();
            dialog
                .title("编辑资源库")
                .w(px(420.0))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .p_2()
                        .child(
                            div()
                                .text_sm()
                                .text_color(colors.muted_foreground)
                                .child("资源库名称"),
                        )
                        .child(Input::new(&input)),
                )
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("rename-cancel")
                                .outline()
                                .label("取消")
                                .on_click(|_, window, cx| window.close_dialog(cx)),
                        )
                        .child(Button::new("rename-save").primary().label("保存").on_click(
                            move |_, window, cx| {
                                let name =
                                    input_for_ok.read(cx).value().to_string().trim().to_owned();
                                if name.is_empty() {
                                    return;
                                }
                                let Some(page) = weak.upgrade() else {
                                    return;
                                };
                                window.close_dialog(cx);
                                page.update(cx, |page, cx| {
                                    page.rename_library(id, name, cx);
                                });
                            },
                        )),
                )
        });
    }

    fn rename_library(&mut self, id: i64, name: String, cx: &mut Context<Self>) {
        let pool = self.state.pool.clone();
        let rt = self.state.rt.clone();
        self.action_task = Some(cx.spawn(async move |this, cx| {
            let result = rt
                .spawn(async move { libraries::rename(&pool, id, &name).await })
                .await;
            let _ = this.update(cx, |page, cx| {
                match result {
                    Ok(Ok(())) => {
                        page.queue_toast(ToastKind::Success, "资源库已重命名", cx);
                        page.reload(cx);
                        page.state.invalidate(cx);
                    }
                    Ok(Err(err)) => {
                        page.queue_toast(ToastKind::Error, format!("重命名失败: {err}"), cx);
                    }
                    Err(err) => {
                        page.queue_toast(ToastKind::Error, format!("任务失败: {err}"), cx);
                    }
                }
                cx.notify();
            });
        }));
    }

    /// 资源来源说明与次级设置（WebDAV 源、TMDB）。
    fn render_library_row(
        &self,
        library: &Library,
        colors: ThemeColor,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = library.id;
        let count = self.counts.get(&id).copied().unwrap_or(0);
        let folders = self.folder_counts.get(&id).copied().unwrap_or(0);
        let is_scanning = self.scanning.contains_key(&id);
        let failed = self.scan_failed.contains(&id);
        let summary = self.summaries.get(&id);
        let hidden = library.hidden;

        let (status_text, status_color) = if is_scanning {
            ("扫描中", colors.info)
        } else if failed {
            ("连接失败", colors.danger)
        } else if hidden {
            ("已隐藏", colors.muted_foreground)
        } else {
            ("正常", colors.success)
        };

        let scan_info = match summary {
            Some(summary) => format!(
                "共 {} 个文件 · 新增 {} · 失败 {}",
                summary.total, summary.added, summary.failed
            ),
            None if is_scanning => "正在扫描…".to_owned(),
            None => "尚未扫描".to_owned(),
        };

        let menu_label = format!("library-menu-{id}");
        let library_for_scan = library.clone();
        let library_for_rename = library.clone();
        let library_name = library.name.clone();
        let weak = cx.entity().downgrade();

        let menu = Button::new(menu_label)
            .ghost()
            .icon(IconName::Ellipsis)
            .dropdown_menu(move |menu, _window, _cx| {
                let scan_page = weak.clone();
                let rename_page = weak.clone();
                let hide_page = weak.clone();
                let delete_page = weak.clone();
                let library_for_scan = library_for_scan.clone();
                let library_for_rename = library_for_rename.clone();
                let library_name = library_name.clone();
                menu.min_w(px(176.0))
                    .item(
                        PopupMenuItem::new("立即扫描")
                            .icon(IconName::RefreshCw)
                            .disabled(is_scanning)
                            .on_click(move |_, _, cx| {
                                if let Some(page) = scan_page.upgrade() {
                                    page.update(cx, |page, cx| {
                                        page.start_scan(library_for_scan.clone(), cx);
                                    });
                                }
                            }),
                    )
                    .item(PopupMenuItem::new("编辑").icon(IconName::Pencil).on_click(
                        move |_, window, cx| {
                            if let Some(page) = rename_page.upgrade() {
                                page.update(cx, |page, cx| {
                                    page.open_rename_dialog(&library_for_rename, window, cx);
                                });
                            }
                        },
                    ))
                    .item(
                        PopupMenuItem::new(if hidden { "显示" } else { "隐藏" })
                            .icon(if hidden {
                                IconName::Eye
                            } else {
                                IconName::EyeOff
                            })
                            .on_click(move |_, _, cx| {
                                if let Some(page) = hide_page.upgrade() {
                                    page.update(cx, |page, cx| {
                                        page.toggle_hidden(id, !hidden, cx);
                                    });
                                }
                            }),
                    )
                    .separator()
                    .item(PopupMenuItem::new("删除").icon(IconName::Trash).on_click(
                        move |_, window, cx| {
                            if let Some(page) = delete_page.upgrade() {
                                page.update(cx, |page, cx| {
                                    page.confirm_delete_library(id, &library_name, window, cx);
                                });
                            }
                        },
                    ))
            });

        div()
            .flex()
            .flex_col()
            .gap_4()
            .w_full()
            .p_5()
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
                                div()
                                    .w(px(52.0))
                                    .h(px(52.0))
                                    .flex_shrink_0()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded_lg()
                                    .bg(colors.secondary)
                                    .child(
                                        gpui_kit::img(Self::asset_icon("folder_icon.png"))
                                            .w(px(30.0))
                                            .h(px(30.0))
                                            .object_fit(gpui_kit::ObjectFit::Contain),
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
                                            .flex()
                                            .flex_row()
                                            .items_center()
                                            .gap_2()
                                            .child(
                                                div()
                                                    .text_base()
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(colors.foreground)
                                                    .child(library.name.clone()),
                                            )
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(colors.muted_foreground)
                                            .truncate()
                                            .child(library.path.clone()),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap_3()
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap_1p5()
                                    .child(
                                        div().w(px(6.0)).h(px(6.0)).rounded_full().bg(status_color),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(colors.muted_foreground)
                                            .child(status_text),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(colors.muted_foreground)
                                            .child("搜刮"),
                                    )
                                    .child(
                                        Switch::new(format!("scrape-{id}"))
                                            .checked(library.scrape)
                                            .on_click(cx.listener(
                                                move |this, checked: &bool, _, cx| {
                                                    this.toggle_scrape(id, *checked, cx);
                                                },
                                            )),
                                    ),
                            )
                            .child(menu),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_6()
                    .w_full()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(colors.muted_foreground)
                                    .child("视频"),
                            )
                            .child(
                                div()
                                    .text_base()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(colors.foreground)
                                    .child(count.to_string()),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(colors.muted_foreground)
                                    .child("文件夹"),
                            )
                            .child(
                                div()
                                    .text_base()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(colors.foreground)
                                    .child(folders.to_string()),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .min_w(px(0.0))
                            .flex_1()
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(colors.muted_foreground)
                                    .child("最近扫描"),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(colors.foreground)
                                    .truncate()
                                    .child(scan_info),
                            ),
                    ),
            )
            .children(self.render_scan_panel(id, colors))
            .into_any_element()
    }

    fn render_source_group(
        &self,
        source: &WebDavSource,
        colors: gpui_kit::component::ThemeColor,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = source.id;
        let root = source.url.trim_end_matches('/');
        let children: Vec<&Library> = self
            .libraries
            .iter()
            .filter(|library| {
                if library.storage_type != crate::models::StorageType::WebDav {
                    return false;
                }
                let path = library.path.trim_end_matches('/');
                path == root
                    || path
                        .strip_prefix(root)
                        .is_some_and(|rest| rest.starts_with('/'))
            })
            .collect();
        let child_count = children.len();
        let total_videos: i64 = children
            .iter()
            .map(|library| self.counts.get(&library.id).copied().unwrap_or(0))
            .sum();
        let expanded = self.expanded_sources.contains(&id);
        let source_for_open = source.clone();
        let source_for_empty = source.clone();

        let header_actions: Vec<AnyElement> = vec![
            Button::new(format!("browse-source-{id}"))
                .outline()
                .icon(IconName::FolderPlus)
                .label("选择文件夹")
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.open_browser(source_for_open.clone(), window, cx);
                }))
                .into_any_element(),
            Button::new(format!("source-menu-{id}"))
                .ghost()
                .icon(IconName::Ellipsis)
                .dropdown_menu({
                    let weak = cx.entity().downgrade();
                    let source = source.clone();
                    move |menu, _window, _cx| {
                        let edit_page = weak.clone();
                        let delete_page = weak.clone();
                        let source_for_edit = source.clone();
                        let source_id = source.id;
                        menu.min_w(px(168.0))
                            .item(
                                PopupMenuItem::new("编辑源")
                                    .icon(IconName::Pencil)
                                    .on_click(move |_, window, cx| {
                                        if let Some(page) = edit_page.upgrade() {
                                            page.update(cx, |page, cx| {
                                                page.open_edit_source_dialog(
                                                    &source_for_edit,
                                                    window,
                                                    cx,
                                                );
                                            });
                                        }
                                    }),
                            )
                            .item(PopupMenuItem::new("删除源").icon(IconName::Trash).on_click(
                                move |_, _, cx| {
                                    if let Some(page) = delete_page.upgrade() {
                                        page.update(cx, |page, cx| {
                                            page.delete_source(source_id, cx);
                                        });
                                    }
                                },
                            ))
                    }
                })
                .into_any_element(),
            Button::new(format!("source-expand-{id}"))
                .ghost()
                .icon(if expanded {
                    IconName::ChevronUp
                } else {
                    IconName::ChevronDown
                })
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.toggle_source_expanded(id, cx);
                }))
                .into_any_element(),
        ];

        let mut card = div()
            .flex()
            .flex_col()
            .gap_4()
            .w_full()
            .p_5()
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
                                div()
                                    .w(px(60.0))
                                    .h(px(60.0))
                                    .flex_shrink_0()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded_xl()
                                    .bg(colors.secondary)
                                    .child(
                                        gpui_kit::img(Self::asset_icon("webdav_cloud_icon.png"))
                                            .w(px(38.0))
                                            .h(px(38.0))
                                            .object_fit(gpui_kit::ObjectFit::Contain),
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
                            .gap_2()
                            .children(header_actions),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_4()
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap_1p5()
                            .child(
                                div()
                                    .px_2()
                                    .py_0p5()
                                    .rounded_full()
                                    .bg(colors.secondary)
                                    .text_xs()
                                    .text_color(colors.muted_foreground)
                                    .child(format!("{child_count} 个资源库")),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(colors.muted_foreground)
                                    .child(format!("{total_videos} 个视频")),
                            ),
                    )
                    .child(
                        Button::new(format!("source-expand-text-{id}"))
                            .text()
                            .label(if expanded { "收起" } else { "展开查看" })
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.toggle_source_expanded(id, cx);
                            })),
                    ),
            );

        if expanded {
            if children.is_empty() {
                card = card.child(
                    div()
                        .flex()
                        .flex_col()
                        .items_center()
                        .justify_center()
                        .gap_2()
                        .py_8()
                        .rounded_lg()
                        .bg(colors.secondary)
                        .child(
                            div()
                                .text_sm()
                                .text_color(colors.muted_foreground)
                                .child("这个源下还没有资源库"),
                        )
                        .child(
                            Button::new(format!("pick-folders-{id}"))
                                .primary()
                                .icon(IconName::FolderPlus)
                                .label("选择文件夹")
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.open_browser(source_for_empty.clone(), window, cx);
                                })),
                        ),
                );
            } else {
                card = card.child(
                    div().flex().flex_col().gap_3().w_full().children(
                        children
                            .iter()
                            .map(|library| self.render_library_row(library, colors, cx)),
                    ),
                );
            }
        }

        card.into_any_element()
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

    /// 惰性创建输入框（InputState 需要 window，无法在 new() 里建）。
    /// 添加 WebDAV 源：填写信息、测试连接，成功后进入目录选择。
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
                    Button::new("source-connect")
                        .primary()
                        .disabled(!test_ok)
                        .label("连接并选择文件夹")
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

    /// 递归渲染目录树的一层及其展开的子层。
    fn collect_browse_rows(
        &self,
        nodes: &[BrowseNode],
        depth: usize,
        existing: &std::collections::HashSet<String>,
        selected: &std::collections::HashSet<String>,
        colors: ThemeColor,
        cx: &mut Context<Self>,
        out: &mut Vec<AnyElement>,
    ) {
        for node in nodes {
            let url = node.url.clone();
            let normalized = url.trim_end_matches('/').to_owned();
            let already_added = existing.contains(&normalized);
            let checked = selected.contains(&url);
            let has_children = node.children.is_none()
                || node
                    .children
                    .as_ref()
                    .is_some_and(|items| !items.is_empty());
            let indent = px(16.0 + depth as f32 * 18.0);
            let toggle_url = url.clone();
            let check_url = url.clone();
            let name = node.name.clone();

            let row = div()
                .flex()
                .flex_row()
                .items_center()
                .gap_2()
                .pl(indent)
                .pr_4()
                .py_2()
                .rounded_md()
                .hover(|this| this.bg(colors.secondary_hover))
                .child(
                    Checkbox::new(format!("pick-{url}"))
                        .checked(checked || already_added)
                        .disabled(already_added)
                        .on_click(cx.listener(move |this, checked: &bool, _, cx| {
                            this.toggle_selected(&check_url, *checked, cx);
                        })),
                )
                .child(
                    div()
                        .id(format!("toggle-node-{url}"))
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap_2()
                        .flex_1()
                        .min_w(px(0.0))
                        .cursor_pointer()
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.toggle_expand(&toggle_url, cx);
                        }))
                        .child(if has_children {
                            Icon::new(if node.expanded {
                                IconName::ChevronDown
                            } else {
                                IconName::ChevronRight
                            })
                            .size(px(15.0))
                            .text_color(colors.muted_foreground)
                        } else {
                            Icon::new(IconName::Minus)
                                .size(px(15.0))
                                .text_color(colors.muted_foreground)
                        })
                        .child(Icon::new(IconName::Folder).size(px(18.0)).text_color(
                            if already_added {
                                colors.muted_foreground
                            } else {
                                colors.primary
                            },
                        ))
                        .child(
                            div()
                                .text_sm()
                                .text_color(colors.foreground)
                                .truncate()
                                .child(name),
                        )
                        .when(already_added, |this| {
                            this.child(
                                div()
                                    .px_2()
                                    .py_0p5()
                                    .rounded_full()
                                    .bg(colors.secondary)
                                    .text_xs()
                                    .text_color(colors.muted_foreground)
                                    .child("已添加"),
                            )
                        }),
                );
            out.push(row.into_any_element());

            if !node.expanded {
                continue;
            }
            if node.loading {
                out.push(
                    div()
                        .pl(indent + px(18.0))
                        .py_1()
                        .text_xs()
                        .text_color(colors.muted_foreground)
                        .child("正在读取…")
                        .into_any_element(),
                );
            } else if let Some(error) = &node.error {
                out.push(
                    div()
                        .pl(indent + px(18.0))
                        .py_1()
                        .text_xs()
                        .text_color(colors.danger)
                        .child(error.clone())
                        .into_any_element(),
                );
            } else if let Some(children) = &node.children {
                if children.is_empty() {
                    out.push(
                        div()
                            .pl(indent + px(18.0))
                            .py_1()
                            .text_xs()
                            .text_color(colors.muted_foreground)
                            .child("没有子文件夹")
                            .into_any_element(),
                    );
                } else {
                    self.collect_browse_rows(
                        children,
                        depth + 1,
                        existing,
                        selected,
                        colors,
                        cx,
                        out,
                    );
                }
            }
        }
    }

    /// 目录树主体：复选框、展开/收起、多选。
    fn render_browser(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.theme().colors;
        let Some(browse) = self.browsing.as_ref() else {
            return div().into_any_element();
        };

        let existing: std::collections::HashSet<String> = self
            .libraries
            .iter()
            .map(|library| library.path.trim_end_matches('/').to_owned())
            .collect();

        let root = &browse.root;
        let root_added = existing.contains(root.url.trim_end_matches('/'));
        let root_checked = browse.selected.contains(&root.url);
        let root_url = root.url.clone();
        let root_name = root.name.clone();

        let mut body = div().flex().flex_col().gap_2().child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap_3()
                .px_3()
                .py_2()
                .rounded_md()
                .bg(colors.secondary)
                .child(
                    Checkbox::new("pick-root")
                        .checked(root_checked || root_added)
                        .disabled(root_added)
                        .on_click(cx.listener(move |this, checked: &bool, _, cx| {
                            this.toggle_selected(&root_url, *checked, cx);
                        })),
                )
                .child(
                    Icon::new(IconName::Cloud)
                        .size(px(18.0))
                        .text_color(colors.primary),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .text_sm()
                        .font_weight(FontWeight::MEDIUM)
                        .truncate()
                        .child(root_name),
                )
                .when(root_added, |this| {
                    this.child(
                        div()
                            .px_2()
                            .py_0p5()
                            .rounded_full()
                            .bg(colors.secondary)
                            .text_xs()
                            .text_color(colors.muted_foreground)
                            .child("已添加"),
                    )
                }),
        );

        if root.loading {
            body = body.child(
                div().flex().items_center().justify_center().py_8().child(
                    div()
                        .text_sm()
                        .text_color(colors.muted_foreground)
                        .child("正在读取目录…"),
                ),
            );
        } else if let Some(error) = &root.error {
            body = body.child(
                div().p_3().child(
                    div()
                        .text_sm()
                        .text_color(colors.danger)
                        .child(error.clone()),
                ),
            );
        } else if let Some(children) = &root.children {
            if children.is_empty() {
                body = body.child(
                    div().flex().items_center().justify_center().py_8().child(
                        div()
                            .text_sm()
                            .text_color(colors.muted_foreground)
                            .child("这个目录下没有子文件夹，可直接勾选上方根目录"),
                    ),
                );
            } else {
                let mut rows: Vec<AnyElement> = Vec::new();
                self.collect_browse_rows(
                    children,
                    0,
                    &existing,
                    &browse.selected,
                    colors,
                    cx,
                    &mut rows,
                );
                body = body.child(
                    div()
                        .id("browser-tree")
                        .max_h(px(380.0))
                        .overflow_y_scroll()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .children(rows),
                );
            }
        }

        body.into_any_element()
    }
}

/// 「添加本地文件夹」弹窗状态。
pub struct LocalDialog {
    name: Entity<InputState>,
    path: Option<String>,
}

impl LocalDialog {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let name = cx.new(|cx| InputState::new(window, cx).placeholder("资源库名称"));
        Self { name, path: None }
    }

    fn name_value(&self, cx: &App) -> String {
        let value = self.name.read(cx).value().to_string().trim().to_owned();
        if value.is_empty() {
            self.path
                .as_deref()
                .and_then(|path| Path::new(path).file_name())
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| "本地资源库".to_owned())
        } else {
            value
        }
    }

    /// 打开系统目录选择器；选中后把目录名填进名称框。
    fn pick_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("选择资源库文件夹".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let selected = match receiver.await {
                Ok(Ok(Some(paths))) => paths.into_iter().next(),
                _ => None,
            };
            let _ = this.update_in(cx, |form, window, cx| {
                let Some(path) = selected else {
                    return;
                };
                let path_string = path.to_string_lossy().into_owned();
                form.path = Some(path_string.clone());
                if form.name.read(cx).value().is_empty() {
                    let name = path
                        .file_name()
                        .map(|name| name.to_string_lossy().into_owned())
                        .filter(|name| !name.is_empty())
                        .unwrap_or_else(|| path_string.clone());
                    form.name.update(cx, |input, cx| {
                        input.set_value(name, window, cx);
                    });
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn render_fields(&self, form: &Entity<LocalDialog>, cx: &App) -> AnyElement {
        let colors = cx.theme().colors;
        let selected = self.path.clone();
        div()
            .flex()
            .flex_col()
            .gap_4()
            .p_1()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        Button::new("pick-folder")
                            .outline()
                            .icon(IconName::FolderOpen)
                            .label("选择文件夹")
                            .on_click({
                                let form = form.clone();
                                move |_, window, cx| {
                                    form.update(cx, |form, cx| form.pick_folder(window, cx));
                                }
                            }),
                    )
                    .child(
                        div().text_xs().text_color(colors.muted_foreground).child(
                            selected
                                .clone()
                                .unwrap_or_else(|| "尚未选择文件夹".to_owned()),
                        ),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .child("资源库名称"),
                    )
                    .child(Input::new(&self.name)),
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
                    .child("先填写服务器信息并测试连接，确认可用后再选择要导入的文件夹。"),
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

impl Render for LibraryPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.pending_toasts.is_empty() {
            let toasts = std::mem::take(&mut self.pending_toasts);
            for (kind, message) in toasts {
                let note = match kind {
                    ToastKind::Success => Notification::success(message),
                    ToastKind::Warning => Notification::warning(message),
                    ToastKind::Error => Notification::error(message),
                };
                window.push_notification(note, cx);
            }
        }

        if let Some(source) = self.pending_browser.take() {
            self.open_browser(source, window, cx);
        }

        let colors = cx.theme().colors;
        let surface = gpui_kit::rgb(0xf7f7f8);

        let local_libraries: Vec<&Library> = self
            .libraries
            .iter()
            .filter(|library| library.storage_type == crate::models::StorageType::Local)
            .collect();
        let local_count = local_libraries.len();
        let local_videos: i64 = local_libraries
            .iter()
            .map(|library| self.counts.get(&library.id).copied().unwrap_or(0))
            .sum();

        let add_button = Button::new("add-resource")
            .primary()
            .icon(IconName::Plus)
            .label("添加资源库")
            .on_click(cx.listener(|this, _, window, cx| {
                this.open_add_choice(window, cx);
            }))
            .into_any_element();

        let mut groups: Vec<AnyElement> = Vec::new();

        // 本地资源库分组：只有一个「本地」分组卡片，内部列出所有本地库。
        if local_count > 0 {
            let expanded = self.local_expanded;
            let local_body: Vec<AnyElement> = local_libraries
                .iter()
                .map(|library| self.render_library_row(library, colors, cx))
                .collect();
            let mut card = div()
                .flex()
                .flex_col()
                .gap_4()
                .w_full()
                .p_5()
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
                                    div()
                                        .w(px(60.0))
                                        .h(px(60.0))
                                        .flex_shrink_0()
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .rounded_xl()
                                        .bg(colors.secondary)
                                        .child(
                                            gpui_kit::img(Self::asset_icon("hard_drive_icon.png"))
                                                .w(px(38.0))
                                                .h(px(38.0))
                                                .object_fit(gpui_kit::ObjectFit::Contain),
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
                                                .child("本地资源库"),
                                        )
                                        .child(
                                            div()
                                                .text_xs()
                                                .text_color(colors.muted_foreground)
                                                .child(format!(
                                                    "{local_count} 个资源库 · {local_videos} 个视频"
                                                )),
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
                                    Button::new("local-add")
                                        .outline()
                                        .icon(IconName::FolderPlus)
                                        .label("添加文件夹")
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.open_local_dialog(window, cx);
                                        })),
                                )
                                .child(
                                    Button::new("local-expand")
                                        .ghost()
                                        .icon(if expanded {
                                            IconName::ChevronUp
                                        } else {
                                            IconName::ChevronDown
                                        })
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.toggle_local_expanded(cx);
                                        })),
                                ),
                        ),
                );
            if expanded {
                card = card.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_3()
                        .w_full()
                        .children(local_body),
                );
            }
            groups.push(card.into_any_element());
        }

        // 每个 WebDAV 源一张可展开的大卡片。
        for source in &self.sources {
            groups.push(self.render_source_group(source, colors, cx));
        }

        let empty = groups.is_empty();
        if empty {
            groups.push(
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap_4()
                    .w_full()
                    .py_16()
                    .rounded_xl()
                    .bg(colors.background)
                    .child(
                        div()
                            .w(px(56.0))
                            .h(px(56.0))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded_lg()
                            .bg(colors.secondary)
                            .child(
                                gpui_kit::img(Self::asset_icon("folder_icon.png"))
                                    .w(px(36.0))
                                    .h(px(36.0))
                                    .object_fit(gpui_kit::ObjectFit::Contain),
                            ),
                    )
                    .child(
                        div()
                            .text_base()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("还没有资源库"),
                    )
                    .child(
                        div()
                            .text_sm()
                            .text_color(colors.muted_foreground)
                            .child("添加本机文件夹，或连接 WebDAV / NAS 服务器"),
                    )
                    .child(
                        Button::new("empty-add")
                            .primary()
                            .icon(IconName::Plus)
                            .label("添加资源库")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.open_add_choice(window, cx);
                            })),
                    )
                    .into_any_element(),
            );
        }

        let add_source = Button::new("add-source")
            .outline()
            .icon(IconName::Cloud)
            .label("添加 WebDAV 源")
            .on_click(cx.listener(|this, _, window, cx| {
                this.open_source_dialog(window, cx);
            }))
            .into_any_element();

        div()
            .relative()
            .size_full()
            .bg(surface)
            .child(
                div()
                    .id("library-scroll")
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
                            .gap_9()
                            .w_full()
                            .max_w(px(980.0))
                            .px_10()
                            .pt_10()
                            .pb_20()
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_start()
                                    .justify_between()
                                    .gap_4()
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
                                                    .child("资源库"),
                                            )
                                            .child(
                                                div()
                                                    .text_sm()
                                                    .text_color(colors.muted_foreground)
                                                    .child("管理你的媒体资源，添加本地文件夹或 WebDAV 服务器"),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .flex_row()
                                            .items_center()
                                            .gap_2()
                                            .child(add_source)
                                            .child(add_button),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap_4()
                                    .w_full()
                                    .children(groups),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(colors.muted_foreground)
                                    .child("本地文件夹直接读取本机磁盘；WebDAV 通过 HTTP 连接 NAS、AList 等服务器。每个资源库可单独控制搜刮与隐藏。"),
                            ),
                    ),
            )
            .child(vertical_scrollbar(&self.scroll, colors))
    }
}

fn short_name(path: &str) -> String {
    Path::new(path)
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_owned())
}
