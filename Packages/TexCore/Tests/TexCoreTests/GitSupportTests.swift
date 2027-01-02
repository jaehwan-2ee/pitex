import BuildCore
import RemoteCore
import XCTest
@testable import GitCore
#if canImport(Darwin)
import Darwin
#elseif canImport(Glibc)
import Glibc
#endif

final class GitSupportTests: XCTestCase {
    func testReferencesIncludeDetachedHEADAndIgnoreNotes() {
        let refs = GitSupport.parseReferences("a HEAD\na refs/heads/main\nb refs/heads/topic/name\nc refs/notes/ai\nd refs/remotes/origin/main\ne refs/tags/v1\n")
        XCTAssertEqual(refs.branches, ["main", "topic/name"])
        XCTAssertEqual(refs.fingerprint, "a HEAD\na refs/heads/main\nb refs/heads/topic/name\nd refs/remotes/origin/main\ne refs/tags/v1")
    }

    func testOnlyWorktreeRewritesRequireMirrorPull() {
        for args in [GitSupport.stageAllArgs(), GitSupport.unstageAllArgs(), GitSupport.unstageNoHeadArgs("a"),
                     GitSupport.untrackLiveOutputArgs, GitSupport.fetchArgs, GitSupport.pushArgs, GitSupport.initArgs] {
            XCTAssertFalse(GitSupport.changesWorktree(args), "\(args)")
        }
        for args in [GitSupport.pullArgs, GitSupport.switchArgs("main"), GitSupport.createBranchArgs("new"),
                     GitSupport.discardArgs("a"), GitSupport.removeFileArgs("a"), GitSupport.cleanArgs("a"),
                     ["restore", "--staged", "--worktree", "--", "a"], ["reset", "--hard"], ["checkout-index", "-u", "--", "a"],
                     GitSupport.commitArgs("message", all: false)] {
            XCTAssertTrue(GitSupport.changesWorktree(args), "\(args)")
        }
    }

    func testCommitWithNothingStagedCommitsTrackedChangesOnly() {
        func status(staged: [GitChange], unstaged: [GitChange]) -> GitStatus {
            GitStatus(root: "/p", repoName: "p", branch: "main", upstream: nil, ahead: 0, behind: 0,
                      staged: staged, unstaged: unstaged)
        }
        let edited = GitChange(path: "main.tex", originalPath: nil, kind: .modified, staged: false)
        let output = GitChange(path: ".pitex-live/", originalPath: nil, kind: .untracked, staged: false)
        XCTAssertEqual(GitSupport.commitSteps(status: status(staged: [], unstaged: [edited, output]), message: " Fix "),
                       [GitSupport.untrackLiveOutputArgs, ["commit", "-am", "Fix"]])
        XCTAssertNil(GitSupport.commitSteps(status: status(staged: [], unstaged: [output]), message: "Fix"))
        let staged = GitChange(path: "main.tex", originalPath: nil, kind: .modified, staged: true)
        XCTAssertEqual(GitSupport.commitSteps(status: status(staged: [staged], unstaged: [output]), message: "Fix"),
                       [GitSupport.untrackLiveOutputArgs, ["commit", "-m", "Fix"]])
        XCTAssertNil(GitSupport.commitSteps(status: status(staged: [staged], unstaged: []), message: "  "))
        // `commit -a` would commit an unmerged file with its conflict markers and call it resolved.
        let unmerged = GitChange(path: "intro.tex", originalPath: nil, kind: .conflicted, staged: false)
        XCTAssertNil(GitSupport.commitSteps(status: status(staged: [], unstaged: [edited, unmerged]), message: "Fix"))
        XCTAssertEqual(GitSupport.commitSteps(status: status(staged: [staged], unstaged: [unmerged]), message: "Fix"),
                       [GitSupport.untrackLiveOutputArgs, ["commit", "-m", "Fix"]])
        // Newly added/copied .pitex-live paths vanish on rm --cached, so they do not count as staged.
        let addedLive = GitChange(path: ".pitex-live/main/main.pdf", originalPath: nil, kind: .added, staged: true)
        let copiedLive = GitChange(path: "sub/.pitex-live/main/main.pdf", originalPath: nil, kind: .copied, staged: true)
        XCTAssertNil(GitSupport.commitSteps(status: status(staged: [addedLive], unstaged: []), message: "Fix"))
        XCTAssertEqual(GitSupport.commitSteps(status: status(staged: [addedLive, copiedLive], unstaged: [edited]), message: "Fix"),
                       [GitSupport.untrackLiveOutputArgs, ["commit", "-am", "Fix"]])
        XCTAssertNil(GitSupport.commitSteps(status: status(staged: [addedLive], unstaged: [edited, unmerged]), message: "Fix"))
        XCTAssertNotNil(GitSupport.commitFailureRollbackArgs(status: status(staged: [addedLive], unstaged: [edited])))
        let modifiedLive = GitChange(path: ".pitex-live/main/main.pdf", originalPath: nil, kind: .modified, staged: true)
        XCTAssertEqual(GitSupport.commitSteps(status: status(staged: [modifiedLive], unstaged: []), message: "Fix"),
                       [GitSupport.untrackLiveOutputArgs, ["commit", "-m", "Fix"]])
        XCTAssertNil(GitSupport.commitFailureRollbackArgs(status: status(staged: [modifiedLive], unstaged: [])))
    }

    /// R12M-04: what the list showed against what Commit would take now.
    func testCommitScopeChangesWhenOtherFilesWouldGoIn() {
        func status(_ raw: String) -> GitStatus { GitSupport.parseStatus(raw, root: "/p") }
        let stagedOne = status("M  chapter.tex\0 M private-notes.tex\0")
        for (name, now) in [
            ("emptied elsewhere: commit -a would take the notes", " M chapter.tex\0 M private-notes.tex\0"),
            ("one more file staged elsewhere", "M  chapter.tex\0M  private-notes.tex\0"),
            ("another file staged instead", " M chapter.tex\0M  private-notes.tex\0"),
            ("the staged change is now a deletion", "D  chapter.tex\0 M private-notes.tex\0"),
        ] {
            XCTAssertTrue(GitSupport.commitScopeChanged(shown: stagedOne, now: status(now)), name)
        }
        for (name, now) in [
            ("nothing moved", "M  chapter.tex\0 M private-notes.tex\0"),
            ("an unstaged edit does not go in", "M  chapter.tex\0 M private-notes.tex\0 M other.tex\0?? new.tex\0"),
            ("live output is untracked first", "M  chapter.tex\0A  .pitex-live/main/main.pdf\0 M private-notes.tex\0"),
        ] {
            XCTAssertFalse(GitSupport.commitScopeChanged(shown: stagedOne, now: status(now)), name)
        }
        // Nothing staged: Commit takes every tracked change on purpose.
        let all = status(" M chapter.tex\0?? new.tex\0")
        XCTAssertFalse(GitSupport.commitScopeChanged(
            shown: all, now: status(" M chapter.tex\0 M .pitex-live/main/main.pdf\0?? new.tex\0?? b.tex\0")))
        XCTAssertTrue(GitSupport.commitScopeChanged(shown: all, now: status(" M chapter.tex\0 M private-notes.tex\0")))
        XCTAssertTrue(GitSupport.commitScopeChanged(shown: all, now: status("M  chapter.tex\0")))
        XCTAssertTrue(GitSupport.commitScopeChanged(shown: all, now: status(" M chapter.tex\0UU .pitex-live/main/main.pdf\0")), "a merge began")
    }

    func testGitScopeDistinguishesCanonicallyEquivalentPathBytes() throws {
        func status(_ raw: String) -> GitStatus { GitSupport.parseStatus(raw, root: "/p") }
        let nfc = "caf\u{e9}.tex", nfd = "cafe\u{301}.tex"
        for pattern in ["A  file\0", " M file\0", "R  file\0old.tex\0", "R  new.tex\0file\0"] {
            let shown = status(pattern.replacingOccurrences(of: "file", with: nfc))
            let changed = pattern.replacingOccurrences(of: "file", with: nfd)
            XCTAssertFalse(GitSupport.commitScopeChanged(shown: shown, now: shown))
            XCTAssertTrue(GitSupport.commitScopeChanged(shown: shown, now: status(changed)))
            let row = try XCTUnwrap((shown.staged + shown.unstaged).first)
            XCTAssertNotNil(GitSupport.rowRefusal(row, probe: changed))
        }
    }

    /// R12M-04: after a `git reset` elsewhere the fresh status alone would run
    /// `commit -am`, which takes the file the user left out.
    func testAStagedListEmptiedElsewhereIsNotCommittedWhole() throws {
        let repo = try Repository()
        defer { try? FileManager.default.removeItem(at: repo.root) }
        for name in ["chapter.tex", "private-notes.tex"] { try repo.write(name, "one\n") }
        try repo.commit()
        for name in ["chapter.tex", "private-notes.tex"] { try repo.write(name, "two\n") }
        try repo.git(GitSupport.stageArgs("chapter.tex"))
        let shown = try repo.rows()
        try repo.git(["reset", "-q"])
        let emptied = try repo.rows()
        XCTAssertEqual(GitSupport.commitSteps(status: emptied, message: "Edit")?.last, ["commit", "-am", "Edit"])
        XCTAssertTrue(GitSupport.commitScopeChanged(shown: shown, now: emptied))
        // Staged again, the same list commits what it shows.
        try repo.git(GitSupport.stageArgs("chapter.tex"))
        let again = try repo.rows()
        XCTAssertFalse(GitSupport.commitScopeChanged(shown: shown, now: again))
        for step in try XCTUnwrap(GitSupport.commitSteps(status: again, message: "Edit")) { try repo.git(step) }
        XCTAssertEqual(try repo.git(["show", "--name-only", "--format=", "HEAD"]), "chapter.tex\n")
    }

    /// R12M-38: `log.showSignature` prints the check of a signed commit in
    /// front of the hash, the file list and the patch.
    func testASignedCommitReadsTheSameWithShowSignatureOn() throws {
        let repo = try Repository()
        defer { try? FileManager.default.removeItem(at: repo.root) }
        try repo.write("main.tex", "one\n")
        try repo.commit()
        // git shows what the checking program says about any `gpgsig` header:
        // here git's own usage text, so the test needs neither gpg nor a key.
        let plain = try repo.git(["cat-file", "commit", "HEAD"])
        let blank = try XCTUnwrap(plain.range(of: "\n\n"))
        let signature = "\ngpgsig -----BEGIN PGP SIGNATURE-----\n \n x\n -----END PGP SIGNATURE-----\n\n"
        try repo.write("signed", plain.replacingCharacters(in: blank, with: signature))
        let hash = try repo.git(["hash-object", "-t", "commit", "-w", "--no-filters", "signed"])
            .trimmingCharacters(in: .whitespacesAndNewlines)
        try repo.git(["update-ref", "HEAD", hash])
        let off = try [GitSupport.commitDiffArgs(hash), GitSupport.fileDiffArgs(hash, path: "main.tex")].map { try repo.git($0) }
        try repo.git(["config", "log.showSignature", "true"])
        try repo.git(["config", "gpg.program", "git"])
        XCTAssertGreaterThan(try repo.git(["log", "--format=%h"]).split(separator: "\n").count, 1, "git must print the check here")
        let commits = GitSupport.parseLog(try repo.git(GitSupport.logArgs()))
        XCTAssertEqual(commits.map(\.fullHash), [hash])
        XCTAssertEqual(commits.map(\.subject), ["base"])
        XCTAssertTrue(hash.hasPrefix(try XCTUnwrap(commits.first).hash), "\(commits)")
        XCTAssertNil(GitSupport.validateLatexdiffInputs(rev: try XCTUnwrap(commits.first).hash, main: "main.tex"))
        XCTAssertEqual(GitSupport.parseCommitFiles(try repo.git(GitSupport.commitFilesArgs(hash))),
                       [GitCommitFile(path: "main.tex", kind: .added)])
        XCTAssertEqual(try [GitSupport.commitDiffArgs(hash), GitSupport.fileDiffArgs(hash, path: "main.tex")].map { try repo.git($0) }, off)
        XCTAssertEqual(try repo.git(GitSupport.headFileArgs("main.tex")), "one\n", "a blob has no signature")
    }

    func testCommitFilesPreserveNULDelimitedControlCharacters() {
        let renamed = "한글/새\tname\n.tex"
        XCTAssertEqual(GitSupport.parseCommitFiles("M\0a\tname.tex\0R100\0old.tex\0\(renamed)\0A\0 e\u{301}.tex\0"), [
            GitCommitFile(path: "a\tname.tex", kind: .modified),
            GitCommitFile(path: renamed, kind: .renamed),
            GitCommitFile(path: " e\u{301}.tex", kind: .added),
        ])
    }

    /// R18M-18: a renamed file's row shows what changed in it, not the whole file as added.
    func testRenamedCommitFileDiffsAgainstItsOldName() throws {
        let repo = try Repository()
        defer { try? FileManager.default.removeItem(at: repo.root) }
        let lines = (1...6).map { "line \($0)\n" }
        try repo.write("intro [1].tex", lines.joined())
        try repo.write("intro 1.tex", "sibling\n")
        try repo.git(["add", "--all"])
        try repo.commit()
        try repo.git(["mv", "intro [1].tex", "01-intro.tex"])
        try repo.write("01-intro.tex", (lines.dropLast() + ["edited\n"]).joined())
        try repo.write("intro 1.tex", "changed sibling\n")
        try repo.git(["add", "--all"])
        try repo.commit()

        for files in [
            GitSupport.parseCommitFiles(try repo.git(GitSupport.commitFilesArgs("HEAD"))),
            GitSupport.parseCommitFiles(try repo.git(GitSupport.commitFilesArgs("HEAD").filter { $0 != "-z" })),
        ] {
            let file = try XCTUnwrap(files.first { $0.kind == .renamed })
            XCTAssertEqual([file.originalPath, file.path], ["intro [1].tex", "01-intro.tex"])
            XCTAssertEqual(files.filter { $0.kind != .renamed }.map(\.originalPath), [nil])
            let patch = try repo.git(GitSupport.fileDiffArgs("HEAD", path: file.path, originalPath: file.originalPath))
            let rows = GitSupport.parseFileDiff(patch)
            let changed = rows.compactMap { row -> [String?]? in
                guard case let .pair(left, right) = row, left?.kind != .context else { return nil }
                return [left?.text, right?.text]
            }
            XCTAssertEqual(changed, [["line 6", "edited"]])
            XCTAssertFalse(patch.contains("sibling"))
        }
    }

    /// R18M-18: the status decides, since `String` equates names that differ only in Unicode form,
    /// and a copy's source has changes of its own.
    func testCommitFileKeepsTheOldNameOfARenameOnly() {
        let composed = "caf\u{e9}.tex", decomposed = "cafe\u{301}.tex"
        for raw in ["R100\0\(composed)\0\(decomposed)\0C75\0a.tex\0b.tex\0M\0c.tex\0",
                    "R100\t\(composed)\t\(decomposed)\nC75\ta.tex\tb.tex\nM\tc.tex\n"] {
            let files = GitSupport.parseCommitFiles(raw)
            XCTAssertEqual(files.map { $0.originalPath.map { Array($0.utf8) } }, [Array(composed.utf8), nil, nil])
            XCTAssertEqual(files.map { Array($0.path.utf8) }, [decomposed, "b.tex", "c.tex"].map { Array($0.utf8) })
        }
        XCTAssertEqual(GitSupport.fileDiffArgs("abc", path: decomposed, originalPath: composed).suffix(3).map { Array($0.utf8) },
                       ["--", ":(literal)" + composed, ":(literal)" + decomposed].map { Array($0.utf8) })
    }

    func testQuotedPatchPathsAndKindsNeedNoSeparateFileList() {
        XCTAssertTrue(GitSupport.parseCommitDiffSections("").isEmpty)
        XCTAssertTrue(GitSupport.parseCommitDiffSections("\n").isEmpty)
        let raw = """
            diff --git "a/\\303\\244\\tfile.tex" "b/\\303\\244\\tfile.tex"
            new file mode 100644
            --- /dev/null
            +++ "b/\\303\\244\\tfile.tex"
            @@ -0,0 +1 @@
            +new
            diff --git a/old name b/new name
            similarity index 100%
            rename from old name
            rename to new name
            diff --git a/spaced binary.pdf b/spaced binary.pdf
            Binary files a/spaced binary.pdf and b/spaced binary.pdf differ
            diff --git a/link b/link
            old mode 100644
            new mode 120000
            """
        let sections = GitSupport.parseCommitDiffSections(raw)
        XCTAssertEqual(sections.map(\.file.path), ["ä\tfile.tex", "new name", "spaced binary.pdf", "link"])
        XCTAssertEqual(sections.map(\.file.kind), [.added, .renamed, .modified, .typeChanged])
        XCTAssertTrue(sections[2].binary)
    }

    func testQuotedSpacedPatchFilenameBeforeTabSeparator() {
        let raw = "diff --git \"a/\\303\\244 name.tex\" \"b/\\303\\244 name.tex\"\n"
            + "new file mode 100644\n--- /dev/null\n+++ \"b/\\303\\244 name.tex\"\t\n"
            + "@@ -0,0 +1 @@\n+text\n"
        let files = GitSupport.parseCommitDiffSections(raw).map(\.file)
        XCTAssertEqual(files, [GitCommitFile(path: "ä name.tex", kind: .added)])
    }

    func testStatusParsesStagedUnstagedUntracked() {
        let raw = "## main...origin/main [ahead 1, behind 2]\0 M modified.tex\0M  staged.tex\0?? new.tex\0"
        let status = GitSupport.parseStatus(raw, root: "/tmp/paper")
        XCTAssertEqual(status.branch, "main")
        XCTAssertEqual(status.upstream, "origin/main")
        XCTAssertEqual(status.ahead, 1)
        XCTAssertEqual(status.behind, 2)
        XCTAssertEqual(status.repoName, "paper")
        XCTAssertEqual(status.staged, [
            GitChange(path: "staged.tex", originalPath: nil, kind: .modified, staged: true),
        ])
        XCTAssertEqual(status.unstaged.map(\.kind), [.modified, .untracked])
    }

    func testStatusParsesRenamePairAndConflicts() {
        let status = GitSupport.parseStatus("## feature\0R  new.tex\0old.tex\0UU clash.tex\0", root: "/r")
        XCTAssertEqual(status.branch, "feature")
        XCTAssertEqual(status.staged.first?.kind, .renamed)
        XCTAssertEqual(status.staged.first?.originalPath, "old.tex")
        XCTAssertEqual(status.unstaged.first?.kind, .conflicted)
    }

    func testStatusHandlesNoCommitsAndDetached() {
        XCTAssertEqual(GitSupport.parseStatus("## No commits yet on main\0?? a.tex\0", root: "/r").branch, "main")
        XCTAssertEqual(GitSupport.parseStatus("## HEAD (no branch)\0", root: "/r").branch, "HEAD")
    }

    func testStatusPreservesUnicodeAndControlCharactersInPaths() {
        let renamed = "한글/새 👩🏽‍💻\tname\n.tex"
        let original = "옛 이름/e\u{301}.tex"
        let status = GitSupport.parseStatus("## main\0RM \(renamed)\0\(original)\0?? 123.tex\0!! ignored\0X\0", root: "/repo")
        XCTAssertEqual(status.staged, [GitChange(path: renamed, originalPath: original, kind: .renamed, staged: true)])
        XCTAssertEqual(status.unstaged.map(\.path), [renamed, "123.tex"])
    }

    func testLogParsesRefsAndHead() {
        // %h %an %ar %D %s %H %B — the subject is repeated inside %B, so the
        // full message starts with it when there is a body.
        let raw = "abc1234\u{1f}Jane\u{1f}2 days ago\u{1f}HEAD -> main, origin/main, tag: v1.2.0\u{1f}Release v1.2.0\u{1f}abc1234fullhash00\u{1f}Release v1.2.0\n\nBody line one.\nBody line two.\n\u{1e}def5678\u{1f}Bob\u{1f}3 days ago\u{1f}\u{1f}Add feature\u{1f}def5678fullhash00\u{1f}Add feature\n\u{1e}"
        let commits = GitSupport.parseLog(raw)
        XCTAssertEqual(commits.count, 2)
        XCTAssertTrue(commits[0].isHead)
        XCTAssertEqual(commits[0].refs, ["main", "origin/main", "tag: v1.2.0"])
        XCTAssertEqual(commits[0].subject, "Release v1.2.0")
        XCTAssertEqual(commits[0].fullHash, "abc1234fullhash00")
        XCTAssertEqual(commits[0].message, "Release v1.2.0\n\nBody line one.\nBody line two.")
        XCTAssertFalse(commits[1].isHead)
        XCTAssertTrue(commits[1].refs.isEmpty)
        XCTAssertEqual(commits[1].message, "Add feature")
    }

    func testBranchesParseLines() {
        XCTAssertEqual(GitSupport.parseBranches("main\nfeature\n"), ["main", "feature"])
    }

    func testCommitFilesParseNameStatus() {
        let files = GitSupport.parseCommitFiles("M\tmain.tex\nA\trefs.bib\nR100\told.tex\tnew.tex\n")
        XCTAssertEqual(files, [
            GitCommitFile(path: "main.tex", kind: .modified),
            GitCommitFile(path: "refs.bib", kind: .added),
            // Rename rows carry the new path last — the diff targets it.
            GitCommitFile(path: "new.tex", kind: .renamed),
        ])
        XCTAssertTrue(GitSupport.parseCommitFiles("").isEmpty)
    }

    func testFileDiffAlignsSideBySide() {
        let raw = """
            diff --git a/main.tex b/main.tex
            index 1111111..2222222 100644
            --- a/main.tex
            +++ b/main.tex
            @@ -2,4 +2,5 @@ context
             keep
            -old line
            -another old
            +new line
             tail
            \\ No newline at end of file
            """
        let rows = GitSupport.parseFileDiff(raw)
        // 4 header metas + hunk + context + 2 change pairs + context + \-meta
        XCTAssertEqual(rows.count, 10)
        guard case .hunk = rows[4] else { return XCTFail("row 4 should be the @@ header") }
        guard case let .pair(l0, r0) = rows[5] else { return XCTFail("row 5") }
        XCTAssertEqual(l0, GitDiffLine(number: 2, text: "keep", kind: .context))
        XCTAssertEqual(r0?.number, 2)
        guard case let .pair(l1, r1) = rows[6] else { return XCTFail("row 6") }
        XCTAssertEqual(l1, GitDiffLine(number: 3, text: "old line", kind: .removed))
        XCTAssertEqual(r1, GitDiffLine(number: 3, text: "new line", kind: .added))
        guard case let .pair(l2, r2) = rows[7] else { return XCTFail("row 7") }
        XCTAssertEqual(l2, GitDiffLine(number: 4, text: "another old", kind: .removed))
        XCTAssertNil(r2)
        guard case let .pair(l3, r3) = rows[8] else { return XCTFail("row 8") }
        XCTAssertEqual(l3?.number, 5)
        XCTAssertEqual(r3?.number, 4)
        guard case .meta = rows[9] else { return XCTFail("row 9 should be the \\ meta") }
    }

    func testFileDiffParsesNoIndexNewFile() {
        // `git diff --no-index /dev/null path` (untracked Changes rows)
        // emits a normal new-file block: `/dev/null` on the `---` side.
        let raw = """
            diff --git a/untracked.tex b/untracked.tex
            new file mode 100644
            index 0000000..d5a09df
            --- /dev/null
            +++ b/untracked.tex
            @@ -0,0 +1 @@
            +brand new
            """
        let rows = GitSupport.parseFileDiff(raw)
        // 5 header metas + hunk + one added pair.
        XCTAssertEqual(rows.count, 7)
        guard case let .pair(l, r) = rows[6] else { return XCTFail("last row should be the added line") }
        XCTAssertNil(l)
        XCTAssertEqual(r, GitDiffLine(number: 1, text: "brand new", kind: .added))
    }

    func testWorkingFileDiffArgs() {
        let unified = "--unified=\(GitSupport.diffContextLines)"
        let opts = ["--no-color", "--no-ext-diff", "--src-prefix=a/", "--dst-prefix=b/"]
        // Unstaged tracked: index ↔ worktree.
        XCTAssertEqual(
            GitSupport.workingFileDiffArgs(GitChange(path: "a.tex", originalPath: nil, kind: .modified, staged: false)),
            ["diff"] + opts + [unified, "--", ":(literal)a.tex"])
        // Unstaged deleted is the same form.
        XCTAssertEqual(
            GitSupport.workingFileDiffArgs(GitChange(path: "gone.tex", originalPath: nil, kind: .deleted, staged: false)),
            ["diff"] + opts + [unified, "--", ":(literal)gone.tex"])
        // Staged: HEAD ↔ index.
        XCTAssertEqual(
            GitSupport.workingFileDiffArgs(GitChange(path: "a.tex", originalPath: nil, kind: .modified, staged: true)),
            ["diff"] + opts + ["--staged", unified, "--", ":(literal)a.tex"])
        // Staged renames list both paths so git pairs them.
        XCTAssertEqual(
            GitSupport.workingFileDiffArgs(GitChange(path: "new.tex", originalPath: "old.tex", kind: .renamed, staged: true)),
            ["diff"] + opts + ["--staged", unified, "--", ":(literal)old.tex", ":(literal)new.tex"])
        // Conflicted: two-way diff against HEAD instead of combined diff --cc or --ours.
        XCTAssertEqual(
            GitSupport.workingFileDiffArgs(GitChange(path: "main.tex", originalPath: nil, kind: .conflicted, staged: false)),
            ["diff"] + opts + ["HEAD", unified, "--", ":(literal)main.tex"])
        // Untracked: --no-index against /dev/null (exits 1 on differences).
        XCTAssertEqual(
            GitSupport.workingFileDiffArgs(GitChange(path: "new.tex", originalPath: nil, kind: .untracked, staged: false)),
            ["diff"] + opts + ["--no-index", unified, "--", "/dev/null", "new.tex"])
    }

    /// Temporary repository driven by the argv the Changes rows run.
    private struct Repository {
        let root: URL

        init() throws {
            root = FileManager.default.temporaryDirectory.appendingPathComponent("pitex-git-rows-\(UUID().uuidString)", isDirectory: true)
            try FileManager.default.createDirectory(at: root, withIntermediateDirectories: false)
            for args in [["init", "-q", "-b", "main"], ["config", "user.name", "Pitex Test"],
                         ["config", "user.email", "test@example.invalid"], ["config", "core.autocrlf", "false"]] {
                try git(args)
            }
        }

        @discardableResult
        func git(_ args: [String]) throws -> String {
            let process = Process()
            process.executableURL = URL(fileURLWithPath: "/usr/bin/git")
            process.arguments = args
            process.currentDirectoryURL = root
            let output = Pipe()
            process.standardOutput = output
            process.standardError = FileHandle.nullDevice
            try process.run()
            let data = output.fileHandleForReading.readDataToEndOfFile()
            process.waitUntilExit()
            guard process.terminationStatus == 0 else {
                throw NSError(domain: "GitRows", code: Int(process.terminationStatus),
                              userInfo: [NSLocalizedDescriptionKey: args.joined(separator: " ")])
            }
            return String(decoding: data, as: UTF8.self)
        }

        /// `gitRowOperation`: the row check, then sequential steps with a
        /// rollback when a later one fails, or the first step that succeeds.
        func act(_ change: GitChange, _ steps: [[String]], rollback: [String]? = nil, anyOf: Bool = false) throws {
            let rewritesWorktree = steps.contains(where: GitSupport.changesWorktree)
            if let refusal = GitSupport.rowRefusal(change, probe: try git(GitSupport.rowProbeArgs(change)),
                                                   rewritesWorktree: rewritesWorktree) {
                throw NSError(domain: "GitRows", code: 1, userInfo: [NSLocalizedDescriptionKey: refusal])
            }
            if anyOf {
                for args in steps where (try? git(args)) != nil { return }
                throw NSError(domain: "GitRows", code: 2)
            }
            for (index, args) in steps.enumerated() {
                do { try git(args) } catch {
                    if index > 0, let rollback { try git(rollback) }
                    throw error
                }
            }
        }
        func discard(_ change: GitChange) throws {
            try act(change, GitSupport.discardSteps(change), rollback: GitSupport.discardRollbackArgs(change))
        }
        func stage(_ change: GitChange) throws { try act(change, [GitSupport.stageArgs(change.path)]) }
        /// `GitSupport.unstage` adds `rm --cached` only without a HEAD; every
        /// repository these rows are unstaged in has one.
        func unstage(_ change: GitChange) throws {
            try act(change, [GitSupport.unstageArgs(change), GitSupport.unstageFallbackArgs(change)], anyOf: true)
        }
        func resolve(_ change: GitChange, ours: Bool) throws {
            let checkout = ours ? GitSupport.checkoutOursArgs(change.path) : GitSupport.checkoutTheirsArgs(change.path)
            try act(change, [checkout, GitSupport.stageArgs(change.path)])
        }
        /// Every file's status, each index entry's blob, and the staged patch.
        func snapshot() throws -> [String] {
            [try git(["status", "--porcelain", "--untracked-files=all"]), try git(["ls-files", "-s"]), try git(["diff", "--cached"])]
        }
        func rows() throws -> GitStatus { GitSupport.parseStatus(try git(GitSupport.statusArgs), root: root.path) }

        func write(_ path: String, _ text: String) throws {
            try Data(text.utf8).write(to: root.appendingPathComponent(path))
        }
        func read(_ path: String) -> String? {
            try? String(contentsOf: root.appendingPathComponent(path), encoding: .utf8)
        }
        func commit() throws { try git(["add", "--all"]); try git(["commit", "-qm", "base"]) }
        func status() throws -> String { try git(["status", "--porcelain"]) }
    }

    /// R11M-16: a good status read clears only the error a read put in the
    /// pane. SSH projects read status right after every operation, which
    /// wiped a failed Push at once.
    func testStatusReadClearsOnlyItsOwnError() {
        XCTAssertEqual(GitSupport.errorAfterStatusRead(shown: "no upstream branch", lastReadError: nil, readError: nil),
                       "no upstream branch")
        XCTAssertNil(GitSupport.errorAfterStatusRead(shown: "ssh: timed out", lastReadError: "ssh: timed out", readError: nil))
        XCTAssertEqual(GitSupport.errorAfterStatusRead(shown: nil, lastReadError: nil, readError: "ssh: timed out"), "ssh: timed out")
        XCTAssertEqual(GitSupport.errorAfterStatusRead(shown: "rejected", lastReadError: "ssh: timed out", readError: nil), "rejected")
        XCTAssertNil(GitSupport.errorAfterStatusRead(shown: nil, lastReadError: nil, readError: nil))
    }

    /// R11M-23: Unstage drops index entries (`rm --cached`) only in a
    /// repository with no commit yet. Any other failure of `git reset` (an
    /// `index.lock` another tool let go of a moment later, a dropped ssh
    /// connection) is reported, and nothing is staged for deletion.
    func testUnstageDropsIndexEntriesOnlyWithoutAHead() async throws {
        let repo = try Repository()
        defer { try? FileManager.default.removeItem(at: repo.root) }
        func run(_ arguments: [String]) -> GitCommandResult {
            let process = Process(), stdout = Pipe(), stderr = Pipe()
            process.executableURL = URL(fileURLWithPath: "/usr/bin/git")
            process.arguments = arguments
            process.currentDirectoryURL = repo.root
            process.standardOutput = stdout
            process.standardError = stderr
            guard (try? process.run()) != nil else { return GitCommandResult(code: -1, stdout: "", stderr: "no git") }
            let out = stdout.fileHandleForReading.readDataToEndOfFile()
            let err = stderr.fileHandleForReading.readDataToEndOfFile()
            process.waitUntilExit()
            return GitCommandResult(code: process.terminationStatus, stdout: String(decoding: out, as: UTF8.self),
                                    stderr: String(decoding: err, as: UTF8.self))
        }
        try repo.write("a.tex", "a\n")
        try repo.git(["add", "--all"])
        var error = await GitSupport.unstage([GitSupport.unstageAllArgs()], noHead: GitSupport.unstageAllNoHeadArgs(), run: run)
        XCTAssertNil(error)
        XCTAssertEqual(try repo.status(), "?? a.tex\n")

        try repo.commit()
        try repo.write("a.tex", "edited\n")
        try repo.git(["add", "--all"])
        let lock = repo.root.appendingPathComponent(".git/index.lock")
        try Data().write(to: lock)
        error = await GitSupport.unstage([GitSupport.unstageAllArgs()], noHead: GitSupport.unstageAllNoHeadArgs()) { arguments in
            defer { try? FileManager.default.removeItem(at: lock) }
            return run(arguments)
        }
        XCTAssertNotNil(error)
        XCTAssertEqual(try repo.status(), "M  a.tex\n")

        let row = GitChange(path: "a.tex", originalPath: nil, kind: .modified, staged: true)
        var ran: [[String]] = []
        error = await GitSupport.unstage([GitSupport.unstageArgs(row), GitSupport.unstageFallbackArgs(row)],
                                         noHead: GitSupport.unstageNoHeadArgs(row.path)) { arguments in
            ran.append(arguments)
            return GitCommandResult(code: -1, stdout: "", stderr: "Could not connect over SSH: timed out")
        }
        XCTAssertEqual(error, "Could not connect over SSH: timed out")
        XCTAssertFalse(ran.contains(GitSupport.unstageNoHeadArgs(row.path)))
        XCTAssertEqual(try repo.status(), "M  a.tex\n")
    }

    func testChangesRowsLeaveFilesMatchingTheNameAsAPatternAlone() throws {
        let repo = try Repository()
        defer { try? FileManager.default.removeItem(at: repo.root) }
        let target = "chapter[1].tex", sibling = "chapter1.tex"
        func write(_ text: String) throws {
            try repo.write(target, "\(text) target\n")
            try repo.write(sibling, "\(text) sibling\n")
        }
        func row(_ kind: GitChangeKind, staged: Bool) -> GitChange {
            GitChange(path: target, originalPath: nil, kind: kind, staged: staged)
        }

        // Untracked files.
        try write("new")
        try repo.discard(row(.untracked, staged: false))
        XCTAssertNil(repo.read(target))
        XCTAssertEqual(repo.read(sibling), "new sibling\n")

        // Staged files, before the first commit and after it.
        try write("base")
        try repo.git(["add", "--all"])
        try repo.git(GitSupport.unstageNoHeadArgs(target))
        XCTAssertEqual(try repo.status(), "A  chapter1.tex\n?? chapter[1].tex\n")
        try repo.git(["add", "--all"])
        try repo.discard(row(.added, staged: true))
        XCTAssertEqual(try repo.status(), "A  chapter1.tex\n")
        XCTAssertEqual(repo.read(sibling), "base sibling\n")
        try write("base")
        try repo.commit()

        for unstage in [GitSupport.unstageArgs, GitSupport.unstageFallbackArgs] {
            try write("edited")
            try repo.git(["add", "--all"])
            try repo.git(unstage(row(.modified, staged: true)))
            XCTAssertEqual(try repo.status(), "M  chapter1.tex\n M chapter[1].tex\n")
        }
        try repo.git(["add", "--all"])
        let stagedDiff = try repo.git(GitSupport.workingFileDiffArgs(row(.modified, staged: true)))
        XCTAssertTrue(stagedDiff.contains("+edited target"))
        XCTAssertFalse(stagedDiff.contains("sibling"))
        let commitDiff = try repo.git(GitSupport.fileDiffArgs("HEAD", path: target))
        XCTAssertTrue(commitDiff.contains("+base target"))
        XCTAssertFalse(commitDiff.contains("sibling"))
        try repo.discard(row(.modified, staged: true))
        XCTAssertEqual(repo.read(target), "base target\n")
        XCTAssertEqual(repo.read(sibling), "edited sibling\n")

        // Unstaged edits.
        try repo.git(["reset", "-q"])
        try write("edited")
        let diff = try repo.git(GitSupport.workingFileDiffArgs(row(.modified, staged: false)))
        XCTAssertTrue(diff.contains("+edited target"))
        XCTAssertFalse(diff.contains("sibling"))
        try repo.discard(row(.modified, staged: false))
        XCTAssertEqual(repo.read(target), "base target\n")
        XCTAssertEqual(repo.read(sibling), "edited sibling\n")
    }

    /// MAC-02: a staged row's Discard rewrites the file, so an unstaged edit
    /// written after the list was shown (or already shown as its own row)
    /// refuses it; the edit and the staged blob both survive. Stage and
    /// Unstage, which leave the file alone, still run.
    func testStagedDiscardRefusesWhileTheFileHoldsAnUnstagedEdit() throws {
        let repo = try Repository()
        defer { try? FileManager.default.removeItem(at: repo.root) }
        try repo.write("main.tex", "base\n")
        try repo.write("old.tex", "one\n")
        try repo.commit()

        try repo.write("main.tex", "staged\n")
        try repo.write("new.tex", "added\n")
        try repo.git(["mv", "old.tex", "moved.tex"])
        try repo.git(["add", "--all"])
        let shown = try repo.rows().staged
        let modified = try XCTUnwrap(shown.first { $0.path == "main.tex" })
        let added = try XCTUnwrap(shown.first { $0.path == "new.tex" })
        let renamed = try XCTUnwrap(shown.first { $0.path == "moved.tex" })
        let stagedBlobs = try repo.git(["ls-files", "-s"])

        try repo.write("main.tex", "fresh unstaged data\n")
        try repo.write("new.tex", "added and edited\n")
        try repo.write("moved.tex", "one\nedited\n")
        let before = try repo.snapshot()
        for row in [modified, added, renamed] {
            XCTAssertThrowsError(try repo.discard(row)) { error in
                XCTAssertTrue(error.localizedDescription.contains("unstaged edits"), error.localizedDescription)
            }
        }
        XCTAssertEqual(try repo.snapshot(), before)
        XCTAssertEqual(repo.read("main.tex"), "fresh unstaged data\n")
        XCTAssertEqual(repo.read("new.tex"), "added and edited\n")
        XCTAssertEqual(repo.read("moved.tex"), "one\nedited\n")
        XCTAssertEqual(try repo.git(["ls-files", "-s"]), stagedBlobs)

        // Index-only actions on the same rows are not destructive.
        try repo.unstage(modified)
        XCTAssertEqual(repo.read("main.tex"), "fresh unstaged data\n")
        try repo.stage(GitChange(path: "main.tex", originalPath: nil, kind: .modified, staged: false))
        XCTAssertEqual(try repo.git(["status", "--porcelain", "--", "main.tex"]), "M  main.tex\n")

        // With the edit staged too, Discard runs as before.
        try repo.discard(modified)
        XCTAssertEqual(repo.read("main.tex"), "base\n")
    }

    func testStagedRenameRowUnstagesAndDiscardsBothNames() throws {
        let repo = try Repository()
        defer { try? FileManager.default.removeItem(at: repo.root) }
        try repo.write("old.tex", "one\ntwo\nthree\n")
        try repo.commit()
        let rename = GitChange(path: "new.tex", originalPath: "old.tex", kind: .renamed, staged: true)

        try repo.git(["mv", "old.tex", "new.tex"])
        for unstage in [GitSupport.unstageArgs, GitSupport.unstageFallbackArgs] {
            try repo.git(["add", "--all"])
            try repo.git(unstage(rename))
            XCTAssertEqual(try repo.git(["diff", "--cached", "--name-status"]), "")
            XCTAssertNotNil(repo.read("new.tex"))
            XCTAssertNil(repo.read("old.tex"))
        }

        // A file recreated at the old name is not part of the rename.
        try repo.git(["add", "--all"])
        try repo.write("old.tex", "mine\n")
        let before = try repo.status()
        XCTAssertEqual(before, "R  old.tex -> new.tex\n?? old.tex\n")
        XCTAssertThrowsError(try repo.discard(rename))
        XCTAssertEqual(repo.read("old.tex"), "mine\n")
        XCTAssertNotNil(repo.read("new.tex"))
        XCTAssertEqual(try repo.status(), before)

        try FileManager.default.removeItem(at: repo.root.appendingPathComponent("old.tex"))
        try repo.discard(rename)
        XCTAssertEqual(repo.read("old.tex"), "one\ntwo\nthree\n")
        XCTAssertNil(repo.read("new.tex"))
        XCTAssertEqual(try repo.status(), "")
    }

    func testUnstagedRenameRowDiscardDeletesNewNameAndRestoresOld() throws {
        let repo = try Repository()
        defer { try? FileManager.default.removeItem(at: repo.root) }
        try repo.write("old.tex", "one\ntwo\nthree\n")
        try repo.commit()
        try repo.git(["mv", "old.tex", "new.tex"])
        try repo.git(["reset", "-q"])
        try repo.write("new.tex", "one\ntwo\nthree\nedited\n")
        try repo.git(["add", "-N", "new.tex"])

        let rename = try XCTUnwrap(repo.rows().unstaged.first)
        XCTAssertEqual(rename.kind, .renamed)
        XCTAssertEqual(rename.originalPath, "old.tex")
        XCTAssertTrue(GitSupport.discardDeletesFile(rename))
        try repo.discard(rename)
        XCTAssertEqual(repo.read("old.tex"), "one\ntwo\nthree\n")
        XCTAssertNil(repo.read("new.tex"))
        XCTAssertEqual(try repo.status(), "")
    }

    func testDeletedRowsRestoreOnlyAPathNothingReuses() throws {
        let repo = try Repository()
        defer { try? FileManager.default.removeItem(at: repo.root) }
        let files = FileManager.default
        let chapter = repo.root.appendingPathComponent("chapter")
        try repo.write("chapter", "base\n")
        try repo.commit()
        func deletion(staged: Bool) -> GitChange {
            GitChange(path: "chapter", originalPath: nil, kind: .deleted, staged: staged)
        }

        // A directory now holds the deleted file's name.
        try files.removeItem(at: chapter)
        try files.createDirectory(at: chapter.appendingPathComponent("section"), withIntermediateDirectories: true)
        try repo.write("chapter/section/draft.tex", "draft\n")
        for staged in [false, true] {
            if staged { try repo.git(["rm", "-q", "--cached", "chapter"]) }
            let before = try repo.git(["diff", "--cached", "--name-status"])
            XCTAssertThrowsError(try repo.discard(deletion(staged: staged)))
            XCTAssertEqual(repo.read("chapter/section/draft.tex"), "draft\n")
            XCTAssertEqual(try repo.git(["diff", "--cached", "--name-status"]), before)
        }

        // A file recreated after the deletion was staged.
        try files.removeItem(at: chapter)
        try repo.write("chapter", "mine\n")
        let before = try repo.status()
        XCTAssertEqual(before, "D  chapter\n?? chapter\n")
        XCTAssertThrowsError(try repo.discard(deletion(staged: true)))
        XCTAssertEqual(repo.read("chapter"), "mine\n")
        XCTAssertEqual(try repo.status(), before)

        for staged in [true, false] {
            try files.removeItem(at: chapter)
            try repo.discard(deletion(staged: staged))
            XCTAssertEqual(repo.read("chapter"), "base\n")
            XCTAssertEqual(try repo.status(), "")
        }
    }

    func testEditedRowsLeaveAFolderAtTheFileNameAlone() throws {
        let files = FileManager.default
        func repository(stagedKind: GitChangeKind) throws -> Repository {
            let repo = try Repository()
            try repo.write("chapter", "base\n")
            try repo.commit()
            if stagedKind == .typeChanged {
                try files.removeItem(at: repo.root.appendingPathComponent("chapter"))
                try files.createSymbolicLink(atPath: repo.root.appendingPathComponent("chapter").path, withDestinationPath: "elsewhere")
            } else {
                try repo.write("chapter", "edited\n")
            }
            try repo.git(["add", "chapter"])
            return repo
        }
        func occupy(_ repo: Repository) throws {
            let chapter = repo.root.appendingPathComponent("chapter")
            try files.removeItem(at: chapter)
            try files.createDirectory(at: chapter.appendingPathComponent("section"), withIntermediateDirectories: true)
            try repo.write("chapter/section/draft.tex", "draft\n")
        }

        for (stagedKind, code) in [(GitChangeKind.modified, "M"), (.typeChanged, "T")] {
            for rowIsStaged in [true, false] {
                let repo = try repository(stagedKind: stagedKind)
                defer { try? files.removeItem(at: repo.root) }
                try occupy(repo)
                let parsed = GitSupport.parseStatus(try repo.git(GitSupport.statusArgs), root: repo.root.path)
                XCTAssertEqual(parsed.staged, [GitChange(path: "chapter", originalPath: nil, kind: stagedKind, staged: true)])
                XCTAssertEqual(parsed.unstaged, [GitChange(path: "chapter", originalPath: nil, kind: .deleted, staged: false)])
                XCTAssertEqual(try repo.git(["status", "--porcelain"]), "\(code)D chapter\n")
                let cached = try repo.git(["diff", "--cached"])
                XCTAssertThrowsError(try repo.discard(rowIsStaged ? parsed.staged[0] : parsed.unstaged[0]))
                XCTAssertEqual(repo.read("chapter/section/draft.tex"), "draft\n")
                XCTAssertEqual(try repo.git(["diff", "--cached"]), cached)
            }
        }

        // The dialog still shows the edit row from before the folder appeared.
        let stale = try Repository()
        defer { try? files.removeItem(at: stale.root) }
        try stale.write("chapter", "base\n")
        try stale.commit()
        try stale.write("chapter", "edited\n")
        try occupy(stale)
        XCTAssertThrowsError(try stale.discard(GitChange(path: "chapter", originalPath: nil, kind: .modified, staged: false)))
        XCTAssertEqual(stale.read("chapter/section/draft.tex"), "draft\n")

        // Nothing at the name: the staged edit row still restores HEAD.
        let absent = try repository(stagedKind: .modified)
        defer { try? files.removeItem(at: absent.root) }
        try files.removeItem(at: absent.root.appendingPathComponent("chapter"))
        XCTAssertEqual(try absent.git(["status", "--porcelain"]), "MD chapter\n")
        try absent.discard(GitChange(path: "chapter", originalPath: nil, kind: .modified, staged: true))
        XCTAssertEqual(absent.read("chapter"), "base\n")
        XCTAssertEqual(try absent.status(), "")
    }

    func testStagedCopyRowActsOnTheCopyOnly() throws {
        let repo = try Repository()
        defer { try? FileManager.default.removeItem(at: repo.root) }
        try repo.write("old.tex", "one\n")
        try repo.commit()
        try repo.git(["config", "status.renames", "copies"])
        let copy = GitChange(path: "new.tex", originalPath: "old.tex", kind: .copied, staged: true)
        try repo.write("new.tex", "one\n")
        try repo.write("old.tex", "one\ntwo\n")

        try repo.git(["add", "--all"])
        XCTAssertEqual(try repo.rows().staged.first, copy)
        try repo.git(GitSupport.unstageArgs(copy))
        XCTAssertEqual(try repo.status(), "M  old.tex\n?? new.tex\n")
        try repo.git(["add", "--all"])
        try repo.discard(copy)
        XCTAssertEqual(try repo.status(), "M  old.tex\n")
    }

    /// Every row action a stale or replaced row can reach.
    private func assertEveryRowActionRefuses(_ repo: Repository, _ change: GitChange, file: StaticString = #filePath, line: UInt = #line) throws {
        let before = try repo.snapshot()
        for action in [repo.stage, repo.unstage, repo.discard, { try repo.resolve($0, ours: true) }] {
            XCTAssertThrowsError(try action(change), file: file, line: line)
            XCTAssertEqual(try repo.snapshot(), before, file: file, line: line)
        }
    }

    /// MAC-01: a staged edit to `chapter` is replaced by a staged folder whose
    /// draft was edited again. The old dialog's M row and the fresh D row both
    /// leave the draft, the index and the staged patch as they were.
    func testRowsRefuseAStagedReplacementFolder() throws {
        let files = FileManager.default
        let repo = try Repository()
        defer { try? files.removeItem(at: repo.root) }
        try repo.write("chapter", "base\n")
        try repo.commit()
        try repo.write("chapter", "edited\n")
        try repo.git(["add", "chapter"])
        let stale = try XCTUnwrap(repo.rows().staged.first)
        XCTAssertEqual(stale, GitChange(path: "chapter", originalPath: nil, kind: .modified, staged: true))

        try files.removeItem(at: repo.root.appendingPathComponent("chapter"))
        try files.createDirectory(at: repo.root.appendingPathComponent("chapter"), withIntermediateDirectories: false)
        try repo.write("chapter/draft.tex", "staged\n")
        try repo.git(["add", "--all"])
        try repo.write("chapter/draft.tex", "working\n")
        XCTAssertEqual(try repo.git(["status", "--porcelain"]), "D  chapter\nAM chapter/draft.tex\n")
        let fresh = try XCTUnwrap(repo.rows().staged.first { $0.path == "chapter" })
        XCTAssertEqual(fresh, GitChange(path: "chapter", originalPath: nil, kind: .deleted, staged: true))

        for row in [stale, fresh] {
            try assertEveryRowActionRefuses(repo, row)
            XCTAssertEqual(repo.read("chapter/draft.tex"), "working\n")
        }
        XCTAssertEqual(try repo.git(["show", ":chapter/draft.tex"]), "staged\n")
    }

    /// MAC-02: an untracked file row whose file became a folder refuses; a
    /// folder row the user chose still stages and discards the whole folder.
    func testUntrackedFileRowRefusesAFolderAndAFolderRowActsOnIt() throws {
        let files = FileManager.default
        let repo = try Repository()
        defer { try? files.removeItem(at: repo.root) }
        try repo.write("main.tex", "main\n")
        try repo.commit()
        try repo.write("chapter", "note\n")
        let fileRow = try XCTUnwrap(repo.rows().unstaged.first)
        XCTAssertEqual(fileRow, GitChange(path: "chapter", originalPath: nil, kind: .untracked, staged: false))

        try files.moveItem(at: repo.root.appendingPathComponent("chapter"), to: repo.root.appendingPathComponent("moved"))
        try files.createDirectory(at: repo.root.appendingPathComponent("chapter/section"), withIntermediateDirectories: true)
        try repo.write("chapter/section/draft.tex", "draft\n")
        try assertEveryRowActionRefuses(repo, fileRow)
        XCTAssertEqual(repo.read("chapter/section/draft.tex"), "draft\n")

        let folderRow = try XCTUnwrap(repo.rows().unstaged.first { $0.path == "chapter/" })
        XCTAssertEqual(folderRow.kind, .untracked)
        try repo.stage(folderRow)
        XCTAssertEqual(try repo.git(["ls-files"]), "chapter/section/draft.tex\nmain.tex\n")

        // A folder row shown before one of its files was staged elsewhere.
        try repo.write("chapter/section/more.tex", "more\n")
        try assertEveryRowActionRefuses(repo, folderRow)
        XCTAssertEqual(repo.read("chapter/section/more.tex"), "more\n")

        try repo.git(["rm", "-q", "--cached", "chapter/section/draft.tex"])
        try repo.discard(folderRow)
        XCTAssertFalse(files.fileExists(atPath: repo.root.appendingPathComponent("chapter").path))
        XCTAssertEqual(repo.read("moved"), "note\n")
    }

    /// MAC-03: Stage of a deletion leaves a replacement folder's draft out of
    /// the index, and Unstage, its fallbacks included, leaves a staged child
    /// in it. An ordinary deletion still stages and unstages.
    func testStageAndUnstageLeaveAReplacementFolderAlone() throws {
        let files = FileManager.default
        let repo = try Repository()
        defer { try? files.removeItem(at: repo.root) }
        let chapter = repo.root.appendingPathComponent("chapter")
        try repo.write("chapter", "base\n")
        try repo.commit()
        let unstagedDeletion = GitChange(path: "chapter", originalPath: nil, kind: .deleted, staged: false)
        let stagedDeletion = GitChange(path: "chapter", originalPath: nil, kind: .deleted, staged: true)

        try files.removeItem(at: chapter)
        try repo.stage(unstagedDeletion)
        XCTAssertEqual(try repo.git(["status", "--porcelain"]), "D  chapter\n")
        try repo.unstage(stagedDeletion)
        XCTAssertEqual(try repo.git(["status", "--porcelain"]), " D chapter\n")

        try files.createDirectory(at: chapter, withIntermediateDirectories: false)
        try repo.write("chapter/draft.tex", "draft\n")
        // Normal status hides the new folder under the tracked name.
        XCTAssertEqual(try repo.rows().unstaged, [unstagedDeletion])
        try assertEveryRowActionRefuses(repo, unstagedDeletion)
        XCTAssertEqual(try repo.git(["ls-files"]), "chapter\n")

        try repo.git(["rm", "-q", "--cached", "chapter"])
        try repo.git(["add", "chapter/draft.tex"])
        try repo.write("chapter/draft.tex", "draft, edited\n")
        try assertEveryRowActionRefuses(repo, stagedDeletion)
        XCTAssertEqual(try repo.git(["show", ":chapter/draft.tex"]), "draft\n")
        XCTAssertEqual(repo.read("chapter/draft.tex"), "draft, edited\n")
    }

    /// Resolve runs only on a row that is still unmerged.
    func testResolveRowNeedsTheFileStillUnmerged() throws {
        let repo = try Repository()
        defer { try? FileManager.default.removeItem(at: repo.root) }
        try repo.write("main.tex", "base\n")
        try repo.commit()
        try repo.git(["switch", "-q", "-c", "other"])
        try repo.write("main.tex", "theirs\n")
        try repo.commit()
        try repo.git(["switch", "-q", "main"])
        try repo.write("main.tex", "ours\n")
        try repo.commit()
        XCTAssertThrowsError(try repo.git(["merge", "-q", "other"]))
        let conflict = try XCTUnwrap(repo.rows().unstaged.first)
        XCTAssertEqual(conflict.kind, .conflicted)

        try repo.write("main.tex", "by hand\n")
        try repo.git(["add", "main.tex"])
        try assertEveryRowActionRefuses(repo, conflict)
        XCTAssertEqual(repo.read("main.tex"), "by hand\n")

        try repo.git(["checkout", "-m", "--", "main.tex"])
        XCTAssertEqual(try repo.rows().unstaged, [conflict])
        try repo.resolve(conflict, ours: false)
        XCTAssertEqual(repo.read("main.tex"), "theirs\n")
        XCTAssertEqual(try repo.git(["status", "--porcelain"]), "M  main.tex\n")
    }

    /// A link, a case-only twin and a differently normalized twin at the row's
    /// name, and a large new folder.
    func testRowCheckOnLinksTwinsAndLargeFolders() throws {
        let files = FileManager.default
        let repo = try Repository()
        defer { try? files.removeItem(at: repo.root) }
        try repo.write("chapter", "base\n")
        try repo.commit()

        // An edit row whose file became a link to a folder of files.
        try repo.write("chapter", "edited\n")
        let edit = try XCTUnwrap(repo.rows().unstaged.first)
        let outside = repo.root.appendingPathComponent("outside")
        try files.createDirectory(at: outside, withIntermediateDirectories: false)
        try repo.write("outside/keep.tex", "keep\n")
        try repo.git(["add", "outside"])
        try files.removeItem(at: repo.root.appendingPathComponent("chapter"))
        try files.createSymbolicLink(atPath: repo.root.appendingPathComponent("chapter").path, withDestinationPath: "outside")
        try assertEveryRowActionRefuses(repo, edit)
        let typeChange = try XCTUnwrap(repo.rows().unstaged.first { $0.path == "chapter" })
        XCTAssertEqual(typeChange.kind, .typeChanged)
        try repo.stage(typeChange)
        XCTAssertEqual(try repo.git(["ls-files", "-s", "chapter"]).prefix(6), "120000")
        XCTAssertEqual(try repo.git(["ls-files", "outside"]), "outside/keep.tex\n")
        XCTAssertEqual(repo.read("outside/keep.tex"), "keep\n")
        try repo.git(["reset", "-q", "--hard"])
        try repo.git(["clean", "-qfd"])

        // An untracked file row whose name now differs only by case.
        try repo.write("Notes", "notes\n")
        let notes = try XCTUnwrap(repo.rows().unstaged.first)
        try files.removeItem(at: repo.root.appendingPathComponent("Notes"))
        try files.createDirectory(at: repo.root.appendingPathComponent("notes"), withIntermediateDirectories: false)
        try repo.write("notes/draft.tex", "draft\n")
        try assertEveryRowActionRefuses(repo, notes)
        XCTAssertEqual(repo.read("notes/draft.tex"), "draft\n")
        try files.removeItem(at: repo.root.appendingPathComponent("notes"))

        // A composed name next to a decomposed folder (distinct on Linux).
        let composed = "\u{E9}t\u{E9}.tex", decomposed = "e\u{301}te\u{301}.tex"
        try repo.write(composed, "composed\n")
        let composedRow = try XCTUnwrap(repo.rows().unstaged.first)
        let twin = repo.root.appendingPathComponent(decomposed)
        if (try? files.createDirectory(at: twin, withIntermediateDirectories: false)) != nil,
           (try? files.contentsOfDirectory(atPath: repo.root.path).filter { $0.unicodeScalars.elementsEqual(decomposed.unicodeScalars) }.count) == 1 {
            try Data("twin\n".utf8).write(to: twin.appendingPathComponent("draft.tex"))
            try repo.git(["add", "--", twin.appendingPathComponent("draft.tex").path])
            let twinIndex = try repo.git(["ls-files", "-s"])
            try repo.stage(composedRow)
            XCTAssertEqual(try repo.git(["ls-files", "-s"]).split(separator: "\n").count, twinIndex.split(separator: "\n").count + 1)
            try repo.unstage(GitChange(path: composed, originalPath: nil, kind: .added, staged: true))
            XCTAssertEqual(try repo.git(["ls-files", "-s"]), twinIndex)
            XCTAssertEqual(try Data(contentsOf: twin.appendingPathComponent("draft.tex")), Data("twin\n".utf8))
        }

        // A large new folder is one probe entry.
        let big = repo.root.appendingPathComponent("big")
        try files.createDirectory(at: big, withIntermediateDirectories: false)
        for index in 0 ..< 2000 { try Data().write(to: big.appendingPathComponent("\(index).tex")) }
        let folder = try XCTUnwrap(repo.rows().unstaged.first { $0.path == "big/" })
        XCTAssertEqual(try repo.git(GitSupport.rowProbeArgs(folder)), "?? big/\0")
        try repo.discard(folder)
        XCTAssertFalse(files.fileExists(atPath: big.path))
    }

    func testFileDiffMetaOnlyForBinary() {
        let rows = GitSupport.parseFileDiff("diff --git a/a.pdf b/a.pdf\nBinary files differ\n")
        XCTAssertEqual(rows, [.meta("diff --git a/a.pdf b/a.pdf"), .meta("Binary files differ")])
    }

    func testCommitDiffSplitsIntoFileSections() {
        let raw = """
            diff --git a/a.tex b/a.tex
            index 1111111..2222222 100644
            --- a/a.tex
            +++ b/a.tex
            @@ -1,2 +1,2 @@
            -old a
            +new a
             same
            diff --git a/b.tex b/b.tex
            index 3333333..4444444 100644
            --- a/b.tex
            +++ b/b.tex
            @@ -1,1 +1,2 @@
             keep b
            +added b
            diff --git a/pic.pdf b/pic.pdf
            Binary files differ
            """
        let sections = GitSupport.parseCommitDiff(raw)
        XCTAssertEqual(sections.count, 3)
        XCTAssertEqual(sections[0].path, "a.tex")
        XCTAssertFalse(sections[0].binary)
        // One removal+one addition aligned into a single pair row.
        let section0 = GitDiffFileSection(file: GitCommitFile(path: "a.tex", kind: .modified),
                                          binary: sections[0].binary, rows: sections[0].rows)
        XCTAssertEqual(section0.additions, 1)
        XCTAssertEqual(section0.deletions, 1)
        XCTAssertEqual(sections[1].path, "b.tex")
        XCTAssertTrue(sections[2].binary)
        XCTAssertEqual(sections[2].path, "pic.pdf")
    }

    func testCommitDiffDetectsBinaryByMarkerAlone() {
        let raw = "diff --git a/x.bin b/x.bin\nindex a..b 100644\nBinary files a/x.bin and b/x.bin differ\n"
        let sections = GitSupport.parseCommitDiff(raw)
        XCTAssertEqual(sections.count, 1)
        XCTAssertTrue(sections[0].binary)
        XCTAssertEqual(sections[0].path, "x.bin")
    }

    func testCommitDiffDeletedFileFallsBackToOldPath() {
        // Deleted files have `+++ /dev/null`, so the path comes from the
        // `diff --git` header's `b/` side instead.
        let raw = """
            diff --git a/gone.tex b/gone.tex
            deleted file mode 100644
            index 1111111..0000000
            --- a/gone.tex
            +++ /dev/null
            @@ -1,1 +0,0 @@
            -bye
            """
        let sections = GitSupport.parseCommitDiff(raw)
        XCTAssertEqual(sections.count, 1)
        XCTAssertEqual(sections[0].path, "gone.tex")
    }

    func testChangedWordRangesMarkEachEditedWord() {
        // Two separate edits in one long line stay two ranges per side;
        // the old prefix/suffix trim shaded everything between them.
        var r = GitSupport.changedWordRanges("the cat sat on the mat", "the dog sat on the rug")
        XCTAssertEqual(r.old, [4 ..< 7, 19 ..< 22])
        XCTAssertEqual(r.new, [4 ..< 7, 19 ..< 22])
        r = GitSupport.changedWordRanges("a b c d", "a x y d")
        XCTAssertEqual(r.old, [2 ..< 5])
        XCTAssertEqual(r.new, [2 ..< 5])
        r = GitSupport.changedWordRanges("see \\cite{a}.", "see \\cite{a,b}.")
        XCTAssertEqual(r.old, [])
        XCTAssertEqual(r.new, [11 ..< 13])
        r = GitSupport.changedWordRanges("café au lait", "café au thé")
        XCTAssertEqual(r.old, [8 ..< 12])
        XCTAssertEqual(r.new, [8 ..< 11])
        r = GitSupport.changedWordRanges("same", "same")
        XCTAssertEqual(r.old, [])
        XCTAssertEqual(r.new, [])
        r = GitSupport.changedWordRanges("", "foo")
        XCTAssertEqual(r.old, [])
        XCTAssertEqual(r.new, [0 ..< 3])
        r = GitSupport.changedWordRanges("a b", "a  b")
        XCTAssertEqual(r.old, [1 ..< 2])
        XCTAssertEqual(r.new, [1 ..< 3])
    }

    func testMarkChangedWordsStoresRangesOnPairedLinesOnly() {
        let removed = GitDiffLine(number: 1, text: "the cat sat", kind: .removed)
        let added = GitDiffLine(number: 1, text: "the dog sat", kind: .added)
        let context = GitDiffLine(number: 2, text: "same", kind: .context)
        let items = GitSupport.markChangedWords([
            .pair(left: removed, right: added),
            .pair(left: removed, right: nil),
            .pair(left: context, right: context),
        ])
        guard case let .pair(left?, right?) = items[0] else { return XCTFail("pair expected") }
        let expected = GitSupport.changedWordRanges(removed.text, added.text)
        XCTAssertEqual(left.changedWords, expected.old)
        XCTAssertEqual(right.changedWords, expected.new)
        XCTAssertFalse(left.changedWords.isEmpty)
        XCTAssertEqual(Array(items.dropFirst()), [
            .pair(left: removed, right: nil),
            .pair(left: context, right: context),
        ])
    }

    func testDiffMatchesFindsALongestCommonSubsequence() {
        XCTAssertNil(GitSupport.diffMatches(["a", "b"], ["x", "y"], maxEdits: 1))
        var seed: UInt32 = 7
        func next() -> Int {
            seed = seed &* 1_103_515_245 &+ 12_345
            return Int((seed >> 16) % 4)
        }
        for _ in 0 ..< 300 {
            let a = (0 ..< next() * 3).map { _ in next() }
            let b = (0 ..< next() * 3).map { _ in next() }
            let pairs = GitSupport.diffMatches(a, b, maxEdits: .max)!
            XCTAssertTrue(zip(pairs, pairs.dropFirst()).allSatisfy { $0.0 < $1.0 && $0.1 < $1.1 })
            XCTAssertTrue(pairs.allSatisfy { a[$0.0] == b[$0.1] })
            var lcs = [[Int]](repeating: [Int](repeating: 0, count: b.count + 1), count: a.count + 1)
            for i in stride(from: a.count - 1, through: 0, by: -1) {
                for j in stride(from: b.count - 1, through: 0, by: -1) {
                    lcs[i][j] = a[i] == b[j] ? lcs[i + 1][j + 1] + 1 : max(lcs[i + 1][j], lcs[i][j + 1])
                }
            }
            XCTAssertEqual(pairs.count, lcs[0][0], "\(a) \(b)")
        }
    }

    func testLatexdiffPlanFlattensAndFollowsTheBuildEngine() {
        XCTAssertEqual(GitSupport.latexdiffArgs("abc123", "main.tex", outdir: "/tmp/o"), ["--git", "--flatten", "--dir=/tmp/o", "-r", "abc123", "main.tex"])
        XCTAssertEqual(GitSupport.latexdiffOutput("main.tex", rev: "abc123"), "main-diffabc123.tex")
        XCTAssertEqual(
            GitSupport.latexdiffCompileArgs("-pdfxe", "/tmp/o/m-diffa.tex", "/tmp/o"),
            ["-pdfxe", "-norc", "-interaction=nonstopmode", "-outdir=/tmp/o", "/tmp/o/m-diffa.tex"])
        // R12M-39: the engine the build runs, then the one a command Pitex
        // cannot read names, then the document's.
        let cases: [(build: String?, command: String, document: String?, option: String)] = [
            ("xelatex", "latexmk -pdf -interaction=nonstopmode -synctex=1 {file}", "xelatex", "-pdfxe"),
            ("lualatex", "", nil, "-pdflua"),
            ("pdflatex", "xelatex -interaction=nonstopmode -synctex=1 {file}", "pdflatex", "-pdf"),
            (nil, "tectonic --synctex {file}", nil, "-pdfxe"),
            (nil, "Tectonic -X compile {file}", "pdflatex", "-pdfxe"),
            (nil, "latexmk -pdfxe {file} && open {filename}.pdf", nil, "-pdfxe"),
            (nil, "latexmk -pdf -pdflatex=\"lualatex %O %S\" {file}", nil, "-pdflua"),
            (nil, "latexmk -pdf {file} && open {filename}.pdf", "xelatex", "-pdf"),
            (nil, "make paper", "xelatex", "-pdfxe"),
            (nil, "./make-pdf.sh {file}", "lualatex", "-pdflua"),
            (nil, "make paper", nil, "-pdf"),
        ]
        for (build, command, document, option) in cases {
            XCTAssertEqual(GitSupport.latexdiffEngine(build: build, command: command, document: document), option,
                           "\(command) \(document ?? "-")")
        }
        XCTAssertNil(GitSupport.validateLatexdiffInputs(rev: "abc123", main: "main.tex"))
        XCTAssertNil(GitSupport.validateLatexdiffInputs(rev: "abc123", main: "my paper.tex"))
        XCTAssertNotNil(GitSupport.validateLatexdiffInputs(rev: "abc123", main: "a\"b.tex"))
        XCTAssertNotNil(GitSupport.validateLatexdiffInputs(rev: "abc123", main: "-evil.tex"))
        XCTAssertNotNil(GitSupport.validateLatexdiffInputs(rev: "abc123", main: "sub/main.tex"))
        XCTAssertNotNil(GitSupport.validateLatexdiffInputs(rev: "-bad", main: "main.tex"))
        XCTAssertNotNil(GitSupport.validateLatexdiffInputs(rev: "abc;id", main: "main.tex"))
    }

    /// R18M-17: from the main file's folder the old revision has no `../shared/intro`.
    func testLatexdiffRunsFromTheRepository() throws {
        let base = FileManager.default.temporaryDirectory.appendingPathComponent("pitex-latexdiff-\(UUID().uuidString)")
        defer { try? FileManager.default.removeItem(at: base) }
        let repository = base.appendingPathComponent("repo (final)", isDirectory: true)
        for folder in ["my paper/논문", "-draft", "draft (2)"] {
            try FileManager.default.createDirectory(at: repository.appendingPathComponent(folder), withIntermediateDirectories: true)
        }
        let link = base.appendingPathComponent("link", isDirectory: true)
        try FileManager.default.createSymbolicLink(at: link, withDestinationURL: repository)
        func invocation(_ main: String, repository named: URL) -> [String] {
            let found = GitSupport.latexdiffInvocation(main: repository.appendingPathComponent(main), repository: named)
            return [found.directory.standardizedFileURL.path, found.main]
        }
        XCTAssertEqual(invocation("main.tex", repository: repository), [repository.standardizedFileURL.path, "main.tex"])
        XCTAssertEqual(invocation("my paper/논문/main.tex", repository: repository), [repository.standardizedFileURL.path, "my paper/논문/main.tex"])
        XCTAssertEqual(invocation("my paper/main.tex", repository: link), [link.standardizedFileURL.path, "my paper/main.tex"])
        // A folder name the tool's shell would misread, and a repository elsewhere: as before, from the file's folder.
        for folder in ["-draft", "draft (2)"] {
            XCTAssertEqual(invocation(folder + "/main.tex", repository: repository), [repository.appendingPathComponent(folder).standardizedFileURL.path, "main.tex"])
        }
        XCTAssertEqual(invocation("main.tex", repository: base.appendingPathComponent("other")), [repository.standardizedFileURL.path, "main.tex"])
        // latexdiff would take the repository's own `sections/` for the one an `\\import` names.
        let paper = repository.appendingPathComponent("my paper", isDirectory: true)
        try Data("\\import{sections/}{intro}\n".utf8).write(to: paper.appendingPathComponent("chapter.tex"))
        XCTAssertEqual(invocation("my paper/main.tex", repository: repository), [repository.standardizedFileURL.path, "my paper/main.tex"])
        try FileManager.default.createDirectory(at: repository.appendingPathComponent("sections"), withIntermediateDirectories: true)
        XCTAssertEqual(invocation("my paper/main.tex", repository: repository), [paper.standardizedFileURL.path, "main.tex"])
        XCTAssertEqual(invocation("main.tex", repository: repository), [repository.standardizedFileURL.path, "main.tex"])

        // The comment latexdiff puts after an `\import` it did not expand hides the text behind it.
        let source = "\u{e9} \\import{ch/}{x.tex} % Processed trailing\n\\import{ch/}{y.tex} % Processed\nkept % Processed\n"
        XCTAssertEqual(String(decoding: GitSupport.uncommentingAfterImports(Data(source.utf8)), as: UTF8.self),
                       "\u{e9} \\import{ch/}{x.tex}  trailing\n\\import{ch/}{y.tex} \nkept % Processed\n")
        XCTAssertEqual(GitSupport.uncommentingAfterImports(Data([0xE9, 0x0A])), Data([0xE9, 0x0A]))
    }

    /// R12M-39: the engine `runLatexdiff` picks, from the main file's own
    /// `% !TEX program` and the build command, is the one the build runs.
    func testLatexdiffRunsTheEngineTheBuildRuns() {
        func option(_ header: String, _ command: String, setting: BuildToolStage = .latexmk) -> String {
            let document = TeXMagicComments.parseHeader(header).engine
            let build = ExactEquationProfile.resolve(buildCommand: command, documentEngine: document, engineSetting: setting)
            return GitSupport.latexdiffEngine(build: build?.engine.rawValue, command: command, document: document?.rawValue)
        }
        let preset = "latexmk -pdf -interaction=nonstopmode -synctex=1 {file}"
        XCTAssertEqual(option("% !TEX program = xelatex\n", preset), "-pdfxe")
        XCTAssertEqual(option("% !TEX TS-program = lualatex\n", preset), "-pdflua")
        XCTAssertEqual(option("% !TEX program = pdflatex\n", "xelatex -interaction=nonstopmode -synctex=1 {file}"), "-pdf")
        XCTAssertEqual(option("", preset), "-pdf")
        XCTAssertEqual(option("", "", setting: .latexmkXeLaTeX), "-pdfxe")
        XCTAssertEqual(option("% !TEX program = lualatex\n", "", setting: .latexmkXeLaTeX), "-pdflua")
        // A custom command is built as it stands, whatever the comment says.
        XCTAssertEqual(option("% !TEX program = pdflatex\n", "latexmk -pdfxe {file}"), "-pdfxe")
        XCTAssertEqual(option("% !TEX program = pdflatex\n", "xelatex {file}"), "-pdfxe")
        XCTAssertEqual(option("", "latexmk -pdflua {file}"), "-pdflua")
        XCTAssertEqual(option("", "tectonic --synctex {file}"), "-pdfxe")
        // A script names no engine; the document does.
        XCTAssertEqual(option("% !TEX program = lualatex\n", "make paper"), "-pdflua")
        XCTAssertEqual(option("% !TEX program = pdflatex\n", "make paper"), "-pdf")
    }

    func testDisplayItemsFoldLongContext() {
        // 20 unchanged context lines: VSCode folds the middle run,
        // keeping edgeContext lines at each end of the fold.
        let ctx = (1...20).map {
            GitDiffLine(number: $0, text: "c\($0)", kind: .context)
        }
        let rows: [GitDiffRow] = ctx.map { .pair(left: $0, right: $0) } + [
            .pair(left: GitDiffLine(number: 21, text: "old", kind: .removed),
                  right: GitDiffLine(number: 21, text: "new", kind: .added)),
        ]
        let items = GitSupport.displayItems(rows, edgeContext: 3)
        // 3 context + fold(14) + 3 context + 1 change pair = 8 items.
        XCTAssertEqual(items.count, 8)
        guard case let .fold(_, pairs) = items[3] else {
            return XCTFail("middle item should be a fold")
        }
        XCTAssertEqual(pairs.count, 14)
        guard case let .pair(l, r) = items[7] else {
            return XCTFail("last item should be the change")
        }
        XCTAssertEqual(l?.kind, .removed)
        XCTAssertEqual(r?.kind, .added)
    }

    func testDisplayItemsShortContextStaysFlat() {
        let ctx = (1...6).map {
            GitDiffLine(number: $0, text: "c\($0)", kind: .context)
        }
        let rows: [GitDiffRow] = ctx.map { .pair(left: $0, right: $0) }
        let items = GitSupport.displayItems(rows, edgeContext: 3)
        XCTAssertEqual(items.count, 6)
        XCTAssertTrue(items.allSatisfy { if case .pair = $0 { true } else { false } })
    }

    func testDisplayItemsHunkBecomesGap() {
        // A `@@` boundary (file longer than diffContextLines) turns into a
        // non-expandable gap sized by the hidden old-side lines.
        let rows: [GitDiffRow] = [
            .pair(left: GitDiffLine(number: 10, text: "c", kind: .context),
                  right: GitDiffLine(number: 10, text: "c", kind: .context)),
            .hunk("@@ -110,3 +110,3 @@"),
            .pair(left: GitDiffLine(number: 110, text: "x", kind: .removed),
                  right: GitDiffLine(number: 110, text: "y", kind: .added)),
        ]
        let items = GitSupport.displayItems(rows)
        XCTAssertEqual(items.count, 3)
        guard case let .gap(hidden) = items[1] else {
            return XCTFail("hunk header should become a gap")
        }
        XCTAssertEqual(hidden, 99) // old lines 11...109 hidden
    }

    func testGutterDiffMarksAddedModifiedAndDeletedLines() {
        XCTAssertTrue(GitSupport.gutterDiff(head: "a\nb\nc\n", current: "a\nb\nc\n").isEmpty)
        XCTAssertEqual(GitSupport.headFileArgs("sec/intro.tex"), ["show", "HEAD:sec/intro.tex"])

        let marks = GitSupport.gutterDiff(head: "a\nb\nc\nd\n", current: "a\nB\nc\nNEW\nd\n")
        XCTAssertNil(marks[0])
        XCTAssertEqual(marks[1], .modified)
        XCTAssertNil(marks[2])
        XCTAssertEqual(marks[3], .added)
        XCTAssertNil(marks[4])

        let del = GitSupport.gutterDiff(head: "a\nb\nc\n", current: "a\nc\n")
        XCTAssertEqual(del, [0: .deleted])

        let delTop = GitSupport.gutterDiff(head: "drop\nkeep\n", current: "keep\n")
        XCTAssertEqual(delTop, [0: .deleted])

        XCTAssertTrue(GitSupport.gutterDiff(head: "a\nb\nc\n", current: "a\r\nb\r\nc\r\n").isEmpty)
        let big = String(repeating: "line\n", count: 1200)
        let bigMarks = GitSupport.gutterDiff(head: "", current: big)
        XCTAssertEqual(bigMarks[0], .added)
        XCTAssertEqual(bigMarks[1199], .added)
    }

    /// R12M-40: HEAD's text keeps the file's byte order mark; the editor's has none on macOS 26.
    func testAByteOrderMarkMarksNoLine() {
        XCTAssertTrue(GitSupport.gutterDiff(head: "\u{FEFF}a\nb\n", current: "a\nb\n").isEmpty)
        XCTAssertTrue(GitSupport.gutterDiff(head: "\u{FEFF}a\r\nb\r\n", current: "a\r\nb\r\n").isEmpty)
        XCTAssertTrue(GitSupport.gutterDiff(head: "\u{FEFF}a\nb\n", current: "\u{FEFF}a\nb\n").isEmpty)
        XCTAssertEqual(GitSupport.gutterDiff(head: "\u{FEFF}a\nb\n", current: "a\nB\n"), [1: .modified])
        XCTAssertEqual(GitSupport.gutterDiff(head: "\u{FEFF}a\nb\n", current: "A\nb\n"), [0: .modified])
        // Only the leading one is the file's mark.
        XCTAssertEqual(GitSupport.gutterDiff(head: "a\n\u{FEFF}b\n", current: "a\nb\n"), [1: .modified])
    }

    func testGutterAndConflictLinesCountLoneCarriageReturnsLikeTheEditor() {
        // The gutter and the caret count TeX lines: LF, CRLF and a lone CR each end one.
        XCTAssertEqual(GitSupport.gutterDiff(head: "a\rb\nc\n", current: "a\rb\nC\n"), [2: .modified])
        XCTAssertTrue(GitSupport.gutterDiff(head: "a\nb\nc\n", current: "a\rb\r\nc\n").isEmpty)

        let text = "x\ry\n<<<<<<< HEAD\rone\r=======\rtwo\r>>>>>>> b\r<<<<<<< HEAD\nthree\n=======\nfour\n>>>>>>> b\nend\r"
        let blocks = GitSupport.findConflictBlocks(text)
        XCTAssertEqual(blocks.map(\.startLine), [2, 7])
        // Caret on TeX line 8 ("three") picks the second block, and the lone CRs survive.
        XCTAssertEqual(GitSupport.resolveConflict(in: text, caretLine: 8, choice: .incoming),
                       "x\ry\n<<<<<<< HEAD\rone\r=======\rtwo\r>>>>>>> b\rfour\nend\r")
        XCTAssertEqual(GitSupport.resolveConflict(in: text, caretLine: 3, choice: .current),
                       "x\ry\none\r<<<<<<< HEAD\nthree\n=======\nfour\n>>>>>>> b\nend\r")
    }

    func testStashBlameAndConflictHelpers() {
        XCTAssertEqual(GitSupport.stashPushArgs(""), ["stash", "push", "-u"])
        XCTAssertEqual(GitSupport.stashPushArgs("wip"), ["stash", "push", "-u", "-m", "wip"])
        XCTAssertEqual(GitSupport.stashApplyArgs("deadbeef"), ["stash", "apply", "deadbeef"])
        XCTAssertEqual(GitSupport.stashRevParseArgs("stash@{0}"), ["rev-parse", "--verify", "--quiet", "stash@{0}"])
        XCTAssertEqual(GitSupport.stashPopArgs("stash@{0}"), ["stash", "pop", "stash@{0}"])
        XCTAssertEqual(GitSupport.stashDropArgs("stash@{1}"), ["stash", "drop", "stash@{1}"])
        let stashes = GitSupport.parseStashList("0123456789abcdef0123456789abcdef01234567\u{1f}stash@{0}\u{1f}2 hours ago\u{1f}WIP on main: intro\n")
        XCTAssertEqual(stashes.count, 1)
        XCTAssertEqual(stashes[0].oid, "0123456789abcdef0123456789abcdef01234567")
        XCTAssertEqual(stashes[0].reference, "stash@{0}")
        XCTAssertEqual(stashes[0].message, "WIP on main: intro")
        XCTAssertEqual(stashes[0].relativeDate, "2 hours ago")

        XCTAssertEqual(GitSupport.blameLineArgs("main.tex", line: 12), ["blame", "-L", "12,12", "--porcelain", "--", "main.tex"])
        let blame = GitSupport.parseBlamePorcelain(
            "abcdef1234567890abcdef1234567890abcdef12 12 12 1\nauthor Ada Lovelace\nauthor-time 1700000000\nsummary Clarify proof\n"
        )
        XCTAssertEqual(blame?.hash, "abcdef1")
        XCTAssertEqual(blame?.author, "Ada Lovelace")
        XCTAssertEqual(blame?.timestamp, 1700000000)
        XCTAssertEqual(blame?.summary, "Clarify proof")
        XCTAssertEqual(blame?.uncommitted, false)

        let uncomm = GitSupport.parseBlamePorcelain("0000000000000000000000000000000000000000 1 1 1\nauthor Not Committed Yet\n")
        XCTAssertEqual(uncomm?.uncommitted, true)

        XCTAssertEqual(GitSupport.checkoutOursArgs("main.tex"), ["checkout", "--ours", "--", ":(literal)main.tex"])
        XCTAssertEqual(GitSupport.checkoutTheirsArgs("main.tex"), ["checkout", "--theirs", "--", ":(literal)main.tex"])
        XCTAssertEqual(GitSupport.stageArgs("chapter[1].tex"), ["add", "--", ":(literal)chapter[1].tex"])
        XCTAssertEqual(GitSupport.stageArgs(":colon.tex"), ["add", "--", ":(literal):colon.tex"])

        let conflicted = "before\n<<<<<<< HEAD\nours line\n||||||| base\nbase line\n=======\ntheirs line\n>>>>>>> branch\nafter\n"
        XCTAssertEqual(GitSupport.findConflictBlocks(conflicted).count, 1)
        XCTAssertEqual(GitSupport.resolveConflict(in: conflicted, caretLine: 2, choice: .current), "before\nours line\nafter\n")
        XCTAssertEqual(GitSupport.resolveConflict(in: conflicted, caretLine: 2, choice: .incoming), "before\ntheirs line\nafter\n")
        XCTAssertEqual(GitSupport.resolveConflict(in: conflicted, caretLine: 0, choice: .both), "before\nours line\ntheirs line\nafter\n")

        // Between two conflicts the one below the caret is next, after the last one the first.
        let two = "<<<<<<< A\na\n=======\nb\n>>>>>>> B\nmid\n<<<<<<< A\nc\n=======\nd\n>>>>>>> B\nend\n"
        XCTAssertEqual(GitSupport.resolveConflict(in: two, caretLine: 5, choice: .current),
                       "<<<<<<< A\na\n=======\nb\n>>>>>>> B\nmid\nc\nend\n")
        XCTAssertEqual(GitSupport.resolveConflict(in: two, caretLine: 11, choice: .current),
                       "a\nmid\n<<<<<<< A\nc\n=======\nd\n>>>>>>> B\nend\n")

        XCTAssertTrue(GitSupport.changesWorktree(GitSupport.stashPushArgs("")))
        XCTAssertTrue(GitSupport.changesWorktree(GitSupport.stashPopArgs("stash@{0}")))
        XCTAssertFalse(GitSupport.changesWorktree(GitSupport.stashDropArgs("stash@{0}")))

        let emptyOurs = "top\n<<<<<<< HEAD\n||||||| base\nold\n=======\nnew\n>>>>>>> b\nend\n"
        XCTAssertEqual(GitSupport.resolveConflict(in: emptyOurs, caretLine: 2, choice: .current), "top\nend\n")

        let unclosed = "<<<<<<< stray\nkeep me\n<<<<<<< HEAD\na\n=======\nb\n>>>>>>> x\n"
        XCTAssertEqual(GitSupport.findConflictBlocks(unclosed).count, 1)
        XCTAssertEqual(GitSupport.resolveConflict(in: unclosed, caretLine: 4, choice: .incoming), "<<<<<<< stray\nkeep me\nb\n")

        let banner = "<<<<<<< HEAD\na\n========\nb\n>>>>>>> x\n"
        XCTAssertTrue(GitSupport.findConflictBlocks(banner).isEmpty)

        // #18: CRLF merge conflicts must be detected and resolved while preserving CRLF endings.
        let crlf = "before\r\n<<<<<<< HEAD\r\nours line\r\n||||||| base\r\nbase line\r\n=======\r\ntheirs line\r\n>>>>>>> branch\r\nafter\r\n"
        XCTAssertEqual(GitSupport.findConflictBlocks(crlf).count, 1)
        XCTAssertEqual(GitSupport.resolveConflict(in: crlf, caretLine: 2, choice: .current), "before\r\nours line\r\nafter\r\n")
        XCTAssertEqual(GitSupport.resolveConflict(in: crlf, caretLine: 2, choice: .incoming), "before\r\ntheirs line\r\nafter\r\n")
        XCTAssertEqual(GitSupport.resolveConflict(in: crlf, caretLine: 0, choice: .both), "before\r\nours line\r\ntheirs line\r\nafter\r\n")
    }

    func testParseTopLevelPreservesTrailingWhitespace() {
        XCTAssertEqual(GitSupport.parseTopLevel("/tmp/paper \n"), "/tmp/paper ")
        XCTAssertEqual(GitSupport.parseTopLevel("/tmp/paper\u{3000}\r\n"), "/tmp/paper\u{3000}")
        XCTAssertNil(GitSupport.parseTopLevel("\n"))
        XCTAssertNil(GitSupport.parseTopLevel(""))
    }

    func testIsNotRepositoryErrorDistinguishesRealErrors() {
        XCTAssertTrue(GitSupport.isNotRepositoryError(
            GitCommandResult(code: 128, stdout: "", stderr: "fatal: not a git repository (or any of the parent directories): .git\n")))
        XCTAssertTrue(GitSupport.isNotRepositoryError(GitCommandResult(
            code: 128, stdout: "", stderr: "fatal: Not a git repository (or any of the parent directories): .git\n")), "git before 2.19")
        XCTAssertTrue(GitSupport.isNotRepositoryError(GitCommandResult(
            code: 128, stdout: "",
            stderr: "fatal: not a git repository (or any parent up to mount point /Volumes/USB)\nStopping at filesystem boundary (GIT_DISCOVERY_ACROSS_FILESYSTEM not set).\n")))
        // R12M-57: a `.git` file or GIT_DIR that names a folder no longer there.
        XCTAssertFalse(GitSupport.isNotRepositoryError(
            GitCommandResult(code: 128, stdout: "", stderr: "fatal: not a git repository: /w/repo/.git/worktrees/paper\n")))
        XCTAssertFalse(GitSupport.isNotRepositoryError(
            GitCommandResult(code: 128, stdout: "", stderr: "fatal: not a git repository: '/nonexistent'\n")))
        XCTAssertFalse(GitSupport.isNotRepositoryError(
            GitCommandResult(code: 128, stdout: "", stderr: "fatal: detected dubious ownership in repository at '/tmp/repo'\n")))
        XCTAssertFalse(GitSupport.isNotRepositoryError(GitCommandResult(code: 127, stdout: "", stderr: "")))
        XCTAssertFalse(GitSupport.isNotRepositoryError(GitCommandResult(code: -1, stdout: "", stderr: "ssh failed")))
    }

    func testParseStatusAndRowRefusalConsumeUnstagedRenameOrigin() {
        let raw = "## No commits yet on main\0A  M  old.tex\0 R new.tex\0M  old.tex\0"
        let status = GitSupport.parseStatus(raw, root: "/tmp/repo")
        XCTAssertEqual(status.staged.map(\.path), ["M  old.tex"])
        XCTAssertEqual(status.unstaged.count, 1)
        XCTAssertEqual(status.unstaged[0].path, "new.tex")
        XCTAssertEqual(status.unstaged[0].originalPath, "M  old.tex")
        XCTAssertEqual(status.unstaged[0].kind, .renamed)

        let probe = " R new.tex\0M  old.tex\0"
        XCTAssertNil(GitSupport.rowRefusal(status.unstaged[0], probe: probe))
        let bogusStaged = GitChange(path: "old.tex", originalPath: nil, kind: .modified, staged: true)
        XCTAssertNotNil(GitSupport.rowRefusal(bogusStaged, probe: probe))
    }

    func testIntentToAddDiscardRemovesIndexAndFile() {
        let intentToAdd = GitChange(path: "new.tex", originalPath: nil, kind: .added, staged: false)
        XCTAssertTrue(GitSupport.discardDeletesFile(intentToAdd))
        XCTAssertEqual(GitSupport.discardSteps(intentToAdd), [
            ["rm", "--cached", "--", ":(literal)new.tex"],
            ["clean", "-fd", "--", ":(literal)new.tex"],
        ])
        XCTAssertTrue(GitSupport.discardDeletesFile(GitChange(path: "new.tex", originalPath: nil, kind: .added, staged: true)))
    }

    func testDiscardDeletesFileWarnsForStagedAddedAndCopied() {
        for change in [
            GitChange(path: "new.tex", originalPath: nil, kind: .untracked, staged: false),
            GitChange(path: "new.tex", originalPath: nil, kind: .added, staged: false),
            GitChange(path: "new.tex", originalPath: "old.tex", kind: .renamed, staged: false),
            GitChange(path: "new.tex", originalPath: nil, kind: .added, staged: true),
            GitChange(path: "copy.tex", originalPath: "base.tex", kind: .copied, staged: true),
        ] {
            XCTAssertTrue(GitSupport.discardDeletesFile(change), "Expected delete warning for \(change)")
        }
        for change in [
            GitChange(path: "a.tex", originalPath: nil, kind: .modified, staged: false),
            GitChange(path: "a.tex", originalPath: nil, kind: .deleted, staged: false),
            GitChange(path: "a.tex", originalPath: nil, kind: .typeChanged, staged: false),
            GitChange(path: "a.tex", originalPath: nil, kind: .conflicted, staged: false),
            GitChange(path: "a.tex", originalPath: nil, kind: .modified, staged: true),
            GitChange(path: "a.tex", originalPath: nil, kind: .deleted, staged: true),
            GitChange(path: "a.tex", originalPath: nil, kind: .typeChanged, staged: true),
            GitChange(path: "new.tex", originalPath: "old.tex", kind: .renamed, staged: true),
        ] {
            XCTAssertFalse(GitSupport.discardDeletesFile(change), "Did not expect delete warning for \(change)")
        }
    }

    func testUnstageAllArgsIsPathLimited() {
        XCTAssertEqual(GitSupport.unstageAllArgs(), ["reset", "-q", "HEAD", "--", "."])
    }

    func testCRLFDiffParsingSplitsLinesAndCommitSections() {
        let singleDiff = "diff --git a/win.tex b/win.tex\r\n--- a/win.tex\r\n+++ b/win.tex\r\n@@ -1,2 +1,2 @@\r\n keep\r\n-old\r\n+new\r\n"
        let rows = GitSupport.parseFileDiff(singleDiff)
        let pairs = rows.compactMap { row -> (GitDiffLine?, GitDiffLine?)? in
            if case let .pair(l, r) = row { return (l, r) }
            return nil
        }
        XCTAssertEqual(pairs.count, 2)
        XCTAssertEqual(pairs[0].0?.text, "keep")
        XCTAssertEqual(pairs[1].0?.text, "old")
        XCTAssertEqual(pairs[1].1?.text, "new")

        let commitDiff = "diff --git a/win.tex b/win.tex\r\n--- a/win.tex\r\n+++ b/win.tex\r\n@@ -1,1 +1,1 @@\r\n-a\r\n+b\r\n"
            + "diff --git a/zlast.tex b/zlast.tex\n--- a/zlast.tex\n+++ b/zlast.tex\n@@ -1,1 +1,1 @@\n-x\n+y\n"
        let sections = GitSupport.parseCommitDiffSections(commitDiff)
        XCTAssertEqual(sections.map(\.file.path), ["win.tex", "zlast.tex"])
        XCTAssertEqual(sections.map(\.additions), [1, 1])
        XCTAssertEqual(sections.map(\.deletions), [1, 1])
    }

    func testInBandDiffContentDoesNotRenameSectionOrFlagBinary() {
        let patch = """
            diff --git a/notes.md b/notes.md
            --- a/notes.md
            +++ b/notes.md
            @@ -1,1 +1,3 @@
             intro
            +++ b/secret.tex
            +Binary files a/fake.bin and b/fake.bin differ
            """
        let sections = GitSupport.parseCommitDiffSections(patch)
        XCTAssertEqual(sections.count, 1)
        XCTAssertEqual(sections[0].file.path, "notes.md")
        XCTAssertFalse(sections[0].binary)
        XCTAssertFalse(GitSupport.isBinaryDiff(GitSupport.parseFileDiff(patch)))

        let realBinary = "diff --git a/fig.png b/fig.png\nBinary files a/fig.png and b/fig.png differ\n"
        XCTAssertTrue(GitSupport.isBinaryDiff(GitSupport.parseFileDiff(realBinary)))
        XCTAssertTrue(GitSupport.parseCommitDiffSections(realBinary).first?.binary == true)
    }

    func testBranchStartingWithHEADIsNotMarkedAsHead() {
        let log = "aaaa111\u{1f}Author\u{1f}1m ago\u{1f}HEAD -> main\u{1f}Tip\u{1f}aaaa1111\u{1f}Tip\u{1e}"
            + "bbbb222\u{1f}Author\u{1f}2m ago\u{1f}HEADER-rewrite, HEAD_old\u{1f}Base\u{1f}bbbb2222\u{1f}Base\u{1e}"
            + "cccc333\u{1f}Author\u{1f}3m ago\u{1f}HEAD\u{1f}Detached\u{1f}cccc3333\u{1f}Detached\u{1e}"
        let commits = GitSupport.parseLog(log)
        XCTAssertEqual(commits.count, 3)
        XCTAssertTrue(commits[0].isHead)
        XCTAssertEqual(commits[0].refs, ["main"])
        XCTAssertFalse(commits[1].isHead)
        XCTAssertEqual(commits[1].refs, ["HEADER-rewrite", "HEAD_old"])
        XCTAssertTrue(commits[2].isHead)
        XCTAssertEqual(commits[2].refs, [])
    }

    func testDiffArgsDisableColorAndExternalDiff() {
        for args in [
            GitSupport.diffArgs(staged: false),
            GitSupport.diffArgs(staged: true),
            GitSupport.fileDiffArgs("abc", path: "a.tex"),
            GitSupport.commitDiffArgs("abc"),
        ] {
            XCTAssertTrue(args.contains("--no-color"), "Missing --no-color in \(args)")
            XCTAssertTrue(args.contains("--no-ext-diff"), "Missing --no-ext-diff in \(args)")
        }
    }

    func testDiffCommandSucceededRejectsExitOneErrorWithEmptyStdout() {
        XCTAssertFalse(GitSupport.diffCommandSucceeded(
            GitCommandResult(code: 1, stdout: "", stderr: "error: Could not access 'figs/null'\n"),
            acceptsDifferences: true))
        XCTAssertTrue(GitSupport.diffCommandSucceeded(
            GitCommandResult(code: 1, stdout: "diff --git a/dev/null b/a.tex\n", stderr: ""),
            acceptsDifferences: true))
        XCTAssertFalse(GitSupport.diffCommandSucceeded(
            GitCommandResult(code: 1, stdout: "diff", stderr: ""),
            acceptsDifferences: false))
    }

    func testTruncateUTF8ToLineBoundary() {
        let data = Data("line1\nline2\nline3\n".utf8)
        let exact = GitSupport.truncateUTF8ToLineBoundary(data, maxBytes: 100)
        XCTAssertFalse(exact.truncated)
        XCTAssertEqual(exact.text, "line1\nline2\nline3\n")

        let cut = GitSupport.truncateUTF8ToLineBoundary(data, maxBytes: 10)
        XCTAssertTrue(cut.truncated)
        XCTAssertEqual(cut.text, "line1\n")
    }

    func testSnapshotFilesSkipsDeletedNestedAndGitlinks() {
        let status = "M  a.tex\0?? figs/new.tex\0D  gone.tex\0?? nested/\0M  lib\0 R renamed.tex\0orig.tex\0"
        let index = "100644 deadbeef 0\ta.tex\0160000 cafebabe 0\tlib\0"
        XCTAssertEqual(GitSupport.snapshotFiles(status, indexOutput: index), ["a.tex", "figs/new.tex", "renamed.tex"])
        XCTAssertEqual(GitSupport.hashObjectArgs(["-x.tex"]), ["hash-object", "--no-filters", "--", "-x.tex"])
    }

    func testStagedRowProbeIgnoresDirtySubmodules() {
        let staged = GitChange(path: "lib", originalPath: nil, kind: .modified, staged: true)
        let unstaged = GitChange(path: "lib", originalPath: nil, kind: .modified, staged: false)
        XCTAssertTrue(GitSupport.rowProbeArgs(staged).contains("--ignore-submodules=dirty"))
        XCTAssertFalse(GitSupport.rowProbeArgs(unstaged).contains("--ignore-submodules=dirty"))
        // R17M-01: discarding a new name runs `git rm -f`, which deletes the submodule's folder.
        for kind in [GitChangeKind.added, .renamed] {
            let new = GitChange(path: "lib", originalPath: kind == .renamed ? "old" : nil, kind: kind, staged: true)
            XCTAssertTrue(GitSupport.rowProbeArgs(new).contains("--ignore-submodules=none"))
            XCTAssertTrue(GitSupport.snapshotStatusArgs(new).contains("--ignore-submodules=none"))
        }
    }

    /// R17M-01: Discard of a submodule just added or renamed keeps the work inside; Unstage still runs.
    func testDiscardOfANewSubmoduleKeepsTheWorkInside() throws {
        for renamed in [false, true] {
            let (library, repo) = (try Repository(), try Repository())
            defer { for each in [library, repo] { try? FileManager.default.removeItem(at: each.root) } }
            try Data("one\n".utf8).write(to: library.root.appendingPathComponent("a.tex"))
            for args in [["add", "a.tex"], ["commit", "-qm", "one"]] { try library.git(args) }
            try repo.git(["commit", "-q", "--allow-empty", "-m", "start"])
            try repo.git(["-c", "protocol.file.allow=always", "submodule", "--quiet", "add", library.root.path, "parts"])
            if renamed {
                try repo.git(["commit", "-qam", "parts"])
                try repo.git(["mv", "parts", "moved"])
            }
            let change = GitChange(path: renamed ? "moved" : "parts", originalPath: renamed ? "parts" : nil,
                                   kind: renamed ? .renamed : .added, staged: true)
            let work = repo.root.appendingPathComponent(change.path + "/a.tex")
            try Data("mine\n".utf8).write(to: work)
            XCTAssertThrowsError(try repo.act(change, GitSupport.discardSteps(change)))
            XCTAssertEqual(try String(contentsOf: work, encoding: .utf8), "mine\n")
            // Unstage leaves the folder alone, so it still runs; so does Discard of a clean submodule.
            XCTAssertNil(GitSupport.rowRefusal(change, probe: try repo.git(GitSupport.rowProbeArgs(change))))
            try Data("one\n".utf8).write(to: work)
            XCTAssertNil(GitSupport.rowRefusal(change, probe: try repo.git(GitSupport.rowProbeArgs(change)), rewritesWorktree: true))
        }
    }

    /// R17M-16: Discard restores the mode too, so a `chmod` after the prompt is a change.
    func testLocalRowSnapshotNotesTheExecutableBit() async throws {
        let repo = try Repository()
        defer { try? FileManager.default.removeItem(at: repo.root) }
        let script = repo.root.appendingPathComponent("run.sh")
        try Data("echo\n".utf8).write(to: script)
        func snapshot() async throws -> String {
            let row = GitChange(path: "run.sh", originalPath: nil, kind: .untracked, staged: false)
            let outcome = await GitSupport.rowSnapshot(row, in: repo.root, isRemote: false) { args in
                let output = try? repo.git(args)
                return GitCommandResult(code: output == nil ? 1 : 0, stdout: output ?? "")
            }
            guard case let .ok(text) = outcome else { throw CocoaError(.fileReadUnknown) }
            return text
        }
        let before = try await snapshot()
        try FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: script.path)
        let after = try await snapshot()
        XCTAssertNotEqual(before, after)
    }

    /// R14M-26: when a remote login shell prints a banner, the transport truncates
    /// before `stdout` reaches `maxBytes`. `boundedCommandResult` must preserve
    /// `truncated`, trim to a complete line, and treat the cut-off diff as code 0.
    func testBoundedCommandResultHandlesTruncatedRemoteOutputWithBanner() async throws {
        let cut = GitCommandResult(code: 9, stdout: "line1\nline2\npartial", stderr: "", truncated: true)
        let finalized = GitSupport.boundedCommandResult(cut, maxBytes: 4096)
        XCTAssertTrue(finalized.truncated)
        XCTAssertTrue(finalized.result.truncated)
        XCTAssertEqual(finalized.result.code, 0)
        XCTAssertEqual(finalized.result.stdout, "line1\nline2\n")
        XCTAssertTrue(GitSupport.diffCommandSucceeded(finalized.result, acceptsDifferences: false))

        let realFailure = GitCommandResult(code: 128, stdout: "", stderr: "fatal: bad object", truncated: false)
        let failed = GitSupport.boundedCommandResult(realFailure, maxBytes: 4096)
        XCTAssertFalse(failed.truncated)
        XCTAssertEqual(failed.result.code, 128)
        XCTAssertFalse(GitSupport.diffCommandSucceeded(failed.result, acceptsDifferences: false))

        // End-to-end with SSHClient and a login shell printing a greeting banner.
        let repo = try Repository()
        defer { try? FileManager.default.removeItem(at: repo.root) }
        let fakeHome = FileManager.default.temporaryDirectory
            .appendingPathComponent("pitex-git-banner-home-\(UUID().uuidString)", isDirectory: true)
        try FileManager.default.createDirectory(at: fakeHome, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: fakeHome) }
        try "echo 'Welcome!'\n".write(to: fakeHome.appendingPathComponent(".bash_profile"), atomically: true, encoding: .utf8)
        try "echo 'Welcome!'\n".write(to: fakeHome.appendingPathComponent(".profile"), atomically: true, encoding: .utf8)

        try repo.write("big.tex", "old\n")
        try repo.commit()
        let bigBody = String(repeating: String(repeating: "a", count: 100) + "\n", count: 150)
        try repo.write("big.tex", bigBody)

        let sshScript = fakeHome.appendingPathComponent("banner-ssh.sh")
        let scriptText = """
            #!/bin/sh
            export HOME="\(fakeHome.path)"
            export SHELL="/bin/bash"
            for last; do :; done
            eval "exec $last"
            """
        try scriptText.write(to: sshScript, atomically: true, encoding: .utf8)
        try FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: sshScript.path)

        let cap = 4096
        let client = SSHClient(
            connection: SSHConnection(name: "bannerbox", destination: "localhost"),
            sshExecutable: sshScript,
            controlDirectory: nil
        )
        let sshRes = try await client.runGit(
            GitSupport.workingFileDiffArgs(GitChange(path: "big.tex", originalPath: nil, kind: .modified, staged: false)),
            in: repo.root.path,
            timeout: 30,
            maxStdoutBytes: cap + 1
        )
        XCTAssertTrue(sshRes.truncated)
        XCTAssertEqual(sshRes.standardOutput.count, cap + 1)
        let wrapped = GitCommandResult(
            code: sshRes.status,
            stdout: sshRes.stdoutText,
            stderr: sshRes.stderrText,
            truncated: sshRes.truncated
        )
        let bounded = GitSupport.boundedCommandResult(wrapped, maxBytes: cap)
        XCTAssertTrue(bounded.truncated)
        XCTAssertEqual(bounded.result.code, 0)
        XCTAssertTrue(GitSupport.diffCommandSucceeded(bounded.result, acceptsDifferences: false))
        XCTAssertTrue(bounded.result.stdout.hasSuffix("\n"))
    }

    /// R14M-27: UI row identifiers, status equality, and gitlink filtering must
    /// preserve raw UTF-8 bytes so NFC and NFD paths never collide.
    func testGitChangeAndCommitFileUseByteExactIdentity() {
        let nfc = "caf\u{00E9}.tex"
        let nfd = "cafe\u{0301}.tex"
        let cNfc = GitChange(path: nfc, originalPath: nil, kind: .modified, staged: false)
        let cNfd = GitChange(path: nfd, originalPath: nil, kind: .modified, staged: false)
        XCTAssertNotEqual(cNfc, cNfd)
        XCTAssertNotEqual(cNfc.id, cNfd.id)
        let cNfcStaged = GitChange(path: nfc, originalPath: nil, kind: .modified, staged: true)
        XCTAssertNotEqual(cNfc.id, cNfcStaged.id)

        let fNfc = GitCommitFile(path: nfc, kind: .modified)
        let fNfd = GitCommitFile(path: nfd, kind: .modified)
        XCTAssertNotEqual(fNfc, fNfd)
        XCTAssertNotEqual(fNfc.id, fNfd.id)

        let sNfc = GitSupport.parseStatus("## caf\u{00E9}\0", root: "/tmp/caf\u{00E9}")
        let sNfd = GitSupport.parseStatus("## cafe\u{0301}\0", root: "/tmp/caf\u{00E9}")
        XCTAssertNotEqual(sNfc, sNfd)
        XCTAssertTrue(GitSupport.commitScopeChanged(shown: sNfc, now: sNfd))

        let status = "M  \(nfd)\0"
        let index = "160000 cafebabe 0\t\(nfc)\0"
        XCTAssertEqual(GitSupport.snapshotFiles(status, indexOutput: index), [nfd])
    }

    /// R14M-28: Commit must refuse when branch, HEAD OID, or staged content/mode
    /// changed after review, even when the visible staged file list is unchanged.
    func testCommitScopeChangedRejectsBranchHeadAndStagedContentChanges() throws {
        XCTAssertEqual(GitSupport.parseHeadOid(fromReferences: "aaa111 HEAD\nbbb222 refs/heads/HEAD\nccc333 refs/remotes/origin/HEAD\n"), "aaa111")
        XCTAssertNil(GitSupport.parseHeadOid(fromReferences: "bbb222 refs/heads/HEAD\nccc333 refs/heads/main\n"))
        XCTAssertNil(GitSupport.parseHeadOid(fromReferences: ""))

        let repo = try Repository()
        defer { try? FileManager.default.removeItem(at: repo.root) }

        func review() throws -> GitStatus {
            let statusOut = try repo.git(GitSupport.statusArgs)
            let headOid = (try? repo.git(GitSupport.verifyRefArgs("HEAD")))?
                .trimmingCharacters(in: .whitespacesAndNewlines)
            var status = GitSupport.parseStatus(statusOut, root: repo.root.path, headOid: headOid?.isEmpty == true ? nil : headOid)
            if status.hasCommittableStagedChanges {
                status.stagedHashes = GitSupport.parseStagedHashes(try repo.git(GitSupport.stagedHashesArgs))
            }
            return status
        }

        // Unborn branch switch via symbolic-ref with identical staged rows.
        try repo.write("main.tex", "first\n")
        try repo.git(["add", "main.tex"])
        let unborn = try review()
        XCTAssertNil(unborn.headOid)
        XCTAssertFalse(GitSupport.commitScopeChanged(shown: unborn, now: try review()))
        try repo.git(["symbolic-ref", "HEAD", "refs/heads/other"])
        XCTAssertTrue(GitSupport.commitScopeChanged(shown: unborn, now: try review()))

        // Initial commit + second commit with same tree, then reset --soft and branch switches.
        try repo.git(["symbolic-ref", "HEAD", "refs/heads/main"])
        try repo.commit()
        let firstHead = try repo.git(["rev-parse", "HEAD"]).trimmingCharacters(in: .whitespacesAndNewlines)
        try repo.git(["branch", "other"])
        try repo.git(["commit", "--allow-empty", "-qm", "same tree"])
        let secondHead = try repo.git(["rev-parse", "HEAD"]).trimmingCharacters(in: .whitespacesAndNewlines)

        try repo.write("main.tex", "reviewed\n")
        try repo.git(["add", "main.tex"])
        let shown = try review()
        XCTAssertEqual(shown.headOid, secondHead)
        XCTAssertFalse(GitSupport.commitScopeChanged(shown: shown, now: try review()))

        // Unstaged/untracked edits and newly staged .pitex-live outputs do not trip scope.
        try repo.write("notes.tex", "untracked\n")
        try FileManager.default.createDirectory(
            at: repo.root.appendingPathComponent(".pitex-live/main"),
            withIntermediateDirectories: true
        )
        try repo.write(".pitex-live/main/main.pdf", "pdf\n")
        try repo.git(["add", "-f", ".pitex-live/main/main.pdf"])
        XCTAssertFalse(GitSupport.commitScopeChanged(shown: shown, now: try review()))
        try repo.git(["rm", "-q", "-f", "--cached", ".pitex-live/main/main.pdf"])

        // Same-path staged content replacement on the exact same branch and HEAD.
        try repo.write("main.tex", "UNREVIEWED\n")
        try repo.git(["add", "main.tex"])
        let replaced = try review()
        XCTAssertEqual(shown.staged, replaced.staged)
        XCTAssertTrue(GitSupport.commitScopeChanged(shown: shown, now: replaced))

        // Restore reviewed bytes -> matches again.
        try repo.write("main.tex", "reviewed\n")
        try repo.git(["add", "main.tex"])
        XCTAssertFalse(GitSupport.commitScopeChanged(shown: shown, now: try review()))

        // Mode-only change staged on the same path.
        try repo.git(["update-index", "--chmod=+x", "main.tex"])
        XCTAssertTrue(GitSupport.commitScopeChanged(shown: shown, now: try review()))
        try repo.git(["update-index", "--chmod=-x", "main.tex"])
        XCTAssertFalse(GitSupport.commitScopeChanged(shown: shown, now: try review()))

        // HEAD moved via reset --soft on the same branch.
        try repo.git(["reset", "--soft", firstHead])
        let afterSoft = try review()
        XCTAssertEqual(shown.staged, afterSoft.staged)
        XCTAssertTrue(GitSupport.commitScopeChanged(shown: shown, now: afterSoft))

        // Branch switch carrying staged change.
        let onMain = try review()
        try repo.git(["switch", "-q", "other"])
        XCTAssertTrue(GitSupport.commitScopeChanged(shown: onMain, now: try review()))

        // Detaching HEAD and moving detached HEAD.
        let attached = try review()
        try repo.git(["switch", "-q", "--detach"])
        XCTAssertTrue(GitSupport.commitScopeChanged(shown: attached, now: try review()))
        let detached = try review()
        XCTAssertFalse(GitSupport.commitScopeChanged(shown: detached, now: try review()))
        try repo.git(["reset", "--soft", secondHead])
        XCTAssertTrue(GitSupport.commitScopeChanged(shown: detached, now: try review()))
    }

    /// R14M-30: Discard rowSnapshot must fingerprint broken symlinks, directory
    /// symlinks, FIFO symlinks, and untracked folders holding them via lstat/readlink
    /// without ever passing symlinks or FIFOs to `git hash-object`.
    func testRowSnapshotHandlesBrokenDirAndFifoSymlinksLocallyAndRemotely() async throws {
        let repo = try Repository()
        defer { try? FileManager.default.removeItem(at: repo.root) }
        let fm = FileManager.default

        try repo.write("fig.pdf", "pdf-bytes\n")
        try repo.write("fifo_tracked.tex", "regular\n")
        try fm.createDirectory(at: repo.root.appendingPathComponent("sub"), withIntermediateDirectories: true)
        try repo.write("sub/a.tex", "a\n")
        try fm.createSymbolicLink(
            atPath: repo.root.appendingPathComponent("sym_to_reg").path,
            withDestinationPath: "sub/a.tex"
        )
        try repo.commit()

        let fifoPath = repo.root.appendingPathComponent("pipe.fifo").path
        XCTAssertEqual(mkfifo(fifoPath, 0o600), 0)

        // (a) Untracked broken symlink
        try fm.createSymbolicLink(
            atPath: repo.root.appendingPathComponent("broken_link").path,
            withDestinationPath: "/nonexistent/target1"
        )
        // (b) Tracked file replaced by broken symlink (typechange)
        try fm.removeItem(at: repo.root.appendingPathComponent("fig.pdf"))
        try fm.createSymbolicLink(
            atPath: repo.root.appendingPathComponent("fig.pdf").path,
            withDestinationPath: "/nonexistent/pdf1"
        )
        // (c) Untracked directory symlink
        try fm.createSymbolicLink(
            atPath: repo.root.appendingPathComponent("dir_link").path,
            withDestinationPath: "sub"
        )
        // (d) Untracked directory containing broken symlink, dir symlink, and regular file
        try fm.createDirectory(at: repo.root.appendingPathComponent("trash_dir"), withIntermediateDirectories: true)
        try fm.createSymbolicLink(
            atPath: repo.root.appendingPathComponent("trash_dir/dead").path,
            withDestinationPath: "/nonexistent/dead1"
        )
        try fm.createSymbolicLink(
            atPath: repo.root.appendingPathComponent("trash_dir/dirlink").path,
            withDestinationPath: "../sub"
        )
        try repo.write("trash_dir/note.tex", "v1\n")
        // (e) Symlinks to FIFO (untracked and tracked typechange)
        try fm.createSymbolicLink(
            atPath: repo.root.appendingPathComponent("fifo_link").path,
            withDestinationPath: "pipe.fifo"
        )
        try fm.removeItem(at: repo.root.appendingPathComponent("fifo_tracked.tex"))
        try fm.createSymbolicLink(
            atPath: repo.root.appendingPathComponent("fifo_tracked.tex").path,
            withDestinationPath: "pipe.fifo"
        )
        // (f) Staged broken symlink (index mode 120000)
        try fm.createSymbolicLink(
            atPath: repo.root.appendingPathComponent("staged_link").path,
            withDestinationPath: "/nonexistent/staged"
        )
        try repo.git(["add", "staged_link"])
        // (g) Tracked symlink (index mode 120000) replaced on disk by regular file
        try fm.removeItem(at: repo.root.appendingPathComponent("sym_to_reg"))
        try repo.write("sym_to_reg", "now-regular-1\n")
        // (h) Leading-dash symlink and regular file
        try fm.createSymbolicLink(
            atPath: repo.root.appendingPathComponent("-dash_link").path,
            withDestinationPath: "-target"
        )
        try repo.write("-dash.tex", "dash\n")

        final class Recorder: @unchecked Sendable {
            var calls: [[String]] = []
        }

        func runGit(_ args: [String], recorder: Recorder? = nil) async -> GitCommandResult {
            recorder?.calls.append(args)
            let p = Process(), out = Pipe(), err = Pipe()
            p.executableURL = URL(fileURLWithPath: "/usr/bin/git")
            p.arguments = args
            p.currentDirectoryURL = repo.root
            p.standardOutput = out
            p.standardError = err
            guard (try? p.run()) != nil else { return GitCommandResult(code: -1, stdout: "", stderr: "spawn failed") }
            let outData = out.fileHandleForReading.readDataToEndOfFile()
            let errData = err.fileHandleForReading.readDataToEndOfFile()
            p.waitUntilExit()
            return GitCommandResult(
                code: p.terminationStatus,
                stdout: String(decoding: outData, as: UTF8.self),
                stderr: String(decoding: errData, as: UTF8.self)
            )
        }

        let status = try repo.rows()
        let allChanges = status.staged + status.unstaged
        XCTAssertTrue(allChanges.contains { $0.path == "broken_link" })
        XCTAssertTrue(allChanges.contains { $0.path == "fig.pdf" })
        XCTAssertTrue(allChanges.contains { $0.path == "dir_link" })
        XCTAssertTrue(allChanges.contains { $0.path == "trash_dir/" })
        XCTAssertTrue(allChanges.contains { $0.path == "fifo_link" })
        XCTAssertTrue(allChanges.contains { $0.path == "fifo_tracked.tex" })
        XCTAssertTrue(allChanges.contains { $0.path == "staged_link" && $0.staged })
        XCTAssertTrue(allChanges.contains { $0.path == "sym_to_reg" })
        XCTAssertTrue(allChanges.contains { $0.path == "-dash_link" })
        XCTAssertTrue(allChanges.contains { $0.path == "-dash.tex" })

        for isRemote in [false, true] {
            var baselines: [Data: String] = [:]
            for change in allChanges {
                let recorder = Recorder()
                let outcome = await GitSupport.rowSnapshot(change, in: repo.root, isRemote: isRemote) { args in
                    await runGit(args, recorder: recorder)
                }
                guard case let .ok(snap) = outcome else {
                    return XCTFail("rowSnapshot(isRemote: \(isRemote)) failed for \(change.path): \(outcome)")
                }
                baselines[change.id] = snap
                if !isRemote {
                    let hashCalls = recorder.calls.filter { $0.first == "hash-object" }
                    let nonRegularOnly = ["broken_link", "fig.pdf", "dir_link", "fifo_link", "fifo_tracked.tex", "staged_link", "-dash_link"]
                    if nonRegularOnly.contains(change.path) {
                        XCTAssertTrue(hashCalls.isEmpty, "hash-object must never run on symlink \(change.path): \(hashCalls)")
                    }
                    if change.path == "trash_dir/" {
                        XCTAssertEqual(hashCalls, [["hash-object", "--no-filters", "--", "trash_dir/note.tex"]])
                    }
                }
            }

            // Mutating symlink targets or regular files inside trash_dir/ or sym_to_reg must change the snapshot.
            try fm.removeItem(at: repo.root.appendingPathComponent("broken_link"))
            try fm.createSymbolicLink(
                atPath: repo.root.appendingPathComponent("broken_link").path,
                withDestinationPath: "/nonexistent/target2"
            )
            let brokenRow = try XCTUnwrap(allChanges.first { $0.path == "broken_link" })
            guard case let .ok(brokenAfter) = await GitSupport.rowSnapshot(brokenRow, in: repo.root, isRemote: isRemote, run: { await runGit($0) }) else {
                return XCTFail("broken_link re-snapshot failed")
            }
            XCTAssertNotEqual(brokenAfter, baselines[brokenRow.id])
            try fm.removeItem(at: repo.root.appendingPathComponent("broken_link"))
            try fm.createSymbolicLink(
                atPath: repo.root.appendingPathComponent("broken_link").path,
                withDestinationPath: "/nonexistent/target1"
            )

            try fm.removeItem(at: repo.root.appendingPathComponent("trash_dir/dead"))
            try fm.createSymbolicLink(
                atPath: repo.root.appendingPathComponent("trash_dir/dead").path,
                withDestinationPath: "/nonexistent/dead2"
            )
            let trashRow = try XCTUnwrap(allChanges.first { $0.path == "trash_dir/" })
            guard case let .ok(trashAfterLink) = await GitSupport.rowSnapshot(trashRow, in: repo.root, isRemote: isRemote, run: { await runGit($0) }) else {
                return XCTFail("trash_dir re-snapshot after link change failed")
            }
            XCTAssertNotEqual(trashAfterLink, baselines[trashRow.id])
            try fm.removeItem(at: repo.root.appendingPathComponent("trash_dir/dead"))
            try fm.createSymbolicLink(
                atPath: repo.root.appendingPathComponent("trash_dir/dead").path,
                withDestinationPath: "/nonexistent/dead1"
            )

            try repo.write("trash_dir/note.tex", "v2\n")
            guard case let .ok(trashAfterFile) = await GitSupport.rowSnapshot(trashRow, in: repo.root, isRemote: isRemote, run: { await runGit($0) }) else {
                return XCTFail("trash_dir re-snapshot after file edit failed")
            }
            XCTAssertNotEqual(trashAfterFile, baselines[trashRow.id])
            try repo.write("trash_dir/note.tex", "v1\n")

            try repo.write("sym_to_reg", "now-regular-2\n")
            let symToRegRow = try XCTUnwrap(allChanges.first { $0.path == "sym_to_reg" })
            guard case let .ok(regAfter) = await GitSupport.rowSnapshot(symToRegRow, in: repo.root, isRemote: isRemote, run: { await runGit($0) }) else {
                return XCTFail("sym_to_reg re-snapshot failed")
            }
            XCTAssertNotEqual(regAfter, baselines[symToRegRow.id])
            try repo.write("sym_to_reg", "now-regular-1\n")
        }
    }

    /// R15M-24 & R15M-25: `commitScopeChanged` catches in-progress head ref changes
    /// (`MERGE_HEAD`, etc.) and unstaged worktree content edits before `commit -am`.
    func testCommitScopeChangedDetectsInProgressHeadsAndWorktreeEdits() async throws {
        let repo = try Repository()
        defer { try? FileManager.default.removeItem(at: repo.root) }
        try repo.write("main.tex", "v1\n")
        try repo.commit()

        try repo.git(["checkout", "-q", "-b", "feature"])
        try repo.write("feature.tex", "feat\n")
        try repo.commit()
        try repo.git(["checkout", "-q", "main"])

        // R15M-25: unstaged worktree edit after list was shown.
        try repo.write("main.tex", "reviewed\n")
        func readLocal() throws -> GitStatus {
            let raw = try repo.git(GitSupport.statusArgs)
            let head = try repo.git(GitSupport.verifyRefArgs("HEAD")).trimmingCharacters(in: .whitespacesAndNewlines)
            var status = GitSupport.parseStatus(raw, root: repo.root.path, headOid: head)
            status.inProgressHeads = GitSupport.readLocalInProgressHeads(in: repo.root.path) ?? [:]
            status.worktreeFingerprint = GitSupport.localWorktreeFingerprint(for: status, in: repo.root.path)
            return status
        }
        let shown = try readLocal()
        XCTAssertNotNil(shown.worktreeFingerprint)
        XCTAssertFalse(GitSupport.commitScopeChanged(shown: shown, now: try readLocal()))

        try repo.write("main.tex", "unreviewed-secret\n")
        let edited = try readLocal()
        XCTAssertEqual(shown.unstaged, edited.unstaged)
        XCTAssertTrue(GitSupport.commitScopeChanged(shown: shown, now: edited))

        // Restore reviewed content -> matches again.
        try repo.write("main.tex", "reviewed\n")
        XCTAssertFalse(GitSupport.commitScopeChanged(shown: shown, now: try readLocal()))

        // R15M-24: MERGE_HEAD appearing with identical status/branch/HEAD.
        try repo.git(["checkout", "--", "main.tex"])
        let cleanShown = try readLocal()
        XCTAssertTrue(cleanShown.inProgressHeads.isEmpty)

        try repo.git(["merge", "--no-commit", "--no-ff", "-s", "ours", "feature"])
        let duringMerge = try readLocal()
        XCTAssertNotNil(duringMerge.inProgressHeads["MERGE_HEAD"])
        XCTAssertTrue(GitSupport.commitScopeChanged(shown: cleanShown, now: duringMerge))
    }

    /// R15M-86: Untracked file literally named `-` passes `./-` to `git diff --no-index`.
    func testWorkingFileDiffArgsEscapesDashFilename() {
        let dash = GitChange(path: "-", originalPath: nil, kind: .untracked, staged: false)
        let args = GitSupport.workingFileDiffArgs(dash)
        XCTAssertEqual(args.last, "./-")
        let normal = GitChange(path: "notes.tex", originalPath: nil, kind: .untracked, staged: false)
        XCTAssertEqual(GitSupport.workingFileDiffArgs(normal).last, "notes.tex")
    }

    /// R16M-10: `commit -am` also takes the owner's execute bit and a submodule's commit, so the
    /// local and the remote fingerprint see both, in a linked worktree too.
    func testCommitFingerprintSeesTheExecuteBitAndTheSubmoduleCommit() async throws {
        let repo = try Repository()
        let linked = repo.root.appendingPathExtension("linked")
        defer {
            try? FileManager.default.removeItem(at: linked)
            try? FileManager.default.removeItem(at: repo.root)
        }
        try repo.git(["config", "core.filemode", "true"])
        try repo.write("script.sh", "base\n")
        try repo.commit()
        try repo.git(["worktree", "add", "-q", linked.path])

        for root in [repo.root, linked] {
            func git(_ args: [String]) throws { try repo.git(["-C", root.path] + args) }
            let author = ["-c", "user.name=T", "-c", "user.email=t@example.invalid"]
            func commitInside(_ text: String) throws {
                try Data(text.utf8).write(to: root.appendingPathComponent("refs/db"))
                try git(["-C", "refs"] + author + ["commit", "-qam", text])
            }
            try git(["init", "-q", "refs"])
            try Data("v1".utf8).write(to: root.appendingPathComponent("refs/db"))
            try git(["-C", "refs", "add", "db"])
            try commitInside("v1")
            try git(["-c", "advice.addEmbeddedRepo=false", "add", "refs"])
            try git(["commit", "-qm", "add refs"])

            let script = root.appendingPathComponent("script.sh")
            func chmodScript(_ mode: Int) throws {
                try FileManager.default.setAttributes([.posixPermissions: mode], ofItemAtPath: script.path)
            }
            try Data("reviewed\n".utf8).write(to: script)
            try chmodScript(0o644)
            try commitInside("v2")

            let status = GitSupport.parseStatus(try repo.git(["-C", root.path] + GitSupport.statusArgs), root: root.path)
            XCTAssertEqual(GitSupport.commitWorktreeFiles(status), ["refs", "script.sh"])
            func fingerprint(remote: Bool) async throws -> String {
                let outcome = await GitSupport.commitWorktreeFingerprint(for: status, in: root, isRemote: remote) { args in
                    do { return GitCommandResult(code: 0, stdout: try repo.git(["-C", root.path] + args), stderr: "") }
                    catch { return GitCommandResult(code: 1, stdout: "", stderr: "\(error)") }
                }
                guard case let .ok(print?) = outcome else { throw NSError(domain: "fingerprint: \(outcome)", code: 1) }
                return print
            }
            for remote in [false, true] {
                let name = "\(root.lastPathComponent), remote: \(remote)"
                let shown = try await fingerprint(remote: remote)
                // Git ignores the group's bit.
                try chmodScript(0o654)
                let groupOnly = try await fingerprint(remote: remote)
                XCTAssertEqual(groupOnly, shown, name)
                try chmodScript(0o744)
                let executable = try await fingerprint(remote: remote)
                XCTAssertNotEqual(executable, shown, name)
                try chmodScript(0o644)
                let restored = try await fingerprint(remote: remote)
                XCTAssertEqual(restored, shown, name)
                try commitInside("v3 \(remote)")
                let moved = try await fingerprint(remote: remote)
                XCTAssertNotEqual(moved, shown, name)
                // Packing the branch is no new commit, and a commit after it is seen.
                try git(["-C", "refs", "pack-refs", "--all"])
                let packed = try await fingerprint(remote: remote)
                XCTAssertEqual(packed, moved, name)
                try commitInside("v4 \(remote)")
                try git(["-C", "refs", "pack-refs", "--all"])
                let repacked = try await fingerprint(remote: remote)
                XCTAssertNotEqual(repacked, moved, name)
            }
        }
    }

    /// Runs `git` in `dir`, returning `(exitCode, stdout, stderr)`.
    private func runGitResult(_ args: [String], in dir: URL) throws -> GitCommandResult {
        let p = Process(), out = Pipe(), err = Pipe()
        p.executableURL = URL(fileURLWithPath: "/usr/bin/git")
        p.arguments = args
        p.currentDirectoryURL = dir
        p.standardOutput = out
        p.standardError = err
        p.standardInput = FileHandle.nullDevice
        try p.run()
        let outData = out.fileHandleForReading.readDataToEndOfFile()
        let errData = err.fileHandleForReading.readDataToEndOfFile()
        p.waitUntilExit()
        return GitCommandResult(
            code: p.terminationStatus,
            stdout: String(decoding: outData, as: UTF8.self),
            stderr: String(decoding: errData, as: UTF8.self)
        )
    }

    private func initSeededRepo(at dir: URL, file: String = "a.tex", content: String = "seed\n") throws {
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        for args in [
            ["init", "-q", "-b", "main"],
            ["config", "user.name", "Pitex Test"],
            ["config", "user.email", "test@example.invalid"],
        ] {
            XCTAssertEqual(try runGitResult(args, in: dir).code, 0)
        }
        try Data(content.utf8).write(to: dir.appendingPathComponent(file))
        XCTAssertEqual(try runGitResult(["add", "."], in: dir).code, 0)
        XCTAssertEqual(try runGitResult(["commit", "-q", "-m", "init"], in: dir).code, 0)
    }

    /// R23D-01 Case A + clean control: 3-level nested submodule `lib/mid/deep` with
    /// `submodule.deep.ignore` set to `all`, `dirty`, or `untracked` in `mid/.gitmodules`.
    func testR23D01NestedSubmoduleIgnoreModesRefuseDirtyAndAllowCleanControl() throws {
        for ignoreMode in ["all", "dirty", "untracked"] {
            let base = FileManager.default.temporaryDirectory
                .appendingPathComponent("pitex-r23d01-a-\(ignoreMode)-\(UUID().uuidString)", isDirectory: true)
            defer { try? FileManager.default.removeItem(at: base) }

            let deepSrc = base.appendingPathComponent("deep-src")
            let midSrc = base.appendingPathComponent("mid-src")
            let libSrc = base.appendingPathComponent("lib-src")
            let outer = base.appendingPathComponent("outer")

            try initSeededRepo(at: deepSrc, file: "d.tex", content: "deep\n")
            try initSeededRepo(at: midSrc, file: "m.tex", content: "mid\n")
            XCTAssertEqual(try runGitResult(["-c", "protocol.file.allow=always", "submodule", "-q", "add", deepSrc.path, "deep"], in: midSrc).code, 0)
            XCTAssertEqual(try runGitResult(["config", "-f", ".gitmodules", "submodule.deep.ignore", ignoreMode], in: midSrc).code, 0)
            XCTAssertEqual(try runGitResult(["add", ".gitmodules", "deep"], in: midSrc).code, 0)
            XCTAssertEqual(try runGitResult(["commit", "-q", "-m", "add deep"], in: midSrc).code, 0)

            try initSeededRepo(at: libSrc, file: "l.tex", content: "lib\n")
            XCTAssertEqual(try runGitResult(["-c", "protocol.file.allow=always", "submodule", "-q", "add", midSrc.path, "mid"], in: libSrc).code, 0)
            XCTAssertEqual(try runGitResult(["commit", "-q", "-m", "add mid"], in: libSrc).code, 0)

            try initSeededRepo(at: outer, file: "main.tex", content: "main\n")
            XCTAssertEqual(try runGitResult(["-c", "protocol.file.allow=always", "submodule", "-q", "add", libSrc.path, "lib"], in: outer).code, 0)
            XCTAssertEqual(try runGitResult(["-c", "protocol.file.allow=always", "submodule", "-q", "update", "--init", "--recursive"], in: outer).code, 0)

            // Clean 3-level gitfile control: allowed for both keepsHistory modes even with ignore=<mode>.
            XCTAssertEqual(try runGitResult(GitSupport.submoduleWorkArgs("lib", keepsHistory: false), in: outer).code, 0, "clean control keepsHistory=false (\(ignoreMode))")
            XCTAssertEqual(try runGitResult(GitSupport.submoduleWorkArgs("lib", keepsHistory: true), in: outer).code, 0, "clean control keepsHistory=true (\(ignoreMode))")

            // Untracked file in deep submodule must be refused for both keepsHistory modes.
            let draft = outer.appendingPathComponent("lib/mid/deep/UNSAVED_DRAFT.tex")
            try Data("precious\n".utf8).write(to: draft)
            XCTAssertNotEqual(try runGitResult(GitSupport.submoduleWorkArgs("lib", keepsHistory: false), in: outer).code, 0, "untracked deep draft must be refused (\(ignoreMode))")
            XCTAssertNotEqual(try runGitResult(GitSupport.submoduleWorkArgs("lib", keepsHistory: true), in: outer).code, 0, "untracked deep draft must be refused with keepsHistory=true (\(ignoreMode))")
            try FileManager.default.removeItem(at: draft)

            // Modified tracked file in deep submodule must also be refused.
            let deepFile = outer.appendingPathComponent("lib/mid/deep/d.tex")
            try Data("modified deep\n".utf8).write(to: deepFile)
            XCTAssertNotEqual(try runGitResult(GitSupport.submoduleWorkArgs("lib", keepsHistory: false), in: outer).code, 0, "modified deep file must be refused (\(ignoreMode))")
            try Data("deep\n".utf8).write(to: deepFile)

            // Restored clean state passes again.
            XCTAssertEqual(try runGitResult(GitSupport.submoduleWorkArgs("lib", keepsHistory: false), in: outer).code, 0, "restored clean control (\(ignoreMode))")
        }
    }

    /// R23D-01 Case B + R24D-01: nested unabsorbed `.git` directory (`lib/nested/.git`)
    /// must be refused for BOTH `keepsHistory: false` and `keepsHistory: true` because
    /// `git rm -f` does not absorb nested repositories. A clean top-level unabsorbed
    /// `.git` directory is refused for `keepsHistory: false` and allowed for
    /// `keepsHistory: true`, while a symlinked `.git` is refused for both.
    func testR23D01NestedEmbeddedGitDirectoryRespectsKeepsHistory() async throws {
        let base = FileManager.default.temporaryDirectory
            .appendingPathComponent("pitex-r23d01-b-\(UUID().uuidString)", isDirectory: true)
        defer { try? FileManager.default.removeItem(at: base) }
        let fm = FileManager.default

        let nestedSrc = base.appendingPathComponent("nested-src")
        let subSrc = base.appendingPathComponent("sub-src")
        let outer = base.appendingPathComponent("outer")
        try initSeededRepo(at: nestedSrc, file: "n.tex", content: "base\n")
        try initSeededRepo(at: subSrc, file: "s.tex", content: "sub\n")
        try initSeededRepo(at: outer, file: "lib", content: "committed file\n")

        XCTAssertEqual(try runGitResult(["rm", "-qf", "lib"], in: outer).code, 0)
        XCTAssertEqual(try runGitResult(["-c", "protocol.file.allow=always", "submodule", "-q", "add", subSrc.path, "lib"], in: outer).code, 0)
        let libDir = outer.appendingPathComponent("lib")
        XCTAssertEqual(try runGitResult(["-c", "protocol.file.allow=always", "submodule", "-q", "add", nestedSrc.path, "nested"], in: libDir).code, 0)
        XCTAssertEqual(try runGitResult(["-c", "user.name=Pitex Test", "-c", "user.email=test@example.invalid", "commit", "-q", "-m", "add nested"], in: libDir).code, 0)

        // Un-absorb `lib/nested/.git` from a gitfile into an embedded `.git` directory.
        let nestedDir = libDir.appendingPathComponent("nested")
        let nestedDotGit = nestedDir.appendingPathComponent(".git")
        let gitfile = try String(contentsOf: nestedDotGit, encoding: .utf8).trimmingCharacters(in: .whitespacesAndNewlines)
        XCTAssertTrue(gitfile.hasPrefix("gitdir: "))
        let relGitDir = String(gitfile.dropFirst("gitdir: ".count))
        let realGitDir = nestedDir.appendingPathComponent(relGitDir).standardizedFileURL
        try fm.removeItem(at: nestedDotGit)
        try fm.copyItem(at: realGitDir, to: nestedDotGit)
        try fm.removeItem(at: realGitDir)
        _ = try runGitResult(["config", "--file", nestedDotGit.appendingPathComponent("config").path, "--unset", "core.worktree"], in: outer)

        // Make an unpushed local commit inside `lib/nested` and record it in `lib` so both repos are clean.
        try Data("unpushed local commit\n".utf8).write(to: nestedDir.appendingPathComponent("precious.tex"))
        XCTAssertEqual(try runGitResult(["add", "precious.tex"], in: nestedDir).code, 0)
        XCTAssertEqual(try runGitResult(["-c", "user.name=Pitex Test", "-c", "user.email=test@example.invalid", "commit", "-q", "-m", "unpushed"], in: nestedDir).code, 0)
        XCTAssertEqual(try runGitResult(["add", "nested"], in: libDir).code, 0)
        XCTAssertEqual(try runGitResult(["-c", "user.name=Pitex Test", "-c", "user.email=test@example.invalid", "commit", "-q", "-m", "bump nested"], in: libDir).code, 0)

        // Outer `lib/.git` is a regular gitfile, while `lib/nested/.git` is a nested embedded directory:
        // R24D-01 refuses nested `.git` directories for BOTH keepsHistory modes.
        XCTAssertNotEqual(try runGitResult(GitSupport.submoduleWorkArgs("lib", keepsHistory: false), in: outer).code, 0)
        XCTAssertNotEqual(try runGitResult(GitSupport.submoduleWorkArgs("lib", keepsHistory: true), in: outer).code, 0)

        // Full discardPreflight on staged typeChanged `lib` refuses and keeps `lib/nested/.git` intact.
        let typeChange = GitChange(path: "lib", originalPath: nil, kind: .typeChanged, staged: true)
        let refusal = await GitSupport.discardPreflight(typeChange, in: outer, isRemote: false) { args in
            (try? self.runGitResult(args, in: outer)) ?? GitCommandResult(code: -1, stdout: "", stderr: "spawn failed")
        }
        XCTAssertEqual(refusal, GitSupport.submoduleWorkRefusalMessage("lib"))
        XCTAssertTrue(fm.fileExists(atPath: nestedDotGit.path))

        // Dirty file in `lib/nested` also refuses when `keepsHistory: true`.
        try Data("unsaved\n".utf8).write(to: nestedDir.appendingPathComponent("draft.tex"))
        XCTAssertNotEqual(try runGitResult(GitSupport.submoduleWorkArgs("lib", keepsHistory: true), in: outer).code, 0)

        // Clean top-level unabsorbed `.git` directory is refused for keepsHistory=false
        // and allowed for keepsHistory=true (including with trailing slash).
        let topUnabsorbed = outer.appendingPathComponent("top_lib")
        try initSeededRepo(at: topUnabsorbed, file: "t.tex", content: "top\n")
        XCTAssertNotEqual(try runGitResult(GitSupport.submoduleWorkArgs("top_lib", keepsHistory: false), in: outer).code, 0)
        XCTAssertEqual(try runGitResult(GitSupport.submoduleWorkArgs("top_lib", keepsHistory: true), in: outer).code, 0)
        XCTAssertEqual(try runGitResult(GitSupport.submoduleWorkArgs("top_lib/", keepsHistory: true), in: outer).code, 0)

        // Top-level symlinked `.git` directory is refused for both keepsHistory modes.
        let topDotGit = topUnabsorbed.appendingPathComponent(".git")
        let movedTopGitDir = base.appendingPathComponent("moved-top-gitdir")
        try fm.moveItem(at: topDotGit, to: movedTopGitDir)
        try fm.createSymbolicLink(atPath: topDotGit.path, withDestinationPath: movedTopGitDir.path)
        XCTAssertNotEqual(try runGitResult(GitSupport.submoduleWorkArgs("top_lib", keepsHistory: false), in: outer).code, 0)
        XCTAssertNotEqual(try runGitResult(GitSupport.submoduleWorkArgs("top_lib", keepsHistory: true), in: outer).code, 0)
    }

    /// R23D-01 tricky path names: spaces, single/double quotes, `$`, leading `-`, leading `!`, Unicode.
    func testR23D01SubmoduleWorkArgsHandlesTrickyPathNames() throws {
        let base = FileManager.default.temporaryDirectory
            .appendingPathComponent("pitex-r23d01-names-\(UUID().uuidString)", isDirectory: true)
        defer { try? FileManager.default.removeItem(at: base) }

        let src = base.appendingPathComponent("src")
        let outer = base.appendingPathComponent("outer")
        try initSeededRepo(at: src)
        try initSeededRepo(at: outer)

        let names = [
            "sub with spaces",
            "sub'single\"double",
            "sub$HOME",
            "-sub",
            "!bang",
            "한글 서브",
        ]
        for (index, name) in names.enumerated() {
            if name.hasPrefix("-") {
                // `git submodule add` has a known upstream bug invoking `git add` on leading-dash paths;
                // `clone --separate-git-dir` produces the identical gitfile submodule layout.
                let gitDir = base.appendingPathComponent("modules-\(index)")
                let cloneResult = try runGitResult(
                    ["-c", "protocol.file.allow=always", "clone", "-q", "--separate-git-dir", gitDir.path, src.path, "./\(name)"],
                    in: outer
                )
                XCTAssertEqual(cloneResult.code, 0, "clone failed for \(name): \(cloneResult.stderr)")
            } else {
                let addResult = try runGitResult(
                    ["-c", "protocol.file.allow=always", "submodule", "-q", "add", "--name", "tricky\(index)", "--", src.path, name],
                    in: outer
                )
                XCTAssertEqual(addResult.code, 0, "submodule add failed for \(name): \(addResult.stderr)")
            }
            XCTAssertEqual(try runGitResult(GitSupport.submoduleWorkArgs(name, keepsHistory: false), in: outer).code, 0, "clean gitfile \(name)")
            XCTAssertEqual(try runGitResult(GitSupport.submoduleWorkArgs(name, keepsHistory: true), in: outer).code, 0, "clean keepsHistory=true \(name)")

            let draft = outer.appendingPathComponent(name).appendingPathComponent("dirty.tex")
            try Data("dirty\n".utf8).write(to: draft)
            XCTAssertNotEqual(try runGitResult(GitSupport.submoduleWorkArgs(name, keepsHistory: false), in: outer).code, 0, "dirty \(name) keepsHistory=false")
            XCTAssertNotEqual(try runGitResult(GitSupport.submoduleWorkArgs(name, keepsHistory: true), in: outer).code, 0, "dirty \(name) keepsHistory=true")
            try FileManager.default.removeItem(at: draft)
        }
    }

    /// R23D-01 symlink safety & non-git directory boundaries: symlinks inside a submodule
    /// pointing outside to a dirty git repo must not be traversed; symlinked `.git` must be
    /// refused when `keepsHistory: false`; empty vs non-empty non-git dirs preserve existing behavior.
    func testR23D01SubmoduleWorkArgsSymlinkAndDirectorySafety() throws {
        let base = FileManager.default.temporaryDirectory
            .appendingPathComponent("pitex-r23d01-sym-\(UUID().uuidString)", isDirectory: true)
        defer { try? FileManager.default.removeItem(at: base) }
        let fm = FileManager.default

        let outsideDirty = base.appendingPathComponent("outside-dirty")
        try initSeededRepo(at: outsideDirty, file: "o.tex", content: "outside\n")
        try Data("untracked\n".utf8).write(to: outsideDirty.appendingPathComponent("dirty.tex"))

        let subSrc = base.appendingPathComponent("sub-src")
        try initSeededRepo(at: subSrc)
        try fm.createSymbolicLink(
            atPath: subSrc.appendingPathComponent("ext_link").path,
            withDestinationPath: outsideDirty.path
        )
        XCTAssertEqual(try runGitResult(["add", "ext_link"], in: subSrc).code, 0)
        XCTAssertEqual(try runGitResult(["commit", "-q", "-m", "add symlink to outside dirty repo"], in: subSrc).code, 0)

        let outer = base.appendingPathComponent("outer")
        try initSeededRepo(at: outer)
        XCTAssertEqual(try runGitResult(["-c", "protocol.file.allow=always", "submodule", "-q", "add", subSrc.path, "lib"], in: outer).code, 0)

        // Clean submodule containing a tracked symlink to a dirty external repo must NOT follow the symlink.
        XCTAssertEqual(try runGitResult(GitSupport.submoduleWorkArgs("lib", keepsHistory: false), in: outer).code, 0)
        XCTAssertEqual(try runGitResult(GitSupport.submoduleWorkArgs("lib", keepsHistory: true), in: outer).code, 0)

        // Top-level symlink pointing to a dirty repo exits 0 (not followed).
        try fm.createSymbolicLink(
            atPath: outer.appendingPathComponent("top_link").path,
            withDestinationPath: outsideDirty.path
        )
        XCTAssertEqual(try runGitResult(GitSupport.submoduleWorkArgs("top_link", keepsHistory: false), in: outer).code, 0)

        // Empty non-git directory exits 0; non-empty non-git directory exits non-zero.
        let emptyDir = outer.appendingPathComponent("empty_dir")
        try fm.createDirectory(at: emptyDir, withIntermediateDirectories: true)
        XCTAssertEqual(try runGitResult(GitSupport.submoduleWorkArgs("empty_dir", keepsHistory: false), in: outer).code, 0)
        try Data("note\n".utf8).write(to: emptyDir.appendingPathComponent("note.tex"))
        XCTAssertNotEqual(try runGitResult(GitSupport.submoduleWorkArgs("empty_dir", keepsHistory: false), in: outer).code, 0)

        // Symlinked `.git` pointing to a regular gitfile must be refused for both keepsHistory modes.
        let realGitFile = outer.appendingPathComponent("lib/.git")
        let movedGitFile = base.appendingPathComponent("moved-gitfile")
        try fm.moveItem(at: realGitFile, to: movedGitFile)
        try fm.createSymbolicLink(atPath: realGitFile.path, withDestinationPath: movedGitFile.path)
        XCTAssertNotEqual(try runGitResult(GitSupport.submoduleWorkArgs("lib", keepsHistory: false), in: outer).code, 0)
        XCTAssertNotEqual(try runGitResult(GitSupport.submoduleWorkArgs("lib", keepsHistory: true), in: outer).code, 0)
        // Restore gitfile.
        try fm.removeItem(at: realGitFile)
        try fm.moveItem(at: movedGitFile, to: realGitFile)
        XCTAssertEqual(try runGitResult(GitSupport.submoduleWorkArgs("lib", keepsHistory: false), in: outer).code, 0)

        // Broken nested `.git` symlink must fail closed for both keepsHistory modes.
        let brokenSub = outer.appendingPathComponent("lib/broken_sub")
        try fm.createDirectory(at: brokenSub, withIntermediateDirectories: true)
        try fm.createSymbolicLink(
            atPath: brokenSub.appendingPathComponent(".git").path,
            withDestinationPath: base.appendingPathComponent("does-not-exist").path
        )
        XCTAssertNotEqual(try runGitResult(GitSupport.submoduleWorkArgs("lib", keepsHistory: false), in: outer).code, 0)
        XCTAssertNotEqual(try runGitResult(GitSupport.submoduleWorkArgs("lib", keepsHistory: true), in: outer).code, 0)
        try fm.removeItem(at: brokenSub)

        // Unreadable subdirectory inside submodule fails closed (non-root).
        if geteuid() != 0 {
            let locked = outer.appendingPathComponent("lib/locked")
            try fm.createDirectory(at: locked, withIntermediateDirectories: true)
            try fm.setAttributes([.posixPermissions: 0o000], ofItemAtPath: locked.path)
            defer { try? fm.setAttributes([.posixPermissions: 0o755], ofItemAtPath: locked.path) }
            XCTAssertNotEqual(try runGitResult(GitSupport.submoduleWorkArgs("lib", keepsHistory: false), in: outer).code, 0)
            XCTAssertNotEqual(try runGitResult(GitSupport.submoduleWorkArgs("lib", keepsHistory: true), in: outer).code, 0)
        }
    }

    /// R24D-01: Staged Added submodule discard must refuse when the submodule contains
    /// an ignored nested git repository (with unpushed commits) OR an ignored file (`.env`).
    func testR24D01StagedAddedSubmoduleRefusesIgnoredNestedRepoAndIgnoredEnv() async throws {
        let base = FileManager.default.temporaryDirectory
            .appendingPathComponent("pitex-r24d01-ignored-\(UUID().uuidString)", isDirectory: true)
        defer { try? FileManager.default.removeItem(at: base) }
        let fm = FileManager.default

        let subSrc = base.appendingPathComponent("sub-src")
        let outer = base.appendingPathComponent("outer")
        try initSeededRepo(at: subSrc, file: ".gitignore", content: "notes_repo/\n.env\n")
        try initSeededRepo(at: outer, file: "README.md", content: "main\n")
        XCTAssertEqual(try runGitResult(["-c", "protocol.file.allow=always", "submodule", "-q", "add", subSrc.path, "lib"], in: outer).code, 0)

        let statusRes = try runGitResult(["status", "--porcelain=v1", "-z"], in: outer)
        XCTAssertEqual(statusRes.code, 0)
        let parsed = GitSupport.parseStatus(statusRes.stdout, root: outer.path)
        let libChange = try XCTUnwrap(parsed.staged.first(where: { $0.path == "lib" }))
        XCTAssertEqual(libChange.kind, .added)

        // Ignored `.env` file alone (no nested repo) must be refused.
        let envFile = outer.appendingPathComponent("lib/.env")
        try Data("SECRET_TOKEN=keepme\n".utf8).write(to: envFile)
        XCTAssertNotEqual(try runGitResult(GitSupport.submoduleWorkArgs("lib", keepsHistory: false), in: outer).code, 0)
        XCTAssertNotEqual(try runGitResult(GitSupport.submoduleWorkArgs("lib", keepsHistory: true), in: outer).code, 0)
        let envRefusal = await GitSupport.discardPreflight(libChange, in: outer, isRemote: false) { args in
            (try? self.runGitResult(args, in: outer)) ?? GitCommandResult(code: -1, stdout: "", stderr: "spawn failed")
        }
        XCTAssertEqual(envRefusal, GitSupport.submoduleWorkRefusalMessage("lib"))
        XCTAssertTrue(fm.fileExists(atPath: envFile.path))
        try fm.removeItem(at: envFile)

        // Ignored nested git repository with unpushed commit (without `.env`) must be refused.
        let notesRepo = outer.appendingPathComponent("lib/notes_repo")
        try initSeededRepo(at: notesRepo, file: "notes.tex", content: "UNPUSHED RESEARCH NOTES\n")
        XCTAssertNotEqual(try runGitResult(GitSupport.submoduleWorkArgs("lib", keepsHistory: false), in: outer).code, 0)
        XCTAssertNotEqual(try runGitResult(GitSupport.submoduleWorkArgs("lib", keepsHistory: true), in: outer).code, 0)
        XCTAssertNotEqual(try runGitResult(GitSupport.submoduleWorkArgs("lib/", keepsHistory: true), in: outer).code, 0)
        let nestedRefusal = await GitSupport.discardPreflight(libChange, in: outer, isRemote: false) { args in
            (try? self.runGitResult(args, in: outer)) ?? GitCommandResult(code: -1, stdout: "", stderr: "spawn failed")
        }
        XCTAssertEqual(nestedRefusal, GitSupport.submoduleWorkRefusalMessage("lib"))
        XCTAssertTrue(fm.fileExists(atPath: notesRepo.appendingPathComponent(".git").path))
    }

    /// R24D-01: A nested regular gitfile whose resolved gitdir lies inside the submodule
    /// folder must be refused even when every repository's git status is completely clean.
    func testR24D01NestedGitfileResolvingInsideSubmoduleIsRefused() async throws {
        let base = FileManager.default.temporaryDirectory
            .appendingPathComponent("pitex-r24d01-internal-gitfile-\(UUID().uuidString)", isDirectory: true)
        defer { try? FileManager.default.removeItem(at: base) }
        let fm = FileManager.default

        let nestedSrc = base.appendingPathComponent("nested-src")
        let subSrc = base.appendingPathComponent("sub-src")
        let outer = base.appendingPathComponent("outer")
        try initSeededRepo(at: nestedSrc, file: "n.tex", content: "nested\n")
        try initSeededRepo(at: subSrc, file: "s.tex", content: "sub\n")
        try initSeededRepo(at: outer, file: "main.tex", content: "main\n")

        XCTAssertEqual(try runGitResult(["-c", "protocol.file.allow=always", "submodule", "-q", "add", subSrc.path, "lib"], in: outer).code, 0)
        let libDir = outer.appendingPathComponent("lib")
        XCTAssertEqual(try runGitResult(["-c", "protocol.file.allow=always", "submodule", "-q", "add", nestedSrc.path, "nested"], in: libDir).code, 0)
        XCTAssertEqual(try runGitResult(["-c", "user.name=Pitex Test", "-c", "user.email=test@example.invalid", "commit", "-q", "-m", "add nested"], in: libDir).code, 0)

        // Relocate `lib/nested`'s gitdir inside `lib/.internal-gitdir` and commit it in `lib`
        // so `git status` in both `lib` and `lib/nested` is completely clean.
        let nestedDir = libDir.appendingPathComponent("nested")
        let nestedDotGit = nestedDir.appendingPathComponent(".git")
        let gitfile = try String(contentsOf: nestedDotGit, encoding: .utf8).trimmingCharacters(in: .whitespacesAndNewlines)
        XCTAssertTrue(gitfile.hasPrefix("gitdir: "))
        let relGitDir = String(gitfile.dropFirst("gitdir: ".count))
        let realGitDir = nestedDir.appendingPathComponent(relGitDir).standardizedFileURL
        let internalGitDir = libDir.appendingPathComponent(".internal-gitdir")
        try fm.copyItem(at: realGitDir, to: internalGitDir)
        try fm.removeItem(at: realGitDir)
        _ = try runGitResult(["config", "--file", internalGitDir.appendingPathComponent("config").path, "--unset", "core.worktree"], in: outer)
        try Data("gitdir: ../.internal-gitdir\n".utf8).write(to: nestedDotGit)
        XCTAssertEqual(try runGitResult(["add", ".internal-gitdir"], in: libDir).code, 0)
        XCTAssertEqual(try runGitResult(["-c", "user.name=Pitex Test", "-c", "user.email=test@example.invalid", "commit", "-q", "-m", "track internal gitdir"], in: libDir).code, 0)
        XCTAssertEqual(try runGitResult(["add", "lib"], in: outer).code, 0)

        // Confirm both repos report clean status even with `--ignored=matching`.
        let libStatus = try runGitResult(["status", "--porcelain", "--untracked-files=all", "--ignored=matching", "--ignore-submodules=none"], in: libDir)
        let nestedStatus = try runGitResult(["status", "--porcelain", "--untracked-files=all", "--ignored=matching", "--ignore-submodules=none"], in: nestedDir)
        XCTAssertEqual(libStatus.stdout, "")
        XCTAssertEqual(nestedStatus.stdout, "")

        XCTAssertNotEqual(try runGitResult(GitSupport.submoduleWorkArgs("lib", keepsHistory: false), in: outer).code, 0)
        XCTAssertNotEqual(try runGitResult(GitSupport.submoduleWorkArgs("lib", keepsHistory: true), in: outer).code, 0)

        let statusRes = try runGitResult(["status", "--porcelain=v1", "-z"], in: outer)
        let parsed = GitSupport.parseStatus(statusRes.stdout, root: outer.path)
        let libChange = try XCTUnwrap(parsed.staged.first(where: { $0.path == "lib" }))
        let refusal = await GitSupport.discardPreflight(libChange, in: outer, isRemote: false) { args in
            (try? self.runGitResult(args, in: outer)) ?? GitCommandResult(code: -1, stdout: "", stderr: "spawn failed")
        }
        XCTAssertEqual(refusal, GitSupport.submoduleWorkRefusalMessage("lib"))
    }

    /// R24D-01: Top-level symlinked `.git` (pointing to either a gitfile or a `.git` directory)
    /// must be refused for both `keepsHistory: false` and `keepsHistory: true`, and by `discardPreflight`.
    func testR24D01TopLevelSymlinkedDotGitRefusedForBothModes() async throws {
        let base = FileManager.default.temporaryDirectory
            .appendingPathComponent("pitex-r24d01-symlink-dotgit-\(UUID().uuidString)", isDirectory: true)
        defer { try? FileManager.default.removeItem(at: base) }
        let fm = FileManager.default

        let subSrc = base.appendingPathComponent("sub-src")
        let outer = base.appendingPathComponent("outer")
        try initSeededRepo(at: subSrc, file: "s.tex", content: "sub\n")
        try initSeededRepo(at: outer, file: "main.tex", content: "main\n")
        XCTAssertEqual(try runGitResult(["-c", "protocol.file.allow=always", "submodule", "-q", "add", subSrc.path, "lib"], in: outer).code, 0)

        let statusRes = try runGitResult(["status", "--porcelain=v1", "-z"], in: outer)
        let parsed = GitSupport.parseStatus(statusRes.stdout, root: outer.path)
        let libChange = try XCTUnwrap(parsed.staged.first(where: { $0.path == "lib" }))

        let dotGit = outer.appendingPathComponent("lib/.git")
        let movedGitFile = base.appendingPathComponent("moved-gitfile")
        try fm.moveItem(at: dotGit, to: movedGitFile)
        try fm.createSymbolicLink(atPath: dotGit.path, withDestinationPath: movedGitFile.path)

        XCTAssertNotEqual(try runGitResult(GitSupport.submoduleWorkArgs("lib", keepsHistory: false), in: outer).code, 0)
        XCTAssertNotEqual(try runGitResult(GitSupport.submoduleWorkArgs("lib", keepsHistory: true), in: outer).code, 0)
        let fileSymRefusal = await GitSupport.discardPreflight(libChange, in: outer, isRemote: false) { args in
            (try? self.runGitResult(args, in: outer)) ?? GitCommandResult(code: -1, stdout: "", stderr: "spawn failed")
        }
        XCTAssertEqual(fileSymRefusal, GitSupport.submoduleWorkRefusalMessage("lib"))

        // Symlink pointing directly to the absorbed `.git` directory must also be refused for both modes.
        try fm.removeItem(at: dotGit)
        let absorbedDir = outer.appendingPathComponent(".git/modules/lib")
        try fm.createSymbolicLink(atPath: dotGit.path, withDestinationPath: absorbedDir.path)

        XCTAssertNotEqual(try runGitResult(GitSupport.submoduleWorkArgs("lib", keepsHistory: false), in: outer).code, 0)
        XCTAssertNotEqual(try runGitResult(GitSupport.submoduleWorkArgs("lib", keepsHistory: true), in: outer).code, 0)
        let dirSymRefusal = await GitSupport.discardPreflight(libChange, in: outer, isRemote: false) { args in
            (try? self.runGitResult(args, in: outer)) ?? GitCommandResult(code: -1, stdout: "", stderr: "spawn failed")
        }
        XCTAssertEqual(dirSymRefusal, GitSupport.submoduleWorkRefusalMessage("lib"))
    }

    /// R24D-01 clean control: A clean registered submodule with `.gitignore` rules present
    /// (but no ignored files on disk) and clean absorbed nested submodules remains discardable.
    func testR24D01CleanRegisteredSubmoduleWithGitignoreAndAbsorbedNestedAllowed() async throws {
        let base = FileManager.default.temporaryDirectory
            .appendingPathComponent("pitex-r24d01-clean-\(UUID().uuidString)", isDirectory: true)
        defer { try? FileManager.default.removeItem(at: base) }

        let nestedSrc = base.appendingPathComponent("nested-src")
        let subSrc = base.appendingPathComponent("sub-src")
        let outer = base.appendingPathComponent("outer")
        try initSeededRepo(at: nestedSrc, file: ".gitignore", content: "*.tmp\n.env\n")
        try initSeededRepo(at: subSrc, file: ".gitignore", content: "notes_repo/\n.env\n")
        XCTAssertEqual(try runGitResult(["-c", "protocol.file.allow=always", "submodule", "-q", "add", nestedSrc.path, "nested"], in: subSrc).code, 0)
        XCTAssertEqual(try runGitResult(["-c", "user.name=Pitex Test", "-c", "user.email=test@example.invalid", "commit", "-q", "-m", "add nested"], in: subSrc).code, 0)

        try initSeededRepo(at: outer, file: "main.tex", content: "main\n")
        XCTAssertEqual(try runGitResult(["-c", "protocol.file.allow=always", "submodule", "-q", "add", subSrc.path, "lib"], in: outer).code, 0)
        XCTAssertEqual(try runGitResult(["-c", "protocol.file.allow=always", "submodule", "-q", "update", "--init", "--recursive"], in: outer).code, 0)

        XCTAssertEqual(try runGitResult(GitSupport.submoduleWorkArgs("lib", keepsHistory: false), in: outer).code, 0)
        XCTAssertEqual(try runGitResult(GitSupport.submoduleWorkArgs("lib", keepsHistory: true), in: outer).code, 0)
        XCTAssertEqual(try runGitResult(GitSupport.submoduleWorkArgs("lib/", keepsHistory: true), in: outer).code, 0)

        let statusRes = try runGitResult(["status", "--porcelain=v1", "-z"], in: outer)
        let parsed = GitSupport.parseStatus(statusRes.stdout, root: outer.path)
        let libChange = try XCTUnwrap(parsed.staged.first(where: { $0.path == "lib" }))
        XCTAssertEqual(libChange.kind, .added)

        let refusal = await GitSupport.discardPreflight(libChange, in: outer, isRemote: false) { args in
            (try? self.runGitResult(args, in: outer)) ?? GitCommandResult(code: -1, stdout: "", stderr: "spawn failed")
        }
        XCTAssertNil(refusal)
    }

    /// R26D-02: Discard must refuse when a non-submodule tracked file is replaced on disk
    /// by a non-empty directory or nested Git repository (both local and remote runners),
    /// and `rowSnapshot` must detect mutations inside directories after confirmation opens,
    /// while preserving submodule `TypeChanged`, file-to-symlink `TypeChanged`, and empty-dir controls.
    func testR26D02DiscardRefusesNonEmptyDirAndNestedRepoAndSnapshotsDirectoryContents() async throws {
        let base = FileManager.default.temporaryDirectory
            .appendingPathComponent("pitex-r26d02-\(UUID().uuidString)", isDirectory: true)
        defer { try? FileManager.default.removeItem(at: base) }
        let fm = FileManager.default

        for isRemote in [false, true] {
            let caseDir = base.appendingPathComponent(isRemote ? "remote" : "local", isDirectory: true)
            try initSeededRepo(at: caseDir, file: "main.tex", content: "original\n")
            try Data("dash orig\n".utf8).write(to: caseDir.appendingPathComponent("-dash.tex"))
            XCTAssertEqual(try runGitResult(["add", "--", ":(literal)-dash.tex"], in: caseDir).code, 0)
            XCTAssertEqual(try runGitResult(["-c", "user.name=Pitex Test", "-c", "user.email=test@example.invalid", "commit", "-q", "-m", "add dash"], in: caseDir).code, 0)

            let run: ([String]) async -> GitCommandResult = { args in
                (try? self.runGitResult(args, in: caseDir)) ?? GitCommandResult(code: -1, stdout: "", stderr: "spawn failed")
            }

            // 1. Tracked file replaced by a nested Git repo (` T main.tex`) -> REFUSED & preserved.
            let mainURL = caseDir.appendingPathComponent("main.tex")
            try fm.removeItem(at: mainURL)
            try initSeededRepo(at: mainURL, file: "paper.tex", content: "PRECIOUS NESTED COMMITTED\n")
            try Data("DIRTY WORK\n".utf8).write(to: mainURL.appendingPathComponent("dirty.tex"))

            let parsed = GitSupport.parseStatus(try runGitResult(GitSupport.statusArgs, in: caseDir).stdout, root: caseDir.path)
            let change = try XCTUnwrap(parsed.unstaged.first { $0.path == "main.tex" })
            XCTAssertEqual(change.kind, .typeChanged)

            // rowSnapshot must detect post-prompt file writes and edits inside `main.tex/`.
            let snap1 = await GitSupport.rowSnapshot(change, in: caseDir, isRemote: isRemote, run: run)
            guard case let .ok(s1) = snap1 else { return XCTFail("snap1 failed (isRemote=\(isRemote)): \(snap1)") }
            try Data("WRITTEN AFTER PROMPT\n".utf8).write(to: mainURL.appendingPathComponent("after_prompt.tex"))
            let snap2 = await GitSupport.rowSnapshot(change, in: caseDir, isRemote: isRemote, run: run)
            guard case let .ok(s2) = snap2 else { return XCTFail("snap2 failed (isRemote=\(isRemote)): \(snap2)") }
            XCTAssertNotEqual(s1, s2, "rowSnapshot(isRemote=\(isRemote)) must detect new file inside directory")

            try Data("MODIFIED AFTER PROMPT\n".utf8).write(to: mainURL.appendingPathComponent("after_prompt.tex"))
            let snap3 = await GitSupport.rowSnapshot(change, in: caseDir, isRemote: isRemote, run: run)
            guard case let .ok(s3) = snap3 else { return XCTFail("snap3 failed (isRemote=\(isRemote)): \(snap3)") }
            XCTAssertNotEqual(s2, s3, "rowSnapshot(isRemote=\(isRemote)) must detect edited file inside directory")

            // Broken symlink inside nested repo must not break rowSnapshot and must change hash.
            try fm.createSymbolicLink(
                atPath: mainURL.appendingPathComponent("broken_link").path,
                withDestinationPath: "/nonexistent/r26d02-target"
            )
            let snap4 = await GitSupport.rowSnapshot(change, in: caseDir, isRemote: isRemote, run: run)
            guard case let .ok(s4) = snap4 else { return XCTFail("snap4 failed (isRemote=\(isRemote)): \(snap4)") }
            XCTAssertNotEqual(s3, s4, "rowSnapshot(isRemote=\(isRemote)) must detect symlink added inside directory")

            let refusal = await GitSupport.discardPreflight(change, in: caseDir, isRemote: isRemote, run: run)
            XCTAssertEqual(refusal, GitSupport.nonEmptyDirectoryRefusalMessage("main.tex"), "isRemote=\(isRemote)")
            XCTAssertTrue(fm.fileExists(atPath: mainURL.appendingPathComponent(".git").path))
            XCTAssertTrue(fm.fileExists(atPath: mainURL.appendingPathComponent("paper.tex").path))

            // 2. Leading-dash tracked file replaced by nested Git repo -> REFUSED.
            let dashURL = caseDir.appendingPathComponent("-dash.tex")
            try fm.removeItem(at: dashURL)
            try initSeededRepo(at: dashURL, file: "d.tex", content: "DASH PRECIOUS\n")
            let dashParsed = GitSupport.parseStatus(try runGitResult(GitSupport.statusArgs, in: caseDir).stdout, root: caseDir.path)
            let dashChange = try XCTUnwrap(dashParsed.unstaged.first { $0.path == "-dash.tex" })
            XCTAssertEqual(dashChange.kind, .typeChanged)
            let dashRefusal = await GitSupport.discardPreflight(dashChange, in: caseDir, isRemote: isRemote, run: run)
            XCTAssertEqual(dashRefusal, GitSupport.nonEmptyDirectoryRefusalMessage("-dash.tex"), "isRemote=\(isRemote)")
            try fm.removeItem(at: dashURL)
            XCTAssertEqual(try runGitResult(["checkout", "--", ":(literal)-dash.tex"], in: caseDir).code, 0)

            // 3. Staged modified file replaced on disk by unborn nested Git repo (`MD main.tex`) -> REFUSED.
            try fm.removeItem(at: mainURL)
            XCTAssertEqual(try runGitResult(["checkout", "--", ":(literal)main.tex"], in: caseDir).code, 0)
            try Data("staged edit\n".utf8).write(to: mainURL)
            XCTAssertEqual(try runGitResult(["add", "main.tex"], in: caseDir).code, 0)
            try fm.removeItem(at: mainURL)
            XCTAssertEqual(try runGitResult(["init", "-q", "main.tex"], in: caseDir).code, 0)
            let stagedMod = GitChange(path: "main.tex", originalPath: nil, kind: .modified, staged: true)
            let stagedModRefusal = await GitSupport.discardPreflight(stagedMod, in: caseDir, isRemote: isRemote, run: run)
            XCTAssertEqual(stagedModRefusal, GitSupport.nonEmptyDirectoryRefusalMessage("main.tex"), "isRemote=\(isRemote)")
            XCTAssertTrue(fm.fileExists(atPath: mainURL.appendingPathComponent(".git").path))

            // 4. Control: empty directory replacing tracked file is NOT refused by nonEmptyDirectoryRefusal.
            try fm.removeItem(at: mainURL)
            XCTAssertEqual(try runGitResult(["checkout", "HEAD", "--", ":(literal)main.tex"], in: caseDir).code, 0)
            try fm.removeItem(at: mainURL)
            try fm.createDirectory(at: mainURL, withIntermediateDirectories: true)
            let indexOut = try runGitResult(GitSupport.snapshotIndexArgs(change), in: caseDir).stdout
            let emptyDirRefusal = await GitSupport.nonEmptyDirectoryRefusal(
                change, indexOutput: indexOut, in: caseDir, isRemote: isRemote, run: run
            )
            XCTAssertNil(emptyDirRefusal, "empty directory must not be refused (isRemote=\(isRemote))")

            // Non-empty directory holding only an empty subdirectory IS refused.
            try fm.createDirectory(at: mainURL.appendingPathComponent("sub"), withIntermediateDirectories: true)
            let emptySubdirRefusal = await GitSupport.nonEmptyDirectoryRefusal(
                change, indexOutput: indexOut, in: caseDir, isRemote: isRemote, run: run
            )
            XCTAssertEqual(emptySubdirRefusal, GitSupport.nonEmptyDirectoryRefusalMessage("main.tex"), "isRemote=\(isRemote)")

            // 5. Control: normal file-to-symlink TypeChanged (pointing to a non-empty dir) IS allowed.
            let targetDir = base.appendingPathComponent("target-\(isRemote)", isDirectory: true)
            try fm.createDirectory(at: targetDir, withIntermediateDirectories: true)
            try Data("external\n".utf8).write(to: targetDir.appendingPathComponent("ext.tex"))
            try fm.removeItem(at: mainURL)
            try fm.createSymbolicLink(atPath: mainURL.path, withDestinationPath: targetDir.path)
            let symParsed = GitSupport.parseStatus(try runGitResult(GitSupport.statusArgs, in: caseDir).stdout, root: caseDir.path)
            let symChange = try XCTUnwrap(symParsed.unstaged.first { $0.path == "main.tex" })
            XCTAssertEqual(symChange.kind, .typeChanged)
            let symRefusal = await GitSupport.discardPreflight(symChange, in: caseDir, isRemote: isRemote, run: run)
            XCTAssertNil(symRefusal, "file-to-symlink TypeChanged must remain allowed (isRemote=\(isRemote))")
            for step in GitSupport.discardSteps(symChange) {
                XCTAssertEqual(try runGitResult(step, in: caseDir).code, 0)
            }
            XCTAssertEqual(try String(contentsOf: mainURL, encoding: .utf8), "original\n")
            XCTAssertTrue(fm.fileExists(atPath: targetDir.appendingPathComponent("ext.tex").path))

            // 6. Control: clean registered submodule TypeChanged (mode 160000) remains allowed.
            let subSrc = base.appendingPathComponent("sub-src-\(isRemote)", isDirectory: true)
            try initSeededRepo(at: subSrc, file: "s.tex", content: "sub\n")
            try Data("file lib\n".utf8).write(to: caseDir.appendingPathComponent("lib"))
            XCTAssertEqual(try runGitResult(["add", "lib"], in: caseDir).code, 0)
            XCTAssertEqual(try runGitResult(["-c", "user.name=Pitex Test", "-c", "user.email=test@example.invalid", "commit", "-q", "-m", "add lib file"], in: caseDir).code, 0)
            XCTAssertEqual(try runGitResult(["rm", "-q", "lib"], in: caseDir).code, 0)
            XCTAssertEqual(try runGitResult(["-c", "protocol.file.allow=always", "submodule", "-q", "add", subSrc.path, "lib"], in: caseDir).code, 0)
            let subTypeChange = GitChange(path: "lib", originalPath: nil, kind: .typeChanged, staged: true)
            let subTypeRefusal = await GitSupport.discardPreflight(subTypeChange, in: caseDir, isRemote: isRemote, run: run)
            XCTAssertNil(subTypeRefusal, "clean registered submodule TypeChanged must remain allowed (isRemote=\(isRemote))")
        }
    }
}
