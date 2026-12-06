//! `jadebox` command-line tool.

use jadebox::shell::{Command, CommandContext, CommandHelp};
use jadebox::tools::BashInput;
use jadebox::{Bindings, Config, Sandbox};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::process::ExitCode;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

const USAGE: &str = "\
JadeBox — a configurable sandboxed shell for agent harnesses

USAGE:
    jadebox run   [-C CONFIG] (-c COMMAND | SCRIPT_FILE) [--json]
    jadebox repl  [-C CONFIG]
    jadebox serve [-C CONFIG]          JSON-RPC 2.0 over stdin/stdout
    jadebox tools [-C CONFIG]          print tool definitions (JSON)
    jadebox status [-C CONFIG]         print the status report of a fresh sandbox
    jadebox check CONFIG               validate a config file
    jadebox schema                     print the config JSON Schema

Without -C, run/repl use a development preset with every built-in command
installed. Sandboxes built from a config start with no commands unless the
config lists them.";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match real_main(args) {
        Ok(code) => ExitCode::from(code),
        Err(e) => {
            eprintln!("jadebox: {}", e);
            ExitCode::from(2)
        }
    }
}

struct Args {
    config: Option<String>,
    command: Option<String>,
    json: bool,
    rest: Vec<String>,
}

fn parse_args(a: &[String]) -> Result<Args, String> {
    let mut out = Args { config: None, command: None, json: false, rest: vec![] };
    let mut i = 0;
    while i < a.len() {
        match a[i].as_str() {
            "-C" | "--config" => {
                i += 1;
                out.config = Some(a.get(i).ok_or("-C needs a file")?.clone());
            }
            "-c" => {
                i += 1;
                out.command = Some(a.get(i).ok_or("-c needs a command")?.clone());
            }
            "--json" => out.json = true,
            other => out.rest.push(other.to_string()),
        }
        i += 1;
    }
    Ok(out)
}

fn load_config(path: &Option<String>, dev_default: bool) -> Result<Config, String> {
    match path {
        Some(p) => Config::from_file(p).map_err(|e| e.to_string()),
        None if dev_default => Config::from_json(r#"{"name": "dev", "resources": {"cpus": 4}, "shell": {"cwd": "/home", "env": {"HOME": "/home"}, "commands": ["pack:all"]}}"#).map_err(|e| e.to_string()),
        None => Ok(Config::default()),
    }
}

fn real_main(argv: Vec<String>) -> Result<u8, String> {
    let Some(sub) = argv.first().cloned() else {
        println!("{}", USAGE);
        return Ok(0);
    };
    let args = parse_args(&argv[1..])?;
    match sub.as_str() {
        "-h" | "--help" | "help" => {
            println!("{}", USAGE);
            Ok(0)
        }
        "--version" | "version" => {
            println!("jadebox {}", env!("CARGO_PKG_VERSION"));
            Ok(0)
        }
        "schema" => {
            println!("{}", serde_json::to_string_pretty(&Config::json_schema()).unwrap());
            Ok(0)
        }
        "check" => {
            let path = args.config.clone().or(args.rest.first().cloned()).ok_or("check needs a config file")?;
            let cfg = Config::from_file(&path).map_err(|e| e.to_string())?;
            let sb = Sandbox::from_bindings(cfg, rpc_free_bindings(&path)?).map_err(|e| e.to_string())?;
            println!("ok: {} tools, {} commands", sb.tool_specs().len(), sb.status().shell.commands.len());
            Ok(0)
        }
        "tools" => {
            let sb = Sandbox::new(load_config(&args.config, false)?).map_err(|e| e.to_string())?;
            println!("{}", serde_json::to_string_pretty(&sb.tool_specs()).unwrap());
            Ok(0)
        }
        "status" => {
            let sb = Sandbox::new(load_config(&args.config, false)?).map_err(|e| e.to_string())?;
            println!("{}", serde_json::to_string_pretty(&sb.status()).unwrap());
            Ok(0)
        }
        "run" => {
            let cfg = load_config(&args.config, true)?;
            let sb = Sandbox::new(cfg).map_err(|e| e.to_string())?;
            let src = match (&args.command, args.rest.first()) {
                (Some(c), _) => c.clone(),
                (None, Some(f)) => std::fs::read_to_string(f).map_err(|e| format!("{}: {}", f, e))?,
                (None, None) => {
                    let mut s = String::new();
                    io::stdin().read_to_string(&mut s).map_err(|e| e.to_string())?;
                    s
                }
            };
            let out = sb.bash(BashInput { command: src, stdin: None }).map_err(|e| e.to_string())?;
            if args.json {
                println!("{}", serde_json::to_string_pretty(&out).unwrap());
            } else {
                print!("{}", out.stdout);
                eprint!("{}", out.stderr);
            }
            let _ = sb.sync();
            Ok(out.exit_code.clamp(0, 255) as u8)
        }
        "repl" => repl(load_config(&args.config, true)?),
        "serve" => serve(load_config(&args.config, false)?, args.config.clone()),
        other => Err(format!("unknown subcommand `{}`\n\n{}", other, USAGE)),
    }
}

/// For `check`: stand-ins for host commands so configs referencing them validate.
fn rpc_free_bindings(path: &str) -> Result<Bindings, String> {
    let cfg = Config::from_file(path).map_err(|e| e.to_string())?;
    let mut b = Bindings::default();
    for spec in &cfg.shell.commands {
        let src = match spec {
            jadebox::config::CommandSpec::Source(s) => s.clone(),
            jadebox::config::CommandSpec::Full(d) => d.source.clone(),
        };
        if let Some(id) = src.strip_prefix("host:") {
            b.commands.insert(id.into(), jadebox::shell::command_fn("host command (not connected)", "", |ctx| ctx.fail("not connected")));
        }
    }
    Ok(b)
}

fn repl(cfg: Config) -> Result<u8, String> {
    let sb = Sandbox::new(cfg).map_err(|e| e.to_string())?;
    let st = sb.status();
    eprintln!("JadeBox {} — sandbox `{}` ({} commands). `help` lists commands, Ctrl-D exits.", env!("CARGO_PKG_VERSION"), st.name, st.shell.commands.len());
    let stdin = io::stdin();
    let mut buf = String::new();
    let mut code = 0;
    loop {
        let cwd = sb.status().shell.cwd;
        eprint!("{}", if buf.is_empty() { format!("jadebox:{}$ ", cwd) } else { "> ".to_string() });
        let _ = io::stderr().flush();
        let mut line = String::new();
        if stdin.lock().read_line(&mut line).map_err(|e| e.to_string())? == 0 {
            break;
        }
        buf.push_str(&line);
        if let Err(e) = jadebox::shell::Shell::check_syntax(&buf) {
            if e.incomplete {
                continue;
            }
        }
        let out = sb.bash(BashInput { command: std::mem::take(&mut buf), stdin: None }).map_err(|e| e.to_string())?;
        print!("{}", out.stdout);
        let _ = io::stdout().flush();
        eprint!("{}", out.stderr);
        code = out.exit_code;
    }
    let _ = sb.sync();
    Ok(code.clamp(0, 255) as u8)
}

// ------------------------------------------------------------------ JSON-RPC server

type Reader = Arc<Mutex<BufReader<io::Stdin>>>;
type Writer = Arc<Mutex<io::Stdout>>;

fn send(out: &Writer, v: &Value) {
    let mut o = out.lock().unwrap();
    let _ = writeln!(o, "{}", v);
    let _ = o.flush();
}

/// Ask the client to perform something and wait for its reply.
fn host_call(input: &Reader, out: &Writer, counter: &AtomicU64, method: &str, params: Value) -> Result<Value, String> {
    let id = format!("host-{}", counter.fetch_add(1, Ordering::Relaxed));
    send(out, &json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
    let mut r = input.lock().unwrap();
    loop {
        let mut line = String::new();
        if r.read_line(&mut line).map_err(|e| e.to_string())? == 0 {
            return Err("client closed the connection".into());
        }
        let Ok(msg) = serde_json::from_str::<Value>(&line) else { continue };
        if msg.get("id").and_then(|v| v.as_str()) == Some(id.as_str()) && msg.get("method").is_none() {
            if let Some(e) = msg.get("error") {
                return Err(e.get("message").and_then(|m| m.as_str()).unwrap_or("host error").to_string());
            }
            return Ok(msg.get("result").cloned().unwrap_or(Value::Null));
        }
        // Any other request while we wait is refused (calls are sequential).
        if let Some(rid) = msg.get("id") {
            send(out, &json!({"jsonrpc": "2.0", "id": rid, "error": {"code": -32000, "message": "server is busy waiting for a host reply"}}));
        }
    }
}

/// A shell command implemented by the RPC client (`host:ID`).
struct RpcCommand {
    id: String,
    input: Reader,
    out: Writer,
    counter: Arc<AtomicU64>,
}

impl Command for RpcCommand {
    fn run(&self, ctx: &mut CommandContext<'_>) -> i32 {
        let stdin = ctx.read_stdin().unwrap_or_default();
        let params = json!({
            "command": self.id, "argv": ctx.argv, "env": ctx.env, "cwd": ctx.cwd,
            "stdin": String::from_utf8_lossy(&stdin),
        });
        match host_call(&self.input, &self.out, &self.counter, "host/run_command", params) {
            Ok(v) => {
                let _ = ctx.stdout.write_all(v.get("stdout").and_then(|s| s.as_str()).unwrap_or("").as_bytes());
                let _ = ctx.stderr.write_all(v.get("stderr").and_then(|s| s.as_str()).unwrap_or("").as_bytes());
                v.get("exit_code").and_then(|c| c.as_i64()).unwrap_or(0) as i32
            }
            Err(e) => ctx.fail(e),
        }
    }
    fn help(&self) -> CommandHelp {
        CommandHelp::new("command implemented by the RPC client", "")
    }
}

fn serve(cfg: Config, _path: Option<String>) -> Result<u8, String> {
    let input: Reader = Arc::new(Mutex::new(BufReader::new(io::stdin())));
    let out: Writer = Arc::new(Mutex::new(io::stdout()));
    let counter = Arc::new(AtomicU64::new(1));

    // Every host-implemented piece is forwarded to the client.
    let mut bindings = Bindings::default();
    let mut host_tools: Vec<String> = Vec::new();
    // Tools with a built-in provider run in the server; the rest are forwarded to the client.
    let provided = |p: bool| p && cfg!(feature = "wikipedia");
    for (name, on) in [
        ("web_search", cfg.tools.web_search.enabled && !provided(cfg.tools.web_search.provider.is_some())),
        ("web_fetch", cfg.tools.web_fetch.enabled && !provided(cfg.tools.web_fetch.provider.is_some())),
        ("http_request", cfg.tools.http_request.enabled),
    ] {
        if on {
            host_tools.push(name.into());
        }
    }
    host_tools.extend(cfg.tools.custom.keys().cloned());
    for name in host_tools {
        let (i, o, c, n) = (input.clone(), out.clone(), counter.clone(), name.clone());
        let h = move |v: Value| host_call(&i, &o, &c, "host/call_tool", json!({"name": n, "input": v}));
        bindings.handlers.insert(name, Arc::new(h));
    }
    for spec in &cfg.shell.commands {
        let src = match spec {
            jadebox::config::CommandSpec::Source(s) => s.clone(),
            jadebox::config::CommandSpec::Full(d) => d.source.clone(),
        };
        if let Some(id) = src.strip_prefix("host:") {
            bindings.commands.insert(id.into(), Arc::new(RpcCommand { id: id.into(), input: input.clone(), out: out.clone(), counter: counter.clone() }));
        }
    }

    let mut sandboxes: BTreeMap<String, Arc<Sandbox>> = BTreeMap::new();
    sandboxes.insert("main".into(), Arc::new(Sandbox::from_bindings(cfg, bindings.clone()).map_err(|e| e.to_string())?));
    let mut next_id = 1u64;

    loop {
        let mut line = String::new();
        {
            let mut r = input.lock().unwrap();
            if r.read_line(&mut line).map_err(|e| e.to_string())? == 0 {
                break;
            }
        }
        if line.trim().is_empty() {
            continue;
        }
        let msg: Value = match serde_json::from_str(&line) {
            Ok(v) => v,
            Err(e) => {
                send(&out, &json!({"jsonrpc": "2.0", "id": null, "error": {"code": -32700, "message": format!("parse error: {}", e)}}));
                continue;
            }
        };
        let id = msg.get("id").cloned().unwrap_or(Value::Null);
        let method = msg.get("method").and_then(|m| m.as_str()).unwrap_or("").to_string();
        let params = msg.get("params").cloned().unwrap_or(json!({}));
        let sid = params.get("sandbox").and_then(|s| s.as_str()).unwrap_or("main").to_string();
        let reply = |result: Result<Value, (i64, String)>| {
            let v = match result {
                Ok(r) => json!({"jsonrpc": "2.0", "id": id, "result": r}),
                Err((code, m)) => json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": m}}),
            };
            if !id.is_null() {
                send(&out, &v);
            }
        };
        if method == "shutdown" {
            reply(Ok(json!({})));
            break;
        }
        let sb = match sandboxes.get(&sid) {
            Some(s) => s.clone(),
            None => {
                reply(Err((-32602, format!("no sandbox `{}`", sid))));
                continue;
            }
        };
        let res: Result<Value, (i64, String)> = match method.as_str() {
            "initialize" => Ok(json!({"server": "jadebox", "version": env!("CARGO_PKG_VERSION"), "sandbox": sid, "tools": sb.tool_specs()})),
            "tools/list" => Ok(json!({"tools": sb.tool_specs()})),
            "tools/call" => {
                let name = params.get("name").and_then(|n| n.as_str()).unwrap_or("");
                let a = params.get("arguments").cloned().unwrap_or(json!({}));
                Ok(match sb.call(name, a) {
                    Ok(o) => json!({"ok": true, "output": o}),
                    Err(e) => json!({"ok": false, "error": e}),
                })
            }
            "sandbox/status" => Ok(serde_json::to_value(sb.status()).unwrap()),
            "sandbox/snapshot" => sb.snapshot().map(|s| serde_json::to_value(s).unwrap()).map_err(|e| (-32000, e.to_string())),
            "sandbox/restore" => match serde_json::from_value::<jadebox::SandboxSnapshot>(params.get("snapshot").cloned().unwrap_or_default()) {
                Ok(s) => sb.restore(&s).map(|_| json!({})).map_err(|e| (-32000, e.to_string())),
                Err(e) => Err((-32602, format!("invalid snapshot: {}", e))),
            },
            "sandbox/reset" => sb.reset().map(|_| json!({})).map_err(|e| (-32000, e.to_string())),
            "sandbox/sync" => sb.sync().map(|_| json!({})).map_err(|e| (-32000, e.to_string())),
            "sandbox/fork" => match sb.fork() {
                Ok(f) => {
                    let nid = format!("fork-{}", next_id);
                    next_id += 1;
                    sandboxes.insert(nid.clone(), Arc::new(f));
                    Ok(json!({"sandbox": nid}))
                }
                Err(e) => Err((-32000, e.to_string())),
            },
            "sandbox/close" => {
                if sid == "main" {
                    Err((-32602, "the main sandbox cannot be closed; use shutdown".into()))
                } else {
                    sandboxes.remove(&sid);
                    Ok(json!({}))
                }
            }
            "sandbox/list" => Ok(json!({"sandboxes": sandboxes.keys().collect::<Vec<_>>()})),
            "" => Err((-32600, "missing method".into())),
            m => Err((-32601, format!("unknown method `{}`", m))),
        };
        reply(res);
    }
    for s in sandboxes.values() {
        let _ = s.sync();
    }
    Ok(0)
}
