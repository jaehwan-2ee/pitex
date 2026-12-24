// Design adapted from T3 Code v0.1.4 (MIT), Copyright (c) 2026 T3 Tools Inc.
// https://github.com/pingdotgg/t3code
// See packages/effect-codex-app-server and
// apps/server/src/orchestration-v2/Adapters/CodexAdapterV2.ts.
// Pitex does not vendor T3's managed ChatGPT OAuth broker.

import { win32 } from "node:path";

export interface PiCommand {
  type: string;
  id?: string;
  message?: string;
  streamingBehavior?: string;
  sessionPath?: string;
  provider?: string;
  modelId?: string;
  level?: string;
  decision?: string;
  /** approval_response: the `actions[].id` the user picked. */
  actionId?: string;
  /** approval_response: question id → the chosen label(s) or the "Other" text. */
  answers?: Record<string, unknown>;
  /** approval_response: feedback for a deny or "Keep planning". */
  message?: string;
  /** set_mode */
  modeId?: string;
  /** prompt / steer: pi's ImageContent (base64 `data`). */
  images?: PiImage[];
  /** fork_session / rewind: how many whole turns (a user message and everything after it, up to the next one) to keep. */
  keepTurns?: number;
  /** fork_session/rewind: how many prompts the host's chat shows; a cut is refused when the backend counts differently. */
  turns?: number;
  /** rewind: restore the conversation, the files the agent edited, or both; `dryRun` only lists the files. */
  conversation?: boolean;
  files?: boolean;
  dryRun?: boolean;
}

/** pi's `ImageContent`; `type` is optional on the wire. */
export interface PiImage {
  type?: string;
  mimeType: string;
  data: string;
}

/** What `get_state.capabilities` reports: may the host steer a running turn, and send images. */
export interface Capabilities {
  steer: boolean;
  images: boolean;
  /** `fork_session` works; absent means the host forks by quoting the earlier chat into a new one. */
  fork?: boolean;
  /** What `rewind` can restore; absent means neither. */
  rewind?: { conversation: boolean; files: boolean };
}

export const MAX_IMAGES = 8;
export const MAX_IMAGE_BYTES = 5 * 1024 * 1024;
const IMAGE_TYPES = new Set(["image/png", "image/jpeg", "image/gif", "image/webp"]);

/** The prompt's images after the caps every backend shares (Claude's own limits); throws a user-facing error. */
export function promptImages(command: PiCommand): PiImage[] {
  const images = Array.isArray(command.images) ? command.images : [];
  if (images.length > MAX_IMAGES) throw new Error(`A message can carry at most ${MAX_IMAGES} images.`);
  for (const image of images) {
    if (!image || typeof image.data !== "string" || !IMAGE_TYPES.has(image.mimeType)) {
      throw new Error("Only PNG, JPEG, GIF and WebP images can be sent.");
    }
    // base64: 4 characters carry 3 bytes.
    if (Math.floor((image.data.length * 3) / 4) > MAX_IMAGE_BYTES) {
      throw new Error("Images must be 5 MB or smaller.");
    }
  }
  return images.map((image) => ({ mimeType: image.mimeType, data: image.data }));
}

/**
 * A Windows system program by its full path. By its bare name, `spawn` would run a file of that
 * name in the project folder, the bridge's working folder, first.
 */
export function windowsSystemProgram(name: string, env: NodeJS.ProcessEnv = process.env): string {
  // Windows variable names have no case; a copied environment does.
  const root = Object.entries(env).find(([key, value]) => key.toLowerCase() === "systemroot" && value)?.[1];
  return win32.join(root ?? "C:\\Windows", "System32", name);
}

/** One button on an approval card (`approval_request.actions`). Hosts localize known ids. */
export interface ApprovalAction {
  id: string;
  label: string;
  behavior: "allow" | "deny";
  variant?: "primary" | "secondary" | "danger";
}

/** `get_state.mode` and `mode_changed.mode`: the permission mode and the ones the user may pick. */
export interface ModeState {
  id: string;
  options: { id: string; label: string }[];
}

export interface AdapterHost {
  emit(event: Record<string, unknown>): void;
  respond(command: string, success: boolean, data?: unknown, error?: string, id?: string): void;
}

export interface AdapterStartOptions {
  cwd: string;
  sessionDir: string;
  developerInstructions?: string;
  env: NodeJS.ProcessEnv;
}

/**
 * One locally installed official CLI. The host (Pitex) only speaks pi RPC.
 * The adapter owns the CLI process, its login, and the event translation.
 */
export interface CliAdapter {
  readonly id: string;
  readonly displayName: string;
  /** User-facing reason the CLI cannot run, or null after a successful start. */
  readonly unavailableReason: string | null;
  start(options: AdapterStartOptions): Promise<void>;
  handleCommand(command: PiCommand, host: AdapterHost): Promise<void>;
  stop(): Promise<void>;
}

export async function createAdapter(id: string): Promise<CliAdapter> {
  switch (id) {
    case "claude": {
      const { ClaudeAdapter } = await import("./claude-adapter.ts");
      return new ClaudeAdapter();
    }
    case "agy": {
      const { AcpAdapter } = await import("./acp-adapter.ts");
      const { AGY } = await import("./acp-profiles.ts");
      return new AcpAdapter(AGY);
    }
    default:
      throw new Error(
        `Unknown CLI adapter "${id}". This Pitex build can drive Claude Code or the Antigravity CLI.`
      );
  }
}

/** Commands that connect an unavailable CLI again: the user may have signed in or installed it, or it died. */
export const RECONNECTING_COMMANDS = new Set(["prompt", "steer", "new_session", "switch_session"]);

/** After `backend_reconnected`, a host that sends nothing for this long has the settings it wants. */
const HOST_QUIET_MS = 500;
/** ... or after this long, whatever it still waits for. */
const HOST_SETTLE_LIMIT_MS = 5_000;

/**
 * Session changes run one at a time, and a prompt waits for the one under way:
 * its message belongs to the conversation the user opened, not the one being left.
 */
export class SessionGate {
  private change: Promise<void> | null = null;
  private connecting: Promise<void> | null = null;
  /** Host commands under way that do not wait at this gate, and when the last one came or was answered. */
  private asking = 0;
  private askedAt = 0;

  run(work: () => Promise<void>): Promise<void> {
    const change = this.change ? this.change.then(work, work) : work();
    this.change = change;
    const settle = () => {
      if (this.change === change) this.change = null;
    };
    change.then(settle, settle);
    return change;
  }

  /** Runs one host command where `reconnect` can see it. */
  async track(type: string, work: () => Promise<void>): Promise<void> {
    if (RECONNECTING_COMMANDS.has(type)) return work();
    this.asking += 1;
    this.askedAt = Date.now();
    try {
      await work();
    } finally {
      this.asking -= 1;
      this.askedAt = Date.now();
    }
  }

  /**
   * Connects once for all the commands that find the CLI unavailable; they go on in the order they
   * came. `connect` says whether it worked: the host then hears `backend_reconnected`, asks for the
   * state, models and commands again and sets the user's saved model. The commands wait for that, so
   * the message that woke the CLI runs on that model.
   */
  reconnect(connect: () => Promise<boolean>, host: AdapterHost): Promise<void> {
    this.connecting ??= this.run(async () => {
      if (!(await connect())) return;
      host.emit({ type: "backend_reconnected" });
      const started = Date.now();
      this.askedAt = started;
      while (Date.now() - started < HOST_SETTLE_LIMIT_MS && (this.asking > 0 || Date.now() - this.askedAt < HOST_QUIET_MS)) {
        await new Promise((resolve) => setTimeout(resolve, 20));
      }
    }).finally(() => {
      this.connecting = null;
    });
    return this.connecting;
  }

  /** The change under way, or null; rejects when that conversation did not open. */
  opening(): Promise<void> | null {
    if (!this.connecting && !this.change) return null;
    // `connecting` settles after its change, so a prompt stays behind those that wait for it.
    return Promise.all([this.connecting, this.change]).then(
      () => {},
      () => {
        throw new Error("That conversation did not open, so the message was not sent.");
      }
    );
  }
}

/** How a turn ended, on pi's `agent_end` (`outcome`). */
export type TurnOutcome = "completed" | "failed" | "canceled";
/** What the hosts word a failed turn by (`agent_end.code`). */
export type ErrorCode = "signed_out" | "rate_limited" | "network" | "context_full" | "other";

/** A provider's error text as one of the codes the hosts explain to the user. */
export function errorCode(text: string): ErrorCode {
  if (/prompt is too long|input is too long|context (window|length)|context_length|maximum context|too many tokens/i.test(text)) {
    return "context_full";
  }
  if (/rate.?limit|\b429\b|too many requests|usage limit|quota|resource.?exhausted|limit reached|hit your limit/i.test(text)) {
    return "rate_limited";
  }
  if (/not (logged|signed) in|\blog ?in\b|\bsign ?in\b|authenticat|unauthori[sz]ed|\bauth\b|oauth|api key|credential|\b401\b/i.test(text)) {
    return "signed_out";
  }
  if (/network|ECONN|ENOTFOUND|ETIMEDOUT|EAI_AGAIN|getaddrinfo|fetch failed|socket hang up|timed? ?out|offline|connection (error|refused|reset|closed)/i.test(text)) {
    return "network";
  }
  return "other";
}

/** Marks pi's `agent_end` with how the turn ended; a failed one carries its error and code. */
export function markOutcome(agentEnd: Record<string, unknown>, outcome: TurnOutcome, error?: string | null, code?: ErrorCode | null): void {
  agentEnd.outcome = outcome;
  if (outcome !== "failed") return;
  if (error) agentEnd.error = error;
  agentEnd.code = code ?? errorCode(error ?? "");
}

/** The latest usage a backend reported; `usage_update` carries the known fields. */
export interface Usage {
  inputTokens?: number;
  cachedInputTokens?: number;
  outputTokens?: number;
  thinkingTokens?: number;
  costUsd?: number;
  contextUsed?: number;
  contextMax?: number;
}

const USAGE_KEYS = ["inputTokens", "cachedInputTokens", "outputTokens", "thinkingTokens", "costUsd", "contextUsed", "contextMax"] as const;

/** Merges the finite numbers of `patch` into `usage`; true when a field changed. */
export function mergeUsage(usage: Usage, patch: Usage): boolean {
  let changed = false;
  for (const key of USAGE_KEYS) {
    const value = patch[key];
    if (typeof value !== "number" || !Number.isFinite(value) || value < 0 || usage[key] === value) continue;
    usage[key] = value;
    changed = true;
  }
  return changed;
}

/** The `usage_update` event pushed on every provider usage signal and at turn end. */
export function usageEvent(usage: Usage, turnId?: string | null): Record<string, unknown> {
  const event: Record<string, unknown> = { type: "usage_update", ...usage };
  if (turnId) event.turnId = turnId;
  return event;
}

/** The same usage as pi's `get_session_stats` payload (the pull fallback). */
export function statsFromUsage(usage: Usage): Record<string, unknown> {
  const input = (usage.inputTokens ?? 0) + (usage.cachedInputTokens ?? 0);
  const output = (usage.outputTokens ?? 0) + (usage.thinkingTokens ?? 0);
  const used = usage.contextUsed;
  const max = usage.contextMax;
  return {
    tokens: { input: usage.inputTokens ?? 0, output: usage.outputTokens ?? 0, cacheRead: usage.cachedInputTokens ?? 0, total: input + output },
    cost: usage.costUsd ?? 0,
    contextUsage: used !== undefined && max ? { tokens: used, contextWindow: max, percent: (used / max) * 100 } : {},
  };
}
