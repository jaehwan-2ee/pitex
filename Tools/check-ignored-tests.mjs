#!/usr/bin/env node
// Every #[ignore] Rust test must be selected by a `cargo test ... -- --ignored`
// command in a workflow that runs on pull requests, or be listed in MANUAL with
// the reason it cannot run there. Selection follows libtest: a test runs when a
// filter is a substring of its path (`module::test`), or equals it with --exact.
// Usage: node Tools/check-ignored-tests.mjs [--root DIR] [--self-test]
import assert from 'node:assert/strict';
import { existsSync, readFileSync, readdirSync } from 'node:fs';
import { dirname, join, posix, relative, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const rootArg = process.argv.indexOf('--root');
const SELF_TEST_ONLY = process.argv.includes('--self-test');
const ROOT = rootArg > 0 ? resolve(process.argv[rootArg + 1]) : resolve(dirname(fileURLToPath(import.meta.url)), '..');

// `package target path` -> why no pull-request workflow runs it.
const MANUAL = {
  'remote-core test:remote_core pull_perf_large_tree': 'measurement only (prints timings, asserts nothing) over a 900 MiB tree; the idle-pull rehash guard is the unignored pull_rehashes_only_changed_remote_files',
  'pitex-shell lib agent::pi_installer::tests::pinned_node_runs_the_agent_install_without_a_system_runtime': 'downloads the pinned Node.js release and pi from the network; run by hand when the pinned runtime changes',
  'pitex-shell test:agent_refresh_perf agent_refresh_on_a_large_project': 'measurement only (prints the cost of refresh_after_agent_activity on a 2,000-file project; run in release)',
  'language-core test:navigation label_contexts_timing': 'measurement only (prints label_context per key against label_contexts for 3,000 labels; run in release)',
};

const read = (file) => readFileSync(join(ROOT, file), 'utf8');
const walk = (dir) => !existsSync(join(ROOT, dir)) ? [] : readdirSync(join(ROOT, dir), { withFileTypes: true }).flatMap((entry) =>
  entry.name === 'target' || entry.name === 'node_modules' || entry.name.startsWith('.') ? []
    : entry.isDirectory() ? walk(posix.join(dir, entry.name)) : [posix.join(dir, entry.name)]);

const RAW_STRING = /(?:[bc])?r(#*)"/y;

// Blank out comments, string and char literals so braces and `#[ignore` in them do not count.
function code(text) {
  let out = '';
  for (let i = 0; i < text.length;) {
    const c = text[i];
    const next = text[i + 1];
    let end = i + 1;
    if (c === '/' && next === '/') {
      const nl = text.indexOf('\n', i);
      end = nl < 0 ? text.length : nl;
    } else if (c === '/' && next === '*') {
      let depth = 1, j = i + 2;
      while (j < text.length && depth > 0) {
        if (text[j] === '/' && text[j + 1] === '*') { depth++; j += 2; }
        else if (text[j] === '*' && text[j + 1] === '/') { depth--; j += 2; }
        else j++;
      }
      end = j;
    } else if ((c === 'r' || ((c === 'b' || c === 'c') && next === 'r')) && !/\w/.test(text[i - 1] ?? '')) {
      RAW_STRING.lastIndex = i;
      const raw = RAW_STRING.exec(text);
      if (raw) {
        const close = text.indexOf(`"${raw[1]}`, i + raw[0].length);
        end = close < 0 ? text.length : close + raw[1].length + 1;
      }
    } else if (c === '"') {
      end = i + 1;
      while (end < text.length && text[end] !== '"') end += text[end] === '\\' ? 2 : 1;
      end = Math.min(text.length, end + 1);
    } else if (c === "'" && (next === '\\' || text[i + 2] === "'")) {
      const close = text.indexOf("'", next === '\\' ? i + 3 : i + 2);
      end = close < 0 ? i + 1 : close + 1;
    }
    out += end - i > 1 ? text.slice(i, end).replace(/[^\n]/g, ' ') : c;
    i = Math.max(end, i + 1);
  }
  return out;
}

// [{pkg, target, path}] for every ignored test in the repository's packages.
function ignoredTests() {
  const tests = [];
  for (const manifest of walk('.').filter((f) => f.endsWith('/Cargo.toml') && /^\[package\]/m.test(read(f)))) {
    const dir = dirname(manifest);
    const pkg = /^\[package\][^[]*?^name\s*=\s*"([^"]+)"/ms.exec(read(manifest))[1];
    const files = walk(dir).filter((f) => f.endsWith('.rs'));
    const modules = new Map(); // file -> [{target, path}], one per `mod` that includes it
    const add = (file, owner) => {
      const list = modules.get(file) ?? [];
      if (list.some((o) => o.target === owner.target && o.path.join('::') === owner.path.join('::'))) return false;
      modules.set(file, [...list, owner]);
      return true;
    };
    for (const file of files) {
      const local = relative(dir, file).split('\\').join('/');
      let m;
      if ((m = /^tests\/([^/]+)(?:\.rs|\/main\.rs)$/.exec(local))) add(file, { target: `test:${m[1]}`, path: [] });
      else if (local === 'src/lib.rs') add(file, { target: 'lib', path: [] });
      else if (local === 'src/main.rs') add(file, { target: `bin:${pkg}`, path: [] });
      else if ((m = /^src\/bin\/([^/]+)(?:\.rs|\/main\.rs)$/.exec(local))) add(file, { target: `bin:${m[1]}`, path: [] });
    }
    // `mod name;` and `#[path = "x"] mod name;` (paths resolve against the declaring file's folder).
    for (let changed = true; changed;) {
      changed = false;
      for (const [file, owners] of [...modules]) {
        const folder = /\/(main|lib|mod)\.rs$/.test(file) ? dirname(file) : file.replace(/\.rs$/, '');
        for (const m of code(read(file)).matchAll(/(?:#\[path\s*=\s*"([^"]*)"\])?((?:\s*#\[[^\]]*\])*\s*(?:pub(?:\([^)]*\))?\s+)?)mod\s+(\w+)\s*;/g)) {
          const raw = read(file).slice(m.index, m.index + m[0].length).match(/#\[path\s*=\s*"([^"]+)"\]/);
          const target = raw ? posix.normalize(posix.join(dirname(file), raw[1]))
            : [`${folder}/${m[3]}.rs`, `${folder}/${m[3]}/mod.rs`].find((f) => files.includes(f));
          if (!target) continue;
          for (const owner of owners) changed = add(target, { target: owner.target, path: [...owner.path, m[3]] }) || changed;
        }
      }
    }
    for (const [file, owners] of modules) for (const owner of owners) {
      const src = code(read(file));
      const scopes = []; // [depth at which an inline `mod` closes, name]
      let depth = 0;
      for (let i = 0; i < src.length; i++) {
        const c = src[i];
        if (c === '{') {
          const mod = /\bmod\s+(\w+)\s*$/.exec(src.slice(Math.max(0, i - 80), i));
          if (mod) scopes.push([depth, mod[1]]);
          depth++;
        } else if (c === '}') {
          depth--;
          if (scopes.length && scopes.at(-1)[0] === depth) scopes.pop();
        } else if (c === '#' && (/^#\[\s*ignore\b/.test(src.slice(i, i + 40)) || /^#\[\s*cfg_attr\s*\([^\]]*\bignore\b/.test(src.slice(i, i + 300)))) {
          const fn = /\bfn\s+(\w+)/.exec(src.slice(i));
          tests.push({ pkg, target: owner.target, path: [...owner.path, ...scopes.map((s) => s[1]), fn[1]].join('::'), file });
        }
      }
    }
  }
  return tests;
}

// Split a shell command line on unquoted &&, ||, ;, | (dropping trailing # comments).
function splitShellCommands(line) {
  const parts = [];
  let cur = '', quote = null;
  for (let i = 0; i < line.length; i++) {
    const c = line[i];
    if (quote === "'") {
      cur += c;
      if (c === "'") quote = null;
    } else if (quote === '"') {
      if (c === '\\' && i + 1 < line.length) { cur += c + line[++i]; continue; }
      cur += c;
      if (c === '"') quote = null;
    } else if (c === '\\' && i + 1 < line.length) {
      cur += c + line[++i];
    } else if (c === "'" || c === '"') {
      quote = c;
      cur += c;
    } else if (c === '#' && (i === 0 || /\s/.test(line[i - 1]))) {
      break;
    } else if ((c === '&' && line[i + 1] === '&') || (c === '|' && line[i + 1] === '|')) {
      if (cur.trim()) parts.push(cur.trim());
      cur = '';
      i++;
    } else if (c === ';' || c === '|') {
      if (cur.trim()) parts.push(cur.trim());
      cur = '';
    } else {
      cur += c;
    }
  }
  if (cur.trim()) parts.push(cur.trim());
  return parts;
}

function tokenizeShell(segment) {
  const tokens = [];
  let cur = '', hasToken = false, quote = null;
  for (let i = 0; i < segment.length; i++) {
    const c = segment[i];
    if (quote === "'") {
      if (c === "'") quote = null;
      else cur += c;
    } else if (quote === '"') {
      if (c === '\\' && i + 1 < segment.length && /["\\$`]/.test(segment[i + 1])) cur += segment[++i];
      else if (c === '"') quote = null;
      else cur += c;
    } else if (c === '\\' && i + 1 < segment.length) {
      cur += segment[++i];
      hasToken = true;
    } else if (c === "'" || c === '"') {
      quote = c;
      hasToken = true;
    } else if (/\s/.test(c)) {
      if (hasToken) { tokens.push(cur); cur = ''; hasToken = false; }
    } else {
      cur += c;
      hasToken = true;
    }
  }
  if (hasToken) tokens.push(cur);
  return tokens;
}

function packageNameFromManifest(manifestArg) {
  if (!manifestArg) return null;
  const manifest = manifestArg.replace(/^(\.\.\/)+/, '');
  if (!existsSync(join(ROOT, manifest))) return null;
  const name = /^\[package\][^[]*?^name\s*=\s*"([^"]+)"/ms.exec(read(manifest));
  return name ? name[1] : null;
}

function findCargoTest(tokens) {
  for (let i = 0; i < tokens.length; i++) {
    if (tokens[i] !== 'cargo') continue;
    if (tokens[i + 1] === 'test') return i + 2;
    if (/^\+\S+/.test(tokens[i + 1] ?? '') && tokens[i + 2] === 'test') return i + 3;
  }
  return -1;
}

const DISABLED = { pkgs: [], excludes: [], targets: [], filters: [], skips: [], exact: false, disabled: true };

function selector(segment) {
  const tokens = tokenizeShell(segment);
  const cargoEnd = findCargoTest(tokens);
  const ignoredIdx = tokens.indexOf('--ignored');
  const includeIgnoredIdx = tokens.indexOf('--include-ignored');
  const flagIdx = ignoredIdx >= 0 ? ignoredIdx : includeIgnoredIdx;
  if (flagIdx < 0) return DISABLED;
  if (cargoEnd < 0 && tokens.includes('cargo')) return DISABLED;
  // A test binary started directly (e.g. under gdb) is matched by explicit filters alone (never a wildcard).
  let directStart = 0;
  if (cargoEnd < 0) {
    const argsFlag = tokens.indexOf('--args');
    if (argsFlag >= 0) directStart = argsFlag + 2;
    else {
      const dd = tokens.lastIndexOf('--', flagIdx);
      if (dd >= 0) directStart = dd + 2;
      else {
        while (directStart < flagIdx && /^\w+=/.test(tokens[directStart])) directStart++;
        directStart += 1; // skip the binary itself
      }
    }
  }
  const args = cargoEnd >= 0 ? tokens.slice(cargoEnd) : tokens.slice(Math.min(directStart, flagIdx));
  const pkgs = [], excludes = [], targets = [], filters = [], skips = [];
  let manifestPkg = null, exact = false, after = cargoEnd < 0, ignored = false, noRun = false;
  const cargoValueFlags = new Set(['--features', '-F', '-j', '--jobs', '--target', '--profile', '--target-dir', '--color', '--message-format', '--config', '-Z']);
  const libtestValueFlags = new Set(['--test-threads', '--color', '--format', '--logfile']);
  const flagVal = (flag, token, nextIdx) => token === flag ? { value: args[nextIdx], step: 1 }
    : token.startsWith(`${flag}=`) ? { value: token.slice(flag.length + 1), step: 0 } : null;

  for (let i = 0; i < args.length; i++) {
    const t = args[i];
    if (t === '--') { after = true; continue; }
    if (/^(?:\d*>>?|<|&>)$/.test(t)) { i++; continue; }
    if (/^(?:\d*>>?|<|&>|2>&1)/.test(t)) continue;

    if (!after) {
      let m;
      if (t === '--no-run') { noRun = true; continue; }
      if (t === '--lib') { targets.push('lib'); continue; }
      if (t === '--bins') { targets.push('bins'); continue; }
      if (t === '--doc') { targets.push('doc'); continue; }
      if (t === '--examples') { targets.push('examples'); continue; }
      if (t === '--benches') { targets.push('benches'); continue; }
      if ((m = flagVal('--package', t, i + 1)) || (m = flagVal('-p', t, i + 1))) {
        if (m.value) pkgs.push(m.value);
        i += m.step; continue;
      }
      if (/^-p\S/.test(t)) { pkgs.push(t.slice(2)); continue; }
      if ((m = flagVal('--exclude', t, i + 1))) {
        if (m.value) excludes.push(m.value);
        i += m.step; continue;
      }
      if ((m = flagVal('--manifest-path', t, i + 1))) {
        manifestPkg ??= packageNameFromManifest(m.value);
        i += m.step; continue;
      }
      if ((m = flagVal('--test', t, i + 1))) {
        if (m.value) targets.push(`test:${m.value}`);
        i += m.step; continue;
      }
      if ((m = flagVal('--bin', t, i + 1))) {
        if (m.value) targets.push(`bin:${m.value}`);
        i += m.step; continue;
      }
      if ((m = flagVal('--example', t, i + 1))) {
        if (m.value) targets.push(`example:${m.value}`);
        i += m.step; continue;
      }
      if ((m = flagVal('--bench', t, i + 1))) {
        if (m.value) targets.push(`bench:${m.value}`);
        i += m.step; continue;
      }
      if (cargoValueFlags.has(t)) { i++; continue; }
      if (!t.startsWith('-') && !/^\w+=/.test(t)) filters.push(t);
    } else {
      let m;
      if (t === '--ignored' || t === '--include-ignored') { ignored = true; continue; }
      if (t === '--list') { noRun = true; continue; }
      if (t === '--exact') { exact = true; continue; }
      if ((m = flagVal('--skip', t, i + 1))) {
        if (m.value) skips.push(m.value);
        i += m.step; continue;
      }
      if (libtestValueFlags.has(t)) { i++; continue; }
      if (!t.startsWith('-') && !/^\w+=/.test(t)) filters.push(t);
    }
  }
  if (!pkgs.length && manifestPkg) pkgs.push(manifestPkg);
  if (!ignored || noRun) return DISABLED;
  if (cargoEnd < 0 && !filters.length) return DISABLED;
  return { pkgs, excludes, targets, filters, skips, exact, disabled: false };
}

function selectorsFromCommand(command) {
  const found = [];
  for (const segment of splitShellCommands(command)) {
    const sel = selector(segment);
    if (!sel.disabled) found.push(sel);
  }
  return found;
}

// Join trailing backslash continuations (skipping YAML/shell comment lines).
function joinLineContinuations(lines) {
  const joined = [];
  for (let i = 0; i < lines.length; i++) {
    const raw = lines[i].replace(/\r$/, '');
    if (/^\s*#/.test(raw)) {
      joined.push({ text: raw, startIdx: i });
      continue;
    }
    let cur = raw;
    const startIdx = i;
    while (cur.endsWith('\\') && i + 1 < lines.length) {
      cur = cur.slice(0, -1) + lines[++i].replace(/\r$/, '');
    }
    joined.push({ text: cur, startIdx });
  }
  return joined;
}

// [{pkgs, excludes, targets, filters, skips, exact}] for each `--ignored` command in pull-request workflows.
function selectors() {
  const out = [];
  for (const file of walk('.github/workflows').filter((f) => /\.ya?ml$/.test(f))) {
    const text = read(file);
    if (!/^on:[\s\S]*?^\s+pull_request:/m.test(text.split(/^jobs:/m)[0])) continue;
    const lines = text.split('\n');
    for (const { text: line, startIdx: n } of joinLineContinuations(lines)) {
      if (!/\s--(?:include-)?ignored\b/.test(line) || /^\s*#/.test(line)) continue; // YAML comments select nothing
      // Expand `for NAME in a b c; do` loops from the lines above.
      let commands = [line];
      for (const v of new Set([...line.matchAll(/\$\{?(\w+)\}?/g)].map((m) => m[1]))) {
        const loop = lines.slice(0, n).reverse().map((l) => new RegExp(`\\bfor\\s+${v}\\s+in\\s+(.*?);\\s*do\\b`).exec(l)).find(Boolean);
        if (loop) commands = commands.flatMap((c) => loop[1].trim().split(/\s+/).map((value) => c.replace(new RegExp(`\\$\\{?${v}\\}?`, 'g'), value)));
      }
      for (const command of commands) {
        out.push(...selectorsFromCommand(command));
      }
    }
  }
  return out;
}

function selects(run, test) {
  if (!run || run.disabled) return false;
  const matches = (filter) => run.exact ? test.path === filter : test.path.includes(filter);
  const pkgOk = (!run.pkgs.length || run.pkgs.includes(test.pkg)) && !run.excludes.includes(test.pkg);
  const targetOk = !run.targets.length || run.targets.some((t) =>
    t === test.target || (t === 'bins' && test.target.startsWith('bin:')));
  return pkgOk && targetOk && (!run.filters.length || run.filters.some(matches)) && !run.skips.some(matches);
}

function runSelfTests() {
  const anySelects = (cmd, test) => selectorsFromCommand(cmd).some((r) => selects(r, test));
  const sample = { pkg: 'demo', target: 'lib', path: 'editor::keys' };
  const ran = { pkg: 'demo', target: 'lib', path: 'real_ran_test' };
  const unrun = { pkg: 'demo', target: 'lib', path: 'unrun_test' };
  const helperBin = { pkg: 'demo', target: 'bin:helper', path: 'unrun_test' };
  const otherPkg = { pkg: 'other', target: 'lib', path: 'unrun_test' };
  const otherTest = { pkg: 'demo', target: 'test:other', path: 'unrun_test' };

  const command = 'cargo test editor::keys -- --ignored ';
  assert(!selects(selector(command + '--skip other --skip keys'), sample));
  assert(selects(selector(command + '--exact --skip=keys'), sample));
  assert(!selects(selector(command + '--exact --skip=editor::keys'), sample));

  // (1) +toolchain override between cargo and test.
  const tcCmd = 'cargo +nightly-2026-10-04 test -p demo --lib real_ran_test -- --ignored';
  assert(anySelects(tcCmd, ran));
  assert(!anySelects(tcCmd, unrun));

  // (2) Shell chaining (&&, ||, ;) respecting quotes.
  const chainCmd = 'cargo test -p demo --lib && cargo test -p demo --lib real_ran_test -- --ignored';
  assert(anySelects(chainCmd, ran));
  assert(!anySelects(chainCmd, unrun));
  const semiCmd = 'echo "a && b" ; cargo test -p demo --lib real_ran_test -- --ignored || true';
  assert(anySelects(semiCmd, ran));
  assert(!anySelects(semiCmd, unrun));

  // (3) --bin <name> and --bin=<name> do not collapse to target=null.
  assert(anySelects('cargo test -p demo --bin helper -- --ignored', helperBin));
  assert(!anySelects('cargo test -p demo --bin helper -- --ignored', unrun));
  assert(anySelects('cargo test -p demo --bin=helper -- --ignored', helperBin));
  assert(!anySelects('cargo test -p demo --bin=helper -- --ignored', unrun));

  // (4) --exclude <pkg> and --exclude=<pkg>.
  assert(!anySelects('cargo test --workspace --exclude demo -- --ignored', unrun));
  assert(anySelects('cargo test --workspace --exclude demo -- --ignored', otherPkg));
  assert(!anySelects('cargo test --workspace --exclude=demo -- --ignored', unrun));
  assert(anySelects('cargo test --workspace --exclude=demo -- --ignored', otherPkg));

  // (5) --no-run and --list never run tests.
  assert(!anySelects('cargo test -p demo --no-run -- --ignored', unrun));
  assert(!anySelects('cargo test -p demo -- --ignored --list', unrun));
  assert(!anySelects('cargo test -p demo -- --list --ignored', unrun));

  // (6) --doc covers only doctests, not lib/bin/integration tests.
  assert(!anySelects('cargo test -p demo --doc -- --ignored', unrun));
  assert(!anySelects('cargo test -p demo --doc -- --ignored', helperBin));
  assert(!anySelects('cargo test -p demo --doc -- --ignored', otherTest));

  // (7) '='-separated flags (--test=other, -p=pkg, --package=pkg, --manifest-path=...).
  assert(!anySelects('cargo test -p=demo --test=other -- --ignored', unrun));
  assert(anySelects('cargo test -p=demo --test=other -- --ignored', otherTest));
  assert(!anySelects('cargo test --package=other --lib -- --ignored', unrun));
  assert(anySelects('cargo test --package=other --lib -- --ignored', otherPkg));
  const eqManifest = selector('cargo test --manifest-path=PreviewEngine/Windows/Cargo.toml --test=protocol real_tex -- --ignored');
  if (existsSync(join(ROOT, 'PreviewEngine/Windows/Cargo.toml'))) assert.deepEqual(eqManifest.pkgs, ['pitex-preview-windows']);
  assert.deepEqual(eqManifest.targets, ['test:protocol']);
  assert.deepEqual(eqManifest.filters, ['real_tex']);

  // (8) Raw byte/C/regular strings (br#"..."#, cr#"..."#, r#"..."#) and escaped char literals.
  const blanked = code(`
const A: &[u8] = br#"contains one " quote"#;
const B: &core::ffi::CStr = cr#"another " quote"#;
const C: &str = r##"nested "# and " quote"##;
const D: char = '\\'';
#[ignore]
#[test]
fn unrun_test() {}
`);
  assert(blanked.includes('#[ignore]'), 'raw byte/C strings must not swallow #[ignore]');
  assert(blanked.includes('fn unrun_test()'), 'fn after raw strings must remain visible');
  assert(!blanked.includes('contains one'), 'raw byte string contents must be blanked');

  // (9) Trailing backslash continuations are joined before scanning.
  const joined = joinLineContinuations([
    '  cargo test -p demo --lib real_ran_test \\',
    '    -- --ignored',
  ]);
  assert.equal(joined.length, 1);
  assert(anySelects(joined[0].text, ran));
  assert(!anySelects(joined[0].text, unrun));

  // (10) Direct binary invocations preserve filters before flags and never become wildcards.
  assert(anySelects('"$binary" real_ran_test --nocapture --ignored', ran));
  assert(!anySelects('"$binary" real_ran_test --nocapture --ignored', unrun));
  assert(anySelects('xvfb-run -a -- gdb -batch --args "$binary" real_ran_test --ignored --nocapture', ran));
  assert(!anySelects('xvfb-run -a -- gdb -batch --args "$binary" real_ran_test --ignored --nocapture', unrun));
  assert(!anySelects('"$binary" --nocapture --ignored', unrun));
  assert(!anySelects('"$binary" --ignored', unrun));
  assert(!anySelects('  -- --ignored', unrun));

  // (11) Spaced #[ ignore ] attributes are recognized.
  assert(/^#\[\s*ignore\b/.test('#[ ignore ]'));
  assert(/^#\[\s*ignore\b/.test('#[  ignore = "reason" ]'));
  assert(/^#\[\s*cfg_attr\s*\([^\]]*\bignore\b/.test('#[ cfg_attr(unix, ignore) ]'));
}

runSelfTests();
if (SELF_TEST_ONLY) {
  console.log('check-ignored-tests: self-tests passed');
  process.exit(0);
}

const runs = selectors();
const missing = [];
for (const test of ignoredTests()) {
  const key = `${test.pkg} ${test.target} ${test.path}`;
  const selected = runs.some((run) => selects(run, test));
  if (selected && MANUAL[key]) missing.push(`${key} (${test.file}): runs in CI, so drop it from MANUAL`);
  else if (!selected && !MANUAL[key]) missing.push(`${key} (${test.file})`);
  delete MANUAL[key];
}
for (const key of Object.keys(MANUAL)) missing.push(`${key}: listed in MANUAL but no such ignored test`);
if (missing.length) {
  console.error(`check-ignored-tests: ${missing.length} ignored test(s) that no pull-request workflow runs:\n  ${missing.join('\n  ')}\n`
    + 'Add a `cargo test ... -- --ignored` step that selects each one (see .github/workflows/ci.yml), or list it in MANUAL in Tools/check-ignored-tests.mjs with the reason.');
  process.exitCode = 1;
} else console.log(`check-ignored-tests: every ignored test runs in a pull-request workflow (${runs.length} selectors)`);
