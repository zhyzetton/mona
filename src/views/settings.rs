use std::collections::HashMap;
use std::path::Path;

use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::component::progress::Progress;
use gpui_kit::component::{ActiveTheme, Disableable, ThemeColor};
use gpui_kit::{
    div, px, AnyElement, Context, FontWeight, InteractiveElement, IntoElement, ParentElement, PathPromptOptions,
    Pixels, Render, ScrollHandle, StatefulInteractiveElement, Styled, Task, Window,
};
use tokio::sync::mpsc;

use crate::models::{Library, WebDavSource};
use crate::repository::settings::ScrapeSettings;
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::switch::Switch;
use gpui_kit::Entity;
use gpui_kit::AppContext;
use crate::repository::{libraries, media, sources};
use crate::scan::{ScanEvent, ScanSummary, Scanner};
use crate::state::{inset_width, page_inner, AppState};
use crate::storage::webdav::WebDavStorage;
use crate::storage::{StorageBackend, StorageEntry};
use crate::views::widgets::vertical_scrollbar;

#[derive(Default)]
struct ScanUi {
    stage: &'static str,
    done: usize,
    total: usize,
    current: String,
    warnings: Vec<String>,
    failures: usize,
}

/// 正在浏览的 WebDAV 源目录。
///
/// 源是浏览起点（如 `.../dav/QuarkDrive`），从它往下逐层进入，
/// 勾选任意层级的文件夹作为媒体库。
struct BrowseState {
    source: WebDavSource,
    /// 当前目录的完整 URL。
    current: String,
    /// 面包屑：(显示名, URL)。第一项恒为源本身。
    crumbs: Vec<(String, String)>,
    /// 当前目录下的子目录（只列目录，不列文件）。
    entries: Vec<StorageEntry>,
    /// 已勾选的目录 URL。
    selected: std::collections::HashSet<String>,
    loading: bool,
    error: Option<String>,
}

pub struct SettingsPage {
    state: AppState,
    scroll: ScrollHandle,
    libraries: Vec<Library>,
    counts: HashMap<i64, i64>,
    summaries: HashMap<i64, ScanSummary>,
    scanning: HashMap<i64, ScanUi>,
    confirm_delete: Option<i64>,
    /// TMDB 配置（令牌 / 代理 / 语言）。
    scrape: ScrapeSettings,
    /// 输入框（惰性创建，因为 InputState 需要 window）。
    token_input: Option<Entity<InputState>>,
    proxy_input: Option<Entity<InputState>>,
    dav_url_input: Option<Entity<InputState>>,
    dav_user_input: Option<Entity<InputState>>,
    dav_password_input: Option<Entity<InputState>>,
    /// 新建 WebDAV 源的表单输入框。
    source_url_input: Option<Entity<InputState>>,
    source_user_input: Option<Entity<InputState>>,
    source_password_input: Option<Entity<InputState>>,
    /// 添加媒体库的 Tab：false=本地，true=WebDAV。
    add_tab_webdav: bool,
    /// 是否展开 TMDB 配置面板。
    show_tmdb_panel: bool,
    /// 已登记的 WebDAV 源。
    sources: Vec<WebDavSource>,
    /// 是否展开「添加新源」表单。
    show_source_form: bool,
    /// 是否展开「手动填地址」高级入口。
    show_manual_form: bool,
    /// 正在浏览的源目录。
    browsing: Option<BrowseState>,
    /// WebDAV 建库表单。
    dav_url: String,
    dav_user: String,
    dav_password: String,
    /// 测试连接的结果提示。
    ping_result: Option<String>,
    error: Option<String>,
    notice: Option<String>,
    load_task: Option<Task<()>>,
    action_task: Option<Task<()>>,
    background_tasks: Vec<Task<()>>,
}

impl SettingsPage {
    pub fn new(cx: &mut Context<Self>, state: AppState) -> Self {
        let mut page = Self {
            state,
            scroll: ScrollHandle::new(),
            libraries: Vec::new(),
            counts: HashMap::new(),
            summaries: HashMap::new(),
            scanning: HashMap::new(),
            confirm_delete: None,
            scrape: ScrapeSettings::default(),
            token_input: None,
            proxy_input: None,
            dav_url_input: None,
            dav_user_input: None,
            dav_password_input: None,
            source_url_input: None,
            source_user_input: None,
            source_password_input: None,
            add_tab_webdav: false,
            show_tmdb_panel: false,
            sources: Vec::new(),
            show_source_form: false,
            show_manual_form: false,
            browsing: None,
            dav_url: String::new(),
            dav_user: String::new(),
            dav_password: String::new(),
            ping_result: None,
            error: None,
            notice: None,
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

    fn reload(&mut self, cx: &mut Context<Self>) {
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
                    let scrape = crate::repository::settings::load_scrape_settings(&pool).await?;
                    let sources = sources::list(&pool).await?;
                    Ok::<_, sqlx::Error>((list, counts, scrape, sources))
                })
                .await;

            let _ = this.update(cx, |page, cx| {
                match result {
                    Ok(Ok((list, counts, scrape, sources))) => {
                        page.libraries = list;
                        page.counts = counts;
                        page.scrape = scrape;
                        page.sources = sources;
                        page.error = None;
                    }
                    Ok(Err(err)) => page.error = Some(format!("读取媒体库失败: {err}")),
                    Err(err) => page.error = Some(format!("任务失败: {err}")),
                }
                cx.notify();
            });
        }));
    }

    fn add_library(&mut self, cx: &mut Context<Self>) {
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("选择媒体库文件夹".into()),
        });

        let pool = self.state.pool.clone();
        let rt = self.state.rt.clone();
        self.action_task = Some(cx.spawn(async move |this, cx| {
            let selected = match receiver.await {
                Ok(Ok(Some(paths))) => paths.into_iter().next(),
                Ok(Ok(None)) => return,
                Ok(Err(err)) => {
                    let _ = this.update(cx, |page, cx| {
                        page.error = Some(format!("打开文件夹选择器失败: {err}"));
                        cx.notify();
                    });
                    return;
                }
                Err(err) => {
                    let _ = this.update(cx, |page, cx| {
                        page.error = Some(format!("文件夹选择失败: {err}"));
                        cx.notify();
                    });
                    return;
                }
            };

            let Some(path) = selected else { return };
            let path_string = path.to_string_lossy().into_owned();
            let name = path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .filter(|name| !name.is_empty())
                .unwrap_or_else(|| path_string.clone());

            let result = rt
                .spawn(async move { libraries::create_local(&pool, &name, &path_string).await })
                .await;

            let _ = this.update(cx, |page, cx| {
                match result {
                    Ok(Ok(_)) => {
                        page.error = None;
                        page.reload(cx);
                        page.state.invalidate(cx);
                    }
                    Ok(Err(err)) => page.error = Some(format!("创建媒体库失败: {err}")),
                    Err(err) => page.error = Some(format!("任务失败: {err}")),
                }
                cx.notify();
            });
        }));
    }


    /// 保存 TMDB 配置。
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
                    Ok(Ok(())) => {
                        page.error = None;
                        page.notice = Some("TMDB 配置已保存".to_owned());
                    }
                    Ok(Err(err)) => page.error = Some(format!("保存配置失败: {err}")),
                    Err(err) => page.error = Some(format!("任务失败: {err}")),
                }
                cx.notify();
            });
        }));
    }

    /// 用当前（已保存的）配置测试 TMDB 连接。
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

    /// 保存一个新的 WebDAV 源（服务器地址 + 凭据）。
    fn save_source(&mut self, cx: &mut Context<Self>) {
        let url = self
            .source_url_input
            .as_ref()
            .map(|input| input.read(cx).value().to_string())
            .unwrap_or_default();
        let user = self
            .source_user_input
            .as_ref()
            .map(|input| input.read(cx).value().to_string())
            .unwrap_or_default();
        let password = self
            .source_password_input
            .as_ref()
            .map(|input| input.read(cx).value().to_string())
            .unwrap_or_default();

        let url = url.trim().to_owned();
        if url.is_empty() {
            self.error = Some("请填写 WebDAV 地址".to_owned());
            cx.notify();
            return;
        }

        // 源名取 URL 最后一段，如 .../QuarkDrive → QuarkDrive。
        let name = url
            .trim_end_matches('/')
            .rsplit('/')
            .find(|segment| !segment.is_empty())
            .map(|segment| segment.to_owned())
            .unwrap_or_else(|| "WebDAV".to_owned());

        let pool = self.state.pool.clone();
        let rt = self.state.rt.clone();
        self.action_task = Some(cx.spawn(async move |this, cx| {
            let result = rt
                .spawn(async move { sources::create(&pool, &name, &url, &user, &password).await })
                .await;
            let _ = this.update(cx, |page, cx| {
                match result {
                    Ok(Ok(_)) => {
                        page.error = None;
                        page.notice = Some("WebDAV 源已保存".to_owned());
                        page.show_source_form = false;
                        page.reload(cx);
                    }
                    Ok(Err(err)) => page.error = Some(format!("保存源失败: {err}")),
                    Err(err) => page.error = Some(format!("任务失败: {err}")),
                }
                cx.notify();
            });
        }));
    }

    fn delete_source(&mut self, id: i64, cx: &mut Context<Self>) {
        let pool = self.state.pool.clone();
        let rt = self.state.rt.clone();
        self.action_task = Some(cx.spawn(async move |this, cx| {
            let result = rt.spawn(async move { sources::delete(&pool, id).await }).await;
            let _ = this.update(cx, |page, cx| {
                match result {
                    Ok(Ok(())) => {
                        // 正在浏览被删的源时关闭浏览器。
                        if page.browsing.as_ref().is_some_and(|b| b.source.id == id) {
                            page.browsing = None;
                        }
                        page.error = None;
                        page.reload(cx);
                    }
                    Ok(Err(err)) => page.error = Some(format!("删除源失败: {err}")),
                    Err(err) => page.error = Some(format!("任务失败: {err}")),
                }
                cx.notify();
            });
        }));
    }

    /// 开始浏览一个源：从源根目录列起。
    fn open_browser(&mut self, source: WebDavSource, cx: &mut Context<Self>) {
        let root = source.url.trim_end_matches('/').to_owned();
        self.browsing = Some(BrowseState {
            crumbs: vec![(source.name.clone(), root.clone())],
            current: root,
            source,
            entries: Vec::new(),
            selected: std::collections::HashSet::new(),
            loading: true,
            error: None,
        });
        self.load_dir(cx);
    }

    /// 进入某个子目录。
    fn browse_into(&mut self, entry: StorageEntry, cx: &mut Context<Self>) {
        let Some(browse) = self.browsing.as_mut() else {
            return;
        };
        browse.crumbs.push((entry.name.clone(), entry.path.clone()));
        browse.current = entry.path.clone();
        browse.entries.clear();
        browse.loading = true;
        browse.error = None;
        self.load_dir(cx);
    }

    /// 切回面包屑里的某一级。
    fn browse_to(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(browse) = self.browsing.as_mut() else {
            return;
        };
        if index >= browse.crumbs.len() {
            return;
        }
        let (_, url) = browse.crumbs[index].clone();
        browse.crumbs.truncate(index + 1);
        browse.current = url;
        browse.entries.clear();
        browse.loading = true;
        browse.error = None;
        self.load_dir(cx);
    }

    /// 列出当前目录的子目录（只保留目录，文件不展示）。
    fn load_dir(&mut self, cx: &mut Context<Self>) {
        let Some(browse) = self.browsing.as_ref() else {
            return;
        };
        let storage = WebDavStorage::new(
            browse.source.url.clone(),
            browse.source.username.clone(),
            browse.source.password.clone(),
        );
        let dir = browse.current.clone();
        let rt = self.state.rt.clone();

        let task = cx.spawn(async move |this, cx| {
            let result = rt.spawn(async move { storage.list_dir(&dir).await }).await;
            let _ = this.update(cx, |page, cx| {
                let Some(browse) = page.browsing.as_mut() else {
                    return;
                };
                browse.loading = false;
                match result {
                    Ok(Ok(entries)) => {
                        let mut dirs: Vec<StorageEntry> =
                            entries.into_iter().filter(|entry| entry.is_dir).collect();
                        dirs.sort_by(|a, b| a.name.cmp(&b.name));
                        browse.entries = dirs;
                        browse.error = None;
                    }
                    Ok(Err(err)) => browse.error = Some(err.to_string()),
                    Err(err) => browse.error = Some(format!("任务失败: {err}")),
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

    /// 把勾选的目录逐个添加为媒体库。
    fn add_selected_libraries(&mut self, cx: &mut Context<Self>) {
        let Some(browse) = self.browsing.as_ref() else {
            return;
        };
        if browse.selected.is_empty() {
            self.error = Some("请先勾选要添加的文件夹".to_owned());
            cx.notify();
            return;
        }

        let source = browse.source.clone();
        // (目录名, 完整 URL)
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
                        page.error = None;
                        page.notice = Some(format!("已添加 {added} 个媒体库"));
                        if let Some(browse) = page.browsing.as_mut() {
                            browse.selected.clear();
                        }
                        page.reload(cx);
                        page.state.invalidate(cx);
                    }
                    Ok(Err(err)) => page.error = Some(format!("添加媒体库失败: {err}")),
                    Err(err) => page.error = Some(format!("任务失败: {err}")),
                }
                cx.notify();
            });
        }));
    }

    /// 添加 WebDAV 媒体库。
    fn add_webdav_library(&mut self, cx: &mut Context<Self>) {
        let url = self.dav_url.trim().to_owned();
        if url.is_empty() {
            self.error = Some("请填写 WebDAV 地址".to_owned());
            cx.notify();
            return;
        }

        let pool = self.state.pool.clone();
        let rt = self.state.rt.clone();
        let user = self.dav_user.clone();
        let password = self.dav_password.clone();
        // 库名取 URL 最后一段，例如 .../电影 → 电影。
        let name = url
            .trim_end_matches('/')
            .rsplit('/')
            .find(|segment| !segment.is_empty())
            .map(|segment| segment.to_owned())
            .unwrap_or_else(|| "WebDAV".to_owned());

        self.action_task = Some(cx.spawn(async move |this, cx| {
            let result = rt
                .spawn(async move {
                    libraries::create_webdav(&pool, &name, &url, &user, &password).await
                })
                .await;
            let _ = this.update(cx, |page, cx| {
                match result {
                    Ok(Ok(_)) => {
                        page.dav_url.clear();
                        page.dav_password.clear();
                        page.error = None;
                        page.notice = Some("WebDAV 媒体库已添加，可以开始扫描".to_owned());
                        page.reload(cx);
                        page.state.invalidate(cx);
                    }
                    Ok(Err(err)) => page.error = Some(format!("添加失败: {err}")),
                    Err(err) => page.error = Some(format!("任务失败: {err}")),
                }
                cx.notify();
            });
        }));
    }

    /// 切换媒体库的隐藏状态。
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
                        page.error = None;
                        page.reload(cx);
                        // 隐藏状态影响首页/分类页，需要刷新。
                        page.state.invalidate(cx);
                    }
                    Ok(Err(err)) => page.error = Some(format!("更新失败: {err}")),
                    Err(err) => page.error = Some(format!("任务失败: {err}")),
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
                        page.error = None;
                        page.reload(cx);
                        page.state.invalidate(cx);
                    }
                    Ok(Err(err)) => page.error = Some(format!("删除媒体库失败: {err}")),
                    Err(err) => page.error = Some(format!("任务失败: {err}")),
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
        self.error = None;
        self.notice = None;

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
                    page.error = Some("扫描意外结束".to_owned());
                    cx.notify();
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
                        scan.warnings.push(format!("{}: {reason}", short_name(&path)));
                    }
                }
            }
            ScanEvent::Warning(message) => {
                if let Some(scan) = self.scanning.get_mut(&library_id) {
                    if scan.warnings.len() < 20 {
                        scan.warnings.push(message);
                    }
                } else {
                    self.notice = Some(message);
                }
            }
            ScanEvent::Finished(summary) => {
                self.scanning.remove(&library_id);
                self.summaries.insert(library_id, summary);
                self.refresh_count(library_id, cx);
                // 扫描结果影响首页/分类页，通知它们重新加载。
                self.state.invalidate(cx);
            }
            ScanEvent::Failed(message) => {
                self.scanning.remove(&library_id);
                self.error = Some(format!("扫描失败: {message}"));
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
        width: Pixels,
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
                .w(width)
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

    /// 惰性创建输入框（InputState 需要 window，无法在 new() 里建）。
    fn ensure_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.token_input.is_some() {
            return;
        }
        let scraped = self.scrape.clone();
        self.token_input = Some(cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("TMDB API 读取访问令牌（eyJ...）")
                .default_value(scraped.token.clone())
        }));
        let proxy = scraped.proxy.clone().unwrap_or_default();
        self.proxy_input = Some(cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("代理，可留空，如 http://127.0.0.1:7890")
                .default_value(proxy)
        }));
        self.dav_url_input = Some(cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("WebDAV 地址，如 http://127.0.0.1:5244/dav/QuarkDrive/电影")
        }));
        self.dav_user_input = Some(cx.new(|cx| {
            InputState::new(window, cx).placeholder("用户名（可留空）")
        }));
        self.dav_password_input = Some(cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("密码（可留空）")
                .masked(true)
        }));
        // 新建 WebDAV 源的表单（源的地址与凭据只需填一次）。
        self.source_url_input = Some(cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("WebDAV 源地址，如 http://127.0.0.1:5244/dav/QuarkDrive")
        }));
        self.source_user_input = Some(cx.new(|cx| {
            InputState::new(window, cx).placeholder("用户名（可留空）")
        }));
        self.source_password_input = Some(cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("密码（可留空）")
                .masked(true)
        }));
    }


    /// 从输入框读数后添加 WebDAV 媒体库。
    fn read_and_add_webdav(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(input) = &self.dav_url_input {
            self.dav_url = input.read(cx).value().to_string();
        }
        if let Some(input) = &self.dav_user_input {
            self.dav_user = input.read(cx).value().to_string();
        }
        if let Some(input) = &self.dav_password_input {
            self.dav_password = input.read(cx).value().to_string();
        }
        let _ = window;
        self.add_webdav_library(cx);
    }

    /// 添加媒体库面板：本地 / WebDAV 两个 Tab。
    fn render_add_panel(
        &self,
        colors: gpui_kit::component::ThemeColor,
        width: Pixels,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if !self.add_tab_webdav {
            return div()
                .flex()
                .flex_col()
                .gap_2()
                .w(width)
                .p_3()
                .rounded_md()
                .bg(colors.secondary)
                .child(
                    div()
                        .text_xs()
                        .text_color(colors.muted_foreground)
                        .child("选择一个本地文件夹作为媒体库"),
                )
                .child(
                    Button::new("pick-local-folder")
                        .primary()
                        .label("选择文件夹")
                        .on_click(cx.listener(|this, _, _, cx| this.add_library(cx))),
                )
                .into_any_element();
        }

        let mut panel = div()
            .flex()
            .flex_col()
            .gap_3()
            .w(width)
            .p_3()
            .rounded_md()
            .bg(colors.secondary);

        // ── 已登记的源 ──
        if self.sources.is_empty() {
            panel = panel.child(
                div()
                    .text_xs()
                    .text_color(colors.muted_foreground)
                    .child("还没有 WebDAV 源。先登记一个源（服务器地址 + 账号密码），之后可以浏览它并勾选文件夹。"),
            );
        } else {
            let mut rows = div().flex().flex_col().gap_2();
            for source in &self.sources {
                let id = source.id;
                let source_for_open = source.clone();
                rows = rows.child(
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
                            Button::new(format!("browse-source-{id}"))
                                .primary()
                                .label("浏览并添加")
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.open_browser(source_for_open.clone(), cx);
                                })),
                        )
                        .child(
                            Button::new(format!("delete-source-{id}"))
                                .outline()
                                .label("删除")
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.delete_source(id, cx);
                                })),
                        ),
                );
            }
            panel = panel.child(rows);
        }

        // ── 添加新源：折叠表单 ──
        panel = panel.child(
            Button::new("toggle-source-form")
                .when(self.show_source_form, |this| this.outline())
                .when(!self.show_source_form, |this| this.primary())
                .label(if self.show_source_form { "收起" } else { "添加新源" })
                .on_click(cx.listener(|this, _, _, cx| {
                    this.show_source_form = !this.show_source_form;
                    cx.notify();
                })),
        );

        if self.show_source_form {
            let mut form = div()
                .flex()
                .flex_col()
                .gap_2()
                .p_3()
                .rounded_md()
                .border_1()
                .border_color(colors.border)
                .child(
                    div()
                        .text_xs()
                        .text_color(colors.muted_foreground)
                        .child("填到目录根即可，例如 http://127.0.0.1:5244/dav/QuarkDrive"),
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
                                .child("地址"),
                        )
                        .children(self.source_url_input.as_ref().map(|input| Input::new(input))),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .gap_3()
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_1()
                                .flex_1()
                                .min_w(px(0.0))
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(colors.muted_foreground)
                                        .child("用户名"),
                                )
                                .children(
                                    self.source_user_input.as_ref().map(|input| Input::new(input)),
                                ),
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
                                        .text_xs()
                                        .text_color(colors.muted_foreground)
                                        .child("密码"),
                                )
                                .children(
                                    self.source_password_input
                                        .as_ref()
                                        .map(|input| Input::new(input)),
                                ),
                        ),
                )
                .child(
                    Button::new("save-source")
                        .primary()
                        .label("保存源")
                        .on_click(cx.listener(|this, _, _, cx| this.save_source(cx))),
                );
            form = form.child(
                div()
                    .text_xs()
                    .text_color(colors.muted_foreground)
                    .child("提示：保存后点「浏览并添加」，进入目标文件夹后勾选它。"),
            );
            panel = panel.child(form);
        }

        // ── 手动填地址（高级，保留原有能力） ──
        panel = panel.child(
            Button::new("toggle-manual-form")
                .when(self.show_manual_form, |this| this.outline())
                .when(!self.show_manual_form, |this| this.outline())
                .label(if self.show_manual_form {
                    "收起手动添加"
                } else {
                    "手动填写目录地址"
                })
                .on_click(cx.listener(|this, _, _, cx| {
                    this.show_manual_form = !this.show_manual_form;
                    cx.notify();
                })),
        );

        if self.show_manual_form {
            let manual = div()
                .flex()
                .flex_col()
                .gap_2()
                .p_3()
                .rounded_md()
                .border_1()
                .border_color(colors.border)
                .child(
                    div()
                        .text_xs()
                        .text_color(colors.muted_foreground)
                        .child("直接填某个目录的完整地址，例如 .../QuarkDrive/电影"),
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
                                .child("地址"),
                        )
                        .children(self.dav_url_input.as_ref().map(|input| Input::new(input))),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .gap_3()
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_1()
                                .flex_1()
                                .min_w(px(0.0))
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(colors.muted_foreground)
                                        .child("用户名"),
                                )
                                .children(self.dav_user_input.as_ref().map(|input| Input::new(input))),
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
                                        .text_xs()
                                        .text_color(colors.muted_foreground)
                                        .child("密码"),
                                )
                                .children(
                                    self.dav_password_input
                                        .as_ref()
                                        .map(|input| Input::new(input)),
                                ),
                        ),
                )
                .child(
                    Button::new("add-webdav")
                        .primary()
                        .label("添加 WebDAV 媒体库")
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.read_and_add_webdav(window, cx);
                        })),
                );
            panel = panel.child(manual);
        }

        // ── 正在浏览：面包屑 + 子目录勾选 ──
        if let Some(browse) = &self.browsing {
            panel = panel.child(self.render_browser(browse, colors, cx));
        }

        panel.into_any_element()
    }

    /// 目录浏览器：面包屑 + 子目录勾选列表。
    fn render_browser(
        &self,
        browse: &BrowseState,
        colors: gpui_kit::component::ThemeColor,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut crumbs = div().flex().flex_row().items_center().flex_wrap().gap_1();
        for (index, (label, _)) in browse.crumbs.iter().enumerate() {
            let is_last = index + 1 == browse.crumbs.len();
            let label = label.clone();
            let crumb = div()
                .id(("crumb", index as u64))
                .text_xs()
                .when(is_last, |this| {
                    this.text_color(colors.foreground)
                        .font_weight(FontWeight::MEDIUM)
                })
                .when(!is_last, |this| {
                    this.text_color(colors.muted_foreground)
                        .cursor_pointer()
                        .hover(|this| this.text_color(colors.foreground))
                })
                .when(!is_last, |this| {
                    this.on_click(cx.listener(move |this, _, _, cx| {
                        this.browse_to(index, cx);
                    }))
                })
                .child(label);
            crumbs = crumbs.child(crumb);
            if !is_last {
                crumbs = crumbs.child(
                    div()
                        .text_xs()
                        .text_color(colors.muted_foreground)
                        .child("/"),
                );
            }
        }

        let mut body = div().flex().flex_col().gap_2().p_3().rounded_md()
            .border_1()
            .border_color(colors.border)
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(colors.foreground)
                            .child(format!("浏览：{}", browse.source.name)),
                    )
                    .child(crumbs),
            );

        if browse.loading {
            body = body.child(
                div()
                    .text_xs()
                    .text_color(colors.muted_foreground)
                    .child("正在读取目录…"),
            );
        } else if let Some(error) = &browse.error {
            body = body.child(
                div()
                    .text_xs()
                    .text_color(colors.danger)
                    .child(error.clone()),
            );
        } else if browse.entries.is_empty() {
            body = body.child(
                div()
                    .text_xs()
                    .text_color(colors.muted_foreground)
                    .child("这个目录下没有子文件夹"),
            );
        } else {
            // 目录列表限高并内部滚动，避免撑爆整页。
            let mut rows = div().flex().flex_col().gap_1();
            for entry in &browse.entries {
                let url = entry.path.clone();
                let url_for_toggle = url.clone();
                let checked = browse.selected.contains(&url);
                let name = entry.name.clone();
                let entry_for_enter = entry.clone();
                let has_children_hint = entry.is_dir;

                let mut row = div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .hover(|this| this.bg(colors.background))
                    .child(Checkbox::new(format!("pick-{url}"))
                        .checked(checked)
                        .on_click(cx.listener(move |this, checked: &bool, _, cx| {
                            this.toggle_selected(&url_for_toggle, *checked, cx);
                        })))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(colors.foreground)
                                    .truncate()
                                    .child(name),
                            ),
                    );

                if has_children_hint {
                    row = row.child(
                        Button::new(format!("enter-{url}"))
                            .outline()
                            .label("进入")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.browse_into(entry_for_enter.clone(), cx);
                            })),
                    );
                }
                rows = rows.child(row);
            }

            let scroller = div()
                .id("browse-scroll")
                .max_h(px(320.0))
                .overflow_y_scroll()
                .child(rows);

            body = body.child(scroller);
        }

        body = body.child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap_3()
                .child(
                    div()
                        .text_xs()
                        .text_color(colors.muted_foreground)
                        .child(format!("已选 {} 个", browse.selected.len())),
                )
                .child(
                    Button::new("add-selected")
                        .primary()
                        .label("添加为媒体库")
                        .disabled(browse.selected.is_empty())
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.add_selected_libraries(cx);
                        })),
                )
                .child(
                    Button::new("close-browser")
                        .outline()
                        .label("关闭浏览")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.browsing = None;
                            cx.notify();
                        })),
                ),
        );

        body.into_any_element()
    }

    /// TMDB 配置面板（点击「配置」后展开）。
    fn render_tmdb_panel(
        &self,
        colors: gpui_kit::component::ThemeColor,
        width: Pixels,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        div()
            .flex()
            .flex_col()
            .gap_3()
            .w(width)
            .p_3()
            .rounded_md()
            .bg(colors.secondary)
            .child(
                div()
                    .text_xs()
                    .text_color(colors.muted_foreground)
                    .child("API 读取访问令牌（themoviedb.org → 设置 → API → 读取访问令牌）"),
            )
            .child(
                div()
                    .w_full()
                    .children(self.token_input.as_ref().map(|input| Input::new(input))),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(colors.muted_foreground)
                    .child("HTTP 代理（API 与图片下载都会走它，可留空）"),
            )
            .child(
                div()
                    .w_full()
                    .children(self.proxy_input.as_ref().map(|input| Input::new(input))),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .child(
                        Button::new("save-scrape")
                            .primary()
                            .label("保存")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.read_and_save_scrape(window, cx);
                            })),
                    )
                    .child(
                        Button::new("test-scrape")
                            .outline()
                            .label("测试 TMDB")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.test_connection(cx);
                            })),
                    )
                    .children(self.ping_result.as_ref().map(|result| {
                        div()
                            .text_xs()
                            .text_color(colors.muted_foreground)
                            .child(result.clone())
                    })),
            )
            .into_any_element()
    }

    /// 从输入框读回值并保存 TMDB 配置。
    fn read_and_save_scrape(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(input) = &self.token_input {
            self.scrape.token = input.read(cx).value().to_string();
        }
        if let Some(input) = &self.proxy_input {
            self.scrape.proxy = Some(input.read(cx).value().to_string());
        }
        let _ = window;
        self.save_scrape(cx);
    }

}

impl Render for SettingsPage {

    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // 输入框需要 window，首次渲染时创建。
        self.ensure_inputs(window, cx);

        let colors = cx.theme().colors;
        let inner = page_inner(window);
        let card_inner = inset_width(inner, 20.0);
        let row_inner = inset_width(card_inner, 16.0);
        let libraries = self.libraries.clone();
        let counts = self.counts.clone();
        let summaries = self.summaries.clone();
        let confirm_delete = self.confirm_delete;

        let mut list = div().flex().flex_col().gap_3();
        if libraries.is_empty() {
            list = list.child(
                div()
                    .text_sm()
                    .text_color(colors.muted_foreground)
                    .child("还没有媒体库，点击右上角「添加媒体库」选择一个本地文件夹"),
            );
        }

        for library in &libraries {
            let id = library.id;
            let count = counts.get(&id).copied().unwrap_or(0);
            let is_scanning = self.scanning.contains_key(&id);
            let summary = summaries.get(&id);

            let mut stats = format!("{count} 个视频");
            if let Some(summary) = summary {
                stats.push_str(&format!(
                    "    |    上次扫描：共 {} 个文件，新增 {} · 更新 {} · 删除 {} · 失败 {} · {:.1}s",
                    summary.total,
                    summary.added,
                    summary.updated,
                    summary.removed,
                    summary.failed,
                    summary.elapsed_ms as f64 / 1000.0
                ));
            }

            let library_for_scan = library.clone();
            let scan_button = Button::new(format!("scan-{id}"))
                .primary()
                .label(if is_scanning { "扫描中…" } else { "扫描" })
                .disabled(is_scanning)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.start_scan(library_for_scan.clone(), cx);
                }));

            let delete_controls = if confirm_delete == Some(id) {
                div()
                    .flex()
                    .flex_row()
                    .gap_1()
                    .child(
                        Button::new(format!("cancel-{id}"))
                            .outline()
                            .label("取消")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.confirm_delete = None;
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new(format!("confirm-{id}"))
                            .danger()
                            .label("确认删除")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.delete_library(id, cx);
                            })),
                    )
                    .into_any_element()
            } else {
                Button::new(format!("delete-{id}"))
                    .outline()
                    .label("删除")
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.confirm_delete = Some(id);
                        cx.notify();
                    }))
                    .into_any_element()
            };

            let row = div()
                .flex()
                .flex_col()
                .gap_3()
                .p_4()
                .w(card_inner)
                .rounded_md()
                .border_1()
                .border_color(colors.border)
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap_4()
                        .w(row_inner)
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_1()
                                .min_w(px(0.0))
                                .max_w(row_inner - px(220.0))
                                .child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .gap_2()
                                        .child(
                                            div()
                                                .text_base()
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(colors.foreground)
                                                .child(library.name.clone()),
                                        )
                                        .when(library.hidden, |this| {
                                            this.child(
                                                div()
                                                    .px_1p5()
                                                    .py_0p5()
                                                    .rounded_sm()
                                                    .bg(colors.warning)
                                                    .text_xs()
                                                    .text_color(colors.background)
                                                    .child("已隐藏"),
                                            )
                                        }),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(colors.muted_foreground)
                                        .truncate()
                                        .child(library.path.clone()),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(colors.muted_foreground)
                                        .child(stats),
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
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .gap_2()
                                        .child(
                                            div()
                                                .text_xs()
                                                .text_color(colors.muted_foreground)
                                                .child("隐藏"),
                                        )
                                        .child(
                                            Switch::new(format!("hide-{id}"))
                                                .checked(library.hidden)
                                                .on_click(cx.listener(
                                                    move |this, checked: &bool, _, cx| {
                                                        this.toggle_hidden(id, *checked, cx);
                                                    },
                                                )),
                                        ),
                                )
                                .child(scan_button)
                                .child(delete_controls),
                        ),
                )
                .children(self.render_scan_panel(id, colors, row_inner));

            list = list.child(row);
        }

        let error = self.error.as_ref().map(|message| {
            div()
                .p_2()
                .rounded_md()
                .border_1()
                .border_color(colors.danger)
                .text_sm()
                .text_color(colors.danger)
                .child(message.clone())
                .into_any_element()
        });

        let notice = self.notice.as_ref().map(|message| {
            div()
                .p_2()
                .rounded_md()
                .border_1()
                .border_color(colors.warning)
                .text_sm()
                .text_color(colors.warning)
                .child(message.clone())
                .into_any_element()
        });

        div()
            .relative()
            .size_full()
            .child(
                div()
                    .id("settings-scroll")
                    .flex()
                    .flex_col()
                    .items_stretch()
                    .size_full()
                    .track_scroll(&self.scroll)
                    .overflow_y_scroll()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_6()
                            .w(inner)
                            .mx_8()
                            .my_8()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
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
                                    .child("管理媒体库与扫描"),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_4()
                            .p_5()
                            .w(inner)
                            .rounded_lg()
                            .border_1()
                            .border_color(colors.border)
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .justify_between()
                                    .gap_4()
                                    .w(card_inner)
                                    .child(
                                        div()
                                            .flex()
                                            .flex_col()
                                            .gap_1()
                                            .child(
                                                div()
                                                    .text_lg()
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(colors.foreground)
                                                    .child("媒体库"),
                                            )
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .text_color(colors.muted_foreground)
                                                    .child("每个媒体库可以单独扫描，统计信息如下"),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .flex_row()
                                            .gap_2()
                                            .child(
                                                Button::new("tab-local")
                                                    .label("本地")
                                                    .when(!self.add_tab_webdav, |this| this.primary())
                                                    .when(self.add_tab_webdav, |this| this.outline())
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        this.add_tab_webdav = false;
                                                        cx.notify();
                                                    })),
                                            )
                                            .child(
                                                Button::new("tab-webdav")
                                                    .label("WebDAV")
                                                    .when(self.add_tab_webdav, |this| this.primary())
                                                    .when(!self.add_tab_webdav, |this| this.outline())
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        this.add_tab_webdav = true;
                                                        cx.notify();
                                                    })),
                                            ),
                                    ),
                            )
                            .child(self.render_add_panel(colors, card_inner, cx))
                            .children(error)
                            .children(notice)
                            .child(list),
                    )
                    .child(
                        // ── TMDB 搜刮：入口按钮 + 可折叠面板 ──
                        div()
                            .flex()
                            .flex_col()
                            .gap_4()
                            .p_5()
                            .w(inner)
                            .rounded_lg()
                            .border_1()
                            .border_color(colors.border)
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
                                            .flex_col()
                                            .gap_1()
                                            .child(
                                                div()
                                                    .text_lg()
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(colors.foreground)
                                                    .child("TMDB 搜刮"),
                                            )
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .text_color(colors.muted_foreground)
                                                    .child(if self.scrape.is_enabled() {
                                                        "已配置，扫描时会自动匹配影片信息"
                                                    } else {
                                                        "未配置，扫描时只索引文件名"
                                                    }),
                                            ),
                                    )
                                    .child(
                                        Button::new("toggle-tmdb")
                                            .when(self.show_tmdb_panel, |this| this.outline())
                                            .when(!self.show_tmdb_panel, |this| this.primary())
                                            .label(if self.show_tmdb_panel { "收起" } else { "配置" })
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.show_tmdb_panel = !this.show_tmdb_panel;
                                                cx.notify();
                                            })),
                                    ),
                            )
                            .children(self.show_tmdb_panel.then(|| {
                                self.render_tmdb_panel(colors, card_inner, cx)
                            })),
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
