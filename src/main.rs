#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::borrow::Cow;
use gpui_kit::{
    application, init, open_window, point, px, size, AppContext, AssetSource,
    Bounds, SharedString, TitlebarOptions, WindowBounds, WindowOptions,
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
mod theme;

/// 使用完整的 Lucide 图标集（默认包只有 106 个图标，缺少 Film/Clock/Tv 等），
/// 并把项目自带图片内嵌进二进制，发布后不依赖源码目录里的 assets/。
struct AppAssets;

impl AssetSource for AppAssets {
    fn load(&self, path: &str) -> gpui_kit::Result<Option<Cow<'static, [u8]>>> {
        let embedded: Option<&'static [u8]> = match path {
            "assets/icon.png" => Some(include_bytes!("../assets/icon.png")),
            "assets/logo.png" => Some(include_bytes!("../assets/logo.png")),
            "assets/folder_icon.png" => Some(include_bytes!("../assets/folder_icon.png")),
            "assets/hard_drive_icon.png" => Some(include_bytes!("../assets/hard_drive_icon.png")),
            "assets/webdav_cloud_icon.png" => Some(include_bytes!("../assets/webdav_cloud_icon.png")),
            "assets/player_iina.webp" => Some(include_bytes!("../assets/player_iina.webp")),
            "assets/player_potplayer.webp" => Some(include_bytes!("../assets/player_potplayer.webp")),
            "assets/player_vlc.webp" => Some(include_bytes!("../assets/player_vlc.webp")),
            "assets/brand/tmdb-icon.png" => Some(include_bytes!("../assets/brand/tmdb-icon.png")),
            "assets/brand/bangumi-icon.png" => {
                Some(include_bytes!("../assets/brand/bangumi-icon.png"))
            }
            "assets/icons/bookmark.png" => Some(include_bytes!("../assets/icons/bookmark.png")),
            "assets/icons/cloud-drive.png" => {
                Some(include_bytes!("../assets/icons/cloud-drive.png"))
            }
            "assets/icons/favorites.png" => Some(include_bytes!("../assets/icons/favorites.png")),
            "assets/icons/folder.png" => Some(include_bytes!("../assets/icons/folder.png")),
            "assets/icons/history.png" => Some(include_bytes!("../assets/icons/history.png")),
            "assets/icons/local-drive.png" => {
                Some(include_bytes!("../assets/icons/local-drive.png"))
            }
            "assets/icons/nas.png" => Some(include_bytes!("../assets/icons/nas.png")),
            "assets/icons/network-server.png" => {
                Some(include_bytes!("../assets/icons/network-server.png"))
            }
            "assets/icons/trash.png" => Some(include_bytes!("../assets/icons/trash.png")),
            _ => None,
        };
        if let Some(data) = embedded {
            return Ok(Some(Cow::Borrowed(data)));
        }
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
    let saved_player = tokio_runtime
        .block_on(repository::settings::get(
            &pool_handle,
            repository::settings::PLAYER,
        ))
        .ok()
        .flatten()
        .map(|value| player::Player::from_key(&value))
        .unwrap_or_default();
    scan::spawn_thumbnail_backfill(pool_handle.clone(), rt_handle.clone());

    application().with_assets(AppAssets).run(move |cx| {
        init(cx);
        theme::apply(cx);

        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds {
                origin: point(px(100.0), px(100.0)), // 初始弹出位置
                size: size(px(1200.0), px(800.0)),   // 初始宽高
            })),
            // 隐藏系统标题栏文字并让内容延伸到标题栏下方，由应用自绘顶部标题栏。
            // macOS 仍保留左上角原生红黄绿按钮（叠加在透明标题栏上），位置垂直居中到 48px 标题栏。
            titlebar: Some(TitlebarOptions {
                title: Some(SharedString::from("Mona")),
                appears_transparent: true,
                traffic_light_position: if cfg!(target_os = "macos") {
                    Some(point(px(16.0), px(16.0)))
                } else {
                    None
                },
                ..TitlebarOptions::default()
            }),
            // 标题栏拖动由应用自己处理（macOS 上通过 Window::start_window_move 启动）。
            app_owns_titlebar_drag: true,
            ..WindowOptions::default()
        };

        open_window(options, cx, |window, cx| {
            let app = cx.new(|cx| {
                app::MonaApp::new(cx, pool_handle, rt_handle, saved_player)
            });
            // 通知条、对话框等窗口级覆盖层由 Root 提供，必须包在应用最外层。
            cx.new(|cx| Root::new(app, window, cx))
        })
            .expect("Failed to open window");
    });
    Ok(())
}