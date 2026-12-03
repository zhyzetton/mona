use std::sync::Arc;

use crate::storage::webdav::WebDavStorage;
use crate::storage::StorageBackend;

/// 真实 AList 端到端检查，需要本机运行 AList：
/// `cargo test -- --ignored webdav_lists_real_alist`
#[tokio::test]
#[ignore = "需要本机运行 AList (127.0.0.1:5244)"]
async fn webdav_lists_real_alist() {
    let root = std::env::var("MONA_TEST_DAV")
        .unwrap_or_else(|_| "http://127.0.0.1:5244/dav/QuarkDrive/电影".to_owned());
    let storage = Arc::new(WebDavStorage::new(
        root.clone(),
        Some("admin".to_owned()),
        Some("admin".to_owned()),
    ));

    let entries = storage.list_dir(&root).await.expect("列目录应成功");
    assert!(!entries.is_empty(), "电影目录不应为空");

    let dirs: Vec<_> = entries.iter().filter(|entry| entry.is_dir).collect();
    println!("根目录下 {} 个条目，其中 {} 个目录", entries.len(), dirs.len());
    for dir in dirs.iter().take(5) {
        println!("  DIR {}", dir.name);
    }

    // 电影目录下全是"片名"子目录，文件在第三层。递归找第一个文件。
    let mut pending: Vec<String> = dirs.iter().take(5).map(|dir| dir.path.clone()).collect();
    let mut found = None;
    while let Some(dir) = pending.pop() {
        let children = storage.list_dir(&dir).await.expect("列子目录应成功");
        println!("{dir} 下有 {} 个条目", children.len());
        for child in &children {
            println!(
                "  {} {} ({} MB)",
                if child.is_dir { "DIR " } else { "FILE" },
                child.name,
                child.size / 1024 / 1024
            );
        }
        if let Some(file) = children.into_iter().find(|entry| !entry.is_dir) {
            found = Some(file);
            break;
        }
        pending.extend(
            storage
                .list_dir(&dir)
                .await
                .unwrap_or_default()
                .into_iter()
                .filter(|entry| entry.is_dir)
                .map(|entry| entry.path),
        );
    }

    let file = found.expect("应能在两层内找到视频文件");
    println!("file.path = {}", file.path);
    assert!(file.path.starts_with("http://"), "文件路径应为完整 URL: {}", file.path);
    assert!(file.size > 0, "文件大小应大于 0: {file:?}");
    assert!(file.modified.is_some(), "应解析出修改时间");
}

/// 端到端：登记 WebDAV 源 → 浏览目录 → 添加为媒体库。
///
/// ```text
/// cargo test -- --ignored --nocapture source_browse_and_add
/// ```
#[tokio::test]
#[ignore = "需要本机 AList 在 127.0.0.1:5244（admin/admin）"]
async fn source_browse_and_add() {
    use crate::db::Database;
    use crate::repository::{libraries, sources};
    use crate::storage::webdav::WebDavStorage;
    use crate::storage::StorageBackend;

    let root = std::env::temp_dir().join(format!("mona-src-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let db = Database::init(root.join("t.db")).await.unwrap();

    // 1) 登记源（QuarkDrive 根目录）
    let src_id = sources::create(
        &db.pool,
        "QuarkDrive",
        "http://127.0.0.1:5244/dav/QuarkDrive/",
        "admin",
        "admin",
    )
    .await
    .unwrap();
    let source = sources::get(&db.pool, src_id).await.unwrap().expect("源应存在");
    println!("源：{} {}", source.name, source.url);

    // 2) 用源根构造 storage，列出顶层目录
    let storage = WebDavStorage::new(
        source.url.clone(),
        source.username.clone(),
        source.password.clone(),
    );
    let entries = match storage.list_dir(&source.url).await {
        Ok(e) => e,
        Err(err) => {
            eprintln!("跳过：无法访问 AList（{err}）");
            db.pool.close().await;
            return;
        }
    };
    let mut dirs: Vec<_> = entries.into_iter().filter(|e| e.is_dir).collect();
    dirs.sort_by(|a, b| a.name.cmp(&b.name));
    println!("顶层目录 {} 个：{:?}", dirs.len(), dirs.iter().map(|d| &d.name).collect::<Vec<_>>());
    assert!(!dirs.is_empty(), "源根下应有子目录");

    // 3) 下钻一层（剧集）
    let series_dir = dirs
        .iter()
        .find(|d| d.name == "剧集")
        .expect("应有「剧集」目录");
    let children = storage.list_dir(&series_dir.path).await.expect("应能列出剧集目录");
    let child_dirs: Vec<_> = children.iter().filter(|e| e.is_dir).collect();
    println!("剧集下 {} 个子目录，例：{:?}", child_dirs.len(),
        child_dirs.iter().take(3).map(|d| &d.name).collect::<Vec<_>>());

    // 4) 选第一个子目录添加为媒体库
    let picked = child_dirs.first().expect("剧集下应有子目录");
    let lib_id = libraries::create_webdav(
        &db.pool,
        &picked.name,
        picked.path.trim_end_matches('/'),
        "admin",
        "admin",
    )
    .await
    .unwrap();
    let lib = libraries::list(&db.pool).await.unwrap()
        .into_iter().find(|l| l.id == lib_id).unwrap();
    println!("已建库：{}（{}）", lib.name, lib.path);
    assert_eq!(lib.storage_type, crate::models::StorageType::WebDav);
    assert!(lib.path.starts_with(&source.url), "库路径应在源之下");

    db.pool.close().await;
    let _ = std::fs::remove_dir_all(&root);
}
