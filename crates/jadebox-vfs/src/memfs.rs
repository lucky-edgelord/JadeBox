//! RAM drive. A flat `BTreeMap` keyed by normalized path gives deterministic
//! ordering, so snapshots are byte-identical for identical contents.

use crate::path::{file_name, join, parent};
use crate::{
    Clock, DirEntry, Metadata, NodeKind, Quota, SystemClock, Usage, Vfs, VfsError, VfsResult, WriteMode,
    DEFAULT_DIR_MODE, DEFAULT_FILE_MODE,
};
use std::collections::BTreeMap;
use std::ops::Bound;
use std::sync::{Arc, RwLock};

#[derive(Debug, Clone)]
pub(crate) enum Content {
    Dir,
    File(Vec<u8>),
}

#[derive(Debug, Clone)]
pub(crate) struct Node {
    pub content: Content,
    pub mode: u32,
    pub mtime: u64,
}

impl Node {
    fn meta(&self) -> Metadata {
        match &self.content {
            Content::Dir => Metadata::dir(self.mode, self.mtime),
            Content::File(d) => Metadata { kind: NodeKind::File, mode: self.mode, size: d.len() as u64, modified_epoch_ms: self.mtime },
        }
    }
}

#[derive(Debug)]
pub(crate) struct Inner {
    pub nodes: BTreeMap<String, Node>,
    pub bytes: u64,
}

/// In-memory drive.
pub struct MemFs {
    pub(crate) inner: RwLock<Inner>,
    quota: Quota,
    clock: Arc<dyn Clock>,
}

impl Default for MemFs {
    fn default() -> Self {
        MemFs::new(Quota::unlimited(), Arc::new(SystemClock))
    }
}

/// Iterate keys strictly under `dir` (all depths).
fn descendants<'a>(nodes: &'a BTreeMap<String, Node>, dir: &str) -> impl Iterator<Item = (&'a String, &'a Node)> {
    let prefix = if dir == "/" { "/".to_string() } else { format!("{}/", dir) };
    let p2 = prefix.clone();
    nodes
        .range::<String, _>((Bound::Excluded(prefix.clone()), Bound::Unbounded))
        .take_while(move |(k, _)| k.starts_with(&p2))
        .filter(move |(k, _)| k.as_str() != "/")
}

impl MemFs {
    pub fn new(quota: Quota, clock: Arc<dyn Clock>) -> Self {
        let mut nodes = BTreeMap::new();
        nodes.insert("/".to_string(), Node { content: Content::Dir, mode: DEFAULT_DIR_MODE, mtime: clock.now_ms() });
        MemFs { inner: RwLock::new(Inner { nodes, bytes: 0 }), quota, clock }
    }

    pub fn quota(&self) -> &Quota {
        &self.quota
    }

    pub(crate) fn now(&self) -> u64 {
        self.clock.now_ms()
    }

    /// Insert a node directly (used when loading snapshots). Creates parents.
    pub(crate) fn insert_raw(&self, path: &str, content: Content, mode: u32, mtime: u64) -> VfsResult<()> {
        let mut g = self.inner.write().unwrap();
        let p = parent(path).to_string();
        if path != "/" {
            self.mkdir_all_locked(&mut g, &p, mtime)?;
        }
        let new_size = match &content {
            Content::File(d) => d.len() as u64,
            Content::Dir => 0,
        };
        let old = g.nodes.get(path).cloned();
        let old_size = match &old {
            Some(Node { content: Content::File(d), .. }) => d.len() as u64,
            _ => 0,
        };
        if let Content::File(_) = content {
            self.quota.check_file_size(path, new_size)?;
        }
        if new_size > old_size {
            self.quota.charge_bytes(path, g.bytes, new_size - old_size)?;
        } else {
            self.quota.release_bytes(old_size - new_size);
        }
        if old.is_none() {
            if let Err(e) = self.quota.charge_inode(path) {
                if new_size > old_size {
                    self.quota.release_bytes(new_size - old_size);
                }
                return Err(e);
            }
        }
        g.bytes = g.bytes + new_size - old_size;
        g.nodes.insert(path.to_string(), Node { content, mode, mtime });
        Ok(())
    }

    fn mkdir_all_locked(&self, g: &mut Inner, path: &str, mtime: u64) -> VfsResult<()> {
        let mut cur = String::new();
        for seg in path.split('/').filter(|s| !s.is_empty()) {
            cur.push('/');
            cur.push_str(seg);
            match g.nodes.get(&cur) {
                Some(Node { content: Content::Dir, .. }) => {}
                Some(_) => return Err(VfsError::NotDirectory(cur)),
                None => {
                    self.quota.charge_inode(&cur)?;
                    g.nodes.insert(cur.clone(), Node { content: Content::Dir, mode: DEFAULT_DIR_MODE, mtime });
                }
            }
        }
        Ok(())
    }

    fn require_parent_dir(g: &Inner, path: &str) -> VfsResult<()> {
        let p = parent(path);
        match g.nodes.get(p) {
            Some(Node { content: Content::Dir, .. }) => Ok(()),
            Some(_) => Err(VfsError::NotDirectory(p.to_string())),
            None => Err(VfsError::NotFound(p.to_string())),
        }
    }

    /// All nodes, in path order (for snapshots).
    pub(crate) fn export(&self) -> Vec<(String, Node)> {
        let g = self.inner.read().unwrap();
        g.nodes.iter().map(|(k, v)| (k.clone(), v.clone())).collect()
    }

    /// Release everything this drive charged (used on unmount / drop).
    fn release_all(&self) {
        let g = self.inner.read().unwrap();
        self.quota.release_bytes(g.bytes);
        self.quota.release_inodes(g.nodes.len().saturating_sub(1) as u64);
    }
}

impl Drop for MemFs {
    fn drop(&mut self) {
        self.release_all();
    }
}

impl Vfs for MemFs {
    fn stat(&self, path: &str) -> VfsResult<Metadata> {
        let g = self.inner.read().unwrap();
        g.nodes.get(path).map(Node::meta).ok_or_else(|| VfsError::NotFound(path.into()))
    }

    fn read(&self, path: &str) -> VfsResult<Vec<u8>> {
        let g = self.inner.read().unwrap();
        match g.nodes.get(path) {
            Some(Node { content: Content::File(d), .. }) => Ok(d.clone()),
            Some(_) => Err(VfsError::IsDirectory(path.into())),
            None => Err(VfsError::NotFound(path.into())),
        }
    }

    fn write(&self, path: &str, data: &[u8], mode: WriteMode) -> VfsResult<()> {
        if path == "/" {
            return Err(VfsError::IsDirectory(path.into()));
        }
        let now = self.now();
        let mut g = self.inner.write().unwrap();
        Self::require_parent_dir(&g, path)?;
        let (old_size, exists, file_mode) = match g.nodes.get(path) {
            Some(Node { content: Content::Dir, .. }) => return Err(VfsError::IsDirectory(path.into())),
            Some(Node { content: Content::File(d), mode, .. }) => (d.len() as u64, true, *mode),
            None => (0, false, DEFAULT_FILE_MODE),
        };
        if exists && mode == WriteMode::CreateNew {
            return Err(VfsError::AlreadyExists(path.into()));
        }
        let new_size = match mode {
            WriteMode::Append => old_size + data.len() as u64,
            _ => data.len() as u64,
        };
        self.quota.check_file_size(path, new_size)?;
        if new_size > old_size {
            self.quota.charge_bytes(path, g.bytes, new_size - old_size)?;
        }
        if !exists {
            if let Err(e) = self.quota.charge_inode(path) {
                if new_size > old_size {
                    self.quota.release_bytes(new_size - old_size);
                }
                return Err(e);
            }
        }
        if new_size < old_size {
            self.quota.release_bytes(old_size - new_size);
        }
        g.bytes = g.bytes + new_size - old_size;
        let content = match (mode, g.nodes.remove(path)) {
            (WriteMode::Append, Some(Node { content: Content::File(mut d), .. })) => {
                d.extend_from_slice(data);
                d
            }
            _ => data.to_vec(),
        };
        g.nodes.insert(path.to_string(), Node { content: Content::File(content), mode: file_mode, mtime: now });
        Ok(())
    }

    fn remove(&self, path: &str, recursive: bool) -> VfsResult<()> {
        if path == "/" {
            return Err(VfsError::PermissionDenied(path.into()));
        }
        let mut g = self.inner.write().unwrap();
        let node = g.nodes.get(path).ok_or_else(|| VfsError::NotFound(path.into()))?;
        if let Content::Dir = node.content {
            let kids: Vec<String> = descendants(&g.nodes, path).map(|(k, _)| k.clone()).collect();
            if !kids.is_empty() && !recursive {
                return Err(VfsError::NotEmpty(path.into()));
            }
            for k in kids {
                if let Some(Node { content: Content::File(d), .. }) = g.nodes.remove(&k) {
                    g.bytes -= d.len() as u64;
                    self.quota.release_bytes(d.len() as u64);
                }
                self.quota.release_inodes(1);
            }
        }
        if let Some(Node { content: Content::File(d), .. }) = g.nodes.remove(path) {
            g.bytes -= d.len() as u64;
            self.quota.release_bytes(d.len() as u64);
        }
        self.quota.release_inodes(1);
        Ok(())
    }

    fn mkdir(&self, path: &str, recursive: bool) -> VfsResult<()> {
        let now = self.now();
        let mut g = self.inner.write().unwrap();
        if let Some(n) = g.nodes.get(path) {
            return match (&n.content, recursive) {
                (Content::Dir, true) => Ok(()),
                _ => Err(VfsError::AlreadyExists(path.into())),
            };
        }
        if recursive {
            self.mkdir_all_locked(&mut g, path, now)
        } else {
            Self::require_parent_dir(&g, path)?;
            self.quota.charge_inode(path)?;
            g.nodes.insert(path.to_string(), Node { content: Content::Dir, mode: DEFAULT_DIR_MODE, mtime: now });
            Ok(())
        }
    }

    fn list_dir(&self, path: &str) -> VfsResult<Vec<DirEntry>> {
        let g = self.inner.read().unwrap();
        match g.nodes.get(path) {
            Some(Node { content: Content::Dir, .. }) => {}
            Some(_) => return Err(VfsError::NotDirectory(path.into())),
            None => return Err(VfsError::NotFound(path.into())),
        }
        let depth = if path == "/" { 1 } else { path.matches('/').count() + 1 };
        Ok(descendants(&g.nodes, path)
            .filter(|(k, _)| k.matches('/').count() == depth)
            .map(|(k, n)| DirEntry { name: file_name(k).to_string(), metadata: n.meta() })
            .collect())
    }

    fn rename(&self, from: &str, to: &str) -> VfsResult<()> {
        if from == "/" || to == "/" {
            return Err(VfsError::PermissionDenied("/".into()));
        }
        if from == to {
            return Ok(());
        }
        if crate::path::is_within(to, from) {
            return Err(VfsError::InvalidPath(to.into()));
        }
        let mut g = self.inner.write().unwrap();
        let src = g.nodes.get(from).cloned().ok_or_else(|| VfsError::NotFound(from.into()))?;
        Self::require_parent_dir(&g, to)?;
        match (g.nodes.get(to), &src.content) {
            (Some(Node { content: Content::Dir, .. }), _) => return Err(VfsError::AlreadyExists(to.into())),
            (Some(_), Content::Dir) => return Err(VfsError::NotDirectory(to.into())),
            (Some(Node { content: Content::File(d), .. }), _) => {
                let n = d.len() as u64;
                g.bytes -= n;
                self.quota.release_bytes(n);
                self.quota.release_inodes(1);
            }
            (None, _) => {}
        }
        let moved: Vec<String> = descendants(&g.nodes, from).map(|(k, _)| k.clone()).collect();
        let node = g.nodes.remove(from).unwrap();
        g.nodes.insert(to.to_string(), node);
        for k in moved {
            let n = g.nodes.remove(&k).unwrap();
            let rel = &k[from.len()..];
            g.nodes.insert(format!("{}{}", to, rel), n);
        }
        Ok(())
    }

    fn chmod(&self, path: &str, mode: u32) -> VfsResult<()> {
        let mut g = self.inner.write().unwrap();
        let n = g.nodes.get_mut(path).ok_or_else(|| VfsError::NotFound(path.into()))?;
        n.mode = mode & 0o7777;
        Ok(())
    }

    fn usage(&self) -> Usage {
        let g = self.inner.read().unwrap();
        let mut u = Usage { bytes: g.bytes, ..Default::default() };
        for (k, n) in &g.nodes {
            match n.content {
                Content::Dir if k != "/" => u.dirs += 1,
                Content::File(_) => u.files += 1,
                _ => {}
            }
        }
        u
    }

    fn kind(&self) -> &'static str {
        "ram"
    }
}

#[allow(dead_code)]
pub(crate) fn _join(d: &str, n: &str) -> String {
    join(d, n)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Pool;

    #[test]
    fn basic_ops() {
        let fs = MemFs::default();
        fs.mkdir("/a/b", true).unwrap();
        fs.write("/a/b/f.txt", b"hello", WriteMode::Truncate).unwrap();
        fs.write("/a/b/f.txt", b" world", WriteMode::Append).unwrap();
        assert_eq!(fs.read("/a/b/f.txt").unwrap(), b"hello world");
        assert!(matches!(fs.write("/nope/x", b"", WriteMode::Truncate), Err(VfsError::NotFound(_))));
        let names: Vec<_> = fs.list_dir("/a").unwrap().into_iter().map(|e| e.name).collect();
        assert_eq!(names, vec!["b"]);
        assert!(matches!(fs.remove("/a", false), Err(VfsError::NotEmpty(_))));
        fs.rename("/a", "/z").unwrap();
        assert_eq!(fs.read("/z/b/f.txt").unwrap(), b"hello world");
        fs.remove("/z", true).unwrap();
        assert_eq!(fs.usage(), Usage::default());
    }

    #[test]
    fn quotas() {
        let pool = Pool::new("memory", Some(10));
        let inodes = Pool::new("inodes", Some(3));
        let q = Quota { bytes: Some(pool.clone()), inodes: Some(inodes.clone()), drive_limit: None, max_file_size: Some(8) };
        let fs = MemFs::new(q, Arc::new(SystemClock));
        fs.write("/a", b"12345678", WriteMode::Truncate).unwrap();
        assert!(matches!(fs.write("/b", b"123", WriteMode::Truncate), Err(VfsError::QuotaExceeded(..))));
        assert!(matches!(fs.write("/a", b"9", WriteMode::Append), Err(VfsError::QuotaExceeded(..))));
        fs.write("/a", b"1", WriteMode::Truncate).unwrap();
        assert_eq!(pool.used(), 1);
        fs.write("/b", b"", WriteMode::Truncate).unwrap();
        fs.write("/c", b"", WriteMode::Truncate).unwrap();
        assert!(fs.write("/d", b"", WriteMode::Truncate).is_err());
        drop(fs);
        assert_eq!(pool.used(), 0);
        assert_eq!(inodes.used(), 0);
    }
}
