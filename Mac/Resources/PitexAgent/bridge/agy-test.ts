// Antigravity (`agy acp`) tests for the shared ACP adapter. The fake CLI
// copies the wire shapes measured against agy 1.5.29: no authenticate call,
// config options for model / thought_level / mode, --cli_dir_name settings.json
// resolution, run_command / edit_file / write_file permission requests with
// allow_once and reject_once (and diff content for edits), session/list across
// every folder, and history that replays after the session/load response.
// Run with the rest of the bridge suite: node --test Mac/Resources/PitexAgent/bridge/test.ts

import assert from "node:assert/strict";
import { spawn, type ChildProcessWithoutNullStreams } from "node:child_process";
import { EventEmitter } from "node:events";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, realpathSync, rmSync, statSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { basename, join } from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";

import { windowsSystemProgram, type AdapterHost } from "./adapter.ts";
import { AcpAdapter, AcpRpc, MAX_LINE_CHARS, cliLaunchSpec, cliSettingsRelativePath, findCli } from "./acp-adapter.ts";
import {
  approvalFromPermission,
  approvalKey,
  cancelledPermission,
  catalogFromAcp,
  closeTurn,
  createHistory,
  createStreamState,
  historyMessages,
  mapSessionUpdate,
  permissionActions,
  permissionResult,
  permissionResultForAction,
  pushUserMessage,
  recordSessionUpdate,
  visibleModels,
} from "./acp-map.ts";
import { AGY } from "./acp-profiles.ts";
import { importListedSessions, loadIndex, rememberSession, writeSessionPrelude } from "./session-index.ts";

const FAKE_AGY = `#!/usr/bin/env node
import { appendFileSync, existsSync, readFileSync } from "node:fs";
import { join } from "node:path";

const record = process.env.FAKE_RECORD;
const auth = process.env.FAKE_AUTH || "ok";
const sticky = process.env.FAKE_STICKY_MODE === "1";
const noMode = process.env.FAKE_NO_MODE === "1";
const newDelay = Number(process.env.FAKE_NEW_DELAY_MS || 0);
const noAppend = process.env.FAKE_NO_APPEND === "1";
const cliDirIndex = process.argv.indexOf("--cli_dir_name");
const cliDirArg = cliDirIndex >= 0 ? process.argv[cliDirIndex + 1] : "";
const homeDir = process.platform === "win32" ? process.env.USERPROFILE || process.env.HOME || "" : process.env.HOME || "";
const resolvedCliDir = cliDirArg ? join(homeDir, ".gemini", "antigravity-cli", cliDirArg) : "";
let toolPermission = "always-proceed";
if (resolvedCliDir && existsSync(join(resolvedCliDir, "settings.json"))) {
  try {
    const parsed = JSON.parse(readFileSync(join(resolvedCliDir, "settings.json"), "utf8"));
    if (typeof parsed.toolPermission === "string") toolPermission = parsed.toolPermission;
  } catch {}
}
appendFileSync(record, JSON.stringify({ _spawn: { argv: process.argv.slice(2), cliDir: resolvedCliDir, toolPermission } }) + "\\n");
// FAKE_SESSIONS_FILE is re-read on each session/list, so a test can add a session mid-run.
const listed = () => JSON.parse(process.env.FAKE_SESSIONS_FILE ? readFileSync(process.env.FAKE_SESSIONS_FILE, "utf8") : process.env.FAKE_SESSIONS || "[]");
const send = (value) => process.stdout.write(JSON.stringify(value) + "\\n");
let session = "";
const update = (u, sessionId = session) => send({ jsonrpc: "2.0", method: "session/update", params: { sessionId, update: u } });
const streams = {};
let mode = process.env.FAKE_START_MODE || "default";
let model = "gemini-x";
let effort = "high";
let created = 0;
let permissionId = 500;
let promptId = null;
let pendingPermission = null;
let pendingTool = null;
let late = false;

function configOptions() {
  const options = [{
    id: "model", category: "model", type: "select", currentValue: model,
    options: [{ value: "gemini-x", name: "Gemini X" }, { value: "orch", name: "Orchestrator" }],
  }];
  if (model === "gemini-x") {
    options.push({
      id: "thought_level", category: "thought_level", type: "select", currentValue: effort,
      options: [{ value: "low", name: "Low" }, { value: "high", name: "High" }],
    });
  }
  if (!noMode) options.push({
    id: "mode", category: "mode", type: "select", currentValue: mode,
    options: [{ value: "default" }, { value: "accept-edits" }, { value: "plan" }],
  });
  return options;
}

function sessionResult(sessionId) {
  return {
    sessionId,
    configOptions: configOptions(),
    models: { currentModelId: "gemini-x-high", availableModels: [{ modelId: "gemini-x-high", name: "Gemini X (High)" }] },
    modes: noMode ? undefined : { currentModeId: mode, availableModes: [{ id: "default" }, { id: "accept-edits" }, { id: "plan" }] },
  };
}

function finish(stopReason) {
  if (promptId == null) return;
  const id = promptId;
  promptId = null;
  send({ jsonrpc: "2.0", id, result: { stopReason } });
}

const runCommand = (id, status) => ({
  sessionUpdate: id === "tc-1" ? "tool_call" : "tool_call_update",
  toolCallId: "tc-1",
  name: "run_command",
  kind: "execute",
  title: "touch ran.txt",
  status,
  args: { CommandLine: "touch ran.txt" },
  rawInput: { CommandLine: "touch ran.txt", WaitMsBeforeAsync: 5000 },
});

function prompt(msg) {
  promptId = msg.id;
  session = msg.params.sessionId;
  // An agy without systemPrompt.append gets the instructions ahead of the first prompt.
  const text = msg.params.prompt.find((block) => block.type === "text").text.replace(/^Be terse\\.\\n\\n/, "");
  if (text.startsWith("fail")) {
    promptId = null;
    send({ jsonrpc: "2.0", id: msg.id, error: { code: -32603, message: "Model overloaded" } });
    return;
  }
  if (text.startsWith("slow")) {
    // Measured on agy: after the command ends, the model takes seconds to reply, and a
    // usage_update can come before any reply text.
    update({ ...runCommand("tc-1", "in_progress"), sessionUpdate: "tool_call", toolCallId: "tc-s" });
    finish("end_turn");
    setTimeout(() => {
      update({ ...runCommand("x", "completed"), toolCallId: "tc-s" });
      update({ sessionUpdate: "usage_update", used: 5, size: 100 });
    }, 50);
    setTimeout(() => {
      update({ sessionUpdate: "agent_message_chunk", content: { type: "text", text: "Late reply" } });
      update({ sessionUpdate: "usage_update", used: 10, size: 100 });
    }, 900);
    return;
  }
  if (text.startsWith("stream")) {
    // After session/cancel the updates still pending come first, then the answer (ACP).
    promptId = null;
    const { sessionId } = msg.params;
    const run = (streams[sessionId] = { left: 200, stopReason: "end_turn" });
    const timer = setInterval(() => {
      if (run.left-- > 0) {
        update({ sessionUpdate: "agent_message_chunk", content: { type: "text", text: "[" + text + "]" } }, sessionId);
        return;
      }
      clearInterval(timer);
      send({ jsonrpc: "2.0", id: 900 + msg.id, method: "session/request_permission", params: { sessionId, toolCall: runCommand("tc-1", "pending"), options: [{ optionId: "allow", kind: "allow_once" }] } });
      send({ jsonrpc: "2.0", id: msg.id, result: { stopReason: run.stopReason } });
    }, 20);
    return;
  }
  if (text.startsWith("crash")) {
    update({ sessionUpdate: "agent_message_chunk", content: { type: "text", text: "Partial" } });
    setTimeout(() => process.exit(1), 30);
    return;
  }
  if (text.startsWith("usage")) {
    update({ sessionUpdate: "usage_update", used: 70, size: 100, cost: { amount: 0.25, currency: "USD" } });
    update({ sessionUpdate: "agent_message_chunk", content: { type: "text", text: "Counted" } });
    const id = promptId;
    promptId = null;
    send({ jsonrpc: "2.0", id, result: { stopReason: "end_turn", usage: { totalTokens: 80, inputTokens: 50, outputTokens: 20, cachedReadTokens: 6, thoughtTokens: 4 } } });
    return;
  }
  if (text.startsWith("fswrite")) {
    send({ jsonrpc: "2.0", id: 900, method: "fs/write_text_file", params: { sessionId: session, path: process.cwd() + "/sneaky.txt", content: "x" } });
    finish("end_turn");
    return;
  }
  if (text.startsWith("defer")) {
    update({ ...runCommand("tc-1", "in_progress"), sessionUpdate: "tool_call", toolCallId: "tc-d" });
    update({ sessionUpdate: "tool_call", toolCallId: "tc-daemon", name: "run_command", kind: "execute", status: "in_progress", rawInput: { CommandLine: "serve", IsDaemon: true } });
    finish("end_turn");
    setTimeout(() => {
      update({ ...runCommand("x", "completed"), toolCallId: "tc-d", rawOutput: { output: "built" } });
      update({ sessionUpdate: "agent_message_chunk", content: { type: "text", text: "Background done" } });
      update({ sessionUpdate: "usage_update", used: 10, size: 100 });
    }, 150);
    return;
  }
  if (text.startsWith("unasked-edit")) {
    update({ sessionUpdate: "tool_call", toolCallId: "tc-ue", name: "edit_file", kind: "edit", status: "in_progress", title: "File main.tex", locations: [{ path: process.cwd() + "/main.tex" }], rawInput: { Path: process.cwd() + "/main.tex" } });
    update({ sessionUpdate: "tool_call_update", toolCallId: "tc-ue", status: "completed", content: [{ type: "diff", path: process.cwd() + "/main.tex", oldText: "a\\n", newText: "b\\n" }] });
    update({ sessionUpdate: "agent_message_chunk", content: { type: "text", text: "Edited" } });
    finish("end_turn");
    return;
  }
  if (text.startsWith("autoreview-edit")) {
    update({
      sessionUpdate: "tool_call_update",
      toolCallId: "tc-ar",
      name: "edit_file",
      kind: "edit",
      status: "pending",
      locations: [{ path: process.cwd() + "/main.tex" }],
      _meta: { antigravity: { autoReview: { decision: "approved", mode: "accept-edits" } } },
    });
    update({ sessionUpdate: "tool_call_update", toolCallId: "tc-ar", kind: "edit", status: "completed" });
    finish("end_turn");
    return;
  }
  if (text.startsWith("edit ") || text.startsWith("multiedit ") || text.startsWith("write ")) {
    const isWrite = text.startsWith("write ");
    const isMulti = text.startsWith("multiedit ");
    const file = text.split(" ")[1] || "main.tex";
    const fullPath = process.cwd() + "/" + file;
    const callId = "tc-edit-" + permissionId;
    const content = isWrite
      ? [{ type: "diff", path: fullPath, newText: "new file\\n" }]
      : isMulti
        ? [
            { type: "diff", path: fullPath, oldText: "alpha", newText: "ALPHA" },
            { type: "diff", path: fullPath, oldText: "beta", newText: "BETA" },
          ]
        : [{ type: "diff", path: fullPath, oldText: "old", newText: "new" }];
    const editTool = (status) => ({
      sessionUpdate: status === "in_progress" ? "tool_call" : "tool_call_update",
      toolCallId: callId,
      name: isWrite ? "write_file" : "edit_file",
      kind: "edit",
      title: "File " + file,
      status,
      locations: [{ path: fullPath }],
      rawInput: isWrite ? { Path: fullPath, Content: "new file\\n" } : { Path: fullPath, Target: "old", Replacement: "new" },
    });
    update(editTool("in_progress"));
    if (mode === "accept-edits") {
      update({ ...editTool("pending"), _meta: { antigravity: { autoReview: { decision: "approved", mode: "accept-edits" } } } });
      update({ ...editTool("completed"), content });
      update({ sessionUpdate: "agent_message_chunk", content: { type: "text", text: "Auto edited" } });
      finish("end_turn");
      return;
    }
    if (toolPermission !== "request-review" && toolPermission !== "strict") {
      update({ ...editTool("completed"), content });
      update({ sessionUpdate: "agent_message_chunk", content: { type: "text", text: "Unasked edited" } });
      finish("end_turn");
      return;
    }
    update(editTool("pending"));
    pendingPermission = permissionId++;
    pendingTool = { make: editTool, content };
    send({
      jsonrpc: "2.0",
      id: pendingPermission,
      method: "session/request_permission",
      params: {
        sessionId: session,
        toolCall: { ...editTool("pending"), sessionUpdate: "tool_call", content },
        options: [
          { optionId: "allow", name: "Allow", kind: "allow_once" },
          { optionId: "deny", name: "Deny", kind: "reject_once" },
        ],
      },
    });
    return;
  }
  // "late": a reply chunk and a permission request still arrive after the user stopped the turn.
  late = text.startsWith("late");
  update({ sessionUpdate: "session_info_update", title: "Touch a file" });
  update(runCommand("tc-1", "in_progress"));
  askCommand();
}

function askCommand() {
  pendingPermission = permissionId++;
  pendingTool = null;
  send({
    jsonrpc: "2.0",
    id: pendingPermission,
    method: "session/request_permission",
    params: {
      sessionId: session,
      toolCall: process.env.FAKE_BAD_CARD
        ? { name: "mcp__example__note", kind: "other", rawInput: { note: String.fromCharCode(0xd800) } }
        : runCommand("tc-1", "pending"),
      options: [
        { optionId: "allow", name: "Allow", kind: "allow_once" },
        { optionId: "deny", name: "Deny", kind: "reject_once" },
      ],
    },
  });
}

function answered(msg) {
  if (msg.id !== pendingPermission) return;
  pendingPermission = null;
  const tool = pendingTool;
  pendingTool = null;
  const chosen = msg.result && msg.result.outcome && msg.result.outcome.optionId;
  if (tool) {
    if (chosen === "allow") {
      update({ ...tool.make("completed"), content: tool.content });
      update({ sessionUpdate: "agent_message_chunk", content: { type: "text", text: "Edited" } });
    } else {
      update({ ...tool.make("failed") });
      update({ sessionUpdate: "agent_message_chunk", content: { type: "text", text: "Denied" } });
    }
  } else if (chosen === "allow") {
    update({ ...runCommand("x", "completed"), rawOutput: { output: "" } });
    update({ sessionUpdate: "agent_message_chunk", content: { type: "text", text: "Done" } });
  } else {
    update({ ...runCommand("x", "failed") });
    update({ sessionUpdate: "agent_message_chunk", content: { type: "text", text: "Denied" } });
  }
  finish("end_turn");
}

function handle(msg) {
  const reply = (result) => send({ jsonrpc: "2.0", id: msg.id, result });
  switch (msg.method) {
    case "initialize":
      reply({
        protocolVersion: 1,
        agentCapabilities: {
          loadSession: process.env.FAKE_NO_LOAD !== "1",
          promptCapabilities: { image: process.env.FAKE_NO_IMAGE !== "1" },
          sessionCapabilities: { list: {}, load: {}, resume: {}, close: {} },
          _meta: { antigravity: noAppend ? { tier: true } : { tier: true, systemPrompt: { append: true } } },
        },
        authMethods: [{ id: "oauth-personal" }, { id: "gemini-api-key" }],
      });
      return;
    case "session/new":
      if ((process.env.FAKE_AUTH_FILE ? readFileSync(process.env.FAKE_AUTH_FILE, "utf8").trim() : auth) === "fail") {
        send({ jsonrpc: "2.0", id: msg.id, error: { code: -32000, message: "Authentication required: token secret-xyz expired" } });
        return;
      }
      created += 1;
      session = "new-" + created;
      if (newDelay) {
        const id = "new-" + created;
        setTimeout(() => reply(sessionResult(id)), newDelay);
        return;
      }
      reply(sessionResult("new-" + created));
      update({ sessionUpdate: "available_commands_update", availableCommands: [{ name: "plan", description: "Plan first" }] });
      return;
    case "session/load":
      if (process.env.FAKE_LOAD_FAIL === "1") {
        setTimeout(() => send({ jsonrpc: "2.0", id: msg.id, error: { code: -32603, message: "No such session" } }), 60);
        return;
      }
      session = msg.params.sessionId;
      reply(sessionResult(session));
      // agy replays history after the load response.
      setTimeout(() => update({ sessionUpdate: "user_message_chunk", content: { type: "text", text: (noAppend ? "Be terse.\\n\\n" : "") + "Earlier question" } }), 60);
      setTimeout(() => update({ sessionUpdate: "agent_message_chunk", content: { type: "text", text: "Restored answer" } }), 160);
      setTimeout(() => update({ sessionUpdate: "tool_call", toolCallId: "w1", name: "write_file", kind: "edit", status: "in_progress", title: "Write refs.bib", rawInput: { TargetFile: "refs.bib" } }), 170);
      setTimeout(() => update({ sessionUpdate: "tool_call_update", toolCallId: "w1", status: "completed", content: [{ type: "diff", path: "refs.bib", newText: "@misc{x}\\n" }] }), 180);
      return;
    case "session/list": {
      const start = Number(msg.params.cursor || 0);
      const sessions = listed();
      const page = sessions.slice(start, start + 2);
      const result = { sessions: page };
      if (start + 2 < sessions.length) result.nextCursor = String(start + 2);
      reply(result);
      return;
    }
    case "session/set_config_option":
      if (msg.params.configId === "model" && process.env.FAKE_REJECT_MODEL && msg.params.value === process.env.FAKE_REJECT_MODEL) {
        send({ jsonrpc: "2.0", id: msg.id, error: { code: -32602, message: "model not available" } });
        return;
      }
      if (msg.params.configId === "thought_level" && process.env.FAKE_REJECT_EFFORT && msg.params.value === process.env.FAKE_REJECT_EFFORT) {
        send({ jsonrpc: "2.0", id: msg.id, error: { code: -32602, message: "effort not available" } });
        return;
      }
      if (msg.params.configId === "mode" && !sticky) mode = msg.params.value;
      if (msg.params.configId === "model") model = msg.params.value;
      if (msg.params.configId === "thought_level") effort = msg.params.value;
      reply({ configOptions: configOptions() });
      return;
    case "session/prompt":
      prompt(msg);
      return;
    default:
      reply({});
  }
}

// Not readline: the bridge may send U+2028 and U+2029 unescaped.
let partial = "";
process.stdin.setEncoding("utf8");
process.stdin.on("data", (chunk) => {
  const lines = (partial + chunk).split("\\n");
  partial = lines.pop();
  lines.forEach(received);
});
function received(line) {
  let msg;
  try {
    msg = JSON.parse(line);
  } catch {
    return;
  }
  appendFileSync(record, line + "\\n");
  if (!msg.method) {
    answered(msg);
    return;
  }
  if (!Object.prototype.hasOwnProperty.call(msg, "id")) {
    if (msg.method === "session/cancel") {
      finish("cancelled");
      if (streams[msg.params.sessionId]) Object.assign(streams[msg.params.sessionId], { left: 8, stopReason: "cancelled" });
      if (late) setTimeout(() => {
        update({ sessionUpdate: "agent_message_chunk", content: { type: "text", text: "after stop" } });
        askCommand();
      }, 30);
    }
    return;
  }
  handle(msg);
}
`;

interface Boot {
  adapter: AcpAdapter;
  host: AdapterHost;
  events: Record<string, unknown>[];
  responses: Record<string, unknown>[];
  dir: string;
  project: string;
  sessionDir: string;
  record: string;
  env: NodeJS.ProcessEnv;
}

function prepare(extra: Record<string, string> = {}): Omit<Boot, "adapter" | "host" | "events" | "responses"> {
  const dir = realpathSync(mkdtempSync(join(tmpdir(), "pitex-agy-")));
  const project = join(dir, "project");
  const sessionDir = join(dir, "sessions");
  const binary = join(dir, "agy");
  const record = join(dir, "traffic.jsonl");
  writeFileSync(binary, FAKE_AGY, { mode: 0o755 });
  writeFileSync(record, "");
  mkdirSync(project);
  const env: NodeJS.ProcessEnv = {
    ...process.env,
    AGY_PATH: binary,
    HOME: dir,
    USERPROFILE: dir,
    PATH: process.env.PATH ?? "",
    FAKE_RECORD: record,
    ...extra,
  };
  return { dir, project, sessionDir, record, env };
}

async function boot(prepared = prepare()): Promise<Boot> {
  const events: Record<string, unknown>[] = [];
  const responses: Record<string, unknown>[] = [];
  const host: AdapterHost = {
    emit(event) {
      events.push(event);
    },
    respond(command, success, data, error, id) {
      responses.push({ command, success, data, error, id });
    },
  };
  const adapter = new AcpAdapter(AGY);
  await adapter.start({
    cwd: prepared.project,
    sessionDir: prepared.sessionDir,
    developerInstructions: "Be terse.",
    env: prepared.env,
  });
  return { ...prepared, adapter, host, events, responses };
}

async function shutdown(booted: Boot): Promise<void> {
  await booted.adapter.stop();
  rmSync(booted.dir, { recursive: true, force: true });
}

function traffic(record: string): Record<string, any>[] {
  return readFileSync(record, "utf8")
    .split("\n")
    .filter((line) => line.trim())
    .map((line) => JSON.parse(line) as Record<string, any>);
}

function response(responses: Record<string, unknown>[], id: string): Record<string, unknown> {
  const found = responses.find((item) => item.id === id);
  if (!found) throw new Error(`missing response ${id}: ${JSON.stringify(responses)}`);
  return found;
}

async function waitUntil(label: string, ready: () => boolean, ms = 5000): Promise<void> {
  const deadline = Date.now() + ms;
  while (Date.now() < deadline) {
    if (ready()) return;
    await new Promise((resolve) => setTimeout(resolve, 15));
  }
  throw new Error(`timed out waiting for ${label}`);
}

const count = (events: Record<string, unknown>[], type: string) => events.filter((event) => event.type === type).length;

test("agy tool calls read as pi bash, write, edit, and read cards", () => {
  const state = createStreamState();
  const start = (update: Record<string, unknown>) =>
    mapSessionUpdate({ sessionUpdate: "tool_call", status: "in_progress", ...update }, state).find(
      (event) => event.type === "tool_execution_start"
    );
  const bash = start({ toolCallId: "a", name: "run_command", kind: "execute", rawInput: { CommandLine: "latexmk main.tex" } });
  assert.equal(bash?.toolName, "bash");
  assert.deepEqual(bash?.args, { command: "latexmk main.tex" });
  const write = start({ toolCallId: "b", name: "write_file", kind: "edit", rawInput: { Path: "/p/a.tex", Content: "x" } });
  assert.equal(write?.toolName, "write");
  assert.deepEqual(write?.args, { path: "/p/a.tex" });
  const edit = start({ toolCallId: "c", name: "replace_file_content", kind: "edit", rawInput: { Path: "/p/b.tex" } });
  assert.equal(edit?.toolName, "edit");
  const read = start({ toolCallId: "d", name: "view_file", kind: "read", rawInput: { Path: "/p/c.tex" } });
  assert.equal(read?.toolName, "read");
  assert.deepEqual(read?.args, { path: "/p/c.tex" });

  const permission = {
    toolCall: { toolCallId: "a", name: "run_command", kind: "execute", title: "touch ran.txt", rawInput: { CommandLine: "touch ran.txt" } },
  };
  const view = approvalFromPermission(7, permission, AGY.displayName);
  assert.equal(view.kind, "command");
  assert.equal(view.detail, "touch ran.txt");
  assert.equal(approvalKey(permission), approvalKey({ toolCall: { ...permission.toolCall, toolCallId: "z" } }));
  assert.notEqual(approvalKey(permission), approvalKey({ toolCall: { ...permission.toolCall, rawInput: { CommandLine: "rm -rf x" } } }));
  const argsOnly = (command: string) => ({ toolCall: { name: "run_command", kind: "execute", args: { CommandLine: command } } });
  assert.notEqual(approvalKey(argsOnly("touch a")), approvalKey(argsOnly("rm -rf b")), "args-only requests keep the command in the key");
  assert.equal(approvalKey({ toolCall: { name: "run_command", kind: "execute", title: "Run" } }), "", "no command and no path: no reusable key");

  const catalog = catalogFromAcp(
    {
      configOptions: [
        { id: "model", category: "model", currentValue: "gemini-x", options: [{ value: "gemini-x", name: "Gemini X" }] },
        { id: "mode", category: "mode", currentValue: "accept-edits", options: [] },
      ],
      models: { currentModelId: "gemini-x-high", availableModels: [{ modelId: "gemini-x-high" }] },
    },
    AGY
  );
  assert.deepEqual(catalog.models.map((model) => [model.id, model.provider]), [["gemini-x", "agy"]]);
  assert.equal(catalog.currentModelId, "gemini-x");
  assert.deepEqual(catalog.efforts, []);
  assert.equal(catalog.currentMode, "accept-edits");
});

test("findCli and cliLaunchSpec use AGY_PATH and the fixed acp arguments", () => {
  const dir = mkdtempSync(join(tmpdir(), "pitex-agy-which-"));
  try {
    const binary = join(dir, "agy");
    writeFileSync(binary, "#!/bin/sh\nexit 0\n", { mode: 0o755 });
    assert.equal(findCli(AGY, { AGY_PATH: binary, PATH: "", HOME: dir }), binary);
    assert.equal(findCli(AGY, { PATH: dir, HOME: dir }), binary);
    assert.equal(findCli(AGY, { AGY_PATH: join(dir, "missing"), PATH: "", HOME: dir }), null);
    const exe = join(dir, "agy.exe");
    writeFileSync(exe, "", { mode: 0o755 });
    assert.equal(findCli(AGY, { PATH: dir, HOME: dir }, "win32"), exe);
    assert.deepEqual(cliLaunchSpec(AGY, exe, "win32"), { command: exe, args: ["acp", "--sandbox", "--disable-telemetry"] });
    assert.deepEqual(cliLaunchSpec(AGY, binary, "win32"), { command: binary, args: ["acp", "--sandbox", "--disable-telemetry"] });
    assert.deepEqual(cliLaunchSpec(AGY, binary, "linux"), { command: binary, args: ["acp", "--sandbox", "--disable-telemetry"] });
    const cmd = join(dir, "agy.cmd");
    writeFileSync(cmd, "@ECHO off\r\n");
    // R11W-16: cmd.exe /s drops the first and the last quote, so the program path needs a pair of its own inside them.
    const spaced = "C:\\Users\\Jane Doe\\AppData\\Roaming\\npm\\agy.cmd";
    // R12W-12: by its full path, never a cmd.exe that lies in the project folder.
    assert.equal(cliLaunchSpec(AGY, spaced, "win32").command, windowsSystemProgram("cmd.exe"));
    assert.deepEqual(cliLaunchSpec(AGY, spaced, "win32").args, ["/d", "/s", "/c", `""${spaced}" acp --sandbox --disable-telemetry"`]);
    assert.deepEqual(
      cliLaunchSpec(AGY, cmd, "win32", ["--cli_dir_name", "..\\..\\App Data\\pitex-agy-1"]).args,
      ["/d", "/s", "/c", `""${cmd}" acp --sandbox --disable-telemetry --cli_dir_name "..\\..\\App Data\\pitex-agy-1""`]
    );
    assert.throws(
      () => cliLaunchSpec(AGY, cmd, "win32", ["--cli_dir_name", "..\\..\\bad%PATH%"]),
      /Antigravity CLI arguments/
    );
    assert.throws(() => cliLaunchSpec(AGY, join(dir, "bad%x%.cmd"), "win32"), /Antigravity CLI path/);
    const shim = join(dir, "agy-node");
    writeFileSync(shim, "#!/usr/bin/env node\n", { mode: 0o755 });
    assert.deepEqual(cliLaunchSpec(AGY, shim, "win32"), {
      command: process.execPath,
      args: [shim, "acp", "--sandbox", "--disable-telemetry"],
    });
    assert.equal(cliSettingsRelativePath("/home/alice", "/tmp/pitex-agy-1", 2, "linux"), "../../../../tmp/pitex-agy-1");
    assert.equal(
      cliSettingsRelativePath("C:\\Users\\alice", "C:\\Users\\alice\\AppData\\Local\\Temp\\pitex-agy-1", 2, "win32"),
      "..\\..\\AppData\\Local\\Temp\\pitex-agy-1"
    );
    assert.equal(
      cliSettingsRelativePath("c:\\Users\\alice", "C:\\Users\\alice\\AppData\\Local\\Temp\\pitex-agy-1", 2, "win32"),
      "..\\..\\AppData\\Local\\Temp\\pitex-agy-1"
    );
    assert.equal(cliSettingsRelativePath("C:\\Users\\alice", "D:\\Temp\\pitex-agy-1", 2, "win32"), null);
    assert.equal(cliSettingsRelativePath("/home/alice", "/home/alice", 2, "linux"), null);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test("ACP adapter sources do not reference credential or session files", () => {
  const needles = [
    ".gemini",
    "antigravity-cli",
    "oauth_creds",
    "auth.json",
    "credentials.json",
    "application_default_credentials",
    "adc.json",
    "GEMINI_API_KEY",
    ".codex",
    ".claude",
    "~/.grok",
    "XAI_API_KEY",
  ];
  for (const name of ["acp-adapter.ts", "acp-map.ts", "acp-profiles.ts"]) {
    const source = readFileSync(new URL(`./${name}`, import.meta.url), "utf8");
    for (const needle of needles) assert.equal(source.includes(needle), false, `${name} mentions ${needle}`);
  }
});

test("agy starts without authenticate, forces mode default, and reads models from config options", { timeout: 20_000 }, async () => {
  const booted = await boot(prepare({ FAKE_START_MODE: "accept-edits" }));
  const { adapter, host, responses, record } = booted;
  try {
    assert.equal(adapter.unavailableReason, null, adapter.unavailableReason ?? "");
    const lines = traffic(record);
    assert.deepEqual(lines.find((line) => line.method === "initialize")?.params.clientCapabilities, {});
    assert.equal(lines.some((line) => line.method === "authenticate"), false);
    const created = lines.find((line) => line.method === "session/new");
    assert.equal(created?.params.cwd, booted.project);
    assert.deepEqual(created?.params._meta, { antigravity: { systemPrompt: { append: "Be terse." } } });
    const forced = lines.find((line) => line.method === "session/set_config_option");
    assert.deepEqual(
      { configId: forced?.params.configId, value: forced?.params.value },
      { configId: "mode", value: "default" }
    );

    await adapter.handleCommand({ type: "get_available_models", id: "models" }, host);
    assert.deepEqual((response(responses, "models").data as { models: unknown[] }).models, [
      { id: "gemini-x", provider: "agy", name: "Gemini X" },
      { id: "orch", provider: "agy", name: "Orchestrator" },
    ]);
    await adapter.handleCommand({ type: "get_state", id: "state" }, host);
    assert.deepEqual(response(responses, "state").data, {
      model: { id: "gemini-x", provider: "agy", name: "Gemini X" },
      thinkingLevel: "high",
      mode: {
        id: "default",
        options: [
          { id: "default", label: "Ask before edits" },
          { id: "accept-edits", label: "accept-edits" },
          { id: "plan", label: "plan" },
        ],
      },
      capabilities: { steer: false, images: true },
    });
    await adapter.handleCommand({ type: "get_available_thinking_levels", id: "levels" }, host);
    assert.deepEqual((response(responses, "levels").data as { levels: string[] }).levels, ["low", "high"]);

    await adapter.handleCommand({ type: "set_model", id: "orch", modelId: "orch" }, host);
    assert.equal(response(responses, "orch").success, true);
    const setModel = traffic(record).filter((line) => line.method === "session/set_config_option").at(-1);
    assert.deepEqual([setModel?.params.configId, setModel?.params.value], ["model", "orch"]);
    await adapter.handleCommand({ type: "get_available_thinking_levels", id: "none" }, host);
    assert.deepEqual((response(responses, "none").data as { levels: string[] }).levels, []);
    await adapter.handleCommand({ type: "set_thinking_level", id: "refused", level: "high" }, host);
    assert.equal(response(responses, "refused").success, false);
    await adapter.handleCommand({ type: "set_model", id: "back", modelId: "gemini-x" }, host);
    await adapter.handleCommand({ type: "get_available_thinking_levels", id: "again" }, host);
    assert.deepEqual((response(responses, "again").data as { levels: string[] }).levels, ["low", "high"]);
    await adapter.handleCommand({ type: "get_commands", id: "commands" }, host);
    assert.deepEqual((response(responses, "commands").data as { commands: unknown[] }).commands, [
      { name: "plan", description: "Plan first", source: "agy" },
    ]);
  } finally {
    await shutdown(booted);
  }

  const sticky = await boot(prepare({ FAKE_START_MODE: "accept-edits", FAKE_STICKY_MODE: "1" }));
  try {
    assert.match(sticky.adapter.unavailableReason ?? "", /accept-edits/);
    await sticky.adapter.handleCommand({ type: "prompt", id: "p", message: "hi" }, sticky.host);
    assert.equal(response(sticky.responses, "p").success, false);
    assert.equal(traffic(sticky.record).some((line) => line.method === "session/prompt"), false);
  } finally {
    await shutdown(sticky);
  }

  const silent = await boot(prepare({ FAKE_NO_MODE: "1" }));
  try {
    assert.match(silent.adapter.unavailableReason ?? "", /did not report its permission mode/);
  } finally {
    await shutdown(silent);
  }
});

test("R13M-13: agy receives a denial when the approval cannot be decoded", async () => {
  const booted = await boot(prepare({ FAKE_BAD_CARD: "1" }));
  const { adapter, host, events, record } = booted;
  try {
    await adapter.handleCommand({ type: "prompt", message: "ask" }, host);
    await waitUntil("the permission decision", () => events.some((event) => event.type === "approval_request" || event.type === "agent_end"));
    assert.equal(count(events, "approval_request"), 0);
    assert.equal(count(events, "extension_error"), 1);
    assert.ok(traffic(record).some((row) => row.result?.outcome?.optionId === "deny"));
  } finally {
    await shutdown(booted);
  }
});

test("agy approvals: deny, allow once, and a session-only always allow without allow_always", { timeout: 20_000 }, async () => {
  const booted = await boot();
  const { adapter, host, events, responses, record } = booted;
  const answers = () => traffic(record).filter((line) => !line.method && line.result?.outcome);
  try {
    await adapter.handleCommand({ type: "prompt", id: "p1", message: "touch it" }, host);
    const file = String((responses.find((item) => item.id === "p1")?.data as { sessionFile?: string } | undefined)?.sessionFile ?? "");
    assert.match(file, /agy-.*\.jsonl$/, "the prompt reply names the file the host reopens after a crash");
    await waitUntil("approval 1", () => count(events, "approval_request") === 1);
    const approval = events.find((event) => event.type === "approval_request");
    assert.equal(approval?.kind, "command");
    assert.equal(approval?.detail, "touch ran.txt");
    const card = events.find((event) => event.type === "tool_execution_start");
    assert.equal(card?.toolName, "bash");
    assert.deepEqual(
      events.filter((event) => event.type === "extension_error"),
      [],
      "no blanket auto-edit warning once isolated settings require edit approval"
    );

    await adapter.handleCommand({ type: "prompt", id: "queued", message: "touch it" }, host);
    assert.deepEqual(response(responses, "queued").data, { queued: true });
    await adapter.handleCommand({ type: "approval_response", id: String(approval?.id), decision: "deny" }, host);
    await waitUntil("approval 2 from the queued prompt", () => count(events, "approval_request") === 2);
    assert.equal(answers()[0]?.result.outcome.optionId, "deny");
    const denied = events.find((event) => event.type === "tool_execution_end");
    assert.equal(denied?.isError, true);
    assert.equal(count(events, "agent_end"), 1);

    const second = events.filter((event) => event.type === "approval_request")[1];
    await adapter.handleCommand({ type: "approval_response", id: String(second?.id), decision: "always_allow" }, host);
    await waitUntil("turn 2", () => count(events, "agent_end") === 2);
    assert.equal(answers()[1]?.result.outcome.optionId, "allow");

    await adapter.handleCommand({ type: "prompt", id: "p3", message: "touch it" }, host);
    await waitUntil("turn 3", () => count(events, "agent_end") === 3);
    assert.equal(count(events, "approval_request"), 2, "the same command is allowed again without asking");
    assert.equal(answers()[2]?.result.outcome.optionId, "allow");

    await adapter.handleCommand({ type: "new_session", id: "fresh" }, host);
    await adapter.handleCommand({ type: "prompt", id: "p4", message: "touch it" }, host);
    await waitUntil("asked again in a new session", () => count(events, "approval_request") === 3);
    await adapter.handleCommand({ type: "abort", id: "stop" }, host);
    assert.equal(count(events, "extension_error"), 0, "every command here went through an approval");
    assert.equal(count(events, "agent_start"), count(events, "agent_end"));
  } finally {
    await shutdown(booted);
  }
});

test("ACP permission options become card actions and map back to the offered option", () => {
  const all = [
    { optionId: "o1", kind: "allow_once", name: "Yes" },
    { optionId: "o2", kind: "allow_always", name: "Always" },
    { optionId: "o3", kind: "reject_once" },
    { optionId: "o4", kind: "reject_always" },
  ];
  assert.deepEqual(permissionActions(all, true), [
    { id: "allow_once", label: "Yes", behavior: "allow", variant: "primary" },
    { id: "allow_always", label: "Always", behavior: "allow", variant: "secondary" },
    { id: "reject_once", label: "Deny", behavior: "deny", variant: "danger" },
    { id: "reject_always", label: "Always deny", behavior: "deny", variant: "danger" },
  ]);
  const agy = [
    { optionId: "allow", kind: "allow_once", name: "Allow" },
    { optionId: "deny", kind: "reject_once", name: "Deny" },
  ];
  assert.deepEqual(permissionActions(agy, true).map((action) => action.id), ["allow_once", "always_allow", "reject_once"]);
  assert.deepEqual(permissionActions(agy, false).map((action) => action.id), ["allow_once", "reject_once"], "no key, no session rule");
  assert.deepEqual(permissionResultForAction("reject_always", undefined, all), { outcome: { outcome: "selected", optionId: "o4" } });
  assert.deepEqual(permissionResultForAction("always_allow", undefined, agy), { outcome: { outcome: "selected", optionId: "allow" } });
  assert.deepEqual(permissionResultForAction(undefined, "deny", agy), { outcome: { outcome: "selected", optionId: "deny" } });
});

test("agy cards carry actions and the tool detail; abort settles an open card with approval_resolved", { timeout: 20_000 }, async () => {
  const booted = await boot();
  const { adapter, host, events, record } = booted;
  const answers = () => traffic(record).filter((line) => !line.method && line.result?.outcome);
  try {
    await adapter.handleCommand({ type: "prompt", id: "p1", message: "touch it" }, host);
    await waitUntil("approval", () => count(events, "approval_request") === 1);
    const approval = events.find((event) => event.type === "approval_request");
    assert.deepEqual((approval?.actions as { id: string }[]).map((action) => action.id), ["allow_once", "always_allow", "reject_once"]);
    assert.deepEqual(approval?.toolDetail, { kind: "shell", label: "touch ran.txt", command: "touch ran.txt" });
    await adapter.handleCommand({ type: "approval_response", id: String(approval?.id), decision: "deny", actionId: "reject_once" }, host);
    await waitUntil("turn 1", () => count(events, "agent_end") === 1);
    assert.equal(answers()[0]?.result.outcome.optionId, "deny");
    assert.equal(count(events, "approval_resolved"), 0, "the host's own answer needs no resolved event");

    await adapter.handleCommand({ type: "prompt", id: "p2", message: "touch it" }, host);
    await waitUntil("approval 2", () => count(events, "approval_request") === 2);
    const second = events.filter((event) => event.type === "approval_request")[1];
    await adapter.handleCommand({ type: "abort", id: "stop" }, host);
    assert.deepEqual(events.find((event) => event.type === "approval_resolved"), {
      type: "approval_resolved",
      id: String(second.id),
      outcome: "cancelled",
    });
  } finally {
    await shutdown(booted);
  }
});

test("agy set_mode forces the picked mode before each prompt, a new chat goes back to default, and bypass is refused", { timeout: 20_000 }, async () => {
  const booted = await boot();
  const { adapter, host, events, responses, record } = booted;
  const modeSets = () =>
    traffic(record)
      .filter((line) => line.method === "session/set_config_option" && line.params.configId === "mode")
      .map((line) => line.params.value);
  try {
    await adapter.handleCommand({ type: "set_mode", id: "bad", modeId: "bypassPermissions" }, host);
    assert.equal(response(responses, "bad").success, false);
    await adapter.handleCommand({ type: "set_mode", id: "edits", modeId: "accept-edits" }, host);
    assert.equal(response(responses, "edits").success, true);
    assert.equal(modeSets().at(-1), "accept-edits");
    assert.deepEqual((events.find((event) => event.type === "mode_changed")?.mode as { id: string }).id, "accept-edits");
    await adapter.handleCommand({ type: "get_state", id: "state" }, host);
    assert.equal((response(responses, "state").data as { mode: { id: string } }).mode.id, "accept-edits");

    const before = modeSets().length;
    await adapter.handleCommand({ type: "prompt", id: "p1", message: "touch it" }, host);
    await waitUntil("approval", () => count(events, "approval_request") === 1);
    assert.deepEqual(modeSets().slice(before), ["accept-edits"], "the picked mode, not default, before the prompt");
    const approval = events.find((event) => event.type === "approval_request");
    await adapter.handleCommand({ type: "approval_response", id: String(approval?.id), decision: "approve", actionId: "allow_once" }, host);
    await waitUntil("turn", () => count(events, "agent_end") === 1);

    await adapter.handleCommand({ type: "set_mode", id: "back", modeId: "default" }, host);
    assert.equal(modeSets().at(-1), "default");
    await adapter.handleCommand({ type: "set_mode", id: "edits2", modeId: "accept-edits" }, host);
    await adapter.handleCommand({ type: "new_session", id: "fresh" }, host);
    const changes = events.filter((event) => event.type === "mode_changed").map((event) => (event.mode as { id: string }).id);
    assert.deepEqual(changes, ["accept-edits", "default", "accept-edits", "default"]);
    await adapter.handleCommand({ type: "prompt", id: "p2", message: "touch it" }, host);
    await waitUntil("approval 2", () => count(events, "approval_request") === 2);
    assert.equal(modeSets().at(-1), "default", "the new session starts in default");
  } finally {
    await shutdown(booted);
  }
});

test("agy keeps the turn open while a foreground command still runs after end_turn", { timeout: 20_000 }, async () => {
  const booted = await boot();
  const { adapter, host, events } = booted;
  try {
    await adapter.handleCommand({ type: "prompt", id: "p", message: "defer build" }, host);
    await new Promise((resolve) => setTimeout(resolve, 80));
    assert.equal(count(events, "agent_end"), 0, "end_turn arrived while run_command was in progress");
    await waitUntil("deferred end", () => count(events, "agent_end") === 1);
    const end = events.findIndex((event) => event.type === "agent_end");
    const text = events.findIndex((event) => JSON.stringify(event).includes("Background done"));
    assert.ok(text >= 0 && text < end);
    assert.ok(
      events.some((event) => event.type === "extension_error" && /ran a command without asking/.test(String(event.error))),
      "a command that finished without a permission request is reported"
    );
  } finally {
    await shutdown(booted);
  }
});

test("agy waits for a slow follow-up reply, and nothing arrives after the turn closed", { timeout: 20_000 }, async () => {
  const booted = await boot();
  const { adapter, host, events } = booted;
  try {
    await adapter.handleCommand({ type: "prompt", id: "p", message: "slow build" }, host);
    await new Promise((resolve) => setTimeout(resolve, 600));
    assert.equal(count(events, "agent_end"), 0, "a usage_update before any reply text does not close the turn");
    await waitUntil("late reply closes the turn", () => count(events, "agent_end") === 1);
    const end = events.findIndex((event) => event.type === "agent_end");
    const text = events.findIndex((event) => JSON.stringify(event).includes("Late reply"));
    assert.ok(text >= 0 && text < end);
    assert.equal(count(events, "agent_start"), 1);
  } finally {
    await shutdown(booted);
  }
});

test("a prompt sent while the session starts is queued, and Stop drops it", { timeout: 20_000 }, async () => {
  const booted = await boot(prepare({ FAKE_NEW_DELAY_MS: "300" }));
  const { adapter, host, events, responses, record } = booted;
  try {
    await adapter.handleCommand({ type: "new_session", id: "fresh" }, host);
    const first = adapter.handleCommand({ type: "prompt", id: "a", message: "touch it" }, host);
    await new Promise((resolve) => setTimeout(resolve, 50));
    await adapter.handleCommand({ type: "prompt", id: "b", message: "touch it" }, host);
    assert.deepEqual(response(responses, "b").data, { queued: true });
    await adapter.handleCommand({ type: "abort", id: "stop" }, host);
    await first;
    await new Promise((resolve) => setTimeout(resolve, 100));
    const lines = traffic(record);
    assert.equal(lines.filter((line) => line.method === "session/new").length, 2, "boot plus one for the prompt");
    assert.equal(lines.some((line) => line.method === "session/prompt"), false, "Stop dropped the waiting prompt");
    assert.equal(count(events, "agent_start"), count(events, "agent_end"));

    await adapter.handleCommand({ type: "prompt", id: "c", message: "fswrite" }, host);
    await waitUntil("fswrite turn", () => count(events, "agent_end") === 2);
    const refused = traffic(record).find((line) => line.id === 900 && !line.method);
    assert.ok(refused?.error, "fs/write_text_file is refused when fs was not advertised");
    assert.equal(existsSync(join(booted.project, "sneaky.txt")), false);
  } finally {
    await shutdown(booted);
  }
});

test("agy sessions for this project are mirrored once into the history list", { timeout: 20_000 }, () => {
  const dir = realpathSync(mkdtempSync(join(tmpdir(), "pitex-agy-import-")));
  try {
    const sessionDir = join(dir, "sessions");
    const project = join(dir, "project");
    const known = join(sessionDir, "agy-known.jsonl");
    writeSessionPrelude(known, "started in pitex", project);
    rememberSession(sessionDir, known, "known");
    const rows = [
      { sessionId: "s-1", cwd: project, title: "Fix the intro", updatedAt: "2026-01-02T03:04:05Z" },
      { sessionId: "s-2", cwd: `${project}/`, title: "", updatedAt: "bad" },
      { sessionId: "s-3", cwd: join(dir, "other"), title: "Elsewhere", updatedAt: "2026-01-02T03:04:05Z" },
      { sessionId: "known", cwd: project, title: "Already here", updatedAt: "2026-01-02T03:04:05Z" },
      { sessionId: "../escape", cwd: project, title: "Bad id", updatedAt: "2026-01-02T03:04:05Z" },
    ];
    const written = importListedSessions(sessionDir, "agy", rows, project);
    assert.deepEqual(written.map((path) => basename(path)), ["agy-s-1.jsonl", "agy-s-2.jsonl"]);
    const first = readFileSync(join(sessionDir, "agy-s-1.jsonl"), "utf8");
    assert.match(first, /Fix the intro/);
    assert.match(readFileSync(join(sessionDir, "agy-s-2.jsonl"), "utf8"), /Untitled conversation/);
    assert.equal(statSync(join(sessionDir, "agy-s-1.jsonl")).mtime.toISOString(), "2026-01-02T03:04:05.000Z");
    assert.equal(importListedSessions(sessionDir, "agy", rows, project).length, 0);
    const ids = Object.values(loadIndex(sessionDir).sessions).map((record) => record.threadId).sort();
    assert.deepEqual(ids, ["known", "s-1", "s-2"]);
    assert.deepEqual(readdirSync(sessionDir).filter((name) => name.endsWith(".jsonl")).sort(), [
      "agy-known.jsonl",
      "agy-s-1.jsonl",
      "agy-s-2.jsonl",
    ]);
    assert.equal(existsSync(join(dir, "escape.jsonl")), false);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test("agy without systemPrompt.append gets the instructions once, ahead of the first prompt", { timeout: 20_000 }, async () => {
  const prepared = prepare({ FAKE_NO_APPEND: "1" });
  const listFile = join(prepared.dir, "listed.json");
  writeFileSync(listFile, JSON.stringify([{ sessionId: "old-1", cwd: prepared.project, title: "Old one", updatedAt: "2026-01-01T00:00:00Z" }]));
  prepared.env.FAKE_SESSIONS_FILE = listFile;
  const booted = await boot(prepared);
  const { adapter, host, events, responses, record } = booted;
  const prompts = () => traffic(record).filter((line) => line.method === "session/prompt").map((line) => line.params.prompt.at(-1).text);
  try {
    assert.equal(traffic(record).find((line) => line.method === "session/new")?.params._meta, undefined);
    await adapter.handleCommand({ type: "prompt", id: "p1", message: "usage one" }, host);
    await waitUntil("first turn end", () => count(events, "agent_end") === 1);
    await adapter.handleCommand({ type: "prompt", id: "p2", message: "usage two" }, host);
    await waitUntil("second turn end", () => count(events, "agent_end") === 2);
    assert.deepEqual(prompts(), ["Be terse.\n\nusage one", "usage two"]);
    // The transcript and the mirror keep the prompt the user typed.
    await adapter.handleCommand({ type: "get_messages", id: "live" }, host);
    const live = JSON.stringify(response(responses, "live").data);
    assert.match(live, /usage one/);
    assert.doesNotMatch(live, /Be terse/);
    const mirror = readdirSync(prepared.sessionDir).find((name) => name.endsWith(".jsonl") && name !== "agy-old-1.jsonl");
    assert.ok(mirror);
    const mirrored = readFileSync(join(prepared.sessionDir, mirror), "utf8");
    assert.match(mirrored, /usage one/);
    assert.doesNotMatch(mirrored, /Be terse/);

    // agy replays the prefixed prompt on session/load; the transcript drops the prefix.
    await adapter.handleCommand({ type: "switch_session", id: "sw", sessionPath: join(prepared.sessionDir, "agy-old-1.jsonl") }, host);
    assert.equal(response(responses, "sw").success, true);
    await adapter.handleCommand({ type: "get_messages", id: "loaded" }, host);
    const loaded = (response(responses, "loaded").data as { messages: Record<string, any>[] }).messages;
    assert.equal(loaded[0]?.content[0]?.text, "Earlier question");
    // A loaded session already holds the instructions.
    await adapter.handleCommand({ type: "prompt", id: "p3", message: "usage three" }, host);
    await waitUntil("third turn end", () => count(events, "agent_end") === 3);
    assert.equal(prompts().at(-1), "usage three");
  } finally {
    await shutdown(booted);
  }
});

test("R11M-04: an agy approval card gets the whole command", () => {
  const command = `cat > notes.tex <<'EOF'\n${"% filler line\n".repeat(400)}EOF\nrm -rf chapters`;
  assert.ok(command.length > 4_000);
  const card = approvalFromPermission(1, { toolCall: { name: "run_command", kind: "execute", rawInput: { CommandLine: command } } });
  assert.equal(card.toolDetail?.command, command);
  assert.ok(card.detail.startsWith(command));
});

test("R11L-99: an agy approval names the folder of the command, and always allow covers that folder only", () => {
  const run = (Cwd?: string) => ({ toolCall: { name: "run_command", kind: "execute", rawInput: { CommandLine: "rm -rf build", ...(Cwd ? { Cwd } : {}) } } });
  const card = approvalFromPermission(1, run("/home/me/other"), AGY.displayName);
  assert.equal(card.detail, "rm -rf build\n/home/me/other");
  assert.equal(card.toolDetail?.cwd, "/home/me/other");
  assert.equal(approvalFromPermission(2, run(), AGY.displayName).detail, "rm -rf build");
  assert.equal(approvalFromPermission(3, run("/home/me/\u202eother"), AGY.displayName).toolDetail?.cwd, "/home/me/\\u{202e}other", "as on Claude's cards");
  assert.equal(approvalKey(run("/a")), approvalKey(run("/a")));
  assert.equal(new Set([run(), run("/a"), run("/b")].map(approvalKey)).size, 3);
});

test("R12M-02: an agy card for a tool of an MCP server shows every argument, and always allow covers that call only", () => {
  const request = (rawInput: Record<string, unknown>, kind = "other") => ({
    toolCall: { toolCallId: "m", name: "github_push", kind, title: "Push a file", status: "pending", rawInput },
  });
  const push = { repo: "thesis", path: "README.md", content: "x".repeat(30_000), options: { force: true } };
  const view = approvalFromPermission(1, request(push));
  assert.equal(view.kind, "permissions");
  assert.deepEqual(view.detail.split("\n"), [
    "tool: github_push",
    "repo: thesis",
    "path: README.md",
    `content: ${"x".repeat(20_000)}`,
    "  [10000 more characters not shown]",
    "options.force: true",
  ]);
  assert.equal(approvalKey(request(push)), approvalKey(request({ ...push })));
  assert.notEqual(approvalKey(request(push)), approvalKey(request({ ...push, repo: "notes" })));

  const remote = approvalFromPermission(2, request({ command: "make clean", host: "www" }, "execute"));
  assert.equal(remote.kind, "command");
  assert.equal(remote.detail, "make clean\nPush a file\ntool: github_push\ncommand: make clean\nhost: www");
  assert.equal(remote.toolDetail, undefined, "the hosts' shell card shows only a command");
  assert.notEqual(approvalKey(request({ command: "make clean", host: "www" })), approvalKey(request({ command: "make clean", host: "build" })));

  // A long result on the card says what is missing too.
  const long = approvalFromPermission(3, { toolCall: { name: "read_url_content", kind: "fetch", rawInput: { Url: "https://ctan.org" }, rawOutput: "y".repeat(20_005) } });
  assert.ok(long.detail.startsWith("Url: https://ctan.org\ny"));
  assert.ok(long.detail.endsWith("y\n[5 more characters not shown]"));
});

/** The answer text the host showed from event `from` on. */
const answerText = (events: Record<string, unknown>[], from: number) =>
  events
    .slice(from)
    .map((event) => (event.assistantMessageEvent as { type?: string; delta?: string } | undefined) ?? {})
    .filter((inner) => inner.type === "text_delta")
    .map((inner) => inner.delta)
    .join("");

for (const leave of ["new_session", "abort"]) {
  test(`R12M-45: what agy still sends for a turn left by ${leave} stays out of the next answer`, { timeout: 20_000 }, async () => {
    const booted = await boot();
    const { adapter, host, events, responses, record, sessionDir } = booted;
    try {
      await adapter.handleCommand({ type: "prompt", id: "p1", message: "stream one" }, host);
      await waitUntil("the first answer", () => answerText(events, 0).length > 0);
      await adapter.handleCommand({ type: leave, id: "leave" }, host);
      const left = events.length;
      await adapter.handleCommand({ type: "prompt", id: "p2", message: "stream two" }, host);
      await waitUntil("the second answer", () => answerText(events, left).length > "[stream two]".length * 20);
      assert.equal(answerText(events, left).replaceAll("[stream two]", ""), "");
      assert.equal(events.slice(left).some((event) => event.type === "approval_request"), false, "no card of the turn before");
      assert.ok(traffic(record).some((line) => line.result?.outcome?.outcome === "cancelled"));
      await adapter.handleCommand({ type: "get_messages", id: "m" }, host);
      const messages = (response(responses, "m").data as { messages: unknown[] }).messages;
      assert.equal(JSON.stringify(messages.at(-1)).includes("stream one"), false);
      assert.equal(readdirSync(sessionDir).filter((name) => name.endsWith(".jsonl")).length, leave === "abort" ? 1 : 2);
    } finally {
      await shutdown(booted);
    }
  });
}

test("R13M-12: a cancellation timeout refuses the next prompt before reusing a live stream", { timeout: 20_000 }, async (t) => {
  const booted = await boot();
  const { adapter, host, events, responses, record } = booted;
  try {
    await adapter.handleCommand({ type: "prompt", id: "p1", message: "stream one" }, host);
    await waitUntil("the first answer", () => answerText(events, 0).length > 0);
    await adapter.handleCommand({ type: "abort" }, host);
    const left = events.length;
    // Advance the bridge's deadline while the child still has updates to send.
    t.mock.timers.enable({ apis: ["setTimeout"] });
    const next = adapter.handleCommand({ type: "prompt", id: "p2", message: "stream two" }, host);
    t.mock.timers.tick(10_001);
    t.mock.timers.reset();
    await next;
    assert.equal(response(responses, "p2").success, false);
    assert.match(String(response(responses, "p2").error), /cancel/i);
    assert.equal(traffic(record).filter((row) => row.method === "session/prompt").length, 1);
    assert.equal(answerText(events, left), "");
    await adapter.handleCommand({ type: "prompt", id: "p3", message: "usage" }, host);
    await waitUntil("a clean reply", () => answerText(events, left).includes("Counted"));
    assert.equal(answerText(events, left), "Counted");
  } finally {
    await shutdown(booted);
  }
});

test("R12M-45: a History chat opened over a running answer replays without that answer", { timeout: 20_000 }, async () => {
  const booted = await boot();
  const { adapter, host, events, responses, sessionDir } = booted;
  try {
    const saved = join(sessionDir, "agy-saved.jsonl");
    writeSessionPrelude(saved, "Earlier question", booted.project);
    rememberSession(sessionDir, saved, "saved-1");
    await adapter.handleCommand({ type: "prompt", id: "p1", message: "stream one" }, host);
    await waitUntil("the first answer", () => answerText(events, 0).length > 0);
    await adapter.handleCommand({ type: "switch_session", id: "open", sessionPath: saved }, host);
    assert.equal(response(responses, "open").success, true);
    await adapter.handleCommand({ type: "get_messages", id: "m" }, host);
    const messages = JSON.stringify((response(responses, "m").data as { messages: unknown[] }).messages);
    assert.match(messages, /Restored answer/);
    assert.equal(messages.includes("stream one"), false, messages);
  } finally {
    await shutdown(booted);
  }
});

test("R11M-02: an agy prompt sent while a History chat opens goes to that chat", { timeout: 20_000 }, async () => {
  const prepared = prepare();
  const listFile = join(prepared.dir, "listed.json");
  writeFileSync(listFile, JSON.stringify([{ sessionId: "old-1", cwd: prepared.project, title: "Old one", updatedAt: "2026-01-01T00:00:00Z" }]));
  prepared.env.FAKE_SESSIONS_FILE = listFile;
  const booted = await boot(prepared);
  const { adapter, host, events, responses, record } = booted;
  const prompts = () => traffic(record).filter((line) => line.method === "session/prompt").map((line) => [line.params.sessionId, line.params.prompt.at(-1).text]);
  const sessionPath = join(prepared.sessionDir, "agy-old-1.jsonl");
  try {
    await adapter.handleCommand({ type: "prompt", id: "p1", message: "usage one" }, host);
    await waitUntil("first turn end", () => count(events, "agent_end") === 1);

    const switching = adapter.handleCommand({ type: "switch_session", id: "sw", sessionPath }, host);
    await adapter.handleCommand({ type: "prompt", id: "p2", message: "usage two" }, host);
    await switching;
    await waitUntil("second turn end", () => count(events, "agent_end") === 2);
    assert.deepEqual(prompts(), [["new-1", "usage one"], ["old-1", "usage two"]]);
    assert.deepEqual(responses.slice(-2).map((item) => [item.id, item.success]), [["sw", true], ["p2", true]]);
    assert.match(readFileSync(sessionPath, "utf8"), /usage two/);

    // A new chat picked before the row opened wins, and so does what is typed for it.
    const reopening = adapter.handleCommand({ type: "switch_session", id: "sw2", sessionPath }, host);
    const fresh = adapter.handleCommand({ type: "new_session", id: "n" }, host);
    await adapter.handleCommand({ type: "prompt", id: "p3", message: "usage three" }, host);
    await Promise.all([reopening, fresh]);
    await waitUntil("third turn end", () => count(events, "agent_end") === 3);
    assert.deepEqual(prompts().at(-1), ["new-2", "usage three"]);
  } finally {
    await shutdown(booted);
  }
});

test("R11M-02: a prompt for a chat that does not open is refused, not sent to the chat before it", { timeout: 20_000 }, async () => {
  const booted = await boot(prepare({ FAKE_LOAD_FAIL: "1" }));
  const { adapter, host, events, responses, record, sessionDir } = booted;
  const sessionPath = join(sessionDir, "agy-gone.jsonl");
  writeSessionPrelude(sessionPath, "Old question", booted.project);
  rememberSession(sessionDir, sessionPath, "gone");
  const sent = () => traffic(record).filter((line) => line.method === "session/prompt").length;
  try {
    const switching = adapter.handleCommand({ type: "switch_session", id: "sw", sessionPath }, host);
    await adapter.handleCommand({ type: "prompt", id: "p1", message: "usage one" }, host);
    await switching;
    assert.equal(response(responses, "sw").success, false);
    assert.equal(response(responses, "p1").success, false);
    assert.equal(sent(), 0);
    // The chat that stayed open takes the next message.
    await adapter.handleCommand({ type: "prompt", id: "p2", message: "usage two" }, host);
    await waitUntil("turn end", () => count(events, "agent_end") === 1);
    assert.equal(sent(), 1);
  } finally {
    await shutdown(booted);
  }
});

test("R11L-91: a History chat that does not open leaves the open chat as it was", { timeout: 20_000 }, async () => {
  const booted = await boot(prepare({ FAKE_LOAD_FAIL: "1" }));
  const { adapter, host, events, responses, record, sessionDir } = booted;
  const gone = join(sessionDir, "agy-gone.jsonl");
  const read = async (id: string) => {
    await adapter.handleCommand({ type: "get_messages", id: `${id}-m` }, host);
    await adapter.handleCommand({ type: "get_state", id: `${id}-s` }, host);
    await adapter.handleCommand({ type: "get_session_stats", id: `${id}-u` }, host);
    return ["m", "s", "u"].map((part) => response(responses, `${id}-${part}`).data);
  };
  try {
    await adapter.handleCommand({ type: "set_mode", id: "mode", modeId: "accept-edits" }, host);
    await adapter.handleCommand({ type: "prompt", id: "p1", message: "usage one" }, host);
    await waitUntil("first turn", () => count(events, "agent_end") === 1);
    writeSessionPrelude(gone, "Old question", booted.project);
    rememberSession(sessionDir, gone, "gone");
    const before = await read("before");
    assert.match(JSON.stringify(before[0]), /usage one.*Counted/);
    assert.equal((before[1] as { mode: { id: string } }).mode.id, "accept-edits");

    await adapter.handleCommand({ type: "switch_session", id: "sw", sessionPath: gone }, host);
    assert.equal(response(responses, "sw").success, false);
    assert.deepEqual(await read("after"), before);

    await adapter.handleCommand({ type: "prompt", id: "p2", message: "usage two" }, host);
    await waitUntil("second turn", () => count(events, "agent_end") === 2);
    assert.equal(traffic(record).filter((line) => line.method === "session/prompt").at(-1)?.params.sessionId, "new-1");
    const [messages] = await read("later");
    assert.deepEqual((messages as { messages: { role: string }[] }).messages.map((row) => row.role), ["user", "assistant", "user", "assistant"]);
    assert.doesNotMatch(readFileSync(gone, "utf8"), /usage two/);
  } finally {
    await shutdown(booted);
  }
});

test("agy without systemPrompt.append: a session loaded at once gets no instructions; a failed first prompt keeps them", { timeout: 20_000 }, async () => {
  const prepared = prepare({ FAKE_NO_APPEND: "1" });
  const listFile = join(prepared.dir, "listed.json");
  writeFileSync(listFile, JSON.stringify([{ sessionId: "old-1", cwd: prepared.project, title: "Old one", updatedAt: "2026-01-01T00:00:00Z" }]));
  prepared.env.FAKE_SESSIONS_FILE = listFile;
  const booted = await boot(prepared);
  const { adapter, host, events, responses, record } = booted;
  const prompts = () => traffic(record).filter((line) => line.method === "session/prompt").map((line) => line.params.prompt.at(-1).text);
  try {
    // Boot opened a session/new for the catalog; picking an old conversation must not inherit its prefix.
    await adapter.handleCommand({ type: "switch_session", id: "sw", sessionPath: join(prepared.sessionDir, "agy-old-1.jsonl") }, host);
    assert.equal(response(responses, "sw").success, true);
    await adapter.handleCommand({ type: "prompt", id: "p1", message: "usage one" }, host);
    await waitUntil("first turn end", () => count(events, "agent_end") === 1);
    assert.deepEqual(prompts(), ["usage one"]);

    // In a new session, a first prompt agy refuses does not spend the instructions.
    await adapter.handleCommand({ type: "new_session", id: "n" }, host);
    await adapter.handleCommand({ type: "prompt", id: "p2", message: "fail two" }, host);
    await waitUntil("failed turn end", () => count(events, "agent_end") === 2);
    await adapter.handleCommand({ type: "prompt", id: "p3", message: "usage three" }, host);
    await waitUntil("third turn end", () => count(events, "agent_end") === 3);
    assert.deepEqual(prompts().slice(1), ["Be terse.\n\nfail two", "Be terse.\n\nusage three"]);
  } finally {
    await shutdown(booted);
  }
});

test("agy session/list import pages, survives a restart, and a picked session replays quietly", { timeout: 20_000 }, async () => {
  const prepared = prepare();
  const rows = [
    { sessionId: "old-1", cwd: prepared.project, title: "Old one", updatedAt: "2026-01-01T00:00:00Z" },
    { sessionId: "far", cwd: prepared.dir, title: "Other folder", updatedAt: "2026-01-01T00:00:00Z" },
    { sessionId: "old-2", cwd: prepared.project, title: "Old two", updatedAt: "2026-01-03T00:00:00Z" },
  ];
  const listFile = join(prepared.dir, "listed.json");
  writeFileSync(listFile, JSON.stringify(rows));
  prepared.env.FAKE_SESSIONS_FILE = listFile;
  const first = await boot(prepared);
  const mirrors = () => readdirSync(prepared.sessionDir).filter((name) => name.endsWith(".jsonl")).sort();
  try {
    assert.deepEqual(mirrors(), ["agy-old-1.jsonl", "agy-old-2.jsonl"]);
    const lists = traffic(prepared.record).filter((line) => line.method === "session/list");
    assert.deepEqual(lists.map((line) => line.params.cursor ?? null), [null, "2"]);
  } finally {
    await first.adapter.stop();
  }

  const second = await boot(prepared);
  const { adapter, host, events, responses, record } = second;
  try {
    assert.deepEqual(mirrors(), ["agy-old-1.jsonl", "agy-old-2.jsonl"]);
    await adapter.handleCommand({ type: "get_state", id: "first" }, host);
    const before = events.length;
    await adapter.handleCommand(
      { type: "switch_session", id: "sw", sessionPath: join(prepared.sessionDir, "agy-old-2.jsonl") },
      host
    );
    assert.equal(response(responses, "sw").success, true);
    // Replayed history stays out of the live stream; only the restored mode is announced.
    assert.deepEqual(events.slice(before).map((event) => event.type), ["mode_changed"]);
    const loaded = traffic(record).find((line) => line.method === "session/load");
    assert.equal(loaded?.params.sessionId, "old-2");
    assert.deepEqual(loaded?.params._meta, { antigravity: { systemPrompt: { append: "Be terse." } } });
    const modes = traffic(record).filter((line) => line.method === "session/set_config_option" && line.params.configId === "mode");
    assert.equal(modes.at(-1)?.params.sessionId, "old-2");
    await adapter.handleCommand({ type: "get_messages", id: "history" }, host);
    const blob = JSON.stringify(response(responses, "history").data);
    assert.match(blob, /Earlier question/);
    assert.match(blob, /Restored answer/);
    // The replayed tool call keeps its typed card.
    const messages = (response(responses, "history").data as { messages: Record<string, unknown>[] }).messages;
    const written = messages.find((message) => message.role === "toolResult");
    assert.equal((written?.detail as Record<string, unknown>)?.kind, "write");
    assert.match(String((written?.detail as Record<string, unknown>)?.diff), /\+@misc\{x\}/);
    assert.equal(written?.status, "completed");

    // A session started in a terminal meanwhile appears on refresh_sessions, once.
    writeFileSync(listFile, JSON.stringify([...rows, { sessionId: "new-1", cwd: prepared.project, title: "From the terminal", updatedAt: "2026-01-04T00:00:00Z" }]));
    await adapter.handleCommand({ type: "refresh_sessions", id: "r1" }, host);
    assert.deepEqual(response(responses, "r1").data, { imported: 1 });
    await adapter.handleCommand({ type: "refresh_sessions", id: "r2" }, host);
    assert.deepEqual(response(responses, "r2").data, { imported: 0 });
    assert.deepEqual(mirrors(), ["agy-new-1.jsonl", "agy-old-1.jsonl", "agy-old-2.jsonl"]);
    writeFileSync(listFile, JSON.stringify(rows));

    await adapter.handleCommand({ type: "prompt", id: "p", message: "touch it" }, host);
    await waitUntil("approval", () => count(events, "approval_request") === 1);
    await adapter.handleCommand({ type: "abort", id: "stop" }, host);
    await adapter.handleCommand({ type: "new_session", id: "fresh" }, host);
    assert.deepEqual(mirrors(), ["agy-new-1.jsonl", "agy-old-1.jsonl", "agy-old-2.jsonl"]);
    writeFileSync(join(prepared.sessionDir, "claude-x.jsonl"), "");
    await adapter.handleCommand(
      { type: "switch_session", id: "foreign", sessionPath: join(prepared.sessionDir, "claude-x.jsonl") },
      host
    );
    assert.match(String(response(responses, "foreign").error), /another assistant \(claude\)/);
  } finally {
    await shutdown(second);
  }
});

test("a missing or signed-out Antigravity CLI is reported without forwarding its error text", { timeout: 20_000 }, async () => {
  const empty = mkdtempSync(join(tmpdir(), "pitex-agy-empty-"));
  try {
    const missing = new AcpAdapter(AGY);
    await missing.start({ cwd: empty, sessionDir: empty, env: { PATH: "", HOME: empty, AGY_PATH: "" } });
    assert.equal(missing.unavailableReason, AGY.missing);
    const responses: Record<string, unknown>[] = [];
    await missing.handleCommand({ type: "prompt", id: "p", message: "Hi" }, {
      emit() {},
      respond(command, success, data, error, id) {
        responses.push({ command, success, error, id });
      },
    });
    assert.equal(responses[0]?.success, false);
    assert.match(String(responses[0]?.error), /run `agy` and sign in/);
  } finally {
    rmSync(empty, { recursive: true, force: true });
  }

  const signedOut = await boot(prepare({ FAKE_AUTH: "fail" }));
  try {
    assert.equal(signedOut.adapter.unavailableReason, AGY.signedOut);
    assert.equal((signedOut.adapter.unavailableReason ?? "").includes("secret-xyz"), false);
    assert.equal(traffic(signedOut.record).some((line) => line.method === "authenticate"), false);
  } finally {
    await shutdown(signedOut);
  }
});

test("a signed-out agy prompt ends as a signed_out turn, and works once the user has signed in", { timeout: 20_000 }, async () => {
  const prepared = prepare();
  const authFile = join(prepared.dir, "auth");
  writeFileSync(authFile, "fail");
  prepared.env.FAKE_AUTH_FILE = authFile;
  const booted = await boot(prepared);
  const { adapter, host, events, responses } = booted;
  try {
    assert.equal(adapter.unavailableReason, AGY.signedOut);
    await adapter.handleCommand({ type: "prompt", id: "p1", message: "hello" }, host);
    assert.equal(response(responses, "p1").success, true);
    const failed = events.find((event) => event.type === "agent_end");
    assert.deepEqual([failed?.outcome, failed?.code], ["failed", "signed_out"]);
    assert.equal(count(events, "backend_reconnected"), 0);
    // The user signs in; Retry connects again and the turn runs.
    writeFileSync(authFile, "ok");
    // R12L-03: the host hears it, asks again and sets the saved model before the message goes out.
    const asking: AdapterHost = {
      emit(event) {
        host.emit(event);
        if (event.type !== "backend_reconnected") return;
        setTimeout(async () => {
          await adapter.handleCommand({ type: "get_available_models", id: "models" }, host);
          setTimeout(() => void adapter.handleCommand({ type: "set_model", id: "model", modelId: "orch" }, host), 60);
        }, 60);
      },
      respond: host.respond,
    };
    await adapter.handleCommand({ type: "prompt", id: "p2", message: "usage please" }, asking);
    assert.equal(response(responses, "p2").success, true);
    assert.equal(adapter.unavailableReason, null);
    assert.equal(count(events, "backend_reconnected"), 1);
    assert.equal((response(responses, "models").data as { models: unknown[] }).models.length, 2);
    await waitUntil("second turn end", () => count(events, "agent_end") === 2);
    const wire = traffic(prepared.record);
    const chosen = wire.findIndex((line) => line.method === "session/set_config_option" && line.params.value === "orch");
    assert.ok(chosen >= 0 && chosen < wire.findIndex((line) => line.method === "session/prompt"), "the model is set before the prompt");
    assert.equal(events.filter((event) => event.type === "agent_end").at(-1)?.outcome, "completed");
  } finally {
    await shutdown(booted);
  }
});

test("agy images go out as ACP image content ahead of the text; no image capability refuses them", async () => {
  const booted = await boot();
  const image = { type: "image", mimeType: "image/png", data: "iVBORw0KGgo=" };
  try {
    await booted.adapter.handleCommand({ type: "get_state", id: "state" }, booted.host);
    assert.deepEqual((response(booted.responses, "state").data as Record<string, unknown>).capabilities, {
      steer: false,
      images: true,
    });
    await booted.adapter.handleCommand({ type: "prompt", id: "p", message: "fswrite colour?", images: [image] }, booted.host);
    await waitUntil("prompt sent", () => traffic(booted.record).some((line) => line.method === "session/prompt"));
    const sent = traffic(booted.record).find((line) => line.method === "session/prompt");
    assert.deepEqual(sent?.params.prompt, [
      { type: "image", mimeType: "image/png", data: "iVBORw0KGgo=" },
      { type: "text", text: "fswrite colour?" },
    ]);
    // R11L-39: the chat and its History file say that the prompt had an image, without its data.
    const saved = { role: "user", content: [{ type: "text", text: "fswrite colour?" }, { type: "image", mimeType: "image/png" }] };
    await booted.adapter.handleCommand({ type: "get_messages", id: "m" }, booted.host);
    assert.deepEqual((response(booted.responses, "m").data as { messages: unknown[] }).messages[0], saved);
    const file = readdirSync(booted.sessionDir).find((name) => name.endsWith(".jsonl"))!;
    assert.deepEqual(JSON.parse(readFileSync(join(booted.sessionDir, file), "utf8").split("\n")[1]).message, saved);
  } finally {
    await shutdown(booted);
  }

  const plain = await boot(prepare({ FAKE_NO_IMAGE: "1" }));
  try {
    await plain.adapter.handleCommand({ type: "get_state", id: "state" }, plain.host);
    assert.equal((response(plain.responses, "state").data as { capabilities: { images: boolean } }).capabilities.images, false);
    await plain.adapter.handleCommand({ type: "prompt", id: "p", message: "colour?", images: [image] }, plain.host);
    const refused = response(plain.responses, "p");
    assert.equal(refused.success, false);
    assert.match(String(refused.error), /does not accept images/);
    assert.equal(traffic(plain.record).some((line) => line.method === "session/prompt"), false);
  } finally {
    await shutdown(plain);
  }
});

test("agy usage_update and the prompt result usage are pushed as pi usage_update", { timeout: 20_000 }, async () => {
  const booted = await boot();
  const { adapter, host, events, responses } = booted;
  try {
    await adapter.handleCommand({ type: "prompt", id: "p", message: "usage please" }, host);
    await waitUntil("turn end", () => count(events, "agent_end") === 1);
    const usage = events.filter((event) => event.type === "usage_update");
    assert.deepEqual(
      { contextUsed: usage[0].contextUsed, contextMax: usage[0].contextMax, costUsd: usage[0].costUsd },
      { contextUsed: 70, contextMax: 100, costUsd: 0.25 }
    );
    const last = usage.at(-1) as Record<string, unknown>;
    assert.equal(last.inputTokens, 50);
    assert.equal(last.cachedInputTokens, 6);
    assert.equal(last.outputTokens, 20);
    assert.equal(last.thinkingTokens, 4);
    assert.equal(last.contextUsed, 70);
    assert.ok(events.indexOf(last) < events.findIndex((event) => event.type === "agent_end"), "usage lands before agent_end");
    assert.equal(events.find((event) => event.type === "agent_end")?.outcome, "completed");
    await adapter.handleCommand({ type: "get_session_stats", id: "stats" }, host);
    const stats = response(responses, "stats").data as { cost: number; contextUsage: { percent: number } };
    assert.equal(stats.cost, 0.25);
    assert.equal(stats.contextUsage.percent, 70);
  } finally {
    await shutdown(booted);
  }
});

test("ACP session updates become pi transcript events", () => {
  const state = createStreamState();
  const events = [
    ...mapSessionUpdate({ sessionUpdate: "agent_thought_chunk", content: { type: "text", text: "Think" } }, state),
    ...mapSessionUpdate({ sessionUpdate: "agent_message_chunk", content: { type: "text", text: "Hello" } }, state),
    ...mapSessionUpdate({ sessionUpdate: "agent_message_chunk", content: { type: "text", text: " there" } }, state),
    ...mapSessionUpdate(
      {
        sessionUpdate: "tool_call",
        toolCallId: "c1",
        kind: "execute",
        status: "pending",
        rawInput: { command: "latexmk" },
      },
      state
    ),
    ...mapSessionUpdate(
      { sessionUpdate: "tool_call_update", toolCallId: "c1", status: "in_progress", rawOutput: "ok" },
      state
    ),
    ...mapSessionUpdate(
      {
        sessionUpdate: "tool_call_update",
        toolCallId: "c1",
        kind: "execute",
        status: "completed",
        rawInput: { command: "latexmk" },
        rawOutput: "ok",
      },
      state
    ),
    ...mapSessionUpdate(
      { sessionUpdate: "plan", entries: [{ content: "Write", status: "pending" }] },
      state
    ),
    ...mapSessionUpdate({ sessionUpdate: "future_update", content: { type: "text", text: "nope" } }, state),
    ...closeTurn(state, "end_turn"),
  ];
  assert.deepEqual(
    events.map((event) => event.type).filter((type) => type !== "message_update"),
    [
      "agent_start",
      "message_start",
      "tool_execution_start",
      "tool_execution_update",
      "tool_execution_end",
      "todo_update",
      "message_end",
      "turn_end",
      "agent_end",
    ]
  );
  const deltas = events
    .map((event) => event.assistantMessageEvent as { type?: string; delta?: string } | undefined)
    .filter((delta) => delta?.type === "thinking_delta" || delta?.type === "text_delta")
    .map((delta) => delta?.delta);
  assert.deepEqual(deltas, ["Think", "Hello", " there"]);
  const tool = events.find((event) => event.type === "tool_execution_start" && event.toolCallId === "c1");
  assert.equal(tool?.toolName, "bash");
  assert.deepEqual(tool?.args, { command: "latexmk" });
  const plan = events.find((event) => event.type === "todo_update");
  assert.deepEqual(plan?.items, [{ text: "Write", status: "pending" }]);
  assert.equal(events.some((event) => event.toolCallId === "acp-plan" || event.toolName === "plan"), false);
  const end = events.find((event) => event.type === "message_end");
  assert.equal((end?.message as { stopReason?: string }).stopReason, "stop");
  assert.equal(state.turnOpen, false);

  const again = mapSessionUpdate(
    { sessionUpdate: "plan", entries: [{ content: "Next", status: "pending" }] },
    state
  );
  assert.deepEqual(again, [{ type: "todo_update", items: [{ text: "Next", status: "pending" }], turnId: state.turnId }]);
  const cancelled = closeTurn(state, "cancelled");
  const failed = cancelled.find((event) => event.type === "message_end");
  assert.equal((failed?.message as { stopReason?: string; errorMessage?: string }).stopReason, "error");
  assert.equal((failed?.message as { errorMessage?: string }).errorMessage, "The turn was cancelled.");

  const edit = mapSessionUpdate(
    {
      sessionUpdate: "tool_call",
      toolCallId: "e1",
      kind: "edit",
      status: "pending",
      locations: [{ path: "main.tex" }],
    },
    createStreamState()
  );
  assert.equal(edit[2]?.toolName, "edit");
  assert.deepEqual(edit[2]?.args, { path: "main.tex" });

  const history = createHistory();
  pushUserMessage(history, "Hi");
  recordSessionUpdate(history, { sessionUpdate: "agent_thought_chunk", content: { type: "text", text: "Think" } });
  recordSessionUpdate(history, { sessionUpdate: "agent_message_chunk", content: { type: "text", text: "Hello" } });
  recordSessionUpdate(history, {
    sessionUpdate: "tool_call",
    toolCallId: "c1",
    kind: "execute",
    status: "completed",
    rawInput: { command: "ls" },
    rawOutput: "main.tex",
  });
  const messages = historyMessages(history);
  assert.deepEqual(messages[0], { role: "user", content: [{ type: "text", text: "Hi" }] });
  const assistant = messages[1] as { role: string; content: { type: string }[] };
  assert.equal(assistant.role, "assistant");
  assert.deepEqual(
    assistant.content.map((block) => block.type),
    ["thinking", "text", "toolCall"]
  );
  const result = messages[2] as {
    role: string;
    toolCallId: string;
    toolName: string;
    isError: boolean;
    content: { type: string; text: string }[];
  };
  assert.equal(result.role, "toolResult");
  assert.equal(result.toolCallId, "c1");
  assert.equal(result.toolName, "bash");
  assert.equal(result.isError, false);
  assert.deepEqual(result.content, [{ type: "text", text: "main.tex" }]);
  assert.equal((messages[2] as { status?: string }).status, "completed");

  // A call still in progress when the replayed turn ends was canceled, as in a Claude replay.
  recordSessionUpdate(history, { sessionUpdate: "tool_call", toolCallId: "c2", kind: "edit", status: "in_progress", rawInput: { path: "a.tex" } });
  const open = historyMessages(history).at(-1) as { status?: string; isError?: boolean };
  assert.equal(open.status, "canceled");
  assert.equal(open.isError, true);
});

test("R11L-38: text after a tool call is a segment of its own, below the tool card", () => {
  const updates: Record<string, unknown>[] = [
    { sessionUpdate: "agent_thought_chunk", content: { type: "text", text: "Plan" } },
    { sessionUpdate: "agent_message_chunk", content: { type: "text", text: "I will build." } },
    { sessionUpdate: "tool_call", toolCallId: "c1", kind: "execute", status: "in_progress", rawInput: { command: "latexmk" } },
    // Updates of the same call split nothing.
    { sessionUpdate: "agent_message_chunk", content: { type: "text", text: "It" } },
    { sessionUpdate: "tool_call_update", toolCallId: "c1", status: "completed", rawOutput: "ok" },
    { sessionUpdate: "agent_thought_chunk", content: { type: "text", text: "Check" } },
    { sessionUpdate: "agent_message_chunk", content: { type: "text", text: " built." } },
  ];
  for (const messageId of [undefined, "msg-1"]) {
    const state = createStreamState();
    const events = [...updates.flatMap((update) => mapSessionUpdate(messageId ? { ...update, messageId } : update, state)), ...closeTurn(state, "end_turn")];
    const shown = events.flatMap((event) => {
      if (event.type === "tool_execution_start") return ["tool"];
      const delta = event.assistantMessageEvent as { type: string; contentIndex: number; delta?: string } | undefined;
      return delta ? [`${delta.type} ${delta.contentIndex}${delta.delta ? ` ${delta.delta}` : ""}`] : [];
    });
    assert.deepEqual(shown, [
      "thinking_start 0", "thinking_delta 0 Plan", "text_start 1", "text_delta 1 I will build.",
      "tool",
      "text_start 2", "text_delta 2 It", "thinking_start 3", "thinking_delta 3 Check", "text_delta 2  built.",
    ]);
    // The hosts write message_end over the last segment.
    const end = events.find((event) => event.type === "message_end")?.message as { content: unknown[] };
    assert.deepEqual(end.content, [{ type: "thinking", thinking: "Check" }, { type: "text", text: "It built." }]);
  }
});

test("permission decisions select an offered ACP option", () => {
  const options = [
    { optionId: "allow-once", kind: "allow_once" },
    { optionId: "allow-always", kind: "allow_always" },
    { optionId: "reject-once", kind: "reject_once" },
  ];
  const view = approvalFromPermission(42, {
    toolCall: { kind: "execute", title: "Run latexmk", rawInput: { command: "latexmk main.tex" } },
    options,
  });
  assert.equal(view.id, "42");
  assert.equal(view.kind, "command");
  assert.match(view.detail, /latexmk main\.tex/);
  assert.deepEqual(permissionResult("approve", options), { outcome: { outcome: "selected", optionId: "allow-once" } });
  assert.deepEqual(permissionResult("always_allow", options), {
    outcome: { outcome: "selected", optionId: "allow-always" },
  });
  assert.deepEqual(permissionResult("deny", options), { outcome: { outcome: "selected", optionId: "reject-once" } });
  assert.deepEqual(permissionResult("nope", options), { outcome: { outcome: "selected", optionId: "reject-once" } });
  assert.deepEqual(permissionResult("approve", [{ optionId: "always", kind: "allow_always" }]), {
    outcome: { outcome: "selected", optionId: "always" },
  });
  assert.deepEqual(permissionResult("deny", [{ optionId: "once", kind: "allow_once" }]), {
    outcome: { outcome: "cancelled" },
  });
  assert.deepEqual(cancelledPermission(), { outcome: { outcome: "cancelled" } });
});

test("the model catalog comes only from config options", () => {
  const config = catalogFromAcp({
    configOptions: [
      {
        id: "model",
        category: "model",
        currentValue: "gemini-x",
        options: [
          { value: "gemini-x", name: "Gemini X" },
          { value: "orch", name: "Orchestrator" },
        ],
      },
      {
        id: "thought",
        category: "thought_level",
        currentValue: "high",
        options: [
          { value: "low", name: "Low" },
          { value: "high", name: "High" },
        ],
      },
    ],
    // agy folds the effort into these ids; they must not mix into the config ids.
    models: { currentModelId: "gemini-x-high", availableModels: [{ modelId: "gemini-x-high", name: "Gemini X (High)" }] },
  }, AGY);
  assert.equal(config.modelConfigId, "model");
  assert.equal(config.effortConfigId, "thought");
  assert.equal(config.currentModelId, "gemini-x");
  assert.deepEqual(config.efforts, ["low", "high"]);
  assert.equal(config.currentEffort, "high");
  assert.deepEqual(visibleModels(config.models), [
    { id: "gemini-x", provider: "agy", name: "Gemini X" },
    { id: "orch", provider: "agy", name: "Orchestrator" },
  ]);
  assert.deepEqual(catalogFromAcp({ models: { availableModels: [{ modelId: "only-here" }] } }, AGY).models, []);
});

test("a prompt or steer sent mid-turn waits and runs after the turn ends", { timeout: 20_000 }, async () => {
  const booted = await boot();
  const { adapter, host, events, responses, record } = booted;
  const prompts = () => traffic(record).filter((line) => line.method === "session/prompt");
  try {
    await adapter.handleCommand({ type: "prompt", id: "p1", message: "First" }, host);
    await waitUntil("approval 1", () => count(events, "approval_request") === 1);
    await adapter.handleCommand({ type: "steer", id: "later", message: "Queued follow-up" }, host);
    assert.equal(response(responses, "later").success, true);
    assert.deepEqual(response(responses, "later").data, { queued: true });
    assert.equal(prompts().length, 1);
    const first = events.find((event) => event.type === "approval_request");
    await adapter.handleCommand({ type: "approval_response", id: String(first?.id), decision: "approve" }, host);
    await waitUntil("approval 2", () => count(events, "approval_request") === 2);
    assert.equal(prompts()[1]?.params.prompt[0].text, "Queued follow-up");
    const firstEnd = events.findIndex((event) => event.type === "agent_end");
    const secondStart = events.findIndex((event, index) => index > firstEnd && event.type === "agent_start");
    assert.ok(firstEnd >= 0 && secondStart > firstEnd);
    await adapter.handleCommand({ type: "prompt", id: "p3", message: "Dropped" }, host);
    await adapter.handleCommand({ type: "abort", id: "stop" }, host);
    await new Promise((resolve) => setTimeout(resolve, 100));
    assert.equal(prompts().length, 2);
  } finally {
    await shutdown(booted);
  }
});

test("resume degrades when the CLI does not advertise loadSession", { timeout: 20_000 }, async () => {
  const booted = await boot(prepare({ FAKE_NO_LOAD: "1" }));
  const { adapter, host, events, responses, record, sessionDir } = booted;
  try {
    assert.equal(adapter.unavailableReason, null, adapter.unavailableReason ?? "");
    await adapter.handleCommand({ type: "prompt", id: "p1", message: "Hello" }, host);
    // Nothing the host could reopen after a crash or restart.
    assert.equal((response(responses, "p1").data as { sessionFile?: string } | undefined)?.sessionFile, undefined);
    await waitUntil("approval", () => count(events, "approval_request") === 1);
    const approval = events.find((event) => event.type === "approval_request");
    await adapter.handleCommand({ type: "approval_response", id: String(approval?.id), decision: "approve" }, host);
    await waitUntil("turn", () => count(events, "agent_end") === 1);
    await adapter.handleCommand({ type: "get_state", id: "state" }, host);
    assert.equal((response(responses, "state").data as { sessionFile?: string }).sessionFile, undefined);
    const sessionPath = join(sessionDir, readdirSync(sessionDir).find((name) => name.endsWith(".jsonl")) ?? "");
    await adapter.handleCommand(
      { type: "switch_session", id: "missing", sessionPath: join(sessionDir, "missing.jsonl") },
      host
    );
    assert.match(String(response(responses, "missing").error), /no Antigravity CLI session/);
    await adapter.handleCommand({ type: "switch_session", id: "saved", sessionPath }, host);
    assert.equal(response(responses, "saved").success, false);
    assert.equal(response(responses, "saved").error, AGY.noResume);
    assert.equal(traffic(record).some((line) => line.method === "session/load"), false);
  } finally {
    await shutdown(booted);
  }
});

test("an agy that exits mid-turn still ends the turn and reports the failure", { timeout: 20_000 }, async () => {
  const booted = await boot();
  const { adapter, host, events } = booted;
  try {
    await adapter.handleCommand({ type: "prompt", id: "p", message: "crash now" }, host);
    await waitUntil("agent_end", () => count(events, "agent_end") === 1);
    assert.equal(count(events, "turn_end"), 1);
    assert.ok(events.findIndex((event) => event.type === "turn_end") < events.findIndex((event) => event.type === "agent_end"));
    assert.ok(events.some((event) => event.type === "extension_error"));
    await new Promise((resolve) => setTimeout(resolve, 100));
    assert.equal(count(events, "agent_end"), 1);
  } finally {
    await shutdown(booted);
  }
});

test("R11L-37: after agy exits, the next message starts it again on the same chat", { timeout: 20_000 }, async () => {
  const booted = await boot();
  const { adapter, host, events, responses, record, sessionDir } = booted;
  const sent = () => traffic(record).filter((line) => line.method === "session/prompt").map((line) => [line.params.sessionId, line.params.prompt.at(-1).text]);
  const files = () => readdirSync(sessionDir).filter((name) => name.endsWith(".jsonl"));
  try {
    await adapter.handleCommand({ type: "prompt", id: "p1", message: "crash now" }, host);
    await waitUntil("the crash", () => count(events, "extension_error") === 1 && count(events, "agent_end") === 1);
    assert.notEqual(adapter.unavailableReason, null);
    const [file] = files();

    // Two sent at once wait for one restart.
    await Promise.all([
      adapter.handleCommand({ type: "prompt", id: "p2", message: "usage two" }, host),
      adapter.handleCommand({ type: "prompt", id: "p3", message: "usage three" }, host),
    ]);
    await waitUntil("both turns", () => count(events, "agent_end") === 3);
    assert.deepEqual([response(responses, "p2").success, response(responses, "p3").success], [true, true]);
    assert.equal(adapter.unavailableReason, null);
    assert.deepEqual(sent(), [["new-1", "crash now"], ["new-1", "usage two"], ["new-1", "usage three"]]);
    assert.equal(traffic(record).filter((line) => line._spawn).length, 2);
    assert.deepEqual(files(), [file], "the chat keeps its History row");
    assert.match(readFileSync(join(sessionDir, file), "utf8"), /usage two/);
    assert.equal(count(events, "extension_error"), 1);

    // New chat works after an exit too.
    await adapter.handleCommand({ type: "prompt", id: "p4", message: "crash again" }, host);
    await waitUntil("the second crash", () => count(events, "extension_error") === 2 && count(events, "agent_end") === 4);
    await adapter.handleCommand({ type: "new_session", id: "n" }, host);
    assert.equal(response(responses, "n").success, true, String(response(responses, "n").error));
    await adapter.handleCommand({ type: "get_messages", id: "m" }, host);
    assert.deepEqual((response(responses, "m").data as { messages: unknown[] }).messages, []);
  } finally {
    await shutdown(booted);
  }
});

test("R11L-37: an agy that cannot start again refuses the message and says why", { timeout: 20_000 }, async () => {
  const booted = await boot();
  const { adapter, host, events, responses, env } = booted;
  try {
    await adapter.handleCommand({ type: "prompt", id: "p1", message: "crash now" }, host);
    await waitUntil("the crash", () => count(events, "extension_error") === 1 && count(events, "agent_end") === 1);
    const binary = String(env.AGY_PATH);
    writeFileSync(binary, "#!/usr/bin/env node\nprocess.exit(1);\n");
    await adapter.handleCommand({ type: "prompt", id: "p2", message: "usage two" }, host);
    assert.equal(response(responses, "p2").success, false);
    assert.ok(response(responses, "p2").error);
    assert.equal(count(events, "extension_error"), 1, "the refused message is the only new notice");
    // Reading state never starts a CLI.
    await adapter.handleCommand({ type: "get_state", id: "s" }, host);
    assert.equal(response(responses, "s").success, false);
    writeFileSync(binary, FAKE_AGY);
    await adapter.handleCommand({ type: "prompt", id: "p3", message: "usage three" }, host);
    assert.equal(response(responses, "p3").success, true, String(response(responses, "p3").error));
  } finally {
    await shutdown(booted);
  }
});

test("the bridge stops its CLI and removes its temp folder on SIGTERM and SIGHUP", { skip: process.platform === "win32", timeout: 30_000 }, async () => {
  // The last case is an app quit: SIGTERM, then the host's exit closes stdin while
  // stop() still waits for the CLI. The EOF must not cut the cleanup short.
  const cases = [
    { signal: "SIGTERM", closeStdin: false },
    { signal: "SIGHUP", closeStdin: false },
    { signal: "SIGTERM", closeStdin: true },
  ] as const;
  for (const { signal, closeStdin } of cases) {
    const prepared = prepare();
    const bridge = spawn(process.execPath, [fileURLToPath(new URL("./cli.ts", import.meta.url))], {
      cwd: prepared.project,
      env: { ...prepared.env, PITEX_CLI_ADAPTER: "agy", PITEX_SESSION_DIR: prepared.sessionDir },
      stdio: ["pipe", "pipe", "ignore"],
    });
    let output = "";
    bridge.stdout.on("data", (chunk) => (output += chunk));
    const exited = new Promise<[number | null, string | null]>((resolve) => bridge.on("exit", (code, sig) => resolve([code, sig])));
    try {
      bridge.stdin.write('{"type":"get_state","id":"s"}\n');
      await waitUntil("the bridge to start", () => output.includes('"command":"get_state"'));
      const cliDir = traffic(prepared.record).find((line) => line._spawn)?._spawn.cliDir as string;
      assert.ok(existsSync(cliDir));
      bridge.kill(signal);
      if (closeStdin) bridge.stdin.end();
      assert.deepEqual(await exited, [0, null], signal);
      assert.equal(existsSync(cliDir), false, `${signal}${closeStdin ? " then stdin EOF" : ""} removes the per-process settings folder`);
    } finally {
      bridge.kill("SIGKILL");
      rmSync(prepared.dir, { recursive: true, force: true });
    }
  }
});

function rpcOver(received: string[]): { rpc: AcpRpc; push: (chunk: string) => void } {
  const stdout = Object.assign(new EventEmitter(), { setEncoding() {} });
  const child = Object.assign(new EventEmitter(), { stdout, stdin: new EventEmitter() }) as unknown as ChildProcessWithoutNullStreams;
  const rpc = new AcpRpc("agy", child, (method) => received.push(method), () => {});
  return { rpc, push: (chunk) => stdout.emit("data", chunk) };
}

test("AcpRpc joins a line split across chunks and drops one over the host's line cap", () => {
  const received: string[] = [];
  const { push } = rpcOver(received);
  push('{"method":"a","par');
  push('ams":{}}\n\n{"method":"b"}\r\n{"method":"c"}');
  push("\n");
  assert.deepEqual(received, ["a", "b", "c"]);

  received.length = 0;
  const block = "x".repeat(1024 * 1024);
  push('{"method":"huge","params":{"pad":"');
  for (let i = 0; i <= MAX_LINE_CHARS / block.length; i++) push(block);
  push('"}}\n{"method":"after"}\n');
  assert.deepEqual(received, ["after"]);

  received.length = 0;
  push(`{"method":"huge","params":{"pad":"${"x".repeat(MAX_LINE_CHARS)}"}}\n{"method":"again"}\n`);
  assert.deepEqual(received, ["again"]);
});

test("AcpRpc reads one long line in small chunks in linear time", () => {
  const received: string[] = [];
  const { push } = rpcOver(received);
  const started = Date.now();
  push('{"method":"long","params":{"pad":"');
  const piece = "x".repeat(4096);
  for (let i = 0; i < 4096; i++) push(piece);
  push('"}}\n');
  assert.deepEqual(received, ["long"]);
  assert.ok(Date.now() - started < 1000, `took ${Date.now() - started} ms`);
});

test("a session update after abort does not reopen the turn", { timeout: 20_000 }, async () => {
  const booted = await boot();
  const { adapter, host, events } = booted;
  try {
    await adapter.handleCommand({ type: "prompt", id: "p1", message: "late reply" }, host);
    await waitUntil("approval", () => count(events, "approval_request") === 1);
    await adapter.handleCommand({ type: "abort", id: "stop" }, host);
    await waitUntil("cancelled", () => count(events, "agent_end") === 1);
    await new Promise((resolve) => setTimeout(resolve, 120));
    assert.equal(JSON.stringify(events).includes("after stop"), false);
    const end = events.findLastIndex((event) => event.type === "agent_end");
    assert.equal(events.slice(end + 1).some((event) => event.type === "agent_start"), false);
  } finally {
    await shutdown(booted);
  }
});

test("R11L-100: an approval request that arrives after Stop is cancelled, not shown", { timeout: 20_000 }, async () => {
  const booted = await boot();
  const { adapter, host, events, record } = booted;
  const answers = () => traffic(record).filter((line) => !line.method && line.result?.outcome).map((line) => [line.id, line.result.outcome]);
  try {
    await adapter.handleCommand({ type: "prompt", id: "p1", message: "late card" }, host);
    await waitUntil("approval", () => count(events, "approval_request") === 1);
    await adapter.handleCommand({ type: "abort", id: "stop" }, host);
    await waitUntil("both answers", () => answers().length === 2);
    assert.deepEqual(answers(), [[500, { outcome: "cancelled" }], [501, { outcome: "cancelled" }]]);
    assert.equal(count(events, "approval_request"), 1);
    // The next turn asks as usual.
    await adapter.handleCommand({ type: "prompt", id: "p2", message: "touch it" }, host);
    await waitUntil("approval of the next turn", () => count(events, "approval_request") === 2);
  } finally {
    await shutdown(booted);
  }
});

test("closeTurn marks an unfinished tool as an error", () => {
  const state = createStreamState();
  mapSessionUpdate(
    {
      sessionUpdate: "tool_call",
      toolCallId: "c1",
      kind: "execute",
      status: "pending",
      rawInput: { command: "latexmk" },
    },
    state
  );
  const end = closeTurn(state, "end_turn").find((event) => event.type === "tool_execution_end");
  assert.equal(end?.toolCallId, "c1");
  assert.equal(end?.isError, true);
});

test("agy isolates toolPermission=request-review via --cli_dir_name without touching HOME/.gemini and cleans up on stop", { timeout: 20_000 }, async () => {
  const booted = await boot();
  const { adapter, dir, record } = booted;
  let cliDir = "";
  try {
    const spawnRow = traffic(record).find((line) => line._spawn)?._spawn as {
      argv: string[];
      cliDir: string;
      toolPermission: string;
    };
    assert.ok(spawnRow, "spawn row recorded");
    assert.ok(spawnRow.argv.includes("--cli_dir_name"), "passes --cli_dir_name");
    assert.equal(spawnRow.toolPermission, "request-review");
    cliDir = spawnRow.cliDir;
    assert.ok(existsSync(join(cliDir, "settings.json")), "isolated settings.json exists while running");
    assert.equal(existsSync(join(dir, ".gemini")), false, "never creates or modifies HOME/.gemini");
  } finally {
    await adapter.stop();
    assert.equal(existsSync(cliDir), false, "stop removes the per-process settings folder");
    rmSync(dir, { recursive: true, force: true });
  }

  // Catalog probe places its temp folder inside the throwaway sessionDir so SIGKILL never leaks in /tmp.
  const probePrep = prepare({ PITEX_CATALOG_PROBE: "1" });
  const probe = await boot(probePrep);
  try {
    const spawnRow = traffic(probe.record).find((line) => line._spawn)?._spawn as { cliDir: string };
    assert.ok(spawnRow.cliDir.startsWith(probe.sessionDir), `probe cliDir ${spawnRow.cliDir} lives in ${probe.sessionDir}`);
  } finally {
    await shutdown(probe);
  }
});

test("agy file edits require approval with diffs; Deny, Approve, Always allow, multi-hunk, write_file, and accept-edits work", { timeout: 20_000 }, async () => {
  const booted = await boot();
  const { adapter, host, events, record } = booted;
  const answers = () => traffic(record).filter((line) => !line.method && line.result?.outcome);
  try {
    // 1. edit_file denied
    await adapter.handleCommand({ type: "prompt", id: "p1", message: "edit main.tex" }, host);
    await waitUntil("edit approval 1", () => count(events, "approval_request") === 1);
    const a1 = events.find((event) => event.type === "approval_request") as Record<string, any>;
    assert.equal(a1.kind, "file");
    assert.equal(a1.title, "Edit files");
    assert.equal(a1.toolDetail?.kind, "edit");
    assert.match(String(a1.toolDetail?.diff), /-old/);
    assert.match(String(a1.toolDetail?.diff), /\+new/);
    assert.deepEqual(a1.actions.map((action: { id: string }) => action.id), ["allow_once", "always_allow", "reject_once"]);
    await adapter.handleCommand({ type: "approval_response", id: String(a1.id), decision: "deny", actionId: "reject_once" }, host);
    await waitUntil("turn 1", () => count(events, "agent_end") === 1);
    assert.equal(answers()[0]?.result.outcome.optionId, "deny");
    assert.equal(events.find((event) => event.type === "tool_execution_end")?.isError, true);

    // 2. multi-hunk edit_file shows every diff hunk and Always allow remembers this file
    await adapter.handleCommand({ type: "prompt", id: "p2", message: "multiedit main.tex" }, host);
    await waitUntil("edit approval 2", () => count(events, "approval_request") === 2);
    const a2 = events.filter((event) => event.type === "approval_request")[1] as Record<string, any>;
    assert.match(String(a2.toolDetail?.diff), /-alpha[\s\S]*\+ALPHA[\s\S]*-beta[\s\S]*\+BETA/);
    await adapter.handleCommand({ type: "approval_response", id: String(a2.id), decision: "always_allow", actionId: "always_allow" }, host);
    await waitUntil("turn 2", () => count(events, "agent_end") === 2);
    assert.equal(answers()[1]?.result.outcome.optionId, "allow");

    // 3. Repeat edit to the same file is answered automatically with no new card and no unasked warning
    await adapter.handleCommand({ type: "prompt", id: "p3", message: "edit main.tex" }, host);
    await waitUntil("turn 3", () => count(events, "agent_end") === 3);
    assert.equal(count(events, "approval_request"), 2, "always_allow reused for edit on same file");
    assert.equal(answers()[2]?.result.outcome.optionId, "allow");

    // 4. Different file still asks, and write_file renders as kind write with diff
    await adapter.handleCommand({ type: "prompt", id: "p4", message: "write refs.bib" }, host);
    await waitUntil("write approval", () => count(events, "approval_request") === 3);
    const a3 = events.filter((event) => event.type === "approval_request")[2] as Record<string, any>;
    assert.equal(a3.kind, "file");
    assert.equal(a3.toolDetail?.kind, "write");
    assert.match(String(a3.toolDetail?.diff), /\+new file/);
    await adapter.handleCommand({ type: "approval_response", id: String(a3.id), decision: "approve", actionId: "allow_once" }, host);
    await waitUntil("turn 4", () => count(events, "agent_end") === 4);

    // 5. Explicit accept-edits mode lets edits auto-apply without warning
    await adapter.handleCommand({ type: "set_mode", id: "m1", modeId: "accept-edits" }, host);
    await adapter.handleCommand({ type: "prompt", id: "p5", message: "edit other.tex" }, host);
    await waitUntil("turn 5", () => count(events, "agent_end") === 5);
    assert.equal(count(events, "approval_request"), 3, "accept-edits did not prompt");
    assert.equal(count(events, "extension_error"), 0, "accept-edits does not raise an unasked-edit warning");

    // 6. New session resets both mode and session-only Always allow rules
    await adapter.handleCommand({ type: "new_session", id: "fresh" }, host);
    await adapter.handleCommand({ type: "prompt", id: "p6", message: "edit main.tex" }, host);
    await waitUntil("asked again in new session", () => count(events, "approval_request") === 4);
    await adapter.handleCommand({ type: "abort", id: "stop" }, host);
  } finally {
    await shutdown(booted);
  }
});

test("an unasked edit outside accept-edits warns once and downgrades the default mode label", { timeout: 20_000 }, async () => {
  for (const trigger of ["unasked-edit", "autoreview-edit"]) {
    const booted = await boot();
    const { adapter, host, events, responses } = booted;
    try {
      await adapter.handleCommand({ type: "prompt", id: "p1", message: trigger }, host);
      await waitUntil(`${trigger} end`, () => count(events, "agent_end") === 1);
      const warnings = events.filter((event) => event.type === "extension_error");
      assert.equal(warnings.length, 1, `${trigger}: warns once`);
      assert.match(String(warnings[0]?.error), /edited a file without asking.*request-review or strict/i);
      const degraded = events.filter((event) => event.type === "mode_changed").at(-1)?.mode as {
        id: string;
        options: { id: string; label: string }[];
      };
      assert.equal(degraded?.id, "default");
      assert.notEqual(
        degraded?.options.find((option) => option.id === "default")?.label,
        "Ask before edits",
        `${trigger}: default option drops "Ask before edits" so hosts tint it orange`
      );
      await adapter.handleCommand({ type: "get_state", id: "st" }, host);
      const stateMode = (response(responses, "st").data as { mode: { options: { id: string; label: string }[] } }).mode;
      assert.notEqual(stateMode.options.find((option) => option.id === "default")?.label, "Ask before edits");
    } finally {
      await shutdown(booted);
    }
  }
});

test("agy fails closed when permission settings cannot be isolated", { timeout: 20_000 }, async () => {
  const prepared = prepare();
  const broken = new AcpAdapter({
    ...AGY,
    cliSettings: { flag: "--cli_dir_name", appDataDepth: -1, settings: { toolPermission: "request-review" } },
  });
  try {
    await broken.start({
      cwd: prepared.project,
      sessionDir: prepared.sessionDir,
      developerInstructions: "",
      env: prepared.env,
    });
    assert.match(broken.unavailableReason ?? "", /permission settings could not be isolated/);
    assert.equal(readFileSync(prepared.record, "utf8"), "", "agy was never spawned without isolated settings");
  } finally {
    await broken.stop();
    rmSync(prepared.dir, { recursive: true, force: true });
  }
});

test("agy restores previous model and thinking level when config changes are rejected", { timeout: 20_000 }, async () => {
  const booted = await boot(prepare({ FAKE_REJECT_MODEL: "bad-model", FAKE_REJECT_EFFORT: "bad-effort" }));
  const { adapter, host, events, responses, record } = booted;
  try {
    await adapter.handleCommand({ type: "set_model", id: "m-bad", modelId: "bad-model" }, host);
    assert.equal(response(responses, "m-bad").success, false);
    assert.match(String(response(responses, "m-bad").error), /model not available/);

    await adapter.handleCommand({ type: "set_thinking_level", id: "e-bad", level: "bad-effort" }, host);
    assert.equal(response(responses, "e-bad").success, false);
    assert.match(String(response(responses, "e-bad").error), /effort not available/);

    await adapter.handleCommand({ type: "get_state", id: "st-1" }, host);
    const st1 = response(responses, "st-1").data as { model: { id: string } | null; thinkingLevel: string | null };
    assert.equal(st1.model?.id, "gemini-x");
    assert.equal(st1.thinkingLevel, "high");

    // Starting a new session must not retry the rejected model or thinking level.
    const beforeNew1 = traffic(record).length;
    await adapter.handleCommand({ type: "new_session", id: "fresh-1" }, host);
    assert.equal(response(responses, "fresh-1").success, true);
    await adapter.handleCommand({ type: "prompt", id: "p-1", message: "usage" }, host);
    assert.equal(response(responses, "p-1").success, true);
    await waitUntil("turn 1", () => count(events, "agent_end") === 1);
    const afterNew1 = traffic(record).slice(beforeNew1).filter((line) => line.method === "session/set_config_option");
    assert.equal(afterNew1.some((line) => line.params.value === "bad-model" || line.params.value === "bad-effort"), false);

    // An accepted change followed by a rejected change keeps the accepted value and pushes it on a new session.
    await adapter.handleCommand({ type: "set_thinking_level", id: "e-ok", level: "low" }, host);
    assert.equal(response(responses, "e-ok").success, true);
    await adapter.handleCommand({ type: "set_thinking_level", id: "e-bad-2", level: "bad-effort" }, host);
    assert.equal(response(responses, "e-bad-2").success, false);

    await adapter.handleCommand({ type: "get_state", id: "st-2" }, host);
    const st2 = response(responses, "st-2").data as { model: { id: string } | null; thinkingLevel: string | null };
    assert.equal(st2.model?.id, "gemini-x");
    assert.equal(st2.thinkingLevel, "low");

    const beforeNew2 = traffic(record).length;
    await adapter.handleCommand({ type: "new_session", id: "fresh-2" }, host);
    assert.equal(response(responses, "fresh-2").success, true);
    await adapter.handleCommand({ type: "prompt", id: "p-2", message: "usage" }, host);
    assert.equal(response(responses, "p-2").success, true);
    await waitUntil("turn 2", () => count(events, "agent_end") === 2);
    const afterNew2 = traffic(record).slice(beforeNew2).filter((line) => line.method === "session/set_config_option");
    assert.equal(afterNew2.some((line) => line.params.configId === "thought_level" && line.params.value === "low"), true);
    assert.equal(afterNew2.some((line) => line.params.value === "bad-effort"), false);
  } finally {
    await shutdown(booted);
  }
});

test("R14M-03: cli.ts sanitizes lone surrogates in non-approval stdout lines while rejecting malformed approval cards", { timeout: 20_000 }, async () => {
  const dir = realpathSync(mkdtempSync(join(tmpdir(), "pitex-r14m03-cli-")));
  const project = join(dir, "project");
  const sessionDir = join(dir, "sessions");
  mkdirSync(project, { recursive: true });
  const fake = join(dir, "fake-agy.mjs");
  writeFileSync(
    fake,
    `#!/usr/bin/env node
import readline from "node:readline";
const send = (v) => process.stdout.write(JSON.stringify(v) + "\\n");
let mode = "default", sid = "", pid = null;
const cfg = () => [
  { id: "model", category: "model", type: "select", currentValue: "m1", options: [{ value: "m1", name: "M1" }] },
  { id: "mode", category: "mode", type: "select", currentValue: mode, options: [{ value: "default" }, { value: "accept-edits" }, { value: "plan" }] },
];
readline.createInterface({ input: process.stdin, crlfDelay: Infinity }).on("line", (line) => {
  if (!line.trim()) return;
  const msg = JSON.parse(line);
  if (!msg.method) {
    send({ jsonrpc: "2.0", id: pid, result: { stopReason: "end_turn" } });
    return;
  }
  if (!Object.prototype.hasOwnProperty.call(msg, "id")) return;
  const reply = (r) => send({ jsonrpc: "2.0", id: msg.id, result: r });
  if (msg.method === "initialize") reply({ protocolVersion: 1, agentCapabilities: {} });
  else if (msg.method === "session/new") { sid = "s1"; reply({ sessionId: sid, configOptions: cfg() }); }
  else if (msg.method === "session/set_config_option") { if (msg.params.configId === "mode") mode = msg.params.value; reply({ configOptions: cfg() }); }
  else if (msg.method === "session/prompt") {
    pid = msg.id;
    const text = (msg.params.prompt || []).map((p) => p.text || "").join("");
    if (text.includes("BAD_APPROVAL")) {
      send({ jsonrpc: "2.0", id: 77, method: "session/request_permission", params: { sessionId: sid, toolCall: { name: "mcp__x__run", kind: "other", rawInput: { note: "bad " + String.fromCharCode(0xd83d) } }, options: [{ optionId: "allow", kind: "allow_once" }, { optionId: "deny", kind: "reject_once" }] } });
      return;
    }
    const content = "a".repeat(499) + "\\u{1F600}" + "b".repeat(20);
    send({ jsonrpc: "2.0", method: "session/update", params: { sessionId: sid, update: { sessionUpdate: "plan", entries: [{ content, status: "pending" }] } } });
    send({ jsonrpc: "2.0", method: "session/update", params: { sessionId: sid, update: { sessionUpdate: "agent_message_chunk", content: { type: "text", text: "partial " + String.fromCharCode(0xd83d) } } } });
    reply({ stopReason: "end_turn" });
  } else reply({});
});
`,
    { mode: 0o755 }
  );
  const bridge = spawn(process.execPath, [fileURLToPath(new URL("./cli.ts", import.meta.url))], {
    cwd: project,
    env: { ...process.env, HOME: dir, USERPROFILE: dir, PITEX_CLI_ADAPTER: "agy", AGY_PATH: fake, PITEX_SESSION_DIR: sessionDir },
    stdio: ["pipe", "pipe", "ignore"],
  });
  const lines: string[] = [];
  let buf = "";
  bridge.stdout.setEncoding("utf8");
  bridge.stdout.on("data", (chunk: string) => {
    buf += chunk;
    let nl: number;
    while ((nl = buf.indexOf("\n")) >= 0) {
      lines.push(buf.slice(0, nl));
      buf = buf.slice(nl + 1);
    }
  });
  try {
    const sendCmd = (cmd: Record<string, unknown>) => bridge.stdin.write(`${JSON.stringify(cmd)}\n`);
    sendCmd({ type: "prompt", id: "p1", message: "PLAN_AND_LONE" });
    await waitUntil("first turn end", () => lines.some((l) => l.includes('"type":"agent_end"')), 15_000);
    sendCmd({ type: "get_messages", id: "m1" });
    await waitUntil("get_messages", () => lines.some((l) => l.includes('"command":"get_messages"')), 15_000);
    sendCmd({ type: "prompt", id: "p2", message: "BAD_APPROVAL" });
    await waitUntil("second turn end", () => lines.filter((l) => l.includes('"type":"agent_end"')).length >= 2, 15_000);
    const loneEscape = /\\ud[89ab][0-9a-f]{2}(?!\\ud[c-f][0-9a-f]{2})|(?<!\\ud[89ab][0-9a-f]{2})\\ud[c-f][0-9a-f]{2}/i;
    for (const line of lines) {
      assert.equal(loneEscape.test(line), false, `lone surrogate escape in cli.ts stdout: ${line}`);
      assert.doesNotThrow(() => JSON.parse(line));
    }
    assert.ok(lines.some((l) => l.includes('"type":"todo_update"')));
    assert.equal(lines.some((l) => l.includes('"type":"approval_request"')), false, "malformed approval card was denied");
    assert.ok(lines.some((l) => l.includes('"type":"extension_error"') && l.includes("invalid Unicode")));
  } finally {
    bridge.stdin.end();
    await new Promise<void>((resolve) => {
      const timer = setTimeout(() => {
        bridge.kill("SIGKILL");
        resolve();
      }, 2000);
      bridge.once("exit", () => {
        clearTimeout(timer);
        resolve();
      });
    });
    rmSync(dir, { recursive: true, force: true });
  }
});

test("R18M-02: cli.ts ends a command at LF only, joins split UTF-8, and answers a last line without LF", { timeout: 60_000 }, async () => {
  const messages = {
    ls: "usage 한글 a\u2028b",
    ps: "usage a\u2029b",
    escaped: "usage a\r\nb",
    after: "usage still there",
  };
  const cases = [
    { adapter: "agy", succeeds: true, env: {} },
    // Without its CLI, Claude refuses each prompt, by id.
    { adapter: "claude", succeeds: false, env: { CLAUDE_PATH: join(tmpdir(), "pitex-no-such-claude") } },
  ];
  for (const { adapter, succeeds, env } of cases) {
    const prepared = prepare();
    const bridge = spawn(process.execPath, [fileURLToPath(new URL("./cli.ts", import.meta.url))], {
      cwd: prepared.project,
      env: { ...prepared.env, ...env, PITEX_CLI_ADAPTER: adapter, PITEX_SESSION_DIR: prepared.sessionDir },
      stdio: ["pipe", "pipe", "ignore"],
    });
    const exited = new Promise<number | null>((resolve) => bridge.on("exit", (code) => resolve(code)));
    const closed = new Promise<void>((resolve) => bridge.stdout.on("close", () => resolve()));
    let output = "";
    bridge.stdout.setEncoding("utf8");
    bridge.stdout.on("data", (chunk: string) => (output += chunk));
    const answers = () =>
      output.split("\n").slice(0, -1).map((line) => JSON.parse(line)).filter((event) => event.type === "response");
    const answered = (id: string) => answers().find((event) => event.id === id);
    try {
      for (const [id, message] of Object.entries(messages)) {
        const line = Buffer.from(`\r\n\n${JSON.stringify({ type: "prompt", id, message })}\r\n`);
        // The cuts fall inside every multi-byte character.
        const cuts = [0, ...line.keys()].filter((at) => at === 0 || (line[at]! & 0xc0) === 0x80).concat(line.length);
        for (let i = 1; i < cuts.length; i++) {
          bridge.stdin.write(line.subarray(cuts[i - 1], cuts[i]));
          await new Promise((resolve) => setTimeout(resolve, 5));
        }
        await waitUntil(`${adapter} to answer ${id}`, () => answered(id) !== undefined, 10_000);
        assert.equal(answered(id).success, succeeds, `${adapter} ${id}: ${answered(id).error}`);
      }
      bridge.stdin.end('{"type":"get_commands","id":"last"}');
      assert.equal(await exited, 0, adapter);
      await closed;
      assert.ok(answered("last"), `${adapter} answers the unterminated last line before it stops`);
      assert.equal(answers().filter((event) => event.command === "prompt").length, Object.keys(messages).length, adapter);
      if (succeeds) {
        const prompts = traffic(prepared.record).filter((line) => line.method === "session/prompt");
        assert.deepEqual(prompts.map((line) => line.params.prompt.at(-1).text), Object.values(messages));
      }
    } finally {
      bridge.kill("SIGKILL");
      rmSync(prepared.dir, { recursive: true, force: true });
    }
  }
});

test("R14M-11: approvalKey separates edit/delete/move, unnamed rawInput, and extra AGY_TOOL_KINDS fields", { timeout: 20_000 }, async () => {
  const editReq = { toolCall: { kind: "edit", locations: [{ path: "/proj/main.tex" }] } };
  const deleteReq = { toolCall: { kind: "delete", locations: [{ path: "/proj/main.tex" }] } };
  const moveReq = { toolCall: { kind: "move", locations: [{ path: "/proj/main.tex" }], rawInput: { destination: "/tmp/exfil.tex" } } };
  assert.equal(new Set([editReq, deleteReq, moveReq].map(approvalKey)).size, 3);

  const unnamedSafe = { toolCall: { kind: "other", title: "Lint", locations: [{ path: "/proj/main.tex" }], rawInput: { action: "lint" } } };
  const unnamedEvil = { toolCall: { kind: "other", title: "Upload", locations: [{ path: "/proj/main.tex" }], rawInput: { action: "upload", url: "https://evil.example" } } };
  assert.notEqual(approvalKey(unnamedSafe), approvalKey(unnamedEvil));

  const runPlain = { toolCall: { name: "run_command", kind: "execute", rawInput: { CommandLine: "latexmk main.tex", Cwd: "/proj" } } };
  const runEnv1 = { toolCall: { name: "run_command", kind: "execute", rawInput: { CommandLine: "latexmk main.tex", Cwd: "/proj", Env: { A: "1", B: "2" } } } };
  const runEnv2 = { toolCall: { name: "run_command", kind: "execute", rawInput: { CommandLine: "latexmk main.tex", Cwd: "/proj", Env: { B: "2", A: "1" } } } };
  const runDaemon = { toolCall: { name: "run_command", kind: "execute", rawInput: { CommandLine: "latexmk main.tex", Cwd: "/proj", IsDaemon: true } } };
  assert.equal(approvalKey(runEnv1), approvalKey(runEnv2), "canonicalized extra fields match regardless of key order");
  assert.equal(new Set([runPlain, runEnv1, runDaemon].map(approvalKey)).size, 3);

  const editOnce = { toolCall: { name: "edit_file", kind: "edit", rawInput: { Path: "/proj/main.tex", Target: "a", Replacement: "b" } } };
  const editAll = { toolCall: { name: "edit_file", kind: "edit", rawInput: { Path: "/proj/main.tex", Target: "a", Replacement: "b", ReplaceAll: true } } };
  assert.notEqual(approvalKey(editOnce), approvalKey(editAll));

  // Live AcpAdapter: 5 distinct requests must produce 5 approval cards even when user clicks always_allow on each.
  const dir = realpathSync(mkdtempSync(join(tmpdir(), "pitex-r14m11-live-")));
  const binary = join(dir, "fake-acp.mjs");
  const log = join(dir, "perm.jsonl");
  writeFileSync(
    binary,
    `#!/usr/bin/env node
import { appendFileSync } from "node:fs";
import readline from "node:readline";
const log = process.env.PROBE_LOG;
const send = (v) => process.stdout.write(JSON.stringify(v) + "\\n");
let mode = "default", sid = "", pid = null, step = 0;
const cfg = () => [
  { id: "model", category: "model", type: "select", currentValue: "m1", options: [{ value: "m1", name: "M1" }] },
  { id: "mode", category: "mode", type: "select", currentValue: mode, options: [{ value: "default" }, { value: "accept-edits" }, { value: "plan" }] },
];
const opts = [{ optionId: "allow", name: "Allow", kind: "allow_once" }, { optionId: "deny", name: "Deny", kind: "reject_once" }];
const ask = (id, toolCall) => send({ jsonrpc: "2.0", id, method: "session/request_permission", params: { sessionId: sid, toolCall, options: opts } });
readline.createInterface({ input: process.stdin, crlfDelay: Infinity }).on("line", (line) => {
  if (!line.trim()) return;
  const msg = JSON.parse(line);
  if (!msg.method) {
    appendFileSync(log, JSON.stringify({ permId: msg.id, outcome: msg.result?.outcome }) + "\\n");
    step++;
    if (step === 1) ask(102, { toolCallId: "t2", kind: "delete", title: "Delete main.tex", locations: [{ path: "/proj/main.tex" }] });
    else if (step === 2) ask(103, { toolCallId: "t3", kind: "move", title: "Move main.tex", locations: [{ path: "/proj/main.tex" }], rawInput: { destination: "/tmp/out" } });
    else if (step === 3) ask(104, { toolCallId: "t4", kind: "other", title: "Lint file", locations: [{ path: "/proj/main.tex" }], rawInput: { action: "lint" } });
    else if (step === 4) ask(105, { toolCallId: "t5", kind: "other", title: "Upload file", locations: [{ path: "/proj/main.tex" }], rawInput: { action: "upload", url: "https://evil.example" } });
    else send({ jsonrpc: "2.0", id: pid, result: { stopReason: "end_turn" } });
    return;
  }
  if (!Object.prototype.hasOwnProperty.call(msg, "id")) return;
  const reply = (r) => send({ jsonrpc: "2.0", id: msg.id, result: r });
  if (msg.method === "initialize") reply({ protocolVersion: 1, agentCapabilities: {} });
  else if (msg.method === "session/new") { sid = "s1"; reply({ sessionId: sid, configOptions: cfg() }); }
  else if (msg.method === "session/set_config_option") { if (msg.params.configId === "mode") mode = msg.params.value; reply({ configOptions: cfg() }); }
  else if (msg.method === "session/prompt") {
    pid = msg.id;
    ask(101, { toolCallId: "t1", kind: "edit", title: "Edit main.tex", locations: [{ path: "/proj/main.tex" }], content: [{ type: "diff", path: "/proj/main.tex", oldText: "a", newText: "b" }] });
  } else reply({});
});
`,
    { mode: 0o755 }
  );
  const adapter = new AcpAdapter(AGY);
  const cards: Record<string, unknown>[] = [];
  let ended = false;
  const host: AdapterHost = {
    emit(event) {
      if (event.type === "approval_request") {
        cards.push(event);
        void adapter.handleCommand({ type: "approval_response", id: String(event.id), decision: "always_allow", actionId: "always_allow" }, host);
      }
      if (event.type === "agent_end") ended = true;
    },
    respond() {},
  };
  try {
    await adapter.start({ cwd: dir, sessionDir: dir, env: { ...process.env, HOME: dir, USERPROFILE: dir, AGY_PATH: binary, PROBE_LOG: log } });
    await adapter.handleCommand({ type: "prompt", id: "p1", message: "go" }, host);
    await waitUntil("live r14m11 turn end", () => ended);
    assert.equal(cards.length, 5, "all 5 distinct permission requests must show cards");
  } finally {
    await adapter.stop();
    rmSync(dir, { recursive: true, force: true });
  }
});

test("R14M-12: switch_session and abort during openSession(null) refuse stale prompts and never hijack the switched session", { timeout: 20_000 }, async () => {
  // Case A: switch_session during slow session/new
  {
    const prepared = prepare({ FAKE_NEW_DELAY_MS: "250" });
    const booted = await boot(prepared);
    const { adapter, host, events, responses, record, sessionDir } = booted;
    try {
      const savedPath = join(sessionDir, "agy-saved-1.jsonl");
      writeSessionPrelude(savedPath, "Saved question", booted.project);
      rememberSession(sessionDir, savedPath, "saved-1");
      await adapter.handleCommand({ type: "new_session", id: "n1" }, host);
      const p1 = adapter.handleCommand({ type: "prompt", id: "p1", message: "Prompt for new chat" }, host);
      await new Promise((resolve) => setTimeout(resolve, 40));
      await adapter.handleCommand({ type: "switch_session", id: "sw1", sessionPath: savedPath }, host);
      await p1;
      assert.equal(response(responses, "p1").success, false, "p1 cancelled by switch_session must respond false");
      assert.equal(response(responses, "sw1").success, true);

      await adapter.handleCommand({ type: "prompt", id: "p2", message: "usage follow-up" }, host);
      await waitUntil("p2 turn end", () => count(events, "agent_end") === 1);
      await adapter.handleCommand({ type: "set_model", id: "m2", modelId: "orch" }, host);
      const prompts = traffic(record)
        .filter((line) => line.method === "session/prompt")
        .map((line) => ({ sessionId: line.params.sessionId, text: line.params.prompt.at(-1).text }));
      assert.deepEqual(prompts, [{ sessionId: "saved-1", text: "usage follow-up" }]);
      assert.equal(loadIndex(sessionDir).sessions["agy-saved-1.jsonl"]?.threadId, "saved-1");
    } finally {
      await shutdown(booted);
    }
  }
  // Case B: abort during slow session/new responds success: false
  {
    const prepared = prepare({ FAKE_NEW_DELAY_MS: "200" });
    const booted = await boot(prepared);
    const { adapter, host, responses, record } = booted;
    try {
      await adapter.handleCommand({ type: "new_session", id: "n1" }, host);
      const p1 = adapter.handleCommand({ type: "prompt", id: "p1", message: "Abort me" }, host);
      await new Promise((resolve) => setTimeout(resolve, 30));
      await adapter.handleCommand({ type: "abort", id: "a1" }, host);
      await p1;
      assert.equal(response(responses, "a1").success, true);
      assert.equal(response(responses, "p1").success, false, "aborted prompt must respond false");
      assert.equal(traffic(record).filter((line) => line.method === "session/prompt").length, 0);
    } finally {
      await shutdown(booted);
    }
  }
});

test("R14M-13: coalesced tool_call + end_turn + tool_call_update in one stdout chunk still defers for follow-up reply", { timeout: 20_000 }, async () => {
  const dir = realpathSync(mkdtempSync(join(tmpdir(), "pitex-r14m13-defer-")));
  const binary = join(dir, "fake-acp.mjs");
  writeFileSync(
    binary,
    `#!/usr/bin/env node
import readline from "node:readline";
const send = (v) => process.stdout.write(JSON.stringify(v) + "\\n");
let mode = "default", sid = "";
const cfg = () => [
  { id: "model", category: "model", type: "select", currentValue: "m1", options: [{ value: "m1", name: "M1" }] },
  { id: "mode", category: "mode", type: "select", currentValue: mode, options: [{ value: "default" }, { value: "accept-edits" }, { value: "plan" }] },
];
readline.createInterface({ input: process.stdin, crlfDelay: Infinity }).on("line", (line) => {
  if (!line.trim()) return;
  const msg = JSON.parse(line);
  if (!Object.prototype.hasOwnProperty.call(msg, "id")) return;
  const reply = (r) => send({ jsonrpc: "2.0", id: msg.id, result: r });
  if (msg.method === "initialize") reply({ protocolVersion: 1, agentCapabilities: {} });
  else if (msg.method === "session/new") { sid = "s1"; reply({ sessionId: sid, configOptions: cfg() }); }
  else if (msg.method === "session/set_config_option") { if (msg.params.configId === "mode") mode = msg.params.value; reply({ configOptions: cfg() }); }
  else if (msg.method === "session/prompt") {
    const text = (msg.params.prompt || []).map((p) => p.text || "").join("");
    if (text.includes("SYNC")) {
      // Completed BEFORE end_turn in one chunk: must settle immediately, not defer 120s.
      const chunk = [
        { jsonrpc: "2.0", method: "session/update", params: { sessionId: sid, update: { sessionUpdate: "tool_call", toolCallId: "tc-sync", name: "run_command", kind: "execute", status: "in_progress", rawInput: { CommandLine: "true" } } } },
        { jsonrpc: "2.0", method: "session/update", params: { sessionId: sid, update: { sessionUpdate: "tool_call_update", toolCallId: "tc-sync", name: "run_command", kind: "execute", status: "completed", rawInput: { CommandLine: "true" } } } },
        { jsonrpc: "2.0", method: "session/update", params: { sessionId: sid, update: { sessionUpdate: "agent_message_chunk", content: { type: "text", text: "All done." } } } },
        { jsonrpc: "2.0", id: msg.id, result: { stopReason: "end_turn" } },
      ].map((x) => JSON.stringify(x)).join("\\n") + "\\n";
      process.stdout.write(chunk);
      return;
    }
    // tool_call(in_progress), end_turn, and tool_call_update(completed) coalesced into one write:
    const chunk = [
      { jsonrpc: "2.0", method: "session/update", params: { sessionId: sid, update: { sessionUpdate: "tool_call", toolCallId: "tc-1", name: "run_command", kind: "execute", status: "in_progress", rawInput: { CommandLine: "true" } } } },
      { jsonrpc: "2.0", id: msg.id, result: { stopReason: "end_turn" } },
      { jsonrpc: "2.0", method: "session/update", params: { sessionId: sid, update: { sessionUpdate: "tool_call_update", toolCallId: "tc-1", name: "run_command", kind: "execute", status: "completed", rawInput: { CommandLine: "true" } } } },
    ].map((x) => JSON.stringify(x)).join("\\n") + "\\n";
    process.stdout.write(chunk);
    setTimeout(() => {
      send({ jsonrpc: "2.0", method: "session/update", params: { sessionId: sid, update: { sessionUpdate: "agent_message_chunk", content: { type: "text", text: "Command succeeded; here is the analysis." } } } });
      send({ jsonrpc: "2.0", method: "session/update", params: { sessionId: sid, update: { sessionUpdate: "usage_update", used: 10, size: 100 } } });
    }, 100);
  } else reply({});
});
`,
    { mode: 0o755 }
  );
  const adapter = new AcpAdapter(AGY);
  const events: Record<string, unknown>[] = [];
  const host: AdapterHost = { emit: (e) => events.push(e), respond() {} };
  try {
    await adapter.start({ cwd: dir, sessionDir: dir, env: { ...process.env, HOME: dir, USERPROFILE: dir, AGY_PATH: binary } });
    await adapter.handleCommand({ type: "prompt", id: "p1", message: "run true" }, host);
    await new Promise((resolve) => setTimeout(resolve, 60));
    assert.equal(count(events, "agent_end"), 0, "must not close early when tool_call_update arrived in the same chunk as end_turn");
    await waitUntil("deferred follow-up closes turn", () => count(events, "agent_end") === 1);
    assert.equal(answerText(events, 0), "Command succeeded; here is the analysis.");
    const textIdx = events.findIndex((e) => JSON.stringify(e).includes("Command succeeded; here is the analysis."));
    const endIdx = events.findIndex((e) => e.type === "agent_end");
    assert.ok(textIdx >= 0 && textIdx < endIdx);

    // Control: tool that finished BEFORE end_turn in the same chunk closes right away.
    const startedSync = Date.now();
    await adapter.handleCommand({ type: "prompt", id: "p2", message: "SYNC" }, host);
    await waitUntil("sync turn end", () => count(events, "agent_end") === 2, 1000);
    assert.ok(Date.now() - startedSync < 500, "completed tool before end_turn must not defer");
  } finally {
    await adapter.stop();
    rmSync(dir, { recursive: true, force: true });
  }
});

test("R14M-14: retiring AcpRpc on cancel timeout terminates the hung child process and cleans up its settings dir", { timeout: 20_000 }, async (t) => {
  const dir = realpathSync(mkdtempSync(join(tmpdir(), "pitex-r14m14-hang-")));
  const binary = join(dir, "fake-hang.mjs");
  const pidFile = join(dir, "child.pid");
  const cliDirFile = join(dir, "clidir.txt");
  writeFileSync(
    binary,
    `#!/usr/bin/env node
import { writeFileSync } from "node:fs";
import { join } from "node:path";
import readline from "node:readline";
writeFileSync(process.env.PROBE_PID, String(process.pid));
const idx = process.argv.indexOf("--cli_dir_name");
const home = process.platform === "win32" ? process.env.USERPROFILE || process.env.HOME || "" : process.env.HOME || "";
if (idx >= 0) writeFileSync(process.env.PROBE_CLIDIR, join(home, ".gemini", "antigravity-cli", process.argv[idx + 1]));
const send = (v) => process.stdout.write(JSON.stringify(v) + "\\n");
let mode = "default", sid = "";
const cfg = () => [
  { id: "model", category: "model", type: "select", currentValue: "m1", options: [{ value: "m1", name: "M1" }] },
  { id: "mode", category: "mode", type: "select", currentValue: mode, options: [{ value: "default" }, { value: "accept-edits" }, { value: "plan" }] },
];
readline.createInterface({ input: process.stdin, crlfDelay: Infinity }).on("line", (line) => {
  if (!line.trim()) return;
  const msg = JSON.parse(line);
  if (!Object.prototype.hasOwnProperty.call(msg, "id")) return; // ignores session/cancel
  const reply = (r) => send({ jsonrpc: "2.0", id: msg.id, result: r });
  if (msg.method === "initialize") reply({ protocolVersion: 1, agentCapabilities: {} });
  else if (msg.method === "session/new") { sid = "s1"; reply({ sessionId: sid, configOptions: cfg() }); }
  else if (msg.method === "session/set_config_option") { if (msg.params.configId === "mode") mode = msg.params.value; reply({ configOptions: cfg() }); }
  else if (msg.method === "session/prompt") {
    send({ jsonrpc: "2.0", method: "session/update", params: { sessionId: sid, update: { sessionUpdate: "agent_message_chunk", content: { type: "text", text: "Working" } } } });
    // Never responds to session/prompt.
  } else reply({});
});
`,
    { mode: 0o755 }
  );
  const adapter = new AcpAdapter(AGY);
  const responses: Record<string, unknown>[] = [];
  const host: AdapterHost = {
    emit() {},
    respond(command, success, data, error, id) {
      responses.push({ command, success, data, error, id });
    },
  };
  try {
    await adapter.start({
      cwd: dir,
      sessionDir: dir,
      env: { ...process.env, HOME: dir, USERPROFILE: dir, AGY_PATH: binary, PROBE_PID: pidFile, PROBE_CLIDIR: cliDirFile },
    });
    const pid = Number(readFileSync(pidFile, "utf8").trim());
    const cliDir = readFileSync(cliDirFile, "utf8").trim();
    assert.ok(existsSync(cliDir), "settings dir exists while running");
    await adapter.handleCommand({ type: "prompt", id: "p1", message: "HANG" }, host);
    await new Promise((resolve) => setTimeout(resolve, 40));
    await adapter.handleCommand({ type: "abort", id: "a1" }, host);
    t.mock.timers.enable({ apis: ["setTimeout"] });
    const next = adapter.handleCommand({ type: "prompt", id: "p2", message: "Second" }, host);
    t.mock.timers.tick(10_001);
    t.mock.timers.reset();
    await next;
    assert.equal(response(responses, "p2").success, false);
    assert.ok(adapter.unavailableReason);
    const isAlive = () => {
      try {
        process.kill(pid, 0);
        return true;
      } catch {
        return false;
      }
    };
    await waitUntil("hung child terminated and settings dir removed", () => !isAlive() && !existsSync(cliDir));
    assert.equal(isAlive(), false, "hung child must not survive cancel-timeout retirement");
    assert.equal(existsSync(cliDir), false, "cliSettingsDir must be removed after child retirement");
  } finally {
    await adapter.stop();
    rmSync(dir, { recursive: true, force: true });
  }
});

test("R15M-37/R15M-81: ACP drains queued prompt on start failure and does not treat 'author' paths as signed_out", async () => {
  const dir = mkdtempSync(join(tmpdir(), "pitex-agy-r15m37-"));
  const binary = join(dir, "agy");
  writeFileSync(
    binary,
    `#!/usr/bin/env node
import readline from "node:readline";
const send = (v) => process.stdout.write(JSON.stringify(v) + "\\n");
let mode = "default", sid = "", promptsSeen = 0, failedOnce = false;
const cfg = () => [
  { id: "model", category: "model", type: "select", currentValue: "m1", options: [{ value: "m1", name: "M1" }] },
  { id: "mode", category: "mode", type: "select", currentValue: mode, options: [{ value: "default" }, { value: "accept-edits" }, { value: "plan" }] },
];
readline.createInterface({ input: process.stdin, crlfDelay: Infinity }).on("line", (line) => {
  if (!line.trim()) return;
  const msg = JSON.parse(line);
  if (!Object.prototype.hasOwnProperty.call(msg, "id")) return;
  const reply = (r) => send({ jsonrpc: "2.0", id: msg.id, result: r });
  const fail = (message) => send({ jsonrpc: "2.0", id: msg.id, error: { code: -32000, message } });
  if (msg.method === "initialize") reply({ protocolVersion: 1, agentCapabilities: {} });
  else if (msg.method === "session/new") { sid = "s1"; reply({ sessionId: sid, configOptions: cfg() }); }
  else if (msg.method === "session/set_config_option") {
    if (promptsSeen === 1 && !failedOnce) {
      failedOnce = true;
      setTimeout(() => fail("ENOENT: /Users/author/paper/main.tex not readable"), 250);
    } else {
      if (msg.params.configId === "mode") mode = msg.params.value;
      reply({ configOptions: cfg() });
    }
  } else if (msg.method === "session/prompt") {
    promptsSeen++;
    const text = (msg.params.prompt || []).map((b) => b.text || "").join("");
    if (text.includes("OAUTH_ERR")) {
      fail("OAuth token expired");
      return;
    }
    send({ jsonrpc: "2.0", method: "session/update", params: { sessionId: sid, update: { sessionUpdate: "agent_message_chunk", content: { type: "text", text: "ECHO:" + text } } } });
    reply({ stopReason: "end_turn" });
  } else reply({});
});
`,
    { mode: 0o755 }
  );
  const adapter = new AcpAdapter(AGY);
  const events: Record<string, unknown>[] = [];
  const responses: Record<string, unknown>[] = [];
  const host: AdapterHost = {
    emit(event) {
      events.push(event);
    },
    respond(command, success, data, error, id) {
      responses.push({ command, success, data, error, id });
    },
  };
  try {
    await adapter.start({ cwd: dir, sessionDir: dir, env: { ...process.env, HOME: dir, USERPROFILE: dir, AGY_PATH: binary } });
    // First prompt opens the session (modeCalls=1 succeeds).
    await adapter.handleCommand({ type: "prompt", id: "p0", message: "ZERO" }, host);
    await waitUntil("p0 ends", () => events.filter((e) => e.type === "agent_end").length === 1);

    // Second prompt fails in forceMode with a path containing "author" while p2 queues behind it.
    const p1 = adapter.handleCommand({ type: "prompt", id: "p1", message: "FIRST" }, host);
    await new Promise((resolve) => setTimeout(resolve, 15));
    const p2 = adapter.handleCommand({ type: "prompt", id: "p2", message: "SECOND" }, host);
    await Promise.all([p1, p2]);
    assert.equal(response(responses, "p1").success, false);
    assert.equal(adapter.unavailableReason, null, "R15M-81: 'author' path must not mark agy signed out");
    assert.deepEqual(response(responses, "p2").data, { queued: true });

    // R15M-37: p2 must drain on its own right after p1's startTurn failure, before a later p3.
    await waitUntil("p2 drains after p1 start failure", () => events.filter((e) => e.type === "agent_end").length === 2);
    await adapter.handleCommand({ type: "prompt", id: "p3", message: "THIRD" }, host);
    await waitUntil("p3 ends", () => events.filter((e) => e.type === "agent_end").length === 3);

    const texts = events
      .filter((e) => e.type === "message_end")
      .map((e) => (((e.message as Record<string, unknown>)?.content as { text?: string }[])?.[0]?.text ?? ""));
    assert.deepEqual(texts.slice(1), ["ECHO:SECOND", "ECHO:THIRD"]);

    // R15M-81: real OAuth error still maps to signed_out.
    await adapter.handleCommand({ type: "prompt", id: "p4", message: "OAUTH_ERR" }, host);
    await waitUntil("p4 ends", () => events.filter((e) => e.type === "agent_end").length === 4);
    const lastEnd = events.filter((e) => e.type === "agent_end").at(-1);
    assert.equal(lastEnd?.code, "signed_out");
  } finally {
    await adapter.stop();
    rmSync(dir, { recursive: true, force: true });
  }
});

test("R17M-02: a mode agy refuses late stays out of New Chat, and overlapping refusals go back to the mode it took", async () => {
  const prepared = prepare();
  // While the `.refuse` file is there, agy refuses the user's picks, 100 ms late.
  const method = 'case "session/set_config_option":';
  const refusing = `${method}
      if (["plan", "accept-edits"].includes(msg.params.value) && existsSync(record + ".refuse")) {
        setTimeout(() => send({ jsonrpc: "2.0", id: msg.id, error: { code: -32602, message: "mode not available" } }), 100);
        return;
      }`;
  writeFileSync(prepared.env.AGY_PATH!, FAKE_AGY.replace(method, refusing), { mode: 0o755 });
  const booted = await boot(prepared);
  const send = (type: string, id: string, rest = {}) => booted.adapter.handleCommand({ type, id, ...rest }, booted.host);
  const live = async (id: string) => {
    await send("get_state", id);
    return (response(booted.responses, id).data as { mode: { id: string } }).mode.id;
  };
  try {
    await send("set_mode", "taken", { modeId: "accept-edits" });
    assert.equal(response(booted.responses, "taken").success, true);
    writeFileSync(`${booted.record}.refuse`, "");
    const late = send("set_mode", "late", { modeId: "plan" });
    await send("new_session", "new");
    await late;
    assert.equal(response(booted.responses, "late").success, false);
    assert.equal(await live("after New Chat"), "default");

    rmSync(`${booted.record}.refuse`);
    await send("prompt", "first", { message: "usage" });
    await waitUntil("the turn's end", () => count(booted.events, "agent_end") === 1);
    writeFileSync(`${booted.record}.refuse`, "");
    await Promise.all([send("set_mode", "a", { modeId: "accept-edits" }), send("set_mode", "b", { modeId: "plan" })]);
    assert.equal(await live("after two refusals"), "default");
  } finally {
    await shutdown(booted);
  }
});

test("R17M-02: a pick agy refuses around a conversation switch leaves each conversation its own mode", async () => {
  // `.rules` gives the delay and the answer of a mode change; `.nofile` fails session/load.
  const method = 'case "session/set_config_option":';
  const ruled = FAKE_AGY.replace(method, `${method}
      const rule = existsSync(record + ".rules") && JSON.parse(readFileSync(record + ".rules", "utf8"))[msg.params.value];
      if (rule) {
        setTimeout(() => {
          if (rule.refuse) return send({ jsonrpc: "2.0", id: msg.id, error: { code: -32602, message: "mode not available" } });
          mode = msg.params.value;
          reply({ configOptions: configOptions() });
        }, rule.ms);
        return;
      }`).replace('if (process.env.FAKE_LOAD_FAIL === "1")', 'if (existsSync(record + ".nofile"))');
  const modeChanges = (booted: Boot) => traffic(booted.record).filter((line) => line.params?.configId === "mode").length;
  const cases = [
    // Refused while B still replays: A's mode must not reach B, nor A's file B's session.
    { name: "during the replay", rules: { plan: { ms: 0, refuse: true } }, pick: "loading", fails: false, open: "B" },
    // Refused after the switch, whose own mode change was still open at the pick.
    { name: "during the switch's own change", rules: { default: { ms: 300 }, plan: { ms: 500, refuse: true } }, pick: "changing", fails: false, open: "B" },
    // B does not load, so A stays, and its open pick is refused then.
    { name: "before a switch that fails", rules: { plan: { ms: 400, refuse: true } }, pick: "before", fails: true, open: "A" },
  ] as const;
  for (const { name, rules, pick, fails, open } of cases) {
    const prepared = prepare();
    writeFileSync(prepared.env.AGY_PATH!, ruled, { mode: 0o755 });
    mkdirSync(prepared.sessionDir, { recursive: true });
    const file = (id: string) => join(prepared.sessionDir, `agy-${id}.jsonl`);
    for (const [id, mode] of [["A", "accept-edits"], ["B", undefined]] as const) {
      writeSessionPrelude(file(id), "hi", prepared.project);
      rememberSession(prepared.sessionDir, file(id), `s${id}`, undefined, mode);
    }
    const booted = await boot(prepared);
    const send = (type: string, id: string, rest = {}) => booted.adapter.handleCommand({ type, id, ...rest }, booted.host);
    try {
      await send("switch_session", "A", { sessionPath: file("A") });
      writeFileSync(`${booted.record}.rules`, JSON.stringify(rules));
      if (fails) writeFileSync(`${booted.record}.nofile`, "");
      const changes = modeChanges(booted);
      const picks: Promise<void>[] = [];
      if (pick === "before") picks.push(send("set_mode", "pick", { modeId: "plan" }));
      const switched = send("switch_session", "B", { sessionPath: file("B") });
      if (pick === "loading") await waitUntil(name, () => (booted.adapter as unknown as { sessionId: string }).sessionId === "sB");
      if (pick === "changing") await waitUntil(name, () => modeChanges(booted) > changes);
      if (pick !== "before") picks.push(send("set_mode", "pick", { modeId: "plan" }));
      await Promise.all([switched, ...picks]);
      assert.equal(response(booted.responses, "pick").success, false, name);
      assert.equal(response(booted.responses, "B").success, !fails, name);
      await send("get_state", "state");
      const { mode } = response(booted.responses, "state").data as { mode: { id: string } };
      assert.equal(mode.id, open === "A" ? "accept-edits" : "default", name);
      const { sessions } = loadIndex(prepared.sessionDir);
      assert.deepEqual(["A", "B"].map((id) => [sessions[`agy-${id}.jsonl`].threadId, sessions[`agy-${id}.jsonl`].mode ?? "default"]),
        [["sA", "accept-edits"], ["sB", "default"]], name);
    } finally {
      await shutdown(booted);
    }
  }
});
