import BuildCore
import MacPlatform
import SwiftUI

extension ConsoleSection {
    var titleKey: LocalizedStringKey {
        switch self {
        case .assistant: "assistant.title"
        case .git: "git.integration"
        case .terminal: "console.terminal"
        case .issues: "build.issues"
        case .log: "build.log"
        }
    }
}

/// Severity filter for the Issues tab: All (n) | Errors (n) | Warnings (n)
/// | Bad Boxes (n). Overfull/Underfull boxes have their own chip so a long
/// paper's dozens of them do not bury the warnings about mistakes.
private enum IssueFilter: String, CaseIterable {
    case all
    case errors
    case warnings
    case badBoxes

    var titleKey: LocalizedStringKey {
        switch self {
        case .all: "issues.filter.all"
        case .errors: "issues.filter.errors"
        case .warnings: "issues.filter.warnings"
        case .badBoxes: "issues.filter.bad_boxes"
        }
    }

    func matches(_ issue: BuildIssueRecord) -> Bool {
        switch self {
        case .all: true
        case .errors: issue.severity == .error
        case .warnings: issue.severity == .warning && !issue.isBadBox
        case .badBoxes: issue.isBadBox
        }
    }

    func count(in issues: [BuildIssueRecord]) -> Int {
        issues.filter { matches($0) }.count
    }
}

/// Bottom console under the editor: a Terminal | Issues | Log segmented
/// picker and the selected section's content. The terminal is a real
/// SwiftTerm shell rooted at the project directory — there are no separate
/// command-entry rows, matching the reference editor's console.
struct BottomConsoleView: View {
    @ObservedObject var workspace: WorkspaceModel
    // Observed so terminal font/color changes re-render the pane; the
    // representable's updateNSView applies them to the live terminal.
    @ObservedObject private var appearance = AppearanceSettings.shared
    @State private var issueFilter: IssueFilter = .all
    @State private var logFilter = ""
    @State private var filteredLog = FilteredLogMemo()

    var body: some View {
        VStack(spacing: 0) {
            HStack(spacing: 10) {
                // The tabs keep their width; the chips scroll when the console is narrow.
                consoleTabs.fixedSize()

                if workspace.consoleSection == .issues {
                    ScrollView(.horizontal, showsIndicators: false) { issueFilterChips }
                }
                Spacer()
            }
            .padding(.vertical, 6)
            .padding(.horizontal, 10)
            // The console height is user-adjustable: when the
            // pane below wants more room than the console has, the VStack
            // compresses this row — fixedSize keeps the tabs at intrinsic
            // height and lets the pane scroll instead.
            .fixedSize(horizontal: false, vertical: true)

            Divider()

            switch workspace.consoleSection {
            case .assistant:
                assistantPane
            case .git:
                gitPane
            case .terminal:
                terminalPane
            case .issues:
                issuesPane
            case .log:
                logPane
            }
        }
        // Every size fixed: this VSplitView pane's hosting view must not take its size
        // from the chat, which changes with every streamed token (constraint-loop crash).
        .frame(minWidth: 0, idealWidth: 0, maxWidth: .infinity,
               minHeight: 300, idealHeight: 360, maxHeight: .infinity)
        .accessibilityIdentifier("pitex.console")
    }

    // MARK: - Assistant

    @ViewBuilder
    private var assistantPane: some View {
        if let coordinator = workspace.agent {
            AgentPanel(coordinator: coordinator, settings: workspace.settings)
        } else {
            ContentUnavailableView("assistant.title", systemImage: "bubble.left.and.text.bubble.right")
                .accessibilityIdentifier("pitex.assistant.empty")
        }
    }

    /// The tab strip. A segmented `Picker` reports a different intrinsic
    /// width per selected segment on macOS 26+ and escapes its frame —
    /// fixed-geometry capsule segments render identically for every tab.
    private var consoleTabs: some View {
        let sections = ConsoleSection.allCases
        return HStack(spacing: 0) {
            ForEach(Array(sections.enumerated()), id: \.element) { index, item in
                consoleTab(item)
                if index < sections.count - 1,
                   workspace.consoleSection != item,
                   workspace.consoleSection != sections[index + 1] {
                    Rectangle()
                        .fill(Color.secondary.opacity(0.35))
                        .frame(width: 1, height: 12)
                }
            }
        }
        .padding(2)
        .background(
            RoundedRectangle(cornerRadius: 8, style: .continuous)
                .fill(Color.secondary.opacity(0.16))
        )
        .accessibilityIdentifier("pitex.console.section")
    }

    private func consoleTab(_ item: ConsoleSection) -> some View {
        let selected = workspace.consoleSection == item
        return Button {
            workspace.consoleSection = item
        } label: {
            Text(item.titleKey)
                .padding(.horizontal, 11)
                .padding(.vertical, 4)
                .foregroundStyle(selected ? Color.white : Color.primary)
                .background(
                    RoundedRectangle(cornerRadius: 6, style: .continuous)
                        .fill(selected ? Color.accentColor : Color.clear)
                )
                .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityIdentifier("pitex.console.section.\(item.rawValue)")
    }

    /// All / Errors / Warnings / Bad Boxes capsule chips with live counts — only visible
    /// while the Issues tab is selected, as in the reference console.
    private var issueFilterChips: some View {
        HStack(spacing: 6) {
            ForEach(IssueFilter.allCases, id: \.self) { filter in
                let count = filter.count(in: workspace.allIssues)
                Button {
                    issueFilter = filter
                } label: {
                    (Text(filter.titleKey) + Text(" (\(count))"))
                        .font(.caption)
                        .lineLimit(1)
                        .padding(.horizontal, 9)
                        .padding(.vertical, 3)
                }
                .buttonStyle(.plain)
                .foregroundStyle(issueFilter == filter ? Color.white : Color.primary)
                .background(
                    Capsule().fill(issueFilter == filter
                        ? Color.accentColor
                        : Color.secondary.opacity(0.18))
                )
                .accessibilityIdentifier("pitex.issues.filter.\(filter.rawValue)")
            }
        }
    }

    // MARK: - Git Integration

    private var gitPane: some View {
        GitIntegrationView(workspace: workspace)
    }

    // MARK: - Terminal

    private var terminalPane: some View {
        TerminalShellView(
            workingDirectory: workspace.projectURL,
            session: workspace.terminalSession,
            font: AppearanceSettings.shared.terminalFont,
            foregroundColor: AppearanceSettings.shared.color(for: .bodyText),
            backgroundColor: AppearanceSettings.shared.color(for: .editorBackground)
        )
        .accessibilityIdentifier("pitex.console.terminal")
    }

    // MARK: - Issues

    private var issuesPane: some View {
        let filtered = workspace.allIssues.filter { issueFilter.matches($0) }
        return Group {
            if filtered.isEmpty {
                ContentUnavailableView(
                    "console.no_issues",
                    systemImage: "checkmark.circle",
                    description: Text("console.no_issues_detail")
                )
            } else {
                List(filtered, id: \.self) { issue in
                    Button {
                        Task { await workspace.open(issue) }
                    } label: {
                        HStack(spacing: 6) {
                            Image(systemName: issue.severity == .error ? "xmark.octagon" : "exclamationmark.triangle")
                                .foregroundStyle(issue.severity == .error ? .red : .orange)
                            VStack(alignment: .leading, spacing: 1) {
                                Text(verbatim: issue.message)
                                    .lineLimit(2)
                                if let file = issue.file {
                                    Text(verbatim: "\(file)\(issue.line.map { ":\($0)" } ?? "")")
                                        .font(.caption2)
                                        .foregroundStyle(.secondary)
                                }
                            }
                        }
                        .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                }
                .listStyle(.plain)
            }
        }
        .accessibilityIdentifier("pitex.build.issues")
    }

    // MARK: - Log

    private var logPane: some View {
        VStack(alignment: .leading, spacing: 6) {
            HStack {
                ProgressView()
                    .controlSize(.small)
                    .opacity(workspace.isBuilding ? 1 : 0)
                Button("build.cancel") { Task { await workspace.cancelBuild() } }
                    .disabled(!workspace.isBuilding)
                    .controlSize(.small)
                    .accessibilityIdentifier("pitex.build.cancel")
                Spacer()
                TextField("build.log_filter", text: $logFilter)
                    .textFieldStyle(.roundedBorder)
                    .controlSize(.small)
                    .frame(maxWidth: 220)
                    .accessibilityIdentifier("pitex.buildLog.filter")
            }
            .accessibilityIdentifier("pitex.buildStatus")
            Group {
                switch workspace.buildState {
                case let .unavailable(reason):
                    VStack(alignment: .leading, spacing: 6) {
                        Text("build.log_empty")
                            .foregroundStyle(.secondary)
                        Text(verbatim: reason)
                            .font(.caption)
                            .foregroundStyle(.secondary)
                    }
                case .building:
                    if workspace.buildLogText.isEmpty {
                        Text("build.running")
                    } else {
                        logText(workspace.buildLogText)
                    }
                case let .succeeded(_, log):
                    logText(log.isEmpty ? workspace.buildLogText : log)
                case let .failed(log):
                    logText(workspace.buildLogText.isEmpty ? log : workspace.buildLogText)
                }
            }
        }
        .padding(.horizontal, 10)
        .padding(.bottom, 8)
        .accessibilityIdentifier("pitex.buildLog")
    }

    private func logText(_ log: String) -> some View {
        BuildLogTextView(log: filteredLog.lines(of: log, matching: logFilter))
    }
}

/// The last filtered log: a body pass for any other workspace change reuses
/// it instead of splitting a log of up to 4 MiB again.
private final class FilteredLogMemo {
    private var key: (log: String, query: String)?
    private var result = ""

    func lines(of log: String, matching query: String) -> String {
        if let key, key.log == log, key.query == query { return result }
        result = BuildLogParser.lines(of: log, matching: query)
        key = (log, query)
        return result
    }
}

/// The build log in an `NSTextView`. A SwiftUI `Text` laid the whole log out
/// again on every 100 ms flush, which held the main thread for seconds once
/// the log passed a megabyte; here a flush lays out only the chunk it adds.
private struct BuildLogTextView: NSViewRepresentable {
    let log: String

    final class Coordinator {
        /// What the text view holds.
        var shown = ""
    }

    func makeCoordinator() -> Coordinator { Coordinator() }

    func makeNSView(context: Context) -> NSScrollView {
        let scrollView = NSTextView.scrollableTextView()
        scrollView.drawsBackground = false
        guard let textView = scrollView.documentView as? NSTextView else { return scrollView }
        textView.isEditable = false
        textView.isSelectable = true
        textView.drawsBackground = false
        textView.textContainerInset = .zero
        textView.textContainer?.lineFragmentPadding = 0
        textView.font = .monospacedSystemFont(
            ofSize: NSFont.preferredFont(forTextStyle: .caption1).pointSize, weight: .regular
        )
        textView.textColor = .labelColor
        // TextKit 1 lays out only the lines that scroll into view.
        textView.layoutManager?.allowsNonContiguousLayout = true
        return scrollView
    }

    func updateNSView(_ scrollView: NSScrollView, context: Context) {
        // SwiftUI calls this for any change of the workspace; the same string compares at once.
        guard log != context.coordinator.shown,
              let textView = scrollView.documentView as? NSTextView, let storage = textView.textStorage
        else { return }
        if let chunk = BuildLogCap.appended(to: context.coordinator.shown, in: log) {
            storage.append(NSAttributedString(string: chunk, attributes: [
                .font: textView.font ?? .monospacedSystemFont(ofSize: 10, weight: .regular),
                .foregroundColor: NSColor.labelColor,
            ]))
        } else {
            textView.string = log
        }
        context.coordinator.shown = log
    }
}
