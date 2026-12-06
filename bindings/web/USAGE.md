# Using JadeBox from a CDN

`jadebox-web` is JadeBox compiled to WebAssembly. It gives you a sandboxed POSIX/Bash-subset shell, a virtual filesystem, and the agent tool API (`bash`, `read`, `write`, `edit`, `delete`, `status`, `web_search`, `web_fetch`, `http_request`). Everything runs inside the page: no server, no install. The same file works in Deno, Bun and Node.

- [1. Load it](#1-load-it)
- [2. First sandbox](#2-first-sandbox)
- [3. Configuration](#3-configuration)
- [4. Tools](#4-tools)
- [5. Wikipedia search and article fetch](#5-wikipedia-search-and-article-fetch)
- [6. Your own web tools and custom tools](#6-your-own-web-tools-and-custom-tools)
- [7. Shell commands written in JavaScript](#7-shell-commands-written-in-javascript)
- [8. Driving it from an LLM](#8-driving-it-from-an-llm)
- [9. Forks, snapshots and persistence](#9-forks-snapshots-and-persistence)
- [10. Web Workers, Deno, Bun, Node, bundlers](#10-web-workers-deno-bun-node-bundlers)
- [11. Hosting, pinning and security headers](#11-hosting-pinning-and-security-headers)
- [12. Browser limitations](#12-browser-limitations)
- [13. API reference](#13-api-reference)

---

## 1. Load it

JadeBox is an ES module. The `.wasm` file (~1.3 MB, ~0.5 MB compressed) is fetched automatically from next to `jadebox.js`.

| Source | URL |
|---|---|
| jsDelivr from npm | `https://cdn.jsdelivr.net/npm/jadebox-web@0.1.0/dist/jadebox.js` |
| unpkg from npm | `https://unpkg.com/jadebox-web@0.1.0/dist/jadebox.js` |
| jsDelivr straight from this GitHub repo | `https://cdn.jsdelivr.net/gh/lucky-edgelord/JadeBox@<tag-or-commit>/bindings/web/dist/jadebox.js` |

The npm URLs work once the package is published (`cd bindings/web && npm publish`). The GitHub URL works right away for any tag or commit, because the built `dist/` folder is committed to the repo. Use a tag such as `v0.1.0` or a full commit hash; branch names containing `/` do not work in jsDelivr URLs.

Always pin a version in production (`@0.1.0`, not `@latest`).

## 2. First sandbox

```html
<!doctype html>
<meta charset="utf-8">
<pre id="out"></pre>
<script type="module">
  import { Sandbox } from "https://cdn.jsdelivr.net/npm/jadebox-web@0.1.0/dist/jadebox.js";

  const sb = await Sandbox.create({
    shell: { cwd: "/home", commands: ["pack:coreutils", "pack:text"] },
  });

  await sb.write("notes.md", "# Todo\n- ship the CDN build\n- write docs\n");
  const r = await sb.bash("grep -c '^-' notes.md && wc -l < notes.md");
  document.getElementById("out").textContent = r.stdout;   // "2\n3\n"
</script>
```

The shell starts with **no commands**. `pack:coreutils` and `pack:text` install the bundled ones; you can also list commands one by one (`"builtin:grep"`) or add your own ([§7](#7-shell-commands-written-in-javascript)).

Every tool call returns a promise. `bash` resolves to `{stdout, stderr, exit_code, cwd, duration_ms, ...}`. A non-zero exit code is a normal result, not an exception.

## 3. Configuration

The config is the same JSON document used everywhere else in JadeBox (full reference: [docs/CONFIG.md](../../docs/CONFIG.md); JSON Schema: `await configSchema()`). In the browser:

```js
const sb = await Sandbox.create({
  name: "browser-agent",
  resources: { memory_mb: 64, max_file_size_mb: 4, max_inodes: 10000, max_output_kb: 256 },
  determinism: { random_seed: 42 },               // add clock_ms for a frozen clock
  filesystem: {
    mounts: [
      { path: "/", type: "ram", files: { "etc/motd": "welcome\n" } },
      { path: "/project", type: "overlay", lower: { type: "ram", files: { "README.md": "# Project\n" } } },
      { path: "/reference", type: "ram", read_only: true, files: { "spec.txt": "..." } },
    ],
  },
  tools: { delete: false },
  shell: { cwd: "/project", env: { USER: "agent" }, commands: ["pack:coreutils", "pack:text"] },
});
```

Use `ram`, `overlay` and `json` drives (a `json` drive takes an inline `snapshot`; there is no host file in a browser). `host` drives and `wasm:` plugins are not available in the browser ([§12](#12-browser-limitations)).

Check a config before using it:

```js
import { validateConfig } from ".../jadebox.js";
await validateConfig(myConfig);   // resolves to the normalized config, or throws with the exact problem
```

## 4. Tools

| Tool | Default | Helper |
|---|---|---|
| `bash` | on | `sb.bash(command, {stdin})` |
| `read` | on | `sb.read(path, {offset, limit, line_numbers})`, `sb.readText(path)` |
| `write` | on | `sb.write(path, content, {append, encoding, create_parents})` |
| `edit` | on | `sb.edit(path, old_string, new_string, {replace_all})` |
| `delete` | on | `sb.delete(path, {recursive, force})` |
| `status` | always | `sb.status()` (synchronous) |
| `web_search` | off | `sb.webSearch(query, {max_results})` |
| `web_fetch` | off | `sb.webFetch(url, {save_to})` |
| `http_request` | off | `sb.call("http_request", {method, url, headers, body, save_to})` |

Two generic ways to call any tool by name:

```js
await sb.call("edit", { path: "a.txt", old_string: "x", new_string: "y" });   // output, or throws ToolError
await sb.execute("edit", { path: "a.txt", old_string: "x", new_string: "y" });
// -> { ok: true, output: {...} }  or  { ok: false, error: { code: "no_match", message: "..." } }
```

`execute` never rejects for tool failures, so its result can go straight back to a model. `ToolError` has `.code` (`not_found`, `no_match`, `ambiguous_match`, `policy_denied`, `rate_limited`, `quota_exceeded`, `tool_disabled`, `not_implemented`, ...).

## 5. Wikipedia search and article fetch

JadeBox includes a Wikipedia provider, so `web_search` and `web_fetch` work with no code: just configuration.

```js
const sb = await Sandbox.create({
  tools: {
    web_search: {
      enabled: true,
      max_results: 5,
      provider: { name: "wikipedia", language: "en", user_agent: "MyApp/1.0 (https://myapp.example; ops@myapp.example)" },
    },
    web_fetch: {
      enabled: true,
      max_response_bytes: 200000,
      provider: { name: "wikipedia", language: "en", user_agent: "MyApp/1.0 (https://myapp.example; ops@myapp.example)" },
    },
  },
  shell: { commands: ["pack:coreutils", "pack:text"] },
});

const { results } = await sb.webSearch("Byzantine fault tolerance");
// [{ title, url: "https://en.wikipedia.org/wiki/...", snippet }, ...]

const page = await sb.webFetch(results[0].url, { save_to: "/research/bft.txt" });
// page.content is the article as plain text ("Title\n\n...") with "== Section ==" headings

await sb.bash("grep -n '== ' /research/bft.txt | head");
```

How it works:

- `web_search` calls the MediaWiki search API and returns titles, article URLs and plain-text snippets.
- `web_fetch` accepts `https://<lang>.wikipedia.org/wiki/Title` URLs (also mobile `*.m.wikipedia.org`, `?title=` and `?curid=` forms) and returns the article as plain text. Redirects are followed and missing pages return `status: 404`. With the Wikipedia provider, `web_fetch` refuses every other site (`policy_denied`).
- `language` selects the edition (`de`, `ja`, `fr`, ...). A search links into that edition; a fetch uses the language in the URL.
- JadeBox still applies your policy: `max_results`, `max_response_bytes` (truncation is flagged with `truncated: true`), and `allowed_domains`/`blocked_domains`.

**Be a good API citizen.** Wikimedia requires clients to identify themselves and rate-limits anonymous traffic, with low limits for browser traffic since 2026.

- Set `user_agent` to your app name plus a URL or email. Browsers may not set `User-Agent`, so JadeBox sends this as `Api-User-Agent`, which Wikimedia accepts. Outside browsers it is sent as `User-Agent`.
- When Wikipedia throttles you, calls fail with `code: "rate_limited"`. Back off before retrying.
- For heavy use (training runs, many users), route requests through your own server with `httpGet` (below) so you can cache and authenticate.

Replace the HTTP client, for example to go through your backend or add caching:

```js
const cache = new Map();
const sb = await Sandbox.create(config, {
  httpGet: async ({ url, user_agent }) => {
    if (cache.has(url)) return cache.get(url);
    const res = await fetch("/wiki-proxy?u=" + encodeURIComponent(url));
    const out = { status: res.status, body: await res.text() };
    if (res.ok) cache.set(url, out);
    return out;
  },
});
```

The same config works with the Rust crate, the CLI and the Python package. There the requests are made natively, with a `User-Agent` header and a shared in-process cache.

## 6. Your own web tools and custom tools

Enable a tool in the config and pass an implementation; async functions are fine. An implementation always takes precedence over a provider.

```js
const sb = await Sandbox.create({
  tools: {
    web_search: { enabled: true },
    http_request: { enabled: true, allowed_domains: ["api.github.com"], allowed_methods: ["GET"] },
    custom: {
      lookup_part: {
        description: "Look up a part number in the catalog.",
        input_schema: { type: "object", properties: { id: { type: "string" } }, required: ["id"] },
      },
    },
  },
}, {
  tools: {
    web_search: async ({ query, max_results }) => ({ results: await mySearch(query, max_results) }),
    http_request: async ({ method, url, headers, body }) => {
      const r = await fetch(url, { method, headers, body });
      return { status: r.status, headers: Object.fromEntries(r.headers), body: await r.text() };
    },
    lookup_part: async ({ id }) => catalog[id] ?? { error: "unknown part" },
  },
});
```

JadeBox validates the input against the tool's schema and enforces the policy before calling you. Requests to other domains or methods never reach your function. It then checks your output's shape, applies size limits and handles `save_to`.

Expected output shapes: `web_search` → `{results: [{title, url, snippet}]}`; `web_fetch` → `{url, status, content_type, content}`; `http_request` → `{status, headers, body}`. Custom tools return any JSON.

## 7. Shell commands written in JavaScript

```js
const sb = await Sandbox.create({ shell: { commands: ["pack:coreutils"] } }, {
  commands: {
    // Return a string (stdout), a number (exit code), or {stdout, stderr, exit_code}.
    shout: (ctx) => ctx.stdin.toUpperCase(),

    count: {
      summary: "count entries in a directory",
      usage: "count DIR",
      run: (ctx) => {
        if (!ctx.args[0]) return { stderr: "usage: count DIR\n", exit_code: 2 };
        return `${ctx.listDir(ctx.args[0]).length}\n`;
      },
    },

    stamp: (ctx) => {
      ctx.writeFile("/log.txt", `${new Date().toISOString()} ${ctx.args.join(" ")}\n`, true);
      return 0;
    },
  },
});

await sb.bash("echo hi | shout; count /; stamp deployed; cat /log.txt");
sb.addCommand("now", () => `${Date.now()}\n`, { summary: "milliseconds since epoch" });
```

`ctx` contains `argv`, `args`, `env`, `cwd`, `stdin`, `readFile(path)`, `writeFile(path, text, append?)`, `listDir(path)` and `exists(path)`. Paths are relative to `cwd`.

Commands must be **synchronous**: the shell runs inside WebAssembly and cannot await. If you need async work (fetching, timers), do it in a tool ([§6](#6-your-own-web-tools-and-custom-tools)) or before calling `bash`. A thrown error becomes exit status 1 with the message on stderr. JavaScript commands carry over to forks and survive `reset()`/`restore()`.

## 8. Driving it from an LLM

```js
const sb = await Sandbox.create(config);
const tools = sb.anthropicTools();      // or sb.openaiTools()

// Inside your agent loop, after the model responds:
for (const block of response.content.filter((b) => b.type === "tool_use")) {
  const result = await sb.execute(block.name, block.input);
  messages.push({
    role: "user",
    content: [{ type: "tool_result", tool_use_id: block.id, content: JSON.stringify(result.ok ? result.output : result.error), is_error: !result.ok }],
  });
}
```

Keep your model API key on a server. Call the model from your backend and run the sandbox wherever it suits you: in the page, in a worker, or on the server with the same package. `sb.runToolCalls([{name, input}, ...])` runs a batch in order.

## 9. Forks, snapshots and persistence

```js
const child = sb.fork();                 // independent copy (files + shell variables/functions/cwd)
const snap = sb.snapshot();              // JSON string
sb.reset();                              // back to the state at creation
sb.restore(snap);
const copy = await Sandbox.fromSnapshot(snap, { tools: sb.tools });
```

Persist across page reloads with any storage you like:

```js
localStorage.setItem("jadebox", sb.snapshot());                       // small sandboxes
const sb2 = await Sandbox.fromSnapshot(localStorage.getItem("jadebox"));
```

For larger sandboxes use IndexedDB or the Origin Private File System. `sb.exportDrive("/project")` returns one drive in the human-readable snapshot format, ready to download or commit.

With `determinism: {clock_ms, random_seed}`, the same config and the same calls give byte-identical results, which is handy for tests and evaluations. Call `sb.free()` when you discard a sandbox in a long-lived page.

## 10. Web Workers, Deno, Bun, Node, bundlers

**Web Worker** (keeps the UI responsive during long shell scripts):

```js
// worker.js  (new Worker("worker.js", { type: "module" }))
import { Sandbox } from "https://cdn.jsdelivr.net/npm/jadebox-web@0.1.0/dist/jadebox.js";
const sb = await Sandbox.create({ shell: { commands: ["pack:all"] } });
onmessage = async (e) => postMessage(await sb.execute(e.data.name, e.data.input));
```

**Deno:**

```js
import { Sandbox } from "https://cdn.jsdelivr.net/npm/jadebox-web@0.1.0/dist/jadebox.js";
```

**Node 18+ / Bun:** `npm install jadebox-web`, then:

```js
import { readFile } from "node:fs/promises";
import { createRequire } from "node:module";
import { Sandbox, init } from "jadebox-web";
await init(await readFile(createRequire(import.meta.url).resolve("jadebox-web/wasm")));
const sb = await Sandbox.create({ shell: { commands: ["pack:coreutils"] } });
```

(Node cannot `fetch` a `file:` URL, so pass the bytes to `init` once.) For native speed, host directories and WebAssembly plugins on a server, use the Rust crate, the Python package or `jadebox serve`; the API and config are the same.

**Bundlers** (Vite, webpack, esbuild): `import { Sandbox } from "jadebox-web"`. If your bundler does not copy the `.wasm` automatically, import its URL and pass it in: `import wasmUrl from "jadebox-web/wasm?url"; await init(wasmUrl);` (Vite syntax).

## 11. Hosting, pinning and security headers

- **Self-host:** copy `dist/` (`jadebox.js`, `jadebox_web.js`, `jadebox_web_bg.wasm`, the `.d.ts` files) to your server. Serve `.wasm` as `application/wasm` for fastest loading. To keep the `.wasm` elsewhere, call `init(url)` before `Sandbox.create`, or pass `{ wasm: url }` to `create`.
- **Integrity:** pin exact versions. To verify files from a CDN, list them with `integrity` metadata in an import map (supported by current browsers); compute each hash from the exact version you pin with `openssl dgst -sha384 -binary dist/jadebox_web.js | openssl base64 -A`.
- **Content Security Policy:** WebAssembly compilation needs `script-src 'wasm-unsafe-eval'` (plus the CDN origin). The Wikipedia provider needs `connect-src https://*.wikipedia.org`.
- **Build from source:** `bindings/web/build.sh` (needs `rustup target add wasm32-unknown-unknown` and `cargo install wasm-bindgen-cli --version 0.2.130`; uses `wasm-opt` if installed).

## 12. Browser limitations

| Feature | Native (Rust/Python/CLI) | Browser |
|---|---|---|
| RAM, overlay, JSON (inline) drives | ✓ | ✓ |
| Host directory drives, JSON drive `source` files | ✓ | — (use snapshots + your own storage) |
| WebAssembly component plugins (`wasm:`) | ✓ | — (use JavaScript commands) |
| Concurrent pipeline stages (`cpus`) | ✓ | Stage by stage (buffered): an endless producer piped into `head` only stops when it fills `max_pipe_buffer_mb` |
| `sleep` | Real delay | Returns immediately |
| Cancelling a running call | `cancel()` | — (run in a Worker and terminate it) |
| Async shell commands | n/a | Not supported; commands are synchronous |
| Tools called from inside shell commands | ✓ | Only implementations registered with `setSyncTool` |

There are no wall-clock timeouts yet on any platform. In the browser, put untrusted or long-running scripts in a Worker so you can `terminate()` it.

## 13. API reference

```ts
import { Sandbox, ToolError, init, configSchema, validateConfig, builtinCommands, version, defaultHttpGet } from "jadebox-web";

Sandbox.create(config?, { tools?, commands?, httpGet?, wasm? }): Promise<Sandbox>
Sandbox.fromSnapshot(snapshot, options?): Promise<Sandbox>

sb.bash(command, { stdin? })            sb.read(path, opts?)        sb.readText(path)
sb.write(path, content, opts?)          sb.edit(path, old, new, opts?)
sb.delete(path, opts?)                  sb.webSearch(query, opts?)  sb.webFetch(url, opts?)
sb.call(name, input)  -> output | throws ToolError
sb.execute(name, input) -> { ok, output | error }
sb.runToolCalls([{ name, input }])
sb.status()  sb.toolSpecs()  sb.anthropicTools()  sb.openaiTools()  sb.config()
sb.addCommand(name, fn, { summary?, usage? })   sb.removeCommand(name)
sb.setTool(name, asyncFn)   sb.setSyncTool(name, fn)
sb.snapshot()  sb.restore(snap)  sb.reset()  sb.fork()  sb.exportDrive(mount)  sb.free()
```

Types ship in `dist/jadebox.d.ts`. A live playground is in [`demo/index.html`](demo/index.html).
