//! WebAssembly plugin loader (feature `wasm`).

use crate::sandbox::{PluginLoader, PluginOptions};
use jadebox_shell::Command;
use jadebox_wasm::{PluginHost, PluginLimits};
use std::sync::{Arc, OnceLock};

/// Loads `wasm:` / `wasm-vfs:` commands with wasmtime. One engine (and
/// compilation cache) is shared by every sandbox in the process.
pub struct WasmtimeLoader {
    host: Arc<PluginHost>,
}

static HOST: OnceLock<Result<Arc<PluginHost>, String>> = OnceLock::new();

impl WasmtimeLoader {
    pub fn new() -> Result<Self, String> {
        let host = HOST.get_or_init(PluginHost::new).clone()?;
        Ok(WasmtimeLoader { host })
    }
}

impl PluginLoader for WasmtimeLoader {
    fn load(&self, bytes: &[u8], opts: &PluginOptions) -> Result<Arc<dyn Command>, String> {
        self.host.load(bytes, &opts.name, PluginLimits { memory_bytes: opts.memory_bytes, fuel: opts.fuel, ..Default::default() })
    }
}
