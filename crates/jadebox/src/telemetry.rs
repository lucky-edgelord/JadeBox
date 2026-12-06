//! Telemetry counters and the `status` report.

use crate::sandbox::Inner;
use jadebox_shell::{CommandInfo, CommandStat, ShellOpts};
use jadebox_vfs::{MountInfo, PoolStats};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;

const RECENT: usize = 32;

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ToolStat {
    pub calls: u64,
    pub errors: u64,
    pub total_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CallRecord {
    pub tool: String,
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub duration_ms: u64,
    pub at_ms: u64,
    pub summary: String,
}

#[derive(Debug, Default)]
pub struct Telemetry {
    started_ms: AtomicU64,
    busy: AtomicBool,
    current: Mutex<Option<String>>,
    tools: Mutex<BTreeMap<String, ToolStat>>,
    recent: Mutex<VecDeque<CallRecord>>,
    bytes_read: AtomicU64,
    bytes_written: AtomicU64,
}

impl Telemetry {
    pub fn new(now: u64) -> Self {
        let t = Telemetry::default();
        t.started_ms.store(now, Ordering::Relaxed);
        t
    }

    pub fn reset(&self, now: u64) {
        self.started_ms.store(now, Ordering::Relaxed);
        self.tools.lock().unwrap().clear();
        self.recent.lock().unwrap().clear();
        self.bytes_read.store(0, Ordering::Relaxed);
        self.bytes_written.store(0, Ordering::Relaxed);
    }

    pub fn begin(&self, tool: &str) {
        self.busy.store(true, Ordering::Relaxed);
        *self.current.lock().unwrap() = Some(tool.to_string());
    }

    pub fn end(&self, tool: &str, error: Option<String>, ms: u64, now: u64, summary: String) {
        self.busy.store(false, Ordering::Relaxed);
        *self.current.lock().unwrap() = None;
        {
            let mut t = self.tools.lock().unwrap();
            let s = t.entry(tool.to_string()).or_default();
            s.calls += 1;
            s.total_ms += ms;
            if error.is_some() {
                s.errors += 1;
            }
        }
        if tool == "status" {
            return;
        }
        let mut r = self.recent.lock().unwrap();
        if r.len() >= RECENT {
            r.pop_front();
        }
        r.push_back(CallRecord { tool: tool.into(), ok: error.is_none(), error, duration_ms: ms, at_ms: now, summary });
    }

    pub fn add_read(&self, n: u64) {
        self.bytes_read.fetch_add(n, Ordering::Relaxed);
    }
    pub fn add_written(&self, n: u64) {
        self.bytes_written.fetch_add(n, Ordering::Relaxed);
    }
}

/// Resource usage against limits. Byte values are bytes; `limit: null` means unlimited.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ResourceStatus {
    pub cpus: u32,
    pub memory: PoolStats,
    pub disk: PoolStats,
    pub inodes: PoolStats,
    pub max_file_size: Option<u64>,
    pub max_output_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ShellStatus {
    pub cwd: String,
    pub last_exit_code: i32,
    pub env: BTreeMap<String, String>,
    pub functions: Vec<String>,
    pub options: ShellOpts,
    pub intrinsics: Vec<String>,
    pub commands: Vec<CommandInfo>,
    pub persistent: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CommandCounters {
    pub executed: u64,
    pub not_found: u64,
    pub plugin_crashes: u64,
    pub per_command: BTreeMap<String, CommandStat>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ToolsStatus {
    pub enabled: Vec<String>,
    /// Enabled tools whose implementation the host has not registered.
    pub missing_handlers: Vec<String>,
    pub stats: BTreeMap<String, ToolStat>,
}

/// Everything `status` reports.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Status {
    pub name: String,
    pub jadebox_version: String,
    pub now_ms: u64,
    pub uptime_ms: u64,
    pub busy: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub current_tool: Option<String>,
    pub resources: ResourceStatus,
    pub mounts: Vec<MountInfo>,
    pub shell: ShellStatus,
    pub tools: ToolsStatus,
    pub commands: CommandCounters,
    pub bytes_read: u64,
    pub bytes_written: u64,
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub recent_calls: Vec<CallRecord>,
}

pub(crate) fn collect(inner: &Inner, t: &Telemetry, enabled: Vec<String>, recent: bool) -> Status {
    let cfg = &inner.config;
    let now = inner.clock.now_ms();
    let rt = &inner.shell.rt;
    let mut functions: Vec<String> = inner.shell.functions.keys().cloned().collect();
    functions.sort();
    let missing_handlers = enabled
        .iter()
        .filter(|n| matches!(n.as_str(), "web_search" | "web_fetch" | "http_request") || cfg.tools.custom.contains_key(n.as_str()))
        .filter(|n| !rt.host_has_handler(n))
        .cloned()
        .collect();
    Status {
        name: cfg.name.clone(),
        jadebox_version: env!("CARGO_PKG_VERSION").into(),
        now_ms: now,
        uptime_ms: now.saturating_sub(t.started_ms.load(Ordering::Relaxed)),
        busy: t.busy.load(Ordering::Relaxed),
        current_tool: t.current.lock().unwrap().clone(),
        resources: ResourceStatus {
            cpus: cfg.resources.cpus,
            memory: inner.pools.memory.stats(),
            disk: inner.pools.disk.stats(),
            inodes: inner.pools.inodes.stats(),
            max_file_size: cfg.resources.max_file_size_mb.map(|m| m * 1024 * 1024),
            max_output_bytes: cfg.resources.max_output_kb * 1024,
        },
        mounts: inner.mounts.info(),
        shell: ShellStatus {
            cwd: inner.shell.cwd.clone(),
            last_exit_code: inner.shell.last_status,
            env: inner.shell.env(),
            functions,
            options: inner.shell.opts.clone(),
            intrinsics: rt.intrinsics.read().unwrap().iter().cloned().collect(),
            commands: rt.registry.read().unwrap().info(),
            persistent: cfg.shell.persistent,
        },
        tools: ToolsStatus { enabled, missing_handlers, stats: t.tools.lock().unwrap().clone() },
        commands: CommandCounters {
            executed: rt.stats.commands.load(Ordering::Relaxed),
            not_found: rt.stats.not_found.load(Ordering::Relaxed),
            plugin_crashes: rt.stats.plugin_panics.load(Ordering::Relaxed),
            per_command: rt.stats.per_command.lock().unwrap().clone(),
        },
        bytes_read: t.bytes_read.load(Ordering::Relaxed),
        bytes_written: t.bytes_written.load(Ordering::Relaxed),
        recent_calls: if recent { t.recent.lock().unwrap().iter().cloned().collect() } else { Vec::new() },
    }
}

/// Helper so `status` can ask whether a tool implementation exists.
pub(crate) trait HasHandler {
    fn host_has_handler(&self, name: &str) -> bool;
}

impl HasHandler for jadebox_shell::Runtime {
    fn host_has_handler(&self, name: &str) -> bool {
        self.host.has_tool(name)
    }
}
