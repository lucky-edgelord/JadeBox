//! The single JSON document that defines a sandbox: resources, filesystem,
//! tools and shell. Every field has a default, so `{}` is a valid config
//! (one RAM drive at `/`, the five standard tools, and an empty shell).

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;

pub const CONFIG_VERSION: u32 = 1;

/// A complete JadeBox sandbox definition.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// Optional JSON Schema reference (ignored).
    #[serde(rename = "$schema", default, skip_serializing_if = "Option::is_none")]
    pub schema: Option<String>,
    /// Config format version. Currently 1.
    #[serde(default = "default_version")]
    pub version: u32,
    /// Human-readable name, reported by `status`.
    #[serde(default = "default_name")]
    pub name: String,
    #[serde(default)]
    pub resources: Resources,
    #[serde(default)]
    pub determinism: Determinism,
    #[serde(default)]
    pub filesystem: Filesystem,
    #[serde(default)]
    pub tools: Tools,
    #[serde(default)]
    pub shell: ShellConfig,
    /// Directory that relative host paths in this config are resolved against (set by `Config::from_file`).
    #[serde(skip)]
    #[schemars(skip)]
    pub base_dir: Option<PathBuf>,
}

fn default_version() -> u32 {
    CONFIG_VERSION
}
fn default_name() -> String {
    "jadebox".into()
}

impl Default for Config {
    fn default() -> Self {
        serde_json::from_str("{}").expect("empty config is valid")
    }
}

/// Container-style resource limits. `null` means unlimited.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Resources {
    /// Pipeline stages that may run in parallel. Longer pipelines run stage by stage (buffered).
    #[serde(default = "one")]
    pub cpus: u32,
    /// Memory budget in MiB: RAM drives, overlay upper layers, pipe buffers and captured output.
    #[serde(default)]
    pub memory_mb: Option<u64>,
    /// Disk budget in MiB for persistent drives (JSON and host mounts). Host drives count growth since mount.
    #[serde(default)]
    pub disk_mb: Option<u64>,
    /// Largest single file in MiB.
    #[serde(default)]
    pub max_file_size_mb: Option<u64>,
    /// Maximum number of files plus directories across all drives.
    #[serde(default)]
    pub max_inodes: Option<u64>,
    /// Captured stdout/stderr per tool call, in KiB (truncated beyond).
    #[serde(default = "default_output_kb")]
    pub max_output_kb: u64,
    /// Largest buffered pipe or command substitution, in MiB.
    #[serde(default = "default_pipe_mb")]
    pub max_pipe_buffer_mb: u64,
    /// Maximum function nesting depth in the shell.
    #[serde(default = "default_depth")]
    pub max_call_depth: u32,
    /// Default per-invocation memory cap for WebAssembly plugins, in MiB.
    #[serde(default = "default_plugin_mb")]
    pub plugin_memory_mb: u64,
    /// Default per-invocation fuel (instruction budget) for WebAssembly plugins. `null` = unlimited.
    #[serde(default)]
    pub plugin_fuel: Option<u64>,
}

fn one() -> u32 {
    1
}
fn default_output_kb() -> u64 {
    1024
}
fn default_pipe_mb() -> u64 {
    64
}
fn default_depth() -> u32 {
    200
}
fn default_plugin_mb() -> u64 {
    64
}

impl Default for Resources {
    fn default() -> Self {
        serde_json::from_str("{}").unwrap()
    }
}

/// Reproducibility controls (useful for agent training).
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Default)]
#[serde(deny_unknown_fields)]
pub struct Determinism {
    /// If set, the clock is frozen at this Unix time in milliseconds (file timestamps, `date`).
    #[serde(default)]
    pub clock_ms: Option<u64>,
    /// Seed for `$RANDOM`.
    #[serde(default)]
    pub random_seed: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Filesystem {
    /// Drives to mount. If no drive is mounted at `/`, an empty RAM drive is added there.
    #[serde(default)]
    pub mounts: Vec<MountSpec>,
}

impl Default for Filesystem {
    fn default() -> Self {
        Filesystem { mounts: Vec::new() }
    }
}

/// One mounted drive.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq)]
pub struct MountSpec {
    /// Absolute mount point, e.g. `/workspace`.
    pub path: String,
    #[serde(flatten)]
    pub drive: DriveSpec,
    #[serde(default)]
    pub read_only: bool,
    /// Size limit for this drive alone, in MiB.
    #[serde(default)]
    pub size_mb: Option<u64>,
    /// Files to create at startup, keyed by path relative to the mount root.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub files: BTreeMap<String, SeedFile>,
}

/// Drive backend.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum DriveSpec {
    /// In-memory drive, counted against `resources.memory_mb`.
    Ram,
    /// In-memory drive loaded from / saved to a JSON snapshot, counted against `resources.disk_mb`.
    Json {
        /// Host file holding the snapshot (created on first save if missing).
        #[serde(default)]
        source: Option<String>,
        /// Inline snapshot to start from (used when `source` is absent or does not exist yet).
        #[serde(default)]
        #[schemars(with = "Option<serde_json::Value>")]
        snapshot: Option<jadebox_vfs::Snapshot>,
        #[serde(default)]
        flush: Flush,
    },
    /// A directory on the host, confined with capability-based access. Native builds only.
    Host {
        /// Host directory path.
        source: String,
    },
    /// Copy-on-write layer: writes go to memory, the lower drive is never modified.
    Overlay {
        /// The read-only lower drive.
        lower: Box<LowerSpec>,
    },
}

/// Lower layer of an overlay.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq)]
pub struct LowerSpec {
    #[serde(flatten)]
    pub drive: DriveSpec,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub files: BTreeMap<String, SeedFile>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, PartialEq, Default)]
#[serde(rename_all = "snake_case")]
pub enum Flush {
    /// Only when `sync` / `save` is called.
    Manual,
    /// After every change.
    OnWrite,
    /// When the sandbox is dropped or closed.
    #[default]
    OnExit,
}

/// Initial file contents: a UTF-8 string, `{"base64": "..."}`, or `{"dir": true}`.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq)]
#[serde(untagged)]
pub enum SeedFile {
    Text(String),
    Base64 {
        base64: String,
        #[serde(default)]
        mode: Option<u32>,
    },
    Dir {
        dir: bool,
    },
    TextMode {
        text: String,
        #[serde(default)]
        mode: Option<u32>,
    },
}

/// Which tools the sandbox exposes. `bash`, `read`, `write`, `edit` and `delete` are on by default;
/// `status` is always on; the web tools must be enabled and need a host-provided implementation.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Tools {
    #[serde(default = "yes")]
    pub bash: bool,
    #[serde(default = "yes")]
    pub read: bool,
    #[serde(default = "yes")]
    pub write: bool,
    #[serde(default = "yes")]
    pub edit: bool,
    #[serde(default = "yes")]
    pub delete: bool,
    #[serde(default)]
    pub web_search: WebSearchPolicy,
    #[serde(default)]
    pub web_fetch: NetPolicy,
    #[serde(default)]
    pub http_request: HttpPolicy,
    /// Extra host-implemented tools, by name (enabled when listed).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub custom: BTreeMap<String, CustomTool>,
}

fn yes() -> bool {
    true
}

impl Default for Tools {
    fn default() -> Self {
        serde_json::from_str("{}").unwrap()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct WebSearchPolicy {
    #[serde(default)]
    pub enabled: bool,
    /// Upper bound on `max_results` requested by the caller.
    #[serde(default = "ten")]
    pub max_results: u32,
    /// Use a built-in implementation instead of a host-provided one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<Provider>,
}

fn ten() -> u32 {
    10
}

impl Default for WebSearchPolicy {
    fn default() -> Self {
        WebSearchPolicy { enabled: false, max_results: 10, provider: None }
    }
}

/// Network policy enforced by JadeBox before the host handler is called.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct NetPolicy {
    #[serde(default)]
    pub enabled: bool,
    /// If non-empty, only these domains (and their subdomains) may be contacted.
    #[serde(default)]
    pub allowed_domains: Vec<String>,
    /// Domains (and subdomains) that may never be contacted.
    #[serde(default)]
    pub blocked_domains: Vec<String>,
    /// Response bodies are truncated beyond this many bytes.
    #[serde(default = "default_net_bytes")]
    pub max_response_bytes: u64,
    /// Use a built-in implementation instead of a host-provided one (`web_fetch` only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<Provider>,
}

/// A built-in implementation of a web tool. JadeBox still applies the tool's policy.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq)]
#[serde(tag = "name", rename_all = "snake_case", deny_unknown_fields)]
pub enum Provider {
    /// Wikipedia: `web_search` searches articles, `web_fetch` returns an article as plain text.
    /// `web_fetch` then only accepts `*.wikipedia.org` URLs.
    Wikipedia {
        /// Wikipedia language edition, e.g. `en`, `de`, `ja`.
        #[serde(default = "default_lang")]
        language: String,
        /// Identify your harness, per the Wikimedia User-Agent policy: a name plus a URL or email,
        /// e.g. `"MyHarness/1.0 (https://example.com; ops@example.com)"`. Browsers send it as `Api-User-Agent`.
        #[serde(default)]
        user_agent: Option<String>,
    },
}

fn default_lang() -> String {
    "en".into()
}

impl Provider {
    pub fn name(&self) -> &'static str {
        match self {
            Provider::Wikipedia { .. } => "wikipedia",
        }
    }
}

fn default_net_bytes() -> u64 {
    1 << 20
}

impl Default for NetPolicy {
    fn default() -> Self {
        NetPolicy { enabled: false, allowed_domains: vec![], blocked_domains: vec![], max_response_bytes: 1 << 20, provider: None }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct HttpPolicy {
    #[serde(default)]
    pub enabled: bool,
    /// If non-empty, only these domains (and their subdomains) may be contacted.
    #[serde(default)]
    pub allowed_domains: Vec<String>,
    /// Domains (and subdomains) that may never be contacted.
    #[serde(default)]
    pub blocked_domains: Vec<String>,
    /// Response bodies are truncated beyond this many bytes.
    #[serde(default = "default_net_bytes")]
    pub max_response_bytes: u64,
    /// Allowed HTTP methods (upper case).
    #[serde(default = "default_methods")]
    pub allowed_methods: Vec<String>,
}

impl HttpPolicy {
    pub fn net(&self) -> NetPolicy {
        NetPolicy {
            enabled: self.enabled,
            allowed_domains: self.allowed_domains.clone(),
            blocked_domains: self.blocked_domains.clone(),
            max_response_bytes: self.max_response_bytes,
            provider: None,
        }
    }
}

fn default_methods() -> Vec<String> {
    ["GET", "HEAD", "POST", "PUT", "PATCH", "DELETE"].iter().map(|s| s.to_string()).collect()
}

impl Default for HttpPolicy {
    fn default() -> Self {
        serde_json::from_str("{}").unwrap()
    }
}

/// A custom host-implemented tool.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct CustomTool {
    /// Description shown to the model.
    #[serde(default)]
    pub description: String,
    /// JSON Schema for the tool input.
    #[serde(default = "empty_object_schema")]
    pub input_schema: serde_json::Value,
}

fn empty_object_schema() -> serde_json::Value {
    serde_json::json!({"type": "object"})
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ShellConfig {
    /// Initial working directory.
    #[serde(default = "root")]
    pub cwd: String,
    /// Initial exported environment.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// Shell commands to install. The shell starts with none.
    /// Each entry is a source string (`"builtin:grep"`, `"pack:coreutils"`, `"host:sensor"`, `"wasm:plugins/lint.wasm"`)
    /// or an object with a name, source and capabilities.
    #[serde(default)]
    pub commands: Vec<CommandSpec>,
    /// Language intrinsics to disable (e.g. `["eval", "source"]`).
    #[serde(default)]
    pub disable_intrinsics: Vec<String>,
    /// Keep variables, functions and cwd between `bash` calls.
    #[serde(default = "yes")]
    pub persistent: bool,
}

fn root() -> String {
    "/".into()
}

impl Default for ShellConfig {
    fn default() -> Self {
        serde_json::from_str("{}").unwrap()
    }
}

#[derive(Debug, Clone, Serialize, JsonSchema, PartialEq)]
#[serde(untagged)]
pub enum CommandSpec {
    Source(String),
    Full(CommandDef),
}

// Hand-written so that mistakes inside an object entry produce a precise error.
impl<'de> Deserialize<'de> for CommandSpec {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        use serde::de::Error;
        match serde_json::Value::deserialize(d)? {
            serde_json::Value::String(s) => Ok(CommandSpec::Source(s)),
            v @ serde_json::Value::Object(_) => serde_json::from_value(v).map(CommandSpec::Full).map_err(|e| D::Error::custom(format!("in shell.commands entry: {}", e))),
            _ => Err(D::Error::custom("shell.commands entries must be a source string or an object")),
        }
    }
}

/// A command with explicit capabilities.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct CommandDef {
    /// Name the command is invoked by. Defaults to the source's name.
    #[serde(default)]
    pub name: Option<String>,
    /// `builtin:NAME`, `pack:NAME`, `host:ID`, `wasm:HOST_PATH` or `wasm-vfs:/VFS/PATH`.
    pub source: String,
    /// Paths this command may read (and list). Omit for unrestricted.
    #[serde(default)]
    pub fs_read: Option<Vec<String>>,
    /// Paths this command may write. Omit for unrestricted.
    #[serde(default)]
    pub fs_write: Option<Vec<String>>,
    /// External tools this command may call (e.g. `["http_request"]`).
    #[serde(default)]
    pub tools: Vec<String>,
    /// WebAssembly only: memory cap in MiB (default `resources.plugin_memory_mb`).
    #[serde(default)]
    pub memory_mb: Option<u64>,
    /// WebAssembly only: fuel per invocation (default `resources.plugin_fuel`).
    #[serde(default)]
    pub fuel: Option<u64>,
    /// One-line description shown by `help` and `status` (overrides the module's own).
    #[serde(default)]
    pub summary: Option<String>,
    /// Usage line shown by `help NAME`.
    #[serde(default)]
    pub usage: Option<String>,
}

impl Config {
    /// Parse a config from JSON text.
    pub fn from_json(text: &str) -> Result<Config, crate::Error> {
        let cfg: Config = serde_json::from_str(text).map_err(|e| crate::Error::Config(e.to_string()))?;
        cfg.validate()?;
        Ok(cfg)
    }

    /// Load a config file; relative host paths resolve against its directory.
    #[cfg(not(target_family = "wasm"))]
    pub fn from_file(path: impl AsRef<std::path::Path>) -> Result<Config, crate::Error> {
        let p = path.as_ref();
        let text = std::fs::read_to_string(p).map_err(|e| crate::Error::Config(format!("{}: {}", p.display(), e)))?;
        let mut cfg = Config::from_json(&text)?;
        cfg.base_dir = p.parent().map(|d| d.to_path_buf());
        Ok(cfg)
    }

    pub fn to_json_pretty(&self) -> String {
        serde_json::to_string_pretty(self).expect("config serializes")
    }

    /// JSON Schema describing this config format.
    pub fn json_schema() -> serde_json::Value {
        serde_json::to_value(schemars::schema_for!(Config)).expect("schema serializes")
    }

    /// Check things serde cannot.
    pub fn validate(&self) -> Result<(), crate::Error> {
        let bad = |m: String| Err(crate::Error::Config(m));
        if self.version != CONFIG_VERSION {
            return bad(format!("unsupported config version {} (expected {})", self.version, CONFIG_VERSION));
        }
        if self.resources.cpus == 0 {
            return bad("resources.cpus must be at least 1".into());
        }
        let mut seen = std::collections::BTreeSet::new();
        for m in &self.filesystem.mounts {
            if !m.path.starts_with('/') {
                return bad(format!("mount path `{}` must be absolute", m.path));
            }
            let p = jadebox_vfs::path::normalize(&m.path);
            if !seen.insert(p.clone()) {
                return bad(format!("two drives are mounted at `{}`", p));
            }
        }
        if !self.shell.cwd.starts_with('/') {
            return bad(format!("shell.cwd `{}` must be absolute", self.shell.cwd));
        }
        for i in &self.shell.disable_intrinsics {
            if !jadebox_shell::intrinsics::NAMES.iter().any(|(n, _)| n == i) {
                return bad(format!("unknown intrinsic `{}` in shell.disable_intrinsics", i));
            }
        }
        for t in self.tools.custom.keys() {
            if crate::tools::STANDARD.contains(&t.as_str()) {
                return bad(format!("custom tool `{}` clashes with a standard tool", t));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_config_defaults() {
        let c = Config::from_json("{}").unwrap();
        assert_eq!(c.resources.cpus, 1);
        assert!(c.tools.bash && c.tools.read && !c.tools.web_fetch.enabled);
        assert!(c.shell.commands.is_empty());
    }

    #[test]
    fn full_config_parses() {
        let c = Config::from_json(
            r#"{
            "name": "edge", "resources": {"cpus": 2, "memory_mb": 64, "disk_mb": 128, "max_inodes": 1000},
            "determinism": {"clock_ms": 0, "random_seed": 7},
            "filesystem": {"mounts": [
                {"path": "/", "type": "ram", "files": {"etc/motd": "hello", "bin": {"dir": true}, "x.bin": {"base64": "AAE="}}},
                {"path": "/data", "type": "json", "flush": "manual"},
                {"path": "/ro", "type": "overlay", "lower": {"type": "ram", "files": {"a": "b"}}}
            ]},
            "tools": {"delete": false, "http_request": {"enabled": true, "allowed_domains": ["example.com"]}},
            "shell": {"cwd": "/", "commands": ["pack:coreutils", {"name": "g", "source": "builtin:grep", "fs_read": ["/data"]}]}
        }"#,
        )
        .unwrap();
        assert_eq!(c.filesystem.mounts.len(), 3);
        assert!(c.tools.http_request.enabled);
        assert!(Config::from_json(r#"{"tools": {"bogus": true}}"#).is_err());
        assert!(Config::from_json(r#"{"filesystem": {"mounts": [{"path": "rel", "type": "ram"}]}}"#).is_err());
        let schema = Config::json_schema();
        assert!(schema.to_string().contains("memory_mb"));
    }
}
