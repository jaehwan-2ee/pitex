import AppPorts
import Foundation
import XCTest
#if canImport(Darwin)
import Darwin
#elseif canImport(Glibc)
import Glibc
#endif

final class BundledSkillsSyncTests: XCTestCase {
    private var root: URL!

    override func setUpWithError() throws {
        root = FileManager.default.temporaryDirectory
            .appendingPathComponent("pitex-bundled-skills-\(UUID().uuidString)", isDirectory: true)
        try FileManager.default.createDirectory(at: root, withIntermediateDirectories: true)
    }

    override func tearDownWithError() throws {
        if let root {
            restorePermissions(under: root)
            try? FileManager.default.removeItem(at: root)
        }
    }

    private func writeText(_ text: String, to url: URL, mode: mode_t? = nil) throws {
        try FileManager.default.createDirectory(at: url.deletingLastPathComponent(), withIntermediateDirectories: true)
        try Data(text.utf8).write(to: url, options: .atomic)
        if let mode {
            XCTAssertEqual(chmod(url.path, mode), 0)
        }
    }

    private func readText(_ url: URL) throws -> String {
        String(decoding: try Data(contentsOf: url), as: UTF8.self)
    }

    private func fileMode(_ url: URL) -> mode_t? {
        var info = stat()
        guard lstat(url.path, &info) == 0 else { return nil }
        return info.st_mode & 0o777
    }

    private func readManifest(in skillDirectory: URL) throws -> [String: String] {
        let url = skillDirectory.appendingPathComponent(BundledSkillsSync.manifestFileName)
        let data = try Data(contentsOf: url)
        return try XCTUnwrap(JSONSerialization.jsonObject(with: data) as? [String: String])
    }

    private func restorePermissions(under directory: URL) {
        _ = chmod(directory.path, 0o755)
        guard let entries = try? FileManager.default.contentsOfDirectory(atPath: directory.path) else { return }
        for name in entries {
            let child = directory.appendingPathComponent(name)
            var info = stat()
            guard lstat(child.path, &info) == 0 else { continue }
            switch info.st_mode & S_IFMT {
            case S_IFDIR:
                restorePermissions(under: child)
            case S_IFREG:
                _ = chmod(child.path, 0o644)
            default:
                continue
            }
        }
    }

    func testFreshInstallCopiesNestedFilesPreservesExecutableBitAndWritesManifest() throws {
        let bundled = root.appendingPathComponent("bundled", isDirectory: true)
        let dest = root.appendingPathComponent("skills", isDirectory: true)

        try writeText("# Skill v1\n", to: bundled.appendingPathComponent("citation-management/SKILL.md"))
        try writeText("#!/bin/sh\necho ok\n", to: bundled.appendingPathComponent("citation-management/scripts/run.sh"), mode: 0o755)
        try writeText("ignored", to: bundled.appendingPathComponent(".hidden/SKILL.md"))
        try writeText("not a dir", to: bundled.appendingPathComponent("README.txt"))

        try BundledSkillsSync.install(from: bundled, to: dest)

        let installed = dest.appendingPathComponent("citation-management", isDirectory: true)
        XCTAssertEqual(try readText(installed.appendingPathComponent("SKILL.md")), "# Skill v1\n")
        XCTAssertEqual(try readText(installed.appendingPathComponent("scripts/run.sh")), "#!/bin/sh\necho ok\n")
        let scriptMode = try XCTUnwrap(fileMode(installed.appendingPathComponent("scripts/run.sh")))
        XCTAssertNotEqual(scriptMode & 0o111, 0, "executable bit should be preserved on bundled scripts")
        XCTAssertFalse(FileManager.default.fileExists(atPath: dest.appendingPathComponent(".hidden").path))
        XCTAssertFalse(FileManager.default.fileExists(atPath: dest.appendingPathComponent("README.txt").path))

        let manifest = try readManifest(in: installed)
        XCTAssertEqual(Set(manifest.keys), ["SKILL.md", "scripts/run.sh"])
        XCTAssertEqual(manifest["SKILL.md"]?.count, 64)
    }

    func testRerunPreservesUserEditsToBundledFilesAndUserAddedFiles() throws {
        let bundled = root.appendingPathComponent("bundled", isDirectory: true)
        let dest = root.appendingPathComponent("skills", isDirectory: true)

        try writeText("# Citation Management\n", to: bundled.appendingPathComponent("citation-management/SKILL.md"))
        try writeText("helper v1\n", to: bundled.appendingPathComponent("citation-management/helper.txt"))

        try BundledSkillsSync.install(from: bundled, to: dest)

        let installed = dest.appendingPathComponent("citation-management", isDirectory: true)
        try writeText("# Citation Management\nMY EDIT\n", to: installed.appendingPathComponent("SKILL.md"))
        try writeText("MY NOTES\n", to: installed.appendingPathComponent("my-notes.md"))
        try writeText("MY RULE\n", to: installed.appendingPathComponent("R22D-05.md"))
        try writeText("nested user note\n", to: installed.appendingPathComponent("notes/custom.md"))

        try BundledSkillsSync.install(from: bundled, to: dest)

        XCTAssertEqual(try readText(installed.appendingPathComponent("SKILL.md")), "# Citation Management\nMY EDIT\n")
        XCTAssertEqual(try readText(installed.appendingPathComponent("my-notes.md")), "MY NOTES\n")
        XCTAssertEqual(try readText(installed.appendingPathComponent("R22D-05.md")), "MY RULE\n")
        XCTAssertEqual(try readText(installed.appendingPathComponent("notes/custom.md")), "nested user note\n")
        XCTAssertEqual(try readText(installed.appendingPathComponent("helper.txt")), "helper v1\n")

        let manifest = try readManifest(in: installed)
        XCTAssertNil(manifest["SKILL.md"], "user-edited bundled file must not be recorded in manifest")
        XCTAssertNotNil(manifest["helper.txt"])
    }

    func testBundledUpdateRefreshesUnmodifiedFilesAddsNewOnesAndPreservesUserEdits() throws {
        let bundledV1 = root.appendingPathComponent("bundled-v1", isDirectory: true)
        let bundledV2 = root.appendingPathComponent("bundled-v2", isDirectory: true)
        let dest = root.appendingPathComponent("skills", isDirectory: true)

        try writeText("v1 skill\n", to: bundledV1.appendingPathComponent("humanizer/SKILL.md"))
        try writeText("v1 helper\n", to: bundledV1.appendingPathComponent("humanizer/helper.txt"))

        try BundledSkillsSync.install(from: bundledV1, to: dest)

        let installed = dest.appendingPathComponent("humanizer", isDirectory: true)
        try writeText("my custom skill\n", to: installed.appendingPathComponent("SKILL.md"))
        try writeText("my custom rules\n", to: installed.appendingPathComponent("custom.md"))

        try writeText("v2 skill\n", to: bundledV2.appendingPathComponent("humanizer/SKILL.md"))
        try writeText("v2 helper\n", to: bundledV2.appendingPathComponent("humanizer/helper.txt"))
        try writeText("v2 new\n", to: bundledV2.appendingPathComponent("humanizer/sub/new.txt"))

        try BundledSkillsSync.install(from: bundledV2, to: dest)

        XCTAssertEqual(try readText(installed.appendingPathComponent("SKILL.md")), "my custom skill\n")
        XCTAssertEqual(try readText(installed.appendingPathComponent("custom.md")), "my custom rules\n")
        XCTAssertEqual(try readText(installed.appendingPathComponent("helper.txt")), "v2 helper\n")
        XCTAssertEqual(try readText(installed.appendingPathComponent("sub/new.txt")), "v2 new\n")
    }

    func testObsoleteBundledFilesRemovedOnlyWhenUnmodifiedAndEmptySubdirsPruned() throws {
        let bundledV1 = root.appendingPathComponent("bundled-v1", isDirectory: true)
        let bundledV2 = root.appendingPathComponent("bundled-v2", isDirectory: true)
        let dest = root.appendingPathComponent("skills", isDirectory: true)

        try writeText("v1 skill\n", to: bundledV1.appendingPathComponent("doctor/SKILL.md"))
        try writeText("old untouched\n", to: bundledV1.appendingPathComponent("doctor/obsolete/deep/unmodified.txt"))
        try writeText("old edited\n", to: bundledV1.appendingPathComponent("doctor/kept/edited.txt"))
        try writeText("old sibling\n", to: bundledV1.appendingPathComponent("doctor/shared/drop.txt"))

        try BundledSkillsSync.install(from: bundledV1, to: dest)

        let installed = dest.appendingPathComponent("doctor", isDirectory: true)
        try writeText("user changed this\n", to: installed.appendingPathComponent("kept/edited.txt"))
        try writeText("user file\n", to: installed.appendingPathComponent("shared/keep-me.txt"))

        try writeText("v2 skill\n", to: bundledV2.appendingPathComponent("doctor/SKILL.md"))

        try BundledSkillsSync.install(from: bundledV2, to: dest)

        XCTAssertEqual(try readText(installed.appendingPathComponent("SKILL.md")), "v2 skill\n")
        XCTAssertFalse(FileManager.default.fileExists(atPath: installed.appendingPathComponent("obsolete/deep/unmodified.txt").path))
        XCTAssertFalse(FileManager.default.fileExists(atPath: installed.appendingPathComponent("obsolete").path),
                       "empty obsolete subdirectories should be pruned")
        XCTAssertEqual(try readText(installed.appendingPathComponent("kept/edited.txt")), "user changed this\n")
        XCTAssertFalse(FileManager.default.fileExists(atPath: installed.appendingPathComponent("shared/drop.txt").path))
        XCTAssertEqual(try readText(installed.appendingPathComponent("shared/keep-me.txt")), "user file\n")
        XCTAssertTrue(FileManager.default.fileExists(atPath: installed.path), "skill root must never be pruned")
    }

    func testLegacyMarkerMigrationPreservesEditsRemovesMarkerAndEnablesFutureUpdates() throws {
        let bundledV1 = root.appendingPathComponent("bundled-v1", isDirectory: true)
        let bundledV2 = root.appendingPathComponent("bundled-v2", isDirectory: true)
        let dest = root.appendingPathComponent("skills", isDirectory: true)
        let installed = dest.appendingPathComponent("humanizer", isDirectory: true)

        try writeText("v1 skill\n", to: bundledV1.appendingPathComponent("humanizer/SKILL.md"))
        try writeText("v1 helper\n", to: bundledV1.appendingPathComponent("humanizer/helper.txt"))
        try writeText("v1 extra\n", to: bundledV1.appendingPathComponent("humanizer/extra.txt"))

        // Simulate a legacy installation with `.pitex-bundled-skill` and no manifest:
        // SKILL.md was edited by the user, helper.txt matches v1, extra.txt is missing, custom.md was added.
        try writeText("pitex-bundled-skill\n", to: installed.appendingPathComponent(BundledSkillsSync.legacyMarkerFileName))
        try writeText("user edited skill\n", to: installed.appendingPathComponent("SKILL.md"))
        try writeText("v1 helper\n", to: installed.appendingPathComponent("helper.txt"))
        try writeText("user notes\n", to: installed.appendingPathComponent("custom.md"))

        try BundledSkillsSync.install(from: bundledV1, to: dest)

        XCTAssertEqual(try readText(installed.appendingPathComponent("SKILL.md")), "user edited skill\n")
        XCTAssertEqual(try readText(installed.appendingPathComponent("helper.txt")), "v1 helper\n")
        XCTAssertEqual(try readText(installed.appendingPathComponent("extra.txt")), "v1 extra\n")
        XCTAssertEqual(try readText(installed.appendingPathComponent("custom.md")), "user notes\n")
        XCTAssertFalse(
            FileManager.default.fileExists(atPath: installed.appendingPathComponent(BundledSkillsSync.legacyMarkerFileName).path),
            "legacy marker should be removed once manifest is written"
        )
        let manifest = try readManifest(in: installed)
        XCTAssertNil(manifest["SKILL.md"])
        XCTAssertNotNil(manifest["helper.txt"])
        XCTAssertNotNil(manifest["extra.txt"])

        // Subsequent v2 update rolls out automatically for unmodified files while keeping user edits.
        try writeText("v2 skill\n", to: bundledV2.appendingPathComponent("humanizer/SKILL.md"))
        try writeText("v2 helper\n", to: bundledV2.appendingPathComponent("humanizer/helper.txt"))

        try BundledSkillsSync.install(from: bundledV2, to: dest)

        XCTAssertEqual(try readText(installed.appendingPathComponent("SKILL.md")), "user edited skill\n")
        XCTAssertEqual(try readText(installed.appendingPathComponent("helper.txt")), "v2 helper\n")
        XCTAssertFalse(FileManager.default.fileExists(atPath: installed.appendingPathComponent("extra.txt").path))
        XCTAssertEqual(try readText(installed.appendingPathComponent("custom.md")), "user notes\n")
    }

    func testUserOwnedSkillDirectoryOfSameNameIsCompletelyUntouched() throws {
        let bundled = root.appendingPathComponent("bundled", isDirectory: true)
        let dest = root.appendingPathComponent("skills", isDirectory: true)
        let userOwned = dest.appendingPathComponent("humanizer", isDirectory: true)

        try writeText("bundled skill\n", to: bundled.appendingPathComponent("humanizer/SKILL.md"))
        try writeText("bundled helper\n", to: bundled.appendingPathComponent("humanizer/helper.txt"))
        try writeText("my own skill\n", to: userOwned.appendingPathComponent("SKILL.md"))

        try BundledSkillsSync.install(from: bundled, to: dest)

        XCTAssertEqual(try readText(userOwned.appendingPathComponent("SKILL.md")), "my own skill\n")
        XCTAssertFalse(FileManager.default.fileExists(atPath: userOwned.appendingPathComponent("helper.txt").path))
        XCTAssertFalse(FileManager.default.fileExists(atPath: userOwned.appendingPathComponent(BundledSkillsSync.manifestFileName).path))
        XCTAssertFalse(FileManager.default.fileExists(atPath: userOwned.appendingPathComponent(BundledSkillsSync.legacyMarkerFileName).path))
    }

    func testReadOnlyFilesAndDirectoriesDoNotCrashAndAtomicReplaceUpdates0444Files() throws {
        let bundledV1 = root.appendingPathComponent("bundled-v1", isDirectory: true)
        let bundledV2 = root.appendingPathComponent("bundled-v2", isDirectory: true)
        let dest = root.appendingPathComponent("skills", isDirectory: true)

        try writeText("v1 readonly\n", to: bundledV1.appendingPathComponent("ro/readonly.txt"))
        try writeText("v1 secret\n", to: bundledV1.appendingPathComponent("ro/unreadable.txt"))
        try writeText("v1 dirfile\n", to: bundledV1.appendingPathComponent("ro/locked/file.txt"))

        try BundledSkillsSync.install(from: bundledV1, to: dest)

        let installed = dest.appendingPathComponent("ro", isDirectory: true)
        XCTAssertEqual(chmod(installed.appendingPathComponent("readonly.txt").path, 0o444), 0)
        XCTAssertEqual(chmod(installed.appendingPathComponent("unreadable.txt").path, 0o000), 0)
        XCTAssertEqual(chmod(installed.appendingPathComponent("locked").path, 0o555), 0)

        try writeText("v2 readonly\n", to: bundledV2.appendingPathComponent("ro/readonly.txt"))
        try writeText("v2 secret\n", to: bundledV2.appendingPathComponent("ro/unreadable.txt"))
        try writeText("v2 dirfile\n", to: bundledV2.appendingPathComponent("ro/locked/file.txt"))
        try writeText("v2 added\n", to: bundledV2.appendingPathComponent("ro/locked/new.txt"))

        try BundledSkillsSync.install(from: bundledV2, to: dest)

        // Atomic write replaces 0o444 unmodified file cleanly via rename.
        XCTAssertEqual(try readText(installed.appendingPathComponent("readonly.txt")), "v2 readonly\n")

        // When permissions are restored, previously blocked entries retry and succeed because prevManifest was kept.
        XCTAssertEqual(chmod(installed.appendingPathComponent("unreadable.txt").path, 0o644), 0)
        XCTAssertEqual(chmod(installed.appendingPathComponent("locked").path, 0o755), 0)
        XCTAssertEqual(try readText(installed.appendingPathComponent("locked/file.txt")), "v1 dirfile\n")

        try BundledSkillsSync.install(from: bundledV2, to: dest)

        XCTAssertEqual(try readText(installed.appendingPathComponent("unreadable.txt")), "v2 secret\n")
        XCTAssertEqual(try readText(installed.appendingPathComponent("locked/file.txt")), "v2 dirfile\n")
        XCTAssertEqual(try readText(installed.appendingPathComponent("locked/new.txt")), "v2 added\n")
    }

    func testSymlinksAreNeverFollowedOrWrittenThrough() throws {
        let bundled = root.appendingPathComponent("bundled", isDirectory: true)
        let dest = root.appendingPathComponent("skills", isDirectory: true)
        let outside = root.appendingPathComponent("outside", isDirectory: true)

        try writeText("outside target dir\n", to: outside.appendingPathComponent("dir/SKILL.md"))
        try writeText("outside file\n", to: outside.appendingPathComponent("secret.txt"))
        try writeText("outside sub\n", to: outside.appendingPathComponent("sub/file.txt"))
        try writeText("outside manifest\n", to: outside.appendingPathComponent("manifest.json"))

        // 1. Symlinked target skill directory.
        try writeText("bundled a\n", to: bundled.appendingPathComponent("symdir/SKILL.md"))
        try FileManager.default.createDirectory(at: dest, withIntermediateDirectories: true)
        try FileManager.default.createSymbolicLink(
            at: dest.appendingPathComponent("symdir"),
            withDestinationURL: outside.appendingPathComponent("dir")
        )

        // 2. Managed skill with symlinked file, symlinked subdir, and symlinked manifest.
        try writeText("bundled b\n", to: bundled.appendingPathComponent("mixed/SKILL.md"))
        try writeText("bundled sub\n", to: bundled.appendingPathComponent("mixed/sub/file.txt"))
        try writeText("bundled ok\n", to: bundled.appendingPathComponent("mixed/ok.txt"))

        let mixed = dest.appendingPathComponent("mixed", isDirectory: true)
        try writeText("pitex-bundled-skill\n", to: mixed.appendingPathComponent(BundledSkillsSync.legacyMarkerFileName))
        try FileManager.default.createSymbolicLink(
            at: mixed.appendingPathComponent("SKILL.md"),
            withDestinationURL: outside.appendingPathComponent("secret.txt")
        )
        try FileManager.default.createSymbolicLink(
            at: mixed.appendingPathComponent("sub"),
            withDestinationURL: outside.appendingPathComponent("sub")
        )
        try FileManager.default.createSymbolicLink(
            at: mixed.appendingPathComponent(BundledSkillsSync.manifestFileName),
            withDestinationURL: outside.appendingPathComponent("manifest.json")
        )

        try BundledSkillsSync.install(from: bundled, to: dest)

        XCTAssertEqual(try readText(outside.appendingPathComponent("dir/SKILL.md")), "outside target dir\n")
        XCTAssertEqual(try readText(outside.appendingPathComponent("secret.txt")), "outside file\n")
        XCTAssertEqual(try readText(outside.appendingPathComponent("sub/file.txt")), "outside sub\n")
        XCTAssertEqual(try readText(outside.appendingPathComponent("manifest.json")), "outside manifest\n")
        XCTAssertEqual(try readText(mixed.appendingPathComponent("ok.txt")), "bundled ok\n")
    }

    func testTamperedManifestCannotDeleteFilesOutsideSkillDirectory() throws {
        let bundled = root.appendingPathComponent("bundled", isDirectory: true)
        let dest = root.appendingPathComponent("skills", isDirectory: true)
        let skill = dest.appendingPathComponent("humanizer", isDirectory: true)
        let outside = dest.appendingPathComponent("escape.txt")

        try writeText("v1 skill\n", to: bundled.appendingPathComponent("humanizer/SKILL.md"))
        try BundledSkillsSync.install(from: bundled, to: dest)

        try writeText("do not delete\n", to: outside)

        // Compute the exact SHA-256 of `outside` by installing a temporary skill containing the same content.
        let hashProbe = root.appendingPathComponent("probe", isDirectory: true)
        let probeDest = root.appendingPathComponent("probe-dest", isDirectory: true)
        try writeText("do not delete\n", to: hashProbe.appendingPathComponent("p/x.txt"))
        try BundledSkillsSync.install(from: hashProbe, to: probeDest)
        let exactHash = try XCTUnwrap(try readManifest(in: probeDest.appendingPathComponent("p"))["x.txt"])

        let tampered: [String: String] = [
            "../escape.txt": exactHash,
            "/tmp/nope.txt": exactHash,
            "sub/../escape.txt": exactHash,
            BundledSkillsSync.manifestFileName: exactHash,
        ]
        let tamperedData = try JSONSerialization.data(withJSONObject: tampered, options: [.prettyPrinted, .sortedKeys])
        try tamperedData.write(to: skill.appendingPathComponent(BundledSkillsSync.manifestFileName), options: .atomic)

        try BundledSkillsSync.install(from: bundled, to: dest)

        XCTAssertEqual(try readText(outside), "do not delete\n")
        XCTAssertTrue(FileManager.default.fileExists(atPath: skill.appendingPathComponent(BundledSkillsSync.manifestFileName).path))
    }
}
