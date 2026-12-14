import BuildCore
import Foundation
import XCTest

final class FileStampTests: XCTestCase {
    /// The read returns the bytes with the stamp of the version read; a
    /// pipe, a link or a folder at the path is refused without blocking.
    func testReadRegularFileRefusesAnythingButARegularFile() throws {
        let manager = FileManager.default
        let directory = manager.temporaryDirectory.appendingPathComponent("pitex-stamp-\(UUID().uuidString)")
        try manager.createDirectory(at: directory, withIntermediateDirectories: true)
        defer { try? manager.removeItem(at: directory) }
        let file = directory.appendingPathComponent("main.tex")
        try Data("text".utf8).write(to: file)
        let read = try XCTUnwrap(FileStamp.readRegularFile(file))
        XCTAssertEqual(read.data, Data("text".utf8))
        XCTAssertEqual(read.stamp, try FileStamp.of(file))

        let fifo = directory.appendingPathComponent("pipe")
        XCTAssertEqual(mkfifo(fifo.path, 0o600), 0)
        let link = directory.appendingPathComponent("link")
        try manager.createSymbolicLink(at: link, withDestinationURL: file)
        for refused in [fifo, link, directory, directory.appendingPathComponent("missing")] {
            XCTAssertNil(FileStamp.readRegularFile(refused), refused.lastPathComponent)
        }
        XCTAssertEqual(try FileStamp.of(link)?.isRegularFile, false)
        XCTAssertNil(try FileStamp.of(directory.appendingPathComponent("missing")))
    }

    /// Following links, the read gives the target's stamp and bytes; a
    /// pipe, a folder or a file past the cap keeps its stamp but is not read,
    /// so it never blocks.
    func testReadFollowingLinksStampsWhateverIsThereAndReadsOnlyBoundedFiles() throws {
        let manager = FileManager.default
        let directory = manager.temporaryDirectory.appendingPathComponent("pitex-stamp-\(UUID().uuidString)")
        try manager.createDirectory(at: directory, withIntermediateDirectories: true)
        defer { try? manager.removeItem(at: directory) }
        let file = directory.appendingPathComponent("chapter.tex")
        try Data("\\newcommand{\\R}{x}".utf8).write(to: file)
        let link = directory.appendingPathComponent("link.tex")
        try manager.createSymbolicLink(at: link, withDestinationURL: file)
        let read = try XCTUnwrap(FileStamp.readFollowingLinks(link, maxBytes: 1 << 20))
        XCTAssertEqual(read.data, try Data(contentsOf: file))
        XCTAssertEqual(read.stamp, try FileStamp.of(file))
        XCTAssertEqual(try FileStamp.of(link, followingLinks: true), try FileStamp.of(file))

        let fifo = directory.appendingPathComponent("pipe.tex")
        XCTAssertEqual(mkfifo(fifo.path, 0o600), 0)
        for unread in [fifo, directory] {
            let stamped = try XCTUnwrap(FileStamp.readFollowingLinks(unread, maxBytes: 1 << 20), unread.lastPathComponent)
            XCTAssertNil(stamped.data, unread.lastPathComponent)
        }
        XCTAssertNil(try XCTUnwrap(FileStamp.readFollowingLinks(file, maxBytes: 3)).data)
        XCTAssertEqual(FileStamp.regularFile(link), try FileStamp.of(file))
        XCTAssertNil(FileStamp.regularFile(fifo))
        XCTAssertNil(FileStamp.regularFile(directory))
        // Just written: recent now, settled a few seconds on.
        let fresh = try XCTUnwrap(FileStamp.regularFile(file))
        XCTAssertTrue(fresh.isRecent(Date()))
        XCTAssertFalse(fresh.isRecent(Date().addingTimeInterval(3)))
        XCTAssertNil(FileStamp.readFollowingLinks(directory.appendingPathComponent("missing.tex"), maxBytes: 1 << 20))
    }

    /// A rewrite that keeps the size and puts the modification time back
    /// still changes the stamp; a file renamed over the path changes the
    /// identity.
    func testStampSeesRewritesThatKeepSizeAndDate() throws {
        let manager = FileManager.default
        let directory = manager.temporaryDirectory.appendingPathComponent("pitex-stamp-\(UUID().uuidString)")
        try manager.createDirectory(at: directory, withIntermediateDirectories: true)
        defer { try? manager.removeItem(at: directory) }
        let file = directory.appendingPathComponent("main.tex")
        try Data("base".utf8).write(to: file)
        let before = try XCTUnwrap(try FileStamp.of(file))
        var info = stat()
        XCTAssertEqual(lstat(file.path, &info), 0)
        Thread.sleep(forTimeInterval: 0.01)
        try Data("mine".utf8).write(to: file)
        #if canImport(Darwin)
        var times = [info.st_atimespec, info.st_mtimespec]
        #else
        var times = [info.st_atim, info.st_mtim]
        #endif
        XCTAssertEqual(utimensat(AT_FDCWD, file.path, &times, 0), 0)
        let rewritten = try XCTUnwrap(try FileStamp.of(file))
        XCTAssertEqual(rewritten.size, before.size)
        XCTAssertEqual(rewritten.modified, before.modified)
        XCTAssertEqual(rewritten.identity, before.identity)
        XCTAssertNotEqual(rewritten, before)

        try Data("next".utf8).write(to: file, options: .atomic)
        XCTAssertNotEqual(try FileStamp.of(file)?.identity, before.identity)
    }
}
