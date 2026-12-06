//! JadeBox virtual filesystem.
//!
//! Every storage backend implements the [`Vfs`] trait on *mount-relative*
//! absolute paths (`/a/b`). The [`MountTable`] is itself a [`Vfs`] over
//! session-absolute paths and routes each call to the longest matching mount.
//! Paths are normalized lexically before they reach any driver, so `..` can
//! never escape a mount.

mod clock;
mod error;
#[cfg(all(feature = "host-fs", not(target_family = "wasm")))]
mod hostfs;
mod jsonfs;
mod memfs;
mod mount;
mod overlay;
pub mod path;
mod quota;

pub use clock::{Clock, FixedClock, FnClock, SystemClock};
pub use error::{VfsError, VfsResult};
#[cfg(all(feature = "host-fs", not(target_family = "wasm")))]
pub use hostfs::HostFs;
pub use jsonfs::{
    Encoding, FlushPolicy, JsonFs, Snapshot, SnapshotEntry, SnapshotSink, SNAPSHOT_SCHEMA_VERSION,
};
#[cfg(not(target_family = "wasm"))]
pub use jsonfs::HostFileSink;
pub use memfs::MemFs;
pub use mount::{snapshot_of, Mount, MountInfo, MountTable};
pub use overlay::OverlayFs;
pub use quota::{Pool, PoolStats, Quota};

use serde::{Deserialize, Serialize};

/// Kind of a filesystem node.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum NodeKind {
    File,
    Dir,
}

/// Metadata for a node.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Metadata {
    pub kind: NodeKind,
    pub mode: u32,
    pub size: u64,
    pub modified_epoch_ms: u64,
}

impl Metadata {
    pub fn is_dir(&self) -> bool {
        self.kind == NodeKind::Dir
    }
    pub fn is_file(&self) -> bool {
        self.kind == NodeKind::File
    }
    pub(crate) fn dir(mode: u32, mtime: u64) -> Self {
        Metadata { kind: NodeKind::Dir, mode, size: 0, modified_epoch_ms: mtime }
    }
}

/// One entry returned by [`Vfs::list_dir`]. Entries are sorted by name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DirEntry {
    pub name: String,
    pub metadata: Metadata,
}

/// How [`Vfs::write`] treats an existing file. Missing files are always
/// created (the parent directory must exist) except where noted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WriteMode {
    /// Replace the whole file atomically.
    Truncate,
    /// Append to the end of the file.
    Append,
    /// Fail with `AlreadyExists` if the file exists.
    CreateNew,
}

/// Space used by a drive.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Usage {
    pub bytes: u64,
    pub files: u64,
    pub dirs: u64,
}

/// Default permission bits.
pub const DEFAULT_FILE_MODE: u32 = 0o644;
pub const DEFAULT_DIR_MODE: u32 = 0o755;

/// The storage driver interface. All paths are normalized, absolute and
/// relative to the driver's own root (`/` is the drive root).
pub trait Vfs: Send + Sync {
    fn stat(&self, path: &str) -> VfsResult<Metadata>;
    fn read(&self, path: &str) -> VfsResult<Vec<u8>>;
    fn write(&self, path: &str, data: &[u8], mode: WriteMode) -> VfsResult<()>;
    fn remove(&self, path: &str, recursive: bool) -> VfsResult<()>;
    fn mkdir(&self, path: &str, recursive: bool) -> VfsResult<()>;
    fn list_dir(&self, path: &str) -> VfsResult<Vec<DirEntry>>;
    fn rename(&self, from: &str, to: &str) -> VfsResult<()>;

    /// Set permission bits (best effort; drivers may ignore).
    fn chmod(&self, _path: &str, _mode: u32) -> VfsResult<()> {
        Ok(())
    }
    /// Flush to the persistence target, if any.
    fn sync(&self) -> VfsResult<()> {
        Ok(())
    }
    /// Current space usage.
    fn usage(&self) -> Usage;
    /// Short driver name: `ram`, `json`, `host`, `overlay`.
    fn kind(&self) -> &'static str;
    /// True when there are changes not yet flushed to persistence.
    fn dirty(&self) -> bool {
        false
    }
    /// True if the path exists.
    fn exists(&self, path: &str) -> bool {
        self.stat(path).is_ok()
    }
}
