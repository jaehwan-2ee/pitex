import AppKit
import BuildCore
import Darwin
import DocumentSessionCore
import EditorMacAdapter
import Foundation
import ProjectCore
import ProjectFeature
import RemoteCore
import TexDomain

/// A change refused because a folder on the way to `path` is now a link or gone.
struct WorkspaceContainmentError: LocalizedError {
    let path: String
    var errorDescription: String? { "“\(path)” is no longer inside the project folder, so it was left alone." }
}

/// A failed Replace whose replaced item could not be put back.
struct WorkspaceStrandedReplacementError: LocalizedError {
    let underlying: any Error
    let name: String
    var errorDescription: String? {
        "\(underlying.localizedDescription) “\(name)” could not be put back and is in the Trash."
    }
}

enum WorkspaceReferenceUpdateDecision: Equatable {
    case update
    case skip
    case cancel
}

private struct FileIdentity: Equatable, Sendable {
    let dev: dev_t
    let ino: ino_t

    static func of(_ url: URL) -> FileIdentity? {
        var st = stat()
        guard lstat(url.path, &st) == 0 else { return nil }
        return FileIdentity(dev: st.st_dev, ino: st.st_ino)
    }
}

private struct TrashedItemRecord: Sendable {
    let original: URL
    let trashed: URL
    let identity: FileIdentity?
}

@MainActor
private final class UndoCreatedItemsBox {
    var createdURLs: [URL]
    var replacedPairs: [TrashedItemRecord]
    var trashedCreatedPairs: [TrashedItemRecord] = []

    init(createdURLs: [URL], replacedPairs: [TrashedItemRecord]) {
        self.createdURLs = createdURLs
        self.replacedPairs = replacedPairs
    }
}

@MainActor
private final class UndoTrashedItemsBox {
    var pairs: [TrashedItemRecord]

    init(pairs: [TrashedItemRecord]) {
        self.pairs = pairs
    }
}

@MainActor
private final class UndoMovedItemsBox {
    var moves: [(oldPath: String, newPath: String, isDirectory: Bool)]
    var replacedPairs: [TrashedItemRecord]
    let updateReferences: Bool
    /// Post-move relative path → (pre-move text, post-move updated text) for files
    /// actually modified by the forward Update References pass.
    var forwardAppliedUpdates: [String: (original: String, updated: String)]

    init(
        moves: [(oldPath: String, newPath: String, isDirectory: Bool)],
        replacedPairs: [TrashedItemRecord],
        updateReferences: Bool,
        forwardAppliedUpdates: [String: (original: String, updated: String)] = [:]
    ) {
        self.moves = moves
        self.replacedPairs = replacedPairs
        self.updateReferences = updateReferences
        self.forwardAppliedUpdates = forwardAppliedUpdates
    }
}

@MainActor
private final class WorkspaceUndoStep {
    private let action: @MainActor (WorkspaceModel) -> Void
    init(_ action: @escaping @MainActor (WorkspaceModel) -> Void) { self.action = action }
    func run(_ workspace: WorkspaceModel) { action(workspace) }
}

extension WorkspaceModel {
    // MARK: - Serialization & writability guard

    func enqueueWorkspaceUndo(_ work: @escaping @MainActor () async -> Void) {
        let previous = workspaceUndoQueue
        workspaceUndoQueue = Task { @MainActor in
            _ = await previous?.value
            await work()
        }
    }

    func waitForWorkspaceUndo() async {
        while let pending = workspaceUndoQueue {
            await pending.value
            if workspaceUndoQueue == pending { break }
        }
    }

    /// Every command that changes project files asks here first: false,
    /// with a notice, while the project is read-only or a copy still writes into it.
    func ensureWritableProject() -> Bool {
        guard capabilityLease?.access == .readWrite else {
            workspaceOperationNotice = "This project was opened read-only."
            return false
        }
        // One operation at a time: a later one could act on a folder the copy still writes into.
        if let projectURL, externalCopyRoots.contains(projectURL) {
            workspaceOperationNotice = "Wait for the current file operation to finish."
            return false
        }
        return true
    }

    // MARK: - Editor file drop

    /// Builds a LaTeX or Markdown snippet for files dragged into the active editor.
    func dropSnippetForEditor(urls: [URL], optionPressed: Bool) -> String? {
        guard let root = projectURL, let activeURL = activeDocumentURL else { return nil }
        let fileManager = FileManager.default
        let projectRelativePaths: [String] = urls.compactMap { rawURL in
            let url = rawURL.standardizedFileURL
            var isDir: ObjCBool = false
            guard fileManager.fileExists(atPath: url.path, isDirectory: &isDir), !isDir.boolValue else {
                return nil
            }
            return try? Self.relativePath(for: url, root: root).rawValue
        }
        guard !projectRelativePaths.isEmpty else { return nil }
        let activeRel = try? Self.relativePath(for: activeURL, root: root).rawValue
        let baseDir = editorSnippetBaseDirectory(root: root, active: activeURL)
        let activeText = environment?.editor.text ?? documentSnapshot?.text ?? ""
        let snippet = WorkspaceDropSnippet.snippet(
            for: projectRelativePaths,
            baseDirectory: baseDir,
            activeDocumentRelativePath: activeRel,
            activeDocumentText: activeText,
            activeDocumentIsMarkdown: activeDocumentIsMarkdown,
            preferInclude: optionPressed
        )
        if !snippet.leftOut.isEmpty {
            let names = snippet.leftOut.map(WorkspacePathRules.lastPathComponent).joined(separator: ", ")
            let notice = "Not inserted: \(names). TeX cannot read a file name with %, #, a brace or a backslash, or a bibliography name with a comma or a space."
            // A drag over the editor asks again at every move of the pointer.
            if workspaceOperationNotice != notice { workspaceOperationNotice = notice }
        }
        return snippet.text
    }

    /// The project directory editor snippets are relative to: the
    /// Markdown file's own folder, else the build target's.
    private func editorSnippetBaseDirectory(root: URL, active: URL) -> String {
        let baseURL = activeDocumentIsMarkdown ? active : (buildSourceURL() ?? active)
        return WorkspacePathRules.parentDirectory(of: (try? Self.relativePath(for: baseURL, root: root).rawValue) ?? "")
    }

    /// ⌘V with an image on the clipboard: saves it as `figures/pasted-N.png`
    /// beside the snippet base and inserts its `\includegraphics` (or
    /// Markdown image) in place of `selection`, through the same copy and
    /// drop paths as dragging a file in from Finder.
    func pasteImageForEditor(_ png: Data, replacing selection: NSRange) -> Bool {
        guard let root = projectURL, let active = activeDocumentURL, let editor = environment?.editor,
              ensureWritableProject() else { return false }
        let directory = WorkspacePathRules.join(directory: editorSnippetBaseDirectory(root: root, active: active), name: "figures")
        let existing = (try? FileManager.default.contentsOfDirectory(atPath: root.appendingPathComponent(directory).path)) ?? []
        let name = WorkspacePathRules.pastedImageName(existingNames: Set(existing))
        let staging = FileManager.default.temporaryDirectory.appendingPathComponent("pitex-paste-\(UUID().uuidString)")
        let staged = staging.appendingPathComponent(name)
        do {
            try FileManager.default.createDirectory(at: staging, withIntermediateDirectories: true)
            try png.write(to: staged)
        } catch {
            workspaceOperationNotice = error.localizedDescription
            return false
        }
        let textAtPaste = editor.text
        Task { @MainActor [weak self] in
            defer { try? FileManager.default.removeItem(at: staging) }
            var copied: [URL] = []
            guard let self,
                  await copyExternalItems([staged], intoDirectory: directory,
                                          resolveConflict: { _, _ in (.keepBoth, false) },
                                          onCopied: { copied = $0 }),
                  let saved = copied.first else { return }
            // Edits made while copying move the paste target; fall back to the caret.
            let inserted = environment?.editor === editor && (editor.text.sameUTF8(textAtPaste)
                ? editor.performFileDrop(copied, at: selection.location, replacing: selection.length)
                : editor.performFileDrop(copied))
            // Another tab or an input method took the editor meanwhile: say where the image went.
            if !inserted {
                workspaceOperationNotice = String(format: String(localized: "workspace.pasted_image_not_inserted"),
                                                  saved.lastPathComponent)
            }
        }
        return true
    }

    // MARK: - Context / system actions

    func copyPaths(for relativePaths: [String], relative: Bool) {
        guard let root = projectURL else { return }
        let lines: [String]
        if relativePaths.isEmpty {
            if relative {
                lines = ["."]
            } else if let remote {
                lines = [remote.project.remoteRoot]
            } else {
                lines = [root.path]
            }
        } else if relative {
            lines = relativePaths
        } else {
            lines = relativePaths.map { rel in
                let url = root.appendingPathComponent(rel)
                if let remote {
                    return remote.sync.remotePath(for: url) ?? url.path
                }
                return url.path
            }
        }
        let pasteboard = NSPasteboard.general
        pasteboard.clearContents()
        pasteboard.setString(lines.joined(separator: "\n"), forType: .string)
    }

    func revealInFinder(relativePaths: [String]) {
        guard let root = projectURL else { return }
        if remote != nil {
            workspaceOperationNotice = String(localized: "workspace.ssh_finder_unavailable")
            return
        }
        let urls = relativePaths.isEmpty
            ? [root]
            : relativePaths.map { root.appendingPathComponent($0) }
        NSWorkspace.shared.activateFileViewerSelecting(urls)
    }

    func openWithDefaultApp(relativePaths: [String]) {
        guard let root = projectURL else { return }
        if remote != nil {
            workspaceOperationNotice = String(localized: "workspace.ssh_default_app_unavailable")
            return
        }
        let urls = relativePaths.map { root.appendingPathComponent($0) }
        for url in urls {
            _ = NSWorkspace.shared.open(url)
        }
    }

    func openInTerminal(relativePath: String?) {
        guard let root = projectURL else { return }
        let targetDirURL: URL
        if let relativePath, !relativePath.isEmpty {
            let candidate = root.appendingPathComponent(relativePath)
            var isDir: ObjCBool = false
            if FileManager.default.fileExists(atPath: candidate.path, isDirectory: &isDir), isDir.boolValue {
                targetDirURL = candidate
            } else {
                targetDirURL = candidate.deletingLastPathComponent()
            }
        } else {
            targetDirURL = root
        }
        if let remote {
            let remoteDir = remote.sync.remotePath(for: targetDirURL) ?? remote.project.remoteRoot
            do {
                let command = try remote.sync.client.interactiveShellCommand(in: remoteDir)
                consoleSection = .terminal
                bottomPanelVisible = true
                terminalSession.send(command)
            } catch {
                workspaceOperationNotice = error.localizedDescription
            }
        } else {
            consoleSection = .terminal
            bottomPanelVisible = true
            terminalSession.openDirectory(targetDirURL)
        }
    }

    func setMainFile(relativePath: String) {
        guard let root = projectURL else { return }
        let url = root.appendingPathComponent(relativePath).standardizedFileURL
        guard url.pathExtension.lowercased() == "tex" else { return }
        setPinnedBuildTarget(pinnedBuildTarget?.standardizedFileURL == url ? nil : url)
    }

    // MARK: - Interactive prompts

    func promptAndCreateWorkspaceFile(inDirectory directory: String) {
        guard let name = promptForName(
            title: String(localized: "workspace.prompt_new_file_title"),
            message: String(localized: "workspace.prompt_new_file_message"),
            defaultValue: "untitled.tex",
            selectStem: true
        ) else { return }
        Task { await createWorkspaceFile(named: name, inDirectory: directory) }
    }

    func promptAndCreateWorkspaceFolder(inDirectory directory: String) {
        guard let name = promptForName(
            title: String(localized: "workspace.prompt_new_folder_title"),
            message: String(localized: "workspace.prompt_new_folder_message"),
            defaultValue: "chapters",
            selectStem: false
        ) else { return }
        Task { await createWorkspaceFolder(named: name, inDirectory: directory) }
    }

    // MARK: - Create file / folder

    @discardableResult
    func createWorkspaceFile(named name: String, inDirectory directory: String, registerUndo: Bool = true) async -> Bool {
        guard !isClosing, let root = projectURL, ensureWritableProject() else { return false }
        workspaceOperationNotice = nil
        if let problem = WorkspacePathRules.validateItemName(name) {
            workspaceOperationNotice = problem
            return false
        }
        let relativePath = WorkspacePathRules.join(directory: directory, name: name)
        let targetURL = root.appendingPathComponent(relativePath).standardizedFileURL
        if FileManager.default.fileExists(atPath: targetURL.path) {
            workspaceOperationNotice = String(format: String(localized: "workspace.conflict_title"), name)
            return false
        }
        let initialText = targetURL.pathExtension.lowercased() == "tex"
            ? NewDocumentFormat.latex.initialText
            : ""
        let data = Data(initialText.utf8)

        if let remote {
            do {
                try await remote.sync.createRemoteFile(relativePath, content: data)
            } catch {
                workspaceOperationNotice = error.localizedDescription
                return false
            }
        } else {
            await MirrorWrites.shared.enter()
            let written = Result {
                try Self.makeContainedFolders(directory, in: root)
                let parent = try Self.containedParent(relativePath, in: root)
                let descriptor = openat(parent.descriptor, parent.name, O_WRONLY | O_CREAT | O_EXCL | O_NOFOLLOW | O_CLOEXEC, 0o666)
                guard descriptor >= 0 else { throw NSError(domain: NSPOSIXErrorDomain, code: Int(errno)) }
                let handle = FileHandle(fileDescriptor: descriptor, closeOnDealloc: true)
                try handle.write(contentsOf: data)
                try handle.close()
            }
            MirrorWrites.shared.leave()
            if case let .failure(error) = written {
                workspaceOperationNotice = error.localizedDescription
                return false
            }
            if registerUndo {
                let box = UndoCreatedItemsBox(createdURLs: [targetURL], replacedPairs: [])
                registerUndoForCreatedItems(box, actionName: String(localized: "workspace.undo_new_file"))
            }
        }
        await rescanProjectNow()
        workspaceSelectRequest = [relativePath]
        if Self.isSourceFile(targetURL) {
            await activateDocument(targetURL)
        }
        refreshGit()
        return true
    }

    @discardableResult
    func createWorkspaceFolder(named name: String, inDirectory directory: String, registerUndo: Bool = true) async -> Bool {
        guard !isClosing, let root = projectURL, ensureWritableProject() else { return false }
        workspaceOperationNotice = nil
        if let problem = WorkspacePathRules.validateItemName(name) {
            workspaceOperationNotice = problem
            return false
        }
        let relativePath = WorkspacePathRules.join(directory: directory, name: name)
        let targetURL = root.appendingPathComponent(relativePath).standardizedFileURL
        if FileManager.default.fileExists(atPath: targetURL.path) {
            workspaceOperationNotice = String(format: String(localized: "workspace.conflict_title"), name)
            return false
        }

        if let remote {
            do {
                try await remote.sync.createRemoteDirectory(relativePath)
            } catch {
                workspaceOperationNotice = error.localizedDescription
                return false
            }
        } else {
            await MirrorWrites.shared.enter()
            let created = Result {
                try Self.makeContainedFolders(directory, in: root)
                let parent = try Self.containedParent(relativePath, in: root)
                guard mkdirat(parent.descriptor, parent.name, 0o777) == 0 else {
                    throw NSError(domain: NSPOSIXErrorDomain, code: Int(errno))
                }
            }
            MirrorWrites.shared.leave()
            if case let .failure(error) = created {
                workspaceOperationNotice = error.localizedDescription
                return false
            }
            if registerUndo {
                let box = UndoCreatedItemsBox(createdURLs: [targetURL], replacedPairs: [])
                registerUndoForCreatedItems(box, actionName: String(localized: "workspace.undo_new_folder"))
            }
        }
        await rescanProjectNow()
        workspaceSelectRequest = [relativePath]
        refreshGit()
        return true
    }

    // MARK: - Rename (with TeX reference update offer)

    @discardableResult
    func renameWorkspaceItem(
        at relativePath: String,
        to newName: String,
        isDirectory: Bool,
        confirmReferenceUpdates: (([TeXReferenceFileUpdate]) -> WorkspaceReferenceUpdateDecision)? = nil,
        registerUndo: Bool = true
    ) async -> Bool {
        await withFileOperation {
            await renameWorkspaceItemNow(
                at: relativePath, to: newName, isDirectory: isDirectory,
                confirmReferenceUpdates: confirmReferenceUpdates, registerUndo: registerUndo
            )
        }
    }

    private func renameWorkspaceItemNow(
        at relativePath: String,
        to newName: String,
        isDirectory: Bool,
        confirmReferenceUpdates: (([TeXReferenceFileUpdate]) -> WorkspaceReferenceUpdateDecision)?,
        registerUndo: Bool
    ) async -> Bool {
        guard !isClosing, let root = projectURL, ensureWritableProject() else { return false }
        workspaceOperationNotice = nil
        if let problem = WorkspacePathRules.validateItemName(newName) {
            workspaceOperationNotice = problem
            return false
        }
        let parent = WorkspacePathRules.parentDirectory(of: relativePath)
        let newRelativePath = WorkspacePathRules.join(directory: parent, name: newName)
        guard newRelativePath != relativePath else { return false }

        let oldURL = root.appendingPathComponent(relativePath).standardizedFileURL
        let newURL = root.appendingPathComponent(newRelativePath).standardizedFileURL
        guard FileManager.default.fileExists(atPath: oldURL.path) else {
            workspaceOperationNotice = "“\(relativePath)” no longer exists."
            return false
        }
        let caseOnly = Self.isSameFileInode(oldURL, newURL)
        if !caseOnly {
            if FileManager.default.fileExists(atPath: newURL.path) {
                workspaceOperationNotice = String(format: String(localized: "workspace.conflict_title"), newName)
                return false
            }
            if let remote {
                let existingRemote = (try? await remote.sync.remoteEntriesExist([newRelativePath])) ?? []
                if existingRemote.contains(newRelativePath) {
                    workspaceOperationNotice = String(format: String(localized: "workspace.conflict_title"), newName)
                    return false
                }
            }
        }

        // Scan project TeX references before touching disk so Cancel leaves everything untouched.
        let plannedReferences = await planSequentialTeXReferenceUpdates(
            moves: [(oldPath: relativePath, newPath: newRelativePath, isDirectory: isDirectory)]
        )
        let plannedUpdates = plannedReferences.updates
        var shouldUpdateReferences = false
        if !plannedUpdates.isEmpty {
            let decision = confirmReferenceUpdates?(plannedUpdates)
                ?? promptForReferenceUpdates(newName: newName, updates: plannedUpdates)
            switch decision {
            case .cancel: return false
            case .update: shouldUpdateReferences = true
            case .skip: shouldUpdateReferences = false
            }
        }

        guard let migration = await prepareOpenDocumentsForMove(from: relativePath, to: newRelativePath) else {
            return false
        }

        if let remote {
            do {
                try await remote.sync.moveRemoteItem(from: relativePath, to: newRelativePath, overwrite: false)
            } catch {
                await restorePreparedOpenDocuments(migration, moved: false)
                workspaceOperationNotice = error.localizedDescription
                return false
            }
        } else {
            await MirrorWrites.shared.enter()
            let moved = Result {
                try Self.containedRename(relativePath, to: newRelativePath, in: root, caseOnly: caseOnly)
            }
            MirrorWrites.shared.leave()
            if case let .failure(error) = moved {
                await restorePreparedOpenDocuments(migration, moved: false)
                workspaceOperationNotice = error.localizedDescription
                return false
            }
        }

        // Recorded before the restore, which can rescan and publish the renamed tree.
        if isDirectory { workspaceFolderMoves.append((relativePath, newRelativePath)) }
        await restorePreparedOpenDocuments(migration, moved: true)
        await rescanProjectNow()

        var appliedRefUpdates: [String: (original: String, updated: String)] = [:]
        if shouldUpdateReferences {
            appliedRefUpdates = await applyTeXReferenceUpdates(
                plannedReferences,
                moves: [(oldPath: relativePath, newPath: newRelativePath, isDirectory: isDirectory)]
            )
        }
        noteUnwritableReferences(plannedReferences)

        if remote == nil && registerUndo {
            let box = UndoMovedItemsBox(
                moves: [(oldPath: relativePath, newPath: newRelativePath, isDirectory: isDirectory)],
                replacedPairs: [],
                updateReferences: shouldUpdateReferences,
                forwardAppliedUpdates: appliedRefUpdates
            )
            registerUndoForMovedItems(box, actionName: String(localized: "workspace.undo_rename"))
        }
        workspaceSelectRequest = [newRelativePath]
        refreshGit()
        return true
    }

    // MARK: - Duplicate

    @discardableResult
    func duplicateWorkspaceItems(_ relativePaths: [String], registerUndo: Bool = true) async -> [String] {
        guard !isClosing, let root = projectURL, ensureWritableProject() else { return [] }
        workspaceOperationNotice = nil
        let targets = WorkspacePathRules.topLevelPaths(relativePaths)
        guard !targets.isEmpty else { return [] }

        var createdPaths: [String] = []
        var createdURLs: [URL] = []

        for sourceRel in targets {
            let sourceURL = root.appendingPathComponent(sourceRel).standardizedFileURL
            var isDirObj: ObjCBool = false
            guard FileManager.default.fileExists(atPath: sourceURL.path, isDirectory: &isDirObj) else { continue }
            let isDir = isDirObj.boolValue
            let parentRel = WorkspacePathRules.parentDirectory(of: sourceRel)
            let parentURL = parentRel.isEmpty ? root : root.appendingPathComponent(parentRel)
            var siblings = Set((try? FileManager.default.contentsOfDirectory(atPath: parentURL.path)) ?? [])
            var destName = WorkspacePathRules.duplicateName(
                for: sourceURL.lastPathComponent,
                isDirectory: isDir,
                existingNames: siblings
            )
            var destRel = WorkspacePathRules.join(directory: parentRel, name: destName)

            if let remote {
                while ((try? await remote.sync.remoteEntriesExist([destRel])) ?? []).contains(destRel) {
                    siblings.insert(destName)
                    destName = WorkspacePathRules.duplicateName(
                        for: sourceURL.lastPathComponent,
                        isDirectory: isDir,
                        existingNames: siblings
                    )
                    destRel = WorkspacePathRules.join(directory: parentRel, name: destName)
                }
                do {
                    try await remote.sync.duplicateRemoteItem(from: sourceRel, to: destRel)
                    createdPaths.append(destRel)
                } catch {
                    workspaceOperationNotice = error.localizedDescription
                }
            } else {
                let destURL = root.appendingPathComponent(destRel).standardizedFileURL
                await MirrorWrites.shared.enter()
                // A large folder copies off the main actor so the window keeps responding.
                let copied = await Task.detached { [destRel] in
                    Result {
                        let parent = try Self.containedParent(destRel, in: root)
                        // shortcut: copyItem acts by path; a swap inside the call window is not caught, upgrade if NSFileManager gains an fd form.
                        try withExtendedLifetime(parent) { try FileManager.default.copyItem(at: sourceURL, to: destURL) }
                    }
                }.value
                MirrorWrites.shared.leave()
                switch copied {
                case .success:
                    createdPaths.append(destRel)
                    createdURLs.append(destURL)
                case let .failure(error):
                    workspaceOperationNotice = error.localizedDescription
                }
            }
        }

        if remote == nil && registerUndo && !createdURLs.isEmpty {
            let box = UndoCreatedItemsBox(createdURLs: createdURLs, replacedPairs: [])
            registerUndoForCreatedItems(box, actionName: String(localized: "workspace.undo_duplicate"))
        }
        // The device copied its own file, which may be newer than the mirror's.
        if remote != nil, !createdPaths.isEmpty { await pullRemote() }
        await rescanProjectNow()
        if !createdPaths.isEmpty { workspaceSelectRequest = createdPaths }
        refreshGit()
        return createdPaths
    }

    // MARK: - Move to Trash (never permanent delete)

    @discardableResult
    func trashWorkspaceItems(_ relativePaths: [String], registerUndo: Bool = true) async -> Bool {
        guard !isClosing, let root = projectURL else { return false }
        workspaceOperationNotice = nil
        if remote != nil {
            workspaceOperationNotice = String(localized: "workspace.ssh_trash_unavailable")
            return false
        }
        guard ensureWritableProject() else { return false }
        let targets = WorkspacePathRules.topLevelPaths(relativePaths)
        guard !targets.isEmpty else { return false }

        guard await confirmAndCloseAffectedOpenDocuments(for: targets, root: root) else { return false }
        if let pinned = pinnedBuildTarget?.standardizedFileURL,
           Self.isURL(pinned, coveredBy: targets, root: root) {
            setPinnedBuildTarget(nil)
        }

        var trashedPairs: [TrashedItemRecord] = []
        await MirrorWrites.shared.enter()
        for rel in targets {
            let url = root.appendingPathComponent(rel).standardizedFileURL
            guard FileManager.default.fileExists(atPath: url.path) else { continue }
            do {
                if let record = try Self.trashContainedRecord(url, in: root) {
                    trashedPairs.append(record)
                }
            } catch {
                workspaceOperationNotice = error.localizedDescription
            }
        }
        MirrorWrites.shared.leave()

        if registerUndo && !trashedPairs.isEmpty {
            let box = UndoTrashedItemsBox(pairs: trashedPairs)
            registerUndoForTrashedItems(box, actionName: String(localized: "workspace.undo_trash"))
        }
        await rescanProjectNow()
        refreshGit()
        return !trashedPairs.isEmpty
    }

    // MARK: - Move within tree (drag and drop)

    @discardableResult
    func moveWorkspaceItems(
        _ sourceRelativePaths: [String],
        intoDirectory targetDirectory: String,
        resolveConflict: ((String, Bool) -> (choice: WorkspaceConflictChoice, applyToAll: Bool))? = nil,
        confirmReferenceUpdates: (([TeXReferenceFileUpdate]) -> WorkspaceReferenceUpdateDecision)? = nil,
        registerUndo: Bool = true
    ) async -> Bool {
        await withFileOperation {
            await moveWorkspaceItemsNow(
                sourceRelativePaths, intoDirectory: targetDirectory, resolveConflict: resolveConflict,
                confirmReferenceUpdates: confirmReferenceUpdates, registerUndo: registerUndo
            )
        }
    }

    private func moveWorkspaceItemsNow(
        _ sourceRelativePaths: [String],
        intoDirectory targetDirectory: String,
        resolveConflict: ((String, Bool) -> (choice: WorkspaceConflictChoice, applyToAll: Bool))?,
        confirmReferenceUpdates: (([TeXReferenceFileUpdate]) -> WorkspaceReferenceUpdateDecision)?,
        registerUndo: Bool
    ) async -> Bool {
        guard !isClosing, let root = projectURL, ensureWritableProject() else { return false }
        workspaceOperationNotice = nil
        let topLevel = WorkspacePathRules.topLevelPaths(sourceRelativePaths)
        var sources: [WorkspaceTransferSource] = []
        for rel in topLevel {
            let url = root.appendingPathComponent(rel).standardizedFileURL
            var isDirObj: ObjCBool = false
            guard FileManager.default.fileExists(atPath: url.path, isDirectory: &isDirObj) else { continue }
            guard WorkspacePathRules.canMove(sourcePath: rel, intoDirectory: targetDirectory, isDirectory: isDirObj.boolValue) else {
                continue
            }
            sources.append(WorkspaceTransferSource(
                sourcePath: rel,
                name: url.lastPathComponent,
                isDirectory: isDirObj.boolValue
            ))
        }
        guard !sources.isEmpty else { return false }

        let destDirURL = targetDirectory.isEmpty ? root : root.appendingPathComponent(targetDirectory)
        var existingNames = Set((try? FileManager.default.contentsOfDirectory(atPath: destDirURL.path)) ?? [])
        if let remote {
            let candidatePaths = sources.map { WorkspacePathRules.join(directory: targetDirectory, name: $0.name) }
            let remoteExisting = (try? await remote.sync.remoteEntriesExist(candidatePaths)) ?? []
            for path in remoteExisting {
                existingNames.insert(WorkspacePathRules.lastPathComponent(of: path))
            }
        }

        // Two sources may share a name (a/x.tex and b/x.tex): the first one answers for it, and
        // Replace is not offered, since it would replace one dragged item with the other.
        let existingNamesFolded = Set(existingNames.map(\.foldedFileName))
        let sourceByName = Dictionary(sources.map { ($0.name.foldedFileName, $0) }, uniquingKeysWith: { first, _ in first })
        let repeatedNames = Set(Dictionary(grouping: sources, by: { $0.name.foldedFileName }).filter { $0.value.count > 1 }.keys)
        var rememberedChoice: WorkspaceConflictChoice?
        let hasMultiple = sources.count > 1
        let sourcePaths = sources.map(\.sourcePath)
        let plan = WorkspaceTransferPlanner.plan(
            sources: sources,
            destinationDirectory: targetDirectory,
            existingDestinationNames: existingNames
        ) { name in
            // Replace is not offered for a folder that holds a dragged item (`docs/docs` onto `docs`)
            // or for a name reserved by an earlier item in this transfer.
            let allowReplace = existingNamesFolded.contains(name.foldedFileName)
                && !repeatedNames.contains(name.foldedFileName)
                && self.allowsReplaceForConflict(
                    name: name,
                    destDirURL: destDirURL,
                    sourceIsDirectory: sourceByName[name.foldedFileName]?.isDirectory ?? false
                ) && !WorkspacePathRules.replacingEndangersSource(
                    WorkspacePathRules.join(directory: targetDirectory, name: name), sourcePaths: sourcePaths
                )
            if let rememberedChoice, (rememberedChoice != .replace || allowReplace) {
                return rememberedChoice
            }
            let resolved = resolveConflict?(name, hasMultiple)
                ?? promptForConflict(name: name, allowApplyToAll: hasMultiple, allowReplace: allowReplace)
            if resolved.applyToAll { rememberedChoice = resolved.choice }
            if resolved.choice == .replace && !allowReplace { return .skip }
            return resolved.choice
        }
        guard !plan.cancelled, !plan.items.isEmpty else { return false }

        // Fold reference updates sequentially across all moves so multi-file moves never clobber one another.
        let plannedMoves = plan.items.map { (oldPath: $0.sourcePath, newPath: $0.destinationPath, isDirectory: $0.isDirectory) }
        let mergedReferences = await planSequentialTeXReferenceUpdates(moves: plannedMoves)
        let mergedRefUpdates = mergedReferences.updates
        var shouldUpdateReferences = false
        if !mergedRefUpdates.isEmpty {
            let label = plan.items.count == 1
                ? WorkspacePathRules.lastPathComponent(of: plan.items[0].destinationPath)
                : "\(plan.items.count) items"
            let decision = confirmReferenceUpdates?(mergedRefUpdates)
                ?? promptForReferenceUpdates(newName: label, updates: mergedRefUpdates)
            switch decision {
            case .cancel: return false
            case .update: shouldUpdateReferences = true
            case .skip: shouldUpdateReferences = false
            }
        }

        var completedMoves: [(oldPath: String, newPath: String, isDirectory: Bool)] = []
        var replacedTrashPairs: [TrashedItemRecord] = []

        for item in plan.items {
            if item.replacesExisting {
                // Close/confirm any open documents at the destination before replacing them.
                guard await confirmAndCloseAffectedOpenDocuments(
                    for: [item.destinationPath], root: root, insideFileOperation: true
                ) else { continue }
            }
            guard let migration = await prepareOpenDocumentsForMove(
                from: item.sourcePath,
                to: item.destinationPath
            ) else { continue }

            let dstURL = root.appendingPathComponent(item.destinationPath).standardizedFileURL
            if let remote {
                do {
                    try await remote.sync.moveRemoteItem(
                        from: item.sourcePath,
                        to: item.destinationPath,
                        overwrite: item.replacesExisting
                    )
                    if item.isDirectory { workspaceFolderMoves.append((item.sourcePath, item.destinationPath)) }
                    await restorePreparedOpenDocuments(migration, moved: true)
                    completedMoves.append((item.sourcePath, item.destinationPath, item.isDirectory))
                } catch {
                    await restorePreparedOpenDocuments(migration, moved: false)
                    workspaceOperationNotice = error.localizedDescription
                }
            } else {
                let srcURL = root.appendingPathComponent(item.sourcePath).standardizedFileURL
                await MirrorWrites.shared.enter()
                var failure: (any Error)?
                do {
                    try Self.makeContainedFolders(WorkspacePathRules.parentDirectory(of: item.destinationPath), in: root)
                    if let pair = try await installReplacing(
                        dstURL, from: srcURL, replaces: item.replacesExisting, in: root,
                        install: { try Self.containedRename(item.sourcePath, to: item.destinationPath, in: root) }
                    ) {
                        replacedTrashPairs.append(pair)
                    }
                } catch {
                    failure = error
                }
                MirrorWrites.shared.leave()
                if let failure {
                    await restorePreparedOpenDocuments(migration, moved: false)
                    workspaceOperationNotice = failure.localizedDescription
                } else {
                    if item.isDirectory { workspaceFolderMoves.append((item.sourcePath, item.destinationPath)) }
                    await restorePreparedOpenDocuments(migration, moved: true)
                    completedMoves.append((item.sourcePath, item.destinationPath, item.isDirectory))
                }
            }
        }

        await rescanProjectNow()

        var appliedRefUpdates: [String: (original: String, updated: String)] = [:]
        if shouldUpdateReferences && !completedMoves.isEmpty {
            appliedRefUpdates = await applyTeXReferenceUpdates(mergedReferences, moves: completedMoves)
        }
        noteUnwritableReferences(mergedReferences.restricted(to: completedMoves))

        if remote == nil && registerUndo && !completedMoves.isEmpty {
            let box = UndoMovedItemsBox(
                moves: completedMoves,
                replacedPairs: replacedTrashPairs,
                updateReferences: shouldUpdateReferences,
                forwardAppliedUpdates: appliedRefUpdates
            )
            registerUndoForMovedItems(box, actionName: String(localized: "workspace.undo_move"))
        }
        if !completedMoves.isEmpty {
            workspaceSelectRequest = completedMoves.map(\.newPath)
        }
        refreshGit()
        return !completedMoves.isEmpty
    }

    // MARK: - Copy from Finder (drag and drop)

    @discardableResult
    func copyExternalItems(
        _ externalURLs: [URL],
        intoDirectory targetDirectory: String,
        resolveConflict: ((String, Bool) -> (choice: WorkspaceConflictChoice, applyToAll: Bool))? = nil,
        registerUndo: Bool = true,
        onCopied: (([URL]) -> Void)? = nil
    ) async -> Bool {
        guard !isClosing, let root = projectURL, ensureWritableProject() else { return false }
        // The copy leaves the main actor, so the project can change meanwhile.
        let remote = self.remote
        workspaceOperationNotice = nil
        let rootPath = root.standardizedFileURL.path
        let destDirURL = (targetDirectory.isEmpty ? root : root.appendingPathComponent(targetDirectory)).standardizedFileURL

        var sources: [WorkspaceTransferSource] = []
        for rawURL in externalURLs {
            let url = rawURL.standardizedFileURL
            var isDirObj: ObjCBool = false
            guard FileManager.default.fileExists(atPath: url.path, isDirectory: &isDirObj) else { continue }
            // Dropping a file/folder from Finder onto its own folder is a no-op (must never trash itself on Replace).
            let candidateDest = destDirURL.appendingPathComponent(url.lastPathComponent).standardizedFileURL
            if Self.isSameFileInode(url, candidateDest) { continue }
            if isDirObj.boolValue {
                let srcPrefix = url.path.hasSuffix("/") ? url.path : url.path + "/"
                if destDirURL.path == url.path || destDirURL.path.hasPrefix(srcPrefix) || rootPath == url.path || rootPath.hasPrefix(srcPrefix) {
                    continue
                }
            }
            sources.append(WorkspaceTransferSource(
                sourcePath: url.path,
                name: url.lastPathComponent,
                isDirectory: isDirObj.boolValue
            ))
        }
        guard !sources.isEmpty else { return false }

        var existingNames = Set((try? FileManager.default.contentsOfDirectory(atPath: destDirURL.path)) ?? [])
        if let remote {
            let candidatePaths = sources.map { WorkspacePathRules.join(directory: targetDirectory, name: $0.name) }
            let remoteExisting = (try? await remote.sync.remoteEntriesExist(candidatePaths)) ?? []
            for path in remoteExisting {
                existingNames.insert(WorkspacePathRules.lastPathComponent(of: path))
            }
        }

        // Two sources may share a name (a/x.tex and b/x.tex): the first one answers for it, and
        // Replace is not offered, since it would replace one dragged item with the other.
        let existingNamesFolded = Set(existingNames.map(\.foldedFileName))
        let sourceByName = Dictionary(sources.map { ($0.name.foldedFileName, $0) }, uniquingKeysWith: { first, _ in first })
        let repeatedNames = Set(Dictionary(grouping: sources, by: { $0.name.foldedFileName }).filter { $0.value.count > 1 }.keys)
        var rememberedChoice: WorkspaceConflictChoice?
        let hasMultiple = sources.count > 1
        // A Finder drop of an item inside this project: Replace never trashes the folder holding it.
        let realRoot = root.resolvingSymlinksInPath().standardizedFileURL.path
        let projectSourcePaths = sources.compactMap { source -> String? in
            let real = URL(fileURLWithPath: source.sourcePath).resolvingSymlinksInPath().standardizedFileURL.path
            return real.hasPrefix(realRoot + "/") ? String(real.dropFirst(realRoot.count + 1)) : nil
        }
        let plan = WorkspaceTransferPlanner.plan(
            sources: sources,
            destinationDirectory: targetDirectory,
            existingDestinationNames: existingNames,
            protectedPaths: projectSourcePaths
        ) { name in
            let allowReplace = existingNamesFolded.contains(name.foldedFileName)
                && !repeatedNames.contains(name.foldedFileName)
                && self.allowsReplaceForConflict(
                    name: name,
                    destDirURL: destDirURL,
                    sourceIsDirectory: sourceByName[name.foldedFileName]?.isDirectory ?? false
                ) && !WorkspacePathRules.replacingEndangersSource(
                    WorkspacePathRules.join(directory: targetDirectory, name: name), sourcePaths: projectSourcePaths
                )
            if let rememberedChoice, (rememberedChoice != .replace || allowReplace) {
                return rememberedChoice
            }
            let resolved = resolveConflict?(name, hasMultiple)
                ?? promptForConflict(name: name, allowApplyToAll: hasMultiple, allowReplace: allowReplace)
            if resolved.applyToAll { rememberedChoice = resolved.choice }
            if resolved.choice == .replace && !allowReplace { return .skip }
            return resolved.choice
        }
        guard !plan.cancelled, !plan.items.isEmpty else { return false }

        var copiedPaths: [String] = []
        var copiedURLs: [URL] = []
        var replacedTrashPairs: [TrashedItemRecord] = []
        var remoteUploadFiles: [String] = []
        var remoteOverwriteFiles: Set<String> = []
        var remoteEmptyDirs: [String] = []

        externalCopyRoots.insert(root)
        defer { externalCopyRoots.remove(root) }
        for item in plan.items {
            if item.replacesExisting {
                guard await confirmAndCloseAffectedOpenDocuments(for: [item.destinationPath], root: root) else {
                    continue
                }
            }
            let srcURL = URL(fileURLWithPath: item.sourcePath)
            if remote != nil, Self.containsSymbolicLink(at: srcURL) {
                workspaceOperationNotice = "Symbolic links cannot be copied into an SSH project (\(srcURL.lastPathComponent))."
                continue
            }
            let dstURL = root.appendingPathComponent(item.destinationPath).standardizedFileURL
            await MirrorWrites.shared.enter()
            var result: Result<Void, any Error> = .success(())
            do {
                try Self.makeContainedFolders(WorkspacePathRules.parentDirectory(of: item.destinationPath), in: root)
                let destination = item.destinationPath
                if let pair = try await installReplacing(dstURL, from: srcURL, replaces: item.replacesExisting, in: root, install: {
                    // A large folder copies off the main actor so the window keeps responding.
                    try await Task.detached {
                        let parent = try Self.containedParent(destination, in: root)
                        // shortcut: copyItem acts by path; a swap inside the call window is not caught, upgrade if NSFileManager gains an fd form.
                        try withExtendedLifetime(parent) { try FileManager.default.copyItem(at: srcURL, to: dstURL) }
                    }.value
                }) {
                    replacedTrashPairs.append(pair)
                }
            } catch {
                result = .failure(error)
            }
            MirrorWrites.shared.leave()
            switch result {
            case .success:
                copiedPaths.append(item.destinationPath)
                copiedURLs.append(dstURL)
                if remote != nil {
                    let collected = Self.collectRelativeEntries(under: dstURL, root: root)
                    if !collected.skippedSymlinks.isEmpty {
                        workspaceOperationNotice = "Skipped symbolic links that cannot be synced to the SSH host: \(collected.skippedSymlinks.joined(separator: ", "))."
                    }
                    remoteUploadFiles.append(contentsOf: collected.files)
                    if item.replacesExisting {
                        remoteOverwriteFiles.formUnion(collected.files)
                    }
                    remoteEmptyDirs.append(contentsOf: collected.emptyDirectories)
                }
            case let .failure(error):
                workspaceOperationNotice = error.localizedDescription
            }
        }

        if let remote, !copiedPaths.isEmpty {
            var stored: Set<String> = []
            do {
                for dir in remoteEmptyDirs {
                    try await remote.sync.createRemoteDirectory(dir)
                    stored.insert(dir)
                }
                if !remoteUploadFiles.isEmpty {
                    try await remote.sync.uploadAddedFiles(remoteUploadFiles, overwritePaths: remoteOverwriteFiles)
                }
            } catch {
                // Undo only what the device did not take. The old text of a file it replaced stays in the
                // Trash: put back here, the next pull would write the dropped text over it (R21D-14).
                stored.formUnion((error as? RemotePartialUpload)?.stored ?? [])
                let undone = RemoteSyncRules.notStored(of: remoteEmptyDirs + remoteUploadFiles, in: copiedPaths, stored: stored)
                var unrestored: [String] = []
                await MirrorWrites.shared.enter()
                for path in undone {
                    let url = root.appendingPathComponent(path).standardizedFileURL
                    do {
                        if FileManager.default.fileExists(atPath: url.path) {
                            let parent = try Self.containedParent(path, in: root)
                            // shortcut: removeItem acts by path; a swap inside the call window is not caught, upgrade if NSFileManager gains an fd form.
                            try withExtendedLifetime(parent) { try FileManager.default.removeItem(at: url) }
                        }
                        if let pair = replacedTrashPairs.first(where: { $0.original.path == url.path }),
                           FileManager.default.fileExists(atPath: pair.trashed.path),
                           try !Self.restoreContained(pair, in: root) {
                            unrestored.append(url.lastPathComponent)
                        }
                    } catch {
                        unrestored.append(url.lastPathComponent)
                    }
                }
                MirrorWrites.shared.leave()
                workspaceOperationNotice = ([error.localizedDescription] + Self.unrestoredNotice(unrestored)).joined(separator: " ")
                copiedURLs = zip(copiedPaths, copiedURLs).filter { !undone.contains($0.0) }.map(\.1)
                copiedPaths.removeAll { undone.contains($0) }
                if copiedPaths.isEmpty {
                    await rescanProjectNow()
                    return false
                }
            }
        }

        guard projectURL == root else { return !copiedPaths.isEmpty }
        if remote == nil && registerUndo && !copiedURLs.isEmpty {
            let box = UndoCreatedItemsBox(createdURLs: copiedURLs, replacedPairs: replacedTrashPairs)
            registerUndoForCreatedItems(box, actionName: String(localized: "workspace.undo_copy"))
        }
        await rescanProjectNow()
        if !copiedPaths.isEmpty { workspaceSelectRequest = copiedPaths }
        refreshGit()
        onCopied?(copiedURLs)
        return !copiedPaths.isEmpty
    }

    // MARK: - Open document migration & TeX reference update helpers

    private func allowsReplaceForConflict(name: String, destDirURL: URL, sourceIsDirectory: Bool) -> Bool {
        guard remote != nil else { return true }
        if sourceIsDirectory { return false }
        var isDirObj: ObjCBool = false
        let existingURL = destDirURL.appendingPathComponent(name)
        if FileManager.default.fileExists(atPath: existingURL.path, isDirectory: &isDirObj), isDirObj.boolValue {
            return false
        }
        return true
    }

    private func confirmAndCloseAffectedOpenDocuments(
        for relativePaths: [String], root: URL, insideFileOperation: Bool = false
    ) async -> Bool {
        let affected = affectedOpenDocuments(for: relativePaths, root: root)
        if remote != nil {
            // An SSH project has no Trash to take the replaced file, and its close prompt does not
            // run here: an unsaved buffer is never closed for the user. They save or close it first.
            await environment?.editor.flushPendingChanges()
            for session in registeredSessions {
                let snapshot = await session.snapshot()
                let url = root.appendingPathComponent(snapshot.path.rawValue).standardizedFileURL
                if snapshot.saveState != .clean,
                   affected.contains(where: { $0.standardizedFileURL == url })
                    || Self.isURL(url, coveredBy: relativePaths, root: root) {
                    workspaceOperationNotice = "The file \(snapshot.path.rawValue) has unsaved changes. Save or close it before replacing it."
                    return false
                }
            }
        }
        discardedSessions = []
        for url in affected {
            guard await resolveConflictsBeforeClose(matching: url, insideFileOperation: insideFileOperation),
                  await confirmLocalClose(matching: url, insideFileOperation: insideFileOperation, resetDiscarded: false) else {
                resumeAutosaves()
                return false
            }
        }
        guard projectURL == root, !isClosing else { return false }
        for url in affected {
            await closeDocumentSilently(url, root: root)
        }
        return true
    }

    private struct OpenDocumentMigration {
        let root: URL
        let oldPrefix: String
        let newPrefix: String
        let wasActiveOldURL: URL?
        let affectedOldURLs: [URL]
        /// Path before the move → path after it, for each affected document and the build target.
        let newPaths: [String: String]
        let savedPinnedOldURL: URL?
    }

    private func prepareOpenDocumentsForMove(from oldPath: String, to newPath: String) async -> OpenDocumentMigration? {
        guard let root = projectURL else { return nil }
        await flushEditors()
        let affected = affectedOpenDocuments(for: [oldPath], root: root)
        let savedPinned = pinnedBuildTarget.flatMap { pinned in
            Self.isURL(pinned, coveredBy: [oldPath], root: root) ? pinned.standardizedFileURL : nil
        }
        // Decided before the move: a document opened as `sec/a.tex` whose folder is now spelled `Sec`
        // may be known by its file alone, and that file is gone from its old path afterwards.
        // What is below the moved item takes the spelling the sidebar lists.
        let depth = WorkspacePathRules.normalizedComponents(oldPath).count
        let caseInsensitive = Self.volumeIsCaseSensitive(root) == false
        var newPaths: [String: String] = [:]
        for url in affected + [savedPinned].compactMap({ $0 }) {
            guard let rel = try? Self.relativePath(for: url, root: root).rawValue else { continue }
            var spelled = rel
            if let listed = matchingProjectFile(for: url), let path = try? Self.relativePath(for: listed, root: root).rawValue,
               WorkspacePathRules.isPath(path, coveredBy: [rel], caseInsensitive: caseInsensitive) {
                spelled = path
            }
            let own = WorkspacePathRules.normalizedComponents(spelled).prefix(depth).joined(separator: "/")
            newPaths[rel] = WorkspacePathRules.movedPath(spelled, from: own, to: newPath)
        }
        // A conflict is resolved first: a reopened session would drop it. A draft headed for a name
        // the editor will not show (not a source file, hidden, pruned, or one it cannot address) is
        // saved first, as every draft once was, so a save that fails refuses the move.
        var saveFirst: Set<String> = []
        for session in registeredSessions {
            let snapshot = await session.snapshot()
            let rel = snapshot.path.rawValue
            guard let newRel = newPaths[rel] else { continue }
            if snapshot.saveState == .conflicted {
                workspaceOperationNotice = "The file \(rel) has an unresolved external-change conflict. Resolve it before moving it."
                return nil
            }
            let shown = Self.isSourceFile(URL(fileURLWithPath: newRel))
                && (try? NormalizedRelativePath(rawValue: newRel)) != nil
                && !newRel.split(separator: "/").contains { $0.hasPrefix(".") || Self.prunedDirectoryNames.contains($0.lowercased()) }
            if snapshot.saveState == .dirty, !shown { saveFirst.insert(rel) }
        }
        if !saveFirst.isEmpty, let problem = await persistDirtySessions(onlyPaths: saveFirst, insideFileOperation: true) {
            workspaceOperationNotice = problem
            return nil
        }
        await waitForPendingWrites()
        let wasActive = activeDocumentURL.flatMap { active in
            affected.contains(where: { $0.standardizedFileURL == active.standardizedFileURL }) ? active : nil
        }
        if let active = wasActive, let editor = environment?.editor {
            editorViewStates[active.standardizedFileURL] = editor.viewState
        }
        // The sessions stay registered through the move, so a quit, a close, the recovery timer and
        // text typed during a slow (SSH) move still see every draft. restore moves them.
        if let other = splitPane?.split.other,
           affected.contains(where: { $0.standardizedFileURL == other.standardizedFileURL }) {
            dropSplitPane()
        }
        for url in affected {
            stopWatcher(for: url)
            lastOwnWrite[url.standardizedFileURL] = nil
        }
        return OpenDocumentMigration(
            root: root,
            oldPrefix: oldPath,
            newPrefix: newPath,
            wasActiveOldURL: wasActive,
            affectedOldURLs: affected,
            newPaths: newPaths,
            savedPinnedOldURL: savedPinned
        )
    }

    private func restorePreparedOpenDocuments(_ migration: OpenDocumentMigration, moved: Bool) async {
        let caseInsensitive = Self.volumeIsCaseSensitive(migration.root) == false
        func newPath(_ url: URL) -> String? {
            guard let rel = try? Self.relativePath(for: url, root: migration.root).rawValue else { return nil }
            return migration.newPaths[rel] ?? WorkspacePathRules.movedPath(
                rel, from: migration.oldPrefix, to: migration.newPrefix, caseInsensitive: caseInsensitive
            )
        }
        func isAffected(_ url: URL) -> Bool { newPath(url) != nil }
        func mapURL(_ url: URL) -> URL {
            guard moved, let path = newPath(url) else { return url }
            return migration.root.appendingPathComponent(path).standardizedFileURL
        }

        // Reconcile any documents/sessions opened under `migration.oldPrefix`
        // while a slow (SSH) folder move was in flight.
        var affectedOldURLs = migration.affectedOldURLs
        var affectedSet = Set(affectedOldURLs.map(\.standardizedFileURL))
        func includeAffected(_ url: URL) {
            let std = url.standardizedFileURL
            if isAffected(std), affectedSet.insert(std).inserted {
                affectedOldURLs.append(std)
            }
        }
        for url in openDocuments { includeAffected(url) }
        for session in registeredSessions {
            includeAffected(migration.root.appendingPathComponent(session.path.rawValue).standardizedFileURL)
        }
        if let activeURL = activeDocumentURL { includeAffected(activeURL) }

        if moved {
            if let activeURL = activeDocumentURL, isAffected(activeURL), let editor = environment?.editor {
                editorViewStates[activeURL.standardizedFileURL] = editor.viewState
            }
            if let other = splitPane?.split.other, isAffected(other) {
                dropSplitPane()
            }
            var seen: Set<URL> = []
            openDocuments = openDocuments.map(mapURL).filter { seen.insert($0.standardizedFileURL).inserted }
            // Tabs come before sessions here, so the caret of the tab wins over one kept under another spelling.
            for oldURL in affectedOldURLs.reversed() {
                stopWatcher(for: oldURL)
                lastOwnWrite[oldURL.standardizedFileURL] = nil
                let newURL = mapURL(oldURL)
                if let state = editorViewStates.removeValue(forKey: oldURL.standardizedFileURL) {
                    editorViewStates[newURL.standardizedFileURL] = state
                }
                paneLayout.remove(oldURL)
            }
            if let pinnedOld = migration.savedPinnedOldURL ?? pinnedBuildTarget.flatMap({ isAffected($0) ? $0 : nil }) {
                let mappedPin = mapURL(pinnedOld)
                pinnedBuildTarget = mappedPin.pathExtension.lowercased() == "tex" ? mappedPin : nil
            }
        }
        // Each affected session moves to the new path now. A clean one closes and reopens from disk
        // with its tab. A draft keeps its text and its disk baseline (the moved file kept its bytes)
        // and moves unsaved with its tab. A draft the editor cannot show at the new path is saved
        // there instead, as every draft once was: at once when no session can take the path (it is
        // already open, or the editor cannot address the name), after the rescan when the sidebar
        // does not list it.
        if moved { await fileOperationProbe?("moved") }
        await environment?.editor.flushPendingChanges()
        var carried: [(url: URL, path: String)] = []
        for oldURL in affectedOldURLs {
            guard let oldPath = try? Self.relativePath(for: oldURL, root: migration.root),
                  let old = registeredSessions.first(where: { $0.path == oldPath }) else { continue }
            guard moved else {
                startWatcher(for: oldURL)
                continue
            }
            let snapshot = await old.snapshot()
            let url = mapURL(oldURL)
            let newPath = try? Self.relativePath(for: url, root: migration.root)
            // Back to the spelling it was opened with: the session has the right path already.
            if newPath == oldPath {
                startWatcher(for: url)
                continue
            }
            if snapshot.saveState != .clean {
                if let path = newPath,
                   let documentID = try? StableDocumentID(rawValue: Self.documentID(for: path.rawValue)),
                   let session = try? await registry.open(
                       projectRoot: migration.root,
                       file: ProjectFile(documentID: documentID, path: path),
                       initialText: snapshot.text,
                       diskBaselineHash: snapshot.diskBaselineHash
                   ),
                   await session.snapshot().text.sameUTF8(snapshot.text) {
                    if !registeredSessions.contains(where: { $0 === session }) { registeredSessions.append(session) }
                    startWatcher(for: url)
                    carried.append((url, path.rawValue))
                    noteSaveState(await session.snapshot())
                    rescheduleAutosave(for: session, replacing: old)
                } else {
                    await MirrorWrites.shared.enter()
                    let written = FoundationAtomicDocumentStore().save(
                        text: snapshot.text, to: url, expectedBaselineHash: snapshot.diskBaselineHash, inside: migration.root
                    )
                    MirrorWrites.shared.leave()
                    guard case .saved? = written else {
                        // The draft stays in its session, so closing or quitting still asks about it.
                        workspaceOperationNotice = "The unsaved changes in \(oldPath.rawValue) could not be saved to \(url.lastPathComponent)."
                        continue
                    }
                }
            }
            cancelAutosave(for: old)
            registeredSessions.removeAll { $0 === old }
            _ = try? await registry.close(projectRoot: migration.root, session: old)
        }
        // Before the rescan: a crash from here on must find each draft under its new path.
        BufferRecovery.record()
        // A successful move needs the new inventory here only for a carried draft
        // or a tab to rebind; every caller rescans after its whole batch.
        let rebindsTab = activeDocumentURL.map(isAffected) == true || migration.wasActiveOldURL != nil
        if !moved || !carried.isEmpty || rebindsTab { await rescanProjectNow() }
        for (url, path) in carried where !(projectFiles.contains(url) && Self.isSourceFile(url)) {
            if let problem = await persistDirtySessions(onlyPaths: [path], insideFileOperation: true) {
                workspaceOperationNotice = problem
            } else {
                await waitForPendingWrites()
                await closeDocumentSilently(url, root: migration.root)
            }
        }
        // After the saves above: saving republishes the active snapshot, which is still the old path's.
        if moved {
            for oldURL in affectedOldURLs {
                guard let oldPath = try? Self.relativePath(for: oldURL, root: migration.root),
                      !registeredSessions.contains(where: { $0.path == oldPath }) else { continue }
                forgetSaveState(ofPath: oldPath.rawValue)
            }
        }
        // A tab of a moving file that was opened during the move is rebound too.
        let active = activeDocumentURL.flatMap { isAffected($0) ? $0 : nil } ?? migration.wasActiveOldURL
        if let oldActive = active {
            let target = mapURL(oldActive)
            await fileOperationProbe?("rebinding")
            activeDocumentURL = nil
            if projectFiles.contains(target), Self.isSourceFile(target),
               (try? Self.relativePath(for: target, root: migration.root)) != nil {
                await activateDocument(target)
            } else {
                openDocuments.removeAll { $0.standardizedFileURL == target.standardizedFileURL }
                if let next = openDocuments.first(where: { projectFiles.contains($0) && Self.isSourceFile($0) }) {
                    if let other = splitPane?.split.other,
                       other.standardizedFileURL == next.standardizedFileURL {
                        dropSplitPane()
                    }
                    await activateDocument(next)
                } else {
                    dropSplitPane()
                    environment = nil
                    documentSnapshot = nil
                    documentProject = DocumentProject()
                }
            }
        }
    }

    private func closeDocumentSilently(_ url: URL, root: URL) async {
        retireSession(for: url)
        await closePanes(showing: url)
        stopWatcher(for: url)
        await waitForPendingWrite(for: url)
        lastOwnWrite[url.standardizedFileURL] = nil
        if let index = registeredSessions.firstIndex(where: { session in
            guard let path = try? Self.relativePath(for: url, root: root) else { return false }
            return session.path == path
        }) {
            let session = registeredSessions.remove(at: index)
            _ = try? await registry.close(projectRoot: root, session: session)
            BufferRecovery.record()
        }
        openDocuments.removeAll { $0.standardizedFileURL == url.standardizedFileURL }
        if let path = try? Self.relativePath(for: url, root: root) { forgetSaveState(ofPath: path.rawValue) }
        requestEmbeddedPreviewFlush()
        editorViewStates.removeValue(forKey: url.standardizedFileURL)
        paneLayout.remove(url)
        if activeDocumentURL?.standardizedFileURL == url.standardizedFileURL {
            if let next = openDocuments.first {
                activeDocumentURL = nil
                await activateDocument(next)
            } else {
                environment = nil
                activeDocumentURL = nil
                documentSnapshot = nil
                documentProject = DocumentProject()
            }
        }
    }

    /// The plan keeps the text each update was planned on, so a file that changed since is skipped.
    private func planSequentialTeXReferenceUpdates(
        moves: [(oldPath: String, newPath: String, isDirectory: Bool)]
    ) async -> TeXReferencePlan {
        guard let root = projectURL, !moves.isEmpty else { return .empty }
        let sidebarInventory = Set(projectFiles.compactMap { try? Self.relativePath(for: $0, root: root).rawValue })
        // On an SSH device the project's own file system counts, not the mirror's volume.
        let volume = remote == nil ? try? root.resourceValues(forKeys: [.volumeSupportsCaseSensitiveNamesKey]) : nil
        let caseInsensitive = volume?.volumeSupportsCaseSensitiveNames == false
        let scanExtensions = Set(["tex", "cls", "sty"] + ["tikz"])
        var openTexts: [String: String] = [:]
        var closedFiles: [(path: String, url: URL)] = []
        var seenClosed = Set<String>()
        for url in projectFiles where scanExtensions.contains(url.pathExtension.lowercased()) {
            guard let rel = try? Self.relativePath(for: url, root: root).rawValue else { continue }
            if url.standardizedFileURL == activeDocumentURL?.standardizedFileURL,
               let live = environment?.editor.text {
                openTexts[rel] = live
            } else if let session = registeredSessions.first(where: { $0.path.rawValue == rel }) {
                let snapshot = await session.snapshot()
                if snapshot.saveState != .clean {
                    openTexts[rel] = snapshot.text
                } else if seenClosed.insert(rel).inserted {
                    closedFiles.append((rel, url))
                }
            } else if seenClosed.insert(rel).inserted {
                closedFiles.append((rel, url))
            }
        }
        let buildSourceRel = buildSourceRelativePath()
        let buildRootDir = WorkspacePathRules.parentDirectory(of: buildSourceRel ?? "")
        // Closed files are read, disk inventory supplemented for unlisted extensions
        // (e.g. `.py`, `.dat`, `.tikz`), and every source scanned off the main actor.
        return await Task.detached(priority: .userInitiated) { [root, sidebarInventory, openTexts, closedFiles, seenClosed] in
            // Synchronous helper closure avoids calling `DirectoryEnumerator.makeIterator` in an async context (Swift 6).
            let scanDisk = { () -> (Set<String>, [(path: String, url: URL)], [(path: String, url: URL)]) in
                var inventory = sidebarInventory
                var allClosed = closedFiles
                var listed: [(path: String, url: URL)] = []
                var seen = seenClosed
                let maxDiskFiles = 20_000
                if let enumerator = FileManager.default.enumerator(
                    at: root,
                    includingPropertiesForKeys: [.isDirectoryKey, .isSymbolicLinkKey],
                    options: [.skipsHiddenFiles]
                ) {
                    var visited = 0
                    while let url = enumerator.nextObject() as? URL {
                        let values = try? url.resourceValues(forKeys: [.isDirectoryKey, .isSymbolicLinkKey])
                        if values?.isSymbolicLink == true {
                            if values?.isDirectory == true { enumerator.skipDescendants() }
                            continue
                        }
                        if values?.isDirectory == true { continue }
                        visited += 1
                        if visited > maxDiskFiles { break }
                        guard let rel = try? Self.relativePath(for: url, root: root).rawValue else { continue }
                        inventory.insert(rel)
                        if scanExtensions.contains(url.pathExtension.lowercased()),
                           openTexts[rel] == nil,
                           seen.insert(rel).inserted {
                            allClosed.append((rel, url))
                        } else if TeXReferencePlan.listedExtensions.contains(url.pathExtension.lowercased()) {
                            listed.append((rel, url))
                        }
                    }
                }
                return (inventory, allClosed, listed)
            }
            let (inventory, allClosed, listed) = scanDisk()
            var texts = openTexts
            var unreadable: [String] = []
            for file in allClosed {
                if let text = try? Self.readExactUTF8(file.url) {
                    texts[file.path] = text
                } else {
                    unreadable.append(file.path)
                }
            }
            // Read only to list old names, never edited: ASCII names show in any encoding.
            // shortcut: 16 MB in all, 1 MB each, for folders of plots saved as .pgf; raise it if a name goes unlisted.
            var otherTexts: [String: String] = [:]
            var room = 16 << 20
            for file in listed where room > 0 {
                guard let data = try? RegularFile.read(file.url, maxBytes: 1 << 20) else { continue }
                room -= data.count
                otherTexts[file.path] = String(decoding: data, as: UTF8.self)
            }
            return TeXReferencePlan(
                files: texts,
                moves: moves,
                existingPaths: inventory,
                buildRootDirectory: buildRootDir,
                buildSourcePath: buildSourceRel,
                caseInsensitive: caseInsensitive,
                unreadable: unreadable.sorted(),
                otherTexts: otherTexts
            )
        }.value
    }

    /// Adds the references that keep the old name, because TeX cannot read the new one or no edit reaches them, to the notice.
    private func noteUnwritableReferences(_ plan: TeXReferencePlan) {
        // Undo and Redo keep the notice that is showing.
        guard let note = plan.unwritableNotice, workspaceOperationNotice?.contains(note) != true else { return }
        workspaceOperationNotice = [workspaceOperationNotice, note].compactMap { $0 }.joined(separator: " ")
    }

    /// Applies the approved plan for `moves`, the ones that actually happened: when some
    /// were skipped, their edits are planned again from the same baselines without them.
    /// Returns the post-move relative paths actually modified with their `(original, updated)` texts.
    @discardableResult
    private func applyTeXReferenceUpdates(
        _ approved: TeXReferencePlan,
        moves: [(oldPath: String, newPath: String, isDirectory: Bool)]
    ) async -> [String: (original: String, updated: String)] {
        let planned = approved.restricted(to: moves)
        let updates = planned.updates
        guard let root = projectURL, !updates.isEmpty else { return [:] }
        var modifiedPaths: Set<String> = []
        /// Path → the text the update gave it, to tell which saves reached the disk.
        var updatedTexts: [String: String] = [:]
        var appliedSnapshots: [String: (original: String, updated: String)] = [:]
        var skippedConflicted: [String] = []
        var skippedChanged: [String] = []
        var skippedOutside: [String] = []
        var failed: [String] = []
        // A buffer with unsaved edits takes the update in memory only and stays unsaved, as on Linux.
        await environment?.editor.flushPendingChanges()
        var dirtyBefore: [String: String] = [:]
        for session in registeredSessions {
            let snapshot = await session.snapshot()
            if snapshot.saveState != .clean { dirtyBefore[snapshot.path.rawValue] = snapshot.text }
        }

        func currentPath(for originalRel: String) -> String {
            var rel = originalRel
            for move in moves {
                if rel == move.oldPath {
                    rel = move.newPath
                } else if move.isDirectory && rel.hasPrefix(move.oldPath + "/") {
                    rel = move.newPath + "/" + String(rel.dropFirst(move.oldPath.count + 1))
                }
            }
            return rel
        }

        for update in updates {
            let currentRel = currentPath(for: update.fileRelativePath)
            let url = root.appendingPathComponent(currentRel).standardizedFileURL
            // The update replaces the whole text: a file an agent or another program changed since
            // the plan (the prompt and an SSH move take time) keeps that change instead.
            let current: String?
            if url == activeDocumentURL?.standardizedFileURL, let live = environment?.editor.text {
                current = live
            } else if let openText = await openDocumentText(url) {
                current = openText
            } else {
                current = try? Self.readExactUTF8(url)
            }
            // A draft opened under another spelling of this name (`sec/a.tex`, now `Sec/a.tex`) is in the
            // plan's text only when the editor shows it.
            guard let original = planned.originals[update.fileRelativePath], current?.sameUTF8(original) == true,
                  !dirtyBefore.contains(where: { $0.key != currentRel && !$0.value.sameUTF8(original) && Self.isURL(url, coveredBy: [$0.key], root: root) }) else {
                skippedChanged.append(currentRel)
                continue
            }
            // An open tab is saved later through a store that follows a leaf link:
            // a file leading outside the project is left alone, as a closed one is.
            guard ProjectContainment.resolvedRelativePath(of: url, in: root) != nil else {
                skippedOutside.append(currentRel)
                continue
            }
            await fileOperationProbe?("referencesChecked:\(currentRel)")
            if url == activeDocumentURL?.standardizedFileURL, let textView = environment?.editor.textView {
                // The file operation froze typing; this edit is its own.
                let editable = textView.isEditable
                textView.isEditable = true
                defer { textView.isEditable = editable }
                if replaceReferences(in: textView, with: update.updatedText) {
                    updatedTexts[currentRel] = update.updatedText
                    appliedSnapshots[currentRel] = (original, update.updatedText)
                    modifiedPaths.insert(currentRel)
                } else {
                    failed.append(currentRel)
                }
            } else if let session = registeredSessions.first(where: { $0.path.rawValue == currentRel }) {
                let snap = await session.snapshot()
                guard snap.saveState != .conflicted else {
                    skippedConflicted.append(currentRel)
                    continue
                }
                guard snap.text.sameUTF8(original) else {
                    skippedChanged.append(currentRel)
                    continue
                }
                if let updated = try? await session.apply(.replaceText(update.updatedText), expectedRevision: snap.revision) {
                    noteSaveState(updated)
                    // Its later save is an own write, which counts no edit (MAC-27).
                    noteBackgroundInputEdit(currentRel)
                    updatedTexts[currentRel] = update.updatedText
                    appliedSnapshots[currentRel] = (original, update.updatedText)
                    modifiedPaths.insert(currentRel)
                    await refreshEditors(showing: url)
                } else {
                    failed.append(currentRel)
                }
            } else {
                // Checked again under the gate: the file may change while this write waits for a sync commit.
                await MirrorWrites.shared.enter()
                let written = FoundationAtomicDocumentStore().save(
                    text: update.updatedText, to: url, expectedBaselineHash: .hashing(original), inside: root
                )
                MirrorWrites.shared.leave()
                switch written {
                case .saved?:
                    noteBackgroundInputEdit(currentRel)
                    updatedTexts[currentRel] = update.updatedText
                    appliedSnapshots[currentRel] = (original, update.updatedText)
                    modifiedPaths.insert(currentRel)
                case .staleBaseline?: skippedChanged.append(currentRel)
                case .permissionFailure?, .interruptedWrite?: failed.append(currentRel)
                case nil: skippedOutside.append(currentRel)
                }
            }
        }

        // One notice, so a later problem cannot hide an earlier one.
        var problems: [String] = []

        if !modifiedPaths.isEmpty {
            await flushEditors()
            let saved = modifiedPaths.subtracting(dirtyBefore.keys)
            if let problem = await persistDirtySessions(onlyPaths: saved, insideFileOperation: true) {
                problems.append(problem)
            }
            await waitForPendingWrites()
            if remote != nil, !saved.isEmpty {
                // Only files whose disk now holds the update go up, each against its synced
                // baseline as an ordinary push: a device edit since the last pull becomes a
                // conflict instead of being replaced.
                let onDisk = saved.filter { rel in
                    let url = root.appendingPathComponent(rel).standardizedFileURL
                    return updatedTexts[rel].map { (try? Self.readExactUTF8(url))?.sameUTF8($0) == true } ?? false
                }
                let unsaved = saved.subtracting(onDisk)
                if !unsaved.isEmpty {
                    problems.append("Did not upload reference updates that were not saved: \(unsaved.sorted().joined(separator: ", ")).")
                }
                if !onDisk.isEmpty {
                    if let problem = await pushRemote(only: onDisk) {
                        problems.append(problem)
                    }
                    let conflicted = onDisk.filter { remote?.conflicts.contains($0) == true }.sorted()
                    if !conflicted.isEmpty {
                        problems.append("Kept reference updates as conflicts in file(s) that changed on the device since the last sync: \(conflicted.joined(separator: ", ")).")
                    }
                }
            }
            scheduleStructureRefresh()
            requestEmbeddedPreviewFlush(force: true)
        }
        if !failed.isEmpty {
            problems.append("Could not write reference updates to file(s): \(failed.joined(separator: ", ")).")
        }
        if !skippedConflicted.isEmpty {
            problems.append("Skipped reference updates in conflicted file(s): \(skippedConflicted.joined(separator: ", ")).")
        }
        if !skippedChanged.isEmpty {
            problems.append("Skipped reference updates in file(s) that changed meanwhile: \(skippedChanged.joined(separator: ", ")).")
        }
        if !skippedOutside.isEmpty {
            problems.append("Skipped reference updates in file(s) that lead outside the project folder: \(skippedOutside.joined(separator: ", ")).")
        }
        if !problems.isEmpty {
            workspaceOperationNotice = problems.joined(separator: " ")
        }
        return appliedSnapshots
    }

    /// The caret can sit between two changed references: it keeps its line and column (R12M-50).
    private func replaceReferences(in textView: NSTextView, with text: String) -> Bool {
        let caret = WritingTools.caretLocation(textView.selectedRange().location, in: textView.string, formatted: text)
        return EditorMacAdapter.replaceChangedText(of: textView, with: text, caret: caret)
    }

    /// Reverts the exact reference updates recorded during a forward move that replaced files,
    /// so files pointing to the restored (previously replaced) file are never retargeted.
    private func revertRecordedReferenceUpdates(
        _ recorded: [String: (original: String, updated: String)],
        moves: [(oldPath: String, newPath: String, isDirectory: Bool)]
    ) async {
        guard let root = projectURL, !recorded.isEmpty else { return }
        func mappedPath(_ path: String) -> String {
            var rel = path
            for move in moves {
                if rel == move.oldPath {
                    rel = move.newPath
                } else if move.isDirectory && rel.hasPrefix(move.oldPath + "/") {
                    rel = move.newPath + "/" + String(rel.dropFirst(move.oldPath.count + 1))
                }
            }
            return rel
        }
        var modifiedPaths: Set<String> = []
        await environment?.editor.flushPendingChanges()
        var dirtyBefore: [String: String] = [:]
        for session in registeredSessions {
            let snapshot = await session.snapshot()
            if snapshot.saveState != .clean { dirtyBefore[snapshot.path.rawValue] = snapshot.text }
        }
        for (preUndoRel, pair) in recorded.sorted(by: { $0.key < $1.key }) {
            let currentRel = mappedPath(preUndoRel)
            let url = root.appendingPathComponent(currentRel).standardizedFileURL
            let current: String?
            if url == activeDocumentURL?.standardizedFileURL, let live = environment?.editor.text {
                current = live
            } else if let openText = await openDocumentText(url) {
                current = openText
            } else {
                current = try? Self.readExactUTF8(url)
            }
            guard current?.sameUTF8(pair.updated) == true,
                  !dirtyBefore.contains(where: { $0.key != currentRel && !$0.value.sameUTF8(pair.updated) && Self.isURL(url, coveredBy: [$0.key], root: root) }) else { continue }
            guard ProjectContainment.resolvedRelativePath(of: url, in: root) != nil else { continue }
            if url == activeDocumentURL?.standardizedFileURL, let textView = environment?.editor.textView {
                let editable = textView.isEditable
                textView.isEditable = true
                defer { textView.isEditable = editable }
                if replaceReferences(in: textView, with: pair.original) {
                    modifiedPaths.insert(currentRel)
                }
            } else if let session = registeredSessions.first(where: { $0.path.rawValue == currentRel }) {
                let snap = await session.snapshot()
                guard snap.saveState != .conflicted, snap.text.sameUTF8(pair.updated) else { continue }
                if let updated = try? await session.apply(.replaceText(pair.original), expectedRevision: snap.revision) {
                    noteSaveState(updated)
                    noteBackgroundInputEdit(currentRel)
                    modifiedPaths.insert(currentRel)
                    await refreshEditors(showing: url)
                }
            } else {
                await MirrorWrites.shared.enter()
                let written = FoundationAtomicDocumentStore().save(
                    text: pair.original, to: url, expectedBaselineHash: .hashing(pair.updated), inside: root
                )
                MirrorWrites.shared.leave()
                if case .saved? = written {
                    noteBackgroundInputEdit(currentRel)
                    modifiedPaths.insert(currentRel)
                }
            }
        }
        if !modifiedPaths.isEmpty {
            await flushEditors()
            let saved = modifiedPaths.subtracting(dirtyBefore.keys)
            _ = await persistDirtySessions(onlyPaths: saved, insideFileOperation: true)
            await waitForPendingWrites()
            scheduleStructureRefresh()
            requestEmbeddedPreviewFlush(force: true)
        }
    }

    // MARK: - Synchronous Undo/Redo registration (local projects)

    @discardableResult
    private func registerWorkspaceUndoStep(
        actionName: String,
        _ handler: @escaping @MainActor (WorkspaceModel) -> Void
    ) -> WorkspaceUndoStep {
        let step = WorkspaceUndoStep(handler)
        let ownGroup = !workspaceUndoManager.isUndoing && !workspaceUndoManager.isRedoing
        if ownGroup { workspaceUndoManager.beginUndoGrouping() }
        // `step` is captured strongly by the closure because UndoManager holds its target unretained.
        workspaceUndoManager.registerUndo(withTarget: step) { [weak self, step] _ in
            guard let self else { return }
            step.run(self)
        }
        workspaceUndoManager.setActionName(actionName)
        if ownGroup { workspaceUndoManager.endUndoGrouping() }
        return step
    }

    private func enqueueWorkspaceUndo(
        cancelling step: WorkspaceUndoStep,
        _ work: @escaping @MainActor () async -> Bool
    ) {
        enqueueWorkspaceUndo { [weak self] in
            guard let self else { return }
            if !(await work()) {
                self.workspaceUndoManager.removeAllActions(withTarget: step)
            }
        }
    }

    @discardableResult
    private func registerUndoForCreatedItems(_ box: UndoCreatedItemsBox, actionName: String) -> WorkspaceUndoStep {
        registerWorkspaceUndoStep(actionName: actionName) { target in
            let redoStep = target.registerRedoForCreatedItems(box, actionName: actionName)
            target.enqueueWorkspaceUndo(cancelling: redoStep) {
                await target.performUndoCreatedItems(box)
            }
        }
    }

    @discardableResult
    private func registerRedoForCreatedItems(_ box: UndoCreatedItemsBox, actionName: String) -> WorkspaceUndoStep {
        registerWorkspaceUndoStep(actionName: actionName) { target in
            let undoStep = target.registerUndoForCreatedItems(box, actionName: actionName)
            target.enqueueWorkspaceUndo(cancelling: undoStep) {
                await target.performRedoCreatedItems(box)
            }
        }
    }

    private func performUndoCreatedItems(_ box: UndoCreatedItemsBox) async -> Bool {
        guard let root = projectURL, remote == nil, ensureWritableProject() else { return false }
        let rels = box.createdURLs.compactMap { try? Self.relativePath(for: $0, root: root).rawValue }
        guard await confirmAndCloseAffectedOpenDocuments(for: rels, root: root) else { return false }
        box.trashedCreatedPairs = []
        var unrestored: [String] = []
        await MirrorWrites.shared.enter()
        for url in box.createdURLs where FileManager.default.fileExists(atPath: url.path) {
            if let record = try? Self.trashContainedRecord(url, in: root) {
                box.trashedCreatedPairs.append(record)
            } else {
                unrestored.append(url.lastPathComponent)
            }
        }
        for pair in box.replacedPairs where FileManager.default.fileExists(atPath: pair.trashed.path)
            && !FileManager.default.fileExists(atPath: pair.original.path) {
            if (try? Self.restoreContained(pair, in: root)) != true {
                unrestored.append(pair.original.lastPathComponent)
            }
        }
        MirrorWrites.shared.leave()
        noteUnrestored(unrestored)
        await rescanProjectNow()
        refreshGit()
        return true
    }

    private func performRedoCreatedItems(_ box: UndoCreatedItemsBox) async -> Bool {
        guard let root = projectURL, remote == nil, ensureWritableProject() else { return false }
        let replaced = box.replacedPairs.compactMap { try? Self.relativePath(for: $0.original, root: root).rawValue }
        guard await confirmAndCloseAffectedOpenDocuments(for: replaced, root: root) else { return false }
        var restored: [URL] = []
        var retrashedReplaced: [TrashedItemRecord] = []
        var unrestored: [String] = []
        await MirrorWrites.shared.enter()
        // Each replaced item goes back to the Trash only as its copy returns in its place.
        for pair in box.trashedCreatedPairs where FileManager.default.fileExists(atPath: pair.trashed.path) {
            let replaces = box.replacedPairs.contains { $0.original == pair.original }
            guard replaces || !Self.itemExists(pair.original) else {
                workspaceOperationNotice = String(
                    format: String(localized: "workspace.conflict_title"),
                    pair.original.lastPathComponent
                )
                continue
            }
            guard pair.identity == nil || FileIdentity.of(pair.trashed) == pair.identity else {
                unrestored.append(pair.original.lastPathComponent)
                continue
            }
            do {
                if let replaced = try await installReplacing(
                    pair.original, from: pair.trashed, replaces: replaces, in: root,
                    install: { try Self.restoreContained(pair.trashed, to: pair.original, in: root) }
                ) {
                    retrashedReplaced.append(replaced)
                }
                restored.append(pair.original)
            } catch {
                unrestored.append(pair.original.lastPathComponent)
            }
        }
        // The next Undo removes only what came back here.
        box.createdURLs = restored
        box.replacedPairs = retrashedReplaced
        MirrorWrites.shared.leave()
        noteUnrestored(unrestored)
        await rescanProjectNow()
        workspaceSelectRequest = restored.compactMap { try? Self.relativePath(for: $0, root: root).rawValue }
        refreshGit()
        return !restored.isEmpty
    }

    @discardableResult
    private func registerUndoForTrashedItems(_ box: UndoTrashedItemsBox, actionName: String) -> WorkspaceUndoStep {
        registerWorkspaceUndoStep(actionName: actionName) { target in
            let redoStep = target.registerRedoForTrashedItems(box, actionName: actionName)
            target.enqueueWorkspaceUndo(cancelling: redoStep) {
                await target.performRestoreFromTrash(box)
            }
        }
    }

    @discardableResult
    private func registerRedoForTrashedItems(_ box: UndoTrashedItemsBox, actionName: String) -> WorkspaceUndoStep {
        registerWorkspaceUndoStep(actionName: actionName) { target in
            let undoStep = target.registerUndoForTrashedItems(box, actionName: actionName)
            target.enqueueWorkspaceUndo(cancelling: undoStep) {
                await target.performReTrash(box)
            }
        }
    }

    private func performRestoreFromTrash(_ box: UndoTrashedItemsBox) async -> Bool {
        guard let root = projectURL, remote == nil, ensureWritableProject() else { return false }
        var restored: [String] = []
        var restoredPairs: [TrashedItemRecord] = []
        var unrestored: [String] = []
        await MirrorWrites.shared.enter()
        for pair in box.pairs {
            guard FileManager.default.fileExists(atPath: pair.trashed.path) else { continue }
            if let expected = pair.identity, FileIdentity.of(pair.trashed) != expected {
                unrestored.append(pair.original.lastPathComponent)
                continue
            }
            guard !FileManager.default.fileExists(atPath: pair.original.path) else {
                workspaceOperationNotice = String(
                    format: String(localized: "workspace.conflict_title"),
                    pair.original.lastPathComponent
                )
                continue
            }
            if (try? Self.restoreContained(pair, in: root)) == true,
               let rel = try? Self.relativePath(for: pair.original, root: root).rawValue {
                restored.append(rel)
                restoredPairs.append(pair)
            } else {
                unrestored.append(pair.original.lastPathComponent)
            }
        }
        MirrorWrites.shared.leave()
        noteUnrestored(unrestored)
        await rescanProjectNow()
        if !restoredPairs.isEmpty {
            box.pairs = restoredPairs
            workspaceSelectRequest = restored
        }
        refreshGit()
        return !restoredPairs.isEmpty
    }

    private func performReTrash(_ box: UndoTrashedItemsBox) async -> Bool {
        guard let root = projectURL, remote == nil, ensureWritableProject() else { return false }
        let rels = box.pairs.compactMap { try? Self.relativePath(for: $0.original, root: root).rawValue }
        guard await confirmAndCloseAffectedOpenDocuments(for: rels, root: root) else { return false }
        var updatedPairs: [TrashedItemRecord] = []
        var unrestored: [String] = []
        await MirrorWrites.shared.enter()
        for pair in box.pairs where FileManager.default.fileExists(atPath: pair.original.path) {
            if let record = try? Self.trashContainedRecord(pair.original, in: root) {
                updatedPairs.append(record)
            } else {
                unrestored.append(pair.original.lastPathComponent)
            }
        }
        MirrorWrites.shared.leave()
        noteUnrestored(unrestored)
        if !updatedPairs.isEmpty { box.pairs = updatedPairs }
        await rescanProjectNow()
        refreshGit()
        return !updatedPairs.isEmpty
    }

    @discardableResult
    private func registerUndoForMovedItems(_ box: UndoMovedItemsBox, actionName: String) -> WorkspaceUndoStep {
        registerWorkspaceUndoStep(actionName: actionName) { target in
            let redoStep = target.registerRedoForMovedItems(box, actionName: actionName)
            target.enqueueWorkspaceUndo(cancelling: redoStep) {
                await target.performReverseMove(box, forward: false)
            }
        }
    }

    @discardableResult
    private func registerRedoForMovedItems(_ box: UndoMovedItemsBox, actionName: String) -> WorkspaceUndoStep {
        registerWorkspaceUndoStep(actionName: actionName) { target in
            let undoStep = target.registerUndoForMovedItems(box, actionName: actionName)
            target.enqueueWorkspaceUndo(cancelling: undoStep) {
                await target.performReverseMove(box, forward: true)
            }
        }
    }

    private func performReverseMove(_ box: UndoMovedItemsBox, forward: Bool) async -> Bool {
        await withFileOperation { await performReverseMoveNow(box, forward: forward) }
    }

    private func performReverseMoveNow(_ box: UndoMovedItemsBox, forward: Bool) async -> Bool {
        guard let root = projectURL, remote == nil, ensureWritableProject() else { return false }
        let steps: [(from: String, to: String, isDirectory: Bool)] = forward
            ? box.moves.map { ($0.oldPath, $0.newPath, $0.isDirectory) }
            : box.moves.reversed().map { ($0.newPath, $0.oldPath, $0.isDirectory) }

        var executed: [(oldPath: String, newPath: String, isDirectory: Bool)] = []
        var newlyTrashedReplaced: [TrashedItemRecord] = []
        var unrestored: [String] = []

        let stepDestURLs = Set(steps.map { root.appendingPathComponent($0.to).standardizedFileURL })
        let activeReplacedPairs = forward
            ? box.replacedPairs.filter { stepDestURLs.contains($0.original.standardizedFileURL) }
            : box.replacedPairs

        if forward {
            let replaced = activeReplacedPairs.compactMap { try? Self.relativePath(for: $0.original, root: root).rawValue }
            guard await confirmAndCloseAffectedOpenDocuments(for: replaced, root: root, insideFileOperation: true) else { return false }
        }

        // When undoing a move that replaced files, revert only the forward-applied edits so
        // unrelated files pointing at the restored file are never retargeted.
        let useRecordedRevert = !forward && box.updateReferences && !box.replacedPairs.isEmpty
        let plannedRefUpdates = (box.updateReferences && !useRecordedRevert)
            ? await planSequentialTeXReferenceUpdates(
                moves: steps.map { (oldPath: $0.from, newPath: $0.to, isDirectory: $0.isDirectory) }
            )
            : .empty

        for step in steps {
            guard let migration = await prepareOpenDocumentsForMove(
                from: step.from,
                to: step.to
            ) else { continue }
            let srcURL = root.appendingPathComponent(step.from).standardizedFileURL
            let dstURL = root.appendingPathComponent(step.to).standardizedFileURL
            let caseOnly = Self.isSameFileInode(srcURL, dstURL)
            // Redo replaces again what the move replaced, staged with this step alone.
            let replaces = forward && !caseOnly && activeReplacedPairs.contains { $0.original.standardizedFileURL == dstURL }
                && Self.itemExists(dstURL)
            guard caseOnly || replaces || !FileManager.default.fileExists(atPath: dstURL.path) else {
                await restorePreparedOpenDocuments(migration, moved: false)
                workspaceOperationNotice = String(
                    format: String(localized: "workspace.conflict_title"),
                    dstURL.lastPathComponent
                )
                continue
            }
            await MirrorWrites.shared.enter()
            var moved = true
            do {
                try Self.makeContainedFolders(WorkspacePathRules.parentDirectory(of: step.to), in: root)
                if let pair = try await installReplacing(
                    dstURL, from: srcURL, replaces: replaces, in: root,
                    install: { try Self.containedRename(step.from, to: step.to, in: root, caseOnly: caseOnly) }
                ) {
                    newlyTrashedReplaced.append(pair)
                }
            } catch {
                moved = false
            }
            MirrorWrites.shared.leave()
            if moved {
                if step.isDirectory { workspaceFolderMoves.append((step.from, step.to)) }
                await restorePreparedOpenDocuments(migration, moved: true)
                executed.append((step.from, step.to, step.isDirectory))
            } else {
                await restorePreparedOpenDocuments(migration, moved: false)
                unrestored.append(step.from)
            }
        }

        if forward {
            box.replacedPairs = newlyTrashedReplaced
        } else {
            let executedFromURLs = Set(executed.map { root.appendingPathComponent($0.oldPath).standardizedFileURL })
            var remainingReplacedPairs: [TrashedItemRecord] = []
            await MirrorWrites.shared.enter()
            for pair in box.replacedPairs where executedFromURLs.contains(pair.original.standardizedFileURL) {
                remainingReplacedPairs.append(pair)
                guard FileManager.default.fileExists(atPath: pair.trashed.path),
                      !FileManager.default.fileExists(atPath: pair.original.path) else { continue }
                if (try? Self.restoreContained(pair, in: root)) != true {
                    unrestored.append(pair.original.lastPathComponent)
                }
            }
            MirrorWrites.shared.leave()
            if !executed.isEmpty {
                box.replacedPairs = remainingReplacedPairs
            }
        }
        noteUnrestored(unrestored)

        await rescanProjectNow()

        if box.updateReferences && !executed.isEmpty {
            if useRecordedRevert {
                await revertRecordedReferenceUpdates(box.forwardAppliedUpdates, moves: executed)
            } else if !plannedRefUpdates.updates.isEmpty {
                let applied = await applyTeXReferenceUpdates(plannedRefUpdates, moves: executed)
                if forward { box.forwardAppliedUpdates = applied }
            }
            noteUnwritableReferences(plannedRefUpdates.restricted(to: executed))
        }
        if !executed.isEmpty {
            workspaceSelectRequest = executed.map(\.newPath)
            // The next Undo or Redo takes back only the steps that happened.
            box.moves = forward ? executed : executed.reversed().map { ($0.newPath, $0.oldPath, $0.isDirectory) }
        }
        refreshGit()
        return !executed.isEmpty
    }

    // MARK: - Native modal prompts

    private func promptForName(title: String, message: String, defaultValue: String, selectStem: Bool) -> String? {
        let alert = NSAlert()
        alert.messageText = title
        alert.informativeText = message
        alert.addButton(withTitle: String(localized: "workspace.prompt_create"))
        alert.addButton(withTitle: String(localized: "workspace.prompt_cancel"))
        let field = NSTextField(frame: NSRect(x: 0, y: 0, width: 260, height: 24))
        field.stringValue = defaultValue
        alert.accessoryView = field
        alert.window.initialFirstResponder = field
        if selectStem {
            let (stem, _) = WorkspacePathRules.splitName(defaultValue, isDirectory: false)
            DispatchQueue.main.async {
                field.currentEditor()?.selectedRange = NSRange(location: 0, length: (stem as NSString).length)
            }
        }
        guard alert.runModal() == .alertFirstButtonReturn else { return nil }
        return field.stringValue
    }

    private func promptForConflict(
        name: String,
        allowApplyToAll: Bool,
        allowReplace: Bool = true
    ) -> (choice: WorkspaceConflictChoice, applyToAll: Bool) {
        let alert = NSAlert()
        alert.alertStyle = .warning
        alert.messageText = String(format: String(localized: "workspace.conflict_title"), name)
        alert.informativeText = String(format: String(localized: "workspace.conflict_message"), name)
        alert.addButton(withTitle: String(localized: "workspace.conflict_keep_both"))
        if allowReplace {
            alert.addButton(withTitle: String(localized: "workspace.conflict_replace"))
        }
        alert.addButton(withTitle: String(localized: "workspace.conflict_skip"))
        alert.addButton(withTitle: String(localized: "workspace.prompt_cancel"))
        if allowApplyToAll {
            alert.showsSuppressionButton = true
            alert.suppressionButton?.title = String(localized: "workspace.conflict_apply_all")
        }
        let response = alert.runModal()
        let applyAll = allowApplyToAll && (alert.suppressionButton?.state == .on)
        if allowReplace {
            switch response {
            case .alertFirstButtonReturn: return (.keepBoth, applyAll)
            case .alertSecondButtonReturn: return (.replace, applyAll)
            case .alertThirdButtonReturn: return (.skip, applyAll)
            default: return (.cancel, false)
            }
        } else {
            switch response {
            case .alertFirstButtonReturn: return (.keepBoth, applyAll)
            case .alertSecondButtonReturn: return (.skip, applyAll)
            default: return (.cancel, false)
            }
        }
    }

    private func promptForReferenceUpdates(
        newName: String,
        updates: [TeXReferenceFileUpdate]
    ) -> WorkspaceReferenceUpdateDecision {
        let totalCount = updates.reduce(0) { $0 + $1.replacementCount }
        let fileList = updates.prefix(8).map { "• \($0.fileRelativePath) (\($0.replacementCount))" }.joined(separator: "\n")
            + (updates.count > 8 ? "\n• … (+\(updates.count - 8))" : "")
        let alert = NSAlert()
        alert.messageText = String(format: String(localized: "workspace.refs_update_title"), newName)
        alert.informativeText = String(
            format: String(localized: "workspace.refs_update_message"),
            totalCount, updates.count, fileList
        )
        alert.addButton(withTitle: String(localized: "workspace.refs_update_apply"))
        alert.addButton(withTitle: String(localized: "workspace.refs_update_skip"))
        alert.addButton(withTitle: String(localized: "workspace.prompt_cancel"))
        switch alert.runModal() {
        case .alertFirstButtonReturn: return .update
        case .alertSecondButtonReturn: return .skip
        default: return .cancel
        }
    }

    // MARK: - Utilities

    private func affectedOpenDocuments(for relativePaths: [String], root: URL) -> [URL] {
        var result = openDocuments.filter { Self.isURL($0, coveredBy: relativePaths, root: root) }
        var seen = Set(result.map(\.standardizedFileURL))
        for session in registeredSessions {
            let url = root.appendingPathComponent(session.path.rawValue).standardizedFileURL
            if Self.isURL(url, coveredBy: relativePaths, root: root), seen.insert(url).inserted {
                result.append(url)
            }
        }
        return result
    }

    private static func volumeIsCaseSensitive(_ root: URL) -> Bool? {
        (try? root.resourceValues(forKeys: [.volumeSupportsCaseSensitiveNamesKey]))?.volumeSupportsCaseSensitiveNames
    }

    private static func isURL(_ url: URL, coveredBy relativePaths: [String], root: URL) -> Bool {
        guard let rel = try? Self.relativePath(for: url, root: root).rawValue else { return false }
        let volumeCaseSensitive = volumeIsCaseSensitive(root)
        if WorkspacePathRules.isPath(rel, coveredBy: relativePaths, caseInsensitive: volumeCaseSensitive == false) {
            return true
        }
        let relComponents = WorkspacePathRules.normalizedComponents(rel)
        guard !relComponents.isEmpty else { return false }
        for raw in relativePaths {
            let covComponents = WorkspacePathRules.normalizedComponents(raw)
            guard !covComponents.isEmpty, relComponents.count >= covComponents.count else { continue }
            let coveredURL = covComponents.reduce(root) { $0.appendingPathComponent($1) }
            guard let coveredID = FileIdentity.of(coveredURL) else { continue }
            let candidateURL = relComponents.prefix(covComponents.count).reduce(root) { $0.appendingPathComponent($1) }
            guard FileIdentity.of(candidateURL) == coveredID else { continue }
            if relComponents.count > covComponents.count {
                var st = stat()
                if lstat(coveredURL.path, &st) == 0, st.st_mode & S_IFMT == S_IFDIR {
                    return true
                }
            } else {
                let sameParent: Bool
                if let candidateParent = FileIdentity.of(candidateURL.deletingLastPathComponent()),
                   let coveredParent = FileIdentity.of(coveredURL.deletingLastPathComponent()) {
                    sameParent = candidateParent == coveredParent
                } else {
                    sameParent = false
                }
                let candidateName = candidateURL.lastPathComponent.precomposedStringWithCanonicalMapping
                let coveredName = coveredURL.lastPathComponent.precomposedStringWithCanonicalMapping
                let sameName = volumeCaseSensitive == true
                    ? candidateName == coveredName
                    : candidateName.compare(coveredName, options: .caseInsensitive) == .orderedSame
                if sameParent && sameName {
                    return true
                }
            }
        }
        return false
    }

    private static func isSameFileInode(_ a: URL, _ b: URL) -> Bool {
        var stA = stat(), stB = stat()
        return lstat(a.path, &stA) == 0 && lstat(b.path, &stB) == 0
            && stA.st_dev == stB.st_dev && stA.st_ino == stB.st_ino
    }

    /// Whether anything, a link included, is at `url`.
    private nonisolated static func itemExists(_ url: URL) -> Bool {
        (try? FileManager.default.attributesOfItem(atPath: url.path)) != nil
    }

    /// Puts the item at `source` in place at `destination` through `install`. With `replaces`,
    /// whatever is at `destination` goes to the Trash first, only while `source` is still there,
    /// and comes back when `install` fails. Returns the replaced item's Trash pair.
    private func installReplacing(
        _ destination: URL, from source: URL, replaces: Bool, in root: URL,
        install: () async throws -> Void
    ) async throws -> TrashedItemRecord? {
        guard Self.itemExists(source) else {
            throw CocoaError(.fileNoSuchFile, userInfo: [NSFilePathErrorKey: source.path])
        }
        var replaced: TrashedItemRecord?
        if replaces, Self.itemExists(destination), let record = try Self.trashContainedRecord(destination, in: root) {
            replaced = record
        }
        do {
            try await install()
        } catch {
            guard let replaced else { throw error }
            // A partial copy left at `destination` is not removed: the replaced item stays in the Trash.
            if Self.itemExists(destination)
                || (try? Self.restoreContained(replaced, in: root)) != true {
                throw WorkspaceStrandedReplacementError(underlying: error, name: destination.lastPathComponent)
            }
            throw error
        }
        return replaced
    }

    private static func unrestoredNotice(_ names: [String]) -> [String] {
        names.isEmpty ? [] : ["Could not move: \(names.joined(separator: ", "))."]
    }

    /// Names, in the notice, the items an Undo, Redo or rollback could not move.
    private func noteUnrestored(_ names: [String]) {
        if !names.isEmpty { workspaceOperationNotice = Self.unrestoredNotice(names).joined() }
    }

    /// The open folder that holds `relativePath`, reached from `root` without following a link,
    /// so a folder swapped for a link since the sidebar listed it cannot lead a change outside.
    private nonisolated static func containedParent(_ relativePath: String, in root: URL) throws -> ContainedParent {
        guard let parent = ProjectContainment.openParent(of: relativePath, in: root) else {
            throw WorkspaceContainmentError(path: relativePath)
        }
        return parent
    }

    /// Creates the missing folders of `relativeDirectory`, each inside the one before.
    private nonisolated static func makeContainedFolders(_ relativeDirectory: String, in root: URL) throws {
        var made = ""
        for name in relativeDirectory.split(separator: "/").map(String.init) {
            made = WorkspacePathRules.join(directory: made, name: name)
            let parent = try containedParent(made, in: root)
            guard mkdirat(parent.descriptor, parent.name, 0o777) == 0 || errno == EEXIST else {
                throw NSError(domain: NSPOSIXErrorDomain, code: Int(errno))
            }
        }
    }

    /// Renames within the project through folders opened without following links. Only a
    /// case-only rename, which names the same file, may replace an existing destination.
    private nonisolated static func containedRename(
        _ source: String, to destination: String, in root: URL, caseOnly: Bool = false
    ) throws {
        let from = try containedParent(source, in: root)
        let to = try containedParent(destination, in: root)
        guard caseOnly else { return try ProjectContainment.rename(from, to: to) }
        guard renameat(from.descriptor, from.name, to.descriptor, to.name) == 0 else {
            throw NSError(domain: NSPOSIXErrorDomain, code: Int(errno))
        }
    }

    /// Moves a project item to the Trash after checking that its folders are still inside the project.
    private nonisolated static func trashContained(_ url: URL, in root: URL) throws -> URL? {
        let parent = try containedParent(try relativePath(for: url, root: root).rawValue, in: root)
        var resulting: NSURL?
        // shortcut: trashItem acts by path; a swap inside the call window is not caught, upgrade if NSFileManager gains an fd form.
        try withExtendedLifetime(parent) {
            try FileManager.default.trashItem(at: url, resultingItemURL: &resulting)
        }
        return resulting as URL?
    }

    /// Moves a project item to the Trash after checking that its folders are still inside the project,
    /// recording its file identity so Undo only restores the exact trashed item.
    private nonisolated static func trashContainedRecord(_ url: URL, in root: URL) throws -> TrashedItemRecord? {
        guard let trashed = try trashContained(url, in: root) else { return nil }
        return TrashedItemRecord(original: url, trashed: trashed, identity: FileIdentity.of(trashed))
    }

    /// Moves `record.trashed` back to `record.original` only if its file identity still matches.
    private nonisolated static func restoreContained(_ record: TrashedItemRecord, in root: URL) throws -> Bool {
        if let expected = record.identity, FileIdentity.of(record.trashed) != expected {
            return false
        }
        try restoreContained(record.trashed, to: record.original, in: root)
        return true
    }

    /// Moves `trashed` back to `original`, recreating its folders inside the project.
    private nonisolated static func restoreContained(_ trashed: URL, to original: URL, in root: URL) throws {
        let rel = try relativePath(for: original, root: root).rawValue
        try makeContainedFolders(WorkspacePathRules.parentDirectory(of: rel), in: root)
        let parent = try containedParent(rel, in: root)
        // shortcut: moveItem acts by path; a swap inside the call window is not caught, upgrade if NSFileManager gains an fd form.
        try withExtendedLifetime(parent) {
            try FileManager.default.moveItem(at: trashed, to: original)
        }
    }

    private static func containsSymbolicLink(at url: URL) -> Bool {
        let top = try? url.resourceValues(forKeys: [.isSymbolicLinkKey, .isDirectoryKey])
        if top?.isSymbolicLink == true { return true }
        guard top?.isDirectory == true,
              let enumerator = FileManager.default.enumerator(
                  at: url,
                  includingPropertiesForKeys: [.isSymbolicLinkKey],
                  options: []
              ) else { return false }
        while let child = enumerator.nextObject() as? URL {
            if RemoteSyncRules.isExcluded(name: child.lastPathComponent) {
                enumerator.skipDescendants(of: child)
                continue
            }
            if (try? child.resourceValues(forKeys: [.isSymbolicLinkKey]))?.isSymbolicLink == true {
                return true
            }
        }
        return false
    }

    private static func collectRelativeEntries(
        under url: URL, root: URL
    ) -> (files: [String], emptyDirectories: [String], skippedSymlinks: [String]) {
        let topValues = try? url.resourceValues(forKeys: [.isSymbolicLinkKey, .isDirectoryKey, .isRegularFileKey])
        guard topValues?.isSymbolicLink != true else { return ([], [], [url.lastPathComponent]) }
        if topValues?.isDirectory != true {
            if topValues?.isRegularFile == true,
               let rel = try? Self.relativePath(for: url, root: root).rawValue,
               !RemoteSyncRules.isExcludedPath(rel) {
                return ([rel], [], [])
            }
            return ([], [], [])
        }
        var files: [String] = []
        var dirs: [String] = []
        var skippedSymlinks: [String] = []
        if let rel = try? Self.relativePath(for: url, root: root).rawValue, !RemoteSyncRules.isExcludedPath(rel) {
            dirs.append(rel)
        }
        if let enumerator = FileManager.default.enumerator(
            at: url,
            includingPropertiesForKeys: [.isSymbolicLinkKey, .isDirectoryKey, .isRegularFileKey],
            options: []
        ) {
            while let child = enumerator.nextObject() as? URL {
                if RemoteSyncRules.isExcluded(name: child.lastPathComponent) {
                    enumerator.skipDescendants(of: child)
                    continue
                }
                let vals = try? child.resourceValues(forKeys: [.isSymbolicLinkKey, .isDirectoryKey, .isRegularFileKey])
                if vals?.isSymbolicLink == true {
                    skippedSymlinks.append(child.lastPathComponent)
                    continue
                }
                guard let rel = try? Self.relativePath(for: child, root: root).rawValue,
                      !RemoteSyncRules.isExcludedPath(rel) else { continue }
                if vals?.isDirectory == true {
                    dirs.append(rel)
                } else if vals?.isRegularFile == true {
                    files.append(rel)
                }
            }
        }
        let nonEmpty = Set(files.flatMap { path -> [String] in
            var parents: [String] = []
            var cur = WorkspacePathRules.parentDirectory(of: path)
            while !cur.isEmpty {
                parents.append(cur)
                cur = WorkspacePathRules.parentDirectory(of: cur)
            }
            return parents
        })
        let emptyDirs = dirs.filter { !nonEmpty.contains($0) }
        return (files, emptyDirs, skippedSymlinks)
    }
}
