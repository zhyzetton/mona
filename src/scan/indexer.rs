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

use crate::models::MediaType;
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

    // 不能用 `ON CONFLICT(file_id)`：唯一索引带 `WHERE file_id IS NOT NULL`，
    // SQLite 要求冲突目标与部分索引精确匹配。这里改为先查后写。
    let existing: Option<i64> =
        sqlx::query_scalar("SELECT id FROM media_items WHERE file_id = ?1")
            .bind(file_id)
            .fetch_optional(&mut *conn)
            .await?;

    let id = match existing {
        Some(id) => {
            sqlx::query(
                r#"
                UPDATE media_items SET
                    media_type = ?2,
                    title = ?3, original_title = ?4, year = ?5, overview = ?6,
                    poster_path = ?7, poster_thumb_path = ?8, backdrop_path = ?9,
                    -- 评分改为详情页按需拉取：重扫时清空旧的 TMDB 评分与来源。
                    rating = NULL, rating_source = NULL, rating_status = NULL,
                    tmdb_id = ?10, tmdb_kind = 'movie'
                WHERE id = ?1
                "#,
            )
            .bind(id)
            .bind(row_type)
            .bind(&detail.title)
            .bind(detail.original_title.as_deref())
            .bind(detail.year)
            .bind(detail.overview.as_deref())
            .bind(work.poster_path.as_deref())
            .bind(work.poster_thumb_path.as_deref())
            .bind(work.backdrop_path.as_deref())
            .bind(detail.tmdb_id)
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
                     tmdb_id, tmdb_kind)
                VALUES (?1, NULL, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, 'movie')
                RETURNING id
                "#,
            )
            .bind(library_id)
            .bind(file_id)
            .bind(row_type)
            .bind(&detail.title)
            .bind(detail.original_title.as_deref())
            .bind(detail.year)
            .bind(detail.overview.as_deref())
            .bind(work.poster_path.as_deref())
            .bind(work.poster_thumb_path.as_deref())
            .bind(work.backdrop_path.as_deref())
            .bind(detail.tmdb_id)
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
                let id = upsert_season(conn, library_id, series_id, season_number, detail).await?;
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
        let title = file.parsed().title;
        let title = if title.is_empty() {
            file.name.clone()
        } else {
            title
        };

        sqlx::query(
            r#"
            INSERT INTO media_items
                (library_id, parent_id, file_id, media_type, title,
                 poster_path, poster_thumb_path, backdrop_path, tmdb_id, tmdb_kind)
            VALUES (?1, ?2, ?3, 'episode', ?4, ?5, ?6, ?7, ?8, ?9)
            ON CONFLICT(file_id) DO UPDATE SET
                library_id = excluded.library_id,
                parent_id = excluded.parent_id,
                media_type = 'episode',
                title = excluded.title,
                poster_path = excluded.poster_path,
                poster_thumb_path = excluded.poster_thumb_path,
                backdrop_path = excluded.backdrop_path,
                tmdb_id = excluded.tmdb_id,
                tmdb_kind = excluded.tmdb_kind
            "#,
        )
        .bind(library_id)
        .bind(series_id)
        .bind(file_id)
        .bind(&title)
        .bind(work.poster_path.as_deref())
        .bind(work.poster_thumb_path.as_deref())
        .bind(work.backdrop_path.as_deref())
        .bind(detail.tmdb_id)
        .bind(detail.kind.map(TmdbKind::as_str))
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

    // 用 (library_id, tmdb_id) 识别同一部作品，避免重复插入。
    let existing: Option<i64> =
        sqlx::query_scalar("SELECT id FROM media_items WHERE library_id = ?1 AND tmdb_id = ?2 AND parent_id IS NULL")
            .bind(library_id)
            .bind(detail.tmdb_id)
            .fetch_optional(&mut *conn)
            .await?;

    if let Some(id) = existing {
        sqlx::query(
            r#"
            UPDATE media_items SET
                title = ?2, original_title = ?3, year = ?4, overview = ?5,
                poster_path = ?6, poster_thumb_path = ?7, backdrop_path = ?8,
                rating = NULL, rating_source = NULL, rating_status = NULL, tmdb_kind = ?9
            WHERE id = ?1
            "#,
        )
        .bind(id)
        .bind(&detail.title)
        .bind(detail.original_title.as_deref())
        .bind(detail.year)
        .bind(detail.overview.as_deref())
        .bind(work.poster_path.as_deref())
        .bind(work.poster_thumb_path.as_deref())
        .bind(work.backdrop_path.as_deref())
        .bind(detail.kind.map(TmdbKind::as_str))
        .execute(&mut *conn)
        .await?;
        return Ok(id);
    }

    sqlx::query_scalar(
        r#"
        INSERT INTO media_items
            (library_id, parent_id, file_id, media_type, title, original_title, year,
             overview, poster_path, poster_thumb_path, backdrop_path,
             tmdb_id, tmdb_kind)
        VALUES (?1, NULL, NULL, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
        RETURNING id
        "#,
    )
    .bind(library_id)
    .bind(media_type)
    .bind(&detail.title)
    .bind(detail.original_title.as_deref())
    .bind(detail.year)
    .bind(detail.overview.as_deref())
    .bind(work.poster_path.as_deref())
    .bind(work.poster_thumb_path.as_deref())
    .bind(work.backdrop_path.as_deref())
    .bind(detail.tmdb_id)
    .bind(detail.kind.map(TmdbKind::as_str))
    .fetch_one(&mut *conn)
    .await
}

async fn upsert_season(
    conn: &mut SqliteConnection,
    library_id: i64,
    series_id: i64,
    season_number: i64,
    detail: &MediaDetail,
) -> Result<i64, sqlx::Error> {
    let existing: Option<i64> = sqlx::query_scalar(
        "SELECT id FROM media_items WHERE parent_id = ?1 AND media_type = 'season' AND season_number = ?2",
    )
    .bind(series_id)
    .bind(season_number)
    .fetch_optional(&mut *conn)
    .await?;

    if let Some(id) = existing {
        return Ok(id);
    }

    let title = if season_number == 0 {
        "特别篇".to_owned()
    } else {
        format!("第 {season_number} 季")
    };

    sqlx::query_scalar(
        r#"
        INSERT INTO media_items
            (library_id, parent_id, file_id, media_type, title, season_number,
             poster_path, backdrop_path)
        VALUES (?1, ?2, NULL, 'season', ?3, ?4, ?5, ?6)
        RETURNING id
        "#,
    )
    .bind(library_id)
    .bind(series_id)
    .bind(&title)
    .bind(season_number)
    .bind(detail.poster_path.as_deref())
    .bind(detail.backdrop_path.as_deref())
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
) -> Result<(), sqlx::Error> {
    let mut title = tmdb_episode
        .and_then(|episode| episode.name.clone())
        .filter(|name| !name.trim().is_empty())
        .unwrap_or_else(|| format!("第 {episode_number} 集"));
    // 没有集号的 SP/特典：TMDB 没有对应条目时用文件名/目录名做标题，
    // 比「第 N 集」更能看出是什么内容。
    if tmdb_episode.is_none() {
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
             season_number, episode_number, poster_path, air_date, tmdb_id, tmdb_kind)
        VALUES (?1, ?2, ?3, 'episode', ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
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
            air_date = excluded.air_date,
            tmdb_id = excluded.tmdb_id,
            tmdb_kind = excluded.tmdb_kind
        "#,
    )
    .bind(library_id)
    .bind(season_id)
    .bind(file_id)
    .bind(&title)
    .bind(tmdb_episode.and_then(|episode| episode.overview.as_deref()))
    .bind(season_number)
    .bind(episode_number)
    .bind(tmdb_episode.and_then(|episode| episode.still_path.as_deref()))
    .bind(tmdb_episode.and_then(|episode| episode.air_date.as_deref()))
    .bind(detail.tmdb_id)
    .bind(detail.kind.map(TmdbKind::as_str))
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
            poster_path: None, poster_thumb_path: None, backdrop_path: None,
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

    /// 动画库里的剧场版保留 anime 分类，从「动画」页仍能看到。
    /// 动画库里的剧场版归到「电影」分类。
    ///
    /// 以前为了让它在动画页可见而保留库类型，结果动画页塞满剧场版、
    /// 电影页反而找不到它们。剧场版就是电影，分类应当一致。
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
            poster_path: None, poster_thumb_path: None, backdrop_path: None,
        }).await.unwrap();
        tx.commit().await.unwrap();

        let (media_type, kind, parent): (String, String, Option<i64>) = sqlx::query_as(
            "SELECT media_type, tmdb_kind, parent_id FROM media_items WHERE file_id=?1")
            .bind(file_id).fetch_one(&db.pool).await.unwrap();
        assert_eq!(media_type, "movie");
        assert_eq!(kind, "movie");
        assert_eq!(parent, None);

        db.pool.close().await;
        let _ = std::fs::remove_dir_all(&root);
    }

}
