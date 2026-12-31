//! 演职员表抓取：TMDB 演员表。
//!
//! 打开详情页时抓一次并缓存进库（见 `repository::credits`），扫描阶段
//! 不请求——每部作品少一次网络往返，整库扫描明显更快。
//!
//! 只取主要角色：详情页是浏览用的，按 `MAX_CREDITS` 截断即可。

use crate::scrape::bangumi::BangumiClient;
use crate::scrape::tmdb::{Actor as TmdbActor, TmdbClient, TmdbError, TmdbKind};

/// 每部作品最多存多少个演职员。只要主要角色，不导全表。
pub const MAX_CREDITS: usize = 10;

/// 图片下载并发度。实测 TMDB 的图片 CDN 在 4 路时稳定，
/// 再高就开始掉图（20 张并发会掉 2 张），而 4 路已能把
/// 10 张串行的 3.3s 压到 1s 左右。
pub const CONCURRENCY: usize = 4;

/// 按固定并发度执行一批 future，保持输入顺序返回结果。
///
/// tokio 的 `JoinSet` 是乱序完成的，这里把结果按索引放回原位——
/// 演员表的顺序就是「主角在前」，乱序会让最重要的人排到末尾。
pub async fn concurrent_map<F, T>(futures: impl Iterator<Item = F>, limit: usize) -> Vec<T>
where
    F: std::future::Future<Output = T> + Send + 'static,
    T: Send + 'static,
{
    let mut iter = futures.enumerate();
    let mut set = tokio::task::JoinSet::new();
    let mut results: Vec<(usize, T)> = Vec::new();
    let mut in_flight = 0usize;

    loop {
        while in_flight < limit {
            match iter.next() {
                Some((index, future)) => {
                    in_flight += 1;
                    set.spawn(async move { (index, future.await) });
                }
                None => break,
            }
        }

        if in_flight == 0 {
            break;
        }

        match set.join_next().await {
            Some(Ok(result)) => {
                in_flight -= 1;
                results.push(result);
            }
            // 单个下载任务 panic 不该拖垮整个列表，跳过继续。
            Some(Err(_)) => in_flight -= 1,
            None => break,
        }
    }

    results.sort_by_key(|(index, _)| *index);
    results.into_iter().map(|(_, value)| value).collect()
}

/// 一条演职员记录：某个人在这个作品里演了/配了谁。
#[derive(Debug, Clone, Default)]
pub struct CreditEntry {
    /// 数据源里的 person id。
    pub person_id: i64,
    /// 数据源标识：`"tmdb"` 或 `"bangumi"`。
    pub source: &'static str,
    pub name: String,
    pub character: Option<String>,
    /// 远端头像地址（`tmdb:` 前缀 + 相对路径，或 Bangumi 完整 URL）。详情页据此下载。
    pub image_url: Option<String>,
    pub sort_order: i64,
    /// 角色（仅 Bangumi 有独立角色图）：数据源里的角色 id。
    pub character_id: Option<i64>,
    /// 角色立绘远端地址（Bangumi 完整 URL）。
    pub character_image_url: Option<String>,
    /// 「主角」「配角」等角色定位。
    pub character_relation: Option<String>,
}

/// 抓取一个作品的演职员表（只取文本，不下载图片）。
///
/// 图片刻意不在这里下载：头像地址先记进 `persons.image_url`，
/// 等用户真正打开某部作品的详情页时再补图。
pub async fn fetch_credits(
    client: &TmdbClient,
    kind: TmdbKind,
    tmdb_id: i64,
) -> Result<Vec<CreditEntry>, String> {
    let actors = client.credits(kind, tmdb_id).await.map_err(|err| match err {
        TmdbError::MissingToken => "未配置 TMDB 令牌".to_owned(),
        other => other.to_string(),
    })?;
    Ok(tmdb_entries(actors))
}

/// 抓取某一季的演员表（每季演职员可能不同）。
pub async fn fetch_season_credits(
    client: &TmdbClient,
    tv_id: i64,
    season: i64,
) -> Result<Vec<CreditEntry>, String> {
    let actors = client
        .season_credits(tv_id, season)
        .await
        .map_err(|err| match err {
            TmdbError::MissingToken => "未配置 TMDB 令牌".to_owned(),
            other => other.to_string(),
        })?;
    Ok(tmdb_entries(actors))
}

/// TMDB 的演员表转成入库记录（按 `order` 截断，TMDB 已按重要性排序）。
fn tmdb_entries(actors: Vec<TmdbActor>) -> Vec<CreditEntry> {
    actors
        .into_iter()
        .take(MAX_CREDITS)
        .enumerate()
        .map(|(order, actor)| CreditEntry {
            person_id: actor.id,
            source: "tmdb",
            name: actor.name,
            character: actor.character,
            // 头像存远端地址，详情页再下载。
            image_url: actor.profile_path.map(|path| format!("tmdb:{path}")),
            sort_order: order as i64,
            ..Default::default()
        })
        .collect()
}

/// 抓取动画的声优表（Bangumi：角色 → 声优）。
///
/// Bangumi 的 `characters` 接口按角色重要性排序，每个角色带声优列表
/// （通常一位）和角色立绘。这里转成 `CreditEntry`：person 是声优，
/// character 是角色名，并携带角色 id / 立绘 / 定位供详情页展示。
pub async fn fetch_bangumi_credits(
    client: &BangumiClient,
    bangumi_id: i64,
) -> Result<Vec<CreditEntry>, String> {
    let characters = client
        .characters(bangumi_id)
        .await
        .map_err(|err| err.to_string())?;
    let mut entries = Vec::new();
    for character in characters {
        if character.name.trim().is_empty() {
            continue;
        }
        for actor in character.actors {
            if entries.len() >= MAX_CREDITS {
                return Ok(entries);
            }
            entries.push(CreditEntry {
                person_id: actor.id,
                source: "bangumi",
                name: actor.name,
                character: Some(character.name.clone()),
                image_url: actor.image_url,
                sort_order: entries.len() as i64,
                character_id: Some(character.id),
                character_image_url: character.image_url.clone(),
                character_relation: character.relation.clone(),
            });
        }
    }
    Ok(entries)
}

/// 抓取 Bangumi 三次元（日剧/真人电影等）的演员表：
/// 用 `/persons` 接口里「主演」「配角」分组，普通演员头像卡展示。
pub async fn fetch_bangumi_person_credits(
    client: &BangumiClient,
    bangumi_id: i64,
) -> Result<Vec<CreditEntry>, String> {
    let persons = client
        .persons(bangumi_id)
        .await
        .map_err(|err| err.to_string())?;
    let mut entries = Vec::new();
    for wanted in ["主演", "配角"] {
        for person in persons.iter().filter(|person| person.relation == wanted) {
            if entries.len() >= MAX_CREDITS {
                return Ok(entries);
            }
            if person.name.trim().is_empty() {
                continue;
            }
            if entries.iter().any(|existing: &CreditEntry| existing.person_id == person.id) {
                continue;
            }
            entries.push(CreditEntry {
                person_id: person.id,
                source: "bangumi",
                name: person.name.clone(),
                character: None,
                image_url: person.image_url.clone(),
                sort_order: entries.len() as i64,
                character_id: None,
                character_image_url: None,
                character_relation: None,
            });
        }
    }
    Ok(entries)
}

/// 按 Bangumi 条目类型抓取演职员：动画走角色+原配声优，其余走主演/配角演员。
pub async fn fetch_bangumi_credits_for_subject(
    client: &BangumiClient,
    bangumi_id: i64,
) -> Result<Vec<CreditEntry>, String> {
    let subject_type = client
        .subject_info(bangumi_id)
        .await
        .map(|info| info.subject_type)
        .unwrap_or(crate::scrape::bangumi::SUBJECT_TYPE_ANIME);
    if subject_type == crate::scrape::bangumi::SUBJECT_TYPE_ANIME {
        let credits = fetch_bangumi_credits(client, bangumi_id).await?;
        if !credits.is_empty() {
            return Ok(credits);
        }
        fetch_bangumi_person_credits(client, bangumi_id).await
    } else {
        let credits = fetch_bangumi_person_credits(client, bangumi_id).await?;
        if !credits.is_empty() {
            return Ok(credits);
        }
        fetch_bangumi_credits(client, bangumi_id).await
    }
}

/// 下载一个人物头像到本地，返回本地路径。
///
/// 只有详情页会调用。TMDB 的 `image_url` 带 `tmdb:` 前缀（相对路径，
/// 需要拼尺寸）；Bangumi 的 `image_url` 是完整 URL，走 `bangumi` 客户端。
pub async fn download_person_avatar(
    tmdb: Option<&TmdbClient>,
    bangumi: Option<&BangumiClient>,
    image_dir: &std::path::Path,
    source: &str,
    person_id: i64,
    name: &str,
    image_url: &str,
) -> Option<String> {
    let target = image_dir.join(format!("{source}-person-{person_id}.jpg"));
    if target.is_file() {
        return Some(target.to_string_lossy().into_owned());
    }

    // 先下到临时文件，再居中裁成正方形：圆形头像需要图片本身是正方形，
    // 否则竖版肖像在 Cover 放大会把圆角画到可见区域之外，只剩上半圆。
    let raw_target = image_dir.join(format!("{source}-person-{person_id}.orig"));
    let downloaded = if source == "bangumi" {
        match bangumi {
            Some(client) => client.download_image(image_url, &raw_target).await,
            None => return None,
        }
        .map_err(|err| err.to_string())
    } else {
        let remote = match image_url.strip_prefix("tmdb:") {
            Some(remote) => remote,
            None => return None,
        };
        match tmdb {
            Some(client) => client.download_image(remote, "w185", &raw_target).await,
            None => return None,
        }
        .map_err(|err| err.to_string())
    };

    match downloaded {
        Ok(()) => {
            if crop_to_square(&raw_target, &target).is_ok() {
                let _ = std::fs::remove_file(&raw_target);
                Some(target.to_string_lossy().into_owned())
            } else {
                // 裁剪失败就退回原图，至少还有头像可看。
                let _ = std::fs::rename(&raw_target, &target);
                Some(target.to_string_lossy().into_owned())
            }
        }
        Err(err) => {
            println!("[头像失败] {name}: {err}");
            None
        }
    }
}

/// 角色卡宽高比（与详情页角色立绘尺寸 88×118 一致）。
pub const CHARACTER_CARD_ASPECT: f32 = 88.0 / 118.0;

/// 下载一个角色立绘到本地，返回本地路径。
///
/// Bangumi 的角色图多为极长的竖版全身立绘（宽高比约 0.35），直接按卡片
/// 比例居中裁切会只剩腰和裙子。这里在下载后按角色卡比例**顶部对齐**裁切
/// （保留头部与上半身），再交给详情页展示。
pub async fn download_character_image(
    bangumi: Option<&BangumiClient>,
    image_dir: &std::path::Path,
    character_id: i64,
    name: &str,
    image_url: &str,
) -> Option<String> {
    let target = image_dir.join(format!("bangumi-character-{character_id}.img"));
    if target.is_file() {
        // 旧缓存可能是未经裁切的竖图：本地直接裁切，不重新下载。
        let _ = normalize_character_image(&target);
        return Some(target.to_string_lossy().into_owned());
    }
    let Some(client) = bangumi else {
        return None;
    };
    let raw_target = image_dir.join(format!("bangumi-character-{character_id}.orig"));
    match client.download_image(image_url, &raw_target).await {
        Ok(()) => match crop_character_to_card(&raw_target, &target) {
            Ok(()) => {
                let _ = std::fs::remove_file(&raw_target);
                Some(target.to_string_lossy().into_owned())
            }
            Err(err) => {
                println!("[角色图裁切失败] {name}: {err}");
                let _ = std::fs::rename(&raw_target, &target);
                Some(target.to_string_lossy().into_owned())
            }
        },
        Err(err) => {
            println!("[角色图失败] {name}: {err}");
            None
        }
    }
}

/// 若本地图片的比例不是角色卡比例，就按比例裁切（顶部对齐）并写回原文件。
pub fn normalize_character_image(path: &std::path::Path) -> Result<(), String> {
    let (width, height) = image::ImageReader::open(path)
        .map_err(|err| format!("读取角色图失败: {err}"))?
        .with_guessed_format()
        .map_err(|err| format!("识别角色图格式失败: {err}"))?
        .into_dimensions()
        .map_err(|err| format!("读取角色图尺寸失败: {err}"))?;
    if width == 0 || height == 0 {
        return Err("角色图尺寸为 0".to_owned());
    }
    let current = width as f32 / height as f32;
    if (current - CHARACTER_CARD_ASPECT).abs() / CHARACTER_CARD_ASPECT < 0.03 {
        return Ok(());
    }
    crop_character_to_card(path, path)
}

/// 按角色卡比例裁切角色立绘（顶部对齐保留头部），输出为 JPEG。
fn crop_character_to_card(
    source: &std::path::Path,
    target: &std::path::Path,
) -> Result<(), String> {
    use std::io::BufWriter;

    let image = image::ImageReader::open(source)
        .map_err(|err| format!("读取角色图失败: {err}"))?
        .with_guessed_format()
        .map_err(|err| format!("识别角色图格式失败: {err}"))?
        .decode()
        .map_err(|err| format!("解码角色图失败: {err}"))?;
    let (width, height) = (image.width(), image.height());
    if width == 0 || height == 0 {
        return Err("角色图尺寸为 0".to_owned());
    }
    let current = width as f32 / height as f32;
    let (crop_w, crop_h) = if current > CHARACTER_CARD_ASPECT {
        // 太宽：按高度裁宽，水平居中。
        let crop_w = ((height as f32) * CHARACTER_CARD_ASPECT).round().max(1.0) as u32;
        (crop_w.min(width), height)
    } else {
        // 太窄（长竖图）：按宽度裁高，顶部对齐保留头部。
        let crop_h = ((width as f32) / CHARACTER_CARD_ASPECT).round().max(1.0) as u32;
        (width, crop_h.min(height))
    };
    let x = (width - crop_w) / 2;
    let cropped = image.crop_imm(x, 0, crop_w, crop_h).to_rgb8();

    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent).map_err(|err| format!("创建目录失败: {err}"))?;
    }
    let file = std::fs::File::create(target).map_err(|err| format!("写入角色图失败: {err}"))?;
    let mut writer = BufWriter::new(file);
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut writer, 88)
        .encode_image(&cropped)
        .map_err(|err| format!("编码角色图失败: {err}"))
}

/// 居中裁成正方形并写回目标文件。
fn crop_to_square(source: &std::path::Path, target: &std::path::Path) -> Result<(), String> {
    let image = image::open(source).map_err(|err| format!("读取头像失败: {err}"))?;
    let (width, height) = (image.width(), image.height());
    let side = width.min(height);
    let x = (width - side) / 2;
    let y = (height - side) / 2;
    image
        .crop_imm(x, y, side, side)
        .save(target)
        .map_err(|err| format!("保存裁剪头像失败: {err}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 真实网络验证：动画声优只保留原配，不混入中配 CV。
    ///
    /// `TMDB_PROXY=http://127.0.0.1:7890 cargo test -- --ignored bangumi_credits_original_only`
    #[tokio::test]
    #[ignore = "需要网络访问 Bangumi（可选 TMDB_PROXY）"]
    async fn bangumi_credits_original_only() {
        let proxy = std::env::var("TMDB_PROXY").ok();
        let client = BangumiClient::new(proxy.as_deref());
        // 小林家的龙女仆：Bangumi 条目里每位主角同时有日配原配与中配。
        let entries = fetch_bangumi_credits(&client, 179949)
            .await
            .expect("抓取应成功");
        let names: Vec<&str> = entries.iter().map(|entry| entry.name.as_str()).collect();
        println!("声优：{names:?}");
        assert!(names.contains(&"田村睦心"), "应包含原配声优: {names:?}");
        for dub in ["常蓉珊", "钱琛", "沈欣如", "贺文潇", "李诗萌"] {
            assert!(!names.contains(&dub), "不应混入中配声优 {dub}: {names:?}");
        }
    }

    fn actor(id: i64, name: &str) -> TmdbActor {
        TmdbActor {
            id,
            name: name.to_owned(),
            character: Some(format!("角色{id}")),
            profile_path: Some(format!("/p{id}.jpg")),
        }
    }

    #[test]
    fn truncates_to_max_credits_and_prefixes_image() {
        let actors: Vec<TmdbActor> = (0..25).map(|i| actor(i, &format!("演员{i}"))).collect();
        let entries = tmdb_entries(actors);
        assert_eq!(entries.len(), MAX_CREDITS);
        assert_eq!(entries[0].image_url.as_deref(), Some("tmdb:/p0.jpg"));
        assert_eq!(entries[0].sort_order, 0);
        assert!(entries.iter().all(|entry| entry.source == "tmdb"));
    }

    #[test]
    fn missing_profile_path_yields_no_image_url() {
        let entries = tmdb_entries(vec![TmdbActor {
            id: 1,
            name: "某人".to_owned(),
            character: None,
            profile_path: None,
        }]);
        assert_eq!(entries.len(), 1);
        assert!(entries[0].image_url.is_none());
    }

    /// 长竖图角色立绘按角色卡比例顶部对齐裁切：头部在画面里，宽高比接近 88:118。
    #[test]
    fn crops_tall_character_image_from_top_to_card_aspect() {
        let root = std::env::temp_dir().join(format!(
            "mona-char-crop-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap().as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let source = root.join("tall.png");
        // 顶部 1/3 涂红（头部），下方涂蓝（身体），模拟长竖图 200x700。
        let img = image::RgbImage::from_fn(200, 700, |_, y| {
            if y < 233 {
                image::Rgb([255, 0, 0])
            } else {
                image::Rgb([0, 0, 255])
            }
        });
        img.save(&source).unwrap();

        let target = root.join("card.img");
        crop_character_to_card(&source, &target).unwrap();
        let (w, h) = image::ImageReader::open(&target)
            .unwrap()
            .with_guessed_format()
            .unwrap()
            .into_dimensions()
            .unwrap();
        let ratio = w as f32 / h as f32;
        assert!(
            (ratio - CHARACTER_CARD_ASPECT).abs() < 0.05,
            "裁切后比例应接近角色卡：{w}x{h}={ratio}"
        );
        // 顶部应是红色（头部保留），不是蓝色。
        let decoded = image::ImageReader::open(&target)
            .unwrap()
            .with_guessed_format()
            .unwrap()
            .decode()
            .unwrap()
            .to_rgb8();
        let top = decoded.get_pixel(w / 2, 2);
        assert!(top[0] > 200 && top[2] < 80, "顶部应保留头部（红），实际 {top:?}");
        // 之前长竖图被裁成了中间（蓝色）。
        let bottom = decoded.get_pixel(w / 2, h - 3);
        assert!(bottom[2] > 150 || bottom[0] > 150);

        let _ = std::fs::remove_dir_all(&root);
    }
}