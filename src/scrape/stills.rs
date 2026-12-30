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

/// 本地截图文件名：`still-{item_id}-{remote哈希}.jpg`。
///
/// 文件名必须包含远端路径哈希：重排季集时分集行 id 不变但 `poster_path`（远端剧照）
/// 换成了别的图，若只按行 id 命名并「存在即跳过」，就会一直显示旧集的截图。
fn still_file_name(item_id: i64, remote_path: &str) -> String {
    // FNV-1a 64 位：实现简单且跨版本稳定。
    let mut hash: u64 = 0xcbf29ce484222325;
    for byte in remote_path.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("still-{item_id}-{hash:016x}.jpg")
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
                // 文件名用分集 id + 远端路径哈希，换图后不会命中旧文件缓存。
                let target = image_dir.join(still_file_name(job.item_id, &job.remote_path));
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

/// 同步一季的剧照：补齐远端路径并按需下载，返回各分集最新本地路径。
///
/// 兼容两类文件命名：
/// - `S02E03` 这类精确季集；
/// - 全剧连续编号（第 2 季里是「第 202 集」），TMDB 第二季却是 1..64。
/// 后一种按「季内第几个文件」对齐，否则第二季起永远没有剧照。
pub async fn sync_season(
    pool: &SqlitePool,
    client: &TmdbClient,
    image_dir: PathBuf,
    series_id: i64,
    tv_id: i64,
    season: i64,
) -> Result<Vec<(i64, Option<String>)>, sqlx::Error> {
    let local: Vec<(i64, Option<i64>, Option<String>, Option<String>)> = sqlx::query_as(
        r#"
        SELECT e.id, e.episode_number, e.poster_path, e.still_path
        FROM media_items e
        LEFT JOIN media_items s ON s.id = e.parent_id
        WHERE e.media_type = 'episode'
          AND (e.parent_id = ?1 OR s.parent_id = ?1)
          AND COALESCE(e.season_number, s.season_number, 0) = ?2
        ORDER BY e.episode_number, e.id
        "#,
    )
    .bind(series_id)
    .bind(season)
    .fetch_all(pool)
    .await?;

    let missing_remote = local
        .iter()
        .any(|(_, _, poster, _)| poster.as_deref().map_or(true, |path| path.trim().is_empty()));

    let mut rows: Vec<(i64, Option<String>, Option<String>)> = local
        .into_iter()
        .map(|(id, _, poster, still)| (id, poster, still))
        .collect();

    if missing_remote {
        // 远端信息缺失才请求 TMDB，避免每次打开详情页都多打一枪。
        if let Ok(remote) = client.season_episodes(tv_id, season).await {
            let mut by_number: std::collections::HashMap<i64, &crate::scrape::tmdb::EpisodeInfo> =
                std::collections::HashMap::new();
            for episode in &remote {
                by_number.insert(episode.episode, episode);
            }
            for (index, (id, poster, _)) in rows.iter_mut().enumerate() {
                if poster.as_deref().map_or(false, |path| !path.trim().is_empty()) {
                    continue;
                }
                // 精确集号优先；全剧连续编号对不上时按季内顺序取。
                let episode = by_number
                    .get(&(index as i64 + 1))
                    .copied()
                    .or_else(|| remote.get(index));
                if let Some(still) = episode.and_then(|episode| episode.still_path.clone()) {
                    if sqlx::query("UPDATE media_items SET poster_path = ?2 WHERE id = ?1")
                        .bind(*id)
                        .bind(&still)
                        .execute(pool)
                        .await
                        .is_ok()
                    {
                        *poster = Some(still);
                    }
                }
            }
        }
    }

    let pending: Vec<PendingStill> = rows
        .iter()
        .filter_map(|(id, poster, still)| {
            let remote = poster.as_deref().filter(|path| !path.trim().is_empty())?;
            let expected = image_dir.join(still_file_name(*id, remote));
            // 只有本地 still_path 正好对应当前远端路径的缓存文件才算已缓存；
            // 旧版 `still-{id}.jpg` 或指向其它截图的文件一律重新下载。
            let cached_matches = still.as_deref().map(std::path::Path::new)
                == Some(expected.as_path())
                && expected.is_file();
            (!cached_matches).then(|| PendingStill {
                item_id: *id,
                remote_path: remote.to_owned(),
            })
        })
        .collect();

    if !pending.is_empty() {
        download_pending(pool, client, image_dir, pending).await;
    }

    let mut updated = Vec::with_capacity(rows.len());
    for (id, _, _) in rows {
        let still: Option<String> =
            sqlx::query_scalar("SELECT still_path FROM media_items WHERE id = ?1")
                .bind(id)
                .fetch_optional(pool)
                .await?
                .flatten();
        updated.push((id, still));
    }
    Ok(updated)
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

    #[test]
    fn still_file_name_tracks_remote_path() {
        let a = still_file_name(13999, "/2y4ZFDuC5T6fr1PSX6aKDz1LVaV.jpg");
        let b = still_file_name(13999, "/8zlH7n9zwJ1UtdPTHUK9SREAarg.jpg");
        assert_ne!(a, b, "同一分集行换了远端截图时必须换文件名");
        assert_eq!(a, still_file_name(13999, "/2y4ZFDuC5T6fr1PSX6aKDz1LVaV.jpg"));
        assert_ne!(a, "still-13999.jpg", "旧文件名不能再被当成有效缓存命中");
    }
}
