import test from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { spawnSync } from "node:child_process";
import { fileURLToPath } from "node:url";
import { importsOf } from "./bundle-imports.mjs";

const audit = fileURLToPath(new URL("./bundle-imports.mjs", import.meta.url));

// A 64-bit image whose one section, at address 0x1000 and file offset 0x200,
// holds the import tables and the names.
function image({ imports = [], delayed = [] }) {
  const file = Buffer.alloc(0x2000);
  file.write("MZ", 0);
  file.writeUInt32LE(0x40, 0x3c);
  file.write("PE\0\0", 0x40, "latin1");
  file.writeUInt16LE(1, 0x46); // sections
  file.writeUInt16LE(240, 0x54); // size of the optional header
  const optional = 0x58;
  file.writeUInt16LE(0x20b, optional);
  file.writeUInt32LE(16, optional + 108); // directories
  const section = optional + 240;
  file.writeUInt32LE(0x1000, section + 12);
  file.writeUInt32LE(0x1e00, section + 16);
  file.writeUInt32LE(0x200, section + 20);
  let text = 0x1000;
  const table = (names, directory, start, size, field) => {
    if (names.length === 0) return;
    file.writeUInt32LE(0xe00 + start, optional + 112 + directory * 8);
    names.forEach((name, index) => {
      file.writeUInt32LE(text + 0xe00, start + index * size + field);
      text += file.write(`${name}\0`, text, "latin1");
    });
  };
  table(imports, 1, 0x200, 20, 12);
  table(delayed, 13, 0x800, 32, 4);
  return file;
}

function run(files) {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), "pitex-imports-"));
  try {
    for (const [name, contents] of Object.entries(files)) {
      fs.mkdirSync(path.dirname(path.join(root, name)), { recursive: true });
      fs.writeFileSync(path.join(root, name), image(contents));
    }
    const { status, stdout, stderr } = spawnSync(process.execPath, [audit, root], { encoding: "utf8" });
    return { status, output: stdout + stderr };
  } finally {
    fs.rmSync(root, { recursive: true, force: true });
  }
}

test("normal and delay-load imports are read", () => {
  assert.deepEqual(importsOf(image({ imports: ["KERNEL32.dll", "libgtk-4-1.dll"], delayed: ["Late.dll"] })), [
    "kernel32.dll",
    "libgtk-4-1.dll",
    "late.dll",
  ]);
});

test("a bundle that finds every DLL passes", () => {
  const { status, output } = run({
    "bin/pitex.exe": { imports: ["KERNEL32.dll", "api-ms-win-crt-runtime-l1-1-0.dll", "LibGTK-4-1.dll"] },
    "bin/libgtk-4-1.dll": { imports: ["vulkan-1.dll", "WINSPOOL.DRV"], delayed: ["d3d12.dll"] },
    "bin/vulkan-1.dll": { imports: ["cfgmgr32.dll"] },
  });
  assert.equal(status, 0, output);
});

test("R12W-01: a DLL that only some machines have is named", () => {
  const { status, output } = run({
    "bin/pitex.exe": { imports: ["libgtk-4-1.dll"], delayed: ["late.dll"] },
    "bin/libgtk-4-1.dll": { imports: ["KERNEL32.dll", "vulkan-1.dll"] },
    "lib/enchant-2/enchant_hunspell.dll": { imports: ["libhunspell-1.7-0.dll"] },
    // Beside a module is not where Windows looks for what it imports.
    "lib/enchant-2/libhunspell-1.7-0.dll": {},
  });
  assert.equal(status, 1);
  assert.deepEqual([...output.matchAll(/^error: (\S+) .* needed by (.*)$/gm)].map((match) => match.slice(1)).sort(), [
    ["late.dll", "bin/pitex.exe"],
    ["libhunspell-1.7-0.dll", "lib/enchant-2/enchant_hunspell.dll"],
    ["vulkan-1.dll", "bin/libgtk-4-1.dll"],
  ]);
});
