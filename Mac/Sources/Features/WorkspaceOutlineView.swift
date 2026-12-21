import AppKit
import ProjectFeature
import SwiftUI

extension NSPasteboard.PasteboardType {
    static let pitexWorkspacePath = NSPasteboard.PasteboardType("com.pitex.workspace-path")
}

/// Stable reference wrapper for `NSOutlineView` item identity across tree updates.
@MainActor
private final class OutlineNodeBox: NSObject {
    var node: ProjectFileNode
    var children: [OutlineNodeBox] = []

    init(node: ProjectFileNode) {
        self.node = node
    }
}

/// Native AppKit `NSOutlineView` backing the Workspace sidebar tab:
/// multi-select, keyboard shortcuts, Finder-style right-click menus,
/// inline rename, UndoManager integration, and full drag-and-drop.
struct WorkspaceOutlineView: NSViewRepresentable {
    @ObservedObject var workspace: WorkspaceModel
    @ObservedObject private var appearance = AppearanceSettings.shared

    func makeCoordinator() -> Coordinator {
        Coordinator(workspace: workspace)
    }

    func makeNSView(context: Context) -> NSScrollView {
        let outline = WorkspaceNativeOutlineView()
        outline.coordinator = context.coordinator
        outline.headerView = nil
        outline.style = .plain
        outline.rowSizeStyle = .custom
        outline.rowHeight = 21
        outline.intercellSpacing = NSSize(width: 0, height: 1)
        outline.indentationPerLevel = 14
        outline.allowsMultipleSelection = true
        outline.allowsEmptySelection = true
        outline.allowsColumnResizing = false
        outline.floatsGroupRows = false
        outline.usesAutomaticRowHeights = false
        let bg = context.coordinator.resolvedBackgroundColor()
        outline.backgroundColor = bg
        outline.setDraggingSourceOperationMask([.move, .copy], forLocal: true)
        outline.setDraggingSourceOperationMask(.copy, forLocal: false)
        outline.registerForDraggedTypes([.pitexWorkspacePath, .fileURL])
        outline.setAccessibilityIdentifier("pitex.workspace.outline")

        let column = NSTableColumn(identifier: NSUserInterfaceItemIdentifier("workspace"))
        column.resizingMask = .autoresizingMask
        outline.addTableColumn(column)
        outline.outlineTableColumn = column

        outline.dataSource = context.coordinator
        outline.delegate = context.coordinator
        outline.target = context.coordinator
        outline.action = #selector(Coordinator.handleSingleClick(_:))
        outline.doubleAction = #selector(Coordinator.handleDoubleClick(_:))
        context.coordinator.outlineView = outline

        let scroll = NSScrollView()
        scroll.documentView = outline
        scroll.hasVerticalScroller = true
        scroll.hasHorizontalScroller = false
        scroll.autohidesScrollers = true
        scroll.borderType = .noBorder
        scroll.drawsBackground = true
        scroll.backgroundColor = bg
        context.coordinator.scrollView = scroll

        context.coordinator.syncTree(workspace.projectTree)
        return scroll
    }

    func updateNSView(_ scrollView: NSScrollView, context: Context) {
        let coordinator = context.coordinator
        coordinator.workspace = workspace
        coordinator.syncAppearance(colorRevision: appearance.colorRevision)
        coordinator.syncTree(workspace.projectTree)
        coordinator.syncBadges(
            activeURL: workspace.activeDocumentURL,
            pinnedURL: workspace.pinnedBuildTarget,
            automaticURL: workspace.automaticBuildTarget
        )
        if let requested = workspace.workspaceSelectRequest {
            coordinator.revealAndSelect(paths: requested)
            // Defer clearing @Published state out of SwiftUI's view update pass.
            Task { @MainActor in
                if workspace.workspaceSelectRequest == requested {
                    workspace.workspaceSelectRequest = nil
                }
            }
        }
    }

    @MainActor
    final class Coordinator: NSObject, NSOutlineViewDataSource, NSOutlineViewDelegate, NSTextFieldDelegate {
        var workspace: WorkspaceModel
        weak var outlineView: WorkspaceNativeOutlineView?
        weak var scrollView: NSScrollView?

        private var roots: [OutlineNodeBox] = []
        private var boxesByPath: [String: OutlineNodeBox] = [:]
        private var lastTree: [ProjectFileNode] = []
        private var lastActiveURL: URL?
        private var lastPinnedURL: URL?
        private var lastAutomaticURL: URL?
        private var lastColorRevision: Int = -1
        private var renamingPath: String?
        private var renameCancelled = false
        private var deferredTreeSync: [ProjectFileNode]?
        private var deferredBadgeSync = false
        private var suppressingSelectionActivation = false

        var isRenaming: Bool { renamingPath != nil }

        init(workspace: WorkspaceModel) {
            self.workspace = workspace
        }

        // MARK: - Tree synchronization

        func syncAppearance(colorRevision: Int) {
            guard lastColorRevision != colorRevision else { return }
            lastColorRevision = colorRevision
            let bg = resolvedBackgroundColor()
            outlineView?.backgroundColor = bg
            scrollView?.backgroundColor = bg
            guard renamingPath == nil else { deferredBadgeSync = true; return }
            outlineView?.reloadData()
        }

        func syncTree(_ tree: [ProjectFileNode]) {
            guard tree != lastTree else { return }
            if renamingPath != nil {
                deferredTreeSync = tree
                return
            }
            lastTree = tree
            guard let outlineView else { return }

            var expandedPaths = currentExpandedPaths(in: outlineView)
            for move in workspace.workspaceFolderMoves {
                expandedPaths = Set(expandedPaths.map { path in
                    path == move.from ? move.to
                        : path.hasPrefix(move.from + "/") ? move.to + path.dropFirst(move.from.count) : path
                })
            }
            workspace.workspaceFolderMoves = []
            let selectedPaths = currentSelectedPaths(in: outlineView)

            var nextBoxes: [String: OutlineNodeBox] = [:]
            func build(_ nodes: [ProjectFileNode]) -> [OutlineNodeBox] {
                nodes.map { node in
                    let box = boxesByPath[node.path] ?? OutlineNodeBox(node: node)
                    box.node = node
                    box.children = build(node.children ?? [])
                    nextBoxes[node.path] = box
                    return box
                }
            }
            roots = build(tree)
            boxesByPath = nextBoxes

            suppressingSelectionActivation = true
            outlineView.reloadData()
            for path in expandedPaths.sorted(by: { $0.count < $1.count }) {
                if let box = boxesByPath[path], box.node.isDirectory {
                    outlineView.expandItem(box)
                }
            }
            selectRows(for: selectedPaths, in: outlineView)
            suppressingSelectionActivation = false
        }

        func syncBadges(activeURL: URL?, pinnedURL: URL?, automaticURL: URL?) {
            guard activeURL != lastActiveURL || pinnedURL != lastPinnedURL || automaticURL != lastAutomaticURL else { return }
            lastActiveURL = activeURL
            lastPinnedURL = pinnedURL
            lastAutomaticURL = automaticURL
            guard renamingPath == nil else { deferredBadgeSync = true; return }
            guard let outlineView, outlineView.numberOfRows > 0 else { return }
            let rows = IndexSet(0..<outlineView.numberOfRows)
            outlineView.reloadData(forRowIndexes: rows, columnIndexes: IndexSet(integer: 0))
        }

        private func flushDeferredReloads() {
            if let tree = deferredTreeSync {
                deferredTreeSync = nil
                deferredBadgeSync = false
                syncTree(tree)
            } else if deferredBadgeSync {
                deferredBadgeSync = false
                outlineView?.reloadData()
            }
        }

        func revealAndSelect(paths: [String]) {
            guard let outlineView, renamingPath == nil else { return }
            for path in paths {
                expandAncestors(of: path, in: outlineView)
            }
            suppressingSelectionActivation = true
            selectRows(for: Set(paths), in: outlineView)
            if let first = paths.first, let box = boxesByPath[first] {
                let row = outlineView.row(forItem: box)
                if row >= 0 { outlineView.scrollRowToVisible(row) }
            }
            suppressingSelectionActivation = false
        }

        private func expandAncestors(of path: String, in outlineView: NSOutlineView) {
            var ancestors: [String] = []
            var cur = WorkspacePathRules.parentDirectory(of: path)
            while !cur.isEmpty {
                ancestors.append(cur)
                cur = WorkspacePathRules.parentDirectory(of: cur)
            }
            for ancestor in ancestors.reversed() {
                if let box = boxesByPath[ancestor] {
                    outlineView.expandItem(box)
                }
            }
        }

        private func currentExpandedPaths(in outlineView: NSOutlineView) -> Set<String> {
            var result: Set<String> = []
            for (path, box) in boxesByPath where box.node.isDirectory && outlineView.isItemExpanded(box) {
                result.insert(path)
            }
            return result
        }

        func currentSelectedPaths(in outlineView: NSOutlineView) -> Set<String> {
            var result: Set<String> = []
            for row in outlineView.selectedRowIndexes {
                if let box = outlineView.item(atRow: row) as? OutlineNodeBox {
                    result.insert(box.node.path)
                }
            }
            return result
        }

        func orderedSelectedPaths(in outlineView: NSOutlineView) -> [String] {
            outlineView.selectedRowIndexes.compactMap { row in
                (outlineView.item(atRow: row) as? OutlineNodeBox)?.node.path
            }
        }

        private func selectRows(for paths: Set<String>, in outlineView: NSOutlineView) {
            var indexes = IndexSet()
            for path in paths {
                if let box = boxesByPath[path] {
                    let row = outlineView.row(forItem: box)
                    if row >= 0 { indexes.insert(row) }
                }
            }
            outlineView.selectRowIndexes(indexes, byExtendingSelection: false)
        }

        /// Dynamic `.windowBackgroundColor` when the default system palette is active so
        /// `NSOutlineView` and its text fields render over an opaque backing store in both
        /// `.aqua` and `.darkAqua` instead of transparent-layer font thickening.
        func resolvedBackgroundColor() -> NSColor {
            let appearance = AppearanceSettings.shared
            let hasCustomGutter = UserDefaults.standard.string(forKey: "appearance.color.gutterBackground") != nil
            if appearance.theme == .system && !hasCustomGutter {
                return .windowBackgroundColor
            }
            return appearance.color(for: .gutterBackground)
        }

        /// Dynamic `.labelColor` when the default system palette is active so per-window
        /// `.aqua`/`.darkAqua` overrides (including rendered sidebar checks) keep full contrast.
        private func resolvedTextColor() -> NSColor {
            let appearance = AppearanceSettings.shared
            let hasCustomBodyText = UserDefaults.standard.string(forKey: "appearance.color.bodyText") != nil
            if appearance.theme == .system && !hasCustomBodyText {
                return .labelColor
            }
            return appearance.color(for: .bodyText)
        }

        // MARK: - NSOutlineViewDataSource

        func outlineView(_ outlineView: NSOutlineView, numberOfChildrenOfItem item: Any?) -> Int {
            guard let box = item as? OutlineNodeBox else { return roots.count }
            return box.children.count
        }

        func outlineView(_ outlineView: NSOutlineView, child index: Int, ofItem item: Any?) -> Any {
            guard let box = item as? OutlineNodeBox else { return roots[index] }
            return box.children[index]
        }

        func outlineView(_ outlineView: NSOutlineView, isItemExpandable item: Any) -> Bool {
            guard let box = item as? OutlineNodeBox else { return false }
            return box.node.isDirectory && !box.children.isEmpty
        }

        // MARK: - NSOutlineViewDelegate (Cell rendering)

        func outlineView(_ outlineView: NSOutlineView, viewFor tableColumn: NSTableColumn?, item: Any) -> NSView? {
            guard let box = item as? OutlineNodeBox else { return nil }
            let node = box.node
            let identifier = NSUserInterfaceItemIdentifier("WorkspaceRowCell")
            let cell = (outlineView.makeView(withIdentifier: identifier, owner: self) as? WorkspaceRowCellView)
                ?? WorkspaceRowCellView(identifier: identifier)

            let root = workspace.projectURL
            let url = root?.appendingPathComponent(node.path).standardizedFileURL
                ?? URL(fileURLWithPath: node.path)
            let isSource = !node.isDirectory && WorkspaceModel.isSourceFile(url)
            let isActive = !node.isDirectory && url == workspace.activeDocumentURL?.standardizedFileURL
            let isPinned = isSource && url == workspace.pinnedBuildTarget?.standardizedFileURL
            let isAutoTarget = isSource && !isPinned && url == workspace.automaticBuildTarget?.standardizedFileURL

            let iconName: String
            if node.isDirectory {
                iconName = "folder"
            } else if isSource {
                iconName = url.pathExtension.lowercased() == "bib" ? "book" : "doc.text"
            } else {
                iconName = url.pathExtension.lowercased() == "pdf" ? "doc.richtext" : "photo"
            }

            cell.configure(
                name: node.name,
                path: node.path,
                isDirectory: node.isDirectory,
                iconName: iconName,
                isActive: isActive,
                isPinned: isPinned,
                isAutoTarget: isAutoTarget,
                baseTextColor: resolvedTextColor(),
                rowBackgroundColor: resolvedBackgroundColor(),
                delegate: self
            )
            return cell
        }

        // MARK: - Click & Double-click

        @objc func handleSingleClick(_ sender: Any?) {
            guard !suppressingSelectionActivation, let outlineView else { return }
            let modifiers = NSApp.currentEvent?.modifierFlags.intersection([.command, .shift]) ?? []
            guard modifiers.isEmpty else { return }
            let clickedRow = outlineView.clickedRow
            guard clickedRow >= 0, let box = outlineView.item(atRow: clickedRow) as? OutlineNodeBox else { return }
            let node = box.node
            if node.isDirectory {
                if outlineView.isItemExpanded(box) {
                    outlineView.collapseItem(box)
                } else {
                    outlineView.expandItem(box)
                }
                return
            }
            guard let root = workspace.projectURL else { return }
            let url = root.appendingPathComponent(node.path).standardizedFileURL
            if WorkspaceModel.isSourceFile(url) {
                Task { await workspace.activateDocument(url) }
            }
        }

        @objc func handleDoubleClick(_ sender: Any?) {
            guard let outlineView else { return }
            let clickedRow = outlineView.clickedRow
            guard clickedRow >= 0, let box = outlineView.item(atRow: clickedRow) as? OutlineNodeBox else { return }
            let node = box.node
            if node.isDirectory { return }
            guard let root = workspace.projectURL else { return }
            let url = root.appendingPathComponent(node.path).standardizedFileURL
            if WorkspaceModel.isSourceFile(url) {
                Task { await workspace.activateDocument(url) }
            } else {
                workspace.openWithDefaultApp(relativePaths: [node.path])
            }
        }

        // MARK: - Inline Rename

        func beginInlineRename(for path: String) {
            guard let outlineView, let box = boxesByPath[path] else { return }
            expandAncestors(of: path, in: outlineView)
            let row = outlineView.row(forItem: box)
            guard row >= 0 else { return }
            outlineView.scrollRowToVisible(row)
            guard let cell = outlineView.view(atColumn: 0, row: row, makeIfNecessary: true) as? WorkspaceRowCellView,
                  let field = cell.textField else { return }
            renamingPath = path
            renameCancelled = false
            field.isEditable = true
            field.isSelectable = true
            field.drawsBackground = true
            field.backgroundColor = .textBackgroundColor
            field.focusRingType = .default
            outlineView.window?.makeFirstResponder(field)
            let (stem, _) = WorkspacePathRules.splitName(box.node.name, isDirectory: box.node.isDirectory)
            field.currentEditor()?.selectedRange = NSRange(location: 0, length: (stem as NSString).length)
        }

        func control(_ control: NSControl, textView: NSTextView, doCommandBy commandSelector: Selector) -> Bool {
            if commandSelector == #selector(NSResponder.cancelOperation(_:)) {
                renameCancelled = true
                if let path = renamingPath, let box = boxesByPath[path], let field = control as? NSTextField {
                    field.stringValue = box.node.name
                }
                outlineView?.window?.makeFirstResponder(outlineView)
                return true
            }
            return false
        }

        func controlTextDidEndEditing(_ obj: Notification) {
            guard let field = obj.object as? NSTextField else { return }
            field.isEditable = false
            field.isSelectable = false
            field.backgroundColor = resolvedBackgroundColor()
            guard let path = renamingPath, let box = boxesByPath[path] else {
                renamingPath = nil
                flushDeferredReloads()
                return
            }
            let wasCancelled = renameCancelled
            renamingPath = nil
            renameCancelled = false
            let proposed = field.stringValue
            let originalName = box.node.name
            if wasCancelled || proposed == originalName {
                field.stringValue = originalName
                flushDeferredReloads()
                return
            }
            let isDir = box.node.isDirectory
            Task { @MainActor [weak self] in
                guard let self else { return }
                let ok = await self.workspace.renameWorkspaceItem(at: path, to: proposed, isDirectory: isDir)
                if !ok, let outlineView = self.outlineView {
                    // Reload by item identity instead of mutating a possibly recycled field across await.
                    if let currentBox = self.boxesByPath[path] {
                        let row = outlineView.row(forItem: currentBox)
                        if row >= 0 {
                            outlineView.reloadData(forRowIndexes: IndexSet(integer: row), columnIndexes: IndexSet(integer: 0))
                        }
                    }
                }
                self.flushDeferredReloads()
            }
        }

        // MARK: - Drag and Drop

        func outlineView(_ outlineView: NSOutlineView, pasteboardWriterForItem item: Any) -> (any NSPasteboardWriting)? {
            guard let box = item as? OutlineNodeBox, let root = workspace.projectURL else { return nil }
            let url = root.appendingPathComponent(box.node.path).standardizedFileURL
            let item = NSPasteboardItem()
            item.setString(box.node.path, forType: .pitexWorkspacePath)
            item.setString(url.absoluteString, forType: .fileURL)
            return item
        }

        private func targetDirectory(for proposedItem: Any?) -> (directory: String, box: OutlineNodeBox?) {
            guard let box = proposedItem as? OutlineNodeBox else { return ("", nil) }
            if box.node.isDirectory {
                return (box.node.path, box)
            }
            let parent = WorkspacePathRules.parentDirectory(of: box.node.path)
            return (parent, parent.isEmpty ? nil : boxesByPath[parent])
        }

        func outlineView(
            _ outlineView: NSOutlineView,
            validateDrop info: any NSDraggingInfo,
            proposedItem item: Any?,
            proposedChildIndex index: Int
        ) -> NSDragOperation {
            guard workspace.projectURL != nil else { return [] }
            let (destDir, destBox) = targetDirectory(for: item)

            if (info.draggingSource as AnyObject?) === outlineView {
                let paths = draggedWorkspacePaths(from: info.draggingPasteboard)
                let topLevel = WorkspacePathRules.topLevelPaths(paths)
                let movable = topLevel.contains { path in
                    let isDir = boxesByPath[path]?.node.isDirectory ?? false
                    return WorkspacePathRules.canMove(sourcePath: path, intoDirectory: destDir, isDirectory: isDir)
                }
                guard movable else { return [] }
                outlineView.setDropItem(destBox, dropChildIndex: NSOutlineViewDropOnItemIndex)
                return .move
            }

            let urls = draggedFileURLs(from: info.draggingPasteboard)
            guard !urls.isEmpty else { return [] }
            outlineView.setDropItem(destBox, dropChildIndex: NSOutlineViewDropOnItemIndex)
            return .copy
        }

        func outlineView(
            _ outlineView: NSOutlineView,
            acceptDrop info: any NSDraggingInfo,
            item: Any?,
            childIndex index: Int
        ) -> Bool {
            let (destDir, _) = targetDirectory(for: item)
            if (info.draggingSource as AnyObject?) === outlineView {
                let paths = draggedWorkspacePaths(from: info.draggingPasteboard)
                guard !paths.isEmpty else { return false }
                Task { @MainActor [weak self] in
                    await self?.workspace.moveWorkspaceItems(paths, intoDirectory: destDir)
                }
                return true
            }
            let urls = draggedFileURLs(from: info.draggingPasteboard)
            guard !urls.isEmpty else { return false }
            Task { @MainActor [weak self] in
                await self?.workspace.copyExternalItems(urls, intoDirectory: destDir)
            }
            return true
        }

        private func draggedWorkspacePaths(from pasteboard: NSPasteboard) -> [String] {
            (pasteboard.pasteboardItems ?? []).compactMap { $0.string(forType: .pitexWorkspacePath) }
        }

        private func draggedFileURLs(from pasteboard: NSPasteboard) -> [URL] {
            let options: [NSPasteboard.ReadingOptionKey: Any] = [.urlReadingFileURLsOnly: true]
            return (pasteboard.readObjects(forClasses: [NSURL.self], options: options) as? [URL]) ?? []
        }

        // MARK: - Context Menu

        private var menuTargetPaths: [String] = []
        private var menuTargetDirectory = ""

        func buildContextMenu(forClickedRow row: Int) -> NSMenu? {
            guard let outlineView, workspace.projectURL != nil else { return nil }
            let isSSH = workspace.remote != nil
            let sshSuffix = String(localized: "workspace.ssh_unavailable_suffix")

            if row >= 0, let clickedBox = outlineView.item(atRow: row) as? OutlineNodeBox {
                if !outlineView.isRowSelected(row) {
                    suppressingSelectionActivation = true
                    outlineView.selectRowIndexes(IndexSet(integer: row), byExtendingSelection: false)
                    suppressingSelectionActivation = false
                }
                menuTargetPaths = orderedSelectedPaths(in: outlineView)
                if menuTargetPaths.count == 1 {
                    menuTargetDirectory = clickedBox.node.isDirectory
                        ? clickedBox.node.path
                        : WorkspacePathRules.parentDirectory(of: clickedBox.node.path)
                } else {
                    menuTargetDirectory = ""
                }
            } else {
                menuTargetPaths = []
                menuTargetDirectory = ""
            }

            let menu = NSMenu()
            menu.autoenablesItems = false
            let singleBox = menuTargetPaths.count == 1 ? boxesByPath[menuTargetPaths[0]] : nil

            func addItem(
                _ title: String,
                action: Selector,
                keyEquivalent: String = "",
                modifiers: NSEvent.ModifierFlags = [],
                enabled: Bool = true,
                tooltip: String? = nil,
                state: NSControl.StateValue = .off
            ) {
                let item = NSMenuItem(title: title, action: action, keyEquivalent: keyEquivalent)
                item.keyEquivalentModifierMask = modifiers
                item.target = self
                item.isEnabled = enabled
                item.toolTip = tooltip
                item.state = state
                menu.addItem(item)
            }

            if menuTargetPaths.count <= 1 {
                addItem(String(localized: "workspace.new_file"), action: #selector(menuNewFile))
                addItem(String(localized: "workspace.new_folder"), action: #selector(menuNewFolder), keyEquivalent: "n", modifiers: [.command, .shift])
            }

            if let singleBox, !singleBox.node.isDirectory,
               (singleBox.node.path as NSString).pathExtension.lowercased() == "tex",
               let root = workspace.projectURL {
                let url = root.appendingPathComponent(singleBox.node.path).standardizedFileURL
                let isPinned = workspace.pinnedBuildTarget?.standardizedFileURL == url
                menu.addItem(.separator())
                addItem(
                    isPinned ? String(localized: "workspace.unset_main_file") : String(localized: "workspace.set_main_file"),
                    action: #selector(menuSetMainFile),
                    state: isPinned ? .on : .off
                )
            }

            if !menuTargetPaths.isEmpty {
                menu.addItem(.separator())
                if menuTargetPaths.count == 1 {
                    addItem(String(localized: "workspace.rename"), action: #selector(menuRename))
                }
                addItem(String(localized: "workspace.duplicate"), action: #selector(menuDuplicate), keyEquivalent: "d", modifiers: [.command])
                addItem(
                    String(localized: "workspace.move_to_trash") + (isSSH ? sshSuffix : ""),
                    action: #selector(menuMoveToTrash),
                    keyEquivalent: "\u{08}",
                    modifiers: [.command],
                    enabled: !isSSH,
                    tooltip: isSSH ? String(localized: "workspace.ssh_trash_unavailable") : nil
                )
            }

            menu.addItem(.separator())
            addItem(String(localized: "workspace.copy_path"), action: #selector(menuCopyPath), keyEquivalent: "c", modifiers: [.command, .option])
            if !menuTargetPaths.isEmpty {
                addItem(String(localized: "workspace.copy_relative_path"), action: #selector(menuCopyRelativePath), keyEquivalent: "c", modifiers: [.command, .option, .shift])
            }

            menu.addItem(.separator())
            addItem(
                String(localized: "workspace.reveal_in_finder") + (isSSH ? sshSuffix : ""),
                action: #selector(menuRevealInFinder),
                enabled: !isSSH,
                tooltip: isSSH ? String(localized: "workspace.ssh_finder_unavailable") : nil
            )
            if !menuTargetPaths.isEmpty {
                addItem(
                    String(localized: "workspace.open_default_app") + (isSSH ? sshSuffix : ""),
                    action: #selector(menuOpenDefaultApp),
                    enabled: !isSSH,
                    tooltip: isSSH ? String(localized: "workspace.ssh_default_app_unavailable") : nil
                )
            }
            if menuTargetPaths.count <= 1 {
                addItem(String(localized: "workspace.open_in_terminal"), action: #selector(menuOpenInTerminal))
            }

            return menu
        }

        // MARK: - Menu & Keyboard Actions

        @objc private func menuNewFile() {
            workspace.promptAndCreateWorkspaceFile(inDirectory: menuTargetDirectory)
        }

        @objc private func menuNewFolder() {
            workspace.promptAndCreateWorkspaceFolder(inDirectory: menuTargetDirectory)
        }

        @objc private func menuSetMainFile() {
            guard let path = menuTargetPaths.first else { return }
            workspace.setMainFile(relativePath: path)
        }

        @objc private func menuRename() {
            guard let path = menuTargetPaths.first else { return }
            beginInlineRename(for: path)
        }

        @objc private func menuDuplicate() {
            let paths = menuTargetPaths
            Task { await workspace.duplicateWorkspaceItems(paths) }
        }

        @objc private func menuMoveToTrash() {
            let paths = menuTargetPaths
            Task { await workspace.trashWorkspaceItems(paths) }
        }

        @objc private func menuCopyPath() {
            workspace.copyPaths(for: menuTargetPaths, relative: false)
        }

        @objc private func menuCopyRelativePath() {
            workspace.copyPaths(for: menuTargetPaths, relative: true)
        }

        @objc private func menuRevealInFinder() {
            workspace.revealInFinder(relativePaths: menuTargetPaths)
        }

        @objc private func menuOpenDefaultApp() {
            workspace.openWithDefaultApp(relativePaths: menuTargetPaths)
        }

        @objc private func menuOpenInTerminal() {
            workspace.openInTerminal(relativePath: menuTargetPaths.first)
        }

        func handleCommandShortcut(_ event: NSEvent) -> Bool {
            guard let outlineView, renamingPath == nil else { return false }
            let mods = event.modifierFlags.intersection([.command, .option, .control, .shift])
            guard mods.contains(.command) else { return false }
            let selected = orderedSelectedPaths(in: outlineView)

            // Cmd+Delete / Cmd+Backspace: Move to Trash.
            if mods == [.command] && (event.keyCode == 51 || event.keyCode == 117) {
                guard !selected.isEmpty else { return false }
                Task { await workspace.trashWorkspaceItems(selected) }
                return true
            }

            // Cmd+D: Duplicate.
            if mods == [.command] && event.charactersIgnoringModifiers?.lowercased() == "d" {
                guard !selected.isEmpty else { return false }
                Task { await workspace.duplicateWorkspaceItems(selected) }
                return true
            }

            // Opt+Cmd+C: Copy Path; Shift+Opt+Cmd+C: Copy Relative Path.
            if (mods == [.command, .option] || mods == [.command, .option, .shift]),
               event.charactersIgnoringModifiers?.lowercased() == "c" {
                workspace.copyPaths(for: selected, relative: mods.contains(.shift))
                return true
            }

            // Shift+Cmd+N: New Folder in target directory.
            if mods == [.command, .shift] && event.charactersIgnoringModifiers?.lowercased() == "n" {
                let dir: String
                if selected.count == 1, let box = boxesByPath[selected[0]] {
                    dir = box.node.isDirectory ? box.node.path : WorkspacePathRules.parentDirectory(of: box.node.path)
                } else {
                    dir = ""
                }
                workspace.promptAndCreateWorkspaceFolder(inDirectory: dir)
                return true
            }

            // Cmd+O or Cmd+Down: Open selected file(s) before AppCommands' File -> Open… steals Cmd+O.
            if mods == [.command] && (event.charactersIgnoringModifiers?.lowercased() == "o" || event.keyCode == 125) {
                guard let root = workspace.projectURL, !selected.isEmpty else { return false }
                for path in selected {
                    guard let box = boxesByPath[path], !box.node.isDirectory else { continue }
                    let url = root.appendingPathComponent(path).standardizedFileURL
                    if WorkspaceModel.isSourceFile(url) {
                        Task { await workspace.activateDocument(url) }
                    } else {
                        workspace.openWithDefaultApp(relativePaths: [path])
                    }
                }
                return true
            }

            return false
        }

        func handleKeyDown(_ event: NSEvent) -> Bool {
            guard let outlineView, renamingPath == nil else { return false }
            let mods = event.modifierFlags.intersection([.command, .option, .control, .shift])
            if mods.contains(.command) {
                return handleCommandShortcut(event)
            }
            let selected = orderedSelectedPaths(in: outlineView)

            // Return or F2 with no modifiers: inline rename single selection.
            if mods.isEmpty && (event.keyCode == 36 || event.keyCode == 76 || event.keyCode == 120) {
                if selected.count == 1 {
                    beginInlineRename(for: selected[0])
                    return true
                }
            }

            return false
        }
    }
}

@MainActor
final class WorkspaceNativeOutlineView: NSOutlineView {
    weak var coordinator: WorkspaceOutlineView.Coordinator?

    override var undoManager: UndoManager? {
        coordinator?.workspace.workspaceUndoManager ?? super.undoManager
    }

    override func menu(for event: NSEvent) -> NSMenu? {
        let point = convert(event.locationInWindow, from: nil)
        let row = self.row(at: point)
        return coordinator?.buildContextMenu(forClickedRow: row)
    }

    override func performKeyEquivalent(with event: NSEvent) -> Bool {
        if window?.firstResponder === self,
           coordinator?.isRenaming == false,
           coordinator?.handleCommandShortcut(event) == true {
            return true
        }
        return super.performKeyEquivalent(with: event)
    }

    override func keyDown(with event: NSEvent) {
        if coordinator?.handleKeyDown(event) == true { return }
        super.keyDown(with: event)
    }
}

@MainActor
private final class WorkspaceRowCellView: NSTableCellView {
    private let iconView = NSImageView()
    private let nameField = NSTextField(labelWithString: "")
    private let badgeView = NSImageView()
    private var baseTextColor: NSColor = .labelColor
    private var rowBackgroundColor: NSColor = .windowBackgroundColor
    private var isActiveRow = false
    private var isPinnedRow = false
    private var isAutoTargetRow = false

    override var backgroundStyle: NSView.BackgroundStyle {
        didSet {
            applyColors()
            needsDisplay = true
        }
    }

    init(identifier: NSUserInterfaceItemIdentifier) {
        super.init(frame: .zero)
        self.identifier = identifier

        iconView.translatesAutoresizingMaskIntoConstraints = false
        iconView.imageScaling = .scaleProportionallyDown
        addSubview(iconView)

        nameField.translatesAutoresizingMaskIntoConstraints = false
        nameField.font = NSFont.systemFont(ofSize: 13, weight: .regular)
        nameField.lineBreakMode = .byTruncatingMiddle
        nameField.isEditable = false
        nameField.isSelectable = false
        nameField.isBordered = false
        nameField.drawsBackground = true
        addSubview(nameField)
        self.textField = nameField

        badgeView.translatesAutoresizingMaskIntoConstraints = false
        badgeView.imageScaling = .scaleProportionallyDown
        badgeView.isHidden = true
        addSubview(badgeView)

        NSLayoutConstraint.activate([
            iconView.leadingAnchor.constraint(equalTo: leadingAnchor, constant: 4),
            iconView.centerYAnchor.constraint(equalTo: centerYAnchor),
            iconView.widthAnchor.constraint(equalToConstant: 15),
            iconView.heightAnchor.constraint(equalToConstant: 15),

            nameField.leadingAnchor.constraint(equalTo: iconView.trailingAnchor, constant: 6),
            nameField.centerYAnchor.constraint(equalTo: centerYAnchor),
            nameField.trailingAnchor.constraint(lessThanOrEqualTo: badgeView.leadingAnchor, constant: -4),

            badgeView.trailingAnchor.constraint(equalTo: trailingAnchor, constant: -6),
            badgeView.centerYAnchor.constraint(equalTo: centerYAnchor),
            badgeView.widthAnchor.constraint(equalToConstant: 12),
            badgeView.heightAnchor.constraint(equalToConstant: 12),
        ])
    }

    required init?(coder: NSCoder) { nil }

    override func draw(_ dirtyRect: NSRect) {
        super.draw(dirtyRect)
        if isActiveRow && backgroundStyle != .emphasized {
            baseTextColor.withAlphaComponent(0.10).setFill()
            NSBezierPath(roundedRect: bounds.insetBy(dx: 2, dy: 1), xRadius: 4, yRadius: 4).fill()
        }
    }

    func configure(
        name: String,
        path: String,
        isDirectory: Bool,
        iconName: String,
        isActive: Bool,
        isPinned: Bool,
        isAutoTarget: Bool,
        baseTextColor: NSColor,
        rowBackgroundColor: NSColor,
        delegate: NSTextFieldDelegate
    ) {
        if !nameField.isEditable {
            nameField.stringValue = name
        }
        self.baseTextColor = baseTextColor
        self.rowBackgroundColor = rowBackgroundColor
        self.isActiveRow = isActive
        self.isPinnedRow = isPinned
        self.isAutoTargetRow = isAutoTarget
        nameField.delegate = delegate
        toolTip = path
        setAccessibilityIdentifier(isDirectory ? "pitex.project.dir.\(path)" : "pitex.project.file.\(path)")

        let symbolConfig = NSImage.SymbolConfiguration(pointSize: 12, weight: .regular)
        iconView.image = NSImage(systemSymbolName: iconName, accessibilityDescription: nil)?
            .withSymbolConfiguration(symbolConfig)

        if isPinned {
            badgeView.isHidden = false
            badgeView.image = NSImage(systemSymbolName: "pin.fill", accessibilityDescription: nil)?
                .withSymbolConfiguration(NSImage.SymbolConfiguration(pointSize: 10, weight: .regular))
        } else if isAutoTarget {
            badgeView.isHidden = false
            badgeView.image = NSImage(systemSymbolName: "hammer", accessibilityDescription: nil)?
                .withSymbolConfiguration(NSImage.SymbolConfiguration(pointSize: 10, weight: .regular))
        } else {
            badgeView.isHidden = true
            badgeView.image = nil
        }

        applyColors()
        needsDisplay = true
    }

    private func applyColors() {
        let emphasized = backgroundStyle == .emphasized
        let fg: NSColor = emphasized ? .alternateSelectedControlTextColor : baseTextColor
        nameField.textColor = fg
        if !emphasized && !isActiveRow && !nameField.isEditable {
            nameField.drawsBackground = true
            nameField.backgroundColor = rowBackgroundColor
        } else {
            nameField.drawsBackground = false
        }
        iconView.contentTintColor = emphasized ? .alternateSelectedControlTextColor : baseTextColor.withAlphaComponent(0.78)
        if isPinnedRow {
            badgeView.contentTintColor = emphasized ? .alternateSelectedControlTextColor : .systemOrange
        } else if isAutoTargetRow {
            badgeView.contentTintColor = emphasized ? .alternateSelectedControlTextColor : baseTextColor.withAlphaComponent(0.55)
        }
    }
}
