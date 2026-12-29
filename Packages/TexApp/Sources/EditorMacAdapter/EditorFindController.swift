import Foundation

/// Find matches are sorted and do not overlap, so lookups bisect them and a
/// selection change repaints only the ranges whose color can change.
enum FindMatches {
    static func index(of range: NSRange, in matches: [NSRange]) -> Int? {
        let i = firstIndex(endingAfter: range.location, in: matches)
        return i < matches.count && matches[i] == range ? i : nil
    }

    static func indices(intersecting window: NSRange, in matches: [NSRange]) -> Range<Int> {
        let low = firstIndex(endingAfter: window.location, in: matches)
        var high = low
        while high < matches.count, matches[high].location < NSMaxRange(window) { high += 1 }
        return low..<high
    }

    /// The previous current matches return to the wash, as do the visible
    /// ones (caret chrome may have cleared them); selected matches become current.
    static func selectionRepaint(matches: [NSRange], previousCurrent: [NSRange], selected: [NSRange],
                                 visible: NSRange) -> (wash: [NSRange], current: [NSRange]) {
        let current = selected.filter { index(of: $0, in: matches) != nil }
        let isCurrent = Set(current)
        let wash = (previousCurrent + matches[indices(intersecting: visible, in: matches)]).filter { !isCurrent.contains($0) }
        return (wash, current)
    }

    /// Counts literal matches with AppKit `NSTextFinder.MatchingType` semantics:
    /// `1` (startsWith) and `2` (fullWord) require the match to start a word,
    /// `2` (fullWord) and `3` (endsWith) require it to end a word.
    static func ranges(of query: String, in text: String, caseInsensitive: Bool, matchingType: Int) -> [NSRange] {
        guard !query.isEmpty else { return [] }
        var pattern = NSRegularExpression.escapedPattern(for: query)
        if matchingType == 1 || matchingType == 2 { pattern = "(?<!\\w)(?=\\w)" + pattern }
        if matchingType == 2 || matchingType == 3 { pattern += "(?<=\\w)(?!\\w)" }
        var flags: NSRegularExpression.Options = [.useUnicodeWordBoundaries]
        if caseInsensitive { flags.insert(.caseInsensitive) }
        let regex = try? NSRegularExpression(pattern: pattern, options: flags)
        return regex?.matches(in: text, range: NSRange(location: 0, length: text.utf16.count)).map(\.range) ?? []
    }

    private static func firstIndex(endingAfter offset: Int, in matches: [NSRange]) -> Int {
        var low = 0, high = matches.count
        while low < high {
            let mid = (low + high) / 2
            if NSMaxRange(matches[mid]) <= offset { low = mid + 1 } else { high = mid }
        }
        return low
    }
}

#if os(macOS)
import AppKit

/// Preserve AppKit navigation, options, replacement and highlights, with
/// a cached literal-term count that remains valid after document edits.
@MainActor
final class EditorFindController: NSObject, @preconcurrency NSTextFinderBarContainer, @preconcurrency NSTextFinderClient {
    let finder = NSTextFinder()
    let counter = NSTextField(labelWithString: "0 / 0")
    private weak var textView: NSTextView?
    private(set) weak var scrollView: NSScrollView?
    private var matchesObserver: NSKeyValueObservation?
    private var countTask: Task<Void, Never>?
    private var countGeneration = 0
    private var counting = false
    private var matches: [NSRange] = [] {
        didSet { needsFullPaint = true }
    }
    private var countedQuery = ""
    private var countedOptions: NSDictionary?
    private var contentRevision = 0
    private var countedRevision = -1
    /// The matches the wash stands for; only visible ones are painted, and
    /// a scroll paints the rest as they come into view.
    private var painted: [NSRange] = []
    /// Ranges that carry a wash. Cleared by range so a bracket match outside
    /// those ranges keeps its own temporary background.
    private var washed = Set<NSRange>()
    /// Painted ranges that carry the current-match color.
    private var paintedCurrent: [NSRange] = []
    /// A new match set or palette repaints every match; a selection change
    /// repaints only what `FindMatches.selectionRepaint` names.
    private var needsFullPaint = true
    /// A new query, new options or a new palette wash every match; a count
    /// after a document edit washes only the visible ones, and
    /// `fillVisibleHoles` the rest as they scroll into view.
    private var washesOffscreen = true
    /// Wash and current-match colors. The app supplies the theme accent;
    /// until it does, the fallback follows the editor background luminance.
    var highlightPalette: (@MainActor () -> (NSColor, NSColor))?
    nonisolated(unsafe) private var selectionObserver: NSObjectProtocol?
    nonisolated(unsafe) private var scrollObserver: NSObjectProtocol?
    nonisolated(unsafe) private var resizeObserver: NSObjectProtocol?

    init(textView: NSTextView, scrollView: NSScrollView) {
        self.textView = textView
        self.scrollView = scrollView
        super.init()
        counter.font = .monospacedDigitSystemFont(ofSize: NSFont.smallSystemFontSize, weight: .regular)
        counter.textColor = .secondaryLabelColor
        counter.alignment = .center
        counter.setAccessibilityIdentifier("pitex.search.count")
        counter.setAccessibilityLabel(String(localized: "editor.find"))
        counter.setContentHuggingPriority(.required, for: .horizontal)
        finder.client = self
        finder.findBarContainer = self
        finder.isIncrementalSearchingEnabled = true
        // The default dims the document and paints match rects as an opaque
        // yellow indicator on top of the glyphs. Washes are temporary
        // background attributes instead, so the text stays readable.
        finder.incrementalSearchingShouldDimContentView = false
        matchesObserver = finder.observe(\.incrementalMatchRanges, options: [.new]) { [weak self] _, _ in
            MainActor.assumeIsolated { self?.updateCount() }
        }
        selectionObserver = NotificationCenter.default.addObserver(
            forName: NSTextView.didChangeSelectionNotification, object: textView, queue: .main
        ) { [weak self] _ in MainActor.assumeIsolated { self?.updateCount() } }
        scrollView.contentView.postsBoundsChangedNotifications = true
        scrollObserver = NotificationCenter.default.addObserver(
            forName: NSView.boundsDidChangeNotification, object: scrollView.contentView, queue: .main
        ) { [weak self] _ in MainActor.assumeIsolated { self?.fillVisibleHoles() } }
        // A taller window shows more text without a scroll.
        resizeObserver = NotificationCenter.default.addObserver(
            forName: NSView.frameDidChangeNotification, object: scrollView.contentView, queue: .main
        ) { [weak self] _ in MainActor.assumeIsolated { self?.fillVisibleHoles() } }
    }

    deinit {
        countTask?.cancel()
        for observer in [selectionObserver, scrollObserver, resizeObserver].compactMap({ $0 }) {
            NotificationCenter.default.removeObserver(observer)
        }
    }

    func perform(_ action: NSTextFinder.Action) {
        finder.performAction(action)
        updateCount()
    }

    func contentDidChange() {
        contentRevision += 1
        updateCount()
    }

    private func searchField(in view: NSView?) -> NSTextField? {
        guard let view else { return nil }
        if let field = view as? NSTextField, field.isEditable { return field }
        return view.subviews.lazy.compactMap { self.searchField(in: $0) }.first
    }

    private func updateCount() {
        guard isFindBarVisible else { return }
        let query = searchField(in: findBarView)?.stringValue ?? ""
        let options = (NSPasteboard(name: .find).propertyList(forType: .textFinderOptions) as? NSDictionary) ?? [:]
        if query != countedQuery || contentRevision != countedRevision || countedOptions != options {
            washesOffscreen = query != countedQuery || countedOptions != options
            countedQuery = query
            countedOptions = options
            countedRevision = contentRevision
            counting = true
            countGeneration += 1
            let generation = countGeneration
            countTask?.cancel()
            let text = string
            let insensitive = options[NSPasteboard.PasteboardType.TextFinderOptionKey.textFinderCaseInsensitiveKey.rawValue] as? Bool ?? true
            let kind = options[NSPasteboard.PasteboardType.TextFinderOptionKey.textFinderMatchingTypeKey.rawValue] as? Int ?? 0
            counter.stringValue = query.isEmpty ? "0 / 0" : "…"
            // AppKit clears incrementalMatchRanges when the document is
            // edited. Count literal find terms with its documented options
            // independently, so the total remains valid between key presses.
            countTask = Task { [weak self] in
                try? await Task.sleep(for: .milliseconds(60))
                guard !Task.isCancelled else { return }
                let found = await Task.detached(priority: .userInitiated) {
                    FindMatches.ranges(of: query, in: text, caseInsensitive: insensitive, matchingType: kind)
                }.value
                guard !Task.isCancelled, let self, generation == self.countGeneration else { return }
                self.counting = false
                // An edit that leaves the matches where they were repaints nothing.
                if found != self.matches { self.matches = found }
                self.showCount()
            }
        } else if !counting {
            showCount()
        }
    }

    private func showCount() {
        let current = textView.flatMap { FindMatches.index(of: $0.selectedRange(), in: matches) }.map { $0 + 1 } ?? 0
        counter.stringValue = "\(current) / \(matches.count)"
        counter.superview?.needsLayout = true
        applyHighlights()
    }

    func noteAppearanceChanged() {
        guard isFindBarVisible else { return }
        needsFullPaint = true
        washesOffscreen = true
        applyHighlights()
    }

    /// Other matches use a light wash; the selected occurrence is the same
    /// hue at a higher alpha, matching findMatch / findMatchHighlight.
    private func highlightColors() -> (wash: NSColor, current: NSColor) {
        if let highlightPalette {
            let (wash, current) = highlightPalette()
            return (wash.usingColorSpace(.sRGB) ?? wash, current.usingColorSpace(.sRGB) ?? current)
        }
        let background = textView?.backgroundColor.usingColorSpace(.sRGB)
        let luminance = background.map {
            0.2126 * $0.redComponent + 0.7152 * $0.greenComponent + 0.0722 * $0.blueComponent
        } ?? 1
        if luminance < 0.5 {
            return (
                NSColor(srgbRed: 0.96, green: 0.74, blue: 0.27, alpha: 0.28),
                NSColor(srgbRed: 1.00, green: 0.62, blue: 0.16, alpha: 0.48)
            )
        }
        return (
            NSColor(srgbRed: 1.00, green: 0.84, blue: 0.20, alpha: 0.40),
            NSColor(srgbRed: 1.00, green: 0.55, blue: 0.08, alpha: 0.55)
        )
    }

    private func clearPaintedRanges() {
        guard let view = textView, let manager = view.layoutManager else {
            painted = []
            return
        }
        let length = (view.string as NSString).length
        for range in washed where range.length > 0 && NSMaxRange(range) <= length {
            manager.removeTemporaryAttribute(.backgroundColor, forCharacterRange: range)
        }
        painted = []
        washed = []
        paintedCurrent = []
        needsFullPaint = true
    }

    /// Bracket matching also uses a temporary background. Repaint it after
    /// find ranges are cleared so hiding the bar does not leave holes.
    private func restoreCaretChrome() {
        guard let textView else { return }
        textView.delegate?.textViewDidChangeSelection?(Notification(name: NSTextView.didChangeSelectionNotification, object: textView))
    }

    private func applyHighlights() {
        guard isFindBarVisible, let view = textView, let manager = view.layoutManager else {
            let hadPaint = !painted.isEmpty
            clearPaintedRanges()
            if hadPaint { restoreCaretChrome() }
            return
        }
        let colors = highlightColors()
        let selectedRanges = view.selectedRanges.compactMap { ($0 as? NSValue)?.rangeValue }
        let length = (view.string as NSString).length
        guard needsFullPaint else {
            restoreCaretChrome()
            let visible = visibleCharacterRanges.first?.rangeValue ?? NSRange(location: 0, length: 0)
            let repaint = FindMatches.selectionRepaint(matches: painted, previousCurrent: paintedCurrent,
                                                       selected: selectedRanges, visible: visible)
            for range in repaint.wash where NSMaxRange(range) <= length {
                manager.addTemporaryAttribute(.backgroundColor, value: colors.wash, forCharacterRange: range)
                washed.insert(range)
            }
            for range in repaint.current where NSMaxRange(range) <= length {
                manager.addTemporaryAttribute(.backgroundColor, value: colors.current, forCharacterRange: range)
                washed.insert(range)
            }
            paintedCurrent = repaint.current
            return
        }
        clearPaintedRanges()
        restoreCaretChrome()
        let selected = Set(selectedRanges)
        let visible = visibleCharacterRanges.first?.rangeValue ?? NSRange(location: 0, length: 0)
        var next: [NSRange] = []
        var current: [NSRange] = []
        next.reserveCapacity(matches.count)
        for range in matches where range.length > 0 && NSMaxRange(range) <= length {
            let isCurrent = selected.contains(range)
            next.append(range)
            if isCurrent { current.append(range) }
            guard washesOffscreen || isCurrent || NSIntersectionRange(range, visible).length > 0 else { continue }
            manager.addTemporaryAttribute(.backgroundColor, value: isCurrent ? colors.current : colors.wash, forCharacterRange: range)
            washed.insert(range)
        }
        painted = next
        paintedCurrent = current
        needsFullPaint = false
    }

    /// Caret chrome (multi-cursor selections, bracket matches) removes its
    /// background by range, off screen too, and a selection change re-washes
    /// only visible matches: a scroll gives back the wash of each match that
    /// comes into view with no background, leaving other backgrounds alone.
    /// A fold brings text into view without a scroll, so its change calls this too.
    func fillVisibleHoles() {
        guard isFindBarVisible, !needsFullPaint, let view = textView, let manager = view.layoutManager,
              let visible = visibleCharacterRanges.first?.rangeValue else { return }
        let colors = highlightColors()
        let length = (view.string as NSString).length
        let current = Set(paintedCurrent)
        for range in painted[FindMatches.indices(intersecting: visible, in: painted)]
        where range.length > 0 && NSMaxRange(range) <= length
            && manager.temporaryAttribute(.backgroundColor, atCharacterIndex: range.location, effectiveRange: nil) == nil {
            manager.addTemporaryAttribute(.backgroundColor, value: current.contains(range) ? colors.current : colors.wash,
                                          forCharacterRange: range)
            washed.insert(range)
        }
    }

    // Explicit native client: NSTextView's internal find client is private.
    var string: String { textView?.string ?? "" }
    var isSelectable: Bool { textView?.isSelectable ?? false }
    var isEditable: Bool { textView?.isEditable ?? false }
    var allowsMultipleSelection: Bool { true }
    var firstSelectedRange: NSRange { textView?.selectedRange() ?? NSRange(location: 0, length: 0) }
    var selectedRanges: [NSValue] {
        get { textView?.selectedRanges ?? [] }
        set { textView?.selectedRanges = newValue }
    }
    func scrollRangeToVisible(_ range: NSRange) {
        // The finder reports the active hit here; next/previous actions do
        // not call selectedRanges (that callback serves Select All).
        textView?.setSelectedRange(range)
        textView?.scrollRangeToVisible(range)
        updateCount()
    }
    func shouldReplaceCharacters(inRanges ranges: [NSValue], with strings: [String]) -> Bool {
        guard let textView, !textView.hasMarkedText() else { return false }
        return textView.shouldChangeText(inRanges: ranges, replacementStrings: strings)
    }
    func replaceCharacters(in range: NSRange, with string: String) {
        textView?.replaceCharacters(in: range, with: string)
    }
    func didReplaceCharacters() { textView?.didChangeText() }
    func contentView(at index: Int, effectiveCharacterRange range: NSRangePointer) -> NSView {
        range.pointee = NSRange(location: 0, length: string.utf16.count)
        return textView ?? NSView()
    }
    func rects(forCharacterRange _: NSRange) -> [NSValue]? {
        // Empty on purpose. These rects feed the find indicator, and
        // enclosing line-fragment rects are taller than the glyphs. The
        // indicator is also composited above the text, which hides the
        // match. `showFindIndicator(for:)` (SyncTeX) does not use this.
        []
    }
    var visibleCharacterRanges: [NSValue] {
        guard let view = textView, let manager = view.layoutManager, let container = view.textContainer else { return [] }
        let rect = view.visibleRect.offsetBy(dx: -view.textContainerOrigin.x, dy: -view.textContainerOrigin.y)
        let glyphs = manager.glyphRange(forBoundingRect: rect, in: container)
        return [NSValue(range: manager.characterRange(forGlyphRange: glyphs, actualGlyphRange: nil))]
    }

    var findBarView: NSView? {
        didSet { if isFindBarVisible { installBar() } }
    }
    var isFindBarVisible = false {
        didSet {
            if isFindBarVisible { installBar() }
            scrollView?.isFindBarVisible = isFindBarVisible
            if !isFindBarVisible {
                countTask?.cancel()
                counting = false
                matches = []
                countedQuery = ""
                countedRevision = -1
                findBarView?.removeFromSuperview()
                scrollView?.findBarView = nil
                applyHighlights()
            }
        }
    }
    private func installBar() {
        guard let bar = findBarView else { return }
        // NSTextFinder checks the bar's superview when opening. Only mount
        // it once visibility is requested, just as NSScrollView does.
        let row = FindBarRow(bar: bar, counter: counter)
        row.frame.size.width = scrollView?.bounds.width ?? 600
        scrollView?.findBarView = row
    }
    func findBarViewDidChangeHeight() {
        if let bar = findBarView { scrollView?.findBarView?.setFrameSize(NSSize(width: scrollView?.bounds.width ?? 600, height: bar.frame.height)) }
        scrollView?.findBarViewDidChangeHeight()
    }
    func contentView() -> NSView? { scrollView?.contentView }
}
@MainActor
private final class FindBarRow: NSView {
    let bar: NSView
    let counter: NSTextField
    init(bar: NSView, counter: NSTextField) {
        self.bar = bar
        self.counter = counter
        super.init(frame: bar.frame)
        autoresizingMask = [.width]
        bar.translatesAutoresizingMaskIntoConstraints = true
        addSubview(bar)
        addSubview(counter)
    }
    required init?(coder: NSCoder) { fatalError("init(coder:) is not used") }
    override var intrinsicContentSize: NSSize { NSSize(width: NSView.noIntrinsicMetric, height: bar.frame.height) }
    override func layout() {
        super.layout()
        let width = max(64, counter.intrinsicContentSize.width + 16)
        bar.frame = NSRect(x: 0, y: 0, width: max(0, bounds.width - width), height: bar.frame.height)
        counter.frame = NSRect(x: bounds.width - width, y: (bounds.height - 20) / 2, width: width - 8, height: 20)
    }
}
#endif
