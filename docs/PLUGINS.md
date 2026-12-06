# Writing commands

The JadeBox shell starts empty. Every command is a plugin, and there are four ways to write one. All four see the same things: arguments, environment, working directory, stdin/stdout/stderr, the sandbox filesystem (filtered by `fs_read` / `fs_write`), the sandbox clock, and the external tools granted in `tools`.

| Kind | Language | Isolation | Use when |
|---|---|---|---|
| WebAssembly component | Rust, C, Go, JS, Python… (anything targeting components) | Full: memory cap, fuel, no ambient authority | Distributing commands, untrusted code, edge devices |
| Native Rust | Rust | Same process | Built into your own harness binary |
| Python / JS callback | Python, JavaScript | Same process (Python) or client process (JS/RPC) | Prototyping, wrapping existing code or hardware |
| RPC client command | Any language speaking JSON-RPC | Client process | Harnesses in other languages |

## WebAssembly (recommended for distribution)

```bash
rustup target add wasm32-wasip2
cargo new --lib mycmd && cd mycmd
```

`Cargo.toml`:

```toml
[lib]
crate-type = ["cdylib"]

[dependencies]
jadebox-plugin-sdk = { git = "https://github.com/lucky-edgelord/JadeBox" }
```

`src/lib.rs`:

```rust
use jadebox_plugin_sdk::{export_command, fs, EnvVar, Guest};

struct Count;

impl Guest for Count {
    fn run(args: Vec<String>, _env: Vec<EnvVar>, _cwd: String) -> u8 {
        let Some(dir) = args.get(1) else {
            eprintln!("usage: count DIR");
            return 2;
        };
        match fs::list_dir(dir) {
            Ok(entries) => { println!("{}", entries.len()); 0 }
            Err(e) => { eprintln!("count: {dir}: {e}"); 1 }
        }
    }
}

export_command!(Count);
```

```bash
cargo build --release --target wasm32-wasip2
# target/wasm32-wasip2/release/mycmd.wasm is a component
```

Config:

```json
{"shell": {"commands": [
  {"name": "count", "source": "wasm:plugins/mycmd.wasm", "fs_read": ["/workspace"],
   "summary": "count directory entries", "usage": "count DIR", "fuel": 100000000}
]}}
```

Build JadeBox with the `wasm` feature (`cargo build -p jadebox-cli --features wasm`, `maturin develop --features wasm`).

SDK surface:

- `Guest::run(args, env, cwd) -> u8`, where `args[0]` is the command name.
- `fs::{stat, read_file, read_to_string, write, append, write_file, remove, mkdir, list_dir, rename, exists}`. Paths are relative to `cwd`.
- `io::{print, eprint, stdin_all, read_stdin, write_stdout, write_stderr}`. `println!` and `std::io::stdin()` also work through WASI. Use one mechanism per stream, because output from the two is concatenated rather than interleaved.
- `host::call_tool(name, json) -> Result<String, String>` and `host::now_ms()`.
- `getenv(&env, "KEY")`.

Other languages: implement the `command` world in [`wit/jadebox-plugin.wit`](../wit/jadebox-plugin.wit) with your language's component tooling (`componentize-py`, `jco componentize`, `wit-bindgen c` + `wasm-tools component new`, TinyGo). A core `.wasm` module is rejected; it must be a component.

Limits per invocation: `memory_mb` (default `resources.plugin_memory_mb`), `fuel` (default `resources.plugin_fuel`). A trap exits with status 126 and a message such as `plugin trapped: out of fuel`; cancellation exits with 130.

## Native Rust

```rust
use jadebox::{Config, Sandbox};
use jadebox::shell::{command_fn, Command, CommandContext, CommandHelp};
use std::io::Write;

let sb = Sandbox::builder(Config::from_json(r#"{"shell": {"commands": ["host:hello"]}}"#)?)
    .command("hello", command_fn("say hello", "hello [NAME]", |ctx| {
        let who = ctx.args().first().cloned().unwrap_or_else(|| "world".into());
        let _ = writeln!(ctx.stdout, "hello {who}");
        0
    }))
    .build()?;
```

Or implement `Command` on your own type for richer help or state. `CommandContext` gives you `argv`, `env`, `cwd`, `stdin`, `stdout`, `stderr`, `fs` (an `FsView`), `budget.check()` (cancellation), `host.now_ms()` and `call_tool(name, json)`.

To contribute a module to the bundled set, add a function to `crates/jadebox-commands` and a row to `MODULES`.

## Python

```python
def sensor(ctx):
    """Read a sensor: sensor temp|humidity"""
    ctx.write(f"{read_hw(ctx.args[0])}\n")
    return 0

sb = jadebox.Sandbox({"shell": {"commands": ["host:sensor"]}}, commands={"sensor": sensor})
sb.add_command("report", report_fn, summary="write a report", fs_write=["/out"])
```

`ctx`: `argv`, `args`, `env`, `cwd`, `stdin`, `stdin_bytes`, `write`, `write_err`, `read_file`, `write_file`, `list_dir`, `exists`. Return an int, a string (stdout) or `None`. Exceptions become exit status 1 with the message on stderr.

## JavaScript / JSON-RPC

```js
const jb = new JadeBox({
  config: "cfg.json",            // lists "host:hello"
  commands: { hello: ({ argv, stdin }) => `hello ${argv[1]}\n` },
});
```

Any RPC client can do the same by answering `host/run_command` requests; see [RPC.md](RPC.md).
