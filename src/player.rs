//! 用外部播放器打开视频。
//!
//! 本地文件交给系统默认程序；WebDAV 文件需要先换成一个可直接流式读取的 URL，
//! 再交给播放器（PotPlayer 支持 HTTP 直链和 Range 请求）。

use std::path::{Path, PathBuf};

use crate::models::{Library, StorageType};

/// 常见播放器的候选路径（Windows）。
const PLAYER_CANDIDATES: &[&str] = &[
    r"C:\Program Files\DAUM\PotPlayer\PotPlayerMini64.exe",
    r"C:\Program Files\DAUM\PotPlayer\PotPlayerMini.exe",
    r"C:\Program Files (x86)\DAUM\PotPlayer\PotPlayerMini64.exe",
    r"C:\Program Files (x86)\DAUM\PotPlayer\PotPlayerMini.exe",
    r"C:\Program Files\VideoLAN\VLC\vlc.exe",
    r"C:\Program Files (x86)\VideoLAN\VLC\vlc.exe",
];

/// 查找可用的外部播放器。
///
/// 优先 `MONA_PLAYER` 环境变量，其次常见安装路径，最后返回 None
/// （此时回退到系统默认关联程序）。
pub fn find_player() -> Option<PathBuf> {
    if let Some(configured) = std::env::var_os("MONA_PLAYER").map(PathBuf::from) {
        if configured.is_file() {
            return Some(configured);
        }
    }
    PLAYER_CANDIDATES
        .iter()
        .map(PathBuf::from)
        .find(|path| path.is_file())
}

/// 用播放器打开指定路径或 URL。
///
/// `player` 为 None 时交给系统默认程序。
pub fn play(player: Option<&Path>, target: &str) -> std::io::Result<()> {
    let mut command = match player {
        Some(player) => std::process::Command::new(player),
        None => return open_with_system(target),
    };
    command.arg(target).spawn().map(|_| ())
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
    pub storage_type: StorageType,
    pub webdav_username: Option<String>,
    pub webdav_password: Option<String>,
}

/// 解析出可播放的目标并拉起播放器。
///
/// - 本地文件：直接把路径交给播放器；
/// - WebDAV（AList）：调用 `fs/get` 换带签名的直链，再交给播放器流式读取。
pub async fn resolve_and_play(request: PlayRequest) -> Result<(), String> {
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

    let player = find_player();
    play(player.as_deref(), &target).map_err(|err| format!("启动播放器失败: {err}"))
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


