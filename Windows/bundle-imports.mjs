// Fails when a program or DLL of the finished bundle needs a DLL that is
// neither in it nor part of Windows: such a bundle starts on the build machine
// and stops with "vulkan-1.dll was not found" on a user's (R12W-01).
//
//   node Windows/bundle-imports.mjs <bundle-dir>
//
// Delay-loaded imports count as well: Windows looks for those at the first
// call, and a missing one ends the process there. A library that can do without
// a DLL loads it by name itself, which leaves no import to report.

import fs from "node:fs";
import path from "node:path";

// Part of every Windows 10 1809 and later. That a file is in this machine's
// System32 proves nothing: programs install DLLs there, as graphics drivers do
// with vulkan-1.dll.
const WINDOWS = new Set(`
advapi32 avrt bcrypt bcryptprimitives cfgmgr32 combase comctl32 comdlg32 crypt32 cryptbase d2d1 d3d11 d3d12 d3d9
d3dcompiler_47 dbghelp dcomp dnsapi dwmapi dwrite dxgi gdi32 gdiplus hid imm32 iphlpapi kernel32 msimg32 msvcrt
mswsock ncrypt netapi32 ntdll ole32 oleacc oleaut32 opengl32 powrprof propsys psapi rpcrt4 secur32 setupapi shcore
shell32 shlwapi ucrtbase user32 userenv usp10 uxtheme version winhttp wininet winmm winspool.drv wldap32 ws2_32
wtsapi32
`.trim().split(/\s+/));

export const isWindowsDll = (name) =>
  /^(api|ext)-ms-/.test(name) || WINDOWS.has(name.replace(/\.dll$/, ""));

// The DLL names a PE image imports, in lower case.
export function importsOf(image) {
  const header = image.readUInt32LE(0x3c);
  if (image.toString("latin1", 0, 2) !== "MZ" || image.toString("latin1", header, header + 4) !== "PE\0\0") {
    throw new Error("not a Windows program or DLL");
  }
  const optional = header + 24;
  const sections = Array.from({ length: image.readUInt16LE(header + 6) }, (_, index) => {
    const at = optional + image.readUInt16LE(header + 20) + index * 40;
    return { size: image.readUInt32LE(at + 16), address: image.readUInt32LE(at + 12), offset: image.readUInt32LE(at + 20) };
  });
  const offsetOf = (address) => {
    const section = sections.find((s) => address >= s.address && address < s.address + s.size);
    if (!section) throw new Error(`no section holds address ${address}`);
    return address - section.address + section.offset;
  };
  const directories = optional + (image.readUInt16LE(optional) === 0x20b ? 112 : 96);
  const names = new Set();
  // [directory, entry size, offset of the DLL name's address in an entry]
  for (const [directory, size, name] of [[1, 20, 12], [13, 32, 4]]) {
    if (directory >= image.readUInt32LE(directories - 4)) continue;
    const table = image.readUInt32LE(directories + directory * 8);
    if (table === 0) continue;
    for (let entry = offsetOf(table); image.readUInt32LE(entry + name) !== 0; entry += size) {
      const start = offsetOf(image.readUInt32LE(entry + name));
      names.add(image.toString("latin1", start, image.indexOf(0, start)).toLowerCase());
    }
  }
  return [...names];
}

// `needs` maps each program and DLL (path in the bundle, with "/") to the
// names it imports. Windows looks for those beside the program, so in `bin`.
export function missingImports(needs) {
  const inBundle = new Set([...needs.keys()].map((file) => file.toLowerCase()));
  const missing = new Map();
  for (const [file, names] of needs) {
    for (const name of names) {
      if (inBundle.has(`bin/${name}`) || isWindowsDll(name)) continue;
      missing.set(name, [...(missing.get(name) ?? []), file]);
    }
  }
  return missing;
}

export function bundleImports(root) {
  const files = fs.readdirSync(root, { recursive: true }).filter((file) => /\.(exe|dll)$/i.test(file));
  return new Map(files.map((file) => [file.replaceAll("\\", "/"), importsOf(fs.readFileSync(path.join(root, file)))]));
}

const invoked = process.argv[1]?.replaceAll("\\", "/").endsWith("/bundle-imports.mjs");
if (invoked) {
  const root = process.argv[2];
  if (!root) {
    console.error("usage: node bundle-imports.mjs <bundle-dir>");
    process.exit(2);
  }
  const needs = bundleImports(root);
  const missing = missingImports(needs);
  for (const [name, files] of missing) {
    console.error(`error: ${name} is neither in the bundle nor part of Windows; needed by ${files.join(", ")}`);
  }
  if (missing.size > 0) process.exit(1);
  if (needs.size === 0) throw new Error(`no programs or DLLs in ${root}`);
  console.log(`${needs.size} programs and DLLs find every DLL they import`);
}
