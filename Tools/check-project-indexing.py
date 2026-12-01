#!/usr/bin/env python3
"""Parity and performance regression check for macOS project indexing and TODO scanning.

Usage: check-project-indexing.py <Build/Products/Release>
Exercises WorkspaceModel.parseTodos, TeXProjectResolver (250-file warm resolve +
documentProject), and real WorkspaceModel.open/settle on a 250-file project.
"""
import os
from pathlib import Path
import subprocess
import sys
import tempfile

repo = Path(__file__).resolve().parent.parent
products = Path(sys.argv[1]).resolve()

check = r'''
import AppKit
import Foundation
import LanguageCore

@main struct Check {
    @MainActor static func main() async throws {
        _ = NSApplication.shared
        let root = URL(fileURLWithPath: CommandLine.arguments[1])
        func require(_ condition: Bool, _ message: String) {
            guard condition else { print("FAIL", message); fflush(nil); exit(1) }
        }

        // 1. parseTodos parity and 5 MB speed check.
        let todoSamples = [
            "",
            "% TODO: first\n%   DONE:\tsecond 한글 🚀\n50% discount % TODO: after percent\r\n% not a todo\n% TODO: ",
            "\\section{A}\n% DONE: done\n% TODO: one % DONE: ignored second\n",
            "%% TODO: double percent\n한글 🚀 % DONE: after multibyte\n% TOD",
            "%"
        ]
        let todoURL = root.appendingPathComponent("sample.tex")
        for sample in todoSamples {
            var expected: [DocumentTodoItem] = []
            var lineNo = 1
            for raw in (sample as NSString).components(separatedBy: "\n") {
                var idx = raw.startIndex
                while idx < raw.endIndex, let pct = raw[idx...].firstIndex(of: "%") {
                    var c = raw.index(after: pct)
                    while c < raw.endIndex, raw[c] == " " || raw[c] == "\t" { c = raw.index(after: c) }
                    if raw[c...].hasPrefix("TODO:") {
                        let tail = raw[raw.index(c, offsetBy: 5)...].drop(while: { $0 == " " || $0 == "\t" })
                        expected.append(DocumentTodoItem(file: "sample.tex", url: todoURL, line: lineNo, text: String(tail), done: false))
                        break
                    } else if raw[c...].hasPrefix("DONE:") {
                        let tail = raw[raw.index(c, offsetBy: 5)...].drop(while: { $0 == " " || $0 == "\t" })
                        expected.append(DocumentTodoItem(file: "sample.tex", url: todoURL, line: lineNo, text: String(tail), done: true))
                        break
                    }
                    idx = raw.index(after: pct)
                }
                lineNo += 1
            }
            let actual = WorkspaceModel.parseTodos(sample, file: "sample.tex", url: todoURL)
            require(actual == expected, "parseTodos parity mismatch: \(actual) != \(expected)")
        }
        let bigTodoText = String(repeating: "Some body text with $x^2 + y^2 = z^2$ % ordinary comment\n", count: 90_000) + "% TODO: tail item\n"
        let todoStart = DispatchTime.now().uptimeNanoseconds
        let bigTodos = WorkspaceModel.parseTodos(bigTodoText, file: "big.tex", url: todoURL)
        let todoMs = Double(DispatchTime.now().uptimeNanoseconds - todoStart) / 1_000_000
        require(bigTodos.count == 1 && bigTodos[0].line == 90_001 && bigTodos[0].text == "tail item", "parseTodos big text mismatch")
        require(todoMs < 50, "parseTodos on 5 MB comment-heavy text took \(todoMs) ms (budget < 50 ms)")

        // 2. TeXProjectResolver 250-file warm resolve + documentProject parity & speed.
        let manyRoot = root.appendingPathComponent("many_resolver")
        try FileManager.default.createDirectory(at: manyRoot.appendingPathComponent("chapters"), withIntermediateDirectories: true)
        var mainLines = ["\\documentclass{article}", "\\begin{document}"]
        for i in 0..<250 {
            let ch = manyRoot.appendingPathComponent("chapters/c\(i).tex")
            let todoLine = i % 25 == 0 ? "% TODO: review chapter \(i)\n" : "% ordinary comment\n"
            try "\\section{Ch \(i)}\\label{sec:\(i)}\n\(todoLine)Text for chapter \(i).\n".write(to: ch, atomically: true, encoding: .utf8)
            mainLines.append("\\input{chapters/c\(i)}")
        }
        mainLines.append("\\end{document}\n")
        let manyMain = manyRoot.appendingPathComponent("main.tex")
        try mainLines.joined(separator: "\n").write(to: manyMain, atomically: true, encoding: .utf8)
        let manyFiles = try WorkspaceModel.discoverTexFiles(root: manyRoot, selected: manyRoot, isDirectory: true).files
        var warmResolver = TeXProjectResolver()
        let ch10 = manyRoot.appendingPathComponent("chapters/c10.tex")
        let resolvedFirst = try warmResolver.resolve(active: ch10, files: manyFiles)
        require(resolvedFirst == manyMain.resolvingSymlinksInPath().standardizedFileURL, "Many-file resolve must find main.tex")
        require(warmResolver.diskCache.values.allSatisfy { $0.info.snapshot.tokens.isEmpty },
                "Resolver diskCache must store tokenless snapshots")
        let cachedDisk = warmResolver.diskCache
        let warmStart = DispatchTime.now().uptimeNanoseconds
        var secondResolver = TeXProjectResolver()
        secondResolver.diskCache = cachedDisk
        let resolvedSecond = try secondResolver.resolve(active: ch10, files: manyFiles)
        let manyProject = secondResolver.documentProject(active: ch10, main: resolvedSecond, root: manyRoot, files: manyFiles)
        let warmMs = Double(DispatchTime.now().uptimeNanoseconds - warmStart) / 1_000_000
        require(resolvedSecond == resolvedFirst, "Warm resolve must match cold resolve")
        require(manyProject.tree.first?.path == "main.tex" && manyProject.tree.first?.children?.count == 250,
                "Warm documentProject must include main.tex and all 250 chapters (got \(manyProject.tree.first?.children?.count ?? -1))")
        require(warmMs < 40, "Warm 250-file resolve+documentProject took \(warmMs) ms (budget < 40 ms)")

        // 3. Real WorkspaceModel open + off-actor structure settle on 250-file project.
        let workspace = WorkspaceModel()
        await workspace.open(manyRoot)
        let deadline = ContinuousClock.now + .seconds(15)
        while ContinuousClock.now < deadline {
            if workspace.outlineItems.count == 250 && workspace.labelItems.count == 250 && workspace.todoItems.count == 10 {
                break
            }
            try await Task.sleep(for: .milliseconds(25))
        }
        require(workspace.outlineItems.count == 250, "Expected 250 outline items, got \(workspace.outlineItems.count)")
        require(workspace.labelItems.count == 250, "Expected 250 label items, got \(workspace.labelItems.count)")
        require(workspace.todoItems.count == 10, "Expected 10 todo items, got \(workspace.todoItems.count)")
        require(workspace.documentProject.tree.first?.children?.count == 250,
                "Expected documentProject with 250 children, got \(workspace.documentProject.tree.first?.children?.count ?? -1)")
        await workspace.close()

        print(String(format: "PASS parseTodos (%.2f ms), warm 250-file resolver (%.2f ms), and off-actor workspace settle", todoMs, warmMs))
        fflush(nil)
    }
}
'''

with tempfile.TemporaryDirectory(prefix='pitex-indexing-', dir='/tmp') as directory:
    root = Path(directory)
    source = root / 'Check.swift'
    source.write_text(check)
    app_main = repo / 'Mac/Sources/AppShell/PitexApp.swift'
    stripped = root / 'PitexApp.swift'
    stripped.write_text(app_main.read_text().replace('@main\nstruct PitexApp', 'struct PitexApp'))
    executable = root / 'check'
    subprocess.run([
        'xcrun', 'swiftc', '-O', '-parse-as-library', '-swift-version', '6', '-target', 'arm64-apple-macos15.0',
        '-I', str(products), str(source), str(stripped),
        *[str(p) for p in (repo / 'Mac/Sources').rglob('*.swift') if p != app_main],
        *[str(p) for p in products.glob('*.o')], '-o', str(executable)
    ], check=True)
    env = {**os.environ, 'PI_AGENT_PATH': '/usr/bin/false', 'PI_CODING_AGENT_DIR': str(root / 'pi')}
    subprocess.run([str(executable), str(root)], env=env, check=True, timeout=120)
