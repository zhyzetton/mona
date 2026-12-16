//! 外挂字幕（`.ass` / `.srt` 等）与视频文件的匹配。
//!
//! 播放器打开 WebDAV 直链时看不到同目录字幕，必须由 mona 先找到字幕并把
//! 本地副本传给播放器。网盘里的字幕命名比视频随意，这里按可信度从高到低匹配：
//!
//! 1. 同名：`xxx.ass` 匹配 `xxx.mkv`；
//! 2. 前缀：`xxx.chs.ass`、`xxx.zh-Hans.srt` 匹配 `xxx.mkv`；
//! 3. 同一集：`xxx.2019.S03E01.ass` 匹配年份不同的 `S03E01.mkv`；
//!    纯集号 `01.srt` 匹配目录里唯一的第 1 集。

use crate::scrape::parse;

/// 支持的外挂字幕扩展名，靠前的优先级更高（格式更完整、常见）。
pub const SUBTITLE_EXTENSIONS: &[&str] = &["ass", "ssa", "srt", "vtt", "sub", "sup"];

pub fn subtitle_priority(name: &str) -> Option<usize> {
    let ext = name.rsplit_once('.')?.1.to_ascii_lowercase();
    SUBTITLE_EXTENSIONS.iter().position(|candidate| *candidate == ext)
}

pub fn is_subtitle(name: &str) -> bool {
    subtitle_priority(name).is_some()
}

/// 目录里一个字幕文件。
#[derive(Debug, Clone)]
pub struct SubtitleEntry {
    pub name: String,
    pub path: String,
}

/// 目录里一个视频文件（用于匹配）。
#[derive(Debug, Clone)]
pub struct VideoProbe {
    pub name: String,
    pub season: Option<i64>,
    pub episode: Option<i64>,
}

/// 给目录里每个视频挑一个最匹配的字幕路径（下标与 `videos` 对齐）。
pub fn match_subtitles(videos: &[VideoProbe], subtitles: &[SubtitleEntry]) -> Vec<Option<String>> {
    let mut result: Vec<Option<String>> = vec![None; videos.len()];
    let mut best_score: Vec<i32> = vec![-1; videos.len()];

    for subtitle in subtitles {
        let Some(ext_rank) = subtitle_priority(&subtitle.name) else {
            continue;
        };
        let sub_stem = stem_lower(&subtitle.name);
        if sub_stem.is_empty() {
            continue;
        }
        let parsed_sub = parse::parse(&subtitle.name, None);

        for (index, video) in videos.iter().enumerate() {
            let video_stem = stem_lower(&video.name);
            if video_stem.is_empty() {
                continue;
            }
            let score = if sub_stem == video_stem {
                100 - ext_rank as i32
            } else if is_prefixed_by(&sub_stem, &video_stem) {
                80 - ext_rank as i32
            } else if episode_matches(video, &parsed_sub, videos, &sub_stem) {
                50 - ext_rank as i32
            } else {
                continue;
            };
            if score > best_score[index] {
                best_score[index] = score;
                result[index] = Some(subtitle.path.clone());
            }
        }
    }

    result
}

/// 字幕名是否在视频名后面追加了语言/版本后缀：`video.chs.ass` → `video.chs`。
fn is_prefixed_by(sub_stem: &str, video_stem: &str) -> bool {
    let Some(rest) = sub_stem.strip_prefix(video_stem) else {
        return false;
    };
    let Some(first) = rest.chars().next() else {
        return false;
    };
    matches!(first, '.' | '_' | '-' | ' ' | '[' | '(' | '（')
}

/// 按集号匹配：同一集、且该集在本目录里唯一。
///
/// 覆盖两种命名差异：
/// - 年份不同：`xxx.2017.S00E01.ass` vs `xxx.2016.S00E01.mkv`；
/// - 纯集号：`01.srt` vs `xxx.S01E01.mkv`。
fn episode_matches(
    video: &VideoProbe,
    parsed_sub: &parse::ParsedName,
    videos: &[VideoProbe],
    sub_stem: &str,
) -> bool {
    let Some(video_episode) = video.episode else {
        return false;
    };
    let Some(sub_episode) = parsed_sub.episode else {
        return false;
    };
    if video_episode != sub_episode {
        return false;
    }
    // 季号冲突：两边都有季号时必须一致。
    if let (Some(video_season), Some(sub_season)) = (video.season, parsed_sub.season) {
        if video_season != sub_season {
            return false;
        }
    }
    // 字幕必须看起来是集号（纯数字或带季/集标记），排除无关的英文文件名碰巧带数字。
    let looks_like_episode = sub_stem
        .chars()
        .all(|ch| ch.is_ascii_digit())
        || parsed_sub.season.is_some()
        || parsed_sub.episode.is_some();
    if !looks_like_episode {
        return false;
    }
    // 集号在本目录里必须唯一，否则不知道属于哪个视频。
    let same_episode = videos
        .iter()
        .filter(|candidate| {
            candidate.episode == Some(video_episode)
                && match (candidate.season, parsed_sub.season) {
                    (Some(candidate_season), Some(sub_season)) => candidate_season == sub_season,
                    _ => true,
                }
        })
        .count();
    same_episode == 1
}

fn stem_lower(name: &str) -> String {
    let stem = name.rsplit_once('.').map(|(stem, _)| stem).unwrap_or(name);
    stem.chars()
        .filter(|ch| !matches!(ch, '\u{200b}'..='\u{200f}' | '\u{feff}'))
        .flat_map(|ch| ch.to_lowercase())
        .collect::<String>()
        .trim()
        .to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sub(name: &str) -> SubtitleEntry {
        SubtitleEntry {
            name: name.to_owned(),
            path: format!("/dav/动画/随便/{name}"),
        }
    }

    fn video(name: &str, season: Option<i64>, episode: Option<i64>) -> VideoProbe {
        VideoProbe {
            name: name.to_owned(),
            season,
            episode,
        }
    }

    #[test]
    fn matches_exact_stem() {
        let videos = vec![video("古见同学有交流障碍症.2021.S01E01.mkv", Some(1), Some(1))];
        let subtitles = vec![sub("古见同学有交流障碍症.2021.S01E01.ass")];
        let matched = match_subtitles(&videos, &subtitles);
        assert_eq!(
            matched[0].as_deref(),
            Some("/dav/动画/随便/古见同学有交流障碍症.2021.S01E01.ass")
        );
    }

    #[test]
    fn prefers_ass_over_srt_for_same_video() {
        let videos = vec![video("剧.S01E01.mkv", Some(1), Some(1))];
        let subtitles = vec![sub("剧.S01E01.srt"), sub("剧.S01E01.ass")];
        let matched = match_subtitles(&videos, &subtitles);
        assert!(matched[0].as_deref().unwrap().ends_with(".ass"));
    }

    #[test]
    fn matches_language_suffix() {
        let videos = vec![video("死侍与金刚狼.2024.mkv", None, None)];
        let subtitles = vec![sub("死侍与金刚狼.2024.chs&eng.ass")];
        let matched = match_subtitles(&videos, &subtitles);
        assert!(matched[0].is_some());
    }

    #[test]
    fn matches_same_episode_with_different_year() {
        let videos = vec![
            video("宽松世代又如何.2016.S00E01.1080p.mkv", Some(0), Some(1)),
            video("宽松世代又如何.2016.S00E02.1080p.mkv", Some(0), Some(2)),
        ];
        let subtitles = vec![sub("宽松世代又如何.2017.S00E01.1080p.ass")];
        let matched = match_subtitles(&videos, &subtitles);
        assert!(matched[0].is_some(), "年份不同但 S00E01 应匹配");
        assert!(matched[1].is_none());
    }

    #[test]
    fn matches_bare_episode_number_subtitle() {
        let videos = vec![
            video("对不起青春.2014.S01E01.mkv", Some(1), Some(1)),
            video("对不起青春.2014.S01E02.mkv", Some(1), Some(2)),
        ];
        let subtitles = vec![sub("01.srt")];
        let matched = match_subtitles(&videos, &subtitles);
        assert!(matched[0].is_some(), "01.srt 应匹配 E01");
        assert!(matched[1].is_none());
    }

    #[test]
    fn does_not_match_ambiguous_episode_without_season() {
        // 两季放在同一目录且都有 E01：01.srt 无法判断属于哪一季，不匹配。
        let videos = vec![
            video("剧.S01E01.mkv", Some(1), Some(1)),
            video("剧.S02E01.mkv", Some(2), Some(1)),
        ];
        let subtitles = vec![sub("01.srt")];
        let matched = match_subtitles(&videos, &subtitles);
        assert!(matched.iter().all(Option::is_none));
    }

    #[test]
    fn ignores_unrelated_subtitles() {
        let videos = vec![video("剧.S01E01.mkv", Some(1), Some(1))];
        let subtitles = vec![sub("说明.txt"), sub("notes.srt")];
        let matched = match_subtitles(&videos, &subtitles);
        assert!(matched[0].is_none());
    }
}
