# JadeBox

A configurable, capability-sandboxed shell and virtual filesystem for agent harnesses, written in Rust. Use it as a Rust library, a Python package (for agent training), a browser/CDN package (WebAssembly), a Node.js client, or a CLI / JSON-RPC server.

- **Tools, not syscalls.** A sandbox exposes `bash`, `read`, `write`, `edit` and `delete` (standard), `status` (always on), and `web_search`, `web_fetch` and `http_request` (opt-in, policed by JadeBox, implemented by you or by the built-in **Wikipedia** provider).
- **Starts empty.** The shell has no commands until the config installs them. Every command is a plugin module: bundled native modules, your own Rust/Python/JS functions, or WebAssembly components you write with the SDK.
- **Container-style limits.** CPUs (parallel pipeline stages), memory, disk, inodes, file size, output size, plugin memory and fuel.
- **One JSON file** defines everything, with a generated JSON Schema, so harnesses can be designed by tools.
- **Built for training.** Deterministic clock and RNG, `snapshot`/`restore`, `reset`, cheap `fork` for parallel rollouts, and calls that release the GIL in Python.

```
┌──────────── your harness (Rust · Python · JS · JSON-RPC) ─────────────┐
│  bash  read  write  edit  delete  status  web_search  web_fetch  http │
└──────────────────────────────┬────────────────────────────────────────┘
                   ┌───────────┴────────────┐
                   │        Sandbox         │  config · policy · telemetry · fork/snapshot
                   ├────────────────────────┤
                   │  Shell (POSIX/Bash ⊂)  │  intrinsics only; commands = plugins
                   │   ├ native modules     │  coreutils, grep, sed, diff …
                   │   ├ host callbacks     │  Rust / Python / JS / RPC
                   │   └ wasm components    │  wasmtime · fuel · memory caps
                   ├────────────────────────┤
                   │   Mount table (VFS)    │  ram · json · host (cap-std) · overlay
                   └────────────────────────┘
```

## Quick start

### CLI

```bash
cargo build --release -p jadebox-cli            # add --features wasm for WebAssembly plugins
./target/release/jadebox repl                   # dev preset: every bundled command
./target/release/jadebox run -C examples/configs/training.json -c 'grep ERROR data/log.txt'
./target/release/jadebox serve -C my.json       # JSON-RPC over stdio (docs/RPC.md)
./target/release/jadebox schema > schema.json
```

### Rust

```rust
use jadebox::{Sandbox, tools::{BashInput, EditInput}};

let sb = Sandbox::from_json(r#"{
    "resources": {"cpus": 2, "memory_mb": 128},
    "shell": {"cwd": "/work", "commands": ["pack:coreutils", "pack:text"]}
}"#)?;
let out = sb.bash(BashInput { command: "echo 'fn main() {}' > main.rs && grep -c fn main.rs".into(), stdin: None })?;
assert_eq!(out.stdout, "1\n");
sb.edit(EditInput { path: "main.rs".into(), old_string: "main".into(), new_string: "start".into(), replace_all: false })?;
let specs = sb.tool_specs();            // give these to your model
let any = sb.call("status", serde_json::json!({}))?;   // generic JSON dispatch
```

### Python

```bash
cd bindings/python && pip install maturin && maturin develop --release
```

```python
import jadebox

sb = jadebox.Sandbox("examples/configs/coding-agent.json",
                     tools={"web_fetch": my_fetch})          # you implement web tools
print(sb.bash("ls -R")["stdout"])
tools = jadebox.anthropic_tools(sb)                           # or openai_tools(sb)
results = jadebox.run_tool_calls(sb, model_tool_calls)        # never raises

env = sb.fork()                                               # parallel rollouts
snap = env.snapshot(); env.restore(snap); env.reset()
```

### Browser (CDN)

```html
<script type="module">
  import { Sandbox } from "https://cdn.jsdelivr.net/gh/lucky-edgelord/JadeBox@<tag-or-commit>/bindings/web/dist/jadebox.js";
  // after `npm publish`: https://cdn.jsdelivr.net/npm/jadebox-web@0.1.0/dist/jadebox.js
  const sb = await Sandbox.create({
    tools: { web_search: { enabled: true, provider: { name: "wikipedia" } },
             web_fetch:  { enabled: true, provider: { name: "wikipedia" } } },
    shell: { commands: ["pack:coreutils", "pack:text"] },
  });
  const { results } = await sb.webSearch("Ada Lovelace");
  await sb.webFetch(results[0].url, { save_to: "/notes/ada.txt" });
  console.log((await sb.bash("grep -c Babbage /notes/ada.txt")).stdout);
</script>
```

Full guide: **[bindings/web/USAGE.md](bindings/web/USAGE.md)**. Playground: [`bindings/web/demo/index.html`](bindings/web/demo/index.html).

### Node.js (CLI server client)

```js
import { JadeBox } from "./bindings/js/jadebox.mjs";
const jb = new JadeBox({ config: "my.json", tools: { web_search: async ({ query }) => ({ results: [] }) } });
console.log((await jb.bash("echo hi")).stdout);
```

## A config

```json
{
  "name": "greenhouse-controller",
  "resources": {"cpus": 1, "memory_mb": 16, "disk_mb": 8, "max_inodes": 2000},
  "filesystem": {"mounts": [
    {"path": "/", "type": "ram", "files": {"etc/device.conf": "zone=north\n"}},
    {"path": "/var/state", "type": "json", "source": "state.json", "flush": "on_write"}
  ]},
  "tools": {
    "delete": false,
    "http_request": {"enabled": true, "allowed_domains": ["device.local"], "allowed_methods": ["GET", "POST"]}
  },
  "shell": {
    "cwd": "/var/state",
    "disable_intrinsics": ["eval"],
    "commands": [
      "builtin:echo", "builtin:cat", "builtin:grep",
      {"name": "sensor", "source": "host:sensor"},
      {"name": "lint", "source": "wasm:plugins/lint.wasm", "fs_read": ["/var/state"], "fuel": 100000000}
    ]
  }
}
```

More in [`examples/configs`](examples/configs); full reference in [docs/CONFIG.md](docs/CONFIG.md).

## Documentation

| Document | Contents |
|---|---|
| [docs/SPEC.md](docs/SPEC.md) | Architecture, invariants, VFS, tool API, shell language, plugin system, error codes, and corrections to the original draft |
| [docs/CONFIG.md](docs/CONFIG.md) | Every config field |
| [docs/PLUGINS.md](docs/PLUGINS.md) | Writing commands: WebAssembly SDK, Rust, Python, JS, RPC |
| [docs/RPC.md](docs/RPC.md) | JSON-RPC protocol and host callbacks |
| [wit/jadebox-plugin.wit](wit/jadebox-plugin.wit) | Plugin interface |
| [bindings/python/README.md](bindings/python/README.md) | Python API |
| [bindings/web/USAGE.md](bindings/web/USAGE.md) | Browser / CDN package: loading, config, Wikipedia provider, JS commands, LLM loops |

## Repository layout

```
crates/
  jadebox-vfs/         VFS, drives, quotas, snapshots
  jadebox-shell/       parser, interpreter, Command API
  jadebox-commands/    bundled command modules
  jadebox-wasm/        wasmtime component host
  jadebox/             config, sandbox, tools, telemetry
  jadebox-cli/         `jadebox` binary
  jadebox-plugin-sdk/  guest SDK (wasm32-wasip2)
bindings/python/       PyO3 package
bindings/web/          browser/CDN package (wasm-bindgen); dist/ is committed for jsDelivr
bindings/js/           Node.js client for `jadebox serve`
examples/configs/      sample sandboxes
examples/plugins/      sample WebAssembly plugin (wordfreq)
schema/                generated config JSON Schema
wit/                   plugin WIT world
```

## Development

```bash
cargo test --workspace                                   # Rust (VFS, shell, commands, sandbox)
cargo build -p jadebox --no-default-features --target wasm32-unknown-unknown   # browser core
(cd examples/plugins/wordfreq && cargo build --release --target wasm32-wasip2)
cargo build -p jadebox-cli --features wasm
(cd bindings/python && maturin develop && pytest tests)
(cd bindings/js && JADEBOX_BIN=../../target/debug/jadebox node --test test.mjs)
(cd bindings/web && ./build.sh && node --test test/node.test.mjs)    # needs wasm-bindgen-cli 0.2.130
```

## Status and limitations

- **No execution budgets yet.** Wall-clock timeouts and step limits were removed for now; long-running calls can be cancelled (`cancel()`, exit 130). WebAssembly plugins also have fuel and memory caps.
- **Shell subset.** No arrays, job control, file descriptors above 2, process substitution or aliases (see [SPEC §5](docs/SPEC.md#5-shell-language)).
- **Not captured by snapshots:** host directories (shared by forks, not reverted by `reset`).
- **CPU limit** means parallel pipeline stages, not OS-level CPU pinning.
- **Memory accounting** covers drives, pipe buffers and captured output, not interpreter variables or native plugin heap.
