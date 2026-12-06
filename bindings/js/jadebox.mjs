// JadeBox client for Node.js. Spawns `jadebox serve` and speaks JSON-RPC 2.0
// over stdio. Host-implemented tools (web_search, web_fetch, http_request,
// custom tools) and `host:ID` shell commands are answered by JS callbacks.

import { spawn } from "node:child_process";
import { createInterface } from "node:readline";

export class ToolError extends Error {
  constructor(code, message) {
    super(`${code}: ${message}`);
    this.code = code;
  }
}

export class JadeBox {
  /**
   * @param {object} opts
   * @param {string} opts.config   path to a JSON config file
   * @param {string} [opts.binary] path to the `jadebox` binary (default: "jadebox" on PATH)
   * @param {Record<string, (input: object) => object|Promise<object>>} [opts.tools]
   * @param {Record<string, (cmd: {argv: string[], env: object, cwd: string, stdin: string}) => {stdout?: string, stderr?: string, exit_code?: number}|string|Promise<any>>} [opts.commands]
   */
  constructor({ config, binary = "jadebox", tools = {}, commands = {} }) {
    this.tools = tools;
    this.commands = commands;
    this.nextId = 1;
    this.pending = new Map();
    this.proc = spawn(binary, ["serve", "-C", config], { stdio: ["pipe", "pipe", "inherit"] });
    this.proc.on("exit", (code) => {
      for (const { reject } of this.pending.values()) reject(new Error(`jadebox exited (${code})`));
      this.pending.clear();
    });
    createInterface({ input: this.proc.stdout }).on("line", (line) => this.#onLine(line));
  }

  #send(msg) {
    this.proc.stdin.write(JSON.stringify(msg) + "\n");
  }

  async #onLine(line) {
    if (!line.trim()) return;
    const msg = JSON.parse(line);
    if (msg.method) return this.#onHostRequest(msg);
    const p = this.pending.get(msg.id);
    if (!p) return;
    this.pending.delete(msg.id);
    msg.error ? p.reject(new Error(msg.error.message)) : p.resolve(msg.result);
  }

  async #onHostRequest(msg) {
    try {
      let result;
      if (msg.method === "host/call_tool") {
        const fn = this.tools[msg.params.name];
        if (!fn) throw new Error(`no JS implementation for tool ${msg.params.name}`);
        result = await fn(msg.params.input);
      } else if (msg.method === "host/run_command") {
        const fn = this.commands[msg.params.command];
        if (!fn) throw new Error(`no JS implementation for command ${msg.params.command}`);
        const r = await fn(msg.params);
        result = typeof r === "string" ? { stdout: r, exit_code: 0 } : { exit_code: 0, ...r };
      } else {
        throw new Error(`unknown host method ${msg.method}`);
      }
      this.#send({ jsonrpc: "2.0", id: msg.id, result });
    } catch (e) {
      this.#send({ jsonrpc: "2.0", id: msg.id, error: { code: -32000, message: String(e?.message ?? e) } });
    }
  }

  /** Low-level JSON-RPC request. */
  request(method, params = {}) {
    const id = this.nextId++;
    return new Promise((resolve, reject) => {
      this.pending.set(id, { resolve, reject });
      this.#send({ jsonrpc: "2.0", id, method, params });
    });
  }

  /** Call a tool; resolves to the output or rejects with ToolError. */
  async call(name, args = {}, sandbox) {
    const r = await this.request("tools/call", { name, arguments: args, ...(sandbox ? { sandbox } : {}) });
    if (!r.ok) throw new ToolError(r.error.code, r.error.message);
    return r.output;
  }

  /** Call a tool; resolves to {ok, output|error} (never rejects for tool errors). */
  execute(name, args = {}, sandbox) {
    return this.request("tools/call", { name, arguments: args, ...(sandbox ? { sandbox } : {}) });
  }

  bash(command, opts = {}) { return this.call("bash", { command, ...opts }); }
  read(path, opts = {}) { return this.call("read", { path, ...opts }); }
  write(path, content, opts = {}) { return this.call("write", { path, content, ...opts }); }
  edit(path, old_string, new_string, opts = {}) { return this.call("edit", { path, old_string, new_string, ...opts }); }
  delete(path, opts = {}) { return this.call("delete", { path, ...opts }); }
  status() { return this.request("sandbox/status"); }
  async toolSpecs() { return (await this.request("tools/list")).tools; }
  snapshot(sandbox) { return this.request("sandbox/snapshot", sandbox ? { sandbox } : {}); }
  restore(snapshot, sandbox) { return this.request("sandbox/restore", { snapshot, ...(sandbox ? { sandbox } : {}) }); }
  reset(sandbox) { return this.request("sandbox/reset", sandbox ? { sandbox } : {}); }
  /** Fork the main (or given) sandbox; returns the new sandbox id to pass as `sandbox`. */
  async fork(sandbox) { return (await this.request("sandbox/fork", sandbox ? { sandbox } : {})).sandbox; }
  close(sandbox) { return this.request("sandbox/close", { sandbox }); }

  async shutdown() {
    try { await this.request("shutdown"); } catch {}
    this.proc.stdin.end();
  }
}
