use sqlx::SqlitePool;

/// 应用配置键。
pub const TMDB_TOKEN: &str = "tmdb_token";
/// 旧版本的代理键（仅与 TMDB 共用）。读取时回退到这里，保存时写到 `PROXY`。
pub const TMDB_PROXY: &str = "tmdb_proxy";
pub const TMDB_LANGUAGE: &str = "tmdb_language";
/// 全局 HTTP 代理：TMDB 与 Bangumi 共用。
pub const PROXY: &str = "proxy";
pub const PLAYER: &str = "player";

/// TMDB 相关配置。
#[derive(Debug, Clone, Default)]
pub struct ScrapeSettings {
    pub token: String,
    pub proxy: Option<String>,
    pub language: String,
}

impl ScrapeSettings {
    /// 是否已配置到可以搜刮的程度。
    pub fn is_enabled(&self) -> bool {
        !self.token.trim().is_empty()
    }
}

pub async fn get(pool: &SqlitePool, key: &str) -> Result<Option<String>, sqlx::Error> {
    sqlx::query_scalar("SELECT value FROM settings WHERE key = ?1")
        .bind(key)
        .fetch_optional(pool)
        .await
}

#[allow(dead_code)]
pub async fn set(pool: &SqlitePool, key: &str, value: &str) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO settings (key, value) VALUES (?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
    )
    .bind(key)
    .bind(value)
    .execute(pool)
    .await?;
    Ok(())
}

#[allow(dead_code)]
pub async fn delete(pool: &SqlitePool, key: &str) -> Result<(), sqlx::Error> {
    sqlx::query("DELETE FROM settings WHERE key = ?1")
        .bind(key)
        .execute(pool)
        .await?;
    Ok(())
}

/// 归一化代理字符串：空串视为未配置。
pub async fn load_proxy(pool: &SqlitePool) -> Result<Option<String>, sqlx::Error> {
    let proxy = match get(pool, PROXY).await? {
        Some(value) => Some(value),
        // 兼容旧库：独立代理键还不存在时回退到 TMDB 的旧键。
        None => get(pool, TMDB_PROXY).await?,
    };
    Ok(proxy
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty()))
}

pub async fn save_proxy(pool: &SqlitePool, proxy: Option<&str>) -> Result<(), sqlx::Error> {
    match proxy.map(str::trim).filter(|value| !value.is_empty()) {
        Some(proxy) => {
            set(pool, PROXY, proxy).await?;
            // 旧键同步清掉，避免之后清空代理时又回退读取到它。
            delete(pool, TMDB_PROXY).await?;
        }
        None => {
            delete(pool, PROXY).await?;
            delete(pool, TMDB_PROXY).await?;
        }
    }
    Ok(())
}

pub async fn load_scrape_settings(pool: &SqlitePool) -> Result<ScrapeSettings, sqlx::Error> {
    let token = get(pool, TMDB_TOKEN).await?.unwrap_or_default();
    let proxy = load_proxy(pool).await?;
    let language = get(pool, TMDB_LANGUAGE)
        .await?
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "zh-CN".to_owned());

    Ok(ScrapeSettings {
        token,
        proxy,
        language,
    })
}

#[allow(dead_code)]
pub async fn save_scrape_settings(
    pool: &SqlitePool,
    settings: &ScrapeSettings,
) -> Result<(), sqlx::Error> {
    set(pool, TMDB_TOKEN, settings.token.trim()).await?;
    save_proxy(pool, settings.proxy.as_deref()).await?;
    let language = settings.language.trim();
    let language = if language.is_empty() { "zh-CN" } else { language };
    set(pool, TMDB_LANGUAGE, language).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Database;

    fn temp_path(tag: &str) -> std::path::PathBuf {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!("mona-settings-{tag}-{unique}.db"))
    }

    #[tokio::test]
    async fn saves_and_loads_scrape_settings() {
        let path = temp_path("scrape");
        let db = Database::init(&path).await.unwrap();

        // 默认值
        let settings = load_scrape_settings(&db.pool).await.unwrap();
        assert!(!settings.is_enabled());
        assert_eq!(settings.language, "zh-CN");

        save_scrape_settings(
            &db.pool,
            &ScrapeSettings {
                token: "  abc123  ".to_owned(),
                proxy: Some("http://127.0.0.1:7890".to_owned()),
                language: "zh-CN".to_owned(),
            },
        )
        .await
        .unwrap();

        let loaded = load_scrape_settings(&db.pool).await.unwrap();
        assert_eq!(loaded.token, "abc123");
        assert_eq!(loaded.proxy.as_deref(), Some("http://127.0.0.1:7890"));
        assert!(loaded.is_enabled());

        // 清空代理
        save_scrape_settings(
            &db.pool,
            &ScrapeSettings {
                token: "abc123".to_owned(),
                proxy: Some("   ".to_owned()),
                language: String::new(),
            },
        )
        .await
        .unwrap();
        let loaded = load_scrape_settings(&db.pool).await.unwrap();
        assert!(loaded.proxy.is_none());
        assert_eq!(loaded.language, "zh-CN");

        db.pool.close().await;
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(format!("{}-wal", path.display()));
        let _ = std::fs::remove_file(format!("{}-shm", path.display()));
    }

    /// 旧库只有 `tmdb_proxy` 键：读设置时应回退读它，保存后写新键并清旧键。
    #[tokio::test]
    async fn legacy_proxy_key_is_read_and_migrated() {
        let path = temp_path("legacy-proxy");
        let db = Database::init(&path).await.unwrap();
        set(&db.pool, TMDB_TOKEN, "abc").await.unwrap();
        set(&db.pool, TMDB_PROXY, "http://127.0.0.1:7890").await.unwrap();

        let loaded = load_scrape_settings(&db.pool).await.unwrap();
        assert_eq!(loaded.proxy.as_deref(), Some("http://127.0.0.1:7890"));

        save_proxy(&db.pool, Some("http://127.0.0.1:7897")).await.unwrap();
        assert_eq!(
            get(&db.pool, PROXY).await.unwrap().as_deref(),
            Some("http://127.0.0.1:7897")
        );
        assert!(get(&db.pool, TMDB_PROXY).await.unwrap().is_none());
        assert_eq!(
            load_proxy(&db.pool).await.unwrap().as_deref(),
            Some("http://127.0.0.1:7897")
        );

        // 清空代理后不会回退到旧键（旧键已清）。
        save_proxy(&db.pool, None).await.unwrap();
        assert!(load_proxy(&db.pool).await.unwrap().is_none());

        db.pool.close().await;
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(format!("{}-wal", path.display()));
        let _ = std::fs::remove_file(format!("{}-shm", path.display()));
    }
}
