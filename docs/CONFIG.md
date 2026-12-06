# Configuration reference

A sandbox is defined by one JSON document. Every field is optional; `{}` gives one RAM drive at `/`, the five standard tools, and a shell with **no commands**. Unknown fields are rejected, so typos fail loudly.

- JSON Schema: [`schema/jadebox.config.schema.json`](../schema/jadebox.config.schema.json) (regenerate with `jadebox schema`)
- Validate a file: `jadebox check my-config.json`
- Examples: [`examples/configs/`](../examples/configs)

```json
{
  "$schema": "schema/jadebox.config.schema.json",
  "version": 1,
  "name": "my-harness",
  "resources": { },
  "determinism": { },
  "filesystem": { "mounts": [ ] },
  "tools": { },
  "shell": { }
}
```

## `resources`

| Field | Default | Meaning |
|---|---|---|
| `cpus` | `1` | Pipeline stages that may run in parallel. Longer pipelines run stage by stage. |
| `memory_mb` | unlimited | RAM drives, overlay upper layers, pipe buffers and captured output. |
| `disk_mb` | unlimited | JSON drives and growth of host drives since mount. |
| `max_file_size_mb` | unlimited | Largest single file. |
| `max_inodes` | unlimited | Files plus directories across all drives. |
| `max_output_kb` | `1024` | Captured stdout/stderr per tool call (truncated beyond, flagged in the result). |
| `max_pipe_buffer_mb` | `64` | Largest buffered pipe stage or command substitution (error beyond). |
| `max_call_depth` | `200` | Shell function nesting. |
| `plugin_memory_mb` | `64` | Default memory cap per WebAssembly plugin invocation. |
| `plugin_fuel` | unlimited | Default instruction budget per WebAssembly plugin invocation. |

`status` reports each pool as `{"limit", "used", "peak"}` in bytes (inodes as a count).

## `determinism`

| Field | Meaning |
|---|---|
| `clock_ms` | Freeze the clock at this Unix time (ms): file timestamps, `date`, plugin `now-ms`. |
| `random_seed` | Seed for `$RANDOM` (xorshift; identical sequences across runs). |

## `filesystem.mounts[]`

| Field | Meaning |
|---|---|
| `path` | Absolute mount point. If nothing is mounted at `/`, an empty RAM drive is added. |
| `type` | `ram`, `json`, `host` or `overlay` (see below). |
| `read_only` | Reject all writes. |
| `size_mb` | Limit for this drive alone. |
| `files` | Seed files, keyed by path relative to the mount root. |

Seed file values:

```json
"files": {
  "etc/motd": "plain UTF-8 text",
  "bin/tool": {"text": "#!/bin/sh\necho hi\n", "mode": 493},
  "data/blob.bin": {"base64": "AAEC", "mode": 420},
  "empty/dir": {"dir": true}
}
```

### `type: "ram"`

In memory; counted against `memory_mb`.

### `type: "json"`

| Field | Meaning |
|---|---|
| `source` | Host file holding the snapshot (relative to the config file). Loaded if it exists, created on first save. |
| `snapshot` | Inline snapshot to start from when `source` is absent or missing. |
| `flush` | `on_exit` (default), `on_write` or `manual` (`sandbox.sync()`). |

Seeds are applied only when the drive starts fresh. Forks and `from_snapshot` sandboxes never write back to `source`.

### `type: "host"`

| Field | Meaning |
|---|---|
| `source` | Host directory (relative to the config file). |

Confined with cap-std: `..` and symlinks cannot leave the directory. Native builds only. `files` is not allowed (it would write into your directory). Not captured by snapshots and not reverted by `reset`.

### `type: "overlay"`

| Field | Meaning |
|---|---|
| `lower` | The read-only base: any drive spec (`{"type": "ram", "files": {...}}`, `{"type": "host", "source": "repo"}`, ...). |

Writes go to memory, deletions become whiteouts, and the lower drive is never modified. This is ideal for giving an agent a real directory to mutate safely.

## `tools`

| Field | Default | Meaning |
|---|---|---|
| `bash`, `read`, `write`, `edit`, `delete` | `true` | Standard tools; set `false` to remove. |
| `web_search` | `{"enabled": false, "max_results": 10}` | Host-implemented. |
| `web_fetch` | `{"enabled": false}` | Host-implemented; see policy fields. |
| `http_request` | `{"enabled": false}` | Host-implemented; see policy fields. |
| `custom` | `{}` | `{"name": {"description": "...", "input_schema": {...}}}` — host-implemented tools. |

`status` is always on.

Policy fields for `web_fetch` and `http_request`:

| Field | Default | Meaning |
|---|---|---|
| `allowed_domains` | `[]` (any) | Domain suffix allowlist (`example.com` also allows `api.example.com`). |
| `blocked_domains` | `[]` | Always refused. |
| `max_response_bytes` | `1048576` | Larger responses are truncated and flagged. |
| `allowed_methods` | GET HEAD POST PUT PATCH DELETE | `http_request` only. |

An enabled tool with no registered implementation returns `not_implemented` and is listed in `status.tools.missing_handlers`.

### Built-in providers

Instead of writing an implementation, `web_search` and `web_fetch` can use a built-in provider:

```json
"tools": {
  "web_search": {"enabled": true, "max_results": 5,
                 "provider": {"name": "wikipedia", "language": "en", "user_agent": "MyHarness/1.0 (https://example.com; ops@example.com)"}},
  "web_fetch":  {"enabled": true, "max_response_bytes": 200000,
                 "provider": {"name": "wikipedia", "language": "en", "user_agent": "MyHarness/1.0 (https://example.com; ops@example.com)"}}
}
```

| Field | Default | Meaning |
|---|---|---|
| `name` | — | `wikipedia` (the only provider so far) |
| `language` | `en` | Wikipedia edition for searches (`de`, `ja`, ...). Fetches use the language in the URL. |
| `user_agent` | `JadeBox/<version> (repo URL)` | How your harness identifies itself. Wikimedia requires a name plus a URL or email; set your own. |

- `web_search` returns article titles, URLs and plain-text snippets.
- `web_fetch` returns a Wikipedia article as plain text (`Title\n\n...` with `== Section ==` headings) and refuses every non-`wikipedia.org` URL.
- Throttling by Wikipedia returns error code `rate_limited`.
- A host implementation, if registered, takes precedence over the provider.
- Native builds (CLI, Python, the Rust `wikipedia` feature) make the requests themselves and cache successful responses in-process. The browser package uses `fetch` (sending `Api-User-Agent`) or your own `httpGet`.

## `shell`

| Field | Default | Meaning |
|---|---|---|
| `cwd` | `/` | Initial working directory (created if missing). |
| `env` | `{}` | Exported environment. |
| `commands` | `[]` | Commands to install. |
| `disable_intrinsics` | `[]` | Language intrinsics to remove, e.g. `["eval", "source", "."]`. |
| `persistent` | `true` | Keep variables, functions and cwd between `bash` calls. |

### `shell.commands[]`

Either a source string or an object:

```json
"commands": [
  "pack:coreutils",
  "builtin:grep",
  "host:sensor",
  {"name": "lint", "source": "wasm:plugins/lint.wasm",
   "fs_read": ["/workspace"], "fs_write": ["/workspace/out"],
   "tools": ["http_request"], "memory_mb": 16, "fuel": 100000000,
   "summary": "lint the workspace", "usage": "lint [--fix] [PATH]"}
]
```

| Source | Meaning |
|---|---|
| `builtin:NAME` | Bundled module (list: `jadebox run -c help`, or `jadebox.builtin_commands()` in Python). |
| `pack:coreutils` | echo printf cat head tail wc sort uniq cut tr tee seq rev nl base64 pwd ls mkdir rmdir rm cp mv touch chmod stat find du df basename dirname realpath env test [ date sleep |
| `pack:text` | grep sed diff |
| `pack:readonly` | Inspection-only subset (no writers). |
| `pack:all` | Everything. |
| `host:ID` | Provided by the embedder (Rust `SandboxBuilder::command`, Python `commands={...}`, JS `commands: {...}`, or the RPC client). |
| `wasm:PATH` | WebAssembly component file on the host (needs the `wasm` feature). |
| `wasm-vfs:/PATH` | WebAssembly component stored in the sandbox. |

| Capability | Meaning |
|---|---|
| `fs_read` | Paths the command may read; listing is allowed through ancestors. Omit for unrestricted. |
| `fs_write` | Paths the command may write. Omit for unrestricted. |
| `tools` | External tools the command may call (`ctx.call_tool` / WIT `call-tool`), still subject to tool policy. |

Shell redirections (`>`, `<`) are performed by the shell itself, not the command, so they are not limited by a command's `fs_*` capabilities.
