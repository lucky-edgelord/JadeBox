//! WebAssembly component plugins for the JadeBox shell.
//!
//! A plugin implements the `jadebox:plugin/command` world (see `wit/jadebox-plugin.wit`).
//! Each invocation gets a fresh store with:
//! * a memory cap (`ResourceLimiter`),
//! * an optional fuel budget (instruction count),
//! * cancellation via epoch interruption,
//! * WASI with no preopened directories, no network and no inherited environment,
//! * the sandbox filesystem filtered by the command's capabilities.
//!
//! Compiled components are cached by SHA-256, so loading the same plugin
//! twice compiles it once, and invocations reuse a pre-linked instance.

use jadebox_shell::{Command, CommandContext, CommandHelp, FsView, HostServices};
use jadebox_vfs::path::resolve;
use jadebox_vfs::{VfsError, WriteMode};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use wasmtime::component::{Component, HasSelf, Linker, ResourceTable};
use wasmtime::{Config, Engine, Store, StoreLimits, StoreLimitsBuilder, UpdateDeadline};
use wasmtime_wasi::p2::pipe::{MemoryInputPipe, MemoryOutputPipe};
use wasmtime_wasi::{WasiCtx, WasiCtxBuilder, WasiCtxView, WasiView};

mod bindings {
    wasmtime::component::bindgen!({
        path: "../../wit/jadebox-plugin.wit",
        world: "command",
    });
}

use bindings::jadebox::plugin::types::{DirEntry, EntryKind, FileStat, FsError};

/// Per-invocation limits.
#[derive(Debug, Clone)]
pub struct PluginLimits {
    pub memory_bytes: u64,
    pub fuel: Option<u64>,
    /// Cap on captured stdout/stderr per invocation.
    pub max_output_bytes: usize,
}

impl Default for PluginLimits {
    fn default() -> Self {
        PluginLimits { memory_bytes: 64 << 20, fuel: None, max_output_bytes: 64 << 20 }
    }
}

/// Shared engine + compilation cache.
pub struct PluginHost {
    engine: Engine,
    linker: Linker<State>,
    cache: Mutex<HashMap<[u8; 32], Component>>,
}

static TICKER: OnceLock<()> = OnceLock::new();

impl PluginHost {
    pub fn new() -> Result<Arc<Self>, String> {
        let mut cfg = Config::new();
        cfg.wasm_component_model(true);
        cfg.consume_fuel(true);
        cfg.epoch_interruption(true);
        let engine = Engine::new(&cfg).map_err(|e| e.to_string())?;
        let mut linker: Linker<State> = Linker::new(&engine);
        wasmtime_wasi::p2::add_to_linker_sync(&mut linker).map_err(|e| e.to_string())?;
        bindings::Command::add_to_linker::<State, HasSelf<State>>(&mut linker, |s| s).map_err(|e| e.to_string())?;
        // One background ticker advances the epoch so running guests can observe cancellation.
        let e2 = engine.clone();
        TICKER.get_or_init(|| ());
        std::thread::Builder::new()
            .name("jadebox-wasm-epoch".into())
            .spawn(move || loop {
                std::thread::sleep(std::time::Duration::from_millis(10));
                e2.increment_epoch();
            })
            .map_err(|e| e.to_string())?;
        Ok(Arc::new(PluginHost { engine, linker, cache: Mutex::new(HashMap::new()) }))
    }

    /// Compile (or fetch from cache) and pre-link a plugin.
    pub fn load(self: &Arc<Self>, bytes: &[u8], name: &str, limits: PluginLimits) -> Result<Arc<dyn Command>, String> {
        let key: [u8; 32] = Sha256::digest(bytes).into();
        let component = {
            let mut c = self.cache.lock().unwrap();
            match c.get(&key) {
                Some(comp) => comp.clone(),
                None => {
                    if bytes.len() >= 8 && &bytes[0..4] == b"\0asm" && bytes[4..8] == [1, 0, 0, 0] {
                        return Err("this is a core WebAssembly module, not a component; build for wasm32-wasip2 or run `wasm-tools component new`".into());
                    }
                    let comp = Component::new(&self.engine, bytes).map_err(|e| format!("{:#}", e))?;
                    c.insert(key, comp.clone());
                    comp
                }
            }
        };
        let pre = self.linker.instantiate_pre(&component).map_err(|e| format!("{:#}", e))?;
        let pre = bindings::CommandPre::new(pre).map_err(|e| format!("{:#}", e))?;
        Ok(Arc::new(WasmCommand { host: self.clone(), pre, name: name.to_string(), limits }))
    }
}

/// Store data for one invocation.
pub struct State {
    wasi: WasiCtx,
    table: ResourceTable,
    limits: StoreLimits,
    fs: FsView,
    cwd: String,
    stdin: Vec<u8>,
    stdin_pos: usize,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    max_output: usize,
    host: Arc<dyn HostServices>,
    tools: Vec<String>,
    name: String,
}

impl WasiView for State {
    fn ctx(&mut self) -> WasiCtxView<'_> {
        WasiCtxView { ctx: &mut self.wasi, table: &mut self.table }
    }
}

fn fs_err(e: VfsError) -> FsError {
    match e {
        VfsError::NotFound(_) => FsError::NotFound,
        VfsError::AlreadyExists(_) => FsError::AlreadyExists,
        VfsError::IsDirectory(_) => FsError::IsDirectory,
        VfsError::NotDirectory(_) => FsError::NotDirectory,
        VfsError::NotEmpty(_) => FsError::NotEmpty,
        VfsError::PermissionDenied(_) => FsError::PermissionDenied,
        VfsError::InvalidPath(_) => FsError::InvalidPath,
        VfsError::ReadOnly(_) => FsError::ReadOnly,
        VfsError::QuotaExceeded(..) => FsError::QuotaExceeded,
        VfsError::CrossDevice(_) => FsError::CrossDevice,
        VfsError::Io(..) => FsError::IoError,
    }
}

fn stat_of(m: jadebox_vfs::Metadata) -> FileStat {
    FileStat {
        kind: if m.is_dir() { EntryKind::Dir } else { EntryKind::File },
        size: m.size,
        mode: m.mode,
        modified_epoch_ms: m.modified_epoch_ms,
    }
}

impl State {
    fn abs(&self, p: &str) -> Result<String, FsError> {
        resolve(&self.cwd, p).map_err(|_| FsError::InvalidPath)
    }
}

impl bindings::jadebox::plugin::types::Host for State {}

impl bindings::jadebox::plugin::fs::Host for State {
    fn stat(&mut self, path: String) -> Result<FileStat, FsError> {
        let p = self.abs(&path)?;
        self.fs.stat(&p).map(stat_of).map_err(fs_err)
    }
    fn read_file(&mut self, path: String) -> Result<Vec<u8>, FsError> {
        let p = self.abs(&path)?;
        self.fs.read(&p).map_err(fs_err)
    }
    fn write_file(&mut self, path: String, data: Vec<u8>, append: bool) -> Result<(), FsError> {
        let p = self.abs(&path)?;
        self.fs.write(&p, &data, if append { WriteMode::Append } else { WriteMode::Truncate }).map_err(fs_err)
    }
    fn remove(&mut self, path: String, recursive: bool) -> Result<(), FsError> {
        let p = self.abs(&path)?;
        self.fs.remove(&p, recursive).map_err(fs_err)
    }
    fn mkdir(&mut self, path: String, recursive: bool) -> Result<(), FsError> {
        let p = self.abs(&path)?;
        self.fs.mkdir(&p, recursive).map_err(fs_err)
    }
    fn list_dir(&mut self, path: String) -> Result<Vec<DirEntry>, FsError> {
        let p = self.abs(&path)?;
        Ok(self.fs.list_dir(&p).map_err(fs_err)?.into_iter().map(|e| DirEntry { name: e.name, stat: stat_of(e.metadata) }).collect())
    }
    fn rename(&mut self, src: String, dst: String) -> Result<(), FsError> {
        let (a, b) = (self.abs(&src)?, self.abs(&dst)?);
        self.fs.rename(&a, &b).map_err(fs_err)
    }
}

impl bindings::jadebox::plugin::io::Host for State {
    fn read_stdin(&mut self, max_bytes: u32) -> Vec<u8> {
        let n = (max_bytes as usize).min(self.stdin.len() - self.stdin_pos);
        let out = self.stdin[self.stdin_pos..self.stdin_pos + n].to_vec();
        self.stdin_pos += n;
        out
    }
    fn write_stdout(&mut self, data: Vec<u8>) {
        let room = self.max_output.saturating_sub(self.stdout.len());
        self.stdout.extend_from_slice(&data[..data.len().min(room)]);
    }
    fn write_stderr(&mut self, data: Vec<u8>) {
        let room = self.max_output.saturating_sub(self.stderr.len());
        self.stderr.extend_from_slice(&data[..data.len().min(room)]);
    }
}

impl bindings::jadebox::plugin::host::Host for State {
    fn call_tool(&mut self, name: String, input_json: String) -> Result<String, String> {
        if !self.tools.iter().any(|t| *t == name) {
            return Err(format!("command `{}` is not allowed to call tool `{}`", self.name, name));
        }
        let v: serde_json::Value = serde_json::from_str(&input_json).map_err(|e| format!("invalid JSON input: {}", e))?;
        self.host.call_tool(&name, v).map(|r| r.to_string())
    }
    fn now_ms(&mut self) -> u64 {
        self.host.now_ms()
    }
}

/// A loaded plugin, ready to run.
pub struct WasmCommand {
    host: Arc<PluginHost>,
    pre: bindings::CommandPre<State>,
    name: String,
    limits: PluginLimits,
}

impl Command for WasmCommand {
    fn run(&self, ctx: &mut CommandContext<'_>) -> i32 {
        let mut stdin = Vec::new();
        let _ = ctx.stdin.read_to_end(&mut stdin);
        let wasi_out = MemoryOutputPipe::new(self.limits.max_output_bytes);
        let wasi_err = MemoryOutputPipe::new(self.limits.max_output_bytes);
        let wasi = WasiCtxBuilder::new()
            .stdin(MemoryInputPipe::new(stdin.clone()))
            .stdout(wasi_out.clone())
            .stderr(wasi_err.clone())
            .args(ctx.argv)
            .allow_tcp(false)
            .allow_udp(false)
            .allow_ip_name_lookup(false)
            .build();
        let state = State {
            wasi,
            table: ResourceTable::new(),
            limits: StoreLimitsBuilder::new().memory_size(self.limits.memory_bytes as usize).instances(16).tables(64).memories(16).build(),
            fs: ctx.fs.clone(),
            cwd: ctx.cwd.to_string(),
            stdin,
            stdin_pos: 0,
            stdout: Vec::new(),
            stderr: Vec::new(),
            max_output: self.limits.max_output_bytes,
            host: ctx.host.clone(),
            tools: ctx.allowed_tools.to_vec(),
            name: self.name.clone(),
        };
        let mut store = Store::new(&self.host.engine, state);
        store.limiter(|s| &mut s.limits);
        let _ = store.set_fuel(self.limits.fuel.unwrap_or(u64::MAX));
        let cancel: Arc<AtomicBool> = ctx.budget.cancel_flag();
        store.set_epoch_deadline(1);
        store.epoch_deadline_callback(move |_| {
            if cancel.load(Ordering::Relaxed) {
                Err(wasmtime::Error::msg("cancelled"))
            } else {
                Ok(UpdateDeadline::Continue(1))
            }
        });
        let env: Vec<bindings::jadebox::plugin::types::EnvVar> =
            ctx.env.iter().map(|(k, v)| bindings::jadebox::plugin::types::EnvVar { key: k.clone(), value: v.clone() }).collect();
        let result = self.pre.instantiate(&mut store).and_then(|inst| inst.call_run(&mut store, ctx.argv, &env, ctx.cwd));
        // Emit output in order: WASI streams first, then the io interface.
        let _ = ctx.stdout.write_all(&wasi_out.contents());
        let _ = ctx.stdout.write_all(&store.data().stdout);
        let _ = ctx.stderr.write_all(&wasi_err.contents());
        let _ = ctx.stderr.write_all(&store.data().stderr);
        match result {
            Ok(code) => code as i32,
            Err(e) => {
                let msg = if store.get_fuel().map(|f| f == 0).unwrap_or(false) {
                    "out of fuel".to_string()
                } else {
                    let s = format!("{:#}", e);
                    if s.contains("cancelled") {
                        return 130;
                    }
                    s
                };
                let _ = writeln!(ctx.stderr, "{}: plugin trapped: {}", ctx.argv[0], msg);
                126
            }
        }
    }

    fn help(&self) -> CommandHelp {
        CommandHelp::new(&format!("WebAssembly plugin `{}`", self.name), "")
    }
}

