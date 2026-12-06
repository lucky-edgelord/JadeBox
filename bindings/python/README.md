# jadebox (Python)

Python bindings for [JadeBox](https://github.com/lucky-edgelord/JadeBox), a configurable, capability-sandboxed shell and virtual filesystem for agent harnesses and agent training.

```bash
pip install maturin
maturin develop --release          # from bindings/python
# WebAssembly plugin support:
maturin develop --release --features wasm
```

## Quick start

```python
import jadebox

sb = jadebox.Sandbox({
    "resources": {"cpus": 2, "memory_mb": 256, "max_inodes": 50_000},
    "filesystem": {"mounts": [
        {"path": "/", "type": "ram", "files": {"workspace/README.md": "# hello\n"}},
    ]},
    "shell": {"cwd": "/workspace", "commands": ["pack:coreutils", "pack:text"]},
})

sb.bash("grep -n hello README.md")        # {"stdout": "1:# hello\n", "exit_code": 0, ...}
sb.write("src/app.py", "print('hi')\n")
sb.edit("src/app.py", "hi", "hello")      # returns a unified diff
sb.read("src/app.py", line_numbers=True)
sb.status()                               # resources, mounts, commands, telemetry
```

The shell starts with **no commands**. List what you want in `shell.commands`:
`"pack:coreutils"`, `"builtin:grep"`, `"host:my_cmd"`, `"wasm:plugins/tool.wasm"`.

## Tools

| Tool | Default | Notes |
|---|---|---|
| `bash`, `read`, `write`, `edit`, `delete` | on | can be switched off in `tools` |
| `status` | always on | state and telemetry |
| `web_search`, `web_fetch`, `http_request` | off | enable in config **and** provide an implementation |

```python
sb = jadebox.Sandbox(
    {"tools": {"web_fetch": {"enabled": True, "allowed_domains": ["docs.python.org"]}}},
    tools={"web_fetch": lambda i: {"url": i["url"], "status": 200, "content": my_fetch(i["url"])}},
)
```

JadeBox checks the domain allowlist, method allowlist and response size before and after your function runs.

Feed tools to a model:

```python
jadebox.anthropic_tools(sb)   # [{"name", "description", "input_schema"}]
jadebox.openai_tools(sb)      # [{"type": "function", "function": {...}}]
results = jadebox.run_tool_calls(sb, [{"name": "bash", "input": {"command": "ls"}}])
```

`sb.execute(name, args)` never raises: it returns `{"ok": True, "output": ...}` or `{"ok": False, "error": {"code", "message"}}`. `sb.call(name, args)` raises `jadebox.ToolError(code, message)` instead.

## Commands written in Python

```python
def temp(ctx):
    """Read the temperature sensor."""
    ctx.write(f"{read_sensor()}\n")
    return 0

sb = jadebox.Sandbox({"shell": {"commands": ["host:temp"]}}, commands={"temp": temp})
# or at runtime, with filesystem capabilities:
sb.add_command("summarize", summarize, summary="summarize a log", fs_read=["/logs"])
```

`ctx` has `argv`, `args`, `env`, `cwd`, `stdin`, `write()`, `write_err()`, `read_file()`, `write_file()`, `list_dir()` and `exists()`. Return an exit code, a string (printed to stdout), or `None`.

## Agent training

```python
base = jadebox.Sandbox(task_config)          # deterministic with "determinism": {"clock_ms": ..., "random_seed": ...}
for episode in range(n):
    env = base.fork()                        # cheap, independent copy
    ...                                      # run the policy against env
    reward = score(env.status(), env.read_text("/workspace/answer.txt"))

snap = env.snapshot()                        # JSON string: drives + shell state
env.restore(snap); env.reset()
jadebox.Sandbox.from_snapshot(snap)
```

Tool calls release the GIL, so sandboxes run in parallel threads. `sb.cancel()` stops a running call from another thread (exit code 130).
