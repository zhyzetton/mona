use std::borrow::Cow;
use gpui_kit::{
    application, init, open_window, point, px, size, AppContext, AssetSource,
    Bounds, SharedString, WindowBounds, WindowOptions,
};
use gpui_kit::assets::AllAssets;
use gpui_kit::component::Root;
use crate::db::Database;

mod views;
mod models;
mod app;
mod db;
mod nav;
mod player;
mod repository;
mod scan;
mod scrape;
mod state;
mod storage;

/// 使用完整的 Lucide 图标集（默认包只有 106 个图标，缺少 Film/Clock/Tv 等）。
struct AppAssets;

impl AssetSource for AppAssets {
    fn load(&self, path: &str) -> gpui_kit::Result<Option<Cow<'static, [u8]>>> {
        AllAssets.load(path)
    }

    fn list(&self, path: &str) -> gpui_kit::Result<Vec<SharedString>> {
        AllAssets.list(path)
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {

    let tokio_runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    let db = tokio_runtime.block_on(Database::open_default())?;
    eprintln!("数据库: {}", db.path.display());
    let pool_handle = db.pool.clone();
    let rt_handle = tokio_runtime.handle().clone();
    scan::spawn_thumbnail_backfill(pool_handle.clone(), rt_handle.clone());

    application().with_assets(AppAssets).run(|cx| {
        init(cx);

        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds {
                origin: point(px(100.0), px(100.0)), // 初始弹出位置
                size: size(px(1200.0), px(800.0)),   // 初始宽高
            })),
            ..WindowOptions::default()
        };

        open_window(options, cx, |window, cx| {
            let app = cx.new(|cx| app::MonaApp::new(cx, pool_handle, rt_handle));
            // 通知条、对话框等窗口级覆盖层由 Root 提供，必须包在应用最外层。
            cx.new(|cx| Root::new(app, window, cx))
        })
            .expect("Failed to open window");
    });
    Ok(())
}