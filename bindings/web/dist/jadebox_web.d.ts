/* tslint:disable */
/* eslint-disable */

/**
 * Low-level sandbox handle (use the `Sandbox` class from `jadebox.js`).
 */
export class WasmSandbox {
    free(): void;
    [Symbol.dispose](): void;
    /**
     * Install a synchronous JS shell command.
     */
    addCommand(name: string, func: Function, summary?: string | null, usage?: string | null): void;
    /**
     * Call a non-host tool synchronously. Returns a JSON envelope.
     */
    call(tool: string, input_json: string): string;
    configJson(): string;
    exportDrive(mount_path: string): string;
    fork(): WasmSandbox;
    /**
     * Rebuild from a `snapshot()` string.
     */
    static fromSnapshot(snapshot_json: string): WasmSandbox;
    /**
     * Finish a host-tool call. `raw_envelope_json` is the implementation's result as an envelope.
     */
    hostFinish(tool: string, prepared_json: string, raw_envelope_json: string, duration_ms: number): string;
    /**
     * Validate a host-tool call; the envelope's output is the normalized input.
     */
    hostPrepare(tool: string, input_json: string): string;
    isHostTool(tool: string): boolean;
    /**
     * Build a sandbox from a JSON config string.
     *
     * `commands` maps names to JS commands (a function, or `{run, summary, usage}`). Commands the
     * config lists as `host:NAME` are installed with the config's capabilities; the rest are added
     * as plain commands.
     */
    constructor(config_json: string, commands?: object | null);
    /**
     * The HTTP GET for a built-in provider (`{url, user_agent}`), or `null` output if the tool has none.
     */
    providerRequest(tool: string, prepared_json: string): string;
    /**
     * Parse a provider's HTTP response into the raw tool output.
     */
    providerResponse(tool: string, prepared_json: string, status: number, body: string): string;
    removeCommand(name: string): boolean;
    reset(): void;
    restore(snapshot_json: string): void;
    /**
     * Register a synchronous tool implementation (used when shell commands call tools).
     */
    setSyncTool(name: string, func: Function): void;
    snapshot(): string;
    status(): string;
    toolSpecs(): string;
}

/**
 * Bundled command modules and packs.
 */
export function builtinCommands(): string;

/**
 * JSON Schema of the config format.
 */
export function configSchema(): string;

/**
 * Validate a config; returns the normalized config JSON or throws.
 */
export function validateConfig(config_json: string): string;

export function version(): string;

export type InitInput = RequestInfo | URL | Response | BufferSource | WebAssembly.Module;

export interface InitOutput {
    readonly memory: WebAssembly.Memory;
    readonly __wbg_wasmsandbox_free: (a: number, b: number) => void;
    readonly builtinCommands: (a: number) => void;
    readonly configSchema: (a: number) => void;
    readonly validateConfig: (a: number, b: number, c: number) => void;
    readonly version: (a: number) => void;
    readonly wasmsandbox_addCommand: (a: number, b: number, c: number, d: any, e: number, f: number, g: number, h: number) => void;
    readonly wasmsandbox_call: (a: number, b: number, c: number, d: number, e: number, f: number) => void;
    readonly wasmsandbox_configJson: (a: number, b: number) => void;
    readonly wasmsandbox_exportDrive: (a: number, b: number, c: number, d: number) => void;
    readonly wasmsandbox_fork: (a: number, b: number) => void;
    readonly wasmsandbox_fromSnapshot: (a: number, b: number, c: number) => void;
    readonly wasmsandbox_hostFinish: (a: number, b: number, c: number, d: number, e: number, f: number, g: number, h: number, i: number) => void;
    readonly wasmsandbox_hostPrepare: (a: number, b: number, c: number, d: number, e: number, f: number) => void;
    readonly wasmsandbox_isHostTool: (a: number, b: number, c: number) => number;
    readonly wasmsandbox_new: (a: number, b: number, c: number, d: number) => void;
    readonly wasmsandbox_providerRequest: (a: number, b: number, c: number, d: number, e: number, f: number) => void;
    readonly wasmsandbox_providerResponse: (a: number, b: number, c: number, d: number, e: number, f: number, g: number, h: number, i: number) => void;
    readonly wasmsandbox_removeCommand: (a: number, b: number, c: number) => number;
    readonly wasmsandbox_reset: (a: number, b: number) => void;
    readonly wasmsandbox_restore: (a: number, b: number, c: number, d: number) => void;
    readonly wasmsandbox_setSyncTool: (a: number, b: number, c: number, d: any) => void;
    readonly wasmsandbox_snapshot: (a: number, b: number) => void;
    readonly wasmsandbox_status: (a: number, b: number) => void;
    readonly wasmsandbox_toolSpecs: (a: number, b: number) => void;
    readonly __wasm_bindgen_func_elem_77: (a: number, b: number, c: number, d: number, e: number, f: number, g: number, h: number) => void;
    readonly __wasm_bindgen_func_elem_79: (a: number, b: number, c: number, d: number, e: number) => void;
    readonly __wasm_bindgen_func_elem_81: (a: number, b: number, c: number, d: number, e: number) => void;
    readonly __wasm_bindgen_func_elem_84: (a: number, b: number, c: number, d: number) => number;
    readonly __wbindgen_export: (a: number, b: number) => number;
    readonly __wbindgen_export2: (a: number, b: number, c: number, d: number) => number;
    readonly __wbindgen_export3: (a: number, b: number, c: number) => void;
    readonly __wbindgen_export4: (a: number) => void;
    readonly __wbindgen_export5: () => number;
    readonly __wbindgen_externrefs: WebAssembly.Table;
    readonly __wbindgen_export6: (a: number, b: number) => void;
    readonly __wbindgen_add_to_stack_pointer: (a: number) => number;
    readonly __wbindgen_export7: (a: number) => void;
    readonly __wbindgen_start: () => void;
}

export type SyncInitInput = BufferSource | WebAssembly.Module;

/**
 * Instantiates the given `module`, which can either be bytes or
 * a precompiled `WebAssembly.Module`.
 *
 * @param {{ module: SyncInitInput }} module - Passing `SyncInitInput` directly is deprecated.
 *
 * @returns {InitOutput}
 */
export function initSync(module: { module: SyncInitInput } | SyncInitInput): InitOutput;

/**
 * If `module_or_path` is {RequestInfo} or {URL}, makes a request and
 * for everything else, calls `WebAssembly.instantiate` directly.
 *
 * @param {{ module_or_path: InitInput | Promise<InitInput> }} module_or_path - Passing `InitInput` directly is deprecated.
 *
 * @returns {Promise<InitOutput>}
 */
export default function __wbg_init (module_or_path?: { module_or_path: InitInput | Promise<InitInput> } | InitInput | Promise<InitInput>): Promise<InitOutput>;
