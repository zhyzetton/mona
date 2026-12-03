use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::Path;
use std::time::UNIX_EPOCH;

/// 缩略图最长边：海报墙单张卡片约 160-200 逻辑像素，2 倍屏下 400px 足够清晰。
pub const THUMB_MAX_WIDTH: u32 = 400;
pub const THUMB_MAX_HEIGHT: u32 = 600;
const JPEG_QUALITY: u8 = 82;

/// 为海报生成（或复用）缩略图，返回缩略图路径。
///
/// gpui 会按原始分辨率解码图片并常驻缓存，直接展示用户截图会导致内存占用过高，
/// 因此海报墙统一使用这里生成的缩略图。文件名包含源路径与修改时间，源图变化会自动换新文件。
pub fn ensure_thumbnail(source: &str, cache_dir: &Path) -> Option<String> {
    let source_path = Path::new(source);
    let metadata = std::fs::metadata(source_path).ok()?;
    let modified = metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|duration| duration.as_secs())
        .unwrap_or(0);

    let mut hasher = DefaultHasher::new();
    source.hash(&mut hasher);
    modified.hash(&mut hasher);
    let target = cache_dir.join(format!("{:016x}.jpg", hasher.finish()));

    if target.is_file() {
        return Some(path_string(&target));
    }

    std::fs::create_dir_all(cache_dir).ok()?;

    let image = image::ImageReader::open(source_path)
        .ok()?
        .with_guessed_format()
        .ok()?
        .decode()
        .ok()?;
    let thumbnail = image
        .thumbnail(THUMB_MAX_WIDTH, THUMB_MAX_HEIGHT)
        .to_rgb8();

    let file = std::fs::File::create(&target).ok()?;
    let mut writer = std::io::BufWriter::new(file);
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut writer, JPEG_QUALITY)
        .encode_image(&thumbnail)
        .ok()?;

    Some(path_string(&target))
}

fn path_string(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generates_and_reuses_thumbnail() {
        let root = std::env::temp_dir().join(format!(
            "mona-thumb-test-{}",
            std::time::SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();

        let source = root.join("cover.png");
        let source_image = image::RgbImage::from_fn(1600, 2400, |x, y| {
            image::Rgb([(x % 256) as u8, (y % 256) as u8, 128])
        });
        source_image.save(&source).unwrap();

        let cache = root.join("thumbs");
        let thumb = ensure_thumbnail(source.to_str().unwrap(), &cache).expect("应生成缩略图");
        let thumb_path = std::path::PathBuf::from(&thumb);
        assert!(thumb_path.is_file());

        let decoded = image::ImageReader::open(&thumb_path)
            .unwrap()
            .decode()
            .unwrap();
        assert!(decoded.width() <= THUMB_MAX_WIDTH);
        assert!(decoded.height() <= THUMB_MAX_HEIGHT);

        // 第二次直接复用。
        assert_eq!(
            ensure_thumbnail(source.to_str().unwrap(), &cache).as_deref(),
            Some(thumb.as_str())
        );

        let _ = std::fs::remove_dir_all(&root);
    }
}
