import Foundation
import TexDomain

/// The project and document state an asynchronous request started from: a
/// disk read, a scan, a checker or a save that awaits before it changes
/// what the window shows. Capture it before the first suspension and ask it
/// again after every one, before publishing a result or touching text.
public struct RequestOrigin: Hashable, Sendable {
    /// The window's project generation, which a close or reopen replaces.
    public let generation: UUID
    public let document: StableDocumentID?
    public let revision: UInt64?

    public init(generation: UUID, snapshot: DocumentSnapshot?) {
        self.generation = generation
        self.document = snapshot?.documentID
        self.revision = snapshot?.revision
    }

    /// The same project and document are still shown, even if edited since.
    public func matches(generation: UUID, snapshot: DocumentSnapshot?) -> Bool {
        self.generation == generation && document == snapshot?.documentID
    }

    /// The same project and document are still shown, unedited since.
    public func isCurrent(generation: UUID, snapshot: DocumentSnapshot?) -> Bool {
        matches(generation: generation, snapshot: snapshot) && revision == snapshot?.revision
    }
}
