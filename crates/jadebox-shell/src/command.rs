//! The plugin command API. Every shell command (other than the language
//! intrinsics) is a [`Command`] registered by name in a [`Registry`].

use crate::io::{Abort, Budget};
use jadebox_vfs::path::{is_within, resolve};
use jadebox_vfs::{DirEntry, Metadata, MountInfo, MountTable, Vfs, VfsError, VfsResult, WriteMode};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::sync::Arc;

/// Help text shown by `help` and in `status`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct CommandHelp {
    pub summary: String,
    pub usage: String,
}

impl CommandHelp {
    pub fn new(summary: &str, usage: &str) -> Self {
        CommandHelp { summary: summary.into(), usage: usage.into() }
    }
}

/// A shell command implemented as a plugin module.
pub trait Command: Send + Sync {
    /// Run the command and return its exit status (0..=255).
    fn run(&self, ctx: &mut CommandContext<'_>) -> i32;

    fn help(&self) -> CommandHelp {
        CommandHelp::default()
    }
}

/// Wrap a closure as a command.
pub struct FnCommand<F> {
    pub f: F,
    pub help: CommandHelp,
}

impl<F: Fn(&mut CommandContext<'_>) -> i32 + Send + Sync> Command for FnCommand<F> {
    fn run(&self, ctx: &mut CommandContext<'_>) -> i32 {
        (self.f)(ctx)
    }
    fn help(&self) -> CommandHelp {
        self.help.clone()
    }
}

pub fn command_fn<F>(summary: &str, usage: &str, f: F) -> Arc<dyn Command>
where
    F: Fn(&mut CommandContext<'_>) -> i32 + Send + Sync + 'static,
{
    Arc::new(FnCommand { f, help: CommandHelp::new(summary, usage) })
}

/// Services the host offers to plugins beyond the filesystem.
pub trait HostServices: Send + Sync {
    /// Call an external tool (e.g. `http_request`) on behalf of a plugin.
    fn call_tool(&self, tool: &str, args: serde_json::Value) -> Result<serde_json::Value, String> {
        let _ = args;
        Err(format!("tool `{}` is not available", tool))
    }
    fn now_ms(&self) -> u64;
    /// Whether an implementation for `tool` is registered.
    fn has_tool(&self, tool: &str) -> bool {
        let _ = tool;
        false
    }
}

/// Default host: wall clock, no tools.
pub struct NoHost;
impl HostServices for NoHost {
    fn now_ms(&self) -> u64 {
        use jadebox_vfs::Clock;
        jadebox_vfs::SystemClock.now_ms()
    }
}

/// A plugin's view of the filesystem: the mount table filtered by path
/// allowlists. `None` means unrestricted.
#[derive(Clone)]
pub struct FsView {
    mounts: Arc<MountTable>,
    read: Option<Arc<Vec<String>>>,
    write: Option<Arc<Vec<String>>>,
}

impl FsView {
    pub fn new(mounts: Arc<MountTable>, read: Option<Vec<String>>, write: Option<Vec<String>>) -> Self {
        FsView { mounts, read: read.map(Arc::new), write: write.map(Arc::new) }
    }

    pub fn unrestricted(mounts: Arc<MountTable>) -> Self {
        Self::new(mounts, None, None)
    }

    fn can_read(&self, p: &str) -> VfsResult<()> {
        match &self.read {
            Some(list) if !list.iter().any(|pre| is_within(p, pre)) => Err(VfsError::PermissionDenied(p.into())),
            _ => Ok(()),
        }
    }

    fn can_write(&self, p: &str) -> VfsResult<()> {
        match &self.write {
            Some(list) if !list.iter().any(|pre| is_within(p, pre)) => Err(VfsError::PermissionDenied(p.into())),
            _ => Ok(()),
        }
    }

    /// Directory listings may pass through ancestors of allowed paths (so `ls /` can show `/workspace`).
    fn can_list(&self, p: &str) -> VfsResult<()> {
        match &self.read {
            Some(list) if !list.iter().any(|pre| is_within(p, pre) || is_within(pre, p)) => Err(VfsError::PermissionDenied(p.into())),
            _ => Ok(()),
        }
    }

    pub fn stat(&self, p: &str) -> VfsResult<Metadata> {
        self.can_list(p)?;
        self.mounts.stat(p)
    }
    pub fn exists(&self, p: &str) -> bool {
        self.stat(p).is_ok()
    }
    pub fn read(&self, p: &str) -> VfsResult<Vec<u8>> {
        self.can_read(p)?;
        self.mounts.read(p)
    }
    pub fn read_to_string(&self, p: &str) -> VfsResult<String> {
        let b = self.read(p)?;
        String::from_utf8(b).map_err(|_| VfsError::Io(p.into(), "file is not valid UTF-8".into()))
    }
    pub fn write(&self, p: &str, data: &[u8], mode: WriteMode) -> VfsResult<()> {
        self.can_write(p)?;
        self.mounts.write(p, data, mode)
    }
    pub fn remove(&self, p: &str, recursive: bool) -> VfsResult<()> {
        self.can_write(p)?;
        if self.mounts.is_mount_root(p) {
            return Err(VfsError::PermissionDenied(format!("{} (mount point)", p)));
        }
        self.mounts.remove(p, recursive)
    }
    pub fn mkdir(&self, p: &str, recursive: bool) -> VfsResult<()> {
        self.can_write(p)?;
        self.mounts.mkdir(p, recursive)
    }
    pub fn list_dir(&self, p: &str) -> VfsResult<Vec<DirEntry>> {
        self.can_list(p)?;
        let entries = self.mounts.list_dir(p)?;
        Ok(match &self.read {
            None => entries,
            Some(list) => entries
                .into_iter()
                .filter(|e| {
                    let full = jadebox_vfs::path::join(p, &e.name);
                    list.iter().any(|pre| is_within(&full, pre) || is_within(pre, &full))
                })
                .collect(),
        })
    }
    pub fn rename(&self, from: &str, to: &str) -> VfsResult<()> {
        self.can_write(from)?;
        self.can_write(to)?;
        self.mounts.rename(from, to)
    }
    pub fn chmod(&self, p: &str, mode: u32) -> VfsResult<()> {
        self.can_write(p)?;
        self.mounts.chmod(p, mode)
    }
    pub fn is_mount_root(&self, p: &str) -> bool {
        self.mounts.is_mount_root(p)
    }
    pub fn mounts(&self) -> Vec<MountInfo> {
        self.mounts.info()
    }
    pub fn table(&self) -> &Arc<MountTable> {
        &self.mounts
    }
}

/// Everything a command can see while it runs.
pub struct CommandContext<'a> {
    /// `argv[0]` is the command name.
    pub argv: &'a [String],
    pub env: &'a BTreeMap<String, String>,
    pub cwd: &'a str,
    pub stdin: &'a mut dyn Read,
    pub stdout: &'a mut dyn Write,
    pub stderr: &'a mut dyn Write,
    pub fs: &'a FsView,
    pub budget: &'a Budget,
    pub host: &'a Arc<dyn HostServices>,
    /// External tools this command may call through `call_tool`.
    pub allowed_tools: &'a [String],
}

impl CommandContext<'_> {
    pub fn name(&self) -> &str {
        &self.argv[0]
    }
    /// Arguments after the command name.
    pub fn args(&self) -> &[String] {
        &self.argv[1..]
    }
    pub fn var(&self, k: &str) -> Option<&str> {
        self.env.get(k).map(|s| s.as_str())
    }
    /// Resolve a path argument against the working directory.
    pub fn path(&self, p: &str) -> VfsResult<String> {
        resolve(self.cwd, p)
    }
    /// Print `name: msg` to stderr and return 1.
    pub fn fail(&mut self, msg: impl std::fmt::Display) -> i32 {
        let _ = writeln!(self.stderr, "{}: {}", self.argv[0], msg);
        1
    }
    /// Print usage error and return 2.
    pub fn usage(&mut self, msg: impl std::fmt::Display) -> i32 {
        let _ = writeln!(self.stderr, "{}: {}", self.argv[0], msg);
        2
    }
    /// Check timeout / step limit / cancellation. Long-running commands should call this in loops.
    pub fn check(&self) -> Result<(), Abort> {
        self.budget.check()
    }
    /// Read all of stdin.
    pub fn read_stdin(&mut self) -> std::io::Result<Vec<u8>> {
        let mut v = Vec::new();
        self.stdin.read_to_end(&mut v)?;
        Ok(v)
    }
    /// Call an external tool, if this command was granted it in the config.
    pub fn call_tool(&self, tool: &str, args: serde_json::Value) -> Result<serde_json::Value, String> {
        if !self.allowed_tools.iter().any(|t| t == tool) {
            return Err(format!("command `{}` is not allowed to call tool `{}`", self.argv[0], tool));
        }
        self.host.call_tool(tool, args)
    }
}

/// A registered command and its capabilities.
#[derive(Clone)]
pub struct CommandEntry {
    pub name: String,
    /// Where it came from, e.g. `builtin:cat`, `wasm:/plugins/grep.wasm`, `host:sensor`.
    pub source: String,
    pub command: Arc<dyn Command>,
    pub fs_read: Option<Vec<String>>,
    pub fs_write: Option<Vec<String>>,
    pub tools: Vec<String>,
}

impl CommandEntry {
    pub fn new(name: &str, source: &str, command: Arc<dyn Command>) -> Self {
        CommandEntry { name: name.into(), source: source.into(), command, fs_read: None, fs_write: None, tools: Vec::new() }
    }
}

/// Description of a registered command (for `status` and `help`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CommandInfo {
    pub name: String,
    pub source: String,
    pub summary: String,
    pub usage: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fs_read: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fs_write: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub tools: Vec<String>,
}

/// Name → command table.
#[derive(Clone, Default)]
pub struct Registry {
    entries: BTreeMap<String, CommandEntry>,
}

impl Registry {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn insert(&mut self, e: CommandEntry) {
        self.entries.insert(e.name.clone(), e);
    }
    pub fn remove(&mut self, name: &str) -> Option<CommandEntry> {
        self.entries.remove(name)
    }
    pub fn get(&self, name: &str) -> Option<&CommandEntry> {
        self.entries.get(name)
    }
    pub fn contains(&self, name: &str) -> bool {
        self.entries.contains_key(name)
    }
    pub fn len(&self) -> usize {
        self.entries.len()
    }
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
    pub fn info(&self) -> Vec<CommandInfo> {
        self.entries
            .values()
            .map(|e| {
                let h = e.command.help();
                CommandInfo {
                    name: e.name.clone(),
                    source: e.source.clone(),
                    summary: h.summary,
                    usage: h.usage,
                    fs_read: e.fs_read.clone(),
                    fs_write: e.fs_write.clone(),
                    tools: e.tools.clone(),
                }
            })
            .collect()
    }
}
