//! Platform-neutral Workspace file-tree logic: selection state, context menu
//! availability, safe path validation, conflict-aware external copy-in and
//! in-tree move planning/execution, duplicate naming, LaTeX drag-to-editor
//! insertion, comment-aware LaTeX reference updates on rename/move, and
//! Open-in-Terminal command formatting.

use regex::Regex;
use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::fmt;
use std::path::{Component, Path, PathBuf};

// ─── Errors ─────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkspaceOpError {
    InvalidName(String),
    OutsideProject(PathBuf),
    NotFound(PathBuf),
    AlreadyExists(PathBuf),
    CannotMoveIntoSelf { source: PathBuf, destination: PathBuf },
    TargetNotDirectory(PathBuf),
    ChangedSinceShown(PathBuf),
    NameTakenInBatch(PathBuf),
    ReplaceWouldTrashSource {
        destination: PathBuf,
        source: PathBuf,
    },
    LinkWouldChangeTarget(PathBuf),
    Io(String),
}

impl fmt::Display for WorkspaceOpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidName(msg) => write!(f, "{msg}"),
            Self::OutsideProject(p) => {
                write!(f, "{} is outside the open project.", p.display())
            }
            Self::NotFound(p) => write!(f, "{} was not found.", p.display()),
            Self::AlreadyExists(p) => write!(f, "{} already exists.", p.display()),
            Self::CannotMoveIntoSelf { source, destination } => write!(
                f,
                "Cannot move or copy {} into its own subfolder {}.",
                source.display(),
                destination.display()
            ),
            Self::TargetNotDirectory(p) => {
                write!(f, "{} is not a folder.", p.display())
            }
            Self::ChangedSinceShown(p) => write!(
                f,
                "{} changed after you chose what to do with it, so it was left as it is. Try again to decide with its current state.",
                p.display()
            ),
            Self::NameTakenInBatch(p) => write!(
                f,
                "Another item of this operation is also named {}, so it was left where it was. Choose Keep Both to keep both.",
                p.display()
            ),
            Self::ReplaceWouldTrashSource { destination, source } => write!(
                f,
                "Replacing {} would move {} to the Trash with it, so nothing was replaced. Choose Keep Both instead.",
                destination.display(),
                source.display()
            ),
            Self::LinkWouldChangeTarget(p) => write!(
                f,
                "{} is a link that would point to a different file after the move. Move the file it points to instead.",
                p.display()
            ),
            Self::Io(msg) => write!(f, "{msg}"),
        }
    }
}

impl std::error::Error for WorkspaceOpError {}

// ─── Selection model ────────────────────────────────────────────────────────

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct WorkspaceSelection {
    selected: BTreeSet<String>,
    anchor: Option<String>,
    focus: Option<String>,
}

impl WorkspaceSelection {
    pub fn is_empty(&self) -> bool {
        self.selected.is_empty()
    }

    pub fn len(&self) -> usize {
        self.selected.len()
    }

    pub fn is_selected(&self, rel_path: &str) -> bool {
        self.selected.contains(rel_path)
    }

    pub fn is_focused(&self, rel_path: &str) -> bool {
        self.focus.as_deref() == Some(rel_path)
    }

    pub fn focus(&self) -> Option<&str> {
        self.focus.as_deref()
    }

    pub fn selected_paths(&self) -> Vec<String> {
        self.selected.iter().cloned().collect()
    }

    pub fn clear(&mut self) {
        self.selected.clear();
        self.anchor = None;
        self.focus = None;
    }

    pub fn select_single(&mut self, rel_path: &str) {
        self.selected.clear();
        self.selected.insert(rel_path.to_string());
        self.anchor = Some(rel_path.to_string());
        self.focus = Some(rel_path.to_string());
    }

    pub fn toggle(&mut self, rel_path: &str) {
        if !self.selected.remove(rel_path) {
            self.selected.insert(rel_path.to_string());
            self.anchor = Some(rel_path.to_string());
        }
        self.focus = Some(rel_path.to_string());
    }

    pub fn select_range(&mut self, visible_order: &[String], target: &str) {
        let Some(target_idx) = visible_order.iter().position(|p| p == target) else {
            self.select_single(target);
            return;
        };
        let anchor_idx = self
            .anchor
            .as_deref()
            .and_then(|a| visible_order.iter().position(|p| p == a))
            .unwrap_or(target_idx);
        let (lo, hi) = if anchor_idx <= target_idx {
            (anchor_idx, target_idx)
        } else {
            (target_idx, anchor_idx)
        };
        self.selected.clear();
        for path in &visible_order[lo..=hi] {
            self.selected.insert(path.clone());
        }
        if self.anchor.is_none() {
            self.anchor = Some(visible_order[anchor_idx].clone());
        }
        self.focus = Some(target.to_string());
    }

    pub fn select_all(&mut self, visible_order: &[String]) {
        self.selected.clear();
        for path in visible_order {
            self.selected.insert(path.clone());
        }
        if self.focus.is_none() {
            self.focus = visible_order.first().cloned();
        }
        if self.anchor.is_none() {
            self.anchor = self.focus.clone();
        }
    }

    pub fn move_focus(
        &mut self,
        visible_order: &[String],
        delta: isize,
        extend: bool,
    ) -> Option<String> {
        if visible_order.is_empty() {
            return None;
        }
        let current = self
            .focus
            .as_deref()
            .and_then(|f| visible_order.iter().position(|p| p == f));
        let next_idx = match current {
            Some(idx) => {
                let shifted = idx as isize + delta;
                shifted.clamp(0, (visible_order.len() - 1) as isize) as usize
            }
            None => {
                if delta >= 0 {
                    0
                } else {
                    visible_order.len() - 1
                }
            }
        };
        let next = visible_order[next_idx].clone();
        if extend {
            self.select_range(visible_order, &next);
        } else {
            self.select_single(&next);
        }
        Some(next)
    }

    pub fn prune(&mut self, existing: &HashSet<String>) {
        self.selected.retain(|p| existing.contains(p));
        if self.anchor.as_deref().is_some_and(|a| !existing.contains(a)) {
            self.anchor = self.selected.iter().next().cloned();
        }
        if self.focus.as_deref().is_some_and(|f| !existing.contains(f)) {
            self.focus = self.selected.iter().next().cloned();
        }
    }

    pub fn remap_prefix(&mut self, from: &str, to: &str) {
        let remap = |p: &str| -> String {
            if p == from {
                to.to_string()
            } else if let Some(rest) = p.strip_prefix(from).and_then(|r| r.strip_prefix('/')) {
                format!("{to}/{rest}")
            } else {
                p.to_string()
            }
        };
        self.selected = self.selected.iter().map(|p| remap(p)).collect();
        self.anchor = self.anchor.as_deref().map(remap);
        self.focus = self.focus.as_deref().map(remap);
    }

    /// Targets for a context-menu or keyboard command: if `clicked` is part of
    /// the current selection, operates on all selected items (collapsed to
    /// top-level targets so a folder and its child are never moved/trashed
    /// twice); otherwise operates on `clicked` alone.
    pub fn effective_targets(&self, clicked: Option<&str>) -> Vec<String> {
        let raw: Vec<String> = match clicked {
            Some(path) if self.selected.contains(path) => self.selected.iter().cloned().collect(),
            Some(path) => vec![path.to_string()],
            None => self.selected.iter().cloned().collect(),
        };
        top_level_targets(&raw)
    }
}

/// Drops duplicates and any path whose ancestor directory is also present.
pub fn top_level_targets(paths: &[String]) -> Vec<String> {
    let mut sorted: Vec<String> = paths
        .iter()
        .map(|p| p.trim_matches('/').to_string())
        .filter(|p| !p.is_empty())
        .collect();
    sorted.sort();
    sorted.dedup();
    let mut result: Vec<String> = Vec::new();
    for path in sorted {
        let covered = result.iter().any(|ancestor| {
            path.strip_prefix(ancestor.as_str())
                .is_some_and(|rest| rest.starts_with('/'))
        });
        if !covered {
            result.push(path);
        }
    }
    result
}

// ─── Context menu availability table ────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkspaceMenuAction {
    NewFile,
    NewFolder,
    Rename,
    Duplicate,
    MoveToTrash,
    ShowInFileManager,
    OpenWithDefaultApp,
    CopyPath,
    CopyRelativePath,
    OpenInTerminal,
    SetAsMainFile,
    UnsetMainFile,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MenuTarget {
    EmptySpace,
    SingleFile {
        rel_path: String,
        is_tex: bool,
        is_pinned_main: bool,
    },
    SingleDir {
        rel_path: String,
    },
    Multiple {
        rel_paths: Vec<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MenuItemSpec {
    pub action: WorkspaceMenuAction,
    pub label: &'static str,
    pub enabled: bool,
    pub unavailable_reason: Option<&'static str>,
    pub destructive: bool,
    pub separator_before: bool,
}

const REMOTE_FILE_MANAGER_UNAVAILABLE: &str =
    "Show in File Manager is unavailable for remote SSH projects.";
const REMOTE_DEFAULT_APP_UNAVAILABLE: &str =
    "Open with Default App is unavailable for remote SSH projects.";
const READ_ONLY_REASON: &str = "This project was opened read-only.";

pub fn menu_items_for(target: &MenuTarget, is_remote: bool, read_write: bool) -> Vec<MenuItemSpec> {
    let mut items = Vec::new();
    let write_reason = (!read_write).then_some(READ_ONLY_REASON);

    let push = |items: &mut Vec<MenuItemSpec>,
                action: WorkspaceMenuAction,
                label: &'static str,
                enabled: bool,
                unavailable_reason: Option<&'static str>,
                destructive: bool,
                separator_before: bool| {
        items.push(MenuItemSpec {
            action,
            label,
            enabled,
            unavailable_reason,
            destructive,
            separator_before,
        });
    };

    match target {
        MenuTarget::EmptySpace => {
            push(&mut items, WorkspaceMenuAction::NewFile, "New File…", read_write, write_reason, false, false);
            push(&mut items, WorkspaceMenuAction::NewFolder, "New Folder…", read_write, write_reason, false, false);
            push(
                &mut items,
                WorkspaceMenuAction::ShowInFileManager,
                if is_remote {
                    "Show in File Manager (Local Only)"
                } else {
                    "Show in File Manager"
                },
                !is_remote,
                is_remote.then_some(REMOTE_FILE_MANAGER_UNAVAILABLE),
                false,
                true,
            );
            push(&mut items, WorkspaceMenuAction::OpenInTerminal, "Open in Terminal", true, None, false, false);
        }
        MenuTarget::SingleFile {
            is_tex,
            is_pinned_main,
            ..
        } => {
            push(&mut items, WorkspaceMenuAction::NewFile, "New File…", read_write, write_reason, false, false);
            push(&mut items, WorkspaceMenuAction::NewFolder, "New Folder…", read_write, write_reason, false, false);
            push(&mut items, WorkspaceMenuAction::Rename, "Rename…", read_write, write_reason, false, true);
            push(&mut items, WorkspaceMenuAction::Duplicate, "Duplicate", read_write, write_reason, false, false);
            push(&mut items, WorkspaceMenuAction::MoveToTrash, "Move to Trash", read_write, write_reason, true, false);
            if *is_tex {
                if *is_pinned_main {
                    push(&mut items, WorkspaceMenuAction::UnsetMainFile, "Unpin Main File", true, None, false, true);
                } else {
                    push(&mut items, WorkspaceMenuAction::SetAsMainFile, "Set as Main File", true, None, false, true);
                }
            }
            push(
                &mut items,
                WorkspaceMenuAction::ShowInFileManager,
                if is_remote {
                    "Show in File Manager (Local Only)"
                } else {
                    "Show in File Manager"
                },
                !is_remote,
                is_remote.then_some(REMOTE_FILE_MANAGER_UNAVAILABLE),
                false,
                true,
            );
            push(
                &mut items,
                WorkspaceMenuAction::OpenWithDefaultApp,
                if is_remote {
                    "Open with Default App (Local Only)"
                } else {
                    "Open with Default App"
                },
                !is_remote,
                is_remote.then_some(REMOTE_DEFAULT_APP_UNAVAILABLE),
                false,
                false,
            );
            push(&mut items, WorkspaceMenuAction::OpenInTerminal, "Open in Terminal", true, None, false, false);
            push(&mut items, WorkspaceMenuAction::CopyPath, "Copy Path", true, None, false, true);
            push(&mut items, WorkspaceMenuAction::CopyRelativePath, "Copy Relative Path", true, None, false, false);
        }
        MenuTarget::SingleDir { .. } => {
            push(&mut items, WorkspaceMenuAction::NewFile, "New File…", read_write, write_reason, false, false);
            push(&mut items, WorkspaceMenuAction::NewFolder, "New Folder…", read_write, write_reason, false, false);
            push(&mut items, WorkspaceMenuAction::Rename, "Rename…", read_write, write_reason, false, true);
            push(&mut items, WorkspaceMenuAction::Duplicate, "Duplicate", read_write, write_reason, false, false);
            push(&mut items, WorkspaceMenuAction::MoveToTrash, "Move to Trash", read_write, write_reason, true, false);
            push(
                &mut items,
                WorkspaceMenuAction::ShowInFileManager,
                if is_remote {
                    "Show in File Manager (Local Only)"
                } else {
                    "Show in File Manager"
                },
                !is_remote,
                is_remote.then_some(REMOTE_FILE_MANAGER_UNAVAILABLE),
                false,
                true,
            );
            push(&mut items, WorkspaceMenuAction::OpenInTerminal, "Open in Terminal", true, None, false, false);
            push(&mut items, WorkspaceMenuAction::CopyPath, "Copy Path", true, None, false, true);
            push(&mut items, WorkspaceMenuAction::CopyRelativePath, "Copy Relative Path", true, None, false, false);
        }
        MenuTarget::Multiple { .. } => {
            push(&mut items, WorkspaceMenuAction::Duplicate, "Duplicate Selected", read_write, write_reason, false, false);
            push(&mut items, WorkspaceMenuAction::MoveToTrash, "Move Selected to Trash", read_write, write_reason, true, false);
            push(
                &mut items,
                WorkspaceMenuAction::ShowInFileManager,
                if is_remote {
                    "Show in File Manager (Local Only)"
                } else {
                    "Show in File Manager"
                },
                !is_remote,
                is_remote.then_some(REMOTE_FILE_MANAGER_UNAVAILABLE),
                false,
                true,
            );
            push(&mut items, WorkspaceMenuAction::CopyPath, "Copy Paths", true, None, false, true);
            push(&mut items, WorkspaceMenuAction::CopyRelativePath, "Copy Relative Paths", true, None, false, false);
        }
    }
    items
}

// ─── Path validation & relative path calculation ────────────────────────────

pub fn validate_entry_name(raw: &str) -> Result<String, WorkspaceOpError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(WorkspaceOpError::InvalidName("Name cannot be empty.".into()));
    }
    if trimmed == "." || trimmed == ".." {
        return Err(WorkspaceOpError::InvalidName(format!(
            "\"{trimmed}\" is not a valid name."
        )));
    }
    if trimmed.contains('/') || trimmed.contains('\\') || trimmed.contains('\0') {
        return Err(WorkspaceOpError::InvalidName(
            "Name cannot contain path separators.".into(),
        ));
    }
    if trimmed.chars().any(|c| c.is_control()) {
        return Err(WorkspaceOpError::InvalidName(
            "Name cannot contain control characters.".into(),
        ));
    }
    if tex_domain::NormalizedRelativePath::component_too_long(trimmed) {
        let units = if cfg!(windows) { "UTF-16 units" } else { "bytes" };
        return Err(WorkspaceOpError::InvalidName(format!(
            "\"{trimmed}\" is too long (maximum 255 {units}). Choose a shorter name."
        )));
    }
    #[cfg(windows)]
    {
        if trimmed.chars().any(|c| matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*'))
            || trimmed.ends_with('.')
            || trimmed.ends_with(' ')
        {
            return Err(WorkspaceOpError::InvalidName(format!(
                "\"{trimmed}\" contains characters Windows does not allow."
            )));
        }
        if remote_core::RemoteSyncRules::is_reserved_windows_name(trimmed) {
            return Err(WorkspaceOpError::InvalidName(format!(
                "\"{trimmed}\" is a reserved Windows filename."
            )));
        }
    }
    Ok(trimmed.to_string())
}

/// Refuses a project-relative destination the project cannot key: a tab
/// moved there could not keep its session, and its unsaved edits would go.
/// Reports each `TexDomainValidationError` accurately (R14W-35).
pub fn ensure_project_key(rel: &str) -> Result<(), WorkspaceOpError> {
    use tex_domain::TexDomainValidationError;
    tex_domain::NormalizedRelativePath::new(rel)
        .map(|_| ())
        .map_err(|err| match err {
            TexDomainValidationError::PathComponentTooLong { maximum } => {
                let units = if cfg!(windows) { "UTF-16 units" } else { "bytes" };
                WorkspaceOpError::InvalidName(format!(
                    "\"{rel}\" has a filename component longer than the {maximum}-{units} limit. Choose a shorter name."
                ))
            }
            TexDomainValidationError::AbsolutePath => WorkspaceOpError::InvalidName(format!(
                "Pitex cannot open a file at \"{rel}\" in this project (a top-level name with \":\" as its second character reads as a drive). Choose another name."
            )),
            other => WorkspaceOpError::InvalidName(format!(
                "Pitex cannot open a file at \"{rel}\" in this project ({other}). Choose another name."
            )),
        })
}

/// Strips Windows `\\?\` verbatim prefixes where safe so lexical comparisons
/// match ordinary paths on Windows.
pub fn strip_verbatim_prefix(path: &Path) -> PathBuf {
    let raw = path.to_string_lossy();
    if raw.len() >= 8 && raw.as_bytes()[..8].eq_ignore_ascii_case(br"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{}", &raw[8..]));
    }
    if let Some(rest) = raw.strip_prefix(r"\\?\") {
        let bytes = rest.as_bytes();
        if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
            return PathBuf::from(rest);
        }
    }
    path.to_path_buf()
}

/// Lexical normalization that resolves `.` and `..` without requiring the
/// target to exist on disk.
pub fn lexical_normalize(path: &Path) -> PathBuf {
    let clean = strip_verbatim_prefix(path);
    let mut out = PathBuf::new();
    for comp in clean.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push(comp.as_os_str());
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

pub fn ensure_within_root(path: &Path, project_root: &Path) -> Result<PathBuf, WorkspaceOpError> {
    let norm_root = lexical_normalize(
        &project_root
            .canonicalize()
            .unwrap_or_else(|_| project_root.to_path_buf()),
    );
    let clean = strip_verbatim_prefix(path);
    if clean.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err(WorkspaceOpError::OutsideProject(path.to_path_buf()));
    }
    if lexical_normalize(&clean) == norm_root {
        return Ok(norm_root);
    }
    // Never canonicalize the leaf itself so entry-level operations act on a
    // symlink rather than its target. Walk upward from the parent to the
    // deepest existing ancestor so missing tails cannot bypass symlink checks.
    let Some(leaf) = clean.file_name().map(|n| n.to_os_string()) else {
        return Err(WorkspaceOpError::OutsideProject(path.to_path_buf()));
    };
    let mut tail = vec![leaf];
    let mut cursor = clean.parent();
    while let Some(dir) = cursor {
        if std::fs::symlink_metadata(dir).is_ok() {
            let resolved_dir = lexical_normalize(
                &dir.canonicalize()
                    .map_err(|_| WorkspaceOpError::OutsideProject(path.to_path_buf()))?,
            );
            if !resolved_dir.starts_with(&norm_root) {
                return Err(WorkspaceOpError::OutsideProject(path.to_path_buf()));
            }
            let mut out = resolved_dir;
            for part in tail.into_iter().rev() {
                out.push(part);
            }
            return Ok(out);
        }
        let Some(name) = dir.file_name().map(|n| n.to_os_string()) else {
            return Err(WorkspaceOpError::OutsideProject(path.to_path_buf()));
        };
        tail.push(name);
        cursor = dir.parent();
    }
    Err(WorkspaceOpError::OutsideProject(path.to_path_buf()))
}

fn ensure_dir_within_root(dir: &Path, project_root: &Path) -> Result<PathBuf, WorkspaceOpError> {
    let norm_root = lexical_normalize(
        &project_root
            .canonicalize()
            .unwrap_or_else(|_| project_root.to_path_buf()),
    );
    let resolved = lexical_normalize(
        &dir.canonicalize()
            .map_err(|_| WorkspaceOpError::NotFound(dir.to_path_buf()))?,
    );
    if !resolved.starts_with(&norm_root) {
        return Err(WorkspaceOpError::OutsideProject(dir.to_path_buf()));
    }
    if !resolved.is_dir() {
        return Err(WorkspaceOpError::TargetNotDirectory(resolved));
    }
    Ok(resolved)
}

/// The project-relative name of the entry at `path`: its folders are
/// resolved, its own name is kept, so a link names itself, never its target.
/// A name that is not valid Unicode has none: a lossy spelling would name
/// `x<ff>.tex` like a real `x\u{FFFD}.tex`, and actions on it would land there.
pub fn relative_posix_path(path: &Path, root: &Path) -> Option<String> {
    let norm_root = lexical_normalize(
        &root
            .canonicalize()
            .unwrap_or_else(|_| root.to_path_buf()),
    );
    let norm_path = lexical_normalize(path);
    let norm_path = match (norm_path.parent(), norm_path.file_name()) {
        (Some(parent), Some(name)) => parent
            .canonicalize()
            .map(|parent| lexical_normalize(&parent).join(name))
            .unwrap_or(norm_path.clone()),
        _ => norm_path,
    };
    let rel = norm_path.strip_prefix(&norm_root).ok()?;
    let joined = rel
        .components()
        .map(|c| c.as_os_str().to_str())
        .collect::<Option<Vec<_>>>()?
        .join("/");
    (!joined.is_empty()).then_some(joined)
}

/// Computes a POSIX-separated relative path from `from_dir` to `to_path`
/// (emitting `../` segments when `to_path` sits in a sibling or ancestor
/// folder). The names below the folder the two share stay as written, so a
/// link there names itself, never its target (R12L-09). Returns `None` if the
/// two paths live on different Windows drives.
pub fn relative_path_between(from_dir: &Path, to_path: &Path) -> Option<String> {
    let resolved = |path: &Path| {
        lexical_normalize(&path.canonicalize().unwrap_or_else(|_| path.to_path_buf()))
    };
    let from = resolved(from_dir);
    let to = lexical_normalize(to_path);
    let (shared, up) = to.ancestors().find_map(|folder| {
        let up = from.strip_prefix(resolved(folder)).ok()?.components().count();
        Some((folder, up))
    })?;
    let mut parts = vec!["..".to_string(); up];
    let below = to.strip_prefix(shared).ok()?;
    parts.extend(below.components().map(|c| c.as_os_str().to_string_lossy().into_owned()));
    if parts.is_empty() {
        Some(".".to_string())
    } else {
        Some(parts.join("/"))
    }
}

pub fn is_same_or_descendant(candidate: &Path, ancestor: &Path) -> bool {
    let cand = lexical_normalize(
        &candidate
            .canonicalize()
            .unwrap_or_else(|_| candidate.to_path_buf()),
    );
    let anc = lexical_normalize(
        &ancestor
            .canonicalize()
            .unwrap_or_else(|_| ancestor.to_path_buf()),
    );
    cand == anc || cand.starts_with(&anc)
}

// ─── Non-colliding names ────────────────────────────────────────────────────

fn split_name_for_suffix(file_name: &str, is_dir: bool) -> (&str, &str) {
    if is_dir {
        return (file_name, "");
    }
    if let Some((stem, _ext)) = file_name.rsplit_once('.') {
        if !stem.is_empty() {
            return (stem, &file_name[stem.len()..]);
        }
    }
    (file_name, "")
}

/// Generates a non-colliding sibling name for Duplicate (`foo copy.tex`,
/// `foo copy 2.tex`, ...).
pub fn next_available_copy_name(parent: &Path, original_name: &str, is_dir: bool) -> PathBuf {
    let (stem, ext) = split_name_for_suffix(original_name, is_dir);
    let first = parent.join(format!("{stem} copy{ext}"));
    if !first.exists() && std::fs::symlink_metadata(&first).is_err() {
        return first;
    }
    let mut n = 2usize;
    loop {
        let candidate = parent.join(format!("{stem} copy {n}{ext}"));
        if !candidate.exists() && std::fs::symlink_metadata(&candidate).is_err() {
            return candidate;
        }
        n += 1;
    }
}

/// Generates a non-colliding name for "Keep Both" conflict resolution
/// (`foo (1).png`, `foo (2).png`, ...).
pub fn next_available_conflict_name(dest: &Path, is_dir: bool) -> PathBuf {
    let parent = dest.parent().unwrap_or_else(|| Path::new("."));
    let name = dest
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "item".to_string());
    let (stem, ext) = split_name_for_suffix(&name, is_dir);
    let mut n = 1usize;
    loop {
        let candidate = parent.join(format!("{stem} ({n}){ext}"));
        if !candidate.exists() && std::fs::symlink_metadata(&candidate).is_err() {
            return candidate;
        }
        n += 1;
    }
}

// ─── Conflict-safe external Copy-In & in-tree Move ──────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConflictChoice {
    KeepBoth,
    Replace,
    Skip,
    Cancel,
}

/// The identity and version of a directory entry, taken when a plan is made
/// and compared again at the moment of the operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EntryStamp {
    file_type: std::fs::FileType,
    len: u64,
    modified: Option<std::time::SystemTime>,
    #[cfg(unix)]
    inode: (u64, u64),
    #[cfg(not(unix))]
    created: Option<std::time::SystemTime>,
}

/// The entry at `path` itself (a link, not its target), if any.
pub fn entry_stamp(path: &Path) -> Option<EntryStamp> {
    let meta = std::fs::symlink_metadata(path).ok()?;
    Some(EntryStamp {
        file_type: meta.file_type(),
        len: meta.len(),
        modified: meta.modified().ok(),
        #[cfg(unix)]
        inode: {
            use std::os::unix::fs::MetadataExt;
            (meta.dev(), meta.ino())
        },
        #[cfg(not(unix))]
        created: meta.created().ok(),
    })
}

/// A conservative collision check for proposed batch destinations.
fn collision_key(path: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        PathBuf::from(path.to_string_lossy().to_lowercase())
    }
    #[cfg(not(windows))]
    {
        path.to_path_buf()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransferOp {
    pub source: PathBuf,
    pub dest: PathBuf,
    /// Shown to the user as a collision: an entry at `dest`, or an earlier
    /// item of the batch with the same name.
    pub conflict: bool,
    pub is_dir: bool,
    /// The entry at `dest` when the plan was made. Replace acts on it only.
    pub seen: Option<EntryStamp>,
}

/// Where `ops[index]` lands, decided at the moment of the operation (`None`
/// skips it), and whether the entry already there is replaced. Every move,
/// copy, drop and paste goes through here, local or remote:
/// - the destination folder still resolves to where it did when planned;
/// - an entry nobody was asked about is left alone;
/// - Replace acts only on the entry the prompt showed, unchanged, never on
///   an earlier item of the same batch, and never on a folder that holds an
///   item of the batch.
pub fn commit_destination(
    ops: &[TransferOp],
    index: usize,
    policy: ConflictChoice,
) -> Result<Option<(PathBuf, bool)>, WorkspaceOpError> {
    let op = &ops[index];
    let parent = op.dest.parent().unwrap_or(&op.dest);
    let resolved = parent
        .canonicalize()
        .map_err(|_| WorkspaceOpError::NotFound(parent.to_path_buf()))?;
    if lexical_normalize(&resolved) != lexical_normalize(parent) {
        return Err(WorkspaceOpError::OutsideProject(op.dest.clone()));
    }
    // The item the prompt showed as a conflict follows the choice made for
    // it, even when its destination has gone since.
    if op.conflict && matches!(policy, ConflictChoice::Skip | ConflictChoice::Cancel) {
        return Ok(None);
    }
    let Some(now) = entry_stamp(&op.dest) else {
        return Ok(Some((op.dest.clone(), false)));
    };
    if !op.conflict {
        return Err(WorkspaceOpError::ChangedSinceShown(op.dest.clone()));
    }
    match policy {
        ConflictChoice::Cancel | ConflictChoice::Skip => Ok(None),
        ConflictChoice::KeepBoth => Ok(Some((
            next_available_conflict_name(&op.dest, op.is_dir),
            false,
        ))),
        ConflictChoice::Replace => {
            if lexical_normalize(&op.source) == lexical_normalize(&op.dest) {
                return Ok(None);
            }
            let key = collision_key(&op.dest);
            if ops[..index]
                .iter()
                .any(|earlier| collision_key(&earlier.dest) == key)
            {
                return Err(WorkspaceOpError::NameTakenInBatch(op.dest.clone()));
            }
            if op.seen.as_ref() != Some(&now) {
                return Err(WorkspaceOpError::ChangedSinceShown(op.dest.clone()));
            }
            // Plans hold resolved folders, so containment is lexical here.
            let dest = collision_key(&lexical_normalize(&op.dest));
            if let Some(held) = ops.iter().find(|other| {
                collision_key(&lexical_normalize(&other.source)).starts_with(&dest)
                    && std::fs::symlink_metadata(&other.source).is_ok()
            }) {
                return Err(WorkspaceOpError::ReplaceWouldTrashSource {
                    destination: op.dest.clone(),
                    source: held.source.clone(),
                });
            }
            Ok(Some((op.dest.clone(), true)))
        }
    }
}

/// A hidden name beside `dest` for an incoming item that is not in place
/// yet. SSH projects never sync `.pitex-*.tmp` names.
fn staging_name(dest: &Path) -> PathBuf {
    dest.with_file_name(format!(".pitex-incoming-{}.tmp", crate::model::uuid_v4()))
}

fn remove_entry(path: &Path) -> std::io::Result<()> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => std::fs::remove_dir_all(path),
        Ok(_) => std::fs::remove_file(path),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

/// Replaces the entry at `dest` only once the incoming item is proven: it
/// is first `stage`d at a hidden name beside `dest` (a move renames the
/// source there, a copy copies it), then the old entry is `displace`d and
/// the staged one takes its name. A missing source, a failed copy or a
/// refused displacement leaves `dest` as it was and `unstage`s the item.
fn replace_staged(
    dest: &Path,
    stage: impl FnOnce(&Path) -> Result<(), WorkspaceOpError>,
    displace: impl FnOnce() -> Result<(), WorkspaceOpError>,
    unstage: impl FnOnce(&Path) -> std::io::Result<()>,
) -> Result<(), WorkspaceOpError> {
    let staged = staging_name(dest);
    stage(&staged)?;
    if let Err(error) = displace() {
        unstage(&staged).map_err(|e| WorkspaceOpError::Io(format!(
            "{error} Could not undo the transfer ({e}). The incoming item is at {}.",
            staged.display()
        )))?;
        return Err(error);
    }
    remote_core::rename_noreplace(&staged, dest).map_err(|e| {
        WorkspaceOpError::Io(format!(
            "The replaced {} is in the Trash, but the new item could not take its name ({e}); it is at {}.",
            dest.display(),
            staged.display()
        ))
    })
}

pub fn plan_copy_in(
    sources: &[PathBuf],
    target_dir: &Path,
    project_root: &Path,
) -> Result<Vec<TransferOp>, WorkspaceOpError> {
    let target = ensure_dir_within_root(target_dir, project_root)?;
    let mut ops = Vec::new();
    let mut seen_dests: HashSet<PathBuf> = HashSet::new();
    for raw_source in sources {
        let meta = std::fs::symlink_metadata(raw_source)
            .map_err(|_| WorkspaceOpError::NotFound(raw_source.clone()))?;
        let source = raw_source
            .canonicalize()
            .unwrap_or_else(|_| raw_source.clone());
        let is_dir = meta.is_dir() || (meta.file_type().is_symlink() && source.is_dir());
        let Some(name) = raw_source.file_name() else {
            return Err(WorkspaceOpError::InvalidName(
                "Dropped item has no file name.".into(),
            ));
        };
        let dest = ensure_within_root(&target.join(name), project_root)?;
        let Some(rel) = relative_posix_path(&dest, project_root) else {
            if dest.to_str().is_none() {
                return Err(WorkspaceOpError::InvalidName(format!(
                    "{} is not a valid Unicode name. Rename it outside Pitex first.",
                    dest.display()
                )));
            }
            return Err(WorkspaceOpError::OutsideProject(dest));
        };
        ensure_project_key(&rel)?;
        if is_dir && is_same_or_descendant(&target, &source) {
            return Err(WorkspaceOpError::CannotMoveIntoSelf {
                source,
                destination: dest,
            });
        }
        let seen = entry_stamp(&dest);
        let repeated = !seen_dests.insert(collision_key(&dest));
        ops.push(TransferOp {
            source,
            dest,
            conflict: seen.is_some() || repeated,
            is_dir,
            seen,
        });
    }
    Ok(ops)
}

/// The items a batch finished, and the first error. A failed item never
/// stops the rest (as on the Mac), and the caller always books what was done.
pub type BatchOutcome<T> = (Vec<T>, Option<WorkspaceOpError>);

pub fn execute_copy_in(
    ops: &[TransferOp],
    policy: ConflictChoice,
    trash_existing: &mut dyn FnMut(&Path) -> Result<(), String>,
) -> BatchOutcome<PathBuf> {
    let mut created = Vec::new();
    let mut first_error = None;
    let mut skipped = Vec::new();
    if policy == ConflictChoice::Cancel {
        return (created, first_error);
    }
    for (index, op) in ops.iter().enumerate() {
        let copied = commit_destination(ops, index, policy).and_then(|landing| {
            let Some((final_dest, replace)) = landing else {
                return Ok(None);
            };
            if replace {
                replace_staged(
                    &final_dest,
                    |staged| copy_complete(&op.source, staged),
                    || trash_existing(&final_dest).map_err(WorkspaceOpError::Io),
                    remove_entry,
                )?;
            } else {
                skipped.extend(copy_entry_recursive(&op.source, &final_dest)?);
            }
            // Left out whole (a pipe): nothing was created.
            Ok(std::fs::symlink_metadata(&final_dest).is_ok().then_some(final_dest))
        });
        match copied {
            Ok(Some(dest)) => created.push(dest),
            Ok(None) => {}
            Err(error) => {
                first_error.get_or_insert(error);
            }
        }
    }
    if let Some(partial) = skipped_entries_error(&skipped) {
        first_error.get_or_insert(partial);
    }
    (created, first_error)
}

pub fn plan_move(
    sources: &[PathBuf],
    target_dir: &Path,
    project_root: &Path,
) -> Result<Vec<TransferOp>, WorkspaceOpError> {
    let target = ensure_dir_within_root(target_dir, project_root)?;
    let mut rels = Vec::new();
    for src in sources {
        let checked = ensure_within_root(src, project_root)?;
        let Some(rel) = relative_posix_path(&checked, project_root) else {
            if checked.to_str().is_none() {
                return Err(WorkspaceOpError::InvalidName(format!(
                    "{} is not a valid Unicode name. Rename it outside Pitex first.",
                    checked.display()
                )));
            }
            return Err(WorkspaceOpError::OutsideProject(src.clone()));
        };
        rels.push(rel);
    }
    let canonical_root = lexical_normalize(
        &project_root
            .canonicalize()
            .unwrap_or_else(|_| project_root.to_path_buf()),
    );
    let mut ops = Vec::new();
    let mut seen_dests: HashSet<PathBuf> = HashSet::new();
    for rel in top_level_targets(&rels) {
        let source = remote_core::join_relative(&canonical_root, &rel);
        let meta = std::fs::symlink_metadata(&source)
            .map_err(|_| WorkspaceOpError::NotFound(source.clone()))?;
        let is_dir = meta.is_dir();
        let Some(name) = source.file_name() else { continue };
        let dest = ensure_within_root(&target.join(name), project_root)?;
        if lexical_normalize(&source) == lexical_normalize(&dest) {
            continue;
        }
        if let Some(rel) = relative_posix_path(&dest, project_root) {
            ensure_project_key(&rel)?;
        }
        if is_dir && is_same_or_descendant(&target, &source) {
            return Err(WorkspaceOpError::CannotMoveIntoSelf {
                source,
                destination: dest,
            });
        }
        if let Ok(link) = std::fs::read_link(&source) {
            let from = source.parent().unwrap_or(&canonical_root);
            if lexical_normalize(&from.join(&link)) != lexical_normalize(&target.join(&link)) {
                return Err(WorkspaceOpError::LinkWouldChangeTarget(source));
            }
        }
        let seen = entry_stamp(&dest);
        let repeated = !seen_dests.insert(collision_key(&dest));
        ops.push(TransferOp {
            source,
            dest,
            conflict: seen.is_some() || repeated,
            is_dir,
            seen,
        });
    }
    Ok(ops)
}

pub fn execute_move(
    ops: &[TransferOp],
    policy: ConflictChoice,
    trash_existing: &mut dyn FnMut(&Path) -> Result<(), String>,
) -> BatchOutcome<(PathBuf, PathBuf)> {
    let mut moved = Vec::new();
    let mut first_error = None;
    if policy == ConflictChoice::Cancel {
        return (moved, first_error);
    }
    for (index, op) in ops.iter().enumerate() {
        let result = commit_destination(ops, index, policy).and_then(|landing| {
            let Some((final_dest, replace)) = landing else {
                return Ok(None);
            };
            let move_to = |to: &Path| {
                remote_core::rename_noreplace(&op.source, to)
                    .map_err(|e| WorkspaceOpError::Io(format!("Could not move {}: {e}", op.source.display())))
            };
            if replace {
                replace_staged(
                    &final_dest,
                    move_to,
                    || trash_existing(&final_dest).map_err(WorkspaceOpError::Io),
                    |staged| remote_core::rename_noreplace(staged, &op.source),
                )?;
            } else {
                move_to(&final_dest)?;
            }
            Ok(Some(final_dest))
        });
        match result {
            Ok(Some(dest)) => moved.push((op.source.clone(), dest)),
            Ok(None) => {}
            Err(error) => {
                first_error.get_or_insert(error);
            }
        }
    }
    (moved, first_error)
}

fn remote_rel(path: &Path, root: &Path) -> Result<String, WorkspaceOpError> {
    relative_posix_path(path, root)
        .ok_or_else(|| WorkspaceOpError::OutsideProject(path.to_path_buf()))
}

fn remote_error(error: remote_core::SshError) -> WorkspaceOpError {
    WorkspaceOpError::Io(error.to_string())
}

/// `execute_move` on an SSH project: each item moves on the device, and a
/// replaced entry goes to the device's Trash.
pub fn execute_remote_move(
    sync: &remote_core::RemoteSync,
    root: &Path,
    ops: &[TransferOp],
    policy: ConflictChoice,
    local_trash: &remote_core::LocalTrash<'_>,
) -> BatchOutcome<(PathBuf, PathBuf)> {
    let mut moved = Vec::new();
    let mut first_error = None;
    if policy == ConflictChoice::Cancel {
        return (moved, first_error);
    }
    for (index, op) in ops.iter().enumerate() {
        let result = commit_destination(ops, index, policy).and_then(|landing| {
            let Some((final_dest, replace)) = landing else {
                return Ok(None);
            };
            sync.move_entry(
                &remote_rel(&op.source, root)?,
                &remote_rel(&final_dest, root)?,
                replace.then_some(local_trash),
            )
            .map_err(remote_error)?;
            Ok(Some(final_dest))
        });
        match result {
            Ok(Some(dest)) => moved.push((op.source.clone(), dest)),
            Ok(None) => {}
            Err(error) => {
                first_error.get_or_insert(error);
            }
        }
    }
    (moved, first_error)
}

/// `execute_copy_in` into an SSH project's mirror. A replaced entry goes to
/// the device's Trash first, then only what this batch created is uploaded:
/// other pending mirror changes wait for an explicit Save. The upload's
/// result (every current conflict, or its failure) comes back for the main
/// loop to apply; `None` when nothing was created.
pub fn execute_remote_copy_in(
    sync: &remote_core::RemoteSync,
    root: &Path,
    ops: &[TransferOp],
    policy: ConflictChoice,
    local_trash: &remote_core::LocalTrash<'_>,
) -> (BatchOutcome<PathBuf>, Option<Result<Vec<String>, String>>) {
    let mut created = Vec::new();
    let mut first_error = None;
    let mut skipped = Vec::new();
    if policy == ConflictChoice::Cancel {
        return ((created, first_error), None);
    }
    for (index, op) in ops.iter().enumerate() {
        let copied = commit_destination(ops, index, policy).and_then(|landing| {
            let Some((final_dest, replace)) = landing else {
                return Ok(None);
            };
            if let Some(large) = first_unsyncable_file(&op.source) {
                return Err(WorkspaceOpError::Io(format!(
                    "{} is 50 MB or larger, and an SSH project only syncs smaller files, so {} was not copied.",
                    large.display(),
                    op.source.display()
                )));
            }
            // Each write holds a ticket; the device's Trash step commits to
            // the mirror, which waits for every ticket to drain.
            let ticket = remote_core::MirrorWrites::shared().ticket();
            if !replace {
                skipped.extend(copy_entry_recursive(&op.source, &final_dest)?);
                return Ok(std::fs::symlink_metadata(&final_dest).is_ok().then_some(final_dest));
            }
            let rel = remote_rel(&final_dest, root)?;
            replace_staged(
                &final_dest,
                |staged| {
                    let copied = copy_complete(&op.source, staged);
                    drop(ticket);
                    copied
                },
                || sync.trash_replaced_entry(&rel, local_trash).map_err(remote_error),
                remove_entry,
            )?;
            Ok(Some(final_dest))
        });
        match copied {
            Ok(Some(dest)) => created.push(dest),
            Ok(None) => {}
            Err(error) => {
                first_error.get_or_insert(error);
            }
        }
    }
    if let Some(partial) = skipped_entries_error(&skipped) {
        first_error.get_or_insert(partial);
    }
    if created.is_empty() {
        return ((created, first_error), None);
    }
    let (mut files, mut folders) = (Vec::new(), Vec::new());
    let mut pending = created.clone();
    while let Some(path) = pending.pop() {
        let rel = match remote_rel(&path, root) {
            Ok(rel) => rel,
            Err(error) => {
                first_error.get_or_insert(error);
                continue;
            }
        };
        if !std::fs::symlink_metadata(&path).is_ok_and(|meta| meta.is_dir()) {
            files.push(rel);
            continue;
        }
        folders.push(rel);
        if let Ok(entries) = std::fs::read_dir(&path) {
            pending.extend(
                entries
                    .flatten()
                    .filter(|e| !is_sync_excluded(e))
                    .map(|entry| entry.path()),
            );
        }
    }
    // The upload makes the folders above each file; only an empty one needs a
    // request of its own.
    let parents: HashSet<&Path> =
        files.iter().chain(&folders).filter_map(|rel| Path::new(rel).parent()).collect();
    for folder in folders.iter().filter(|folder| !parents.contains(Path::new(folder))) {
        if let Err(error) = sync.push_directory(folder) {
            first_error.get_or_insert(remote_error(error));
        }
    }
    let pushed = sync
        .push_paths(&files)
        .map(|report| report.conflicts)
        .map_err(|e| e.to_string());
    ((created, first_error), Some(pushed))
}

/// A copied entry an SSH project never syncs (`.git`, `.DS_Store`, …): it
/// stays in the mirror and is neither uploaded nor size-checked.
fn is_sync_excluded(entry: &std::fs::DirEntry) -> bool {
    entry
        .file_name()
        .to_str()
        .is_some_and(remote_core::RemoteSyncRules::is_excluded)
}

/// The first file under `from` (itself, or inside a folder, followed like
/// `copy_entry_recursive` does) an SSH project cannot upload for its size.
fn first_unsyncable_file(from: &Path) -> Option<PathBuf> {
    let meta = std::fs::symlink_metadata(from).ok()?;
    if meta.is_dir() {
        return std::fs::read_dir(from)
            .ok()?
            .flatten()
            .filter(|entry| !is_sync_excluded(entry))
            .find_map(|entry| first_unsyncable_file(&entry.path()));
    }
    let len = std::fs::metadata(from).ok().filter(|m| m.is_file())?.len();
    (len >= remote_core::RemoteSyncRules::MAXIMUM_FILE_SIZE).then(|| from.to_path_buf())
}

/// Copies `from` to `to`, a folder with everything in it, and returns what
/// it left out: a link to a folder (never followed, so a cycle cannot run
/// away), anything that is neither a file nor a folder (a pipe would
/// block the copy), and a name the disk cannot tell from one already copied. The caller reports those, so a partial copy never
/// looks complete.
pub fn copy_entry_recursive(from: &Path, to: &Path) -> Result<Vec<PathBuf>, WorkspaceOpError> {
    copy_entry_with(from, to, &|from, to| std::fs::copy(from, to))
}

/// Copies one file, as `std::fs::copy` does.
type CopyFile<'a> = &'a dyn Fn(&Path, &Path) -> std::io::Result<u64>;

fn copy_entry_with(from: &Path, to: &Path, copy_file: CopyFile) -> Result<Vec<PathBuf>, WorkspaceOpError> {
    fn walk(
        from: &Path,
        to: &Path,
        copy_file: CopyFile,
        depth: usize,
        skipped: &mut Vec<PathBuf>,
    ) -> Result<(), WorkspaceOpError> {
        if depth > 64 {
            return Err(WorkspaceOpError::Io(
                "Folder nesting depth limit exceeded while copying.".into(),
            ));
        }
        let meta = std::fs::symlink_metadata(from)
            .map_err(|e| WorkspaceOpError::Io(format!("Could not read {}: {e}", from.display())))?;
        // The new folder starts empty, so a name already in it is a sibling
        // this disk cannot tell apart (`A.tex` and `a.tex` on Windows).
        if depth > 0 && std::fs::symlink_metadata(to).is_ok() {
            skipped.push(from.to_path_buf());
            return Ok(());
        }
        if meta.is_dir() {
            std::fs::create_dir_all(to)
                .map_err(|e| WorkspaceOpError::Io(format!("Could not create {}: {e}", to.display())))?;
            for entry in std::fs::read_dir(from)
                .map_err(|e| WorkspaceOpError::Io(format!("Could not list {}: {e}", from.display())))?
            {
                let entry = entry.map_err(|e| WorkspaceOpError::Io(e.to_string()))?;
                // A save during the copy writes this file, then renames it:
                // it can be gone before it is read.
                if entry.file_name().to_str().is_some_and(|name| name.starts_with(".pitex-") && name.ends_with(".tmp")) {
                    continue;
                }
                walk(&entry.path(), &to.join(entry.file_name()), copy_file, depth + 1, skipped)?;
            }
            return Ok(());
        }
        // A link to a file copies the file.
        let target_meta = std::fs::metadata(from)
            .map_err(|e| WorkspaceOpError::Io(format!("Could not resolve {}: {e}", from.display())))?;
        if !target_meta.is_file() {
            skipped.push(from.to_path_buf());
            return Ok(());
        }
        if let Some(parent) = to.parent() {
            std::fs::create_dir_all(parent).map_err(|e| WorkspaceOpError::Io(e.to_string()))?;
        }
        copy_file(from, to)
            .map_err(|e| WorkspaceOpError::Io(format!("Could not copy {}: {e}", from.display())))?;
        Ok(())
    }
    let mut skipped = Vec::new();
    walk(from, to, copy_file, 0, &mut skipped)?;
    Ok(skipped)
}

/// A copy that leaves nothing out, or none: what a Replace stages, since
/// a partial item must not displace a whole one.
fn copy_complete(from: &Path, to: &Path) -> Result<(), WorkspaceOpError> {
    let result = copy_entry_recursive(from, to)
        .and_then(|skipped| skipped_entries_error(&skipped).map_or(Ok(()), Err));
    if let Err(error) = &result {
        remove_entry(to).map_err(|e| WorkspaceOpError::Io(format!(
            "{error} Could not remove the partial copy at {} ({e}).", to.display()
        )))?;
    }
    result
}

/// The partial outcome of copies that left `skipped` out, if any.
pub fn skipped_entries_error(skipped: &[PathBuf]) -> Option<WorkspaceOpError> {
    if skipped.is_empty() {
        return None;
    }
    let names: Vec<String> = skipped.iter().map(|p| p.display().to_string()).collect();
    Some(WorkspaceOpError::Io(format!(
        "The copy is incomplete: Pitex does not copy folder links, special files or names that differ only in letter case on this disk, so it left out {}. Copy what a link points to, or rename the file, instead.",
        names.join(", ")
    )))
}

pub fn create_new_file(parent_dir: &Path, name: &str, project_root: &Path) -> Result<PathBuf, WorkspaceOpError> {
    let valid = validate_entry_name(name)?;
    let target_dir = ensure_dir_within_root(parent_dir, project_root)?;
    let path = ensure_within_root(&target_dir.join(&valid), project_root)?;
    if let Some(rel) = relative_posix_path(&path, project_root) {
        ensure_project_key(&rel)?;
    }
    if std::fs::symlink_metadata(&path).is_ok() {
        return Err(WorkspaceOpError::AlreadyExists(path));
    }
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
        .map_err(|e| WorkspaceOpError::Io(format!("Could not create {}: {e}", path.display())))?;
    Ok(path)
}

pub fn create_new_folder(parent_dir: &Path, name: &str, project_root: &Path) -> Result<PathBuf, WorkspaceOpError> {
    let valid = validate_entry_name(name)?;
    let target_dir = ensure_dir_within_root(parent_dir, project_root)?;
    let path = ensure_within_root(&target_dir.join(&valid), project_root)?;
    if let Some(rel) = relative_posix_path(&path, project_root) {
        ensure_project_key(&rel)?;
    }
    if std::fs::symlink_metadata(&path).is_ok() {
        return Err(WorkspaceOpError::AlreadyExists(path));
    }
    std::fs::create_dir(&path)
        .map_err(|e| WorkspaceOpError::Io(format!("Could not create folder {}: {e}", path.display())))?;
    Ok(path)
}

pub(crate) fn is_same_filesystem_entry(a: &Path, b: &Path) -> bool {
    matches!(
        (build_core::file_identity(a), build_core::file_identity(b)),
        (Ok(Some((ia, _))), Ok(Some((ib, _)))) if ia == ib
    )
}

/// True when `dest` reaches the entry at `src` only by another spelling of
/// its name (a case-insensitive volume): its folder does not list `dest`'s
/// name. A second directory entry for one file (a hard link) is listed, and
/// renaming onto it would leave both names and drop one tab's draft.
fn is_respelling(src: &Path, dest: &Path) -> bool {
    let (Some(parent), Some(name)) = (dest.parent(), dest.file_name()) else {
        return false;
    };
    is_same_filesystem_entry(src, dest)
        && std::fs::read_dir(parent).is_ok_and(|entries| {
            !entries.flatten().any(|entry| entry.file_name() == name)
        })
}

/// Two-step exclusive case-only rename so casefold/FAT/SMB volumes never
/// no-op and never clobber a concurrent destination (R14L-52 / R14W-26).
fn rename_case(from: &Path, to: &Path) -> std::io::Result<()> {
    let temporary = from.with_file_name(format!(".pitex-case-{}.tmp", crate::model::uuid_v4()));
    remote_core::rename_noreplace(from, &temporary)?;
    if let Err(error) = remote_core::rename_noreplace(&temporary, to) {
        if let Err(restore) = remote_core::rename_noreplace(&temporary, from) {
            return Err(std::io::Error::new(
                error.kind(),
                format!(
                    "{error}. Could not restore {} ({restore}). Recover the original at {}.",
                    from.display(),
                    temporary.display()
                ),
            ));
        }
        return Err(error);
    }
    Ok(())
}

pub fn rename_entry(source: &Path, new_name: &str, project_root: &Path) -> Result<PathBuf, WorkspaceOpError> {
    let valid = validate_entry_name(new_name)?;
    let src = ensure_within_root(source, project_root)?;
    if std::fs::symlink_metadata(&src).is_err() {
        return Err(WorkspaceOpError::NotFound(src));
    }
    let Some(parent) = src.parent() else {
        return Err(WorkspaceOpError::OutsideProject(src));
    };
    let dest = ensure_within_root(&parent.join(&valid), project_root)?;
    if lexical_normalize(&src) == lexical_normalize(&dest) {
        return Ok(dest);
    }
    if let Some(rel) = relative_posix_path(&dest, project_root) {
        ensure_project_key(&rel)?;
    }
    let result = if is_respelling(&src, &dest) {
        rename_case(&src, &dest)
    } else {
        remote_core::rename_noreplace(&src, &dest)
    };
    result.map_err(|e| {
        if e.kind() == std::io::ErrorKind::AlreadyExists {
            WorkspaceOpError::AlreadyExists(dest.clone())
        } else {
            WorkspaceOpError::Io(format!("Could not rename {}: {e}", src.display()))
        }
    })?;
    Ok(dest)
}

/// Duplicates a file or directory beside itself using a non-colliding copy
/// name, each file with `copy_file`. The duplicate comes back with what it
/// left out, if anything.
pub fn duplicate_entry(
    source: &Path,
    project_root: &Path,
    copy_file: CopyFile,
) -> Result<(PathBuf, Option<WorkspaceOpError>), WorkspaceOpError> {
    let src = ensure_within_root(source, project_root)?;
    let meta = std::fs::symlink_metadata(&src).map_err(|_| WorkspaceOpError::NotFound(src.clone()))?;
    let Some(parent) = src.parent() else {
        return Err(WorkspaceOpError::OutsideProject(src));
    };
    let name = src
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "item".to_string());
    let dest = next_available_copy_name(parent, &name, meta.is_dir());
    let skipped = copy_entry_with(&src, &dest, copy_file)?;
    Ok((dest, skipped_entries_error(&skipped)))
}

// ─── Drag file into editor → LaTeX insertion ────────────────────────────────

fn is_figure_extension(ext: &str) -> bool {
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "png" | "jpg" | "jpeg" | "pdf" | "eps" | "svg" | "gif" | "tif" | "tiff" | "bmp" | "webp"
    )
}

fn is_markdown_path(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("md") || e.eq_ignore_ascii_case("markdown"))
}

fn document_uses_biblatex(text: &str) -> bool {
    text.contains("\\addbibresource")
        || text.contains("{biblatex}")
        || text.contains(",biblatex}")
        || text.contains("{biblatex,")
}

fn document_prefers_include(text: &str) -> bool {
    text.contains("\\include{") && !text.contains("\\input{")
}

fn document_is_subfile(text: &str) -> bool {
    text.contains("{subfiles}")
}

/// Computes the LaTeX (or Markdown) insertion text when dropping one or more
/// workspace files into the active editor buffer.
/// The directory editor snippets are relative to: a Markdown or subfile
/// document's own folder, else the build target's.
pub fn drop_base_dir(active_doc: &Path, build_root_dir: &Path, active_doc_text: &str) -> PathBuf {
    let norm_active = lexical_normalize(&active_doc.canonicalize().unwrap_or_else(|_| active_doc.to_path_buf()));
    match norm_active.parent() {
        Some(parent) if is_markdown_path(&norm_active) || document_is_subfile(active_doc_text) => parent.to_path_buf(),
        _ => build_root_dir.to_path_buf(),
    }
}

/// Name for an image pasted into the editor: the first `pasted-N.png` not
/// in `existing` (compared case-insensitively). Mirrors Swift
/// `WorkspacePathRules.pastedImageName`.
pub fn pasted_image_name(existing: &HashSet<String>) -> String {
    let taken: HashSet<String> = existing.iter().map(|name| name.to_lowercase()).collect();
    (1..).map(|n| format!("pasted-{n}.png")).find(|name| !taken.contains(name)).unwrap()
}

/// Whether TeX reads `name` as written in a command's argument: `%` starts
/// a comment, `#` is a parameter, a brace ends or opens a group and `\` a
/// command. `lost` holds what this command cannot read either, as
/// `file_command` lists it.
fn is_tex_argument(name: &str, lost: &str) -> bool {
    !name.contains(['%', '#', '{', '}', '\\', '\n', '\r']) && !name.contains(|c| lost.contains(c))
}

/// Decodes TeX underscore escapes (`\_` and `\string_`) in a path argument.
/// Returns `None` if `raw` contains any other backslash/macro sequence so
/// callers never rewrite paths with unknown macros. Also returns the escape
/// sequence used (if any) so rewrites preserve it.
fn decode_tex_underscores(raw: &str) -> Option<(String, Option<&'static str>)> {
    if !raw.contains('\\') {
        return Some((raw.to_string(), None));
    }
    let mut out = String::with_capacity(raw.len());
    let mut style: Option<&'static str> = None;
    let mut rest = raw;
    while let Some(slash) = rest.find('\\') {
        out.push_str(&rest[..slash]);
        let after = &rest[slash + 1..];
        if let Some(tail) = after.strip_prefix('_') {
            out.push('_');
            if style.is_none() {
                style = Some("\\_");
            }
            rest = tail;
        } else if let Some(after_string) = after.strip_prefix("string") {
            let trimmed = after_string.trim_start_matches([' ', '\t']);
            if let Some(tail) = trimmed.strip_prefix('_') {
                out.push('_');
                style = Some("\\string_");
                rest = tail;
            } else {
                return None;
            }
        } else {
            return None;
        }
    }
    out.push_str(rest);
    Some((out, style))
}

/// Byte offset of the first `\` or `#` in `s` that is not a TeX underscore
/// escape (`\_` or `\string_`).
fn next_macro_stop(s: &str) -> Option<usize> {
    let mut i = 0;
    while let Some(rel) = s[i..].find(['\\', '#']) {
        let pos = i + rel;
        if s.as_bytes()[pos] == b'\\' {
            let after = &s[pos + 1..];
            if after.starts_with('_') {
                i = pos + 2;
                continue;
            }
            if let Some(after_string) = after.strip_prefix("string") {
                let trimmed = after_string.trim_start_matches([' ', '\t']);
                if trimmed.starts_with('_') {
                    i = pos + 1 + "string".len() + (after_string.len() - trimmed.len()) + 1;
                    continue;
                }
            }
        }
        return Some(pos);
    }
    None
}

/// `rel` as a Markdown link destination: a space ends a bare one and a
/// parenthesis may close it, so such a name goes inside `<…>`, where `<`,
/// `>` and `\` are escaped.
fn markdown_destination(rel: &str) -> String {
    if !rel.contains(|c: char| c.is_whitespace() || "()<>".contains(c)) {
        return rel.to_string();
    }
    let mut destination = String::from("<");
    for c in rel.chars() {
        if matches!(c, '<' | '>' | '\\') {
            destination.push('\\');
        }
        destination.push(c);
    }
    destination.push('>');
    destination
}

/// The text a drop of `dropped_paths` inserts into the active document, and
/// the dropped files left out because TeX cannot read their names in a
/// command's argument.
pub fn latex_insertion_for_drop(
    dropped_paths: &[PathBuf],
    active_doc: &Path,
    build_root_dir: &Path,
    active_doc_text: &str,
) -> (Option<String>, Vec<PathBuf>) {
    let norm_active = lexical_normalize(
        &active_doc
            .canonicalize()
            .unwrap_or_else(|_| active_doc.to_path_buf()),
    );
    let active_is_md = is_markdown_path(&norm_active);
    let base_dir = &drop_base_dir(active_doc, build_root_dir, active_doc_text);
    let use_biblatex = document_uses_biblatex(active_doc_text);
    let prefer_include = document_prefers_include(active_doc_text);

    let mut lines = Vec::new();
    let mut unwritable = Vec::new();
    for raw in dropped_paths {
        if raw.is_dir() {
            continue;
        }
        if lexical_normalize(&raw.canonicalize().unwrap_or_else(|_| raw.to_path_buf())) == norm_active {
            continue;
        }
        let norm_drop = lexical_normalize(raw);
        let Some(rel) = relative_path_between(base_dir, &norm_drop) else {
            continue;
        };
        let ext = norm_drop
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("");
        if active_is_md {
            let name = norm_drop
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| rel.clone());
            let destination = markdown_destination(&rel);
            if is_figure_extension(ext) {
                let stem = norm_drop
                    .file_stem()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or(name);
                lines.push(format!("![{stem}]({destination})"));
            } else {
                lines.push(format!("[{name}]({destination})"));
            }
            continue;
        }
        // BibTeX splits the names at a comma and drops a space.
        let lost = if ext.eq_ignore_ascii_case("bib") && !use_biblatex { ", " } else { "" };
        if !is_tex_argument(&rel, lost) {
            unwritable.push(raw.clone());
            continue;
        }
        if ext.eq_ignore_ascii_case("tex") {
            let target = strip_extension_ci(&rel, "tex");
            let cmd = if prefer_include { "\\include" } else { "\\input" };
            lines.push(format!("{cmd}{{{target}}}"));
        } else if ext.eq_ignore_ascii_case("bib") {
            if use_biblatex {
                lines.push(format!("\\addbibresource{{{rel}}}"));
            } else {
                let target = strip_extension_ci(&rel, "bib");
                lines.push(format!("\\bibliography{{{target}}}"));
            }
        } else if is_figure_extension(ext) {
            lines.push(format!("\\includegraphics{{{rel}}}"));
        } else {
            lines.push(format!("\\input{{{rel}}}"));
        }
    }
    let text = (!lines.is_empty()).then(|| lines.join(tex_domain::line_end::line_break(active_doc_text)));
    (text, unwritable)
}

fn strip_extension_ci<'a>(path: &'a str, ext: &str) -> &'a str {
    let suffix_len = ext.len() + 1;
    if path.len() > suffix_len
        && path.as_bytes()[path.len() - suffix_len] == b'.'
        && path[path.len() - ext.len()..].eq_ignore_ascii_case(ext)
    {
        &path[..path.len() - suffix_len]
    } else {
        path
    }
}

// ─── Comment-aware LaTeX reference updates on rename/move ───────────────────

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileReferenceUpdate {
    pub file: PathBuf,
    pub replacements: usize,
    /// The text the update was planned from: applied only while the file
    /// still holds it.
    pub original_text: String,
    pub updated_text: String,
}

/// Comments, verbatim environments and inline literal arguments: text TeX
/// never runs, so a reference there is printed and stays as written.
fn excluded_byte_ranges(text: &str) -> Vec<(usize, usize)> {
    language_core::inert_ranges(text)
        .into_iter()
        .map(|r| (r.start, r.end))
        .collect()
}

fn is_excluded(offset: usize, ranges: &[(usize, usize)]) -> bool {
    ranges.iter().any(|&(s, e)| offset >= s && offset < e)
}

const IMG_EXTS: &[&str] = &[
    "pdf", "png", "jpg", "jpeg", "eps", "svg", "gif", "tif", "tiff", "bmp", "webp",
];

/// What the command `name` reads as a file: the extensions it adds, the
/// characters it cannot read on top of `is_tex_argument`'s (a comma splits a
/// list; BibTeX, `\usepackage`, fancyvrb, csvsimple and `\addplot file` lose
/// a space; csvsimple's ready-made tables read the name as a pgfkeys value),
/// and whether it looks in the `\graphicspath` folders. The Swift twin is
/// `TeXReferenceUpdater.commands`: keep the two lists equal.
fn file_command(name: &str) -> Option<(&'static [&'static str], &'static str, bool)> {
    Some(match name {
        "input" | "include" | "subfile" | "subfileinclude" | "includestandalone" | "InputIfFileExists" | "IfFileExists"
        | "loadglsentries" | "externaldocument" => (&["tex"], "", false),
        "includeonly" => (&["tex"], ",", false),
        "includegraphics" | "addplot graphics" => (IMG_EXTS, "", true),
        "includepdf" => (&["pdf"], ",", true),
        "includesvg" => (&["svg"], "", true),
        "lstinputlisting" | "verbatiminput" | "inputminted" | "DTLloaddb" | "addplot table" | "pgfplotstableread"
        | "pgfplotstabletypeset" => (&[], "", false),
        "VerbatimInput" | "BVerbatimInput" | "LVerbatimInput" | "addplot file" | "csvreader" => (&[], " ", false),
        "csvautotabular" | "csvautolongtable" | "csvautobooktabular" | "csvautobooklongtable"
        | "csvautotabularray" | "csvautolongtabularray" => (&[], " ,=", false),
        "bibliography" => (&["bib"], ", ", false),
        "addbibresource" => (&["bib"], "", false),
        "bibliographystyle" => (&["bst"], " ", false),
        "usepackage" | "RequirePackage" | "RequirePackageWithOptions" => (&["sty"], ", ", false),
        "documentclass" | "LoadClass" | "LoadClassWithOptions" => (&["cls"], "", false),
        _ => return None,
    })
}

/// A file's name written in a source.
struct FileName {
    /// Where its command starts.
    at: usize,
    range: std::ops::Range<usize>,
    exts: &'static [&'static str],
    lost: &'static str,
    graphics: bool,
    /// A source that names files itself: a chapter, or a local class or style.
    source: bool,
    /// `\input name`, without braces.
    bare: bool,
    /// Looked up in an `\import`'s folder first. The others open the name as written.
    imports: bool,
}

/// A comment consumes its line ending. A blank line begins a paragraph,
/// so the next word no longer belongs to this input.
fn input_argument_start(text: &str, at: usize) -> usize {
    let mut rest = &text[at..];
    let mut next_line = false;
    loop {
        rest = rest.trim_start_matches([' ', '\t']);
        if rest.starts_with('%') {
            rest = &rest[rest.find(['\r', '\n']).unwrap_or(rest.len())..];
        } else if next_line {
            break;
        }
        let Some(line) = rest.strip_prefix("\r\n").or_else(|| rest.strip_prefix(['\r', '\n'])) else {
            break;
        };
        rest = line;
        next_line = true;
    }
    text.len() - rest.len()
}

/// The names `file_command`'s commands read in the text TeX runs, past their
/// star, options and Beamer overlay. `\input` may go without braces.
fn file_names(text: &str) -> Vec<FileName> {
    let source = language_core::blank_inert(text);
    let bytes = source.as_bytes();
    let run = |mut i: usize, of: fn(&u8) -> bool| {
        while bytes.get(i).is_some_and(of) {
            i += 1;
        }
        i
    };
    let blanks = |i: usize| run(i, u8::is_ascii_whitespace);
    let letters = |i: usize| run(i, u8::is_ascii_alphabetic);
    // The `close` of the argument that opens at `at`: the first one outside
    // inner braces, as TeX reads `[alt={a [b] c}]`.
    let closing = |at: usize, open: u8, close: u8| -> Option<usize> {
        if bytes.get(at) != Some(&open) {
            return None;
        }
        let (mut i, mut depth) = (at + 1, 0usize);
        while let Some(&byte) = bytes.get(i) {
            match byte {
                _ if byte == close && depth == 0 => return Some(i),
                b'\\' => i += 1,
                b'{' => depth += 1,
                b'}' => depth = depth.checked_sub(1)?,
                _ => {}
            }
            i += 1;
        }
        None
    };
    let options = |mut i: usize| {
        while let Some(end) = closing(blanks(i), b'[', b']') {
            i = end + 1;
        }
        i
    };
    let mut names = Vec::new();
    let mut i = 0;
    while let Some(found) = bytes[i..].iter().position(|b| *b == b'\\') {
        let at = i + found;
        let end = letters(at + 1);
        // Past a control symbol's character, or the command's name: its options may hold commands too.
        i = end.max((at + 2).min(bytes.len()));
        let mut command = &source[at + 1..end];
        let mut after = end;
        if command == "begin" {
            let env_start = blanks(after);
            if let Some(env_end) = closing(env_start, b'{', b'}') {
                if source[env_start + 1..env_end].trim() == "overpic" {
                    let arg_start = blanks(options(env_end + 1));
                    if let Some(arg_end) = closing(arg_start, b'{', b'}') {
                        let raw = &source[arg_start + 1..arg_end];
                        let name = raw.trim();
                        if !name.is_empty() && decode_tex_underscores(name).is_some() {
                            let lead = raw.len() - raw.trim_start().len();
                            let start = arg_start + 1 + lead;
                            names.push(FileName {
                                at,
                                range: start..start + name.len(),
                                exts: IMG_EXTS,
                                lost: "",
                                graphics: true,
                                source: false,
                                bare: false,
                                imports: true,
                            });
                        }
                    }
                }
            }
            continue;
        }
        if matches!(command, "tcbinputlisting" | "csvloop") {
            let (wanted_key, lost) = if command == "tcbinputlisting" { ("listing file", ",") } else { ("file", " ,=") };
            let arg_start = blanks(options(run(after, |b| *b == b'*')));
            if let Some(arg_end) = closing(arg_start, b'{', b'}') {
                let mut entry_start = arg_start + 1;
                let mut cursor = entry_start;
                let mut depth = 0usize;
                while cursor <= arg_end {
                    if cursor < arg_end {
                        match bytes[cursor] {
                            b'\\' => { cursor = (cursor + 2).min(arg_end); continue; }
                            b'{' => { depth += 1; cursor += 1; continue; }
                            b'}' => { depth = depth.saturating_sub(1); cursor += 1; continue; }
                            _ => {}
                        }
                    }
                    if cursor == arg_end || (depth == 0 && bytes[cursor] == b',') {
                        let mut eq = None;
                        let (mut k, mut d) = (entry_start, 0usize);
                        while k < cursor && eq.is_none() {
                            match bytes[k] {
                                b'\\' => { k = (k + 2).min(cursor); continue; }
                                b'{' => d += 1,
                                b'}' => d = d.saturating_sub(1),
                                b'=' if d == 0 => eq = Some(k),
                                _ => {}
                            }
                            k += 1;
                        }
                        if let Some(eq) = eq {
                            if source[entry_start..eq].trim() == wanted_key {
                                let raw_val = &source[eq + 1..cursor];
                                let lead = raw_val.len() - raw_val.trim_start().len();
                                let mut val_start = eq + 1 + lead;
                                let mut val_end = val_start + raw_val.trim().len();
                                if val_end >= val_start + 2
                                    && ((bytes[val_start] == b'{' && bytes[val_end - 1] == b'}')
                                        || (bytes[val_start] == b'"' && bytes[val_end - 1] == b'"'))
                                {
                                    val_start += 1;
                                    val_end -= 1;
                                }
                                let name = source[val_start..val_end].trim();
                                if !name.is_empty() && decode_tex_underscores(name).is_some() {
                                    let inner_lead = source[val_start..val_end].len() - source[val_start..val_end].trim_start().len();
                                    let s = val_start + inner_lead;
                                    names.push(FileName {
                                        at,
                                        range: s..s + name.len(),
                                        exts: &[],
                                        lost,
                                        graphics: false,
                                        source: false,
                                        bare: false,
                                        imports: false,
                                    });
                                }
                            }
                        }
                        entry_start = cursor + 1;
                    }
                    cursor += 1;
                }
            }
            continue;
        }
        let plot;
        if command == "addplot" {
            // `\addplot3+[…] table[…] {data.dat}`: the word says what is read.
            after = blanks(run(after, |b| *b == b'3'));
            after = blanks(options(run(after, |b| *b == b'+')));
            let word = after;
            after = letters(word);
            plot = format!("addplot {}", &source[word..after]);
            command = &plot;
        }
        let Some((exts, lost, graphics)) = file_command(command) else { continue };
        after = options(run(after, |b| *b == b'*'));
        if command == "includegraphics" && bytes.get(blanks(after)) == Some(&b'<') {
            // Beamer's `\includegraphics<2->[…]{…}`.
            let overlay = blanks(after);
            let Some(end) = source[overlay..].find('>') else { continue };
            after = options(overlay + end + 1);
        }
        if matches!(command, "inputminted" | "DTLloaddb") {
            let Some(language) = closing(blanks(after), b'{', b'}') else { continue };
            after = language + 1;
        }
        let start = if command == "input" { input_argument_start(text, after) } else { blanks(after) };
        let group = closing(start, b'{', b'}');
        let argument = match group {
            Some(end) => start + 1..end,
            None if command == "input" => {
                let (mut end, mut quoted) = (start, false);
                while let Some(&byte) = bytes.get(end) {
                    match byte {
                        b'"' => quoted = !quoted,
                        b' ' | b'\t' if quoted => {}
                        b'\\' | b'{' | b'}' => break,
                        _ if byte.is_ascii_whitespace() => break,
                        _ => {}
                    }
                    end += 1;
                }
                // A comment can join the prefix to a suffix on the next
                // line. Never rewrite just the literal part of a name.
                let next = if text.as_bytes().get(end) == Some(&b'%') {
                    input_argument_start(text, end)
                } else {
                    end
                };
                match bytes.get(next) {
                    Some(b'\\') => {
                        let control = &source[next + 1..letters(next + 1)];
                        if !matches!(control, "relax" | "par" | "end" | "input") {
                            continue;
                        }
                    }
                    Some(b'{' | b'}') | None => {}
                    Some(b) if b.is_ascii_whitespace() => {}
                    _ => continue,
                }
                start..end
            }
            None => continue,
        };
        let mut start = argument.start;
        for part in source[argument].split(|c| c == ',' && lost.contains(',')) {
            let name = part.trim_matches(|c: char| c.is_ascii_whitespace());
            // A name with a macro in it is only known after expansion.
            if !name.is_empty() && decode_tex_underscores(name).is_some() {
                let start = start + (part.len() - part.trim_start_matches(|c: char| c.is_ascii_whitespace()).len());
                names.push(FileName {
                    at,
                    range: start..start + name.len(),
                    exts,
                    lost,
                    graphics,
                    source: matches!(
                        command,
                        "input" | "include" | "subfile" | "subfileinclude" | "includestandalone" | "InputIfFileExists" | "loadglsentries"
                            | "usepackage" | "RequirePackage" | "RequirePackageWithOptions" | "documentclass" | "LoadClass" | "LoadClassWithOptions"
                    ),
                    bare: group.is_none(),
                    imports: group.is_some()
                        && matches!(
                            command,
                            "input" | "include" | "subfile" | "subfileinclude" | "includestandalone" | "InputIfFileExists" | "IfFileExists"
                                | "loadglsentries" | "includegraphics" | "addplot graphics" | "includepdf"
                                | "lstinputlisting" | "verbatiminput"
                        ),
                });
            }
            start += part.len() + 1;
        }
    }
    names
}

/// `{fig.v1}.pdf`, which keeps a dotted figure name whole: the name in the
/// braces and the extension after them.
fn braced_stem(name: &str) -> Option<(&str, &str)> {
    let (stem, rest) = name.strip_prefix('{')?.split_once('}')?;
    (!stem.contains('{') && !rest.contains(['{', '}']) && (rest.is_empty() || rest.starts_with('.'))).then_some((stem, rest))
}

/// What is left of `path` below `ancestor` (nothing when they are one entry),
/// comparing names as this platform's file systems do (R12W-13).
fn path_below(path: &Path, ancestor: &Path) -> Option<PathBuf> {
    if let Ok(tail) = path.strip_prefix(ancestor) {
        return Some(tail.to_path_buf());
    }
    #[cfg(windows)]
    {
        let mut rest = path.components();
        let prefix: PathBuf = rest.by_ref().take(ancestor.components().count()).collect();
        if windows_name_alias(&prefix, ancestor) {
            return Some(rest.as_path().to_path_buf());
        }
    }
    None
}

#[cfg(any(windows, test))]
fn probe_fallback_case_insensitivity(
    entry_probes: impl IntoIterator<Item = Option<bool>>,
    volume_case_sensitive_flag: Option<bool>,
) -> bool {
    // Skip unreadable/non-ASCII entries (`None`) rather than short-circuiting
    // with `false`; fall back to volume flags when no entry could prove case
    // sensitivity (R14W-27).
    for probe in entry_probes {
        if let Some(result) = probe {
            return result;
        }
    }
    volume_case_sensitive_flag.is_some_and(|cs| !cs)
}

#[cfg(windows)]
fn windows_name_alias(candidate: &Path, original: &Path) -> bool {
    use std::os::windows::{ffi::OsStrExt, fs::OpenOptionsExt, io::AsRawHandle};
    use windows_sys::Win32::{
        Globalization::{CompareStringOrdinal, CSTR_EQUAL},
        Storage::FileSystem::{
            FileCaseSensitiveInfo, GetFileInformationByHandleEx, GetVolumeInformationByHandleW,
            FILE_CASE_SENSITIVE_INFO, FILE_FLAG_BACKUP_SEMANTICS, FILE_SHARE_DELETE,
            FILE_SHARE_READ, FILE_SHARE_WRITE,
        },
        System::SystemServices::{FILE_CASE_SENSITIVE_SEARCH, FILE_CS_FLAG_CASE_SENSITIVE_DIR},
    };
    let a: Vec<u16> = candidate.as_os_str().encode_wide().collect();
    let b: Vec<u16> = original.as_os_str().encode_wide().collect();
    if unsafe { CompareStringOrdinal(a.as_ptr(), a.len() as i32, b.as_ptr(), b.len() as i32, 1) } != CSTR_EQUAL {
        return false;
    }
    match (build_core::file_identity(candidate), build_core::file_identity(original)) {
        (Ok(Some(a)), Ok(Some(b))) => return a == b,
        (Ok(None), Ok(None)) => {}
        _ => return false,
    }
    // The rename removed the old name. Both spellings must have reached
    // the same parent, and that parent must ignore case.
    let (Some(parent), Some(other)) = (original.parent(), candidate.parent()) else { return false };
    if parent != other && !is_same_filesystem_entry(parent, other) {
        return false;
    }
    let Ok(dir) = std::fs::File::options()
        .access_mode(0)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(parent)
    else {
        return false;
    };
    let mut info = FILE_CASE_SENSITIVE_INFO::default();
    let ok = unsafe {
        GetFileInformationByHandleEx(
            dir.as_raw_handle().cast(), FileCaseSensitiveInfo,
            std::ptr::addr_of_mut!(info).cast(), std::mem::size_of_val(&info) as u32,
        )
    };
    if ok != 0 {
        return info.Flags & FILE_CS_FLAG_CASE_SENSITIVE_DIR == 0;
    }
    // Older file systems (FAT32, exFAT, ReFS, SMB/NAS) may lack
    // FileCaseSensitiveInfo. Probe readable ASCII siblings first (skipping
    // unreadable/locked entries), then fall back to volume flags.
    let probes: Vec<Option<bool>> = std::fs::read_dir(parent)
        .map(|entries| {
            entries
                .flatten()
                .map(|entry| {
                    let name = entry.file_name().into_string().ok()?;
                    let alternate = if name.bytes().any(|b| b.is_ascii_lowercase()) {
                        name.to_ascii_uppercase()
                    } else {
                        name.to_ascii_lowercase()
                    };
                    if name == alternate {
                        return None;
                    }
                    let entry_path = entry.path();
                    let Ok(Some((id_a, _))) = build_core::file_identity(&entry_path) else {
                        return None;
                    };
                    let alt_path = parent.join(&alternate);
                    match build_core::file_identity(&alt_path) {
                        Ok(Some((id_b, _))) if id_a == id_b => {
                            let distinct_hardlink = std::fs::read_dir(parent).is_ok_and(|all| {
                                all.flatten().any(|e| e.file_name().to_str() == Some(alternate.as_str()))
                            });
                            Some(!distinct_hardlink)
                        }
                        Ok(None) => Some(false),
                        _ => None,
                    }
                })
                .collect()
        })
        .unwrap_or_default();
    let mut fs_flags: u32 = 0;
    let vol_ok = unsafe {
        GetVolumeInformationByHandleW(
            dir.as_raw_handle().cast(),
            std::ptr::null_mut(),
            0,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut fs_flags,
            std::ptr::null_mut(),
            0,
        )
    };
    let volume_cs = (vol_ok != 0).then(|| (fs_flags & FILE_CASE_SENSITIVE_SEARCH) != 0);
    probe_fallback_case_insensitivity(probes, volume_cs)
}

#[derive(Clone, Debug)]
enum GraphicsScopeEvent {
    Push,
    Pop,
    Set(Vec<String>),
}

/// Parses TeX group scopes (`{...}`, `\begingroup...\endgroup`,
/// `\bgroup...\egroup`, `\begin{...}...\end{...}`) and `\graphicspath`
/// declarations in `text` into ordered `(byte_offset, GraphicsScopeEvent)`
/// entries.
fn extract_graphics_scope_events(
    text: &str,
    excluded: &[(usize, usize)],
) -> Vec<(usize, GraphicsScopeEvent)> {
    let bytes = text.as_bytes();
    let len = bytes.len();
    let mut events: Vec<(usize, GraphicsScopeEvent)> = Vec::new();
    let inner_re = Regex::new(r"\{([^}]+)\}").unwrap();

    let mut i = 0usize;
    let mut ex_idx = 0usize;
    while i < len {
        while ex_idx < excluded.len() && excluded[ex_idx].1 <= i {
            ex_idx += 1;
        }
        if ex_idx < excluded.len() && i >= excluded[ex_idx].0 && i < excluded[ex_idx].1 {
            i = excluded[ex_idx].1;
            continue;
        }
        match bytes[i] {
            b'{' => {
                events.push((i, GraphicsScopeEvent::Push));
                i += 1;
            }
            b'}' => {
                events.push((i + 1, GraphicsScopeEvent::Pop));
                i += 1;
            }
            b'\\' => {
                let start = i;
                let mut end = i + 1;
                while end < len && bytes[end].is_ascii_alphabetic() {
                    end += 1;
                }
                if end == i + 1 {
                    i = (i + 2).min(len);
                    continue;
                }
                let cmd = &text[i + 1..end];
                match cmd {
                    "begingroup" | "bgroup" => {
                        events.push((start, GraphicsScopeEvent::Push));
                        i = end;
                    }
                    "endgroup" | "egroup" => {
                        events.push((end, GraphicsScopeEvent::Pop));
                        i = end;
                    }
                    "begin" | "end" => {
                        let mut p = end;
                        while p < len && bytes[p].is_ascii_whitespace() {
                            p += 1;
                        }
                        if p < len && bytes[p] == b'{' {
                            if let Some(close) = text[p + 1..].find('}') {
                                let after = p + 1 + close + 1;
                                if cmd == "begin" {
                                    events.push((start, GraphicsScopeEvent::Push));
                                } else {
                                    events.push((after, GraphicsScopeEvent::Pop));
                                }
                                i = after;
                                continue;
                            }
                        }
                        i = end;
                    }
                    "graphicspath" => {
                        let mut p = end;
                        while p < len && bytes[p].is_ascii_whitespace() {
                            p += 1;
                        }
                        if p < len && bytes[p] == b'{' {
                            let mut depth = 1usize;
                            let body_start = p + 1;
                            p += 1;
                            while p < len && depth > 0 {
                                match bytes[p] {
                                    b'\\' if p + 1 < len => p += 2,
                                    b'{' => {
                                        depth += 1;
                                        p += 1;
                                    }
                                    b'}' => {
                                        depth -= 1;
                                        p += 1;
                                    }
                                    _ => p += 1,
                                }
                            }
                            if depth == 0 {
                                let body = &text[body_start..p - 1];
                                let mut dirs = Vec::new();
                                for item in inner_re.captures_iter(body) {
                                    if let Some(dir) = item.get(1) {
                                        let cleaned = dir.as_str().trim().trim_end_matches('/');
                                        if !cleaned.is_empty() {
                                            dirs.push(cleaned.to_string());
                                        }
                                    }
                                }
                                events.push((start, GraphicsScopeEvent::Set(dirs)));
                                i = p;
                                continue;
                            }
                        }
                        i = end;
                    }
                    _ => i = end,
                }
            }
            _ => i += 1,
        }
    }
    events
}

/// A folder names are looked up in, before the move and after it.
type Folder = (PathBuf, PathBuf);
/// The folders a figure is looked up in: the `\import` ones until a
/// `\graphicspath` replaces them, then the `\graphicspath` ones.
type FigurePaths = (Vec<Folder>, Vec<Folder>);
type GraphicsTimeline = Vec<(usize, FigurePaths)>;
/// How one paper reads a file: the main's folder, the `\import` folders in
/// effect, the innermost first, the figure folders by offset, and whether it
/// loads the subfiles package.
type Reader = (Folder, Vec<Folder>, GraphicsTimeline, bool);
/// An input's offset, the file it reads and the folder its `\import` names.
type Child = (usize, usize, Option<Folder>);
/// shortcut: a paper follows a file through this many `\import` paths. A
/// linked folder that leads back to the project has names without end.
const MAX_IMPORT_PATHS: usize = 8;

/// The folders in effect below a command that may be an `\import`.
fn import_folders(import: Option<Folder>, outer: &[Folder]) -> Vec<Folder> {
    import.into_iter().chain(outer.iter().cloned()).collect()
}

/// The folders `\subimport` starts from in a file of folder `own`.
fn subimport_bases(root: &Folder, from: &[Folder], own: &Folder, traced: bool) -> [Folder; 2] {
    match from.first() {
        Some(import) => [import.clone(), own.clone()],
        None if traced => [root.clone(), own.clone()],
        None => [own.clone(), root.clone()],
    }
}

/// A source's own folder, unless TeX is known to search it.
fn guessed_folder<'a>(own: &'a Folder, root: &Folder, from: &[Folder]) -> Option<&'a Folder> {
    (own != root && !from.contains(own)).then_some(own)
}

/// The name an `\import{dir}{file}` reads from the folder it starts in.
fn import_name(dir: &str, file: &str) -> String {
    let slash = if dir.is_empty() || dir.ends_with('/') { "" } else { "/" };
    format!("{dir}{slash}{file}")
}

/// `folder` joined with a name written before the move and one written after it.
fn joined(folder: &Folder, before: &str, after: &str) -> Folder {
    (lexical_normalize(&folder.0.join(before)), lexical_normalize(&folder.1.join(after)))
}

fn active_graphics_paths_at(timeline: &[(usize, FigurePaths)], at: usize) -> &FigurePaths {
    // The first entry is at 0.
    &timeline[timeline.iter().rposition(|(off, _)| *off <= at).unwrap_or(0)].1
}

/// Whether a command reads nothing but `name.ext`: `\usepackage`,
/// `\documentclass` and `\bibliographystyle`.
fn needs_extension(default_exts: &[&str]) -> bool {
    matches!(default_exts, ["sty" | "cls" | "bst"])
}

/// The names TeX and graphicx try for `token`, in order, each with the
/// suffix it added: `token.ext` for each default suffix unless `token`
/// already ends in one, then `token` itself.
fn reference_names<'a>(token: &str, default_exts: &[&'a str]) -> Vec<(String, Option<&'a str>)> {
    let has_known_ext = Path::new(token)
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| default_exts.iter().any(|known| e.eq_ignore_ascii_case(known)));
    let mut names: Vec<(String, Option<&'a str>)> = Vec::new();
    if !has_known_ext || needs_extension(default_exts) {
        names.extend(default_exts.iter().map(|ext| (format!("{token}.{ext}"), Some(*ext))));
    }
    if !needs_extension(default_exts) {
        names.push((token.to_string(), None));
    }
    names
}

/// The files kpathsea takes for a name no file has exactly: in the same
/// folder, the name in another ASCII case (`texmf_casefold_search`). It does so
/// in each folder before it goes on to the next one. A folder's name never
/// folds. Empty on Windows, whose file system compares names itself.
#[derive(Default)]
struct FoldedNames {
    /// Each folder's files by lowercase name, as they are on disk.
    now: RefCell<HashMap<PathBuf, HashMap<String, Vec<PathBuf>>>>,
    /// As before the move, each with its place now, and the ones it put there.
    before: RefCell<HashMap<PathBuf, HashMap<String, Vec<(Option<PathBuf>, PathBuf)>>>>,
}

impl FoldedNames {
    fn list(folder: &Path) -> HashMap<String, Vec<PathBuf>> {
        let mut files: HashMap<String, Vec<PathBuf>> = HashMap::new();
        for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
            if let Some(name) = entry.file_name().to_str().filter(|_| !cfg!(windows)) {
                files.entry(name.to_ascii_lowercase()).or_default().push(folder.join(name));
            }
        }
        files
    }

    fn now(&self, path: &Path) -> Vec<PathBuf> {
        let (Some(folder), Some(name)) = (path.parent(), path.file_name().and_then(|n| n.to_str())) else { return Vec::new() };
        let mut folders = self.now.borrow_mut();
        let files = folders.entry(folder.to_path_buf()).or_insert_with(|| Self::list(folder)).get(&name.to_ascii_lowercase());
        files.into_iter().flatten().filter(|file| *file != path && file.is_file()).cloned().collect()
    }

    /// As `now`, before the move, each with its place now; and whether the
    /// move put such a file there.
    fn before(&self, path: &Path, moves: &[(PathBuf, PathBuf)]) -> (Vec<(PathBuf, PathBuf)>, bool) {
        let (Some(folder), Some(name)) = (path.parent(), path.file_name().and_then(|n| n.to_str())) else { return Default::default() };
        let mut folders = self.before.borrow_mut();
        let files = folders.entry(folder.to_path_buf()).or_insert_with(|| {
            let moved = moves.iter().find_map(|(old, new)| Some(new.join(path_below(folder, old)?)));
            let was = |now: &Path| match &moved {
                Some(_) => Some(folder.join(now.file_name()?)),
                None => (!moves.iter().any(|(_, new)| path_below(now, new).is_some())).then(|| now.to_path_buf()),
            };
            let mut files: HashMap<String, Vec<_>> = Self::list(moved.as_deref().unwrap_or(folder))
                .into_iter()
                .map(|(name, files)| (name, files.into_iter().map(|now| (was(&now), now)).collect()))
                .collect();
            for (old, new) in moves.iter().filter(|(old, _)| !cfg!(windows) && old.parent() == Some(folder)) {
                if let Some(name) = old.file_name().and_then(|name| name.to_str()) {
                    files.entry(name.to_ascii_lowercase()).or_default().push((Some(old.clone()), new.clone()));
                }
            }
            files
        });
        let mut arrived = false;
        let mut found = Vec::new();
        for (before, now) in files.get(&name.to_ascii_lowercase()).into_iter().flatten().filter(|(_, now)| now.is_file()) {
            match before {
                Some(before) if before != path => found.push((before.clone(), now.clone())),
                Some(_) => {}
                None => arrived = true,
            }
        }
        (found, arrived)
    }
}

/// What `rewrite_target_for_move` found for a name before the move.
#[derive(Clone, Copy, Default)]
struct Seen {
    file: bool,
    /// Several files in another letter case, and a move among them: any may be read.
    several: bool,
}

/// Whether a folder with one of `names` exactly is searched no further: TeX
/// asks for `name.tex` and `name` at once, graphicx for one suffix at a time.
fn has_exact_name(names: &[(String, Option<&str>)], default_exts: &[&str], exact: impl Fn(&str) -> bool) -> bool {
    default_exts.len() == 1 && names.iter().any(|(name, _)| exact(name))
}

/// The file a reference to `token` reads now: the first existing name in
/// search order across every folder.
fn resolve_reference(token: &str, default_exts: &[&str], search_bases: &[PathBuf], folded: &FoldedNames) -> Option<PathBuf> {
    // Nothing is found in a folder that does not exist, not even by `..`.
    let bases: Vec<&PathBuf> = search_bases.iter().filter(|base| base.is_dir()).collect();
    let names = reference_names(token, default_exts);
    for (name, _) in &names {
        for base in &bases {
            let resolved = lexical_normalize(&base.join(name));
            if resolved.is_file() {
                return Some(resolved);
            }
            let mut other_case = folded.now(&resolved);
            if !other_case.is_empty() && !has_exact_name(&names, default_exts, |name| base.join(name).is_file()) {
                return other_case.pop().filter(|_| other_case.is_empty());
            }
        }
    }
    None
}

/// The name to write for `raw_token` after the move, when as written it would
/// no longer read the file it read before: that file moved, a folder it is
/// looked up in did, or the move put a namesake earlier in the search.
/// `fallback` holds folders TeX is not known to search, for a name that reads
/// nothing in the others. `wanted`, the name another paper needs, is taken
/// when it reads the same file here too. `own` is the source's own folder when
/// TeX is not known to search it: a file found there that stays is read some
/// other way (`\input@path`, TEXINPUTS), whatever folder the source moves to.
/// Returns `None` when unchanged and still valid, `Some(Some(new))` to rewrite,
/// or `Some(None)` when the reference broke and no candidate preserves the target.
/// `seen` is told whether it read a file.
#[allow(clippy::too_many_arguments)]
fn rewrite_target_for_move(
    raw_token: &str,
    default_exts: &[&str],
    search_bases: &[Folder],
    fallback: &[Folder],
    wanted: Option<&str>,
    own: Option<&Folder>,
    moves: &[(PathBuf, PathBuf)],
    folded: &FoldedNames,
    seen: &Cell<Seen>,
) -> Option<Option<String>> {
    let trimmed = raw_token.trim();
    if trimmed.is_empty() {
        return None;
    }
    let names = reference_names(trimmed, default_exts);
    let moved_to = |path: &Path| {
        moves.iter().find_map(|(old_path, new_path)| {
            let tail = path_below(path, old_path)?;
            // When the moved folder exists at `new_path` on disk, only
            // match candidates that actually exist inside it so the first
            // default extension (e.g. `.pdf` for a `.png` figure, or `.tex`
            // for a `.tikz` input) cannot win for a non-existent file, nor
            // the folder itself for `\usepackage{listings}`.
            if new_path.is_dir() && !new_path.join(&tail).is_file() {
                return None;
            }
            Some(if tail.as_os_str().is_empty() { new_path.clone() } else { new_path.join(tail) })
        })
    };
    // The file the compiler read before the move: each name in suffix order
    // across every folder, as TeX and graphicx search. A moved file was there;
    // one a move put in place was not, but may win now.
    let mut newcomer = false;
    let stopped = Cell::new(false);
    let mut find = |bases: &[Folder]| {
        // `..` leads nowhere from a folder that does not exist.
        let bases: Vec<&Folder> =
            bases.iter().filter(|(old, new)| !trimmed.starts_with("..") || old.is_dir() || new.is_dir()).collect();
        let arrived = |path: &Path| moves.iter().any(|(_, new_path)| path_below(path, new_path).is_some());
        for (name, ext) in &names {
            for base in &bases {
                let resolved = lexical_normalize(&base.0.join(name));
                if let Some(target) = moved_to(&resolved) {
                    return Some(((*base).clone(), target, true, *ext, None));
                }
                if arrived(&resolved) {
                    newcomer = true;
                } else if resolved.is_file() {
                    return Some(((*base).clone(), resolved, false, *ext, None));
                }
                let (mut files, came) = folded.before(&resolved, moves);
                newcomer |= came;
                let exact = |name: &str| {
                    let path = lexical_normalize(&base.0.join(name));
                    moved_to(&path).is_some() || (path.is_file() && !arrived(&path))
                };
                if files.is_empty() || has_exact_name(&names, default_exts, exact) {
                    continue;
                }
                if files.len() > 1 {
                    stopped.set(true);
                    let moved = newcomer || base.0 != base.1 || files.iter().any(|(before, now)| before != now);
                    seen.set(Seen { several: seen.get().several || moved, ..seen.get() });
                    return None;
                }
                let (before, target) = files.remove(0);
                let written = resolved.file_name().map(|name| name.to_string_lossy().into_owned());
                return Some(((*base).clone(), target.clone(), before != target, *ext, written));
            }
        }
        None
    };
    let mut search_bases = search_bases.to_vec();
    let found = find(&search_bases).or_else(|| {
        search_bases.extend_from_slice(fallback);
        if stopped.get() { None } else { find(fallback) }
    });
    let (base, target, moved, implied_ext, written) = found?;
    seen.set(Seen { file: true, ..seen.get() });
    if !moved && base.0 != base.1 && own == Some(&base) {
        return None;
    }
    let after: Vec<PathBuf> = search_bases.iter().map(|(_, new)| new.clone()).collect();
    let is_target = |found: PathBuf| found == target || is_same_filesystem_entry(&found, &target);
    if let Some(wanted) = wanted.filter(|name| resolve_reference(name, default_exts, &after, folded).is_some_and(is_target)) {
        return (wanted != trimmed).then(|| Some(wanted.to_string()));
    }
    let bases_moved = search_bases.iter().any(|(old, new)| old != new);
    if !moved && !newcomer && !bases_moved {
        return None;
    }
    // Read through a folder that moved too (a `\graphicspath` entry is
    // rewritten itself), or a file that stayed: the name may still be right.
    if (!moved || base.0 != base.1) && resolve_reference(trimmed, default_exts, &after, folded).is_some_and(is_target) {
        return None;
    }
    // The rewritten reference must still read the same file: without its
    // suffix it could pick another file the search tries first (chart.pdf
    // before chart.png), and in an earlier folder even with it.
    let target_exists = target.is_file();
    let others = after.iter().filter(|_| !moved || bases_moved);
    let new_rel = std::iter::once(&base.1).chain(others).find_map(|base| {
        let full_rel = relative_path_between(base, &target)?;
        let mut candidates = Vec::new();
        // A name in another letter case stays as the author wrote it.
        let folder = full_rel.rfind('/').map_or(0, |slash| slash + 1);
        let kept = written.as_ref().filter(|name| name.eq_ignore_ascii_case(&full_rel[folder..]));
        for full_rel in kept.map(|name| format!("{}{name}", &full_rel[..folder])).into_iter().chain([full_rel.clone()]) {
            let stem = implied_ext.map(|ext| strip_extension_ci(&full_rel, ext).to_string());
            candidates.extend(stem.filter(|stem| !needs_extension(default_exts) || *stem != full_rel));
            if !needs_extension(default_exts) {
                candidates.push(full_rel);
            }
        }
        candidates.into_iter().find(|candidate| {
            let resolved = resolve_reference(candidate, default_exts, &after, folded);
            if target_exists {
                resolved.is_some_and(is_target)
            } else {
                resolved.map_or(true, is_target)
            }
        })
    });
    match new_rel {
        Some(rel) if rel != trimmed => Some(Some(rel)),
        Some(_) => None,
        None => Some(None),
    }
}

/// Where a source changes, from byte to byte, the new text (none where TeX
/// could not read the new name) and the references that changes.
type ReferenceEdit = (usize, usize, Option<String>, usize);

/// What a move asks of the `.tex` files that name what moved.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct ReferenceUpdatePlan {
    pub updates: Vec<FileReferenceUpdate>,
    /// Files with a reference left at the old name because TeX cannot read
    /// the new one there.
    pub unwritable: Vec<PathBuf>,
    /// Files shared by multiple papers whose active root or `\graphicspath`
    /// contexts disagree on how to rewrite a reference, so it was left unchanged.
    pub ambiguous: Vec<PathBuf>,
    /// Files with an `\include` that now names a chapter above the main's
    /// folder, where TeX by default refuses to write the chapter's `.aux`.
    pub outside_includes: Vec<PathBuf>,
    /// The places, file and line, with a name that lost its file: in a
    /// command this planner does not know, or in a file it cannot edit.
    pub lost_names: Vec<(PathBuf, usize)>,
}

/// What the moved files and folders were called, by the last part of their
/// path in lowercase, the files also without their extension.
#[derive(Default)]
struct OldNames<'a> {
    files: HashMap<String, Vec<&'a Path>>,
    folders: HashMap<String, Vec<&'a Folder>>,
    moved_files: Vec<&'a Folder>,
}

impl<'a> OldNames<'a> {
    fn new(moves: &'a [(PathBuf, PathBuf)]) -> Self {
        let mut names = Self::default();
        // A name a file still has was only respelled, or is taken again.
        for moved in moves.iter().filter(|(old, _)| !old.exists()) {
            let (old, new) = moved;
            let lower = |name: Option<&std::ffi::OsStr>| name.and_then(|name| name.to_str()).map(str::to_ascii_lowercase);
            if new.is_dir() {
                names.folders.entry(lower(old.file_name()).unwrap_or_default()).or_default().push(moved);
                continue;
            }
            names.moved_files.push(moved);
            for name in [lower(old.file_name()), lower(old.file_stem())].into_iter().flatten().collect::<HashSet<_>>() {
                names.files.entry(name).or_default().push(old);
            }
        }
        names
    }

    fn has_part_of(&self, path: &str, before_macro_path: bool) -> bool {
        (before_macro_path && !self.moved_files.is_empty())
            || path.split('/').any(|part| {
                let part = part.to_ascii_lowercase();
                self.files.contains_key(&part) || self.folders.contains_key(&part)
            })
    }
}

/// A path as a source writes it, or a word that could be one.
struct WrittenPath<'a> {
    at: usize,
    end: usize,
    text: Cow<'a, str>,
    /// The command whose argument it is in, or that comes before it.
    command: &'a str,
    /// A macro holds what stands before it: `\figs/a.png`, `{\figs a}`.
    after_macro: bool,
    /// A macro or parameter stands right after it: `pic/\name.png`, `pic/top\foo`, `pic/fig-#1`.
    before_macro: bool,
    /// Within braces or brackets, or the word after a command.
    in_argument: bool,
    /// All of an argument in braces, or of an entry in its list.
    whole: bool,
}

/// Commands that define another one: their argument can be a folder's name.
const DEFINITIONS: &[&str] = &["def", "gdef", "edef", "xdef", "newcommand", "renewcommand", "providecommand"];

/// Calls `found` with each path the arguments and words of `source` could be.
/// shortcut: a name with one of `{}[]=,:"` in it is seen from its last one on.
fn written_paths<'a>(source: &'a str, mut found: impl FnMut(WrittenPath<'a>)) {
    let bytes = source.as_bytes();
    let mut groups: Vec<(u8, &str)> = Vec::new();
    // The command whose argument just ended: the next one is its own too.
    let mut last = "";
    let (mut start, mut left) = (0, b' ');
    for at in 0..=bytes.len() {
        let right = bytes.get(at).copied().unwrap_or(b' ');
        if at < bytes.len() && !matches!(right, b'{' | b'}' | b'[' | b']' | b'=' | b',' | b':' | b'"') {
            continue;
        }
        if source[..at].ends_with('\\') && !source[..at].ends_with("\\\\") {
            continue; // `\{` is printed.
        }
        let piece = &source[start..at];
        // Each part of `piece` between its commands and parameters.
        let (mut from, mut command, mut after_param) = (start, "", false);
        loop {
            let to = next_macro_stop(&source[from..at]).map_or(at, |stop| from + stop);
            let part = &source[from..to];
            let (group, owner) = groups.last().copied().unwrap_or((b' ', ""));
            let mut word = |raw: &'a str, whole: bool, first: bool| {
                let word_at = raw.as_ptr() as usize - source.as_ptr() as usize;
                let end = word_at + raw.len();
                let whole = whole && group == b'{' && matches!(left, b'{' | b',' | b'=') && matches!(right, b'}' | b',');
                let text = if raw.contains('\\') {
                    decode_tex_underscores(raw).map_or(Cow::Borrowed(raw), |(decoded, _)| Cow::Owned(decoded))
                } else {
                    Cow::Borrowed(raw)
                };
                found(WrittenPath {
                    at: word_at,
                    end,
                    text,
                    command: if command.is_empty() || whole { owner } else { command },
                    after_macro: (after_param || !command.is_empty()) && (whole || word_at == from),
                    before_macro: to < at && end == to,
                    in_argument: !groups.is_empty() || (first && !command.is_empty()),
                    whole,
                });
            };
            let all = part.trim();
            // Nothing else is in the argument, but for a macro before it.
            let alone = to == at && !after_param && source[start..from].trim().len() == if command.is_empty() { 0 } else { command.len() + 1 };
            let mut words = part.split_ascii_whitespace();
            if let Some(first) = words.next() {
                word(first, alone && first.len() == all.len(), true);
                if first.len() < all.len() {
                    word(all, alone, true);
                }
                words.for_each(|text| word(text, false, false));
            }
            if to == at {
                break;
            }
            if bytes[to] == b'#' {
                let mut end = to + 1;
                while end < at && bytes[end] == b'#' {
                    end += 1;
                }
                if end < at && bytes[end].is_ascii_digit() {
                    end += 1;
                }
                command = "";
                after_param = true;
                from = end;
            } else {
                let end = source[to + 1..at].find(|c: char| !c.is_ascii_alphabetic()).map_or(at, |letters| to + 1 + letters);
                command = &source[to + 1..end];
                after_param = false;
                from = if command.is_empty() { end + source[end..at].chars().next().map_or(0, char::len_utf8) } else { end };
            }
        }
        let before = std::mem::take(&mut last);
        match right {
            b'{' | b'[' => {
                let rest = source[from..at].trim_matches(|c: char| c == '*' || c.is_ascii_whitespace());
                let defines = piece.split('\\').skip(1).find(|name| DEFINITIONS.contains(name));
                groups.push((right, match defines {
                    Some(name) => name,
                    None if rest.is_empty() && !command.is_empty() => command,
                    None if rest.is_empty() => before,
                    None => "",
                }));
            }
            b']' if groups.last().is_some_and(|(open, _)| *open == b'[') => last = groups.pop().unwrap().1,
            b'}' => {
                if let Some(open) = groups.iter().rposition(|(open, _)| *open == b'{') {
                    // What follows `\begin{overlay}` belongs to that environment.
                    last = if groups[open].1 == "begin" { piece } else { groups[open].1 };
                    groups.truncate(open);
                }
            }
            _ => {}
        }
        (start, left) = (at + 1, right);
    }
}

/// Whether an argument of `command` is a label or a key.
fn takes_a_key(command: &str) -> bool {
    command.ends_with("ref")
        || command.ends_with("label")
        || command.contains("cite")
        || matches!(command, "bibitem" | "begin" | "end" | "hypertarget" | "hyperlink")
}

/// Whether a word that is all of an argument of `command` is printed, or
/// names something else: `\title{model}` with a moved `model.png`.
fn takes_a_word(command: &str) -> bool {
    command.contains("section")
        || command.contains("Class")
        || command.contains("Package")
        || command.starts_with("text")
        || command.starts_with("math")
        || command.starts_with("gls")
        || command.starts_with("Gls")
        || command.ends_with("frac")
        || command.contains("tabular")
        || command.contains("array")
        || (command.starts_with("pgf") && !command.contains("image"))
        || matches!(
            command,
            "" | "newtheorem" | "newenvironment" | "title" | "caption" | "emph" | "sqrt" | "multicolumn" | "multirow"
                | "setcounter" | "cline" | "cmidrule" | "hat" | "widehat" | "tilde" | "widetilde" | "bar" | "vec" | "dot"
                | "ddot" | "overline" | "underline" | "bm" | "boldsymbol" | "mbox" | "hbox" | "operatorname" | "underset"
                | "overset" | "xrightarrow" | "tag" | "ac" | "acs" | "acl" | "acf" | "acp" | "index" | "footnote" | "todo"
                | "part" | "chapter" | "paragraph" | "newcounter" | "restylefloat" | "definecolor" | "color"
        )
        || DEFINITIONS.contains(&command)
}

/// Scans `.tex` files for references to any moved/renamed file or directory and
/// produces updated file texts without touching comments or verbatim blocks.
/// A file's names are read from the folder of each main document (one that
/// has or reads a `\documentclass` or `\documentstyle`, and that no other
/// reads) that reads it, and changed only where every such main reads the
/// moved file through them and gets the same new text. A file no main reads is read from `build_root_dir`.
/// Either way the file's own folder comes last.
/// `tex_files` hold the paths after the move. Names are looked up as they were
/// before it, and rewritten where they would read another file after it.
pub fn plan_reference_updates(
    moves: &[(PathBuf, PathBuf)],
    build_root_dir: &Path,
    tex_files: &[(PathBuf, String)],
) -> ReferenceUpdatePlan {
    if moves.is_empty() {
        return ReferenceUpdatePlan::default();
    }
    let norm_moves: Vec<(PathBuf, PathBuf)> = moves
        .iter()
        .map(|(old, new)| (lexical_normalize(old), lexical_normalize(new)))
        .collect();
    let path_before = |path: &Path| {
        norm_moves
            .iter()
            .find_map(|(old_path, new_path)| {
                let tail = path_below(path, new_path)?;
                Some(if tail.as_os_str().is_empty() { old_path.clone() } else { old_path.join(tail) })
            })
            .unwrap_or_else(|| path.to_path_buf())
    };
    let norm_build_root = lexical_normalize(build_root_dir);
    let build_root: Folder = (path_before(&norm_build_root), norm_build_root);

    let re_import =
        Regex::new(r"\\(?:import|includefrom|inputfrom)\*?\s*\{([^}]*)\}\s*\{([^}]+)\}").unwrap();
    let re_subimport =
        Regex::new(r"\\(?:subimport|subincludefrom|subinputfrom)\*?\s*\{([^}]*)\}\s*\{([^}]+)\}")
            .unwrap();
    // R10L-05: CRLF or lone-CR line ends, and a leading BOM, as `model.rs` reads them.
    let re_root_magic = Regex::new(r"(?imR)^(\x{FEFF}?\s*%\s*!\s*tex\s+root\s*=\s*)([^\r\n]+)$").unwrap();
    let re_subfiles_main = Regex::new(r"\\documentclass\s*\[([^\]]+)\]\s*\{\s*subfiles\s*\}").unwrap();
    let re_graphicspath = Regex::new(r"\\graphicspath\s*\{((?:\s*\{[^}]*\}\s*)*)\}").unwrap();
    let re_graphicspath_entry = Regex::new(r"\{([^}]*)\}").unwrap();

    let norm_file_paths: Vec<PathBuf> = tex_files
        .iter()
        .map(|(p, _)| lexical_normalize(p))
        .collect();
    let excluded_per_file: Vec<Vec<(usize, usize)>> = tex_files
        .iter()
        .map(|(_, text)| excluded_byte_ranges(text))
        .collect();
    let blanked_per_file: Vec<String> = tex_files
        .iter()
        .map(|(_, text)| language_core::blank_inert(text))
        .collect();
    let re_macro = Regex::new(r"\\(?:(?:re)?newcommand|providecommand|DeclareRobustCommand|[gex]?def)\*?\s*\{?\s*\\([A-Za-z@]+)").unwrap();
    let own_macros: HashSet<&str> =
        blanked_per_file.iter().flat_map(|text| re_macro.captures_iter(text)).filter_map(|found| Some(found.get(1)?.as_str())).collect();
    let names_per_file: Vec<Vec<FileName>> = tex_files.iter().map(|(_, text)| file_names(text)).collect();
    let path_to_idx: std::collections::HashMap<PathBuf, usize> = norm_file_paths
        .iter()
        .enumerate()
        .map(|(idx, p)| (p.clone(), idx))
        .collect();
    let file_index = |path: &Path| {
        if let Some(&idx) = path_to_idx.get(path) {
            return Some(idx);
        }
        #[cfg(windows)]
        if let (Some(parent), Some(leaf)) = (path.parent(), path.file_name()) {
            // Canonicalize only `parent` so an in-project symlinked `.tex`
            // leaf keeps its own identity instead of resolving to its target
            // (R14W-27).
            if let Ok(canon_parent) = parent.canonicalize() {
                let candidate = lexical_normalize(&canon_parent).join(leaf);
                if let Some(&idx) = path_to_idx.get(&candidate) {
                    if is_same_filesystem_entry(path, &candidate) {
                        return Some(idx);
                    }
                }
                if let Ok(entries) = std::fs::read_dir(&canon_parent) {
                    for entry in entries.flatten() {
                        let on_disk = lexical_normalize(&entry.path());
                        if let Some(&idx) = path_to_idx.get(&on_disk) {
                            if is_same_filesystem_entry(path, &on_disk) {
                                return Some(idx);
                            }
                        }
                    }
                }
            }
        }
        None
    };

    let file_dirs: Vec<Folder> = norm_file_paths
        .iter()
        .map(|p| {
            let dir = |p: &Path, root: &Path| lexical_normalize(p.parent().unwrap_or(root));
            (dir(&path_before(p), &build_root.0), dir(p, &build_root.1))
        })
        .collect();

    let moved_lookup = |path: &Path| -> Option<PathBuf> {
        norm_moves.iter().find_map(|(old_path, new_path)| {
            let tail = path_below(path, old_path)?;
            Some(if tail.as_os_str().is_empty() { new_path.clone() } else { new_path.join(tail) })
        })
    };
    let arrived = |path: &Path| norm_moves.iter().any(|(_, new_path)| path_below(path, new_path).is_some());
    let folded = FoldedNames::default();
    let seen = Cell::new(Seen::default());
    // The source `token` read before the move, and its path then and now.
    let resolve_included = |token: &str, exts: &[&str], bases: &[Folder]| -> Option<(usize, Folder)> {
        let name = crate::model::TeXProjectResolver::tex_file_name(token.trim());
        let (name, _) = decode_tex_underscores(&name)?;
        if name.is_empty() {
            return None;
        }
        let exact = |before: PathBuf| -> Option<(usize, Folder)> {
            if let Some(after) = moved_lookup(&before) {
                if let Some(idx) = file_index(&after) {
                    return Some((idx, (before, after)));
                }
            }
            let idx = file_index(&before).filter(|_| !arrived(&before))?;
            Some((idx, (before.clone(), before)))
        };
        let names = reference_names(&name, exts);
        for (cand, _) in &names {
            for (base, _) in bases {
                let before = lexical_normalize(&base.join(cand));
                if let Some(found) = exact(before.clone()) {
                    return Some(found);
                }
                let (mut files, _) = folded.before(&before, &norm_moves);
                if !files.is_empty() && !has_exact_name(&names, exts, |name| exact(lexical_normalize(&base.join(name))).is_some()) {
                    let file = files.pop().filter(|_| files.is_empty())?;
                    return Some((file_index(&file.1)?, file));
                }
            }
        }
        None
    };
    // `\import{dir}{file}` after the move, in the folders it is looked up in.
    let rewrite_import = |dir: &str, file: &str, bases: &[Folder], own: Option<&Folder>| -> Option<(String, String)> {
        let combined = rewrite_target_for_move(&import_name(dir, file), &["tex"], bases, &[], None, own, &norm_moves, &folded, &seen).flatten()?;
        // The folder is where the names inside are looked up. Keep it when the
        // file's half is a path, or that half when only the folder moved.
        let stays = file.contains('/')
            && (dir.is_empty() || dir.ends_with('/'))
            && combined.starts_with(dir)
            && bases.iter().all(|base| {
                let (before, after) = joined(base, dir, dir);
                before == after
            });
        let kept = combined.strip_suffix(file).filter(|dir| dir.is_empty() || dir.ends_with('/'));
        let at = match kept {
            _ if stays => dir.len(),
            Some(dir) => dir.len(),
            None => combined.rfind('/').map_or(0, |slash| slash + 1),
        };
        Some((combined[..at].to_string(), combined[at..].to_string()))
    };
    // The folder `base` in which a `\graphicspath` entry names one, with that
    // folder's place then and now.
    let graphics_folder = |dir: &str, base: &Folder| -> Option<Folder> {
        let before = lexical_normalize(&base.0.join(dir));
        let after = moved_lookup(&before).or_else(|| (!arrived(&before)).then(|| before.clone()))?;
        (after.is_dir() || before.is_dir()).then_some((before, after))
    };
    // Where a file read through `from` starts a `\graphicspath` entry: the
    // subfiles package has it at the `\import` folder.
    let graphics_starts = |root: &Folder, from: &[Folder], own: &Folder, subfiles: bool| -> Vec<Folder> {
        match from.first() {
            Some(import) if subfiles => vec![import.clone()],
            _ => vec![root.clone(), own.clone()],
        }
    };
    /// The folders an input's name is looked up in.
    enum Lookup {
        /// The `\import` ones in effect, the main's, then the reading file's (`\input`).
        Chapter,
        /// As `Chapter`, for files read from the found one's folder (`\subfile`).
        Subfile,
        /// The main's, for a plain TeX `\input name` and for classes and styles.
        Bare,
        /// The main's (`\import`), for files read from the first of these, the folder and the name.
        Import(String, String),
        /// The innermost `\import`'s or the main's (`\subimport`), then the
        /// reading file's, which comes first where no main is seen to read
        /// that file: a macro may import it.
        Subimport(String, String),
    }
    // Each file's sources, scanned once: offset, name, suffixes and lookup.
    let inputs: Vec<Vec<(usize, String, &[&str], Lookup)>> = tex_files
        .iter()
        .zip(&excluded_per_file)
        .zip(&blanked_per_file)
        .zip(&names_per_file)
        .map(|((((_, text), excluded), blanked), names)| {
            let mut found: Vec<(usize, String, &[&str], Lookup)> = names
                .iter()
                .filter(|name| name.source)
                .map(|name| {
                    let lookup = match name.imports {
                        true if text[name.at..].starts_with("\\subfile") => Lookup::Subfile,
                        true => Lookup::Chapter,
                        false => Lookup::Bare,
                    };
                    (name.at, text[name.range.clone()].to_string(), name.exts, lookup)
                })
                .collect();
            for (re, lookup) in [(&re_import, Lookup::Import as fn(String, String) -> Lookup), (&re_subimport, Lookup::Subimport)] {
                for cap in re.captures_iter(blanked) {
                    let at = cap.get(0).unwrap().start();
                    if is_excluded(at, excluded) {
                        continue;
                    }
                    let dir_arg = cap[1].trim();
                    let file_arg = cap[2].trim();
                    found.push((at, import_name(dir_arg, file_arg), &["tex"], lookup(dir_arg.to_string(), file_arg.to_string())));
                }
            }
            found
        })
        .collect();
    // The files `idx` reads for a main in folder `root`, itself read through
    // the `\import` folders `from`; `traced` when a main is seen to read it.
    let children_of = |idx: usize, root: &Folder, from: &[Folder], traced: bool| -> Vec<Child> {
        let own = &file_dirs[idx];
        inputs[idx]
            .iter()
            .filter_map(|(at, name, exts, lookup)| {
                let read = |bases: &[Folder]| resolve_included(name, exts, bases);
                // The folder an `\import` found from `base` names. Its text
                // changes only when one end of it moved.
                let import = |dir: &str, file: &str, base: &Folder, (before, after): &Folder| {
                    let guess = guessed_folder(own, root, from);
                    if before == after && guess == Some(base) {
                        return joined(&(base.0.clone(), base.0.clone()), dir, dir);
                    }
                    let moved = base.0 != base.1 || before != after;
                    let new = moved.then(|| rewrite_import(dir, file, std::slice::from_ref(base), guess)).flatten();
                    joined(base, dir, new.as_ref().map_or(dir, |(dir, _)| dir))
                };
                let ((child, _), folder) = match lookup {
                    Lookup::Chapter => (read(&import_folders(None, from).into_iter().chain([root.clone(), own.clone()]).collect::<Vec<_>>())?, None),
                    Lookup::Bare => (read(&[root.clone(), own.clone()])?, None),
                    Lookup::Import(dir, file) => {
                        let found = read(std::slice::from_ref(root))?;
                        let folder = import(dir, file, root, &found.1);
                        (found, Some(folder))
                    }
                    Lookup::Subfile => {
                        let found = from.iter().chain([root, own]).find_map(|base| read(std::slice::from_ref(base)))?;
                        let folder = (found.1 .0.parent()?.to_path_buf(), found.1 .1.parent()?.to_path_buf());
                        (found, Some(folder))
                    }
                    Lookup::Subimport(dir, file) => {
                        let (base, found) = subimport_bases(root, from, own, traced)
                            .into_iter()
                            .find_map(|base| Some((base.clone(), read(&[base])?)))?;
                        let folder = import(dir, file, &base, &found.1);
                        (found, Some(folder))
                    }
                };
                Some((*at, child, folder))
            })
            .collect()
    };

    // The mains (files with `\documentclass`, or the `\documentstyle` of old
    // papers, in a preamble file they read or their own) that read each file,
    // itself included. A main another main reads is one of its chapters
    // (subfiles, standalone) or that preamble: a file's names are read from the
    // folders of the other mains that read it.
    let has_class: Vec<bool> = tex_files
        .iter()
        .zip(&excluded_per_file)
        .map(|((_, text), excluded)| {
            ["\\documentclass", "\\documentstyle"]
                .iter()
                .any(|command| text.match_indices(command).any(|(at, _)| !is_excluded(at, excluded)))
        })
        .collect();
    // Whether subfiles changes a paper's `\graphicspath`, which it does only
    // when graphicx is already loaded.
    let mut loads_subfiles: Vec<bool> = tex_files
        .iter()
        .zip(&names_per_file)
        .map(|((_, text), names)| {
            let loads = |package: &str| names.iter().position(|name| name.exts == ["sty"] && &text[name.range.clone()] == package);
            loads("subfiles").is_some_and(|at| loads("graphicx").map_or(true, |graphics| graphics < at))
        })
        .collect();
    let mut read_by: Vec<Vec<usize>> = vec![Vec::new(); tex_files.len()];
    for main in 0..tex_files.len() {
        let mut seen: Vec<Vec<Vec<Folder>>> = vec![Vec::new(); tex_files.len()];
        let mut read = vec![(main, Vec::new())];
        let mut next = 0;
        while let Some((idx, from)) = read.get(next).cloned() {
            next += 1;
            read.extend(
                children_of(idx, &file_dirs[main], &from, true)
                    .into_iter()
                    .map(|(_, child, import)| (child, import_folders(import, &from)))
                    .filter(|(child, from)| {
                        let new = seen[*child].len() < MAX_IMPORT_PATHS && !seen[*child].contains(from);
                        if new {
                            seen[*child].push(from.clone());
                        }
                        new
                    }),
            );
        }
        loads_subfiles[main] |= read.iter().any(|(idx, _)| loads_subfiles[*idx]);
        if read.iter().any(|(idx, _)| has_class[*idx]) {
            for (idx, _) in read {
                if read_by[idx].last() != Some(&main) {
                    read_by[idx].push(main);
                }
            }
        }
    }
    let children = |idx: usize, root: &Folder, from: &[Folder]| children_of(idx, root, from, !read_by[idx].is_empty());
    // The figure folders a `\graphicspath` in `idx` sets.
    let set_graphics_path = |idx: usize, root: &Folder, from: &[Folder], subfiles: bool, dirs: &[String]| -> FigurePaths {
        let starts = graphics_starts(root, from, &file_dirs[idx], subfiles);
        // Which one holds is not known for a file no main is seen to read.
        let taken = if read_by[idx].is_empty() { starts.len() } else { 1 };
        let folders = dirs
            .iter()
            .flat_map(|dir| {
                let found: Vec<Folder> = starts.iter().filter_map(|base| graphics_folder(dir, base)).take(taken).collect();
                if found.is_empty() { vec![joined(&starts[0], dir, dir)] } else { found }
            })
            .collect();
        (from.first().filter(|_| subfiles).cloned().into_iter().collect(), folders)
    };
    // Pre-parse TeX group scopes and `\graphicspath` events for each file once.
    let scope_events_per_file: Vec<Vec<(usize, GraphicsScopeEvent)>> = blanked_per_file
        .iter()
        .zip(&excluded_per_file)
        .zip(&inputs)
        .map(|((blanked, excluded), inputs)| {
            // Groups count around these only: a plot's `.pgf` holds millions.
            if inputs.is_empty() && !blanked.contains("\\graphicspath") {
                return Vec::new();
            }
            extract_graphics_scope_events(blanked, excluded)
        })
        .collect();

    // Trace each top-level main independently so per-main `(root_dir, graphics_timeline)`
    // contexts never cross-contaminate sibling papers (R14L-48).
    let mut file_contexts: Vec<Vec<Reader>> = vec![Vec::new(); tex_files.len()];
    let top_level_mains: Vec<usize> = (0..tex_files.len())
        .filter(|&main| read_by[main] == [main])
        .collect();

    #[allow(clippy::too_many_arguments)]
    fn trace_main_graphics(
        idx: usize,
        root_dir: &Folder,
        from: &[Folder],
        entry_gp: FigurePaths,
        depth: usize,
        scope_events_per_file: &[Vec<(usize, GraphicsScopeEvent)>],
        children: &dyn Fn(usize, &Folder, &[Folder]) -> Vec<Child>,
        set_graphics_path: &dyn Fn(usize, &Folder, &[Folder], bool, &[String]) -> FigurePaths,
        subfiles: bool,
        visiting: &mut HashSet<usize>,
        exit_cache: &mut std::collections::HashMap<(usize, Vec<Folder>, FigurePaths), FigurePaths>,
        file_contexts: &mut [Vec<Reader>],
    ) -> FigurePaths {
        let key = (idx, from.to_vec(), entry_gp.clone());
        if let Some(cached) = exit_cache.get(&key) {
            return cached.clone();
        }
        let paths = exit_cache.keys().filter(|(file, ..)| *file == idx).count();
        if depth >= 16 || paths >= MAX_IMPORT_PATHS || !visiting.insert(idx) {
            return entry_gp;
        }
        enum Step {
            Scope(GraphicsScopeEvent),
            Include(usize, Option<Folder>),
        }
        let mut steps: Vec<(usize, u8, Step)> = scope_events_per_file[idx]
            .iter()
            .map(|(off, ev)| (*off, 0u8, Step::Scope(ev.clone())))
            .collect();
        for (at, child_idx, import) in children(idx, root_dir, from) {
            if child_idx != idx {
                steps.push((at, 1u8, Step::Include(child_idx, import)));
            }
        }
        steps.sort_by_key(|(off, ord, _)| (*off, *ord));

        let mut stack: Vec<FigurePaths> = vec![entry_gp.clone()];
        let mut timeline: GraphicsTimeline = vec![(0, entry_gp.clone())];
        for (off, _, step) in steps {
            match step {
                Step::Scope(GraphicsScopeEvent::Push) => {
                    let top = stack.last().cloned().unwrap_or_default();
                    stack.push(top);
                }
                Step::Scope(GraphicsScopeEvent::Pop) => {
                    if stack.len() > 1 {
                        let prev = stack.pop().unwrap();
                        let cur = stack.last().unwrap();
                        if cur != &prev {
                            timeline.push((off, cur.clone()));
                        }
                    }
                }
                Step::Scope(GraphicsScopeEvent::Set(dirs)) => {
                    let set = set_graphics_path(idx, root_dir, from, subfiles, &dirs);
                    *stack.last_mut().unwrap() = set.clone();
                    timeline.push((off, set));
                }
                Step::Include(child_idx, import) => {
                    let cur = stack.last().cloned().unwrap_or_default();
                    // An `\import` puts its folder before the list, and the list back after it.
                    let imported = import.is_some();
                    let entry = (import_folders(import.clone(), &cur.0), cur.1.clone());
                    let after = trace_main_graphics(
                        child_idx,
                        root_dir,
                        &import_folders(import, from),
                        entry,
                        depth + 1,
                        scope_events_per_file,
                        children,
                        set_graphics_path,
                        subfiles,
                        visiting,
                        exit_cache,
                        file_contexts,
                    );
                    if !imported && after != cur {
                        *stack.last_mut().unwrap() = after.clone();
                        timeline.push((off + 1, after));
                    }
                }
            }
        }
        visiting.remove(&idx);
        let ctx = (root_dir.clone(), from.to_vec(), timeline, subfiles);
        if !file_contexts[idx].contains(&ctx) {
            file_contexts[idx].push(ctx);
        }
        let exit_gp = stack.last().cloned().unwrap_or_default();
        exit_cache.insert(key, exit_gp.clone());
        exit_gp
    }

    for main in top_level_mains {
        let root_dir = file_dirs[main].clone();
        let mut visiting = HashSet::new();
        let mut exit_cache = std::collections::HashMap::new();
        trace_main_graphics(
            main,
            &root_dir,
            &[],
            Default::default(),
            0,
            &scope_events_per_file,
            &children,
            &set_graphics_path,
            loads_subfiles[main],
            &mut visiting,
            &mut exit_cache,
            &mut file_contexts,
        );
    }
    for idx in 0..tex_files.len() {
        if file_contexts[idx].is_empty() {
            let mut visiting = HashSet::new();
            let mut exit_cache = std::collections::HashMap::new();
            trace_main_graphics(
                idx,
                &build_root,
                &[],
                Default::default(),
                0,
                &scope_events_per_file,
                &children,
                &set_graphics_path,
                false,
                &mut visiting,
                &mut exit_cache,
                &mut file_contexts,
            );
        }
    }

    let old_names = OldNames::new(&norm_moves);
    // What some command adds to a name.
    let named_exts = [IMG_EXTS, &["tex", "bib", "sty", "cls", "bst"]].concat();
    let mut plan = ReferenceUpdatePlan::default();
    for (idx, (file_path, text)) in tex_files.iter().enumerate() {
        let excluded = &excluded_per_file[idx];
        let file_dir = &file_dirs[idx];

        // The text for one name in one owning paper, when it changes; no text
        // where TeX could not read the new name.
        let name_edit = |(root, from, graphics_timeline, _): &Reader, name: &FileName, wanted: Option<&str>| -> Option<Option<String>> {
            let core = &text[name.range.clone()];
            let (folders, dirs) = active_graphics_paths_at(graphics_timeline, name.at);
            let dirs = if name.graphics { &dirs[..] } else { &[] };
            let mut bases: Vec<Folder> = if name.imports && !from.is_empty() {
                // Inside an `\import` its folders come first, and the
                // `\graphicspath` ones before the main's.
                let folders = if name.graphics { folders } else { from };
                folders.iter().chain(dirs).chain([root]).cloned().collect()
            } else {
                std::iter::once(root).chain(dirs).cloned().collect()
            };
            // Where no main is seen to read this file, a macro may read it
            // from its own folder.
            let guess = Some(file_dir).filter(|own| !bases.contains(own));
            let mut fallback = vec![file_dir.clone()];
            if text[name.at..].starts_with("\\subfile") {
                // It goes on from the innermost `\import` folder only.
                fallback.splice(0..0, bases.split_off(1));
            }
            if read_by[idx].is_empty() {
                bases.append(&mut fallback);
            }
            // `\input{"space here"}`: TeX drops the quotes, so the
            // name is read without them and written back with them, as
            // are the braces of `\includegraphics{{fig.v1}.pdf}`.
            let stem = if name.graphics { braced_stem(core) } else { None };
            let raw_file = match stem {
                Some((stem, rest)) => format!("{stem}{rest}"),
                None => crate::model::TeXProjectResolver::tex_file_name(core),
            };
            let (file, underscore_escape) = decode_tex_underscores(&raw_file)?;
            // `wanted` comes as it is written, with its quotes or braces.
            let wanted = wanted.map(|text| {
                let stripped = text.replace(['"', '{', '}'], "");
                decode_tex_underscores(&stripped).map_or(stripped, |(decoded, _)| decoded)
            });
            let Some(replaced) = rewrite_target_for_move(&file, name.exts, &bases, &fallback, wanted.as_deref(), guess, &norm_moves, &folded, &seen)? else {
                return Some(None);
            };
            // A space in the old name was read: biblatex's `\bibliography` keeps one.
            let lost = if file.contains(' ') { name.lost.trim_end() } else { name.lost };
            // Without braces a space ends the name, and pdfTeX reads no new accent or Hangul.
            let protect = name.bare && (replaced.contains(' ') || (file.is_ascii() && !replaced.is_ascii()));
            let format_part = |part: &str| match underscore_escape {
                Some(esc) => part.replace('_', esc),
                None => part.to_string(),
            };
            Some(is_tex_argument(&replaced, lost).then(|| match stem {
                Some((_, rest)) => {
                    let end = replaced.rfind('.').filter(|_| !rest.is_empty()).unwrap_or(replaced.len());
                    format!("{{{}}}{}", format_part(&replaced[..end]), format_part(&replaced[end..]))
                }
                None if protect => format!("{{{}}}", format_part(&replaced)),
                None if core.contains('"') => format!("\"{}\"", format_part(&replaced)),
                None => format_part(&replaced),
            }))
        };
        // The edits of the `\import`s and the `\graphicspath`s for one owning paper.
        let places = RefCell::new(BTreeSet::new());
        let edits_from = |(root, from, _, subfiles): &Reader| -> Vec<ReferenceEdit> {
            let guess = guessed_folder(file_dir, root, from);
            let mut edits: Vec<ReferenceEdit> = Vec::new();
            let blanked = blanked_per_file[idx].as_str();
            let scan_import_pair =
                |edits: &mut Vec<ReferenceEdit>, re: &Regex, bases: &[Folder]| {
                    for cap in re.captures_iter(blanked) {
                        if is_excluded(cap.get(0).unwrap().start(), excluded) {
                            continue;
                        }
                        let (dir, file) = (cap.get(1).unwrap(), cap.get(2).unwrap());
                        let (dir_core, file_core) = (dir.as_str().trim(), file.as_str().trim());
                        if file_core.is_empty() {
                            continue;
                        }
                        // The one folder it is read from, as the traversal has it.
                        let name = import_name(dir_core, file_core);
                        let bases = bases
                            .chunks(1)
                            .find(|base| resolve_included(&name, &["tex"], base).is_some())
                            .unwrap_or(bases);
                        seen.take();
                        let rewritten = rewrite_import(dir_core, file_core, bases, guess);
                        if seen.get().several {
                            places.borrow_mut().insert(dir.start());
                        }
                        let Some((new_dir, new_file)) = rewritten else { continue };
                        // One edit: half a name reads no file. An empty folder
                        // may still hold a comment: insert before it.
                        let lead = if dir_core.is_empty() { 0 } else { dir.as_str().len() - dir.as_str().trim_start().len() };
                        let (start, dir_end) = (dir.start() + lead, dir.start() + lead + dir_core.len());
                        let file_start = file.end() - file.as_str().trim_start().len();
                        let (between, end) = (&text[dir_end..file_start], file_start + file_core.len());
                        let readable = is_tex_argument(&new_dir, "") && is_tex_argument(&new_file, "");
                        let halves = usize::from(new_dir != dir_core) + usize::from(new_file != file_core);
                        edits.push((start, end, readable.then(|| format!("{new_dir}{between}{new_file}")), halves));
                    }
                };

            scan_import_pair(&mut edits, &re_import, std::slice::from_ref(root));
            scan_import_pair(&mut edits, &re_subimport, &subimport_bases(root, from, file_dir, !read_by[idx].is_empty()));

            // A `\graphicspath` entry naming a moved folder, or one inside
            // it, follows it; the figures found through it keep their names.
            for cap in re_graphicspath.captures_iter(blanked) {
                let (full, body) = (cap.get(0).unwrap(), cap.get(1).unwrap());
                if is_excluded(full.start(), excluded) {
                    continue;
                }
                for entry in re_graphicspath_entry.captures_iter(body.as_str()) {
                    let raw = entry.get(1).unwrap();
                    let written = raw.as_str().trim();
                    let dir = written.trim_end_matches('/');
                    if dir.is_empty() {
                        continue;
                    }
                    // The first folder where the entry was one.
                    let found = graphics_starts(root, from, file_dir, *subfiles)
                        .into_iter()
                        .find_map(|base| Some((graphics_folder(dir, &base)?, base)))
                        // As for names: one only the file's own folder has, and that stays.
                        .filter(|((before, after), base)| before != after || guess != Some(base))
                        .map(|((_, after), base)| (after, base.1));
                    let Some((after, base)) = found.filter(|(after, base)| lexical_normalize(&base.join(dir)) != *after) else {
                        continue;
                    };
                    let Some(mut new_entry) = relative_path_between(&base, &after) else { continue };
                    if written.ends_with('/') {
                        new_entry.push('/');
                    }
                    let s = body.start() + raw.start() + (raw.as_str().len() - raw.as_str().trim_start().len());
                    edits.push((s, s + written.len(), is_tex_argument(&new_entry, "").then_some(new_entry), 1));
                }
            }
            edits
        };
        let context_edits: Vec<Vec<ReferenceEdit>> = file_contexts[idx]
            .iter()
            .map(edits_from)
            .collect();
        let mut edits = context_edits[0].clone();
        let mut found_ambiguity = false;
        for other in &context_edits[1..] {
            if edits.iter().any(|edit| !other.contains(edit))
                || other.iter().any(|edit| !context_edits[0].contains(edit))
            {
                found_ambiguity = true;
            }
            edits.retain(|edit| other.contains(edit));
        }
        // The names that are dealt with: changed, reported, or read elsewhere.
        let mut settled: Vec<(usize, usize)> = context_edits.iter().flatten().map(|edit| (edit.0, edit.1)).collect();
        let text_at = |at: usize| &text[at..];
        for cap in [&re_import, &re_subimport].into_iter().flat_map(|re| re.captures_iter(&blanked_per_file[idx])) {
            if !cap[0][1..].contains(['\\', '#']) {
                settled.push((cap.get(1).unwrap().start(), cap.get(2).unwrap().end()));
            }
        }
        let mut outside = false;
        for name in &names_per_file[idx] {
            seen.take();
            let texts: Vec<_> = file_contexts[idx].iter().map(|reader| name_edit(reader, name, None)).collect();
            if seen.get().several {
                places.borrow_mut().insert(name.range.start);
            }
            let in_macro = text_at(name.range.start)[..name.range.len()].contains('#');
            if seen.get().file || !(name.graphics || in_macro) {
                settled.push((name.range.start, name.range.end));
            }
            let text = if texts.iter().all(|text| *text == texts[0]) {
                texts[0].clone()
            } else {
                // A name one paper needs may read the same file in all of them.
                let shared = texts.iter().flatten().flatten().find(|text| {
                    file_contexts[idx].iter().all(|reader| name_edit(reader, name, Some(text.as_str())).flatten().as_ref() == Some(*text))
                });
                found_ambiguity |= shared.is_none();
                shared.cloned().map(Some)
            };
            let climbs = |name: &str| name.trim_start_matches([' ', '"']).starts_with("../");
            let include = text_at(name.at).strip_prefix("\\include").is_some_and(|rest| !rest.starts_with(|c: char| c.is_ascii_alphabetic()));
            outside |= include
                && text.as_ref().is_some_and(|new| new.as_deref().is_some_and(climbs))
                && !climbs(text_at(name.range.start));
            edits.extend(text.map(|text| (name.range.start, name.range.end, text, 1)));
        }
        if outside {
            plan.outside_includes.push(file_path.clone());
        }
        if found_ambiguity {
            plan.ambiguous.push(file_path.clone());
        }
        if edits.iter().any(|(_, _, written, _)| written.is_none()) {
            plan.unwritable.push(file_path.clone());
        }
        let mut edits: Vec<(usize, usize, String, usize)> =
            edits.into_iter().filter_map(|(s, e, written, changed)| Some((s, e, written?, changed))).collect();

        // `% !TeX root = ...` and the main a subfiles chapter names in its
        // class option resolve relative to the file's own directory.
        // If this file itself moved to a different directory, rebase its
        // relative root line from its old directory to its new directory.
        let (old_file_dir, file_dir) = file_dir;
        let hints = re_root_magic.captures_iter(text).map(|cap| (cap.get(2).unwrap(), false));
        let options = re_subfiles_main.captures_iter(&blanked_per_file[idx]).map(|cap| (cap.get(1).unwrap(), true));
        for (target, option) in hints.chain(options) {
            settled.push((target.start(), target.end()));
            let raw = target.as_str();
            let trimmed = raw.trim();
            let quoted = trimmed.len() >= 2 && trimmed.starts_with('"') && trimmed.ends_with('"');
            let core = if quoted {
                &trimmed[1..trimmed.len() - 1]
            } else {
                trimmed
            };
            // A name with a macro in it is only known after expansion.
            if option && core.contains('\\') {
                continue;
            }
            let replaced = if old_file_dir != file_dir && !Path::new(core).is_absolute() {
                let names = reference_names(core, &["tex"]);
                let found = names
                    .iter()
                    .find_map(|(name, ext)| {
                        let before = lexical_normalize(&old_file_dir.join(name));
                        if let Some(after) = moved_lookup(&before) {
                            if !norm_moves
                                .iter()
                                .any(|(_, np)| np.is_dir() && after.starts_with(np) && !after.is_file())
                            {
                                return Some((after, *ext));
                            }
                        }
                        before.is_file().then_some((before, *ext))
                    });
                // TeX finds such an option its own way, as from the folder of the build.
                if option && found.is_none() {
                    continue;
                }
                let resolved_target = found.unwrap_or_else(|| (lexical_normalize(&old_file_dir.join(core)), None));
                relative_path_between(file_dir, &resolved_target.0).and_then(|rel| {
                    let candidate = match resolved_target.1 {
                        Some(ext) => strip_extension_ci(&rel, ext).to_string(),
                        None => rel,
                    };
                    (candidate != core).then_some(candidate)
                })
            } else {
                rewrite_target_for_move(core, &["tex"], &[(file_dir.clone(), file_dir.clone())], &[], None, None, &norm_moves, &folded, &seen).flatten()
            };
            if let Some(replaced) = replaced {
                // LaTeX drops a space from an option, and a comma or `]` ends it.
                let lost = if core.contains(' ') { ",]" } else { ",] " };
                if option && !is_tex_argument(&replaced, lost) {
                    if plan.unwritable.last() != Some(file_path) {
                        plan.unwritable.push(file_path.clone());
                    }
                    continue;
                }
                let formatted = if quoted {
                    format!("\"{replaced}\"")
                } else {
                    replaced
                };
                let leading = raw.len() - raw.trim_start().len();
                let trailing = raw.len() - raw.trim_end().len();
                edits.push((target.start() + leading, target.end() - trailing, formatted, 1));
            }
        }

        let mut places = places.into_inner();
        // Never edited: the options and languages that LaTeX's own packages
        // load, and a file the app cannot write back in its encoding.
        let only_listed = |ext: &str| ["clo", "ldf"].iter().any(|known| ext.eq_ignore_ascii_case(known));
        if !edits.is_empty()
            && (file_path.extension().and_then(|e| e.to_str()).is_some_and(only_listed) || crate::model::is_not_utf8(file_path))
        {
            places.extend(edits.drain(..).map(|(start, ..)| start));
        }
        let folders_moved = file_contexts[idx].iter().any(|(root, from, timeline, _)| {
            let figures = timeline.iter().flat_map(|(_, (folders, dirs))| folders.iter().chain(dirs));
            from.iter().chain([root]).chain(figures).any(|(before, now)| before != now)
        });
        // Whether a name this planner cannot follow lost its file.
        let is_lost = |path: &WrittenPath| -> bool {
            let text = path.text.as_ref();
            let ext = Path::new(text).extension().and_then(|ext| ext.to_str()).unwrap_or_default();
            let has_folder = text.contains('/');
            let is_path = path.in_argument && (has_folder || named_exts.iter().any(|known| ext.eq_ignore_ascii_case(known)));
            // `//` starts what is left of a web address, on Windows a network path.
            if takes_a_key(path.command)
                || (text.starts_with("//") && !path.after_macro)
                || !(old_names.has_part_of(text, path.before_macro && has_folder) || (folders_moved && is_path))
                || settled.iter().any(|(start, end)| path.at < *end && *start < path.end)
            {
                return false;
            }
            // `../img/a.png` and `./img/a.png` end in `img/a.png`.
            let written: Vec<String> = lexical_normalize(Path::new(text.trim_start_matches('/')))
                .components()
                .filter_map(|part| Some(part.as_os_str().to_str().filter(|part| *part != "..")?.to_string()))
                .collect();
            let Some(name) = written.last() else { return false };
            // Whether `parts` are the last ones of the path `old`.
            let ends = |old: Option<&Path>, parts: &[String]| {
                let mut old = old.into_iter().flat_map(Path::iter).rev();
                parts.iter().rev().all(|part| old.next().is_some_and(|old| old.eq_ignore_ascii_case(part.as_str())))
            };
            // The folders it may be read from, for each paper. After a macro
            // only TeX knows them.
            let readers: Vec<(Vec<Folder>, Option<&Folder>)> = file_contexts[idx]
                .iter()
                .filter(|_| !path.after_macro)
                .map(|(root, from, timeline, _)| {
                    let (folders, dirs) = active_graphics_paths_at(timeline, path.at);
                    let own = &file_dirs[idx];
                    let bases = from.iter().chain([root]).chain(folders).chain(dirs).chain([own]).cloned().collect();
                    (bases, guessed_folder(own, root, from))
                })
                .collect();
            if path.before_macro {
                // A path ending immediately before another macro or parameter
                // (`pic/\name.png`, `pic/top\foo.png`, `pic/fig-#1`) is listed
                // when its folder moved, disappeared for a moved reader, or
                // matches a moved file's prefix in that folder; unrelated
                // words before macros (`foo\bar`) are ignored.
                if !path.in_argument || !has_folder {
                    return false;
                }
                let Some((folder, prefix)) = text.rsplit_once('/') else { return false };
                if path.after_macro {
                    let folder_parts: Vec<String> = lexical_normalize(Path::new(folder.trim_start_matches('/')))
                        .components()
                        .filter_map(|part| Some(part.as_os_str().to_str().filter(|part| *part != "..")?.to_string()))
                        .collect();
                    return !folder_parts.is_empty()
                        && (0..folder_parts.len()).any(|at| {
                            old_names.folders.get(&folder_parts[at].to_ascii_lowercase()).into_iter().flatten().any(|(old, _)| {
                                ends(old.parent(), &folder_parts[..at])
                            })
                        });
                }
                if folder.is_empty() {
                    return false;
                }
                let same_dir = |a: &Path, b: &Path| a == b || is_same_filesystem_entry(a, b);
                let prefix_lower = prefix.to_ascii_lowercase();
                for (bases, _) in &readers {
                    let mut existed_before = false;
                    let mut exists_after = false;
                    for (before, after) in bases {
                        let old_dir = lexical_normalize(&before.join(folder));
                        let now_dir = lexical_normalize(&after.join(folder));
                        if let Some(moved_dir) = moved_lookup(&old_dir) {
                            if !old_dir.exists() && moved_dir.is_dir() && !same_dir(&now_dir, &moved_dir) {
                                return true;
                            }
                            existed_before |= moved_dir.is_dir();
                        } else if old_dir.is_dir() && !arrived(&old_dir) {
                            existed_before = true;
                        }
                        exists_after |= now_dir.is_dir();
                        if !prefix_lower.is_empty() {
                            let prefix_lost = old_names.moved_files.iter().any(|(old, new)| {
                                old.parent().is_some_and(|parent| same_dir(parent, &old_dir))
                                    && old.file_name().and_then(|n| n.to_str()).is_some_and(|n| {
                                        n.to_ascii_lowercase().starts_with(&prefix_lower)
                                    })
                                    && !(new.parent().is_some_and(|parent| same_dir(parent, &now_dir))
                                        && new.file_name().zip(old.file_name()).is_some_and(|(a, b)| a.eq_ignore_ascii_case(b)))
                            });
                            if prefix_lost {
                                return true;
                            }
                        }
                    }
                    if folders_moved && existed_before && !exists_after {
                        return true;
                    }
                }
                return false;
            }
            let is_found = |exts: &[&str]| {
                readers.iter().any(|(bases, _)| {
                    let now: Vec<PathBuf> = bases.iter().map(|(_, now)| now.clone()).collect();
                    resolve_reference(text, exts, &now, &folded).is_some()
                })
            };
            let was_lost = |exts: &[&str]| {
                readers.iter().any(|(bases, own)| {
                    rewrite_target_for_move(text, exts, bases, &[], None, *own, &norm_moves, &folded, &seen).is_some()
                })
            };
            if folders_moved && is_path && was_lost(&named_exts) {
                return true;
            }
            let old_files = old_names.files.get(&name.to_ascii_lowercase()).filter(|_| !text.ends_with('/'));
            let file = old_files.into_iter().flatten().any(|old| {
                let ext = old.extension().and_then(|ext| ext.to_str()).unwrap_or_default();
                let full = old.file_name().is_some_and(|old| old.eq_ignore_ascii_case(name.as_str()));
                let named = match full {
                    true => has_folder || path.in_argument,
                    // `algorithm` is a counter, not the package that made it.
                    false if !has_folder && needs_extension(&[ext]) => false,
                    false => has_folder || (path.whole && old.file_stem().is_some_and(|stem| stem.eq_ignore_ascii_case(name.as_str()))),
                };
                let image = [ext];
                let exts = if IMG_EXTS.iter().any(|known| ext.eq_ignore_ascii_case(known)) { IMG_EXTS } else { &image };
                // A bare word is a file where it named one, or where a macro of
                // the project or `\tikzsetnextfilename` may add the folder.
                let word = !full && !has_folder;
                let adds_folder = path.after_macro || own_macros.contains(path.command) || path.command.contains("file");
                named
                    && !(word && takes_a_word(path.command))
                    && ends(old.parent(), &written[..written.len() - 1])
                    && (was_lost(exts) || ((!word || adds_folder) && !is_found(exts)))
            });
            file || (0..written.len()).any(|at| {
                let rest = written[at + 1..].join("/");
                old_names.folders.get(&written[at].to_ascii_lowercase()).into_iter().flatten().any(|(old, new)| {
                    if !ends(old.parent(), &written[..at]) {
                        return false;
                    }
                    if rest.is_empty() {
                        // The folder alone is known by where it was.
                        return (text.ends_with('/') || (path.whole && DEFINITIONS.contains(&path.command)))
                            && readers.iter().any(|(bases, _)| bases.iter().any(|(before, _)| lexical_normalize(&before.join(text)) == *old));
                    }
                    let moved_too = new.join(&rest).exists()
                        || !folded.now(&new.join(&rest)).is_empty()
                        || resolve_reference(&rest, &named_exts, std::slice::from_ref(new), &folded).is_some();
                    moved_too && (was_lost(&named_exts) || !is_found(&named_exts))
                })
            })
        };
        written_paths(&blanked_per_file[idx], |path| {
            if is_lost(&path) {
                places.insert(path.at);
            }
        });
        let lines = tex_domain::line_end::lines_with_breaks(text)
            .enumerate()
            .filter(|(_, (start, _, end))| places.range(start..end).next().is_some())
            .map(|(line, _)| line + 1);
        plan.lost_names.extend(lines.map(|line| (file_path.clone(), line)));

        if edits.is_empty() {
            continue;
        }
        edits.sort_by_key(|e| e.0);
        // Apply right-to-left so earlier byte offsets stay valid.
        let mut updated = text.clone();
        let mut count = 0usize;
        let mut last_start = usize::MAX;
        for (start, end, replacement, changed) in edits.into_iter().rev() {
            if end <= last_start && start <= end && end <= updated.len() {
                updated.replace_range(start..end, &replacement);
                last_start = start;
                count += changed;
            }
        }
        if count > 0 && updated != *text {
            plan.updates.push(FileReferenceUpdate {
                file: file_path.clone(),
                replacements: count,
                original_text: text.clone(),
                updated_text: updated,
            });
        }
    }
    plan
}

// ─── Terminal cd command formatting ─────────────────────────────────────────

pub fn local_cd_command(
    dir: &Path,
    is_windows: bool,
    windows_shell: Option<&str>,
) -> Result<String, WorkspaceOpError> {
    cd_for_shell(dir, is_windows.then(|| crate::compat::windows_shell(windows_shell)))
}

pub(crate) fn cd_for_shell(
    dir: &Path,
    shell: Option<crate::compat::WindowsShell>,
) -> Result<String, WorkspaceOpError> {
    use crate::compat::WindowsShell;
    let clean = strip_verbatim_prefix(dir);
    let text = clean.to_str().ok_or_else(|| {
        WorkspaceOpError::InvalidName("The terminal requires a Unicode folder name.".into())
    })?;
    if text.chars().any(|c| c == '\r' || c == '\n' || c == '\0') {
        return Err(WorkspaceOpError::InvalidName(
            "Directory path contains control characters.".into(),
        ));
    }
    match shell {
        Some(WindowsShell::Other) => Err(WorkspaceOpError::InvalidName(
            "Pitex cannot change folders in this shell. Choose cmd, PowerShell, Git Bash or WSL.".into(),
        )),
        Some(WindowsShell::Cmd) if text.contains(['%', '"']) => Err(WorkspaceOpError::InvalidName(
            "cmd.exe cannot safely open folders containing '%' or '\"'; switch the terminal shell to PowerShell.".into(),
        )),
        Some(shell) => Ok(crate::compat::windows_command_in_dir("", Some(&clean), shell)),
        None => Ok(crate::compat::unix_command_in_dir("", Some(&clean))),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn pasted_image_name_skips_taken_names_case_insensitively() {
        use std::collections::HashSet;
        assert_eq!(super::pasted_image_name(&HashSet::new()), "pasted-1.png");
        let taken: HashSet<String> = ["pasted-1.png", "Pasted-2.PNG", "pasted-4.png"].map(String::from).into();
        assert_eq!(super::pasted_image_name(&taken), "pasted-3.png");
    }

    use super::*;

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(tag: &str) -> Self {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let dir = std::env::temp_dir().join(format!(
                "pitex-ws-ops-{tag}-{}-{nanos}",
                std::process::id()
            ));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn selection_supports_single_ctrl_toggle_shift_range_select_all_and_top_level_dedup() {
        let order: Vec<String> = [
            "chapters",
            "chapters/intro.tex",
            "chapters/methods.tex",
            "figures",
            "figures/plot.png",
            "main.tex",
        ]
        .into_iter()
        .map(String::from)
        .collect();

        let mut sel = WorkspaceSelection::default();
        sel.select_single("chapters");
        assert_eq!(sel.selected_paths(), vec!["chapters"]);

        // Shift-range selects chapters through figures.
        sel.select_range(&order, "figures");
        assert_eq!(sel.len(), 4);
        // Effective targets collapse children under selected `chapters`.
        assert_eq!(sel.effective_targets(Some("chapters")), vec!["chapters", "figures"]);

        sel.toggle("chapters");
        assert!(!sel.is_selected("chapters"));
        assert_eq!(
            sel.effective_targets(Some("figures")),
            vec!["chapters/intro.tex", "chapters/methods.tex", "figures"]
        );

        // Right-clicking an unselected item targets only that item.
        assert_eq!(sel.effective_targets(Some("main.tex")), vec!["main.tex"]);

        // Keyboard navigation Up/Down and Shift+Down.
        sel.select_single("chapters/intro.tex");
        assert_eq!(sel.move_focus(&order, 1, false).as_deref(), Some("chapters/methods.tex"));
        assert_eq!(sel.selected_paths(), vec!["chapters/methods.tex"]);
        assert_eq!(sel.move_focus(&order, 1, true).as_deref(), Some("figures"));
        assert_eq!(sel.selected_paths(), vec!["chapters/methods.tex", "figures"]);

        // Ctrl+A selects all visible rows.
        sel.select_all(&order);
        assert_eq!(sel.len(), order.len());
        assert_eq!(sel.effective_targets(None), vec!["chapters", "figures", "main.tex"]);
    }

    #[test]
    fn menu_items_reflect_local_vs_remote_and_file_vs_folder_vs_multi() {
        let tex_target = MenuTarget::SingleFile {
            rel_path: "main.tex".into(),
            is_tex: true,
            is_pinned_main: false,
        };
        let local_items = menu_items_for(&tex_target, false, true);
        let actions: Vec<_> = local_items.iter().map(|i| i.action).collect();
        assert!(actions.contains(&WorkspaceMenuAction::SetAsMainFile));
        assert!(actions.contains(&WorkspaceMenuAction::ShowInFileManager));
        assert!(actions.contains(&WorkspaceMenuAction::OpenWithDefaultApp));
        assert!(actions.contains(&WorkspaceMenuAction::OpenInTerminal));
        assert!(local_items.iter().all(|i| i.enabled));

        let remote_items = menu_items_for(&tex_target, true, true);
        let reveal = remote_items
            .iter()
            .find(|i| i.action == WorkspaceMenuAction::ShowInFileManager)
            .unwrap();
        assert!(!reveal.enabled);
        assert!(reveal.unavailable_reason.is_some());
        let open_default = remote_items
            .iter()
            .find(|i| i.action == WorkspaceMenuAction::OpenWithDefaultApp)
            .unwrap();
        assert!(!open_default.enabled);
        // Remote file ops and terminal stay enabled.
        for action in [
            WorkspaceMenuAction::NewFile,
            WorkspaceMenuAction::NewFolder,
            WorkspaceMenuAction::Rename,
            WorkspaceMenuAction::Duplicate,
            WorkspaceMenuAction::MoveToTrash,
            WorkspaceMenuAction::OpenInTerminal,
            WorkspaceMenuAction::CopyPath,
            WorkspaceMenuAction::CopyRelativePath,
            WorkspaceMenuAction::SetAsMainFile,
        ] {
            let item = remote_items.iter().find(|i| i.action == action).unwrap();
            assert!(item.enabled, "{action:?} should be enabled on remote projects");
        }

        // Multi-select hides single-item Rename and SetAsMainFile.
        let multi = MenuTarget::Multiple {
            rel_paths: vec!["a.tex".into(), "b.tex".into()],
        };
        let multi_actions: Vec<_> = menu_items_for(&multi, false, true)
            .into_iter()
            .map(|i| i.action)
            .collect();
        assert!(!multi_actions.contains(&WorkspaceMenuAction::Rename));
        assert!(!multi_actions.contains(&WorkspaceMenuAction::SetAsMainFile));
        assert!(multi_actions.contains(&WorkspaceMenuAction::MoveToTrash));
        assert!(multi_actions.contains(&WorkspaceMenuAction::CopyRelativePath));
    }

    #[test]
    fn copy_in_detects_conflicts_and_honors_keep_both_skip_replace_and_cancel() {
        let project = TempDir::new("copy-proj");
        let external = TempDir::new("copy-ext");
        let figs = project.0.join("figures");
        std::fs::create_dir_all(&figs).unwrap();
        std::fs::write(figs.join("plot.png"), "old").unwrap();

        let src_conflict = external.0.join("plot.png");
        let src_fresh = external.0.join("new.png");
        std::fs::write(&src_conflict, "new-bytes").unwrap();
        std::fs::write(&src_fresh, "fresh-bytes").unwrap();

        let plan = plan_copy_in(&[src_conflict.clone(), src_fresh.clone()], &figs, &project.0).unwrap();
        assert!(plan[0].conflict);
        assert!(!plan[1].conflict);

        // Cancel touches nothing.
        let mut trashed = Vec::new();
        let (created, error) = execute_copy_in(&plan, ConflictChoice::Cancel, &mut |p| {
            trashed.push(p.to_path_buf());
            Ok(())
        });
        assert!(error.is_none());
        assert!(created.is_empty());
        assert_eq!(std::fs::read_to_string(figs.join("plot.png")).unwrap(), "old");
        assert!(!figs.join("new.png").exists());

        // Skip keeps existing untouched and copies only fresh file.
        let (created, _) = execute_copy_in(&plan, ConflictChoice::Skip, &mut |_| Ok(()));
        assert_eq!(created.len(), 1);
        assert_eq!(std::fs::read_to_string(figs.join("plot.png")).unwrap(), "old");
        assert_eq!(std::fs::read_to_string(figs.join("new.png")).unwrap(), "fresh-bytes");

        // KeepBoth writes `plot (1).png` without touching `plot.png`.
        let plan2 = plan_copy_in(std::slice::from_ref(&src_conflict), &figs, &project.0).unwrap();
        let (created, _) = execute_copy_in(&plan2, ConflictChoice::KeepBoth, &mut |_| Ok(()));
        assert_eq!(created, vec![figs.join("plot (1).png")]);
        assert_eq!(std::fs::read_to_string(figs.join("plot.png")).unwrap(), "old");
        assert_eq!(std::fs::read_to_string(figs.join("plot (1).png")).unwrap(), "new-bytes");

        // Replace calls trash_existing before overwriting.
        let (created, error) = execute_copy_in(&plan2, ConflictChoice::Replace, &mut |p| {
            trashed.push(p.to_path_buf());
            std::fs::remove_file(p).map_err(|e| e.to_string())
        });
        assert!(error.is_none());
        assert_eq!(trashed, vec![figs.join("plot.png")]);
        assert_eq!(created, vec![figs.join("plot.png")]);
        assert_eq!(std::fs::read_to_string(figs.join("plot.png")).unwrap(), "new-bytes");
    }

    #[test]
    fn move_rejects_folder_into_itself_and_never_overwrites_silently() {
        let project = TempDir::new("move-proj");
        std::fs::create_dir_all(project.0.join("a/sub")).unwrap();
        std::fs::create_dir_all(project.0.join("b")).unwrap();
        std::fs::write(project.0.join("a/ch.tex"), "a-text").unwrap();
        std::fs::write(project.0.join("b/ch.tex"), "b-text").unwrap();

        let err = plan_move(&[project.0.join("a")], &project.0.join("a/sub"), &project.0).unwrap_err();
        assert!(matches!(err, WorkspaceOpError::CannotMoveIntoSelf { .. }));

        let plan = plan_move(&[project.0.join("a/ch.tex")], &project.0.join("b"), &project.0).unwrap();
        assert_eq!(plan.len(), 1);
        assert!(plan[0].conflict);

        let (moved, _) = execute_move(&plan, ConflictChoice::KeepBoth, &mut |_| Ok(()));
        assert_eq!(moved.len(), 1);
        assert!(moved[0].1.ends_with("ch (1).tex"));
        assert_eq!(std::fs::read_to_string(project.0.join("b/ch.tex")).unwrap(), "b-text");
        assert_eq!(std::fs::read_to_string(project.0.join("b/ch (1).tex")).unwrap(), "a-text");
    }

    #[test]
    fn a_failed_item_never_stops_or_hides_the_rest_of_a_batch() {
        let project = TempDir::new("partial");
        std::fs::create_dir_all(project.0.join("b")).unwrap();
        std::fs::write(project.0.join("kept.tex"), "kept").unwrap();
        let op = |name: &str| TransferOp {
            source: project.0.join(name),
            dest: project.0.join("b").join(name),
            conflict: false,
            is_dir: false,
            seen: None,
        };
        let ops = [op("vanished.tex"), op("kept.tex")];

        let (copied, error) = execute_copy_in(&ops, ConflictChoice::Skip, &mut |_| Ok(()));
        assert!(error.is_some());
        assert_eq!(copied, vec![project.0.join("b/kept.tex")]);
        std::fs::remove_file(project.0.join("b/kept.tex")).unwrap();

        let (moved, error) = execute_move(&ops, ConflictChoice::Skip, &mut |_| Ok(()));
        assert!(error.is_some());
        assert_eq!(moved, vec![(project.0.join("kept.tex"), project.0.join("b/kept.tex"))]);
        assert_eq!(std::fs::read_to_string(project.0.join("b/kept.tex")).unwrap(), "kept");
    }

    #[test]
    fn latex_drop_insertion_generates_input_include_includegraphics_and_bibliography() {
        let project = TempDir::new("drop-tex");
        std::fs::create_dir_all(project.0.join("chapters")).unwrap();
        std::fs::create_dir_all(project.0.join("figures")).unwrap();
        let main = project.0.join("main.tex");
        let intro = project.0.join("chapters/intro.tex");
        let plot = project.0.join("figures/plot.png");
        let refs = project.0.join("refs.bib");
        for f in [&main, &intro, &plot, &refs] {
            std::fs::write(f, "").unwrap();
        }

        // Standard document: \input, \includegraphics, \bibliography.
        let inserted = latex_insertion_for_drop(
            &[intro.clone(), plot.clone(), refs.clone(), main.clone()],
            &main,
            &project.0,
            "\\documentclass{article}\n\\begin{document}\n\\end{document}\n",
        )
        .0.unwrap();
        assert_eq!(
            inserted,
            "\\input{chapters/intro}\n\\includegraphics{figures/plot.png}\n\\bibliography{refs}"
        );

        // Document using \include and biblatex: \include + \addbibresource with .bib.
        let inserted_biblatex = latex_insertion_for_drop(
            &[intro.clone(), refs.clone()],
            &main,
            &project.0,
            "\\usepackage{biblatex}\n\\include{chapters/abstract}\n",
        )
        .0.unwrap();
        assert_eq!(
            inserted_biblatex,
            "\\include{chapters/intro}\n\\addbibresource{refs.bib}"
        );

        // Subfile resolves relative to its own directory (emits `../`).
        let inserted_subfile = latex_insertion_for_drop(
            &[plot.clone()],
            &intro,
            &project.0,
            "\\documentclass[../main.tex]{subfiles}\n",
        )
        .0.unwrap();
        assert_eq!(inserted_subfile, "\\includegraphics{../figures/plot.png}");
    }

    #[test]
    fn a_drop_leaves_out_a_file_whose_name_tex_cannot_read() {
        let project = TempDir::new("drop-unsafe");
        let main = project.0.join("main.tex");
        let names = ["growth 50%.png", "results#1.tex", "refs,2026.bib", "my refs.bib", "a}b.pdf", "growth 50.png", "refs,2026.tex"];
        for name in ["main.tex"].iter().chain(&names) {
            std::fs::write(project.0.join(name), "").unwrap();
        }
        let dropped: Vec<PathBuf> = names.iter().map(|name| project.0.join(name)).collect();
        let (inserted, unwritable) = latex_insertion_for_drop(&dropped, &main, &project.0, "\\documentclass{article}\n");
        assert_eq!(inserted.as_deref(), Some("\\includegraphics{growth 50.png}\n\\input{refs,2026}"));
        assert_eq!(unwritable, dropped[..5]);
        // biblatex reads one resource per command: a comma or a space is part of its name.
        let (inserted, unwritable) = latex_insertion_for_drop(&dropped[2..4], &main, &project.0, "\\addbibresource{x.bib}\n");
        assert_eq!(
            (inserted.as_deref(), unwritable.len()),
            (Some("\\addbibresource{refs,2026.bib}\n\\addbibresource{my refs.bib}"), 0)
        );
    }

    #[test]
    fn a_markdown_drop_wraps_a_target_with_spaces_or_parentheses_in_angle_brackets() {
        let project = TempDir::new("drop-md");
        let notes = project.0.join("notes.md");
        std::fs::write(&notes, "# Notes\n").unwrap();
        let dropped: Vec<PathBuf> = ["Screenshot from 2026-12-22.png", "plan (v2).txt", "a<b>.png", "figs/plot.png"]
            .iter()
            .map(|name| project.0.join(name))
            .collect();
        let (inserted, unwritable) = latex_insertion_for_drop(&dropped, &notes, &project.0, "# Notes\n");
        assert_eq!(
            inserted.as_deref(),
            Some(
                "![Screenshot from 2026-12-22](<Screenshot from 2026-12-22.png>)\n[plan (v2).txt](<plan (v2).txt>)\n\
                 ![a<b>](<a\\<b\\>.png>)\n![plot](figs/plot.png)"
            )
        );
        assert!(unwritable.is_empty());
        // CommonMark reads a backslash before punctuation as an escape.
        #[cfg(unix)]
        assert_eq!(
            latex_insertion_for_drop(&[project.0.join("a\\(1).png")], &notes, &project.0, "").0.as_deref(),
            Some("![a\\(1)](<a\\\\(1).png>)")
        );
    }

    #[test]
    fn reference_updater_rewrites_file_and_folder_moves_while_ignoring_comments() {
        let project = TempDir::new("ref-upd");
        let main = project.0.join("main.tex");
        let sub = project.0.join("chapters/part.tex");
        let source = concat!(
            "% !TeX root = main.tex\n",
            "\\documentclass{article}\n",
            "\\graphicspath{{figures/}}\n",
            "\\includeonly{chapters/intro, chapters/other}\n",
            "\\begin{document}\n",
            "% \\input{chapters/intro}\n",
            "\\input{chapters/intro}\n",
            "\\include{chapters/intro.tex}\n",
            "\\includegraphics[width=0.5\\textwidth]{plot}\n",
            "\\includegraphics{figures/plot.png}\n",
            "\\bibliography{refs, extra}\n",
            "\\addbibresource{refs.bib}\n",
            "\\begin{verbatim}\n\\input{chapters/intro}\n\\end{verbatim}\n",
            "\\end{document}\n"
        );
        let sub_source = "% !TeX root = ../main.tex\n\\input{chapters/intro}\n";

        let moves = vec![
            (
                project.0.join("chapters/intro.tex"),
                project.0.join("chapters/background.tex"),
            ),
            (
                project.0.join("figures/plot.png"),
                project.0.join("figures/chart.png"),
            ),
            (project.0.join("refs.bib"), project.0.join("sources.bib")),
        ];
        let updates = plan_reference_updates(
            &moves,
            &project.0,
            &[
                (main.clone(), source.to_string()),
                (sub.clone(), sub_source.to_string()),
            ],
        ).updates;
        assert_eq!(updates.len(), 2);
        let main_upd = updates.iter().find(|u| u.file == main).unwrap();
        assert_eq!(main_upd.replacements, 7);
        assert!(main_upd.updated_text.contains("% \\input{chapters/intro}\n"));
        assert!(main_upd.updated_text.contains("\\includeonly{chapters/background, chapters/other}"));
        assert!(main_upd.updated_text.contains("\n\\input{chapters/background}\n"));
        assert!(main_upd.updated_text.contains("\\include{chapters/background.tex}"));
        assert!(main_upd.updated_text.contains("\\includegraphics[width=0.5\\textwidth]{chart}"));
        assert!(main_upd.updated_text.contains("\\includegraphics{figures/chart.png}"));
        assert!(main_upd.updated_text.contains("\\bibliography{sources, extra}"));
        assert!(main_upd.updated_text.contains("\\addbibresource{sources.bib}"));
        assert!(main_upd
            .updated_text
            .contains("\\begin{verbatim}\n\\input{chapters/intro}\n\\end{verbatim}"));

        // Folder rename rewrites every descendant reference.
        let dir_moves = vec![(project.0.join("chapters"), project.0.join("sections"))];
        let dir_updates = plan_reference_updates(
            &dir_moves,
            &project.0,
            &[(main.clone(), "\\input{chapters/intro}\n".to_string())],
        ).updates;
        assert_eq!(dir_updates.len(), 1);
        assert_eq!(dir_updates[0].updated_text, "\\input{sections/intro}\n");
    }

    #[test]
    fn create_rename_duplicate_validate_names_and_prevent_overwrites() {
        let project = TempDir::new("crud");
        assert!(validate_entry_name("").is_err());
        assert!(validate_entry_name("..").is_err());
        assert!(validate_entry_name("a/b.tex").is_err());
        assert!(validate_entry_name("a\\b.tex").is_err());

        let folder = create_new_folder(&project.0, "sections", &project.0).unwrap();
        assert!(folder.is_dir());
        assert!(matches!(
            create_new_folder(&project.0, "sections", &project.0),
            Err(WorkspaceOpError::AlreadyExists(_))
        ));

        let file = create_new_file(&folder, "intro.tex", &project.0).unwrap();
        std::fs::write(&file, "content").unwrap();
        assert!(matches!(
            create_new_file(&folder, "intro.tex", &project.0),
            Err(WorkspaceOpError::AlreadyExists(_))
        ));

        let (dup1, partial) = duplicate_entry(&file, &project.0, &|from, to| std::fs::copy(from, to)).unwrap();
        assert!(partial.is_none());
        let (dup2, _) = duplicate_entry(&file, &project.0, &|from, to| std::fs::copy(from, to)).unwrap();
        assert!(dup1.ends_with("intro copy.tex"));
        assert!(dup2.ends_with("intro copy 2.tex"));
        assert_eq!(std::fs::read_to_string(&dup1).unwrap(), "content");

        // A folder copied while a document in it is saved: the temporary file
        // of the save stays behind, and is no part of the folder to report.
        write(&project.0.join("parts/one.tex"), "one");
        write(&project.0.join("parts/.pitex-c3bd53ae.tmp"), "half");
        write(&project.0.join("parts/.pitex-notes"), "kept");
        let (dup, partial) = duplicate_entry(&project.0.join("parts"), &project.0, &|from, to| std::fs::copy(from, to)).unwrap();
        assert!(partial.is_none());
        assert!(dup.join("one.tex").exists() && dup.join(".pitex-notes").exists());
        assert!(!dup.join(".pitex-c3bd53ae.tmp").exists());

        let renamed = rename_entry(&dup2, "overview.tex", &project.0).unwrap();
        assert!(renamed.ends_with("overview.tex"));
        assert!(!dup2.exists());
        assert!(matches!(
            rename_entry(&renamed, "intro.tex", &project.0),
            Err(WorkspaceOpError::AlreadyExists(_))
        ));
    }

    #[test]
    fn local_cd_command_handles_unix_cmd_and_powershell_and_rejects_injection() {
        assert_eq!(
            local_cd_command(Path::new("/tmp/my 'paper'"), false, None).unwrap(),
            "cd -- '/tmp/my '\\''paper'\\'''"
        );
        assert!(local_cd_command(Path::new("/tmp/bad\nrm -rf /"), false, None).is_err());
        assert_eq!(
            local_cd_command(Path::new(r"\\?\C:\Users\me\paper"), true, None).unwrap(),
            r#"cd /d "C:\Users\me\paper""#
        );
        assert_eq!(
            local_cd_command(Path::new(r"\\?\UNC\server\share\paper"), true, None).unwrap(),
            r#"popd 2>nul & pushd "\\server\share\paper""#
        );
        assert!(local_cd_command(Path::new(r"C:\Users\100%\paper"), true, None).is_err());
        assert_eq!(
            local_cd_command(Path::new(r"\\?\C:\Users\me\O'Neil"), true, Some("pwsh.exe"))
                .unwrap(),
            "Set-Location -LiteralPath 'C:\\Users\\me\\O''Neil'"
        );
        assert_eq!(
            local_cd_command(Path::new(r"\\?\C:\Users\me\O'Neil"), true, Some(r"C:\Git\bin\bash.exe")).unwrap(),
            r"cd -- 'C:\Users\me\O'\''Neil'"
        );
    }

    #[test]
    fn open_in_terminal_uses_the_quoted_program_and_converts_paths_in_wsl() {
        let dir = Path::new(r"\\?\C:\Users\O'Neil\My paper");
        let pwsh = r#""C:\Program Files\PowerShell\7\pwsh.exe" -NoLogo"#;
        assert_eq!(
            local_cd_command(dir, true, Some(pwsh)).unwrap(),
            r"Set-Location -LiteralPath 'C:\Users\O''Neil\My paper'"
        );
        for shell in ["wsl.exe", "wsl -d Ubuntu", r#""C:\Windows\System32\wsl.exe" -d Debian"#] {
            assert_eq!(
                local_cd_command(dir, true, Some(shell)).unwrap(),
                r#"test -n "$(wslpath -u 'C:\Users\O'\''Neil\My paper')" && cd -- "$(wslpath -u 'C:\Users\O'\''Neil\My paper')""#
            );
        }
        assert!(local_cd_command(dir, true, Some("nu.exe")).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn rename_does_not_overwrite_distinct_case_sibling_and_symlinks_stay_contained() {
        let project = TempDir::new("case-and-symlink");
        let outside = TempDir::new("outside");
        let upper = project.0.join("Intro.tex");
        let lower = project.0.join("intro.tex");
        std::fs::write(&upper, "UPPER").unwrap();
        std::fs::write(&lower, "lower").unwrap();
        assert!(matches!(
            rename_entry(&upper, "intro.tex", &project.0),
            Err(WorkspaceOpError::AlreadyExists(_))
        ));
        assert_eq!(std::fs::read_to_string(&upper).unwrap(), "UPPER");
        assert_eq!(std::fs::read_to_string(&lower).unwrap(), "lower");

        // Leaf symlink stays as link path rather than canonicalizing to target.
        let alias = project.0.join("alias.tex");
        std::os::unix::fs::symlink(&lower, &alias).unwrap();
        let checked = ensure_within_root(&alias, &project.0).unwrap();
        assert!(checked.ends_with("alias.tex"));

        // Missing path under an escaping symlink is rejected.
        let escape_dir = project.0.join("escape");
        std::os::unix::fs::symlink(&outside.0, &escape_dir).unwrap();
        assert!(matches!(
            ensure_within_root(&escape_dir.join("missing/file.tex"), &project.0),
            Err(WorkspaceOpError::OutsideProject(_))
        ));
    }

    #[test]
    fn reference_updater_handles_commented_verbatim_and_dotted_filenames() {
        let project = TempDir::new("ref-edge");
        let main = project.0.join("main.tex");
        let src = concat!(
            "% \\begin{verbatim}\n",
            "\\input{chapters/sec1.2}\n",
            "\\includegraphics{figures/fig1.2}\n",
        );
        let moves = vec![
            (
                project.0.join("chapters/sec1.2.tex"),
                project.0.join("chapters/sec2.0.tex"),
            ),
            (
                project.0.join("figures/fig1.2.png"),
                project.0.join("figures/fig2.0.png"),
            ),
        ];
        let updates = plan_reference_updates(&moves, &project.0, &[(main.clone(), src.into())]).updates;
        assert_eq!(updates.len(), 1);
        assert_eq!(updates[0].replacements, 2);
        assert!(updates[0].updated_text.contains("\\input{chapters/sec2.0}\n"));
        assert!(updates[0]
            .updated_text
            .contains("\\includegraphics{figures/fig2.0}\n"));

        // Uppercase .TEX / .BIB drop strips extension case-insensitively.
        let upper_tex = project.0.join("chapters/INTRO.TEX");
        let upper_bib = project.0.join("REFS.BIB");
        let snippet = latex_insertion_for_drop(&[upper_tex.clone(), upper_bib.clone()], &main, &project.0, "")
            .0.unwrap();
        assert_eq!(snippet, "\\input{chapters/INTRO}\n\\bibliography{REFS}");
        // R11W-11: on lines that end as the document's do.
        let snippet = latex_insertion_for_drop(&[upper_tex, upper_bib], &main, &project.0, "a\r\nb").0.unwrap();
        assert_eq!(snippet, "\\input{chapters/INTRO}\r\n\\bibliography{REFS}");
    }

    fn write(path: &Path, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn read(path: &Path) -> String {
        std::fs::read_to_string(path).unwrap()
    }

    /// A trash that keeps what it takes, so a test can see every call.
    fn trash_into(bin: &Path, taken: &mut Vec<PathBuf>, path: &Path) -> Result<(), String> {
        std::fs::create_dir_all(bin).unwrap();
        taken.push(path.to_path_buf());
        std::fs::rename(path, bin.join(format!("{}", taken.len()))).map_err(|e| e.to_string())
    }

    /// LW-23: Replace covers the collisions the prompt showed, as they were.
    #[test]
    fn replace_acts_only_on_the_collisions_the_prompt_showed() {
        let dir = TempDir::new("late-collision");
        let root = dir.0.canonicalize().unwrap();
        let bin = root.join(".bin");
        write(&root.join("src/first.tex"), "my first");
        write(&root.join("src/second.tex"), "my second");
        write(&root.join("dst/first.tex"), "their first");
        let plan = plan_move(
            &[root.join("src/first.tex"), root.join("src/second.tex")],
            &root.join("dst"),
            &root,
        )
        .unwrap();
        assert!(plan[0].conflict && !plan[1].conflict);
        // A collaborator adds second.tex while the prompt waits.
        write(&root.join("dst/second.tex"), "their late second");
        let mut taken = Vec::new();
        let (moved, error) = execute_move(&plan, ConflictChoice::Replace, &mut |p| {
            trash_into(&bin, &mut taken, p)
        });
        assert_eq!(taken, vec![root.join("dst/first.tex")]);
        assert_eq!(
            moved,
            vec![(root.join("src/first.tex"), root.join("dst/first.tex"))]
        );
        assert!(error.is_some(), "the late collision must be reported");
        assert_eq!(read(&root.join("dst/second.tex")), "their late second");
        assert_eq!(read(&root.join("src/second.tex")), "my second");

        // Copy: the shown file changes during the prompt and another appears.
        let ext = TempDir::new("late-collision-ext");
        write(&ext.0.join("first.tex"), "incoming first");
        write(&ext.0.join("second.tex"), "incoming second");
        write(&root.join("copy/first.tex"), "their first");
        let plan = plan_copy_in(
            &[ext.0.join("first.tex"), ext.0.join("second.tex")],
            &root.join("copy"),
            &root,
        )
        .unwrap();
        write(
            &root.join("copy/first.tex"),
            "their first, edited while the prompt waited",
        );
        write(&root.join("copy/second.tex"), "their late second");
        let mut taken = Vec::new();
        let (created, error) = execute_copy_in(&plan, ConflictChoice::Replace, &mut |p| {
            trash_into(&bin, &mut taken, p)
        });
        assert!(taken.is_empty(), "{taken:?}");
        assert!(created.is_empty(), "{created:?}");
        assert!(error.is_some());
        assert_eq!(
            read(&root.join("copy/first.tex")),
            "their first, edited while the prompt waited"
        );
        assert_eq!(read(&root.join("copy/second.tex")), "their late second");

        // Unchanged, the approved collision is still replaced.
        let plan = plan_copy_in(&[ext.0.join("first.tex")], &root.join("copy"), &root).unwrap();
        let (created, error) = execute_copy_in(&plan, ConflictChoice::Replace, &mut |p| {
            trash_into(&bin, &mut taken, p)
        });
        assert_eq!((created, error), (vec![root.join("copy/first.tex")], None));
        assert_eq!(read(&root.join("copy/first.tex")), "incoming first");
    }

    /// LW-02: two moved items with one name never become one file or one tab.
    #[test]
    fn two_moved_items_with_one_name_never_merge() {
        let dir = TempDir::new("one-name");
        let root = dir.0.canonicalize().unwrap();
        let bin = root.join(".bin");
        let (one, two) = (root.join("one/draft.tex"), root.join("two/draft.tex"));
        write(&one, "one on disk\n");
        write(&two, "two on disk\n");
        let plan = plan_move(&[one.clone(), two.clone()], &root, &root).unwrap();
        assert!(!plan[0].conflict && plan[1].conflict);

        // The model as the UI drives it: both drafts open with unsaved text.
        let mut model = crate::model::WorkspaceModel::new();
        model.project_url = Some(root.clone());
        model.project_files = vec![one.clone(), two.clone()];
        for (url, draft) in [(&one, "one unsaved\n"), (&two, "two unsaved\n")] {
            let (tx, rx) = std::sync::mpsc::channel();
            model.activate_document(url.clone(), tx);
            match rx.recv_timeout(std::time::Duration::from_secs(10)).unwrap() {
                crate::model::WorkspaceMessage::ActivateFinished {
                    generation,
                    root,
                    result,
                } => {
                    assert!(model.finish_activate(generation, root, result).is_some());
                }
                other => panic!("{other:?}"),
            }
            let session = model
                .registered_sessions
                .iter()
                .find(|s| s.snapshot().text.to_string() == read(url))
                .unwrap()
                .clone();
            session
                .apply(
                    document_session_core::DocumentMutation::ReplaceText(draft.into()),
                    session.snapshot().revision,
                )
                .unwrap();
        }

        let mut taken = Vec::new();
        let (moved, error) = execute_move(&plan, ConflictChoice::Replace, &mut |p| {
            trash_into(&bin, &mut taken, p)
        });
        assert!(
            taken.is_empty(),
            "an item of the batch replaced another: {taken:?}"
        );
        assert!(error.is_some());
        assert_eq!(moved, vec![(one.clone(), root.join("draft.tex"))]);
        assert_eq!(read(&root.join("draft.tex")), "one on disk\n");
        assert_eq!(read(&two), "two on disk\n");
        model.adopt_moved_paths(&moved);
        let mut drafts: Vec<(String, String)> = model
            .registered_sessions
            .iter()
            .map(|s| {
                (
                    s.path().raw_value().to_string(),
                    s.snapshot().text.to_string(),
                )
            })
            .collect();
        drafts.sort();
        assert_eq!(
            drafts,
            [
                ("draft.tex".to_string(), "one unsaved\n".to_string()),
                ("two/draft.tex".to_string(), "two unsaved\n".to_string())
            ]
        );

        // Keep Both moves the second under its own name.
        let plan = plan_move(&[two.clone()], &root, &root).unwrap();
        let (moved, error) = execute_move(&plan, ConflictChoice::KeepBoth, &mut |p| {
            trash_into(&bin, &mut taken, p)
        });
        assert_eq!(
            (moved, error),
            (vec![(two.clone(), root.join("draft (1).tex"))], None)
        );
        assert_eq!(read(&root.join("draft (1).tex")), "two on disk\n");

        // Names that only look alike are different files here, and both survive.
        write(&root.join("a/Draft.tex"), "upper");
        write(&root.join("a/caf\u{e9}.tex"), "composed");
        write(&root.join("b/draft.tex"), "lower");
        write(&root.join("b/cafe\u{301}.tex"), "decomposed");
        let plan = plan_move(
            &[root.join("b/draft.tex"), root.join("b/cafe\u{301}.tex")],
            &root.join("a"),
            &root,
        )
        .unwrap();
        let (moved, error) = execute_move(&plan, ConflictChoice::Replace, &mut |p| {
            trash_into(&bin, &mut taken, p)
        });
        assert!(error.is_none() && moved.len() == 2, "{moved:?} {error:?}");
        assert!(taken.is_empty());
        assert_eq!(read(&root.join("a/Draft.tex")), "upper");
        assert_eq!(read(&root.join("a/draft.tex")), "lower");
        assert_eq!(read(&root.join("a/caf\u{e9}.tex")), "composed");
        assert_eq!(read(&root.join("a/cafe\u{301}.tex")), "decomposed");
    }

    /// LW-24: Replace never trashes a folder that holds an item of the batch.
    #[test]
    fn replace_never_trashes_a_folder_holding_an_item_of_the_batch() {
        let dir = TempDir::new("own-tree");
        let root = dir.0.canonicalize().unwrap();
        let bin = root.join(".bin");
        write(&root.join("docs/docs/draft.tex"), "draft");
        write(&root.join("docs/sibling.tex"), "sibling");
        let plan = plan_move(&[root.join("docs/docs")], &root, &root).unwrap();
        assert!(plan[0].conflict);
        let mut taken = Vec::new();
        let (moved, error) = execute_move(&plan, ConflictChoice::Replace, &mut |p| {
            trash_into(&bin, &mut taken, p)
        });
        assert!(taken.is_empty() && moved.is_empty(), "{taken:?} {moved:?}");
        assert!(error.is_some());
        assert_eq!(read(&root.join("docs/docs/draft.tex")), "draft");
        assert_eq!(read(&root.join("docs/sibling.tex")), "sibling");

        // The same through a copy-in that mixes a project item with an outside one.
        let ext = TempDir::new("own-tree-ext");
        write(&ext.0.join("note.tex"), "note");
        let plan = plan_copy_in(
            &[root.join("docs/docs"), ext.0.join("note.tex")],
            &root,
            &root,
        )
        .unwrap();
        let (created, error) = execute_copy_in(&plan, ConflictChoice::Replace, &mut |p| {
            trash_into(&bin, &mut taken, p)
        });
        assert!(taken.is_empty(), "{taken:?}");
        assert_eq!(created, vec![root.join("note.tex")]);
        assert!(error.is_some());
        assert_eq!(read(&root.join("docs/docs/draft.tex")), "draft");

        // Keep Both stays available.
        let plan = plan_move(&[root.join("docs/docs")], &root, &root).unwrap();
        let (moved, error) = execute_move(&plan, ConflictChoice::KeepBoth, &mut |p| {
            trash_into(&bin, &mut taken, p)
        });
        assert_eq!(
            (moved, error),
            (vec![(root.join("docs/docs"), root.join("docs (1)"))], None)
        );
        assert_eq!(read(&root.join("docs (1)/draft.tex")), "draft");
        assert_eq!(read(&root.join("docs/sibling.tex")), "sibling");
    }

    /// A source whose name is not valid Unicode has no project-relative
    /// name, and a move of it is refused instead of acting on the file its
    /// lossy spelling names.
    #[cfg(unix)]
    #[test]
    fn a_non_unicode_name_is_never_moved_by_its_lossy_spelling() {
        use std::os::unix::ffi::OsStrExt;
        let dir = TempDir::new("non-unicode-move");
        let root = dir.0.canonicalize().unwrap();
        let raw = root.join(std::ffi::OsStr::from_bytes(b"x\xff.tex"));
        let lossy = root.join("x\u{FFFD}.tex");
        write(&raw, "raw");
        write(&lossy, "lossy");
        std::fs::create_dir_all(root.join("dir")).unwrap();
        assert_eq!(relative_posix_path(&raw, &root), None);
        assert_eq!(relative_posix_path(&lossy, &root).as_deref(), Some("x\u{FFFD}.tex"));

        let refused = plan_move(&[raw.clone()], &root.join("dir"), &root);
        assert!(matches!(refused, Err(WorkspaceOpError::InvalidName(_))), "{refused:?}");
        assert_eq!(read(&lossy), "lossy");
        assert_eq!(read(&raw), "raw");
    }

    /// LW-15: a move acts on the link itself, never on the file it names.
    #[cfg(unix)]
    #[test]
    fn moving_a_link_never_moves_its_target() {
        use std::os::unix::fs::symlink;
        let dir = TempDir::new("link-move");
        let outside = TempDir::new("link-move-outside");
        let root = dir.0.canonicalize().unwrap();
        write(&root.join("a.tex"), "target");
        std::fs::create_dir_all(root.join("dir")).unwrap();
        symlink("a.tex", root.join("alias.tex")).unwrap();

        // Relocated, a relative link would name another file: refused.
        let refused = plan_move(&[root.join("alias.tex")], &root.join("dir"), &root);
        assert!(refused.is_err(), "{refused:?}");
        assert_eq!(read(&root.join("a.tex")), "target");
        assert_eq!(read(&root.join("alias.tex")), "target");

        // A link that still names the same file moves itself.
        symlink(root.join("a.tex"), root.join("absolute.tex")).unwrap();
        std::fs::create_dir_all(root.join("x")).unwrap();
        symlink("../a.tex", root.join("x/up.tex")).unwrap();
        let plan = plan_move(
            &[root.join("absolute.tex"), root.join("x/up.tex")],
            &root.join("dir"),
            &root,
        )
        .unwrap();
        let (moved, error) = execute_move(&plan, ConflictChoice::Skip, &mut |_| Ok(()));
        assert!(error.is_none(), "{error:?}");
        assert_eq!(
            moved,
            vec![
                (root.join("absolute.tex"), root.join("dir/absolute.tex")),
                (root.join("x/up.tex"), root.join("dir/up.tex")),
            ]
        );
        for link in ["dir/absolute.tex", "dir/up.tex"] {
            assert!(std::fs::symlink_metadata(root.join(link))
                .unwrap()
                .file_type()
                .is_symlink());
            assert_eq!(read(&root.join(link)), "target");
        }
        assert_eq!(read(&root.join("a.tex")), "target");

        // A source behind a link to outside the project is still refused.
        write(&outside.0.join("out.tex"), "outside");
        symlink(&outside.0, root.join("escape")).unwrap();
        assert!(plan_move(&[root.join("escape/out.tex")], &root.join("dir"), &root).is_err());
        assert_eq!(read(&outside.0.join("out.tex")), "outside");
    }

    /// LW-09: only a reference that read the moved file is rewritten.
    #[test]
    fn reference_updates_follow_the_file_the_compiler_read() {
        let dir = TempDir::new("ref-winner");
        let root = dir.0.canonicalize().unwrap();
        let main = root.join("main.tex");
        let text = "\\includegraphics{plot}\n\\input{chapter}\n";
        write(&root.join("plot.pdf"), "pdf");
        write(&root.join("plot.png"), "png");
        write(&root.join("chapter.tex"), "tex");
        write(&root.join("chapter"), "bare");
        let plan = |moves: &[(&str, &str)]| {
            let moves: Vec<(PathBuf, PathBuf)> = moves
                .iter()
                .map(|(from, to)| {
                    std::fs::rename(root.join(from), root.join(to)).unwrap();
                    (root.join(from), root.join(to))
                })
                .collect();
            plan_reference_updates(&moves, &root, &[(main.clone(), text.to_string())]).updates
        };

        // The shadowed bitmap and the extensionless file were never read.
        assert_eq!(
            plan(&[("plot.png", "chart.png"), ("chapter", "notes")]),
            Vec::new()
        );
        // Renaming what the compiler read moves its reference.
        let updates = plan(&[("plot.pdf", "chart.pdf"), ("chapter.tex", "part.tex")]);
        assert_eq!(updates.len(), 1);
        assert_eq!(
            updates[0].updated_text,
            "\\includegraphics{chart}\n\\input{part}\n"
        );

        // graphicx tries each extension across the whole graphics path first.
        let figs = TempDir::new("ref-winner-path");
        let root = figs.0.canonicalize().unwrap();
        write(&root.join("figs/plot.pdf"), "pdf");
        write(&root.join("plot.png"), "png");
        std::fs::rename(root.join("plot.png"), root.join("chart.png")).unwrap();
        let text = "\\graphicspath{{figs/}}\n\\includegraphics{plot}\n";
        let moves = [(root.join("plot.png"), root.join("chart.png"))];
        assert_eq!(
            plan_reference_updates(&moves, &root, &[(root.join("main.tex"), text.to_string())]).updates,
            Vec::new()
        );
    }

    /// No `.pitex-incoming-*` staging entry is left in `dir`.
    fn no_staging_left(dir: &Path) -> bool {
        std::fs::read_dir(dir)
            .unwrap()
            .flatten()
            .all(|e| !e.file_name().to_string_lossy().starts_with(".pitex-incoming-"))
    }

    #[test]
    fn replace_keeps_both_a_concurrent_save_and_the_staged_item() {
        for rollback in [false, true] {
            let dir = TempDir::new("concurrent-replace");
            let root = lexical_normalize(&dir.0.canonicalize().unwrap());
            let source = root.join("paper.tex");
            let dest = root.join("dst/paper.tex");
            write(&source, "incoming");
            write(&dest, "original");
            let ops = plan_move(std::slice::from_ref(&source), dest.parent().unwrap(), &root).unwrap();
            let (moved, error) = execute_move(&ops, ConflictChoice::Replace, &mut |path| {
                if rollback {
                    write(&source, "new source");
                    Err("Trash refused".into())
                } else {
                    std::fs::rename(path, root.join("trashed")).unwrap();
                    write(path, "new destination");
                    Ok(())
                }
            });
            assert!(moved.is_empty());
            if rollback {
                assert_eq!(read(&source), "new source");
                assert_eq!(read(&dest), "original");
            } else {
                assert_eq!(read(&dest), "new destination");
                assert_eq!(read(&root.join("trashed")), "original");
            }
            let staged = std::fs::read_dir(root.join("dst")).unwrap()
                .map(|entry| entry.unwrap().path())
                .find(|path| path != &dest)
                .unwrap();
            assert_eq!(read(&staged), "incoming");
            assert!(error.unwrap().to_string().contains(&staged.display().to_string()));
        }
    }

    /// LX-27: Replace displaces the destination only once the incoming item
    /// is in place. A source gone since the prompt, or a refused Trash,
    /// leaves the destination with its bytes and the source where it was.
    #[test]
    fn replace_never_displaces_a_destination_before_the_source_is_in_place() {
        let dir = TempDir::new("staged-replace");
        let root = dir.0.canonicalize().unwrap();
        let bin = root.join(".bin");
        write(&root.join("src/a.tex"), "incoming a");
        write(&root.join("dst/a.tex"), "kept a");
        let mut taken = Vec::new();

        // The source vanishes after planning: move and copy.
        let plan = plan_move(&[root.join("src/a.tex")], &root.join("dst"), &root).unwrap();
        std::fs::rename(root.join("src/a.tex"), root.join("aside.tex")).unwrap();
        let (moved, error) = execute_move(&plan, ConflictChoice::Replace, &mut |p| trash_into(&bin, &mut taken, p));
        assert!(moved.is_empty() && error.is_some());
        assert!(taken.is_empty(), "{taken:?}");
        assert_eq!(read(&root.join("dst/a.tex")), "kept a");
        std::fs::rename(root.join("aside.tex"), root.join("src/a.tex")).unwrap();

        let ext = TempDir::new("staged-replace-ext");
        write(&ext.0.join("a.tex"), "external a");
        write(&ext.0.join("folder/x.tex"), "x");
        write(&root.join("dst/folder/old.tex"), "old");
        let plan = plan_copy_in(&[ext.0.join("a.tex"), ext.0.join("folder")], &root.join("dst"), &root).unwrap();
        assert!(plan.iter().all(|op| op.conflict));
        std::fs::remove_file(ext.0.join("a.tex")).unwrap();
        let (created, error) =
            execute_copy_in(&plan, ConflictChoice::Replace, &mut |p| trash_into(&bin, &mut taken, p));
        assert!(error.is_some());
        assert_eq!(created, vec![root.join("dst/folder")]);
        assert_eq!(taken, vec![root.join("dst/folder")], "only the folder whose copy was ready");
        assert_eq!(read(&root.join("dst/a.tex")), "kept a");
        assert_eq!(read(&root.join("dst/folder/x.tex")), "x");
        assert!(!root.join("dst/folder/old.tex").exists());
        taken.clear();

        // The Trash refuses: nothing is displaced, nothing is left behind.
        write(&ext.0.join("a.tex"), "external a");
        let mut refuse = |_: &Path| -> Result<(), String> { Err("no Trash here".into()) };
        let plan = plan_move(&[root.join("src/a.tex")], &root.join("dst"), &root).unwrap();
        let (moved, error) = execute_move(&plan, ConflictChoice::Replace, &mut refuse);
        assert!(moved.is_empty() && error.is_some());
        assert_eq!(read(&root.join("src/a.tex")), "incoming a");
        let plan = plan_copy_in(&[ext.0.join("a.tex")], &root.join("dst"), &root).unwrap();
        let (created, error) = execute_copy_in(&plan, ConflictChoice::Replace, &mut refuse);
        assert!(created.is_empty() && error.is_some());
        assert_eq!(read(&root.join("dst/a.tex")), "kept a");
        assert!(no_staging_left(&root.join("dst")) && no_staging_left(&root.join("src")));

        // And when everything is ready, Replace still lands under the shown name.
        let plan = plan_move(&[root.join("src/a.tex")], &root.join("dst"), &root).unwrap();
        let bin = root.join(".bin2");
        let (moved, error) = execute_move(&plan, ConflictChoice::Replace, &mut |p| trash_into(&bin, &mut taken, p));
        assert_eq!((moved, error), (vec![(root.join("src/a.tex"), root.join("dst/a.tex"))], None));
        assert_eq!(read(&root.join("dst/a.tex")), "incoming a");
        assert_eq!(taken, vec![root.join("dst/a.tex")]);
        assert!(no_staging_left(&root.join("dst")));
    }

    /// LX-33: Skip leaves the item the prompt showed as a conflict where it
    /// is, even when its destination has gone since; the free one moves.
    #[test]
    fn skip_keeps_the_item_shown_as_a_conflict_after_its_destination_goes() {
        let dir = TempDir::new("skip-shown");
        let root = dir.0.canonicalize().unwrap();
        write(&root.join("src/a.tex"), "a");
        write(&root.join("src/b.tex"), "b");
        write(&root.join("dst/a.tex"), "theirs");
        let plan = plan_move(&[root.join("src/a.tex"), root.join("src/b.tex")], &root.join("dst"), &root).unwrap();
        assert!(plan[0].conflict && !plan[1].conflict);
        std::fs::remove_file(root.join("dst/a.tex")).unwrap();
        let (moved, error) = execute_move(&plan, ConflictChoice::Skip, &mut |_| unreachable!());
        assert_eq!((moved, error), (vec![(root.join("src/b.tex"), root.join("dst/b.tex"))], None));
        assert_eq!(read(&root.join("src/a.tex")), "a");
        assert!(!root.join("dst/a.tex").exists());

        let ext = TempDir::new("skip-shown-ext");
        write(&ext.0.join("a.tex"), "ext a");
        write(&root.join("copy/a.tex"), "theirs");
        let plan = plan_copy_in(&[ext.0.join("a.tex")], &root.join("copy"), &root).unwrap();
        std::fs::remove_file(root.join("copy/a.tex")).unwrap();
        let (created, error) = execute_copy_in(&plan, ConflictChoice::Skip, &mut |_| unreachable!());
        assert!(created.is_empty() && error.is_none());
        assert!(!root.join("copy/a.tex").exists());
    }

    /// LX-28: a folder copy that leaves a linked folder or a special file
    /// out says so, for an import, a Replace and a duplicate. A Replace with
    /// an incomplete item leaves the destination as it was.
    #[test]
    #[cfg(unix)]
    fn a_copy_that_leaves_a_linked_folder_out_reports_it() {
        let dir = TempDir::new("linked-folder");
        let root = dir.0.canonicalize().unwrap();
        let ext = TempDir::new("linked-folder-ext");
        write(&ext.0.join("pictures-real/a.png"), "png");
        write(&ext.0.join("photos/cover.png"), "cover");
        std::os::unix::fs::symlink(ext.0.join("pictures-real"), ext.0.join("photos/pictures")).unwrap();
        std::os::unix::fs::symlink(ext.0.join("photos/cover.png"), ext.0.join("photos/cover-link.png")).unwrap();
        let fifo = ext.0.join("photos/pipe");
        assert!(std::process::Command::new("mkfifo").arg(&fifo).status().unwrap().success());

        let plan = plan_copy_in(&[ext.0.join("photos")], &root, &root).unwrap();
        let (created, error) = execute_copy_in(&plan, ConflictChoice::KeepBoth, &mut |_| unreachable!());
        assert_eq!(created, vec![root.join("photos")]);
        let message = error.expect("a partial copy is reported").to_string();
        assert!(message.contains("pictures") && message.contains("pipe"), "{message}");
        assert_eq!(read(&root.join("photos/cover.png")), "cover");
        assert_eq!(read(&root.join("photos/cover-link.png")), "cover");
        assert!(!root.join("photos/pictures").exists() && !root.join("photos/pipe").exists());

        // Replace: nothing is displaced for an incomplete item.
        let mut taken = Vec::new();
        let plan = plan_copy_in(&[ext.0.join("photos")], &root, &root).unwrap();
        let (created, error) =
            execute_copy_in(&plan, ConflictChoice::Replace, &mut |p| trash_into(&root.join(".bin"), &mut taken, p));
        assert!(created.is_empty() && error.is_some() && taken.is_empty());
        assert_eq!(read(&root.join("photos/cover.png")), "cover");
        assert!(no_staging_left(&root));

        // Duplicate inside the project.
        std::os::unix::fs::symlink(ext.0.join("pictures-real"), root.join("photos/pictures")).unwrap();
        let (copy, partial) = duplicate_entry(&root.join("photos"), &root, &|from, to| std::fs::copy(from, to)).unwrap();
        assert!(copy.exists());
        assert!(partial.is_some_and(|e| e.to_string().contains("pictures")));

        // A pipe dropped on its own is left out whole: nothing is created.
        let plan = plan_copy_in(std::slice::from_ref(&fifo), &root, &root).unwrap();
        let (created, error) = execute_copy_in(&plan, ConflictChoice::KeepBoth, &mut |_| unreachable!());
        assert!(created.is_empty() && error.is_some());
        assert!(std::fs::symlink_metadata(root.join("pipe")).is_err());

        // A folder with nothing left out is complete.
        write(&ext.0.join("plain/x.tex"), "x");
        let plan = plan_copy_in(&[ext.0.join("plain")], &root, &root).unwrap();
        let (created, error) = execute_copy_in(&plan, ConflictChoice::KeepBoth, &mut |_| unreachable!());
        assert_eq!((created, error), (vec![root.join("plain")], None));
    }

    /// LX-14: a rewritten reference reads the moved file after the move.
    /// Without its suffix `chart` would read an unrelated chart.pdf, so the
    /// suffix stays; when no spelling from that folder reads the moved file
    /// (an earlier folder holds the same name), nothing is rewritten.
    #[test]
    fn a_rewritten_reference_never_picks_another_file() {
        let dir = TempDir::new("ref-new-winner");
        let root = dir.0.canonicalize().unwrap();
        let main = root.join("main.tex");
        write(&root.join("chart.pdf"), "unrelated");
        write(&root.join("figure.png"), "png");
        std::fs::rename(root.join("figure.png"), root.join("chart.png")).unwrap();
        let text = "\\includegraphics[width=3cm]{figure}\n";
        let moves = [(root.join("figure.png"), root.join("chart.png"))];
        let updates = plan_reference_updates(&moves, &root, &[(main.clone(), text.to_string())]).updates;
        assert_eq!(updates.len(), 1);
        assert_eq!(updates[0].updated_text, "\\includegraphics[width=3cm]{chart.png}\n");

        // An earlier graphics folder holds the new name: no rewrite, and warn via `unwritable`.
        write(&root.join("figs/old.png"), "moved");
        write(&root.join("new.png"), "unrelated");
        std::fs::rename(root.join("figs/old.png"), root.join("figs/new.png")).unwrap();
        let moves = [(root.join("figs/old.png"), root.join("figs/new.png"))];
        let text = "\\graphicspath{{figs/}}\n\\includegraphics{old}\n";
        let plan = plan_reference_updates(&moves, &root, &[(main.clone(), text.to_string())]);
        assert_eq!(plan.updates, Vec::new());
        assert_eq!(plan.unwritable, vec![main]);
    }

    /// LX-12/LX-29 class: a reference printed by an inline literal stays as
    /// written, and a printed `%` hides none of the real references after it.
    #[test]
    fn reference_updates_skip_printed_text_and_see_past_printed_percents() {
        let dir = TempDir::new("ref-literal");
        let root = dir.0.canonicalize().unwrap();
        let main = root.join("main.tex");
        write(&root.join("plot.pdf"), "pdf");
        std::fs::rename(root.join("plot.pdf"), root.join("chart.pdf")).unwrap();
        let text = "\\lstinline|\\includegraphics{plot}| \\lstinline|50%| \\includegraphics{plot}\n\\begin{BVerbatim}\n\\includegraphics{plot}\n\\end{BVerbatim}\n";
        let moves = [(root.join("plot.pdf"), root.join("chart.pdf"))];
        let updates = plan_reference_updates(&moves, &root, &[(main, text.to_string())]).updates;
        assert_eq!(updates.len(), 1);
        assert_eq!(updates[0].replacements, 1);
        assert_eq!(
            updates[0].updated_text,
            text.replacen("\\lstinline|50%| \\includegraphics{plot}", "\\lstinline|50%| \\includegraphics{chart}", 1)
        );
    }

    /// A preamble file with the `\documentclass` is read from the folder of the
    /// main that inputs it, as TeX reads it.
    #[test]
    fn reference_updates_read_a_preamble_file_from_its_mains_folder() {
        let dir = TempDir::new("ref-preamble");
        let root = dir.0.canonicalize().unwrap();
        let main = "\\input{setup/preamble}\n\\begin{document}\n\\end{document}\n";
        let preamble = "\\documentclass{article}\n\\input{setup/macros}\n\\includegraphics{figures/logo}\n";
        write(&root.join("setup/commands.tex"), "macros");
        write(&root.join("figures/brand.png"), "png");
        let moves = [
            (root.join("setup/macros.tex"), root.join("setup/commands.tex")),
            (root.join("figures/logo.png"), root.join("figures/brand.png")),
        ];
        let files = [
            (root.join("main.tex"), main.to_string()),
            (root.join("setup/preamble.tex"), preamble.to_string()),
        ];
        let updates = plan_reference_updates(&moves, &root, &files).updates;
        assert_eq!(updates.len(), 1);
        assert_eq!(
            updates[0].updated_text,
            "\\documentclass{article}\n\\input{setup/commands}\n\\includegraphics{figures/brand}\n"
        );
    }

    /// Old papers start with `\documentstyle`: a move plans the same updates
    /// as with `\documentclass`.
    #[test]
    fn a_documentstyle_marks_a_main_file_as_a_documentclass_does() {
        let dir = TempDir::new("ref-documentstyle");
        let root = dir.0.canonicalize().unwrap();
        let body = "\\begin{document}\\include{one}\\input{parts/two}\\end{document}\n";
        write(&root.join("src/main.tex"), "main");
        write(&root.join("one.tex"), "one");
        write(&root.join("parts/two.tex"), "two");
        let moves = [(root.join("main.tex"), root.join("src/main.tex"))];
        // The build folder is asked for after the move: it is the new one.
        let plan = |main: String, setup: String| {
            let files = [
                (root.join("src/main.tex"), main),
                (root.join("setup.tex"), setup),
                (root.join("one.tex"), "Words.\n".to_string()),
                (root.join("parts/two.tex"), "\\input{one}\n".to_string()),
            ];
            plan_reference_updates(&moves, &root.join("src"), &files)
        };
        for class in ["\\documentclass{article}\n", "\\documentclass[12pt]{article}\n"] {
            let style = class.replace("documentclass", "documentstyle");
            let expected = plan(format!("{class}{body}"), String::new());
            assert_eq!(expected.updates.len(), 2, "{expected:?}");
            let got = plan(format!("{style}{body}"), String::new());
            assert!(got.updates[0].updated_text.contains("\\include{../one}\\input{../parts/two}"), "{got:?}");
            let text = |plan: &ReferenceUpdatePlan| format!("{plan:?}").replace("documentstyle", "documentclass");
            assert_eq!(text(&got), text(&expected));
            // In a preamble file the main reads.
            let expected = plan(format!("\\input{{setup}}\n{body}"), class.to_string());
            assert_eq!(expected.updates.len(), 2, "{expected:?}");
            assert_eq!(text(&plan(format!("\\input{{setup}}\n{body}"), style)), text(&expected));
        }
        // Printed or commented out, the word marks nothing.
        let unmarked = plan(body.to_string(), String::new());
        for text in [
            "% \\documentstyle{article}\n",
            "\\begin{verbatim}\n\\documentstyle{article}\n\\end{verbatim}\n",
            "\\verb|\\documentstyle{article}|\n",
        ] {
            let got = plan(format!("{text}{body}"), String::new());
            assert_eq!(got.updates.len(), unmarked.updates.len(), "{text}: {got:?}");
            assert!(got.updates.iter().all(|update| update.file != root.join("src/main.tex")), "{text}: {got:?}");
        }
    }

    /// LX-15: each figure reads the `\graphicspath` in force before it, so a
    /// rename moves exactly the references that read the moved file.
    #[test]
    fn reference_updates_use_the_graphics_path_in_force_at_each_figure() {
        let dir = TempDir::new("ref-two-paths");
        let root = dir.0.canonicalize().unwrap();
        let main = root.join("main.tex");
        let text = "\\graphicspath{{A/}}\n\\includegraphics{plot}\n\\graphicspath{{B/}}\n\\includegraphics{plot}\n";
        write(&root.join("A/plot.pdf"), "a");
        write(&root.join("B/plot.pdf"), "b");
        for (folder, expected) in [
            ("A", "\\graphicspath{{A/}}\n\\includegraphics{renamed}\n\\graphicspath{{B/}}\n\\includegraphics{plot}\n"),
            ("B", "\\graphicspath{{A/}}\n\\includegraphics{plot}\n\\graphicspath{{B/}}\n\\includegraphics{renamed}\n"),
        ] {
            let (old, new) = (root.join(folder).join("plot.pdf"), root.join(folder).join("renamed.pdf"));
            std::fs::rename(&old, &new).unwrap();
            let updates = plan_reference_updates(&[(old.clone(), new.clone())], &root, &[(main.clone(), text.to_string())]).updates;
            assert_eq!(updates.len(), 1, "{folder}");
            assert_eq!(updates[0].replacements, 1, "{folder}");
            assert_eq!(updates[0].updated_text, expected, "{folder}");
            std::fs::rename(&new, &old).unwrap();
        }
        // A `\graphicspath` declared after `\includegraphics` is NOT in force
        // before it (R14L-48: no backward `all_declared` fallback).
        let text = "\\includegraphics{plot}\n\\graphicspath{{B/}}\n";
        let (old, new) = (root.join("B/plot.pdf"), root.join("B/renamed.pdf"));
        std::fs::rename(&old, &new).unwrap();
        let updates = plan_reference_updates(&[(old, new)], &root, &[(main, text.to_string())]).updates;
        assert!(updates.is_empty(), "later \\graphicspath must not apply backward: {updates:?}");
    }

    /// LX-30: a quoted input is renamed by the name TeX reads, and keeps its
    /// quotes.
    #[test]
    fn reference_updates_follow_quoted_input_names() {
        let dir = TempDir::new("ref-quoted");
        let root = dir.0.canonicalize().unwrap();
        let main = root.join("main.tex");
        write(&root.join("space here.tex"), "x");
        std::fs::rename(root.join("space here.tex"), root.join("new part.tex")).unwrap();
        let text = "\\input{\"space here.tex\"}\n\\include{\"space here\"}\n";
        let moves = [(root.join("space here.tex"), root.join("new part.tex"))];
        let updates = plan_reference_updates(&moves, &root, &[(main, text.to_string())]).updates;
        assert_eq!(updates.len(), 1);
        assert_eq!(updates[0].updated_text, "\\input{\"new part.tex\"}\n\\include{\"new part\"}\n");
    }

    /// R6-05: renaming a folder holding a PNG figure and a non-`.tex` `\input`
    /// rewrites to the actual moved files without inventing `.pdf` or `.tex`.
    #[test]
    fn r6_05_folder_rename_updates_png_and_non_tex_input_without_inventing_extensions() {
        let dir = TempDir::new("r6-05");
        let root = dir.0.canonicalize().unwrap();
        let main = root.join("main.tex");
        write(&root.join("figs/plot.png"), "png");
        write(&root.join("figs/diagram.tikz"), "\\draw (0,0) -- (1,1);");
        std::fs::rename(root.join("figs"), root.join("images")).unwrap();

        let text = "\\includegraphics{figs/plot}\n\\input{figs/diagram.tikz}\n";
        let moves = [(root.join("figs"), root.join("images"))];
        let updates = plan_reference_updates(&moves, &root, &[(main, text.to_string())]).updates;
        assert_eq!(updates.len(), 1);
        assert_eq!(updates[0].replacements, 2);
        assert_eq!(
            updates[0].updated_text,
            "\\includegraphics{images/plot}\n\\input{images/diagram.tikz}\n"
        );
    }

    /// R6-21: verbatim UNC (`\\?\UNC\...`, `\\?\unc\...`, `\\?\Unc\...`) and
    /// plain UNC (`\\...`) spellings fold to the exact same normalized path.
    #[test]
    fn r6_21_verbatim_and_plain_unc_paths_normalize_identically() {
        let plain = Path::new(r"\\server\share\proj\a.tex");
        let upper = Path::new(r"\\?\UNC\server\share\proj\a.tex");
        let lower = Path::new(r"\\?\unc\server\share\proj\a.tex");
        let mixed = Path::new(r"\\?\Unc\server\share\proj\a.tex");
        assert_eq!(strip_verbatim_prefix(upper), plain);
        assert_eq!(strip_verbatim_prefix(lower), plain);
        assert_eq!(strip_verbatim_prefix(mixed), plain);
        assert_eq!(lexical_normalize(upper), lexical_normalize(plain));
        assert_eq!(lexical_normalize(lower), lexical_normalize(plain));
        assert_eq!(
            strip_verbatim_prefix(Path::new(r"\\?\C:\proj\a.tex")),
            Path::new(r"C:\proj\a.tex")
        );
    }

    /// R6-55: renaming a figure found through the main file's `\graphicspath`
    /// updates both `main.tex` and included chapters.
    #[test]
    fn r6_55_renaming_figure_found_via_main_graphicspath_updates_included_chapter() {
        let dir = TempDir::new("r6-55");
        let root = dir.0.canonicalize().unwrap();
        let main = root.join("main.tex");
        let chap = root.join("chapters/one.tex");
        write(&root.join("figs/plot.pdf"), "pdf");
        write(&chap, "\\includegraphics{plot}\n");
        std::fs::rename(root.join("figs/plot.pdf"), root.join("figs/chart.pdf")).unwrap();

        let main_text = "\\graphicspath{{figs/}}\n\\includegraphics{plot}\n\\input{chapters/one}\n";
        let chap_text = "\\includegraphics{plot}\n";
        let moves = [(root.join("figs/plot.pdf"), root.join("figs/chart.pdf"))];
        let updates = plan_reference_updates(
            &moves,
            &root,
            &[
                (main.clone(), main_text.to_string()),
                (chap.clone(), chap_text.to_string()),
            ],
        ).updates;
        assert_eq!(updates.len(), 2);
        let main_upd = updates.iter().find(|u| u.file == main).unwrap();
        let chap_upd = updates.iter().find(|u| u.file == chap).unwrap();
        assert!(main_upd.updated_text.contains("\\includegraphics{chart}"), "{}", main_upd.updated_text);
        assert_eq!(chap_upd.updated_text, "\\includegraphics{chart}\n");
    }

    /// R6-91: a `\graphicspath` declared inside a TeX group or environment
    /// does not stay in force after the group closes.
    #[test]
    fn r6_91_graphicspath_inside_group_does_not_leak_after_group() {
        let dir = TempDir::new("r6-91");
        let root = dir.0.canonicalize().unwrap();
        let main = root.join("main.tex");
        write(&root.join("A/plot.pdf"), "A");
        write(&root.join("B/plot.pdf"), "B");
        std::fs::rename(root.join("B/plot.pdf"), root.join("B/renamed.pdf")).unwrap();

        let text = concat!(
            "\\graphicspath{{A/}}\n",
            "{\\graphicspath{{B/}}\\includegraphics{plot}}\n",
            "\\includegraphics{plot}\n",
        );
        let moves = [(root.join("B/plot.pdf"), root.join("B/renamed.pdf"))];
        let updates = plan_reference_updates(&moves, &root, &[(main, text.to_string())]).updates;
        assert_eq!(updates.len(), 1);
        assert_eq!(updates[0].replacements, 1);
        assert_eq!(
            updates[0].updated_text,
            concat!(
                "\\graphicspath{{A/}}\n",
                "{\\graphicspath{{B/}}\\includegraphics{renamed}}\n",
                "\\includegraphics{plot}\n",
            )
        );
    }

    /// R6-64: reference updates cover `\includepdf`, `\includesvg`,
    /// `\lstinputlisting`, `\verbatiminput`, `\inputminted`, `\import`,
    /// `\subimport`, Beamer overlay `\includegraphics<2->`, and rebase a
    /// moved chapter's own `% !TeX root`.
    #[test]
    fn r6_64_reference_updates_cover_extra_include_commands_and_rebase_moved_tex_root() {
        let dir = TempDir::new("r6-64");
        let root = dir.0.canonicalize().unwrap();
        let main = root.join("main.tex");
        write(&main, "\\documentclass{article}\n");
        write(&root.join("old/appendix.pdf"), "pdf");
        write(&root.join("old/diagram.svg"), "svg");
        write(&root.join("old/code.py"), "print(1)");
        write(&root.join("old/raw.txt"), "raw");
        write(&root.join("old/slide.png"), "png");
        write(&root.join("old/part.tex"), "part");
        std::fs::rename(root.join("old"), root.join("new")).unwrap();

        let main_text = concat!(
            "\\includepdf[pages=-]{old/appendix.pdf}\n",
            "\\includesvg[width=1cm]{old/diagram}\n",
            "\\lstinputlisting[language=Python]{old/code.py}\n",
            "\\verbatiminput{old/raw.txt}\n",
            "\\inputminted[linenos]{python}{old/code.py}\n",
            "\\includegraphics<2->[width=1cm]{old/slide}\n",
            "\\import{old/}{part}\n",
        );
        let moves = [(root.join("old"), root.join("new"))];
        let updates = plan_reference_updates(&moves, &root, &[(main.clone(), main_text.to_string())]).updates;
        assert_eq!(updates.len(), 1);
        let got = &updates[0].updated_text;
        assert!(got.contains("\\includepdf[pages=-]{new/appendix.pdf}"), "{got}");
        assert!(got.contains("\\includesvg[width=1cm]{new/diagram}"), "{got}");
        assert!(got.contains("\\lstinputlisting[language=Python]{new/code.py}"), "{got}");
        assert!(got.contains("\\verbatiminput{new/raw.txt}"), "{got}");
        assert!(got.contains("\\inputminted[linenos]{python}{new/code.py}"), "{got}");
        assert!(got.contains("\\includegraphics<2->[width=1cm]{new/slide}"), "{got}");
        assert!(got.contains("\\import{new/}{part}"), "{got}");

        // Moving a chapter deeper rebases its relative `% !TeX root`.
        write(&root.join("chapters/one.tex"), "% !TeX root = ../main.tex\nBody\n");
        std::fs::create_dir_all(root.join("chapters/deep")).unwrap();
        let moved_chap = root.join("chapters/deep/one.tex");
        std::fs::rename(root.join("chapters/one.tex"), &moved_chap).unwrap();
        let chap_moves = [(root.join("chapters/one.tex"), moved_chap.clone())];
        let chap_updates = plan_reference_updates(
            &chap_moves,
            &root,
            &[(moved_chap, "% !TeX root = ../main.tex\nBody\n".to_string())],
        ).updates;
        assert_eq!(chap_updates.len(), 1);
        assert_eq!(chap_updates[0].updated_text, "% !TeX root = ../../main.tex\nBody\n");

        // R10L-05: CRLF, lone CR and a leading BOM, after a move and after
        // the root file's rename.
        write(&root.join("thesis.tex"), "\\documentclass{article}\n");
        for (lead, eol) in [("", "\r\n"), ("", "\r"), ("\u{feff}", "\n"), ("\u{feff}", "\r\n")] {
            let text = format!("{lead}% !TeX root = ../main.tex{eol}Body{eol}");
            let moved = root.join("chapters/deep/one.tex");
            let updates = plan_reference_updates(&chap_moves, &root, &[(moved, text.clone())]).updates;
            assert_eq!(updates.len(), 1, "{text:?}");
            assert_eq!(updates[0].updated_text, format!("{lead}% !TeX root = ../../main.tex{eol}Body{eol}"));
            let chapter = root.join("chapters/two.tex");
            let renamed = [(root.join("main.tex"), root.join("thesis.tex"))];
            let updates = plan_reference_updates(&renamed, &root, &[(chapter, text.clone())]).updates;
            assert_eq!(updates.len(), 1, "{text:?}");
            assert_eq!(updates[0].updated_text, format!("{lead}% !TeX root = ../thesis.tex{eol}Body{eol}"));
        }
    }

    /// The project's `.tex` files after `moves`, each with its text, and the moves.
    fn moved_project(root: &Path, files: &[(&str, &str)], moves: &[(&str, &str)]) -> (Vec<(PathBuf, PathBuf)>, Vec<(PathBuf, String)>) {
        for (name, text) in files {
            write(&root.join(name), text);
        }
        let moves: Vec<(PathBuf, PathBuf)> = moves
            .iter()
            .map(|(from, to)| {
                std::fs::create_dir_all(root.join(to).parent().unwrap()).unwrap();
                std::fs::rename(root.join(from), root.join(to)).unwrap();
                (root.join(from), root.join(to))
            })
            .collect();
        let mut texts = Vec::new();
        let mut pending = vec![root.to_path_buf()];
        while let Some(dir) = pending.pop() {
            for entry in std::fs::read_dir(dir).unwrap().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    pending.push(path);
                } else if path.extension().is_some_and(|e| e == "tex") {
                    texts.push((path.clone(), read(&path)));
                }
            }
        }
        texts.sort();
        (moves, texts)
    }

    /// The updated texts by project path.
    fn updated(updates: &[FileReferenceUpdate], root: &Path) -> Vec<(String, String)> {
        let mut texts: Vec<(String, String)> = updates
            .iter()
            .map(|u| (relative_posix_path(&u.file, root).unwrap(), u.updated_text.clone()))
            .collect();
        texts.sort();
        texts
    }

    #[test]
    fn reference_updates_resolve_each_file_from_the_folder_of_the_main_that_reads_it() {
        let doc = |body: &str| format!("\\documentclass{{article}}\n\\begin{{document}}\n{body}\n\\end{{document}}\n");
        let (paper, slides) = (doc("\\input{sections/intro}"), doc("\\input{sections/intro}"));
        let files = [
            ("main.tex", paper.as_str()),
            ("sections/intro.tex", "Paper\n"),
            ("slides/main.tex", slides.as_str()),
            ("slides/sections/intro.tex", "Slides \\includegraphics{fig}\n"),
            ("slides/fig.png", "png"),
        ];
        // The build target is the paper; each document reads its own sections/intro.
        let dir = TempDir::new("ref-owner");
        let root = dir.0.canonicalize().unwrap();
        let (moves, texts) = moved_project(&root, &files, &[("sections/intro.tex", "sections/opening.tex")]);
        assert_eq!(
            updated(&plan_reference_updates(&moves, &root, &texts).updates, &root),
            [("main.tex".into(), doc("\\input{sections/opening}"))]
        );
        // A slide chapter's figure is read from the slides' folder.
        let dir = TempDir::new("ref-owner-slides");
        let root = dir.0.canonicalize().unwrap();
        let (moves, texts) = moved_project(&root, &files, &[("slides/fig.png", "slides/chart.png")]);
        assert_eq!(
            updated(&plan_reference_updates(&moves, &root, &texts).updates, &root),
            [("slides/sections/intro.tex".into(), "Slides \\includegraphics{chart}\n".into())]
        );
    }

    /// A chapter with a `\documentclass` of its own (subfiles) is read from
    /// the folder of the main that reads it, then its own.
    #[test]
    fn a_chapter_with_its_own_documentclass_is_read_from_the_main_that_reads_it() {
        let main = "\\documentclass{article}\n\\usepackage{subfiles}\n\\begin{document}\n\\subfile{chapters/one}\n\\end{document}\n";
        let chapter = "\\documentclass[../main.tex]{subfiles}\n\\begin{document}\n\\includegraphics{figures/plot} \\includegraphics{local}\n\\end{document}\n";
        let files = [("main.tex", main), ("chapters/one.tex", chapter), ("figures/plot.png", "png"), ("chapters/local.png", "png")];
        let dir = TempDir::new("ref-subfile");
        let root = dir.0.canonicalize().unwrap();
        let (moves, texts) =
            moved_project(&root, &files, &[("figures/plot.png", "figures/chart.png"), ("chapters/local.png", "chapters/near.png")]);
        assert_eq!(
            updated(&plan_reference_updates(&moves, &root, &texts).updates, &root),
            [("chapters/one.tex".into(), chapter.replace("figures/plot", "figures/chart").replace("{local}", "{near}"))]
        );
    }

    /// A file no main reads is read from the build target's folder, then its
    /// own. A file mains in different folders read changes only where they
    /// all read the moved file and agree on its new name.
    #[test]
    fn reference_updates_for_a_file_read_by_no_main_or_by_several() {
        let doc = |body: &str| format!("\\documentclass{{article}}\n\\begin{{document}}\n{body}\n\\end{{document}}\n");
        let (paper, slides) = (doc("\\input{shared/abstract}"), doc("\\input{../shared/abstract}"));
        let files = [
            ("main.tex", paper.as_str()),
            ("slides/main.tex", slides.as_str()),
            ("shared/abstract.tex", "\\includegraphics{logo.png} \\includegraphics{badge.png}\n"),
            ("logo.png", "paper logo"),
            ("slides/logo.png", "slides logo"),
            ("shared/badge.png", "badge"),
            ("notes/draft.tex", "\\includegraphics{logo.png}\n"),
        ];
        let dir = TempDir::new("ref-owners");
        let root = dir.0.canonicalize().unwrap();
        let (moves, texts) = moved_project(&root, &files, &[("logo.png", "brand.png"), ("shared/badge.png", "shared/medal.png")]);
        assert_eq!(
            updated(&plan_reference_updates(&moves, &root, &texts).updates, &root),
            [
                ("notes/draft.tex".into(), "\\includegraphics{brand.png}\n".into()),
                ("shared/abstract.tex".into(), "\\includegraphics{logo.png} \\includegraphics{medal.png}\n".into()),
            ]
        );
    }

    /// `\graphicspath{{figures/}}` and `\includegraphics{plot}`: renaming
    /// `figures` changes the path's entry, and the figure keeps its name.
    #[test]
    fn renaming_a_graphics_path_folder_changes_the_entry_and_keeps_the_figures() {
        let main = "\\documentclass{article}\n\\usepackage{graphicx}\n\\input{setup}\n\
                    \\graphicspath{{figures/}{other/}{assets/deep/}}\n\\begin{document}\n\
                    \\includegraphics{plot}\n\\includegraphics{figures/plot}\n\\includegraphics{logo}\n\\end{document}\n";
        let files = [
            ("main.tex", main),
            ("setup.tex", "\\graphicspath{{figures}{./assets/deep}}\n"),
            ("figures/plot.png", "png"),
            ("assets/deep/logo.png", "png"),
        ];
        let dir = TempDir::new("ref-graphicspath");
        let root = dir.0.canonicalize().unwrap();
        let (moves, texts) = moved_project(&root, &files, &[("figures", "images")]);
        assert_eq!(
            updated(&plan_reference_updates(&moves, &root, &texts).updates, &root),
            [
                ("main.tex".into(), main.replace("{figures/}", "{images/}").replace("{figures/plot}", "{images/plot}")),
                ("setup.tex".into(), "\\graphicspath{{images}{./assets/deep}}\n".into()),
            ]
        );
        // A folder that holds a path's folder.
        let dir = TempDir::new("ref-graphicspath-outer");
        let root = dir.0.canonicalize().unwrap();
        let (moves, texts) = moved_project(&root, &files, &[("assets", "media")]);
        assert_eq!(
            updated(&plan_reference_updates(&moves, &root, &texts).updates, &root),
            [
                ("main.tex".into(), main.replace("{assets/deep/}", "{media/deep/}")),
                ("setup.tex".into(), "\\graphicspath{{figures}{media/deep}}\n".into()),
            ]
        );
    }

    #[test]
    fn a_reference_keeps_its_name_when_tex_cannot_read_the_new_one() {
        let text = "\\includegraphics{growth.png}\n\\bibliography{refs,other}\n\\input{intro}\n\\input{chapter}\n";
        for (from, to) in [("growth.png", "growth 50%.png"), ("refs.bib", "refs,2026.bib"), ("intro.tex", "intro}x.tex"), ("intro.tex", "intro#1.tex")] {
            let dir = TempDir::new("ref-unwritable");
            let root = dir.0.canonicalize().unwrap();
            let files = [("main.tex", text), (from, "x"), ("chapter.tex", "x")];
            let (moves, texts) = moved_project(&root, &files, &[(from, to), ("chapter.tex", "part.tex")]);
            let plan = plan_reference_updates(&moves, &root, &texts);
            assert_eq!(updated(&plan.updates, &root), [("main.tex".into(), text.replace("{chapter}", "{part}"))], "{to}");
            assert_eq!(plan.unwritable, [root.join("main.tex")], "{to}");
        }
        // A graphics path folder: its entry and the figures read through it stay.
        let dir = TempDir::new("ref-unwritable-path");
        let root = dir.0.canonicalize().unwrap();
        let text = "\\graphicspath{{figures/}}\n\\includegraphics{plot}\n";
        let files = [("main.tex", text), ("figures/plot.png", "png")];
        let (moves, texts) = moved_project(&root, &files, &[("figures", "50% figures")]);
        let plan = plan_reference_updates(&moves, &root, &texts);
        assert_eq!((plan.updates, plan.unwritable), (Vec::new(), vec![root.join("main.tex")]));
    }

    /// R12M-26, R12M-28, R12L-10: the cases the Swift twin runs too.
    #[test]
    fn shared_reference_update_cases() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../../Fixtures/editor/reference-updates.json");
        let fixture: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        let cases = fixture["cases"].as_array().unwrap();
        assert!(!cases.is_empty());
        for case in cases {
            let name = case["name"].as_str().unwrap();
            let source = case["source"].as_str().unwrap();
            let (from, to) = (case["move"][0].as_str().unwrap(), case["move"][1].as_str().unwrap());
            let mut files = vec![("main.tex", source)];
            match case["files"].as_array() {
                Some(others) => files.extend(others.iter().map(|file| (file.as_str().unwrap(), "x"))),
                None => files.push((from, "x")),
            }
            let dir = TempDir::new("ref-shared");
            let root = dir.0.canonicalize().unwrap();
            let (moves, texts) = moved_project(&root, &files, &[(from, to)]);
            let plan = plan_reference_updates(&moves, &root, &texts);
            let expected = case["expected"].as_str().unwrap_or(source);
            assert_eq!(plan.updates.first().map_or(source, |update| &update.updated_text), expected, "{name}");
            let unwritable = if case["unwritable"] == true { vec![root.join("main.tex")] } else { Vec::new() };
            assert_eq!(plan.unwritable, unwritable, "{name}");
        }
    }

    /// R12M-28: the class or style that a local class loads is followed too.
    #[test]
    fn reference_updates_follow_what_a_local_class_loads() {
        let dir = TempDir::new("ref-class");
        let root = dir.0.canonicalize().unwrap();
        for (name, text) in [
            ("main.tex", "\\documentclass{thesis}\n"),
            ("thesis.cls", "\\LoadClass[a4paper]{base}\n\\RequirePackage{look}\n"),
            ("cls/base.cls", "\\LoadClass{article}\n"),
            ("cls/look.sty", ""),
        ] {
            write(&root.join(name), text);
        }
        let mut model = crate::model::WorkspaceModel::new();
        model.project_url = Some(root.clone());
        model.project_files = ["main.tex", "thesis.cls", "cls/base.cls", "cls/look.sty"].map(|name| root.join(name)).to_vec();
        let moves = [("base.cls", "cls/base.cls"), ("look.sty", "cls/look.sty")].map(|(from, to)| (root.join(from), root.join(to)));
        let plan = plan_reference_updates(&moves, &root, &model.project_tex_texts()());
        assert_eq!(
            updated(&plan.updates, &root),
            [("thesis.cls".into(), "\\LoadClass[a4paper]{cls/base}\n\\RequirePackage{cls/look}\n".into())]
        );
    }

    /// R12L-10: a chapter read by `\input name` is read from its main's folder.
    #[test]
    fn reference_updates_follow_a_chapter_read_without_braces() {
        let doc = |body: &str| format!("\\documentclass{{article}}\n\\begin{{document}}\n{body}\n\\end{{document}}\n");
        let (paper, slides) = (doc("x"), doc("\\input sections/intro"));
        let files = [
            ("main.tex", paper.as_str()),
            ("slides/main.tex", slides.as_str()),
            ("slides/sections/intro.tex", "\\input figures/plot\n"),
            ("slides/figures/plot.tex", "x"),
        ];
        let dir = TempDir::new("ref-braceless");
        let root = dir.0.canonicalize().unwrap();
        let (moves, texts) = moved_project(&root, &files, &[("slides/figures/plot.tex", "slides/figures/chart.tex")]);
        assert_eq!(
            updated(&plan_reference_updates(&moves, &root, &texts).updates, &root),
            [("slides/sections/intro.tex".into(), "\\input figures/chart\n".into())]
        );
    }

    #[test]
    fn bare_input_skips_inter_argument_comments_and_leaves_expanding_names_alone() {
        let dir = TempDir::new("ref-expansion");
        let root = dir.0.canonicalize().unwrap();
        let text = concat!(
            "\\def\\suffix{B}\n\\input intro\\suffix\n\\input intro\\relaxed\n",
            "\\input intro% note\n\\suffix\n\\input intro% note\n B\n\\input\n\nintro\n",
            "\\input\nintro\n\\input% 한글\r\n  intro\\relax\n\\input intro% note\n\\end{document}\n",
        );
        let files = [("main.tex", text), ("intro.tex", "short"), ("introB.tex", "expanded")];
        let (moves, texts) = moved_project(&root, &files, &[("intro.tex", "moved.tex")]);
        let plan = plan_reference_updates(&moves, &root, &texts);
        assert_eq!(plan.updates.len(), 1);
        assert_eq!(plan.updates[0].updated_text, concat!(
            "\\def\\suffix{B}\n\\input intro\\suffix\n\\input intro\\relaxed\n",
            "\\input intro% note\n\\suffix\n\\input intro% note\n B\n\\input\n\nintro\n",
            "\\input\nmoved\n\\input% 한글\r\n  moved\\relax\n\\input moved% note\n\\end{document}\n",
        ));
    }

    /// R12L-09: a link is named by its own name, never by its target's.
    #[cfg(unix)]
    #[test]
    fn a_reference_to_a_link_keeps_the_links_name() {
        use std::os::unix::fs::symlink;
        let library = TempDir::new("ref-library");
        let shared = library.0.canonicalize().unwrap();
        write(&shared.join("run3/plot.pdf"), "pdf");
        write(&shared.join("run3/refs.bib"), "bib");
        let dir = TempDir::new("ref-links");
        let root = dir.0.canonicalize().unwrap();
        write(&root.join("figures/run3.png"), "png");
        symlink(shared.join("run3/plot.pdf"), root.join("figures/plot.pdf")).unwrap();
        symlink("run3.png", root.join("figures/latest.png")).unwrap();
        symlink(shared.join("run3"), root.join("data")).unwrap();
        symlink(shared.join("run3/refs.bib"), root.join("refs.bib")).unwrap();
        let text = "\\includegraphics{figures/plot}\n\\includegraphics{figures/latest.png}\n\\includegraphics{data/plot}\n\\bibliography{refs}\n";
        let moves = [("figures", "figs"), ("data", "runs"), ("refs.bib", "library.bib")]
            .map(|(from, to)| {
                std::fs::rename(root.join(from), root.join(to)).unwrap();
                (root.join(from), root.join(to))
            });
        let plan = plan_reference_updates(&moves, &root, &[(root.join("main.tex"), text.to_string())]);
        assert!(plan.unwritable.is_empty());
        assert_eq!(
            plan.updates.iter().map(|u| u.updated_text.as_str()).collect::<Vec<_>>(),
            ["\\includegraphics{figs/plot}\n\\includegraphics{figs/latest.png}\n\\includegraphics{runs/plot}\n\\bibliography{library}\n"]
        );

        // A dropped link too; a link to the open document would read itself.
        write(&root.join("main.tex"), "");
        symlink("main.tex", root.join("self.tex")).unwrap();
        let dropped = ["figs/plot.pdf", "runs/plot.pdf", "library.bib", "self.tex"].map(|name| root.join(name));
        let (inserted, unwritable) = latex_insertion_for_drop(&dropped, &root.join("main.tex"), &root, "");
        assert_eq!(
            inserted.as_deref(),
            Some("\\includegraphics{figs/plot.pdf}\n\\includegraphics{runs/plot.pdf}\n\\bibliography{library}")
        );
        assert!(unwritable.is_empty());
        // From a linked folder `..` leads where the folder really is.
        assert_eq!(relative_path_between(&root.join("runs"), &shared.join("logo.png")).as_deref(), Some("../logo.png"));
        assert_eq!(relative_path_between(&root, &root).as_deref(), Some("."));
        assert_eq!(relative_path_between(&root.join("figs"), &root).as_deref(), Some(".."));
    }

    /// R12W-13: NTFS finds `figures/plot.pdf` by `Figures/Plot`, so such a
    /// reference follows the move; on Linux the two folders are not one.
    #[test]
    fn reference_updates_compare_names_as_the_file_system_does() {
        let main = "\\graphicspath{{Figures/}}\n\\includegraphics{Figures/Plot}\n\\includegraphics{PLOT.pdf}\n\\input{Chapters/Intro}\n\\bibliography{Refs}\n";
        let files = [
            ("main.tex", main),
            ("figures/plot.pdf", "pdf"),
            ("chapters/intro.tex", "\\input{Chapters/more}\n"),
            ("chapters/more.tex", "x"),
            ("refs.bib", "bib"),
        ];
        let cases = [
            (("figures/plot.pdf", "figures/results.pdf"), vec![main.replace("Figures/Plot", "figures/results").replace("PLOT", "results")]),
            (("figures", "figs"), vec![main.replace("{Figures/}", "{figs/}").replace("Figures/Plot", "figs/Plot")]),
            (("chapters/intro.tex", "chapters/first.tex"), vec![main.replace("Chapters/Intro", "chapters/first")]),
            (("chapters", "parts"), vec![main.replace("Chapters/Intro", "parts/Intro"), "\\input{parts/more}\n".into()]),
            (("refs.bib", "library.bib"), vec![main.replace("{Refs}", "{library}")]),
        ];
        for (step, expected) in cases {
            let dir = TempDir::new("ref-case");
            let root = dir.0.canonicalize().unwrap();
            let (moves, texts) = moved_project(&root, &files, &[step]);
            let texts: Vec<String> = updated(&plan_reference_updates(&moves, &root, &texts).updates, &root).into_iter().map(|(_, text)| text).collect();
            // kpathsea finds `refs.bib` for `Refs`: it folds the last part.
            assert_eq!(texts, if cfg!(windows) || step.0 == "refs.bib" { expected } else { Vec::new() }, "{step:?}");
        }
    }

    #[test]
    fn r14l48_graphicspath_per_main_isolation_no_backward_fallback_and_ambiguous_plan() {
        let dir = TempDir::new("r14l48-graphicspath");
        let root = dir.0.canonicalize().unwrap();
        write(&root.join("figsA/plot_v2.png"), "A");
        write(&root.join("figsB/plot.png"), "B");
        let moves = vec![(root.join("figsA/plot.png"), root.join("figsA/plot_v2.png"))];
        let files = vec![
            (
                root.join("paperA.tex"),
                "\\documentclass{article}\n\\graphicspath{{figsA/}}\n\\begin{document}\n\\input{shared}\n\\end{document}\n".into(),
            ),
            (
                root.join("paperB.tex"),
                "\\documentclass{article}\n\\graphicspath{{figsB/}}\n\\begin{document}\n\\input{shared}\n\\end{document}\n".into(),
            ),
            (root.join("shared.tex"), "\\includegraphics{plot}\n".into()),
        ];
        let plan = plan_reference_updates(&moves, &root, &files);
        assert!(
            plan.updates.is_empty(),
            "shared.tex must not be rewritten when paperA and paperB disagree: {:?}",
            plan.updates
        );
        assert_eq!(plan.ambiguous, vec![root.join("shared.tex")]);

        // Also check reverse direction (only paperB's figure moved).
        write(&root.join("figsA/plot.png"), "A");
        write(&root.join("figsB/plot_v2.png"), "B");
        let _ = std::fs::remove_file(root.join("figsB/plot.png"));
        let moves_b = vec![(root.join("figsB/plot.png"), root.join("figsB/plot_v2.png"))];
        let plan_b = plan_reference_updates(&moves_b, &root, &files);
        assert!(plan_b.updates.is_empty());
        assert_eq!(plan_b.ambiguous, vec![root.join("shared.tex")]);

        // Forward `\input{setup}` declaring `\graphicspath` propagates into later figures in main.
        let setup_files = vec![
            (
                root.join("paperA.tex"),
                "\\documentclass{article}\n\\input{setup}\n\\begin{document}\n\\includegraphics{plot}\n\\end{document}\n".into(),
            ),
            (root.join("setup.tex"), "\\graphicspath{{figsB/}}\n".into()),
        ];
        let plan_setup = plan_reference_updates(&moves_b, &root, &setup_files);
        assert_eq!(plan_setup.updates.len(), 1);
        assert!(plan_setup.updates[0].updated_text.contains("plot_v2"));
        assert!(plan_setup.ambiguous.is_empty());
    }

    #[test]
    fn r14l52_r14w26_rename_entry_is_exclusive_and_rename_case_roundtrips() {
        let dir = TempDir::new("r14l52-rename");
        let root = dir.0.canonicalize().unwrap();
        let src = root.join("src.tex");
        let dst = root.join("dst.tex");
        write(&src, "source");
        write(&dst, "existing");
        let err = rename_entry(&src, "dst.tex", &root).unwrap_err();
        assert!(matches!(err, WorkspaceOpError::AlreadyExists(_)), "{err:?}");
        assert_eq!(std::fs::read_to_string(&dst).unwrap(), "existing");
        assert_eq!(std::fs::read_to_string(&src).unwrap(), "source");

        let upper = root.join("Src.tex");
        rename_case(&src, &upper).unwrap();
        assert!(!src.exists());
        assert_eq!(std::fs::read_to_string(&upper).unwrap(), "source");
    }

    #[test]
    fn r14w27_windows_fallback_skips_unreadable_and_uses_volume_flag() {
        // Skips unreadable/non-ASCII `None` probes instead of short-circuiting with `false`.
        assert!(probe_fallback_case_insensitivity([None, None, Some(true)], Some(true)));
        assert!(!probe_fallback_case_insensitivity([None, Some(false), Some(true)], Some(false)));
        // Empty / numeric-only / non-ASCII directory falls back to volume CS flag.
        assert!(probe_fallback_case_insensitivity([None, None], Some(false)));
        assert!(!probe_fallback_case_insensitivity([None, None], Some(true)));
        assert!(!probe_fallback_case_insensitivity(std::iter::empty(), None));
    }

    #[test]
    fn r14_win_cjk_84_char_filename_not_rejected_as_drive_letter() {
        let rel = format!("{}.tex", "가".repeat(84));
        assert_eq!(rel.encode_utf16().count(), 88);
        assert_eq!(rel.len(), 256);
        #[cfg(not(windows))]
        {
            let err = ensure_project_key(&rel).expect_err("expected 255-byte Unix failure");
            let msg = format!("{err:?}");
            assert!(
                !msg.contains("reads as a drive"),
                "84-char CJK filename produced bogus drive-letter error: {msg}"
            );
            assert!(msg.contains("255"), "expected length limit message: {msg}");
            assert!(validate_entry_name(&rel).is_err());
        }
        // Top-level drive-like name is rejected before creation.
        let dir = TempDir::new("r14w35-create");
        let root = dir.0.canonicalize().unwrap();
        assert!(create_new_file(&root, "1:2.tex", &root).is_err());
        assert!(!root.join("1:2.tex").exists());
    }

    #[test]
    fn r15l62_reference_updates_ignore_comments_in_graphicspath_and_import() {
        let dir = TempDir::new("r15l62-comments");
        let root = dir.0.canonicalize().unwrap();
        write(&root.join("real/fig.png"), "real");
        write(&root.join("fake/fig.png"), "fake");
        write(&root.join("figs/plot.png"), "plot");
        write(&root.join("chapters/ch1.tex"), "chapter");

        // Commented `{fake/}` inside `\graphicspath` must not corrupt live `\includegraphics{fig}`.
        let main_a = "\\documentclass{article}\n\\graphicspath{\n  {real/}\n  % {fake/}\n}\n\\begin{document}\n\\includegraphics{fig}\n\\end{document}\n";
        let files_a = vec![(root.join("main.tex"), main_a.to_string())];
        let plan_a = plan_reference_updates(
            &[(root.join("fake/fig.png"), root.join("fake/fig2.png"))],
            &root,
            &files_a,
        );
        assert!(plan_a.updates.is_empty(), "unexpected updates: {:?}", plan_a.updates);

        // Comment between `\graphicspath` and `{{figs/}}` and between `\import{chapters/}` and `{ch1}` still updates.
        let main_b = "\\documentclass{article}\n\\graphicspath % comment\n{{figs/}}\n\\begin{document}\n\\import{chapters/}% comment\n{ch1}\n\\end{document}\n";
        let files_b = vec![(root.join("main.tex"), main_b.to_string())];
        let plan_gp = plan_reference_updates(
            &[(root.join("figs"), root.join("images"))],
            &root,
            &files_b,
        );
        assert_eq!(plan_gp.updates.len(), 1);
        assert!(plan_gp.updates[0].updated_text.contains("{{images/}}"));

        let plan_imp = plan_reference_updates(
            &[(root.join("chapters/ch1.tex"), root.join("parts/ch1.tex"))],
            &root,
            &files_b,
        );
        assert_eq!(plan_imp.updates.len(), 1);
        assert!(plan_imp.updates[0].updated_text.contains("\\import{parts/}% comment\n{ch1}"));
    }

    #[test]
    fn r15l79_plan_copy_in_rejects_invalid_project_key() {
        let proj = TempDir::new("r15l79-proj");
        let ext = TempDir::new("r15l79-ext");
        let root = proj.0.canonicalize().unwrap();
        let bad = ext.0.join("1:2.tex");
        write(&bad, "hi");
        let err = plan_copy_in(&[bad], &root, &root).expect_err("expected InvalidName");
        assert!(matches!(err, WorkspaceOpError::InvalidName(_)), "{err:?}");
    }

    /// R16W-05: on a disk that ignores letter case `a.tex` lands on the
    /// `A.tex` just copied; it is left out and named, never written over it.
    #[test]
    fn r16w05_copy_never_overwrites_a_sibling_it_just_copied() {
        let base = TempDir::new("r16w05-copy");
        let (from, to) = (base.0.join("from"), base.0.join("to"));
        write(&from.join("A.tex"), "source");
        write(&from.join("sub/b.tex"), "b");
        write(&to.join("A.tex"), "sibling");
        assert_eq!(copy_entry_recursive(&from, &to).unwrap(), [from.join("A.tex")]);
        assert_eq!(std::fs::read_to_string(to.join("A.tex")).unwrap(), "sibling");
        assert_eq!(std::fs::read_to_string(to.join("sub/b.tex")).unwrap(), "b");
        let message = skipped_entries_error(&[from.join("A.tex")]).unwrap().to_string();
        assert!(message.contains("letter case") && message.contains("A.tex"), "{message}");
    }

    /// R16W-14: an import folder that holds only a comment is empty to TeX.
    #[test]
    fn r16w14_move_updates_an_import_whose_folder_is_only_a_comment() {
        let base = TempDir::new("r16w14-import");
        let root = base.0.canonicalize().unwrap();
        write(&root.join("parts/chapter.tex"), "Chapter\n");
        for (folder, updated) in [("", "parts/"), ("% chosen root\n", "parts/% chosen root\n"), ("% chosen root\r\n", "parts/% chosen root\r\n")] {
            let source = |folder: &str| format!("\\documentclass{{article}}\n\\usepackage{{import}}\n\\begin{{document}}\n\\import{{{folder}}}{{chapter}}\n\\end{{document}}\n");
            let plan = plan_reference_updates(
                &[(root.join("chapter.tex"), root.join("parts/chapter.tex"))],
                &root,
                &[(root.join("main.tex"), source(folder))],
            );
            assert_eq!(plan.updates.len(), 1, "{folder:?}");
            assert_eq!(plan.updates[0].updated_text, source(updated), "{folder:?}");
        }
    }

    /// R17W-06: an `\import`ed chapter reads its names from the import folder first and beside the
    /// main source next, except where LaTeX opens the name as written. The Swift twin is
    /// `testReferenceUpdaterReadsAnImportedChaptersNamesFromItsFolder`.
    #[test]
    fn r17w06_names_in_an_imported_chapter_follow_its_folder() {
        let base = TempDir::new("r17w06-import");
        let root = base.0.canonicalize().unwrap();
        for file in ["detail.tex", "parts/detail.tex", "parts/inner/deep.tex", "plot.pdf", "parts/plot.pdf", "figs/plot.pdf", "data.txt", "parts/data.txt", "inner/d.tex", "parts/inner/d.tex", "parts/sub/s.tex", "parts/own/p.pdf", "beside.tex"] {
            write(&root.join(file), file);
        }
        let main = |body: &str| (root.join("main.tex"), format!("\\documentclass{{article}}\n\\begin{{document}}\n{body}\n\\end{{document}}\n"));
        let plan = |main: (PathBuf, String), chapter: &str, old: &str, new: &str| {
            let files = [main, (root.join("parts/ch.tex"), chapter.to_string())];
            let plan = plan_reference_updates(&[(root.join(old), root.join(new))], &root, &files);
            assert!(plan.unwritable.is_empty() && plan.ambiguous.is_empty(), "{old}");
            plan.updates.into_iter().map(|update| update.updated_text).collect::<Vec<_>>()
        };
        for (chapter, old, new, updated) in [
            ("\\input{detail}", "detail.tex", "new.tex", None),
            ("\\input{detail}", "parts/detail.tex", "parts/new.tex", Some("\\input{new}")),
            ("\\input{beside}", "beside.tex", "new.tex", Some("\\input{new}")),
            ("\\input detail\n", "detail.tex", "new.tex", Some("\\input new\n")),
            ("\\includegraphics{plot}", "plot.pdf", "new.pdf", None),
            ("\\includegraphics{plot}", "parts/plot.pdf", "parts/new.pdf", Some("\\includegraphics{new}")),
            ("\\graphicspath{{figs/}}\\includegraphics{plot}", "plot.pdf", "new.pdf", None),
            ("\\graphicspath{{figs/}}\\includegraphics{plot}", "figs/plot.pdf", "figs/new.pdf", Some("\\graphicspath{{figs/}}\\includegraphics{new}")),
            ("\\graphicspath{{own/}}\\includegraphics{p}", "parts/own/p.pdf", "parts/own/q.pdf", Some("\\graphicspath{{own/}}\\includegraphics{q}")),
            ("\\verbatiminput{data.txt}", "data.txt", "new.txt", None),
            ("\\VerbatimInput{data.txt}", "data.txt", "new.txt", Some("\\VerbatimInput{new.txt}")),
            ("\\subimport{inner/}{d}", "inner/d.tex", "inner/new.tex", None),
            ("\\subimport{inner/}{d}", "parts/inner/d.tex", "parts/inner/new.tex", Some("\\subimport{inner/}{new}")),
        ] {
            let expected: Vec<String> = updated.map(String::from).into_iter().collect();
            assert_eq!(plan(main("\\import{parts/}{ch}"), chapter, old, new), expected, "{chapter}: {old}");
        }
        // Without an `\import`, `\subimport` starts beside the main source.
        assert_eq!(plan(main("\\input{parts/ch}"), "\\subimport{inner/}{d}", "inner/d.tex", "inner/new.tex"), ["\\subimport{inner/}{new}"]);
        // `\subfile` and a macro import from the chapter's folder.
        for reads in ["\\subfile{parts/ch}", "\\newcommand\\chap[1]{\\subimport{#1/}{ch}}\\chap{parts}"] {
            assert_eq!(plan(main(reads), "\\subimport{sub/}{s}", "parts/sub/s.tex", "parts/sub/new.tex"), ["\\subimport{sub/}{new}"], "{reads}");
            // `inner/d.tex` beside the main source is another file.
            assert_eq!(plan(main(reads), "\\subimport{inner/}{d}", "parts/inner/d.tex", "parts/inner/new.tex"), ["\\subimport{inner/}{new}"], "{reads}");
            assert!(plan(main(reads), "\\subimport{inner/}{d}", "inner/d.tex", "inner/new.tex").is_empty(), "{reads}");
        }
        // A nested `\subimport` looks in its own folder, then in the outer one, then beside the main source.
        let nested = |old: &str, new: &str| {
            let files = [main("\\import{parts/}{ch}"), (root.join("parts/ch.tex"), "\\subimport{inner/}{deep}".into()), (root.join("parts/inner/deep.tex"), "\\input{detail}".into())];
            let plan = plan_reference_updates(&[(root.join(old), root.join(new))], &root, &files);
            plan.updates.into_iter().map(|update| update.updated_text).collect::<Vec<_>>()
        };
        assert_eq!(nested("parts/detail.tex", "parts/new.tex"), ["\\input{new}"]);
        assert!(nested("detail.tex", "new.tex").is_empty());
        // The folder ends with the `\import`.
        let after = plan(main("\\import{parts/}{ch}\n\\includegraphics{plot}"), "\\graphicspath{{figs/}}", "plot.pdf", "new.pdf");
        assert_eq!(after, [main("\\import{parts/}{ch}\n\\includegraphics{new}").1]);
    }

    /// What `moved_project`'s files say after the move and its updates, by
    /// project path, and the plan's notices.
    fn after_move(files: &[(&str, &str)], step: (&str, &str)) -> (std::collections::HashMap<String, String>, Vec<String>) {
        let dir = TempDir::new("ref-after");
        let root = dir.0.canonicalize().unwrap();
        let (moves, mut texts) = moved_project(&root, files, &[step]);
        for (name, text) in files.iter().filter(|(name, _)| name.ends_with(".sty") && root.join(name).is_file()) {
            texts.push((root.join(name), text.to_string()));
        }
        let plan = plan_reference_updates(&moves, &root, &texts);
        let name = |path: &Path| relative_posix_path(path, &root).unwrap();
        let mut after: std::collections::HashMap<String, String> =
            texts.iter().map(|(path, text)| (name(path), text.clone())).collect();
        after.extend(updated(&plan.updates, &root));
        (after, plan.unwritable.iter().chain(&plan.ambiguous).chain(&plan.outside_includes).map(|path| name(path)).collect())
    }

    fn paper(packages: &str, body: &str) -> String {
        format!("\\documentclass{{article}}\n\\usepackage{{{packages}}}\n\\begin{{document}}\n{body}\n\\end{{document}}\n")
    }

    /// A chapter TeX looks up names in the folder of moves away from what it reads.
    #[test]
    fn a_moved_imported_chapter_still_reads_what_stayed() {
        let chapter = "\\input{../figs/table}\n\\input{near}\n\\includegraphics{../figs/plot}\n\\input{figs/root}\n";
        let deeper = chapter.replace("../figs", "../../figs");
        for reads in ["\\subimport{chapters/}{intro}", "\\import{chapters/}{intro}", "\\subfile{chapters/intro}"] {
            let main = paper("graphicx,import,subfiles", reads);
            let files = [
                ("main.tex", main.as_str()),
                ("chapters/intro.tex", chapter),
                ("chapters/near.tex", "x"),
                ("figs/table.tex", "x"),
                ("figs/root.tex", "x"),
                ("figs/plot.pdf", "x"),
            ];
            // `near` moves along, and `figs/root` is read beside the main file.
            let (after, told) = after_move(&files, ("chapters", "parts/chapters"));
            assert_eq!(after["main.tex"], main.replace("chapters", "parts/chapters"), "{reads}");
            assert_eq!(after["parts/chapters/intro.tex"], deeper, "{reads}");
            let (alone, told_alone) = after_move(&files, ("chapters/intro.tex", "parts/one/intro.tex"));
            assert_eq!(alone["parts/one/intro.tex"], deeper.replace("{near}", "{../../chapters/near}"), "{reads}");
            assert!(told.is_empty() && told_alone.is_empty(), "{reads}: {told:?} {told_alone:?}");
        }
    }

    /// `\input@path`, TEXINPUTS or a macro in `\graphicspath` can lead TeX to a
    /// file beside the source. Moving the source leaves such a name right.
    #[test]
    fn a_name_found_only_beside_the_moved_source_stays() {
        let text = "\\input{near}\n\\subimport{sub/}{part}\n\\graphicspath{{figs/}}\n\\includegraphics{plot}\n\\RequirePackage{helper}\n";
        let main = paper("graphicx,import", "\\input{chapters/two}");
        let unseen = paper("graphicx,import", "\\newcommand\\ch[1]{\\input{chapters/#1}}\\ch{two}");
        for main in [&main, &unseen] {
            let files = [
                ("main.tex", main.as_str()),
                ("chapters/two.tex", text),
                ("chapters/near.tex", "x"),
                ("chapters/sub/part.tex", "\\input{deep}\n"),
                ("chapters/sub/deep.tex", "x"),
                ("chapters/figs/plot.pdf", "x"),
                ("chapters/helper.sty", "x"),
            ];
            let (after, told) = after_move(&files, ("chapters/two.tex", "parts/deep/two.tex"));
            assert_eq!(after["parts/deep/two.tex"], text);
            assert_eq!(after["chapters/sub/part.tex"], files[3].1);
            assert!(told.is_empty(), "{told:?}");
            // The file itself is followed.
            let (after, _) = after_move(&files, ("chapters/near.tex", "chapters/next.tex"));
            assert_eq!(after["chapters/two.tex"], text.replace("{near}", "{next}"));
            let (after, _) = after_move(&files, ("chapters/figs", "chapters/img"));
            assert_eq!(after["chapters/two.tex"], text.replace("{figs/}", "{img/}"));
        }
    }

    /// TeX writes a chapter's `.aux` beside it, and by default not above the main file.
    #[test]
    fn an_include_that_leaves_the_main_folder_is_reported() {
        for (reads, told_at) in [("\\include{chapters/two}", vec!["paper/main.tex"]), ("\\input{chapters/two}", vec![])] {
            let main = paper("graphicx", reads);
            let files = [("main.tex", main.as_str()), ("chapters/two.tex", "x")];
            let (after, told) = after_move(&files, ("main.tex", "paper/main.tex"));
            assert_eq!(after["paper/main.tex"], main.replace("chapters", "../chapters"));
            assert_eq!(told, told_at, "{reads}");
            let (_, told) = after_move(&files, ("chapters", "parts"));
            assert!(told.is_empty(), "{reads}: {told:?}");
        }
        // It was there before the move.
        let main = paper("graphicx", "\\include{../chapters/two}");
        let files = [("paper/main.tex", main.as_str()), ("chapters/two.tex", "x")];
        let (after, told) = after_move(&files, ("chapters", "parts"));
        assert_eq!(after["paper/main.tex"], main.replace("chapters", "parts"));
        assert!(told.is_empty(), "{told:?}");
    }

    /// Plain names are read from the main file's folder: they stay when a
    /// chapter moves, and follow when the main file does.
    #[test]
    fn plain_names_follow_the_main_file_and_not_the_chapter() {
        let main = paper("graphicx,look", "\\graphicspath{{figs/}}\n\\input{sections/intro}\n\\includegraphics{plot}\n\\bibliography{refs}");
        let intro = "\\input{sections/detail}\n\\includegraphics{figs/plot}\n\\input{missing}\n";
        let files = [
            ("main.tex", main.as_str()),
            ("look.sty", "\\input{macros}\n\\RequirePackage{xcolor}\n"),
            ("macros.tex", "x"),
            ("sections/intro.tex", intro),
            ("sections/detail.tex", "x"),
            ("figs/plot.pdf", "x"),
            ("refs.bib", "x"),
        ];
        let (after, told) = after_move(&files, ("sections/intro.tex", "parts/deep/intro.tex"));
        assert_eq!(after["parts/deep/intro.tex"], intro);
        assert!(told.is_empty(), "{told:?}");

        let (after, told) = after_move(&files, ("main.tex", "paper/main.tex"));
        let moved = main.replace("{figs/}", "{../figs/}").replace("{sections", "{../sections").replace("{refs}", "{../refs}");
        assert_eq!(after["paper/main.tex"], moved.replace("graphicx,look", "graphicx,../look"));
        assert_eq!(after["look.sty"], files[1].1.replace("macros", "../macros"));
        assert_eq!(after["sections/intro.tex"], intro.replace("{sections", "{../sections").replace("{figs", "{../figs"));
        assert!(told.is_empty(), "{told:?}");

        // The whole paper moves: nothing it reads is anywhere else for it.
        let inside: Vec<(String, &str)> = files.iter().map(|(name, text)| (format!("thesis/{name}"), *text)).collect();
        let inside: Vec<(&str, &str)> = inside.iter().map(|(name, text)| (name.as_str(), *text)).collect();
        let (after, told) = after_move(&inside, ("thesis", "2026/thesis"));
        assert_eq!(after["2026/thesis/main.tex"], main);
        assert_eq!(after["2026/thesis/sections/intro.tex"], intro);
        assert!(told.is_empty(), "{told:?}");
    }

    /// After a move the old name can read another file of that name.
    #[test]
    fn a_name_that_would_read_a_namesake_after_a_move_is_rewritten() {
        let main = paper("import", "\\input{intro}");
        let files = [("main.tex", main.as_str()), ("intro.tex", "mine"), ("paper/intro.tex", "another")];
        let (after, _) = after_move(&files, ("main.tex", "paper/main.tex"));
        assert_eq!(after["paper/main.tex"], main.replace("{intro}", "{../intro}"));

        // A file moved into the import folder hides the one beside the main file.
        let main = paper("import", "\\import{parts/}{ch}");
        let files = [("main.tex", main.as_str()), ("parts/ch.tex", "\\input{detail}\n"), ("detail.tex", "mine"), ("other/detail.tex", "another")];
        let (after, _) = after_move(&files, ("other/detail.tex", "parts/detail.tex"));
        assert_eq!(after["parts/ch.tex"], "\\input{../detail}\n");
    }

    /// Two papers read one chapter: a name both can use is taken, and a
    /// chapter that would need two different names is reported.
    #[test]
    fn a_chapter_two_papers_read_changes_only_where_both_agree() {
        let paper_text = paper("graphicx", "\\input{shared/ch}");
        let files = [
            ("a.tex", paper_text.as_str()),
            ("b.tex", paper_text.as_str()),
            ("shared/ch.tex", "\\input{shared/detail}\n"),
            ("shared/detail.tex", "x"),
        ];
        let (after, told) = after_move(&files, ("a.tex", "paper/a.tex"));
        assert_eq!(after["paper/a.tex"], paper_text.replace("{shared", "{../shared"));
        assert_eq!(after["shared/ch.tex"], files[2].1);
        assert_eq!(told, ["shared/ch.tex"]);

        // One imports the folder that moves, one names it from its own.
        let importing = paper("import", "\\import{shared/}{ch}");
        let files = [("a.tex", importing.as_str()), ("b.tex", paper_text.as_str()), files[2], files[3]];
        let (after, told) = after_move(&files, ("shared", "common"));
        assert_eq!(after["common/ch.tex"], "\\input{common/detail}\n");
        assert_eq!(told, Vec::<String>::new());
    }

    /// `\import{dir}{sub/file}`: `dir` stays the folder the names inside start from.
    #[test]
    fn an_import_keeps_its_folder_half() {
        for (reads, step, expected) in [
            ("\\import{shared/}{sub/ch}", ("shared", "common"), "\\import{common/}{sub/ch}"),
            ("\\import{shared/}{sub/ch}", ("shared/sub", "shared/new"), "\\import{shared/}{new/ch}"),
            ("\\import{}{shared/sub/ch}", ("shared", "common"), "\\import{}{common/sub/ch}"),
        ] {
            let main = paper("import", reads);
            let files = [("main.tex", main.as_str()), ("shared/sub/ch.tex", "\\input{near}\n"), ("shared/near.tex", "x"), ("near.tex", "x")];
            let (after, told) = after_move(&files, step);
            assert_eq!(after["main.tex"], paper("import", expected));
            assert!(told.is_empty() && after.values().filter(|text| *text == "\\input{near}\n").count() == 1, "{expected}");
        }
    }

    /// A subfiles chapter names its main file in the class option.
    #[test]
    fn a_subfiles_chapter_follows_its_main_file() {
        let main = paper("subfiles", "\\subfile{chapters/one}");
        let chapter = |option: &str| format!("% \\documentclass[../main.tex]{{subfiles}}\n\\documentclass[{option}]{{subfiles}}\n\\begin{{document}}\nOne\n\\end{{document}}\n");
        for (option, step, at, expected) in [
            ("../main.tex", ("main.tex", "thesis.tex"), "chapters/one.tex", "../thesis.tex"),
            ("../main", ("main.tex", "thesis.tex"), "chapters/one.tex", "../thesis"),
            ("\"../main.tex\"", ("main.tex", "thesis.tex"), "chapters/one.tex", "\"../thesis.tex\""),
            (" ../main.tex ", ("main.tex", "논문.tex"), "chapters/one.tex", " ../논문.tex "),
            ("../main.tex", ("main.tex", "paper/main.tex"), "chapters/one.tex", "../paper/main.tex"),
            ("../main", ("chapters/one.tex", "parts/deep/one.tex"), "parts/deep/one.tex", "../../main"),
            ("../main.tex", ("chapters", "parts"), "parts/one.tex", "../main.tex"),
            ("\\mainfile", ("main.tex", "thesis.tex"), "chapters/one.tex", "\\mainfile"),
            // Read from the project folder, where the build may start.
            ("main", ("chapters/one.tex", "parts/deep/one.tex"), "parts/deep/one.tex", "main"),
        ] {
            let text = chapter(option);
            let (after, told) = after_move(&[("main.tex", &main), ("chapters/one.tex", &text)], step);
            assert_eq!(after[at], chapter(expected), "{option} {step:?}");
            assert!(told.is_empty(), "{option} {step:?}: {told:?}");
        }
        // LaTeX splits options at a comma and drops their spaces.
        for name in ["a,b.tex", "my thesis.tex", "a]b.tex"] {
            let text = chapter("../main.tex");
            let (after, told) = after_move(&[("main.tex", &main), ("chapters/one.tex", &text)], ("main.tex", name));
            assert_eq!((&after["chapters/one.tex"], told), (&text, vec!["chapters/one.tex".to_string()]), "{name}");
        }
        // Another class's options name no file.
        let text = "\\documentclass[main]{article}\n";
        let (after, _) = after_move(&[("main.tex", "x"), ("one.tex", text)], ("main.tex", "thesis.tex"));
        assert_eq!(after["one.tex"], text);
    }

    #[test]
    fn r19m18_extended_file_commands_are_rewritten() {
        let dir = TempDir::new("r19m18-cmds");
        let root = dir.0.canonicalize().unwrap();
        let main = root.join("main.tex");
        write(&root.join("ourpkg.sty"), "");
        write(&root.join("src/a.txt"), "x = 1\n");
        write(&root.join("src/ex.tex"), "code\n");
        write(&root.join("images/plot.pdf"), "pdf");
        write(&root.join("tables/t.csv"), "a,b\n");
        write(&root.join("chapters/two.tex"), "");
        write(&root.join("appendix.tex"), "");
        let text = concat!(
            "\\documentclass{article}\n",
            "\\RequirePackageWithOptions{mypkg}\n",
            "\\begin{document}\n",
            "\\BVerbatimInput{code/a.txt}\n",
            "\\LVerbatimInput{code/a.txt}\n",
            "\\begin{overpic}[width=2cm]{figs/plot}\\end{overpic}\n",
            "\\DTLloaddb{d}{data/t.csv}\n",
            "\\tcbinputlisting{listing file=code/ex.tex, listing only}\n",
            "\\csvloop{file=data/t.csv, command=\\name}\n",
            "\\subfileinclude{chapters/one}\n",
            "\\externaldocument{supp}\n",
            "\\end{document}\n",
        );
        let moves = [
            (root.join("mypkg.sty"), root.join("ourpkg.sty")),
            (root.join("code"), root.join("src")),
            (root.join("figs"), root.join("images")),
            (root.join("data"), root.join("tables")),
            (root.join("chapters/one.tex"), root.join("chapters/two.tex")),
            (root.join("supp.tex"), root.join("appendix.tex")),
        ];
        let plan = plan_reference_updates(&moves, &root, &[(main.clone(), text.to_string())]);
        assert_eq!(plan.updates.len(), 1);
        let updated = &plan.updates[0].updated_text;
        assert!(updated.contains("\\RequirePackageWithOptions{ourpkg}"), "{updated}");
        assert!(updated.contains("\\BVerbatimInput{src/a.txt}"), "{updated}");
        assert!(updated.contains("\\LVerbatimInput{src/a.txt}"), "{updated}");
        assert!(updated.contains("\\begin{overpic}[width=2cm]{images/plot}"), "{updated}");
        assert!(updated.contains("\\DTLloaddb{d}{tables/t.csv}"), "{updated}");
        assert!(updated.contains("\\tcbinputlisting{listing file=src/ex.tex, listing only}"), "{updated}");
        assert!(updated.contains("\\csvloop{file=tables/t.csv, command=\\name}"), "{updated}");
        assert!(updated.contains("\\subfileinclude{chapters/two}"), "{updated}");
        assert!(updated.contains("\\externaldocument{appendix}"), "{updated}");
    }

    #[test]
    fn r19m38_tikz_files_are_rewritten_when_passed() {
        let dir = TempDir::new("r19m38-tikz");
        let root = dir.0.canonicalize().unwrap();
        let main = root.join("main.tex");
        let diagram = root.join("figs/diagram.tikz");
        write(&root.join("data/new.csv"), "x,y\n1,2\n");
        let main_text = "\\documentclass{article}\n\\begin{document}\n\\input{figs/diagram.tikz}\n\\end{document}\n";
        let tikz_text = "\\addplot table {data/old.csv};\n";
        let moves = [(root.join("data/old.csv"), root.join("data/new.csv"))];
        let plan = plan_reference_updates(
            &moves,
            &root,
            &[(main, main_text.to_string()), (diagram.clone(), tikz_text.to_string())],
        );
        let upd = plan.updates.iter().find(|u| u.file == diagram).expect("diagram.tikz update");
        assert_eq!(upd.updated_text, "\\addplot table {data/new.csv};\n");
    }

    /// The app's own reading and plan for `moves` in a project of `files`:
    /// the texts that change, and the places with a name that lost its file.
    fn planned(files: &[(&str, &[u8])], moves: &[(&str, &str)]) -> (Vec<(String, String)>, Vec<String>) {
        let dir = TempDir::new("ref-planned");
        let root = dir.0.canonicalize().unwrap();
        for (name, bytes) in files {
            std::fs::create_dir_all(root.join(name).parent().unwrap()).unwrap();
            std::fs::write(root.join(name), bytes).unwrap();
        }
        let moves: Vec<(PathBuf, PathBuf)> = moves.iter().map(|(from, to)| (root.join(from), root.join(to))).collect();
        for (from, to) in &moves {
            std::fs::create_dir_all(to.parent().unwrap()).unwrap();
            std::fs::rename(from, to).unwrap();
        }
        let mut model = crate::model::WorkspaceModel::new();
        model.project_url = Some(root.clone());
        let mut folders = vec![root.clone()];
        while let Some(folder) = folders.pop() {
            for entry in std::fs::read_dir(folder).unwrap().flatten() {
                let into = if entry.path().is_dir() { &mut folders } else { &mut model.project_files };
                into.push(entry.path());
            }
        }
        model.project_files.sort();
        let plan = plan_reference_updates(&moves, &root, &model.project_tex_texts()());
        assert!(plan.unwritable.is_empty() && plan.ambiguous.is_empty(), "{plan:?}");
        let places = plan.lost_names.iter().map(|(file, line)| format!("{}:{line}", relative_posix_path(file, &root).unwrap()));
        (updated(&plan.updates, &root), places.collect())
    }

    /// The app cannot write such a file back, so its references are listed.
    #[test]
    fn r20d10_a_reference_in_a_file_that_is_not_utf8_is_listed_and_not_edited() {
        let main = paper("graphicx", "\\input{part}");
        let part = "% Universit\u{e9}\r\n\\includegraphics{img/a.png}\r\n\\includegraphics{b.png}\r\n";
        let latin1: Vec<u8> = part.chars().map(|c| c as u8).collect();
        let utf16: Vec<u8> = "\u{feff}".chars().chain(part.chars()).flat_map(|c| (c as u16).to_le_bytes()).collect();
        for (text, edited) in [(latin1.as_slice(), false), (&utf16, false), (part.as_bytes(), true)] {
            for step in [("img/a.png", "pics/a.png"), ("img", "pics")] {
                let (updates, places) = planned(&[("main.tex", main.as_bytes()), ("part.tex", text), ("img/a.png", b"x"), ("b.png", b"x")], &[step]);
                if edited {
                    assert_eq!((updates, places), (vec![("part.tex".into(), part.replace("img/", "pics/"))], vec![]), "{step:?}");
                } else {
                    assert_eq!((updates, places), (vec![], vec!["part.tex:2".to_string()]), "{step:?}");
                }
            }
        }
        // Nothing in it is about what moved.
        let (updates, places) = planned(&[("main.tex", main.as_bytes()), ("part.tex", &latin1), ("img/a.png", b"x"), ("c.png", b"x")], &[("c.png", "d.png")]);
        assert_eq!((updates, places), (vec![], vec![]));
    }

    #[test]
    fn r20d11_every_kind_of_tex_source_is_read_and_clo_and_ldf_are_only_listed() {
        let main = paper("graphicx", "x");
        let text = "\\includegraphics{img/a.png}\n";
        let kinds = ["fig.tikz", "plot.pgf", "draw.pdf_tex", "local.cls", "local.sty", "UPPER.TIKZ", "size10.clo", "dutch.ldf"];
        let mut files: Vec<(&str, &[u8])> = kinds.iter().map(|name| (*name, text.as_bytes())).collect();
        files.extend([("main.tex", main.as_bytes()), ("img/a.png", b"x")]);
        let (updates, places) = planned(&files, &[("img/a.png", "pics/a.png")]);
        let mut names: Vec<&str> = updates.iter().map(|(name, _)| name.as_str()).collect();
        names.sort();
        assert_eq!(names, ["UPPER.TIKZ", "draw.pdf_tex", "fig.tikz", "local.cls", "local.sty", "plot.pgf"]);
        assert!(updates.iter().all(|(_, updated)| *updated == text.replace("img", "pics")));
        assert_eq!(places, ["dutch.ldf:1", "size10.clo:1"]);
    }

    #[test]
    fn r20d11_a_source_over_the_size_limit_is_not_read() {
        let dir = TempDir::new("ref-large");
        let path = dir.0.join("plot.pgf");
        std::fs::File::create(&path).unwrap().set_len(crate::model::MAX_TEXT_BYTES + 1).unwrap();
        let mut model = crate::model::WorkspaceModel::new();
        model.project_files = vec![path];
        assert!(model.project_tex_texts()().is_empty());
    }

    /// kpathsea takes `a.PNG` for `a.png` when no file has the exact name.
    /// Each case was built with pdfTeX before and after.
    #[test]
    #[cfg(not(windows))]
    fn r20d12_a_file_name_in_another_letter_case_is_followed() {
        let doc = |body: &str| paper("graphicx,import", body);
        for (body, others, step, expected) in [
            // The author's spelling of the file stays; so does a missing suffix.
            ("\\includegraphics{img/a.png}", vec!["img/a.PNG"], ("img", "pics"), Ok("\\includegraphics{pics/a.png}")),
            ("\\includegraphics{./img/a}", vec!["img/A.PNG"], ("img", "pics"), Ok("\\includegraphics{pics/a}")),
            ("\\includegraphics{a.png}", vec!["A.PNG"], ("A.PNG", "img/A.PNG"), Ok("\\includegraphics{img/a.png}")),
            ("\\includegraphics{a.png}", vec!["A.PNG"], ("A.PNG", "b.PNG"), Ok("\\includegraphics{b.PNG}")),
            ("\\includegraphics{a.png}", vec!["A.PNG"], ("A.PNG", "a.png"), Ok("\\includegraphics{a.png}")),
            ("\\input{sec/Two}", vec!["sec/two.tex"], ("sec", "parts"), Ok("\\input{parts/Two}")),
            ("\\import{sec/}{TWO.TEX}", vec!["sec/two.tex"], ("sec", "parts"), Ok("\\import{parts/}{TWO.TEX}")),
            ("\\usepackage{sty/My}", vec!["sty/my.sty"], ("sty", "lib"), Ok("\\usepackage{lib/My}")),
            // The exact name wins in its folder, whatever else is there.
            ("\\includegraphics{img/a.png}", vec!["img/a.png", "img/a.PNG"], ("img/a.PNG", "img/b.PNG"), Ok("\\includegraphics{img/a.png}")),
            ("\\input{sec/two}", vec!["sec/two", "sec/Two.tex"], ("sec/Two.tex", "sec/new.tex"), Ok("\\input{sec/two}")),
            // A folder is searched for both before the next one.
            ("\\graphicspath{{p/}{q/}}\\includegraphics{a.png}", vec!["p/A.PNG", "q/a.png"], ("p/A.PNG", "p/b.PNG"), Ok("\\graphicspath{{p/}{q/}}\\includegraphics{b.PNG}")),
            ("\\graphicspath{{p/}{q/}}\\includegraphics{a}", vec!["p/A.PNG", "q/a.png"], ("q/a.png", "q/b.png"), Ok("\\graphicspath{{p/}{q/}}\\includegraphics{a}")),
            ("\\includegraphics{a}", vec!["a.PDF", "a.png"], ("a.PDF", "b.PDF"), Ok("\\includegraphics{b}")),
            // One that comes in may win over the file the name read.
            ("\\includegraphics{img/a.png}", vec!["img/A.PNG", "a.png"], ("a.png", "img/a.png"), Ok("\\includegraphics{img/A.PNG}")),
            // Two are not decided, and a folder's name is never folded.
            ("\\includegraphics{img/a.png}", vec!["img/A.png", "img/a.PNG"], ("img", "pics"), Err("main.tex:4")),
            ("\\includegraphics{img/a.png}", vec!["img/A.png", "img/a.PNG"], ("img/A.png", "img/b.png"), Err("main.tex:4")),
            ("\\includegraphics{Img/a.png}", vec!["Img/b.png", "img/a.png"], ("img/a.png", "img/c.png"), Err("main.tex:4")),
        ] {
            let main = doc(body);
            let mut files = vec![("main.tex", main.as_bytes())];
            files.extend(others.iter().map(|name| (*name, b"x".as_slice())));
            let (updates, places) = planned(&files, &[step]);
            let text = updates.first().map_or(main.as_str(), |(_, text)| text);
            assert_eq!(text, doc(expected.unwrap_or(body)), "{body} {others:?} {step:?}");
            assert_eq!(places, expected.err().into_iter().collect::<Vec<_>>(), "{body} {others:?} {step:?}");
        }
        // The chapter is read by its folded name, so its own names are followed.
        let main = doc("\\import{sec/}{one}");
        let files: [(&str, &[u8]); 3] = [("main.tex", main.as_bytes()), ("sec/ONE.TEX", b"\\includegraphics{a.png}\n"), ("sec/a.PNG", b"x")];
        let (updates, _) = planned(&files, &[("sec/a.PNG", "sec/img/a.PNG")]);
        assert_eq!(updates, [("sec/ONE.TEX".into(), "\\includegraphics{img/a.png}\n".into())]);
    }

    /// The commands the planner does not know keep the old name: each place is listed.
    #[test]
    fn r20d14_a_name_that_lost_its_file_in_an_unknown_command_is_listed() {
        let file = ("img/a.png", "pics/a.png");
        let folder = ("img", "pics");
        for (body, step, listed) in [
            ("\\plotone{img/a.png}", file, true),
            ("\\plotone{ ./img/a.png }", file, true),
            ("\\fig[width=2cm]{img/a}{The caption}", file, true),
            ("\\plottwo{x.png}{img/a.png}", file, true),
            ("\\pgfimage[width=1cm]{img/a}", file, true),
            ("\\epsfbox{img/a.png}", file, true),
            ("\\epsfbox img/a.png \\hfill", file, true),
            ("\\psfig{figure=img/a.png,width=3cm}", file, true),
            ("\\special{psfile=img/a.png hscale=50}", file, true),
            ("\\begin{overlay}[width=2cm]{img/a.png}\\end{overlay}", file, true),
            ("\\def\\pic{img/a.png}\\includegraphics{\\pic}", file, true),
            ("\\def\\pic{img/a}\\includegraphics{\\pic}", file, true),
            ("\\includegraphics{\\figs/a.png}", file, true),
            ("\\includegraphics{\\figs/a}", file, true),
            ("\\includegraphics{\\figs a.png}", file, true),
            ("\\includegraphics{\\figs a}", file, true),
            ("\\newcommand{\\fig}[1]{\\includegraphics{\\figs/#1}}\\fig{a}", file, true),
            ("\\graphicspath{{\\figs/}}\\includegraphics{a.png}", file, true),
            ("\\plotone{img/a.png}", folder, true),
            ("\\plotone{img/a}", folder, true),
            ("\\newcommand{\\fig}[1]{\\includegraphics{img/#1}}", folder, true),
            ("\\newcommand{\\figs}{img}\\includegraphics{\\figs/a}", folder, true),
            ("\\def\\figs{img/}\\includegraphics{\\figs a}", folder, true),
            // Not the file, or its name still fits.
            ("\\plotone{img/b.png}", file, false),
            ("\\plotone{other/a.png}", file, false),
            ("\\plotone{img/b.png}", ("img/b.png", "img/a2.png"), true),
            ("\\plotone{img/missing.png}", folder, false),
            ("\\includegraphics{img/a.png}", file, false),
            ("% \\plotone{img/a.png}", file, false),
            ("\\verb|\\plotone{img/a.png}|", file, false),
            ("\\label{a}\\ref{a}\\eqref{a}\\cite{a}\\cite[see][]{b,a}", file, false),
            ("\\bibitem{a} \\begin{a}\\end{a} $\\frac{a}{2}$ {\\bf a} \\foo{\\bf see a} \\textbf{a} \\section{a} {a} a", file, false),
            ("\\newcommand{\\a}{a}", file, false),
            ("\\begin{tabular}{a}\\end{tabular}", file, false),
            ("\\pgfusepath{a}", file, false),
            ("\\arabic{style}", ("style.sty", "look.sty"), false),
            ("\\RequirePackage{\\dir/style}", ("style.sty", "look.sty"), true),
            ("\\{img/x\\} and a.png or img", folder, false),
        ] {
            let main = paper("graphicx", &format!("{body}\nx"));
            let files: [(&str, &[u8]); 4] = [("main.tex", main.as_bytes()), ("img/a.png", b"x"), ("img/b.png", b"x"), ("style.sty", b"")];
            let (_, places) = planned(&files, &[step]);
            assert_eq!(places, if listed { vec!["main.tex:4"] } else { vec![] }, "{body} {step:?}");
        }
    }

    /// Lines are counted in the text after the move, and one line comes once.
    #[test]
    fn r20d14_places_are_lines_after_the_updates() {
        let main = paper("graphicx", "\\includegraphics{img/a.png}\n\\plotone{img/a.png}\\plotone{img/a.png}\n\\includegraphics{img/a.png}\n\\input{part}").replace('\n', "\r\n");
        let files: [(&str, &[u8]); 3] = [("main.tex", main.as_bytes()), ("part.tex", b"x\r\\plotone{img/a.png}\r"), ("img/a.png", b"x")];
        let (updates, places) = planned(&files, &[("img/a.png", "a folder/of/pictures/a.png")]);
        assert_eq!(updates, [("main.tex".into(), main.replace("\\includegraphics{img", "\\includegraphics{a folder/of/pictures"))]);
        assert_eq!(places, ["main.tex:5", "part.tex:2"]);
    }

    /// What the plan changes or reports already is not listed once more.
    #[test]
    fn r20d14_a_name_the_plan_deals_with_is_not_listed() {
        let main = paper("subfiles,import", "\\subfile{chapters/one}\n\\import{chapters/}{two}");
        let chapter = "\\documentclass[../main]{subfiles}\n";
        for step in [("main.tex", "thesis.tex"), ("chapters", "parts"), ("chapters/one.tex", "parts/deep/one.tex"), ("chapters/two.tex", "chapters/new.tex")] {
            let files: [(&str, &[u8]); 3] = [("main.tex", main.as_bytes()), ("chapters/one.tex", chapter.as_bytes()), ("chapters/two.tex", b"x")];
            assert_eq!(planned(&files, &[step]).1, Vec::<String>::new(), "{step:?}");
        }
        // TeX cannot read the new name.
        let dir = TempDir::new("ref-told-once");
        let root = dir.0.canonicalize().unwrap();
        let main = paper("graphicx", "\\includegraphics{a}");
        let (moves, texts) = moved_project(&root, &[("main.tex", &main), ("a.png", "x")], &[("a.png", "50%.png")]);
        let plan = plan_reference_updates(&moves, &root, &texts);
        assert_eq!((plan.unwritable, plan.lost_names), (vec![root.join("main.tex")], vec![]));
    }

    /// A folder of the same name, a word that never named the file and a web
    /// address are no lost names; a word that did name it is one, in any case.
    #[test]
    fn r20d14_only_a_name_that_could_read_the_old_file_is_listed() {
        for (body, step, lost) in [
            ("\\graphicspath{{figures/}}\n\\input{figures}", ("figures.tex", "figs.tex"), 0),
            ("The \\gls{plot} is \\unknown{plot}.", ("figures/plot.png", "figs/plot.png"), 0),
            ("The \\gls{plot} and \\footnote{plot}.", ("plot.png", "figs/plot.png"), 0),
            ("\\tikzsetnextfilename{plot}", ("figures/plot.png", "figs/plot.png"), 1),
            ("\\plotone{Plot}", ("plot.png", "figs/plot.png"), usize::from(!cfg!(windows))),
            ("\\url{x} https://example.org/a/b.pdf {https://example.org/a/b.pdf}", ("main.tex", "sub/main.tex"), 0),
        ] {
            let main = paper("graphicx", body);
            let files: Vec<(&str, &[u8])> =
                [("main.tex", main.as_bytes()), ("figures/a.png", b"x"), (step.0, b"x")].into_iter().take(if step.0 == "main.tex" { 2 } else { 3 }).collect();
            assert_eq!(planned(&files, &[step]).1.len(), lost, "{body}");
        }
    }

    /// Two files that differ in case only: TeX reads one of them, and the move
    /// of the main file takes both out of its reach.
    #[cfg(unix)]
    #[test]
    fn r20d12_an_undecided_name_is_listed_when_the_main_file_moves() {
        let main = paper("graphicx", "\\includegraphics{img/a.png}");
        let files: [(&str, &[u8]); 3] = [("main.tex", main.as_bytes()), ("img/A.png", b"x"), ("img/a.PNG", b"x")];
        assert_eq!(planned(&files, &[("main.tex", "paper/main.tex")]), (vec![], vec!["paper/main.tex:4".to_string()]));
    }

    /// A name that has a file again is no news: another file took it.
    #[test]
    fn r20d14_a_name_that_is_taken_again_is_not_listed() {
        let main = paper("graphicx", "\\plotone{img/a.png}");
        let files: [(&str, &[u8]); 3] = [("main.tex", main.as_bytes()), ("img/a.png", b"x"), ("new/a.png", b"x")];
        let (_, places) = planned(&files, &[("img/a.png", "old/a.png"), ("new/a.png", "img/a.png")]);
        assert_eq!(places, Vec::<String>::new());
    }

    /// The main file leaves: a name only an unknown command reads stays behind.
    #[test]
    fn r20d14_a_moved_main_file_lists_the_names_it_left() {
        let main = paper("graphicx", "\\plotone{img/a}\n\\includegraphics{img/a}\nand/or");
        let files: [(&str, &[u8]); 2] = [("main.tex", main.as_bytes()), ("img/a.png", b"x")];
        let (updates, places) = planned(&files, &[("main.tex", "paper/main.tex")]);
        assert_eq!(updates, [("paper/main.tex".into(), main.replace("\\includegraphics{img", "\\includegraphics{../img"))]);
        assert_eq!(places, ["paper/main.tex:4"]);
        // With its pictures, nothing changes for it.
        let files: [(&str, &[u8]); 2] = [("p/main.tex", main.as_bytes()), ("p/img/a.png", b"x")];
        assert_eq!(planned(&files, &[("p", "q")]), (vec![], vec![]));
    }

    /// R22D-11: `\_` and `\string_` underscore escapes in reference arguments
    /// are decoded and rewritten (preserving the escape style), while paths
    /// continuing with any other macro or parameter are never rewritten and
    /// are reported in `lost_names`.
    #[test]
    fn r22d11_escaped_underscores_are_rewritten_preserving_style() {
        for (written, step, expected) in [
            // Controls and triggers when moving `pic` -> `figures/pic`.
            (r"\includegraphics[width=2cm]{pic/top_k.png}", ("pic", "figures/pic"), r"\includegraphics[width=2cm]{figures/pic/top_k.png}"),
            (r"\includegraphics[width=2cm]{pic/top\_k.png}", ("pic", "figures/pic"), r"\includegraphics[width=2cm]{figures/pic/top\_k.png}"),
            (r"\includegraphics[width=2cm]{pic/top\string_k.png}", ("pic", "figures/pic"), r"\includegraphics[width=2cm]{figures/pic/top\string_k.png}"),
            (r"\includegraphics{pic/top\string _k.png}", ("pic", "figures/pic"), r"\includegraphics{figures/pic/top\string_k.png}"),
            (r"\includegraphics{pic/top\_k}", ("pic", "figures/pic"), r"\includegraphics{figures/pic/top\_k}"),
            // Destination folder or renamed file itself contains `_`.
            (r"\includegraphics{pic/top_k.png}", ("pic", "my_figs/pic"), r"\includegraphics{my_figs/pic/top_k.png}"),
            (r"\includegraphics{pic/top\_k.png}", ("pic", "my_figs/pic"), r"\includegraphics{my\_figs/pic/top\_k.png}"),
            (r"\includegraphics{pic/top\string_k.png}", ("pic", "my_figs/pic"), r"\includegraphics{my\string_figs/pic/top\string_k.png}"),
            (r"\includegraphics{pic/top\_k.png}", ("pic/top_k.png", "pic/new_name.png"), r"\includegraphics{pic/new\_name.png}"),
            (r"\includegraphics{pic/top\string_k.png}", ("pic/top_k.png", "pic/new_name.png"), r"\includegraphics{pic/new\string_name.png}"),
            (r"\includegraphics{pic/top\_k.png}", ("pic/top_k.png", "pic/plain.png"), r"\includegraphics{pic/plain.png}"),
        ] {
            let main = paper("graphicx", written);
            let files: [(&str, &[u8]); 2] = [("main.tex", main.as_bytes()), ("pic/top_k.png", b"x")];
            let (updates, places) = planned(&files, &[step]);
            assert_eq!(updates, vec![("main.tex".into(), paper("graphicx", expected))], "{written} {step:?}");
            assert!(places.is_empty(), "{written} {step:?}: {places:?}");
        }
        // `\input` with `\_` is traced as a child and updated too.
        let main = paper("graphicx", r"\input{sec/chap\_1}");
        let chap = r"\includegraphics{pic/top\_k.png}";
        let files: [(&str, &[u8]); 3] = [
            ("main.tex", main.as_bytes()),
            ("sec/chap_1.tex", chap.as_bytes()),
            ("pic/top_k.png", b"x"),
        ];
        let (updates, places) = planned(&files, &[("sec", "chapters/sec"), ("pic", "figures/pic")]);
        assert!(places.is_empty(), "{places:?}");
        assert!(updates.iter().any(|(f, t)| f == "main.tex" && t.contains(r"\input{chapters/sec/chap\_1}")), "{updates:?}");
        assert!(updates.iter().any(|(f, t)| f == "chapters/sec/chap_1.tex" && t.contains(r"\includegraphics{figures/pic/top\_k.png}")), "{updates:?}");
    }

    #[test]
    fn r22d11_paths_preceding_other_macros_are_only_listed_never_rewritten() {
        let folder = ("pic", "figures/pic");
        let file = ("pic/top_k.png", "figures/top_k.png");
        for (body, step, listed) in [
            // Folder moved: continuing with any other macro or parameter is listed, never rewritten.
            (r"\includegraphics{pic/\name.png}", folder, true),
            (r"\includegraphics{pic/top\_k\foo.png}", folder, true),
            (r"\includegraphics{pic/top\string_k\foo.png}", folder, true),
            (r"\includegraphics{pic/top\bar_k.png}", folder, true),
            (r"\includegraphics{pic/top\\_k.png}", folder, true),
            (r"\newcommand{\fig}[1]{\includegraphics{pic/top\_#1.png}}", folder, true),
            // File moved only: matching prefix before macro is listed, non-matching prefix is not.
            (r"\includegraphics{pic/top\_k\foo.png}", file, true),
            (r"\includegraphics{pic/top\bar_k.png}", file, true),
            (r"\newcommand{\fig}[1]{\includegraphics{pic/top_#1.png}}", file, true),
            (r"\includegraphics{pic/other\bar.png}", file, false),
            // Unknown commands using `\_` or `\string_` are listed, never rewritten.
            (r"\plotone{pic/top\_k.png}", folder, true),
            (r"\plotone{pic/top\string_k.png}", folder, true),
            (r"\plotone{pic/top\_k.png}", file, true),
            // Unrelated prose or commands ending before a macro must not cause false positives.
            (r"Some prose foo\bar and pic\baz end.", folder, false),
            (r"\textbf{pic\bar} \emph{top\baz} \unknown{top\bar}", folder, false),
            (r"\textbf{pic\bar} \emph{top\baz} \unknown{top\bar}", file, false),
            (r"Prose pic/top\footnote{note} outside argument.", folder, false),
            (r"\includegraphics{other/top\bar.png}", folder, false),
            (r"\includegraphics{other/top\bar.png}", file, false),
        ] {
            let main = paper("graphicx", body);
            let files: [(&str, &[u8]); 2] = [("main.tex", main.as_bytes()), ("pic/top_k.png", b"x")];
            let (updates, places) = planned(&files, &[step]);
            assert!(updates.is_empty(), "must never rewrite {body} ({step:?}): {updates:?}");
            assert_eq!(places, if listed { vec!["main.tex:4"] } else { vec![] }, "{body} {step:?}");
        }
        // Moved main file leaves a macro-continued path behind; moving the whole project folder does not.
        let main = paper("graphicx", r"\includegraphics{pic/top\foo.png}");
        let files: [(&str, &[u8]); 2] = [("main.tex", main.as_bytes()), ("pic/top_k.png", b"x")];
        let (updates, places) = planned(&files, &[("main.tex", "paper/main.tex")]);
        assert!(updates.is_empty(), "{updates:?}");
        assert_eq!(places, vec!["paper/main.tex:4"]);
        let files: [(&str, &[u8]); 2] = [("p/main.tex", main.as_bytes()), ("p/pic/top_k.png", b"x")];
        assert_eq!(planned(&files, &[("p", "q")]), (vec![], vec![]));
    }
}
