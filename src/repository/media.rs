use sqlx::{FromRow, SqliteConnection, SqlitePool};

use crate::models::{MediaDetail, MediaType, PosterItem, RecentWatchedRow, StorageType, VideoRow};

/// 扫描前从 files 表读出的旧记录，用于增量判断。
#[derive(Debug, Default, Clone, FromRow)]
pub struct ExistingFile {
    pub id: i64,
    pub path: String,
    pub size: i64,
    pub mtime: Option<i64>,
    pub duration: Option<i64>,
    pub resolution: Option<String>,
    pub width: Option<i64>,
    pub height: Option<i64>,
    pub subtitle_path: Option<String>,
}

/// 待写入 files 表的一条记录。
pub struct FileRecord<'a> {
    pub library_id: i64,
    pub path: &'a str,
    pub storage_type: StorageType,
    pub size: i64,
    pub duration: Option<i64>,
    pub resolution: Option<&'a str>,
    pub format: &'a str,
    pub mtime: Option<i64>,
    pub width: Option<i64>,
    pub height: Option<i64>,
    /// 同目录匹配到的外挂字幕路径（WebDAV 完整 URL 或本地路径）。
    pub subtitle_path: Option<&'a str>,
}

pub async fn existing_files(
    pool: &SqlitePool,
    library_id: i64,
) -> Result<Vec<ExistingFile>, sqlx::Error> {
    sqlx::query_as::<_, ExistingFile>(
        r#"
        SELECT id, path, size, mtime, duration, resolution, width, height, subtitle_path
        FROM files
        WHERE library_id = ?1
        "#,
    )
    .bind(library_id)
    .fetch_all(pool)
    .await
}

/// 按 (library_id, path) 插入或更新，返回文件 id。
pub async fn upsert_file(
    conn: &mut SqliteConnection,
    record: &FileRecord<'_>,
) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar(
        r#"
        INSERT INTO files
            (library_id, path, storage_type, size, duration, resolution, format, mtime, width, height, subtitle_path)
        VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
        ON CONFLICT(library_id, path) DO UPDATE SET
            storage_type = excluded.storage_type,
            size = excluded.size,
            duration = excluded.duration,
            resolution = excluded.resolution,
            format = excluded.format,
            mtime = excluded.mtime,
            width = excluded.width,
            height = excluded.height,
            subtitle_path = excluded.subtitle_path
        RETURNING id
        "#,
    )
    .bind(record.library_id)
    .bind(record.path)
    .bind(record.storage_type)
    .bind(record.size)
    .bind(record.duration)
    .bind(record.resolution)
    .bind(record.format)
    .bind(record.mtime)
    .bind(record.width)
    .bind(record.height)
    .bind(record.subtitle_path)
    .fetch_one(&mut *conn)
    .await
}

/// 保证一个文件对应一个 video 类型的 MediaItem，返回 media item id。
#[allow(dead_code)]
pub async fn upsert_video_item(
    conn: &mut SqliteConnection,
    library_id: i64,
    file_id: i64,
    title: &str,
    poster_path: Option<&str>,
    poster_thumb_path: Option<&str>,
) -> Result<i64, sqlx::Error> {
    let existing: Option<i64> = sqlx::query_scalar("SELECT id FROM media_items WHERE file_id = ?1")
        .bind(file_id)
        .fetch_optional(&mut *conn)
        .await?;

    if let Some(id) = existing {
        sqlx::query(
            "UPDATE media_items SET title = ?2, poster_path = ?3, poster_thumb_path = ?4 WHERE id = ?1",
        )
        .bind(id)
        .bind(title)
        .bind(poster_path)
        .bind(poster_thumb_path)
        .execute(&mut *conn)
        .await?;
        Ok(id)
    } else {
        sqlx::query_scalar(
            r#"
            INSERT INTO media_items
                (library_id, parent_id, file_id, media_type, title, poster_path, poster_thumb_path)
            VALUES (?1, NULL, ?2, 'video', ?3, ?4, ?5)
            RETURNING id
            "#,
        )
        .bind(library_id)
        .bind(file_id)
        .bind(title)
        .bind(poster_path)
        .bind(poster_thumb_path)
        .fetch_one(&mut *conn)
        .await
    }
}

/// 删除文件记录；先删关联的 media item，避免 `ON DELETE SET NULL` 留下孤儿条目。
pub async fn remove_files(conn: &mut SqliteConnection, file_ids: &[i64]) -> Result<(), sqlx::Error> {
    for chunk in file_ids.chunks(400) {
        let placeholders = placeholders(chunk.len());
        let delete_items_sql = format!("DELETE FROM media_items WHERE file_id IN ({placeholders})");
        let delete_files_sql = format!("DELETE FROM files WHERE id IN ({placeholders})");

        let mut delete_items = sqlx::query(&delete_items_sql);
        for id in chunk {
            delete_items = delete_items.bind(id);
        }
        delete_items.execute(&mut *conn).await?;

        let mut delete_files = sqlx::query(&delete_files_sql);
        for id in chunk {
            delete_files = delete_files.bind(id);
        }
        delete_files.execute(&mut *conn).await?;
    }
    Ok(())
}

/// 扁平视频条目（一个文件一条记录）：`video` 与 `local` 两种类型。
///
/// 剧集/综艺的文件挂在 episode 节点下，不在这里返回。
#[allow(dead_code)]
pub async fn list_videos(
    pool: &SqlitePool,
    library_id: i64,
) -> Result<Vec<VideoRow>, sqlx::Error> {
    sqlx::query_as::<_, VideoRow>(
        r#"
        SELECT
            mi.id AS media_item_id,
            mi.title,
            mi.poster_path,
            f.path AS file_path,
            f.duration,
            f.width,
            f.height,
            f.size,
            f.format,
            f.mtime
        FROM media_items mi
        JOIN files f ON f.id = mi.file_id
        WHERE mi.library_id = ?1 AND mi.media_type IN ('video', 'local')
        ORDER BY f.path
        "#,
    )
    .bind(library_id)
    .fetch_all(pool)
    .await
}

fn placeholders(count: usize) -> String {
    std::iter::repeat_n("?", count)
        .collect::<Vec<_>>()
        .join(", ")
}

/// 删除媒体库里「没有任何子节点」的作品节点（series/anime/variety/documentary）。
///
/// 搜刮失败、作品改名或分组变化后，旧的作品节点会失去所有分集，
/// 但自身仍留在 media_items 里，于是海报墙上出现一张点进去空白的卡片。
/// 返回删除的行数。
pub async fn remove_empty_works(
    conn: &mut SqliteConnection,
    library_id: i64,
) -> Result<u64, sqlx::Error> {
    // 先清掉没有分集的季：搜刮到的作品如果所有文件都没有集号
    // （全被降级成花絮），会留下一个空季，进而让作品卡片变空。
    let seasons = sqlx::query(
        r#"
        DELETE FROM media_items
        WHERE library_id = ?1
          AND media_type = 'season'
          AND NOT EXISTS (
              SELECT 1 FROM media_items episode
              WHERE episode.parent_id = media_items.id AND episode.media_type = 'episode'
          )
        "#,
    )
    .bind(library_id)
    .execute(&mut *conn)
    .await?;

    let roots = sqlx::query(
        r#"
        DELETE FROM media_items
        WHERE library_id = ?1
          AND media_type IN ('series', 'anime', 'variety', 'documentary')
          -- 挂了文件的根节点是单片（动画库里的剧场版），不是空作品。
          AND file_id IS NULL
          AND NOT EXISTS (
              SELECT 1 FROM media_items child WHERE child.parent_id = media_items.id
          )
        "#,
    )
    .bind(library_id)
    .execute(&mut *conn)
    .await?;
    Ok(seasons.rows_affected() + roots.rows_affected())
}

const POSTER_SELECT: &str = r#"
    SELECT
        mi.id,
        mi.title,
        mi.poster_path,
        mi.poster_thumb_path,
        mi.year,
        mi.media_type,
        mi.rating,
        f.duration,
        f.width,
        f.height,
        f.mtime
    FROM media_items mi
    LEFT JOIN files f ON f.id = mi.file_id
"#;

const POSTER_ORDER: &str = r#"
    ORDER BY mi.year IS NULL, mi.year DESC, f.mtime DESC, mi.title
"#;

/// 只显示未隐藏媒体库的内容。
const VISIBLE: &str = "mi.library_id IN (SELECT id FROM libraries WHERE hidden = 0)";

/// 首页每个分类取前 N 条。
///
/// 只取根条目：挂在动画作品下的剧场版/番外（`parent_id` 非空）在动画详情页
/// 以 tab 展示，不单独出现在电影/动画海报墙里。
pub async fn top_by_type(
    pool: &SqlitePool,
    media_type: MediaType,
    limit: i64,
) -> Result<Vec<PosterItem>, sqlx::Error> {
    let sql = format!(
        "{POSTER_SELECT} WHERE mi.media_type = ?1 AND mi.parent_id IS NULL AND {VISIBLE} {POSTER_ORDER} LIMIT ?2"
    );
    sqlx::query_as::<_, PosterItem>(&sql)
        .bind(media_type)
        .bind(limit)
        .fetch_all(pool)
        .await
}

/// 分类页完整海报墙（测试与扫描模块使用；分类页界面走分页版 `list_by_type_paged`）。
#[allow(dead_code)]
pub async fn list_by_type(
    pool: &SqlitePool,
    media_type: MediaType,
) -> Result<Vec<PosterItem>, sqlx::Error> {
    let sql = format!(
        "{POSTER_SELECT} WHERE mi.media_type = ?1 AND mi.parent_id IS NULL AND {VISIBLE} {POSTER_ORDER}"
    );
    sqlx::query_as::<_, PosterItem>(&sql)
        .bind(media_type)
        .fetch_all(pool)
        .await
}

/// 海报排序加上 `mi.id` 作为决胜键：同年同名条目在跨页查询时顺序稳定，不会重复或漏项。
const POSTER_PAGE_ORDER: &str = "ORDER BY mi.year IS NULL, mi.year DESC, f.mtime DESC, mi.title, mi.id";

fn page_bounds(page: u32, page_size: u32) -> (i64, i64) {
    let limit = i64::from(page_size.max(1));
    let offset = i64::from(page).saturating_mul(limit);
    (limit, offset)
}

fn normalize_page(page: u32, total: i64, page_size: u32) -> u32 {
    if total <= 0 {
        return 0;
    }
    let limit = i64::from(page_size.max(1));
    let total_pages = (total.saturating_add(limit - 1)) / limit;
    page.min(total_pages.saturating_sub(1) as u32)
}

/// 分类页分页海报墙，返回 `(当前页条目, 总条目数, 实际生效的 0 基页码)`。
pub async fn list_by_type_paged(
    pool: &SqlitePool,
    media_type: MediaType,
    page: u32,
    page_size: u32,
) -> Result<(Vec<PosterItem>, i64, u32), sqlx::Error> {
    let where_sql = format!("WHERE mi.media_type = ?1 AND mi.parent_id IS NULL AND {VISIBLE}");
    let count_sql = format!("SELECT COUNT(*) FROM media_items mi {where_sql}");
    let total: i64 = sqlx::query_scalar(&count_sql)
        .bind(media_type)
        .fetch_one(pool)
        .await?;

    let page = normalize_page(page, total, page_size);
    let (limit, offset) = page_bounds(page, page_size);
    let sql = format!("{POSTER_SELECT} {where_sql} {POSTER_PAGE_ORDER} LIMIT ?2 OFFSET ?3");
    let items = sqlx::query_as::<_, PosterItem>(&sql)
        .bind(media_type)
        .bind(limit)
        .bind(offset)
        .fetch_all(pool)
        .await?;
    Ok((items, total, page))
}

/// 某个媒体库内海报墙的分页版本（口径与 `list_by_library` / `item_counts_by_library` 一致）。
pub async fn list_by_library_paged(
    pool: &SqlitePool,
    library_id: i64,
    page: u32,
    page_size: u32,
) -> Result<(Vec<PosterItem>, i64, u32), sqlx::Error> {
    let where_sql =
        "WHERE mi.library_id = ?1 AND mi.parent_id IS NULL AND mi.media_type NOT IN ('season', 'episode')";
    let count_sql = format!("SELECT COUNT(*) FROM media_items mi {where_sql}");
    let total: i64 = sqlx::query_scalar(&count_sql)
        .bind(library_id)
        .fetch_one(pool)
        .await?;

    let page = normalize_page(page, total, page_size);
    let (limit, offset) = page_bounds(page, page_size);
    let sql = format!("{POSTER_SELECT} {where_sql} {POSTER_PAGE_ORDER} LIMIT ?2 OFFSET ?3");
    let items = sqlx::query_as::<_, PosterItem>(&sql)
        .bind(library_id)
        .bind(limit)
        .bind(offset)
        .fetch_all(pool)
        .await?;
    Ok((items, total, page))
}

/// 搜索分页版本，口径与 `search` 一致。
pub async fn search_paged(
    pool: &SqlitePool,
    keyword: &str,
    page: u32,
    page_size: u32,
) -> Result<(Vec<PosterItem>, i64, u32), sqlx::Error> {
    let pattern = format!("%{}%", escape_like(keyword));
    let where_sql = r#"WHERE (mi.title LIKE ?1 ESCAPE '\' OR mi.original_title LIKE ?1 ESCAPE '\')
          AND mi.media_type NOT IN ('season', 'episode', 'local')
          AND mi.library_id IN (SELECT id FROM libraries WHERE hidden = 0)"#;
    let count_sql = format!("SELECT COUNT(*) FROM media_items mi {where_sql}");
    let total: i64 = sqlx::query_scalar(&count_sql)
        .bind(&pattern)
        .fetch_one(pool)
        .await?;

    let page = normalize_page(page, total, page_size);
    let (limit, offset) = page_bounds(page, page_size);
    let sql = format!("{POSTER_SELECT} {where_sql} {POSTER_PAGE_ORDER} LIMIT ?2 OFFSET ?3");
    let items = sqlx::query_as::<_, PosterItem>(&sql)
        .bind(&pattern)
        .bind(limit)
        .bind(offset)
        .fetch_all(pool)
        .await?;
    Ok((items, total, page))
}

/// 搜索标题或原名包含关键词的可展示条目（测试使用；界面走 `search_paged`）。
///
/// 不包含本地视频（`media_type = 'local'`）与隐藏库内容；
/// season / episode 不单独作为搜索结果展示。挂在动画作品下的剧场版
/// （parent_id 非空）本身是可播放的电影条目，搜索仍可命中。
#[allow(dead_code)]
pub async fn search(
    pool: &SqlitePool,
    keyword: &str,
) -> Result<Vec<PosterItem>, sqlx::Error> {
    let pattern = format!("%{}%", escape_like(keyword));
    let sql = format!(
        r#"{POSTER_SELECT}
        WHERE (mi.title LIKE ?1 ESCAPE '\' OR mi.original_title LIKE ?1 ESCAPE '\')
          AND mi.media_type NOT IN ('season', 'episode', 'local')
          AND {VISIBLE}
        {POSTER_ORDER}"#
    );
    sqlx::query_as::<_, PosterItem>(&sql)
        .bind(pattern)
        .fetch_all(pool)
        .await
}

/// 记录某个条目最近一次播放时间（分集记录在分集行，电影记录在电影行）。
pub async fn mark_watched(pool: &SqlitePool, item_id: i64) -> Result<(), sqlx::Error> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0);
    sqlx::query("UPDATE media_items SET last_watched_at = ?2 WHERE id = ?1")
        .bind(item_id)
        .bind(now)
        .execute(pool)
        .await?;
    Ok(())
}

/// 最近观看列表（同一部作品只保留最新一条，按观看时间倒序）。
///
/// 分集记录会回溯到所属作品根节点用于跳转，标题拼成「作品名 分集名」；
/// 缩略图优先使用分集截图，其次背景图 / 海报。隐藏资源库中的观看记录不展示。
pub async fn recent_watched(
    pool: &SqlitePool,
    limit: i64,
) -> Result<Vec<RecentWatchedRow>, sqlx::Error> {
    let rows: Vec<RecentWatchedRow> = sqlx::query_as(
        r#"
        SELECT
            CASE WHEN e.media_type = 'episode'
                 THEN COALESCE(root.id, e.parent_id, e.id)
                 ELSE e.id
            END AS media_item_id,
            CASE WHEN e.media_type = 'episode'
                 THEN COALESCE(root.title || ' ' || e.title, e.title)
                 ELSE e.title
            END AS title,
            COALESCE(
                NULLIF(e.still_path, ''),
                NULLIF(e.backdrop_path, ''),
                NULLIF(root.backdrop_path, ''),
                NULLIF(root.poster_path, ''),
                NULLIF(e.poster_path, '')
            ) AS image_path,
            e.last_watched_at AS last_watched_at
        FROM media_items e
        LEFT JOIN media_items season
            ON season.id = e.parent_id AND season.media_type = 'season'
        LEFT JOIN media_items root
            ON root.id = CASE
                WHEN e.media_type = 'episode'
                THEN COALESCE(season.parent_id, e.parent_id)
                ELSE NULL
            END
        WHERE e.last_watched_at IS NOT NULL
          AND e.media_type IN ('episode', 'movie', 'video', 'local')
          AND e.library_id IN (SELECT id FROM libraries WHERE hidden = 0)
        ORDER BY e.last_watched_at DESC, e.id DESC
        LIMIT ?1
        "#,
    )
    .bind(limit.saturating_mul(8).max(limit))
    .fetch_all(pool)
    .await?;

    let mut seen = std::collections::HashSet::new();
    Ok(rows
        .into_iter()
        .filter(|row| seen.insert(row.media_item_id))
        .take(limit.max(0) as usize)
        .collect())
}

/// 最近观看的分页版本：在 SQL 内先按作品根去重（同 `recent_watched` 规则），再做精确分页。
/// 返回 `(当前页记录, 去重后的总记录数)`。
pub async fn recent_watched_paged(
    pool: &SqlitePool,
    page: u32,
    page_size: u32,
) -> Result<(Vec<RecentWatchedRow>, i64, u32), sqlx::Error> {
    const BASE_CTE: &str = r#"
        WITH raw AS (
            SELECT
                e.id AS src_id,
                CASE WHEN e.media_type = 'episode'
                     THEN COALESCE(root.id, e.parent_id, e.id)
                     ELSE e.id
                END AS media_item_id,
                CASE WHEN e.media_type = 'episode'
                     THEN COALESCE(root.title || ' ' || e.title, e.title)
                     ELSE e.title
                END AS title,
                COALESCE(
                    NULLIF(e.still_path, ''),
                    NULLIF(e.backdrop_path, ''),
                    NULLIF(root.backdrop_path, ''),
                    NULLIF(root.poster_path, ''),
                    NULLIF(e.poster_path, '')
                ) AS image_path,
                e.last_watched_at AS last_watched_at
            FROM media_items e
            LEFT JOIN media_items season
                ON season.id = e.parent_id AND season.media_type = 'season'
            LEFT JOIN media_items root
                ON root.id = CASE
                    WHEN e.media_type = 'episode'
                    THEN COALESCE(season.parent_id, e.parent_id)
                    ELSE NULL
                END
            WHERE e.last_watched_at IS NOT NULL
              AND e.media_type IN ('episode', 'movie', 'video', 'local')
              AND e.library_id IN (SELECT id FROM libraries WHERE hidden = 0)
        ),
        deduped AS (
            SELECT media_item_id, title, image_path, last_watched_at
            FROM (
                SELECT *, ROW_NUMBER() OVER (
                    PARTITION BY media_item_id
                    ORDER BY last_watched_at DESC, src_id DESC
                ) AS rn
                FROM raw
            )
            WHERE rn = 1
        )"#;

    let count_sql = format!("{BASE_CTE} SELECT COUNT(*) FROM deduped");
    let total: i64 = sqlx::query_scalar(&count_sql).fetch_one(pool).await?;
    let page = normalize_page(page, total, page_size);
    let (limit, offset) = page_bounds(page, page_size);

    let sql = format!(
        "{BASE_CTE} SELECT media_item_id, title, image_path, last_watched_at
         FROM deduped ORDER BY last_watched_at DESC, media_item_id DESC LIMIT ?1 OFFSET ?2"
    );
    let items = sqlx::query_as::<_, RecentWatchedRow>(&sql)
        .bind(limit)
        .bind(offset)
        .fetch_all(pool)
        .await?;
    Ok((items, total, page))
}

/// 转义 LIKE 通配符，避免用户输入的 `%`、`_` 匹配任意内容。
fn escape_like(input: &str) -> String {    input
        .replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_")
}

/// 每个媒体库内可展示的条目数（文件夹卡片用，口径与 `list_by_library` 一致）。
pub async fn item_counts_by_library(pool: &SqlitePool) -> Result<Vec<(i64, i64)>, sqlx::Error> {
    sqlx::query_as::<_, (i64, i64)>(
        r#"
        SELECT library_id, COUNT(*)
        FROM media_items
        WHERE media_type NOT IN ('season', 'episode')
          AND parent_id IS NULL
        GROUP BY library_id
        "#,
    )
    .fetch_all(pool)
    .await
}

/// 每个分类的条目数，用于首页标题。
pub async fn category_counts(pool: &SqlitePool) -> Result<Vec<(MediaType, i64)>, sqlx::Error> {
    sqlx::query_as::<_, (MediaType, i64)>(
        r#"
        SELECT mi.media_type, COUNT(*)
        FROM media_items mi
        JOIN libraries l ON l.id = mi.library_id
        WHERE mi.media_type NOT IN ('season', 'episode')
          AND mi.parent_id IS NULL
          AND l.hidden = 0
        GROUP BY mi.media_type
        "#,
    )
    .fetch_all(pool)
    .await
}

/// 每个文件路径 → 已搜刮条目的 tmdb_id（未搜刮的行返回 None）。
///
/// 增量搜刮用：文件没变化、且已经有 tmdb_id 的作品不必再联网搜一次。
pub async fn file_tmdb_ids(
    pool: &SqlitePool,
    library_id: i64,
) -> Result<Vec<(String, Option<i64>)>, sqlx::Error> {
    sqlx::query_as::<_, (String, Option<i64>)>(
        "SELECT f.path, mi.tmdb_id
         FROM media_items mi
         JOIN files f ON f.id = mi.file_id
         WHERE mi.library_id = ?1",
    )
    .bind(library_id)
    .fetch_all(pool)
    .await
}

/// 已作为分集入库的文件路径 → 当前季号，供增量扫描发现历史归季错误后重排。
pub async fn episode_seasons_by_path(
    pool: &SqlitePool,
    library_id: i64,
) -> Result<Vec<(String, Option<i64>)>, sqlx::Error> {
    sqlx::query_as::<_, (String, Option<i64>)>(
        "SELECT f.path, mi.season_number
         FROM media_items mi
         JOIN files f ON f.id = mi.file_id
         WHERE mi.library_id = ?1 AND mi.media_type = 'episode'",
    )
    .bind(library_id)
    .fetch_all(pool)
    .await
}

pub async fn get_detail(
    pool: &SqlitePool,
    id: i64,
) -> Result<Option<MediaDetail>, sqlx::Error> {
    sqlx::query_as::<_, MediaDetail>(
        r#"
        SELECT
            mi.id,
            mi.title,
            mi.original_title,
            mi.year,
            mi.overview,
            mi.poster_path,
            mi.backdrop_path,
            mi.rating,
            mi.rating_source,
            mi.rating_status,
            mi.credits_status,
            mi.tmdb_id,
            mi.tmdb_kind,
            mi.bangumi_id,
            mi.parent_id,
            (SELECT p.media_type FROM media_items p WHERE p.id = mi.parent_id) AS parent_media_type,
            mi.animation,
            mi.season_number,
            mi.season_name,
            mi.season_synced,
            mi.media_type,
            f.path AS file_path,
            f.size,
            f.duration,
            f.width,
            f.height,
            f.format,
            f.subtitle_path,
            COALESCE(f.storage_type, l.storage_type) AS storage_type,
            l.webdav_username,
            l.webdav_password
        FROM media_items mi
        LEFT JOIN files f ON f.id = mi.file_id
        LEFT JOIN libraries l ON l.id = mi.library_id
        WHERE mi.id = ?1
        "#,
    )
    .bind(id)
    .fetch_optional(pool)
    .await
}

/// 所有带海报的条目及其缩略图路径。启动后后台补齐/校验（缓存目录可能被清理）。
pub async fn items_with_posters(
    pool: &SqlitePool,
) -> Result<Vec<(i64, String, Option<String>)>, sqlx::Error> {
    sqlx::query_as::<_, (i64, String, Option<String>)>(
        r#"
        SELECT id, poster_path, poster_thumb_path
        FROM media_items
        WHERE poster_path IS NOT NULL AND poster_path <> ''
        "#,
    )
    .fetch_all(pool)
    .await
}

pub async fn set_poster_thumbnail(
    pool: &SqlitePool,
    id: i64,
    thumb_path: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query("UPDATE media_items SET poster_thumb_path = ?2 WHERE id = ?1")
        .bind(id)
        .bind(thumb_path)
        .execute(pool)
        .await?;
    Ok(())
}

/// 每个媒体库已索引的视频数（设置页统计用）。
///
/// 统计所有会直接展示的叶子条目：扁平视频（video/local）、电影，
/// 以及剧集下的分集。以前只数 `media_type = 'video'`，
/// 于是电影库和剧集库都显示 0 个视频。
pub async fn video_counts_by_library(
    pool: &SqlitePool,
) -> Result<Vec<(i64, i64)>, sqlx::Error> {
    sqlx::query_as::<_, (i64, i64)>(
        r#"
        SELECT library_id, COUNT(*)
        FROM media_items
        -- 挂了文件的根节点也算（动画库里的剧场版是单个可播放条目）。
        WHERE media_type IN ('video', 'local', 'movie', 'episode')
           OR file_id IS NOT NULL
        GROUP BY library_id
        "#,
    )
    .fetch_all(pool)
    .await
}

pub async fn count_videos_in_library(
    pool: &SqlitePool,
    library_id: i64,
) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT COUNT(*) FROM media_items
         WHERE library_id = ?1
           AND (media_type IN ('video', 'local', 'movie', 'episode') OR file_id IS NOT NULL)",
    )
    .bind(library_id)
    .fetch_one(pool)
    .await
}

/// 每个资源库包含的文件夹数：文件所在目录去重。
///
/// 本地路径用反斜杠、WebDAV 用斜杠，这里统一后再截取父目录，
/// 避免同一个目录因分隔符不同被算成两个。
pub async fn folder_counts_by_library(
    pool: &SqlitePool,
) -> Result<Vec<(i64, i64)>, sqlx::Error> {
    let rows: Vec<(String, i64)> = sqlx::query_as("SELECT path, library_id FROM files")
        .fetch_all(pool)
        .await?;

    let mut dirs: std::collections::HashMap<i64, std::collections::HashSet<String>> =
        std::collections::HashMap::new();
    for (path, library_id) in rows {
        let normalized = path.replace('\\', "/");
        let dir = normalized
            .rsplit_once('/')
            .map(|(parent, _)| parent.to_owned())
            .unwrap_or_default();
        dirs.entry(library_id).or_default().insert(dir);
    }

    Ok(dirs
        .into_iter()
        .map(|(library_id, set)| (library_id, set.len() as i64))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Database;

    #[test]
    fn builds_placeholders() {
        assert_eq!(placeholders(3), "?, ?, ?");
    }

    #[test]
    fn escapes_like_wildcards() {
        assert_eq!(escape_like("100%"), "100\\%");
        assert_eq!(escape_like("a_b"), "a\\_b");
        assert_eq!(escape_like("a\\b"), "a\\\\b");
    }

    /// 最近观看：分集回溯到作品根并按作品去重，标题拼接作品名+分集名，
    /// 缩略图优先分集截图；电影直接是自身。
    #[tokio::test]
    async fn recent_watched_resolves_root_and_dedupes() {
        let root = temp_root("recent");
        std::fs::create_dir_all(&root).unwrap();
        let db = Database::init(root.join("t.db")).await.unwrap();
        let lib_id: i64 = sqlx::query_scalar(
            "INSERT INTO libraries (name,storage_type,path,scrape,created_at) VALUES ('v','webdav','/x',1,0) RETURNING id")
            .fetch_one(&db.pool).await.unwrap();

        let series_id: i64 = sqlx::query_scalar(
            "INSERT INTO media_items (library_id,media_type,title,backdrop_path) VALUES (?1,'anime','学生会也有洞！','C:/img/backdrop.jpg') RETURNING id")
            .bind(lib_id).fetch_one(&db.pool).await.unwrap();
        let season_id: i64 = sqlx::query_scalar(
            "INSERT INTO media_items (library_id,parent_id,media_type,title,season_number) VALUES (?1,?2,'season','第 1 季',1) RETURNING id")
            .bind(lib_id).bind(series_id).fetch_one(&db.pool).await.unwrap();
        for (ep, title, still, watched) in [
            (9i64, "第 9 集", Some("C:/img/still9.jpg"), 100i64),
            (10, "《驹绢与拉面》", Some("C:/img/still10.jpg"), 200),
        ] {
            sqlx::query(
                "INSERT INTO media_items (library_id,parent_id,media_type,title,season_number,episode_number,still_path,last_watched_at)
                 VALUES (?1,?2,'episode',?3,1,?4,?5,?6)")
                .bind(lib_id).bind(season_id).bind(title).bind(ep).bind(still).bind(watched)
                .execute(&db.pool).await.unwrap();
        }
        sqlx::query(
            "INSERT INTO media_items (library_id,media_type,title,backdrop_path,last_watched_at)
             VALUES (?1,'movie','某部电影','C:/img/movie.jpg',150)")
            .bind(lib_id).execute(&db.pool).await.unwrap();

        let recent = recent_watched(&db.pool, 10).await.unwrap();
        assert_eq!(recent.len(), 2, "同一作品的多集应去重成一条: {recent:?}");
        assert_eq!(recent[0].media_item_id, series_id);
        assert_eq!(recent[0].title, "学生会也有洞！ 《驹绢与拉面》");
        assert_eq!(recent[0].image_path.as_deref(), Some("C:/img/still10.jpg"));
        assert_eq!(recent[1].title, "某部电影");
        assert_eq!(recent[1].image_path.as_deref(), Some("C:/img/movie.jpg"));

        db.pool.close().await;
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 隐藏资源库后，其观看记录不出现在最近观看（含分集回溯到作品的情况）。
    #[tokio::test]
    async fn recent_watched_skips_hidden_library() {
        let root = temp_root("recent-hidden");
        std::fs::create_dir_all(&root).unwrap();
        let db = Database::init(root.join("t.db")).await.unwrap();

        let visible: i64 = sqlx::query_scalar(
            "INSERT INTO libraries (name,storage_type,path,scrape,created_at) VALUES ('v','webdav','/v',1,0) RETURNING id")
            .fetch_one(&db.pool).await.unwrap();
        let hidden: i64 = sqlx::query_scalar(
            "INSERT INTO libraries (name,storage_type,path,scrape,created_at,hidden) VALUES ('h','webdav','/h',1,0,1) RETURNING id")
            .fetch_one(&db.pool).await.unwrap();

        sqlx::query(
            "INSERT INTO media_items (library_id,media_type,title,last_watched_at)
             VALUES (?1,'movie','可见电影',100)")
            .bind(visible).execute(&db.pool).await.unwrap();
        sqlx::query(
            "INSERT INTO media_items (library_id,media_type,title,last_watched_at)
             VALUES (?1,'movie','隐藏电影',300)")
            .bind(hidden).execute(&db.pool).await.unwrap();
        let series: i64 = sqlx::query_scalar(
            "INSERT INTO media_items (library_id,media_type,title) VALUES (?1,'anime','隐藏动画') RETURNING id")
            .bind(hidden).fetch_one(&db.pool).await.unwrap();
        let season: i64 = sqlx::query_scalar(
            "INSERT INTO media_items (library_id,parent_id,media_type,title,season_number) VALUES (?1,?2,'season','第 1 季',1) RETURNING id")
            .bind(hidden).bind(series).fetch_one(&db.pool).await.unwrap();
        sqlx::query(
            "INSERT INTO media_items (library_id,parent_id,media_type,title,season_number,episode_number,last_watched_at)
             VALUES (?1,?2,'episode','第 1 集',1,1,400)")
            .bind(hidden).bind(season).execute(&db.pool).await.unwrap();

        let recent = recent_watched(&db.pool, 10).await.unwrap();
        let titles: Vec<&str> = recent.iter().map(|row| row.title.as_str()).collect();
        assert_eq!(titles, vec!["可见电影"]);

        db.pool.close().await;
        let _ = std::fs::remove_dir_all(&root);
    }

    /// list_subworks 返回子作品分类所需的 tmdb_kind / animation / media_type。
    #[tokio::test]
    async fn list_subworks_exposes_category_fields() {
        let root = temp_root("subworks");
        std::fs::create_dir_all(&root).unwrap();
        let db = Database::init(root.join("t.db")).await.unwrap();
        let lib_id: i64 = sqlx::query_scalar(
            "INSERT INTO libraries (name,storage_type,path,scrape,created_at) VALUES ('t','webdav','/x',1,0) RETURNING id")
            .fetch_one(&db.pool).await.unwrap();
        let anime: i64 = sqlx::query_scalar(
            "INSERT INTO media_items (library_id,media_type,title) VALUES (?1,'anime','排球少年') RETURNING id")
            .bind(lib_id).fetch_one(&db.pool).await.unwrap();
        sqlx::query(
            "INSERT INTO media_items (library_id,parent_id,media_type,title,year,tmdb_kind,animation)
             VALUES (?1,?2,'movie','排球少年！！垃圾场决战',2024,'movie',1)")
            .bind(lib_id).bind(anime).execute(&db.pool).await.unwrap();
        sqlx::query(
            "INSERT INTO media_items (library_id,parent_id,media_type,title,year,tmdb_kind,animation)
             VALUES (?1,?2,'anime','银魂-三叶篇',2017,'tv',0)")
            .bind(lib_id).bind(anime).execute(&db.pool).await.unwrap();

        let rows = list_subworks(&db.pool, anime).await.unwrap();
        assert_eq!(rows.len(), 2);
        let movie = rows
            .iter()
            .find(|row| row.title.contains("垃圾场决战"))
            .unwrap();
        assert_eq!(movie.media_type, MediaType::Movie);
        assert_eq!(movie.tmdb_kind.as_deref(), Some("movie"));
        assert_eq!(movie.animation, Some(true));
        let tv = rows
            .iter()
            .find(|row| row.title.contains("三叶篇"))
            .unwrap();
        assert_eq!(tv.media_type, MediaType::Anime);
        assert_eq!(tv.tmdb_kind.as_deref(), Some("tv"));
        assert_eq!(tv.animation, Some(false));

        db.pool.close().await;
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 搜索匹配标题/原名，排除本地视频、隐藏库与季集行。
    #[tokio::test]
    async fn search_filters_title_and_excludes_local() {
        let root = temp_root("search");
        std::fs::create_dir_all(&root).unwrap();
        let db = Database::init(root.join("t.db")).await.unwrap();

        let visible: i64 = sqlx::query_scalar(
            "INSERT INTO libraries (name,storage_type,path,scrape,created_at) VALUES ('v','webdav','/x',1,0) RETURNING id")
            .fetch_one(&db.pool).await.unwrap();
        let hidden: i64 = sqlx::query_scalar(
            "INSERT INTO libraries (name,storage_type,path,scrape,created_at,hidden) VALUES ('h','webdav','/h',1,0,1) RETURNING id")
            .fetch_one(&db.pool).await.unwrap();

        let insert = |library_id: i64, media_type: &str, title: &str, original: Option<&str>| {
            let pool = db.pool.clone();
            let media_type = media_type.to_owned();
            let title = title.to_owned();
            let original = original.map(str::to_owned);
            async move {
                sqlx::query(
                    "INSERT INTO media_items (library_id,media_type,title,original_title) VALUES (?1,?2,?3,?4)")
                    .bind(library_id).bind(media_type).bind(title).bind(original)
                    .execute(&pool).await.unwrap();
            }
        };

        insert(visible, "movie", "千与千寻", Some("千と千尋の神隠し")).await;
        insert(visible, "series", "进击的巨人", None).await;
        insert(visible, "episode", "千与千寻 第 1 集", None).await;
        insert(visible, "local", "千与千寻 家庭录像", None).await;
        insert(hidden, "movie", "千与千寻 隐藏库", None).await;

        let results = search(&db.pool, "千与千寻").await.unwrap();
        let titles: Vec<String> = results.into_iter().map(|item| item.title).collect();
        assert_eq!(titles, vec!["千与千寻".to_owned()]);

        // 原名也能命中。
        let results = search(&db.pool, "神隠し").await.unwrap();
        assert_eq!(results.len(), 1);

        // `%` 被转义，不会匹配所有内容。
        let results = search(&db.pool, "%").await.unwrap();
        assert!(results.is_empty());

        db.pool.close().await;
        let _ = std::fs::remove_dir_all(&root);
    }

    fn temp_root(tag: &str) -> std::path::PathBuf {
        let unique = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let nonce = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        std::env::temp_dir().join(format!("mona-media-{tag}-{unique}-{nonce}"))
    }

    /// 没有任何分集的作品节点会被清理，有分集的保留。
    #[tokio::test]
    async fn removes_only_empty_works() {
        let root = temp_root("orphans");
        std::fs::create_dir_all(&root).unwrap();
        let db = Database::init(root.join("t.db")).await.unwrap();
        let lib_id: i64 = sqlx::query_scalar(
            "INSERT INTO libraries (name,storage_type,path,scrape,created_at) VALUES ('t','webdav','/x',1,0) RETURNING id")
            .fetch_one(&db.pool).await.unwrap();

        let empty: i64 = sqlx::query_scalar(
            "INSERT INTO media_items (library_id,media_type,title,tmdb_id) VALUES (?1,'series','空作品',1) RETURNING id")
            .bind(lib_id).fetch_one(&db.pool).await.unwrap();
        let kept: i64 = sqlx::query_scalar(
            "INSERT INTO media_items (library_id,media_type,title,tmdb_id) VALUES (?1,'series','有分集',2) RETURNING id")
            .bind(lib_id).fetch_one(&db.pool).await.unwrap();
        sqlx::query(
            "INSERT INTO media_items (library_id,parent_id,media_type,title) VALUES (?1,?2,'episode','第 1 集')")
            .bind(lib_id).bind(kept).execute(&db.pool).await.unwrap();
        // 电影是扁平条目（没有子节点），不能被误删。
        sqlx::query(
            "INSERT INTO media_items (library_id,media_type,title) VALUES (?1,'movie','电影')")
            .bind(lib_id).execute(&db.pool).await.unwrap();
        // 只有空季的作品：季和作品都应被清掉。
        let stale: i64 = sqlx::query_scalar(
            "INSERT INTO media_items (library_id,media_type,title,tmdb_id) VALUES (?1,'anime','空季作品',3) RETURNING id")
            .bind(lib_id).fetch_one(&db.pool).await.unwrap();
        sqlx::query(
            "INSERT INTO media_items (library_id,parent_id,media_type,title,season_number) VALUES (?1,?2,'season','第 1 季',1)")
            .bind(lib_id).bind(stale).execute(&db.pool).await.unwrap();
        // 动画库里的剧场版：根节点挂着文件、没有子集，不能被当成空作品删掉。
        let film_id: i64 = sqlx::query_scalar(
            "INSERT INTO files (library_id,path,storage_type,size,format) VALUES (?1,'/x/movie.mp4','webdav',1,'mp4') RETURNING id")
            .bind(lib_id).fetch_one(&db.pool).await.unwrap();
        sqlx::query(
            "INSERT INTO media_items (library_id,file_id,media_type,title,tmdb_id) VALUES (?1,?2,'anime','剧场版',4)")
            .bind(lib_id).bind(film_id).execute(&db.pool).await.unwrap();

        let mut tx = db.pool.begin().await.unwrap();
        let removed = remove_empty_works(&mut tx, lib_id).await.unwrap();
        tx.commit().await.unwrap();
        assert_eq!(removed, 3);

        // 只断言集合内容，中文排序取决于 SQLite 的字节序。
        let mut remaining: Vec<String> =
            sqlx::query_scalar("SELECT title FROM media_items")
                .fetch_all(&db.pool)
                .await
                .unwrap();
        remaining.sort();
        let mut expected = vec![
            "电影".to_owned(),
            "有分集".to_owned(),
            "第 1 集".to_owned(),
            "剧场版".to_owned(),
        ];
        expected.sort();
        assert_eq!(remaining, expected);
        assert!(sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM media_items WHERE id = ?1")
            .bind(empty)
            .fetch_one(&db.pool)
            .await
            .unwrap()
            == 0);

        db.pool.close().await;
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn paged_queries_have_no_overlap_and_clamp_out_of_range_page() {
        let root = temp_root("paged");
        std::fs::create_dir_all(&root).unwrap();
        let db = Database::init(root.join("t.db")).await.unwrap();
        let lib_id: i64 = sqlx::query_scalar(
            "INSERT INTO libraries (name,storage_type,path,scrape,created_at) VALUES ('t','webdav','/x',1,0) RETURNING id")
            .fetch_one(&db.pool).await.unwrap();

        for i in 0..7 {
            sqlx::query(
                "INSERT INTO media_items (library_id,media_type,title,year) VALUES (?1,'movie',?2,2020)",
            )
            .bind(lib_id)
            .bind(format!("影片 {i}"))
            .execute(&db.pool)
            .await
            .unwrap();
        }

        let (p1, total1, _) = list_by_type_paged(&db.pool, MediaType::Movie, 0, 3).await.unwrap();
        let (p2, _, _) = list_by_type_paged(&db.pool, MediaType::Movie, 1, 3).await.unwrap();
        let (p3, _, _) = list_by_type_paged(&db.pool, MediaType::Movie, 2, 3).await.unwrap();
        assert_eq!(total1, 7);
        assert_eq!((p1.len(), p2.len(), p3.len()), (3, 3, 1));

        // 超范围页自动收敛到最后一页，并返回收敛后的页码 2。
        let (last, _, effective_page) =
            list_by_type_paged(&db.pool, MediaType::Movie, 99, 3).await.unwrap();
        assert_eq!(effective_page, 2);
        assert_eq!(last.len(), p3.len());
        assert_eq!(last[0].id, p3[0].id);

        // 所有页拼起来无重复、无遗漏。
        let mut all_ids: Vec<i64> = [p1, p2, p3]
            .into_iter()
            .flatten()
            .map(|item| item.id)
            .collect();
        let unique: std::collections::HashSet<i64> = all_ids.iter().copied().collect();
        assert_eq!(unique.len(), 7);
        all_ids.sort_unstable();

        // 搜索分页与普通搜索总数一致。
        let (s_items, s_total, _) = search_paged(&db.pool, "影片", 0, 4).await.unwrap();
        assert_eq!(s_total, 7);
        assert_eq!(s_items.len(), 4);

        // 最近观看：同一作品下看两集只算一条（按根 id 去重），分页计数准确。
        let root_id: i64 = sqlx::query_scalar(
            "INSERT INTO media_items (library_id,media_type,title) VALUES (?1,'series','某剧集') RETURNING id",
        )
        .bind(lib_id)
        .fetch_one(&db.pool)
        .await
        .unwrap();
        for (ep, ts) in [(1, 1002), (2, 1001)] {
            sqlx::query(
                "INSERT INTO media_items (library_id,parent_id,media_type,title,last_watched_at) VALUES (?1,?2,'episode',?3,?4)",
            )
            .bind(lib_id)
            .bind(root_id)
            .bind(format!("第 {ep} 集"))
            .bind(ts)
            .execute(&db.pool)
            .await
            .unwrap();
        }
        for (idx, name) in [(3, "录像 A"), (2, "录像 B"), (1, "录像 C")] {
            sqlx::query(
                "INSERT INTO media_items (library_id,media_type,title,last_watched_at) VALUES (?1,'video',?2,?3)",
            )
            .bind(lib_id)
            .bind(name)
            .bind(900 + idx)
            .execute(&db.pool)
            .await
            .unwrap();
        }
        // 去重后共 1（剧集根）+ 3（录像）= 4 条；两集合并为 1 条。
        let (r1, r_total, _) = recent_watched_paged(&db.pool, 0, 3).await.unwrap();
        assert_eq!(r_total, 4);
        assert_eq!(r1.len(), 3);
        assert_eq!(r1[0].media_item_id, root_id, "最新观看的是该剧集的第 1 集，应去重归属到作品根");
        assert!(r1.iter().any(|row| row.title.contains("第 1 集")));
        let (r2, _, _) = recent_watched_paged(&db.pool, 1, 3).await.unwrap();
        assert_eq!(r2.len(), 1);

        db.pool.close().await;
        let _ = std::fs::remove_dir_all(&root);
    }
}

/// 详情页的分集条目。
#[allow(dead_code)]
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct EpisodeRow {    pub id: i64,
    pub title: String,
    pub overview: Option<String>,
    pub season_number: Option<i64>,
    pub episode_number: Option<i64>,
    pub air_date: Option<String>,
    pub file_path: Option<String>,
    /// 同目录匹配到的外挂字幕路径。
    pub subtitle_path: Option<String>,
    pub duration: Option<i64>,
    pub size: Option<i64>,
    /// TMDB 远端截图路径（`/abc.jpg`），用于按需下载。
    pub poster_path: Option<String>,
    /// 已下载到本地的截图文件。选集区优先用它。
    pub still_path: Option<String>,
    pub storage_type: Option<StorageType>,
    pub library_path: Option<String>,
    pub webdav_username: Option<String>,
    pub webdav_password: Option<String>,
}

/// 取一个作品下的所有分集（按季、集排序）。
///
/// 剧集的层级是 `series → season → episode`，综艺是 `series → episode`，
/// 因此这里递归收集两层子节点。
pub async fn list_episodes(
    pool: &SqlitePool,
    parent_id: i64,
) -> Result<Vec<EpisodeRow>, sqlx::Error> {
    sqlx::query_as::<_, EpisodeRow>(
        r#"
        SELECT
            c.id,
            c.title,
            c.overview,
            COALESCE(c.season_number, s.season_number) AS season_number,
            c.episode_number,
            c.air_date,
            f.path AS file_path,
            f.subtitle_path,
            f.duration,
            f.size,
            c.poster_path,
            c.still_path,
            COALESCE(f.storage_type, l.storage_type) AS storage_type,
            l.path AS library_path,
            l.webdav_username,
            l.webdav_password
        FROM media_items c
        LEFT JOIN media_items s ON s.id = c.parent_id
        LEFT JOIN files f ON f.id = c.file_id
        LEFT JOIN libraries l ON l.id = c.library_id
        WHERE c.media_type = 'episode'
          AND (c.parent_id = ?1 OR s.parent_id = ?1)
        ORDER BY season_number, c.episode_number, c.id
        "#,
    )
    .bind(parent_id)
    .fetch_all(pool)
    .await
}


/// 作品下的子作品（动画库里的剧场版/番外）：在动画详情页按分类以卡片展示。
#[allow(dead_code)]
#[derive(Debug, Clone, Default, FromRow)]
pub struct SubWorkRow {
    pub id: i64,
    pub title: String,
    pub year: Option<i64>,
    pub poster_path: Option<String>,
    pub poster_thumb_path: Option<String>,
    pub tmdb_id: Option<i64>,
    pub tmdb_kind: Option<String>,
    /// 自身是否是动画（TMDB 类型含 Animation）；真人版为 false。
    pub animation: Option<bool>,
    pub media_type: MediaType,
    pub rating: Option<f64>,
    pub rating_source: Option<String>,
    pub rating_status: Option<String>,
    pub bangumi_id: Option<i64>,
}

/// 某个作品下挂的子作品（剧场版、番外等独立条目）。
pub async fn list_subworks(
    pool: &SqlitePool,
    parent_id: i64,
) -> Result<Vec<SubWorkRow>, sqlx::Error> {
    sqlx::query_as::<_, SubWorkRow>(
        r#"
        SELECT id, title, year, poster_path, poster_thumb_path,
               tmdb_id, tmdb_kind, animation, media_type,
               rating, rating_source, rating_status, bangumi_id
        FROM media_items
        WHERE parent_id = ?1 AND media_type NOT IN ('season', 'episode')
        ORDER BY year IS NULL, year, title
        "#,
    )
    .bind(parent_id)
    .fetch_all(pool)
    .await
}

/// 季行的全部展示数据（每季独立的海报、背景图、简介、评分与演职员状态）。
#[allow(dead_code)]
#[derive(Debug, Clone, Default, FromRow)]
pub struct SeasonRow {
    pub id: i64,
    pub season_number: Option<i64>,
    pub title: String,
    pub season_name: Option<String>,
    pub overview: Option<String>,
    pub year: Option<i64>,
    pub poster_path: Option<String>,
    pub poster_thumb_path: Option<String>,
    pub backdrop_path: Option<String>,
    pub rating: Option<f64>,
    pub rating_source: Option<String>,
    pub rating_status: Option<String>,
    pub bangumi_id: Option<i64>,
    pub credits_status: Option<String>,
    pub season_synced: i64,
}

const SEASON_SELECT: &str = r#"
    SELECT id, season_number, title, season_name, overview, year,
           poster_path, poster_thumb_path, backdrop_path,
           rating, rating_source, rating_status, bangumi_id,
           credits_status, season_synced
    FROM media_items
"#;

/// 一个作品下的所有季行。
pub async fn list_seasons(
    pool: &SqlitePool,
    parent_id: i64,
) -> Result<Vec<SeasonRow>, sqlx::Error> {
    let sql = format!(
        "{SEASON_SELECT} WHERE parent_id = ?1 AND media_type = 'season' ORDER BY season_number"
    );
    sqlx::query_as::<_, SeasonRow>(&sql)
        .bind(parent_id)
        .fetch_all(pool)
        .await
}

/// 按 id 读一个季行。
#[allow(dead_code)]
pub async fn get_season(pool: &SqlitePool, id: i64) -> Result<Option<SeasonRow>, sqlx::Error> {
    let sql = format!("{SEASON_SELECT} WHERE id = ?1 AND media_type = 'season'");
    sqlx::query_as::<_, SeasonRow>(&sql)
        .bind(id)
        .fetch_optional(pool)
        .await
}

/// 写入季行同步来的元数据与图片路径。
pub struct SeasonMetaUpdate<'a> {
    pub season_name: Option<&'a str>,
    pub overview: Option<&'a str>,
    pub year: Option<i64>,
    pub poster_path: Option<&'a str>,
    pub poster_thumb_path: Option<&'a str>,
    pub backdrop_path: Option<&'a str>,
}

pub async fn update_season_meta(
    pool: &SqlitePool,
    season_id: i64,
    meta: &SeasonMetaUpdate<'_>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        r#"
        UPDATE media_items SET
            season_name = COALESCE(?2, season_name),
            overview = COALESCE(?3, overview),
            year = COALESCE(?4, year),
            poster_path = COALESCE(?5, poster_path),
            poster_thumb_path = COALESCE(?6, poster_thumb_path),
            backdrop_path = COALESCE(?7, backdrop_path)
        WHERE id = ?1 AND media_type = 'season'
        "#,
    )
    .bind(season_id)
    .bind(meta.season_name)
    .bind(meta.overview)
    .bind(meta.year)
    .bind(meta.poster_path)
    .bind(meta.poster_thumb_path)
    .bind(meta.backdrop_path)
    .execute(pool)
    .await?;
    Ok(())
}

/// 季行同步状态：0 未同步 / 1 已同步 / 2 失败可重试。
pub async fn set_season_synced(
    pool: &SqlitePool,
    season_id: i64,
    state: i64,
) -> Result<(), sqlx::Error> {
    sqlx::query("UPDATE media_items SET season_synced = ?2 WHERE id = ?1")
        .bind(season_id)
        .bind(state)
        .execute(pool)
        .await?;
    Ok(())
}

/// 按文件查它所在作品（剧集/动画）的根节点 id；直接挂文件的条目（电影/未识别）
/// 返回自身；未入库或没有作品根时返回 None。
pub async fn series_root_for_file(
    conn: &mut sqlx::SqliteConnection,
    file_id: i64,
) -> Result<Option<i64>, sqlx::Error> {
    sqlx::query_scalar(
        r#"
        SELECT COALESCE(s.parent_id, e.parent_id, e.id)
        FROM media_items e
        LEFT JOIN media_items s ON s.id = e.parent_id
        WHERE e.file_id = ?1
        LIMIT 1
        "#,
    )
    .bind(file_id)
    .fetch_optional(&mut *conn)
    .await
    .map(Option::flatten)
}
