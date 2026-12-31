use std::time::{SystemTime, UNIX_EPOCH};

use sqlx::SqlitePool;

use crate::models::{Library, MediaType, MetadataSource};

pub async fn list(pool: &SqlitePool) -> Result<Vec<Library>, sqlx::Error> {
    sqlx::query_as::<_, Library>("SELECT * FROM libraries ORDER BY created_at, id")
        .fetch_all(pool)
        .await
}

/// 未隐藏的本地资源库（「本地」页按文件夹分组用）。
pub async fn list_visible_local(pool: &SqlitePool) -> Result<Vec<Library>, sqlx::Error> {
    sqlx::query_as::<_, Library>(
        "SELECT * FROM libraries
         WHERE storage_type = 'local' AND hidden = 0
         ORDER BY created_at, id",
    )
    .fetch_all(pool)
    .await
}

/// 切换隐藏状态。
pub async fn set_hidden(pool: &SqlitePool, id: i64, hidden: bool) -> Result<(), sqlx::Error> {
    sqlx::query("UPDATE libraries SET hidden = ?2 WHERE id = ?1")
        .bind(id)
        .bind(hidden)
        .execute(pool)
        .await?;
    Ok(())
}

/// 更新资源库的基础设置：名称、内容类型（None 表示按路径自动推断）、是否自动搜刮、元数据源。
pub async fn update_settings(
    pool: &SqlitePool,
    id: i64,
    name: &str,
    media_type: Option<MediaType>,
    scrape: bool,
    metadata_source: MetadataSource,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE libraries SET name = ?2, media_type = ?3, scrape = ?4, metadata_source = ?5 WHERE id = ?1",
    )
    .bind(id)
    .bind(name)
    .bind(media_type)
    .bind(scrape)
    .bind(metadata_source)
    .execute(pool)
    .await?;
    Ok(())
}

/// 切换单个资源库的 TMDB 搜刮开关。
pub async fn set_scrape(pool: &SqlitePool, id: i64, scrape: bool) -> Result<(), sqlx::Error> {
    sqlx::query("UPDATE libraries SET scrape = ?2 WHERE id = ?1")
        .bind(id)
        .bind(scrape)
        .execute(pool)
        .await?;
    Ok(())
}

fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or_default()
}

/// 新建本地媒体库，返回 id。`media_type` 为空时按路径自动推断。
pub async fn create_local(pool: &SqlitePool, name: &str, path: &str) -> Result<i64, sqlx::Error> {
    create_local_typed(pool, name, path, None).await
}

/// 新建本地媒体库并显式指定内容类型。
pub async fn create_local_typed(
    pool: &SqlitePool,
    name: &str,
    path: &str,
    media_type: Option<MediaType>,
) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar(
        r#"
        INSERT INTO libraries (name, storage_type, path, scrape, created_at, media_type)
        VALUES (?1, 'local', ?2, 0, ?3, ?4)
        RETURNING id
        "#,
    )
    .bind(name)
    .bind(path)
    .bind(now_secs())
    .bind(media_type)
    .fetch_one(pool)
    .await
}

/// 新建 WebDAV 媒体库。`url` 是完整的 WebDAV 地址，
/// 例如 `http://127.0.0.1:5244/dav/QuarkDrive/电影`。
#[allow(dead_code)]
pub async fn create_webdav(
    pool: &SqlitePool,
    name: &str,
    url: &str,
    username: &str,
    password: &str,
) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar(
        r#"
        INSERT INTO libraries
            (name, storage_type, path, webdav_username, webdav_password, scrape, created_at, media_type)
        VALUES (?1, 'webdav', ?2, ?3, ?4, 1, ?5, NULL)
        RETURNING id
        "#,
    )
    .bind(name)
    .bind(url)
    .bind(username)
    .bind(password)
    .bind(now_secs())
    .fetch_one(pool)
    .await
}

pub async fn delete(pool: &SqlitePool, id: i64) -> Result<(), sqlx::Error> {
    sqlx::query("DELETE FROM libraries WHERE id = ?1")
        .bind(id)
        .execute(pool)
        .await?;
    Ok(())
}
