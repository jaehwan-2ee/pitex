import Foundation

/// The second editor pane. The focused pane always shows `activeDocumentURL`.
public struct EditorSplit: Equatable, Sendable {
    public var other: URL        // document in the passive pane (may equal the active one)
    public var focusRight: Bool  // the focused pane is the right-hand one

    public init(other: URL, focusRight: Bool) {
        self.other = other
        self.focusRight = focusRight
    }

    /// Split Editor: opens the focused document in a right-hand pane, focus
    /// staying left, or closes the passive pane.
    public static func toggled(_ split: EditorSplit?, active: URL?) -> EditorSplit? {
        guard split == nil, let active else { return nil }
        return EditorSplit(other: active, focusRight: false)
    }

    /// Focus moves to the passive pane, which keeps its document; the
    /// document focused until now becomes the passive one.
    public func swapped(active: URL) -> EditorSplit {
        EditorSplit(other: active, focusRight: !focusRight)
    }

    public enum Activation: Equatable, Sendable {
        /// Already focused.
        case none
        /// Shown in the passive pane: focus moves there.
        case swap
        /// The focused pane opens it; the passive pane is unchanged.
        case load
    }

    /// Tab clicks, outline and issue jumps, and inverse SyncTeX all activate a URL.
    public static func activation(of url: URL, active: URL?, split: EditorSplit?) -> Activation {
        if url == active { return .none }
        return active != nil && url == split?.other ? .swap : .load
    }

    public enum Closing: Equatable, Sendable {
        /// Neither pane shows the document.
        case keep
        /// The split ends; the focused pane stays as it is.
        case dropPassive
        /// The split ends; the passive pane becomes the focused one.
        case promotePassive
    }

    /// Closing a document closes every pane that shows it.
    public static func closing(_ url: URL, active: URL?, split: EditorSplit?) -> Closing {
        guard let split else { return .keep }
        if url == split.other { return .dropPassive }
        return url == active ? .promotePassive : .keep
    }

    /// `:q!` in one of two panes on the same document ends that pane only, as
    /// Vim closes a window: the other still shows the buffer and its edits.
    public static func forceQuitEndsPaneOnly(active: URL?, split: EditorSplit?) -> Bool {
        active != nil && split?.other == active
    }
}
