// ACP adapter for official CLIs that speak the Agent Client Protocol on stdio
// (JSON-RPC, one message per line): the Antigravity CLI (`agy acp`). Per-CLI
// differences live in acp-profiles.ts. Each CLI keeps its own login. This file
// never reads, copies, or parses credential or session files, and it never
// refreshes tokens.
//
// Protocol: ACP v1 (https://agentclientprotocol.com) as `agy acp` 1.5.29
// speaks it on the wire: initialize, session/new, session/prompt,
// session/update, session/request_permission, session/cancel, session/load,
// session/list, session/set_config_option. agy needs no authenticate call,
// runs its own tools, and asks through session/request_permission, so Pitex
// advertises no client fs or terminal methods. The agy quirks handled here
// (late history replay after session/load, end_turn while a command still
// runs) follow Paseo's Antigravity provider (github.com/getpaseo/paseo,
// plugins/antigravity-provider).
//
// The adapter shape follows Pitex's earlier CLI adapters, which were adapted
// from T3 Code v0.1.4 (MIT), Copyright (c) 2026 T3 Tools Inc.
// https://github.com/pingdotgg/t3code
// This file is original Pitex code.

import { spawn, type ChildProcess, type ChildProcessWithoutNullStreams } from "node:child_process";
import { randomUUID } from "node:crypto";
import { accessSync, constants as fsConstants, mkdirSync, mkdtempSync, readFileSync, realpathSync, rmSync, writeFileSync } from "node:fs";
import { homedir, tmpdir } from "node:os";
import { delimiter, join, posix, resolve, win32 } from "node:path";

import { mergeUsage, promptImages, RECONNECTING_COMMANDS, SessionGate, statsFromUsage, usageEvent, windowsSystemProgram, type AdapterHost, type ErrorCode, type Usage, type AdapterStartOptions, type CliAdapter, type ModeState, type PiCommand, type PiImage } from "./adapter.ts";
import type { AcpProfile } from "./acp-profiles.ts";
import {
  approvalFromPermission,
  approvalKey,
  cancelledPermission,
  catalogFromAcp,
  closeTurn,
  createHistory,
  createStreamState,
  finishHistoryTurn,
  historyMessages,
  mapSessionUpdate,
  permissionActions,
  permissionOptions,
  permissionResult,
  permissionResultForAction,
  pushUserMessage,
  recordSessionUpdate,
  visibleModels,
  type AcpCatalog,
  type AcpModel,
  type HistoryState,
  type Json,
  type PermissionOption,
  type StreamState,
} from "./acp-map.ts";
import { parseRecord } from "./jsonrpc.ts";
import { approvalProblem } from "./tool-detail.ts";
import {
  appendUserMessage,
  importListedSessions,
  rememberSession,
  sessionModeFor,
  SESSION_SCAN_LIMIT,
  foreignSessionMessage,
  sessionBackend,
  threadIdFor,
  writeSessionPrelude,
} from "./session-index.ts";

const PROMPT_TIMEOUT_MS = 30 * 60 * 1000;
const LOAD_TIMEOUT_MS = 120_000;
const LIST_TIMEOUT_MS = 10_000;
/** Longest wait for a load replay to go quiet. */
const REPLAY_WAIT_LIMIT_MS = 10_000;
/** Longest wait for the CLI to answer a prompt that Stop cancelled. */
const CANCEL_WAIT_LIMIT_MS = 10_000;
/** After a deferred end_turn and its commands, close this long after the follow-up reply's usage_update. */
const DEFER_SETTLE_MS = 500;
/** ... or this long after the last update while no finished reply has arrived (agy asks the model again first). */
const DEFER_QUIET_LIMIT_MS = 120_000;

export function findCli(profile: AcpProfile, env: NodeJS.ProcessEnv, platform = process.platform): string | null {
  const explicit = env[profile.pathEnv];
  if (explicit && isExecutable(explicit)) return explicit;
  const directories = (env.PATH ?? "").split(delimiter).filter(Boolean);
  const home = env.HOME || homedir();
  directories.push(join(home, ".local", "bin"), "/usr/local/bin", "/opt/homebrew/bin");
  const base = profile.binary;
  const names = platform === "win32" ? [`${base}.exe`, `${base}.cmd`, base] : [base];
  for (const directory of directories) {
    for (const name of names) {
      const candidate = join(directory, name);
      if (isExecutable(candidate)) return candidate;
    }
  }
  return null;
}

export interface CliLaunchSpec {
  command: string;
  args: string[];
  windowsVerbatimArguments?: boolean;
}

/**
 * Relative path from `<home>/<depth subdirs>` to `targetDir`, for CLI flags
 * like `--cli_dir_name` that the CLI joins onto its app-data directory.
 * Returns null when `targetDir` cannot be reached relatively (for example a
 * different Windows drive letter).
 */
export function cliSettingsRelativePath(
  home: string,
  targetDir: string,
  depth: number,
  platform = process.platform
): string | null {
  if (!home || !targetDir || depth < 0) return null;
  const pathApi = platform === "win32" ? win32 : posix;
  const rel = pathApi.relative(pathApi.resolve(home), pathApi.resolve(targetDir));
  if (!rel || pathApi.isAbsolute(rel) || /^[a-zA-Z]:/.test(rel)) return null;
  const ups = Array.from({ length: depth }, () => "..");
  return pathApi.join(...ups, rel);
}

function prepareCliSettings(
  profile: AcpProfile,
  env: NodeJS.ProcessEnv,
  sessionDir: string,
  platform = process.platform
): { dir: string; args: string[] } | null {
  const spec = profile.cliSettings;
  if (!spec) return null;
  const home = platform === "win32" ? env.USERPROFILE || env.HOME || homedir() : env.HOME || homedir();
  // Catalog probes are terminated with SIGKILL after listing models, and the host deletes
  // their throwaway sessionDir; placing the temp folder inside it avoids leaking dirs in /tmp.
  const probe = env.PITEX_CATALOG_PROBE === "1";
  const rawBases = [probe ? sessionDir : tmpdir(), tmpdir(), sessionDir, platform === "win32" ? env.LOCALAPPDATA : undefined];
  const bases = [...new Set(rawBases.filter((value): value is string => typeof value === "string" && value.length > 0))];
  for (const base of bases) {
    if (!cliSettingsRelativePath(home, join(base, "pitex-agy-probe"), spec.appDataDepth, platform)) continue;
    let dir: string | null = null;
    try {
      mkdirSync(base, { recursive: true });
      dir = mkdtempSync(join(base, "pitex-agy-"));
      try {
        dir = realpathSync(dir);
      } catch {
        // Keep the created path if realpath is unavailable.
      }
      const rel = cliSettingsRelativePath(home, dir, spec.appDataDepth, platform);
      if (!rel) {
        rmSync(dir, { recursive: true, force: true });
        continue;
      }
      writeFileSync(join(dir, "settings.json"), `${JSON.stringify(spec.settings)}\n`, { encoding: "utf8", mode: 0o600 });
      return { dir, args: [spec.flag, rel] };
    } catch {
      if (dir) {
        try {
          rmSync(dir, { recursive: true, force: true });
        } catch {
          // Best-effort cleanup of the failed candidate.
        }
      }
    }
  }
  throw new Error(
    `${profile.displayName} permission settings could not be isolated for this session. Set Tool Permission to request-review or strict in \`agy\` (/config) or use a temp folder on the same drive as your home folder.`
  );
}

/**
 * The profile's fixed ACP arguments plus optional per-process flags (such as
 * `--cli_dir_name`). Windows CreateProcess cannot run a shebang. A node or bun
 * shebang is started with this process's node. The check reads only the first
 * 128 bytes of the executable. A `.cmd` / `.bat` shim is started through
 * `cmd.exe /d /s /c` with validated arguments only. `%` and other cmd
 * metacharacters are rejected. `.exe` is spawned directly.
 */
export function cliLaunchSpec(
  profile: AcpProfile,
  binary: string,
  platform = process.platform,
  extraArgs: readonly string[] = []
): CliLaunchSpec {
  const args = [...profile.args, ...extraArgs];
  const direct = { command: binary, args };
  if (platform !== "win32") return direct;
  if (/\.exe$/i.test(binary)) return direct;
  if (/\.(cmd|bat)$/i.test(binary)) {
    const quoted = quoteCmdExecutable(binary);
    if (!quoted) throw new Error(`${profile.displayName} path cannot be launched through cmd.exe.`);
    const cmdArgs = args.map((arg) => quoteCmdArg(arg));
    if (cmdArgs.some((arg) => arg === null)) {
      throw new Error(`${profile.displayName} arguments cannot be launched through cmd.exe.`);
    }
    return {
      command: windowsSystemProgram("cmd.exe"),
      // /s strips the first and last quote of the line, so the whole of it gets a pair of its own.
      args: ["/d", "/s", "/c", `"${quoted} ${cmdArgs.join(" ")}"`],
      windowsVerbatimArguments: true,
    };
  }
  let header = "";
  try {
    header = readFileSync(binary).subarray(0, 128).toString("utf8");
  } catch {
    return direct;
  }
  if (header.startsWith("#!") && /node|bun/.test(header)) {
    return { command: process.execPath, args: [binary, ...args] };
  }
  return direct;
}

function quoteCmdExecutable(binary: string): string | null {
  if (!binary || /[\r\n"%!^&|<>]/.test(binary)) return null;
  return `"${binary}"`;
}

function quoteCmdArg(arg: string): string | null {
  if (/[\r\n"%!^&|<>]/.test(arg)) return null;
  return /\s/.test(arg) ? `"${arg}"` : arg;
}

function isExecutable(path: string): boolean {
  try {
    accessSync(path, fsConstants.X_OK);
    return true;
  } catch {
    return false;
  }
}

function asObject(value: unknown): Json | null {
  return value && typeof value === "object" && !Array.isArray(value) ? (value as Json) : null;
}

function asString(value: unknown): string | null {
  return typeof value === "string" && value.length > 0 ? value : null;
}

function isMethodNotFound(error: unknown): boolean {
  const message = error instanceof Error ? error.message : "";
  const code = error instanceof AcpRpcError ? error.code : undefined;
  return code === -32601 || /method not found/i.test(message);
}

/** The profile's sign-in message for an auth failure. The CLI's own error text is not forwarded. */
function authFailure(profile: AcpProfile, error: unknown): string | null {
  const message = error instanceof Error ? error.message : "";
  if (profile.keyringLocked && /keyring/i.test(message)) return profile.keyringLocked;
  return /\bauth\b|oauth|authenticat|authori[sz]|not logged in|log back in/i.test(message) ? profile.signedOut : null;
}

/** A foreground command that agy may still be running after it sends end_turn. Daemons never finish. */
function blocksTurnEnd(update: Json): boolean {
  const input = asObject(update.rawInput) ?? asObject(update.args);
  return (update.name === "run_command" || update.kind === "execute") && input?.IsDaemon !== true;
}

class AcpRpcError extends Error {
  readonly code: number;
  constructor(message: string, code = -32000) {
    super(message);
    this.name = "AcpRpcError";
    this.code = code;
  }
}

interface PendingRpc {
  resolve: (value: unknown) => void;
  reject: (error: Error) => void;
  timer: NodeJS.Timeout;
  /** Runs synchronously inside dispatch() before Promise microtasks, preserving protocol order against subsequent lines in the same chunk. */
  onResult?: (value: unknown) => void;
}

/** Matches the host's cap on one agent output line. */
export const MAX_LINE_CHARS = 64 * 1024 * 1024;

/**
 * Newline-delimited JSON-RPC for the ACP child.
 * Inbound messages go through the shared secret redaction before dispatch.
 * This class does not read credential files.
 */
export class AcpRpc {
  private nextId = 1;
  private parts: string[] = [];
  private size = 0;
  private discarding = false;
  private pending = new Map<number, PendingRpc>();
  private closed = false;
  private readonly child: ChildProcessWithoutNullStreams;
  private readonly onNotification: (method: string, params: Json) => void;
  private readonly onServerRequest: (method: string, id: string | number, params: Json) => void;
  private readonly onClose?: (message: string) => void;
  private readonly name: string;

  constructor(
    name: string,
    child: ChildProcessWithoutNullStreams,
    onNotification: (method: string, params: Json) => void,
    onServerRequest: (method: string, id: string | number, params: Json) => void,
    onClose?: (message: string) => void
  ) {
    this.name = name;
    this.child = child;
    this.onNotification = onNotification;
    this.onServerRequest = onServerRequest;
    this.onClose = onClose;
    child.stdout.setEncoding("utf8");
    child.stdout.on("data", (chunk: string) => this.ingest(chunk));
    child.on("exit", () => {
      this.failAll(`${name} exited.`);
      this.onClose?.(`${name} exited.`);
    });
    child.on("error", (error) => {
      this.failAll(error.message);
      this.onClose?.(error.message);
    });
    child.stdin.on("error", (error: NodeJS.ErrnoException) => {
      const message =
        error.code === "EPIPE" ? `${name} is unavailable.` : `${name} is unavailable (${error.message}).`;
      this.failAll(message);
      this.onClose?.(message);
    });
  }

  request(method: string, params: unknown, timeoutMs = 30_000, onResult?: (value: unknown) => void): Promise<unknown> {
    if (this.closed) return Promise.reject(new AcpRpcError(`${this.name} is not running.`));
    const id = this.nextId++;
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        this.pending.delete(id);
        const message = `${this.name} timed out waiting for ${method}.`;
        if (method === "session/prompt") {
          this.close();
          this.onClose?.(message);
        }
        reject(new AcpRpcError(message));
      }, timeoutMs);
      this.pending.set(id, { resolve, reject, timer, onResult });
      this.send({ jsonrpc: "2.0", id, method, params: params ?? {} });
    });
  }

  notify(method: string, params: unknown = {}): void {
    this.send({ jsonrpc: "2.0", method, params });
  }

  respond(id: string | number, result: unknown): void {
    this.send({ jsonrpc: "2.0", id, result });
  }

  fail(id: string | number, message: string): void {
    this.send({ jsonrpc: "2.0", id, error: { code: -32000, message } });
  }

  close(): void {
    this.closed = true;
    this.failAll(`${this.name} stopped.`);
  }

  private send(message: unknown): void {
    if (this.closed) return;
    this.child.stdin.write(`${JSON.stringify(message)}\n`);
  }

  private ingest(chunk: string): void {
    if (this.closed) return;
    let start = 0;
    while (start < chunk.length) {
      const newline = chunk.indexOf("\n", start);
      const end = newline < 0 ? chunk.length : newline;
      if (!this.discarding) {
        this.parts.push(chunk.slice(start, end));
        this.size += end - start;
        if (this.size > MAX_LINE_CHARS) {
          this.parts = [];
          this.size = 0;
          this.discarding = true;
        }
      }
      if (newline < 0) return;
      start = newline + 1;
      const line = this.discarding ? "" : this.parts.join("").replace(/\r$/, "");
      this.parts = [];
      this.size = 0;
      this.discarding = false;
      if (!line.trim()) continue;
      const message = parseRecord(line);
      if (message) this.dispatch(message);
    }
  }

  private dispatch(message: Json): void {
    const method = typeof message.method === "string" ? message.method : "";
    const params = asObject(message.params) ?? {};
    const hasId = Object.prototype.hasOwnProperty.call(message, "id");
    if (method && hasId) {
      const id = message.id;
      if (typeof id === "string" || typeof id === "number") this.onServerRequest(method, id, params);
      return;
    }
    if (hasId && (Object.prototype.hasOwnProperty.call(message, "result") || message.error)) {
      const id = typeof message.id === "number" ? message.id : Number(message.id);
      const waiter = this.pending.get(id);
      if (!waiter) return;
      clearTimeout(waiter.timer);
      this.pending.delete(id);
      if (message.error && typeof message.error === "object") {
        const error = message.error as { message?: string; code?: number };
        waiter.reject(new AcpRpcError(error.message || `${this.name} request failed.`, error.code ?? -32000));
        return;
      }
      waiter.onResult?.(message.result);
      waiter.resolve(message.result);
      return;
    }
    if (method) this.onNotification(method, params);
  }

  private failAll(message: string): void {
    this.closed = true;
    for (const [id, waiter] of this.pending) {
      clearTimeout(waiter.timer);
      waiter.reject(new AcpRpcError(message));
      this.pending.delete(id);
    }
  }
}

interface PendingApproval {
  rpcId: string | number;
  options: PermissionOption[];
  /** approvalKey of the request, for the session-only "Always allow" fallback. */
  key?: string;
}

/** How to finish a child that ignored the graceful stop. */
export function forceKillPlan(
  pid: number,
  platform = process.platform
): { command: string; args: string[] } | { signal: "SIGKILL" } {
  if (platform === "win32" && Number.isInteger(pid) && pid > 0) {
    return { command: windowsSystemProgram("taskkill.exe"), args: ["/PID", String(pid), "/T", "/F"] };
  }
  return { signal: "SIGKILL" };
}

export async function stopChild(child: ChildProcess, graceMs = 2000): Promise<void> {
  child.stdin?.on("error", () => {
    // Closing stdin after the CLI has gone raises EPIPE. Shutdown handles it.
  });
  if (child.exitCode !== null || child.signalCode !== null) return;
  try {
    child.stdin?.end();
  } catch {
    // The pipe is already closed when the CLI exits on its own.
  }
  try {
    child.kill();
  } catch {
    // Exit won the race with the graceful signal.
  }
  await waitForChildExit(child, graceMs);
  if (child.exitCode !== null || child.signalCode !== null) return;
  try {
    await forceKillChild(child);
  } catch {
    // The process can exit between the check and the signal.
  }
  await waitForChildExit(child, graceMs);
}

function waitForChildExit(child: ChildProcess, graceMs: number): Promise<void> {
  if (child.exitCode !== null || child.signalCode !== null) return Promise.resolve();
  return new Promise((resolve) => {
    const timer = setTimeout(resolve, graceMs);
    child.once("exit", () => {
      clearTimeout(timer);
      resolve();
    });
  });
}

function forceKillChild(child: ChildProcess): Promise<void> {
  const plan = forceKillPlan(child.pid ?? 0);
  if ("signal" in plan) {
    try {
      child.kill(plan.signal);
    } catch {
      // Already exited.
    }
    return Promise.resolve();
  }
  return new Promise((resolve) => {
    let settled = false;
    const done = () => {
      if (settled) return;
      settled = true;
      resolve();
    };
    const killer = spawn(plan.command, plan.args, { windowsHide: true, stdio: "ignore" });
    killer.once("exit", done);
    killer.once("error", () => {
      try {
        child.kill("SIGKILL");
      } catch {
        // Already exited.
      }
      done();
    });
  });
}

export class AcpAdapter implements CliAdapter {
  readonly id: string;
  readonly displayName: string;
  readonly profile: AcpProfile;
  unavailableReason: string | null = null;

  private rpc: AcpRpc | null = null;
  private child: ChildProcessWithoutNullStreams | null = null;
  private cwd = process.cwd();
  private sessionDir = "";
  private developerInstructions = "";
  private env: NodeJS.ProcessEnv = process.env;
  private stream: StreamState = createStreamState();
  private history: HistoryState = createHistory();
  private host: AdapterHost | null = null;
  private sessionId: string | null = null;
  /** The session a session/load is opening. */
  private loadingId: string | null = null;
  /** The last session/prompt; `answered` settles once the CLI has answered it. */
  private lastPrompt: { sessionId: string | null; answered: Promise<void> } | null = null;
  private sessionPath: string | null = null;
  private modelId: string | null = null;
  private modelTouched = false;
  private effort: string | null = null;
  private effortTouched = false;
  private models: AcpModel[] = [];
  private efforts: string[] = [];
  private modelConfigId: string | null = null;
  private effortConfigId: string | null = null;
  private modeConfigId: string | null = null;
  private currentMode: string | null = null;
  /** The CLI's permission modes (catalog), filtered to profile.modes for the picker. */
  private modeOptions: ModeState["options"] = [];
  /** Mode the user picked for this conversation; null means profile.forceMode. */
  private selectedMode: string | null = null;
  /** The pick the CLI took last in this conversation: a refused one goes back to it. */
  private acceptedMode: string | null = null;
  private modePicks = 0;
  private loadSession = false;
  private listSessions = false;
  /** `promptCapabilities.image` from initialize. */
  private imagePrompts = false;
  private systemPromptAppend = false;
  /** The next prompt carries the instructions, for an agy without systemPrompt.append. */
  private instructionsPending = false;
  private pending = new Map<string, PendingApproval>();
  /** Session-only "Always allow" for a CLI that offers no allow_always option. */
  private allowRules = new Set<string>();
  private commands: Json[] = [];
  private running = false;
  /** A prompt is waiting for session/new or the mode check before it is sent. */
  private starting = false;
  private turn = 0;
  private readonly sessionGate = new SessionGate();
  /** Count of pending new_session / switch_session commands queued on sessionGate. */
  private pendingSessionChanges = 0;
  /** Detached child shutdowns started by markClosed so stop() awaits them. */
  private stoppingChildren = new Set<Promise<void>>();
  /** Prompts sent while a turn runs. Each one starts after the turn before it ends. */
  private queue: { message: string; images: PiImage[] }[] = [];
  /** Foreground commands still running in this turn (deferTurnOnRunningTools). */
  private openTools = new Set<string>();
  private deferredStop: string | null = null;
  private deferTimer: NodeJS.Timeout | null = null;
  /** Reply after the last tool: idle, streaming text, or finished by a usage_update. */
  private reply: "idle" | "open" | "settled" = "idle";
  /** Tool calls that went through session/request_permission (CLIs that run their own commands). */
  private asked = new Set<string>();
  /** Last known ACP `kind` per toolCallId, for updates that omit `kind`. */
  private toolKinds = new Map<string, string>();
  /** Temp folder holding Pitex's per-process settings.json when profile.cliSettings is used. */
  private cliSettingsDir: string | null = null;
  /** True while `default` mode is backed by Pitex's isolated request-review settings. */
  private editsAsk = false;
  private noticeShown = false;
  private unaskedCommandWarned = false;
  private unaskedEditWarned = false;
  private ignoreUpdates = false;
  private suppressUserChunks = false;
  private suppressLive = false;
  private lastReplayAt = 0;
  private acceptClose = false;
  private stopped = false;
  /** Latest usage (`usage_update` and the prompt result); `get_session_stats` reads it too. */
  private usage: Usage = {};

  constructor(profile: AcpProfile) {
    this.profile = profile;
    this.id = profile.id;
    this.displayName = profile.displayName;
  }

  async start(options: AdapterStartOptions): Promise<void> {
    this.cwd = options.cwd;
    this.sessionDir = options.sessionDir;
    this.developerInstructions = options.developerInstructions ?? "";
    this.env = options.env;
    this.stopped = false;
    try {
      await this.connect(options.env);
      // A CLI that dies before this fails connect() itself, which reports it once.
      this.acceptClose = true;
      this.unavailableReason = null;
    } catch (error) {
      await this.stop();
      this.unavailableReason = error instanceof Error ? error.message : this.profile.missing;
    }
  }

  private async connect(env: NodeJS.ProcessEnv): Promise<void> {
    const profile = this.profile;
    const binary = findCli(profile, env);
    if (!binary) throw new Error(profile.missing);
    this.editsAsk = false;
    this.unaskedCommandWarned = false;
    this.unaskedEditWarned = false;
    this.toolKinds.clear();
    const prepared = prepareCliSettings(profile, env, this.sessionDir);
    this.cliSettingsDir = prepared?.dir ?? null;
    this.editsAsk = Boolean(prepared);
    const launch = cliLaunchSpec(profile, binary, process.platform, prepared?.args ?? []);
    const child = spawn(launch.command, launch.args, {
      cwd: this.cwd,
      env,
      stdio: ["pipe", "pipe", "pipe"],
      windowsHide: true,
      windowsVerbatimArguments: launch.windowsVerbatimArguments === true,
    }) as ChildProcessWithoutNullStreams;
    this.child = child;
    child.stderr.setEncoding("utf8");
    child.stderr.on("data", () => {
      // CLI diagnostics stay off the pi event stream.
    });
    const rpc = new AcpRpc(
      profile.displayName,
      child,
      (method, params) => this.onNotification(method, params),
      (method, id, params) => this.onServerRequest(method, id, params),
      (message) => {
        // A late error of a CLI already replaced says nothing about the new one.
        if (this.rpc === rpc) this.markClosed(message);
      }
    );
    this.rpc = rpc;
    const init = asObject(
      await this.rpc.request("initialize", {
        protocolVersion: 1,
        clientInfo: { name: "pitex", title: "Pitex", version: "0.1.0" },
        clientCapabilities: {},
      })
    );
    if (!init) throw new Error(profile.missing);
    const version = init.protocolVersion;
    if (version !== undefined && version !== 1 && version !== "1") {
      throw new Error(`${profile.displayName} speaks an ACP version Pitex does not support.`);
    }
    const capabilities = asObject(init.agentCapabilities);
    this.loadSession = capabilities?.loadSession === true;
    this.imagePrompts = asObject(capabilities?.promptCapabilities)?.image === true;
    const listing = asObject(capabilities?.sessionCapabilities)?.list;
    this.listSessions = listing !== undefined && listing !== null && listing !== false;
    const antigravity = asObject(asObject(capabilities?._meta)?.antigravity);
    this.systemPromptAppend = asObject(antigravity?.systemPrompt)?.append === true;
    this.mergeCatalog(catalogFromAcp(init, profile));
    // The host's model-menu check runs with a throwaway session folder; it only needs the catalog.
    if (env.PITEX_CATALOG_PROBE !== "1") await this.importSessions();
    // Config-option models arrive only with a session. A session that never
    // gets a prompt is not saved by agy, so this leaves nothing in its history.
    await this.openSession(null);
  }

  private markClosed(message: string): void {
    if (!this.acceptClose) return;
    this.acceptClose = false;
    this.unavailableReason = message;
    this.queue = [];
    this.completeTurn("refusal", message);
    this.dropPending();
    const stopping = this.retireChild();
    this.stoppingChildren.add(stopping);
    void stopping.finally(() => this.stoppingChildren.delete(stopping));
    this.host?.emit({ type: "extension_error", error: message });
  }

  /** Detaches the active child/rpc/settings folder and terminates the process asynchronously. */
  private retireChild(): Promise<void> {
    const child = this.child;
    const settingsDir = this.cliSettingsDir;
    const rpc = this.rpc;
    this.child = null;
    this.cliSettingsDir = null;
    this.rpc = null;
    this.lastPrompt = null;
    rpc?.close();
    return (async () => {
      if (child) {
        try {
          await stopChild(child);
        } catch {
          // Stop still finishes when the final signal cannot be delivered.
        }
      }
      if (settingsDir) {
        try {
          rmSync(settingsDir, { recursive: true, force: true });
        } catch {
          // A vanished or locked temp folder must not block shutdown.
        }
      }
    })();
  }

  handleCommand(command: PiCommand, host: AdapterHost): Promise<void> {
    return this.sessionGate.track(command.type, () => this.runCommand(command, host));
  }

  private async runCommand(command: PiCommand, host: AdapterHost): Promise<void> {
    this.host = host;
    if (this.profile.notice && !this.noticeShown && !this.unavailableReason) {
      this.noticeShown = true;
      host.emit({ type: "extension_error", error: this.profile.notice });
    }
    if ((this.unavailableReason || this.sessionGate.connecting) && RECONNECTING_COMMANDS.has(command.type)) {
      await this.sessionGate.reconnect(() => this.reconnect(), host);
      if (this.signInBlocked() && (command.type === "prompt" || command.type === "steer")) {
        // A failed turn (not a refused prompt), so the hosts show the sign-in row with Retry.
        host.respond(command.type, true, {}, undefined, command.id);
        for (const event of closeTurn(this.stream, "refusal", this.unavailableReason ?? undefined, "signed_out")) host.emit(event);
        return;
      }
    }
    if (this.unavailableReason && command.type !== "abort") {
      host.respond(command.type, false, undefined, this.unavailableReason, command.id);
      return;
    }
    try {
      switch (command.type) {
        case "prompt":
          await this.prompt(command, host);
          return;
        case "steer":
          // ACP has no steer. Mid-turn text waits in the queue like a typed follow-up.
          await this.prompt({ ...command, type: "prompt" }, host);
          return;
        case "abort":
          await this.abort(host, command.id);
          return;
        case "new_session":
          this.pendingSessionChanges += 1;
          this.cancelStart();
          try {
            await this.sessionGate.run(() => this.newSession(host, command.id));
          } finally {
            this.pendingSessionChanges -= 1;
          }
          return;
        case "switch_session": {
          const sessionPath = command.sessionPath ?? "";
          const owner = sessionBackend(sessionPath);
          const valid = (!owner || owner === this.id) && Boolean(threadIdFor(this.sessionDir, sessionPath)) && this.loadSession;
          this.pendingSessionChanges += 1;
          if (valid) this.cancelStart();
          try {
            await this.sessionGate.run(() => this.switchSession(command, host));
          } finally {
            this.pendingSessionChanges -= 1;
          }
          return;
        }
        case "get_messages":
          host.respond(
            "get_messages",
            true,
            { messages: historyMessages(this.history), ...(this.history.todos ? { todos: this.history.todos } : {}) },
            undefined,
            command.id
          );
          return;
        case "get_state":
          host.respond("get_state", true, this.stateData(), undefined, command.id);
          return;
        case "get_available_models":
          host.respond("get_available_models", true, { models: visibleModels(this.models) }, undefined, command.id);
          return;
        case "get_available_thinking_levels":
          host.respond(
            "get_available_thinking_levels",
            true,
            { levels: this.thinkingLevels() },
            undefined,
            command.id
          );
          return;
        case "set_model":
          await this.setModel(command, host);
          return;
        case "set_thinking_level":
          await this.setEffort(command, host);
          return;
        case "set_mode":
          await this.setMode(command, host);
          return;
        case "get_session_stats":
          host.respond("get_session_stats", true, statsFromUsage(this.usage), undefined, command.id);
          return;
        case "get_commands":
          host.respond("get_commands", true, { commands: this.commands }, undefined, command.id);
          return;
        case "refresh_sessions":
          // Sessions started in a terminal while Pitex runs, before the history list opens.
          host.respond("refresh_sessions", true, { imported: await this.importSessions() }, undefined, command.id);
          return;
        case "approval_response":
          this.resolveApproval(command);
          host.respond("approval_response", true, {}, undefined, command.id);
          return;
        default:
          host.respond(command.type, false, undefined, `Unsupported command: ${command.type}`, command.id);
      }
    } catch (error) {
      const message = error instanceof Error ? error.message : `${this.displayName} request failed.`;
      host.respond(command.type, false, undefined, message, command.id);
    }
  }

  private signInBlocked(): boolean {
    const reason = this.unavailableReason;
    return reason !== null && (reason === this.profile.signedOut || reason === this.profile.keyringLocked);
  }

  /**
   * Starts the CLI again after a sign-in failure or its death, back on the same conversation when it
   * can load it; true when it runs now.
   */
  private async reconnect(): Promise<boolean> {
    const { sessionId, sessionPath: path } = this;
    const resume = this.loadSession ? sessionId : null;
    await this.stop();
    // The updates of the new process are for the session it is about to name.
    this.sessionId = null;
    this.ignoreUpdates = false;
    await this.start({ cwd: this.cwd, sessionDir: this.sessionDir, developerInstructions: this.developerInstructions, env: this.env });
    if (this.unavailableReason) {
      this.sessionId = sessionId;
      return false;
    }
    if (resume) {
      try {
        await this.openSession(resume);
        this.sessionPath = path;
        return true;
      } catch {
        // The old session did not load; the next prompt starts a new conversation file.
      }
    }
    this.sessionPath = null;
    this.history = createHistory();
    return true;
  }

  async stop(): Promise<void> {
    this.stopped = true;
    this.acceptClose = false;
    this.clearDeferred();
    this.queue = [];
    this.dropPending();
    await Promise.all([this.retireChild(), ...this.stoppingChildren]);
  }

  private async prompt(command: PiCommand, host: AdapterHost): Promise<void> {
    const message = command.message ?? "";
    if (!message.trim()) {
      host.respond("prompt", false, undefined, "The prompt was empty.", command.id);
      return;
    }
    const images = promptImages(command);
    if (images.length > 0 && !this.imagePrompts) {
      host.respond("prompt", false, undefined, `${this.displayName} does not accept images.`, command.id);
      return;
    }
    while (this.pendingSessionChanges > 0 || (!this.running && !this.starting && this.sessionGate.opening())) {
      const opening = this.sessionGate.opening();
      if (!opening) break;
      await opening;
    }
    if (this.running || this.starting) {
      this.queue.push({ message, images });
      host.respond("prompt", true, { queued: true }, undefined, command.id);
      return;
    }
    let started: boolean;
    try {
      started = await this.startTurn(message, images);
    } catch (error) {
      this.drainQueue();
      throw error;
    }
    if (!started) {
      host.respond("prompt", false, undefined, "The prompt was cancelled before it was sent.", command.id);
      return;
    }
    host.respond("prompt", true, this.resumableFile(), undefined, command.id);
  }

  private async startTurn(message: string, images: PiImage[] = []): Promise<boolean> {
    const turn = ++this.turn;
    this.starting = true;
    try {
      // The cancelled turn's last updates come before the answer to its prompt (ACP), so they end there.
      const last = this.lastPrompt;
      if (last && last.sessionId === this.sessionId && !(await settledWithin(last.answered, CANCEL_WAIT_LIMIT_MS))) {
        if (turn !== this.turn) return false;
        const reason = `${this.displayName} did not finish cancelling the previous prompt. Send the message again to reconnect.`;
        this.rpc?.close();
        this.markClosed(reason);
        throw new Error(reason);
      }
      if (!this.sessionId) {
        await this.sessionGate.run(async () => {
          if (turn !== this.turn) return;
          try {
            if (!this.sessionId) await this.openSession(null, turn);
          } catch (error) {
            if (turn === this.turn) throw error;
          }
        });
      }
      // The CLI's mode can change mid-session (`/plan`, its settings, an update dropped after an
      // abort), so set the selected one before every turn instead of trusting the cached value.
      else if (this.profile.forceMode) await this.forceMode();
    } finally {
      if (turn === this.turn) this.starting = false;
    }
    // Stop, a new session, or a switch arrived while the session was starting.
    if (turn !== this.turn) return false;
    if (!this.sessionPath) {
      this.sessionPath = joinSession(this.sessionDir, `${this.profile.id}-${randomUUID()}.jsonl`);
      writeSessionPrelude(this.sessionPath, message, this.cwd, images);
      if (this.sessionId) this.remember();
    } else {
      appendUserMessage(this.sessionPath, message, images);
    }
    pushUserMessage(this.history, message, images);
    this.suppressUserChunks = true;
    this.ignoreUpdates = false;
    this.running = true;
    this.openTools.clear();
    this.reply = "idle";
    const prefixed = this.instructionsPending;
    const promptSession = this.sessionId;
    const text = prefixed ? `${this.developerInstructions}\n\n${message}` : message;
    let deferredAtResult = false;
    const pending = this.rpc?.request(
      "session/prompt",
      {
        sessionId: this.sessionId,
        prompt: [
          ...images.map((image) => ({ type: "image", mimeType: image.mimeType, data: image.data })),
          { type: "text", text },
        ],
      },
      PROMPT_TIMEOUT_MS,
      (result) => {
        // Capture foreground tool state synchronously while dispatching the prompt result,
        // before a tool_call_update(completed) later in the same stdout chunk empties openTools.
        if (
          turn === this.turn &&
          this.running &&
          this.profile.deferTurnOnRunningTools &&
          asString(asObject(result)?.stopReason) === "end_turn" &&
          this.openTools.size > 0
        ) {
          deferredAtResult = true;
          this.deferredStop = "end_turn";
        }
      }
    );
    const answered = pending
      ?.then((result) => {
        // Spend the instructions only once agy accepted the prompt (a cancelled turn still resolves here).
        if (prefixed && promptSession === this.sessionId) this.instructionsPending = false;
        if (turn !== this.turn || !this.running) return;
        this.notePromptUsage(asObject(asObject(result)?.usage));
        this.endTurn(asString(asObject(result)?.stopReason), deferredAtResult);
      })
      .catch((error: unknown) => {
        if (turn !== this.turn) return;
        const signedOut = authFailure(this.profile, error);
        if (signedOut) {
          this.unavailableReason = signedOut;
          this.queue = [];
          this.completeTurn("refusal", signedOut, "signed_out");
          return;
        }
        const text = error instanceof Error ? error.message : `${this.displayName} request failed.`;
        this.completeTurn("refusal", text);
      });
    this.lastPrompt = answered ? { sessionId: promptSession, answered } : null;
    return true;
  }

  /** agy can send end_turn while a foreground command still runs; the turn stays open until it ends. */
  private endTurn(stopReason: string | null, deferredAtResult = false): void {
    if (this.profile.deferTurnOnRunningTools && stopReason === "end_turn" && (deferredAtResult || this.openTools.size > 0)) {
      this.deferredStop = stopReason;
      this.settleDeferred();
      return;
    }
    this.completeTurn(stopReason);
  }

  private trackTool(update: Json): void {
    const id = asString(update.toolCallId);
    if (!id) return;
    const status = asString(update.status);
    if (status === "completed" || status === "failed") this.openTools.delete(id);
    else if (blocksTurnEnd(update)) {
      this.openTools.add(id);
      this.reply = "idle";
    }
  }

  /**
   * After a deferred end_turn, agy asks the model again once the commands end. Close
   * DEFER_SETTLE_MS after the usage_update that follows that reply's text, or after
   * DEFER_QUIET_LIMIT_MS of quiet when no reply comes (Paseo's antigravity provider does the same).
   */
  private settleDeferred(): void {
    if (this.deferTimer) clearTimeout(this.deferTimer);
    this.deferTimer = null;
    if (this.deferredStop === null || this.openTools.size > 0) return;
    const stop = this.deferredStop;
    const wait = this.reply === "settled" ? DEFER_SETTLE_MS : DEFER_QUIET_LIMIT_MS;
    this.deferTimer = setTimeout(() => this.completeTurn(stop), wait);
  }

  private clearDeferred(): void {
    if (this.deferTimer) clearTimeout(this.deferTimer);
    this.deferTimer = null;
    this.deferredStop = null;
    this.openTools.clear();
    this.reply = "idle";
  }

  /** Cancels a prompt still waiting for its session; true when one was waiting. */
  private cancelStart(): boolean {
    const waiting = this.starting;
    this.starting = false;
    this.turn += 1;
    return waiting;
  }

  private async abort(host: AdapterHost, id?: string): Promise<void> {
    const waiting = this.cancelStart();
    this.queue = [];
    this.ignoreUpdates = true;
    this.denyOutstanding("cancelled");
    if (this.rpc && this.sessionId) this.rpc.notify("session/cancel", { sessionId: this.sessionId });
    if (this.running) this.completeTurn("cancelled");
    else if (waiting || this.stream.turnOpen) {
      for (const event of closeTurn(this.stream, "cancelled")) host.emit(event);
    }
    host.respond("abort", true, {}, undefined, id);
  }

  private async newSession(host: AdapterHost, id?: string): Promise<void> {
    this.cancelStart();
    this.usage = {};
    this.queue = [];
    this.ignoreUpdates = true;
    this.denyOutstanding("cancelled");
    if (this.rpc && this.sessionId && this.running) {
      this.rpc.notify("session/cancel", { sessionId: this.sessionId });
    }
    if (this.running) this.completeTurn("cancelled");
    this.sessionId = null;
    this.sessionPath = null;
    this.history = createHistory();
    this.stream = createStreamState();
    this.allowRules.clear();
    this.asked.clear();
    this.toolKinds.clear();
    // A new conversation starts in the profile's mode; accept-edits is picked again per chat.
    this.selectedMode = this.acceptedMode = null;
    this.modePicks += 1;
    this.emitMode();
    // Sessions started in a terminal since the last scan join the history list here.
    await this.importSessions();
    host.respond("new_session", true, {}, undefined, id);
  }

  private async switchSession(command: PiCommand, host: AdapterHost): Promise<void> {
    this.ignoreUpdates = false;
    const sessionPath = command.sessionPath ?? "";
    const owner = sessionBackend(sessionPath);
    if (owner && owner !== this.id) {
      host.respond("switch_session", false, undefined, foreignSessionMessage(owner), command.id);
      return;
    }
    const sessionId = threadIdFor(this.sessionDir, sessionPath);
    if (!sessionId) {
      host.respond(
        "switch_session",
        false,
        undefined,
        `That conversation has no ${this.displayName} session to resume.`,
        command.id
      );
      return;
    }
    if (!this.loadSession) {
      host.respond("switch_session", false, undefined, this.profile.noResume, command.id);
      return;
    }
    this.cancelStart();
    this.queue = [];
    if (this.running && this.rpc && this.sessionId) {
      this.denyOutstanding("cancelled");
      this.rpc.notify("session/cancel", { sessionId: this.sessionId });
      this.completeTurn("cancelled");
    }
    const saved = sessionModeFor(this.sessionDir, sessionPath);
    const { selectedMode, acceptedMode } = this;
    this.selectedMode = this.acceptedMode = saved && this.profile.modes.includes(saved) ? saved : null;
    const change = ++this.modePicks;
    try {
      await this.openSession(sessionId);
    } catch (error) {
      Object.assign(this, { selectedMode, acceptedMode });
      // The old conversation stays: a pick still open there counts again.
      if (change === this.modePicks) this.modePicks -= 1;
      throw error;
    }
    this.allowRules.clear();
    this.asked.clear();
    this.toolKinds.clear();
    this.usage = {};
    this.sessionPath = sessionPath;
    this.emitMode();
    host.respond("switch_session", true, { cancelled: false }, undefined, command.id);
  }

  private async setModel(command: PiCommand, host: AdapterHost): Promise<void> {
    const previousModel = this.modelId;
    const previousTouched = this.modelTouched;
    this.modelTouched = true;
    this.modelId = command.modelId || this.modelId;
    try {
      if (this.sessionId && this.modelId) await this.pushModel(this.modelId);
    } catch (error) {
      this.modelId = previousModel;
      this.modelTouched = previousTouched;
      throw error;
    }
    this.remember();
    host.respond("set_model", true, {}, undefined, command.id);
  }

  private async setEffort(command: PiCommand, host: AdapterHost): Promise<void> {
    if (this.sessionId && !this.effortConfigId) {
      host.respond("set_thinking_level", false, undefined, "This model has no thinking level.", command.id);
      return;
    }
    const previousEffort = this.effort;
    const previousTouched = this.effortTouched;
    this.effortTouched = true;
    this.effort = command.level || this.effort;
    try {
      if (this.sessionId && this.effort) await this.pushEffort(this.effort);
    } catch (error) {
      this.effort = previousEffort;
      this.effortTouched = previousTouched;
      throw error;
    }
    host.respond("set_thinking_level", true, {}, undefined, command.id);
  }

  private async setMode(command: PiCommand, host: AdapterHost): Promise<void> {
    const modeId = command.modeId ?? "";
    if (!this.modeState()?.options.some((option) => option.id === modeId)) {
      host.respond("set_mode", false, undefined, `${this.displayName} cannot use that permission mode.`, command.id);
      return;
    }
    const { sessionId } = this;
    const pick = ++this.modePicks;
    this.selectedMode = modeId;
    try {
      if (sessionId) await this.forceMode();
    } catch (error) {
      // New Chat, another conversation or a later pick has set the mode since.
      if (pick === this.modePicks) {
        this.selectedMode = this.acceptedMode;
        // While another conversation loads, sessionPath still names the old one.
        if (!this.loadingId) this.remember();
      }
      throw error;
    }
    if (this.sessionId === sessionId && (!this.loadingId || this.loadingId === sessionId)) this.acceptedMode = modeId;
    this.remember();
    this.emitMode();
    host.respond("set_mode", true, { mode: this.modeState() }, undefined, command.id);
  }

  /** The picker state, or null when this profile has no user-selectable modes or the CLI listed none. */
  private modeState(): ModeState | null {
    const options = this.modeOptions
      .filter((option) => this.profile.modes.includes(option.id))
      .map((option) => (option.id === "default" && this.editsAsk ? { ...option, label: "Ask before edits" } : option));
    const id = this.selectedMode ?? this.profile.forceMode;
    if (options.length === 0 || !id) return null;
    return { id, options };
  }

  private emitMode(): void {
    const mode = this.modeState();
    if (mode) this.host?.emit({ type: "mode_changed", mode });
  }

  private remember(): void {
    if (!this.sessionPath || !this.sessionId) return;
    rememberSession(this.sessionDir, this.sessionPath, this.sessionId, this.modelId ?? undefined, this.selectedMode ?? undefined);
  }

  private async openSession(resumeId: string | null, turn?: number): Promise<void> {
    if (!this.rpc) throw new Error(this.profile.missing);
    if (resumeId) {
      if (!this.loadSession) throw new Error(this.profile.noResume);
      // A session that does not load leaves the conversation as it is.
      const { sessionId, instructionsPending, history, stream } = this;
      this.suppressLive = true;
      this.loadingId = resumeId;
      this.history = createHistory();
      this.stream = createStreamState();
      try {
        const result = await this.rpc.request(
          "session/load",
          {
            sessionId: resumeId,
            cwd: this.projectRoot(),
            mcpServers: [],
            ...this.sessionMeta(),
          },
          LOAD_TIMEOUT_MS
        );
        this.sessionId = resumeId;
        // A loaded session already holds the instructions; drop any left by boot's catalog session/new.
        this.instructionsPending = false;
        this.mergeCatalog(catalogFromAcp(result, this.profile));
        await this.waitForReplay();
        this.stripReplayedInstructions();
        this.suppressLive = false;
        if (this.profile.forceMode) await this.forceMode();
      } catch (error) {
        Object.assign(this, { sessionId, instructionsPending, history, stream });
        const signedOut = authFailure(this.profile, error);
        if (signedOut) throw new Error(signedOut);
        throw error;
      } finally {
        this.suppressLive = false;
        this.loadingId = null;
      }
      return;
    }
    let result: unknown;
    try {
      result = await this.rpc.request("session/new", {
        cwd: this.projectRoot(),
        mcpServers: [],
        ...this.sessionMeta(),
      });
    } catch (error) {
      const signedOut = authFailure(this.profile, error);
      if (signedOut) throw new Error(signedOut);
      throw error;
    }
    const created = asObject(result);
    const id = asString(created?.sessionId);
    if (!id) throw new Error(`${this.displayName} did not return a session id.`);
    if (turn !== undefined && turn !== this.turn) return;
    this.sessionId = id;
    this.instructionsPending = this.instructionsAsPrompt();
    this.mergeCatalog(catalogFromAcp(result, this.profile));
    if (this.profile.forceMode) await this.forceMode();
    if (turn !== undefined && turn !== this.turn) return;
    if (this.modelTouched && this.modelId) await this.pushModel(this.modelId);
    if (turn !== undefined && turn !== this.turn) return;
    if (this.effortTouched && this.effort) await this.pushEffort(this.effort);
  }

  /** agy replays history after the session/load response. Wait until it has been quiet for replayQuietMs. */
  private async waitForReplay(): Promise<void> {
    const quiet = this.profile.replayQuietMs;
    if (quiet <= 0) return;
    const deadline = Date.now() + REPLAY_WAIT_LIMIT_MS;
    this.lastReplayAt = Date.now();
    let wait = quiet;
    while (wait > 0 && Date.now() < deadline) {
      await new Promise((resolve) => setTimeout(resolve, wait));
      wait = this.lastReplayAt + quiet - Date.now();
    }
  }

  /** Switch to the profile's permission mode and check that the CLI reports it. */
  private async forceMode(): Promise<void> {
    const mode = this.selectedMode ?? this.profile.forceMode;
    if (!mode || !this.rpc || !this.sessionId) return;
    if (this.modeConfigId) {
      const result = await this.rpc.request("session/set_config_option", {
        sessionId: this.sessionId,
        configId: this.modeConfigId,
        value: mode,
      });
      this.mergeCatalog(catalogFromAcp(result, this.profile));
    } else if (this.currentMode && this.currentMode !== mode) {
      await this.rpc.request("session/set_mode", { sessionId: this.sessionId, modeId: mode });
      this.currentMode = mode;
    }
    if (this.currentMode === null) {
      throw new Error(`${this.displayName} did not report its permission mode, so Pitex did not send the prompt.`);
    }
    if (this.currentMode !== mode) {
      throw new Error(
        `${this.displayName} stayed in its "${this.currentMode}" mode instead of "${mode}", so Pitex did not send the prompt.`
      );
    }
  }

  /** An agy without systemPrompt.append gets the instructions ahead of a new session's first prompt. */
  private instructionsAsPrompt(): boolean {
    return !this.systemPromptAppend && !!this.developerInstructions;
  }

  /** session/load replays that first prompt with the instructions still in front; the transcript shows it as typed. */
  private stripReplayedInstructions(): void {
    if (!this.instructionsAsPrompt()) return;
    const first = this.history.messages.find((message) => message.role === "user");
    const block = Array.isArray(first?.content) ? asObject(first.content[0]) : null;
    const prefix = `${this.developerInstructions}\n\n`;
    if (typeof block?.text === "string" && block.text.startsWith(prefix)) block.text = block.text.slice(prefix.length);
  }

  private sessionMeta(): Json {
    if (!this.developerInstructions) return {};
    if (!this.systemPromptAppend) return {};
    return { _meta: { antigravity: { systemPrompt: { append: this.developerInstructions } } } };
  }

  private async pushModel(modelId: string): Promise<void> {
    if (!this.rpc || !this.sessionId || !this.modelConfigId) return;
    const result = await this.rpc.request("session/set_config_option", {
      sessionId: this.sessionId,
      configId: this.modelConfigId,
      value: modelId,
    });
    // The reply lists the new model's thought_level, or none (Orchestrator).
    this.mergeCatalog(catalogFromAcp(result, this.profile));
  }

  private async pushEffort(level: string): Promise<void> {
    if (!this.rpc || !this.sessionId || !this.effortConfigId) return;
    try {
      const result = await this.rpc.request("session/set_config_option", {
        sessionId: this.sessionId,
        configId: this.effortConfigId,
        value: level,
      });
      this.mergeCatalog(catalogFromAcp(result, this.profile));
    } catch (error) {
      if (isMethodNotFound(error)) return;
      throw error;
    }
  }

  /** Mirrors the CLI's sessions for this project; returns how many files it wrote. */
  private async importSessions(): Promise<number> {
    if (!this.profile.importSessions || !this.listSessions || !this.rpc) return 0;
    const rows: unknown[] = [];
    let cursor: string | null = null;
    try {
      do {
        const params: Json = { cwd: this.projectRoot() };
        if (cursor) params.cursor = cursor;
        const page = asObject(await this.rpc.request("session/list", params, LIST_TIMEOUT_MS));
        const sessions = Array.isArray(page?.sessions) ? page.sessions : [];
        rows.push(...sessions);
        cursor = asString(page?.nextCursor);
      } while (cursor && rows.length < SESSION_SCAN_LIMIT);
    } catch {
      // The history list is a convenience. A failed scan leaves it as it was.
      return 0;
    }
    try {
      return importListedSessions(this.sessionDir, this.profile.id, rows.slice(0, SESSION_SCAN_LIMIT), this.projectRoot()).length;
    } catch {
      // An unwritable session folder must not stop the chat.
      return 0;
    }
  }

  private mergeCatalog(catalog: AcpCatalog): void {
    if (catalog.modeConfigId) this.modeConfigId = catalog.modeConfigId;
    if (catalog.currentMode) this.currentMode = catalog.currentMode;
    if (catalog.modes.length > 0) this.modeOptions = catalog.modes;
    // Each config payload is the whole picture: the model list, and the
    // thought_level of the selected model or none at all.
    if (!catalog.modelConfigId) return;
    this.models = catalog.models;
    this.modelConfigId = catalog.modelConfigId;
    if (catalog.currentModelId && (!this.modelTouched || !this.models.some((model) => model.id === this.modelId))) {
      this.modelId = catalog.currentModelId;
    }
    this.efforts = catalog.efforts;
    this.effortConfigId = catalog.effortConfigId;
    if (!this.effortConfigId) this.effort = null;
    else if (!this.effortTouched || !this.effort || !this.efforts.includes(this.effort)) {
      this.effort = catalog.currentEffort ?? this.efforts[0] ?? null;
    }
  }

  /** The file the host reopens after a crash or restart: only when the CLI can load sessions (switch_session needs it). */
  private resumableFile(): Json {
    return this.sessionPath && this.loadSession ? { sessionFile: this.sessionPath } : {};
  }

  private stateData(): Json {
    const current = this.models.find((model) => model.id === this.modelId);
    return {
      model: this.modelId
        ? { id: this.modelId, provider: this.profile.id, name: current?.name ?? this.modelId }
        : null,
      thinkingLevel: this.effort,
      ...(this.modeState() ? { mode: this.modeState() } : {}),
      ...this.resumableFile(),
      // ACP has no steer: mid-turn text waits for the turn to end.
      capabilities: { steer: false, images: this.imagePrompts },
    };
  }

  private thinkingLevels(): string[] {
    return [...this.efforts];
  }

  private projectRoot(): string {
    return resolve(this.cwd);
  }

  private completeTurn(stopReason: string | null, errorMessage?: string, code?: ErrorCode): void {
    if (this.stopped || !this.running) return;
    this.running = false;
    this.suppressUserChunks = false;
    this.toolKinds.clear();
    this.clearDeferred();
    // A request the agent left open when its turn ended can no longer be answered.
    this.denyOutstanding("cancelled");
    finishHistoryTurn(this.history);
    const message = errorMessage ?? (stopReason === "refusal" ? `${this.displayName} refused the turn.` : undefined);
    for (const event of closeTurn(this.stream, stopReason, message, code)) {
      this.host?.emit(event);
    }
    this.drainQueue();
  }

  private drainQueue(): void {
    if (this.stopped || this.running || this.starting) return;
    const next = this.queue.shift();
    if (next === undefined) return;
    void this.startTurn(next.message, next.images).catch((error: unknown) => {
      this.queue = [];
      const text = error instanceof Error ? error.message : `${this.displayName} request failed.`;
      this.host?.emit({ type: "extension_error", error: text });
    });
  }

  /** Sent for a chat the user has left: New chat and History do not wait for the CLI to finish its turn. */
  private forAnotherChat(params: Json): boolean {
    const id = asString(params.sessionId);
    const open = this.loadingId ?? this.sessionId;
    return id !== null && open !== null && id !== open;
  }

  private onNotification(method: string, params: Json): void {
    if (this.ignoreUpdates) return;
    if (method !== "session/update") return;
    const update = asObject(params.update);
    if (!update) return;
    const kind = update.sessionUpdate;
    // The commands are the CLI's, whichever of its sessions names them.
    if (kind === "available_commands_update") this.noteCommands(update);
    if (this.forAnotherChat(params)) return;
    if (kind === "usage_update") this.noteUsage(update);
    if (kind === "config_option_update" || kind === "current_mode_update") {
      this.mergeCatalog(catalogFromAcp(update, this.profile));
    }
    if (this.suppressLive) this.lastReplayAt = Date.now();
    // A reply that arrives after its turn closed must not open a host turn that nothing ends.
    if (!this.running && !this.suppressLive) return;
    const skipUser = this.suppressUserChunks && kind === "user_message_chunk";
    if (!skipUser) recordSessionUpdate(this.history, update);
    if (this.running && !this.suppressLive) this.noteUnasked(update);
    if (this.running && this.profile.deferTurnOnRunningTools) {
      if (kind === "tool_call" || kind === "tool_call_update") this.trackTool(update);
      else if (kind === "agent_message_chunk") this.reply = "open";
      else if (kind === "agent_thought_chunk" && this.reply !== "open") this.reply = "idle";
      else if (kind === "usage_update" && this.reply === "open") this.reply = "settled";
      this.settleDeferred();
    }
    if (this.suppressLive || !this.host) return;
    for (const event of mapSessionUpdate(update, this.stream)) {
      this.host.emit(event);
    }
  }

  /**
   * A CLI that runs its own tools asks through session/request_permission. A command
   * or file edit that runs without one (outside accept-edits) means the CLI skipped
   * Pitex's approval; say so once and mark `default` as auto-applying edits again.
   */
  private noteUnasked(update: Json): void {
    const id = asString(update.toolCallId);
    if (!id) return;
    const explicitKind = asString(update.kind);
    if (explicitKind) this.toolKinds.set(id, explicitKind);
    const kind = explicitKind ?? this.toolKinds.get(id) ?? "";
    if (this.asked.has(id)) return;
    const status = asString(update.status);
    if (kind === "execute" && status === "completed") {
      if (this.unaskedCommandWarned) return;
      this.unaskedCommandWarned = true;
      this.host?.emit({
        type: "extension_error",
        error: `${this.displayName} ran a command without asking Pitex first. Check its own permission settings (for example an always-proceed setting).`,
      });
      return;
    }
    const isEdit = kind === "edit" || kind === "delete" || kind === "move";
    if (!isEdit) return;
    const activeMode = this.selectedMode ?? this.profile.forceMode;
    if (activeMode === "accept-edits") return;
    const autoApproved =
      asObject(asObject(asObject(update._meta)?.antigravity)?.autoReview)?.decision === "approved";
    if (status !== "completed" && !autoApproved) return;
    if (this.unaskedEditWarned) return;
    this.unaskedEditWarned = true;
    if (this.editsAsk) {
      this.editsAsk = false;
      this.emitMode();
    }
    this.host?.emit({
      type: "extension_error",
      error: `${this.displayName} edited a file without asking Pitex first. Update ${this.displayName} or set Tool Permission to request-review or strict in \`agy\` (/config).`,
    });
  }

  /** ACP `usage_update {used, size, cost}`: the context window and the session cost. */
  private noteUsage(update: Json): void {
    const used = typeof update.used === "number" ? update.used : update.totalTokens;
    const cost = asObject(update.cost);
    // Paseo reads the cost only when it is in USD.
    const usd = cost && (cost.currency === undefined || cost.currency === "USD") ? cost.amount : undefined;
    this.pushUsage({ contextUsed: used as number, contextMax: update.size as number, costUsd: usd as number });
  }

  /** The `session/prompt` result's `usage`: this turn's token counts. */
  private notePromptUsage(usage: Json | null): void {
    if (!usage) return;
    this.pushUsage({
      inputTokens: usage.inputTokens as number,
      cachedInputTokens: usage.cachedReadTokens as number,
      outputTokens: usage.outputTokens as number,
      thinkingTokens: usage.thoughtTokens as number,
    });
  }

  private pushUsage(patch: Usage): void {
    if (mergeUsage(this.usage, patch)) this.host?.emit(usageEvent(this.usage, this.stream.turnId));
  }

  private noteCommands(update: Json): void {
    const commands = Array.isArray(update.availableCommands) ? update.availableCommands : [];
    this.commands = commands
      .map((command) => {
        const row = asObject(command);
        const name = asString(row?.name);
        if (!name) return null;
        return { name, description: asString(row?.description) ?? "", source: this.profile.id };
      })
      .filter((command): command is { name: string; description: string; source: string } => command !== null);
  }

  private onServerRequest(method: string, id: string | number, params: Json): void {
    // Pitex advertises no client fs or terminal methods; any such request is refused.
    if (method === "session/request_permission") {
      this.askPermission(id, params);
      return;
    }
    this.rpc?.fail(id, `Pitex cannot answer this ${this.displayName} request.`);
    this.host?.emit({
      type: "extension_error",
      error: `Skipped an unsupported ${this.displayName} request (${method}).`,
    });
  }

  private askPermission(id: string | number, params: Json): void {
    // Sent before Stop reached the CLI, or for the chat before: no turn is left to show the card in.
    if (!this.running || this.forAnotherChat(params)) {
      this.rpc?.respond(id, cancelledPermission());
      return;
    }
    const toolCallId = asString(asObject(params.toolCall)?.toolCallId);
    if (toolCallId) this.asked.add(toolCallId);
    const options = permissionOptions(params);
    const key = approvalKey(params);
    if (key && this.allowRules.has(key)) {
      this.rpc?.respond(id, permissionResult("approve", options));
      return;
    }
    const event = {
      type: "approval_request",
      ...approvalFromPermission(id, params, this.displayName),
      actions: permissionActions(options, key !== ""),
    };
    const error = approvalProblem(event);
    if (error) {
      this.rpc?.respond(id, permissionResult("deny", options));
      this.host?.emit({ type: "extension_error", error });
      return;
    }
    this.pending.set(String(id), { rpcId: id, options, key });
    this.host?.emit(event);
  }

  /** Settles every open request without the user; the host drops those cards on approval_resolved. */
  private denyOutstanding(reason: "cancelled" | "deny"): void {
    const outstanding = [...this.pending.values()];
    this.dropPending(reason === "cancelled" ? "cancelled" : "denied");
    if (!this.rpc) return;
    for (const pending of outstanding) {
      this.rpc.respond(
        pending.rpcId,
        reason === "cancelled" ? cancelledPermission() : permissionResult("deny", pending.options)
      );
    }
  }

  private dropPending(outcome: "cancelled" | "denied" = "cancelled"): void {
    const ids = [...this.pending.keys()];
    this.pending.clear();
    for (const id of ids) this.host?.emit({ type: "approval_resolved", id, outcome });
  }

  private resolveApproval(command: PiCommand): void {
    const id = command.id ?? "";
    const pending = this.pending.get(id);
    if (!pending || !this.rpc) return;
    this.pending.delete(id);
    // No allow_always on offer (agy): allow once now, and let this session repeat the answer.
    const offersAlways = pending.options.some((option) => option.kind === "allow_always");
    const always = command.actionId ? command.actionId === "always_allow" : command.decision === "always_allow";
    if (always && !offersAlways && pending.key) this.allowRules.add(pending.key);
    this.rpc.respond(pending.rpcId, permissionResultForAction(command.actionId, command.decision, pending.options));
  }
}

async function settledWithin(work: Promise<void>, limitMs: number): Promise<boolean> {
  let timer: NodeJS.Timeout | undefined;
  const timeout = new Promise<boolean>((resolve) => {
    timer = setTimeout(() => resolve(false), limitMs);
  });
  try {
    return await Promise.race([work.then(() => true), timeout]);
  } finally {
    clearTimeout(timer);
  }
}

function joinSession(sessionDir: string, name: string): string {
  return sessionDir.endsWith("/") ? sessionDir + name : `${sessionDir}/${name}`;
}
