#!/usr/bin/env node
// Exercise the real audit with large macOS symbol tables and unsafe fixtures.
import assert from 'node:assert/strict';
import { mkdtemp, mkdir, writeFile, rm } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join, resolve, dirname } from 'node:path';
import { fileURLToPath } from 'node:url';
import { spawnSync } from 'node:child_process';

const root = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const work = await mkdtemp(join(tmpdir(), 'pitex-linkage-audit-'));
try {
  const commands = join(work, 'commands'), helpers = join(work, 'helpers');
  await mkdir(commands); await mkdir(helpers);
  const executable = (path, source) => writeFile(path, source, { mode: 0o755 });
  for (const name of ['pitex-preview', 'pitex-preview-xetex']) await executable(join(helpers, name), '#!/bin/sh\nexit 0\n');
  await executable(join(commands, 'cargo'), '#!/bin/sh\nexit 0\n');
  await executable(join(commands, 'uname'), '#!/bin/sh\nprintf "%s\\n" "${PITEX_AUDIT_OS:-Darwin}"\n');
  await executable(join(commands, 'dpkg'), '#!/bin/sh\nexit 1\n');
  await executable(join(commands, 'ldd'), `#!/bin/sh
printf "\\tlibc.so.6 => /lib/x86_64-linux-gnu/libc.so.6 (0x00007f0000000000)\\n"
if [ "$PITEX_AUDIT_CASE" = linux-forbidden-library ]; then
  printf "\\tlibmupdf.so => /usr/lib/libmupdf.so (0x00007f0000001000)\\n"
fi
`);
  await executable(join(commands, 'otool'), `#!/bin/sh
printf "%s:\\n\\t/usr/lib/libSystem.B.dylib (compatibility version 1.0.0)\\n" "$2"
case "$PITEX_AUDIT_CASE" in
  forbidden-library)
    printf "\\t@loader_path/libmupdf.dylib (compatibility version 1.0.0)\\n"
    ;;
  forbidden-rpath)
    printf "\\t@rpath/libmupdf.dylib (compatibility version 1.0.0)\\n"
    ;;
  forbidden-relative)
    printf "\\tlibmupdf.dylib (compatibility version 1.0.0)\\n"
    ;;
  forbidden-spaced-path)
    printf "\\t/Applications/Pitex Nightly.app/Contents/Helpers/libmupdf.dylib (compatibility version 1.0.0)\\n"
    ;;
esac
`);
  await executable(join(commands, 'nm'), `#!/usr/bin/env node
const fixture = process.env.PITEX_AUDIT_CASE;
const args = process.argv.slice(2);
if (process.env.PITEX_AUDIT_OS === 'Linux') {
  if (args.includes('-C') && args.includes('--defined-only')) {
    if (fixture === 'linux-stripped') {
      console.error('nm: ' + args.at(-1) + ': no symbols');
      process.exit(0);
    }
    if (fixture === 'linux-nm-error') {
      console.error('nm: ' + args.at(-1) + ': file format not recognized');
      process.exit(1);
    }
    if (fixture === 'linux-defined-renderer') console.log('0000000000000000 T fz_render');
    console.log('0000000000000000 T main');
  } else if (args.includes('-D') && args.includes('--defined-only')) {
    if (fixture === 'linux-defined-dynsym') console.log('0000000000000000 T TECkit_ConvertBuffer');
  } else if (args.includes('-D') && args.includes('--undefined-only')) {
    if (fixture !== 'linux-missing-import') console.log('                 U TECkit_ConvertBuffer');
  }
} else if (args[0] === '-gu') {
  if (fixture !== 'missing-import') console.log('                 U _TECkit_ConvertBuffer');
  for (let i = 0; i < 20000; i++) console.log('                 U _external_symbol_' + i);
} else {
  if (fixture === 'defined-teckit') console.log('0000000000000000 T _TECkit_ConvertBuffer');
  if (fixture === 'defined-renderer') console.log('0000000000000000 T _fz_render');
  for (let i = 0; i < 20000; i++) console.log('0000000000000000 T _local_symbol_' + i);
}
`);
  const cases = [
    ['Darwin', 'valid', null],
    ['Darwin', 'missing-import', 'does not import TECkit_ConvertBuffer'],
    ['Darwin', 'defined-teckit', 'defines TECkit symbols'],
    ['Darwin', 'defined-renderer', 'defines MuPDF/xdvipdfmx symbols'],
    ['Darwin', 'forbidden-library', 'links a forbidden library'],
    ['Darwin', 'forbidden-rpath', 'links a forbidden library'],
    ['Darwin', 'forbidden-relative', 'links a forbidden library'],
    ['Darwin', 'forbidden-spaced-path', 'links a forbidden library'],
    ['Linux', 'linux-valid', null],
    ['Linux', 'linux-stripped', 'no readable symbol table'],
    ['Linux', 'linux-nm-error', 'failed to read symbol table'],
    ['Linux', 'linux-defined-dynsym', 'defines TECkit symbols'],
    ['Linux', 'linux-defined-renderer', 'defines MuPDF/xdvipdfmx symbols'],
    ['Linux', 'linux-missing-import', 'does not import TECkit_ConvertBuffer'],
    ['Linux', 'linux-forbidden-library', 'links a forbidden library'],
  ];
  for (const [os, fixture, expected] of cases) {
    const result = spawnSync('bash', [join(root, 'PreviewEngine/tools/audit-linkage.sh'), helpers], {
      env: { ...process.env, PATH: commands + ':' + process.env.PATH, PITEX_AUDIT_OS: os, PITEX_AUDIT_CASE: fixture },
      encoding: 'utf8', timeout: 30000, maxBuffer: 5_000_000,
    });
    assert.ifError(result.error);
    if (expected === null) assert.equal(result.status, 0, result.stdout + result.stderr);
    else { assert.equal(result.status, 1, result.stdout + result.stderr); assert.ok(result.stdout.includes(expected), fixture); }
    assert.ok(!result.stderr.includes('Broken pipe'), fixture);
  }
} finally { await rm(work, { recursive: true, force: true }); }
console.log('PASS linkage audit accepts large symbol tables and rejects stripped binaries, missing imports, static TECkit, renderer symbols, and forbidden/rpath/relative/spaced libraries');
