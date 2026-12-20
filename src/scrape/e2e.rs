use crate::scrape::tmdb::{TmdbClient, TmdbKind};

/// 回归：方括号罗马音剧集名（本地化标题与文件名零重叠）应靠别名校验命中。
/// `cargo test -- --ignored romaji_bracket_series --nocapture`
#[tokio::test]
#[ignore = "读应用设置库并请求 TMDB"]
async fn romaji_bracket_series_matches() {
    use crate::models::MediaType;
    use crate::scan::group::{group_files, ScannedFile};
    use crate::scan::scraper::Scraper;

    let db = crate::db::Database::init(crate::db::resolve_db_path())
        .await
        .expect("打开应用数据库");
    let settings = crate::repository::settings::load_scrape_settings(&db.pool)
        .await
        .expect("读取搜刮配置");
    assert!(settings.is_enabled(), "应用里未配置 TMDB 令牌");

    let root = std::env::temp_dir().join(format!("mona-houkago-{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    let scraper = Scraper::new(&settings, root.join("images"));

    let files: Vec<ScannedFile> = (1..=3)
        .map(|ep| ScannedFile {
            path: format!("http://x/dav/[Houkago Teibou Nisshi][{ep:02}][1080p].mkv"),
            name: format!("[Houkago Teibou Nisshi][{ep:02}][1080p].mkv"),
            size: 1_000_000_000,
            modified: None,
            relative_dir: vec!["[Houkago Teibou Nisshi]".to_owned()],
        })
        .collect();
    let works = group_files(files, MediaType::Anime);
    assert_eq!(works.len(), 1);
    let work = &works[0];
    assert_eq!(work.title, "Houkago Teibou Nisshi");
    let kind = work.tmdb_kind(MediaType::Anime).expect("多文件动画应判为剧集");

    let mut result = scraper.scrape(work, kind).await;
    if result.is_err() {
        // 代理节点偶发 tls handshake eof，与匹配算法无关，再给一次机会。
        result = scraper.scrape(work, kind).await;
    }
    let scraped = result
        .expect("搜刮应成功")
        .expect("罗马音方括号剧集名应匹配到 TMDB 条目");
    println!(
        "匹配：[{}] {} / {:?}",
        scraped.detail.tmdb_id, scraped.detail.title, scraped.detail.year
    );
    assert_eq!(scraped.detail.tmdb_id, 94631, "应命中 放学后海堤日记");

    db.pool.close().await;
    let _ = std::fs::remove_dir_all(&root);
}

/// 回归：文件名只剩罗马音、文件夹是中文译名时，以文件夹为权威名搜刮。
/// `cargo test -- --ignored chinese_dir_rescues --nocapture`
#[tokio::test]
#[ignore = "读应用设置库并请求 TMDB"]
async fn chinese_dir_rescues_romaji_files() {
    use crate::models::MediaType;
    use crate::scan::group::{group_files, ScannedFile};
    use crate::scan::scraper::Scraper;

    let db = crate::db::Database::init(crate::db::resolve_db_path())
        .await
        .expect("打开应用数据库");
    let settings = crate::repository::settings::load_scrape_settings(&db.pool)
        .await
        .expect("读取搜刮配置");
    assert!(settings.is_enabled(), "应用里未配置 TMDB 令牌");

    let root = std::env::temp_dir().join(format!("mona-dirfall-{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    let scraper = Scraper::new(&settings, root.join("images"));

    let files: Vec<ScannedFile> = (1..=3)
        .map(|ep| ScannedFile {
            path: format!("http://x/dav/放学后的海堤日记/Houkago - {ep:02} [1080p].mkv"),
            name: format!("Houkago - {ep:02} [1080p].mkv"),
            size: 1_000_000_000,
            modified: None,
            relative_dir: vec!["放学后的海堤日记".to_owned()],
        })
        .collect();
    let works = group_files(files, MediaType::Anime);
    assert_eq!(works.len(), 1);
    let work = &works[0];
    // 作品名取文件夹（权威名）；文件名罗马音只做别名兜底。
    assert_eq!(work.title, "放学后的海堤日记");
    let kind = work.tmdb_kind(MediaType::Anime).expect("多文件动画应判为剧集");

    let mut result = scraper.scrape(work, kind).await;
    for _ in 0..2 {
        if result.is_ok() {
            break;
        }
        // 代理节点偶发 tls handshake eof，与匹配算法无关，再给机会。
        result = scraper.scrape(work, kind).await;
    }
    let scraped = result
        .expect("搜刮应成功")
        .expect("文件夹中文名应命中 TMDB 条目");
    println!(
        "匹配：[{}] {} / {:?}",
        scraped.detail.tmdb_id, scraped.detail.title, scraped.detail.year
    );
    assert_eq!(scraped.detail.tmdb_id, 94631, "应命中 放学后海堤日记");

    db.pool.close().await;
    let _ = std::fs::remove_dir_all(&root);
}

/// 回归：带季后缀的罗马音剧集名（TMDB 条目为主标题+副标题）应命中主条目。
/// `cargo test -- --ignored season_suffix_series --nocapture`
#[tokio::test]
#[ignore = "读应用设置库并请求 TMDB"]
async fn season_suffix_series_matches() {
    use crate::models::MediaType;
    use crate::scan::group::{group_files, ScannedFile};
    use crate::scan::scraper::Scraper;

    let db = crate::db::Database::init(crate::db::resolve_db_path())
        .await
        .expect("打开应用数据库");
    let settings = crate::repository::settings::load_scrape_settings(&db.pool)
        .await
        .expect("读取搜刮配置");
    assert!(settings.is_enabled(), "应用里未配置 TMDB 令牌");

    let root = std::env::temp_dir().join(format!("mona-magia-{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    let scraper = Scraper::new(&settings, root.join("images"));

    let files: Vec<ScannedFile> = (1..=3)
        .map(|ep| ScannedFile {
            path: format!("http://x/dav/Magia Record Final Season/[{ep:02}][1080p].mkv"),
            name: format!("[Magia Record Final Season][{ep:02}][1080p].mkv"),
            size: 1_000_000_000,
            modified: None,
            relative_dir: vec!["Magia Record Final Season".to_owned()],
        })
        .collect();
    let works = group_files(files, MediaType::Anime);
    assert_eq!(works.len(), 1);
    let work = &works[0];
    assert_eq!(work.title, "Magia Record Final Season");
    let kind = work.tmdb_kind(MediaType::Anime).expect("多文件动画应判为剧集");

    let mut result = scraper.scrape(work, kind).await;
    for _ in 0..2 {
        if result.is_ok() {
            break;
        }
        // 代理节点偶发 tls handshake eof，与匹配算法无关，再给机会。
        result = scraper.scrape(work, kind).await;
    }
    let scraped = result
        .expect("搜刮应成功")
        .expect("带季后缀的剧集名应匹配到 TMDB 主条目");
    println!(
        "匹配：[{}] {} / {:?}",
        scraped.detail.tmdb_id, scraped.detail.title, scraped.detail.year
    );
    assert_eq!(scraped.detail.tmdb_id, 94523, "应命中 魔法纪录 魔法少女小圆外传");

    db.pool.close().await;
    let _ = std::fs::remove_dir_all(&root);
}

/// 真实 TMDB 端到端检查：
/// `TMDB_TOKEN=... TMDB_PROXY=http://127.0.0.1:7890 cargo test -- --ignored tmdb_real`
/// 未设环境变量时回退读应用设置库里的 token/代理。
#[tokio::test]
#[ignore = "需要 TMDB_TOKEN 或应用已配置（可选 TMDB_PROXY）"]
async fn tmdb_real_search_and_detail() {
    let (token, proxy) = match std::env::var("TMDB_TOKEN") {
        Ok(token) => (token, std::env::var("TMDB_PROXY").ok()),
        Err(_) => {
            let Ok(db) = crate::db::Database::init(crate::db::resolve_db_path()).await else {
                eprintln!("跳过：未设置 TMDB_TOKEN 且打不开应用数据库");
                return;
            };
            let settings = crate::repository::settings::load_scrape_settings(&db.pool)
                .await
                .expect("读取搜刮配置");
            db.pool.close().await;
            if !settings.is_enabled() {
                eprintln!("跳过：未设置 TMDB_TOKEN");
                return;
            }
            (settings.token, settings.proxy)
        }
    };
    let client = TmdbClient::new(token, proxy.as_deref(), "zh-CN");

    client.ping().await.expect("TMDB 连接应成功");

    let cases: &[(TmdbKind, &str, Option<i64>, &str)] = &[
        (TmdbKind::Tv, "请回答1988", Some(2015), "请回答1988"),
        (TmdbKind::Movie, "奥本海默", Some(2023), "奥本海默"),
        (TmdbKind::Movie, "千与千寻", Some(2001), "千与千寻"),
        (TmdbKind::Tv, "老友记", Some(1994), "老友记"),
        (TmdbKind::Tv, "低智商犯罪", Some(2026), "低智商犯罪"),
        (TmdbKind::Movie, "死侍与金刚狼", Some(2024), "死侍与金刚狼"),
    ];

    for (kind, query, year, expected) in cases {
        let hits = client.search(*kind, query, *year).await.expect("搜索应成功");
        let first = hits.first().unwrap_or_else(|| panic!("{query} 应有结果"));

        // 带年份时第一条必须命中；这是搜刮准确率的关键保障。
        assert!(
            first.title.contains(expected) || expected.contains(&first.title),
            "{query} 期望 {expected}，实际 {}",
            first.title
        );
        println!(
            "{} {:?} => [{}] {} ({:?})",
            kind.as_str(),
            query,
            first.id,
            first.title,
            first.year
        );
    }

    // 电影详情：时长、类型、演员
    let movie = client.movie_detail(872585).await.expect("电影详情");
    assert_eq!(movie.title, "奥本海默");
    assert_eq!(movie.runtime_secs, Some(181 * 60));
    assert!(!movie.genres.is_empty());
    assert!(!movie.actors.is_empty());
    assert!(movie.poster_path.is_some());
    println!(
        "电影：{} / {} 分钟 / 类型 {:?} / 演员 {} 人",
        movie.title,
        movie.runtime_secs.unwrap() / 60,
        movie.genres,
        movie.actors.len()
    );

    // 剧集详情：分集应被合并进来，且带 runtime
    let tv = client.tv_detail(64010).await.expect("剧集详情");
    assert_eq!(tv.title, "请回答1988");
    assert!(!tv.episodes.is_empty(), "应拉到分集");
    let with_runtime = tv.episodes.iter().filter(|e| e.runtime.is_some()).count();
    assert!(with_runtime > 0, "分集应有 runtime");
    println!(
        "剧集：{} / 共 {} 集（其中 {} 集有时长）/ 季 {:?}",
        tv.title,
        tv.episodes.len(),
        with_runtime,
        tv.seasons
    );

    // 海报下载
    let target = std::env::temp_dir().join("mona-tmdb-test-poster.jpg");
    client
        .download_image(movie.poster_path.as_deref().unwrap(), "w500", &target)
        .await
        .expect("海报下载应成功");
    let size = std::fs::metadata(&target).expect("海报应存在").len();
    assert!(size > 10_000, "海报文件过小: {size} 字节");
    println!("海报下载成功：{size} 字节");
    let _ = std::fs::remove_file(&target);
}

/// 回归：动画剧场版标题带「剧场版/映画」前缀、副标题连字符与半角感叹号时，
/// Bangumi 整串搜索返回空列表，导致评分/声优回退成 TMDB；
/// 逐级放宽关键词后应能匹配到正确条目。
/// `cargo test -- --ignored theatrical_subtitle_resolves_bangumi --nocapture`
#[tokio::test]
#[ignore = "读应用设置库并请求 Bangumi"]
async fn theatrical_subtitle_resolves_bangumi_subject() {
    use crate::scrape::bangumi::BangumiClient;

    let db = crate::db::Database::init(crate::db::resolve_db_path())
        .await
        .expect("打开应用数据库");
    let settings = crate::repository::settings::load_scrape_settings(&db.pool)
        .await
        .expect("读取搜刮配置");
    let client = BangumiClient::new(settings.proxy.as_deref());

    let titles = [
        "剧场版 中二病也要谈恋爱！ -Take On Me-",
        "映画 中二病でも恋がしたい! -Take On Me-",
    ];
    let mut resolved =
        crate::scrape::rating::resolve_bangumi_subject(&client, None, &titles, Some(2018)).await;
    if resolved.is_err() {
        // 代理节点偶发 TLS 抖动，与匹配逻辑无关，再给一次机会。
        resolved =
            crate::scrape::rating::resolve_bangumi_subject(&client, None, &titles, Some(2018))
                .await;
    }
    let subject = resolved.expect("搜索不应报错").expect("应匹配到 Bangumi 条目");
    println!(
        "匹配：{} {} / {:?}",
        subject.id, subject.name, subject.name_cn
    );
    assert_eq!(subject.id, 215425, "应命中《映画 中二病でも恋がしたい！ -Take On Me-》");

    db.pool.close().await;
}
