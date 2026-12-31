//! TMDB 客户端：搜索、详情、季度、海报下载。
//!
//! 只依赖 API 令牌（v4 Bearer Token）。`image.tmdb.org` 一般可直连，
//! 但 `api.themoviedb.org` 在部分网络下需要走代理，因此支持单独配置。

use std::time::Duration;

use serde::Deserialize;
use thiserror::Error;

const API_BASE: &str = "https://api.themoviedb.org/3";
const IMAGE_BASE: &str = "https://image.tmdb.org/t/p";

/// 海报尺寸：详情页用 w500 足够，避免下载超大的原图。
#[allow(dead_code)]
pub const POSTER_SIZE: &str = "w500";
/// 背景图尺寸。
#[allow(dead_code)]
pub const BACKDROP_SIZE: &str = "w1280";

#[derive(Debug, Error)]
pub enum TmdbError {
    #[error("未配置 TMDB API 令牌")]
    MissingToken,
    #[error("TMDB 请求失败: {0}")]
    Http(String),
    #[error("TMDB 返回错误: {0}")]
    Api(String),
}

/// 媒体类型：TMDB 的电影与剧集接口不通用，必须区分。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TmdbKind {
    Movie,
    Tv,
}

#[allow(dead_code)]
impl TmdbKind {
    pub fn as_str(self) -> &'static str {
        match self {
            TmdbKind::Movie => "movie",
            TmdbKind::Tv => "tv",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "movie" => Some(TmdbKind::Movie),
            "tv" => Some(TmdbKind::Tv),
            _ => None,
        }
    }
}

/// 搜索结果里的一条。
#[derive(Debug, Clone, Default)]
#[allow(dead_code)]
pub struct SearchHit {
    pub id: i64,
    pub title: String,
    pub original_title: Option<String>,
    pub year: Option<i64>,
    pub overview: Option<String>,
    pub poster_path: Option<String>,
    pub backdrop_path: Option<String>,
    pub rating: Option<f64>,
}

/// 剧集里的一集。
#[derive(Debug, Clone, Default)]
pub struct EpisodeInfo {
    pub season: i64,
    pub episode: i64,
    pub name: Option<String>,
    pub overview: Option<String>,
    pub air_date: Option<String>,
    pub runtime: Option<i64>,
    pub still_path: Option<String>,
}

/// 某一季的详情（每季独立展示用）。
#[derive(Debug, Clone, Default)]
pub struct SeasonDetail {
    pub name: Option<String>,
    pub overview: Option<String>,
    pub year: Option<i64>,
    pub poster_path: Option<String>,
    pub rating: Option<f64>,
    pub episodes: Vec<EpisodeInfo>,
}

/// 完整的媒体详情（电影或剧集）。
#[derive(Debug, Clone, Default)]
#[allow(dead_code)]
pub struct MediaDetail {
    pub tmdb_id: i64,
    pub kind: Option<TmdbKind>,
    pub title: String,
    pub original_title: Option<String>,
    pub year: Option<i64>,
    pub overview: Option<String>,
    pub poster_path: Option<String>,
    pub backdrop_path: Option<String>,
    pub rating: Option<f64>,
    /// 电影时长（秒）；剧集为单集典型时长。
    pub runtime_secs: Option<i64>,
    pub genres: Vec<String>,
    /// 是否是动画电影（TMDB 类型含 Animation，id 16）。动画库里的剧场版靠它判定归属。
    pub animation: bool,
    pub actors: Vec<Actor>,
    pub episodes: Vec<EpisodeInfo>,
    /// 剧集的所有季号（含 0 特别篇），用于逐季拉取分集。
    pub seasons: Vec<i64>,
}

#[derive(Debug, Clone, Default)]
#[allow(dead_code)]
pub struct Actor {
    /// TMDB 的 person id，用于把同一个演员在不同作品里认成一个人。
    pub id: i64,
    pub name: String,
    pub character: Option<String>,
    pub profile_path: Option<String>,
}

/// TMDB 客户端。克隆成本低（内部是 reqwest::Client）。
#[derive(Clone)]
pub struct TmdbClient {
    token: String,
    language: String,
    api: reqwest::Client,
    images: reqwest::Client,
}

impl TmdbClient {
    /// `proxy` 形如 `http://127.0.0.1:7890`。API 一般必须走代理；
    /// 图片 CDN 有时可直连，但直连失败时也需要回退到代理，因此这里统一使用同一份配置。
    pub fn new(token: impl Into<String>, proxy: Option<&str>, language: impl Into<String>) -> Self {
        let token = token.into();
        let language = language.into();

        let mut api_builder = reqwest::Client::builder()
            .timeout(Duration::from_secs(30))
            .connect_timeout(Duration::from_secs(10));
        let mut image_builder = reqwest::Client::builder()
            .timeout(Duration::from_secs(60))
            .connect_timeout(Duration::from_secs(15));

        if let Some(proxy) = proxy.filter(|value| !value.trim().is_empty()) {
            if let Ok(configured) = reqwest::Proxy::all(proxy.trim()) {
                api_builder = api_builder.proxy(configured.clone());
                image_builder = image_builder.proxy(configured);
            }
        }

        Self {
            token,
            language,
            api: api_builder.build().unwrap_or_default(),
            images: image_builder.build().unwrap_or_default(),
        }
    }

    pub fn has_token(&self) -> bool {
        !self.token.trim().is_empty()
    }

    async fn get<T: for<'de> Deserialize<'de>>(
        &self,
        path: &str,
        query: &[(&str, String)],
    ) -> Result<T, TmdbError> {
        if !self.has_token() {
            return Err(TmdbError::MissingToken);
        }

        let mut url = format!("{API_BASE}{path}");
        let mut separator = '?';
        for (key, value) in query {
            if value.is_empty() {
                continue;
            }
            url.push(separator);
            separator = '&';
            url.push_str(&format!("{key}={}", urlencode(value)));
        }
        // 固定带上语言，保证拿到中文标题和简介。
        url.push(separator);
        url.push_str(&format!("language={}", urlencode(&self.language)));

        // TMDB 偶发 429 限流或代理瞬断。只重试 3 次（总共最长约 3 秒的抖动窗口），
        // 仍失败则把错误抛给详情页，由用户开好代理后手动点「重试」。
        let mut last_error = String::new();
        for attempt in 0..3u64 {
            if attempt > 0 {
                tokio::time::sleep(Duration::from_millis(500 * attempt)).await;
            }

            let response = match self
                .api
                .get(&url)
                .header("Authorization", format!("Bearer {}", self.token.trim()))
                .header("accept", "application/json")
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
                    .map_err(|err| TmdbError::Http(format!("解析响应失败: {err}")));
            }

            // 404 表示确实不存在，不必重试。
            if status == reqwest::StatusCode::NOT_FOUND {
                return Err(TmdbError::Api("TMDB 未找到该条目".to_owned()));
            }

            let body = response.text().await.unwrap_or_default();
            last_error = format!(
                "HTTP {status}: {}",
                body.chars().take(120).collect::<String>()
            );
            if status != reqwest::StatusCode::TOO_MANY_REQUESTS && !status.is_server_error() {
                break;
            }
        }

        Err(TmdbError::Api(last_error))
    }

    /// 搜索。`year` 作为强过滤条件，能显著减少歧义。
    pub async fn search(
        &self,
        kind: TmdbKind,
        query: &str,
        year: Option<i64>,
    ) -> Result<Vec<SearchHit>, TmdbError> {
        let mut params: Vec<(&str, String)> = vec![("query", query.to_owned())];
        if let Some(year) = year {
            let key = match kind {
                TmdbKind::Movie => "year",
                TmdbKind::Tv => "first_air_date_year",
            };
            params.push((key, year.to_string()));
        }

        let response: SearchResponse = self
            .get(&format!("/search/{}", kind.as_str()), &params)
            .await?;

        Ok(response
            .results
            .into_iter()
            .map(|raw| raw.into_hit(kind))
            .collect())
    }

    /// 别名列表（含罗马音别名）。搜索命中但标题对不上时二次校验用。
    pub async fn alternative_titles(
        &self,
        kind: TmdbKind,
        id: i64,
    ) -> Result<Vec<String>, TmdbError> {
        #[derive(Deserialize)]
        struct Entry {
            title: String,
        }
        #[derive(Deserialize)]
        struct TvResponse {
            results: Vec<Entry>,
        }
        #[derive(Deserialize)]
        struct MovieResponse {
            titles: Vec<Entry>,
        }
        Ok(match kind {
            TmdbKind::Tv => self
                .get::<TvResponse>(&format!("/tv/{id}/alternative_titles"), &[])
                .await?
                .results
                .into_iter()
                .map(|entry| entry.title)
                .collect(),
            TmdbKind::Movie => self
                .get::<MovieResponse>(&format!("/movie/{id}/alternative_titles"), &[])
                .await?
                .titles
                .into_iter()
                .map(|entry| entry.title)
                .collect(),
        })
    }

    /// 拉取电影详情（含演职员）。
    pub async fn movie_detail(&self, id: i64) -> Result<MediaDetail, TmdbError> {
        let raw: RawDetail = self
            .get(
                &format!("/movie/{id}"),
                &[("append_to_response", "credits".to_owned())],
            )
            .await?;
        Ok(raw.into_detail(TmdbKind::Movie))
    }

    /// 拉取演员表（详情页的「相关演员」区块用）。
    ///
    /// 单独一个接口而不是复用 `movie_detail` 的 `append_to_response=credits`：
    /// 详情页打开时才需要演员，而搜刮时的详情请求没必要白白多传一份
    /// 几十 KB 的 cast。按需取还能让已经搜刮过的老数据补上演员，
    /// 不用重扫整个媒体库。
    pub async fn credits(&self, kind: TmdbKind, id: i64) -> Result<Vec<Actor>, TmdbError> {
        let response: RawCreditsResponse = self
            .get(&format!("/{}/{id}/credits", kind.as_str()), &[])
            .await?;

        Ok(response
            .cast
            .into_iter()
            .filter(|person| !person.name.trim().is_empty())
            .map(|person| Actor {
                id: person.id,
                name: person.name,
                character: non_empty(person.character),
                profile_path: non_empty(person.profile_path),
            })
            .collect())
    }

    /// 拉取剧集详情，同时把所有季的分集信息合并进来。
    pub async fn tv_detail(&self, id: i64) -> Result<MediaDetail, TmdbError> {
        let raw: RawDetail = self
            .get(
                &format!("/tv/{id}"),
                &[("append_to_response", "credits".to_owned())],
            )
            .await?;

        let mut detail = raw.into_detail(TmdbKind::Tv);
        let seasons: Vec<i64> = detail.seasons.clone();
        for season in seasons {
            // 单季失败不影响整体（TMDB 偶有缺失季的信息）。
            if let Ok(episodes) = self.season_episodes(id, season).await {
                detail.episodes.extend(episodes);
            }
        }
        Ok(detail)
    }

    /// 拉取某一季的所有分集（一次请求拿全，比逐集便宜得多）。
    pub async fn season_episodes(
        &self,
        tv_id: i64,
        season: i64,
    ) -> Result<Vec<EpisodeInfo>, TmdbError> {
        Ok(self.season_detail(tv_id, season).await?.episodes)
    }

    /// 拉取某一季的详情（季名、简介、首播年份、海报、评分与分集）。
    pub async fn season_detail(
        &self,
        tv_id: i64,
        season: i64,
    ) -> Result<SeasonDetail, TmdbError> {
        let raw: RawSeason = self
            .get(&format!("/tv/{tv_id}/season/{season}"), &[])
            .await?;

        let episodes = raw
            .episodes
            .unwrap_or_default()
            .into_iter()
            .map(|episode| EpisodeInfo {
                season,
                episode: episode.episode_number.unwrap_or_default(),
                name: episode.name,
                overview: episode.overview,
                air_date: episode.air_date,
                runtime: episode.runtime,
                still_path: episode.still_path,
            })
            .collect();
        Ok(SeasonDetail {
            name: non_empty(raw.name),
            overview: non_empty(raw.overview),
            year: parse_year(raw.air_date.as_deref()),
            poster_path: non_empty(raw.poster_path),
            rating: raw.vote_average.filter(|value| *value > 0.0),
            episodes,
        })
    }

    /// 拉取某一季的演员表（每季演职员可能完全不同）。
    pub async fn season_credits(
        &self,
        tv_id: i64,
        season: i64,
    ) -> Result<Vec<Actor>, TmdbError> {
        let response: RawCreditsResponse = self
            .get(&format!("/tv/{tv_id}/season/{season}/credits"), &[])
            .await?;
        Ok(response
            .cast
            .into_iter()
            .filter(|person| !person.name.trim().is_empty())
            .map(|person| Actor {
                id: person.id,
                name: person.name,
                character: non_empty(person.character),
                profile_path: non_empty(person.profile_path),
            })
            .collect())
    }

    /// 下载图片到本地文件。 见 [] / []。
    ///
    /// 图片 CDN 对突发请求会限流（连续几十张后开始失败），失败时退避重试。
    pub async fn download_image(
        &self,
        remote_path: &str,
        size: &str,
        target: &std::path::Path,
    ) -> Result<(), TmdbError> {
        if remote_path.trim().is_empty() {
            return Err(TmdbError::Api("图片路径为空".to_owned()));
        }
        let path = remote_path.trim_start_matches('/');
        let url = format!("{IMAGE_BASE}/{size}/{path}");

        let mut last_error = String::new();
        for attempt in 0..3u64 {
            if attempt > 0 {
                tokio::time::sleep(Duration::from_millis(250 * attempt)).await;
            }

            let response = match self.images.get(&url).send().await {
                Ok(response) => response,
                Err(err) => {
                    // 只保留底层原因（TLS / 连接被关 / 代理拒绝），不把超长 URL 塞进提示。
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
                let bytes = response
                    .bytes()
                    .await
                    .map_err(|err| TmdbError::Http(err.to_string()))?;
                if let Some(parent) = target.parent() {
                    std::fs::create_dir_all(parent)
                        .map_err(|err| TmdbError::Http(format!("创建目录失败: {err}")))?;
                }
                std::fs::write(target, bytes)
                    .map_err(|err| TmdbError::Http(format!("写入图片失败: {err}")))?;
                return Ok(());
            }

            last_error = format!("HTTP {status}");
            if status != reqwest::StatusCode::TOO_MANY_REQUESTS && !status.is_server_error() {
                break;
            }
        }

        Err(TmdbError::Api(format!("下载图片失败: {last_error}")))
    }

    /// 只取一个条目的评分（详情页按需拉取评分用）。
    ///
    /// 用带 `append_to_response` 的完整详情太重：评分只需 `vote_average`，
    /// TMDB 的搜索接口返回里也带它，但按 id 取详情最准且不依赖标题匹配。
    pub async fn rating(&self, kind: TmdbKind, id: i64) -> Result<Option<f64>, TmdbError> {
        let raw: RawRatingDetail = self
            .get(&format!("/{}/{id}", kind.as_str()), &[])
            .await?;
        Ok(raw.vote_average.filter(|value| *value > 0.0))
    }

    /// 测试连接：用一个小请求确认令牌和代理是否可用（设置页「测试连接」使用）。
    #[allow(dead_code)]
    pub async fn ping(&self) -> Result<String, TmdbError> {
        let response: Configuration = self.get("/configuration", &[]).await?;
        let _ = response;
        Ok("TMDB 连接正常".to_owned())
    }
}

#[derive(Debug, Deserialize)]
struct RawRatingDetail {
    #[serde(default)]
    vote_average: Option<f64>,
}

fn urlencode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.as_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(*byte as char)
            }
            b' ' => out.push_str("%20"),
            other => out.push_str(&format!("%{other:02X}")),
        }
    }
    out
}

// ---------- 反序列化结构 ----------

#[derive(Debug, Deserialize)]
#[allow(dead_code)]
struct Configuration {
    #[allow(dead_code)]
    images: Option<serde_json::Value>,
}

#[derive(Debug, Deserialize)]
struct SearchResponse {
    #[serde(default)]
    results: Vec<RawSearchHit>,
}

#[derive(Debug, Deserialize)]
struct RawSearchHit {
    id: i64,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    original_title: Option<String>,
    #[serde(default)]
    original_name: Option<String>,
    #[serde(default)]
    release_date: Option<String>,
    #[serde(default)]
    first_air_date: Option<String>,
    #[serde(default)]
    overview: Option<String>,
    #[serde(default)]
    poster_path: Option<String>,
    #[serde(default)]
    backdrop_path: Option<String>,
    #[serde(default)]
    vote_average: Option<f64>,
}

impl RawSearchHit {
    fn into_hit(self, kind: TmdbKind) -> SearchHit {
        let title = match kind {
            TmdbKind::Movie => self.title,
            TmdbKind::Tv => self.name,
        }
        .unwrap_or_default();
        let original = match kind {
            TmdbKind::Movie => self.original_title,
            TmdbKind::Tv => self.original_name,
        };
        let date = match kind {
            TmdbKind::Movie => self.release_date,
            TmdbKind::Tv => self.first_air_date,
        };

        SearchHit {
            id: self.id,
            title,
            original_title: original,
            year: parse_year(date.as_deref()),
            overview: non_empty(self.overview),
            poster_path: non_empty(self.poster_path),
            backdrop_path: non_empty(self.backdrop_path),
            rating: self.vote_average.filter(|value| *value > 0.0),
        }
    }
}

#[derive(Debug, Deserialize)]
struct RawDetail {
    id: i64,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    original_title: Option<String>,
    #[serde(default)]
    original_name: Option<String>,
    #[serde(default)]
    release_date: Option<String>,
    #[serde(default)]
    first_air_date: Option<String>,
    #[serde(default)]
    overview: Option<String>,
    #[serde(default)]
    poster_path: Option<String>,
    #[serde(default)]
    backdrop_path: Option<String>,
    #[serde(default)]
    vote_average: Option<f64>,
    #[serde(default)]
    runtime: Option<i64>,
    #[serde(default)]
    episode_run_time: Option<Vec<i64>>,
    #[serde(default)]
    genres: Option<Vec<RawGenre>>,
    #[serde(default)]
    credits: Option<RawCredits>,
    #[serde(default)]
    seasons: Option<Vec<RawSeasonSummary>>,
}

#[derive(Debug, Deserialize)]
struct RawGenre {
    #[serde(default)]
    id: i64,
    #[serde(default)]
    name: String,
}

#[derive(Debug, Deserialize)]
struct RawCreditsResponse {
    #[serde(default)]
    cast: Vec<RawCast>,
}

#[derive(Debug, Deserialize)]
struct RawCredits {
    #[serde(default)]
    cast: Vec<RawCast>,
}

#[derive(Debug, Deserialize)]
struct RawCast {
    #[serde(default)]
    id: i64,
    #[serde(default)]
    name: String,
    #[serde(default)]
    character: Option<String>,
    #[serde(default)]
    profile_path: Option<String>,
}

#[derive(Debug, Deserialize)]
struct RawSeasonSummary {
    #[serde(default)]
    season_number: i64,
}

#[derive(Debug, Deserialize)]
struct RawSeason {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    overview: Option<String>,
    #[serde(default)]
    air_date: Option<String>,
    #[serde(default)]
    poster_path: Option<String>,
    #[serde(default)]
    vote_average: Option<f64>,
    #[serde(default)]
    episodes: Option<Vec<RawEpisode>>,
}

#[derive(Debug, Deserialize)]
struct RawEpisode {
    #[serde(default)]
    episode_number: Option<i64>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    overview: Option<String>,
    #[serde(default)]
    air_date: Option<String>,
    #[serde(default)]
    runtime: Option<i64>,
    #[serde(default)]
    still_path: Option<String>,
}

/// 内部临时字段：把季列表带出去再逐季拉取。
impl RawDetail {
    fn into_detail(self, kind: TmdbKind) -> MediaDetail {
        let title = match kind {
            TmdbKind::Movie => self.title,
            TmdbKind::Tv => self.name,
        }
        .unwrap_or_default();
        let original = match kind {
            TmdbKind::Movie => self.original_title,
            TmdbKind::Tv => self.original_name,
        };
        let date = match kind {
            TmdbKind::Movie => self.release_date,
            TmdbKind::Tv => self.first_air_date,
        };

        // 电影用 runtime；剧集用 episode_run_time 的首个值作为单集时长参考。
        let runtime_secs = match kind {
            TmdbKind::Movie => self.runtime,
            TmdbKind::Tv => self
                .episode_run_time
                .as_ref()
                .and_then(|list| list.first().copied()),
        }
        .filter(|minutes| *minutes > 0)
        .map(|minutes| minutes * 60);

        let actors = self
            .credits
            .map(|credits| {
                credits
                    .cast
                    .into_iter()
                    .take(20)
                    .map(|person| Actor {
                        id: person.id,
                        name: person.name,
                        character: person.character,
                        profile_path: non_empty(person.profile_path),
                    })
                    .collect()
            })
            .unwrap_or_default();

        let seasons = self
            .seasons
            .map(|list| list.into_iter().map(|s| s.season_number).collect())
            .unwrap_or_default();

        // TMDB 的类型 id：16 = 动画。动画库里的剧场版靠它和真人版区分。
        let animation = self
            .genres
            .as_ref()
            .is_some_and(|list| list.iter().any(|genre| genre.id == 16));

        MediaDetail {
            tmdb_id: self.id,
            kind: Some(kind),
            title,
            original_title: original,
            year: parse_year(date.as_deref()),
            overview: non_empty(self.overview),
            poster_path: non_empty(self.poster_path),
            backdrop_path: non_empty(self.backdrop_path),
            rating: self.vote_average.filter(|value| *value > 0.0),
            runtime_secs,
            genres: self
                .genres
                .map(|list| list.into_iter().map(|genre| genre.name).collect())
                .unwrap_or_default(),
            animation,
            actors,
            episodes: Vec::new(),
            seasons,
        }
    }
}

fn non_empty(value: Option<String>) -> Option<String> {
    value.filter(|text| !text.trim().is_empty())
}

/// 从 "2015-11-06" 里取年份。
fn parse_year(date: Option<&str>) -> Option<i64> {
    let date = date?.trim();
    if date.len() < 4 {
        return None;
    }
    date[..4].parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_query_values() {
        assert_eq!(urlencode("请回答1988"), "%E8%AF%B7%E5%9B%9E%E7%AD%941988");
        assert_eq!(urlencode("F1 狂飙"), "F1%20%E7%8B%82%E9%A3%99");
    }

    #[test]
    fn parses_year_from_date() {
        assert_eq!(parse_year(Some("2015-11-06")), Some(2015));
        assert_eq!(parse_year(Some("")), None);
        assert_eq!(parse_year(None), None);
    }

    #[test]
    fn maps_search_hit_by_kind() {
        let raw: RawSearchHit = serde_json::from_str(
            r#"{"id":64010,"name":"请回答1988","original_name":"응답하라 1988","first_air_date":"2015-11-06","vote_average":9.0,"poster_path":"/abc.jpg"}"#,
        )
        .unwrap();
        let hit = raw.into_hit(TmdbKind::Tv);
        assert_eq!(hit.id, 64010);
        assert_eq!(hit.title, "请回答1988");
        assert_eq!(hit.year, Some(2015));
        assert_eq!(hit.rating, Some(9.0));
    }

    #[test]
    fn movie_detail_uses_runtime_in_seconds() {
        let raw: RawDetail = serde_json::from_str(
            r#"{"id":872585,"title":"奥本海默","release_date":"2023-07-19","runtime":181,
                "vote_average":8.023,"genres":[{"name":"剧情"},{"name":"历史"}],
                "credits":{"cast":[{"name":"基利安·墨菲","character":"奥本海默","profile_path":"/x.jpg"}]}}"#,
        )
        .unwrap();
        let detail = raw.into_detail(TmdbKind::Movie);
        assert_eq!(detail.title, "奥本海默");
        assert_eq!(detail.runtime_secs, Some(181 * 60));
        assert_eq!(detail.genres, vec!["剧情", "历史"]);
        assert_eq!(detail.actors[0].name, "基利安·墨菲");
        assert!(detail.episodes.is_empty());
    }

    #[test]
    fn tv_detail_uses_episode_run_time() {
        let raw: RawDetail = serde_json::from_str(
            r#"{"id":64010,"name":"请回答1988","first_air_date":"2015-11-06",
                "episode_run_time":[90],"seasons":[{"season_number":0},{"season_number":1}]}"#,
        )
        .unwrap();
        let detail = raw.into_detail(TmdbKind::Tv);
        assert_eq!(detail.runtime_secs, Some(90 * 60));
        assert_eq!(detail.seasons, vec![0, 1]);
    }

    #[test]
    fn tv_without_episode_run_time_has_no_runtime() {
        // 老友记的 episode_run_time 是空数组。
        let raw: RawDetail = serde_json::from_str(
            r#"{"id":1668,"name":"老友记","episode_run_time":[],"seasons":[]}"#,
        )
        .unwrap();
        let detail = raw.into_detail(TmdbKind::Tv);
        assert_eq!(detail.runtime_secs, None);
    }

    #[test]
    fn client_without_token_reports_missing() {
        let client = TmdbClient::new("", None, "zh-CN");
        assert!(!client.has_token());
    }
}

#[cfg(test)]
mod dbg_detail {
    use super::*;

    #[tokio::test]
    #[ignore]
    async fn print_detail_poster() {
        let Ok(token) = std::env::var("TMDB_TOKEN") else { return };
        let proxy = std::env::var("TMDB_PROXY").ok();
        let client = TmdbClient::new(token, proxy.as_deref(), "zh-CN");
        let d = client.movie_detail(872585).await.unwrap();
        println!("title={:?} poster={:?} backdrop={:?} runtime={:?}",
            d.title, d.poster_path, d.backdrop_path, d.runtime_secs);
    }
}
