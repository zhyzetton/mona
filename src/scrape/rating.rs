//! 评分按需拉取与缓存。
//!
//! 扫描阶段不再写入评分，海报墙也不显示评分；用户打开详情页时按类型拉一次：
//! - 动画 → Bangumi（`api.bgm.tv`），条目 id 缓存在 `media_items.bangumi_id`；
//! - 其余 → TMDB（取条目的 `vote_average`）。
//!
//! 结果写入 `media_items.rating` / `rating_source` / `rating_status`，
//! 之后进页面直接读库，不再请求。状态机与演职员一致：
//!
//! | 状态 | 含义 | 下次进页面 |
//! | --- | --- | --- |
//! | `NULL` | 从未拉过 | 拉 |
//! | `ok` | 成功且有分数 | 直接用缓存 |
//! | `empty` | 成功但没有分数（或没匹配到条目） | 直接用缓存（不重试） |
//! | `error` | 失败（网络/限流/未配置） | 重试 |

use sqlx::SqlitePool;

use crate::repository::settings::ScrapeSettings;
use crate::scrape::bangumi::{BangumiClient, BangumiSubject};
use crate::scrape::tmdb::{TmdbClient, TmdbKind};

/// 评分来源。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RatingSource {
    Tmdb,
    Bangumi,
}

impl RatingSource {
    pub fn as_str(self) -> &'static str {
        match self {
            RatingSource::Tmdb => "tmdb",
            RatingSource::Bangumi => "bangumi",
        }
    }
}

/// `rating_status` 的取值，与演职员状态机一致。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RatingStatus {
    Missing,
    Ok,
    Empty,
    Error,
}

impl RatingStatus {
    pub fn parse(value: Option<&str>) -> Self {
        match value {
            Some("ok") => Self::Ok,
            Some("empty") => Self::Empty,
            Some("error") => Self::Error,
            _ => Self::Missing,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Missing => "",
            Self::Ok => "ok",
            Self::Empty => "empty",
            Self::Error => "error",
        }
    }
}

/// 一次拉取的结果。
#[derive(Debug, Clone, Default)]
pub struct RatingOutcome {
    /// 分数；None 表示没有分数（没匹配到或对方无评分）。
    pub rating: Option<f64>,
    pub source: Option<RatingSource>,
    pub bangumi_id: Option<i64>,
}

impl RatingOutcome {
    pub fn status(&self) -> RatingStatus {
        if self.rating.is_some() {
            RatingStatus::Ok
        } else {
            RatingStatus::Empty
        }
    }
}

/// 是否需要拉取评分：从未拉过（且没有已有分数）或上次失败时才拉。
///
/// `status` 为空但已有分数、或状态已是 ok/empty 时都不再请求。
pub fn needs_fetch(status: Option<&str>, rating: Option<f64>) -> bool {
    match RatingStatus::parse(status) {
        RatingStatus::Missing => rating.is_none(),
        RatingStatus::Error => true,
        RatingStatus::Ok | RatingStatus::Empty => false,
    }
}

/// 非动画的评分：用 TMDB 条目取 `vote_average`。
pub async fn fetch_tmdb(
    settings: &ScrapeSettings,
    tmdb_id: Option<i64>,
    tmdb_kind: Option<&str>,
) -> Result<RatingOutcome, String> {
    let Some(tmdb_id) = tmdb_id else {
        // 没有 TMDB 条目的未识别/本地作品：确定没有分数，不必请求也不再重试。
        return Ok(RatingOutcome::default());
    };
    let Some(kind) = tmdb_kind.and_then(TmdbKind::parse) else {
        return Ok(RatingOutcome::default());
    };
    if !settings.is_enabled() {
        return Err("未配置 TMDB API 令牌".to_owned());
    }
    let client = TmdbClient::new(&settings.token, settings.proxy.as_deref(), &settings.language);
    let rating = client
        .rating(kind, tmdb_id)
        .await
        .map_err(|err| err.to_string())?;
    Ok(RatingOutcome {
        rating,
        source: Some(RatingSource::Tmdb),
        bangumi_id: None,
    })
}

/// 动画评分：解析 Bangumi 条目（优先缓存的 id）并取分数。
///
/// 搜不到匹配条目返回 Default（状态 empty，不再重试）；网络错误返回 Err。
/// 搜索阶段会用原名与中文标题一起匹配，并补查真实年份避免同名新旧番混淆。
pub async fn fetch_bangumi(
    client: &BangumiClient,
    bangumi_id: Option<i64>,
    titles: &[&str],
    year: Option<i64>,
) -> Result<RatingOutcome, String> {
    let subject = resolve_bangumi_subject(client, bangumi_id, titles, year).await?;
    let Some(subject) = subject else {
        return Ok(RatingOutcome::default());
    };
    // 通过搜索解析时 score 已经从详情查过；只有缓存 id 直查或 score 缺失时再补一次评分。
    let rating = if subject.score.is_none() {
        client
            .subject_rating(subject.id)
            .await
            .map_err(|err| err.to_string())?
    } else {
        subject.score
    };
    Ok(RatingOutcome {
        rating,
        source: Some(RatingSource::Bangumi),
        bangumi_id: Some(subject.id),
    })
}

/// 找出动画对应的 Bangumi 条目。
///
/// 已缓存 `bangumi_id` 时直接返回（不发请求）；否则优先用原名（Bangumi 的 `name`
/// 多为日文原名，命中最准）再用中文标题搜索，补查候选真实年份后匹配。
pub async fn resolve_bangumi_subject(
    client: &BangumiClient,
    bangumi_id: Option<i64>,
    titles: &[&str],
    year: Option<i64>,
) -> Result<Option<BangumiSubject>, String> {
    if let Some(id) = bangumi_id {
        return Ok(Some(BangumiSubject {
            id,
            ..Default::default()
        }));
    }

    let mut last_err: Option<String> = None;
    for keyword in ordered_search_keywords(titles) {
        match client
            .search_verified(&keyword, titles, year, 4)
            .await
        {
            Ok(Some(hit)) => return Ok(Some(hit)),
            Ok(None) => continue,
            Err(err) => {
                // 单个关键词网络失败不立刻放弃整部作品，继续试后面的候选；
                // 若全部失败则返回最后一个错误，让 UI 标记为可重试的 error 而不是 empty。
                last_err = Some(err.to_string());
            }
        }
    }
    match last_err {
        Some(err) => Err(err),
        None => Ok(None),
    }
}

/// 生成 Bangumi 搜索关键词：优先原名（`titles` 第 2 个起）的原样与去标点形式，
/// 再试中文标题的原样与去标点，最后补充剥前缀、截副标题等放宽变体。
pub(crate) fn ordered_search_keywords(titles: &[&str]) -> Vec<String> {
    // 原名排在最前：TMDB 的中文译名常与 Bangumi name_cn 写法不同，
    // 而日文原名往往与 Bangumi name 完全一致。
    let mut ordered: Vec<&str> = titles
        .iter()
        .skip(1)
        .map(|title| title.trim())
        .filter(|title| !title.is_empty())
        .collect();
    if let Some(first) = titles.first() {
        let trimmed = first.trim();
        if !trimmed.is_empty() && !ordered.contains(&trimmed) {
            ordered.push(trimmed);
        }
    }

    let mut out: Vec<String> = Vec::new();
    let mut push = |keyword: String| {
        let keyword = keyword
            .trim()
            .trim_matches(|ch: char| !ch.is_alphanumeric())
            .trim()
            .to_owned();
        if keyword.is_empty() {
            return;
        }
        if !out.iter().any(|existing| existing.eq_ignore_ascii_case(&keyword)) {
            out.push(keyword);
        }
    };

    // 第一轮：各标题原样（原名在前）。
    for title in &ordered {
        push((*title).to_owned());
    }
    // 第二轮：去标点（解决 `らんま1/2`、`中二病でも恋がしたい!` 触发搜索 404 的问题）。
    for title in &ordered {
        push(strip_search_punctuation(title));
    }
    // 第三轮：剥剧场版前缀、截副标题等放宽形式（也按原名在前来展开）。
    for keyword in search_keywords(&ordered) {
        push(keyword);
    }
    out
}

pub(crate) fn search_keywords(titles: &[&str]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut push = |keyword: String| {
        let keyword = keyword
            .trim()
            .trim_matches(|ch: char| !ch.is_alphanumeric())
            .trim()
            .to_owned();
        if keyword.is_empty() {
            return;
        }
        let key = keyword.to_lowercase();
        if !out.iter().any(|existing| existing.to_lowercase() == key) {
            out.push(keyword);
        }
    };

    for title in titles
        .iter()
        .map(|title| title.trim())
        .filter(|title| !title.is_empty())
    {
        // 原始标题与剥掉剧场版/映画等前缀的标题。
        let mut forms: Vec<String> = vec![title.to_owned()];
        if let Some(stripped) = crate::scrape::parse::strip_movie_markers(title) {
            if stripped != title && !forms.contains(&stripped) {
                forms.push(stripped);
            }
        }
        // 截掉副标题（` -Take On Me-`、`：xxx`、`～xxx`）。
        let bases = forms.clone();
        for base in &bases {
            if let Some(main) = main_title(base) {
                if !forms.contains(&main) {
                    forms.push(main);
                }
            }
        }
        for form in &forms {
            push(form.clone());
        }
        // 标点（连字符、感叹号等）常让整串查询失配，去标点后再试一轮。
        for form in &forms {
            push(strip_search_punctuation(form));
        }
    }
    out
}

/// 截取主标题：去掉副标题分隔符（` -`、`：`、`:`、`～`、`~`）之后的部分。
/// 没有分隔符或截完不足 2 字时返回 None。
fn main_title(value: &str) -> Option<String> {
    let index = [" -", " –", " —", "：", ":", "～", "~"]
        .iter()
        .filter_map(|separator| value.find(separator))
        .filter(|index| *index > 0)
        .min()?;
    let head = value[..index].trim();
    (head.chars().count() >= 2).then(|| head.to_owned())
}

/// 去掉标点：非字母数字替换为空格并合并。
fn strip_search_punctuation(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        if ch.is_alphanumeric() {
            out.push(ch);
        } else if !out.ends_with(' ') {
            out.push(' ');
        }
    }
    out.trim().to_owned()
}

/// 把拉取结果写回 media_items，并置状态。`bangumi_id` 有值时才覆盖。
pub async fn store(
    pool: &SqlitePool,
    media_id: i64,
    outcome: &RatingOutcome,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        r#"
        UPDATE media_items SET
            rating = ?2,
            rating_source = ?3,
            rating_status = ?4,
            bangumi_id = COALESCE(?5, bangumi_id)
        WHERE id = ?1
        "#,
    )
    .bind(media_id)
    .bind(outcome.rating)
    .bind(outcome.source.map(RatingSource::as_str))
    .bind(outcome.status().as_str())
    .bind(outcome.bangumi_id)
    .execute(pool)
    .await?;
    Ok(())
}

/// 缓存动画的 Bangumi 条目 id（不碰评分字段）。
pub async fn store_bangumi_id(
    pool: &SqlitePool,
    media_id: i64,
    bangumi_id: i64,
) -> Result<(), sqlx::Error> {
    sqlx::query("UPDATE media_items SET bangumi_id = ?2 WHERE id = ?1")
        .bind(media_id)
        .bind(bangumi_id)
        .execute(pool)
        .await?;
    Ok(())
}

/// 记录拉取失败（下次进页面重试）。
pub async fn mark_error(pool: &SqlitePool, media_id: i64) -> Result<(), sqlx::Error> {
    sqlx::query("UPDATE media_items SET rating_status = 'error' WHERE id = ?1")
        .bind(media_id)
        .execute(pool)
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_status_and_source() {
        assert_eq!(RatingStatus::parse(None), RatingStatus::Missing);
        assert_eq!(RatingStatus::parse(Some("ok")), RatingStatus::Ok);
        assert_eq!(RatingStatus::parse(Some("empty")), RatingStatus::Empty);
        assert_eq!(RatingStatus::parse(Some("error")), RatingStatus::Error);
        assert_eq!(RatingSource::Tmdb.as_str(), "tmdb");
        assert_eq!(RatingSource::Bangumi.as_str(), "bangumi");
    }

    #[test]
    fn outcome_status_follows_rating_presence() {
        let with_score = RatingOutcome {
            rating: Some(8.5),
            source: Some(RatingSource::Bangumi),
            bangumi_id: Some(1),
        };
        assert_eq!(with_score.status(), RatingStatus::Ok);
        let empty = RatingOutcome::default();
        assert_eq!(empty.status(), RatingStatus::Empty);
    }

    #[test]
    fn needs_fetch_only_when_missing_or_error() {
        assert!(needs_fetch(None, None));
        assert!(needs_fetch(Some("error"), None));
        // 旧数据已有分数但没有状态：视为已拉取，不再请求。
        assert!(!needs_fetch(None, Some(8.0)));
        assert!(!needs_fetch(Some("ok"), Some(8.0)));
        assert!(!needs_fetch(Some("empty"), None));
    }

    /// 回归：Bangumi 旧搜索对完整标题 `剧场版 … -Take On Me-` 返回 0 条，
    /// 需要能生成去前缀、截副标题、去标点的放宽关键词。
    #[test]
    fn search_keywords_relax_from_strict_to_broad() {
        let keywords = search_keywords(&[
            "剧场版 中二病也要谈恋爱！ -Take On Me-",
            "映画 中二病でも恋がしたい! -Take On Me-",
        ]);
        let has = |kw: &str| keywords.iter().any(|keyword| keyword == kw);
        assert!(has("剧场版 中二病也要谈恋爱！ -Take On Me"), "{keywords:?}");
        assert!(has("中二病也要谈恋爱！ -Take On Me"), "{keywords:?}");
        assert!(has("中二病也要谈恋爱"), "{keywords:?}");
        assert!(has("映画 中二病でも恋がしたい"), "{keywords:?}");
        assert!(has("中二病でも恋がしたい"), "{keywords:?}");

        // 越具体的标题越先尝试，放宽的主标题排在后面。
        let position = |kw: &str| keywords.iter().position(|keyword| keyword == kw).unwrap();
        assert!(position("中二病也要谈恋爱！ -Take On Me") < position("中二病也要谈恋爱"));

        // 去重（大小写不敏感）。
        let lowered: Vec<String> = keywords.iter().map(|keyword| keyword.to_lowercase()).collect();
        let mut deduped = lowered.clone();
        deduped.dedup();
        assert_eq!(lowered, deduped);
    }

    #[test]
    fn main_title_cuts_only_at_subtitle_separators() {
        assert_eq!(
            main_title("剧场版 中二病也要谈恋爱！ -Take On Me-").as_deref(),
            Some("剧场版 中二病也要谈恋爱！")
        );
        assert_eq!(
            main_title("辉夜大小姐想让我告白：初吻不会结束").as_deref(),
            Some("辉夜大小姐想让我告白")
        );
        // 没有空格分隔的连字符属于名字本身，不截。
        assert_eq!(main_title("辉夜大小姐想让我告白-初吻不会结束-"), None);
        assert_eq!(main_title("中二病也要谈恋爱！"), None);
    }

    #[test]
    fn ordered_search_keywords_try_original_and_compact_before_relaxing() {
        let keywords = ordered_search_keywords(&[
            "中二病也要谈恋爱！",
            "中二病でも恋がしたい!",
        ]);
        assert_eq!(keywords[0], "中二病でも恋がしたい", "日文原名优先，首尾标点剥掉避免搜索 404");
        let compact_pos = keywords
            .iter()
            .position(|kw| kw == "中二病でも恋がしたい")
            .expect("应包含去标点原名");
        let relax_pos = keywords
            .iter()
            .position(|kw| kw == "中二病也要谈恋爱")
            .unwrap_or(usize::MAX);
        assert!(compact_pos < relax_pos || relax_pos == usize::MAX);

        let ranma = ordered_search_keywords(&["乱马½", "らんま1/2"]);
        assert_eq!(ranma[0], "らんま1/2");
        assert!(ranma.iter().any(|kw| kw == "らんま1 2"), "斜杠会被去标点替换成空格: {ranma:?}");
    }
}
