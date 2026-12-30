use gpui_kit::{px, AppContext, Context, Entity, Pixels, Window};
use sqlx::SqlitePool;
use tokio::runtime::Handle as TokioHandle;

use crate::player::Player;
use crate::theme::{self, nav};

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

/// 页面可用宽度（窗口减去左侧导航；导航栏形态下只占 rail 宽度）。
pub fn page_area(window: &Window, rail: bool) -> Pixels {
    let sidebar = if rail {
        nav::RAIL_WIDTH
    } else {
        nav::DRAWER_WIDTH
    };
    let width = window.viewport_size().width - px(sidebar);
    if width < px(400.0) {
        px(400.0)
    } else {
        width
    }
}

/// 去掉左右留白后的内容宽度。
pub fn page_inner(window: &Window, rail: bool) -> Pixels {
    page_area(window, rail) - px(nav::PAGE_MARGIN * 2.0)
}

/// 导航形态：展开的抽屉（默认）还是收起的导航栏（rail）。标题栏菜单按钮切换。
pub struct NavState {
    rail: bool,
}

impl NavState {
    pub fn new() -> Self {
        Self { rail: false }
    }

    pub fn rail(&self) -> bool {
        self.rail
    }

    pub fn toggle(&mut self, cx: &mut Context<Self>) {
        self.rail = !self.rail;
        cx.notify();
    }
}

impl Default for NavState {
    fn default() -> Self {
        Self::new()
    }
}

/// 外观设置：明暗模式与种子色。应用外壳观察它来重新应用主题。
pub struct Appearance {
    mode: theme::Mode,
    seed: u32,
}

impl Appearance {
    pub fn new(mode: theme::Mode, seed: u32) -> Self {
        Self { mode, seed }
    }

    pub fn mode(&self) -> theme::Mode {
        self.mode
    }

    pub fn seed(&self) -> u32 {
        self.seed
    }

    pub fn set_mode(&mut self, mode: theme::Mode, cx: &mut Context<Self>) {
        if self.mode != mode {
            self.mode = mode;
            cx.notify();
        }
    }

    pub fn set_seed(&mut self, seed: u32, cx: &mut Context<Self>) {
        if self.seed != seed {
            self.seed = seed;
            cx.notify();
        }
    }
}

/// 全局搜索关键词：标题栏搜索框写入，搜索页观察它加载结果。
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
    pub nav: Entity<NavState>,
    pub appearance: Entity<Appearance>,
}

impl AppState {
    pub fn new(
        cx: &mut impl AppContext,
        pool: SqlitePool,
        rt: TokioHandle,
        player: Player,
        appearance: (theme::Mode, u32),
    ) -> Self {
        Self {
            pool,
            rt,
            revision: cx.new(|_| DataRevision::new()),
            player: cx.new(|_| PlayerState::new(player)),
            search: cx.new(|_| SearchQuery { text: String::new() }),
            nav: cx.new(|_| NavState::new()),
            appearance: cx.new(|_| Appearance::new(appearance.0, appearance.1)),
        }
    }

    /// 广播一次数据变更。
    pub fn invalidate(&self, cx: &mut impl AppContext) {
        self.revision.update(cx, |revision, cx| revision.bump(cx));
    }
}
