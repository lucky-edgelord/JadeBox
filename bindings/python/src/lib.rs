//! Python bindings for JadeBox (PyO3).
//!
//! Tool calls release the GIL, so many sandboxes can run in parallel threads.
//! Python callbacks (tool handlers and commands) re-acquire it as needed.

use jadebox::shell::{Command, CommandContext, CommandEntry, CommandHelp, FsView};
use jadebox::vfs::WriteMode;
use jadebox::{Bindings, Config, Sandbox as RsSandbox, SandboxSnapshot, ToolError as RsToolError, ToolHandler};
use pyo3::create_exception;
use pyo3::exceptions::{PyException, PyValueError};
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyString};
use serde_json::Value;
use std::sync::{Arc, Mutex};

create_exception!(_jadebox, JadeBoxError, PyException, "Invalid config or failure building a sandbox.");
create_exception!(_jadebox, ToolError, PyException, "A tool call failed. args = (code, message).");

fn to_py(py: Python<'_>, v: &Value) -> PyResult<Py<PyAny>> {
    let json = py.import("json")?;
    Ok(json.call_method1("loads", (v.to_string(),))?.unbind())
}

fn from_py(obj: &Bound<'_, PyAny>) -> PyResult<Value> {
    if obj.is_none() {
        return Ok(Value::Null);
    }
    let json = obj.py().import("json")?;
    let s: String = json.call_method1("dumps", (obj,))?.extract()?;
    serde_json::from_str(&s).map_err(|e| PyValueError::new_err(e.to_string()))
}

fn tool_err(e: RsToolError) -> PyErr {
    ToolError::new_err((e.code, e.message))
}

fn build_err(e: jadebox::Error) -> PyErr {
    JadeBoxError::new_err(e.to_string())
}

/// Accept a dict, a JSON string, or a path to a JSON file.
fn parse_config(obj: &Bound<'_, PyAny>) -> PyResult<Config> {
    if obj.is_none() {
        return Ok(Config::default());
    }
    if let Ok(s) = obj.cast::<PyString>() {
        let s = s.to_string();
        let t = s.trim_start();
        if t.starts_with('{') {
            return Config::from_json(&s).map_err(build_err);
        }
        return Config::from_file(&s).map_err(build_err);
    }
    let v = from_py(obj)?;
    Config::from_json(&v.to_string()).map_err(build_err)
}

/// A Python callable used as a tool implementation: `fn(input: dict) -> dict`.
struct PyTool(Py<PyAny>);

impl ToolHandler for PyTool {
    fn call(&self, input: Value) -> Result<Value, String> {
        Python::attach(|py| {
            let arg = to_py(py, &input).map_err(|e| e.to_string())?;
            let r = self.0.call1(py, (arg,)).map_err(|e| e.to_string())?;
            from_py(r.bind(py)).map_err(|e| e.to_string())
        })
    }
}

/// Context passed to Python shell commands.
#[pyclass(module = "jadebox")]
struct CommandCtx {
    #[pyo3(get)]
    argv: Vec<String>,
    #[pyo3(get)]
    env: std::collections::BTreeMap<String, String>,
    #[pyo3(get)]
    cwd: String,
    stdin: Vec<u8>,
    stdout: Mutex<Vec<u8>>,
    stderr: Mutex<Vec<u8>>,
    fs: FsView,
}

impl CommandCtx {
    fn abs(&self, p: &str) -> PyResult<String> {
        jadebox::vfs::path::resolve(&self.cwd, p).map_err(|e| PyValueError::new_err(e.to_string()))
    }
}

fn vfs_err(e: jadebox::vfs::VfsError) -> PyErr {
    PyErr::new::<pyo3::exceptions::PyOSError, _>(e.to_string())
}

#[pymethods]
impl CommandCtx {
    /// Arguments after the command name.
    #[getter]
    fn args(&self) -> Vec<String> {
        self.argv[1..].to_vec()
    }
    /// Standard input as text.
    #[getter]
    fn stdin(&self) -> String {
        String::from_utf8_lossy(&self.stdin).into_owned()
    }
    /// Standard input as bytes.
    #[getter]
    fn stdin_bytes(&self) -> Vec<u8> {
        self.stdin.clone()
    }
    /// Write text to stdout.
    fn write(&self, text: &str) {
        self.stdout.lock().unwrap().extend_from_slice(text.as_bytes());
    }
    /// Write text to stderr.
    fn write_err(&self, text: &str) {
        self.stderr.lock().unwrap().extend_from_slice(text.as_bytes());
    }
    /// Read a sandbox file as text (subject to the command's fs_read capability).
    fn read_file(&self, path: &str) -> PyResult<String> {
        let p = self.abs(path)?;
        let b = self.fs.read(&p).map_err(vfs_err)?;
        Ok(String::from_utf8_lossy(&b).into_owned())
    }
    /// Write a sandbox file (subject to the command's fs_write capability).
    #[pyo3(signature = (path, content, append=false))]
    fn write_file(&self, path: &str, content: &str, append: bool) -> PyResult<()> {
        let p = self.abs(path)?;
        self.fs.write(&p, content.as_bytes(), if append { WriteMode::Append } else { WriteMode::Truncate }).map_err(vfs_err)
    }
    /// Names in a sandbox directory.
    fn list_dir(&self, path: &str) -> PyResult<Vec<String>> {
        let p = self.abs(path)?;
        Ok(self.fs.list_dir(&p).map_err(vfs_err)?.into_iter().map(|e| e.name).collect())
    }
    fn exists(&self, path: &str) -> PyResult<bool> {
        Ok(self.fs.exists(&self.abs(path)?))
    }
}

/// A Python callable used as a shell command: `fn(ctx: CommandCtx) -> int | str | None`.
struct PyCommand {
    func: Py<PyAny>,
    help: CommandHelp,
}

impl Command for PyCommand {
    fn run(&self, ctx: &mut CommandContext<'_>) -> i32 {
        let stdin = ctx.read_stdin().unwrap_or_default();
        let pyctx = CommandCtx {
            argv: ctx.argv.to_vec(),
            env: ctx.env.clone(),
            cwd: ctx.cwd.to_string(),
            stdin,
            stdout: Mutex::new(Vec::new()),
            stderr: Mutex::new(Vec::new()),
            fs: ctx.fs.clone(),
        };
        let result = Python::attach(|py| -> Result<(i32, Vec<u8>, Vec<u8>), String> {
            let obj = Py::new(py, pyctx).map_err(|e| e.to_string())?;
            let r = self.func.call1(py, (obj.clone_ref(py),));
            let c = obj.borrow(py);
            let mut out = std::mem::take(&mut *c.stdout.lock().unwrap());
            let err = std::mem::take(&mut *c.stderr.lock().unwrap());
            match r {
                Ok(v) => {
                    let v = v.bind(py);
                    let code = if v.is_none() {
                        0
                    } else if let Ok(n) = v.extract::<i32>() {
                        n
                    } else if let Ok(s) = v.extract::<String>() {
                        out.extend_from_slice(s.as_bytes());
                        0
                    } else {
                        return Err("command must return int, str or None".into());
                    };
                    Ok((code, out, err))
                }
                Err(e) => Err(format!("{}", e)),
            }
        });
        match result {
            Ok((code, out, err)) => {
                let _ = ctx.stdout.write_all(&out);
                let _ = ctx.stderr.write_all(&err);
                code
            }
            Err(e) => {
                let _ = writeln!(ctx.stderr, "{}: python error: {}", ctx.argv[0], e);
                1
            }
        }
    }
    fn help(&self) -> CommandHelp {
        self.help.clone()
    }
}

fn py_command(func: Py<PyAny>, summary: &str, usage: &str) -> Arc<dyn Command> {
    Arc::new(PyCommand { func, help: CommandHelp::new(summary, usage) })
}

/// A JadeBox sandbox.
///
/// `Sandbox(config=None, tools=None, commands=None)`
///
/// * `config` — dict, JSON string, or path to a JSON config file.
/// * `tools` — `{name: fn(input: dict) -> dict}` implementations for `web_search`,
///   `web_fetch`, `http_request` or custom tools.
/// * `commands` — `{id: fn(ctx) -> int}` for commands listed as `host:ID` in the config.
#[pyclass(module = "jadebox", frozen)]
struct Sandbox {
    inner: Arc<RsSandbox>,
}

fn bindings_from(tools: Option<&Bound<'_, PyDict>>, commands: Option<&Bound<'_, PyDict>>) -> PyResult<Bindings> {
    let mut b = Bindings::default();
    if let Some(t) = tools {
        for (k, v) in t.iter() {
            b.handlers.insert(k.extract()?, Arc::new(PyTool(v.unbind())));
        }
    }
    if let Some(c) = commands {
        for (k, v) in c.iter() {
            let doc: String = v.getattr("__doc__").ok().and_then(|d| d.extract::<String>().ok()).unwrap_or_default();
            let summary = doc.lines().next().unwrap_or("").trim().to_string();
            b.commands.insert(k.extract()?, py_command(v.unbind(), &summary, ""));
        }
    }
    Ok(b)
}

#[pymethods]
impl Sandbox {
    #[new]
    #[pyo3(signature = (config=None, tools=None, commands=None))]
    fn new(py: Python<'_>, config: Option<&Bound<'_, PyAny>>, tools: Option<&Bound<'_, PyDict>>, commands: Option<&Bound<'_, PyDict>>) -> PyResult<Self> {
        let cfg = match config {
            Some(c) => parse_config(c)?,
            None => Config::default(),
        };
        let b = bindings_from(tools, commands)?;
        let sb = py.detach(|| RsSandbox::from_bindings(cfg, b)).map_err(build_err)?;
        Ok(Sandbox { inner: Arc::new(sb) })
    }

    /// Restore a sandbox from `snapshot()` output. Drives are memory-only (JSON drives do not write back).
    #[staticmethod]
    #[pyo3(signature = (snapshot, tools=None, commands=None))]
    fn from_snapshot(py: Python<'_>, snapshot: &str, tools: Option<&Bound<'_, PyDict>>, commands: Option<&Bound<'_, PyDict>>) -> PyResult<Self> {
        let snap = SandboxSnapshot::from_json(snapshot).map_err(build_err)?;
        let b = bindings_from(tools, commands)?;
        let sb = py.detach(|| RsSandbox::from_snapshot(&snap, b)).map_err(build_err)?;
        Ok(Sandbox { inner: Arc::new(sb) })
    }

    /// Call any tool. Returns the output dict or raises `ToolError(code, message)`.
    #[pyo3(signature = (tool, arguments=None))]
    fn call(&self, py: Python<'_>, tool: &str, arguments: Option<&Bound<'_, PyAny>>) -> PyResult<Py<PyAny>> {
        let args = match arguments {
            Some(a) => from_py(a)?,
            None => Value::Null,
        };
        let sb = self.inner.clone();
        let tool = tool.to_string();
        let r = py.detach(move || sb.call(&tool, args));
        match r {
            Ok(v) => to_py(py, &v),
            Err(e) => Err(tool_err(e)),
        }
    }

    /// Call any tool without raising: returns `{"ok": True, "output": ...}` or `{"ok": False, "error": {"code", "message"}}`.
    #[pyo3(signature = (tool, arguments=None))]
    fn execute(&self, py: Python<'_>, tool: &str, arguments: Option<&Bound<'_, PyAny>>) -> PyResult<Py<PyAny>> {
        let args = match arguments {
            Some(a) => from_py(a)?,
            None => Value::Null,
        };
        let sb = self.inner.clone();
        let tool = tool.to_string();
        let r = py.detach(move || sb.call(&tool, args));
        let v = match r {
            Ok(o) => serde_json::json!({"ok": true, "output": o}),
            Err(e) => serde_json::json!({"ok": false, "error": {"code": e.code, "message": e.message}}),
        };
        to_py(py, &v)
    }

    /// Run shell code. Returns `{"stdout", "stderr", "exit_code", "cwd", ...}`.
    #[pyo3(signature = (command, stdin=None))]
    fn bash(&self, py: Python<'_>, command: &str, stdin: Option<&str>) -> PyResult<Py<PyAny>> {
        let mut a = serde_json::json!({"command": command});
        if let Some(s) = stdin {
            a["stdin"] = Value::String(s.into());
        }
        self.call_json(py, "bash", a)
    }

    /// Read a file. Returns `{"content", "encoding", "total_lines", ...}`.
    #[pyo3(signature = (path, offset=None, limit=None, line_numbers=false))]
    fn read(&self, py: Python<'_>, path: &str, offset: Option<usize>, limit: Option<usize>, line_numbers: bool) -> PyResult<Py<PyAny>> {
        self.call_json(py, "read", serde_json::json!({"path": path, "offset": offset, "limit": limit, "line_numbers": line_numbers}))
    }

    /// Read a file's text directly (convenience).
    fn read_text(&self, py: Python<'_>, path: &str) -> PyResult<String> {
        let sb = self.inner.clone();
        let path = path.to_string();
        let r = py.detach(move || sb.call("read", serde_json::json!({"path": path}))).map_err(tool_err)?;
        Ok(r["content"].as_str().unwrap_or("").to_string())
    }

    /// Create or overwrite a file.
    #[pyo3(signature = (path, content, append=false, encoding=None, create_parents=true))]
    fn write(&self, py: Python<'_>, path: &str, content: &str, append: bool, encoding: Option<&str>, create_parents: bool) -> PyResult<Py<PyAny>> {
        self.call_json(py, "write", serde_json::json!({"path": path, "content": content, "append": append, "encoding": encoding, "create_parents": create_parents}))
    }

    /// Replace `old_string` with `new_string` (must match once unless `replace_all`).
    #[pyo3(signature = (path, old_string, new_string, replace_all=false))]
    fn edit(&self, py: Python<'_>, path: &str, old_string: &str, new_string: &str, replace_all: bool) -> PyResult<Py<PyAny>> {
        self.call_json(py, "edit", serde_json::json!({"path": path, "old_string": old_string, "new_string": new_string, "replace_all": replace_all}))
    }

    /// Delete a file or directory.
    #[pyo3(signature = (path, recursive=false, force=false))]
    fn delete(&self, py: Python<'_>, path: &str, recursive: bool, force: bool) -> PyResult<Py<PyAny>> {
        self.call_json(py, "delete", serde_json::json!({"path": path, "recursive": recursive, "force": force}))
    }

    /// State and telemetry.
    #[pyo3(signature = (recent=true))]
    fn status(&self, py: Python<'_>, recent: bool) -> PyResult<Py<PyAny>> {
        self.call_json(py, "status", serde_json::json!({"recent": recent}))
    }

    /// LLM-ready tool definitions for the enabled tools: `[{"name", "description", "input_schema"}]`.
    fn tool_specs(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        to_py(py, &serde_json::to_value(self.inner.tool_specs()).unwrap())
    }

    /// Names of the enabled tools.
    fn enabled_tools(&self) -> Vec<String> {
        self.inner.enabled_tools()
    }

    /// Serialize drives (except host directories) and shell state to a JSON string.
    fn snapshot(&self, py: Python<'_>) -> PyResult<String> {
        let sb = self.inner.clone();
        py.detach(move || sb.snapshot()).map(|s| s.to_json()).map_err(build_err)
    }

    /// Replace the state with a snapshot (JSON string).
    fn restore(&self, py: Python<'_>, snapshot: &str) -> PyResult<()> {
        let snap = SandboxSnapshot::from_json(snapshot).map_err(build_err)?;
        let sb = self.inner.clone();
        py.detach(move || sb.restore(&snap)).map_err(build_err)
    }

    /// Return to the state at creation (host directories are not reverted).
    fn reset(&self, py: Python<'_>) -> PyResult<()> {
        let sb = self.inner.clone();
        py.detach(move || sb.reset()).map_err(build_err)
    }

    /// Independent copy of the current state (memory-only drives; host directories shared).
    fn fork(&self, py: Python<'_>) -> PyResult<Sandbox> {
        let sb = self.inner.clone();
        let f = py.detach(move || sb.fork()).map_err(build_err)?;
        Ok(Sandbox { inner: Arc::new(f) })
    }

    /// Flush JSON drives to their files.
    fn sync(&self, py: Python<'_>) -> PyResult<()> {
        let sb = self.inner.clone();
        py.detach(move || sb.sync()).map_err(build_err)
    }

    /// Serialize one drive to the JSON snapshot format.
    fn export_drive(&self, py: Python<'_>, mount_path: &str) -> PyResult<String> {
        let sb = self.inner.clone();
        let p = mount_path.to_string();
        py.detach(move || sb.export_drive(&p)).map(|s| s.to_json_pretty()).map_err(build_err)
    }

    /// Cancel the call currently running in another thread.
    fn cancel(&self) {
        self.inner.cancel()
    }

    /// Register or replace a tool implementation: `fn(input: dict) -> dict`.
    fn set_tool(&self, name: &str, func: Py<PyAny>) {
        self.inner.set_tool_handler(name, Arc::new(PyTool(func)));
    }

    /// Install a shell command implemented in Python: `fn(ctx) -> int | str | None`.
    ///
    /// `fs_read` / `fs_write` restrict which paths `ctx.read_file` / `ctx.write_file` may touch.
    #[pyo3(signature = (name, func, summary=None, usage=None, fs_read=None, fs_write=None))]
    fn add_command(&self, name: &str, func: Py<PyAny>, summary: Option<&str>, usage: Option<&str>, fs_read: Option<Vec<String>>, fs_write: Option<Vec<String>>) {
        let mut e = CommandEntry::new(name, &format!("python:{}", name), py_command(func, summary.unwrap_or(""), usage.unwrap_or("")));
        e.fs_read = fs_read;
        e.fs_write = fs_write;
        self.inner.add_command(e);
    }

    /// Remove a shell command.
    fn remove_command(&self, name: &str) -> bool {
        self.inner.remove_command(name)
    }

    /// The effective config as a dict.
    fn config(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        to_py(py, &serde_json::to_value(self.inner.config()).unwrap())
    }

    fn __repr__(&self) -> String {
        let c = self.inner.config();
        format!("<jadebox.Sandbox name={:?} tools={:?}>", c.name, self.inner.enabled_tools())
    }
}

impl Sandbox {
    fn call_json(&self, py: Python<'_>, tool: &str, args: Value) -> PyResult<Py<PyAny>> {
        let sb = self.inner.clone();
        let tool = tool.to_string();
        let r = py.detach(move || sb.call(&tool, args));
        match r {
            Ok(v) => to_py(py, &v),
            Err(e) => Err(tool_err(e)),
        }
    }
}

/// JSON Schema of the config format.
#[pyfunction]
fn config_schema(py: Python<'_>) -> PyResult<Py<PyAny>> {
    to_py(py, &Config::json_schema())
}

/// Validate a config (dict, JSON string or path). Returns the normalized config dict; raises `JadeBoxError`.
#[pyfunction]
fn validate_config(py: Python<'_>, config: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
    let c = parse_config(config)?;
    to_py(py, &serde_json::to_value(c).unwrap())
}

/// Bundled command modules: `{"modules": {name: summary}, "packs": {name: [names]}}`.
#[pyfunction]
fn builtin_commands(py: Python<'_>) -> PyResult<Py<PyAny>> {
    let modules: serde_json::Map<String, Value> = jadebox::commands::MODULES.iter().map(|m| (m.0.to_string(), Value::String(m.2.to_string()))).collect();
    let mut packs: serde_json::Map<String, Value> = jadebox::commands::PACKS.iter().map(|p| (p.0.to_string(), serde_json::json!(p.1))).collect();
    packs.insert("all".into(), serde_json::json!(jadebox::commands::pack("all").unwrap()));
    to_py(py, &serde_json::json!({"modules": modules, "packs": packs}))
}

#[pymodule]
fn _jadebox(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_class::<Sandbox>()?;
    m.add_class::<CommandCtx>()?;
    m.add("JadeBoxError", m.py().get_type::<JadeBoxError>())?;
    m.add("ToolError", m.py().get_type::<ToolError>())?;
    m.add_function(wrap_pyfunction!(config_schema, m)?)?;
    m.add_function(wrap_pyfunction!(validate_config, m)?)?;
    m.add_function(wrap_pyfunction!(builtin_commands, m)?)?;
    m.add("__version__", env!("CARGO_PKG_VERSION"))?;
    Ok(())
}
