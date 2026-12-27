import AppKit
import EditorMacAdapter
import LanguageCore
import TexDomain

/// One foldable region: an environment (\begin{X} … \end{X}) or a section
/// command (\section … up to the next same-or-higher-level section). Line
/// indexes are 0-based; `hiddenLines` are the lines collapsed when folded
/// (everything after the header line through the closing line inclusive).
struct FoldRegion {
    var headerLine: Int
    let hiddenLineRange: ClosedRange<Int>
    /// `begin:<environment>` or `section:<command>`.
    let command: String
    /// Stable-ish identity carried across edits: `command|` + the header
    /// line's trimmed content, so reopening the same header restores the
    /// fold even when offsets shift. Filled in only for folded regions.
    var signature = ""
    var folded = false
    /// UTF-16 offset of the header's command. While folded, edits move it,
    /// and one that replaces the command clears it.
    var headerStart: Int?
}

/// Computes fold regions and collapses their lines by driving the layout
/// manager: a delegate method zeroes hidden lines' fragment heights and the
/// glyphs are marked not-shown so nothing renders in the gap. Mirrors the
/// reference editor's fold triangle → chip behaviour.
@MainActor
final class FoldEngine: NSObject, NSLayoutManagerDelegate {
    private weak var textView: NSTextView?
    private(set) var regions: [FoldRegion] = []
    private var lineStarts: [Int] = []
    /// Line indexes whose fragments collapse to zero height.
    private var hiddenLines = IndexSet()
    /// Snapshot read by the nonisolated layout-manager delegate. Layout for
    /// this text view only ever runs on the main thread, so the unsafe
    /// storage is never contended — it exists purely to satisfy the
    /// delegate's isolation requirement without unsafe-sendable boxing.
    private struct LayoutState: Sendable {
        var lineStarts: [Int] = []
        var hiddenLines = IndexSet()
    }
    nonisolated(unsafe) private var layoutState = LayoutState()
    /// Called whenever regions or fold state change so chrome (gutter
    /// triangles, fold chips) can redraw.
    var onChange: (@MainActor () -> Void)?
    /// When false all regions are reported unfolded and no lines hide.
    var isEnabled = true {
        didSet {
            guard isEnabled != oldValue else { return }
            if isEnabled {
                recompute()
            } else {
                for index in regions.indices { regions[index].folded = false }
                applyFolds()
                onChange?()
            }
        }
    }
    nonisolated(unsafe) private var observer: NSObjectProtocol?
    nonisolated(unsafe) private var storageObserver: NSObjectProtocol?
    /// Recompute after a typing pause, sharing the highlighter cadence.
    private var recomputeTask: Task<Void, Never>?
    /// Hidden character ranges and text length at the last `applyFolds`, to
    /// tell an edit that only shifted the folds from one that changed them.
    private var appliedHiddenRanges: [NSRange] = []
    private var appliedLength = 0
    /// Characters edited since the last `applyFolds`, in current offsets.
    private var editedSinceApply: NSRange?

    func attach(to textView: NSTextView) {
        self.textView = textView
        textView.layoutManager?.delegate = self
        if let storage = textView.textStorage {
            storageObserver = NotificationCenter.default.addObserver(
                forName: NSTextStorage.didProcessEditingNotification,
                object: storage,
                queue: nil
            ) { [weak self] _ in
                MainActor.assumeIsolated {
                    guard let self, let storage = self.textView?.textStorage,
                          storage.editedMask.contains(.editedCharacters) else { return }
                    self.noteEdit(storage.editedRange, changeInLength: storage.changeInLength, length: storage.length)
                }
            }
        }
        observer = NotificationCenter.default.addObserver(
            forName: NSText.didChangeNotification,
            object: textView,
            queue: .main
        ) { [weak self] _ in
            MainActor.assumeIsolated {
                guard let self, self.isEnabled else { return }
                self.revealEditedLines()
                self.recomputeTask?.cancel()
                self.recomputeTask = Task { @MainActor [weak self] in
                    try? await Task.sleep(for: EditorTiming.analysisDebounce)
                    guard !Task.isCancelled else { return }
                    self?.recompute()
                }
            }
        }
        recompute()
        // A background tab's editor comes back with the folds it left with,
        // matched by signature since its text may have changed meanwhile.
        if let parked = Self.parkedFolds.object(forKey: textView) {
            Self.parkedFolds.removeObject(forKey: textView)
            carryFolds(from: parked.regions, into: &regions)
            if regions.contains(where: \.folded) { applyFolds() }
        }
    }

    private final class ParkedFolds {
        let regions: [FoldRegion]
        init(_ regions: [FoldRegion]) { self.regions = regions }
    }

    /// Folded regions of text views that are not mounted, such as a
    /// background tab's editor; weak keys drop a closed tab's entry.
    private static let parkedFolds = NSMapTable<NSTextView, ParkedFolds>.weakToStrongObjects()

    func detach() {
        recomputeTask?.cancel()
        recomputeTask = nil
        if let textView {
            // Disk and agent changes reach a background tab unseen: its offsets mean nothing then.
            // Keep all regions (not just folded ones) so carryFoldState sees the true command counts.
            if regions.contains(where: \.folded) {
                let parked = regions.map { region in
                    var region = region
                    region.headerStart = nil
                    return region
                }
                Self.parkedFolds.setObject(ParkedFolds(parked), forKey: textView)
            } else {
                Self.parkedFolds.removeObject(forKey: textView)
            }
        }
        if let observer { NotificationCenter.default.removeObserver(observer) }
        observer = nil
        if let storageObserver { NotificationCenter.default.removeObserver(storageObserver) }
        storageObserver = nil
        appliedHiddenRanges = []
        editedSinceApply = nil
        // Unhide everything before relinquishing the delegate so no stale
        // zero-height fragments remain.
        if let layoutManager = textView?.layoutManager {
            clearHiddenGlyphs(layoutManager: layoutManager)
        }
        hiddenLines = []
        hasFoldedRegions = false
        layoutState = LayoutState()
        textView?.layoutManager?.delegate = nil
        textView = nil
    }

    // MARK: - Region discovery

    /// Re-reads the foldable regions from the shared lex. Folded state is
    /// carried over 1-to-1 per signature (see `carryFoldState`) so folding
    /// one `\begin{equation}` never folds another identical environment.
    func recompute() {
        guard isEnabled, let textView, let storage = textView.textStorage else { return }
        let analysis = EditorAnalysis.shared(for: storage)
        let previousRegions = regions
        lineStarts = analysis.lineStarts
        var nextRegions = Self.findRegions(lineStarts: lineStarts, outline: analysis.syntax(.latex).outline)
        if previousRegions.contains(where: \.folded) { carryFolds(from: previousRegions, into: &nextRegions) }
        regions = nextRegions
        applyFolds()
        onChange?()
    }

    /// `carryFoldState` with each header on the line it has now.
    private func carryFolds(from previous: [FoldRegion], into next: inout [FoldRegion]) {
        let moved = previous.map { region in
            var region = region
            if let start = region.headerStart { region.headerLine = lineStarts.partitioningIndex { $0 > start } - 1 }
            return region
        }
        Self.carryFoldState(previous: moved, into: &next, signatureOf: { [self] region in self.signature(of: region) })
    }

    /// Carries folded state from `previous` into `next` 1-to-1 per signature:
    /// a header the edits moved is on its own line, so a block typed above
    /// takes no fold over. Where the edits replaced the header, as in a
    /// reformatted text, each occurrence keeps its own fold bit when the
    /// count is unchanged; else each folded region matches at most one
    /// unmatched new region with the nearest header line.
    static func carryFoldState(
        previous: [FoldRegion],
        into next: inout [FoldRegion],
        signatureOf: (FoldRegion) -> String
    ) {
        let foldedCommands = Set(previous.filter(\.folded).map(\.command))
        guard !foldedCommands.isEmpty else { return }
        var oldCountByCommand: [String: Int] = [:]
        for region in previous where foldedCommands.contains(region.command) {
            oldCountByCommand[region.command, default: 0] += 1
        }
        var newCountByCommand: [String: Int] = [:]
        for region in next where foldedCommands.contains(region.command) {
            newCountByCommand[region.command, default: 0] += 1
        }
        var oldBySig: [String: [FoldRegion]] = [:]
        for region in previous where foldedCommands.contains(region.command) && !region.signature.isEmpty {
            oldBySig[region.signature, default: []].append(region)
        }
        var newBySig: [String: [Int]] = [:]
        for index in next.indices where foldedCommands.contains(next[index].command) {
            let sig = signatureOf(next[index])
            if oldBySig[sig] != nil {
                newBySig[sig, default: []].append(index)
            }
        }
        for (sig, oldList) in oldBySig {
            guard let newIndices = newBySig[sig] else { continue }
            for (occurrence, oldRegion) in oldList.enumerated() where oldRegion.folded {
                let match: Int?
                if oldRegion.headerStart != nil {
                    match = newIndices.first { next[$0].headerLine == oldRegion.headerLine }
                } else if oldCountByCommand[oldRegion.command] != newCountByCommand[oldRegion.command] {
                    match = nil
                } else if oldList.count == newIndices.count {
                    match = newIndices[occurrence]
                } else {
                    match = newIndices.filter { !next[$0].folded }.min {
                        abs(next[$0].headerLine - oldRegion.headerLine) < abs(next[$1].headerLine - oldRegion.headerLine)
                    }
                }
                guard let index = match else { continue }
                next[index].signature = sig
                next[index].folded = true
            }
        }
    }

    private func signature(of region: FoldRegion) -> String {
        guard let text = textView?.string as NSString? else { return region.command + "|" }
        return Self.signature(of: region, in: text, lineStarts: lineStarts)
    }

    static func signature(of region: FoldRegion, in text: NSString, lineStarts: [Int]) -> String {
        guard region.headerLine >= 0, region.headerLine < lineStarts.count,
              lineStarts[region.headerLine] <= text.length else { return region.command + "|" }
        let range = Self.lineRange(region.headerLine, starts: lineStarts, length: text.length)
        return region.command + "|" + text.substring(with: range).trimmingCharacters(in: .whitespacesAndNewlines)
    }

    /// TeX lines (`TeXLineEnd`), the numbering the gutter and jumps use.
    static func computeLineStarts(_ text: NSString) -> [Int] {
        var units = [unichar](repeating: 0, count: text.length)
        text.getCharacters(&units, range: NSRange(location: 0, length: text.length))
        return TeXLineEnd.lineStarts(units)
    }

    /// Line `line` with its break, by TeX lines rather than NSString.lineRange,
    /// which also breaks at U+2028, U+2029 and U+0085.
    static func lineRange(_ line: Int, starts: [Int], length: Int) -> NSRange {
        let start = min(starts[line], length)
        let end = line + 1 < starts.count ? min(starts[line + 1], length) : length
        return NSRange(location: start, length: end - start)
    }

    /// Pairs \begin{X}/\end{X} by name and folds section commands through
    /// the line before the next same-level-or-higher one.
    static func findRegions(lineStarts: [Int], outline: [TeXSyntaxIndex.OutlineMark]) -> [FoldRegion] {
        let sectionNames = ["part", "chapter", "section", "subsection", "subsubsection", "paragraph"]
        var regions: [FoldRegion] = []
        var environments: [(name: String, headerLine: Int, start: Int)] = []
        var openSections: [(level: Int, headerLine: Int, start: Int)] = []

        func closeSections(atOrAbove level: Int, endLine: Int) {
            while let last = openSections.last, last.level >= level {
                if last.headerLine < endLine - 1 {
                    regions.append(FoldRegion(headerLine: last.headerLine,
                                              hiddenLineRange: (last.headerLine + 1)...(endLine - 1),
                                              command: "section:" + sectionNames[last.level], headerStart: last.start))
                }
                openSections.removeLast()
            }
        }

        for mark in outline {
            let line = lineStarts.partitioningIndex { $0 > mark.start } - 1
            switch mark.kind {
            case .begin(let name):
                environments.append((name, line, mark.start))
            case .end(let name):
                guard let match = environments.lastIndex(where: { $0.name == name }) else { continue }
                let entry = environments.remove(at: match)
                if entry.headerLine < line - 1 {
                    regions.append(FoldRegion(headerLine: entry.headerLine, hiddenLineRange: (entry.headerLine + 1)...line,
                                              command: "begin:" + name, headerStart: entry.start))
                }
            case .section(let level):
                closeSections(atOrAbove: level, endLine: line)
                openSections.append((level, line, mark.start))
            }
        }
        closeSections(atOrAbove: -1, endLine: lineStarts.count)
        return regions.sorted { $0.headerLine < $1.headerLine }
    }

    // MARK: - Folding

    private(set) var hasFoldedRegions = false

    private func regionIndex(atLine line: Int) -> Int? {
        var lo = 0, hi = regions.count
        while lo < hi {
            let mid = lo + (hi - lo) / 2
            if regions[mid].headerLine < line { lo = mid + 1 } else { hi = mid }
        }
        guard lo < regions.count, regions[lo].headerLine == line else { return nil }
        return lo
    }

    func region(atLine line: Int) -> FoldRegion? {
        regionIndex(atLine: line).map { regions[$0] }
    }

    /// True when `line` is currently collapsed inside a folded region — the
    /// gutter uses this to skip drawing numbers for hidden rows.
    func isLineHidden(_ line: Int) -> Bool { hiddenLines.contains(line) }

    /// `line` with its break, in UTF-16 units of a text `length` long.
    func lineRange(_ line: Int, length: Int) -> NSRange {
        Self.lineRange(line, starts: lineStarts, length: length)
    }

    /// UTF-16 offset of the first character of `line`, or -1 when out of range.
    func lineStart(for line: Int) -> Int {
        guard line >= 0, line < lineStarts.count else { return -1 }
        return lineStarts[line]
    }

    /// A fold command inside the recompute debounce: signature reads need
    /// regions and line starts that match the current text.
    private func recomputeIfStale() {
        if recomputeTask != nil
            || (textView?.textStorage.map { EditorAnalysis.shared(for: $0).lineStarts != lineStarts } ?? false) {
            recomputeTask?.cancel()
            recomputeTask = nil
            recompute()
        }
    }

    func toggle(atLine line: Int) {
        recomputeIfStale()
        guard let index = regionIndex(atLine: line) else { return }
        regions[index].folded.toggle()
        if regions[index].folded {
            regions[index].signature = signature(of: regions[index])
        } else {
            regions[index].signature = ""
        }
        applyFolds()
        onChange?()
        if regions[index].folded { moveSelectionOutOfHiddenLines() }
    }

    /// The fold header for a caret on `line`: a region starting there, else
    /// the innermost region whose hidden lines contain it.
    static func headerLine(forCaretLine line: Int, in regions: [FoldRegion]) -> Int? {
        if regions.contains(where: { $0.headerLine == line }) { return line }
        return regions.filter { $0.hiddenLineRange.contains(line) }.map(\.headerLine).max()
    }

    /// Edit ▸ Toggle Fold: folds or unfolds the region at the caret and
    /// tells VoiceOver which way it went.
    func toggleAtCaret() {
        guard isEnabled, let textView else { return }
        if let storage = textView.textStorage, EditorAnalysis.shared(for: storage).lineStarts != lineStarts {
            recompute()
        }
        let caret = textView.selectedRange().location
        let line = max(0, (lineStarts.lastIndex { $0 <= caret }) ?? 0)
        guard let header = Self.headerLine(forCaretLine: line, in: regions) else { return }
        toggle(atLine: header)
        let folded = region(atLine: header)?.folded ?? false
        if folded {
            textView.setSelectedRange(NSRange(location: lineStart(for: header), length: 0))
        }
        NSAccessibility.post(element: textView, notification: .announcementRequested, userInfo: [
            .announcement: String(format: String(localized: folded ? "accessibility.folded" : "accessibility.unfolded"), "\(header + 1)"),
            .priority: NSAccessibilityPriorityLevel.high.rawValue,
        ])
    }

    /// The lines `range` touches, or nil before the first line start.
    private func lines(of range: NSRange) -> ClosedRange<Int>? {
        let first = lineStarts.partitioningIndex { $0 > range.location } - 1
        let lastOffset = range.length > 0 ? max(range.location, NSMaxRange(range) - 1) : range.location
        let last = lineStarts.partitioningIndex { $0 > lastOffset } - 1
        return first >= 0 ? first...max(first, last) : nil
    }

    /// True when any line touched by `range` is currently folded away.
    func hidesRange(_ range: NSRange) -> Bool {
        guard !hiddenLines.isEmpty, !lineStarts.isEmpty else { return false }
        return lines(of: range)?.contains(where: { hiddenLines.contains($0) }) ?? false
    }

    /// Unfolds every folded region, nested ones included, whose hidden lines
    /// touch one of `ranges`; other regions stay folded.
    func reveal(_ ranges: [NSRange]) {
        guard isEnabled, hasFoldedRegions else { return }
        recomputeIfStale()
        let touched = ranges.filter(hidesRange).compactMap(lines(of:))
        guard !touched.isEmpty else { return }
        for index in regions.indices where regions[index].folded
            && touched.contains(where: { $0.overlaps(regions[index].hiddenLineRange) }) {
            regions[index].folded = false
        }
        applyFolds()
        onChange?()
    }

    /// Backspace at the start of the line below a folded block pulls that line into the hidden ones:
    /// the block opens, so the text and the caret stay in view.
    private func revealEditedLines() {
        guard hasFoldedRegions, let textView else { return }
        let text = textView.string as NSString
        let carets = textView.selectedRanges.map { NSRange(location: $0.rangeValue.location, length: 0) }
        // The text before the edited line did not move, so the line starts of the last pass still place it.
        guard carets.contains(where: { hidesRange(NSRange(location: text.lineRange(for: $0).location, length: 0)) }) else { return }
        reveal(carets)
    }

    /// Fold All / Unfold All, nested regions included.
    func setAllFolded(_ folded: Bool) {
        guard isEnabled, textView != nil else { return }
        recomputeIfStale()
        for index in regions.indices {
            regions[index].folded = folded
            if folded { regions[index].signature = signature(of: regions[index]) }
        }
        applyFolds()
        onChange?()
        moveSelectionOutOfHiddenLines()
    }

    /// A caret or selection that touches hidden text collapses to the nearest
    /// visible line at or above the selection start, so typing never lands in
    /// collapsed text.
    private func moveSelectionOutOfHiddenLines() {
        guard let textView else { return }
        let selection = textView.selectedRange()
        guard hidesRange(selection) else { return }
        var line = max(0, lineStarts.partitioningIndex { $0 > selection.location } - 1)
        while line > 0 && hiddenLines.contains(line) { line -= 1 }
        textView.setSelectedRange(NSRange(location: lineStarts[line], length: 0))
        textView.scrollRangeToVisible(textView.selectedRange())
    }

    /// Unfolds any folded region whose header line is `line` (chip click).
    func unfold(atLine line: Int) {
        guard let first = regionIndex(atLine: line) else { return }
        var changed = false
        var index = first
        while index < regions.count, regions[index].headerLine == line {
            if regions[index].folded {
                regions[index].folded = false
                changed = true
            }
            index += 1
        }
        guard changed else { return }
        applyFolds()
        onChange?()
    }

    /// Re-derives the hidden line set and glyph visibility from `regions`.
    /// Call after any whole-storage attribute edit, which regenerates glyphs.
    func applyFolds() {
        guard let textView, let layoutManager = textView.layoutManager,
              let container = textView.textContainer else { return }
        var lines = IndexSet()
        var hiddenCharRanges: [NSRange] = []
        var anyFolded = false
        for region in regions where region.folded {
            anyFolded = true
            guard region.headerLine + 1 < lineStarts.count else { continue }
            let first = lineStarts[region.hiddenLineRange.lowerBound]
            let lastLine = min(region.hiddenLineRange.upperBound, lineStarts.count - 1)
            let limit = (textView.string as NSString).length
            let end = lastLine + 1 < lineStarts.count ? lineStarts[lastLine + 1] : limit
            guard let range = EditorMacAdapter.clampedCharacterRange(start: first, end: end, limit: limit) else { continue }
            hiddenCharRanges.append(range)
            for line in region.hiddenLineRange.lowerBound...min(region.hiddenLineRange.upperBound, lineStarts.count - 1) {
                lines.insert(line)
            }
        }
        hasFoldedRegions = anyFolded
        let length = (textView.string as NSString).length
        let edited = editedSinceApply
        editedSinceApply = nil
        defer {
            appliedHiddenRanges = hiddenCharRanges
            appliedLength = length
        }
        if lines == hiddenLines && lines.isEmpty { return }
        hiddenLines = lines
        layoutState = LayoutState(lineStarts: lineStarts, hiddenLines: lines)
        // Typing below the last fold, with every fold where it was: the hidden
        // glyphs and the layout above the edit are untouched, and a stale line
        // start below the folds still names a line after every hidden one, so
        // nothing needs laying out or marking. Any other change lays out the
        // whole text before the hidden glyphs are marked. Laying out less
        // typesets fewer paragraphs than a full pass, and TextKit shapes ZWJ
        // emoji clusters anew on each pass: the glyphs differ, and on macOS 27
        // so do the line fragments (fold-layout check).
        let lastHiddenEnd = hiddenCharRanges.map(NSMaxRange).max() ?? 0
        if let edited, Self.foldsOnlyShifted(from: appliedHiddenRanges, to: hiddenCharRanges, lengthDelta: length - appliedLength) {
            let at = NSRange(location: min(max(edited.location, 0), length), length: 0)
            if (textView.string as NSString).lineRange(for: at).location >= lastHiddenEnd { return }
        }
        // Rebuild layout so the delegate's zero-height fragments apply.
        layoutManager.invalidateLayout(
            forCharacterRange: NSRange(location: 0, length: length),
            actualCharacterRange: nil
        )
        layoutManager.ensureLayout(for: container)
        markHidden(hiddenCharRanges, in: layoutManager, textView)
    }

    /// Marks the hidden glyphs not-shown so they do not paint; an edit or a
    /// whole-storage attribute change regenerates glyphs without the flag.
    private func markHidden(_ ranges: [NSRange], in layoutManager: NSLayoutManager, _ textView: NSTextView) {
        for range in ranges {
            let glyphs = layoutManager.glyphRange(forCharacterRange: range, actualCharacterRange: nil)
            for glyph in glyphs.location..<NSMaxRange(glyphs) {
                layoutManager.setNotShownAttribute(true, forGlyphAt: glyph)
            }
            layoutManager.invalidateDisplay(forGlyphRange: glyphs)
        }
        textView.needsDisplay = true
    }

    /// True when `new` hides the same text as `old`: the same count and
    /// lengths, each range in place or moved by the edit's length change.
    static func foldsOnlyShifted(from old: [NSRange], to new: [NSRange], lengthDelta: Int) -> Bool {
        guard old.count == new.count, !old.isEmpty else { return false }
        return zip(old, new).allSatisfy { before, after in
            before.length == after.length
                && (before.location == after.location || before.location + lengthDelta == after.location)
        }
    }

    /// Folds `range` (post-edit offsets) into the edits since the last apply,
    /// moving the earlier span and the folded headers by the edit's length change.
    private func noteEdit(_ range: NSRange, changeInLength delta: Int, length: Int) {
        guard range.location != NSNotFound else { return }
        for index in regions.indices where regions[index].folded {
            regions[index].headerStart = regions[index].headerStart
                .flatMap { EditorText.offset($0, afterEdit: range, changeInLength: delta) }
        }
        guard let previous = editedSinceApply else {
            editedSinceApply = range
            return
        }
        let editStart = range.location
        let previousEnd = NSMaxRange(previous)
        let shiftedStart = previous.location >= editStart ? previous.location + delta : previous.location
        let shiftedEnd = previousEnd >= editStart ? previousEnd + delta : previousEnd
        let start = max(0, min(shiftedStart, editStart))
        let end = min(length, max(shiftedEnd, NSMaxRange(range)))
        editedSinceApply = NSRange(location: start, length: max(0, end - start))
    }

    private func clearHiddenGlyphs(layoutManager: NSLayoutManager) {
        guard let textView else { return }
        let text = textView.string as NSString
        var lines = IndexSet()
        for region in regions where region.folded {
            for line in region.hiddenLineRange.lowerBound...min(region.hiddenLineRange.upperBound, lineStarts.count - 1) {
                lines.insert(line)
            }
        }
        guard !lines.isEmpty else { return }
        for line in lines {
            let start = lineStarts[line]
            let end = line + 1 < lineStarts.count ? lineStarts[line + 1] : text.length
            guard let range = EditorMacAdapter.clampedCharacterRange(start: start, end: end, limit: text.length) else { continue }
            let glyphs = layoutManager.glyphRange(
                forCharacterRange: range,
                actualCharacterRange: nil
            )
            for glyph in glyphs.location..<NSMaxRange(glyphs) {
                layoutManager.setNotShownAttribute(false, forGlyphAt: glyph)
            }
        }
    }

    // MARK: - NSLayoutManagerDelegate

    /// Collapses hidden lines' fragments to zero height; returns true so the
    /// manager adopts the adjusted rects. Reads only the value-type snapshot,
    /// so it is safe under the delegate's nonisolated requirement.
    nonisolated func layoutManager(
        _ layoutManager: NSLayoutManager,
        shouldSetLineFragmentRect lineFragmentRect: UnsafeMutablePointer<NSRect>,
        lineFragmentUsedRect: UnsafeMutablePointer<NSRect>,
        baselineOffset: UnsafeMutablePointer<CGFloat>,
        in textContainer: NSTextContainer,
        forGlyphRange glyphRange: NSRange
    ) -> Bool {
        let state = layoutState
        let starts = state.lineStarts
        guard !starts.isEmpty, !state.hiddenLines.isEmpty else { return false }
        let charIndex = layoutManager.characterIndexForGlyph(at: glyphRange.location)
        var lo = 0, hi = starts.count - 1
        while lo < hi {
            let mid = (lo + hi + 1) / 2
            if starts[mid] <= charIndex { lo = mid } else { hi = mid - 1 }
        }
        guard state.hiddenLines.contains(lo) else { return false }
        lineFragmentRect.pointee.size.height = 0
        lineFragmentUsedRect.pointee.size.height = 0
        return true
    }
}

/// Paints the reference editor's translucent wash behind the bracket at the
/// cursor and its match. Uses layout-manager temporary attributes: the same
/// `.backgroundColor` wash without an NSTextStorage edit, so caret moves don't
/// post didProcessEditing (minimap rebuild, glyph/layout invalidation) and can
/// never disturb FoldEngine's not-shown flags. The syntax highlighter only
/// rewrites `.foregroundColor`, so highlight passes do not erase the match.
@MainActor
final class BracketMatcher {
    private weak var adapter: EditorMacAdapter?
    private var appliedRanges: [NSRange] = []
    nonisolated(unsafe) private var observer: NSObjectProtocol?

    func attach(to adapter: EditorMacAdapter) {
        self.adapter = adapter
        adapter.onSelectionDidChange = { [weak self] in self?.update() }
        observer = NotificationCenter.default.addObserver(
            forName: NSText.didChangeNotification,
            object: adapter.textView,
            queue: .main
        ) { [weak self] _ in
            Task { @MainActor in self?.update() }
        }
    }

    func detach() {
        if let observer { NotificationCenter.default.removeObserver(observer) }
        observer = nil
        clear()
        adapter = nil
    }

    func update() {
        clear()
        guard let textView = adapter?.textView else { return }
        let text = textView.string as NSString
        let cursor = textView.selectedRange().location
        if let storage = textView.textStorage,
           let (open, close) = EditorAnalysis.shared(for: storage)
               .cachedSyntax(.latex)?
               .matchingEnvironmentPair(in: textView.string, at: cursor) {
            paint([
                NSRange(location: open.lowerBound, length: open.count),
                NSRange(location: close.lowerBound, length: close.count),
            ])
            return
        }
        // Prefer the bracket immediately before the cursor; otherwise take
        // the one under the cursor.
        let brackets: Set<unichar> = [0x7B, 0x5B, 0x28, 0x7D, 0x5D, 0x29]
        var anchor: Int?
        if cursor > 0, brackets.contains(text.character(at: cursor - 1)) {
            anchor = cursor - 1
        } else if cursor < text.length, brackets.contains(text.character(at: cursor)) {
            anchor = cursor
        }
        guard let bracket = anchor else { return }
        guard let match = Self.findMatch(in: text, at: bracket) else { return }
        paint([NSRange(location: bracket, length: 1), NSRange(location: match, length: 1)])
    }

    /// UTF-16 units either direction may scan from the anchor — caret moves
    /// must not walk a whole document chasing an unmatched bracket.
    private static let maxMatchDistance = 20_000

    /// The partner of the bracket at `location` within `maxMatchDistance`
    /// either way, as TeX reads the source: brackets in comments and in
    /// `\verb`/`\lstinline` text pair only within their own span.
    private static func findMatch(in text: NSString, at location: Int) -> Int? {
        let start = max(0, location - maxMatchDistance)
        let lineStart = text.lineRange(for: NSRange(location: start, length: 0)).location
        // shortcut: on a line longer than the reach, a comment or literal
        // opened before the window is not seen; scan from the line start if that matters.
        let low = start - lineStart <= maxMatchDistance ? lineStart : start
        let window = NSRange(location: low, length: min(text.length, location + maxMatchDistance + 1) - low)
        var units = [unichar](repeating: 0, count: window.length)
        text.getCharacters(&units, range: window)
        return TeXBrackets.partner(in: units, at: location - low).map { $0 + low }
    }

    private func paint(_ ranges: [NSRange]) {
        guard let layoutManager = adapter?.textView.layoutManager else { return }
        let color = AppearanceSettings.shared.color(for: .bracketMatch)
        for range in ranges {
            layoutManager.addTemporaryAttribute(.backgroundColor, value: color, forCharacterRange: range)
        }
        appliedRanges = ranges
    }

    private func clear() {
        guard let textView = adapter?.textView, let layoutManager = textView.layoutManager,
              !appliedRanges.isEmpty else { return }
        let length = (textView.string as NSString).length
        for range in appliedRanges where NSMaxRange(range) <= length {
            layoutManager.removeTemporaryAttribute(.backgroundColor, forCharacterRange: range)
        }
        appliedRanges = []
    }
}

/// Draws the small "…" chip at the end of a folded header line and handles
/// clicks to unfold — the reference editor's folded-region affordance.
final class FoldChipOverlayView: NSView {
    weak var engine: FoldEngine?
    private weak var textView: NSTextView?
    private weak var scrollView: NSScrollView?
    /// Chip rects in overlay coordinates, rebuilt each draw for hit-testing.
    private var chipRects: [(rect: NSRect, headerLine: Int)] = []
    nonisolated(unsafe) private var observers: [NSObjectProtocol] = []

    /// Top-down coordinates matching the text view's document space so chip
    /// rects and text land on their folded header lines.
    override var isFlipped: Bool { true }

    init(textView: NSTextView, scrollView: NSScrollView, engine: FoldEngine) {
        self.textView = textView
        self.scrollView = scrollView
        self.engine = engine
        super.init(frame: .zero)
        clipsToBounds = true
        autoresizingMask = [.width, .height]
        scrollView.contentView.postsFrameChangedNotifications = true
        observers.append(NotificationCenter.default.addObserver(
            forName: NSText.didChangeNotification, object: textView, queue: .main
        ) { [weak self] _ in self?.needsDisplay = true })
        observers.append(NotificationCenter.default.addObserver(
            forName: NSView.boundsDidChangeNotification, object: scrollView.contentView, queue: .main
        ) { [weak self] _ in self?.needsDisplay = true })
        observers.append(NotificationCenter.default.addObserver(
            forName: NSView.frameDidChangeNotification, object: scrollView.contentView, queue: .main
        ) { [weak self] _ in self?.reposition() })
        reposition()
    }

    required init?(coder: NSCoder) { nil }

    deinit { observers.forEach { NotificationCenter.default.removeObserver($0) } }

    /// Covers the document viewport; `hitTest` limits interaction to chips.
    func reposition() {
        guard let scrollView else { return }
        frame = scrollView.editorOverlayViewport()
        needsDisplay = true
    }

    override func hitTest(_ point: NSPoint) -> NSView? {
        let local = convert(point, from: superview)
        guard bounds.contains(local) else { return nil }
        for chip in chipRects where chip.rect.contains(local) { return self }
        return nil
    }

    override func mouseDown(with event: NSEvent) {
        let point = convert(event.locationInWindow, from: nil)
        for chip in chipRects where chip.rect.contains(point) {
            engine?.unfold(atLine: chip.headerLine)
            return
        }
    }

    /// Each "…" chip is a VoiceOver button that unfolds its region.
    override func accessibilityChildren() -> [Any]? {
        guard let engine else { return [] }
        return chipRects.compactMap { chip in
            guard let region = engine.region(atLine: chip.headerLine) else { return nil }
            let count = region.hiddenLineRange.count
            return OverlayAccessibilityElement.button(
                in: self, rect: chip.rect,
                label: String(format: String(localized: "accessibility.fold.chip"), "\(chip.headerLine + 1)", "\(count)")
            ) { [weak engine] in engine?.unfold(atLine: chip.headerLine) }
        }
    }

    override func draw(_ dirtyRect: NSRect) {
        guard let engine, let textView,
              let layoutManager = textView.layoutManager,
              let container = textView.textContainer else { return }
        chipRects = []
        guard engine.hasFoldedRegions else { return }
        let accent = AppearanceSettings.shared.color(for: .foldAccent)
        let inset = textView.textContainerInset
        let text = textView.string as NSString
        let font = textView.font ?? NSFont.monospacedSystemFont(ofSize: 13, weight: .regular)
        let chipText = " ⋯ " as NSString
        let attrs: [NSAttributedString.Key: Any] = [
            .font: NSFont.monospacedSystemFont(ofSize: max(font.pointSize - 2, 9), weight: .medium),
            .foregroundColor: accent,
        ]
        let chipSize = chipText.size(withAttributes: attrs)
        let chipHeight = chipSize.height + 4
        let visibleContainerRect = textView.visibleRect.offsetBy(dx: -inset.width, dy: -inset.height)
        let visibleGlyphs = layoutManager.glyphRange(forBoundingRect: visibleContainerRect, in: container)
        let visibleChars = layoutManager.characterRange(forGlyphRange: visibleGlyphs, actualGlyphRange: nil)
        let minVisibleChar = text.length > 0
            ? text.lineRange(for: NSRange(location: min(visibleChars.location, text.length), length: 0)).location
            : 0
        let maxVisibleChar = NSMaxRange(visibleChars)

        // A folded region inside another folded one has no visible header.
        for region in engine.regions where region.folded && !engine.isLineHidden(region.headerLine) {
            let headerStart = engine.lineStart(for: region.headerLine)
            guard headerStart >= 0, headerStart < text.length else { continue }
            guard headerStart >= minVisibleChar, headerStart <= maxVisibleChar else { continue }
            let headerRange = engine.lineRange(region.headerLine, length: text.length)
            let glyphs = layoutManager.glyphRange(forCharacterRange: headerRange, actualCharacterRange: nil)
            guard glyphs.length > 0 else { continue }
            let used = layoutManager.boundingRect(forGlyphRange: glyphs, in: container)
            // Chip sits just after the line's last glyph.
            var lastX = used.minX
            for glyph in glyphs.location..<NSMaxRange(glyphs) {
                let rect = layoutManager.boundingRect(forGlyphRange: NSRange(location: glyph, length: 1), in: container)
                if rect.maxX > lastX { lastX = rect.maxX }
            }
            let originInView = NSPoint(
                x: lastX + inset.width + 6,
                y: used.minY + inset.height + (used.height - chipHeight) / 2
            )
            let rect = NSRect(
                origin: convert(originInView, from: textView),
                size: NSSize(width: chipSize.width + 4, height: chipHeight)
            )
            chipRects.append((rect, region.headerLine))
            guard rect.intersects(dirtyRect) else { continue }
            accent.withAlphaComponent(0.18).setFill()
            NSBezierPath(roundedRect: rect, xRadius: 3, yRadius: 3).fill()
            accent.withAlphaComponent(0.8).setStroke()
            NSBezierPath(roundedRect: rect.insetBy(dx: 0.5, dy: 0.5), xRadius: 3, yRadius: 3).stroke()
            chipText.draw(
                at: NSPoint(x: rect.minX + 2, y: rect.minY + 2),
                withAttributes: attrs
            )
        }
    }
}

/// A VoiceOver element standing in for something an overlay only draws:
/// a fold triangle, an issue dot, a fold chip.
final class OverlayAccessibilityElement: NSAccessibilityElement {
    private var onPress: (() -> Void)?

    static func button(in view: NSView, rect: NSRect, label: String, role: NSAccessibility.Role = .button,
                       disclosed: Bool? = nil, onPress: (() -> Void)?) -> OverlayAccessibilityElement {
        let element = OverlayAccessibilityElement()
        element.setAccessibilityRole(role)
        element.setAccessibilityLabel(label)
        if role == .staticText { element.setAccessibilityValue(label) }
        if let disclosed { element.setAccessibilityDisclosed(disclosed) }
        element.setAccessibilityParent(view)
        element.setAccessibilityFrame(NSAccessibility.screenRect(fromView: view, rect: rect))
        element.onPress = onPress
        return element
    }

    override func isAccessibilitySelectorAllowed(_ selector: Selector) -> Bool {
        if selector == #selector(accessibilityPerformPress) { return onPress != nil }
        return super.isAccessibilitySelectorAllowed(selector)
    }

    override func accessibilityPerformPress() -> Bool {
        guard let onPress else { return false }
        onPress()
        return true
    }
}
