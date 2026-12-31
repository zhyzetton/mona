pub mod formats;
pub mod group;
pub mod indexer;
pub mod scraper;
pub mod subtitle;

#[cfg(test)]
mod e2e;
#[cfg(test)]
mod folder_e2e;
pub mod probe;
pub mod thumbnail;

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use sqlx::SqlitePool;
use thiserror::Error;
use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::Semaphore;
use tokio::task::JoinSet;

use crate::models::{Library, MediaType};
use crate::repository::media::{self, ExistingFile, FileRecord};
use crate::storage::{backend_for, StorageBackend, StorageEntry, StorageError};

use probe::{ContainerProbe, MediaMetadata, MediaProbe};

/// 扫描过程中推送给 UI 的事件。
#[derive(Debug, Clone)]
#[allow(dead_code)]
pub enum ScanEvent {
    /// 开始枚举目录。
    Scanning,
    /// 已发现文件，进入后续阶段。
    Started { total: usize },
    /// `stage` 用于向用户说明当前在做哪一步（探测 / 缩略图 / 入库）。
    Progress {
        stage: &'static str,
        done: usize,
        total: usize,
        current: String,
    },
    FileFailed { path: String, reason: String },
    Warning(String),
    Finished(ScanSummary),
    Failed(String),
}

#[derive(Debug, Clone, Default)]
#[allow(dead_code)]
pub struct ScanSummary {
    pub total: usize,
    pub added: usize,
    pub updated: usize,
    pub removed: usize,
    pub failed: usize,
    pub elapsed_ms: u128,
}

#[derive(Debug, Error)]
pub enum ScanError {
    #[error(transparent)]
    Storage(#[from] StorageError),
    #[error(transparent)]
    Db(#[from] sqlx::Error),
}

/// 存储无关的扫描器：只通过 `StorageBackend` 列目录，通过 `MediaProbe` 取元数据。
pub struct Scanner {
    pool: SqlitePool,
    probe: Arc<dyn MediaProbe>,
    thumb_dir: PathBuf,
}

impl Scanner {
    pub fn new(
        pool: SqlitePool,
        probe: Arc<dyn MediaProbe>,
        thumb_dir: impl Into<PathBuf>,
    ) -> Self {
        Self {
            pool,
            probe,
            thumb_dir: thumb_dir.into(),
        }
    }

    /// 使用内置的容器头解析器构建扫描器（无外部依赖）。
    pub fn new_embedded(pool: SqlitePool) -> Self {
        Self::new(
            pool,
            Arc::new(ContainerProbe),
            crate::db::thumbnails_dir(),
        )
    }

    /// 执行扫描并通过 `events` 汇报进度；结束时一定发送 `Finished` 或 `Failed`。
    pub async fn run(&self, library: &Library, events: UnboundedSender<ScanEvent>) {
        match self.scan(library, events.clone()).await {
            Ok(summary) => {
                let _ = events.send(ScanEvent::Finished(summary));
            }
            Err(err) => {
                let _ = events.send(ScanEvent::Failed(err.to_string()));
            }
        }
    }

    async fn scan(
        &self,
        library: &Library,
        events: UnboundedSender<ScanEvent>,
    ) -> Result<ScanSummary, ScanError> {
        let started = Instant::now();
        // Arc 而非 Box：探测任务需要把后端共享进异步任务。
        let backend: Arc<dyn StorageBackend> = Arc::from(backend_for(library)?);
        let _ = events.send(ScanEvent::Scanning);
        let (discovered, warnings) = collect_videos(backend.as_ref(), &events).await?;

        for warning in &warnings {
            let _ = events.send(ScanEvent::Warning(warning.clone()));
        }

        let total = discovered.len();
        let _ = events.send(ScanEvent::Started { total });

        let existing = media::existing_files(&self.pool, library.id).await?;
        let existing_by_key: HashMap<String, ExistingFile> = existing
            .iter()
            .map(|file| (path_key(&file.path), file.clone()))
            .collect();
        // 文件路径 → 已搜刮条目的 (tmdb_id, metadata_source)，增量搜刮判断用。
        let scraped_files: HashMap<String, (Option<i64>, String)> =
            sqlx::query_as::<_, (String, Option<i64>, Option<String>)>(
                "SELECT f.path, mi.tmdb_id, COALESCE(mi.metadata_source, 'tmdb')
                 FROM media_items mi JOIN files f ON f.id = mi.file_id
                 WHERE mi.library_id = ?1",
            )
            .bind(library.id)
            .fetch_all(&self.pool)
            .await?
            .into_iter()
            .map(|(path, tmdb_id, source)| {
                (path_key(&path), (tmdb_id, source.unwrap_or_else(|| "tmdb".to_owned())))
            })
            .collect();
        let episode_seasons: HashMap<String, Option<i64>> =
            media::episode_seasons_by_path(&self.pool, library.id)
                .await?
                .into_iter()
                .map(|(path, season)| (path_key(&path), season))
                .collect();

        // 只对新增或 size/mtime 变化的文件读容器头。
        // 远端文件用 Range 请求只拉几百 KB，代价可控。
        let mut probe_targets = Vec::new();
        for (index, item) in discovered.iter().enumerate() {
            let needs_probe = match existing_by_key.get(&path_key(&item.entry.path)) {
                None => true,
                Some(old) => {
                    old.size != item.entry.size as i64 || old.mtime != item.entry.modified
                }
            };
            if needs_probe {
                probe_targets.push(index);
            }
        }

        let probe_results = self
            .probe_many(backend.clone(), &discovered, &probe_targets, &events)
            .await;
        let thumb_results = self.generate_thumbnails(&discovered, &events).await;

        // 按「作品」分组：搜刮与建树都以作品为单位，而不是逐文件。
        let media_type = library.effective_media_type();
        let scanned_files: Vec<group::ScannedFile> = discovered
            .iter()
            .map(|item| group::ScannedFile {
                path: item.entry.path.clone(),
                name: item.entry.name.clone(),
                size: item.entry.size,
                modified: item.entry.modified,
                relative_dir: item.relative_dir.clone(),
            })
            .collect();
        let works = group::group_files_in(
            scanned_files,
            media_type,
            group::library_root_title(&library.path).as_deref(),
        );

        let scraper = self.build_scraper(library).await?;
        let mut summary = ScanSummary {
            total,
            ..Default::default()
        };
        let mut discovered_keys: HashSet<String> = HashSet::with_capacity(total);

        // 文件索引：path -> 本次扫描的条目下标（用于取探测结果与封面）。
        let index_by_path: HashMap<String, usize> = discovered
            .iter()
            .enumerate()
            .map(|(index, item)| (path_key(&item.entry.path), index))
            .collect();

        let work_total = works.len();
        // 先处理正片作品，再处理从作品目录拆出的子作品（动画库的剧场版/番外），
        // 这样子作品入库时能拿到正片作品的根节点 id 并挂到它下面。
        let ordered: Vec<&group::WorkGroup> = works
            .iter()
            .filter(|work| work.parent_key.is_none())
            .chain(works.iter().filter(|work| work.parent_key.is_some()))
            .collect();
        let mut root_ids: HashMap<String, i64> = HashMap::new();
        let mut tx = self.pool.begin().await?;

        for (work_index, work) in ordered.iter().enumerate() {
            let rows = self
                .upsert_work_files(
                    &mut tx,
                    library,
                    work,
                    &discovered,
                    &index_by_path,
                    &probe_results,
                    &existing_by_key,
                    &thumb_results,
                    &mut summary,
                )
                .await?;
            let file_ids: Vec<i64> = rows.iter().map(|(id, _, _)| *id).collect();

            for file in &work.files {
                discovered_keys.insert(path_key(&file.path));
            }

            // 增量搜刮：作品里所有文件都没变化（大小/修改时间一致）、
            // 且其中至少一个文件已有 tmdb_id 时，跳过联网搜索，沿用库里元数据。
            // 允许花絮/PV 这类没有 tmdb_id 的文件存在（电影带的 extras）。
            let all_unchanged = work.files.iter().all(|file| {
                let key = path_key(&file.path);
                existing_by_key
                    .get(&key)
                    .is_some_and(|old| old.size == file.size as i64 && old.mtime == file.modified)
            });
            let any_scraped = work.files.iter().any(|file| {
                scraped_files
                    .get(&path_key(&file.path))
                    .is_some_and(|(tmdb_id, source)| {
                        if library.metadata_source == crate::models::MetadataSource::Bangumi {
                            // Bangumi 主源的作品（或源设置变更前的旧数据）需要重新搜刮。
                            source == "bangumi"
                        } else {
                            tmdb_id.is_some() && source == "tmdb"
                        }
                    })
            });
            let mut unchanged = all_unchanged && any_scraped;
            // 文件没变但已入库分集的季号与当前目录解析结果不一致（历史归季错误）时，
            // 不能跳过，需要重新入库把分集挪到正确的季下。
            if unchanged
                && media_type != MediaType::Variety
                && has_misplaced_episode_seasons(work, &episode_seasons)
            {
                unchanged = false;
            }

            // 子作品挂到正片作品下（正片本轮刚搜刮或沿用已有根节点）。
            let parent_id = work
                .parent_key
                .as_ref()
                .and_then(|key| root_ids.get(key).copied());

            // 子作品即使文件没变化，也要确认它已作为独立条目挂在父作品下：
            // 旧版本里它们可能还是独立根条目，或者被并进了正片的季树。
            // 前者就地补 parent_id，后者必须重新搜刮整理。
            if unchanged {
                if let (Some(_), Some(parent_id)) = (&work.parent_key, parent_id) {
                    if let Some(first_file) = file_ids.first().copied() {
                        unchanged =
                            indexer::ensure_child_link(&mut tx, first_file, parent_id).await?;
                    }
                }
            }

            let scraped = if unchanged {
                None
            } else {
                match &scraper {
                    Some(scraper) => {
                        self.scrape_and_index(
                            &mut tx,
                            library,
                            work,
                            media_type,
                            &file_ids,
                            parent_id,
                            scraper,
                            &events,
                        )
                        .await?
                    }
                    None => None,
                }
            };

            if scraped.is_none() && !unchanged {
                // 未搜刮（演唱会/私人视频/无令牌/搜刮失败）：沿用逐文件入库。
                indexer::write_unscraped(
                    &mut tx,
                    library.id,
                    &indexer::UnscrapedWork {
                        group: work,
                        media_type,
                        rows: rows.clone(),
                    },
                )
                .await?;
            }

            // 记下正片作品的根节点 id，供后续子作品挂载。
            if work.parent_key.is_none() && scraped.is_some() {
                if let Some(id) = scraped {
                    root_ids.insert(work.key.clone(), id);
                }
            } else if work.parent_key.is_none() && media_type == MediaType::Anime {
                if let Some(&first_file) = file_ids.first() {
                    if let Ok(Some(id)) =
                        media::series_root_for_file(&mut tx, first_file).await
                    {
                        root_ids.insert(work.key.clone(), id);
                    }
                }
            }

            // 进度按「作品」推进；每个作品可能包含搜刮 + 建树 + 入库，
            // 用同一个计数避免进度条中途回退。
            let _ = events.send(ScanEvent::Progress {
                stage: if scraped.is_some() {
                    "搜刮入库"
                } else if unchanged {
                    "跳过（未变化）"
                } else {
                    "入库"
                },
                done: work_index + 1,
                total: work_total,
                current: work.title.clone(),
            });

            // 一次性提交：分批提交在 SQLite + WAL 下会出现提交丢失，
            // 而单库扫描的作品数不多（几十到几百），整体提交更可靠。
        }
        tx.commit().await?;


        // 有目录读取失败时不做删除清理，避免临时不可访问导致误删。
        if warnings.is_empty() {
            let stale: Vec<i64> = existing
                .iter()
                .filter(|file| !discovered_keys.contains(&path_key(&file.path)))
                .map(|file| file.id)
                .collect();
            if !stale.is_empty() {
                let mut tx = self.pool.begin().await?;
                media::remove_files(&mut tx, &stale).await?;
                tx.commit().await?;
                summary.removed = stale.len();
            }

            // 搜索失败或分组变化后，可能留下没有分集/没有文件的空作品节点。
            // 它们在首页/分类页会显示成一张空海报，需要清掉。
            let mut tx = self.pool.begin().await?;
            let orphans = media::remove_empty_works(&mut tx, library.id).await?;
            tx.commit().await?;
            if orphans > 0 {
                let _ = events.send(ScanEvent::Warning(format!(
                    "清理了 {orphans} 个没有分集作品的空条目"
                )));
            }
        } else if !existing.is_empty() {
            let _ = events.send(ScanEvent::Warning(
                "部分目录读取失败，本次跳过“删除已消失文件”的清理".to_owned(),
            ));
        }

        summary.elapsed_ms = started.elapsed().as_millis();
        Ok(summary)
    }

    /// 按配置构建搜刮器；媒体库关闭搜刮或未配置令牌时返回 None。
    ///
    /// `libraries.scrape` 是建库时写入的意图（本地库默认不搜刮），
    /// 但之前从未被读取过，导致本地库只要配了 TMDB 令牌也会去搜刮。
    async fn build_scraper(&self, library: &Library) -> Result<Option<scraper::Scraper>, ScanError> {
        if !library.scrape {
            return Ok(None);
        }
        let settings = crate::repository::settings::load_scrape_settings(&self.pool).await?;
        let has_tmdb = settings.is_enabled();
        if !has_tmdb && library.metadata_source != crate::models::MetadataSource::Bangumi {
            return Ok(None);
        }
        Ok(Some(scraper::Scraper::new(
            &settings,
            crate::db::images_dir(),
        )))
    }

    /// 把作品的每个文件写入 files 表，返回对应的 file_id 列表。
    #[allow(clippy::too_many_arguments)]
    async fn upsert_work_files(
        &self,
        tx: &mut sqlx::SqliteConnection,
        library: &Library,
        work: &group::WorkGroup,
        discovered: &[DiscoveredFile],
        index_by_path: &HashMap<String, usize>,
        probe_results: &HashMap<usize, Result<MediaMetadata, String>>,
        existing_by_key: &HashMap<String, ExistingFile>,
        thumb_results: &HashMap<usize, Option<String>>,
        summary: &mut ScanSummary,
    ) -> Result<Vec<(i64, Option<String>, Option<String>)>, ScanError> {
        let mut rows = Vec::with_capacity(work.files.len());

        for file in &work.files {
            let key = path_key(&file.path);
            let index = index_by_path.get(&key).copied();
            let old = existing_by_key.get(&key);

            let mut metadata = MediaMetadata::default();
            if let Some(index) = index {
                if let Some(result) = probe_results.get(&index) {
                    // 无法识别的容器（avi/rmvb 等）只是没有时长/分辨率，
                    // 不算扫描失败——文件本身已正常入库。
                    if let Ok(meta) = result {
                        metadata = meta.clone();
                    }
                }
            }
            if metadata.duration_secs.is_none() {
                if let Some(old) = old {
                    metadata.duration_secs = old.duration;
                    metadata.width = old.width;
                    metadata.height = old.height;
                }
            }

            let format = formats::extension(&file.name).unwrap_or_default();
            let resolution = metadata
                .resolution()
                .or_else(|| old.and_then(|old| old.resolution.clone()));
            // 字幕优先用本次扫描匹配到的，其次沿用旧记录。
            let subtitle = index
                .and_then(|index| discovered.get(index))
                .and_then(|item| item.subtitle.clone())
                .or_else(|| old.and_then(|old| old.subtitle_path.clone()));
            let subtitle_opt = subtitle;

            let record = FileRecord {
                library_id: library.id,
                path: &file.path,
                storage_type: library.storage_type,
                size: file.size as i64,
                duration: metadata.duration_secs,
                resolution: resolution.as_deref(),
                format: &format,
                mtime: file.modified,
                width: metadata.width,
                height: metadata.height,
                subtitle_path: subtitle_opt.as_deref(),
            };

            // 缩略图用文件所在目录里匹配到的封面。
            let thumb_path = index
                .and_then(|index| thumb_results.get(&index).cloned().flatten());

            let file_id = media::upsert_file(tx, &record).await?;
            if file_id == 0 { println!("[upsert] 返回 0: {}", file.path); }

            if old.is_some() {
                summary.updated += 1;
            } else {
                summary.added += 1;
            }

            // 本地同名封面与缩略图，供未搜刮路径写库使用。
            let local_poster = index
                .and_then(|index| discovered.get(index))
                .and_then(|item| item.poster.clone());
            rows.push((file_id, local_poster, thumb_path));
        }

        Ok(rows)
    }

    /// 搜刮一个作品并建树。返回 None 表示没有搜刮（未配置或未匹配到）。
    #[allow(clippy::too_many_arguments)]
    async fn scrape_and_index(
        &self,
        tx: &mut sqlx::SqliteConnection,
        library: &Library,
        work: &group::WorkGroup,
        media_type: MediaType,
        file_ids: &[i64],
        parent_id: Option<i64>,
        scraper: &scraper::Scraper,
        events: &UnboundedSender<ScanEvent>,
    ) -> Result<Option<i64>, ScanError> {
        let Some(kind) = work.tmdb_kind(media_type) else {
            return Ok(None);
        };
        if work.title.trim().is_empty() {
            return Ok(None);
        }

        // Bangumi 主源：先搜 Bangumi 标题/简介/海报/分集文本，再用 TMDB 补每集截图与横幅背景；
        // Bangumi 没匹配到再退回纯 TMDB。电影/剧集/动画/综艺统一适用。
        if library.metadata_source == crate::models::MetadataSource::Bangumi
            && !matches!(media_type, crate::models::MediaType::Concert)
        {
            if let Some((detail, poster, poster_thumb, backdrop, bgm)) = scraper
                .scrape_bangumi_primary(work, kind, media_type)
                .await
            {
                let id = indexer::write_scraped(
                    tx,
                    library.id,
                    &indexer::ScrapedWork {
                        group: work,
                        detail: &detail,
                        media_type,
                        file_ids: file_ids.to_vec(),
                        poster_path: poster,
                        poster_thumb_path: poster_thumb,
                        backdrop_path: backdrop,
                        parent_id,
                        metadata_source: crate::models::MetadataSource::Bangumi,
                        bangumi: Some(&bgm),
                    },
                )
                .await?;
                return Ok(Some(id));
            }
        }

        if !scraper.has_tmdb_token() {
            return Ok(None);
        }

        // 先按首选接口搜；搜不到时再试另一个接口。
        //
        // 两种情况都很常见，靠猜「这是电影还是剧集」会经常猜错：
        // - `排球少年！！垃圾场决战.2024.mkv` 名字里没有「剧场版」，却是电影；
        // - `银魂-三叶篇01.mp4` 名字像电影，其实 TMDB 只有 TV 条目。
        // 与其把判定规则堆得越来越长，不如两个接口都查一次——成本只有一次
        // HTTP 请求，换来的是不再依赖命名是否规范。
        let fallback_kind = match kind {
            crate::scrape::tmdb::TmdbKind::Movie => Some(crate::scrape::tmdb::TmdbKind::Tv),
            crate::scrape::tmdb::TmdbKind::Tv => Some(crate::scrape::tmdb::TmdbKind::Movie),
        };

        let mut scraped = match scraper.scrape(work, kind).await {
            Ok(found) => found,
            Err(err) => {
                let _ = events.send(ScanEvent::Warning(format!(
                    "搜刮「{}」失败: {err}",
                    work.title
                )));
                return Ok(None);
            }
        };

        if scraped.is_none() {
            // 电影接口的兜底只给「不像整季剧集」的作品用：
            // 一个作品里有多个带集号的文件，说明它是剧集，不该被当成电影。
            let episodic = work
                .files
                .iter()
                .filter(|file| file.parsed().is_episode())
                .count()
                > 1;
            let allow_fallback = match fallback_kind {
                Some(crate::scrape::tmdb::TmdbKind::Movie) => !episodic,
                _ => true,
            };

            if let Some(fallback) = fallback_kind.filter(|_| allow_fallback) {
                match scraper.scrape(work, fallback).await {
                    Ok(found) => scraped = found,
                    Err(err) => {
                        let _ = events.send(ScanEvent::Warning(format!(
                            "换接口搜刮「{}」失败: {err}",
                            work.title
                        )));
                    }
                }
            }
        }

        let Some(mut scraped) = scraped else {
            let _ = events.send(ScanEvent::Warning(format!(
                "未在 TMDB 找到「{}」，已作为未识别视频索引",
                work.title
            )));
            return Ok(None);
        };

        // 兜底：文件是多集的，但搜到的是电影条目（装不下这些分集），
        // 而剧集接口能搜到——改用剧集，避免除第一集外全部丢失。
        //
        // 典型场景：「银魂2E01/E02/E03」在 TMDB 上既有同名电影，
        // 也有 3 集的剧集；文件结构说明它对应后者。
        let numbered = work
            .files
            .iter()
            .filter(|file| file.parsed().is_episode())
            .count();
        if numbered >= 2 && scraped.detail.kind == Some(crate::scrape::tmdb::TmdbKind::Movie) {
            if let Ok(Some(tv)) = scraper
                .scrape(work, crate::scrape::tmdb::TmdbKind::Tv)
                .await
            {
                if tv.detail.kind == Some(crate::scrape::tmdb::TmdbKind::Tv) {
                    scraped = tv;
                }
            }
        }

        let id = indexer::write_scraped(
            tx,
            library.id,
            &indexer::ScrapedWork {
                group: work,
                detail: &scraped.detail,
                media_type,
                file_ids: file_ids.to_vec(),
                poster_path: scraped.poster_path.clone(),
                poster_thumb_path: scraped.poster_thumb_path.clone(),
                backdrop_path: scraped.backdrop_path.clone(),
                parent_id,
                metadata_source: crate::models::MetadataSource::Tmdb,
                bangumi: None,
            },
        )
        .await?;

        Ok(Some(id))
    }

    async fn probe_many(
        &self,
        backend: Arc<dyn StorageBackend>,
        discovered: &[DiscoveredFile],
        targets: &[usize],
        events: &UnboundedSender<ScanEvent>,
    ) -> HashMap<usize, Result<MediaMetadata, String>> {
        let mut results = HashMap::new();
        if targets.is_empty() {
            return results;
        }

        // 只读容器头，但并发过高仍会让网盘限速、本地磁盘排队。
        let concurrency = std::thread::available_parallelism()
            .map(|parallelism| (parallelism.get() / 2).clamp(2, 6))
            .unwrap_or(2);
        let semaphore = Arc::new(Semaphore::new(concurrency));
        let mut tasks = JoinSet::new();

        for &index in targets {
            let semaphore = semaphore.clone();
            let probe = self.probe.clone();
            let backend = backend.clone();
            let path = discovered[index].entry.path.clone();
            tasks.spawn(async move {
                let _permit = semaphore.acquire().await.ok();
                let result = probe
                    .probe(backend.as_ref(), &path)
                    .await
                    .map_err(|err| err.to_string());
                (index, result)
            });
        }

        let total = targets.len();
        let mut done = 0usize;
        let mut last_name = String::new();
        while let Some(joined) = tasks.join_next().await {
            match joined {
                Ok((index, result)) => {
                    results.insert(index, result);
                    last_name = formats::file_stem(&discovered[index].entry.name)
                        .unwrap_or(&discovered[index].entry.name)
                        .to_owned();
                }
                Err(err) => {
                    let _ = events.send(ScanEvent::Warning(format!("探测任务异常: {err}")));
                }
            }

            done += 1;
            let _ = events.send(ScanEvent::Progress {
                stage: "读取元数据",
                done,
                total,
                current: last_name.clone(),
            });
        }

        results
    }

    /// 为所有带封面的视频生成缩略图；已存在时直接复用。并发限制为 2，避免解码大图时内存峰值。
    async fn generate_thumbnails(
        &self,
        discovered: &[DiscoveredFile],
        events: &UnboundedSender<ScanEvent>,
    ) -> HashMap<usize, Option<String>> {
        let mut results = HashMap::new();
        let targets: Vec<usize> = discovered
            .iter()
            .enumerate()
            .filter(|(_, item)| item.poster.is_some())
            .map(|(index, _)| index)
            .collect();
        if targets.is_empty() {
            return results;
        }

        let semaphore = Arc::new(Semaphore::new(2));
        let mut tasks = JoinSet::new();
        for index in targets.iter().copied() {
            let Some(poster) = discovered[index].poster.clone() else {
                continue;
            };
            let cache_dir = self.thumb_dir.clone();
            let semaphore = semaphore.clone();
            tasks.spawn(async move {
                let _permit = semaphore.acquire().await.ok();
                let result = tokio::task::spawn_blocking(move || {
                    thumbnail::ensure_thumbnail(&poster, &cache_dir)
                })
                .await
                .ok()
                .flatten();
                (index, result)
            });
        }

        let total = targets.len();
        let mut done = 0usize;
        let mut last_name = String::new();
        while let Some(joined) = tasks.join_next().await {
            match joined {
                Ok((index, result)) => {
                    results.insert(index, result);
                    last_name = formats::file_stem(&discovered[index].entry.name)
                        .unwrap_or(&discovered[index].entry.name)
                        .to_owned();
                }
                Err(err) => {
                    let _ = events.send(ScanEvent::Warning(format!("生成缩略图失败: {err}")));
                }
            }

            done += 1;
            let _ = events.send(ScanEvent::Progress {
                stage: "生成缩略图",
                done,
                total,
                current: last_name.clone(),
            });
        }

        results
    }
}

struct DiscoveredFile {
    entry: StorageEntry,
    /// 同名封面图片的路径（如果有）。
    poster: Option<String>,
    /// 同目录匹配到的外挂字幕路径（如果有）。
    subtitle: Option<String>,
    /// 相对于库根的目录层级，用于按作品分组与解析标题。
    relative_dir: Vec<String>,
}

/// 广度优先遍历整棵目录树，收集视频文件及其同名封面。
///
/// 只要根目录不可访问就直接报错；子目录失败记录为 warning 并继续。
async fn collect_videos(
    backend: &dyn StorageBackend,
    events: &UnboundedSender<ScanEvent>,
) -> Result<(Vec<DiscoveredFile>, Vec<String>), StorageError> {
    let root = backend.root().to_owned();
    // 队列里带上「相对库根的目录层级」，供分组和标题解析使用。
    let mut queue: VecDeque<(String, Vec<String>)> = VecDeque::from([(root.clone(), Vec::new())]);
    let mut files = Vec::new();
    let mut warnings = Vec::new();
    let mut scanned_dirs = 0usize;

    while let Some((dir, dir_parts)) = queue.pop_front() {
        let entries = match backend.list_dir(&dir).await {
            Ok(entries) => entries,
            Err(err) if dir == root => return Err(err),
            Err(err) => {
                warnings.push(err.to_string());
                continue;
            }
        };

        // 枚举阶段总数未知，用已扫描目录数 + 已发现文件数作为进度。
        scanned_dirs += 1;
        let display = dir_parts
            .last()
            .cloned()
            .unwrap_or_else(|| dir.clone());
        let _ = events.send(ScanEvent::Progress {
            stage: "枚举目录",
            done: scanned_dirs,
            total: queue.len() + scanned_dirs,
            current: format!("{display}（已发现 {} 个视频）", files.len()),
        });

        // 同一目录内的图片与字幕先建索引，再匹配给视频。
        let mut posters: HashMap<String, (usize, String)> = HashMap::new();
        let mut subtitles: Vec<subtitle::SubtitleEntry> = Vec::new();
        for entry in &entries {
            if entry.is_dir {
                continue;
            }
            if subtitle::is_subtitle(&entry.name) {
                subtitles.push(subtitle::SubtitleEntry {
                    name: entry.name.clone(),
                    path: entry.path.clone(),
                });
                continue;
            }
            if !formats::is_poster(&entry.name) {
                continue;
            }
            let (Some(stem), Some(priority)) =
                (formats::file_stem(&entry.name), formats::poster_priority(&entry.name))
            else {
                continue;
            };
            let key = stem.to_lowercase();
            let should_replace = posters
                .get(&key)
                .is_none_or(|(current, _)| priority < *current);
            if should_replace {
                posters.insert(key, (priority, entry.path.clone()));
            }
        }

        // 先把本目录的视频收进来，再统一做字幕匹配。
        let mut dir_videos: Vec<StorageEntry> = Vec::new();
        for entry in entries {
            if entry.is_dir {
                let mut child_parts = dir_parts.clone();
                child_parts.push(entry.name.clone());
                queue.push_back((entry.path, child_parts));
                continue;
            }
            if formats::is_video(&entry.name) {
                dir_videos.push(entry);
            }
        }

        let probes: Vec<subtitle::VideoProbe> = dir_videos
            .iter()
            .map(|entry| {
                let parsed = crate::scrape::parse::parse(&entry.name, None);
                subtitle::VideoProbe {
                    name: entry.name.clone(),
                    season: parsed.season,
                    episode: parsed.episode,
                }
            })
            .collect();
        let matched = subtitle::match_subtitles(&probes, &subtitles);

        for (index, entry) in dir_videos.into_iter().enumerate() {
            let poster = formats::file_stem(&entry.name)
                .and_then(|stem| posters.get(&stem.to_lowercase()))
                .map(|(_, path)| path.clone());
            files.push(DiscoveredFile {
                entry,
                poster,
                subtitle: matched.get(index).cloned().flatten(),
                relative_dir: dir_parts.clone(),
            });
        }
    }

    Ok((files, warnings))
}

fn path_key(path: &str) -> String {
    if cfg!(windows) {
        path.to_lowercase()
    } else {
        path.to_owned()
    }
}

/// 只检查已是 `episode` 的文件：非分集条目（电影/未识别视频）不在表中，
/// 若把「查不到」也算不一致会导致每次扫描都重新搜刮。
fn has_misplaced_episode_seasons(
    work: &group::WorkGroup,
    stored_seasons: &HashMap<String, Option<i64>>,
) -> bool {
    work.files.iter().any(|file| {
        let parsed = file.parsed();
        if parsed.episode.is_none() {
            return false;
        }
        match stored_seasons.get(&path_key(&file.path)) {
            Some(stored) => *stored != Some(parsed.season.unwrap_or(1)),
            None => false,
        }
    })
}

/// 启动后在后台为历史数据补齐海报缩略图，并校验缓存文件是否还在
/// （缩略图目录可能被清理或迁移）。顺序执行，避免同时解码多张大图造成内存峰值。
pub fn spawn_thumbnail_backfill(pool: SqlitePool, rt: tokio::runtime::Handle) {
    rt.spawn(async move {
        let Ok(items) = media::items_with_posters(&pool).await else {
            return;
        };
        let cache_dir = crate::db::thumbnails_dir();
        for (id, poster, existing_thumb) in items {
            if existing_thumb
                .as_deref()
                .is_some_and(|path| std::path::Path::new(path).is_file())
            {
                continue;
            }

            let cache_dir = cache_dir.clone();
            let thumb = tokio::task::spawn_blocking(move || {
                thumbnail::ensure_thumbnail(&poster, &cache_dir)
            })
            .await
            .ok()
            .flatten();
            if let Some(thumb) = thumb {
                let _ = media::set_poster_thumbnail(&pool, id, &thumb).await;
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Database;
    use crate::repository::libraries;
    use probe::ProbeError;

    struct FakeProbe;

    #[async_trait::async_trait]
    impl MediaProbe for FakeProbe {
        async fn probe(
            &self,
            _backend: &dyn StorageBackend,
            _path: &str,
        ) -> Result<MediaMetadata, ProbeError> {
            Ok(MediaMetadata {
                duration_secs: Some(90),
                width: Some(1920),
                height: Some(1080),
            })
        }
    }

    fn temp_root(tag: &str) -> std::path::PathBuf {
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let unique = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        std::env::temp_dir().join(format!("mona-scan-{tag}-{}-{unique}-{seq}", std::process::id()))
    }

    async fn run_scan(
        scanner: &Scanner,
        library: &Library,
    ) -> (ScanSummary, Vec<ScanEvent>) {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        scanner.run(library, tx).await;
        let mut events = Vec::new();
        while let Ok(event) = rx.try_recv() {
            events.push(event);
        }
        let summary = events
            .iter()
            .find_map(|event| match event {
                ScanEvent::Finished(summary) => Some(summary.clone()),
                _ => None,
            })
            .expect("扫描未发送 Finished");
        (summary, events)
    }

    #[tokio::test]
    async fn scan_indexes_dedupes_and_removes() {
        let root = temp_root("pipeline");
        let nested = root.join("a");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::write(nested.join("one.mp4"), b"fake video").unwrap();
        let poster = image::RgbImage::from_fn(800, 1200, |x, y| {
            image::Rgb([(x % 256) as u8, (y % 256) as u8, 90])
        });
        poster.save(nested.join("one.jpg")).unwrap();
        std::fs::write(root.join("two.mkv"), b"fake video").unwrap();
        std::fs::write(root.join("notes.txt"), b"not a video").unwrap();

        let db_path = root.join("test.db");
        let db = Database::init(db_path.to_str().unwrap()).await.unwrap();
        let library_id = libraries::create_local(&db.pool, "test", root.to_str().unwrap())
            .await
            .unwrap();
        let library = libraries::list(&db.pool)
            .await
            .unwrap()
            .into_iter()
            .find(|library| library.id == library_id)
            .unwrap();

        let scanner = Scanner::new(
            db.pool.clone(),
            Arc::new(FakeProbe),
            root.join("thumbs"),
        );

        let (summary, events) = run_scan(&scanner, &library).await;
        assert_eq!(summary.total, 2);
        assert_eq!(summary.added, 2);
        assert_eq!(summary.failed, 0);

        // 进度必须覆盖多个阶段，而不是最后一次性跳到 100%。
        let stages: Vec<&'static str> = events
            .iter()
            .filter_map(|event| match event {
                ScanEvent::Progress { stage, .. } => Some(*stage),
                _ => None,
            })
            .collect();
        assert!(stages.len() >= 4, "进度事件过少: {stages:?}");
        for expected in ["枚举目录", "读取元数据", "生成缩略图", "入库"] {
            assert!(stages.contains(&expected), "缺少阶段 {expected}: {stages:?}");
        }
        // 阶段内的 done 应从 1 递增到 total。
        let probe_progress: Vec<usize> = events
            .iter()
            .filter_map(|event| match event {
                ScanEvent::Progress { stage, done, .. } if *stage == "读取元数据" => Some(*done),
                _ => None,
            })
            .collect();
        assert_eq!(probe_progress, vec![1, 2]);
        let videos = media::list_videos(&db.pool, library_id).await.unwrap();
        assert_eq!(videos.len(), 2, "应有两个视频: {videos:#?}");
        let one = videos
            .iter()
            .find(|video| video.title == "one")
            .unwrap_or_else(|| panic!("缺少 one，实际: {:?}", videos.iter().map(|v| &v.title).collect::<Vec<_>>()));
        assert_eq!(one.duration, Some(90));
        assert_eq!(one.width, Some(1920));
        assert_eq!(one.height, Some(1080));
        assert!(one
            .poster_path
            .as_deref()
            .is_some_and(|path| path.ends_with("one.jpg")));
        let two = videos.iter().find(|video| video.title == "two").unwrap();
        assert!(two.poster_path.is_none());
        assert_eq!(two.format, "mkv");

        // 海报墙使用缩略图，避免按原始分辨率解码。
        let thumb: Option<String> =
            sqlx::query_scalar("SELECT poster_thumb_path FROM media_items WHERE title = 'one'")
                .fetch_one(&db.pool)
                .await
                .unwrap();
        let thumb_path = std::path::PathBuf::from(thumb.expect("应生成海报缩略图"));
        assert!(thumb_path.is_file());
        let decoded = image::ImageReader::open(&thumb_path)
            .unwrap()
            .decode()
            .unwrap();
        assert!(decoded.width() <= 400 && decoded.height() <= 600);

        // 首页/分类页/详情页使用的查询。本地库的内容归入「本地」分类。
        let counts = media::category_counts(&db.pool).await.unwrap();
        assert_eq!(counts, vec![(crate::models::MediaType::Local, 2)]);
        let posters = media::top_by_type(&db.pool, crate::models::MediaType::Local, 5)
            .await
            .unwrap();
        assert_eq!(posters.len(), 2);
        let detail = media::get_detail(&db.pool, one.media_item_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(detail.title, "one");
        assert_eq!(detail.width, Some(1920));
        assert_eq!(detail.format.as_deref(), Some("mp4"));
        assert!(detail.file_path.as_deref().unwrap().ends_with("one.mp4"));
        assert_eq!(
            media::video_counts_by_library(&db.pool).await.unwrap(),
            vec![(library_id, 2)]
        );

        // 重扫：文件未变化，只更新不新增。
        let (summary, _) = run_scan(&scanner, &library).await;
        assert_eq!(summary.added, 0);
        assert_eq!(summary.updated, 2);
        assert_eq!(summary.removed, 0);
        assert_eq!(
            media::list_videos(&db.pool, library_id).await.unwrap().len(),
            2
        );

        // 删除文件后重扫：对应记录被清理。
        std::fs::remove_file(root.join("two.mkv")).unwrap();
        let (summary, _) = run_scan(&scanner, &library).await;
        assert_eq!(summary.removed, 1);
        let videos = media::list_videos(&db.pool, library_id).await.unwrap();
        assert_eq!(videos.len(), 1);
        assert_eq!(videos[0].title, "one");

        db.pool.close().await;
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 增量搜刮：文件未变化且已有 tmdb_id 的作品，重扫时跳过搜刮与改写。
    #[tokio::test]
    #[ignore = "真实网络端到端：需要 Bangumi 可达及用户已配置的 TMDB 令牌"]
    async fn e2e_bangumi_primary_source_with_tmdb_stills() {
        // 只读读取真实库里的 TMDB 令牌与代理（不跑迁移、不写文件、不碰图片缓存目录）。
        let real_db_path = crate::db::resolve_db_path();
        let opts = sqlx::sqlite::SqliteConnectOptions::new()
            .filename(&real_db_path)
            .read_only(true);
        let ro_pool = sqlx::sqlite::SqlitePoolOptions::new().max_connections(1).connect_with(opts).await.unwrap();
        let scrape_cfg = crate::repository::settings::load_scrape_settings(&ro_pool).await.unwrap();
        assert!(scrape_cfg.is_enabled(), "需要在设置中配置 TMDB 令牌才能跑此测试");
        ro_pool.close().await;

        let root = temp_root("e2e-bgm-source");
        std::fs::create_dir_all(&root).unwrap();
        let db = Database::init(root.join("test.db")).await.unwrap();
        crate::repository::settings::set(&db.pool, crate::repository::settings::TMDB_TOKEN, &scrape_cfg.token).await.unwrap();
        crate::repository::settings::set(&db.pool, crate::repository::settings::PROXY, scrape_cfg.proxy.as_deref().unwrap_or("http://127.0.0.1:7890")).await.unwrap();

        // 1. 动画库 -> Bangumi 主源
        let anime_dir = root.join("anime_lib").join("小林家的龙女仆");
        std::fs::create_dir_all(&anime_dir).unwrap();
        for ep in 1..=3 {
            std::fs::write(anime_dir.join(format!("小林家的龙女仆.S01E{ep:02}.mkv")), b"fake").unwrap();
        }
        let lib_id = libraries::create_local_typed(
            &db.pool, "动画库", anime_dir.parent().unwrap().to_str().unwrap(), Some(MediaType::Anime),
        ).await.unwrap();
        sqlx::query("UPDATE libraries SET scrape = 1, metadata_source = 'bangumi' WHERE id = ?1")
            .bind(lib_id).execute(&db.pool).await.unwrap();
        let library = libraries::list(&db.pool).await.unwrap().into_iter().find(|l| l.id == lib_id).unwrap();
        let scanner = Scanner::new(db.pool.clone(), Arc::new(FakeProbe), root.join("thumbs"));
        run_scan(&scanner, &library).await;

        let row: (String, String, Option<String>, Option<i64>, Option<i64>, Option<String>) = sqlx::query_as(
            "SELECT title, COALESCE(overview,''), poster_path, tmdb_id, bangumi_id, metadata_source FROM media_items WHERE library_id = ?1 AND media_type = 'anime' LIMIT 1",
        ).bind(lib_id).fetch_one(&db.pool).await.unwrap();
        println!("ANIME ROOT: title={} tmdb={:?} bgm={:?} source={:?} poster={:?}", row.0, row.3, row.4, row.5, row.2);
        assert_eq!(row.5.as_deref(), Some("bangumi"));
        assert!(row.4.is_some(), "Bangumi 主源应记录 bangumi_id");
        assert!(row.3.is_some(), "有 TMDB 令牌时应匹配到 tmdb_id 用于截图");
        assert!(!row.1.is_empty(), "简介应来自 Bangumi");
        assert!(row.2.as_deref().unwrap_or("").contains("bangumi-"), "海报应下载自 Bangumi: {:?}", row.2);

        let eps: Vec<(String, Option<String>)> = sqlx::query_as(
            "SELECT title, poster_path FROM media_items WHERE library_id = ?1 AND media_type = 'episode' ORDER BY episode_number LIMIT 5",
        ).bind(lib_id).fetch_all(&db.pool).await.unwrap();
        println!("ANIME EPS (title, still_remote): {eps:?}");
        assert!(!eps.is_empty(), "应建立分集行");
        assert!(eps.iter().any(|(_, p)| p.as_deref().is_some_and(|p| p.starts_with('/'))), "至少部分分集应有 TMDB 剧照远端路径");

        // 2. 剧集库（三次元）-> Bangumi 主源，搜日剧《非自然死亡》
        let drama_dir = root.join("drama_lib").join("非自然死亡");
        std::fs::create_dir_all(&drama_dir).unwrap();
        for ep in 1..=2 {
            std::fs::write(drama_dir.join(format!("非自然死亡.S01E{ep:02}.mkv")), b"fake").unwrap();
        }
        let drama_lib_id = libraries::create_local_typed(
            &db.pool, "日剧库", drama_dir.parent().unwrap().to_str().unwrap(), Some(MediaType::Series),
        ).await.unwrap();
        sqlx::query("UPDATE libraries SET scrape = 1, metadata_source = 'bangumi' WHERE id = ?1")
            .bind(drama_lib_id).execute(&db.pool).await.unwrap();
        let drama_lib = libraries::list(&db.pool).await.unwrap().into_iter().find(|l| l.id == drama_lib_id).unwrap();
        run_scan(&scanner, &drama_lib).await;

        let drow: (String, String, Option<i64>, Option<i64>, Option<String>) = sqlx::query_as(
            "SELECT title, COALESCE(overview,''), tmdb_id, bangumi_id, metadata_source FROM media_items WHERE library_id = ?1 AND media_type IN ('series','variety') LIMIT 1",
        ).bind(drama_lib_id).fetch_optional(&db.pool).await.unwrap().expect("日剧应建立剧集根");
        println!("DRAMA ROOT: title={} tmdb={:?} bgm={:?} source={:?}", drow.0, drow.2, drow.3, drow.4);
        assert_eq!(drow.4.as_deref(), Some("bangumi"));
        assert_eq!(drow.0, "非自然死亡", "三次元 Bangumi 主源标题应取 Bangumi 中文名");
        assert!(drow.3.is_some(), "三次元 Bangumi 条目 id 应已匹配并写入");
        assert!(drow.2.is_some(), "日剧也应有 tmdb_id 供截图");

        let deps: Vec<Option<String>> = sqlx::query_scalar(
            "SELECT poster_path FROM media_items WHERE library_id = ?1 AND media_type = 'episode'",
        ).bind(drama_lib_id).fetch_all(&db.pool).await.unwrap();
        assert!(deps.iter().any(|p| p.as_deref().is_some_and(|p| p.starts_with('/'))), "日剧分集截图应来自 TMDB");

        // 3. 改回 TMDB 源重扫：根节点复用不翻倍
        sqlx::query("UPDATE libraries SET metadata_source = 'tmdb' WHERE id = ?1")
            .bind(lib_id).execute(&db.pool).await.unwrap();
        let library_tmdb = libraries::list(&db.pool).await.unwrap().into_iter().find(|l| l.id == lib_id).unwrap();
        run_scan(&scanner, &library_tmdb).await;
        let roots_count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM media_items WHERE library_id = ?1 AND media_type IN ('anime','series','movie') AND file_id IS NULL",
        ).bind(lib_id).fetch_one(&db.pool).await.unwrap();
        let new_source: Option<String> = sqlx::query_scalar(
            "SELECT metadata_source FROM media_items WHERE library_id = ?1 AND media_type = 'anime' LIMIT 1",
        ).bind(lib_id).fetch_optional(&db.pool).await.unwrap().flatten();
        println!("AFTER SWITCH TO TMDB: roots={roots_count} source={new_source:?}");
        assert_eq!(roots_count, 1, "切换源重扫后不应残留重复作品根");
        assert_eq!(new_source.as_deref(), Some("tmdb"));

        db.pool.close().await;
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn unchanged_scraped_work_is_skipped() {
        let root = temp_root("incremental");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("movie.mp4"), b"fake video").unwrap();

        let db = Database::init(root.join("test.db")).await.unwrap();
        let library_id = libraries::create_local(&db.pool, "电影", root.to_str().unwrap())
            .await
            .unwrap();
        let library = libraries::list(&db.pool)
            .await
            .unwrap()
            .into_iter()
            .find(|library| library.id == library_id)
            .unwrap();
        let scanner = Scanner::new(
            db.pool.clone(),
            Arc::new(FakeProbe),
            root.join("thumbs"),
        );

        // 首次扫描：无搜刮器，按未识别视频入库。
        run_scan(&scanner, &library).await;
        // 模拟搜刮成功后的状态：带上 tmdb_id 与评分。
        sqlx::query(
            "UPDATE media_items SET media_type = 'movie', tmdb_id = 42, tmdb_kind = 'movie', rating = 8.5, rating_source = 'tmdb', rating_status = 'ok'",
        )
        .execute(&db.pool)
        .await
        .unwrap();

        // 文件未变化：重扫跳过改写，进度显示「跳过（未变化）」。
        let (_, events) = run_scan(&scanner, &library).await;
        let stages: Vec<&'static str> = events
            .iter()
            .filter_map(|event| match event {
                ScanEvent::Progress { stage, .. } => Some(*stage),
                _ => None,
            })
            .collect();
        assert!(
            stages.contains(&"跳过（未变化）"),
            "未变化的作品应跳过: {stages:?}"
        );
        let (media_type, tmdb_id, rating): (String, Option<i64>, Option<f64>) = sqlx::query_as(
            "SELECT media_type, tmdb_id, rating FROM media_items LIMIT 1",
        )
        .fetch_one(&db.pool)
        .await
        .unwrap();
        assert_eq!(media_type, "movie");
        assert_eq!(tmdb_id, Some(42));
        assert_eq!(rating, Some(8.5));

        // 文件变化：不再跳过，重新入库（未识别视频路径）。
        std::fs::write(root.join("movie.mp4"), b"changed video content").unwrap();
        let (_, events) = run_scan(&scanner, &library).await;
        let stages: Vec<&'static str> = events
            .iter()
            .filter_map(|event| match event {
                ScanEvent::Progress { stage, .. } => Some(*stage),
                _ => None,
            })
            .collect();
        assert!(
            !stages.contains(&"跳过（未变化）"),
            "文件变化的作品不应跳过: {stages:?}"
        );

        db.pool.close().await;
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 本地库（路径里没有「电影」「剧集」等分类关键字）扫描后必须出现在「本地」分类。
    ///
    /// 回归：以前 `effective_media_type()` 一律回退到 `Video`，
    /// 本地库的内容被写成 `video`（「其他」分类），「本地」页面永远是空的。
    #[tokio::test]
    async fn local_library_lands_in_local_category() {
        let root = temp_root("local-cat");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("clip.mp4"), b"fake video").unwrap();

        let db = Database::init(root.join("test.db")).await.unwrap();
        let library_id = libraries::create_local(&db.pool, "Porn", root.to_str().unwrap())
            .await
            .unwrap();
        let library = libraries::list(&db.pool)
            .await
            .unwrap()
            .into_iter()
            .find(|library| library.id == library_id)
            .unwrap();

        // 没有分类关键字的本地库应推断为「本地」。
        assert_eq!(library.effective_media_type(), MediaType::Local);

        let scanner = Scanner::new(
            db.pool.clone(),
            Arc::new(FakeProbe),
            root.join("thumbs"),
        );
        run_scan(&scanner, &library).await;

        let local_items = media::list_by_type(&db.pool, MediaType::Local)
            .await
            .unwrap();
        assert_eq!(
            local_items.len(),
            1,
            "「本地」分类应有 1 条: {:?}",
            local_items.iter().map(|item| &item.title).collect::<Vec<_>>()
        );
        assert_eq!(local_items[0].title, "clip");

        let other_items = media::list_by_type(&db.pool, MediaType::Video)
            .await
            .unwrap();
        assert!(
            other_items.is_empty(),
            "本地内容不应出现在「其他」分类: {:?}",
            other_items.iter().map(|item| &item.title).collect::<Vec<_>>()
        );

        db.pool.close().await;
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 搜刮失败的剧集文件在重扫后必须回到「其他」，不能留在旧作品树里。
    ///
    /// 回归：`write_unscraped` 以前不清 `parent_id`，这些行既不属于任何作品、
    /// 也不出现在海报墙，表现为「文件凭空消失」。
    #[tokio::test]
    async fn unscraped_rows_detach_from_old_tree() {
        let root = temp_root("detach");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("a.mp4"), b"fake video").unwrap();

        let db = Database::init(root.join("test.db")).await.unwrap();
        let library_id = libraries::create_local(&db.pool, "t", root.to_str().unwrap())
            .await
            .unwrap();

        // 伪造一棵旧树：series → season → episode 指向该文件。
        let file_id: i64 = sqlx::query_scalar(
            "INSERT INTO files (library_id,path,storage_type,size,format) VALUES (?1,'/x/a.mp4','local',1,'mp4') RETURNING id")
            .bind(library_id).fetch_one(&db.pool).await.unwrap();
        let series_id: i64 = sqlx::query_scalar(
            "INSERT INTO media_items (library_id,media_type,title) VALUES (?1,'series','旧剧') RETURNING id")
            .bind(library_id).fetch_one(&db.pool).await.unwrap();
        let season_id: i64 = sqlx::query_scalar(
            "INSERT INTO media_items (library_id,parent_id,media_type,title,season_number) VALUES (?1,?2,'season','第 1 季',1) RETURNING id")
            .bind(library_id).bind(series_id).fetch_one(&db.pool).await.unwrap();
        sqlx::query(
            "INSERT INTO media_items (library_id,parent_id,file_id,media_type,title,season_number,episode_number)
             VALUES (?1,?2,?3,'episode','旧集',1,1)")
            .bind(library_id).bind(season_id).bind(file_id)
            .execute(&db.pool).await.unwrap();

        // 模拟未搜刮路径重写这一行。
        let work = group::WorkGroup {
            key: "t".into(),
            parent_key: None,
            files: vec![group::ScannedFile {
                path: "/x/a.mp4".into(),
                name: "a.mp4".into(),
                size: 1,
                modified: None,
                relative_dir: vec![],
            }],
            title: "a".into(),
            year: None,
        };
        let mut tx = db.pool.begin().await.unwrap();
        indexer::write_unscraped(&mut tx, library_id, &indexer::UnscrapedWork {
            group: &work,
            media_type: MediaType::Local,
            rows: vec![(file_id, None, None)],
        }).await.unwrap();
        tx.commit().await.unwrap();

        let (parent, media_type): (Option<i64>, String) = sqlx::query_as(
            "SELECT parent_id, media_type FROM media_items WHERE file_id = ?1")
            .bind(file_id).fetch_one(&db.pool).await.unwrap();
        assert!(parent.is_none(), "应脱离旧作品树，实际 parent_id={parent:?}");
        assert_eq!(media_type, "local");

        db.pool.close().await;
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn misplaced_episode_seasons_trigger_reindex_only_for_episode_rows() {
        let work = group::WorkGroup {
            key: "__dir__:悠哉日常大王".into(),
            parent_key: None,
            title: "悠哉日常大王".into(),
            year: None,
            files: vec![
                group::ScannedFile {
                    path: "http://nas/dav/动画/悠哉日常大王/2013.01 悠哉日常大王 第一季/[01].mp4".into(),
                    name: "[01].mp4".into(),
                    size: 100,
                    modified: Some(1),
                    relative_dir: vec!["悠哉日常大王".into(), "2013.01 悠哉日常大王 第一季".into()],
                },
                group::ScannedFile {
                    path: "http://nas/dav/动画/悠哉日常大王/2015.07 悠哉日常大王 第二季/[01].mp4".into(),
                    name: "[01].mp4".into(),
                    size: 100,
                    modified: Some(1),
                    relative_dir: vec!["悠哉日常大王".into(), "2015.07 悠哉日常大王 第二季".into()],
                },
            ],
        };

        let mut stored = HashMap::new();
        stored.insert(path_key(&work.files[0].path), Some(1));
        stored.insert(path_key(&work.files[1].path), Some(1));
        assert!(
            has_misplaced_episode_seasons(&work, &stored),
            "第二季的文件还在第 1 季下，必须触发重排"
        );

        stored.insert(path_key(&work.files[1].path), Some(2));
        assert!(
            !has_misplaced_episode_seasons(&work, &stored),
            "重排完成后再次扫描应继续跳过（幂等）"
        );

        stored.remove(&path_key(&work.files[1].path));
        assert!(
            !has_misplaced_episode_seasons(&work, &stored),
            "非 episode 行不在表中，不应反复触发重搜"
        );
    }

    #[test]
    fn path_key_normalizes_case_on_windows() {        let key = path_key(r"C:\Videos\Clip.MP4");
        if cfg!(windows) {
            assert_eq!(key, r"c:\videos\clip.mp4");
        } else {
            assert_eq!(key, r"C:\Videos\Clip.MP4");
        }
    }

    /// 内置容器头解析器的端到端检查：写入一个最小 mp4，扫描后应读出时长/分辨率。
    #[tokio::test]
    async fn scan_with_container_probe_reads_metadata() {
        let root = temp_root("real");
        let nested = root.join("clips");
        std::fs::create_dir_all(&nested).unwrap();

        let clip = nested.join("demo.mp4");
        std::fs::write(&clip, probe::tests::sample_mp4(125, 640, 360)).unwrap();

        let db_path = root.join("test.db");
        let db = Database::init(db_path.to_str().unwrap()).await.unwrap();
        let library_id = libraries::create_local(&db.pool, "real", root.to_str().unwrap())
            .await
            .unwrap();
        let library = libraries::list(&db.pool)
            .await
            .unwrap()
            .into_iter()
            .find(|library| library.id == library_id)
            .unwrap();

        let scanner = Scanner::new(
            db.pool.clone(),
            Arc::new(ContainerProbe),
            root.join("thumbs"),
        );
        let (summary, events) = run_scan(&scanner, &library).await;
        assert_eq!(summary.total, 1);
        assert_eq!(summary.added, 1);
        assert_eq!(
            summary.failed, 0,
            "容器解析失败: {:?}",
            events
                .iter()
                .filter(|event| matches!(event, ScanEvent::FileFailed { .. }))
                .collect::<Vec<_>>()
        );

        let videos = media::list_videos(&db.pool, library_id).await.unwrap();
        assert_eq!(videos.len(), 1);
        let video = &videos[0];
        assert_eq!(video.width, Some(640));
        assert_eq!(video.height, Some(360));
        assert_eq!(video.duration, Some(125));
        assert_eq!(video.format, "mp4");
        assert!(video.size > 0);
        assert!(video.mtime.is_some());

        db.pool.close().await;
        let _ = std::fs::remove_dir_all(&root);
    }
}
