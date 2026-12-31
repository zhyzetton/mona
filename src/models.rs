use sqlx::FromRow;

/// files 表：一个物理文件的索引信息。
#[allow(dead_code)]
#[derive(Default, FromRow)]
pub struct File {
    pub id: i64,
    pub library_id: i64,
    pub path: String,
    pub storage_type: StorageType,
    pub size: i64,
    /// 秒
    pub duration: Option<i64>,
    /// "1920x1080"
    pub resolution: Option<String>,
    /// 小写扩展名，如 "mp4"
    pub format: String,
    /// unix 秒，用于增量扫描
    pub mtime: Option<i64>,
    pub width: Option<i64>,
    pub height: Option<i64>,
}

/// media_items 表：统一媒体条目，parent_id 组成树状结构。
#[allow(dead_code)]
#[derive(Default, FromRow, Clone)]
pub struct MediaItem {
    pub id: i64,
    pub parent_id: Option<i64>,
    pub file_id: Option<i64>,
    pub library_id: i64,
    pub media_type: MediaType,
    pub title: String,
    pub original_title: Option<String>,
    pub year: Option<i64>,
    pub overview: Option<String>,
    pub poster_path: Option<String>,
    pub poster_thumb_path: Option<String>,
    pub backdrop_path: Option<String>,
    pub rating: Option<f64>,
    pub season_number: Option<i64>,
    pub episode_number: Option<i64>,
}

#[allow(dead_code)]
#[derive(Default, FromRow, Clone)]
pub struct Library {
    pub id: i64,
    pub name: String,
    pub storage_type: StorageType,
    pub path: String,
    pub webdav_username: Option<String>,
    pub webdav_password: Option<String>,
    pub scrape: bool,
    pub created_at: i64,
    /// 媒体库的内容类型（电影/剧集/动画…），决定 TMDB 搜刮走哪个接口。
    pub media_type: Option<MediaType>,
    /// 隐藏的库不参与首页/分类页展示（隐私内容），但仍可扫描与管理。
    pub hidden: bool,
    /// 元数据主源（tmdb / bangumi）；每集截图始终从 TMDB 获取。
    pub metadata_source: MetadataSource,
}

impl Library {
    /// 有效的内容类型：未显式设置时按路径推断。
    ///
    /// 兜底值取决于存储类型：本地库默认是「本地」（私人视频、剪辑），
    /// 网盘库默认是「其他」。若本地库也回退到「其他」，扫描结果就永远
    /// 进不了「本地」页面（历史 bug）。
    pub fn effective_media_type(&self) -> MediaType {
        self.media_type
            .or_else(|| MediaType::infer_from_path(&self.path))
            .unwrap_or(match self.storage_type {
                StorageType::Local => MediaType::Local,
                StorageType::WebDav => MediaType::Video,
            })
    }
}

impl MediaType {
    /// 从媒体库路径/名称推断内容类型，用于自动决定搜刮接口。
    ///
    /// 你的网盘是「/QuarkDrive/电影」「/QuarkDrive/剧集」这种结构，
    /// 因此按路径里的关键字匹配即可。
    pub fn infer_from_path(path: &str) -> Option<MediaType> {
        let lower = path.to_lowercase();
        let rules: &[(&[&str], MediaType)] = &[
            (&["电影", "movie", "movies", "影片"], MediaType::Movie),
            (&["剧集", "电视剧", "tv", "series", "shows"], MediaType::Series),
            (&["动画", "动漫", "anime", "番剧"], MediaType::Anime),
            (&["综艺", "variety"], MediaType::Variety),
            (&["纪录片", "documentary"], MediaType::Documentary),
            (&["演唱会", "concert", "live"], MediaType::Concert),
        ];
        for (keywords, media_type) in rules {
            if keywords.iter().any(|keyword| lower.contains(keyword)) {
                return Some(*media_type);
            }
        }
        None
    }
}

/// 一个 WebDAV「源」：服务器地址 + 凭据，作为添加媒体库的浏览起点。
///
/// 与 `Library` 的区别：源是登记簿（可以有很多子目录），
/// 媒体库是从源里挑出来的某一个目录。
#[allow(dead_code)]
#[derive(Default, FromRow, Clone, Debug)]
pub struct WebDavSource {
    pub id: i64,
    pub name: String,
    /// 源根地址，如 `http://127.0.0.1:5244/dav/QuarkDrive`。
    pub url: String,
    pub username: Option<String>,
    pub password: Option<String>,
    pub created_at: i64,
}

/// Library 页网格展示用的行（media_items ⋈ files）。
#[allow(dead_code)]
#[derive(Default, FromRow, Clone, Debug)]
pub struct VideoRow {
    pub media_item_id: i64,
    pub title: String,
    pub poster_path: Option<String>,
    pub file_path: String,
    pub duration: Option<i64>,
    pub width: Option<i64>,
    pub height: Option<i64>,
    pub size: i64,
    pub format: String,
    pub mtime: Option<i64>,
}

/// 海报墙展示用的行（media_items ⋈ files）。
///
/// 不含评分：评分在详情页按需拉取，海报墙不再展示。
#[allow(dead_code)]
#[derive(Default, FromRow, Clone)]
pub struct PosterItem {
    pub id: i64,
    pub title: String,
    pub poster_path: Option<String>,
    pub poster_thumb_path: Option<String>,
    pub year: Option<i64>,
    pub media_type: MediaType,
    /// 已拉取并缓存的评分（未进过详情页时为空）。
    pub rating: Option<f64>,
    pub duration: Option<i64>,
    pub width: Option<i64>,
    pub height: Option<i64>,
    pub mtime: Option<i64>,
}

/// 首页 / 最近观看页展示的一条观看记录。
#[allow(dead_code)]
#[derive(Default, FromRow, Clone, Debug)]
pub struct RecentWatchedRow {
    /// 点击后进入的详情页 id（剧集为作品根，电影为自身）。
    pub media_item_id: i64,
    pub title: String,
    /// 本地缩略图路径（分集截图 / 背景图 / 海报）。
    pub image_path: Option<String>,
    pub last_watched_at: Option<i64>,
}

/// 详情页展示用的行。
#[allow(dead_code)]
#[derive(Default, FromRow, Clone)]
pub struct MediaDetail {
    pub id: i64,
    pub title: String,
    pub original_title: Option<String>,
    pub year: Option<i64>,
    pub overview: Option<String>,
    pub poster_path: Option<String>,
    /// 横向背景图（TMDB backdrop）。详情页 hero 优先用它，没有才退回海报。
    pub backdrop_path: Option<String>,
    pub rating: Option<f64>,
    /// 评分来源：`tmdb` / `bangumi`；NULL 表示还没拉过评分。
    pub rating_source: Option<String>,
    /// 评分拉取状态（对应 `rating_status`）。
    pub rating_status: Option<String>,
    /// 演职员抓取状态（对应 `credits_status`）：根条目与剧场版子项用它决定是否现抓。
    pub credits_status: Option<String>,
    /// TMDB 条目 id 与类型（movie/tv），详情页按需抓演员表时用。
    pub tmdb_id: Option<i64>,
    pub tmdb_kind: Option<String>,
    /// Bangumi 条目 id（动画），评分与声优表共用，缓存后不重复搜索。
    pub bangumi_id: Option<i64>,
    /// 所属作品 id（季行指向剧集根，动画的剧场版子项指向动画根）。
    pub parent_id: Option<i64>,
    /// 父条目的类型（动画库里的剧场版父节点是 anime）。
    pub parent_media_type: Option<MediaType>,
    /// 该条目自身是否是动画（TMDB 类型含 Animation）；旧数据可能为 NULL。
    pub animation: Option<bool>,
    /// 季号（仅季行有值），详情页同步整季演职员/评分时用。
    pub season_number: Option<i64>,
    /// 季行的季名（TMDB 的季名，如「中二病也要谈恋爱！恋」），未同步时为 NULL。
    pub season_name: Option<String>,
    /// 季行是否已同步过季详情（元数据、图片、评分、演职员）。
    pub season_synced: i64,
    pub media_type: MediaType,
    pub file_path: Option<String>,
    pub size: Option<i64>,
    pub duration: Option<i64>,
    pub width: Option<i64>,
    pub height: Option<i64>,
    pub format: Option<String>,
    /// 同目录匹配到的外挂字幕路径（可能为空）。
    pub subtitle_path: Option<String>,
    /// 所属媒体库的存储类型与凭据，播放时用来换取直链。
    pub storage_type: StorageType,
    pub webdav_username: Option<String>,
    pub webdav_password: Option<String>,
    /// 该条目入库时的元数据主源；旧数据为 None 时按是否动画推断。
    pub metadata_source: Option<MetadataSource>,
}

/// 侧边栏 / 首页展示的分类（不含 season、episode 这类内部层级）。
pub const CATEGORIES: [MediaType; 7] = [
    MediaType::Movie,
    MediaType::Series,
    MediaType::Anime,
    MediaType::Variety,
    MediaType::Concert,
    MediaType::Documentary,
    MediaType::Video,
];

impl MediaType {
    pub fn category_label(self) -> Option<&'static str> {
        match self {
            MediaType::Video => Some("其他"),
            MediaType::Local => Some("本地"),
            MediaType::Movie => Some("电影"),
            MediaType::Anime => Some("动画"),
            MediaType::Series => Some("剧集"),
            MediaType::Variety => Some("综艺"),
            MediaType::Documentary => Some("纪录片"),
            MediaType::Concert => Some("演唱会"),
            MediaType::Season | MediaType::Episode => None,
        }
    }
}

#[derive(Default, Clone, Copy, PartialEq, Eq, Debug, sqlx::Type)]
#[sqlx(type_name = "TEXT", rename_all = "lowercase")]
pub enum StorageType {
    #[default]
    Local,
    WebDav,
}

/// 资源库的元数据主源。每集截图不在此配置内，固定从 TMDB 拉取。
#[derive(Default, Clone, Copy, PartialEq, Eq, Debug, sqlx::Type)]
#[sqlx(type_name = "TEXT", rename_all = "lowercase")]
pub enum MetadataSource {
    #[default]
    Tmdb,
    Bangumi,
}

impl MetadataSource {
    pub fn as_str(self) -> &'static str {
        match self {
            MetadataSource::Tmdb => "tmdb",
            MetadataSource::Bangumi => "bangumi",
        }
    }
}

#[allow(dead_code)]
#[derive(Default, Clone, Copy, PartialEq, Eq, Hash, Debug, sqlx::Type)]
#[sqlx(type_name = "TEXT", rename_all = "lowercase")]
pub enum MediaType {
    /// 搜刮不到的条目（网盘/本地都可能）：展示为「其他」。
    #[default]
    Video,
    /// 本地视频库：私人视频、剪辑等，不参与搜刮，展示为「本地」。
    Local,
    Movie,
    Anime,
    Series,
    Variety,
    Documentary,
    Concert,
    Season,
    Episode,
}
