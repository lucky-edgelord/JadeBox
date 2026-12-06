use serde::{Deserialize, Serialize};

pub type VfsResult<T> = Result<T, VfsError>;

/// Filesystem errors. Each carries the path it concerns.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, Serialize, Deserialize)]
#[serde(tag = "kind", content = "detail", rename_all = "snake_case")]
pub enum VfsError {
    #[error("{0}: no such file or directory")]
    NotFound(String),
    #[error("{0}: already exists")]
    AlreadyExists(String),
    #[error("{0}: is a directory")]
    IsDirectory(String),
    #[error("{0}: not a directory")]
    NotDirectory(String),
    #[error("{0}: directory not empty")]
    NotEmpty(String),
    #[error("{0}: permission denied")]
    PermissionDenied(String),
    #[error("{0}: invalid path")]
    InvalidPath(String),
    #[error("{0}: read-only filesystem")]
    ReadOnly(String),
    #[error("{0}: quota exceeded ({1})")]
    QuotaExceeded(String, String),
    #[error("{0}: cannot move across mounts")]
    CrossDevice(String),
    #[error("{0}: {1}")]
    Io(String, String),
}

impl VfsError {
    /// Stable machine-readable name, used by the WIT interface and tool results.
    pub fn code(&self) -> &'static str {
        match self {
            VfsError::NotFound(_) => "not_found",
            VfsError::AlreadyExists(_) => "already_exists",
            VfsError::IsDirectory(_) => "is_directory",
            VfsError::NotDirectory(_) => "not_directory",
            VfsError::NotEmpty(_) => "not_empty",
            VfsError::PermissionDenied(_) => "permission_denied",
            VfsError::InvalidPath(_) => "invalid_path",
            VfsError::ReadOnly(_) => "read_only",
            VfsError::QuotaExceeded(..) => "quota_exceeded",
            VfsError::CrossDevice(_) => "cross_device",
            VfsError::Io(..) => "io_error",
        }
    }

    /// Replace the path the error refers to (used when mapping mount-relative
    /// paths back to session paths).
    pub fn with_path(self, p: &str) -> Self {
        let p = p.to_string();
        match self {
            VfsError::NotFound(_) => VfsError::NotFound(p),
            VfsError::AlreadyExists(_) => VfsError::AlreadyExists(p),
            VfsError::IsDirectory(_) => VfsError::IsDirectory(p),
            VfsError::NotDirectory(_) => VfsError::NotDirectory(p),
            VfsError::NotEmpty(_) => VfsError::NotEmpty(p),
            VfsError::PermissionDenied(_) => VfsError::PermissionDenied(p),
            VfsError::InvalidPath(_) => VfsError::InvalidPath(p),
            VfsError::ReadOnly(_) => VfsError::ReadOnly(p),
            VfsError::QuotaExceeded(_, w) => VfsError::QuotaExceeded(p, w),
            VfsError::CrossDevice(_) => VfsError::CrossDevice(p),
            VfsError::Io(_, m) => VfsError::Io(p, m),
        }
    }
}
