// Unit tests for the agent bridge: the session index, secret redaction,
// adapter selection, and child shutdown. The ACP adapter (Antigravity) is
// covered in agy-test.ts and Claude Code in claude-checks.ts.
// Run: node --test Mac/Resources/PitexAgent/bridge/test.ts

import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { chmodSync, existsSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, renameSync, rmSync, statSync, symlinkSync, utimesSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";

import "./agy-test.ts";
import "./tool-detail-test.ts";
import "./todos-test.ts";
import "./usage-test.ts";
import "./branch-test.ts";

import { forceKillPlan, stopChild } from "./acp-adapter.ts";
import { createAdapter, windowsSystemProgram } from "./adapter.ts";
import { parseRecord, redactSecrets } from "./jsonrpc.ts";
import {
  appendUserMessage,
  loadIndex,
  rememberSession,
  saveIndex,
  sessionKey,
  threadIdFor,
  writeSessionPrelude,
} from "./session-index.ts";
import "./claude-checks.ts";

test("parseRecord skips non-object lines and redacts an object", () => {
  for (const line of ["null", "[]", "7", '"text"', "not json", ""]) assert.equal(parseRecord(line), null, line);
  assert.deepEqual(parseRecord('{"id":1,"result":{"apiKey":"k","ok":true}}'), { id: 1, result: { ok: true } });
});

test("session index maps a Pitex file to a CLI session and stays out of the history list", () => {
  const dir = mkdtempSync(join(tmpdir(), "pitex-bridge-index-"));
  try {
    const session = join(dir, "chat.jsonl");
    writeSessionPrelude(session, "<editor-context>\nx\n</editor-context>\n\n한글 질문", "/proj");
    appendUserMessage(session, "second");
    rememberSession(dir, session, "thread-42", "gpt-test");
    assert.equal(threadIdFor(dir, session), "thread-42");
    assert.equal(threadIdFor(dir, join(dir, "missing.jsonl")), null);
    const names = readFileSync(join(dir, "codex-session-index.json"), "utf8");
    assert.match(names, /thread-42/);
    assert.equal(join(dir, "codex-session-index.json").endsWith(".jsonl"), false);
    const lines = readFileSync(session, "utf8").trim().split("\n");
    assert.equal(lines.length, 3);
    assert.equal(JSON.parse(lines[0]).type, "session");
    assert.match(JSON.parse(lines[1]).message.content[0].text, /한글 질문/);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test("bridges writing one session index at once keep every entry", async () => {
  const dir = mkdtempSync(join(tmpdir(), "pitex-bridge-race-"));
  try {
    const module = new URL("./session-index.ts", import.meta.url).href;
    const writers = 6;
    // Few enough that the last writer's wait stays far inside the lock's bound on a slow runner.
    const perWriter = 15;
    const start = Date.now() + 1_000;
    const readerScript = `import { loadIndex } from ${JSON.stringify(module)};
const pause = new Int32Array(new SharedArrayBuffer(4));
Atomics.wait(pause, 0, 0, Math.max(0, ${start} - Date.now()));
const stop = Date.now() + 20_000;
while (Date.now() < stop) { loadIndex(${JSON.stringify(dir)}); Atomics.wait(pause, 0, 0, 1); }`;
    const reader = spawn(process.execPath, ["--input-type=module", "-e", readerScript], { stdio: "inherit" });
    const writerChildren = Array.from({ length: writers }, (_, writer) => {
      const script = `import { rememberSession } from ${JSON.stringify(module)};
Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, Math.max(0, ${start} - Date.now()));
for (let i = 0; i < ${perWriter}; i++) rememberSession(${JSON.stringify(dir)}, ${JSON.stringify(dir)} + "/w${writer}-" + i + ".jsonl", "t${writer}-" + i);`;
      return spawn(process.execPath, ["--input-type=module", "-e", script], { stdio: "inherit" });
    });
    const waitExit = (child: ReturnType<typeof spawn>) =>
      new Promise<void>((resolve) =>
        child.exitCode !== null || child.signalCode !== null ? resolve() : child.once("exit", () => resolve())
      );
    try {
      await Promise.all(
        writerChildren.map(
          (child, writer) =>
            new Promise<void>((resolve, reject) =>
              child.on("exit", (code) => (code === 0 ? resolve() : reject(new Error(`writer ${writer} exited ${code}`))))
            )
        )
      );
      assert.equal(reader.exitCode, null, "concurrent reader should still be running");
    } finally {
      reader.kill();
      for (const child of writerChildren) {
        if (child.exitCode === null && child.signalCode === null) child.kill();
      }
      await Promise.all([waitExit(reader), ...writerChildren.map(waitExit)]);
    }
    assert.equal(Object.keys(loadIndex(dir).sessions).length, writers * perWriter);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test("saveIndex retries transient EPERM/EBUSY/EACCES renames and removes its temp file on failure", () => {
  const dir = mkdtempSync(join(tmpdir(), "pitex-bridge-rename-"));
  const fsError = (code: string) => Object.assign(new Error(code), { code });
  try {
    const index = { version: 1 as const, sessions: { "/a.jsonl": { threadId: "t1", updatedAt: "2026-12-07T00:00:00Z" } } };
    const transient = ["EPERM", "EBUSY", "EACCES"];
    let calls = 0;
    saveIndex(dir, index, (from, to) => {
      const code = transient[calls++];
      if (code) throw fsError(code);
      renameSync(from, to);
    });
    assert.equal(calls, 4);
    assert.equal(loadIndex(dir).sessions["/a.jsonl"]?.threadId, "t1");
    assert.deepEqual(readdirSync(dir).filter((name) => name.endsWith(".tmp")), []);

    let nonTransientCalls = 0;
    assert.throws(
      () =>
        saveIndex(dir, index, () => {
          nonTransientCalls++;
          throw fsError("ENOENT");
        }),
      { code: "ENOENT" }
    );
    assert.equal(nonTransientCalls, 1);
    assert.deepEqual(readdirSync(dir).filter((name) => name.endsWith(".tmp")), []);

    let persistentCalls = 0;
    assert.throws(
      () =>
        saveIndex(dir, index, () => {
          persistentCalls++;
          throw fsError("EPERM");
        }),
      { code: "EPERM" }
    );
    assert.ok(persistentCalls > 1);
    assert.deepEqual(readdirSync(dir).filter((name) => name.endsWith(".tmp")), []);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test("remembering a session that has not changed writes nothing", () => {
  const dir = mkdtempSync(join(tmpdir(), "pitex-bridge-same-"));
  try {
    const session = join(dir, "chat.jsonl");
    rememberSession(dir, session, "thread-1", "model-a", "plan");
    const written = statSync(join(dir, "codex-session-index.json")).ino;
    rememberSession(dir, session, "thread-1", "model-a", "plan");
    assert.equal(statSync(join(dir, "codex-session-index.json")).ino, written);
    rememberSession(dir, session, "thread-1", "model-b", "plan");
    assert.equal(loadIndex(dir).sessions[sessionKey(session)]?.model, "model-b");
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test("rememberSession reports whether the record was stored", () => {
  const dir = mkdtempSync(join(tmpdir(), "pitex-bridge-stored-"));
  try {
    const session = join(dir, "chat.jsonl");
    const index = join(dir, "codex-session-index.json");
    mkdirSync(index);
    assert.equal(rememberSession(dir, session, "thread-1"), false);
    rmSync(index, { recursive: true });
    assert.equal(rememberSession(dir, session, "thread-1"), true);
    assert.equal(rememberSession(dir, session, "thread-1"), true);
    assert.equal(threadIdFor(dir, session), "thread-1");
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test("session index resolves sessions across alternate directory spellings and legacy full-path keys", () => {
  const base = mkdtempSync(join(tmpdir(), "pitex-bridge-alias-"));
  try {
    const realDir = join(base, "Paper");
    const aliasDir = join(base, "paper-alias");
    rememberSession(realDir, join(realDir, "claude-abc.jsonl"), "thread-alias", "sonnet");
    symlinkSync(realDir, aliasDir);
    assert.equal(threadIdFor(aliasDir, join(aliasDir, "claude-abc.jsonl")), "thread-alias");

    const legacyIndex = {
      version: 1,
      sessions: {
        "/old/case/Paper/claude-legacy.jsonl": { threadId: "thread-legacy", updatedAt: new Date().toISOString() },
      },
    };
    writeFileSync(join(realDir, "codex-session-index.json"), JSON.stringify(legacyIndex), "utf8");
    assert.equal(threadIdFor(aliasDir, join(aliasDir, "claude-legacy.jsonl")), "thread-legacy");
  } finally {
    rmSync(base, { recursive: true, force: true });
  }
});

test("a session folder that cannot be written fails an update at once", { skip: process.platform === "win32" || process.getuid?.() === 0 }, () => {
  const dir = mkdtempSync(join(tmpdir(), "pitex-bridge-locked-"));
  try {
    chmodSync(dir, 0o555);
    const started = Date.now();
    assert.throws(() => rememberSession(dir, join(dir, "a.jsonl"), "thread-a"));
    assert.ok(Date.now() - started < 2_000, `took ${Date.now() - started} ms`);
  } finally {
    chmodSync(dir, 0o755);
    rmSync(dir, { recursive: true, force: true });
  }
});

test("an unreadable session index is kept aside, not overwritten", () => {
  const dir = mkdtempSync(join(tmpdir(), "pitex-bridge-bad-"));
  try {
    const index = join(dir, "codex-session-index.json");
    writeFileSync(index, '{"version":1,"sessions":{"/a.jsonl":{"threadId":"kept"', "utf8");
    rememberSession(dir, join(dir, "new.jsonl"), "thread-new");
    assert.equal(threadIdFor(dir, join(dir, "new.jsonl")), "thread-new");
    const kept = readdirSync(dir).filter((name) => /^codex-session-index\.json\.\d+\.bad$/.test(name));
    assert.equal(kept.length, 1, String(readdirSync(dir)));
    assert.match(readFileSync(join(dir, kept[0]), "utf8"), /kept/);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test("a lock left by a killed bridge, even one dated in the future, never stalls an update", () => {
  const dir = mkdtempSync(join(tmpdir(), "pitex-bridge-stale-"));
  try {
    const lock = join(dir, "codex-session-index.json.lock");
    writeFileSync(lock, "", "utf8");
    const future = new Date(Date.now() + 3_600_000);
    utimesSync(lock, future, future);
    const started = Date.now();
    rememberSession(dir, join(dir, "a.jsonl"), "thread-a");
    assert.ok(Date.now() - started < 7_000, `took ${Date.now() - started} ms`);
    assert.equal(threadIdFor(dir, join(dir, "a.jsonl")), "thread-a");
    assert.equal(existsSync(lock), false);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test("token-shaped fields are dropped before any caller sees them", () => {
  const cleaned = redactSecrets({
    account: { type: "chatgpt", email: "a@b.c" },
    authToken: "secret-token",
    nested: [{ accessToken: "nope", ok: true }],
  }) as { authToken?: string; nested: { accessToken?: string; ok: boolean }[] };
  assert.equal(cleaned.authToken, undefined);
  assert.equal(cleaned.nested[0].accessToken, undefined);
  assert.equal(cleaned.nested[0].ok, true);
});

test("bridge sources do not read credential files", () => {
  for (const name of ["cli.ts", "jsonrpc.ts", "session-index.ts", "adapter.ts"]) {
    const source = readFileSync(new URL(`./${name}`, import.meta.url), "utf8");
    assert.equal(source.includes("auth.json"), false, name);
    assert.equal(source.includes("\"getAuthStatus\""), false, name);
  }
});

test("stop force-kills a child that ignores the graceful signal", async () => {
  assert.deepEqual(forceKillPlan(4242, "win32"), {
    command: windowsSystemProgram("taskkill.exe"),
    args: ["/PID", "4242", "/T", "/F"],
  });
  assert.deepEqual(forceKillPlan(4242, "linux"), { signal: "SIGKILL" });
  const child = spawn(
    process.execPath,
    ["-e", 'process.on("SIGTERM", () => {}); process.stdout.write("ready\\n"); setInterval(() => {}, 500);'],
    { stdio: ["pipe", "pipe", "pipe"] }
  );
  await new Promise<void>((resolve, reject) => {
    const timer = setTimeout(() => reject(new Error("child did not start")), 3000);
    child.stdout.on("data", (chunk) => {
      if (String(chunk).includes("ready")) {
        clearTimeout(timer);
        resolve();
      }
    });
    child.once("exit", () => {
      clearTimeout(timer);
      reject(new Error("child exited before ready"));
    });
  });
  await stopChild(child, 50);
  assert.ok(child.exitCode !== null || child.signalCode !== null);
  if (process.platform !== "win32") assert.equal(child.signalCode, "SIGKILL");
});

test("R12W-12: a Windows system program is named by its full path, whatever the case of SystemRoot", () => {
  assert.equal(windowsSystemProgram("cmd.exe", { SystemRoot: "D:\\Win" }), "D:\\Win\\System32\\cmd.exe");
  assert.equal(windowsSystemProgram("taskkill.exe", { SYSTEMROOT: "D:\\Win" }), "D:\\Win\\System32\\taskkill.exe");
  assert.equal(windowsSystemProgram("cmd.exe", {}), "C:\\Windows\\System32\\cmd.exe");
});

test("createAdapter selects claude and agy and rejects any other id, the retired codex and grok included", async () => {
  const agy = await createAdapter("agy");
  assert.equal(agy.id, "agy");
  assert.equal(agy.displayName, "Antigravity CLI");
  const claude = await createAdapter("claude");
  assert.equal(claude.id, "claude");
  for (const id of ["nope", "codex", "grok", ""]) {
    await assert.rejects(() => createAdapter(id), (error: Error) => {
      assert.match(error.message, /Unknown CLI adapter/);
      assert.match(error.message, /Claude Code/);
      assert.match(error.message, /Antigravity CLI/);
      assert.doesNotMatch(error.message, /Codex|Grok/);
      return true;
    });
  }
});

test("the bridge refuses to start without PITEX_CLI_ADAPTER instead of picking a CLI", async () => {
  const dir = mkdtempSync(join(tmpdir(), "pitex-bridge-noadapter-"));
  try {
    const env = { ...process.env, PITEX_SESSION_DIR: dir, HOME: dir };
    delete env.PITEX_CLI_ADAPTER;
    const child = spawn(process.execPath, [fileURLToPath(new URL("./cli.ts", import.meta.url))], {
      cwd: dir,
      env,
      stdio: ["pipe", "pipe", "pipe"],
    });
    let stderr = "";
    child.stderr.on("data", (chunk) => (stderr += String(chunk)));
    child.stdin.end();
    const code = await new Promise<number | null>((resolve) => child.once("exit", resolve));
    assert.notEqual(code, 0);
    assert.match(stderr, /Unknown CLI adapter ""/);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test("R15M-06: session index and jsonl writes repair lone UTF-16 surrogates", () => {
  const dir = mkdtempSync(join(tmpdir(), "pitex-r15m06-"));
  const loneEscape = /\\ud[89ab][0-9a-f]{2}(?!\\ud[c-f][0-9a-f]{2})|(?<!\\ud[89ab][0-9a-f]{2})\\ud[c-f][0-9a-f]{2}/i;
  try {
    saveIndex(dir, {
      version: 1,
      sessions: { "claude-1.jsonl": { threadId: "t1", model: "model-\ud83d", updatedAt: "2026-12-27T00:00:00Z" } },
    });
    const indexRaw = readFileSync(join(dir, "codex-session-index.json"), "utf8");
    assert.equal(loneEscape.test(indexRaw), false, "codex-session-index.json must not contain lone surrogates");
    assert.equal(JSON.parse(indexRaw).sessions["claude-1.jsonl"].model, "model-\ufffd");

    const sessionPath = join(dir, "claude-1.jsonl");
    writeSessionPrelude(sessionPath, "Fix figure \ud83d", dir);
    appendUserMessage(sessionPath, "Follow up \ude00");
    const lines = readFileSync(sessionPath, "utf8").trim().split("\n");
    assert.equal(lines.length, 3);
    for (const line of lines) {
      assert.equal(loneEscape.test(line), false, "session jsonl must not contain lone surrogates");
      assert.doesNotThrow(() => JSON.parse(line));
    }
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});
