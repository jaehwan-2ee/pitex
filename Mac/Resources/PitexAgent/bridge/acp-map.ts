// Maps ACP notifications (Antigravity CLI) onto the pi RPC events
// the Mac and GTK transcript UIs already render.
//
// Protocol checked against ACP v1
// (https://agentclientprotocol.com/protocol/v1/prompt-turn) and the wire of
// `agy acp` 1.5.29: session/update variants agent_message_chunk,
// agent_thought_chunk, tool_call, tool_call_update, and plan;
// session/request_permission option kinds allow_once, allow_always,
// reject_once, reject_always. agy tool calls carry `name` (run_command,
// write_file, edit_file, ...) and capitalised arguments (CommandLine, Path, Content).
//
// The event shape follows Pitex's earlier CLI adapters, which were adapted from
// T3 Code v0.1.4 (MIT), Copyright (c) 2026 T3 Tools Inc.
// https://github.com/pingdotgg/t3code
// This file is original Pitex code.

import type { AcpProfile } from "./acp-profiles.ts";
import { markOutcome, type ApprovalAction, type ErrorCode, type ModeState } from "./adapter.ts";
import { argumentLines, bounded, capDiff, capped, cleanDetail, newTurnId, readableCard, stampTurn, unifiedDiff, type ToolDetail, type ToolKind } from "./tool-detail.ts";
import { userMessage } from "./session-index.ts";
import { todosFromAcpPlan, type TodoItem } from "./todos.ts";

export type Json = Record<string, unknown>;

export interface StreamState {
  nextContentIndex: number;
  textIndexByKey: Record<string, number>;
  thinkingIndexByKey: Record<string, number>;
  toolStarted: Record<string, true>;
  toolEnded: Record<string, true>;
  thinkingParts: string[];
  assistantText: string;
  turnOpen: boolean;
  turnId: string | null;
}

export function createStreamState(): StreamState {
  return {
    nextContentIndex: 0,
    textIndexByKey: {},
    thinkingIndexByKey: {},
    toolStarted: {},
    toolEnded: {},
    thinkingParts: [],
    assistantText: "",
    turnOpen: false,
    turnId: null,
  };
}

export interface ApprovalView {
  id: string;
  kind: "command" | "file" | "permissions";
  title: string;
  detail: string;
  toolDetail?: ToolDetail;
}

export interface PermissionOption {
  optionId: string;
  kind: string;
  name?: string;
}

export interface AcpModel {
  id: string;
  provider: string;
  name: string;
  isDefault: boolean;
  efforts: string[];
}

export interface AcpCatalog {
  models: AcpModel[];
  currentModelId: string | null;
  efforts: string[];
  currentEffort: string | null;
  /** Standard ACP config option id for session/set_config_option. */
  modelConfigId: string | null;
  effortConfigId: string | null;
  /** Permission mode config option (agy: default, accept-edits, plan). */
  modeConfigId: string | null;
  currentMode: string | null;
  /** The CLI's permission modes, from the mode config option or `modes.availableModes`. */
  modes: ModeState["options"];
}

export function emptyCatalog(): AcpCatalog {
  return {
    models: [],
    currentModelId: null,
    efforts: [],
    currentEffort: null,
    modelConfigId: null,
    effortConfigId: null,
    modeConfigId: null,
    currentMode: null,
    modes: [],
  };
}

type HistoryItem =
  | { kind: "text"; text: string }
  | { kind: "thinking"; text: string }
  | { kind: "tool"; id: string };

interface ToolRecord {
  name: string;
  args: Json;
  output: string;
  isError: boolean;
  /** A completed or failed status arrived; a call left open when the turn ended was canceled. */
  done: boolean;
  /** The typed card for a replayed transcript (`toolResult.detail`). */
  detail: ToolDetail;
}

export interface HistoryState {
  messages: Json[];
  timeline: HistoryItem[];
  tools: Record<string, ToolRecord>;
  /** The last `plan` update (live or replayed by session/load), for the checklist. */
  todos: TodoItem[] | null;
}

export function createHistory(): HistoryState {
  return { messages: [], timeline: [], tools: {}, todos: null };
}

function asObject(value: unknown): Json | null {
  return value && typeof value === "object" && !Array.isArray(value) ? (value as Json) : null;
}

function asString(value: unknown): string | null {
  return typeof value === "string" && value.length > 0 ? value : null;
}

function textEvent(kind: string, contentIndex: number, delta?: string): Json {
  const assistantMessageEvent: Json = { type: kind, contentIndex };
  if (delta !== undefined) assistantMessageEvent.delta = delta;
  return { type: "message_update", assistantMessageEvent };
}

function toolContent(text: string): Json {
  return { content: [{ type: "text", text }] };
}

function ensureTurn(state: StreamState, out: Json[]): void {
  if (state.turnOpen) return;
  state.turnOpen = true;
  state.turnId = newTurnId();
  out.push({ type: "agent_start" });
  out.push({ type: "message_start", message: { role: "assistant" } });
}

function chunkText(update: Json): string {
  const content = asObject(update.content);
  if (content && typeof content.text === "string") return content.text;
  if (typeof update.content === "string") return update.content;
  return "";
}

function commandText(tool: Json): string {
  // agy puts the input in `args`, `rawInput`, or both.
  const raw = tool.rawInput ?? tool.args;
  if (typeof raw === "string") return raw;
  if (Array.isArray(raw)) {
    return raw.filter((part): part is string => typeof part === "string" && part.length > 0).join(" ");
  }
  const obj = asObject(raw);
  if (!obj) return "";
  if (typeof obj.CommandLine === "string") return obj.CommandLine;
  if (Array.isArray(obj.command)) {
    return obj.command.filter((part): part is string => typeof part === "string" && part.length > 0).join(" ");
  }
  if (typeof obj.command === "string") {
    const args = Array.isArray(obj.args)
      ? obj.args.filter((part): part is string => typeof part === "string" && part.length > 0)
      : [];
    return [obj.command, ...args].join(" ");
  }
  return "";
}

function locationText(tool: Json): string {
  if (!Array.isArray(tool.locations)) return "";
  return tool.locations
    .map((location) => asString(asObject(location)?.path) ?? "")
    .filter(Boolean)
    .join("\n");
}

function contentBlocksText(value: unknown): string {
  if (!Array.isArray(value)) return "";
  return value
    .map((block) => {
      const row = asObject(block);
      if (!row) return "";
      if (row.type === "content") return chunkText({ content: row.content });
      if (row.type === "diff") {
        const path = asString(row.path) ?? "";
        const next = typeof row.newText === "string" ? row.newText : "";
        return [path, next].filter(Boolean).join("\n");
      }
      if (row.type === "terminal") {
        const id = asString(row.terminalId);
        return id ? `terminal ${id}` : "";
      }
      return "";
    })
    .filter(Boolean)
    .join("\n");
}

function rawOutputText(value: unknown): string {
  if (typeof value === "string") return value;
  if (typeof value === "number" || typeof value === "boolean") return String(value);
  if (value && typeof value === "object") {
    try {
      return JSON.stringify(value);
    } catch {
      return "";
    }
  }
  return "";
}

function wholeOutputText(update: Json): string {
  return [contentBlocksText(update.content), rawOutputText(update.rawOutput)].filter(Boolean).join("\n");
}

function toolOutputText(update: Json): string {
  return bounded(wholeOutputText(update), 8_000);
}

function toolName(update: Json): string {
  const name = asString(update.name);
  // agy names (run_command, write_file, view_file, ...) become the pi names the cards know.
  const raw = asObject(update.rawInput) ?? asObject(update.args);
  if (typeof raw?.CommandLine === "string") return "bash";
  if (name && typeof raw?.Path === "string") {
    if (update.kind === "read") return "read";
    if (update.kind === "edit") return name === "write_file" ? "write" : "edit";
  }
  if (name) return name;
  switch (update.kind) {
    case "execute":
      return "bash";
    case "edit":
    case "delete":
    case "move":
      return "edit";
    case "read":
      return "read";
    case "search":
      return "search";
    case "fetch":
      return "fetch";
    case "think":
      return "think";
    default:
      return "tool";
  }
}

function toolArgs(update: Json): Json {
  const raw = asObject(update.rawInput) ?? asObject(update.args);
  if (raw && (typeof raw.command === "string" || typeof raw.path === "string" || Array.isArray(raw.command))) {
    return raw;
  }
  const command = commandText(update);
  if (command) return { command };
  const path =
    asString(raw?.Path) ?? asString(asObject(Array.isArray(update.locations) ? update.locations[0] : null)?.path);
  if (path) return { path };
  if (raw) return raw;
  const title = asString(update.title);
  return title ? { title } : {};
}

// agy tool names; other agents fall back to the ACP `kind`.
const AGY_TOOL_KINDS: Record<string, ToolKind> = {
  run_command: "shell",
  write_file: "write",
  create_file: "write",
  write_to_file: "write",
  edit_file: "edit",
  replace_file_content: "edit",
  multi_replace_file_content: "edit",
  view_file: "read",
  read_file: "read",
  grep_search: "search",
  find_by_name: "search",
  codebase_search: "search",
  search_web: "search",
  read_url_content: "fetch",
  // agy 1.5 runs a subagent as one call; ACP reports none of its own calls and no parent id.
  invoke_subagent: "sub_agent",
};

const ACP_KINDS: Record<string, ToolKind> = {
  execute: "shell",
  read: "read",
  edit: "edit",
  delete: "edit",
  move: "edit",
  search: "search",
  fetch: "fetch",
  think: "think",
};

const ACP_PATH_KEYS = ["Path", "AbsolutePath", "TargetFile", "File", "path", "file_path", "filePath"] as const;
const ACP_EDIT_TOOLS = new Set(["edit_file", "replace_file_content", "multi_replace_file_content"]);
const ACP_WRITE_TOOLS = new Set(["write_file", "create_file", "write_to_file"]);
/** Arguments of a shell tool that do not change what its command does (mirrors Claude's SHELL_NOTES). */
const ACP_SHELL_NOTES = new Set([
  "WaitMsBeforeAsync",
  "NotificationTimeoutSeconds",
  "toolSummary",
  "description",
  "Description",
  "timeout",
  "timeout_ms",
]);
const CHUNK_RENDERED_KEYS = new Set([
  "TargetContent",
  "ReplacementContent",
  "AllowMultiple",
  "ReplaceAll",
  "replace_all",
  "replaceAll",
  "allowMultiple",
  "StartLine",
  "EndLine",
  "startLine",
  "endLine",
]);

function firstString(raw: Json | null, keys: readonly string[]): string | undefined {
  for (const key of keys) {
    const value = asString(raw?.[key]);
    if (value) return value;
  }
  return undefined;
}

function firstNumber(raw: Json | null, keys: readonly string[]): number | undefined {
  for (const key of keys) {
    const value = raw?.[key];
    if (typeof value === "number" && Number.isFinite(value)) return value;
  }
  return undefined;
}

function diffBlocksOf(update: Json): Json[] {
  return Array.isArray(update.content)
    ? update.content
        .map((block) => asObject(block))
        .filter((block): block is Json => block?.type === "diff" && typeof block.newText === "string")
    : [];
}

/** Every distinct file path named across rawInput/args, locations, and content diff blocks, in order. */
function touchedPaths(update: Json, diffBlocks: Json[]): string[] {
  const raw = asObject(update.rawInput) ?? asObject(update.args);
  const paths: string[] = [];
  const add = (value: unknown) => {
    const path = asString(value);
    if (path && !paths.includes(path)) paths.push(path);
  };
  if (raw) {
    for (const key of ACP_PATH_KEYS) add(raw[key]);
  }
  if (Array.isArray(update.locations)) {
    for (const location of update.locations) add(asObject(location)?.path);
  }
  for (const block of diffBlocks) add(block.path);
  return paths;
}

function isReplaceAll(raw: Json | null): boolean {
  return (
    raw?.ReplaceAll === true ||
    raw?.AllowMultiple === true ||
    raw?.replace_all === true ||
    raw?.replaceAll === true ||
    raw?.allowMultiple === true
  );
}

function hasReplaceAll(raw: Json | null): boolean {
  if (!raw) return false;
  if (isReplaceAll(raw)) return true;
  if (Array.isArray(raw.ReplacementChunks)) {
    return raw.ReplacementChunks.some((chunk) => isReplaceAll(asObject(chunk)));
  }
  return false;
}

function lineRange(raw: Json | null): string {
  const start = firstNumber(raw, ["StartLine", "startLine", "line"]);
  const end = firstNumber(raw, ["EndLine", "endLine"]);
  if (start === undefined && end === undefined) return "";
  if (start !== undefined && end !== undefined) return ` (lines ${start}-${end})`;
  if (start !== undefined) return ` (from line ${start})`;
  return ` (to line ${end})`;
}

/** Renders `multi_replace_file_content`'s `ReplacementChunks` with per-chunk scope lines (mirrors Claude MultiEdit). */
function chunkedDiff(chunks: unknown): { diff: string; complete: boolean } | null {
  if (!Array.isArray(chunks) || chunks.length === 0) return null;
  const rows = chunks.map(asObject);
  if (rows.some((row) => !row || typeof row.TargetContent !== "string" || typeof row.ReplacementContent !== "string")) {
    return null;
  }
  const valid = rows as Json[];
  const all = valid.flatMap((row, index) => (isReplaceAll(row) ? [index + 1] : []));
  const summary = all.length ? `Replace all in edits ${all.join(", ")}` : "All edits replace once";
  const lines = [`\\ ${valid.length} edits. ${summary}.`];
  let complete = true;
  for (const [index, row] of valid.entries()) {
    if (Object.keys(row).some((key) => !CHUNK_RENDERED_KEYS.has(key))) complete = false;
    const scope = isReplaceAll(row) ? "Replace all occurrences" : "Replace once";
    const diff = unifiedDiff(row.TargetContent as string, row.ReplacementContent as string);
    if (!diff) complete = false;
    lines.push(`\\ Edit ${index + 1}: ${scope}${lineRange(row)}`);
    if (diff) lines.push(diff);
  }
  return { diff: lines.join("\n"), complete };
}

/** Scope headers for `ReplacementChunks` when attached `content` diff blocks already supply the hunks. */
function chunkScopeHeaders(chunks: unknown): string[] {
  if (!Array.isArray(chunks) || chunks.length === 0) return [];
  const rows = chunks.map(asObject).filter((row): row is Json => row !== null);
  if (rows.length === 0) return [];
  const all = rows.flatMap((row, index) => (isReplaceAll(row) ? [index + 1] : []));
  const summary = all.length ? `Replace all in edits ${all.join(", ")}` : "All edits replace once";
  const lines = [`\\ ${rows.length} edits. ${summary}.`];
  for (const [index, row] of rows.entries()) {
    const scope = isReplaceAll(row) ? "Replace all occurrences" : "Replace once";
    lines.push(`\\ Edit ${index + 1}: ${scope}${lineRange(row)}`);
  }
  return lines;
}

/** Typed detail for one ACP tool_call / tool_call_update (Paseo's ACP kind mapping plus agy names). */
export function acpToolDetail(update: Json): ToolDetail {
  const raw = asObject(update.rawInput) ?? asObject(update.args);
  const name = asString(update.name) ?? "";
  let kind: ToolKind = AGY_TOOL_KINDS[name] ?? ACP_KINDS[asString(update.kind) ?? ""] ?? "other";
  const diffBlocks = diffBlocksOf(update);
  const firstDiff = diffBlocks[0] ?? null;
  const paths = touchedPaths(update, diffBlocks);
  const detail: ToolDetail = {
    kind,
    // A multi-file edit names every file inside its diff headers instead of showing only the first path.
    path: paths.length === 1 ? paths[0] : undefined,
    cwd: firstString(raw, ["Cwd", "cwd"]),
    query: firstString(raw, ["Query", "query", "Pattern", "pattern", "SearchPattern"]),
    url: firstString(raw, ["Url", "url"]),
    startLine: firstNumber(raw, ["StartLine", "startLine", "line"]),
    endLine: firstNumber(raw, ["EndLine", "endLine"]),
    exitCode: firstNumber(asObject(update.rawOutput), ["exitCode", "exit_code", "ExitCode"]),
    label: asString(update.title) ?? (name || undefined),
  };
  if (kind === "shell") detail.command = commandText(update);
  if (kind === "sub_agent") {
    detail.description = firstString(raw, ["Role", "Description", "description"]);
    detail.subAgentType = firstString(raw, ["TypeName", "subagent_type"]);
    detail.label = detail.description ?? detail.subAgentType ?? detail.label;
  }
  if (diffBlocks.length > 0) {
    // agy 1.5.22+ sends one diff block per hunk for multi-hunk edit_file prompts.
    const isNewFile = diffBlocks.length === 1 && paths.length <= 1 && typeof firstDiff?.oldText !== "string";
    kind = isNewFile ? "write" : "edit";
    detail.kind = kind;
    if (diffBlocks.length === 1 && paths.length <= 1 && firstDiff) {
      detail.newText = firstDiff.newText as string;
      if (typeof firstDiff.oldText === "string") detail.oldText = firstDiff.oldText;
    }
    if (paths.length > 1) {
      const lines = [`\\ ${paths.length} files: ${paths.join(", ")}`];
      const seenPaths = new Set<string>();
      for (const block of diffBlocks) {
        const blockPath = asString(block.path);
        if (blockPath) {
          seenPaths.add(blockPath);
          lines.push(`\\ File: ${blockPath}`);
        }
        const diff = unifiedDiff(typeof block.oldText === "string" ? block.oldText : "", block.newText as string);
        if (diff) lines.push(diff);
      }
      for (const path of paths) {
        if (!seenPaths.has(path)) lines.push(`\\ File: ${path} (no diff provided)`);
      }
      detail.diff = lines.join("\n");
    } else {
      const diffs = diffBlocks
        .map((block) => unifiedDiff(typeof block.oldText === "string" ? block.oldText : "", block.newText as string))
        .filter(Boolean);
      if (diffs.length > 0) detail.diff = diffs.join("\n");
    }
  } else if (kind === "edit" || ACP_EDIT_TOOLS.has(name)) {
    const chunked = chunkedDiff(raw?.ReplacementChunks);
    if (chunked?.diff) {
      detail.kind = "edit";
      detail.diff = chunked.diff;
    } else {
      const oldText =
        typeof raw?.Target === "string"
          ? raw.Target
          : typeof raw?.TargetContent === "string"
            ? raw.TargetContent
            : undefined;
      const newText =
        typeof raw?.Replacement === "string"
          ? raw.Replacement
          : typeof raw?.ReplacementContent === "string"
            ? raw.ReplacementContent
            : undefined;
      if (oldText !== undefined && newText !== undefined) {
        detail.kind = "edit";
        detail.oldText = oldText;
        detail.newText = newText;
        detail.diff = unifiedDiff(oldText, newText);
      }
    }
  } else if (kind === "write" || ACP_WRITE_TOOLS.has(name)) {
    const content =
      typeof raw?.Content === "string"
        ? raw.Content
        : typeof raw?.CodeContent === "string"
          ? raw.CodeContent
          : undefined;
    if (content !== undefined) {
      detail.kind = "write";
      detail.newText = content;
      detail.diff = unifiedDiff("", content);
    }
  }
  if (diffBlocks.length === 0 && paths.length > 1 && detail.diff) {
    detail.diff = `\\ ${paths.length} files: ${paths.join(", ")}\n${detail.diff}`;
  }
  return cleanDetail(detail);
}

/** The input of a tool agy does not run itself (an MCP server's), or null. */
function foreignInput(tool: Json): Json | null {
  const name = asString(tool.name);
  if (!name || AGY_TOOL_KINDS[name]) return null;
  return asObject(tool.rawInput) ?? asObject(tool.args);
}

function isBuiltinShell(tool: Json): boolean {
  const name = asString(tool.name);
  return name === "run_command" || (!name && asString(tool.kind) === "execute");
}

function isBuiltinFileEdit(tool: Json): boolean {
  const name = asString(tool.name);
  const rawKind = asString(tool.kind);
  if (rawKind === "delete" || rawKind === "move") return false;
  return (name !== null && (ACP_EDIT_TOOLS.has(name) || ACP_WRITE_TOOLS.has(name))) || (!name && rawKind === "edit");
}

/** Extra arguments on a shell call not shown by the shell card (`Env`, `IsDaemon`, etc.). */
function extraShellInput(tool: Json): Json {
  const raw = asObject(tool.rawInput) ?? asObject(tool.args);
  if (!raw) return {};
  const rendered = new Set<string>();
  if (typeof raw.CommandLine === "string") rendered.add("CommandLine");
  else if (Array.isArray(raw.command)) rendered.add("command");
  else if (typeof raw.command === "string") {
    rendered.add("command");
    if (Array.isArray(raw.args) && raw.args.every((part) => typeof part === "string" && part.length > 0)) {
      rendered.add("args");
    }
  }
  if (typeof raw.Cwd === "string") rendered.add("Cwd");
  else if (typeof raw.cwd === "string") rendered.add("cwd");
  const out: Json = {};
  for (const [key, value] of Object.entries(raw)) {
    if (rendered.has(key) || ACP_SHELL_NOTES.has(key)) continue;
    out[key] = value;
  }
  return out;
}

/** Extra arguments on an edit/write call not shown by its diff card. */
function extraFileInput(tool: Json, detail: ToolDetail): Json {
  const raw = asObject(tool.rawInput) ?? asObject(tool.args);
  if (!raw) return {};
  const rendered = new Set<string>();
  for (const key of ACP_PATH_KEYS) {
    if (asString(raw[key])) rendered.add(key);
  }
  const name = asString(tool.name) ?? "";
  if (detail.kind === "write" || ACP_WRITE_TOOLS.has(name)) {
    if (typeof raw.Content === "string") rendered.add("Content");
    else if (typeof raw.CodeContent === "string") rendered.add("CodeContent");
    if (typeof raw.Overwrite === "boolean") rendered.add("Overwrite");
  } else {
    if (Array.isArray(raw.ReplacementChunks) && chunkedDiff(raw.ReplacementChunks)?.complete) {
      rendered.add("ReplacementChunks");
    } else {
      if (typeof raw.Target === "string") rendered.add("Target");
      else if (typeof raw.TargetContent === "string") rendered.add("TargetContent");
      if (typeof raw.Replacement === "string") rendered.add("Replacement");
      else if (typeof raw.ReplacementContent === "string") rendered.add("ReplacementContent");
    }
    for (const key of ["ReplaceAll", "AllowMultiple", "replace_all", "replaceAll", "allowMultiple"]) {
      if (typeof raw[key] === "boolean") rendered.add(key);
    }
    for (const key of ["StartLine", "EndLine", "startLine", "endLine", "line"]) {
      if (typeof raw[key] === "number" && Number.isFinite(raw[key])) rendered.add(key);
    }
  }
  const out: Json = {};
  for (const [key, value] of Object.entries(raw)) {
    if (rendered.has(key)) continue;
    out[key] = value;
  }
  return out;
}

/** Recursively sorts object keys so equivalent JSON inputs serialize identically. */
function canonical(value: unknown): unknown {
  if (Array.isArray(value)) return value.map(canonical);
  if (value && typeof value === "object") {
    const out: Json = {};
    for (const key of Object.keys(value as Json).sort()) {
      const entry = (value as Json)[key];
      if (entry !== undefined) out[key] = canonical(entry);
    }
    return out;
  }
  return value;
}

function approvalShape(tool: Json): { kind: ApprovalView["kind"]; title: string } {
  const kind = asString(tool.kind);
  if (kind === "execute" || commandText(tool)) return { kind: "command", title: "Run command" };
  if (kind === "delete") return { kind: "file", title: "Delete files" };
  if (kind === "move") return { kind: "file", title: "Move files" };
  if (kind === "edit") return { kind: "file", title: "Edit files" };
  return { kind: "permissions", title: asString(tool.title) || "Allow action" };
}

function appendText(state: StreamState, key: string, delta: string, out: Json[]): void {
  if (!delta) return;
  ensureTurn(state, out);
  let index = state.textIndexByKey[key];
  if (index === undefined) {
    index = state.nextContentIndex++;
    state.textIndexByKey[key] = index;
    out.push(textEvent("text_start", index));
  }
  state.assistantText += delta;
  out.push(textEvent("text_delta", index, delta));
}

function appendThinking(state: StreamState, key: string, delta: string, out: Json[]): void {
  if (!delta) return;
  ensureTurn(state, out);
  let index = state.thinkingIndexByKey[key];
  if (index === undefined) {
    index = state.nextContentIndex++;
    state.thinkingIndexByKey[key] = index;
    out.push(textEvent("thinking_start", index));
  }
  state.thinkingParts.push(delta);
  out.push(textEvent("thinking_delta", index, delta));
}

function startTool(state: StreamState, id: string, update: Json, out: Json[]): void {
  if (state.toolStarted[id]) return;
  state.toolStarted[id] = true;
  // Text after this call is a new segment (a new row on the hosts), also when the chunks name no message.
  state.textIndexByKey = {};
  state.thinkingIndexByKey = {};
  state.assistantText = "";
  state.thinkingParts = [];
  ensureTurn(state, out);
  out.push({
    type: "tool_execution_start",
    toolCallId: id,
    toolName: toolName(update),
    args: toolArgs(update),
    detail: acpToolDetail(update),
    status: "running",
  });
}

function updateTool(state: StreamState, id: string, update: Json, out: Json[]): void {
  const text = toolOutputText(update);
  if (!text) return;
  startTool(state, id, update, out);
  out.push({
    type: "tool_execution_update",
    toolCallId: id,
    partialResult: toolContent(text),
    detail: acpToolDetail(update),
    status: "running",
  });
}

function endTool(state: StreamState, id: string, update: Json, failed: boolean, out: Json[]): void {
  if (state.toolEnded[id]) return;
  startTool(state, id, update, out);
  state.toolEnded[id] = true;
  out.push({
    type: "tool_execution_end",
    toolCallId: id,
    isError: failed,
    result: toolContent(toolOutputText(update)),
    detail: acpToolDetail(update),
    status: failed ? "failed" : "completed",
  });
}

/**
 * Project one `session/update` payload into pi events.
 * Unknown `sessionUpdate` values produce nothing so a newer CLI can add
 * notifications without breaking the transcript.
 */
export function mapSessionUpdate(update: Json, state: StreamState): Json[] {
  return stampTurn(mapUpdate(update, state), state.turnId);
}

function mapUpdate(update: Json, state: StreamState): Json[] {
  const out: Json[] = [];
  const sessionUpdate = asString(update.sessionUpdate) ?? "";
  switch (sessionUpdate) {
    case "agent_message_chunk":
      appendText(state, asString(update.messageId) ?? "assistant", chunkText(update), out);
      return out;
    case "agent_thought_chunk":
      appendThinking(state, asString(update.messageId) ?? "thought", chunkText(update), out);
      return out;
    case "tool_call":
    case "tool_call_update": {
      const id = asString(update.toolCallId);
      if (!id) return out;
      const status = asString(update.status) ?? (sessionUpdate === "tool_call" ? "pending" : "");
      if (status === "completed") endTool(state, id, update, false, out);
      else if (status === "failed") endTool(state, id, update, true, out);
      else {
        startTool(state, id, update, out);
        updateTool(state, id, update, out);
      }
      return out;
    }
    case "plan":
      // Every plan update is the whole list (ACP v1 agent-plan).
      out.push({ type: "todo_update", items: todosFromAcpPlan(update) });
      return out;
    default:
      return out;
  }
}

/** Close the open pi turn. `stopReason` is the ACP prompt result. */
export function closeTurn(state: StreamState, stopReason: string | null, errorMessage?: string, code?: ErrorCode): Json[] {
  const out: Json[] = [];
  ensureTurn(state, out);
  // A call still open when the turn closes was cut off: abort, cancel, or an early end.
  for (const id of Object.keys(state.toolStarted)) {
    if (state.toolEnded[id]) continue;
    state.toolEnded[id] = true;
    out.push({
      type: "tool_execution_end",
      toolCallId: id,
      isError: true,
      result: toolContent(""),
      status: "canceled",
    });
  }
  const failed = stopReason === "cancelled" || stopReason === "refusal";
  // pi's message_end is the last message: the text since the last tool, which the hosts already streamed.
  const content: Json[] = [];
  const thinking = state.thinkingParts.join("");
  if (thinking) content.push({ type: "thinking", thinking });
  if (state.assistantText) content.push({ type: "text", text: state.assistantText });
  const assistant: Json = {
    role: "assistant",
    stopReason: failed ? "error" : "stop",
    content,
  };
  const message = errorMessage || (stopReason === "cancelled" ? "The turn was cancelled." : stopReason === "refusal" ? "The CLI refused the turn." : "");
  if (message && failed) assistant.errorMessage = message;
  out.push({ type: "message_end", message: assistant });
  out.push({ type: "turn_end" });
  const agentEnd: Json = { type: "agent_end" };
  if (failed) agentEnd.messages = [assistant];
  markOutcome(agentEnd, stopReason === "cancelled" ? "canceled" : failed ? "failed" : "completed", message, code);
  out.push(agentEnd);
  state.turnOpen = false;
  state.assistantText = "";
  state.thinkingParts = [];
  state.textIndexByKey = {};
  state.thinkingIndexByKey = {};
  state.toolStarted = {};
  state.toolEnded = {};
  return stampTurn(out, state.turnId);
}

export function approvalFromPermission(id: string | number, params: Json, agentName = "The agent"): ApprovalView {
  const tool = asObject(params.toolCall) ?? {};
  const shape = approvalShape(tool);
  const title = asString(tool.title);
  const name = asString(tool.name);
  const raw = asObject(tool.rawInput) ?? asObject(tool.args);
  const command = commandText(tool);
  const toolDetail = acpToolDetail(tool);
  const foreign = foreignInput(tool);
  const builtinShell = isBuiltinShell(tool);
  const builtinFile = isBuiltinFileEdit(tool);
  const diffBlocks = diffBlocksOf(tool);

  // Enrich edit/write approval diffs with explicit scope or overwrite headers (mirroring Claude R13M-15).
  if (builtinFile && toolDetail.diff) {
    const headers: string[] = [];
    const isWrite = toolDetail.kind === "write" || (name !== null && ACP_WRITE_TOOLS.has(name));
    const hasChunkHeaders =
      diffBlocks.length === 0 && Boolean(raw && Array.isArray(raw.ReplacementChunks) && chunkedDiff(raw.ReplacementChunks));
    if (isWrite) {
      if (typeof raw?.Overwrite === "boolean") {
        headers.push(raw.Overwrite ? "\\ Overwrite existing file" : "\\ Create new file");
      }
    } else if (toolDetail.kind === "edit" && !hasChunkHeaders) {
      const chunkHeaders = diffBlocks.length > 0 ? chunkScopeHeaders(raw?.ReplacementChunks) : [];
      if (chunkHeaders.length > 0) {
        headers.push(...chunkHeaders);
      } else {
        const scope = isReplaceAll(raw) ? "Replace all occurrences" : "Replace once";
        headers.push(`\\ ${scope}${lineRange(raw)}`);
      }
    }
    if (headers.length > 0) {
      const lines = toolDetail.diff.split("\n");
      if (lines[0]?.startsWith("\\ ") && /^\d+ files?: /.test(lines[0].slice(2))) {
        toolDetail.diff = capDiff([lines[0], ...headers, ...lines.slice(1)].join("\n"));
      } else {
        toolDetail.diff = capDiff([...headers, toolDetail.diff].join("\n"));
      }
    }
  }

  const extraShell = builtinShell ? extraShellInput(tool) : null;
  const extraFile = builtinFile ? extraFileInput(tool, toolDetail) : null;
  const hasExtraShell = extraShell !== null && Object.keys(extraShell).length > 0;
  const hasExtraFile = extraFile !== null && Object.keys(extraFile).length > 0;
  const fileNeedsFallback = shape.kind === "file" && (!builtinFile || !toolDetail.diff || hasExtraFile);

  let given: string[];
  if (foreign) {
    given = [`tool: ${name}`, ...argumentLines(foreign)];
  } else if (builtinShell) {
    given = hasExtraShell ? argumentLines(extraShell) : [];
  } else if (fileNeedsFallback) {
    given = raw ? argumentLines(raw) : [];
  } else if (shape.kind === "permissions") {
    given = raw ? argumentLines(raw) : [];
  } else {
    given = [];
  }

  const paths = touchedPaths(tool, diffBlocks);
  const pathText = locationText(tool) || (shape.kind === "file" ? paths.join("\n") : "");
  const detail = [
    command,
    command ? toolDetail.cwd : "",
    pathText,
    title && title !== shape.title && title !== command ? title : "",
    ...given,
    capped(wholeOutputText(tool)),
  ]
    .filter(Boolean)
    .join("\n");
  // Hosts render shell cards with command+cwd only and file cards with path+diff only;
  // drop toolDetail whenever unrendered fields exist so the host shows `detail` in full.
  const partial =
    (toolDetail.kind === "shell" && given.length > 0) ||
    ((toolDetail.kind === "edit" || toolDetail.kind === "write") && (!builtinFile || hasExtraFile));
  return readableCard({
    id: String(id),
    kind: shape.kind,
    title: shape.title,
    detail: detail || `${agentName} wants to use a tool.`,
    ...(toolDetail.kind !== "other" && !partial ? { toolDetail } : {}),
  });
}

const ACTION_KINDS: Record<string, Pick<ApprovalAction, "behavior" | "variant" | "label">> = {
  allow_once: { behavior: "allow", variant: "primary", label: "Allow once" },
  allow_always: { behavior: "allow", variant: "secondary", label: "Always allow" },
  reject_once: { behavior: "deny", variant: "danger", label: "Deny" },
  reject_always: { behavior: "deny", variant: "danger", label: "Always deny" },
};

/**
 * Card buttons for session/request_permission, one per option kind the agent
 * offered (the id is the kind; the answer maps it back to that optionId).
 * `sessionAlways` adds Pitex's session-only "always_allow" when the agent
 * offers no allow_always of its own (agy).
 */
export function permissionActions(options: PermissionOption[], sessionAlways: boolean): ApprovalAction[] {
  const actions: ApprovalAction[] = [];
  for (const kind of Object.keys(ACTION_KINDS)) {
    const option = options.find((item) => item.kind === kind);
    if (!option) continue;
    const shape = ACTION_KINDS[kind];
    actions.push({ id: kind, ...shape, label: option.name?.trim() || shape.label });
  }
  if (sessionAlways && !options.some((option) => option.kind === "allow_always")) {
    actions.splice(1, 0, { id: "always_allow", label: "Always allow (this chat)", behavior: "allow", variant: "secondary" });
  }
  return actions;
}

/** The ACP result for a card button: the offered option of that kind, else the legacy decision. */
export function permissionResultForAction(actionId: string | undefined, decision: string | undefined, options: PermissionOption[]): Json {
  const match = actionId ? options.find((option) => option.kind === actionId) : undefined;
  if (match) return { outcome: { outcome: "selected", optionId: match.optionId } };
  return permissionResult(actionId === "always_allow" ? "always_allow" : decision, options);
}

/**
 * Same tool, ACP kind, command (in the same folder) or paths, plus canonicalized
 * arguments for unnamed/foreign/non-edit tools and any unrendered extra fields.
 * Keys the session-only "Always allow" fallback. Empty when the request names
 * none of these, so one grant can never cover every call of a tool.
 */
export function approvalKey(params: Json): string {
  const tool = asObject(params.toolCall) ?? {};
  const name = asString(tool.name) ?? "";
  const kind = asString(tool.kind) ?? "";
  const command = commandText(tool);
  const toolDetail = acpToolDetail(tool);
  const paths = touchedPaths(tool, diffBlocksOf(tool));
  const raw = tool.rawInput ?? tool.args;
  const hasRaw =
    raw !== undefined &&
    raw !== null &&
    (typeof raw !== "object" || Array.isArray(raw) || Object.keys(raw as Json).length > 0);
  if (!command && paths.length === 0 && !hasRaw) return "";

  const path = paths.join("\n");
  const cwd = toolDetail.cwd ?? "";
  const rawObj = asObject(raw);

  if (isBuiltinShell(tool)) {
    const extra = extraShellInput(tool);
    const extraPart = Object.keys(extra).length > 0 ? [canonical(extra)] : hasRaw && !rawObj && !command ? [canonical(raw)] : [];
    return JSON.stringify([toolName(tool), name, kind, command, path, cwd, ...extraPart]);
  }
  if (isBuiltinFileEdit(tool)) {
    const extra = extraFileInput(tool, toolDetail);
    const scope = hasReplaceAll(rawObj) ? "all" : "";
    const extraPart = Object.keys(extra).length > 0 ? [canonical(extra)] : hasRaw && !rawObj ? [canonical(raw)] : [];
    return JSON.stringify([toolName(tool), name, kind, command, path, cwd, scope, ...extraPart]);
  }
  return JSON.stringify([toolName(tool), name, kind, command, path, cwd, hasRaw ? canonical(raw) : null]);
}

export function permissionOptions(params: Json): PermissionOption[] {
  const options = Array.isArray(params.options) ? params.options : [];
  const parsed: PermissionOption[] = [];
  for (const raw of options) {
    const row = asObject(raw);
    const optionId = asString(row?.optionId);
    const kind = asString(row?.kind);
    if (!optionId || !kind) continue;
    const name = asString(row?.name);
    parsed.push(name ? { optionId, kind, name } : { optionId, kind });
  }
  return parsed;
}

export type ApprovalDecision = "approve" | "deny" | "always_allow";

export function normalizeDecision(decision: string | undefined): ApprovalDecision {
  if (decision === "approve" || decision === "always_allow" || decision === "deny") return decision;
  return "deny";
}

/**
 * ACP permission result. The selected `optionId` is one the agent offered.
 * `allow_always` is preferred for "Always allow"; `allow_once` is the
 * fallback when the agent did not offer a remembered grant. A deny with no
 * reject option becomes `cancelled`, which ACP defines as "do not run it".
 */
export function permissionResult(decision: string | undefined, options: PermissionOption[]): Json {
  const choice = normalizeDecision(decision);
  const order =
    choice === "approve"
      ? ["allow_once", "allow_always"]
      : choice === "always_allow"
        ? ["allow_always", "allow_once"]
        : ["reject_once", "reject_always"];
  for (const kind of order) {
    const match = options.find((option) => option.kind === kind);
    if (match) return { outcome: { outcome: "selected", optionId: match.optionId } };
  }
  return { outcome: { outcome: "cancelled" } };
}

export function cancelledPermission(): Json {
  return { outcome: { outcome: "cancelled" } };
}

function addModel(catalog: AcpCatalog, model: AcpModel): void {
  const existing = catalog.models.find((item) => item.id === model.id);
  if (!existing) {
    catalog.models.push(model);
    return;
  }
  if (model.name && model.name !== model.id) existing.name = model.name;
  if (model.efforts.length > 0) existing.efforts = model.efforts;
  if (model.isDefault) existing.isDefault = true;
}

function selectValues(options: unknown): { value: string; name: string }[] {
  if (!Array.isArray(options)) return [];
  const values: { value: string; name: string }[] = [];
  for (const raw of options) {
    const row = asObject(raw);
    if (!row) continue;
    if (Array.isArray(row.options)) {
      values.push(...selectValues(row.options));
      continue;
    }
    const value = asString(row.value) ?? asString(row.id) ?? asString(row.modelId);
    if (!value) continue;
    values.push({ value, name: asString(row.name) ?? asString(row.label) ?? value });
  }
  return values;
}

function absorbConfigOptions(options: unknown, catalog: AcpCatalog, provider: string): void {
  if (!Array.isArray(options)) return;
  for (const raw of options) {
    const row = asObject(raw);
    if (!row) continue;
    const category = asString(row.category);
    const id = asString(row.id);
    if (category === "model" || id === "model") {
      if (id) catalog.modelConfigId = id;
      const current = typeof row.currentValue === "string" ? row.currentValue : null;
      for (const option of selectValues(row.options)) {
        addModel(catalog, {
          id: option.value,
          provider,
          name: option.name,
          isDefault: option.value === current,
          efforts: [],
        });
      }
      if (current) catalog.currentModelId = current;
    }
    if (category === "thought_level" && id) {
      catalog.effortConfigId = id;
      catalog.efforts = selectValues(row.options).map((option) => option.value);
      if (typeof row.currentValue === "string") catalog.currentEffort = row.currentValue;
    }
    if (category === "mode" && id) {
      catalog.modeConfigId = id;
      if (typeof row.currentValue === "string") catalog.currentMode = row.currentValue;
      catalog.modes = selectValues(row.options).map((option) => ({ id: option.value, label: option.name }));
    }
  }
}

/**
 * Models and reasoning efforts from initialize, session/new, or a config reply.
 * Only config options are read: agy's `models.availableModels` folds the effort
 * into the id (`gemini-4-neon-high`) and would mix two id schemes.
 */
export function catalogFromAcp(payload: unknown, profile: Pick<AcpProfile, "id">): AcpCatalog {
  const catalog = emptyCatalog();
  const root = asObject(payload);
  if (!root) return catalog;
  const provider = profile.id;
  absorbConfigOptions(root.configOptions, catalog, provider);
  const modes = asObject(root.modes);
  if (!catalog.currentMode && asString(modes?.currentModeId)) catalog.currentMode = asString(modes?.currentModeId);
  if (asString(root.currentModeId)) catalog.currentMode = asString(root.currentModeId);
  const availableModes = modes?.availableModes;
  if (catalog.modes.length === 0 && Array.isArray(availableModes)) {
    catalog.modes = availableModes.flatMap((raw) => {
      const row = asObject(raw);
      const id = asString(row?.id);
      return id ? [{ id, label: asString(row?.name) ?? id }] : [];
    });
  }
  return catalog;
}

export function visibleModels(models: AcpModel[]): { id: string; provider: string; name: string }[] {
  return models.map(({ id, provider, name }) => ({ id, provider, name }));
}

function appendTimelineText(history: HistoryState, kind: "text" | "thinking", delta: string): void {
  if (!delta) return;
  const last = history.timeline[history.timeline.length - 1];
  if (last && last.kind === kind) {
    last.text += delta;
    return;
  }
  history.timeline.push({ kind, text: delta });
}

function commitTimeline(history: HistoryState): void {
  if (history.timeline.length === 0) return;
  const blocks: Json[] = [];
  const results: Json[] = [];
  for (const item of history.timeline) {
    if (item.kind === "thinking" && item.text) blocks.push({ type: "thinking", thinking: item.text });
    if (item.kind === "text" && item.text) blocks.push({ type: "text", text: item.text });
    if (item.kind === "tool") {
      const tool = history.tools[item.id];
      if (!tool) continue;
      blocks.push({ type: "toolCall", id: item.id, name: tool.name, arguments: tool.args });
      results.push({
        role: "toolResult",
        toolCallId: item.id,
        toolName: tool.name,
        isError: tool.isError || !tool.done,
        content: [{ type: "text", text: tool.output }],
        detail: tool.detail,
        status: tool.isError ? "failed" : tool.done ? "completed" : "canceled",
      });
    }
  }
  if (blocks.length > 0) history.messages.push({ role: "assistant", content: blocks });
  history.messages.push(...results);
  history.timeline = [];
  history.tools = {};
}

export function pushUserMessage(history: HistoryState, text: string, images: readonly { mimeType: string }[] = []): void {
  if (!text) return;
  commitTimeline(history);
  history.messages.push(userMessage(text, images));
}

function rememberTool(history: HistoryState, update: Json): void {
  const id = asString(update.toolCallId);
  if (!id) return;
  const output = toolOutputText(update);
  const failed = update.status === "failed";
  const done = failed || update.status === "completed";
  const existing = history.tools[id];
  const detail = acpToolDetail(update);
  if (!existing) {
    history.tools[id] = { name: toolName(update), args: toolArgs(update), output, isError: failed, done, detail };
    history.timeline.push({ kind: "tool", id });
    return;
  }
  // The hosts' live merge: later fields fill in, and an untyped detail never replaces a typed one.
  existing.detail =
    detail.kind === "other" && existing.detail.kind !== "other"
      ? { ...detail, ...existing.detail }
      : { ...existing.detail, ...detail };
  if (output) existing.output = output;
  if (failed) existing.isError = true;
  if (update.status === "completed") existing.isError = false;
  if (done) existing.done = true;
  if (asString(update.name)) existing.name = toolName(update);
  const args = toolArgs(update);
  if (Object.keys(args).length > 0) existing.args = args;
}

/** Fold one session update into the `get_messages` transcript. */
export function recordSessionUpdate(history: HistoryState, update: Json): void {
  switch (update.sessionUpdate) {
    case "user_message_chunk": {
      const text = chunkText(update);
      if (!text) return;
      commitTimeline(history);
      const last = history.messages[history.messages.length - 1];
      if (last && last.role === "user") {
        const content = Array.isArray(last.content) ? last.content : [];
        const block = asObject(content[0]);
        if (block && block.type === "text" && typeof block.text === "string") {
          block.text += text;
          return;
        }
      }
      history.messages.push({ role: "user", content: [{ type: "text", text }] });
      return;
    }
    case "agent_message_chunk":
      appendTimelineText(history, "text", chunkText(update));
      return;
    case "agent_thought_chunk":
      appendTimelineText(history, "thinking", chunkText(update));
      return;
    case "tool_call":
    case "tool_call_update":
      rememberTool(history, update);
      return;
    case "plan":
      history.todos = todosFromAcpPlan(update);
      return;
    default:
      return;
  }
}

export function finishHistoryTurn(history: HistoryState): void {
  commitTimeline(history);
}

export function historyMessages(history: HistoryState): Json[] {
  if (history.timeline.length === 0) return history.messages;
  const copy = createHistory();
  copy.messages = history.messages.map((message) => structuredClone(message));
  copy.timeline = structuredClone(history.timeline);
  copy.tools = structuredClone(history.tools);
  commitTimeline(copy);
  return copy.messages;
}
