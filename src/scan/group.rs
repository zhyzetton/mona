//! 作品（一次搜刮的单位）的目录归属规则。
//!
//! **库根下的一层文件夹是权威名**：`剧集/校对女孩河野悦子（2016）/影版 SP/SP特典.mp4`
//! 里的作品就是「校对女孩河野悦子」，2016 年；下面的目录和文件名只提供
//! 季、集、特典这类结构信息，不再参与作品名搜索。
//!
//! 电影库例外：作品通常是两层结构（`系列名/单部`）或一个目录里放多部片，
//! 按最内层目录或文件拆分。

use std::collections::BTreeMap;

use regex::Regex;

use crate::models::MediaType;
use crate::scrape::parse::{self, ParsedName};
use crate::scrape::tmdb::TmdbKind;

/// 扫描到的一个视频文件。
#[derive(Debug, Clone)]
pub struct ScannedFile {
    pub path: String,
    pub name: String,
    pub size: u64,
    pub modified: Option<i64>,
    /// 相对于库根的目录层级（不含文件名），如 `请回答1988 (2015)`。
    pub relative_dir: Vec<String>,
}

impl ScannedFile {
    /// 用于解析的目录名：取完整相对目录，让解析器能逐级回退。
    fn dir_context(&self) -> Option<String> {
        if self.relative_dir.is_empty() {
            None
        } else {
            Some(self.relative_dir.join("/"))
        }
    }

    /// 文件名自身的解析结果（目录只用于季号等结构信息兜底）。
    pub fn parsed(&self) -> ParsedName {
        parse::parse(&self.name, self.dir_context().as_deref())
    }
}

/// 一个「作品」：一次搜刮的单位。
#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct WorkGroup {
    /// 作品在库内的相对目录路径（用于稳定识别）。
    pub key: String,
    /// 从某个作品目录里拆出来的子作品（剧场版、番外）指向父作品的 `key`。
    /// 动画库里的子作品会挂到父作品下（而不是作为独立电影）。
    pub parent_key: Option<String>,
    pub files: Vec<ScannedFile>,
    /// 搜刮用的标题与年份（取自作品目录名或文件名）。
    pub title: String,
    pub year: Option<i64>,
}

impl WorkGroup {
    /// 该作品应当**先用** TMDB 的哪个接口搜刮。
    ///
    /// 这里的返回值只是「第一次尝试用哪个接口」——`scrape_and_index` 在搜不到
    /// 时会自动换另一个接口再试，最终归类以 TMDB 返回的类型为准。
    ///
    /// 优先顺序：
    /// 1. 作品里有 ≥2 个带集号的文件 → 先搜剧集。
    ///    多集文件在 TMDB 上通常对应剧集条目（`银魂2E01/E02/E03` 是 3 集的
    ///    剧集），先搜电影会命中同名电影，把后几集丢掉。
    /// 2. 所在目录叫「剧场版 / 电影版 / Movies」→ 先搜电影。
    /// 3. 一个带集号的文件都没有 → 先搜电影。
    /// 4. 否则 → 先搜剧集。
    ///
    /// 文件名里有没有「剧场版」三个字**不作为判据**：片名按 TMDB 命名时通常
    /// 不含这个词，用它判断会漏掉大量剧场版。
    pub fn tmdb_kind(&self, media_type: MediaType) -> Option<TmdbKind> {
        match media_type {
            MediaType::Movie => Some(TmdbKind::Movie),
            MediaType::Series | MediaType::Anime | MediaType::Variety => {
                if self.prefer_movie_first() {
                    Some(TmdbKind::Movie)
                } else {
                    Some(TmdbKind::Tv)
                }
            }
            // 纪录片可能单片也可能系列：单文件当电影，多文件当剧集。
            MediaType::Documentary => {
                if self.files.len() <= 1 {
                    Some(TmdbKind::Movie)
                } else {
                    Some(TmdbKind::Tv)
                }
            }
            // 演唱会 TMDB 基本没有条目；本地库和其他是私人/未识别视频，都不搜刮。
            MediaType::Concert
            | MediaType::Local
            | MediaType::Video
            | MediaType::Season
            | MediaType::Episode => None,
        }
    }

    /// 是否应当先按电影搜。
    fn prefer_movie_first(&self) -> bool {
        let numbered = self
            .files
            .iter()
            .filter(|file| file.parsed().is_episode())
            .count();

        // 1) 多个带集号的文件：这是多集剧集，先搜剧集接口。
        if numbered >= 2 {
            return false;
        }

        // 2) 目录名就是最可靠的信号：剧场版通常单独放一个「剧场版/电影版」目录。
        let dirs: Vec<String> = self
            .files
            .iter()
            .map(|file| file.relative_dir.join("/"))
            .collect();
        if !dirs.is_empty() && dirs.iter().all(|dir| parse::is_movie_dir(dir)) {
            return true;
        }

        // 3) 一个带集号的文件都没有：当作电影先搜。
        numbered == 0
    }

    /// 综艺这类「按播出期数」的内容：只搜主体信息，文件按顺序当作集数。
    #[allow(dead_code)]
    pub fn is_episodic_by_file(&self, media_type: MediaType) -> bool {
        media_type == MediaType::Variety
    }
}

/// 把文件按作品分组（不带库根名，测试与旧调用方用；扫描走 `group_files_in`）。
///
/// **库根下的一层文件夹是权威名**：同一层目录下的所有文件归为一部作品，
/// 作品名和年份取自该目录名。下面的目录（季、SP、合集）与文件名只用于
/// 判断季集和花絮，不改变作品归属。
///
/// 电影库例外：按最内层目录或文件名拆分（一个目录里常放多部片）。
/// 文件直接放在库根时各自成独立作品。
#[allow(dead_code)]
pub fn group_files(files: Vec<ScannedFile>, media_type: MediaType) -> Vec<WorkGroup> {
    group_files_in(files, media_type, None)
}

/// 带库根目录名的分组：媒体库直接建在作品目录上时（`剧集/校对女孩河野悦子（2016）`），
/// 库根名就是权威作品名，第一层结构词目录（`影版 SP`）归到它下面。
pub fn group_files_in(
    files: Vec<ScannedFile>,
    media_type: MediaType,
    library_root: Option<&str>,
) -> Vec<WorkGroup> {
    let root_title = library_root
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .filter(|name| !parse::is_category_dir(name) && !is_structural_dir(name))
        .map(str::to_owned);

    let mut groups: BTreeMap<String, Vec<ScannedFile>> = BTreeMap::new();
    for file in files {
        let key = work_key(&file, media_type, root_title.as_deref());
        groups.entry(key).or_default().push(file);
    }

    let mut works: Vec<WorkGroup> = groups
        .into_iter()
        .map(|(key, mut files)| {
            files.sort_by(|a, b| natural_cmp(&a.name, &b.name));
            let (title, year) = if key == ROOT_KEY {
                match &root_title {
                    Some(root) => {
                        let year = parse::year_from_dir(root)
                            .or_else(|| files.iter().find_map(|file| file.parsed().year));
                        (parse::clean_dir_title(root), year)
                    }
                    None => filename_identity(&files),
                }
            } else {
                group_identity(&key, &files, media_type)
            };
            WorkGroup {
                key,
                parent_key: None,
                files,
                title,
                year,
            }
        })
        .collect();

    // 同一部作品目录里混着独立的电影/番外（`极道鲜师（2002）/极道鲜师电影版/…`、
    // `民王/民王番外-贝原秘书与六怪客（2016）/…`），它们自带标题，单独成作品。
    // 动画库里的子作品（剧场版/电影版/真人版/番外）会记下所属动画作品，
    // 详情页作为该作品的标签展示。
    if !matches!(
        media_type,
        MediaType::Movie | MediaType::Local | MediaType::Video | MediaType::Concert
    ) {
        works = split_subworks(works, media_type);
    }

    works
}

/// 库根即作品时的分组键。
const ROOT_KEY: &str = "__root__";

/// 从媒体库路径推断「库根即作品」时的作品名（最后一段目录名）。
pub fn library_root_title(path: &str) -> Option<String> {
    let trimmed = path.trim_end_matches(['/', '\\']);
    let name = trimmed.rsplit(['/', '\\']).next()?.trim();
    if name.is_empty() || parse::is_category_dir(name) || is_structural_dir(name) {
        return None;
    }
    Some(name.to_owned())
}

/// 把一个作品目录拆成：正片 + 其中的独立子作品（电影/番外） + 散落的独立文件（电影）。
///
/// 动画库（`media_type == Anime`）时，拆出的子作品在 `parent_key` 里记下所属
/// 正片作品的 key，入库时挂到正片下成为「剧场版」标签，不再单列到电影分类。
/// 归属只由目录结构决定，不看 TMDB 是否动画：真人版、被 TMDB 归为剧集的
/// 剧场版/特别篇同样作为子作品挂到动画作品下。
fn split_subworks(works: Vec<WorkGroup>, media_type: MediaType) -> Vec<WorkGroup> {
    let link_children = media_type == MediaType::Anime;
    let anime = media_type == MediaType::Anime;
    let mut out: Vec<WorkGroup> = Vec::new();
    for work in works {
        let root_norm = normalize_work_key(&work.title);
        let root_work = work.key == ROOT_KEY;
        let mut buckets: BTreeMap<String, Vec<ScannedFile>> = BTreeMap::new();
        for file in work.files {
            let key = work_bucket(&root_norm, &file, root_work, anime);
            buckets.entry(key).or_default().push(file);
        }
        if buckets.len() == 1 && buckets.contains_key("") {
            let files = buckets.remove("").unwrap_or_default();
            out.push(WorkGroup {
                key: work.key,
                parent_key: None,
                files,
                title: work.title,
                year: work.year,
            });
            continue;
        }
        // 正片本身也有文件时，子作品挂到它下面；只有子作品、没有正片文件
        // （整季都放在 `剧场版` 目录里等异常情况）时保持独立，避免挂到空作品。
        let has_main_bucket = buckets.get("").is_some_and(|files| !files.is_empty());
        let linked_parent = if link_children && has_main_bucket {
            Some(work.key.clone())
        } else {
            None
        };

        for (bucket, mut files) in buckets {
            files.sort_by(|a, b| natural_cmp(&a.name, &b.name));
            match bucket.as_str() {
                "" => {
                    let (title, year) = if work.key == ROOT_KEY {
                        (work.title.clone(), work.year)
                    } else {
                        group_identity(&work.key, &files, MediaType::Series)
                    };
                    out.push(WorkGroup {
                        key: work.key.clone(),
                        parent_key: None,
                        files,
                        title,
                        year,
                    });
                }
                // `file:<path>`：散落的独立视频。每个文件单独成一个作品。
                other if other.starts_with("file:") => {
                    for file in files {
                        let mut child = standalone_work(file);
                        child.parent_key = linked_parent.clone();
                        out.push(child);
                    }
                }
                sub_key => {
                    // 纯标记目录（`剧场版`、`电影版2023`）下的多个文件按片名各自成作品；
                    // 同一部片的多部分段（`名称.E01/E02`）仍合成一部。
                    if let Some(split) = split_multi_movie_bucket(sub_key, &files) {
                        for mut child in split {
                            child.parent_key = linked_parent.clone();
                            out.push(child);
                        }
                    } else {
                        let (title, year) = subwork_identity(sub_key, &files);
                        out.push(WorkGroup {
                            key: format!("{}::{}", work.key, sub_key),
                            parent_key: linked_parent.clone(),
                            files,
                            title,
                            year,
                        });
                    }
                }
            }
        }
    }
    out
}

fn standalone_work(file: ScannedFile) -> WorkGroup {
    let parsed = file.parsed();
    let (title, year) = if is_usable_title(&parsed.title) {
        (parsed.title.clone(), parsed.year)
    } else {
        filename_identity(std::slice::from_ref(&file))
    };
    let key = format!("__file__:{}", file.path);
    WorkGroup {
        key,
        parent_key: None,
        files: vec![file],
        title,
        year,
    }
}

/// 一个子作品目录里放着多部互不相关的视频（无集号、片名各异）时，
/// 按文件拆成多个作品。
fn split_multi_movie_bucket(_sub_key: &str, files: &[ScannedFile]) -> Option<Vec<WorkGroup>> {
    if files.len() < 2 {
        return None;
    }
    let parsed: Vec<_> = files.iter().map(|file| file.parsed()).collect();
    if parsed.iter().any(|item| item.episode.is_some()) {
        return None;
    }
    let mut titles: Vec<String> = Vec::new();
    for item in &parsed {
        if !is_usable_title(&item.title) || is_extra_title(&item.title) {
            return None;
        }
        let norm = normalize_work_key(&item.title);
        if !titles.contains(&norm) {
            titles.push(norm);
        }
    }
    if titles.len() < 2 {
        return None;
    }
    Some(
        files
            .iter()
            .map(|file| {
                let work = standalone_work(file.clone());
                WorkGroup {
                    key: format!("__file__:{}", file.path),
                    ..work
                }
            })
            .collect(),
    )
}

/// 文件属于作品目录的哪一桶：
/// - `""`：正片子目录（季、SP 附带的零散特典等）；
/// - 子作品路径：命中发行标记/番外/带副标题的子目录；
/// - `file:<path>`：没有集号、标题与作品名明显不同的单文件（电影）。
fn work_bucket(root_norm: &str, file: &ScannedFile, root_work: bool, anime: bool) -> String {
    // 媒体库根就是作品时，整个 relative_dir 都是作品内的子目录；
    // 否则第一段是作品目录，子目录从第二段开始。
    let sub: &[String] = if root_work {
        &file.relative_dir
    } else {
        &file.relative_dir[1..]
    };
    if let Some(sub_key) = named_subwork(root_norm, sub) {
        return sub_key;
    }
    if let Some(path) = standalone_file(root_norm, file, anime) {
        return path;
    }
    // 动画库兜底：目录名没有规律（`07 垃圾场决战`）、里面放的是没有集号的
    // 独立视频时，也按子作品拆出去，不能并进正片当特别篇。
    if anime && anime_subwork_dir(sub, file) {
        return sub.join("/");
    }
    String::new()
}

/// 动画库的子目录是否在放独立作品（剧场版/番外等）：
/// 目录路径本身不含季号/结构词/花絮词，且文件没有集号。
fn anime_subwork_dir(sub: &[String], file: &ScannedFile) -> bool {
    if sub.is_empty() {
        return false;
    }
    if sub.iter().any(|part| {
        let cleaned = parse::clean_dir_title(part);
        parse::is_season_label_value(part)
            || is_main_structure_dir(part)
            || is_structural_dir(part)
            || is_extra_title(part)
            || is_extra_title(&cleaned)
    }) {
        return false;
    }
    let parsed = parse::parse(&file.name, None);
    parsed.episode.is_none() && is_usable_title(&parsed.title) && !is_extra_title(&parsed.title)
}

/// 散落文件是否单独成作品：无集号、标题与作品名明显不同、且**文件名自身**带年份。
///
/// 年份必须来自文件名：目录年份来自父级作品，不能据此把一首日本名的特典
/// 文件（`山岸ですがなにか.mkv`）拆成独立作品。
///
/// 动画库放宽：文件名是「作品名 + 独立副标题」（`小林家的龙女仆 怕寂寞的龙.mkv`）
/// 时，即使没写年份也按独立子作品（电影/番外）拆出。
fn standalone_file(root_norm: &str, file: &ScannedFile, anime: bool) -> Option<String> {
    let parsed = parse::parse(&file.name, None);
    if parsed.episode.is_some() || !is_usable_title(&parsed.title) || is_extra_title(&parsed.title)
    {
        return None;
    }
    let norm = normalize_work_key(&parsed.title);
    if norm.is_empty() {
        return None;
    }
    let related = norm.contains(root_norm) || root_norm.contains(&norm);
    let root_subtitle = anime && related && has_root_subtitle(&parsed.title, root_norm);
    // 标题带作品名前缀的，只有明确是电影/番外（`宽松世代又如何电影版.2023`）才拆。
    if related && !contains_release_marker(&parsed.title) && !root_subtitle {
        return None;
    }
    if parsed.year.is_none() && !root_subtitle {
        return None;
    }
    Some(format!("file:{}", file.path))
}

/// 标题去掉作品名前缀后是否还有真正的副标题（`小林家的龙女仆 怕寂寞的龙`）。
fn has_root_subtitle(title: &str, root_norm: &str) -> bool {
    let prefix = root_prefix_bytes(title, root_norm);
    prefix > 0 && has_distinct_subtitle(&title[prefix..])
}

/// 文件名本身就是附属/特典类（`SP特典`、`特典`、`番外`、`PV`、`NCOP`…），
/// 这类文件挂在正片作品下，不单独成作品。
fn is_extra_title(title: &str) -> bool {
    let trimmed = title.trim().to_lowercase();
    if trimmed.is_empty() {
        return true;
    }
    const EXACT: &[&str] = &[
        "sp", "ova", "oad", "pv", "cm", "ncop", "nced", "menu", "trailer", "movie",
        "特典", "特典映像", "特别篇", "特别篇sp", "番外", "番外篇", "花絮", "预告", "预告片",
        "彩蛋", "sp特典", "特典sp", "映像特典", "无修版", "未删减版",
    ];
    if EXACT.iter().any(|word| trimmed == *word) {
        return true;
    }
    // 「番外」开头的整段（`番外`、`番外短篇`）是特典/衍生片段的常见命名；
    // 但「民王番外-…」这种带作品前缀的另行判断。
    const PREFIXES: &[&str] = &["特典", "花絮", "预告", "ncop", "nced", "menu", "trailer", "pv"];
    PREFIXES.iter().any(|keyword| trimmed.starts_with(keyword))
}

/// 是否独立子作品目录；是则返回子目录路径（相对作品根目录）。
///
/// 判据（任一）：
/// - 任一层子目录带发行/番外标记（`极道鲜师电影版`、`电影版2023`、`民王番外-…`）；
/// - 最内层目录名在作品名前缀后带明显副标题（`辉夜大小姐想让我告白-初吻不会结束-`），
///   且不是季包/季度（`老友记S01…`、`灵能百分百 II`、`仁医完结篇2011`）。
fn named_subwork(root_norm: &str, sub: &[String]) -> Option<String> {
    if sub.is_empty() {
        return None;
    }
    // 「带标记且自身有标题」的目录直接圈定子作品（极道鲜师电影版、民王番外-…）。
    // 纯标记目录（`剧场版`、`电影版2023`）只是分类占位：记下位置继续往里找，
    // 到最内层仍没有更好的标题时再退回它——其下多个文件按片名各自成作品。
    let mut marker_fallback: Option<usize> = None;
    for (index, part) in sub.iter().enumerate() {
        // 纯季号目录（`第一季`、`S02`）绝不是子作品。
        if parse::is_season_label_value(part) {
            return None;
        }
        // 特别篇/OVA/特典/合集等属于正片的结构目录：里面的文件归正片
        //（走季集树/特别篇），不能拆成子作品，否则会造出重复的根条目。
        if is_main_structure_dir(part) {
            return None;
        }
        // 纯电影标记目录（`剧场版`、`电影版2023`）只是分类占位：记下位置
        // 继续往里找，到最内层仍没有更好的标题时再退回它——其下多个文件
        // 按片名各自成作品。
        if is_movie_marker_dir(part) {
            marker_fallback.get_or_insert(index);
            continue;
        }
        if contains_release_marker(&parse::clean_dir_title(part))
            || contains_release_marker(part)
        {
            return Some(sub[..=index].join("/"));
        }
    }
    // 没有显式标记：看最内层目录是不是「作品名 + 独立副标题」。
    let inner = sub.last()?;
    let inner_clean = parse::clean_dir_title(inner);
    let inner_norm = normalize_work_key(&inner_clean);
    if inner_norm.is_empty() || inner_norm == root_norm || is_structural_dir(inner) {
        return marker_fallback.map(|index| sub[..=index].join("/"));
    }
    if parse::is_season_label_value(inner) {
        return None;
    }
    if inner_norm.starts_with(root_norm) && root_norm.chars().count() >= 2 {
        let rest = &inner[root_prefix_bytes(inner, root_norm)..];
        if has_distinct_subtitle(rest) {
            return Some(sub.join("/"));
        }
    }
    marker_fallback.map(|index| sub[..=index].join("/"))
}

/// 前缀之后是否还有真正的副标题（而不是年份/季号/罗马数字分季/完结篇）。
fn has_distinct_subtitle(rest: &str) -> bool {
    let trimmed = rest.trim_start_matches(['.', '_', '-', ' ', ':', '：', '（', '(', '・']);
    if trimmed.is_empty() {
        return false;
    }
    // 去掉开头年份、罗马数字分季、完结篇/最终季这类词，看剩下什么。
    let cleaned = Regex::new(
        r"(?i)^(?:(?:19|20)\d{2}|[ⅠⅡⅢⅣⅤⅥⅦⅧⅨⅩ]+|[ivxlcdm]+|完结篇|最終篇|最终季|完結篇)",
    )
    .expect("副标题前缀正则")
    .replace_all(trimmed, "");
    let cleaned = cleaned.trim_start_matches(['.', '_', '-', ' ', ':', '：', '（', '(']);
    // 剩下的如果只是季号/年份/画质/集数，不算独立副标题。
    if cleaned.is_empty() {
        return false;
    }
    if starts_like_season_pack(cleaned) {
        return false;
    }
    // SP / 特别篇 / 特典 / 花絮 / NCOP 等附属内容，不是独立作品
    //（`极道鲜师2 同窗会SP`、`3年D组毕业特别篇`、`某作品 NCOP`）。
    let lower = cleaned.to_lowercase();
    if ["特别篇", "特別篇", "特典", "映像特典", "花絮", "预告", "预告片", "彩蛋", "无修版", "未删减版"]
        .iter()
        .any(|keyword| lower.contains(keyword))
    {
        return false;
    }
    if Regex::new(r"(?i)(^|[^a-z])(sp|specials?|ova|oad|ncop|nced|menu|trailer|teaser|pv|cm)([^a-z]|$)")
        .map(|regex| regex.is_match(&lower))
        .unwrap_or(false)
    {
        return false;
    }
    let stripped = parse::clean_dir_title(cleaned);
    let norm: String = stripped
        .chars()
        .filter(|ch| ch.is_alphanumeric())
        .collect();
    if norm.is_empty() {
        return false;
    }
    // 剩下的必须像标题（至少 2 个字），不是纯数字。
    norm.chars().count() >= 2 && !norm.chars().all(|ch| ch.is_ascii_digit())
}

/// 按 title 的归一化前缀找到在原文中的字节位置（找不到返回 0）。
fn root_prefix_bytes(value: &str, root_norm: &str) -> usize {
    let mut normalized = String::new();
    for (index, ch) in value.char_indices() {
        if ch.is_alphanumeric() {
            normalized.extend(ch.to_lowercase());
            if normalized == root_norm {
                return index + ch.len_utf8();
            }
            if normalized.len() >= root_norm.len() {
                break;
            }
        }
    }
    0
}

/// 前缀之后是否紧跟季/合集标记（`S01`、`第一季`、`全24集`、`Blu-ray`）。
fn starts_like_season_pack(value: &str) -> bool {
    let lower = value.trim_start_matches(['.', '_', '-', ' ', '（', '(', '集']).to_lowercase();
    if lower.is_empty() {
        return true;
    }
    let patterns = [
        r"(?i)^s\d{1,2}",
        r"^第\s*[0-9一二三四五六七八九十]+\s*[季集]",
        r"(?i)^season\s*\d",
        r"^(全|共)\s*\d",
        r"(?i)^blu-?ray",
        r"(?i)^(web-?dl|webrip|hdtv)",
        r"^\d{1,2}\s*[集话話]",
    ];
    patterns.iter().any(|pattern| {
        Regex::new(pattern)
            .map(|regex| regex.is_match(&lower))
            .unwrap_or(false)
    })
}

fn subwork_identity(sub_key: &str, files: &[ScannedFile]) -> (String, Option<i64>) {
    // 从最内层往外找第一个可用的目录名做标题；都是季号/结构词/纯标记
    //（`电影版2023`）时退回文件名。
    let mut title = String::new();
    for part in sub_key.split('/').rev() {
        let cleaned = parse::clean_dir_title(part);
        if cleaned.trim().is_empty()
            || is_structural_dir(&cleaned)
            || is_pure_marker_dir(part)
            || parse::is_season_label_value(&cleaned)
            || is_extra_title(&cleaned)
        {
            continue;
        }
        title = cleaned;
        break;
    }
    let mut year = parse::year_from_dir(sub_key);
    let (fallback_title, file_year) = filename_identity(files);
    if title.trim().is_empty() {
        title = fallback_title;
    }
    if year.is_none() {
        year = file_year;
    }
    (title, year)
}

/// 目录名是否只是「电影」类占位标记（`剧场版`、`电影版`、`电影版2023`、`Movies`），
/// 去掉标记词与数字后没有实质标题。
fn is_movie_marker_dir(part: &str) -> bool {
    let cleaned = parse::clean_dir_title(part).to_lowercase();
    let mut rest = cleaned.as_str();
    for marker in [
        "剧场版", "劇場版", "电影版", "電影版", "映画", "movie", "movies", "film", "films",
    ] {
        rest = rest.trim();
        if let Some(stripped) = rest.strip_suffix(marker) {
            rest = stripped;
        } else if let Some(stripped) = rest.strip_prefix(marker) {
            rest = stripped;
        }
    }
    // 目录名里根本没有电影标记词（`特别篇` 等结构词不是电影占位）。
    if rest == cleaned.as_str() {
        return false;
    }
    // 标记词后面只跟年份（`电影版2023`）也还是纯电影标记。
    let remaining: String = rest
        .chars()
        .filter(|ch| ch.is_alphanumeric())
        .collect();
    let remaining = Regex::new(r"(?:19|20)\d{2}")
        .map(|regex| regex.replace_all(&remaining, "").into_owned())
        .unwrap_or(remaining);
    remaining.chars().count() < 2
}

/// 是否属于正片的结构目录（特别篇、OVA、特典、合集、TV 版目录等）：
/// 这类目录里的文件要并入正片，不能拆成子作品。
fn is_main_structure_dir(part: &str) -> bool {
    let trimmed = part.trim().to_lowercase();
    if trimmed.contains("合集")
        || trimmed.contains("全集")
        || trimmed.contains("合辑")
        || trimmed.contains("tv版")
    {
        return true;
    }
    if is_movie_marker_dir(part) {
        return false;
    }
    if parse::is_structure_query(part) {
        return true;
    }
    if is_structural_dir(part) {
        return true;
    }
    let cleaned = parse::clean_dir_title(part);
    is_extra_title(part) || is_extra_title(&cleaned)
}

/// 目录名是否只是发行/分类标记（`剧场版`、`电影版`、`电影版2023`、`SP`），
/// 去掉标记词与数字后没有实质标题。
fn is_pure_marker_dir(part: &str) -> bool {
    if is_structural_dir(part) {
        return true;
    }
    let cleaned = parse::clean_dir_title(part);
    let lower = cleaned.to_lowercase();
    let mut rest = lower.as_str();
    for marker in ["剧场版", "劇場版", "电影版", "電影版", "映画", "movie", "movies", "番外篇", "番外", "特别篇", "特典"] {
        rest = rest.trim();
        if let Some(stripped) = rest.strip_suffix(marker) {
            rest = stripped;
        } else if let Some(stripped) = rest.strip_prefix(marker) {
            rest = stripped;
        }
    }
    // 标记词后面只跟年份（`电影版2023`）也还是纯标记。
    let remaining: String = rest
        .chars()
        .filter(|ch| ch.is_alphanumeric())
        .collect();
    let remaining = Regex::new(r"(?:19|20)\d{2}")
        .map(|regex| regex.replace_all(&remaining, "").into_owned())
        .unwrap_or(remaining);
    remaining.chars().count() < 2
}

/// 目录名是否带发行/番外标记（电影版、剧场版、番外、SP）。
fn contains_release_marker(value: &str) -> bool {
    let lower = value.to_lowercase();
    ["电影版", "劇場版", "剧场版", "电影", "番外", "外传", "外傳"]
        .iter()
        .any(|keyword| lower.contains(keyword))
}

/// 目录名是否是纯结构词（季目录、SP/特典目录、用「集」做单位名的目录）。
fn is_structural_dir(value: &str) -> bool {
    let trimmed = value.trim().to_lowercase();
    const WORDS: &[&str] = &[
        "tv", "tv版", "sp", "specials", "special", "ova", "oad", "pv", "extras", "extra",
        "movies", "movie", "剧场版", "电影版", "映画", "花絮", "特典", "特别篇", "special篇",
    ];
    if WORDS.iter().any(|word| trimmed == *word) {
        return true;
    }
    ["全集", "合集", "特辑"]
        .iter()
        .any(|keyword| trimmed.contains(keyword))
}

/// 判断作品分组键。
///
/// - **非电影库：库根下的一层目录就是作品**（`剧集/校对女孩河野悦子（2016）/…`）。
/// - 电影库：按文件名解析标题拆分（一个目录多部片），解析不出时取最内层目录。
/// - 文件直接在库根：以文件自身为作品。
fn work_key(file: &ScannedFile, media_type: MediaType, root_title: Option<&str>) -> String {
    if file.relative_dir.is_empty() {
        if root_title.is_some() {
            return ROOT_KEY.to_owned();
        }
        return format!("__file__:{}", file.path);
    }

    match media_type {
        MediaType::Movie => {
            let parsed = file.parsed();
            if is_usable_title(&parsed.title) {
                if let Some(year) = parsed.year {
                    return format!(
                        "__title__:{}:y{year}",
                        normalize_work_key(&parsed.title)
                    );
                }
                return format!("__title__:{}", normalize_work_key(&parsed.title));
            }
            format!("__dir__:{}", file.relative_dir.join("/"))
        }
        MediaType::Series | MediaType::Anime | MediaType::Variety | MediaType::Documentary => {
            // 媒体库根就是作品目录（`剧集/校对女孩河野悦子（2016）`）：所有文件
            // 先归到库根作品，其中的独立电影/番外由 split_subworks 拆出去。
            if root_title.is_some() {
                return ROOT_KEY.to_owned();
            }
            // 第一层目录是结构词（`影版 SP`、`第二季`）说明库根建在作品层，
            // 按文件名标题归组，不把结构词当作品名。
            let top = &file.relative_dir[0];
            if is_structural_dir(top) || parse::is_season_label_value(top) {
                return title_key(file);
            }
            format!("__dir__:{}", top)
        }
        MediaType::Local | MediaType::Video | MediaType::Season | MediaType::Episode => {
            title_key(file)
        }
        MediaType::Concert => format!("__dir__:{}", file.relative_dir.join("/")),
    }
}

/// 按文件名解析出的标题做分组键；解析不出时退回目录。
fn title_key(file: &ScannedFile) -> String {
    let parsed = file.parsed();
    if is_usable_title(&parsed.title) && !parse::is_structure_query(&parsed.title) {
        if let Some(year) = parsed.year {
            return format!(
                "__title__:{}:y{year}",
                normalize_work_key(&parsed.title)
            );
        }
        return format!("__title__:{}", normalize_work_key(&parsed.title));
    }
    format!("__dir__:{}", file.relative_dir.join("/"))
}

/// 标题归一化后用作分组键：忽略大小写、标点与空格差异，
/// 让 `命运石之门 0` 和 `命运石之门0` 归到同一部。
fn normalize_work_key(title: &str) -> String {
    title
        .chars()
        .filter(|ch| ch.is_alphanumeric())
        .flat_map(|ch| ch.to_lowercase())
        .collect()
}

/// 作品的标题与年份：**取作品目录名**（权威名）。
///
/// 文件名只在目录名解析失败时兜底。
fn group_identity(
    key: &str,
    files: &[ScannedFile],
    media_type: MediaType,
) -> (String, Option<i64>) {
    if let Some(path) = key.strip_prefix("__file__:") {
        let file = files
            .iter()
            .find(|file| file.path == path)
            .or_else(|| files.first());
        if let Some(file) = file {
            let parsed = file.parsed();
            return (parsed.title, parsed.year);
        }
        return (String::new(), None);
    }

    if let Some(dir) = key.strip_prefix("__dir__:") {
        let layer = dir
            .split('/')
            .filter(|part| !part.trim().is_empty())
            .next_back()
            .unwrap_or(dir);
        let title = parse::clean_dir_title(layer);
        // 年份：作品目录名优先；目录名没写年份时用文件名里的年份兜底
        //（`大叔转生恶役大小姐/大叔转生恶役大小姐.2025.S01E01.mp4`）。
        let year = parse::year_from_dir(&dir.split('/').next().unwrap_or(""))
            .or_else(|| files.iter().find_map(|file| file.parsed().year));
        if is_usable_title(&title) {
            return (title, year);
        }
        // 目录名清洗后为空：退回文件名统计。
        return filename_identity(files);
    }

    // 电影库按文件名分组：标题就是文件名解析的标题。
    let _ = media_type;
    let title = key
        .trim_start_matches("__title__:")
        .rsplit_once(":y")
        .map(|(head, _)| head)
        .unwrap_or_else(|| key.trim_start_matches("__title__:"));
    let year = files.iter().find_map(|file| file.parsed().year);
    // 标题大小写已经归一化，展示时用第一个文件解析出的原样标题。
    let display = files
        .iter()
        .map(|file| file.parsed().title)
        .find(|candidate| normalize_work_key(candidate) == title)
        .unwrap_or_else(|| title.to_owned());
    (display, year)
}

fn filename_identity(files: &[ScannedFile]) -> (String, Option<i64>) {
    let mut counts: Vec<(String, i64, Option<i64>)> = Vec::new();
    for file in files {
        let parsed = file.parsed();
        if !is_usable_title(&parsed.title) {
            continue;
        }
        match counts
            .iter_mut()
            .find(|(title, _, _)| *title == parsed.title)
        {
            Some(entry) => {
                entry.1 += 1;
                if entry.2.is_none() {
                    entry.2 = parsed.year;
                }
            }
            None => counts.push((parsed.title, 1, parsed.year)),
        }
    }
    counts.sort_by(|a, b| b.1.cmp(&a.1));
    counts
        .into_iter()
        .next()
        .map(|(title, _, year)| (title, year))
        .unwrap_or((String::new(), None))
}

/// 标题是否足够具体，可以用来搜刮（排除纯编号、过短的罗马音片段）。
fn is_usable_title(title: &str) -> bool {
    let trimmed = title.trim();
    if trimmed.is_empty() || trimmed.chars().all(|ch| ch.is_ascii_digit()) {
        return false;
    }
    trimmed.chars().count() >= 2
}

/// 按文件名里的数字排序（`E2` 在 `E10` 之前）；没有数字的文件排在带数字的之后。
///
/// 带数字与不带数字的文件之间必须按固定的类别顺序比较：若退回字符串比较，
/// 混排时会出现 `a < b < c < a` 的比较环，Rust 标准排序会直接 panic
/// （`user-provided comparison function does not correctly implement a total order`）。
fn natural_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    match (last_number(a), last_number(b)) {
        (Some(num_a), Some(num_b)) => num_a.cmp(&num_b).then_with(|| a.cmp(b)),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => a.cmp(b),
    }
}

/// 提取文件名里最后一个数字串（用于集号排序）。
fn last_number(value: &str) -> Option<i64> {
    let stem = value.rsplit_once('.').map(|(stem, _)| stem).unwrap_or(value);
    stem.split(|ch: char| !ch.is_ascii_digit())
        .filter(|part| !part.is_empty())
        .next_back()
        .and_then(|part| part.parse().ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(dir: &[&str], name: &str) -> ScannedFile {
        ScannedFile {
            path: format!("{}/{}", dir.join("/"), name),
            name: name.to_owned(),
            size: 100,
            modified: None,
            relative_dir: dir.iter().map(|part| (*part).to_owned()).collect(),
        }
    }

    #[test]
    fn groups_movies_by_folder() {
        let files = vec![
            file(&["奥本海默"], "奥本海默.2023.mkv"),
            file(&["千与千寻"], "千与千寻.2001.mkv"),
        ];
        let groups = group_files(files, MediaType::Movie);
        assert_eq!(groups.len(), 2);
        let oppenheimer = groups
            .iter()
            .find(|group| group.title == "奥本海默")
            .expect("应有奥本海默");
        assert_eq!(oppenheimer.year, Some(2023));
    }

    #[test]
    fn groups_series_ignoring_season_subdir() {
        // 相反的你和我/第一季/xxx.mkv —— 两季应归到同一个作品。
        // 作品名和年份来自顶层目录。
        let files = vec![
            file(&["相反的你和我", "第一季"], "相反的你和我.2026.S01E01.mkv"),
            file(&["相反的你和我", "第一季"], "相反的你和我.2026.S01E02.mkv"),
            file(&["相反的你和我", "第二季"], "相反的你和我.2026.S02E01.mkv"),
        ];
        let groups = group_files(files, MediaType::Anime);
        assert_eq!(groups.len(), 1, "两季应归为同一作品");
        assert_eq!(groups[0].title, "相反的你和我");
        assert_eq!(groups[0].files.len(), 3);
    }

    /// 顶层目录自带年份时，作品年份从这里取，而不是文件名。
    /// 目录里的「番外短篇-…」是独立条目，单独成作品。
    #[test]
    fn year_comes_from_top_folder() {
        let files = vec![
            file(
                &["校对女孩河野悦子（2016）", "影版 SP"],
                "SP特典.mp4",
            ),
            file(
                &["校对女孩河野悦子（2016）", "影版 SP"],
                "校对女孩河野悦子.2016.S00E01.mkv",
            ),
            file(
                &["校对女孩河野悦子（2016）"],
                "校对女孩河野悦子.2016.S01E01.1080p.mp4",
            ),
            file(
                &["校对女孩河野悦子（2016）", "番外短篇-校对女孩河野悦子不在的星期三"],
                "校对女孩河野悦子不在的星期三.2016.S01E01.mp4",
            ),
        ];
        let groups = group_files(files, MediaType::Series);
        let main = groups
            .iter()
            .find(|group| group.title == "校对女孩河野悦子")
            .expect("应有正片作品");
        assert_eq!(main.year, Some(2016));
        assert_eq!(main.files.len(), 3, "正片 + SP特典 + S00E01 都归正片");
        assert!(main.files.iter().any(|f| f.name == "SP特典.mp4"));
        let spin_off = groups
            .iter()
            .find(|group| group.title == "校对女孩河野悦子不在的星期三")
            .expect("番外短篇应单独成作品");
        assert_eq!(spin_off.year, Some(2016));
    }

    /// `极道鲜师（2002）/S1-S3/第二季/特典.rmvb` 归到《极道鲜师》，
    /// 不会把「第二季」或「特典」当成作品名。
    #[test]
    fn special_file_stays_in_series() {
        let files = vec![
            file(
                &["极道鲜师（2002）", "S1-S3", "第一季"],
                "极道鲜师.2002.S01E01.mp4",
            ),
            file(
                &["极道鲜师（2002）", "S1-S3", "第二季"],
                "极道鲜师.2002.S02E01.avi",
            ),
            file(&["极道鲜师（2002）", "S1-S3", "第二季"], "特典.rmvb"),
        ];
        let groups = group_files(files, MediaType::Series);
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].title, "极道鲜师");
        assert_eq!(groups[0].year, Some(2002));
    }

    /// 作品目录里自带独立名称的子目录（番外、剧场版）单独成作品。
    #[test]
    fn named_subfolder_splits_into_own_work() {
        let files = vec![
            file(&["极道鲜师（2002）", "S1-S3", "第一季"], "极道鲜师.2002.S01E01.mp4"),
            file(
                &["极道鲜师（2002）", "极道鲜师电影版"],
                "极道鲜师电影版.2009.mkv",
            ),
            file(
                &["民王"],
                "民王.2015.S00E01.mkv",
            ),
            file(
                &["民王", "民王番外-贝原秘书与六怪客（2016）"],
                "民王.2015.S01E01.720p.mp4",
            ),
        ];
        let groups = group_files(files, MediaType::Series);
        let titles: Vec<&str> = groups.iter().map(|g| g.title.as_str()).collect();
        assert!(titles.contains(&"极道鲜师"), "{titles:?}");
        assert!(titles.contains(&"极道鲜师电影版"), "{titles:?}");
        assert!(titles.contains(&"民王"), "{titles:?}");
        assert!(titles.contains(&"民王番外-贝原秘书与六怪客"), "{titles:?}");
        // 剧集库的子作品保持独立，不挂到父作品下。
        assert!(groups.iter().all(|g| g.parent_key.is_none()));
    }

    /// 动画库的剧场版子作品记下所属动画作品的 key，入库时挂到动画作品下。
    #[test]
    fn anime_subworks_link_to_parent_work() {
        let files = vec![
            file(
                &["中二病也要谈恋爱", "第一季"],
                "中二病也要谈恋爱.2012.S01E01.mkv",
            ),
            file(
                &["中二病也要谈恋爱", "第二季"],
                "中二病也要谈恋爱.2012.S02E01.mkv",
            ),
            file(
                &["中二病也要谈恋爱", "剧场版"],
                "小鸟游六花·改 ~剧场版 中二病也要谈恋爱！~.2013.mkv",
            ),
            file(
                &["中二病也要谈恋爱", "剧场版"],
                "剧场版 中二病也要谈恋爱！ -Take On Me-.2018.mkv",
            ),
        ];
        let groups = group_files(files, MediaType::Anime);
        let main = groups
            .iter()
            .find(|g| g.title == "中二病也要谈恋爱")
            .expect("应有正片作品");
        assert!(main.parent_key.is_none());
        let movies: Vec<&WorkGroup> = groups
            .iter()
            .filter(|g| g.title != "中二病也要谈恋爱")
            .collect();
        assert_eq!(movies.len(), 2, "两部剧场版应各自成作品: {:?}", groups.iter().map(|g| &g.title).collect::<Vec<_>>());
        for movie in movies {
            assert_eq!(
                movie.parent_key.as_deref(),
                Some(main.key.as_str()),
                "动画剧场版应记录所属动画作品: {}",
                movie.title
            );
        }
    }

    /// 动画库的子作品不止「剧场版/电影版」目录：目录名没规律、内容是没集号的
    /// 独立视频（`07 垃圾场决战/排球少年！！垃圾场决战.2024.mkv`）也要拆成子作品，
    /// 否则会被并进正片、占掉特别篇的一集。
    #[test]
    fn anime_subdir_with_unnumbered_movie_becomes_linked_subwork() {
        let files = vec![
            file(
                &["排球少年", "01 Season 1"],
                "排球少年.2014.S01E01.mkv",
            ),
            file(
                &["排球少年", "07 垃圾场决战"],
                "排球少年！！垃圾场决战.2024.mkv",
            ),
        ];
        let groups = group_files(files, MediaType::Anime);
        let main = groups
            .iter()
            .find(|g| g.title == "排球少年")
            .expect("应有正片作品");
        assert_eq!(main.files.len(), 1, "剧场版不应并进正片");
        let movie = groups
            .iter()
            .find(|g| g.title.contains("垃圾场决战"))
            .expect("07 垃圾场决战 应拆成子作品");
        assert_eq!(movie.parent_key.as_deref(), Some(main.key.as_str()));
        assert_eq!(movie.files.len(), 1);
        assert_eq!(movie.year, Some(2024));
    }

    /// 直接放在动画作品目录下的「作品名 + 副标题」单文件也是独立子作品
    /// （`小林家的龙女仆 怕寂寞的龙.2025.mkv`），不能当成正片特别篇。
    #[test]
    fn anime_standalone_subtitle_file_is_linked_subwork() {
        let files = vec![
            file(
                &["小林家的龙女仆", "第一季"],
                "小林家的龙女仆.2017.S01E01.mkv",
            ),
            file(
                &["小林家的龙女仆"],
                "小林家的龙女仆 怕寂寞的龙.2025.mkv",
            ),
        ];
        let groups = group_files(files, MediaType::Anime);
        let main = groups
            .iter()
            .find(|g| g.title == "小林家的龙女仆")
            .expect("应有正片作品");
        assert_eq!(main.files.len(), 1);
        let movie = groups
            .iter()
            .find(|g| g.title.contains("怕寂寞的龙"))
            .expect("剧场版应拆成子作品");
        assert_eq!(movie.parent_key.as_deref(), Some(main.key.as_str()));
        assert_eq!(movie.year, Some(2025));
    }

    /// 银魂式的 `电影版/…` 结构：动画剧场版、真人版电影、TV 特别篇都作为
    /// 子作品记下所属动画作品。
    #[test]
    fn anime_movie_and_live_action_subfolders_link_to_parent() {
        let files = vec![
            file(&["银魂（2006）", "TV版[367集]", "银魂S01"], "银魂.2006.S01E01.mp4"),
            file(
                &["银魂（2006）", "剧场版"],
                "银魂剧场版01：新译红樱篇[LAC字幕组1080P].mkv",
            ),
            file(
                &["银魂（2006）", "电影版", "银魂 銀魂 (2017)"],
                "银魂.2017.mkv",
            ),
            file(
                &["银魂（2006）", "电影版", "银魂 三叶篇 銀魂-ミツバ篇 (2017)"],
                "银魂-三叶篇01.mp4",
            ),
        ];
        let groups = group_files(files, MediaType::Anime);
        let main = groups
            .iter()
            .find(|g| g.title == "银魂")
            .expect("应有正片作品");
        assert_eq!(main.parent_key, None);
        let children: Vec<&WorkGroup> = groups
            .iter()
            .filter(|g| g.parent_key.is_some())
            .collect();
        assert_eq!(children.len(), 3, "剧场版/真人版/特别篇应各自拆出: {:?}", groups.iter().map(|g| &g.title).collect::<Vec<_>>());
        for child in &children {
            assert_eq!(child.parent_key.as_deref(), Some(main.key.as_str()));
        }
        assert!(children.iter().any(|g| g.title.contains("新译红樱篇")));
        assert!(children.iter().any(|g| g.title.contains("银魂")));
        assert!(children.iter().any(|g| g.title.contains("三叶篇")));
    }

    /// 特别篇/OVA/Specials/合集/罗马数字续作目录属于正片结构，不能被当成子作品
    /// 拆出去（否则会以相同 TMDB 条目生成重复条目）。
    #[test]
    fn structural_and_season_dirs_stay_in_main_work() {
        let files = vec![
            file(&["小林家的龙女仆", "第一季"], "小林家的龙女仆.2017.S01E01.mkv"),
            file(&["小林家的龙女仆", "特别篇"], "小林家的龙女仆.2017.S00E30.mp4"),
            file(&["冰菓（2012）", "特别篇"], "冰菓.2012.S00E01.mkv"),
            file(&["灵能百分百", "灵能百分百 II"], "灵能百分百.2016.S02E01.mkv"),
            file(&["物语系列", "04.物语系列第二季合集", "04.猫物语(白)"], "物语系列.2009.S03E01.mkv"),
            file(&["排球少年", "Specials"], "排球少年.2014.S00E01.mkv"),
            file(&["妄想学生会", "特别篇"], "妄想学生会.2010.S00E01.mkv"),
        ];
        for (top, expected) in [
            ("小林家的龙女仆", 2),
            ("冰菓（2012）", 1),
            ("灵能百分百", 1),
            ("物语系列", 1),
            ("排球少年", 1),
            ("妄想学生会", 1),
        ] {
            let subset: Vec<ScannedFile> = files
                .iter()
                .filter(|f| f.relative_dir[0] == top)
                .cloned()
                .collect();
            let groups = group_files(subset, MediaType::Anime);
            assert_eq!(
                groups.len(),
                1,
                "{top} 不应拆出子作品: {:?}",
                groups.iter().map(|g| (&g.title, g.parent_key.is_some())).collect::<Vec<_>>()
            );
            assert_eq!(groups[0].files.len(), expected, "{top} 文件数");
        }
    }

    #[test]
    fn groups_variety_by_folder() {
        let files = vec![
            file(&["喜人奇妙夜第一季"], "第20240830期.mp4"),
            file(&["喜人奇妙夜第一季"], "第20240831期.mp4"),
        ];
        let groups = group_files(files, MediaType::Variety);
        assert_eq!(groups.len(), 1);
        // 目录名里的「第一季」会被清洗掉，搜刮用干净的剧名。
        assert_eq!(groups[0].title, "喜人奇妙夜");
        assert!(groups[0].is_episodic_by_file(MediaType::Variety));
    }

    #[test]
    fn documentary_kind_depends_on_file_count() {
        let single = group_files(vec![file(&["地球脉动"], "地球脉动.2006.mkv")], MediaType::Documentary);
        assert_eq!(single[0].tmdb_kind(MediaType::Documentary), Some(TmdbKind::Movie));

        let series = group_files(
            vec![
                file(&["地球脉动"], "地球脉动.S01E01.mkv"),
                file(&["地球脉动"], "地球脉动.S01E02.mkv"),
            ],
            MediaType::Documentary,
        );
        assert_eq!(series[0].tmdb_kind(MediaType::Documentary), Some(TmdbKind::Tv));
    }

    #[test]
    fn concert_and_private_video_are_not_scraped() {
        let group = &group_files(vec![file(&["五月天"], "诺亚方舟.2012.mkv")], MediaType::Concert)[0];
        assert_eq!(group.tmdb_kind(MediaType::Concert), None);

        let group = &group_files(vec![file(&["私人"], "生日.2020.mp4")], MediaType::Video)[0];
        assert_eq!(group.tmdb_kind(MediaType::Video), None);
    }

    #[test]
    fn sorts_files_naturally() {
        let files = vec![
            file(&["剧"], "剧.S01E10.mkv"),
            file(&["剧"], "剧.S01E2.mkv"),
            file(&["剧"], "剧.S01E1.mkv"),
        ];
        let groups = group_files(files, MediaType::Series);
        let order: Vec<&str> = groups[0].files.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(order, vec!["剧.S01E1.mkv", "剧.S01E2.mkv", "剧.S01E10.mkv"]);
    }

    #[test]
    fn files_at_library_root_become_own_work() {
        let files = vec![
            ScannedFile {
                path: "a.mkv".to_owned(),
                name: "a.2020.mkv".to_owned(),
                size: 1,
                modified: None,
                relative_dir: Vec::new(),
            },
            ScannedFile {
                path: "b.mkv".to_owned(),
                name: "b.2021.mkv".to_owned(),
                size: 1,
                modified: None,
                relative_dir: Vec::new(),
            },
        ];
        let groups = group_files(files, MediaType::Movie);
        assert_eq!(groups.len(), 2);
    }

    /// 一个目录里放同一系列的多部电影时，必须拆成多个作品。
    #[test]
    fn splits_multiple_movies_in_one_folder() {
        let files = vec![
            file(&["加勒比海盗"], "加勒比海盗1.2003.mkv"),
            file(&["加勒比海盗"], "加勒比海盗2：聚魂棺.2006.mkv"),
            file(&["加勒比海盗"], "加勒比海盗3：世界的尽头.2007.mkv"),
        ];
        let groups = group_files(files, MediaType::Movie);
        assert_eq!(groups.len(), 3, "应拆成 3 个作品: {:#?}", groups.iter().map(|g| &g.title).collect::<Vec<_>>());
        let years: Vec<Option<i64>> = groups.iter().map(|g| g.year).collect();
        assert_eq!(years, vec![Some(2003), Some(2006), Some(2007)]);
    }

    /// 同一部片的多版本（不同清晰度）仍应合并成一个作品。
    #[test]
    fn keeps_multiple_versions_of_same_movie_together() {
        let files = vec![
            file(&["沙丘"], "沙丘.2021.mkv"),
            file(&["沙丘"], "沙丘.2021.2160p.mkv"),
        ];
        let groups = group_files(files, MediaType::Movie);
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].files.len(), 2);
    }

    /// 动画库里的剧场版走电影接口，不按剧集塞进某一集。
    #[test]
    fn movie_title_in_anime_library_uses_movie_kind() {
        let movie = WorkGroup {
            key: "__title__:魔法少女小圆剧场版叛逆的物语".into(),
            parent_key: None,
            files: vec![file(
                &["魔法少女小圆全系列", "④ 剧场版 [新篇] 叛逆的物语 (2013.10)"],
                "魔法少女小圆 剧场版 叛逆的物语.2013.1080p.mp4",
            )],
            title: "魔法少女小圆 剧场版 叛逆的物语".into(),
            year: Some(2013),
        };
        assert_eq!(movie.tmdb_kind(MediaType::Anime), Some(TmdbKind::Movie));

        // 正传仍按剧集搜刮。
        let series = WorkGroup {
            key: "__title__:魔法少女小圆".into(),
            parent_key: None,
            files: vec![file(
                &["魔法少女小圆全系列", "① 魔法少女小圆 (2011.1)"],
                "魔法少女小圆.2011.S01E01.1080p.mp4",
            )],
            title: "魔法少女小圆".into(),
            year: Some(2011),
        };
        assert_eq!(series.tmdb_kind(MediaType::Anime), Some(TmdbKind::Tv));
    }

    /// 同一部剧的集数共享顶层目录时，合并成一个作品。
    #[test]
    fn never_splits_series_by_file() {
        let files = vec![
            file(&["老友记", "老友记S01.Friends.1994.1080p.Blu-ray.x265"], "老友记.1994.S01E01.1080p.mkv"),
            file(&["老友记", "老友记S01.Friends.1994.1080p.Blu-ray.x265"], "老友记.1994.S01E02.1080p.mkv"),
            file(&["老友记", "老友记S02.Friends.1995.1080p.Blu-ray.x265"], "老友记.1994.S02E01.1080p.mkv"),
        ];
        let groups = group_files(files, MediaType::Series);
        assert_eq!(groups.len(), 1, "同一标题的集数不应按文件拆开");
        assert_eq!(groups[0].files.len(), 3);
        assert_eq!(groups[0].title, "老友记");
        // 目录名没写年份，用文件名里的年份兜底。
        assert_eq!(groups[0].year, Some(1994));
    }

    /// 生日视频和私人视频按文件名各自成独立作品，标题取文件名而非目录名。
    #[test]
    fn private_videos_keep_their_own_titles() {
        let files = vec![
            file(&["私人视频"], "生日聚会.mp4"),
            file(&["私人视频"], "海边度假.mp4"),
            file(&["私人视频"], "婚礼片段.mp4"),
        ];
        let groups = group_files(files, MediaType::Video);
        assert_eq!(groups.len(), 3, "不同标题应各自成作品");

        let mut titles: Vec<&str> = groups.iter().map(|g| g.title.as_str()).collect();
        titles.sort_unstable();
        assert_eq!(titles, vec!["婚礼片段", "海边度假", "生日聚会"]);
    }

    /// 顶层目录是中文、文件名是罗马音时，作品名取目录（权威名）。
    #[test]
    fn top_folder_name_is_authoritative() {
        let files = vec![
            file(&["GirlsBandCry"], "少女乐队的呐喊.2024.S01E01.1080p.mp4"),
            file(&["GirlsBandCry"], "少女乐队的呐喊.2024.S01E02.1080p.mp4"),
        ];
        let groups = group_files(files, MediaType::Anime);
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].title, "GirlsBandCry");
    }

    /// 回归：带数字与不带数字的文件混排时 `natural_cmp` 必须满足全序，
    /// 否则 `sort_by` 会 panic（「comparison function does not implement a total order」）。
    /// 当时的环：10分钟挑战 < AyaKomatsu_… < CreamySpot3_… < 10分钟挑战。
    #[test]
    fn natural_cmp_is_total_order() {
        let names = [
            "10分钟挑战.mp4",
            "AyaKomatsu_超可爱白虎美少女.mp4",
            "CreamySpot3_绝美肥臀.mp4",
            "FC2_E罩杯白皙美人.mp4",
            "E2.mkv",
            "E10.mkv",
        ];
        let mut sorted: Vec<&str> = names.to_vec();
        sorted.sort_by(|a, b| natural_cmp(a, b));
        for (i, a) in sorted.iter().enumerate() {
            for b in sorted.iter().skip(i + 1) {
                assert_ne!(
                    natural_cmp(a, b),
                    std::cmp::Ordering::Greater,
                    "{a} 应排在 {b} 之前: {sorted:?}"
                );
            }
        }
        // 带集号的按数字升序：E2 在 E10 之前；不带数字的排在带数字的之后。
        let position = |name: &str| sorted.iter().position(|item| *item == name).unwrap();
        assert!(position("E2.mkv") < position("E10.mkv"));
        assert!(
            position("E10.mkv") < position("AyaKomatsu_超可爱白虎美少女.mp4"),
            "{sorted:?}"
        );
    }

    /// 回归：根目录混着带数字与不带数字的本地视频时，分组不应 panic。
    #[test]
    fn groups_mixed_numbered_and_unnumbered_files_without_panic() {
        let files = vec![
            file(&[], "10分钟挑战.mp4"),
            file(&[], "AyaKomatsu_超可爱白虎美少女.mp4"),
            file(&[], "CreamySpot3_绝美肥臀.mp4"),
            file(&[], "FC2_E罩杯白皙美人.mp4"),
        ];
        let groups = group_files(files, MediaType::Local);
        assert!(!groups.is_empty());
    }
}
