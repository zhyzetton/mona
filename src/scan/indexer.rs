//! 把 TMDB 搜刮结果写入 media_items 树。
//!
//! 层级约定：
//!
//! ```text
//! 电影            media_items(type=movie, file_id=文件)       ← 扁平，直接挂文件
//! 剧集/动画        series(root) → season(S01) → episode(S01E01, file_id=文件)
//! 综艺             series(root) → episode(file_id=文件)       ← 不分季，文件即集
//! 未搜刮的本地视频  video(file_id=文件)                        ← 保持原有行为
//! ```

use sqlx::SqliteConnection;

use crate::models::{MediaType, MetadataSource};
use crate::scan::scraper::{BangumiSeasonMeta, BangumiWorkMeta};
use crate::scrape::tmdb::{MediaDetail, TmdbKind};
use crate::scan::group::WorkGroup;

/// 搜刮成功后要写入的内容。
pub struct ScrapedWork<'a> {
    pub group: &'a WorkGroup,
    pub detail: &'a MediaDetail,
    pub media_type: MediaType,
    /// 每个文件对应的存储路径（与 `group.files` 顺序一致）。
    pub file_ids: Vec<i64>,
    /// 海报与背景图的本地路径（已下载）。
    pub poster_path: Option<String>,
    pub poster_thumb_path: Option<String>,
    pub backdrop_path: Option<String>,
    /// 所属动画作品的根节点 id（动画库里的剧场版/番外挂到动画作品下）。
    pub parent_id: Option<i64>,
    /// 元数据主源（默认 TMDB；Bangumi 主源时每集截图仍来自 TMDB）。
    pub metadata_source: MetadataSource,
    /// Bangumi 主源覆盖数据（None 时按纯 TMDB 写入）。
    pub bangumi: Option<&'a BangumiWorkMeta>,
}

impl<'a> ScrapedWork<'a> {
    fn bangumi_main(&self) -> Option<&crate::scrape::bangumi::BangumiSubjectInfo> {
        self.bangumi.as_ref().map(|meta| &meta.main)
    }

    fn bangumi_display_title(&self) -> String {
        match self.bangumi_main() {
            Some(info) => info
                .name_cn
                .clone()
                .filter(|name| !name.trim().is_empty())
                .unwrap_or_else(|| info.name.clone()),
            None => self.detail.title.clone(),
        }
    }

    fn bangumi_original_title(&self) -> Option<String> {
        match self.bangumi_main() {
            Some(info) => Some(info.name.clone()),
            None => self.detail.original_title.clone(),
        }
    }

    fn bangumi_overview(&self) -> Option<String> {
        self.bangumi_main()
            .and_then(|info| info.summary.clone())
            .or_else(|| self.detail.overview.clone())
    }

    fn bangumi_year(&self) -> Option<i64> {
        self.bangumi_main()
            .and_then(|info| info.year)
            .or(self.detail.year)
    }

    fn bangumi_id(&self) -> Option<i64> {
        self.bangumi_main().map(|info| info.id)
    }

    fn rating_fields(&self) -> (Option<f64>, Option<&'static str>, Option<&'static str>) {
        match self.bangumi_main() {
            Some(info) => (
                info.score,
                Some("bangumi"),
                Some(if info.score.is_some() { "ok" } else { "empty" }),
            ),
            None => (None, None, None),
        }
    }
}

/// 未搜刮的作品（演唱会、私人视频，或搜刮失败时的降级）。
#[allow(dead_code)]
pub struct UnscrapedWork<'a> {
    pub group: &'a WorkGroup,
    pub media_type: MediaType,
    /// 每个文件的 (file_id, 同名封面, 缩略图)，顺序与 `group.files` 一致。
    pub rows: Vec<(i64, Option<String>, Option<String>)>,
}

/// 写入一个搜刮成功的作品，返回根节点的 media_item id。
pub async fn write_scraped(
    conn: &mut SqliteConnection,
    library_id: i64,
    work: &ScrapedWork<'_>,
) -> Result<i64, sqlx::Error> {
    // 以 TMDB 返回的类型为准：搜到电影条目就是电影，搜到剧集条目就是剧集。
    // 自己再猜一遍「这该算电影还是剧集」只会和搜刮结果打架。
    match work.detail.kind {
        Some(TmdbKind::Movie) => write_movie(conn, library_id, work).await,
        Some(TmdbKind::Tv) => {
            if work.media_type == MediaType::Variety {
                // 综艺：只建作品节点 + 文件即集，不按 TMDB 的季集结构建树。
                write_episodic_flat(conn, library_id, work).await
            } else {
                write_series_tree(conn, library_id, work).await
            }
        }
        None => match work.media_type {
            MediaType::Movie => write_movie(conn, library_id, work).await,
            MediaType::Variety => write_episodic_flat(conn, library_id, work).await,
            _ => write_series_tree(conn, library_id, work).await,
        },
    }
}

/// 已有子作品是否已作为独立条目挂在 `parent_id` 下；能就地修正的顺手修正。
///
/// 返回 `false` 表示需要重新搜刮整理——典型情况是文件此前被正片吞并成了
/// 某一集（如 `排球少年/07 垃圾场决战/…mkv` 曾被编进特别篇），必须重新
/// 按电影/独立作品入库，不能只改 `parent_id`。
pub async fn ensure_child_link(
    conn: &mut SqliteConnection,
    file_id: i64,
    parent_id: i64,
) -> Result<bool, sqlx::Error> {
    let direct: Option<(i64, String)> = sqlx::query_as(
        "SELECT id, media_type FROM media_items WHERE file_id = ?1",
    )
    .bind(file_id)
    .fetch_optional(&mut *conn)
    .await?;

    match direct {
        // 已经是独立电影条目：直接挂到父作品下（含之前单独成根的真人版/动画电影）。
        Some((id, kind)) if kind == "movie" => {
            sqlx::query("UPDATE media_items SET parent_id = ?2 WHERE id = ?1 AND parent_id IS NOT ?2")
                .bind(id)
                .bind(parent_id)
                .execute(&mut *conn)
                .await?;
            Ok(true)
        }
        // 剧集型子作品：文件是分集，根节点是所属作品。
        Some((_, kind)) if kind == "episode" => {
            let root: Option<i64> = sqlx::query_scalar(
                r#"
                SELECT CASE
                    WHEN parent.media_type = 'season' THEN parent.parent_id
                    ELSE COALESCE(e.parent_id, e.id)
                END
                FROM media_items e
                LEFT JOIN media_items parent ON parent.id = e.parent_id
                WHERE e.file_id = ?1
                LIMIT 1
                "#,
            )
            .bind(file_id)
            .fetch_optional(&mut *conn)
            .await?
            .flatten();
            let Some(root) = root else {
                return Ok(false);
            };
            // 根节点就是父作品本身：说明这些分集还在正片的季树里，要重新拆出来。
            if root == parent_id {
                return Ok(false);
            }
            let root_kind: Option<String> =
                sqlx::query_scalar("SELECT media_type FROM media_items WHERE id = ?1")
                    .bind(root)
                    .fetch_optional(&mut *conn)
                    .await?;
            match root_kind.as_deref() {
                Some("anime" | "series" | "variety" | "documentary") => {
                    sqlx::query(
                        "UPDATE media_items SET parent_id = ?2 WHERE id = ?1 AND parent_id IS NOT ?2",
                    )
                    .bind(root)
                    .bind(parent_id)
                    .execute(&mut *conn)
                    .await?;
                    Ok(true)
                }
                _ => Ok(false),
            }
        }
        _ => Ok(false),
    }
}

/// 电影：一个 media_item 直接挂文件。
async fn write_movie(
    conn: &mut SqliteConnection,
    library_id: i64,
    work: &ScrapedWork<'_>,
) -> Result<i64, sqlx::Error> {
    let detail = work.detail;
    let Some(file_id) = work.file_ids.first().copied() else {
        return Ok(-1);
    };

    // 剧场版就是电影：无论它放在动画库还是剧集库里，都归到「电影」分类。
    // 之前为了「别从动画页消失」而沿用库类型，结果动画页塞着一堆剧场版，
    // 电影页却找不到它们。
    let row_type = MediaType::Movie;

    // 动画库里的子作品（剧场版/电影版/真人版）一律挂到所属动画作品下，
    // 在动画详情页以标签展示，不再单列到电影分类。
    let parent_id = work.parent_id.filter(|_| work.media_type == MediaType::Anime);

    // 不能用 `ON CONFLICT(file_id)`：唯一索引带 `WHERE file_id IS NOT NULL`，
    // SQLite 要求冲突目标与部分索引精确匹配。这里改为先查后写。
    let existing: Option<i64> =
        sqlx::query_scalar("SELECT id FROM media_items WHERE file_id = ?1")
            .bind(file_id)
            .fetch_optional(&mut *conn)
            .await?;

    let title = work.bangumi_display_title();
    let original_title = work.bangumi_original_title();
    let year = work.bangumi_year();
    let overview = work.bangumi_overview();
    let bangumi_id = work.bangumi_id();
    let tmdb_id = (detail.tmdb_id > 0).then_some(detail.tmdb_id);
    let (rating, rating_source, rating_status) = work.rating_fields();
    let source_str = work.metadata_source.as_str();
    let poster_local = work.poster_path.as_deref();
    let poster_thumb = work.poster_thumb_path.as_deref();
    let backdrop = work.backdrop_path.as_deref();

    let id = match existing {
        Some(id) => {
            sqlx::query(
                r#"
                UPDATE media_items SET
                    media_type = ?2,
                    title = ?3, original_title = ?4, year = ?5, overview = ?6,
                    poster_path = ?7, poster_thumb_path = ?8, backdrop_path = ?9,
                    rating = ?13, rating_source = ?14, rating_status = ?15,
                    bangumi_id = ?16, metadata_source = ?17,
                    tmdb_id = COALESCE(?10, tmdb_id), tmdb_kind = CASE WHEN ?10 IS NOT NULL THEN 'movie' ELSE tmdb_kind END,
                    parent_id = ?11, animation = ?12,
                    season_number = NULL, episode_number = NULL,
                    credits_status = NULL, season_synced = 0
                WHERE id = ?1
                "#,
            )
            .bind(id)
            .bind(row_type)
            .bind(&title)
            .bind(original_title.as_deref())
            .bind(year)
            .bind(overview.as_deref())
            .bind(poster_local)
            .bind(poster_thumb)
            .bind(backdrop)
            .bind(tmdb_id)
            .bind(parent_id)
            .bind(detail.animation)
            .bind(rating)
            .bind(rating_source)
            .bind(rating_status)
            .bind(bangumi_id)
            .bind(source_str)
            .execute(&mut *conn)
            .await?;
            id
        }
        None => {
            sqlx::query_scalar(
                r#"
                INSERT INTO media_items
                    (library_id, parent_id, file_id, media_type, title, original_title, year,
                     overview, poster_path, poster_thumb_path, backdrop_path,
                     tmdb_id, tmdb_kind, animation, bangumi_id, rating, rating_source, rating_status, metadata_source)
                VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19)
                RETURNING id
                "#,
            )
            .bind(library_id)
            .bind(parent_id)
            .bind(file_id)
            .bind(row_type)
            .bind(&title)
            .bind(original_title.as_deref())
            .bind(year)
            .bind(overview.as_deref())
            .bind(poster_local)
            .bind(poster_thumb)
            .bind(backdrop)
            .bind(tmdb_id)
            .bind(tmdb_id.map(|_| "movie"))
            .bind(detail.animation)
            .bind(bangumi_id)
            .bind(rating)
            .bind(rating_source)
            .bind(rating_status)
            .bind(source_str)
            .fetch_one(&mut *conn)
            .await?
        }
    };


    // 电影时长统一用 TMDB 的 runtime。
    if let Some(runtime) = detail.runtime_secs {
        sqlx::query("UPDATE files SET duration = ?2 WHERE id = ?1")
            .bind(file_id)
            .bind(runtime)
            .execute(&mut *conn)
            .await?;
    }

    // 一个作品里多余的视频（正片之外的 PV、花絮）不能直接丢弃，
    // 否则这些文件会从界面上彻底消失。降级为未识别视频单独展示。
    //
    // 标题用「所在子目录 + 编号」：这类文件名通常是
    // `[组名][作品名][PV][02][1080P][BDRip]...`，清洗后只剩作品原名，
    // 既看不出是 PV 还是特典，多个文件还会重名。
    let mut extra_in_dir: std::collections::HashMap<String, i64> =
        std::collections::HashMap::new();
    for (index, extra) in work.file_ids.iter().enumerate().skip(1) {
        let Some(file) = work.group.files.get(index) else {
            continue;
        };
        let dir = file.relative_dir.join("/");
        let ordinal = extra_in_dir.entry(dir).or_insert(0);
        *ordinal += 1;
        write_extra(conn, library_id, *extra, file, *ordinal as usize).await?;
    }

    Ok(id)
}

/// 把正片之外的文件（剧场版、PV、特典、花絮）写成未识别视频。
///
/// 这些文件不参与搜刮，但必须留在界面上，否则会从库里消失。
async fn write_extra(
    conn: &mut SqliteConnection,
    library_id: i64,
    file_id: i64,
    file: &crate::scan::group::ScannedFile,
    ordinal: usize,
) -> Result<(), sqlx::Error> {
    let title = extra_title(file, ordinal);
    sqlx::query(
        r#"
        INSERT INTO media_items
            (library_id, parent_id, file_id, media_type, title)
        VALUES (?1, NULL, ?2, 'video', ?3)
        ON CONFLICT(file_id) DO UPDATE SET
            parent_id = NULL,
            media_type = 'video',
            title = excluded.title,
            -- 之前当过分集的文件被降级成花絮时，清掉残留的季集号。
            season_number = NULL,
            episode_number = NULL
        "#,
    )
    .bind(library_id)
    .bind(file_id)
    .bind(&title)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// 正片之外的文件（PV、特典、花絮）的展示标题。
///
/// 这类文件名常常是一长串方括号分组，清洗后只剩作品原名，
/// 多个文件还会重名。这里优先用「所在子目录名 + 编号」做标题，
/// 例如 `小林家的龙女仆/PV/[DBD-Raws][...][PV][02][1080P].mkv` → 「PV 2」。
fn extra_title(file: &crate::scan::group::ScannedFile, index: usize) -> String {
    let parsed = file.parsed();

    let dir = file
        .relative_dir
        .last()
        .map(|dir| crate::scrape::parse::clean_dir_title(dir))
        .filter(|dir| !dir.trim().is_empty());

    if let Some(dir) = dir {
        // 「PV」目录里有 02、03、04…，加上编号才不会重名。
        // 文件名里没有编号时（`NCOP/xxx.mkv`）用该目录内的序号兜底。
        let number = parsed.episode.unwrap_or(index as i64);
        return format!("{dir} {number}");
    }

    if !parsed.title.trim().is_empty() {
        return parsed.title;
    }
    crate::scan::formats::file_stem(&file.name)
        .unwrap_or(&file.name)
        .to_owned()
}

/// 剧集/动画：series → season → episode 三层树。
async fn write_series_tree(
    conn: &mut SqliteConnection,
    library_id: i64,
    work: &ScrapedWork<'_>,
) -> Result<i64, sqlx::Error> {
    let detail = work.detail;
    let series_id = upsert_series(conn, library_id, detail, work).await?;

    // TMDB 的分集信息按 (season, episode) 建索引，便于把文件对上去。
    let mut episodes: std::collections::HashMap<(i64, i64), &crate::scrape::tmdb::EpisodeInfo> =
        std::collections::HashMap::new();
    for episode in &detail.episodes {
        episodes.insert((episode.season, episode.episode), episode);
    }
    // 每季按集号排序后的列表，作为「集号对不上」时的顺序兜底。
    // 全剧连续编号的剧（第 2 季从第 202 集开始）和 TMDB 的季内编号
    // （1..64）永远对不上，只能按季内第几个文件来对图。
    let mut season_episodes: std::collections::HashMap<
        i64,
        Vec<&crate::scrape::tmdb::EpisodeInfo>,
    > = std::collections::HashMap::new();
    for episode in &detail.episodes {
        season_episodes
            .entry(episode.season)
            .or_default()
            .push(episode);
    }
    for list in season_episodes.values_mut() {
        list.sort_by_key(|episode| episode.episode);
    }
    // 本季已处理到第几个分集文件（用于顺序兜底）。
    let mut ordinal_in_season: std::collections::HashMap<i64, usize> =
        std::collections::HashMap::new();

    // 没有集号的特典/花絮挂到「特别篇」（第 0 季），集号接在已有特别篇之后，
    // 不再作为独立「其他」条目从作品里消失。
    let parsed_files: Vec<_> = work
        .group
        .files
        .iter()
        .map(|file| file.parsed())
        .collect();
    let mut next_special: i64 = parsed_files
        .iter()
        .filter(|parsed| parsed.season == Some(0))
        .filter_map(|parsed| parsed.episode)
        .max()
        .unwrap_or(0)
        + 1;

    let mut season_ids: std::collections::HashMap<i64, i64> = std::collections::HashMap::new();

    for (index, file_id) in work.file_ids.iter().enumerate() {
        let Some(file) = work.group.files.get(index) else {
            continue;
        };
        let parsed = parsed_files.get(index).cloned().unwrap_or_default();

        // 没有集号的文件是 SP/特典/花絮：挂到第 0 季（特别篇），
        // 标题优先用 TMDB 对应集，缺失时用文件名/目录名。
        let (season_number, episode_number) = match parsed.episode {
            Some(episode) => (parsed.season.unwrap_or(1), episode),
            None => {
                let number = next_special;
                next_special += 1;
                (0, number)
            }
        };

        let season_id = match season_ids.get(&season_number) {
            Some(id) => *id,
            None => {
                let id = upsert_season(conn, library_id, series_id, season_number, detail, work).await?;
                season_ids.insert(season_number, id);
                id
            }
        };

        let tmdb_episode = episodes.get(&(season_number, episode_number)).copied();
        // 精确 (季, 集) 没命中时，退回本季按顺序的第 N 个分集。
        // 覆盖「第 2 季文件夹里是全剧连续集号（202..）」这类文件命名。
        let tmdb_episode = match tmdb_episode {
            Some(episode) => {
                // 精确命中后仍要推进计数，保证后续兜底从正确位置继续。
                let ordinal = ordinal_in_season.entry(season_number).or_insert(0);
                if let Some(list) = season_episodes.get(&season_number) {
                    if let Some(index) = list.iter().position(|item| item.episode == episode.episode)
                    {
                        *ordinal = index + 1;
                    }
                }
                Some(episode)
            }
            None if season_number == 0 => None,
            None => {
                let ordinal = ordinal_in_season.entry(season_number).or_insert(0);
                let fallback = season_episodes
                    .get(&season_number)
                    .and_then(|list| list.get(*ordinal))
                    .copied();
                *ordinal += 1;
                fallback
            }
        };
        upsert_episode(
            conn,
            library_id,
            season_id,
            *file_id,
            season_number,
            episode_number,
            tmdb_episode,
            detail,
            if parsed.episode.is_none() {
                Some(file)
            } else {
                None
            },
            work,
        )
        .await?;
    }

    Ok(series_id)
}
/// 综艺：作品节点 + 文件按顺序作为集，不建季。
async fn write_episodic_flat(
    conn: &mut SqliteConnection,
    library_id: i64,
    work: &ScrapedWork<'_>,
) -> Result<i64, sqlx::Error> {
    let detail = work.detail;
    let series_id = upsert_series(conn, library_id, detail, work).await?;

    for (index, file_id) in work.file_ids.iter().enumerate() {
        let Some(file) = work.group.files.get(index) else {
            continue;
        };
        // 用户要求：文件名作为集数标签，按顺序编号。
        let parsed_title = file.parsed().title;
        let title = if parsed_title.trim().is_empty() {
            file.name.clone()
        } else {
            parsed_title
        };

        sqlx::query(
            r#"
            INSERT INTO media_items
                (library_id, parent_id, file_id, media_type, title,
                 poster_path, poster_thumb_path, backdrop_path, tmdb_id, tmdb_kind, metadata_source)
            VALUES (?1, ?2, ?3, 'episode', ?4, ?5, ?6, ?7, ?8, ?9, ?10)
            ON CONFLICT(file_id) DO UPDATE SET
                library_id = excluded.library_id,
                parent_id = excluded.parent_id,
                media_type = 'episode',
                title = excluded.title,
                poster_path = excluded.poster_path,
                poster_thumb_path = excluded.poster_thumb_path,
                backdrop_path = excluded.backdrop_path,
                tmdb_id = excluded.tmdb_id,
                tmdb_kind = excluded.tmdb_kind,
                metadata_source = excluded.metadata_source
            "#,
        )
        .bind(library_id)
        .bind(series_id)
        .bind(file_id)
        .bind(&title)
        .bind(work.poster_path.as_deref())
        .bind(work.poster_thumb_path.as_deref())
        .bind(work.backdrop_path.as_deref())
        .bind((detail.tmdb_id > 0).then_some(detail.tmdb_id))
        .bind(detail.kind.map(TmdbKind::as_str))
        .bind(work.metadata_source.as_str())
        .execute(&mut *conn)
        .await?;
    }

    Ok(series_id)
}

async fn upsert_series(
    conn: &mut SqliteConnection,
    library_id: i64,
    detail: &MediaDetail,
    work: &ScrapedWork<'_>,
) -> Result<i64, sqlx::Error> {
    let media_type = match work.media_type {
        MediaType::Anime => "anime",
        MediaType::Variety => "variety",
        MediaType::Documentary => "documentary",
        _ => "series",
    };
    // 动画库里的剧集型子作品（如被 TMDB 归类为剧集的剧场版、真人版 SP）
    // 同样挂到所属动画作品下。
    let parent_id = work.parent_id.filter(|_| work.media_type == MediaType::Anime);

    // 用 (library_id, tmdb_id, parent_id) 识别同一部作品（tmdb_id 未知时不按 0 匹配）。
    let tmdb_id = (detail.tmdb_id > 0).then_some(detail.tmdb_id);
    let parent_match: Option<i64> = match tmdb_id {
        Some(tmdb_id) => {
            sqlx::query_scalar(
                "SELECT id FROM media_items
                 WHERE library_id = ?1 AND tmdb_id = ?2 AND parent_id IS ?3
                   AND media_type NOT IN ('movie', 'season', 'episode')",
            )
            .bind(library_id)
            .bind(tmdb_id)
            .bind(parent_id)
            .fetch_optional(&mut *conn)
            .await?
        }
        None => None,
    };

    // 子作品搜到的 TMDB 条目和主作品相同：说明这个目录其实是同一部作品的一部分
    //（特别篇/季度目录被拆成子作品等），并回已有根作品，不再造重复条目。
    let mut existing: Option<(i64, Option<i64>)> = match parent_match {
        Some(id) => Some((id, parent_id)),
        None if parent_id.is_some() => match tmdb_id {
            Some(tmdb_id) => {
                let root: Option<i64> = sqlx::query_scalar(
                    "SELECT id FROM media_items
                     WHERE library_id = ?1 AND tmdb_id = ?2 AND parent_id IS NULL
                       AND media_type NOT IN ('movie', 'season', 'episode')",
                )
                .bind(library_id)
                .bind(tmdb_id)
                .fetch_optional(&mut *conn)
                .await?;
                root.map(|id| (id, None))
            }
            None => None,
        },
        None => None,
    };

    // 换源或无 TMDB 令牌重扫时 tmdb_id 可能变化/为空：复用这批文件当前已挂的作品根，避免留空壳旧根。
    if existing.is_none() && work.media_type != MediaType::Variety {
        if let Some(&first_file) = work.file_ids.first() {
            let current_root: Option<(i64, Option<i64>)> = sqlx::query_as(
                r#"
                SELECT CASE
                    WHEN parent.media_type = 'season' THEN parent.parent_id
                    ELSE COALESCE(e.parent_id, e.id)
                END AS root_id,
                CASE
                    WHEN parent.media_type = 'season' THEN parent.parent_id
                    WHEN e.media_type != 'episode' THEN e.parent_id
                    ELSE e.parent_id
                END AS parent_id
                FROM media_items e
                LEFT JOIN media_items parent ON parent.id = e.parent_id
                WHERE e.file_id = ?1 AND e.media_type IN ('episode', 'series', 'anime', 'documentary')
                LIMIT 1
                "#,
            )
            .bind(first_file)
            .fetch_optional(&mut *conn)
            .await?;
            existing = current_root.map(|(id, _)| (id, parent_id));
        }
    }

    let title = work.bangumi_display_title();
    let original_title = work.bangumi_original_title();
    let year = work.bangumi_year();
    let overview = work.bangumi_overview();
    let bangumi_id = work.bangumi_id();
    let (rating, rating_source, rating_status) = work.rating_fields();
    let source_str = work.metadata_source.as_str();

    if let Some((id, link_parent)) = existing {
        sqlx::query(
            r#"
            UPDATE media_items SET
                title = ?2, original_title = ?3, year = ?4, overview = ?5,
                poster_path = ?6, poster_thumb_path = ?7, backdrop_path = ?8,
                rating = ?12, rating_source = ?13, rating_status = ?14,
                bangumi_id = ?15, metadata_source = ?16,
                tmdb_kind = ?9, parent_id = ?10, animation = ?11,
                tmdb_id = ?17,
                credits_status = NULL, season_synced = 0
            WHERE id = ?1
            "#,
        )
        .bind(id)
        .bind(&title)
        .bind(original_title.as_deref())
        .bind(year)
        .bind(overview.as_deref())
        .bind(work.poster_path.as_deref())
        .bind(work.poster_thumb_path.as_deref())
        .bind(work.backdrop_path.as_deref())
                .bind(detail.kind.map(TmdbKind::as_str))
                .bind(link_parent)
                .bind(detail.animation)
                .bind(rating)
                .bind(rating_source)
                .bind(rating_status)
                .bind(bangumi_id)
                .bind(source_str)
                .bind(tmdb_id)
                .execute(&mut *conn)
                .await?;
            return Ok(id);
        }

        sqlx::query_scalar(
        r#"
        INSERT INTO media_items
            (library_id, parent_id, file_id, media_type, title, original_title, year,
             overview, poster_path, poster_thumb_path, backdrop_path,
             tmdb_id, tmdb_kind, animation, bangumi_id, rating, rating_source, rating_status, metadata_source)
        VALUES (?1, ?2, NULL, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18)
        RETURNING id
        "#,
    )
    .bind(library_id)
    .bind(parent_id)
    .bind(media_type)
    .bind(&title)
    .bind(original_title.as_deref())
    .bind(year)
    .bind(overview.as_deref())
    .bind(work.poster_path.as_deref())
    .bind(work.poster_thumb_path.as_deref())
    .bind(work.backdrop_path.as_deref())
    .bind(tmdb_id)
    .bind(detail.kind.map(TmdbKind::as_str))
    .bind(detail.animation)
    .bind(bangumi_id)
    .bind(rating)
    .bind(rating_source)
    .bind(rating_status)
    .bind(source_str)
    .fetch_one(&mut *conn)
    .await
}

async fn upsert_season(
    conn: &mut SqliteConnection,
    library_id: i64,
    series_id: i64,
    season_number: i64,
    detail: &MediaDetail,
    work: &ScrapedWork<'_>,
) -> Result<i64, sqlx::Error> {
    let existing: Option<i64> = sqlx::query_scalar(
        "SELECT id FROM media_items WHERE parent_id = ?1 AND media_type = 'season' AND season_number = ?2",
    )
    .bind(series_id)
    .bind(season_number)
    .fetch_optional(&mut *conn)
    .await?;

    let bgm_season: Option<&BangumiSeasonMeta> = work
        .bangumi
        .as_ref()
        .and_then(|meta| meta.seasons.get(&season_number));
    let season_title = if season_number == 0 {
        "特别篇".to_owned()
    } else {
        format!("第 {season_number} 季")
    };
    let season_sub_name = bgm_season.map(|meta| {
        meta.info
            .name_cn
            .clone()
            .filter(|name| !name.trim().is_empty())
            .unwrap_or_else(|| meta.info.name.clone())
    });

    let season_overview = bgm_season.and_then(|meta| meta.info.summary.clone());
    let season_year = bgm_season.and_then(|meta| meta.info.year);
    let season_bangumi_id = bgm_season.map(|meta| meta.info.id);
    let tmdb_id = (detail.tmdb_id > 0).then_some(detail.tmdb_id);
    let source_str = work.metadata_source.as_str();

    if let Some(id) = existing {
        sqlx::query(
            "UPDATE media_items SET metadata_source = ?2, tmdb_id = ?3, title = ?4, \
             season_name = COALESCE(?5, season_name), overview = COALESCE(?6, overview), \
             year = COALESCE(?7, year), bangumi_id = COALESCE(?8, bangumi_id) WHERE id = ?1",
        )
        .bind(id)
        .bind(source_str)
        .bind(tmdb_id)
        .bind(&season_title)
        .bind(season_sub_name.as_deref())
        .bind(season_overview.as_deref())
        .bind(season_year)
        .bind(season_bangumi_id)
        .execute(&mut *conn)
        .await?;
        return Ok(id);
    }

    // 季行的海报/背景图/评分/演职员由详情页按需同步（`scrape::season`），
    // 扫描阶段写入 Bangumi 季名/简介/年份文本（若有），不碰远端图片路径。
    sqlx::query_scalar(
        r#"
        INSERT INTO media_items
            (library_id, parent_id, file_id, media_type, title, season_name, season_number, tmdb_id, tmdb_kind, metadata_source, overview, year, bangumi_id)
        VALUES (?1, ?2, NULL, 'season', ?3, ?4, ?5, ?6, 'tv', ?7, ?8, ?9, ?10)
        RETURNING id
        "#,
    )
    .bind(library_id)
    .bind(series_id)
    .bind(&season_title)
    .bind(season_sub_name.as_deref())
    .bind(season_number)
    .bind(tmdb_id)
    .bind(source_str)
    .bind(season_overview.as_deref())
    .bind(season_year)
    .bind(season_bangumi_id)
    .fetch_one(&mut *conn)
    .await
}

#[allow(clippy::too_many_arguments)]
async fn upsert_episode(
    conn: &mut SqliteConnection,
    library_id: i64,
    season_id: i64,
    file_id: i64,
    season_number: i64,
    episode_number: i64,
    tmdb_episode: Option<&crate::scrape::tmdb::EpisodeInfo>,
    detail: &MediaDetail,
    extra_file: Option<&crate::scan::group::ScannedFile>,
    work: &ScrapedWork<'_>,
) -> Result<(), sqlx::Error> {
    let bgm_season: Option<&BangumiSeasonMeta> = work
        .bangumi
        .as_ref()
        .and_then(|meta| meta.seasons.get(&season_number));

    let bgm_ep = bgm_season.and_then(|season| {
        season
            .episodes
            .iter()
            .find(|ep| (ep.sort - episode_number as f64).abs() < 0.01)
            .or_else(|| {
                season
                    .episodes
                    .get((episode_number.saturating_sub(1)) as usize)
            })
    });

    let mut title = bgm_ep
        .and_then(|ep| ep.name_cn.clone().or_else(|| (!ep.name.is_empty()).then(|| ep.name.clone())))
        .filter(|name| !name.trim().is_empty())
        .or_else(|| tmdb_episode.and_then(|episode| episode.name.clone()).filter(|name| !name.trim().is_empty()))
        .unwrap_or_else(|| format!("第 {episode_number} 集"));
    let overview = bgm_ep
        .and_then(|ep| ep.desc.clone())
        .or_else(|| tmdb_episode.and_then(|episode| episode.overview.clone()));
    let air_date = bgm_ep
        .and_then(|ep| ep.airdate.clone())
        .or_else(|| tmdb_episode.and_then(|episode| episode.air_date.clone()));

    // 没有集号的 SP/特典：Bangumi 与 TMDB 都没有对应条目时用文件名/目录名做标题，
    // 比「第 N 集」更能看出是什么内容。
    if bgm_ep.is_none() && tmdb_episode.is_none() {
        if let Some(file) = extra_file {
            let label = extra_label(file);
            if !label.is_empty() {
                title = label;
            }
        }
    }

    sqlx::query(
        r#"
        INSERT INTO media_items
            (library_id, parent_id, file_id, media_type, title, overview,
             season_number, episode_number, poster_path, air_date, tmdb_id, tmdb_kind, metadata_source)
        VALUES (?1, ?2, ?3, 'episode', ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
        ON CONFLICT(file_id) DO UPDATE SET
            library_id = excluded.library_id,
            parent_id = excluded.parent_id,
            -- 之前搜刮失败时这行是 video，重扫成功后必须改成 episode，
            -- 否则它仍然不会出现在剧集的选集列表里。
            media_type = 'episode',
            title = excluded.title,
            overview = excluded.overview,
            season_number = excluded.season_number,
            episode_number = excluded.episode_number,
            poster_path = excluded.poster_path,
            -- 远端剧照变了，本地已下载的旧截图（still_path）立即失效，交给按需重下。
            still_path = CASE WHEN media_items.poster_path IS NOT excluded.poster_path
                              THEN NULL ELSE media_items.still_path END,
            air_date = excluded.air_date,
            tmdb_id = excluded.tmdb_id,
            tmdb_kind = excluded.tmdb_kind,
            metadata_source = excluded.metadata_source
        "#,
    )
    .bind(library_id)
    .bind(season_id)
    .bind(file_id)
    .bind(&title)
    .bind(overview.as_deref())
    .bind(season_number)
    .bind(episode_number)
    .bind(tmdb_episode.and_then(|episode| episode.still_path.as_deref()))
    .bind(air_date.as_deref())
    .bind((detail.tmdb_id > 0).then_some(detail.tmdb_id))
    .bind(((detail.tmdb_id > 0).then_some(()).and(detail.kind)).map(TmdbKind::as_str))
    .bind(work.metadata_source.as_str())
    .execute(&mut *conn)
    .await?;

    // 单集时长：优先 TMDB。
    if let Some(runtime) = tmdb_episode.and_then(|episode| episode.runtime) {
        sqlx::query("UPDATE files SET duration = ?2 WHERE id = ?1")
            .bind(file_id)
            .bind(runtime * 60)
            .execute(&mut *conn)
            .await?;
    }

    Ok(())
}

/// 无集号特典/花絮的展示标题：文件名清洗结果优先，其次所在目录名。
fn extra_label(file: &crate::scan::group::ScannedFile) -> String {
    let parsed = file.parsed();
    let title = parsed.title.trim();
    if !title.is_empty() && !title.chars().all(|ch| ch.is_ascii_digit()) {
        return title.to_owned();
    }
    file.relative_dir
        .last()
        .map(|dir| crate::scrape::parse::clean_dir_title(dir))
        .filter(|dir| !dir.trim().is_empty())
        .unwrap_or_else(|| {
            crate::scan::formats::file_stem(&file.name)
                .unwrap_or(&file.name)
                .to_owned()
        })
}

/// 未搜刮的作品：每个文件一条 video 记录（沿用本地扫描的行为）。
///
/// 注意这里用**文件名**作为标题，而不是分组标题：未搜刮的内容（私人视频、
/// 演唱会、搜刮失败）目录名往往没有意义（`a/one.mp4` 的分组标题会是 "a"）。
pub async fn write_unscraped(
    conn: &mut SqliteConnection,
    library_id: i64,
    work: &UnscrapedWork<'_>,
) -> Result<(), sqlx::Error> {
    for (index, (file_id, poster, thumb)) in work.rows.iter().enumerate() {
        let Some(file) = work.group.files.get(index) else {
            continue;
        };
        // 只按文件名解析：未搜刮时目录名往往没有意义。
        let parsed = crate::scrape::parse::parse(&file.name, None);
        // 标题优先用文件名解析结果；解析不出时用原始文件名（去扩展名）。
        let title = if parsed.title.trim().is_empty() {
            crate::scan::formats::file_stem(&file.name)
                .unwrap_or(&file.name)
                .to_owned()
        } else {
            parsed.title
        };

        // 本地库的内容标为 local（「本地」分类）；
        // 网盘里搜刮失败的标为 video（「其他」分类）。
        let fallback_type = match work.media_type {
            MediaType::Local => "local",
            _ => "video",
        };

        sqlx::query(
            r#"
            INSERT INTO media_items
                (library_id, parent_id, file_id, media_type, title, year, poster_path,
                 poster_thumb_path, season_number, episode_number)
            VALUES (?1, NULL, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
            ON CONFLICT(file_id) DO UPDATE SET
                library_id = excluded.library_id,
                -- 之前属于某个剧集/电影的条目现在没搜刮到，必须脱离父节点，
                -- 否则它会留在旧作品下，却又不再被选集列表查询到（凭空消失）。
                parent_id = NULL,
                media_type = excluded.media_type,
                title = excluded.title,
                year = excluded.year,
                poster_path = excluded.poster_path,
                poster_thumb_path = excluded.poster_thumb_path,
                season_number = excluded.season_number,
                episode_number = excluded.episode_number
            "#,
        )
        .bind(library_id)
        .bind(file_id)
        .bind(fallback_type)
        .bind(&title)
        .bind(parsed.year)
        .bind(poster.as_deref())
        .bind(thumb.as_deref())
        .bind(parsed.season)
        .bind(parsed.episode)
        .execute(&mut *conn)
        .await?;
    }
    Ok(())
}

#[cfg(test)]
mod dbg_write {
    use super::*;
    use crate::db::Database;
    use crate::scan::group::{ScannedFile, WorkGroup};
    use crate::scrape::tmdb::MediaDetail;

    #[tokio::test]
    async fn write_movie_persists_poster() {
        let root = std::env::temp_dir().join(format!("mona-wm-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let db = Database::init(root.join("t.db")).await.unwrap();

        let lib_id: i64 = sqlx::query_scalar(
            "INSERT INTO libraries (name,storage_type,path,scrape,created_at) VALUES ('t','local','/x',0,0) RETURNING id")
            .fetch_one(&db.pool).await.unwrap();
        let file_id: i64 = sqlx::query_scalar(
            "INSERT INTO files (library_id,path,storage_type,size,format) VALUES (?1,'/x/a.mkv','local',1,'mkv') RETURNING id")
            .bind(lib_id).fetch_one(&db.pool).await.unwrap();

        let work = WorkGroup {
            key: "a".into(),
            parent_key: None,
            files: vec![ScannedFile { path: "/x/a.mkv".into(), name: "a.2020.mkv".into(), size: 1, modified: None, relative_dir: vec![] }],
            title: "a".into(),
            year: Some(2020),
        };
        let detail = MediaDetail { tmdb_id: 1, title: "A".into(), runtime_secs: Some(3600), ..Default::default() };

        let mut tx = db.pool.begin().await.unwrap();
        let id = write_scraped(&mut tx, lib_id, &ScrapedWork {
            group: &work, detail: &detail, media_type: MediaType::Movie,
            file_ids: vec![file_id],
            poster_path: Some("/p.jpg".into()),
            poster_thumb_path: Some("/t.jpg".into()),
            backdrop_path: None,
            parent_id: None, metadata_source: MetadataSource::Tmdb, bangumi: None ,
        }).await.unwrap();
        tx.commit().await.unwrap();

        let (poster, dur): (Option<String>, i64) = sqlx::query_as(
            "SELECT mi.poster_path, COALESCE(f.duration,0) FROM media_items mi JOIN files f ON f.id=mi.file_id WHERE mi.id=?1")
            .bind(id).fetch_one(&db.pool).await.unwrap();
        println!("id={id} poster={poster:?} duration={dur}");
        assert_eq!(poster.as_deref(), Some("/p.jpg"));
        assert_eq!(dur, 3600);
        db.pool.close().await;
        let _ = std::fs::remove_dir_all(&root);
    }
    #[tokio::test]
    async fn bangumi_overlay_keeps_tmdb_episode_stills() {
        let root = std::env::temp_dir().join(format!("mona-bgm-overlay-{}-{}", std::process::id(), 1u64));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let db = Database::init(root.join("t.db")).await.unwrap();
        let lib_id: i64 = sqlx::query_scalar(
            "INSERT INTO libraries (name,storage_type,path,scrape,created_at) VALUES ('anime','webdav','/bgm',1,0) RETURNING id",
        )
        .fetch_one(&db.pool).await.unwrap();

        let mut detail = MediaDetail {
            tmdb_id: 69291,
            kind: Some(TmdbKind::Tv),
            title: "TMDB标题".into(),
            year: Some(2020),
            overview: Some("TMDB简介".into()),
            ..Default::default()
        };
        for ep in 1..=3i64 {
            detail.episodes.push(crate::scrape::tmdb::EpisodeInfo {
                season: 1,
                episode: ep,
                name: Some(format!("TMDB第{ep}集")),
                overview: Some(format!("TMDB简介{ep}")),
                air_date: None,
                runtime: None,
                still_path: Some(format!("/tmdb-still-{ep}.jpg")),
            });
        }

        let mut seasons = std::collections::HashMap::new();
        seasons.insert(1, crate::scan::scraper::BangumiSeasonMeta {
            info: crate::scrape::bangumi::BangumiSubjectInfo {
                id: 179949, name: "小林さんちのメイドラゴン".into(),
                name_cn: Some("小林家的龙女仆".into()), year: Some(2017),
                score: Some(8.2), summary: Some("Bangumi简介".into()),
                image_url: None, platform: Some("TV".into()), subject_type: 2,
            },
            episodes: vec![
                crate::scrape::bangumi::BangumiEpisode {
                    sort: 1.0, ep: 1.0, name: "1話".into(),
                    name_cn: Some("第1话中文".into()), desc: Some("Bangumi第1集简介".into()), airdate: None,
                },
            ],
        });
        let bgm = crate::scan::scraper::BangumiWorkMeta {
            main: crate::scrape::bangumi::BangumiSubjectInfo {
                id: 179949, name: "小林さんちのメイドラゴン".into(),
                name_cn: Some("小林家的龙女仆".into()), year: Some(2017),
                score: Some(8.2), summary: Some("Bangumi简介".into()),
                image_url: None, platform: Some("TV".into()), subject_type: 2,
            },
            poster_path: Some("/bgm-poster.jpg".into()),
            poster_thumb_path: None,
            seasons,
        };

        let mut files = Vec::new();
        let mut file_ids = Vec::new();
        for ep in 1..=3i64 {
            let path = format!("/bgm/01.mkv{ep}");
            let fid: i64 = sqlx::query_scalar(
                "INSERT INTO files (library_id,path,storage_type,size,format) VALUES (?1,?2,'webdav',1,'mkv') RETURNING id",
            )
            .bind(lib_id).bind(&path).fetch_one(&db.pool).await.unwrap();
            file_ids.push(fid);
            files.push(ScannedFile {
                path, name: format!("小林家的龙女仆 S01E{ep:02}.mkv"),
                size: 1, modified: None, relative_dir: vec!["小林家的龙女仆".into()],
            });
        }
        let work = WorkGroup {
            key: "__dir__:小林家的龙女仆".into(), parent_key: None,
            files, title: "小林家的龙女仆".into(), year: Some(2020),
        };

        let mut tx = db.pool.begin().await.unwrap();
        let root_id = write_scraped(&mut tx, lib_id, &ScrapedWork {
            group: &work, detail: &detail, media_type: MediaType::Anime,
            file_ids, poster_path: bgm.poster_path.clone(), poster_thumb_path: None,
            backdrop_path: Some("/tmdb-backdrop.jpg".into()), parent_id: None,
            metadata_source: MetadataSource::Bangumi, bangumi: Some(&bgm),
        }).await.unwrap();
        tx.commit().await.unwrap();

        let (title, overview, poster, backdrop, tmdb_id, bgm_id, source): (String, String, String, String, i64, i64, String) = sqlx::query_as(
            "SELECT title, overview, poster_path, backdrop_path, tmdb_id, bangumi_id, metadata_source FROM media_items WHERE id=?1",
        ).bind(root_id).fetch_one(&db.pool).await.unwrap();
        assert_eq!(title, "小林家的龙女仆");
        assert_eq!(overview, "Bangumi简介");
        assert_eq!(poster, "/bgm-poster.jpg");
        assert_eq!(backdrop, "/tmdb-backdrop.jpg");
        assert_eq!(tmdb_id, 69291);
        assert_eq!(bgm_id, 179949);
        assert_eq!(source, "bangumi");

        let eps: Vec<(i64, String, String, Option<String>)> = sqlx::query_as(
            "SELECT episode_number, title, overview, poster_path FROM media_items WHERE media_type='episode' ORDER BY episode_number",
        ).fetch_all(&db.pool).await.unwrap();
        assert_eq!(eps.len(), 3);
        assert_eq!(eps[0].1, "第1话中文");
        assert_eq!(eps[0].2, "Bangumi第1集简介");
        for (i, row) in eps.iter().enumerate() {
            assert_eq!(row.3.as_deref(), Some(format!("/tmdb-still-{}.jpg", i + 1).as_str()), "第{}集截图应来自 TMDB", i + 1);
        }

        db.pool.close().await;
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 本地库写入 local（「本地」分类），网盘搜刮失败写入 video（「其他」分类）。
    #[tokio::test]
    async fn unscraped_type_depends_on_library_kind() {
        use crate::models::MediaType;

        let root = std::env::temp_dir().join(format!("mona-fb-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let db = Database::init(root.join("t.db")).await.unwrap();

        let lib_id: i64 = sqlx::query_scalar(
            "INSERT INTO libraries (name,storage_type,path,scrape,created_at) VALUES ('t','local','/x',0,0) RETURNING id")
            .fetch_one(&db.pool).await.unwrap();

        let work = WorkGroup {
            key: "a".into(),
            parent_key: None,
            files: vec![ScannedFile {
                path: "/x/a.mkv".into(), name: "a.2020.mkv".into(),
                size: 1, modified: None, relative_dir: vec![],
            }],
            title: "a".into(),
            year: Some(2020),
        };

        for (media_type, expected) in [
            (MediaType::Local, "local"),
            (MediaType::Movie, "video"),
        ] {
            let file_id: i64 = sqlx::query_scalar(
                "INSERT INTO files (library_id,path,storage_type,size,format) VALUES (?1,?2,'local',1,'mkv') RETURNING id")
                .bind(lib_id)
                .bind(format!("/x/{expected}.mkv"))
                .fetch_one(&db.pool).await.unwrap();

            let mut tx = db.pool.begin().await.unwrap();
            write_unscraped(&mut tx, lib_id, &UnscrapedWork {
                group: &work,
                media_type,
                rows: vec![(file_id, None, None)],
            }).await.unwrap();
            tx.commit().await.unwrap();

            let actual: String = sqlx::query_scalar("SELECT media_type FROM media_items WHERE file_id=?1")
                .bind(file_id).fetch_one(&db.pool).await.unwrap();
            assert_eq!(actual, expected, "{media_type:?} 应写入 {expected}");
        }

        db.pool.close().await;
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 剧集树里没有集号的文件挂到「特别篇」（第 0 季），不能编造成正片的某一集。
    ///
    /// 回归：`魔法少女小圆 剧场版 叛逆的物语.2013.1080p.mp4` 没有集号，
    /// 被兜底计数器编成 E01，和真正的第一集撞号。
    #[tokio::test]
    async fn unnumbered_file_becomes_special_not_episode() {
        use crate::scrape::tmdb::TmdbKind;

        let root = std::env::temp_dir().join(format!("mona-extras-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let db = Database::init(root.join("t.db")).await.unwrap();

        let lib_id: i64 = sqlx::query_scalar(
            "INSERT INTO libraries (name,storage_type,path,scrape,created_at) VALUES ('t','webdav','/x',1,0) RETURNING id")
            .fetch_one(&db.pool).await.unwrap();
        let mut file_ids = Vec::new();
        for path in [
            "/x/① 魔法少女小圆/魔法少女小圆.2011.S01E01.1080p.mp4",
            "/x/④ 剧场版/魔法少女小圆 剧场版 叛逆的物语.2013.1080p.mp4",
        ] {
            let name = path.rsplit('/').next().unwrap();
            let id: i64 = sqlx::query_scalar(
                "INSERT INTO files (library_id,path,storage_type,size,format) VALUES (?1,?2,'webdav',1,'mp4') RETURNING id")
                .bind(lib_id).bind(path).fetch_one(&db.pool).await.unwrap();
            file_ids.push((id, name.to_owned()));
        }

        let work = WorkGroup {
            key: "__title__:x".into(),
            parent_key: None,
            files: vec![
                ScannedFile {
                    path: "/x/① 魔法少女小圆/魔法少女小圆.2011.S01E01.1080p.mp4".into(),
                    name: "魔法少女小圆.2011.S01E01.1080p.mp4".into(),
                    size: 1, modified: None,
                    relative_dir: vec!["① 魔法少女小圆".into()],
                },
                ScannedFile {
                    path: "/x/④ 剧场版/魔法少女小圆 剧场版 叛逆的物语.2013.1080p.mp4".into(),
                    name: "魔法少女小圆 剧场版 叛逆的物语.2013.1080p.mp4".into(),
                    size: 1, modified: None,
                    relative_dir: vec!["④ 剧场版".into()],
                },
            ],
            title: "魔法少女小圆".into(),
            year: Some(2011),
        };
        let detail = MediaDetail {
            tmdb_id: 39218,
            kind: Some(TmdbKind::Tv),
            title: "魔法少女小圆".into(),
            ..Default::default()
        };

        let mut tx = db.pool.begin().await.unwrap();
        write_scraped(&mut tx, lib_id, &ScrapedWork {
            group: &work, detail: &detail, media_type: MediaType::Anime,
            file_ids: file_ids.iter().map(|(id, _)| *id).collect(),
            poster_path: None, poster_thumb_path: None, backdrop_path: None, parent_id: None, metadata_source: MetadataSource::Tmdb, bangumi: None,
        }).await.unwrap();
        tx.commit().await.unwrap();

        let episode: (String, Option<i64>) = sqlx::query_as(
            "SELECT media_type, episode_number FROM media_items WHERE file_id=?1")
            .bind(file_ids[0].0).fetch_one(&db.pool).await.unwrap();
        assert_eq!(episode, ("episode".to_owned(), Some(1)));

        // 无集号的剧场版挂到第 0 季（特别篇），占用的是 S00 的编号，
        // 不会和正片 S01E01 撞号，也不会从作品里消失。
        let extra: (String, Option<i64>, Option<i64>, Option<i64>) = sqlx::query_as(
            "SELECT e.media_type, s.season_number, e.episode_number, e.parent_id
             FROM media_items e JOIN media_items s ON s.id = e.parent_id
             WHERE e.file_id = ?1")
            .bind(file_ids[1].0).fetch_one(&db.pool).await.unwrap();
        assert_eq!(extra.0, "episode");
        assert_eq!(extra.1, Some(0), "应归入第 0 季特别篇");
        assert_eq!(extra.2, Some(1), "特别篇内部编号从 1 开始");
        assert!(extra.3.is_some(), "应挂在剧集的季节点下");

        db.pool.close().await;
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 动画库里的剧场版：
    /// - 独立入库（无父作品）且不是动画类型时，归到「电影」分类；
    /// - 挂在动画作品下（`parent_id` 有值）时保持挂载，由动画详情页以标签展示。
    #[tokio::test]
    async fn movie_in_anime_library_lands_in_movie_category() {
        use crate::scrape::tmdb::TmdbKind;

        let root = std::env::temp_dir().join(format!("mona-anime-movie-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let db = Database::init(root.join("t.db")).await.unwrap();

        let lib_id: i64 = sqlx::query_scalar(
            "INSERT INTO libraries (name,storage_type,path,scrape,created_at) VALUES ('t','webdav','/x',1,0) RETURNING id")
            .fetch_one(&db.pool).await.unwrap();
        let file_id: i64 = sqlx::query_scalar(
            "INSERT INTO files (library_id,path,storage_type,size,format) VALUES (?1,'/x/m.mkv','webdav',1,'mkv') RETURNING id")
            .bind(lib_id).fetch_one(&db.pool).await.unwrap();

        let work = WorkGroup {
            key: "__title__:x".into(),
            parent_key: None,
            files: vec![ScannedFile {
                path: "/x/m.mkv".into(), name: "魔法少女小圆 剧场版 叛逆的物语.2013.1080p.mkv".into(),
                size: 1, modified: None, relative_dir: vec!["④ 剧场版".into()],
            }],
            title: "魔法少女小圆 剧场版 叛逆的物语".into(),
            year: Some(2013),
        };
        let detail = MediaDetail {
            tmdb_id: 12345,
            kind: Some(TmdbKind::Movie),
            title: "魔法少女小圆 剧场版 [新篇] 叛逆的物语".into(),
            year: Some(2013),
            ..Default::default()
        };

        let mut tx = db.pool.begin().await.unwrap();
        write_scraped(&mut tx, lib_id, &ScrapedWork {
            group: &work, detail: &detail, media_type: MediaType::Anime,
            file_ids: vec![file_id],
            poster_path: None, poster_thumb_path: None, backdrop_path: None, parent_id: None, metadata_source: MetadataSource::Tmdb, bangumi: None,
        }).await.unwrap();
        tx.commit().await.unwrap();

        let (media_type, kind, parent): (String, String, Option<i64>) = sqlx::query_as(
            "SELECT media_type, tmdb_kind, parent_id FROM media_items WHERE file_id=?1")
            .bind(file_id).fetch_one(&db.pool).await.unwrap();
        assert_eq!(media_type, "movie");
        assert_eq!(kind, "movie");
        assert_eq!(parent, None);

        // 挂了父作品的动画剧场版：入库时记录 parent_id，且详情页判定它是动画（走 Bangumi）。
        let parent_root: i64 = sqlx::query_scalar(
            "INSERT INTO media_items (library_id, media_type, title, tmdb_id, tmdb_kind)
             VALUES (?1, 'anime', '中二病也要谈恋爱！', 45501, 'tv') RETURNING id")
            .bind(lib_id).fetch_one(&db.pool).await.unwrap();
        sqlx::query("UPDATE media_items SET parent_id = ?2 WHERE file_id = ?1")
            .bind(file_id).bind(parent_root).execute(&db.pool).await.unwrap();
        let detail = crate::repository::media::get_detail(&db.pool, {
            let id: i64 = sqlx::query_scalar("SELECT id FROM media_items WHERE file_id=?1")
                .bind(file_id).fetch_one(&db.pool).await.unwrap();
            id
        }).await.unwrap().unwrap();
        assert_eq!(detail.parent_id, Some(parent_root));
        assert_eq!(detail.parent_media_type, Some(MediaType::Anime));

        db.pool.close().await;
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 多季作品：每个季行独立保存元数据、图片与评分状态，互不混淆。
    #[tokio::test]
    async fn season_rows_hold_independent_metadata() {
        let root = std::env::temp_dir().join(format!("mona-season-rows-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let db = Database::init(root.join("t.db")).await.unwrap();
        let lib_id: i64 = sqlx::query_scalar(
            "INSERT INTO libraries (name,storage_type,path,scrape,created_at) VALUES ('t','webdav','/x',1,0) RETURNING id")
            .fetch_one(&db.pool).await.unwrap();
        let series_id: i64 = sqlx::query_scalar(
            "INSERT INTO media_items (library_id,media_type,title,tmdb_id,tmdb_kind) VALUES (?1,'anime','中二病',45501,'tv') RETURNING id")
            .bind(lib_id).fetch_one(&db.pool).await.unwrap();
        let s1: i64 = sqlx::query_scalar(
            "INSERT INTO media_items (library_id,parent_id,media_type,title,season_number,tmdb_id,tmdb_kind) VALUES (?1,?2,'season','第 1 季',1,45501,'tv') RETURNING id")
            .bind(lib_id).bind(series_id).fetch_one(&db.pool).await.unwrap();
        let s2: i64 = sqlx::query_scalar(
            "INSERT INTO media_items (library_id,parent_id,media_type,title,season_number,tmdb_id,tmdb_kind) VALUES (?1,?2,'season','第 2 季',2,45501,'tv') RETURNING id")
            .bind(lib_id).bind(series_id).fetch_one(&db.pool).await.unwrap();

        let meta = |season_name: &'static str| crate::repository::media::SeasonMetaUpdate {
            season_name: Some(season_name),
            overview: Some("简介"),
            year: Some(2014),
            poster_path: Some("C:/img/s.jpg"),
            poster_thumb_path: Some("C:/img/t.jpg"),
            backdrop_path: Some("C:/img/b.jpg"),
        };
        crate::repository::media::update_season_meta(&db.pool, s1, &meta("中二病也要谈恋爱！")).await.unwrap();
        crate::repository::media::update_season_meta(&db.pool, s2, &meta("中二病也要谈恋爱！恋")).await.unwrap();
        crate::scrape::rating::store(&db.pool, s1, &crate::scrape::rating::RatingOutcome {
            rating: Some(7.4), source: Some(crate::scrape::rating::RatingSource::Bangumi), bangumi_id: Some(29648),
        }).await.unwrap();
        crate::scrape::rating::store(&db.pool, s2, &crate::scrape::rating::RatingOutcome {
            rating: Some(7.0), source: Some(crate::scrape::rating::RatingSource::Bangumi), bangumi_id: Some(72942),
        }).await.unwrap();

        let seasons = crate::repository::media::list_seasons(&db.pool, series_id).await.unwrap();
        assert_eq!(seasons.len(), 2);
        assert_eq!(seasons[0].season_number, Some(1));
        assert_eq!(seasons[0].season_name.as_deref(), Some("中二病也要谈恋爱！"));
        assert_eq!(seasons[0].rating, Some(7.4));
        assert_eq!(seasons[0].bangumi_id, Some(29648));
        assert_eq!(seasons[1].season_number, Some(2));
        assert_eq!(seasons[1].season_name.as_deref(), Some("中二病也要谈恋爱！恋"));
        assert_eq!(seasons[1].rating, Some(7.0));
        assert_eq!(seasons[1].bangumi_id, Some(72942));
        assert_eq!(seasons[0].poster_path.as_deref(), Some("C:/img/s.jpg"));

        db.pool.close().await;
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 动画库里的真人版电影（TMDB 类型不含 Animation）也要挂到动画作品下，
    /// 并记录 animation = false；剧集型子作品同样记录 parent_id 与 animation。
    #[tokio::test]
    async fn anime_child_works_link_regardless_of_tmdb_kind() {
        use crate::scrape::tmdb::TmdbKind;

        let root = std::env::temp_dir().join(format!("mona-child-link-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let db = Database::init(root.join("t.db")).await.unwrap();
        let lib_id: i64 = sqlx::query_scalar(
            "INSERT INTO libraries (name,storage_type,path,scrape,created_at) VALUES ('t','webdav','/x',1,0) RETURNING id")
            .fetch_one(&db.pool).await.unwrap();
        let parent_root: i64 = sqlx::query_scalar(
            "INSERT INTO media_items (library_id,media_type,title,tmdb_id,tmdb_kind)
             VALUES (?1,'anime','银魂',57041,'tv') RETURNING id")
            .bind(lib_id).fetch_one(&db.pool).await.unwrap();

        // 真人版电影（非动画）。
        let movie_file: i64 = sqlx::query_scalar(
            "INSERT INTO files (library_id,path,storage_type,size,format) VALUES (?1,'/x/银魂.2017.mkv','webdav',1,'mkv') RETURNING id")
            .bind(lib_id).fetch_one(&db.pool).await.unwrap();
        let movie_work = WorkGroup {
            key: "__dir__:银魂::电影版/银魂".into(),
            parent_key: Some("__dir__:银魂".into()),
            files: vec![ScannedFile {
                path: "/x/银魂.2017.mkv".into(),
                name: "银魂.2017.mkv".into(),
                size: 1, modified: None,
                relative_dir: vec!["银魂".into(), "电影版".into()],
            }],
            title: "银魂".into(),
            year: Some(2017),
        };
        let movie_detail = MediaDetail {
            tmdb_id: 432985,
            kind: Some(TmdbKind::Movie),
            title: "银魂".into(),
            year: Some(2017),
            animation: false,
            ..Default::default()
        };
        let mut tx = db.pool.begin().await.unwrap();
        write_scraped(&mut tx, lib_id, &ScrapedWork {
            group: &movie_work, detail: &movie_detail, media_type: MediaType::Anime,
            file_ids: vec![movie_file],
            poster_path: None, poster_thumb_path: None, backdrop_path: None,
            parent_id: Some(parent_root), metadata_source: MetadataSource::Tmdb, bangumi: None ,
        }).await.unwrap();

        // 剧集型子作品（TMDB 为 tv 的特别篇）。
        let tv_file: i64 = sqlx::query_scalar(
            "INSERT INTO files (library_id,path,storage_type,size,format) VALUES (?1,'/x/sp.01.mp4','webdav',1,'mp4') RETURNING id")
            .bind(lib_id).fetch_one(&mut *tx).await.unwrap();
        let tv_work = WorkGroup {
            key: "__dir__:银魂::电影版/三叶篇".into(),
            parent_key: Some("__dir__:银魂".into()),
            files: vec![ScannedFile {
                path: "/x/sp.01.mp4".into(),
                name: "银魂-三叶篇01.mp4".into(),
                size: 1, modified: None,
                relative_dir: vec!["银魂".into(), "电影版".into(), "三叶篇".into()],
            }],
            title: "银魂-三叶篇".into(),
            year: Some(2017),
        };
        let tv_detail = MediaDetail {
            tmdb_id: 80611,
            kind: Some(TmdbKind::Tv),
            title: "银魂-三叶篇".into(),
            year: Some(2017),
            animation: false,
            ..Default::default()
        };
        write_scraped(&mut tx, lib_id, &ScrapedWork {
            group: &tv_work, detail: &tv_detail, media_type: MediaType::Anime,
            file_ids: vec![tv_file],
            poster_path: None, poster_thumb_path: None, backdrop_path: None,
            parent_id: Some(parent_root), metadata_source: MetadataSource::Tmdb, bangumi: None ,
        }).await.unwrap();
        tx.commit().await.unwrap();

        let (media_type, row_parent, animation): (String, Option<i64>, Option<bool>) = sqlx::query_as(
            "SELECT media_type, parent_id, animation FROM media_items WHERE file_id=?1")
            .bind(movie_file).fetch_one(&db.pool).await.unwrap();
        assert_eq!(media_type, "movie");
        assert_eq!(row_parent, Some(parent_root));
        assert_eq!(animation, Some(false));

        let tv_root_id: i64 = sqlx::query_scalar(
            "SELECT s.parent_id FROM media_items e
             JOIN media_items s ON s.id = e.parent_id WHERE e.file_id = ?1")
            .bind(tv_file).fetch_one(&db.pool).await.unwrap();
        let (tv_parent, tv_animation): (Option<i64>, Option<bool>) = sqlx::query_as(
            "SELECT parent_id, animation FROM media_items WHERE id = ?1")
            .bind(tv_root_id).fetch_one(&db.pool).await.unwrap();
        assert_eq!(tv_parent, Some(parent_root), "剧集型子作品根应挂到动画作品下");
        assert_eq!(tv_animation, Some(false));

        db.pool.close().await;
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 子目录其实还是同一部作品（如特别篇目录被拆成子作品、搜到同一个 TMDB 条目）
    /// 时并回已有根作品，不能再造一个 parent_id 指向主作品的重复条目。
    #[tokio::test]
    async fn subwork_with_same_tmdb_id_merges_into_main_root() {
        use crate::scrape::tmdb::TmdbKind;

        let root = std::env::temp_dir().join(format!("mona-merge-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let db = Database::init(root.join("t.db")).await.unwrap();
        let lib_id: i64 = sqlx::query_scalar(
            "INSERT INTO libraries (name,storage_type,path,scrape,created_at) VALUES ('t','webdav','/x',1,0) RETURNING id")
            .fetch_one(&db.pool).await.unwrap();
        let main_root: i64 = sqlx::query_scalar(
            "INSERT INTO media_items (library_id,media_type,title,tmdb_id,tmdb_kind)
             VALUES (?1,'anime','小林家的龙女仆',69291,'tv') RETURNING id")
            .bind(lib_id).fetch_one(&db.pool).await.unwrap();
        let file_id: i64 = sqlx::query_scalar(
            "INSERT INTO files (library_id,path,storage_type,size,format) VALUES (?1,'/x/sp.mp4','webdav',1,'mp4') RETURNING id")
            .bind(lib_id).fetch_one(&db.pool).await.unwrap();

        let work = WorkGroup {
            key: "__dir__:小林家的龙女仆::特别篇".into(),
            parent_key: Some("__dir__:小林家的龙女仆".into()),
            files: vec![ScannedFile {
                path: "/x/sp.mp4".into(),
                name: "小林家的龙女仆.2017.S00E30.mp4".into(),
                size: 1, modified: None,
                relative_dir: vec!["小林家的龙女仆".into(), "特别篇".into()],
            }],
            title: "小林家的龙女仆".into(),
            year: Some(2017),
        };
        let detail = MediaDetail {
            tmdb_id: 69291,
            kind: Some(TmdbKind::Tv),
            title: "小林家的龙女仆".into(),
            animation: true,
            ..Default::default()
        };
        let mut tx = db.pool.begin().await.unwrap();
        let returned = write_scraped(&mut tx, lib_id, &ScrapedWork {
            group: &work, detail: &detail, media_type: MediaType::Anime,
            file_ids: vec![file_id],
            poster_path: None, poster_thumb_path: None, backdrop_path: None,
            parent_id: Some(main_root), metadata_source: MetadataSource::Tmdb, bangumi: None ,
        }).await.unwrap();
        tx.commit().await.unwrap();

        assert_eq!(returned, main_root, "应并回主作品根节点");
        let roots: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM media_items
             WHERE library_id=?1 AND tmdb_id=69291 AND media_type NOT IN ('season','episode')")
            .bind(lib_id).fetch_one(&db.pool).await.unwrap();
        assert_eq!(roots, 1, "不应生成重复作品节点");
        let root_parent: Option<i64> = sqlx::query_scalar("SELECT parent_id FROM media_items WHERE id=?1")
            .bind(main_root).fetch_one(&db.pool).await.unwrap();
        assert_eq!(root_parent, None, "主作品根节点不能把自己挂到自己下面");
        let special_parent: i64 = sqlx::query_scalar(
            "SELECT s.parent_id FROM media_items e
             JOIN media_items s ON s.id=e.parent_id WHERE e.file_id=?1")
            .bind(file_id).fetch_one(&db.pool).await.unwrap();
        assert_eq!(special_parent, main_root, "特别篇应挂在主作品下");

        db.pool.close().await;
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 已有数据重扫时：已挂好的条目就地确认；独立根条目就地补 parent_id；
    /// 仍被正片季树吞并的分集返回 false（交给重新搜刮拆出来）。
    #[tokio::test]
    async fn ensure_child_link_repairs_roots_and_rejects_absorbed_episodes() {
        let root = std::env::temp_dir().join(format!("mona-relink-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let db = Database::init(root.join("t.db")).await.unwrap();
        let lib_id: i64 = sqlx::query_scalar(
            "INSERT INTO libraries (name,storage_type,path,scrape,created_at) VALUES ('t','webdav','/x',1,0) RETURNING id")
            .fetch_one(&db.pool).await.unwrap();
        let main_root: i64 = sqlx::query_scalar(
            "INSERT INTO media_items (library_id,media_type,title,tmdb_id,tmdb_kind)
             VALUES (?1,'anime','银魂',57041,'tv') RETURNING id")
            .bind(lib_id).fetch_one(&db.pool).await.unwrap();
        // 正片自己的季 + 分集（被吞并的剧场版文件）。
        let main_season: i64 = sqlx::query_scalar(
            "INSERT INTO media_items (library_id,parent_id,media_type,title,season_number)
             VALUES (?1,?2,'season','特别篇',0) RETURNING id")
            .bind(lib_id).bind(main_root).fetch_one(&db.pool).await.unwrap();
        let insert_file = |path: &'static str| {
            let pool = db.pool.clone();
            async move {
                sqlx::query_scalar::<_, i64>(
                    "INSERT INTO files (library_id,path,storage_type,size,format) VALUES (?1,?2,'webdav',1,'mkv') RETURNING id")
                    .bind(lib_id).bind(path).fetch_one(&pool).await.unwrap()
            }
        };
        let absorbed_file = insert_file("/x/排球少年！！垃圾场决战.2024.mkv").await;
        sqlx::query(
            "INSERT INTO media_items (library_id,parent_id,file_id,media_type,title,season_number,episode_number)
             VALUES (?1,?2,?3,'episode','特别篇 1',0,1)")
            .bind(lib_id).bind(main_season).bind(absorbed_file).execute(&db.pool).await.unwrap();

        // 旧的独立 TV 根（辉夜式剧场版被 TMDB 归为剧集）。
        let old_tv_root: i64 = sqlx::query_scalar(
            "INSERT INTO media_items (library_id,media_type,title,tmdb_id,tmdb_kind)
             VALUES (?1,'anime','旧剧场版',1,'tv') RETURNING id")
            .bind(lib_id).fetch_one(&db.pool).await.unwrap();
        let old_tv_season: i64 = sqlx::query_scalar(
            "INSERT INTO media_items (library_id,parent_id,media_type,title,season_number)
             VALUES (?1,?2,'season','第 1 季',1) RETURNING id")
            .bind(lib_id).bind(old_tv_root).fetch_one(&db.pool).await.unwrap();
        let tv_file = insert_file("/x/movie.E01.mkv").await;
        sqlx::query(
            "INSERT INTO media_items (library_id,parent_id,file_id,media_type,title,season_number,episode_number)
             VALUES (?1,?2,?3,'episode','第 1 集',1,1)")
            .bind(lib_id).bind(old_tv_season).bind(tv_file).execute(&db.pool).await.unwrap();

        // 旧的独立真人版电影根。
        let movie_file = insert_file("/x/live.2017.mkv").await;
        let old_movie: i64 = sqlx::query_scalar(
            "INSERT INTO media_items (library_id,file_id,media_type,title,tmdb_kind)
             VALUES (?1,?2,'movie','真人版','movie') RETURNING id")
            .bind(lib_id).bind(movie_file).fetch_one(&db.pool).await.unwrap();

        let mut tx = db.pool.begin().await.unwrap();
        assert!(ensure_child_link(&mut tx, movie_file, main_root).await.unwrap());
        assert!(ensure_child_link(&mut tx, tv_file, main_root).await.unwrap());
        assert!(
            !ensure_child_link(&mut tx, absorbed_file, main_root).await.unwrap(),
            "还在正片季树里的分集必须返回 false，让上层重新搜刮"
        );
        tx.commit().await.unwrap();

        let movie_parent: Option<i64> = sqlx::query_scalar("SELECT parent_id FROM media_items WHERE id=?1")
            .bind(old_movie).fetch_one(&db.pool).await.unwrap();
        assert_eq!(movie_parent, Some(main_root));
        let tv_parent: Option<i64> = sqlx::query_scalar("SELECT parent_id FROM media_items WHERE id=?1")
            .bind(old_tv_root).fetch_one(&db.pool).await.unwrap();
        assert_eq!(tv_parent, Some(main_root));

        db.pool.close().await;
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 回归：三季放在 `2013.01 悠哉日常大王 第一季` 这类目录下，文件名只有 `[01]` 集号。
    /// 历史数据曾把三季全部塞进第 1 季造成每集三份；修正季号后重写入库必须
    /// 把它们分别挪回第 1/2/3 季，并换上各季自己的 TMDB 标题与剧照。
    #[tokio::test]
    async fn multi_season_dirs_reindex_out_of_collapsed_season_one() {
        use crate::scrape::tmdb::{EpisodeInfo, TmdbKind};

        let root = std::env::temp_dir().join(format!("mona-nnb-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let db = Database::init(root.join("t.db")).await.unwrap();
        let lib_id: i64 = sqlx::query_scalar(
            "INSERT INTO libraries (name,storage_type,path,scrape,created_at) VALUES ('t','webdav','/x',1,0) RETURNING id")
            .fetch_one(&db.pool).await.unwrap();

        let dirs = [
            ("2013.01 悠哉日常大王 第一季", "AirotaS1", 1, "一季标题"),
            ("2015.07 悠哉日常大王 第二季", "Repeat", 2, "二季标题"),
            ("2021.01 悠哉日常大王 第三季", "Nonstop", 3, "三季标题"),
        ];
        let mut files = Vec::new();
        let mut file_ids = Vec::new();
        for (dir, tag, _, _) in &dirs {
            for ep in 1..=2 {
                let name = format!("[Group][{tag}][0{ep}][1080p].mp4");
                let path = format!("/x/悠哉日常大王/{dir}/[字幕组]/{name}");
                let id: i64 = sqlx::query_scalar(
                    "INSERT INTO files (library_id,path,storage_type,size,format) VALUES (?1,?2,'webdav',1,'mp4') RETURNING id")
                    .bind(lib_id).bind(&path).fetch_one(&db.pool).await.unwrap();
                files.push(crate::scan::group::ScannedFile {
                    path,
                    name,
                    size: 1,
                    modified: None,
                    relative_dir: vec![
                        "悠哉日常大王".into(),
                        (*dir).into(),
                        "[字幕组]".into(),
                    ],
                });
                file_ids.push(id);
            }
        }

        let mut episodes = Vec::new();
        for (_, _, season, label) in &dirs {
            for ep in 1..=2 {
                episodes.push(EpisodeInfo {
                    season: *season,
                    episode: ep,
                    name: Some(format!("{label}{ep}")),
                    overview: None,
                    air_date: None,
                    runtime: None,
                    still_path: Some(format!("/s{season}e{ep}.jpg")),
                });
            }
        }
        let detail = MediaDetail {
            tmdb_id: 66875,
            kind: Some(TmdbKind::Tv),
            title: "悠哉日常大王".into(),
            episodes,
            ..Default::default()
        };
        let work = WorkGroup {
            key: "__dir__:悠哉日常大王".into(),
            parent_key: None,
            files,
            title: "悠哉日常大王".into(),
            year: Some(2013),
        };

        // 先模拟历史坏数据：全部行都挂在第 1 季下、season_number=1、标题都是第 1 季的。
        let mut tx = db.pool.begin().await.unwrap();
        let series_id = write_scraped(&mut tx, lib_id, &ScrapedWork {
            group: &work, detail: &detail, media_type: MediaType::Anime,
            file_ids: file_ids.clone(),
            poster_path: None, poster_thumb_path: None, backdrop_path: None, parent_id: None, metadata_source: MetadataSource::Tmdb, bangumi: None,
        }).await.unwrap();
        sqlx::query(
            "UPDATE media_items SET parent_id = (SELECT id FROM media_items WHERE parent_id=?1 AND season_number=1 AND media_type='season'), season_number = 1, title = '转学生来了', poster_path = '/s1e1.jpg', still_path = '/old/stale-s1-still.jpg' WHERE media_type = 'episode' AND library_id = ?2")
            .bind(series_id).bind(lib_id).execute(&mut *tx).await.unwrap();
        tx.commit().await.unwrap();

        // 触发重排（等价于增量自愈后重新执行 write_scraped）。
        let mut tx = db.pool.begin().await.unwrap();
        write_scraped(&mut tx, lib_id, &ScrapedWork {
            group: &work, detail: &detail, media_type: MediaType::Anime,
            file_ids: file_ids.clone(),
            poster_path: None, poster_thumb_path: None, backdrop_path: None, parent_id: None, metadata_source: MetadataSource::Tmdb, bangumi: None,
        }).await.unwrap();
        tx.commit().await.unwrap();

        let seasons = crate::repository::media::list_seasons(&db.pool, series_id).await.unwrap();
        assert_eq!(seasons.len(), 3, "应有第 1/2/3 季三行");
        for (index, (_, _, season, label)) in dirs.iter().enumerate() {
            let s = &seasons[index];
            assert_eq!(s.season_number, Some(*season));
            let eps: Vec<(i64, String, Option<String>)> = sqlx::query_as(
                "SELECT episode_number, title, poster_path FROM media_items WHERE parent_id=?1 AND media_type='episode' ORDER BY episode_number")
                .bind(s.id).fetch_all(&db.pool).await.unwrap();
            assert_eq!(eps.len(), 2, "第 {season} 季应只有本季的 2 集");
            for (ep_index, (ep_num, title, poster)) in eps.iter().enumerate() {
                assert_eq!(*ep_num, (ep_index + 1) as i64);
                assert_eq!(title, &format!("{label}{}", ep_index + 1));
                assert_eq!(poster.as_deref(), Some(format!("/s{season}e{}.jpg", ep_index + 1).as_str()));
                let still_path: Option<String> = sqlx::query_scalar(
                    "SELECT e.still_path FROM media_items e WHERE e.parent_id=?1 AND e.episode_number=?2")
                    .bind(s.id).bind(*ep_num).fetch_one(&db.pool).await.unwrap();
                if *season > 1 || *ep_num > 1 {
                    assert_eq!(still_path, None, "远端剧照已换，旧 still_path 必须清空");
                }
            }
        }

        db.pool.close().await;
        let _ = std::fs::remove_dir_all(&root);
    }

}
