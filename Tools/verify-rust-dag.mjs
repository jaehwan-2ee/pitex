#!/usr/bin/env node
// Static DAG gate for the Rust port — mirrors verify-target-dag.mjs for the
// Swift packages. Validates that Linux/Cargo.toml workspace members and each
// member's path dependencies match Tools/rust-target-dag.json exactly, that
// the crate graph is acyclic, that portable crates never reach GUI/system
// dependencies, and that the `pitex` binary composes only `pitex-shell`.
import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import { dirname, join, posix, relative, resolve, sep } from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';

const TOOL_DIR = dirname(fileURLToPath(import.meta.url));
const DEFAULT_ROOT = resolve(TOOL_DIR, '..');

async function read(path) {
  return await readFile(path, 'utf8');
}

function add(violations, code, path, message) {
  violations.push({ code, path: path.replaceAll(sep, '/'), message });
}

const DEP_KINDS = new Set(['dependencies', 'dev-dependencies', 'build-dependencies']);

function stripTomlComment(rawLine) {
  let quote = null;
  for (let i = 0; i < rawLine.length; i++) {
    const c = rawLine[i];
    if (quote === '"') {
      if (c === '\\') { i++; continue; }
      if (c === '"') quote = null;
    } else if (quote === "'") {
      if (c === "'") quote = null;
    } else if (c === '"' || c === "'") {
      quote = c;
    } else if (c === '#') {
      return rawLine.slice(0, i);
    }
  }
  return rawLine;
}

function decodeTomlEscape(s, i) {
  const next = s[i + 1];
  if (next === 'u' && /^[0-9A-Fa-f]{4}$/.test(s.slice(i + 2, i + 6))) {
    return { ch: String.fromCodePoint(parseInt(s.slice(i + 2, i + 6), 16)), nextIndex: i + 6 };
  }
  if (next === 'U' && /^[0-9A-Fa-f]{8}$/.test(s.slice(i + 2, i + 10))) {
    return { ch: String.fromCodePoint(parseInt(s.slice(i + 2, i + 10), 16)), nextIndex: i + 10 };
  }
  return { ch: next, nextIndex: i + 2 };
}

function parseTomlKeyPath(text) {
  const parts = [];
  let i = 0;
  while (i < text.length) {
    while (i < text.length && /\s/.test(text[i])) i++;
    if (i >= text.length) break;
    if (text[i] === '"' || text[i] === "'") {
      const q = text[i++];
      let val = '';
      while (i < text.length && text[i] !== q) {
        if (q === '"' && text[i] === '\\' && i + 1 < text.length) {
          const esc = decodeTomlEscape(text, i);
          val += esc.ch;
          i = esc.nextIndex;
        } else val += text[i++];
      }
      if (text[i] !== q) return null;
      i++;
      parts.push(val);
    } else {
      const start = i;
      while (i < text.length && /[A-Za-z0-9_-]/.test(text[i])) i++;
      if (i === start) return null;
      parts.push(text.slice(start, i));
    }
    while (i < text.length && /\s/.test(text[i])) i++;
    if (i < text.length) {
      if (text[i] !== '.') return null;
      i++;
    }
  }
  return parts.length ? parts : null;
}

function parseTomlStringValue(text) {
  const s = text.trim();
  if (s.length < 2) return null;
  if (s.startsWith('"""') || s.startsWith("'''")) return null;
  const q = s[0];
  if (q !== '"' && q !== "'") return null;
  let val = '';
  for (let i = 1; i < s.length; i++) {
    if (q === '"' && s[i] === '\\' && i + 1 < s.length) {
      const esc = decodeTomlEscape(s, i);
      val += esc.ch;
      i = esc.nextIndex - 1;
      continue;
    }
    if (s[i] === q) return s.slice(i + 1).trim() === '' ? val : null;
    val += s[i];
  }
  return null;
}

function splitTopLevel(text, delimiter) {
  const items = [];
  let start = 0, quote = null, brace = 0, bracket = 0;
  for (let i = 0; i < text.length; i++) {
    const c = text[i];
    if (quote === '"') {
      if (c === '\\') { i++; continue; }
      if (c === '"') quote = null;
    } else if (quote === "'") {
      if (c === "'") quote = null;
    } else if (c === '"' || c === "'") {
      quote = c;
    } else if (c === '{') brace++;
    else if (c === '}') brace--;
    else if (c === '[') bracket++;
    else if (c === ']') bracket--;
    else if (c === delimiter && brace === 0 && bracket === 0) {
      items.push(text.slice(start, i));
      start = i + 1;
    }
  }
  items.push(text.slice(start));
  return items;
}

function bracketDelta(text) {
  let quote = null, brace = 0, bracket = 0;
  for (let i = 0; i < text.length; i++) {
    const c = text[i];
    if (quote === '"') {
      if (c === '\\') { i++; continue; }
      if (c === '"') quote = null;
    } else if (quote === "'") {
      if (c === "'") quote = null;
    } else if (c === '"' || c === "'") {
      quote = c;
    } else if (c === '{') brace++;
    else if (c === '}') brace--;
    else if (c === '[') bracket++;
    else if (c === ']') bracket--;
  }
  return { brace, bracket };
}

function parseInlineTableFields(valueText) {
  const s = valueText.trim();
  if (!s.startsWith('{') || !s.endsWith('}')) return null;
  const fields = new Map();
  let hasWorkspace = false;
  for (const part of splitTopLevel(s.slice(1, -1), ',')) {
    const trimmed = part.trim();
    if (!trimmed) continue;
    const eq = splitTopLevel(trimmed, '=');
    if (eq.length < 2) continue;
    const keyParts = parseTomlKeyPath(eq[0].trim());
    if (!keyParts || keyParts.length !== 1) continue;
    const rawVal = eq.slice(1).join('=').trim();
    if (keyParts[0] === 'workspace' && rawVal === 'true') {
      hasWorkspace = true;
      continue;
    }
    const strVal = parseTomlStringValue(rawVal);
    if (strVal !== null) fields.set(keyParts[0], strVal);
  }
  return { fields, hasWorkspace };
}

// TOML dependency scanner: parses [dependencies], [dev-dependencies],
// [build-dependencies], [workspace.dependencies], sub-tables
// ([dependencies.<name>], ...), and target-scoped variants
// ([target.<cfg>.(dev-|build-)?dependencies(.<name>)?]), including renamed
// `package = "..."` entries, dotted keys, `workspace = true` inheritance, and
// multi-line inline tables. Fails closed on unresolved `workspace = true`,
// `[target.*]` non-dependency tables, and multi-line strings.
function parseCargoToml(source) {
  const sections = {
    dependencies: [],
    'dev-dependencies': [],
    'build-dependencies': [],
    'target-dependencies': [],
    'target-dev-dependencies': [],
    'target-build-dependencies': [],
    'workspace-dependencies': [],
  };
  const unsupported = [];
  let section = null;
  let subtableDep = null;
  let tableEntries = null;
  let pending = '';
  let depthBrace = 0, depthBracket = 0;

  function processStatement(stmt) {
    if (!section || !stmt) return;
    const eqIdx = splitTopLevel(stmt, '=')[0].length;
    if (eqIdx >= stmt.length) return;
    const keyParts = parseTomlKeyPath(stmt.slice(0, eqIdx).trim());
    if (!keyParts) return;
    const rhs = stmt.slice(eqIdx + 1).trim();

    if (subtableDep) {
      if (keyParts.length === 1) {
        if (keyParts[0] === 'workspace' && rhs === 'true') {
          subtableDep.workspace = true;
          return;
        }
        const strVal = parseTomlStringValue(rhs);
        if (keyParts[0] === 'package' && strVal !== null) subtableDep.name = strVal;
        else if (keyParts[0] === 'path' && strVal !== null) subtableDep.path = strVal;
      }
      return;
    }

    const alias = keyParts[0];
    if (keyParts.length === 1) {
      const parsedTable = parseInlineTableFields(rhs);
      const entry = {
        alias,
        name: parsedTable?.fields.get('package') ?? alias,
        path: parsedTable?.fields.get('path') ?? null,
        workspace: Boolean(parsedTable?.hasWorkspace),
      };
      sections[section].push(entry);
      tableEntries.set(alias, entry);
    } else if (keyParts.length === 2) {
      let entry = tableEntries.get(alias);
      if (!entry) {
        entry = { alias, name: alias, path: null, workspace: false };
        sections[section].push(entry);
        tableEntries.set(alias, entry);
      }
      if (keyParts[1] === 'workspace' && rhs === 'true') {
        entry.workspace = true;
        return;
      }
      const strVal = parseTomlStringValue(rhs);
      if (keyParts[1] === 'package' && strVal !== null) entry.name = strVal;
      else if (keyParts[1] === 'path' && strVal !== null) entry.path = strVal;
    }
  }

  for (const rawLine of source.split('\n')) {
    const line = stripTomlComment(rawLine).trim();
    if (!line) continue;

    if (section && (line.includes('"""') || line.includes("'''"))) {
      unsupported.push(`multi-line TOML string in [${section}] is not supported`);
    }

    if (pending) {
      pending += ' ' + line;
      const d = bracketDelta(line);
      depthBrace += d.brace;
      depthBracket += d.bracket;
      if (depthBrace <= 0 && depthBracket <= 0) {
        const complete = pending;
        pending = '';
        depthBrace = 0;
        depthBracket = 0;
        processStatement(complete);
      }
      continue;
    }

    if (line.startsWith('[')) {
      section = null;
      subtableDep = null;
      tableEntries = null;
      if (line.startsWith('[[')) continue;
      if (!line.endsWith(']')) continue;
      const parts = parseTomlKeyPath(line.slice(1, -1).trim());
      if (!parts) {
        if (/^\[\s*target\b/.test(line)) unsupported.push(`unsupported target table header: ${line}`);
        continue;
      }
      if (parts.length === 1 && DEP_KINDS.has(parts[0])) {
        section = parts[0];
        tableEntries = new Map();
      } else if (parts.length === 2 && DEP_KINDS.has(parts[0])) {
        section = parts[0];
        subtableDep = { alias: parts[1], name: parts[1], path: null, workspace: false };
        sections[section].push(subtableDep);
      } else if (parts.length === 2 && parts[0] === 'workspace' && parts[1] === 'dependencies') {
        section = 'workspace-dependencies';
        tableEntries = new Map();
      } else if (parts.length === 3 && parts[0] === 'workspace' && parts[1] === 'dependencies') {
        section = 'workspace-dependencies';
        subtableDep = { alias: parts[2], name: parts[2], path: null, workspace: false };
        sections[section].push(subtableDep);
      } else if (parts.length === 3 && parts[0] === 'target' && DEP_KINDS.has(parts[2])) {
        section = `target-${parts[2]}`;
        tableEntries = new Map();
      } else if (parts.length === 4 && parts[0] === 'target' && DEP_KINDS.has(parts[2])) {
        section = `target-${parts[2]}`;
        subtableDep = { alias: parts[3], name: parts[3], path: null, workspace: false };
        sections[section].push(subtableDep);
      } else if (parts[0] === 'target') {
        unsupported.push(`unsupported target table header: ${line}`);
      }
      continue;
    }

    if (!section) continue;
    const d = bracketDelta(line);
    if (d.brace > 0 || d.bracket > 0) {
      pending = line;
      depthBrace = d.brace;
      depthBracket = d.bracket;
      continue;
    }
    processStatement(line);
  }
  if (pending) processStatement(pending);
  return { sections, unsupported };
}

function resolvePathDepEdge(crateDir, depPath, dirToCrate) {
  if (!depPath) return null;
  const normalized = posix.normalize(depPath.replaceAll('\\', '/'));
  const resolved = resolve(crateDir, normalized);
  if (dirToCrate.has(resolved)) return dirToCrate.get(resolved);
  return posix.basename(normalized);
}

function checkCrateManifest({ name, dir, manifestSource, rustRoot, dirToCrate, configured, externalEdges, guiDeps, nonPortable, workspaceDeps = new Map(), violations }) {
  const rel = `Linux/${dir}/Cargo.toml`;
  const crateDir = resolve(rustRoot, dir);
  const { sections: parsed, unsupported } = parseCargoToml(manifestSource);
  for (const message of unsupported) {
    add(violations, 'UNSUPPORTED_MANIFEST_SYNTAX', rel, message);
  }
  for (const section of Object.values(parsed)) {
    for (const dep of section) {
      if (!dep.workspace) continue;
      const ws = workspaceDeps.get(dep.alias);
      if (!ws) {
        add(violations, 'UNSUPPORTED_MANIFEST_SYNTAX', rel, `dependency ${dep.alias} uses workspace = true but is not defined in [workspace.dependencies]`);
        continue;
      }
      dep.name = ws.name;
      if (ws.path !== null) {
        dep.path = ws.path;
        dep.baseDir = rustRoot;
      }
    }
  }
  const expected = [...(configured.get(name) ?? [])].sort();
  const external = new Set(externalEdges.get(name) ?? []);
  const internal = [...parsed.dependencies, ...parsed['target-dependencies']]
    .filter((dep) => dep.path !== null)
    .map((dep) => resolvePathDepEdge(dep.baseDir ?? crateDir, dep.path, dirToCrate));
  const uniqueInternal = [...new Set(internal)].sort();
  const workspaceInternal = uniqueInternal.filter((edge) => !external.has(edge));
  if (internal.length !== uniqueInternal.length) {
    add(violations, 'DUPLICATE_EDGE', rel, `${name} declares a duplicate internal dependency`);
  }
  for (const edge of external) {
    if (!uniqueInternal.includes(edge)) add(violations, 'EXTERNAL_EDGE_MISSING', rel, `${name}: allowed external path dependency ${edge} is not declared`);
  }
  if (JSON.stringify(expected) !== JSON.stringify(workspaceInternal)) {
    add(violations, 'EDGE_MISMATCH', rel, `${name}: expected [${expected}], declared [${workspaceInternal}]`);
  }
  for (const edge of workspaceInternal) {
    if (!configured.has(edge)) add(violations, 'DAG_UNKNOWN_EDGE', rel, `${name} depends on non-workspace path crate ${edge}`);
    else if (!configured.get(name).includes(edge)) add(violations, 'FORBIDDEN_EDGE', rel, `${name} -> ${edge}`);
  }

  if (!nonPortable.has(name)) {
    // Portable crates must not reach GUI/system crates — directly via any
    // dependency section, or transitively via an edge to a non-portable
    // crate (mirrors the Swift appleOnlyModules confinement check).
    for (const section of Object.values(parsed)) {
      for (const dep of section) {
        if (guiDeps.has(dep.name)) add(violations, 'GUI_DEPENDENCY', rel, `portable crate ${name} depends on ${dep.name}`);
        const edge = resolvePathDepEdge(dep.baseDir ?? crateDir, dep.path, dirToCrate);
        if (edge && nonPortable.has(edge)) {
          add(violations, 'PORTABILITY_EDGE', rel, `portable crate ${name} depends on non-portable crate ${edge}`);
        }
      }
    }
  }
}

function workspaceMembers(source) {
  const block = source.match(/^\s*members\s*=\s*\[([\s\S]*?)\]/m);
  if (!block) return null;
  return [...block[1].matchAll(/"([^"]+)"/g)].map((match) => match[1]);
}

function cycles(graph) {
  const output = [];
  const state = new Map();
  const stack = [];
  function visit(node) {
    if (state.get(node) === 1) {
      const index = stack.indexOf(node);
      output.push([...stack.slice(index), node].join(' -> '));
      return;
    }
    if (state.get(node) === 2) return;
    state.set(node, 1);
    stack.push(node);
    for (const next of graph.get(node) ?? []) if (graph.has(next)) visit(next);
    stack.pop();
    state.set(node, 2);
  }
  for (const node of [...graph.keys()].sort()) visit(node);
  return [...new Set(output)].sort();
}

export async function verifyRustDag({ root = DEFAULT_ROOT } = {}) {
  root = resolve(root);
  const rustRoot = join(root, 'Linux');
  const dagPath = join(root, 'Tools', 'rust-target-dag.json');
  const violations = [];
  const evidence = ['Tools/rust-target-dag.json', 'Linux/Cargo.toml'];

  let dag;
  try { dag = JSON.parse(await read(dagPath)); } catch (error) {
    add(violations, 'DAG_MALFORMED', relative(root, dagPath), error.message);
    return report(violations, evidence);
  }

  // ── Workspace member set ────────────────────────────────────────────────
  const configured = new Map(
    Object.entries(dag.targets ?? {}).map(([name, target]) => [
      name,
      target?.dependencies ?? []
    ])
  );
  const memberDirs = new Map(); // crate name -> directory
  const dirToCrate = new Map(); // resolved dir -> crate name
  let members = null;
  const workspaceDeps = new Map();
  try {
    const wsSource = await read(join(rustRoot, 'Cargo.toml'));
    members = workspaceMembers(wsSource);
    const parsedWs = parseCargoToml(wsSource);
    for (const msg of parsedWs.unsupported) {
      add(violations, 'UNSUPPORTED_MANIFEST_SYNTAX', 'Linux/Cargo.toml', msg);
    }
    for (const dep of parsedWs.sections['workspace-dependencies']) {
      workspaceDeps.set(dep.alias, dep);
    }
  } catch (error) {
    add(violations, 'MANIFEST_MALFORMED', 'Linux/Cargo.toml', error.code === 'ENOENT' ? 'workspace manifest is missing' : error.message);
  }
  if (members) {
    for (const dir of members) {
      const crateName = dir.split('/').pop();
      memberDirs.set(crateName, dir);
      dirToCrate.set(resolve(rustRoot, dir), crateName);
    }
    const expected = [...configured.keys()].sort();
    const actual = [...memberDirs.keys()].sort();
    if (JSON.stringify(expected) !== JSON.stringify(actual)) {
      add(violations, 'DAG_TARGET_SET', 'Linux/Cargo.toml', `workspace members [${actual}] do not match the approved ${expected.length} crates`);
    }
  } else {
    add(violations, 'DAG_TARGET_SET', 'Linux/Cargo.toml', 'workspace members could not be parsed');
  }

  for (const [name, deps] of configured) {
    if (!Array.isArray(deps) || new Set(deps).size !== deps.length) {
      add(violations, 'DAG_DEPENDENCIES', 'Tools/rust-target-dag.json', `${name} dependencies must be a unique array`);
    }
    for (const dep of deps) if (!configured.has(dep)) {
      add(violations, 'DAG_UNKNOWN_EDGE', 'Tools/rust-target-dag.json', `${name} references unknown crate ${dep}`);
    }
  }
  for (const cycle of cycles(configured)) add(violations, 'DAG_CYCLE', 'Tools/rust-target-dag.json', cycle);

  // ── Per-crate edge validation ───────────────────────────────────────────
  const guiDeps = new Set(dag.guiDependencies ?? []);
  const nonPortable = new Set(dag.nonPortableTargets ?? []);
  const externalEdges = new Map(
    Object.entries(dag.externalPathDependencies ?? {}).map(([name, deps]) => [name, deps ?? []])
  );
  for (const [name, deps] of externalEdges) {
    if (!configured.has(name)) add(violations, 'DAG_UNKNOWN_EDGE', 'Tools/rust-target-dag.json', `externalPathDependencies references unknown crate ${name}`);
    if (new Set(deps).size !== deps.length) add(violations, 'DAG_DEPENDENCIES', 'Tools/rust-target-dag.json', `${name} externalPathDependencies must be a unique array`);
    for (const dep of deps) if (configured.has(dep)) add(violations, 'DAG_DEPENDENCIES', 'Tools/rust-target-dag.json', `${name}: ${dep} is a workspace member and must use targets dependencies instead`);
  }
  for (const [name, dir] of [...memberDirs.entries()].sort()) {
    const manifest = join(rustRoot, dir, 'Cargo.toml');
    const rel = `Linux/${dir}/Cargo.toml`;
    evidence.push(rel);
    let manifestSource;
    try { manifestSource = await read(manifest); } catch (error) {
      add(violations, 'MANIFEST_MALFORMED', rel, error.code === 'ENOENT' ? 'crate manifest is missing' : error.message);
      continue;
    }
    checkCrateManifest({ name, dir, manifestSource, rustRoot, dirToCrate, configured, externalEdges, guiDeps, nonPortable, workspaceDeps, violations });
  }

  // ── Composition root: the `pitex` binary composes only `pitex-shell` ────
  const appTarget = dag.appTarget;
  if (appTarget && configured.has(appTarget)) {
    const appDeps = configured.get(appTarget);
    if (appDeps.length !== 1 || appDeps[0] !== dag.compositionRoot) {
      add(violations, 'COMPOSITION_ROOT', 'Tools/rust-target-dag.json', `${appTarget} must depend solely on ${dag.compositionRoot}`);
    }
  }

  return report(violations, [...new Set(evidence)].sort());
}

function runSelfTests() {
  const rustRoot = '/repo/Linux';
  const configured = new Map([['tex-domain', []], ['pitex-shell', ['tex-domain']]]);
  const dirToCrate = new Map([
    [resolve(rustRoot, 'crates/tex-domain'), 'tex-domain'],
    [resolve(rustRoot, 'crates/pitex-shell'), 'pitex-shell'],
  ]);
  const externalEdges = new Map();
  const guiDeps = new Set(['gtk4']);
  const nonPortable = new Set(['pitex-shell']);
  const workspaceDeps = new Map([
    ['serde', { alias: 'serde', name: 'serde', path: null }],
    ['ui_kit', { alias: 'ui_kit', name: 'gtk4', path: null }],
    ['pitex-shell', { alias: 'pitex-shell', name: 'pitex-shell', path: 'crates/pitex-shell' }],
  ]);
  const check = (toml) => {
    const violations = [];
    checkCrateManifest({
      name: 'tex-domain',
      dir: 'crates/tex-domain',
      manifestSource: '[package]\nname = "tex-domain"\n' + toml,
      rustRoot,
      dirToCrate,
      configured,
      externalEdges,
      guiDeps,
      nonPortable,
      workspaceDeps,
      violations,
    });
    return violations.map((v) => v.code);
  };

  assert.deepEqual(check('[dependencies]\nserde = "1"\n'), []);
  assert(check('[dependencies.gtk4]\nversion = "0.8"\n').includes('GUI_DEPENDENCY'));
  assert(check('[dependencies.pitex-shell]\npath = "../pitex-shell"\n').includes('FORBIDDEN_EDGE'));
  assert(check('[dependencies]\nmy_ui = { package = "gtk4", version = "0.8" }\n').includes('GUI_DEPENDENCY'));
  assert(check('[dependencies.my_ui]\npackage = "gtk4"\nversion = "0.8"\n').includes('GUI_DEPENDENCY'));
  assert(check('[dependencies]\nmy_ui.package = "gtk4"\nmy_ui.version = "0.8"\n').includes('GUI_DEPENDENCY'));
  assert(check("[target.'cfg(unix)'.dev-dependencies]\ngtk4 = \"0.8\"\n").includes('GUI_DEPENDENCY'));
  assert(check("[target.'cfg(unix)'.build-dependencies.my_ui]\npackage = \"gtk4\"\nversion = \"0.8\"\n").includes('GUI_DEPENDENCY'));
  assert(check('[dev-dependencies.pitex-shell]\npath = "sub/../../pitex-shell"\n').includes('PORTABILITY_EDGE'));
  assert(check('[dependencies]\npitex-shell = { path = "./../pitex-shell" }\n').includes('FORBIDDEN_EDGE'));
  assert(check('[dependencies]\npitex-shell = { path = "foo/../../pitex-shell/" }\n').includes('PORTABILITY_EDGE'));
  assert(check("[target.'cfg(unix)'.dependencies.pitex-shell]\npath = \"./../pitex-shell\"\n").includes('FORBIDDEN_EDGE'));
  assert.deepEqual(check('[dependencies]\nserde = { workspace = true }\n'), []);
  assert(check('[dependencies]\nui_kit = { workspace = true }\n').includes('GUI_DEPENDENCY'));
  assert(check('[dependencies]\npitex-shell = { workspace = true }\n').includes('FORBIDDEN_EDGE'));
  assert(check('[dependencies]\npitex-shell.workspace = true\n').includes('PORTABILITY_EDGE'));
  assert(check('[dependencies.unknown_ws]\nworkspace = true\n').includes('UNSUPPORTED_MANIFEST_SYNTAX'));
  assert(check("[target.'cfg(unix)']\ndependencies.gtk4 = \"0.8\"\n").includes('UNSUPPORTED_MANIFEST_SYNTAX'));
  assert(check("[target]\n'cfg(unix)'.dependencies.gtk4 = \"0.8\"\n").includes('UNSUPPORTED_MANIFEST_SYNTAX'));
  assert(check('[dependencies]\nui = { package = """gtk4""", version = "0.8" }\n').includes('UNSUPPORTED_MANIFEST_SYNTAX'));
  assert(check("[dependencies]\npitex-shell = { path = '''../pitex-shell''' }\n").includes('UNSUPPORTED_MANIFEST_SYNTAX'));
  assert(check('[dependencies]\nui = { package = "\\u0067tk4", version = "0.8" }\n').includes('GUI_DEPENDENCY'));
}

function report(violations, evidence) {
  violations.sort((a, b) => `${a.code}:${a.path}:${a.message}`.localeCompare(`${b.code}:${b.path}:${b.message}`));
  return {
    tool: 'verify-rust-dag',
    status: violations.length === 0 ? 'pass' : 'fail',
    checks: [{ command: 'static Rust manifest DAG validation', result: violations.length === 0 ? 'pass' : 'fail', evidence }],
    violations
  };
}

if (import.meta.url === pathToFileURL(process.argv[1] ?? '').href) {
  try {
    runSelfTests();
    if (process.argv.includes('--self-test')) {
      process.stdout.write('verify-rust-dag: self-tests passed\n');
      process.exit(0);
    }
    const root = process.argv[2] ? resolve(process.argv[2]) : DEFAULT_ROOT;
    const result = await verifyRustDag({ root });
    process.stdout.write(`${JSON.stringify(result, null, 2)}\n`);
    if (result.status !== 'pass') process.exitCode = 1;
  } catch (error) {
    process.stdout.write(`${JSON.stringify({ tool: 'verify-rust-dag', status: 'fail', checks: [], violations: [{ code: 'INTERNAL_ERROR', path: '', message: error.message }] }, null, 2)}\n`);
    process.exitCode = 1;
  }
}
