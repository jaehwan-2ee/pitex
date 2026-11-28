#!/usr/bin/env node
// Structural invariants of the Mac app sources (Mac/ is an Xcode target, so
// package tests cannot exercise it). Each rule names the crash or bug it
// guards. Matching ignores // comments and is whitespace-tolerant.
// Usage: node Tools/check-mac-source-invariants.mjs [--root DIR]
import { readFileSync, readdirSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const rootArg = process.argv.indexOf('--root');
const ROOT = rootArg > 0 ? resolve(process.argv[rootArg + 1]) : resolve(dirname(fileURLToPath(import.meta.url)), '..');
const failures = [];
const fail = (rule, file, problem, reason) => failures.push(`FAIL ${rule} (${file}): ${problem}\n  why: ${reason}`);
const raw = (file) => readFileSync(join(ROOT, file), 'utf8');
// Drop // comments; "//" right after a non-space (as in https://) is kept.
const code = (file) => raw(file).replace(/(^|\s)\/\/.*$/gm, '$1');
const count = (text, re) => (text.match(new RegExp(re.source, 'g')) ?? []).length;

// Index just past the brace block that opens at or after `from`.
// shortcut: braces inside string literals are counted; fine for these files.
function blockEnd(text, from) {
  let depth = 0;
  for (let i = text.indexOf('{', from); i >= 0 && i < text.length; i++) {
    if (text[i] === '{') depth++;
    else if (text[i] === '}' && --depth === 0) return i + 1;
  }
  return -1;
}
function functionBody(text, name) {
  const at = text.search(new RegExp(`func\\s+${name}\\s*\\(`));
  return at < 0 ? null : text.slice(at, blockEnd(text, at));
}

function popoverRule() {
  const file = 'Mac/Sources/Features/AgentPanel.swift';
  const reason = 'a popover left open while a turn streams made AppKit throw from _postWindowNeedsUpdateConstraints (PR 67); keep one popover, on a button disabled while a turn runs';
  const src = code(file);
  const popovers = count(src, /\.popover\s*\(/);
  if (popovers !== 1) return fail('single-popover', file, `expected exactly one .popover(, found ${popovers}`, reason);
  const pop = src.search(/\.popover\s*\(\s*isPresented\s*:\s*\$coordinator\.showingSessionHistory\b/);
  if (pop < 0) return fail('single-popover', file, 'the popover is not the session-history popover', reason);
  const button = src.lastIndexOf('Button', pop);
  const actionEnd = button < 0 ? -1 : blockEnd(src, button);
  const label = actionEnd < 0 ? null : /^\s*label\s*:\s*/.exec(src.slice(actionEnd));
  const labelEnd = label ? blockEnd(src, actionEnd) : -1;
  const chain = labelEnd < 0 ? '' : src.slice(labelEnd, pop);
  if (labelEnd < 0 || !chain.split('\n').every((line) => !line.trim() || line.trim().startsWith('.')))
    return fail('popover-disabled-while-running', file, 'the history popover is not a modifier of the history Button', reason);
  if (!/\.disabled\s*\(\s*coordinator\.isRunning\s*\)/.test(chain))
    fail('popover-disabled-while-running', file, 'the history Button is not .disabled(coordinator.isRunning)', reason);
}

function consoleFrameRule() {
  const file = 'Mac/Sources/Features/BottomConsoleView.swift';
  const frame = /\.frame\s*\(\s*minWidth\s*:\s*0\s*,\s*idealWidth\s*:\s*0\s*,\s*maxWidth\s*:\s*\.infinity\s*,\s*minHeight\s*:\s*300\s*,\s*idealHeight\s*:\s*360\s*,\s*maxHeight\s*:\s*\.infinity\s*\)/;
  if (!frame.test(code(file))) fail('console-fixed-frame', file, 'the console no longer declares .frame(minWidth: 0, idealWidth: 0, maxWidth: .infinity, minHeight: 300, idealHeight: 360, maxHeight: .infinity)',
    'the console is a split pane; if its size follows its content, streamed text re-dirties constraints until AppKit throws (PR 67)');
}

function splitViewRule() {
  const file = 'Mac/Sources/Features/WorkspaceView.swift';
  const reason = "SwiftUI's VSplitView/HSplitView feed pane content sizes into Auto Layout; dragging the console divider while the assistant streamed made AppKit throw from _postWindowNeedsUpdateConstraints. Splits stay NSSplitView-based with hosts that install no size constraints";
  const src = code(file);
  if (/\b[VH]SplitView\s*[{(]/.test(src)) fail('no-swiftui-split-view', file, 'uses VSplitView or HSplitView', reason);
  if (!/\bEditorConsoleSplitView\s*\(/.test(src)) fail('no-swiftui-split-view', file, 'the editor/console split no longer uses EditorConsoleSplitView', reason);
  const hosts = count(src, /\bNSHostingView\s*\(\s*rootView\s*:/);
  const unsized = count(src, /\.sizingOptions\s*=\s*\[\s*\]/);
  if (hosts === 0 || unsized !== hosts) fail('hosting-view-sizing-options', file, `${hosts} NSHostingView(rootView:) but ${unsized} sizingOptions = []`, reason);
}

function saveWiringRule() {
  const app = 'Mac/Sources/AppShell/PitexApp.swift';
  const build = 'Mac/Sources/Features/BuildSupport.swift';
  const reason = 'in an SSH project, Save on notes.md uploaded it and then started the LaTeX compiler (PR 79); Save and Save All ask BuildInputs, only Build always builds';
  const asks = /saveRemoteSources\s*\(\s*build\s*:\s*await\s+saveStartsBuild\s*\(\s*\)\s*\)/;
  const always = /saveRemoteSources\s*\(\s*build\s*:\s*true\s*\)/;
  const src = code(app);
  for (const name of ['save', 'saveAll']) {
    const body = functionBody(src, name);
    if (!body || !asks.test(body)) fail('save-asks-build-inputs', app, `${name}() does not call saveRemoteSources(build: await saveStartsBuild())`, reason);
  }
  if (always.test(src)) fail('save-asks-build-inputs', app, 'calls saveRemoteSources(build: true)', reason);
  const start = functionBody(code(build), 'startBuild');
  if (!start || !always.test(start)) fail('save-asks-build-inputs', build, 'startBuild() does not call saveRemoteSources(build: true)', reason);
}

function catalogSwitchRule() {
  const file = 'Mac/Sources/Features/AgentCoordinator.swift';
  const reason = 'picking another model of the running backend selects it in place; only a backend switch restarts the agent process (PR 35)';
  const src = code(file);
  const apply = functionBody(src, 'applyCatalog') ?? '';
  const setAt = apply.search(/case\s+\.setModel\b/);
  const switchAt = apply.search(/case\s+\.switchBackend\b/);
  if (setAt < 0 || switchAt < setAt) return fail('catalog-switch-restarts', file, 'applyCatalog has no .setModel arm followed by a .switchBackend arm', reason);
  const setArm = apply.slice(setAt, switchAt);
  const switchArm = apply.slice(switchAt);
  if (/\brestart\s*\(/.test(setArm) || !/\bselectModel\s*\(/.test(setArm)) fail('catalog-switch-restarts', file, 'the .setModel arm must call selectModel and not restart()', reason);
  if (!/\bbeginSwitch\s*\(/.test(switchArm) || /\bselectModel\s*\(/.test(switchArm)) fail('catalog-switch-restarts', file, 'the .switchBackend arm must call beginSwitch and not selectModel', reason);
  if (!/\brestart\s*\(/.test(functionBody(src, 'beginSwitch') ?? '')) fail('catalog-switch-restarts', file, 'beginSwitch does not restart()', reason);
}

function noTodoRule() {
  const reason = 'unfinished-work markers do not ship in product source; track the work in an issue';
  const walk = (dir) => readdirSync(join(ROOT, dir), { withFileTypes: true }).flatMap((entry) =>
    entry.isDirectory() ? walk(join(dir, entry.name)) : entry.name.endsWith('.swift') ? [join(dir, entry.name)] : []);
  const roots = ['Mac/Sources', ...readdirSync(join(ROOT, 'Packages')).map((pkg) => join('Packages', pkg, 'Sources'))];
  for (const file of roots.flatMap((dir) => { try { return walk(dir); } catch { return []; } }))
    raw(file).split('\n').forEach((line, i) => { if (/\/\/\s*TODO:/.test(line)) fail('no-todo-comment', `${file}:${i + 1}`, 'has a // TODO: comment', reason); });
}

for (const rule of [popoverRule, consoleFrameRule, splitViewRule, saveWiringRule, catalogSwitchRule, noTodoRule]) {
  try { rule(); } catch (error) { fail(rule.name, '', error.message, 'a guarded source file is missing or unreadable'); }
}
if (failures.length) { console.error(failures.join('\n')); process.exitCode = 1; }
else console.log('check-mac-source-invariants: 6 rules pass');
