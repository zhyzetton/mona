//! 纯 Rust 的容器头解析：从视频文件读取时长与分辨率。
//!
//! 不依赖外部 ffprobe 进程。支持两种最常见的容器：
//! - MP4 / MOV（ISO BMFF）：读 `moov` 盒子里的 `mvhd`（时长）与 `tkhd`（宽高）；
//! - MKV / WebM（Matroska）：读 EBML 里的 `Segment/Info`（时长）与 `Tracks`（视频轨道宽高）。
//!
//! 数据来源是 `StorageBackend` 的 `read_head`/`read_tail`，因此本地文件与
//! WebDAV 文件走同一套解析（WebDAV 用 HTTP Range 只拉几百 KB）。

use async_trait::async_trait;
use thiserror::Error;

use crate::storage::StorageBackend;

/// 首次读取的头部长度：MKV 的 EBML 头 + Segment 信息通常在这一范围内。
const HEAD_LEN: u64 = 512 * 1024;
/// 尾部读取长度：非 faststart 的 MP4 把 moov 放在文件末尾。
const TAIL_LEN: u64 = 1024 * 1024;

/// 解析出的视频元数据。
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

    pub fn is_empty(&self) -> bool {
        self.duration_secs.is_none() && self.width.is_none() && self.height.is_none()
    }
}

#[derive(Debug, Error)]
pub enum ProbeError {
    #[error("无法读取文件头: {0}")]
    Read(String),
    #[error("无法识别的视频容器")]
    Unsupported,
}

#[async_trait]
pub trait MediaProbe: Send + Sync {
    async fn probe(&self, backend: &dyn StorageBackend, path: &str) -> Result<MediaMetadata, ProbeError>;
}

/// 通过解析文件头读取元数据，不依赖外部可执行文件。
pub struct ContainerProbe;

#[async_trait]
impl MediaProbe for ContainerProbe {
    async fn probe(
        &self,
        backend: &dyn StorageBackend,
        path: &str,
    ) -> Result<MediaMetadata, ProbeError> {
        let head = backend
            .read_head(path, HEAD_LEN)
            .await
            .map_err(|err| ProbeError::Read(err.to_string()))?;

        let mut meta = if head.starts_with(&[0x1A, 0x45, 0xDF, 0xA3]) {
            parse_mkv(&head)
        } else {
            let complete = parse_mp4(&head);
            if complete.duration_secs.is_some() && complete.width.is_some() {
                complete
            } else {
                // moov 在文件尾部（非 faststart）：再读一段尾部补全。
                let tail = backend
                    .read_tail(path, TAIL_LEN)
                    .await
                    .map_err(|err| ProbeError::Read(err.to_string()))?;
                let from_tail = parse_mp4(&tail);
                MediaMetadata {
                    duration_secs: complete.duration_secs.or(from_tail.duration_secs),
                    width: complete.width.or(from_tail.width),
                    height: complete.height.or(from_tail.height),
                }
            }
        };

        if meta.is_empty() {
            return Err(ProbeError::Unsupported);
        }
        // 有些文件只给出了其中一个字段也能用，不做额外要求。
        meta.duration_secs = meta.duration_secs.filter(|value| *value >= 0);
        Ok(meta)
    }
}

// ---------------------------------------------------------------------------
// MP4 / MOV（ISO BMFF）
// ---------------------------------------------------------------------------

/// 解析 MP4 头部/尾部的缓冲区，收集 `moov` 里的 `mvhd` 与 `tkhd`。
///
/// 缓冲区可能是文件开头（盒子偏移从 0 开始），也可能是文件尾部片段
/// （其中某个顶层盒子的偏移未知）。这里用保守的扫描策略：先把能从 0 开始
/// 完整遍历的顶层盒子解析一遍；失败时扫描缓冲区里所有 `moov` 标记再尝试解析。
fn parse_mp4(data: &[u8]) -> MediaMetadata {
    let mut meta = MediaMetadata::default();

    // 1) 正常路径：从 0 按顶层盒子顺序遍历。
    if let Some(moov) = find_top_level_moov(data) {
        parse_moov(moov, &mut meta);
        return meta;
    }

    // 2) 尾部片段：顶层盒子起点可能不在开头，搜索 `moov` 盒子签名所在的偏移。
    for offset in 4..data.len().saturating_sub(8) {
        if &data[offset..offset + 4] != b"moov" {
            continue;
        }
        // 盒子大小字段在类型前的 4 字节。
        let size_start = offset - 4;
        let size = u32::from_be_bytes([
            data[size_start],
            data[size_start + 1],
            data[size_start + 2],
            data[size_start + 3],
        ]) as usize;
        let box_end = size_start.saturating_add(size);
        if size >= 8 && box_end <= data.len() {
            parse_moov(&data[size_start..box_end], &mut meta);
            break;
        }
    }

    meta
}

/// 从缓冲区 0 开始遍历顶层盒子，找到 `moov` 返回其完整切片。
fn find_top_level_moov(data: &[u8]) -> Option<&[u8]> {
    let mut offset = 0usize;
    while offset + 8 <= data.len() {
        let size32 =
            u32::from_be_bytes([data[offset], data[offset + 1], data[offset + 2], data[offset + 3]])
                as usize;
        let kind = &data[offset + 4..offset + 8];
        let (size, header_len) = match size32 {
            0 => (data.len() - offset, 8),
            1 => {
                // 64 位扩展大小。
                if offset + 16 > data.len() {
                    return None;
                }
                let size64 = u64::from_be_bytes([
                    data[offset + 8],
                    data[offset + 9],
                    data[offset + 10],
                    data[offset + 11],
                    data[offset + 12],
                    data[offset + 13],
                    data[offset + 14],
                    data[offset + 15],
                ]) as usize;
                (size64, 16)
            }
            other => (other, 8),
        };
        if size < header_len {
            return None;
        }
        if kind == b"moov" {
            let end = offset.saturating_add(size).min(data.len());
            return Some(&data[offset..end]);
        }
        offset = offset.checked_add(size)?;
    }
    None
}

/// 在 `moov` 盒子内找 `mvhd`（时长）与第一个视频 `tkhd`（宽高）。
fn parse_moov(moov: &[u8], meta: &mut MediaMetadata) {
    // 跳过 moov 盒子头（8 字节或 16 字节）。
    let body = skip_box_header(moov);

    // 先扫一遍，记录所有 tkhd，其中最像视频轨道的那个宽高会被采用。
    let mut offset = 0usize;
    let mut best_track: Option<(i64, i64)> = None;
    while offset + 8 <= body.len() {
        let size32 = u32::from_be_bytes([
            body[offset],
            body[offset + 1],
            body[offset + 2],
            body[offset + 3],
        ]) as usize;
        let kind = &body[offset + 4..offset + 8];
        let (size, header_len) = match size32 {
            0 => (body.len() - offset, 8),
            1 => {
                if offset + 16 > body.len() {
                    break;
                }
                let size64 = u64::from_be_bytes([
                    body[offset + 8],
                    body[offset + 9],
                    body[offset + 10],
                    body[offset + 11],
                    body[offset + 12],
                    body[offset + 13],
                    body[offset + 14],
                    body[offset + 15],
                ]) as usize;
                (size64, 16)
            }
            other => (other, 8),
        };
        if size < header_len || offset + size > body.len() {
            break;
        }
        let child = &body[offset..offset + size];

        match kind {
            b"mvhd" => {
                if meta.duration_secs.is_none() {
                    meta.duration_secs = parse_mvhd(skip_box_header(child));
                }
            }
            b"trak" => {
                // 每个 trak 里有一个 tkhd，宽高非零的通常是视频轨。
                let (w, h) = parse_trak(skip_box_header(child));
                if w > 0 && h > 0 {
                    let area = w.saturating_mul(h);
                    let current = best_track.map_or(0, |(cw, ch)| cw.saturating_mul(ch));
                    if area > current {
                        best_track = Some((w, h));
                    }
                }
            }
            _ => {}
        }
        offset += size;
    }

    if let Some((w, h)) = best_track {
        // tkhd 的宽高是 16.16 定点，这里已经在 parse_tkhd 里右移成整数。
        meta.width = Some(w);
        meta.height = Some(h);
    }
}

fn skip_box_header(data: &[u8]) -> &[u8] {
    if data.len() < 8 {
        return &[];
    }
    let size32 = u32::from_be_bytes([data[0], data[1], data[2], data[3]]);
    if size32 == 1 && data.len() >= 16 {
        &data[16..]
    } else {
        &data[8..]
    }
}

/// `mvhd` 内容：version(1) + flags(3)；v0 的 timescale 在 12、duration 在 16；
/// v1 的 timescale 在 20、duration 在 24（64 位）。
fn parse_mvhd(body: &[u8]) -> Option<i64> {
    if body.len() < 20 {
        return None;
    }
    let version = body[0];
    let (timescale, duration) = if version == 1 {
        if body.len() < 32 {
            return None;
        }
        let timescale = u32::from_be_bytes([body[20], body[21], body[22], body[23]]) as u64;
        let duration = u64::from_be_bytes([
            body[24], body[25], body[26], body[27], body[28], body[29], body[30], body[31],
        ]);
        (timescale, duration)
    } else {
        let timescale = u32::from_be_bytes([body[12], body[13], body[14], body[15]]) as u64;
        let duration = u32::from_be_bytes([body[16], body[17], body[18], body[19]]) as u64;
        (timescale, duration)
    };
    if timescale == 0 || duration == 0 {
        return None;
    }
    let secs = (duration as f64 / timescale as f64).round() as i64;
    Some(secs)
}

/// `tkhd` 内容：视频轨的宽高在末尾 8 字节，16.16 定点，整数部分是像素数。
fn parse_trak(body: &[u8]) -> (i64, i64) {
    let mut offset = 0usize;
    while offset + 8 <= body.len() {
        let size32 = u32::from_be_bytes([
            body[offset],
            body[offset + 1],
            body[offset + 2],
            body[offset + 3],
        ]) as usize;
        let kind = &body[offset + 4..offset + 8];
        let (size, header_len) = match size32 {
            0 => (body.len() - offset, 8),
            1 => {
                if offset + 16 > body.len() {
                    break;
                }
                let size64 = u64::from_be_bytes([
                    body[offset + 8],
                    body[offset + 9],
                    body[offset + 10],
                    body[offset + 11],
                    body[offset + 12],
                    body[offset + 13],
                    body[offset + 14],
                    body[offset + 15],
                ]) as usize;
                (size64, 16)
            }
            other => (other, 8),
        };
        if size < header_len || offset + size > body.len() {
            break;
        }
        if kind == b"tkhd" {
            let tkhd = skip_box_header(&body[offset..offset + size]);
            let (w, h) = parse_tkhd(tkhd);
            if w > 0 && h > 0 {
                return (w, h);
            }
        }
        offset += size;
    }
    (0, 0)
}

/// tkhd 宽高偏移取决于 version：v0 在 76，v1 在 88（end-8..end）。
fn parse_tkhd(body: &[u8]) -> (i64, i64) {
    if body.len() < 8 {
        return (0, 0);
    }
    let end = body.len();
    let width = u32::from_be_bytes([body[end - 8], body[end - 7], body[end - 6], body[end - 5]]);
    let height = u32::from_be_bytes([body[end - 4], body[end - 3], body[end - 2], body[end - 1]]);
    // 16.16 定点 → 整数像素。
    ((width >> 16) as i64, (height >> 16) as i64)
}

// ---------------------------------------------------------------------------
// MKV / WebM（Matroska / EBML）
// ---------------------------------------------------------------------------

/// 解析 MKV 头部：读 EBML 顶层，找 `Segment` → `Info`（Duration）与 `Tracks`（视频宽高）。
fn parse_mkv(data: &[u8]) -> MediaMetadata {
    let mut meta = MediaMetadata::default();

    let mut offset = 0usize;
    while offset < data.len() {
        let Some((id, id_len)) = read_id(data, offset) else {
            break;
        };
        let Some((size, size_len)) = read_size(data, offset + id_len) else {
            break;
        };
        let content_start = offset + id_len + size_len;
        let content_end = if size == u64::MAX {
            data.len()
        } else {
            content_start.saturating_add(size as usize).min(data.len())
        };

        match id {
            // Segment
            0x18538067 => {
                parse_segment(&data[content_start..content_end], &mut meta);
                break;
            }
            _ => offset = content_end,
        }
    }

    meta
}

fn parse_segment(body: &[u8], meta: &mut MediaMetadata) {
    let mut offset = 0usize;
    while offset < body.len() {
        let Some((id, id_len)) = read_id(body, offset) else {
            break;
        };
        let Some((size, size_len)) = read_size(body, offset + id_len) else {
            break;
        };
        let content_start = offset + id_len + size_len;
        let content_end = if size == u64::MAX {
            body.len()
        } else {
            content_start.saturating_add(size as usize).min(body.len())
        };
        let child = &body[content_start..content_end.min(body.len())];

        match id {
            // Segment > Info
            0x1549A966 => parse_mkv_info(child, meta),
            // Segment > Tracks
            0x1654AE6B => parse_mkv_tracks(child, meta),
            _ => {}
        }

        if meta.duration_secs.is_some() && meta.width.is_some() {
            break;
        }
        offset = content_end;
    }
}

/// `Info` 里的 Duration（0x4489，浮点，单位是 TimecodeScale × ms）。
fn parse_mkv_info(body: &[u8], meta: &mut MediaMetadata) {
    let mut scale: u64 = 1_000_000; // 默认 TimecodeScale = 1ms（纳秒）
    let mut duration: Option<f64> = None;

    let mut offset = 0usize;
    while offset < body.len() {
        let Some((id, id_len)) = read_id(body, offset) else {
            break;
        };
        let Some((size, size_len)) = read_size(body, offset + id_len) else {
            break;
        };
        let start = offset + id_len + size_len;
        let end = start.saturating_add(size as usize).min(body.len());
        let child = &body[start..end];

        match id {
            // TimecodeScale：纳秒/单位
            0x2AD7B1 if !child.is_empty() => {
                scale = child.iter().fold(0u64, |acc, byte| (acc << 8) | u64::from(*byte));
            }
            // Duration：IEEE 浮点 4 或 8 字节
            0x4489 => {
                duration = match child.len() {
                    4 => Some(f32::from_be_bytes([child[0], child[1], child[2], child[3]]) as f64),
                    8 => Some(f64::from_be_bytes([
                        child[0], child[1], child[2], child[3], child[4], child[5], child[6],
                        child[7],
                    ])),
                    _ => None,
                };
            }
            _ => {}
        }
        offset = end;
    }

    if let Some(duration) = duration.filter(|value| value.is_finite() && *value > 0.0) {
        // Duration 的单位是 TimecodeScale，换算成秒。
        let secs = (duration * scale as f64 / 1_000_000_000.0).round() as i64;
        meta.duration_secs = Some(secs);
    }
}

/// `Tracks` 里找视频轨道（TrackType=1）并取 PixelWidth(0xB0)/PixelHeight(0xBA)。
fn parse_mkv_tracks(body: &[u8], meta: &mut MediaMetadata) {
    let mut offset = 0usize;
    while offset < body.len() {
        let Some((id, id_len)) = read_id(body, offset) else {
            break;
        };
        let Some((size, size_len)) = read_size(body, offset + id_len) else {
            break;
        };
        let start = offset + id_len + size_len;
        let end = start.saturating_add(size as usize).min(body.len());
        let child = &body[start..end];

        if id == 0xAE && parse_track_entry(child, meta) {
            // 已经拿到第一个视频轨的宽高，后续轨道不再覆盖。
            if meta.width.is_some() {
                return;
            }
        }
        offset = end;
    }
}

/// 解析一条 `TrackEntry`；是视频轨并拿到宽高时返回 true。
fn parse_track_entry(body: &[u8], meta: &mut MediaMetadata) -> bool {
    let mut track_type: Option<u64> = None;
    let mut width: Option<i64> = None;
    let mut height: Option<i64> = None;

    let mut offset = 0usize;
    while offset < body.len() {
        let Some((id, id_len)) = read_id(body, offset) else {
            break;
        };
        let Some((size, size_len)) = read_size(body, offset + id_len) else {
            break;
        };
        let start = offset + id_len + size_len;
        let end = start.saturating_add(size as usize).min(body.len());
        let child = &body[start..end];

        match id {
            0x83 => track_type = Some(read_uint(child)),
            // Video 子元素
            0xE0 => {
                parse_video_element(child, &mut width, &mut height);
            }
            _ => {}
        }
        offset = end;
    }

    if track_type == Some(1) && width.is_some() && height.is_some() {
        meta.width = width;
        meta.height = height;
        return true;
    }
    false
}

fn parse_video_element(body: &[u8], width: &mut Option<i64>, height: &mut Option<i64>) {
    let mut offset = 0usize;
    while offset < body.len() {
        let Some((id, id_len)) = read_id(body, offset) else {
            break;
        };
        let Some((size, size_len)) = read_size(body, offset + id_len) else {
            break;
        };
        let start = offset + id_len + size_len;
        let end = start.saturating_add(size as usize).min(body.len());
        let child = &body[start..end];

        match id {
            0xB0 => *width = Some(read_uint(child) as i64),
            0xBA => *height = Some(read_uint(child) as i64),
            _ => {}
        }
        offset = end;
    }
}

fn read_uint(bytes: &[u8]) -> u64 {
    bytes.iter().take(8).fold(0u64, |acc, byte| (acc << 8) | u64::from(*byte))
}

/// 读取 EBML 元素 ID（保留长度标记位的原始字节值，最长 4 字节）。
fn read_id(data: &[u8], offset: usize) -> Option<(u64, usize)> {
    let first = *data.get(offset)?;
    if first == 0 {
        return None;
    }
    let length = first.leading_zeros() as usize + 1;
    if length > 4 || offset + length > data.len() {
        return None;
    }
    let mut value = u64::from(first);
    for index in 1..length {
        value = (value << 8) | u64::from(data[offset + index]);
    }
    Some((value, length))
}

/// 读取 EBML 大小字段（去掉长度标记位）；全 1 表示未知长度，返回 `u64::MAX`。
fn read_size(data: &[u8], offset: usize) -> Option<(u64, usize)> {
    let first = *data.get(offset)?;
    if first == 0 {
        return None;
    }
    let length = first.leading_zeros() as usize + 1;
    if length > 8 || offset + length > data.len() {
        return None;
    }
    let mut value = u64::from(first);
    for index in 1..length {
        value = (value << 8) | u64::from(data[offset + index]);
    }
    let mask = (1u64 << (7 * length)) - 1;
    value &= mask;
    if value == mask {
        // 未知长度（流式写入的 Segment 常见）。
        return Some((u64::MAX, length));
    }
    Some((value, length))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// 手工拼一个最小 mp4：ftyp + moov(mvhd + trak(tkhd))。供扫描端到端测试复用。
    pub(crate) fn sample_mp4(duration_secs: u32, width: u32, height: u32) -> Vec<u8> {
        fn boxed(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
            let mut out = Vec::new();
            out.extend_from_slice(&((body.len() + 8) as u32).to_be_bytes());
            out.extend_from_slice(kind);
            out.extend_from_slice(body);
            out
        }

        // mvhd v0: version+flags(4) creation(4) modification(4) timescale(4) duration(4) 其余忽略
        let mut mvhd = vec![0u8; 4];
        mvhd.extend_from_slice(&[0u8; 4]); // creation
        mvhd.extend_from_slice(&[0u8; 4]); // modification
        mvhd.extend_from_slice(&1000u32.to_be_bytes()); // timescale
        mvhd.extend_from_slice(&(duration_secs * 1000).to_be_bytes()); // duration
        mvhd.extend_from_slice(&[0u8; 80]); // 其余固定字段
        let mvhd_box = boxed(b"mvhd", &mvhd);

        // tkhd v0: version+flags(4) creation(4) mod(4) track_id(4) reserved(4) duration(4)
        // 然后 8 reserved + layer/alt/volume/reserved + matrix(36) + width(4) + height(4)
        let mut tkhd = vec![0u8; 4];
        tkhd.extend_from_slice(&[0u8; 4]); // creation
        tkhd.extend_from_slice(&[0u8; 4]); // modification
        tkhd.extend_from_slice(&[0u8; 4]); // track id
        tkhd.extend_from_slice(&[0u8; 4]); // reserved
        tkhd.extend_from_slice(&[0u8; 4]); // duration
        tkhd.extend_from_slice(&[0u8; 8]); // reserved
        tkhd.extend_from_slice(&[0u8; 8]); // layer/alt/volume/reserved
        tkhd.extend_from_slice(&[0u8; 36]); // matrix
        tkhd.extend_from_slice(&(width << 16).to_be_bytes());
        tkhd.extend_from_slice(&(height << 16).to_be_bytes());
        let tkhd_box = boxed(b"tkhd", &tkhd);
        let trak = boxed(b"trak", &tkhd_box);

        let mut moov_body = mvhd_box;
        moov_body.extend_from_slice(&trak);
        let moov = boxed(b"moov", &moov_body);

        let ftyp = boxed(b"ftyp", b"isom\x00\x00\x02\x00isomiso2");
        let mut out = ftyp;
        out.extend_from_slice(&moov);
        out
    }

    #[test]
    fn parses_mp4_moov_at_head() {
        let bytes = sample_mp4(90, 1920, 1080);
        let meta = parse_mp4(&bytes);
        assert_eq!(meta.duration_secs, Some(90));
        assert_eq!(meta.width, Some(1920));
        assert_eq!(meta.height, Some(1080));
        assert_eq!(meta.resolution().as_deref(), Some("1920x1080"));
    }

    #[test]
    fn parses_mp4_moov_in_tail_fragment() {
        // 模拟 moov 位于文件末尾：缓冲区只剩尾部片段（ftyp 不在开头）。
        let bytes = sample_mp4(120, 1280, 720);
        let moov_start = bytes.windows(4).position(|w| w == b"moov").unwrap() - 4;
        let tail = &bytes[moov_start..];
        // 前置一些垃圾字节，模拟尾部窗口不是从 moov 开始。
        let mut fragment = vec![0u8; 64];
        fragment.extend_from_slice(tail);
        let meta = parse_mp4(&fragment);
        assert_eq!(meta.duration_secs, Some(120));
        assert_eq!(meta.width, Some(1280));
        assert_eq!(meta.height, Some(720));
    }

    /// 手工拼一个最小 mkv：EBML header + Segment(Info + Tracks)。
    fn sample_mkv(duration_ms: f64, width: u64, height: u64) -> Vec<u8> {
        fn elem(id: &[u8], body: &[u8]) -> Vec<u8> {
            let mut out = Vec::new();
            out.extend_from_slice(id);
            // 单字节 VINT 大小（< 128）。
            out.push(0x80 | body.len() as u8);
            out.extend_from_slice(body);
            out
        }
        let ebml = elem(&[0x1A, 0x45, 0xDF, 0xA3], &[0u8; 8]);
        let info = elem(
            &[0x15, 0x49, 0xA9, 0x66],
            &elem(&[0x44, 0x89], &duration_ms.to_be_bytes()),
        );
        let mut video = Vec::new();
        video.extend_from_slice(&elem(&[0xB0], &width.to_be_bytes()));
        video.extend_from_slice(&elem(&[0xBA], &height.to_be_bytes()));
        let mut entry = Vec::new();
        entry.extend_from_slice(&elem(&[0x83], &[1])); // TrackType=video
        entry.extend_from_slice(&elem(&[0xE0], &video));
        let tracks = elem(&[0x16, 0x54, 0xAE, 0x6B], &elem(&[0xAE], &entry));
        let mut segment_body = info;
        segment_body.extend_from_slice(&tracks);
        let segment = elem(&[0x18, 0x53, 0x80, 0x67], &segment_body);
        let mut out = ebml;
        out.extend_from_slice(&segment);
        out
    }

    #[test]
    fn parses_mkv_head() {
        let bytes = sample_mkv(5400_000.0, 1920, 1080);
        let meta = parse_mkv(&bytes);
        assert_eq!(meta.duration_secs, Some(5400));
        assert_eq!(meta.width, Some(1920));
        assert_eq!(meta.height, Some(1080));
    }
}
