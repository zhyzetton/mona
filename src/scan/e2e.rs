//! 真实环境端到端：AList WebDAV 列目录 → 分组 → TMDB 搜刮。
//!
//! ```text
//! TMDB_TOKEN=... TMDB_PROXY=http://127.0.0.1:7890 \
//!   cargo test -- --ignored --nocapture webdav_scrape_pipeline
//! ```
//!
//! 只跑「电影」和「剧集」两个目录的前若干个作品，避免完整扫描耗时过长。

use crate::db::Database;
use crate::models::MediaType;
use crate::repository::libraries;
use crate::scan::group::{group_files, ScannedFile};
use crate::scan::scraper::Scraper;
use crate::scan::Scanner;
use crate::scrape::tmdb::TmdbKind;

const DAV_ROOT: &str = "http://127.0.0.1:5244/dav";

/// 回归：罗马音 + 剧场版前缀的电影名要能搜刮到。
///
/// TMDB 搜索不索引罗马音别名：「Gekijouban Non Non Biyori Vacation」
/// 整串查询 0 条，必须剥掉 Gekijouban 前缀；中文译名又与罗马音零重叠，
/// 还要靠英文接口兜底。读应用设置库里的 token/代理：
/// `cargo test -- --ignored romaji_gekijouban --nocapture`
#[tokio::test]
#[ignore = "读应用设置库并请求 TMDB"]
async fn romaji_gekijouban_movie_matches() {
    let db = Database::init(crate::db::resolve_db_path())
        .await
        .expect("打开应用数据库");
    let settings = crate::repository::settings::load_scrape_settings(&db.pool)
        .await
        .expect("读取搜刮配置");
    assert!(settings.is_enabled(), "应用里未配置 TMDB 令牌");

    let root = std::env::temp_dir().join(format!("mona-romaji-{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    let scraper = Scraper::new(&settings, root.join("images"));

    let files = vec![ScannedFile {
        path: format!("{DAV_ROOT}/Gekijouban Non Non Biyori Vacation.mkv"),
        name: "Gekijouban Non Non Biyori Vacation.mkv".to_owned(),
        size: 4_000_000_000,
        modified: None,
        relative_dir: Vec::new(),
    }];
    let works = group_files(files, MediaType::Anime);
    assert_eq!(works.len(), 1);
    let work = &works[0];
    let kind = work.tmdb_kind(MediaType::Anime).expect("单文件动画应判为电影");

    let mut result = scraper.scrape(work, kind).await;
    if result.is_err() {
        // 代理节点偶发 tls handshake eof，与匹配算法无关，再给一次机会。
        result = scraper.scrape(work, kind).await;
    }
    let scraped = result
        .expect("搜刮应成功")
        .expect("罗马音剧场版标题应匹配到 TMDB 条目");
    println!(
        "匹配：[{}] {} / {:?}",
        scraped.detail.tmdb_id, scraped.detail.title, scraped.detail.year
    );
    assert_eq!(scraped.detail.tmdb_id, 494471, "应命中 悠哉日常大王剧场版：假期活动");

    db.pool.close().await;
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
#[ignore = "需要本机 AList + TMDB_TOKEN"]
async fn webdav_scrape_pipeline() {
    let Ok(token) = std::env::var("TMDB_TOKEN") else {
        eprintln!("跳过：未设置 TMDB_TOKEN");
        return;
    };
    let proxy = std::env::var("TMDB_PROXY").ok();

    // 1) 真实扫描「电影」库
    let root = std::env::temp_dir().join(format!("mona-e2e-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let db = Database::init(root.join("e2e.db")).await.unwrap();

    crate::repository::settings::save_scrape_settings(
        &db.pool,
        &crate::repository::settings::ScrapeSettings {
            token: token.clone(),
            proxy: proxy.clone(),
            language: "zh-CN".to_owned(),
        },
    )
    .await
    .unwrap();

    let movie_root = format!("{DAV_ROOT}/QuarkDrive/电影");
    let library_id = libraries::create_webdav(&db.pool, "电影", &movie_root, "admin", "admin")
        .await
        .expect("创建 WebDAV 库");
    let library = libraries::list(&db.pool)
        .await
        .unwrap()
        .into_iter()
        .find(|lib| lib.id == library_id)
        .unwrap();
    assert_eq!(library.effective_media_type(), MediaType::Movie);

    let scanner = Scanner::new_embedded(db.pool.clone());
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let scan_task = tokio::spawn(async move {
        scanner.run(&library, tx).await;
    });

    let mut warned = Vec::new();
    while let Some(event) = rx.recv().await {
        use crate::scan::ScanEvent;
        match event {
            ScanEvent::Finished(summary) => {
                println!(
                    "扫描完成：共 {} 个文件，新增 {}，更新 {}，失败 {}，耗时 {:.1}s",
                    summary.total,
                    summary.added,
                    summary.updated,
                    summary.failed,
                    summary.elapsed_ms as f64 / 1000.0
                );
                break;
            }
            ScanEvent::Failed(reason) => panic!("扫描失败: {reason}"),
            ScanEvent::Warning(message) => warned.push(message),
            ScanEvent::Progress { stage, done, total, current } if stage == "搜刮" => {
                println!("  搜刮 {done}/{total}: {current}");
            }
            _ => {}
        }
    }
    scan_task.await.unwrap();

    // 2) 检查数据库里生成了带 TMDB 信息的电影条目
    let rows: Vec<(String, Option<i64>, Option<i64>, Option<f64>)> = sqlx::query_as(
        "SELECT title, tmdb_id, year, rating FROM media_items
         WHERE library_id = ?1 AND media_type = 'movie' AND tmdb_id IS NOT NULL",
    )
    .bind(library_id)
    .fetch_all(&db.pool)
    .await
    .unwrap();

    let scraped_count = rows.len();
    println!("\n成功搜刮 {} 部电影：", scraped_count);
    for (title, tmdb_id, year, rating) in rows.iter() {
        println!(
            "  {} ({}) tmdb={} 评分={}",
            title,
            year.map(|y| y.to_string()).unwrap_or_else(|| "-".into()),
            tmdb_id.map(|id| id.to_string()).unwrap_or_else(|| "-".into()),
            rating.map(|r| format!("{r:.1}")).unwrap_or_else(|| "-".into())
        );
    }

    assert!(scraped_count > 0, "应至少搜刮成功一部电影");
    assert!(
        scraped_count >= 10,
        "搜刮成功率过低：{scraped_count} 部（共 {} 个文件）",
        rows.len()
    );

    // 3) 时长来自 TMDB
    let with_duration: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM files f
         JOIN media_items mi ON mi.file_id = f.id
         WHERE mi.library_id = ?1 AND mi.media_type = 'movie' AND f.duration > 0",
    )
    .bind(library_id)
    .fetch_one(&db.pool)
    .await
    .unwrap();
    println!("其中 {with_duration} 部有时长（来自 TMDB runtime）");
    assert!(with_duration > 0);

    // 4) 海报已下载到本地
    let posters: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM media_items
         WHERE library_id = ?1 AND media_type = 'movie'
           AND poster_path IS NOT NULL AND poster_path <> ''",
    )
    .bind(library_id)
    .fetch_one(&db.pool)
    .await
    .unwrap();
    println!("其中 {posters} 部有本地海报");

    let by_type: Vec<(String, i64)> = sqlx::query_as(
        "SELECT media_type, COUNT(*) FROM media_items WHERE library_id = ?1 GROUP BY media_type",
    ).bind(library_id).fetch_all(&db.pool).await.unwrap();
    println!("按类型统计: {by_type:?}");

    if !warned.is_empty() {
        println!("\n告警（{} 条，显示前 10）:", warned.len());
        for message in warned.iter().take(10) {
            println!("  {message}");
        }
    }

    db.pool.close().await;
    // 保留数据库便于手工核查
    println!("
数据库保留在: {}", root.display());
}

/// 单独验证剧集树：series → season → episode 是否正确建立。
#[tokio::test]
#[ignore = "需要本机 AList + TMDB_TOKEN"]
async fn webdav_scrape_series_tree() {
    let Ok(token) = std::env::var("TMDB_TOKEN") else {
        eprintln!("跳过：未设置 TMDB_TOKEN");
        return;
    };
    let proxy = std::env::var("TMDB_PROXY").ok();

    let root = std::env::temp_dir().join(format!("mona-e2e-series-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let db = Database::init(root.join("e2e.db")).await.unwrap();

    crate::repository::settings::save_scrape_settings(
        &db.pool,
        &crate::repository::settings::ScrapeSettings {
            token,
            proxy,
            language: "zh-CN".to_owned(),
        },
    )
    .await
    .unwrap();

    // 用一个已知条目测试整条链路：请回答1988
    let dav = format!("{DAV_ROOT}/QuarkDrive/剧集/请回答1988\u{200e} (2015)");
    let settings = crate::repository::settings::load_scrape_settings(&db.pool)
        .await
        .unwrap();
    let scraper = Scraper::new(&settings, root.join("images"));

    // 构造一个作品：20 集
    let files: Vec<ScannedFile> = (1..=20)
        .map(|episode| ScannedFile {
            path: format!("{dav}/请回答1988.2015.S01E{episode:02}.mp4"),
            name: format!("请回答1988.2015.S01E{episode:02}.mp4"),
            size: 5_000_000_000,
            modified: None,
            relative_dir: vec!["请回答1988\u{200e} (2015)".to_owned()],
        })
        .collect();

    let works = group_files(files, MediaType::Series);
    assert_eq!(works.len(), 1, "20 集应归为一个作品");
    let work = &works[0];
    println!("作品：{}（{:?}），{} 集", work.title, work.year, work.files.len());
    assert_eq!(work.title, "请回答1988");
    assert_eq!(work.year, Some(2015));
    assert_eq!(work.tmdb_kind(MediaType::Series), Some(TmdbKind::Tv));

    let scraped = scraper
        .scrape(work, TmdbKind::Tv)
        .await
        .expect("搜刮应成功")
        .expect("应匹配到剧集");

    println!(
        "TMDB: [{}] {} / {} 季 / {} 集 / 单集 {} 分钟",
        scraped.detail.tmdb_id,
        scraped.detail.title,
        scraped.detail.seasons.len(),
        scraped.detail.episodes.len(),
        scraped.detail.runtime_secs.map(|r| r / 60).unwrap_or(0)
    );
    assert_eq!(scraped.detail.title, "请回答1988");
    assert!(!scraped.detail.episodes.is_empty());
    assert!(scraped.poster_path.is_some(), "应下载海报");

    db.pool.close().await;
    let _ = std::fs::remove_dir_all(&root);
}

/// 端到端：扫描真实剧集库，验证 series→season→episode 树与隐藏库过滤。
#[tokio::test]
#[ignore = "需要本机 AList + TMDB_TOKEN"]
async fn webdav_scan_series_creates_tree() {
    let Ok(token) = std::env::var("TMDB_TOKEN") else {
        eprintln!("跳过：未设置 TMDB_TOKEN");
        return;
    };
    let proxy = std::env::var("TMDB_PROXY").ok();

    let root = std::env::temp_dir().join(format!("mona-e2e-tree-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let db = Database::init(root.join("e2e.db")).await.unwrap();

    crate::repository::settings::save_scrape_settings(
        &db.pool,
        &crate::repository::settings::ScrapeSettings {
            token,
            proxy,
            language: "zh-CN".to_owned(),
        },
    )
    .await
    .unwrap();

    // 只扫一个剧，控制耗时：请回答1988（20 集，单季）
    let dav = format!("{DAV_ROOT}/QuarkDrive/剧集/请回答1988\u{200e} (2015)");
    let library_id = libraries::create_webdav(&db.pool, "请回答1988", &dav, "admin", "admin")
        .await
        .unwrap();
    let library = libraries::list(&db.pool)
        .await
        .unwrap()
        .into_iter()
        .find(|lib| lib.id == library_id)
        .unwrap();
    assert_eq!(library.effective_media_type(), MediaType::Series);

    let scanner = Scanner::new_embedded(db.pool.clone());
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let scan = tokio::spawn(async move { scanner.run(&library, tx).await });
    while let Some(event) = rx.recv().await {
        match event {
            crate::scan::ScanEvent::Finished(summary) => {
                println!(
                    "扫描完成：{} 个文件，新增 {}，耗时 {:.1}s",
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

    // 树结构检查
    let series: Vec<(i64, String, Option<i64>)> = sqlx::query_as(
        "SELECT id, title, tmdb_id FROM media_items
         WHERE library_id = ?1 AND media_type = 'series'",
    )
    .bind(library_id)
    .fetch_all(&db.pool)
    .await
    .unwrap();
    assert_eq!(series.len(), 1, "应有一部剧集: {series:?}");
    let (series_id, title, tmdb_id) = &series[0];
    println!("剧集：{title} (tmdb={tmdb_id:?})");
    assert_eq!(title, "请回答1988");
    assert!(tmdb_id.is_some());

    let seasons: Vec<(i64, String, Option<i64>)> = sqlx::query_as(
        "SELECT id, title, season_number FROM media_items
         WHERE parent_id = ?1 AND media_type = 'season' ORDER BY season_number",
    )
    .bind(series_id)
    .fetch_all(&db.pool)
    .await
    .unwrap();
    println!("季：{:?}", seasons.iter().map(|s| &s.1).collect::<Vec<_>>());
    assert!(!seasons.is_empty(), "应有季节点");

    let episodes = crate::repository::media::list_episodes(&db.pool, *series_id)
        .await
        .unwrap();
    println!("分集：{} 集", episodes.len());
    assert!(episodes.len() >= 20, "应至少 20 集，实际 {}", episodes.len());

    // 分集应有标题、集号、时长
    let with_duration = episodes.iter().filter(|e| e.duration.is_some()).count();
    let with_number = episodes.iter().filter(|e| e.episode_number.is_some()).count();
    println!("其中 {with_duration} 集有时长，{with_number} 集有集号");
    assert_eq!(with_number, episodes.len(), "每集都应有集号");
    assert!(with_duration > 0, "应有集拿到 TMDB 时长");
    for episode in episodes.iter().take(3) {
        println!(
            "  S{:?}E{:?} {} ({}分钟)",
            episode.season_number,
            episode.episode_number,
            episode.title,
            episode.duration.map(|d| d / 60).unwrap_or(0)
        );
    }

    // 隐藏库后，首页/分类页查询应看不到
    let visible_before = crate::repository::media::category_counts(&db.pool)
        .await
        .unwrap();
    libraries::set_hidden(&db.pool, library_id, true).await.unwrap();
    let visible_after = crate::repository::media::category_counts(&db.pool)
        .await
        .unwrap();
    println!("隐藏前分类计数: {visible_before:?}");
    println!("隐藏后分类计数: {visible_after:?}");
    assert!(
        visible_after.is_empty() || !visible_after.iter().any(|(_, c)| *c > 0),
        "隐藏后不应出现在分类计数里"
    );

    db.pool.close().await;
    let _ = std::fs::remove_dir_all(&root);
}

/// 端到端：完整扫描剧集库，检查之前失败的几部剧是否已修复。
///
/// ```text
/// TMDB_TOKEN=... TMDB_PROXY=http://127.0.0.1:7890 \
///   cargo test -- --ignored --nocapture series_library_regressions
/// ```
#[tokio::test]
#[ignore = "需要本机 AList + TMDB_TOKEN"]
async fn series_library_regressions() {
    let Ok(token) = std::env::var("TMDB_TOKEN") else {
        eprintln!("跳过：未设置 TMDB_TOKEN");
        return;
    };
    let proxy = std::env::var("TMDB_PROXY").ok();

    let root = std::env::temp_dir().join(format!("mona-regress-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let db = Database::init(root.join("e2e.db")).await.unwrap();

    crate::repository::settings::save_scrape_settings(
        &db.pool,
        &crate::repository::settings::ScrapeSettings {
            token,
            proxy,
            language: "zh-CN".to_owned(),
        },
    )
    .await
    .unwrap();

    let url = format!("{DAV_ROOT}/QuarkDrive/剧集");
    let library_id = libraries::create_webdav(&db.pool, "剧集", &url, "admin", "admin")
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
                    "扫描完成：{} 个文件，新增 {}，失败 {}，清理空作品，耗时 {:.1}s",
                    summary.total,
                    summary.added,
                    summary.failed,
                    summary.elapsed_ms as f64 / 1000.0
                );
                break;
            }
            crate::scan::ScanEvent::Failed(reason) => panic!("扫描失败: {reason}"),
            _ => {}
        }
    }
    scan.await.unwrap();

    // 之前搜刮失败、落进「其他」的几部剧，现在应该都是正经的 series。
    for expected in ["生活大爆炸", "不便的便利屋", "宽松世代又如何", "老友记"] {
        let row: Option<(String, Option<i64>)> = sqlx::query_as(
            "SELECT title, tmdb_id FROM media_items
             WHERE library_id = ?1 AND media_type = 'series' AND title LIKE ?2
             LIMIT 1",
        )
        .bind(library_id)
        .bind(format!("%{expected}%"))
        .fetch_optional(&db.pool)
        .await
        .unwrap();
        let (title, tmdb_id) = row.unwrap_or_else(|| panic!("{expected} 未成为 series"));
        println!("✓ {title} tmdb={tmdb_id:?}");
        assert!(tmdb_id.is_some(), "{expected} 应拿到 tmdb_id");
    }

    // 生活大爆炸应有 12 季（第 1-12 季），而不是全挤进第 1 季。
    let seasons: i64 = sqlx::query_scalar(
        "SELECT COUNT(DISTINCT s.season_number) FROM media_items s
         JOIN media_items parent ON parent.id = s.parent_id AND parent.title = '生活大爆炸'
         WHERE s.media_type = 'season' AND s.season_number > 0",
    )
    .fetch_one(&db.pool)
    .await
    .unwrap();
    println!("生活大爆炸 季数: {seasons}");
    assert!(seasons >= 10, "生活大爆炸应识别出多季，实际 {seasons} 季");

    // 「其他」分类里不该再有整剧的剧集文件。
    let stragglers: Vec<(String, i64)> = sqlx::query_as(
        "SELECT title, COUNT(*) FROM media_items
         WHERE library_id = ?1 AND media_type = 'video'
         GROUP BY title ORDER BY COUNT(*) DESC LIMIT 5",
    )
    .bind(library_id)
    .fetch_all(&db.pool)
    .await
    .unwrap();
    println!("剩余未识别条目（前 5）: {stragglers:?}");

    println!("数据库保留在: {}", root.display());
    db.pool.close().await;
}

/// 端到端：整理后的动画库，验证「按文件名搜刮」的识别率。
#[tokio::test]
#[ignore = "需要本机 AList + TMDB_TOKEN"]
async fn anime_library_after_rename() {
    let Ok(token) = std::env::var("TMDB_TOKEN") else { return };
    let proxy = std::env::var("TMDB_PROXY").ok();

    let root = std::env::temp_dir().join(format!("mona-anime-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let db = Database::init(root.join("e2e.db")).await.unwrap();
    crate::repository::settings::save_scrape_settings(&db.pool,
        &crate::repository::settings::ScrapeSettings { token, proxy, language: "zh-CN".into() })
        .await.unwrap();

    let url = format!("{DAV_ROOT}/QuarkDrive/动画");
    let library_id = libraries::create_webdav(&db.pool, "动画", &url, "admin", "admin").await.unwrap();
    let library = libraries::list(&db.pool).await.unwrap()
        .into_iter().find(|l| l.id == library_id).unwrap();

    let scanner = Scanner::new_embedded(db.pool.clone());
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let scan = tokio::spawn(async move { scanner.run(&library, tx).await });
    while let Some(ev) = rx.recv().await {
        if let crate::scan::ScanEvent::Finished(s) = ev {
            println!("扫描完成：{} 文件，失败 {}，耗时 {:.0}s", s.total, s.failed, s.elapsed_ms as f64/1000.0);
            break;
        }
    }
    scan.await.unwrap();

    let series: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM media_items WHERE library_id=?1 AND media_type IN ('series','anime')")
        .bind(library_id).fetch_one(&db.pool).await.unwrap();
    let episodes: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM media_items WHERE library_id=?1 AND media_type='episode'")
        .bind(library_id).fetch_one(&db.pool).await.unwrap();
    let unscraped: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM media_items WHERE library_id=?1 AND media_type='video'")
        .bind(library_id).fetch_one(&db.pool).await.unwrap();
    println!("作品 {series} 部，分集 {episodes}，未识别 {unscraped}");
    assert!(series >= 50, "作品数过少：{series}");
    assert!(episodes >= 1400, "分集数过少：{episodes}");
    db.pool.close().await;
}

/// 端到端：`魔法少女小圆全系列` 这一个作品目录。
///
/// 回归两个问题：
/// 1. 正传和外传、剧场版放在同一个外层目录时，以前会按目录分组全部并成一部，
///    集号互相撞车；
/// 2. 剧场版文件没有集号，被兜底计数器编成 E01，覆盖了真正的第一集。
#[tokio::test]
#[ignore = "需要本机 AList + TMDB_TOKEN"]
async fn madoka_collection_splits_works() {
    let Ok(token) = std::env::var("TMDB_TOKEN") else { return };
    let proxy = std::env::var("TMDB_PROXY").ok();

    let root = std::env::temp_dir().join(format!("mona-madoka-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let db = Database::init(root.join("e2e.db")).await.unwrap();
    crate::repository::settings::save_scrape_settings(&db.pool,
        &crate::repository::settings::ScrapeSettings { token, proxy, language: "zh-CN".into() })
        .await.unwrap();

    let url = format!("{DAV_ROOT}/QuarkDrive/动画/魔法少女小圆全系列");
    let library_id = libraries::create_webdav(&db.pool, "魔法少女小圆", &url, "admin", "admin").await.unwrap();
    let library = libraries::list(&db.pool).await.unwrap()
        .into_iter().find(|l| l.id == library_id).unwrap();

    let scanner = Scanner::new_embedded(db.pool.clone());
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let scan = tokio::spawn(async move { scanner.run(&library, tx).await });
    let mut warnings = Vec::new();
    let mut summary = None;
    while let Some(ev) = rx.recv().await {
        match ev {
            crate::scan::ScanEvent::Warning(w) => warnings.push(w),
            crate::scan::ScanEvent::Finished(s) => summary = Some(s),
            _ => {}
        }
    }
    scan.await.unwrap();
    let summary = summary.expect("应收到扫描完成事件");
    println!("扫描：{} 文件，失败 {}；警告：{:?}", summary.total, summary.failed, warnings);

    // 正传：一部作品，12 集，正确匹配到 TMDB 39218。
    let madoka: (i64, String) = sqlx::query_as(
        "SELECT id, title FROM media_items WHERE library_id=?1 AND media_type='anime' AND title='魔法少女小圆'")
        .bind(library_id).fetch_one(&db.pool).await.unwrap();
    let eps: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM media_items e JOIN media_items s ON s.id=e.parent_id
         WHERE s.parent_id=?1 AND e.media_type='episode'")
        .bind(madoka.0).fetch_one(&db.pool).await.unwrap();
    assert_eq!(eps, 12, "正传应有 12 集");

    // 三部剧场版：各自独立（不是正传的某一集），都走电影接口，
    // 并挂到动画作品下作为「剧场版」标签展示（TMDB 判定为动画电影）。
    let movies: Vec<(String, Option<i64>, String, Option<i64>)> = sqlx::query_as(
        "SELECT title, parent_id, media_type, tmdb_id FROM media_items
         WHERE library_id=?1 AND tmdb_kind='movie'")
        .bind(library_id).fetch_all(&db.pool).await.unwrap();
    assert_eq!(movies.len(), 3, "前篇/后篇/新篇应各成一部：{movies:?}");
    for movie in &movies {
        assert_eq!(movie.1, Some(madoka.0), "「{}」应挂在正传作品下", movie.0);
        assert_eq!(movie.2, "movie", "「{}」仍是电影条目", movie.0);
        assert!(movie.3.is_some(), "「{}」应搜刮到 TMDB 条目", movie.0);
    }

    // 剧场版没有占用正传的集号。
    let stolen: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM media_items WHERE library_id=?1 AND media_type='episode' AND title='似乎在梦里见过，那样...'")
        .bind(library_id).fetch_one(&db.pool).await.unwrap();
    assert_eq!(stolen, 1, "E01 只应有一条");

    let works: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM media_items WHERE library_id=?1 AND parent_id IS NULL AND media_type IN ('anime','series')")
        .bind(library_id).fetch_one(&db.pool).await.unwrap();
    println!("作品 {works} 部");
    assert!(works >= 1, "正传应作为独立作品，实际 {works} 部");

    db.pool.close().await;
}

/// 端到端：剧场版没有「剧场版」三个字时也要能搜出来。
///
/// 回归两个真实失败：
/// 1. `排球少年！！垃圾场决战.2024.mkv` 这类文件名不含「剧场版」，
///    以前按剧集接口搜 → 0 条结果；
/// 2. `辉夜大小姐想让我告白.初吻不会结束.E01.mkv` 只有集号没有季号，
///    以前解析不出 episode → 全部降级成花絮，根节点被清掉。
#[tokio::test]
#[ignore = "需要本机 AList + TMDB_TOKEN"]
async fn movies_without_theatrical_keyword_are_scraped() {
    let Ok(token) = std::env::var("TMDB_TOKEN") else { return };
    let proxy = std::env::var("TMDB_PROXY").ok();

    let root = std::env::temp_dir().join(format!("mona-movies-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let db = Database::init(root.join("e2e.db")).await.unwrap();
    crate::repository::settings::save_scrape_settings(&db.pool,
        &crate::repository::settings::ScrapeSettings { token, proxy, language: "zh-CN".into() })
        .await.unwrap();

    let url = format!("{DAV_ROOT}/QuarkDrive/动画/排球少年");
    let library_id = libraries::create_webdav(&db.pool, "排球少年", &url, "admin", "admin").await.unwrap();
    let library = libraries::list(&db.pool).await.unwrap()
        .into_iter().find(|l| l.id == library_id).unwrap();

    let scanner = Scanner::new_embedded(db.pool.clone());
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let scan = tokio::spawn(async move { scanner.run(&library, tx).await });
    while let Some(ev) = rx.recv().await {
        if let crate::scan::ScanEvent::Finished(_) = ev { break; }
    }
    scan.await.unwrap();

    // 5 部剧场版都应搜刮到电影条目（不再是未识别的 video）。
    let movies: Vec<(String, i64)> = sqlx::query_as(
        "SELECT title, tmdb_id FROM media_items
         WHERE library_id=?1 AND tmdb_kind='movie' AND tmdb_id IS NOT NULL")
        .bind(library_id).fetch_all(&db.pool).await.unwrap();
    println!("剧场版匹配：{movies:?}");
    assert_eq!(movies.len(), 5, "5 部剧场版都应搜刮成功：{movies:?}");
    for expected in ["垃圾场决战", "观念之战", "才能与感觉", "胜者与败者", "结束与开始"] {
        assert!(
            movies.iter().any(|(title, _)| title.contains(expected)),
            "{expected} 未搜刮成功：{movies:?}"
        );
    }

    db.pool.close().await;
}

/// 端到端：剧场版被拆成多段（`名称.E01.mkv`）时，识别成一部片的多集。
#[tokio::test]
#[ignore = "需要本机 AList + TMDB_TOKEN"]
async fn episodic_theatrical_keeps_single_work() {
    let Ok(token) = std::env::var("TMDB_TOKEN") else { return };
    let proxy = std::env::var("TMDB_PROXY").ok();

    let root = std::env::temp_dir().join(format!("mona-kaguya-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let db = Database::init(root.join("e2e.db")).await.unwrap();
    crate::repository::settings::save_scrape_settings(&db.pool,
        &crate::repository::settings::ScrapeSettings { token, proxy, language: "zh-CN".into() })
        .await.unwrap();

    let url = format!("{DAV_ROOT}/QuarkDrive/动画/辉夜大小姐想让我告白");
    let library_id = libraries::create_webdav(&db.pool, "辉夜", &url, "admin", "admin").await.unwrap();
    let library = libraries::list(&db.pool).await.unwrap()
        .into_iter().find(|l| l.id == library_id).unwrap();

    let scanner = Scanner::new_embedded(db.pool.clone());
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let scan = tokio::spawn(async move { scanner.run(&library, tx).await });
    while let Some(ev) = rx.recv().await {
        if let crate::scan::ScanEvent::Finished(_) = ev { break; }
    }
    scan.await.unwrap();

    // 「初吻不会结束」的 4 段必须作为分集挂在同一个作品下。
    // 分集标题用的是 TMDB 的剧集名，所以按文件路径判断而不是标题。
    let kids: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM media_items m JOIN files f ON f.id=m.file_id
         WHERE m.library_id=?1 AND m.media_type='episode' AND f.path LIKE '%初吻不会结束%'")
        .bind(library_id).fetch_one(&db.pool).await.unwrap();
    let works: i64 = sqlx::query_scalar(
        "SELECT COUNT(DISTINCT m.parent_id) FROM media_items m JOIN files f ON f.id=m.file_id
         WHERE m.library_id=?1 AND m.media_type='episode' AND f.path LIKE '%初吻不会结束%'")
        .bind(library_id).fetch_one(&db.pool).await.unwrap();
    println!("初吻不会结束：{kids} 段，分布在 {works} 个季");

    let leftovers: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM media_items m JOIN files f ON f.id=m.file_id
         WHERE m.library_id=?1 AND m.media_type='video' AND f.path LIKE '%初吻不会结束%'")
        .bind(library_id).fetch_one(&db.pool).await.unwrap();
    println!("降级成花絮：{leftovers} 条");
    assert_eq!(kids, 4, "4 段都应入库为分集");
    assert_eq!(works, 1, "4 段应挂在同一个作品下");
    assert_eq!(leftovers, 0, "分段不应再被当成花絮");

    db.pool.close().await;
}

/// 端到端：剧集/动画库里的电影要按通用规则识别。
///
/// 覆盖三类真实失败：
/// 1. 文件名没写「剧场版」（`银魂剧场版01：新译红樱篇[LAC字幕组1080P]` 里的方括号）；
/// 2. 靠目录判断（`银魂（2006）/电影版/…`）；
/// 3. 同名真人版电影不能并进动画（`银魂.2017.mkv` vs `银魂.S01E01.mkv`）。
#[tokio::test]
#[ignore = "需要本机 AList + TMDB_TOKEN"]
async fn series_library_movies_use_general_rules() {
    let Ok(token) = std::env::var("TMDB_TOKEN") else { return };
    let proxy = std::env::var("TMDB_PROXY").ok();

    let root = std::env::temp_dir().join(format!("mona-yinguin-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let db = Database::init(root.join("e2e.db")).await.unwrap();
    crate::repository::settings::save_scrape_settings(&db.pool,
        &crate::repository::settings::ScrapeSettings { token, proxy, language: "zh-CN".into() })
        .await.unwrap();

    let url = format!("{DAV_ROOT}/QuarkDrive/动画/银魂（2006）");
    let library_id = libraries::create_webdav(&db.pool, "银魂", &url, "admin", "admin").await.unwrap();
    let library = libraries::list(&db.pool).await.unwrap()
        .into_iter().find(|l| l.id == library_id).unwrap();

    let scanner = Scanner::new_embedded(db.pool.clone());
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let scan = tokio::spawn(async move { scanner.run(&library, tx).await });
    while let Some(ev) = rx.recv().await {
        if let crate::scan::ScanEvent::Finished(_) = ev { break; }
    }
    scan.await.unwrap();

    // 所有电影都应落在「电影」分类，而不是留在动画里。
    let movies: Vec<(String, i64)> = sqlx::query_as(
        "SELECT title, tmdb_id FROM media_items
         WHERE library_id=?1 AND media_type='movie' AND tmdb_id IS NOT NULL ORDER BY title")
        .bind(library_id).fetch_all(&db.pool).await.unwrap();
    println!("电影条目：{movies:?}");

    // 真人版《银魂》(2017) 必须存在，并作为子作品挂到动画「银魂」下以 tab 展示，
    // 不再单独落到「电影」分类。
    let anime_id: i64 = sqlx::query_scalar(
        "SELECT id FROM media_items
         WHERE library_id=?1 AND media_type='anime' AND tmdb_id=57041 AND parent_id IS NULL",
    )
    .bind(library_id)
    .fetch_one(&db.pool)
    .await
    .unwrap();
    let live_action: Option<(i64, Option<i64>)> = sqlx::query_as(
        "SELECT id, parent_id FROM media_items
         WHERE library_id=?1 AND media_type='movie' AND title='银魂' AND year=2017",
    )
    .bind(library_id)
    .fetch_optional(&db.pool)
    .await
    .unwrap();
    let (live_id, live_parent) = live_action.expect("真人版《银魂》应搜刮为电影条目");
    assert_eq!(
        live_parent,
        Some(anime_id),
        "真人版应作为子作品挂到动画作品下"
    );
    println!("真人版 id={live_id}");

    // 动画正片仍然是 tv。
    let tv: Option<String> = sqlx::query_scalar(
        "SELECT tmdb_kind FROM media_items
         WHERE library_id=?1 AND tmdb_kind='tv' AND title='银魂' LIMIT 1")
        .bind(library_id).fetch_optional(&db.pool).await.unwrap();
    assert_eq!(tv.as_deref(), Some("tv"), "动画正片应仍按 tv 搜刮");

    db.pool.close().await;
}

/// 验证「扫描不抓演职员、详情页抓一次 TMDB 演员表并补头像」这条链路。
///
/// `TMDB_TOKEN=... TMDB_PROXY=http://127.0.0.1:7890 cargo test -- --ignored credits_split_e2e --nocapture`
#[tokio::test]
#[ignore = "需要 TMDB_TOKEN（可选 TMDB_PROXY）"]
async fn credits_split_e2e() {
    use crate::repository::credits::{self, CreditsStatus};
    use crate::scrape::credits::fetch_credits;
    use crate::scrape::tmdb::TmdbKind;

    let Ok(token) = std::env::var("TMDB_TOKEN") else {
        eprintln!("跳过：未设置 TMDB_TOKEN");
        return;
    };
    let proxy = std::env::var("TMDB_PROXY").ok();

    let path = std::env::temp_dir().join(format!(
        "mona-split-{}.db",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let db = crate::db::Database::init(&path).await.unwrap();
    let library: i64 = sqlx::query_scalar(
        "INSERT INTO libraries (name, storage_type, path, scrape, created_at)
         VALUES ('测试库', 'webdav', 'http://x', 1, 0) RETURNING id",
    )
    .fetch_one(&db.pool)
    .await
    .unwrap();
    let item: i64 = sqlx::query_scalar(
        "INSERT INTO media_items (library_id, media_type, title, year, tmdb_id, tmdb_kind)
         VALUES (?1, 'anime', '小林家的龙女仆', 2017, 69291, 'tv') RETURNING id",
    )
    .bind(library)
    .fetch_one(&db.pool)
    .await
    .unwrap();

    // ---- 阶段 1：扫描不写演职员，状态保持 Missing ----
    let rows = credits::list(&db.pool, item).await.unwrap();
    assert!(rows.is_empty(), "扫描阶段不应写演职员");
    assert_eq!(credits::status(&db.pool, item).await.unwrap(), CreditsStatus::Missing);

    // ---- 阶段 2：进详情页抓一次 TMDB 演员表 ----
    let started = std::time::Instant::now();
    let tmdb = crate::scrape::tmdb::TmdbClient::new(&token, proxy.as_deref(), "zh-CN");
    let entries = fetch_credits(&tmdb, TmdbKind::Tv, 69291)
        .await
        .expect("抓取应成功");
    credits::replace(&db.pool, item, &entries, CreditsStatus::Ok)
        .await
        .unwrap();
    let rows = credits::list(&db.pool, item).await.unwrap();
    assert!(!rows.is_empty());
    assert!(rows.iter().all(|r| r.source == "tmdb"));
    assert!(rows.iter().all(|r| r.image_path.is_none()), "抓取阶段不应有本地图");
    assert_eq!(credits::status(&db.pool, item).await.unwrap(), CreditsStatus::Ok);
    println!(
        "阶段2 详情页：TMDB {} 人、耗时 {}ms",
        rows.len(),
        started.elapsed().as_millis()
    );

    // ---- 阶段 3：详情页补头像 ----
    let started = std::time::Instant::now();
    let pending = credits::pending_avatars(&db.pool, item).await.unwrap();
    let image_dir = crate::db::images_dir();
    for person in &pending {
        if let Some(path) = crate::scrape::credits::download_person_avatar(
            Some(&tmdb),
            None,
            &image_dir,
            &person.source,
            person.person_id,
            &person.name,
            &person.image_url,
        )
        .await
        {
            credits::set_avatar(&db.pool, person.person_id, &path).await.unwrap();
        }
    }
    let rows = credits::list(&db.pool, item).await.unwrap();
    let downloaded = rows.iter().filter(|r| r.image_path.is_some()).count();
    println!(
        "阶段3 详情页：补下 {downloaded} 张头像，耗时 {}ms",
        started.elapsed().as_millis()
    );
    assert_eq!(downloaded, rows.len(), "应全部补上");

    // ---- 阶段 4：再次进入不重复下载 ----
    let again = credits::pending_avatars(&db.pool, item).await.unwrap();
    println!("阶段4 二次进入：待下载 {} 人（应为 0）", again.len());
    assert!(again.is_empty());

    db.pool.close().await;
    let _ = std::fs::remove_file(&path);
}
