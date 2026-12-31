//! 演职员表的读写。
//!
//! 扫描阶段不抓演职员；打开详情页时抓一次 TMDB 演员表（见
//! `scrape::credits::fetch_credits`），缓存进 `persons` + `media_credits`。
//! `media_items.credits_status` 记录抓取结果，避免每次进页面都重复请求：
//!
//! | 状态 | 含义 | 下次进页面 |
//! | --- | --- | --- |
//! | `NULL` | 从未抓过 | 抓 |
//! | `ok` | 成功且有数据 | 直接用缓存 |
//! | `empty` | 成功但确实没有演职员 | 直接用缓存（不重试） |
//! | `error` | 失败（网络/限流） | 重试 |

use sqlx::{FromRow, SqlitePool};

use crate::scrape::credits::CreditEntry;

/// 详情页展示用的一条演职员（persons ⋈ media_credits）。
#[allow(dead_code)]
#[derive(Debug, Clone, Default, FromRow)]
pub struct CreditRow {
    pub name: String,
    pub character: Option<String>,
    pub image_path: Option<String>,
    pub source: String,
    /// 角色关联 id（Bangumi 动画有值，三次元演员为 NULL）。
    pub character_ref_id: Option<i64>,
    /// 角色定位（「主角」「配角」等，仅 Bangumi）。
    pub character_relation: Option<String>,
    /// 角色图本地路径（仅 Bangumi，下载后非空）。
    pub character_image_path: Option<String>,
}

/// 抓取状态，对应 `media_items.credits_status`。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CreditsStatus {
    /// 从未抓取。
    Missing,
    /// 成功且有数据。
    Ok,
    /// 成功但确认没有演职员。
    Empty,
    /// 上次抓取失败，可以重试。
    Error,
}

impl CreditsStatus {
    pub fn parse(value: Option<&str>) -> Self {
        match value {
            Some("ok") => Self::Ok,
            Some("empty") => Self::Empty,
            Some("error") => Self::Error,
            _ => Self::Missing,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Missing => "",
            Self::Ok => "ok",
            Self::Empty => "empty",
            Self::Error => "error",
        }
    }
}

/// 读取一个作品缓存的演职员。
pub async fn list(pool: &SqlitePool, media_item_id: i64) -> Result<Vec<CreditRow>, sqlx::Error> {
    sqlx::query_as::<_, CreditRow>(
        r#"
        SELECT p.name,
               c.character,
               p.image_path,
               p.source,
               c.character_ref_id,
               c.character_relation,
               ch.image_path AS character_image_path
        FROM media_credits c
        JOIN persons p ON p.id = c.person_id
        LEFT JOIN characters ch ON ch.id = c.character_ref_id
        WHERE c.media_item_id = ?1
        ORDER BY c.sort_order, c.id
        "#,
    )
    .bind(media_item_id)
    .fetch_all(pool)
    .await
}

/// 读取作品的抓取状态。
pub async fn status(pool: &SqlitePool, media_item_id: i64) -> Result<CreditsStatus, sqlx::Error> {
    let value: Option<String> =
        sqlx::query_scalar("SELECT credits_status FROM media_items WHERE id = ?1")
            .bind(media_item_id)
            .fetch_optional(pool)
            .await?
            .flatten();
    Ok(CreditsStatus::parse(value.as_deref()))
}

/// 用一次抓取结果替换该作品的演职员。
///
/// 人物按 `(source, source_id)` upsert：同一个演员出现在多部作品里只存一行，
/// 头像也只下载一次。已有的人物不覆盖名字（不同作品的语言可能不同，先到的
/// 那份通常更符合用户当前的语言设置）。
///
/// `status` 由调用方决定：抓取成功传 `Ok`/`Empty`，之后进页面直接用缓存。
pub async fn replace(
    pool: &SqlitePool,
    media_item_id: i64,
    entries: &[CreditEntry],
    status: CreditsStatus,
) -> Result<(), sqlx::Error> {
    let mut tx = pool.begin().await?;

    sqlx::query("DELETE FROM media_credits WHERE media_item_id = ?1")
        .bind(media_item_id)
        .execute(&mut *tx)
        .await?;

    for entry in entries {
        let person_id = upsert_person(&mut tx, entry).await?;
        let character_ref_id = match (entry.character_id, entry.character.as_deref()) {
            (Some(character_id), Some(character_name)) => {
                Some(upsert_character(&mut tx, entry, character_id, character_name).await?)
            }
            _ => None,
        };
        sqlx::query(
            r#"
            INSERT INTO media_credits
                (media_item_id, person_id, character, sort_order,
                 character_ref_id, character_relation)
            VALUES (?1, ?2, ?3, ?4, ?5, ?6)
            "#,
        )
        .bind(media_item_id)
        .bind(person_id)
        .bind(entry.character.as_deref())
        .bind(entry.sort_order)
        .bind(character_ref_id)
        .bind(entry.character_relation.as_deref())
        .execute(&mut *tx)
        .await?;
    }

    let fetched_at = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0);

    sqlx::query(
        "UPDATE media_items SET credits_status = ?2, credits_fetched_at = ?3 WHERE id = ?1",
    )
    .bind(media_item_id)
    .bind(status.as_str())
    .bind(fetched_at)
    .execute(&mut *tx)
    .await?;

    tx.commit().await
}

/// 只更新抓取状态（不动演职员数据）。
///
/// 详情页抓取失败时标 `Error`（下次进页面重试）；
/// 确认没有演职员时标 `Empty`（不再重试）。
pub async fn set_status(
    pool: &SqlitePool,
    media_item_id: i64,
    status: CreditsStatus,
) -> Result<(), sqlx::Error> {
    sqlx::query("UPDATE media_items SET credits_status = ?2 WHERE id = ?1")
        .bind(media_item_id)
        .bind(status.as_str())
        .execute(pool)
        .await?;
    Ok(())
}

/// 插入或更新一个人物，返回其本地 id。
///
/// 这里只写文本与头像的**远端地址**，不碰 `image_path`（本地文件路径）：
/// 图片由详情页按需下载，扫描时不该被图片 IO 拖慢。
async fn upsert_person(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    entry: &CreditEntry,
) -> Result<i64, sqlx::Error> {
    let existing: Option<i64> =
        sqlx::query_scalar("SELECT id FROM persons WHERE source = ?1 AND source_id = ?2")
            .bind(entry.source)
            .bind(entry.person_id)
            .fetch_optional(&mut **tx)
            .await?;

    match existing {
        Some(id) => {
            // 远端地址可能变（TMDB 换图），有新的就更新。
            sqlx::query(
                "UPDATE persons
                 SET image_url = COALESCE(?2, image_url),
                     name = CASE WHEN ?3 = '' THEN name ELSE ?3 END
                 WHERE id = ?1",
            )
            .bind(id)
            .bind(entry.image_url.as_deref())
            .bind(&entry.name)
            .execute(&mut **tx)
            .await?;
            Ok(id)
        }
        None => sqlx::query_scalar(
            r#"
            INSERT INTO persons (source, source_id, name, image_url, image_failed)
            VALUES (?1, ?2, ?3, ?4, 0)
            RETURNING id
            "#,
        )
        .bind(entry.source)
        .bind(entry.person_id)
        .bind(&entry.name)
        .bind(entry.image_url.as_deref())
        .fetch_one(&mut **tx)
        .await,
    }
}

/// 插入或更新一个角色（Bangumi），返回其本地 id。
///
/// 与人物一样按 `(source, source_id)` 复用：同一个角色跨作品只存一行，
/// 角色图只下载一次。同样只写远端地址，不碰本地 `image_path`。
async fn upsert_character(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    entry: &CreditEntry,
    character_id: i64,
    character_name: &str,
) -> Result<i64, sqlx::Error> {
    let existing: Option<i64> =
        sqlx::query_scalar("SELECT id FROM characters WHERE source = ?1 AND source_id = ?2")
            .bind(entry.source)
            .bind(character_id)
            .fetch_optional(&mut **tx)
            .await?;

    match existing {
        Some(id) => {
            sqlx::query(
                "UPDATE characters
                 SET image_url = COALESCE(?2, image_url),
                     name = CASE WHEN ?3 = '' THEN name ELSE ?3 END
                 WHERE id = ?1",
            )
            .bind(id)
            .bind(entry.character_image_url.as_deref())
            .bind(character_name)
            .execute(&mut **tx)
            .await?;
            Ok(id)
        }
        None => sqlx::query_scalar(
            r#"
            INSERT INTO characters (source, source_id, name, image_url, image_failed)
            VALUES (?1, ?2, ?3, ?4, 0)
            RETURNING id
            "#,
        )
        .bind(entry.source)
        .bind(character_id)
        .bind(character_name)
        .bind(entry.character_image_url.as_deref())
        .fetch_one(&mut **tx)
        .await,
    }
}

/// 一个还没下载角色图的人物。
#[derive(Debug, Clone, FromRow)]
pub struct PendingCharacterImage {
    pub character_id: i64,
    pub name: String,
    pub image_url: String,
}

/// 找出某部作品里「有远端角色图地址、但本地还没下」的角色。
pub async fn pending_character_images(
    pool: &SqlitePool,
    media_item_id: i64,
) -> Result<Vec<PendingCharacterImage>, sqlx::Error> {
    sqlx::query_as::<_, PendingCharacterImage>(
        r#"
        SELECT ch.id AS character_id, ch.name, ch.image_url
        FROM media_credits c
        JOIN characters ch ON ch.id = c.character_ref_id
        WHERE c.media_item_id = ?1
          AND ch.image_url IS NOT NULL AND ch.image_url <> ''
          AND ch.image_failed = 0
          AND (ch.image_path IS NULL OR ch.image_path = '')
        ORDER BY c.sort_order, c.id
        "#,
    )
    .bind(media_item_id)
    .fetch_all(pool)
    .await
}

/// 记录角色图已下载到本地的路径。
pub async fn set_character_image(
    pool: &SqlitePool,
    character_id: i64,
    image_path: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query("UPDATE characters SET image_path = ?2, image_failed = 0 WHERE id = ?1")
        .bind(character_id)
        .bind(image_path)
        .execute(pool)
        .await?;
    Ok(())
}

/// 记录角色图下载失败，避免每次进页面都重试同一个坏地址。
pub async fn mark_character_image_failed(
    pool: &SqlitePool,
    character_id: i64,
) -> Result<(), sqlx::Error> {
    sqlx::query("UPDATE characters SET image_failed = 1 WHERE id = ?1")
        .bind(character_id)
        .execute(pool)
        .await?;
    Ok(())
}

/// 一个还没下载头像的人物。
#[derive(Debug, Clone, FromRow)]
pub struct PendingAvatar {
    pub person_id: i64,
    pub source: String,
    pub name: String,
    pub image_url: String,
}

/// 找出某部作品里「有远端头像地址、但本地还没下」的人物。
///
/// 详情页用这个列表去补图。已经下载过的（`image_path` 存在且文件还在）
/// 会被跳过，所以反复进同一部作品不会重复请求。
/// Bangumi 的角色卡只展示角色图与 CV 名字，不下载声优头像；
/// 但没有角色关联的 Bangumi 演员（三次元 `/persons` 来的）仍需下载演员头像。
pub async fn pending_avatars(
    pool: &SqlitePool,
    media_item_id: i64,
) -> Result<Vec<PendingAvatar>, sqlx::Error> {
    sqlx::query_as::<_, PendingAvatar>(
        r#"
        SELECT p.id AS person_id, p.source, p.name, p.image_url
        FROM media_credits c
        JOIN persons p ON p.id = c.person_id
        WHERE c.media_item_id = ?1
          AND (p.source <> 'bangumi' OR c.character_ref_id IS NULL)
          AND p.image_url IS NOT NULL AND p.image_url <> ''
          AND p.image_failed = 0
          AND (p.image_path IS NULL OR p.image_path = '')
        ORDER BY c.sort_order, c.id
        "#,
    )
    .bind(media_item_id)
    .fetch_all(pool)
    .await
}

/// 记录头像已下载到本地的路径。
pub async fn set_avatar(
    pool: &SqlitePool,
    person_id: i64,
    image_path: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE persons SET image_path = ?2, image_failed = 0 WHERE id = ?1",
    )
    .bind(person_id)
    .bind(image_path)
    .execute(pool)
    .await?;
    Ok(())
}

/// 记录头像下载失败，避免每次进页面都重试同一个坏地址。
pub async fn mark_avatar_failed(pool: &SqlitePool, person_id: i64) -> Result<(), sqlx::Error> {
    sqlx::query("UPDATE persons SET image_failed = 1 WHERE id = ?1")
        .bind(person_id)
        .execute(pool)
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Database;

    fn temp_path(tag: &str) -> std::path::PathBuf {
        let unique = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let nonce = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        std::env::temp_dir().join(format!("mona-credits-{tag}-{unique}-{nonce}.db"))
    }

    async fn seed_library(pool: &SqlitePool) -> i64 {
        sqlx::query_scalar(
            "INSERT INTO libraries (name, storage_type, path, scrape, created_at)
             VALUES ('测试库', 'local', 'C:/tmp', 1, 0) RETURNING id",
        )
        .fetch_one(pool)
        .await
        .unwrap()
    }

    async fn seed_item(pool: &SqlitePool, library_id: i64, title: &str) -> i64 {
        sqlx::query_scalar(
            "INSERT INTO media_items (library_id, media_type, title)
             VALUES (?1, 'anime', ?2) RETURNING id",
        )
        .bind(library_id)
        .bind(title)
        .fetch_one(pool)
        .await
        .unwrap()
    }

    fn entry(
        person_id: i64,
        name: &str,
        character: &str,
        order: i64,
    ) -> crate::scrape::credits::CreditEntry {
        crate::scrape::credits::CreditEntry {
            person_id,
            source: "tmdb",
            name: name.to_owned(),
            character: Some(character.to_owned()),
            image_url: None,
            sort_order: order,
            character_id: None,
            character_image_url: None,
            character_relation: None,
        }
    }

    #[tokio::test]
    async fn stores_and_reloads_credits_in_order() {
        let path = temp_path("store");
        let db = Database::init(&path).await.unwrap();
        let library = seed_library(&db.pool).await;
        let id = seed_item(&db.pool, library, "测试动画").await;

        assert_eq!(status(&db.pool, id).await.unwrap(), CreditsStatus::Missing);

        replace(
            &db.pool,
            id,
            &[entry(5636, "田村睦心", "小林さん", 0), entry(15292, "桑原由気", "トール", 1)],
            CreditsStatus::Ok,
        )
        .await
        .unwrap();

        let rows = list(&db.pool, id).await.unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].name, "田村睦心");
        assert_eq!(rows[0].character.as_deref(), Some("小林さん"));
        assert_eq!(rows[1].name, "桑原由気");
        assert_eq!(rows[0].source, "tmdb");

        assert_eq!(status(&db.pool, id).await.unwrap(), CreditsStatus::Ok);

        db.pool.close().await;
        let _ = std::fs::remove_file(&path);
    }

    /// 同一个声优出现在两部作品里，persons 只能有一行。
    #[tokio::test]
    async fn same_person_across_works_is_stored_once() {
        let path = temp_path("dedupe");
        let db = Database::init(&path).await.unwrap();
        let library = seed_library(&db.pool).await;
        let first = seed_item(&db.pool, library, "银魂").await;
        let second = seed_item(&db.pool, library, "银魂 第二季").await;

        replace(&db.pool, first, &[entry(5636, "田村睦心", "角色A", 0)], CreditsStatus::Ok)
            .await
            .unwrap();
        replace(&db.pool, second, &[entry(5636, "田村睦心", "角色B", 0)], CreditsStatus::Ok)
            .await
            .unwrap();

        let persons: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM persons")
            .fetch_one(&db.pool)
            .await
            .unwrap();
        assert_eq!(persons, 1, "同一个人只应存一行");

        // 两处关联都指向同一个 person。
        let links: Vec<(i64, String)> =
            sqlx::query_as("SELECT person_id, character FROM media_credits ORDER BY media_item_id")
                .fetch_all(&db.pool)
                .await
                .unwrap();
        assert_eq!(links.len(), 2);
        assert_eq!(links[0].0, links[1].0);
        assert_eq!(links[0].1, "角色A");
        assert_eq!(links[1].1, "角色B");

        db.pool.close().await;
        let _ = std::fs::remove_file(&path);
    }

    /// 扫描写入的只有远端地址；本地图片由详情页补。
    /// 之后再扫一遍（远端地址缺失）时，已经下载好的本地图不该被清掉。
    #[tokio::test]
    async fn keeps_downloaded_avatar_when_rescan_has_no_url() {
        let path = temp_path("avatar");
        let db = Database::init(&path).await.unwrap();
        let library = seed_library(&db.pool).await;
        let a = seed_item(&db.pool, library, "A").await;
        let b = seed_item(&db.pool, library, "B").await;

        // 第一次扫描：带上远端地址。
        let mut with_url = entry(1, "某人", "角色", 0);
        with_url.image_url = Some("tmdb:/x.jpg".to_owned());
        replace(&db.pool, a, &[with_url], CreditsStatus::Ok).await.unwrap();

        // 详情页下载好了本地文件。
        set_avatar(&db.pool, 1, "C:/img/1.jpg").await.unwrap();

        // 第二次扫描没拿到远端地址（数据源缺图）。
        replace(&db.pool, b, &[entry(1, "某人", "另一个角色", 0)], CreditsStatus::Ok)
            .await
            .unwrap();

        let (local, remote): (Option<String>, Option<String>) =
            sqlx::query_as("SELECT image_path, image_url FROM persons")
                .fetch_one(&db.pool)
                .await
                .unwrap();
        assert_eq!(local.as_deref(), Some("C:/img/1.jpg"), "本地图不该被清掉");
        assert_eq!(remote.as_deref(), Some("tmdb:/x.jpg"));

        db.pool.close().await;
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn empty_result_marks_status_empty() {
        let path = temp_path("empty");
        let db = Database::init(&path).await.unwrap();
        let library = seed_library(&db.pool).await;
        let id = seed_item(&db.pool, library, "空").await;

        replace(&db.pool, id, &[], CreditsStatus::Empty).await.unwrap();
        assert_eq!(status(&db.pool, id).await.unwrap(), CreditsStatus::Empty);

        db.pool.close().await;
        let _ = std::fs::remove_file(&path);
    }

    /// 详情页抓取失败标 Error 可重试；重抓成功后状态转 Ok。
    #[tokio::test]
    async fn error_status_is_retryable_then_ok() {
        let path = temp_path("retry");
        let db = Database::init(&path).await.unwrap();
        let library = seed_library(&db.pool).await;
        let id = seed_item(&db.pool, library, "某动画").await;

        set_status(&db.pool, id, CreditsStatus::Error).await.unwrap();
        assert_eq!(status(&db.pool, id).await.unwrap(), CreditsStatus::Error);

        replace(&db.pool, id, &[entry(1, "某演员", "角色", 0)], CreditsStatus::Ok)
            .await
            .unwrap();
        assert_eq!(status(&db.pool, id).await.unwrap(), CreditsStatus::Ok);
        let rows = list(&db.pool, id).await.unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].source, "tmdb");

        db.pool.close().await;
        let _ = std::fs::remove_file(&path);
    }

    /// 还没下载头像的人只列一次；下过的不再重复出现。
    #[tokio::test]
    async fn pending_avatars_skips_downloaded_ones() {
        let path = temp_path("pending");
        let db = Database::init(&path).await.unwrap();
        let library = seed_library(&db.pool).await;
        let id = seed_item(&db.pool, library, "待补图").await;

        let mut first = entry(1, "甲", "角色A", 0);
        first.image_url = Some("tmdb:/a.jpg".to_owned());
        let mut second = entry(2, "乙", "角色B", 1);
        second.image_url = Some("tmdb:/b.jpg".to_owned());
        let third = entry(3, "丙", "角色C", 2); // 没有远端地址
        replace(&db.pool, id, &[first, second, third], CreditsStatus::Ok)
            .await
            .unwrap();

        let pending = pending_avatars(&db.pool, id).await.unwrap();
        assert_eq!(pending.len(), 2, "只有带远端地址的两个需要下载");

        // 下完一个，另一个仍然待下载。
        set_avatar(&db.pool, pending[0].person_id, "C:/img/a.jpg")
            .await
            .unwrap();
        let pending = pending_avatars(&db.pool, id).await.unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].person_id, 2);

        // 标记失败的不再重试。
        mark_avatar_failed(&db.pool, 2).await.unwrap();
        assert!(pending_avatars(&db.pool, id).await.unwrap().is_empty());

        db.pool.close().await;
        let _ = std::fs::remove_file(&path);
    }

    /// Bangumi 角色：同一角色跨作品只存一行，list 返回角色图与定位，
    /// 角色图与人物头像分开排队下载。
    #[tokio::test]
    async fn stores_bangumi_characters_with_images() {
        let path = temp_path("characters");
        let db = Database::init(&path).await.unwrap();
        let library = seed_library(&db.pool).await;
        let first = seed_item(&db.pool, library, "动画A").await;
        let second = seed_item(&db.pool, library, "动画B").await;

        let bangumi_entry = |person_id: i64, actor: &str, character_id: i64, character: &str, order: i64| {
            crate::scrape::credits::CreditEntry {
                person_id,
                source: "bangumi",
                name: actor.to_owned(),
                character: Some(character.to_owned()),
                image_url: Some(format!("https://lain.bgm.tv/pic/crt/m/actor{person_id}.jpg")),
                sort_order: order,
                character_id: Some(character_id),
                character_image_url: Some(format!(
                    "https://lain.bgm.tv/pic/crt/m/char{character_id}.jpg"
                )),
                character_relation: Some("主角".to_owned()),
            }
        };

        replace(
            &db.pool,
            first,
            &[bangumi_entry(1, "声优甲", 101, "角色甲", 0)],
            CreditsStatus::Ok,
        )
        .await
        .unwrap();
        replace(
            &db.pool,
            second,
            &[
                bangumi_entry(1, "声优甲", 101, "角色甲", 0),
                bangumi_entry(2, "声优乙", 102, "角色乙", 1),
            ],
            CreditsStatus::Ok,
        )
        .await
        .unwrap();

        // 角色跨作品复用：3 条关联只应有 2 行角色。
        let characters: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM characters")
            .fetch_one(&db.pool)
            .await
            .unwrap();
        assert_eq!(characters, 2);

        let rows = list(&db.pool, first).await.unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].name, "声优甲");
        assert_eq!(rows[0].character.as_deref(), Some("角色甲"));
        assert_eq!(rows[0].character_relation.as_deref(), Some("主角"));
        assert!(rows[0].character_image_path.is_none(), "图片由详情页补");

        // 角色图待下载列表不重复列出同一角色。
        let pending = pending_character_images(&db.pool, second).await.unwrap();
        assert_eq!(pending.len(), 2);
        set_character_image(&db.pool, pending[0].character_id, "C:/img/char.jpg")
            .await
            .unwrap();
        let pending = pending_character_images(&db.pool, second).await.unwrap();
        assert_eq!(pending.len(), 1);
        mark_character_image_failed(&db.pool, pending[0].character_id)
            .await
            .unwrap();
        assert!(pending_character_images(&db.pool, second).await.unwrap().is_empty());

        // 详情页读到下载好的角色图路径。
        let rows = list(&db.pool, second).await.unwrap();
        let with_image = rows
            .iter()
            .filter(|row| row.character_image_path.is_some())
            .count();
        assert_eq!(with_image, 1);

        db.pool.close().await;
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn replace_removes_previous_links_but_keeps_persons() {
        let path = temp_path("replace");
        let db = Database::init(&path).await.unwrap();
        let library = seed_library(&db.pool).await;
        let id = seed_item(&db.pool, library, "重抓").await;

        replace(&db.pool, id, &[entry(1, "旧的", "角色", 0)], CreditsStatus::Ok)
            .await
            .unwrap();
        replace(&db.pool, id, &[entry(2, "新的", "角色", 0)], CreditsStatus::Ok)
            .await
            .unwrap();

        let rows = list(&db.pool, id).await.unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].name, "新的");

        // 人物表保留历史记录（别处可能还引用着）。
        let persons: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM persons")
            .fetch_one(&db.pool)
            .await
            .unwrap();
        assert_eq!(persons, 2);

        db.pool.close().await;
        let _ = std::fs::remove_file(&path);
    }
}

#[cfg(test)]
mod reuse_e2e {
    //! 真实网络验证：同一个声优跨两部作品只存一行。
    //!
    //! `TMDB_TOKEN=... TMDB_PROXY=http://127.0.0.1:7890 cargo test -- --ignored credits_reuse`
    //!
    //! 用「小林家的龙女仆」S1/S2 做样本：两季声优大量重叠，
    //! persons 行数应明显少于关联行数。

    use super::*;
    use crate::db::Database;
    use crate::scrape::credits::fetch_credits;
    use crate::scrape::tmdb::{TmdbClient, TmdbKind};

    #[tokio::test]
    #[ignore = "需要 TMDB_TOKEN（可选 TMDB_PROXY）"]
    async fn credits_reuse_across_seasons() {
        let Ok(token) = std::env::var("TMDB_TOKEN") else {
            eprintln!("跳过：未设置 TMDB_TOKEN");
            return;
        };
        let unique = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let nonce = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("mona-reuse-{unique}-{nonce}.db"));
        let db = Database::init(&path).await.unwrap();

        let library: i64 = sqlx::query_scalar(
            "INSERT INTO libraries (name, storage_type, path, scrape, created_at)
             VALUES ('测试库', 'local', 'C:/tmp', 1, 0) RETURNING id",
        )
        .fetch_one(&db.pool)
        .await
        .unwrap();

        let proxy = std::env::var("TMDB_PROXY").ok();
        let client = TmdbClient::new(token, proxy.as_deref(), "zh-CN");

        let mut links_total = 0i64;
        for (title, year) in [("小林家的龙女仆", 2017i64), ("小林家的龙女仆S", 2021)] {
            let id: i64 = sqlx::query_scalar(
                "INSERT INTO media_items (library_id, media_type, title, year)
                 VALUES (?1, 'anime', ?2, ?3) RETURNING id",
            )
            .bind(library)
            .bind(title)
            .bind(year)
            .fetch_one(&db.pool)
            .await
            .unwrap();

            let hits = client.search(TmdbKind::Tv, title, Some(year)).await.expect("搜索应成功");
            let tmdb_id = hits.first().unwrap_or_else(|| panic!("{title} 应有结果")).id;
            let entries = fetch_credits(&client, TmdbKind::Tv, tmdb_id)
                .await
                .expect("抓取应成功");
            assert_eq!(
                entries.len(),
                crate::scrape::credits::MAX_CREDITS,
                "{title} 应存满 {MAX} 条",
                MAX = crate::scrape::credits::MAX_CREDITS
            );
            links_total += entries.len() as i64;
            replace(&db.pool, id, &entries, CreditsStatus::Ok).await.unwrap();
        }

        let persons: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM persons")
            .fetch_one(&db.pool)
            .await
            .unwrap();
        let links: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM media_credits")
            .fetch_one(&db.pool)
            .await
            .unwrap();
        let shared: Vec<String> = sqlx::query_scalar(
            r#"
            SELECT p.name
            FROM media_credits c JOIN persons p ON p.id = c.person_id
            GROUP BY p.id HAVING COUNT(*) > 1
            "#,
        )
        .fetch_all(&db.pool)
        .await
        .unwrap();

        println!(
            "两季共 {links} 条关联，persons 只有 {persons} 行，共用声优 {} 人：{}",
            shared.len(),
            shared.join(", ")
        );

        // 核心断言：关联数 > 人物数，说明确实复用了。
        assert_eq!(links, links_total);
        assert!(
            persons < links,
            "应存在跨作品复用：persons={persons} links={links}"
        );
        assert!(!shared.is_empty(), "两季应有共用的声优");

        // 抓取只写文本，不该有任何本地图片。
        let with_url: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM persons WHERE image_url IS NOT NULL")
                .fetch_one(&db.pool)
                .await
                .unwrap();
        let with_local: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM persons WHERE image_path IS NOT NULL")
                .fetch_one(&db.pool)
                .await
                .unwrap();
        println!("{persons} 个人物里，{with_url} 个带远端头像地址，{with_local} 个已下载本地图");
        assert!(with_url > 0, "抓取应写入远端头像地址");
        assert_eq!(with_local, 0, "抓取阶段不应下载任何图片");

        db.pool.close().await;
        let _ = std::fs::remove_file(&path);
    }
}
