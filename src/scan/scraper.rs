//! 用 TMDB 搜刮一个作品，并把图片下载到本地。

use std::path::PathBuf;

use regex::Regex;

use crate::repository::settings::ScrapeSettings;
use crate::scan::group::WorkGroup;
use crate::scan::thumbnail;
use crate::scrape::parse;
use crate::scrape::tmdb::{MediaDetail, TmdbClient, TmdbError, TmdbKind};

/// 搜刮结果。
pub struct Scraped {
    pub detail: MediaDetail,
    pub poster_path: Option<String>,
    pub poster_thumb_path: Option<String>,
    pub backdrop_path: Option<String>,
}

pub struct Scraper {
    client: TmdbClient,
    /// 配置语言搜不到时的英文兜底客户端：罗马音文件名与中文译名
    /// 毫无重叠，但和英文标题共享词（Jellyfin/tMM 的同款做法）。
    fallback_client: Option<TmdbClient>,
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
            image_dir,
        }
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

    /// 依次尝试几种标题变体，任一命中即返回。
    ///
    /// 顺序很重要：
    /// 1. 原样标题 + 年份（最准确）；
    /// 2. 原样标题（网盘里的年份可能不准）；
    /// 3. 剥掉剧场版标记（「Gekijouban Non Non Biyori Vacation」→
    ///    「Non Non Biyori Vacation」；TMDB 不索引罗马音别名，带前缀 0 条）；
    /// 4. 剥掉末尾裸年份（「康斯坦丁2005」→「康斯坦丁」）；
    /// 5. 去掉方括号内容（「料理鼠王[Ratatouille]」→「料理鼠王」）。
    ///
    /// 配置语言（如 zh-CN）全部落空后再用英文接口试前几个候选：
    /// 中文译名与罗马音/英文文件名零重叠，英文标题才能对上词。
    ///
    /// 文件名候选全部落空时还会用目录名再搜一轮：目录名常是别名/罗马音，
    /// 平时不参与搜刮，但文件名与译名零重叠时它往往就是能对上的那个名字。
    ///
    /// 仍落空则用单字删除邻域放宽检索：差一字的查询 TMDB 直接回 0 条，
    /// 评分再宽容也看不到候选；放宽只用于检索，评分仍按原标题。
    async fn find_match(
        &self,
        work: &WorkGroup,
        kind: TmdbKind,
    ) -> Result<Option<i64>, TmdbError> {
        let base = work.title.trim();
        if base.is_empty() {
            return Ok(None);
        }

        let candidates = title_candidates(base, work.year);
        if let Some(id) = self.search_candidates(&candidates, kind, &self.client).await? {
            return Ok(Some(id));
        }
        let dirs = dir_titles(work, kind);
        let dir_candidates = dir_candidates(work, kind);
        if let Some(id) = self.search_candidates(&dir_candidates, kind, &self.client).await? {
            return Ok(Some(id));
        }
        // 检索侧放宽：差一字的查询 TMDB 回 0 条，评分看不到候选。
        // 单字删除邻域再搜一轮，评分仍按原标题。
        for title in std::iter::once(base).chain(dirs.iter().map(String::as_str)) {
            if let Some(id) = self.search_deletions(&self.client, kind, title, work.year).await? {
                return Ok(Some(id));
            }
        }
        if let Some(client) = &self.fallback_client {
            // 带标记的候选在英文接口同样是 0 条，跳过它们，
            // 让剥过标记的候选排进兜底短名单。
            let short: Vec<(String, Option<i64>)> = candidates
                .iter()
                .filter(|(title, _)| strip_movie_markers(title).is_none())
                .take(4)
                .cloned()
                .collect();
            if let Some(id) = self.search_candidates(&short, kind, client).await? {
                return Ok(Some(id));
            }
            if let Some(id) = self.search_candidates(&dir_candidates, kind, client).await? {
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

    /// 检索侧兜底：原查询 0 条时按单字删除变体逐个搜，
    /// 评分仍用原标题，避免放宽后的查询碰巧等于别的作品名。
    async fn search_deletions(
        &self,
        client: &TmdbClient,
        kind: TmdbKind,
        title: &str,
        year: Option<i64>,
    ) -> Result<Option<i64>, TmdbError> {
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

/// 生成搜刮用的候选标题（按优先级）。
///
/// 网盘命名和 TMDB 官方名常有不一致，单一标题搜不到时依次降级：
/// 1. 原样；
/// 2. 剥掉首尾剧场版标记（罗马音 Gekijouban / 英文 Movie / 中文剧场版）；
/// 3. 去掉末尾序号（「东北警察故事1」→「东北警察故事」；
///    TMDB 里第一部往往不带数字）；
/// 4. 去掉末尾裸年份（「康斯坦丁2005」→「康斯坦丁」）；
/// 5. 去掉方括号（「料理鼠王[Ratatouille]」→「料理鼠王」）；
/// 6. 用方括号里的原文名（台湾译名搜不到时，用英文原名
///    「Ratatouille」反而能命中）；
/// 7. 多词标题逐级缩短（「不便的便利屋 不便な便利屋」→「不便的便利屋」）。
/// 目录名兜底候选：只在文件名候选全部落空后使用。
///
/// 目录名常是简称、别名或罗马音，让它平时参与搜刮会引入噪声；
/// 但文件名与 TMDB 本地化标题零重叠时（罗马音文件名 vs 中文译名），
/// 目录名往往正是能重叠的中文名/原名，用它再搜一轮能救回这类作品。
fn dir_titles(work: &WorkGroup, kind: TmdbKind) -> Vec<String> {
    let base = normalize_title(work.title.trim());
    let mut seen: Vec<String> = Vec::new();
    let mut out: Vec<String> = Vec::new();
    for file in &work.files {
        // 剧集目录是「作品/季」，取作品层；电影目录取最内层。
        let dir = match kind {
            TmdbKind::Tv => file.relative_dir.first(),
            TmdbKind::Movie => file.relative_dir.last(),
        };
        let Some(dir) = dir else { continue };
        if parse::is_category_dir(dir) || parse::is_movie_dir(dir) {
            continue;
        }
        let title = parse::clean_dir_title(dir);
        let norm = normalize_title(&title);
        if norm.chars().count() < 2 || norm == base || seen.contains(&norm) {
            continue;
        }
        seen.push(norm);
        out.push(title);
    }
    out
}

fn dir_candidates(work: &WorkGroup, kind: TmdbKind) -> Vec<(String, Option<i64>)> {
    dir_titles(work, kind)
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
    if let Some(stripped) = strip_movie_markers(base) {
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

/// 剥掉首尾的「剧场版」标记：罗马音 Gekijouban、英文 Movie、中文剧场版等。
///
/// 这些词是发布命名习惯，不是 TMDB 条目名的一部分；TMDB 搜索也不索引
/// 罗马音别名，留着前缀整串查询就是 0 条。
fn strip_movie_markers(value: &str) -> Option<String> {
    const LATIN: [&str; 4] = ["gekijouban", "gekijoban", "gekijōban", "movie"];
    const CJK: [&str; 5] = ["剧场版", "劇場版", "电影版", "電影版", "映画"];
    let trimmed = value.trim();

    // 「… The Movie」结尾：两个词一起剥，先于单词尾缀判断。
    if trimmed.to_lowercase().ends_with(" the movie") {
        let head = trimmed[..trimmed.len() - " the movie".len()].trim_end();
        if !head.is_empty() {
            return Some(head.to_owned());
        }
    }

    let words: Vec<&str> = trimmed.split_whitespace().collect();
    if words.len() >= 2 {
        if LATIN.contains(&words[0].to_lowercase().as_str()) {
            return Some(words[1..].join(" "));
        }
        if LATIN.contains(&words[words.len() - 1].to_lowercase().as_str()) {
            return Some(words[..words.len() - 1].join(" "));
        }
    }
    for marker in CJK {
        if let Some(rest) = trimmed.strip_prefix(marker) {
            let rest = rest.trim_start_matches([':', '：', ' ']);
            if !rest.is_empty() {
                return Some(rest.to_owned());
            }
        }
        if let Some(head) = trimmed.strip_suffix(marker) {
            let head = head.trim_end_matches([':', '：', ' ']);
            if !head.is_empty() {
                return Some(head.to_owned());
            }
        }
    }
    None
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
/// 1. 标题完全相同 → 高分；
/// 2. 条目名以查询开头（主标题 + 副标题）→ 中高分；
/// 3. 一方包含另一方 → 中高分（长短差异过大时降权）；
/// 4. **编辑距离很近**（如「听见涛声」vs TMDB 的「听到涛声」）→ 中分；
/// 5. 同年份加分，年份差 1 年略微加分，差得远则扣分。
///
/// 没有任何相似度则放弃（宁可归为未识别，也不要挂错海报）。
fn pick_best(
    hits: &[crate::scrape::tmdb::SearchHit],
    title: &str,
    year: Option<i64>,
) -> Option<i64> {
    let normalized_title = normalize_title(title);
    if normalized_title.is_empty() {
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

            let mut score = 0;
            if hit_title == normalized_title {
                score += 100;
            } else if is_title_prefix(&hit_title, &normalized_title) {
                score += 50;
            } else if hit_title.contains(&normalized_title)
                || normalized_title.contains(&hit_title)
            {
                // 长短差异过大时不算包含证据：「Non Non」包含「Non」
                // 只是巧合，没有年份佐证就该放弃（否则命中无关短片）。
                let ratio = (hit_title.chars().count() as f64)
                    / (normalized_title.chars().count().max(1) as f64);
                if (0.6..=1.7).contains(&ratio) {
                    score += 50;
                }
            } else {
                // 允许少量字形差异：中文片名在 TMDB 上常有不同译名
                //（「听见涛声」/「听到涛声」）。
                let distance = edit_distance(&hit_title, &normalized_title);
                let longest = hit_title.chars().count().max(normalized_title.chars().count());
                if longest >= 3 && distance <= (longest / 4).max(1) {
                    score += 35;
                } else {
                    return None;
                }
            }

            if let (Some(expected), Some(actual)) = (year, hit.year) {
                if expected == actual {
                    score += 40;
                } else if (expected - actual).abs() <= 1 {
                    score += 20;
                } else {
                    score -= 30;
                }
            }

            Some((score, hit.id))
        })
        .collect();

    scored.sort_by(|a, b| b.0.cmp(&a.0));
    scored
        .first()
        .filter(|(score, _)| *score > 0)
        .map(|(_, id)| *id)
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

/// 标题的单字删除邻域（SymSpell 模糊查找的同款思路）。
///
/// TMDB 搜索对「差一个字」的查询直接回 0 条（「放学后的海堤日记」vs
/// 官方「放学后海堤日记」），匹配评分再宽容也看不到候选。原查询落空时
/// 用这些变体放宽检索，命中仍按原标题评分。覆盖任意位置多一个字，
/// 不限于某几个助词。
///
/// 只对不太长的 CJK 标题启用：拉丁标题已有词级降级，长标题变体太多。
fn deletion_variants(title: &str) -> Vec<String> {
    let chars: Vec<char> = title.chars().collect();
    if chars.len() > 12 || !chars.iter().any(|ch| parse::is_cjk(*ch)) {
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

    #[test]
    fn dir_name_becomes_fallback_candidate() {
        let work = work_with_dir("Houkago Teibou Nisshi", &["放学后的海堤日记"]);
        let dirs = dir_candidates(&work, TmdbKind::Tv);
        assert_eq!(dirs.first(), Some(&("放学后的海堤日记".to_owned(), Some(2020))));
        // 目录名与文件名标题相同：没有新信息，不重复搜。
        let same = work_with_dir("Houkago Teibou Nisshi", &["[Houkago Teibou Nisshi]"]);
        assert!(dir_candidates(&same, TmdbKind::Tv).is_empty());
    }

    #[test]
    fn dir_candidates_pick_right_layer_and_skip_markers() {
        // 剧集取作品层，季目录不算候选。
        let work = work_with_dir("Seihantai", &["相反的你和我", "第一季"]);
        assert_eq!(
            dir_candidates(&work, TmdbKind::Tv).first(),
            Some(&("相反的你和我".to_owned(), Some(2020)))
        );
        // 电影取最内层目录：别名「死侍3」也能兜底搜。
        let movie = work_with_dir("死侍与金刚狼", &["漫威", "死侍3"]);
        assert_eq!(
            dir_candidates(&movie, TmdbKind::Movie).first(),
            Some(&("死侍3".to_owned(), Some(2020)))
        );
        // 「剧场版」目录是分类标记，不是作品名。
        let marker = work_with_dir("银魂", &["银魂（2006）", "剧场版"]);
        assert!(dir_candidates(&marker, TmdbKind::Movie).is_empty());
    }

    #[test]
    fn strips_season_markers() {
        assert_eq!(
            strip_season_markers("Magia Record Final Season").as_deref(),
            Some("Magia Record")
        );
        assert_eq!(strip_season_markers("魔法纪录 最终季").as_deref(), Some("魔法纪录"));
        assert_eq!(strip_season_markers("魔法纪录第二季").as_deref(), Some("魔法纪录"));
        assert_eq!(strip_season_markers("Show S2").as_deref(), Some("Show"));
        assert_eq!(strip_season_markers("Show Season 3").as_deref(), Some("Show"));
        // 片名本身的数字不是季标记。
        assert!(strip_season_markers("请回答1988").is_none());
        assert!(strip_season_markers("Final Season").is_none());
        assert!(title_candidates("Magia Record Final Season", None)
            .iter()
            .any(|(title, _)| title == "Magia Record"));
    }

    #[test]
    fn accepts_main_title_prefix_of_subtitled_entry() {
        let hits = [hit(
            94523,
            "Magia Record: Puella Magi Madoka Magica Side Story",
            Some(2020),
        )];
        assert_eq!(pick_best(&hits, "Magia Record", None), Some(94523));
        let hits = [
            hit(94523, "魔法纪录 魔法少女小圆外传", Some(2020)),
            hit(2, "完全无关的片子", Some(2020)),
        ];
        assert_eq!(pick_best(&hits, "魔法纪录", None), Some(94523));
        // 短前缀不算证据：「Non Non」vs「Non.」仍拒绝。
        assert_eq!(pick_best(&[hit(1234988, "Non.", None)], "Non Non", None), None);
    }

    #[test]
    fn deletion_variants_cover_one_extra_char() {
        let variants = deletion_variants("放学后的海堤日记");
        assert!(variants.iter().any(|variant| variant == "放学后海堤日记"));
        assert_eq!(variants.len(), 8, "八个字各删一次: {variants:?}");
        // 拉丁标题走词级降级，不做字级放宽；超长标题变体太多。
        assert!(deletion_variants("Houkago").is_empty());
        assert!(deletion_variants("一二三四五六七八九十十一十二十三").is_empty());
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
            strip_movie_markers("Gekijouban Non Non Biyori Vacation").as_deref(),
            Some("Non Non Biyori Vacation")
        );
        assert_eq!(
            strip_movie_markers("Non Non Biyori The Movie").as_deref(),
            Some("Non Non Biyori")
        );
        assert_eq!(
            strip_movie_markers("剧场版 悠哉日常大王").as_deref(),
            Some("悠哉日常大王")
        );
        assert_eq!(strip_movie_markers("Movie"), None, "整串就是标记时不剥");
        assert_eq!(strip_movie_markers("普通标题"), None);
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


