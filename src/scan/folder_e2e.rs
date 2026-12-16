//! 真实环境回归：作品文件夹为权威名。
//!
//! ```text
//! TMDB_TOKEN=... TMDB_PROXY=http://127.0.0.1:7890 \
//!   cargo test -- --ignored --nocapture folder_authoritative_regression
//! ```
//!
//! 验证两个曾经错配成「寻：电影版」「第二代」的作品：
//! - `剧集/校对女孩河野悦子（2016）/影版 SP/SP特典.mp4`
//! - `剧集/极道鲜师（2002）/S1-S3/第二季/特典.rmvb`

use crate::db::Database;
use crate::repository::libraries;
use crate::scan::Scanner;

const DAV_ROOT: &str = "http://127.0.0.1:5244/dav";

async fn scan_library(root_url: &str, name: &str, token: &str, proxy: Option<&str>) -> (Database, i64) {
    let temp = std::env::temp_dir().join(format!(
        "mona-folder-{}-{}",
        name,
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&temp);
    std::fs::create_dir_all(&temp).unwrap();
    let db = Database::init(temp.join("e2e.db")).await.unwrap();

    crate::repository::settings::save_scrape_settings(
        &db.pool,
        &crate::repository::settings::ScrapeSettings {
            token: token.to_owned(),
            proxy: proxy.map(str::to_owned),
            language: "zh-CN".to_owned(),
        },
    )
    .await
    .unwrap();

    let library_id = libraries::create_webdav(&db.pool, name, root_url, "admin", "admin")
        .await
        .unwrap();
    let library = libraries::list(&db.pool)
        .await
        .unwrap()
        .into_iter()
        .find(|lib| lib.id == library_id)
        .unwrap();

    let scanner = Scanner::new_embedded(db.pool.clone());
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let scan = tokio::spawn(async move { scanner.run(&library, tx).await });
    while let Some(event) = rx.recv().await {
        match event {
            crate::scan::ScanEvent::Finished(summary) => {
                println!(
                    "[{name}] 扫描完成：{} 文件，新增 {}，耗时 {:.0}s",
                    summary.total,
                    summary.added,
                    summary.elapsed_ms as f64 / 1000.0
                );
                break;
            }
            crate::scan::ScanEvent::Failed(reason) => panic!("扫描失败: {reason}"),
            _ => {}
        }
    }
    scan.await.unwrap();
    (db, library_id)
}

#[tokio::test]
#[ignore = "需要本机 AList + TMDB_TOKEN"]
async fn folder_authoritative_regression() {
    let Ok(token) = std::env::var("TMDB_TOKEN") else {
        eprintln!("跳过：未设置 TMDB_TOKEN");
        return;
    };
    let proxy = std::env::var("TMDB_PROXY").ok();

    // —— 案例 1：校对女孩河野悦子 / 影版 SP / SP特典 ——
    let root = format!("{DAV_ROOT}/QuarkDrive/剧集/校对女孩河野悦子（2016）");
    let (db, library_id) = scan_library(&root, "校对女孩", &token, proxy.as_deref()).await;

    let series: Vec<(i64, String, Option<i64>, Option<i64>)> = sqlx::query_as(
        "SELECT id, title, year, tmdb_id FROM media_items
         WHERE library_id = ?1 AND parent_id IS NULL AND tmdb_kind = 'tv'",
    )
    .bind(library_id)
    .fetch_all(&db.pool)
    .await
    .unwrap();
    println!("剧集根节点: {series:?}");
    // 顶层作品 + 自带独立名称的番外短篇，各成一部剧；都命中正确的 TMDB 条目。
    let main = series
        .iter()
        .find(|(_, title, ..)| title == "校对女孩河野悦子")
        .expect("应有《校对女孩河野悦子》");
    assert_eq!(main.2, Some(2016));
    assert_eq!(main.3, Some(68952), "应命中 TMDB 68952");
    let spin_off = series
        .iter()
        .find(|(_, title, ..)| title == "校对女孩河野悦子不在的星期三")
        .expect("番外短篇应单独成作品");
    assert_eq!(spin_off.3, Some(126369), "番外应命中自己的 TMDB 条目");

    let (series_id, _, _, _) = *main;
    let (spin_off_id, _, _, _) = *spin_off;

    // SP特典不能作为独立电影存在（以前会错配成《寻：电影版》）。
    let wrong_movies: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM media_items
         WHERE library_id = ?1 AND media_type = 'movie'",
    )
    .bind(library_id)
    .fetch_one(&db.pool)
    .await
    .unwrap();
    assert_eq!(wrong_movies, 0, "不应再出现「寻：电影版」这类独立电影");

    // SP特典应挂在《校对女孩河野悦子》下的特别篇里（不是番外、不是独立电影）。
    let extra: Option<(String, Option<i64>, Option<i64>, Option<i64>)> = sqlx::query_as(
        "SELECT e.title, s.season_number, e.episode_number, s.parent_id
         FROM media_items e
         JOIN media_items s ON s.id = e.parent_id
         JOIN files f ON f.id = e.file_id
         WHERE f.path LIKE '%SP特典%'",
    )
    .fetch_optional(&db.pool)
    .await
    .unwrap();
    let extra = extra.expect("SP特典应入库");
    println!("SP特典: {extra:?}");
    assert_eq!(extra.1, Some(0), "应归入特别篇（第 0 季）");
    assert_eq!(extra.3, Some(series_id), "SP特典应挂在《校对女孩河野悦子》下");
    assert_ne!(extra.3, Some(spin_off_id));

    // 正片 10 集都在。
    let episodes: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM media_items WHERE library_id = ?1 AND media_type = 'episode'
         AND (parent_id = ?2 OR parent_id IN (SELECT id FROM media_items WHERE parent_id = ?2))",
    )
    .bind(library_id)
    .bind(series_id)
    .fetch_one(&db.pool)
    .await
    .unwrap();
    println!("正片 + 特别篇共 {episodes} 条");
    assert!(episodes >= 11, "10 集正片 + SP 应至少 11 条，实际 {episodes}");

    db.pool.close().await;

    // —— 案例 2：极道鲜师 / S1-S3 / 第二季 / 特典 ——
    let root = format!("{DAV_ROOT}/QuarkDrive/剧集/极道鲜师（2002）");
    let (db, library_id) = scan_library(&root, "极道鲜师", &token, proxy.as_deref()).await;

    // 主剧：极道鲜师 2002，TMDB 63409。
    let main: Option<(i64, Option<i64>, Option<i64>)> = sqlx::query_as(
        "SELECT id, year, tmdb_id FROM media_items
         WHERE library_id = ?1 AND parent_id IS NULL AND title = '极道鲜师' AND tmdb_kind = 'tv'",
    )
    .bind(library_id)
    .fetch_optional(&db.pool)
    .await
    .unwrap();
    let main = main.expect("《极道鲜师》应存在");
    assert_eq!(main.1, Some(2002));
    assert_eq!(main.2, Some(63409));

    // 不应出现「第二代」。
    let wrong: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM media_items WHERE library_id = ?1 AND title = '第二代'",
    )
    .bind(library_id)
    .fetch_one(&db.pool)
    .await
    .unwrap();
    assert_eq!(wrong, 0, "不应再出现「第二代」");

    // 特典应挂在《极道鲜师》下（特别篇）。
    let specials: Vec<(String, Option<i64>)> = sqlx::query_as(
        "SELECT e.title, e.episode_number
         FROM media_items e
         JOIN media_items s ON s.id = e.parent_id
         JOIN files f ON f.id = e.file_id
         WHERE f.path LIKE '%第二季/特典%'",
    )
    .fetch_all(&db.pool)
    .await
    .unwrap();
    let specials_season: Option<i64> = sqlx::query_scalar(
        "SELECT s.season_number FROM media_items e
         JOIN media_items s ON s.id = e.parent_id
         JOIN files f ON f.id = e.file_id
         WHERE f.path LIKE '%第二季/特典%' LIMIT 1",
    )
    .fetch_optional(&db.pool)
    .await
    .unwrap();
    println!("特典: {specials:?} 季={specials_season:?}");
    assert_eq!(specials_season, Some(0), "特典应归入特别篇");

    // 电影版是独立的电影（不是剧集的一集）。
    let movie: Option<(String, Option<i64>)> = sqlx::query_as(
        "SELECT title, tmdb_id FROM media_items
         WHERE library_id = ?1 AND media_type = 'movie' AND title LIKE '%极道鲜师%'",
    )
    .bind(library_id)
    .fetch_optional(&db.pool)
    .await
    .unwrap();
    let movie = movie.expect("极道鲜师电影版应是独立电影");
    println!("电影: {movie:?}");
    assert_eq!(movie.1, Some(78013));

    // 番外（同窗会 SP）应单独成剧集或挂在剧下，不能丢。
    let sp_files: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM files WHERE library_id = ?1",
    )
    .bind(library_id)
    .fetch_one(&db.pool)
    .await
    .unwrap();
    let indexed: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM media_items m JOIN files f ON f.id = m.file_id WHERE f.library_id = ?1",
    )
    .bind(library_id)
    .fetch_one(&db.pool)
    .await
    .unwrap();
    println!("文件 {sp_files}，已入库 {indexed}");
    assert_eq!(indexed, sp_files, "所有文件都应入库（含番外/特别篇）");

    db.pool.close().await;
}
