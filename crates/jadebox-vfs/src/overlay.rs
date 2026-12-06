//! Copy-on-write overlay: a writable [`MemFs`] upper layer over any read-only
//! lower layer. Deletions of lower entries are recorded as whiteouts.

use crate::memfs::MemFs;
use crate::path::{is_within, parent};
use crate::{DirEntry, Metadata, Usage, Vfs, VfsError, VfsResult, WriteMode};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, RwLock};

pub struct OverlayFs {
    upper: MemFs,
    lower: Arc<dyn Vfs>,
    whiteouts: RwLock<BTreeSet<String>>,
}

impl OverlayFs {
    pub fn new(upper: MemFs, lower: Arc<dyn Vfs>) -> Self {
        OverlayFs { upper, lower, whiteouts: RwLock::new(BTreeSet::new()) }
    }

    fn hidden(&self, path: &str) -> bool {
        let w = self.whiteouts.read().unwrap();
        w.iter().any(|p| is_within(path, p))
    }

    fn lower_visible(&self, path: &str) -> bool {
        !self.hidden(path) && self.lower.exists(path)
    }

    /// Make sure every ancestor directory of `path` exists in the upper layer.
    fn copy_up_dirs(&self, path: &str) -> VfsResult<()> {
        let p = parent(path);
        if p == "/" || self.upper.stat(p).map(|m| m.is_dir()).unwrap_or(false) {
            return Ok(());
        }
        match self.stat(p) {
            Ok(m) if m.is_dir() => self.upper.mkdir(p, true),
            Ok(_) => Err(VfsError::NotDirectory(p.into())),
            Err(e) => Err(e),
        }
    }

    fn unwhite(&self, path: &str) {
        let mut w = self.whiteouts.write().unwrap();
        if w.remove(path) {
            // Re-creating a deleted directory must not resurrect its old children.
            if let Ok(children) = self.lower.list_dir(path) {
                for c in children {
                    w.insert(crate::path::join(path, &c.name));
                }
            }
        }
    }

    /// Hide a lower-layer path (used when restoring an overlay from a snapshot).
    pub fn whiteout(&self, path: &str) {
        self.whiteouts.write().unwrap().insert(path.to_string());
    }

    pub fn lower(&self) -> &Arc<dyn Vfs> {
        &self.lower
    }

    /// The changes relative to the lower layer: upper files and whiteouts.
    pub fn diff(&self) -> (Vec<String>, Vec<String>) {
        let mut changed = Vec::new();
        let mut stack = vec!["/".to_string()];
        while let Some(d) = stack.pop() {
            if let Ok(es) = self.upper.list_dir(&d) {
                for e in es {
                    let p = crate::path::join(&d, &e.name);
                    if e.metadata.is_dir() {
                        stack.push(p);
                    } else {
                        changed.push(p);
                    }
                }
            }
        }
        changed.sort();
        (changed, self.whiteouts.read().unwrap().iter().cloned().collect())
    }
}

impl Vfs for OverlayFs {
    fn stat(&self, path: &str) -> VfsResult<Metadata> {
        if let Ok(m) = self.upper.stat(path) {
            return Ok(m);
        }
        if self.hidden(path) {
            return Err(VfsError::NotFound(path.into()));
        }
        self.lower.stat(path)
    }

    fn read(&self, path: &str) -> VfsResult<Vec<u8>> {
        match self.upper.read(path) {
            Err(VfsError::NotFound(_)) if !self.hidden(path) => self.lower.read(path),
            r => r,
        }
    }

    fn write(&self, path: &str, data: &[u8], mode: WriteMode) -> VfsResult<()> {
        if let Ok(m) = self.stat(path) {
            if m.is_dir() {
                return Err(VfsError::IsDirectory(path.into()));
            }
            if mode == WriteMode::CreateNew {
                return Err(VfsError::AlreadyExists(path.into()));
            }
        }
        self.copy_up_dirs(path)?;
        if mode == WriteMode::Append && !self.upper.exists(path) && self.lower_visible(path) {
            let mut base = self.lower.read(path)?;
            base.extend_from_slice(data);
            self.upper.write(path, &base, WriteMode::Truncate)?;
        } else {
            self.upper.write(path, data, mode)?;
        }
        self.unwhite(path);
        Ok(())
    }

    fn remove(&self, path: &str, recursive: bool) -> VfsResult<()> {
        let m = self.stat(path)?;
        if m.is_dir() && !recursive && !self.list_dir(path)?.is_empty() {
            return Err(VfsError::NotEmpty(path.into()));
        }
        if self.upper.exists(path) {
            self.upper.remove(path, true)?;
        }
        if self.lower.exists(path) {
            let mut w = self.whiteouts.write().unwrap();
            w.retain(|p| !is_within(p, path));
            w.insert(path.to_string());
        }
        Ok(())
    }

    fn mkdir(&self, path: &str, recursive: bool) -> VfsResult<()> {
        if let Ok(m) = self.stat(path) {
            return if m.is_dir() && recursive { Ok(()) } else { Err(VfsError::AlreadyExists(path.into())) };
        }
        if !recursive {
            match self.stat(parent(path)) {
                Ok(m) if m.is_dir() => {}
                Ok(_) => return Err(VfsError::NotDirectory(parent(path).into())),
                Err(e) => return Err(e),
            }
        }
        self.copy_up_dirs(path).or_else(|e| if recursive { Ok(()) } else { Err(e) })?;
        self.upper.mkdir(path, true)?;
        self.unwhite(path);
        Ok(())
    }

    fn list_dir(&self, path: &str) -> VfsResult<Vec<DirEntry>> {
        let m = self.stat(path)?;
        if !m.is_dir() {
            return Err(VfsError::NotDirectory(path.into()));
        }
        let mut merged: BTreeMap<String, DirEntry> = BTreeMap::new();
        if !self.hidden(path) {
            if let Ok(es) = self.lower.list_dir(path) {
                for e in es {
                    if !self.hidden(&crate::path::join(path, &e.name)) {
                        merged.insert(e.name.clone(), e);
                    }
                }
            }
        }
        if let Ok(es) = self.upper.list_dir(path) {
            for e in es {
                merged.insert(e.name.clone(), e);
            }
        }
        Ok(merged.into_values().collect())
    }

    fn rename(&self, from: &str, to: &str) -> VfsResult<()> {
        let m = self.stat(from)?;
        if m.is_dir() {
            // Copy the subtree up, then rename within the upper layer.
            fn copy_tree(fs: &OverlayFs, src: &str, dst: &str) -> VfsResult<()> {
                fs.mkdir(dst, true)?;
                for e in fs.list_dir(src)? {
                    let s = crate::path::join(src, &e.name);
                    let d = crate::path::join(dst, &e.name);
                    if e.metadata.is_dir() {
                        copy_tree(fs, &s, &d)?;
                    } else {
                        fs.write(&d, &fs.read(&s)?, WriteMode::Truncate)?;
                    }
                }
                Ok(())
            }
            if self.exists(to) {
                return Err(VfsError::AlreadyExists(to.into()));
            }
            copy_tree(self, from, to)?;
        } else {
            let data = self.read(from)?;
            self.write(to, &data, WriteMode::Truncate)?;
        }
        self.remove(from, true)
    }

    fn usage(&self) -> Usage {
        self.upper.usage()
    }

    fn kind(&self) -> &'static str {
        "overlay"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copy_on_write() {
        let lower = MemFs::default();
        lower.mkdir("/etc", false).unwrap();
        lower.write("/etc/conf", b"base", WriteMode::Truncate).unwrap();
        lower.write("/keep", b"k", WriteMode::Truncate).unwrap();
        let lower: Arc<dyn Vfs> = Arc::new(lower);
        let ov = OverlayFs::new(MemFs::default(), lower.clone());
        ov.write("/etc/conf", b"changed", WriteMode::Truncate).unwrap();
        assert_eq!(ov.read("/etc/conf").unwrap(), b"changed");
        assert_eq!(lower.read("/etc/conf").unwrap(), b"base");
        ov.remove("/keep", false).unwrap();
        assert!(!ov.exists("/keep"));
        assert!(lower.exists("/keep"));
        ov.write("/keep", b"new", WriteMode::Append).unwrap();
        assert_eq!(ov.read("/keep").unwrap(), b"new");
        let (changed, wh) = ov.diff();
        assert_eq!(changed, vec!["/etc/conf", "/keep"]);
        assert!(wh.is_empty());
        ov.remove("/etc", true).unwrap();
        assert!(ov.list_dir("/").unwrap().iter().all(|e| e.name != "etc"));
    }
}
