import AppKit
import LanguageCore
import ProjectCore
import ProjectFeature
import SwiftUI

extension SidebarSection {
    var titleKey: LocalizedStringKey {
        switch self {
        case .outline: "sidebar.outline"
        case .labels: "sidebar.labels"
        case .bibtex: "sidebar.bibtex"
        }
    }
}

enum ProjectNavigatorSection: String, CaseIterable {
    case workspace, project, todos, search
    var titleKey: LocalizedStringKey { LocalizedStringKey("sidebar." + rawValue) }
}

/// Document structure above Workspace | Project | TODOs | Search.
struct ProjectSidebarView: View {
    @ObservedObject var workspace: WorkspaceModel
    /// Inline-rename state for the TODOs pane (which row, draft text).
    @State private var editingTodoID: DocumentTodoItem.ID?
    @State private var editingTodoText = ""
    @State private var bibliographyFilter = ""
    /// Project Search page fields.
    @State private var searchQuery = ""
    @State private var searchReplacement = ""
    @State private var searchCaseSensitive = false
    @State private var searchWholeWord = false
    @State private var searchRegex = false
    @State private var searchInclude = ""
    @State private var searchExclude = ""
    @FocusState private var searchFocused: Bool

    var body: some View {
        VSplitView {
            structurePane
                .frame(minHeight: 120, idealHeight: 350, maxHeight: .infinity)
            navigatorPane
                .frame(minHeight: 160, idealHeight: 280, maxHeight: .infinity)
        }
        .accessibilityIdentifier("pitex.projectOutline")
    }

    private var structurePane: some View {
        VStack(spacing: 0) {
            // Segments clip their labels once the column gets narrow, so
            // fall back to a compact menu picker below the fit width.
            ViewThatFits(in: .horizontal) {
                Picker("sidebar.outline", selection: $workspace.sidebarSection) {
                    ForEach(SidebarSection.allCases) { item in
                        Text(item.titleKey).tag(item)
                    }
                }
                .pickerStyle(.segmented)
                .labelsHidden()
                .controlSize(.small)
                .fixedSize()

                Picker("sidebar.outline", selection: $workspace.sidebarSection) {
                    ForEach(SidebarSection.allCases) { item in
                        Text(item.titleKey).tag(item)
                    }
                }
                .labelsHidden()
                .controlSize(.small)
                .frame(maxWidth: .infinity, alignment: .leading)
            }
            .padding(6)
            .accessibilityIdentifier("pitex.sidebar.section")

            Divider()

            sectionContent
        }
    }

    private var navigatorPane: some View {
        VStack(spacing: 0) {
            ViewThatFits(in: .horizontal) {
                navigatorPicker
                    .pickerStyle(.segmented)
                    .fixedSize()
                navigatorPicker.frame(maxWidth: .infinity, alignment: .leading)
            }
            .labelsHidden()
            .controlSize(.small)
            .padding(6)
            .accessibilityIdentifier("pitex.sidebar.projectSection")

            // Keep each page mounted so switching tabs preserves folder disclosure state.
            ZStack(alignment: .top) {
                fileSection(isWorkspace: true)
                    .opacity(workspace.navigatorSection == .workspace ? 1 : 0)
                    .allowsHitTesting(workspace.navigatorSection == .workspace)
                    .accessibilityHidden(workspace.navigatorSection != .workspace)
                fileSection(isWorkspace: false)
                    .opacity(workspace.navigatorSection == .project ? 1 : 0)
                    .allowsHitTesting(workspace.navigatorSection == .project)
                    .accessibilityHidden(workspace.navigatorSection != .project)
                todosPane
                    .opacity(workspace.navigatorSection == .todos ? 1 : 0)
                    .allowsHitTesting(workspace.navigatorSection == .todos)
                    .accessibilityHidden(workspace.navigatorSection != .todos)
                searchPane
                    .opacity(workspace.navigatorSection == .search ? 1 : 0)
                    .allowsHitTesting(workspace.navigatorSection == .search)
                    .accessibilityHidden(workspace.navigatorSection != .search)
            }
        }
    }

    private var navigatorPicker: some View {
        Picker("sidebar.workspace", selection: $workspace.navigatorSection) {
            ForEach(ProjectNavigatorSection.allCases, id: \.self) { section in
                Text(section.titleKey).tag(section)
            }
        }
    }

    // MARK: - Upper section (document structure)

    @ViewBuilder
    private var sectionContent: some View {
        switch workspace.sidebarSection {
        case .outline:
            outlinePane
        case .labels:
            labelsPane
        case .bibtex:
            bibtexPane
        }
    }

    private var outlinePane: some View {
        VStack(alignment: .leading, spacing: 0) {
            HStack {
                Text("sidebar.outline")
                    .font(.caption.weight(.semibold))
                    .foregroundStyle(.secondary)
                Spacer()
                Button {
                    workspace.rescanProject()
                } label: {
                    Image(systemName: "arrow.clockwise")
                }
                .buttonStyle(.borderless)
                .help(String(localized: "sidebar.rescan_help"))
            }
            .padding(.horizontal, 10)
            .padding(.top, 8)

            if workspace.outlineItems.isEmpty {
                Text("sidebar.no_outline")
                    .font(.callout)
                    .foregroundStyle(.secondary)
                    .frame(maxWidth: .infinity, maxHeight: .infinity)
            } else {
                List(workspace.outlineItems) { item in
                    Button {
                        Task { await workspace.reveal(file: item.file, line: item.line) }
                    } label: {
                        Text(verbatim: item.title)
                            .lineLimit(1)
                            .padding(.leading, CGFloat(item.level) * 10)
                    }
                    .buttonStyle(.plain)
                }
                .listStyle(.plain)
            }
        }
        .frame(maxHeight: .infinity)
        .accessibilityIdentifier("pitex.sidebar.outline")
    }

    private var labelsPane: some View {
        Group {
            if workspace.labelItems.isEmpty {
                ContentUnavailableView(
                    "sidebar.no_labels",
                    systemImage: "tag",
                    description: Text("sidebar.no_labels_detail")
                )
            } else {
                List(workspace.labelItems) { item in
                    Button {
                        Task { await workspace.reveal(file: item.file, line: item.line) }
                    } label: {
                        HStack(spacing: 6) {
                            Image(systemName: "tag")
                                .foregroundStyle(.secondary)
                            Text(verbatim: item.name)
                                .lineLimit(1)
                            Spacer()
                            Text(verbatim: item.file.map { "\($0.lastPathComponent):\(item.line)" } ?? "\(item.line)")
                                .font(.caption2)
                                .foregroundStyle(.tertiary)
                        }
                    }
                    .buttonStyle(.plain)
                }
                .listStyle(.plain)
            }
        }
        .frame(maxHeight: .infinity)
        .accessibilityIdentifier("pitex.sidebar.labels")
    }

    private var bibtexPane: some View {
        VStack(spacing: 0) {
            HStack(spacing: 10) {
                Spacer()
                Button { workspace.presentAddReference() } label: {
                    Image(systemName: "plus")
                }
                .help(String(localized: "command.add_reference"))
                .accessibilityLabel(Text("command.add_reference"))
                .accessibilityIdentifier("pitex.sidebar.bibtex.addReference")
                Button { workspace.insertCitationFromZotero() } label: {
                    Image(systemName: "books.vertical")
                }
                .help(String(localized: "command.zotero_cite"))
                .accessibilityLabel(Text("command.zotero_cite"))
                .accessibilityIdentifier("pitex.sidebar.bibtex.zotero")
            }
            .buttonStyle(.borderless)
            .disabled(!workspace.hasProject)
            .padding(.horizontal, 10)
            .padding(.vertical, 4)

            if let note = workspace.bibliographyNote {
                HStack(alignment: .top, spacing: 6) {
                    Text(verbatim: note)
                        .font(.caption2)
                        .foregroundStyle(.secondary)
                        .fixedSize(horizontal: false, vertical: true)
                        .textSelection(.enabled)
                    Spacer(minLength: 4)
                    Button {
                        workspace.bibliographyNote = nil
                    } label: {
                        Image(systemName: "xmark")
                            .imageScale(.small)
                    }
                    .buttonStyle(.borderless)
                }
                .padding(.horizontal, 10)
                .padding(.bottom, 4)
                .accessibilityIdentifier("pitex.sidebar.bibtex.note")
            }

            bibliographyList
        }
        .frame(maxHeight: .infinity)
        .accessibilityIdentifier("pitex.sidebar.bibtex")
    }

    private var bibliographyList: some View {
        Group {
            if workspace.bibliographyItems.isEmpty {
                ContentUnavailableView(
                    "sidebar.no_bib",
                    systemImage: "book",
                    description: Text("sidebar.no_bib_detail")
                )
            } else {
                VStack(spacing: 4) {
                    TextField("sidebar.bib_filter", text: $bibliographyFilter)
                        .textFieldStyle(.roundedBorder)
                        .controlSize(.small)
                        .padding(.horizontal, 8)
                        .accessibilityIdentifier("pitex.sidebar.bibtex.filter")
                    let items = workspace.bibliographyItems.filter { $0.entry.matches(bibliographyFilter) }
                    if items.isEmpty {
                        Text("sidebar.bib_no_match")
                            .font(.callout)
                            .foregroundStyle(.secondary)
                            .frame(maxWidth: .infinity, maxHeight: .infinity)
                    } else {
                        ScrollView {
                            LazyVStack(alignment: .leading, spacing: 1) {
                                ForEach(items) { item in
                                    bibliographyRow(item)
                                }
                            }
                            .padding(.horizontal, 4)
                        }
                    }
                }
            }
        }
        .frame(maxHeight: .infinity)
    }

    private func bibliographyRow(_ item: BibliographyItem) -> some View {
        let entry = item.entry
        let meta = [entry.author, entry.year, item.file].compactMap { $0 }.joined(separator: " · ")
        return Button {
            Task { await workspace.activateBibliographyItem(item, open: false) }
        } label: {
            HStack(alignment: .top, spacing: 6) {
                Image(systemName: "book")
                    .foregroundStyle(.secondary)
                VStack(alignment: .leading, spacing: 1) {
                    Text(verbatim: entry.key)
                        .lineLimit(1)
                    if let title = entry.title {
                        Text(verbatim: title)
                            .font(.caption)
                            .lineLimit(2)
                    }
                    Text(verbatim: meta)
                        .font(.caption2)
                        .foregroundStyle(.secondary)
                        .lineLimit(1)
                }
            }
            .padding(.horizontal, 8)
            .padding(.vertical, 3)
            .frame(maxWidth: .infinity, alignment: .leading)
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .help(entry.title ?? entry.key)
        .contextMenu {
            Button("sidebar.bib_insert_cite") {
                Task { await workspace.activateBibliographyItem(item, open: false) }
            }
            .disabled(workspace.activeDocumentURL?.pathExtension.lowercased() != "tex")
            Button("sidebar.bib_open_entry") {
                Task { await workspace.activateBibliographyItem(item, open: true) }
            }
        }
    }

    private var todosPane: some View {
        VStack(alignment: .leading, spacing: 0) {
            HStack {
                Text("sidebar.todos")
                    .font(.caption.weight(.semibold))
                    .foregroundStyle(.secondary)
                Text(verbatim: "\(workspace.todoItems.count)")
                    .font(.caption2)
                    .foregroundStyle(.tertiary)
                Spacer()
                Button {
                    workspace.addTodo()
                } label: {
                    Image(systemName: "plus")
                }
                .buttonStyle(.borderless)
                .disabled(!workspace.canAddTodo)
                .help(String(localized: "todos.add_help"))
                .accessibilityIdentifier("pitex.sidebar.todos.add")
            }
            .padding(.horizontal, 10)
            .padding(.top, 8)

            if workspace.todoItems.isEmpty {
                ContentUnavailableView(
                    "sidebar.no_todos",
                    systemImage: "checklist",
                    description: Text("sidebar.no_todos_detail")
                )
            } else {
                let repeated = Set(Dictionary(grouping: workspace.todoItems, by: \.text).filter { $0.value.count > 1 }.keys)
                List(workspace.todoItems) { item in
                    todoRow(item, name: todoName(item, repeated: repeated))
                }
                .listStyle(.plain)
            }
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .top)
        .accessibilityIdentifier("pitex.sidebar.todos")
    }

    /// The row's accessible name: its text, with its file and line when
    /// another row has the same text or it has none.
    private func todoName(_ item: DocumentTodoItem, repeated: Set<String>) -> String {
        guard item.text.isEmpty || repeated.contains(item.text) else { return item.text }
        return String(format: String(localized: "todos.item_a11y"), item.text, "\(item.file):\(item.line)")
    }

    private func todoRow(_ item: DocumentTodoItem, name: String) -> some View {
        HStack(spacing: 6) {
            Toggle(isOn: Binding(
                get: { item.done },
                set: { _ in workspace.toggleTodo(item) }
            )) {
                EmptyView()
            }
            .toggleStyle(.checkbox)
            .labelsHidden()
            .accessibilityLabel(Text(verbatim: name))

            if editingTodoID == item.id {
                TextField("", text: $editingTodoText)
                    .textFieldStyle(.plain)
                    .accessibilityLabel(Text(verbatim: String(format: String(localized: "todos.rename_a11y"), name)))
                    .onSubmit {
                        let text = editingTodoText
                        Task {
                            // A refused rename keeps the proposed text in the field; a note says why.
                            if await workspace.renameTodo(item, to: text), editingTodoID == item.id { editingTodoID = nil }
                        }
                    }
            } else {
                Button {
                    Task { await workspace.openTodo(item) }
                } label: {
                    VStack(alignment: .leading, spacing: 1) {
                        Text(verbatim: item.text)
                            .lineLimit(1)
                            .strikethrough(item.done)
                            .foregroundStyle(item.done ? .secondary : .primary)
                        Text(verbatim: "\(item.file):\(item.line)")
                            .font(.caption2)
                            .foregroundStyle(.secondary)
                    }
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
            }
        }
        .contextMenu {
            Button("todos.rename") {
                editingTodoText = item.text
                editingTodoID = item.id
            }
            Button("todos.delete", role: .destructive) {
                workspace.removeTodo(item)
            }
        }
    }

    // MARK: - Project search

    private var searchOptions: SearchOptions {
        SearchOptions(
            query: searchQuery, caseSensitive: searchCaseSensitive, wholeWord: searchWholeWord, regex: searchRegex,
            include: searchInclude, exclude: searchExclude
        )
    }

    private var searchPane: some View {
        VStack(alignment: .leading, spacing: 6) {
            TextField("search.project.placeholder", text: $searchQuery)
                .textFieldStyle(.roundedBorder)
                .focused($searchFocused)
                .accessibilityIdentifier("pitex.sidebar.search.query")
            TextField("editor.replace", text: $searchReplacement)
                .textFieldStyle(.roundedBorder)
            HStack(spacing: 6) {
                TextField("search.project.include", text: $searchInclude)
                    .accessibilityIdentifier("pitex.sidebar.search.include")
                TextField("search.project.exclude", text: $searchExclude)
                    .accessibilityIdentifier("pitex.sidebar.search.exclude")
            }
            .textFieldStyle(.roundedBorder)
            .help("search.project.files_hint")
            HStack(spacing: 2) {
                searchToggle("Aa", "search.case_sensitive", isOn: $searchCaseSensitive)
                searchToggle("ab", "search.whole_word", isOn: $searchWholeWord)
                searchToggle(".*", "search.regex", isOn: $searchRegex)
                Spacer()
                Button("search.project.replace_all") {
                    Task { await workspace.previewProjectReplace(searchOptions, with: searchReplacement) }
                }
                .disabled(searchQuery.isEmpty)
                .accessibilityIdentifier("pitex.sidebar.search.replaceAll")
            }
            .controlSize(.small)
            if !searchStatus.isEmpty {
                Text(verbatim: searchStatus)
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }
            if workspace.projectReplacePreview != nil {
                HStack {
                    Spacer()
                    Button("search.project.cancel") { workspace.cancelProjectReplace() }
                    Button("editor.replace") { Task { await workspace.confirmProjectReplace() } }
                        .buttonStyle(.borderedProminent)
                }
                .controlSize(.small)
            }
            List {
                ForEach(shownSearchResults, id: \.file.id) { file, shown in
                    // Only a file Replace All will write shows its replacement; the
                    // id makes List rebuild rows whose preview state changed.
                    let previewed = workspace.projectReplacePreview?.approved.contains(file.url) == true
                    Section {
                        ForEach(Array(shown.enumerated()), id: \.element) { index, match in
                            let preview = previewed ? file.replacements[index] : nil
                            searchRow(file, match, preview: preview)
                                .id(RowKey(match: match, preview: preview))
                        }
                    } header: {
                        Text(verbatim: searchHeader(file))
                            .lineLimit(1)
                            .truncationMode(.middle)
                    }
                }
            }
            .listStyle(.plain)
            .accessibilityIdentifier("pitex.sidebar.search")
        }
        .padding(.horizontal, 8)
        .padding(.top, 8)
        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .top)
        .task(id: searchOptions) {
            // Debounce typing; a newer query cancels this task.
            try? await Task.sleep(for: .milliseconds(200))
            guard !Task.isCancelled else { return }
            if workspace.projectSearchNote != nil { workspace.projectSearchNote = nil }
            await workspace.searchProject(searchOptions)
        }
        // The previewed replacement and options must be the ones applied.
        .onChange(of: searchReplacement) { workspace.cancelProjectReplace() }
        .onChange(of: searchOptions) { workspace.cancelProjectReplace() }
        .onChange(of: workspace.projectSearchFocusRequest) { searchFocused = true }
    }

    private func searchToggle(_ label: String, _ help: LocalizedStringKey, isOn: Binding<Bool>) -> some View {
        Toggle(isOn: isOn) { Text(verbatim: label) }
            .toggleStyle(.button)
            .help(Text(help))
            .accessibilityLabel(Text(help))
    }

    private var shownSearchResults: [(file: ProjectSearchFile, shown: ArraySlice<SearchMatch>)] {
        guard workspace.navigatorSection == .search else { return [] }
        var left = ProjectSearchFile.rowCap
        var shown: [(file: ProjectSearchFile, shown: ArraySlice<SearchMatch>)] = []
        for file in workspace.projectSearchResults where left > 0 {
            shown.append((file, file.matches.prefix(left)))
            left -= min(left, file.matches.count)
        }
        return shown
    }

    private var searchStatus: String {
        var lines = workspace.projectSearchNote.map { [$0] } ?? []
        if workspace.projectSearchInvalid {
            lines.append(String(localized: "search.project.invalid"))
        } else if workspace.projectSearchOptions != nil {
            let files = workspace.projectSearchResults.count
            let matches = workspace.projectSearchResults.reduce(0) { $0 + $1.matches.count }
            if files == 0 {
                lines.append(String(localized: "search.project.none"))
            } else if let preview = workspace.projectReplacePreview {
                // A preview counts only what Replace All will write.
                let approved = workspace.projectSearchResults.filter { preview.approved.contains($0.url) }
                lines.append(String(format: String(localized: "search.project.preview"),
                                    approved.reduce(0) { $0 + $1.matches.count }, approved.count))
                if !preview.skipped.isEmpty {
                    lines.append(String(format: String(localized: "search.project.skipped"), preview.skipped.count))
                }
                if !preview.outside.isEmpty {
                    lines.append(String(format: String(localized: "search.project.outside"), preview.outside.count))
                }
            } else {
                lines.append(String(format: String(localized: "search.project.results"), matches, files))
            }
            if matches > ProjectSearchFile.rowCap {
                lines.append(String(format: String(localized: "search.project.truncated"), ProjectSearchFile.rowCap))
            }
        }
        return lines.joined(separator: "\n")
    }

    private func searchHeader(_ file: ProjectSearchFile) -> String {
        let root = workspace.projectURL.map { $0.standardizedFileURL.path + "/" } ?? ""
        let path = file.url.standardizedFileURL.path
        var title = "\(path.hasPrefix(root) ? String(path.dropFirst(root.count)) : path) (\(file.matches.count))"
        if workspace.projectReplacePreview?.skipped.contains(file.url) == true {
            title += " — " + String(localized: "search.project.unsaved")
        } else if workspace.projectReplacePreview?.outside.contains(file.url) == true {
            title += " — " + String(localized: "search.project.outside_file")
        }
        return title
    }

    /// In preview a hit shows its line struck through, then the line after
    /// the replacement.
    private struct RowKey: Hashable {
        let match: SearchMatch
        let preview: ReplacementPreview?
    }

    private func searchRow(_ file: ProjectSearchFile, _ match: SearchMatch, preview: ReplacementPreview?) -> some View {
        Button {
            Task { await workspace.openSearchMatch(file.url, match) }
        } label: {
            VStack(alignment: .leading, spacing: 1) {
                Text(verbatim: "\(match.line): \(preview?.before ?? match.preview.trimmingCharacters(in: .whitespaces))")
                    .lineLimit(1)
                    .strikethrough(preview != nil)
                    .foregroundStyle(preview != nil ? .secondary : .primary)
                if let preview {
                    Text(verbatim: "\(match.line): \(preview.after)")
                        .lineLimit(1)
                }
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
    }

    // MARK: - Project section

    private func fileSection(isWorkspace: Bool) -> some View {
        VStack(alignment: .leading, spacing: 0) {
            HStack {
                Text(isWorkspace ? "sidebar.workspace" : "sidebar.project")
                    .font(.caption.weight(.semibold))
                    .foregroundStyle(.secondary)
                Spacer()
                if isWorkspace {
                    Button {
                        workspace.promptAndCreateWorkspaceFile(inDirectory: "")
                    } label: {
                        Image(systemName: "doc.badge.plus")
                    }
                    .buttonStyle(.borderless)
                    .disabled(!workspace.hasProject)
                    .help(String(localized: "workspace.new_file"))
                    .accessibilityIdentifier("pitex.sidebar.workspace.newFile")
                    Button {
                        workspace.promptAndCreateWorkspaceFolder(inDirectory: "")
                    } label: {
                        Image(systemName: "folder.badge.plus")
                    }
                    .buttonStyle(.borderless)
                    .disabled(!workspace.hasProject)
                    .help(String(localized: "workspace.new_folder"))
                    .accessibilityIdentifier("pitex.sidebar.workspace.newFolder")
                }
                Button {
                    workspace.togglePinnedBuildTarget()
                } label: {
                    Image(systemName: workspace.pinnedBuildTarget != nil ? "pin.fill" : "pin")
                }
                .buttonStyle(.borderless)
                .disabled(workspace.activeDocumentURL?.pathExtension.lowercased() != "tex")
                .help(String(localized: "sidebar.pin_help"))
            }
            .padding(.horizontal, 10)
            .padding(.top, 8)
            .padding(.bottom, 4)

            if isWorkspace, workspace.projectScanLimited {
                Text("sidebar.scan_limited")
                    .font(.caption2)
                    .foregroundStyle(.secondary)
                    .fixedSize(horizontal: false, vertical: true)
                    .padding(.horizontal, 10)
                    .padding(.bottom, 4)
            }

            if isWorkspace, let notice = workspace.workspaceOperationNotice {
                HStack(alignment: .top, spacing: 6) {
                    Image(systemName: "exclamationmark.triangle")
                        .foregroundStyle(.orange)
                        .imageScale(.small)
                    Text(verbatim: notice)
                        .font(.caption2)
                        .foregroundStyle(.secondary)
                        .fixedSize(horizontal: false, vertical: true)
                    Spacer(minLength: 4)
                    Button {
                        workspace.workspaceOperationNotice = nil
                    } label: {
                        Image(systemName: "xmark")
                            .imageScale(.small)
                    }
                    .buttonStyle(.borderless)
                }
                .padding(.horizontal, 10)
                .padding(.vertical, 4)
                .background(.orange.opacity(0.10))
                .accessibilityIdentifier("pitex.sidebar.workspace.notice")
            }

            if isWorkspace {
                WorkspaceOutlineView(workspace: workspace)
                    .frame(minHeight: 60, maxHeight: .infinity)
            } else {
                // ScrollView+VStack instead of List: NSTableView marks clicked
                // rows selected (accent wash) even without a selection binding —
                // Project follows the active document's dependencies.
                ScrollView {
                    LazyVStack(alignment: .leading, spacing: 1) {
                        ProjectTreeRows(nodes: workspace.documentProject.tree) { fileRow($0) }
                    }
                    .padding(.horizontal, 4)
                }
                .frame(minHeight: 60, maxHeight: .infinity)
            }

            if !isWorkspace, !workspace.documentProject.outputs.isEmpty {
                Rectangle()
                    .stroke(style: StrokeStyle(lineWidth: 1, dash: [2, 3]))
                    .foregroundStyle(.secondary)
                    .frame(height: 1)
                    .padding(.horizontal, 10)
                    .padding(.vertical, 3)
                ForEach(workspace.documentProject.outputs) { fileRow($0) }
                    .padding(.horizontal, 4)
                    .padding(.bottom, 4)
            }

            if let path = workspace.projectURL?.path {
                Text(verbatim: path)
                    .font(.caption2)
                    .foregroundStyle(.tertiary)
                    .lineLimit(1)
                    .truncationMode(.head)
                    .padding(.horizontal, 10)
                    .padding(.bottom, 8)
            }
        }
    }


    private func fileRow(_ node: ProjectFileNode) -> some View {
        let url = workspace.projectURL?.appendingPathComponent(node.path)
            ?? URL(fileURLWithPath: node.path)
        let isSource = WorkspaceModel.isSourceFile(url)
        return Button {
            if isSource {
                Task { await workspace.activateDocument(url) }
            } else {
                // Figures open in the system viewer, never the text editor.
                _ = NSWorkspace.shared.open(url)
            }
        } label: {
            HStack(spacing: 7) {
                Image(systemName: isSource
                    ? (url.pathExtension.lowercased() == "bib" ? "book" : "doc.text")
                    : (url.pathExtension.lowercased() == "pdf" ? "doc.richtext" : "photo"))
                Text(verbatim: node.name)
                    .lineLimit(1)
                    .truncationMode(.middle)
                Spacer()
                if isSource, url == workspace.pinnedBuildTarget {
                    Image(systemName: "pin.fill")
                        .foregroundStyle(.orange)
                        .imageScale(.small)
                } else if isSource, url == workspace.automaticBuildTarget {
                    Image(systemName: "hammer")
                        .foregroundStyle(.secondary)
                        .imageScale(.small)
                }
            }
            .padding(.horizontal, 8)
            .padding(.vertical, 3)
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(
                url == workspace.activeDocumentURL
                    ? Color.primary.opacity(0.10)
                    : Color.clear,
                in: RoundedRectangle(cornerRadius: 4)
            )
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .help(node.path)
        .accessibilityIdentifier("pitex.project.file.\(node.path)")
    }

}

/// Directories disclose; Project dependency rows stay visible beneath their parent.
private struct ProjectTreeRows<FileRow: View>: View {
    let nodes: [ProjectFileNode]
    let fileRow: (ProjectFileNode) -> FileRow

    var body: some View {
        VStack(alignment: .leading, spacing: 1) {
            ForEach(nodes) { node in
                if node.isDirectory {
                    ProjectFolderRow(node: node, fileRow: fileRow)
                } else {
                    fileRow(node)
                    if let children = node.children {
                        ProjectTreeRows(nodes: children, fileRow: fileRow)
                            .padding(.leading, 24)
                    }
                }
            }
        }
    }
}

/// A directory row. The whole label (icon, name, blank space) toggles, not
/// just DisclosureGroup's chevron.
private struct ProjectFolderRow<FileRow: View>: View {
    let node: ProjectFileNode
    let fileRow: (ProjectFileNode) -> FileRow
    @State private var isExpanded = false

    var body: some View {
        DisclosureGroup(isExpanded: $isExpanded) {
            ProjectTreeRows(nodes: node.children ?? [], fileRow: fileRow)
                .padding(.leading, 24)
        } label: {
            HStack(spacing: 7) {
                Image(systemName: "folder")
                Text(verbatim: node.name)
                    .lineLimit(1)
                Spacer()
            }
            .padding(.vertical, 3)
            .contentShape(Rectangle())
            .onTapGesture { withAnimation { isExpanded.toggle() } }
            .accessibilityIdentifier("pitex.project.dir.\(node.path)")
        }
    }
}

/// "Add Reference from DOI, arXiv or ISBN…": one identifier field. Invalid
/// input is flagged inline and sends no request.
struct AddReferenceSheet: View {
    @ObservedObject var workspace: WorkspaceModel
    @Environment(\.dismiss) private var dismiss
    @State private var input = ""
    @State private var invalid = false

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            Text("bibimport.title")
                .font(.headline)
            TextField("bibimport.placeholder", text: $input)
                .textFieldStyle(.roundedBorder)
                .frame(width: 340)
                .onSubmit(add)
                .onChange(of: input) { invalid = false }
                .accessibilityIdentifier("pitex.bibimport.field")
            if invalid {
                Text("bibimport.invalid")
                    .font(.caption)
                    .foregroundStyle(.red)
                    .fixedSize(horizontal: false, vertical: true)
                    .accessibilityIdentifier("pitex.bibimport.invalid")
            }
            HStack {
                Spacer()
                Button("workspace.prompt_cancel") { dismiss() }
                    .keyboardShortcut(.cancelAction)
                Button("bibimport.add", action: add)
                    .keyboardShortcut(.defaultAction)
                    .accessibilityIdentifier("pitex.bibimport.add")
            }
        }
        .padding(20)
        .frame(width: 380)
    }

    private func add() {
        guard let id = ReferenceIdentifier.parse(input) else {
            invalid = true
            return
        }
        dismiss()
        workspace.importReference(id)
    }
}
