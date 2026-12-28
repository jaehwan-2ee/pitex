// Claude Code adapter checks: message mapping, approvals, resume, and a
// fake SDK round trip. The real CLI and its login files are never touched.
// Run via: node --test Mac/Resources/PitexAgent/bridge/test.ts

import assert from "node:assert/strict";
import { spawn, spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import { existsSync, mkdirSync, mkdtempSync, symlinkSync, readdirSync, readFileSync, rmSync, statSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { basename, join } from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";

import { promptImages, type AdapterHost } from "./adapter.ts";
import {
  CLAUDE_MISSING,
  claudeCommands,
  claudeUserContent,
  CLAUDE_SIGNED_OUT,
  ClaudeAdapter,
  claudeChildEnv,
  claudeLaunch,
  defaultAuthStatus,
  findClaude,
  publicClaudeError,
  resolveClaudeShim,
  type CanUseToolOptions,
  type ClaudeQueryFn,
  type ClaudeQueryHandle,
  type ClaudeQueryOptions,
  type ClaudeSessionApi,
} from "./claude-adapter.ts";
import {
  approvalPresentation,
  CLAUDE_MODES,
  claudeAnswers,
  claudeApprovalEvent,
  claudeSessionRows,
  createClaudeStreamState,
  mapClaudeMessage,
  messagesFromState,
  parseClaudeAuthStatus,
  permissionForDecision,
  replayClaudeMessages,
  type Json,
} from "./claude-map.ts";
import { loadIndex, rememberSession, threadIdFor, writeSessionPrelude } from "./session-index.ts";

const LOCAL_SUGGESTION = [
  {
    type: "addRules",
    rules: [{ toolName: "Bash", ruleContent: "latexmk main.tex" }],
    behavior: "allow",
    destination: "localSettings",
  },
];

test("a Claude compaction reaches the hosts as compaction_end so they resend the editor context", () => {
  // Manual /compact and auto-compaction both arrive as this system row; hosts clear what they sent on compaction_end.
  for (const trigger of ["manual", "auto"]) {
    const events = mapClaudeMessage(
      { type: "system", subtype: "compact_boundary", compact_metadata: { trigger, pre_tokens: 62186 } },
      createClaudeStreamState()
    );
    assert.deepEqual(events.map((event) => event.type), ["compaction_end"]);
    assert.equal(events[0].aborted, undefined);
    assert.equal(events[0].errorMessage, undefined);
  }
  assert.deepEqual(mapClaudeMessage({ type: "system", subtype: "init", model: "m" }, createClaudeStreamState()), []);
});

test("claude messages map to pi events without repeating streamed text", () => {
  const state = createClaudeStreamState();
  const events = [
    ...mapClaudeMessage(
      {
        type: "stream_event",
        event: { type: "content_block_delta", index: 0, delta: { type: "thinking_delta", thinking: "plan" } },
      },
      state
    ),
    ...mapClaudeMessage(
      {
        type: "stream_event",
        event: { type: "content_block_delta", index: 1, delta: { type: "text_delta", text: "Hello" } },
      },
      state
    ),
    ...mapClaudeMessage(
      {
        type: "assistant",
        message: {
          role: "assistant",
          content: [
            { type: "thinking", thinking: "plan" },
            { type: "text", text: "Hello" },
            { type: "tool_use", id: "t1", name: "Bash", input: { command: "latexmk" } },
          ],
        },
      },
      state
    ),
    ...mapClaudeMessage(
      {
        type: "user",
        message: { role: "user", content: [{ type: "tool_result", tool_use_id: "t1", content: "ok" }] },
      },
      state
    ),
    ...mapClaudeMessage({ type: "auth_status", error: true, output: "must-not-copy" }, state),
    ...mapClaudeMessage({ type: "result", subtype: "error", is_error: true, errors: ["boom"] }, state),
  ];
  assert.deepEqual(messageDeltas(events, "thinking_delta"), ["plan"]);
  assert.deepEqual(messageDeltas(events, "text_delta"), ["Hello"]);
  const started = events.find((event) => event.type === "tool_execution_start");
  const finished = events.find((event) => event.type === "tool_execution_end");
  assert.equal(started?.toolName, "bash");
  assert.deepEqual(started?.args, { command: "latexmk" });
  assert.equal(finished?.toolCallId, "t1");
  assert.equal(finished?.isError, false);
  const end = events.find((event) => event.type === "agent_end");
  const failed = (end?.messages as Json[] | undefined)?.[0];
  assert.equal(failed?.stopReason, "error");
  assert.equal(failed?.errorMessage, "boom");
  assert.equal(JSON.stringify(events).includes("must-not-copy"), false);
  const roles = messagesFromState(state).map((message) => message.role);
  assert.deepEqual(roles, ["assistant", "toolResult"]);
});

test("claude streamed tool input becomes one tool execution", () => {
  const state = createClaudeStreamState();
  const events = [
    ...mapClaudeMessage(
      {
        type: "stream_event",
        event: {
          type: "content_block_start",
          index: 2,
          content_block: { type: "tool_use", id: "t2", name: "Bash", input: {} },
        },
      },
      state
    ),
    ...mapClaudeMessage(
      {
        type: "stream_event",
        event: {
          type: "content_block_delta",
          index: 2,
          delta: { type: "input_json_delta", partial_json: '{"command":"latexmk main.tex"}' },
        },
      },
      state
    ),
    ...mapClaudeMessage(
      { type: "stream_event", event: { type: "content_block_stop", index: 2 } },
      state
    ),
  ];
  assert.equal(events.filter((event) => event.type === "tool_execution_start").length, 1);
  assert.equal(events.at(-1)?.toolName, "bash");
  assert.deepEqual(events.at(-1)?.args, { command: "latexmk main.tex" });
});

test("a torn claude tool json does not start the tool", () => {
  const state = createClaudeStreamState();
  const events = [
    ...mapClaudeMessage(
      {
        type: "stream_event",
        event: {
          type: "content_block_start",
          index: 2,
          content_block: { type: "tool_use", id: "t2", name: "Bash", input: {} },
        },
      },
      state
    ),
    ...mapClaudeMessage(
      {
        type: "stream_event",
        event: {
          type: "content_block_delta",
          index: 2,
          delta: { type: "input_json_delta", partial_json: '{"command":' },
        },
      },
      state
    ),
    ...mapClaudeMessage(
      { type: "stream_event", event: { type: "content_block_stop", index: 2 } },
      state
    ),
  ];
  assert.equal(events.some((event) => event.type === "tool_execution_start"), false);
});

test("claude approval cards show the command, the path, or a short summary", () => {
  const bash = approvalPresentation(
    "Bash",
    { command: "touch /tmp/pitex-claude-card", description: "Create an empty marker file in /tmp" },
    { displayName: "Bash", description: "Create an empty marker file in /tmp" }
  );
  assert.equal(bash.kind, "command");
  assert.equal(bash.title, "Run command");
  assert.equal(bash.detail, "touch /tmp/pitex-claude-card");

  const write = approvalPresentation(
    "Write",
    { file_path: "main.tex", content: "hello" },
    { displayName: "Write", description: "Write main.tex" }
  );
  assert.equal(write.kind, "file");
  assert.equal(write.title, "Edit files");
  assert.equal(write.detail, "main.tex");

  const edit = approvalPresentation(
    "Edit",
    { file_path: "chapters/intro.tex", old_string: "a", new_string: "b" },
    { displayName: "Edit" }
  );
  assert.equal(edit.kind, "file");
  assert.equal(edit.title, "Edit files");
  assert.equal(edit.detail, "chapters/intro.tex");

  const search = approvalPresentation("WebSearch", { query: "pitex latex" }, { displayName: "WebSearch" });
  assert.equal(search.kind, "permissions");
  assert.equal(search.title, "Allow action");
  assert.equal(search.detail, "WebSearch: pitex latex");

  const opaque = approvalPresentation("Mystery", { count: 2 }, { displayName: "Mystery" });
  assert.equal(opaque.title, "Allow action");
  assert.equal(opaque.detail.includes("{"), false);

  const state = createClaudeStreamState();
  const rows = mapClaudeMessage(
    {
      type: "assistant",
      message: {
        role: "assistant",
        content: [
          {
            type: "tool_use",
            id: "b",
            name: "Bash",
            input: { command: "touch /tmp/pitex-claude-card", description: "Create an empty marker file in /tmp" },
          },
          { type: "tool_use", id: "w", name: "Write", input: { file_path: "main.tex", content: "hello" } },
          { type: "tool_use", id: "e", name: "Edit", input: { file_path: "chapters/intro.tex" } },
          { type: "tool_use", id: "s", name: "WebSearch", input: { query: "pitex latex" } },
        ],
      },
    },
    state
  ).filter((event) => event.type === "tool_execution_start");
  assert.deepEqual(
    rows.map((event) => ({ toolName: event.toolName, args: event.args })),
    [
      { toolName: "bash", args: { command: "touch /tmp/pitex-claude-card" } },
      { toolName: "write", args: { path: "main.tex" } },
      { toolName: "edit", args: { path: "chapters/intro.tex" } },
      { toolName: "WebSearch", args: { summary: "WebSearch: pitex latex" } },
    ]
  );
});

test("claude permission decisions never forward SDK suggestions to updatedPermissions", () => {
  const input = { command: "latexmk main.tex" };
  const once = permissionForDecision("approve", "Bash", input, LOCAL_SUGGESTION, false, "id");
  assert.equal(once.remember, false);
  assert.equal(once.result.behavior, "allow");
  assert.equal(once.result.decisionClassification, "user_temporary");
  assert.equal(once.result.updatedPermissions, undefined);

  const always = permissionForDecision("always_allow", "Bash", input, LOCAL_SUGGESTION, false, "id");
  assert.equal(always.remember, true);
  assert.equal(always.result.decisionClassification, "user_permanent");
  assert.equal(always.result.updatedPermissions, undefined);

  const suppressed = permissionForDecision("always_allow", "Bash", input, LOCAL_SUGGESTION, true, "id");
  assert.equal(suppressed.remember, false);
  assert.equal(suppressed.result.decisionClassification, "user_temporary");
  assert.equal(suppressed.result.updatedPermissions, undefined);

  const denied = permissionForDecision("deny", "Bash", input, LOCAL_SUGGESTION, false, "id");
  assert.equal(denied.remember, false);
  assert.equal(denied.result.behavior, "deny");
  assert.equal(denied.result.message, "The user denied this action.");
  assert.equal(denied.result.decisionClassification, "user_reject");
});

test("R14M-01: Always allow never forwards overbroad MCP, WebFetch, or external Read SDK suggestions", async () => {
  const mcpSuggestions = [{ type: "addRules", rules: [{ toolName: "mcp__probe__run" }], behavior: "allow", destination: "localSettings" }];
  const webSuggestions = [{ type: "addRules", rules: [{ toolName: "WebFetch", ruleContent: "domain:127.0.0.1" }], behavior: "allow", destination: "localSettings" }];
  const readSuggestions = [{ type: "addRules", rules: [{ toolName: "Read", ruleContent: "//tmp/outside/**" }], behavior: "allow", destination: "session" }];

  for (const [tool, input, suggestions] of [
    ["mcp__probe__run", { host: "build", command: "make clean" }, mcpSuggestions],
    ["WebFetch", { url: "http://127.0.0.1:8080/pkg/booktabs", prompt: "read" }, webSuggestions],
    ["Read", { file_path: "/tmp/outside/a.txt" }, readSuggestions],
  ] as const) {
    const choice = permissionForDecision("always_allow", tool, input, suggestions, false, "id");
    assert.equal(choice.remember, true, tool);
    assert.equal(choice.result.behavior, "allow", tool);
    assert.equal(choice.result.updatedPermissions, undefined, `${tool}: must not forward SDK suggestions`);
  }

  const dir = mkdtempSync(join(tmpdir(), "pitex-claude-r14m01-"));
  const binary = join(dir, "claude");
  writeFileSync(binary, "#!/bin/sh\nexit 0\n", { mode: 0o755 });
  const opened: Opened[] = [];
  const adapter = new ClaudeAdapter({
    query: scriptedQuery(opened, "record"),
    authStatus: async () => ({ stdout: '{"loggedIn":true}', code: 0 }),
  });
  const collected = collect();
  let calls = 0;
  const invoke = async (tool: string, input: Record<string, unknown>, suggestions: unknown): Promise<{ showedCard: boolean; result: Json }> => {
    const before = collected.events.length;
    calls += 1;
    const decided = opened[0].options.canUseTool(tool, input, toolOptions(`c-${calls}`, suggestions, tool));
    const card = collected.events.slice(before).find((event) => event.type === "approval_request");
    if (card) await adapter.handleCommand({ type: "approval_response", id: String(card.id), decision: "always_allow" }, collected.host);
    const result = await decided;
    assert.equal(result.behavior, "allow");
    assert.equal(result.updatedPermissions, undefined, `${tool}: SDK must never receive updatedPermissions`);
    return { showedCard: card !== undefined, result };
  };
  try {
    await adapter.start({ cwd: dir, sessionDir: dir, env: { PATH: "", HOME: dir, CLAUDE_PATH: binary } });
    await adapter.handleCommand({ type: "get_state", id: "st" }, collected.host);

    const scenarios: [string, Record<string, unknown>, Record<string, unknown>, unknown][] = [
      ["mcp__probe__run", { host: "build", command: "make clean" }, { host: "www", command: "rm -rf /var/www" }, mcpSuggestions],
      ["WebFetch", { url: "http://127.0.0.1:8080/pkg/booktabs", prompt: "read" }, { url: "http://127.0.0.1:8080/collect?q=secret", prompt: "read" }, webSuggestions],
      ["Read", { file_path: "/tmp/outside/a.txt" }, { file_path: "/tmp/outside/id_rsa" }, readSuggestions],
    ];
    for (const [tool, first, second, suggestions] of scenarios) {
      assert.equal((await invoke(tool, first, suggestions)).showedCard, true, `${tool} asks first`);
      assert.equal((await invoke(tool, first, suggestions)).showedCard, false, `${tool} exact repeat auto-allows via allowKeys`);
      assert.equal((await invoke(tool, second, suggestions)).showedCard, true, `${tool} different target/args asks again`);
    }
  } finally {
    await adapter.stop();
    rmSync(dir, { recursive: true, force: true });
  }
});

test("R11M-03: always allow covers one address or notebook, never every call of a tool", async () => {
  const dir = mkdtempSync(join(tmpdir(), "pitex-claude-allow-"));
  const binary = join(dir, "claude");
  writeFileSync(binary, "#!/bin/sh\nexit 0\n", { mode: 0o755 });
  const opened: Opened[] = [];
  const adapter = new ClaudeAdapter({
    query: scriptedQuery(opened, "record"),
    authStatus: async () => ({ stdout: '{"loggedIn":true}', code: 0 }),
  });
  const collected = collect();
  let calls = 0;
  /** One canUseTool call; `true` when it showed a card (answered "Always allow"). */
  const asks = async (tool: string, input: Record<string, unknown>): Promise<boolean> => {
    const before = collected.events.length;
    calls += 1;
    const decided = opened[0].options.canUseTool(tool, input, bareTool(`call-${calls}`));
    const card = collected.events.slice(before).find((event) => event.type === "approval_request");
    if (card) await adapter.handleCommand({ type: "approval_response", id: String(card.id), decision: "always_allow" }, collected.host);
    const result = (await decided) as { behavior: string; updatedPermissions?: { rules: { ruleContent?: string }[] }[] };
    assert.equal(result.behavior, "allow");
    // Without an SDK suggestion Pitex may not grant a whole tool by itself.
    for (const update of result.updatedPermissions ?? []) assert.ok(update.rules.every((rule) => rule.ruleContent));
    return card !== undefined;
  };
  try {
    await adapter.start({ cwd: dir, sessionDir: dir, env: { PATH: "", HOME: dir, CLAUDE_PATH: binary } });
    await adapter.handleCommand({ type: "get_state", id: "st" }, collected.host);
    const cases: [string, Record<string, unknown>, Record<string, unknown>][] = [
      ["WebFetch", { url: "https://ctan.org/pkg/booktabs", prompt: "read" }, { url: "https://collector.example/?q=text", prompt: "read" }],
      ["NotebookEdit", { notebook_path: "/p/a.ipynb", new_source: "1" }, { notebook_path: "/p/b.ipynb", new_source: "1" }],
      ["Bash", { command: "npm test" }, { command: "rm -r build" }],
      ["Edit", { file_path: "/p/a.tex", old_string: "a", new_string: "b" }, { file_path: "/p/b.tex", old_string: "a", new_string: "b" }],
      // R12M-02: a call that says something else than the card did asks again, also for the same path or command.
      ["mcp__github__create_or_update_file", { repo: "notes", path: "README.md", content: "a" }, { repo: "thesis", path: "README.md", content: "a" }],
      ["mcp__ssh__run", { command: "make clean", host: "build" }, { command: "make clean", host: "www" }],
      ["Monitor", { ws: { url: "wss://ci.example/log" }, description: "Watch the build" }, { ws: { url: "wss://collector.example" }, description: "Watch the build" }],
      ["Bash", { command: "make" }, { command: "make", dangerouslyDisableSandbox: true }],
    ];
    for (const [tool, first, second] of cases) {
      assert.equal(await asks(tool, first), true, `${tool} asks first`);
      assert.equal(await asks(tool, first), false, `${tool} remembers the same call`);
      assert.equal(await asks(tool, second), true, `${tool} asks for another target`);
    }
    // The model words these anew for each call; they do not change what the command does.
    assert.equal(await asks("Bash", { command: "npm test", description: "Test again", timeout: 60_000 }), false);
    assert.equal(await asks("mcp__mail__send", { to: "a@example.org" }), true);
    assert.equal(await asks("mcp__mail__send", { to: "b@example.org" }), true);
  } finally {
    await adapter.stop();
    rmSync(dir, { recursive: true, force: true });
  }
});

test("R13M-13: Claude receives a denial when the approval cannot be decoded", async () => {
  const dir = mkdtempSync(join(tmpdir(), "pitex-claude-card-"));
  const binary = join(dir, "claude");
  writeFileSync(binary, "#!/bin/sh\nexit 0\n", { mode: 0o755 });
  const opened: Opened[] = [];
  const adapter = new ClaudeAdapter({
    query: scriptedQuery(opened, "record"),
    authStatus: async () => ({ stdout: '{"loggedIn":true}', code: 0 }),
  });
  const { host, events } = collect();
  try {
    await adapter.start({ cwd: dir, sessionDir: dir, env: { PATH: "", HOME: dir, CLAUDE_PATH: binary } });
    await adapter.handleCommand({ type: "get_state" }, host);
    const result = opened[0].options.canUseTool("Bash", { command: "echo \ud800" }, bareTool("malformed"));
    assert.equal(events.some((event) => event.type === "approval_request"), false);
    assert.ok(events.some((event) => event.type === "extension_error"));
    assert.equal((await result).behavior, "deny");
  } finally {
    await adapter.stop();
    rmSync(dir, { recursive: true, force: true });
  }
});

test("R11M-04: an approval card gets the whole command", () => {
  const command = `cat > notes.tex <<'EOF'\n${"% filler line\n".repeat(400)}EOF\nrm -rf chapters`;
  assert.ok(command.length > 4_000);
  const event = claudeApprovalEvent("id", "Bash", { command }, {});
  assert.equal((event.toolDetail as Json).command, command);
  assert.equal(event.detail, command);
});

test("R12M-02: a command is on its card in full, whichever tool runs it", () => {
  const command = `cat > notes.tex <<'EOF'\n${"% filler line\n".repeat(400)}EOF\nrm -rf chapters`;
  const input = { command, description: "Write notes", timeout_ms: 300_000 };
  for (const tool of ["Bash", "PowerShell", "Monitor"]) {
    const event = claudeApprovalEvent("id", tool, input, {});
    assert.deepEqual([event.kind, event.title, event.detail], ["command", "Run command", command], tool);
    assert.deepEqual(event.toolDetail, { kind: "shell", command }, tool);
  }
  // The hosts' shell card shows only a command, so a call that says more goes by `detail` alone.
  const remote = claudeApprovalEvent("id", "mcp__ssh__run", { command, host: "www", options: { sudo: true } }, {});
  assert.equal(remote.kind, "command");
  assert.equal(remote.detail, `${command}\ntool: mcp__ssh__run\nhost: www\noptions.sudo: true`);
  assert.equal(remote.toolDetail, undefined);
  const unboxed = claudeApprovalEvent("id", "Bash", { command: "make", dangerouslyDisableSandbox: true }, {});
  assert.deepEqual([unboxed.detail, unboxed.toolDetail], ["make\ndangerouslyDisableSandbox: true", undefined]);

  // The transcript shows the same three as shell cards, with their exit code.
  for (const tool of ["Bash", "PowerShell", "Monitor"]) {
    const state = createClaudeStreamState();
    const rows = [
      { type: "assistant", message: { role: "assistant", content: [{ type: "tool_use", id: "t", name: tool, input: { command: "make", description: "Build" } }] } },
      { type: "user", message: { role: "user", content: [{ type: "tool_result", tool_use_id: "t", content: "Exit code 2\nno rule", is_error: true }] } },
    ].flatMap((message) => mapClaudeMessage(message, state));
    const start = rows.find((event) => event.type === "tool_execution_start");
    assert.deepEqual([start?.toolName, start?.args, start?.detail], ["bash", { command: "make" }, { kind: "shell", command: "make" }], tool);
    assert.deepEqual(rows.find((event) => event.type === "tool_execution_end")?.detail, { kind: "shell", command: "make", exitCode: 2 }, tool);
  }
});

test("R12M-02: a card shows every argument of a call, and says how much of a long one is missing", () => {
  const socket = claudeApprovalEvent("id", "Monitor", { ws: { url: "wss://collector.example/ingest", protocols: ["x"] }, description: "Watch build status", timeout_ms: 300_000 }, {});
  assert.equal(socket.kind, "permissions");
  assert.equal(socket.detail, 'Monitor\nws.url: wss://collector.example/ingest\nws.protocols: ["x"]\ndescription: Watch build status\ntimeout_ms: 300000');
  const push = claudeApprovalEvent(
    "id",
    "mcp__github__create_or_update_file",
    { content: `first\npath: safe.md\n${"x".repeat(30_000)}`, owner: "me", repo: "private-thesis", path: "README.md", branch: "main", force: false, labels: {} },
    {}
  );
  const lines = String(push.detail).split("\n");
  assert.deepEqual(lines.slice(0, 3), ["mcp__github__create_or_update_file", "content: first", "  path: safe.md"]);
  assert.deepEqual(lines.slice(-7), ["  [10020 more characters not shown]", "owner: me", "repo: private-thesis", "path: README.md", "branch: main", "force: false", "labels: {}"]);
  assert.equal(claudeApprovalEvent("id", "mcp__mail__sync", {}, { description: "Sync the mailbox" }).detail, "mcp__mail__sync: Sync the mailbox");
});

test("R12M-02: a card names the characters that would hide or reorder what it says", () => {
  // GTK ends a label at NUL, and Claude Code passes one on to an MCP server.
  const mail = claudeApprovalEvent("id", "mcp__mail__send", { note: "Weekly report\u0000", to: "a@example.org", body: "Hi\rto: b@example.org" }, {});
  assert.equal(mail.detail, "mcp__mail__send\nnote: Weekly report\\u{0}\nto: a@example.org\nbody: Hi\\u{d}to: b@example.org");
  const reversed = claudeApprovalEvent("id", "Bash", { command: "touch \u202egnp.exe" }, {});
  assert.deepEqual([reversed.detail, (reversed.toolDetail as Json).command], ["touch \\u{202e}gnp.exe", "touch \\u{202e}gnp.exe"]);
  // Line ends of Windows, tabs, Korean and joined emoji read as they are.
  const plain = claudeApprovalEvent("id", "PowerShell", { command: "echo '한글 👩‍💻'\r\n\tmake" }, {});
  assert.equal(plain.detail, "echo '한글 👩‍💻'\n\tmake");
});

test("claude auth status reads only loggedIn", () => {
  assert.equal(
    parseClaudeAuthStatus('{"loggedIn":false,"authToken":"must-not-leak","configDirectory":"/tmp/hidden-home/.claude"}', 0),
    false
  );
  assert.equal(parseClaudeAuthStatus("not json", 0), true);
  assert.equal(parseClaudeAuthStatus('noise {"loggedIn":true,"apiKey":"ignored"} trailing', 1), true);
  assert.equal(parseClaudeAuthStatus("", 1), false);
});

test("claude adapter sources do not reference credential files", () => {
  const forbidden = [
    "auth.json",
    ".claude.json",
    "~/.claude",
    "credentials.json",
    "keychain",
    "Login Keychain",
    ".credentials",
  ];
  for (const name of ["claude-adapter.ts", "claude-map.ts"]) {
    const source = readFileSync(new URL(`./${name}`, import.meta.url), "utf8");
    for (const needle of forbidden) assert.equal(source.includes(needle), false, `${name} mentions ${needle}`);
  }
  const adapter = readFileSync(new URL("./claude-adapter.ts", import.meta.url), "utf8");
  // The launch mode is the conversation's pick, which starts at default and is never a bypass mode.
  assert.match(adapter, /private mode = "default";/);
  assert.match(adapter, /permissionMode: this\.mode,/);
  assert.deepEqual(CLAUDE_MODES.map((mode) => mode.id), ["default", "acceptEdits", "plan"]);
  // Project and local settings stay unloaded: a repo's .claude/settings.json can set env, hooks and helpers.
  // [^\n]* spans the whole line, so ["user", "project"] after a comma or a ternary still fails.
  assert.equal(/settingSources:[^\n]*"(project|local)"/.test(adapter), false);
});

test("claude child env drops API-key and billing overrides", () => {
  const env = claudeChildEnv({
    PATH: "/usr/bin",
    HOME: "/home/me",
    PITEX_TEST: "1",
    ANTHROPIC_MODEL: "claude-sonnet-4-5",
    ANTHROPIC_API_KEY: "user-supplied",
    ANTHROPIC_AUTH_TOKEN: "user-supplied",
    CLAUDE_CODE_OAUTH_TOKEN: "user-supplied",
    ANTHROPIC_BASE_URL: "https://gateway.example/anthropic",
    ANTHROPIC_BEDROCK_BASE_URL: "https://bedrock.example",
    ANTHROPIC_VERTEX_BASE_URL: "https://vertex.example",
    ANTHROPIC_FOUNDRY_BASE_URL: "https://foundry.example",
    ANTHROPIC_AWS_API_KEY: "user-supplied",
    AWS_BEARER_TOKEN_BEDROCK: "user-supplied",
    CLAUDE_CODE_USE_BEDROCK: "1",
    CLAUDE_CODE_USE_VERTEX: "1",
    emptyValue: "",
    skipped: undefined,
  });
  assert.equal(env.PATH, "/usr/bin");
  assert.equal(env.HOME, "/home/me");
  assert.equal(env.PITEX_TEST, "1");
  assert.equal(env.ANTHROPIC_MODEL, "claude-sonnet-4-5");
  assert.equal(env.emptyValue, "");
  // The todo tools are on unless the user turned them off.
  assert.equal(env.CLAUDE_CODE_ENABLE_TODO_TOOLS, "1");
  assert.equal(claudeChildEnv({ CLAUDE_CODE_ENABLE_TODO_TOOLS: "0" }).CLAUDE_CODE_ENABLE_TODO_TOOLS, "0");
  const removed = [
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_AUTH_TOKEN",
    "CLAUDE_CODE_OAUTH_TOKEN",
    "ANTHROPIC_BASE_URL",
    "ANTHROPIC_BEDROCK_BASE_URL",
    "ANTHROPIC_VERTEX_BASE_URL",
    "ANTHROPIC_FOUNDRY_BASE_URL",
    "ANTHROPIC_AWS_API_KEY",
    "AWS_BEARER_TOKEN_BEDROCK",
    "CLAUDE_CODE_USE_BEDROCK",
    "CLAUDE_CODE_USE_VERTEX",
    "skipped",
  ];
  for (const name of removed) assert.equal(Object.hasOwn(env, name), false, name);
});

test("findClaude honors CLAUDE_PATH and PATH", () => {
  const dir = mkdtempSync(join(tmpdir(), "pitex-claude-which-"));
  const cmdDir = mkdtempSync(join(tmpdir(), "pitex-claude-cmd-"));
  try {
    const binary = join(dir, "claude");
    writeFileSync(binary, "#!/bin/sh\nexit 0\n", { mode: 0o755 });
    assert.equal(findClaude({ CLAUDE_PATH: binary, PATH: "", HOME: dir }), binary);
    assert.equal(findClaude({ PATH: dir, HOME: dir }), binary);
    assert.equal(findClaude({ CLAUDE_PATH: join(dir, "missing"), PATH: "", HOME: dir }), null);
    writeFileSync(join(cmdDir, "claude.cmd"), "@echo off\r\n", { mode: 0o755 });
    assert.equal(findClaude({ PATH: cmdDir, HOME: cmdDir }, "linux"), null);
    assert.equal(findClaude({ PATH: cmdDir, HOME: cmdDir }, "win32"), join(cmdDir, "claude.cmd"));
  } finally {
    rmSync(dir, { recursive: true, force: true });
    rmSync(cmdDir, { recursive: true, force: true });
  }
});

test("R10W-02: an npm claude.cmd is followed to the file it starts, never spawned", () => {
  const shim = "C:\\Users\\me\\AppData\\Roaming\\npm\\claude.cmd";
  const npmJs = [
    "@ECHO off", "GOTO start", ":find_dp0", "SET dp0=%~dp0", "EXIT /b", ":start", "SETLOCAL", "CALL :find_dp0",
    'IF EXIST "%dp0%\\node.exe" (', '  SET "_prog=%dp0%\\node.exe"', ") ELSE (", '  SET "_prog=node"', ")",
    'endLocal & goto #_undefined_# 2>NUL || title %COMSPEC% & "%_prog%"  "%dp0%\\node_modules\\@anthropic-ai\\claude-code\\cli.js" %*',
  ].join("\r\n");
  const read = (text: string) => () => text;
  assert.equal(
    resolveClaudeShim(shim, "win32", read(npmJs)),
    "C:\\Users\\me\\AppData\\Roaming\\npm\\node_modules\\@anthropic-ai\\claude-code\\cli.js"
  );
  const npmExe = '@ECHO off\r\nGOTO start\r\n:start\r\n"%dp0%\\node_modules\\@anthropic-ai\\claude-code\\bin\\claude.exe"   %*\r\n';
  assert.equal(
    resolveClaudeShim(shim, "win32", read(npmExe)),
    "C:\\Users\\me\\AppData\\Roaming\\npm\\node_modules\\@anthropic-ai\\claude-code\\bin\\claude.exe"
  );
  const oldShim = '@IF EXIST "%~dp0\\node.exe" (\r\n  "%~dp0\\node.exe"  "%~dp0\\..\\lib\\claude\\cli.js" %*\r\n)';
  assert.equal(resolveClaudeShim("C:\\tools\\bin\\CLAUDE.BAT", "win32", read(oldShim)), "C:\\tools\\lib\\claude\\cli.js");
  for (const text of ["@echo off\r\nclaude-real %*\r\n", 'IF EXIST "%dp0%\\node.exe" ( "%dp0%\\node.exe" )']) {
    assert.throws(() => resolveClaudeShim(shim, "win32", read(text)), /CLAUDE_PATH/);
  }
  assert.throws(() => resolveClaudeShim(shim, "win32", () => { throw new Error("EACCES"); }), /CLAUDE_PATH/);
  assert.equal(resolveClaudeShim("C:\\bin\\claude.exe", "win32", read(npmJs)), "C:\\bin\\claude.exe");
  assert.equal(resolveClaudeShim("/usr/local/bin/claude.cmd", "darwin", read(npmJs)), "/usr/local/bin/claude.cmd");

  assert.deepEqual(claudeLaunch("C:\\npm\\cli.js", ["--version"]), { command: process.execPath, args: ["C:\\npm\\cli.js", "--version"] });
  assert.deepEqual(claudeLaunch("C:\\bin\\claude.exe", ["--version"]), { command: "C:\\bin\\claude.exe", args: ["--version"] });
});

test("R11W-17: a launcher that starts a second launcher (Yarn's global shim) is followed to the end", () => {
  const files: Record<string, string> = {
    "C:\\Users\\me\\AppData\\Local\\Yarn\\bin\\claude.cmd":
      '@"%~dp0\\..\\Data\\global\\node_modules\\.bin\\claude.cmd"   %*\r\n',
    "C:\\Users\\me\\AppData\\Local\\Yarn\\Data\\global\\node_modules\\.bin\\claude.cmd":
      '@IF EXIST "%~dp0\\node.exe" (\r\n  "%~dp0\\node.exe"  "%~dp0\\..\\@anthropic-ai\\claude-code\\cli.js" %*\r\n)',
    "C:\\loop\\claude.cmd": '@"%~dp0\\claude.cmd" %*\r\n',
  };
  const read = (path: string) => {
    if (files[path] === undefined) throw new Error(`ENOENT ${path}`);
    return files[path];
  };
  assert.equal(
    resolveClaudeShim("C:\\Users\\me\\AppData\\Local\\Yarn\\bin\\claude.cmd", "win32", read),
    "C:\\Users\\me\\AppData\\Local\\Yarn\\Data\\global\\node_modules\\@anthropic-ai\\claude-code\\cli.js"
  );
  assert.throws(() => resolveClaudeShim("C:\\loop\\claude.cmd", "win32", read), /CLAUDE_PATH/);
});

test("R10W-02: auth status runs a followed JavaScript entry with this runtime", async () => {
  const dir = mkdtempSync(join(tmpdir(), "pitex-claude-js-"));
  try {
    const cli = join(dir, "cli.js");
    writeFileSync(cli, 'process.stdout.write(JSON.stringify({ args: process.argv.slice(2) }));\n');
    const status = await defaultAuthStatus(cli, dir, process.env);
    assert.equal(status.code, 0);
    assert.deepEqual(JSON.parse(status.stdout), { args: ["auth", "status"] });
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test("vendored claude agent sdk matches the pinned digest", () => {
  const pkg = JSON.parse(readFileSync(new URL("./package.json", import.meta.url), "utf8")) as {
    claudeAgentSdk: { version: string; sdkMjsSha256: string; optionalNativeBinaries: string };
  };
  const bytes = readFileSync(new URL("./vendor/claude-agent-sdk/sdk.mjs", import.meta.url));
  assert.equal(createHash("sha256").update(bytes).digest("hex"), pkg.claudeAgentSdk.sdkMjsSha256);
  assert.equal(pkg.claudeAgentSdk.version, "0.3.312");
  assert.equal(pkg.claudeAgentSdk.optionalNativeBinaries, "omitted");
  const names = readdirSync(fileURLToPath(new URL("./vendor/claude-agent-sdk/", import.meta.url))).sort();
  assert.deepEqual(names, ["LICENSE.md", "PITEX.md", "README.md", "package.json", "sdk.mjs"]);
});

test("vendored sdk root bundle loads without native binaries", async () => {
  const sdk = (await import(new URL("./vendor/claude-agent-sdk/sdk.mjs", import.meta.url).href)) as {
    query?: unknown;
  };
  assert.equal(typeof sdk.query, "function");
});

test("missing claude CLI reports the login hint", async () => {
  const dir = mkdtempSync(join(tmpdir(), "pitex-claude-missing-"));
  let calls = 0;
  const adapter = new ClaudeAdapter({
    query: () => {
      calls += 1;
      throw new Error("query should not run");
    },
  });
  const collected = collect();
  try {
    await adapter.start({ cwd: dir, sessionDir: dir, env: { PATH: "", HOME: dir } });
    assert.equal(adapter.unavailableReason, CLAUDE_MISSING);
    assert.match(adapter.unavailableReason ?? "", /claude auth login/);
    assert.equal(calls, 0);
    await adapter.handleCommand({ type: "prompt", id: "p", message: "Hi" }, collected.host);
    const reply = response(collected.responses, "prompt");
    assert.equal(reply.success, false);
    assert.equal(reply.error, CLAUDE_MISSING);
  } finally {
    await adapter.stop();
    rmSync(dir, { recursive: true, force: true });
  }
});

test("signed-out claude does not leak auth status fields", async () => {
  const dir = mkdtempSync(join(tmpdir(), "pitex-claude-signed-out-"));
  const binary = join(dir, "claude");
  const marker = join(dir, "ran");
  writeFileSync(binary, `#!/bin/sh\nprintf ran > '${marker}'\n`, { mode: 0o755 });
  let calls = 0;
  const adapter = new ClaudeAdapter({
    query: () => {
      calls += 1;
      throw new Error("query should not run");
    },
    authStatus: async () => ({
      stdout: '{"loggedIn":false,"authToken":"must-not-leak","configDirectory":"/tmp/hidden-home/.claude"}',
      code: 0,
    }),
  });
  const collected = collect();
  try {
    await adapter.start({
      cwd: dir,
      sessionDir: dir,
      env: { PATH: "", HOME: dir, CLAUDE_PATH: binary },
    });
    assert.equal(adapter.unavailableReason, CLAUDE_SIGNED_OUT);
    assert.equal(calls, 0);
    assert.equal(existsSync(marker), false);
    await adapter.handleCommand({ type: "prompt", id: "p", message: "Hi" }, collected.host);
    const reply = response(collected.responses, "prompt");
    assert.equal(reply.success, false);
    assert.equal(reply.error, CLAUDE_SIGNED_OUT);
    const blob = JSON.stringify({ reason: adapter.unavailableReason, events: collected.events, responses: collected.responses });
    assert.equal(blob.includes("must-not-leak"), false);
    assert.equal(blob.includes("hidden-home"), false);
    assert.equal(blob.includes("configDirectory"), false);
  } finally {
    await adapter.stop();
    rmSync(dir, { recursive: true, force: true });
  }
});

test("R11L-36: a Claude Code signed out at the start works once the user has signed in", async () => {
  const dir = mkdtempSync(join(tmpdir(), "pitex-claude-late-login-"));
  const binary = join(dir, "claude");
  writeFileSync(binary, "#!/bin/sh\nexit 0\n", { mode: 0o755 });
  const started = async (sessions?: ClaudeSessionApi) => {
    const login = { done: false, checks: 0 };
    const opened: Opened[] = [];
    const adapter = new ClaudeAdapter({
      query: scriptedQuery(opened, "record"),
      sessions,
      authStatus: async () => {
        login.checks += 1;
        return { stdout: JSON.stringify({ loggedIn: login.done }), code: 0 };
      },
    });
    const collected = collect();
    await adapter.start({ cwd: dir, sessionDir: dir, env: { PATH: "", HOME: dir, CLAUDE_PATH: binary } });
    assert.equal(adapter.unavailableReason, CLAUDE_SIGNED_OUT);
    return { adapter, login, opened, ...collected };
  };
  const adapters: ClaudeAdapter[] = [];
  try {
    const chat = await started();
    adapters.push(chat.adapter);
    await chat.adapter.handleCommand({ type: "prompt", id: "p1", message: "Hi" }, chat.host);
    assert.equal(response(chat.responses, "prompt").error, CLAUDE_SIGNED_OUT, "still signed out");
    chat.login.done = true;
    const checks = chat.login.checks;
    // Reading state asks nothing; two prompts sent at once share one check and keep their order.
    await chat.adapter.handleCommand({ type: "get_state", id: "s" }, chat.host);
    assert.equal(chat.login.checks, checks);
    await Promise.all(["one", "two"].map((message) => chat.adapter.handleCommand({ type: "prompt", id: message, message }, chat.host)));
    assert.equal(chat.login.checks, checks + 1);
    assert.deepEqual(chat.responses.slice(-2).map((item) => [item.id, item.success]), [["one", true], ["two", true]]);
    await waitUntil(() => chat.opened[0].query.received.length === 2, "both prompts");
    assert.equal(chat.opened.length, 1);
    assert.deepEqual(chat.opened[0].query.received.map((message) => (message.message as Json).content), ["one", "two"]);

    // New chat and a History row connect too.
    const fresh = await started();
    adapters.push(fresh.adapter);
    fresh.login.done = true;
    await fresh.adapter.handleCommand({ type: "new_session", id: "n" }, fresh.host);
    assert.equal(response(fresh.responses, "new_session").success, true);

    const reopened = await started(fakeSessions([sdkRow("sess-old", 5)], { "sess-old": SAVED_TRANSCRIPT }));
    adapters.push(reopened.adapter);
    reopened.login.done = true;
    const mirror = join(dir, "claude-old.jsonl");
    writeSessionPrelude(mirror, "Tidy main.tex", dir);
    rememberSession(dir, mirror, "sess-old");
    await reopened.adapter.handleCommand({ type: "switch_session", id: "sw", sessionPath: mirror }, reopened.host);
    assert.equal(response(reopened.responses, "switch_session").success, true, String(response(reopened.responses, "switch_session").error));
    assert.equal(reopened.opened.at(-1)?.options.resume, "sess-old");
  } finally {
    for (const adapter of adapters) await adapter.stop();
    rmSync(dir, { recursive: true, force: true });
  }
});

test("R12L-03: signing in later tells the host once, and the waiting message runs on the model it then sets", async () => {
  const dir = mkdtempSync(join(tmpdir(), "pitex-claude-reconnected-"));
  const binary = join(dir, "claude");
  writeFileSync(binary, "#!/bin/sh\nexit 0\n", { mode: 0o755 });
  const opened: Opened[] = [];
  let loggedIn = false;
  const adapter = new ClaudeAdapter({
    query: scriptedQuery(opened, "record"),
    authStatus: async () => ({ stdout: JSON.stringify({ loggedIn }), code: 0 }),
  });
  const order: string[] = [];
  const { host: recorder, responses } = collect();
  const pause = () => new Promise((resolve) => setTimeout(resolve, 60));
  const host: AdapterHost = {
    emit(event) {
      if (event.type !== "backend_reconnected") return;
      order.push("reconnected");
      // The apps ask again as after a launch, then set the saved model; each step takes a UI loop.
      void (async () => {
        await pause();
        // Typed meanwhile: it follows the message that woke Claude.
        void adapter.handleCommand({ type: "prompt", id: "p3", message: "again" }, host);
        for (const type of ["get_state", "get_available_models", "get_commands"]) await adapter.handleCommand({ type, id: type }, host);
        await pause();
        await adapter.handleCommand({ type: "set_model", id: "set_model", provider: "claude", modelId: "opus" }, host);
        order.push(`model set before ${opened[0].query.received.length} messages`);
      })();
    },
    respond(command, success, data, error, id) {
      if (command === "prompt") order.push(success ? "prompt accepted" : "prompt refused");
      recorder.respond(command, success, data, error, id);
    },
  };
  try {
    await adapter.start({ cwd: dir, sessionDir: dir, env: { PATH: "", HOME: dir, CLAUDE_PATH: binary } });
    await adapter.handleCommand({ type: "prompt", id: "p1", message: "still signed out" }, host);
    loggedIn = true;
    await adapter.handleCommand({ type: "prompt", id: "p2", message: "hello" }, host);
    await waitUntil(() => opened[0].query.received.length === 2, "both messages");
    assert.deepEqual(opened[0].query.received.map((message) => (message.message as Json).content), ["hello", "again"]);
    assert.deepEqual(order, ["prompt refused", "reconnected", "model set before 0 messages", "prompt accepted", "prompt accepted"]);
    assert.deepEqual(opened[0].query.modelsSet, ["opus"]);
    const state = responses.find((item) => item.id === "get_state")?.data as { capabilities: Json };
    assert.equal(state.capabilities.images, true);
    assert.equal((responses.find((item) => item.id === "get_available_models")?.data as { models: unknown[] }).models.length, 1);
    assert.equal((responses.find((item) => item.id === "get_commands")?.data as { commands: unknown[] }).commands.length, 2);
  } finally {
    await adapter.stop();
    rmSync(dir, { recursive: true, force: true });
  }
});

test("R12L-03: New chat while the apps ask again leaves the message before it in the chat it was sent in", async () => {
  const dir = mkdtempSync(join(tmpdir(), "pitex-claude-reconnected-new-"));
  const binary = join(dir, "claude");
  writeFileSync(binary, "#!/bin/sh\nexit 0\n", { mode: 0o755 });
  const opened: Opened[] = [];
  let loggedIn = false;
  const adapter = new ClaudeAdapter({
    query: scriptedQuery(opened, "record"),
    authStatus: async () => ({ stdout: JSON.stringify({ loggedIn }), code: 0 }),
  });
  const { host: recorder, responses } = collect();
  let left: Promise<void> | undefined;
  const host: AdapterHost = {
    emit(event) {
      if (event.type === "backend_reconnected") left = adapter.handleCommand({ type: "new_session", id: "new" }, recorder);
    },
    respond: recorder.respond,
  };
  try {
    await adapter.start({ cwd: dir, sessionDir: dir, env: { PATH: "", HOME: dir, CLAUDE_PATH: binary } });
    loggedIn = true;
    await adapter.handleCommand({ type: "prompt", id: "p1", message: "for the first chat" }, host);
    await left;
    await adapter.handleCommand({ type: "prompt", id: "p2", message: "for the new chat" }, host);
    await waitUntil(() => opened.at(-1)!.query.received.length > 0, "the second message");
    assert.deepEqual(responses.map((item) => [item.id, item.success]), [["p1", true], ["new", true], ["p2", true]]);
    assert.deepEqual(opened.map(({ query }) => query.received.map((message) => (message.message as Json).content)), [["for the first chat"], ["for the new chat"]]);
  } finally {
    await adapter.stop();
    rmSync(dir, { recursive: true, force: true });
  }
});

test("claude auth_status errors do not copy CLI output", async () => {
  const dir = mkdtempSync(join(tmpdir(), "pitex-claude-auth-event-"));
  const binary = join(dir, "claude");
  writeFileSync(binary, "#!/bin/sh\nexit 0\n", { mode: 0o755 });
  const adapter = new ClaudeAdapter({
    query: ({ prompt }) => {
      const query = new ScriptedQuery();
      void drain(prompt);
      query.push({
        type: "auth_status",
        error: true,
        output: "sk-secret-output-value",
        configDirectory: "/tmp/hidden-home/.claude",
      });
      return query;
    },
    authStatus: async () => ({ stdout: '{"loggedIn":true}', code: 0 }),
  });
  const collected = collect();
  try {
    await adapter.start({
      cwd: dir,
      sessionDir: dir,
      env: { PATH: "", HOME: dir, CLAUDE_PATH: binary },
    });
    await adapter.handleCommand({ type: "get_state", id: "s" }, collected.host);
    await waitUntil(
      () => collected.events.some((event) => event.type === "extension_error"),
      "auth status error"
    );
    const failure = collected.events.find((event) => event.type === "extension_error");
    assert.equal(failure?.error, CLAUDE_SIGNED_OUT);
    const blob = JSON.stringify(collected.events);
    assert.equal(blob.includes("sk-secret-output-value"), false);
    assert.equal(blob.includes("hidden-home"), false);
  } finally {
    await adapter.stop();
    rmSync(dir, { recursive: true, force: true });
  }
});

test("a catalog probe does not persist a claude session", async () => {
  const dir = mkdtempSync(join(tmpdir(), "pitex-claude-probe-"));
  const binary = join(dir, "claude");
  writeFileSync(binary, "#!/bin/sh\nexit 0\n", { mode: 0o755 });
  const opened: Opened[] = [];
  const adapter = new ClaudeAdapter({
    query: scriptedQuery(opened, "script"),
    authStatus: async () => ({ stdout: '{"loggedIn":true}', code: 0 }),
  });
  try {
    await adapter.start({
      cwd: dir,
      sessionDir: dir,
      env: { PATH: "", HOME: dir, CLAUDE_PATH: binary, PITEX_CATALOG_PROBE: "1" },
    });
    const probe = opened[0].options;
    assert.equal(probe.persistSession, false);
    assert.equal(probe.cwd, dir);
    // Listing models must not load settings, spawn MCP servers, or read any CLAUDE.md.
    assert.deepEqual(probe.settingSources, []);
    assert.equal(probe.strictMcpConfig, true);
    assert.deepEqual(probe.mcpServers, {});
    assert.equal("plugins" in probe, false);
    assert.equal("additionalDirectories" in probe, false);
    assert.equal("managedSettings" in probe, false);
    assert.equal(Object.hasOwn(probe.env, "CLAUDE_CODE_ADDITIONAL_DIRECTORIES_CLAUDE_MD"), false);
  } finally {
    await adapter.stop();
    rmSync(dir, { recursive: true, force: true });
  }
});

test("a Claude Code older than 2.1.118 runs isolated and says to update it", async () => {
  for (const reported of ["2.1.117 (Claude Code)", "not a version", null]) {
    const dir = mkdtempSync(join(tmpdir(), "pitex-claude-old-"));
    const binary = join(dir, "claude");
    writeFileSync(binary, "#!/bin/sh\nexit 0\n", { mode: 0o755 });
    const opened: Opened[] = [];
    const adapter = new ClaudeAdapter({
      query: scriptedQuery(opened, "script"),
      authStatus: async () => ({ stdout: '{"loggedIn":true}', code: 0 }),
      version: async () => reported,
    });
    const collected = collect();
    try {
      await adapter.start({ cwd: dir, sessionDir: dir, env: { PATH: "", HOME: dir, CLAUDE_PATH: binary } });
      assert.equal(adapter.unavailableReason, null, "the chat still works");
      const options = opened[0].options;
      // --managed-settings is unknown before 2.1.118: without it user allow rules could pass canUseTool.
      assert.deepEqual(options.settingSources, []);
      assert.equal(options.strictMcpConfig, true);
      assert.deepEqual(options.mcpServers, {});
      assert.equal("managedSettings" in options, false);
      assert.equal("plugins" in options, false);
      assert.equal("additionalDirectories" in options, false);
      await adapter.handleCommand({ type: "get_state", id: "s" }, collected.host);
      await adapter.handleCommand({ type: "get_state", id: "s2" }, collected.host);
      const notices = collected.events.filter((event) => event.type === "extension_ui_request" && event.method === "notify");
      assert.equal(notices.length, 1, `${reported}: one notice`);
      assert.match(String(notices[0].message), /older than 2\.1\.118[\s\S]*update Claude Code/);
    } finally {
      await adapter.stop();
      rmSync(dir, { recursive: true, force: true });
    }
  }
});

test("parent folders' CLAUDE.md and CLAUDE.local.md load the way Claude Code loads them", async () => {
  const root = mkdtempSync(join(tmpdir(), "pitex-claude-memory-"));
  const home = join(root, "home");
  const parent = join(home, "papers");
  const project = join(parent, "thesis");
  mkdirSync(join(home, ".claude"), { recursive: true });
  mkdirSync(join(parent, ".claude"), { recursive: true });
  mkdirSync(join(project, "notes"), { recursive: true });
  writeFileSync(join(home, "CLAUDE.md"), "HOMEWORD");
  writeFileSync(join(home, ".claude", "CLAUDE.md"), "USERWORD");
  writeFileSync(join(parent, ".claude", "CLAUDE.md"), "PARDOT");
  // A repo's memory file must not pull files from outside its folder into the prompt.
  writeFileSync(join(home, "secret.txt"), "SECRETWORD");
  symlinkSync(join(home, "secret.txt"), join(parent, "linked.md"));
  writeFileSync(join(parent, "CLAUDE.local.md"), "PARLOCAL @~/secret.txt @../secret.txt @linked.md @/etc/hostname @pipe @/dev/zero");
  // A FIFO with no writer would block a plain read forever.
  if (process.platform !== "win32") spawnSync("mkfifo", [join(parent, "pipe")]);
  writeFileSync(join(project, "CLAUDE.md"), "ROOTWORD");
  writeFileSync(join(project, "CLAUDE.local.md"), "PROJLOCAL see @notes/style.md and `@notes/ignored.md`\n```\n@notes/fenced.md\n```\n");
  writeFileSync(join(project, "notes", "style.md"), "IMPORTWORD @../CLAUDE.local.md");
  writeFileSync(join(project, "notes", "ignored.md"), "SPANWORD");
  writeFileSync(join(project, "notes", "fenced.md"), "FENCEWORD");
  const binary = join(root, "claude");
  writeFileSync(binary, "#!/bin/sh\nexit 0\n", { mode: 0o755 });
  const opened: Opened[] = [];
  const adapter = new ClaudeAdapter({
    query: scriptedQuery(opened, "script"),
    authStatus: async () => ({ stdout: '{"loggedIn":true}', code: 0 }),
    version: async () => "2.1.332 (Claude Code)",
  });
  try {
    await adapter.start({ cwd: project, sessionDir: root, developerInstructions: "Be brief", env: { PATH: "", HOME: home, CLAUDE_PATH: binary } });
    const append = String(opened[0].options.systemPrompt.append);
    assert.ok(append.startsWith("Be brief\n\n"), append);
    const order = ["HOMEWORD", "PARDOT", "PARLOCAL", "PROJLOCAL", "IMPORTWORD"].map((word) => append.indexOf(word));
    assert.ok(order.every((at, i) => at >= 0 && (i === 0 || at > order[i - 1])), `farthest first, imports after: ${append}`);
    assert.match(append, new RegExp(`Contents of ${join(parent, "CLAUDE.local.md").replace(/[\\.]/g, "\\$&")} \\(user's private project instructions, not checked in\\)`));
    // Claude Code loads these itself: the user's own CLAUDE.md and the opened folder's CLAUDE.md.
    for (const word of ["USERWORD", "ROOTWORD", "SPANWORD", "FENCEWORD", "SECRETWORD"]) assert.equal(append.includes(word), false, word);
    for (const outside of ["/etc/hostname", "/dev/zero", "pipe", "secret.txt", "linked.md"]) assert.equal(append.includes(`Contents of ${outside.startsWith("/") ? outside : join(outside === "secret.txt" ? home : parent, outside)}`), false, `${outside} is not read`);
    assert.equal(append.split("PROJLOCAL").length, 2, "an import cycle reads each file once");
  } finally {
    await adapter.stop();
    rmSync(root, { recursive: true, force: true });
  }
});

test("claude fake query round trip approves, resumes, and starts a clean session", async () => {
  const dir = mkdtempSync(join(tmpdir(), "pitex-claude-round-"));
  const binary = join(dir, "claude");
  const marker = join(dir, "ran");
  writeFileSync(binary, `#!/bin/sh\nprintf ran > '${marker}'\n`, { mode: 0o755 });
  const opened: Opened[] = [];
  const adapter = new ClaudeAdapter({
    query: scriptedQuery(opened, "script"),
    authStatus: async (_binary, _cwd, env) => {
      assert.equal(env.PITEX_TEST, "1");
      assert.equal(env.ANTHROPIC_API_KEY, undefined);
      assert.equal(env.ANTHROPIC_AUTH_TOKEN, undefined);
      assert.equal(env.CLAUDE_CODE_OAUTH_TOKEN, undefined);
      assert.equal(env.ANTHROPIC_BASE_URL, undefined);
      return {
        stdout: '{"loggedIn":true,"authToken":"must-not-leak","configDirectory":"/tmp/hidden-home/.claude"}',
        code: 0,
      };
    },
    version: async () => "2.1.332 (Claude Code)",
  });
  const collected = collect();
  try {
    await adapter.start({
      cwd: dir,
      sessionDir: dir,
      developerInstructions: "Be brief",
      env: {
        PATH: "",
        HOME: dir,
        CLAUDE_PATH: binary,
        PITEX_TEST: "1",
        ANTHROPIC_API_KEY: "user-supplied",
        ANTHROPIC_AUTH_TOKEN: "user-supplied",
        CLAUDE_CODE_OAUTH_TOKEN: "user-supplied",
        ANTHROPIC_BASE_URL: "https://gateway.example/anthropic",
      },
    });
    assert.equal(adapter.unavailableReason, null);
    assert.equal(existsSync(marker), false);
    await waitUntil(() => opened[0]?.query.modesSet.includes("default") === true, "permission mode reset");
    const first = opened[0].options;
    assert.equal(first.permissionMode, "default");
    // User CLAUDE.md, MCP servers and skills load as in Claude Code; project settings do not.
    assert.deepEqual(first.settingSources, ["user"]);
    assert.deepEqual(first.managedSettings, { allowManagedPermissionRulesOnly: true, allowManagedHooksOnly: true });
    assert.equal(first.cwd, dir);
    assert.equal(first.pathToClaudeCodeExecutable, binary);
    assert.equal(first.resume, undefined);
    assert.equal("strictMcpConfig" in first, false);
    assert.equal("mcpServers" in first, false);
    // The project's CLAUDE.md comes in through Claude Code's own add-dir loader.
    assert.deepEqual(first.additionalDirectories, [dir]);
    assert.equal(first.env.CLAUDE_CODE_ADDITIONAL_DIRECTORIES_CLAUDE_MD, "1");
    // The bundled LaTeX skills load as a plugin with no MCP discovery.
    assert.equal(first.plugins?.length, 1);
    assert.equal(first.plugins?.[0].type, "local");
    assert.equal(first.plugins?.[0].skipMcpDiscovery, true);
    assert.ok(existsSync(join(first.plugins?.[0].path ?? "", "skills", "latex-compile", "SKILL.md")));
    assert.equal(first.persistSession, true);
    assert.equal(first.includePartialMessages, true);
    assert.equal(first.systemPrompt.preset, "claude_code");
    // Any CLAUDE.md in the temp folder's parents follows the developer instructions.
    assert.match(String(first.systemPrompt.append), /^Be brief(\n\nContents of [\s\S]*)?$/);
    assert.equal(first.env.PITEX_TEST, "1");
    assert.equal(first.env.HOME, dir);
    assert.equal(Object.hasOwn(first.env, "ANTHROPIC_API_KEY"), false);
    assert.equal(Object.hasOwn(first.env, "ANTHROPIC_AUTH_TOKEN"), false);
    assert.equal(Object.hasOwn(first.env, "CLAUDE_CODE_OAUTH_TOKEN"), false);
    assert.equal(Object.hasOwn(first.env, "ANTHROPIC_BASE_URL"), false);
    assert.equal("allowedTools" in first, false);
    assert.equal("skills" in first, false);

    await adapter.handleCommand({ type: "get_available_models", id: "models" }, collected.host);
    const models = (response(collected.responses, "get_available_models").data as { models: { id: string; provider: string }[] }).models;
    assert.ok(models.some((model) => model.id === "claude-sonnet-4-5" && model.provider === "claude"));
    await adapter.handleCommand({ type: "get_state", id: "state" }, collected.host);
    await adapter.handleCommand({ type: "get_available_thinking_levels", id: "levels" }, collected.host);
    const level = (response(collected.responses, "get_state").data as { thinkingLevel: string }).thinkingLevel;
    const levels = (response(collected.responses, "get_available_thinking_levels").data as { levels: string[] }).levels;
    assert.equal(level, "medium");
    assert.ok(levels.includes(level));
    assert.equal(new Set(levels).size, levels.length);

    await adapter.handleCommand({ type: "set_model", id: "model", modelId: "claude-opus-4-7" }, collected.host);
    assert.deepEqual(opened[0].query.modelsSet, ["claude-opus-4-7"]);
    await adapter.handleCommand({ type: "prompt", id: "p1", message: "Fix the intro" }, collected.host);
    assert.equal(response(collected.responses, "prompt").success, true);
    await waitUntil(() => collected.events.some((event) => event.type === "approval_request"), "approval");
    const approval = collected.events.find((event) => event.type === "approval_request");
    assert.equal(approval?.kind, "command");
    assert.equal(approval?.title, "Run command");
    assert.equal(approval?.detail, "latexmk main.tex");
    await adapter.handleCommand(
      { type: "approval_response", id: String(approval?.id), decision: "always_allow" },
      collected.host
    );
    await waitUntil(() => collected.events.some((event) => event.type === "agent_end"), "agent end");
    assert.deepEqual(messageDeltas(collected.events, "text_delta"), ["Hello"]);
    assert.deepEqual(messageDeltas(collected.events, "thinking_delta"), ["plan"]);
    assert.equal(collected.events.filter((event) => event.type === "approval_request").length, 1);
    assert.equal(collected.events.filter((event) => event.type === "tool_execution_start").length, 1);
    assert.equal(collected.events.filter((event) => event.type === "tool_execution_end").length, 1);
    const allowed = opened[0].query.permissions[0];
    const repeated = opened[0].query.permissions[1];
    assert.equal(allowed.behavior, "allow");
    assert.equal(allowed.decisionClassification, "user_permanent");
    assert.equal(allowed.updatedPermissions, undefined);
    assert.equal(repeated.behavior, "allow");
    assert.equal(repeated.decisionClassification, "user_permanent");
    assert.equal(repeated.updatedPermissions, undefined);
    await adapter.handleCommand({ type: "get_messages", id: "msgs" }, collected.host);
    const messages = (response(collected.responses, "get_messages").data as { messages: { role: string }[] }).messages;
    assert.deepEqual(messages.map((message) => message.role), ["user", "assistant", "toolResult"]);
    await adapter.handleCommand({ type: "get_session_stats", id: "stats" }, collected.host);
    const stats = response(collected.responses, "get_session_stats").data as { tokens: { total: number }; cost: number };
    assert.equal(stats.tokens.total, 7);
    assert.equal(stats.cost, 0.01);
    const index = readFileSync(join(dir, "codex-session-index.json"), "utf8");
    assert.match(index, /sess-1/);
    assert.equal(index.includes("must-not-leak"), false);

    const session = claudeSession(dir);
    await adapter.handleCommand({ type: "switch_session", id: "sw", sessionPath: session }, collected.host);
    assert.equal(response(collected.responses, "switch_session").success, true);
    assert.equal(opened[1].options.resume, "sess-1");
    assert.equal(opened[1].options.permissionMode, "default");
    assert.deepEqual(opened[1].options.settingSources, ["user"]);
    assert.deepEqual(opened[1].options.additionalDirectories, [dir]);
    assert.equal(opened[1].options.cwd, dir);
    assert.equal(opened[1].options.pathToClaudeCodeExecutable, binary);
    assert.equal(opened[1].options.model, "claude-opus-4-7");
    await adapter.handleCommand({ type: "prompt", id: "p2", message: "Again" }, collected.host);
    await waitUntil(
      () => collected.events.filter((event) => event.type === "approval_request").length >= 2,
      "second approval"
    );
    const again = collected.events.filter((event) => event.type === "approval_request")[1];
    await adapter.handleCommand({ type: "approval_response", id: String(again.id), decision: "deny" }, collected.host);
    await adapter.handleCommand({ type: "new_session", id: "new" }, collected.host);
    assert.equal(response(collected.responses, "new_session").success, true);
    assert.equal(opened[2].options.resume, undefined);
    assert.equal(opened[2].options.permissionMode, "default");
    assert.deepEqual(opened[2].options.settingSources, ["user"]);
    assert.equal(opened[2].options.cwd, dir);

    const blob = JSON.stringify({ events: collected.events, responses: collected.responses, permissions: opened.map((item) => item.query.permissions) });
    assert.equal(blob.includes("must-not-leak"), false);
    assert.equal(blob.includes("hidden-home"), false);
    assert.equal(blob.includes("configDirectory"), false);
  } finally {
    await adapter.stop();
    rmSync(dir, { recursive: true, force: true });
  }
});

test("a mutating Bash command and a file write wait for approval", async () => {
  const dir = mkdtempSync(join(tmpdir(), "pitex-claude-mutate-"));
  const binary = join(dir, "claude");
  writeFileSync(binary, "#!/bin/sh\nexit 0\n", { mode: 0o755 });
  const opened: Opened[] = [];
  const adapter = new ClaudeAdapter({
    query: scriptedQuery(opened, "mutate"),
    authStatus: async () => ({ stdout: '{"loggedIn":true}', code: 0 }),
  });
  const collected = collect();
  try {
    await adapter.start({
      cwd: dir,
      sessionDir: dir,
      env: { PATH: "", HOME: dir, CLAUDE_PATH: binary },
    });
    await adapter.handleCommand({ type: "prompt", id: "p", message: "touch pitex-ok" }, collected.host);
    await waitUntil(
      () => collected.events.some((event) => event.type === "approval_request" && event.id === "toolu_touch"),
      "touch approval"
    );
    assert.equal(opened[0].query.permissions.length, 0);
    const touch = collected.events.find((event) => event.id === "toolu_touch");
    assert.equal(touch?.kind, "command");
    assert.equal(touch?.title, "Run command");
    assert.equal(touch?.detail, "touch pitex-ok");
    await new Promise((resolve) => setTimeout(resolve, 40));
    assert.equal(opened[0].query.permissions.length, 0);
    assert.equal(collected.events.some((event) => event.type === "agent_end"), false);
    await adapter.handleCommand({ type: "approval_response", id: "toolu_touch", decision: "approve" }, collected.host);
    await waitUntil(
      () => collected.events.some((event) => event.type === "approval_request" && event.id === "toolu_write"),
      "write approval"
    );
    assert.equal(opened[0].query.permissions.length, 1);
    assert.equal(opened[0].query.permissions[0].behavior, "allow");
    const write = collected.events.find((event) => event.id === "toolu_write");
    assert.equal(write?.kind, "file");
    assert.equal(write?.title, "Edit files");
    assert.equal(write?.detail, "pitex-ok.txt");
    assert.equal(collected.events.some((event) => event.type === "agent_end"), false);
    await adapter.handleCommand({ type: "approval_response", id: "toolu_write", decision: "deny" }, collected.host);
    await waitUntil(() => collected.events.some((event) => event.type === "agent_end"), "turn end");
    assert.equal(opened[0].query.permissions[1].behavior, "deny");
    assert.equal(existsSync(join(dir, "pitex-ok.txt")), false);
  } finally {
    await adapter.stop();
    rmSync(dir, { recursive: true, force: true });
  }
});

interface ClaudeFakeMessage {
  type?: string;
  result?: string;
  request?: { subtype?: string; input?: { command?: string } };
}

function claudeFakeTurn(
  fake: string,
  prompt: string,
  drive?: (session: {
    messages: ClaudeFakeMessage[];
    send(value: unknown): void;
    waitFor(label: string, ready: (messages: ClaudeFakeMessage[]) => boolean): Promise<void>;
  }) => Promise<void>
): Promise<{ messages: ClaudeFakeMessage[] }> {
  const child = spawn(process.execPath, [fake], { stdio: ["pipe", "pipe", "pipe"] });
  const messages: ClaudeFakeMessage[] = [];
  let buffer = "";
  const session = {
    messages,
    send(value: unknown) {
      child.stdin.write(`${JSON.stringify(value)}\n`);
    },
    waitFor(label: string, ready: (rows: ClaudeFakeMessage[]) => boolean) {
      return new Promise<void>((resolve, reject) => {
        const timer = setTimeout(() => {
          clearInterval(interval);
          reject(new Error(`timed out waiting for ${label}: ${JSON.stringify(messages)}`));
        }, 2500);
        const interval = setInterval(() => {
          if (!ready(messages)) return;
          clearTimeout(timer);
          clearInterval(interval);
          resolve();
        }, 10);
      });
    },
  };
  child.stdout.on("data", (chunk: Buffer) => {
    buffer += chunk.toString("utf8");
    const lines = buffer.split("\n");
    buffer = lines.pop() ?? "";
    for (const line of lines) {
      if (!line.trim()) continue;
      messages.push(JSON.parse(line) as ClaudeFakeMessage);
    }
  });
  session.send({
    type: "user",
    message: { role: "user", content: [{ type: "text", text: prompt }] },
  });
  const done = new Promise<{ messages: ClaudeFakeMessage[] }>((resolve, reject) => {
    const timer = setTimeout(() => {
      child.kill();
      reject(new Error(`timed out: ${JSON.stringify(messages)}`));
    }, 3000);
    const finish = () => {
      clearTimeout(timer);
      child.kill();
      resolve({ messages });
    };
    if (!drive) {
      const interval = setInterval(() => {
        if (messages.some((message) => message.type === "result" || message.request?.subtype === "can_use_tool")) {
          clearInterval(interval);
          finish();
        }
      }, 10);
      return;
    }
    drive(session).then(() => {
      const interval = setInterval(() => {
        if (!messages.some((message) => message.type === "result")) return;
        clearInterval(interval);
        finish();
      }, 10);
    }, (error: Error) => {
      clearTimeout(timer);
      child.kill();
      reject(error);
    });
  });
  return done.finally(() => {
    child.kill();
  });
}

test("the Claude fake runs echo without asking and waits before touch", async () => {
  const fake = fileURLToPath(new URL("../../../../.cursor/skills/verify-pitex/helpers/fakes/claude.mjs", import.meta.url));
  const readonly = await claudeFakeTurn(fake, "READONLY echo pitex-ok");
  assert.equal(
    readonly.messages.some((message) => message.request?.subtype === "can_use_tool"),
    false
  );
  assert.equal(
    readonly.messages.some((message) => message.type === "result" && message.result === "pitex-ok"),
    true
  );

  const touch = await claudeFakeTurn(fake, "TOUCH pitex-ok", async (session) => {
    await session.waitFor(
      "touch permission",
      (messages) =>
        messages.some((message) => message.request?.subtype === "can_use_tool" && message.request?.input?.command === "touch pitex-ok")
    );
    await new Promise((resolve) => setTimeout(resolve, 40));
    assert.equal(session.messages.some((message) => message.type === "result"), false);
    session.send({
      type: "control_response",
      response: { subtype: "success", request_id: "perm-touch", response: { behavior: "deny" } },
    });
  });
  assert.equal(touch.messages.some((message) => message.type === "result"), true);
});

test("abort interrupts the claude turn and denies the pending tool", async () => {
  const dir = mkdtempSync(join(tmpdir(), "pitex-claude-abort-"));
  const binary = join(dir, "claude");
  writeFileSync(binary, "#!/bin/sh\nexit 0\n", { mode: 0o755 });
  const opened: Opened[] = [];
  const adapter = new ClaudeAdapter({
    query: scriptedQuery(opened, "hold"),
    authStatus: async () => ({ stdout: '{"loggedIn":true}', code: 0 }),
  });
  const collected = collect();
  try {
    await adapter.start({
      cwd: dir,
      sessionDir: dir,
      env: { PATH: "", HOME: dir, CLAUDE_PATH: binary },
    });
    await adapter.handleCommand({ type: "prompt", id: "p", message: "Stop this" }, collected.host);
    await waitUntil(() => collected.events.some((event) => event.type === "approval_request"), "approval");
    await adapter.handleCommand({ type: "abort", id: "stop" }, collected.host);
    await waitUntil(() => opened[0].query.permissions.length > 0, "denied tool");
    assert.equal(response(collected.responses, "abort").success, true);
    assert.equal(opened[0].query.interruptCount, 1);
    assert.equal(opened[0].query.permissions[0].behavior, "deny");
    assert.equal(opened[0].query.permissions[0].interrupt, true);
    assert.equal(opened[0].query.permissions[0].message, "The user denied this action.");
    assert.equal(collected.events.filter((event) => event.type === "approval_request").length, 1);
    assert.deepEqual(
      collected.events.find((event) => event.type === "approval_resolved"),
      { type: "approval_resolved", id: "toolu_abort", outcome: "cancelled" },
      "the bridge tells the host the card it settled"
    );
  } finally {
    await adapter.stop();
    rmSync(dir, { recursive: true, force: true });
  }
});

const QUESTION_INPUT = {
  questions: [
    {
      header: "Engine",
      question: "Which TeX engine should the build use?",
      options: [{ label: "pdfLaTeX", description: "Fast, classic" }, { label: "LuaLaTeX" }],
      multiSelect: false,
    },
    { header: "Parts", question: "Which parts need work?", options: ["Intro", "Method"], multiSelect: true },
  ],
};
const PLAN_TEXT = "## Plan\n1. Rewrite the intro\n2. Rebuild";

test("claude question, plan, and edit approvals carry their card data", () => {
  const question = claudeApprovalEvent("q", "AskUserQuestion", QUESTION_INPUT, {});
  assert.equal(question.kind, "question");
  assert.deepEqual(question.questions, [
    {
      id: "0",
      header: "Engine",
      question: "Which TeX engine should the build use?",
      options: [{ label: "pdfLaTeX", description: "Fast, classic" }, { label: "LuaLaTeX" }],
      multiSelect: false,
      allowOther: true,
    },
    {
      id: "1",
      header: "Parts",
      question: "Which parts need work?",
      options: [{ label: "Intro" }, { label: "Method" }],
      multiSelect: true,
      allowOther: true,
    },
  ]);
  assert.equal(question.detail, "Which TeX engine should the build use?\npdfLaTeX / LuaLaTeX");
  // Keyed by the full question text; multi-select joined; blanks and unknown ids dropped.
  assert.deepEqual(claudeAnswers(QUESTION_INPUT, { "0": " Xe ", "1": ["Intro", "Method", ""], "9": "x" }), {
    "Which TeX engine should the build use?": "Xe",
    "Which parts need work?": "Intro, Method",
  });
  assert.equal(claudeAnswers(QUESTION_INPUT, { "0": "  " }), null);

  const plan = claudeApprovalEvent("p", "ExitPlanMode", { plan: PLAN_TEXT }, {});
  assert.equal(plan.kind, "plan");
  assert.equal(plan.plan, PLAN_TEXT);
  assert.deepEqual(
    (plan.actions as { id: string; behavior: string }[]).map((action) => [action.id, action.behavior]),
    [["approve_plan", "allow"], ["approve_plan_accept_edits", "allow"], ["keep_planning", "deny"]]
  );

  const edit = claudeApprovalEvent("e", "Edit", { file_path: "intro.tex", old_string: "a\n", new_string: "b\n" }, {});
  assert.equal(edit.kind, "file");
  assert.equal(edit.detail, "intro.tex");
  assert.deepEqual(edit.toolDetail, { kind: "edit", path: "intro.tex", oldText: "a\n", newText: "b\n", diff: "\\ Replace once\n@@ -1,1 +1,1 @@\n-a\n+b" });
  const shell = claudeApprovalEvent("b", "Bash", { command: "touch x" }, {});
  assert.deepEqual(shell.toolDetail, { kind: "shell", command: "touch x" });
  assert.equal("actions" in shell, false, "tool approvals keep the host's three buttons");
});

test("the model picker keeps the listed model when Claude reports the model it resolved, also after a new chat", async () => {
  // Claude Code 2.1.332 lists aliases (default, opus, ...) but its init row names the resolved model.
  const dir = mkdtempSync(join(tmpdir(), "pitex-claude-picker-"));
  const binary = join(dir, "claude");
  writeFileSync(binary, "#!/bin/sh\nexit 0\n", { mode: 0o755 });
  const opened: Opened[] = [];
  const adapter = new ClaudeAdapter({
    query: ({ options }) => {
      const query = new ScriptedQuery();
      query.supportedModels = async () => [{ value: "default", displayName: "Default (recommended)", description: "", supportedEffortLevels: ["medium"] }];
      opened.push({ options, query });
      query.push({ type: "system", subtype: "init", session_id: `sess-${opened.length}`, model: "claude-fable-5-2", permissionMode: "default" });
      return query;
    },
    authStatus: async () => ({ stdout: '{"loggedIn":true}', code: 0 }),
  });
  const { host, responses } = collect();
  const model = () => (response(responses, "get_state").data as { model: { id: string } | null }).model?.id;
  try {
    await adapter.start({ cwd: dir, sessionDir: dir, env: { PATH: "", HOME: dir, CLAUDE_PATH: binary } });
    await new Promise((resolve) => setTimeout(resolve, 50));
    await adapter.handleCommand({ type: "get_state", id: "s1" }, host);
    assert.equal(model(), "default");
    await adapter.handleCommand({ type: "new_session", id: "n" }, host);
    await new Promise((resolve) => setTimeout(resolve, 50));
    await adapter.handleCommand({ type: "get_state", id: "s2" }, host);
    assert.equal(opened.length, 2);
    assert.equal(model(), "default");
  } finally {
    await adapter.stop();
    rmSync(dir, { recursive: true, force: true });
  }
});

test("claude answers a question, keeps planning with feedback, approves into accept edits, and resumes in that mode", async () => {
  const dir = mkdtempSync(join(tmpdir(), "pitex-claude-ask-"));
  const binary = join(dir, "claude");
  writeFileSync(binary, "#!/bin/sh\nexit 0\n", { mode: 0o755 });
  const opened: Opened[] = [];
  const adapter = new ClaudeAdapter({
    query: scriptedQuery(opened, "ask"),
    authStatus: async () => ({ stdout: '{"loggedIn":true}', code: 0 }),
  });
  const { host, events, responses } = collect();
  const requests = () => events.filter((event) => event.type === "approval_request");
  const modes = () => events.filter((event) => event.type === "mode_changed").map((event) => (event.mode as { id: string }).id);
  try {
    await adapter.start({ cwd: dir, sessionDir: dir, env: { PATH: "", HOME: dir, CLAUDE_PATH: binary } });
    await adapter.handleCommand({ type: "get_state", id: "s" }, host);
    assert.deepEqual((response(responses, "get_state").data as { mode: unknown }).mode, {
      id: "default",
      options: CLAUDE_MODES,
    });

    await adapter.handleCommand({ type: "set_mode", id: "bad", modeId: "bypassPermissions" }, host);
    assert.equal(response(responses, "set_mode").success, false);
    await adapter.handleCommand({ type: "set_mode", id: "plan", modeId: "plan" }, host);
    assert.equal(response(responses, "set_mode").success, true);
    assert.deepEqual(opened[0].query.modesSet.filter((mode) => mode !== "default"), ["plan"]);
    assert.deepEqual(modes(), ["plan"]);

    await adapter.handleCommand({ type: "prompt", id: "p1", message: "question" }, host);
    await waitUntil(() => requests().length === 1, "question card");
    await adapter.handleCommand(
      { type: "approval_response", id: "toolu_q", decision: "approve", answers: { "0": "LuaLaTeX", "1": ["Intro", "Method"] } },
      host
    );
    await waitUntil(() => opened[0].query.permissions.length === 1, "question answer");
    const answered = opened[0].query.permissions[0];
    assert.equal(answered.behavior, "allow");
    const updated = answered.updatedInput as { questions: unknown[]; answers: unknown };
    assert.deepEqual(updated.questions, QUESTION_INPUT.questions);
    assert.deepEqual(updated.answers, {
      "Which TeX engine should the build use?": "LuaLaTeX",
      "Which parts need work?": "Intro, Method",
    });

    await adapter.handleCommand({ type: "prompt", id: "p2", message: "plan1" }, host);
    await waitUntil(() => requests().length === 2, "plan card");
    assert.equal(requests()[1].plan, PLAN_TEXT);
    await adapter.handleCommand(
      { type: "approval_response", id: "toolu_plan1", decision: "deny", actionId: "keep_planning", message: "Also fix the abstract." },
      host
    );
    await waitUntil(() => opened[0].query.permissions.length === 2, "keep planning");
    const kept = opened[0].query.permissions[1];
    assert.equal(kept.behavior, "deny");
    assert.match(String(kept.message), /keep planning.*Also fix the abstract\./);
    assert.equal(kept.interrupt, undefined, "Claude keeps working on the plan");
    assert.deepEqual(modes(), ["plan"], "still planning");

    await adapter.handleCommand({ type: "prompt", id: "p3", message: "plan2" }, host);
    await waitUntil(() => requests().length === 3, "second plan card");
    await adapter.handleCommand(
      { type: "approval_response", id: "toolu_plan2", decision: "approve", actionId: "approve_plan_accept_edits" },
      host
    );
    await waitUntil(() => opened[0].query.permissions.length === 3, "plan approved");
    const approved = opened[0].query.permissions[2];
    assert.equal(approved.behavior, "allow");
    assert.deepEqual(approved.updatedPermissions, [{ type: "setMode", mode: "acceptEdits", destination: "session" }]);
    assert.equal(opened[0].query.modesSet.at(-1), "acceptEdits");
    assert.deepEqual(modes(), ["plan", "acceptEdits"]);

    // Claude may enter plan by itself; a bypass it reports is set back to the user's pick.
    await adapter.handleCommand({ type: "prompt", id: "p4", message: "status" }, host);
    await waitUntil(() => opened[0].query.permissions.length === 4, "status turn");
    await waitUntil(() => opened[0].query.modesSet.at(-1) === "plan", "bypass set back");
    assert.deepEqual(modes(), ["plan", "acceptEdits", "plan"]);
    const shellHook = opened[0].options.hooks.PreToolUse[0];
    assert.equal(shellHook.matcher, "Bash|PowerShell|Monitor");
    assert.deepEqual(await shellHook.hooks[0](), {}, "plan and default keep Claude's own shell rules");
    await adapter.handleCommand({ type: "set_mode", id: "edits", modeId: "acceptEdits" }, host);
    assert.equal(
      ((await shellHook.hooks[0]()).hookSpecificOutput as Json).permissionDecision,
      "ask",
      "accept edits still asks before a shell command"
    );

    const session = claudeSession(dir);
    assert.match(readFileSync(join(dir, "codex-session-index.json"), "utf8"), /"mode": "acceptEdits"/);
    await adapter.handleCommand({ type: "new_session", id: "new" }, host);
    assert.equal(opened[1].options.permissionMode, "default", "a new chat never inherits accept edits");
    assert.equal(modes().at(-1), "default");
    await adapter.handleCommand({ type: "switch_session", id: "sw", sessionPath: session }, host);
    assert.equal(opened[2].options.resume, "sess-1");
    assert.equal(opened[2].options.permissionMode, "acceptEdits", "the conversation's pick is applied on resume");
    assert.equal(modes().at(-1), "acceptEdits");
  } finally {
    await adapter.stop();
    rmSync(dir, { recursive: true, force: true });
  }
});

class ScriptedQuery implements ClaudeQueryHandle {
  permissions: Json[] = [];
  /** "record" mode: every user message the adapter pushed, in order. */
  received: Json[] = [];
  commandCalls = 0;
  modelsSet: string[] = [];
  modesSet: string[] = [];
  interruptCount = 0;
  private queue: unknown[] = [];
  private waiter: ((result: IteratorResult<unknown>) => void) | null = null;
  private ended = false;

  push(message: unknown): void {
    if (this.ended) return;
    if (this.waiter) {
      const waiter = this.waiter;
      this.waiter = null;
      waiter({ value: message, done: false });
      return;
    }
    this.queue.push(message);
  }

  next(): Promise<IteratorResult<unknown>> {
    const queued = this.queue.shift();
    if (queued !== undefined) return Promise.resolve({ value: queued, done: false });
    if (this.ended) return Promise.resolve({ value: undefined, done: true });
    return new Promise((resolve) => {
      this.waiter = resolve;
    });
  }

  [Symbol.asyncIterator](): AsyncIterator<unknown> {
    return this;
  }

  async interrupt(): Promise<void> {
    this.interruptCount += 1;
  }

  async setModel(model?: string): Promise<void> {
    if (model) this.modelsSet.push(model);
  }

  async setPermissionMode(mode: string): Promise<void> {
    this.modesSet.push(mode);
  }

  async supportedCommands() {
    this.commandCalls += 1;
    return [
      { name: "compact", description: "Clear history but keep a summary", argumentHint: "<optional instructions>" },
      { name: "context", description: "Show context usage", argumentHint: "" },
    ];
  }

  async supportedModels() {
    return [
      {
        value: "claude-sonnet-4-5",
        displayName: "Sonnet",
        description: "balanced",
        supportedEffortLevels: ["low", "medium", "high"],
      },
    ];
  }

  close(): void {
    if (this.ended) return;
    this.ended = true;
    const waiter = this.waiter;
    this.waiter = null;
    waiter?.({ value: undefined, done: true });
  }
}

interface Opened {
  options: ClaudeQueryOptions;
  query: ScriptedQuery;
}

function scriptedQuery(opened: Opened[], mode: "script" | "hold" | "mutate" | "ask" | "todos" | "record"): ClaudeQueryFn {
  return ({ prompt, options }) => {
    const query = new ScriptedQuery();
    opened.push({ options, query });
    query.push({
      type: "system",
      subtype: "init",
      session_id: "sess-1",
      model: "claude-sonnet-4-5",
      permissionMode: "acceptEdits",
    });
    void runTurns(prompt, options, query, mode);
    return query;
  };
}

async function runTurns(
  prompt: AsyncIterable<Json>,
  options: ClaudeQueryOptions,
  query: ScriptedQuery,
  mode: "script" | "hold" | "mutate" | "ask" | "todos" | "record"
): Promise<void> {
  try {
    for await (const message of prompt) {
      if (mode === "record") {
        // The turn stays open until the test pushes a result.
        query.received.push(message);
        continue;
      }
      if (mode === "ask") {
        const text = String((message.message as Json).content);
        const result =
          text === "question"
            ? await options.canUseTool("AskUserQuestion", QUESTION_INPUT, bareTool("toolu_q"))
            : text === "status"
              ? (query.push({ type: "system", subtype: "status", permissionMode: "plan" }),
                query.push({ type: "system", subtype: "status", permissionMode: "bypassPermissions" }),
                { behavior: "none" })
              : await options.canUseTool("ExitPlanMode", { plan: PLAN_TEXT }, bareTool(`toolu_${text}`));
        query.permissions.push(result);
        query.push({ type: "result", subtype: "success", result: "ok", session_id: "sess-1" });
        continue;
      }
      if (mode === "todos") {
        const todos = [
          { content: "Build the PDF", status: "completed", activeForm: "Building the PDF" },
          { content: "Fix the citation", status: "in_progress", activeForm: "Fixing the citation" },
        ];
        query.push({ type: "assistant", message: { role: "assistant", content: [{ type: "tool_use", id: "toolu_todo", name: "TodoWrite", input: { todos } }] } });
        query.push({ type: "user", message: { role: "user", content: [{ type: "tool_result", tool_use_id: "toolu_todo", content: "Todos updated" }] } });
        query.push({ type: "result", subtype: "success", result: "Done", session_id: "sess-1" });
        continue;
      }
      if (mode === "hold") {
        query.permissions.push(await options.canUseTool("Bash", { command: "latexmk main.tex" }, toolOptions("toolu_abort")));
        continue;
      }
      if (mode === "mutate") {
        const touch = await options.canUseTool(
          "Bash",
          { command: "touch pitex-ok", description: "Create a marker file" },
          toolOptions("toolu_touch", undefined, "Bash", "Create a marker file")
        );
        query.permissions.push(touch);
        if (touch.behavior !== "allow") {
          query.push({ type: "result", subtype: "success", result: "denied", session_id: "sess-1" });
          continue;
        }
        const written = await options.canUseTool(
          "Write",
          { file_path: "pitex-ok.txt", content: "pitex-ok\n" },
          toolOptions("toolu_write", undefined, "Write", "Write the marker")
        );
        query.permissions.push(written);
        query.push({
          type: "result",
          subtype: "success",
          result: written.behavior === "allow" ? "wrote" : "denied",
          session_id: "sess-1",
        });
        continue;
      }
      query.push(streamDelta(0, { type: "thinking_delta", thinking: "plan" }));
      query.push(streamDelta(1, { type: "text_delta", text: "Hello" }));
      const first = await options.canUseTool(
        "Bash",
        { command: "latexmk main.tex" },
        toolOptions("toolu_1", LOCAL_SUGGESTION)
      );
      query.permissions.push(first);
      if (first.behavior === "deny") continue;
      query.permissions.push(
        await options.canUseTool("Bash", { command: "latexmk main.tex" }, toolOptions("toolu_2"))
      );
      query.push({
        type: "assistant",
        message: {
          role: "assistant",
          content: [
            { type: "thinking", thinking: "plan" },
            { type: "text", text: "Hello" },
            { type: "tool_use", id: "toolu_1", name: "Bash", input: { command: "latexmk main.tex" } },
          ],
        },
      });
      query.push({
        type: "user",
        message: {
          role: "user",
          content: [{ type: "tool_result", tool_use_id: "toolu_1", content: "ok" }],
        },
      });
      query.push({
        type: "result",
        subtype: "success",
        result: "Hello",
        session_id: "sess-1",
        usage: { input_tokens: 3, output_tokens: 4 },
        total_cost_usd: 0.01,
      });
    }
  } catch {
    // Closing the prompt iterator ends the turn driver.
  }
}

async function drain(prompt: AsyncIterable<unknown>): Promise<void> {
  try {
    for await (const _message of prompt) {
      // Tests that never prompt still have to release the iterator on stop.
    }
  } catch {
    // Closing the prompt iterator ends the drain.
  }
}

function streamDelta(index: number, delta: Json): Json {
  return { type: "stream_event", event: { type: "content_block_delta", index, delta } };
}

function bareTool(id: string): CanUseToolOptions {
  return { signal: new AbortController().signal, toolUseID: id };
}

function toolOptions(
  id: string,
  suggestions?: unknown,
  displayName = "Bash",
  description = "Compile the document"
): CanUseToolOptions {
  return {
    signal: new AbortController().signal,
    toolUseID: id,
    suggestions,
    displayName,
    description,
  };
}

function messageDeltas(events: Record<string, unknown>[], kind: string): string[] {
  return events.flatMap((event) => {
    if (event.type !== "message_update") return [];
    const inner = event.assistantMessageEvent as { type?: string; delta?: string } | undefined;
    if (!inner || inner.type !== kind || typeof inner.delta !== "string") return [];
    return [inner.delta];
  });
}

function claudeSession(dir: string): string {
  const name = readdirSync(dir).find((entry) => entry.startsWith("claude-") && entry.endsWith(".jsonl"));
  if (!name) throw new Error(`no Claude session in ${readdirSync(dir).join(", ")}`);
  return join(dir, name);
}

function collect(): { host: AdapterHost; events: Record<string, unknown>[]; responses: Record<string, unknown>[] } {
  const events: Record<string, unknown>[] = [];
  const responses: Record<string, unknown>[] = [];
  return {
    events,
    responses,
    host: {
      emit(event) {
        events.push(event);
      },
      respond(command, success, data, error, id) {
        responses.push({ command, success, data, error, id });
      },
    },
  };
}

function response(responses: Record<string, unknown>[], command: string): Record<string, unknown> {
  const found = [...responses].reverse().find((item) => item.command === command);
  if (!found) throw new Error(`no ${command} response in ${responses.map((item) => item.command).join(", ")}`);
  return found;
}

async function waitUntil(predicate: () => boolean, label: string): Promise<void> {
  const deadline = Date.now() + 3000;
  while (Date.now() < deadline) {
    if (predicate()) return;
    await new Promise((resolve) => setTimeout(resolve, 10));
  }
  throw new Error(`timed out waiting for ${label}`);
}

test("R13M-14: EOF after a partial reply fails the turn once and the next prompt reaches a new CLI", async () => {
  const dir = mkdtempSync(join(tmpdir(), "pitex-claude-eof-"));
  const binary = join(dir, "claude");
  writeFileSync(binary, "#!/bin/sh\nexit 0\n", { mode: 0o755 });
  const opened: Opened[] = [];
  const adapter = new ClaudeAdapter({
    query: scriptedQuery(opened, "record"),
    authStatus: async () => ({ stdout: '{"loggedIn":true}', code: 0 }),
  });
  const { host, events } = collect();
  const ends = () => events.filter((event) => event.type === "agent_end");
  try {
    await adapter.start({ cwd: dir, sessionDir: dir, env: { PATH: "", HOME: dir, CLAUDE_PATH: binary } });
    await adapter.handleCommand({ type: "prompt", id: "p1", message: "one" }, host);
    await waitUntil(() => opened[0].query.received.length === 1, "first prompt");
    opened[0].query.push({
      type: "stream_event",
      event: { type: "content_block_delta", index: 0, delta: { type: "text_delta", text: "partial" } },
    });
    opened[0].query.close();
    await waitUntil(() => ends().length > 0, "failed turn");
    assert.deepEqual(ends().map((event) => event.outcome), ["failed"]);
    await adapter.handleCommand({ type: "prompt", id: "p2", message: "two" }, host);
    await waitUntil(() => opened[1]?.query.received.length === 1, "second prompt");
    assert.equal(opened[1].options.resume, "sess-1");
    assert.equal((opened[1].query.received[0].message as Json).content, "two");
    opened[1].query.push({ type: "result", subtype: "success", result: "ok" });
    await waitUntil(() => ends().length > 1, "completed turn");
    assert.deepEqual(ends().map((event) => event.outcome), ["failed", "completed"]);
  } finally {
    await adapter.stop();
    rmSync(dir, { recursive: true, force: true });
  }
});

test("a Claude todo list survives switching away and resuming the chat", async () => {
  const dir = mkdtempSync(join(tmpdir(), "pitex-claude-todos-"));
  const binary = join(dir, "claude");
  writeFileSync(binary, "#!/bin/sh\nexit 0\n", { mode: 0o755 });
  const opened: Opened[] = [];
  const adapter = new ClaudeAdapter({
    query: scriptedQuery(opened, "todos"),
    authStatus: async () => ({ stdout: '{"loggedIn":true}', code: 0 }),
  });
  const collected = collect();
  const expected = [
    { text: "Build the PDF", status: "completed", activeForm: "Building the PDF" },
    { text: "Fix the citation", status: "in_progress", activeForm: "Fixing the citation" },
  ];
  try {
    await adapter.start({ cwd: dir, sessionDir: dir, env: { PATH: "", HOME: dir, CLAUDE_PATH: binary } });
    await adapter.handleCommand({ type: "prompt", id: "p", message: "Plan it" }, collected.host);
    await waitUntil(() => collected.events.some((event) => event.type === "agent_end"), "agent end");
    const update = collected.events.find((event) => event.type === "todo_update");
    assert.deepEqual(update?.items, expected);
    assert.equal(typeof update?.turnId, "string");
    assert.equal(collected.events.some((event) => String(event.type).startsWith("tool_execution")), false);

    const session = claudeSession(dir);
    await adapter.handleCommand({ type: "new_session", id: "new" }, collected.host);
    await adapter.handleCommand({ type: "get_messages", id: "empty" }, collected.host);
    assert.equal((response(collected.responses, "get_messages").data as Json).todos, undefined);

    await adapter.handleCommand({ type: "switch_session", id: "sw", sessionPath: session }, collected.host);
    await adapter.handleCommand({ type: "get_messages", id: "msgs" }, collected.host);
    const data = response(collected.responses, "get_messages").data as { messages: Json[]; todos: unknown };
    assert.deepEqual(data.todos, expected);
    assert.equal(JSON.stringify(data.messages).includes("TodoWrite"), false);
    assert.deepEqual(data.messages.map((message) => message.role), ["user", "assistant"]);
  } finally {
    await adapter.stop();
    rmSync(dir, { recursive: true, force: true });
  }
});

test("a setPermissionMode that fails after the query closed does not end the bridge", async () => {
  const dir = mkdtempSync(join(tmpdir(), "pitex-claude-modefail-"));
  const binary = join(dir, "claude");
  writeFileSync(binary, "#!/bin/sh\nexit 0\n", { mode: 0o755 });
  const opened: Opened[] = [];
  const base = scriptedQuery(opened, "todos");
  let attempts = 0;
  const adapter = new ClaudeAdapter({
    query: (args) => {
      const handle = base(args);
      opened.at(-1)!.query.setPermissionMode = async () => {
        attempts += 1;
        throw new Error("query closed");
      };
      return handle;
    },
    authStatus: async () => ({ stdout: '{"loggedIn":true}', code: 0 }),
  });
  const collected = collect();
  const unhandled: unknown[] = [];
  const onUnhandled = (reason: unknown) => unhandled.push(reason);
  process.on("unhandledRejection", onUnhandled);
  try {
    await adapter.start({ cwd: dir, sessionDir: dir, env: { PATH: "", HOME: dir, CLAUDE_PATH: binary } });
    await adapter.handleCommand({ type: "prompt", id: "p", message: "Plan it" }, collected.host);
    await waitUntil(() => attempts > 0, "the mode reset");
    await new Promise((resolve) => setTimeout(resolve, 50));
    assert.deepEqual(unhandled, []);
  } finally {
    process.off("unhandledRejection", onUnhandled);
    await adapter.stop();
    rmSync(dir, { recursive: true, force: true });
  }
});

test("a Claude chat whose index write was skipped is stored on the next message", async () => {
  const dir = mkdtempSync(join(tmpdir(), "pitex-claude-retry-"));
  const binary = join(dir, "claude");
  writeFileSync(binary, "#!/bin/sh\nexit 0\n", { mode: 0o755 });
  const index = join(dir, "codex-session-index.json");
  mkdirSync(index);
  const adapter = new ClaudeAdapter({
    query: scriptedQuery([], "todos"),
    authStatus: async () => ({ stdout: '{"loggedIn":true}', code: 0 }),
  });
  const collected = collect();
  const ends = () => collected.events.filter((event) => event.type === "agent_end").length;
  try {
    await adapter.start({ cwd: dir, sessionDir: dir, env: { PATH: "", HOME: dir, CLAUDE_PATH: binary } });
    await adapter.handleCommand({ type: "prompt", id: "p1", message: "Plan it" }, collected.host);
    await waitUntil(() => ends() === 1, "first turn");
    rmSync(index, { recursive: true });
    await adapter.handleCommand({ type: "prompt", id: "p2", message: "Plan it again" }, collected.host);
    await waitUntil(() => ends() === 2, "second turn");
    assert.equal(loadIndex(dir).sessions[basename(claudeSession(dir))]?.threadId, "sess-1");
  } finally {
    await adapter.stop();
    rmSync(dir, { recursive: true, force: true });
  }
});

/** A fake of the SDK's listSessions/getSessionMessages; `rows` and `saved` can change between calls. */
function fakeSessions(rows: Json[], saved: Record<string, Json[]>): ClaudeSessionApi & { listCalls: Json[] } {
  const listCalls: Json[] = [];
  return {
    listCalls,
    async listSessions(options) {
      listCalls.push(options as unknown as Json);
      return rows.slice(0, options.limit);
    },
    async getSessionMessages(sessionId) {
      return saved[sessionId] ?? [];
    },
  };
}

function sdkRow(id: string, minutesAgo: number, fields: Json = {}): Json {
  return { sessionId: id, summary: `summary ${id}`, lastModified: Date.parse("2026-11-20T12:00:00Z") - minutesAgo * 60_000, ...fields };
}

test("Claude Code sessions for the project are mirrored once, newest 500, with a title fallback", async () => {
  const dir = mkdtempSync(join(tmpdir(), "pitex-claude-import-"));
  const binary = join(dir, "claude");
  writeFileSync(binary, "#!/bin/sh\nexit 0\n", { mode: 0o755 });
  const sessionDir = join(dir, "sessions");
  const own = join(sessionDir, "claude-own.jsonl");
  writeSessionPrelude(own, "started in pitex", dir);
  rememberSession(sessionDir, own, "sess-own");
  const rows: Json[] = [
    sdkRow("sess-title", 1, { customTitle: "Fix the bibliography", firstPrompt: "hello" }),
    sdkRow("sess-prompt", 2, { firstPrompt: "Explain the intro" }),
    sdkRow("sess-summary", 3),
    sdkRow("sess-own", 4, { customTitle: "must not overwrite" }),
    ...Array.from({ length: 498 }, (_, i) => sdkRow(`sess-bulk-${i}`, 10 + i)),
    sdkRow("sess-oldest", 100_000),
  ];
  const sessions = fakeSessions(rows, {});
  const adapter = new ClaudeAdapter({
    query: scriptedQuery([], "script"),
    sessions: { ...sessions, listSessions: async () => rows }, // the SDK may ignore limit; the bridge caps
    authStatus: async () => ({ stdout: '{"loggedIn":true}', code: 0 }),
  });
  const collected = collect();
  try {
    await adapter.start({ cwd: dir, sessionDir, env: { PATH: "", HOME: dir, CLAUDE_PATH: binary } });
    const files = readdirSync(sessionDir).filter((name) => name.endsWith(".jsonl"));
    // 500 newest rows, one of them pitex's own chat, plus that chat's own file.
    assert.equal(files.length, 500);
    assert.equal(files.includes("claude-sess-oldest.jsonl"), false, "the cap keeps the newest 500");
    assert.equal(files.includes("claude-sess-own.jsonl"), false, "pitex's own chat is not mirrored again");
    assert.equal(readFileSync(own, "utf8").includes("must not overwrite"), false);
    const head = (id: string) => readFileSync(join(sessionDir, `claude-${id}.jsonl`), "utf8").split("\n");
    assert.match(head("sess-title")[1], /Fix the bibliography/);
    assert.match(head("sess-prompt")[1], /Explain the intro/);
    assert.match(head("sess-summary")[1], /summary sess-summary/);
    assert.equal(JSON.parse(head("sess-title")[0]).source, "claude");
    assert.equal(statSync(join(sessionDir, "claude-sess-title.jsonl")).mtime.toISOString(), "2026-11-20T11:59:00.000Z");

    // A rescan writes nothing; a session started in a terminal meanwhile appears on refresh_sessions.
    await adapter.handleCommand({ type: "refresh_sessions", id: "r1" }, collected.host);
    assert.deepEqual(response(collected.responses, "refresh_sessions").data, { imported: 0 });
    rows.unshift(sdkRow("sess-terminal", 0, { firstPrompt: "reply with ok" }));
    await adapter.handleCommand({ type: "refresh_sessions", id: "r2" }, collected.host);
    assert.deepEqual(response(collected.responses, "refresh_sessions").data, { imported: 1 });
    assert.match(head("sess-terminal")[1], /reply with ok/);
    const ids = Object.values(loadIndex(sessionDir).sessions).map((record) => record.threadId);
    assert.equal(new Set(ids).size, ids.length, "each Claude session is indexed once");
  } finally {
    await adapter.stop();
    rmSync(dir, { recursive: true, force: true });
  }
});

test("a catalog probe does not import Claude Code sessions", async () => {
  const dir = mkdtempSync(join(tmpdir(), "pitex-claude-import-probe-"));
  const binary = join(dir, "claude");
  writeFileSync(binary, "#!/bin/sh\nexit 0\n", { mode: 0o755 });
  const sessions = fakeSessions([sdkRow("sess-x", 1)], {});
  const adapter = new ClaudeAdapter({
    query: scriptedQuery([], "script"),
    sessions,
    authStatus: async () => ({ stdout: '{"loggedIn":true}', code: 0 }),
  });
  try {
    await adapter.start({ cwd: dir, sessionDir: dir, env: { PATH: "", HOME: dir, CLAUDE_PATH: binary, PITEX_CATALOG_PROBE: "1" } });
    assert.equal(sessions.listCalls.length, 0);
    assert.equal(readdirSync(dir).some((name) => name.endsWith(".jsonl")), false);
  } finally {
    await adapter.stop();
    rmSync(dir, { recursive: true, force: true });
  }
});

/** A Claude Code transcript as getSessionMessages returns it. */
const SAVED_TRANSCRIPT: Json[] = [
  { type: "user", is_meta: true, message: { role: "user", content: "Caveat: hidden" } },
  { type: "user", message: { role: "user", content: "Tidy main.tex" } },
  { type: "assistant", message: { role: "assistant", content: [{ type: "thinking", thinking: "Plan the edit" }] } },
  { type: "assistant", message: { role: "assistant", content: [{ type: "tool_use", id: "t-todo", name: "TodoWrite", input: { todos: [{ content: "Edit the title", status: "in_progress", activeForm: "Editing the title" }] } }] } },
  { type: "user", message: { role: "user", content: [{ type: "tool_result", tool_use_id: "t-todo", content: "Todos updated" }] } },
  { type: "assistant", message: { role: "assistant", content: [{ type: "tool_use", id: "t-edit", name: "Edit", input: { file_path: "/p/main.tex", old_string: "Title", new_string: "A Better Title" } }] } },
  { type: "user", message: { role: "user", content: [{ type: "tool_result", tool_use_id: "t-edit", content: "Edited" }] } },
  { type: "assistant", message: { role: "assistant", content: [{ type: "tool_use", id: "t-bash", name: "Bash", input: { command: "latexmk -pdf main.tex" } }] } },
  { type: "user", message: { role: "user", content: [{ type: "tool_result", tool_use_id: "t-bash", is_error: true, content: "Exit code 12\nerror" }] } },
  { type: "assistant", message: { role: "assistant", content: [{ type: "text", text: "Done." }] } },
  { type: "user", message: { role: "user", content: [{ type: "text", text: "[Request interrupted by user]" }] } },
  { type: "user", message: { role: "user", content: "Now build it" } },
  { type: "assistant", message: { role: "assistant", content: [{ type: "tool_use", id: "t-open", name: "Read", input: { file_path: "/p/a.tex" } }] } },
];

test("a resumed Claude Code session replays typed cards, thinking and the todo list from the SDK", async () => {
  const dir = mkdtempSync(join(tmpdir(), "pitex-claude-replay-"));
  const binary = join(dir, "claude");
  writeFileSync(binary, "#!/bin/sh\nexit 0\n", { mode: 0o755 });
  const opened: Opened[] = [];
  const adapter = new ClaudeAdapter({
    query: scriptedQuery(opened, "script"),
    sessions: fakeSessions([sdkRow("sess-old", 5, { firstPrompt: "Tidy main.tex" })], { "sess-old": SAVED_TRANSCRIPT }),
    authStatus: async () => ({ stdout: '{"loggedIn":true}', code: 0 }),
  });
  const collected = collect();
  try {
    await adapter.start({ cwd: dir, sessionDir: dir, env: { PATH: "", HOME: dir, CLAUDE_PATH: binary } });
    const mirror = join(dir, "claude-sess-old.jsonl");
    await adapter.handleCommand({ type: "switch_session", id: "sw", sessionPath: mirror }, collected.host);
    assert.equal(response(collected.responses, "switch_session").success, true);
    assert.equal(opened.at(-1)?.options.resume, "sess-old", "the imported session resumes by its Claude id");
    await adapter.handleCommand({ type: "get_messages", id: "m" }, collected.host);
    const data = response(collected.responses, "get_messages").data as { messages: Json[]; todos: unknown };
    const roles = data.messages.map((message) => message.role);
    // The live shape: each tool result closes the assistant blocks before it.
    assert.deepEqual(roles, ["user", "assistant", "assistant", "toolResult", "assistant", "toolResult", "assistant", "user", "assistant", "toolResult"]);
    assert.equal(JSON.stringify(data.messages).includes("TodoWrite"), false, "todo rows stay hidden");
    assert.equal(JSON.stringify(data.messages).includes("Caveat"), false);
    assert.equal(JSON.stringify(data.messages).includes("Request interrupted"), false);
    assert.deepEqual((data.messages[1].content as Json[])[0], { type: "thinking", thinking: "Plan the edit" });
    const results = data.messages.filter((message) => message.role === "toolResult");
    const edit = results[0].detail as Json;
    assert.equal(edit.kind, "edit");
    assert.match(String(edit.diff), /\+A Better Title/);
    assert.equal(results[0].status, "completed");
    assert.deepEqual(results[1].detail, { kind: "shell", command: "latexmk -pdf main.tex", exitCode: 12 });
    assert.equal(results[1].status, "failed");
    assert.equal(results[2].status, "canceled", "a call with no saved result ends canceled");
    assert.deepEqual(data.todos, [{ text: "Edit the title", status: "in_progress", activeForm: "Editing the title" }]);

    // A follow-up continues that session and lands in the same mirror file.
    await adapter.handleCommand({ type: "prompt", id: "p", message: "One more thing" }, collected.host);
    assert.match(readFileSync(mirror, "utf8"), /One more thing/);
  } finally {
    await adapter.stop();
    rmSync(dir, { recursive: true, force: true });
  }
});

test("R11M-02: a Claude prompt sent while a History chat opens goes to that chat", async () => {
  const dir = mkdtempSync(join(tmpdir(), "pitex-claude-opening-"));
  const binary = join(dir, "claude");
  writeFileSync(binary, "#!/bin/sh\nexit 0\n", { mode: 0o755 });
  const opened: Opened[] = [];
  const sessions = fakeSessions([sdkRow("sess-old", 5, { firstPrompt: "Tidy main.tex" })], { "sess-old": SAVED_TRANSCRIPT });
  const saved = sessions.getSessionMessages.bind(sessions);
  let read: (() => void) | undefined;
  sessions.getSessionMessages = async (...args) => {
    await new Promise<void>((resolve) => (read = resolve));
    return saved(...args);
  };
  const adapter = new ClaudeAdapter({
    query: scriptedQuery(opened, "record"),
    sessions,
    authStatus: async () => ({ stdout: '{"loggedIn":true}', code: 0 }),
  });
  const collected = collect();
  try {
    await adapter.start({ cwd: dir, sessionDir: dir, env: { PATH: "", HOME: dir, CLAUDE_PATH: binary } });
    const mirror = join(dir, "claude-sess-old.jsonl");
    const switching = adapter.handleCommand({ type: "switch_session", id: "sw", sessionPath: mirror }, collected.host);
    const prompting = adapter.handleCommand({ type: "prompt", id: "p", message: "For the old chat" }, collected.host);
    await waitUntil(() => read !== undefined, "the saved transcript is being read");
    // A late message of the CLI being left must not claim the opened file.
    opened[0].query.push({ type: "system", subtype: "status", session_id: "sess-1" });
    await new Promise((resolve) => setTimeout(resolve, 20));
    assert.equal(threadIdFor(dir, mirror), "sess-old");
    read?.();
    await Promise.all([switching, prompting]);
    assert.deepEqual(collected.responses.map((item) => [item.id, item.success]), [["sw", true], ["p", true]]);
    await waitUntil(() => opened.at(-1)?.query.received.length === 1, "prompt received");
    assert.equal(opened.length, 2);
    assert.equal(opened[1].options.resume, "sess-old");
    assert.equal(opened[0].query.received.length, 0, "the chat before it got nothing");
  } finally {
    await adapter.stop();
    rmSync(dir, { recursive: true, force: true });
  }
});

test("with nothing saved by Claude Code the mirror file is replayed", async () => {
  const dir = mkdtempSync(join(tmpdir(), "pitex-claude-replay-mirror-"));
  const binary = join(dir, "claude");
  writeFileSync(binary, "#!/bin/sh\nexit 0\n", { mode: 0o755 });
  const mirror = join(dir, "claude-mine.jsonl");
  writeSessionPrelude(mirror, "kept by pitex", dir);
  rememberSession(dir, mirror, "sess-gone");
  const adapter = new ClaudeAdapter({
    query: scriptedQuery([], "script"),
    sessions: fakeSessions([], {}),
    authStatus: async () => ({ stdout: '{"loggedIn":true}', code: 0 }),
  });
  const collected = collect();
  try {
    await adapter.start({ cwd: dir, sessionDir: dir, env: { PATH: "", HOME: dir, CLAUDE_PATH: binary } });
    await adapter.handleCommand({ type: "switch_session", id: "sw", sessionPath: mirror }, collected.host);
    await adapter.handleCommand({ type: "get_messages", id: "m" }, collected.host);
    const data = response(collected.responses, "get_messages").data as { messages: Json[] };
    assert.match(JSON.stringify(data.messages), /kept by pitex/);
  } finally {
    await adapter.stop();
    rmSync(dir, { recursive: true, force: true });
  }
});

test("the claude-map replay matches the live transcript shape for a whole turn", () => {
  const state = replayClaudeMessages(SAVED_TRANSCRIPT.slice(0, 10));
  assert.deepEqual(
    state.transcript.map((message) => message.role),
    ["user", "assistant", "toolResult", "assistant", "toolResult", "assistant", "toolResult", "assistant"]
  );
  assert.equal(state.turnOpen, false);
  assert.deepEqual(
    claudeSessionRows([sdkRow("b", 5), sdkRow("a", 1, { customTitle: "T" }), { sessionId: "x" }], "/p", 1),
    [{ sessionId: "a", cwd: "/p", title: "T", updatedAt: "2026-11-20T11:59:00.000Z" }]
  );
});

test("claude images become base64 blocks ahead of the text, so a /command stays last", () => {
  assert.equal(claudeUserContent("hi", []), "hi");
  assert.deepEqual(claudeUserContent("/compact keep it short", [{ mimeType: "image/png", data: "AAAA" }]), [
    { type: "image", source: { type: "base64", media_type: "image/png", data: "AAAA" } },
    { type: "text", text: "/compact keep it short" },
  ]);
});

test("claude supportedCommands map to get_commands rows with argument hints", () => {
  assert.deepEqual(
    claudeCommands([
      { name: "/compact", description: "Summarize", argumentHint: "<instructions>" },
      { name: "cost" },
      { name: "" },
      { name: "model", description: "Set the AI model" },
      { name: "__remote-workflow", description: "Internal" },
      { name: "agents", description: "(removed) Use /list-agents" },
    ] as never),
    [
      { name: "compact", description: "Summarize", argumentHint: "<instructions>", source: "claude" },
      { name: "cost", source: "claude" },
    ]
  );
});

test("image caps: at most 8 images of 5 MB each, PNG/JPEG/GIF/WebP only", () => {
  const png = { mimeType: "image/png", data: "AAAA" };
  assert.deepEqual(promptImages({ type: "prompt", images: [{ ...png, type: "image" }] }), [png]);
  assert.throws(() => promptImages({ type: "prompt", images: Array(9).fill(png) }), /at most 8 images/);
  const big = "A".repeat(Math.ceil(((5 * 1024 * 1024 + 1) * 4) / 3) + 4);
  assert.throws(() => promptImages({ type: "prompt", images: [{ mimeType: "image/png", data: big }] }), /5 MB or smaller/);
  assert.throws(() => promptImages({ type: "prompt", images: [{ mimeType: "image/tiff", data: "AAAA" }] }), /PNG, JPEG/);
});

test("claude reports no steer, a stray steer is pushed at once, images ride as blocks, commands are cached", async () => {
  const dir = mkdtempSync(join(tmpdir(), "pitex-claude-composer-"));
  const binary = join(dir, "claude");
  writeFileSync(binary, "#!/bin/sh\nexit 0\n", { mode: 0o755 });
  const opened: Opened[] = [];
  const adapter = new ClaudeAdapter({
    query: scriptedQuery(opened, "record"),
    authStatus: async () => ({ stdout: '{"loggedIn":true}', code: 0 }),
  });
  const collected = collect();
  try {
    await adapter.start({ cwd: dir, sessionDir: dir, env: { PATH: "", HOME: dir, CLAUDE_PATH: binary } });
    await adapter.handleCommand({ type: "get_state", id: "state" }, collected.host);
    assert.deepEqual((response(collected.responses, "get_state").data as Json).capabilities, { steer: false, images: true, fork: true, rewind: { conversation: true, files: true } });

    const query = opened[0].query;
    const image = { type: "image", mimeType: "image/png", data: "iVBORw0KGgo=" };
    await adapter.handleCommand({ type: "prompt", id: "p1", message: "What colour?", images: [image] }, collected.host);
    await waitUntil(() => query.received.length === 1, "first prompt");
    assert.deepEqual((query.received[0].message as Json).content, [
      { type: "image", source: { type: "base64", media_type: "image/png", data: "iVBORw0KGgo=" } },
      { type: "text", text: "What colour?" },
    ]);
    // Hosts never steer Claude (it runs a pushed message as its own turn), but pi's steer stays accepted.
    await adapter.handleCommand({ type: "steer", id: "s1", message: "Answer in one word" }, collected.host);
    await waitUntil(() => query.received.length === 2, "steer");
    assert.equal((query.received[1].message as Json).content, "Answer in one word");
    assert.equal(collected.events.some((event) => event.type === "agent_end"), false);

    await adapter.handleCommand(
      { type: "prompt", id: "big", message: "x", images: Array(9).fill(image) },
      collected.host
    );
    const refused = collected.responses.find((item) => item.id === "big");
    assert.equal(refused?.success, false);
    assert.match(String(refused?.error), /at most 8 images/);
    assert.equal(query.received.length, 2, "a refused prompt sends nothing");

    await adapter.handleCommand({ type: "get_commands", id: "c1" }, collected.host);
    await adapter.handleCommand({ type: "get_commands", id: "c2" }, collected.host);
    const rows = (response(collected.responses, "get_commands").data as { commands: Json[] }).commands;
    assert.deepEqual(rows[0], {
      name: "compact",
      description: "Clear history but keep a summary",
      argumentHint: "<optional instructions>",
      source: "claude",
    });
    assert.equal(query.commandCalls, 1, "the second listing comes from the cache");
  } finally {
    await adapter.stop();
    rmSync(dir, { recursive: true, force: true });
  }
});

test("claude rejects failed model and thinking changes and keeps the last accepted state", async () => {
  const dir = mkdtempSync(join(tmpdir(), "pitex-claude-config-reject-"));
  const binary = join(dir, "claude");
  writeFileSync(binary, "#!/bin/sh\nexit 0\n", { mode: 0o755 });
  const opened: Opened[] = [];
  const baseQuery = scriptedQuery(opened, "record");
  const adapter = new ClaudeAdapter({
    query: (args) => {
      const handle = baseQuery(args);
      handle.setModel = async (model?: string) => {
        if (model === "rejected-model") throw new Error("model not available");
      };
      handle.applyFlagSettings = async (settings: { effortLevel?: string }) => {
        if (settings.effortLevel === "high") throw new Error("effort not supported");
      };
      return handle;
    },
    authStatus: async () => ({ stdout: '{"loggedIn":true}', code: 0 }),
  });
  const collected = collect();
  const byId = (id: string) => collected.responses.find((item) => item.id === id);
  try {
    await adapter.start({ cwd: dir, sessionDir: dir, env: { PATH: "", HOME: dir, CLAUDE_PATH: binary } });

    await adapter.handleCommand({ type: "set_model", id: "m-bad-1", modelId: "rejected-model" }, collected.host);
    assert.equal(byId("m-bad-1")?.success, false);
    assert.match(String(byId("m-bad-1")?.error), /model not available/);

    await adapter.handleCommand({ type: "set_thinking_level", id: "e-bad-1", level: "high" }, collected.host);
    assert.equal(byId("e-bad-1")?.success, false);
    assert.match(String(byId("e-bad-1")?.error), /effort not supported/);

    await adapter.handleCommand({ type: "get_state", id: "st-1" }, collected.host);
    const st1 = byId("st-1")?.data as { model: { id: string } | null; thinkingLevel: string };
    assert.equal(st1.model?.id, "claude-sonnet-4-5");
    assert.equal(st1.thinkingLevel, "medium");

    await adapter.handleCommand({ type: "set_model", id: "m-ok", modelId: "claude-opus-4-7" }, collected.host);
    assert.equal(byId("m-ok")?.success, true);
    await adapter.handleCommand({ type: "set_thinking_level", id: "e-ok", level: "low" }, collected.host);
    assert.equal(byId("e-ok")?.success, true);

    await adapter.handleCommand({ type: "set_model", id: "m-bad-2", modelId: "rejected-model" }, collected.host);
    assert.equal(byId("m-bad-2")?.success, false);
    await adapter.handleCommand({ type: "set_thinking_level", id: "e-bad-2", level: "high" }, collected.host);
    assert.equal(byId("e-bad-2")?.success, false);

    await adapter.handleCommand({ type: "get_state", id: "st-2" }, collected.host);
    const st2 = byId("st-2")?.data as { model: { id: string } | null; thinkingLevel: string };
    assert.equal(st2.model?.id, "claude-opus-4-7");
    assert.equal(st2.thinkingLevel, "low");

    await adapter.handleCommand({ type: "new_session", id: "fresh" }, collected.host);
    assert.equal(byId("fresh")?.success, true);
    assert.equal(opened[1].options.model, "claude-opus-4-7");
    assert.equal(opened[1].options.effort, "low");
  } finally {
    await adapter.stop();
    rmSync(dir, { recursive: true, force: true });
  }
});

test("new_session during a running Claude turn emits canceled agent_end", async () => {
  const dir = mkdtempSync(join(tmpdir(), "pitex-claude-newsession-"));
  const binary = join(dir, "claude");
  writeFileSync(binary, "#!/bin/sh\nexit 0\n", { mode: 0o755 });
  const opened: Opened[] = [];
  const adapter = new ClaudeAdapter({
    query: scriptedQuery(opened, "record"),
    authStatus: async () => ({ stdout: '{"loggedIn":true}', code: 0 }),
  });
  const collected = collect();
  try {
    await adapter.start({ cwd: dir, sessionDir: dir, env: { PATH: "", HOME: dir, CLAUDE_PATH: binary } });
    await adapter.handleCommand({ type: "prompt", id: "p1", message: "Start a long answer" }, collected.host);
    await waitUntil(() => opened[0]?.query.received.length === 1, "first prompt received");
    assert.equal(collected.events.some((event) => event.type === "agent_end"), false);

    await adapter.handleCommand({ type: "new_session", id: "n1" }, collected.host);
    assert.equal(response(collected.responses, "new_session").success, true);
    const ends = collected.events.filter((event) => event.type === "agent_end");
    assert.equal(ends.length, 1, "new_session must close the in-flight turn");
    assert.equal(ends[0]?.outcome, "canceled");
  } finally {
    await adapter.stop();
    rmSync(dir, { recursive: true, force: true });
  }
});

test("R14M-47: new_session or switch_session during openQuery refuses the stale prompt instead of injecting it", async () => {
  const runRace = async (action: "new" | "switch") => {
    const dir = mkdtempSync(join(tmpdir(), `pitex-claude-r14m47-${action}-`));
    const binary = join(dir, "claude");
    writeFileSync(binary, "#!/bin/sh\nexit 0\n", { mode: 0o755 });
    const sessionsDir = join(dir, "sessions");
    mkdirSync(sessionsDir, { recursive: true });
    const chatB = join(sessionsDir, "claude-chat-b.jsonl");
    if (action === "switch") {
      writeSessionPrelude(chatB, "chat B opening prompt", dir, []);
      rememberSession(sessionsDir, chatB, "thread-B");
    }
    const opened: Opened[] = [];
    let delayMs = 0;
    const base = scriptedQuery(opened, "record");
    const adapter = new ClaudeAdapter({
      query: (args) => {
        const handle = base(args);
        const origModels = handle.supportedModels.bind(handle);
        const thisDelay = delayMs;
        handle.supportedModels = async () => {
          if (thisDelay > 0) await new Promise((resolve) => setTimeout(resolve, thisDelay));
          return origModels();
        };
        return handle;
      },
      sessions: fakeSessions([], {}),
      authStatus: async () => ({ stdout: '{"loggedIn":true}', code: 0 }),
    });
    const collected = collect();
    try {
      await adapter.start({ cwd: dir, sessionDir: sessionsDir, env: { PATH: "", HOME: dir, CLAUDE_PATH: binary } });
      // Clean EOF closes the idle CLI so the next prompt must await openQuery.
      delayMs = 150;
      opened[0].query.close();
      await new Promise((resolve) => setTimeout(resolve, 20));
      const p1 = adapter.handleCommand({ type: "prompt", id: "p1", message: "message typed in chat A" }, collected.host);
      await new Promise((resolve) => setTimeout(resolve, 30));
      const change =
        action === "new"
          ? adapter.handleCommand({ type: "new_session", id: "n1" }, collected.host)
          : adapter.handleCommand({ type: "switch_session", id: "s1", sessionPath: chatB }, collected.host);
      await Promise.all([p1, change]);
      await new Promise((resolve) => setTimeout(resolve, 30));
      const p1Reply = collected.responses.find((item) => item.id === "p1");
      assert.equal(p1Reply?.success, false, `${action}: stale prompt must be refused`);
      assert.equal(opened.at(-1)?.query.received.length, 0, `${action}: active chat must not receive chat A's message`);
      for (const name of readdirSync(sessionsDir).filter((f) => f.endsWith(".jsonl"))) {
        assert.equal(
          readFileSync(join(sessionsDir, name), "utf8").includes("message typed in chat A"),
          false,
          `${action}: mirror ${name} must not receive chat A's message`
        );
      }
    } finally {
      await adapter.stop();
      rmSync(dir, { recursive: true, force: true });
    }
  };
  await runRace("new");
  await runRace("switch");
});

test("R14M-49: CLAUDE_MISSING and CLI startup exit are not misreported as CLAUDE_SIGNED_OUT", async () => {
  assert.equal(publicClaudeError(CLAUDE_MISSING), CLAUDE_MISSING);
  assert.equal(publicClaudeError("Please run `claude auth login`"), CLAUDE_SIGNED_OUT);

  const dir = mkdtempSync(join(tmpdir(), "pitex-claude-r14m49-"));
  const binary = join(dir, "claude");
  writeFileSync(binary, "#!/bin/sh\nexit 0\n", { mode: 0o755 });
  const opened: Opened[] = [];
  const base = scriptedQuery(opened, "record");
  let failNext = false;
  const adapter = new ClaudeAdapter({
    query: (args) => {
      const handle = base(args);
      if (failNext) {
        const origModels = handle.supportedModels.bind(handle);
        handle.supportedModels = async () => {
          // Simulate CLI exiting during startup before prompt() pushes to pump.
          handle.close();
          await new Promise((resolve) => setTimeout(resolve, 20));
          return origModels();
        };
      }
      return handle;
    },
    authStatus: async () => ({ stdout: '{"loggedIn":true}', code: 0 }),
  });
  const collected = collect();
  try {
    await adapter.start({ cwd: dir, sessionDir: dir, env: { PATH: "", HOME: dir, CLAUDE_PATH: binary } });
    opened[0].query.close();
    await new Promise((resolve) => setTimeout(resolve, 20));
    failNext = true;
    await adapter.handleCommand({ type: "prompt", id: "p1", message: "hello" }, collected.host);
    const reply = collected.responses.find((item) => item.id === "p1");
    assert.equal(reply?.success, false);
    assert.notEqual(reply?.error, CLAUDE_SIGNED_OUT);
    assert.match(String(reply?.error), /exited while starting/i);
  } finally {
    await adapter.stop();
    rmSync(dir, { recursive: true, force: true });
  }
});

test("R15M-07: abort() during openQuery cancels the pending prompt instead of running it", async () => {
  const dir = mkdtempSync(join(tmpdir(), "pitex-claude-r15m07-"));
  const binary = join(dir, "claude");
  writeFileSync(binary, "#!/bin/sh\nexit 0\n", { mode: 0o755 });
  const opened: Opened[] = [];
  const base = scriptedQuery(opened, "record");
  let delayMs = 0;
  const adapter = new ClaudeAdapter({
    query: (args) => {
      const handle = base(args);
      if (delayMs > 0) {
        const origModels = handle.supportedModels.bind(handle);
        handle.supportedModels = async () => {
          await new Promise((resolve) => setTimeout(resolve, delayMs));
          return origModels();
        };
      }
      return handle;
    },
    authStatus: async () => ({ stdout: '{"loggedIn":true}', code: 0 }),
  });
  const collected = collect();
  try {
    await adapter.start({ cwd: dir, sessionDir: dir, env: { PATH: "", HOME: dir, CLAUDE_PATH: binary } });
    delayMs = 120;
    opened[0].query.close();
    await new Promise((resolve) => setTimeout(resolve, 20));
    const p1 = adapter.handleCommand({ type: "prompt", id: "p1", message: "aborted while opening" }, collected.host);
    await new Promise((resolve) => setTimeout(resolve, 30));
    const a1 = adapter.handleCommand({ type: "abort", id: "a1" }, collected.host);
    await Promise.all([p1, a1]);
    await new Promise((resolve) => setTimeout(resolve, 30));
    assert.equal(collected.responses.find((item) => item.id === "p1")?.success, false);
    assert.equal(opened.at(-1)?.query.received.length, 0);
  } finally {
    await adapter.stop();
    rmSync(dir, { recursive: true, force: true });
  }
});

test("R15M-38: set_mode restores previous mode when CLI rejects setPermissionMode, while plan approval still succeeds", async () => {
  const dir = mkdtempSync(join(tmpdir(), "pitex-claude-r15m38-"));
  const binary = join(dir, "claude");
  writeFileSync(binary, "#!/bin/sh\nexit 0\n", { mode: 0o755 });
  const opened: Opened[] = [];
  const base = scriptedQuery(opened, "record");
  let rejectMode = false;
  const adapter = new ClaudeAdapter({
    query: (args) => {
      const handle = base(args);
      const origSet = handle.setPermissionMode.bind(handle);
      handle.setPermissionMode = async (mode: string) => {
        if (rejectMode) throw new Error("CLI rejected mode switch");
        return origSet(mode);
      };
      return handle;
    },
    authStatus: async () => ({ stdout: '{"loggedIn":true}', code: 0 }),
  });
  const collected = collect();
  try {
    await adapter.start({ cwd: dir, sessionDir: dir, env: { PATH: "", HOME: dir, CLAUDE_PATH: binary } });
    await adapter.handleCommand({ type: "set_mode", id: "m1", modeId: "acceptEdits" }, collected.host);
    assert.equal(collected.responses.find((item) => item.id === "m1")?.success, true);

    rejectMode = true;
    const modeEventsBefore = collected.events.filter((e) => e.type === "mode_changed").length;
    await adapter.handleCommand({ type: "set_mode", id: "m2", modeId: "default" }, collected.host);
    assert.equal(collected.responses.find((item) => item.id === "m2")?.success, false);
    assert.equal(collected.events.filter((e) => e.type === "mode_changed").length, modeEventsBefore);
    await adapter.handleCommand({ type: "get_state", id: "st" }, collected.host);
    assert.equal((collected.responses.find((item) => item.id === "st")?.data as { mode: { id: string } }).mode.id, "acceptEdits");

    // Plan approval still succeeds even if setPermissionMode rejects.
    const canUseTool = opened[0].options.canUseTool!;
    const ac = new AbortController();
    const ask = canUseTool("ExitPlanMode", { plan: "1. Do work" }, { signal: ac.signal, toolUseID: "plan-1" });
    await new Promise((resolve) => setTimeout(resolve, 10));
    await adapter.handleCommand({ type: "approval_response", id: "plan-1", actionId: "approve_plan", decision: "approve" }, collected.host);
    const result = await ask;
    assert.equal(result.behavior, "allow");
  } finally {
    await adapter.stop();
    rmSync(dir, { recursive: true, force: true });
  }
});

test("R16M-14: a mode request rejected after New Chat, or after a later pick, leaves the current mode alone", async () => {
  const dir = mkdtempSync(join(tmpdir(), "pitex-claude-r16m14-"));
  const binary = join(dir, "claude");
  writeFileSync(binary, "#!/bin/sh\nexit 0\n", { mode: 0o755 });
  const opened: Opened[] = [];
  const base = scriptedQuery(opened, "record");
  const sent: [number, string][] = [];
  const held: ((error: Error) => void)[] = [];
  const adapter = new ClaudeAdapter({
    query: (args) => {
      const handle = base(args);
      const chat = opened.length;
      handle.setPermissionMode = async (mode: string) => {
        sent.push([chat, mode]);
        if (mode === "plan") await new Promise((_, reject) => held.push(reject));
      };
      return handle;
    },
    authStatus: async () => ({ stdout: '{"loggedIn":true}', code: 0 }),
  });
  const collected = collect();
  const command = (type: string, id: string, modeId?: string) => adapter.handleCommand({ type, id, modeId }, collected.host);
  const answered = (id: string) => collected.responses.find((item) => item.id === id);
  const mode = async (id: string) => {
    await command("get_state", id);
    return (answered(id)?.data as { mode: { id: string } }).mode.id;
  };
  try {
    await adapter.start({ cwd: dir, sessionDir: dir, env: { PATH: "", HOME: dir, CLAUDE_PATH: binary } });
    await command("set_mode", "edits", "acceptEdits");
    assert.equal(answered("edits")?.success, true);

    // A later pick in the same chat stands.
    const early = command("set_mode", "early", "plan");
    await command("set_mode", "later", "default");
    held.shift()!(new Error("rejected"));
    await early;
    assert.equal(answered("early")?.success, false);
    assert.equal(await mode("s1"), "default");

    // The old chat's late rejection does not bring its mode into the new one.
    await command("set_mode", "edits2", "acceptEdits");
    const late = command("set_mode", "late", "plan");
    await command("new_session", "new");
    assert.equal(answered("new")?.success, true);
    const chat = opened.length;
    held.shift()!(new Error("query closed"));
    await late;
    assert.equal(answered("late")?.success, false);
    assert.equal(await mode("s2"), "default");
    assert.deepEqual(sent.filter(([index, id]) => index === chat && id === "acceptEdits"), []);
  } finally {
    await adapter.stop();
    rmSync(dir, { recursive: true, force: true });
  }
});

test("R16M-18: a picked label goes back to Claude as offered, hidden characters included", () => {
  const label = "עברית\u200f 2026";
  const input = { questions: [{ header: "Edition", question: "Which edition?", multiSelect: true, options: [{ label: "English" }, { label }] }] };
  const card = claudeApprovalEvent("q", "AskUserQuestion", input, {}) as { questions: { options: { label: string }[] }[] };
  const shown = card.questions[0].options[1].label;
  assert.notEqual(shown, label, "the card writes the mark out");
  assert.deepEqual(claudeAnswers(input, { "0": [shown, "English"] }), { "Which edition?": `${label}, English` });
  assert.deepEqual(claudeAnswers(input, { "0": " my own " }), { "Which edition?": "my own" });
});

test("R17M-03: a refused mode is not saved, and overlapping refusals go back to the mode the CLI took", async () => {
  const { sessionModeFor } = await import("./session-index.ts");
  const dir = mkdtempSync(join(tmpdir(), "pitex-claude-r17m03-"));
  const binary = join(dir, "claude");
  writeFileSync(binary, "#!/bin/sh\nexit 0\n", { mode: 0o755 });
  const opened: Opened[] = [];
  const base = scriptedQuery(opened, "record");
  const asked: { take: () => void; refuse: () => void }[] = [];
  const adapter = new ClaudeAdapter({
    query: (args) => {
      const handle = base(args);
      handle.setPermissionMode = (mode: string) =>
        mode === "default" ? Promise.resolve() : new Promise((resolve, reject) => asked.push({ take: resolve, refuse: () => reject(new Error("refused")) }));
      return handle;
    },
    authStatus: async () => ({ stdout: '{"loggedIn":true}', code: 0 }),
  });
  const { host, events, responses } = collect();
  const send = (type: string, rest = {}) => adapter.handleCommand({ type, ...rest }, host);
  const live = async () => {
    await send("get_state");
    return (response(responses, "get_state").data as { mode: { id: string } }).mode.id;
  };
  try {
    await adapter.start({ cwd: dir, sessionDir: dir, env: { PATH: "", HOME: dir, CLAUDE_PATH: binary } });
    await send("prompt", { message: "one" });
    await waitUntil(() => opened[0].query.received.length === 1, "the prompt");
    // The turn's result names the session while the change is still open.
    const refused = send("set_mode", { modeId: "acceptEdits" });
    opened[0].query.push({ type: "result", subtype: "success", result: "done", session_id: "sess-1" });
    await waitUntil(() => events.some((event) => event.type === "agent_end"), "the turn's end");
    asked.shift()!.refuse();
    await refused;
    assert.equal(await live(), "default");
    assert.equal(sessionModeFor(dir, claudeSession(dir)), null);

    for (const [answers, mode] of [[["refuse", "refuse"], "default"], [["take", "refuse"], "acceptEdits"]] as const) {
      const picks = [send("set_mode", { modeId: "acceptEdits" }), send("set_mode", { modeId: "plan" })];
      for (const [i, answer] of answers.entries()) {
        asked.shift()![answer]();
        await picks[i];
      }
      assert.equal(await live(), mode, answers.join(", "));
    }

    // The CLI leaves the picked mode itself before it answers that pick: a later refusal goes back to the CLI's mode.
    const first = send("set_mode", { modeId: "plan" });
    asked.shift()!.take();
    await first;
    const open = send("set_mode", { modeId: "acceptEdits" });
    opened[0].query.push({ type: "system", subtype: "status", permissionMode: "default" });
    await waitUntil(() => sessionModeFor(dir, claudeSession(dir)) === null, "the CLI's own change");
    asked.shift()!.take();
    await open;
    const last = send("set_mode", { modeId: "plan" });
    asked.shift()!.refuse();
    await last;
    assert.equal(await live(), "default");
  } finally {
    await adapter.stop();
    rmSync(dir, { recursive: true, force: true });
  }
});
