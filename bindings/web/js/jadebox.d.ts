export type Json = any;

export interface ToolEnvelope<T = Json> {
  ok: boolean;
  output?: T;
  error?: { code: string; message: string };
}

export declare class ToolError extends Error {
  code: string;
  detail: string;
}

export interface CommandContext {
  argv: string[];
  args: string[];
  env: Record<string, string>;
  cwd: string;
  stdin: string;
  readFile(path: string): string;
  writeFile(path: string, content: string, append?: boolean): void;
  listDir(path: string): string[];
  exists(path: string): boolean;
}

export type CommandFn = (ctx: CommandContext) => string | number | void | { stdout?: string; stderr?: string; exit_code?: number };
export type ToolFn = (input: Json) => Json | Promise<Json>;
export type HttpGet = (req: { url: string; user_agent: string }) => Promise<{ status: number; body: string }>;

export interface SandboxOptions {
  tools?: Record<string, ToolFn>;
  commands?: Record<string, CommandFn | { run: CommandFn; summary?: string; usage?: string }>;
  httpGet?: HttpGet;
  wasm?: string | URL | Response | BufferSource | WebAssembly.Module;
}

export interface BashResult {
  stdout: string;
  stderr: string;
  exit_code: number;
  cwd: string;
  stdout_truncated?: boolean;
  stderr_truncated?: boolean;
  aborted?: string;
  duration_ms: number;
}

export interface ToolSpec {
  name: string;
  description: string;
  input_schema: Json;
}

export declare function init(source?: SandboxOptions["wasm"]): Promise<unknown>;
export declare function defaultHttpGet(req: { url: string; user_agent: string }): Promise<{ status: number; body: string }>;

export declare class Sandbox {
  static create(config?: object | string, options?: SandboxOptions): Promise<Sandbox>;
  static fromSnapshot(snapshot: string | object, options?: SandboxOptions): Promise<Sandbox>;
  tools: Record<string, ToolFn>;
  addCommand(name: string, fn: CommandFn, opts?: { summary?: string; usage?: string }): void;
  removeCommand(name: string): boolean;
  setTool(name: string, fn: ToolFn): void;
  setSyncTool(name: string, fn: (input: Json) => Json): void;
  execute(name: string, input?: Json): Promise<ToolEnvelope>;
  call(name: string, input?: Json): Promise<Json>;
  bash(command: string, opts?: { stdin?: string }): Promise<BashResult>;
  read(path: string, opts?: { offset?: number; limit?: number; line_numbers?: boolean }): Promise<Json>;
  readText(path: string): Promise<string>;
  write(path: string, content: string, opts?: { append?: boolean; encoding?: "utf8" | "base64"; create_parents?: boolean }): Promise<Json>;
  edit(path: string, old_string: string, new_string: string, opts?: { replace_all?: boolean }): Promise<Json>;
  delete(path: string, opts?: { recursive?: boolean; force?: boolean }): Promise<Json>;
  webSearch(query: string, opts?: { max_results?: number }): Promise<{ results: { title: string; url: string; snippet: string }[] }>;
  webFetch(url: string, opts?: { save_to?: string }): Promise<{ url: string; status: number; content_type: string; content: string; truncated: boolean }>;
  status(): Json;
  toolSpecs(): ToolSpec[];
  anthropicTools(): ToolSpec[];
  openaiTools(): { type: "function"; function: { name: string; description: string; parameters: Json } }[];
  runToolCalls(calls: { name: string; input?: Json; arguments?: Json }[]): Promise<ToolEnvelope[]>;
  snapshot(): string;
  restore(snapshot: string | object): void;
  reset(): void;
  fork(): Sandbox;
  exportDrive(mountPath: string): string;
  config(): Json;
  free(): void;
}

export declare function configSchema(): Promise<Json>;
export declare function validateConfig(config: object | string): Promise<Json>;
export declare function builtinCommands(): Promise<{ modules: Record<string, string>; packs: Record<string, string[]> }>;
export declare function version(): Promise<string>;
export default Sandbox;
