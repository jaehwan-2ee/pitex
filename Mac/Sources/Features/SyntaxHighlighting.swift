import AppKit
import EditorMacAdapter
import LanguageCore

/// A text storage owns one analysis; coloring and folding share its tokens
/// and line offsets until the next character edit. Attribute edits keep it valid.
@MainActor
final class EditorAnalysis {
    private static let entries = NSMapTable<NSTextStorage, EditorAnalysis>(keyOptions: [.weakMemory, .objectPointerPersonality],
                                                                          valueOptions: .strongMemory)
    static func shared(for storage: NSTextStorage) -> EditorAnalysis {
        if let value = entries.object(forKey: storage) { return value }
        let value = EditorAnalysis(storage)
        entries.setObject(value, forKey: storage)
        return value
    }
    private weak var storage: NSTextStorage?
    /// Per dialect: .bib files are lexed as .bibtex by the highlighter and
    /// .latex by FoldEngine — a single-slot cache thrashed between the two.
    private var cachedTokens: [TeXDialect: [LanguageToken]] = [:]
    private var cachedStarts: [Int]?
    private var cachedProse: [NSRange]?
    nonisolated(unsafe) private var observer: NSObjectProtocol?

    private init(_ storage: NSTextStorage) {
        self.storage = storage
        observer = NotificationCenter.default.addObserver(forName: NSTextStorage.didProcessEditingNotification,
            object: storage, queue: .main) { [weak self] _ in
            MainActor.assumeIsolated {
                guard let storage = self?.storage,
                      storage.editedMask.contains(.editedCharacters) else { return }
                self?.cachedTokens.removeAll()
                self?.cachedStarts = nil
                self?.cachedProse = nil
            }
        }
    }
    deinit { if let observer { NotificationCenter.default.removeObserver(observer) } }

    func tokens(for dialect: TeXDialect) -> [LanguageToken] {
        if let tokens = cachedTokens[dialect] { return tokens }
        let tokens = DeterministicTeXLexer.tokenize((storage?.string as NSString?)?.nativeCopy() ?? "", dialect: dialect)
        cachedTokens[dialect] = tokens
        return tokens
    }
    /// Whether `range` (UTF-16) lies inside one `ProseText` range.
    func isProse(_ range: NSRange) -> Bool {
        let prose = proseRanges
        var low = 0, high = prose.count
        while low < high {
            let mid = (low + high) / 2
            if prose[mid].location <= range.location { low = mid + 1 } else { high = mid }
        }
        return low > 0 && NSMaxRange(range) <= NSMaxRange(prose[low - 1])
    }
    private var proseRanges: [NSRange] {
        if let cachedProse { return cachedProse }
        var text = storage?.string ?? ""
        text.makeContiguousUTF8()
        var scalars = text.unicodeScalars.makeIterator()
        var utf8Offset = 0, utf16Offset = 0
        func utf16(_ offset: Int) -> Int {
            while utf8Offset < offset, let scalar = scalars.next() {
                utf8Offset += scalar.utf8.count
                utf16Offset += scalar.utf16.count
            }
            return utf16Offset
        }
        let prose = ProseText.ranges(tokens: tokens(for: .latex), source: text).map { range in
            let start = utf16(range.utf8Offset)
            return NSRange(location: start, length: utf16(range.endUTF8Offset) - start)
        }
        cachedProse = prose
        return prose
    }
    var lineStarts: [Int] {
        if let cachedStarts { return cachedStarts }
        let text = (storage?.string ?? "") as NSString
        var starts = [0]
        for index in 0..<text.length where text.character(at: index) == 10 { starts.append(index + 1) }
        cachedStarts = starts
        return starts
    }
}

/// One cadence for every per-edit analysis pass (highlighting, fold
/// recompute, sidebar structure) so they cannot drift apart.
enum EditorTiming {
    static let analysisDebounce: Duration = .milliseconds(300)
}

/// Applies deterministic LaTeX/BibTeX token coloring to the editor's text
/// storage. Attribute-only mutations never produce textDidChange callbacks, so
/// rehighlighting cannot recurse or desynchronize the canonical session text.
///
/// A typing pause re-lexes and recolors only the range the edits changed.
@MainActor
final class SyntaxHighlighter {
    private weak var adapter: EditorMacAdapter?
    private var pendingTask: Task<Void, Never>?
    private var dialect: TeXDialect = .latex
    /// Markdown is rendered by the preview, not the LaTeX lexer — `.md` /
    /// `.markdown` documents skip tokenizing and are painted in body color.
    private var lexes = true
    /// Runs of the lexed text; nil for Markdown, which is all body color.
    private var runs: HighlightRuns?
    /// Character edits since the last lex: they start at `start` and end
    /// `tail` units before the end of the text.
    private var edits: (start: Int, tail: Int)?
    /// The colors the text is painted with, by `HighlightRole.rawValue`.
    private var palette: [NSColor] = []
    nonisolated(unsafe) private var observer: NSObjectProtocol?

    deinit { if let observer { NotificationCenter.default.removeObserver(observer) } }

    func attach(to adapter: EditorMacAdapter, fileExtension: String) {
        detach()
        self.adapter = adapter
        let ext = fileExtension.lowercased()
        lexes = ext != "md" && ext != "markdown"
        dialect = ext == "bib" ? .bibtex : .latex
        // Markdown is all prose; TeX limits marks to ProseText; .bib has none.
        if !lexes {
            adapter.spellingAllowed = nil
        } else if dialect == .bibtex {
            adapter.spellingAllowed = { _ in false }
        } else {
            adapter.spellingAllowed = { [weak adapter] range in
                guard let storage = adapter?.textView.textStorage else { return true }
                return EditorAnalysis.shared(for: storage).isProse(range)
            }
        }
        guard let storage = adapter.textView.textStorage else { return }
        // Synchronous: editedRange and changeInLength are only valid while
        // the storage processes the edit.
        observer = NotificationCenter.default.addObserver(forName: NSTextStorage.didProcessEditingNotification,
            object: storage, queue: nil) { [weak self] _ in
            MainActor.assumeIsolated { self?.storageDidProcessEditing() }
        }
        if lexes {
            runs = Self.units(storage, 0..<storage.length).withUnsafeBufferPointer { HighlightRuns($0, dialect: dialect) }
        }
        highlightNow()
    }

    func detach() {
        if let observer { NotificationCenter.default.removeObserver(observer) }
        observer = nil
        adapter?.spellingAllowed = nil
        pendingTask?.cancel()
        runs = nil
        edits = nil
        adapter = nil
    }

    private func storageDidProcessEditing() {
        guard let storage = adapter?.textView.textStorage, storage.editedMask.contains(.editedCharacters) else { return }
        let edited = storage.editedRange
        let tail = storage.length - NSMaxRange(edited)
        edits = (min(edits?.start ?? edited.location, edited.location), min(edits?.tail ?? tail, tail))
        scheduleHighlight()
    }

    private func scheduleHighlight() {
        pendingTask?.cancel()
        pendingTask = Task { @MainActor [weak self] in
            try? await Task.sleep(for: EditorTiming.analysisDebounce)
            guard !Task.isCancelled else { return }
            self?.highlightChanges()
        }
    }

    /// Recolors the whole text, e.g. after an appearance change.
    func highlightNow() {
        palette = []
        highlightChanges()
    }

    /// Re-lexes the edits since the last pass and recolors what changed.
    func highlightChanges() {
        guard let storage = adapter?.textView.textStorage else { return }
        var changed: Range<Int>?
        if let edits {
            self.edits = nil
            changed = runs != nil
                ? runs!.update(editStart: edits.start, unchangedTail: edits.tail, newLength: storage.length) {
                    Self.units(storage, $0)
                }
                : edits.start..<(storage.length - edits.tail)
        }
        // Resolve the palette once per pass instead of a UserDefaults read +
        // hex parse per token.
        let appearance = AppearanceSettings.shared
        let colors: [NSColor] = [.bodyText, .commands, .comments, .braces, .environments, .math, .lineNumbers]
            .map { appearance.color(for: $0) }
        if colors != palette {
            palette = colors
            changed = 0..<storage.length
        }
        guard let changed else { return }
        // One editing batch per 64 K units: TextKit applies a document-wide
        // batch of color runs several times slower.
        for start in stride(from: changed.lowerBound, to: changed.upperBound, by: 65_536) {
            paint(start..<min(start + 65_536, changed.upperBound), in: storage)
        }
    }

    private static func units(_ storage: NSTextStorage, _ range: Range<Int>) -> [UInt16] {
        guard !range.isEmpty else { return [] }
        return [UInt16](unsafeUninitializedCapacity: range.count) { buffer, count in
            (storage.string as NSString).getCharacters(buffer.baseAddress!, range: NSRange(range))
            count = range.count
        }
    }

    /// Writes the runs' colors over `range` (current UTF-16 offsets).
    private func paint(_ range: Range<Int>, in storage: NSTextStorage) {
        guard !range.isEmpty else { return }
        let target = NSRange(range)
        var desired: [(range: NSRange, color: NSColor)] = []
        if let runs {
            var index = runs.runIndex(containing: range.lowerBound)
            while index < runs.runs.count, runs.runs[index].start < range.upperBound {
                let end = index + 1 < runs.runs.count ? runs.runs[index + 1].start : runs.length
                let start = max(runs.runs[index].start, range.lowerBound)
                desired.append((NSRange(location: start, length: min(end, range.upperBound) - start),
                                palette[Int(runs.runs[index].role.rawValue)]))
                index += 1
            }
        } else {
            desired = [(target, palette[Int(HighlightRole.body.rawValue)])]
        }

        // TextKit shifts attributes with edits. Keep correct runs intact:
        // enumerate the current colors once and write only where a desired
        // run disagrees.
        var current: [(range: NSRange, color: NSColor?)] = []
        storage.enumerateAttribute(.foregroundColor, in: target,
            options: .longestEffectiveRangeNotRequired) { value, range, _ in
            current.append((range, value as? NSColor))
        }
        var changes: [(range: NSRange, color: NSColor)] = []
        var cursor = 0
        for run in desired {
            while cursor < current.count, NSMaxRange(current[cursor].range) <= run.range.location {
                cursor += 1
            }
            var index = cursor
            while index < current.count, current[index].range.location < NSMaxRange(run.range) {
                if current[index].color != run.color {
                    let overlap = NSIntersectionRange(current[index].range, run.range)
                    if overlap.length > 0 { changes.append((overlap, run.color)) }
                }
                index += 1
            }
        }
        storage.beginEditing()
        for change in changes {
            storage.addAttribute(.foregroundColor, value: change.color, range: change.range)
        }
        storage.endEditing()
    }
}
