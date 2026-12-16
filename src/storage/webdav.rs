use std::time::Duration;

use async_trait::async_trait;
use quick_xml::events::Event;
use quick_xml::Reader;

use super::{StorageBackend, StorageEntry, StorageError};

const PROPFIND_BODY: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<d:propfind xmlns:d="DAV:">
  <d:prop>
    <d:displayname/>
    <d:getcontentlength/>
    <d:getlastmodified/>
    <d:resourcetype/>
  </d:prop>
</d:propfind>"#;

/// WebDAV 后端，兼容 AList / Nextcloud 等实现。
///
/// `root` 是完整 URL，例如 `http://127.0.0.1:5244/dav/QuarkDrive/电影`。
pub struct WebDavStorage {
    root: String,
    username: Option<String>,
    password: Option<String>,
    client: reqwest::Client,
}

impl WebDavStorage {
    pub fn new(root: String, username: Option<String>, password: Option<String>) -> Self {
        // 列目录可能很慢（网盘限速、深层目录），超时放宽到 2 分钟。
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(120))
            .connect_timeout(Duration::from_secs(20))
            .build()
            .unwrap_or_default();

        Self {
            root,
            username,
            password,
            client,
        }
    }

    /// 把库内路径拼成完整的 WebDAV URL。
    ///
    /// 目录名里常有中文、空格和零宽字符，必须逐段编码；整体编码会把 `/` 也转义掉。
    /// 传入的 `path` 既可能是完整 URL（来自 PROPFIND 的 href），也可能是库内相对路径。
    fn url_for(&self, path: &str) -> Result<String, StorageError> {
        let base = self.root.trim_end_matches('/');
        let root_url = url::Url::parse(base).map_err(|err| {
            StorageError::InvalidUrl(format!("WebDAV 地址无效: {base} ({err})"))
        })?;

        // 已经是完整 URL：提取 path 后先解码，避免后续二次编码
        // （`Url::path()` 返回的是百分号编码形式）。
        //
        // 调用方始终传完整 URL（来自 PROPFIND 的 href），因此这里不再猜测相对路径以
        // 根目录首段是否重名，避免把 `电影/新片.mkv` 误判成 `.../电影/电影/新片.mkv`。
        let path_part = if let Ok(parsed) = url::Url::parse(path) {
            percent_decode(parsed.path())
        } else {
            path.to_owned()
        };

        let root_path = percent_decode(root_url.path()).trim_end_matches('/').to_owned();
        let relative = path_part
            .strip_prefix(&root_path)
            .unwrap_or(&path_part)
            .trim_matches('/');

        if relative.is_empty() {
            return Ok(format!("{base}/"));
        }

        let encoded: Vec<String> = relative
            .split('/')
            .filter(|segment| !segment.is_empty())
            .map(urlencoding)
            .collect();

        Ok(format!("{base}/{}", encoded.join("/")))
    }

    fn apply_auth(&self, request: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        match (&self.username, &self.password) {
            (Some(user), password) if !user.is_empty() => {
                request.basic_auth(user, password.clone())
            }
            _ => request,
        }
    }
}

/// 只编码会破坏 URL 结构的字符，中文等非 ASCII 字符原样保留
/// （reqwest 发送时会按 UTF-8 正确转义）。
///
/// 注意必须按 `char` 迭代：按字节遍历会把多字节 UTF-8 拆散成乱码。
fn urlencoding(segment: &str) -> String {
    let mut out = String::with_capacity(segment.len());
    for ch in segment.chars() {
        match ch {
            '%' => out.push_str("%25"),
            '#' => out.push_str("%23"),
            '?' => out.push_str("%3F"),
            '&' => out.push_str("%26"),
            '+' => out.push_str("%2B"),
            ' ' => out.push_str("%20"),
            '\'' => out.push_str("%27"),
            '"' => out.push_str("%22"),
            '<' => out.push_str("%3C"),
            '>' => out.push_str("%3E"),
            '{' => out.push_str("%7B"),
            '}' => out.push_str("%7D"),
            '|' => out.push_str("%7C"),
            '\\' => out.push_str("%5C"),
            '^' => out.push_str("%5E"),
            '`' => out.push_str("%60"),
            other => out.push(other),
        }
    }
    out
}

#[async_trait]
impl StorageBackend for WebDavStorage {
    async fn list_dir(&self, dir: &str) -> Result<Vec<StorageEntry>, StorageError> {
        let url = self.url_for(dir)?;
        let request = self
            .client
            .request(reqwest::Method::from_bytes(b"PROPFIND").unwrap(), &url)
            .header("Depth", "1")
            .header("Content-Type", "application/xml; charset=utf-8")
            .body(PROPFIND_BODY);

        let response = self
            .apply_auth(request)
            .send()
            .await
            .map_err(|err| StorageError::Http {
                path: dir.to_owned(),
                reason: err.to_string(),
            })?;

        let status = response.status();
        if status == reqwest::StatusCode::UNAUTHORIZED {
            return Err(StorageError::Http {
                path: dir.to_owned(),
                reason: "认证失败，请检查 WebDAV 用户名和密码".to_owned(),
            });
        }
        if !status.is_success() {
            let body = response.text().await.unwrap_or_default();
            return Err(StorageError::Http {
                path: dir.to_owned(),
                reason: format!("HTTP {status}: {}", body.trim().chars().take(200).collect::<String>()),
            });
        }

        let xml = response.text().await.map_err(|err| StorageError::Http {
            path: dir.to_owned(),
            reason: err.to_string(),
        })?;

        let mut entries = parse_multistatus(&xml, dir)?;
        // PROPFIND Depth:1 会把目录自身也返回，必须去掉，否则 BFS 会不断把
        // 同一个目录重新入队（表现为每个文件被重复发现 N 次）。
        //
        // 注意 `dir` 是完整 URL，而 `entry.path` 是 href 解码后的路径，
        // 两者形式不同，必须先把 dir 归一化成路径再比较。
        let self_path = url::Url::parse(dir)
            .ok()
            .map(|parsed| percent_decode(parsed.path()))
            .unwrap_or_else(|| dir.to_owned());
        let self_path = self_path.trim_end_matches('/').to_owned();
        entries.retain(|entry| {
            let entry_path = if entry.is_dir {
                entry.path.trim_end_matches('/')
            } else {
                entry.path.as_str()
            };
            entry_path != self_path
        });

        // 把 href 形式的相对路径（`/dav/QuarkDrive/电影/a.mkv`）补成完整 URL。
        //
        // 下游（播放器、容器头探测）需要能直接访问的地址；只存相对路径的话
        // 到了播放阶段就没法还原 host 和端口。
        let origin = url::Url::parse(dir).ok().map(|parsed| {
            format!(
                "{}://{}{}",
                parsed.scheme(),
                parsed.host_str().unwrap_or_default(),
                parsed
                    .port()
                    .map(|port| format!(":{port}"))
                    .unwrap_or_default()
            )
        });
        if let Some(origin) = origin {
            for entry in &mut entries {
                if entry.path.starts_with('/') && !entry.path.starts_with("//") {
                    entry.path = format!("{origin}{}", entry.path);
                }
            }
        }

        Ok(entries)
    }

    async fn read_head(&self, path: &str, len: u64) -> Result<Vec<u8>, StorageError> {
        let url = self.url_for(path)?;
        let request = self
            .apply_auth(self.client.get(&url))
            .header("Range", format!("bytes=0-{}", len.saturating_sub(1)));
        send_prefix(request, path, len as usize).await
    }

    async fn read_tail(&self, path: &str, len: u64) -> Result<Vec<u8>, StorageError> {
        let url = self.url_for(path)?;
        let request = self
            .apply_auth(self.client.get(&url))
            .header("Range", format!("bytes=-{len}"));
        let response = request.send().await.map_err(|err| StorageError::Http {
            path: path.to_owned(),
            reason: err.to_string(),
        })?;
        let status = response.status();
        // 服务器不支持 Range 时返回 200 完整文件：放弃尾部探测，
        // 否则要把整个视频拉一遍才知道最后 1MB 是什么。
        if status != reqwest::StatusCode::PARTIAL_CONTENT {
            return Err(StorageError::Http {
                path: path.to_owned(),
                reason: format!("服务器不支持 Range（HTTP {status}）"),
            });
        }
        let bytes = response.bytes().await.map_err(|err| StorageError::Http {
            path: path.to_owned(),
            reason: err.to_string(),
        })?;
        let skip = bytes.len().saturating_sub(len as usize);
        Ok(bytes[skip..].to_vec())
    }

    async fn read_file(&self, path: &str) -> Result<Vec<u8>, StorageError> {
        let url = self.url_for(path)?;
        let response = self
            .apply_auth(self.client.get(&url))
            .send()
            .await
            .map_err(|err| StorageError::Http {
                path: path.to_owned(),
                reason: err.to_string(),
            })?;

        if !response.status().is_success() {
            return Err(StorageError::Http {
                path: path.to_owned(),
                reason: format!("HTTP {}", response.status()),
            });
        }

        response
            .bytes()
            .await
            .map(|bytes| bytes.to_vec())
            .map_err(|err| StorageError::Http {
                path: path.to_owned(),
                reason: err.to_string(),
            })
    }

    fn root(&self) -> &str {
        &self.root
    }
}

/// 解析 PROPFIND 的 multistatus 响应。
fn parse_multistatus(xml: &str, parent: &str) -> Result<Vec<StorageEntry>, StorageError> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(true);

    let mut entries = Vec::new();
    let mut in_response = false;
    let mut current = EntryBuilder::default();
    // 只识别 DAV: 命名空间下的属性；AList 有时会加自定义命名空间。
    let mut path = Vec::<String>::new();

    loop {
        match reader.read_event() {
            Ok(Event::Start(event)) => {
                let name = event.name();
                let local = String::from_utf8_lossy(name.local_name().as_ref()).into_owned();
                path.push(local.clone());

                match local.as_str() {
                    "response" => {
                        in_response = true;
                        current = EntryBuilder::default();
                    }
                    "href" if in_response => current.in_href = true,
                    "displayname" if in_response => current.in_displayname = true,
                    "getcontentlength" if in_response => current.in_length = true,
                    "getlastmodified" if in_response => current.in_last_modified = true,
                    "collection" if in_response => current.is_collection = true,
                    _ => {}
                }
            }
            Ok(Event::Text(text)) if in_response => {
                // href/displayname 里的 `&` 会被写成 `&amp;`（字幕组目录名常见），
                // 不还原就会拼出错误 URL，整个目录被跳过。
                let value = text
                    .decode()
                    .ok()
                    .and_then(|decoded| {
                        quick_xml::escape::unescape(&decoded)
                            .ok()
                            .map(|unescaped| unescaped.into_owned())
                    })
                    .unwrap_or_default();
                if current.in_href {
                    current.href.push_str(&value);
                } else if current.in_displayname {
                    current.displayname.push_str(&value);
                } else if current.in_length {
                    current.length.push_str(&value);
                } else if current.in_last_modified {
                    current.last_modified.push_str(&value);
                }
            }
            Ok(Event::CData(text)) if in_response => {
                let value = String::from_utf8_lossy(&text).into_owned();
                if current.in_href {
                    current.href.push_str(&value);
                } else if current.in_displayname {
                    current.displayname.push_str(&value);
                }
            }
            // `&amp;` 这类实体在 quick-xml 里是独立事件，不拼回去就会
            // 得到一个缺字符的名称/URL（字幕组目录名常见 `A&B`）。
            Ok(Event::GeneralRef(reference)) if in_response => {
                let value = match reference.resolve_char_ref() {
                    Ok(Some(ch)) => ch.to_string(),
                    _ => match reference.decode().unwrap_or_default().as_ref() {
                        "amp" => "&".to_owned(),
                        "lt" => "<".to_owned(),
                        "gt" => ">".to_owned(),
                        "quot" => "\"".to_owned(),
                        "apos" => "'".to_owned(),
                        other => format!("&{other};"),
                    },
                };
                if current.in_href {
                    current.href.push_str(&value);
                } else if current.in_displayname {
                    current.displayname.push_str(&value);
                }
            }
            Ok(Event::End(event)) => {
                let name = event.name();
                let local = String::from_utf8_lossy(name.local_name().as_ref()).into_owned();

                match local.as_str() {
                    "href" => current.in_href = false,
                    "displayname" => current.in_displayname = false,
                    "getcontentlength" => current.in_length = false,
                    "getlastmodified" => current.in_last_modified = false,
                    "response" => {
                        in_response = false;
                        let finished = std::mem::take(&mut current);
                        if let Some(entry) = finished.build(parent) {
                            entries.push(entry);
                        }
                    }
                    _ => {}
                }
                path.pop();
            }
            Ok(Event::Eof) => break,
            Err(err) => {
                return Err(StorageError::Http {
                    path: parent.to_owned(),
                    reason: format!("解析 WebDAV 响应失败: {err}"),
                })
            }
            _ => {}
        }
    }

    Ok(entries)
}

#[derive(Default)]
struct EntryBuilder {
    href: String,
    displayname: String,
    length: String,
    last_modified: String,
    is_collection: bool,
    in_href: bool,
    in_displayname: bool,
    in_length: bool,
    in_last_modified: bool,
}

impl EntryBuilder {
    fn build(self, parent: &str) -> Option<StorageEntry> {
        if self.href.is_empty() {
            return None;
        }

        // href 是 URL 编码过的完整路径，解码后取最后一段作为文件名。
        let decoded = percent_decode(&self.href);
        let trimmed = decoded.trim_end_matches('/');
        let name = self
            .displayname
            .trim()
            .to_owned()
            .trim_end_matches('/')
            .to_string();
        let name = if name.is_empty() {
            trimmed.rsplit('/').next().unwrap_or_default().to_owned()
        } else {
            name
        };

        let is_dir = self.is_collection || decoded.ends_with('/');
        let path = if is_dir {
            format!("{}/", trimmed)
        } else {
            trimmed.to_owned()
        };

        // displayname 可能是完整路径（Nextcloud），统一成最后一段。
        let name = if name.contains('/') {
            name.rsplit('/').next().unwrap_or(&name).to_owned()
        } else {
            name
        };

        let _ = parent;
        Some(StorageEntry {
            path,
            name,
            is_dir,
            size: self.length.trim().parse().unwrap_or(0),
            modified: parse_http_date(self.last_modified.trim()),
        })
    }
}

/// 发送 GET 并流式读取响应体，最多保留 `limit` 字节。
///
/// 服务器支持 Range 时响应就是 206 的一小段；不支持时是 200 的完整文件，
/// 流式读在这里截断，避免把整个视频读进内存。206 与 200 都视为成功。
async fn send_prefix(
    request: reqwest::RequestBuilder,
    path: &str,
    limit: usize,
) -> Result<Vec<u8>, StorageError> {
    use futures_util::StreamExt;

    let response = request.send().await.map_err(|err| StorageError::Http {
        path: path.to_owned(),
        reason: err.to_string(),
    })?;

    let status = response.status();
    if !status.is_success() && status != reqwest::StatusCode::PARTIAL_CONTENT {
        return Err(StorageError::Http {
            path: path.to_owned(),
            reason: format!("HTTP {status}"),
        });
    }

    let mut stream = response.bytes_stream();
    let mut out: Vec<u8> = Vec::with_capacity(limit.min(1 << 20));
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|err| StorageError::Http {
            path: path.to_owned(),
            reason: err.to_string(),
        })?;
        let take = (limit - out.len()).min(chunk.len());
        out.extend_from_slice(&chunk[..take]);
        if out.len() >= limit {
            break;
        }
    }
    Ok(out)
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

/// 解析 HTTP 日期（`Tue, 06 Oct 2026 10:09:00 GMT`）为 unix 秒。
fn parse_http_date(value: &str) -> Option<i64> {
    if value.is_empty() {
        return None;
    }
    // 只保留 "06 Oct 2026 10:09:00" 部分手写解析，避免引入 chrono 依赖。
    let parts: Vec<&str> = value.split_whitespace().collect();
    if parts.len() < 5 {
        return None;
    }
    let day: i64 = parts[1].parse().ok()?;
    let month = match parts[2] {
        "Jan" => 1,
        "Feb" => 2,
        "Mar" => 3,
        "Apr" => 4,
        "May" => 5,
        "Jun" => 6,
        "Jul" => 7,
        "Aug" => 8,
        "Sep" => 9,
        "Oct" => 10,
        "Nov" => 11,
        "Dec" => 12,
        _ => return None,
    };
    let year: i64 = parts[3].parse().ok()?;
    let time: Vec<&str> = parts[4].split(':').collect();
    if time.len() != 3 {
        return None;
    }
    let hour: i64 = time[0].parse().ok()?;
    let minute: i64 = time[1].parse().ok()?;
    let second: i64 = time[2].parse().ok()?;

    Some(days_from_civil(year, month, day) * 86_400 + hour * 3600 + minute * 60 + second)
}

/// Howard Hinnant 的 days_from_civil 算法，避免依赖 chrono。
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = if month > 2 { month - 3 } else { month + 9 };
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<D:multistatus xmlns:D="DAV:">
  <D:response>
    <D:href>/dav/QuarkDrive/%E7%94%B5%E5%BD%B1/</D:href>
    <D:propstat><D:prop>
      <D:displayname>电影</D:displayname>
      <D:getlastmodified>Tue, 06 Oct 2026 10:09:00 GMT</D:getlastmodified>
      <D:resourcetype><D:collection/></D:resourcetype>
    </D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat>
  </D:response>
  <D:response>
    <D:href>/dav/QuarkDrive/%E7%94%B5%E5%BD%B1/%E5%A5%A5%E6%9C%AC%E6%B5%B7%E9%BB%98.2023.2160p.HDR.mkv</D:href>
    <D:propstat><D:prop>
      <D:displayname>奥本海默.2023.2160p.HDR.mkv</D:displayname>
      <D:getcontentlength>23884234123</D:getcontentlength>
      <D:getlastmodified>Tue, 06 Oct 2026 10:09:05 GMT</D:getlastmodified>
      <D:resourcetype/>
    </D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat>
  </D:response>
</D:multistatus>"#;

    #[test]
    fn parses_propfind_response() {
        let entries = parse_multistatus(SAMPLE, "/QuarkDrive/电影").unwrap();
        assert_eq!(entries.len(), 2);

        let dir = &entries[0];
        assert!(dir.is_dir);
        assert_eq!(dir.name, "电影");
        assert!(dir.path.ends_with('/'));

        let file = &entries[1];
        assert!(!file.is_dir);
        assert_eq!(file.name, "奥本海默.2023.2160p.HDR.mkv");
        assert_eq!(file.size, 23_884_234_123);
        assert!(file.path.ends_with("奥本海默.2023.2160p.HDR.mkv"));
        assert_eq!(file.modified, Some(1_791_281_345));
    }

    #[test]
    fn decodes_percent_escapes() {
        assert_eq!(
            percent_decode("%E7%94%B5%E5%BD%B1/%E5%A5%A5"),
            "电影/奥"
        );
    }

    /// href 里的 XML 实体要还原：字幕组目录常带 `&`，服务器写回 `&amp;`。
    #[test]
    fn unescapes_xml_entities_in_href() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<D:multistatus xmlns:D="DAV:">
  <D:response>
    <D:href>/dav/QuarkDrive/%E5%8A%A8%E7%94%BB/%5BSweetSub&amp;%E5%9C%86%E7%8E%AF%5D/</D:href>
    <D:displayname>[SweetSub&amp;圆环]</D:displayname>
    <D:resourcetype><D:collection/></D:resourcetype>
  </D:response>
</D:multistatus>"#;
        let entries = parse_multistatus(xml, "/QuarkDrive/动画/魔法少女小圆全系列").unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].name, "[SweetSub&圆环]");
        assert!(
            entries[0].path.contains("[SweetSub&圆环]"),
            "路径里应还原 &：{}",
            entries[0].path
        );
    }

    #[test]
    fn parses_http_date() {
        // 2026-10-06T10:09:00Z
        assert_eq!(parse_http_date("Tue, 06 Oct 2026 10:09:00 GMT"), Some(1_791_281_340));
        assert_eq!(parse_http_date(""), None);
        assert_eq!(parse_http_date("garbage"), None);
    }

    #[test]
    fn builds_url_with_encoded_segments() {
        let root = "http://127.0.0.1:5244/dav/QuarkDrive/电影";
        let storage = WebDavStorage::new(root.to_owned(), None, None);

        // 库根自身：以斜杠结尾。
        let url = storage.url_for(root).unwrap();
        assert!(url.ends_with('/'), "{url}");

        // 库根下的文件：去掉根前缀后逐段拼接。
        let url = storage
            .url_for("http://127.0.0.1:5244/dav/QuarkDrive/电影/奥本海默.2023.2160p.HDR.mkv")
            .unwrap();
        assert_eq!(url, format!("{root}/奥本海默.2023.2160p.HDR.mkv"));

        // 特殊字符被编码，斜杠保留为路径分隔。真实 href 里 `#` 一定是已编码的。
        let url = storage
            .url_for("http://127.0.0.1:5244/dav/QuarkDrive/电影/a%20b%23c/d.mkv")
            .unwrap();
        assert_eq!(url, format!("{root}/a%20b%23c/d.mkv"));
    }
}
