use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::path::Path;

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

use crate::models::{Library, MediaType, WebDavSource};
use crate::repository::{libraries, media, sources};
use crate::scan::{ScanEvent, Scanner};
use crate::state::AppState;
use crate::storage::StorageBackend;
use crate::storage::webdav::WebDavStorage;
use crate::views::widgets::{icon_button, m3_switch, vertical_scrollbar};
use crate::theme::{self, M3Type, shape};
use gpui_kit::AppContext;
use gpui_kit::Entity;
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputState};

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

/// 存储分组标题栏上的「添加文件夹」目标。
enum GroupAdd {
    Local,
    WebDav,
}

pub struct LibraryPage {
    state: AppState,
    scroll: ScrollHandle,
    libraries: Vec<Library>,
    counts: HashMap<i64, i64>,
    folder_counts: HashMap<i64, i64>,
    scanning: HashMap<i64, ScanUi>,
    /// 最近一次扫描失败/连接失败的资源库，用于行状态标识。
    scan_failed: std::collections::HashSet<i64>,
    confirm_delete: Option<i64>,
    /// 已登记的 WebDAV 源（WebDAV 资源库行内展示所属源）。
    sources: Vec<WebDavSource>,
    /// 折叠的存储分组：`local` / `webdav`。
    collapsed_groups: std::collections::HashSet<String>,
    /// 正在浏览的源目录。
    browsing: Option<BrowseState>,
    /// 选好 WebDAV 源后，在下一次渲染时打开目录选择弹窗。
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
            scanning: HashMap::new(),
            scan_failed: std::collections::HashSet::new(),
            confirm_delete: None,
            sources: Vec::new(),
            collapsed_groups: std::collections::HashSet::new(),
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

    /// WebDAV 添加文件夹第一步：选择一个已配置的 WebDAV 源。
    fn open_source_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let sources = self.sources.clone();
        let weak = cx.entity().downgrade();
        window.open_dialog(cx, move |dialog, _, cx| {
            let weak = weak.clone();
            let colors = cx.theme().colors;
            let mut body = div().flex().flex_col().gap_2().p_1();
            if sources.is_empty() {
                body = body.child(
                    div()
                        .py_4()
                        .text_sm()
                        .text_color(colors.muted_foreground)
                        .child("还没有 WebDAV 源，请先到「设置」中添加 WebDAV 源。"),
                );
            } else {
                for source in sources.iter().cloned() {
                    let weak_row = weak.clone();
                    let source_for_click = source.clone();
                    body = body.child(
                        div()
                            .id(format!("pick-source-{}", source.id))
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap_3()
                            .p_3()
                            .rounded_lg()
                            .border_1()
                            .border_color(colors.border)
                            .cursor_pointer()
                            .hover(|this| this.bg(colors.secondary_hover))
                            .on_click(move |_, window, cx| {
                                let Some(page) = weak_row.upgrade() else {
                                    return;
                                };
                                page.update(cx, |page, cx| {
                                    page.pending_browser = Some(source_for_click.clone());
                                    cx.notify();
                                });
                                window.close_dialog(cx);
                            })
                            .child(
                                Icon::new(IconName::Cloud)
                                    .size(px(22.0))
                                    .text_color(colors.primary),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap_1()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .child(
                                        div()
                                            .text_sm()
                                            .font_weight(FontWeight::MEDIUM)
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
                            )
                            .child(
                                Icon::new(IconName::ChevronRight)
                                    .size(px(18.0))
                                    .text_color(colors.muted_foreground),
                            ),
                    );
                }
            }
            dialog
                .title("选择 WebDAV 源")
                .w(px(520.0))
                .child(body)
                .footer(
                    DialogFooter::new().child(
                        Button::new("source-picker-close")
                            .outline()
                            .label("关闭")
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    ),
                )
        });
    }

    /// WebDAV 资源库行副标题：所属源名 / 源内相对文件夹路径。
    fn webdav_subtitle(library: &Library, sources: &[WebDavSource]) -> String {
        let path = library.path.trim_end_matches('/');
        let mut matched: Option<(&WebDavSource, &str)> = None;
        for source in sources {
            let root = source.url.trim_end_matches('/');
            let rest = if path == root {
                Some("")
            } else {
                path.strip_prefix(root)
                    .and_then(|rest| rest.strip_prefix('/'))
            };
            if let Some(rest) = rest {
                if matched.map_or(true, |(_, prev)| rest.len() < prev.len()) {
                    matched = Some((source, rest));
                }
            }
        }
        match matched {
            Some((source, "")) => source.name.clone(),
            Some((source, rest)) => format!("{} / {}", source.name, rest.trim_end_matches('/')),
            None => library.path.clone(),
        }
    }

    /// 展开/收起存储分组。
    fn toggle_group(&mut self, key: &str, cx: &mut Context<Self>) {
        if !self.collapsed_groups.remove(key) {
            self.collapsed_groups.insert(key.to_owned());
        }
        cx.notify();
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
            Scanner::new_embedded(pool).run(&library, events).await;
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
            ScanEvent::Finished(_summary) => {
                self.scanning.remove(&library_id);
                self.scan_failed.remove(&library_id);
                self.refresh_count(library_id, cx);
                // 扫描结果影响首页/分类页，通知它们重新加载。
                self.state.invalidate(cx);
            }
            ScanEvent::Failed(message) => {
                self.scanning.remove(&library_id);
                self.scan_failed.insert(library_id);
                self.queue_toast(ToastKind::Error, format!("扫描失败: {message}"), cx);
                // 失败前可能已提交了部分作品入库，列表页同样需要刷新。
                self.state.invalidate(cx);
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
    fn open_edit_dialog(
        &mut self,
        library: &Library,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let id = library.id;
        let is_local = library.storage_type == crate::models::StorageType::Local;
        let options: Vec<(Option<MediaType>, &'static str)> = if is_local {
            vec![
                (Some(MediaType::Local), "本地"),
                (Some(MediaType::Movie), "电影"),
                (Some(MediaType::Series), "剧集"),
                (Some(MediaType::Anime), "动画"),
                (Some(MediaType::Variety), "综艺"),
                (Some(MediaType::Documentary), "纪录片"),
                (Some(MediaType::Concert), "演唱会"),
                (Some(MediaType::Video), "其他"),
            ]
        } else {
            vec![
                (None, "按名称自动"),
                (Some(MediaType::Movie), "电影"),
                (Some(MediaType::Series), "剧集"),
                (Some(MediaType::Anime), "动画"),
                (Some(MediaType::Variety), "综艺"),
                (Some(MediaType::Documentary), "纪录片"),
                (Some(MediaType::Concert), "演唱会"),
                (Some(MediaType::Video), "其他"),
            ]
        };
        let current_type = if is_local {
            Some(library.effective_media_type())
        } else {
            library.media_type
        };
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("资源库名称")
                .default_value(library.name.clone())
        });
        let current_source = library.metadata_source;
        let weak = cx.entity().downgrade();
        let state_holder = Rc::new(RefCell::new((current_type, library.scrape, current_source)));
        window.open_dialog(cx, move |dialog, _window, cx| {
            let weak = weak.clone();
            let colors = cx.theme().colors;
            let tokens = theme::tokens();
            let input_for_ok = input.clone();
            let state_for_ok = state_holder.clone();
            let state_for_buttons = state_holder.clone();
            let state_for_source_buttons = state_holder.clone();
            let current_media = state_holder.borrow().0;
            let current_scrape = state_holder.borrow().1;
            let current_metadata_source = state_holder.borrow().2;

            let mut chips = div().flex().flex_row().flex_wrap().gap_2();
            for (value, label) in &options {
                let value = *value;
                let selected = current_media == value;
                let holder = state_for_buttons.clone();
                let weak_chip = weak.clone();
                let background = if selected {
                    colors.secondary
                } else {
                    colors.background
                };
                let foreground = if selected {
                    colors.secondary_foreground
                } else {
                    colors.muted_foreground
                };
                chips = chips.child(
                    div()
                        .id(format!("edit-media-{}", label))
                        .h(px(32.0))
                        .px(px(12.0))
                        .flex()
                        .items_center()
                        .rounded_full()
                        .border_1()
                        .border_color(if selected { colors.secondary } else { tokens.outline })
                        .bg(background)
                        .text_color(foreground)
                        .cursor_pointer()
                        .label_large()
                        .child(*label)
                        .on_click(move |_, _, cx| {
                            holder.borrow_mut().0 = value;
                            if let Some(page) = weak_chip.upgrade() {
                                page.update(cx, |_, cx| cx.notify());
                            }
                        }),
                );
            }

            let mut source_chips = div().flex().flex_row().gap_2();
            for (value, label) in [
                (crate::models::MetadataSource::Tmdb, "TMDB"),
                (crate::models::MetadataSource::Bangumi, "Bangumi"),
            ] {
                let selected = current_metadata_source == value;
                let holder = state_for_source_buttons.clone();
                let weak_chip = weak.clone();
                let background = if selected { colors.secondary } else { colors.background };
                let foreground = if selected { colors.secondary_foreground } else { colors.muted_foreground };
                source_chips = source_chips.child(
                    div()
                        .id(format!("edit-source-{}", value.as_str()))
                        .h(px(32.0))
                        .px(px(14.0))
                        .flex()
                        .items_center()
                        .rounded_full()
                        .border_1()
                        .border_color(if selected { colors.secondary } else { tokens.outline })
                        .bg(background)
                        .text_color(foreground)
                        .cursor_pointer()
                        .label_large()
                        .child(label)
                        .on_click(move |_, _, cx| {
                            holder.borrow_mut().2 = value;
                            if let Some(page) = weak_chip.upgrade() {
                                page.update(cx, |_, cx| cx.notify());
                            }
                        }),
                );
            }

            let scrape_state = state_for_ok.clone();
            let weak_scrape = weak.clone();
            let scrape_toggle = div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .label_large()
                        .text_color(colors.foreground)
                        .child("自动搜刮元数据"),
                )
                .child(m3_switch("edit-scrape-switch", current_scrape, move |checked, _, cx| {
                    scrape_state.borrow_mut().1 = *checked;
                    if let Some(page) = weak_scrape.upgrade() {
                        page.update(cx, |_, cx| cx.notify());
                    }
                }));

            dialog
                .title("编辑资源库")
                .w(px(480.0))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_4()
                        .p_2()
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_2()
                                .child(
                                    div()
                                        .label_large()
                                        .text_color(colors.foreground)
                                        .child("名称"),
                                )
                                .child(Input::new(&input)),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_2()
                                .child(
                                    div()
                                        .label_large()
                                        .text_color(colors.foreground)
                                        .child("内容分类"),
                                )
                                .child(
                                    div()
                                        .body_small()
                                        .text_color(colors.muted_foreground)
                                        .child("决定扫描时走哪类元数据匹配，并归入对应分类页"),
                                )
                                .child(chips),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_2()
                                .child(
                                    div()
                                        .label_large()
                                        .text_color(colors.foreground)
                                        .child("元数据源"),
                                )
                                .child(
                                    div()
                                        .body_small()
                                        .text_color(colors.muted_foreground)
                                        .child("标题、简介、海报、评分与演职员按此源获取；每集截图始终从 TMDB 获取。修改后需重新扫描生效。"),
                                )
                                .child(source_chips),
                        )
                        .child(scrape_toggle),
                )
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("edit-cancel")
                                .outline()
                                .label("取消")
                                .on_click(|_, window, cx| window.close_dialog(cx)),
                        )
                        .child(Button::new("edit-save").primary().label("保存").on_click(
                            move |_, window, cx| {
                                let name = input_for_ok
                                    .read(cx)
                                    .value()
                                    .to_string()
                                    .trim()
                                    .to_owned();
                                if name.is_empty() {
                                    return;
                                }
                                let (media_type, scrape, metadata_source) = *state_for_ok.borrow();
                                let Some(page) = weak.upgrade() else {
                                    return;
                                };
                                window.close_dialog(cx);
                                page.update(cx, |page, cx| {
                                    page.save_library_settings(
                                        id, name, media_type, scrape, metadata_source, cx,
                                    );
                                });
                            },
                        )),
                )
        });
    }

    fn save_library_settings(
        &mut self,
        id: i64,
        name: String,
        media_type: Option<MediaType>,
        scrape: bool,
        metadata_source: crate::models::MetadataSource,
        cx: &mut Context<Self>,
    ) {
        let pool = self.state.pool.clone();
        let rt = self.state.rt.clone();
        self.action_task = Some(cx.spawn(async move |this, cx| {
            let result = rt
                .spawn(async move {
                    libraries::update_settings(&pool, id, &name, media_type, scrape, metadata_source).await
                })
                .await;
            let _ = this.update(cx, |page, cx| {
                match result {
                    Ok(Ok(())) => {
                        page.queue_toast(ToastKind::Success, "资源库设置已保存", cx);
                        page.reload(cx);
                        page.state.invalidate(cx);
                    }
                    Ok(Err(err)) => {
                        page.queue_toast(ToastKind::Error, format!("保存失败: {err}"), cx);
                    }
                    Err(err) => {
                        page.queue_toast(ToastKind::Error, format!("任务失败: {err}"), cx);
                    }
                }
                cx.notify();
            });
        }));
    }

    /// 单个资源库行：名称与位置 + 内容分类标签 + 可见性开关 + 自动搜刮开关 + 操作菜单。
    fn render_library_row(
        &self,
        library: &Library,
        colors: ThemeColor,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let tokens = theme::tokens();
        let id = library.id;
        let count = self.counts.get(&id).copied().unwrap_or(0);
        let folders = self.folder_counts.get(&id).copied().unwrap_or(0);
        let scan = self.scanning.get(&id);
        let is_scanning = scan.is_some();
        let failed = self.scan_failed.contains(&id);
        let hidden = library.hidden;

        let location = if library.storage_type == crate::models::StorageType::WebDav {
            Self::webdav_subtitle(library, &self.sources)
        } else {
            library.path.clone()
        };

        let media_type = library.effective_media_type();
        let media_label = media_type.category_label().unwrap_or("其他");

        // 扫描状态只在真正有事发生时出现，平时不摆一个含义模糊的「正常」。
        let status_badge: Option<AnyElement> = if let Some(scan) = scan {
            let text = if scan.total > 0 {
                format!("扫描中 {}/{}", scan.done, scan.total)
            } else {
                "扫描中…".to_owned()
            };
            Some(
                div()
                    .px_2p5()
                    .py_0p5()
                    .rounded(px(shape::SMALL))
                    .bg(colors.secondary)
                    .text_color(colors.primary)
                    .label_small()
                    .child(text)
                    .into_any_element(),
            )
        } else if failed {
            Some(
                div()
                    .px_2p5()
                    .py_0p5()
                    .rounded(px(shape::SMALL))
                    .bg(tokens.error_container)
                    .text_color(tokens.on_error_container)
                    .label_small()
                    .child("上次扫描失败")
                    .into_any_element(),
            )
        } else {
            None
        };

        let menu_label = format!("library-menu-{id}");
        let library_for_scan = library.clone();
        let library_for_rename = library.clone();
        let library_name = library.name.clone();
        let weak = cx.entity().downgrade();

        let menu = Button::new(menu_label)
            .ghost()
            .icon(IconName::EllipsisVertical)
            .dropdown_menu(move |menu, _window, _cx| {
                let scan_page = weak.clone();
                let rename_page = weak.clone();
                let delete_page = weak.clone();
                let library_for_scan = library_for_scan.clone();
                let library_for_rename = library_for_rename.clone();
                let library_name = library_name.clone();
                menu.min_w(px(180.0))
                    .item(
                        PopupMenuItem::new("立即扫描")
                            .icon(IconName::ScanLine)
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
                                    page.open_edit_dialog(&library_for_rename, window, cx);
                                });
                            }
                        },
                    ))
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

        // 可见性：眼睛图标一键切换，点击区域 36px，不进菜单。
        let hide_page = cx.entity().downgrade();
        let visibility_button = div()
            .id(format!("library-visibility-{id}"))
            .size(px(36.0))
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .rounded_full()
            .cursor_pointer()
            .text_color(if hidden {
                tokens.on_surface
            } else {
                colors.muted_foreground
            })
            .when(hidden, |this| this.bg(tokens.surface_container_high))
            .hover(|this| this.bg(colors.secondary))
            .tooltip(move |window, cx| {
                let text = if hidden {
                    "已在首页与分类页隐藏，点击显示"
                } else {
                    "当前在首页与分类页展示，点击隐藏"
                };
                gpui_kit::component::tooltip::Tooltip::new(text).build(window, cx)
            })
            .on_click(move |_, _, cx| {
                if let Some(page) = hide_page.upgrade() {
                    page.update(cx, |page, cx| page.toggle_hidden(id, !hidden, cx));
                }
            })
            .child(
                Icon::new(if hidden { IconName::EyeOff } else { IconName::Eye }).size(px(18.0)),
            );

        let stat = |value: i64, unit: &'static str| {
            div()
                .flex()
                .flex_row()
                .items_baseline()
                .gap_1()
                .child(
                    div()
                        .title_medium()
                        .text_color(colors.foreground)
                        .child(value.to_string()),
                )
                .child(
                    div()
                        .label_small()
                        .text_color(colors.muted_foreground)
                        .child(unit),
                )
        };

        div()
            .flex()
            .flex_col()
            .gap_3()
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
                    .gap_4()
                    .w_full()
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
                                    .rounded(px(shape::MEDIUM))
                                    .bg(colors.secondary)
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .child(
                                        Icon::new(IconName::Folder)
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
                                            .flex()
                                            .flex_row()
                                            .items_center()
                                            .gap_2()
                                            .child(
                                                div()
                                                    .title_medium()
                                                    .text_color(colors.foreground)
                                                    .truncate()
                                                    .child(library.name.clone()),
                                            )
                                            .child(
                                                div()
                                                    .px_2()
                                                    .py_0p5()
                                                    .rounded(px(shape::SMALL))
                                                    .bg(tokens.surface_container_high)
                                                    .label_small()
                                                    .text_color(colors.muted_foreground)
                                                    .child(media_label),
                                            )
                                            .children(status_badge),
                                    )
                                    .child(
                                        div()
                                            .body_small()
                                            .text_color(colors.muted_foreground)
                                            .truncate()
                                            .child(location),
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
                            .child(stat(count, "个视频"))
                            .child(stat(folders, "个文件夹"))
                            .child(
                                div()
                                    .id(format!("scrape-label-{id}"))
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap_2()
                                    .pl_2()
                                    .tooltip(move |window, cx| {
                                        gpui_kit::component::tooltip::Tooltip::new(
                                            "开启后扫描会自动搜刮 TMDB/Bangumi 元数据",
                                        )
                                        .build(window, cx)
                                    })
                                    .child(
                                        div()
                                            .label_large()
                                            .text_color(colors.muted_foreground)
                                            .child("自动搜刮"),
                                    )
                                    .child(m3_switch(
                                        format!("scrape-{id}"),
                                        library.scrape,
                                        cx.listener(
                                            move |this, checked: &bool, _, cx| {
                                                this.toggle_scrape(id, *checked, cx);
                                            },
                                        ),
                                    )),
                            )
                            .child(visibility_button)
                            .child(menu),
                    ),
            )
            .children(self.render_scan_panel(id, colors))
            .into_any_element()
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
                        .child(
                            Icon::new(IconName::Folder)
                                .size(px(18.0))
                                .text_color(colors.primary),
                        )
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
                        .size(px(20.0))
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

    /// 存储分组卡片（本地 / 各 WebDAV 源）：可折叠标题栏 + 分割线分隔的资源库行。
    #[allow(clippy::too_many_arguments)]
    fn render_storage_group(
        &self,
        key: &str,
        title: String,
        subtitle: String,
        group_icon: IconName,
        libraries: &[&Library],
        videos: i64,
        empty_hint: &'static str,
        add: Option<GroupAdd>,
        colors: ThemeColor,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let collapsed = self.collapsed_groups.contains(key);
        let toggle_key = key.to_owned();

        let add_button: Option<AnyElement> = add.map(|action| {
            let button = div()
                .id(format!("add-folder-{key}"))
                .flex()
                .flex_row()
                .items_center()
                .gap_1p5()
                .h(px(34.0))
                .px(px(14.0))
                .rounded_full()
                .border_1()
                .border_color(theme::tokens().outline)
                .bg(colors.background)
                .cursor_pointer()
                .hover(|this| this.bg(colors.list_hover))
                .child(
                    Icon::new(IconName::Plus)
                        .size(px(16.0))
                        .text_color(colors.primary),
                )
                .child(
                    div()
                        .label_large()
                        .text_color(colors.primary)
                        .child("添加文件夹"),
                );
            match action {
                GroupAdd::Local => button
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.open_local_dialog(window, cx);
                    }))
                    .into_any_element(),
                GroupAdd::WebDav => button
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.open_source_picker(window, cx);
                    }))
                    .into_any_element(),
            }
        });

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
                        div()
                            .w(px(44.0))
                            .h(px(44.0))
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(
                                Icon::new(group_icon)
                                    .size(px(24.0))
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
                                    .truncate()
                                    .child(subtitle),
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
                            .child(format!("{videos} 个视频")),
                    )
                    .children(add_button)
                    .child(
                        div()
                            .id(format!("storage-toggle-{key}"))
                            .w(px(30.0))
                            .h(px(30.0))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded_md()
                            .cursor_pointer()
                            .hover(|this| this.bg(colors.secondary_hover))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.toggle_group(&toggle_key, cx);
                            }))
                            .child(
                                Icon::new(if collapsed {
                                    IconName::ChevronRight
                                } else {
                                    IconName::ChevronDown
                                })
                                .size(px(16.0))
                                .text_color(colors.muted_foreground),
                            ),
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

        if !collapsed {
            if libraries.is_empty() {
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
                                .child(empty_hint),
                        ),
                );
            } else {
                let mut rows = div().flex().flex_col().w_full();
                for library in libraries {
                    rows = rows.child(self.render_library_row(library, colors, cx));
                }
                card = card.child(rows);
            }
        }

        card.into_any_element()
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

        let local_libraries: Vec<&Library> = self
            .libraries
            .iter()
            .filter(|library| library.storage_type == crate::models::StorageType::Local)
            .collect();
        let webdav_libraries: Vec<&Library> = self
            .libraries
            .iter()
            .filter(|library| library.storage_type == crate::models::StorageType::WebDav)
            .collect();
        let sum_videos = |list: &[&Library]| -> i64 {
            list.iter()
                .map(|library| self.counts.get(&library.id).copied().unwrap_or(0))
                .sum()
        };

        let webdav_subtitle = if self.sources.is_empty() {
            "还没有配置 WebDAV 源，请在「设置 → WebDAV 源」中添加".to_owned()
        } else {
            format!(
                "{} 个 WebDAV 源 · {} 个媒体目录",
                self.sources.len(),
                webdav_libraries.len()
            )
        };
        let webdav_empty_hint = if self.sources.is_empty() {
            "还没有 WebDAV 源，请先到「设置 → WebDAV 源」中添加"
        } else {
            "还没有 WebDAV 文件夹，点击右上角「添加文件夹」选择源与文件夹"
        };

        let mut cards: Vec<AnyElement> = Vec::new();
        cards.push(self.render_storage_group(
            "local",
            "本地资源库".to_owned(),
            format!("此设备 · {} 个媒体目录", local_libraries.len()),
            IconName::HardDrive,
            &local_libraries,
            sum_videos(&local_libraries),
            "还没有本地文件夹，点击右上角「添加文件夹」",
            Some(GroupAdd::Local),
            colors,
            cx,
        ));
        cards.push(self.render_storage_group(
            "webdav",
            "WebDAV 资源库".to_owned(),
            webdav_subtitle,
            IconName::Cloud,
            &webdav_libraries,
            sum_videos(&webdav_libraries),
            webdav_empty_hint,
            Some(GroupAdd::WebDav),
            colors,
            cx,
        ));

        div()
            .relative()
            .size_full()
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
                            .gap_5()
                            .w_full()
                            .max_w(px(980.0))
                            .px_10()
                            .pt(px(32.0))
                            .pb(px(40.0))
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        div()
                                            .flex()
                                            .flex_col()
                                            .gap_1()
                                            .flex_1()
                                            .min_w(px(0.0))
                                            .child(
                                                div()
                                                    .headline_medium()
                                                    .text_color(colors.foreground)
                                                    .child("资源库"),
                                            )
                                            .child(
                                                div()
                                                    .body_medium()
                                                    .text_color(colors.muted_foreground)
                                                    .child("按照存储位置管理你的媒体目录"),
                                            ),
                                    )
                                    .child(icon_button(
                                        "library-refresh",
                                        IconName::RefreshCw,
                                        cx.listener(|this, _, _, cx| this.reload(cx)),
                                    )),
                            )
                            .children(cards)
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(colors.muted_foreground)
                                    .child("WebDAV 源在「设置」中配置；每个资源库可单独控制搜刮与隐藏。"),
                            ),
                    ),
            )
            .child(vertical_scrollbar(&self.scroll))
    }
}

fn short_name(path: &str) -> String {
    Path::new(path)
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_owned())
}
