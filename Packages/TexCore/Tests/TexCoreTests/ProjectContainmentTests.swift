import DocumentSessionCore
import Foundation
import ProjectCore
import TexDomain
import XCTest
#if canImport(Darwin)
import Darwin
#elseif canImport(Glibc)
import Glibc
#endif

/// The project-root containment every mutating file operation goes
/// through, and the contained save built on it.
final class ProjectContainmentTests: XCTestCase {
    private let fm = FileManager.default
    private let base = FileManager.default.temporaryDirectory
        .appendingPathComponent("containment-\(UUID().uuidString)", isDirectory: true)
    private var root: URL { base.appendingPathComponent("project", isDirectory: true) }
    private var outside: URL { base.appendingPathComponent("outside", isDirectory: true) }

    override func setUpWithError() throws {
        try fm.createDirectory(at: root.appendingPathComponent("part"), withIntermediateDirectories: true)
        try fm.createDirectory(at: outside, withIntermediateDirectories: true)
        try write("chapter", "part/ch.tex")
        try Data("outside".utf8).write(to: outside.appendingPathComponent("ch.tex"))
    }

    override func tearDownWithError() throws {
        try? fm.removeItem(at: base)
    }

    // MARK: - resolvedRelativePath

    func testAFileInsideResolvesToItsProjectPath() {
        XCTAssertEqual(ProjectContainment.resolvedRelativePath(of: url("part/ch.tex"), in: root), "part/ch.tex")
        XCTAssertEqual(ProjectContainment.resolvedRelativePath(of: url("part/new.tex"), in: root), "part/new.tex")
    }

    func testALinkInsideResolvesToTheFileItNames() throws {
        try fm.createSymbolicLink(at: url("alias.tex"), withDestinationURL: url("part/ch.tex"))
        XCTAssertEqual(ProjectContainment.resolvedRelativePath(of: url("alias.tex"), in: root), "part/ch.tex")
    }

    func testEveryWayOutsideIsRefused() throws {
        try fm.createSymbolicLink(at: url("leaf.tex"), withDestinationURL: outside.appendingPathComponent("ch.tex"))
        try fm.createSymbolicLink(at: url("linked"), withDestinationURL: outside)
        try fm.createDirectory(at: base.appendingPathComponent("project2"), withIntermediateDirectories: true)
        try Data().write(to: base.appendingPathComponent("project2/x.tex"))
        for path in [
            url("leaf.tex"),
            url("linked/ch.tex"),
            url("linked/new.tex"),
            url("../outside/ch.tex"),
            base.appendingPathComponent("project2/x.tex"),
            outside.appendingPathComponent("ch.tex"),
            root,
        ] {
            XCTAssertNil(ProjectContainment.resolvedRelativePath(of: path, in: root), path.path)
        }
    }

    /// A root reached through a link still contains its own files.
    func testALinkedRootContainsItsFiles() throws {
        let alias = base.appendingPathComponent("alias-root")
        try fm.createSymbolicLink(at: alias, withDestinationURL: root)
        XCTAssertEqual(ProjectContainment.resolvedRelativePath(of: url("part/ch.tex"), in: alias), "part/ch.tex")
        XCTAssertEqual(
            ProjectContainment.resolvedRelativePath(of: alias.appendingPathComponent("part/ch.tex"), in: root),
            "part/ch.tex"
        )
    }

    /// `Part` beside `part`, or an NFD name beside its NFC twin, is a
    /// different entry where the file system tells them apart; a link under
    /// one never vouches for the other. Where it does not tell them apart,
    /// both spellings name the one real folder inside.
    func testCaseAndNormalizationTwinsAreJudgedByWhatTheyAreOnDisk() throws {
        for (real, twin) in [("part", "Part"), ("caf\u{E9}", "cafe\u{301}")] {
            try fm.createDirectory(at: url(real), withIntermediateDirectories: true)
            try write("x", "\(real)/x.tex")
            if fm.fileExists(atPath: url(twin).path) {
                let resolved = ProjectContainment.resolvedRelativePath(of: url("\(twin)/x.tex"), in: root)
                XCTAssertNotNil(resolved, twin)
                XCTAssertNotNil(ProjectContainment.openParent(of: "\(twin)/x.tex", in: root), twin)
            } else {
                try fm.createSymbolicLink(at: url(twin), withDestinationURL: outside)
                XCTAssertNil(ProjectContainment.resolvedRelativePath(of: url("\(twin)/ch.tex"), in: root), twin)
                XCTAssertNil(ProjectContainment.openParent(of: "\(twin)/ch.tex", in: root), twin)
                XCTAssertEqual(ProjectContainment.resolvedRelativePath(of: url("\(real)/x.tex"), in: root), "\(real)/x.tex")
            }
        }
    }

    // MARK: - openParent

    func testOpenParentReachesNestedFoldersAndNamesTheEntry() throws {
        try fm.createDirectory(at: url("a/b/c"), withIntermediateDirectories: true)
        let parent = try XCTUnwrap(ProjectContainment.openParent(of: "a/b/c/x.tex", in: root))
        XCTAssertEqual(parent.name, "x.tex")
        XCTAssertEqual(ProjectContainment.openParent(of: "top.tex", in: root)?.name, "top.tex")
        XCTAssertEqual(ProjectContainment.openParent(of: "a/b/c/", in: root)?.name, "c")
    }

    func testOpenParentRefusesLinkedFoldersClimbingAndAbsolutePaths() throws {
        try fm.createSymbolicLink(at: url("linked"), withDestinationURL: outside)
        // Even a link to a folder inside: the scan never descends into one.
        try fm.createSymbolicLink(at: url("inner"), withDestinationURL: url("part"))
        for path in ["linked/ch.tex", "inner/ch.tex", "../outside/ch.tex", "part/../../outside/ch.tex",
                     "./part/ch.tex", "/etc/passwd", "missing/ch.tex", "part/ch.tex/x", "", "/"] {
            XCTAssertNil(ProjectContainment.openParent(of: path, in: root), path)
        }
    }

    /// lookUpParent says why: nothing contained is there (refused paths,
    /// missing or linked folders, a file where a folder would be), or a
    /// folder is there that cannot be opened.
    func testLookUpParentTellsAnAbsentFolderFromOneItCannotOpen() throws {
        try fm.createSymbolicLink(at: url("linked"), withDestinationURL: outside)
        for path in ["linked/ch.tex", "../outside/ch.tex", "/etc/passwd", "missing/ch.tex", "part/ch.tex/x", ""] {
            guard case .failure(.absent) = ProjectContainment.lookUpParent(of: path, in: root) else {
                return XCTFail("\(path) should be absent")
            }
        }
        try XCTSkipIf(getuid() == 0, "root opens any folder")
        try fm.setAttributes([.posixPermissions: 0o311], ofItemAtPath: url("part").path)
        defer { try? fm.setAttributes([.posixPermissions: 0o755], ofItemAtPath: url("part").path) }
        XCTAssertEqual(ProjectContainment.lookUpParent(of: "part/ch.tex", in: root).map(\.name), .failure(.unopenable(errno: EACCES)))
        XCTAssertNil(ProjectContainment.openParent(of: "part/ch.tex", in: root))
    }

    /// The check and the operation are one step: a folder that turns into a
    /// link after the path was resolved is caught when the folder is opened.
    func testAFolderSwappedForALinkAfterResolutionIsRefusedAtUse() throws {
        let resolved = try XCTUnwrap(ProjectContainment.resolvedRelativePath(of: url("part/ch.tex"), in: root))
        try fm.removeItem(at: url("part"))
        try fm.createSymbolicLink(at: url("part"), withDestinationURL: outside)
        XCTAssertNil(ProjectContainment.openParent(of: resolved, in: root))
    }

    /// Once open, the folder stays the one that was checked: swapping its
    /// path afterwards does not redirect an operation through it.
    func testAnOpenParentKeepsActingOnTheFolderItOpened() throws {
        let parent = try XCTUnwrap(ProjectContainment.openParent(of: "part/ch.tex", in: root))
        try fm.moveItem(at: url("part"), to: url("moved"))
        try fm.createSymbolicLink(at: url("part"), withDestinationURL: outside)
        XCTAssertEqual(unlinkat(parent.descriptor, parent.name, 0), 0)
        XCTAssertFalse(fm.fileExists(atPath: url("moved/ch.tex").path))
        XCTAssertEqual(try String(contentsOf: outside.appendingPathComponent("ch.tex"), encoding: .utf8), "outside")
    }

    /// R12M-16: a volume without exclusive rename can still move files
    /// when it supports hard links.
    func testRenameWithoutAnExclusiveRenameStillReplacesNothing() throws {
        func rename(_ from: String, _ to: String, answers: Int32? = nil) throws {
            let source = try XCTUnwrap(ProjectContainment.openParent(of: from, in: root))
            let target = try XCTUnwrap(ProjectContainment.openParent(of: to, in: root))
            if let answers {
                try ProjectContainment.rename(source, to: target, exclusive: { _, _ in answers })
            } else {
                try ProjectContainment.rename(source, to: target)
            }
        }
        func assertFails(_ expected: Int32, _ body: () throws -> Void, line: UInt = #line) {
            XCTAssertThrowsError(try body(), line: line) { XCTAssertEqual(($0 as NSError).code, Int(expected), line: line) }
        }
        try write("other", "taken.tex")
        try fm.createSymbolicLink(at: url("dangling.tex"), withDestinationURL: outside.appendingPathComponent("missing.tex"))
        for answers in [nil, ENOTSUP, EINVAL] {
            try rename("part/ch.tex", "moved.tex", answers: answers)
            XCTAssertEqual(try read("moved.tex"), "chapter")
            XCTAssertFalse(fm.fileExists(atPath: url("part/ch.tex").path))
            for taken in ["taken.tex", "dangling.tex", "part"] {
                assertFails(EEXIST) { try rename("moved.tex", taken, answers: answers) }
            }
            XCTAssertEqual(try read("taken.tex"), "other")
            try rename("moved.tex", "part/ch.tex", answers: answers)
            assertFails(ENOENT) { try rename("missing.tex", "new.tex", answers: answers) }
        }

        #if canImport(Darwin)
        try rename("part", "folder")
        XCTAssertEqual(try read("folder/ch.tex"), "chapter")
        try rename("folder", "part")
        let unsupported: [Int32?] = [ENOTSUP, EINVAL]
        #else
        let unsupported: [Int32?] = [nil, ENOTSUP, EINVAL]
        #endif
        for answers in unsupported {
            assertFails(ENOTSUP) { try rename("part", "folder", answers: answers) }
            XCTAssertEqual(try read("part/ch.tex"), "chapter")
            XCTAssertFalse(fm.fileExists(atPath: url("folder").path))
        }
        // Any other failure is the answer: nothing is tried a second way.
        assertFails(EACCES) { try rename("part/ch.tex", "moved.tex", answers: EACCES) }
        XCTAssertEqual(try read("part/ch.tex"), "chapter")
    }

    func testSimultaneousFallbackRenamesPreserveBothFiles() throws {
        for index in 0..<32 {
            let names = ["first-\(index)", "second-\(index)"]
            let target = try XCTUnwrap(ProjectContainment.openParent(of: "dest-\(index)", in: root))
            let sources = try names.map { name in
                try write(name, name)
                return try XCTUnwrap(ProjectContainment.openParent(of: name, in: root))
            }
            let start = DispatchSemaphore(value: 0), ready = DispatchSemaphore(value: 0)
            let group = DispatchGroup()
            for (writer, source) in sources.enumerated() {
                DispatchQueue.global().async(group: group) {
                    ready.signal()
                    start.wait()
                    if writer == 1 && index.isMultiple(of: 2) {
                        // Another process can claim the name without going through Pitex.
                        if linkat(source.descriptor, source.name, target.descriptor, target.name, 0) == 0 {
                            XCTAssertEqual(unlinkat(source.descriptor, source.name, 0), 0)
                        } else {
                            XCTAssertEqual(errno, EEXIST)
                        }
                        return
                    }
                    do { try ProjectContainment.rename(source, to: target, exclusive: { _, _ in ENOTSUP }) }
                    catch { XCTAssertEqual((error as NSError).code, Int(EEXIST)) }
                }
            }
            ready.wait()
            ready.wait()
            start.signal()
            start.signal()
            group.wait()
            let winner = try read(target.name)
            let remaining = names.filter { fm.fileExists(atPath: url($0).path) }
            XCTAssertEqual(remaining, names.filter { $0 != winner })
            XCTAssertEqual(Set([winner] + (try remaining.map(read))), Set(names))
        }
    }

    /// R14M-54: when linkat succeeds in the fallback path and unlinkat(from) fails,
    /// the newly created destination link is cleaned up so no duplicate hard link leaks.
    func testFallbackRenameRollsBackDestinationLinkWhenSourceUnlinkFails() throws {
        try XCTSkipIf(getuid() == 0, "root can unlink inside read-only folders")
        let roSrc = url("ro_src")
        let rwDst = url("rw_dst")
        try fm.createDirectory(at: roSrc, withIntermediateDirectories: true)
        try fm.createDirectory(at: rwDst, withIntermediateDirectories: true)
        try write("original", "ro_src/fig.tex")
        XCTAssertEqual(chmod(roSrc.path, 0o555), 0)
        defer { _ = chmod(roSrc.path, 0o755) }

        let from = try XCTUnwrap(ProjectContainment.openParent(of: "ro_src/fig.tex", in: root))
        let to = try XCTUnwrap(ProjectContainment.openParent(of: "rw_dst/fig.tex", in: root))
        XCTAssertThrowsError(try ProjectContainment.rename(from, to: to, exclusive: { _, _ in ENOTSUP })) { error in
            XCTAssertEqual((error as NSError).code, Int(EACCES))
        }

        var stSrc = stat()
        var stDst = stat()
        XCTAssertEqual(lstat(url("ro_src/fig.tex").path, &stSrc), 0)
        XCTAssertEqual(stSrc.st_nlink, 1)
        XCTAssertEqual(try read("ro_src/fig.tex"), "original")
        XCTAssertNotEqual(lstat(url("rw_dst/fig.tex").path, &stDst), 0)
    }

    func testAVeryDeepProjectPathStillResolves() throws {
        let deep = (0..<100).map { "d\($0)" }.joined(separator: "/")
        try fm.createDirectory(at: url(deep), withIntermediateDirectories: true)
        try write("deep", "\(deep)/x.tex")
        XCTAssertEqual(ProjectContainment.resolvedRelativePath(of: url("\(deep)/x.tex"), in: root), "\(deep)/x.tex")
        XCTAssertNotNil(ProjectContainment.openParent(of: "\(deep)/x.tex", in: root))
    }

    /// R15M-63: A dangling symlink pointing outside the project must return nil.
    func testResolvedRelativePathRejectsDanglingSymlink() throws {
        let link = url("escape.tex")
        try fm.createSymbolicLink(at: link, withDestinationURL: outside.appendingPathComponent("missing.tex"))
        XCTAssertNil(ProjectContainment.resolvedRelativePath(of: link, in: root))
    }

    // MARK: - Contained save

    func testContainedSaveWritesAFileInside() throws {
        let outcome = FoundationAtomicDocumentStore().save(
            text: "edited", to: url("part/ch.tex"), expectedBaselineHash: .hashing("chapter"), inside: root
        )
        guard case .saved = outcome else { return XCTFail("\(String(describing: outcome))") }
        XCTAssertEqual(try read("part/ch.tex"), "edited")
    }

    /// MAC-16: a project file that is, or becomes, a link to a file outside
    /// is never written, even when the outside bytes match the preview.
    func testContainedSaveNeverWritesOutsideTheProject() throws {
        try fm.createSymbolicLink(at: url("leaf.tex"), withDestinationURL: outside.appendingPathComponent("ch.tex"))
        XCTAssertNil(FoundationAtomicDocumentStore().save(
            text: "edited", to: url("leaf.tex"), expectedBaselineHash: .hashing("outside"), inside: root
        ))

        // Previewed as a regular file, then exchanged for a link to identical bytes.
        try fm.removeItem(at: url("part/ch.tex"))
        try Data("chapter".utf8).write(to: outside.appendingPathComponent("twin.tex"))
        try fm.createSymbolicLink(at: url("part/ch.tex"), withDestinationURL: outside.appendingPathComponent("twin.tex"))
        XCTAssertNil(FoundationAtomicDocumentStore().save(
            text: "edited", to: url("part/ch.tex"), expectedBaselineHash: .hashing("chapter"), inside: root
        ))

        // A folder on the way exchanged for a link.
        try fm.removeItem(at: url("part"))
        try fm.createSymbolicLink(at: url("part"), withDestinationURL: outside)
        XCTAssertNil(FoundationAtomicDocumentStore().save(
            text: "edited", to: url("part/ch.tex"), expectedBaselineHash: .hashing("outside"), inside: root
        ))

        XCTAssertEqual(try String(contentsOf: outside.appendingPathComponent("ch.tex"), encoding: .utf8), "outside")
        XCTAssertEqual(try String(contentsOf: outside.appendingPathComponent("twin.tex"), encoding: .utf8), "chapter")
        XCTAssertEqual(Set(try fm.contentsOfDirectory(atPath: outside.path)), ["ch.tex", "twin.tex"])
    }

    /// A link to another file of the project edits that file once and stays a link.
    func testContainedSaveWritesThroughALinkInsideAndKeepsTheLink() throws {
        try fm.createSymbolicLink(at: url("alias.tex"), withDestinationURL: url("part/ch.tex"))
        let outcome = FoundationAtomicDocumentStore().save(
            text: "edited", to: url("alias.tex"), expectedBaselineHash: .hashing("chapter"), inside: root
        )
        guard case .saved = outcome else { return XCTFail("\(String(describing: outcome))") }
        XCTAssertEqual(try read("part/ch.tex"), "edited")
        XCTAssertNotNil(try? fm.destinationOfSymbolicLink(atPath: url("alias.tex").path))
    }

    /// MAC-15: the baseline is the content the user approved; bytes added
    /// on disk since then make the save stale instead of being rewritten.
    func testContainedSaveRefusesContentChangedSinceTheApprovedBaseline() throws {
        try write("chapter and more", "part/ch.tex")
        let outcome = FoundationAtomicDocumentStore().save(
            text: "edited", to: url("part/ch.tex"), expectedBaselineHash: .hashing("chapter"), inside: root
        )
        guard case .staleBaseline = outcome else { return XCTFail("\(String(describing: outcome))") }
        XCTAssertEqual(try read("part/ch.tex"), "chapter and more")
        XCTAssertEqual(try fm.contentsOfDirectory(atPath: url("part").path), ["ch.tex"])
    }

    // MARK: - RequestOrigin

    func testRequestOriginAppliesOnlyToItsProjectDocumentAndRevision() throws {
        let generation = UUID()
        let a1 = try snapshot("a", revision: 1)
        let origin = RequestOrigin(generation: generation, snapshot: a1)

        XCTAssertTrue(origin.isCurrent(generation: generation, snapshot: a1))
        // Edited since: still the same document, no longer the same text.
        XCTAssertTrue(origin.matches(generation: generation, snapshot: try snapshot("a", revision: 2)))
        XCTAssertFalse(origin.isCurrent(generation: generation, snapshot: try snapshot("a", revision: 2)))
        // Another tab, or the same relative path in a reopened or other project.
        XCTAssertFalse(origin.matches(generation: generation, snapshot: try snapshot("b", revision: 1)))
        XCTAssertFalse(origin.matches(generation: UUID(), snapshot: a1))
        XCTAssertFalse(origin.matches(generation: generation, snapshot: nil))
        XCTAssertFalse(RequestOrigin(generation: generation, snapshot: nil).matches(generation: generation, snapshot: a1))
        XCTAssertTrue(RequestOrigin(generation: generation, snapshot: nil).isCurrent(generation: generation, snapshot: nil))
    }

    // MARK: - Helpers

    private func url(_ path: String) -> URL { root.appendingPathComponent(path) }

    private func write(_ text: String, _ path: String) throws {
        try Data(text.utf8).write(to: url(path))
    }

    private func read(_ path: String) throws -> String {
        try String(contentsOf: url(path), encoding: .utf8)
    }

    private func snapshot(_ id: String, revision: UInt64) throws -> DocumentSnapshot {
        DocumentSnapshot(
            documentID: try StableDocumentID(rawValue: id),
            path: try NormalizedRelativePath(rawValue: "main.tex"),
            revision: revision,
            text: "",
            diskBaselineHash: .hashing(""),
            contentHash: .hashing(""),
            saveState: .clean,
            conflict: nil
        )
    }
}
