# JSON-RPC protocol (`jadebox serve`)

`jadebox serve -C config.json` speaks JSON-RPC 2.0 over stdin/stdout, one JSON object per line. Anything that can spawn a process can drive a sandbox; the Node client in `bindings/js` is a reference implementation.

## Client → server

| Method | Params | Result |
|---|---|---|
| `initialize` | — | `{server, version, sandbox, tools}` |
| `tools/list` | `sandbox?` | `{tools: [{name, description, input_schema}]}` |
| `tools/call` | `name`, `arguments`, `sandbox?` | `{ok: true, output}` or `{ok: false, error: {code, message}}` |
| `sandbox/status` | `sandbox?` | status report |
| `sandbox/snapshot` | `sandbox?` | snapshot object |
| `sandbox/restore` | `snapshot`, `sandbox?` | `{}` |
| `sandbox/reset` | `sandbox?` | `{}` |
| `sandbox/sync` | `sandbox?` | `{}` (flush JSON drives) |
| `sandbox/fork` | `sandbox?` | `{sandbox: "fork-N"}` |
| `sandbox/close` | `sandbox` | `{}` (forks only) |
| `sandbox/list` | — | `{sandboxes: [...]}` |
| `shutdown` | — | `{}`, then the server exits |

`sandbox` defaults to `"main"`. Tool failures are *results* (`ok: false`), not JSON-RPC errors, so they can be fed straight back to a model. JSON-RPC errors are reserved for protocol problems (unknown method, bad params).

## Server → client (host callbacks)

While handling `tools/call`, the server may send requests to the client and wait for the replies:

| Method | Params | Expected result |
|---|---|---|
| `host/call_tool` | `{name, input}` | the tool output object (e.g. `{results: [...]}` for `web_search`) |
| `host/run_command` | `{command, argv, env, cwd, stdin}` | `{stdout?, stderr?, exit_code?}` |

These are sent for every enabled `web_search` / `web_fetch` / `http_request` / custom tool, and for every `host:ID` command in the config. Reply with `{"jsonrpc": "2.0", "id": <same id>, "result": ...}` or `"error": {"message": ...}`. Calls are sequential: requests sent while the server waits for a host reply are refused with a "busy" error.

## Example session

```
→ {"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"bash","arguments":{"command":"echo hi | greet"}}}
← {"jsonrpc":"2.0","id":"host-1","method":"host/run_command","params":{"command":"greet","argv":["greet"],"env":{...},"cwd":"/","stdin":"hi\n"}}
→ {"jsonrpc":"2.0","id":"host-1","result":{"stdout":"hello hi\n","exit_code":0}}
← {"jsonrpc":"2.0","id":1,"result":{"ok":true,"output":{"stdout":"hello hi\n","stderr":"","exit_code":0,"cwd":"/","duration_ms":0}}}
```
