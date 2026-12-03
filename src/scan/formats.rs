use std::path::Path;

/// 支持扫描的视频扩展名（小写，不含点）。
pub const VIDEO_EXTENSIONS: &[&str] = &[
    "mp4", "mkv", "avi", "mov", "wmv", "flv", "webm", "m4v", "mpg", "mpeg", "ts", "m2ts", "rmvb",
    "rm", "3gp", "vob", "ogv", "asf", "mts", "divx",
];

/// 可作为封面的图片扩展名，靠前的优先级更高。
pub const POSTER_EXTENSIONS: &[&str] = &["jpg", "jpeg", "png", "webp"];

pub fn extension(name: &str) -> Option<String> {
    Path::new(name)
        .extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| ext.to_ascii_lowercase())
}

pub fn file_stem(name: &str) -> Option<&str> {
    Path::new(name).file_stem().and_then(|stem| stem.to_str())
}

pub fn is_video(name: &str) -> bool {
    extension(name).is_some_and(|ext| VIDEO_EXTENSIONS.contains(&ext.as_str()))
}

pub fn is_poster(name: &str) -> bool {
    poster_priority(name).is_some()
}

/// 同名封面候选的优先级，数值越小越优先。
pub fn poster_priority(name: &str) -> Option<usize> {
    let ext = extension(name)?;
    POSTER_EXTENSIONS.iter().position(|candidate| *candidate == ext)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_video_extensions_case_insensitively() {
        assert!(is_video("clip.MP4"));
        assert!(is_video("a.b.mkv"));
        assert!(!is_video("poster.jpg"));
        assert!(!is_video("no-extension"));
    }

    #[test]
    fn extracts_stem_with_dots() {
        assert_eq!(file_stem("my clip.v2.mp4"), Some("my clip.v2"));
        assert_eq!(file_stem("no-extension"), Some("no-extension"));
    }

    #[test]
    fn ranks_poster_extensions() {
        assert_eq!(poster_priority("a.jpg"), Some(0));
        assert_eq!(poster_priority("a.PNG"), Some(2));
        assert_eq!(poster_priority("a.mp4"), None);
    }
}
