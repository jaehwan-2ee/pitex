#!/usr/bin/env node
// The TeX engine is kept twice, PreviewEngine/src/linux and src/macos (C2Rust
// output for each libc). Every engine fix must land in both. This check
// compares the two trees item by item (fn, struct, static, extern decl) on
// tokens, so formatting is ignored and libc spelling is normalized, then fails
// on any difference not recorded in Tools/engine-drift-baseline.txt (the known
// platform differences: AAT fonts, ICU symbol versions, struct stat, ...).
// Usage: node Tools/check-engine-drift.mjs [--update]
import { createHash } from 'node:crypto';
import { readFileSync, readdirSync, writeFileSync } from 'node:fs';
import { dirname, join, posix } from 'node:path';
import { fileURLToPath } from 'node:url';

const ROOT = join(dirname(fileURLToPath(import.meta.url)), '..');
const ENGINE = join(ROOT, 'PreviewEngine/src');
const BASELINE = join(ROOT, 'Tools/engine-drift-baseline.txt');
const walk = (dir, rel = '') => readdirSync(join(dir, rel), { withFileTypes: true }).flatMap((entry) =>
  entry.isDirectory() ? walk(dir, posix.join(rel, entry.name)) : entry.name.endsWith('.rs') ? [posix.join(rel, entry.name)] : []);

const TOKEN = /\s+|\/\/[^\n]*|\/\*[\s\S]*?\*\/|b?r(#*)"[\s\S]*?"\1|b?"(?:\\[\s\S]|[^"\\])*"|b?'(?:\\.|[^'\\])'|'\w+|[A-Za-z_]\w*|\d[\w.]*|::|->|=>|&&|\|\||[<>=!+\-*/%&|^]=|<<|>>|\.\.=?|\S/g;
const SPELLING = [
  [/^__darwin_/, ''], [/^__DARWIN_NULL$/, 'NULL'], [/^__(\w+_t)$/, '$1'],
  [/^__(std(?:err|out|in))p$/, '$1'], [/^__error$/, '__errno_location'],
  [/^fresh\d+$/, 'fresh'], [/^'c_\d+$/, "'c"],
];
function tokens(text) {
  const all = (text.match(TOKEN) ?? []).filter((t) => !/^(\s|\/\/|\/\*)/.test(t))
    .map((t) => SPELLING.reduce((s, [re, to]) => s.replace(re, to), t));
  // C2Rust numbers its goto-emulation blocks at random: `current_block = 9524438463158159541;` and the matching arms.
  const labels = new Set(all.filter((t, i) => all[i - 2] === 'current_block' && all[i - 1] === '=' && /^\d+$/.test(t)));
  // rustfmt and C2Rust disagree on trailing commas and `;` before `}`.
  return all.filter((t, i) => !(t === ',' && ')]}>'.includes(all[i + 1])) && !(t === ';' && all[i + 1] === '}'))
    .map((t, i, a) => (labels.has(t) ? 'N' : t));
}

// fn/struct/impl/extern blocks end at their brace; static/const/type/use at `;`.
function items(toks) {
  const out = [];
  let cur = [], depth = 0;
  for (let i = 0; i < toks.length; i++) {
    const t = toks[i];
    cur.push(t);
    if ('{(['.includes(t)) depth++;
    else if ('})]'.includes(t)) {
      depth--;
      const head = cur.slice(0, cur.indexOf('{'));
      if (depth === 0 && t === '}' && (head.includes('fn') || !head.some((h) => ['static', 'const', 'type', 'let', '='].includes(h)))) { out.push(cur); cur = []; }
    } else if (t === ';' && depth === 0) { out.push(cur); cur = []; }
  }
  if (cur.length) out.push(cur);
  return out;
}
function name(item) {
  let i = 0;
  while (item[i] === '#') for (let d = 0; i < item.length;) { if (item[i] === '[') d++; else if (item[i] === ']' && --d === 0) { i++; break; } i++; }
  const body = item.slice(i);
  const k = body.findIndex((t) => ['fn', 'struct', 'union', 'type', 'const', 'static', 'enum', 'mod', 'trait', 'macro_rules'].includes(t));
  if (body[0] === 'use' || k < 0) return `${body[0]} ${body.slice(1, 8).join(' ')}`;
  return `${body[k]} ${body[k + 1] === 'mut' || body[k + 1] === '!' ? body[k + 2] : body[k + 1]}`;
}
// Item name -> tokens; an extern "C" block contributes each declaration, without parameter names.
function index(file) {
  const map = new Map();
  for (const item of items(tokens(readFileSync(file, 'utf8')))) {
    const brace = item.indexOf('{');
    const isExtern = brace > 0 && item.slice(0, brace).includes('extern') && !item.slice(0, brace).includes('fn');
    const members = isExtern ? items(item.slice(brace + 1, -1)).map((d) => d.filter((t, i) => !(/^\w+$/.test(t) && d[i + 1] === ':' && /^[(,]$/.test(d[i - 1] ?? '')) && !(t === ':' && /^\w+$/.test(d[i - 1]) && /^[(,]$/.test(d[i - 2] ?? '')))) : [item];
    for (const member of members) {
      let key = name(member);
      while (map.has(key)) key += "'"; // repeated `static mut` blocks, `use` lines
      map.set(key, member);
    }
  }
  return map;
}

// Myers diff of two token arrays -> hunks as [removed, added] token strings.
// Common ends are trimmed first; the trace keeps only the live diagonals (O(D^2) ints).
function hunks(a, b) {
  let lo = 0, ha = a.length, hb = b.length;
  while (lo < ha && lo < hb && a[lo] === b[lo]) lo++;
  while (ha > lo && hb > lo && a[ha - 1] === b[hb - 1]) { ha--; hb--; }
  if (lo === ha && lo === hb) return [];
  a = a.slice(lo, ha); b = b.slice(lo, hb);
  const whole = [[a.join(' '), b.join(' ')]];
  if (!a.length || !b.length) return whole;
  const max = a.length + b.length, off = max + 1, v = new Int32Array(2 * max + 3), trace = [];
  v[off + 1] = 0;
  let found = false;
  for (let d = 0; d <= max && !found; d++) {
    if (d > 20000) return whole; // too different to align usefully; one hunk
    trace.push(v.slice(off - d - 1, off + d + 2));
    for (let k = -d; k <= d; k += 2) {
      let x = k === -d || (k !== d && v[off + k - 1] < v[off + k + 1]) ? v[off + k + 1] : v[off + k - 1] + 1;
      let y = x - k;
      while (x < a.length && y < b.length && a[x] === b[y]) { x++; y++; }
      v[off + k] = x;
      if (x >= a.length && y >= b.length) { found = true; break; }
    }
  }
  const ops = [];
  for (let d = trace.length - 1, x = a.length, y = b.length; d > 0; d--) {
    const vd = trace[d], at = (k) => vd[k + d + 1], k = x - y;
    const prev = k === -d || (k !== d && at(k - 1) < at(k + 1)) ? k + 1 : k - 1;
    const px = at(prev), py = px - prev;
    while (x > px && y > py) { ops.push(['=']); x--; y--; }
    ops.push(x === px ? ['+', b[--y]] : ['-', a[--x]]);
  }
  const out = [];
  let cur = null;
  for (const op of ops.reverse()) {
    if (op[0] === '=') { cur = null; continue; }
    if (!cur) out.push(cur = [[], []]);
    cur[op[0] === '-' ? 0 : 1].push(op[1]);
  }
  return out.map(([del, add]) => [del.join(' '), add.join(' ')]);
}

const digest = (del, add) => createHash('sha256').update(`${del}\0${add}`).digest('hex').slice(0, 10);
const linux = walk(join(ENGINE, 'linux')), macos = walk(join(ENGINE, 'macos'));
const current = new Map(); // "file\titem" -> [{hash, del, add}]
for (const file of [...new Set([...linux, ...macos])].sort()) {
  if (!linux.includes(file) || !macos.includes(file)) {
    current.set(`${file}\t(whole file)`, [{ hash: linux.includes(file) ? 'linux-only' : 'macos-only', del: '', add: '' }]);
    continue;
  }
  const a = index(join(ENGINE, 'linux', file)), b = index(join(ENGINE, 'macos', file));
  for (const key of new Set([...a.keys(), ...b.keys()])) {
    const found = hunks(a.get(key) ?? [], b.get(key) ?? []).map(([del, add]) => ({ hash: digest(del, add), del, add }));
    if (found.length) current.set(`${file}\t${key}`, found);
  }
}

if (process.argv.includes('--update')) {
  const lines = [...current].map(([key, found]) => `${key}\t${found.map((h) => h.hash).sort().join(' ')}`).sort();
  writeFileSync(BASELINE, `# Known PreviewEngine/src/linux vs src/macos differences: file, item, then one hash per differing token hunk.\n# Regenerate with: node Tools/check-engine-drift.mjs --update\n${lines.join('\n')}\n`);
  console.log(`check-engine-drift: recorded ${lines.length} items that differ by platform`);
} else {
  const known = new Map(readFileSync(BASELINE, 'utf8').split('\n').filter((l) => l && !l.startsWith('#'))
    .map((l) => { const [file, item, hashes] = l.split('\t'); return [`${file}\t${item}`, hashes.split(' ')]; }));
  const clip = (s) => (s.length > 400 ? `${s.slice(0, 400)} …` : s) || '(nothing)';
  let drift = 0, resolved = 0;
  for (const key of new Set([...current.keys(), ...known.keys()])) {
    const left = [...(known.get(key) ?? [])];
    for (const h of current.get(key) ?? []) {
      const at = left.indexOf(h.hash);
      if (at >= 0) { left.splice(at, 1); continue; }
      drift++;
      console.error(`DRIFT ${key.replace('\t', ' ')}\n  src/linux: ${clip(h.del)}\n  src/macos: ${clip(h.add)}`);
    }
    for (const hash of left) { resolved++; console.error(`RESOLVED ${key.replace('\t', ' ')} ${hash} (no longer differs)`); }
  }
  if (drift || resolved) {
    console.error(`\ncheck-engine-drift: ${drift} new and ${resolved} resolved differences between PreviewEngine/src/linux and src/macos.\n`
      + 'Make the same change in both trees. For a real platform difference, run node Tools/check-engine-drift.mjs --update and commit Tools/engine-drift-baseline.txt.');
    process.exitCode = 1;
  } else console.log(`check-engine-drift: src/linux and src/macos match apart from ${known.size} items with known platform differences`);
}
