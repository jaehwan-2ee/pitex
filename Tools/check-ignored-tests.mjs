#!/usr/bin/env node
// Every #[ignore] Rust test must be selected by a `cargo test ... -- --ignored`
// command in a workflow that runs on pull requests, or be listed in MANUAL with
// the reason it cannot run there. Selection follows libtest: a test runs when a
// filter is a substring of its path (`module::test`), or equals it with --exact.
// Usage: node Tools/check-ignored-tests.mjs [--root DIR]
import assert from 'node:assert/strict';
import { existsSync, readFileSync, readdirSync } from 'node:fs';
import { dirname, join, posix, relative, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const rootArg = process.argv.indexOf('--root');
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

// Blank out comments, string and char literals so braces and `#[ignore` in them do not count.
function code(text) {
  let out = '';
  for (let i = 0; i < text.length;) {
    const rest = text.slice(i, i + 3);
    const raw = /^r(#*)"/.exec(text.slice(i, i + 20));
    let end = i + 1;
    if (rest.startsWith('//')) end = text.indexOf('\n', i) < 0 ? text.length : text.indexOf('\n', i);
    else if (rest.startsWith('/*')) end = text.indexOf('*/', i + 2) + 2 || text.length;
    else if (raw && !/\w/.test(text[i - 1] ?? '')) end = text.indexOf(`"${raw[1]}`, i + raw[0].length) + raw[1].length + 1;
    else if (text[i] === '"') { end = i + 1; while (end < text.length && text[end] !== '"') end += text[end] === '\\' ? 2 : 1; end++; }
    else if (text[i] === "'" && (text[i + 1] === '\\' || text[i + 2] === "'")) end = text.indexOf("'", i + 2) + 1;
    out += end - i > 1 ? text.slice(i, end).replace(/[^\n]/g, ' ') : text[i];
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
      else if (/^src\/(lib|main|bin\/[^/]+)\.rs$/.test(local)) add(file, { target: local === 'src/lib.rs' ? 'lib' : 'bin', path: [] });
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
        } else if (src.startsWith('#[ignore', i) || (src.startsWith('#[cfg_attr(', i) && /^#\[cfg_attr\([^\]]*\bignore\b/.test(src.slice(i, i + 300)))) {
          const fn = /\bfn\s+(\w+)/.exec(src.slice(i));
          tests.push({ pkg, target: owner.target, path: [...owner.path, ...scopes.map((s) => s[1]), fn[1]].join('::'), file });
        }
      }
    }
  }
  return tests;
}

// [{pkg, target, filters, skips, exact}] for each `--ignored` command in pull-request workflows.
function selectors() {
  const out = [];
  for (const file of walk('.github/workflows').filter((f) => /\.ya?ml$/.test(f))) {
    const text = read(file);
    if (!/^on:[\s\S]*?^\s+pull_request:/m.test(text.split(/^jobs:/m)[0])) continue;
    const lines = text.split('\n');
    lines.forEach((line, n) => {
      if (!/\s--ignored\b/.test(line) || /^\s*#/.test(line)) return; // YAML comments select nothing
      // Expand `for NAME in a b c; do` loops from the lines above.
      let commands = [line];
      for (const v of new Set([...line.matchAll(/\$\{?(\w+)\}?/g)].map((m) => m[1]))) {
        const loop = lines.slice(0, n).reverse().map((l) => new RegExp(`\\bfor\\s+${v}\\s+in\\s+(.*?);\\s*do\\b`).exec(l)).find(Boolean);
        if (loop) commands = commands.flatMap((c) => loop[1].trim().split(/\s+/).map((value) => c.replace(new RegExp(`\\$\\{?${v}\\}?`, 'g'), value)));
      }
      for (const command of commands) {
        out.push(selector(command));
      }
    });
  }
  return out;
}

function selector(command) {
  const tokens = command.replace(/["']/g, '').trim().split(/\s+/);
  const cargo = tokens.findIndex((t, i) => t === 'cargo' && tokens[i + 1] === 'test');
  // A test binary started directly (e.g. under gdb) is matched by filters alone.
  const args = cargo >= 0 ? tokens.slice(cargo + 2) : tokens.slice(tokens.indexOf('--ignored') - 1);
  let pkg = null, target = null, exact = false, after = cargo < 0;
  const filters = [], skips = [];
  for (let i = 0; i < args.length; i++) {
    const t = args[i];
    if (t === '--') after = true;
    else if (['&&', '||', '|', ';', '2>&1', '>'].includes(t)) break;
    else if (t === '--exact') exact = true;
    else if (!after && (t === '-p' || t === '--package')) pkg = args[++i];
    else if (!after && /^(?:--package=|-p)\S/.test(t)) pkg = t.replace(/^(?:--package=|-p)/, '');
    else if (!after && t === '--manifest-path') {
      const manifest = args[++i].replace(/^(\.\.\/)+/, '');
      const name = existsSync(join(ROOT, manifest)) && /^\[package\][^[]*?^name\s*=\s*"([^"]+)"/ms.exec(read(manifest));
      if (name) pkg ??= name[1];
    } else if (!after && t === '--lib') target = 'lib';
    else if (!after && t === '--test') target = `test:${args[++i]}`;
    else if (!after && ['--features', '-F', '--exclude', '-j', '--jobs', '--bin', '--target', '--profile'].includes(t)) i++;
    else if (after && t === '--skip') skips.push(args[++i]);
    else if (after && t.startsWith('--skip=')) skips.push(t.slice('--skip='.length));
    else if (!t.startsWith('-') && !/^\w+=/.test(t)) filters.push(t);
  }
  return { pkg, target, filters, skips, exact };
}

function selects(run, test) {
  const matches = (filter) => run.exact ? test.path === filter : test.path.includes(filter);
  return (!run.pkg || run.pkg === test.pkg) && (!run.target || run.target === test.target)
    && (!run.filters.length || run.filters.some(matches)) && !run.skips.some(matches);
}

const sample = { path: 'editor::keys' };
const command = 'cargo test editor::keys -- --ignored ';
assert(!selects(selector(command + '--skip other --skip keys'), sample));
assert(selects(selector(command + '--exact --skip=keys'), sample));
assert(!selects(selector(command + '--exact --skip=editor::keys'), sample));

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
