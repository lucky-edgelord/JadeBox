//! Write JadeBox shell commands in Rust, compiled to a WebAssembly component.
//!
//! ```ignore
//! use jadebox_plugin_sdk::{export_command, Guest, EnvVar, fs, io};
//!
//! struct Hello;
//! impl Guest for Hello {
//!     fn run(args: Vec<String>, _env: Vec<EnvVar>, _cwd: String) -> u8 {
//!         io::print(&format!("hello {}\n", args[1..].join(" ")));
//!         0
//!     }
//! }
//! export_command!(Hello);
//! ```
//!
//! Build with `cargo build --release --target wasm32-wasip2`; the output
//! `.wasm` is a component that a JadeBox config can load with
//! `{"source": "wasm:path/to/plugin.wasm"}`.
//!
//! Plugins can also use `std` (`println!`, `std::io::stdin()`): stdio is wired
//! to the shell. `std::fs` sees no files — use [`fs`] for the sandbox
//! filesystem, which honours the command's `fs_read` / `fs_write` grants.

#[doc(hidden)]
pub mod bindings {
    wit_bindgen::generate!({
        path: "../../wit/jadebox-plugin.wit",
        world: "command",
        pub_export_macro: true,
        default_bindings_module: "jadebox_plugin_sdk::bindings",
    });
}

pub use bindings::jadebox::plugin::types::{DirEntry, EntryKind, EnvVar, FileStat, FsError};
pub use bindings::Guest;

/// Register the type implementing [`Guest`] as this plugin's command.
pub use bindings::export as export_command;

/// The sandbox filesystem. Relative paths resolve against the command's cwd.
pub mod fs {
    pub use crate::bindings::jadebox::plugin::fs::*;

    pub fn read_to_string(path: &str) -> Result<String, FsError> {
        read_file(path).map(|b| String::from_utf8_lossy(&b).into_owned())
    }
    pub fn write(path: &str, data: impl AsRef<[u8]>) -> Result<(), FsError> {
        write_file(path, data.as_ref(), false)
    }
    pub fn append(path: &str, data: impl AsRef<[u8]>) -> Result<(), FsError> {
        write_file(path, data.as_ref(), true)
    }
    pub fn exists(path: &str) -> bool {
        stat(path).is_ok()
    }
}

/// Standard streams via the JadeBox `io` interface.
pub mod io {
    pub use crate::bindings::jadebox::plugin::io::*;

    pub fn print(s: &str) {
        write_stdout(s.as_bytes())
    }
    pub fn eprint(s: &str) {
        write_stderr(s.as_bytes())
    }
    /// All of standard input.
    pub fn stdin_all() -> Vec<u8> {
        let mut out = Vec::new();
        loop {
            let chunk = read_stdin(64 * 1024);
            if chunk.is_empty() {
                return out;
            }
            out.extend_from_slice(&chunk);
        }
    }
}

/// Host services: external tools granted to this command, and the sandbox clock.
pub mod host {
    pub use crate::bindings::jadebox::plugin::host::*;
}

/// Look up an environment variable in the `env` passed to `run`.
pub fn getenv<'a>(env: &'a [EnvVar], key: &str) -> Option<&'a str> {
    env.iter().find(|e| e.key == key).map(|e| e.value.as_str())
}
