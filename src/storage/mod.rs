use async_trait::async_trait;
use thiserror::Error;

use crate::models::{Library, StorageType};

pub mod local;
pub mod webdav;

#[cfg(test)]
mod e2e;

/// 存储后端返回的一条目录项。
#[derive(Debug, Clone)]
pub struct StorageEntry {
    /// 本地为绝对路径；WebDAV 为远端完整路径。
    pub path: String,
    pub name: String,
    pub is_dir: bool,
    pub size: u64,
    /// unix 秒
    pub modified: Option<i64>,
}

#[derive(Debug, Error)]
pub enum StorageError {
    #[error("无法访问 {path}: {source}")]
    Io {
        path: String,
        #[source]
        source: std::io::Error,
    },
    #[error("访问 {path} 失败: {reason}")]
    Http { path: String, reason: String },
    #[error("{0}")]
    InvalidUrl(String),
}

#[async_trait]
pub trait StorageBackend: Send + Sync {
    /// 列出一层目录。扫描器只依赖这一个方法做 BFS，WebDAV 可用 PROPFIND Depth:1 实现。
    async fn list_dir(&self, dir: &str) -> Result<Vec<StorageEntry>, StorageError>;

    /// 读取文件内容。本期用于本地封面，后续用于下载 WebDAV 封面。
    #[allow(dead_code)]
    async fn read_file(&self, path: &str) -> Result<Vec<u8>, StorageError>;

    /// 库根路径，用于展示。
    fn root(&self) -> &str;
}

/// 根据媒体库的存储类型选择后端。WebDAV 分支已预留。
pub fn backend_for(library: &Library) -> Result<Box<dyn StorageBackend>, StorageError> {
    match library.storage_type {
        StorageType::Local => Ok(Box::new(local::LocalStorage::new(library.path.clone()))),
        StorageType::WebDav => Ok(Box::new(webdav::WebDavStorage::new(
            library.path.clone(),
            library.webdav_username.clone(),
            library.webdav_password.clone(),
        ))),
    }
}
