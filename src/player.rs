//! 用外部播放器打开视频。
//!
//! 本地文件交给系统默认程序；WebDAV 文件需要先换成一个可直接流式读取的 URL，
//! 再交给播放器。指定播放器时沿用 AList 的 URL scheme 约定
//! （`potplayer://`、`vlc://`、`iina://weblink?url=`），
//! Windows 上能定位到已安装的可执行文件时直接调用它。

use std::path::PathBuf;

use crate::models::{Library, StorageType};

/// PotPlayer 的候选安装路径（Windows）。
const POTPLAYER_CANDIDATES: &[&str] = &[
    r"C:\Program Files\DAUM\PotPlayer\PotPlayerMini64.exe",
    r"C:\Program Files\DAUM\PotPlayer\PotPlayerMini.exe",
    r"C:\Program Files (x86)\DAUM\PotPlayer\PotPlayerMini64.exe",
    r"C:\Program Files (x86)\DAUM\PotPlayer\PotPlayerMini.exe",
];

/// VLC 的候选安装路径（Windows）。
const VLC_CANDIDATES: &[&str] = &[
    r"C:\Program Files\VideoLAN\VLC\vlc.exe",
    r"C:\Program Files (x86)\VideoLAN\VLC\vlc.exe",
];

/// 可选的播放器。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Player {
    /// 系统默认关联程序。
    #[default]
    System,
    Iina,
    PotPlayer,
    Vlc,
}

impl Player {
    pub const ALL: [Player; 4] = [Player::System, Player::Iina, Player::PotPlayer, Player::Vlc];

    pub fn label(self) -> &'static str {
        match self {
            Player::System => "系统默认播放器",
            Player::Iina => "IINA",
            Player::PotPlayer => "PotPlayer",
            Player::Vlc => "VLC",
        }
    }

    /// 内嵌图标资源；系统默认播放器没有图标。
    pub fn icon(self) -> Option<&'static str> {
        match self {
            Player::System => None,
            Player::Iina => Some("assets/player_iina.webp"),
            Player::PotPlayer => Some("assets/player_potplayer.webp"),
            Player::Vlc => Some("assets/player_vlc.webp"),
        }
    }

    /// 持久化到设置表用的键。
    pub fn key(self) -> &'static str {
        match self {
            Player::System => "system",
            Player::Iina => "iina",
            Player::PotPlayer => "potplayer",
            Player::Vlc => "vlc",
        }
    }

    pub fn from_key(value: &str) -> Self {
        match value {
            "iina" => Player::Iina,
            "potplayer" => Player::PotPlayer,
            "vlc" => Player::Vlc,
            _ => Player::System,
        }
    }

    /// 用该播放器打开路径或 URL；`subtitle` 是本地字幕文件（可选）。
    fn launch(self, target: &str, subtitle: Option<&str>) -> std::io::Result<()> {
        match self {
            Player::System if is_remote(target) => {
                // 远程地址交给系统会落到浏览器（变成下载），改用已安装的播放器。
                match find_player().or_else(|| find_exe(VLC_CANDIDATES)) {
                    Some(exe) if is_potplayer(&exe) => {
                        spawn_with_subtitle(&exe, target, subtitle, "/sub=")
                    }
                    Some(exe) => spawn_with_subtitle(&exe, target, subtitle, "--sub-file="),
                    None => Err(std::io::Error::other(
                        "远程视频需要先在播放按钮旁选择播放器",
                    )),
                }
            }
            Player::System => {
                // 本地文件：同名字幕播放器会自己加载；名字不同时系统默认打开
                // 无法可靠传参，就把字幕复制一份成同名文件放到旁边（缓存目录不行，
                // 播放器只认视频同目录）。
                if let Some(subtitle) = subtitle {
                    return open_local_with_subtitle(target, subtitle);
                }
                open_with_system(target)
            }
            Player::Iina => {
                if let Some(subtitle) = subtitle {
                    if let Some(exe) = find_exe(&["/Applications/IINA.app/Contents/MacOS/iina-cli"]) {
                        return spawn_with_subtitle(&exe, target, Some(subtitle), "--sub-file=");
                    }
                }
                open_with_system(&format!("iina://weblink?url={}", percent_encode(target)))
            }
            Player::PotPlayer => match find_player() {
                Some(exe) => spawn_with_subtitle(&exe, target, subtitle, "/sub="),
                None => open_with_system(&format!("potplayer://{target}")),
            },
            Player::Vlc => match find_exe(VLC_CANDIDATES) {
                Some(exe) => spawn_with_subtitle(&exe, target, subtitle, "--sub-file="),
                None => open_with_system(&format!("vlc://{target}")),
            },
        }
    }
}

/// 目标是否是远程地址（WebDAV 换出来的直链）。
fn is_remote(target: &str) -> bool {
    target.starts_with("http://") || target.starts_with("https://")
}

/// 查找 PotPlayer，`MONA_PLAYER` 可覆盖路径。
pub fn find_player() -> Option<PathBuf> {
    if let Some(configured) = std::env::var_os("MONA_PLAYER").map(PathBuf::from) {
        if configured.is_file() {
            return Some(configured);
        }
    }
    find_exe(POTPLAYER_CANDIDATES)
}

fn find_exe(candidates: &[&str]) -> Option<PathBuf> {
    candidates
        .iter()
        .map(PathBuf::from)
        .find(|path| path.is_file())
}

/// 是否为 PotPlayer（用它专用的 `/sub=` 参数，其他播放器用 `--sub-file=`）。
fn is_potplayer(exe: &std::path::Path) -> bool {
    exe.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.to_lowercase().contains("potplayer"))
}

/// 带外挂字幕启动播放器。
///
/// PotPlayer 用 `/sub=<字幕文件>`，VLC / IINA 用 `--sub-file=<字幕文件>`。
/// 字幕参数放在视频后面，兼容「URL scheme 型」和普通命令行型播放器。
fn spawn_with_subtitle(
    exe: &std::path::Path,
    target: &str,
    subtitle: Option<&str>,
    flag: &str,
) -> std::io::Result<()> {
    let mut command = std::process::Command::new(exe);
    command.arg(target);
    if let Some(subtitle) = subtitle.filter(|path| !path.is_empty()) {
        command.arg(format!("{flag}{subtitle}"));
    }
    command.spawn().map(|_| ())
}

/// 本地文件 + 字幕但名字不同：播放器靠同名字幕自动加载。
///
/// 把字幕复制成「视频文件名.xxx.字幕扩展名」后，再用系统默认程序打开视频。
/// 不修改用户原文件，只在同目录留下一个同名副本（已存在则不覆盖）。
fn open_local_with_subtitle(target: &str, subtitle: &str) -> std::io::Result<()> {
    let exe_name = target.rsplit(['/', '\\']).next().unwrap_or(target);
    let stem = crate::scan::formats::file_stem(exe_name).unwrap_or(exe_name);
    let ext = subtitle.rsplit('.').next().unwrap_or("ass");
    let dir = target
        .rsplit_once(['/', '\\'])
        .map(|(dir, _)| dir)
        .unwrap_or("");
    let sibling = if dir.is_empty() {
        format!("{stem}.{ext}")
    } else {
        format!("{dir}/{stem}.{ext}")
    };
    if !std::path::Path::new(&sibling).exists() {
        let _ = std::fs::copy(subtitle, &sibling);
    }
    open_with_system(target)
}

fn open_with_system(target: &str) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        // `cmd /C start "" <target>` 能正确处理带空格的路径和 URL。
        std::process::Command::new("cmd")
            .args(["/C", "start", "", target])
            .spawn()
            .map(|_| ())
    }
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open")
            .arg(target)
            .spawn()
            .map(|_| ())
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        std::process::Command::new("xdg-open")
            .arg(target)
            .spawn()
            .map(|_| ())
    }
}

/// 一次播放请求。
pub struct PlayRequest {
    /// 本地绝对路径，或 WebDAV 上文件的完整 URL。
    pub path: String,
    /// 同目录匹配到的外挂字幕路径（与 `path` 同源的本地路径或 WebDAV URL）。
    pub subtitle_path: Option<String>,
    pub storage_type: StorageType,
    pub webdav_username: Option<String>,
    pub webdav_password: Option<String>,
}

/// 解析出可播放的目标并拉起指定播放器。
///
/// - 本地文件：直接把路径交给播放器；外挂字幕原样传给它；
/// - WebDAV（AList）：调用 `fs/get` 换带签名的直链，字幕下载到本地缓存后传给播放器
///   （播放器只认本地字幕文件，无法读取带签名的远端地址）。
pub async fn resolve_and_play(request: PlayRequest, player: Player) -> Result<(), String> {
    let target = match request.storage_type {
        StorageType::Local => request.path.clone(),
        StorageType::WebDav => match alist_parts(&request.path) {
            Some((base, remote)) => {
                alist_raw_url(
                    &base,
                    &remote,
                    request.webdav_username.as_deref(),
                    request.webdav_password.as_deref(),
                )
                .await?
            }
            // 不是 AList 风格地址，直接把原 URL 交给播放器。
            None => request.path.clone(),
        },
    };

    let subtitle = fetch_subtitle(&request).await;

    player
        .launch(&target, subtitle.as_deref())
        .map_err(|err| format!("启动播放器失败: {err}"))
}

/// 准备可交给播放器的本地字幕文件。
///
/// - 本地库：字幕就在磁盘上，直接用；
/// - WebDAV：下载到缓存目录（按视频路径哈希命名，同一视频复用）。
///   下载失败返回 None，不影响视频播放。
async fn fetch_subtitle(request: &PlayRequest) -> Option<String> {
    let subtitle = request
        .subtitle_path
        .as_deref()
        .map(str::trim)
        .filter(|path| !path.is_empty())?;

    match request.storage_type {
        StorageType::Local => Some(subtitle.to_owned()),
        StorageType::WebDav => {
            let (base, remote) = alist_parts(subtitle)?;
            let raw = alist_raw_url(
                &base,
                &remote,
                request.webdav_username.as_deref(),
                request.webdav_password.as_deref(),
            )
            .await
            .ok()?;
            let cache = crate::db::subtitles_dir().join(format!(
                "{}.{}",
                short_hash(&request.path),
                subtitle_ext(subtitle)
            ));
            if !cache.is_file() {
                std::fs::create_dir_all(crate::db::subtitles_dir()).ok()?;
                let bytes = reqwest::get(&raw).await.ok()?.bytes().await.ok()?;
                std::fs::write(&cache, bytes).ok()?;
            }
            Some(cache.to_string_lossy().into_owned())
        }
    }
}

fn subtitle_ext(path: &str) -> &str {
    path.rsplit_once('.')
        .map(|(_, ext)| ext)
        .filter(|ext| crate::scan::subtitle::SUBTITLE_EXTENSIONS.contains(&ext.to_lowercase().as_str()))
        .unwrap_or("ass")
}

/// 稳定的短哈希（FNV-1a 64 位），用作字幕缓存文件名。
fn short_hash(value: &str) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in value.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{hash:016x}")
}

/// 判断某个媒体库的文件是否需要通过 URL 播放（而非本地路径）。
#[allow(dead_code)]
pub fn needs_stream_url(library: &Library) -> bool {
    matches!(library.storage_type, StorageType::WebDav)
}

/// 从完整的 WebDAV 文件 URL 推导出 AList 的 `/api/fs/get` 所需路径。
///
/// 例如 `http://host:5244/dav/QuarkDrive/电影/a.mkv`
/// → `(http://host:5244, /QuarkDrive/电影/a.mkv)`。
///
/// 返回 None 表示不是 AList 风格的地址，调用方应直接用原 URL 播放。
pub fn alist_parts(dav_url: &str) -> Option<(String, String)> {
    let parsed = url::Url::parse(dav_url).ok()?;
    let path = percent_decode(parsed.path());
    let rest = path.split_once("/dav/").map(|(_, tail)| tail)?;
    let base = format!(
        "{}://{}{}",
        parsed.scheme(),
        parsed.host_str()?,
        parsed
            .port()
            .map(|port| format!(":{port}"))
            .unwrap_or_default()
    );
    Some((base, format!("/{rest}")))
}

/// 等价于 JS 的 `encodeURIComponent`（IINA 的 `weblink?url=` 需要转义后的地址）。
fn percent_encode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'!' | b'~' | b'*'
            | b'\'' | b'(' | b')' => out.push(byte as char),
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

fn percent_decode(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            let hex = &value[index + 1..index + 3];
            if let Ok(byte) = u8::from_str_radix(hex, 16) {
                out.push(byte);
                index += 3;
                continue;
            }
        }
        out.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// 调用 AList 的 `fs/get` 换取带签名的直链。
///
/// AList 的 `fs/get` 需要先登录拿 token（Basic Auth 不被接受），
/// 因此这里先走 `/api/auth/login` 再用 token 请求。
pub async fn alist_raw_url(
    base: &str,
    path: &str,
    username: Option<&str>,
    password: Option<&str>,
) -> Result<String, String> {
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(20))
        .build()
        .map_err(|err| err.to_string())?;

    // 先登录换 token；没配账号时按匿名方式尝试（公开目录可直接读）。
    let token = match username.filter(|value| !value.is_empty()) {
        Some(user) => {
            let response = client
                .post(format!("{base}/api/auth/login"))
                .json(&serde_json::json!({
                    "username": user,
                    "password": password.unwrap_or(""),
                }))
                .send()
                .await
                .map_err(|err| format!("登录 AList 失败: {err}"))?;

            let value: serde_json::Value = response
                .json()
                .await
                .map_err(|err| format!("解析登录响应失败: {err}"))?;

            value
                .get("data")
                .and_then(|data| data.get("token"))
                .and_then(|token| token.as_str())
                .map(str::to_owned)
        }
        None => None,
    };

    let mut request = client
        .post(format!("{base}/api/fs/get"))
        .json(&serde_json::json!({ "path": path, "password": "" }));
    if let Some(token) = token.as_deref() {
        request = request.header("Authorization", token);
    }

    let response = request.send().await.map_err(|err| err.to_string())?;
    if !response.status().is_success() {
        return Err(format!("AList 返回 HTTP {}", response.status()));
    }

    let value: serde_json::Value = response.json().await.map_err(|err| err.to_string())?;
    let code = value.get("code").and_then(|v| v.as_i64()).unwrap_or(-1);
    if code != 200 {
        let message = value
            .get("message")
            .and_then(|v| v.as_str())
            .unwrap_or("未知错误");
        return Err(format!("AList 获取直链失败: {message}"));
    }

    value
        .get("data")
        .and_then(|data| data.get("raw_url"))
        .and_then(|url| url.as_str())
        .filter(|url| !url.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| "AList 未返回直链（可能需要登录）".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_alist_url() {
        let (base, path) =
            alist_parts("http://127.0.0.1:5244/dav/QuarkDrive/电影/千与千寻.2001.mkv").unwrap();
        assert_eq!(base, "http://127.0.0.1:5244");
        assert_eq!(path, "/QuarkDrive/电影/千与千寻.2001.mkv");
    }

    #[test]
    fn parses_alist_url_with_percent_encoding() {
        let (_, path) = alist_parts(
            "http://host:5244/dav/QuarkDrive/%E7%94%B5%E5%BD%B1/a.mkv",
        )
        .unwrap();
        assert_eq!(path, "/QuarkDrive/电影/a.mkv");
    }

    #[test]
    fn rejects_non_alist_url() {
        assert!(alist_parts("http://example.com/files/a.mkv").is_none());
    }

    #[test]
    fn subtitle_extension_is_kept() {
        assert_eq!(
            subtitle_ext("http://127.0.0.1:5244/dav/QuarkDrive/动画/某剧/01.ass"),
            "ass"
        );
        assert_eq!(
            subtitle_ext("http://127.0.0.1:5244/dav/QuarkDrive/动画/某剧/01.SRT"),
            "SRT"
        );
        assert_eq!(subtitle_ext("没有扩展名"), "ass");
    }

    #[test]
    fn subtitle_cache_name_is_stable() {
        let a = short_hash("http://127.0.0.1:5244/dav/QuarkDrive/动画/某剧/01.mkv");
        let b = short_hash("http://127.0.0.1:5244/dav/QuarkDrive/动画/某剧/01.mkv");
        let c = short_hash("http://127.0.0.1:5244/dav/QuarkDrive/动画/某剧/02.mkv");
        assert_eq!(a, b, "同一视频缓存名应稳定复用");
        assert_ne!(a, c);
    }
}

#[cfg(test)]
mod e2e {
    use super::*;

    /// 真实 AList + PotPlayer 的端到端检查（会真的拉起播放器并随即关闭）。
    /// `cargo test -- --ignored player_real`
    #[tokio::test]
    #[ignore = "需要本机 AList 与 PotPlayer"]
    async fn player_real_alist_and_potplayer() {
        let player = find_player();
        println!("找到播放器: {player:?}");
        assert!(player.is_some(), "应能找到 PotPlayer");

        let dav = "http://127.0.0.1:5244/dav/QuarkDrive/电影/千与千寻/千与千寻.2001.1080p.mkv";
        let (base, remote) = alist_parts(dav).expect("应解析出 AList 路径");
        let raw = alist_raw_url(&base, &remote, Some("admin"), Some("admin"))
            .await
            .expect("应换取到直链");
        println!("直链: {}...", &raw.chars().take(90).collect::<String>());
        assert!(raw.contains("/p/"), "直链应形如 /p/...");
        assert!(raw.contains("sign="), "直链应带签名");
    }
}


