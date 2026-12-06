//! Mount table: routes absolute session paths to drives by longest prefix.

use crate::path::{file_name, is_within, join, normalize, parent};
use crate::{DirEntry, Metadata, Snapshot, SnapshotEntry, Usage, Vfs, VfsError, VfsResult, WriteMode, DEFAULT_DIR_MODE};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::sync::{Arc, RwLock};

/// A mounted drive.
#[derive(Clone)]
pub struct Mount {
    pub path: String,
    pub fs: Arc<dyn Vfs>,
    pub read_only: bool,
    /// Which resource pool the drive is charged to: `memory` or `disk`.
    pub pool: String,
    pub label: String,
}

/// Serializable description of a mount, for `status`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MountInfo {
    pub path: String,
    pub kind: String,
    pub label: String,
    pub read_only: bool,
    pub pool: String,
    pub usage: Usage,
    pub dirty: bool,
}

#[derive(Default)]
pub struct MountTable {
    mounts: RwLock<Vec<Mount>>,
}

impl MountTable {
    pub fn new() -> Self {
        Self::default()
    }

    /// Attach a drive at `path`. Fails if something is already mounted there.
    pub fn mount(&self, mut m: Mount) -> VfsResult<()> {
        m.path = normalize(&m.path);
        let mut g = self.mounts.write().unwrap();
        if g.iter().any(|x| x.path == m.path) {
            return Err(VfsError::AlreadyExists(m.path));
        }
        g.push(m);
        g.sort_by(|a, b| b.path.len().cmp(&a.path.len()).then(a.path.cmp(&b.path)));
        Ok(())
    }

    /// Detach the drive at `path`, syncing it first. Refuses if other mounts sit beneath it.
    pub fn unmount(&self, path: &str) -> VfsResult<Mount> {
        let path = normalize(path);
        let mut g = self.mounts.write().unwrap();
        if g.iter().any(|m| m.path != path && is_within(&m.path, &path)) {
            return Err(VfsError::NotEmpty(path));
        }
        let idx = g.iter().position(|m| m.path == path).ok_or_else(|| VfsError::NotFound(path.clone()))?;
        let m = g.remove(idx);
        m.fs.sync()?;
        Ok(m)
    }

    pub fn mounts(&self) -> Vec<Mount> {
        let mut v = self.mounts.read().unwrap().clone();
        v.sort_by(|a, b| a.path.cmp(&b.path));
        v
    }

    pub fn info(&self) -> Vec<MountInfo> {
        self.mounts()
            .into_iter()
            .map(|m| MountInfo {
                kind: m.fs.kind().to_string(),
                usage: m.fs.usage(),
                dirty: m.fs.dirty(),
                path: m.path,
                label: m.label,
                read_only: m.read_only,
                pool: m.pool,
            })
            .collect()
    }

    pub fn is_mount_root(&self, path: &str) -> bool {
        let p = normalize(path);
        self.mounts.read().unwrap().iter().any(|m| m.path == p)
    }

    pub fn get(&self, path: &str) -> Option<Mount> {
        let p = normalize(path);
        self.mounts.read().unwrap().iter().find(|m| m.path == p).cloned()
    }

    /// Find the mount for an absolute path and the path relative to it.
    pub fn resolve(&self, path: &str) -> VfsResult<(Mount, String)> {
        let g = self.mounts.read().unwrap();
        for m in g.iter() {
            if is_within(path, &m.path) {
                let rel = if m.path == "/" { path.to_string() } else { normalize(&path[m.path.len()..]) };
                return Ok((m.clone(), rel));
            }
        }
        Err(VfsError::NotFound(path.into()))
    }

    /// Names of mount points directly beneath `dir` (e.g. `mnt` for `/` when `/mnt/ram` is mounted).
    fn child_mount_names(&self, dir: &str) -> Vec<String> {
        let g = self.mounts.read().unwrap();
        let mut out = Vec::new();
        for m in g.iter() {
            if m.path != dir && is_within(&m.path, dir) {
                let rest = if dir == "/" { &m.path[1..] } else { &m.path[dir.len() + 1..] };
                if let Some(first) = rest.split('/').next() {
                    out.push(first.to_string());
                }
            }
        }
        out
    }

    /// True if some mount lives at or beneath `path` (so it must appear as a directory).
    fn is_mount_ancestor(&self, path: &str) -> bool {
        self.mounts.read().unwrap().iter().any(|m| is_within(&m.path, path))
    }

    fn writable(&self, path: &str) -> VfsResult<(Mount, String)> {
        let (m, rel) = self.resolve(path)?;
        if m.read_only {
            return Err(VfsError::ReadOnly(path.into()));
        }
        Ok((m, rel))
    }

    fn fix(path: &str, e: VfsError) -> VfsError {
        e.with_path(path)
    }

    /// Serialize the drive mounted at (or containing) `path` into a snapshot.
    pub fn snapshot(&self, path: &str, created_epoch_ms: u64) -> VfsResult<Snapshot> {
        let (m, rel) = self.resolve(&normalize(path))?;
        snapshot_of(m.fs.as_ref(), &rel, if m.label.is_empty() { &m.path } else { &m.label }, created_epoch_ms)
    }
}

/// Walk any drive (from `root`) into a snapshot. Paths in the snapshot are relative to `root`.
pub fn snapshot_of(fs: &dyn Vfs, root: &str, label: &str, created: u64) -> VfsResult<Snapshot> {
    let mut entries = BTreeMap::new();
    let m = fs.stat(root)?;
    if !m.is_dir() {
        return Err(VfsError::NotDirectory(root.into()));
    }
    entries.insert("/".to_string(), SnapshotEntry::Dir { mode: m.mode, modified_epoch_ms: m.modified_epoch_ms });
    let mut stack = vec![root.to_string()];
    while let Some(d) = stack.pop() {
        for e in fs.list_dir(&d)? {
            let full = join(&d, &e.name);
            let key = if root == "/" { full.clone() } else { normalize(&full[root.len()..]) };
            if e.metadata.is_dir() {
                entries.insert(key, SnapshotEntry::Dir { mode: e.metadata.mode, modified_epoch_ms: e.metadata.modified_epoch_ms });
                stack.push(full);
            } else {
                let data = fs.read(&full)?;
                entries.insert(key, SnapshotEntry::file(&data, e.metadata.mode, e.metadata.modified_epoch_ms));
            }
        }
    }
    Ok(Snapshot { schema_version: crate::SNAPSHOT_SCHEMA_VERSION, drive_label: label.into(), created_epoch_ms: created, entries })
}

impl Vfs for MountTable {
    fn stat(&self, path: &str) -> VfsResult<Metadata> {
        match self.resolve(path) {
            Ok((m, rel)) => match m.fs.stat(&rel) {
                Ok(md) => Ok(md),
                Err(VfsError::NotFound(_)) if self.is_mount_ancestor(path) => Ok(Metadata::dir(DEFAULT_DIR_MODE, 0)),
                Err(e) => Err(Self::fix(path, e)),
            },
            Err(_) if self.is_mount_ancestor(path) => Ok(Metadata::dir(DEFAULT_DIR_MODE, 0)),
            Err(e) => Err(e),
        }
    }

    fn read(&self, path: &str) -> VfsResult<Vec<u8>> {
        let (m, rel) = self.resolve(path)?;
        m.fs.read(&rel).map_err(|e| Self::fix(path, e))
    }

    fn write(&self, path: &str, data: &[u8], mode: WriteMode) -> VfsResult<()> {
        if self.is_mount_ancestor(path) {
            return Err(VfsError::IsDirectory(path.into()));
        }
        let (m, rel) = self.writable(path)?;
        // A parent that only exists as a synthesized mount ancestor is materialized.
        let p = parent(&rel);
        if p != "/" && m.fs.stat(p).is_err() && self.is_mount_ancestor(parent(path)) {
            m.fs.mkdir(p, true).map_err(|e| Self::fix(path, e))?;
        }
        m.fs.write(&rel, data, mode).map_err(|e| Self::fix(path, e))
    }

    fn remove(&self, path: &str, recursive: bool) -> VfsResult<()> {
        if self.is_mount_ancestor(path) {
            return Err(VfsError::PermissionDenied(format!("{} (mount point)", path)));
        }
        let (m, rel) = self.writable(path)?;
        m.fs.remove(&rel, recursive).map_err(|e| Self::fix(path, e))
    }

    fn mkdir(&self, path: &str, recursive: bool) -> VfsResult<()> {
        if self.is_mount_ancestor(path) {
            return if recursive { Ok(()) } else { Err(VfsError::AlreadyExists(path.into())) };
        }
        let (m, rel) = self.writable(path)?;
        let r = if !recursive && self.is_mount_ancestor(parent(path)) && m.fs.stat(parent(&rel)).is_err() {
            m.fs.mkdir(&rel, true)
        } else {
            m.fs.mkdir(&rel, recursive)
        };
        r.map_err(|e| Self::fix(path, e))
    }

    fn list_dir(&self, path: &str) -> VfsResult<Vec<DirEntry>> {
        let mut out: BTreeMap<String, DirEntry> = BTreeMap::new();
        let own = match self.resolve(path) {
            Ok((m, rel)) => m.fs.list_dir(&rel).map_err(|e| Self::fix(path, e)),
            Err(e) => Err(e),
        };
        match own {
            Ok(es) => out.extend(es.into_iter().map(|e| (e.name.clone(), e))),
            Err(VfsError::NotFound(_)) if self.is_mount_ancestor(path) => {}
            Err(e) => return Err(e),
        }
        for name in self.child_mount_names(path) {
            let md = self.stat(&join(path, &name)).unwrap_or(Metadata::dir(DEFAULT_DIR_MODE, 0));
            out.insert(name.clone(), DirEntry { name, metadata: md });
        }
        Ok(out.into_values().collect())
    }

    fn rename(&self, from: &str, to: &str) -> VfsResult<()> {
        if self.is_mount_ancestor(from) {
            return Err(VfsError::PermissionDenied(format!("{} (mount point)", from)));
        }
        let (ma, ra) = self.writable(from)?;
        let (mb, rb) = self.writable(to)?;
        if ma.path != mb.path {
            return Err(VfsError::CrossDevice(to.into()));
        }
        ma.fs.rename(&ra, &rb).map_err(|e| Self::fix(from, e))
    }

    fn chmod(&self, path: &str, mode: u32) -> VfsResult<()> {
        let (m, rel) = self.writable(path)?;
        m.fs.chmod(&rel, mode).map_err(|e| Self::fix(path, e))
    }

    fn sync(&self) -> VfsResult<()> {
        let mut first_err = None;
        for m in self.mounts() {
            if let Err(e) = m.fs.sync() {
                first_err.get_or_insert(e);
            }
        }
        first_err.map_or(Ok(()), Err)
    }

    fn usage(&self) -> Usage {
        self.mounts().iter().fold(Usage::default(), |mut a, m| {
            let u = m.fs.usage();
            a.bytes += u.bytes;
            a.files += u.files;
            a.dirs += u.dirs;
            a
        })
    }

    fn kind(&self) -> &'static str {
        "mounts"
    }
}

#[allow(dead_code)]
fn _unused(p: &str) -> &str {
    file_name(p)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::MemFs;

    fn table() -> MountTable {
        let t = MountTable::new();
        for (p, ro) in [("/", false), ("/mnt/ram", false), ("/ro", true)] {
            t.mount(Mount { path: p.into(), fs: Arc::new(MemFs::default()), read_only: ro, pool: "memory".into(), label: p.into() }).unwrap();
        }
        t
    }

    #[test]
    fn routing_and_synthesis() {
        let t = table();
        t.write("/mnt/ram/a.txt", b"x", WriteMode::Truncate).unwrap();
        assert_eq!(t.read("/mnt/ram/a.txt").unwrap(), b"x");
        let (m, rel) = t.resolve("/mnt/ram/a.txt").unwrap();
        assert_eq!((m.path.as_str(), rel.as_str()), ("/mnt/ram", "/a.txt"));
        assert!(t.stat("/mnt").unwrap().is_dir());
        let root: Vec<_> = t.list_dir("/").unwrap().into_iter().map(|e| e.name).collect();
        assert_eq!(root, vec!["mnt", "ro"]);
        assert!(matches!(t.write("/ro/x", b"", WriteMode::Truncate), Err(VfsError::ReadOnly(_))));
        assert!(t.remove("/mnt/ram", true).is_err());
        assert!(t.remove("/mnt", true).is_err());
        assert!(matches!(t.rename("/mnt/ram/a.txt", "/b"), Err(VfsError::CrossDevice(_))));
        // Errors carry the session path, not the mount-relative one.
        assert_eq!(t.read("/mnt/ram/zz").unwrap_err(), VfsError::NotFound("/mnt/ram/zz".into()));
    }

    #[test]
    fn traversal_cannot_escape() {
        let t = table();
        t.write("/mnt/ram/secret", b"s", WriteMode::Truncate).unwrap();
        let p = crate::path::resolve("/mnt/ram", "../../../mnt/ram/secret").unwrap();
        assert_eq!(p, "/mnt/ram/secret");
        let p = crate::path::resolve("/ro", "../../../../").unwrap();
        assert_eq!(p, "/");
    }

    #[test]
    fn snapshot_any_drive() {
        let t = table();
        t.mkdir("/mnt/ram/d", false).unwrap();
        t.write("/mnt/ram/d/f", b"hi", WriteMode::Truncate).unwrap();
        let s = t.snapshot("/mnt/ram", 0).unwrap();
        assert!(s.entries.contains_key("/d/f"));
    }
}
