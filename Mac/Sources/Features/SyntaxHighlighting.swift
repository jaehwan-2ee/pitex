import AppKit
import EditorMacAdapter
import LanguageCore

/// A text storage owns one analysis: the lex (colors, fold commands, prose)
/// and line offsets that coloring, folding and spelling share. Each part
/// keeps the extent of the character edits it has not seen and catches up
/// only there when it is next read.
@MainActor
final class EditorAnalysis {
    // Associated directly with NSTextStorage so analysis releases immediately on storage dealloc.
    private static var associationKey: UInt8 = 0
    static func shared(for storage: NSTextStorage) -> EditorAnalysis {
        if let value = objc_getAssociatedObject(storage, &associationKey) as? EditorAnalysis { return value }
        let value = EditorAnalysis(storage)
        objc_setAssociatedObject(storage, &associationKey, value, .OBJC_ASSOCIATION_RETAIN_NONATOMIC)
        return value
    }

    /// Edits not yet applied: they start at `start` and end `tail` units
    /// before the end of the current text.
    struct Edits {
        var start: Int
        var tail: Int
        mutating func add(start: Int, tail: Int) {
            self.start = min(self.start, start)
            self.tail = min(self.tail, tail)
        }
    }

    private weak var storage: NSTextStorage?
    /// Per dialect: .bib files are lexed as .bibtex by the highlighter and
    /// .latex by FoldEngine.
    private var syntaxes: [TeXDialect: (index: TeXSyntaxIndex, edits: Edits?)] = [:]
    private var starts = [0]
    private var startsEdits: Edits?
    /// Length of the text `starts` describes.
    private var startsLength = 0
    /// What the highlighter has not recolored: edits, and ranges a re-lex
    /// rebuilt for whichever reader asked first.
    private var stale: Edits?
    nonisolated(unsafe) private var observer: NSObjectProtocol?

    private init(_ storage: NSTextStorage) {
        self.storage = storage
        starts = Self.lineStarts(storage.string as NSString, in: 0..<storage.length)
        startsLength = storage.length
        // Synchronous: editedRange is only valid while the storage
        // processes the edit.
        observer = NotificationCenter.default.addObserver(forName: NSTextStorage.didProcessEditingNotification,
            object: storage, queue: nil) { [weak self] _ in
            MainActor.assumeIsolated { self?.storageDidProcessEditing() }
        }
    }
    deinit { if let observer { NotificationCenter.default.removeObserver(observer) } }

    private func storageDidProcessEditing() {
        guard let storage, storage.editedMask.contains(.editedCharacters) else { return }
        let edited = storage.editedRange
        let tail = storage.length - NSMaxRange(edited)
        for dialect in syntaxes.keys {
            syntaxes[dialect]!.edits = merged(syntaxes[dialect]!.edits, edited.location, tail)
        }
        startsEdits = merged(startsEdits, edited.location, tail)
        stale = merged(stale, edited.location, tail)
    }

    private func merged(_ edits: Edits?, _ start: Int, _ tail: Int) -> Edits {
        var edits = edits ?? Edits(start: start, tail: tail)
        edits.add(start: start, tail: tail)
        return edits
    }

    /// The lex of the current text, brought up to date.
    func syntax(_ dialect: TeXDialect) -> TeXSyntaxIndex {
        guard let storage else { return [UInt16]().withUnsafeBufferPointer { TeXSyntaxIndex($0, dialect: dialect) } }
        guard var entry = syntaxes.removeValue(forKey: dialect) else {
            let index = Self.units(storage, 0..<storage.length).withUnsafeBufferPointer { TeXSyntaxIndex($0, dialect: dialect) }
            syntaxes[dialect] = (index, nil)
            return index
        }
        if let edits = entry.edits {
            let rebuilt = entry.index.update(editStart: edits.start, unchangedTail: edits.tail, newLength: storage.length) {
                Self.units(storage, $0)
            }
            stale = merged(stale, rebuilt.lowerBound, storage.length - rebuilt.upperBound)
            entry.edits = nil
        }
        syntaxes[dialect] = entry
        return entry.index
    }

    /// Returns the already-built index for `dialect` when it is up to date,
    /// without forcing a re-lex on non-LaTeX files or mid-typing.
    func cachedSyntax(_ dialect: TeXDialect) -> TeXSyntaxIndex? {
        guard let entry = syntaxes[dialect], entry.edits == nil else { return nil }
        return entry.index
    }

    /// The text the highlighter has not recolored since it last asked, or
    /// nil. Read after `syntax(_:)` so it covers that call's re-lex.
    func takeStale() -> Range<Int>? {
        guard let stale, let length = storage?.length else { return nil }
        self.stale = nil
        return stale.start..<max(stale.start, length - stale.tail)
    }

    /// Whether `range` (UTF-16) lies inside one `ProseText` range.
    func isProse(_ range: NSRange) -> Bool {
        syntax(.latex).isProse(range.location..<NSMaxRange(range))
    }

    /// UTF-16 offset of every line's first character ("\n" breaks only).
    var lineStarts: [Int] {
        guard let storage, let edits = startsEdits else { return starts }
        startsEdits = nil
        let length = storage.length
        let oldEnd = startsLength - edits.tail, newEnd = length - edits.tail
        let delta = length - startsLength
        // Lines starting at or before the edit keep their place; ones after
        // its old end move with the text; the edit's own line feeds are new.
        let kept = starts.partitioningIndex { $0 > edits.start }
        let moved = starts.partitioningIndex { $0 > oldEnd }
        let fresh = Self.lineStarts(storage.string as NSString, in: edits.start..<newEnd).dropFirst()
        var updated = Array(starts[..<kept])
        updated.reserveCapacity(starts.count + fresh.count)
        updated.append(contentsOf: fresh)
        updated.append(contentsOf: starts[moved...].lazy.map { $0 + delta })
        starts = updated
        startsLength = length
        return starts
    }

    /// `range.lowerBound`, then the offset after each line feed in `range`.
    private static func lineStarts(_ text: NSString, in range: Range<Int>) -> [Int] {
        var result = [range.lowerBound]
        guard !range.isEmpty else { return result }
        let units = Self.units(text, range)
        for (offset, unit) in units.enumerated() where unit == 10 { result.append(range.lowerBound + offset + 1) }
        return result
    }

    static func units(_ storage: NSTextStorage, _ range: Range<Int>) -> [UInt16] {
        units(storage.string as NSString, range)
    }

    static func units(_ text: NSString, _ range: Range<Int>) -> [UInt16] {
        guard !range.isEmpty else { return [] }
        return [UInt16](unsafeUninitializedCapacity: range.count) { buffer, count in
            text.getCharacters(buffer.baseAddress!, range: NSRange(range))
            count = range.count
        }
    }
}

extension Array where Element == Int {
    /// The first index whose element satisfies `belongs`, which must hold
    /// for a suffix of the (sorted) array.
    func partitioningIndex(where belongs: (Int) -> Bool) -> Int {
        var low = 0, high = count
        while low < high {
            let mid = (low + high) / 2
            if belongs(self[mid]) { high = mid } else { low = mid + 1 }
        }
        return low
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
        // The analysis records each edit; this observer only schedules a pass.
        _ = EditorAnalysis.shared(for: storage)
        observer = NotificationCenter.default.addObserver(forName: NSTextStorage.didProcessEditingNotification,
            object: storage, queue: nil) { [weak self] _ in
            MainActor.assumeIsolated {
                guard let self, self.adapter?.textView.textStorage?.editedMask.contains(.editedCharacters) == true else { return }
                self.scheduleHighlight()
            }
        }
        highlightNow()
    }

    func detach() {
        if let observer { NotificationCenter.default.removeObserver(observer) }
        observer = nil
        adapter?.spellingAllowed = nil
        pendingTask?.cancel()
        adapter = nil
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
        let analysis = EditorAnalysis.shared(for: storage)
        let runs = lexes ? analysis.syntax(dialect) : nil
        var changed = analysis.takeStale()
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
            paint(start..<min(start + 65_536, changed.upperBound), in: storage, runs: runs)
        }
    }

    /// Writes the runs' colors over `range` (current UTF-16 offsets); no
    /// runs paints body color.
    private func paint(_ range: Range<Int>, in storage: NSTextStorage, runs: TeXSyntaxIndex?) {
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
