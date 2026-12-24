#!/usr/bin/env node
// Stand-in for `agy acp`: the ACP shapes measured against Antigravity CLI
// 1.5.29. No authenticate method is needed, the session starts in
// accept-edits so the bridge has to switch it to default, --cli_dir_name
// isolates toolPermission (request-review asks on edits and commands;
// always-proceed edits without asking), run_command and edit_file ask with
// allow_once and reject_once, session/list spans every folder, and
// session/load replays history after its response.
import readline from "node:readline";
import { existsSync, readFileSync } from "node:fs";
import { join } from "node:path";

import { recordLine, recordNote, recordSpawn } from "./record.mjs";

recordSpawn();

const auth = process.env.FAKE_AUTH || "ok";
// FAKE_AUTH_FILE is re-read on each session/new, so a run can sign in midway.
const authNow = () => (process.env.FAKE_AUTH_FILE ? readFileSync(process.env.FAKE_AUTH_FILE, "utf8").trim() : auth);
const project = process.env.FAKE_ROOT || process.cwd();
const cliDirIndex = process.argv.indexOf("--cli_dir_name");
const cliDirArg = cliDirIndex >= 0 ? process.argv[cliDirIndex + 1] : "";
const homeDir = process.platform === "win32" ? process.env.USERPROFILE || process.env.HOME || "" : process.env.HOME || "";
const resolvedCliDir = cliDirArg ? join(homeDir, ".gemini", "antigravity-cli", cliDirArg) : "";
let toolPermission = "always-proceed";
if (resolvedCliDir && existsSync(join(resolvedCliDir, "settings.json"))) {
  try {
    const parsed = JSON.parse(readFileSync(join(resolvedCliDir, "settings.json"), "utf8"));
    if (typeof parsed.toolPermission === "string") toolPermission = parsed.toolPermission;
  } catch {
    // Malformed settings stay on the unisolated default so a broken launch fails checks.
  }
}
recordNote({ toolPermission, cliDirFlag: Boolean(cliDirArg) });
const send = (value) => process.stdout.write(`${JSON.stringify(value)}\n`);
let session = "";
const update = (u) => send({ jsonrpc: "2.0", method: "session/update", params: { sessionId: session, update: u } });
const say = (text) => update({ sessionUpdate: "agent_message_chunk", content: { type: "text", text } });

let mode = "accept-edits";
let created = 0;
let promptId = null;
let permissionId = 70;
let activeTool = null;

function configOptions() {
  return [
    { id: "model", category: "model", type: "select", currentValue: "gemini-test", options: [{ value: "gemini-test", name: "Gemini Test" }] },
    {
      id: "thought_level",
      category: "thought_level",
      type: "select",
      currentValue: "high",
      options: [{ value: "low", name: "Low" }, { value: "high", name: "High" }],
    },
    { id: "mode", category: "mode", type: "select", currentValue: mode, options: [{ value: "default" }, { value: "accept-edits" }, { value: "plan" }] },
  ];
}

function finish(stopReason) {
  if (promptId == null) return;
  const id = promptId;
  promptId = null;
  send({ jsonrpc: "2.0", id, result: { stopReason } });
}

const tool = (status) => ({
  sessionUpdate: status === "in_progress" ? "tool_call" : "tool_call_update",
  toolCallId: "call-1",
  name: "run_command",
  kind: "execute",
  title: "latexmk main.tex",
  status,
  rawInput: { CommandLine: "latexmk main.tex" },
});

const editPath = () => join(project, "main.tex");
const editDiff = () => [{ type: "diff", path: editPath(), oldText: "Title", newText: "Updated title" }];
const editTool = (status) => ({
  sessionUpdate: status === "in_progress" ? "tool_call" : "tool_call_update",
  toolCallId: "call-edit-1",
  name: "edit_file",
  kind: "edit",
  title: "File main.tex",
  status,
  locations: [{ path: editPath() }],
  rawInput: { Path: editPath(), Target: "Title", Replacement: "Updated title" },
});

function startPrompt(msg) {
  promptId = msg.id;
  const text = (msg.params?.prompt ?? []).map((part) => part?.text ?? "").join("\n");
  if (text.includes("PLAIN")) {
    say("Noted");
    finish("end_turn");
    return;
  }
  if (text.includes("EDIT")) {
    say("Editing");
    update(editTool("in_progress"));
    if (mode !== "accept-edits" && (toolPermission === "request-review" || toolPermission === "strict")) {
      activeTool = "edit";
      update(editTool("pending"));
      send({
        jsonrpc: "2.0",
        id: permissionId++,
        method: "session/request_permission",
        params: {
          sessionId: session,
          toolCall: { ...editTool("pending"), sessionUpdate: "tool_call", content: editDiff() },
          options: [
            { optionId: "allow", name: "Allow", kind: "allow_once" },
            { optionId: "deny", name: "Deny", kind: "reject_once" },
          ],
        },
      });
      return;
    }
    update({ ...editTool("completed"), content: editDiff() });
    finish("end_turn");
    return;
  }
  say(text.includes("HOLD") ? "Working" : "Hello");
  if (text.includes("HOLD")) return;
  activeTool = "command";
  update(tool("in_progress"));
  send({
    jsonrpc: "2.0",
    id: permissionId++,
    method: "session/request_permission",
    params: {
      sessionId: session,
      toolCall: { ...tool("pending"), sessionUpdate: "tool_call" },
      options: [
        { optionId: "allow", name: "Allow", kind: "allow_once" },
        { optionId: "deny", name: "Deny", kind: "reject_once" },
      ],
    },
  });
}

function answered(msg) {
  const outcome = msg.result?.outcome;
  if (!outcome) return;
  const kind = activeTool;
  activeTool = null;
  recordNote({ permission: outcome.optionId ?? outcome.outcome, tool: kind ?? "command" });
  if (outcome.outcome === "cancelled") {
    finish("cancelled");
    return;
  }
  if (kind === "edit") {
    update({
      ...editTool(outcome.optionId === "allow" ? "completed" : "failed"),
      ...(outcome.optionId === "allow" ? { content: editDiff() } : {}),
    });
  } else {
    update({ ...tool(outcome.optionId === "allow" ? "completed" : "failed"), rawOutput: { output: "" } });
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
          loadSession: true,
          sessionCapabilities: { list: {}, load: {}, resume: {}, close: {} },
          _meta: { antigravity: { systemPrompt: { append: true }, autoReview: true } },
        },
        authMethods: [{ id: "oauth-personal" }],
      });
      return;
    case "session/new":
      if (authNow() === "signed-out") {
        send({ jsonrpc: "2.0", id: msg.id, error: { code: -32000, message: "Authentication required" } });
        return;
      }
      created += 1;
      mode = "accept-edits";
      session = `sess-${created}`;
      reply({ sessionId: session, configOptions: configOptions() });
      return;
    case "session/load":
      session = msg.params.sessionId;
      reply({ configOptions: configOptions() });
      setTimeout(() => say("Restored"), 60);
      return;
    case "session/list":
      reply({
        sessions: [
          { sessionId: "home-1", cwd: project, title: "From the agy home", updatedAt: "2026-01-02T03:04:05Z" },
          { sessionId: "home-2", cwd: "/elsewhere", title: "Other project", updatedAt: "2026-01-02T03:04:05Z" },
        ],
      });
      return;
    case "session/set_config_option":
      if (msg.params?.configId === "mode") mode = msg.params.value;
      reply({ configOptions: configOptions() });
      return;
    case "session/prompt":
      session = msg.params.sessionId;
      startPrompt(msg);
      return;
    default:
      reply({});
  }
}

readline.createInterface({ input: process.stdin, crlfDelay: Infinity }).on("line", (line) => {
  recordLine(line);
  let msg;
  try {
    msg = JSON.parse(line);
  } catch {
    return;
  }
  if (!msg.method) {
    answered(msg);
    return;
  }
  if (!Object.prototype.hasOwnProperty.call(msg, "id")) {
    if (msg.method === "session/cancel") finish("cancelled");
    return;
  }
  handle(msg);
});
