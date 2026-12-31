//! 按季同步：多季作品的每一季独立获取季名/简介/海报/背景图、评分与演职员。
//!
//! 之前评分与演职员只挂在作品根节点上，切到第二季看到的还是第一季的数据。
//! 现在每个季行（`media_type = 'season'`）都有自己的：
//! - 元数据与图片（TMDB 的季详情；背景图取该季第一集的剧照）；
//! - 评分与演职员：动画走 Bangumi（用根条目沿「续集/前传」关系链按开播年份对应季），
//!   其余走 TMDB 季接口。
//!
//! 仅在用户打开详情页时按需同步一次，结果写入季行（`season_synced = 1`），
//! 之后直接读库。失败标记 `season_synced = 2`，下次进页面重试。

use sqlx::SqlitePool;

use crate::db;
use crate::repository::settings::ScrapeSettings;
use crate::scrape::bangumi::BangumiClient;
use crate::scrape::credits;
use crate::scrape::rating::{self, RatingOutcome, RatingSource};
use crate::scrape::tmdb::TmdbClient;
use crate::scan::thumbnail;

/// 季同步状态（`media_items.season_synced`）。
pub const SYNCED_OK: i64 = 1;
pub const SYNCED_ERROR: i64 = 2;

/// 同步一季所需的上下文。
pub struct SeasonInput {
    /// 季行的 `media_items.id`。
    pub season_id: i64,
    pub season_number: i64,
    /// 元数据主源是否为 Bangumi（决定是否去 Bangumi 拉评分、简介、季海报与演员/声优）。
    pub bangumi_primary: bool,
    /// 作品根节点 `media_items.id`（缓存的 bangumi_id 写回这里）。
    pub parent_id: i64,
    /// 作品根节点的 TMDB tv id（截图与横幅背景图用）。
    pub tv_id: Option<i64>,
    /// 作品根节点的标题（中文）与原名，用于解析 Bangumi 根条目。
    pub parent_title: String,
    pub parent_original: Option<String>,
    pub parent_year: Option<i64>,
    /// 作品根节点已缓存的 Bangumi 条目 id。
    pub root_bangumi_id: Option<i64>,
}

/// 同步一季的元数据、图片、评分与演职员。
///
/// - `is_anime`：评分/演职员走 Bangumi（关系链按年份匹配）；否则走 TMDB 季接口。
/// - 未配置 TMDB 令牌时跳过元数据与图片，动画仍可用 Bangumi 同步评分与演职员。
pub async fn sync_season(
    pool: &SqlitePool,
    settings: &ScrapeSettings,
    input: &SeasonInput,
    image_dir: &std::path::Path,
) -> Result<(), String> {
    // 非 Bangumi 主源的季元数据、评分与演职员依赖 TMDB；未配置令牌时留待重试。
    if input.season_number > 0 && !input.bangumi_primary && !settings.is_enabled() {
        return finish_with_error(
            pool,
            input.season_id,
            "未配置 TMDB API 令牌".to_owned(),
        )
        .await;
    }
    let tmdb_enabled = settings.is_enabled();
    let tmdb = tmdb_enabled.then(|| {
        TmdbClient::new(&settings.token, settings.proxy.as_deref(), &settings.language)
    });

    // ---- 1. TMDB 季详情：提供背景横幅图（第一集剧照）与首播年份参照 ----
    let mut season_year: Option<i64> = None;
    let mut season_name: Option<String> = None;
    let mut tmdb_poster: Option<String> = None;
    let mut meta_error: Option<String> = None;
    if input.season_number > 0 {
        if let (Some(client), Some(tv_id)) = (tmdb.as_ref(), input.tv_id) {
            match client.season_detail(tv_id, input.season_number).await {
                Ok(detail) => {
                    season_year = detail.year;
                    season_name = detail
                        .name
                        .clone()
                        .filter(|name| !is_generic_season_name(name));
                    let backdrop_path = match detail
                        .episodes
                        .iter()
                        .find_map(|episode| episode.still_path.as_deref())
                    {
                        Some(remote) => {
                            download_season_image(
                                client,
                                remote,
                                "w1280",
                                image_dir,
                                &format!("season-{}-backdrop.jpg", input.season_id),
                                false,
                            )
                            .await
                            .0
                        }
                        None => None,
                    };
                    if !input.bangumi_primary {
                        let (poster_path, poster_thumb) = match detail.poster_path.as_deref() {
                            Some(remote) => {
                                download_season_image(
                                    client,
                                    remote,
                                    "w500",
                                    image_dir,
                                    &format!("season-{}-poster.jpg", input.season_id),
                                    true,
                                )
                                .await
                            }
                            None => (None, None),
                        };
                        let meta = crate::repository::media::SeasonMetaUpdate {
                            season_name: season_name.as_deref(),
                            overview: detail.overview.as_deref(),
                            year: season_year,
                            poster_path: poster_path.as_deref(),
                            poster_thumb_path: poster_thumb.as_deref(),
                            backdrop_path: backdrop_path.as_deref(),
                        };
                        crate::repository::media::update_season_meta(pool, input.season_id, &meta)
                            .await
                            .map_err(|err| format!("写入季信息失败: {err}"))?;

                        let outcome = RatingOutcome {
                            rating: detail.rating,
                            source: Some(RatingSource::Tmdb),
                            bangumi_id: None,
                        };
                        rating::store(pool, input.season_id, &outcome)
                            .await
                            .map_err(|err| format!("写入季评分失败: {err}"))?;
                    } else {
                        tmdb_poster = detail.poster_path.clone();
                        if let Some(backdrop) = backdrop_path.as_deref() {
                            let meta = crate::repository::media::SeasonMetaUpdate {
                                season_name: None,
                                overview: None,
                                year: None,
                                poster_path: None,
                                poster_thumb_path: None,
                                backdrop_path: Some(backdrop),
                            };
                            crate::repository::media::update_season_meta(pool, input.season_id, &meta)
                                .await
                                .map_err(|err| format!("写入季背景图失败: {err}"))?;
                        }
                    }
                }
                Err(err) => {
                    if !input.bangumi_primary {
                        meta_error = Some(err.to_string());
                    }
                }
            }
        }
    }

    // ---- 2. 评分与演职员：Bangumi 主源走 Bangumi（关系链匹配季）；否则走 TMDB 季接口 ----
    let current_status = crate::repository::credits::status(pool, input.season_id)
        .await
        .unwrap_or(crate::repository::credits::CreditsStatus::Missing);
    let need_credits = matches!(
        current_status,
        crate::repository::credits::CreditsStatus::Missing
            | crate::repository::credits::CreditsStatus::Error
    );
    if input.season_number > 0 {
        if input.bangumi_primary {
            let client = BangumiClient::new(settings.proxy.as_deref());
            let titles: Vec<&str> = std::iter::once(input.parent_title.as_str())
                .chain(input.parent_original.as_deref())
                .filter(|title| !title.trim().is_empty())
                .collect();
            let subject = resolve_season_subject(
                pool,
                &client,
                input,
                &titles,
                season_name.as_deref(),
                season_year,
            )
            .await?;
            match subject {
                Some(subject) => {
                    download_bangumi_season_poster(pool, &client, &subject, input.season_id, image_dir, tmdb.as_ref(), tmdb_poster.as_deref()).await;
                    if input.root_bangumi_id.is_none() {
                        if let Some(root) = resolve_root(&client, input, &titles).await.ok().flatten() {
                            let _ = rating::store_bangumi_id(pool, input.parent_id, root.id).await;
                        }
                    }
                    let outcome = RatingOutcome {
                        rating: subject.score,
                        source: Some(RatingSource::Bangumi),
                        bangumi_id: Some(subject.id),
                    };
                    rating::store(pool, input.season_id, &outcome)
                        .await
                        .map_err(|err| format!("写入季评分失败: {err}"))?;
                    let _ = crate::repository::media::set_season_bangumi_id(
                        pool, input.season_id, subject.id,
                    ).await;

                    if need_credits {
                        match credits::fetch_bangumi_credits_for_subject(&client, subject.id).await {
                            Ok(entries) => {
                                let status = if entries.is_empty() {
                                    crate::repository::credits::CreditsStatus::Empty
                                } else {
                                    crate::repository::credits::CreditsStatus::Ok
                                };
                                crate::repository::credits::replace(
                                    pool,
                                    input.season_id,
                                    &entries,
                                    status,
                                )
                                .await
                                .map_err(|err| format!("写入季演职员失败: {err}"))?;
                            }
                            Err(message) => {
                                let _ = crate::repository::credits::set_status(
                                    pool,
                                    input.season_id,
                                    crate::repository::credits::CreditsStatus::Error,
                                )
                                .await;
                                return finish_with_error(pool, input.season_id, message).await;
                            }
                        }
                    }
                    // 同步该季分集的中文标题与简介（只改文本，不动 TMDB 截图）。
                    if let Ok(episodes) = client.episodes(subject.id).await {
                        apply_bangumi_episode_texts(pool, input.parent_id, input.season_number, &episodes)
                            .await;
                    }
                }
                None => {
                    fallback_tmdb_season(pool, input, tmdb.as_ref(), need_credits).await;
                }
            }
        } else if tmdb_enabled {
            if let (Some(client), Some(tv_id)) = (tmdb.as_ref(), input.tv_id) {
                if need_credits {
                    match credits::fetch_season_credits(client, tv_id, input.season_number).await {
                        Ok(entries) => {
                            let status = if entries.is_empty() {
                                crate::repository::credits::CreditsStatus::Empty
                            } else {
                                crate::repository::credits::CreditsStatus::Ok
                            };
                            crate::repository::credits::replace(pool, input.season_id, &entries, status)
                                .await
                                .map_err(|err| format!("写入季演职员失败: {err}"))?;
                        }
                        Err(message) => {
                            let _ = crate::repository::credits::set_status(
                                pool,
                                input.season_id,
                                crate::repository::credits::CreditsStatus::Error,
                            )
                            .await;
                            return finish_with_error(pool, input.season_id, message).await;
                        }
                    }
                }
            }
        }
    }

    if let Some(message) = meta_error {
        return finish_with_error(pool, input.season_id, message).await;
    }

    crate::repository::media::set_season_synced(pool, input.season_id, SYNCED_OK)
        .await
        .map_err(|err| format!("写入季同步状态失败: {err}"))?;
    Ok(())
}

async fn download_bangumi_season_poster(
    pool: &SqlitePool,
    client: &BangumiClient,
    info: &crate::scrape::bangumi::BangumiSubjectInfo,
    season_id: i64,
    image_dir: &std::path::Path,
    tmdb: Option<&TmdbClient>,
    tmdb_poster_remote: Option<&str>,
) {
    let mut local_poster: Option<String> = None;
    let mut thumb: Option<String> = None;
    if let Some(url) = info.image_url.as_deref() {
        let target = image_dir.join(format!("season-{season_id}-poster.jpg"));
        let ok = if target.is_file() {
            true
        } else {
            client.download_image(url, &target).await.is_ok()
        };
        if ok {
            let path = target.to_string_lossy().into_owned();
            thumb = thumbnail::ensure_thumbnail(&path, &db::thumbnails_dir());
            local_poster = Some(path);
        }
    }
    if local_poster.is_none() {
        if let (Some(client), Some(remote)) = (tmdb, tmdb_poster_remote) {
            let pair = download_season_image(
                client,
                remote,
                "w500",
                image_dir,
                &format!("season-{season_id}-tmdb-poster.jpg"),
                true,
            )
            .await;
            local_poster = pair.0;
            thumb = pair.1;
        }
    }
    let season_title = bangumi_season_title(info);
    let meta = crate::repository::media::SeasonMetaUpdate {
        season_name: Some(&season_title),
        overview: info.summary.as_deref(),
        year: info.year,
        poster_path: local_poster.as_deref(),
        poster_thumb_path: thumb.as_deref(),
        backdrop_path: None,
    };
    let _ = crate::repository::media::update_season_meta(pool, season_id, &meta).await;
}

fn bangumi_season_title(info: &crate::scrape::bangumi::BangumiSubjectInfo) -> String {
    let name = info
        .name_cn
        .as_deref()
        .filter(|name| !name.trim().is_empty())
        .unwrap_or(info.name.as_str())
        .trim();
    name.to_owned()
}

async fn apply_bangumi_episode_texts(
    pool: &SqlitePool,
    parent_id: i64,
    season_number: i64,
    episodes: &[crate::scrape::bangumi::BangumiEpisode],
) {
    if episodes.is_empty() {
        return;
    }
    let rows: Vec<(i64, Option<i64>)> = match sqlx::query_as(
        r#"
        SELECT e.id, e.episode_number
        FROM media_items e
        LEFT JOIN media_items s ON s.id = e.parent_id
        WHERE e.media_type = 'episode'
          AND (e.parent_id = ?1 OR s.parent_id = ?1)
          AND COALESCE(e.season_number, s.season_number, 0) = ?2
        ORDER BY e.episode_number, e.id
        "#,
    )
    .bind(parent_id)
    .bind(season_number)
    .fetch_all(pool)
    .await
    {
        Ok(rows) => rows,
        Err(_) => return,
    };
    for (index, (id, ep_num)) in rows.iter().enumerate() {
        let matched = ep_num
            .and_then(|num| {
                episodes
                    .iter()
                    .find(|ep| (ep.sort - num as f64).abs() < 0.01)
            })
            .or_else(|| episodes.get(index));
        let Some(ep) = matched else { continue };
        let title = ep
            .name_cn
            .clone()
            .or_else(|| (!ep.name.trim().is_empty()).then(|| ep.name.clone()));
        if let Some(title) = title {
            let _ = sqlx::query(
                "UPDATE media_items SET title = ?2, overview = COALESCE(?3, overview) WHERE id = ?1",
            )
            .bind(id)
            .bind(title)
            .bind(ep.desc.as_deref())
            .execute(pool)
            .await;
        }
    }
}

async fn fallback_tmdb_season(
    pool: &SqlitePool,
    input: &SeasonInput,
    tmdb: Option<&TmdbClient>,
    need_credits: bool,
) {
    let Some(client) = tmdb.filter(|_| input.tv_id.is_some()) else {
        return;
    };
    let tv_id = input.tv_id.unwrap_or_default();
    let fallback = client
        .season_detail(tv_id, input.season_number)
        .await
        .ok()
        .and_then(|detail| detail.rating);
    let outcome = RatingOutcome {
        rating: fallback,
        source: fallback.map(|_| RatingSource::Tmdb),
        bangumi_id: None,
    };
    let _ = rating::store(pool, input.season_id, &outcome).await;
    if need_credits {
        let entries = credits::fetch_season_credits(client, tv_id, input.season_number)
            .await
            .unwrap_or_default();
        let status = if entries.is_empty() {
            crate::repository::credits::CreditsStatus::Empty
        } else {
            crate::repository::credits::CreditsStatus::Ok
        };
        let _ = crate::repository::credits::replace(pool, input.season_id, &entries, status).await;
    }
}

async fn finish_with_error(
    pool: &SqlitePool,
    season_id: i64,
    message: String,
) -> Result<(), String> {
    let _ = crate::repository::media::set_season_synced(pool, season_id, SYNCED_ERROR).await;
    Err(message)
}

/// 下载一张季图片到本地，返回（本地路径, 缩略图路径）。
async fn download_season_image(
    client: &TmdbClient,
    remote: &str,
    size: &str,
    image_dir: &std::path::Path,
    file_name: &str,
    with_thumb: bool,
) -> (Option<String>, Option<String>) {
    let target = image_dir.join(file_name);
    if target.is_file() {
        let path = target.to_string_lossy().into_owned();
        let thumb = with_thumb
            .then(|| thumbnail::ensure_thumbnail(&path, &db::thumbnails_dir()))
            .flatten();
        return (Some(path), thumb);
    }
    match client.download_image(remote, size, &target).await {
        Ok(()) => {
            let path = target.to_string_lossy().into_owned();
            let thumb = with_thumb
                .then(|| thumbnail::ensure_thumbnail(&path, &db::thumbnails_dir()))
                .flatten();
            (Some(path), thumb)
        }
        Err(err) => {
            println!("[季图片失败] {file_name}: {err}");
            (None, None)
        }
    }
}

/// TMDB 的季名只是「第 2 季」「Season 2」这类占位名时不算独立季名。
fn is_generic_season_name(name: &str) -> bool {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return true;
    }
    let lower = trimmed.to_lowercase();
    if let Some(rest) = lower.strip_prefix("season") {
        let rest = rest.trim();
        if rest.is_empty() || rest.parse::<u32>().is_ok() {
            return true;
        }
    }
    let rest = trimmed
        .trim_start_matches('第')
        .trim_end_matches('季')
        .trim();
    !rest.is_empty() && rest.chars().all(|ch| ch.is_ascii_digit() || is_chinese_number(ch))
}

fn is_chinese_number(ch: char) -> bool {
    "一二三四五六七八九十零百".contains(ch)
}

/// 解析某一季对应的 Bangumi 条目。
///
/// 策略：
/// 1. 先解析作品根的 Bangumi 条目（优先缓存的 `root_bangumi_id`，否则按标题+年份搜索）。
/// 2. 从根出发沿「续集 / 前传」关系遍历同一系列的作品（只取动画类型），
///    留下平台为 TV 的条目，按开播年份与 TMDB 季的首播年份对应（允许差 1 年）。
/// 3. 没有年份信息（未配置 TMDB）或关系链里匹配不上时，退回按季名 / 「作品名 第N季」搜索。
pub async fn resolve_season_subject(
    pool: &SqlitePool,
    client: &BangumiClient,
    input: &SeasonInput,
    titles: &[&str],
    season_name: Option<&str>,
    season_year: Option<i64>,
) -> Result<Option<crate::scrape::bangumi::BangumiSubjectInfo>, String> {
    let root = resolve_root(client, input, titles).await?;
    let mut season_matched = None;
    if let Some(root) = &root {
        // 根条目 id 缓存到作品根节点，后续季与其他页面不再重复搜索。
        if input.root_bangumi_id != Some(root.id) {
            let _ = rating::store_bangumi_id(pool, input.parent_id, root.id).await;
        }
        if let Some(year) = season_year {
            let entries = series_tv_entries(client, root.id).await;
            season_matched = pick_by_year(&entries, year, season_name);
        }
    }
    if let Some(found) = season_matched {
        return Ok(Some(found));
    }

    // 回退：按季名或「作品名 第N季」直接搜索。
    let mut keywords: Vec<String> = Vec::new();
    if let Some(name) = season_name {
        keywords.push(name.to_owned());
    }
    if let Some(parent) = titles.first() {
        let number = input.season_number;
        keywords.push(format!("{parent} 第{number}季"));
        keywords.push(format!("{parent} 第{}季", chinese_season_number(number)));
    }
    if let Some(original) = titles.get(1) {
        keywords.push(format!("{original} Season {}", input.season_number));
    }
    for keyword in keywords {
        let hits = client
            .search_multi(&keyword, &[2, 6])
            .await
            .map_err(|err| err.to_string())?;
        let wanted = [keyword.as_str()];
        if let Some(hit) = crate::scrape::bangumi::pick_best(&hits, &wanted, season_year) {
            // 搜索不带平台；取一次详情确认，拿评分。
            return match client.subject_info(hit.id).await {
                Ok(info) => Ok(Some(info)),
                Err(err) => Err(err.to_string()),
            };
        }
    }
    // 完全找不到时退回根条目本身：宁可显示作品根的数据，也不留空。
    Ok(root)
}

/// 解析作品根的 Bangumi 条目。
async fn resolve_root(
    client: &BangumiClient,
    input: &SeasonInput,
    titles: &[&str],
) -> Result<Option<crate::scrape::bangumi::BangumiSubjectInfo>, String> {
    if let Some(id) = input.root_bangumi_id {
        return match client.subject_info(id).await {
            Ok(info) => Ok(Some(info)),
            // 缓存 id 失效时按标题重新搜索。
            Err(_) => resolve_root_by_title(client, input, titles).await,
        };
    }
    resolve_root_by_title(client, input, titles).await
}

async fn resolve_root_by_title(
    client: &BangumiClient,
    input: &SeasonInput,
    titles: &[&str],
) -> Result<Option<crate::scrape::bangumi::BangumiSubjectInfo>, String> {
    let mut searched = std::collections::HashSet::new();
    for keyword in titles.iter().map(|title| title.trim()).filter(|title| !title.is_empty()) {
        if !searched.insert(keyword.to_lowercase()) {
            continue;
        }
        let hits = client
            .search_multi(keyword, &[2, 6])
            .await
            .map_err(|err| err.to_string())?;
        if let Some(hit) = crate::scrape::bangumi::pick_best(&hits, titles, input.parent_year) {
            return match client.subject_info(hit.id).await {
                Ok(info) => Ok(Some(info)),
                Err(err) => Err(err.to_string()),
            };
        }
    }
    Ok(None)
}

/// 从根条目出发沿「续集 / 前传」关系收集同一系列的 TV 动画条目（带年份）。
async fn series_tv_entries(
    client: &BangumiClient,
    root_id: i64,
) -> Vec<crate::scrape::bangumi::BangumiSubjectInfo> {
    let mut by_id: std::collections::HashMap<i64, crate::scrape::bangumi::BangumiSubjectInfo> =
        std::collections::HashMap::new();
    let mut queue: std::collections::VecDeque<i64> = std::collections::VecDeque::from([root_id]);
    let mut expanded = 0usize;
    while let Some(id) = queue.pop_front() {
        if expanded >= 16 {
            break;
        }
        expanded += 1;
        let info = match client.subject_info(id).await {
            Ok(info) => info,
            Err(_) => continue,
        };
        if let Some(platform) = info.platform.as_deref() {
            if matches!(platform.to_uppercase().as_str(), "TV") {
                by_id.insert(id, info);
            }
        }
        if let Ok(relations) = client.relations(id).await {
            for relation in relations {
                if relation.subject_type != 2 && relation.subject_type != 6 {
                    continue;
                }
                if relation.relation != "续集" && relation.relation != "前传" {
                    continue;
                }
                if !by_id.contains_key(&relation.id) {
                    queue.push_back(relation.id);
                }
            }
        }
    }
    let mut entries: Vec<_> = by_id.into_values().collect();
    entries.sort_by_key(|entry| (entry.year.is_none(), entry.year.unwrap_or(0), entry.id));
    entries
}

/// 按开播年份挑最接近的条目（允许差 1 年）。
///
/// 同年有多条 TV 条目时（如《物语系列》2012 年同时有《猫物语(黑)》和《伪物语》），
/// 用季名做文本相似度择优；仍分不出时取年份差最小、id 最小者。
fn pick_by_year(
    entries: &[crate::scrape::bangumi::BangumiSubjectInfo],
    year: i64,
    season_name: Option<&str>,
) -> Option<crate::scrape::bangumi::BangumiSubjectInfo> {
    let name_score = |entry: &crate::scrape::bangumi::BangumiSubjectInfo| -> i32 {
        let Some(wanted) = season_name.map(crate::scrape::bangumi::normalize_title) else {
            return 0;
        };
        if wanted.is_empty() {
            return 0;
        }
        std::iter::once(&entry.name)
            .chain(entry.name_cn.as_ref())
            .map(|name| crate::scrape::bangumi::title_match_score(&crate::scrape::bangumi::normalize_title(name), &wanted))
            .max()
            .unwrap_or(0)
    };
    entries
        .iter()
        .filter_map(|entry| {
            let actual = entry.year?;
            let diff = (actual - year).abs();
            (diff <= 1).then_some((diff, -name_score(entry), entry.id, entry))
        })
        .min_by_key(|(diff, neg_score, id, _)| (*diff, *neg_score, *id))
        .map(|(_, _, _, entry)| entry.clone())
}

fn chinese_season_number(number: i64) -> String {
    const DIGITS: [&str; 10] = ["零", "一", "二", "三", "四", "五", "六", "七", "八", "九"];
    if number <= 0 {
        return number.to_string();
    }
    if number < 10 {
        return DIGITS[number as usize].to_owned();
    }
    if number == 10 {
        return "十".to_owned();
    }
    if number < 20 {
        return format!("十{}", DIGITS[(number % 10) as usize]);
    }
    let tens = (number / 10) as usize;
    let ones = (number % 10) as usize;
    if ones == 0 {
        format!("{}十", DIGITS[tens])
    } else {
        format!("{}十{}", DIGITS[tens], DIGITS[ones])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generic_tmdb_season_names_are_not_used_as_titles() {
        assert!(is_generic_season_name("第 2 季"));
        assert!(is_generic_season_name("第2季"));
        assert!(is_generic_season_name("Season 2"));
        assert!(!is_generic_season_name("中二病也要谈恋爱！恋"));
        assert!(!is_generic_season_name("其之贰"));
    }

    #[test]
    fn formats_chinese_season_numbers() {
        assert_eq!(chinese_season_number(1), "一");
        assert_eq!(chinese_season_number(10), "十");
        assert_eq!(chinese_season_number(12), "十二");
        assert_eq!(chinese_season_number(20), "二十");
        assert_eq!(chinese_season_number(23), "二十三");
    }

    #[test]
    fn picks_closest_year_within_one() {
        use crate::scrape::bangumi::BangumiSubjectInfo;
        let entries = vec![
            BangumiSubjectInfo { id: 1, year: Some(2016), ..Default::default() },
            BangumiSubjectInfo { id: 2, year: Some(2019), ..Default::default() },
            BangumiSubjectInfo { id: 3, year: None, ..Default::default() },
        ];
        assert_eq!(pick_by_year(&entries, 2019, None).map(|e| e.id), Some(2));
        assert_eq!(pick_by_year(&entries, 2020, None).map(|e| e.id), Some(2));
        assert_eq!(pick_by_year(&entries, 2016, None).map(|e| e.id), Some(1));
        assert_eq!(pick_by_year(&entries, 2025, None).map(|e| e.id), None);
    }

    #[test]
    fn same_year_candidates_are_resolved_by_season_name() {
        use crate::scrape::bangumi::BangumiSubjectInfo;
        let entries = vec![
            BangumiSubjectInfo {
                id: 1,
                name: "猫物語（黒）".into(),
                name_cn: Some("猫物语（黑）".into()),
                year: Some(2012),
                ..Default::default()
            },
            BangumiSubjectInfo {
                id: 2,
                name: "偽物語".into(),
                name_cn: Some("伪物语".into()),
                year: Some(2012),
                ..Default::default()
            },
        ];
        assert_eq!(
            pick_by_year(&entries, 2012, Some("伪物语")).map(|e| e.id),
            Some(2)
        );
        assert_eq!(
            pick_by_year(&entries, 2012, Some("猫物语(黑)")).map(|e| e.id),
            Some(1)
        );
        // 没有季名时取 id 最小者（稳定）。
        assert_eq!(pick_by_year(&entries, 2012, None).map(|e| e.id), Some(1));
    }
}
