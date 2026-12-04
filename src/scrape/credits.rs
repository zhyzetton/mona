//! 演职员表抓取：TMDB 演员表。
//!
//! 打开详情页时抓一次并缓存进库（见 `repository::credits`），扫描阶段
//! 不请求——每部作品少一次网络往返，整库扫描明显更快。
//!
//! 只取主要角色：详情页是浏览用的，按 `MAX_CREDITS` 截断即可。

use crate::scrape::tmdb::{Actor as TmdbActor, TmdbClient, TmdbError, TmdbKind};

/// 每部作品最多存多少个演职员。只要主要角色，不导全表。
pub const MAX_CREDITS: usize = 10;

/// 图片下载并发度。实测 TMDB 的图片 CDN 在 4 路时稳定，
/// 再高就开始掉图（20 张并发会掉 2 张），而 4 路已能把
/// 10 张串行的 3.3s 压到 1s 左右。
pub const CONCURRENCY: usize = 4;

/// 按固定并发度执行一批 future，保持输入顺序返回结果。
///
/// tokio 的 `JoinSet` 是乱序完成的，这里把结果按索引放回原位——
/// 演员表的顺序就是「主角在前」，乱序会让最重要的人排到末尾。
pub async fn concurrent_map<F, T>(futures: impl Iterator<Item = F>, limit: usize) -> Vec<T>
where
    F: std::future::Future<Output = T> + Send + 'static,
    T: Send + 'static,
{
    let mut iter = futures.enumerate();
    let mut set = tokio::task::JoinSet::new();
    let mut results: Vec<(usize, T)> = Vec::new();
    let mut in_flight = 0usize;

    loop {
        while in_flight < limit {
            match iter.next() {
                Some((index, future)) => {
                    in_flight += 1;
                    set.spawn(async move { (index, future.await) });
                }
                None => break,
            }
        }

        if in_flight == 0 {
            break;
        }

        match set.join_next().await {
            Some(Ok(result)) => {
                in_flight -= 1;
                results.push(result);
            }
            // 单个下载任务 panic 不该拖垮整个列表，跳过继续。
            Some(Err(_)) => in_flight -= 1,
            None => break,
        }
    }

    results.sort_by_key(|(index, _)| *index);
    results.into_iter().map(|(_, value)| value).collect()
}

/// 一条演职员记录：某个人在这个作品里演了/配了谁。
#[derive(Debug, Clone, Default)]
pub struct CreditEntry {
    /// 数据源里的 person id。
    pub person_id: i64,
    /// 数据源标识，目前只有 `"tmdb"`。
    pub source: &'static str,
    pub name: String,
    pub character: Option<String>,
    /// 远端头像地址（`tmdb:` 前缀 + 相对路径）。详情页据此下载。
    pub image_url: Option<String>,
    pub sort_order: i64,
}

/// 抓取一个作品的演职员表（只取文本，不下载图片）。
///
/// 图片刻意不在这里下载：头像地址先记进 `persons.image_url`，
/// 等用户真正打开某部作品的详情页时再补图。
pub async fn fetch_credits(
    client: &TmdbClient,
    kind: TmdbKind,
    tmdb_id: i64,
) -> Result<Vec<CreditEntry>, String> {
    let actors = client.credits(kind, tmdb_id).await.map_err(|err| match err {
        TmdbError::MissingToken => "未配置 TMDB 令牌".to_owned(),
        other => other.to_string(),
    })?;
    Ok(tmdb_entries(actors))
}

/// TMDB 的演员表转成入库记录（按 `order` 截断，TMDB 已按重要性排序）。
fn tmdb_entries(actors: Vec<TmdbActor>) -> Vec<CreditEntry> {
    actors
        .into_iter()
        .take(MAX_CREDITS)
        .enumerate()
        .map(|(order, actor)| CreditEntry {
            person_id: actor.id,
            source: "tmdb",
            name: actor.name,
            character: actor.character,
            // 头像存远端地址，详情页再下载。
            image_url: actor.profile_path.map(|path| format!("tmdb:{path}")),
            sort_order: order as i64,
        })
        .collect()
}

/// 下载一个人物头像到本地，返回本地路径。
///
/// 只有详情页会调用。`image_url` 带 `tmdb:` 前缀（TMDB 图片相对路径，
/// 需要拼接尺寸）。
pub async fn download_person_avatar(
    tmdb: Option<&TmdbClient>,
    image_dir: &std::path::Path,
    source: &str,
    person_id: i64,
    name: &str,
    image_url: &str,
) -> Option<String> {
    let target = image_dir.join(format!("{source}-person-{person_id}.jpg"));
    if target.is_file() {
        return Some(target.to_string_lossy().into_owned());
    }

    let remote = image_url.strip_prefix("tmdb:")?;
    let client = tmdb?;
    // 先下到临时文件，再居中裁成正方形：圆形头像需要图片本身是正方形，
    // 否则竖版肖像在 Cover 放大会把圆角画到可见区域之外，只剩上半圆。
    let raw_target = image_dir.join(format!("{source}-person-{person_id}.orig"));
    match client.download_image(remote, "w185", &raw_target).await {
        Ok(()) => {
            if crop_to_square(&raw_target, &target).is_ok() {
                let _ = std::fs::remove_file(&raw_target);
                Some(target.to_string_lossy().into_owned())
            } else {
                // 裁剪失败就退回原图，至少还有头像可看。
                let _ = std::fs::rename(&raw_target, &target);
                Some(target.to_string_lossy().into_owned())
            }
        }
        Err(err) => {
            println!("[头像失败] {name}: {err}");
            None
        }
    }
}

/// 居中裁成正方形并写回目标文件。
fn crop_to_square(source: &std::path::Path, target: &std::path::Path) -> Result<(), String> {
    let image = image::open(source).map_err(|err| format!("读取头像失败: {err}"))?;
    let (width, height) = (image.width(), image.height());
    let side = width.min(height);
    let x = (width - side) / 2;
    let y = (height - side) / 2;
    image
        .crop_imm(x, y, side, side)
        .save(target)
        .map_err(|err| format!("保存裁剪头像失败: {err}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn actor(id: i64, name: &str) -> TmdbActor {
        TmdbActor {
            id,
            name: name.to_owned(),
            character: Some(format!("角色{id}")),
            profile_path: Some(format!("/p{id}.jpg")),
        }
    }

    #[test]
    fn truncates_to_max_credits_and_prefixes_image() {
        let actors: Vec<TmdbActor> = (0..25).map(|i| actor(i, &format!("演员{i}"))).collect();
        let entries = tmdb_entries(actors);
        assert_eq!(entries.len(), MAX_CREDITS);
        assert_eq!(entries[0].image_url.as_deref(), Some("tmdb:/p0.jpg"));
        assert_eq!(entries[0].sort_order, 0);
        assert!(entries.iter().all(|entry| entry.source == "tmdb"));
    }

    #[test]
    fn missing_profile_path_yields_no_image_url() {
        let entries = tmdb_entries(vec![TmdbActor {
            id: 1,
            name: "某人".to_owned(),
            character: None,
            profile_path: None,
        }]);
        assert_eq!(entries.len(), 1);
        assert!(entries[0].image_url.is_none());
    }
}