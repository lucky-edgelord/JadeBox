// JadeBox for browsers, Deno, Bun and Node.js (WebAssembly).
// Usage: import { Sandbox } from "https://cdn.jsdelivr.net/npm/jadebox-web/dist/jadebox.js";
// See USAGE.md.

import initWasm, * as wasm from "./jadebox_web.js";

export class ToolError extends Error {
  constructor(code, message) {
    super(`${code}: ${message}`);
    this.name = "ToolError";
    this.code = code;
    this.detail = message;
  }
}

let ready;

/**
 * Load the WebAssembly module. Called automatically by `Sandbox.create`.
 * Pass a URL, Response, BufferSource or WebAssembly.Module to load it from somewhere else.
 */
export function init(source) {
  ready ??= initWasm(source === undefined ? undefined : { module_or_path: source });
  return ready;
}

const parse = (s) => JSON.parse(s);
const clock = () => globalThis.performance?.now?.() ?? Date.now();
const inBrowser = typeof window !== "undefined" || typeof WorkerGlobalScope !== "undefined";

/** Default HTTP GET used by built-in providers (Wikipedia). */
export async function defaultHttpGet({ url, user_agent }) {
  const headers = { Accept: "application/json" };
  // Browsers forbid setting User-Agent; Wikimedia accepts Api-User-Agent instead.
  headers[inBrowser ? "Api-User-Agent" : "User-Agent"] = user_agent;
  const res = await fetch(url, { headers });
  return { status: res.status, body: await res.text() };
}

const json = (v) => JSON.stringify(v ?? {});

export class Sandbox {
  /**
   * Create a sandbox.
   * @param {object|string} config  config object or JSON string (see docs/CONFIG.md)
   * @param {object} [options]
   * @param {Record<string, (input: object) => object|Promise<object>>} [options.tools]
   *        implementations of web_search / web_fetch / http_request / custom tools
   * @param {Record<string, Function|{run: Function, summary?: string, usage?: string}>} [options.commands]
   *        synchronous shell commands: fn(ctx) -> string | number | {stdout, stderr, exit_code}
   * @param {(req: {url: string, user_agent: string}) => Promise<{status: number, body: string}>} [options.httpGet]
   *        HTTP client for built-in providers (defaults to fetch)
   * @param {any} [options.wasm] where to load the .wasm from (defaults to next to this file)
   */
  static async create(config = {}, options = {}) {
    await init(options.wasm);
    const text = typeof config === "string" ? config : JSON.stringify(config);
    // Commands go to the constructor so config entries like "host:NAME" can use them.
    const { commands, ...rest } = options;
    return new Sandbox(new wasm.WasmSandbox(text, commands ?? undefined), rest);
  }

  /** Recreate a sandbox from `snapshot()` output. */
  static async fromSnapshot(snapshot, options = {}) {
    await init(options.wasm);
    const sb = new Sandbox(wasm.WasmSandbox.fromSnapshot(typeof snapshot === "string" ? snapshot : JSON.stringify(snapshot)), { ...options, commands: undefined });
    for (const [name, c] of Object.entries(options.commands ?? {})) {
      if (typeof c === "function") sb.addCommand(name, c);
      else sb.addCommand(name, c.run, c);
    }
    return sb;
  }

  constructor(inner, { tools = {}, commands = {}, httpGet } = {}) {
    this.inner = inner;
    this.tools = { ...tools };
    this.httpGet = httpGet ?? defaultHttpGet;
    for (const [name, c] of Object.entries(commands)) {
      if (typeof c === "function") this.addCommand(name, c);
      else this.addCommand(name, c.run, c);
    }
  }

  /** Install a synchronous shell command. `ctx`: argv, args, env, cwd, stdin, readFile, writeFile, listDir, exists. */
  addCommand(name, fn, { summary = "", usage = "" } = {}) {
    this.inner.addCommand(name, fn, summary, usage);
  }

  removeCommand(name) {
    return this.inner.removeCommand(name);
  }

  /** Register (or replace) a tool implementation. Async functions are fine. */
  setTool(name, fn) {
    this.tools[name] = fn;
  }

  /** Register a synchronous implementation that shell commands may call (ctx.call_tool in plugins). */
  setSyncTool(name, fn) {
    this.inner.setSyncTool(name, fn);
  }

  /** Call any tool. Resolves to `{ok: true, output}` or `{ok: false, error: {code, message}}`; never rejects for tool errors. */
  async execute(name, input = {}) {
    if (!this.inner.isHostTool(name)) return parse(this.inner.call(name, json(input)));
    const prep = parse(this.inner.hostPrepare(name, json(input)));
    if (!prep.ok) return prep;
    const prepared = JSON.stringify(prep.output);
    const t0 = clock();
    let raw;
    try {
      const handler = this.tools[name];
      if (handler) {
        raw = { ok: true, output: await handler(prep.output) };
      } else {
        const req = parse(this.inner.providerRequest(name, prepared));
        if (!req.ok) raw = req;
        else if (!req.output) {
          raw = { ok: false, error: { code: "not_implemented", message: `tool \`${name}\` is enabled but no implementation was registered (pass tools: { ${name}: fn })` } };
        } else {
          const res = await this.httpGet(req.output);
          raw = parse(this.inner.providerResponse(name, prepared, res.status, res.body));
        }
      }
    } catch (e) {
      raw = { ok: false, error: { code: e?.code ?? "handler_error", message: String(e?.message ?? e) } };
    }
    return parse(this.inner.hostFinish(name, prepared, JSON.stringify(raw), clock() - t0));
  }

  /** Call any tool. Resolves to the output or rejects with `ToolError`. */
  async call(name, input = {}) {
    const r = await this.execute(name, input);
    if (!r.ok) throw new ToolError(r.error.code, r.error.message);
    return r.output;
  }

  bash(command, { stdin } = {}) {
    return this.call("bash", stdin === undefined ? { command } : { command, stdin });
  }
  read(path, opts = {}) {
    return this.call("read", { path, ...opts });
  }
  async readText(path) {
    return (await this.read(path)).content;
  }
  write(path, content, opts = {}) {
    return this.call("write", { path, content, ...opts });
  }
  edit(path, old_string, new_string, opts = {}) {
    return this.call("edit", { path, old_string, new_string, ...opts });
  }
  delete(path, opts = {}) {
    return this.call("delete", { path, ...opts });
  }
  webSearch(query, opts = {}) {
    return this.call("web_search", { query, ...opts });
  }
  webFetch(url, opts = {}) {
    return this.call("web_fetch", { url, ...opts });
  }

  /** State and telemetry. */
  status() {
    return parse(this.inner.status());
  }

  /** Tool definitions for the enabled tools: [{name, description, input_schema}]. */
  toolSpecs() {
    return parse(this.inner.toolSpecs());
  }

  /** Tool definitions in the Anthropic Messages API shape. */
  anthropicTools() {
    return this.toolSpecs().map(({ name, description, input_schema }) => ({ name, description, input_schema }));
  }

  /** Tool definitions in the OpenAI function-calling shape. */
  openaiTools() {
    return this.toolSpecs().map(({ name, description, input_schema }) => ({ type: "function", function: { name, description, parameters: input_schema } }));
  }

  /** Run `[{name, input}]` tool calls in order; returns one envelope per call. */
  async runToolCalls(calls) {
    const out = [];
    for (const c of calls) out.push(await this.execute(c.name, c.input ?? c.arguments ?? {}));
    return out;
  }

  /** Serialize drives and shell state (JSON string). */
  snapshot() {
    return this.inner.snapshot();
  }
  restore(snapshot) {
    this.inner.restore(typeof snapshot === "string" ? snapshot : JSON.stringify(snapshot));
  }
  /** Back to the state at creation. */
  reset() {
    this.inner.reset();
  }
  /** Independent copy of the current state. Tool implementations are shared. */
  fork() {
    return new Sandbox(this.inner.fork(), { tools: this.tools, httpGet: this.httpGet });
  }
  /** One drive in the JSON snapshot format (string). */
  exportDrive(mountPath) {
    return this.inner.exportDrive(mountPath);
  }
  config() {
    return parse(this.inner.configJson());
  }
  /** Release the WebAssembly memory held by this sandbox. */
  free() {
    this.inner.free();
  }
}

/** JSON Schema of the config format. */
export async function configSchema() {
  await init();
  return parse(wasm.configSchema());
}

/** Validate a config; resolves to the normalized config or throws. */
export async function validateConfig(config) {
  await init();
  return parse(wasm.validateConfig(typeof config === "string" ? config : JSON.stringify(config)));
}

/** Bundled command modules and packs. */
export async function builtinCommands() {
  await init();
  return parse(wasm.builtinCommands());
}

export async function version() {
  await init();
  return wasm.version();
}

export default Sandbox;
