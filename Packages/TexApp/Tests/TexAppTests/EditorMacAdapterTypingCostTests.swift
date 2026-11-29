import AppPorts
import XCTest

#if os(macOS)
import AppKit
@testable import EditorMacAdapter

/// Per-keystroke adapter work must not grow with the document faster than
/// TextKit's own insert does, and the faster text helpers must give exactly
/// the answers of the simple ones they replaced.
final class EditorMacAdapterTypingCostTests: XCTestCase {
    private actor Session: DocumentSessionPort {
        var current: DocumentSnapshot
        init(text: String) { current = DocumentSnapshot(revision: 0, text: text) }
        func snapshot() async -> DocumentSnapshot { current }
        func submit(_ mutation: DocumentMutation) async throws -> DocumentMutationResult {
            guard mutation.baseRevision == current.revision else { return .rejected(current: current) }
            let range = NSRange(location: mutation.range.location, length: mutation.range.length)
            current = DocumentSnapshot(revision: current.revision + 1,
                text: (current.text as NSString).replacingCharacters(in: range, with: mutation.replacement))
            return .applied(current)
        }
    }

    @MainActor
    func testTypingInALargeDocumentCostsAboutWhatTextKitDoes() async throws {
        _ = NSApplication.shared
        let fixture = URL(fileURLWithPath: #filePath).deletingLastPathComponent()
            .appendingPathComponent("../../../../Fixtures/projects/large/main.tex").standardized
        let text = try String(contentsOf: fixture, encoding: .utf8)
        func mount(_ view: NSTextView) -> NSWindow {
            let scroll = NSScrollView(frame: NSRect(x: 0, y: 0, width: 800, height: 600))
            view.isAutomaticTextReplacementEnabled = false
            view.isAutomaticSpellingCorrectionEnabled = false
            view.isAutomaticQuoteSubstitutionEnabled = false
            view.isAutomaticDashSubstitutionEnabled = false
            view.isVerticallyResizable = true
            view.textContainer?.widthTracksTextView = true
            view.layoutManager?.allowsNonContiguousLayout = true
            scroll.documentView = view
            let window = NSWindow(contentRect: scroll.frame, styleMask: [.titled], backing: .buffered, defer: false)
            window.contentView = scroll
            window.makeFirstResponder(view)
            return window
        }
        func medianKeystroke(_ view: NSTextView, settle: () async -> Void) async -> Double {
            view.setSelectedRange(NSRange(location: (view.string as NSString).length / 2, length: 0))
            var times: [Double] = []
            for _ in 0..<11 {
                let start = DispatchTime.now().uptimeNanoseconds
                view.insertText("x", replacementRange: view.selectedRange())
                times.append(Double(DispatchTime.now().uptimeNanoseconds - start) / 1_000_000)
                await settle()
            }
            return times.sorted()[times.count / 2]
        }

        let plain = NSTextView(frame: NSRect(x: 0, y: 0, width: 800, height: 600))
        plain.string = text
        let plainWindow = mount(plain)
        let textKit = await medianKeystroke(plain) { try? await Task.sleep(for: .milliseconds(10)) }
        plainWindow.orderOut(nil)

        let session = Session(text: text)
        let adapter = try await EditorMacAdapter.make(session: session)
        let window = mount(adapter.textView)
        defer { window.orderOut(nil) }
        let typed = await medianKeystroke(adapter.textView) { await adapter.flushPendingChanges() }
        let sessionText = await session.current.text
        XCTAssertTrue(EditorMacAdapter.sameText(sessionText, adapter.textView.string), "typing diverged from the session")
        // The old adapter transcoded the whole bridged buffer and copied two
        // UTF-16 arrays per keystroke: about 16x TextKit's insert on this
        // 2 MB file (now under 2x on an M4, 4.4x on a hosted macOS runner).
        // 8x still fails the old path with room for a slow, shared VM.
        print("{\"operation\":\"adapter keystroke in a 2 MB document\",\"textkit_ms\":\(textKit),\"adapter_ms\":\(typed)}")
        XCTAssertLessThan(typed, textKit * 8, "a keystroke cost \(typed) ms; TextKit's own insert costs \(textKit) ms")
    }

    @MainActor
    func testFastTextHelpersMatchTheSimpleOnes() {
        struct SeededRNG: RandomNumberGenerator {
            var state: UInt64
            mutating func next() -> UInt64 {
                state &+= 0x9E3779B97F4A7C15
                var z = state
                z = (z ^ (z >> 30)) &* 0xBF58476D1CE4E5B9
                z = (z ^ (z >> 27)) &* 0x94D049BB133111EB
                return z ^ (z >> 31)
            }
        }
        var rng = SeededRNG(state: 0x7E57)
        var pieces = ["a", "b", "\n", "한", "👩🏽‍💻", "e", "\u{301}", "é", "𝔸", "\\cmd", " ", "😀"]
        func random(_ count: Int) -> String {
            (0..<count).map { _ in pieces[Int.random(in: 0..<pieces.count, using: &rng)] }.joined()
        }
        // A piece over 4 KB, so the bulk memcmp chunks run at both ends.
        let long = random(2000)
        XCTAssertGreaterThan(long.utf8.count, 4096)
        pieces.append(long)
        for round in 0..<4000 {
            let base = random(Int.random(in: 0...6, using: &rng))
            var edited = base
            if !edited.isEmpty, Bool.random(using: &rng) {
                // Scalar boundaries: a split surrogate pair is not valid text.
                let scalars = Array(edited.unicodeScalars)
                func offset(_ n: Int) -> Int { scalars[..<n].reduce(0) { $0 + $1.utf16.count } }
                let first = Int.random(in: 0...scalars.count, using: &rng)
                let last = Int.random(in: first...scalars.count, using: &rng)
                let start = offset(first), end = offset(last)
                edited = (edited as NSString).replacingCharacters(in: NSRange(location: start, length: end - start),
                                                                 with: random(Int.random(in: 0...3, using: &rng)))
            } else {
                edited = random(Int.random(in: 0...6, using: &rng))
            }
            let fast = EditorMacAdapter.differingRange(from: base, to: edited)
            let simple = Self.simpleDifferingRange(from: base, to: edited)
            XCTAssertEqual(fast.range, simple.range, "round \(round): \(base.debugDescription) -> \(edited.debugDescription)")
            XCTAssertTrue(fast.replacement.utf8.elementsEqual(simple.replacement.utf8), "round \(round)")
            XCTAssertTrue(((base as NSString).replacingCharacters(in: fast.range, with: fast.replacement))
                .utf8.elementsEqual(edited.utf8), "round \(round)")
            XCTAssertEqual(EditorMacAdapter.sameText(base, edited), base.utf8.elementsEqual(edited.utf8))
            let bridged = NSMutableString(string: edited) as String
            XCTAssertTrue(EditorMacAdapter.sameText(bridged, edited))
            XCTAssertTrue(EditorMacAdapter.sameText((edited as NSString).nativeCopy(), edited))
        }
        // NFC and NFD compare equal under Swift ==, not as bytes.
        XCTAssertFalse(EditorMacAdapter.sameText("é", "e\u{301}"))
        XCTAssertTrue(EditorMacAdapter.sameText("", NSMutableString() as String))
        // A lone surrogate is repaired exactly as the old bridged copy was.
        let lone = NSString(characters: [0x61, 0xD800, 0x62], length: 3)
        var old = lone as String
        old.makeContiguousUTF8()
        XCTAssertTrue(lone.nativeCopy().utf8.elementsEqual(old.utf8))
    }

    /// The UTF-16 array implementation the adapter used before, as the oracle.
    private static func simpleDifferingRange(from old: String, to new: String) -> (range: NSRange, replacement: String) {
        let oldUnits = Array(old.utf16)
        let newUnits = Array(new.utf16)
        var prefix = 0
        while prefix < oldUnits.count, prefix < newUnits.count,
              oldUnits[prefix] == newUnits[prefix] { prefix += 1 }
        if prefix > 0, prefix < oldUnits.count, UTF16.isLeadSurrogate(oldUnits[prefix - 1]) {
            prefix -= 1
        }
        var suffix = 0
        while suffix < oldUnits.count - prefix, suffix < newUnits.count - prefix,
              oldUnits[oldUnits.count - 1 - suffix] == newUnits[newUnits.count - 1 - suffix] { suffix += 1 }
        if suffix > 0, suffix < oldUnits.count,
           UTF16.isLeadSurrogate(oldUnits[oldUnits.count - suffix - 1]) {
            suffix -= 1
        }
        let range = NSRange(location: prefix, length: oldUnits.count - prefix - suffix)
        return (range, String(decoding: newUnits[prefix ..< newUnits.count - suffix], as: UTF16.self))
    }
}
#endif
