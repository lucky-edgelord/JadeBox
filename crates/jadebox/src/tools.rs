//! Tool input/output types. These are the external API of a sandbox, and
//! their JSON Schemas are what [`crate::Sandbox::tool_specs`] hands to a model.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Every built-in tool name.
pub const STANDARD: &[&str] = &["bash", "read", "write", "edit", "delete", "status", "web_search", "web_fetch", "http_request"];

/// Machine-readable error returned by any tool.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq, thiserror::Error)]
#[error("{code}: {message}")]
pub struct ToolError {
    /// Stable error code, e.g. `not_found`, `no_match`, `ambiguous_match`, `tool_disabled`, `policy_denied`.
    pub code: String,
    pub message: String,
}

impl ToolError {
    pub fn new(code: &str, message: impl Into<String>) -> Self {
        ToolError { code: code.into(), message: message.into() }
    }
}

impl From<jadebox_vfs::VfsError> for ToolError {
    fn from(e: jadebox_vfs::VfsError) -> Self {
        ToolError::new(e.code(), e.to_string())
    }
}

pub type ToolResult<T> = Result<T, ToolError>;

// ------------------------------------------------------------------ bash

/// Run shell code in the sandbox.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct BashInput {
    /// Shell code to run (POSIX sh / Bash subset).
    pub command: String,
    /// Data to feed on standard input.
    #[serde(default)]
    pub stdin: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq)]
pub struct BashOutput {
    pub stdout: String,
    pub stderr: String,
    pub exit_code: i32,
    /// Working directory after the command.
    pub cwd: String,
    #[serde(skip_serializing_if = "std::ops::Not::not", default)]
    pub stdout_truncated: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not", default)]
    pub stderr_truncated: bool,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub aborted: Option<String>,
    pub duration_ms: u64,
}

// ------------------------------------------------------------------ read

/// Read a file.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ReadInput {
    /// File path (absolute, or relative to the shell's working directory).
    pub path: String,
    /// First line to return (1-based).
    #[serde(default)]
    pub offset: Option<usize>,
    /// Maximum number of lines to return.
    #[serde(default)]
    pub limit: Option<usize>,
    /// Prefix each line with its number (`cat -n` style).
    #[serde(default)]
    pub line_numbers: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq)]
pub struct ReadOutput {
    pub path: String,
    pub content: String,
    /// `utf8` or `base64` (binary files are returned whole, Base64-encoded).
    pub encoding: String,
    pub size: u64,
    pub total_lines: usize,
    pub start_line: usize,
    pub end_line: usize,
    /// True if lines after `end_line` were not returned.
    pub truncated: bool,
}

// ------------------------------------------------------------------ write

/// Create or overwrite a file.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct WriteInput {
    pub path: String,
    pub content: String,
    /// `utf8` (default) or `base64`.
    #[serde(default)]
    pub encoding: Option<String>,
    /// Append instead of replacing.
    #[serde(default)]
    pub append: bool,
    /// Create missing parent directories (default true).
    #[serde(default = "yes")]
    pub create_parents: bool,
}

fn yes() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq)]
pub struct WriteOutput {
    pub path: String,
    pub bytes_written: u64,
    /// True if the file did not exist before.
    pub created: bool,
}

// ------------------------------------------------------------------ edit

/// Replace text in a file. `old_string` must match exactly once unless `replace_all` is set.
/// An empty `old_string` creates the file with `new_string` if it does not exist.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct EditInput {
    pub path: String,
    pub old_string: String,
    pub new_string: String,
    #[serde(default)]
    pub replace_all: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq)]
pub struct EditOutput {
    pub path: String,
    pub replacements: usize,
    /// Unified diff of the change.
    pub diff: String,
}

// ------------------------------------------------------------------ delete

/// Delete a file or directory.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct DeleteInput {
    pub path: String,
    /// Required to delete a non-empty directory.
    #[serde(default)]
    pub recursive: bool,
    /// Succeed even if the path does not exist.
    #[serde(default)]
    pub force: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq)]
pub struct DeleteOutput {
    pub path: String,
    pub deleted: bool,
}

// ------------------------------------------------------------------ status

/// Report the sandbox's state and telemetry.
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct StatusInput {
    /// Include recent tool calls (default true).
    #[serde(default)]
    pub recent: Option<bool>,
}

// ------------------------------------------------------------------ web tools

/// Search the web.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct WebSearchInput {
    pub query: String,
    #[serde(default)]
    pub max_results: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq)]
pub struct SearchResult {
    pub title: String,
    pub url: String,
    #[serde(default)]
    pub snippet: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq)]
pub struct WebSearchOutput {
    pub results: Vec<SearchResult>,
}

/// Fetch a web page as text.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct WebFetchInput {
    pub url: String,
    /// Also save the content to this sandbox path.
    #[serde(default)]
    pub save_to: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq)]
pub struct WebFetchOutput {
    pub url: String,
    pub status: u16,
    #[serde(default)]
    pub content_type: String,
    pub content: String,
    #[serde(default)]
    pub truncated: bool,
}

/// Make an HTTP request.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct HttpRequestInput {
    #[serde(default = "get")]
    pub method: String,
    pub url: String,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    #[serde(default)]
    pub body: Option<String>,
    /// Save the response body to this sandbox path.
    #[serde(default)]
    pub save_to: Option<String>,
}

fn get() -> String {
    "GET".into()
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq)]
pub struct HttpRequestOutput {
    pub status: u16,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    pub body: String,
    #[serde(default)]
    pub truncated: bool,
}

/// A tool definition in the shape most LLM APIs accept.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq)]
pub struct ToolSpec {
    pub name: String,
    pub description: String,
    pub input_schema: serde_json::Value,
}

pub(crate) fn schema<T: JsonSchema>() -> serde_json::Value {
    let mut v = serde_json::to_value(schemars::schema_for!(T)).expect("schema");
    if let Some(o) = v.as_object_mut() {
        o.remove("$schema");
        o.remove("title");
    }
    v
}

pub(crate) fn description(name: &str) -> &'static str {
    match name {
        "bash" => "Run shell code (POSIX sh / Bash subset) in the sandbox. Variables, functions and the working directory persist between calls. Only the commands installed in this sandbox are available; run `help` to list them.",
        "read" => "Read a text file from the sandbox filesystem. Use offset/limit to page through large files. Binary files are returned Base64-encoded.",
        "write" => "Create or overwrite a file in the sandbox filesystem (parent directories are created).",
        "edit" => "Replace an exact string in a file. old_string must match exactly once unless replace_all is true; include enough context to make it unique. Returns a unified diff.",
        "delete" => "Delete a file, or a directory with recursive=true.",
        "status" => "Report the sandbox's state: resource usage against limits, mounts, working directory, installed commands and tool-call statistics.",
        "web_search" => "Search the web and return result titles, URLs and snippets.",
        "web_fetch" => "Fetch a URL and return its content as text.",
        "http_request" => "Make an HTTP request and return the status, headers and body.",
        _ => "",
    }
}
