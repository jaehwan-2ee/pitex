// Per-project map from a Pitex session file to a CLI conversation id
// (Claude session id, Antigravity ACP session id).
// The history list keeps scanning *.jsonl; this index is not a jsonl file,
// so it never shows up as its own conversation.

import { closeSync, existsSync, mkdirSync, openSync, readFileSync, realpathSync, renameSync, rmSync, statSync, utimesSync, writeFileSync } from "node:fs";
import { basename, dirname, isAbsolute, join, resolve } from "node:path";
import { isDeepStrictEqual } from "node:util";

import { storedTodos, type TodoItem } from "./todos.ts";
import { sanitizeOutbound } from "./tool-detail.ts";

// Name kept from the first bridge backend: renaming it would orphan every saved Claude and agy mapping.
export const INDEX_NAME = "codex-session-index.json";

export interface SessionRecord {
  threadId: string;
  model?: string;
  /** Permission mode the user picked for this conversation; absent means default. */
  mode?: string;
  /** The last todo list, for CLIs whose own history does not replay it (Claude Code). */
  todos?: TodoItem[];
  /** Claude Code: the message a rewound conversation resumes at, until the next prompt branches from it. */
  resumeAt?: string;
  updatedAt: string;
}

export interface SessionIndex {
  version: 1;
  sessions: Record<string, SessionRecord>;
}

export function emptyIndex(): SessionIndex {
  return { version: 1, sessions: {} };
}

export function indexPath(sessionDir: string): string {
  return join(sessionDir, INDEX_NAME);
}

export function loadIndex(sessionDir: string): SessionIndex {
  return readIndex(indexPath(sessionDir)) ?? emptyIndex();
}

/** Null when the file is missing, unreadable or not an index. */
function readIndex(path: string): SessionIndex | null {
  try {
    return parseIndex(retryTransientFs(() => readFileSync(path, "utf8")));
  } catch {
    return null;
  }
}

function parseIndex(text: string): SessionIndex | null {
  try {
    const parsed = JSON.parse(text) as SessionIndex;
    return parsed && parsed.version === 1 && parsed.sessions && typeof parsed.sessions === "object" ? parsed : null;
  } catch {
    return null;
  }
}

const PAUSE = new Int32Array(new SharedArrayBuffer(4));
/** Longer than any real update: a lock this old, or dated in the future, was left by a killed bridge. */
const STALE_LOCK_MS = 3_000;
/** Windows returns EPERM/EACCES/EBUSY when another process (a reader, antivirus, or a lock being unlinked) briefly holds the target open. */
const LOCK_DENIED = new Set(["EPERM", "EACCES", "EBUSY"]);
/** Tries (5 ms apart) before a denied create is taken for a folder that cannot be written. */
const DENIED_TRIES = 40;
/** Bounded backoff (< STALE_LOCK_MS) for Windows transient sharing errors on rename/read. */
const FS_RETRY_DELAYS_MS = [1, 2, 4, 8, 16, 32, 50, 50, 50, 50, 50, 50, 100, 100, 100, 100];

function retryTransientFs<T>(action: () => T): T {
  for (let attempt = 0; ; attempt++) {
    try {
      return action();
    } catch (error) {
      const code = (error as NodeJS.ErrnoException).code ?? "";
      if (!LOCK_DENIED.has(code) || attempt >= FS_RETRY_DELAYS_MS.length) throw error;
      Atomics.wait(PAUSE, 0, 0, FS_RETRY_DELAYS_MS[attempt]);
    }
  }
}

export function saveIndex(
  sessionDir: string,
  index: SessionIndex,
  rename: (from: string, to: string) => void = renameSync
): void {
  mkdirSync(sessionDir, { recursive: true });
  const target = indexPath(sessionDir);
  const tmp = `${target}.${process.pid}.tmp`;
  writeFileSync(tmp, `${JSON.stringify(sanitizeOutbound(index), null, 2)}\n`, "utf8");
  try {
    retryTransientFs(() => rename(tmp, target));
  } catch (error) {
    try {
      rmSync(tmp, { force: true });
    } catch {
      // Already removed or unreachable.
    }
    throw error;
  }
}

/**
 * Load, change and save the index while holding `<index>.lock`, so two bridges on one project
 * (two windows, or a restart overlapping the old process) never drop each other's entries.
 * The wait is bounded: past it the update runs unlocked, as it did before the lock, so a turn
 * never hangs. An index that does not parse is kept as `<index>.<time>.bad`, and one that cannot
 * be read right now is left alone and this update skipped, so neither is overwritten.
 * A change that writes many files calls `stillWorking` between them, so its lock never looks stale.
 * Returns false when the index could not be read and the update was skipped.
 */
function updateIndex(sessionDir: string, change: (index: SessionIndex, stillWorking: () => void) => boolean): boolean {
  mkdirSync(sessionDir, { recursive: true });
  const target = indexPath(sessionDir);
  const lock = `${target}.lock`;
  const deadline = Date.now() + 2 * STALE_LOCK_MS;
  let locked = false;
  let denied = 0;
  while (!locked && Date.now() < deadline) {
    try {
      closeSync(openSync(lock, "wx"));
      locked = true;
    } catch (error) {
      const code = (error as NodeJS.ErrnoException).code ?? "";
      if (code !== "EEXIST" && (!LOCK_DENIED.has(code) || ++denied > DENIED_TRIES)) break;
      try {
        if (Math.abs(Date.now() - statSync(lock).mtimeMs) > STALE_LOCK_MS) rmSync(lock, { force: true });
      } catch {
        // Released, or still being deleted: retry.
      }
      Atomics.wait(PAUSE, 0, 0, 5);
    }
  }
  try {
    let text: string | null = null;
    try {
      text = retryTransientFs(() => readFileSync(target, "utf8"));
    } catch (error) {
      if ((error as NodeJS.ErrnoException).code !== "ENOENT") return false;
    }
    const parsed = text === null ? null : parseIndex(text);
    if (text !== null && !parsed) retryTransientFs(() => renameSync(target, `${target}.${Date.now()}.bad`));
    const index = parsed ?? emptyIndex();
    const stillWorking = () => {
      try {
        if (locked) utimesSync(lock, new Date(), new Date());
      } catch {
        // Taken over as stale: the update finishes unlocked, as before the lock.
      }
    };
    if (change(index, stillWorking)) {
      stillWorking();
      saveIndex(sessionDir, index);
    }
    return true;
  } finally {
    if (locked) {
      try {
        rmSync(lock, { force: true });
      } catch {
        // Windows may still hold it for a moment; the next update treats it as stale.
      }
    }
  }
}

export function sessionKey(sessionPath: string): string {
  const name = basename(sessionPath);
  return name || resolve(sessionPath);
}

function findSessionRecord(index: SessionIndex, sessionPath: string): SessionRecord | undefined {
  const key = sessionKey(sessionPath);
  const direct = index.sessions[key];
  if (direct) return direct;
  const resolved = resolve(sessionPath);
  const byResolved = index.sessions[resolved];
  if (byResolved) return byResolved;
  for (const [storedKey, record] of Object.entries(index.sessions)) {
    if (basename(storedKey) === key) return record;
  }
  return undefined;
}

export function rememberSession(
  sessionDir: string,
  sessionPath: string,
  threadId: string,
  model?: string,
  mode?: string,
  todos?: TodoItem[] | null,
  resumeAt?: string | null
): boolean {
  const key = sessionKey(sessionPath);
  const record = {
    threadId,
    ...(model ? { model } : {}),
    ...(mode && mode !== "default" ? { mode } : {}),
    ...(todos && todos.length > 0 ? { todos } : {}),
    ...(resumeAt ? { resumeAt } : {}),
  };
  // Adapters call this on every stream event: an unchanged record takes no lock and writes nothing.
  const unchanged = (index: SessionIndex) => {
    const { updatedAt: _, ...stored } = index.sessions[key] ?? { updatedAt: "" };
    return isDeepStrictEqual(stored, record);
  };
  if (unchanged(loadIndex(sessionDir))) return true;
  return updateIndex(sessionDir, (index) => {
    if (unchanged(index)) return false;
    for (const storedKey of Object.keys(index.sessions)) {
      if (storedKey !== key && basename(storedKey) === key) delete index.sessions[storedKey];
    }
    index.sessions[key] = { ...record, updatedAt: new Date().toISOString() };
    return true;
  });
}

export function threadIdFor(sessionDir: string, sessionPath: string): string | null {
  const record = findSessionRecord(loadIndex(sessionDir), sessionPath);
  return record?.threadId || null;
}

export function sessionModeFor(sessionDir: string, sessionPath: string): string | null {
  return findSessionRecord(loadIndex(sessionDir), sessionPath)?.mode || null;
}

export function sessionResumeAtFor(sessionDir: string, sessionPath: string): string | null {
  return findSessionRecord(loadIndex(sessionDir), sessionPath)?.resumeAt || null;
}

export function sessionTodosFor(sessionDir: string, sessionPath: string): TodoItem[] | null {
  return storedTodos(findSessionRecord(loadIndex(sessionDir), sessionPath)?.todos);
}

/** A prompt as pi saves it. An image keeps only its type, so the hosts can tell an image-only prompt. */
export function userMessage(text: string, images: readonly { mimeType: string }[] = []): Record<string, unknown> {
  return { role: "user", content: [{ type: "text", text }, ...images.map(({ mimeType }) => ({ type: "image", mimeType }))] };
}

/** A pi-shaped session head so the existing history list can title the chat. */
export function writeSessionPrelude(sessionPath: string, userText: string, cwd: string, images: readonly { mimeType: string }[] = []): void {
  mkdirSync(dirname(sessionPath), { recursive: true });
  const source = sessionBackend(sessionPath);
  const header = {
    type: "session",
    version: 1,
    id: sessionKey(sessionPath),
    timestamp: new Date().toISOString(),
    cwd,
    // The backend that owns the conversation; hosts badge history rows from the file prefix.
    ...(source ? { source } : {}),
  };
  const message = { type: "message", message: userMessage(userText, images) };
  writeFileSync(sessionPath, `${JSON.stringify(sanitizeOutbound(header))}\n${JSON.stringify(sanitizeOutbound(message))}\n`, "utf8");
}

export function appendSessionMessage(sessionPath: string, message: Record<string, unknown>): void {
  const line = { type: "message", message };
  writeFileSync(sessionPath, `${JSON.stringify(sanitizeOutbound(line))}\n`, { encoding: "utf8", flag: "a" });
}

export function appendUserMessage(sessionPath: string, userText: string, images: readonly { mimeType: string }[] = []): void {
  appendSessionMessage(sessionPath, userMessage(userText, images));
}

/**
 * Bridge backends whose session files are named `<id>-<uuid>.jsonl`. `codex` and `grok` are
 * retired direct backends, kept so their old mirrors still read as another assistant's.
 */
const BRIDGE_BACKENDS = ["claude", "agy", "codex", "grok"];

/** The bridge backend that wrote a session file, or null for any other name (pi's own files). */
export function sessionBackend(sessionPath: string): string | null {
  const name = sessionPath.split(/[\\/]/).pop() ?? "";
  return BRIDGE_BACKENDS.find((id) => name.startsWith(`${id}-`)) ?? null;
}

export function foreignSessionMessage(owner: string): string {
  return `That conversation was started with another assistant (${owner}). Choose it in Settings to continue the conversation.`;
}

/** Most CLI sessions mirrored per scan (newest first). */
export const SESSION_SCAN_LIMIT = 500;
const SAFE_SESSION_ID = /^[A-Za-z0-9][A-Za-z0-9._-]{0,127}$/;

/** Same folder on disk, so `/tmp/x` and its realpath compare equal. */
function canonicalDir(path: string): string {
  try {
    return realpathSync(resolve(path));
  } catch {
    return resolve(path);
  }
}

/**
 * Mirror files for the CLI's own sessions in this project, so the history
 * list (which scans `*.jsonl`) shows them. Each row is `{sessionId, cwd,
 * title, updatedAt}` (ACP session/list, or Claude's listSessions mapped to
 * it). A row is skipped when its cwd is another folder; a row already in the
 * session index only moves its file's mtime forward to the CLI's last
 * activity, so a rescan writes nothing. An existing file is never
 * overwritten. Returns the files written.
 */
export function importListedSessions(sessionDir: string, prefix: string, rows: unknown[], projectRoot: string): string[] {
  const root = canonicalDir(projectRoot);
  const written: string[] = [];
  updateIndex(sessionDir, (index, stillWorking) => {
    const pathById = new Map(Object.entries(index.sessions).map(([path, record]) => [record.threadId, path]));
    let changed = false;
    for (const raw of rows) {
      const row = raw && typeof raw === "object" ? (raw as Record<string, unknown>) : {};
      const id = typeof row.sessionId === "string" ? row.sessionId : "";
      const cwd = typeof row.cwd === "string" ? row.cwd : "";
      if (!id || !cwd || !SAFE_SESSION_ID.test(id) || canonicalDir(cwd) !== root) continue;
      const updated = Date.parse(typeof row.updatedAt === "string" ? row.updatedAt : "");
      const known = pathById.get(id);
      if (known) {
        // Continued in a terminal since the last scan: the row moves up the list.
        const knownPath = isAbsolute(known) ? known : join(sessionDir, known);
        touchForward(knownPath, updated);
        continue;
      }
      const path = join(sessionDir, `${prefix}-${id}.jsonl`);
      pathById.set(id, path);
      // One index write per scan instead of a rememberSession call per row.
      index.sessions[sessionKey(path)] = { threadId: id, updatedAt: new Date().toISOString() };
      changed = true;
      if (existsSync(path)) continue;
      const title = typeof row.title === "string" ? row.title.trim() : "";
      writeSessionPrelude(path, title || "Untitled conversation", projectRoot);
      if (Number.isFinite(updated)) utimesSync(path, new Date(updated), new Date(updated));
      written.push(path);
      stillWorking();
    }
    return changed;
  });
  return written;
}

function touchForward(path: string, updated: number): void {
  if (!Number.isFinite(updated)) return;
  try {
    if (statSync(path).mtimeMs < updated) utimesSync(path, new Date(updated), new Date(updated));
  } catch {
    // The mirror was deleted; the index entry stays so it is not re-imported.
  }
}
