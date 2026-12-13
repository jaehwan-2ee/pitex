import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { mkdtempSync, mkdirSync, readFileSync, symlinkSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";
import { installedTree, uninstallScript } from "./uninstall-files.mjs";

test("uninstall deletes the bundle and leaves a file the installer did not copy", () => {
  const root = mkdtempSync(join(tmpdir(), "pitex-uninstall-"));
  const outside = mkdtempSync(join(tmpdir(), "pitex-uninstall-outside-"));
  writeFileSync(join(outside, "secret.txt"), "keep");
  writeFileSync(join(root, "a.txt"), "a");
  mkdirSync(join(root, "sub"));
  writeFileSync(join(root, "sub", "b.txt"), "b");
  symlinkSync(outside, join(root, "linked"), "dir");

  const { files } = installedTree(root);
  assert.deepEqual(files.sort(), ["a.txt", "linked", join("sub", "b.txt")].sort());
  assert.equal(files.some((file) => file.includes("secret")), false);

  const script = uninstallScript(root);
  assert.match(script, /Delete "\$INSTDIR\\a\.txt"/);
  assert.match(script, /Delete "\$INSTDIR\\sub\\b\.txt"/);
  assert.match(script, /Delete "\$INSTDIR\\linked"/);
  assert.match(script, /RMDir "\$INSTDIR\\sub"/);
  assert.match(script, /RMDir "\$INSTDIR"\n$/);
  assert.equal(script.includes("RMDir /r"), false);
  assert.equal(script.includes("secret"), false);
  const sub = script.indexOf('RMDir "$INSTDIR\\sub"');
  const top = script.indexOf('RMDir "$INSTDIR"');
  assert.ok(sub > 0 && top > sub);
});

test("a path that would break the installer script is refused", () => {
  const root = mkdtempSync(join(tmpdir(), "pitex-uninstall-bad-"));
  writeFileSync(join(root, "a$b.txt"), "no");
  assert.throws(() => uninstallScript(root), /not safe/);
});

test("uninstall cleans every extension the app registers, matched on the registered command", () => {
  const read = (path) => readFileSync(new URL(path, import.meta.url), "utf8");
  const rust = read("crates/windows-platform/src/lib.rs");
  const nsi = read("pitex.nsi");
  const extensions = ["DECLARED_EXTENSIONS", "MARKDOWN_EXTENSIONS"].flatMap((name) => {
    const list = rust.match(new RegExp(`const ${name}: [^=]*= &\\[([^\\]]*)\\]`));
    assert.ok(list, `missing ${name}`);
    return [...list[1].matchAll(/"([^"]+)"/g)].map((match) => match[1]);
  });
  const cleaned = [...nsi.matchAll(/!insertmacro RemoveOwnedAssociation "([^"]+)"/g)].map((match) => match[1]);
  assert.deepEqual(cleaned.sort(), extensions.sort());
  assert.ok(rust.includes('let command = format!("\\"{}\\" \\"%1\\"", exe.to_string_lossy());'));
  assert.ok(nsi.includes(`StrCpy $1 '"$INSTDIR\\bin\\\${BINARY}" "%1"'`));
  assert.match(read("../Linux/crates/app-ports/src/identity.rs"), /windows_exe_name: "pitex-nightly\.exe",[\s\S]*windows_progid_prefix: "PitexNightly"/);
  assert.match(nsi, /!if "\$\{BINARY\}" == "pitex-nightly\.exe"\s+!define PROGID "PitexNightly"\s+!else\s+!define PROGID "Pitex"/);
});

// makensis's line rule: a quoted argument ends at the next matching quote,
// and the following argument may start right after it.
function nsisArguments(line) {
  const tokens = [];
  let i = 0;
  for (;;) {
    while (line[i] === " " || line[i] === "\t") i++;
    if (i >= line.length || line[i] === ";") return tokens;
    const quote = "\"'`".includes(line[i]) ? line[i++] : null;
    let end = i;
    while (end < line.length && (quote ? line[end] !== quote : !" \t".includes(line[end]))) end++;
    assert.ok(!quote || end < line.length, `unterminated ${quote}: ${line}`);
    tokens.push(line.slice(i, end));
    i = quote ? end + 1 : end;
  }
}

// What an NSIS string holds at run time: $$ is a literal $, and any other $
// must name one of `variables` (makensis keeps an unknown one with warning 6000).
function nsisValue(text, variables) {
  return text.replace(/\$(\$|\{(\w+)\}|\w+)/g, (match, name, define) => {
    if (name === "$") return "$";
    const value = variables[define ?? name];
    assert.notEqual(value, undefined, `${match} is not an NSIS variable here; write $$ for a literal $`);
    return value;
  });
}

const instdir = "C:\\Users\\O'Brien & Co\\AppData\\Local\\Programs\\Pitex Nightly";
const executable = `${instdir}\\bin\\pitex-nightly.exe`;

function runningCopyCheck() {
  const lines = readFileSync(new URL("pitex.nsi", import.meta.url), "utf8").split("\n").map((line) => line.trim());
  const at = lines.findIndex((line) => line.startsWith("nsExec::ExecToStack"));
  const variables = { INSTDIR: instdir, BINARY: "pitex-nightly.exe" };
  const call = nsisArguments(lines[at]);
  assert.equal(call.length, 2, `nsExec receives one command line: ${JSON.stringify(call)}`);
  const command = nsisValue(call[1], variables);
  assert.deepEqual(nsisArguments(lines[at - 1]), [
    "System::Call",
    'kernel32::SetEnvironmentVariable(t "PITEX_UNINSTALL_EXE", t r0)',
  ]);
  const [copy, register, value] = nsisArguments(lines[at - 2]);
  assert.deepEqual([copy, register, nsisValue(value, variables)], ["StrCpy", "$0", executable]);
  return { command, lines: lines.slice(at + 1, at + 5) };
}

test("uninstall hands its executable to the running-copy check as data, never as script text", () => {
  const { command, lines } = runningCopyCheck();
  assert.equal(
    command,
    'powershell -NoProfile -Command "if (-not $env:PITEX_UNINSTALL_EXE) { exit 2 }; ' +
      "if (Get-CimInstance Win32_Process -ErrorAction Stop | Where-Object { $_.ExecutablePath -eq $env:PITEX_UNINSTALL_EXE }) { exit 3 }; " +
      'exit 0"',
  );
  assert.equal(command.includes("O'Brien"), false);
  // Only exit code 3 means a live copy; any other failure is a probe that could not tell.
  assert.deepEqual(lines, ["Pop $0", "Pop $1", '${If} $0 == "3"', 'MessageBox MB_ICONSTOP "Close ${NAME} before uninstalling it."']);
});

const powershell = process.platform === "win32" ? "powershell.exe" : "pwsh";
const noPowershell = spawnSync(powershell, ["-NoProfile", "-Command", "exit 0"]).status !== 0;

test("the running-copy check tells this copy, another copy and a failed probe apart", { skip: noPowershell && `${powershell} is not installed` }, () => {
  const script = runningCopyCheck().command.match(/-Command "(.*)"$/)[1];
  const { PITEX_UNINSTALL_EXE, ...environment } = process.env;
  const check = (processes, exe = executable) =>
    spawnSync(powershell, ["-NoProfile", "-Command", `function Get-CimInstance { ${processes} }; ${script}`], {
      env: exe === null ? environment : { ...environment, PITEX_UNINSTALL_EXE: exe },
    }).status;
  const listed = (...paths) =>
    paths.map((path) => `[pscustomobject]@{ ExecutablePath = ${path === null ? "$null" : `'${path.replaceAll("'", "''")}'`} }`).join("; ");
  assert.equal(check(listed(null)), 0, "closed");
  assert.equal(check(listed(null, "C:\\Other copy\\bin\\pitex-nightly.exe")), 0, "another copy");
  assert.equal(check(listed(null, executable)), 3, "this copy");
  assert.equal(check("throw 'WMI is unavailable'"), 1, "probe failure");
  assert.equal(check(listed(null), null), 2, "no executable to look for");
});
