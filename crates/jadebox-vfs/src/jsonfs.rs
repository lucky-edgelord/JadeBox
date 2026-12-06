//! JSON-backed drive: a [`MemFs`] plus a snapshot format and a flush policy.
//!
//! UTF-8 files are stored as plain JSON strings, everything else as Base64,
//! so snapshots stay readable and diffable in Git.

use crate::memfs::{Content, MemFs};
use crate::{Clock, DirEntry, Metadata, Quota, Usage, Vfs, VfsError, VfsResult, WriteMode, DEFAULT_DIR_MODE, DEFAULT_FILE_MODE};
use base64::Engine;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

pub const SNAPSHOT_SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Encoding {
    Utf8,
    Base64,
}

/// One entry of a snapshot. Matches the documented schema:
/// `{"type":"file","mode":420,"modified_epoch_ms":0,"encoding":"utf8","content":"..."}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum SnapshotEntry {
    Dir {
        #[serde(default = "default_dir_mode")]
        mode: u32,
        #[serde(default)]
        modified_epoch_ms: u64,
    },
    File {
        #[serde(default = "default_file_mode")]
        mode: u32,
        #[serde(default)]
        modified_epoch_ms: u64,
        #[serde(default = "default_encoding")]
        encoding: Encoding,
        #[serde(default)]
        content: String,
    },
}

fn default_dir_mode() -> u32 {
    DEFAULT_DIR_MODE
}
fn default_file_mode() -> u32 {
    DEFAULT_FILE_MODE
}
fn default_encoding() -> Encoding {
    Encoding::Utf8
}

impl SnapshotEntry {
    /// Encode bytes, preferring UTF-8.
    pub fn file(data: &[u8], mode: u32, mtime: u64) -> Self {
        let (encoding, content) = match std::str::from_utf8(data) {
            Ok(s) => (Encoding::Utf8, s.to_string()),
            Err(_) => (Encoding::Base64, base64::engine::general_purpose::STANDARD.encode(data)),
        };
        SnapshotEntry::File { mode, modified_epoch_ms: mtime, encoding, content }
    }

    pub fn decode(&self) -> Result<Vec<u8>, String> {
        match self {
            SnapshotEntry::Dir { .. } => Err("directory has no content".into()),
            SnapshotEntry::File { encoding: Encoding::Utf8, content, .. } => Ok(content.as_bytes().to_vec()),
            SnapshotEntry::File { encoding: Encoding::Base64, content, .. } => base64::engine::general_purpose::STANDARD
                .decode(content.trim())
                .map_err(|e| format!("invalid base64: {}", e)),
        }
    }
}

/// A serialized drive.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    pub schema_version: u32,
    #[serde(default)]
    pub drive_label: String,
    #[serde(default)]
    pub created_epoch_ms: u64,
    #[serde(default)]
    pub entries: BTreeMap<String, SnapshotEntry>,
}

impl Snapshot {
    pub fn empty(label: &str, created: u64) -> Self {
        Snapshot { schema_version: SNAPSHOT_SCHEMA_VERSION, drive_label: label.into(), created_epoch_ms: created, entries: BTreeMap::new() }
    }
    pub fn from_json(s: &str) -> VfsResult<Self> {
        let snap: Snapshot = serde_json::from_str(s).map_err(|e| VfsError::Io("<snapshot>".into(), e.to_string()))?;
        if snap.schema_version != SNAPSHOT_SCHEMA_VERSION {
            return Err(VfsError::Io("<snapshot>".into(), format!("unsupported schema_version {}", snap.schema_version)));
        }
        Ok(snap)
    }
    pub fn to_json_pretty(&self) -> String {
        serde_json::to_string_pretty(self).expect("snapshot serializes")
    }

    /// Load into a fresh MemFs. Parent directories are created implicitly.
    pub fn load_into(&self, fs: &MemFs) -> VfsResult<()> {
        for (raw, entry) in &self.entries {
            let path = crate::path::normalize(raw);
            match entry {
                SnapshotEntry::Dir { mode, modified_epoch_ms } => {
                    fs.insert_raw(&path, Content::Dir, *mode, *modified_epoch_ms)?;
                }
                SnapshotEntry::File { mode, modified_epoch_ms, .. } => {
                    let data = entry.decode().map_err(|m| VfsError::Io(path.clone(), m))?;
                    fs.insert_raw(&path, Content::File(data), *mode, *modified_epoch_ms)?;
                }
            }
        }
        Ok(())
    }

    /// Serialize a MemFs.
    pub(crate) fn capture(fs: &MemFs, label: &str, created: u64) -> Self {
        let mut snap = Snapshot::empty(label, created);
        for (path, node) in fs.export() {
            let e = match node.content {
                Content::Dir => SnapshotEntry::Dir { mode: node.mode, modified_epoch_ms: node.mtime },
                Content::File(d) => SnapshotEntry::file(&d, node.mode, node.mtime),
            };
            snap.entries.insert(path, e);
        }
        snap
    }
}

/// When a JSON drive writes itself out.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum FlushPolicy {
    /// Only on explicit `sync()`.
    #[default]
    Manual,
    /// After every mutation (simple, but rewrites the whole file each time).
    OnWrite,
    /// When the sandbox shuts down (or the drive is dropped).
    OnExit,
}

/// Where a JSON drive is persisted.
pub trait SnapshotSink: Send + Sync {
    fn save(&self, json: &str) -> Result<(), String>;
}

/// Persist to a file on the host. The write is atomic (temp file + rename).
#[cfg(not(target_family = "wasm"))]
pub struct HostFileSink(pub std::path::PathBuf);

#[cfg(not(target_family = "wasm"))]
impl SnapshotSink for HostFileSink {
    fn save(&self, json: &str) -> Result<(), String> {
        let tmp = self.0.with_extension("json.tmp");
        if let Some(dir) = self.0.parent() {
            if !dir.as_os_str().is_empty() {
                std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
            }
        }
        std::fs::write(&tmp, json).map_err(|e| e.to_string())?;
        std::fs::rename(&tmp, &self.0).map_err(|e| e.to_string())
    }
}

/// JSON-backed drive.
pub struct JsonFs {
    mem: MemFs,
    label: String,
    created: u64,
    sink: Option<Box<dyn SnapshotSink>>,
    policy: FlushPolicy,
    dirty: AtomicBool,
}

impl JsonFs {
    pub fn new(label: &str, quota: Quota, clock: Arc<dyn Clock>, sink: Option<Box<dyn SnapshotSink>>, policy: FlushPolicy) -> Self {
        let created = clock.now_ms();
        JsonFs { mem: MemFs::new(quota, clock), label: label.into(), created, sink, policy, dirty: AtomicBool::new(false) }
    }

    /// Hydrate from a snapshot.
    pub fn from_snapshot(
        snap: &Snapshot,
        quota: Quota,
        clock: Arc<dyn Clock>,
        sink: Option<Box<dyn SnapshotSink>>,
        policy: FlushPolicy,
    ) -> VfsResult<Self> {
        let mut fs = JsonFs::new(&snap.drive_label, quota, clock, sink, policy);
        fs.created = snap.created_epoch_ms;
        snap.load_into(&fs.mem)?;
        Ok(fs)
    }

    pub fn snapshot(&self) -> Snapshot {
        Snapshot::capture(&self.mem, &self.label, self.created)
    }

    pub fn label(&self) -> &str {
        &self.label
    }

    fn touched<T>(&self, r: VfsResult<T>) -> VfsResult<T> {
        if r.is_ok() {
            self.dirty.store(true, Ordering::Relaxed);
            if self.policy == FlushPolicy::OnWrite {
                self.sync()?;
            }
        }
        r
    }
}

impl Drop for JsonFs {
    fn drop(&mut self) {
        if self.policy == FlushPolicy::OnExit && self.dirty() {
            let _ = self.sync();
        }
    }
}

impl Vfs for JsonFs {
    fn stat(&self, p: &str) -> VfsResult<Metadata> {
        self.mem.stat(p)
    }
    fn read(&self, p: &str) -> VfsResult<Vec<u8>> {
        self.mem.read(p)
    }
    fn write(&self, p: &str, d: &[u8], m: WriteMode) -> VfsResult<()> {
        self.touched(self.mem.write(p, d, m))
    }
    fn remove(&self, p: &str, r: bool) -> VfsResult<()> {
        self.touched(self.mem.remove(p, r))
    }
    fn mkdir(&self, p: &str, r: bool) -> VfsResult<()> {
        self.touched(self.mem.mkdir(p, r))
    }
    fn list_dir(&self, p: &str) -> VfsResult<Vec<DirEntry>> {
        self.mem.list_dir(p)
    }
    fn rename(&self, a: &str, b: &str) -> VfsResult<()> {
        self.touched(self.mem.rename(a, b))
    }
    fn chmod(&self, p: &str, m: u32) -> VfsResult<()> {
        self.touched(self.mem.chmod(p, m))
    }
    fn sync(&self) -> VfsResult<()> {
        if let Some(sink) = &self.sink {
            sink.save(&self.snapshot().to_json_pretty()).map_err(|m| VfsError::Io(format!("<{}>", self.label), m))?;
        }
        self.dirty.store(false, Ordering::Relaxed);
        Ok(())
    }
    fn usage(&self) -> Usage {
        self.mem.usage()
    }
    fn kind(&self) -> &'static str {
        "json"
    }
    fn dirty(&self) -> bool {
        self.dirty.load(Ordering::Relaxed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::FixedClock;

    #[test]
    fn round_trip_utf8_and_binary() {
        let clock: Arc<dyn Clock> = Arc::new(FixedClock::new(1_796_521_380_000));
        let fs = JsonFs::new("workspace", Quota::unlimited(), clock.clone(), None, FlushPolicy::Manual);
        fs.mkdir("/notes", false).unwrap();
        fs.write("/notes/todo.md", b"# Tasks\n- Build loader\n", WriteMode::Truncate).unwrap();
        fs.mkdir("/bin", false).unwrap();
        fs.write("/bin/x.wasm", b"\0asm\x0d\x00\x01\x00\xff", WriteMode::Truncate).unwrap();
        let json = fs.snapshot().to_json_pretty();
        assert!(json.contains("\"encoding\": \"utf8\""));
        assert!(json.contains("\"encoding\": \"base64\""));
        assert!(json.contains("# Tasks"));
        let snap = Snapshot::from_json(&json).unwrap();
        let fs2 = JsonFs::from_snapshot(&snap, Quota::unlimited(), clock, None, FlushPolicy::Manual).unwrap();
        assert_eq!(fs2.read("/bin/x.wasm").unwrap(), b"\0asm\x0d\x00\x01\x00\xff");
        // Deterministic: identical content and clock -> identical bytes.
        assert_eq!(fs2.snapshot().to_json_pretty(), json);
    }

    #[test]
    fn implicit_parents_and_spec_example() {
        let json = r#"{
          "schema_version": 1, "drive_label": "workspace", "created_epoch_ms": 1796521380000,
          "entries": {
            "/notes/todo.md": {"type":"file","mode":420,"modified_epoch_ms":1,"encoding":"utf8","content":"hi"},
            "/data.bin": {"type":"file","encoding":"base64","content":"AGFzbQ=="}
          }
        }"#;
        let snap = Snapshot::from_json(json).unwrap();
        let fs = JsonFs::from_snapshot(&snap, Quota::unlimited(), Arc::new(FixedClock::new(0)), None, FlushPolicy::Manual).unwrap();
        assert!(fs.stat("/notes").unwrap().is_dir());
        assert_eq!(fs.read("/data.bin").unwrap(), b"\0asm");
    }
}
