//! 用 TMDB / Bangumi 搜刮一个作品，并把图片下载到本地。
//!
//! Bangumi 作为主源时：标题、简介、海报、分集标题与简介、年份来自 Bangumi；
//! TMDB 仍提供每集截图（`MediaDetail.episodes[].still_path`）、横幅背景图与季年份参照。

use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;

use regex::Regex;

use crate::models::MediaType;
use crate::repository::settings::ScrapeSettings;
use crate::scan::group::WorkGroup;
use crate::scan::thumbnail;
use crate::scrape::bangumi::{
    self, BangumiClient, BangumiEpisode, BangumiSubjectInfo, SUBJECT_TYPE_ANIME, SUBJECT_TYPE_REAL,
};
use crate::scrape::parse;
use crate::scrape::tmdb::{EpisodeInfo, MediaDetail, TmdbClient, TmdbError, TmdbKind};

/// 搜刮结果。
pub struct Scraped {
    pub detail: MediaDetail,
    pub poster_path: Option<String>,
    pub poster_thumb_path: Option<String>,
    pub backdrop_path: Option<String>,
}

/// 某季在 Bangumi 上匹配到的条目与分集。
pub struct BangumiSeasonMeta {
    pub info: BangumiSubjectInfo,
    pub episodes: Vec<BangumiEpisode>,
}

/// Bangumi 主源下一部作品的展示覆盖数据。
pub struct BangumiWorkMeta {
    /// 作品根展示用的 Bangumi 条目（第 1 季条目；电影或单季时即搜索到的条目）。
    pub main: BangumiSubjectInfo,
    pub poster_path: Option<String>,
    pub poster_thumb_path: Option<String>,
    /// 季号 → 该季对应的 Bangumi 条目。
    pub seasons: HashMap<i64, BangumiSeasonMeta>,
}

pub struct Scraper {
    client: TmdbClient,
    /// 配置语言搜不到时的英文兜底客户端：罗马音文件名与中文译名
    /// 毫无重叠，但和英文标题共享词（Jellyfin/tMM 的同款做法）。
    fallback_client: Option<TmdbClient>,
    bgm: BangumiClient,
    image_dir: PathBuf,
}

impl Scraper {
    pub fn new(settings: &ScrapeSettings, image_dir: PathBuf) -> Self {
        let fallback_client = (!settings.language.to_lowercase().starts_with("en")).then(|| {
            TmdbClient::new(&settings.token, settings.proxy.as_deref(), "en-US")
        });
        Self {
            client: TmdbClient::new(&settings.token, settings.proxy.as_deref(), &settings.language),
            fallback_client,
            bgm: BangumiClient::new(settings.proxy.as_deref()),
            image_dir,
        }
    }

    pub fn has_tmdb_token(&self) -> bool {
        self.client.has_token()
    }

    /// 搜刮一个作品。返回 Ok(None) 表示没搜到匹配项。
    ///
    /// 扫描阶段不抓演职员：演员表留到用户打开详情页时抓一次并缓存。
    pub async fn scrape(
        &self,
        work: &WorkGroup,
        kind: TmdbKind,
    ) -> Result<Option<Scraped>, TmdbError> {
        let Some(hit) = self.find_match(work, kind).await? else {
            return Ok(None);
        };

        let detail = match kind {
            TmdbKind::Movie => self.client.movie_detail(hit).await?,
            TmdbKind::Tv => self.client.tv_detail(hit).await?,
        };

        let images = self.download_images(&detail).await;

        Ok(Some(Scraped {
            detail,
            poster_path: images.0,
            poster_thumb_path: images.1,
            backdrop_path: images.2,
        }))
    }

    /// 以 Bangumi 为主源搜刮：先用 TMDB 拿到树结构、剧照与背景大图（令牌缺失时跳过），
    /// 再用 Bangumi 匹配标题、简介、海报与各季分集文本。
    /// 返回 `(detail, poster, poster_thumb, backdrop, bangumi_overlay)`。
    pub async fn scrape_bangumi_primary(
        &self,
        work: &WorkGroup,
        kind: TmdbKind,
        media_type: MediaType,
    ) -> Option<(MediaDetail, Option<String>, Option<String>, Option<String>, BangumiWorkMeta)> {
        let mut tmdb_scraped = if self.client.has_token() {
            self.scrape_tmdb_any(work, kind).await
        } else {
            None
        };

        // Bangumi 分集接口不带「哪一季」，本地多季作品要按 TMDB 季首播年份/季名去找对应 Bangumi 条目。
        let local_seasons = local_season_numbers(work);
        let bangumi = self
            .find_bangumi_meta(work, kind, media_type, &local_seasons, tmdb_scraped.as_ref())
            .await?;

        if tmdb_scraped.is_none() {
            // 没配 TMDB 令牌（或 TMDB 没搜到）：用 Bangumi 数据造树，后续配上令牌重扫会自动补 tmdb_id。
            let built = Self::synthetic_detail_from_bangumi(&bangumi, &local_seasons, kind, work);
            let poster = bangumi.poster_path.clone();
            let thumb = bangumi.poster_thumb_path.clone();
            return Some((built, poster, thumb, None, bangumi));
        }

        let scraped = tmdb_scraped.take()?;
        let detail = scraped.detail;
        let poster = bangumi
            .poster_path
            .clone()
            .or(scraped.poster_path.clone());
        let poster_thumb = bangumi
            .poster_thumb_path
            .clone()
            .or(scraped.poster_thumb_path.clone());
        Some((
            detail,
            poster,
            poster_thumb,
            scraped.backdrop_path,
            bangumi,
        ))
    }

    async fn scrape_tmdb_any(&self, work: &WorkGroup, kind: TmdbKind) -> Option<Scraped> {
        let mut scraped = match self.scrape(work, kind).await {
            Ok(found) => found,
            Err(err) => {
                eprintln!("[TMDB搜刮] {} 失败: {err}", work.title);
                None
            }
        };
        let fallback = match kind {
            TmdbKind::Movie => Some(TmdbKind::Tv),
            TmdbKind::Tv => Some(TmdbKind::Movie),
        };
        if scraped.is_none() {
            if let Some(other) = fallback {
                let episodic = work.files.iter().filter(|f| f.parsed().is_episode()).count() > 1;
                let allow = !(other == TmdbKind::Movie && episodic);
                if allow {
                    if let Ok(found) = self.scrape(work, other).await {
                        scraped = found;
                    }
                }
            }
        }
        let numbered = work.files.iter().filter(|f| f.parsed().is_episode()).count();
        if let Some(current) = &scraped {
            if numbered >= 2 && current.detail.kind == Some(TmdbKind::Movie) {
                if let Ok(Some(tv)) = self.scrape(work, TmdbKind::Tv).await {
                    if tv.detail.kind == Some(TmdbKind::Tv) {
                        return Some(tv);
                    }
                }
            }
        }
        scraped
    }

    async fn find_bangumi_meta(
        &self,
        work: &WorkGroup,
        _kind: TmdbKind,
        media_type: MediaType,
        local_seasons: &BTreeSet<i64>,
        tmdb: Option<&Scraped>,
    ) -> Option<BangumiWorkMeta> {
        let types: &[i64] = if media_type == MediaType::Anime {
            &[SUBJECT_TYPE_ANIME, SUBJECT_TYPE_REAL]
        } else {
            &[SUBJECT_TYPE_REAL, SUBJECT_TYPE_ANIME]
        };

        let mut candidates: Vec<String> = Vec::new();
        for (candidate, _) in title_candidates(work.title.trim(), work.year) {
            if !candidates.contains(&candidate) {
                candidates.push(candidate);
            }
        }
        for title in file_titles(work) {
            for (candidate, _) in title_candidates(&title, work.year) {
                if !candidates.contains(&candidate) {
                    candidates.push(candidate);
                }
            }
        }

        let wanted_titles: Vec<&str> = std::iter::once(work.title.as_str())
            .chain(candidates.iter().map(String::as_str).take(4))
            .collect();

        let mut root_hit = None;
        'outer: for keyword in crate::scrape::rating::search_keywords(&wanted_titles) {
            for &subject_type in types {
                let Ok(hits) = self.bgm.search_typed(&keyword, subject_type).await else {
                    continue;
                };
                if let Some(hit) =
                    bangumi::pick_best(&hits, &[keyword.as_str()], work.year)
                        .or_else(|| bangumi::pick_best(&hits, &wanted_titles, work.year))
                {
                    root_hit = Some((hit.id, hit.subject_type));
                    break 'outer;
                }
            }
        }
        let (root_id, root_type) = root_hit?;
        let root_info = self.bgm.subject_info(root_id).await.ok()?;

        let mut seasons: HashMap<i64, BangumiSeasonMeta> = HashMap::new();
        let positive_seasons: Vec<i64> = local_seasons.iter().copied().filter(|s| *s > 0).collect();

        if positive_seasons.len() <= 1 {
            // 单季作品：Bangumi 一个条目就是一季，分集直接映射到本地这一季（兼容 S02 单季目录与全剧连续集号）。
            let target_season = positive_seasons.first().copied().unwrap_or(1);
            let episodes = self.bgm.episodes(root_id).await.unwrap_or_default();
            seasons.insert(
                target_season,
                BangumiSeasonMeta {
                    info: root_info.clone(),
                    episodes,
                },
            );
            let (poster_path, poster_thumb) = self.download_bangumi_poster(&root_info).await;
            return Some(BangumiWorkMeta {
                main: root_info,
                poster_path,
                poster_thumb_path: poster_thumb,
                seasons,
            });
        }

        // 多季作品：从根条目沿续集/前传收集同系列剧集条目，按 TMDB 各季年份（或本地季号偏移）对应。
        let series_entries = self.series_entries(root_id, root_type).await;
        for season_number in positive_seasons {
            let tmdb_season = tmdb
                .as_ref()
                .and_then(|s| s.detail.episodes.iter().find(|e| e.season == season_number))
                .and_then(|ep| ep.air_date.as_deref())
                .and_then(|date| date.get(..4))
                .and_then(|year| year.parse::<i64>().ok())
                .or_else(|| tmdb_season_year(tmdb, season_number));
            let matched = self
                .match_one_season(&root_info, &series_entries, season_number, tmdb_season, types)
                .await;
            if let Some(info) = matched {
                let episodes = self.bgm.episodes(info.id).await.unwrap_or_default();
                seasons.insert(season_number, BangumiSeasonMeta { info, episodes });
            }
        }

        let main_info = seasons
            .get(&1)
            .or_else(|| seasons.values().min_by_key(|entry| entry.info.id))
            .map(|entry| entry.info.clone())
            .unwrap_or(root_info);
        let (poster_path, poster_thumb) = self.download_bangumi_poster(&main_info).await;
        Some(BangumiWorkMeta {
            main: main_info,
            poster_path,
            poster_thumb_path: poster_thumb,
            seasons,
        })
    }

    async fn match_one_season(
        &self,
        root: &BangumiSubjectInfo,
        series_entries: &[BangumiSubjectInfo],
        season_number: i64,
        tmdb_year: Option<i64>,
        types: &[i64],
    ) -> Option<BangumiSubjectInfo> {
        if season_number == 1 {
            return Some(root.clone());
        }
        if let Some(year) = tmdb_year {
            if let Some(hit) = pick_season_by_year(series_entries, year, season_number) {
                return Some(hit.clone());
            }
        }
        // 按季号位置对齐（如系列第 2 个 TV 条目对应第 2 季），但仅在没有年份冲突时采用。
        if tmdb_year.is_none() {
            if let Some(hit) = series_entries.get((season_number - 1) as usize) {
                return Some(hit.clone());
            }
        }
        for &subject_type in types {
            for keyword in [
                format!("{} 第{season_number}季", root.name_cn.as_deref().unwrap_or(&root.name)),
                format!("{} Season {season_number}", root.name),
            ] {
                if let Ok(hits) = self.bgm.search_typed(&keyword, subject_type).await {
                    if let Some(hit) = bangumi::pick_best(&hits, &[keyword.as_str()], tmdb_year) {
                        if let Ok(info) = self.bgm.subject_info(hit.id).await {
                            if info.subject_type == SUBJECT_TYPE_ANIME || info.subject_type == SUBJECT_TYPE_REAL {
                                if tmdb_year.is_none_or(|year| info.year.is_none_or(|y| (y - year).abs() <= 1)) {
                                    return Some(info);
                                }
                            }
                        }
                    }
                }
            }
        }
        None
    }

    async fn series_entries(&self, root_id: i64, root_type: i64) -> Vec<BangumiSubjectInfo> {
        let wanted_types: Vec<i64> = if root_type == SUBJECT_TYPE_REAL {
            vec![SUBJECT_TYPE_REAL]
        } else {
            vec![SUBJECT_TYPE_ANIME]
        };
        let mut by_id: HashMap<i64, BangumiSubjectInfo> = HashMap::new();
        let mut queue = std::collections::VecDeque::from([root_id]);
        let mut expanded = 0usize;
        while let Some(id) = queue.pop_front() {
            if expanded >= 16 {
                break;
            }
            expanded += 1;
            let Ok(info) = self.bgm.subject_info(id).await else {
                continue;
            };
            let is_series_platform = match info.platform.as_deref() {
                Some(platform) => {
                    !matches!(platform, "剧场版" | "OVA" | "OAD")
                }
                None => true,
            };
            if wanted_types.contains(&info.subject_type) && is_series_platform {
                by_id.insert(id, info);
            }
            if let Ok(relations) = self.bgm.relations(id).await {
                for relation in relations {
                    if !wanted_types.contains(&relation.subject_type) {
                        continue;
                    }
                    if relation.relation != "续集" && relation.relation != "前传" {
                        continue;
                    }
                    if !by_id.contains_key(&relation.id) && !queue.contains(&relation.id) {
                        queue.push_back(relation.id);
                    }
                }
            }
        }
        let mut entries: Vec<_> = by_id.into_values().collect();
        entries.sort_by_key(|entry| (entry.year.is_none(), entry.year.unwrap_or(0), entry.id));
        entries
    }

    async fn download_bangumi_poster(
        &self,
        info: &BangumiSubjectInfo,
    ) -> (Option<String>, Option<String>) {
        let Some(remote) = info.image_url.as_deref() else {
            return (None, None);
        };
        let target = self.image_dir.join(format!("bangumi-{}-poster.jpg", info.id));
        let target_str = target.to_string_lossy().into_owned();
        if target.is_file() {
            let thumb = thumbnail::ensure_thumbnail(&target_str, &thumbnail_cache());
            return (Some(target_str), thumb);
        }
        match self.bgm.download_image(remote, &target).await {
            Ok(()) => {
                let thumb = thumbnail::ensure_thumbnail(&target_str, &thumbnail_cache());
                (Some(target_str), thumb)
            }
            Err(err) => {
                eprintln!("[Bangumi海报失败] {}: {err}", info.name);
                (None, None)
            }
        }
    }

    fn synthetic_detail_from_bangumi(
        bangumi: &BangumiWorkMeta,
        local_seasons: &BTreeSet<i64>,
        kind: TmdbKind,
        work: &WorkGroup,
    ) -> MediaDetail {
        let is_movie = kind == TmdbKind::Movie
            && work.files.iter().filter(|f| f.parsed().is_episode()).count() <= 1
            || local_seasons.is_empty();
        let actual_kind = if is_movie { TmdbKind::Movie } else { TmdbKind::Tv };
        let mut episodes = Vec::new();
        if actual_kind == TmdbKind::Tv {
            for (&season_number, season) in &bangumi.seasons {
                for (index, ep) in season.episodes.iter().enumerate() {
                    episodes.push(EpisodeInfo {
                        season: season_number,
                        episode: ep.ep as i64,
                        name: ep
                            .name_cn
                            .clone()
                            .or_else(|| (!ep.name.is_empty()).then(|| ep.name.clone())),
                        overview: ep.desc.clone(),
                        air_date: ep.airdate.clone(),
                        runtime: None,
                        still_path: None,
                    });
                    let _ = index;
                }
            }
        }
        MediaDetail {
            tmdb_id: 0,
            kind: Some(actual_kind),
            title: bangumi_title(&bangumi.main),
            original_title: Some(bangumi.main.name.clone()),
            year: bangumi.main.year,
            overview: bangumi.main.summary.clone(),
            poster_path: None,
            backdrop_path: None,
            rating: bangumi.main.score,
            runtime_secs: None,
            genres: Vec::new(),
            animation: bangumi.main.subject_type == SUBJECT_TYPE_ANIME,
            actors: Vec::new(),
            episodes,
            seasons: bangumi.seasons.keys().copied().collect(),
        }
    }

    /// 依次尝试几种标题变体，任一命中即返回。
    ///
    /// 作品标题以作品文件夹名为准（见 `group`），这里只做「同一标题的不同写法」
    /// 的降级：原样、剥剧场版/季标记、去末尾序号、去末尾年份、去括号、方括号原名、
    /// 多词逐级缩短。**不再**用子目录名兜底，也不做单字删除放宽——它们会把
    /// 「第二季」「影版」这类结构词送进搜索，命中同名杂项（「第二代」「寻：电影版」）。
    ///
    /// 配置语言（如 zh-CN）全部落空后再用英文接口试前几个候选：
    /// 中文译名与罗马音/英文文件名零重叠，英文标题才能对上词。
    async fn find_match(
        &self,
        work: &WorkGroup,
        kind: TmdbKind,
    ) -> Result<Option<i64>, TmdbError> {
        let base = work.title.trim();
        if base.is_empty() || parse::is_structure_query(base) {
            return Ok(None);
        }

        let candidates = title_candidates(base, work.year);
        if let Some(id) = self.search_candidates(&candidates, kind, &self.client).await? {
            return Ok(Some(id));
        }
        // 文件名标题作为别名兜底（目录名是罗马音、文件名是中文译名时用得上）。
        let file_candidates = filename_candidates(work, kind);
        if let Some(id) = self.search_candidates(&file_candidates, kind, &self.client).await? {
            return Ok(Some(id));
        }
        // 检索侧兜底：文件夹名比 TMDB 译名多/少一个字（「放学后的海堤日记」vs
        // 「放学后海堤日记」）时 TMDB 直接回 0 条。只对 5 字以上的非结构词启用，
        // 且命中的评分仍按原标题、按原年份，避免「第二季」→「第二代」这类误配。
        for title in std::iter::once(base).chain(file_titles(work).iter().map(String::as_str)) {
            if let Some(id) = self.search_deletions(&self.client, kind, title, work.year).await? {
                return Ok(Some(id));
            }
        }
        if let Some(client) = &self.fallback_client {
            // 带标记的候选在英文接口同样是 0 条，跳过它们，
            // 让剥过标记的候选排进兜底短名单。
            let short: Vec<(String, Option<i64>)> = candidates
                .iter()
                .filter(|(title, _)| parse::strip_movie_markers(title).is_none())
                .take(4)
                .cloned()
                .collect();
            if let Some(id) = self.search_candidates(&short, kind, client).await? {
                return Ok(Some(id));
            }
            if let Some(id) = self.search_candidates(&file_candidates, kind, client).await? {
                return Ok(Some(id));
            }
        }
        Ok(None)
    }

    /// 按优先级逐个候选搜索：先带年份（最准），再不限年份。
    async fn search_candidates(
        &self,
        candidates: &[(String, Option<i64>)],
        kind: TmdbKind,
        client: &TmdbClient,
    ) -> Result<Option<i64>, TmdbError> {
        for (candidate, year) in candidates {
            if candidate.is_empty() {
                continue;
            }
            for try_year in [*year, None] {
                let hits = client.search(kind, candidate, try_year).await?;
                if let Some(id) = pick_best(&hits, candidate, try_year) {
                    return Ok(Some(id));
                }
                // 搜索引擎只回一条时往往是靠原名/别名命中的，但本地化
                // 标题可能与文件名零重叠（罗马音文件名 vs 中文译名）。
                // 拉别名再比对一次（Radarr 的别名匹配做法）。
                if let [only] = hits.as_slice() {
                    if let Some(id) = self
                        .match_by_aliases(client, kind, only, candidate, try_year)
                        .await?
                    {
                        return Ok(Some(id));
                    }
                }
                if try_year.is_none() {
                    break;
                }
            }
        }
        Ok(None)
    }

    /// 检索侧兜底：原查询 0 条时按单字删除变体逐个搜（仅限 5 字以上的 CJK 标题）。
    /// 评分仍用原标题与原年份，避免放宽后的查询碰巧等于别的作品名。
    async fn search_deletions(
        &self,
        client: &TmdbClient,
        kind: TmdbKind,
        title: &str,
        year: Option<i64>,
    ) -> Result<Option<i64>, TmdbError> {
        if parse::is_structure_query(title) {
            return Ok(None);
        }
        for variant in deletion_variants(title) {
            let hits = client.search(kind, &variant, None).await?;
            if let Some(id) = pick_best(&hits, title, year) {
                return Ok(Some(id));
            }
        }
        Ok(None)
    }

    /// 单结果靠别名二次校验：罗马音文件名与中文/英文译名零重叠时，
    /// TMDB 的 alternative_titles 里通常就有文件名用的那个罗马音名。
    /// 别名请求失败不影响主流程（当作没校验上）。
    async fn match_by_aliases(
        &self,
        client: &TmdbClient,
        kind: TmdbKind,
        hit: &crate::scrape::tmdb::SearchHit,
        query: &str,
        year: Option<i64>,
    ) -> Result<Option<i64>, TmdbError> {
        if let (Some(expected), Some(actual)) = (year, hit.year) {
            if (expected - actual).abs() > 1 {
                return Ok(None);
            }
        }
        // 单词查询（「Houkago」）特异性太低：不同的作品可能共用同一个
        // 罗马音简称（1992《放课后》原名也叫 Houkago）。无年份佐证时不做
        // 别名校验，把消歧机会留给目录名兜底。
        if year.is_none() && query.split_whitespace().count() < 2 {
            return Ok(None);
        }
        let wanted = normalize_title(query);
        if wanted.is_empty() {
            return Ok(None);
        }
        let Ok(aliases) = client.alternative_titles(kind, hit.id).await else {
            return Ok(None);
        };
        for alias in aliases {
            if alias_matches(&wanted, &normalize_title(&alias)) {
                return Ok(Some(hit.id));
            }
        }
        Ok(None)
    }

    /// 下载海报（原图 + 缩略图）与背景图。任一失败都不影响搜刮结果。
    async fn download_images(
        &self,
        detail: &MediaDetail,
    ) -> (Option<String>, Option<String>, Option<String>) {
        let mut poster_path = None;
        let mut poster_thumb = None;
        let mut backdrop_path = None;

        if let Some(remote) = detail.poster_path.as_deref() {
            let target = self
                .image_dir
                .join(format!("{}-poster.jpg", detail.tmdb_id));
            match self.client.download_image(remote, "w500", &target).await {
                Ok(()) => {
                    if let Some(thumb) =
                        thumbnail::ensure_thumbnail(&target.to_string_lossy(), &self.thumb_cache())
                    {
                        poster_thumb = Some(thumb);
                    }
                    poster_path = Some(target.to_string_lossy().into_owned());
                }
                Err(err) => println!("[海报失败] {}: {err}", detail.title),
            }
        }

        if let Some(remote) = detail.backdrop_path.as_deref() {
            let target = self
                .image_dir
                .join(format!("{}-backdrop.jpg", detail.tmdb_id));
            if let Err(err) = self
                .client
                .download_image(remote, "w1280", &target)
                .await
            {
                println!("[背景图失败] {}: {err}", detail.title);
            } else {
                backdrop_path = Some(target.to_string_lossy().into_owned());
            }
        }

        (poster_path, poster_thumb, backdrop_path)
    }

    fn thumb_cache(&self) -> PathBuf {
        crate::db::thumbnails_dir()
    }
}

fn thumbnail_cache() -> PathBuf {
    crate::db::thumbnails_dir()
}

fn local_season_numbers(work: &WorkGroup) -> BTreeSet<i64> {
    let mut set: BTreeSet<i64> = work
        .files
        .iter()
        .filter_map(|file| file.parsed().season)
        .filter(|season| *season > 0)
        .collect();
    if set.is_empty() && work.files.iter().any(|file| file.parsed().episode.is_some()) {
        set.insert(1);
    }
    set
}

fn tmdb_season_year(tmdb: Option<&Scraped>, season_number: i64) -> Option<i64> {
    tmdb?.detail.episodes.iter()
        .filter(|ep| ep.season == season_number)
        .filter_map(|ep| ep.air_date.as_deref())
        .filter_map(|date| date.get(..4))
        .filter_map(|year| year.parse::<i64>().ok())
        .min()
}

fn bangumi_title(info: &BangumiSubjectInfo) -> String {
    info.name_cn
        .clone()
        .filter(|name| !name.trim().is_empty())
        .unwrap_or_else(|| info.name.clone())
}

fn pick_season_by_year(
    entries: &[BangumiSubjectInfo],
    year: i64,
    _season_number: i64,
) -> Option<BangumiSubjectInfo> {
    entries
        .iter()
        .filter_map(|entry| {
            let actual = entry.year?;
            let diff = (actual - year).abs();
            (diff <= 1).then_some((diff, (actual - year).abs(), entry.id))
        })
        .min_by_key(|(diff, _, id)| (*diff, *id))
        .map(|(_, _, id)| entries.iter().find(|entry| entry.id == id).unwrap().clone())
}

/// 用文件名解析出的标题做候选：作品标题取文件夹名，文件名只在
/// 目录标题落空时作为别名兜底（`GirlsBandCry/少女乐队的呐喊.2024.S01E01`）。
///
/// 只取「整组里最常见、且不是结构词、与作品标题不同」的文件名标题。
fn file_titles(work: &WorkGroup) -> Vec<String> {
    let base = normalize_title(work.title.trim());
    let mut counts: Vec<(String, usize)> = Vec::new();
    for file in &work.files {
        let parsed = crate::scrape::parse::parse(&file.name, None);
        let title = parsed.title.trim().to_owned();
        if title.is_empty() || parse::is_structure_query(&title) {
            continue;
        }
        let norm = normalize_title(&title);
        if norm.chars().count() < 2 || norm == base {
            continue;
        }
        // 文件名只是集号/结构词的清洗残留（`SP特典`、`第10期`）不做候选。
        if norm.chars().all(|ch| ch.is_ascii_digit()) {
            continue;
        }
        match counts.iter_mut().find(|(existing, _)| *existing == title) {
            Some(entry) => entry.1 += 1,
            None => counts.push((title, 1)),
        }
    }
    // 至少占一半文件（或 ≥2 个）才说明它是作品的主文件名。
    let total = work.files.len().max(1);
    counts
        .into_iter()
        .filter(|(_, count)| *count >= 2 || *count * 2 >= total)
        .filter(|(title, _)| !parse::is_structure_query(title))
        .map(|(title, _)| title)
        .collect()
}

fn filename_candidates(work: &WorkGroup, _kind: TmdbKind) -> Vec<(String, Option<i64>)> {
    file_titles(work)
        .iter()
        .flat_map(|title| title_candidates(title, work.year))
        .collect()
}

fn title_candidates(base: &str, year: Option<i64>) -> Vec<(String, Option<i64>)> {
    let mut out: Vec<(String, Option<i64>)> = Vec::new();
    let mut push = |title: String, year: Option<i64>| {
        let title = title.trim().to_owned();
        if !title.is_empty() && !out.iter().any(|(existing, _)| *existing == title) {
            out.push((title, year));
        }
    };

    // 剧场版标记剥掉后的标题单独走一轮降级：TMDB 搜索不索引罗马音
    // 别名，「Gekijouban …」整串查询是 0 条，剥掉才搜得到。
    let mut roots = vec![base.to_owned()];
    if let Some(stripped) = parse::strip_movie_markers(base) {
        roots.push(stripped);
    }
    if let Some(stripped) = strip_season_markers(base) {
        roots.push(stripped);
    }

    for root in roots {
        let base = root.as_str();
        push(base.to_owned(), year);

        // 标题中间夹着序号：`银魂剧场版01：新译红樱篇` → `银魂剧场版 新译红樱篇`。
        // TMDB 的条目名不带这个编号，带编号查是 0 条结果。
        if let Some(stripped) = strip_middle_index(base) {
            push(stripped.clone(), year);
            if let Some(further) = strip_trailing_index(&stripped) {
                push(further, year);
            }
        }

        // 末尾序号：中文标题 + 1-2 位数字。
        if let Some(stripped) = strip_trailing_index(base) {
            push(stripped, year);
        }

        // 末尾裸年份。
        if let Some((stripped, bare_year)) = crate::scrape::parse::split_trailing_year(base) {
            push(stripped.clone(), Some(bare_year));
            push(stripped, year);
        }

        // 去括号后的标题。
        let without_brackets = strip_brackets(base);
        if without_brackets != base {
            push(without_brackets.clone(), year);
            if let Some(stripped) = strip_trailing_index(&without_brackets) {
                push(stripped, year);
            }
        }

        // 方括号里的原文名（通常是英文/罗马音原名）。
        for inner in bracket_contents(base) {
            push(inner, year);
        }

        // 多词标题的逐级缩短：「不便的便利屋 不便な便利屋」→「不便的便利屋」。
        // 目录名经常把中文名和原文名并排写在一起，TMDB 只认其中一个。
        // 拉丁文标题只截到两个词：单个词太宽泛（「Magia」会命中无关的波兰综艺）。
        let words: Vec<&str> = base.split_whitespace().collect();
        if words.len() >= 2 {
            for take in (1..words.len()).rev() {
                let candidate = words[..take].join(" ");
                if take == 1 && !candidate.chars().any(|ch| ch as u32 >= 0x2e80) {
                    continue;
                }
                push(candidate, year);
            }
        }
    }

    out
}

/// 剥掉标题末尾的季标记：TMDB 的剧集条目覆盖全部季，
/// 「Final Season」「Season 2」「S2」「最终季」「第二季」是结构信息，
/// 不是片名的一部分，带着搜只会落空或命中别季的单行条目。
fn strip_season_markers(value: &str) -> Option<String> {
    let pattern = Regex::new(
        r"(?i)(?:[\s._-]+(?:the\s+)?(?:final|last|first|second|third|fourth|fifth|sixth|seventh|eighth|ninth|tenth|\d+(?:st|nd|rd|th)?)\s+season|[\s._-]+season\s+\d{1,2}|[\s._-]+s\d{1,2}|[\s._-]*(?:最终季|最終季|第?[一二三四五六七八九十\d]+季))$",
    )
    .expect("季标记正则");
    let trimmed = value.trim();
    let mat = pattern.find(trimmed)?;
    let head = trimmed[..mat.start()].trim_end_matches([':', '：', ' ', '.', '_', '-']);
    (head.chars().count() >= 2).then(|| head.to_owned())
}

/// 从搜索结果里挑最可信的一条。
///
/// 规则：
/// 1. 标题完全相同 → 文字证据 100；
/// 2. 条目名以查询开头（主标题 + 副标题）→ 50；
/// 3. 一方包含另一方（长度比 0.6~1.7）→ 50；
/// 4. 字形相近（编辑距离 ≤ 长度/4）→ 35，但标题至少 4 字，避免
///    「第二季」vs「第二代」这种差一字的两字词命中；
/// 5. 年份只做加成/否决：同年 +40、差一年 +20、差超过 1 年直接淘汰。
///
/// **必须有文字证据**，纯靠年份（0 分）一律不采纳；没有任何相似度则放弃
/// （宁可归为未识别，也不要挂错海报）。
fn pick_best(
    hits: &[crate::scrape::tmdb::SearchHit],
    title: &str,
    year: Option<i64>,
) -> Option<i64> {
    let normalized_title = normalize_title(title);
    if normalized_title.is_empty() || parse::is_structure_query(title) {
        return None;
    }

    // TMDB 的搜索本身已经做过相关性排序。若它**只返回一条**结果、且年份吻合，
    // 这条基本就是正确答案——常见于「料理鼠王」这类台湾译名
    //（TMDB 上的官方中文名是「美食总动员」），标题相似度为 0 但确实是同一部片。
    if let [only] = hits {
        let year_ok = match (year, only.year) {
            (Some(expected), Some(actual)) => (expected - actual).abs() <= 1,
            // 没有年份信息时，只有标题能对上才采纳；长度差太远的
            // 包含（「Non Non」vs「Non.」）不算对上。
            _ => {
                let hit_title = normalize_title(&only.title);
                let ratio = (hit_title.chars().count() as f64)
                    / (normalized_title.chars().count().max(1) as f64);
                ((0.6..=1.7).contains(&ratio)
                    && (hit_title.contains(&normalized_title)
                        || normalized_title.contains(&hit_title)))
                    || is_title_prefix(&hit_title, &normalized_title)
            }
        };
        // 拉丁文查询还要看词重叠：TMDB 对「Magia Record S2」只返回一条
        // 波兰综艺「Magia Nagości. Polska」，年份也恰好吻合。
        if year_ok && shares_query_tokens(title, &only.title) {
            return Some(only.id);
        }
    }

    let mut scored: Vec<(i32, i64)> = hits
        .iter()
        .filter_map(|hit| {
            let hit_title = normalize_title(&hit.title);
            if hit_title.is_empty() {
                return None;
            }

            // 文字证据（0 表示标题完全对不上，直接淘汰，不能靠年份混过去）。
            let text_score = if hit_title == normalized_title {
                100
            } else if is_title_prefix(&hit_title, &normalized_title) {
                50
            } else if hit_title.contains(&normalized_title)
                || normalized_title.contains(&hit_title)
            {
                // 长短差异过大时不算包含证据：「Non Non」包含「Non」
                // 只是巧合，没有年份佐证就该放弃（否则命中无关短片）。
                let ratio = (hit_title.chars().count() as f64)
                    / (normalized_title.chars().count().max(1) as f64);
                if (0.6..=1.7).contains(&ratio) { 50 } else { 0 }
            } else {
                // 允许少量字形差异：中文片名在 TMDB 上常有不同译名
                //（「听见涛声」/「听到涛声」），也有中间多几个字的副标题
                //（「银魂剧场版 永远的万事屋」vs「银魂剧场版：完结篇 永远的万事屋」）。
                // 短标题必须严格：三字以内差一字就是另一部片（「第二季」→「第二代」）。
                let distance = edit_distance(&hit_title, &normalized_title);
                let longest = hit_title.chars().count().max(normalized_title.chars().count());
                if longest >= 6 && distance <= (longest / 4).max(1)
                    || longest >= 4 && distance <= 1
                {
                    35
                } else {
                    0
                }
            };
            if text_score == 0 {
                return None;
            }

            let mut score = text_score;
            if let (Some(expected), Some(actual)) = (year, hit.year) {
                if expected == actual {
                    score += 40;
                } else if (expected - actual).abs() <= 1 {
                    score += 20;
                } else {
                    // 年份冲突直接否决：影版/SP 目录和别的作品年份相近也不能张冠李戴。
                    return None;
                }
            }

            Some((score, hit.id))
        })
        .collect();

    scored.sort_by(|a, b| b.0.cmp(&a.0));
    scored.first().map(|(_, id)| *id)
}

/// 查询词与命中标题是否有足够的词重叠（仅用于拉丁文标题）。
///
/// 中日韩查询走译名匹配（「料理鼠王」→「美食总动员」），字符重叠不可靠，
/// 直接放行由年份判断。拉丁文查询则要求至少一半的词能对上，
/// 否则「Magia Record S2」会把只有年份吻合的无关条目当成正片。
fn shares_query_tokens(query: &str, hit: &str) -> bool {
    if query.chars().any(|ch| ch as u32 >= 0x2e80) {
        return true;
    }
    let tokens = |value: &str| -> Vec<String> {
        value
            .split(|ch: char| !ch.is_alphanumeric())
            .filter(|token| token.chars().count() >= 2)
            .map(|token| token.to_lowercase())
            .collect()
    };
    let wanted = tokens(query);
    if wanted.is_empty() {
        return true;
    }
    let found = tokens(hit);
    let shared = wanted.iter().filter(|token| found.contains(token)).count();
    shared * 2 >= wanted.len()
}

/// 计算两个字符串的编辑距离（Levenshtein）。
///
/// 标题都很短（一般 < 20 字符），O(n*m) 完全够用。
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

/// 归一化标题：去空格、标点、全角符号差异，转小写。
fn normalize_title(value: &str) -> String {
    value
        .chars()
        .filter(|ch| ch.is_alphanumeric())
        .flat_map(|ch| ch.to_lowercase())
        .collect()
}

/// 标题的单字删除邻域（用于检索侧兜底）。
///
/// 只对 5 字以上的 CJK 标题启用：短标题删一字就变成另一部片的名字
/// （「第二季」删「季」变成「第二」→ 命中 1943 年《第二代》），
/// 长标题的少量漏字才值得放宽。命中仍按原标题/原年份评分。
fn deletion_variants(title: &str) -> Vec<String> {
    let chars: Vec<char> = title.chars().collect();
    if chars.len() < 5 || chars.len() > 12 || !chars.iter().any(|ch| parse::is_cjk(*ch)) {
        return Vec::new();
    }
    let mut out: Vec<String> = Vec::new();
    for skip in 0..chars.len() {
        let variant: String = chars
            .iter()
            .enumerate()
            .filter(|(index, _)| *index != skip)
            .map(|(_, ch)| *ch)
            .collect();
        if variant != title && !out.contains(&variant) {
            out.push(variant);
        }
    }
    out
}

/// 条目名是「主标题 + 副标题」（「Magia Record: Puella Magi…」、
/// 「魔法纪录 魔法少女小圆外传」），发行名只用主标题：条目名以查询开头
/// 就算同一部。查询至少 4 字符，避免「Non」这类短前缀碰瓷。
fn is_title_prefix(hit_title: &str, query: &str) -> bool {
    query.chars().count() >= 4 && hit_title.starts_with(query)
}

/// 别名与查询是否算同一个名字：完全相同，或长度相当时的包含。
/// 长度差太远的包含不算（「Non Non」vs「Non.」只是巧合）。
fn alias_matches(wanted: &str, alias: &str) -> bool {
    if alias.is_empty() {
        return false;
    }
    if alias == wanted {
        return true;
    }
    let ratio =
        (alias.chars().count() as f64) / (wanted.chars().count().max(1) as f64);
    (0.6..=1.7).contains(&ratio) && (alias.contains(wanted) || wanted.contains(alias))
}

/// 去掉中文标题末尾的 1-2 位序号：「东北警察故事1」→「东北警察故事」。
///
/// 只在标题足够长（≥4 个字符）且含中文时生效。
/// 调用方会先试原样标题，所以「疾速追杀2」这类官方名带数字的作品不受影响。
fn strip_trailing_index(value: &str) -> Option<String> {
    let trimmed = value.trim_end_matches(['.', '_', '-', ' ']);
    let bytes = trimmed.as_bytes();
    let mut digits_start = bytes.len();
    while digits_start > 0 && bytes[digits_start - 1].is_ascii_digit() {
        digits_start -= 1;
    }
    let digit_count = bytes.len() - digits_start;
    if !(1..=2).contains(&digit_count) {
        return None;
    }
    let head = &trimmed[..digits_start];
    if head.chars().count() < 4 || !head.chars().any(|ch| !ch.is_ascii()) {
        return None;
    }
    Some(head.to_owned())
}

/// 剥掉标题中间的编号：`银魂剧场版01：新译红樱篇` → `银魂剧场版 新译红樱篇`。
///
/// 编号常跟在「剧场版 / 电影版 / Season」这类词后面，后面再跟冒号或空格。
/// 只处理 1-2 位数字，避免把「银魂2」这种真正的续集编号也吃掉
///（那种情况后面的部分为空，会自然跳过）。
fn strip_middle_index(value: &str) -> Option<String> {
    let pattern = Regex::new(r"(剧场版|劇場版|电影版|電影版|映画|Season|season)\s*0*(\d{1,2})\s*[:：]?\s*").ok()?;
    let caps = pattern.captures(value)?;
    let whole = caps.get(0)?;
    let keyword = caps.get(1)?.as_str();
    let rest = value[whole.end()..].trim_start();

    // 编号后面必须还有实际内容，否则说明它是片名的一部分（「银魂2」）。
    if rest.chars().count() < 2 {
        return None;
    }

    // keyword 之前的部分要保留：
    // 「银魂剧场版01：新译红樱篇」→「银魂剧场版 新译红樱篇」。
    let head = value[..whole.start()].trim_end();
    Some(format!("{head}{keyword} {rest}"))
}

/// 取出方括号/中文方括号里的内容。
fn bracket_contents(value: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut depth = 0usize;
    for ch in value.chars() {
        match ch {
            '[' | '【' => {
                depth += 1;
                current.clear();
            }
            ']' | '】' => {
                depth = depth.saturating_sub(1);
                let inner = current.trim().to_owned();
                if !inner.is_empty() {
                    out.push(inner);
                }
                current.clear();
            }
            _ if depth > 0 => current.push(ch),
            _ => {}
        }
    }
    out
}

/// 去掉标题里的方括号/圆括号内容并清理多余空格。
fn strip_brackets(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut depth = 0usize;
    for ch in value.chars() {
        match ch {
            '[' | '【' | '(' | '（' => depth += 1,
            ']' | '】' | ')' | '）' => depth = depth.saturating_sub(1),
            _ if depth == 0 => out.push(ch),
            _ => {}
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scrape::tmdb::SearchHit;

    fn hit(id: i64, title: &str, year: Option<i64>) -> SearchHit {
        SearchHit {
            id,
            title: title.to_owned(),
            year,
            ..Default::default()
        }
    }

    #[test]
    fn alias_matching_rules() {
        assert!(alias_matches("houkagoteibounisshi", "houkagoteibounisshi"));
        assert!(alias_matches("nonnonbiyorivacation", "nonnonbiyorivacation"));
        assert!(!alias_matches("nonnon", "non"));
        assert!(!alias_matches("houkagoteibounisshi", ""));
        assert!(!alias_matches("houkagoteibounisshi", "放学后海堤日记"));
    }

    fn work_with_dir(title: &str, dir: &[&str]) -> WorkGroup {
        WorkGroup {
            key: format!("__title__:{title}"),
            parent_key: None,
            files: vec![crate::scan::group::ScannedFile {
                path: format!("{}/{title}.S01E01.mkv", dir.join("/")),
                name: format!("{title}.S01E01.mkv"),
                size: 1,
                modified: None,
                relative_dir: dir.iter().map(|part| (*part).to_owned()).collect(),
            }],
            title: title.to_owned(),
            year: Some(2020),
        }
    }

    fn work_with_files(title: &str, year: Option<i64>, files: &[(&[&str], &str)]) -> WorkGroup {
        WorkGroup {
            key: format!("__dir__:{title}"),
            parent_key: None,
            files: files
                .iter()
                .map(|(dir, name)| crate::scan::group::ScannedFile {
                    path: format!("{}/{}", dir.join("/"), name),
                    name: (*name).to_owned(),
                    size: 1,
                    modified: None,
                    relative_dir: dir.iter().map(|part| (*part).to_owned()).collect(),
                })
                .collect(),
            title: title.to_owned(),
            year,
        }
    }

    #[test]
    fn filename_title_becomes_fallback_candidate() {
        // 文件夹是罗马音、文件名是中文译名：目录标题落空时用文件名做别名兜底。
        let work = work_with_files(
            "Houkago Teibou Nisshi",
            Some(2020),
            &[(&["Houkago Teibou Nisshi"], "放学后的海堤日记.S01E01.mkv")],
        );
        let candidates = filename_candidates(&work, TmdbKind::Tv);
        assert_eq!(
            candidates.first(),
            Some(&("放学后的海堤日记".to_owned(), Some(2020)))
        );
        // 文件名标题与作品标题相同：没有新信息，不重复搜。
        let same = work_with_dir("Houkago Teibou Nisshi", &["[Houkago Teibou Nisshi]"]);
        assert!(filename_candidates(&same, TmdbKind::Tv).is_empty());
    }

    #[test]
    fn structure_words_are_never_search_candidates() {
        // 作品标题是结构词时直接放弃搜索，不再把「第二季」「影版」送进 TMDB。
        for title in ["第二季", "影版 SP", "特典", "SP特典", "Season 1", "S01-S03"] {
            assert!(parse::is_structure_query(title), "{title} 应判为结构词");
            let hits = [hit(857110, "第二代", Some(1943))];
            assert_eq!(pick_best(&hits, title, None), None, "{title} 不应命中");
        }
    }

    #[test]
    fn deletion_variants_only_for_longer_titles() {
        // 5 字以上才启用：7 字标题删一字能救回「放学后的海堤日记」。
        let variants = deletion_variants("放学后的海堤日记");
        assert!(variants.iter().any(|variant| variant == "放学后海堤日记"));
        assert_eq!(variants.len(), 8, "八个字各删一次: {variants:?}");
        // 短标题删字会变成另一部片（「第二季」→「第二」），口径收紧后不再生成。
        assert!(deletion_variants("第二季").is_empty());
        assert!(deletion_variants("影版").is_empty());
        assert!(deletion_variants("Houkago").is_empty());
        assert!(deletion_variants("一二三四五六七八九十十一十二十三").is_empty());
    }

    #[test]
    fn fuzzy_single_char_match_requires_four_chars() {
        // 「放学后的海堤日记」vs「放学后海堤日记」：7 字差 1 字，应采纳。
        let hits = [hit(94631, "放学后海堤日记", Some(2020))];
        assert_eq!(pick_best(&hits, "放学后的海堤日记", Some(2020)), Some(94631));
        // 三字词差一字是另一部片（「第二部」→「第二代」）必须拒绝。
        let hits = [hit(857110, "第二代", Some(1943))];
        assert_eq!(pick_best(&hits, "第二部", None), None);
        // 「影版 SP」这类结构词整串直接不搜，更不会命中《寻：电影版》。
        let hits = [hit(371738, "寻：电影版", Some(2016))];
        assert_eq!(pick_best(&hits, "影版 SP", Some(2016)), None);
    }

    #[test]
    fn year_conflict_vetoes_match() {
        // 标题对得上但年份差得远：直接否决。
        let hits = [
            hit(1, "同名剧", Some(1990)),
            hit(2, "同名剧", Some(2020)),
        ];
        assert_eq!(pick_best(&hits, "同名剧", Some(2020)), Some(2));
        // 只有错误年份的条目时宁可返回 None。
        let hits = [hit(1, "同名剧", Some(1990))];
        assert_eq!(pick_best(&hits, "同名剧", Some(2020)), None);
    }

    #[test]
    fn rejects_tiny_title_containment_without_year() {
        // 「Non Non」搜索可能返回无关短片「Non.」：包含但长度差一半，
        // 无年份时不能采纳。
        let hits = vec![hit(1234988, "Non.", None)];
        assert_eq!(pick_best(&hits, "Non Non", None), None);
        // 有年份佐证时仍采纳（短查询 + 年份吻合）。
        let hits = vec![hit(1, "银魂剧场版", Some(2010))];
        assert_eq!(pick_best(&hits, "银魂", Some(2010)), Some(1));
    }

    #[test]
    fn strips_movie_markers() {
        assert_eq!(
            parse::strip_movie_markers("Gekijouban Non Non Biyori Vacation").as_deref(),
            Some("Non Non Biyori Vacation")
        );
        assert_eq!(
            parse::strip_movie_markers("Non Non Biyori The Movie").as_deref(),
            Some("Non Non Biyori")
        );
        assert_eq!(
            parse::strip_movie_markers("剧场版 悠哉日常大王").as_deref(),
            Some("悠哉日常大王")
        );
        assert_eq!(parse::strip_movie_markers("Movie"), None, "整串就是标记时不剥");
        assert_eq!(parse::strip_movie_markers("普通标题"), None);
    }

    #[test]
    fn romaji_candidates_include_stripped_title() {
        let candidates = title_candidates("Gekijouban Non Non Biyori Vacation", None);
        assert!(
            candidates
                .iter()
                .any(|(title, _)| title == "Non Non Biyori Vacation"),
            "应生成剥掉 Gekijouban 的候选：{candidates:?}"
        );
    }

    #[test]
    fn strips_brackets() {
        assert_eq!(strip_brackets("料理鼠王[Ratatouille]"), "料理鼠王");
        assert_eq!(strip_brackets("电影名（导演剪辑版）"), "电影名");
        assert_eq!(strip_brackets("无括号"), "无括号");
    }

    #[test]
    fn prefers_exact_title_and_year() {
        let hits = vec![
            hit(1, "快乐老友记", Some(2023)),
            hit(2, "老友记", Some(1994)),
            hit(3, "古宅老友记", Some(2019)),
        ];
        assert_eq!(pick_best(&hits, "老友记", Some(1994)), Some(2));
    }

    #[test]
    fn rejects_unrelated_results() {
        let hits = vec![hit(1, "完全不同", Some(2020))];
        assert_eq!(pick_best(&hits, "老友记", None), None);
    }

    #[test]
    fn tolerates_one_year_offset() {
        let hits = vec![hit(1, "请回答1988", Some(2016))];
        assert_eq!(pick_best(&hits, "请回答1988", Some(2015)), Some(1));
    }

    #[test]
    fn matches_prefix_variants() {
        let hits = vec![hit(1, "请回答1988（国语版）", Some(2015))];
        assert_eq!(pick_best(&hits, "请回答1988", Some(2015)), Some(1));
    }

    #[test]
    fn normalizes_punctuation_and_width() {
        assert_eq!(normalize_title("F1：狂飙飞车"), "f1狂飙飞车");
        assert_eq!(normalize_title("F1: 狂飙飞车"), "f1狂飙飞车");
    }
    #[test]
    fn accepts_single_hit_with_matching_year() {
        // 「料理鼠王」是台湾译名，TMDB 官方中文名是「美食总动员」，
        // 标题相似度为 0，但唯一结果 + 年份吻合时应采纳。
        let hits = vec![hit(2062, "美食总动员", Some(2007))];
        assert_eq!(pick_best(&hits, "料理鼠王", Some(2007)), Some(2062));
    }

    #[test]
    fn rejects_single_hit_with_wrong_year() {
        let hits = vec![hit(2062, "美食总动员", Some(2007))];
        assert_eq!(pick_best(&hits, "料理鼠王", Some(2020)), None);
    }

    /// 单条结果 + 年份吻合也不能救回完全无关的拉丁文条目。
    #[test]
    fn rejects_single_hit_without_shared_words() {
        let hits = vec![hit(134885, "Magia Nagości. Polska", Some(2021))];
        assert_eq!(pick_best(&hits, "Magia Record S2", Some(2021)), None);
        // 词重合足够时仍采纳（罗马音/英文标题的常见情况）。
        let hits = vec![hit(1, "Magia Record", Some(2020))];
        assert_eq!(pick_best(&hits, "Magia Record S2", Some(2020)), Some(1));
    }

    #[test]
    fn strips_trailing_index_for_candidates() {
        // 「东北警察故事1」在 TMDB 里叫「东北警察故事」。
        assert_eq!(
            strip_trailing_index("东北警察故事1").as_deref(),
            Some("东北警察故事")
        );
        // 太短的不剥，避免误伤。
        assert_eq!(strip_trailing_index("沙丘2"), None);
    }

    #[test]
    fn extracts_bracket_contents() {
        assert_eq!(
            bracket_contents("料理鼠王[Ratatouille]（2007）"),
            vec!["Ratatouille".to_owned()]
        );
        assert_eq!(bracket_contents("无括号"), Vec::<String>::new());
    }

    #[test]
    fn does_not_truncate_latin_titles_to_one_word() {
        let candidates = title_candidates("Magia Record Final Season", Some(2022));
        assert!(
            !candidates.iter().any(|(title, _)| title == "Magia"),
            "拉丁文标题不应截成单个词：{candidates:?}"
        );
        // 中文标题仍保留「第一个词兜底」。
        let candidates = title_candidates("不便的便利屋 不便な便利屋", None);
        assert!(
            candidates.iter().any(|(title, _)| title == "不便的便利屋"),
            "中文标题应能截到第一个词：{candidates:?}"
        );
    }
}


