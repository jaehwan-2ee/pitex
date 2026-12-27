import CoreImage
import PDFKit
import SettingsFeature
import SwiftUI
import SyncTeXCore
import TexDomain
import WebKit

/// Right-hand inspector column: the PDF preview only. The assistant moved
/// into the bottom console so both can stay visible at once.
struct Preview: View {
    @ObservedObject var workspace: WorkspaceModel
    @ObservedObject private var settings: SettingsStore
    /// Observed so a light/dark flip re-renders the Markdown preview when
    /// its theme is "Match app".
    @ObservedObject private var appearance = AppearanceSettings.shared
    /// The Markdown toolbar's Download reaches the live web view through it.
    @State private var markdownExport = MarkdownPDFExport()
    /// The PDF toolbar's Back/Forward retrace jumps made through links.
    @StateObject private var linkHistory = PDFLinkHistory()
    /// Page, zoom and fit state of the PDF view, for the bar under it.
    @StateObject private var viewControls = PDFViewControls()
    /// The page-number field's text while the user edits it.
    @State private var pageText = ""
    @FocusState private var pageFieldFocused: Bool
    @FocusState private var findFieldFocused: Bool
    @State private var findVisible = false
    @State private var findQuery = ""
    @State private var sidebarVisible = false
    @State private var sidebarShowsThumbnails = false
    /// True inside the popped-out window — the toolbar's third button then
    /// offers Reattach instead of Detach.
    private let detached: Bool

    init(workspace: WorkspaceModel, detached: Bool = false) {
        self.workspace = workspace
        self.detached = detached
        _settings = ObservedObject(wrappedValue: workspace.settings)
    }

    var body: some View {
        preview
            .frame(minWidth: 260, maxHeight: .infinity, alignment: .top)
            .accessibilityIdentifier("pitex.inspector")
    }

    /// `.md` / `.markdown` documents swap the PDF column for the live
    /// Markdown rendering; everything else keeps the SyncTeX/PDF stack.
    private var activeIsMarkdown: Bool {
        workspace.activeDocumentIsMarkdown
    }

    // MARK: - Preview

    @ViewBuilder
    private var preview: some View {
        if activeIsMarkdown, let url = workspace.activeDocumentURL {
            VStack(spacing: 0) {
                // Same toolbar as the PDF preview: document name + Download.
                HStack(spacing: 8) {
                    Text(verbatim: url.lastPathComponent)
                        .font(.caption.weight(.semibold))
                        .foregroundStyle(.secondary)
                    Spacer()
                    Button {
                        markdownExport.save(suggestedName: url.deletingPathExtension().lastPathComponent + ".pdf")
                    } label: {
                        Image(systemName: "arrow.down.circle")
                    }
                    .buttonStyle(.borderless)
                    .help(String(localized: "preview.download"))
                    .accessibilityIdentifier("pitex.preview.markdown.download")
                }
                .padding(.horizontal, 10)
                .padding(.vertical, 6)
                Divider()
                LiveTextObserver(live: workspace.liveText) { text in MarkdownPreviewView(
                    documentURL: url,
                    text: text,
                    fontSize: settings.markdownFontSize,
                    dark: MarkdownLinkPolicy.previewIsDark(
                        theme: settings.markdownTheme,
                        appIsDark: appearance.effectiveDark
                    ),
                    livePreview: settings.markdownLivePreview,
                    syncScroll: settings.markdownSyncScroll,
                    documentClean: workspace.documentSaveState == .clean,
                    sync: workspace.markdownScrollSync,
                    exporter: markdownExport,
                    onBlockedLink: {
                        workspace.agent?.statusMessage = String(localized: "preview.markdown.blocked_link")
                    }
                ) }
                // A new documentURL rebuilds the web view; text/settings edits
                // flow through updateNSView.
                .id(url)
                .frame(maxHeight: .infinity)
                .accessibilityIdentifier("pitex.preview.markdown")
            }
        } else {
            pdfPreview
        }
    }

    @ViewBuilder
    private var pdfPreview: some View {
        VStack(spacing: 0) {
            syncTeXStatus
            Divider()
            // The retained PDF — last output a build actually published —
            // keeps rendering through building/failed/cancelled states;
            // the view only unmounts when no output exists at all.
            if let retained = workspace.retainedPDF {
                HStack(spacing: 8) {
                    Text(verbatim: pdfDisplayName)
                        .font(.caption.weight(.semibold))
                        .foregroundStyle(.secondary)
                    outputKindBadge(retained)
                    Spacer()
                    Button {
                        linkHistory.goBack()
                    } label: {
                        Label("preview.back", systemImage: "chevron.backward")
                            .labelStyle(.iconOnly)
                            .dimmedWhenDisabled()
                    }
                    .buttonStyle(.borderless)
                    .disabled(!linkHistory.canGoBack)
                    .help(String(localized: "preview.back"))
                    .accessibilityIdentifier("pitex.pdf.back")
                    Button {
                        linkHistory.goForward()
                    } label: {
                        Label("preview.forward", systemImage: "chevron.forward")
                            .labelStyle(.iconOnly)
                            .dimmedWhenDisabled()
                    }
                    .buttonStyle(.borderless)
                    .disabled(!linkHistory.canGoForward)
                    .help(String(localized: "preview.forward"))
                    .accessibilityIdentifier("pitex.pdf.forward")
                    Button {
                        openPDFExternally()
                    } label: {
                        Image(systemName: "arrow.up.forward.app")
                            .dimmedWhenDisabled()
                    }
                    .buttonStyle(.borderless)
                    .disabled(!retained.isEmbeddedPreview && pdfFileURL == nil)
                    .help(String(localized: "preview.open_external"))
                    .accessibilityIdentifier("pitex.pdf.openExternal")
                    Button {
                        downloadPDF(retained.data)
                    } label: {
                        Image(systemName: "arrow.down.circle")
                    }
                    .buttonStyle(.borderless)
                    .help(String(localized: "preview.download"))
                    .accessibilityIdentifier("pitex.pdf.download")
                    Button {
                        detached ? workspace.attachPreview() : workspace.detachPreview()
                    } label: {
                        Image(systemName: detached ? "pip.exit" : "pip.enter")
                    }
                    .buttonStyle(.borderless)
                    .help(String(localized: detached ? "preview.attach" : "preview.detach"))
                    .accessibilityIdentifier(detached ? "pitex.pdf.attach" : "pitex.pdf.detach")
                }
                .padding(.horizontal, 10)
                .padding(.vertical, 6)
                Divider()
                // The last-good PDF stays up but the failure is still
                // visible — details live in Build Log/Issues.
                buildFailureLine
                HStack(spacing: 0) {
                    if sidebarVisible {
                        pdfSidebar
                            .frame(width: 170)
                        Divider()
                    }
                    PDFDocumentView(
                        data: retained.data,
                        // Identity is the workspace + resolved source, NOT the
                        // artifact path: a manual main.pdf and a live
                        // .pitex-live/main/main.pdf of the same source must keep
                        // the viewport across the first auto build.
                        target: "\(workspace.projectGeneration.uuidString)/\(retained.sourceTarget)",
                        workspace: workspace,
                        highlightSync: settings.forwardSyncHighlight,
                        linkHistory: linkHistory,
                        controls: viewControls,
                        displayMode: Self.displayMode(for: settings.settings.pdf.pageLayout),
                        inverted: settings.invertPDF,
                        onInverseSync: { page, point in
                            Task { await workspace.syncInverse(page: page, point: point) }
                        }
                    )
                    .frame(maxHeight: .infinity)
                    .accessibilityIdentifier("pitex.pdf")
                    // The embedded status overlays the PDF instead of sitting in
                    // the column above it: a row that is inserted and removed on
                    // every typing cycle moved the PDF view by its own height.
                    .overlay(alignment: .top) { embeddedStatusOverlay }
                }
                if findVisible {
                    Divider()
                    pdfFindBar
                }
                Divider()
                pdfNavigationBar
            } else {
                embeddedStatusLine
                buildFailureLine
                ContentUnavailableView(
                    "preview.no_pdf",
                    systemImage: "doc.richtext",
                    description: Text("preview.no_pdf_detail")
                )
                .frame(maxHeight: .infinity)
                .accessibilityIdentifier("pitex.preview.empty")
                // A PDF over the preview cap is left on disk unread.
                if case .unavailable = workspace.buildState, let root = workspace.projectURL,
                   let name = workspace.latestBuiltPDFName,
                   FileManager.default.fileExists(atPath: root.appendingPathComponent(name).path) {
                    Button("preview.open_external") {
                        NSWorkspace.shared.open(root.appendingPathComponent(name))
                    }
                    .padding(.bottom, 12)
                    .accessibilityIdentifier("pitex.preview.openLargePDF")
                }
            }
        }
        .frame(maxHeight: .infinity)
        .accessibilityIdentifier("pitex.preview")
    }

    /// `PDFPreferences.pageLayout` in PDFKit terms. Here, not in the PDF view:
    /// the SyncTeX check compiles that view without SettingsFeature.
    private static func displayMode(for layout: PDFPageLayout) -> PDFDisplayMode {
        switch layout {
        case .singlePage: .singlePage
        case .continuous: .singlePageContinuous
        case .twoUp: .twoUpContinuous
        }
    }

    /// Page number, zoom level, Fit Width and Dark PDF. Below the PDF, so the
    /// toolbar above it keeps its layout.
    private var pdfNavigationBar: some View {
        HStack(spacing: 8) {
            Toggle(isOn: $sidebarVisible) {
                Image(systemName: "sidebar.left")
            }
            .toggleStyle(.button)
            .buttonStyle(.borderless)
            .help(String(localized: "preview.sidebar"))
            .accessibilityIdentifier("pitex.pdf.sidebar")
            TextField(String(localized: "preview.page_number"), text: $pageText)
                .textFieldStyle(.roundedBorder)
                .multilineTextAlignment(.trailing)
                .frame(width: 44)
                .focused($pageFieldFocused)
                .onSubmit {
                    if let number = Int(pageText.trimmingCharacters(in: .whitespaces)) {
                        viewControls.goToPage(number: number)
                    }
                    pageText = "\(viewControls.pageIndex + 1)"
                }
                .help(String(localized: "preview.page_number"))
                .accessibilityIdentifier("pitex.pdf.pageNumber")
            Text(verbatim: "/ \(viewControls.pageCount)")
                .font(.caption)
                .foregroundStyle(.secondary)
            Spacer()
            Button {
                viewControls.zoom(by: 1 / 1.15)
            } label: {
                Image(systemName: "minus.magnifyingglass")
            }
            .buttonStyle(.borderless)
            .help(String(localized: "preview.zoom_out"))
            .accessibilityIdentifier("pitex.pdf.zoomOut")
            Text(verbatim: "\(Int((viewControls.scale * 100).rounded()))%")
                .font(.caption.monospacedDigit())
                .frame(minWidth: 40)
                .accessibilityIdentifier("pitex.pdf.zoomLevel")
            Button {
                viewControls.zoom(by: 1.15)
            } label: {
                Image(systemName: "plus.magnifyingglass")
            }
            .buttonStyle(.borderless)
            .help(String(localized: "preview.zoom_in"))
            .accessibilityIdentifier("pitex.pdf.zoomIn")
            Button {
                viewControls.zoomToFit()
            } label: {
                Image(systemName: "arrow.left.and.right.square")
                    .dimmedWhenDisabled()
            }
            .buttonStyle(.borderless)
            .disabled(viewControls.autoScales)
            .help(String(localized: "preview.fit_width"))
            .accessibilityIdentifier("pitex.pdf.zoomFit")
            Button {
                viewControls.zoomToFitPage()
            } label: {
                Image(systemName: "arrow.up.and.down.square")
                    .dimmedWhenDisabled()
            }
            .buttonStyle(.borderless)
            .disabled(viewControls.fitsPage)
            .help(String(localized: "preview.fit_page"))
            .accessibilityIdentifier("pitex.pdf.zoomFitPage")
            Toggle(isOn: $settings.invertPDF) {
                Image(systemName: settings.invertPDF ? "moon.fill" : "moon")
            }
            .toggleStyle(.button)
            .buttonStyle(.borderless)
            .help(String(localized: "preview.invert"))
            .accessibilityIdentifier("pitex.pdf.invert")
            Toggle(isOn: $findVisible) {
                Image(systemName: "magnifyingglass")
            }
            .toggleStyle(.button)
            .buttonStyle(.borderless)
            .help(String(localized: "preview.find"))
            .accessibilityIdentifier("pitex.pdf.find")
            .onChange(of: findVisible) { _, visible in
                // Opening the bar puts the caret in its field, as on Linux.
                if visible { DispatchQueue.main.async { findFieldFocused = true } }
                if !visible {
                    findQuery = ""
                    viewControls.find("")
                }
            }
        }
        .padding(.horizontal, 10)
        .padding(.vertical, 4)
        .onChange(of: viewControls.pageIndex, initial: true) { _, index in
            // Leave a number the user is typing alone.
            if !pageFieldFocused { pageText = "\(index + 1)" }
        }
    }

    /// Find in PDF: Return steps forward, Shift-Return back, Escape closes.
    private var pdfFindBar: some View {
        HStack(spacing: 8) {
            TextField(String(localized: "preview.find"), text: $findQuery)
                .textFieldStyle(.roundedBorder)
                .onSubmit { viewControls.findStep(forward: !NSEvent.modifierFlags.contains(.shift)) }
                .onChange(of: findQuery) { _, query in viewControls.find(query) }
                .onExitCommand { findVisible = false }
                .focused($findFieldFocused)
                .accessibilityIdentifier("pitex.pdf.findField")
            Text(verbatim: findStatus)
                .font(.caption.monospacedDigit())
                .foregroundStyle(.secondary)
                .accessibilityIdentifier("pitex.pdf.findCount")
            Button {
                viewControls.findStep(forward: false)
            } label: {
                Image(systemName: "chevron.up")
            }
            .buttonStyle(.borderless)
            .disabled(viewControls.findCount == 0)
            .help(String(localized: "preview.find_previous"))
            .accessibilityIdentifier("pitex.pdf.findPrevious")
            Button {
                viewControls.findStep(forward: true)
            } label: {
                Image(systemName: "chevron.down")
            }
            .buttonStyle(.borderless)
            .disabled(viewControls.findCount == 0)
            .help(String(localized: "preview.find_next"))
            .accessibilityIdentifier("pitex.pdf.findNext")
        }
        .padding(.horizontal, 10)
        .padding(.vertical, 4)
    }

    private var findStatus: String {
        if findQuery.trimmingCharacters(in: .whitespaces).isEmpty || viewControls.searching { return "" }
        guard viewControls.findCount > 0 else { return String(localized: "preview.find_none") }
        let total = viewControls.findTruncated ? "\(viewControls.findCount)+" : "\(viewControls.findCount)"
        guard let index = viewControls.findIndex else { return total }
        return "\(index + 1) / \(total)"
    }

    /// Outline and thumbnails beside the pages.
    private var pdfSidebar: some View {
        VStack(spacing: 0) {
            Picker("", selection: $sidebarShowsThumbnails) {
                Image(systemName: "list.bullet")
                    .help(String(localized: "preview.outline"))
                    .tag(false)
                Image(systemName: "square.grid.2x2")
                    .help(String(localized: "preview.thumbnails"))
                    .tag(true)
            }
            .pickerStyle(.segmented)
            .labelsHidden()
            .padding(6)
            Divider()
            if sidebarShowsThumbnails {
                PDFThumbnails(pdfView: viewControls.pdfView, inverted: settings.invertPDF)
                    .accessibilityIdentifier("pitex.pdf.thumbnails")
            } else if viewControls.outline.isEmpty {
                Text("preview.no_outline")
                    .font(.caption)
                    .foregroundStyle(.secondary)
                    .padding()
                    .frame(maxHeight: .infinity, alignment: .top)
            } else {
                List(viewControls.outline) { entry in
                    Button {
                        linkHistory.recordJump()
                        viewControls.go(to: entry)
                    } label: {
                        Text(verbatim: entry.title)
                            .lineLimit(1)
                            .truncationMode(.tail)
                            .padding(.leading, CGFloat(min(entry.depth, 8)) * 12)
                            .frame(maxWidth: .infinity, alignment: .leading)
                            .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                    .help(entry.title)
                }
                .listStyle(.sidebar)
                .accessibilityIdentifier("pitex.pdf.outline")
            }
        }
    }

    private var syncTeXStatus: some View {
        HStack(alignment: .firstTextBaseline, spacing: 8) {
            Image(systemName: syncTeXSymbol)
                .foregroundStyle(syncTeXColor)
            VStack(alignment: .leading, spacing: 2) {
                Text("preview.synctex")
                    .font(.caption.weight(.semibold))
                Text(verbatim: syncTeXMessage)
                    .font(.caption)
                    .foregroundStyle(.secondary)
                    // One line, always: a longer message that wrapped changed
                    // this row's height and so the PDF view's frame. The full
                    // text stays in the tooltip and is the explicit
                    // accessibility label, so truncation never hides it from
                    // VoiceOver.
                    .lineLimit(1)
                    .truncationMode(.tail)
                    .help(syncTeXMessage)
                    .accessibilityLabel(syncTeXMessage)
            }
            Spacer()
        }
        .padding(10)
        .accessibilityIdentifier("pitex.synctexStatus")
    }

    /// Editing preview vs final compiler output — a preview is never
    /// presented as the project compiler's PDF. Live compiler builds
    /// under `.pitex-live` carry neither label.
    @ViewBuilder
    private func outputKindBadge(_ retained: RetainedPDF) -> some View {
        if retained.isEmbeddedPreview || retained.isFinalOutput {
            let key: LocalizedStringKey = retained.isEmbeddedPreview ? "preview.embedded_label" : "preview.final_label"
            let tint = retained.isEmbeddedPreview ? Color.orange : Color.green
            Text(key)
                .font(.caption2.weight(.semibold))
                .foregroundStyle(tint)
                .padding(.horizontal, 5)
                .padding(.vertical, 1)
                .background(Capsule().strokeBorder(tint))
                .accessibilityIdentifier("pitex.preview.outputKind")
        }
    }

    @ViewBuilder
    private var buildFailureLine: some View {
        if case let .failed(reason) = workspace.buildState {
            Text(verbatim: reason)
                .font(.caption)
                .foregroundStyle(.red)
                .lineLimit(3)
                .help(reason)
                .frame(maxWidth: .infinity, alignment: .leading)
                .padding(.horizontal, 10)
                .padding(.vertical, 4)
                .accessibilityIdentifier("pitex.preview.buildError")
            Divider()
        }
    }

    /// Embedded engine progress (updating/failed/unavailable), separate
    /// from the final build's state.
    @ViewBuilder
    private var embeddedStatusLine: some View {
        if let status = embeddedStatus {
            embeddedStatusText(status)
            Divider()
        }
    }

    /// Over the PDF view, never in the column above it, so no status
    /// changes the PDF view's frame. Non-hit-testing: Cmd-click, scrolling
    /// and selection reach the PDF underneath.
    @ViewBuilder
    private var embeddedStatusOverlay: some View {
        if let status = embeddedStatus {
            VStack(spacing: 0) {
                embeddedStatusText(status)
                Divider()
            }
            .background(.regularMaterial)
            .allowsHitTesting(false)
        }
    }

    private func embeddedStatusText(_ status: (text: String, color: Color)) -> some View {
        Text(verbatim: status.text)
            .font(.caption)
            .foregroundStyle(status.color)
            .lineLimit(2)
            .help(status.text)
            .frame(maxWidth: .infinity, alignment: .leading)
            .padding(.horizontal, 10)
            .padding(.vertical, 4)
            .accessibilityIdentifier("pitex.preview.embeddedStatus")
    }

    private var embeddedStatus: (text: String, color: Color)? {
        func joined(_ key: String.LocalizationValue, _ detail: String) -> String {
            let title = String(localized: key)
            return detail.isEmpty ? title : "\(title): \(detail)"
        }
        switch workspace.embeddedPreviewStatus {
        case .off, .current: return nil
        case .updating: return (String(localized: "preview.embedded_updating"), .secondary)
        case let .errors(first): return first.isEmpty ? nil : (first, .orange)
        case let .warnings(message): return (joined("preview.embedded_warnings", message), .orange)
        case let .failed(message): return (joined("preview.embedded_failed", message), .red)
        case let .unavailable(reason): return (joined("preview.embedded_unavailable", reason), .orange)
        }
    }

    /// Display name of the rendered PDF — the artifact's basename even
    /// when the real file hides under `.pitex-live`.
    private var pdfDisplayName: String {
        guard let path = workspace.retainedPDF?.artifactPath ?? workspace.latestBuiltPDFName else {
            return "document.pdf"
        }
        return (path as NSString).lastPathComponent
    }

    /// Saved/opened copies of an editing preview keep its label in the
    /// file name so they are never mistaken for the final PDF.
    private var exportName: String {
        guard workspace.retainedPDF?.isEmbeddedPreview == true else { return pdfDisplayName }
        let stem = (pdfDisplayName as NSString).deletingPathExtension
        return "\(stem) (\(String(localized: "preview.embedded_label"))).pdf"
    }

    /// On-disk URL of the displayed built PDF, derived strictly from the
    /// displayed artifact (never a stale SyncTeX binding from a previous
    /// target) and verified to still exist on disk.
    /// Editing previews have none: their session artifacts are released
    /// as newer ones arrive.
    private var pdfFileURL: URL? {
        guard let retained = workspace.retainedPDF, !retained.isEmbeddedPreview,
              let root = workspace.projectURL else { return nil }
        let url = retained.fileURL(projectRoot: root)
        guard FileManager.default.fileExists(atPath: url.path) else { return nil }
        return url
    }

    /// Opens the built PDF in the system default PDF viewer (Preview.app);
    /// an editing preview — or a retained preview whose disk file was cleaned —
    /// opens as a copy of the bytes on screen.
    private func openPDFExternally() {
        if let url = pdfFileURL {
            NSWorkspace.shared.open(url)
            return
        }
        guard let retained = workspace.retainedPDF,
              let url = try? WorkspaceModel.exportEmbeddedPreviewCopy(retained.data, named: exportName) else { return }
        NSWorkspace.shared.open(url)
    }

    /// "Download": saves a copy of the rendered PDF via a save panel.
    private func downloadPDF(_ data: Data) {
        let panel = NSSavePanel()
        panel.nameFieldStringValue = exportName
        panel.allowedContentTypes = [.pdf]
        guard panel.runModal() == .OK, let url = panel.url else { return }
        do {
            try data.write(to: url, options: .atomic)
        } catch {
            NSAlert(error: error).runModal()
        }
    }

    /// Reflects unsaved in-memory edits to a bound final PDF's source inputs
    /// even when live compile is off.
    private var effectiveSyncTeXState: WorkspaceSyncTeXState {
        if case .current = workspace.syncTeXState,
           workspace.retainedPDF?.isEmbeddedPreview != true,
           workspace.documentSaveState == .dirty,
           let binding = workspace.syncTeXBinding,
           let active = workspace.activeDocumentURL?.resolvingSymlinksInPath().standardizedFileURL,
           binding.sourcePaths.values.contains(active) {
            return .stale("The source has unsaved edits since the last build; SyncTeX locations may be stale.")
        }
        return workspace.syncTeXState
    }

    private var syncTeXSymbol: String {
        switch effectiveSyncTeXState {
        case .current: "checkmark.circle"
        case .stale: "clock.badge.exclamationmark"
        case .ambiguous: "arrow.triangle.branch"
        case .unavailable: "slash.circle"
        }
    }

    private var syncTeXColor: Color {
        switch effectiveSyncTeXState {
        case .current: .green
        case .stale, .ambiguous: .orange
        case .unavailable: .secondary
        }
    }

    private var syncTeXMessage: String {
        switch effectiveSyncTeXState {
        case .current: "Source and PDF revisions match."
        case let .stale(reason), let .ambiguous(reason), let .unavailable(reason): reason
        }
    }
}

private extension View {
    /// The main window sets an explicit theme foreground color, and a borderless button
    /// keeps an explicit color when disabled, so inline it never looked disabled.
    func dimmedWhenDisabled() -> some View { modifier(DimmedWhenDisabled()) }
}

private struct DimmedWhenDisabled: ViewModifier {
    @Environment(\.isEnabled) private var isEnabled

    @ViewBuilder
    func body(content: Content) -> some View {
        if isEnabled { content } else { content.foregroundStyle(.tertiary) }
    }
}

/// The macOS PDF viewer is PDFKit's PDFView: main's wrapper plus a keep-alive
/// of the outgoing document (`retiredDocument`) and a swap cover that holds
/// the outgoing pages' image over the content area while the new document
/// draws. Apart from those two additions it is the manifested source snapshot
/// (the control arm of the D-v7 / document-swap trials,
/// sha256 9b0446fadb6910fa149360278c567ff989211ea187396446bf9a663d5b737c0e) minus its
/// two per-swap NSLog lines, which logged file paths.
private struct PDFDocumentView: NSViewRepresentable {
    let data: Data
    /// Workspace + source identity of these bytes — a different build
    /// source or a reopened workspace resets the view instead of
    /// preserving a page index that belonged to another document.
    let target: String
    /// Only this workspace's forward-sync highlights reach this view — every
    /// window has its own PDF, and the notification is app-wide.
    let workspace: AnyObject
    var highlightSync = false
    let linkHistory: PDFLinkHistory
    let controls: PDFViewControls
    var displayMode: PDFDisplayMode = .singlePageContinuous
    var inverted = false
    var onInverseSync: (Int, SyncTeXCore.PDFPoint) -> Void = { _, _ in }

    /// Dark PDF: inverts luma and keeps chroma (YIQ), so white paper turns
    /// black, black text white, and figures keep their hue — the same matrix
    /// the Linux preview applies to its rasters. A view filter only: the
    /// document bytes, and so Download and Open External, are untouched.
    static let darkPaper: [CIFilter] = {
        let (r, g, b) = (0.299 * 2, 0.587 * 2, 0.114 * 2)
        let matrix = CIFilter(name: "CIColorMatrix", parameters: [
            "inputRVector": CIVector(x: 1 - r, y: -g, z: -b, w: 0),
            "inputGVector": CIVector(x: -r, y: 1 - g, z: -b, w: 0),
            "inputBVector": CIVector(x: -r, y: -g, z: 1 - b, w: 0),
            "inputAVector": CIVector(x: 0, y: 0, z: 0, w: 1),
            "inputBiasVector": CIVector(x: 1, y: 1, z: 1, w: 0),
        ])
        // Layer filters see linear light. The matrix is for encoded sRGB, as
        // on Linux: in linear light a light-gray box would come out mid-gray.
        guard let matrix, let encode = CIFilter(name: "CILinearToSRGBToneCurve"),
              let decode = CIFilter(name: "CISRGBToneCurveToLinear") else { return [] }
        return [encode, matrix, decode]
    }()

    private func applyAppearance(to view: PDFView, _ coordinator: Coordinator) {
        if coordinator.appliedDisplayMode != displayMode {
            coordinator.appliedDisplayMode = displayMode
            view.displayMode = displayMode
            view.displaysAsBook = false
        }
        if coordinator.appliedInverted != inverted {
            coordinator.appliedInverted = inverted
            view.wantsLayer = true
            view.layerUsesCoreImageFilters = true
            view.contentFilters = inverted ? Self.darkPaper : []
            controls.inverted = inverted
        }
    }

    func makeNSView(context: Context) -> PDFView {
        let view = PDFView()
        view.autoScales = true
        applyAppearance(to: view, context.coordinator)
        view.displaysPageBreaks = true
        controls.documentData = data
        view.document = PDFDocument(data: data)

        // Cmd-click on a PDF location triggers inverse SyncTeX — the
        // reference editor's Ctrl-click equivalent. A local event monitor is
        // used instead of an NSClickGestureRecognizer: recognizers lose
        // clicks to PDFView's own tracking, while the monitor sees the raw
        // event first and can swallow it before selection/link behavior.
        context.coordinator.syncMonitor = NSEvent.addLocalMonitorForEvents(
            matching: [.leftMouseDown, .rightMouseDown, .otherMouseDown, .scrollWheel, .magnify, .smartMagnify, .keyDown]
        ) { [weak coordinator = context.coordinator] event in
            let consumed = MainActor.assumeIsolated {
                // An interaction takes the swap cover away first, so a Cmd-click maps on the document beneath.
                coordinator?.removeCoverOnInteraction(event)
                guard event.type == .leftMouseDown, let coordinator else { return false }
                if coordinator.handleSyncClick(event) { return true }
                coordinator.recordLinkJump(event)
                return false
            }
            return consumed ? nil : event
        }

        context.coordinator.pdfView = view
        context.coordinator.renderedData = data
        context.coordinator.renderedTarget = target
        context.coordinator.onInverseSync = onInverseSync
        context.coordinator.highlightSync = highlightSync
        context.coordinator.linkHistory = linkHistory
        linkHistory.attach(view, target: target)
        controls.attach(view)

        NotificationCenter.default.addObserver(
            context.coordinator,
            selector: #selector(Coordinator.highlightRequested(_:)),
            name: .syncTeXHighlightRequested,
            object: workspace
        )
        return view
    }

    func updateNSView(_ view: PDFView, context: Context) {
        context.coordinator.onInverseSync = onInverseSync
        context.coordinator.highlightSync = highlightSync
        applyAppearance(to: view, context.coordinator)
        controls.attach(view)
        let sameTarget = context.coordinator.renderedTarget == target
        // Fast path: Data is a value type over shared storage, so the same
        // buffer compares equal by base address without a multi-MB memcmp
        // on every SwiftUI pass. Distinct storage falls back to ==.
        let unchanged = context.coordinator.renderedData.count == data.count
            && context.coordinator.renderedData.withUnsafeBytes { rendered in
                data.withUnsafeBytes { incoming in
                    rendered.baseAddress == incoming.baseAddress
                }
            }
        // Rebuilding `view.document` resets the PDF to its first page, so
        // equal bytes — same storage or a byte-compare hit — must return
        // early; only genuinely new build output reloads the view. The
        // identity must also match: same bytes under a DIFFERENT source
        // still swap so renderedTarget advances and the position resets.
        if sameTarget && (unchanged || context.coordinator.renderedData == data) { return }
        // Capture BEFORE the swap: index and point come from the SAME
        // currentDestination — in continuous mode currentPage can differ
        // from currentDestination.page near page boundaries, and mixing
        // them jumps. index(for:) yields NSNotFound (not nil) for a page
        // outside the old document — normalize it so the currentPage
        // fallback can apply; a nil point never pairs a fallback index
        // with a destination that resolved to no page.
        let destination = sameTarget ? view.currentDestination : nil
        let destinationIndex = destination?.page
            .flatMap { view.document?.index(for: $0) }
            .flatMap { $0 == NSNotFound ? nil : $0 }
        let oldIndex = sameTarget
            ? destinationIndex ?? view.currentPage
                .flatMap { view.document?.index(for: $0) }
                .flatMap { $0 == NSNotFound ? nil : $0 }
            : nil
        let point = destinationIndex != nil ? destination?.point : nil
        let autoScales = view.autoScales
        let scaleFactor = view.scaleFactor
        context.coordinator.clearSyncHighlight()
        context.coordinator.renderedData = data
        context.coordinator.renderedTarget = target
        linkHistory.attach(view, target: target)
        // The swap cover: a still image of the outgoing pages over the content area, taken before the
        // document is replaced (after the highlight is cleared, so it never shows one the swap removes).
        context.coordinator.coverOutgoing(view, sameTarget: sameTarget)
        // PDFView renders pages asynchronously and can still be decoding
        // the outgoing document when the swap lands — its PDFPage backrefs
        // are weak, so a dropped document leaves "drawing a PDFPage when
        // its PDFDocument is nil" warnings. Keep exactly one retired
        // document alive until the next swap or dismantle.
        context.coordinator.retiredDocument = view.document
        let incoming = PDFDocument(data: data)
        if context.coordinator.hasCover {
            // The draw watch is registered BEFORE the document goes in: PDFKit draws off the main thread and may finish a page
            // before this turn ends, and a report for a document nobody waits for is dropped.
            incoming?.delegate = context.coordinator.drawDelegate
            context.coordinator.awaitDraw(incoming)
        }
        controls.documentData = data
        view.document = incoming
        guard sameTarget, let document = view.document, document.pageCount > 0 else { return }
        view.autoScales = autoScales
        if !autoScales { view.scaleFactor = scaleFactor }
        if let oldIndex {
            // The new document may be shorter — clamp the index, not a page.
            let clamped = min(max(oldIndex, 0), document.pageCount - 1)
            if let page = document.page(at: clamped) {
                if let point {
                    view.go(to: PDFDestination(page: page, at: point))
                } else {
                    // No destination was set — keep the page itself.
                    view.go(to: page)
                }
            }
        }
    }

    static func dismantleNSView(_ nsView: PDFView, coordinator: Coordinator) {
        coordinator.clearSyncHighlight()
        coordinator.removeCover()
        NotificationCenter.default.removeObserver(coordinator)
        if let monitor = coordinator.syncMonitor {
            NSEvent.removeMonitor(monitor)
        }
        // Release both documents (and every PDFPage held through
        // destinations and annotations) while the view is still live —
        // PDFKit warns "drawing a PDFPage when its PDFDocument is nil"
        // when pages outlive their document during removal.
        coordinator.retiredDocument = nil
        nsView.document = nil
    }

    func makeCoordinator() -> Coordinator { Coordinator() }

    @MainActor
    final class Coordinator: NSObject {
        weak var pdfView: PDFView?
        var renderedData = Data()
        /// Workspace + source identity of the rendered document —
        /// distinguishes a rebuild of the same target (preserve
        /// position) from a target or workspace switch (reset).
        var renderedTarget = ""
        /// Layout and Dark PDF last applied to the view (nil: not yet).
        var appliedDisplayMode: PDFDisplayMode?
        var appliedInverted: Bool?
        var syncMonitor: Any?
        weak var linkHistory: PDFLinkHistory?
        /// The previously displayed document, kept alive one swap: PDFView
        /// decodes pages on background threads with weak document
        /// backrefs, so releasing it at swap time orphans in-flight pages.
        var retiredDocument: PDFDocument?
        var onInverseSync: (Int, SyncTeXCore.PDFPoint) -> Void = { _, _ in }
        var highlightSync = false {
            didSet { if !highlightSync { clearSyncHighlight() } }
        }
        private var syncHighlight: PDFAnnotation?
        private var highlightTask: Task<Void, Never>?

        func clearSyncHighlight() {
            highlightTask?.cancel()
            highlightTask = nil
            if let syncHighlight { syncHighlight.page?.removeAnnotation(syncHighlight) }
            syncHighlight = nil
        }

        /// Cmd+click inside the PDF fires inverse SyncTeX and reports the
        /// event as consumed so text selection and link following stay out of
        /// the way; every other click passes through to the PDF view.
        func handleSyncClick(_ event: NSEvent) -> Bool {
            guard event.modifierFlags.contains(.command),
                  let view = pdfView,
                  event.window === view.window
            else { return false }
            let location = view.convert(event.locationInWindow, from: nil)
            guard view.bounds.contains(location),
                  let page = view.page(for: location, nearest: true)
            else { return false }
            // PDFKit page space is bottom-left origin; `synctex edit` wants
            // top-left origin points — the same flip the forward highlight
            // performs in reverse.
            let pagePoint = view.convert(location, to: page)
            let mediaBox = page.bounds(for: .mediaBox)
            guard let point = try? SyncTeXCore.PDFPoint(
                x: Double(pagePoint.x - mediaBox.origin.x),
                y: Double(mediaBox.maxY - pagePoint.y)
            ) else { return false }
            // `index(for:)` is 0-based; `synctex edit` numbers pages from 1.
            onInverseSync((view.document?.index(for: page) ?? 0) + 1, point)
            return true
        }

        /// A plain click on a link inside the document records where the reader
        /// was, before PDFView follows the link.
        /// shortcut: recorded at mouse-down, so a press on a link that ends as a drag also adds an entry;
        /// confirm the jump from PDFView's own navigation if that shows up in use.
        func recordLinkJump(_ event: NSEvent) {
            guard let view = pdfView, event.window === view.window else { return }
            let location = view.convert(event.locationInWindow, from: nil)
            guard view.bounds.contains(location),
                  let page = view.page(for: location, nearest: false),
                  let link = page.annotation(at: view.convert(location, to: page)),
                  link.destination != nil || link.action is PDFActionGoTo
            else { return }
            linkHistory?.recordJump()
        }

        @objc func highlightRequested(_ notification: Notification) {
            guard let view = pdfView,
                  let info = notification.userInfo,
                  let pageNumber = info["page"] as? Int,
                  let document = view.document,
                  pageNumber > 0, pageNumber <= document.pageCount,
                  let page = document.page(at: pageNumber - 1)
            else { return }
            // SyncTeX's v is the box's bottom edge, measured from the page
            // top. Its height extends upward in PDFKit's page coordinates.
            let x = info["x"] as? Double ?? 0
            let v = info["y"] as? Double ?? 0
            let width = info["width"] as? Double ?? 0
            let height = info["height"] as? Double ?? 0
            let mediaBox = page.bounds(for: .mediaBox)
            let pdfY = mediaBox.maxY - v
            let bounds = NSRect(
                x: mediaBox.origin.x + x,
                y: pdfY,
                width: max(width, 4),
                height: max(height, 4)
            )
            clearSyncHighlight()
            view.go(to: bounds.insetBy(dx: -8, dy: -8), on: page)
            guard highlightSync else { return }
            let marker = PDFAnnotation(bounds: bounds, forType: .highlight, withProperties: nil)
            marker.color = NSColor.systemYellow.withAlphaComponent(0.35).onPaper(inverted: appliedInverted == true)
            marker.shouldPrint = false
            page.addAnnotation(marker)
            syncHighlight = marker
            highlightTask = Task { @MainActor [weak self] in
                do { try await Task.sleep(for: .seconds(1.5)) } catch { return }
                self?.clearSyncHighlight()
            }
        }

        // ─── Swap cover ───────────────────────────────────────────────────────
        // PDFView swaps the page tiles of a new document in as they finish, and for a
        // while the content area shows nothing. The cover holds the outgoing pages'
        // image over the content area (never over the scrollers) until PDFKit has drawn
        // a visible page of the new document, or 1.2 s have passed, or the user interacts.
        private var cover: SwapCoverView?
        private var awaited: ObjectIdentifier?
        private var drawSeen = false
        private var coverGeneration = 0
        private var drawGeneration = 0
        private var frameObserver: NSObjectProtocol?
        private var cachedUnderPage: (appearance: NSAppearance.Name, background: CGColor, color: CGColor)?
        /// `PDFDocument.delegate` is weak: the coordinator keeps the one delegate alive.
        let drawDelegate = SwapDrawDelegate()
        var hasCover: Bool { cover != nil }

        /// Called in the swap turn, before the document is replaced. A swap while covered keeps the cover
        /// (the view beneath may be undrawn, so no new snapshot) unless the target changed.
        func coverOutgoing(_ view: PDFView, sameTarget: Bool) {
            if cover != nil {
                if !sameTarget { removeCover() }
                return
            }
            guard sameTarget, !view.isHidden, let window = view.window,
                  let document = view.document, document.pageCount > 0 else { return }
            let pages = view.visiblePages
            guard !pages.isEmpty, pages.allSatisfy({ $0.rotation == 0 }) else { return }
            let clip = Self.clipRect(of: view)
            guard clip.width > 1, clip.height > 1 else { return }
            let scale = window.backingScaleFactor
            let rects = pages.map { view.convert($0.bounds(for: .cropBox), from: $0) }
            // c31:sample
            let underPage = resolvedUnderPageColor(of: view, clip: clip, pageRects: rects)
            // c31:sampled
            guard let image = Self.renderOutgoing(view, pages: pages, rects: rects, clip: clip, underPage: underPage, scale: scale)
            else { return }
            let swapCover = SwapCoverView(frame: clip, image: image, scale: scale)
            view.addSubview(swapCover)
            cover = swapCover
            // c31:install
            coverGeneration += 1
            let generation = coverGeneration
            // The cap: whatever happens, the cover is gone 1.2 s after it was installed.
            DispatchQueue.main.asyncAfter(deadline: .now() + 1.2) { [weak self] in
                MainActor.assumeIsolated {
                    if let self, self.coverGeneration == generation { self.removeCover() }
                }
            }
            frameObserver = NotificationCenter.default.addObserver(
                forName: NSView.frameDidChangeNotification, object: view, queue: .main
            ) { [weak self] _ in
                MainActor.assumeIsolated { self?.removeCover() }
            }
        }

        /// Called before the incoming document is set: the cover waits for PDFKit to draw a visible page of it. A later
        /// swap while covered retargets the wait to the newest document; an unreadable or empty document removes the cover.
        func awaitDraw(_ incoming: PDFDocument?) {
            guard cover != nil else { return }
            drawGeneration += 1
            drawSeen = false
            if let previous = awaited { SwapDrawRegistry.shared.forget(previous) }
            awaited = nil
            guard let document = incoming, document.pageCount > 0 else {
                removeCover()
                return
            }
            let identity = ObjectIdentifier(document)
            awaited = identity
            SwapDrawRegistry.shared.watch(identity) { [weak self] page in
                DispatchQueue.main.async {
                    MainActor.assumeIsolated { self?.pageDrawn(document: identity, page: page) }
                }
            }
        }

        private func pageDrawn(document identity: ObjectIdentifier, page: ObjectIdentifier) {
            guard cover != nil, !drawSeen, awaited == identity, let view = pdfView, let document = view.document,
                  ObjectIdentifier(document) == identity,
                  view.visiblePages.contains(where: { ObjectIdentifier($0) == page }) else { return }
            drawSeen = true
            // c31:signal
            // A fixed margin lets the compositor present the frame the draw belongs to (a heuristic, bounded by the cap).
            let generation = drawGeneration
            DispatchQueue.main.asyncAfter(deadline: .now() + 0.05) { [weak self] in
                MainActor.assumeIsolated {
                    if let self, self.drawGeneration == generation { self.removeCover() }
                }
            }
        }

        func removeCover() {
            guard let swapCover = cover else { return }
            // c31:remove
            swapCover.removeFromSuperview()
            cover = nil
            coverGeneration += 1
            drawGeneration += 1
            if let awaited { SwapDrawRegistry.shared.forget(awaited) }
            awaited = nil
            if let frameObserver { NotificationCenter.default.removeObserver(frameObserver) }
            frameObserver = nil
        }

        /// A click, scroll, magnify or (with the PDF view focused) key press inside the PDF view removes the cover.
        /// Typing in the editor does not: typing is what causes the swaps.
        func removeCoverOnInteraction(_ event: NSEvent) {
            guard cover != nil, let view = pdfView, let window = view.window, event.window === window else { return }
            if event.type == .keyDown {
                guard let responder = window.firstResponder as? NSView,
                      responder === view || responder.isDescendant(of: view) else { return }
            } else {
                guard view.bounds.contains(view.convert(event.locationInWindow, from: nil)) else { return }
            }
            removeCover()
        }

        /// The scroll view's content area in the PDF view's coordinates (the legacy scrollers lie outside it).
        private static func clipRect(of view: PDFView) -> NSRect {
            guard let clipView = view.documentView?.enclosingScrollView?.contentView, let parent = clipView.superview
            else { return view.bounds }
            return view.convert(clipView.frame, from: parent).intersection(view.bounds)
        }

        private func resolvedUnderPageColor(of view: PDFView, clip: NSRect, pageRects: [NSRect]) -> CGColor {
            let appearance = view.effectiveAppearance.name
            var resolvedBackground: CGColor?
            view.effectiveAppearance.performAsCurrentDrawingAppearance {
                resolvedBackground = view.backgroundColor.cgColor
            }
            let background = resolvedBackground ?? view.backgroundColor.cgColor
            if let cached = cachedUnderPage,
               cached.appearance == appearance,
               cached.background == background {
                return cached.color
            }
            let sampled = Self.underPageColor(of: view, clip: clip, pageRects: pageRects, background: background)
            if sampled.1 != nil {
                cachedUnderPage = (appearance, background, sampled.0)
            }
            return sampled.0
        }

        /// What PDFKit shows where no page is: a point on the left edge of the content area that no page covers
        /// (top, bottom, then the gaps between pages; never the right or bottom band where an overlay scroller can
        /// appear), read with `cacheDisplay`. With no such point the pages fill the area and the view's background
        /// is used (it cannot be seen).
        private static func underPageColor(of view: PDFView, clip: NSRect, pageRects: [NSRect], background: CGColor) -> (CGColor, NSPoint?) {
            let x = clip.minX + 2
            var candidates = [NSPoint(x: x, y: clip.maxY - 2), NSPoint(x: x, y: clip.minY + 2)]
            let rows = pageRects.map { ($0.minY, $0.maxY) }.sorted { $0.0 < $1.0 }
            for (below, above) in zip(rows, rows.dropFirst()) where above.0 > below.1 {
                candidates.append(NSPoint(x: x, y: (below.1 + above.0) / 2))
            }
            for point in candidates where clip.contains(point) && !pageRects.contains(where: { $0.insetBy(dx: -1, dy: -1).contains(point) }) {
                let pixel = NSRect(x: point.x, y: point.y, width: 1, height: 1)
                guard let rep = view.bitmapImageRepForCachingDisplay(in: pixel) else { continue }
                view.cacheDisplay(in: pixel, to: rep)
                if let color = rep.colorAt(x: 0, y: 0)?.cgColor { return (color, point) }
            }
            return (background, nil)
        }

        /// The outgoing view's visible pages, drawn with `PDFPage.draw` (a `cacheDisplay` of a PDFView carries the page
        /// background but not the page content), cropped to the content area. `CGImage.cropping` may keep the parent
        /// bitmap alive, so the full-view bitmap (at most ~30 MB) is held until the cover is removed.
        private static func renderOutgoing(
            _ view: PDFView, pages: [PDFPage], rects: [NSRect], clip: NSRect, underPage: CGColor, scale: CGFloat
        ) -> CGImage? {
            let size = view.bounds.size
            let width = Int((size.width * scale).rounded()), height = Int((size.height * scale).rounded())
            guard width > 0, height > 0,
                  let rep = NSBitmapImageRep(
                      bitmapDataPlanes: nil, pixelsWide: width, pixelsHigh: height, bitsPerSample: 8, samplesPerPixel: 4,
                      hasAlpha: true, isPlanar: false, colorSpaceName: .deviceRGB, bytesPerRow: 0, bitsPerPixel: 0),
                  let graphics = NSGraphicsContext(bitmapImageRep: rep) else { return nil }
            let context = graphics.cgContext
            context.scaleBy(x: scale, y: scale)
            context.setFillColor(underPage)
            context.fill(CGRect(origin: .zero, size: size))
            for (page, rect) in zip(pages, rects) {
                let crop = page.bounds(for: .cropBox)
                var target = rect
                if view.isFlipped { target.origin.y = size.height - target.maxY }   // the bitmap context is bottom-left origin
                guard target.width > 0, target.height > 0, crop.width > 0, crop.height > 0 else { return nil }
                context.saveGState()
                context.setFillColor(CGColor(gray: 1, alpha: 1))
                context.fill(target)
                context.translateBy(x: target.minX, y: target.minY)
                context.scaleBy(x: target.width / crop.width, y: target.height / crop.height)
                context.translateBy(x: -crop.minX, y: -crop.minY)
                page.draw(with: .cropBox, to: context)
                context.restoreGState()
            }
            guard let full = rep.cgImage else { return nil }
            // Image rows run top-down; the view's coordinates run bottom-up unless it is flipped.
            let top = view.isFlipped ? clip.minY : size.height - clip.maxY
            let pixels = CGRect(x: clip.minX * scale, y: top * scale, width: clip.width * scale, height: clip.height * scale).integral
            return full.cropping(to: pixels)
        }
    }
}

/// The swap cover: one still image laid over the PDF view's content area. It never takes a click and is not an
/// accessibility element.
private final class SwapCoverView: NSView {
    init(frame: NSRect, image: CGImage, scale: CGFloat) {
        super.init(frame: frame)
        wantsLayer = true
        layer?.contents = image
        layer?.contentsGravity = .resize
        layer?.contentsScale = scale
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) { nil }

    override func hitTest(_ point: NSPoint) -> NSView? { nil }
    override func isAccessibilityElement() -> Bool { false }
}

/// Tells the swap cover when PDFKit has drawn a page of the document it waits for. `PDFPage.draw` runs off the main
/// thread, so the page only records two object identities under a lock; the main actor does everything else.
private final class SwapDrawRegistry: @unchecked Sendable {
    static let shared = SwapDrawRegistry()
    private let lock = NSLock()
    private var sinks: [ObjectIdentifier: @Sendable (ObjectIdentifier) -> Void] = [:]

    func watch(_ document: ObjectIdentifier, _ sink: @escaping @Sendable (ObjectIdentifier) -> Void) {
        lock.lock()
        sinks[document] = sink
        lock.unlock()
    }

    func forget(_ document: ObjectIdentifier) {
        lock.lock()
        sinks[document] = nil
        lock.unlock()
    }

    func report(document: ObjectIdentifier, page: ObjectIdentifier) {
        lock.lock()
        let sink = sinks[document]
        lock.unlock()
        sink?(page)
    }
}

private final class SwapDrawPage: PDFPage {
    override func draw(with box: PDFDisplayBox, to context: CGContext) {
        super.draw(with: box, to: context)
        if let document { SwapDrawRegistry.shared.report(document: ObjectIdentifier(document), page: ObjectIdentifier(self)) }
    }
}

private final class SwapDrawDelegate: NSObject, PDFDocumentDelegate {
    func classForPage() -> AnyClass { SwapDrawPage.self }
}

extension Notification.Name {
    static let syncTeXHighlightRequested = Notification.Name("pitex.synctex.highlight")
}

// ─── Markdown preview ────────────────────────────────────────────────────────

/// Editor↔preview scroll-sync channel shared by `EditorContainerView`
/// (reports the editor's top line, scrolls on preview reports) and the
/// Markdown web view. The JS side suppresses its own echo after
/// `pitexScrollToLine`; `editorQuietUntil` mutes the reverse echo.
@MainActor
final class MarkdownScrollSync {
    /// Editor → preview: called with the 0-based top visible source line.
    var onEditorTopLine: ((Int) -> Void)?
    /// Preview → editor: scrolls the editor so `line` sits at the top.
    var scrollEditorToLine: ((Int) -> Void)?
    private var editorQuietUntil = Date.distantPast

    func editorScrolled(to line: Int) {
        guard Date() >= editorQuietUntil else { return }
        onEditorTopLine?(line)
    }

    func previewScrolled(to line: Int) {
        editorQuietUntil = Date().addingTimeInterval(0.12)
        scrollEditorToLine?(line)
    }
}

/// WKWebView host for the shared `markdown-preview.html` renderer — one
/// load at mount, then full-document `pitexRender` pushes. The page CSP
/// (sha256 script hash, no unsafe-inline) plus the strict navigation
/// policy below keep `html: true` raw HTML inert: injected scripts never
/// run, and only the initial load is allowed to navigate.
private struct MarkdownPreviewView: NSViewRepresentable {
    let documentURL: URL
    let text: String
    var fontSize: Double
    var dark: Bool
    var livePreview: Bool
    var syncScroll: Bool
    var documentClean: Bool
    var sync: MarkdownScrollSync
    var exporter: MarkdownPDFExport
    var onBlockedLink: () -> Void

    func makeNSView(context: Context) -> WKWebView {
        let content = WKUserContentController()
        // The content controller retains its handlers — proxy weakly.
        content.add(WeakScriptMessageHandler(context.coordinator), name: "pitexScroll")
        let configuration = WKWebViewConfiguration()
        configuration.userContentController = content
        let view = WKWebView(frame: .zero, configuration: configuration)
        view.navigationDelegate = context.coordinator
        context.coordinator.webView = view
        exporter.webView = view
        context.coordinator.sync = sync
        if let page = Bundle.main.url(forResource: "markdown-preview", withExtension: "html") {
            // The page lives inside the bundle, so the granted read scope
            // must cover both it and the document — `/` does, and the app is
            // unsandboxed anyway. The CSP hash still pins scripts to our
            // bundle; images/relative links (`../figures/x.png`) resolve
            // anywhere on disk, link clicks route through the policy.
            view.loadFileURL(page, allowingReadAccessTo: URL(fileURLWithPath: "/"))
        }
        sync.onEditorTopLine = { [weak coordinator = context.coordinator] line in
            coordinator?.scrollPreview(to: line)
        }
        return view
    }

    func updateNSView(_ view: WKWebView, context: Context) {
        context.coordinator.onBlockedLink = onBlockedLink
        context.coordinator.syncScroll = syncScroll
        // A document switch renders immediately; edits debounce. With live
        // preview off only a clean (saved) document or a settings flip
        // (theme/font size — the last two key parts) re-renders.
        let switched = context.coordinator.renderedURL != documentURL
        let settingsChanged = context.coordinator.renderedFontSize != fontSize
            || context.coordinator.renderedDark != dark
        guard switched || documentClean || livePreview || settingsChanged else { return }
        // Unrelated workspace publishes reach this point with identical
        // content — don't re-encode the whole document when the last render
        // already covered it and no debounced render is queued.
        if context.coordinator.renderTask == nil,
           context.coordinator.renderedText == text,
           context.coordinator.renderedURL == documentURL,
           context.coordinator.renderedFontSize == fontSize,
           context.coordinator.renderedDark == dark {
            return
        }
        context.coordinator.scheduleRender(
            text: text, url: documentURL, fontSize: fontSize, dark: dark,
            immediate: switched || settingsChanged
        )
    }

    static func dismantleNSView(_ view: WKWebView, coordinator: Coordinator) {
        coordinator.renderTask?.cancel()
        coordinator.sync?.onEditorTopLine = nil
    }

    func makeCoordinator() -> Coordinator { Coordinator() }

    @MainActor
    final class Coordinator: NSObject, WKNavigationDelegate, WKScriptMessageHandler {
        weak var webView: WKWebView?
        var sync: MarkdownScrollSync?
        var onBlockedLink: (() -> Void)?
        var syncScroll = true
        var renderedURL: URL?
        /// Settings half of the render key — a flip re-renders even while
        /// live preview is off.
        var renderedFontSize: Double?
        var renderedDark: Bool?
        /// Content half of the last completed render — with the other
        /// rendered* fields it lets updateNSView skip no-op updates.
        var renderedText: String?
        var renderTask: Task<Void, Never>?
        private var loaded = false
        private var queuedScript: String?

        func scheduleRender(text: String, url: URL, fontSize: Double, dark: Bool, immediate: Bool) {
            renderTask?.cancel()
            renderTask = Task { @MainActor [weak self] in
                if !immediate {
                    try? await Task.sleep(for: .milliseconds(150))
                    guard !Task.isCancelled else { return }
                }
                self?.render(text: text, url: url, fontSize: fontSize, dark: dark)
                // A cancelled task left renderTask pointing at its
                // replacement — only clear it when that didn't happen.
                if !Task.isCancelled { self?.renderTask = nil }
            }
        }

        func render(text: String, url: URL, fontSize: Double, dark: Bool) {
            renderedURL = url
            renderedFontSize = fontSize
            renderedDark = dark
            renderedText = text
            // The document's directory as a file:// base so relative image
            // and link URLs resolve before the navigation policy sees them.
            let base = url.deletingLastPathComponent().absoluteString
            let payload: [String: Any] = [
                "text": text,
                "baseHref": base,
                "fontSize": fontSize,
                "dark": dark,
            ]
            guard let data = try? JSONSerialization.data(withJSONObject: payload),
                  let json = String(data: data, encoding: .utf8) else { return }
            let script = "pitexRender(\(json))"
            guard loaded else {
                queuedScript = script
                return
            }
            webView?.evaluateJavaScript(script, completionHandler: nil)
        }

        func scrollPreview(to line: Int) {
            guard syncScroll, loaded else { return }
            webView?.evaluateJavaScript("pitexScrollToLine(\(line))", completionHandler: nil)
        }

        // MARK: WKScriptMessageHandler — the page reports a user scroll.

        func userContentController(
            _ controller: WKUserContentController,
            didReceive message: WKScriptMessage
        ) {
            guard syncScroll, let line = (message.body as? NSNumber)?.intValue else { return }
            sync?.previewScrolled(to: line)
        }

        // MARK: WKNavigationDelegate — only the initial load navigates.

        func webView(
            _ webView: WKWebView,
            decidePolicyFor navigationAction: WKNavigationAction
        ) async -> WKNavigationActionPolicy {
            // The bundled page is the only navigation before `didFinish`:
            // Markdown content is injected afterwards, so nothing it contains
            // can navigate yet. Comparing the exact URL was fragile.
            if !loaded, navigationAction.request.url?.isFileURL == true {
                return .allow
            }
            if navigationAction.navigationType == .linkActivated, let url = navigationAction.request.url {
                if Self.isInPageFragmentLink(url, documentURL: renderedURL) {
                    return .cancel
                }
                switch MarkdownLinkPolicy.action(for: url) {
                case .openExternal(let url), .openFile(let url):
                    NSWorkspace.shared.open(url)
                case .refuse:
                    onBlockedLink?()
                case .ignore:
                    break
                }
            }
            return .cancel
        }

        static func isInPageFragmentLink(_ url: URL, documentURL: URL?) -> Bool {
            guard url.isFileURL,
                  url.fragment != nil,
                  let documentURL else { return false }
            let baseDir = documentURL.deletingLastPathComponent().resolvingSymlinksInPath().standardizedFileURL
            let target = URL(fileURLWithPath: url.path(percentEncoded: false)).resolvingSymlinksInPath().standardizedFileURL
            return target.path == baseDir.path
        }

        func webView(_ webView: WKWebView, didFinish navigation: WKNavigation!) {
            loaded = true
            if let script = queuedScript {
                queuedScript = nil
                webView.evaluateJavaScript(script, completionHandler: nil)
            }
        }
    }
}

/// Back/forward through the PDF positions the reader left by following links.
/// Positions are page index + point, so they survive a rebuild of the same
/// target; a different target starts an empty history.
@MainActor
final class PDFLinkHistory: ObservableObject {
    struct Position: Equatable {
        let page: Int
        let point: NSPoint
    }

    @Published private var history = NavigationHistory<Position>()
    private weak var pdfView: PDFView?
    private var target: String?

    var canGoBack: Bool { history.canGoBack }
    var canGoForward: Bool { history.canGoForward }

    func attach(_ view: PDFView, target: String) {
        pdfView = view
        guard target != self.target else { return }
        self.target = target
        // Called from a SwiftUI view update, where publishing is not allowed.
        DispatchQueue.main.async {
            MainActor.assumeIsolated { self.history = NavigationHistory() }
        }
    }

    func recordJump() {
        if let current = position() { history.jump(from: current) }
    }

    func goBack() { move { history.goBack(from: $0) } }
    func goForward() { move { history.goForward(from: $0) } }

    private func move(_ step: (Position) -> Position?) {
        guard let view = pdfView, let document = view.document, document.pageCount > 0,
              let current = position(), let next = step(current),
              // The rebuilt document may be shorter — clamp the index.
              let page = document.page(at: min(next.page, document.pageCount - 1))
        else { return }
        view.go(to: PDFDestination(page: page, at: next.point))
    }

    private func position() -> Position? {
        guard let view = pdfView,
              let destination = view.currentDestination,
              let page = destination.page,
              let index = view.document?.index(for: page), index != NSNotFound
        else { return nil }
        return Position(page: index, point: destination.point)
    }
}

/// Page, zoom and fit state of the PDF view, published for the bar under it.
@MainActor
final class PDFViewControls: ObservableObject {
    @Published private(set) var pageIndex = 0
    @Published private(set) var pageCount = 0
    @Published private(set) var scale: CGFloat = 1
    @Published private(set) var autoScales = true
    /// Fit Page is on. PDFKit has no such mode: the scale is set here, and
    /// again when the pane resizes or the layout changes.
    @Published private(set) var fitsPage = false
    private var fitPageScale: CGFloat = 0
    /// Height of the document's tallest page in points (0: not measured).
    /// Fit Page fits that one, like Linux, so every page fits and scrolling
    /// never refits.
    private var tallestPage: CGFloat = 0
    /// The document's outline, flattened depth-first.
    @Published private(set) var outline: [PDFOutlineEntry] = []
    @Published private(set) var findCount = 0
    @Published private(set) var findIndex: Int?
    @Published private(set) var findTruncated = false
    @Published private(set) var searching = false
    /// The attached view; the sidebar's thumbnails bind to it.
    private(set) weak var pdfView: PDFView?
    private var observers: [NSObjectProtocol] = []
    private var findQuery = ""
    private var findGeneration = 0
    private var findTask: Task<Void, Never>?
    private var found: [PDFSelection] = []
    /// The bytes of the document on screen; searches read their own copy.
    var documentData: Data?
    /// A search stops collecting here, like the Linux preview.
    private static let findLimit = 5_000
    /// Hits are yellow and the current one orange, as on Linux. The current
    /// hit is not the view's selection: the system draws that in its own
    /// color, which Dark PDF's filter can turn pale under the white text.
    private static let hitColor = NSColor.systemYellow.withAlphaComponent(0.5)
    private static let currentHitColor = NSColor.systemOrange.withAlphaComponent(0.6)
    /// Dark PDF is on: hits are colored so its filter does not turn them dark.
    var inverted = false {
        didSet {
            guard inverted != oldValue else { return }
            showHits(reveal: false)
            applyPaperAppearance()
        }
    }

    /// Dark PDF shows light-appearance colors through its filter. In a dark
    /// window the selection color and the gap between pages are dark, and the
    /// filter would turn them pale: white text on a pale selection.
    private func applyPaperAppearance() {
        pdfView?.appearance = inverted ? NSAppearance(named: .aqua) : nil
    }

    func attach(_ view: PDFView) {
        guard view !== pdfView else { return }
        pdfView = view
        applyPaperAppearance()
        observers.forEach(NotificationCenter.default.removeObserver)
        observers = [Notification.Name.PDFViewPageChanged, .PDFViewScaleChanged].map { name in
            NotificationCenter.default.addObserver(forName: name, object: view, queue: .main) { [weak self] _ in
                MainActor.assumeIsolated { self?.refresh() }
            }
        }
        // A resize arrives inside a layout pass, where publishing is not allowed.
        observers += [NSView.frameDidChangeNotification, .PDFViewDisplayModeChanged].map { name in
            NotificationCenter.default.addObserver(forName: name, object: view, queue: .main) { [weak self] _ in
                DispatchQueue.main.async { MainActor.assumeIsolated { self?.applyFitPage() } }
            }
        }
        observers.append(NotificationCenter.default.addObserver(
            forName: .PDFViewDocumentChanged, object: view, queue: .main
        ) { [weak self] _ in
            MainActor.assumeIsolated { self?.documentChanged() }
        })
        // Called from a SwiftUI view update, where publishing is not allowed.
        DispatchQueue.main.async { MainActor.assumeIsolated { self.documentChanged() } }
    }

    /// A new document (a rebuild or a target change): fresh outline, and the
    /// search runs again on the new bytes without moving the view.
    private func documentChanged() {
        refresh()
        tallestPage = 0
        // After the swap has put the reader's scale and place back.
        DispatchQueue.main.async { MainActor.assumeIsolated { self.applyFitPage() } }
        outline = pdfView?.document?.outlineRoot.map(PDFOutlineEntry.flatten) ?? []
        search(findQuery, reveal: false)
    }

    /// Find in PDF: an empty query clears.
    func find(_ query: String) { search(query, reveal: true) }

    /// Searches a private copy of the bytes off the main thread (a PDFDocument
    /// is confined to one thread), then maps each hit's page and character
    /// range onto the document on screen. A newer search or document drops
    /// an older result.
    private func search(_ query: String, reveal: Bool) {
        findQuery = query
        findGeneration += 1
        let generation = findGeneration
        findTask?.cancel()
        findTask = nil
        if reveal {
            found = []
            findCount = 0
            findIndex = nil
            findTruncated = false
            showHits(reveal: false)
        }
        guard !query.trimmingCharacters(in: .whitespaces).isEmpty, let data = documentData else {
            searching = false
            found = []
            findCount = 0
            findIndex = nil
            findTruncated = false
            showHits(reveal: false)
            return
        }
        searching = true
        let limit = Self.findLimit
        findTask = Task { [weak self] in
            // A burst of keystrokes searches once, for the last query.
            try? await Task.sleep(for: .milliseconds(120))
            guard !Task.isCancelled else { return }
            let search = Task.detached(priority: .userInitiated) { () -> ([PDFTextHit], Bool) in
                guard !Task.isCancelled, let document = PDFDocument(data: data) else { return ([], false) }
                var collected: [PDFTextHit] = []
                var cursor: PDFSelection? = nil
                var lastHit: (page: Int, location: Int, length: Int)? = nil
                while !Task.isCancelled {
                    guard let selection = document.findString(query, fromSelection: cursor, withOptions: [.caseInsensitive]) else {
                        return (collected, false)
                    }
                    guard let page = selection.pages.first else {
                        cursor = selection
                        continue
                    }
                    let index = document.index(for: page)
                    guard index != NSNotFound else {
                        cursor = selection
                        continue
                    }
                    let range = selection.range(at: 0, on: page)
                    if let lastHit, lastHit.page == index, lastHit.location == range.location, lastHit.length == range.length {
                        return (collected, false)
                    }
                    lastHit = (index, range.location, range.length)
                    if collected.count >= limit {
                        return (collected, true)
                    }
                    collected.append(PDFTextHit(page: index, range: range))
                    cursor = selection
                }
                return ([], false)
            }
            // Cancelling this task must stop the detached search it waits on.
            let (hits, truncated) = await withTaskCancellationHandler { await search.value } onCancel: { search.cancel() }
            guard let self, !Task.isCancelled, generation == self.findGeneration, let document = self.pdfView?.document else { return }
            self.searching = false
            let previous = self.findIndex
            self.found = hits.compactMap { hit in
                document.page(at: hit.page)?.selection(for: hit.range)
            }
            self.findCount = self.found.count
            self.findTruncated = truncated
            if reveal {
                // The first hit at or after the page on screen, like the Linux preview.
                let current = self.pageIndex
                self.findIndex = hits.firstIndex { $0.page >= current } ?? (hits.isEmpty ? nil : 0)
            } else {
                self.findIndex = self.found.isEmpty ? nil : previous.map { min($0, self.found.count - 1) }
            }
            self.showHits(reveal: reveal)
        }
    }

    /// Next/previous hit, wrapping around the document.
    func findStep(forward: Bool) {
        guard !found.isEmpty else { return }
        let count = found.count
        findIndex = findIndex.map { forward ? ($0 + 1) % count : ($0 + count - 1) % count } ?? 0
        showHits(reveal: true)
    }

    private func showHits(reveal: Bool) {
        guard let view = pdfView else { return }
        for (index, hit) in found.enumerated() {
            hit.color = (index == findIndex ? Self.currentHitColor : Self.hitColor).onPaper(inverted: inverted)
        }
        view.highlightedSelections = found.isEmpty ? nil : found
        guard reveal, let index = findIndex, found.indices.contains(index) else { return }
        view.go(to: found[index])
    }

    func go(to entry: PDFOutlineEntry) {
        guard let view = pdfView else { return }
        if let destination = entry.outline.destination ?? (entry.outline.action as? PDFActionGoTo)?.destination {
            view.go(to: destination)
        } else if let url = (entry.outline.action as? PDFActionURL)?.url,
                  ["http", "https", "mailto"].contains(url.scheme?.lowercased() ?? "") {
            NSWorkspace.shared.open(url)
        }
    }

    private func refresh() {
        guard let view = pdfView else { return }
        let document = view.document
        let index = view.currentPage.flatMap { document?.index(for: $0) }
        pageCount = document?.pageCount ?? 0
        pageIndex = index == nil || index == NSNotFound ? 0 : index!
        scale = view.scaleFactor
        autoScales = view.autoScales
        // A pinch or any other scale leaves Fit Page.
        if fitsPage, abs(view.scaleFactor - fitPageScale) > 0.001 { fitsPage = false }
    }

    /// 1-based, clamped to the document.
    func goToPage(number: Int) {
        guard let view = pdfView, let document = view.document, document.pageCount > 0,
              let page = document.page(at: min(max(number, 1), document.pageCount) - 1) else { return }
        view.go(to: page)
    }

    /// Zoom leaves fit-width, from the scale on screen; the range matches Linux.
    func zoom(by factor: CGFloat) {
        guard let view = pdfView else { return }
        let scale = view.scaleFactor
        fitsPage = false
        view.autoScales = false
        // The fit range, so Zoom Out from a small fitted scale never zooms in.
        view.scaleFactor = min(max(scale * factor, 0.2), 6)
        refresh()
    }

    /// PDFView `autoScales`: fit the page width to the pane again.
    func zoomToFit() {
        fitsPage = false
        pdfView?.autoScales = true
        refresh()
    }

    /// Fit Page: the whole page in the pane, never wider than Fit Width.
    func zoomToFitPage() {
        fitsPage = true
        applyFitPage()
    }

    private func applyFitPage() {
        guard fitsPage, let view = pdfView, let document = view.document else { return }
        if tallestPage == 0 {
            tallestPage = (0..<document.pageCount).reduce(0) { tallest, index in
                guard let page = document.page(at: index) else { return tallest }
                let box = page.bounds(for: view.displayBox).size
                return max(tallest, page.rotation % 180 == 0 ? box.height : box.width)
            }
        }
        let margins = view.displaysPageBreaks ? view.pageBreakMargins : NSEdgeInsets()
        let room = view.bounds.height - margins.top - margins.bottom
        guard tallestPage > 0, room > 0 else { return }
        let fit = min(view.scaleFactorForSizeToFit, room / tallestPage)
        // Before the scale changes: the change notification compares against it.
        fitPageScale = min(max(fit, 0.2), 6)
        view.autoScales = false
        view.scaleFactor = fitPageScale
        refresh()
    }
}

extension NSColor {
    /// The color Dark PDF's filter turns into this one (the filter is its own
    /// inverse), so a mark drawn inside the PDF view keeps its color on dark
    /// paper instead of being inverted with the page.
    func onPaper(inverted: Bool) -> NSColor {
        guard inverted, let color = usingColorSpace(.sRGB) else { return self }
        let (r, g, b) = (color.redComponent, color.greenComponent, color.blueComponent)
        let shift = 1 - 2 * (0.299 * r + 0.587 * g + 0.114 * b)
        func channel(_ value: CGFloat) -> CGFloat { min(max(value + shift, 0), 1) }
        return NSColor(srgbRed: channel(r), green: channel(g), blue: channel(b), alpha: color.alphaComponent)
    }
}

/// One search hit: a page index and a character range on that page.
private struct PDFTextHit: Sendable {
    let page: Int
    let range: NSRange
}

/// One outline (bookmark) entry with its depth, for the sidebar list.
struct PDFOutlineEntry: Identifiable {
    let id: Int
    let title: String
    let depth: Int
    let outline: PDFOutline

    /// Depth-first, the root itself excluded; a malformed outline that nests
    /// without end stops at 32 levels and 10,000 entries, like Linux.
    @MainActor static func flatten(_ root: PDFOutline) -> [PDFOutlineEntry] {
        var entries: [PDFOutlineEntry] = []
        func walk(_ node: PDFOutline, depth: Int) {
            guard depth <= 32 else { return }
            for index in 0..<node.numberOfChildren {
                guard entries.count < 10_000, let child = node.child(at: index) else { return }
                entries.append(PDFOutlineEntry(id: entries.count, title: child.label ?? "", depth: depth, outline: child))
                walk(child, depth: depth + 1)
            }
        }
        walk(root, depth: 0)
        return entries
    }
}

/// PDFKit's own thumbnail strip, bound to the preview's PDF view.
private struct PDFThumbnails: NSViewRepresentable {
    weak var pdfView: PDFView?
    var inverted = false

    func makeNSView(context: Context) -> PDFThumbnailView {
        let view = PDFThumbnailView()
        view.thumbnailSize = NSSize(width: 110, height: 140)
        view.maximumNumberOfColumns = 1
        view.backgroundColor = .clear
        view.pdfView = pdfView
        view.wantsLayer = true
        view.layerUsesCoreImageFilters = true
        updateNSView(view, context: context)
        return view
    }

    func updateNSView(_ view: PDFThumbnailView, context: Context) {
        if view.pdfView !== pdfView { view.pdfView = pdfView }
        // Dark PDF covers the thumbnails too, as on Linux.
        let filters = inverted ? PDFDocumentView.darkPaper : []
        if view.contentFilters.count != filters.count {
            view.contentFilters = filters
            view.appearance = inverted ? NSAppearance(named: .aqua) : nil
        }
    }
}

/// Download for the Markdown preview: prints the live web view to a
/// paginated PDF. The dark palette is screen-only CSS, so the file always
/// comes out light.
@MainActor
final class MarkdownPDFExport {
    weak var webView: WKWebView?

    func save(suggestedName: String) {
        guard let webView, let window = webView.window else { return }
        let panel = NSSavePanel()
        panel.nameFieldStringValue = suggestedName
        panel.allowedContentTypes = [.pdf]
        guard panel.runModal() == .OK, let url = panel.url else { return }
        let info = NSPrintInfo(dictionary: [.jobSavingURL: url])
        info.jobDisposition = .save
        info.horizontalPagination = .fit
        info.verticalPagination = .automatic
        let operation = webView.printOperation(with: info)
        operation.showsPrintPanel = false
        operation.showsProgressPanel = false
        // WKWebView's print view starts with a zero frame, which prints
        // blank pages; run it attached to the window (not run()).
        operation.view?.frame = webView.bounds
        operation.runModal(for: window, delegate: nil, didRun: nil, contextInfo: nil)
    }
}

/// `WKScriptMessageHandler` retains its target — bounce through a weak box
/// so the coordinator can die with the view.
private final class WeakScriptMessageHandler: NSObject, WKScriptMessageHandler {
    weak var target: WKScriptMessageHandler?
    init(_ target: WKScriptMessageHandler) { self.target = target }
    func userContentController(
        _ controller: WKUserContentController,
        didReceive message: WKScriptMessage
    ) {
        target?.userContentController(controller, didReceive: message)
    }
}

/// The active document's text, published apart from WorkspaceModel so a
/// keystroke re-renders the Markdown preview and nothing else.
@MainActor
final class LiveDocumentText: ObservableObject {
    @Published var text = ""
}

private struct LiveTextObserver<Content: View>: View {
    @ObservedObject var live: LiveDocumentText
    let content: (String) -> Content

    var body: some View { content(live.text) }
}
