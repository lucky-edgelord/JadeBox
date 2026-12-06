//! The sandbox: builds drives, shell and tools from a [`Config`] and exposes
//! the tool API.

use crate::config::*;
use crate::telemetry::{Status, Telemetry};
use crate::tools::*;
use crate::Error;
use base64::Engine;
use jadebox_shell::{Command, CommandEntry, HostServices, Registry, Runtime, SavedShell, Shell, ShellLimits};
use jadebox_vfs::path::{normalize, parent, resolve};
use jadebox_vfs::{
    Clock, FixedClock, FlushPolicy, JsonFs, MemFs, Mount, MountTable, OverlayFs, Pool, Quota, Snapshot, SnapshotSink, SystemClock, Vfs, VfsError,
    WriteMode,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};

const MIB: u64 = 1024 * 1024;

/// A host-implemented tool (web search, HTTP, or anything custom).
/// Receives the validated tool input as JSON and returns the tool output as JSON.
pub trait ToolHandler: Send + Sync {
    fn call(&self, input: Value) -> Result<Value, String>;

    /// Like `call`, but may return a specific error code (default: `handler_error`).
    fn call_tool(&self, input: Value) -> ToolResult<Value> {
        self.call(input).map_err(|m| ToolError::new("handler_error", m))
    }
}

impl<F: Fn(Value) -> Result<Value, String> + Send + Sync> ToolHandler for F {
    fn call(&self, input: Value) -> Result<Value, String> {
        self(input)
    }
}

/// Options for loading a WebAssembly plugin.
#[derive(Debug, Clone)]
pub struct PluginOptions {
    pub name: String,
    pub memory_bytes: u64,
    pub fuel: Option<u64>,
}

/// Turns plugin bytes into a command (implemented by the `wasm` feature).
pub trait PluginLoader: Send + Sync {
    fn load(&self, bytes: &[u8], opts: &PluginOptions) -> Result<Arc<dyn Command>, String>;
}

/// Everything the host supplies that is not in the JSON config.
#[derive(Clone, Default)]
pub struct Bindings {
    pub handlers: BTreeMap<String, Arc<dyn ToolHandler>>,
    pub commands: BTreeMap<String, Arc<dyn Command>>,
    pub loader: Option<Arc<dyn PluginLoader>>,
    pub clock: Option<Arc<dyn Clock>>,
}

/// Builder for [`Sandbox`].
pub struct SandboxBuilder {
    config: Config,
    bindings: Bindings,
}

impl SandboxBuilder {
    /// Provide the implementation of `web_search`, `web_fetch`, `http_request` or a custom tool.
    pub fn tool(mut self, name: &str, handler: impl ToolHandler + 'static) -> Self {
        self.bindings.handlers.insert(name.into(), Arc::new(handler));
        self
    }
    /// Provide a command referenced in the config as `host:ID`.
    pub fn command(mut self, id: &str, cmd: Arc<dyn Command>) -> Self {
        self.bindings.commands.insert(id.into(), cmd);
        self
    }
    pub fn plugin_loader(mut self, l: Arc<dyn PluginLoader>) -> Self {
        self.bindings.loader = Some(l);
        self
    }
    pub fn clock(mut self, c: Arc<dyn Clock>) -> Self {
        self.bindings.clock = Some(c);
        self
    }
    pub fn build(self) -> Result<Sandbox, Error> {
        Sandbox::from_bindings(self.config, self.bindings)
    }
}

/// Serialized state of a whole sandbox: config, drive contents and shell state.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SandboxSnapshot {
    pub format: u32,
    pub config: Config,
    /// Contents of every non-host drive, keyed by mount path.
    pub drives: BTreeMap<String, Snapshot>,
    pub shell: SavedShell,
}

impl SandboxSnapshot {
    pub fn to_json(&self) -> String {
        serde_json::to_string(self).expect("snapshot serializes")
    }
    pub fn from_json(s: &str) -> Result<Self, Error> {
        serde_json::from_str(s).map_err(|e| Error::Config(format!("invalid sandbox snapshot: {}", e)))
    }
}

pub(crate) struct Pools {
    pub memory: Arc<Pool>,
    pub disk: Arc<Pool>,
    pub inodes: Arc<Pool>,
}

pub(crate) struct Inner {
    pub config: Config,
    pub mounts: Arc<MountTable>,
    pub shell: Shell,
    pub pools: Pools,
    pub clock: Arc<dyn Clock>,
}

/// Lets plugins call host tools (subject to the same policy as direct calls).
struct HostBridge {
    handlers: Arc<RwLock<BTreeMap<String, Arc<dyn ToolHandler>>>>,
    tools: Tools,
    clock: Arc<dyn Clock>,
}

impl HostServices for HostBridge {
    fn call_tool(&self, tool: &str, args: Value) -> Result<Value, String> {
        enabled(&self.tools, tool).map_err(|e| e.message)?;
        crate::web::check_policy(&self.tools, tool, &args).map_err(|e| e.message)?;
        let h = self.handlers.read().unwrap().get(tool).cloned().ok_or_else(|| format!("no implementation registered for `{}`", tool))?;
        h.call(args)
    }
    fn now_ms(&self) -> u64 {
        self.clock.now_ms()
    }
    fn has_tool(&self, tool: &str) -> bool {
        self.handlers.read().unwrap().contains_key(tool)
    }
}

fn enabled(t: &Tools, name: &str) -> ToolResult<()> {
    let on = match name {
        "bash" => t.bash,
        "read" => t.read,
        "write" => t.write,
        "edit" => t.edit,
        "delete" => t.delete,
        "status" => true,
        "web_search" => t.web_search.enabled,
        "web_fetch" => t.web_fetch.enabled,
        "http_request" => t.http_request.enabled,
        other => t.custom.contains_key(other),
    };
    if on {
        Ok(())
    } else if STANDARD.contains(&name) || t.custom.contains_key(name) {
        Err(ToolError::new("tool_disabled", format!("tool `{}` is not enabled in this sandbox", name)))
    } else {
        Err(ToolError::new("unknown_tool", format!("no tool named `{}`", name)))
    }
}

/// A configured sandbox. All methods take `&self`; calls on one sandbox are serialized.
pub struct Sandbox {
    bindings: Bindings,
    handlers: Arc<RwLock<BTreeMap<String, Arc<dyn ToolHandler>>>>,
    inner: Mutex<Inner>,
    cancel: Arc<AtomicBool>,
    telemetry: Arc<Telemetry>,
    initial: SandboxSnapshot,
    extra_commands: Mutex<Vec<CommandEntry>>,
}

impl Sandbox {
    /// Start building a sandbox from a config.
    pub fn builder(config: Config) -> SandboxBuilder {
        SandboxBuilder { config, bindings: Bindings::default() }
    }

    /// Build a sandbox with no host bindings.
    pub fn new(config: Config) -> Result<Sandbox, Error> {
        Self::builder(config).build()
    }

    /// Build from JSON config text.
    pub fn from_json(json: &str) -> Result<Sandbox, Error> {
        Self::new(Config::from_json(json)?)
    }

    pub fn from_bindings(config: Config, bindings: Bindings) -> Result<Sandbox, Error> {
        let mut bindings = bindings;
        #[cfg(feature = "wasm")]
        if bindings.loader.is_none() {
            bindings.loader = Some(Arc::new(crate::wasm_loader::WasmtimeLoader::new().map_err(Error::Build)?));
        }
        crate::providers::install(&config, &mut bindings);
        config.validate()?;
        let cancel = Arc::new(AtomicBool::new(false));
        let handlers = Arc::new(RwLock::new(bindings.handlers.clone()));
        let inner = build_inner(&config, &bindings, &handlers, cancel.clone(), None, false, &[])?;
        let telemetry = Arc::new(Telemetry::new(inner.clock.now_ms()));
        let mut sb = Sandbox {
            bindings,
            handlers,
            inner: Mutex::new(inner),
            cancel,
            telemetry,
            initial: SandboxSnapshot { format: 1, config: config.clone(), drives: BTreeMap::new(), shell: SavedShell::default() },
            extra_commands: Mutex::new(Vec::new()),
        };
        sb.initial = sb.snapshot()?;
        Ok(sb)
    }

    fn from_snapshot_with(bindings: Bindings, snap: &SandboxSnapshot, detach: bool) -> Result<Sandbox, Error> {
        let mut bindings = bindings;
        crate::providers::install(&snap.config, &mut bindings);
        let cancel = Arc::new(AtomicBool::new(false));
        let handlers = Arc::new(RwLock::new(bindings.handlers.clone()));
        let inner = build_inner(&snap.config, &bindings, &handlers, cancel.clone(), Some(snap), detach, &[])?;
        let telemetry = Arc::new(Telemetry::new(inner.clock.now_ms()));
        Ok(Sandbox {
            bindings,
            handlers,
            inner: Mutex::new(inner),
            cancel,
            telemetry,
            initial: snap.clone(),
            extra_commands: Mutex::new(Vec::new()),
        })
    }

    /// Rebuild a sandbox from a snapshot (drives are memory-only: JSON drives are not written back to their source files).
    pub fn from_snapshot(snap: &SandboxSnapshot, bindings: Bindings) -> Result<Sandbox, Error> {
        Self::from_snapshot_with(bindings, snap, true)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub fn config(&self) -> Config {
        self.lock().config.clone()
    }

    /// Request cancellation of the call currently running (safe from any thread).
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }

    /// Register or replace a tool implementation at runtime.
    pub fn set_tool_handler(&self, name: &str, h: Arc<dyn ToolHandler>) {
        self.handlers.write().unwrap().insert(name.into(), h);
    }

    /// Install a shell command at runtime (kept across `reset`/`restore`/`fork`).
    pub fn add_command(&self, entry: CommandEntry) {
        let inner = self.lock();
        inner.shell.rt.registry.write().unwrap().insert(entry.clone());
        drop(inner);
        let mut extra = self.extra_commands.lock().unwrap();
        extra.retain(|e| e.name != entry.name);
        extra.push(entry);
    }

    /// Remove a shell command.
    pub fn remove_command(&self, name: &str) -> bool {
        self.extra_commands.lock().unwrap().retain(|e| e.name != name);
        self.lock().shell.rt.registry.write().unwrap().remove(name).is_some()
    }

    // ------------------------------------------------------------ state management

    /// Capture drives (except host directories) and shell state.
    pub fn snapshot(&self) -> Result<SandboxSnapshot, Error> {
        let inner = self.lock();
        let mut drives = BTreeMap::new();
        let now = inner.clock.now_ms();
        for m in inner.mounts.mounts() {
            if m.fs.kind() == "host" {
                continue;
            }
            let snap = jadebox_vfs::snapshot_of(m.fs.as_ref(), "/", &m.label, now).map_err(|e| Error::Build(e.to_string()))?;
            drives.insert(m.path.clone(), snap);
        }
        Ok(SandboxSnapshot { format: 1, config: inner.config.clone(), drives, shell: inner.shell.save() })
    }

    /// Replace the whole state with a snapshot. JSON drives keep writing to their configured source.
    pub fn restore(&self, snap: &SandboxSnapshot) -> Result<(), Error> {
        let extra = self.extra_commands.lock().unwrap().clone();
        let inner = build_inner(&snap.config, &self.bindings, &self.handlers, self.cancel.clone(), Some(snap), false, &extra)?;
        *self.lock() = inner;
        Ok(())
    }

    /// Return to the state the sandbox had when it was created. Host directories are not reverted.
    pub fn reset(&self) -> Result<(), Error> {
        let snap = self.initial.clone();
        self.restore(&snap)?;
        self.telemetry.reset(self.lock().clock.now_ms());
        Ok(())
    }

    /// An independent copy of the current state, for parallel rollouts.
    /// The copy's drives live in memory only (JSON drives do not write back); host directories are shared.
    pub fn fork(&self) -> Result<Sandbox, Error> {
        let snap = self.snapshot()?;
        let extra = self.extra_commands.lock().unwrap().clone();
        let sb = Self::from_snapshot_with(self.bindings.clone(), &snap, true)?;
        *sb.handlers.write().unwrap() = self.handlers.read().unwrap().clone();
        for e in extra {
            sb.add_command(e);
        }
        Ok(sb)
    }

    /// Flush JSON drives to their persistence targets.
    pub fn sync(&self) -> Result<(), Error> {
        self.lock().mounts.sync().map_err(|e| Error::Build(e.to_string()))
    }

    /// Serialize the drive mounted at `mount_path` (the `mount --save` operation).
    pub fn export_drive(&self, mount_path: &str) -> Result<Snapshot, Error> {
        let inner = self.lock();
        let m = inner.mounts.get(mount_path).ok_or_else(|| Error::Build(format!("nothing is mounted at {}", mount_path)))?;
        jadebox_vfs::snapshot_of(m.fs.as_ref(), "/", &m.label, inner.clock.now_ms()).map_err(|e| Error::Build(e.to_string()))
    }

    /// Direct access to the mount table (for embedding code).
    pub fn mounts(&self) -> Arc<MountTable> {
        self.lock().mounts.clone()
    }

    // ------------------------------------------------------------ tool API

    /// Tool definitions (name, description, JSON Schema) for every enabled tool.
    pub fn tool_specs(&self) -> Vec<ToolSpec> {
        let cfg = self.lock().config.clone();
        let mut v = Vec::new();
        let mut add = |name: &str, schema: Value| {
            if enabled(&cfg.tools, name).is_ok() {
                v.push(ToolSpec { name: name.into(), description: description(name).into(), input_schema: schema });
            }
        };
        add("bash", schema::<BashInput>());
        add("read", schema::<ReadInput>());
        add("write", schema::<WriteInput>());
        add("edit", schema::<EditInput>());
        add("delete", schema::<DeleteInput>());
        add("status", schema::<StatusInput>());
        add("web_search", schema::<WebSearchInput>());
        add("web_fetch", schema::<WebFetchInput>());
        add("http_request", schema::<HttpRequestInput>());
        for (name, t) in &cfg.tools.custom {
            v.push(ToolSpec { name: name.clone(), description: t.description.clone(), input_schema: t.input_schema.clone() });
        }
        v
    }

    /// Names of enabled tools.
    pub fn enabled_tools(&self) -> Vec<String> {
        self.tool_specs().into_iter().map(|t| t.name).collect()
    }

    /// Call any tool with JSON input; returns JSON output. This is what the RPC server and the bindings use.
    pub fn call(&self, tool: &str, input: Value) -> ToolResult<Value> {
        fn parse<T: serde::de::DeserializeOwned>(v: Value) -> ToolResult<T> {
            serde_json::from_value(v).map_err(|e| ToolError::new("invalid_input", e.to_string()))
        }
        fn out<T: Serialize>(r: ToolResult<T>) -> ToolResult<Value> {
            r.map(|o| serde_json::to_value(o).expect("output serializes"))
        }
        let input = if input.is_null() { Value::Object(Default::default()) } else { input };
        match tool {
            "bash" => out(self.bash(parse(input)?)),
            "read" => out(self.read(parse(input)?)),
            "write" => out(self.write(parse(input)?)),
            "edit" => out(self.edit(parse(input)?)),
            "delete" => out(self.delete(parse(input)?)),
            "status" => {
                let i: StatusInput = parse(input)?;
                out(Ok(self.status_with(i.recent.unwrap_or(true))))
            }
            "web_search" | "web_fetch" | "http_request" => self.host_call_sync(tool, input),
            custom => self.host_call_sync(custom, input),
        }
    }

    fn handler(&self, name: &str) -> ToolResult<Arc<dyn ToolHandler>> {
        if let Some(h) = self.handlers.read().unwrap().get(name).cloned() {
            return Ok(h);
        }
        let cfg = self.lock().config.clone();
        Err(match crate::providers::provider_for(&cfg, name) {
            Some(p) => ToolError::new(
                "not_implemented",
                format!("tool `{}` uses the {} provider, which this build cannot run natively (enable the `{}` feature, or use the browser package)", name, p.name(), p.name()),
            ),
            None => ToolError::new("not_implemented", format!("tool `{}` is enabled but the host has not registered an implementation", name)),
        })
    }

    // ---- split flow for hosts whose tool implementations are asynchronous (e.g. the browser) ----

    /// True for tools whose implementation lives outside the sandbox (web tools and custom tools).
    pub fn is_host_tool(&self, tool: &str) -> bool {
        matches!(tool, "web_search" | "web_fetch" | "http_request") || self.lock().config.tools.custom.contains_key(tool)
    }

    /// Validate a host-tool call (enabled, input shape, policy) and return the normalized input
    /// to hand to the implementation. Failures are recorded in telemetry.
    pub fn host_call_prepare(&self, tool: &str, input: Value) -> ToolResult<Value> {
        let r = self.prepare_inner(tool, input);
        if let Err(e) = &r {
            let now = self.lock().clock.now_ms();
            self.telemetry.end(tool, Some(e.code.clone()), 0, now, String::new());
        }
        r
    }

    fn prepare_inner(&self, tool: &str, input: Value) -> ToolResult<Value> {
        let cfg = self.lock().config.clone();
        enabled(&cfg.tools, tool)?;
        let input = if input.is_null() { Value::Object(Default::default()) } else { input };
        fn typed<T: serde::de::DeserializeOwned + Serialize>(v: Value) -> ToolResult<T> {
            serde_json::from_value(v).map_err(|e| ToolError::new("invalid_input", e.to_string()))
        }
        let normalized = match tool {
            "web_search" => {
                let mut i: WebSearchInput = typed(input)?;
                let cap = cfg.tools.web_search.max_results;
                i.max_results = Some(i.max_results.unwrap_or(cap).min(cap));
                serde_json::to_value(i).unwrap()
            }
            "web_fetch" => serde_json::to_value(typed::<WebFetchInput>(input)?).unwrap(),
            "http_request" => {
                let mut i: HttpRequestInput = typed(input)?;
                i.method = i.method.to_uppercase();
                serde_json::to_value(i).unwrap()
            }
            _ => input,
        };
        crate::web::check_policy(&cfg.tools, tool, &normalized)?;
        Ok(normalized)
    }

    /// For a tool backed by a built-in provider: the HTTP GET the host should perform.
    pub fn provider_request(&self, tool: &str, prepared_input: &Value) -> ToolResult<Option<crate::providers::ProviderRequest>> {
        let cfg = self.lock().config.clone();
        match crate::providers::provider_for(&cfg, tool) {
            Some(p) => crate::providers::provider_request(p, tool, prepared_input).map(Some),
            None => Ok(None),
        }
    }

    /// For a tool backed by a built-in provider: turn the HTTP response into the raw tool output.
    pub fn provider_response(&self, tool: &str, prepared_input: &Value, status: u16, body: &str) -> ToolResult<Value> {
        let cfg = self.lock().config.clone();
        let p = crate::providers::provider_for(&cfg, tool).ok_or_else(|| ToolError::new("invalid_input", format!("`{}` has no provider", tool)))?;
        crate::providers::provider_response(p, tool, prepared_input, status, body)
    }

    /// Finish a host-tool call: validate the implementation's raw output, apply size limits and
    /// `save_to`, and record telemetry. Pass the implementation's error if it failed
    /// (use code `handler_error` for arbitrary failures).
    pub fn host_call_finish(&self, tool: &str, prepared_input: &Value, raw: ToolResult<Value>, duration_ms: u64) -> ToolResult<Value> {
        let summary = prepared_input.get("query").or_else(|| prepared_input.get("url")).and_then(|v| v.as_str()).unwrap_or(tool).to_string();
        let r = raw.and_then(|raw| self.finish_inner(tool, prepared_input, raw));
        let now = self.lock().clock.now_ms();
        self.telemetry.end(tool, r.as_ref().err().map(|e| e.code.clone()), duration_ms, now, summary);
        r
    }

    fn finish_inner(&self, tool: &str, input: &Value, raw: Value) -> ToolResult<Value> {
        let cfg = self.lock().config.clone();
        fn shape<T: serde::de::DeserializeOwned>(tool: &str, v: Value) -> ToolResult<T> {
            serde_json::from_value(v).map_err(|e| ToolError::new("handler_error", format!("implementation returned an invalid `{}` result: {}", tool, e)))
        }
        let save_to: Option<String> = input.get("save_to").and_then(|v| v.as_str()).map(|s| s.to_string());
        match tool {
            "web_search" => {
                let mut out: WebSearchOutput = shape(tool, raw)?;
                let n = input.get("max_results").and_then(|v| v.as_u64()).unwrap_or(cfg.tools.web_search.max_results as u64) as usize;
                out.results.truncate(n);
                Ok(serde_json::to_value(out).unwrap())
            }
            "web_fetch" => {
                let mut out: WebFetchOutput = shape(tool, raw)?;
                let max = cfg.tools.web_fetch.max_response_bytes as usize;
                if out.content.len() > max {
                    out.content = crate::web::truncate_utf8(&out.content, max);
                    out.truncated = true;
                }
                self.save_to(&save_to, out.content.as_bytes())?;
                Ok(serde_json::to_value(out).unwrap())
            }
            "http_request" => {
                let mut out: HttpRequestOutput = shape(tool, raw)?;
                let max = cfg.tools.http_request.max_response_bytes as usize;
                if out.body.len() > max {
                    out.body = crate::web::truncate_utf8(&out.body, max);
                    out.truncated = true;
                }
                self.save_to(&save_to, out.body.as_bytes())?;
                Ok(serde_json::to_value(out).unwrap())
            }
            _ => Ok(raw),
        }
    }

    fn track<T>(&self, tool: &str, summary: String, f: impl FnOnce() -> ToolResult<T>) -> ToolResult<T> {
        self.telemetry.begin(tool);
        let start = jadebox_shell::io::monotonic_ms();
        let r = f();
        let ms = match (start, jadebox_shell::io::monotonic_ms()) {
            (Some(a), Some(b)) => b.saturating_sub(a),
            _ => 0,
        };
        let now = self.lock().clock.now_ms();
        self.telemetry.end(tool, r.as_ref().err().map(|e| e.code.clone()), ms, now, summary);
        r
    }

    fn check_enabled(&self, tool: &str) -> ToolResult<()> {
        let t = self.lock().config.tools.clone();
        enabled(&t, tool)
    }

    /// Run shell code.
    pub fn bash(&self, input: BashInput) -> ToolResult<BashOutput> {
        let summary: String = input.command.chars().take(120).collect();
        self.track("bash", summary, || {
            self.check_enabled("bash")?;
            let mut inner = self.lock();
            let persistent = inner.config.shell.persistent;
            let saved = if persistent { None } else { Some(inner.shell.save()) };
            let r = inner.shell.run(&input.command, input.stdin.as_deref().unwrap_or("").as_bytes());
            let cwd = inner.shell.cwd.clone();
            if let Some(s) = saved {
                inner.shell.restore(&s);
            }
            Ok(BashOutput {
                stdout: r.stdout,
                stderr: r.stderr,
                exit_code: r.exit_code,
                cwd,
                stdout_truncated: r.stdout_truncated,
                stderr_truncated: r.stderr_truncated,
                aborted: r.aborted.map(|a| a.to_string()),
                duration_ms: r.duration_ms,
            })
        })
    }

    fn abs(&self, inner: &Inner, p: &str) -> ToolResult<String> {
        resolve(&inner.shell.cwd, p).map_err(ToolError::from)
    }

    /// Read a file.
    pub fn read(&self, input: ReadInput) -> ToolResult<ReadOutput> {
        self.track("read", input.path.clone(), || {
            self.check_enabled("read")?;
            let inner = self.lock();
            let path = self.abs(&inner, &input.path)?;
            let data = inner.mounts.read(&path)?;
            self.telemetry.add_read(data.len() as u64);
            let max = inner.config.resources.max_output_kb * 1024;
            let size = data.len() as u64;
            match String::from_utf8(data) {
                Err(e) => {
                    let bytes = e.into_bytes();
                    let truncated = bytes.len() as u64 > max * 3 / 4;
                    let slice = if truncated { &bytes[..(max * 3 / 4) as usize] } else { &bytes[..] };
                    Ok(ReadOutput {
                        path,
                        content: base64::engine::general_purpose::STANDARD.encode(slice),
                        encoding: "base64".into(),
                        size,
                        total_lines: 0,
                        start_line: 0,
                        end_line: 0,
                        truncated,
                    })
                }
                Ok(text) => {
                    let lines: Vec<&str> = text.split_inclusive('\n').collect();
                    let total = lines.len();
                    let start = input.offset.unwrap_or(1).max(1);
                    let mut content = String::new();
                    let mut end = start.saturating_sub(1);
                    let mut truncated = false;
                    for (i, l) in lines.iter().enumerate().skip(start - 1) {
                        if let Some(lim) = input.limit {
                            if i + 1 >= start + lim {
                                truncated = true;
                                break;
                            }
                        }
                        let piece = if input.line_numbers { format!("{:>6}\t{}", i + 1, l) } else { l.to_string() };
                        if content.len() + piece.len() > max as usize {
                            truncated = true;
                            break;
                        }
                        content.push_str(&piece);
                        end = i + 1;
                    }
                    if input.line_numbers && !content.is_empty() && !content.ends_with('\n') {
                        content.push('\n');
                    }
                    Ok(ReadOutput { path, content, encoding: "utf8".into(), size, total_lines: total, start_line: start.min(total.max(1)), end_line: end, truncated })
                }
            }
        })
    }

    /// Create or overwrite a file.
    pub fn write(&self, input: WriteInput) -> ToolResult<WriteOutput> {
        self.track("write", input.path.clone(), || {
            self.check_enabled("write")?;
            let inner = self.lock();
            let path = self.abs(&inner, &input.path)?;
            let data = match input.encoding.as_deref().unwrap_or("utf8") {
                "utf8" | "utf-8" | "text" => input.content.clone().into_bytes(),
                "base64" => base64::engine::general_purpose::STANDARD
                    .decode(input.content.trim())
                    .map_err(|e| ToolError::new("invalid_input", format!("invalid base64: {}", e)))?,
                other => return Err(ToolError::new("invalid_input", format!("unknown encoding `{}`", other))),
            };
            if inner.mounts.stat(&path).map(|m| m.is_dir()).unwrap_or(false) {
                return Err(VfsError::IsDirectory(path).into());
            }
            let created = !inner.mounts.exists(&path);
            if input.create_parents && parent(&path) != "/" {
                inner.mounts.mkdir(parent(&path), true)?;
            }
            inner.mounts.write(&path, &data, if input.append { WriteMode::Append } else { WriteMode::Truncate })?;
            self.telemetry.add_written(data.len() as u64);
            Ok(WriteOutput { path, bytes_written: data.len() as u64, created })
        })
    }

    /// Exact string replacement.
    pub fn edit(&self, input: EditInput) -> ToolResult<EditOutput> {
        self.track("edit", input.path.clone(), || {
            self.check_enabled("edit")?;
            let inner = self.lock();
            let path = self.abs(&inner, &input.path)?;
            let existing = match inner.mounts.read(&path) {
                Ok(d) => Some(String::from_utf8(d).map_err(|_| ToolError::new("binary_file", format!("{} is not a UTF-8 text file", path)))?),
                Err(VfsError::NotFound(_)) => None,
                Err(e) => return Err(e.into()),
            };
            let (before, after, count) = match (existing, input.old_string.is_empty()) {
                (None, true) => {
                    if parent(&path) != "/" {
                        inner.mounts.mkdir(parent(&path), true)?;
                    }
                    (String::new(), input.new_string.clone(), 1)
                }
                (None, false) => return Err(ToolError::new("not_found", format!("{}: no such file", path))),
                (Some(cur), true) if cur.is_empty() => (cur, input.new_string.clone(), 1),
                (Some(_), true) => return Err(ToolError::new("invalid_input", "old_string is empty but the file already has content")),
                (Some(cur), false) => {
                    if input.old_string == input.new_string {
                        return Err(ToolError::new("invalid_input", "old_string and new_string are identical"));
                    }
                    let n = cur.matches(input.old_string.as_str()).count();
                    if n == 0 {
                        return Err(ToolError::new("no_match", format!("old_string was not found in {}", path)));
                    }
                    if n > 1 && !input.replace_all {
                        return Err(ToolError::new(
                            "ambiguous_match",
                            format!("old_string matches {} times in {}; add surrounding context or set replace_all", n, path),
                        ));
                    }
                    let next = if input.replace_all { cur.replace(&input.old_string, &input.new_string) } else { cur.replacen(&input.old_string, &input.new_string, 1) };
                    (cur, next, n)
                }
            };
            inner.mounts.write(&path, after.as_bytes(), WriteMode::Truncate)?;
            self.telemetry.add_written(after.len() as u64);
            let diff = similar::TextDiff::from_lines(&before, &after).unified_diff().context_radius(3).header(&path, &path).to_string();
            Ok(EditOutput { path, replacements: if input.replace_all { count } else { 1 }, diff })
        })
    }

    /// Delete a file or directory.
    pub fn delete(&self, input: DeleteInput) -> ToolResult<DeleteOutput> {
        self.track("delete", input.path.clone(), || {
            self.check_enabled("delete")?;
            let inner = self.lock();
            let path = self.abs(&inner, &input.path)?;
            if path == "/" || inner.mounts.is_mount_root(&path) {
                return Err(ToolError::new("permission_denied", format!("{} is a mount point and cannot be deleted", path)));
            }
            match inner.mounts.stat(&path) {
                Err(VfsError::NotFound(_)) if input.force => Ok(DeleteOutput { path, deleted: false }),
                Err(e) => Err(e.into()),
                Ok(_) => {
                    inner.mounts.remove(&path, input.recursive)?;
                    Ok(DeleteOutput { path, deleted: true })
                }
            }
        })
    }

    /// Full state and telemetry.
    pub fn status(&self) -> Status {
        self.status_with(true)
    }

    fn status_with(&self, recent: bool) -> Status {
        let s = {
            let inner = self.lock();
            let tools = self.tool_specs_from(&inner.config);
            crate::telemetry::collect(&inner, &self.telemetry, tools, recent)
        };
        let now = self.lock().clock.now_ms();
        self.telemetry.end("status", None, 0, now, String::new());
        s
    }

    fn tool_specs_from(&self, cfg: &Config) -> Vec<String> {
        let mut v: Vec<String> = STANDARD.iter().filter(|t| enabled(&cfg.tools, t).is_ok()).map(|s| s.to_string()).collect();
        v.extend(cfg.tools.custom.keys().cloned());
        v
    }

    fn save_to(&self, path: &Option<String>, data: &[u8]) -> ToolResult<()> {
        if let Some(p) = path {
            let inner = self.lock();
            let abs = self.abs(&inner, p)?;
            if parent(&abs) != "/" {
                inner.mounts.mkdir(parent(&abs), true)?;
            }
            inner.mounts.write(&abs, data, WriteMode::Truncate)?;
        }
        Ok(())
    }

    /// Run a host tool synchronously through its registered implementation.
    fn host_call_sync(&self, tool: &str, input: Value) -> ToolResult<Value> {
        let start = jadebox_shell::io::monotonic_ms();
        let prepared = self.host_call_prepare(tool, input)?;
        let h = match self.handler(tool) {
            Ok(h) => h,
            Err(e) => {
                let now = self.lock().clock.now_ms();
                self.telemetry.end(tool, Some(e.code.clone()), 0, now, String::new());
                return Err(e);
            }
        };
        self.telemetry.begin(tool);
        let raw = h.call_tool(prepared.clone());
        let ms = match (start, jadebox_shell::io::monotonic_ms()) {
            (Some(a), Some(b)) => b.saturating_sub(a),
            _ => 0,
        };
        self.host_call_finish(tool, &prepared, raw, ms)
    }

    fn typed_host_call<I: Serialize, O: serde::de::DeserializeOwned>(&self, tool: &str, input: I) -> ToolResult<O> {
        let v = self.host_call_sync(tool, serde_json::to_value(input).unwrap())?;
        serde_json::from_value(v).map_err(|e| ToolError::new("handler_error", e.to_string()))
    }

    /// Web search via the host implementation or built-in provider.
    pub fn web_search(&self, input: WebSearchInput) -> ToolResult<WebSearchOutput> {
        self.typed_host_call("web_search", input)
    }

    /// Fetch a URL via the host implementation or built-in provider.
    pub fn web_fetch(&self, input: WebFetchInput) -> ToolResult<WebFetchOutput> {
        self.typed_host_call("web_fetch", input)
    }

    /// HTTP request via the host implementation.
    pub fn http_request(&self, input: HttpRequestInput) -> ToolResult<HttpRequestOutput> {
        self.typed_host_call("http_request", input)
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        // JSON drives with `on_exit` flush when dropped; flush the rest explicitly too.
        let inner = self.lock();
        for m in inner.mounts.mounts() {
            if m.fs.dirty() {
                let _ = m.fs.sync();
            }
        }
    }
}

// ---------------------------------------------------------------- building

fn quota(pool: &Arc<Pool>, inodes: &Arc<Pool>, size_mb: Option<u64>, res: &Resources) -> Quota {
    Quota { bytes: Some(pool.clone()), inodes: Some(inodes.clone()), drive_limit: size_mb.map(|m| m * MIB), max_file_size: res.max_file_size_mb.map(|m| m * MIB) }
}

#[cfg_attr(target_family = "wasm", allow(dead_code))]
fn host_path(cfg: &Config, p: &str) -> std::path::PathBuf {
    let pb = std::path::PathBuf::from(p);
    match (&cfg.base_dir, pb.is_absolute()) {
        (Some(base), false) => base.join(pb),
        _ => pb,
    }
}

fn seed(fs: &dyn Vfs, files: &BTreeMap<String, SeedFile>) -> Result<(), Error> {
    for (rel, f) in files {
        let p = normalize(&format!("/{}", rel));
        let err = |e: VfsError| Error::Build(format!("seeding {}: {}", rel, e));
        if let SeedFile::Dir { .. } = f {
            fs.mkdir(&p, true).map_err(err)?;
            continue;
        }
        if parent(&p) != "/" {
            fs.mkdir(parent(&p), true).map_err(err)?;
        }
        let (data, mode) = match f {
            SeedFile::Text(t) => (t.clone().into_bytes(), None),
            SeedFile::TextMode { text, mode } => (text.clone().into_bytes(), *mode),
            SeedFile::Base64 { base64: b, mode } => (
                base64::engine::general_purpose::STANDARD.decode(b.trim()).map_err(|e| Error::Build(format!("seeding {}: invalid base64: {}", rel, e)))?,
                *mode,
            ),
            SeedFile::Dir { .. } => unreachable!(),
        };
        fs.write(&p, &data, WriteMode::Truncate).map_err(err)?;
        if let Some(m) = mode {
            fs.chmod(&p, m).map_err(err)?;
        }
    }
    Ok(())
}

#[cfg_attr(target_family = "wasm", allow(dead_code))]
struct NoSink;
impl SnapshotSink for NoSink {
    fn save(&self, _: &str) -> Result<(), String> {
        Ok(())
    }
}

#[allow(clippy::too_many_arguments)]
fn build_drive(
    cfg: &Config,
    drive: &DriveSpec,
    files: &BTreeMap<String, SeedFile>,
    size_mb: Option<u64>,
    pools: &Pools,
    clock: &Arc<dyn Clock>,
    restore: Option<&Snapshot>,
    detach: bool,
) -> Result<(Arc<dyn Vfs>, &'static str), Error> {
    let res = &cfg.resources;
    let _ = detach;
    match drive {
        DriveSpec::Ram => {
            let fs = MemFs::new(quota(&pools.memory, &pools.inodes, size_mb, res), clock.clone());
            match restore {
                Some(s) => s.load_into(&fs).map_err(|e| Error::Build(e.to_string()))?,
                None => seed(&fs, files)?,
            }
            Ok((Arc::new(fs), "memory"))
        }
        DriveSpec::Json { source, snapshot, flush } => {
            let policy = match flush {
                Flush::Manual => FlushPolicy::Manual,
                Flush::OnWrite => FlushPolicy::OnWrite,
                Flush::OnExit => FlushPolicy::OnExit,
            };
            let q = quota(&pools.disk, &pools.inodes, size_mb, res);
            #[cfg(not(target_family = "wasm"))]
            let (sink, existing): (Option<Box<dyn SnapshotSink>>, Option<Snapshot>) = match source {
                Some(src) => {
                    let p = host_path(cfg, src);
                    let existing = if p.exists() {
                        let text = std::fs::read_to_string(&p).map_err(|e| Error::Build(format!("{}: {}", p.display(), e)))?;
                        Some(Snapshot::from_json(&text).map_err(|e| Error::Build(format!("{}: {}", p.display(), e)))?)
                    } else {
                        None
                    };
                    let sink: Box<dyn SnapshotSink> = if detach { Box::new(NoSink) } else { Box::new(jadebox_vfs::HostFileSink(p)) };
                    (Some(sink), existing)
                }
                None => (None, None),
            };
            #[cfg(target_family = "wasm")]
            let (sink, existing): (Option<Box<dyn SnapshotSink>>, Option<Snapshot>) = {
                if source.is_some() {
                    return Err(Error::Build("json drives with a host `source` are not available on this target; use `snapshot`".into()));
                }
                (None, None)
            };
            let start = restore.cloned().or(existing.clone()).or(snapshot.clone());
            let fresh = restore.is_none() && existing.is_none();
            let fs = match start {
                Some(s) => JsonFs::from_snapshot(&s, q, clock.clone(), sink, policy).map_err(|e| Error::Build(e.to_string()))?,
                None => JsonFs::new("json", q, clock.clone(), sink, policy),
            };
            if fresh {
                seed(&fs, files)?;
            }
            Ok((Arc::new(fs), "disk"))
        }
        DriveSpec::Host { source } => {
            if !files.is_empty() {
                return Err(Error::Build("`files` cannot be used with host drives (they would write into the host directory)".into()));
            }
            #[cfg(all(feature = "host-fs", not(target_family = "wasm")))]
            {
                let p = host_path(cfg, source);
                let fs = jadebox_vfs::HostFs::open(&p, quota(&pools.disk, &pools.inodes, size_mb, res)).map_err(|e| Error::Build(format!("host drive {}: {}", p.display(), e)))?;
                Ok((Arc::new(fs), "disk"))
            }
            #[cfg(not(all(feature = "host-fs", not(target_family = "wasm"))))]
            {
                let _ = source;
                Err(Error::Build("host drives are not available in this build".into()))
            }
        }
        DriveSpec::Overlay { lower } => {
            let (lower_fs, _) = build_drive(cfg, &lower.drive, &lower.files, None, pools, clock, None, true)?;
            let upper = MemFs::new(quota(&pools.memory, &pools.inodes, size_mb, res), clock.clone());
            match restore {
                Some(s) => {
                    s.load_into(&upper).map_err(|e| Error::Build(e.to_string()))?;
                    let ov = OverlayFs::new(upper, lower_fs.clone());
                    // Hide lower entries that were deleted before the snapshot was taken.
                    let mut stack = vec!["/".to_string()];
                    while let Some(d) = stack.pop() {
                        for e in lower_fs.list_dir(&d).unwrap_or_default() {
                            let p = jadebox_vfs::path::join(&d, &e.name);
                            if !s.entries.contains_key(&p) {
                                ov.whiteout(&p);
                            } else if e.metadata.is_dir() {
                                stack.push(p);
                            }
                        }
                    }
                    Ok((Arc::new(ov), "memory"))
                }
                None => {
                    let ov = OverlayFs::new(upper, lower_fs);
                    seed(&ov, files)?;
                    Ok((Arc::new(ov), "memory"))
                }
            }
        }
    }
}

/// Overrides a command's help text from the config.
struct Described {
    inner: Arc<dyn Command>,
    summary: Option<String>,
    usage: Option<String>,
}

impl Command for Described {
    fn run(&self, ctx: &mut jadebox_shell::CommandContext<'_>) -> i32 {
        self.inner.run(ctx)
    }
    fn help(&self) -> jadebox_shell::CommandHelp {
        let h = self.inner.help();
        jadebox_shell::CommandHelp { summary: self.summary.clone().unwrap_or(h.summary), usage: self.usage.clone().unwrap_or(h.usage) }
    }
}

fn source_name(source: &str) -> String {
    let tail = source.rsplit([':', '/']).next().unwrap_or(source);
    tail.strip_suffix(".wasm").unwrap_or(tail).to_string()
}

pub(crate) fn resolve_commands(cfg: &Config, bindings: &Bindings, mounts: &MountTable) -> Result<Registry, Error> {
    let mut reg = Registry::new();
    for spec in &cfg.shell.commands {
        let def = match spec {
            CommandSpec::Source(s) => CommandDef { name: None, source: s.clone(), fs_read: None, fs_write: None, tools: vec![], memory_mb: None, fuel: None, summary: None, usage: None },
            CommandSpec::Full(d) => d.clone(),
        };
        let (kind, rest) = def.source.split_once(':').ok_or_else(|| Error::Config(format!("command source `{}` needs a prefix like builtin:, pack:, host:, wasm:", def.source)))?;
        let mut add = |name: String, source: String, cmd: Arc<dyn Command>| {
            let cmd: Arc<dyn Command> = if def.summary.is_some() || def.usage.is_some() {
                Arc::new(Described { inner: cmd, summary: def.summary.clone(), usage: def.usage.clone() })
            } else {
                cmd
            };
            let mut e = CommandEntry::new(&name, &source, cmd);
            e.fs_read = def.fs_read.clone().map(|v| v.iter().map(|p| normalize(p)).collect());
            e.fs_write = def.fs_write.clone().map(|v| v.iter().map(|p| normalize(p)).collect());
            e.tools = def.tools.clone();
            reg.insert(e);
        };
        match kind {
            "pack" => {
                let names = jadebox_commands::pack(rest).ok_or_else(|| {
                    let packs: Vec<&str> = jadebox_commands::PACKS.iter().map(|p| p.0).collect();
                    Error::Config(format!("unknown pack `{}` (available: all, {})", rest, packs.join(", ")))
                })?;
                for n in names {
                    add(n.to_string(), format!("builtin:{}", n), jadebox_commands::get(n).unwrap());
                }
            }
            "builtin" => {
                let cmd = jadebox_commands::get(rest).ok_or_else(|| Error::Config(format!("unknown builtin module `{}`", rest)))?;
                add(def.name.clone().unwrap_or_else(|| rest.to_string()), def.source.clone(), cmd);
            }
            "host" => {
                let cmd = bindings.commands.get(rest).cloned().ok_or_else(|| Error::Config(format!("command `host:{}` is listed in the config but the host did not provide it", rest)))?;
                add(def.name.clone().unwrap_or_else(|| rest.to_string()), def.source.clone(), cmd);
            }
            "wasm" | "wasm-vfs" => {
                let loader = bindings.loader.as_ref().ok_or_else(|| Error::Config(format!("`{}` needs WebAssembly support (build with the `wasm` feature)", def.source)))?;
                let bytes = if kind == "wasm" {
                    #[cfg(not(target_family = "wasm"))]
                    {
                        let p = host_path(cfg, rest);
                        std::fs::read(&p).map_err(|e| Error::Build(format!("{}: {}", p.display(), e)))?
                    }
                    #[cfg(target_family = "wasm")]
                    return Err(Error::Build("wasm: host paths are unavailable on this target; use wasm-vfs:".into()));
                } else {
                    mounts.read(&normalize(rest)).map_err(|e| Error::Build(e.to_string()))?
                };
                let name = def.name.clone().unwrap_or_else(|| source_name(rest));
                let opts = PluginOptions {
                    name: name.clone(),
                    memory_bytes: def.memory_mb.unwrap_or(cfg.resources.plugin_memory_mb) * MIB,
                    fuel: def.fuel.or(cfg.resources.plugin_fuel),
                };
                let cmd = loader.load(&bytes, &opts).map_err(|e| Error::Build(format!("loading {}: {}", def.source, e)))?;
                add(name, def.source.clone(), cmd);
            }
            other => return Err(Error::Config(format!("unknown command source kind `{}:`", other))),
        }
    }
    Ok(reg)
}

pub(crate) fn build_inner(
    cfg: &Config,
    bindings: &Bindings,
    handlers: &Arc<RwLock<BTreeMap<String, Arc<dyn ToolHandler>>>>,
    cancel: Arc<AtomicBool>,
    restore: Option<&SandboxSnapshot>,
    detach: bool,
    extra: &[CommandEntry],
) -> Result<Inner, Error> {
    let res = &cfg.resources;
    let clock: Arc<dyn Clock> = match cfg.determinism.clock_ms {
        Some(ms) => Arc::new(FixedClock::new(ms)),
        None => bindings.clock.clone().unwrap_or_else(|| Arc::new(SystemClock)),
    };
    let pools = Pools {
        memory: Pool::new("memory", res.memory_mb.map(|m| m * MIB)),
        disk: Pool::new("disk", res.disk_mb.map(|m| m * MIB)),
        inodes: Pool::new("inodes", res.max_inodes),
    };
    let mounts = Arc::new(MountTable::new());
    let mut specs = cfg.filesystem.mounts.clone();
    if !specs.iter().any(|m| normalize(&m.path) == "/") {
        specs.insert(0, MountSpec { path: "/".into(), drive: DriveSpec::Ram, read_only: false, size_mb: None, files: BTreeMap::new() });
    }
    // Mount parents before children.
    specs.sort_by_key(|m| normalize(&m.path).len());
    for m in &specs {
        let path = normalize(&m.path);
        let snap = restore.and_then(|r| r.drives.get(&path));
        let (fs, pool) = build_drive(cfg, &m.drive, &m.files, m.size_mb, &pools, &clock, snap, detach)?;
        let label = match &m.drive {
            DriveSpec::Ram => format!("ram:{}", path),
            DriveSpec::Json { source, .. } => source.clone().unwrap_or_else(|| format!("json:{}", path)),
            DriveSpec::Host { source } => source.clone(),
            DriveSpec::Overlay { .. } => format!("overlay:{}", path),
        };
        mounts.mount(Mount { path, fs, read_only: m.read_only, pool: pool.into(), label }).map_err(|e| Error::Build(e.to_string()))?;
    }
    let mut registry = resolve_commands(cfg, bindings, &mounts)?;
    for e in extra {
        registry.insert(e.clone());
    }
    let limits = ShellLimits {
        cpus: res.cpus as usize,
        max_call_depth: res.max_call_depth as usize,
        max_output_bytes: (res.max_output_kb * 1024) as usize,
        max_pipe_buffer: (res.max_pipe_buffer_mb * MIB) as usize,
        random_seed: cfg.determinism.random_seed.unwrap_or(0x5eed_1234),
    };
    let host = Arc::new(HostBridge { handlers: handlers.clone(), tools: cfg.tools.clone(), clock: clock.clone() });
    let mut intrinsics: std::collections::BTreeSet<String> = jadebox_shell::intrinsics::NAMES.iter().map(|(n, _)| n.to_string()).collect();
    for d in &cfg.shell.disable_intrinsics {
        intrinsics.remove(d);
    }
    let rt = Arc::new(Runtime {
        fs: mounts.clone(),
        registry: RwLock::new(registry),
        intrinsics: RwLock::new(intrinsics),
        limits,
        stats: Default::default(),
        memory: Some(pools.memory.clone()),
        host,
        cancel,
    });
    let cwd = normalize(&cfg.shell.cwd);
    if !mounts.exists(&cwd) {
        let _ = mounts.mkdir(&cwd, true);
    }
    let mut shell = Shell::new(rt, &cwd, &cfg.shell.env);
    if let Some(r) = restore {
        if !r.shell.cwd.is_empty() {
            shell.restore(&r.shell);
        }
    }
    Ok(Inner { config: cfg.clone(), mounts, shell, pools, clock })
}
