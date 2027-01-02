import Foundation

/// What Accept Ours/Theirs may do with a conflicted row (R20D-02).
public enum GitConflictPlan: Equatable, Sendable {
    /// Run these steps; `copy` holds the text they replace, when the user had changed it.
    case run([[String]], copy: URL?)
    /// The file is not as Git left it: ask first, and answer with this snapshot.
    case ask(snapshot: String)
    case refused(String)
}

extension GitSupport {
    /// Checks the row and the file before Accept Ours/Theirs. A file that is
    /// exactly what the merge wrote is replaced at once. Any other one is
    /// asked about, and replaced only when `answering` (the snapshot of that
    /// question) still describes it and `keepCopy` stored its bytes.
    public static func conflictPlan(
        _ change: GitChange,
        ours: Bool,
        in root: URL,
        isRemote: Bool,
        answering asked: String? = nil,
        keepCopy: (Data) throws -> URL,
        run: (_ arguments: [String]) async -> GitCommandResult
    ) async -> GitConflictPlan {
        let changed = "'\(change.path)' changed since the list was shown. Refresh and try again."
        let probe = await run(rowProbeArgs(change))
        guard probe.code == 0 else { return .refused(probe.errorText) }
        if let refusal = rowRefusal(change, probe: probe.stdout, rewritesWorktree: true) { return .refused(refusal) }
        let unmerged = await run(unmergedArgs(change.path))
        guard unmerged.code == 0 else { return .refused(unmerged.errorText) }
        guard let steps = resolveConflictSteps(change.path, ours: ours, unmergedOutput: unmerged.stdout) else {
            return .refused(changed)
        }
        // These steps change the index only.
        if recordsSubmodule(steps) || steps == [unstageNoHeadArgs(change.path)] { return .run(steps, copy: nil) }
        if let refusal = await nonDirectoryAncestorRefusal(change, in: root, isRemote: isRemote, run: run) {
            return .refused(refusal)
        }
        let state = await run(untouchedConflictArgs(change.path)).stdout
        // Checkout would delete the folder with all the work in it. `git rm` refuses a folder in the place of a file.
        if state == "folder\n", steps.first?.first == "checkout" {
            return .refused("'\(change.path)' is a folder that is not empty, and the version to accept is a file. Move the folder away first; nothing was changed.")
        }
        if asked == nil, !state.isEmpty { return .run(steps, copy: nil) }
        // Read before the snapshot is compared, so the copy is of the text that was asked about.
        let text = asked == nil ? nil : await run(fileBytesArgs(change.path))
        let snapshot: String
        switch await rowSnapshot(change, in: root, isRemote: isRemote, run: run) {
        case let .ok(current): snapshot = current
        case let .failed(error): return .refused(error)
        }
        guard let asked, let text else { return .ask(snapshot: snapshot) }
        guard snapshot.utf8.elementsEqual(asked.utf8) else { return .refused(changed) }
        guard text.code == 0, let bytes = dumpedBytes(text.stdout) else {
            return .refused("'\(change.path)' could not be copied; nothing was changed. \(text.errorText)")
        }
        do {
            return .run(steps, copy: try keepCopy(bytes))
        } catch {
            return .refused("'\(change.path)' could not be copied; nothing was changed. \(error.localizedDescription)")
        }
    }

    /// Prints `untouched` when the worktree file or symlink is what Git wrote
    /// for this conflict, `folder` when a folder with something in it is there,
    /// and nothing when it is not or that cannot be decided. The
    /// merge is repeated from the three index stages, in each conflict style,
    /// so Git itself applies attributes, line endings and filters. That runs
    /// in a private folder with its own HEAD, index and object store: the
    /// repository is only read. Only the names after the conflict markers
    /// may differ. A custom merge driver never runs again, so its result is
    /// asked about, like a resolution rerere filled in.
    /// shortcut: so is a rename conflict whose old or new name has a space;
    /// compare the names in the marker lines if users report it.
    static func untouchedConflictArgs(_ path: String) -> [String] {
        let alias = #"""
            alias.pitex-untouched=!f() { shift; p=$1; \#
            [ -d "./$p" ] && [ ! -L "./$p" ] && [ -n "$(ls -A "./$p" 2>&1)" ] && { echo folder; return; }; \#
            if [ -L "./$p" ]; then \#
            t=$(mktemp -d "${TMPDIR:-/tmp}/pitex-conflict.XXXXXX") || return 1; trap 'rm -rf -- "$t"' 0; trap 'exit 1' 1 2 15; \#
            readlink -n -- "./$p" >"$t/link" || return 1; \#
            tab=$(printf '\t'); git -c core.quotePath=true ls-files -s -- ":(literal)$p" >"$t/s" || return 1; \#
            while IFS= read -r line; do case "$line" in "120000 "*" "[123]"$tab"*) \#
            oid=${line#120000 }; oid=${oid%% *}; \#
            git cat-file blob "$oid" >"$t/blob" 2>/dev/null && cmp -s -- "$t/blob" "$t/link" && { echo untouched; return; }; ;; \#
            esac; done <"$t/s"; return 0; fi; \#
            [ -f "./$p" ] && [ ! -L "./$p" ] || { echo untouched; return; }; \#
            t=$(mktemp -d "${TMPDIR:-/tmp}/pitex-conflict.XXXXXX") || return 1; trap 'rm -rf -- "$t"' 0; trap 'exit 1' 1 2 15; \#
            top=$PWD; tab=$(printf '\t'); \#
            c=$(git rev-parse --git-common-dir) && c=$(cd -- "$c" && pwd -P) || return 1; \#
            o=$(git rev-parse --git-path objects) && o=$(cd -- "$o" && pwd -P) || return 1; \#
            git ls-files -s -- ':(glob)**/.gitattributes' | sed -n "/^[0-9]* [0-9a-f]* 0$tab/p" >"$t/a"; \#
            git ls-files -s -- ":(literal)$p" >"$t/s"; \#
            mkdir -p "$t/w" "$t/g" "$t/o/info" && cd -- "$t/w" || return 1; \#
            printf '%s\n' "$o" >"$t/o/info/alternates"; printf '%s\n' "$c" >"$t/g/commondir"; echo ref: refs/heads/pitex >"$t/g/HEAD"; \#
            unset GIT_INDEX_FILE GIT_PREFIX GIT_COMMON_DIR GIT_ALTERNATE_OBJECT_DIRECTORIES GIT_NAMESPACE; \#
            export GIT_DIR="$t/g" GIT_WORK_TREE="$t/w" GIT_OBJECT_DIRECTORY="$t/o"; \#
            g() { git -c core.hooksPath=/dev/null -c core.fsmonitor=false -c core.splitIndex=false -c submodule.recurse=false \#
            -c gc.auto=0 -c maintenance.auto=false -c rerere.enabled=false -c merge.default=text \#
            -c user.name=pitex -c user.email=pitex@localhost "$@"; }; \#
            for n in 1 2 3; do \#
            { cat "$t/a"; sed -n "s/^\([0-9]* [0-9a-f]*\) $n$tab/\1 0$tab/p" "$t/s"; } | GIT_INDEX_FILE="$t/i$n" g update-index --add --index-info || return 1; \#
            r=$(GIT_INDEX_FILE="$t/i$n" g write-tree) || return 1; \#
            case $n in 1) b=$(g commit-tree -m base "$r") ;; 2) x=$(g commit-tree -m ours -p "$b" "$r") ;; \#
            3) y=$(g commit-tree -m theirs -p "$b" "$r") ;; esac || return 1; done; \#
            printf '%s\n' "$x" >"$t/g/HEAD"; \#
            unnamed() { LC_ALL=C sed -E 's/^([<>|]{7,}) ([^[:space:]]*|(parent of )?[0-9a-f]{7,} \(.*\)|Updated upstream|Stashed changes|Stash base|merged common ancestors|empty tree)(:[^[:space:]]*)?[[:cntrl:]]?$/\1/' "$1"; }; \#
            unnamed "$top/$p" >"$t/mine" || return 1; \#
            for s in merge diff3 zdiff3; do g reset -q --hard || return 1; \#
            [ ! -L "$t/w/$p" ] && cmp -s -- "$t/w/$p" "$top/$p" && { echo untouched; return; }; \#
            case $(g check-attr -z merge -- "$p" | tr '\0' '\n' | tail -n 1) in unspecified|set|unset|text|binary|union) ;; *) return 0 ;; esac; \#
            g -c merge.conflictStyle=$s merge -q --no-commit --no-ff --no-verify-signatures "$y" >/dev/null 2>&1; \#
            [ ! -L "$t/w/$p" ] && unnamed "$t/w/$p" 2>/dev/null | cmp -s -- - "$t/mine" && { echo untouched; return; }; \#
            done; }; f
            """#
        return ["-c", alias, "pitex-untouched", "--", path]
    }

    /// The bytes of a worktree file (or symlink target) as hexadecimal text,
    /// which survives a command result that is decoded as UTF-8, here and on a device.
    static func fileBytesArgs(_ path: String) -> [String] {
        let alias = #"""
            alias.pitex-bytes=!f() { shift; \#
            if [ -L "./$1" ]; then \#
            t=$(mktemp "${TMPDIR:-/tmp}/pitex-bytes.XXXXXX") || return 1; trap 'rm -f -- "$t"' 0; trap 'exit 1' 1 2 15; \#
            readlink -n -- "./$1" >"$t" || return 1; od -An -v -tx1 <"$t"; \#
            else od -An -v -tx1 <"./$1"; fi; }; f
            """#
        return ["-c", alias, "pitex-bytes", "--", path]
    }

    /// One pass, in memory of the file's own size: a conflicted figure can be large.
    static func dumpedBytes(_ dump: String) -> Data? {
        var bytes: [UInt8] = [], high: UInt8?
        for character in dump.utf8 {
            let digit: UInt8
            switch character {
            case 0x30...0x39: digit = character - 0x30
            case 0x61...0x66: digit = character - 0x61 + 10
            case 0x20, 0x0A, 0x09:
                guard high == nil else { return nil }
                continue
            default: return nil
            }
            if let first = high { bytes.append(first << 4 | digit) }
            high = high == nil ? digit : nil
        }
        return high == nil ? Data(bytes) : nil
    }
}
