//! JadeBox for browsers and JavaScript runtimes.
//!
//! This is the low-level wasm-bindgen layer; `js/jadebox.js` wraps it in a
//! friendly async API. Values cross the boundary as JSON strings, and tool
//! results use the envelope `{"ok": true, "output": ...}` /
//! `{"ok": false, "error": {"code", "message"}}`.
//!
//! Host tools (web_search, web_fetch, http_request, custom tools) are
//! asynchronous in JavaScript, so they use a split flow: `hostPrepare` (policy),
//! then the JS implementation or `providerRequest` + `fetch` + `providerResponse`,
//! then `hostFinish` (limits, `save_to`, telemetry).

use jadebox::shell::{Command, CommandContext, CommandEntry, CommandHelp};
use jadebox::vfs::{FnClock, WriteMode};
use jadebox::{Bindings, Config, Sandbox, SandboxSnapshot, ToolError, ToolHandler, ToolResult};
use js_sys::{Array, Function, Object, Reflect};
use serde_json::{json, Value};
use std::sync::Arc;
use wasm_bindgen::prelude::*;
use wasm_bindgen::JsCast;

fn ok(v: Value) -> String {
    json!({"ok": true, "output": v}).to_string()
}

fn fail(e: ToolError) -> String {
    json!({"ok": false, "error": {"code": e.code, "message": e.message}}).to_string()
}

fn envelope(r: ToolResult<Value>) -> String {
    match r {
        Ok(v) => ok(v),
        Err(e) => fail(e),
    }
}

fn parse_json(s: &str) -> ToolResult<Value> {
    serde_json::from_str(s).map_err(|e| ToolError::new("invalid_input", format!("invalid JSON: {}", e)))
}

fn js_err(e: impl std::fmt::Display) -> JsError {
    JsError::new(&e.to_string())
}

/// JavaScript functions are not Send/Sync, but wasm32-unknown-unknown is single-threaded.
struct JsFn(Function);
unsafe impl Send for JsFn {}
unsafe impl Sync for JsFn {}

fn js_to_json(v: &JsValue) -> Result<Value, String> {
    if v.is_undefined() || v.is_null() {
        return Ok(Value::Null);
    }
    let s = js_sys::JSON::stringify(v).map_err(|e| format!("{:?}", e))?;
    serde_json::from_str(&String::from(s)).map_err(|e| e.to_string())
}

fn json_to_js(v: &Value) -> JsValue {
    js_sys::JSON::parse(&v.to_string()).unwrap_or(JsValue::NULL)
}

fn js_message(e: &JsValue) -> String {
    if let Some(err) = e.dyn_ref::<js_sys::Error>() {
        return String::from(err.message());
    }
    e.as_string().unwrap_or_else(|| format!("{:?}", e))
}

/// A synchronous JS tool implementation, used when shell plugins call tools.
struct JsTool(JsFn);

impl ToolHandler for JsTool {
    fn call(&self, input: Value) -> Result<Value, String> {
        let r = self.0 .0.call1(&JsValue::NULL, &json_to_js(&input)).map_err(|e| js_message(&e))?;
        if r.is_instance_of::<js_sys::Promise>() {
            return Err("tools called from inside the shell must be synchronous in the browser".into());
        }
        js_to_json(&r)
    }
}

/// A shell command implemented in JavaScript: `fn(ctx) -> string | number | {stdout, stderr, exit_code}`.
struct JsCommand {
    f: JsFn,
    help: CommandHelp,
}

impl Command for JsCommand {
    fn run(&self, ctx: &mut CommandContext<'_>) -> i32 {
        let stdin = ctx.read_stdin().unwrap_or_default();
        let obj = Object::new();
        let argv: Array = ctx.argv.iter().map(|a| JsValue::from_str(a)).collect();
        let env = Object::new();
        for (k, v) in ctx.env.iter() {
            let _ = Reflect::set(&env, &k.into(), &v.into());
        }
        let set = |k: &str, v: &JsValue| {
            let _ = Reflect::set(&obj, &k.into(), v);
        };
        set("argv", &argv.clone().into());
        set("args", &argv.slice(1, argv.length()).into());
        set("env", &env.into());
        set("cwd", &ctx.cwd.into());
        set("stdin", &String::from_utf8_lossy(&stdin).into_owned().into());

        let cwd = ctx.cwd.to_string();
        let (fs1, fs2, fs3, fs4) = (ctx.fs.clone(), ctx.fs.clone(), ctx.fs.clone(), ctx.fs.clone());
        let (c1, c2, c3, c4) = (cwd.clone(), cwd.clone(), cwd.clone(), cwd);
        let abs = |cwd: &str, p: &str| jadebox::vfs::path::resolve(cwd, p).map_err(|e| JsValue::from(js_sys::Error::new(&e.to_string())));
        let read_file = Closure::<dyn Fn(String) -> Result<String, JsValue>>::new(move |p: String| {
            let p = abs(&c1, &p)?;
            fs1.read(&p).map(|b| String::from_utf8_lossy(&b).into_owned()).map_err(|e| js_sys::Error::new(&e.to_string()).into())
        });
        let write_file = Closure::<dyn Fn(String, String, Option<bool>) -> Result<(), JsValue>>::new(move |p: String, data: String, append: Option<bool>| {
            let p = abs(&c2, &p)?;
            let mode = if append.unwrap_or(false) { WriteMode::Append } else { WriteMode::Truncate };
            fs2.write(&p, data.as_bytes(), mode).map_err(|e| js_sys::Error::new(&e.to_string()).into())
        });
        let list_dir = Closure::<dyn Fn(String) -> Result<Array, JsValue>>::new(move |p: String| {
            let p = abs(&c3, &p)?;
            fs3.list_dir(&p).map(|es| es.into_iter().map(|e| JsValue::from_str(&e.name)).collect()).map_err(|e| js_sys::Error::new(&e.to_string()).into())
        });
        let exists = Closure::<dyn Fn(String) -> bool>::new(move |p: String| abs(&c4, &p).map(|p| fs4.exists(&p)).unwrap_or(false));
        set("readFile", read_file.as_ref());
        set("writeFile", write_file.as_ref());
        set("listDir", list_dir.as_ref());
        set("exists", exists.as_ref());

        let result = self.f.0.call1(&JsValue::NULL, &obj);
        let code = match result {
            Err(e) => {
                let _ = writeln!(ctx.stderr, "{}: {}", ctx.argv[0], js_message(&e));
                1
            }
            Ok(v) if v.is_instance_of::<js_sys::Promise>() => {
                let _ = writeln!(ctx.stderr, "{}: shell commands must be synchronous (the function returned a Promise)", ctx.argv[0]);
                1
            }
            Ok(v) if v.is_undefined() || v.is_null() => 0,
            Ok(v) if v.is_string() => {
                let _ = ctx.stdout.write_all(v.as_string().unwrap_or_default().as_bytes());
                0
            }
            Ok(v) if v.as_f64().is_some() => v.as_f64().unwrap() as i32,
            Ok(v) => {
                let get = |k: &str| Reflect::get(&v, &k.into()).unwrap_or(JsValue::UNDEFINED);
                if let Some(s) = get("stdout").as_string() {
                    let _ = ctx.stdout.write_all(s.as_bytes());
                }
                if let Some(s) = get("stderr").as_string() {
                    let _ = ctx.stderr.write_all(s.as_bytes());
                }
                get("exit_code").as_f64().or_else(|| get("exitCode").as_f64()).unwrap_or(0.0) as i32
            }
        };
        drop((read_file, write_file, list_dir, exists));
        code
    }

    fn help(&self) -> CommandHelp {
        self.help.clone()
    }
}

/// Accept `fn` or `{run, summary?, usage?}`.
fn js_command(v: &JsValue) -> Result<Arc<dyn Command>, String> {
    let get = |k: &str| Reflect::get(v, &k.into()).unwrap_or(JsValue::UNDEFINED);
    let (f, summary, usage) = if let Some(f) = v.dyn_ref::<Function>() {
        (f.clone(), String::new(), String::new())
    } else if let Some(f) = get("run").dyn_ref::<Function>() {
        (f.clone(), get("summary").as_string().unwrap_or_default(), get("usage").as_string().unwrap_or_default())
    } else {
        return Err("expected a function or an object with a `run` function".into());
    };
    Ok(Arc::new(JsCommand { f: JsFn(f), help: CommandHelp::new(&summary, &usage) }))
}

fn bindings() -> Bindings {
    Bindings { clock: Some(Arc::new(FnClock(|| js_sys::Date::now() as u64))), ..Default::default() }
}

/// Low-level sandbox handle (use the `Sandbox` class from `jadebox.js`).
#[wasm_bindgen]
pub struct WasmSandbox {
    inner: Sandbox,
}

#[wasm_bindgen]
impl WasmSandbox {
    /// Build a sandbox from a JSON config string.
    ///
    /// `commands` maps names to JS commands (a function, or `{run, summary, usage}`). Commands the
    /// config lists as `host:NAME` are installed with the config's capabilities; the rest are added
    /// as plain commands.
    #[wasm_bindgen(constructor)]
    pub fn new(config_json: &str, commands: Option<Object>) -> Result<WasmSandbox, JsError> {
        let cfg = Config::from_json(config_json).map_err(js_err)?;
        let mut b = bindings();
        let mut extra = Vec::new();
        if let Some(obj) = commands {
            let referenced: Vec<String> = cfg
                .shell
                .commands
                .iter()
                .filter_map(|c| match c {
                    jadebox::config::CommandSpec::Source(s) => s.strip_prefix("host:").map(|x| x.to_string()),
                    jadebox::config::CommandSpec::Full(d) => d.source.strip_prefix("host:").map(|x| x.to_string()),
                })
                .collect();
            for entry in Object::entries(&obj).iter() {
                let pair: Array = entry.into();
                let name = pair.get(0).as_string().unwrap_or_default();
                let cmd = js_command(&pair.get(1)).map_err(|m| JsError::new(&format!("command `{}`: {}", name, m)))?;
                if referenced.contains(&name) {
                    b.commands.insert(name, cmd);
                } else {
                    extra.push(CommandEntry::new(&name, &format!("js:{}", name), cmd));
                }
            }
        }
        let inner = Sandbox::from_bindings(cfg, b).map_err(js_err)?;
        for e in extra {
            inner.add_command(e);
        }
        Ok(WasmSandbox { inner })
    }

    /// Rebuild from a `snapshot()` string.
    #[wasm_bindgen(js_name = fromSnapshot)]
    pub fn from_snapshot(snapshot_json: &str) -> Result<WasmSandbox, JsError> {
        let snap = SandboxSnapshot::from_json(snapshot_json).map_err(js_err)?;
        Ok(WasmSandbox { inner: Sandbox::from_snapshot(&snap, bindings()).map_err(js_err)? })
    }

    /// Call a non-host tool synchronously. Returns a JSON envelope.
    pub fn call(&self, tool: &str, input_json: &str) -> String {
        match parse_json(input_json) {
            Ok(v) => envelope(self.inner.call(tool, v)),
            Err(e) => fail(e),
        }
    }

    #[wasm_bindgen(js_name = isHostTool)]
    pub fn is_host_tool(&self, tool: &str) -> bool {
        self.inner.is_host_tool(tool)
    }

    /// Validate a host-tool call; the envelope's output is the normalized input.
    #[wasm_bindgen(js_name = hostPrepare)]
    pub fn host_prepare(&self, tool: &str, input_json: &str) -> String {
        envelope(parse_json(input_json).and_then(|v| self.inner.host_call_prepare(tool, v)))
    }

    /// The HTTP GET for a built-in provider (`{url, user_agent}`), or `null` output if the tool has none.
    #[wasm_bindgen(js_name = providerRequest)]
    pub fn provider_request(&self, tool: &str, prepared_json: &str) -> String {
        envelope(parse_json(prepared_json).and_then(|v| self.inner.provider_request(tool, &v)).map(|r| serde_json::to_value(r).unwrap()))
    }

    /// Parse a provider's HTTP response into the raw tool output.
    #[wasm_bindgen(js_name = providerResponse)]
    pub fn provider_response(&self, tool: &str, prepared_json: &str, status: u16, body: &str) -> String {
        envelope(parse_json(prepared_json).and_then(|v| self.inner.provider_response(tool, &v, status, body)))
    }

    /// Finish a host-tool call. `raw_envelope_json` is the implementation's result as an envelope.
    #[wasm_bindgen(js_name = hostFinish)]
    pub fn host_finish(&self, tool: &str, prepared_json: &str, raw_envelope_json: &str, duration_ms: f64) -> String {
        let prepared = match parse_json(prepared_json) {
            Ok(v) => v,
            Err(e) => return fail(e),
        };
        let raw = match parse_json(raw_envelope_json) {
            Ok(env) if env.get("ok").and_then(|v| v.as_bool()) == Some(true) => Ok(env.get("output").cloned().unwrap_or(Value::Null)),
            Ok(env) => Err(ToolError::new(
                env.pointer("/error/code").and_then(|v| v.as_str()).unwrap_or("handler_error"),
                env.pointer("/error/message").and_then(|v| v.as_str()).unwrap_or("tool implementation failed").to_string(),
            )),
            Err(e) => Err(e),
        };
        envelope(self.inner.host_call_finish(tool, &prepared, raw, duration_ms.max(0.0) as u64))
    }

    #[wasm_bindgen(js_name = toolSpecs)]
    pub fn tool_specs(&self) -> String {
        serde_json::to_string(&self.inner.tool_specs()).unwrap()
    }

    pub fn status(&self) -> String {
        serde_json::to_string(&self.inner.status()).unwrap()
    }

    pub fn snapshot(&self) -> Result<String, JsError> {
        self.inner.snapshot().map(|s| s.to_json()).map_err(js_err)
    }

    pub fn restore(&self, snapshot_json: &str) -> Result<(), JsError> {
        let snap = SandboxSnapshot::from_json(snapshot_json).map_err(js_err)?;
        self.inner.restore(&snap).map_err(js_err)
    }

    pub fn reset(&self) -> Result<(), JsError> {
        self.inner.reset().map_err(js_err)
    }

    pub fn fork(&self) -> Result<WasmSandbox, JsError> {
        Ok(WasmSandbox { inner: self.inner.fork().map_err(js_err)? })
    }

    #[wasm_bindgen(js_name = exportDrive)]
    pub fn export_drive(&self, mount_path: &str) -> Result<String, JsError> {
        self.inner.export_drive(mount_path).map(|s| s.to_json_pretty()).map_err(js_err)
    }

    #[wasm_bindgen(js_name = configJson)]
    pub fn config_json(&self) -> String {
        self.inner.config().to_json_pretty()
    }

    /// Install a synchronous JS shell command.
    #[wasm_bindgen(js_name = addCommand)]
    pub fn add_command(&self, name: &str, func: Function, summary: Option<String>, usage: Option<String>) {
        let cmd = JsCommand { f: JsFn(func), help: CommandHelp::new(&summary.unwrap_or_default(), &usage.unwrap_or_default()) };
        self.inner.add_command(CommandEntry::new(name, &format!("js:{}", name), Arc::new(cmd)));
    }

    #[wasm_bindgen(js_name = removeCommand)]
    pub fn remove_command(&self, name: &str) -> bool {
        self.inner.remove_command(name)
    }

    /// Register a synchronous tool implementation (used when shell commands call tools).
    #[wasm_bindgen(js_name = setSyncTool)]
    pub fn set_sync_tool(&self, name: &str, func: Function) {
        self.inner.set_tool_handler(name, Arc::new(JsTool(JsFn(func))));
    }
}

/// JSON Schema of the config format.
#[wasm_bindgen(js_name = configSchema)]
pub fn config_schema() -> String {
    Config::json_schema().to_string()
}

/// Validate a config; returns the normalized config JSON or throws.
#[wasm_bindgen(js_name = validateConfig)]
pub fn validate_config(config_json: &str) -> Result<String, JsError> {
    Config::from_json(config_json).map(|c| c.to_json_pretty()).map_err(js_err)
}

/// Bundled command modules and packs.
#[wasm_bindgen(js_name = builtinCommands)]
pub fn builtin_commands() -> String {
    let modules: serde_json::Map<String, Value> = jadebox::commands::MODULES.iter().map(|m| (m.0.to_string(), Value::String(m.2.to_string()))).collect();
    let mut packs: serde_json::Map<String, Value> = jadebox::commands::PACKS.iter().map(|p| (p.0.to_string(), json!(p.1))).collect();
    packs.insert("all".into(), json!(jadebox::commands::pack("all").unwrap()));
    json!({"modules": modules, "packs": packs}).to_string()
}

#[wasm_bindgen]
pub fn version() -> String {
    env!("CARGO_PKG_VERSION").into()
}
