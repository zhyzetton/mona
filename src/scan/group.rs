//! 把扫描到的文件按「作品」聚合，决定搜刮方式。
//!
//! WebDAV 网盘的常见组织是「分类 / 作品名 / [季] / 集」：
//!
//! ```text
//! 电影/奥本海默/奥本海默.2023.mkv
//! 剧集/请回答1988 (2015)/请回答1988.2015.S01E01.mp4
//! 剧集/相反的你和我/第一季/Seihantai....S01E01.mkv
//! 动画/濑户的花嫁/[DBD-Raws][Seto no Hanayome][01][1080P].mkv
//! 综艺/喜人奇妙夜第一季/第20240830期....mp4
//! ```
//!
//! 聚合规则：以「库根目录下、元素最少的祖先目录」作为作品单位。
//! 这样 `相反的你和我/第一季/xxx.mkv` 会归到「相反的你和我」，
//! 而不是把每一季当成独立作品。

use std::collections::BTreeMap;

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
    pub files: Vec<ScannedFile>,
    /// 搜刮用的标题与年份（取自文件名或目录名）。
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

/// 把文件按作品分组。
///
/// 分组由 `work_key` 决定，而它**优先用文件名标题**：
///
/// - 不同作品即使放在同一个目录（`加勒比海盗1/2/3`）也会自然分开；
/// - 同一作品即使分散在多个目录（`魔法少女小圆/第一季`、`/第二季`）也会聚合。
///
/// 文件名解析不出标题时才退回目录分组（这些文件最终作为未识别条目展示）。
pub fn group_files(files: Vec<ScannedFile>, media_type: MediaType) -> Vec<WorkGroup> {
    let mut groups: BTreeMap<String, Vec<ScannedFile>> = BTreeMap::new();

    for file in files {
        let key = work_key(&file, media_type);
        groups.entry(key).or_default().push(file);
    }

    groups
        .into_iter()
        .map(|(key, mut files)| {
            // 稳定排序，保证「按顺序当集数」的结果可复现。
            files.sort_by(|a, b| natural_cmp(&a.name, &b.name));
            let (title, year) = group_title(&key, &files);
            WorkGroup {
                key,
                files,
                title,
                year,
            }
        })
        .collect()
}

/// 同名作品里，这一项是否应当独占一个分组。
///
/// 判据：剧集/动画库里、没有集号、但文件名写了年份的文件。
/// `银魂.S01E01.mkv`（2006 动画）没有年份，`银魂.2017.mkv`（真人电影）有年份，
/// 两者标题归一化后完全相同；不按年份分开，电影就会被当成动画的某一集。
fn looks_like_separate_edition(media_type: MediaType, parsed: &ParsedName) -> bool {
    matches!(media_type, MediaType::Series | MediaType::Anime)
        && parsed.episode.is_none()
        && parsed.year.is_some()
}

/// 判断作品分组键。
///
/// **优先用文件名解析出的标题**：这是「搜刮只读文件名」的自然延伸——
/// 既然标题只来自文件名，作品边界也应该由文件名决定。
///
/// 例如 `魔法少女小圆全系列/` 下有四个不同作品：
///
/// ```text
/// ① 魔法少女小圆/魔法少女小圆.2011.S01E01.mp4   → 作品「魔法少女小圆」
/// 魔法纪录…/魔法纪录 魔法少女小圆外传.2020.S01E01.mp4 → 另一部作品
/// ```
///
/// 按外层目录分组会把它们并成一部，正传的集号还会和外传撞车。
///
/// 文件名解析不出标题时退回目录分组——这些文件最终作为未识别条目单独展示，
/// 按目录聚合能让它们在界面上聚在一起。
fn work_key(file: &ScannedFile, media_type: MediaType) -> String {
    let parsed = file.parsed();
    if is_usable_title(&parsed.title) {
        // 同名但年份差得远的是不同作品（`银魂.S01E01` 与 `银魂.2017.mkv`：
        // 前者是 2006 年的动画，后者是 2017 年的真人电影）。
        // 把年份并进 key，避免真人版被吸进动画、集号互相覆盖。
        if let Some(year) = parsed.year {
            if looks_like_separate_edition(media_type, &parsed) {
                return format!(
                    "__title__:{}:y{year}",
                    normalize_work_key(&parsed.title)
                );
            }
        }
        return format!("__title__:{}", normalize_work_key(&parsed.title));
    }

    if file.relative_dir.is_empty() {
        // 文件直接放在库根：以文件自身为一个作品。
        return format!("__file__:{}", file.path);
    }

    match media_type {
        // 电影不会按季分目录，但网盘里常有「系列名/单部」这样的两层结构，
        // 例如「东北警察故事/东北警察故事2（2023）/xxx.mkv」。
        // 取**最内层**目录，才能把每一部区分开。
        MediaType::Movie | MediaType::Documentary | MediaType::Concert => {
            file.relative_dir.join("/")
        }
        // 剧集/动画/综艺是「作品/季」，季目录要合并回作品层。
        MediaType::Series | MediaType::Anime | MediaType::Variety => {
            file.relative_dir.first().cloned().unwrap_or_default()
        }
        MediaType::Local | MediaType::Video | MediaType::Season | MediaType::Episode => {
            file.relative_dir.join("/")
        }
    }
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

/// 作品的标题与年份。
///
/// **只从文件名取**：网盘整理后文件名统一为 `名称.年份.SxxExx.清晰度`，
/// 这是最可靠的信息源。目录名常是简称、别名或罗马音
///（「死侍3」目录里其实是「死侍与金刚狼.2024.mkv」；
///  「GirlsBandCry」目录里文件名是「少女乐队的呐喊.2024.S01E01」），
/// 让它参与搜刮只会引入噪声。
///
/// 文件名解析不出标题时返回空标题，上层据此把它归为「未识别」。
fn group_title(
    key: &str,
    files: &[ScannedFile],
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

    // 文件名里的标题：取出现次数最多的那个（忽略个别花絮文件的杂项名）。
    // 同一作品的文件名标题应高度一致，统计能过滤掉噪声。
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
                // 年份取该标题下第一个非空的。
                if entry.2.is_none() {
                    entry.2 = parsed.year;
                }
            }
            None => counts.push((parsed.title, 1, parsed.year)),
        }
    }
    counts.sort_by(|a, b| b.1.cmp(&a.1));

    if let Some((title, count, year)) = counts.first() {
        // 覆盖 ≥50% 才采信；否则说明文件命名杂乱，不猜标题。
        let ratio = *count as f64 / files.len().max(1) as f64;
        if ratio >= 0.5 {
            return (title.clone(), *year);
        }
        // 虽未过半，但仍有一定数量文件带同一标题时也采用
        // （例如动画目录里混着大量花絮文件）。
        if *count >= 2 {
            return (title.clone(), *year);
        }
    }

    // 解析不出标题：交给上层归入「未识别」，不再用目录名兜底。
    (String::new(), None)
}

/// 标题是否足够具体，可以用来搜刮（排除纯编号、过短的罗马音片段）。
fn is_usable_title(title: &str) -> bool {
    let trimmed = title.trim();
    if trimmed.is_empty() || trimmed.chars().all(|ch| ch.is_ascii_digit()) {
        return false;
    }
    trimmed.chars().count() >= 2
}

/// 按文件名里的数字排序（`E2` 在 `E10` 之前）。
fn natural_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    match (last_number(a), last_number(b)) {
        (Some(num_a), Some(num_b)) => num_a.cmp(&num_b).then_with(|| a.cmp(b)),
        _ => a.cmp(b),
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
        // 标题来自文件名（目录名不参与）。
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

    /// 文件名是罗马音、目录名是中文时，**不再**用目录名当标题。
    ///
    /// 这是「搜刮只读文件名」的核心行为：目录名可能不准（别名、罗马音），
    /// 让它参与搜刮会引入噪声。
    #[test]
    fn romaji_filename_does_not_borrow_chinese_dir_name() {
        let files = vec![
            file(&["相反的你和我", "第一季"], "Seihantai.S01E01.mkv"),
            file(&["相反的你和我", "第一季"], "Seihantai.S01E02.mkv"),
        ];
        let groups = group_files(files, MediaType::Anime);
        assert_eq!(groups[0].title, "Seihantai", "应保留文件名里的标题");
    }

    #[test]
    fn groups_variety_by_folder() {
        let files = vec![
            file(&["喜人奇妙夜第一季"], "第20240830期.mp4"),
            file(&["喜人奇妙夜第一季"], "第20240831期.mp4"),
        ];
        let groups = group_files(files, MediaType::Variety);
        assert_eq!(groups.len(), 1);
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
    ///
    /// 回归：以前按目录分组，`电影/加勒比海盗/加勒比海盗1..3` 会被当成
    /// 一部作品，只有第一个文件能入库，其余文件从界面上消失。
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
            files: vec![file(
                &["魔法少女小圆全系列", "① 魔法少女小圆 (2011.1)"],
                "魔法少女小圆.2011.S01E01.1080p.mp4",
            )],
            title: "魔法少女小圆".into(),
            year: Some(2011),
        };
        assert_eq!(series.tmdb_kind(MediaType::Anime), Some(TmdbKind::Tv));
    }

    /// 同一部剧的集数共享文件名标题时，合并成一个作品。
    #[test]
    fn never_splits_series_by_file() {
        let files = vec![
            file(&["老友记"], "老友记.1994.S01E01.mkv"),
            file(&["老友记"], "老友记.1994.S01E02.mkv"),
            file(&["老友记"], "老友记.1994.S02E01.mkv"),
        ];
        let groups = group_files(files, MediaType::Series);
        assert_eq!(groups.len(), 1, "同一标题的集数不应按文件拆开");
        assert_eq!(groups[0].files.len(), 3);
        assert_eq!(groups[0].title, "老友记");
        assert_eq!(groups[0].year, Some(1994));
    }

    /// 标题不同的特辑/外传单独成一个作品，不与正传混在一起。
    #[test]
    fn splits_special_from_main_series() {
        let files = vec![
            file(&["老友记"], "老友记.1994.S01E01.mkv"),
            file(&["老友记"], "老友记重聚特辑.2021.mp4"),
        ];
        let groups = group_files(files, MediaType::Series);
        assert_eq!(groups.len(), 2, "特辑应单独成一个作品");
        let mut titles: Vec<&str> = groups.iter().map(|g| g.title.as_str()).collect();
        titles.sort_unstable();
        assert_eq!(titles, vec!["老友记", "老友记重聚特辑"]);
    }

    /// 目录名里的年份区间、修饰词不能进入搜刮标题。
    /// 目录名不再参与标题：解析不出文件名标题时返回空标题（由上层归入未识别）。
    #[test]
    fn does_not_use_directory_name_as_title() {
        let cases = [
            "生活大爆炸（2007-2018）",
            "不便的便利屋 不便な便利屋（电视剧版+SP）",
            "宽松世代又如何（2016 全10集)",
            "请回答1988\u{200e} (2015)",
        ];
        for dir in cases {
            // 文件名只有集号，没有任何标题信息。
            let groups = group_files(vec![file(&[dir], "S01E01.mkv")], MediaType::Series);
            assert_eq!(groups.len(), 1, "{dir}");
            assert_eq!(groups[0].title, "", "目录 {dir} 不应成为标题");
        }
    }

    /// 文件名已经是标准格式时，标题与年份优先取文件名，而不是目录名。
    ///
    /// 网盘整理后文件名统一为 `名称.年份.SxxExx.清晰度`，这是最可靠的信息；
    /// 目录名可能是罗马音（`GirlsBandCry`）或别名（`死侍3`）。
    #[test]
    fn prefers_filename_over_directory() {
        let files = vec![
            file(&["GirlsBandCry"], "少女乐队的呐喊.2024.S01E01.1080p.mp4"),
            file(&["GirlsBandCry"], "少女乐队的呐喊.2024.S01E02.1080p.mp4"),
        ];
        let groups = group_files(files, MediaType::Anime);
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].title, "少女乐队的呐喊", "应取文件名的中文名");
        assert_eq!(groups[0].year, Some(2024));

        // 电影同理：目录「死侍3」里其实是「死侍与金刚狼.2024.mkv」。
        let groups = group_files(
            vec![file(&["死侍3"], "死侍与金刚狼.2024.mkv")],
            MediaType::Movie,
        );
        assert_eq!(groups[0].title, "死侍与金刚狼");
        assert_eq!(groups[0].year, Some(2024));
    }

    /// 文件名标题各不相同的私人视频：各自成独立作品，标题取文件名而非目录名。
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
        assert!(
            groups.iter().all(|g| g.title != "私人视频"),
            "不应回退目录名"
        );
    }
}




