//! WebDAV「源」的增删查。
//!
//! 源是添加媒体库的浏览起点（服务器地址 + 凭据）。真正的媒体库仍然
//! 落在 `libraries` 表里，两者互不影响。

use std::time::{SystemTime, UNIX_EPOCH};

use sqlx::SqlitePool;

use crate::models::WebDavSource;

fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or_default()
}

pub async fn list(pool: &SqlitePool) -> Result<Vec<WebDavSource>, sqlx::Error> {
    sqlx::query_as::<_, WebDavSource>("SELECT * FROM webdav_sources ORDER BY created_at, id")
        .fetch_all(pool)
        .await
}

#[allow(dead_code)]
pub async fn get(pool: &SqlitePool, id: i64) -> Result<Option<WebDavSource>, sqlx::Error> {
    sqlx::query_as::<_, WebDavSource>("SELECT * FROM webdav_sources WHERE id = ?1")
        .bind(id)
        .fetch_optional(pool)
        .await
}

/// 新建源，返回 id。URL 末尾的斜杠会被去掉，便于后续拼接子目录。
pub async fn create(
    pool: &SqlitePool,
    name: &str,
    url: &str,
    username: &str,
    password: &str,
) -> Result<i64, sqlx::Error> {
    let url = url.trim().trim_end_matches('/');
    sqlx::query_scalar(
        r#"
        INSERT INTO webdav_sources (name, url, username, password, created_at)
        VALUES (?1, ?2, ?3, ?4, ?5)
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
    sqlx::query("DELETE FROM webdav_sources WHERE id = ?1")
        .bind(id)
        .execute(pool)
        .await?;
    Ok(())
}

/// 更新源名称、地址与凭据。
pub async fn update(
    pool: &SqlitePool,
    id: i64,
    name: &str,
    url: &str,
    username: &str,
    password: &str,
) -> Result<(), sqlx::Error> {
    let url = url.trim().trim_end_matches('/');
    sqlx::query(
        r#"
        UPDATE webdav_sources
        SET name = ?2, url = ?3, username = ?4, password = ?5
        WHERE id = ?1
        "#,
    )
    .bind(id)
    .bind(name)
    .bind(url)
    .bind(username)
    .bind(password)
    .execute(pool)
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Database;

    fn temp_root(tag: &str) -> std::path::PathBuf {
        let unique = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let nonce = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        std::env::temp_dir().join(format!("mona-sources-{tag}-{unique}-{nonce}"))
    }

    #[tokio::test]
    async fn creates_lists_and_deletes_sources() {
        let root = temp_root("crud");
        std::fs::create_dir_all(&root).unwrap();
        let db = Database::init(root.join("t.db")).await.unwrap();

        let id = create(
            &db.pool,
            "QuarkDrive",
            "http://127.0.0.1:5244/dav/QuarkDrive/",
            "admin",
            "admin",
        )
        .await
        .unwrap();

        let rows = list(&db.pool).await.unwrap();
        assert_eq!(rows.len(), 1);
        // 末尾斜杠应被去掉，方便后续拼子目录。
        assert_eq!(rows[0].url, "http://127.0.0.1:5244/dav/QuarkDrive");
        assert_eq!(rows[0].username.as_deref(), Some("admin"));

        assert!(get(&db.pool, id).await.unwrap().is_some());
        delete(&db.pool, id).await.unwrap();
        assert!(list(&db.pool).await.unwrap().is_empty());
        assert!(get(&db.pool, id).await.unwrap().is_none());

        db.pool.close().await;
        let _ = std::fs::remove_dir_all(&root);
    }
}
