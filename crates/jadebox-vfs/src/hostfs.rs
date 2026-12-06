//! Capability-gated host directory. Uses `cap-std`, which refuses `..` and
//! symlink escapes outside the pre-opened root at the OS level.

use crate::{DirEntry, Metadata, NodeKind, Quota, Usage, Vfs, VfsError, VfsResult, WriteMode, DEFAULT_DIR_MODE, DEFAULT_FILE_MODE};
use cap_std::ambient_authority;
use cap_std::fs::{Dir, OpenOptions};
use std::io::{ErrorKind, Write};
use std::sync::atomic::{AtomicU64, Ordering};

pub struct HostFs {
    root: Dir,
    quota: Quota,
    /// Bytes written through this mount minus bytes removed (growth since mount).
    growth: AtomicU64,
}

fn rel(path: &str) -> &str {
    let r = path.trim_start_matches('/');
    if r.is_empty() {
        "."
    } else {
        r
    }
}

fn map_err(path: &str, e: std::io::Error) -> VfsError {
    let p = path.to_string();
    match e.kind() {
        ErrorKind::NotFound => VfsError::NotFound(p),
        ErrorKind::AlreadyExists => VfsError::AlreadyExists(p),
        ErrorKind::PermissionDenied => VfsError::PermissionDenied(p),
        ErrorKind::IsADirectory => VfsError::IsDirectory(p),
        ErrorKind::NotADirectory => VfsError::NotDirectory(p),
        ErrorKind::DirectoryNotEmpty => VfsError::NotEmpty(p),
        ErrorKind::InvalidInput => VfsError::InvalidPath(p),
        _ => VfsError::Io(p, e.to_string()),
    }
}

fn meta(m: &cap_std::fs::Metadata) -> Metadata {
    let mtime = m
        .modified()
        .ok()
        .and_then(|t| t.into_std().duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    #[cfg(unix)]
    let mode = {
        use cap_std::fs::PermissionsExt;
        m.permissions().mode() & 0o7777
    };
    #[cfg(not(unix))]
    let mode = if m.is_dir() { DEFAULT_DIR_MODE } else { DEFAULT_FILE_MODE };
    let _ = (DEFAULT_DIR_MODE, DEFAULT_FILE_MODE);
    Metadata {
        kind: if m.is_dir() { NodeKind::Dir } else { NodeKind::File },
        mode,
        size: if m.is_dir() { 0 } else { m.len() },
        modified_epoch_ms: mtime,
    }
}

impl HostFs {
    /// Open `host_path` as the root of this drive.
    pub fn open(host_path: &std::path::Path, quota: Quota) -> VfsResult<Self> {
        let root = Dir::open_ambient_dir(host_path, ambient_authority()).map_err(|e| map_err(&host_path.display().to_string(), e))?;
        Ok(HostFs { root, quota, growth: AtomicU64::new(0) })
    }

    fn tree_size(&self, path: &str) -> u64 {
        match self.stat(path) {
            Ok(m) if m.is_dir() => self
                .list_dir(path)
                .map(|es| es.iter().map(|e| self.tree_size(&crate::path::join(path, &e.name))).sum())
                .unwrap_or(0),
            Ok(m) => m.size,
            Err(_) => 0,
        }
    }

    fn shrink(&self, n: u64) {
        self.quota.release_bytes(n);
        let _ = self.growth.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |g| Some(g.saturating_sub(n)));
    }
}

impl Vfs for HostFs {
    fn stat(&self, path: &str) -> VfsResult<Metadata> {
        self.root.metadata(rel(path)).map(|m| meta(&m)).map_err(|e| map_err(path, e))
    }

    fn read(&self, path: &str) -> VfsResult<Vec<u8>> {
        if self.stat(path)?.is_dir() {
            return Err(VfsError::IsDirectory(path.into()));
        }
        self.root.read(rel(path)).map_err(|e| map_err(path, e))
    }

    fn write(&self, path: &str, data: &[u8], mode: WriteMode) -> VfsResult<()> {
        let old = match self.stat(path) {
            Ok(m) if m.is_dir() => return Err(VfsError::IsDirectory(path.into())),
            Ok(m) => Some(m.size),
            Err(_) => None,
        };
        if old.is_some() && mode == WriteMode::CreateNew {
            return Err(VfsError::AlreadyExists(path.into()));
        }
        let old_size = old.unwrap_or(0);
        let new_size = if mode == WriteMode::Append { old_size + data.len() as u64 } else { data.len() as u64 };
        self.quota.check_file_size(path, new_size)?;
        if new_size > old_size {
            self.quota.charge_bytes(path, self.growth.load(Ordering::Relaxed), new_size - old_size)?;
            self.growth.fetch_add(new_size - old_size, Ordering::Relaxed);
        }
        let result = match mode {
            WriteMode::Append => {
                let mut o = OpenOptions::new();
                o.append(true).create(true);
                self.root.open_with(rel(path), &o).and_then(|mut f| f.write_all(data))
            }
            _ => {
                // Atomic replace: write a sibling temp file then rename over the target.
                let tmp = format!("{}.jadebox-tmp", rel(path));
                self.root.write(&tmp, data).and_then(|_| self.root.rename(&tmp, &self.root, rel(path)))
            }
        };
        match result {
            Ok(()) => {
                if new_size < old_size {
                    self.shrink(old_size - new_size);
                }
                Ok(())
            }
            Err(e) => {
                if new_size > old_size {
                    self.shrink(new_size - old_size);
                }
                Err(map_err(path, e))
            }
        }
    }

    fn remove(&self, path: &str, recursive: bool) -> VfsResult<()> {
        if path == "/" {
            return Err(VfsError::PermissionDenied(path.into()));
        }
        let m = self.stat(path)?;
        let size = self.tree_size(path);
        let r = if m.is_dir() {
            if recursive {
                self.root.remove_dir_all(rel(path))
            } else {
                self.root.remove_dir(rel(path))
            }
        } else {
            self.root.remove_file(rel(path))
        };
        r.map_err(|e| map_err(path, e))?;
        self.shrink(size);
        Ok(())
    }

    fn mkdir(&self, path: &str, recursive: bool) -> VfsResult<()> {
        if recursive {
            if let Ok(m) = self.stat(path) {
                return if m.is_dir() { Ok(()) } else { Err(VfsError::AlreadyExists(path.into())) };
            }
            self.root.create_dir_all(rel(path))
        } else {
            self.root.create_dir(rel(path))
        }
        .map_err(|e| map_err(path, e))
    }

    fn list_dir(&self, path: &str) -> VfsResult<Vec<DirEntry>> {
        let rd = self.root.read_dir(rel(path)).map_err(|e| map_err(path, e))?;
        let mut out = Vec::new();
        for ent in rd {
            let ent = ent.map_err(|e| map_err(path, e))?;
            let name = ent.file_name().to_string_lossy().into_owned();
            if let Ok(m) = ent.metadata() {
                out.push(DirEntry { name, metadata: meta(&m) });
            }
        }
        out.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(out)
    }

    fn rename(&self, from: &str, to: &str) -> VfsResult<()> {
        if self.stat(to).map(|m| m.is_dir()).unwrap_or(false) {
            return Err(VfsError::AlreadyExists(to.into()));
        }
        self.root.rename(rel(from), &self.root, rel(to)).map_err(|e| map_err(from, e))
    }

    #[cfg(unix)]
    fn chmod(&self, path: &str, mode: u32) -> VfsResult<()> {
        use cap_std::fs::PermissionsExt;
        self.root
            .set_permissions(rel(path), cap_std::fs::Permissions::from_mode(mode & 0o777))
            .map_err(|e| map_err(path, e))
    }

    fn usage(&self) -> Usage {
        // Walk (bounded) to report real usage.
        let mut u = Usage::default();
        let mut stack = vec!["/".to_string()];
        let mut seen = 0u32;
        while let Some(d) = stack.pop() {
            if let Ok(es) = self.list_dir(&d) {
                for e in es {
                    seen += 1;
                    if seen > 100_000 {
                        return u;
                    }
                    if e.metadata.is_dir() {
                        u.dirs += 1;
                        stack.push(crate::path::join(&d, &e.name));
                    } else {
                        u.files += 1;
                        u.bytes += e.metadata.size;
                    }
                }
            }
        }
        u
    }

    fn kind(&self) -> &'static str {
        "host"
    }
}

impl Drop for HostFs {
    fn drop(&mut self) {
        self.quota.release_bytes(self.growth.load(Ordering::Relaxed));
    }
}
