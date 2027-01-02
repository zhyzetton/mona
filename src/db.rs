use std::path::{Path, PathBuf};
use std::time::Duration;

use sqlx::sqlite::{
    SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous,
};
use sqlx::SqlitePool;

/// 应用数据目录：`%APPDATA%\mona`（Windows）、`~/Library/Application Support/mona`（macOS）、
/// `~/.local/share/mona`（Linux）。可用 `MONA_DATA_DIR` 覆盖。
pub fn data_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("MONA_DATA_DIR") {
        return PathBuf::from(dir);
    }
    dirs::data_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("mona")
}

/// 数据库路径；可用 `MONA_DB_PATH` 覆盖（测试/预览用）。
pub fn resolve_db_path() -> PathBuf {
    if let Some(path) = std::env::var_os("MONA_DB_PATH") {
        return PathBuf::from(path);
    }
    data_dir().join("mona.db")
}

/// 海报缩略图缓存目录：`%LOCALAPPDATA%\mona\thumbnails`（Windows），
/// `~/Library/Caches/mona/thumbnails`（macOS），`~/.cache/mona/thumbnails`（Linux）。
/// 使用 `MONA_DB_PATH` 时放在该库旁边，便于测试/预览隔离。
pub fn thumbnails_dir() -> PathBuf {
    if let Some(db) = std::env::var_os("MONA_DB_PATH") {
        if let Some(parent) = PathBuf::from(db).parent() {
            return parent.join("thumbnails");
        }
    }
    let base = dirs::cache_dir()
        .map(|dir| dir.join("mona"))
        .unwrap_or_else(data_dir);
    base.join("thumbnails")
}

/// 搜刮图片（海报、背景）缓存目录。
pub fn images_dir() -> PathBuf {
    if let Some(db) = std::env::var_os("MONA_DB_PATH") {
        if let Some(parent) = PathBuf::from(db).parent() {
            return parent.join("images");
        }
    }
    let base = dirs::cache_dir()
        .map(|dir| dir.join("mona"))
        .unwrap_or_else(data_dir);
    base.join("images")
}

/// 外挂字幕的本地缓存目录（WebDAV 播放前把字幕下载到本地交给播放器）。
pub fn subtitles_dir() -> PathBuf {
    if let Some(db) = std::env::var_os("MONA_DB_PATH") {
        if let Some(parent) = PathBuf::from(db).parent() {
            return parent.join("subtitles");
        }
    }
    let base = dirs::cache_dir()
        .map(|dir| dir.join("mona"))
        .unwrap_or_else(data_dir);
    base.join("subtitles")
}

/// 按顺序执行的迁移脚本，索引 + 1 即 `PRAGMA user_version` 的目标版本。
/// 已发布的迁移不要修改，新增改动请追加到末尾。
const MIGRATIONS: &[&str] = &[
    // 1. 初始表结构
    r#"
    CREATE TABLE IF NOT EXISTS libraries (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        name TEXT NOT NULL,
        storage_type TEXT NOT NULL,
        path TEXT NOT NULL,
        webdav_username TEXT,
        webdav_password TEXT,
        scrape BOOLEAN NOT NULL DEFAULT 1,
        created_at INTEGER NOT NULL
    );

    CREATE TABLE IF NOT EXISTS files (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        library_id INTEGER NOT NULL,
        path TEXT NOT NULL,
        storage_type TEXT NOT NULL,
        size INTEGER NOT NULL,
        duration INTEGER,
        resolution TEXT,
        format TEXT NOT NULL,
        FOREIGN KEY (library_id) REFERENCES libraries(id) ON DELETE CASCADE
    );

    CREATE TABLE IF NOT EXISTS media_items (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        library_id INTEGER NOT NULL,
        parent_id INTEGER,
        file_id INTEGER,
        media_type TEXT NOT NULL,
        title TEXT NOT NULL,
        original_title TEXT,
        year INTEGER,
        overview TEXT,
        poster_path TEXT,
        backdrop_path TEXT,
        rating REAL,
        season_number INTEGER,
        episode_number INTEGER,
        FOREIGN KEY (library_id) REFERENCES libraries(id) ON DELETE CASCADE,
        FOREIGN KEY (parent_id) REFERENCES media_items(id) ON DELETE CASCADE,
        FOREIGN KEY (file_id) REFERENCES files(id) ON DELETE SET NULL
    );
    "#,
    // 2. 扫描所需字段与索引
    r#"
    ALTER TABLE files ADD COLUMN mtime INTEGER;
    ALTER TABLE files ADD COLUMN width INTEGER;
    ALTER TABLE files ADD COLUMN height INTEGER;

    CREATE UNIQUE INDEX IF NOT EXISTS idx_files_library_path ON files(library_id, path);
    CREATE INDEX IF NOT EXISTS idx_files_library ON files(library_id);
    CREATE INDEX IF NOT EXISTS idx_media_items_library ON media_items(library_id);
    CREATE UNIQUE INDEX IF NOT EXISTS idx_media_items_file
        ON media_items(file_id) WHERE file_id IS NOT NULL;
    "#,
    // 3. 海报缩略图（海报墙用缩略图，避免按原始分辨率解码占满内存）
    r#"
    ALTER TABLE media_items ADD COLUMN poster_thumb_path TEXT;
    "#,
    // 4. 应用配置（TMDB 令牌、代理等）与 TMDB 关联字段
    r#"
    CREATE TABLE IF NOT EXISTS settings (
        key TEXT PRIMARY KEY,
        value TEXT NOT NULL
    );

    ALTER TABLE media_items ADD COLUMN tmdb_id INTEGER;
    ALTER TABLE media_items ADD COLUMN tmdb_kind TEXT;
    ALTER TABLE media_items ADD COLUMN air_date TEXT;

    ALTER TABLE libraries ADD COLUMN media_type TEXT;

    -- 把带 WHERE 的部分唯一索引换成普通唯一索引：
    -- SQLite 的 `ON CONFLICT(file_id)` 要求冲突目标与部分索引精确匹配
    -- （还得重复写 WHERE 条件），改普通索引后 upsert 才能正常工作。
    -- SQLite 的唯一索引允许多个 NULL，因此不影响没有文件的 series/season 行。
    DROP INDEX IF EXISTS idx_media_items_file;
    CREATE UNIQUE INDEX IF NOT EXISTS idx_media_items_file ON media_items(file_id);
    "#,
    // 5. 隐藏媒体库：隐私内容不参与首页/分类页展示，但仍可单独扫描与管理
    r#"
    ALTER TABLE libraries ADD COLUMN hidden BOOLEAN NOT NULL DEFAULT 0;
    "#,
    // 6. 早期版本把 WebDAV 文件的 href 相对路径（`/dav/...`）存进了 files.path，
    //    导致播放时无法还原 host。这里补成完整 URL（origin 取自所属媒体库）。
    r#"
    UPDATE files
    SET path = (
        SELECT substr(l.path, 1, instr(substr(l.path, 9), '/') + 7) || files.path
        FROM libraries l
        WHERE l.id = files.library_id
    )
    WHERE storage_type = 'webdav'
      AND path LIKE '/%'
      AND NOT path LIKE 'http%'
      AND library_id IN (SELECT id FROM libraries WHERE path LIKE 'http%');
    "#,
    // 7. 分类规则调整：本地库的内容归入「本地」，网盘里搜刮失败的归入「其他」。
    //
    // 之前所有未搜刮条目都写成 'video'，现在：
    // - 本地库（storage_type='local'）的 video → local
    // - 网盘库里没拿到 tmdb_id 的 movie/series 等 → video（其他）
    r#"
    UPDATE media_items
    SET media_type = 'local'
    WHERE media_type = 'video'
      AND library_id IN (SELECT id FROM libraries WHERE storage_type = 'local');

    UPDATE media_items
    SET media_type = 'video'
    WHERE media_type IN ('movie', 'series', 'anime', 'variety', 'documentary', 'concert')
      AND tmdb_id IS NULL
      AND library_id IN (SELECT id FROM libraries WHERE storage_type = 'webdav');
    "#,
    // 8. 本地库的扫描结果归入「本地」。
    //
    // 旧版本里 `Library::effective_media_type()` 对没有分类关键字的库一律
    // 回退到 `Video`，于是本地库的条目被写成 'video'（「其他」分类），
    // 「本地」页面永远为空。第 7 条迁移只修正了当时已有的行，
    // 之后每次扫描又会写回 'video'。这里再修一次历史数据。
    r#"
    UPDATE media_items
    SET media_type = 'local'
    WHERE media_type = 'video'
      AND parent_id IS NULL
      AND library_id IN (SELECT id FROM libraries WHERE storage_type = 'local');
    "#,
    // 9. 搜刮失败的电影/剧集残留在旧作品树里。
    //
    // write_unscraped 以前没有清空 parent_id，重扫后这些行仍挂在
    // 老的 series/season 下，但选集查询只取 media_type='episode' 的行，
    // 于是它们既不属于任何作品、也不出现在海报墙 —— 表现为「文件消失了」。
    r#"
    UPDATE media_items
    SET parent_id = NULL,
        season_number = NULL,
        episode_number = NULL
    WHERE media_type IN ('video', 'local')
      AND parent_id IS NOT NULL;
    "#,
    // 10. WebDAV「源」：一个服务器地址 + 凭据，作为添加媒体库的浏览起点。
    //
    // 之前添加 WebDAV 库必须手填完整目录 URL，每次都要重填账号密码。
    // 现在先把源登记一次，再浏览它的目录树勾选要添加的文件夹。
    // 源只是登记簿：添加库时仍把目录 URL 与凭据复制进 libraries，
    // 因此扫描/播放路径完全不变。
    r#"
    CREATE TABLE IF NOT EXISTS webdav_sources (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        name TEXT NOT NULL,
        url TEXT NOT NULL,
        username TEXT,
        password TEXT,
        created_at INTEGER NOT NULL
    );
    "#,
    // 11. 演职员表。
    //
    // 人物与作品分开存：同一个演员常常横跨多部作品，把演员信息塞进
    // 每部作品的行里会重复存很多遍，图也要重下。
    //
    //   persons         一个人一行，头像只下载一次
    //   media_credits   只存「哪个作品里的谁演了谁」这层关系
    //
    // `source` + `source_id` 是唯一键，预留多数据源的命名空间隔离。
    //
    // 数据处理分两步：
    //   * 扫描时  不请求演职员（减少搜刮时间）。
    //   * 详情页  抓一次 TMDB 演员表（名字 / 角色 / 头像远端地址）并缓存，
    //             再把头像下载到本地（`image_path` 为空时下载）。
    r#"
    CREATE TABLE IF NOT EXISTS persons (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        -- 'tmdb'
        source TEXT NOT NULL,
        -- 数据源里的 person id
        source_id INTEGER NOT NULL,
        name TEXT NOT NULL,
        -- 已下载到本地的头像路径（gpui 的 img() 走文件路径已验证可用）
        image_path TEXT,
        -- 头像下载失败的标记，避免每次进页面都重试同一个坏地址
        image_failed INTEGER NOT NULL DEFAULT 0
    );

    CREATE UNIQUE INDEX IF NOT EXISTS idx_persons_source
        ON persons(source, source_id);

    CREATE TABLE IF NOT EXISTS media_credits (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        media_item_id INTEGER NOT NULL,
        person_id INTEGER NOT NULL,
        -- 饰演的角色 / 配音的角色
        character TEXT,
        sort_order INTEGER NOT NULL DEFAULT 0,
        FOREIGN KEY (media_item_id) REFERENCES media_items(id) ON DELETE CASCADE,
        FOREIGN KEY (person_id) REFERENCES persons(id) ON DELETE CASCADE
    );

    CREATE INDEX IF NOT EXISTS idx_media_credits_item ON media_credits(media_item_id);
    CREATE INDEX IF NOT EXISTS idx_media_credits_person ON media_credits(person_id);

    ALTER TABLE media_items ADD COLUMN credits_status TEXT;
    ALTER TABLE media_items ADD COLUMN credits_fetched_at INTEGER;
    "#,
    // 12. 分集截图（TMDB 的 still）。
    //
    // `poster_path` 列早就存了远端路径，但从未下载；选集区要显示横向
    // 缩略图，得有本地文件才能渲染。
    //   poster_path  TMDB 远端路径，如 /abc.jpg
    //   still_path   下载到本地的文件，如 %LOCALAPPDATA%\mona\images\still-xxx.jpg
    //
    // 单独一条迁移而不是并进第 11 条：开发期已经跑过第 11 条迁移的库
    // （user_version 已经是 11）不会重新执行它，字段就永远加不上，
    // 表现为详情页报 `no such column: c.still_path`。
    r#"
    ALTER TABLE media_items ADD COLUMN still_path TEXT;
    "#,
    // 13. 演职员改为详情页按需抓取，扫描不写。
    //
    // `image_url` 存远端地址供详情页下载。`credits_status` 标记
    // 「还没抓 / 成功 / 空 / 失败可重试」，避免每次进页面都重复请求。
    r#"
    ALTER TABLE persons ADD COLUMN image_url TEXT;
    "#,
    // 14. 外挂字幕：扫描时按目录匹配同名/同集字幕，播放时交给播放器加载。
    r#"
    ALTER TABLE files ADD COLUMN subtitle_path TEXT;
    "#,
    // 15. 评分改为详情页按需拉取：`rating_source` 记录分数来源
    //     （tmdb / bangumi），`rating_status` 记录拉取状态
    //     （NULL 未拉取 / ok / empty / error），`bangumi_id` 缓存动画在
    //     Bangumi 的条目 id（评分与声优表共用，避免重复搜索）。
    r#"
    ALTER TABLE media_items ADD COLUMN rating_source TEXT;
    ALTER TABLE media_items ADD COLUMN rating_status TEXT;
    ALTER TABLE media_items ADD COLUMN bangumi_id INTEGER;

    -- 旧数据：扫描时写入的评分来自 TMDB，标记为已拉取，详情页不再重复请求。
    UPDATE media_items SET rating_source = 'tmdb', rating_status = 'ok'
    WHERE rating IS NOT NULL AND media_type <> 'anime';

    -- 动画的旧 TMDB 评分清空，改由 Bangumi 按需拉取。
    UPDATE media_items SET rating = NULL WHERE media_type = 'anime';
    "#,
    // 16. 动画演职员显示「角色图 + 声优图」组合。
    //
    // Bangumi 的 characters 接口每个角色自带图片，之前只存了声优头像，
    // 角色信息只有名字文本。角色与人物一样跨作品复用，单独建表：
    //
    //   characters     一个角色一行，角色图只下载一次
    //   media_credits  通过 character_ref_id / character_relation 关联角色
    //
    // 旧的 Bangumi 演职员没有角色图字段：把状态清空让详情页重新抓一次。
    r#"
    CREATE TABLE IF NOT EXISTS characters (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        source TEXT NOT NULL,
        source_id INTEGER NOT NULL,
        name TEXT NOT NULL,
        image_url TEXT,
        image_path TEXT,
        image_failed INTEGER NOT NULL DEFAULT 0
    );

    CREATE UNIQUE INDEX IF NOT EXISTS idx_characters_source
        ON characters(source, source_id);

    ALTER TABLE media_credits ADD COLUMN character_ref_id INTEGER;
    ALTER TABLE media_credits ADD COLUMN character_relation TEXT;

    UPDATE media_items SET credits_status = NULL
    WHERE id IN (
        SELECT DISTINCT c.media_item_id
        FROM media_credits c
        JOIN persons p ON p.id = c.person_id
        WHERE p.source = 'bangumi'
    );
    "#,
    // 17. 角色立绘改为按角色卡比例顶部对齐裁切（原图是极长的竖图，
    //     居中裁切只剩腰部、头部被切掉）。已下载的旧图清空 image_path，
    //     下次进详情页时本地就地裁切（文件已存在，不重新下载）。
    r#"
    UPDATE characters
    SET image_path = NULL, image_failed = 0
    WHERE source = 'bangumi' AND image_path IS NOT NULL;
    "#,
    // 18. Bangumi 搜索改用旧接口，并同时用原名匹配。
    //     之前 v0 搜索接口返回空列表，导致一些动画被误标成 empty（不再重试）。
    //     重置这些没有匹配到 bangumi_id 的动画的评分/演职员状态，下次进详情页
    //     时重新用旧接口匹配；已成功匹配的不动。
    r#"
    UPDATE media_items
    SET rating_status = NULL, credits_status = NULL
    WHERE media_type = 'anime'
      AND bangumi_id IS NULL
      AND (rating_status IN ('empty', 'error') OR credits_status IN ('empty', 'error'));
    "#,
    // 19. 修复旧搜索接口 URL 拼出双斜杠（`/search/subject//关键词`）返回 404
    //     被当成空列表的问题后，之前被误标成 empty 的动画需要再重试一次。
    //     同样只重置没有匹配到 bangumi_id 的条目。
    r#"
    UPDATE media_items
    SET rating_status = NULL, credits_status = NULL
    WHERE media_type = 'anime'
      AND bangumi_id IS NULL
      AND (rating_status IN ('empty', 'error') OR credits_status IN ('empty', 'error'));
    "#,
    // 20. 按季独立展示：季行保存自己的季名、简介、背景图、评分、演职员与同步标记；
    //     动画库里的剧场版改挂到对应动画作品下（清掉 tmdb_id 让下次扫描重新搜刮归属）。
    r#"
    ALTER TABLE media_items ADD COLUMN season_name TEXT;
    ALTER TABLE media_items ADD COLUMN season_synced INTEGER NOT NULL DEFAULT 0;

    UPDATE media_items
    SET poster_path = NULL, backdrop_path = NULL, poster_thumb_path = NULL, overview = NULL
    WHERE media_type = 'season';

    UPDATE media_items
    SET tmdb_id = (SELECT p.tmdb_id FROM media_items p WHERE p.id = media_items.parent_id),
        tmdb_kind = 'tv'
    WHERE media_type = 'season' AND tmdb_id IS NULL;

    UPDATE media_items
    SET tmdb_id = NULL
    WHERE media_type = 'movie'
      AND library_id IN (
          SELECT id FROM libraries
          WHERE media_type = 'anime'
             OR path LIKE '%动画%' OR path LIKE '%动漫%' OR path LIKE '%番剧%'
             OR lower(path) LIKE '%anime%'
      );
    "#,
    // 21. 动画子作品（剧场版/电影版/真人版/番外）一律挂到所属动画作品下以 tab 展示，
    //     不再按 TMDB 是否动画电影决定归属；`animation` 记录该条目自身是否是动画
    //     （子作品据此决定评分/演职员走 Bangumi 还是 TMDB）。旧数据里已挂到动画下的
    //     电影都是动画电影，先回填标记。
    //
    //     Bangumi 声优改为只取原配 CV（过滤中配/粤配）：清空已缓存的动画演职员状态，
    //     详情页下次打开时重新抓取；多季作品的季同步标记也重置，让季行重新拉声优。
    r#"
    ALTER TABLE media_items ADD COLUMN animation INTEGER;

    UPDATE media_items
    SET animation = 1
    WHERE parent_id IS NOT NULL AND media_type = 'movie';

    UPDATE media_items SET credits_status = NULL
    WHERE id IN (
        SELECT DISTINCT c.media_item_id
        FROM media_credits c
        JOIN persons p ON p.id = c.person_id
        WHERE p.source = 'bangumi'
    );

    UPDATE media_items SET season_synced = 0
    WHERE media_type = 'season'
      AND id IN (
          SELECT DISTINCT c.media_item_id
          FROM media_credits c
          JOIN persons p ON p.id = c.person_id
          WHERE p.source = 'bangumi'
      );
    "#,
    // 22. 最近观看记录：播放电影/分集时记录时间，首页与「最近观看」页展示。
    r#"
    ALTER TABLE media_items ADD COLUMN last_watched_at INTEGER;
    "#,
    // 23. Bangumi 搜索改为逐级放宽关键词（去「剧场版/映画」前缀、截副标题、去标点）后，
    //     之前整串搜索返回空列表、被回退成 TMDB 评分/演员的动画条目需要重试一次：
    //     只重置没匹配到 bangumi_id 且确实回退到 TMDB 的动画条目（含挂在动画下的动画子作品），
    //     下次打开详情页时重新匹配 Bangumi；仍匹配不到时会照旧回退 TMDB。
    r#"
    UPDATE media_items
    SET rating = NULL, rating_source = NULL, rating_status = NULL, credits_status = NULL
    WHERE bangumi_id IS NULL
      AND rating_source = 'tmdb'
      AND (media_type = 'anime' OR (animation = 1 AND parent_id IS NOT NULL));
    "#,
    // 24. 资源库可配置元数据源（默认 tmdb，可改 bangumi）；作品/季/电影行记录实际使用的源。
    //     每集截图无论主源是什么都固定从 TMDB 获取。
    r#"
    ALTER TABLE libraries ADD COLUMN metadata_source TEXT NOT NULL DEFAULT 'tmdb';
    ALTER TABLE media_items ADD COLUMN metadata_source TEXT;
    "#,
    // 25. 回退 Bangumi 主源：标题/简介/海报/季/分集恢复统一由 TMDB 提供，
    //     仅动画评分与声优走 Bangumi。
    //     - 清掉所有库的 Bangumi 主源配置标记；
    //     - 对 metadata_source = 'bangumi' 的作品根（含其下季/分集/子作品）：
    //       无观看记录的直接删除 media_items 行（files 表不动），下次扫描自动按 TMDB
    //       重新搜刮建树；有观看记录的保留行并把 metadata_source/tmdb_id 置空，
    //       触发原地重刮覆盖，保住 last_watched_at；
    //     - 挂在其它未受影响作品下的 Bangumi 子作品同理删除/重置。
    r#"
    UPDATE libraries SET metadata_source = 'tmdb' WHERE metadata_source <> 'tmdb';

    -- 1) 先收集要被保留（自身或子孙有观看记录）的 Bangumi 主源根 id。
    CREATE TEMP TABLE IF NOT EXISTS _m25_keep_roots (id INTEGER PRIMARY KEY);
    INSERT INTO _m25_keep_roots (id)
        SELECT r.id FROM media_items r
        WHERE r.metadata_source = 'bangumi' AND r.media_type NOT IN ('season', 'episode')
          AND (
              r.last_watched_at IS NOT NULL
              OR EXISTS (
                  SELECT 1 FROM media_items child
                  WHERE child.last_watched_at IS NOT NULL
                    AND (
                        child.parent_id = r.id
                        OR child.parent_id IN (SELECT s.id FROM media_items s WHERE s.parent_id = r.id)
                    )
              )
          );

    -- 2) 删掉未保留的 Bangumi 主源根/子作品（ON DELETE CASCADE 会连带删掉旗下季、分集，files 不动）。
    DELETE FROM media_items
    WHERE metadata_source = 'bangumi'
      AND media_type NOT IN ('season', 'episode')
      AND id NOT IN (SELECT id FROM _m25_keep_roots);

    -- 3) 保留的作品里：只删没观看过的分集行；季行本身保留（不能级联删已观看分集）。
    DELETE FROM media_items
    WHERE media_type = 'episode' AND last_watched_at IS NULL
      AND parent_id IN (
          SELECT s.id FROM media_items s
          WHERE s.parent_id IN (SELECT id FROM _m25_keep_roots)
      );

    -- 4) 记录剩余所有 Bangumi 标记行，统一重置为待 TMDB 重刮状态并清掉 Bangumi 季文案。
    CREATE TEMP TABLE IF NOT EXISTS _m25_reset_items (id INTEGER PRIMARY KEY);
    INSERT INTO _m25_reset_items (id)
        SELECT id FROM media_items WHERE metadata_source = 'bangumi';

    UPDATE media_items
    SET metadata_source = NULL, tmdb_id = NULL, bangumi_id = NULL,
        rating = NULL, rating_source = NULL, rating_status = NULL,
        credits_status = NULL, season_synced = 0
    WHERE id IN (SELECT id FROM _m25_reset_items);

    UPDATE media_items
    SET season_name = NULL, overview = NULL, year = NULL,
        poster_path = NULL, poster_thumb_path = NULL, backdrop_path = NULL
    WHERE id IN (SELECT id FROM _m25_reset_items) AND media_type = 'season';

    DROP TABLE _m25_reset_items;
    DROP TABLE _m25_keep_roots;
    "#,
];

pub struct Database {
    pub pool: SqlitePool,
    pub path: PathBuf,
}

impl Database {
    /// 打开（必要时创建）指定路径的数据库，并执行迁移。
    pub async fn init(db_path: impl AsRef<Path>) -> Result<Self, sqlx::Error> {
        let path = db_path.as_ref().to_path_buf();
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent).map_err(sqlx::Error::Io)?;
            }
        }

        let options = SqliteConnectOptions::new()
            .filename(&path)
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal)
            .synchronous(SqliteSynchronous::Normal)
            .foreign_keys(true)
            .busy_timeout(Duration::from_secs(10));

        // 迁移阶段用独立的单连接池执行 DDL；结束后关闭它，再建业务连接池。
        // 否则池内旧连接缓存了 ALTER TABLE 之前的 statement 列元数据，
        // SQLite 自动 reprepare 后 SQLx 侧 columns 仍是旧长度，会越界 panic。
        let migrate_pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options.clone())
            .await?;
        Self::migrate(&migrate_pool).await?;
        migrate_pool.close().await;

        let pool = SqlitePoolOptions::new()
            .max_connections(5)
            .connect_with(options)
            .await?;
        Ok(Self { pool, path })
    }

    /// 在标准数据目录打开数据库（首次运行自动创建并迁移）。
    pub async fn open_default() -> Result<Self, sqlx::Error> {
        Self::init(resolve_db_path()).await
    }

    async fn migrate(pool: &SqlitePool) -> Result<(), sqlx::Error> {
        let mut conn = pool.acquire().await?;
        let version: i64 = sqlx::query_scalar("PRAGMA user_version")
            .fetch_one(&mut *conn)
            .await?;
        drop(conn);

        for (index, sql) in MIGRATIONS.iter().enumerate().skip(version as usize) {
            let target_version = (index + 1) as i64;
            let mut tx = pool.begin().await?;
            sqlx::query(sql).execute(&mut *tx).await?;
            sqlx::query(&format!("PRAGMA user_version = {target_version}"))
                .execute(&mut *tx)
                .await?;
            tx.commit().await?;
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_path(tag: &str) -> std::path::PathBuf {
        let unique = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let nonce = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        std::env::temp_dir().join(format!("mona-test-{tag}-{unique}-{nonce}.db"))
    }

    fn cleanup(path: &std::path::Path) {
        let _ = std::fs::remove_file(path);
        let _ = std::fs::remove_file(format!("{}-wal", path.display()));
        let _ = std::fs::remove_file(format!("{}-shm", path.display()));
    }

    #[tokio::test]
    async fn migration_24_adds_metadata_source_columns() {
        let path = temp_path("m24");
        let db = Database::init(path.to_str().unwrap()).await.unwrap();
        let lib_cols: Vec<String> = sqlx::query_scalar("SELECT name FROM pragma_table_info('libraries')")
            .fetch_all(&db.pool).await.unwrap();
        let item_cols: Vec<String> = sqlx::query_scalar("SELECT name FROM pragma_table_info('media_items')")
            .fetch_all(&db.pool).await.unwrap();
        assert!(lib_cols.iter().any(|name| name == "metadata_source"));
        assert!(item_cols.iter().any(|name| name == "metadata_source"));
        let default_source: String = sqlx::query_scalar(
            "INSERT INTO libraries (name,storage_type,path,scrape,created_at) VALUES ('t','local','/x',0,0) RETURNING metadata_source"
        ).fetch_one(&db.pool).await.unwrap();
        assert_eq!(default_source, "tmdb");
        db.pool.close().await;
        cleanup(&path);
    }

    #[tokio::test]
    async fn migration_25_resets_bangumi_primary_rows_and_keeps_watched() {
        let path = temp_path("m25");
        // 先建到 v24 的库，塞入 Bangumi 主源刮过的数据，再升级到 v25 验证。
        let opts = SqliteConnectOptions::new()
            .filename(&path)
            .create_if_missing(true)
            .foreign_keys(true);
        let pool = SqlitePool::connect_with(opts).await.unwrap();
        let mut conn = pool.acquire().await.unwrap();
        for sql in MIGRATIONS.iter().take(24) {
            sqlx::query(sql).execute(&mut *conn).await.unwrap();
        }
        sqlx::query("PRAGMA user_version = 24")
            .execute(&mut *conn)
            .await
            .unwrap();

        sqlx::query("INSERT INTO libraries (id,name,storage_type,path,scrape,created_at,metadata_source) VALUES (1,'动画','webdav','/anime',1,0,'bangumi')")
            .execute(&mut *conn).await.unwrap();
        sqlx::query("INSERT INTO files (id,library_id,path,storage_type,size,format) VALUES (10,1,'/anime/a/01.mkv','webdav',1,'mkv'),(11,1,'/anime/a/02.mkv','webdav',1,'mkv'),(12,1,'/anime/b/01.mkv','webdav',1,'mkv')")
            .execute(&mut *conn).await.unwrap();
        // 根 100：Bangumi 主源刮过，无观看记录 → 应被整棵删掉（含季 101、分集 102）。
        sqlx::query("INSERT INTO media_items (id,library_id,media_type,title,tmdb_id,metadata_source) VALUES (100,1,'anime','错配标题',111,'bangumi')")
            .execute(&mut *conn).await.unwrap();
        sqlx::query("INSERT INTO media_items (id,library_id,parent_id,media_type,title,season_number) VALUES (101,1,100,'season','第 1 季',1)")
            .execute(&mut *conn).await.unwrap();
        sqlx::query("INSERT INTO media_items (id,library_id,parent_id,file_id,media_type,title,season_number,episode_number) VALUES (102,1,101,10,'episode','Bangumi 集名',1,1)")
            .execute(&mut *conn).await.unwrap();

        // 根 200：也是 Bangumi 主源，但分集 202 有观看记录 → 根和季保留并置空 tmdb_id/metadata_source，
        // 未看的分集清掉，已看的分集保留 last_watched_at。
        sqlx::query("INSERT INTO media_items (id,library_id,media_type,title,tmdb_id,metadata_source) VALUES (200,1,'anime','另一部',222,'bangumi')")
            .execute(&mut *conn).await.unwrap();
        sqlx::query("INSERT INTO media_items (id,library_id,parent_id,media_type,title,season_number) VALUES (201,1,200,'season','第 1 季',1)")
            .execute(&mut *conn).await.unwrap();
        sqlx::query("INSERT INTO media_items (id,library_id,parent_id,file_id,media_type,title,season_number,episode_number,last_watched_at) VALUES (202,1,201,11,'episode','看过的一集',1,1,12345)")
            .execute(&mut *conn).await.unwrap();
        sqlx::query("INSERT INTO media_items (id,library_id,parent_id,file_id,media_type,title,season_number,episode_number,last_watched_at) VALUES (203,1,201,NULL,'episode','没文件但看过',1,3,54321)")
            .execute(&mut *conn).await.unwrap();
        // 207 是没文件的未观看空集行 → 会被第 3 步清掉。
        sqlx::query("INSERT INTO media_items (id,library_id,parent_id,media_type,title,season_number,episode_number) VALUES (207,1,201,'episode','空集',1,7)")
            .execute(&mut *conn).await.unwrap();

        // 纯 TMDB 根 300 下面挂了 Bangumi 主源刮的子电影 301（无观看记录）→ 只删 301，根 300 不动。
        // 另挂一个历史上未搜到 tmdb_id 的普通季 302，验证它不被误删。
        sqlx::query("INSERT INTO media_items (id,library_id,media_type,title,tmdb_id,metadata_source) VALUES (300,1,'anime','好根',333,'tmdb')")
            .execute(&mut *conn).await.unwrap();
        sqlx::query("INSERT INTO media_items (id,library_id,parent_id,file_id,media_type,title,tmdb_id,metadata_source) VALUES (301,1,300,12,'movie','错子作品',444,'bangumi')")
            .execute(&mut *conn).await.unwrap();
        sqlx::query("INSERT INTO media_items (id,library_id,parent_id,media_type,title,season_number) VALUES (302,1,300,'season','第 9 季',9)")
            .execute(&mut *conn).await.unwrap();

        drop(conn);
        pool.close().await;

        let db = Database::init(&path).await.unwrap();
        assert!(sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM media_items WHERE id IN (100,101,102,301)")
            .fetch_one(&db.pool).await.unwrap() == 0, "无观看记录的 Bangumi 行应删除");
        let root200: (Option<i64>, Option<String>) = sqlx::query_as("SELECT tmdb_id, metadata_source FROM media_items WHERE id=200")
            .fetch_one(&db.pool).await.unwrap();
        assert_eq!(root200, (None, None), "有观看记录的根保留但标记为待重刮");
        assert_eq!(sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM media_items WHERE id=201 AND parent_id=200").fetch_one(&db.pool).await.unwrap(), 1);
        assert_eq!(sqlx::query_scalar::<_, i64>("SELECT last_watched_at FROM media_items WHERE id=202").fetch_one(&db.pool).await.unwrap(), 12345);
        assert_eq!(sqlx::query_scalar::<_, i64>("SELECT last_watched_at FROM media_items WHERE id=203").fetch_one(&db.pool).await.unwrap(), 54321, "有观看记录的分集必须保留");
        assert_eq!(sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM media_items WHERE id=207").fetch_one(&db.pool).await.unwrap(), 0);
        let root300: (String, Option<i64>) = sqlx::query_as("SELECT COALESCE(metadata_source,'NULL'), tmdb_id FROM media_items WHERE id=300")
            .fetch_one(&db.pool).await.unwrap();
        assert_eq!(root300, ("tmdb".to_owned(), Some(333)));
        assert_eq!(sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM media_items WHERE id=302 AND parent_id=300").fetch_one(&db.pool).await.unwrap(), 1);
        // files 表完全不动。
        assert_eq!(sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM files WHERE library_id=1").fetch_one(&db.pool).await.unwrap(), 3);

        db.pool.close().await;
        cleanup(&path);
    }

    #[tokio::test]
    async fn migrates_legacy_schema() {
        let path = temp_path("migrate");
        let legacy_options = SqliteConnectOptions::new()
            .filename(&path)
            .create_if_missing(true);
        let legacy_pool = SqlitePool::connect_with(legacy_options).await.unwrap();
        sqlx::query(MIGRATIONS[0])
            .execute(&legacy_pool)
            .await
            .unwrap();
        legacy_pool.close().await;

        let db = Database::init(path.to_str().unwrap()).await.unwrap();

        let version: i64 = sqlx::query_scalar("PRAGMA user_version")
            .fetch_one(&db.pool)
            .await
            .unwrap();
        assert_eq!(version, MIGRATIONS.len() as i64);

        let columns: Vec<String> = sqlx::query_scalar("SELECT name FROM pragma_table_info('files')")
            .fetch_all(&db.pool)
            .await
            .unwrap();
        for column in ["mtime", "width", "height"] {
            assert!(
                columns.iter().any(|name| name == column),
                "缺少列 {column}: {columns:?}"
            );
        }

        let indexes: Vec<String> =
            sqlx::query_scalar("SELECT name FROM pragma_index_list('files')")
                .fetch_all(&db.pool)
                .await
                .unwrap();
        assert!(indexes.iter().any(|name| name == "idx_files_library_path"));

        let media_columns: Vec<String> =
            sqlx::query_scalar("SELECT name FROM pragma_table_info('media_items')")
                .fetch_all(&db.pool)
                .await
                .unwrap();
        assert!(media_columns.iter().any(|name| name == "poster_thumb_path"));

        // 迁移是幂等的：重复初始化不报错。
        drop(db);
        let db = Database::init(path.to_str().unwrap()).await.unwrap();
        db.pool.close().await;
        cleanup(&path);
    }

    /// 开发期把新字段并进已有迁移时，跑过那一版的库不会重新执行迁移，
    /// 字段永远加不上（表现为 `no such column`）。这里模拟「库停在 v11、
    /// 没有 still_path」，确认升级到 v12 能补上。
    #[tokio::test]
    async fn upgrades_v11_database_missing_still_path() {
        let path = temp_path("v11");
        let options = SqliteConnectOptions::new()
            .filename(&path)
            .create_if_missing(true);
        let pool = SqlitePool::connect_with(options).await.unwrap();

        // 把前 11 条迁移都跑一遍，再把版本写成 11，模拟"停在 v11"的库。
        for sql in &MIGRATIONS[..11] {
            sqlx::query(sql).execute(&pool).await.unwrap();
        }
        sqlx::query("PRAGMA user_version = 11")
            .execute(&pool)
            .await
            .unwrap();

        let before: Vec<String> =
            sqlx::query_scalar("SELECT name FROM pragma_table_info('media_items')")
                .fetch_all(&pool)
                .await
                .unwrap();
        assert!(
            !before.iter().any(|name| name == "still_path"),
            "前置条件：v11 的库里不应有 still_path"
        );
        pool.close().await;

        // 重新打开应自动补上 v12 的字段。
        let db = Database::init(path.to_str().unwrap()).await.unwrap();
        let after: Vec<String> =
            sqlx::query_scalar("SELECT name FROM pragma_table_info('media_items')")
                .fetch_all(&db.pool)
                .await
                .unwrap();
        assert!(
            after.iter().any(|name| name == "still_path"),
            "升级后应补上 still_path：{after:?}"
        );

        let version: i64 = sqlx::query_scalar("PRAGMA user_version")
            .fetch_one(&db.pool)
            .await
            .unwrap();
        assert_eq!(version, MIGRATIONS.len() as i64);

        db.pool.close().await;
        cleanup(&path);
    }

    /// 迁移 23：只重置回退到 TMDB 的动画条目（含动画子作品），
    /// 真人版与普通电影不动。
    #[tokio::test]
    async fn migration_23_resets_only_anime_tmdb_fallback() {
        let path = temp_path("m23");
        let db = Database::init(path.to_str().unwrap()).await.unwrap();
        let lib: i64 = sqlx::query_scalar(
            "INSERT INTO libraries (name,storage_type,path,scrape,created_at) VALUES ('t','webdav','/x',1,0) RETURNING id")
            .fetch_one(&db.pool).await.unwrap();
        let anime: i64 = sqlx::query_scalar(
            "INSERT INTO media_items (library_id,media_type,title,rating,rating_source,rating_status,credits_status,bangumi_id)
             VALUES (?1,'anime','动画',7.0,'tmdb','ok','ok',NULL) RETURNING id")
            .bind(lib).fetch_one(&db.pool).await.unwrap();
        let subwork: i64 = sqlx::query_scalar(
            "INSERT INTO media_items (library_id,parent_id,media_type,title,animation,rating,rating_source,rating_status,credits_status,bangumi_id)
             VALUES (?1,?2,'movie','回退的剧场版',1,7.8,'tmdb','ok','ok',NULL) RETURNING id")
            .bind(lib).bind(anime).fetch_one(&db.pool).await.unwrap();
        let live_action: i64 = sqlx::query_scalar(
            "INSERT INTO media_items (library_id,parent_id,media_type,title,animation,rating,rating_source,rating_status,credits_status,bangumi_id)
             VALUES (?1,?2,'movie','真人版',0,7.0,'tmdb','ok','ok',NULL) RETURNING id")
            .bind(lib).bind(anime).fetch_one(&db.pool).await.unwrap();
        let resolved: i64 = sqlx::query_scalar(
            "INSERT INTO media_items (library_id,parent_id,media_type,title,animation,rating,rating_source,rating_status,credits_status,bangumi_id)
             VALUES (?1,?2,'movie','已匹配的剧场版',1,7.5,'bangumi','ok','ok',75521) RETURNING id")
            .bind(lib).bind(anime).fetch_one(&db.pool).await.unwrap();

        sqlx::query(MIGRATIONS[22]).execute(&db.pool).await.unwrap();

        for id in [anime, subwork] {
            let row: (Option<f64>, Option<String>, Option<String>, Option<String>) = sqlx::query_as(
                "SELECT rating, rating_source, rating_status, credits_status FROM media_items WHERE id = ?1")
                .bind(id).fetch_one(&db.pool).await.unwrap();
            assert_eq!(row, (None, None, None, None), "动画条目 id={id} 应被重置");
        }
        for id in [live_action, resolved] {
            let (rating, source): (Option<f64>, Option<String>) = sqlx::query_as(
                "SELECT rating, rating_source FROM media_items WHERE id = ?1")
                .bind(id).fetch_one(&db.pool).await.unwrap();
            assert!(rating.is_some() && source.is_some(), "条目 id={id} 不应被重置");
        }

        db.pool.close().await;
        cleanup(&path);
    }

    /// 临时预览数据，供 UI 视觉检查使用：
    /// `cargo test seed_preview_db -- --ignored`
    /// 启动时通过 `MONA_DB_PATH=%TEMP%\mona-preview\mona.db` 指向该库。
    #[tokio::test]
    #[ignore = "临时：生成 UI 预览数据库"]
    async fn seed_preview_db() {
        use crate::models::MediaType;

        let dir = std::env::temp_dir().join("mona-preview");
        std::fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("mona.db");
        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{suffix}", db_path.display()));
        }
        let db = Database::init(db_path.to_str().unwrap()).await.unwrap();

        let samples = std::env::temp_dir().join("mona-scan-test");
        let poster = samples.join("clips").join("demo1.jpg");
        let poster = poster.to_string_lossy().into_owned();
        let library_id = crate::repository::libraries::create_local(
            &db.pool,
            "演示媒体库",
            &samples.to_string_lossy(),
        )
        .await
        .unwrap();

        let entries: &[(MediaType, &str, Option<i64>, Option<f64>, bool)] = &[
            (MediaType::Movie, "示例电影 一", Some(2021), Some(8.6), true),
            (MediaType::Movie, "示例电影 二", Some(2019), Some(7.8), true),
            (MediaType::Movie, "示例电影 三", Some(2023), None, false),
            (MediaType::Movie, "示例电影 四", Some(2016), Some(6.9), true),
            (MediaType::Movie, "示例电影 五", Some(2014), Some(7.1), true),
            (MediaType::Movie, "示例电影 六", Some(2012), Some(8.0), false),
            (MediaType::Series, "示例剧集 一", Some(2020), Some(9.1), true),
            (MediaType::Series, "示例剧集 二", Some(2018), Some(8.2), true),
            (MediaType::Anime, "示例动画 一", Some(2022), Some(9.2), true),
            (MediaType::Anime, "示例动画 二", Some(2021), Some(7.5), false),
            (MediaType::Variety, "示例综艺 一", Some(2024), Some(6.8), true),
            (MediaType::Concert, "示例演唱会 一", Some(2023), None, true),
            (MediaType::Documentary, "示例纪录片 一", Some(2017), Some(8.9), true),
            (MediaType::Video, "示例本地视频 一", None, None, true),
            (MediaType::Video, "示例本地视频 二", None, None, false),
        ];

        // 「其他」分类补足条目，便于验证海报墙滚动与返回定位。
        let mut many: Vec<(MediaType, String, Option<i64>, Option<f64>, bool)> = Vec::new();
        for index in 0..45 {
            many.push((
                MediaType::Video,
                format!("示例本地视频 {index:02}"),
                None,
                if index % 3 == 0 { Some(7.0) } else { None },
                index % 4 != 0,
            ));
        }

        let mut entries: Vec<(MediaType, String, Option<i64>, Option<f64>, bool)> = entries
            .iter()
            .map(|(media_type, title, year, rating, poster)| {
                (*media_type, (*title).to_owned(), *year, *rating, *poster)
            })
            .collect();
        entries.retain(|(media_type, ..)| *media_type != MediaType::Video);
        entries.extend(many);

        for (index, (media_type, title, year, rating, with_poster)) in
            entries.iter().enumerate()
        {
            let file_path = samples.join(format!("{title}.mp4"));
            let file_id: i64 = sqlx::query_scalar(
                r#"
                INSERT INTO files
                    (library_id, path, storage_type, size, duration, resolution, format, mtime, width, height)
                VALUES (?1, ?2, 'local', ?3, ?4, '1920x1080', 'mp4', ?5, 1920, 1080)
                RETURNING id
                "#,
            )
            .bind(library_id)
            .bind(file_path.to_string_lossy().into_owned())
            .bind(133_640_192_i64)
            .bind(5760_i64 + index as i64 * 120)
            .bind(1_700_000_000_i64 + index as i64)
            .fetch_one(&db.pool)
            .await
            .unwrap();

            sqlx::query(
                r#"
                INSERT INTO media_items
                    (library_id, parent_id, file_id, media_type, title, year, overview, poster_path, rating)
                VALUES (?1, NULL, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                "#,
            )
            .bind(library_id)
            .bind(file_id)
            .bind(*media_type)
            .bind(title)
            .bind(*year)
            .bind(Some(
                "这是一段用于预览详情页布局的示例简介。接入搜刮后，这里会显示真实的剧情简介、演员等更多信息。",
            ))
            .bind(if *with_poster {
                Some(poster.as_str())
            } else {
                None
            })
            .bind(*rating)
            .execute(&db.pool)
            .await
            .unwrap();
        }

        db.pool.close().await;
    }
}
