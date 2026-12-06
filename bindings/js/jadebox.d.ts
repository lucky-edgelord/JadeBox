export class ToolError extends Error { code: string; }
export interface HostCommandCall { command: string; argv: string[]; env: Record<string, string>; cwd: string; stdin: string; }
export interface Options {
  config: string;
  binary?: string;
  tools?: Record<string, (input: any) => any | Promise<any>>;
  commands?: Record<string, (call: HostCommandCall) => string | { stdout?: string; stderr?: string; exit_code?: number } | Promise<any>>;
}
export class JadeBox {
  constructor(opts: Options);
  request(method: string, params?: object): Promise<any>;
  call(name: string, args?: object, sandbox?: string): Promise<any>;
  execute(name: string, args?: object, sandbox?: string): Promise<{ ok: boolean; output?: any; error?: { code: string; message: string } }>;
  bash(command: string, opts?: { stdin?: string }): Promise<{ stdout: string; stderr: string; exit_code: number; cwd: string }>;
  read(path: string, opts?: { offset?: number; limit?: number; line_numbers?: boolean }): Promise<any>;
  write(path: string, content: string, opts?: { append?: boolean; encoding?: string; create_parents?: boolean }): Promise<any>;
  edit(path: string, old_string: string, new_string: string, opts?: { replace_all?: boolean }): Promise<any>;
  delete(path: string, opts?: { recursive?: boolean; force?: boolean }): Promise<any>;
  status(): Promise<any>;
  toolSpecs(): Promise<Array<{ name: string; description: string; input_schema: object }>>;
  snapshot(sandbox?: string): Promise<any>;
  restore(snapshot: any, sandbox?: string): Promise<void>;
  reset(sandbox?: string): Promise<void>;
  fork(sandbox?: string): Promise<string>;
  close(sandbox: string): Promise<void>;
  shutdown(): Promise<void>;
}
