#!/usr/bin/env node
// PITEX_SESSION_DIR              per-project session folder
// PITEX_DEVELOPER_INSTRUCTIONS   editor instructions forwarded to the CLI
// PITEX_CLI_ADAPTER              adapter id: "claude" or "agy" (required).
// CLAUDE_PATH                    optional explicit Claude Code CLI binary
// AGY_PATH                       optional explicit Antigravity CLI binary

import { createAdapter, type AdapterHost, type PiCommand } from "./adapter.ts";
import { sanitizeOutbound } from "./tool-detail.ts";

// The host closed the pipe (quit, crash): late events have nowhere to go.
process.stdout.on("error", () => process.exit(0));

function write(value: unknown): void {
  // Approval cards stay strict (validated by approvalProblem before emit);
  // all other outbound lines repair unpaired UTF-16 surrogates so strict host JSON decoders never drop them.
  const isApproval = Boolean(value && typeof value === "object" && (value as { type?: unknown }).type === "approval_request");
  process.stdout.write(`${JSON.stringify(isApproval ? value : sanitizeOutbound(value))}\n`);
}

const host: AdapterHost = {
  emit(event) {
    write(event);
  },
  respond(command, success, data, error, id) {
    const message: Record<string, unknown> = { type: "response", command, success };
    if (data !== undefined) message.data = data;
    if (error) message.error = error;
    if (id) message.id = id;
    write(message);
  },
};

const adapter = await createAdapter(process.env.PITEX_CLI_ADAPTER ?? "");

let stopping = false;
function shutdown(): void {
  if (stopping) return;
  stopping = true;
  void adapter.stop().finally(() => process.exit(0));
}

// A quit sends SIGTERM and closes stdin, in either order: only a second
// signal may cut the cleanup in stop() short.
let signalled = false;
function onSignal(): void {
  if (signalled) process.exit(0);
  signalled = true;
  shutdown();
}

process.on("SIGTERM", onSignal);
process.on("SIGHUP", onSignal);

await adapter.start({
  cwd: process.cwd(),
  sessionDir: process.env.PITEX_SESSION_DIR || process.cwd(),
  developerInstructions: process.env.PITEX_DEVELOPER_INSTRUCTIONS,
  env: process.env,
});

if (adapter.unavailableReason) {
  write({ type: "extension_error", error: adapter.unavailableReason });
}

function handleLine(line: string): void {
  const trimmed = line.trim();
  if (!trimmed) return;
  let command: PiCommand;
  try {
    command = JSON.parse(trimmed) as PiCommand;
  } catch {
    return;
  }
  if (!command || typeof command.type !== "string") return;
  void adapter.handleCommand(command, host).catch((error: unknown) => {
    const message = error instanceof Error ? error.message : "The bridge command failed.";
    host.respond(command.type, false, undefined, message, command.id);
  });
}

// Lines end at LF only: readline also breaks one at U+2028 and U+2029, which JSON may carry unescaped.
let partial = "";
process.stdin.setEncoding("utf8");
process.stdin.on("data", (chunk: string) => {
  const lines = chunk.split("\n");
  lines[0] = partial + lines[0];
  partial = lines.pop() ?? "";
  lines.forEach(handleLine);
});
process.stdin.on("end", () => {
  handleLine(partial);
  shutdown();
});
