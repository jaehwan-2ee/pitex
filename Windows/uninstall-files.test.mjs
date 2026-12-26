import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { existsSync, mkdtempSync, mkdirSync, readFileSync, symlinkSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";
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

function runningCopyCheck(section, envVar) {
  const lines = readFileSync(new URL("pitex.nsi", import.meta.url), "utf8").split("\n").map((line) => line.trim());
  const sectionStart = lines.findIndex((line) => line === `Section "${section}"`);
  assert.ok(sectionStart >= 0, `missing Section "${section}"`);
  const sectionEnd = lines.findIndex((line, index) => index > sectionStart && line === "SectionEnd");
  assert.ok(sectionEnd > sectionStart, `missing SectionEnd for "${section}"`);
  const sectionLines = lines.slice(sectionStart, sectionEnd);
  const at = sectionLines.findIndex((line) => line.startsWith("nsExec::ExecToStack"));
  assert.ok(at >= 2, `missing nsExec::ExecToStack in Section "${section}"`);
  const variables = { INSTDIR: instdir, BINARY: "pitex-nightly.exe" };
  const call = nsisArguments(sectionLines[at]);
  assert.equal(call.length, 2, `nsExec receives one command line: ${JSON.stringify(call)}`);
  const command = nsisValue(call[1], variables);
  assert.deepEqual(nsisArguments(sectionLines[at - 1]), [
    "System::Call",
    `kernel32::SetEnvironmentVariable(t "${envVar}", t r0)`,
  ]);
  const [copy, register, value] = nsisArguments(sectionLines[at - 2]);
  assert.deepEqual([copy, register, nsisValue(value, variables)], ["StrCpy", "$0", executable]);
  return { command, lines: sectionLines.slice(at + 1, at + 7), sectionLines, at };
}

test("install refuses to overwrite files when another copy of this install is running", () => {
  const { command, lines, sectionLines, at } = runningCopyCheck("Install", "PITEX_INSTALL_EXE");
  const fileAt = sectionLines.findIndex((line) => line.startsWith("File /r "));
  assert.ok(fileAt > at, "running-copy check must run before File /r");
  assert.equal(
    command,
    'powershell -NoProfile -Command "if (-not $env:PITEX_INSTALL_EXE) { exit 2 }; ' +
      "if (Get-CimInstance Win32_Process -ErrorAction Stop | Where-Object { $_.ExecutablePath -eq $env:PITEX_INSTALL_EXE }) { exit 3 }; " +
      'exit 0"',
  );
  assert.equal(command.includes("O'Brien"), false);
  assert.deepEqual(lines, [
    "Pop $0",
    "Pop $1",
    '${If} $0 == "3"',
    'MessageBox MB_ICONSTOP "Close ${NAME} before installing it." /SD IDOK',
    "SetErrorLevel 1",
    "Quit",
  ]);
});

test("an indeterminate process check cancels silent setup before any file changes", () => {
  const { sectionLines, at } = runningCopyCheck("Install", "PITEX_INSTALL_EXE");
  const retry = sectionLines.indexOf("checkRunning:");
  assert.ok(retry >= 0 && retry < at);
  const reject = sectionLines.indexOf('${ElseIf} $0 != "0"');
  assert.equal(reject, at + 7);
  assert.match(sectionLines[reject + 1], /^MessageBox MB_RETRYCANCEL\|.*\/SD IDCANCEL IDRETRY checkRunning$/);
  assert.deepEqual(sectionLines.slice(reject + 2, reject + 5), ["SetErrorLevel 1", "Quit", "${EndIf}"]);
  assert.ok(sectionLines.findIndex((line) => line.startsWith("File ")) > reject + 4);
  assert.ok(sectionLines.findIndex((line) => line.includes("PITEX_NEW_LIST")) > reject + 4);
});

test("uninstall hands its executable to the running-copy check as data, never as script text", () => {
  const { command, lines } = runningCopyCheck("Uninstall", "PITEX_UNINSTALL_EXE");
  assert.equal(
    command,
    'powershell -NoProfile -Command "if (-not $env:PITEX_UNINSTALL_EXE) { exit 2 }; ' +
      "if (Get-CimInstance Win32_Process -ErrorAction Stop | Where-Object { $_.ExecutablePath -eq $env:PITEX_UNINSTALL_EXE }) { exit 3 }; " +
      'exit 0"',
  );
  assert.equal(command.includes("O'Brien"), false);
  // Only exit code 3 means a live copy; any other failure is a probe that could not tell.
  assert.deepEqual(lines.slice(0, 4), ["Pop $0", "Pop $1", '${If} $0 == "3"', 'MessageBox MB_ICONSTOP "Close ${NAME} before uninstalling it."']);
});

const powershell = process.platform === "win32" ? "powershell.exe" : "pwsh";
const noPowershell = spawnSync(powershell, ["-NoProfile", "-Command", "exit 0"]).status !== 0;

test("the running-copy check tells this copy, another copy and a failed probe apart", { skip: noPowershell && `${powershell} is not installed` }, () => {
  for (const [section, envVar] of [["Install", "PITEX_INSTALL_EXE"], ["Uninstall", "PITEX_UNINSTALL_EXE"]]) {
    const script = runningCopyCheck(section, envVar).command.match(/-Command "(.*)"$/)[1];
    const { [envVar]: ignored, ...environment } = process.env;
    const check = (processes, exe = executable) =>
      spawnSync(powershell, ["-NoProfile", "-Command", `function Get-CimInstance { ${processes} }; ${script}`], {
        env: exe === null ? environment : { ...environment, [envVar]: exe },
      }).status;
    const listed = (...paths) =>
      paths.map((path) => `[pscustomobject]@{ ExecutablePath = ${path === null ? "$null" : `'${path.replaceAll("'", "''")}'`} }`).join("; ");
    assert.equal(check(listed(null)), 0, "closed");
    assert.equal(check(listed(null, "C:\\Other copy\\bin\\pitex-nightly.exe")), 0, "another copy");
    assert.equal(check(listed(null, executable)), 3, "this copy");
    assert.equal(check("throw 'WMI is unavailable'"), 1, "probe failure");
    assert.equal(check(listed(null), null), 2, "no executable to look for");
  }
});

test("a portable upgrade restores the old bundle if launch fails and prunes only on success", { skip: noPowershell }, () => {
  const root = mkdtempSync(join(tmpdir(), "pitex portable ' "));
  const install = join(root, "install");
  const bundle = join(root, "bundle");
  for (const [folder, version, dll] of [[install, "old", "old.dll"], [bundle, "new", "new.dll"]]) {
    mkdirSync(join(folder, "bin"), { recursive: true });
    writeFileSync(join(folder, "bin", "pitex.exe"), version);
    writeFileSync(join(folder, "bin", dll), version);
    writeFileSync(join(folder, "installed-files.txt"), "bin/pitex.exe\nbin/" + dll + "\n");
  }
  writeFileSync(join(install, "notes"), "keep");
  const script = fileURLToPath(new URL("update-portable.ps1", import.meta.url));
  for (const fail of [true, false]) {
    const launch = fail ? "throw 'launch failed'" : "";
    const result = spawnSync(powershell, ["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-Command",
      ". $env:SCRIPT; Install-PortableBundle $env:INSTALL $env:BUNDLE pitex.exe { " + launch + " }"],
      { env: { ...process.env, SCRIPT: script, INSTALL: install, BUNDLE: bundle } });
    assert.equal(result.status, fail ? 1 : 0, String(result.stderr));
    if (fail) assert.match(String(result.stderr), /launch failed/);
    assert.equal(readFileSync(join(install, "bin", "pitex.exe"), "utf8"), fail ? "old" : "new");
    assert.equal(existsSync(join(install, "bin", "old.dll")), fail);
    assert.equal(existsSync(join(install, "bin", "new.dll")), !fail);
    assert.equal(readFileSync(join(install, "notes"), "utf8"), "keep");
  }
});

test("an upgrade deletes only the files the installed bundle listed and this one dropped", () => {
  const lines = readFileSync(new URL("pitex.nsi", import.meta.url), "utf8").split("\n").map((line) => line.trim());
  const at = lines.findIndex((line) => line.startsWith("nsExec::ExecToStack") && line.includes("PITEX_NEW_LIST"));
  const fileAt = lines.findIndex((line) => line.startsWith("File /r "));
  const runningAt = lines.findIndex((line) => line.includes("PITEX_INSTALL_EXE"));
  assert.ok(runningAt < at && at < fileAt, "the prune runs after the running-copy check and before File /r");
  const call = nsisArguments(lines[at]);
  assert.equal(call.length, 2, `nsExec receives one command line: ${JSON.stringify(call)}`);
  const command = nsisValue(call[1], { INSTDIR: instdir });
  assert.equal(command.includes("O'Brien"), false, "paths reach PowerShell as data");
  if (noPowershell) return;
  const root = mkdtempSync(join(tmpdir(), "pitex-prune-"));
  const install = join(root, "install");
  mkdirSync(join(install, "lib"), { recursive: true });
  for (const name of ["lib/old.dll", "lib/kept.dll", "notes.txt"]) writeFileSync(join(install, name), "x");
  writeFileSync(join(root, "outside.txt"), "x");
  writeFileSync(join(install, "installed-files.txt"), "lib/old.dll\nlib/kept.dll\n../outside.txt\n");
  writeFileSync(join(root, "new-list.txt"), "lib/kept.dll\n");
  const script = command.match(/-Command "(.*)"$/)[1];
  const result = spawnSync(powershell, ["-NoProfile", "-Command", script], {
    env: { ...process.env, PITEX_INSTALL_DIR: install, PITEX_NEW_LIST: join(root, "new-list.txt") },
  });
  assert.equal(result.status, 0, String(result.stderr));
  assert.equal(String(result.stderr).trim(), "", "the prune raises no PowerShell error");
  assert.equal(existsSync(join(install, "lib/old.dll")), false);
  assert.ok(existsSync(join(install, "lib/kept.dll")));
  assert.ok(existsSync(join(install, "notes.txt")));
  assert.ok(existsSync(join(root, "outside.txt")));
});

test("uninstall removes uninstall.exe before the file list empties the install folder", () => {
  // R9W-16: the list ends with RMDir "$INSTDIR", which removes only an
  // empty folder, so uninstall.exe must already be gone by then.
  const lines = readFileSync(new URL("pitex.nsi", import.meta.url), "utf8").split("\n").map((line) => line.trim());
  const remove = lines.indexOf('Delete "$INSTDIR\\uninstall.exe"');
  const list = lines.indexOf('!include "uninstall-files.nsh"');
  assert.ok(remove >= 0 && list >= 0, "both lines are in pitex.nsi");
  assert.ok(remove < list, "uninstall.exe is deleted before the file list runs");
});

test("the bundle ships GLib's spawn helper beside the GLib DLL", () => {
  // R9W-03: GIO starts a desktop program (default app, web link) through
  // gspawn-win64-helper.exe; outside MSYS2 only the bundle can provide it.
  const build = readFileSync(new URL("build.sh", import.meta.url), "utf8");
  assert.match(build, /cp "\$PREFIX\/bin\/gspawn-win64-helper\.exe" "\$PREFIX\/bin\/gspawn-win64-helper-console\.exe" "\$BIN\/"/);
  const release = readFileSync(new URL("../.github/workflows/release.yml", import.meta.url), "utf8");
  assert.match(release, /bin\\gspawn-win64-helper\.exe/);
});
