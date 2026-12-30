//! 从文件名解析出标题、年份、季集号。
//!
//! 面向真实网盘文件名，实测覆盖这几类写法：
//!
//! ```text
//! 奥本海默.2023.2160p.HDR.mkv                      电影
//! 请回答1988.2015.S01E20.mp4                        剧集
//! 花织同学转生后还是想打架.S01E11.mkv                 剧集（无年份）
//! [Nekomoe kissaten][Seitokai ni mo Ana wa Aru!][06][1080p][JPSC].mp4
//! [LoliHouse] Ponkotsu Fuuki Iin ... - 12 [WebRip 1080p].mkv
//! [DBD-Raws][Seto no Hanayome][01][1080P][BDRip].mkv
//! 01.mp4                                           纯集号
//! 第20240830期喜人奇妙夜_第10期下.mp4                 综艺（期数）
//! ```
//!
//! 解析策略：先剥掉方括号分组和清晰度标签，再依次尝试季集规则；
//! 标题优先取文件名，取不到时回退到所在目录名。

use std::sync::LazyLock;

use regex::Regex;

/// 解析出的文件名信息。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ParsedName {
    /// 清洗后的标题（可能为空，需要调用方用目录名兜底）。
    pub title: String,
    pub year: Option<i64>,
    pub season: Option<i64>,
    pub episode: Option<i64>,
    /// 文件名里出现的清晰度标记，如 "2160p"、"1080p"。
    pub quality: Option<String>,
}

impl ParsedName {
    /// 是否识别为剧集形态（有季或集）。
    #[allow(dead_code)]
    pub fn is_episode(&self) -> bool {
        self.episode.is_some()
    }
}

#[allow(dead_code)]
struct Patterns {
    season_episode: Regex,
    season_dot_episode: Regex,
    chinese_season_episode: Regex,
    chinese_episode_only: Regex,
    chinese_qi: Regex,
    dash_episode: Regex,
    episode_only: Regex,
    year: Regex,
    year_range: Regex,
    bracket_season_episode: Regex,
    quality: Regex,
    bracket_group: Regex,
    leading_year: Regex,
    dir_season: Regex,
    dir_season_cn: Regex,
    dir_season_cn_any: Regex,
    dir_season_en_any: Regex,
}

static PATTERNS: LazyLock<Patterns> = LazyLock::new(|| Patterns {
    // S01E20 / S1E2 / S01.E20
    season_episode: Regex::new(r"(?i)(?:^|[\s._\-\[])(?:s|season\s*)(\d{1,2})[\s._-]*(?:e|ep|episode\s*)(\d{1,4})")
        .expect("季集正则"),
    // SE05.01 / S05-01 —— 人人影视等组常用的「季.集」写法，季集之间没有 E。
    season_dot_episode: Regex::new(r"(?i)(?:^|[\s._\-\[\]])(?:s|se|season\s*)0*(\d{1,2})[._\-](\d{1,4})(?:[\s._\-\]]|$)")
        .expect("点分季集正则"),
    // 第1季 第20集 / 第1季 第10期
    chinese_season_episode: Regex::new(r"第\s*(\d{1,2})\s*季.*?第\s*(\d{1,4})\s*[集期话話]")
        .expect("中文季集正则"),
    // 第10集 / 第10期（无季号）
    chinese_episode_only: Regex::new(r"第\s*(\d{1,4})\s*[集话話期]").expect("中文集号正则"),
    // 第20240830期 —— 综艺按播出日期编号，不是真正的集号
    chinese_qi: Regex::new(r"第\s*(\d{5,8})\s*期").expect("期数正则"),
    // "... - 12 [WebRip" 这类 fansub 写法
    dash_episode: Regex::new(r"\s-\s(\d{1,4})(?:\s|\[|$)").expect("连字符集号正则"),
    // 只有集号、没有季号：`.E01.` / `EP03` / `银魂2E01`。
    // 剧场版被拆成多段时很常见（`辉夜…初吻不会结束.E01.mkv`），
    // 这种文件必须被识别成「有集号」，否则会被当成花絮。
    // E 前面不强制分隔符：`银魂2E01.mp4` 这种紧贴标题的写法同样要认。
    episode_only: Regex::new(r"(?i)(?:^|[\s._\-\[\(])?(?:e|ep|episode)\s*0*(\d{1,4})(?:[\s._\-\]\)]|$)")
        .expect("纯集号正则"),
    // 括号里的年份：(2015) （2015） .2015. 以及末尾的 .2024；也认「～2025・春」这类副标题年份。
    year: Regex::new(r"[.\s_\(（\[～・]((?:19|20)\d{2})(?:[\)）\].\s_～・]|$)")
        .expect("年份正则"),
    // 年份区间：「生活大爆炸（2007-2018）」取起始年。
    year_range: Regex::new(r"[\(（\[]?\s*((?:19|20)\d{2})\s*[-–—~至到]\s*((?:19|20)\d{2})\s*[\)）\]]?")
        .expect("年份区间正则"),
    // [S01E05] 形式的方括号季集
    bracket_season_episode: Regex::new(r"(?i)\[\s*(?:s(\d{1,2}))?[\s._-]*(?:e|ep)(\d{1,4})\s*\]")
        .expect("方括号季集正则"),
    // 清晰度标记
    quality: Regex::new(r"(?i)\b(4320p|2160p|1440p|1080p|1080i|720p|576p|480p|4k|8k)\b")
        .expect("清晰度正则"),
    // 方括号分组：[Nekomoe kissaten]
    bracket_group: Regex::new(r"\[[^\]]*\]").expect("方括号正则"),
    // 开头的年份，如 "1993 听见涛声"
    leading_year: Regex::new(r"^(?:19|20)\d{2}[.\s_-]+").expect("开头年份正则"),
    // 目录名是季号：S05 / SE05 / S05-S09 / Season 2
    dir_season: Regex::new(r"(?i)^(?:s|se|season\s*)0*(\d{1,2})(?:\s*[-–—~]\s*(?:s|se)?0*\d{1,2})?(?:\s.*)?$")
        .expect("目录季号正则"),
    // 目录名是中文季号：第一季 / 第05季
    dir_season_cn: Regex::new(r"^第\s*([0-9一二三四五六七八九十]+)\s*季").expect("中文目录季号正则"),
    // 季号在目录任意位置：`2015.07 某作品 第二季`、`[字幕组][某作品][第二季][合集]`。
    // 不匹配 `第1-2季` 这类区间（数字后紧跟的不是「季」）。
    dir_season_cn_any: Regex::new(r"第\s*([0-9一二三四五六七八九十]+)\s*季")
        .expect("中文目录季号任意位置正则"),
    // 英文季号嵌在目录中间：`某作品 Season 2`、`[Group][Title S2]`。
    // 前后要求分隔符或首尾，避免命中 `S01E01` 或 `Nonstop` 里的字母。
    dir_season_en_any: Regex::new(
        r"(?i)(?:^|[\s._\-\[\(（])(?:season\s*|s)0*(\d{1,2})(?:$|[\s._\]\)）])",
    )
    .expect("英文目录季号任意位置正则"),
});

/// 解析文件名（不含扩展名，也不含目录）。
///
/// **标题只取自文件名**：网盘整理后文件名是 `名称.年份.SxxExx.清晰度`，
/// 目录名常是简称、别名或罗马音（「死侍3」「GirlsBandCry」），不该影响搜刮。
///
/// `dir_name` 仅用于两件文件名无法提供的信息：
/// - **季号**：`生活大爆炸/SE05/07.mkv` 里季号只存在于目录上；
/// - **年份**：文件名完全没有年份时才兜底。
pub fn parse(file_name: &str, dir_name: Option<&str>) -> ParsedName {
    let stem = strip_extension(file_name);
    let normalized = normalize(&stem);

    let mut parsed = ParsedName::default();

    // 1) 季集：优先带季号的规则，避免「S00E02」这类特别篇被误判。
    if let Some(caps) = PATTERNS.season_episode.captures(&normalized) {
        parsed.season = caps.get(1).and_then(|m| m.as_str().parse().ok());
        parsed.episode = caps.get(2).and_then(|m| m.as_str().parse().ok());
    } else if let Some(caps) = PATTERNS.bracket_season_episode.captures(&normalized) {
        parsed.season = caps.get(1).and_then(|m| m.as_str().parse().ok());
        parsed.episode = caps.get(2).and_then(|m| m.as_str().parse().ok());
    } else if let Some(caps) = PATTERNS.season_dot_episode.captures(&normalized) {
        // 「SE05.01」「S05-01」：季和集都写在文件名里。
        parsed.season = caps.get(1).and_then(|m| m.as_str().parse().ok());
        parsed.episode = caps.get(2).and_then(|m| m.as_str().parse().ok());
    } else if let Some(caps) = PATTERNS.chinese_season_episode.captures(&normalized) {
        parsed.season = caps.get(1).and_then(|m| m.as_str().parse().ok());
        parsed.episode = caps.get(2).and_then(|m| m.as_str().parse().ok());
    } else if PATTERNS.chinese_qi.is_match(&normalized) {
        // 综艺的「第20240830期」是播出日期：季集无从判断，保持为空，
        // 集数交给调用方按文件顺序赋值。
        parsed.title = clean_title(&normalized, &[]);
    } else if let Some(caps) = PATTERNS.chinese_episode_only.captures(&normalized) {
        parsed.episode = caps.get(1).and_then(|m| m.as_str().parse().ok());
    } else if let Some(caps) = PATTERNS.episode_only.captures(&normalized) {
        // 「名称.E01.mkv」：只有集号没有季号。
        // 季号留空，交给调用方按所在目录/作品兜底。
        parsed.episode = caps.get(1).and_then(|m| m.as_str().parse().ok());
    } else if let Some(caps) = PATTERNS.dash_episode.captures(&normalized) {
        parsed.episode = caps.get(1).and_then(|m| m.as_str().parse().ok());
    } else if let Some(episode) = fansub_bracket_episode(&normalized) {
        // 「[组名][作品名][06][1080p]」：方括号里的纯数字是集号。
        parsed.episode = Some(episode);
    } else if let Some(episode) = bare_episode_number(&normalized) {
        // 文件名本身就是 "01" / "第12话"，此时无法从文件名得到标题。
        parsed.episode = Some(episode);
    } else if let Some(episode) = trailing_episode_number(&normalized) {
        // 「银魂-三叶篇01.mp4」：数字紧贴中文标题，前面没有分隔符。
        parsed.episode = Some(episode);
    }

    // 文件名没写季号时，从目录层级补：`生活大爆炸/SE05/xxx.mkv` 的季号在目录上。
    // 这是唯一保留的「必须依赖目录」的信息——文件名里物理上不存在。
    if parsed.season.is_none() {
        parsed.season = dir_name.and_then(season_from_dir);
    }

    parsed.quality = PATTERNS
        .quality
        .captures(&normalized)
        .and_then(|caps| caps.get(1))
        .map(|m| m.as_str().to_lowercase());

    // 2) 年份：文件名优先，目录名只在文件名没有年份时兜底。
    parsed.year = PATTERNS
        .year
        .captures(&normalized)
        .and_then(|caps| caps.get(1))
        .and_then(|m| m.as_str().parse().ok())
        .or_else(|| dir_name.and_then(year_from_dir));

    // 3) 标题：只看文件名。
    //
    // 清洗后只剩字幕组名（`[Nekomoe kissaten][GIRLS BAND CRY][13][1080p]`
    // 会得到 "Nekomoe kissaten"）时，退到方括号里的作品名——仍然来自文件名。
    let from_file = clean_title(&normalized, &[]);
    parsed.title = if is_meaningful_title(&from_file) && !is_likely_group_name(&from_file) {
        from_file
    } else {
        bracket_title_candidate(&normalized).unwrap_or(from_file)
    };

    parsed
}

/// 目录名是不是季号（`SE01`、`S1`、`第2季`、`Season 3`），是则返回季号。
///
/// 网盘里常见「生活大爆炸/SE05/xxx.mkv」，季号只在目录上，
/// 文件名里只有集号。缺了这一步，所有季都会被塞进第 1 季。
fn season_from_dir(dir_name: &str) -> Option<i64> {
    // 季号可能出现在路径的任意一层：`极道鲜师（2002）/S1-S3/第二季/特典`。
    // 从最内层往外找，最贴近文件的目录优先（`S1-S3/第二季` 应取 2 而不是 1）。
    for layer in dir_name
        .split(['/', '\\'])
        .filter(|part| !part.trim().is_empty())
        .rev()
    {
        let normalized = normalize(layer);
        let layer = normalized.trim();
        if let Some(caps) = PATTERNS.dir_season_cn_any.captures(layer) {
            if let Some(season) = caps.get(1).and_then(|m| chinese_number(m.as_str())) {
                return Some(season);
            }
        }
        if let Some(caps) = PATTERNS
            .dir_season
            .captures(layer)
            .or_else(|| PATTERNS.dir_season_en_any.captures(layer))
        {
            if let Some(season) = caps.get(1).and_then(|m| m.as_str().parse().ok()) {
                return Some(season);
            }
        }
    }
    None
}

/// 中文数字转阿拉伯数字（只覆盖季号会用到的范围）。
fn chinese_number(value: &str) -> Option<i64> {
    if let Ok(number) = value.parse::<i64>() {
        return Some(number);
    }
    if value.is_empty() {
        return None;
    }

    // 逐字解析：`二` → 2、`十二` → 12、`二十` → 20、`二十一` → 21。
    let mut total = 0i64;
    let mut current = 0i64;
    let mut saw_ten = false;

    for ch in value.chars() {
        match ch {
            // 注意：中文数字的码位不连续（二 U+4E8C 大于 九 U+4E5D），
            // 不能用字符区间匹配。
            '一' | '二' | '三' | '四' | '五' | '六' | '七' | '八' | '九' => {
                current = "一二三四五六七八九"
                    .chars()
                    .position(|c| c == ch)
                    .map(|index| index as i64 + 1)
                    .unwrap_or(0);
            }
            '十' => {
                // 「十二」：十前面没有数字时按 1 算。
                if current == 0 {
                    current = 1;
                }
                total += current * 10;
                current = 0;
                saw_ten = true;
            }
            _ => return None,
        }
    }

    if !saw_ten {
        // 纯个位：「三」→ 3。
        return Some(current);
    }
    Some(total + current)
}

/// 判断标题是否只是字幕组名：短、纯拉丁、且常见于方括号开头。
fn is_likely_group_name(title: &str) -> bool {
    if title.is_empty() || contains_cjk(title) {
        return false;
    }
    let words: Vec<&str> = title.split_whitespace().collect();
    // 组名通常 1-2 个词，且整串不超过 20 字符。
    words.len() <= 2 && title.chars().count() <= 20
}

/// 标题里是否包含中日韩字符。用来判断文件名是原生标题还是罗马音。
fn contains_cjk(value: &str) -> bool {
    value.chars().any(|ch| {
        matches!(ch as u32,
            0x3040..=0x30ff      // 日文假名
            | 0x3400..=0x4dbf    // CJK 扩展 A
            | 0x4e00..=0x9fff    // CJK 基本区
            | 0xac00..=0xd7af    // 韩文
            | 0xf900..=0xfaff    // CJK 兼容
        )
    })
}

/// 从方括号里挑出真正的作品名（fansub 的 `[组名][作品名][06]`）。
///
/// 组名往往全大写或很短（`[LoliHouse]`、`[MAI]`、`[DBD-Raws]`、`[Nekomoe kissaten]`），
/// 作品名通常是混合大小写的完整标题。这里优先排除疑似组名的候选，
/// 再在剩下的里面取最长的；排除纯数字与画质词。
fn bracket_title_candidate(value: &str) -> Option<String> {
    let raw: Vec<String> = PATTERNS
        .bracket_group
        .find_iter(value)
        .map(|mat| mat.as_str().trim_matches(['[', ']']).trim().to_owned())
        .filter(|inner| {
            !inner.is_empty()
                && !inner.chars().all(|ch| ch.is_ascii_digit())
                && !is_quality_token(inner)
                && inner.chars().filter(|ch| ch.is_alphabetic()).count() >= 3
        })
        .collect();

    // 先排除疑似组名的候选（短、纯拉丁、1-2 个词）。
    let mut candidates: Vec<String> = raw
        .iter()
        .filter(|inner| !is_likely_group_name(inner))
        .cloned()
        .collect();
    // 全都疑似组名时退回全集，至少给个结果。
    if candidates.is_empty() {
        candidates = raw;
    }

    // 更长的更可能是作品名；相同长度取靠后的（组名一般在最前）。
    candidates.sort_by_key(|item| item.chars().count());
    candidates.pop()
}

/// 判断标题是否可用作搜刮输入：非空、非纯数字、不是纯噪声词。
fn is_meaningful_title(value: &str) -> bool {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return false;
    }
    if trimmed.chars().all(|ch| ch.is_ascii_digit()) {
        return false;
    }
    // 只有括号残留或标点也算无效。
    if trimmed
        .chars()
        .all(|ch| ch.is_whitespace() || ".-_[]()（）【】".contains(ch))
    {
        return false;
    }
    // 目录常常按季分文件夹：「第一季」「Season 2」「S01」，这些不是作品名。
    if is_season_label(trimmed) {
        return false;
    }
    true
}

/// 是否为「第X季」「Season 2」「S01」「S05-S09」这类纯季号标签。
fn is_season_label(value: &str) -> bool {
    let trimmed = value.trim();
    if PATTERNS.dir_season.is_match(trimmed) || PATTERNS.dir_season_cn.is_match(trimmed) {
        return true;
    }
    let patterns = [
        r"^第\s*[0-9一二三四五六七八九十]+\s*季$",
        r"(?i)^season\s*\d+$",
        r"(?i)^s\d{1,2}$",
        r"^[0-9]+\s*$",
    ];
    patterns.iter().any(|pattern| {
        Regex::new(pattern)
            .map(|regex| regex.is_match(trimmed))
            .unwrap_or(false)
    })
}

/// 供分组逻辑复用：目录名清洗后是否为纯季号标签（`第二季（2015）` 也算）。
pub fn is_season_label_value(value: &str) -> bool {
    let cleaned = clean_dir_title(value);
    if is_season_label(cleaned.trim()) {
        return true;
    }
    // 「民王第一季」「破事精英第二季」：去掉季号后只剩作品名，说明是季目录而非独立作品。
    let stripped = clean_dir_title(&strip_season_suffix(&cleaned));
    stripped.trim().is_empty() || is_season_label(stripped.trim())
}

/// 去掉结尾的季号词（保留其余文字）：`民王第一季` → `民王`。
fn strip_season_suffix(value: &str) -> String {
    let pattern = Regex::new(r"(?i)[\s._-]*(?:第\s*[0-9一二三四五六七八九十]+\s*季|season\s*\d{1,2}|s\d{1,2})$")
        .expect("季后缀正则");
    pattern.replace(value, "").into_owned()
}

/// 搜刮查询词是否为纯结构词（`SP`、`特典`、`第二季`、`影版`、`Season 1`）。
///
/// 这类词不是作品名，拿去搜 TMDB 只会命中同名杂项（「第二季」→「第二代」）。
/// 作品信息现在取自作品文件夹，结构词只作为季集/花絮判断的依据。
pub fn is_structure_query(value: &str) -> bool {
    let trimmed = value.trim().to_lowercase();
    if trimmed.is_empty() {
        return true;
    }
    const WORDS: &[&str] = &[
        "sp", "ova", "oad", "pv", "cm", "ncop", "nced", "menu", "trailer", "extras",
        "specials", "movie", "movies", "tv", "season", "特典", "特典映像", "映像特典",
        "特别篇", "特別篇", "番外", "番外篇", "花絮", "预告", "预告片", "彩蛋", "影版",
        "剧场版", "劇場版", "电影版", "電影版", "映画", "sp特典", "特典sp",
    ];
    if WORDS.contains(&trimmed.as_str()) {
        return true;
    }
    // 多个结构词组成的短语（`影版 SP`）也算结构词：拆分后每一项都是结构词。
    let parts: Vec<&str> = trimmed
        .split(|ch: char| ch.is_whitespace() || matches!(ch, '/' | '.' | '_' | '-'))
        .filter(|part| !part.is_empty())
        .collect();
    if parts.len() > 1
        && parts
            .iter()
            .all(|part| WORDS.contains(part) || is_structure_query(part))
    {
        return true;
    }
    let patterns = [
        r"(?i)^第\s*[0-9一二三四五六七八九十]+\s*[季集期话話]$",
        r"(?i)^season\s*\d{1,2}$",
        r"(?i)^s\d{1,2}(e\d{1,4})?$",
        r"^\d{1,2}\s*[-~–—]\s*\d{1,2}\s*季$",
        r"^\d{1,4}$",
    ];
    patterns.iter().any(|pattern| {
        Regex::new(pattern)
            .map(|regex| regex.is_match(trimmed.as_str()))
            .unwrap_or(false)
    })
}

/// 是否为分类目录名（「电影」「剧集」「动画」…），这类名字不是作品名。
///
/// 保留给调用方做路径推断；新的搜刮逻辑只用文件名，不再依赖它。
#[allow(dead_code)]
pub fn is_category_dir(value: &str) -> bool {
    let trimmed = value.trim();
    const CATEGORY_WORDS: &[&str] = &[
        "电影",
        "剧集",
        "电视剧",
        "动画",
        "动漫",
        "番剧",
        "综艺",
        "纪录片",
        "演唱会",
        "其他",
        "影片",
        "未分类",
        "movie",
        "movies",
        "tv",
        "series",
        "anime",
        "variety",
        "documentary",
        "concert",
    ];
    let lower = trimmed.to_lowercase();
    CATEGORY_WORDS.iter().any(|word| lower == *word)
}

/// 去掉扩展名。只处理最后一个点，且要求后缀像扩展名（2-5 位字母数字）。
fn strip_extension(name: &str) -> String {
    match name.rsplit_once('.') {
        Some((stem, ext))
            if !stem.is_empty()
                && (2..=5).contains(&ext.len())
                && ext.chars().all(|ch| ch.is_ascii_alphanumeric()) =>
        {
            stem.to_owned()
        }
        _ => name.to_owned(),
    }
}

/// 统一全角符号、去掉零宽字符，降低后续正则的复杂度。
fn normalize(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            // 零宽字符（网盘目录里常见 U+200E 等）直接丢弃。
            '\u{200b}'..='\u{200f}' | '\u{feff}' => {}
            // 全角冒号/问号归一化，便于标题匹配。
            '：' => out.push(':'),
            '？' => out.push('?'),
            other => out.push(other),
        }
    }
    out
}

/// 目录名是否在说「这里放的是电影」：`剧场版`、`电影版`、`映画`、`Movies`。
///
/// 剧集库里常用子目录区分正片和剧场版
///（`银魂（2006）/剧场版/…`、`/电影版/…`），这是比文件名更可靠的信号。
pub fn is_movie_dir(dir: &str) -> bool {
    dir.split(['/', '\\']).any(|part| {
        let lower = part.to_lowercase();
        ["剧场版", "劇場版", "电影版", "電影版", "映画", "movie", "movies", "films"]
            .iter()
            .any(|keyword| lower.contains(keyword))
    })
}

/// 剥掉首尾的「剧场版」标记：罗马音 Gekijouban、英文 Movie、中文剧场版等。
///
/// 这些词是发布命名习惯，不是条目的正式名称；搜索接口往往不索引
/// 罗马音别名，留着前缀整串查询就是 0 条结果。
pub fn strip_movie_markers(value: &str) -> Option<String> {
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

/// 该文件的年份。
///
/// 文件名优先；文件名没有年份时取**最内层**目录的年份
/// （`银魂（2006）/电影版/…(2017)` 应取 2017）。
pub fn year_from_dir(dir: &str) -> Option<i64> {
    dir.split(['/', '\\'])
        .filter(|part| !part.trim().is_empty())
        .rev()
        .find_map(year_from_dir_layer)
}

/// 单个目录层里的年份。
fn year_from_dir_layer(layer: &str) -> Option<i64> {
    let normalized = normalize(layer);
    // 年份区间取起始年：「生活大爆炸（2007-2018）」是 2007 年首播。
    if let Some(caps) = PATTERNS.year_range.captures(&normalized) {
        return caps.get(1).and_then(|m| m.as_str().parse().ok());
    }
    if let Some(caps) = PATTERNS.year.captures(&normalized) {
        return caps.get(1).and_then(|m| m.as_str().parse().ok());
    }
    // 年份紧贴标题末尾且没有括号，如「康斯坦丁2005」。
    let trimmed = normalized.trim();
    let bytes = trimmed.as_bytes();
    if bytes.len() >= 5 && bytes[bytes.len() - 4..].iter().all(u8::is_ascii_digit) {
        if let Ok(year) = trimmed[trimmed.len() - 4..].parse::<i64>() {
            if (1900..=2100).contains(&year) {
                return Some(year);
            }
        }
    }
    None
}

/// 目录名清洗成标题：去掉年份（区间）、括号内容、季号与「全N集」这类标记。
///
/// 网盘目录名常带一堆搜刮无关的后缀，例如
///
/// ```text
/// 生活大爆炸（2007-2018）              → 生活大爆炸
/// 不便的便利屋 不便な便利屋（电视剧版+SP） → 不便的便利屋 不便な便利屋
/// 宽松世代又如何（2016 全10集)          → 宽松世代又如何
/// 校对女孩河野悦子（2016）               → 校对女孩河野悦子
/// ```
///
/// 这些后缀会直接把 TMDB 搜索打成 0 结果，因此必须剥掉。
pub fn clean_dir_title(dir: &str) -> String {
    let normalized = normalize(dir);
    let mut value = normalized.clone();

    // 目录名常带排序前缀：「01.化物语」「07 垃圾场决战」「04.辉夜…」。
    // 前缀是编号不是片名，剥掉后副标题判断和搜刮才稳定。
    let ordinal_prefix =
        Regex::new(r"^\d{1,2}\s*[.、．]\s*|^\d{1,2}\s+").expect("序号前缀");
    value = ordinal_prefix.replace(&value, "").into_owned();
    // 「2018.08 剧场版 …」「2013.01 …」：日期前缀同样是排序/归档标记。
    let date_prefix =
        Regex::new(r"^(?:19|20)\d{2}(?:[.\-]\d{1,2})?\s+").expect("日期前缀");
    value = date_prefix.replace(&value, "").into_owned();
    // 「番外短篇-」「特别篇：」这类标签前缀不是片名的一部分。
    let tag_prefix = Regex::new(r"^(?:番外短篇|番外篇|特别篇|特典)\s*[-:：]\s*").expect("标签前缀");
    value = tag_prefix.replace(&value, "").into_owned();

    // 括号内容整段去掉：既包括【高清】这类标记，也包括（电视剧版+SP）这类修饰。
    for (open, close) in [('【', '】'), ('[', ']'), ('（', '）'), ('(', ')')] {
        while let Some(start) = value.find(open) {
            if let Some(end_rel) = value[start..].find(close) {
                let end = start + end_rel + close.len_utf8();
                value.replace_range(start..end, " ");
            } else {
                // 括号没闭合：只删掉半边，保留后面的文字。
                value.replace_range(start..start + open.len_utf8(), " ");
                break;
            }
        }
    }

    // 年份区间（2007-2018）要先于单个年份处理，否则会留下「-2018」。
    while let Some(mat) = PATTERNS.year_range.find(&value) {
        let range = mat.start()..mat.end();
        value.replace_range(range, " ");
    }

    // 去掉年份：可能出现多次，且末尾裸年份没有分隔符。
    while let Some(caps) = PATTERNS.year.captures(&value) {
        let Some(mat) = caps.get(0) else { break };
        let range = mat.start()..mat.end();
        value.replace_range(range, " ");
    }
    value = strip_trailing_year(&value);
    // 「康斯坦丁2005」：年份紧贴标题，没有分隔符。

    // 「全10集」「共12期」「10集全」这类集数标记，不是作品名的一部分。
    let episode_count =
        Regex::new(r"(?i)(?:全|共)?\s*\d{1,4}\s*[集期话話]\s*(?:全|完结)?|(?:全|共)\s*\d{1,4}\s*[集期话話]?")
            .expect("集数标记正则");
    value = episode_count.replace_all(&value, " ").into_owned();

    // 去掉季号标记
    let season_suffix = Regex::new(r"(?i)[\s._-]*S\d{1,2}(?:E\d{1,4})?\b").expect("季号后缀");
    value = season_suffix.replace_all(&value, " ").into_owned();

    // 「辣味英雄传 1-2季」「第一季（2015）」这类季范围标注不是片名的一部分。
    let season_range = Regex::new(r"[\s._-]*\d{1,2}\s*[-~–—]\s*\d{1,2}\s*[季期]")
        .expect("季范围正则");
    value = season_range.replace_all(&value, " ").into_owned();
    let season_word = Regex::new(r"(?i)[\s._-]*(?:第\s*[0-9一二三四五六七八九十]+\s*季|season\s*\d{1,2})$")
        .expect("季词正则");
    value = season_word.replace_all(&value, " ").into_owned();

    value = value.replace(['(', ')', '（', '）', '[', ']'], " ");

    // 清晰度与内嵌/外挂字幕标注：`内嵌简中字幕 4K`、`1080P`，目录名里也很常见。
    let dir_noise = Regex::new(
        r"(?i)(内嵌|外挂|简中|繁中|简体|繁體|中字|字幕|国语|粤语|双语|無修|无修|修正)+|(\d{3,4}[pPiI]|\b4[kK]\b|\b8[kK]\b)|(x26[45]|h\.?26[45]|hevc|avc)",
    )
    .expect("目录噪声正则");
    value = dir_noise.replace_all(&value, " ").into_owned();

    collapse_spaces(&value)
}

/// 去掉紧贴标题末尾的裸年份，返回（清洗后标题, 年份）。
///
/// 不默认启用：「请回答1988」「唐探1900」里的数字是片名本身，
/// 直接剥掉会搜不到。只在「原样搜索失败」时用它重试一次
/// （「康斯坦丁2005」→「康斯坦丁」）。
pub fn split_trailing_year(value: &str) -> Option<(String, i64)> {
    let trimmed = value.trim_end_matches(['.', '_', '-', ' ']);
    let bytes = trimmed.as_bytes();
    if bytes.len() <= 4 || !bytes[bytes.len() - 4..].iter().all(u8::is_ascii_digit) {
        return None;
    }
    let year: i64 = trimmed[trimmed.len() - 4..].parse().ok()?;
    if !(1970..=2035).contains(&year) {
        return None;
    }
    let head = &trimmed[..trimmed.len() - 4];
    if head.chars().filter(|ch| contains_cjk(&ch.to_string())).count() < 2 {
        return None;
    }
    Some((head.trim().to_owned(), year))
}

/// 清洗标题：去掉方括号分组、年份、季集、清晰度等标记。
fn clean_title(normalized: &str, extra_remove: &[&str]) -> String {
    // fansub 写法：[LoliHouse] Title - 12 [WebRip 1080p]
    // 取最长的方括号内容作为标题候选（通常是组名后面的正片名）。
    let brackets: Vec<&str> = PATTERNS
        .bracket_group
        .find_iter(normalized)
        .map(|m| m.as_str())
        .collect();

    let mut value;

    // 方括号后面/前面还有真正的标题时，一律以方括号外的文字为准
    // （`银魂剧场版01：新译红樱篇[LAC字幕组1080P]` → `银魂剧场版01：新译红樱篇`）。
    // 只有方括号、没有外部文字时，才从方括号里挑作品名
    //（`[组名][作品名][06][1080p]`）。
    if !brackets.is_empty() {
        let outside = PATTERNS.bracket_group.replace_all(normalized, " ");
        let outside_title = clean_title_core(&outside);
        value = if outside_title.is_empty() {
            bracket_title_candidate(normalized).unwrap_or_else(|| clean_title_core(normalized))
        } else {
            outside_title
        };
    } else {
        value = clean_title_core(normalized);
    }

    for token in extra_remove {
        value = value.replace(token, " ");
    }

    collapse_spaces(&value)
}

/// 常规标题清洗：剥掉年份、季集、清晰度和常见压制标记。
fn clean_title_core(value: &str) -> String {
    let mut out = normalize(value);

    // 去掉季集标记（含其后的扩展描述）。
    for regex in [
        &PATTERNS.season_episode,
        &PATTERNS.bracket_season_episode,
        &PATTERNS.season_dot_episode,
        &PATTERNS.chinese_season_episode,
        &PATTERNS.chinese_episode_only,
        &PATTERNS.chinese_qi,
        &PATTERNS.episode_only,
        &PATTERNS.dash_episode,
    ] {
        if let Some(mat) = regex.find(&out) {
            let range = mat.start()..mat.end();
            out.replace_range(range, " ");
        }
    }

    // 去掉清晰度及其后所有内容（"1080p.mp4"、"2160p.HDR"、"1080p.Blu-ray.x265"）。
    if let Some(mat) = PATTERNS.quality.find(&out) {
        out.truncate(mat.start());
    }

    // 去掉年份标记：可能出现多次（标题里和末尾各一次），循环处理。
    while let Some(caps) = PATTERNS.year.captures(&out) {
        let Some(mat) = caps.get(0) else { break };
        let range = mat.start()..mat.end();
        out.replace_range(range, " ");
    }

    // 去掉常见压制/来源标记。
    let noise = Regex::new(
        r"(?i)\b(blu-?ray|bdrip|web-?dl|webrip|hdtv|remux|hevc|x265|x264|h\.?264|h\.?265|aac|ac3|ddp?5?\.?1?|flac|10bit|8bit|hdr10?|dolby\s*vision|chs|cht|eng|jpsc|gb|big5|ass|srt|sub|内嵌|中字|双语|国语|粤语)\b",
    )
    .expect("噪声词正则");
    out = noise.replace_all(&out, " ").into_owned();

    // 「中文名.英文原名.SxxExx.压制组」只保留开头的中文名。
    out = cut_after_leading_cjk(&out);

    // 去掉残留的年份片段（如 ".2024" 后面没有分隔符的情况）。
    out = strip_trailing_year(&out);

    // 去掉残留的集号尾巴（「日常系的异能战斗12」）；仅在文件名没有季集标记时才做，
    // 避免把标题里的数字误删。
    out = strip_trailing_episode_number(&out);

    collapse_spaces(&out)
}

/// 「中文标题.英文原名.发布信息」只保留开头的中文标题。
///
/// 例如 `老爸老妈的浪漫史.How.I.Met.Your.Mother.S05E01...`；
/// 只在中文段后的分隔符**紧跟拉丁字母**时截断，
/// 因此不会误伤「请回答1988」「爱情公寓 5」「3年A班」。
///
/// 关键限制：拉丁部分必须**像发布信息**（多词，或含压制/来源词）才截。
/// `路人女主的养成方法 Fine.2019.mkv` 里的 `Fine` 是片名的一部分
/// （TMDB 条目就叫「路人女主的养成方法 Fine」），截掉就搜不到了。
fn cut_after_leading_cjk(value: &str) -> String {
    let Some((latin_at, _)) = value.char_indices().find(|(_, ch)| ch.is_ascii_alphabetic()) else {
        return value.to_owned();
    };
    let Some(sep_at) = value[..latin_at].rfind(['.', ' ', '_', '-']) else {
        return value.to_owned();
    };
    let prefix = value[..sep_at].trim();
    let cjk = prefix.chars().filter(|ch| is_cjk(*ch)).count();
    if cjk < 2 || prefix.chars().any(|ch| ch.is_ascii_alphabetic()) {
        return value.to_owned();
    }

    // 拉丁段本身：`How.I.Met.Your.Mother` 是多词，`Fine` 是单词。
    let latin_tail = value[latin_at..].trim();
    let words = latin_tail
        .split(|ch: char| !ch.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .count();
    let looks_like_release = words >= 2 || contains_release_marker(latin_tail);
    if !looks_like_release {
        return value.to_owned();
    }

    prefix.to_owned()
}

/// 是否像发布/压制信息（分辨率、编码、字幕组等）。
fn contains_release_marker(value: &str) -> bool {
    let lower = value.to_lowercase();
    [
        "1080p", "2160p", "720p", "480p", "4k", "webrip", "web-dl", "webdl", "bdrip", "bluray",
        "blu-ray", "hdtv", "x264", "x265", "hevc", "265", "264", "aac", "ac3", "flac", "10bit",
        "8bit", "hdr", "yts", "yify", "rarbg", "hdrip",
    ]
    .iter()
    .any(|marker| lower.contains(marker))
}

/// 中日韩字符判断（与搜刮标题的「原生标题」语义一致）。
pub fn is_cjk(ch: char) -> bool {
    matches!(
        ch as u32,
        0x3040..=0x30ff | 0x3400..=0x4dbf | 0x4e00..=0x9fff | 0xac00..=0xd7af | 0xf900..=0xfaff
    )
}

/// 去掉末尾的 4 位年份，且必须紧跟分隔符（`.2024` / ` 2024`）。
///
/// 不能直接按字节切：中文字符是多字节，`split_at(len-4)` 会落在字符中间 panic。
/// 而且「请回答1988」这类标题里的数字不是年份，必须要求前一个字符是分隔符。
fn strip_trailing_year(value: &str) -> String {
    let trimmed = value.trim_end_matches(['.', '_', '-', ' ']);
    let bytes = trimmed.as_bytes();
    if bytes.len() < 5 {
        return value.to_owned();
    }
    let tail = &bytes[bytes.len() - 4..];
    if !tail.iter().all(u8::is_ascii_digit) {
        return value.to_owned();
    }
    // 前一个字符必须是分隔符，否则说明数字是标题的一部分（「请回答1988」）。
    let separator = trimmed[..trimmed.len() - 4].chars().next_back();
    let is_separator = matches!(
        separator,
        Some('.' | '_' | '-' | ' ' | '(' | '（' | '【' | '[' | '～' | '・')
    );
    if !is_separator {
        return value.to_owned();
    }
    if let Ok(year) = trimmed[trimmed.len() - 4..].parse::<i64>() {
        if (1900..=2100).contains(&year) {
            return trimmed[..trimmed.len() - 4]
                .trim_end_matches(['.', '_', '-', ' '])
                .to_owned();
        }
    }
    value.to_owned()
}

fn is_quality_token(value: &str) -> bool {
    let lower = value.to_lowercase();
    ["1080p", "2160p", "720p", "480p", "4k", "8k", "hdr"]
        .iter()
        .any(|token| lower.contains(token))
}

/// 文件名整体就是一个集号：`01`、`EP12`、`12话`。
fn bare_episode_number(value: &str) -> Option<i64> {
    let trimmed = value.trim();
    if let Ok(number) = trimmed.parse::<i64>() {
        return Some(number);
    }
    let pattern = Regex::new(r"(?i)^(?:ep?|episode)?\s*0*(\d{1,4})(?:\s*[集话話])?$").ok()?;
    pattern
        .captures(trimmed)
        .and_then(|caps| caps.get(1))
        .and_then(|m| m.as_str().parse().ok())
}

/// 从 fansub 的方括号分组里取集号：`[组名][作品名][06][1080p][JPSC]`。
///
/// 只接受 1-4 位纯数字的方括号内容，并排除 1080/2160 这类清晰度数字。
fn fansub_bracket_episode(value: &str) -> Option<i64> {
    let brackets = PATTERNS.bracket_group.find_iter(value);
    for mat in brackets {
        let inner = mat.as_str().trim_matches(['[', ']']).trim();
        if inner.is_empty() || inner.len() > 4 {
            continue;
        }
        if !inner.chars().all(|ch| ch.is_ascii_digit()) {
            continue;
        }
        let Ok(number) = inner.parse::<i64>() else {
            continue;
        };
        // 720/1080/2160 这类是分辨率，不是集号。
        if matches!(number, 480 | 576 | 720 | 1080 | 1440 | 2160 | 4320) {
            continue;
        }
        if number > 0 {
            return Some(number);
        }
    }
    None
}

/// 文件名是否只由字幕/音轨等附属文件构成（`.ass`、`.scr`、`.nfo`）。
///
/// 注意：这里看的是原始文件名，因为 `strip_extension` 会剥掉扩展名。
#[allow(dead_code)]
pub fn is_sidecar_file(file_name: &str) -> bool {
    let lower = file_name.to_lowercase();
    let Some((_, ext)) = lower.rsplit_once('.') else {
        return false;
    };
    matches!(
        ext,
        "ass" | "ssa" | "srt" | "sub" | "idx" | "sup" | "vtt" | "nfo" | "txt" | "jpg" | "png"
            | "torrent" | "!qb"
    )
}

/// 取「紧贴中文标题的尾集号」：`银魂-三叶篇01.mp4` → 1。
///
/// 这类命名很常见（`某剧02.mkv`），数字前没有任何分隔符，
/// 现有各条季集正则都要求分隔符，因此会漏掉。
/// 返回的集号与 `strip_trailing_episode_number` 剥掉的是同一个数字。
fn trailing_episode_number(title: &str) -> Option<i64> {
    let bytes = title.as_bytes();
    let mut digits_start = bytes.len();
    while digits_start > 0 && bytes[digits_start - 1].is_ascii_digit() {
        digits_start -= 1;
    }
    let digit_count = bytes.len() - digits_start;
    if !(1..=3).contains(&digit_count) || digits_start == 0 {
        return None;
    }
    let prefix = &title[..digits_start];
    let last = prefix.chars().next_back()?;
    if !contains_cjk(&last.to_string()) {
        return None;
    }
    if prefix.chars().filter(|ch| contains_cjk(&ch.to_string())).count() < 2 {
        return None;
    }
    title[digits_start..].parse().ok()
}

/// 去掉标题里残留的季集编号尾巴，如「日常系的异能战斗12」→「日常系的异能战斗」。
///
/// 只在结尾是 1-3 位数字、且前面是中文时生效，避免误伤「唐探1900」「F1」这类片名。
fn strip_trailing_episode_number(title: &str) -> String {
    let bytes = title.as_bytes();
    let mut digits_start = bytes.len();
    while digits_start > 0 && bytes[digits_start - 1].is_ascii_digit() {
        digits_start -= 1;
    }
    let digit_count = bytes.len() - digits_start;
    if !(1..=3).contains(&digit_count) || digits_start == 0 {
        return title.to_owned();
    }

    let prefix = &title[..digits_start];
    // 前面必须是中文字符；「唐探1900」的 1900 是 4 位，已被 digit_count 过滤。
    let last = prefix.chars().next_back();
    let Some(last) = last else {
        return title.to_owned();
    };
    if !contains_cjk(&last.to_string()) {
        return title.to_owned();
    }

    // 需要至少 2 个中文字符的标题，避免把「第1」之类误剥成空。
    if prefix.chars().filter(|ch| contains_cjk(&ch.to_string())).count() < 2 {
        return title.to_owned();
    }

    prefix.to_owned()
}

fn collapse_spaces(value: &str) -> String {
    value
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .trim_matches(['.', '_', '-', ' '])
        .trim()
        .to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_movie_with_year_and_quality() {
        let parsed = parse("奥本海默.2023.2160p.HDR.mkv", Some("奥本海默"));
        assert_eq!(parsed.title, "奥本海默");
        assert_eq!(parsed.year, Some(2023));
        assert_eq!(parsed.quality.as_deref(), Some("2160p"));
        assert!(!parsed.is_episode());
    }

    #[test]
    fn parses_movie_without_quality() {
        let parsed = parse("死侍与金刚狼.2024.mkv", Some("死侍3"));
        assert_eq!(parsed.title, "死侍与金刚狼");
        assert_eq!(parsed.year, Some(2024));
        assert!(!parsed.is_episode());
    }

    #[test]
    fn parses_movie_with_fullwidth_colon() {
        let parsed = parse("F1：狂飙飞车.2025.2160p.mp4", Some("F1"));
        assert_eq!(parsed.title, "F1:狂飙飞车");
        assert_eq!(parsed.year, Some(2025));
    }

    /// 中文名后面跟着英文原名/发布信息时，只取中文名。
    #[test]
    fn keeps_only_leading_chinese_title() {
        let parsed = parse(
            "老爸老妈的浪漫史.How.I.Met.Your.Mother.S05E01.Chi_Eng.WEBRip.AC3.1024X576.x264-YYeTs人人影视.mkv",
            None,
        );
        assert_eq!(parsed.title, "老爸老妈的浪漫史");
        assert_eq!(parsed.season, Some(5));
        assert_eq!(parsed.episode, Some(1));

        let parsed = parse("老友记重聚特辑.2021.HD1080p..mp4", None);
        assert_eq!(parsed.title, "老友记重聚特辑");

        // 数字是标题的一部分时不能截：「请回答1988」「爱情公寓 5」。
        assert_eq!(parse("请回答1988.2015.mkv", None).title, "请回答1988");
        assert_eq!(parse("爱情公寓 5.2020.mkv", None).title, "爱情公寓 5");
    }

    #[test]
    fn parses_episode_with_year() {
        let parsed = parse("请回答1988.2015.S01E20.mp4", Some("请回答1988‎ (2015)"));
        assert_eq!(parsed.title, "请回答1988");
        assert_eq!(parsed.year, Some(2015));
        assert_eq!(parsed.season, Some(1));
        assert_eq!(parsed.episode, Some(20));
    }

    #[test]
    fn parses_episode_without_year_using_dir() {
        let parsed = parse("花织同学转生后还是想打架.S01E11.mkv", Some("花织同学转生后还是想干架"));
        assert_eq!(parsed.title, "花织同学转生后还是想打架");
        assert_eq!(parsed.year, None);
        assert_eq!(parsed.season, Some(1));
        assert_eq!(parsed.episode, Some(11));
    }

    /// 「名称.E01.mkv」——只有集号、没有季号（剧场版被拆成多段时的常见写法）。
    ///
    /// 回归：辉夜「初吻不会结束」的 4 个文件因为识别不出集号，
    /// 全被当成花絮，根节点还被清掉了。
    #[test]
    fn parses_episode_letter_without_season() {
        let parsed = parse("辉夜大小姐想让我告白.初吻不会结束.E01.mkv", None);
        assert_eq!(parsed.title, "辉夜大小姐想让我告白.初吻不会结束");
        assert_eq!(parsed.episode, Some(1));
        assert_eq!(parsed.season, None);

        let parsed = parse("某剧场版.EP12.mp4", None);
        assert_eq!(parsed.episode, Some(12));
    }

    #[test]
    fn parses_specials_season_zero() {
        let parsed = parse("假面骑士-Kabuto.2006.S00E02.720p.mp4", Some("假面骑士-Kabuto"));
        assert_eq!(parsed.season, Some(0));
        assert_eq!(parsed.episode, Some(2));
        assert_eq!(parsed.year, Some(2006));
    }

    #[test]
    fn parses_fansub_bracket_episode() {
        let parsed = parse(
            "[Nekomoe kissaten][Seitokai ni mo Ana wa Aru!][06][1080p][JPSC].mp4",
            Some("脑洞学生会"),
        );
        assert_eq!(parsed.episode, Some(6));
        assert_eq!(parsed.quality.as_deref(), Some("1080p"));
        // 标题只取自文件名：方括号里的作品名（目录名不参与）。
        assert_eq!(parsed.title, "Seitokai ni mo Ana wa Aru!");
    }

    #[test]
    fn parses_fansub_dash_episode() {
        let parsed = parse(
            "[LoliHouse] Ponkotsu Fuuki Iin to Skirt-take - 12 [WebRip 1080p HEVC-10bit AAC SRTx2].mkv",
            Some("废柴风纪委员与裙子长度不合规的JK的故事"),
        );
        assert_eq!(parsed.episode, Some(12));
        // 目录名不再参与，标题来自文件名里的罗马音。
        assert_eq!(parsed.title, "Ponkotsu Fuuki Iin to Skirt-take");
    }

    #[test]
    fn parses_dbd_raws_episode() {
        let parsed = parse(
            "[DBD-Raws][Seto no Hanayome][01][1080P][BDRip][HEVC-10bit][FLAC].mkv",
            Some("濑户的花嫁"),
        );
        assert_eq!(parsed.episode, Some(1));
        assert_eq!(parsed.title, "Seto no Hanayome");
    }

    /// 文件名只有集号时没有任何标题信息：返回文件名本身，不再借用目录名。
    #[test]
    fn parses_bare_episode_number() {
        let parsed = parse("01.mp4", Some("SSSS.电光机王"));
        assert_eq!(parsed.episode, Some(1));
        // 目录名不参与；清洗后只剩集号，标题退化为文件名主干。
        assert_eq!(parsed.title, "01");
    }

    #[test]
    fn parses_chinese_episode() {
        let parsed = parse("喜人奇妙夜.第10期.mp4", Some("喜人奇妙夜第一季"));
        assert_eq!(parsed.episode, Some(10));
        assert_eq!(parsed.season, Some(1));
    }

    #[test]
    fn variety_date_episode_is_not_treated_as_episode_number() {
        // 「第20240830期」是播出日期，不应当成第 20240830 集。
        let parsed = parse("第20240830期喜人奇妙夜_第10期下.mp4", Some("喜人奇妙夜第一季"));
        assert!(
            parsed.episode.is_none() || parsed.episode == Some(10),
            "不应把日期当集号: {:?}",
            parsed.episode
        );
    }

    #[test]
    fn extracts_year_from_dir_variants() {
        assert_eq!(year_from_dir("请回答1988‎ (2015)"), Some(2015));
        assert_eq!(year_from_dir("校对女孩河野悦子（2016）"), Some(2016));
        assert_eq!(year_from_dir("康斯坦丁2005"), Some(2005));
        assert_eq!(year_from_dir("假面骑士-空我"), None);
    }

    #[test]
    fn subtitle_extension_is_not_stripped_as_video() {
        // .ass 不是视频；扩展名剥离后标题仍然可用。
        let parsed = parse("小林家的龙女仆-怕寂寞的龙.2025.1080p.ass", None);
        assert_eq!(parsed.year, Some(2025));
        assert!(!parsed.is_episode());
    }

    #[test]
    fn zero_width_chars_are_ignored() {
        let parsed = parse("请回答1988\u{200e}.2015.S01E01.mp4", Some("请回答1988\u{200e}"));
        assert_eq!(parsed.title, "请回答1988");
        assert_eq!(parsed.year, Some(2015));
        assert_eq!(parsed.episode, Some(1));
    }

    /// 目录名是季号标签时，标题仍来自文件名（不再向父目录借名字）。
    #[test]
    fn does_not_borrow_parent_dir_for_title() {
        // 实际目录形如「相反的你和我/第一季」，文件名是罗马音。
        let parsed = parse(
            "Seihantai.na.Kimi.to.Boku.S01E12.1080p.CR.WEB-DL.AAC.H.264.mkv",
            Some("相反的你和我/第一季"),
        );
        assert_eq!(parsed.title, "Seihantai.na.Kimi.to.Boku");
        assert_eq!(parsed.episode, Some(12));
    }

    /// 清洗后只剩组名时，改用方括号里的作品名——仍然来自文件名。
    #[test]
    fn group_name_is_skipped_for_bracket_title() {
        let parsed = parse(
            "[Nekomoe kissaten][GIRLS BAND CRY][13][1080p][JPSC].mp4",
            Some("Girls Band Cry"),
        );
        assert_eq!(parsed.title, "GIRLS BAND CRY");
        assert_eq!(parsed.episode, Some(13));
    }

    #[test]
    fn strips_trailing_episode_number_from_title() {
        let parsed = parse("日常系的异能战斗12.mkv", Some("日常系的异能战斗"));
        assert_eq!(parsed.title, "日常系的异能战斗");
    }

    #[test]
    fn keeps_year_like_numbers_in_movie_titles() {
        // 「唐探1900」里的 1900 是片名，不是年份。
        let parsed = parse("唐探1900.2025.mkv", Some("唐探1900"));
        assert_eq!(parsed.title, "唐探1900");
        assert_eq!(parsed.year, Some(2025));
    }

    #[test]
    fn identifies_sidecar_files() {
        assert!(is_sidecar_file("死侍与金刚狼.2024.srt"));
        assert!(is_sidecar_file("F1：狂飙飞车.2025.2160p.chs&eng.ass"));
        assert!(!is_sidecar_file("死侍与金刚狼.2024.mkv"));
    }

    /// `SE05.01` 是人人和部分压制组常用的「季.集」写法。
    #[test]
    fn parses_dotted_season_episode() {
        let parsed = parse(
            "老爸老妈的浪漫史.H265.1080P.SE05.01.mkv",
            Some("老爸老妈的浪漫史/S05"),
        );
        assert_eq!(parsed.season, Some(5));
        assert_eq!(parsed.episode, Some(1));
        assert_eq!(parsed.title, "老爸老妈的浪漫史");

        let parsed = parse("剧.S02-07.mkv", Some("剧"));
        assert_eq!((parsed.season, parsed.episode), (Some(2), Some(7)));
    }

    /// 文件名只有集号时，季号要从目录补上。
    ///
    /// 回归：以前 `生活大爆炸/SE05/07.mkv` 全部落到第 1 季，
    /// 每季的集号还会互相覆盖。
    #[test]
    fn takes_season_from_directory() {
        let parsed = parse("07.mkv", Some("生活大爆炸（2007-2018）/SE05"));
        assert_eq!(parsed.season, Some(5));
        assert_eq!(parsed.episode, Some(7));

        let parsed = parse("05.mp4", Some("某剧/第二季"));
        assert_eq!(parsed.season, Some(2));

        let parsed = parse("05.mp4", Some("某剧/S05-S09"));
        assert_eq!(parsed.season, Some(5));

        let parsed = parse("05.mp4", Some("某剧/Season 12"));
        assert_eq!(parsed.season, Some(12));
    }

    /// 回归：`悠哉日常大王/2015.07 悠哉日常大王 第二季/[字幕组][第二季][合集]`
    /// 这类带日期、片名或字幕组前缀的季目录以前解析不出季号，
    /// 导致第 1/2/3 季全部按 `unwrap_or(1)` 塞进第 1 季，每集出现三次。
    #[test]
    fn takes_season_from_prefixed_and_bracketed_dirs() {
        let s1 = parse(
            "[Shirokoi&Airota][Non Non Biyori][01][BDRip_1080p][x264_AAC][CHS].mp4",
            Some("悠哉日常大王/2013.01 悠哉日常大王 第一季/[白恋字幕组&千夏字幕组][第一季][BDRip_1080P][x264_AAC][简体内嵌][合集]"),
        );
        assert_eq!((s1.season, s1.episode), (Some(1), Some(1)));

        let s2 = parse(
            "[Airota][Non Non Biyori Repeat][01][BDRip_1080p][x264_AAC][CHS].mp4",
            Some("悠哉日常大王/2015.07 悠哉日常大王 第二季/[千夏字幕组][悠哉日常大王][第二季][BDRip_1080P][x264_AAC][简体内嵌][合集]"),
        );
        assert_eq!((s2.season, s2.episode), (Some(2), Some(1)));

        // 第三季最内层目录只有集数范围 `第01-12话`，没有季号，要继续往外层找。
        let s3 = parse(
            "[Airota][Non Non Biyori Nonstop][02][BDRip 1080p AVC AAC][CHS].mp4",
            Some("悠哉日常大王/2021.01 悠哉日常大王 第三季/[千夏字幕组][悠悠哉哉少女日和  悠哉日常大王 Nonstop][第01-12话][BDRip_1080p_AVC][简体][修正合集]"),
        );
        assert_eq!((s3.season, s3.episode), (Some(3), Some(2)));

        let en = parse("05.mkv", Some("某作品/某作品 Season 2/[Group][05].mkv"));
        assert_eq!(en.season, Some(2));
        let bracket_en = parse("05.mkv", Some("某作品/[Group][Title S2][1080p]"));
        assert_eq!(bracket_en.season, Some(2));

        // 季集目录、区间与集数范围不能误当单季号。
        assert_eq!(season_from_dir("[Group][S01E05]"), None);
        assert_eq!(season_from_dir("某作品/第1-2季合集"), None);
        assert_eq!(season_from_dir("某作品/[字幕组][第01-12话]"), None);
    }

    #[test]
    fn dir_title_drops_year_range_and_count_markers() {
        assert_eq!(clean_dir_title("生活大爆炸（2007-2018）"), "生活大爆炸");
        assert_eq!(
            clean_dir_title("不便的便利屋 不便な便利屋（电视剧版+SP）"),
            "不便的便利屋 不便な便利屋"
        );
        assert_eq!(clean_dir_title("宽松世代又如何（2016 全10集)"), "宽松世代又如何");
        assert_eq!(clean_dir_title("老友记"), "老友记");
    }

    #[test]
    fn year_from_dir_handles_ranges() {
        assert_eq!(year_from_dir("生活大爆炸（2007-2018）"), Some(2007));
        assert_eq!(year_from_dir("请回答1988\u{200e} (2015)"), Some(2015));
    }
}





#[cfg(test)]
mod tests_general_rules {
    use super::*;

    /// 年份取最内层目录：正片目录给首播年，单部目录给该片年份。
    #[test]
    fn year_prefers_innermost_dir() {
        assert_eq!(
            year_from_dir("银魂（2006）/电影版/银魂 銀魂 (2017)"),
            Some(2017)
        );
        assert_eq!(
            year_from_dir("银魂（2006）/电影版/银魂2：世界奇妙银魂物语 (2018)"),
            Some(2018)
        );
        // 只有一层时照旧。
        assert_eq!(year_from_dir("生活大爆炸（2007-2018）"), Some(2007));
    }

    /// 目录表明是电影时（剧场版/电影版/Movies），就算文件名没写也算。
    #[test]
    fn movie_dir_is_detected() {
        assert!(is_movie_dir("银魂（2006）/剧场版"));
        assert!(is_movie_dir("银魂（2006）/电影版/银魂 銀魂 (2017)"));
        assert!(is_movie_dir("动画/某作品/Movies"));
        assert!(!is_movie_dir("银魂（2006）/TV版[367集]/银魂S01"));
    }

    /// 中文名后跟单词拉丁后缀时保留，跟发布信息时截断。
    #[test]
    fn keeps_short_latin_suffix_but_drops_release_noise() {
        let parsed = parse("路人女主的养成方法 Fine.2019.mkv", None);
        assert_eq!(parsed.title, "路人女主的养成方法 Fine");
        assert_eq!(parsed.year, Some(2019));

        let parsed = parse(
            "老爸老妈的浪漫史.How.I.Met.Your.Mother.S05E01.WEBRip.1080p.mkv",
            None,
        );
        assert_eq!(parsed.title, "老爸老妈的浪漫史");
    }

    /// 单个方括号的发布信息要剥掉。
    #[test]
    fn strips_single_bracket_release_group() {
        let parsed = parse("银魂剧场版01：新译红樱篇[LAC字幕组1080P].mkv", None);
        assert!(!parsed.title.contains("LAC"));
        assert!(!parsed.title.contains("1080"));
        assert!(parsed.title.contains("新译红樱篇"), "{}", parsed.title);
    }

    /// 紧贴中文的尾集号要被识别为集号，而不是只从标题里剥掉。
    #[test]
    fn trailing_number_after_cjk_is_episode() {
        let parsed = parse("银魂-三叶篇01.mp4", None);
        assert_eq!(parsed.title, "银魂-三叶篇");
        assert_eq!(parsed.episode, Some(1));

        let parsed = parse("银魂-三叶篇03.mp4", None);
        assert_eq!(parsed.episode, Some(3));
    }

    /// `名称2E01`：E 前没有分隔符也要认出集号。
    #[test]
    fn episode_letter_without_separator() {
        let parsed = parse("银魂2E01.mp4", None);
        assert_eq!(parsed.episode, Some(1));
    }
}


