use gpui_kit::{px, AppContext, Context, Entity, Pixels, Window};
use sqlx::SqlitePool;
use tokio::runtime::Handle as TokioHandle;

use crate::player::Player;

/// 全局播放器选择：所有详情页共享，切换后写回设置表。
pub struct PlayerState {
    player: Player,
}

impl PlayerState {
    pub fn new(player: Player) -> Self {
        Self { player }
    }

    pub fn player(&self) -> Player {
        self.player
    }

    pub fn set(&mut self, player: Player, cx: &mut Context<Self>) {
        self.player = player;
        cx.notify();
    }
}

/// gpui-component Sidebar 的默认展开宽度。
pub const SIDEBAR_WIDTH: f32 = 255.0;
/// 页面内容左右留白。
pub const PAGE_MARGIN: f32 = 32.0;

/// 页面可用宽度（窗口减去左侧边栏）。
pub fn page_area(window: &Window) -> Pixels {
    let width = window.viewport_size().width - px(SIDEBAR_WIDTH);
    if width < px(400.0) {
        px(400.0)
    } else {
        width
    }
}

/// 去掉左右留白后的内容宽度。
pub fn page_inner(window: &Window) -> Pixels {
    page_area(window) - px(PAGE_MARGIN * 2.0)
}

/// 全局搜索关键词：侧边栏搜索框写入，搜索页观察它加载结果。
pub struct SearchQuery {
    text: String,
}

impl SearchQuery {
    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn set(&mut self, text: impl Into<String>, cx: &mut Context<Self>) {
        let text = text.into();
        if self.text == text {
            return;
        }
        self.text = text;
        cx.notify();
    }
}

/// 媒体库数据版本。
///
/// 扫描 / 增删媒体库后递增，首页与分类页观察它来自动重新加载，
/// 避免用户扫完还得手动切页面才看到新内容。
pub struct DataRevision {
    version: u64,
}

impl DataRevision {
    pub fn new() -> Self {
        Self { version: 0 }
    }

    pub fn version(&self) -> u64 {
        self.version
    }

    /// 标记数据已变化，通知所有观察者。
    pub fn bump(&mut self, cx: &mut Context<Self>) {
        self.version = self.version.wrapping_add(1);
        cx.notify();
    }
}

impl Default for DataRevision {
    fn default() -> Self {
        Self::new()
    }
}

/// 各页面共享的运行期依赖，克隆成本很低。
#[derive(Clone)]
pub struct AppState {
    pub pool: SqlitePool,
    pub rt: TokioHandle,
    pub revision: Entity<DataRevision>,
    pub player: Entity<PlayerState>,
    pub search: Entity<SearchQuery>,
}

impl AppState {
    pub fn new(
        cx: &mut impl AppContext,
        pool: SqlitePool,
        rt: TokioHandle,
        player: Player,
    ) -> Self {
        Self {
            pool,
            rt,
            revision: cx.new(|_| DataRevision::new()),
            player: cx.new(|_| PlayerState::new(player)),
            search: cx.new(|_| SearchQuery { text: String::new() }),
        }
    }

    /// 广播一次数据变更。
    pub fn invalidate(&self, cx: &mut impl AppContext) {
        self.revision.update(cx, |revision, cx| revision.bump(cx));
    }
}
