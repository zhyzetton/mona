use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use async_trait::async_trait;
use serde::Deserialize;
use serde_json::Value;
use thiserror::Error;

const PROBE_TIMEOUT: Duration = Duration::from_secs(30);

/// ffprobe 提取出的视频元数据。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MediaMetadata {
    pub duration_secs: Option<i64>,
    pub width: Option<i64>,
    pub height: Option<i64>,
}

impl MediaMetadata {
    pub fn resolution(&self) -> Option<String> {
        match (self.width, self.height) {
            (Some(width), Some(height)) => Some(format!("{width}x{height}")),
            _ => None,
        }
    }
}

#[derive(Debug, Error)]
pub enum ProbeError {
    #[error("未找到 ffprobe")]
    Unavailable,
    #[error("ffprobe 执行失败: {0}")]
    Process(String),
    #[error("无法解析 ffprobe 输出: {0}")]
    Parse(String),
    #[error("ffprobe 超时")]
    Timeout,
}

#[async_trait]
pub trait MediaProbe: Send + Sync {
    async fn probe(&self, path: &str) -> Result<MediaMetadata, ProbeError>;

    /// 探测工具是否可用。不可用时扫描器会跳过探测但继续索引文件。
    fn is_available(&self) -> bool {
        true
    }
}

/// 通过外部 ffprobe 读取本地文件元数据。
pub struct FfprobeProbe {
    binary: Option<PathBuf>,
}

impl FfprobeProbe {
    pub fn discover() -> Self {
        Self {
            binary: locate_ffprobe(),
        }
    }
}

#[async_trait]
impl MediaProbe for FfprobeProbe {
    async fn probe(&self, path: &str) -> Result<MediaMetadata, ProbeError> {
        let Some(binary) = &self.binary else {
            return Err(ProbeError::Unavailable);
        };

        let mut command = tokio::process::Command::new(binary);
        command
            .args([
                "-v",
                "error",
                "-print_format",
                "json",
                "-show_format",
                "-show_streams",
                "-select_streams",
                "v:0",
            ])
            .arg(path)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        #[cfg(windows)]
        {
            // 避免 GUI 程序弹出控制台窗口。
            command.creation_flags(0x0800_0000);
        }

        let output = tokio::time::timeout(PROBE_TIMEOUT, command.output())
            .await
            .map_err(|_| ProbeError::Timeout)?
            .map_err(|err| ProbeError::Process(err.to_string()))?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let message = stderr.trim();
            return Err(ProbeError::Process(if message.is_empty() {
                format!("退出码 {}", output.status)
            } else {
                message.to_owned()
            }));
        }

        parse_ffprobe_json(&output.stdout)
    }

    fn is_available(&self) -> bool {
        self.binary.is_some()
    }
}

#[derive(Debug, Deserialize)]
struct FfprobeOutput {
    #[serde(default)]
    format: Option<FormatInfo>,
    #[serde(default)]
    streams: Vec<StreamInfo>,
}

#[derive(Debug, Deserialize)]
struct FormatInfo {
    #[serde(default)]
    duration: Option<Value>,
}

#[derive(Debug, Deserialize)]
struct StreamInfo {
    #[serde(default)]
    duration: Option<Value>,
    #[serde(default)]
    width: Option<Value>,
    #[serde(default)]
    height: Option<Value>,
}

fn parse_ffprobe_json(bytes: &[u8]) -> Result<MediaMetadata, ProbeError> {
    let parsed: FfprobeOutput =
        serde_json::from_slice(bytes).map_err(|err| ProbeError::Parse(err.to_string()))?;

    let stream = parsed.streams.first();
    let duration_secs = parsed
        .format
        .as_ref()
        .and_then(|format| format.duration.as_ref())
        .and_then(value_as_f64)
        .or_else(|| stream.and_then(|s| s.duration.as_ref()).and_then(value_as_f64))
        .filter(|value| value.is_finite() && *value >= 0.0)
        .map(|value| value.round() as i64);

    Ok(MediaMetadata {
        duration_secs,
        width: stream.and_then(|s| s.width.as_ref()).and_then(value_as_i64),
        height: stream.and_then(|s| s.height.as_ref()).and_then(value_as_i64),
    })
}

fn value_as_f64(value: &Value) -> Option<f64> {
    match value {
        Value::Number(number) => number.as_f64(),
        Value::String(text) => text.trim().parse().ok(),
        _ => None,
    }
}

fn value_as_i64(value: &Value) -> Option<i64> {
    match value {
        Value::Number(number) => number.as_i64().or_else(|| number.as_f64().map(|v| v as i64)),
        Value::String(text) => text.trim().parse().ok(),
        _ => None,
    }
}

/// 按以下顺序查找 ffprobe：环境变量 → exe 目录 → 应用数据目录 → 开发期项目 bin/ → PATH。
fn locate_ffprobe() -> Option<PathBuf> {
    const NAMES: [&str; 2] = ["ffprobe.exe", "ffprobe"];

    if let Some(configured) = std::env::var_os("MONA_FFPROBE").map(PathBuf::from) {
        if configured.is_file() {
            return Some(configured);
        }
    }

    let mut candidates: Vec<PathBuf> = Vec::new();

    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            for name in NAMES {
                candidates.push(dir.join(name));
                candidates.push(dir.join("bin").join(name));
            }
        }
    }

    if let Some(appdata) = std::env::var_os("APPDATA") {
        let bin = PathBuf::from(appdata).join("mona").join("bin");
        for name in NAMES {
            candidates.push(bin.join(name));
        }
    }

    if let Some(manifest_dir) = option_env!("CARGO_MANIFEST_DIR") {
        let bin = PathBuf::from(manifest_dir).join("bin");
        for name in NAMES {
            candidates.push(bin.join(name));
        }
    }

    if let Some(found) = candidates.into_iter().find(|path| path.is_file()) {
        return Some(found);
    }

    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        for name in NAMES {
            let candidate = dir.join(name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_typical_output() {
        let json = br#"{
            "streams": [
                { "codec_type": "video", "width": 1920, "height": 1080, "duration": "12.345000" }
            ],
            "format": { "duration": "12.345000", "size": "1024" }
        }"#;

        let meta = parse_ffprobe_json(json).unwrap();
        assert_eq!(meta.duration_secs, Some(12));
        assert_eq!(meta.width, Some(1920));
        assert_eq!(meta.height, Some(1080));
        assert_eq!(meta.resolution().as_deref(), Some("1920x1080"));
    }

    #[test]
    fn accepts_numeric_duration_and_string_size_fields() {
        let json = br#"{
            "streams": [{ "width": "1280", "height": "720" }],
            "format": { "duration": 65.5 }
        }"#;

        let meta = parse_ffprobe_json(json).unwrap();
        assert_eq!(meta.duration_secs, Some(66));
        assert_eq!(meta.width, Some(1280));
        assert_eq!(meta.height, Some(720));
    }

    #[test]
    fn tolerates_missing_stream_and_format() {
        let meta = parse_ffprobe_json(br#"{}"#).unwrap();
        assert_eq!(meta, MediaMetadata::default());
    }
}
