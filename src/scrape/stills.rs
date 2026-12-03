//! 分集截图（TMDB 的 still）下载。
//!
//! 分集的 `media_items.poster_path` 早就存了 TMDB 给的截图路径（如
//! `/1Xg4Z...jpg`），但那是远端路径，gpui 的 `img()` 读不了。
//! 选集区要显示横向缩略图，必须先把图下载到本地，路径记在 `still_path`。
//!
//! 下载时机：只在打开详情页时补当前这一季缺的图。
//!
//! 刻意不在扫描或启动时预下载——扫描本来就要处理上千个文件，
//! 再叠上几千张截图会把扫描拖得很慢。按需下载的代价只是第一次
//! 进某部剧要看一两秒，代价可以接受；下过的会记在 `still_path`，
//! 下次进来直接读本地文件，不重复请求。

use std::path::PathBuf;

use sqlx::SqlitePool;

use crate::scrape::tmdb::TmdbClient;

/// 截图下载的并发度。和演职员头像一致：4 路稳定，再高会掉图。
const CONCURRENCY: usize = 4;

/// 下载尺寸。选集卡片约 208x117 逻辑像素，2 倍屏下 w300 足够清晰。
const STILL_SIZE: &str = "w300";

/// 一条待下载的截图。
#[derive(Debug, Clone)]
pub struct PendingStill {
    /// `media_items.id`（分集行）。
    pub item_id: i64,
    /// TMDB 远端路径。
    pub remote_path: String,
}

/// 找出某一季里「有远端截图但还没下载」的分集。
pub async fn pending_for_series(
    pool: &SqlitePool,
    series_id: i64,
    season: Option<i64>,
) -> Result<Vec<PendingStill>, sqlx::Error> {
    let rows: Vec<(i64, String)> = match season {
        Some(season) => {
            sqlx::query_as(
                r#"
                SELECT c.id, c.poster_path
                FROM media_items c
                LEFT JOIN media_items s ON s.id = c.parent_id
                WHERE c.media_type = 'episode'
                  AND (c.parent_id = ?1 OR s.parent_id = ?1)
                  AND COALESCE(c.season_number, s.season_number) = ?2
                  AND c.poster_path IS NOT NULL AND c.poster_path <> ''
                  AND (c.still_path IS NULL OR c.still_path = '')
                "#,
            )
            .bind(series_id)
            .bind(season)
            .fetch_all(pool)
            .await?
        }
        None => {
            sqlx::query_as(
                r#"
                SELECT c.id, c.poster_path
                FROM media_items c
                LEFT JOIN media_items s ON s.id = c.parent_id
                WHERE c.media_type = 'episode'
                  AND (c.parent_id = ?1 OR s.parent_id = ?1)
                  AND c.poster_path IS NOT NULL AND c.poster_path <> ''
                  AND (c.still_path IS NULL OR c.still_path = '')
                "#,
            )
            .bind(series_id)
            .fetch_all(pool)
            .await?
        }
    };

    Ok(rows
        .into_iter()
        .map(|(item_id, remote_path)| PendingStill { item_id, remote_path })
        .collect())
}

/// 下载一批截图并回写 `still_path`。返回成功数量。
///
/// 失败不报错：只是这一集没图，选集卡片退回纯文字样式。
pub async fn download_pending(
    pool: &SqlitePool,
    client: &TmdbClient,
    image_dir: PathBuf,
    pending: Vec<PendingStill>,
) -> usize {
    if pending.is_empty() {
        return 0;
    }

    let mut done = 0usize;
    let mut queue = pending.into_iter();
    let mut set = tokio::task::JoinSet::new();
    let mut in_flight = 0usize;

    loop {
        while in_flight < CONCURRENCY {
            let Some(job) = queue.next() else { break };
            let client = client.clone();
            let image_dir = image_dir.clone();
            in_flight += 1;
            set.spawn(async move {
                // 文件名用分集 id，稳定且不会因为标题里的特殊字符出问题。
                let target = image_dir.join(format!("still-{}.jpg", job.item_id));
                if target.is_file() {
                    return Some((job.item_id, target));
                }
                match client
                    .download_image(&job.remote_path, STILL_SIZE, &target)
                    .await
                {
                    Ok(()) => Some((job.item_id, target)),
                    Err(err) => {
                        println!("[截图失败] item={} {err}", job.item_id);
                        None
                    }
                }
            });
        }

        if in_flight == 0 {
            break;
        }

        match set.join_next().await {
            Some(Ok(Some((item_id, path)))) => {
                in_flight -= 1;
                let path = path.to_string_lossy().into_owned();
                if sqlx::query("UPDATE media_items SET still_path = ?2 WHERE id = ?1")
                    .bind(item_id)
                    .bind(&path)
                    .execute(pool)
                    .await
                    .is_ok()
                {
                    done += 1;
                }
            }
            Some(_) => in_flight -= 1,
            None => break,
        }
    }

    done
}

/// 检查图片缓存目录里是否还有这个文件（缓存可能被系统清理）。
pub fn is_cached(path: &str) -> bool {
    !path.trim().is_empty() && std::path::Path::new(path).is_file()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blank_path_is_not_cached() {
        assert!(!is_cached(""));
        assert!(!is_cached("   "));
        assert!(!is_cached("C:/definitely/not/here.jpg"));
    }
}
