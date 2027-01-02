//! Port of `Packages/TexCore/Sources/GitCore/GitSupport.swift` — git
//! porcelain/log parsing and argv builders for the Git Integration panel.
//! Pure functions only; the shell runs the produced argv off-thread.

use std::ops::Range;

/// One entry of `git status --porcelain=v1`: what happened to a path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GitChangeKind {
    Modified,
    Added,
    Deleted,
    Renamed,
    Copied,
    TypeChanged,
    Untracked,
    Conflicted,
}

impl GitChangeKind {
    /// Status letter shown next to the file name (VSCode-style badge).
    pub fn badge(self) -> &'static str {
        match self {
            Self::Modified => "M",
            Self::Added => "A",
            Self::Deleted => "D",
            Self::Renamed => "R",
            Self::Copied => "C",
            Self::TypeChanged => "T",
            Self::Untracked => "U",
            Self::Conflicted => "!",
        }
    }
}

/// A changed path, staged or unstaged (`original_path` only for renames/copies).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitChange {
    pub path: String,
    pub original_path: Option<String>,
    pub kind: GitChangeKind,
    pub staged: bool,
}

/// One row of the commit graph (`git log` summary + ref decorations).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitCommit {
    pub hash: String,
    pub subject: String,
    pub author: String,
    /// Author date in Unix seconds; the panel formats its age with `relative_age`.
    pub committed_at: i64,
    /// Branch/tag decorations (`main`, `origin/main`, `tag: v1.2.0`, …).
    pub refs: Vec<String>,
    pub is_head: bool,
    /// Full 40-char id — `hash` is abbreviated for display only.
    pub full_hash: String,
    /// `%B` — subject + body, for "Copy Commit Message".
    pub message: String,
}

/// Extra commit-scope state captured alongside `GitStatus` so Commit refuses
/// when an in-progress merge/cherry-pick/revert starts or changes, when
/// `HEAD` switches between detached and a literal branch named `HEAD`, or
/// when the staged/worktree file bytes that Commit would record change.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CommitGuardState {
    /// True when `HEAD` is detached (`## HEAD (no branch)` or no symbolic ref).
    pub detached_head: bool,
    /// Full symbolic ref name when attached (e.g. `refs/heads/main` or `refs/heads/HEAD`).
    pub symbolic_head: Option<String>,
    /// Active `MERGE_HEAD` OID, if a merge is in progress.
    pub merge_head: Option<String>,
    /// Active `CHERRY_PICK_HEAD` OID, if a cherry-pick is in progress.
    pub cherry_pick_head: Option<String>,
    /// Active `REVERT_HEAD` OID, if a revert is in progress.
    pub revert_head: Option<String>,
    /// Content fingerprint of the index entries (staged commit) or tracked
    /// worktree files (`commit -am`) that Commit would record.
    pub content_fingerprint: Option<String>,
}

/// Repository snapshot for the Git Integration panel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitStatus {
    pub root: String,
    pub repo_name: String,
    /// Current branch, or `HEAD` when detached.
    pub branch: String,
    /// The reviewed HEAD object, absent on an unborn branch.
    pub head_oid: Option<String>,
    pub upstream: Option<String>,
    pub ahead: u32,
    pub behind: u32,
    pub staged: Vec<GitChange>,
    pub unstaged: Vec<GitChange>,
    /// Tracked or staged entries left out of `staged`/`unstaged` because
    /// their names are not UTF-8. A commit would include them unseen.
    pub hidden: usize,
    /// The part of `hidden` with a staged change.
    pub hidden_staged: usize,
    /// `MERGE_HEAD` exists. Porcelain output does not say so: whoever reads
    /// the `CommitGuardState` sets it.
    pub merging: bool,
}

/// A changed path inside one commit (`git show --name-status`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitCommitFile {
    pub path: String,
    /// The old name of a rename, from `parse_commit_files`. A copy leaves its
    /// source alone, so it carries none.
    pub original_path: Option<String>,
    pub kind: GitChangeKind,
}

/// One text line on one side of a side-by-side diff.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GitDiffLineKind {
    Context,
    Removed,
    Added,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitDiffLine {
    pub number: u32,
    pub text: String,
    pub kind: GitDiffLineKind,
}

/// A row of a commit diff. `Pair` rows render side by side — removed
/// lines on the left, added on the right, context on both; a `None`
/// side means that column stays empty for the row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GitDiffRow {
    /// `diff --git`, `index`, `---`/`+++`, mode/rename notes, "Binary
    /// files differ" — shown dimmed across the full width.
    Meta(String),
    /// `@@ -a,b +c,d @@` section divider.
    Hunk(String),
    Pair {
        left: Option<GitDiffLine>,
        right: Option<GitDiffLine>,
    },
}

/// One aligned side-by-side row, used inside collapsed folds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitDiffPair {
    pub left: Option<GitDiffLine>,
    pub right: Option<GitDiffLine>,
}

/// Render item for the diff viewer — `Pair` is a visible row, `Fold` a
/// collapsed run of unchanged lines (expandable), `Gap` a hunk boundary
/// covering lines git did not emit, `Note` a dimmed informational line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GitDiffItem {
    Pair {
        left: Option<GitDiffLine>,
        right: Option<GitDiffLine>,
    },
    Fold { id: u32, pairs: Vec<GitDiffPair> },
    Gap { old_lines: u32 },
    Note(String),
}

/// One file's rendered diff inside a commit diff session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitDiffFileSection {
    pub file: GitCommitFile,
    pub binary: bool,
    pub rows: Vec<GitDiffRow>,
}

impl GitDiffFileSection {
    /// VSCode-style `+added −removed` counts for the file header.
    pub fn additions(&self) -> usize {
        self.rows
            .iter()
            .filter(|r| match r {
                GitDiffRow::Pair { right: Some(l), .. } => l.kind == GitDiffLineKind::Added,
                _ => false,
            })
            .count()
    }
    pub fn deletions(&self) -> usize {
        self.rows
            .iter()
            .filter(|r| match r {
                GitDiffRow::Pair { left: Some(l), .. } => l.kind == GitDiffLineKind::Removed,
                _ => false,
            })
            .count()
    }
}

pub fn top_level_args() -> [&'static str; 2] {
    ["rev-parse", "--show-toplevel"]
}

/// True when the error `top_level_args` printed under `LC_ALL=C` says the
/// folder is in no repository: git searched `(or any of the parent
/// directories)`, or `(or any parent up to mount point …)`. Any other failure
/// (dubious ownership, a broken `.git`) is a repository git refuses, not a
/// missing one. So is `not a git repository: <path>`, for a worktree or
/// submodule whose repository was moved (R12L-08).
pub fn is_not_repository(stderr: &str) -> bool {
    stderr.to_ascii_lowercase().contains("not a git repository (or any")
}

/// The repository root printed by `top_level_args`. Only the one protocol
/// newline is removed: a folder name may itself end in a space. A root that
/// is not UTF-8 is refused, since every later command would run in a
/// lossily converted (possibly sibling) folder.
pub fn parse_top_level(stdout: &[u8]) -> Result<String, String> {
    let line = stdout.strip_suffix(b"\n").unwrap_or(stdout);
    match std::str::from_utf8(line) {
        Ok(root) if !root.is_empty() => Ok(root.to_owned()),
        Ok(_) => Err("Git did not report a repository folder.".into()),
        Err(_) => Err(format!(
            "Pitex cannot use the repository folder {} because its name is not valid UTF-8.",
            String::from_utf8_lossy(line)
        )),
    }
}
/// Porcelain status. `--untracked-files=normal` (git's own default) lists a
/// wholly untracked directory as one line. `-uall` walks every file inside
/// it, which hangs a machine when a repository root is `$HOME` and Downloads
/// is untracked. The Swift `GitSupport.statusArgs` array is this list.
pub fn status_args() -> [&'static str; 6] {
    [
        "--no-optional-locks",
        "status",
        "--porcelain=v1",
        "-z",
        "--branch",
        "--untracked-files=normal",
    ]
}
pub fn branch_args() -> [&'static str; 2] {
    ["branch", "--format=%(refname:short)"]
}
/// A cheap history fingerprint, including a detached HEAD. Reading refs
/// also provides local branch names without starting a second process.
pub fn refs_args() -> [&'static str; 2] {
    ["show-ref", "--head"]
}

pub fn history_refs(raw: &str) -> String {
    raw.lines()
        .filter(|line| !line.split_once(' ').map_or(false, |(_, name)| name.starts_with("refs/notes/")))
        .collect::<Vec<_>>()
        .join("\n")
}

pub fn branches_from_refs(raw: &str) -> Vec<String> {
    raw.lines()
        .filter_map(|line| line.split_once(' ')?.1.strip_prefix("refs/heads/").map(String::from))
        .collect()
}

/// Only these commands can rewrite saved files; index/ref-only commands
/// need a Git refresh but do not need a remote mirror download.
pub fn changes_worktree(args: &[String]) -> bool {
    match args.first().map(String::as_str) {
        Some("pull" | "switch" | "checkout" | "checkout-index" | "clean" | "merge" | "rebase" | "cherry-pick" | "revert" | "commit") => true,
        Some("restore" | "rm") => !args.iter().any(|a| a == "--staged" || a == "--cached"),
        Some("reset") => args.iter().any(|a| matches!(a.as_str(), "--hard" | "--merge" | "--keep")),
        Some("stash") => matches!(args.get(1).map(String::as_str), Some("push" | "pop" | "apply")),
        _ => false,
    }
}
/// For every `log` and `show` whose output Pitex reads: `log.showSignature`
/// puts the check of a signed commit in front of it (R12M-38).
const NO_SIGNATURE: &str = "--no-show-signature";

/// `hash | author | unix time | decorations | subject`, records separated
/// by \x1e — parsing survives spaces/newlines inside subjects.
pub fn log_args(limit: usize) -> [String; 8] {
    [
        "log".into(),
        NO_SIGNATURE.into(),
        // `git-ai` authorship notes live under refs/notes — not user
        // history, so the graph skips them (`--exclude` must precede
        // the `--all` it filters).
        "--exclude=refs/notes/*".into(),
        "--all".into(),
        "--topo-order".into(),
        "-n".into(),
        limit.to_string(),
        "--pretty=tformat:%h%x1f%an%x1f%at%x1f%D%x1f%s%x1f%H%x1f%B%x1e".into(),
    ]
}

/// "3 hours ago", with Git's thresholds for `--date=relative`.
pub fn relative_age(then: i64, now: i64) -> String {
    let seconds = (now - then).max(0);
    let (count, unit) = match seconds {
        0..=89 => (seconds, "second"),
        90..=5399 => ((seconds + 30) / 60, "minute"),
        5400..=129_599 => ((seconds + 1800) / 3600, "hour"),
        129_600..=1_209_599 => ((seconds + 43_200) / 86_400, "day"),
        1_209_600..=6_047_999 => ((seconds + 302_400) / 604_800, "week"),
        6_048_000..=31_535_999 => ((seconds + 1_296_000) / 2_592_000, "month"),
        _ => ((seconds + 15_768_000) / 31_536_000, "year"),
    };
    format!("{count} {unit}{} ago", if count == 1 { "" } else { "s" })
}

/// Encodes `path` as a Git literal pathspec so glob characters (`[1]`, `*`, `?`)
/// and leading colons (`:foo.tex`) match only that exact file.
pub fn literal_pathspec(path: &str) -> String {
    format!(":(literal){path}")
}

pub fn stage_args(path: &str) -> [String; 3] {
    ["add".into(), "--".into(), literal_pathspec(path)]
}
/// `stage_args` for a path the index holds: a plain `add` stages a tracked
/// file in an ignored folder but still fails over the ignored folder.
pub fn stage_tracked_args(path: &str) -> [String; 4] {
    ["add".into(), "-u".into(), "--".into(), literal_pathspec(path)]
}
/// Stage for one Changes row; every kind but untracked is in the index.
pub fn stage_change_args(change: &GitChange) -> Vec<String> {
    if change.kind == GitChangeKind::Untracked {
        stage_args(&change.path).to_vec()
    } else {
        stage_tracked_args(&change.path).to_vec()
    }
}
/// `restore --staged` fails on repositories with no commits — callers
/// retry with `reset HEAD --` (see `unstage_fallback_args`).
pub fn unstage_args(change: &GitChange) -> Vec<String> {
    let mut args = vec!["restore".into(), "--staged".into(), "--".into()];
    args.extend(unstage_pathspecs(change));
    args
}
pub fn unstage_fallback_args(change: &GitChange) -> Vec<String> {
    let mut args = vec!["reset".into(), "HEAD".into(), "--".into()];
    args.extend(unstage_pathspecs(change));
    args
}
fn unstage_pathspecs(change: &GitChange) -> impl Iterator<Item = String> + '_ {
    row_names(change).map(|path| literal_pathspec(path))
}
/// The names a row action resets or checks out. A staged rename is two
/// index entries: the old name's deletion and the new name. A copy leaves
/// its original's entry alone.
fn row_names(change: &GitChange) -> impl Iterator<Item = &String> {
    let original = change.original_path.as_ref().filter(|_| change.kind == GitChangeKind::Renamed);
    original.into_iter().chain([&change.path])
}

/// Every Changes-row action acts on the row as the panel listed it, seconds
/// ago: the file may since be a folder, staged, resolved or gone. The worker
/// reads `status_args` right before the first mutation and stops on
/// `refusal`. A pathspec selects a whole folder at a row's name, so a reset,
/// checkout or add there would also take the files under that folder.
/// Without `--untracked-files=all`, status hides an untracked folder whose
/// name is still a file in the index.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RowGuard {
    row: GitChange,
    /// Unstage only touches the index, so only index entries count.
    indexed_only: bool,
    /// A staged row's worktree column as `shown` listed it. Discard checks
    /// HEAD out over the file or deletes it, so worktree bytes saved after
    /// the list, which no row displayed, would be lost.
    worktree: Option<GitChangeKind>,
}

/// Discard checks out over any file under the name, ignored ones too; Stage
/// and Accept Ours/Theirs read or write the worktree there as well. `shown`
/// is the status the row was listed from.
pub fn row_guard(change: &GitChange, shown: &GitStatus) -> RowGuard {
    RowGuard {
        row: change.clone(),
        indexed_only: false,
        worktree: worktree_column(shown, &change.path),
    }
}
pub fn unstage_guard(change: &GitChange) -> RowGuard {
    RowGuard {
        row: change.clone(),
        indexed_only: true,
        worktree: None,
    }
}

fn worktree_column(status: &GitStatus, path: &str) -> Option<GitChangeKind> {
    status.unstaged.iter().find(|change| change.path == path).map(|change| change.kind)
}

/// Status lists a wholly untracked folder as one `dir/` row; its files are
/// what the row deletes.
fn is_untracked_folder(change: &GitChange) -> bool {
    change.kind == GitChangeKind::Untracked && change.path.ends_with('/')
}

impl RowGuard {
    /// A copy's source is read too, so status pairs the two names again.
    fn names(&self) -> impl Iterator<Item = &String> {
        self.row.original_path.iter().chain([&self.row.path])
    }

    /// A folder row needs only its own `dir/` line back; listing every file
    /// under it is the walk `status_args` avoids.
    pub fn status_args(&self) -> Vec<String> {
        let untracked = if is_untracked_folder(&self.row) { "--untracked-files=normal" } else { "--untracked-files=all" };
        let mut args: Vec<String> =
            ["--no-optional-locks", "status", "--porcelain=v1", "-z", untracked, "--ignored", "--"].map(String::from).to_vec();
        args.extend(self.names().map(|name| literal_pathspec(name)));
        args
    }

    /// The error to show when `status_args` output lists an entry under one
    /// of the names, lists a non-directory entry at one of their parents, or
    /// no longer lists the row as it was shown.
    /// Accepts raw bytes (`&[u8]`) as well as `&str`/`&String` so callers can
    /// avoid lossy UTF-8 decoding before checking row guards.
    pub fn refusal(&self, raw: impl AsRef<[u8]>) -> Option<String> {
        let raw = raw.as_ref();
        if !is_untracked_folder(&self.row) {
            if let Some(error) = self.entry_inside(raw) {
                return Some(error);
            }
        }
        if let Some(error) = self.parent_in_the_way(raw) {
            return Some(error);
        }
        let now = parse_status(raw, "");
        // A file deleted since holds nothing that Discard could lose.
        let worktree = worktree_column(&now, &self.row.path);
        let worktree_changed = self.row.staged
            && !self.indexed_only
            && worktree != self.worktree
            && worktree != Some(GitChangeKind::Deleted);
        let rows = if self.row.staged {
            now.staged
        } else {
            now.unstaged
        };
        (worktree_changed || !rows.contains(&self.row)).then(|| self.changed_message())
    }

    /// Whether the action writes HEAD over what lies at the row's name or
    /// deletes it. A staged deletion only puts back a file that is missing.
    pub fn replaces_worktree(&self) -> bool {
        self.row.staged && !self.indexed_only && self.row.kind != GitChangeKind::Deleted
    }

    /// The error for a row that `replaces_worktree` when `status_args` output
    /// lists an edit of the same file that is not staged.
    pub fn unstaged_edit_refusal(&self, status: &[u8]) -> Option<String> {
        worktree_column(&parse_status(status, ""), &self.row.path)
            .filter(|&kind| kind != GitChangeKind::Deleted)
            .map(|_| format!("'{}' also has unstaged edits. Stage or discard them first, then try again.", self.row.path))
    }

    /// Whether `snapshot_index_args` output holds the row as a submodule.
    pub fn is_submodule(&self, index: &[u8]) -> bool {
        lists_submodule(index, &self.row.path)
    }

    /// Whether Discard of a submodule's row only resets the commit it records,
    /// which leaves the files in its folder alone.
    pub fn resets_recorded_commit(&self, status: &[u8]) -> bool {
        self.row.kind == GitChangeKind::Modified
            && worktree_column(&parse_status(status, ""), &self.row.path) != Some(GitChangeKind::TypeChanged)
    }

    /// `submodule_work_args` for a Discard of the row. `git rm` keeps the
    /// history of the top-level submodule repository, a checkout does not.
    pub fn submodule_work_args(&self) -> Vec<String> {
        submodule_work_args(&self.row.path, self.row.kind != GitChangeKind::TypeChanged)
    }

    /// The error when `submodule_work_args` finds something to lose.
    pub fn submodule_work_message(&self) -> String {
        format!("Cannot change '{}': the submodule's folder holds work that would be lost. Commit, move or remove it there first; nothing was changed.", self.row.path)
    }

    pub fn changed_message(&self) -> String {
        format!("Cannot change '{}': it changed after the list was shown. Check the list again; nothing was changed.", self.row.path)
    }

    /// What a confirmation binds to, with `snapshot_index_args` and the
    /// `hash_object_args` of `snapshot_files`: every entry under the
    /// row's names, each untracked file on its own line. Ignored files are
    /// left out, as Discard leaves them alone.
    pub fn snapshot_status_args(&self) -> Vec<String> {
        let mut args: Vec<String> =
            ["--no-optional-locks", "status", "--porcelain=v1", "-z", "--untracked-files=all", "--"].map(String::from).to_vec();
        args.extend(self.names().map(|name| literal_pathspec(name)));
        args
    }

    /// Whether the row is a wholly untracked folder, which may hold a nested
    /// repository.
    pub fn is_untracked_folder(&self) -> bool {
        is_untracked_folder(&self.row)
    }

    /// The error for Discard when `snapshot_status_args` output lists a nested
    /// repository, the only untracked entry it prints as `dir/`. `git clean`
    /// skips one without failing, and nothing here may delete its history.
    pub fn nested_repository_refusal(&self, raw: &[u8]) -> Option<String> {
        let nested = porcelain_records_bytes(raw).find_map(|field| field.strip_prefix(b"?? ").filter(|path| path.ends_with(b"/")))?;
        Some(format!(
            "Cannot discard '{}': '{}' is a separate Git repository. Manage it on its own; nothing was changed.",
            self.row.path,
            String::from_utf8_lossy(nested)
        ))
    }

    pub fn snapshot_index_args(&self) -> Vec<String> {
        let mut args: Vec<String> = ["ls-files", "--stage", "-z", "--"].map(String::from).to_vec();
        args.extend(self.names().map(|name| literal_pathspec(name)));
        args
    }

    /// Repository-relative paths whose worktree entries Discard would rewrite
    /// or remove for a non-untracked-folder row.
    pub fn worktree_paths(&self) -> Vec<&str> {
        if self.indexed_only || is_untracked_folder(&self.row) {
            return Vec::new();
        }
        row_names(&self.row).map(String::as_str).collect()
    }

    /// Error message when a non-empty real directory (or nested Git repository)
    /// stands at a non-submodule row's path.
    pub fn non_empty_directory_message(&self, offending: &str) -> String {
        format!(
            "Cannot discard '{}': '{}' is a non-empty folder (or nested Git repository) in place of a tracked file. Move it away first; nothing was changed.",
            self.row.path, offending
        )
    }

    /// Checks whether any parent component of the row's names exists in the
    /// worktree as a non-directory (regular file, symlink — including a symlink
    /// to a directory — or special file). Missing parents are allowed so
    /// Discard can recreate them; real directories are allowed without walking
    /// their contents. Returns `None` for index-only actions or paths without
    /// a parent component. Runs as a git alias so local and remote runners
    /// check all parents in one round trip.
    pub fn parent_blocking_args(&self) -> Option<Vec<String>> {
        if self.indexed_only {
            return None;
        }
        let parents = self.parent_paths();
        if parents.is_empty() {
            return None;
        }
        let alias = concat!(
            "alias.pitex-parent-blocking=!f() { shift; ",
            "for p in \"$@\"; do ",
            "if [ -L \"$p\" ] || { [ -e \"$p\" ] && [ ! -d \"$p\" ]; }; then ",
            "printf '%s\\0' \"$p\"; ",
            "fi; done; }; f"
        );
        let mut args: Vec<String> = ["-c", alias, "pitex-parent-blocking", "--"]
            .map(String::from)
            .to_vec();
        args.extend(parents.into_iter().map(String::from));
        Some(args)
    }

    /// Parses the NUL-terminated parent paths printed by `parent_blocking_args`
    /// and returns the refusal for the first blocking parent, if any.
    pub fn parent_blocking_refusal(&self, raw: &[u8]) -> Option<String> {
        raw.split(|&byte| byte == 0)
            .find_map(|parent| self.blocking_parent_error(parent))
    }

    fn parent_paths(&self) -> Vec<&str> {
        let mut parents = Vec::new();
        for name in self.names() {
            let trimmed = name.trim_end_matches('/');
            for (idx, _) in trimmed.match_indices('/') {
                let parent = &trimmed[..idx];
                if !parent.is_empty() && !parents.contains(&parent) {
                    parents.push(parent);
                }
            }
        }
        parents
    }

    fn parent_in_the_way(&self, raw: &[u8]) -> Option<String> {
        for field in porcelain_records_bytes(raw) {
            let (Some(&[x, y, b' ']), Some(path)) = (field.get(..3), field.get(3..)) else { continue };
            if self.indexed_only && matches!(x, b' ' | b'?' | b'!') {
                continue;
            }
            // A deleted parent (`D ` or ` D`) is absent in the worktree, not a
            // file standing in the way of a child path.
            let absent = (y == b'D' && x != b'U') || (x == b'D' && y == b' ');
            if absent || path.is_empty() || path.ends_with(b"/") {
                continue;
            }
            if let Some(error) = self.blocking_parent_error(path) {
                return Some(error);
            }
        }
        None
    }

    fn blocking_parent_error(&self, parent: &[u8]) -> Option<String> {
        if parent.is_empty() || parent.ends_with(b"/") {
            return None;
        }
        let child = |name: &&String| {
            name.trim_end_matches('/')
                .as_bytes()
                .strip_prefix(parent)
                .is_some_and(|rest| rest.starts_with(b"/"))
        };
        let name = self.names().find(child)?;
        let display = String::from_utf8_lossy(parent);
        Some(format!("Cannot change '{name}': '{display}' is in its place. Move it first; nothing was changed."))
    }

    fn entry_inside(&self, raw: &[u8]) -> Option<String> {
        for field in porcelain_records_bytes(raw) {
            let (Some(&x), Some(path)) = (field.first(), field.get(3..)) else { continue };
            if self.indexed_only && matches!(x, b' ' | b'?' | b'!') {
                continue;
            }
            let inside = |name: &&String| {
                path.strip_prefix(name.as_bytes())
                    .is_some_and(|rest| rest.starts_with(b"/"))
            };
            if let Some(name) = self.names().find(inside) {
                let display = String::from_utf8_lossy(path);
                return Some(format!("Cannot change '{name}': '{display}' is in its place. Move it first; nothing was changed."));
            }
        }
        None
    }
}

/// The mode of a submodule's index entry.
const SUBMODULE_MODE: &str = "160000";

struct IndexEntry<'a> {
    mode: &'a str,
    oid: &'a str,
    stage: &'a str,
}

/// The entries of exactly `path` in `ls-files --stage -z` or `ls-files -u -z`
/// output. A pathspec also selects the files under a folder of that name.
fn index_entries<'a>(raw: &'a [u8], path: &'a str) -> impl Iterator<Item = IndexEntry<'a>> {
    raw.split(|&byte| byte == 0).filter_map(move |entry| {
        let tab = entry.iter().position(|&byte| byte == b'\t')?;
        if &entry[tab + 1..] != path.as_bytes() {
            return None;
        }
        let mut fields = std::str::from_utf8(&entry[..tab]).ok()?.split(' ');
        Some(IndexEntry { mode: fields.next()?, oid: fields.next()?, stage: fields.next()? })
    })
}

/// Whether `path` is a submodule in the index, or in a version of its conflict.
pub fn lists_submodule(raw: &[u8], path: &str) -> bool {
    index_entries(raw, path).any(|entry| entry.mode == SUBMODULE_MODE)
}

/// Checks whether any of `paths` exists in the worktree as a real (non-symlink)
/// directory that is non-empty or unreadable, printing each offending path
/// NUL-terminated. Runs as a git alias so remote runners check in one round trip.
pub fn non_empty_dir_check_args(paths: &[&str]) -> Vec<String> {
    let alias = concat!(
        "alias.pitex-non-empty-dir=!f() { shift; ",
        "for p in \"$@\"; do ",
        "q=$p; case $p in -*) q=\"./$p\" ;; esac; ",
        "if [ -d \"$q\" ] && [ ! -L \"$q\" ]; then ",
        "out=$(ls -A -- \"$q\" 2>&1 && printf x); ",
        "if [ $? -ne 0 ] || [ \"$out\" != x ]; then ",
        "printf '%s\\0' \"$p\"; ",
        "fi; fi; done; }; f"
    );
    let mut args: Vec<String> = ["-c", alias, "pitex-non-empty-dir", "--"]
        .map(String::from)
        .to_vec();
    args.extend(paths.iter().map(|p| (*p).to_string()));
    args
}

/// Parses the NUL-terminated paths printed by `non_empty_dir_check_args`.
pub fn parse_non_empty_dir_output(raw: &[u8]) -> Vec<String> {
    raw.split(|&byte| byte == 0)
        .filter(|entry| !entry.is_empty())
        .map(|entry| String::from_utf8_lossy(entry).into_owned())
        .collect()
}

/// Refusal when Accept Ours/Theirs would check out a file over a non-empty
/// directory (or nested Git repository).
pub fn non_empty_folder_conflict_message(path: &str) -> String {
    format!(
        "'{path}' is a folder that is not empty, and the version to accept is a file. Move the folder away first; nothing was changed."
    )
}

/// Exits with 0 when deleting the submodule folder at `path` loses nothing: it
/// is missing or empty, or its repository and every nested repository inside it
/// has no change, no untracked file, and no ignored entry, whatever
/// `status.showUntrackedFiles` or `submodule.<name>.ignore` hides. Every
/// nested `.git` entry below `path` must be a regular gitfile whose resolved
/// gitdir lies outside `path`; at the top level, a `.git` directory is allowed
/// only when `keeps_history` is true, and a top-level gitfile must likewise
/// resolve outside `path`. A git alias so that it runs on a device in one
/// command.
pub fn submodule_work_args(path: &str, keeps_history: bool) -> Vec<String> {
    let alias = concat!(
        "alias.pitex-submodule-work=!w() { ",
        "[ -r \"$1\" ] && [ -x \"$1\" ] || return 1; ",
        "if [ -e \"$1/.git\" ] || [ -L \"$1/.git\" ]; then ",
        "[ ! -L \"$1/.git\" ] || return 1; ",
        "if [ -f \"$1/.git\" ]; then ",
        "gd=$(git --no-optional-locks -C \"$1\" rev-parse --absolute-git-dir) || return 1; ",
        "[ -n \"$gd\" ] || return 1; ",
        "case \"$gd\" in \"$top\"|\"$top\"/*) return 1;; esac; ",
        "elif [ \"$2\" = 1 ] && [ \"$k\" = -e ] && [ -d \"$1/.git\" ]; then ",
        ":; ",
        "else return 1; fi; ",
        "s=$(git -c status.showUntrackedFiles=all --no-optional-locks -C \"$1\" status --porcelain --untracked-files=all --ignore-submodules=none --ignored=matching) || return 1; ",
        "[ -z \"$s\" ] || return 1; ",
        "fi; ",
        "for e in \"$1\"/* \"$1\"/.[!.]* \"$1\"/..?*; do ",
        "case \"$e\" in */.git) continue;; esac; ",
        "if [ ! -L \"$e\" ] && [ -d \"$e\" ]; then w \"$e\" 0 || return 1; fi; ",
        "done; return 0; }; ",
        "f() { shift; unset $(git rev-parse --local-env-vars); ",
        "if [ -L \"$2\" ] || [ ! -d \"$2\" ]; then exit 0; fi; ",
        "if [ ! -e \"$2/.git\" ] && [ ! -L \"$2/.git\" ]; then ",
        "s=$(ls -A -- \"$2\") && [ -z \"$s\" ]; exit $?; fi; ",
        "[ ! -L \"$2/.git\" ] || exit 1; ",
        "top=$(git --no-optional-locks -C \"$2\" rev-parse --show-toplevel) || exit 1; ",
        "[ -n \"$top\" ] || exit 1; ",
        "k=$1; w \"$2\" 1; }; f"
    );
    let repository = if keeps_history { "-e" } else { "-f" };
    ["-c", alias, "pitex-submodule-work", "--", repository, path].map(String::from).to_vec()
}

/// The `XY path` records of `status --porcelain=v1 -z` output as raw bytes.
/// A rename or copy, in the index (`R `) or in the worktree (` R`), is
/// followed by its source name as a field of its own, which is skipped.
fn porcelain_records_bytes(raw: &[u8]) -> impl Iterator<Item = &[u8]> {
    let mut fields = raw.split(|&byte| byte == 0);
    std::iter::from_fn(move || {
        let field = fields.next()?;
        if field.iter().take(2).any(|&status| matches!(status, b'R' | b'C')) {
            fields.next();
        }
        Some(field)
    })
}
/// Raw-byte counterpart of `snapshot_files`: returns the exact raw path bytes
/// of every present worktree file listed in `status --porcelain=v1 -z` output
/// without lossy UTF-8 conversion, avoiding `U+FFFD` sibling collisions.
pub fn snapshot_files_bytes(raw: &[u8]) -> Vec<Vec<u8>> {
    let mut files = Vec::new();
    for field in porcelain_records_bytes(raw) {
        let (Some(&[x, y, b' ']), Some(path)) = (field.get(..3), field.get(3..)) else { continue };
        let absent = (y == b'D' && x != b'U') || (x == b'D' && y == b' ');
        if !absent && !path.is_empty() && !path.ends_with(b"/") {
            files.push(path.to_vec());
        }
    }
    files
}
/// The worktree files `RowGuard::snapshot_status_args` output lists; a
/// deleted file has no content to read, and a nested repository's `dir/`
/// line is not a file.
pub fn snapshot_files(raw: &str) -> Vec<String> {
    snapshot_files_bytes(raw.as_bytes())
        .into_iter()
        .filter_map(|bytes| String::from_utf8(bytes).ok())
        .collect()
}
pub fn hash_object_args(files: &[String]) -> Vec<String> {
    let mut args: Vec<String> = ["hash-object", "--no-filters", "--"].map(String::from).to_vec();
    args.extend(files.iter().cloned());
    args
}
/// No-HEAD repos can only unstage by dropping the index entry; run it only
/// when `head_exists_args` fails.
pub fn unstage_no_head_args(path: &str) -> [String; 4] {
    ["rm".into(), "--cached".into(), "--".into(), literal_pathspec(path)]
}
pub fn head_exists_args() -> [&'static str; 4] {
    ["rev-parse", "-q", "--verify", "HEAD"]
}
pub fn stage_all_args() -> [&'static str; 2] {
    ["add", "--all"]
}
/// Path-scoped unstage so an in-progress merge (`MERGE_HEAD`) is never
/// silently dropped the way a pathless `git reset` would drop it.
pub fn unstage_all_args() -> [&'static str; 4] {
    ["restore", "--staged", "--", "."]
}
/// Unstages only the currently staged entries from `status` without touching
/// unmerged conflict entries (`UU`, etc.) during a conflicted merge.
/// Returns `None` when nothing is staged; otherwise one or more commands to
/// run in order.
pub fn unstage_all_staged_args(status: &GitStatus) -> Option<Vec<Vec<String>>> {
    unstage_all_with(status, ["restore", "--staged", "--"])
}
/// `reset` exists in git older than 2.23 and never drops `MERGE_HEAD` when
/// given paths.
pub fn unstage_all_fallback_args(status: &GitStatus) -> Option<Vec<Vec<String>>> {
    unstage_all_with(status, ["reset", "-q", "--"])
}
/// R9W-13, R10L-01: Windows refuses a command line over 32,767 characters,
/// so a long list is split across commands. A whole-tree pathspec would
/// also reset entries the panel does not list as staged (`git add -N`).
fn unstage_all_with(status: &GitStatus, command: [&str; 3]) -> Option<Vec<Vec<String>>> {
    if status.staged.is_empty() {
        return None;
    }
    let start = || command.map(String::from).to_vec();
    let mut commands = Vec::new();
    let mut current = start();
    let mut length = 0;
    for change in &status.staged {
        // A rename's two names stay in one command.
        let paths: Vec<String> = unstage_pathspecs(change).collect();
        let size: usize = paths.iter().map(|p| p.len() + 3).sum();
        if length + size > UNSTAGE_ALL_COMMAND_LIMIT && current.len() > command.len() {
            commands.push(std::mem::replace(&mut current, start()));
            length = 0;
        }
        length += size;
        current.extend(paths);
    }
    commands.push(current);
    Some(commands)
}

/// Room for the path list of one `git` command line, well below Windows'
/// 32,767-character limit.
const UNSTAGE_ALL_COMMAND_LIMIT: usize = 24_000;
/// Empties the index. Only for a repository with no commit yet: with a HEAD
/// it would stage the deletion of every tracked file.
pub fn unstage_all_no_head_args() -> [&'static str; 4] {
    ["rm", "-r", "--cached", "."]
}
/// Rejects `rev` or `main` values that `latexdiff-vc` would misparse as flags
/// or interpolate unsafely into its Perl `system(...)` shell commands.
pub fn validate_latexdiff_inputs(rev: &str, main: &str) -> Result<(), String> {
    if rev.is_empty()
        || rev.starts_with('-')
        || !rev.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return Err(format!("Cannot run latexdiff: unsupported revision '{rev}'."));
    }
    const SHELL_META: &str = "\"'`$;|&<>()!*?[]{}";
    if main.is_empty()
        || main.starts_with('-')
        || main.contains('/')
        || main.contains('\\')
        || main.chars().any(|c| c.is_control() || SHELL_META.contains(c))
    {
        return Err(format!(
            "Cannot run latexdiff on '{main}': filename cannot start with '-' or contain shell metacharacters."
        ));
    }
    Ok(())
}

/// `latexdiff-vc` argv marking up `main` (a file name in the working
/// directory) against `rev`, with `\input`/`\include` files flattened in.
/// Writes the marked-up source into `outdir` instead of the project directory.
pub fn latexdiff_args(rev: &str, main: &str, outdir: &str) -> Vec<String> {
    vec![
        "--git".into(),
        "--flatten".into(),
        format!("--dir={outdir}"),
        "-r".into(),
        rev.into(),
        main.into(),
    ]
}

/// `git read-tree` argv populating a temporary index from `rev` without
/// honoring `.gitattributes` `export-ignore` or `export-subst`.
pub fn latexdiff_read_tree_args(rev: &str) -> Vec<String> {
    vec!["read-tree".into(), rev.into()]
}

/// `git checkout-index` argv materializing files from a temporary index into
/// `prefix` (which must end with a path separator) with `core.symlinks=false`
/// so tracked symlinks are never created on disk.
pub fn latexdiff_checkout_index_args(prefix: &str, paths: Option<&[String]>) -> Vec<String> {
    let mut args = vec![
        "-c".into(),
        "core.symlinks=false".into(),
        "checkout-index".into(),
        "-f".into(),
        format!("--prefix={prefix}"),
    ];
    match paths {
        Some(paths) => {
            args.push("--".into());
            args.extend(paths.iter().cloned());
        }
        None => args.push("-a".into()),
    }
    args
}

/// `git archive` argv extracting `rev` as an uncompressed tar archive to
/// `archive_path` without invoking Perl `latexdiff-vc` or a shell.
pub fn latexdiff_archive_args(archive_path: &str, rev: &str) -> Vec<String> {
    vec![
        "archive".into(),
        "--format=tar".into(),
        "-o".into(),
        archive_path.into(),
        rev.into(),
        "--".into(),
    ]
}

/// Direct `latexdiff` argv comparing an unpacked historical file `old_main`
/// against `current_main` with `--flatten` and no `latexdiff-vc` shell wrapper.
pub fn latexdiff_direct_args(old_main: &str, current_main: &str) -> Vec<String> {
    vec![
        "--flatten".into(),
        "--".into(),
        old_main.into(),
        current_main.into(),
    ]
}

pub fn latexdiff_output(main: &str, rev: &str) -> String {
    format!("{}-diff{rev}.tex", main.strip_suffix(".tex").unwrap_or(main))
}

/// The `latexmk` option for the engine a build of the main file runs
/// (R12M-39). `build` is that engine when Pitex can read `command`. Any other
/// command is the user's: the engine it names counts (Tectonic is XeTeX),
/// then `document`, the main file's `% !TEX program`, then pdfLaTeX.
pub fn latexdiff_engine(build: Option<&str>, command: &str, document: Option<&str>) -> &'static str {
    let named = |text: &str| {
        let text = text.to_ascii_lowercase();
        let has = |names: &[&str]| names.iter().any(|name| text.contains(name));
        if has(&["xelatex", "-pdfxe", "tectonic"]) {
            Some("-pdfxe")
        } else if has(&["lualatex", "-pdflua"]) {
            Some("-pdflua")
        } else if has(&["pdflatex"]) || text.split_whitespace().any(|word| word == "-pdf") {
            Some("-pdf")
        } else {
            None
        }
    };
    [build, Some(command), document].into_iter().flatten().find_map(named).unwrap_or("-pdf")
}

/// `latexmk` argv typesetting the marked-up source into `outdir` with
/// `engine`. `-norc` prevents project-local `latexmkrc` files from executing
/// during an automatic comparison.
pub fn latexdiff_compile_args(engine: &str, diff_file: &str, outdir: &str) -> Vec<String> {
    vec![
        engine.into(),
        "-norc".into(),
        "-interaction=nonstopmode".into(),
        format!("-outdir={outdir}"),
        diff_file.into(),
    ]
}

/// `commit -a` stages tracked files only; untracked rows need an
/// explicit `add` first (same as VSCode's "Commit All").
pub fn commit_args(message: &str, all: bool) -> Vec<String> {
    if all {
        vec!["commit".into(), "-am".into(), message.into()]
    } else {
        vec!["commit".into(), "-m".into(), message.into()]
    }
}
fn is_live_output_path(path: &str) -> bool {
    path.starts_with(".pitex-live/") || path.contains("/.pitex-live/")
}

impl GitStatus {
    /// Staged entries that survive `untrack_live_output_args`: newly added or
    /// copied `.pitex-live` files disappear from the index instead of becoming
    /// a staged deletion.
    pub fn has_committable_staged_changes(&self) -> bool {
        self.staged.iter().any(|c| {
            !(is_live_output_path(&c.path)
                && matches!(c.kind, GitChangeKind::Added | GitChangeKind::Copied))
        })
    }

    /// A merge resolved to our side: no conflict and nothing staged are left,
    /// and only its commit is missing. Worktree edits are not part of it.
    pub fn concludes_merge(&self) -> bool {
        self.merging
            && !self.has_committable_staged_changes()
            && !self.unstaged.iter().any(|c| c.kind == GitChangeKind::Conflicted)
    }

    /// Commit records the index alone instead of `commit -a`.
    pub fn commits_index_only(&self) -> bool {
        self.has_committable_staged_changes() || self.concludes_merge()
    }

    /// Something the Commit button can commit: staged changes that survive
    /// untracking `.pitex-live`, or tracked unstaged changes it commits with
    /// `commit -a` when nothing else is staged. Not while a file is unmerged:
    /// `commit -a` would commit its conflict markers.
    /// Hidden entries the Commit button would commit: the staged ones, or
    /// with nothing visible staged (`commit -a`), every tracked one.
    pub fn hidden_in_commit(&self) -> usize {
        if self.commits_index_only() {
            self.hidden_staged
        } else {
            self.hidden
        }
    }

    pub fn has_committable_changes(&self) -> bool {
        // Hidden entries keep Commit enabled so it can say why it refuses.
        self.hidden > 0
            || self.commits_index_only()
            || (self.unstaged.iter().any(|c| c.kind != GitChangeKind::Untracked)
                && !self.unstaged.iter().any(|c| c.kind == GitChangeKind::Conflicted))
    }
}

/// Whether Commit would now take other files than the list it was pressed on
/// showed: `now` is the status read right before the commit. With nothing
/// staged Commit takes every tracked change, so a staged list emptied
/// meanwhile would widen it (R12M-04). `.pitex-live` files do not count, since
/// every commit untracks them first, unless a merge left them in conflict.
pub fn commit_scope_changed(shown: &GitStatus, now: &GitStatus) -> bool {
    fn scope(status: &GitStatus) -> Vec<&GitChange> {
        let staged = status.commits_index_only();
        let rows = if staged { &status.staged } else { &status.unstaged };
        let counts = |c: &&GitChange| match c.kind {
            GitChangeKind::Untracked => false,
            GitChangeKind::Conflicted => true,
            _ => !is_live_output_path(&c.path),
        };
        rows.iter().filter(counts).collect()
    }
    shown.branch != now.branch
        || shown.head_oid != now.head_oid
        || shown.commits_index_only() != now.commits_index_only()
        || scope(shown) != scope(now)
}

/// Full commit-guard comparison including active merge/cherry-pick/revert
/// heads, detached vs literal-branch `HEAD`, and staged/worktree content
/// fingerprints.
pub fn commit_scope_changed_with_state(
    shown: &GitStatus,
    shown_state: &CommitGuardState,
    now: &GitStatus,
    now_state: &CommitGuardState,
) -> bool {
    commit_scope_changed(shown, now)
        || shown_state.detached_head != now_state.detached_head
        || shown_state.symbolic_head != now_state.symbolic_head
        || shown_state.merge_head != now_state.merge_head
        || shown_state.cherry_pick_head != now_state.cherry_pick_head
        || shown_state.revert_head != now_state.revert_head
        || shown_state.content_fingerprint != now_state.content_fingerprint
}

/// True when `git status --porcelain=v1 -z --branch` reports a detached HEAD
/// (`## HEAD (no branch)`), as opposed to a literal branch named `HEAD`.
pub fn is_detached_head_status(raw: impl AsRef<[u8]>) -> bool {
    raw.as_ref()
        .split(|&byte| byte == 0)
        .find_map(|field| field.strip_prefix(b"## "))
        .is_some_and(|header| {
            let text = String::from_utf8_lossy(header);
            let branch = text.rfind(" [").map_or(text.as_ref(), |i| &text[..i]);
            let branch = branch.find("...").map_or(branch, |i| &branch[..i]);
            let branch = branch.strip_prefix("No commits yet on ").unwrap_or(branch);
            branch.starts_with("HEAD (")
        })
}

/// Reads symbolic `HEAD`, `HEAD` OID, `MERGE_HEAD` (every parent line for
/// octopus merges), `CHERRY_PICK_HEAD`, and `REVERT_HEAD` in one read-only git
/// process, without falling back to a literal `refs/heads/HEAD` branch on an
/// unborn orphan branch (R15L-22).
pub fn commit_state_args() -> Vec<String> {
    let alias = concat!(
        "alias.pitex-commit-state=!f() { ",
        "sym=$(git symbolic-ref -q HEAD 2>/dev/null || true); printf 'SYM=%s\\n' \"$sym\"; ",
        "h=$(git rev-parse -q --verify \"${sym:-HEAD}^{commit}\" 2>/dev/null || true); ",
        "printf 'HEAD=%s\\n' \"$h\"; ",
        "mhp=$(git rev-parse --git-path MERGE_HEAD 2>/dev/null || true); ",
        "if [ -n \"$mhp\" ] && [ -f \"$mhp\" ]; then ",
        "mh=''; while IFS= read -r l || [ -n \"$l\" ]; do ",
        "l=$(printf '%s' \"$l\" | tr -d ' \\t\\r' | tr '[:upper:]' '[:lower:]'); ",
        "[ -n \"$l\" ] && mh=\"${mh:+$mh,}$l\"; ",
        "done <\"$mhp\"; ",
        "else mh=$(git rev-parse -q --verify MERGE_HEAD 2>/dev/null || true); fi; ",
        "printf 'MERGE_HEAD=%s\\n' \"$mh\"; ",
        "for r in CHERRY_PICK_HEAD REVERT_HEAD; do ",
        "o=$(git rev-parse -q --verify \"$r\" 2>/dev/null || true); ",
        "printf '%s=%s\\n' \"$r\" \"$o\"; ",
        "done; }; f"
    );
    ["-c", alias, "pitex-commit-state"].map(String::from).to_vec()
}

/// Parses `commit_state_args` output into `(head_oid, CommitGuardState)`.
pub fn parse_commit_state(raw: &str) -> (Option<String>, CommitGuardState) {
    let mut head_oid = None;
    let mut state = CommitGuardState::default();
    for line in raw.lines() {
        let Some((key, value)) = line.split_once('=') else { continue };
        let value = value.trim();
        let value = (!value.is_empty()).then(|| value.to_string());
        match key {
            "SYM" => state.symbolic_head = value,
            "HEAD" => head_oid = value,
            "MERGE_HEAD" => state.merge_head = value,
            "CHERRY_PICK_HEAD" => state.cherry_pick_head = value,
            "REVERT_HEAD" => state.revert_head = value,
            _ => {}
        }
    }
    state.detached_head = state.symbolic_head.is_none() && head_oid.is_some();
    (head_oid, state)
}

/// Chunked `git ls-files --stage -z -- <paths...>` commands fingerprinting
/// the staged entries Commit will record (excluding `.pitex-live/**`).
/// Returns `None` when nothing committable is staged (`commit -am` mode).
pub fn commit_index_stage_args(status: &GitStatus) -> Option<Vec<Vec<String>>> {
    if !status.has_committable_staged_changes() {
        return None;
    }
    let command = ["ls-files", "--stage", "-z", "--"];
    let start = || command.map(String::from).to_vec();
    let mut commands = Vec::new();
    let mut current = start();
    let mut length = 0usize;
    let mut any = false;
    for change in &status.staged {
        if is_live_output_path(&change.path) {
            continue;
        }
        any = true;
        let paths: Vec<String> = row_names(change).map(|p| literal_pathspec(p)).collect();
        let size: usize = paths.iter().map(|p| p.len() + 3).sum();
        if length + size > UNSTAGE_ALL_COMMAND_LIMIT && current.len() > command.len() {
            commands.push(std::mem::replace(&mut current, start()));
            length = 0;
        }
        length += size;
        current.extend(paths);
    }
    if !any {
        return None;
    }
    commands.push(current);
    Some(commands)
}

/// Worktree files whose current bytes `commit -am` will stage and commit.
/// Empty when `commit -m` commits the index only.
pub fn commit_worktree_files(status: &GitStatus) -> Vec<String> {
    if status.commits_index_only() {
        return Vec::new();
    }
    let mut files: Vec<String> = status
        .unstaged
        .iter()
        .filter(|c| {
            !matches!(
                c.kind,
                GitChangeKind::Untracked | GitChangeKind::Deleted | GitChangeKind::Conflicted
            ) && !is_live_output_path(&c.path)
        })
        .map(|c| c.path.clone())
        .collect();
    files.sort();
    files.dedup();
    files
}

/// Filters `.pitex-live/**` entries out of raw `git ls-files --stage -z`
/// output so live build outputs never cause false commit-guard mismatches.
pub fn normalize_index_stage_output(raw: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(raw.len());
    for entry in raw.split(|&b| b == 0).filter(|e| !e.is_empty()) {
        if let Some(tab) = entry.iter().position(|&b| b == b'\t') {
            if let Ok(path) = std::str::from_utf8(&entry[tab + 1..]) {
                if is_live_output_path(path) {
                    continue;
                }
            }
        }
        out.extend_from_slice(entry);
        out.push(0);
    }
    out
}

pub fn untrack_live_output_args() -> [&'static str; 7] {
    [
        "rm",
        "-r",
        "-f",
        "--cached",
        "--ignore-unmatch",
        "--",
        ":(glob)**/.pitex-live/**",
    ]
}

/// If `commit -am` fails after `untrack_live_output_args` staged a deletion,
/// restore `.pitex-live` index entries from `HEAD` without touching the worktree
/// so retrying Commit still runs `commit -am` instead of dropping unstaged edits.
pub fn commit_failure_rollback_args(status: &GitStatus) -> Option<Vec<String>> {
    (!status.has_committable_staged_changes()).then(|| {
        ["reset", "-q", "HEAD", "--", ":(glob)**/.pitex-live/**"]
            .map(String::from)
            .to_vec()
    })
}

/// The Commit button: untrack any `.pitex-live` files committed by an
/// older Pitex without deleting them on disk, then commit staged changes
/// only (or tracked changes via `commit -a` when nothing else is staged).
/// Untracked files need an explicit stage, so build output or stray files
/// never slip into a commit. `None` when there is nothing to commit or no
/// message.
pub fn commit_steps(status: &GitStatus, message: &str) -> Option<Vec<Vec<String>>> {
    let message = message.trim();
    if message.is_empty() || status.hidden_in_commit() > 0 || !status.has_committable_changes() {
        return None;
    }
    Some(vec![
        untrack_live_output_args().map(String::from).to_vec(),
        commit_args(message, !status.commits_index_only()),
    ])
}
pub fn fetch_args() -> [&'static str; 3] {
    ["fetch", "--all", "--prune"]
}
pub fn pull_args() -> [&'static str; 1] {
    ["pull"]
}
pub fn push_args() -> [&'static str; 1] {
    ["push"]
}
pub fn init_args() -> [&'static str; 1] {
    ["init"]
}
pub fn switch_args(branch: &str) -> [String; 2] {
    ["switch".into(), branch.into()]
}
/// `git switch -c` — `at` pins the start point (graph context menu's
/// "Create Branch" branches off the selected commit, like VSCode).
pub fn create_branch_args(name: &str, at: Option<&str>) -> Vec<String> {
    let mut args = vec!["switch".into(), "-c".into(), name.into()];
    if let Some(at) = at {
        args.push(at.into());
    }
    args
}
/// Discard like VSCode: untracked files are deleted, staged-new files
/// (copies included) are `git rm -f`ed, everything else checks out HEAD
/// (staged) or the index (unstaged). A deletion, and the old name of a
/// staged rename, is put back from the index; `checkout-index` without `-f`
/// refuses to overwrite a file or directory created at that name since.
/// shortcut: that refusal also hits a case-only rename on a case-insensitive
/// disk; compare the names if users report it.
pub fn discard_steps(change: &GitChange) -> Vec<Vec<String>> {
    let path = &change.path;
    if change.kind == GitChangeKind::Untracked {
        return vec![clean_args(path)];
    }
    if !change.staged {
        if change.kind == GitChangeKind::Deleted {
            return vec![checkout_index_args(path)];
        }
        // An intent-to-add file (` A`, or the new name of ` R`) has an empty
        // index blob that a plain checkout would write over the file.
        if matches!(change.kind, GitChangeKind::Added | GitChangeKind::Renamed) {
            let mut steps = vec![unstage_no_head_args(path).to_vec(), clean_args(path)];
            if let (GitChangeKind::Renamed, Some(original)) = (change.kind, &change.original_path) {
                steps.push(checkout_index_args(original));
            }
            return steps;
        }
        return vec![discard_args(path).to_vec()];
    }
    let restore_deleted = |deleted: &str| {
        vec![
            vec!["reset".into(), "-q".into(), "HEAD".into(), "--".into(), literal_pathspec(deleted)],
            checkout_index_args(deleted),
        ]
    };
    match (change.kind, &change.original_path) {
        (GitChangeKind::Renamed, Some(original)) => {
            let mut steps = restore_deleted(original);
            steps.push(remove_file_args(path).to_vec());
            steps
        }
        (GitChangeKind::Deleted, _) => restore_deleted(path),
        (GitChangeKind::Added | GitChangeKind::Copied, _) => vec![remove_file_args(path).to_vec()],
        _ => vec![discard_staged_args(path).to_vec()],
    }
}
/// True when Discard deletes a never-committed file from disk (untracked,
/// added, staged copy, or unstaged intent-to-add rename), so the confirmation
/// uses the delete wording (R15L-24).
pub fn discard_deletes_file(change: &GitChange) -> bool {
    matches!(change.kind, GitChangeKind::Untracked | GitChangeKind::Added)
        || (change.staged && change.kind == GitChangeKind::Copied)
        || (!change.staged && change.kind == GitChangeKind::Renamed)
}
fn checkout_index_args(path: &str) -> Vec<String> {
    vec!["checkout-index".into(), "-u".into(), "--".into(), path.into()]
}
/// Stages the deletion again when a later step of a staged deletion or
/// rename discard fails.
pub fn discard_rollback_args(change: &GitChange) -> Option<Vec<String>> {
    let deleted = match change.kind {
        GitChangeKind::Renamed => change.original_path.as_deref()?,
        GitChangeKind::Deleted => &change.path,
        _ => return None,
    };
    change.staged.then(|| unstage_no_head_args(deleted).to_vec())
}
/// Unstaged tracked discard; staged and untracked paths need
/// `discard_staged_args`/`clean_args` instead.
pub fn discard_args(path: &str) -> [String; 3] {
    ["checkout".into(), "--".into(), literal_pathspec(path)]
}
/// Staged discard — restores index+worktree from HEAD (fails for paths
/// added since the last commit; those use `remove_file_args`). With the user's
/// `submodule.recurse` it would also erase the edits inside a submodule.
pub fn discard_staged_args(path: &str) -> [String; 5] {
    ["checkout".into(), "--no-recurse-submodules".into(), "HEAD".into(), "--".into(), literal_pathspec(path)]
}
/// Staged-new discard — drops index entry and the worktree file.
pub fn remove_file_args(path: &str) -> [String; 4] {
    ["rm".into(), "-f".into(), "--".into(), literal_pathspec(path)]
}
/// `-d` is required once status collapses an untracked directory to one
/// `?? dir/` row. A file row's pathspec would also match a folder that took
/// the file's place, and clean deletes that with or without `-d`, so a file
/// row excludes everything under its name.
pub fn clean_args(path: &str) -> Vec<String> {
    let mut args = vec![
        "clean".into(),
        "-fd".into(),
        "--".into(),
        literal_pathspec(path),
    ];
    if !path.ends_with('/') {
        args.push(format!(":(exclude,literal){path}/"));
    }
    args
}
/// Options for every diff and show whose patch Pitex reads: the user's
/// `color.ui=always`, `diff.external`, `diff.noprefix` or
/// `diff.mnemonicPrefix` would otherwise change the text the parsers expect.
const PATCH_OPTIONS: [&str; 4] = ["--no-color", "--no-ext-diff", "--src-prefix=a/", "--dst-prefix=b/"];

/// `command` (`diff` or `show`) followed by `PATCH_OPTIONS`.
fn patch_command(command: &str) -> Vec<String> {
    std::iter::once(command).chain(PATCH_OPTIONS).map(String::from).collect()
}

/// `--staged` describes the pending commit; plain `diff` covers the
/// commit-everything fallback (untracked files produce no diff — the
/// caller names them in the prompt's file list).
pub fn diff_args(staged: bool) -> Vec<String> {
    let mut args = patch_command("diff");
    args.push(if staged { "--staged" } else { "--" }.into());
    args
}

/// `git show` file list for one commit: `STATUS<TAB>path` rows
/// (`R100<TAB>old<TAB>new` carries both paths). `--diff-merges=
/// first-parent` diffs merge commits against the first parent instead
/// of printing the (usually empty) combined diff.
pub fn commit_files_args(hash: &str) -> [String; 7] {
    [
        "show".into(),
        NO_SIGNATURE.into(),
        "--format=".into(),
        "--name-status".into(),
        "-z".into(),
        "--diff-merges=first-parent".into(),
        hash.into(),
    ]
}

/// Context window for commit diffs: large enough that `git show`
/// emits whole files, letting the view fold unchanged regions itself
/// (VSCode's `hideUnchangedRegions` behavior needs the full text).
pub const DIFF_CONTEXT_LINES: usize = 100_000;

/// One file's patch inside a commit (`diff --git` header + hunks).
pub fn file_diff_args(hash: &str, path: &str) -> Vec<String> {
    let mut args = commit_diff_args(hash);
    args.extend(["--".into(), literal_pathspec(path)]);
    args
}

/// `file_diff_args` for a row of the commit's file list. A rename names both
/// paths, since git pairs only files the pathspecs select.
pub fn commit_file_diff_args(hash: &str, file: &GitCommitFile) -> Vec<String> {
    let mut args = file_diff_args(hash, &file.path);
    args.extend(file.original_path.as_deref().map(literal_pathspec));
    args
}

/// Every file's patch inside a commit — the "Open Changes" payload.
pub fn commit_diff_args(hash: &str) -> Vec<String> {
    let mut args = patch_command("show");
    args.extend([
        NO_SIGNATURE.into(),
        "--format=".into(),
        "--diff-merges=first-parent".into(),
        format!("--unified={DIFF_CONTEXT_LINES}"),
        hash.into(),
    ]);
    args
}

/// One Changes row's patch: index ↔ worktree normally, HEAD ↔ index
/// when `staged` (rename rows list both paths so git pairs them
/// instead of showing add+delete), and `--no-index` against
/// `/dev/null` for untracked files — which exits 1 when the file
/// differs, so callers treat codes 0 and 1 as success there. A conflicted
/// row compares the file with HEAD, our side: the index holds a combined
/// diff there, and `--ours` prints nothing for a file our side deleted.
pub fn working_file_diff_args(change: &GitChange) -> Vec<String> {
    let mut args = patch_command("diff");
    let unified = format!("--unified={DIFF_CONTEXT_LINES}");
    if change.kind == GitChangeKind::Untracked {
        args.extend(["--no-index".into(), unified, "--".into(), "/dev/null".into(), change.path.clone()]);
        return args;
    }
    if change.kind == GitChangeKind::Conflicted {
        args.push("HEAD".into());
    } else if change.staged {
        args.push("--staged".into());
    }
    args.extend([unified, "--".into()]);
    if let Some(original) = change.original_path.as_ref().filter(|_| change.staged) {
        args.push(literal_pathspec(original));
    }
    args.push(literal_pathspec(&change.path));
    args
}

/// `commit_files_args` output → badge + path rows. Rename/copy rows end
/// with the new path; a rename keeps the old one as well.
pub fn parse_commit_files(raw: &str) -> Vec<GitCommitFile> {
    if raw.contains('\0') {
        let mut fields = raw.split('\0');
        let mut files = Vec::new();
        while let Some(status) = fields.next() {
            let Some(code) = status.trim_start_matches('\n').chars().next() else { continue };
            let Some(mut path) = fields.next() else { break };
            let mut original_path = None;
            if matches!(code, 'R' | 'C') {
                let Some(destination) = fields.next() else { break };
                original_path = (code == 'R').then(|| path.to_string());
                path = destination;
            }
            files.push(GitCommitFile { path: path.into(), original_path, kind: kind_from(code) });
        }
        return files;
    }
    raw.split('\n')
        .filter_map(|line| {
            let mut fields = line.split('\t');
            let code = fields.next().and_then(|c| c.chars().next())?;
            let mut path = fields.next()?;
            let mut original_path = None;
            if let Some(destination) = fields.next() {
                original_path = (code == 'R').then(|| unquote_git_path(path));
                path = destination;
            }
            Some(GitCommitFile {
                path: unquote_git_path(path),
                original_path,
                kind: kind_from(code),
            })
        })
        .collect()
}

/// Unified diff (`file_diff_args` output) → aligned side-by-side rows.
/// `---`/`+++` headers land before the first `@@`, so only lines inside
/// a hunk count as removed/added/context. Within each change block the
/// removed lines pair with the added lines in order; uneven tails
/// leave the opposite side empty.
/// What `git diff --no-index /dev/null <path>` prints for a new file, built
/// from the file's bytes so a whole folder needs no process per file. Binary
/// is Git's own rule: a NUL byte in the first 8000 bytes.
pub fn untracked_file_diff(path: &str, content: &[u8]) -> String {
    let mut diff = format!("diff --git a/{path} b/{path}\nnew file mode 100644\n");
    if content.iter().take(8000).any(|&byte| byte == 0) {
        diff.push_str(&format!("Binary files /dev/null and b/{path} differ\n"));
        return diff;
    }
    if content.is_empty() {
        return diff;
    }
    let text = String::from_utf8_lossy(content);
    let (body, newline) = match text.strip_suffix('\n') {
        Some(body) => (body, true),
        None => (&*text, false),
    };
    let lines: Vec<&str> = body.split('\n').collect();
    let count = if lines.len() == 1 { String::new() } else { format!(",{}", lines.len()) };
    diff.push_str(&format!("--- /dev/null\n+++ b/{path}\n@@ -0,0 +1{count} @@\n"));
    for line in lines {
        diff.push('+');
        diff.push_str(line);
        diff.push('\n');
    }
    if !newline {
        diff.push_str("\\ No newline at end of file\n");
    }
    diff
}

pub fn parse_file_diff(raw: &str) -> Vec<GitDiffRow> {
    let mut rows = Vec::new();
    let mut removed: Vec<GitDiffLine> = Vec::new();
    let mut added: Vec<GitDiffLine> = Vec::new();
    let mut old_line = 0u32;
    let mut new_line = 0u32;
    let mut old_end = 0u32;
    let mut in_hunk = false;

    fn flush(rows: &mut Vec<GitDiffRow>, removed: &mut Vec<GitDiffLine>, added: &mut Vec<GitDiffLine>) {
        let n = removed.len().max(added.len());
        let mut r = removed.drain(..);
        let mut a = added.drain(..);
        for _ in 0..n {
            rows.push(GitDiffRow::Pair {
                left: r.next(),
                right: a.next(),
            });
        }
    }

    // Without the empty piece after the last line break: while the hunk still
    // has lines to come, an empty line is one (`diff.suppressBlankEmpty`).
    for line in raw.strip_suffix('\n').unwrap_or(raw).split('\n') {
        if line.starts_with("@@") {
            flush(&mut rows, &mut removed, &mut added);
            (old_line, new_line) = hunk_starts(line);
            old_end = old_line.saturating_add(hunk_old_count(line));
            rows.push(GitDiffRow::Hunk(line.strip_suffix('\r').unwrap_or(line).to_string()));
            in_hunk = true;
        } else if in_hunk && line.starts_with('-') {
            removed.push(GitDiffLine {
                number: old_line,
                text: line[1..].to_string(),
                kind: GitDiffLineKind::Removed,
            });
            old_line += 1;
        } else if in_hunk && line.starts_with('+') {
            added.push(GitDiffLine {
                number: new_line,
                text: line[1..].to_string(),
                kind: GitDiffLineKind::Added,
            });
            new_line += 1;
        } else if in_hunk && (line.starts_with(' ') || (line.is_empty() && old_line < old_end)) {
            flush(&mut rows, &mut removed, &mut added);
            let text = line.get(1..).unwrap_or_default().to_string();
            rows.push(GitDiffRow::Pair {
                left: Some(GitDiffLine {
                    number: old_line,
                    text: text.clone(),
                    kind: GitDiffLineKind::Context,
                }),
                right: Some(GitDiffLine {
                    number: new_line,
                    text,
                    kind: GitDiffLineKind::Context,
                }),
            });
            old_line += 1;
            new_line += 1;
        } else if line.starts_with('\\') {
            flush(&mut rows, &mut removed, &mut added);
            rows.push(GitDiffRow::Meta(line.strip_suffix('\r').unwrap_or(line).to_string()));
        } else if !line.is_empty() {
            flush(&mut rows, &mut removed, &mut added);
            // A new file block ends the current hunk so its ---/+++
            // headers are never read as removed/added lines.
            if line.starts_with("diff --git") || line.starts_with("Binary files") {
                in_hunk = false;
            }
            rows.push(GitDiffRow::Meta(line.strip_suffix('\r').unwrap_or(line).to_string()));
        }
    }
    flush(&mut rows, &mut removed, &mut added);
    rows
}

/// `parse_file_diff` rows → render items for the diff viewer: unchanged
/// runs longer than `2 * edge_context` fold into a `fold` bar (VSCode's
/// collapsed unchanged regions), header/meta noise disappears, and a
/// surviving `@@` boundary (a file longer than `DIFF_CONTEXT_LINES`)
/// becomes a non-expandable `gap` marker.
pub fn display_items(rows: &[GitDiffRow], edge_context: usize) -> Vec<GitDiffItem> {
    let mut items = Vec::new();
    let mut run: Vec<GitDiffPair> = Vec::new();
    let mut fold_id = 0u32;
    let mut last_old: Option<u32> = None;

    fn flush(
        items: &mut Vec<GitDiffItem>,
        run: &mut Vec<GitDiffPair>,
        fold_id: &mut u32,
        edge_context: usize,
    ) {
        if run.len() <= 2 * edge_context + 1 {
            for p in run.drain(..) {
                items.push(GitDiffItem::Pair {
                    left: p.left,
                    right: p.right,
                });
            }
            return;
        }
        let tail = run.split_off(run.len() - edge_context);
        let middle = run.split_off(edge_context);
        for p in run.drain(..) {
            items.push(GitDiffItem::Pair {
                left: p.left,
                right: p.right,
            });
        }
        items.push(GitDiffItem::Fold {
            id: *fold_id,
            pairs: middle,
        });
        *fold_id += 1;
        for p in tail {
            items.push(GitDiffItem::Pair {
                left: p.left,
                right: p.right,
            });
        }
    }

    for row in rows {
        match row {
            GitDiffRow::Pair { left, right } => {
                if left.as_ref().map(|l| l.kind) == Some(GitDiffLineKind::Context)
                    && right.as_ref().map(|r| r.kind) == Some(GitDiffLineKind::Context)
                {
                    run.push(GitDiffPair {
                        left: left.clone(),
                        right: right.clone(),
                    });
                } else {
                    flush(&mut items, &mut run, &mut fold_id, edge_context);
                    items.push(GitDiffItem::Pair {
                        left: left.clone(),
                        right: right.clone(),
                    });
                }
                if let Some(l) = left {
                    last_old = Some(l.number);
                }
            }
            GitDiffRow::Hunk(header) => {
                flush(&mut items, &mut run, &mut fold_id, edge_context);
                let start = hunk_starts(header).0;
                let hidden = start.saturating_sub(last_old.unwrap_or(0) + 1);
                if hidden > 0 {
                    items.push(GitDiffItem::Gap { old_lines: hidden });
                }
            }
            GitDiffRow::Meta(text) => {
                if text.starts_with('\\') {
                    flush(&mut items, &mut run, &mut fold_id, edge_context);
                    items.push(GitDiffItem::Note(text.clone()));
                }
            }
        }
    }
    flush(&mut items, &mut run, &mut fold_id, edge_context);
    items
}

/// `commit_diff_args` output → one section per file, as
/// `(path, binary, rows)`. The path comes from the `+++ b/` header
/// (deleted files fall back to `--- a/`).
pub fn parse_commit_diff(raw: &str) -> Vec<(String, bool, Vec<GitDiffRow>)> {
    fn header_path(raw: &str, prefix: &str) -> Option<String> {
        // Git terminates names containing spaces with a literal TAB,
        // including C-quoted Unicode names. File-name TABs themselves
        // are escaped inside quotes; a literal TAB starts header metadata.
        let structural = raw.strip_suffix('\r').unwrap_or(raw);
        let name = structural.split('\t').next().unwrap_or_default();
        let decoded = unquote_git_path(name);
        decoded.strip_prefix(prefix).map(String::from)
    }
    fn diff_header_path(line: &str) -> Option<String> {
        let raw = line.strip_prefix("diff --git ")?;
        let raw = raw.strip_suffix('\r').unwrap_or(raw);
        if raw.starts_with('"') {
            // The first C-quoted path may contain escaped quotes and
            // spaces; locate its unescaped closing quote before the b/ side.
            let mut index = 1;
            let bytes = raw.as_bytes();
            while index < bytes.len() {
                if bytes[index] == b'\\' { index += 2; continue; }
                if bytes[index] == b'"' {
                    return header_path(raw[index + 1..].trim_start_matches(' '), "b/");
                }
                index += 1;
            }
            return None;
        }
        if let Some((_, destination)) = raw.split_once(" \"b/") {
            return header_path(&format!("\"b/{destination}"), "b/");
        }
        // Unquoted paths may contain spaces. Prefer the split whose
        // decoded a/ and b/ names agree (ordinary and binary changes).
        for (index, _) in raw.match_indices(" b/") {
            let source = header_path(&raw[..index], "a/")?;
            let destination = header_path(&raw[index + 1..], "b/")?;
            if source == destination { return Some(destination); }
        }
        raw.split_once(" b/").and_then(|(_, destination)| header_path(&format!("b/{destination}"), "b/"))
    }
    fn block(text: &str) -> (String, bool) {
        let mut path = String::new();
        let mut binary = false;
        for line in text.split('\n') {
            if line.starts_with("@@") {
                break;
            }
            if let Some(rest) = line.strip_prefix("+++ ") {
                if let Some(name) = header_path(rest, "b/") { path = name; }
            } else if line.starts_with("Binary files") {
                binary = true;
            } else if path.is_empty() && line.starts_with("diff --git ") {
                // Binary and mode-only patches have no ---/+++ path.
                if let Some(name) = diff_header_path(line) { path = name; }
            }
        }
        if path.is_empty() {
            for line in text.split('\n') {
                if line.starts_with("@@") {
                    break;
                }
                if let Some(rest) = line.strip_prefix("--- ") {
                    if let Some(name) = header_path(rest, "a/") { path = name; break; }
                }
            }
        }
        (path, binary)
    }

    // Slice the original output instead of duplicating every whole-file
    // patch before parsing it (large context windows can be megabytes).
    let mut starts = Vec::new();
    let mut offset = 0;
    for line in raw.split_inclusive('\n') {
        if line.starts_with("diff --git ") { starts.push(offset); }
        offset += line.len();
    }
    if starts.is_empty() && !raw.is_empty() { starts.push(0); }
    starts.push(raw.len());
    starts.windows(2)
        .map(|bounds| {
            let text = &raw[bounds[0]..bounds[1]];
            let (path, binary) = block(text);
            (path, binary, parse_file_diff(text))
        })
        .collect()
}

/// The patch already carries file kinds; a second `show --name-status`
/// is unnecessary. Rename-only, binary, and quoted paths are included.
pub fn parse_commit_diff_sections(raw: &str) -> Vec<GitDiffFileSection> {
    parse_commit_diff(raw).into_iter().map(|(mut path, binary, rows)| {
        let mut kind = GitChangeKind::Modified;
        let mut original_path = None;
        for row in &rows {
            if matches!(row, GitDiffRow::Hunk(_)) {
                break;
            }
            let GitDiffRow::Meta(line) = row else { continue };
            if line.starts_with("new file mode ") { kind = GitChangeKind::Added; }
            else if line.starts_with("deleted file mode ") { kind = GitChangeKind::Deleted; }
            else if let Some(name) = line.strip_prefix("rename from ") { original_path = Some(unquote_git_path(name)); }
            else if let Some(name) = line.strip_prefix("rename to ") {
                kind = GitChangeKind::Renamed;
                path = unquote_git_path(name);
            } else if let Some(name) = line.strip_prefix("copy to ") {
                kind = GitChangeKind::Copied;
                path = unquote_git_path(name);
            } else if line.starts_with("old mode ") { kind = GitChangeKind::TypeChanged; }
            else if let Some(rest) = line.strip_prefix("Binary files ").filter(|_| path.is_empty()) {
                if let Some((_, destination)) = rest.strip_suffix(" differ").and_then(|r| r.split_once(" and ")) {
                    let decoded = unquote_git_path(destination);
                    if let Some(name) = decoded.strip_prefix("b/") { path = name.into(); }
                }
            }
        }
        GitDiffFileSection { file: GitCommitFile { path, original_path, kind }, binary, rows }
    }).collect()
}

/// Parsing, folding, and statistics happen on the Git worker. The UI
/// shares this payload and only clones rows that will actually appear.
#[derive(Debug)]
pub struct GitDiffContent {
    pub sections: Vec<GitDiffFileSection>,
    pub display: Vec<Vec<GitDiffItem>>,
    pub stats: Vec<(usize, usize)>,
    pub text_bytes: usize,
    /// Estimated heap allocation plus payload storage, including parsed
    /// rows, folded display pairs, string capacities, and vector capacities.
    pub estimated_bytes: usize,
}

impl GitDiffContent {
    pub fn new(sections: Vec<GitDiffFileSection>) -> Self {
        let display: Vec<Vec<GitDiffItem>> = sections.iter().map(|s| display_items(&s.rows, 3)).collect();
        let stats: Vec<(usize, usize)> = sections.iter().map(|s| (s.additions(), s.deletions())).collect();
        let text_bytes = sections.iter().flat_map(|s| &s.rows).map(|row| match row {
            GitDiffRow::Meta(s) | GitDiffRow::Hunk(s) => s.len(),
            GitDiffRow::Pair { left, right } => left.as_ref().map_or(0, |l| l.text.len()) + right.as_ref().map_or(0, |r| r.text.len()),
        }).sum();
        fn pair_capacity(left: &Option<GitDiffLine>, right: &Option<GitDiffLine>) -> usize {
            left.as_ref().map_or(0, |line| line.text.capacity())
                + right.as_ref().map_or(0, |line| line.text.capacity())
        }
        let mut estimated_bytes = std::mem::size_of::<Self>() + 2 * std::mem::size_of::<usize>()
            + sections.capacity() * std::mem::size_of::<GitDiffFileSection>()
            + display.capacity() * std::mem::size_of::<Vec<GitDiffItem>>()
            + stats.capacity() * std::mem::size_of::<(usize, usize)>();
        for section in &sections {
            estimated_bytes += section.file.path.capacity()
                + section.rows.capacity() * std::mem::size_of::<GitDiffRow>();
            for row in &section.rows {
                estimated_bytes += match row {
                    GitDiffRow::Meta(text) | GitDiffRow::Hunk(text) => text.capacity(),
                    GitDiffRow::Pair { left, right } => pair_capacity(left, right),
                };
            }
        }
        for items in &display {
            estimated_bytes += items.capacity() * std::mem::size_of::<GitDiffItem>();
            for item in items {
                estimated_bytes += match item {
                    GitDiffItem::Pair { left, right } => pair_capacity(left, right),
                    GitDiffItem::Fold { pairs, .. } => pairs.capacity() * std::mem::size_of::<GitDiffPair>()
                        + pairs.iter().map(|pair| pair_capacity(&pair.left, &pair.right)).sum::<usize>(),
                    GitDiffItem::Note(text) => text.capacity(),
                    GitDiffItem::Gap { .. } => 0,
                };
            }
        }
        Self { sections, display, stats, text_bytes, estimated_bytes }
    }
}

/// `git show`'s C-style quoting of non-ASCII paths: `"a/\303\244"` →
/// UTF-8 octal escapes decoded back to the real name.
pub fn unquote_git_path(path: &str) -> String {
    let p = path;
    let p = if p.len() > 1 && p.starts_with('"') && p.ends_with('"') {
        &p[1..p.len() - 1]
    } else {
        p
    };
    if !p.contains('\\') {
        return p.to_string();
    }
    let b = p.as_bytes();
    let mut bytes: Vec<u8> = Vec::new();
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        if c == b'\\' {
            let Some(&n) = b.get(i + 1) else { break };
            if n == b'\\' || n == b'"' {
                bytes.push(n);
                i += 2;
            } else if let Some(escaped) = match n {
                b'n' => Some(b'\n'), b't' => Some(b'\t'), b'r' => Some(b'\r'),
                b'b' => Some(8), b'f' => Some(12), b'v' => Some(11), b'a' => Some(7), _ => None,
            } {
                bytes.push(escaped);
                i += 2;
            } else if n.is_ascii_digit() {
                let start = i + 1;
                let mut end = start;
                while end < b.len() && end - start < 3 && b[end].is_ascii_digit() {
                    end += 1;
                }
                match u8::from_str_radix(&p[start..end], 8) {
                    Ok(byte) => {
                        bytes.push(byte);
                        i = end;
                    }
                    Err(_) => {
                        bytes.push(c);
                        i += 1;
                    }
                }
            } else {
                bytes.push(c);
                i += 1;
            }
        } else {
            bytes.push(c);
            i += 1;
        }
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

/// Changed-word spans of a removed/added line pair, as Unicode scalar
/// (`chars`) index ranges into each side: the darker intra-line
/// highlight. Words, whitespace runs and single punctuation characters
/// are diffed as tokens; changed spans separated only by whitespace merge.
pub fn changed_word_ranges(old: &str, new: &str) -> (Vec<Range<usize>>, Vec<Range<usize>>) {
    let (a, b) = (word_tokens(old), word_tokens(new));
    let ta: Vec<&str> = a.iter().map(|t| t.0).collect();
    let tb: Vec<&str> = b.iter().map(|t| t.0).collect();
    let matches = diff_matches(&ta, &tb, WORD_DIFF_MAX_EDITS).unwrap_or_default();
    let (mut keep_a, mut keep_b) = (vec![false; a.len()], vec![false; b.len()]);
    for &(i, j) in &matches {
        keep_a[i] = true;
        keep_b[j] = true;
    }
    (unkept_spans(&a, &keep_a), unkept_spans(&b, &keep_b))
}

const WORD_DIFF_MAX_EDITS: usize = 512;

/// `(text, char range)` per token.
fn word_tokens(line: &str) -> Vec<(&str, Range<usize>)> {
    fn class(c: char) -> u8 {
        if c.is_alphanumeric() || c == '_' { 0 } else if c.is_whitespace() { 1 } else { 2 }
    }
    let mut tokens = Vec::new();
    let mut chars = line.char_indices().enumerate().peekable();
    while let Some((ci, (bi, c))) = chars.next() {
        let (mut ce, mut be) = (ci + 1, bi + c.len_utf8());
        if class(c) != 2 {
            while let Some(&(cj, (bj, d))) = chars.peek() {
                if class(d) != class(c) { break; }
                (ce, be) = (cj + 1, bj + d.len_utf8());
                chars.next();
            }
        }
        tokens.push((&line[bi..be], ci..ce));
    }
    tokens
}

fn unkept_spans(tokens: &[(&str, Range<usize>)], keep: &[bool]) -> Vec<Range<usize>> {
    let mut spans: Vec<Range<usize>> = Vec::new();
    let mut gap_is_space = false;
    for ((text, range), &kept) in tokens.iter().zip(keep) {
        if kept {
            gap_is_space &= text.trim().is_empty();
            continue;
        }
        match spans.last_mut() {
            Some(last) if last.end == range.start || gap_is_space => last.end = range.end,
            _ => spans.push(range.clone()),
        }
        gap_is_space = true;
    }
    spans
}

/// Myers O(ND) diff: index pairs of the items kept in common, in order.
/// `None` once the shortest edit script needs more than `max_edits`
/// insertions plus deletions, so callers can fall back on huge rewrites.
pub fn diff_matches<T: PartialEq>(a: &[T], b: &[T], max_edits: usize) -> Option<Vec<(usize, usize)>> {
    let prefix = a.iter().zip(b).take_while(|(x, y)| x == y).count();
    let suffix = a[prefix..].iter().rev().zip(b[prefix..].iter().rev()).take_while(|(x, y)| x == y).count();
    let (am, bm) = (&a[prefix..a.len() - suffix], &b[prefix..b.len() - suffix]);
    let (n, m) = (am.len() as isize, bm.len() as isize);
    let limit = ((n + m) as usize).min(max_edits) as isize;
    let offset = limit + 1;
    let mut v = vec![0isize; 2 * offset as usize + 1];
    // `trace[d]` keeps diagonals -d..=d of V as it stood before round d.
    let mut trace: Vec<Vec<isize>> = Vec::new();
    let mut done = false;
    for d in 0..=limit {
        trace.push(v[(offset - d) as usize..=(offset + d) as usize].to_vec());
        for k in (-d..=d).step_by(2) {
            let i = (k + offset) as usize;
            let mut x = if k == -d || (k != d && v[i - 1] < v[i + 1]) { v[i + 1] } else { v[i - 1] + 1 };
            let mut y = x - k;
            while x < n && y < m && am[x as usize] == bm[y as usize] {
                x += 1;
                y += 1;
            }
            v[i] = x;
            if x >= n && y >= m {
                done = true;
                break;
            }
        }
        if done { break; }
    }
    if !done { return None; }
    let mut middle = Vec::new();
    let (mut x, mut y) = (n, m);
    for d in (0..trace.len() as isize).rev() {
        let (prev_x, prev_y) = if d == 0 {
            (0, -1)
        } else {
            let v = &trace[d as usize];
            let at = |k: isize| v[(k + d) as usize];
            let k = x - y;
            let prev_k = if k == -d || (k != d && at(k - 1) < at(k + 1)) { k + 1 } else { k - 1 };
            (at(prev_k), at(prev_k) - prev_k)
        };
        while x > prev_x && y > prev_y {
            x -= 1;
            y -= 1;
            middle.push((x as usize + prefix, y as usize + prefix));
        }
        (x, y) = (prev_x, prev_y);
    }
    middle.reverse();
    let mut out: Vec<(usize, usize)> = (0..prefix).map(|i| (i, i)).collect();
    out.extend(middle);
    out.extend((0..suffix).map(|i| (a.len() - suffix + i, b.len() - suffix + i)));
    Some(out)
}

/// `@@ -old[,n] +new[,n] @@` → the starting line number of each side.
fn hunk_starts(header: &str) -> (u32, u32) {
    fn first_digits(s: &str) -> u32 {
        let mut digits = String::new();
        for c in s.chars() {
            if c.is_ascii_digit() {
                digits.push(c);
            } else if !digits.is_empty() {
                break;
            }
        }
        digits.parse().unwrap_or(0)
    }
    let inner = &header[2..];
    let old = first_digits(inner);
    let new = inner.find('+').map(|i| first_digits(&inner[i..])).unwrap_or(0);
    (old, new)
}

/// How many old lines the hunk covers; `-old` alone means one.
fn hunk_old_count(header: &str) -> u32 {
    let old = header.split_whitespace().nth(1).and_then(|range| range.strip_prefix('-'));
    old.map_or(0, |range| range.split_once(',').map_or(1, |(_, count)| count.parse().unwrap_or(0)))
}

fn kind_from(code: char) -> GitChangeKind {
    match code {
        'A' => GitChangeKind::Added,
        'D' => GitChangeKind::Deleted,
        'R' => GitChangeKind::Renamed,
        'C' => GitChangeKind::Copied,
        'T' => GitChangeKind::TypeChanged,
        'U' => GitChangeKind::Conflicted,
        _ => GitChangeKind::Modified,
    }
}

/// `## main...origin/main [ahead 1, behind 2]` / `## No commits yet on main`.
fn parse_branch_header(header: &str) -> (String, Option<String>, u32, u32) {
    let mut branch = header;
    let mut ahead = 0;
    let mut behind = 0;
    if let Some(bracket) = header.rfind(" [") {
        branch = &header[..bracket];
        for part in header[bracket + 2..].trim_end_matches(']').split(',') {
            let piece = part.trim();
            if let Some(n) = piece.rsplit(' ').next().and_then(|s| s.parse::<u32>().ok()) {
                if piece.starts_with("ahead") {
                    ahead = n;
                }
                if piece.starts_with("behind") {
                    behind = n;
                }
            }
        }
    }
    let mut upstream = None;
    if let Some(dots) = branch.find("...") {
        upstream = Some(branch[dots + 3..].to_string());
        branch = &branch[..dots];
    }
    if let Some(rest) = branch.strip_prefix("No commits yet on ") {
        branch = rest;
    }
    if branch.starts_with("HEAD (") {
        branch = "HEAD";
    }
    (branch.to_string(), upstream, ahead, behind)
}

/// `git status --porcelain=v1 -z --branch` output → status fields.
/// In `-z` format each record is `XY path\0`; renames/copies append the
/// source path as the following bare field. Paths stay bytes until here: a
/// name that is not UTF-8 has no exact `String` spelling, and its lossy one
/// may be a sibling's real name, so it gets no row for actions to name.
pub fn parse_status(raw: impl AsRef<[u8]>, root: &str) -> GitStatus {
    let mut branch = String::new();
    let mut upstream = None;
    let mut ahead = 0;
    let mut behind = 0;
    let mut staged = Vec::new();
    let mut unstaged = Vec::new();
    let mut hidden = 0;
    let mut hidden_staged = 0;

    let mut fields = raw
        .as_ref()
        .split(|&byte| byte == 0)
        .filter(|f| !f.is_empty());
    while let Some(bytes) = fields.next() {
        if let Some(header) = bytes.strip_prefix(b"## ") {
            (branch, upstream, ahead, behind) =
                parse_branch_header(&String::from_utf8_lossy(header));
            continue;
        }
        if bytes.len() < 4 || bytes[2] != b' ' || !bytes[0].is_ascii() || !bytes[1].is_ascii() {
            continue;
        }
        let x = bytes[0] as char;
        let y = bytes[1] as char;
        let source = if matches!(x, 'R' | 'C') || matches!(y, 'R' | 'C') {
            fields.next()
        } else {
            None
        };
        let (Ok(path), Ok(original_path)) = (
            std::str::from_utf8(&bytes[3..]),
            source.map(std::str::from_utf8).transpose(),
        ) else {
            hidden += usize::from(!matches!((x, y), ('?', '?') | ('!', '!')));
            hidden_staged += usize::from(!matches!(x, ' ' | '?' | '!'));
            continue;
        };
        let path = path.to_string();
        let original_path = original_path.map(str::to_string);
        if x == '?' && y == '?' {
            unstaged.push(GitChange {
                path,
                original_path: None,
                kind: GitChangeKind::Untracked,
                staged: false,
            });
            continue;
        }
        if x == '!' {
            continue;
        }
        if matches!(
            (x, y),
            ('D', 'D')
                | ('A', 'U')
                | ('U', 'D')
                | ('U', 'A')
                | ('D', 'U')
                | ('A', 'A')
                | ('U', 'U')
        ) {
            unstaged.push(GitChange {
                path,
                original_path: None,
                kind: GitChangeKind::Conflicted,
                staged: false,
            });
            continue;
        }
        if x != ' ' {
            staged.push(GitChange {
                path: path.clone(),
                original_path: if matches!(x, 'R' | 'C') {
                    original_path.clone()
                } else {
                    None
                },
                kind: kind_from(x),
                staged: true,
            });
        }
        if y != ' ' {
            unstaged.push(GitChange {
                path,
                original_path: if matches!(y, 'R' | 'C') {
                    original_path
                } else {
                    None
                },
                kind: kind_from(y),
                staged: false,
            });
        }
    }
    let repo_name = root
        .rsplit('/')
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or(root)
        .to_string();
    GitStatus {
        root: root.to_string(),
        repo_name,
        branch,
        head_oid: None,
        upstream,
        ahead,
        behind,
        staged,
        unstaged,
        hidden,
        hidden_staged,
        merging: false,
    }
}

/// `log_args` output → commit rows; `%D` decorations become ref chips.
pub fn parse_log(raw: &str) -> Vec<GitCommit> {
    raw.split('\x1e')
        .filter(|r| !r.is_empty())
        .filter_map(|record| {
            let fields: Vec<&str> = record.split('\x1f').collect();
            if fields.len() < 5 {
                return None;
            }
            let hash = fields[0].trim();
            if hash.is_empty() {
                return None;
            }
            let mut refs = Vec::new();
            let mut is_head = false;
            for decoration in fields[3].split(',') {
                let mut d = decoration.trim();
                if d == "HEAD" {
                    is_head = true;
                    continue;
                }
                if let Some(branch) = d.strip_prefix("HEAD -> ") {
                    is_head = true;
                    d = branch;
                }
                if !d.is_empty() {
                    refs.push(d.to_string());
                }
            }
            Some(GitCommit {
                hash: hash.to_string(),
                subject: fields[4].to_string(),
                author: fields[1].to_string(),
                committed_at: fields[2].trim().parse().unwrap_or(0),
                refs,
                is_head,
                full_hash: fields
                    .get(5)
                    .map(|h| h.trim().to_string())
                    .filter(|h| !h.is_empty())
                    .unwrap_or_else(|| hash.to_string()),
                // %B is the last field; rejoining tail fragments keeps a
                // (pathological) \x1f inside the body from truncating it.
                message: if fields.len() > 6 {
                    fields[6..].join("\u{1f}").trim_matches('\n').to_string()
                } else {
                    fields[4].to_string()
                },
            })
        })
        .collect()
}

pub fn parse_branches(raw: &str) -> Vec<String> {
    raw.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_string)
        .collect()
}

/// Line-level working-tree change marker for the editor gutter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GitGutterMark {
    Added,
    Modified,
    Deleted,
}

/// `git show HEAD:<rel_path>` argv to fetch the committed blob for gutter diffing.
pub fn head_file_args(rel_path: &str) -> [String; 2] {
    ["show".into(), format!("HEAD:{rel_path}")]
}

/// Compute 0-based line gutter markers comparing `head` against `current`.
/// Uses Myers LCS with prefix/suffix trimming and an edit cap (`1024`) so
/// huge files degrade gracefully instead of stalling the UI.
pub fn gutter_diff(head: &str, current: &str) -> std::collections::BTreeMap<usize, GitGutterMark> {
    let mut marks = std::collections::BTreeMap::new();
    if head == current {
        return marks;
    }
    let old_lines: Vec<&str> = lines_keeping_breaks(head).into_iter().map(without_break).collect();
    let new_lines: Vec<&str> = lines_keeping_breaks(current).into_iter().map(without_break).collect();
    if old_lines == new_lines {
        return marks;
    }
    let prefix = old_lines.iter().zip(&new_lines).take_while(|(a, b)| a == b).count();
    let old_rem = &old_lines[prefix..];
    let new_rem = &new_lines[prefix..];
    let suffix = old_rem.iter().rev().zip(new_rem.iter().rev()).take_while(|(a, b)| a == b).count();
    let am = &old_rem[..old_rem.len() - suffix];
    let bm = &new_rem[..new_rem.len() - suffix];

    let matches = match myers_line_matches(am, bm, 1024) {
        Some(m) => m,
        None => return marks,
    };

    let mut oa = 0usize;
    let mut ob = 0usize;
    for (ma, mb) in matches.into_iter().chain([(am.len(), bm.len())]) {
        let old_len = ma - oa;
        let new_len = mb - ob;
        if old_len == 0 && new_len > 0 {
            for idx in ob..mb {
                marks.insert(prefix + idx, GitGutterMark::Added);
            }
        } else if old_len > 0 && new_len == 0 {
            let line = (prefix + ob).saturating_sub(1);
            marks.entry(line).or_insert(GitGutterMark::Deleted);
        } else if old_len > 0 && new_len > 0 {
            for idx in ob..mb {
                marks.insert(prefix + idx, GitGutterMark::Modified);
            }
        }
        oa = ma + 1;
        ob = mb + 1;
    }
    marks
}

fn myers_line_matches(am: &[&str], bm: &[&str], max_edits: usize) -> Option<Vec<(usize, usize)>> {
    if am.is_empty() || bm.is_empty() {
        return Some(Vec::new());
    }
    let (n, m) = (am.len() as isize, bm.len() as isize);
    let limit = ((n + m) as usize).min(max_edits) as isize;
    let offset = limit + 1;
    let mut v = vec![0isize; 2 * offset as usize + 1];
    let mut trace: Vec<Vec<isize>> = Vec::new();
    let mut done = false;
    for d in 0..=limit {
        trace.push(v[(offset - d) as usize..=(offset + d) as usize].to_vec());
        for k in (-d..=d).step_by(2) {
            let i = (k + offset) as usize;
            let mut x = if k == -d || (k != d && v[i - 1] < v[i + 1]) { v[i + 1] } else { v[i - 1] + 1 };
            let mut y = x - k;
            while x < n && y < m && am[x as usize] == bm[y as usize] {
                x += 1;
                y += 1;
            }
            v[i] = x;
            if x >= n && y >= m {
                done = true;
                break;
            }
        }
        if done {
            break;
        }
    }
    if !done {
        return None;
    }
    let mut pairs = Vec::new();
    let (mut x, mut y) = (n, m);
    for (d, snap) in trace.iter().enumerate().rev() {
        let d = d as isize;
        let k = x - y;
        let (prev_x, prev_y) = if d == 0 {
            (0, 0)
        } else {
            let at = |diag: isize| snap[(diag + d) as usize];
            let prev_k = if k == -d || (k != d && at(k - 1) < at(k + 1)) { k + 1 } else { k - 1 };
            let px = at(prev_k);
            (px, px - prev_k)
        };
        while x > prev_x && y > prev_y {
            x -= 1;
            y -= 1;
            pairs.push((x as usize, y as usize));
        }
        if d > 0 {
            x = prev_x;
            y = prev_y;
        }
    }
    pairs.reverse();
    Some(pairs)
}

/// One stash entry parsed from `git stash list`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitStashEntry {
    pub reference: String,
    pub oid: String,
    pub message: String,
    pub relative_date: String,
}

pub fn stash_list_args() -> [&'static str; 3] {
    ["stash", "list", "--format=%H%x1f%gd%x1f%cr%x1f%s"]
}

pub fn stash_push_args(message: &str) -> Vec<String> {
    let trimmed = message.trim();
    if trimmed.is_empty() {
        vec!["stash".into(), "push".into(), "-u".into()]
    } else {
        vec!["stash".into(), "push".into(), "-u".into(), "-m".into(), trimmed.into()]
    }
}

pub fn stash_apply_args(oid: &str) -> [String; 3] {
    ["stash".into(), "apply".into(), oid.into()]
}

pub fn stash_rev_parse_args(reference: &str) -> [String; 4] {
    ["rev-parse".into(), "--verify".into(), "--quiet".into(), reference.into()]
}

pub fn stash_pop_args(reference: &str) -> [String; 3] {
    ["stash".into(), "pop".into(), reference.into()]
}

pub fn stash_drop_args(reference: &str) -> [String; 3] {
    ["stash".into(), "drop".into(), reference.into()]
}

/// Drops `reference` only if it still names `oid`, checked and dropped by one
/// git process so a device needs a single round trip and no local file edit.
pub fn verified_stash_drop_args(reference: &str, oid: &str) -> Vec<String> {
    let alias = r#"alias.pitex-verified-drop=!f() { [ "$(git rev-parse -q --verify "$1")" = "$2" ] && git stash drop -q "$1"; }; f"#;
    ["-c", alias, "pitex-verified-drop", reference, oid].map(String::from).to_vec()
}

pub fn parse_stash_list(raw: &str) -> Vec<GitStashEntry> {
    raw.lines()
        .filter_map(|line| {
            let mut parts = line.splitn(4, '\x1f');
            let oid = parts.next()?.trim();
            let reference = parts.next()?.trim();
            if oid.is_empty() || reference.is_empty() {
                return None;
            }
            let relative_date = parts.next().unwrap_or("").trim().to_string();
            let message = parts.next().unwrap_or("").trim().to_string();
            Some(GitStashEntry {
                reference: reference.to_string(),
                oid: oid.to_string(),
                message,
                relative_date,
            })
        })
        .collect()
}

/// Blame metadata for a single source line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitBlameLine {
    pub hash: String,
    pub author: String,
    pub timestamp: i64,
    pub summary: String,
    pub uncommitted: bool,
}

pub fn blame_line_args(rel_path: &str, line_1based: usize) -> Vec<String> {
    let line = line_1based.max(1);
    vec![
        "blame".into(),
        "-L".into(),
        format!("{line},{line}"),
        "--porcelain".into(),
        "--".into(),
        rel_path.into(),
    ]
}

pub fn parse_blame_porcelain(raw: &str) -> Option<GitBlameLine> {
    let mut lines = raw.lines();
    let header = lines.next()?;
    let full_hash = header.split_whitespace().next()?;
    if full_hash.len() < 7 || !full_hash.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let uncommitted = full_hash.chars().all(|c| c == '0');
    let mut author = String::new();
    let mut timestamp = 0i64;
    let mut summary = String::new();
    for line in lines {
        if let Some(v) = line.strip_prefix("author ") {
            author = v.to_string();
        } else if let Some(v) = line.strip_prefix("author-time ") {
            timestamp = v.trim().parse().unwrap_or(0);
        } else if let Some(v) = line.strip_prefix("summary ") {
            summary = v.to_string();
        }
    }
    Some(GitBlameLine {
        hash: full_hash[..7].to_string(),
        author,
        timestamp,
        summary,
        uncommitted,
    })
}

pub fn checkout_ours_args(path: &str) -> [String; 4] {
    ["checkout".into(), "--ours".into(), "--".into(), literal_pathspec(path)]
}

pub fn checkout_theirs_args(path: &str) -> [String; 4] {
    ["checkout".into(), "--theirs".into(), "--".into(), literal_pathspec(path)]
}

/// The conflict's versions of `path`, for `resolve_conflict_steps`.
pub fn unmerged_args(path: &str) -> [String; 5] {
    ["ls-files".into(), "-u".into(), "-z".into(), "--".into(), literal_pathspec(path)]
}

/// Accept Ours/Theirs: checks the chosen version out and stages it, or removes
/// the file when that side deleted it. `raw` is what `unmerged_args` printed;
/// `None` when it does not show `path` in conflict, so an empty listing never
/// reads as a deletion. A submodule's version is a commit: checkout leaves its
/// folder alone and `add` would take the commit that is checked out there, so
/// the chosen one is written to the index itself, by its name from the root.
/// A deleted submodule leaves the index only: `git rm` compares its folder
/// with our side's version, and without one it deletes all the work in there.
pub fn resolve_conflict_steps(path: &str, ours: bool, raw: &[u8]) -> Option<Vec<Vec<String>>> {
    let stages: Vec<_> = index_entries(raw, path).collect();
    if stages.is_empty() || stages.iter().any(|entry| !matches!(entry.stage, "1" | "2" | "3")) {
        return None;
    }
    let Some(chosen) = stages.iter().find(|entry| entry.stage == if ours { "2" } else { "3" }) else {
        let mut remove = vec!["rm".to_string(), "--".into(), literal_pathspec(path)];
        if stages.iter().any(|entry| entry.mode == SUBMODULE_MODE) {
            remove.insert(1, "--cached".into());
        }
        return Some(vec![remove]);
    };
    if chosen.mode == SUBMODULE_MODE {
        return Some(vec![vec!["update-index".into(), "--cacheinfo".into(), format!("{SUBMODULE_MODE},{},{path}", chosen.oid)]]);
    }
    let checkout = if ours { checkout_ours_args(path) } else { checkout_theirs_args(path) };
    Some(vec![checkout.to_vec(), stage_tracked_args(path).to_vec()])
}

/// One Git merge-conflict marker block (`<<<<<<<` ... `=======` ... `>>>>>>>`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitConflictBlock {
    pub start_line: usize,
    pub current_end: usize,
    pub sep_line: usize,
    pub end_line: usize,
    pub current: String,
    pub incoming: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GitConflictChoice {
    Current,
    Incoming,
    Both,
}

/// `text` cut after each line break, each line keeping its own: LF, CRLF
/// and a lone CR each end one, as in TeX and the editor. The last line,
/// empty after a final break, has none. GitCore has no dependencies, so it
/// inlines `tex_domain::line_end`'s rule.
fn lines_keeping_breaks(text: &str) -> Vec<&str> {
    let bytes = text.as_bytes();
    let mut lines = Vec::new();
    let mut start = 0;
    for (i, &b) in bytes.iter().enumerate() {
        if b == b'\n' || (b == b'\r' && bytes.get(i + 1) != Some(&b'\n')) {
            lines.push(&text[start..=i]);
            start = i + 1;
        }
    }
    lines.push(&text[start..]);
    lines
}

/// `line` without its line break.
fn without_break(line: &str) -> &str {
    line.strip_suffix("\r\n").or_else(|| line.strip_suffix(['\n', '\r'])).unwrap_or(line)
}

fn is_conflict_marker(line: &str, marker: &str) -> bool {
    line.strip_prefix(marker).is_some_and(|rest| rest.is_empty() || rest.starts_with(' '))
}

pub fn find_conflict_blocks(text: &str) -> Vec<GitConflictBlock> {
    if !text.contains("<<<<<<<") {
        return Vec::new();
    }
    let lines = lines_keeping_breaks(text);
    let mut blocks = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        if is_conflict_marker(without_break(lines[i]), "<<<<<<<") {
            let start = i;
            let mut base: Option<usize> = None;
            let mut sep: Option<usize> = None;
            let mut end: Option<usize> = None;
            let mut j = i + 1;
            while j < lines.len() {
                let raw = without_break(lines[j]);
                if is_conflict_marker(raw, "<<<<<<<") {
                    break;
                }
                if sep.is_none() && base.is_none() && is_conflict_marker(raw, "|||||||") {
                    base = Some(j);
                } else if sep.is_none() && raw == "=======" {
                    sep = Some(j);
                } else if sep.is_some() && is_conflict_marker(raw, ">>>>>>>") {
                    end = Some(j);
                    break;
                }
                j += 1;
            }
            if let (Some(sep_line), Some(end_line)) = (sep, end) {
                let current_end = base.unwrap_or(sep_line);
                let current = without_break(&lines[start + 1..current_end].concat()).to_string();
                let incoming = without_break(&lines[sep_line + 1..end_line].concat()).to_string();
                blocks.push(GitConflictBlock {
                    start_line: start,
                    current_end,
                    sep_line,
                    end_line,
                    current,
                    incoming,
                });
                i = end_line + 1;
                continue;
            }
        }
        i += 1;
    }
    blocks
}

/// `text` with each conflict block replaced by its current side, and `text`
/// with each replaced by its incoming side. Marker labels (`conflict_labels`),
/// a base section (`conflict_bases`) and how git grouped neighbouring
/// conflicts show in neither.
pub fn conflict_sides(text: &str) -> [String; 2] {
    let lines = lines_keeping_breaks(text);
    let blocks = find_conflict_blocks(text);
    [false, true].map(|incoming| {
        let mut out = String::with_capacity(text.len());
        let mut next = 0;
        for block in &blocks {
            let side = if incoming {
                block.sep_line + 1..block.end_line
            } else {
                block.start_line + 1..block.current_end
            };
            out.extend(lines[next..block.start_line].iter().chain(&lines[side]).copied());
            next = block.end_line + 1;
        }
        out.extend(lines[next..].iter().copied());
        out
    })
}

/// The base section of each conflict block that has one (diff3, zdiff3).
pub fn conflict_bases(text: &str) -> Vec<String> {
    let lines = lines_keeping_breaks(text);
    let blocks = find_conflict_blocks(text).into_iter().filter(|block| block.current_end < block.sep_line);
    blocks.map(|block| lines[block.current_end + 1..block.sep_line].concat()).collect()
}

/// The labels on the `<<<<<<<`, `|||||||` and `>>>>>>>` lines of the conflict
/// blocks, each once. A line in `known` is text of a version, not a marker.
pub fn conflict_labels(text: &str, known: impl Fn(&str) -> bool) -> [Vec<String>; 3] {
    let lines = lines_keeping_breaks(text);
    let mut labels: [Vec<String>; 3] = Default::default();
    for block in find_conflict_blocks(text) {
        let base = (block.current_end < block.sep_line).then_some(block.current_end);
        for (labels, line) in labels.iter_mut().zip([Some(block.start_line), base, Some(block.end_line)]) {
            let Some(line) = line.map(|line| without_break(lines[line])).filter(|line| !known(line)) else { continue };
            // Seven marker characters and a space.
            let label = line.get(8..).unwrap_or_default().to_string();
            if !labels.contains(&label) {
                labels.push(label);
            }
        }
    }
    labels
}

/// Resolve the conflict block containing `caret_line`, else the next one below
/// it, else the first. Returns the updated document text.
pub fn resolve_conflict_at_line(text: &str, caret_line: usize, choice: GitConflictChoice) -> Option<String> {
    let blocks = find_conflict_blocks(text);
    let block = blocks.iter().find(|b| caret_line <= b.end_line).or_else(|| blocks.first())?;
    let lines = lines_keeping_breaks(text);
    let mut out: Vec<&str> = lines[..block.start_line].to_vec();
    let has_current = block.start_line + 1 < block.current_end;
    let has_incoming = block.sep_line + 1 < block.end_line;
    if has_current && matches!(choice, GitConflictChoice::Current | GitConflictChoice::Both) {
        out.extend_from_slice(&lines[block.start_line + 1..block.current_end]);
    }
    if has_incoming && matches!(choice, GitConflictChoice::Incoming | GitConflictChoice::Both) {
        out.extend_from_slice(&lines[block.sep_line + 1..block.end_line]);
    }
    out.extend_from_slice(&lines[block.end_line + 1..]);
    // An end marker on the text's last line had no break: the text keeps
    // ending without one.
    if block.end_line + 1 == lines.len() {
        if let Some(last) = out.last_mut() {
            *last = without_break(last);
        }
    }
    Some(out.concat())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_counts_hidden_tracked_entries_and_commit_refuses_them() {
        let s = parse_status(&b"## main\0A  a\xFF.tex\0 M b\xFF.tex\0?? c\xFF.tex\0 M ok.tex\0"[..], "/r");
        assert_eq!((s.hidden, s.hidden_staged), (2, 1));
        assert_eq!(s.unstaged.len(), 1);
        assert!(s.has_committable_changes());
        assert_eq!(commit_steps(&s, "msg"), None);
        assert_eq!(parse_status(&b"?? c\xFF.tex\0"[..], "/r").hidden, 0);
        // Only unstaged and nothing visible staged: `commit -a` would take it.
        let s = parse_status(&b" M b\xFF.tex\0 M ok.tex\0"[..], "/r");
        assert_eq!((s.hidden, s.hidden_in_commit()), (1, 1));
        assert_eq!(commit_steps(&s, "msg"), None);
        // Only unstaged with a visible file staged: `commit` takes the index
        // alone, so the hidden entry cannot widen it.
        let s = parse_status(&b" M b\xFF.tex\0M  ok.tex\0"[..], "/r");
        assert_eq!((s.hidden, s.hidden_in_commit()), (1, 0));
        assert_eq!(
            commit_steps(&s, "msg").unwrap()[1],
            commit_args("msg", false)
        );
        // Staged and unstaged at once (MM): staged, so it always counts.
        let s = parse_status(&b"MM b\xFF.tex\0M  ok.tex\0"[..], "/r");
        assert_eq!(s.hidden_in_commit(), 1);
        assert_eq!(commit_steps(&s, "msg"), None);
    }

    /// The same conflicts, written in one block and in two, with and without
    /// a base section, have the same sides; an edit shows in one of them.
    #[test]
    fn conflict_sides_do_not_depend_on_labels_base_or_grouping() {
        let two = "a\n<<<<<<< HEAD\nb1\n=======\nb2\n>>>>>>> x\nc\n<<<<<<< HEAD\nd1\n=======\n>>>>>>> x\ne";
        let one = "a\n<<<<<<< ours\nb1\nc\nd1\n||||||| base\nb0\nc\n=======\nb2\nc\n>>>>>>> theirs\ne";
        assert_eq!(conflict_sides(two), ["a\nb1\nc\nd1\ne", "a\nb2\nc\ne"]);
        assert_eq!(conflict_sides(one), conflict_sides(two));
        assert_eq!((conflict_bases(one), conflict_bases(two)), (vec!["b0\nc\n".to_string()], vec![]));
        for edit in [two.replace("b2", "b2x"), two.replace("\nc\n", "\nc!\n"), two.replace("=======\nb2\n", ""), format!("{two}!")] {
            assert_ne!(conflict_sides(&edit), conflict_sides(two), "{edit}");
        }
        assert_eq!(conflict_sides("no conflict"), ["no conflict", "no conflict"]);
    }

    #[test]
    fn conflict_labels_lists_each_label_once() {
        let two = "a\n<<<<<<< HEAD\nb1\n||||||| 0abc\n=======\nb2\n>>>>>>> x: y\nc\n<<<<<<< HEAD\nd1\n=======\n>>>>>>> x: y, my note\n<<<<<<<\n=======\n>>>>>>> known\n";
        let labels = |known: &str| conflict_labels(two, |line| line == known);
        assert_eq!(labels(""), [vec!["HEAD", ""], vec!["0abc"], vec!["x: y", "x: y, my note", "known"]]);
        assert_eq!(labels(">>>>>>> known")[2], ["x: y", "x: y, my note"]);
        assert_eq!(conflict_labels("<<<<<<< no conflict", |_| false), <[Vec<String>; 3]>::default());
    }

    #[test]
    fn snapshot_files_lists_present_files_only() {
        let raw = " M a.tex\0?? sub/new.tex\0 D gone.tex\0D  staged-gone.tex\0R  new.tex\0old.tex\0UD theirs.tex\0DD both.tex\0?? nested/\0";
        assert_eq!(snapshot_files(raw), ["a.tex", "sub/new.tex", "new.tex", "theirs.tex"]);
        assert_eq!(hash_object_args(&["-x".into()]), ["hash-object", "--no-filters", "--", "-x"]);
    }

    #[test]
    fn top_level_keeps_the_exact_folder_name_and_refuses_non_utf8() {
        assert_eq!(parse_top_level(b"/w/paper \n").unwrap(), "/w/paper ");
        assert_eq!(parse_top_level(b"/w/paper\t\n").unwrap(), "/w/paper\t");
        assert_eq!(parse_top_level("/w/a\u{FFFD}b\n".as_bytes()).unwrap(), "/w/a\u{FFFD}b");
        // Only the one protocol newline goes; a trailing newline in the name stays.
        assert_eq!(parse_top_level(b"/w/x\n\n").unwrap(), "/w/x\n");
        assert!(parse_top_level(b"/w/a\xFFb\n").is_err());
        assert!(parse_top_level(b"\n").is_err());
    }

    #[test]
    fn only_a_search_that_found_nothing_means_no_repository() {
        assert!(is_not_repository("fatal: not a git repository (or any of the parent directories): .git\n"));
        assert!(is_not_repository("fatal: Not a git repository (or any of the parent directories): .git\n"), "git before 2.19");
        assert!(is_not_repository(
            "fatal: not a git repository (or any parent up to mount point /dev)\nStopping at filesystem boundary (GIT_DISCOVERY_ACROSS_FILESYSTEM not set).\n"
        ));
        // R12L-08: a `.git` file or GIT_DIR that names a folder no longer there.
        assert!(!is_not_repository("fatal: not a git repository: /w/repo/.git/worktrees/paper\n"));
        assert!(!is_not_repository("fatal: not a git repository: '/nonexistent'\n"));
        assert!(!is_not_repository("fatal: detected dubious ownership in repository at '/r'\n"));
        assert!(!is_not_repository(""));
    }

    /// R12M-04: what the list showed against what Commit would take now.
    #[test]
    fn commit_scope_changes_when_other_files_would_go_in() {
        let status = |raw: &str| parse_status(raw, "/p");
        let staged_one = status("M  chapter.tex\0 M private-notes.tex\0");
        let changed = [
            ("emptied elsewhere: commit -a would take the notes", " M chapter.tex\0 M private-notes.tex\0"),
            ("one more file staged elsewhere", "M  chapter.tex\0M  private-notes.tex\0"),
            ("another file staged instead", " M chapter.tex\0M  private-notes.tex\0"),
            ("the staged change is now a deletion", "D  chapter.tex\0 M private-notes.tex\0"),
        ];
        for (name, now) in changed {
            assert!(commit_scope_changed(&staged_one, &status(now)), "{name}");
        }
        for (name, now) in [
            ("nothing moved", "M  chapter.tex\0 M private-notes.tex\0"),
            ("an unstaged edit does not go in", "M  chapter.tex\0 M private-notes.tex\0 M other.tex\0?? new.tex\0"),
            ("live output is untracked first", "M  chapter.tex\0A  .pitex-live/main/main.pdf\0 M private-notes.tex\0"),
        ] {
            assert!(!commit_scope_changed(&staged_one, &status(now)), "{name}");
        }
        // Nothing staged: Commit takes every tracked change on purpose.
        let all = status(" M chapter.tex\0?? new.tex\0");
        assert!(!commit_scope_changed(&all, &status(" M chapter.tex\0 M .pitex-live/main/main.pdf\0?? new.tex\0?? b.tex\0")));
        assert!(commit_scope_changed(&all, &status(" M chapter.tex\0 M private-notes.tex\0")));
        assert!(commit_scope_changed(&all, &status("M  chapter.tex\0")));
        assert!(commit_scope_changed(&all, &status(" M chapter.tex\0UU .pitex-live/main/main.pdf\0")), "a merge began");
    }

    #[test]
    fn commit_with_nothing_staged_commits_tracked_changes_only() {
        let change = |path: &str, kind, staged| GitChange { path: path.into(), original_path: None, kind, staged };
        let status = |staged: Vec<GitChange>, unstaged: Vec<GitChange>| GitStatus {
            hidden: 0,
            hidden_staged: 0,
            merging: false,
            root: "/p".into(),
            repo_name: "p".into(),
            branch: "main".into(),
            head_oid: None,
            upstream: None,
            ahead: 0,
            behind: 0,
            staged,
            unstaged,
        };
        let edited = change("main.tex", GitChangeKind::Modified, false);
        let output = change(".pitex-live/", GitChangeKind::Untracked, false);
        let untrack = untrack_live_output_args().map(String::from).to_vec();
        assert_eq!(
            commit_steps(&status(vec![], vec![edited, output.clone()]), " Fix "),
            Some(vec![untrack.clone(), vec!["commit".to_string(), "-am".into(), "Fix".into()]])
        );
        assert_eq!(commit_steps(&status(vec![], vec![output.clone()]), "Fix"), None);
        let staged = change("main.tex", GitChangeKind::Modified, true);
        assert_eq!(
            commit_steps(&status(vec![staged.clone()], vec![output]), "Fix"),
            Some(vec![untrack.clone(), vec!["commit".to_string(), "-m".into(), "Fix".into()]])
        );
        assert_eq!(commit_steps(&status(vec![staged.clone()], vec![]), "  "), None);
        // `commit -a` would commit an unmerged file with its conflict markers and call it resolved.
        let unmerged = change("intro.tex", GitChangeKind::Conflicted, false);
        let edited = change("main.tex", GitChangeKind::Modified, false);
        assert_eq!(commit_steps(&status(vec![], vec![edited.clone(), unmerged.clone()]), "Fix"), None);
        assert_eq!(
            commit_steps(&status(vec![staged], vec![unmerged.clone()]), "Fix"),
            Some(vec![untrack.clone(), vec!["commit".to_string(), "-m".into(), "Fix".into()]])
        );
        // Newly added/copied .pitex-live paths vanish on rm --cached, so they do not count as staged.
        let added_live = change(".pitex-live/main/main.pdf", GitChangeKind::Added, true);
        let nested_copied_live = change("sub/.pitex-live/main/main.pdf", GitChangeKind::Copied, true);
        assert_eq!(commit_steps(&status(vec![added_live.clone()], vec![]), "Fix"), None);
        assert_eq!(
            commit_steps(&status(vec![added_live.clone(), nested_copied_live], vec![edited.clone()]), "Fix"),
            Some(vec![untrack.clone(), vec!["commit".to_string(), "-am".into(), "Fix".into()]])
        );
        assert_eq!(commit_steps(&status(vec![added_live.clone()], vec![edited.clone(), unmerged]), "Fix"), None);
        assert!(commit_failure_rollback_args(&status(vec![added_live], vec![edited])).is_some());
        let modified_live = change(".pitex-live/main/main.pdf", GitChangeKind::Modified, true);
        assert_eq!(
            commit_steps(&status(vec![modified_live.clone()], vec![]), "Fix"),
            Some(vec![untrack, vec!["commit".to_string(), "-m".into(), "Fix".into()]])
        );
        assert!(commit_failure_rollback_args(&status(vec![modified_live], vec![])).is_none());
    }

    #[test]
    fn nul_commit_files_preserve_control_paths_and_rename_destinations() {
        let files = parse_commit_files("A\0한글\tname\n.tex\0R100\0old name.tex\0new\nname.tex\0D\0gone.tex\0");
        assert_eq!(files, [
            GitCommitFile { path: "한글\tname\n.tex".into(), original_path: None, kind: GitChangeKind::Added },
            GitCommitFile { path: "new\nname.tex".into(), original_path: Some("old name.tex".into()), kind: GitChangeKind::Renamed },
            GitCommitFile { path: "gone.tex".into(), original_path: None, kind: GitChangeKind::Deleted },
        ]);
    }

    #[test]
    fn refs_fingerprint_excludes_notes_and_preserves_detached_head_and_local_branches() {
        let raw = "111 HEAD\n222 refs/heads/feature\n333 refs/heads/main\n444 refs/notes/ai\n555 refs/remotes/origin/main\n";
        assert_eq!(branches_from_refs(raw), ["feature", "main"]);
        assert!(!history_refs(raw).contains("refs/notes/"));
        assert!(history_refs(raw).contains("111 HEAD"));
        assert_ne!(history_refs(raw), history_refs(&raw.replace("111 HEAD", "999 HEAD")));
    }

    #[test]
    fn patch_metadata_resolves_kinds_and_quoted_paths_without_another_command() {
        let raw = concat!(
            "diff --git \"a/quoted\\tname\\n.tex\" \"b/quoted\\tname\\n.tex\"\nnew file mode 100644\n",
            "--- /dev/null\n+++ \"b/quoted\\tname\\n.tex\"\n@@ -0,0 +1 @@\n+new\n",
            "diff --git a/old.tex b/new.tex\nsimilarity index 100%\nrename from old.tex\nrename to new.tex\n",
            "diff --git a/gone.tex b/gone.tex\ndeleted file mode 100644\n--- a/gone.tex\n+++ /dev/null\n@@ -1 +0,0 @@\n-old\n",
            "diff --git a/copy.tex b/copied.tex\nsimilarity index 100%\ncopy from copy.tex\ncopy to copied.tex\n",
            "diff --git a/executable.sh b/executable.sh\nold mode 100644\nnew mode 100755\n",
            "diff --git a/image.png b/image.png\nnew file mode 100644\nBinary files /dev/null and b/image.png differ\n",
        );
        let content = GitDiffContent::new(parse_commit_diff_sections(raw));
        assert_eq!(content.sections.iter().map(|s| (s.file.path.as_str(), s.file.kind)).collect::<Vec<_>>(), [
            ("quoted\tname\n.tex", GitChangeKind::Added), ("new.tex", GitChangeKind::Renamed),
            ("gone.tex", GitChangeKind::Deleted), ("copied.tex", GitChangeKind::Copied),
            ("executable.sh", GitChangeKind::TypeChanged), ("image.png", GitChangeKind::Added),
        ]);
        assert_eq!(content.stats[0], (1, 0));
        assert_eq!(content.stats[2], (0, 1));
        assert!(content.sections[5].binary);
    }

    #[test]
    fn quoted_patch_headers_accept_tab_separator_and_crlf_without_trimming_content_cr() {
        // Actual `git show` output for core.quotePath=true and a Unicode
        // filename containing a space, as emitted by Git for Windows.
        let quoted = "\"b/\\355\\225\\234\\352\\270\\200 name.tex\"";
        for newline in ["\n", "\r\n"] {
            let patch = format!(
                "diff --git \"a/\\355\\225\\234\\352\\270\\200 name.tex\" {quoted}{newline}\
                 new file mode 100644{newline}--- /dev/null{newline}+++ {quoted}\t{newline}\
                 @@ -0,0 +1 @@{newline}+first\r\n",
            );
            let sections = parse_commit_diff_sections(&patch);
            assert_eq!(sections[0].file, GitCommitFile { path: "한글 name.tex".into(), original_path: None, kind: GitChangeKind::Added });
            let right = sections[0].rows.iter().find_map(|row| match row {
                GitDiffRow::Pair { right, .. } => right.as_ref(), _ => None,
            }).unwrap();
            assert_eq!(right.text, "first\r", "file-content CR is part of the hunk, not header metadata");
        }
        let deleted = "diff --git \"a/name\\r.tex\" \"b/name\\r.tex\"\r\ndeleted file mode 100644\r\n--- \"a/name\\r.tex\"\t\r\n+++ /dev/null\r\n@@ -1 +0,0 @@\r\n-gone\r\n";
        assert_eq!(parse_commit_diff_sections(deleted)[0].file.path, "name\r.tex", "escaped CR remains part of a filename");
    }

    #[test]
    fn binary_and_mode_only_diff_headers_preserve_quoted_and_spaced_paths() {
        for (header, expected) in [
            ("diff --git \"a/\\355\\225\\234\\352\\270\\200 name.png\" \"b/\\355\\225\\234\\352\\270\\200 name.png\"", "한글 name.png"),
            ("diff --git \"a/new\\nline.png\" \"b/new\\nline.png\"", "new\nline.png"),
            ("diff --git a/two words.png b/two words.png", "two words.png"),
            ("diff --git a/name b/sub.png b/name b/sub.png", "name b/sub.png"),
        ] {
            let binary = format!("{header}\r\nBinary files a/old and b/destination differ\r\n");
            let sections = parse_commit_diff_sections(&binary);
            assert_eq!(sections[0].file.path, expected);
            assert!(sections[0].binary);
            let mode = format!("{header}\r\nold mode 100644\r\nnew mode 100755\r\n");
            assert_eq!(parse_commit_diff_sections(&mode)[0].file,
                GitCommitFile { path: expected.into(), original_path: None, kind: GitChangeKind::TypeChanged });
        }
    }

    #[test]
    fn worktree_rewrite_classification_includes_restore_and_hook_running_commits() {
        for args in [vec!["restore", "main.tex"], vec!["restore", "--worktree", "main.tex"],
            vec!["reset", "--hard"], vec!["reset", "--merge"], vec!["reset", "--keep"],
            vec!["merge", "feature"], vec!["rebase", "main"], vec!["cherry-pick", "abc"],
            vec!["revert", "abc"], vec!["commit", "-m", "message"], vec!["checkout-index", "-u", "--", "main.tex"]] {
            assert!(changes_worktree(&args.into_iter().map(String::from).collect::<Vec<_>>()));
        }
        for args in [vec!["restore", "--staged", "main.tex"], vec!["reset"], vec!["reset", "--soft"],
            vec!["rm", "--cached", "main.tex"], untrack_live_output_args().to_vec(),
            vec!["add", "main.tex"], vec!["push"], vec!["fetch"], vec!["init"]] {
            assert!(!changes_worktree(&args.into_iter().map(String::from).collect::<Vec<_>>()));
        }
    }

    #[test]
    fn status_parses_staged_unstaged_untracked() {
        let raw = "## main...origin/main [ahead 1, behind 2]\0 M modified.tex\0M  staged.tex\0?? new.tex\0";
        let s = parse_status(raw, "/tmp/paper");
        assert_eq!(s.branch, "main");
        assert_eq!(s.upstream.as_deref(), Some("origin/main"));
        assert_eq!((s.ahead, s.behind), (1, 2));
        assert_eq!(s.repo_name, "paper");
        assert_eq!(
            s.staged,
            vec![GitChange {
                path: "staged.tex".into(),
                original_path: None,
                kind: GitChangeKind::Modified,
                staged: true
            }]
        );
        assert_eq!(s.unstaged.len(), 2);
        assert_eq!(s.unstaged[0].kind, GitChangeKind::Modified);
        assert_eq!(s.unstaged[1].kind, GitChangeKind::Untracked);
    }

    #[test]
    fn status_parses_rename_pair_and_conflicts() {
        let raw = "## feature\0R  new.tex\0old.tex\0UU clash.tex\0";
        let s = parse_status(raw, "/r");
        assert_eq!(s.branch, "feature");
        assert_eq!(s.ahead, 0);
        assert_eq!(s.staged[0].kind, GitChangeKind::Renamed);
        assert_eq!(s.staged[0].original_path.as_deref(), Some("old.tex"));
        assert_eq!(s.unstaged[0].kind, GitChangeKind::Conflicted);
    }

    #[test]
    fn status_preserves_unicode_and_control_characters_in_paths() {
        let renamed = "한글/새 👩🏽‍💻\tname\n.tex";
        let original = "옛 이름/e\u{301}.tex";
        let s = parse_status(&format!("## main\0RM {renamed}\0{original}\0?? 123.tex\0!! ignored\0X\0"), "/repo");
        assert_eq!(s.staged[0].path, renamed);
        assert_eq!(s.staged[0].original_path.as_deref(), Some(original));
        assert_eq!(s.unstaged.iter().map(|c| c.path.as_str()).collect::<Vec<_>>(), vec![renamed, "123.tex"]);
    }

    #[test]
    fn status_handles_no_commits_and_detached() {
        let s = parse_status("## No commits yet on main\0?? a.tex\0", "/r");
        assert_eq!(s.branch, "main");
        let s = parse_status("## HEAD (no branch)\0", "/r");
        assert_eq!(s.branch, "HEAD");
    }

    /// A row's path names the file every row action passes to git, so a name
    /// that only decodes with U+FFFD in it would name its sibling instead.
    #[test]
    fn status_leaves_out_names_that_are_not_utf8() {
        let raw: &[u8] = b"## main\0?? x\xff.tex\0?? x\xef\xbf\xbd.tex\0R  new.tex\0o\xffld.tex\0R  n\xffew.tex\0old.tex\0 M ok.tex\0";
        let s = parse_status(raw, "/r");
        assert!(s.staged.is_empty(), "{:?}", s.staged);
        assert_eq!(
            s.unstaged
                .iter()
                .map(|c| c.path.as_str())
                .collect::<Vec<_>>(),
            ["x\u{FFFD}.tex", "ok.tex"]
        );
    }

    #[test]
    fn log_parses_refs_and_head() {
        // %h %an %at %D %s %H %B — %B repeats the subject and adds the body.
        let raw = "abc1234\x1fJane\x1f1700000000\x1fHEAD -> main, origin/main, tag: v1.2.0\x1fRelease v1.2.0\x1fabc1234fullhash00\x1fRelease v1.2.0\n\nBody line.\n\x1edef5678\x1fBob\x1f1699900000\x1f\x1fAdd feature\x1fdef5678fullhash00\x1fAdd feature\n\x1e";
        let commits = parse_log(raw);
        assert_eq!(commits.len(), 2);
        assert_eq!(commits[0].committed_at, 1_700_000_000);
        assert!(commits[0].is_head);
        assert_eq!(commits[0].refs, ["main", "origin/main", "tag: v1.2.0"]);
        assert_eq!(commits[0].subject, "Release v1.2.0");
        assert_eq!(commits[0].full_hash, "abc1234fullhash00");
        assert_eq!(commits[0].message, "Release v1.2.0\n\nBody line.");
        assert!(!commits[1].is_head);
        assert!(commits[1].refs.is_empty());
        assert_eq!(commits[1].message, "Add feature");
    }

    #[test]
    fn relative_age_follows_gits_thresholds() {
        let ago = |seconds: i64| relative_age(1_000_000 - seconds, 1_000_000);
        assert_eq!(ago(1), "1 second ago");
        assert_eq!(ago(120), "2 minutes ago");
        assert_eq!(ago(2 * 3600), "2 hours ago");
        assert_eq!(ago(3 * 86_400), "3 days ago");
        assert_eq!(ago(21 * 86_400), "3 weeks ago");
        assert_eq!(ago(90 * 86_400), "3 months ago");
        assert_eq!(ago(800 * 86_400), "2 years ago");
        assert_eq!(relative_age(2_000_000, 1_000_000), "0 seconds ago");
    }

    #[test]
    fn branches_parse_lines() {
        assert_eq!(parse_branches("main\nfeature\n"), ["main", "feature"]);
    }

    fn ctx(n: u32) -> GitDiffLine {
        GitDiffLine {
            number: n,
            text: format!("c{n}"),
            kind: GitDiffLineKind::Context,
        }
    }

    #[test]
    fn commit_files_parse_name_status() {
        let files = parse_commit_files("M\tmain.tex\nA\trefs.bib\nR100\told.tex\tnew.tex\n");
        assert_eq!(
            files,
            vec![
                GitCommitFile { path: "main.tex".into(), original_path: None, kind: GitChangeKind::Modified },
                GitCommitFile { path: "refs.bib".into(), original_path: None, kind: GitChangeKind::Added },
                // Rename rows carry the new path last — the diff targets it.
                GitCommitFile { path: "new.tex".into(), original_path: Some("old.tex".into()), kind: GitChangeKind::Renamed },
            ]
        );
        assert!(parse_commit_files("").is_empty());
    }

    #[test]
    fn file_diff_aligns_side_by_side() {
        let raw = "diff --git a/main.tex b/main.tex\nindex 1111111..2222222 100644\n--- a/main.tex\n+++ b/main.tex\n@@ -2,4 +2,5 @@ context\n keep\n-old line\n-another old\n+new line\n tail\n\\ No newline at end of file\n";
        let rows = parse_file_diff(raw);
        // 4 header metas + hunk + context + 2 change pairs + context + \-meta
        assert_eq!(rows.len(), 10);
        assert!(matches!(rows[4], GitDiffRow::Hunk(_)), "row 4 should be the @@ header");
        let GitDiffRow::Pair { left: l0, right: r0 } = &rows[5] else { panic!("row 5") };
        assert_eq!(
            l0.as_ref(),
            Some(&GitDiffLine { number: 2, text: "keep".into(), kind: GitDiffLineKind::Context })
        );
        assert_eq!(r0.as_ref().map(|l| l.number), Some(2));
        let GitDiffRow::Pair { left: l1, right: r1 } = &rows[6] else { panic!("row 6") };
        assert_eq!(
            l1.as_ref(),
            Some(&GitDiffLine { number: 3, text: "old line".into(), kind: GitDiffLineKind::Removed })
        );
        assert_eq!(
            r1.as_ref(),
            Some(&GitDiffLine { number: 3, text: "new line".into(), kind: GitDiffLineKind::Added })
        );
        let GitDiffRow::Pair { left: l2, right: r2 } = &rows[7] else { panic!("row 7") };
        assert_eq!(
            l2.as_ref(),
            Some(&GitDiffLine { number: 4, text: "another old".into(), kind: GitDiffLineKind::Removed })
        );
        assert!(r2.is_none());
        let GitDiffRow::Pair { left: l3, right: r3 } = &rows[8] else { panic!("row 8") };
        assert_eq!(l3.as_ref().map(|l| l.number), Some(5));
        assert_eq!(r3.as_ref().map(|l| l.number), Some(4));
        assert!(matches!(rows[9], GitDiffRow::Meta(_)), "row 9 should be the \\ meta");
    }

    #[test]
    fn file_diff_parses_no_index_new_file() {
        // `git diff --no-index /dev/null path` (untracked Changes rows)
        // emits a normal new-file block: `/dev/null` on the `---` side.
        let raw = "diff --git a/untracked.tex b/untracked.tex\nnew file mode 100644\nindex 0000000..d5a09df\n--- /dev/null\n+++ b/untracked.tex\n@@ -0,0 +1 @@\n+brand new\n";
        let rows = parse_file_diff(raw);
        // 5 header metas + hunk + one added pair.
        assert_eq!(rows.len(), 7);
        let GitDiffRow::Pair { left, right } = &rows[6] else { panic!("last row should be the added line") };
        assert!(left.is_none());
        assert_eq!(
            right.as_ref(),
            Some(&GitDiffLine { number: 1, text: "brand new".into(), kind: GitDiffLineKind::Added })
        );
    }

    #[test]
    fn file_diff_meta_only_for_binary() {
        let rows = parse_file_diff("diff --git a/a.pdf b/a.pdf\nBinary files differ\n");
        assert_eq!(
            rows,
            vec![
                GitDiffRow::Meta("diff --git a/a.pdf b/a.pdf".into()),
                GitDiffRow::Meta("Binary files differ".into()),
            ]
        );
    }

    #[test]
    fn commit_diff_splits_into_file_sections() {
        let raw = "diff --git a/a.tex b/a.tex\nindex 1111111..2222222 100644\n--- a/a.tex\n+++ b/a.tex\n@@ -1,2 +1,2 @@\n-old a\n+new a\n same\ndiff --git a/b.tex b/b.tex\nindex 3333333..4444444 100644\n--- a/b.tex\n+++ b/b.tex\n@@ -1,1 +1,2 @@\n keep b\n+added b\ndiff --git a/pic.pdf b/pic.pdf\nBinary files differ\n";
        let sections = parse_commit_diff(raw);
        assert_eq!(sections.len(), 3);
        assert_eq!(sections[0].0, "a.tex");
        assert!(!sections[0].1);
        // One removal+one addition aligned into a single pair row.
        let section0 = GitDiffFileSection {
            file: GitCommitFile { path: "a.tex".into(), original_path: None, kind: GitChangeKind::Modified },
            binary: sections[0].1,
            rows: sections[0].2.clone(),
        };
        assert_eq!(section0.additions(), 1);
        assert_eq!(section0.deletions(), 1);
        assert_eq!(sections[1].0, "b.tex");
        assert!(sections[2].1);
        assert_eq!(sections[2].0, "pic.pdf");
    }

    #[test]
    fn commit_diff_detects_binary_by_marker_alone() {
        let raw = "diff --git a/x.bin b/x.bin\nindex a..b 100644\nBinary files a/x.bin and b/x.bin differ\n";
        let sections = parse_commit_diff(raw);
        assert_eq!(sections.len(), 1);
        assert!(sections[0].1);
        assert_eq!(sections[0].0, "x.bin");
    }

    #[test]
    fn commit_diff_deleted_file_falls_back_to_old_path() {
        // Deleted files have `+++ /dev/null`, so the path comes from the
        // `diff --git` header's `b/` side instead.
        let raw = "diff --git a/gone.tex b/gone.tex\ndeleted file mode 100644\nindex 1111111..0000000\n--- a/gone.tex\n+++ /dev/null\n@@ -1,1 +0,0 @@\n-bye\n";
        let sections = parse_commit_diff(raw);
        assert_eq!(sections.len(), 1);
        assert_eq!(sections[0].0, "gone.tex");
    }

    #[test]
    fn working_file_diff_args_forms() {
        let unified = format!("--unified={DIFF_CONTEXT_LINES}");
        let row = |path: &str, original_path: Option<&str>, kind, staged| GitChange {
            path: path.into(),
            original_path: original_path.map(String::from),
            kind,
            staged,
        };
        let diff = |rest: &[&str]| {
            let mut args = vec!["diff", "--no-color", "--no-ext-diff", "--src-prefix=a/", "--dst-prefix=b/"];
            args.extend(rest);
            args.into_iter().map(String::from).collect::<Vec<_>>()
        };
        // Unstaged tracked: index ↔ worktree.
        assert_eq!(
            working_file_diff_args(&row("a.tex", None, GitChangeKind::Modified, false)),
            diff(&[&unified, "--", ":(literal)a.tex"])
        );
        // Unstaged deleted is the same form.
        assert_eq!(
            working_file_diff_args(&row("gone.tex", None, GitChangeKind::Deleted, false)),
            diff(&[&unified, "--", ":(literal)gone.tex"])
        );
        // Staged: HEAD ↔ index.
        assert_eq!(
            working_file_diff_args(&row("a.tex", None, GitChangeKind::Modified, true)),
            diff(&["--staged", &unified, "--", ":(literal)a.tex"])
        );
        // Staged renames list both paths so git pairs them.
        assert_eq!(
            working_file_diff_args(&row("new.tex", Some("old.tex"), GitChangeKind::Renamed, true)),
            diff(&["--staged", &unified, "--", ":(literal)old.tex", ":(literal)new.tex"])
        );
        // Untracked: --no-index against /dev/null (exits 1 on differences).
        assert_eq!(
            working_file_diff_args(&row("new.tex", None, GitChangeKind::Untracked, false)),
            diff(&["--no-index", &unified, "--", "/dev/null", "new.tex"])
        );
    }

    #[test]
    fn changed_word_ranges_mark_each_edited_word() {
        // Two separate edits in one long line stay two ranges per side;
        // the old prefix/suffix trim shaded everything between them.
        assert_eq!(
            changed_word_ranges("the cat sat on the mat", "the dog sat on the rug"),
            (vec![4..7, 19..22], vec![4..7, 19..22])
        );
        // Changed words separated only by whitespace merge into one span.
        assert_eq!(changed_word_ranges("a b c d", "a x y d"), (vec![2..5], vec![2..5]));
        // Insertions and deletions mark only their own side.
        assert_eq!(changed_word_ranges("see \\cite{a}.", "see \\cite{a,b}."), (vec![], vec![11..13]));
        // Ranges count Unicode scalars, not bytes.
        assert_eq!(changed_word_ranges("café au lait", "café au thé"), (vec![8..12], vec![8..11]));
        assert_eq!(changed_word_ranges("same", "same"), (vec![], vec![]));
        assert_eq!(changed_word_ranges("", "foo"), (vec![], vec![0..3]));
        assert_eq!(changed_word_ranges("a b", "a  b"), (vec![1..2], vec![1..3]));
    }

    #[test]
    fn diff_matches_aligns_common_items_and_respects_the_edit_cap() {
        let a = ["a", "b", "c", "d"];
        let b = ["a", "x", "c", "d", "e"];
        assert_eq!(diff_matches(&a, &b, 100), Some(vec![(0, 0), (2, 2), (3, 3)]));
        assert_eq!(diff_matches(&a, &b, 1), None);
        assert_eq!(diff_matches::<&str>(&[], &[], 0), Some(vec![]));
    }

    #[test]
    fn diff_matches_finds_a_longest_common_subsequence() {
        let mut seed = 7u32;
        let mut next = move || { seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345); (seed >> 16) % 4 };
        for _ in 0..300 {
            let a: Vec<u32> = (0..next() * 3).map(|_| next()).collect();
            let b: Vec<u32> = (0..next() * 3).map(|_| next()).collect();
            let pairs = diff_matches(&a, &b, usize::MAX).unwrap();
            assert!(pairs.windows(2).all(|w| w[0].0 < w[1].0 && w[0].1 < w[1].1));
            assert!(pairs.iter().all(|&(i, j)| a[i] == b[j]));
            let mut lcs = vec![vec![0; b.len() + 1]; a.len() + 1];
            for i in (0..a.len()).rev() {
                for j in (0..b.len()).rev() {
                    lcs[i][j] = if a[i] == b[j] { lcs[i + 1][j + 1] + 1 } else { lcs[i + 1][j].max(lcs[i][j + 1]) };
                }
            }
            assert_eq!(pairs.len(), lcs[0][0], "{a:?} {b:?}");
        }
    }

    #[test]
    fn latexdiff_plan_flattens_and_follows_the_build_engine() {
        assert_eq!(
            latexdiff_args("abc123", "main.tex", "/tmp/o"),
            ["--git", "--flatten", "--dir=/tmp/o", "-r", "abc123", "main.tex"]
        );
        assert_eq!(latexdiff_output("main.tex", "abc123"), "main-diffabc123.tex");
        assert_eq!(
            latexdiff_compile_args("-pdfxe", "/tmp/o/m-diffa.tex", "/tmp/o"),
            ["-pdfxe", "-norc", "-interaction=nonstopmode", "-outdir=/tmp/o", "/tmp/o/m-diffa.tex"]
        );
        // R12M-39: the engine the build runs, then the one a command Pitex
        // cannot read names, then the document's.
        for (build, command, document, option) in [
            (Some("xelatex"), "latexmk -pdf -interaction=nonstopmode -synctex=1 {file}", Some("xelatex"), "-pdfxe"),
            (Some("lualatex"), "", None, "-pdflua"),
            (Some("pdflatex"), "xelatex -interaction=nonstopmode -synctex=1 {file}", Some("pdflatex"), "-pdf"),
            (None, "tectonic --synctex {file}", None, "-pdfxe"),
            (None, "Tectonic -X compile {file}", Some("pdflatex"), "-pdfxe"),
            (None, "latexmk -pdfxe {file} && open {filename}.pdf", None, "-pdfxe"),
            (None, "latexmk -pdf -pdflatex=\"lualatex %O %S\" {file}", None, "-pdflua"),
            (None, "latexmk -pdf {file} && open {filename}.pdf", Some("xelatex"), "-pdf"),
            (None, "make paper", Some("xelatex"), "-pdfxe"),
            (None, "./make-pdf.sh {file}", Some("lualatex"), "-pdflua"),
            (None, "make paper", None, "-pdf"),
        ] {
            assert_eq!(latexdiff_engine(build, command, document), option, "{command} {document:?}");
        }
        assert!(validate_latexdiff_inputs("abc123", "main.tex").is_ok());
        assert!(validate_latexdiff_inputs("abc123", "my paper.tex").is_ok());
        assert!(validate_latexdiff_inputs("abc123", "a\"b.tex").is_err());
        assert!(validate_latexdiff_inputs("abc123", "-evil.tex").is_err());
        assert!(validate_latexdiff_inputs("abc123", "sub/main.tex").is_err());
        assert!(validate_latexdiff_inputs("-bad", "main.tex").is_err());
        assert!(validate_latexdiff_inputs("abc;id", "main.tex").is_err());
    }

    #[test]
    fn display_items_fold_long_context() {
        // 20 unchanged context lines: VSCode folds the middle run,
        // keeping edge_context lines at each end of the fold.
        let mut rows: Vec<GitDiffRow> = (1..=20)
            .map(|n| GitDiffRow::Pair {
                left: Some(ctx(n)),
                right: Some(ctx(n)),
            })
            .collect();
        rows.push(GitDiffRow::Pair {
            left: Some(GitDiffLine { number: 21, text: "old".into(), kind: GitDiffLineKind::Removed }),
            right: Some(GitDiffLine { number: 21, text: "new".into(), kind: GitDiffLineKind::Added }),
        });
        let items = display_items(&rows, 3);
        // 3 context + fold(14) + 3 context + 1 change pair = 8 items.
        assert_eq!(items.len(), 8);
        let GitDiffItem::Fold { pairs, .. } = &items[3] else {
            panic!("middle item should be a fold")
        };
        assert_eq!(pairs.len(), 14);
        let GitDiffItem::Pair { left, right } = &items[7] else {
            panic!("last item should be the change")
        };
        assert_eq!(left.as_ref().map(|l| l.kind), Some(GitDiffLineKind::Removed));
        assert_eq!(right.as_ref().map(|l| l.kind), Some(GitDiffLineKind::Added));
    }

    #[test]
    fn display_items_short_context_stays_flat() {
        let rows: Vec<GitDiffRow> = (1..=6)
            .map(|n| GitDiffRow::Pair {
                left: Some(ctx(n)),
                right: Some(ctx(n)),
            })
            .collect();
        let items = display_items(&rows, 3);
        assert_eq!(items.len(), 6);
        assert!(items.iter().all(|i| matches!(i, GitDiffItem::Pair { .. })));
    }

    #[test]
    fn display_items_hunk_becomes_gap() {
        // A `@@` boundary (file longer than DIFF_CONTEXT_LINES) turns into
        // a non-expandable gap sized by the hidden old-side lines.
        let rows = vec![
            GitDiffRow::Pair {
                left: Some(GitDiffLine { number: 10, text: "c".into(), kind: GitDiffLineKind::Context }),
                right: Some(GitDiffLine { number: 10, text: "c".into(), kind: GitDiffLineKind::Context }),
            },
            GitDiffRow::Hunk("@@ -110,3 +110,3 @@".into()),
            GitDiffRow::Pair {
                left: Some(GitDiffLine { number: 110, text: "x".into(), kind: GitDiffLineKind::Removed }),
                right: Some(GitDiffLine { number: 110, text: "y".into(), kind: GitDiffLineKind::Added }),
            },
        ];
        let items = display_items(&rows, 3);
        assert_eq!(items.len(), 3);
        let GitDiffItem::Gap { old_lines } = items[1] else {
            panic!("hunk header should become a gap")
        };
        assert_eq!(old_lines, 99); // old lines 11...109 hidden
    }

    #[test]
    fn gutter_diff_marks_added_modified_and_deleted_lines() {
        assert!(gutter_diff("a\nb\nc\n", "a\nb\nc\n").is_empty());
        assert_eq!(head_file_args("sec/intro.tex"), ["show", "HEAD:sec/intro.tex"]);

        // Modified line 1, added line 3, deleted after line 0.
        let marks = gutter_diff("a\nb\nc\nd\n", "a\nB\nc\nNEW\nd\n");
        assert_eq!(marks.get(&0), None);
        assert_eq!(marks.get(&1), Some(&GitGutterMark::Modified));
        assert_eq!(marks.get(&2), None);
        assert_eq!(marks.get(&3), Some(&GitGutterMark::Added));
        assert_eq!(marks.get(&4), None);

        let del = gutter_diff("a\nb\nc\n", "a\nc\n");
        assert_eq!(del.get(&0), Some(&GitGutterMark::Deleted));
        assert_eq!(del.len(), 1);

        let del_top = gutter_diff("drop\nkeep\n", "keep\n");
        assert_eq!(del_top.get(&0), Some(&GitGutterMark::Deleted));

        // CRLF vs LF must compare equal (Windows core.autocrlf=true).
        assert!(gutter_diff("a\nb\nc\n", "a\r\nb\r\nc\r\n").is_empty());

        // Pure large insert (>1024 lines) must not hit the Myers edit cap.
        let big = "line\n".repeat(1200);
        let big_marks = gutter_diff("", &big);
        assert_eq!(big_marks.get(&0), Some(&GitGutterMark::Added));
        assert_eq!(big_marks.get(&1199), Some(&GitGutterMark::Added));
    }

    #[test]
    fn stash_blame_and_conflict_helpers() {
        assert_eq!(stash_push_args(""), ["stash", "push", "-u"]);
        assert_eq!(stash_push_args("wip"), ["stash", "push", "-u", "-m", "wip"]);
        assert_eq!(stash_apply_args("deadbeef"), ["stash", "apply", "deadbeef"]);
        assert_eq!(stash_rev_parse_args("stash@{0}"), ["rev-parse", "--verify", "--quiet", "stash@{0}"]);
        assert_eq!(stash_pop_args("stash@{0}"), ["stash", "pop", "stash@{0}"]);
        assert_eq!(stash_drop_args("stash@{1}"), ["stash", "drop", "stash@{1}"]);
        let stashes = parse_stash_list("0123456789abcdef0123456789abcdef01234567\x1fstash@{0}\x1f2 hours ago\x1fWIP on main: intro\n");
        assert_eq!(stashes.len(), 1);
        assert_eq!(stashes[0].oid, "0123456789abcdef0123456789abcdef01234567");
        assert_eq!(stashes[0].reference, "stash@{0}");
        assert_eq!(stashes[0].message, "WIP on main: intro");
        assert_eq!(stashes[0].relative_date, "2 hours ago");

        assert_eq!(blame_line_args("main.tex", 12), ["blame", "-L", "12,12", "--porcelain", "--", "main.tex"]);
        let blame = parse_blame_porcelain(
            "abcdef1234567890abcdef1234567890abcdef12 12 12 1\n\
             author Ada Lovelace\n\
             author-time 1700000000\n\
             summary Clarify proof\n",
        )
        .unwrap();
        assert_eq!(blame.hash, "abcdef1");
        assert_eq!(blame.author, "Ada Lovelace");
        assert_eq!(blame.timestamp, 1700000000);
        assert_eq!(blame.summary, "Clarify proof");
        assert!(!blame.uncommitted);

        let uncomm = parse_blame_porcelain("0000000000000000000000000000000000000000 1 1 1\nauthor Not Committed Yet\n").unwrap();
        assert!(uncomm.uncommitted);

        assert_eq!(checkout_ours_args("main.tex"), ["checkout", "--ours", "--", ":(literal)main.tex"]);
        assert_eq!(checkout_theirs_args("main.tex"), ["checkout", "--theirs", "--", ":(literal)main.tex"]);
        assert_eq!(stage_args("chapter[1].tex"), ["add", "--", ":(literal)chapter[1].tex"]);
        assert_eq!(stage_args(":colon.tex"), ["add", "--", ":(literal):colon.tex"]);

        let conflicted = "before\n<<<<<<< HEAD\nours line\n||||||| base\nbase line\n=======\ntheirs line\n>>>>>>> branch\nafter\n";
        let blocks = find_conflict_blocks(conflicted);
        assert_eq!(blocks.len(), 1);
        assert_eq!(resolve_conflict_at_line(conflicted, 2, GitConflictChoice::Current).unwrap(), "before\nours line\nafter\n");
        assert_eq!(resolve_conflict_at_line(conflicted, 2, GitConflictChoice::Incoming).unwrap(), "before\ntheirs line\nafter\n");
        assert_eq!(resolve_conflict_at_line(conflicted, 0, GitConflictChoice::Both).unwrap(), "before\nours line\ntheirs line\nafter\n");

        // Between two conflicts the one below the caret is next, after the last one the first.
        let two = "<<<<<<< A\na\n=======\nb\n>>>>>>> B\nmid\n<<<<<<< A\nc\n=======\nd\n>>>>>>> B\nend\n";
        assert_eq!(resolve_conflict_at_line(two, 5, GitConflictChoice::Current).unwrap(), "<<<<<<< A\na\n=======\nb\n>>>>>>> B\nmid\nc\nend\n");
        assert_eq!(resolve_conflict_at_line(two, 11, GitConflictChoice::Current).unwrap(), "a\nmid\n<<<<<<< A\nc\n=======\nd\n>>>>>>> B\nend\n");

        // Stash worktree classification.
        assert!(changes_worktree(&stash_push_args("")));
        assert!(changes_worktree(&stash_pop_args("stash@{0}")));
        assert!(!changes_worktree(&stash_drop_args("stash@{0}")));

        // Empty current side with diff3 base must not emit a spurious blank line.
        let empty_ours = "top\n<<<<<<< HEAD\n||||||| base\nold\n=======\nnew\n>>>>>>> b\nend\n";
        assert_eq!(resolve_conflict_at_line(empty_ours, 2, GitConflictChoice::Current).unwrap(), "top\nend\n");

        // Unclosed <<<<<<< earlier in file must not swallow text before a real block.
        let unclosed = "<<<<<<< stray\nkeep me\n<<<<<<< HEAD\na\n=======\nb\n>>>>>>> x\n";
        assert_eq!(find_conflict_blocks(unclosed).len(), 1);
        assert_eq!(resolve_conflict_at_line(unclosed, 4, GitConflictChoice::Incoming).unwrap(), "<<<<<<< stray\nkeep me\nb\n");

        // Banner "========" is not a conflict separator.
        let banner = "<<<<<<< HEAD\na\n========\nb\n>>>>>>> x\n";
        assert!(find_conflict_blocks(banner).is_empty());

        // CRLF merge conflicts must be detected and resolved while preserving CRLF endings.
        let crlf = "before\r\n<<<<<<< HEAD\r\nours line\r\n||||||| base\r\nbase line\r\n=======\r\ntheirs line\r\n>>>>>>> branch\r\nafter\r\n";
        assert_eq!(find_conflict_blocks(crlf).len(), 1);
        assert_eq!(resolve_conflict_at_line(crlf, 2, GitConflictChoice::Current).unwrap(), "before\r\nours line\r\nafter\r\n");
        assert_eq!(resolve_conflict_at_line(crlf, 2, GitConflictChoice::Incoming).unwrap(), "before\r\ntheirs line\r\nafter\r\n");
        assert_eq!(resolve_conflict_at_line(crlf, 0, GitConflictChoice::Both).unwrap(), "before\r\nours line\r\ntheirs line\r\nafter\r\n");
    }

    /// Gutter and conflict lines count a lone CR like the editor does, and
    /// a resolved block keeps every line's own break.
    #[test]
    fn gutter_and_conflict_lines_count_lone_carriage_returns_like_the_editor() {
        // Line 2 changed in a classic Mac file; line breaks alone are no change.
        let marks = gutter_diff("a\rb\rc\r", "a\rb\rC\r");
        assert_eq!(marks.into_iter().collect::<Vec<_>>(), [(2, GitGutterMark::Modified)]);
        assert!(gutter_diff("a\rb\n", "a\r\nb\r").is_empty());

        let mac = "x\r<<<<<<< HEAD\rours\r=======\rtheirs\r>>>>>>> b\ry\r";
        let blocks = find_conflict_blocks(mac);
        assert_eq!((blocks[0].start_line, blocks[0].sep_line, blocks[0].end_line), (1, 3, 5));
        assert_eq!((blocks[0].current.as_str(), blocks[0].incoming.as_str()), ("ours", "theirs"));
        assert_eq!(resolve_conflict_at_line(mac, 2, GitConflictChoice::Both).unwrap(), "x\rours\rtheirs\ry\r");
        // Mixed endings: each kept line keeps its own break.
        let mixed = "x\n<<<<<<< HEAD\r\nours\r=======\ntheirs\r\n>>>>>>> b\ny";
        assert_eq!(resolve_conflict_at_line(mixed, 1, GitConflictChoice::Both).unwrap(), "x\nours\rtheirs\r\ny");
        // An end marker on the last line, with no break, leaves none behind.
        let last = "x\r<<<<<<< HEAD\rours\r=======\r>>>>>>> b";
        assert_eq!(resolve_conflict_at_line(last, 1, GitConflictChoice::Current).unwrap(), "x\rours");
        assert_eq!(resolve_conflict_at_line(last, 1, GitConflictChoice::Incoming).unwrap(), "x");
    }

    /// R9W-13: hundreds of staged paths would pass Windows' command-line
    /// limit; without an unmerged entry the whole tree is unstaged instead.
    #[test]
    fn unstage_all_of_many_paths_stays_under_the_windows_command_limit() {
        let change = |path: &str, kind, staged| GitChange { path: path.into(), original_path: None, kind, staged };
        let status = |staged: Vec<GitChange>, unstaged: Vec<GitChange>| GitStatus {
            hidden: 0,
            hidden_staged: 0,
            merging: false,
            root: "/p".into(),
            repo_name: "p".into(),
            branch: "main".into(),
            head_oid: None,
            upstream: None,
            ahead: 0,
            behind: 0,
            staged,
            unstaged,
        };
        let staged: Vec<GitChange> = (0..1000)
            .map(|i| change(&format!("figures/dataset/sample-{i:04}-with-a-long-name.png"), GitChangeKind::Added, true))
            .collect();
        let many = status(staged.clone(), vec![]);
        // R10L-01: every command stays under the limit and the commands
        // name each staged path once, with no whole-tree pathspec.
        for commands in [unstage_all_staged_args(&many).unwrap(), unstage_all_fallback_args(&many).unwrap()] {
            assert!(commands.len() > 1);
            assert!(commands.iter().all(|c| c[3..].iter().map(|p| p.len() + 3).sum::<usize>() <= UNSTAGE_ALL_COMMAND_LIMIT));
            let named: Vec<&String> = commands.iter().flat_map(|c| &c[3..]).collect();
            assert_eq!(named.len(), 1000);
            assert!(named.iter().all(|p| p.starts_with(":(literal)figures/")));
        }
        // A short list stays one command.
        let few = status(vec![change("a.tex", GitChangeKind::Modified, true)], vec![]);
        assert_eq!(unstage_all_staged_args(&few).unwrap(), [["restore", "--staged", "--", ":(literal)a.tex"]]);
    }

    #[test]
    fn unstage_all_of_a_long_list_keeps_intent_to_add_entries() {
        let dir = std::env::temp_dir().join(format!("pitex-git-core-r10l01-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("figures")).unwrap();
        let git = |a: &[&str]| {
            std::process::Command::new("git")
                .args(a)
                .current_dir(&dir)
                .env("GIT_AUTHOR_NAME", "t")
                .env("GIT_AUTHOR_EMAIL", "t@t")
                .env("GIT_COMMITTER_NAME", "t")
                .env("GIT_COMMITTER_EMAIL", "t@t")
                .output()
                .unwrap()
        };
        assert!(git(&["init", "-q"]).status.success());
        assert!(git(&["commit", "-q", "--allow-empty", "-m", "base"]).status.success());
        for i in 0..1000 {
            std::fs::write(dir.join(format!("figures/sample-{i:04}-with-a-long-name.png")), "x").unwrap();
        }
        std::fs::write(dir.join("ita.tex"), "new\n").unwrap();
        assert!(git(&["add", "figures"]).status.success());
        assert!(git(&["add", "-N", "ita.tex"]).status.success());
        let status = parse_status(&git(&["status", "--porcelain=v1", "-z", "-b"]).stdout, "");
        assert_eq!(status.staged.len(), 1000);
        let commands = unstage_all_staged_args(&status).unwrap();
        assert!(commands.len() > 1);
        for command in &commands {
            let args: Vec<&str> = command.iter().map(String::as_str).collect();
            assert!(git(&args).status.success());
        }
        let after = String::from_utf8(git(&["status", "--porcelain=v1"]).stdout).unwrap();
        assert!(after.lines().any(|l| l == " A ita.tex"), "{after}");
        assert!(!after.lines().any(|l| l.starts_with('A')), "{after}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unstage_all_args_preserves_merge_head_and_targets_staged_only() {
        let args: Vec<String> = unstage_all_args().map(String::from).to_vec();
        assert_eq!(args, ["restore", "--staged", "--", "."]);
        assert!(!changes_worktree(&args));

        let status = parse_status("## main\0M  methods.tex\0UU intro.tex\0", "");
        let staged_only = unstage_all_staged_args(&status).unwrap();
        assert_eq!(staged_only, [["restore", "--staged", "--", ":(literal)methods.tex"]]);
        assert!(!changes_worktree(&staged_only[0]));

        let empty = parse_status("## main\0UU intro.tex\0", "");
        assert!(unstage_all_staged_args(&empty).is_none());

        // Real git check: unstage_all_args keeps MERGE_HEAD, and unstage_all_staged_args
        // also keeps conflicted entries unmerged so commit_steps stays blocked.
        let dir = std::env::temp_dir().join(format!(
            "pitex-git-core-r6-03-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let git = |a: &[&str]| {
            std::process::Command::new("git")
                .args(a)
                .current_dir(&dir)
                .env("GIT_AUTHOR_NAME", "t")
                .env("GIT_AUTHOR_EMAIL", "t@t")
                .env("GIT_COMMITTER_NAME", "t")
                .env("GIT_COMMITTER_EMAIL", "t@t")
                .output()
                .unwrap()
        };
        assert!(git(&["init", "-b", "main", "-q"]).status.success());
        std::fs::write(dir.join("intro.tex"), "base\n").unwrap();
        std::fs::write(dir.join("methods.tex"), "base\n").unwrap();
        assert!(git(&["add", "."]).status.success());
        assert!(git(&["commit", "-qm", "base"]).status.success());
        assert!(git(&["checkout", "-qb", "coauthor"]).status.success());
        std::fs::write(dir.join("intro.tex"), "theirs\n").unwrap();
        std::fs::write(dir.join("methods.tex"), "coauthor\n").unwrap();
        assert!(git(&["commit", "-qam", "coauthor"]).status.success());
        assert!(git(&["checkout", "-q", "main"]).status.success());
        std::fs::write(dir.join("intro.tex"), "ours\n").unwrap();
        assert!(git(&["commit", "-qam", "ours"]).status.success());
        let _ = git(&["merge", "coauthor"]);
        assert!(dir.join(".git/MERGE_HEAD").exists());

        // First: unstage_all_staged_args unstages methods.tex while preserving both MERGE_HEAD and UU intro.tex.
        let raw = git(&["status", "--porcelain=v1", "-z", "-b"]).stdout;
        let parsed = parse_status(&raw, "");
        let cmd = unstage_all_staged_args(&parsed).unwrap().remove(0);
        let cmd_refs: Vec<&str> = cmd.iter().map(String::as_str).collect();
        assert!(git(&cmd_refs).status.success());
        assert!(dir.join(".git/MERGE_HEAD").exists(), "MERGE_HEAD must survive unstage");
        let after_raw = git(&["status", "--porcelain=v1", "-z", "-b"]).stdout;
        let after = parse_status(&after_raw, "");
        assert!(after.staged.is_empty());
        assert!(after.unstaged.iter().any(|c| c.path == "intro.tex" && c.kind == GitChangeKind::Conflicted));
        assert!(!after.has_committable_changes());

        // Second: path-scoped unstage_all_args() also preserves MERGE_HEAD.
        assert!(git(&unstage_all_args()).status.success());
        assert!(dir.join(".git/MERGE_HEAD").exists(), "MERGE_HEAD must survive unstage_all_args");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn status_parses_worktree_rename_and_copy_without_spurious_staged_row() {
        let status = parse_status("## main\0 R new.tex\0my chapter.tex\0 C dup.tex\0src file.tex\0", "");
        assert!(status.staged.is_empty(), "worktree rename/copy must not create staged rows: {:?}", status.staged);
        assert_eq!(status.unstaged.len(), 2);
        assert_eq!(status.unstaged[0].path, "new.tex");
        assert_eq!(status.unstaged[0].original_path.as_deref(), Some("my chapter.tex"));
        assert_eq!(status.unstaged[0].kind, GitChangeKind::Renamed);
        assert!(!status.unstaged[0].staged);
        assert_eq!(status.unstaged[1].path, "dup.tex");
        assert_eq!(status.unstaged[1].original_path.as_deref(), Some("src file.tex"));
        assert_eq!(status.unstaged[1].kind, GitChangeKind::Copied);
        assert!(!status.unstaged[1].staged);
        assert_eq!(
            commit_steps(&status, "rename"),
            Some(vec![
                untrack_live_output_args().map(String::from).to_vec(),
                commit_args("rename", true),
            ])
        );
    }

    #[test]
    fn verified_stash_drop_removes_only_the_stash_that_still_has_the_oid() {
        let dir = std::env::temp_dir().join(format!("pitex-git-core-stash-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let git = |a: &[String]| {
            std::process::Command::new("git")
                .args(a)
                .current_dir(&dir)
                .env("GIT_AUTHOR_NAME", "t")
                .env("GIT_AUTHOR_EMAIL", "t@t")
                .env("GIT_COMMITTER_NAME", "t")
                .env("GIT_COMMITTER_EMAIL", "t@t")
                .output()
                .unwrap()
        };
        let run = |a: &[&str]| assert!(git(&a.iter().map(|s| s.to_string()).collect::<Vec<_>>()).status.success(), "{a:?}");
        run(&["init", "-q", "-b", "main"]);
        std::fs::write(dir.join("a.tex"), "base\n").unwrap();
        run(&["add", "."]);
        run(&["commit", "-qm", "base"]);
        for text in ["one\n", "two\n", "three\n"] {
            std::fs::write(dir.join("a.tex"), text).unwrap();
            run(&["stash", "push", "-q", "-m", text.trim()]);
        }
        let oids = |_: ()| {
            String::from_utf8(git(&["stash".into(), "list".into(), "--format=%H".into()]).stdout).unwrap().lines().map(String::from).collect::<Vec<_>>()
        };
        let before = oids(());
        assert_eq!(before.len(), 3);

        let stale = git(&verified_stash_drop_args("stash@{1}", &before[2]));
        assert!(!stale.status.success());
        assert_eq!(oids(()), before, "a stash that moved must stay");

        assert!(git(&verified_stash_drop_args("stash@{1}", &before[1])).status.success());
        assert_eq!(oids(()), [before[0].clone(), before[2].clone()]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn untracked_file_diff_matches_git_for_text_empty_and_binary_files() {
        let dir = std::env::temp_dir().join(format!("pitex-git-core-untracked-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let cases: [(&str, &[u8]); 4] = [
            ("two.tex", b"one\ntwo\n"),
            ("loose.tex", b"no newline"),
            ("empty.tex", b""),
            ("blob.bin", b"\0\x01\x02"),
        ];
        for (name, content) in cases {
            std::fs::write(dir.join(name), content).unwrap();
            let git = std::process::Command::new("git")
                .args(["diff", "--no-index", "--unified=3", "--", "/dev/null", name])
                .current_dir(&dir)
                .output()
                .unwrap();
            let git = String::from_utf8(git.stdout).unwrap();
            let ours = untracked_file_diff(name, content);
            // The index line carries hashes, and Git also records the file mode.
            let essential = |text: &str| text.lines().filter(|l| !l.starts_with("index ") && !l.starts_with("new file mode")).collect::<Vec<_>>().join("\n");
            assert_eq!(essential(&ours), essential(&git), "{name}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A repository in a fresh temporary folder, removed on drop.
    struct TempRepo(std::path::PathBuf);

    impl Drop for TempRepo {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    impl TempRepo {
        fn new(tag: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("pitex-git-core-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let repo = Self(dir);
            repo.git(&[], &["init", "-q", "-b", "main"]);
            repo
        }

        fn write(&self, name: &str, text: &str) {
            std::fs::write(self.0.join(name), text).unwrap();
        }

        /// What `git -c <setting>… <args>` printed.
        fn git<S: AsRef<std::ffi::OsStr>>(&self, settings: &[&str], args: &[S]) -> String {
            let mut command = std::process::Command::new("git");
            for setting in settings {
                command.args(["-c", setting]);
            }
            let output = command
                .args(args)
                .current_dir(&self.0)
                .env("GIT_AUTHOR_NAME", "t")
                .env("GIT_AUTHOR_EMAIL", "t@t")
                .env("GIT_COMMITTER_NAME", "t")
                .env("GIT_COMMITTER_EMAIL", "t@t")
                .output()
                .unwrap();
            String::from_utf8(output.stdout).unwrap()
        }
    }

    #[test]
    fn patches_read_the_same_under_the_users_diff_settings() {
        let repo = TempRepo::new("diff-settings");
        repo.write("main.tex", "one\ntwo\nthree\n");
        repo.git(&[], &["add", "."]);
        repo.git(&[], &["commit", "-qm", "first"]);
        repo.write("main.tex", "one\nTWO\nthree\n");
        repo.write("new.tex", "new\n");
        let counts = |raw: &str| {
            let file = GitCommitFile { path: String::new(), original_path: None, kind: GitChangeKind::Modified };
            let section = GitDiffFileSection { file, binary: false, rows: parse_file_diff(raw) };
            (section.additions(), section.deletions())
        };
        let row = |path: &str, kind, staged| GitChange { path: path.into(), original_path: None, kind, staged };
        let settings = ["color.ui=always", "diff.external=echo external", "diff.noprefix=true", "diff.mnemonicPrefix=true"];
        for setting in settings {
            let git = |args: &[String]| repo.git(&[setting], args);
            assert_eq!(counts(&git(&working_file_diff_args(&row("main.tex", GitChangeKind::Modified, false)))), (1, 1), "{setting}");
            assert_eq!(counts(&git(&working_file_diff_args(&row("new.tex", GitChangeKind::Untracked, false)))), (1, 0), "{setting}");
            let suggestion = repo.git(&[setting], &diff_args(false));
            assert!(suggestion.contains("\n+TWO\n") && !suggestion.contains('\x1b'), "{setting}: {suggestion:?}");
        }
        repo.git(&[], &["commit", "-qam", "second"]);
        let hash = repo.git(&[], &["rev-parse", "HEAD"]).trim().to_string();
        repo.write("main.tex", "one\nTWO\n3\n");
        repo.git(&[], &["add", "main.tex"]);
        for setting in settings {
            let git = |args: &[String]| repo.git(&[setting], args);
            assert_eq!(counts(&git(&working_file_diff_args(&row("main.tex", GitChangeKind::Modified, true)))), (1, 1), "{setting}");
            assert_eq!(counts(&git(&file_diff_args(&hash, "main.tex"))), (1, 1), "{setting}");
            let sections = parse_commit_diff_sections(&git(&commit_diff_args(&hash)));
            let files: Vec<_> = sections.iter().map(|s| (s.file.path.as_str(), s.additions(), s.deletions())).collect();
            assert_eq!(files, [("main.tex", 1, 1)], "{setting}");
        }
    }

    /// R12M-38: `log.showSignature` prints the check of a signed commit in
    /// front of the hash, the file list and the patch.
    #[test]
    fn a_signed_commit_reads_the_same_with_show_signature_on() {
        let repo = TempRepo::new("show-signature");
        repo.write("main.tex", "one\n");
        repo.git(&[], &["add", "."]);
        repo.git(&[], &["commit", "-qm", "first"]);
        // git shows what the checking program says about any `gpgsig` header:
        // here git's own usage text, so the test needs neither gpg nor a key.
        let plain = repo.git(&[], &["cat-file", "commit", "HEAD"]);
        let signature = "gpgsig -----BEGIN PGP SIGNATURE-----\n \n x\n -----END PGP SIGNATURE-----\n\n";
        repo.write("signed", &plain.replacen("\n\n", &format!("\n{signature}"), 1));
        let hash = repo.git(&[], &["hash-object", "-t", "commit", "-w", "--no-filters", "signed"]).trim().to_string();
        repo.git(&[], &["update-ref", "HEAD", &hash]);
        let on = ["log.showSignature=true", "gpg.program=git"];
        assert!(repo.git(&on, &["log", "--format=%h"]).lines().count() > 1, "git must print the check here");
        let commits = parse_log(&repo.git(&on, &log_args(80)));
        assert_eq!(commits.len(), 1);
        assert_eq!((commits[0].full_hash.as_str(), commits[0].subject.as_str()), (hash.as_str(), "first"));
        assert!(hash.starts_with(&commits[0].hash), "{:?}", commits[0].hash);
        assert!(validate_latexdiff_inputs(&commits[0].hash, "main.tex").is_ok());
        let files = parse_commit_files(&repo.git(&on, &commit_files_args(&hash)));
        assert_eq!(files, [GitCommitFile { path: "main.tex".into(), original_path: None, kind: GitChangeKind::Added }]);
        for args in [commit_diff_args(&hash), file_diff_args(&hash, "main.tex")] {
            assert_eq!(repo.git(&on, &args), repo.git(&[], &args));
        }
        assert_eq!(repo.git(&on, &head_file_args("main.tex")), "one\n", "a blob has no signature");
    }

    /// The left column is our side of the conflict, the right column the
    /// working file, each with its own line numbers.
    #[test]
    fn a_conflicted_row_diffs_the_working_file_against_our_side() {
        let repo = TempRepo::new("conflict-diff");
        repo.write("m.tex", "a\nb\nc\n");
        repo.write("du.tex", "y\n");
        repo.write("ud.tex", "x\n");
        repo.git(&[], &["add", "."]);
        repo.git(&[], &["commit", "-qm", "base"]);
        repo.git(&[], &["switch", "-qc", "theirs"]);
        repo.write("m.tex", "a\nB-theirs\nc\n");
        repo.write("du.tex", "y2\n");
        repo.git(&[], &["rm", "-q", "ud.tex"]);
        repo.git(&[], &["commit", "-qam", "theirs"]);
        repo.git(&[], &["switch", "-q", "main"]);
        repo.write("m.tex", "a\nB-ours\nc\n");
        repo.write("ud.tex", "x2\n");
        repo.git(&[], &["rm", "-q", "du.tex"]);
        repo.git(&[], &["commit", "-qam", "ours"]);
        repo.git(&[], &["merge", "theirs"]);
        let status = parse_status(repo.git(&[], &status_args()), "");
        let sides = |path: &str| {
            let row = status.unstaged.iter().find(|change| change.path == path).unwrap();
            assert_eq!(row.kind, GitChangeKind::Conflicted, "{path}");
            let (mut ours, mut working) = (Vec::new(), Vec::new());
            for row in parse_file_diff(&repo.git(&[], &working_file_diff_args(row))) {
                if let GitDiffRow::Pair { left, right } = row {
                    ours.extend(left.map(|line| (line.number, line.text)));
                    working.extend(right.map(|line| (line.number, line.text)));
                }
            }
            (ours, working)
        };
        let numbered = |text: &str| text.lines().zip(1..).map(|(line, n)| (n, line.to_string())).collect::<Vec<_>>();
        let working = std::fs::read_to_string(repo.0.join("m.tex")).unwrap();
        assert!(working.contains("B-theirs"), "{working}");
        assert_eq!(sides("m.tex"), (numbered("a\nB-ours\nc\n"), numbered(&working)));
        // Our side deleted the file, so all of the working file (theirs) is new.
        assert_eq!(sides("du.tex"), (vec![], numbered("y2\n")));
        // Their side deleted it and the working file is still ours.
        assert_eq!(sides("ud.tex"), (vec![], vec![]));
    }

    #[test]
    fn only_head_itself_marks_the_current_commit() {
        let record = |hash: &str, refs: &str| format!("{hash}\x1fme\x1f1\x1f{refs}\x1fsubject\x1e");
        let raw = [record("a1", "HEAD -> main, origin/main"), record("b2", "HEADER-rewrite, tag: HEAD-1"), record("c3", "HEAD")].concat();
        let commits: Vec<_> = parse_log(&raw).into_iter().map(|c| (c.hash, c.is_head, c.refs)).collect();
        assert_eq!(
            commits,
            [
                ("a1".to_string(), true, vec!["main".to_string(), "origin/main".to_string()]),
                ("b2".to_string(), false, vec!["HEADER-rewrite".to_string(), "tag: HEAD-1".to_string()]),
                ("c3".to_string(), true, vec![]),
            ]
        );
    }

    /// The source name after a worktree rename (` R new\0old\0`) is not a
    /// record of its own, whatever its third character is.
    #[test]
    fn a_worktree_rename_source_is_never_read_as_a_record() {
        let raw = " R intro.tex\0my chapter.tex\0 C copy.tex\0ab cd/e.tex\0?? cd\0";
        assert_eq!(snapshot_files(raw), ["intro.tex", "copy.tex", "cd"]);
        let untracked = GitChange { path: "cd".into(), original_path: None, kind: GitChangeKind::Untracked, staged: false };
        let shown = parse_status(raw, "");
        assert!(shown.unstaged.contains(&untracked));
        assert_eq!(row_guard(&untracked, &shown).refusal(raw), None);
    }

    #[test]
    fn commit_diff_stops_header_parsing_at_hunk_boundary() {
        let patch = concat!(
            "diff --git a/main.tex b/main.tex\n",
            "index 1111111..2222222 100644\n",
            "--- a/main.tex\n",
            "+++ b/main.tex\n",
            "@@ -1,1 +1,3 @@\n",
            " line1\n",
            "+++ b/hijacked.tex\n",
            "--- a/also-hijacked.tex\n",
        );
        let sections = parse_commit_diff_sections(patch);
        assert_eq!(sections.len(), 1);
        assert_eq!(sections[0].file.path, "main.tex");
        assert_eq!(sections[0].file.kind, GitChangeKind::Modified);
        assert!(!sections[0].binary);
    }

    #[test]
    fn raw_byte_snapshot_and_row_guard_preserve_non_utf8_siblings() {
        let raw = b"?? dump/a\xff.tex\0?? dump/a\xef\xbf\xbd.tex\0 D dump/gone.tex\0?? dump/nested/\0";
        let files = snapshot_files_bytes(raw);
        assert_eq!(
            files,
            vec![
                b"dump/a\xff.tex".to_vec(),
                b"dump/a\xef\xbf\xbd.tex".to_vec(),
            ]
        );
        // RowGuard::refusal must accept raw bytes so a non-UTF-8 file cannot
        // impersonate a U+FFFD sibling, and entry_inside catches non-UTF-8 children.
        let shown = parse_status(b"## main\0?? a\xef\xbf\xbd.tex\0", "/r");
        let row = &shown.unstaged[0];
        let guard = row_guard(row, &shown);
        assert_eq!(guard.refusal(&b"?? a\xef\xbf\xbd.tex\0"[..]), None);
        assert!(guard.refusal(&b"?? a\xff.tex\0"[..]).is_some());

        let file_shown = parse_status(b"## main\0 M doc\0", "/r");
        let file_guard = row_guard(&file_shown.unstaged[0], &file_shown);
        let inside = file_guard.refusal(&b"?? doc/child\xff.tex\0"[..]);
        assert!(inside.as_deref().is_some_and(|m| m.contains("is in its place")), "{inside:?}");
    }

    #[test]
    fn commit_guard_state_detects_merge_cherry_pick_revert_detached_head_and_content_edits() {
        let repo = TempRepo::new("commit-guard-state");
        repo.write("main.tex", "base\n");
        repo.git(&[], &["add", "main.tex"]);
        repo.git(&[], &["commit", "-qm", "base"]);
        repo.git(&[], &["checkout", "-qb", "feature"]);
        repo.write("main.tex", "feature\n");
        repo.git(&[], &["commit", "-qam", "feature"]);
        repo.git(&[], &["checkout", "-q", "main"]);
        repo.git(&[], &["commit", "--allow-empty", "-qm", "main-tip"]);

        // Stage identical-looking `M  main.tex` without MERGE_HEAD.
        repo.write("main.tex", "feature\n");
        repo.git(&[], &["add", "main.tex"]);
        let status_before = parse_status(repo.git(&[], &status_args()), "");
        let (head_before, mut state_before) = parse_commit_state(&repo.git(&[], &commit_state_args()));
        let mut status_before = status_before;
        status_before.head_oid = head_before;
        let idx_cmds = commit_index_stage_args(&status_before).unwrap();
        let idx_before: Vec<u8> = idx_cmds
            .iter()
            .flat_map(|cmd| normalize_index_stage_output(repo.git(&[], cmd).as_bytes()))
            .collect();
        state_before.content_fingerprint = Some(String::from_utf8_lossy(&idx_before).into_owned());
        assert!(state_before.merge_head.is_none());
        assert!(!state_before.detached_head);
        assert_eq!(state_before.symbolic_head.as_deref(), Some("refs/heads/main"));

        // Re-staging different bytes with identical `M  main.tex` flips fingerprint.
        repo.write("main.tex", "feature-edited\n");
        repo.git(&[], &["add", "main.tex"]);
        let mut status_restaged = parse_status(repo.git(&[], &status_args()), "");
        let (head_restaged, mut state_restaged) = parse_commit_state(&repo.git(&[], &commit_state_args()));
        status_restaged.head_oid = head_restaged;
        let idx_restaged: Vec<u8> = commit_index_stage_args(&status_restaged)
            .unwrap()
            .iter()
            .flat_map(|cmd| normalize_index_stage_output(repo.git(&[], cmd).as_bytes()))
            .collect();
        state_restaged.content_fingerprint = Some(String::from_utf8_lossy(&idx_restaged).into_owned());
        assert!(!commit_scope_changed(&status_before, &status_restaged));
        assert!(commit_scope_changed_with_state(&status_before, &state_before, &status_restaged, &state_restaged));

        // Start a `--no-commit --no-ff` merge producing identical `HEAD`, branch, and `M  main.tex`.
        repo.git(&[], &["restore", "--staged", "main.tex"]);
        repo.git(&[], &["checkout", "--", "main.tex"]);
        repo.git(&[], &["merge", "--no-commit", "--no-ff", "feature"]);
        let mut status_merge = parse_status(repo.git(&[], &status_args()), "");
        let (head_merge, mut state_merge) = parse_commit_state(&repo.git(&[], &commit_state_args()));
        status_merge.head_oid = head_merge;
        let idx_merge: Vec<u8> = commit_index_stage_args(&status_merge)
            .unwrap()
            .iter()
            .flat_map(|cmd| normalize_index_stage_output(repo.git(&[], cmd).as_bytes()))
            .collect();
        state_merge.content_fingerprint = Some(String::from_utf8_lossy(&idx_merge).into_owned());
        assert!(state_merge.merge_head.is_some());
        assert!(!commit_scope_changed(&status_before, &status_merge));
        assert!(commit_scope_changed_with_state(&status_before, &state_before, &status_merge, &state_merge));

        // Detached HEAD vs literal branch named `HEAD` distinguish cleanly.
        assert!(is_detached_head_status("## HEAD (no branch)\0"));
        assert!(!is_detached_head_status("## HEAD\0"));
        assert!(!is_detached_head_status("## HEAD...origin/HEAD [ahead 1]\0"));
        assert!(!is_detached_head_status("## No commits yet on HEAD\0"));
        let literal_head = CommitGuardState {
            detached_head: false,
            symbolic_head: Some("refs/heads/HEAD".into()),
            ..CommitGuardState::default()
        };
        let detached_head = CommitGuardState {
            detached_head: true,
            symbolic_head: None,
            ..CommitGuardState::default()
        };
        let mut s_head = parse_status("## HEAD\0M  main.tex\0", "/r");
        s_head.head_oid = Some("abc".into());
        assert!(commit_scope_changed_with_state(&s_head, &literal_head, &s_head, &detached_head));

        // Unstaged commit (-am) worktree file list excludes untracked, deleted, and .pitex-live.
        let unstaged = parse_status(" M main.tex\0 M .pitex-live/main/main.pdf\0 D old.tex\0?? new.tex\0", "/r");
        assert_eq!(commit_worktree_files(&unstaged), ["main.tex"]);
        assert!(commit_index_stage_args(&unstaged).is_none());
    }

    #[test]
    fn latexdiff_direct_helpers_avoid_latexdiff_vc() {
        assert_eq!(
            latexdiff_archive_args("/tmp/my dir/old.tar", "abc123"),
            ["archive", "--format=tar", "-o", "/tmp/my dir/old.tar", "abc123", "--"]
        );
        assert_eq!(
            latexdiff_direct_args("/tmp/my dir/old/my paper.tex", "my paper.tex"),
            ["--flatten", "--", "/tmp/my dir/old/my paper.tex", "my paper.tex"]
        );
    }

    #[test]
    fn r15l24_discard_deletes_file_covers_added_and_staged_copied() {
        let mk = |kind, staged| GitChange {
            path: "a.tex".into(),
            original_path: (kind == GitChangeKind::Copied || kind == GitChangeKind::Renamed)
                .then(|| "orig.tex".into()),
            kind,
            staged,
        };
        assert!(discard_deletes_file(&mk(GitChangeKind::Untracked, false)));
        assert!(discard_deletes_file(&mk(GitChangeKind::Added, false)));
        assert!(discard_deletes_file(&mk(GitChangeKind::Added, true)));
        assert!(discard_deletes_file(&mk(GitChangeKind::Copied, true)));
        assert!(!discard_deletes_file(&mk(GitChangeKind::Copied, false)));
        assert!(discard_deletes_file(&mk(GitChangeKind::Renamed, false)));
        assert!(!discard_deletes_file(&mk(GitChangeKind::Renamed, true)));
        assert!(!discard_deletes_file(&mk(GitChangeKind::Modified, true)));
        assert!(!discard_deletes_file(&mk(GitChangeKind::Deleted, true)));
    }

    #[test]
    fn r15l22_commit_state_handles_octopus_merge_and_orphan_beside_head_branch() {
        let repo = TempRepo::new("r15l22");
        repo.write("a.tex", "base\n");
        repo.git(&[], &["add", "a.tex"]);
        repo.git(&[], &["commit", "-qm", "base"]);
        let base_oid = repo.git(&[], &["rev-parse", "HEAD"]).trim().to_string();

        // Create two divergent branches for octopus MERGE_HEAD.
        repo.git(&[], &["checkout", "-qb", "b1"]);
        repo.write("b1.tex", "1\n");
        repo.git(&[], &["add", "b1.tex"]);
        repo.git(&[], &["commit", "-qm", "b1"]);
        let b1_oid = repo.git(&[], &["rev-parse", "HEAD"]).trim().to_string();

        repo.git(&[], &["checkout", "-q", "main"]);
        repo.git(&[], &["checkout", "-qb", "b2"]);
        repo.write("b2.tex", "2\n");
        repo.git(&[], &["add", "b2.tex"]);
        repo.git(&[], &["commit", "-qm", "b2"]);
        let b2_oid = repo.git(&[], &["rev-parse", "HEAD"]).trim().to_string();

        repo.git(&[], &["checkout", "-q", "main"]);
        let git_dir = repo.0.join(".git");
        std::fs::write(git_dir.join("MERGE_HEAD"), format!("{b1_oid}\n")).unwrap();
        let (_, single) = parse_commit_state(&repo.git(&[], &commit_state_args()));
        assert_eq!(single.merge_head.as_deref(), Some(b1_oid.as_str()));

        std::fs::write(git_dir.join("MERGE_HEAD"), format!("{b1_oid}\n{b2_oid}\n")).unwrap();
        let (_, octopus) = parse_commit_state(&repo.git(&[], &commit_state_args()));
        assert_eq!(
            octopus.merge_head.as_deref(),
            Some(format!("{b1_oid},{b2_oid}").as_str())
        );
        assert_ne!(single.merge_head, octopus.merge_head);
        let _ = std::fs::remove_file(git_dir.join("MERGE_HEAD"));

        // Orphan branch alongside literal `refs/heads/HEAD` must NOT resolve HEAD to `refs/heads/HEAD`.
        repo.git(&[], &["update-ref", "refs/heads/HEAD", &base_oid]);
        repo.git(&[], &["checkout", "--orphan", "orphan"]);
        let (orphan_head, orphan_state) = parse_commit_state(&repo.git(&[], &commit_state_args()));
        assert_eq!(orphan_head, None);
        assert_eq!(orphan_state.symbolic_head.as_deref(), Some("refs/heads/orphan"));
        assert!(!orphan_state.detached_head);
    }

    /// A merge resolved to our side has no changed row left, but still needs
    /// its commit. Unrelated edits stay out of it.
    #[test]
    fn a_merge_resolved_to_our_side_is_committed_from_the_index() {
        let repo = TempRepo::new("merge-ours");
        repo.write("main.tex", "base\n");
        repo.write("notes.tex", "notes\n");
        repo.git(&[], &["add", "."]);
        repo.git(&[], &["commit", "-qm", "base"]);
        repo.git(&[], &["switch", "-qc", "theirs"]);
        repo.write("main.tex", "theirs\n");
        repo.git(&[], &["commit", "-qam", "theirs"]);
        repo.git(&[], &["switch", "-q", "main"]);
        repo.write("main.tex", "ours\n");
        repo.git(&[], &["commit", "-qam", "ours"]);
        repo.git(&[], &["merge", "theirs"]);
        let merging = || GitStatus { merging: true, ..parse_status(repo.git(&[], &status_args()), "") };
        assert_eq!(commit_steps(&merging(), "merge"), None, "main.tex is still in conflict");
        repo.git(&[], &checkout_ours_args("main.tex"));
        repo.git(&[], &stage_tracked_args("main.tex"));
        let shown = merging();
        assert!(shown.staged.is_empty() && shown.unstaged.is_empty() && shown.has_committable_changes());
        // The same rows without a merge have nothing to commit.
        assert_eq!(commit_steps(&GitStatus { merging: false, ..shown.clone() }, "merge"), None);
        repo.write("notes.tex", "unrelated edit\n");
        let edited = merging();
        assert!(!commit_scope_changed(&shown, &edited), "an unstaged edit does not go in");
        assert!(commit_worktree_files(&edited).is_empty());
        let steps = commit_steps(&edited, "merge").unwrap();
        assert_eq!(steps[1], commit_args("merge", false));
        assert_eq!(commit_steps(&GitStatus { merging: false, ..edited }, "x").unwrap()[1], commit_args("x", true));
        for step in &steps {
            repo.git(&[], step);
        }
        assert_eq!(repo.git(&[], &["log", "-1", "--format=%P"]).split_whitespace().count(), 2);
        assert_eq!(repo.git(&[], &["show", "HEAD:notes.tex"]), "notes\n");
        assert_eq!(repo.git(&[], &["status", "--porcelain"]), " M notes.tex\n");
    }

    #[test]
    fn a_merge_keeps_the_hidden_and_conflict_checks() {
        let merging = |raw: &[u8]| GitStatus { merging: true, ..parse_status(raw, "/r") };
        // A hidden unstaged edit stays out of the index-only commit; a hidden
        // staged or conflicted entry does not.
        assert!(commit_steps(&merging(b" M b\xFF.tex\0"), "m").is_some());
        assert_eq!(commit_steps(&merging(b"M  b\xFF.tex\0"), "m"), None);
        assert_eq!(commit_steps(&merging(b"UU b\xFF.tex\0"), "m"), None);
        assert_eq!(commit_steps(&merging(b"UU a.tex\0 M b.tex\0"), "m"), None);
        assert_eq!(commit_steps(&merging(b""), "  "), None);
        assert!(commit_scope_changed(&merging(b""), &merging(b"M  a.tex\0")), "staged since");
        assert!(commit_scope_changed(&merging(b""), &merging(b"UU a.tex\0")), "in conflict since");
    }

    #[test]
    fn a_renamed_file_in_a_commit_shows_only_its_change() {
        let repo = TempRepo::new("rename-diff");
        repo.write("old[1].tex", "l1\nl2\nl3\nl4\nl5\n");
        repo.write("source.tex", "s1\ns2\ns3\ns4\ns5\n");
        repo.git(&[], &["add", "."]);
        repo.git(&[], &["commit", "-qm", "add"]);
        repo.git(&[], &["mv", "old[1].tex", "new.tex"]);
        repo.write("new.tex", "l1\nl2\nl3\nl4\nl5\nl6\n");
        repo.write("copy.tex", "s1\ns2\ns3\ns4\ns5\n");
        repo.write("source.tex", "S1\ns2\ns3\ns4\ns5\n");
        repo.git(&[], &["add", "."]);
        repo.git(&[], &["commit", "-qm", "rename and copy"]);
        let copies = ["diff.renames=copies"];
        let files = parse_commit_files(&repo.git(&copies, &commit_files_args("HEAD")));
        let of = |path: &str| files.iter().find(|file| file.path == path).unwrap();
        assert_eq!((of("new.tex").kind, of("new.tex").original_path.as_deref()), (GitChangeKind::Renamed, Some("old[1].tex")));
        let sections = parse_commit_diff_sections(&repo.git(&copies, &commit_file_diff_args("HEAD", of("new.tex"))));
        assert_eq!(sections.len(), 1);
        assert_eq!(&sections[0].file, of("new.tex"));
        assert_eq!((sections[0].additions(), sections[0].deletions()), (1, 0));
        // The source of a copy has a change of its own, which is not the copy's.
        assert_eq!((of("copy.tex").kind, of("copy.tex").original_path.as_deref()), (GitChangeKind::Copied, None));
        assert_eq!(commit_file_diff_args("HEAD", of("copy.tex")), file_diff_args("HEAD", "copy.tex"));
    }

    #[test]
    fn accept_removes_a_file_only_when_the_listing_shows_that_side_deleted_it() {
        let entry = |stage: u32, path: &str| format!("100644 {} {stage}\t{path}\0", "a".repeat(40));
        let remove = Some(vec![vec!["rm".to_string(), "--".into(), ":(literal)s.tex".into()]]);
        let stage = stage_tracked_args("s.tex").to_vec();
        let ours = Some(vec![checkout_ours_args("s.tex").to_vec(), stage.clone()]);
        let theirs = Some(vec![checkout_theirs_args("s.tex").to_vec(), stage]);
        let steps = |ours, raw: &str| resolve_conflict_steps("s.tex", ours, raw.as_bytes());
        let they_deleted = entry(1, "s.tex") + &entry(2, "s.tex");
        assert_eq!((steps(true, &they_deleted), steps(false, &they_deleted)), (ours.clone(), remove.clone()));
        let we_deleted = entry(1, "s.tex") + &entry(3, "s.tex");
        assert_eq!((steps(true, &we_deleted), steps(false, &we_deleted)), (remove.clone(), theirs));
        assert_eq!(steps(true, &entry(1, "s.tex")), remove, "both sides deleted it");
        // No evidence of a conflict on this very path.
        for raw in ["", "garbage\0", &entry(0, "s.tex"), &entry(3, "s.tex/inner"), &entry(3, "other.tex")] {
            assert_eq!((steps(true, raw), steps(false, raw)), (None, None), "{raw:?}");
        }
    }

    #[test]
    fn accept_records_the_commit_of_a_submodule_and_checks_out_a_file() {
        let path = "lib, \"참고\" [a]";
        let entry = |mode: &str, id: &str, stage: u32| format!("{mode} {} {stage}\t{path}\0", id.repeat(40));
        let steps = |ours, raw: &str| resolve_conflict_steps(path, ours, raw.as_bytes());
        let record = |id: &str| Some(vec![vec!["update-index".to_string(), "--cacheinfo".into(), format!("160000,{},{path}", id.repeat(40))]]);
        let both = entry("160000", "a", 1) + &entry("160000", "b", 2) + &entry("160000", "c", 3);
        assert_eq!((steps(true, &both), steps(false, &both)), (record("b"), record("c")));
        let remove = Some(vec![vec!["rm".to_string(), "--cached".into(), "--".into(), literal_pathspec(path)]]);
        let they_deleted = entry("160000", "a", 1) + &entry("160000", "b", 2);
        assert_eq!((steps(true, &they_deleted), steps(false, &they_deleted)), (record("b"), remove.clone()));
        let we_deleted = entry("160000", "a", 1) + &entry("160000", "c", 3);
        assert_eq!((steps(true, &we_deleted), steps(false, &we_deleted)), (remove, record("c")));
        let file_here = entry("100644", "b", 2) + &entry("160000", "c", 3);
        assert_eq!(steps(true, &file_here), Some(vec![checkout_ours_args(path).to_vec(), stage_tracked_args(path).to_vec()]));
        assert_eq!(steps(false, &file_here), record("c"));
        assert!(lists_submodule(file_here.as_bytes(), path) && !lists_submodule(file_here.as_bytes(), "lib"));
    }

    #[test]
    fn stage_updates_a_tracked_file_in_an_ignored_folder() {
        let row = |path: &str, kind| GitChange { path: path.into(), original_path: None, kind, staged: false };
        assert_eq!(stage_change_args(&row("a.tex", GitChangeKind::Untracked)), stage_args("a.tex"));
        assert_eq!(stage_change_args(&row("a.tex", GitChangeKind::Deleted)), ["add", "-u", "--", ":(literal)a.tex"]);
        let repo = TempRepo::new("ignored-folder");
        std::fs::create_dir(repo.0.join("build")).unwrap();
        repo.write("build/kept.tex", "x\n");
        repo.write("gone.tex", "x\n");
        repo.write(".gitignore", "build/\n");
        repo.git(&[], &["add", "-f", "build/kept.tex", "gone.tex", ".gitignore"]);
        repo.git(&[], &["commit", "-qm", "base"]);
        repo.write("build/kept.tex", "y\n");
        repo.write("build/other.tex", "ignored\n");
        repo.write("later.tex", "new\n");
        repo.git(&[], &["add", "-N", "later.tex"]);
        std::fs::remove_file(repo.0.join("gone.tex")).unwrap();
        for change in parse_status(repo.git(&[], &status_args()), "").unstaged {
            let done = std::process::Command::new("git").args(stage_change_args(&change)).current_dir(&repo.0).output().unwrap();
            assert!(done.status.success(), "{change:?}: {}", String::from_utf8_lossy(&done.stderr));
        }
        assert_eq!(repo.git(&[], &["status", "--porcelain"]), "M  build/kept.tex\nD  gone.tex\nA  later.tex\n");
    }

    #[test]
    fn suppressed_blank_context_lines_keep_the_line_numbers() {
        let repo = TempRepo::new("blank-empty");
        repo.write("main.tex", "a\n\n\nb\r\nc");
        repo.write("second.tex", "x\n\ny\n\n");
        repo.git(&[], &["config", "core.autocrlf", "false"]);
        repo.git(&[], &["add", "."]);
        repo.git(&[], &["commit", "-qm", "base"]);
        repo.write("main.tex", "a\n\n\nb\r\nC");
        repo.write("second.tex", "X\n\ny\n\n");
        let raw = repo.git(&["diff.suppressBlankEmpty=true"], &diff_args(false));
        assert!(raw.contains("\n\n"), "git leaves the space out here: {raw:?}");
        let plain = parse_commit_diff_sections(&repo.git(&[], &diff_args(false)));
        assert_eq!(parse_commit_diff_sections(&raw), plain);
        assert_eq!(parse_file_diff(&raw), parse_file_diff(&repo.git(&[], &diff_args(false))));
        let left: Vec<_> = plain[0].rows.iter().filter_map(|row| match row {
            GitDiffRow::Pair { left: Some(line), .. } => Some((line.number, line.text.as_str())),
            _ => None,
        }).collect();
        assert_eq!(left, [(2, ""), (3, ""), (4, "b\r"), (5, "c")]);
        // An empty line after the last line of a hunk is no part of it.
        let tool = "@@ -1 +1 @@\n-a\n+b\n";
        assert_eq!(parse_file_diff(&format!("{tool}\n\n")), parse_file_diff(tool));
    }

    #[test]
    fn r19l26_nested_nine_char_conflict_markers_do_not_corrupt_accept() {
        let nested = concat!(
            "one\n",
            "<<<<<<< HEAD\n",
            "M-main\n",
            "||||||| merged common ancestors\n",
            "<<<<<<<<< Temporary merge branch 1\n",
            "A1\n",
            "||||||||| merged common ancestors\n",
            "base\n",
            "=========\n",
            "B1\n",
            ">>>>>>>>> Temporary merge branch 2\n",
            "=======\n",
            "M-other\n",
            ">>>>>>> other\n",
            "three\n",
        );
        let blocks = find_conflict_blocks(nested);
        assert_eq!(blocks.len(), 1);
        assert_eq!(
            resolve_conflict_at_line(nested, 1, GitConflictChoice::Current).as_deref(),
            Some("one\nM-main\nthree\n")
        );
        assert_eq!(
            resolve_conflict_at_line(nested, 1, GitConflictChoice::Incoming).as_deref(),
            Some("one\nM-other\nthree\n")
        );
    }

    #[test]
    fn r19l39_read_tree_and_checkout_index_keep_export_ignore_files() {
        let repo = TempRepo::new("export-ignore");
        repo.git(&[], &["config", "core.autocrlf", "false"]);
        std::fs::create_dir_all(repo.0.join("sections")).unwrap();
        repo.write(".gitattributes", "sections/appendix.tex export-ignore\n");
        repo.write("main.tex", "\\input{sections/appendix}\n");
        repo.write("sections/appendix.tex", "Kept.\n");
        repo.git(&[], &["add", "-A"]);
        repo.git(&[], &["commit", "-qm", "init"]);

        let idx = repo.0.join(".tmp-index");
        let out = repo.0.join(".tmp-out");
        std::fs::create_dir_all(&out).unwrap();
        let prefix = format!("{}/", out.display());
        let read_status = std::process::Command::new("git")
            .args(latexdiff_read_tree_args("HEAD"))
            .current_dir(&repo.0)
            .env("GIT_INDEX_FILE", &idx)
            .status()
            .unwrap();
        assert!(read_status.success());
        let checkout_status = std::process::Command::new("git")
            .args(latexdiff_checkout_index_args(&prefix, None))
            .current_dir(&repo.0)
            .env("GIT_INDEX_FILE", &idx)
            .status()
            .unwrap();
        assert!(checkout_status.success());
        assert_eq!(
            std::fs::read_to_string(out.join("sections/appendix.tex")).unwrap(),
            "Kept.\n"
        );
    }

    #[test]
    fn r22d07_row_guard_refusal_catches_parent_entries() {
        let shown = parse_status(b"## main\0MD notes/a.tex\0", "/r");
        let row = &shown.staged[0];
        let guard = row_guard(row, &shown);

        // Untracked, ignored, or staged regular file/symlink at a parent blocks.
        for raw in [
            &b"MD notes/a.tex\0?? notes\0"[..],
            &b"MD notes/a.tex\0!! notes\0"[..],
            &b"MD notes/a.tex\0A  notes\0"[..],
        ] {
            let err = guard.refusal(raw).expect("expected refusal");
            assert!(
                err.contains("'notes/a.tex'") && err.contains("'notes' is in its place"),
                "{err}"
            );
        }
        // A trailing-slash directory entry or a deleted parent does not block.
        assert_eq!(guard.refusal(b"MD notes/a.tex\0?? notes/\0"), None);
        assert_eq!(guard.refusal(b"MD notes/a.tex\0!! notes/\0"), None);
        assert_eq!(guard.refusal(b"MD notes/a.tex\0D  notes\0"), None);
        assert_eq!(guard.refusal(b"MD notes/a.tex\0 D notes\0"), None);

        // Sibling prefix (`notes` vs `notes_extra/a.tex`) must not false-match.
        let sibling_shown = parse_status(b"## main\0M  notes_extra/a.tex\0", "/r");
        let sibling_guard = row_guard(&sibling_shown.staged[0], &sibling_shown);
        assert_eq!(sibling_guard.refusal(b"M  notes_extra/a.tex\0?? notes\0"), None);

        // Nested parents (`a` and `a/b` for `a/b/c.tex`).
        let deep_shown = parse_status(b"## main\0MD a/b/c.tex\0", "/r");
        let deep_guard = row_guard(&deep_shown.staged[0], &deep_shown);
        assert!(deep_guard.refusal(b"MD a/b/c.tex\0?? a\0").unwrap().contains("'a' is in its place"));
        assert!(deep_guard.refusal(b"MD a/b/c.tex\0?? a/b\0").unwrap().contains("'a/b' is in its place"));

        // Staged rename checks both original_path and path parents.
        let ren_shown = parse_status(b"## main\0R  other/b.tex\0notes/a.tex\0", "/r");
        let ren_guard = row_guard(&ren_shown.staged[0], &ren_shown);
        assert!(
            ren_guard
                .refusal(b"R  other/b.tex\0notes/a.tex\0?? notes\0")
                .unwrap()
                .contains("'notes/a.tex': 'notes' is in its place")
        );
        assert!(
            ren_guard
                .refusal(b"R  other/b.tex\0notes/a.tex\0?? other\0")
                .unwrap()
                .contains("'other/b.tex': 'other' is in its place")
        );

        // Untracked folder row: parent `a` blocks `a/dir/`, top-level `dir/` has no parent args.
        let folder_shown = parse_status(b"## main\0?? a/dir/\0?? dir/\0", "/r");
        let nested_folder = row_guard(&folder_shown.unstaged[0], &folder_shown);
        assert!(nested_folder.refusal(b"?? a/dir/\0?? a\0").unwrap().contains("'a' is in its place"));
        assert_eq!(nested_folder.refusal(b"?? a/dir/\0?? a/\0"), None);
        let top_folder = row_guard(&folder_shown.unstaged[1], &folder_shown);
        assert!(top_folder.parent_blocking_args().is_none());

        // Top-level files and index-only unstage guards skip worktree parent checks.
        let top_shown = parse_status(b"## main\0M  main.tex\0", "/r");
        assert!(row_guard(&top_shown.staged[0], &top_shown).parent_blocking_args().is_none());
        let unstage = unstage_guard(row);
        assert!(unstage.parent_blocking_args().is_none());
        assert_eq!(unstage.refusal(b"MD notes/a.tex\0?? notes\0"), None);
        assert_eq!(unstage.refusal(b"MD notes/a.tex\0!! notes\0"), None);
        assert!(unstage.refusal(b"MD notes/a.tex\0A  notes\0").unwrap().contains("'notes' is in its place"));
    }

    #[test]
    fn r22d07_parent_blocking_args_checks_real_worktree() {
        let repo = TempRepo::new("r22d07-parents");
        std::fs::create_dir_all(repo.0.join("notes")).unwrap();
        std::fs::create_dir_all(repo.0.join("a/b")).unwrap();
        std::fs::create_dir_all(repo.0.join("other")).unwrap();
        std::fs::create_dir_all(repo.0.join("-dash dir")).unwrap();
        repo.write("notes/a.tex", "one\n");
        repo.write("a/b/c.tex", "one\n");
        repo.write("other/b.tex", "one\n");
        repo.write("-dash dir/x.tex", "one\n");
        repo.git(&[], &["add", "-A"]);
        repo.git(&[], &["commit", "-qm", "base"]);

        let probe = |guard: &RowGuard| -> Option<String> {
            let args = guard.parent_blocking_args()?;
            let output = std::process::Command::new("git")
                .args(&args)
                .current_dir(&repo.0)
                .output()
                .unwrap();
            assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
            guard.parent_blocking_refusal(&output.stdout)
        };

        // 1. Real parent dir with other untracked/modified/ignored files: allowed.
        repo.write("notes/a.tex", "two\n");
        repo.git(&[], &["add", "notes/a.tex"]);
        repo.write("notes/other.tex", "untracked\n");
        repo.write(".gitignore", "notes/*.ign\n");
        repo.write("notes/foo.ign", "ignored\n");
        let shown = parse_status(repo.git(&[], &status_args()), "");
        let notes_row = shown.staged.iter().find(|c| c.path == "notes/a.tex").unwrap().clone();
        let notes_guard = row_guard(&notes_row, &shown);
        assert_eq!(probe(&notes_guard), None);

        // 2. Missing parent dir: allowed so Discard can recreate it.
        std::fs::remove_dir_all(repo.0.join("notes")).unwrap();
        assert_eq!(probe(&notes_guard), None);

        // 3. Untracked regular file at parent: refused.
        repo.write("notes", "MY FILE\n");
        assert!(probe(&notes_guard).unwrap().contains("'notes' is in its place"));

        // 4. Ignored regular file at parent: refused.
        repo.write(".gitignore", "notes\n");
        assert!(probe(&notes_guard).unwrap().contains("'notes' is in its place"));
        repo.write(".gitignore", "");

        // 5. Tracked/staged regular file at parent (with staged deletion of notes/a.tex): refused.
        repo.git(&[], &["rm", "-q", "--cached", "notes/a.tex"]);
        repo.git(&[], &["add", "notes"]);
        let del_shown = parse_status(repo.git(&[], &status_args()), "");
        let del_row = del_shown.staged.iter().find(|c| c.path == "notes/a.tex").unwrap().clone();
        assert!(probe(&row_guard(&del_row, &del_shown)).unwrap().contains("'notes' is in its place"));
        std::fs::remove_file(repo.0.join("notes")).unwrap();

        // 6. Symlinks at parent: symlink to file, broken symlink, and symlink to dir!
        #[cfg(unix)]
        {
            repo.write("target.tex", "t\n");
            std::os::unix::fs::symlink("target.tex", repo.0.join("notes")).unwrap();
            assert!(probe(&notes_guard).unwrap().contains("'notes' is in its place"));

            std::fs::remove_file(repo.0.join("notes")).unwrap();
            std::os::unix::fs::symlink("missing-target", repo.0.join("notes")).unwrap();
            assert!(probe(&notes_guard).unwrap().contains("'notes' is in its place"));

            std::fs::remove_file(repo.0.join("notes")).unwrap();
            std::fs::create_dir_all(repo.0.join("realdir")).unwrap();
            repo.write("realdir/a.tex", "secret\n");
            std::os::unix::fs::symlink("realdir", repo.0.join("notes")).unwrap();
            assert!(probe(&notes_guard).unwrap().contains("'notes' is in its place"));
            std::fs::remove_file(repo.0.join("notes")).unwrap();
        }

        // 7. Nested parents `a` and `a/b` for `a/b/c.tex`.
        repo.write("a/b/c.tex", "two\n");
        repo.git(&[], &["add", "a/b/c.tex"]);
        let deep_shown = parse_status(repo.git(&[], &status_args()), "");
        let deep_row = deep_shown.staged.iter().find(|c| c.path == "a/b/c.tex").unwrap().clone();
        let deep_guard = row_guard(&deep_row, &deep_shown);
        assert_eq!(probe(&deep_guard), None);
        std::fs::remove_dir_all(repo.0.join("a/b")).unwrap();
        repo.write("a/b", "file b\n");
        assert!(probe(&deep_guard).unwrap().contains("'a/b' is in its place"));
        std::fs::remove_dir_all(repo.0.join("a")).unwrap();
        repo.write("a", "file a\n");
        assert!(probe(&deep_guard).unwrap().contains("'a' is in its place"));

        // 8. Leading-dash and space parent name.
        repo.write("-dash dir/x.tex", "two\n");
        repo.git(&[], &["add", "--", "-dash dir/x.tex"]);
        let dash_shown = parse_status(repo.git(&[], &status_args()), "");
        let dash_row = dash_shown.staged.iter().find(|c| c.path == "-dash dir/x.tex").unwrap().clone();
        let dash_guard = row_guard(&dash_row, &dash_shown);
        assert_eq!(probe(&dash_guard), None);
        std::fs::remove_dir_all(repo.0.join("-dash dir")).unwrap();
        repo.write("-dash dir", "dash file\n");
        assert!(probe(&dash_guard).unwrap().contains("'-dash dir' is in its place"));

        // 9. Staged rename checks both original_path and path parents.
        let rename_change = GitChange {
            path: "other/b.tex".into(),
            original_path: Some("notes/a.tex".into()),
            kind: GitChangeKind::Renamed,
            staged: true,
        };
        let rename_guard = row_guard(&rename_change, &shown);
        std::fs::remove_dir_all(repo.0.join("other")).unwrap();
        repo.write("other", "other file\n");
        assert!(probe(&rename_guard).unwrap().contains("'other/b.tex': 'other' is in its place"));
        std::fs::remove_file(repo.0.join("other")).unwrap();
        let _ = std::fs::remove_file(repo.0.join("notes"));
        repo.write("notes", "notes file\n");
        assert!(probe(&rename_guard).unwrap().contains("'notes/a.tex': 'notes' is in its place"));
    }

    /// R22D-02 nested-submodule guardrail: `submodule_work_args` must propagate
    /// `-c status.showUntrackedFiles=all` into nested submodules so a file-to-submodule
    /// type change never deletes an untracked draft hidden by `status.showUntrackedFiles=no`
    /// in an inner submodule, while permitting genuinely clean nested submodules.
    #[test]
    fn r22d02_submodule_work_args_catches_nested_hidden_untracked_file() {
        let leaf = TempRepo::new("r22d02-leaf");
        leaf.write("main.tex", "seed\n");
        leaf.git(&[], &["add", "main.tex"]);
        leaf.git(&[], &["commit", "-qm", "seed"]);

        let middle = TempRepo::new("r22d02-middle");
        middle.write("main.tex", "seed\n");
        middle.git(&[], &["add", "main.tex"]);
        middle.git(&[], &["commit", "-qm", "seed"]);
        let leaf_url = leaf.0.to_str().unwrap().replace('\\', "/");
        middle.git(&[], &["-c", "protocol.file.allow=always", "submodule", "add", "-q", &leaf_url, "inner"]);
        middle.git(&[], &["commit", "-qam", "nested"]);

        let paper = TempRepo::new("r22d02-paper");
        paper.write("main.tex", "seed\n");
        paper.write("lib", "plain\n");
        paper.git(&[], &["add", "main.tex", "lib"]);
        paper.git(&[], &["commit", "-qm", "plain"]);
        paper.git(&[], &["rm", "-q", "lib"]);
        let middle_url = middle.0.to_str().unwrap().replace('\\', "/");
        paper.git(&[], &["-c", "protocol.file.allow=always", "submodule", "add", "-q", &middle_url, "lib"]);
        paper.git(&[], &["-c", "protocol.file.allow=always", "submodule", "update", "--init", "--recursive"]);

        let inner = paper.0.join("lib").join("inner");
        let hide = std::process::Command::new("git")
            .args(["-C", inner.to_str().unwrap(), "config", "status.showUntrackedFiles", "no"])
            .output()
            .unwrap();
        assert!(hide.status.success(), "{}", String::from_utf8_lossy(&hide.stderr));

        let check = |keeps_history: bool| -> bool {
            let args = submodule_work_args("lib", keeps_history);
            std::process::Command::new("git")
                .args(&args)
                .current_dir(&paper.0)
                .output()
                .unwrap()
                .status
                .success()
        };

        // Genuinely clean nested submodule: allowed.
        assert!(check(false), "clean nested submodule must be allowed");
        assert!(check(true), "clean nested submodule (keeps_history) must be allowed");

        // Untracked draft inside nested submodule with showUntrackedFiles=no: must refuse.
        let draft = inner.join("draft.tex");
        std::fs::write(&draft, "MY EDIT\n").unwrap();
        assert!(!check(false), "hidden untracked file in nested submodule must refuse type-change discard");
        assert!(!check(true), "hidden untracked file in nested submodule must refuse keeps_history check");
        assert_eq!(std::fs::read_to_string(&draft).unwrap(), "MY EDIT\n");

        // Tracked edit inside nested submodule with showUntrackedFiles=no: must also refuse.
        std::fs::remove_file(&draft).unwrap();
        std::fs::write(inner.join("main.tex"), "tracked edit\n").unwrap();
        assert!(!check(false), "tracked edit in nested submodule must refuse");
        let restore = std::process::Command::new("git")
            .args(["-C", inner.to_str().unwrap(), "checkout", "--", "main.tex"])
            .output()
            .unwrap();
        assert!(restore.status.success(), "{}", String::from_utf8_lossy(&restore.stderr));
        assert!(check(false), "restored clean nested submodule must be allowed again");
    }

    #[test]
    fn r23d01_nested_ignore_modes_and_clean_three_level_submodule() {
        let deep = TempRepo::new("r23d01-deep");
        deep.write("d.tex", "deep\n");
        deep.git(&[], &["add", "d.tex"]);
        deep.git(&[], &["commit", "-qm", "deep"]);

        let mid = TempRepo::new("r23d01-mid");
        mid.write("m.tex", "mid\n");
        mid.git(&[], &["add", "m.tex"]);
        mid.git(&[], &["commit", "-qm", "mid"]);
        let deep_url = deep.0.to_str().unwrap().replace('\\', "/");
        mid.git(&[], &["-c", "protocol.file.allow=always", "submodule", "add", "-q", &deep_url, "deep"]);
        mid.git(&[], &["config", "-f", ".gitmodules", "submodule.deep.ignore", "all"]);
        mid.git(&[], &["add", ".gitmodules", "deep"]);
        mid.git(&[], &["commit", "-qm", "add deep"]);

        let lib = TempRepo::new("r23d01-lib");
        lib.write("l.tex", "lib\n");
        lib.git(&[], &["add", "l.tex"]);
        lib.git(&[], &["commit", "-qm", "lib"]);
        let mid_url = mid.0.to_str().unwrap().replace('\\', "/");
        lib.git(&[], &["-c", "protocol.file.allow=always", "submodule", "add", "-q", &mid_url, "mid"]);
        lib.git(&[], &["commit", "-qam", "add mid"]);

        let paper = TempRepo::new("r23d01-paper");
        paper.write("main.tex", "main\n");
        paper.git(&[], &["add", "main.tex"]);
        paper.git(&[], &["commit", "-qm", "init"]);
        let lib_url = lib.0.to_str().unwrap().replace('\\', "/");
        paper.git(&[], &["-c", "protocol.file.allow=always", "submodule", "add", "-q", &lib_url, "lib"]);
        paper.git(&[], &["-c", "protocol.file.allow=always", "submodule", "update", "--init", "--recursive"]);

        let check = |keeps_history: bool| -> bool {
            std::process::Command::new("git")
                .args(submodule_work_args("lib", keeps_history))
                .current_dir(&paper.0)
                .output()
                .unwrap()
                .status
                .success()
        };

        // Clean 3-level gitfile submodule must be allowed.
        assert!(check(false), "clean 3-level gitfile submodule must be allowed");
        assert!(check(true), "clean 3-level gitfile submodule (keeps_history) must be allowed");

        let mid_dir = paper.0.join("lib").join("mid");
        let deep_dir = mid_dir.join("deep");
        for ignore_mode in ["all", "dirty", "untracked"] {
            let cfg = std::process::Command::new("git")
                .args(["-C", mid_dir.to_str().unwrap(), "config", "submodule.deep.ignore", ignore_mode])
                .output()
                .unwrap();
            assert!(cfg.status.success(), "{}", String::from_utf8_lossy(&cfg.stderr));

            // Untracked draft inside deep submodule must be refused under every ignore mode.
            let draft = deep_dir.join("UNSAVED_DRAFT.tex");
            std::fs::write(&draft, "precious\n").unwrap();
            assert!(!check(false), "untracked draft must be refused with ignore={ignore_mode}");
            assert!(!check(true), "untracked draft (keeps_history) must be refused with ignore={ignore_mode}");
            std::fs::remove_file(&draft).unwrap();

            // Tracked modification inside deep submodule must be refused under every ignore mode.
            std::fs::write(deep_dir.join("d.tex"), "modified\n").unwrap();
            assert!(!check(false), "tracked edit must be refused with ignore={ignore_mode}");
            assert!(!check(true), "tracked edit (keeps_history) must be refused with ignore={ignore_mode}");
            let restore = std::process::Command::new("git")
                .args(["-C", deep_dir.to_str().unwrap(), "checkout", "--", "d.tex"])
                .output()
                .unwrap();
            assert!(restore.status.success(), "{}", String::from_utf8_lossy(&restore.stderr));

            // Clean again after restoring.
            assert!(check(false), "clean 3-level submodule must be allowed with ignore={ignore_mode}");
        }
    }

    #[test]
    fn r23d01_nested_embedded_git_dir_and_corrupt_gitfile() {
        let nested_src = TempRepo::new("r23d01-emb-nested");
        nested_src.write("n.tex", "base\n");
        nested_src.git(&[], &["add", "n.tex"]);
        nested_src.git(&[], &["commit", "-qm", "init nested"]);

        let sub_src = TempRepo::new("r23d01-emb-sub");
        sub_src.write("s.tex", "sub\n");
        sub_src.git(&[], &["add", "s.tex"]);
        sub_src.git(&[], &["commit", "-qm", "init sub"]);

        let outer = TempRepo::new("r23d01-emb-outer");
        outer.write("lib", "committed file\n");
        outer.git(&[], &["add", "lib"]);
        outer.git(&[], &["commit", "-qm", "commit lib file"]);
        outer.git(&[], &["rm", "-qf", "lib"]);
        let sub_url = sub_src.0.to_str().unwrap().replace('\\', "/");
        outer.git(&[], &["-c", "protocol.file.allow=always", "submodule", "add", "-q", &sub_url, "lib"]);

        let lib_dir = outer.0.join("lib");
        let nested_url = nested_src.0.to_str().unwrap().replace('\\', "/");
        let run_in = |dir: &std::path::Path, args: &[&str]| {
            let out = std::process::Command::new("git")
                .args(["-c", "protocol.file.allow=always", "-c", "user.name=Test", "-c", "user.email=test@example.com"])
                .args(args)
                .current_dir(dir)
                .output()
                .unwrap();
            assert!(out.status.success(), "git {:?} failed: {}", args, String::from_utf8_lossy(&out.stderr));
        };
        run_in(&lib_dir, &["submodule", "add", "-q", &nested_url, "nested"]);
        run_in(&lib_dir, &["commit", "-qm", "add nested"]);

        // Convert lib/nested/.git from a gitfile into an embedded .git directory with a local commit.
        let nested_dir = lib_dir.join("nested");
        let nested_dotgit = nested_dir.join(".git");
        let gitdir_line = std::fs::read_to_string(&nested_dotgit).unwrap();
        let real_gd = nested_dir.join(gitdir_line.trim().strip_prefix("gitdir: ").unwrap()).canonicalize().unwrap();
        std::fs::remove_file(&nested_dotgit).unwrap();
        std::fs::rename(&real_gd, &nested_dotgit).unwrap();
        let _ = std::process::Command::new("git")
            .args(["config", "--file", nested_dotgit.join("config").to_str().unwrap(), "--unset", "core.worktree"])
            .output()
            .unwrap();
        std::fs::write(nested_dir.join("precious.tex"), "local commit\n").unwrap();
        run_in(&nested_dir, &["add", "precious.tex"]);
        run_in(&nested_dir, &["commit", "-qm", "unpushed local commit"]);
        run_in(&lib_dir, &["add", "nested"]);
        run_in(&lib_dir, &["commit", "-qm", "bump nested"]);

        let check = |keeps_history: bool| -> bool {
            std::process::Command::new("git")
                .args(submodule_work_args("lib", keeps_history))
                .current_dir(&outer.0)
                .output()
                .unwrap()
                .status
                .success()
        };

        // Nested embedded .git directory must be refused in both modes (R24D-01).
        assert!(!check(false), "nested embedded .git dir must be refused when keeps_history=false");
        assert!(!check(true), "nested embedded .git dir must be refused even when keeps_history=true");

        // Absorbing the nested submodule's .git back outside lib/ restores clean discardability.
        run_in(&lib_dir, &["submodule", "absorbgitdirs"]);
        assert!(check(false), "clean absorbed nested submodule must be allowed (keeps_history=false)");
        assert!(check(true), "clean absorbed nested submodule must be allowed (keeps_history=true)");

        // Corrupt/broken nested .git gitfile must fail closed.
        let broken = lib_dir.join("broken");
        std::fs::create_dir_all(&broken).unwrap();
        std::fs::write(broken.join(".git"), "gitdir: /nonexistent/pitex-r23d01\n").unwrap();
        assert!(!check(false), "broken nested gitfile must fail closed (keeps_history=false)");
        assert!(!check(true), "broken nested gitfile must fail closed (keeps_history=true)");
    }

    #[test]
    fn r23d01_special_paths_edge_cases_and_symlinks() {
        let leaf = TempRepo::new("r23d01-sp-leaf");
        leaf.write("leaf.tex", "leaf\n");
        leaf.git(&[], &["add", "leaf.tex"]);
        leaf.git(&[], &["commit", "-qm", "leaf"]);

        let mid = TempRepo::new("r23d01-sp-mid");
        mid.write("mid.tex", "mid\n");
        mid.git(&[], &["add", "mid.tex"]);
        mid.git(&[], &["commit", "-qm", "mid"]);
        let leaf_url = leaf.0.to_str().unwrap().replace('\\', "/");
        let inner_path = "inner 'dir' 한글";
        mid.git(&[], &["-c", "protocol.file.allow=always", "submodule", "add", "-q", &leaf_url, inner_path]);
        mid.git(&[], &["config", "-f", ".gitmodules", &format!("submodule.{inner_path}.ignore"), "all"]);
        mid.git(&[], &["add", ".gitmodules", inner_path]);
        mid.git(&[], &["commit", "-qm", "add inner"]);

        // External dirty repo that must NOT be followed via a committed symlink inside the submodule.
        let outside_dirty = TempRepo::new("r23d01-sp-outside");
        outside_dirty.write("outside.tex", "base\n");
        outside_dirty.git(&[], &["add", "outside.tex"]);
        outside_dirty.git(&[], &["commit", "-qm", "outside"]);
        outside_dirty.write("UNTRACKED.tex", "dirty\n");

        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&outside_dirty.0, mid.0.join("ext-link")).unwrap();
            mid.git(&[], &["add", "ext-link"]);
            mid.git(&[], &["commit", "-qm", "add symlink to outside repo"]);
        }

        let outer = TempRepo::new("r23d01-sp-outer");
        outer.write("main.tex", "main\n");
        outer.git(&[], &["add", "main.tex"]);
        outer.git(&[], &["commit", "-qm", "init"]);
        let mid_url = mid.0.to_str().unwrap().replace('\\', "/");
        let sub_path = "sub dir 'q' 한글";
        outer.git(&[], &["-c", "protocol.file.allow=always", "submodule", "add", "-q", "--", &mid_url, sub_path]);
        outer.git(&[], &["-c", "protocol.file.allow=always", "submodule", "update", "--init", "--recursive"]);

        let check = |path: &str, keeps_history: bool| -> bool {
            std::process::Command::new("git")
                .args(submodule_work_args(path, keeps_history))
                .current_dir(&outer.0)
                .output()
                .unwrap()
                .status
                .success()
        };

        // Clean submodule with spaces, single quotes, Unicode, and a symlinked external dirty repo.
        assert!(check(sub_path, false), "clean special-path submodule with external symlink must be allowed");
        assert!(check(sub_path, true), "clean special-path submodule (keeps_history) must be allowed");

        // Dirty file in nested special-path submodule must be refused.
        let draft = outer.0.join(sub_path).join(inner_path).join("draft.tex");
        std::fs::write(&draft, "draft\n").unwrap();
        assert!(!check(sub_path, false), "dirty nested special-path submodule must be refused");
        assert!(!check(sub_path, true), "dirty nested special-path submodule (keeps_history) must be refused");
        std::fs::remove_file(&draft).unwrap();
        assert!(check(sub_path, false), "cleaned special-path submodule must be allowed again");

        // Missing path, regular file, empty non-repo dir -> exit 0; non-empty non-repo dir -> exit 1.
        assert!(check("does-not-exist", false));
        assert!(check("main.tex", false));
        std::fs::create_dir_all(outer.0.join("-dash-empty")).unwrap();
        assert!(check("-dash-empty", false));
        std::fs::create_dir_all(outer.0.join("-dash-nonempty")).unwrap();
        outer.write("-dash-nonempty/file.tex", "x\n");
        assert!(!check("-dash-nonempty", false));

        #[cfg(unix)]
        {
            // Nested directory with double quotes and hidden dot-prefix containing an embedded .git dir.
            let quoted_nested = outer.0.join(sub_path).join(".hidden \"dq\" dir");
            std::fs::create_dir_all(&quoted_nested).unwrap();
            let init = std::process::Command::new("git")
                .args(["init", "-q", "-b", "main"])
                .current_dir(&quoted_nested)
                .output()
                .unwrap();
            assert!(init.status.success());
            assert!(!check(sub_path, false), "hidden double-quoted nested embedded .git must be refused");
            std::fs::remove_dir_all(&quoted_nested).unwrap();
            assert!(check(sub_path, false), "clean submodule after removing hidden nested repo must be allowed");

            // Symlink at top-level $2 -> exit 0.
            std::os::unix::fs::symlink(&outside_dirty.0, outer.0.join("top-sym")).unwrap();
            assert!(check("top-sym", false));

            // Symlink .git inside a nested directory must be refused for both keeps_history modes.
            let sym_dotgit_dir = outer.0.join(sub_path).join("sym-git");
            std::fs::create_dir_all(&sym_dotgit_dir).unwrap();
            std::os::unix::fs::symlink(outside_dirty.0.join(".git"), sym_dotgit_dir.join(".git")).unwrap();
            assert!(!check(sub_path, false), "symlinked nested .git must be refused (keeps_history=false)");
            assert!(!check(sub_path, true), "symlinked nested .git must be refused (keeps_history=true)");
            std::fs::remove_dir_all(&sym_dotgit_dir).unwrap();
        }
    }

    #[test]
    fn r24d01_staged_added_submodule_refuses_ignored_nested_repo_and_ignored_files() {
        let sub_origin = TempRepo::new("r24d01-sub");
        sub_origin.write(".gitignore", "notes_repo/\n.env\nlocal/*.secret\n");
        sub_origin.write("sub.tex", "seed\n");
        sub_origin.git(&[], &["add", "."]);
        sub_origin.git(&[], &["commit", "-qm", "sub init"]);

        let main_repo = TempRepo::new("r24d01-main");
        main_repo.write("README.md", "main\n");
        main_repo.git(&[], &["add", "."]);
        main_repo.git(&[], &["commit", "-qm", "main init"]);

        let sub_url = sub_origin.0.to_str().unwrap().replace('\\', "/");
        main_repo.git(&[], &["-c", "protocol.file.allow=always", "submodule", "add", "-q", &sub_url, "lib"]);

        let status_bytes = std::process::Command::new("git")
            .args(["status", "--porcelain=v1", "-z"])
            .current_dir(&main_repo.0)
            .output()
            .unwrap()
            .stdout;
        let status = parse_status(&status_bytes, main_repo.0.to_str().unwrap());
        let lib_row = status.staged.iter().find(|c| c.path == "lib").expect("staged Added submodule row");
        assert_eq!(lib_row.kind, GitChangeKind::Added);
        let guard = row_guard(lib_row, &status);

        let guard_allows = || -> bool {
            std::process::Command::new("git")
                .args(guard.submodule_work_args())
                .current_dir(&main_repo.0)
                .output()
                .unwrap()
                .status
                .success()
        };

        // Clean registered submodule with .gitignore present (no ignored files yet): allowed.
        assert!(guard_allows(), "clean staged Added submodule with .gitignore must be allowed");

        // Ignored file (.env) alone must be refused.
        let env_file = main_repo.0.join("lib/.env");
        std::fs::write(&env_file, "SECRET_TOKEN=keepme\n").unwrap();
        assert!(!guard_allows(), "ignored .env inside staged Added submodule must be refused");
        std::fs::remove_file(&env_file).unwrap();
        assert!(guard_allows(), "clean submodule after removing .env must be allowed again");

        // Ignored file inside an untracked subdirectory must also be refused.
        let local_dir = main_repo.0.join("lib/local");
        std::fs::create_dir_all(&local_dir).unwrap();
        std::fs::write(local_dir.join("keys.secret"), "top-secret\n").unwrap();
        assert!(!guard_allows(), "ignored file inside untracked subdir must be refused");
        std::fs::remove_dir_all(&local_dir).unwrap();
        assert!(guard_allows(), "clean submodule after removing local/ must be allowed again");

        // Ignored nested git repository with unpushed commits must be refused.
        let notes_repo = main_repo.0.join("lib/notes_repo");
        std::fs::create_dir_all(&notes_repo).unwrap();
        let run_in = |dir: &std::path::Path, args: &[&str]| {
            let out = std::process::Command::new("git")
                .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
                .args(args)
                .current_dir(dir)
                .output()
                .unwrap();
            assert!(out.status.success(), "git {:?} failed: {}", args, String::from_utf8_lossy(&out.stderr));
        };
        run_in(&notes_repo, &["init", "-q", "-b", "main"]);
        std::fs::write(notes_repo.join("notes.tex"), "UNPUSHED RESEARCH NOTES\n").unwrap();
        run_in(&notes_repo, &["add", "."]);
        run_in(&notes_repo, &["commit", "-qm", "unpushed"]);
        assert!(!guard_allows(), "ignored nested git repo with unpushed commits must be refused");
        assert!(notes_repo.join("notes.tex").exists());
    }

    #[test]
    fn r24d01_non_ignored_nested_git_dir_and_in_tree_gitfiles_and_top_level_git_dir() {
        let nested_origin = TempRepo::new("r24d01-nested-src");
        nested_origin.write("n.tex", "nested\n");
        nested_origin.git(&[], &["add", "."]);
        nested_origin.git(&[], &["commit", "-qm", "nested init"]);

        let sub_origin = TempRepo::new("r24d01-sub-src");
        sub_origin.write(".gitignore", "*.tmp\n");
        sub_origin.write("s.tex", "sub\n");
        sub_origin.git(&[], &["add", "."]);
        sub_origin.git(&[], &["commit", "-qm", "sub init"]);
        let nested_url = nested_origin.0.to_str().unwrap().replace('\\', "/");
        sub_origin.git(&[], &["-c", "protocol.file.allow=always", "submodule", "add", "-q", &nested_url, "absorbed"]);
        sub_origin.git(&[], &["commit", "-qam", "add absorbed nested submodule"]);

        let main_repo = TempRepo::new("r24d01-main-tree");
        main_repo.write("main.tex", "main\n");
        main_repo.git(&[], &["add", "."]);
        main_repo.git(&[], &["commit", "-qm", "main init"]);

        let sub_url = sub_origin.0.to_str().unwrap().replace('\\', "/");
        main_repo.git(&[], &["-c", "protocol.file.allow=always", "submodule", "add", "-q", &sub_url, "lib"]);
        main_repo.git(&[], &["-c", "protocol.file.allow=always", "submodule", "update", "--init", "--recursive"]);

        let run_in = |dir: &std::path::Path, args: &[&str]| {
            let out = std::process::Command::new("git")
                .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
                .args(args)
                .current_dir(dir)
                .output()
                .unwrap();
            assert!(out.status.success(), "git {:?} failed: {}", args, String::from_utf8_lossy(&out.stderr));
        };
        let check = |keeps_history: bool| -> bool {
            std::process::Command::new("git")
                .args(submodule_work_args("lib", keeps_history))
                .current_dir(&main_repo.0)
                .output()
                .unwrap()
                .status
                .success()
        };

        // 1. Clean registered submodule with .gitignore + clean absorbed nested submodule: allowed.
        assert!(check(false), "clean registered submodule with absorbed nested submodule must be allowed (keeps_history=false)");
        assert!(check(true), "clean registered submodule with absorbed nested submodule must be allowed (keeps_history=true)");

        // 2. Non-ignored nested git repo whose .git is a directory (committed unregistered gitlink):
        //    both lib and lib/unreg are clean and non-ignored, yet must be refused even with keeps_history=true.
        let lib_dir = main_repo.0.join("lib");
        let unreg = lib_dir.join("unreg");
        std::fs::create_dir_all(&unreg).unwrap();
        run_in(&unreg, &["init", "-q", "-b", "main"]);
        std::fs::write(unreg.join("keep.tex"), "unpushed\n").unwrap();
        run_in(&unreg, &["add", "."]);
        run_in(&unreg, &["commit", "-qm", "local"]);
        run_in(&lib_dir, &["add", "unreg"]);
        run_in(&lib_dir, &["commit", "-qm", "track unregistered gitlink"]);
        assert!(!check(false), "non-ignored nested .git dir must be refused (keeps_history=false)");
        assert!(!check(true), "non-ignored nested .git dir must be refused even when keeps_history=true");

        // 3. Nested gitfile pointing INSIDE the submodule root must be refused in both modes,
        //    even when both `lib` and `lib/unreg` have completely clean `git status --ignored=matching`.
        let inside_gd = lib_dir.join(".nested-gd");
        std::fs::rename(unreg.join(".git"), &inside_gd).unwrap();
        std::fs::write(unreg.join(".git"), "gitdir: ../.nested-gd\n").unwrap();
        run_in(&lib_dir, &["add", ".nested-gd"]);
        run_in(&lib_dir, &["commit", "-qm", "track nested gitdir inside lib"]);
        for dir in [&lib_dir, &unreg] {
            let st = std::process::Command::new("git")
                .args(["-c", "status.showUntrackedFiles=all", "-C", dir.to_str().unwrap(), "status", "--porcelain", "--untracked-files=all", "--ignore-submodules=none", "--ignored=matching"])
                .output()
                .unwrap();
            assert!(st.status.success());
            assert!(st.stdout.is_empty(), "expected clean status in {}: {:?}", dir.display(), String::from_utf8_lossy(&st.stdout));
        }
        assert!(!check(false), "nested gitfile pointing inside lib/ must be refused (keeps_history=false)");
        assert!(!check(true), "nested gitfile pointing inside lib/ must be refused (keeps_history=true)");

        // Move the gitdir to a sibling prefix-collision folder `lib_gitdir` outside `lib/` and verify
        // prefix collision does NOT false-match `"$top"/*`.
        let sibling_gd = main_repo.0.join("lib_gitdir");
        std::fs::rename(&inside_gd, &sibling_gd).unwrap();
        run_in(&lib_dir, &["rm", "-qr", ".nested-gd"]);
        run_in(&lib_dir, &["commit", "-qm", "remove tracked nested gitdir"]);
        std::fs::write(unreg.join(".git"), "gitdir: ../../lib_gitdir\n").unwrap();
        assert!(check(false), "nested gitfile pointing to sibling prefix-collision path lib_gitdir must be allowed");
        assert!(check(true), "nested gitfile pointing to sibling prefix-collision path lib_gitdir must be allowed (keeps_history=true)");

        // Clean up unreg before testing top-level .git variants.
        run_in(&lib_dir, &["rm", "-qf", "unreg"]);
        run_in(&lib_dir, &["commit", "-qm", "remove unreg"]);
        let _ = std::fs::remove_dir_all(&sibling_gd);
        assert!(check(false) && check(true));

        // 4. Top-level .git as a directory: refused for keeps_history=false, allowed for keeps_history=true
        //    (when clean and with no nested .git dirs or in-tree gitfiles).
        run_in(&lib_dir, &["rm", "-qf", "absorbed"]);
        run_in(&lib_dir, &["commit", "-qm", "remove absorbed"]);
        let top_dotgit = lib_dir.join(".git");
        let top_gd_line = std::fs::read_to_string(&top_dotgit).unwrap();
        let real_top_gd = lib_dir
            .join(top_gd_line.trim().strip_prefix("gitdir: ").unwrap())
            .canonicalize()
            .unwrap();
        std::fs::remove_file(&top_dotgit).unwrap();
        std::fs::rename(&real_top_gd, &top_dotgit).unwrap();
        let _ = std::process::Command::new("git")
            .args(["config", "--file", top_dotgit.join("config").to_str().unwrap(), "--unset", "core.worktree"])
            .output()
            .unwrap();
        assert!(!check(false), "top-level .git directory must be refused when keeps_history=false");
        assert!(check(true), "clean top-level .git directory must be allowed when keeps_history=true");

        // 5. Top-level gitfile pointing INSIDE the submodule root must be refused in both modes,
        //    while pointing to a sibling prefix-collision path outside `lib/` is allowed.
        let top_inside_gd = lib_dir.join(".real-top-gd");
        std::fs::rename(&top_dotgit, &top_inside_gd).unwrap();
        std::fs::write(&top_dotgit, "gitdir: .real-top-gd\n").unwrap();
        assert!(!check(false), "top-level gitfile pointing inside lib/ must be refused (keeps_history=false)");
        assert!(!check(true), "top-level gitfile pointing inside lib/ must be refused (keeps_history=true)");

        let top_sibling_gd = main_repo.0.join("lib_top_gd");
        std::fs::rename(&top_inside_gd, &top_sibling_gd).unwrap();
        std::fs::write(&top_dotgit, "gitdir: ../lib_top_gd\n").unwrap();
        assert!(check(false), "top-level gitfile pointing to sibling lib_top_gd must be allowed (keeps_history=false)");
        assert!(check(true), "top-level gitfile pointing to sibling lib_top_gd must be allowed (keeps_history=true)");

        #[cfg(unix)]
        {
            std::fs::remove_file(&top_dotgit).unwrap();
            std::os::unix::fs::symlink(&top_sibling_gd, &top_dotgit).unwrap();
            assert!(!check(false), "top-level symlink .git must be refused (keeps_history=false)");
            assert!(!check(true), "top-level symlink .git must be refused (keeps_history=true)");
        }
    }

    #[test]
    fn r26d01_02_non_empty_dir_helpers_and_row_guard_worktree_paths() {
        // RowGuard::worktree_paths covers non-untracked-folder worktree rows only.
        let shown = parse_status(
            b"## main\0 T main.tex\0R  new.tex\0old.tex\0C  copy.tex\0src.tex\0?? sub/\0",
            "/r",
        );
        let type_changed = shown.unstaged.iter().find(|c| c.path == "main.tex").unwrap();
        let guard = row_guard(type_changed, &shown);
        assert_eq!(guard.worktree_paths(), vec!["main.tex"]);
        assert!(guard.non_empty_directory_message("main.tex").contains("non-empty folder"));
        assert!(unstage_guard(type_changed).worktree_paths().is_empty());

        let untracked_dir = shown.unstaged.iter().find(|c| c.path == "sub/").unwrap();
        assert!(row_guard(untracked_dir, &shown).worktree_paths().is_empty());

        let renamed = shown.staged.iter().find(|c| c.path == "new.tex").unwrap();
        assert_eq!(row_guard(renamed, &shown).worktree_paths(), vec!["old.tex", "new.tex"]);

        let copied = shown.staged.iter().find(|c| c.path == "copy.tex").unwrap();
        assert_eq!(row_guard(copied, &shown).worktree_paths(), vec!["copy.tex"]);

        assert!(non_empty_folder_conflict_message("main.tex").contains("folder that is not empty"));
        assert_eq!(parse_non_empty_dir_output(b""), Vec::<String>::new());
        assert_eq!(
            parse_non_empty_dir_output(b"main.tex\0-x.tex\0"),
            vec!["main.tex".to_string(), "-x.tex".to_string()]
        );

        // Real git alias execution on a worktree with nested repo, hidden/subdir-only
        // dirs, leading-dash dir, empty dir, regular file, missing path, and symlinks.
        let repo = TempRepo::new("r26d01-02");
        std::fs::create_dir_all(repo.0.join("empty_dir")).unwrap();
        std::fs::create_dir_all(repo.0.join("subdir_only/inner")).unwrap();
        std::fs::create_dir_all(repo.0.join("hidden_only")).unwrap();
        std::fs::write(repo.0.join("hidden_only/.secret"), "keep\n").unwrap();
        std::fs::create_dir_all(repo.0.join("-dash.tex")).unwrap();
        std::fs::write(repo.0.join("-dash.tex/a.tex"), "dash\n").unwrap();
        std::fs::write(repo.0.join("plain.tex"), "plain\n").unwrap();
        let nested = repo.0.join("nested.tex");
        std::fs::create_dir_all(&nested).unwrap();
        assert!(std::process::Command::new("git")
            .args(["init", "-q"])
            .current_dir(&nested)
            .status()
            .unwrap()
            .success());

        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("nested.tex", repo.0.join("link_to_dir")).unwrap();
            std::os::unix::fs::symlink("missing_target", repo.0.join("broken_link")).unwrap();
        }

        let query: &[&str] = &[
            "empty_dir",
            "subdir_only",
            "hidden_only",
            "-dash.tex",
            "plain.tex",
            "missing.tex",
            "nested.tex",
            #[cfg(unix)]
            "link_to_dir",
            #[cfg(unix)]
            "broken_link",
        ];

        let out = std::process::Command::new("git")
            .args(non_empty_dir_check_args(query))
            .current_dir(&repo.0)
            .output()
            .unwrap();
        assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
        let found = parse_non_empty_dir_output(&out.stdout);
        assert_eq!(
            found,
            vec![
                "subdir_only".to_string(),
                "hidden_only".to_string(),
                "-dash.tex".to_string(),
                "nested.tex".to_string(),
            ]
        );

        // Unreadable directory must be treated conservatively as non-empty on Unix (non-root).
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let unreadable = repo.0.join("unreadable_dir");
            std::fs::create_dir_all(&unreadable).unwrap();
            std::fs::set_permissions(&unreadable, std::fs::Permissions::from_mode(0o000)).unwrap();
            let is_actually_unreadable = std::fs::read_dir(&unreadable).is_err();
            if is_actually_unreadable {
                let out = std::process::Command::new("git")
                    .args(non_empty_dir_check_args(&["unreadable_dir"]))
                    .current_dir(&repo.0)
                    .output()
                    .unwrap();
                assert!(out.status.success());
                assert_eq!(parse_non_empty_dir_output(&out.stdout), vec!["unreadable_dir".to_string()]);
            }
            let _ = std::fs::set_permissions(&unreadable, std::fs::Permissions::from_mode(0o700));
        }
    }
}
