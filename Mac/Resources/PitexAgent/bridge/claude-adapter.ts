// Claude Code adapter. Drives the user's installed `claude` CLI through
// @anthropic-ai/claude-agent-sdk `query()` (`pathToClaudeCodeExecutable`).
// Login stays inside that CLI (`claude auth login` / `claude auth status`).
// This adapter never reads credential files and never sets an API key.
// Host variables that would replace that login — API keys, OAuth tokens,
// provider switches, and ANTHROPIC_*BASE_URL overrides — are removed from
// the environment passed to `claude` and to query(). Everything else is kept.
// https://code.claude.com/docs/en/env-vars
//
// SDK 0.3.312: permissionMode is always passed (an omitted mode can start
// in "auto"). It is "default" unless the user picked acceptEdits or plan for
// this conversation (CLAUDE_MODES); bypassPermissions is never offered.
//
// Chat sessions load what Claude Code loads for the user: settingSources
// ["user"] brings the user's CLAUDE.md, settings, MCP servers and skills.
// The opened folder's CLAUDE.md and .claude/CLAUDE.md come in through add-dir
// of the cwd with CLAUDE_CODE_ADDITIONAL_DIRECTORIES_CLAUDE_MD=1. That loader
// skips the folder's CLAUDE.local.md and every parent folder's memory files
// (measured on CLI 2.1.332), so ancestorMemory() appends them as Claude Code
// would. Parents are not added as add-dirs, because an add-dir also widens the
// folders Claude's tools may touch. A CLI before 2.1.118 has no
// --managed-settings: it runs isolated and the chat says to update it. Project and local settings
// stay unloaded: a repo's .claude/settings.json can set env (an API base URL
// that would receive the user's login token), hooks and helper commands.
// managedSettings makes only managed allow rules and hooks count, so no user
// or plugin allow rule or settings hook can approve a tool past canUseTool;
// pitex's own SDK hook (shellHook) still runs. Pitex's bundled LaTeX skills
// load as a local plugin (the PitexAgent folder) with no MCP discovery. No
// skills or allowedTools are passed, so the Skill tool still asks.
// The catalog probe only lists models and keeps the SDK's isolation mode
// (settingSources [], strict empty MCP config), so it starts no MCP server.
// interrupt() and the session AbortController require streaming input.
// Resume passes the session id to options.resume.
//
// Checked against https://code.claude.com/docs/en/agent-sdk/typescript
// and https://code.claude.com/docs/en/cli-reference (`claude auth status`).
//
// Claude Code auto-approves a built-in set of strictly read-only Bash
// commands before it calls canUseTool, in every permission mode. That set
// includes echo, ls, cat, pwd, head, tail, grep, find, wc, which, diff,
// stat, du, cd, and read-only git. Pitex shows no approval row for those
// commands, because the CLI never asks. A mutating command such as touch,
// and a file write, still reach canUseTool and wait on the approval card.
// https://code.claude.com/docs/en/permissions
// https://code.claude.com/docs/en/agent-sdk/user-input

import { spawn } from "node:child_process";
import { randomUUID } from "node:crypto";
import { accessSync, closeSync, existsSync, constants as fsConstants, fstatSync, lstatSync, openSync, readFileSync, readlinkSync, readSync, realpathSync, writeFileSync } from "node:fs";
import { homedir } from "node:os";
import { basename, delimiter, dirname, isAbsolute, join, relative, resolve, sep, win32 } from "node:path";
import { fileURLToPath } from "node:url";

import { promptImages, RECONNECTING_COMMANDS, SessionGate, statsFromUsage, type AdapterHost, type AdapterStartOptions, type CliAdapter, type ModeState, type PiCommand, type PiImage } from "./adapter.ts";
import {
  allowKey,
  cancelOpenTools,
  CLAUDE_MODES,
  claudeAnswers,
  claudeApprovalEvent,
  claudeSessionRows,
  claudePromptCount,
  claudeTurnCut,
  createClaudeStreamState,
  keepTurnsOf,
  mapClaudeMessage,
  messagesFromState,
  modelIdOfInit,
  modelsFromSdk,
  isClaudeMode,
  parseClaudeAuthStatus,
  permissionForDecision,
  replayClaudeMessages,
  reportedPermissionMode,
  sessionIdOf,
  SHELL_TOOLS,
  statsFromResult,
  visibleClaudeModels,
  type ClaudeStreamState,
  type Json,
  type ListedClaudeModel,
  type SdkModelInfo,
} from "./claude-map.ts";
import {
  appendUserMessage,
  foreignSessionMessage,
  importListedSessions,
  rememberSession,
  SESSION_SCAN_LIMIT,
  sessionBackend,
  sessionModeFor,
  sessionResumeAtFor,
  sessionTodosFor,
  threadIdFor,
  userMessage,
  writeSessionPrelude,
} from "./session-index.ts";
import { withoutTodoTools } from "./todos.ts";
import { approvalProblem, bounded, sanitizeOutbound } from "./tool-detail.ts";

export const CLAUDE_MISSING =
  "Claude Code was not found. Install the official Claude Code CLI, then run `claude auth login`.";
export const CLAUDE_SIGNED_OUT =
  "Claude Code is not logged in. Run `claude auth login` in a terminal, then try again.";
const CLAUDE_START_FAILED =
  "Claude Code exited while starting. Send the message again to try again.";

const SDK_URL = new URL("./vendor/claude-agent-sdk/sdk.mjs", import.meta.url);
/** The PitexAgent folder (bridge/ and skills/): a Claude Code plugin whose skills are pitex's bundled ones. */
const PITEX_AGENT_ROOT = dirname(dirname(fileURLToPath(import.meta.url)));

/** The first CLI with --managed-settings (2.1.117 lacks it; checked in both npm builds' binaries). */
export const CLAUDE_MANAGED_SETTINGS_VERSION = [2, 1, 118] as const;
export const CLAUDE_TOO_OLD =
  "This Claude Code is older than 2.1.118, so Pitex runs it without your CLAUDE.md, MCP servers and skills to keep its approval cards in charge. Please update Claude Code (`claude update`) to load them.";

/** True when `claude --version` output names CLAUDE_MANAGED_SETTINGS_VERSION or later. */
export function claudeLoadsUserConfig(versionText: string | null): boolean {
  const match = /(\d+)\.(\d+)\.(\d+)/.exec(versionText ?? "");
  if (!match) return false;
  const found = match.slice(1, 4).map(Number);
  for (let i = 0; i < 3; i += 1) {
    if (found[i] !== CLAUDE_MANAGED_SETTINGS_VERSION[i]) return found[i] > CLAUDE_MANAGED_SETTINGS_VERSION[i];
  }
  return true;
}

/**
 * The memory files Claude Code reads from the opened folder's parents and its CLAUDE.local.md,
 * which the add-dir loader skips; pitex appends them because loading the project and local
 * setting sources would also load a repo's settings env (an API base URL that receives the
 * login token). Farthest folder first, `@path` imports (not in code) after each file, depth 5.
 * An import is read only when it resolves (symlinks too) inside the folder of the memory file
 * that started it, and only a regular file, at most 256 KB: a repo's CLAUDE.md cannot pull
 * ~/.ssh or a credentials file into the prompt, nor hang the bridge on a device or FIFO.
 */
export function ancestorMemory(cwd: string, home: string): string {
  const userMemory = resolve(home, ".claude", "CLAUDE.md");
  const seen = new Set<string>([resolve(cwd, "CLAUDE.md"), resolve(cwd, ".claude", "CLAUDE.md"), userMemory]);
  const parts: string[] = [];
  const add = (path: string, depth: number, root: string) => {
    const full = resolve(path);
    if (seen.has(full) || depth > 5) return;
    let text: string;
    try {
      const inside = relative(realpathSync(root), realpathSync(full));
      if (inside.startsWith("..") || isAbsolute(inside)) return;
      text = readRegularFile(full, 256 * 1024);
    } catch {
      return;
    }
    seen.add(full);
    const kind = basename(full) === "CLAUDE.local.md" ? "user's private project instructions, not checked in" : "project instructions, checked into the codebase";
    parts.push(`Contents of ${full} (${kind}):\n\n${text.trim()}`);
    const prose = text.replace(/```[\s\S]*?(```|$)/g, "").replace(/`[^`\n]*`/g, "");
    for (const [, target] of prose.matchAll(/(?:^|\s)@([^\s]+)/g)) {
      const expanded = target.startsWith("~/") ? join(home, target.slice(2)) : target;
      add(isAbsolute(expanded) ? expanded : join(dirname(full), expanded), depth + 1, root);
    }
  };
  const folders: string[] = [];
  for (let dir = resolve(cwd); dirname(dir) !== dir; dir = dirname(dir)) folders.unshift(dir);
  for (const dir of folders) {
    for (const name of ["CLAUDE.md", join(".claude", "CLAUDE.md"), "CLAUDE.local.md"]) add(join(dir, name), 0, dir);
  }
  return parts.join("\n\n");
}

/** Up to `limit` bytes of a regular file; throws for anything else (a FIFO or device never blocks the bridge). */
function readRegularFile(path: string, limit: number): string {
  const fd = openSync(path, fsConstants.O_RDONLY | (fsConstants.O_NONBLOCK ?? 0));
  try {
    if (!fstatSync(fd).isFile()) throw new Error("not a regular file");
    const buffer = Buffer.alloc(limit);
    return buffer.toString("utf8", 0, readSync(fd, buffer, 0, limit, 0));
  } finally {
    closeSync(fd);
  }
}

export interface ClaudeQueryOptions {
  cwd: string;
  pathToClaudeCodeExecutable: string;
  permissionMode: string;
  includePartialMessages: boolean;
  settingSources: [] | ["user"];
  canUseTool: (
    toolName: string,
    input: Record<string, unknown>,
    options: CanUseToolOptions
  ) => Promise<Json>;
  abortController?: AbortController;
  model?: string;
  effort?: string;
  systemPrompt: { type: "preset"; preset: "claude_code"; append?: string };
  resume?: string;
  stderr: (data: string) => void;
  /** Catalog probe only: no MCP server starts. Chat omits both so the CLI loads the user's servers. */
  strictMcpConfig?: true;
  mcpServers?: Record<string, never>;
  managedSettings?: { allowManagedPermissionRulesOnly: true; allowManagedHooksOnly: true };
  /** The cwd, so Claude Code loads its CLAUDE.md and .claude/CLAUDE.md, not CLAUDE.local.md or parents' (with CLAUDE_CODE_ADDITIONAL_DIRECTORIES_CLAUDE_MD). */
  additionalDirectories?: string[];
  plugins?: { type: "local"; path: string; skipMcpDiscovery: true }[];
  persistSession: boolean;
  env: Record<string, string>;
  hooks: { PreToolUse: { matcher: string; hooks: (() => Promise<Json>)[] }[] };
  /** Snapshots the files Claude's Edit/Write tools change (backups go under Claude's config dir), so rewind can restore them. */
  enableFileCheckpointing: boolean;
  /** A rewound conversation: resume with the history up to this message. */
  resumeSessionAt?: string;
}

export interface CanUseToolOptions {
  signal: AbortSignal;
  suggestions?: unknown;
  toolUseID?: string;
  requestId?: string;
  title?: string;
  displayName?: string;
  description?: string;
  decisionReason?: string;
  suppressAlwaysAllowRule?: boolean;
}

export interface ClaudeQueryHandle extends AsyncIterable<unknown> {
  interrupt(): Promise<unknown>;
  setModel?(model?: string): Promise<void>;
  setPermissionMode?(mode: string): Promise<void>;
  applyFlagSettings?(settings: Record<string, unknown>): Promise<void>;
  supportedModels(): Promise<SdkModelInfo[]>;
  /** The slash commands this CLI offers: built-in ones, the user's, and the bundled skills. */
  supportedCommands?(): Promise<SdkSlashCommand[]>;
  /** Restores the checkpointed files to their state at that user message (`dryRun` only lists them). */
  rewindFiles?(userMessageId: string, options?: { dryRun?: boolean }): Promise<unknown>;
  close(): void;
}

/** The CLI's rewind_files reply. */
interface RewindFilesResult {
  canRewind?: boolean;
  error?: string;
  filesChanged?: string[];
}

export interface SdkSlashCommand {
  name: string;
  description?: string;
  argumentHint?: string;
}

/** Claude Code expands a slash command only from the last content block, so images go first. */
export function claudeUserContent(text: string, images: PiImage[]): string | Json[] {
  if (images.length === 0) return text;
  return [
    ...images.map((image) => ({
      type: "image",
      source: { type: "base64", media_type: image.mimeType, data: image.data },
    })),
    { type: "text", text },
  ];
}

/** Commands that only drive the terminal UI or fight the panel's own model and effort pickers. */
const HIDDEN_COMMANDS = new Set(["color", "config", "doctor", "effort", "fast", "focus", "heapdump", "model", "output-style"]);

/** `get_commands` rows from `supportedCommands()`, without internal, removed and terminal-only rows. */
export function claudeCommands(listed: SdkSlashCommand[]): Json[] {
  return listed
    .filter((command) => typeof command?.name === "string" && command.name.length > 0)
    .filter((command) => {
      const name = command.name.replace(/^\//, "");
      return !name.startsWith("__") && !HIDDEN_COMMANDS.has(name) && !command.description?.startsWith("(removed)");
    })
    .map((command) => ({
      name: command.name.replace(/^\//, ""),
      ...(command.description ? { description: command.description } : {}),
      ...(command.argumentHint ? { argumentHint: command.argumentHint } : {}),
      source: "claude",
    }));
}

const COMMANDS_TTL_MS = 10 * 60 * 1000;

export type ClaudeQueryFn = (args: {
  prompt: AsyncIterable<Json>;
  options: ClaudeQueryOptions;
}) => ClaudeQueryHandle;

/** The SDK's session functions Pitex uses; they honour CLAUDE_CONFIG_DIR themselves. */
export interface ClaudeSessionApi {
  listSessions(options: { dir: string; limit: number; includeWorktrees: boolean }): Promise<unknown[]>;
  getSessionMessages(sessionId: string, options: { dir: string }): Promise<unknown[]>;
  /** Copies the conversation up to `upToMessageId` into a new session; the original is left as it was. */
  forkSession?(sessionId: string, options: { dir: string; upToMessageId?: string }): Promise<{ sessionId: string }>;
}

export interface ClaudeAdapterDeps {
  query?: ClaudeQueryFn;
  sessions?: ClaudeSessionApi;
  authStatus?: (
    binary: string,
    cwd: string,
    env: NodeJS.ProcessEnv
  ) => Promise<{ stdout: string; code: number | null }>;
  /** `claude --version` output, or null when it cannot be read. */
  version?: (binary: string, cwd: string, env: NodeJS.ProcessEnv) => Promise<string | null>;
}

interface PendingApproval {
  /** The host's approval_response, or null when the bridge settles it (abort, new chat, switch). */
  finish: (command: PiCommand | null) => void;
}

/**
 * Credentials and endpoint overrides that make Claude Code bill an API key
 * or a cloud provider instead of the account from `claude auth login`.
 * Model names and the rest of the host environment stay.
 */
const CLAUDE_BILLING_ENV = new Set([
  "ANTHROPIC_API_KEY",
  "ANTHROPIC_AUTH_TOKEN",
  "ANTHROPIC_AWS_API_KEY",
  "ANTHROPIC_AWS_WORKSPACE_ID",
  "ANTHROPIC_CUSTOM_HEADERS",
  "ANTHROPIC_FEDERATION_RULE_ID",
  "ANTHROPIC_FOUNDRY_API_KEY",
  "ANTHROPIC_FOUNDRY_AUTH_TOKEN",
  "ANTHROPIC_FOUNDRY_RESOURCE",
  "ANTHROPIC_GOOGLE_CLOUD_WORKSPACE_ID",
  "ANTHROPIC_ORGANIZATION_ID",
  "ANTHROPIC_VERTEX_PROJECT_ID",
  "ANTHROPIC_WORKSPACE_ID",
  "AWS_BEARER_TOKEN_BEDROCK",
  "CLAUDE_BRIDGE_BASE_URL",
  "CLAUDE_BRIDGE_OAUTH_TOKEN",
  "CLAUDE_CODE_API_BASE_URL",
  "CLAUDE_CODE_API_KEY_FILE_DESCRIPTOR",
  "CLAUDE_CODE_HFI_BEARER_TOKEN",
  "CLAUDE_CODE_OAUTH_REFRESH_TOKEN",
  "CLAUDE_CODE_OAUTH_TOKEN",
  "CLAUDE_CODE_OAUTH_TOKEN_FILE_DESCRIPTOR",
  "CLAUDE_CODE_SESSIONS_OAUTH_TOKEN",
  "CLAUDE_CODE_USE_ANTHROPIC_AWS",
  "CLAUDE_CODE_USE_ANTHROPIC_GOOGLE_CLOUD",
  "CLAUDE_CODE_USE_BEDROCK",
  "CLAUDE_CODE_USE_FOUNDRY",
  "CLAUDE_CODE_USE_MANTLE",
  "CLAUDE_CODE_USE_VERTEX",
]);

/** `ANTHROPIC_BASE_URL` and the same override on Bedrock, Vertex, Foundry, and AWS. */
function isClaudeBillingOverride(name: string): boolean {
  if (CLAUDE_BILLING_ENV.has(name)) return true;
  return /^ANTHROPIC_(?:[A-Z0-9]+_)*BASE_URL$/.test(name);
}

/** Copy of the host environment with CLI-login overrides removed. */
export function claudeChildEnv(env: NodeJS.ProcessEnv): Record<string, string> {
  const out: Record<string, string> = {};
  for (const [key, value] of Object.entries(env)) {
    if (typeof value !== "string" || isClaudeBillingOverride(key)) continue;
    out[key] = value;
  }
  // Claude Code 2.1.331 turns its todo tools (TaskCreate/TaskUpdate/TaskList) off for SDK
  // sessions but on in the terminal; Pitex shows them as the checklist, so opt in.
  out.CLAUDE_CODE_ENABLE_TODO_TOOLS ??= "1";
  return out;
}

export function findClaude(env: NodeJS.ProcessEnv, platform = process.platform): string | null {
  const explicit = env.CLAUDE_PATH;
  if (explicit && isExecutable(explicit)) return explicit;
  const directories = (env.PATH ?? "").split(delimiter).filter(Boolean);
  const home = env.HOME || homedir();
  directories.push(join(home, ".local", "bin"), "/usr/local/bin", "/opt/homebrew/bin");
  const names = platform === "win32" ? ["claude.exe", "claude.cmd", "claude"] : ["claude"];
  for (const directory of directories) {
    for (const name of names) {
      const candidate = join(directory, name);
      if (isExecutable(candidate)) return candidate;
    }
  }
  return null;
}

/**
 * Windows: Node refuses to spawn a `.cmd` / `.bat` file without a shell
 * (EINVAL, CVE-2024-27980), and the SDK passes JSON arguments a cmd.exe line
 * cannot carry. An npm install leaves only such a shim, so follow it to the
 * file it starts: the last `"%dp0%\…"` path in it (npm's cmd-shim format).
 * Yarn's global shim starts a second one, so follow that too.
 * Elsewhere, and for any other file, the binary is returned as it is.
 */
export function resolveClaudeShim(
  binary: string,
  platform = process.platform,
  read: (path: string) => string = (path) => readFileSync(path, "utf8")
): string {
  if (platform !== "win32") return binary;
  let path = binary;
  for (let hops = 0; hops < 5; hops += 1) {
    if (!/\.(cmd|bat)$/i.test(path)) return path;
    let text = "";
    try {
      text = read(path);
    } catch {
      // Reported below like a shim without a target.
    }
    const targets = [...text.matchAll(/"%~?dp0%?\\([^"%]+)"/gi)].map((match) => match[1]);
    const target = targets.at(-1);
    if (!target || /^node\.exe$/i.test(target)) break;
    path = win32.join(win32.dirname(path), target);
  }
  throw new Error(`Claude Code at ${binary} is a launcher Pitex cannot follow. Set CLAUDE_PATH to its claude.exe or cli.js.`);
}

/** A JavaScript entry (a followed npm shim) runs with this process's runtime, as the SDK runs it with node or bun. */
export function claudeLaunch(binary: string, args: string[]): { command: string; args: string[] } {
  return /\.m?js$/i.test(binary) ? { command: process.execPath, args: [binary, ...args] } : { command: binary, args };
}

export function defaultAuthStatus(
  binary: string,
  cwd: string,
  env: NodeJS.ProcessEnv
): Promise<{ stdout: string; code: number | null }> {
  return new Promise((resolve, reject) => {
    const launch = claudeLaunch(binary, ["auth", "status"]);
    const child = spawn(launch.command, launch.args, {
      cwd,
      env,
      stdio: ["ignore", "pipe", "pipe"],
      windowsHide: true,
    });
    let stdout = "";
    let settled = false;
    const finish = (fn: () => void) => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      fn();
    };
    const timer = setTimeout(() => {
      child.kill();
      finish(() => reject(new Error(CLAUDE_SIGNED_OUT)));
    }, 15000);
    child.stdout.setEncoding("utf8");
    child.stdout.on("data", (chunk: string) => {
      if (stdout.length < 8192) stdout += chunk.slice(0, 8192 - stdout.length);
    });
    child.stderr.on("data", () => {
      // Status diagnostics stay off the pi stream.
    });
    child.once("error", (error) => finish(() => reject(error)));
    child.once("exit", (code) => finish(() => resolve({ stdout, code })));
  });
}

async function defaultVersion(binary: string, cwd: string, env: NodeJS.ProcessEnv): Promise<string | null> {
  return new Promise((resolve) => {
    const launch = claudeLaunch(binary, ["--version"]);
    const child = spawn(launch.command, launch.args, { cwd, env, stdio: ["ignore", "pipe", "ignore"], windowsHide: true });
    let stdout = "";
    const timer = setTimeout(() => child.kill(), 15000);
    child.stdout.setEncoding("utf8");
    child.stdout.on("data", (chunk: string) => {
      if (stdout.length < 256) stdout += chunk;
    });
    child.once("error", () => {
      clearTimeout(timer);
      resolve(null);
    });
    child.once("exit", (code) => {
      clearTimeout(timer);
      resolve(code === 0 ? stdout : null);
    });
  });
}

async function defaultQuery(): Promise<ClaudeQueryFn> {
  const sdk = (await import(SDK_URL.href)) as { query: ClaudeQueryFn };
  return (args) => sdk.query(args);
}

async function defaultSessions(): Promise<ClaudeSessionApi> {
  return (await import(SDK_URL.href)) as ClaudeSessionApi;
}

export function readPiMessages(sessionPath: string): Json[] {
  let text = "";
  try {
    text = readFileSync(sessionPath, "utf8");
  } catch {
    return [];
  }
  const messages: Json[] = [];
  for (const line of text.split("\n")) {
    if (!line.trim()) continue;
    try {
      const row = JSON.parse(line) as Json;
      if (row.type === "message" && row.message && typeof row.message === "object") {
        messages.push(row.message as Json);
      }
    } catch {
      // A torn last line is ignored; the messages ahead of it still load.
    }
  }
  return messages;
}

class PromptPump implements AsyncIterator<Json> {
  private queue: Json[] = [];
  private waiter: ((result: IteratorResult<Json>) => void) | null = null;
  private closed = false;

  push(text: string, images: PiImage[] = []): void {
    const message: Json = {
      type: "user",
      message: { role: "user", content: claudeUserContent(text, images) },
      parent_tool_use_id: null,
    };
    if (this.waiter) {
      const waiter = this.waiter;
      this.waiter = null;
      waiter({ value: message, done: false });
      return;
    }
    this.queue.push(message);
  }

  close(): void {
    if (this.closed) return;
    this.closed = true;
    const waiter = this.waiter;
    this.waiter = null;
    waiter?.({ value: undefined as unknown as Json, done: true });
  }

  messages(): AsyncIterable<Json> {
    return { [Symbol.asyncIterator]: () => this };
  }

  next(): Promise<IteratorResult<Json>> {
    const queued = this.queue.shift();
    if (queued) return Promise.resolve({ value: queued, done: false });
    if (this.closed) return Promise.resolve({ value: undefined as unknown as Json, done: true });
    return new Promise((resolve) => {
      this.waiter = resolve;
    });
  }
}

export class ClaudeAdapter implements CliAdapter {
  readonly id = "claude";
  readonly displayName = "Claude Code";
  unavailableReason: string | null = null;

  private cwd = process.cwd();
  private sessionDir = "";
  private developerInstructions = "";
  private childEnv: Record<string, string> = {};
  private binary: string | null = null;
  private host: AdapterHost | null = null;
  private query: ClaudeQueryHandle | null = null;
  private pump: PromptPump | null = null;
  private abortController: AbortController | null = null;
  private generation = 0;
  /** Incremented whenever the active conversation changes so a prompt awaiting openQuery cannot land in another chat. */
  private sessionEpoch = 0;
  private queryOpening: Promise<void> | null = null;
  private stream: ClaudeStreamState = createClaudeStreamState();
  private sessionPath: string | null = null;
  private sessionId: string | null = null;
  private persistedTranscript = 0;
  private modelId: string | null = null;
  private modelPinned = false;
  private effort: string | null = null;
  /** Permission mode of this conversation (CLAUDE_MODES). A new conversation starts in default. */
  private mode = "default";
  /** The mode the running CLI took last: a refused pick goes back to it. */
  private acceptedMode = "default";
  private modePicks = 0;
  private models: ListedClaudeModel[] = [];
  private allowKeys = new Set<string>();
  private pending = new Map<string, PendingApproval>();
  /** `auth_status` can arrive before the host's first command. */
  private signedOutPending = false;
  /** False below CLAUDE_MANAGED_SETTINGS_VERSION: the chat then runs isolated like the catalog probe. */
  private loadsUserConfig = false;
  private tooOldPending = false;
  private home = "";
  private running = false;
  /** A model-list probe must not write a Claude session for the project. */
  private catalogProbe = false;
  private stats: Json = { tokens: { total: 0 }, cost: 0, contextUsage: {} };
  /** A rewound conversation resumes at this message until the next prompt branches from it. */
  private resumeAt: string | null = null;
  private rememberedRecord: string | null = null;
  private readonly sessionGate = new SessionGate();
  private startOptions: AdapterStartOptions | null = null;
  private readonly deps: ClaudeAdapterDeps;

  constructor(deps: ClaudeAdapterDeps = {}) {
    this.deps = deps;
  }

  async start(options: AdapterStartOptions): Promise<void> {
    this.sessionEpoch += 1;
    this.startOptions = options;
    this.catalogProbe = options.env.PITEX_CATALOG_PROBE === "1";
    this.cwd = options.cwd;
    this.sessionDir = options.sessionDir;
    this.developerInstructions = options.developerInstructions ?? "";
    this.childEnv = claudeChildEnv(options.env);
    try {
      const found = findClaude(options.env);
      if (!found) throw new Error(CLAUDE_MISSING);
      this.binary = resolveClaudeShim(found);
      const status = await (this.deps.authStatus ?? defaultAuthStatus)(this.binary, this.cwd, this.childEnv);
      if (!parseClaudeAuthStatus(status.stdout, status.code)) throw new Error(CLAUDE_SIGNED_OUT);
      if (!this.catalogProbe) {
        this.home = options.env.HOME ?? options.env.USERPROFILE ?? homedir();
        const version = await (this.deps.version ?? defaultVersion)(this.binary, this.cwd, this.childEnv);
        this.loadsUserConfig = claudeLoadsUserConfig(version);
        this.tooOldPending = !this.loadsUserConfig;
      }
      await this.openQuery(null);
      this.unavailableReason = null;
      await this.importSessions();
    } catch (error) {
      await this.stop();
      this.unavailableReason = error instanceof Error ? error.message : CLAUDE_MISSING;
    }
  }

  handleCommand(command: PiCommand, host: AdapterHost): Promise<void> {
    return this.sessionGate.track(command.type, () => this.runCommand(command, host));
  }

  private async runCommand(command: PiCommand, host: AdapterHost): Promise<void> {
    this.host = host;
    this.deliverSignedOut();
    if ((this.unavailableReason || this.sessionGate.connecting) && RECONNECTING_COMMANDS.has(command.type)) await this.sessionGate.reconnect(() => this.restart(), host);
    if (this.unavailableReason && command.type !== "abort") {
      host.respond(command.type, false, undefined, this.unavailableReason, command.id);
      return;
    }
    try {
      switch (command.type) {
        case "prompt":
        case "steer":
          await this.prompt(command, host);
          return;
        case "abort":
          await this.abort(host, command.id);
          return;
        case "new_session":
          await this.sessionGate.run(() => this.newSession(host, command.id));
          return;
        case "switch_session":
          await this.sessionGate.run(() => this.switchSession(command, host));
          return;
        case "get_messages":
          host.respond("get_messages", true, this.messagesData(), undefined, command.id);
          return;
        case "get_state":
          host.respond("get_state", true, this.stateData(), undefined, command.id);
          return;
        case "get_available_models":
          host.respond(
            "get_available_models",
            true,
            { models: visibleClaudeModels(this.models) },
            undefined,
            command.id
          );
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
          host.respond(
            "get_session_stats",
            true,
            { ...this.stats, contextUsage: statsFromUsage(this.stream.usage).contextUsage },
            undefined,
            command.id
          );
          return;
        case "get_commands":
          host.respond("get_commands", true, { commands: await this.commands() }, undefined, command.id);
          return;
        case "refresh_sessions":
          // Sessions started in a terminal while Pitex runs, before the history list opens.
          host.respond("refresh_sessions", true, { imported: await this.importSessions() }, undefined, command.id);
          return;
        case "approval_response":
          this.resolveApproval(command);
          host.respond("approval_response", true, {}, undefined, command.id);
          return;
        case "fork_session":
          await this.sessionGate.run(() => this.fork(command, host));
          return;
        case "rewind":
          if (command.dryRun === true) {
            await this.rewind(command, host);
          } else {
            await this.sessionGate.run(() => this.rewind(command, host));
          }
          return;
        default:
          host.respond(command.type, false, undefined, `Unsupported command: ${command.type}`, command.id);
      }
    } catch (error) {
      const message = error instanceof Error ? error.message : "Claude Code request failed.";
      host.respond(command.type, false, undefined, publicClaudeError(message), command.id);
    }
  }

  /** The user may have signed in or installed Claude Code since it could not start; true when it runs now. */
  private async restart(): Promise<boolean> {
    if (!this.startOptions) return false;
    await this.start(this.startOptions);
    if (this.unavailableReason) return false;
    this.emitMode();
    return true;
  }

  async stop(): Promise<void> {
    this.sessionEpoch += 1;
    this.closeActiveQuery();
    this.running = false;
  }

  private async openQuery(resumeId: string | null): Promise<void> {
    this.closeActiveQuery();
    if (!this.binary) throw new Error(CLAUDE_MISSING);
    const generation = this.generation;
    const controller = new AbortController();
    this.abortController = controller;
    const pump = new PromptPump();
    this.pump = pump;
    const queryFn = this.deps.query ?? (await defaultQuery());
    if (generation !== this.generation) return;
    const query = queryFn({
      prompt: pump.messages(),
      options: this.buildOptions(this.binary, resumeId, controller),
    });
    this.query = query;
    this.acceptedMode = this.mode;
    void this.readLoop(generation, query);
    const models = await this.loadModels(query);
    if (generation === this.generation && models.length > 0) {
      this.models = models;
      // The picker selects by listed id; an id the init row named before the list arrived is not one.
      if (!this.modelId || (!this.modelPinned && !models.some((model) => model.id === this.modelId))) this.modelId = models[0].id;
    }
  }

  private closeActiveQuery(): void {
    this.generation += 1;
    this.queryOpening = null;
    this.denyOutstanding();
    const query = this.query;
    const pump = this.pump;
    const controller = this.abortController;
    this.query = null;
    this.pump = null;
    this.abortController = null;
    pump?.close();
    try {
      controller?.abort();
    } catch {
      // The controller can already be aborted when the CLI exits on its own.
    }
    try {
      query?.close();
    } catch {
      // close() is idempotent when the CLI has already gone.
    }
  }

  private buildOptions(binary: string, resumeId: string | null, controller: AbortController): ClaudeQueryOptions {
    // The catalog probe, and a CLI without --managed-settings, load no settings, MCP servers or memory.
    const isolated = this.catalogProbe || !this.loadsUserConfig;
    const append = [this.developerInstructions, isolated ? "" : ancestorMemory(this.cwd, this.home)].filter(Boolean).join("\n\n");
    const options: ClaudeQueryOptions = {
      cwd: this.cwd,
      pathToClaudeCodeExecutable: binary,
      permissionMode: this.mode,
      includePartialMessages: true,
      settingSources: isolated ? [] : ["user"],
      canUseTool: (toolName, input, toolOptions) => this.onCanUseTool(toolName, input, toolOptions),
      abortController: controller,
      systemPrompt: {
        type: "preset",
        preset: "claude_code",
        ...(append ? { append } : {}),
      },
      stderr: () => {
        // CLI diagnostics stay off the pi event stream.
      },
      persistSession: !this.catalogProbe,
      env: this.childEnv,
      enableFileCheckpointing: !this.catalogProbe,
      hooks: { PreToolUse: [{ matcher: SHELL_TOOLS.join("|"), hooks: [async () => this.shellHook()] }] },
    };
    if (isolated) {
      options.strictMcpConfig = true;
      options.mcpServers = {};
    } else {
      options.managedSettings = { allowManagedPermissionRulesOnly: true, allowManagedHooksOnly: true };
      options.additionalDirectories = [this.cwd];
      options.env = { ...this.childEnv, CLAUDE_CODE_ADDITIONAL_DIRECTORIES_CLAUDE_MD: "1" };
      if (existsSync(join(PITEX_AGENT_ROOT, "skills"))) {
        options.plugins = [{ type: "local", path: PITEX_AGENT_ROOT, skipMcpDiscovery: true }];
      }
    }
    if (this.modelId) options.model = this.modelId;
    if (this.effort) options.effort = this.effort;
    if (resumeId) options.resume = resumeId;
    if (resumeId && this.resumeAt && resumeId === this.sessionId) options.resumeSessionAt = this.resumeAt;
    return options;
  }

  private async loadModels(query: ClaudeQueryHandle): Promise<ListedClaudeModel[]> {
    const pending = query.supportedModels().catch(() => [] as SdkModelInfo[]);
    let timer: ReturnType<typeof setTimeout> | undefined;
    const listed = await Promise.race([
      pending,
      new Promise<SdkModelInfo[]>((resolve) => {
        timer = setTimeout(() => resolve([]), 10000);
        timer.unref?.();
      }),
    ]);
    if (timer) clearTimeout(timer);
    return modelsFromSdk(listed);
  }

  private async readLoop(generation: number, query: ClaudeQueryHandle): Promise<void> {
    let failure: string | undefined;
    try {
      for await (const message of query) {
        if (generation !== this.generation) return;
        this.onSdkMessage(message);
      }
    } catch (error) {
      failure = publicClaudeError(error instanceof Error ? error.message : "Claude Code stopped.");
    }
    if (generation !== this.generation) return;
    // Even a clean EOF leaves the prompt pump without a reader.
    this.closeActiveQuery();
    if (this.running || this.stream.turnOpen) {
      const text = failure ?? "Claude Code stopped before finishing the reply.";
      this.onSdkMessage({ type: "result", subtype: "error_during_execution", is_error: true, errors: [text] });
    } else if (failure) {
      this.host?.emit({ type: "extension_error", error: failure });
    }
  }

  private onSdkMessage(message: unknown): void {
    const row = asObject(message);
    if (!row) return;
    if (row.type === "auth_status") {
      if (row.error) this.noteSignedOut();
      return;
    }
    const sessionId = sessionIdOf(message);
    if (sessionId) {
      this.sessionId = sessionId;
      this.remember();
    }
    const initModel = modelIdOfInit(message);
    // init names the resolved model (claude-fable-5-2), not the listed alias (default) the picker shows.
    if (initModel && !this.modelPinned && (this.models.length === 0 || this.models.some((model) => model.id === initModel))) this.modelId = initModel;
    if (initModel) this.stream.model = initModel;
    this.observeMode(message);
    const before = this.stream.transcript.length;
    const events = mapClaudeMessage(message, this.stream);
    this.persistFrom(before);
    if (events.some((event) => event.type === "todo_update")) this.remember();
    const stats = statsFromResult(message);
    if (stats) this.stats = stats;
    if (events.some((event) => event.type === "agent_end")) this.running = false;
    if (!this.host) return;
    // A first prompt's reply precedes the session id, so the turn's end names the reopenable file.
    for (const event of events) this.host.emit(event.type === "agent_end" ? { ...event, ...this.resumableFile() } : event);
  }

  /** `steer` and a prompt during a turn both go into the live streaming-input query at once. */
  private async prompt(command: PiCommand, host: AdapterHost): Promise<void> {
    const message = command.message ?? "";
    if (!message.trim()) {
      host.respond(command.type, false, undefined, "The prompt was empty.", command.id);
      return;
    }
    const images = promptImages(command);
    let opening = this.sessionGate.opening();
    while (opening) {
      await opening;
      opening = this.sessionGate.opening();
    }
    const epoch = this.sessionEpoch;
    if (this.queryOpening || !this.query || !this.pump) {
      if (!this.queryOpening) {
        const pending = this.openQuery(this.sessionId).finally(() => {
          if (this.queryOpening === pending) this.queryOpening = null;
        });
        this.queryOpening = pending;
      }
      await this.queryOpening;
    }
    if (epoch !== this.sessionEpoch) {
      host.respond(command.type, false, undefined, "The conversation changed before the message was sent.", command.id);
      return;
    }
    if (!this.pump) throw new Error(CLAUDE_START_FAILED);
    this.noteUserMessage(message, images);
    this.running = true;
    this.pump.push(message, images);
    // The CLI writes this prompt after the rewind point, so the conversation now resumes from its own end.
    if (this.resumeAt) {
      this.resumeAt = null;
      this.remember();
    }
    host.respond(command.type, true, this.resumableFile(), undefined, command.id);
  }

  private async abort(host: AdapterHost, id?: string): Promise<void> {
    if (this.queryOpening) this.sessionEpoch += 1;
    // Close open tool cards first; the results the interrupt produces are then ignored.
    const before = this.stream.transcript.length;
    // The interrupt's result then ends the turn as canceled, not failed.
    if (this.running) this.stream.canceled = true;
    for (const event of cancelOpenTools(this.stream)) host.emit(event);
    this.persistFrom(before);
    this.denyOutstanding();
    try {
      await this.query?.interrupt();
    } catch {
      // The turn may already have finished.
    }
    this.running = false;
    host.respond("abort", true, {}, undefined, id);
  }

  private async newSession(host: AdapterHost, id?: string): Promise<void> {
    await this.startFresh();
    host.respond("new_session", true, {}, undefined, id);
  }

  private endOpenTurnAsCanceled(): void {
    if (!this.running && !this.stream.turnOpen) return;
    this.running = false;
    this.stream.canceled = true;
    const before = this.stream.transcript.length;
    const canceled = { type: "result", subtype: "error_during_execution", is_error: true, errors: [] };
    const events = mapClaudeMessage(canceled, this.stream);
    this.persistFrom(before);
    for (const event of events) {
      this.host?.emit(event.type === "agent_end" ? { ...event, ...this.resumableFile() } : event);
    }
  }

  private async startFresh(): Promise<void> {
    this.sessionEpoch += 1;
    this.endOpenTurnAsCanceled();
    this.sessionPath = null;
    this.sessionId = null;
    this.resumeAt = null;
    this.persistedTranscript = 0;
    this.stream = createClaudeStreamState();
    this.allowKeys.clear();
    this.running = false;
    this.mode = "default";
    await this.openQuery(null);
    this.emitMode();
    await this.importSessions();
  }

  private async switchSession(command: PiCommand, host: AdapterHost): Promise<void> {
    const sessionPath = command.sessionPath ?? "";
    const owner = sessionBackend(sessionPath);
    if (owner && owner !== this.id) {
      host.respond("switch_session", false, undefined, foreignSessionMessage(owner), command.id);
      return;
    }
    const threadId = threadIdFor(this.sessionDir, sessionPath);
    if (!threadId) {
      host.respond(
        "switch_session",
        false,
        undefined,
        "That conversation has no Claude Code session to resume.",
        command.id
      );
      return;
    }
    await this.openSession(sessionPath, threadId);
    host.respond("switch_session", true, { cancelled: false }, undefined, command.id);
  }

  private async openSession(sessionPath: string, threadId: string): Promise<void> {
    this.sessionEpoch += 1;
    this.endOpenTurnAsCanceled();
    // A late message of the old CLI must not put its session id on this file.
    this.closeActiveQuery();
    this.allowKeys.clear();
    this.sessionPath = sessionPath;
    this.sessionId = threadId;
    this.resumeAt = sessionResumeAtFor(this.sessionDir, sessionPath);
    // Claude Code's own record has the typed cards and thinking; the mirror is the fallback.
    const replay = await this.savedTranscript(threadId);
    this.stream = createClaudeStreamState();
    this.stream.transcript = replay?.transcript ?? readPiMessages(sessionPath);
    this.stream.todos = sessionTodosFor(this.sessionDir, sessionPath) ?? replay?.todos ?? null;
    this.persistedTranscript = this.stream.transcript.length;
    this.running = false;
    // The mode picked for that conversation comes back with it; anything else starts in default.
    const saved = sessionModeFor(this.sessionDir, sessionPath);
    this.mode = isClaudeMode(saved) ? saved : "default";
    await this.openQuery(threadId);
    this.emitMode();
  }

  /**
   * The saved conversation rows (main chain), or a user-facing error. `turns` (the host's prompt
   * count), this transcript and Claude's rows must agree, or `keepTurns` would cut the wrong turn
   * (a crash restart under the host's old rows, compaction, a prompt the CLI kept no row for).
   */
  private async savedRows(turns: unknown): Promise<unknown[]> {
    if (this.running) throw new Error("Wait for the current turn to finish first.");
    if (!this.sessionId) throw new Error("This conversation has nothing saved yet.");
    const sessions = this.deps.sessions ?? (await defaultSessions());
    const all = await sessions.getSessionMessages(this.sessionId, { dir: this.cwd });
    const rows = this.resumeAt ? rowsThrough(all, this.resumeAt) : all;
    const shown = this.stream.transcript.filter((message) => message.role === "user").length;
    if ((typeof turns === "number" && turns !== shown) || claudePromptCount(rows) !== shown) {
      throw new Error("This chat no longer matches Claude Code's record of it. Reopen it from History, then try again.");
    }
    return rows;
  }

  /** `fork_session {keepTurns}`: a new Claude session holding the first turns; the original is not touched. */
  private async fork(command: PiCommand, host: AdapterHost): Promise<void> {
    const keep = turnCount(command.keepTurns);
    if (keep < 1) throw new Error("Pick a message after the first one to fork from.");
    const sessions = this.deps.sessions ?? (await defaultSessions());
    if (!sessions.forkSession) throw new Error("This Claude Code SDK cannot fork conversations.");
    const rows = await this.savedRows(command.turns);
    const cut = claudeTurnCut(rows, keep);
    if (!cut.keepUuid || !this.sessionId) throw new Error("Claude Code has no saved message to fork from.");
    const { sessionId: forked } = await sessions.forkSession(this.sessionId, { dir: this.cwd, upToMessageId: cut.keepUuid });
    const sessionPath = joinSession(this.sessionDir, `claude-${forked}.jsonl`);
    writeMirror(sessionPath, keepTurnsOf(this.stream.transcript, keep), this.cwd);
    rememberSession(this.sessionDir, sessionPath, forked, this.modelId ?? undefined, this.mode, replayClaudeMessages(rowsThrough(rows, cut.keepUuid)).todos);
    await this.openSession(sessionPath, forked);
    host.respond("fork_session", true, { sessionPath }, undefined, command.id);
  }

  /**
   * `rewind {keepTurns, conversation, files, dryRun}`. Files: the CLI's checkpoints of what its
   * Edit/Write tools changed since the first dropped prompt; refused whole when any is outside the
   * project. Conversation: the next turn resumes after the kept turns (`resumeSessionAt`).
   */
  private async rewind(command: PiCommand, host: AdapterHost): Promise<void> {
    const keep = turnCount(command.keepTurns);
    const conversation = command.conversation === true && command.dryRun !== true;
    const files = command.files === true;
    if (!conversation && !files) throw new Error("Choose what to rewind.");
    const rows = await this.savedRows(command.turns);
    const cut = claudeTurnCut(rows, keep);
    if (!cut.dropPromptUuid) throw new Error("Nothing comes after this message.");
    let filesChanged: string[] = [];
    if (files) {
      if (!this.query) await this.openQuery(this.sessionId);
      if (!this.query?.rewindFiles) throw new Error("This Claude Code SDK cannot restore files.");
      const preview = rewindResult(await this.query.rewindFiles(cut.dropPromptUuid, { dryRun: true }));
      filesChanged = preview.filesChanged ?? [];
      const outside = filesChanged.filter((path) => !insideProject(this.cwd, path));
      if (outside.length > 0) throw new Error(`Pitex only restores files inside the project; Claude also changed ${outside.join(", ")}.`);
      if (command.dryRun !== true && filesChanged.length > 0) {
        // The real run may not list the files again (Claude Code 2.1.331 does not); the dry run did.
        const restored = rewindResult(await this.query.rewindFiles(cut.dropPromptUuid)).filesChanged ?? [];
        if (restored.length > 0) filesChanged = restored;
      }
    }
    if (conversation) {
      if (keep === 0 || !cut.keepUuid) {
        await this.startFresh();
      } else {
        this.sessionEpoch += 1;
        this.resumeAt = cut.keepUuid;
        const kept = keepTurnsOf(this.stream.transcript, keep);
        this.stream = createClaudeStreamState();
        this.stream.transcript = kept;
        this.stream.todos = replayClaudeMessages(rowsThrough(rows, cut.keepUuid)).todos;
        if (this.sessionPath) writeMirror(this.sessionPath, this.stream.transcript, this.cwd);
        this.persistedTranscript = this.stream.transcript.length;
        this.remember();
        await this.openQuery(this.sessionId);
      }
    }
    host.respond("rewind", true, { filesChanged, conversation, ...(command.dryRun === true ? { dryRun: true } : {}) }, undefined, command.id);
  }

  private async setModel(command: PiCommand, host: AdapterHost): Promise<void> {
    const nextModel = command.modelId || this.modelId;
    if (this.query?.setModel && nextModel) {
      await this.query.setModel(nextModel);
    }
    if (command.modelId) {
      this.modelId = command.modelId;
      this.modelPinned = true;
      // The next turn reports the new model's window.
      delete this.stream.usage.contextMax;
    }
    host.respond("set_model", true, {}, undefined, command.id);
  }

  private async setEffort(command: PiCommand, host: AdapterHost): Promise<void> {
    const nextEffort = command.level || this.effort;
    if (this.query?.applyFlagSettings && nextEffort) {
      await this.query.applyFlagSettings({ effortLevel: nextEffort });
    }
    if (command.level) this.effort = command.level;
    host.respond("set_thinking_level", true, {}, undefined, command.id);
  }

  private async setMode(command: PiCommand, host: AdapterHost): Promise<void> {
    if (!isClaudeMode(command.modeId)) {
      host.respond("set_mode", false, undefined, "Claude Code cannot use that permission mode.", command.id);
      return;
    }
    const query = this.query;
    const pick = ++this.modePicks;
    this.mode = command.modeId;
    if (query?.setPermissionMode) {
      try {
        await query.setPermissionMode(command.modeId);
      } catch (error) {
        // Another conversation (its own CLI) or a later pick has set the mode since.
        if (this.query === query && pick === this.modePicks) {
          this.mode = this.acceptedMode;
          this.remember();
        }
        throw error;
      }
    }
    // The CLI may have moved to another mode itself while this pick was open.
    if (this.query === query) this.acceptedMode = pick === this.modePicks ? this.mode : command.modeId;
    this.remember();
    this.emitMode();
    host.respond("set_mode", true, { mode: this.modeState() }, undefined, command.id);
  }

  /** Records the mode for this conversation, tells the CLI when `push`, and tells the host. */
  private async applyMode(mode: string, push: boolean): Promise<void> {
    this.mode = this.acceptedMode = mode;
    this.remember();
    if (push && this.query?.setPermissionMode) {
      try {
        await this.query.setPermissionMode(mode);
      } catch {
        // options.permissionMode carries it the next time the CLI starts.
      }
    }
    this.emitMode();
  }

  /**
   * The CLI reports its mode at launch (init) and when it switches by itself
   * (status: EnterPlanMode, or leaving plan). At launch Pitex's choice wins.
   * Claude may move between default and plan on its own; any other mode it
   * reports (acceptEdits, bypassPermissions, auto) is set back, because
   * accept-edits is the user's explicit choice and bypass is never offered.
   */
  private observeMode(message: unknown): void {
    const reported = reportedPermissionMode(message);
    if (!reported || reported.mode === this.mode) return;
    if (!reported.init && (reported.mode === "default" || reported.mode === "plan")) {
      this.applyMode(reported.mode, false).catch(() => {});
      return;
    }
    Promise.resolve(this.query?.setPermissionMode?.(this.mode)).catch(() => {});
  }

  /**
   * acceptEdits also auto-approves filesystem commands (touch, mkdir, ...) without
   * calling canUseTool (measured on Claude Code 2.1.331). Shell commands must still
   * ask in every mode, so the hook turns them into an ask there. Other modes keep
   * Claude's own rules (only its read-only commands skip the card).
   */
  private shellHook(): Json {
    if (this.mode !== "acceptEdits") return {};
    return {
      hookSpecificOutput: {
        hookEventName: "PreToolUse",
        permissionDecision: "ask",
        permissionDecisionReason: "Pitex asks before every shell command.",
      },
    };
  }

  private modeState(): ModeState {
    return { id: this.mode, options: CLAUDE_MODES };
  }

  private emitMode(): void {
    this.host?.emit({ type: "mode_changed", mode: this.modeState() });
  }

  private noteUserMessage(text: string, images: PiImage[]): void {
    if (!this.sessionPath) {
      this.sessionPath = joinSession(this.sessionDir, `claude-${randomUUID()}.jsonl`);
      writeSessionPrelude(this.sessionPath, text, this.cwd, images);
      this.stream.transcript = readPiMessages(this.sessionPath);
      this.persistedTranscript = this.stream.transcript.length;
    } else {
      appendUserMessage(this.sessionPath, text, images);
      this.stream.transcript.push(userMessage(text, images));
      this.persistedTranscript = this.stream.transcript.length;
    }
    this.remember();
  }

  /** Mirrors this project's Claude Code sessions into the history list; returns how many files it wrote. */
  private async importSessions(): Promise<number> {
    if (this.catalogProbe) return 0;
    try {
      const sessions = this.deps.sessions ?? (await defaultSessions());
      const listed = await sessions.listSessions({ dir: this.cwd, limit: SESSION_SCAN_LIMIT, includeWorktrees: false });
      return importListedSessions(this.sessionDir, this.id, claudeSessionRows(listed, this.cwd, SESSION_SCAN_LIMIT), this.cwd).length;
    } catch {
      // The history list is a convenience; a failed scan leaves it as it was.
      return 0;
    }
  }

  /** The conversation as Claude Code saved it, or null when the SDK has none. */
  private async savedTranscript(threadId: string): Promise<ClaudeStreamState | null> {
    try {
      const sessions = this.deps.sessions ?? (await defaultSessions());
      const rows = await sessions.getSessionMessages(threadId, { dir: this.cwd });
      const replay = replayClaudeMessages(this.resumeAt ? rowsThrough(rows, this.resumeAt) : rows);
      return replay.transcript.length > 0 ? replay : null;
    } catch {
      return null;
    }
  }

  /** Every streamed message calls this; the index is read only when what it stores changes. */
  private remember(): void {
    if (!this.sessionPath || !this.sessionId) return;
    const record = JSON.stringify([this.sessionDir, this.sessionPath, this.sessionId, this.modelId, this.mode, this.stream.todos, this.resumeAt]);
    if (record === this.rememberedRecord) return;
    if (rememberSession(this.sessionDir, this.sessionPath, this.sessionId, this.modelId ?? undefined, this.mode, this.stream.todos, this.resumeAt)) {
      this.rememberedRecord = record;
    }
  }

  /** The replayed transcript without todo tool rows, and the last todo list for the checklist. */
  private messagesData(): Json {
    const todos = this.stream.todos;
    return { messages: withoutTodoTools(messagesFromState(this.stream)), ...(todos ? { todos } : {}) };
  }

  private persistFrom(before: number): void {
    if (!this.sessionPath) return;
    const start = Math.max(before, this.persistedTranscript);
    for (let index = start; index < this.stream.transcript.length; index += 1) {
      appendPiMessage(this.sessionPath, this.stream.transcript[index]);
    }
    this.persistedTranscript = this.stream.transcript.length;
  }

  /** The file the host reopens after a crash or restart: only once Claude Code named the session (switch_session needs it). */
  private resumableFile(): Json {
    return this.sessionPath && this.sessionId ? { sessionFile: this.sessionPath } : {};
  }

  private stateData(): Json {
    const current = this.models.find((model) => model.id === this.modelId);
    return {
      model: this.modelId
        ? { id: this.modelId, provider: "claude", name: current?.name ?? this.modelId }
        : null,
      thinkingLevel: this.thinkingLevel(),
      mode: this.modeState(),
      ...this.resumableFile(),
      // A message pushed mid-turn becomes its own turn after this one (seen live), not a steer.
      capabilities: { steer: false, images: true, fork: true, rewind: { conversation: true, files: true } },
    };
  }

  private commandCache: { at: number; rows: Json[] } | null = null;

  /** Cached for ten minutes like Paseo; an empty or failed listing is not cached. */
  private async commands(): Promise<Json[]> {
    if (this.commandCache && Date.now() - this.commandCache.at < COMMANDS_TTL_MS) return this.commandCache.rows;
    if (!this.query?.supportedCommands) return [];
    let timer: ReturnType<typeof setTimeout> | undefined;
    const listed = await Promise.race([
      this.query.supportedCommands().catch(() => [] as SdkSlashCommand[]),
      new Promise<SdkSlashCommand[]>((resolve) => {
        timer = setTimeout(() => resolve([]), 10000);
        timer.unref?.();
      }),
    ]);
    if (timer) clearTimeout(timer);
    const rows = claudeCommands(Array.isArray(listed) ? listed : []);
    if (rows.length > 0) this.commandCache = { at: Date.now(), rows };
    return rows;
  }

  private thinkingLevel(): string {
    if (this.effort) return this.effort;
    const levels = this.thinkingLevels();
    if (levels.includes("medium")) return "medium";
    return levels[0] ?? "medium";
  }

  private thinkingLevels(): string[] {
    const current = this.models.find((model) => model.id === this.modelId);
    const levels = current?.efforts.length ? [...current.efforts] : ["low", "medium", "high", "xhigh"];
    const selected = this.effort;
    if (selected && !levels.includes(selected)) levels.unshift(selected);
    return levels;
  }

  private onCanUseTool(
    toolName: string,
    input: Record<string, unknown>,
    options: CanUseToolOptions
  ): Promise<Json> {
    const safeInput = input && typeof input === "object" && !Array.isArray(input) ? input : {};
    const key = allowKey(toolName, safeInput);
    const asks = toolName === "AskUserQuestion" || toolName === "ExitPlanMode";
    if (!asks && key && this.allowKeys.has(key)) {
      return Promise.resolve({
        behavior: "allow",
        updatedInput: safeInput,
        ...(options.toolUseID ? { toolUseID: options.toolUseID } : {}),
        decisionClassification: "user_permanent",
      });
    }
    const id = options.toolUseID || options.requestId || randomUUID();
    const event = claudeApprovalEvent(id, toolName, safeInput, options);
    const error = approvalProblem(event);
    if (error) {
      this.host?.emit({ type: "extension_error", error });
      return Promise.resolve({ behavior: "deny", message: error });
    }
    return new Promise((resolve) => {
      let settled = false;
      const decide = (command: PiCommand | null) => {
        if (settled) return;
        settled = true;
        this.pending.delete(id);
        if (!command) {
          // Settled by the bridge, not by the user: the host drops the card.
          this.host?.emit({ type: "approval_resolved", id, outcome: "cancelled" });
          const denied = permissionForDecision("deny", toolName, safeInput, undefined, true, options.toolUseID);
          resolve({ ...denied.result, interrupt: true });
          return;
        }
        // A failed index write must not leave Claude waiting forever.
        void this.answer(event.kind, toolName, safeInput, options, command).then(resolve, () =>
          resolve({ behavior: "deny", message: "Pitex could not deliver the answer." })
        );
      };
      if (options.signal.aborted) {
        decide(null);
        return;
      }
      options.signal.addEventListener("abort", () => decide(null), { once: true });
      this.pending.set(id, { finish: decide });
      this.host?.emit(event);
    });
  }

  /** The SDK PermissionResult for the host's answer to one card. */
  private async answer(
    kind: unknown,
    toolName: string,
    input: Record<string, unknown>,
    options: CanUseToolOptions,
    command: PiCommand
  ): Promise<Json> {
    const toolUseID = options.toolUseID ? { toolUseID: options.toolUseID } : {};
    const feedback = command.message?.trim() ?? "";
    const allow = command.decision === "approve" || command.decision === "always_allow";
    if (kind === "question") {
      const answers = allow ? claudeAnswers(input, command.answers) : null;
      if (!answers) {
        return {
          behavior: "deny",
          message: feedback || "The user dismissed the question without answering.",
          ...toolUseID,
          decisionClassification: "user_reject",
        };
      }
      return { behavior: "allow", updatedInput: { ...input, answers }, ...toolUseID, decisionClassification: "user_temporary" };
    }
    if (kind === "plan") {
      const approved = command.actionId ? command.actionId.startsWith("approve_plan") : allow;
      if (!approved) {
        return {
          behavior: "deny",
          message: feedback
            ? `The user wants to keep planning. Their feedback: ${feedback}`
            : "The user wants to keep planning. Revise the plan before asking again.",
          ...toolUseID,
          decisionClassification: "user_reject",
        };
      }
      // Leaving plan mode: ask before edits, or accept edits when the user picked that button.
      const target = command.actionId === "approve_plan_accept_edits" ? "acceptEdits" : "default";
      await this.applyMode(target, true);
      return {
        behavior: "allow",
        updatedInput: input,
        updatedPermissions: [{ type: "setMode", mode: target, destination: "session" }],
        ...toolUseID,
        decisionClassification: "user_temporary",
      };
    }
    const decision = ["approve", "deny", "always_allow"].includes(command.actionId ?? "")
      ? command.actionId
      : command.decision;
    const choice = permissionForDecision(
      decision,
      toolName,
      input,
      options.suggestions,
      options.suppressAlwaysAllowRule === true,
      options.toolUseID
    );
    if (choice.remember) this.allowKeys.add(choice.rememberKey);
    if (choice.result.behavior === "deny" && feedback) return { ...choice.result, message: feedback };
    return choice.result;
  }

  private resolveApproval(command: PiCommand): void {
    this.pending.get(command.id ?? "")?.finish(command);
  }

  private noteSignedOut(): void {
    this.signedOutPending = true;
    this.deliverSignedOut();
  }

  private deliverSignedOut(): void {
    if (this.tooOldPending && this.host) {
      this.tooOldPending = false;
      this.host.emit({ type: "extension_ui_request", id: randomUUID(), method: "notify", message: CLAUDE_TOO_OLD });
    }
    if (!this.signedOutPending || !this.host) return;
    this.signedOutPending = false;
    this.host.emit({ type: "extension_error", error: CLAUDE_SIGNED_OUT });
  }

  private denyOutstanding(): void {
    const outstanding = [...this.pending.values()];
    this.pending.clear();
    for (const pending of outstanding) pending.finish(null);
  }
}

/** Rows up to and including `uuid` (a rewound conversation), or all of them when it is gone. */
function rowsThrough(rows: unknown[], uuid: string): unknown[] {
  const index = rows.findIndex((row) => asObject(row)?.uuid === uuid);
  return index < 0 ? rows : rows.slice(0, index + 1);
}

function turnCount(value: unknown): number {
  if (typeof value !== "number" || !Number.isInteger(value) || value < 0) throw new Error("keepTurns must be a whole number of turns.");
  return value;
}

function rewindResult(value: unknown): RewindFilesResult {
  const result = (asObject(value) ?? {}) as RewindFilesResult;
  if (result.canRewind !== true) throw new Error(result.error || "Claude Code has no file checkpoint for that message.");
  return { ...result, filesChanged: Array.isArray(result.filesChanged) ? result.filesChanged.filter((path) => typeof path === "string") : [] };
}

/** Resolves `target` through symlinks and its deepest existing ancestor; null on a symlink loop. */
function resolveRealOrAncestor(target: string, depth = 0): string | null {
  if (depth > 40) return null;
  try {
    return realpathSync(target);
  } catch {
    // Missing path or dangling symlink.
  }
  try {
    if (lstatSync(target).isSymbolicLink()) {
      return resolveRealOrAncestor(resolve(dirname(target), readlinkSync(target)), depth + 1);
    }
  } catch {
    // Target does not exist; resolve through its parent.
  }
  const parent = dirname(target);
  if (parent === target) return target;
  const resolvedParent = resolveRealOrAncestor(parent, depth + 1);
  return resolvedParent === null ? null : join(resolvedParent, basename(target));
}

/** True when `path` is the project folder or inside it (symlinked roots compare by their real path). */
export function insideProject(root: string, path: string): boolean {
  const base = resolveRealOrAncestor(resolve(root));
  if (base === null) return false;
  const full = resolveRealOrAncestor(resolve(base, path));
  if (full === null) return false;
  const rel = relative(base, full);
  return rel === "" || (rel !== ".." && !rel.startsWith(`..${sep}`) && !isAbsolute(rel));
}

/** A Pitex mirror holding `messages` (the first must be the opening prompt, as in every mirror). */
function writeMirror(sessionPath: string, messages: Json[], cwd: string): void {
  const [first, ...rest] = messages;
  const blocks = (first?.content as Json[] | undefined) ?? [];
  const text = blocks.map((block) => (typeof block.text === "string" ? block.text : "")).join("");
  const images = blocks.filter((block) => block.type === "image").map((block) => ({ mimeType: String(block.mimeType) }));
  writeSessionPrelude(sessionPath, text || (images.length > 0 ? "" : "Untitled conversation"), cwd, images);
  for (const message of rest) appendPiMessage(sessionPath, message);
}

function appendPiMessage(sessionPath: string, message: Json): void {
  writeFileSync(sessionPath, `${JSON.stringify(sanitizeOutbound({ type: "message", message }))}\n`, { flag: "a" });
}

function joinSession(sessionDir: string, name: string): string {
  return sessionDir.endsWith("/") ? sessionDir + name : `${sessionDir}/${name}`;
}

export function publicClaudeError(text: string): string {
  if (text === CLAUDE_MISSING) return CLAUDE_MISSING;
  if (/not logged in|unauthori[sz]ed|auth login/i.test(text)) return CLAUDE_SIGNED_OUT;
  return bounded(text, 500);
}

function asObject(value: unknown): Json | null {
  return value && typeof value === "object" && !Array.isArray(value) ? (value as Json) : null;
}

function isExecutable(path: string): boolean {
  try {
    accessSync(path, fsConstants.X_OK);
    return true;
  } catch {
    return false;
  }
}
