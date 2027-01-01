import BuildCore
import Foundation
import TexDomain
#if canImport(Darwin)
import Darwin
#elseif canImport(Glibc)
import Glibc
#endif

/// A folder on a remote device, as opened through "Open via SSH".
public struct RemoteProject: Codable, Hashable, Sendable {
    public var connection: SSHConnection
    /// Absolute, symlink-resolved remote path (`pwd -P`).
    public var remoteRoot: String

    public init(connection: SSHConnection, remoteRoot: String) {
        self.connection = connection
        self.remoteRoot = remoteRoot
    }

    public var folderName: String {
        let name = (remoteRoot as NSString).lastPathComponent
        return name.isEmpty || name == "/" ? "root" : name
    }
}

/// The local working copy of a remote folder. Pitex edits, previews and
/// indexes this directory like any local project; `RemoteSync` keeps it
/// and the remote folder in step. Layout under the store — the project
/// sits alone under `project/`, so no folder name can collide with the
/// bookkeeping beside it:
///
///     <store>/<slug>/remote.json              — which device/folder this mirrors
///     <store>/<slug>/manifest.json            — content hashes at the last sync
///     <store>/<slug>/replaced-outputs.json    — local rollback and device hashes
///     <store>/<slug>/hash-cache.json          — stamps those hashes were read under
///     <store>/<slug>/work/                    — transfer staging
///     <store>/<slug>/project/<folder name>/   — the project root the editor opens
public struct RemoteMirror: Sendable, Hashable {
    public let directory: URL
    public let project: RemoteProject

    public var root: URL {
        directory.appendingPathComponent("project", isDirectory: true)
            .appendingPathComponent(project.folderName, isDirectory: true)
    }
    var metadataURL: URL { directory.appendingPathComponent("remote.json") }
    var manifestURL: URL { directory.appendingPathComponent("manifest.json") }
    var replacedOutputsURL: URL { directory.appendingPathComponent("replaced-outputs.json") }
    var hashCacheURL: URL { directory.appendingPathComponent("hash-cache.json") }
    var workURL: URL { directory.appendingPathComponent("work", isDirectory: true) }
    var stagingURL: URL { workURL.appendingPathComponent("staging", isDirectory: true) }

    /// `~/Library/Application Support/<App name>/Remote` on macOS.
    public static var defaultStore: URL {
        let base = FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask).first
            ?? FileManager.default.homeDirectoryForCurrentUser.appendingPathComponent("Library/Application Support")
        return base.appendingPathComponent("\(AppIdentity.current.appFolderName)/Remote", isDirectory: true)
    }

    /// The mirror for `project`, created (with its metadata) on first use.
    public static func prepare(for project: RemoteProject, store: URL = defaultStore) throws -> RemoteMirror {
        let key = [project.connection.destination, project.connection.user ?? "",
                   String(project.connection.port ?? 22), project.remoteRoot].joined(separator: "\u{0}")
        let digest = String(SHA256.hex(Data(key.utf8)).prefix(12))
        let slug = "\(sanitized(project.connection.name))-\(sanitized(project.folderName))-\(digest)"
        let mirror = RemoteMirror(directory: store.appendingPathComponent(slug, isDirectory: true), project: project)
        try FileManager.default.createDirectory(at: mirror.root, withIntermediateDirectories: true)
        let data = try JSONEncoder().encode(project)
        try data.write(to: mirror.metadataURL, options: .atomic)
        return mirror
    }

    /// The mirror containing `url`, if `url` lies inside one — how a recent
    /// or re-opened path is recognized as a remote project.
    public static func containing(_ url: URL, store: URL = defaultStore) -> RemoteMirror? {
        let storePath = store.standardizedFileURL.resolvingSymlinksInPath().path
        let path = url.standardizedFileURL.resolvingSymlinksInPath().path
        guard path.hasPrefix(storePath + "/") else { return nil }
        let rest = path.dropFirst(storePath.count + 1)
        guard let slug = rest.split(separator: "/").first else { return nil }
        let directory = URL(fileURLWithPath: storePath).appendingPathComponent(String(slug), isDirectory: true)
        guard let data = try? Data(contentsOf: directory.appendingPathComponent("remote.json")),
              let project = try? JSONDecoder().decode(RemoteProject.self, from: data) else { return nil }
        let mirror = RemoteMirror(directory: directory, project: project)
        let rootPath = mirror.root.path
        guard path == rootPath || path.hasPrefix(rootPath + "/") else { return nil }
        return mirror
    }

    /// The project to open for `selected`, anywhere inside this mirror: always the whole
    /// mirror, since every device path starts at its root. Both come back spelled as
    /// `selected` is, unless a link from elsewhere leads into the mirror.
    public func project(for selected: URL) -> (root: URL, selected: URL) {
        let rootPath = root.resolvingSymlinksInPath().path
        var folder = selected.standardizedFileURL
        while folder.path != "/" {
            if folder.resolvingSymlinksInPath().path == rootPath { return (folder, selected.standardizedFileURL) }
            folder.deleteLastPathComponent()
        }
        return (root, selected.standardizedFileURL.resolvingSymlinksInPath())
    }

    private static func sanitized(_ text: String) -> String {
        let allowed = CharacterSet.alphanumerics.union(CharacterSet(charactersIn: "._-"))
        let mapped = String(text.unicodeScalars.map { allowed.contains($0) ? Character($0) : "-" })
        return String(mapped.prefix(40))
    }

    /// Reverse of `remotePath(for:)` for git output: the device path
    /// `toplevel` + "/" + `path` (a repo root from `rev-parse
    /// --show-toplevel` plus a repo-relative porcelain path) mapped into
    /// this mirror — `root / relative(joined, from: remoteRoot)`. `nil`
    /// when the repo extends above `remoteRoot` (the opened project is a
    /// subfolder of the repo) and the change points outside the mirror —
    /// the file still lists in the pane but has no local copy to open.
    public func localURL(toplevel: String, path: String) -> URL? {
        func stripTrailingSlashes(_ value: String) -> String {
            var value = value
            while value.hasSuffix("/") { value.removeLast() }
            return value
        }
        let remote = stripTrailingSlashes(Self.normalizedGitDevicePath(project.remoteRoot))
        let top = stripTrailingSlashes(Self.normalizedGitDevicePath(toplevel))
        let joined = Self.normalizedGitDevicePath(top + "/" + path)
        // Component-boundary check — a plain `hasPrefix` would let
        // `/repo-other/…` pass for remoteRoot `/repo`.
        guard joined.hasPrefix(remote) else { return nil }
        let rest = joined.dropFirst(remote.count)
        guard rest.hasPrefix("/") else { return nil }
        let relative = rest.dropFirst()
        guard !relative.isEmpty, RemoteSyncRules.isSafeRelativePath(String(relative)) else { return nil }
        var url = root
        for component in relative.split(separator: "/") {
            url.appendPathComponent(String(component), isDirectory: false)
        }
        return url
    }

    /// Lexical POSIX normalization for device paths git reports
    /// (`rev-parse --show-toplevel`, `remoteRoot`): collapses `//`,
    /// resolves `.` and `..`, strips the trailing `/`. git always emits
    /// `/`-separated paths; the remote filesystem is never touched.
    static func normalizedGitDevicePath(_ path: String) -> String {
        let absolute = path.hasPrefix("/")
        var out: [Substring] = []
        for component in path.split(separator: "/", omittingEmptySubsequences: true) {
            if component == "." { continue }
            if component == ".." {
                _ = out.popLast()
                continue
            }
            out.append(component)
        }
        return (absolute ? "/" : "") + out.joined(separator: "/")
    }
}

/// Which files are mirrored, applied identically on both sides: VCS and
/// dependency trees, macOS litter, Pitex's own atomic-save temp files,
/// live-build outputs (`.pitex-live` — fetched explicitly, never synced)
/// and anything ≥ 50 MB stay out.
public enum RemoteSyncRules {
    public static let prunedNames: Set<String> = [
        ".git", ".svn", ".hg", "node_modules", ".venv", "venv", "__pycache__", ".DS_Store", ".Trash",
        ".pitex-live",
    ]
    public static let maximumFileSize = 50 * 1024 * 1024

    public static func isExcluded(name: String) -> Bool {
        prunedNames.contains(name) || name.hasPrefix(".pitex-upload.")
            || (name.hasPrefix(".") && name.contains(".texspark-") && name.hasSuffix(".tmp"))
            || (name.hasPrefix(".pitex-") && name.hasSuffix(".tmp"))
    }

    /// True when any `/`-separated component of `path` is excluded — a
    /// fetched `.pitex-live/…` output lives in the mirror yet must never
    /// enter ordinary pull/push planning (manifest or conflicts).
    public static func isExcludedPath(_ path: String) -> Bool {
        path.split(separator: "/").contains { isExcluded(name: String($0)) }
    }

    /// R11M-11: device paths that a case-folding mirror (APFS by default)
    /// cannot hold apart, as the keys `isCaseClash` matches: a folded path,
    /// or a folded folder and `/` when a folder on the way has several
    /// spellings or a file has a folder's name. Ported from the Rust
    /// `case_clashing_groups` (R9W-12, R10W-05).
    /// R12M-14: names that differ only in Unicode normalization are one name
    /// on every Mac volume, and one `String` here, so spellings are compared
    /// as bytes and clash without `foldsCase` too.
    public static func caseClashes(_ paths: some Collection<String>, foldsCase: Bool = true) -> Set<String> {
        func folders(_ path: String) -> [String] {
            path.utf8.indices.filter { path.utf8[$0] == UInt8(ascii: "/") }.map { String(path[..<$0]) }
        }
        func folded(_ path: String) -> String { foldsCase ? path.foldedFileName : path }
        var folderSpellings: [String: Set<[UInt8]>] = [:]
        for path in paths {
            for (folder, fold) in zip(folders(path), folders(folded(path))) { folderSpellings[fold, default: []].insert(Array(folder.utf8)) }
        }
        // A file `Data` beside a folder `data/`; the same spelling is a type change.
        var fileFolders: Set<String> = []
        for path in paths {
            let fold = folded(path)
            if let spellings = folderSpellings[fold], !spellings.contains(Array(path.utf8)) { fileFolders.insert(fold) }
        }
        var members: [String: Set<[UInt8]>] = [:]
        for path in paths {
            let fold = folded(path)
            let clash = (folders(fold) + (fileFolders.contains(fold) ? [fold] : []))
                .first { (folderSpellings[$0]?.count ?? 0) > 1 || fileFolders.contains($0) }
            members[clash.map { $0 + "/" } ?? fold, default: []].insert(Array(path.utf8))
        }
        return Set(members.filter { $0.value.count > 1 }.map { $0.key })
    }

    /// `path` (any spelling) is one of `clashes` or lies in a clashing folder.
    public static func isCaseClash(_ path: String, _ clashes: Set<String>, foldsCase: Bool = true) -> Bool {
        guard !clashes.isEmpty else { return false }
        let fold = foldsCase ? path.foldedFileName : path
        return clashes.contains(fold) || clashes.contains(fold + "/")
            || fold.utf8.indices.contains { fold.utf8[$0] == UInt8(ascii: "/") && clashes.contains(String(fold[...$0])) }
    }

    /// A relative path from the remote is only ever used inside the mirror:
    /// no absolute paths, `..`, empty or control-character components.
    public static func isSafeRelativePath(_ path: String) -> Bool {
        guard !path.isEmpty, !path.hasPrefix("/") else { return false }
        return path.split(separator: "/", omittingEmptySubsequences: false).allSatisfy { component in
            !component.isEmpty && component != "." && component != ".."
                && !component.unicodeScalars.contains { CharacterSet.controlCharacters.contains($0) }
        }
    }

    /// What to undo in the mirror after the device took only `stored` of the paths `sent` for the
    /// dropped `items` (R21D-14): each other path, or the whole folder, up to the item, in which
    /// the device holds none of them.
    public static func notStored(of sent: [String], in items: [String], stored: Set<String>) -> [String] {
        func parent(_ path: String) -> String { path.lastIndex(of: "/").map { String(path[..<$0]) } ?? "" }
        // The stored paths and every folder above them.
        var held: Set<String> = [""]
        for path in stored {
            var path = path
            while held.insert(path).inserted { path = parent(path) }
        }
        var undo: [String] = [], seen: Set<String> = []
        for path in sent where !held.contains(path) {
            guard let item = items.first(where: { path == $0 || path.hasPrefix($0 + "/") }) else { continue }
            var top = path
            while top != item, !held.contains(parent(top)) { top = parent(top) }
            if seen.insert(top).inserted { undo.append(top) }
        }
        return undo
    }
}

extension FileManager.DirectoryEnumerator {
    /// Leaves out the contents of `entry`, which `nextObject()` just returned, if it is a folder.
    /// On Darwin `skipDescendants()` after a file or a link, which is never entered, leaves out
    /// the contents of the folder that is listed next instead (R21D-01).
    public func skipDescendants(of entry: URL) {
        if (try? entry.resourceValues(forKeys: [.isDirectoryKey]))?.isDirectory == true { skipDescendants() }
    }
}

/// Pure pull decisions over three hash maps (path → SHA-256): the remote
/// folder, the manifest (both sides at the last sync) and the local mirror.
/// Push needs no plan here: the device decides per file at the moment of
/// replacement (`RemoteScripts.commitUpload`).
public enum SyncPlanner {
    public struct PullPlan: Equatable, Sendable {
        /// Remote changed, local untouched, or local copy gone → download.
        public var download: [String] = []
        /// Both sides already equal → record in the manifest only.
        public var adopt: [String: String] = [:]
        /// Missing from the remote listing, local untouched → delete locally
        /// once the device confirms the file is really gone.
        public var delete: [String] = []
        /// Changed on both sides → keep local, report.
        public var conflicts: [String] = []
    }

    public static func pull(remote: [String: String], manifest: [String: String], local: [String: String]) -> PullPlan {
        var plan = PullPlan()
        for (path, remoteHash) in remote {
            let base = manifest[path], mine = local[path]
            if remoteHash == base {
                // Synced, and the local copy is gone: restore it.
                if mine == nil { plan.download.append(path) }
                continue
            }
            if mine == remoteHash {
                plan.adopt[path] = remoteHash
            } else if mine == base {
                // Untouched locally (or absent both locally and in the
                // manifest: a brand-new remote file).
                plan.download.append(path)
            } else {
                plan.conflicts.append(path)
            }
        }
        for (path, base) in manifest where remote[path] == nil {
            if local[path] == nil || local[path] == base {
                plan.delete.append(path)
            } else {
                plan.conflicts.append(path)
            }
        }
        plan.download.sort(); plan.delete.sort(); plan.conflicts.sort()
        return plan
    }
}

/// The device took only a part of an `uploadAddedFiles` batch. The caller undoes the rest in the
/// mirror; `stored` are the paths, as it gave them, that both sides hold now.
public struct RemotePartialUpload: LocalizedError, Sendable {
    public let stored: [String]
    public let errorDescription: String?
}

public struct SyncReport: Equatable, Sendable {
    public var downloaded: [String] = []
    public var uploaded: [String] = []
    public var deleted: [String] = []
    /// Every path of this mirror currently changed on both sides (not just
    /// those found by this operation).
    public var conflicts: [String] = []
    /// Empty device folders this pull created in the mirror (R11M-32).
    public var createdDirectories: [String] = []
    /// Empty folders this pull removed, gone on the device (R12M-36).
    public var removedDirectories: [String] = []
    /// Device files left out of the mirror, whose volume cannot hold them
    /// apart from another one (R11M-11, R12M-14). They are no conflicts: neither side
    /// settles them, and a conflict would refuse every save and build.
    public var caseClashes: [String] = []

    public init() {}
    public var changedLocally: Bool {
        !downloaded.isEmpty || !deleted.isEmpty || !createdDirectories.isEmpty || !removedDirectories.isEmpty
    }
}

/// What the device holds at a path, as `RemoteScripts.probe` reports it.
enum RemoteFileState: Equatable, Sendable {
    case file(String)
    /// Confirmed absent: the nearest existing ancestor is a searchable
    /// directory.
    case absent
    /// Exists but cannot be hashed (unreadable, a directory, a symlink) or
    /// its absence cannot be confirmed.
    case unavailable
}

/// Lets the app hold its own editor saves back while sync replaces or
/// deletes mirror files, so a save can never land between sync's "is this
/// file still untouched?" check and the replacement.
public protocol MirrorWriteGate: Sendable {
    /// Returns once no app write is in flight; new ones wait for `endSyncCommit`.
    func beginSyncCommit() async
    func endSyncCommit() async
}

/// The POSIX sh scripts run on the remote. Single-line so a csh/tcsh login
/// shell can pass them through; every path arrives as a positional
/// parameter (`$1`…) or on stdin, never as script text.
enum RemoteScripts {
    private static let hashCommand =
        #"if command -v sha256sum >/dev/null 2>&1; then h=sha256sum; else h='shasum -a 256'; fi"#

    private static var prune: String {
        let names = RemoteSyncRules.prunedNames.sorted().map { "-name \(SSHClient.quote($0))" }
            + ["-name '.*.texspark-*.tmp'", "-name '.pitex-*.tmp'", "-name '.pitex-upload.*'"]
        return #"\( "# + names.joined(separator: " -o ") + #" \) -prune"#
    }

    /// `a PATH` checks PATH's parent components top-down: 0 = all real,
    /// searchable directories; 2 = one is missing below real ones (so PATH
    /// is absent); 1 = a symlink, non-directory or unsearchable directory
    /// is in the way — nothing about PATH can be concluded or written.
    private static let ancestry =
        #"a() { q=.; z=$1; while :; do case $z in */*) q=$q/${z%%/*}; z=${z#*/} ;; *) return 0 ;; esac; if [ -L "$q" ]; then return 1; elif [ -d "$q" ]; then [ -x "$q" ] || return 1; elif [ -e "$q" ]; then return 1; else return 2; fi; done; }"#

    /// Creates build output directories (the live `.pitex-live` tree) on
    /// the device: `$1` is the remote root, the rest are relative
    /// directories to `mkdir -p`, each printed as `D/path` once real. `a`
    /// proves every existing ancestor is a real, searchable directory and
    /// `[ -L ]` catches a redirected leaf — an output root or child
    /// symlink, even one pointing inside the project, refuses with
    /// `R/path` and exit 1 so the caller aborts before the compiler
    /// writes a byte. A missing ancestor (exit 2) is what `mkdir -p`
    /// fills in. A real `.pitex-live` gets a `.gitignore` of `*` (never
    /// through a symlink), so the device's Git does not list live output.
    static let makeDirectories =
        #"cd -- "$1" || exit 3; shift; "# + ancestry
        + #"; for p in "$@"; do case $p in ''|..|../*|*/../*|*/..|/*|./*|*/./*|*/.|.) printf 'R/%s\n' "$p"; exit 1 ;; esac; a "$p" || [ $? = 2 ] || { printf 'R/%s\n' "$p"; exit 1; }; [ -L "$p" ] && { printf 'R/%s\n' "$p"; exit 1; }; mkdir -p -- "$p" 2>/dev/null || { printf 'R/%s\n' "$p"; exit 1; }; printf 'D/%s\n' "$p"; done; [ -d .pitex-live ] && [ ! -L .pitex-live ] && [ ! -e .pitex-live/.gitignore ] && [ ! -L .pitex-live/.gitignore ] && printf '*\n' > .pitex-live/.gitignore 2>/dev/null; :"#

    /// Print the device clock, select GNU or BSD stat and find mirrored files.
    /// A missing file is only a deletion candidate until `probe` checks it.
    private static var findFiles: String {
        #"cd -- "$1" || exit 3; date +%s; if stat -c %s . >/dev/null 2>&1; then o=-c; m='%s %Y %Z %i %n'; else o=-f; m='%z %m %c %i %N'; fi; n=$(printf '\nx'); n=${n%x}; find . "#
            + prune + #" -o -path "*$n*" -o -type f -size -\#(RemoteSyncRules.maximumFileSize)c"#
    }

    static var statTree: String {
        findFiles + #" -print0 | xargs -0 stat "$o" "$m" /dev/null"#
    }

    /// A single traversal reports both directories and files. With -exec … +
    /// find propagates a failed stat as well as its own traversal errors.
    static var statTreeWithDirs: String {
        findFiles + #" -exec stat "$o" "$m" {} + -o -type d ! -path . -exec printf 'D/%s\n' {} +"#
    }

    /// Splits remote command output strictly on UTF-8 LF (`0x0A`) so filenames
    /// ending in `\r` (such as macOS `Icon\r`) never fuse with `\n` into a
    /// single `\r\n` grapheme cluster (R19M-22).
    static func splitLF(_ output: String, omittingEmptySubsequences: Bool = true) -> [String] {
        output.utf8.split(separator: 0x0A, omittingEmptySubsequences: omittingEmptySubsequences)
            .map { String(decoding: $0, as: UTF8.self) }
    }

    /// The `D/./dir` lines of `statTreeWithDirs`: safe, mirrored folders.
    static func parseDirectories(_ output: String) -> [String] {
        let dirs = splitLF(output).compactMap { line -> String? in
            guard line.hasPrefix("D/./") else { return nil }
            let path = String(line.dropFirst(4))
            return RemoteSyncRules.isSafeRelativePath(path) && !RemoteSyncRules.isExcludedPath(path) ? path : nil
        }
        return Array(Set(dirs)).sorted()
    }

    /// `hash  ./path` for each newline-separated `./path` on stdin that is
    /// still a readable regular file: one deleted since `statTree`,
    /// unreadable for the SSH user, or a non-UTF-8 name that came back
    /// lossy, is left out rather than failing the pull. `xargs` still exits
    /// non-zero when a file vanishes between the test and the hash, so
    /// callers read what arrived instead of trusting the status.
    static var hashPaths: String {
        #"cd -- "$1" || exit 3; "# + hashCommand + #"; while IFS= read -r p; do [ -f "$p" ] && [ -r "$p" ] && printf '%s\n' "$p"; done | tr '\n' '\0' | xargs -0 $h"#
    }

    /// For each newline-separated relative path on stdin: `H<hash>/path`,
    /// `A/path` (confirmed absent) or `E/path` (not a plain file below real
    /// directories, unreadable, or absence not confirmable). Only a regular
    /// file is opened: a FIFO would block the read forever.
    static var probe: String {
        #"cd -- "$1" || exit 3; "# + hashCommand + "; " + ancestry
            + #"; while IFS= read -r p; do a "$p"; v=$?; if [ $v = 2 ]; then printf 'A/%s\n' "$p"; elif [ $v = 1 ] || [ -L "$p" ] || [ -d "$p" ]; then printf 'E/%s\n' "$p"; elif [ -f "$p" ]; then if c=$($h < "$p"); then printf 'H%s/%s\n' "${c%% *}" "$p"; else printf 'E/%s\n' "$p"; fi; elif [ -e "$p" ]; then printf 'E/%s\n' "$p"; else printf 'A/%s\n' "$p"; fi; done"#
    }

    /// Commits an upload: the archive on stdin holds `expect` (lines of
    /// `BASE NEW path`, `-` = absent) and `data/<path>`. Prints per path
    /// `U/` (placed), `S/` (already NEW), `C/` (conflict), `E/` (not
    /// placeable) or `L/` (a hard link was refused in a writable folder —
    /// no hard links there, or no space/quota — so it cannot be done
    /// safely). The live path is never missing or partially written:
    ///
    /// - the archive is unpacked into a private directory first, so nothing
    ///   changes until it arrived complete;
    /// - a lock directory (owner PID inside; stale once that process is
    ///   gone) serializes Pitex clients;
    /// - `a` must find only real directories above the path;
    /// - an existing file gets a backup hard link and is hashed; it is
    ///   replaced by one rename(2), only if it is still BASE and still that
    ///   same file. A write into the old file during that instant survives
    ///   as `<path>.pitex-conflict-<pid>`;
    /// - a new file is published complete by link(2), which never replaces
    ///   anything that appeared meanwhile (a directory that appeared is
    ///   caught by the `-ef` check and our stray link removed).
    ///
    /// ponytail: a writer that renames its own file over the path between
    /// the `-ef` check and our rename (microseconds) is still replaced —
    /// closing that needs renameat2/renamex_np, which sh cannot reach.
    static var commitUpload: String {
        let setup = [
            #"cd -- "$1" || exit 3"#, hashCommand, ancestry,
            #"t=$(mktemp -d ./.pitex-upload.XXXXXX) || exit 4"#,
            "w=; o=",
            #"trap 'rm -f -- ${w:+"$w"} ${o:+"$o"}; rm -rf "$t"; [ "$(cat ./.pitex-upload.lock/pid 2>/dev/null)" = "$$" ] && rm -rf ./.pitex-upload.lock' EXIT"#,
            "trap 'exit 1' HUP INT TERM",
            #"tar -xf - -C "$t" || exit 5"#,
            #"[ -f "$t/expect" ] || exit 5"#,
            #"k=0; until mkdir ./.pitex-upload.lock 2>/dev/null; do x=$(cat ./.pitex-upload.lock/pid 2>/dev/null); if [ -n "$x" ]; then ps -p "$x" >/dev/null 2>&1 || { rm -rf ./.pitex-upload.lock; continue; }; fi; k=$((k+1)); [ $k -lt 60 ] || exit 6; sleep 1; done"#,
            #"echo $$ > ./.pitex-upload.lock/pid"#,
        ]
        let perFile = [
            #"b=${l%% *}; r=${l#* }; n=${r%% *}; p=${r#* }"#,
            #"a "$p"; v=$?"#,
            #"if [ $v = 1 ]; then printf 'E/%s\n' "$p"; continue; fi"#,
            #"if [ -L "$p" ] || [ -d "$p" ]; then printf 'C/%s\n' "$p"; continue; fi"#,
            // A FIFO or device is never opened: hashing it would block forever.
            #"if [ -e "$p" ] && [ ! -f "$p" ]; then printf 'E/%s\n' "$p"; continue; fi"#,
            #"case $p in */*) d=${p%/*} ;; *) d=. ;; esac"#,
            #"if [ $v = 2 ]; then mkdir -p -- "$d" || { printf 'E/%s\n' "$p"; continue; }; fi"#,
            // Beside the target, so the final rename stays on one filesystem.
            #"w=$d/.pitex-upload.new.$$; o=$d/.pitex-upload.old.$$"#,
            #"mv -f -- "$t/data/$p" "$w" || { w=; printf 'E/%s\n' "$p"; continue; }"#,
            // `f`: why a link could not be made — no write access (E), or
            // refused in a writable folder (L: no hard links, space, quota).
            #"f() { if [ -w "$d" ]; then printf 'L/%s\n' "$p"; else printf 'E/%s\n' "$p"; fi; }"#,
            #"if [ -e "$p" ]; then ln -f -- "$p" "$o" 2>/dev/null || { f; o=; rm -f -- "$w"; w=; continue; }; c=$($h < "$o") || c=x; c=${c%% *}; if [ "$c" = "$n" ]; then printf 'S/%s\n' "$p"; elif [ "$c" != "$b" ]; then printf 'C/%s\n' "$p"; elif [ ! "$p" -ef "$o" ]; then printf 'C/%s\n' "$p"; elif { chmod --reference="$o" -- "$w" 2>/dev/null || { m=$(stat -c %a -- "$o" 2>/dev/null || stat -f %OLp -- "$o" 2>/dev/null); [ -n "$m" ] && chmod "$m" -- "$w" 2>/dev/null; } || true; } && mv -f -- "$w" "$p"; then e=$($h < "$o") || e=x; if [ "${e%% *}" != "$c" ]; then mv -f -- "$o" "$p.pitex-conflict-$$"; o=; printf 'C/%s\n' "$p"; else printf 'U/%s\n' "$p"; fi; else printf 'E/%s\n' "$p"; fi"#,
            #"elif [ "$b" != - ]; then printf 'C/%s\n' "$p"; elif ln -- "$w" "$p" 2>/dev/null; then if [ "$p" -ef "$w" ]; then printf 'U/%s\n' "$p"; else rm -f -- "$p/${w##*/}"; printf 'C/%s\n' "$p"; fi; elif [ -e "$p" ] || [ -L "$p" ]; then printf 'C/%s\n' "$p"; else f; fi"#,
            #"rm -f -- ${w:+"$w"} ${o:+"$o"}; w=; o="#,
        ]
        return setup.joined(separator: "; ")
            + #"; while IFS= read -r l; do "# + perFile.joined(separator: "; ")
            + #"; done < "$t/expect""#
    }

    /// A tar of the NUL-separated relative paths on stdin that exist.
    static var tarOut: String {
        #"cd -- "$1" || exit 3; tar -cf - --null -T -"#
    }

    /// A tar of the newline-separated relative paths on stdin that exist on the
    /// device (`allowMissing` / `fetch`), so absent optional files never mask a
    /// real `tar` error (e.g. Permission denied) on an existing file (R15M-55).
    static var tarExistingOut: String {
        #"cd -- "$1" || exit 3; t=$(mktemp) || exit 4; trap 'rm -f -- "$t"' EXIT; any=0; while IFS= read -r p; do [ -n "$p" ] || continue; if [ -e "$p" ] || [ -L "$p" ]; then printf '%s\000' "$p" >> "$t"; any=1; fi; done; [ "$any" = 1 ] || exit 0; tar -cf - --null -T - < "$t""#
    }

    /// `pwd -P`, then `D/name` / `F/name` for each visible entry of $1
    /// (empty = home).
    static var listDirectory: String {
        #"if [ -n "$1" ]; then cd -- "$1" || exit 3; else cd || exit 3; fi; pwd -P; for f in *; do [ -e "$f" ] || continue; if [ -d "$f" ]; then printf 'D/%s\n' "$f"; else printf 'F/%s\n' "$f"; fi; done"#
    }

    /// Like `listDirectory`, but includes dotfiles and broken symlinks so Save As
    /// case/Unicode collision checks see every entry in a remote folder (R15M-52).
    static var listAllDirectoryEntries: String {
        #"if [ -n "$1" ]; then cd -- "$1" || exit 3; else cd || exit 3; fi; pwd -P; for f in * .*; do [ "$f" = . ] || [ "$f" = .. ] && continue; [ -e "$f" ] || [ -L "$f" ] || continue; if [ -d "$f" ] && [ ! -L "$f" ]; then printf 'D/%s\n' "$f"; else printf 'F/%s\n' "$f"; fi; done"#
    }

    /// Runs "$2" "$3"… in $1 through the user's login shell, so PATH comes
    /// from their profile (TeX installs usually add themselves there), with
    /// the standard TeX locations appended as a fallback. The fallback is
    /// computed here in /bin/sh and handed over in a variable: the login
    /// shell may be zsh, which aborts on an unmatched glob.
    static var loginExec: String {
        #"cd -- "$1" || exit 127; shift; t=/Library/TeX/texbin:/usr/texbin:/opt/homebrew/bin:/usr/local/bin; for d in /usr/local/texlive/*/bin/*; do [ -d "$d" ] && t="$t:$d"; done; PITEX_TEX_PATH=$t; export PITEX_TEX_PATH; PATH="$PATH:$t"; export PATH; case "${SHELL##*/}" in bash|zsh|sh|dash|ksh) s=$SHELL ;; *) s=/bin/sh ;; esac; exec "$s" -lc 'PATH="$PATH:$PITEX_TEX_PATH"; export PATH; exec "$@"' pitex "$@""#
    }

    /// The line `SSHClient.runAfterLogin` prints once the profile has run.
    static let loginReady = "pitex-login-ready-6b0f2c"

    /// git with its argv in `$@`, never prompting. The ssh command is the
    /// one git itself would pick (`GIT_SSH_COMMAND`, `core.sshCommand`,
    /// `GIT_SSH`, then `ssh`; R12M-13) with the batch option of its kind
    /// added: PuTTY's plink stops at `-o`, and an ssh of the "simple"
    /// variant takes no options at all. git's own shell expands `$GIT_SSH`.
    /// Same text as the Rust `GIT_EXEC`.
    static let gitExec =
        #"c=${GIT_SSH_COMMAND:-$(git config core.sshCommand)}; w=${c%% -*}; [ -n "$c" ] || [ -z "$GIT_SSH" ] || { c='"$GIT_SSH"'; w=$GIT_SSH; }; v=${GIT_SSH_VARIANT:-$(git config ssh.variant)}; case $v in ''|auto) v=${w##*/} ;; esac; case $v in plink|plink[\"\']) o=' -batch'; export GIT_SSH_VARIANT=plink ;; simple) o= ;; *) o=' -o BatchMode=yes' ;; esac; export GIT_TERMINAL_PROMPT=0 GIT_SSH_COMMAND="${c:-ssh}$o"; exec git "$@""#

    /// Runs git rev-parse in the current folder and, when it succeeds,
    /// status and show-ref in the root it printed. Each command prints a
    /// `code stdout-bytes stderr-bytes` line and then its raw output, so
    /// NUL-separated status survives; `parseGitState` reads it back.
    static var gitState: String {
        #"d=$(mktemp -d) || exit 127; trap 'rm -rf -- "$d"' 0; f() { "$@" >"$d/o" 2>"$d/e"; c=$?; printf '%s %s %s\n' "$c" $(wc -c <"$d/o") $(wc -c <"$d/e"); cat -- "$d/o" "$d/e"; }; f git rev-parse --show-toplevel; [ "$c" = 0 ] || exit 0; r=$(cat -- "$d/o"); f git -C "$r" --no-optional-locks status --porcelain=v1 -z --branch --untracked-files=normal; f git -C "$r" show-ref --head"#
    }

    /// The frames `gitState` printed, or nil when the output is cut short.
    static func parseGitState(_ output: Data) -> [SSHCommandResult]? {
        let bytes = [UInt8](output)
        var frames: [SSHCommandResult] = []
        var start = 0
        while start < bytes.count {
            guard let newline = bytes[start...].firstIndex(of: UInt8(ascii: "\n")),
                  let header = String(bytes: bytes[start..<newline], encoding: .utf8) else { return nil }
            let fields = header.split(separator: " ", omittingEmptySubsequences: false)
            guard fields.count == 3, let status = Int32(fields[0]),
                  let out = Int(fields[1]), let err = Int(fields[2]), out >= 0, err >= 0,
                  out <= bytes.count - (newline + 1), err <= bytes.count - (newline + 1) - out else { return nil }
            let body = newline + 1
            frames.append(SSHCommandResult(status: status,
                                           standardOutput: Data(bytes[body..<body + out]),
                                           standardError: Data(bytes[body + out..<body + out + err])))
            start = body + out + err
        }
        return frames
    }

    /// Parses `sha256sum`/`shasum` lines into relative path → hash.
    /// GNU coreutils `sha256sum` and `shasum` prefix lines whose filename
    /// contains `\`, `\n`, or `\r` with a leading `\` and escape `\\`, `\n`,
    /// `\r` (R14M-32). Stdin (`-`) and unsafe paths (including unescaped
    /// control characters) drop.
    static func parseHashes(_ output: String) -> [String: String] {
        var hashes: [String: String] = [:]
        for line in splitLF(output) {
            let escaped = line.hasPrefix("\\")
            let body = escaped ? line.dropFirst() : line[...]
            guard body.count > 66 else { continue }
            let hash = body.prefix(64)
            guard hash.allSatisfy(\.isHexDigit) else { continue }
            var path = String(body.dropFirst(66))
            if escaped {
                guard let unescaped = unescapeHashPath(path) else { continue }
                path = unescaped
            }
            if path.hasPrefix("./") { path.removeFirst(2) }
            // `-` is the hasher reading an empty stdin (xargs with no input).
            guard path != "-", RemoteSyncRules.isSafeRelativePath(path) else { continue }
            hashes[path] = hash.lowercased()
        }
        return hashes
    }

    private static func unescapeHashPath(_ raw: String) -> String? {
        var bytes: [UInt8] = []
        bytes.reserveCapacity(raw.utf8.count)
        var iterator = raw.utf8.makeIterator()
        while let byte = iterator.next() {
            if byte == UInt8(ascii: "\\") {
                guard let next = iterator.next() else { return nil }
                switch next {
                case UInt8(ascii: "\\"): bytes.append(UInt8(ascii: "\\"))
                case UInt8(ascii: "n"): bytes.append(UInt8(ascii: "\n"))
                case UInt8(ascii: "r"): bytes.append(UInt8(ascii: "\r"))
                default: return nil
                }
            } else {
                bytes.append(byte)
            }
        }
        return String(bytes: bytes, encoding: .utf8)
    }

    /// Parses `statTree` output into the device clock (nil when `date`
    /// printed nothing usable) and relative path → (stat key, newest of
    /// mtime and ctime). Unsafe paths and `/dev/null` drop. `paths` keeps
    /// each path as listed: two that differ only in Unicode normalization
    /// are one key in `stats`.
    static func parseStats(_ output: String) -> (now: Int?, stats: [String: (key: String, newest: Int)], paths: [String]) {
        var lines = splitLF(output, omittingEmptySubsequences: false)[...]
        let now = lines.first.flatMap { Int($0) }
        if now != nil { lines = lines.dropFirst() }
        var stats: [String: (key: String, newest: Int)] = [:]
        var paths: [String] = []
        for line in lines {
            let fields = line.split(separator: " ", maxSplits: 4, omittingEmptySubsequences: false)
            guard fields.count == 5, UInt64(fields[0]) != nil, let mtime = Int(fields[1]), let ctime = Int(fields[2]),
                  UInt64(fields[3]) != nil, fields[4].hasPrefix("./") else { continue }
            let path = String(fields[4].dropFirst(2))
            guard RemoteSyncRules.isSafeRelativePath(path) else { continue }
            stats[path] = (fields[0...3].joined(separator: " "), max(mtime, ctime))
            paths.append(path)
        }
        return (now, stats, paths)
    }

    static func parseProbe(_ output: String) -> [String: RemoteFileState] {
        var states: [String: RemoteFileState] = [:]
        for line in splitLF(output) {
            if line.hasPrefix("A/") {
                states[String(line.dropFirst(2))] = .absent
            } else if line.hasPrefix("E/") {
                states[String(line.dropFirst(2))] = .unavailable
            } else if line.hasPrefix("H"), line.count > 66, line.dropFirst(65).first == "/" {
                let hash = line.dropFirst().prefix(64)
                guard hash.allSatisfy(\.isHexDigit) else { continue }
                states[String(line.dropFirst(66))] = .file(hash.lowercased())
            }
        }
        return states
    }

    static var createDirectory: String {
        #"cd -- "$1" || exit 3; "# + ancestry
            + #"; p=$2; a "$p" || [ $? = 2 ] || { printf 'BAD\n'; exit 1; }; [ -e "$p" ] || [ -L "$p" ] && { printf 'EXISTS\n'; exit 2; }; mkdir -p -- "$p" || exit 1; printf 'OK\n'"#
    }

    static var moveItem: String {
        #"cd -- "$1" || exit 3; "# + ancestry
            + #"; s=$2; d=$3; o=$4; a "$s" || { printf 'BAD\n'; exit 1; }; [ -e "$s" ] && [ ! -L "$s" ] || { printf 'MISSING\n'; exit 4; }; a "$d" || [ $? = 2 ] || { printf 'BAD\n'; exit 1; }; case $d in */*) mkdir -p -- "${d%/*}" || exit 1 ;; esac; if [ -e "$d" ] || [ -L "$d" ]; then if [ "$s" -ef "$d" ]; then :; elif [ "$o" = 1 ] && [ ! -d "$d" ] && [ ! -L "$d" ] && [ ! -d "$s" ]; then :; else printf 'EXISTS\n'; exit 2; fi; fi; mv -- "$s" "$d" || exit 1; printf 'OK\n'"#
    }

    static var copyItem: String {
        #"cd -- "$1" || exit 3; "# + ancestry
            + #"; s=$2; d=$3; a "$s" || { printf 'BAD\n'; exit 1; }; [ -e "$s" ] && [ ! -L "$s" ] || { printf 'MISSING\n'; exit 4; }; a "$d" || [ $? = 2 ] || { printf 'BAD\n'; exit 1; }; [ -e "$d" ] || [ -L "$d" ] && { printf 'EXISTS\n'; exit 2; }; case $d in */*) mkdir -p -- "${d%/*}" || exit 1 ;; esac; cp -Rp -- "$s" "$d" || exit 1; printf 'OK\n'"#
    }

    /// Build → Clean on the device: `$1` is the remote root and stdin lists
    /// relative paths. A path ending in `/` is a folder, removed with its
    /// contents; any other path must be a regular file. Links, and paths
    /// behind a link or a missing folder (`a`), are left alone. A path that
    /// is still there after removal, or that lies under a real folder that
    /// cannot be searched (`u`, reached before any link), is printed as
    /// `F/<path>`.
    static var removeBuildOutputs: String {
        #"cd -- "$1" || exit 3; "# + ancestry
            + #"; u() { q=.; z=$1; while :; do case $z in */*) q=$q/${z%%/*}; z=${z#*/} ;; *) return 1 ;; esac; [ -L "$q" ] && return 1; [ -d "$q" ] || return 1; [ -x "$q" ] || return 0; done; }"#
            + #"; while IFS= read -r p; do case $p in /*|..|../*|*/..|*/../*) ;; */) d=${p%/}; if a "$d"; then if [ -d "$d" ] && [ ! -L "$d" ]; then rm -rf -- "$d"; [ -e "$d" ] && printf 'F/%s\n' "$p"; fi; elif u "$d"; then printf 'F/%s\n' "$p"; fi ;; *) if a "$p"; then if [ -f "$p" ] && [ ! -L "$p" ]; then rm -f -- "$p"; [ -e "$p" ] && printf 'F/%s\n' "$p"; fi; elif u "$p"; then printf 'F/%s\n' "$p"; fi ;; esac; done; exit 0"#
    }

    /// The `F/` lines of `removeBuildOutputs`: the paths it could not remove.
    static func parseRemovalFailures(_ output: String) -> [String] {
        splitLF(output).filter { $0.hasPrefix("F/") }.map { String($0.dropFirst(2)) }
    }

    static var entriesExist: String {
        #"cd -- "$1" || exit 3; while IFS= read -r p; do if [ -e "$p" ] || [ -L "$p" ]; then printf 'E/%s\n' "$p"; fi; done"#
    }

    static func parseEntriesExist(_ output: String) -> Set<String> {
        var found: Set<String> = []
        for line in splitLF(output) where line.hasPrefix("E/") {
            let path = String(line.dropFirst(2))
            if RemoteSyncRules.isSafeRelativePath(path) { found.insert(path) }
        }
        return found
    }
}

/// One remote directory listing for the folder browser.
public struct RemoteDirectoryListing: Equatable, Sendable {
    public let path: String
    public let folders: [String]
    public let files: [String]

    static func parse(_ output: String) -> RemoteDirectoryListing? {
        var lines = RemoteScripts.splitLF(output, omittingEmptySubsequences: false)
        guard let path = lines.first, path.hasPrefix("/") else { return nil }
        lines.removeFirst()
        var folders: [String] = [], files: [String] = []
        for line in lines where line.count > 2 {
            let name = String(line.dropFirst(2))
            if line.hasPrefix("D/") { folders.append(name) } else if line.hasPrefix("F/") { files.append(name) }
        }
        let order: (String, String) -> Bool = { $0.localizedStandardCompare($1) == .orderedAscending }
        return RemoteDirectoryListing(path: path, folders: folders.sorted(by: order), files: files.sorted(by: order))
    }
}

extension SSHClient {
    /// Lists `path` on the remote; empty or `~` means the home directory,
    /// `~/x` is relative to it. The path is taken as is: a folder name may
    /// start or end with a space (R11M-33); the caller trims typed text.
    public func listDirectory(_ path: String) async throws -> RemoteDirectoryListing {
        var target = path
        if target == "~" { target = "" } else if target.hasPrefix("~/") { target.removeFirst(2) }
        let result = try await run(RemoteScripts.listDirectory, arguments: [target])
        guard result.status == 0, let listing = RemoteDirectoryListing.parse(result.stdoutText) else {
            throw SSHError.remote(status: result.status, message: "\(path) is not a readable folder on \(connection.name).")
        }
        return listing
    }

    /// The login-shell path of `tool` on the remote, or nil.
    public func which(_ tool: String) async throws -> String? {
        let result = try await runAfterLogin(#"command -v "$1""#, arguments: [tool], in: ".")
        let path = result.stdoutText.trimmingCharacters(in: .whitespacesAndNewlines)
        return result.status == 0 && !path.isEmpty ? RemoteScripts.splitLF(path).last : nil
    }
}

/// Keeps one mirror and its remote folder in step. Pull brings remote
/// changes down without touching files edited locally since the last sync;
/// push uploads local edits only where the remote is still what was last
/// synced. Anything changed on both sides is reported, never overwritten.
public actor RemoteSync {
    /// Immutable and Sendable — explicitly nonisolated so other modules
    /// (the app targets `Mac/`) can read them synchronously; inside the
    /// module `let` already is.
    public nonisolated let mirror: RemoteMirror
    public nonisolated var client: SSHClient {
        clientBox.lock.lock()
        defer { clientBox.lock.unlock() }
        return clientBox.client
    }
    /// R11M-21: `shared(for:)` swaps the client when the connection was
    /// added again with other details (another key), keeping this engine.
    private final class ClientBox: @unchecked Sendable {
        let lock = NSLock()
        var client: SSHClient
        init(_ client: SSHClient) { self.client = client }
    }
    private nonisolated let clientBox: ClientBox
    private let gate: (any MirrorWriteGate)?
    private var manifest: [String: String]
    /// Paths changed on both sides, kept here so every window sharing the
    /// engine sees one list, and entries leave it once the sides agree.
    /// Each holds what the device had when the conflict was last reported
    /// (`.unavailable`: not known), so settling it never replaces a device
    /// edit made after the user chose.
    private var conflicts: [String: RemoteFileState] = [:]
    /// R21D-14: replaced files of a drop that broke off, with their baseline. The device may hold the
    /// dropped text or still that baseline, so an upload checks against it as always, but `pull` keeps
    /// it only for a file the device did not touch, and `manifest.json` leaves it out.
    /// shortcut: after a relaunch such a file has no baseline and is asked about even if the device
    /// never changed; save this map if users report it.
    private var uncertain: [String: String] = [:]
    /// Local hash cache keyed by the file's stamp (inode, size, mtime,
    /// ctime) so a push does not re-hash every file in the mirror.
    private var localCache: [String: (stamp: String, hash: String)] = [:] { didSet { cachesChanged = true } }
    /// Device path → (stat key, hash) from the last pull, trusted only
    /// while size, mtime, ctime and inode all still match.
    private var remoteStats: [String: (key: String, hash: String)] = [:] { didSet { cachesChanged = true } }
    /// Both caches live in `hash-cache.json` beside the manifest, so a new
    /// engine (the next app launch) does not read and hash every file again;
    /// `knownDeviceDirs` is kept there too. `replacedOutputs` lives in its own
    /// file (`replaced-outputs.json`) written before `manifest.json` (R14M-34).
    private var cachesChanged = false
    /// Canonical directory prefix → exact UTF-8 spelling on the device, so
    /// a normalized mirror name (e.g. NFD on macOS) translates back to the
    /// byte-exact folder on a byte-sensitive device before any remote call.
    /// Only folders the device had: a pull removes an empty one from the
    /// mirror once it is gone there (R12M-36).
    private var knownDeviceDirs: [String: String] = [:]
    /// The names `devicePath` translates to, as of the last finished
    /// operation, for callers that do not wait for the engine (R12M-14).
    private final class DeviceNames: @unchecked Sendable {
        private let lock = NSLock()
        private var files: [String: String] = [:]
        private var directories: [String: String] = [:]
        func publish(files: [String: String], directories: [String: String]) {
            lock.lock()
            defer { lock.unlock() }
            (self.files, self.directories) = (files, directories)
        }
        func spelling(of path: String) -> String {
            lock.lock()
            defer { lock.unlock() }
            if let index = files.index(forKey: path) { return files.keys[index] }
            return RemoteSync.spelling(of: path, directories: directories)
        }
    }
    private nonisolated let deviceNames = DeviceNames()
    /// Whether a pull already gave the mirror the device's spelling of its
    /// names (`takeDeviceSpelling`).
    private var namesChecked = false
    /// R12M-37 / R14M-34: an output here that a device build replaced, and the
    /// hash of the one it placed. A failed build puts the first back; that copy
    /// stands for the device's and is no edit to upload or to conflict.
    /// Persisted in `replaced-outputs.json` before `manifest.json`.
    private struct ReplacedOutput: Codable {
        var before: String
        var placed: String
    }
    private var replacedOutputs: [String: ReplacedOutput] = [:]
    /// R18M-09: the hash of each output `fetch` placed. While the file here still has it, it is only an
    /// earlier build's output: after a rename of main.tex to Main.tex the new Main.pdf may replace main.pdf.
    private var fetchedOutputs: [String: String] = [:] { didSet { cachesChanged = true } }

    private static func isRestorableOutput(_ path: String) -> Bool {
        path.hasSuffix(".pdf") || isSourceMap(path)
    }
    private static func isSourceMap(_ path: String) -> Bool {
        path.hasSuffix(".synctex") || path.hasSuffix(".synctex.gz")
    }
    /// R11M-34: files deleted here that Keep Mine kept deleted, with the
    /// device copy taken as the baseline then; pull leaves them deleted
    /// while the device still holds that copy.
    /// shortcut: held for this run of the app; a relaunch restores them.
    /// Save it beside the manifest if users report it.
    private var keptDeletions: [String: String] = [:]
    /// R11M-11: the mirror's volume folds letter case (APFS by default),
    /// and the device paths it cannot hold apart (`caseClashes`), refreshed
    /// by each pull. Sync leaves both sides of those as they are.
    private let foldsCase: Bool
    private var caseClashes: Set<String> = []
    /// A device file changed less than this many seconds before the pull
    /// read the device clock can change again within the same timestamp
    /// tick, so its stat is not trusted to stand for its bytes (the
    /// racy-clean rule).
    private static let racySeconds = 2
    /// Pull/push/fetch/resolve run one at a time — they read and write the
    /// manifest and the staging area across suspension points.
    private var busy = false
    private var waiters: [CheckedContinuation<Void, Never>] = []

    private func acquire() async {
        if busy {
            await withCheckedContinuation { waiters.append($0) }
        } else {
            busy = true
        }
    }

    private func release() {
        if waiters.isEmpty { busy = false } else { waiters.removeFirst().resume() }
    }

    public init(mirror: RemoteMirror, client: SSHClient, gate: (any MirrorWriteGate)? = nil) {
        self.init(mirror: mirror, client: client, gate: gate, foldsCase: Self.foldsCase(mirror.directory))
    }

    init(mirror: RemoteMirror, client: SSHClient, gate: (any MirrorWriteGate)? = nil, foldsCase: Bool) {
        self.mirror = mirror
        clientBox = ClientBox(client)
        self.gate = gate
        self.foldsCase = foldsCase
        manifest = (try? Data(contentsOf: mirror.manifestURL))
            .flatMap { try? JSONDecoder().decode([String: String].self, from: $0) } ?? [:]
        for path in manifest.keys {
            Self.recordDeviceDirs(of: path, into: &knownDeviceDirs)
        }
        var cacheInfo = stat()
        let hashCachePresent = lstat(mirror.hashCacheURL.path, &cacheInfo) == 0 || errno != ENOENT
        let decodedCache: HashCache? = hashCachePresent
            ? (try? Data(contentsOf: mirror.hashCacheURL)).flatMap { try? JSONDecoder().decode(HashCache.self, from: $0) }
            : nil
        if let cache = decodedCache {
            localCache = cache.local.mapValues { ($0.stamp, $0.hash) }
            remoteStats = cache.device.mapValues { ($0.stamp, $0.hash) }
            fetchedOutputs = cache.fetched ?? [:]
            for directory in cache.directories ?? [] { Self.recordDeviceDirs(of: directory + "/.", into: &knownDeviceDirs) }
        }
        var replacedInfo = stat()
        let replacedPresent = lstat(mirror.replacedOutputsURL.path, &replacedInfo) == 0 || errno != ENOENT
        if replacedPresent {
            if let data = try? Data(contentsOf: mirror.replacedOutputsURL),
               let decoded = try? JSONDecoder().decode([String: ReplacedOutput].self, from: data) {
                replacedOutputs = decoded
            } else {
                // R14M-34: without a readable rollback record a differing PDF
                // needs conflict resolution, never an automatic upload.
                manifest = manifest.filter { !Self.isRestorableOutput($0.key) }
                replacedOutputs = [:]
            }
        } else if let cache = decodedCache {
            replacedOutputs = cache.replaced ?? [:]
        } else if hashCachePresent {
            // Legacy mirror whose `hash-cache.json` held `replaced` and is now
            // unreadable: drop restorable outputs so Save cannot overwrite.
            manifest = manifest.filter { !Self.isRestorableOutput($0.key) }
            replacedOutputs = [:]
        }
        let loadedManifest = manifest
        replacedOutputs = replacedOutputs.filter { loadedManifest[$0.key] == $0.value.placed }
        cachesChanged = false
        deviceNames.publish(files: manifest, directories: knownDeviceDirs)
    }

    /// `hash-cache.json`: the hashes of `localCache` and `remoteStats` with
    /// the stamps they were read under. Each entry proves itself — it is
    /// used only while the file still shows that stamp — so the file needs
    /// no consistency with the manifest.
    private struct HashCache: Codable {
        struct Entry: Codable {
            var stamp: String
            var hash: String
        }
        var local: [String: Entry]
        var device: [String: Entry]
        /// Absent in a file an older version wrote.
        var directories: [String]?
        var replaced: [String: ReplacedOutput]?
        /// `fetchedOutputs`.
        var fetched: [String: String]?
    }

    private static func recordDeviceDirs(of path: String, into map: inout [String: String]) {
        let components = path.split(separator: "/")
        guard components.count > 1 else { return }
        var prefix = ""
        for component in components.dropLast() {
            prefix = prefix.isEmpty ? String(component) : prefix + "/" + String(component)
            if map.index(forKey: prefix) == nil {
                map[prefix] = prefix
            }
        }
    }

    private func recordDevicePath(_ path: String) {
        Self.recordDeviceDirs(of: path, into: &knownDeviceDirs)
    }

    private func devicePath(for path: String) -> String {
        if let idx = manifest.index(forKey: path) { return manifest.keys[idx] }
        if let idx = remoteStats.index(forKey: path) { return remoteStats.keys[idx] }
        if let idx = conflicts.index(forKey: path) { return conflicts.keys[idx] }
        return Self.spelling(of: path, directories: knownDeviceDirs)
    }

    /// `path` with the longest folder in `directories` it is or lies in as
    /// the device spells that folder.
    private static func spelling(of path: String, directories: [String: String]) -> String {
        let components = path.split(separator: "/").map(String.init)
        for end in stride(from: components.count, through: 1, by: -1) {
            let prefix = components[0..<end].joined(separator: "/")
            if let exact = directories[prefix] {
                return ([exact] + components[end...]).joined(separator: "/")
            }
        }
        return path
    }

    /// A mirror-relative path as the device spells it: the mirror may hold
    /// the same name in another Unicode normalization (R12M-14).
    nonisolated func deviceSpelling(of path: String) -> String {
        deviceNames.spelling(of: path)
    }

    private final class Registry: @unchecked Sendable {
        let lock = NSLock()
        var engines: [String: RemoteSync] = [:]
    }
    private static let registry = Registry()

    /// The one engine for `mirror` in this process: windows showing the
    /// same remote folder share its manifest, staging area and ordering.
    public static func shared(for mirror: RemoteMirror, gate: (any MirrorWriteGate)? = nil) -> RemoteSync {
        let key = mirror.directory.standardizedFileURL.path
        registry.lock.lock()
        defer { registry.lock.unlock() }
        if let engine = registry.engines[key] {
            engine.rebind(to: mirror.project.connection)
            return engine
        }
        let engine = RemoteSync(mirror: mirror, client: SSHClient(connection: mirror.project.connection), gate: gate)
        registry.engines[key] = engine
        return engine
    }

    /// Takes `connection` unless its ssh settings are those in use (its
    /// saved `id` does not count).
    private nonisolated func rebind(to connection: SSHConnection) {
        clientBox.lock.lock()
        defer { clientBox.lock.unlock() }
        let old = clientBox.client
        let current = old.connection
        guard current.name != connection.name || current.destination != connection.destination
                || current.user != connection.user || current.port != connection.port
                || current.identityFile != connection.identityFile else { return }
        clientBox.client = SSHClient(connection: connection, sshExecutable: old.sshExecutable,
                                     controlDirectory: old.controlDirectory, extraArguments: old.extraArguments)
    }

    private var remoteRoot: String { mirror.project.remoteRoot }
    private var deviceName: String { mirror.project.connection.name }

    /// Orders one Git command with this mirror's transfers and conflict
    /// resolution. The queue is shared by windows using the same engine.
    /// External Git processes and separate commands in a transaction need
    /// the additional coordination described in GIT_WORKFLOW.md.
    public func runGit(
        _ arguments: [String],
        in remoteDirectory: String,
        timeout: TimeInterval? = SSHClient.defaultCommandTimeout,
        maxStdoutBytes: Int? = nil
    ) async throws -> SSHCommandResult {
        guard !Task.isCancelled else { throw SSHError.cancelled }
        await acquire()
        defer { release() }
        guard !Task.isCancelled else { throw SSHError.cancelled }
        return try await client.runGit(arguments, in: remoteDirectory, timeout: timeout, maxStdoutBytes: maxStdoutBytes)
    }

    /// `SSHClient.readGitState` in the same order as `runGit`: one queue
    /// turn and one ssh call for a whole Git pane refresh.
    public func readGitState(in remoteDirectory: String) async throws -> [SSHCommandResult] {
        guard !Task.isCancelled else { throw SSHError.cancelled }
        await acquire()
        defer { release() }
        guard !Task.isCancelled else { throw SSHError.cancelled }
        return try await client.readGitState(in: remoteDirectory)
    }

    /// Remote → local.
    @discardableResult
    public func pull() async throws -> SyncReport {
        await acquire()
        defer { release() }
        // Excluded subtrees (`.pitex-live`, `.git`…) can sit in a manifest
        // or conflict list written before the rule existed: planning must
        // not delete, upload or conflict with them.
        manifest = manifest.filter { !RemoteSyncRules.isExcludedPath($0.key) }
        conflicts = conflicts.filter { !RemoteSyncRules.isExcludedPath($0.key) }
        // Only the first pull renames: it runs before the app lists the
        // folder, and later the open documents hold the names.
        let checksNames = !namesChecked
        namesChecked = true
        // A push or a build can have made folders there since the last listing.
        for path in manifest.keys { recordDevicePath(path) }
        let previousDirectories = Array(knownDeviceDirs.values)
        let (remote, listed, remoteDirectories, deviceDirs, nextStats) = try await remoteHashes()
        let folds = foldsCase
        caseClashes = RemoteSyncRules.caseClashes(listed + remoteDirectories.map { $0 + "/" }, foldsCase: folds)
        conflicts = conflicts.filter { !RemoteSyncRules.isCaseClash($0.key, caseClashes, foldsCase: folds) }
        // A name that changed only its Unicode form on the device is the same
        // key, and a Dictionary keeps the bytes it has: take the device's (R12M-14).
        let names = Set(listed)
        func respelled<Value>(_ map: [String: Value]) -> [String: Value] {
            Dictionary(map.map { path, value in
                guard !path.utf8.allSatisfy({ $0 < 0x80 }), !RemoteSyncRules.isCaseClash(path, caseClashes, foldsCase: folds) else { return (path, value) }
                return (names.firstIndex(of: path).map { names[$0] } ?? Self.spelling(of: path, directories: deviceDirs), value)
            }, uniquingKeysWith: { first, _ in first })
        }
        // The device took a drop that broke off, or changed the file since: the old text put back
        // here may be the last copy, so without a baseline it is asked about, not replaced.
        for path in uncertain.keys where remote[path] != manifest[path] { manifest[path] = nil }
        uncertain = [:]
        manifest = respelled(manifest)
        conflicts = respelled(conflicts)
        var local: [String: String] = [:]
        for path in Set(remote.keys).union(manifest.keys).union(conflicts.keys) {
            if let hash = localHash(path) { local[path] = hash }
        }
        // R14M-33: on a case-folding volume, reconcile single-file case-only
        // device renames as one logical file before planning.
        let caseRenames = Self.detectCaseRenames(
            remote: remote, manifest: manifest, caseClashes: caseClashes, foldsCase: folds
        ) { old, new in
            guard let oldURL = self.containedURL(old, create: false),
                  let newURL = self.containedURL(new, create: false) else { return false }
            return self.isRegularFile(oldURL) && self.isSameFile(oldURL, newURL)
        }
        // R15M-27: folder-only case renames (where no file kept its name).
        let folderCaseRenames = Self.detectFolderCaseRenames(
            previousDirectories: previousDirectories,
            remoteDirectories: Array(deviceDirs.values),
            caseClashes: caseClashes,
            foldsCase: folds
        )
        var plannedManifest = manifest
        for (old, new) in caseRenames {
            plannedManifest[new] = plannedManifest.removeValue(forKey: old)
            // R15M-51: inherit `local[old]` (which reflects `replacedOutputs[old]`)
            // before planning so a rolled-back output renamed on the device does
            // not look locally edited.
            if let oldLocal = local[old] { local[new] = oldLocal }
        }
        var plan = SyncPlanner.pull(remote: remote, manifest: plannedManifest, local: local)
        keptDeletions = keptDeletions.filter { local[$0.key] == nil && plannedManifest[$0.key] == $0.value }
        // `local` also leaves out what sync cannot hash (a link, a folder):
        // a missing copy is restored only where nothing took its place.
        plan.download.removeAll { path in
            local[path] == nil && remote[path] == plannedManifest[path]
                && (keptDeletions[path] != nil || !isMissingLocally(path))
        }
        // A source map is generated, and `fetch` removes one that a build no longer writes but keeps
        // its baseline: a map the device makes later is taken, not a conflict with a deletion here.
        let newMaps = plan.conflicts.filter { path in
            local[path] == nil && remote[path] != nil && Self.isSourceMap(path) && isMissingLocally(path)
        }
        plan.conflicts.removeAll(where: newMaps.contains)
        plan.download += newMaps
        // R11M-11: neither of two device paths that share one local name is
        // written here or deleted.
        let clashes = caseClashes
        let clashing: (String) -> Bool = { RemoteSyncRules.isCaseClash($0, clashes, foldsCase: folds) }
        plan.download.removeAll(where: clashing)
        plan.delete.removeAll(where: clashing)
        plan.conflicts.removeAll(where: clashing)
        plan.adopt = plan.adopt.filter { !clashing($0.key) }
        var report = SyncReport()
        // Sides that agree again (even back on the old baseline) are settled.
        for path in conflicts.keys where local[path] == remote[path] { conflicts[path] = nil }
        for path in plan.conflicts where remote[path] != nil {
            conflicts[path] = remote[path].map(RemoteFileState.file)
        }
        let clashingEmptyDirs = remoteDirectories.filter { dir in
            guard clashing(dir) else { return false }
            let prefix = Array((dir + "/").utf8)
            return !remote.keys.contains { $0.utf8.starts(with: prefix) }
        }
        report.caseClashes = Array(Set(remote.keys.filter(clashing) + clashingEmptyDirs)).sorted()
        defer { try? FileManager.default.removeItem(at: mirror.stagingURL) }
        let staged = plan.download.isEmpty ? [:] : try await download(plan.download)
        // Missing from the listing is not proof of deletion (too large,
        // unreadable directory, symlink…): only a confirmed absence deletes
        // or creates a delete/edit conflict.
        // A reported conflict without a baseline is in no plan: ask about it here, or
        // Keep Mine is refused for good once the device deletes its file.
        let missingConflicts = plan.conflicts.filter { remote[$0] == nil }
            + conflicts.keys.filter { remote[$0] == nil && plannedManifest[$0] == nil }
        // R12M-36: a folder the device had that its listing lacks now goes
        // here too, once the device confirms that it is gone.
        let listedDirectories = Set(deviceDirs.values.map { Array($0.utf8) })
        let missingDirectories = previousDirectories.filter { path in
            !listedDirectories.contains(Array(path.utf8)) && !RemoteSyncRules.isCaseClash(path, clashes, foldsCase: folds)
                && containedURL(path, create: false).map { Self.entryType($0) == S_IFDIR } ?? false
        }
        let toProbe = Array(Set(plan.delete + missingConflicts + missingDirectories)).sorted()
        let probed = toProbe.isEmpty ? [:] : try await probe(toProbe)
        let gone = plan.delete.filter { probed[$0] == .absent }.sorted()
        for path in missingConflicts {
            switch probed[path] {
            case .absent:
                conflicts[path] = .absent
            case let .file(hash):
                if local[path] != hash { conflicts[path] = .file(hash) }
            case .unavailable, nil:
                break
            }
        }
        var updatedDeviceDirs = deviceDirs
        for path in missingDirectories where probed[path] != .absent { updatedDeviceDirs[path] = path }
        let deviceNamed = checksNames
            ? (Array(remote.keys) + remoteDirectories).filter { !RemoteSyncRules.isCaseClash($0, clashes, foldsCase: folds) } : []
        var failed: [String] = []
        try await commitLocally {
            // R15M-59: commit remote directory & stat caches only once the
            // pull reaches local commit, so a failed download/probe never
            // drops deleted empty directories from `knownDeviceDirs`.
            let statsUnchanged = nextStats.count == remoteStats.count && nextStats.allSatisfy { path, entry in
                guard let index = remoteStats.index(forKey: path) else { return false }
                let known = remoteStats[index]
                return known.key.utf8.elementsEqual(path.utf8) && known.value.key == entry.key && known.value.hash == entry.hash
            }
            if !statsUnchanged { remoteStats = nextStats }
            if updatedDeviceDirs != knownDeviceDirs { cachesChanged = true }
            knownDeviceDirs = updatedDeviceDirs
            takeDeviceSpelling(of: deviceNamed)
            var failedCaseRenames: Set<String> = []
            var renamedFolders: Set<String> = []
            for (old, new) in folderCaseRenames {
                if !renameFoldersToDeviceCase(from: old + "/.", to: new + "/.", renamed: &renamedFolders) {
                    failed.append(new)
                }
            }
            for (old, new) in caseRenames {
                guard renameFoldersToDeviceCase(from: old, to: new, renamed: &renamedFolders) else {
                    failed.append(new)
                    failedCaseRenames.insert(new)
                    continue
                }
                let oldComponents = old.split(separator: "/").map(String.init)
                let newComponents = new.split(separator: "/").map(String.init)
                if let oldLeaf = oldComponents.last, let newLeaf = newComponents.last, oldLeaf != newLeaf {
                    let parentPath = newComponents.dropLast().joined(separator: "/")
                    let currentOldPath = parentPath.isEmpty ? oldLeaf : parentPath + "/" + oldLeaf
                    guard let oldURL = containedURL(currentOldPath, create: false),
                          let newURL = containedURL(new, create: false) else {
                        failed.append(new)
                        failedCaseRenames.insert(new)
                        continue
                    }
                    if isSameFile(oldURL, newURL), !Self.renameCase(from: oldURL, to: newURL) {
                        failed.append(new)
                        failedCaseRenames.insert(new)
                        continue
                    }
                }
                manifest[new] = manifest.removeValue(forKey: old)
                localCache[old] = nil
                localCache[new] = nil
                if let moved = replacedOutputs.removeValue(forKey: old) { replacedOutputs[new] = moved }
                if let kept = keptDeletions.removeValue(forKey: old) { keptDeletions[new] = kept }
                conflicts[old] = nil
            }
            for (path, hash) in plan.adopt where !failedCaseRenames.contains(path) {
                manifest[path] = hash
                conflicts[path] = nil
            }
            var placedFolded: Set<String> = []
            for path in plan.download {
                guard !failedCaseRenames.contains(path) else { continue }
                // R14M-31: a missing or torn staged file must fail the pull and
                // clear `remoteStats[path]` so the next pull retries it.
                guard let file = staged[path] else {
                    remoteStats[path] = nil
                    failed.append(path)
                    continue
                }
                guard file.hash == remote[path] else {
                    remoteStats[path] = nil
                    failed.append(path)
                    continue
                }
                // Re-check under the gate: an edit saved while the download
                // ran makes this a conflict instead of a loss. The bytes are
                // rehashed: an edit can keep the cached size and mtime.
                localCache[path] = nil
                guard localHash(path) == local[path] else {
                    conflicts[path] = .file(file.hash)
                    continue
                }
                // R6M-43: a file on the device replaced by a folder of the same
                // name leaves a stale local regular file blocking its parent.
                // Remove it only when the manifest proves it is untouched here.
                removeUntouchedBlockingAncestors(of: path, report: &report)
                if local[path] == nil, let url = containedURL(path, create: false) {
                    // No hash here can also be a file this Mac may not read, or a link made here: keep it.
                    if let type = Self.entryType(url), type != S_IFDIR {
                        conflicts[path] = .file(file.hash)
                        continue
                    }
                    // The device has a file where a synced folder was.
                    if Self.entryType(url) == S_IFDIR { removeUntouchedFolder(path, known: previousDirectories, report: &report) }
                }
                do { try place(file.url, at: path, hash: file.hash) } catch { failed.append(path); continue }
                if folds { placedFolded.insert(path.foldedFileName) }
                manifest[path] = file.hash
                conflicts[path] = nil
                report.downloaded.append(path)
            }
            lazy var remoteByFold = Dictionary(remote.keys.map { ($0.foldedFileName, $0) }, uniquingKeysWith: { first, _ in first })
            for path in gone {
                // R15M-26: if `plan.download` just placed a file at the same
                // folded path on a case-folding volume, skip touching disk and
                // drop only the stale manifest key.
                if !(folds && placedFolded.contains(path.foldedFileName)),
                   let url = containedURL(path, create: false), itemExists(url) {
                    localCache[path] = nil
                    guard isRegularFile(url), localHash(path) == manifest[path] else { conflicts[path] = .absent; continue }
                    // A case-only rename on the device: on a case-insensitive
                    // mirror the new spelling is this same file, so rename it.
                    if let kept = remoteByFold[path.foldedFileName],
                       let keptURL = containedURL(kept, create: false), isSameFile(url, keptURL) {
                        guard renameFoldersToDeviceCase(from: path, to: kept, renamed: &renamedFolders),
                              Self.renameCase(from: url, to: keptURL) else { failed.append(path); continue }
                    } else {
                        guard unlink(url.path) == 0 else { failed.append(path); continue }
                    }
                }
                manifest[path] = nil
                localCache[path] = nil
                conflicts[path] = nil
                report.deleted.append(path)
            }
            // Deepest first, before the listed ones are made (a case-only
            // rename); rmdir(2) leaves one that holds anything here.
            for directory in missingDirectories.sorted().reversed()
                where probed[directory] == .absent && !(folds && renamedFolders.contains(directory.foldedFileName)) {
                if let url = containedURL(directory, create: false), rmdir(url.path) == 0 {
                    report.removedDirectories.append(directory)
                }
            }
            // R11M-32 / R14M-31 / R15M-53: an empty device folder shows in the
            // workspace too; a local untouched synced file at that path is
            // replaced just like R6M-43, while any other non-directory fails.
            for directory in remoteDirectories where !RemoteSyncRules.isCaseClash(directory, clashes, foldsCase: folds) {
                removeUntouchedBlockingAncestors(of: directory, report: &report)
                guard let url = containedURL(directory, create: true) else {
                    failed.append(directory)
                    continue
                }
                if let type = Self.entryType(url) {
                    if type == S_IFDIR { continue }
                    if type == S_IFREG, removeUntouchedSyncedFile(directory, at: url, report: &report) {
                        // Fall through to create the directory.
                    } else {
                        failed.append(directory)
                        continue
                    }
                }
                if Self.makeFolder(directory, in: url.deletingLastPathComponent()) {
                    report.createdDirectories.append(directory)
                } else {
                    failed.append(directory)
                }
            }
            try saveManifest()
        }
        report.conflicts = conflicts.keys.sorted()
        if !failed.isEmpty {
            throw SSHError.remote(status: -1, message: "Could not update \(failed.joined(separator: ", ")) in the local copy.")
        }
        return report
    }

    /// Local → remote. Each changed file replaces the remote copy only if
    /// that is still what the manifest recorded, checked on the device at
    /// the moment of the move; otherwise it is a conflict. `paths` limits
    /// the upload to what one edit wrote; other pending changes stay local.
    @discardableResult
    public func push(only paths: Set<String>? = nil) async throws -> SyncReport {
        await acquire()
        defer { release() }
        // See pull(): excluded subtrees never enter ordinary planning.
        manifest = manifest.filter { !RemoteSyncRules.isExcludedPath($0.key) }
        conflicts = conflicts.filter { !RemoteSyncRules.isExcludedPath($0.key) }
        let filterPaths = paths.map { Set($0.map(devicePath(for:))) }
        let current = filterPaths.map(localHashes(only:)) ?? localHashes()
        // The device says whether it took a drop that broke off. An output that a failed build put
        // back is no text to send (`replacedOutputs`).
        let edited = current.filter {
            manifest[$0.key] != $0.value || (uncertain[$0.key] != nil && replacedOutputs[$0.key] == nil)
        }.keys.sorted()
        let changed = edited.filter { !RemoteSyncRules.isCaseClash($0, caseClashes, foldsCase: foldsCase) }
        let clashed = edited.filter { RemoteSyncRules.isCaseClash($0, caseClashes, foldsCase: foldsCase) }
        var report = SyncReport()
        report.conflicts = conflicts.keys.sorted()
        guard !changed.isEmpty else {
            if let path = clashed.first { throw caseClashError(path) }
            return report
        }
        let outcomes = try await upload(changed, expected: manifest)
        var failed: [String] = [], unsupported: [String] = [], found: [String] = []
        for path in changed {
            switch outcomes[path] {
            case let .stored(hash, replaced)?:
                manifest[path] = hash
                uncertain[path] = nil
                conflicts[path] = nil
                replacedOutputs[path] = nil
                if replaced { report.uploaded.append(path) }
            case .conflict?:
                found.append(path)
            case .failed?:
                failed.append(path)
            case .unsupported?:
                unsupported.append(path)
            case nil:
                // Vanished or became unreadable since the scan.
                failed.append(path)
            }
        }
        // The device's refusal does not say what it holds: ask now, while
        // the conflict is being reported. Non-regular/unreadable entries
        // (`.unavailable`: symlinks, directories, FIFOs) cannot be settled
        // by Keep Mine or Take Remote, so report them as upload failures
        // instead of wedging `conflicts`.
        let seen = found.isEmpty ? [:] : ((try? await probe(found)) ?? [:])
        for path in found {
            if let state = seen[path], state != .unavailable {
                conflicts[path] = state
            } else {
                failed.append(path)
            }
        }
        report.conflicts = conflicts.keys.sorted()
        try saveManifest()
        if !unsupported.isEmpty {
            throw SSHError.remote(status: -1, message: "Could not upload \(unsupported.joined(separator: ", ")) to \(deviceName): its folder refused a hard link (a filesystem without them, or out of space or quota), and Pitex only replaces files that way.")
        }
        if !failed.isEmpty {
            throw SSHError.remote(status: -1, message: "Could not upload \(failed.joined(separator: ", ")) to \(deviceName).")
        }
        if let path = clashed.first { throw caseClashError(path) }
        return report
    }

    /// Save As must reject a destination the mirror would skip, a case-colliding
    /// spelling on a case-folding volume, or an unpulled remote conflict before
    /// the app overwrites the local copy (R14M-08). The final component can be
    /// a new file.
    public func validateSaveAs(_ path: String, byteCount: Int) async throws {
        var info = stat()
        guard !RemoteSyncRules.isExcludedPath(path), byteCount < RemoteSyncRules.maximumFileSize,
              let url = containedURL(path, create: false),
              lstat(url.path, &info) == 0 ? info.st_mode & S_IFMT == S_IFREG : errno == ENOENT else {
            throw SSHError.remote(status: -1, message: "Cannot save \(path) to \(deviceName). Choose a regular file smaller than 50 MB outside excluded folders.")
        }
        await acquire()
        defer { release() }
        let target = devicePath(for: path)
        try refuseCaseClash(target)
        let known = Array(manifest.keys) + Array(conflicts.keys) + knownDeviceDirs.values.map { $0 + "/" }
        if RemoteSyncRules.isCaseClash(target, RemoteSyncRules.caseClashes(known + [target], foldsCase: foldsCase), foldsCase: foldsCase) {
            throw caseClashError(target)
        }
        try await refuseRemoteCaseClash(target)
        guard conflicts[target] == nil else {
            throw SSHError.remote(status: 2, message: "\(target) changed on \(deviceName). Resolve the conflict before saving.")
        }
        let state = try await probe([target])[target] ?? .unavailable
        switch (manifest[target], state) {
        case let (base?, .file(remoteHash)):
            guard remoteHash == base else {
                throw SSHError.remote(status: 2, message: "\(target) changed on \(deviceName). Pull or resolve the conflict before saving.")
            }
        case (_?, .absent):
            throw SSHError.remote(status: 2, message: "\(target) was removed on \(deviceName). Pull or resolve the conflict before saving.")
        case (nil, .absent):
            break
        case (nil, .file(_)):
            throw SSHError.remote(status: 2, message: "\(target) already exists on \(deviceName). Pull before saving over it.")
        case (_, .unavailable):
            throw SSHError.remote(status: -1, message: "Cannot save \(target) to \(deviceName): \(target) cannot be replaced on \(deviceName).")
        }
    }

    public func verifySavedAs(_ path: String, text: String, report: SyncReport) async throws {
        let target = devicePath(for: path)
        guard !report.conflicts.contains(target) else {
            throw SSHError.remote(status: 2, message: "\(target) changed on \(deviceName). Resolve the conflict before saving.")
        }
        try await verifyUploaded([target: SHA256.hex(Data(text.utf8))])
    }

    /// Confirms that each saved source reached the device. A successful
    /// transfer alone is insufficient when a file disappeared, was skipped,
    /// or changed during upload. This check does not modify either copy.
    public func verifyUploaded(_ expected: [String: String]) async throws {
        guard !expected.isEmpty else { return }
        var normalized: [String: String] = [:]
        normalized.reserveCapacity(expected.count)
        for (path, hash) in expected {
            normalized[devicePath(for: path)] = hash
        }
        let paths = normalized.keys.sorted()
        guard paths.allSatisfy({ RemoteSyncRules.isSafeRelativePath($0) && !RemoteSyncRules.isExcludedPath($0) }) else {
            throw SSHError.remote(status: -1, message: "The saved source contains a path that cannot be uploaded.")
        }
        await acquire()
        defer { release() }
        let states = try await probe(paths)
        let missing = paths.filter { states[$0] != .file(normalized[$0]!) }
        if !missing.isEmpty {
            throw SSHError.remote(status: -1, message: "Remote save verification failed for \(missing.joined(separator: ", ")). The remote files do not contain the saved content.")
        }
    }

    /// Keeps the local draft and accepts the device's content as the
    /// conflict reported it as the baseline for the next explicit Save, so
    /// a device edit made since still conflicts instead of being replaced. Resolving a conflict in the
    /// editor must not upload source files by itself.
    @discardableResult
    public func acceptLocalConflict(_ rawPath: String) async throws -> [String] {
        guard RemoteSyncRules.isSafeRelativePath(rawPath), !RemoteSyncRules.isExcludedPath(rawPath) else {
            throw SSHError.remote(status: -1, message: "The conflicting source contains a path that cannot be uploaded.")
        }
        await acquire()
        defer { release() }
        let path = devicePath(for: rawPath)
        try refuseCaseClash(path)
        let state = try await deviceStateAsReported(path)
        switch state {
        case let .file(hash):
            manifest[path] = hash
            if isMissingLocally(path) { keptDeletions[path] = hash }
        case .absent: manifest[path] = nil
        case .unavailable:
            throw SSHError.remote(status: -1, message: "\(path) cannot be read on \(deviceName).")
        }
        conflicts[path] = nil
        try saveManifest()
        return conflicts.keys.sorted()
    }

    /// Build outputs (PDF, SyncTeX, log…) from the remote, overwriting the
    /// local copies: they are generated, never edited, so no conflict rule.
    /// Missing paths are skipped. Returns each path fetched with the file
    /// it placed there.
    @discardableResult
    public func fetch(_ paths: [String]) async throws -> [String: FileIdentity] {
        await acquire()
        defer { release() }
        let safe = paths.filter(RemoteSyncRules.isSafeRelativePath).map(devicePath(for:))
        guard !safe.isEmpty else { return [:] }
        defer { try? FileManager.default.removeItem(at: mirror.stagingURL) }
        let staged = try await download(safe, allowMissing: true)
        let removed = safe.filter { staged[$0] == nil && Self.isSourceMap($0) }
        let respelled = paths.filter { path in !safe.contains { $0.utf8.elementsEqual(path.utf8) } }
        try await refuseOutputClashes(placing: staged.keys.sorted(), removing: removed, asked: Set(respelled))
        var fetched: [String: FileIdentity] = [:]
        try await commitLocally {
            for path in safe {
                guard let file = staged[path] else {
                    // TeX deletes a companion it no longer writes. A copy left here would map
                    // the new PDF with the old one's lines. The manifest keeps it for the next
                    // pull, so one that a failed build's rollback puts back is not uploaded.
                    if Self.isSourceMap(path),
                       let url = containedURL(path, create: false), isRegularFile(url) {
                        unlink(url.path)
                        localCache[path] = nil
                    }
                    continue
                }
                // Export compares the build's recorder with sources dated by this Mac's clock, not the device's.
                if path.hasSuffix(".fls") { try? FileManager.default.setAttributes([.modificationDate: Date()], ofItemAtPath: file.url.path) }
                // Excluded outputs (`.pitex-live/…`) are mirrored and
                // returned but never recorded — ordinary sync must not
                // track them as synced files.
                let recorded = !RemoteSyncRules.isExcludedPath(path)
                // Only what a build's rollback puts back. shortcut: a copy made
                // here by hand of exactly the PDF this build replaced is not
                // uploaded either, until the next download or upload of the path.
                let before = recorded && Self.isRestorableOutput(path) ? fileHash(path) : nil
                fetched[path] = try place(file.url, at: path, hash: file.hash)
                if recorded {
                    manifest[path] = file.hash
                    fetchedOutputs[path] = file.hash
                }
                if let before, before != file.hash { replacedOutputs[path] = ReplacedOutput(before: before, placed: file.hash) }
                conflicts[path] = nil
            }
            try saveManifest()
        }
        return fetched
    }

    /// Settles a conflict: `keepLocal` uploads this Mac's copy over the
    /// remote one, otherwise the remote copy replaces the local file (or
    /// removes it when the remote file is confirmed gone). Neither side is
    /// overwritten if it changed again after the conflict was reported or
    /// the choice was made (the call throws and the conflict stays). Returns the remaining conflicts.
    @discardableResult
    public func resolve(_ rawPath: String, keepLocal: Bool) async throws -> [String] {
        guard RemoteSyncRules.isSafeRelativePath(rawPath) else { return conflicts.keys.sorted() }
        // The local version the user chose against — taken before queueing
        // behind another transfer, so a save made meanwhile is not lost.
        let initialPath = devicePath(for: rawPath)
        let mine = localHash(initialPath)
        await acquire()
        defer { release() }
        let path = devicePath(for: rawPath)
        try refuseCaseClash(path)
        // Keeping mine replaces only what the device held when the conflict
        // was reported; taking the device's copy takes its newest bytes.
        let state = keepLocal ? try await deviceStateAsReported(path) : try await probe([path])[path] ?? .unavailable
        if state == .unavailable {
            throw SSHError.remote(status: -1, message: "\(path) cannot be read on \(deviceName).")
        }
        if keepLocal {
            if mine == nil {
                // Deleted here. Deletions are not sent to the device, so
                // the device's copy becomes the baseline and stays put;
                // pull keeps it deleted here (`keptDeletions`).
                if case let .file(hash) = state {
                    manifest[path] = hash
                    if isMissingLocally(path) { keptDeletions[path] = hash }
                } else {
                    manifest[path] = nil
                }
            } else {
                var expected: [String: String] = [:]
                if case let .file(hash) = state { expected[path] = hash }
                switch try await upload([path], expected: expected)[path] {
                case let .stored(hash, _)?:
                    manifest[path] = hash
                    replacedOutputs[path] = nil
                case .conflict?:
                    throw SSHError.remote(status: -1, message: "\(path) changed on \(deviceName) again — try again.")
                case .unsupported?:
                    throw SSHError.remote(status: -1, message: "Could not upload \(path) to \(deviceName): its folder refused a hard link (a filesystem without them, or out of space or quota), and Pitex only replaces files that way.")
                case .failed?, nil:
                    throw SSHError.remote(status: -1, message: "Could not upload \(path) to \(deviceName).")
                }
            }
            conflicts[path] = nil
            try saveManifest()
            return conflicts.keys.sorted()
        }
        let changedHere = SSHError.remote(status: -1, message: "\(path) was saved here meanwhile — try again.")
        if state == .absent {
            try await commitLocally {
                localCache[path] = nil
                if let url = containedURL(path, create: false), itemExists(url) {
                    // R6BM-01: never recursively delete a folder or symlink that
                    // replaced the file in the local mirror.
                    guard isRegularFile(url) else {
                        throw SSHError.remote(status: -1, message: "\(path) is a folder or link in the local copy and cannot be removed automatically.")
                    }
                    guard localHash(path) == mine else { throw changedHere }
                    guard unlink(url.path) == 0 else {
                        throw SSHError.remote(status: -1, message: "Could not remove \(path): \(String(cString: strerror(errno)))")
                    }
                } else {
                    guard localHash(path) == mine else { throw changedHere }
                }
                manifest[path] = nil
                localCache[path] = nil
                conflicts[path] = nil
                try saveManifest()
            }
        } else {
            defer { try? FileManager.default.removeItem(at: mirror.stagingURL) }
            guard let file = try await download([path])[path] else {
                throw SSHError.remote(status: -1, message: "\(path) could not be downloaded.")
            }
            guard state == .file(file.hash) else {
                throw SSHError.remote(status: -1, message: "\(path) changed on \(deviceName) again — try again.")
            }
            try await commitLocally {
                localCache[path] = nil
                guard localHash(path) == mine else { throw changedHere }
                try place(file.url, at: path, hash: file.hash)
                manifest[path] = file.hash
                conflicts[path] = nil
                try saveManifest()
            }
        }
        return conflicts.keys.sorted()
    }

    /// The remote counterpart of a local path inside the mirror, in the
    /// device's own spelling of its names (R12M-14).
    public nonisolated func remotePath(for url: URL) -> String? {
        let root = mirror.root.standardizedFileURL.resolvingSymlinksInPath().path
        let path = url.standardizedFileURL.resolvingSymlinksInPath().path
        if path == root { return mirror.project.remoteRoot }
        guard path.hasPrefix(root + "/") else { return nil }
        let relative = deviceSpelling(of: String(path.dropFirst(root.count + 1)))
        return (mirror.project.remoteRoot as NSString).appendingPathComponent(relative)
    }

    // MARK: - Remote workspace file operations

    /// Checks which relative paths already exist (file, directory or symlink) on the device.
    public func remoteEntriesExist(_ paths: [String]) async throws -> Set<String> {
        let safe = paths.filter { RemoteSyncRules.isSafeRelativePath($0) && !RemoteSyncRules.isExcludedPath($0) }
        guard !safe.isEmpty else { return [] }
        await acquire()
        defer { release() }
        let input = Data(safe.map { devicePath(for: $0) + "\n" }.joined().utf8)
        let result = try await client.runChecked(RemoteScripts.entriesExist, arguments: [remoteRoot], input: input)
        return RemoteScripts.parseEntriesExist(result.stdoutText)
    }

    /// Build → Clean on the device (`RemoteScripts.removeBuildOutputs`). A
    /// listed file whose local copy is gone leaves the manifest, so the next
    /// sync does not treat it as a local deletion and one the device kept is
    /// downloaded again. One still here (Clean could not remove it locally)
    /// keeps its records: a later device rebuild is then an ordinary
    /// download, and a device removal an ordinary deletion.
    /// Returns the listed paths still on the device. Ported to `RemoteSync::remove_build_outputs`.
    @discardableResult
    public func removeBuildOutputs(_ paths: [String]) async throws -> [String] {
        let safe = paths.compactMap { raw -> String? in
            let isDir = raw.hasSuffix("/")
            let bare = isDir ? String(raw.dropLast()) : raw
            guard RemoteSyncRules.isSafeRelativePath(bare), !RemoteSyncRules.isExcludedPath(bare) else { return nil }
            let translated = devicePath(for: bare)
            return isDir ? translated + "/" : translated
        }
        guard !safe.isEmpty else { return [] }
        await acquire()
        defer { release() }
        let bares = safe.map { $0.hasSuffix("/") ? String($0.dropLast()) : $0 }
        let listed: (String) -> Bool = { key in bares.contains { key == $0 || key.hasPrefix($0 + "/") } }
        func dropGoneLocally() {
            let tracked = Set(manifest.keys).union(localCache.keys).union(remoteStats.keys).union(conflicts.keys).filter(listed)
            let keptHere = tracked.filter { containedURL($0, create: false).map(itemExists) ?? false }
            let gone: (String) -> Bool = { listed($0) && !keptHere.contains($0) }
            manifest = manifest.filter { !gone($0.key) }
            localCache = localCache.filter { !gone($0.key) }
            remoteStats = remoteStats.filter { !gone($0.key) }
            conflicts = conflicts.filter { !gone($0.key) }
        }
        let input = Data(safe.map { $0 + "\n" }.joined().utf8)
        let result: SSHCommandResult
        do {
            result = try await client.runChecked(RemoteScripts.removeBuildOutputs, arguments: [remoteRoot], input: input)
        } catch {
            // R6M-21: local outputs are already gone; drop their baselines even
            // when the device could not be reached so the next build does not
            // turn them into sync conflicts.
            dropGoneLocally()
            try? saveManifest()
            throw error
        }
        let failed = RemoteScripts.parseRemovalFailures(result.stdoutText).filter(safe.contains)
        dropGoneLocally()
        try saveManifest()
        return failed
    }

    /// Creates a directory on the device and in the local mirror without overwriting anything.
    public func createRemoteDirectory(_ rawRelativePath: String) async throws {
        guard RemoteSyncRules.isSafeRelativePath(rawRelativePath), !RemoteSyncRules.isExcludedPath(rawRelativePath) else {
            throw SSHError.remote(status: -1, message: "“\(rawRelativePath)” cannot be created on \(deviceName).")
        }
        await acquire()
        defer { release() }
        let relativePath = devicePath(for: rawRelativePath)
        let result = try await client.run(RemoteScripts.createDirectory, arguments: [remoteRoot, relativePath])
        if result.status == 2 || result.stdoutText.trimmingCharacters(in: .whitespacesAndNewlines) == "EXISTS" {
            throw SSHError.remote(status: 2, message: "“\(relativePath)” already exists on \(deviceName).")
        }
        guard result.status == 0 else {
            throw SSHError.remote(status: result.status,
                                  message: SSHClient.reason(result.stderrText) ?? "Could not create folder “\(relativePath)” on \(deviceName).")
        }
        recordDevicePath(relativePath + "/.")
        cachesChanged = true
        try await commitLocally {
            guard let destination = containedURL(relativePath, create: true) else {
                throw SSHError.remote(status: -1, message: "\(relativePath) is not inside the project folder.")
            }
            guard Self.entryType(destination) == S_IFDIR
                    || Self.makeFolder(relativePath, in: destination.deletingLastPathComponent()) else {
                throw SSHError.remote(status: -1, message: "Could not create folder “\(relativePath)”: \(String(cString: strerror(errno)))")
            }
            try saveManifest()
        }
    }

    /// Creates a new file in the local mirror and uploads it no-clobber to the device.
    public func createRemoteFile(_ rawRelativePath: String, content: Data) async throws {
        guard RemoteSyncRules.isSafeRelativePath(rawRelativePath), !RemoteSyncRules.isExcludedPath(rawRelativePath) else {
            throw SSHError.remote(status: -1, message: "“\(rawRelativePath)” cannot be created on \(deviceName).")
        }
        guard content.count < RemoteSyncRules.maximumFileSize else {
            throw SSHError.remote(status: -1, message: "“\(rawRelativePath)” is 50 MB or larger and cannot be synced over SSH.")
        }
        await acquire()
        defer { release() }
        let relativePath = devicePath(for: rawRelativePath)
        let localURL: URL
        guard let url = containedURL(relativePath, create: true) else {
            throw SSHError.remote(status: -1, message: "\(relativePath) is not inside the project folder.")
        }
        localURL = url
        guard !itemExists(localURL) else {
            throw SSHError.remote(status: 2, message: "“\(relativePath)” already exists.")
        }
        try await commitLocally {
            try content.write(to: localURL, options: .withoutOverwriting)
            takeDeviceSpelling(of: [relativePath])
        }
        do {
            let outcome = try await upload([relativePath], expected: [:])[relativePath]
            switch outcome {
            case let .stored(hash, _)?:
                manifest[relativePath] = hash
                recordDevicePath(relativePath)
                localCache[relativePath] = nil
                conflicts[relativePath] = nil
                try saveManifest()
            case .conflict?:
                try? FileManager.default.removeItem(at: localURL)
                throw SSHError.remote(status: 2, message: "“\(relativePath)” already exists on \(deviceName).")
            case .unsupported?:
                try? FileManager.default.removeItem(at: localURL)
                throw SSHError.remote(status: -1, message: "Could not create “\(relativePath)” on \(deviceName): folder refused hard links.")
            case .failed?, nil:
                try? FileManager.default.removeItem(at: localURL)
                throw SSHError.remote(status: -1, message: "Could not create “\(relativePath)” on \(deviceName).")
            }
        } catch {
            try? FileManager.default.removeItem(at: localURL)
            throw error
        }
    }

    /// Moves or renames a file or folder on the device first, then updates the local mirror and manifest.
    public func moveRemoteItem(from rawOldPath: String, to rawNewPath: String, overwrite: Bool = false) async throws {
        guard RemoteSyncRules.isSafeRelativePath(rawOldPath), !RemoteSyncRules.isExcludedPath(rawOldPath),
              RemoteSyncRules.isSafeRelativePath(rawNewPath), !RemoteSyncRules.isExcludedPath(rawNewPath),
              rawOldPath != rawNewPath else {
            throw SSHError.remote(status: -1, message: "Cannot move “\(rawOldPath)” to “\(rawNewPath)” on \(deviceName).")
        }
        await acquire()
        defer { release() }
        let oldPath = devicePath(for: rawOldPath)
        var newPath = devicePath(for: rawNewPath)
        // Moved into another folder: the name stays as the device spells it.
        let oldName = (oldPath as NSString).lastPathComponent, newName = (newPath as NSString).lastPathComponent
        if oldName == newName, manifest[newPath] == nil, remoteStats[newPath] == nil, knownDeviceDirs[newPath] == nil {
            newPath = String(newPath.dropLast(newName.count)) + oldName
        }
        guard oldPath != newPath else {
            throw SSHError.remote(status: -1, message: "Cannot move “\(oldPath)” to “\(newPath)” on \(deviceName).")
        }
        let changedHere = SSHError.remote(
            status: 2, message: "“\(newPath)” has changes here that are not on \(deviceName). Save or pull before replacing it."
        )
        if overwrite {
            guard localMatchesManifest(newPath) else { throw changedHere }
            let state = try await probe([newPath])[newPath] ?? .unavailable
            switch state {
            case .absent:
                break
            case let .file(remoteHash):
                if manifest[newPath] != remoteHash {
                    throw SSHError.remote(
                        status: 2,
                        message: "“\(newPath)” changed on \(deviceName) since the last sync. Pull before replacing it."
                    )
                }
            case .unavailable:
                // R6M-71: never overwrite a device file whose state cannot be verified.
                throw SSHError.remote(
                    status: 2,
                    message: "“\(newPath)” cannot be read on \(deviceName)."
                )
            }
        }
        let result = try await client.run(
            RemoteScripts.moveItem,
            arguments: [remoteRoot, oldPath, newPath, overwrite ? "1" : "0"],
            timeout: nil
        )
        let tag = result.stdoutText.trimmingCharacters(in: .whitespacesAndNewlines)
        if result.status == 2 || tag == "EXISTS" {
            throw SSHError.remote(status: 2, message: "“\(newPath)” already exists on \(deviceName).")
        }
        if result.status == 4 || tag == "MISSING" {
            throw SSHError.remote(status: 4, message: "“\(oldPath)” was not found on \(deviceName).")
        }
        guard result.status == 0 else {
            throw SSHError.remote(status: result.status,
                                  message: SSHClient.reason(result.stderrText) ?? "Could not move “\(oldPath)” on \(deviceName).")
        }
        try await commitLocally {
            guard let source = containedURL(oldPath, create: false),
                  let destination = containedURL(newPath, create: true) else {
                throw SSHError.remote(status: -1, message: "Path is outside the project folder.")
            }
            if itemExists(source) {
                if itemExists(destination), !isSameFile(source, destination) {
                    guard overwrite else {
                        throw SSHError.remote(status: 2, message: "“\(newPath)” already exists.")
                    }
                    // Checked again at the moment of removal: the device already moved, and
                    // a later pull reports this path as a conflict instead.
                    guard localMatchesManifest(newPath) else { throw changedHere }
                    try FileManager.default.removeItem(at: destination)
                }
                guard rename(source.path, Self.exactPath(newPath, at: destination)) == 0 else {
                    throw SSHError.remote(status: -1, message: "Could not rename local mirror item.")
                }
            }
            manifest = Self.remappedKeys(manifest, from: oldPath, to: newPath)
            uncertain = Self.remappedKeys(uncertain, from: oldPath, to: newPath)
            localCache = Self.remappedKeys(localCache, from: oldPath, to: newPath)
            remoteStats = Self.remappedKeys(remoteStats, from: oldPath, to: newPath)
            conflicts = Self.remappedKeys(conflicts, from: oldPath, to: newPath)
            replacedOutputs = Self.remappedKeys(replacedOutputs, from: oldPath, to: newPath)
            // R10M-01: the values are device spellings under the moved folder too.
            knownDeviceDirs = Self.remappedKeys(knownDeviceDirs, from: oldPath, to: newPath)
                .mapValues { Self.remapPath($0, from: oldPath, to: newPath) }
            for key in manifest.keys { Self.recordDeviceDirs(of: key, into: &knownDeviceDirs) }
            try saveManifest()
        }
    }

    /// Duplicates a file or folder on the device (no-clobber) and mirrors the copy locally.
    public func duplicateRemoteItem(from rawSourcePath: String, to rawDestinationPath: String) async throws {
        guard RemoteSyncRules.isSafeRelativePath(rawSourcePath), !RemoteSyncRules.isExcludedPath(rawSourcePath),
              RemoteSyncRules.isSafeRelativePath(rawDestinationPath), !RemoteSyncRules.isExcludedPath(rawDestinationPath),
              rawSourcePath != rawDestinationPath else {
            throw SSHError.remote(status: -1, message: "Cannot duplicate “\(rawSourcePath)” to “\(rawDestinationPath)” on \(deviceName).")
        }
        await acquire()
        defer { release() }
        let sourcePath = devicePath(for: rawSourcePath)
        let destinationPath = devicePath(for: rawDestinationPath)
        let result = try await client.run(
            RemoteScripts.copyItem,
            arguments: [remoteRoot, sourcePath, destinationPath],
            timeout: nil
        )
        let tag = result.stdoutText.trimmingCharacters(in: .whitespacesAndNewlines)
        if result.status == 2 || tag == "EXISTS" {
            throw SSHError.remote(status: 2, message: "“\(destinationPath)” already exists on \(deviceName).")
        }
        if result.status == 4 || tag == "MISSING" {
            throw SSHError.remote(status: 4, message: "“\(sourcePath)” was not found on \(deviceName).")
        }
        guard result.status == 0 else {
            throw SSHError.remote(status: result.status,
                                  message: SSHClient.reason(result.stderrText) ?? "Could not duplicate “\(sourcePath)” on \(deviceName).")
        }
        try await commitLocally {
            guard let source = containedURL(sourcePath, create: false),
                  let destination = containedURL(destinationPath, create: true) else {
                throw SSHError.remote(status: -1, message: "Path is outside the project folder.")
            }
            if itemExists(source), !itemExists(destination) {
                try FileManager.default.copyItem(at: source, to: destination)
            }
            for (key, value) in manifest {
                if key == sourcePath {
                    manifest[destinationPath] = value
                    uncertain[destinationPath] = uncertain[key]
                    recordDevicePath(destinationPath)
                } else if key.hasPrefix(sourcePath + "/") {
                    let suffix = String(key.dropFirst(sourcePath.count + 1))
                    let copied = destinationPath + "/" + suffix
                    manifest[copied] = value
                    uncertain[copied] = uncertain[key]
                    recordDevicePath(copied)
                }
            }
            takeDeviceSpelling(of: [destinationPath] + manifest.keys.filter { $0.hasPrefix(destinationPath + "/") })
            try saveManifest()
        }
    }

    /// Uploads files copied into the local mirror (e.g. Finder drag-in). A path
    /// the user chose to replace replaces only the device copy last synced (the
    /// manifest's), as `push` does; one changed on the device since is refused.
    /// Throws `RemotePartialUpload` when the device did not take every file.
    public func uploadAddedFiles(_ relativePaths: [String], overwritePaths: Set<String> = []) async throws {
        let safeRaw = relativePaths.filter { RemoteSyncRules.isSafeRelativePath($0) && !RemoteSyncRules.isExcludedPath($0) }
        guard !safeRaw.isEmpty else { return }
        await acquire()
        defer { release() }
        let safe = safeRaw.map(devicePath(for:))
        let translatedOverwrites = Set(overwritePaths.map(devicePath(for:)))
        // R6BM-57 / R6BM-72: enforce the same regular-file and 50 MB policy as
        // ordinary sync scans before uploading anything.
        var oversized: [String] = []
        var unsupportedFiles: [String] = []
        for path in safe {
            guard let url = containedURL(path, create: false),
                  let stamp = try? FileStamp.of(url), stamp.isRegularFile else {
                unsupportedFiles.append(path)
                continue
            }
            if stamp.size >= UInt64(RemoteSyncRules.maximumFileSize) {
                oversized.append(path)
            }
        }
        if !oversized.isEmpty {
            throw SSHError.remote(
                status: -1,
                message: "Cannot upload \(oversized.joined(separator: ", ")) to \(deviceName): files of 50 MB or larger are not synced over SSH."
            )
        }
        if !unsupportedFiles.isEmpty {
            throw SSHError.remote(
                status: -1,
                message: "Cannot upload \(unsupportedFiles.joined(separator: ", ")) to \(deviceName): only readable regular files are synced over SSH."
            )
        }
        for path in safe {
            try await refuseRemoteCaseClash(path)
        }
        let expected = manifest.filter { translatedOverwrites.contains($0.key) }
        let outcomes: [String: UploadOutcome]
        do {
            outcomes = try await upload(safe, expected: expected)
        } catch {
            // The device may have replaced any of them before the connection broke, and the caller
            // puts the old files back.
            uncertain.merge(expected) { $1 }
            try? saveManifest()
            throw error
        }
        var stored: [String] = []
        var failed: [String] = []
        var conflicted: [String] = []
        for (raw, path) in zip(safeRaw, safe) {
            switch outcomes[path] {
            case let .stored(hash, _)?:
                stored.append(raw)
                manifest[path] = hash
                recordDevicePath(path)
                localCache[path] = nil
                conflicts[path] = nil
            case .conflict?:
                conflicted.append(path)
            case .failed?, .unsupported?, nil:
                failed.append(path)
            }
        }
        var problems: [String] = []
        if !conflicted.isEmpty {
            problems.append("Already exists or changed since the last sync on \(deviceName): \(conflicted.joined(separator: ", ")).")
        }
        if !failed.isEmpty {
            problems.append("Could not upload \(failed.joined(separator: ", ")) to \(deviceName).")
        }
        do { try saveManifest() } catch { problems.append(error.localizedDescription) }
        guard problems.isEmpty else {
            throw RemotePartialUpload(stored: stored, errorDescription: problems.joined(separator: " "))
        }
    }

    private static func remapPath(_ path: String, from oldPath: String, to newPath: String) -> String {
        if path == oldPath { return newPath }
        if path.hasPrefix(oldPath + "/") {
            return newPath + "/" + String(path.dropFirst(oldPath.count + 1))
        }
        return path
    }

    static func remappedKeys<V>(_ map: [String: V], from oldPath: String, to newPath: String) -> [String: V] {
        var out: [String: V] = [:]
        out.reserveCapacity(map.count)
        // Drop entries at the overwritten destination first so dict iteration order
        // can never let the replaced file's stale hash win over the moved file's hash.
        for (key, value) in map {
            if key == newPath || key.hasPrefix(newPath + "/") { continue }
            out[remapPath(key, from: oldPath, to: newPath)] = value
        }
        return out
    }

    // MARK: - Transfers

    private struct StagedFile {
        let url: URL
        /// Of the bytes actually received — what the manifest records.
        let hash: String
    }

    private enum UploadOutcome {
        /// The device holds these bytes now (`replaced`: by this upload).
        case stored(String, replaced: Bool)
        case conflict
        case failed
        /// A hard link was refused (no support, space or quota): no safe replacement.
        case unsupported
    }

    private func download(_ paths: [String], allowMissing: Bool = false) async throws -> [String: StagedFile] {
        let uniquePaths = Array(Set(paths)).sorted()
        let fileManager = FileManager.default
        try? fileManager.removeItem(at: mirror.stagingURL)
        try fileManager.createDirectory(at: mirror.stagingURL, withIntermediateDirectories: true)
        try fileManager.createDirectory(at: mirror.workURL, withIntermediateDirectories: true)
        let archive = mirror.workURL.appendingPathComponent("download.tar")
        defer { try? fileManager.removeItem(at: archive) }
        let result: SSHCommandResult
        if allowMissing {
            let list = Data((uniquePaths.joined(separator: "\n") + "\n").utf8)
            result = try await client.run(RemoteScripts.tarExistingOut, arguments: [remoteRoot], input: list, outputFile: archive)
        } else {
            let list = Data(uniquePaths.joined(separator: "\u{0}").utf8)
            result = try await client.run(RemoteScripts.tarOut, arguments: [remoteRoot], input: list, outputFile: archive)
        }
        if result.status != 0 {
            for path in uniquePaths { remoteStats[path] = nil }
            throw SSHError.remote(status: result.status, message: SSHClient.reason(result.stderrText) ?? "Download failed.")
        }
        let size = (try? fileManager.attributesOfItem(atPath: archive.path)[.size] as? Int) ?? 0
        if size == 0 {
            if allowMissing { return [:] }
            for path in uniquePaths { remoteStats[path] = nil }
            throw SSHError.remote(status: result.status, message: SSHClient.reason(result.stderrText) ?? "Download failed.")
        }
        // Local bsdtar/GNU tar refuse absolute and `..` members by default;
        // only regular files at expected paths are taken from staging.
        let untar = try await ProcessPipe.run(executable: URL(fileURLWithPath: "/usr/bin/tar"),
                                              arguments: ["-xf", archive.path, "-C", mirror.stagingURL.path],
                                              input: nil, outputFile: nil)
        guard untar.status == 0 else {
            for path in uniquePaths { remoteStats[path] = nil }
            throw SSHError.remote(status: untar.status, message: SSHClient.reason(untar.stderrText) ?? "The download could not be unpacked.")
        }
        var staged: [String: StagedFile] = [:]
        let stagingRoot = mirror.stagingURL.resolvingSymlinksInPath().standardizedFileURL.path
        for path in uniquePaths where RemoteSyncRules.isSafeRelativePath(path) {
            let url = URL(fileURLWithPath: stagingRoot).appendingPathComponent(path)
            // A symlink anywhere on the way (a hostile archive's `dir ->
            // /Users/me` followed by `dir/.ssh/id_ed25519`) would make the
            // move into the mirror pull an arbitrary local file along.
            guard url.resolvingSymlinksInPath().standardizedFileURL.path == url.standardizedFileURL.path,
                  isRegularFile(url), let hash = SHA256.hex(ofFile: url) else { continue }
            staged[path] = StagedFile(url: url, hash: hash)
        }
        return staged
    }

    /// Uploads snapshots of `paths`; on the device each replaces the remote
    /// file only if that still hashes to `expected[path]` (missing = the
    /// file must not exist). Paths that could not be snapshotted are left
    /// out of the result.
    private func upload(_ paths: [String], expected: [String: String]) async throws -> [String: UploadOutcome] {
        let fileManager = FileManager.default
        // `upload/expect` + `upload/data/<path>`: the archive's metadata
        // never shares a namespace with project paths.
        let snapshot = mirror.workURL.appendingPathComponent("upload", isDirectory: true)
        let data = snapshot.appendingPathComponent("data", isDirectory: true)
        let list = mirror.workURL.appendingPathComponent("upload.list")
        let archive = mirror.workURL.appendingPathComponent("upload.tar")
        defer {
            try? fileManager.removeItem(at: snapshot)
            try? fileManager.removeItem(at: list)
            try? fileManager.removeItem(at: archive)
        }
        try? fileManager.removeItem(at: snapshot)
        try fileManager.createDirectory(at: data, withIntermediateDirectories: true)
        // Copies are what travel and what the manifest records: a save
        // landing mid-upload changes the mirror, not these bytes. Stream
        // each file in chunks so large uploads never allocate the whole file
        // or the whole archive in memory.
        var sent: [String: String] = [:]
        var expectations = ""
        for path in paths {
            guard let source = containedURL(path, create: false),
                  let stamp = try? FileStamp.of(source), stamp.isRegularFile,
                  stamp.size < UInt64(RemoteSyncRules.maximumFileSize) else { continue }
            let copy = data.appendingPathComponent(path)
            try fileManager.createDirectory(at: copy.deletingLastPathComponent(), withIntermediateDirectories: true)
            guard let hash = Self.streamCopyAndHash(from: source, to: copy, limit: RemoteSyncRules.maximumFileSize) else {
                try? fileManager.removeItem(at: copy)
                continue
            }
            if let mode = try? fileManager.attributesOfItem(atPath: source.path)[.posixPermissions] {
                try? fileManager.setAttributes([.posixPermissions: mode], ofItemAtPath: copy.path)
            }
            sent[path] = hash
            expectations += "\(expected[path] ?? "-") \(hash) \(path)\n"
        }
        guard !sent.isEmpty else { return [:] }
        try Data(expectations.utf8).write(to: snapshot.appendingPathComponent("expect"))
        let members = ["expect"] + sent.keys.sorted().map { "data/" + $0 }
        try Data(members.joined(separator: "\u{0}").utf8).write(to: list)
        // COPYFILE_DISABLE keeps macOS tar from adding `._` metadata files.
        let pack = try await ProcessPipe.run(executable: URL(fileURLWithPath: "/usr/bin/tar"),
                                             arguments: ["-cf", archive.path, "--null", "-T", list.path],
                                             input: nil, outputFile: nil, currentDirectory: snapshot,
                                             environment: ["COPYFILE_DISABLE": "1"])
        guard pack.status == 0 else {
            throw SSHError.remote(status: pack.status, message: SSHClient.reason(pack.stderrText) ?? "The upload could not be packed.")
        }
        let result = try await client.runChecked(RemoteScripts.commitUpload, arguments: [remoteRoot],
                                                 inputFile: archive)
        var outcomes = sent.mapValues { _ in UploadOutcome.failed }
        for line in RemoteScripts.splitLF(result.stdoutText) where line.count > 2 {
            let path = String(line.dropFirst(2))
            guard let hash = sent[path] else { continue }
            switch line.prefix(2) {
            case "U/": outcomes[path] = .stored(hash, replaced: true)
            case "S/": outcomes[path] = .stored(hash, replaced: false)
            case "C/": outcomes[path] = .conflict
            case "L/": outcomes[path] = .unsupported
            default: outcomes[path] = .failed
            }
        }
        return outcomes
    }

    /// Path → hash of every mirrored device file, those paths as listed, and
    /// the device's mirrored folders. Only files whose stat moved since the
    /// last pull are read again on the device.
    private func remoteHashes() async throws -> (
        files: [String: String],
        paths: [String],
        directories: [String],
        deviceDirs: [String: String],
        nextStats: [String: (key: String, hash: String)]
    ) {
        let listing: SSHCommandResult
        do {
            listing = try await client.runChecked(RemoteScripts.statTreeWithDirs, arguments: [remoteRoot])
        } catch let SSHError.remote(status, _) where status == 1 || status == 123 {
            // A file may have vanished between find and stat. Discard the
            // partial listing and require a successful scan of what remains.
            listing = try await client.runChecked(RemoteScripts.statTreeWithDirs, arguments: [remoteRoot])
        }
        let (now, stats, paths) = RemoteScripts.parseStats(listing.stdoutText)
        let directories = RemoteScripts.parseDirectories(listing.stdoutText)
        var remote: [String: String] = [:]
        var stale = ""
        for (path, stat) in stats {
            if let cached = remoteStats[path], cached.key == stat.key {
                remote[path] = cached.hash
            } else {
                stale += "./\(path)\n"
            }
        }
        if !stale.isEmpty {
            // 123 (1 on BSD) is xargs reporting a file that could not be hashed
            // (deleted or made unreadable since the test): the other hashes
            // still count, and the files without one are asked about again.
            let hashed = try await client.run(RemoteScripts.hashPaths, arguments: [remoteRoot], input: Data(stale.utf8))
            guard [0, 1, 123].contains(hashed.status) else {
                throw SSHError.remote(status: hashed.status, message: SSHClient.reason(hashed.stderrText) ?? "")
            }
            remote.merge(RemoteScripts.parseHashes(hashed.stdoutText)) { $1 }
            // R14M-32: probe every listed file missing from `remote` regardless
            // of `hashed.status` or `manifest`, and fail if it is unavailable.
            let missing = stats.keys.filter { remote[$0] == nil }.sorted()
            if !missing.isEmpty {
                let states = try await probe(missing)
                for path in missing {
                    switch states[path] {
                    case let .file(hash): remote[path] = hash
                    case .absent: break
                    case .unavailable, nil:
                        throw SSHError.remote(status: -1, message: "Could not read \(path) on \(deviceName).")
                    }
                }
            }
        }
        var next: [String: (key: String, hash: String)] = [:]
        // R11M-11: rebuilt from the listing, so a folder re-cased or gone on
        // the device leaves no stale spelling behind.
        var deviceDirs: [String: String] = [:]
        for (path, stat) in stats {
            Self.recordDeviceDirs(of: path, into: &deviceDirs)
            if let now, stat.newest < now - Self.racySeconds, let hash = remote[path] {
                next[path] = (stat.key, hash)
            }
        }
        for directory in directories { Self.recordDeviceDirs(of: directory + "/.", into: &deviceDirs) }
        return (remote, paths, directories, deviceDirs, next)
    }

    /// Streams `source` to `destination` in 64 KiB chunks while computing
    /// SHA-256, returning nil if `source` is not a readable regular file or
    /// reaches `limit` bytes.
    private static func streamCopyAndHash(from source: URL, to destination: URL, limit: Int) -> String? {
        let fd = open(source.path, O_RDONLY | O_NOFOLLOW)
        guard fd >= 0 else { return nil }
        defer { close(fd) }
        var st = stat()
        guard fstat(fd, &st) == 0, (st.st_mode & S_IFMT) == S_IFREG else { return nil }
        guard FileManager.default.createFile(atPath: destination.path, contents: nil),
              let writer = try? FileHandle(forWritingTo: destination) else { return nil }
        defer { try? writer.close() }
        var hasher = SHA256.Hasher()
        var buffer = [UInt8](repeating: 0, count: 65_536)
        var total = 0
        while true {
            let n = buffer.withUnsafeMutableBytes { raw in
                read(fd, raw.baseAddress, raw.count)
            }
            if n < 0 {
                if errno == EINTR { continue }
                return nil
            }
            if n == 0 { break }
            total += n
            if total >= limit { return nil }
            buffer.withUnsafeBufferPointer { hasher.update($0.baseAddress!, count: n) }
            do {
                try writer.write(contentsOf: buffer[0..<n])
            } catch {
                return nil
            }
        }
        return hasher.finalize()
    }

    /// R11M-11: picking a side would write one device path's file over the
    /// other's, which this mirror holds as one.
    private func refuseCaseClash(_ path: String) throws {
        if RemoteSyncRules.isCaseClash(path, caseClashes, foldsCase: foldsCase) { throw caseClashError(path) }
    }

    private func caseClashError(_ path: String) -> SSHError {
        .remote(status: -1, message: "\(path) differs only in letter case or Unicode form from another file or folder on \(deviceName), and this Mac's folder cannot hold both. Rename one of them on \(deviceName).")
    }

    /// True when the mirror's volume folds letter case (APFS does by
    /// default): `project` and `PROJECT` are then one folder.
    private static func foldsCase(_ directory: URL) -> Bool {
        var lower = stat(), upper = stat()
        return lstat(directory.appendingPathComponent("project").path, &lower) == 0
            && lstat(directory.appendingPathComponent("PROJECT").path, &upper) == 0
            && lower.st_dev == upper.st_dev && lower.st_ino == upper.st_ino
    }

    private func deviceListing(of folder: String) async throws -> RemoteDirectoryListing {
        let result = try await client.run(RemoteScripts.listAllDirectoryEntries, arguments: [folder])
        guard result.status == 0, let listing = RemoteDirectoryListing.parse(result.stdoutText) else {
            throw SSHError.remote(status: result.status, message: "\(folder) is not a readable folder on \(deviceName).")
        }
        return listing
    }

    /// R18M-09: a build can write `main.pdf` beside a figure `Main.pdf`, which this Mac's
    /// folder holds as one file, and the last pull cannot know. Throws before anything is
    /// written here when an output would replace, or a missing source map remove, a file
    /// that goes by another spelling. One the device itself respelled is no clash.
    private func refuseOutputClashes(placing: [String], removing: [String], asked: Set<String>) async throws {
        var listings: [String: [String]] = [:]
        for path in placing + removing {
            let held = otherSpelling(of: path)
            guard held != nil || asked.contains(path) else { continue }
            // An output of an earlier build, whatever spelling the volume kept for it.
            if let held, held.isWhole, let hash = localHash(held.path), [held.path, path].contains(where: { fetchedOutputs[$0] == hash }) { continue }
            var folder = remoteRoot
            for component in path.split(separator: "/").map(String.init) {
                if listings[folder] == nil {
                    let listing = try await deviceListing(of: folder)
                    listings[folder] = listing.folders + listing.files
                }
                let spellings = (listings[folder] ?? []).filter { isOneName($0, component) }
                // A downloaded file listed only under another spelling is that file: the device folds case too.
                let isOther = removing.contains(path) && !spellings.contains { $0.utf8.elementsEqual(component.utf8) }
                if spellings.count > 1 || (isOther && !spellings.isEmpty) { throw caseClashError(path) }
                guard let spelling = spellings.first else { break }
                folder += "/" + spelling
            }
            // The device has no such file any more. The copy here is replaced only if it was synced;
            // another Unicode form alone is the same file, as everywhere in this mirror.
            guard let held, held.isWhole, held.path != path else { continue }
            let hash = localHash(held.path)
            guard let hash, hash == manifest[held.path] || hash == manifest[path] || hash == replacedOutputs[path]?.before else {
                throw SSHError.remote(status: -1, message: "\(path) differs only in letter case or Unicode form from \(held.path) in this Mac's folder, which is not on \(deviceName) as it is here. Rename or move \(held.path).")
            }
        }
    }

    /// Whether the mirror's volume takes `first` and `second` for one name.
    private func isOneName(_ first: String, _ second: String) -> Bool {
        foldsCase ? first.foldedFileName == second.foldedFileName : first == second
    }

    /// What the mirror holds where `path` goes, when a name on the way is spelled otherwise;
    /// `isWhole` is false when only folders are there.
    private func otherSpelling(of path: String) -> (path: String, isWhole: Bool)? {
        var held: [String] = []
        var differs = false
        let components = path.split(separator: "/").map(String.init)
        for component in components {
            let folder = held.reduce(mirror.root) { $0.appendingPathComponent($1, isDirectory: true) }
            let names = ((try? FileManager.default.contentsOfDirectory(atPath: folder.path)) ?? []).filter { isOneName($0, component) }
            guard let name = names.first(where: { $0.utf8.elementsEqual(component.utf8) }) ?? names.first else { break }
            differs = differs || !name.utf8.elementsEqual(component.utf8)
            held.append(name)
        }
        return differs ? (held.joined(separator: "/"), held.count == components.count) : nil
    }

    /// R14M-08 / R15M-52: checks existing ancestor directories on the device for an
    /// unpulled entry (including dotfiles and broken symlinks) differing only in
    /// letter case (when `foldsCase`) or Unicode form from a component of `target`.
    private func refuseRemoteCaseClash(_ target: String) async throws {
        let components = target.split(separator: "/").map(String.init)
        var current = remoteRoot
        for (index, component) in components.enumerated() {
            let listing = try await deviceListing(of: current)
            let entries = listing.folders + listing.files
            if entries.contains(where: {
                !$0.utf8.elementsEqual(component.utf8) && isOneName($0, component)
            }) {
                throw caseClashError(target)
            }
            guard index + 1 < components.count,
                  listing.folders.contains(where: { $0.utf8.elementsEqual(component.utf8) }) else {
                break
            }
            current = (current as NSString).appendingPathComponent(component)
        }
    }

    /// R15M-27: on a case-folding mirror (APFS), detects folder-level case-only
    /// renames (`old` in `previousDirectories` only, `new` in `remoteDirectories`
    /// only), ordered shallowest-first so parents rename before children.
    static func detectFolderCaseRenames(
        previousDirectories: [String],
        remoteDirectories: [String],
        caseClashes: Set<String>,
        foldsCase: Bool
    ) -> [(old: String, new: String)] {
        guard foldsCase else { return [] }
        let remoteBytes = Set(remoteDirectories.map { Array($0.utf8) })
        let previousBytes = Set(previousDirectories.map { Array($0.utf8) })
        let oldOnly = previousDirectories.filter {
            !remoteBytes.contains(Array($0.utf8)) && !RemoteSyncRules.isCaseClash($0, caseClashes, foldsCase: foldsCase)
        }
        let newOnly = remoteDirectories.filter {
            !previousBytes.contains(Array($0.utf8)) && !RemoteSyncRules.isCaseClash($0, caseClashes, foldsCase: foldsCase)
        }
        guard !oldOnly.isEmpty, !newOnly.isEmpty else { return [] }
        let oldByFold = Dictionary(grouping: oldOnly) { $0.foldedFileName }
        let newByFold = Dictionary(grouping: newOnly) { $0.foldedFileName }
        var pairs: [(old: String, new: String)] = []
        for (folded, olds) in oldByFold {
            guard olds.count == 1, let news = newByFold[folded], news.count == 1 else { continue }
            let old = olds[0], new = news[0]
            guard !old.utf8.elementsEqual(new.utf8) else { continue }
            pairs.append((old, new))
        }
        return pairs.sorted { lhs, rhs in
            let ld = lhs.old.filter { $0 == "/" }.count
            let rd = rhs.old.filter { $0 == "/" }.count
            return ld != rd ? ld < rd : lhs.old < rhs.old
        }
    }

    /// R14M-33: on a case-folding mirror (APFS), detects single-file case-only
    /// device renames (`old` in `manifest` only, `new` in `remote` only) whose
    /// local mirror paths share one inode.
    static func detectCaseRenames(
        remote: [String: String],
        manifest: [String: String],
        caseClashes: Set<String>,
        foldsCase: Bool,
        sameLocalFile: (String, String) -> Bool
    ) -> [(old: String, new: String)] {
        guard foldsCase else { return [] }
        let oldOnly = manifest.keys.filter { remote[$0] == nil && !RemoteSyncRules.isCaseClash($0, caseClashes, foldsCase: foldsCase) }
        let newOnly = remote.keys.filter { manifest[$0] == nil && !RemoteSyncRules.isCaseClash($0, caseClashes, foldsCase: foldsCase) }
        guard !oldOnly.isEmpty, !newOnly.isEmpty else { return [] }
        let oldByFold = Dictionary(grouping: oldOnly) { $0.foldedFileName }
        let newByFold = Dictionary(grouping: newOnly) { $0.foldedFileName }
        var pairs: [(old: String, new: String)] = []
        for (folded, olds) in oldByFold {
            guard olds.count == 1, let news = newByFold[folded], news.count == 1 else { continue }
            let old = olds[0], new = news[0]
            guard old != new, sameLocalFile(old, new) else { continue }
            pairs.append((old, new))
        }
        return pairs.sorted { $0.old < $1.old }
    }

    /// Case-only rename on a case-folding volume: going through a temporary
    /// sibling updates the directory entry even where same-inode rename(2) is
    /// a no-op.
    private static func renameCase(from old: URL, to new: URL) -> Bool {
        let parent = old.deletingLastPathComponent().path
        let between = parent + "/.pitex-case-\(UUID().uuidString).tmp"
        guard rename(old.path, between) == 0 else { return false }
        if rename(between, new.path) == 0 {
            // If old and new were distinct hard links to the same inode, POSIX
            // rename(between, new) is a no-op leaving `between` behind.
            var a = stat(), b = stat()
            if lstat(between, &a) == 0, lstat(new.path, &b) == 0,
               a.st_dev == b.st_dev, a.st_ino == b.st_ino, a.st_nlink > 1 {
                _ = unlink(between)
            }
            return true
        }
        _ = rename(between, old.path)
        return false
    }

    /// R11M-11: a folder re-cased on the device takes the device's spelling
    /// in the mirror too; under its old name the next save would recreate
    /// the old folder on the device. Only folders that are the same folder
    /// under both names (a case-folding mirror) are renamed.
    private func renameFoldersToDeviceCase(from old: String, to new: String, renamed: inout Set<String>) -> Bool {
        var folder = mirror.root
        var foldedPrefix = ""
        for (oldName, newName) in zip(old.split(separator: "/"), new.split(separator: "/")).dropLast() {
            let oldComponent = String(oldName), newComponent = String(newName)
            foldedPrefix = foldedPrefix.isEmpty ? newComponent.foldedFileName : foldedPrefix + "/" + newComponent.foldedFileName
            let from = folder.appendingPathComponent(oldComponent, isDirectory: true)
            let to = folder.appendingPathComponent(newComponent, isDirectory: true)
            if oldComponent != newComponent, !renamed.contains(foldedPrefix),
               Self.entryType(from) == S_IFDIR, isSameFile(from, to) {
                guard Self.renameCase(from: from, to: to) else { return false }
                renamed.insert(foldedPrefix)
            }
            folder = to
        }
        return true
    }

    /// R6M-43 / R15M-53: removes a local regular file blocking a directory
    /// only when the manifest proves it has not been edited locally.
    @discardableResult
    private func removeUntouchedSyncedFile(_ path: String, at url: URL, report: inout SyncReport) -> Bool {
        guard let base = manifest[path] else { return false }
        localCache[path] = nil
        guard localHash(path) == base, unlink(url.path) == 0 else { return false }
        manifest[path] = nil
        localCache[path] = nil
        conflicts[path] = nil
        report.deleted.append(path)
        return true
    }

    /// Clears the synced files below `path` that are untouched here, then its
    /// folders; rmdir(2) leaves one that holds anything else.
    private func removeUntouchedFolder(_ path: String, known directories: [String], report: inout SyncReport) {
        for file in manifest.keys.filter({ $0.hasPrefix(path + "/") }) {
            guard let url = containedURL(file, create: false), isRegularFile(url) else { continue }
            _ = removeUntouchedSyncedFile(file, at: url, report: &report)
        }
        for directory in directories.filter({ $0.hasPrefix(path + "/") }).sorted().reversed() + [path] {
            if let url = containedURL(directory, create: false), rmdir(url.path) == 0 { report.removedDirectories.append(directory) }
        }
    }

    private func removeUntouchedBlockingAncestors(of path: String, report: inout SyncReport) {
        let components = path.split(separator: "/")
        guard components.count > 1 else { return }
        var prefix = ""
        for component in components.dropLast() {
            prefix = prefix.isEmpty ? String(component) : prefix + "/" + String(component)
            if let ancestorURL = containedURL(prefix, create: false), isRegularFile(ancestorURL) {
                _ = removeUntouchedSyncedFile(prefix, at: ancestorURL, report: &report)
            }
        }
    }

    /// What the device held when `path`'s conflict was last reported, or
    /// now when that is not known.
    private func deviceStateAsReported(_ path: String) async throws -> RemoteFileState {
        if let seen = conflicts[path], seen != .unavailable { return seen }
        return try await probe([path])[path] ?? .unavailable
    }

    private func probe(_ paths: [String]) async throws -> [String: RemoteFileState] {
        let list = Data(paths.map { $0 + "\n" }.joined().utf8)
        let result = try await client.runChecked(RemoteScripts.probe, arguments: [remoteRoot], input: list)
        return RemoteScripts.parseProbe(result.stdoutText)
    }

    // MARK: - Local side

    /// Runs local replacements/deletions with the app's own saves held
    /// back (see `MirrorWriteGate`).
    private func commitLocally(_ body: () throws -> Void) async throws {
        await gate?.beginSyncCommit()
        let outcome = Result { try body() }
        await gate?.endSyncCommit()
        try outcome.get()
    }

    /// The mirror URL for `path`, or nil when an existing component on the
    /// way is anything but a real directory — a symlink there (made by an
    /// agent or tool) would send a write or delete outside the mirror.
    /// `create` makes missing directories; otherwise a missing one is nil.
    private func containedURL(_ path: String, create: Bool) -> URL? {
        guard RemoteSyncRules.isSafeRelativePath(path) else { return nil }
        let components = path.split(separator: "/").map(String.init)
        var url = mirror.root
        for component in components.dropLast() {
            var next = url.appendingPathComponent(component, isDirectory: true)
            // lstat does not follow a symlink.
            var type = Self.entryType(next)
            if type == nil, let existing = Self.canonicallyMatchingEntry(named: component, in: url) {
                next = url.appendingPathComponent(existing, isDirectory: true)
                type = Self.entryType(next)
            }
            if let type {
                guard type == S_IFDIR else { return nil }
            } else if !create || !Self.makeFolder(component, in: url) {
                return nil
            }
            url = next
        }
        let leaf = components[components.count - 1]
        let exact = url.appendingPathComponent(leaf)
        if Self.entryType(exact) == nil, let existing = Self.canonicallyMatchingEntry(named: leaf, in: url) {
            return url.appendingPathComponent(existing)
        }
        return exact
    }

    /// The file type bits (`S_IFREG`, `S_IFDIR`, `S_IFLNK`…) of the entry
    /// at `url` itself, a link not followed; nil when nothing is there.
    private static func entryType(_ url: URL) -> mode_t? {
        var info = stat()
        return lstat(url.path, &info) == 0 ? info.st_mode & S_IFMT : nil
    }

    private static func canonicallyMatchingEntry(named component: String, in directory: URL) -> String? {
        guard !component.utf8.allSatisfy({ $0 < 0x80 }),
              let entries = try? FileManager.default.contentsOfDirectory(atPath: directory.path) else { return nil }
        return entries.first { $0 == component }
    }

    /// Makes the folder `path` names (its last component) in `parent` with
    /// mkdir(2), which stores the name as given. R12M-14: on macOS
    /// `FileManager` decomposes it, and the device's TeX, Git and shell look
    /// for a name by its bytes.
    private static func makeFolder(_ path: String, in parent: URL) -> Bool {
        mkdir(parent.path + "/" + (path as NSString).lastPathComponent, 0o777) == 0
    }

    /// `url`'s path for a rename(2) onto it, with the name spelled as `path`
    /// does unless another spelling of it is there on its own.
    private static func exactPath(_ path: String, at url: URL) -> String {
        let exact = url.deletingLastPathComponent().path + "/" + (path as NSString).lastPathComponent
        var info = stat()
        return lstat(exact, &info) == 0 || entryType(url) == nil ? exact : url.path
    }

    /// Gives what the mirror holds at `paths` the spelling of `paths` (the
    /// device's): older versions, and copies `FileManager` makes, have
    /// decomposed names, which completion and TeX's files would then show.
    /// Two entries that only look the same are left as they are.
    private func takeDeviceSpelling(of paths: [String]) {
        var listings: [String: [String: [String]]] = [:]
        for path in paths where !path.utf8.allSatisfy({ $0 < 0x80 }) {
            var folder = mirror.root.path
            for component in path.split(separator: "/").map(String.init) {
                if listings[folder] == nil {
                    let real = Self.entryType(URL(fileURLWithPath: folder, isDirectory: true)) == S_IFDIR
                    let names = real ? (try? FileManager.default.contentsOfDirectory(atPath: folder)) ?? [] : []
                    listings[folder] = Dictionary(grouping: names) { $0 }
                }
                if let names = listings[folder]?[component], names.count == 1,
                   !names[0].utf8.elementsEqual(component.utf8) {
                    // Through another name: both spellings are one entry on
                    // a Mac volume, which may take the rename for done.
                    let old = folder + "/" + names[0], new = folder + "/" + component
                    let between = folder + "/.pitex-\(UUID().uuidString).tmp"
                    if rename(old, between) == 0, rename(between, new) != 0 { rename(between, old) }
                    listings[folder]?[component] = [component]
                }
                folder += "/" + component
            }
        }
    }

    /// Nothing here, or the regular file last synced: replacing it loses no local change.
    private func localMatchesManifest(_ path: String) -> Bool {
        guard let url = containedURL(path, create: false), itemExists(url) else { return true }
        localCache[path] = nil
        return localHash(path).map { $0 == manifest[path] } ?? false
    }

    private func itemExists(_ url: URL) -> Bool {
        Self.entryType(url) != nil
    }

    /// Nothing at `path` in the mirror, or a folder on the way is missing;
    /// false when anything else (a link, a file) is in the way.
    private func isMissingLocally(_ path: String) -> Bool {
        var prefix = ""
        for component in path.split(separator: "/") {
            prefix = prefix.isEmpty ? String(component) : prefix + "/" + component
            guard let url = containedURL(prefix, create: false) else { return false }
            guard let type = Self.entryType(url) else { return true }
            if prefix != path, type != S_IFDIR { return false }
        }
        return false
    }

    private func isSameFile(_ first: URL, _ second: URL) -> Bool {
        var a = stat(), b = stat()
        return lstat(first.path, &a) == 0 && lstat(second.path, &b) == 0 && a.st_dev == b.st_dev && a.st_ino == b.st_ino
    }

    /// A regular file itself, not a symlink to one.
    private func isRegularFile(_ url: URL) -> Bool {
        Self.entryType(url) == S_IFREG
    }

    private func localHash(_ path: String) -> String? {
        guard let url = containedURL(path, create: false), let stamp = try? FileStamp.of(url) else { return nil }
        return localHash(path, at: url, stamp: stamp)
    }

    /// `fileHash`, or the device's when a failed build put the copy from
    /// before it back (`replacedOutputs`).
    private func localHash(_ path: String, at url: URL, stamp: FileStamp) -> String? {
        guard let hash = fileHash(path, at: url, stamp: stamp) else { return nil }
        if let output = replacedOutputs[path] {
            if output.before == hash { return output.placed }
            if output.placed != hash { replacedOutputs[path] = nil }
        }
        return hash
    }

    private func fileHash(_ path: String) -> String? {
        guard let url = containedURL(path, create: false), let stamp = try? FileStamp.of(url) else { return nil }
        return fileHash(path, at: url, stamp: stamp)
    }

    /// The hash of the regular file at `url`, read only when its stamp is
    /// not the cached one. `stamp` is taken from `url` just before.
    private func fileHash(_ path: String, at url: URL, stamp: FileStamp) -> String? {
        guard stamp.isRegularFile else { return nil }
        if let cached = localCache[path], cached.stamp == stamp.cacheKey { return cached.hash }
        // Keyed by the stamp of the bytes read: a write during the read moves the ctime.
        guard let (data, read) = FileStamp.readRegularFile(url) else { return nil }
        let hash = SHA256.hex(data)
        localCache[path] = (read.cacheKey, hash)
        return hash
    }

    /// Every mirrored local file (same exclusions as the remote listing).
    /// The enumerator walks real directories only and each file's stamp is
    /// an lstat of the file itself, so no per-file containment check is
    /// needed: a link is never read, and one met on the way is not entered.
    private func localHashes() -> [String: String] {
        var hashes: [String: String] = [:]
        let root = mirror.root
        guard let enumerator = FileManager.default.enumerator(
            at: root, includingPropertiesForKeys: nil, options: [], errorHandler: nil) else { return [:] }
        let rootPath = root.standardizedFileURL.path
        while let url = enumerator.nextObject() as? URL {
            if RemoteSyncRules.isExcluded(name: url.lastPathComponent) {
                enumerator.skipDescendants(of: url)
                continue
            }
            guard let stamp = try? FileStamp.of(url), stamp.isRegularFile else { continue }
            guard stamp.size < Int64(RemoteSyncRules.maximumFileSize) else { continue }
            let path = devicePath(for: String(url.standardizedFileURL.path.dropFirst(rootPath.count + 1)))
            guard RemoteSyncRules.isSafeRelativePath(path),
                  let hash = localHash(path, at: url, stamp: stamp) else { continue }
            hashes[path] = hash
        }
        return hashes
    }

    /// `localHashes()` for just `paths`, which a single edit wrote.
    private func localHashes(only paths: Set<String>) -> [String: String] {
        var hashes: [String: String] = [:]
        for path in paths where !RemoteSyncRules.isExcludedPath(path) {
            guard let url = containedURL(path, create: false), let stamp = try? FileStamp.of(url),
                  stamp.isRegularFile, stamp.size < Int64(RemoteSyncRules.maximumFileSize),
                  let hash = localHash(path, at: url, stamp: stamp) else { continue }
            hashes[path] = hash
        }
        return hashes
    }

    /// Moves a staged regular file into the mirror, replacing the old one.
    /// `hash` is that of the staged bytes. Returns which file now sits
    /// there: the staged one, renamed.
    @discardableResult
    private func place(_ staged: URL, at path: String, hash: String) throws -> FileIdentity {
        guard let destination = containedURL(path, create: true) else {
            throw SSHError.remote(status: -1, message: "\(path) is not inside the project folder.")
        }
        // Taken from the staged file, which only this engine touches: a
        // stat of the destination after the rename could see another
        // program's file saved there meanwhile.
        guard let before = try? FileStamp.of(staged) else {
            throw SSHError.remote(status: -1, message: "Could not update \(path): the download is gone.")
        }
        // rename(2) replaces atomically (a symlink at the final component
        // is replaced itself, not followed; a directory there fails);
        // staging sits beside the mirror on the same volume.
        guard rename(staged.path, Self.exactPath(path, at: destination)) == 0 else {
            throw SSHError.remote(status: -1, message: "Could not update \(path): \(String(cString: strerror(errno)))")
        }
        replacedOutputs[path] = nil
        // The rename moves the ctime but not the bytes: remember the hash
        // for the file now there, unless something else got in meanwhile.
        if let after = try? FileStamp.of(destination), after.identity == before.identity,
           after.size == before.size, after.modified == before.modified {
            localCache[path] = (after.cacheKey, hash)
        } else {
            localCache[path] = nil
        }
        return before.identity
    }

    private func saveManifest() throws {
        replacedOutputs = replacedOutputs.filter { manifest[$0.key] == $0.value.placed }
        var replacedInfo = stat()
        let replacedExists = lstat(mirror.replacedOutputsURL.path, &replacedInfo) == 0 || errno != ENOENT
        if !replacedOutputs.isEmpty || replacedExists {
            try JSONEncoder().encode(replacedOutputs).write(to: mirror.replacedOutputsURL, options: .atomic)
        }
        deviceNames.publish(files: manifest, directories: knownDeviceDirs)
        // A path with another baseline by now, or with none, is settled.
        uncertain = uncertain.filter { manifest[$0.key] == $0.value }
        try JSONEncoder().encode(manifest.filter { uncertain[$0.key] == nil }).write(to: mirror.manifestURL, options: .atomic)
        saveHashCache()
    }

    /// Only hashes that are the synced baseline are kept: those are the
    /// ones the next launch asks for again. A failed write costs a rehash.
    private func saveHashCache() {
        guard cachesChanged else { return }
        let cache = HashCache(
            local: localCache.filter { manifest[$0.key] == $0.value.hash }.mapValues { .init(stamp: $0.stamp, hash: $0.hash) },
            device: remoteStats.filter { manifest[$0.key] == $0.value.hash }.mapValues { .init(stamp: $0.key, hash: $0.hash) },
            directories: knownDeviceDirs.values.sorted(), replaced: nil,
            fetched: fetchedOutputs.filter { manifest[$0.key] == $0.value })
        if (try? JSONEncoder().encode(cache).write(to: mirror.hashCacheURL, options: .atomic)) != nil {
            cachesChanged = false
        }
    }
}

private extension FileStamp {
    /// What a cached hash is good for: the same file, size and times, as
    /// `FileStamp` compares them.
    var cacheKey: String { "\(identity.device) \(identity.inode) \(size) \(modified) \(changed)" }
}
