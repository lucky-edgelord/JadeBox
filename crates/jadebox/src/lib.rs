//! # JadeBox
//!
//! A configurable, capability-sandboxed shell and virtual filesystem for
//! agent harnesses. One JSON [`Config`] defines resources, drives, tools and
//! the shell's commands; a [`Sandbox`] exposes the tool API:
//!
//! * `bash`, `read`, `write`, `edit`, `delete` — standard, on by default
//! * `status` — always on; state and telemetry
//! * `web_search`, `web_fetch`, `http_request` — off by default; implemented by the host
//!
//! ```
//! use jadebox::{Sandbox, tools::BashInput};
//! let sb = Sandbox::from_json(r#"{"shell": {"commands": ["pack:coreutils"]}}"#).unwrap();
//! let out = sb.bash(BashInput { command: "echo hi | tr a-z A-Z".into(), stdin: None }).unwrap();
//! assert_eq!(out.stdout, "HI\n");
//! ```

pub mod config;
pub mod providers;
mod sandbox;
pub mod telemetry;
pub mod tools;
pub mod web;
#[cfg(feature = "wasm")]
mod wasm_loader;

pub use config::Config;
pub use jadebox_commands as commands;
pub use jadebox_shell as shell;
pub use jadebox_vfs as vfs;
pub use sandbox::{Bindings, PluginLoader, PluginOptions, Sandbox, SandboxBuilder, SandboxSnapshot, ToolHandler};
pub use telemetry::Status;
pub use tools::{ToolError, ToolResult, ToolSpec};

/// Errors building a sandbox.
#[derive(Debug, Clone, thiserror::Error, PartialEq, Eq)]
pub enum Error {
    #[error("invalid config: {0}")]
    Config(String),
    #[error("{0}")]
    Build(String),
}

#[cfg(test)]
mod tests;
