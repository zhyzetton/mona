use std::path::PathBuf;
use std::time::UNIX_EPOCH;

use async_trait::async_trait;

use super::{StorageBackend, StorageEntry, StorageError};

/// 本地文件系统后端。`root` 是媒体库根目录的绝对路径。
pub struct LocalStorage {
    root: PathBuf,
}

impl LocalStorage {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }
}

#[async_trait]
impl StorageBackend for LocalStorage {
    async fn list_dir(&self, dir: &str) -> Result<Vec<StorageEntry>, StorageError> {
        let path = PathBuf::from(dir);
        let mut reader = tokio::fs::read_dir(&path)
            .await
            .map_err(|source| StorageError::Io {
                path: dir.to_owned(),
                source,
            })?;

        let mut entries = Vec::new();
        loop {
            let next = reader.next_entry().await.map_err(|source| StorageError::Io {
                path: dir.to_owned(),
                source,
            })?;
            let Some(entry) = next else { break };

            let name = entry.file_name().to_string_lossy().into_owned();
            if should_skip(&name) {
                continue;
            }

            let file_type = match entry.file_type().await {
                Ok(file_type) => file_type,
                Err(_) => continue,
            };
            // 跳过符号链接与 Windows 的 junction，避免目录环。
            if file_type.is_symlink() {
                continue;
            }

            let metadata = entry.metadata().await.ok();
            let is_dir = file_type.is_dir();
            let size = metadata.as_ref().map(|m| m.len()).unwrap_or(0);
            let modified = metadata
                .as_ref()
                .and_then(|m| m.modified().ok())
                .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_secs() as i64);

            entries.push(StorageEntry {
                path: entry.path().to_string_lossy().into_owned(),
                name,
                is_dir,
                size,
                modified,
            });
        }

        Ok(entries)
    }

    async fn read_head(&self, path: &str, len: u64) -> Result<Vec<u8>, StorageError> {
        use tokio::io::AsyncReadExt;

        let file = tokio::fs::File::open(path)
            .await
            .map_err(|source| StorageError::Io {
                path: path.to_owned(),
                source,
            })?;
        let mut buf = Vec::with_capacity(len.min(1 << 20) as usize);
        file.take(len)
            .read_to_end(&mut buf)
            .await
            .map_err(|source| StorageError::Io {
                path: path.to_owned(),
                source,
            })?;
        Ok(buf)
    }

    async fn read_tail(&self, path: &str, len: u64) -> Result<Vec<u8>, StorageError> {
        use tokio::io::{AsyncReadExt, AsyncSeekExt};

        let mut file = tokio::fs::File::open(path)
            .await
            .map_err(|source| StorageError::Io {
                path: path.to_owned(),
                source,
            })?;
        let size = file
            .metadata()
            .await
            .map_err(|source| StorageError::Io {
                path: path.to_owned(),
                source,
            })?
            .len();
        let start = size.saturating_sub(len);
        file.seek(std::io::SeekFrom::Start(start))
            .await
            .map_err(|source| StorageError::Io {
                path: path.to_owned(),
                source,
            })?;
        let mut buf = Vec::with_capacity((size - start) as usize);
        file.read_to_end(&mut buf)
            .await
            .map_err(|source| StorageError::Io {
                path: path.to_owned(),
                source,
            })?;
        Ok(buf)
    }

    async fn read_file(&self, path: &str) -> Result<Vec<u8>, StorageError> {
        tokio::fs::read(path)
            .await
            .map_err(|source| StorageError::Io {
                path: path.to_owned(),
                source,
            })
    }

    fn root(&self) -> &str {
        self.root.to_str().unwrap_or_default()
    }
}

fn should_skip(name: &str) -> bool {
    name.starts_with('.')
        || name.eq_ignore_ascii_case("$RECYCLE.BIN")
        || name.eq_ignore_ascii_case("System Volume Information")
}

#[cfg(test)]
mod tests {
    use super::should_skip;

    #[test]
    fn skips_hidden_and_system_dirs() {
        assert!(should_skip(".git"));
        assert!(should_skip("$RECYCLE.BIN"));
        assert!(should_skip("system volume information"));
        assert!(!should_skip("电影"));
        assert!(!should_skip("clip.mp4"));
    }
}
