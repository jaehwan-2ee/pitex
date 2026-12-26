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

// Every `func name` body in `text`, overloads concatenated.
function functionBodies(text) {
  const bodies = new Map();
  for (const m of text.matchAll(/\bfunc\s+(\w+)\s*[(<]/g)) bodies.set(m[1], (bodies.get(m[1]) ?? '') + text.slice(m.index, blockEnd(text, m.index)));
  return bodies;
}

function snapshotPublishingRule() {
  const app = 'Mac/Sources/AppShell/PitexApp.swift';
  const reason = 'every acknowledged keystroke replaces documentSnapshot; publishing it re-rendered every view observing the workspace (sidebar, console, tabs, menus) per keystroke (PR 110). Views read documentSaveState; only the Markdown preview observes the text, through liveText';
  const src = code(app);
  const published = (name) => new RegExp(`@Published\\s+(?:(?:private|fileprivate|internal|public)(?:\\(set\\))?\\s+)*var\\s+${name}\\b`).test(src);
  if (published('documentSnapshot')) fail('snapshot-not-published', app, 'documentSnapshot is @Published', reason);
  if (!published('documentSaveState')) fail('snapshot-not-published', app, 'documentSaveState is not @Published', reason);
  const commands = [...src.matchAll(/\b(?:struct|extension)\s+WorkspaceCommandContent\b/g)].map((m) => src.slice(m.index, blockEnd(src, m.index)));
  if (!commands.length || commands.some((body) => /\bdocumentSnapshot\b/.test(body))) fail('snapshot-not-published', app, 'WorkspaceCommandContent is missing or reads documentSnapshot', reason);
  for (const view of ['Mac/Sources/Features/WorkspaceView.swift', 'Mac/Sources/Features/Preview.swift'])
    if (/\bdocumentSnapshot\b/.test(code(view))) fail('snapshot-not-published', view, 'reads documentSnapshot', reason);
  if (!/LiveTextObserver\s*\(\s*live\s*:\s*workspace\.liveText\s*\)/.test(code('Mac/Sources/Features/Preview.swift')))
    fail('snapshot-not-published', 'Mac/Sources/Features/Preview.swift', 'the Markdown preview does not observe LiveTextObserver(live: workspace.liveText)', reason);
}

function structureRefreshRule() {
  const app = 'Mac/Sources/AppShell/PitexApp.swift';
  const reason = 'a typing pause refreshes the sidebar; stating every project .tex/.bib, walking the include graph and parsing .bib files cost ~30 ms per pause on main for a 2,000-file project, so the main-actor side only assigns results read by readProjectDisk in Task.detached (PR 162)';
  const src = code(app);
  const bodies = functionBodies(src);
  // shortcut: follows funcs declared in this file only; computed properties and calls into TexCore types are not traced.
  const disk = /\bresourceValues\s*\(|\breadExactUTF8\s*\(|\bTeXProjectResolver\s*\(\s*\)|\bparseBibliography\s*\(|\bLanguageFileSnapshot\s*\(|lineStarts|\breadProjectDisk\s*\(/;
  for (const root of ['refreshBibliography', 'refreshTodos', 'refreshCompletionKeys', 'cachedProjectLabels', 'applyLanguageIndex']) {
    if (!bodies.has(root)) { fail('structure-disk-off-main', app, `func ${root} not found`, reason); continue; }
    const reached = new Set([root]);
    for (const queue = [root]; queue.length;)
      for (const call of bodies.get(queue.shift()).matchAll(/\b(\w+)\b/g)) // calls and function references
        if (bodies.has(call[1]) && !reached.has(call[1])) { reached.add(call[1]); queue.push(call[1]); }
    for (const name of reached) {
      const hit = bodies.get(name).match(disk);
      if (hit) { fail('structure-disk-off-main', app, `main-actor ${root} reaches ${hit[0].trim()} through func ${name}`, reason); break; }
    }
  }
  const refresh = functionBody(src, 'refreshStructure');
  const detached = refresh?.search(/Task\.detached\b[^{]*\{/) ?? -1;
  const inside = detached < 0 ? '' : refresh.slice(detached, blockEnd(refresh, detached));
  if (!/\breadProjectDisk\s*\(/.test(inside)) fail('structure-disk-off-main', app, 'refreshStructure does not call readProjectDisk inside Task.detached', reason);
  const read = functionBody(src, 'readProjectDisk') ?? '';
  for (const call of ['TeXProjectResolver()', 'parseBibliography(', 'modificationTime(', 'scanTodos(', 'scanProjectLabels(', 'buildIndexedStructure('])
    if (!read.includes(call)) fail('structure-disk-off-main', app, `readProjectDisk no longer calls ${call}; move that disk work back off the main actor`, reason);
  if (!/\bresolverDiskCache\s*=/.test(functionBody(src, 'open') ?? '')) fail('structure-disk-off-main', app, 'open() does not keep resolverDiskCache from the detached scan', reason);
}

function staleStructureReadRule() {
  const app = 'Mac/Sources/AppShell/PitexApp.swift';
  const reason = 'refreshBuildTarget (a build, a remote save, a pin toggle) can set a newer documentProject while the detached read runs; the late result must not revert it to the tree of the build target captured at the pause (PR 162)';
  const src = code(app);
  const refresh = functionBody(src, 'refreshStructure') ?? '';
  const apply = refresh.slice(refresh.lastIndexOf('}.value'));
  if (!/automaticBuildTarget\s*==\s*buildMain/.test(apply) || !/projectFiles\s*==\s*files/.test(apply))
    fail('stale-structure-read', app, 'after the detached read, refreshStructure does not compare automaticBuildTarget == buildMain and projectFiles == files', reason);
  const bibliography = functionBody(src, 'refreshBibliography') ?? '';
  const guard = bibliography.search(/\bif\s+resolverInputsCurrent\s*\{/);
  const guardEnd = guard < 0 ? -1 : blockEnd(bibliography, guard);
  const assigns = [...bibliography.matchAll(/\bdocumentProject\s*=\s*disk\.project\b/g)].map((m) => m.index);
  if (guard < 0 || !assigns.length || assigns.some((at) => at < guard || at > guardEnd))
    fail('stale-structure-read', app, 'refreshBibliography assigns documentProject = disk.project outside `if resolverInputsCurrent { }`', reason);
}

function symbolInsertRule() {
  const view = 'Mac/Sources/Features/WorkspaceView.swift';
  const app = 'Mac/Sources/AppShell/PitexApp.swift';
  const reason = 'a Symbols palette click edits the visible, editable document at the caret through the undoable text-view path, and copies to the clipboard only when no such editor shows (PR 117)';
  const pick = functionBody(code(view), 'insertSymbol') ?? '';
  if (!/showingSymbols\s*=\s*false/.test(pick) || !/if\s*!\s*workspace\.insertAtCaret\s*\(\s*symbol\.command\s*\)\s*\{/.test(pick))
    fail('symbol-inserts-at-caret', view, 'insertSymbol does not close the palette and fall back to the clipboard only when insertAtCaret fails', reason);
  if (!/SymbolsPaletteView\s*\(\s*onPick\s*:\s*insertSymbol\s*\)/.test(code(view))) fail('symbol-inserts-at-caret', view, 'SymbolsPaletteView is not wired to insertSymbol', reason);
  if (/\bcopySymbol\b/.test(code(view))) fail('symbol-inserts-at-caret', view, 'a copySymbol path is back; a click must insert at the caret', reason);
  const insert = functionBody(code(app), 'insertAtCaret') ?? '';
  for (const [what, re] of [
    ['gitDiff == nil', /gitDiff\s*==\s*nil/], ['!isClosing', /!\s*isClosing\b/], ['activeDocumentURL != nil', /activeDocumentURL\s*!=\s*nil/],
    ['textView.isEditable', /textView\.isEditable\b/], ['!textView.hasMarkedText()', /!\s*textView\.hasMarkedText\s*\(\s*\)/],
    ['textView.shouldChangeText(in:replacementString:)', /textView\.shouldChangeText\s*\(\s*in\s*:/], ['textView.didChangeText()', /textView\.didChangeText\s*\(\s*\)/],
  ]) if (!re.test(insert)) fail('symbol-inserts-at-caret', app, `insertAtCaret does not check or call ${what}`, reason);
}

function noTodoRule() {
  const reason = 'unfinished-work markers do not ship in product source; track the work in an issue';
  const walk = (dir) => readdirSync(join(ROOT, dir), { withFileTypes: true }).flatMap((entry) =>
    entry.isDirectory() ? walk(join(dir, entry.name)) : entry.name.endsWith('.swift') ? [join(dir, entry.name)] : []);
  const roots = ['Mac/Sources', ...readdirSync(join(ROOT, 'Packages')).map((pkg) => join('Packages', pkg, 'Sources'))];
  for (const file of roots.flatMap((dir) => { try { return walk(dir); } catch { return []; } }))
    raw(file).split('\n').forEach((line, i) => { if (/\/\/\s*TODO:/.test(line)) fail('no-todo-comment', `${file}:${i + 1}`, 'has a // TODO: comment', reason); });
}

function terminalProjectRule() {
  const app = 'Mac/Sources/AppShell/PitexApp.swift';
  const reason = 'the terminal learned of a project change only from its view: after Close Project the next project\'s first command went into the old shell, which was then killed (R9M-01)';
  const src = code(app);
  if (!/projectURL\s*=\s*root\s*\n\s*terminalSession\.setProject\s*\(\s*root\s*\)/.test(src))
    fail('terminal-follows-project', app, 'open does not call terminalSession.setProject(root) where it sets projectURL', reason);
  const teardown = functionBody(src, 'tearDownWorkspace') ?? '';
  if (!/terminalSession\.setProject\s*\(\s*nil\s*\)/.test(teardown))
    fail('terminal-follows-project', app, 'tearDownWorkspace does not call terminalSession.setProject(nil)', reason);
}

function lineTooLongRule() {
  const file = 'Mac/Sources/Features/AgentCoordinator.swift';
  const reason = 'a dropped over-long line ends the turn: like agent_end it reports the file activity, then sends a pending Retry or the queue (R9M-03)';
  const body = functionBody(code(file), 'handleLineTooLong') ?? '';
  const activity = body.search(/agentActivityDidFinish\s*\(/);
  const restart = body.search(/restart\s*\(\s*\)\s*\n\s*return\b/);
  const resend = body.search(/resendRetry\s*\(\s*\)/);
  if (body.search(/takeActivity\s*\(/) < 0 || activity < 0) fail('line-too-long-settles', file, 'handleLineTooLong does not take the activity and call agentActivityDidFinish', reason);
  if (restart < 0 || resend < restart) fail('line-too-long-settles', file, 'handleLineTooLong does not call resendRetry() after the deferred-restart check returns', reason);
}

function foldFindRule() {
  const file = 'Mac/Sources/Features/EditorContainerView.swift';
  const reason = 'a fold brings matches into view without a scroll; after an edit only visible matches were washed, so they stayed bare (R9M-06)';
  const src = code(file);
  const at = src.search(/foldEngine\.onChange\s*=/);
  if (at < 0 || !/\.fillVisibleFindHighlights\s*\(\s*\)/.test(src.slice(at, blockEnd(src, at))))
    fail('fold-fills-find-wash', file, 'foldEngine.onChange does not call fillVisibleFindHighlights()', reason);
}

function folderMoveOrderRule() {
  const file = 'Mac/Sources/Features/WorkspaceFileActions.swift';
  const reason = 'a folder move is recorded before restorePreparedOpenDocuments(moved: true) can publish the new tree, and on Undo/Redo too, or the folder collapses (R9M-07)';
  const src = code(file);
  // Rename, local and remote move, and Undo/Redo: each finished move restores its documents once.
  const restores = [...src.matchAll(/await\s+restorePreparedOpenDocuments\s*\(\s*migration\s*,\s*moved\s*:\s*true\s*\)/g)];
  const late = restores.filter((m) => !/\{\s*workspaceFolderMoves\.append\s*\([^\n]*\)\s*\}\s*$/.test(src.slice(Math.max(0, m.index - 200), m.index)));
  if (restores.length < 4 || late.length)
    fail('folder-move-recorded-first', file, `${late.length} of ${restores.length} restorePreparedOpenDocuments(moved: true) calls do not follow a recorded folder move (expected at least 4)`, reason);
  if (!/workspaceFolderMoves\.removeAll\s*\(\s*\)/.test(functionBody(code('Mac/Sources/AppShell/PitexApp.swift'), 'tearDownWorkspace') ?? ''))
    fail('folder-move-recorded-first', 'Mac/Sources/AppShell/PitexApp.swift', 'tearDownWorkspace does not clear workspaceFolderMoves', reason);
}

function multiCaretStaleRule() {
  const file = 'Mac/Sources/Features/EditorContainerView.swift';
  const reason = 'the clear after an outside edit is async; type-ahead before it must not fan out at stale caret offsets';
  const body = functionBody(code(file), 'insertCommitted') ?? '';
  const diverged = body.search(/clearIfDiverged\s*\(\s*\)/);
  const bounds = body.search(/NSMaxRange\s*\(\s*\$0\s*\)\s*<=\s*length/);
  const edit = body.search(/\.inserting\s*\(/);
  if (diverged < 0 || bounds < 0 || edit < 0 || diverged > bounds || bounds > edit)
    fail('multi-caret-not-stale', file, 'insertCommitted does not call clearIfDiverged() and check every caret against the text length before it edits', reason);
}

function occurrenceKeyWindowRule() {
  const file = 'Mac/Sources/Features/EditorContainerView.swift';
  const reason = 'R10M-03: a window keeps its first responder while it is not key, so Add Next / Select All Occurrences also changed the editors of the other windows';
  const src = code(file);
  for (const name of ['pitexAddNextOccurrence', 'pitexSelectAllOccurrences']) {
    const at = src.search(new RegExp(`forName\\s*:\\s*\\.${name}\\b`));
    const body = at < 0 ? '' : src.slice(at, blockEnd(src, at));
    if (!/\.isKeyWindow\b/.test(body)) fail('occurrence-commands-key-window', file, `the .${name} observer does not check isKeyWindow`, reason);
  }
}

function restorePreviewRecheckRule() {
  const file = 'Mac/Sources/AppShell/PitexApp.swift';
  const reason = 'R10M-05: a target switch during the off-main PDF read let the old target\'s PDF publish as the succeeded build with SyncTeX bound to it';
  const body = functionBody(code(file), 'restoreBuiltPreview') ?? '';
  const read = body.search(/RegularFile\.read\s*\(/);
  const recheck = body.search(/guard\s+projectGeneration\s*==\s*context\s*,\s*projectURL\s*==\s*root\s*,\s*syncTeXEpoch\s*==\s*epoch\s*,\s*!\s*isBuilding\s*,\s*buildSourceURL\s*\(\s*\)\s*==\s*source\s+else\s*\{\s*return\s*\}/);
  const publish = body.search(/retainedPDF\s*=\s*RetainedPDF\s*\(/);
  if (read < 0 || recheck < 0 || publish < 0 || recheck < read || recheck > publish)
    fail('restore-preview-rechecks-after-read', file, 'restoreBuiltPreview does not re-check project, SyncTeX epoch, build state and target between the PDF read and publishing it', reason);
}

function bibliographySplitRefreshRule() {
  const file = 'Mac/Sources/AppShell/PitexApp.swift';
  const reason = 'R10M-06: a reference import into an unsaved .bib shown in the other split pane did not appear there';
  const src = code(file);
  const at = src.search(/func\s+mutateBibliography\s*</);
  const body = at < 0 ? '' : src.slice(at, blockEnd(src, at));
  const apply = body.search(/\.replaceText\s*\(\s*updated\s*\)/);
  const refresh = body.search(/await\s+refreshEditors\s*\(\s*showing\s*:\s*url\s*\)/);
  if (apply < 0 || refresh < apply)
    fail('bibliography-import-refreshes-editors', file, 'mutateBibliography does not refreshEditors(showing: url) after applying to a background session', reason);
}

function failedResumeRedrawsRule() {
  const file = 'Mac/Sources/Features/AgentCoordinator.swift';
  const reason = 'R10L-06: a History row that failed to open left the chat blank while the next message went on in the previous conversation; R11M-02: what was typed for that row must stay in the queue';
  const src = code(file);
  const guardAt = src.indexOf('guard event.responseSucceeded else', src.search(/func\s+handleResponse\s*\(/));
  const block = guardAt < 0 ? '' : src.slice(guardAt, blockEnd(src, guardAt));
  const failed = functionBody(src, 'openingFailed') ?? '';
  const picked = failed.slice(failed.search(/\belse\b/));
  if (!/"switch_session"\s*\{\s*openingFailed\s*\(\s*\)\s*\}/.test(block)
    || !/queue\.paused\s*=\s*true/.test(picked) || !/requestMessages\s*\(\s*\)/.test(picked))
    fail('failed-resume-redraws-chat', file, 'a failed switch_session that the user asked for does not pause the queue and requestMessages() to redraw the active chat', reason);
}

// One function each: what its body must hold, in this order, and what it must not.
function functionBodyRule() {
  const app = 'Mac/Sources/AppShell/PitexApp.swift';
  const coordinator = 'Mac/Sources/Features/AgentCoordinator.swift';
  const retires = 'R11M-01: Don\'t Save retired the document at once; when a later prompt was cancelled it stayed open and every save skipped it without an error';
  const opens = 'R11M-02: a message sent while a History chat was opening went to the conversation before it';
  const dies = 'R11M-12: after the agent process died, the next message started an empty session behind the chat on screen';
  const covered = 'R11M-17: an edit command changed the document hidden under a Git diff';
  const tabs = 'R11M-18: the tab of a file that vanished from disk could not be opened, so its conflict could not be resolved';
  const unsaved = 'R11M-19: entries and TODOs typed in a background tab were missing from the lists and completion until it was saved';
  const checks = [
    [app, 'confirmLocalClose', [/discardedSessions\.insert\(/], /\.retire\s*\(/, retires],
    [app, 'closeDocument', [/confirmLocalClose\(/, /retireSession\(for:\s*url\)/, /pendingWrites\[/], null, retires],
    [app, 'close', [/confirmLocalClose\(/, /registeredSessions\.forEach\s*\{\s*\$0\.retire\(\)\s*\}/, /tearDownWorkspace\(\)/], null, retires],
    [app, 'cancelTerminationPreparation', [/isClosing\s*=\s*false/, /resumeAutosaves\(\)/], null, retires],
    [app, 'resumeAutosaves', [/discardedSessions\s*=\s*\[\]/, /rescheduleAutosave\(/], null, retires],
    ['Mac/Sources/Features/WorkspaceFileActions.swift', 'closeDocumentSilently', [/retireSession\(for:\s*url\)/, /waitForPendingWrite\(/], null, retires],
    ['Mac/Sources/Features/WorkspaceFileActions.swift', 'confirmAndCloseAffectedOpenDocuments', [/confirmLocalClose\(/, /resumeAutosaves\(\)/, /closeDocumentSilently\(/], null, retires],
    ...['beginRemoteSession', 'pullRemote'].map((name) => ['Mac/Sources/Features/RemoteSupport.swift', name, [/\.caseClashes\b/, /showCaseClashes\(/], null,
      'R11M-11: device files that differ only in letter case stay out of the mirror, and the user must be told']),
    [coordinator, 'abandonOpening', [/drainAfterReload\s*=\s*false/, /messagesRequestID\s*=\s*nil/], null, opens],
    [coordinator, 'send', [/let\s+busy\s*=[^\n]*\bdrainAfterReload\b/, /AgentComposer\.route\(running:\s*busy\b/], null, opens],
    [coordinator, 'resume', [/clearTranscript\(\)/, /\.switchSession\(path:[^\n]*id:\s*id\)/, /opening\s*=\s*\(id:\s*id,/, /drainAfterReload\s*=\s*true/], null, opens],
    [coordinator, 'handleResponse', [/"switch_session"\s*\{\s*guard\s+let\s+request\s*=\s*opening,\s*event\.string\("id"\)\s*==\s*request\.id\s+else\s*\{\s*return\s*\}/, /case\s+"get_messages":/, /drainAfterReload\s*=\s*false\s*if\s*!isRunning\s*\{\s*drainQueue\(\)/], null, opens],
    [coordinator, 'processDidExit', [/if\s*!intentionalStop\s*\{\s*rememberChatToReopen\(\)\s*\}/, /abandonOpening\(\)/], null, dies],
    [coordinator, 'restart', [/rememberChatToReopen\(\)/, /shutdown\(\)/], null, dies],
    [coordinator, 'rememberChatToReopen', [/pendingResume\s*=\s*opening\.session/, /AgentSessionHistory\.reopenable\(/, /pendingResume\s*=/], null, dies],
    ...['toggleLineComment', 'surroundSelection', 'wrapInEnvironment'].map((name) => [app, name, [/\beditableTextView\b/], /environment\?\.editor\.textView/, covered]),
    [app, 'formatActiveDocument', [/guard\s+canFormatActiveDocument\b/, /WritingTools\.format\(/, /let\s+textView\s*=\s*self\.editableTextView/], null, covered],
    [app, 'activateDocument', [/matchingProjectFile\(for:\s*url\)\s*\?\?\s*\(openDocuments\.contains\(url\)\s*\?\s*url\s*:\s*nil\)/], null, tabs],
    [app, 'activateAdjacentDocument', [/adjacentDocument\(in:\s*openDocuments\b/], null, tabs],
    [app, 'readProjectDisk', [/resolver\.bufferTexts\s*=\s*bufferTexts/, /unsavedBibliographies:\s*bibFiles\.compactMap/], null, unsaved],
    [app, 'refreshBibliography', [/disk\.unsavedBibliographies/], null, unsaved],
    [app, 'scanTodos', [/resolver\.bufferTexts\[/, /cache\[file\],\s*entry\.key\s*==\s*key/], null, unsaved],
    [app, 'refreshTodosFromDisk', [/resolver\.bufferTexts\s*=\s*buffers/, /scanTodos\(/], null, unsaved],
    [app, 'addTodo', [/\beditableTextView\b/, /NSRange\(location:\s*textView\.selectedRange\(\)\.location,\s*length:\s*0\)/, /replaceCharacters\(in:\s*caret\b/], null, 'R11M-29: the TODO + button replaced the selected text'],
    ['Mac/Sources/Features/EditorFolding.swift', 'attach', [/revealEditedLines\(\)/, /recomputeTask\s*=\s*Task/], null, 'R11M-30: Backspace at the start of the line below a folded block hid that line and the caret'],
    ['Mac/Sources/Features/EditorFolding.swift', 'revealEditedLines', [/hidesRange\(/, /reveal\(carets\)/], null, 'R11M-30: Backspace at the start of the line below a folded block hid that line and the caret'],
    ['Mac/Sources/Features/AgentCoordinator.swift', 'transcriptEntries', [/case "user":\s*entries\.append\(/], null, 'R11L-39: a reopened chat dropped image-only prompts, so Fork and Rewind sent another prompt count than the backend\'s and were refused'],
    ['Mac/Sources/Features/AgentCoordinator.swift', 'handleResponse', [/let\s+prompts\s*=\s*messages\.filter\s*\{\s*\$0\["role"\]\s*as\?\s*String\s*==\s*"user"\s*\}\.count/], null, 'R11L-39: a reopened chat dropped image-only prompts, so Fork and Rewind sent another prompt count than the backend\'s and were refused'],
    [app, 'countWords', [/split\(whereSeparator:\s*\\\.isWhitespace\)/], null, 'R11M-31: a CRLF is one Character, so splitting at "\\n" counted the words around it as one'],
  ];
  for (const [file, name, must, mustNot, reason] of checks) {
    const body = functionBody(code(file), name);
    if (body === null) { fail('function-body', file, `func ${name} not found`, reason); continue; }
    let at = 0;
    for (const re of must) {
      const hit = body.slice(at).search(re);
      if (hit < 0) { fail('function-body', file, `${name}() has no ${re} (in the order of this rule)`, reason); break; }
      at += hit + 1;
    }
    if (mustNot?.test(body)) fail('function-body', file, `${name}() has ${mustNot}`, reason);
  }
}

function propertyRule() {
  const checks = [
    ['Mac/Sources/AppShell/PitexApp.swift', /var\s+editableTextView:\s*NSTextView\?\s*\{\s*guard\s+gitDiff\s*==\s*nil\b/, 'R11M-17: an edit command changed the document hidden under a Git diff'],
    ['Mac/Sources/AppShell/PitexApp.swift', /var\s+canEditActiveDocument:\s*Bool\s*\{[^}]*\bgitDiff\s*==\s*nil\b/, 'R11M-17: an edit command changed the document hidden under a Git diff'],
    ['Mac/Sources/Features/PiAgentProcess.swift', /static\s+var\s+directory:\s*URL\s*\{\s*PiPaths\.managedDirectory\.appendingPathComponent\("node"/, 'R11M-36: with PI_CODING_AGENT_DIR set, installing Node deleted the user\'s node folder beside it'],
    ['Mac/Sources/Features/PiAuthStore.swift', /var\s+managedDirectory:\s*URL\s*\{[\s\S]*?"PI_CODING_AGENT_DIR"[\s\S]*?agentDirectory\.appendingPathComponent\("\.pitex-managed"/, 'R11M-36: with PI_CODING_AGENT_DIR set, installing Node deleted the user\'s node folder beside it'],
    ['Mac/Sources/Features/AgentPanel.swift', /if\s+let\s+command\s*=\s*approval\.command\s*\{\s*ScrollView\s*\{/, 'R11M-04: the approval card cut a long command without saying so; it shows the whole command in a scroll area'],
    ['Mac/Sources/Features/AgentPanel.swift', /if\s+let\s+folder\s*=\s*approval\.toolDetail\?\.otherFolder\(root:\s*projectRoot\)\s*\{\s*Text\(verbatim:\s*folder\)/, 'R11L-99: the approval card did not say that a command runs outside the project folder'],
    ['Mac/Sources/Features/AgentPanel.swift', /if\s+let\s+folder\s*=\s*tool\.otherFolder\(root:\s*projectRoot\)\s*\{\s*Text\(verbatim:\s*folder\)/, 'R11L-99: the tool card did not say that a command ran outside the project folder'],
    ['Mac/Sources/Features/AgentPanel.swift', /if\s+entry\.text\.isEmpty,\s*entry\.images\.isEmpty\s*\{\s*Text\("assistant\.image\.label"\)/, 'R11L-39: a reopened image-only prompt was an empty bubble'],
  ];
  for (const [file, re, reason] of checks) if (!re.test(code(file))) fail('property', file, `no match for ${re}`, reason);
}

function staleLiveRecorderCleanRule() {
  const file = 'Mac/Sources/Features/BuildSupport.swift';
  const reason = 'R11M-05: a final build removed the old live PDF and SyncTeX but kept the live .fls, so Export kept reading a renamed chapter and failed';
  const src = code(file);
  const at = src.search(/let\s+staleStem\s*=/);
  const clean = at < 0 ? '' : src.slice(at, src.indexOf('\n', src.indexOf('BuildOutputCleaner.clean', at)));
  if (!/BuildOutputCleaner\.clean\s*\(\s*\[[^\]]*"\\\(staleStem\)\.fls"/.test(clean))
    fail('final-build-cleans-stale-live-recorder', file, 'the final build does not clean the stale live "\\(staleStem).fls"', reason);
}

function exportRecorderWiringRule() {
  const file = 'Mac/Sources/AppShell/PitexApp.swift';
  const reason = 'R11M-05, R11M-06, R11M-08: Export must ship listings as written and say when the build\'s .fls was stale or absent, or a bundle silently lacks files';
  const body = functionBody(code(file), 'exportSubmissionBundle') ?? '';
  if (!/listings\s*:\s*found\.listings/.test(body))
    fail('export-passes-listings', file, 'exportSubmissionBundle does not pass the resolver\'s listings to SubmissionBundle.export', reason);
  if (!/case\s+\.stale\s*:[^\n]*"submission\.recorder_stale"/.test(body) || !/case\s+\.absent\s*:[^\n]*"submission\.recorder_absent"/.test(body))
    fail('export-reports-recorder-state', file, 'exportSubmissionBundle does not report a stale or absent recorder', reason);
}

function synctexRecordedInputRule() {
  const file = 'Mac/Sources/Features/SyncTeXSupport.swift';
  const reason = 'R11M-13: TeX records \\input{../x} with its `..`, which the SyncTeX parser does not resolve, so a forward query by the cleaned path always found nothing';
  const src = code(file);
  const refresh = functionBody(src, 'refreshBinding') ?? '';
  if (!/recordedInputs\s*\[\s*path\s*\]\s*=\s*input\.recordedPath/.test(refresh) || !/recordedInputs\s*:\s*recordedInputs/.test(refresh))
    fail('synctex-forward-recorded-input', file, 'refreshBinding does not keep each input\'s recorded spelling in the binding', reason);
  const forward = functionBody(src, 'forward') ?? '';
  if (!/let\s+inputPath\s*=\s*binding\.recordedInputs\s*\[\s*matchedInput\.key\s*\]/.test(forward))
    fail('synctex-forward-recorded-input', file, 'forward does not query by the recorded spelling of the input', reason);
}

function sshTypedPathTrimRule() {
  const file = 'Mac/Sources/Features/SSHViews.swift';
  const reason = 'R11M-33: listDirectory takes a path as is so a picked folder ending in a space opens itself; only the typed path is trimmed';
  if (!/\.onSubmit\s*\{\s*go\s*\(\s*pathField\.trimmingCharacters\s*\(\s*in\s*:\s*\.whitespaces\s*\)\s*\)\s*\}/.test(code(file)))
    fail('ssh-typed-path-trimmed', file, 'the folder browser does not trim the typed path before listing it', reason);
}

function gitCLocaleRule() {
  const file = 'Mac/Sources/Features/GitIntegrationView.swift';
  const reason = 'R11M-35: git in another language answers "not a git repository" in words isNotRepositoryError cannot read, so the pane showed an error instead of Initialize';
  const body = functionBody(code(file), 'run') ?? '';
  if (!/"LC_ALL"\s*:\s*"C"/.test(body))
    fail('git-runs-in-c-locale', file, 'GitRunner.run does not run local git with LC_ALL=C', reason);
}

function unstageNoHeadRule() {
  const file = 'Mac/Sources/Features/GitIntegrationView.swift';
  const reason = 'R11M-23: any failed git reset (an index.lock held for a moment) fell through to git rm --cached, which with a HEAD stages every tracked file as deleted';
  const src = code(file);
  const one = functionBody(src, 'unstageGit') ?? '';
  const all = functionBody(src, 'unstageAllGit') ?? '';
  const row = functionBody(src, 'gitRowOperation') ?? '';
  if (count(one, /unstageNoHeadArgs/) !== 1 || !/noHead\s*:\s*GitSupport\.unstageNoHeadArgs\s*\(/.test(one)
      || !/GitSupport\.unstage\s*\(\s*steps\s*,\s*noHead\s*:\s*noHead\s*\)/.test(row)
      || count(all, /unstageAllNoHeadArgs/) !== 1
      || !/GitSupport\.unstage\s*\(\s*\[\s*GitSupport\.unstageAllArgs\s*\(\s*\)\s*\]\s*,\s*noHead\s*:\s*GitSupport\.unstageAllNoHeadArgs\s*\(\s*\)\s*\)/.test(all))
    fail('unstage-rm-cached-only-without-head', file, 'Unstage or Unstage All does not leave git rm --cached to GitSupport.unstage', reason);
}

function gitStatusErrorRule() {
  const file = 'Mac/Sources/Features/GitIntegrationView.swift';
  const reason = 'R11M-16: an SSH project reads status right after every Git operation, and a good read cleared gitError, so a failed Push or Pull vanished at once';
  const body = functionBody(code(file), 'refreshGit') ?? '';
  if (/gitError\s*=\s*nil/.test(body) || count(body, /gitError\s*=\s*GitSupport\.errorAfterStatusRead\s*\(/) !== 3)
    fail('git-status-read-keeps-operation-error', file, 'refreshGit does not set gitError only through GitSupport.errorAfterStatusRead after each read', reason);
}

function round12AssistSwiftRule() {
  const coordinator = 'Mac/Sources/Features/AgentCoordinator.swift';
  const panel = 'Mac/Sources/Features/AgentPanel.swift';
  const apple = 'Mac/Sources/Features/AppleFMSession.swift';
  const app = 'Mac/Sources/AppShell/PitexApp.swift';
  const card = 'R12M-02: the general approval card showed six lines of a longer request, so the user approved what the card did not show';
  const signIn = 'R12L-03: after a sign-in to Claude with the panel open, models, commands and capabilities stayed empty and the saved model was not applied';
  const grants = 'R12M-03: "Always allow" on one Apple on-device command let every later shell command run without a card, also in a new chat';
  const link = 'R12M-43: a file link whose name is composed otherwise than on disk did nothing';
  const left = 'R12M-44: New chat during an answer brought the cut-off answer and its error into the new chat, and what was typed for it went to the old one';
  const history = 'R12M-46: History said there are no conversations until the agent had started';
  const tools = 'R12M-47: a tool card kept spinning after the agent died or the backend changed';
  const crashed = 'R12M-48: after a crash New chat and History did nothing, and the next message went to the crashed chat';
  const unsent = 'R12M-49: a message that could not be sent stayed as a bubble, and Fork and Rewind then counted one prompt too many';
  // What the body of each function must hold, in this order.
  const bodies = [
    [coordinator, 'connect', [/requestBackendState\(\)/], signIn],
    [coordinator, 'requestBackendState', [/\.getState\b/, /\.getAvailableModels\b/, /\.getSessionStats\b/, /\.getCommands\b/], signIn],
    [coordinator, 'handle', [/if\s+drainAfterReload,\s*absorbLeftTurn\(event\)\s*\{\s*return\s*\}/, /switch\s+event\.type/], left],
    [coordinator, 'handle', [/case\s+"backend_reconnected":[^}]*?\brequestBackendState\(\)/], signIn],
    [coordinator, 'handle', [/case\s+"agent_end":/, /finishTurnRows\(\)/, /noteTurnEnd\(/], tools],
    [coordinator, 'absorbLeftTurn', [/AgentLeftTurn\.step\(eventType:\s*event\.type,\s*newChat:\s*newChatRequest\s*!=\s*nil\)/, /noteTool\(/, /isRunning\s*=\s*false/, /agentActivityDidFinish\(/], left],
    [coordinator, 'newSession', [/clearTranscript\(\)/, /pendingResume\s*=\s*nil/, /\.newSession,\s*id:\s*id\)/, /sessionFile\s*=\s*nil/], crashed],
    [coordinator, 'newSession', [/newChatRequest\s*=\s*id/, /drainAfterReload\s*=\s*true/], left],
    [coordinator, 'abandonOpening', [/newChatRequest\s*=\s*nil/], left],
    [coordinator, 'drainQueue', [/guard\b[^\n]*!drainAfterReload\b/], left],
    [coordinator, 'handleResponse', [/"new_session"\s*\{\s*guard\s+let\s+request\s*=\s*newChatRequest,\s*event\.string\("id"\)\s*==\s*request\s+else\s*\{\s*return\s*\}/,
      /"new_session"\s*\{\s*openingFailed\(\)\s*\}/, /case\s+"new_session":/, /"cancelled"\][^\n]*openingFailed\(\)/, /drainAfterReload\s*=\s*false\s*drainQueue\(\)/], left],
    [coordinator, 'listPastSessions', [/sessionDirectory\s*\?\?\s*root\.map\s*\{\s*Self\.sessionDirectory\(for:/], history],
    [coordinator, 'finishTurnRows', [/finalizeEntries\(\)/, /\.role\s*==\s*\.tool\s*&&\s*transcript\[index\]\.status\s*==\s*\.running/, /\.status\s*=\s*\.canceled/], tools],
    ...['processDidExit', 'shutdown', 'handleLineTooLong'].map((name) => [coordinator, name, [/finishTurnRows\(\)/], tools]),
    [coordinator, 'resume', [/clearTranscript\(\)/, /guard\s+let\s+process,\s*process\.isRunning\s+else/, /pendingResume\s*=\s*session/, /prepare\(\)/], crashed],
    [coordinator, 'dispatch', [/await\s+persistDirtySessions\(\)/, /chat\s*==\s*chatGeneration/, /if\s+let\s+problem\b/, /refuse\(/, /drainRequest\?\.id\s*==\s*id/, /let\s+requestID\s*=\s*id\s*\?\?\s*UUID\(\)\.uuidString/, /process\.send\(\.prompt\(/, /id:\s*requestID\)/, /pendingPrompts\.record\(id:\s*requestID/], unsent],
    [coordinator, 'handleResponse', [/pendingPrompts\.resolve\(id:\s*event\.string\("id"\),\s*accepted:\s*event\.responseSucceeded/, /case\s+\.append\(/, /appendPrompt\(/, /case\s+\.restore\(/, /refuse\(/], unsent],
    [coordinator, 'appendPrompt', [/role:\s*\.user\b/], unsent],
    [coordinator, 'refuse', [/draftImages\s*=\s*images\s*\+\s*draftImages/, /returnedDraft\s*=/], unsent],
    [apple, 'send', [/case\s+\.newSession:/, /cancelTurn\(\)/, /forgetGrants\(\)/], grants],
    [apple, 'run', [/AppleFMTools\.permission\(for:\s*name,\s*arguments:\s*arguments,\s*granted:\s*host\.grants\(\)\)/, /AppleFMTools\.grantKey\(for:\s*name,\s*arguments:\s*arguments\)/, /host\.grant\(key,\s*token:/], grants],
  ];
  for (const [file, name, must, reason] of bodies) {
    const src = code(file);
    // One function of that name must hold them all: AppleFMSession.swift has two named `run`.
    const missing = [...src.matchAll(new RegExp(`func\\s+${name}\\s*\\(`, 'g'))].map(({ index }) => {
      let rest = src.slice(index, blockEnd(src, index));
      return must.find((re) => {
        const hit = rest.search(re);
        rest = rest.slice(hit + 1);
        return hit < 0;
      }) ?? null;
    });
    if (!missing.includes(null)) fail('round12-assistant', file, missing.length ? `${name}() has no ${missing[0]} (in the order of this rule)` : `func ${name} not found`, reason);
  }
  if (/role:\s*\.user\b|appendPrompt\(/.test(functionBody(code(coordinator), 'dispatch') ?? ''))
    fail('prompt-acceptance', coordinator, 'dispatch adds a user row before the backend accepts the message', unsent);
  const text = code(panel);
  const general = text.slice(text.search(/private\s+var\s+toolBody\b/), text.search(/private\s+var\s+buttons\b/));
  if (!/else\s+if\s+!approval\.detail\.isEmpty\s*\{\s*ScrollView\s*\{\s*Text\(verbatim:\s*approval\.detail\)/.test(general) || /\.lineLimit\s*\(/.test(general))
    fail('round12-assistant', panel, 'the general approval card does not show the whole detail in a ScrollView', card);
  if (/newSession\(\)\s*\}\s*label:\s*\{[^}]*\}[^}]*\.disabled\(\s*coordinator\.connection/.test(text)) fail('round12-assistant', panel, 'New chat is disabled without a live agent', crashed);
  if (!/onChange\(of:\s*coordinator\.returnedDraft,\s*initial:\s*true\)/.test(text)) fail('round12-assistant', panel, 'the composer does not take a returned message, also when the panel comes back later', unsent);
  if (!/coordinator\.openFile\s*=\s*\{\s*\[weak self\]\s*url,\s*line\s+in\s*guard\s+let\s+self,\s*let\s+file\s*=\s*self\.matchingProjectFile\(for:\s*url\)/.test(code(app)))
    fail('round12-assistant', app, 'openFile does not look the file up with matchingProjectFile(for: url)', link);
}

function round12BuildRule() {
  const support = 'Mac/Sources/Features/BuildSupport.swift';
  const events = functionBody(code(support), 'handleBuildEvent') ?? '';
  if (!/case\s+let\s+\.issuesReplaced\s*\(\s*issues\s*\)\s*:\s*pendingBuildIssues\s*=\s*\[\]\s*buildIssues\s*=\s*issues\b/.test(events))
    fail('build-issues-of-last-run', support, 'handleBuildEvent does not put the issues of .issuesReplaced in place of the listed and the waiting ones',
      'R12M-10: warnings of a first LaTeX run that a later run settled stayed in the Issues list');
  const app = 'Mac/Sources/AppShell/PitexApp.swift';
  const clamp = functionBody(code(app), 'clampedProjectRoot') ?? '';
  if (!/\|\|\s*!resolvedPath\.hasPrefix\(home\.path\s*\+\s*"\/"\)\s*&&\s*FileStamp\.crossesVolumeRoot\(from:\s*resolvedDir,\s*to:\s*resolvedDir\)[^{]*\{\s*return\s+selectedDir\b/.test(clamp))
    fail('project-root-not-a-drive', app, 'clampedProjectRoot takes a volume root such as /Volumes/USB for a project',
      'R12M-56: a paper that reads a file from another folder of a USB drive opened the whole drive as its project');
}

function round12ExportRule() {
  const file = 'Mac/Sources/AppShell/PitexApp.swift';
  const reason = 'R12M-24: the .fls of an SSH build names the device\'s folder; when this Mac has a folder of that path too, only the app can say that the build did not run in it';
  const body = functionBody(code(file), 'exportSubmissionBundle') ?? '';
  if (!/let\s+onDevice\s*=\s*remote\s*!=\s*nil/.test(body) || !/submissionInputs\s*\([^\n]*projectRoot\s*:\s*root,[^\n]*onDevice\s*:\s*onDevice\s*\)/.test(body))
    fail('export-says-build-on-device', file, 'exportSubmissionBundle must pass the project boundary and SSH build location', reason);
}

function round12RefsRule() {
  const file = 'Mac/Sources/Features/WorkspaceFileActions.swift';
  const src = code(file);
  const has = (name, res) => { const body = functionBody(src, name) ?? ''; return res.every((re) => re.test(body)); };
  if (/renameatx_np/.test(src) || !has('containedRename', [/ProjectContainment\.rename\(from,\s*to:\s*to\)/]))
    fail('rename-without-exclusive-flag', file, 'containedRename does not go through ProjectContainment.rename', 'R12M-16: SMB, NFS and FAT volumes have no RENAME_EXCL, so every rename and move there failed');
  for (const name of ['renameWorkspaceItemNow', 'moveWorkspaceItemsNow', 'performReverseMoveNow'])
    if (!has(name, [/noteUnwritableReferences\(/]))
      fail('unwritable-references-reported', file, `${name} does not report the references TeX cannot follow`, 'R12M-26: a reference left at the old name breaks the next build, and nothing said so');
  if (!has('planSequentialTeXReferenceUpdates', [/remote\s*==\s*nil[^\n]*volumeSupportsCaseSensitiveNamesKey/, /caseInsensitive:\s*caseInsensitive/]))
    fail('references-fold-case-with-the-volume', file, 'the reference plan does not ask the volume about letter case', 'R12M-58: a reference that differed only in letter case kept the old name');
  if (!has('planSequentialTeXReferenceUpdates', [/\["tex",\s*"cls",\s*"sty"\]/]))
    fail('references-in-classes', file, 'the reference plan does not read local classes and styles', 'R12M-28: a class or style that a local class loads was never followed');
  if (!has('dropSnippetForEditor', [/snippet\.leftOut/, /workspaceOperationNotice\s*=\s*notice/]))
    fail('drop-names-left-out-files', file, 'dropSnippetForEditor does not name the files it left out', 'R12M-29: a dropped file whose name TeX cannot read broke the build, or vanished without a word');
}

function round12SshRule() {
  const app = 'Mac/Sources/AppShell/PitexApp.swift';
  const src = code(app);
  const alone = 'R12M-01: Save As in an SSH project saved and uploaded every open document, so the original lost its earlier text on the device; only the new file goes up';
  const saveAs = functionBody(src, 'saveAs') ?? '';
  const upload = functionBody(code('Mac/Sources/Features/RemoteSupport.swift'), 'uploadSavedAs') ?? '';
  if (count(saveAs, /uploadSavedAs\(path\.rawValue,\s*text:\s*snapshot\.text,\s*in:\s*current\)/) !== 2
      || !/==\s*snapshot\.path\s*\{\s*if\s+let\s+problem\s*=\s*await\s+persistDirtySessions\(onlyPaths:\s*\[snapshot\.path\.rawValue\]\)/.test(saveAs)
      || /saveAll\s*\(|saveRemoteSources\s*\(|pushRemote\s*\(/.test(saveAs + upload)
      || !/validateSaveAs\(path\.rawValue,[\s\S]*?snapshot\.text\.write\(/.test(saveAs)
      || !/pushRemoteReport\(only:\s*\[path\]\)\.get\(\)[\s\S]*?verifySavedAs\(path,\s*text:\s*text,\s*report:\s*report\)/.test(upload))
    fail('ssh-save-as-uploads-one-file', app, 'saveAs must validate, upload and verify only the selected file', alone);
  const kept = 'R12M-31: with an Assistant that would not stop, "Close Without Uploading" dropped unsaved text that was in neither copy, and a quit its recovery copy too';
  const may = functionBody(src, 'mayCloseWithoutUploading') ?? '';
  if (!/flushEditors\(\)\s*if\s+let\s+unsaved\s*=\s*await\s+persistDirtySessions\(\)\s*\{\s*showSaveFailure\(unsaved\)\s*return\s+false\s*\}\s*return\s+confirmCloseWithoutUploading\(/.test(may))
    fail('ssh-close-keeps-unsaved-text', app, 'mayCloseWithoutUploading does not write the unsaved text to the local copy before it asks', kept);
  for (const name of ['closeDocument', 'prepareForTermination', 'close']) {
    const body = functionBody(src, name) ?? '';
    if (count(body, /if\s+await\s+!(?:self\.)?mayCloseWithoutUploading\(problem:\s*problem\)/) !== 2 || /confirmCloseWithoutUploading\s*\(/.test(body))
      fail('ssh-close-keeps-unsaved-text', app, `${name}() closes without uploading before the unsaved text is in the local copy`, kept);
  }
}

function round12GitRule() {
  const git = 'Mac/Sources/Features/GitIntegrationView.swift';
  const files = 'Mac/Sources/Features/WorkspaceFileActions.swift';
  const view = 'Mac/Sources/Features/WorkspaceView.swift';
  const commits = 'R12M-04: with the staged list emptied elsewhere, Commit fell back to git commit -am and took files the user had not staged';
  const covered = 'R12M-15: the merge banner changed the document hidden under a Git diff';
  const caret = 'R12M-50: replacing the whole text sent the caret to the end of the file';
  const engine = 'R12M-39: latexdiff ignored the document\'s % !TEX program and typeset with another engine than the build';
  const whole = /shouldChangeText\(|replaceCharacters\(/;
  const checks = [
    [git, 'commitGit', [/let\s+status\s*=\s*gitStatus/, /GitSupport\.parseStatus\(fresh\.stdout/, /if\s+GitSupport\.commitScopeChanged\(shown:\s*status,\s*now:\s*freshStatus\)\s*\{\s*return\b/, /GitRunner\.runSteps\(steps/], null, commits],
    [git, 'resolveEditorConflict', [/guard\s+let\s+textView\s*=\s*editableTextView\b/], /environment\?\.editor\.textView/, covered],
    [git, 'resolveEditorConflict', [/EditorMacAdapter\.replaceChangedText\(of:\s*textView,\s*with:\s*resolved\)/], whole, caret],
    [files, 'applyTeXReferenceUpdates', [/replaceReferences\(in:\s*textView,\s*with:\s*update\.updatedText\)/], whole, caret],
    [files, 'revertRecordedReferenceUpdates', [/replaceReferences\(in:\s*textView,\s*with:\s*pair\.original\)/], whole, caret],
    [files, 'replaceReferences', [/WritingTools\.caretLocation\(textView\.selectedRange\(\)\.location,\s*in:\s*textView\.string,\s*formatted:\s*text\)/, /EditorMacAdapter\.replaceChangedText\(of:\s*textView,\s*with:\s*text,\s*caret:\s*caret\)/], null, caret],
    [git, 'latexdiffGit', [/buildCommand\(field:\s*buildCommandText\)/, /engineSettingStage/, /runLatexdiff\([\s\S]*?engineSetting:\s*engineSetting\)/], null, engine],
    [git, 'runLatexdiff', [/TeXMagicComments\.parseHeader\(header\)\.engine/, /ExactEquationProfile\.resolve\(buildCommand:\s*buildCommand,\s*documentEngine:\s*document,\s*engineSetting:\s*engineSetting\)/, /GitSupport\.latexdiffEngine\(build:\s*build\?\.engine\.rawValue,\s*command:\s*buildCommand,\s*document:\s*document\?\.rawValue\)/, /latexdiffCompileArgs\(engine,/], null, engine],
  ];
  for (const [file, name, must, mustNot, reason] of checks) {
    const body = functionBody(code(file), name) ?? '';
    let at = 0;
    for (const re of must) {
      const hit = body.slice(at).search(re);
      if (hit < 0) { fail('round12-git', file, `${name}() has no ${re} (in the order of this rule)`, reason); break; }
      at += hit + 1;
    }
    if (mustNot?.test(body)) fail('round12-git', file, `${name}() has ${mustNot}`, reason);
  }
  const src = code(view);
  const at = src.search(/var\s+mergeConflictBanner\b/);
  if (at < 0 || !/\.disabled\(workspace\.gitDiff\s*!=\s*nil\)/.test(src.slice(at, blockEnd(src, at))))
    fail('round12-git', view, 'mergeConflictBanner is not .disabled(workspace.gitDiff != nil)', covered);
}

function round12EditorRule() {
  const folding = 'Mac/Sources/Features/EditorFolding.swift';
  const moved = 'R12M-51: folds were matched by nearest header line without the edit, so text typed above a folded block opened it and folded its neighbour';
  const src = code(folding);
  const body = (name) => functionBody(src, name) ?? '';
  if (!/\.headerStart\s*=[^;}]*\bEditorText\.offset\s*\(/.test(body('noteEdit')))
    fail('folds-follow-edits', folding, 'noteEdit does not move the folded headers with EditorText.offset', moved);
  if (count(body('findRegions'), /headerStart\s*:/) !== 2)
    fail('folds-follow-edits', folding, 'findRegions does not record where every header starts', moved);
  for (const name of ['attach', 'recompute'])
    if (!/\bcarryFolds\s*\(\s*from\s*:/.test(body(name))) fail('folds-follow-edits', folding, `${name} does not carry the folds over with carryFolds`, moved);
  const shell = 'Packages/TexApp/Sources/MacPlatform/TerminalShellView.swift';
  if (!/environment\s*=\s*TerminalEnvironment\.variables\s*\(/.test(functionBody(code(shell), 'startShell') ?? ''))
    fail('terminal-shell-locale', shell, 'startShell does not take its environment from TerminalEnvironment.variables',
      'R12M-54: an app opened from Finder has no LANG, so the shell printed Korean file names as ???');
}

const rules = [popoverRule, consoleFrameRule, splitViewRule, saveWiringRule, catalogSwitchRule, snapshotPublishingRule, structureRefreshRule, staleStructureReadRule, symbolInsertRule, terminalProjectRule, lineTooLongRule, foldFindRule, folderMoveOrderRule, multiCaretStaleRule, occurrenceKeyWindowRule, restorePreviewRecheckRule, bibliographySplitRefreshRule, failedResumeRedrawsRule, functionBodyRule, propertyRule, staleLiveRecorderCleanRule, exportRecorderWiringRule, synctexRecordedInputRule, sshTypedPathTrimRule, gitCLocaleRule, unstageNoHeadRule, gitStatusErrorRule, round12AssistSwiftRule, noTodoRule, round12BuildRule, round12ExportRule, round12RefsRule, round12SshRule, round12GitRule, round12EditorRule];
for (const rule of rules) {
  try { rule(); } catch (error) { fail(rule.name, '', error.message, 'a guarded source file is missing or unreadable'); }
}
if (failures.length) { console.error(failures.join('\n')); process.exitCode = 1; }
else console.log(`check-mac-source-invariants: ${rules.length} rules pass`);
