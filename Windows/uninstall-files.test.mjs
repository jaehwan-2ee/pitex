import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { existsSync, mkdtempSync, mkdirSync, readFileSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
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
const bindir = `${instdir}\\bin`;
const executable = `${bindir}\\pitex-nightly.exe`;
const resolvedPowerShell = "C:\\Windows\\Sysnative\\WindowsPowerShell\\v1.0\\powershell.exe";

function runningCopyCheck(section, envVar) {
  const lines = readFileSync(new URL("pitex.nsi", import.meta.url), "utf8").split("\n").map((line) => line.trim());
  const sectionStart = lines.findIndex((line) => line === `Section "${section}"`);
  assert.ok(sectionStart >= 0, `missing Section "${section}"`);
  const sectionEnd = lines.findIndex((line, index) => index > sectionStart && line === "SectionEnd");
  assert.ok(sectionEnd > sectionStart, `missing SectionEnd for "${section}"`);
  const sectionLines = lines.slice(sectionStart, sectionEnd);
  const at = sectionLines.findIndex((line) => line.startsWith("nsExec::ExecToStack"));
  assert.ok(at >= 4, `missing nsExec::ExecToStack in Section "${section}"`);
  const variables = { INSTDIR: instdir, BINARY: "pitex-nightly.exe", R0: resolvedPowerShell };
  const call = nsisArguments(sectionLines[at]);
  assert.equal(call.length, 2, `nsExec receives one command line: ${JSON.stringify(call)}`);
  const command = nsisValue(call[1], variables);
  assert.ok(command.length < 950, `command too close to NSIS 1024-char limit (${command.length})`);
  assert.equal(sectionLines[at - 4], '${If} ${FileExists} "$INSTDIR\\bin\\*.*"');
  assert.equal(sectionLines[at - 3], "!insertmacro ResolvePowerShell $R0");
  assert.deepEqual(nsisArguments(sectionLines[at - 1]), [
    "System::Call",
    `kernel32::SetEnvironmentVariable(t "${envVar}", t r0)`,
  ]);
  const [copy, register, value] = nsisArguments(sectionLines[at - 2]);
  assert.deepEqual([copy, register, nsisValue(value, variables)], ["StrCpy", "$0", bindir]);
  return { command, lines: sectionLines.slice(at + 1, at + 7), sectionLines, at };
}

test("R14W-11: pitex.nsi resolves PowerShell explicitly and never invokes unqualified powershell", () => {
  const nsi = readFileSync(new URL("pitex.nsi", import.meta.url), "utf8");
  assert.match(
    nsi,
    /!macro ResolvePowerShell OUT[\s\S]*\$\{If\} \$\{FileExists\} "\$WINDIR\\Sysnative\\WindowsPowerShell\\v1\.0\\powershell\.exe"[\s\S]*StrCpy \$\{OUT\} "\$WINDIR\\Sysnative\\WindowsPowerShell\\v1\.0\\powershell\.exe"[\s\S]*\$\{Else\}[\s\S]*StrCpy \$\{OUT\} "\$SYSDIR\\WindowsPowerShell\\v1\.0\\powershell\.exe"/,
  );
  const execLines = nsi
    .split("\n")
    .map((line) => line.trim())
    .filter((line) => line.startsWith("nsExec::ExecToStack"));
  assert.equal(execLines.length, 3, "expected install check, upgrade prune, and uninstall check");
  for (const line of execLines) {
    const args = nsisArguments(line);
    assert.equal(args.length, 2);
    assert.ok(
      args[1].startsWith('"$R0" -NoProfile -Command '),
      `nsExec must invoke resolved "$R0", not bare powershell: ${line}`,
    );
    assert.equal(/\bpowershell\b/i.test(args[1]), false, `unqualified powershell in: ${line}`);
  }
});

test("R14W-20: install refuses to overwrite files when any executable under bin is running", () => {
  const { command, lines, sectionLines, at } = runningCopyCheck("Install", "PITEX_INSTALL_BIN");
  const fileAt = sectionLines.findIndex((line) => line.startsWith("File /r "));
  assert.ok(fileAt > at, "running-copy check must run before File /r");
  assert.equal(
    command,
    `"${resolvedPowerShell}" -NoProfile -Command "if (-not $env:PITEX_INSTALL_BIN) { exit 2 }; ` +
      "$dir = $env:PITEX_INSTALL_BIN.Replace([char]47, [char]92).TrimEnd([char]92) + [char]92; " +
      "if (Get-CimInstance Win32_Process -ErrorAction Stop | Where-Object { $_.ExecutablePath -and $_.ExecutablePath.Replace([char]47, [char]92).StartsWith($dir, [StringComparison]::OrdinalIgnoreCase) }) { exit 3 }; " +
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

test("R14W-20: an indeterminate process check fails closed in /S while interactive setup can proceed after confirmation", () => {
  const { sectionLines, at } = runningCopyCheck("Install", "PITEX_INSTALL_BIN");
  const reject = sectionLines.indexOf('${ElseIf} $0 != "0"');
  assert.equal(reject, at + 7);
  assert.match(
    sectionLines[reject + 1],
    /^MessageBox MB_OKCANCEL\|MB_ICONEXCLAMATION .*\/SD IDCANCEL IDOK installChecked$/,
  );
  assert.deepEqual(sectionLines.slice(reject + 2, reject + 7), [
    "SetErrorLevel 1",
    "Quit",
    "${EndIf}",
    "${EndIf}",
    "installChecked:",
  ]);
  assert.ok(sectionLines.findIndex((line) => line.startsWith("File /r ")) > reject + 6);
  assert.ok(sectionLines.findIndex((line) => line.includes("PITEX_NEW_LIST")) > reject + 6);
});

test("uninstall hands its bin folder to the running-copy check as data, never as script text", () => {
  const { command, lines } = runningCopyCheck("Uninstall", "PITEX_UNINSTALL_BIN");
  assert.equal(
    command,
    `"${resolvedPowerShell}" -NoProfile -Command "if (-not $env:PITEX_UNINSTALL_BIN) { exit 2 }; ` +
      "$dir = $env:PITEX_UNINSTALL_BIN.Replace([char]47, [char]92).TrimEnd([char]92) + [char]92; " +
      "if (Get-CimInstance Win32_Process -ErrorAction Stop | Where-Object { $_.ExecutablePath -and $_.ExecutablePath.Replace([char]47, [char]92).StartsWith($dir, [StringComparison]::OrdinalIgnoreCase) }) { exit 3 }; " +
      'exit 0"',
  );
  assert.equal(command.includes("O'Brien"), false);
  // Only exit code 3 means a live copy; any other failure is a probe that could not tell.
  assert.deepEqual(lines.slice(0, 4), ["Pop $0", "Pop $1", '${If} $0 == "3"', 'MessageBox MB_ICONSTOP "Close ${NAME} before uninstalling it."']);
});

const powershell = process.platform === "win32" ? "powershell.exe" : "pwsh";
const noPowershell = spawnSync(powershell, ["-NoProfile", "-Command", "exit 0"]).status !== 0;

test("the running-copy check catches main and helper executables under bin, ignores sibling folders and detects probe failures", { skip: noPowershell && `${powershell} is not installed` }, () => {
  for (const [section, envVar] of [["Install", "PITEX_INSTALL_BIN"], ["Uninstall", "PITEX_UNINSTALL_BIN"]]) {
    const script = runningCopyCheck(section, envVar).command.match(/-Command "(.*)"$/)[1];
    const { [envVar]: ignored, ...environment } = process.env;
    const check = (processes, dir = bindir) =>
      spawnSync(powershell, ["-NoProfile", "-Command", `function Get-CimInstance { ${processes} }; ${script}`], {
        env: dir === null ? environment : { ...environment, [envVar]: dir },
      }).status;
    const listed = (...paths) =>
      paths.map((path) => `[pscustomobject]@{ ExecutablePath = ${path === null ? "$null" : `'${path.replaceAll("'", "''")}'`} }`).join("; ");
    assert.equal(check(listed(null)), 0, "closed");
    assert.equal(check(listed(null, "C:\\Other copy\\bin\\pitex-nightly.exe")), 0, "another copy");
    assert.equal(check(listed(null, `${instdir}\\bin2\\pitex-nightly.exe`)), 0, "sibling bin2 prefix");
    assert.equal(check(listed(null, executable)), 3, "main exe");
    assert.equal(check(listed(null, `${bindir}\\pitex-preview.exe`)), 3, "preview helper");
    assert.equal(check(listed(null, `${bindir}\\gspawn-win64-helper.exe`)), 3, "gspawn helper");
    assert.equal(check(listed(null, `${bindir.toUpperCase()}\\PITEX-PREVIEW.EXE`)), 3, "case-insensitive match");
    assert.equal(check("throw 'WMI is unavailable'"), 1, "probe failure");
    assert.equal(check(listed(null), null), 2, "no bin dir to look for");
  }
});

test("a portable upgrade restores the old bundle if launch fails and prunes only on success", { skip: noPowershell }, () => {
  const root = mkdtempSync(join(tmpdir(), "pitex portable ' "));
  try {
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
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
});

test("R14W-12: upgrade snapshots old-installed-files.txt before File /r and prunes obsolete files and empty dirs only after File /r succeeds", () => {
  const lines = readFileSync(new URL("pitex.nsi", import.meta.url), "utf8").split("\n").map((line) => line.trim());
  const runningAt = lines.findIndex((line) => line.includes("PITEX_INSTALL_BIN"));
  const copyOldAt = lines.findIndex((line) => line.includes("old-installed-files.txt") && line.startsWith("StrCpy"));
  const fileAt = lines.findIndex((line) => line.startsWith("File /r "));
  const errorsAt = lines.findIndex((line, i) => i > fileAt && line === "${If} ${Errors}");
  const quitOnErrorAt = lines.findIndex((line, i) => i > errorsAt && line === "Quit");
  const pruneGuardAt = lines.findIndex((line, i) => i > quitOnErrorAt && line === '${If} ${FileExists} "$PLUGINSDIR\\old-installed-files.txt"');
  const at = lines.findIndex((line) => line.startsWith("nsExec::ExecToStack") && line.includes("PITEX_NEW_LIST"));
  assert.ok(runningAt >= 0 && copyOldAt > runningAt && fileAt > copyOldAt, "snapshot old-installed-files.txt before File /r");
  assert.ok(errorsAt > fileAt && quitOnErrorAt > errorsAt, "check ${Errors} and Quit immediately after File /r");
  assert.ok(pruneGuardAt > quitOnErrorAt && at > pruneGuardAt, "prune runs only after File /r succeeds");
  assert.equal(lines[pruneGuardAt + 1], "!insertmacro ResolvePowerShell $R0");
  const call = nsisArguments(lines[at]);
  assert.equal(call.length, 2, `nsExec receives one command line: ${JSON.stringify(call)}`);
  const command = nsisValue(call[1], { INSTDIR: instdir, R0: resolvedPowerShell });
  assert.ok(command.length < 950, `prune command too close to NSIS 1024-char limit (${command.length})`);
  assert.equal(command.includes("O'Brien"), false, "paths reach PowerShell as data");
  assert.match(command, /\[IO\.Directory\]::Delete\(/, "prune removes resulting empty directories");
  if (noPowershell) return;
  const root = mkdtempSync(join(tmpdir(), "pitex-prune-"));
  try {
    const install = join(root, "install");
    mkdirSync(join(install, "lib", "dropped", "nested"), { recursive: true });
    mkdirSync(join(install, "lib", "user-dir"), { recursive: true });
    for (const name of ["lib/old.dll", "lib/dropped/nested/gone.dll", "lib/kept.dll", "lib/user-dir/keep.txt", "notes.txt"]) {
      writeFileSync(join(install, name), "x");
    }
    writeFileSync(join(root, "outside.txt"), "x");
    writeFileSync(join(root, "old-list.txt"), "lib/old.dll\nlib/dropped/nested/gone.dll\nlib/kept.dll\n../outside.txt\n");
    writeFileSync(join(install, "installed-files.txt"), "lib/kept.dll\n");
    const script = command.match(/-Command "(.*)"$/)[1];
    const result = spawnSync(powershell, ["-NoProfile", "-Command", script], {
      env: {
        ...process.env,
        PITEX_INSTALL_DIR: install,
        PITEX_OLD_LIST: join(root, "old-list.txt"),
        PITEX_NEW_LIST: join(install, "installed-files.txt"),
      },
    });
    assert.equal(result.status, 0, String(result.stderr));
    assert.equal(String(result.stderr).trim(), "", "the prune raises no PowerShell error");
    assert.equal(existsSync(join(install, "lib/old.dll")), false);
    assert.equal(existsSync(join(install, "lib/dropped/nested/gone.dll")), false);
    assert.equal(existsSync(join(install, "lib/dropped/nested")), false, "empty nested dir pruned");
    assert.equal(existsSync(join(install, "lib/dropped")), false, "empty parent dir pruned");
    assert.ok(existsSync(join(install, "lib/kept.dll")));
    assert.ok(existsSync(join(install, "lib/user-dir/keep.txt")));
    assert.ok(existsSync(join(install, "notes.txt")));
    assert.ok(existsSync(join(root, "outside.txt")));
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
});

test("R14W-29: pitex.nsi fails the build if uninstall-files.mjs exits non-zero", () => {
  const nsi = readFileSync(new URL("pitex.nsi", import.meta.url), "utf8");
  assert.match(
    nsi,
    /^!system 'node uninstall-files\.mjs "dist\\\$\{ZIPROOT\}" > uninstall-files\.nsh' = 0$/m,
  );
});

test("R14W-17: pitex-windows embeds a UTF-8 activeCodePage manifest alongside the icon resource", () => {
  const manifest = readFileSync(new URL("crates/pitex-windows/pitex.manifest", import.meta.url), "utf8");
  assert.match(manifest, /^<\?xml version="1\.0" encoding="UTF-8" standalone="yes"\?>/);
  assert.match(manifest, /<assembly manifestVersion="1\.0" xmlns="urn:schemas-microsoft-com:asm\.v1">/);
  assert.match(
    manifest,
    /<activeCodePage xmlns="http:\/\/schemas\.microsoft\.com\/SMI\/2019\/WindowsSettings">UTF-8<\/activeCodePage>/,
  );
  assert.match(manifest, /<\/assembly>\s*$/);
  const buildRs = readFileSync(new URL("crates/pitex-windows/build.rs", import.meta.url), "utf8");
  assert.match(buildRs, /cargo:rerun-if-changed=pitex\.manifest/);
  assert.match(buildRs, /1 ICON \\"\{\}\\"/);
  assert.match(buildRs, /1 24 \\"\{\}\\"/);
});

test("R14W-21: update-portable.ps1 tolerates transient Remove-Item locks with retries and SilentlyContinue", () => {
  const ps1 = readFileSync(new URL("update-portable.ps1", import.meta.url), "utf8");
  const removeCalls = [...ps1.matchAll(/Remove-Item[^\r\n]*/g)].map((m) => m[0]);
  assert.ok(removeCalls.length >= 2, "expected rollback and post-launch Remove-Item calls");
  for (const call of removeCalls) {
    assert.match(call, /-ErrorAction SilentlyContinue/, `Remove-Item must ignore transient lock errors: ${call}`);
  }
  assert.match(ps1, /for\s*\(\$attempt\s*=\s*0[\s\S]*Remove-Item[\s\S]*Start-Sleep\s+-Milliseconds/);
});

test("R14W-46: uninstall-files handles non-normalized roots without truncating relative paths", () => {
  const root = mkdtempSync(join(tmpdir(), "pitex-uninstall-rel-"));
  const cli = fileURLToPath(new URL("uninstall-files.mjs", import.meta.url));
  try {
    const nestedRoot = join(root, "dist", "pitex");
    mkdirSync(join(nestedRoot, "bin"), { recursive: true });
    writeFileSync(join(nestedRoot, "bin", "pitex.exe"), "exe");
    const run = spawnSync(process.execPath, [cli, "./dist/pitex"], { cwd: root, encoding: "utf8" });
    assert.equal(run.status, 0, run.stderr);
    assert.equal(
      run.stdout,
      'Delete "$INSTDIR\\bin\\pitex.exe"\nRMDir "$INSTDIR\\bin"\nRMDir "$INSTDIR"\n',
    );
    for (const variant of [`${nestedRoot}//`, join(nestedRoot, ".")]) {
      const { files, dirs } = installedTree(variant);
      assert.deepEqual(files, [join("bin", "pitex.exe")], `bad files for ${variant}`);
      assert.deepEqual(dirs, ["bin"], `bad dirs for ${variant}`);
    }
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
});

test("R14W-47: build.sh bundles fonts.conf with Fontconfig Windows path tokens", () => {
  const build = readFileSync(new URL("build.sh", import.meta.url), "utf8");
  assert.match(build, /<dir>WINDOWSFONTDIR<\/dir>/);
  assert.match(build, /<dir>WINDOWSUSERFONTDIR<\/dir>/);
  assert.match(build, /<cachedir>LOCAL_APPDATA_FONTCONFIG_CACHE<\/cachedir>/);
  assert.equal(build.includes("C:/Windows/Fonts"), false);
  assert.equal(build.includes("~/AppData/Local/Microsoft/Windows/Fonts"), false);
  assert.equal(build.includes("~/.cache/fontconfig"), false);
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
