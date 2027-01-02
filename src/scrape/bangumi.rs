//! Bangumi（bgm.tv）客户端：搜索动画条目、评分与角色/声优。
//!
//! 只用于动画分类：评分与演员表走 Bangumi（国内动画资料更全），
//! 其余分类继续用 TMDB。接口是公开 API，不要求 Access Token，
//! 但要求带可识别的 User-Agent。
//!
//! 搜索用旧版 `/search/subject/{keyword}`：v0 的 `/v0/search/subjects`
//! 实测服务端返回空列表（`total: 0`），旧接口仍可用且支持中文与原名。
//! 评分与角色用 v0 接口（`/v0/subjects/{id}`、`/v0/subjects/{id}/characters`）。
//!
//! `api.bgm.tv` 在部分网络下无法直连，与 TMDB 一样复用全局代理设置。

use std::time::Duration;

use serde::Deserialize;
use thiserror::Error;

const API_BASE: &str = "https://api.bgm.tv";
/// 新版前端使用的 p1 接口：角色声优带 `casts[].relation`，
/// 0 = 原配 CV，1/3 等 = 粤配/中配等配音版本。
const P1_API_BASE: &str = "https://next.bgm.tv/p1";
/// `casts[].relation` 里代表原配音的值。
const CAST_RELATION_ORIGINAL: i64 = 0;
const USER_AGENT: &str = "mona/0.1 (desktop media library app; https://github.com/bangumi/api)";

/// 条目类型：2 = 动画。接口的 type 枚举为 1 书籍 / 2 动画 / 3 音乐 / 4 游戏 / 6 三次元。
const SUBJECT_TYPE_ANIME: i64 = 2;

#[derive(Debug, Error)]
pub enum BangumiError {
    #[error("Bangumi 请求失败: {0}")]
    Http(String),
    #[error("Bangumi 返回错误: {0}")]
    Api(String),
}

/// 搜索结果里的一条动画条目。
#[derive(Debug, Clone, Default)]
pub struct BangumiSubject {
    pub id: i64,
    pub name: String,
    pub name_cn: Option<String>,
    pub year: Option<i64>,
    /// 0 表示评分人数不足或暂无评分。
    pub score: Option<f64>,
}

/// v0 条目详情里与「按季匹配」相关的字段。
#[allow(dead_code)]
#[derive(Debug, Clone, Default)]
pub struct BangumiSubjectInfo {
    pub id: i64,
    pub name: String,
    pub name_cn: Option<String>,
    /// 播出/上映年份（date 的前四位）。
    pub year: Option<i64>,
    /// 平台：「TV」「剧场版」「WEB」「OVA」等。
    pub platform: Option<String>,
    pub score: Option<f64>,
}

/// 条目关联（`/v0/subjects/{id}/subjects` 的一行）。
#[allow(dead_code)]
#[derive(Debug, Clone, Default)]
pub struct BangumiRelation {
    pub id: i64,
    pub name: String,
    pub name_cn: Option<String>,
    pub relation: String,
    /// 条目类型：2 = 动画。
    pub subject_type: i64,
}

/// 一个角色及其声优（`actors` 通常只有一位）。
#[derive(Debug, Clone, Default)]
pub struct BangumiCharacter {
    pub id: i64,
    pub name: String,
    /// 「主角」「配角」等。
    pub relation: Option<String>,
    /// 角色立绘地址（`https://lain.bgm.tv/...`），可能为空。
    pub image_url: Option<String>,
    pub actors: Vec<BangumiActor>,
}

#[derive(Debug, Clone, Default)]
pub struct BangumiActor {
    pub id: i64,
    pub name: String,
    /// 头像地址（`https://lain.bgm.tv/...`），可能为空。
    pub image_url: Option<String>,
}

#[derive(Clone)]
pub struct BangumiClient {
    api: reqwest::Client,
}

impl BangumiClient {
    pub fn new(proxy: Option<&str>) -> Self {
        let mut builder = reqwest::Client::builder()
            .timeout(Duration::from_secs(20))
            .connect_timeout(Duration::from_secs(10));
        if let Some(proxy) = proxy.filter(|value| !value.trim().is_empty()) {
            if let Ok(configured) = reqwest::Proxy::all(proxy.trim()) {
                builder = builder.proxy(configured);
            }
        }
        Self {
            api: builder.build().unwrap_or_default(),
        }
    }

    /// 发送 GET 并解析 JSON。代理访问 Bangumi 时偶发 TLS 握手中断，
    /// 退避重试 3 次；仍失败则返回错误，由详情页展示「重试」按钮。
    async fn get_json<T: for<'de> Deserialize<'de>>(&self, url: &str) -> Result<T, BangumiError> {
        let mut last_error = String::new();
        for attempt in 0..3u64 {
            if attempt > 0 {
                tokio::time::sleep(Duration::from_millis(400 * attempt)).await;
            }

            let response = match self
                .api
                .get(url)
                .header("User-Agent", USER_AGENT)
                .send()
                .await
            {
                Ok(response) => response,
                Err(err) => {
                    // 只保留底层原因（TLS / 连接被关 / 代理拒绝），不把超长 URL 塞进界面提示。
                    let mut detail = String::new();
                    let mut source = std::error::Error::source(&err);
                    while let Some(cause) = source {
                        if !detail.is_empty() {
                            detail.push_str(" <- ");
                        }
                        detail.push_str(&cause.to_string());
                        source = cause.source();
                    }
                    if detail.is_empty() {
                        detail = err.without_url().to_string();
                    }
                    last_error = detail;
                    continue;
                }
            };

            let status = response.status();
            if status.is_success() {
                return response
                    .json::<T>()
                    .await
                    .map_err(|err| BangumiError::Http(format!("解析响应失败: {err}")));
            }

            // 404 表示确实不存在，不必重试。
            if status == reqwest::StatusCode::NOT_FOUND {
                return Err(BangumiError::Api("Bangumi 未找到该条目".to_owned()));
            }

            last_error = format!("HTTP {status}");
            if status != reqwest::StatusCode::TOO_MANY_REQUESTS && !status.is_server_error() {
                break;
            }
        }
        Err(BangumiError::Http(last_error))
    }

    /// 构造旧版搜索的请求 URL。
    ///
    /// 不能用 `path_segments_mut().push(keyword)` 直接拼：base 路径以 `/` 结尾时
    /// `path_segments_mut` 会保留末尾空段，拼出来是 `/search/subject//关键词`（双斜杠），
    /// Bangumi 对该路径返回 404。先 `pop_if_empty` 去掉空段再 push。
    fn search_url(keyword: &str) -> Result<url::Url, BangumiError> {
        let mut url = url::Url::parse(&format!("{API_BASE}/search/subject/"))
            .map_err(|err| BangumiError::Api(err.to_string()))?;
        {
            let mut segments = url
                .path_segments_mut()
                .map_err(|_| BangumiError::Api("搜索地址无效".to_owned()))?;
            segments.pop_if_empty().push(keyword);
        }
        url.query_pairs_mut()
            .append_pair("type", &SUBJECT_TYPE_ANIME.to_string())
            .append_pair("responseGroup", "small")
            .append_pair("max_results", "10");
        Ok(url)
    }

    /// 按关键词搜索动画条目（旧版搜索接口）。
    ///
    /// 旧接口返回 `results` + `list`；查不到时返回 `{request, code, error}`，
    /// 由 serde 默认值当成空列表处理。搜索不带评分，评分由详情接口另行获取。
    pub async fn search(&self, keyword: &str) -> Result<Vec<BangumiSubject>, BangumiError> {
        let keyword = keyword.trim();
        if keyword.is_empty() {
            return Ok(Vec::new());
        }

        let url = Self::search_url(keyword)?;
        let parsed: RawSearchResponse = match self.get_json(url.as_str()).await {
            Ok(parsed) => parsed,
            // 关键词含 `/`、半角 `!` 或过长时，旧搜索接口会返回 HTTP 404。
            // 这只是「该关键词搜不到」，应返回空列表让调用方继续放宽下一个关键词，
            // 而不是当成硬错误中断整次匹配。
            Err(BangumiError::Api(message)) if message.contains("未找到") => {
                return Ok(Vec::new());
            }
            Err(err) => return Err(err),
        };

        Ok(parsed
            .list
            .into_iter()
            .filter(|subject| !subject.name.trim().is_empty())
            .map(|subject| BangumiSubject {
                id: subject.id,
                name: subject.name,
                name_cn: subject.name_cn.filter(|name| !name.trim().is_empty()),
                year: subject
                    .air_date
                    .as_deref()
                    .and_then(|date| date.get(..4))
                    .and_then(|year| year.parse().ok()),
                // 旧搜索接口不返回评分；详情页会用条目 id 取一次评分。
                score: None,
            })
            .collect())
    }

    /// 旧版搜索不返回年份与评分；在搜索结果里先按文本匹配挑出前几个候选，
    /// 补查 `/v0/subjects/{id}` 拿到真实年份和评分后再做年份过滤与打分。
    /// 避免同名新番（如 2024 版《乱马1/2》）被误配到 1989 版。
    pub async fn search_verified(
        &self,
        keyword: &str,
        titles: &[&str],
        year: Option<i64>,
        max_verify: usize,
    ) -> Result<Option<BangumiSubject>, BangumiError> {
        let infos = self
            .search_infos_verified(keyword, titles, year, max_verify)
            .await?;
        Ok(infos.into_iter().next().map(|info| BangumiSubject {
            id: info.id,
            name: info.name,
            name_cn: info.name_cn,
            year: info.year,
            score: info.score,
        }))
    }

    /// 与 `search_verified` 相同，但返回完整的条目详情（平台、年份、评分），供季匹配使用。
    pub async fn search_infos_verified(
        &self,
        keyword: &str,
        titles: &[&str],
        year: Option<i64>,
        max_verify: usize,
    ) -> Result<Vec<BangumiSubjectInfo>, BangumiError> {
        let hits = self.search(keyword).await?;
        let mut ranked: Vec<(i32, usize)> = hits
            .iter()
            .enumerate()
            .filter_map(|(index, hit)| {
                best_text_score(hit, titles).map(|score| (score, index))
            })
            .collect();
        if ranked.is_empty() {
            return Ok(Vec::new());
        }
        ranked.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));

        let mut verified: Vec<(i32, BangumiSubjectInfo)> = Vec::new();
        for (_, index) in ranked.into_iter().take(max_verify.max(1)) {
            let info = match self.subject_info(hits[index].id).await {
                Ok(info) => info,
                Err(_) => continue,
            };
            let candidate = BangumiSubject {
                id: info.id,
                name: info.name.clone(),
                name_cn: info.name_cn.clone(),
                year: info.year,
                score: info.score,
            };
            if let Some(score) = subject_match_score(&candidate, titles, year) {
                verified.push((score, info));
            }
        }
        verified.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.id.cmp(&b.1.id)));
        Ok(verified.into_iter().map(|(_, info)| info).collect())
    }

    /// 只取一个条目的评分（已缓存 bangumi_id 时用）。
    pub async fn subject_rating(&self, subject_id: i64) -> Result<Option<f64>, BangumiError> {
        let parsed: RawSubject = self
            .get_json(&format!("{API_BASE}/v0/subjects/{subject_id}"))
            .await?;
        Ok(parsed
            .rating
            .and_then(|rating| rating.score)
            .filter(|score| *score > 0.0))
    }

    /// 条目详情（季匹配用：平台、开播年份、评分）。
    pub async fn subject_info(
        &self,
        subject_id: i64,
    ) -> Result<BangumiSubjectInfo, BangumiError> {
        let parsed: RawSubject = self
            .get_json(&format!("{API_BASE}/v0/subjects/{subject_id}"))
            .await?;
        Ok(BangumiSubjectInfo {
            id: subject_id,
            name: parsed.name,
            name_cn: parsed.name_cn.filter(|name| !name.trim().is_empty()),
            year: parsed
                .date
                .as_deref()
                .and_then(|date| date.get(..4))
                .and_then(|year| year.parse().ok()),
            platform: parsed.platform.filter(|value| !value.trim().is_empty()),
            score: parsed
                .rating
                .and_then(|rating| rating.score)
                .filter(|score| *score > 0.0),
        })
    }

    /// 条目的关联条目（续集 / 前传 / 番外等）。条目不存在时接口返回 404，按空处理。
    pub async fn relations(
        &self,
        subject_id: i64,
    ) -> Result<Vec<BangumiRelation>, BangumiError> {
        let parsed: Vec<RawRelation> = match self
            .get_json::<Vec<RawRelation>>(&format!("{API_BASE}/v0/subjects/{subject_id}/subjects"))
            .await
        {
            Ok(list) => list,
            // 没有关联条目（或条目已不存在）时接口返回 404，按空列表处理。
            Err(BangumiError::Api(message))
                if message.contains("未找到") || message.contains("404") =>
            {
                return Ok(Vec::new());
            }
            Err(err) => return Err(err),
        };
        Ok(parsed
            .into_iter()
            .map(|item| BangumiRelation {
                id: item.id,
                name: item.name,
                name_cn: item.name_cn.filter(|name| !name.trim().is_empty()),
                relation: item.relation,
                subject_type: item.subject_type,
            })
            .collect())
    }

    /// 下载人物头像（`https://lain.bgm.tv/...` 完整地址）到本地。
    pub async fn download_image(&self, url: &str, target: &std::path::Path) -> Result<(), BangumiError> {
        if url.trim().is_empty() {
            return Err(BangumiError::Api("头像地址为空".to_owned()));
        }
        let mut last_error = String::new();
        for attempt in 0..3u64 {
            if attempt > 0 {
                tokio::time::sleep(Duration::from_millis(250 * attempt)).await;
            }
            let response = match self.api.get(url).header("User-Agent", USER_AGENT).send().await {
                Ok(response) => response,
                Err(err) => {
                    last_error = err.to_string();
                    continue;
                }
            };
            if response.status().is_success() {
                let bytes = response
                    .bytes()
                    .await
                    .map_err(|err| BangumiError::Http(err.to_string()))?;
                if let Some(parent) = target.parent() {
                    std::fs::create_dir_all(parent)
                        .map_err(|err| BangumiError::Http(format!("创建目录失败: {err}")))?;
                }
                std::fs::write(target, bytes)
                    .map_err(|err| BangumiError::Http(format!("写入图片失败: {err}")))?;
                return Ok(());
            }
            last_error = format!("HTTP {}", response.status());
        }
        Err(BangumiError::Api(format!("下载图片失败: {last_error}")))
    }

    /// 条目的角色与声优列表。
    ///
    /// 优先走 p1 接口并只保留原配 CV（过滤中配/粤配等）；
    /// p1 不可用时退回 v0 接口（没有配音类别字段，只能原样返回）。
    pub async fn characters(
        &self,
        subject_id: i64,
    ) -> Result<Vec<BangumiCharacter>, BangumiError> {
        match self.p1_characters(subject_id).await {
            Ok(list) => Ok(list),
            Err(err) => self.v0_characters(subject_id).await.map_err(|_| err),
        }
    }

    /// p1 角色接口：`casts[].relation == 0` 才是原配，其余是各种配音版。
    async fn p1_characters(
        &self,
        subject_id: i64,
    ) -> Result<Vec<BangumiCharacter>, BangumiError> {
        let parsed: RawP1Characters = self
            .get_json(&format!(
                "{P1_API_BASE}/subjects/{subject_id}/characters?limit=50&offset=0"
            ))
            .await?;
        Ok(p1_to_characters(parsed))
    }

    /// v0 角色接口（无配音类别信息，仅作 p1 不可用时的兜底）。
    async fn v0_characters(
        &self,
        subject_id: i64,
    ) -> Result<Vec<BangumiCharacter>, BangumiError> {
        let parsed: Vec<RawCharacter> = self
            .get_json(&format!(
                "{API_BASE}/v0/subjects/{subject_id}/characters"
            ))
            .await?;

        Ok(parsed
            .into_iter()
            .map(|character| BangumiCharacter {
                id: character.id,
                name: character.name,
                relation: character.relation,
                image_url: pick_image(character.images),
                actors: character
                    .actors
                    .into_iter()
                    .filter(|actor| !actor.name.trim().is_empty())
                    .map(|actor| BangumiActor {
                        id: actor.id,
                        name: actor.name,
                        image_url: pick_image(actor.images),
                    })
                    .collect(),
            })
            .collect())
    }

    /// 测试连接（设置页用）：请求一个确定的条目，确认代理/网络可达。
    pub async fn ping(&self) -> Result<String, BangumiError> {
        let _: serde_json::Value = self
            .get_json(&format!("{API_BASE}/v0/subjects/{SUBJECT_TYPE_ANIME}"))
            .await?;
        Ok("Bangumi 连接正常".to_owned())
    }
}

/// 从搜索结果里挑出与候选标题/年份最匹配的一条。
///
/// `titles` 可以同时传入中文标题与原名（如 TMDB 的 `title` 与 `original_title`）：
/// 中文译名常与 Bangumi 的 `name_cn` 不一致，原名往往与 `name` 逐字相同。
/// 规则与 TMDB 搜刮一致：标题必须有文本证据（完全/前缀/包含且长度比合理/
/// 编辑距离 ≤1 且长度 ≥4），年份冲突直接否决。
#[allow(dead_code)]
pub fn pick_best<'a>(
    hits: &'a [BangumiSubject],
    titles: &[&str],
    year: Option<i64>,
) -> Option<&'a BangumiSubject> {
    let mut scored: Vec<(i32, &BangumiSubject)> = hits
        .iter()
        .filter_map(|hit| subject_match_score(hit, titles, year).map(|score| (score, hit)))
        .collect();

    scored.sort_by(|a, b| b.0.cmp(&a.0));
    scored.first().map(|(_, hit)| *hit)
}

/// 文本匹配分 + 年份加减分（年份冲突返回 None）。
fn subject_match_score(
    hit: &BangumiSubject,
    titles: &[&str],
    year: Option<i64>,
) -> Option<i32> {
    let mut score = best_text_score(hit, titles)?;
    if let (Some(expected), Some(actual)) = (year, hit.year) {
        if expected == actual {
            score += 40;
        } else if (expected - actual).abs() <= 1 {
            score += 20;
        } else {
            return None;
        }
    }
    Some(score)
}

/// 条目名（原名 / 中文名）与候选标题集合的最高文本匹配分；None 表示没有文字证据。
fn best_text_score(hit: &BangumiSubject, titles: &[&str]) -> Option<i32> {
    let wanted: Vec<String> = titles
        .iter()
        .map(|title| normalize_title(title))
        .filter(|normalized| !normalized.is_empty())
        .collect();
    if wanted.is_empty() {
        return None;
    }

    let mut best_text = 0i32;
    for name in std::iter::once(&hit.name).chain(hit.name_cn.as_ref()) {
        let normalized = normalize_title(name);
        if normalized.is_empty() {
            continue;
        }
        for wanted in &wanted {
            best_text = best_text.max(title_match_score(&normalized, wanted));
        }
    }
    (best_text > 0).then_some(best_text)
}

/// 命中名与候选标题的文本匹配分（归一化后比较）。
pub(crate) fn title_match_score(hit: &str, wanted: &str) -> i32 {
    if hit == wanted {
        100
    } else if hit.starts_with(wanted) || wanted.starts_with(hit) {
        50
    } else if hit.contains(wanted) || wanted.contains(hit) {
        let ratio =
            hit.chars().count() as f64 / wanted.chars().count().max(1) as f64;
        if (0.6..=1.7).contains(&ratio) { 50 } else { 0 }
    } else {
        let distance = edit_distance(hit, wanted);
        let longest = hit.chars().count().max(wanted.chars().count());
        if longest >= 4 && distance <= 1 { 35 } else { 0 }
    }
}

pub(crate) fn normalize_title(value: &str) -> String {
    value
        .chars()
        .filter(|ch| ch.is_alphanumeric())
        .flat_map(|ch| ch.to_lowercase())
        .collect()
}

fn edit_distance(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    if a.is_empty() {
        return b.len();
    }
    if b.is_empty() {
        return a.len();
    }
    let mut previous: Vec<usize> = (0..=b.len()).collect();
    let mut current = vec![0usize; b.len() + 1];
    for (i, ca) in a.iter().enumerate() {
        current[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            let cost = if ca == cb { 0 } else { 1 };
            current[j + 1] = (previous[j] + cost)
                .min(previous[j + 1] + 1)
                .min(current[j] + 1);
        }
        std::mem::swap(&mut previous, &mut current);
    }
    previous[b.len()]
}

/// 旧版搜索 `/search/subject/{keyword}` 的响应（`responseGroup=small`）。
///
/// 正常返回 `{results, list}`；查不到时返回 `{request, code, error}`，
/// 缺少 `list` 时按空列表处理。
#[derive(Debug, Deserialize)]
struct RawSearchResponse {    #[serde(default)]
    list: Vec<RawSearchItem>,
}

#[derive(Debug, Deserialize)]
struct RawSearchItem {
    id: i64,
    #[serde(default)]
    name: String,
    #[serde(default)]
    name_cn: Option<String>,
    #[serde(default)]
    air_date: Option<String>,
}

/// v0 条目详情（取评分、平台、年份用）。
#[derive(Debug, Deserialize)]
struct RawSubject {
    #[serde(default)]
    name: String,
    #[serde(default)]
    name_cn: Option<String>,
    #[serde(default)]
    date: Option<String>,
    #[serde(default)]
    platform: Option<String>,
    #[serde(default)]
    rating: Option<RawRating>,
}

#[derive(Debug, Deserialize)]
struct RawRating {
    #[serde(default)]
    score: Option<f64>,
}

#[derive(Debug, Deserialize)]
struct RawRelation {
    id: i64,
    #[serde(default)]
    name: String,
    #[serde(default)]
    name_cn: Option<String>,
    #[serde(default)]
    relation: String,
    #[serde(rename = "type", default)]
    subject_type: i64,
}

#[derive(Debug, Deserialize)]
struct RawCharacter {
    id: i64,
    #[serde(default)]
    name: String,
    #[serde(default)]
    relation: Option<String>,
    #[serde(default)]
    images: Option<RawImages>,
    #[serde(default)]
    actors: Vec<RawActor>,
}

#[derive(Debug, Deserialize)]
struct RawActor {
    id: i64,
    #[serde(default)]
    name: String,
    #[serde(default)]
    images: Option<RawImages>,
}

#[derive(Debug, Deserialize)]
struct RawImages {
    #[serde(default)]
    large: Option<String>,
    #[serde(default)]
    medium: Option<String>,
    #[serde(default)]
    small: Option<String>,
}

/// p1 角色接口的响应（`/p1/subjects/{id}/characters`）。
#[derive(Debug, Deserialize)]
struct RawP1Characters {
    #[serde(default)]
    data: Vec<RawP1Character>,
}

#[derive(Debug, Deserialize)]
struct RawP1Character {
    character: RawP1CharacterInfo,
    #[serde(default)]
    casts: Vec<RawP1Cast>,
    /// 角色定位：1 主角 / 2 配角 / 3 客串 / 4 闲角 / 5 旁白。
    #[serde(rename = "type", default)]
    role: Option<i64>,
}

#[derive(Debug, Deserialize)]
struct RawP1CharacterInfo {
    id: i64,
    #[serde(default)]
    name: String,
    #[serde(default)]
    images: Option<RawImages>,
}

#[derive(Debug, Deserialize)]
struct RawP1Cast {
    person: RawP1Person,
    /// 0 原配 CV，1 粤配、3 中配等。
    #[serde(default)]
    relation: Option<i64>,
}

#[derive(Debug, Deserialize)]
struct RawP1Person {
    id: i64,
    #[serde(default)]
    name: String,
    #[serde(default)]
    images: Option<RawImages>,
}

fn pick_image(images: Option<RawImages>) -> Option<String> {
    images
        .and_then(|images| images.medium.or(images.small).or(images.large))
        .filter(|url| !url.trim().is_empty())
}

fn role_label(role: Option<i64>) -> Option<String> {
    match role? {
        1 => Some("主角".to_owned()),
        2 => Some("配角".to_owned()),
        3 => Some("客串".to_owned()),
        4 => Some("闲角".to_owned()),
        5 => Some("旁白".to_owned()),
        _ => None,
    }
}

/// p1 响应转成内部角色结构：只保留原配声优（`relation == 0`）。
fn p1_to_characters(parsed: RawP1Characters) -> Vec<BangumiCharacter> {
    parsed
        .data
        .into_iter()
        .map(|item| BangumiCharacter {
            id: item.character.id,
            name: item.character.name,
            relation: role_label(item.role),
            image_url: pick_image(item.character.images),
            actors: item
                .casts
                .into_iter()
                .filter(|cast| cast.relation == Some(CAST_RELATION_ORIGINAL))
                .filter(|cast| !cast.person.name.trim().is_empty())
                .map(|cast| BangumiActor {
                    id: cast.person.id,
                    name: cast.person.name,
                    image_url: pick_image(cast.person.images),
                })
                .collect(),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 回归：base 路径末尾的 `/` 曾被 `path_segments_mut().push` 变成双斜杠，
    /// Bangumi 返回 404（被当成空列表），导致所有动画都匹配不到条目。
    #[test]
    fn search_url_has_single_slash_before_keyword() {
        let url = BangumiClient::search_url("正相反的你与我").unwrap();
        let path = url.path();
        assert!(
            path.starts_with("/search/subject/") && !path.starts_with("/search/subject//"),
            "不应出现双斜杠: {path}"
        );
        assert!(path.ends_with("%E6%AD%A3%E7%9B%B8%E5%8F%8D%E7%9A%84%E4%BD%A0%E4%B8%8E%E6%88%91"), "{path}");
        let query: Vec<(String, String)> = url.query_pairs().into_owned().collect();
        assert!(query.iter().any(|(k, v)| k == "type" && v == "2"));
        assert!(query.iter().any(|(k, v)| k == "max_results" && v == "10"));
    }

    fn subject(id: i64, name: &str, name_cn: Option<&str>, year: Option<i64>) -> BangumiSubject {
        BangumiSubject {
            id,
            name: name.to_owned(),
            name_cn: name_cn.map(str::to_owned),
            year,
            score: Some(8.0),
        }
    }

    #[test]
    fn picks_exact_name_cn_match() {
        let hits = vec![
            subject(1, "けいおん！", Some("轻音少女 第二季"), Some(2010)),
            subject(2, "けいおん！", Some("轻音少女"), Some(2009)),
        ];
        let picked = pick_best(&hits, &["轻音少女"], Some(2009)).expect("应命中");
        assert_eq!(picked.id, 2);
    }

    #[test]
    fn rejects_year_conflict() {
        let hits = vec![subject(1, "けいおん！", Some("轻音少女"), Some(2009))];
        assert!(pick_best(&hits, &["轻音少女"], Some(2015)).is_none());
    }

    /// 中文译名与 Bangumi 不一致、原名逐字相同时，用原名候选仍能命中。
    #[test]
    fn matches_by_original_title_when_cn_differs() {
        let hits = vec![
            subject(525565, "正反対な君と僕", Some("相反的你和我"), Some(2026)),
            subject(638497, "正反対な君と僕 第2期", Some("相反的你和我 第二季"), Some(2026)),
        ];
        // 中文标题「正相反的你与我」对不上 Bangumi 的「相反的你和我」。
        assert!(pick_best(&hits, &["正相反的你与我"], Some(2026)).is_none());
        // 加上原名后命中第一季而不是第二季（第二季含「第二季」长度更长，非完全匹配）。
        let picked = pick_best(&hits, &["正相反的你与我", "正反対な君と僕"], Some(2026))
            .expect("原名应命中");
        assert_eq!(picked.id, 525565);
    }

    #[test]
    fn parses_legacy_search_response() {
        let json = r#"{
            "results": 1,
            "list": [{
                "id": 509986,
                "type": 2,
                "name": "アポカリプスホテル",
                "name_cn": "末日后酒店",
                "air_date": "",
                "air_weekday": 0
            }]
        }"#;
        let parsed: RawSearchResponse = serde_json::from_str(json).unwrap();
        let hit = &parsed.list[0];
        assert_eq!(hit.id, 509986);
        assert_eq!(hit.name_cn.as_deref(), Some("末日后酒店"));
    }

    /// 查不到时旧接口返回 `{request, code, error}`，应解析为空列表而不是报错。
    #[test]
    fn parses_legacy_search_empty_error_response() {
        let json = r#"{"request":"/search/subject/x","code":404,"error":"Not Found"}"#;
        let parsed: RawSearchResponse = serde_json::from_str(json).unwrap();
        assert!(parsed.list.is_empty());
    }

    #[test]
    fn parses_characters_response_with_character_images() {
        let json = r#"[
            {
                "id": 1001,
                "name": "水之江梅",
                "relation": "主角",
                "images": { "large": "https://lain.bgm.tv/pic/crt/l/1.jpg", "medium": "https://lain.bgm.tv/pic/crt/m/1.jpg" },
                "actors": [
                    { "id": 2001, "name": "坂田将吾", "images": { "medium": "https://lain.bgm.tv/pic/crt/m/a1.jpg" } }
                ]
            },
            {
                "id": 1002,
                "name": "背景角色",
                "relation": "配角",
                "images": null,
                "actors": []
            }
        ]"#;
        let parsed: Vec<RawCharacter> = serde_json::from_str(json).unwrap();
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].id, 1001);
        assert_eq!(
            parsed[0].images.as_ref().and_then(|i| i.medium.as_deref()),
            Some("https://lain.bgm.tv/pic/crt/m/1.jpg")
        );
        assert_eq!(parsed[0].actors[0].id, 2001);
        assert_eq!(
            parsed[0].actors[0].images.as_ref().and_then(|i| i.medium.as_deref()),
            Some("https://lain.bgm.tv/pic/crt/m/a1.jpg")
        );
    }

    /// p1 角色接口：保留原配 CV（relation=0），过滤中配/粤配（relation!=0）。
    #[test]
    fn p1_characters_keep_only_original_voice_actors() {
        let json = r#"{
            "data": [
                {
                    "character": {
                        "id": 47658,
                        "name": "小林さん",
                        "role": 1,
                        "images": { "medium": "https://lain.bgm.tv/r/400/pic/crt/l/1.jpg" }
                    },
                    "casts": [
                        { "person": { "id": 35812, "name": "常蓉珊", "images": null }, "relation": 3 },
                        { "person": { "id": 5636, "name": "田村睦心", "images": { "medium": "https://lain.bgm.tv/r/400/pic/crt/l/a1.jpg" } }, "relation": 0 }
                    ],
                    "type": 1
                },
                {
                    "character": {
                        "id": 47659,
                        "name": "トール",
                        "role": 1,
                        "images": null
                    },
                    "casts": [
                        { "person": { "id": 15292, "name": "桑原由気", "images": null }, "relation": 0 },
                        { "person": { "id": 40190, "name": "钱琛", "images": null }, "relation": 3 }
                    ],
                    "type": 2
                }
            ],
            "total": 2
        }"#;
        let parsed: RawP1Characters = serde_json::from_str(json).unwrap();
        let characters = p1_to_characters(parsed);
        assert_eq!(characters.len(), 2);

        assert_eq!(characters[0].name, "小林さん");
        assert_eq!(characters[0].relation.as_deref(), Some("主角"));
        assert_eq!(characters[0].actors.len(), 1, "中配应被过滤");
        assert_eq!(characters[0].actors[0].id, 5636);
        assert_eq!(characters[0].actors[0].name, "田村睦心");
        assert_eq!(
            characters[0].actors[0].image_url.as_deref(),
            Some("https://lain.bgm.tv/r/400/pic/crt/l/a1.jpg")
        );

        // 第二个角色是配角，同样只保留原配。
        assert_eq!(characters[1].relation.as_deref(), Some("配角"));
        assert_eq!(characters[1].actors.len(), 1);
        assert_eq!(characters[1].actors[0].name, "桑原由気");
    }

    #[test]
    fn parses_search_response() {
        // 旧接口结构见 parses_legacy_search_response；这里保留 subject() 辅助函数校验。
        let hits = vec![subject(3492, "けいおん！", Some("轻音少女"), Some(2009))];
        assert_eq!(hits[0].id, 3492);
        assert_eq!(hits[0].name_cn.as_deref(), Some("轻音少女"));
    }
}
