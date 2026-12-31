//! GTK4 Workspace file tree: rendering, single/multi-select, keyboard
//! navigation, right-click context menu, drag-and-drop (external copy-in with
//! conflict prompt, in-tree move, tree-to-editor LaTeX insertion), and
//! local/remote file actions.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use gtk4::gdk;
use gtk4::gio;
use gtk4::glib;
use gtk4::prelude::*;

#[cfg(unix)]
use linux_platform::LinuxWorkspaceOpener as PlatformWorkspaceOpener;
#[cfg(windows)]
use windows_platform::WindowsWorkspaceOpener as PlatformWorkspaceOpener;

use app_ports::WorkspaceOpening;

/// This computer's Trash, for what only an SSH project's mirror holds.
fn trash_locally(urls: &[PathBuf]) -> Result<(), String> {
    PlatformWorkspaceOpener.trash_items(urls).map_err(|e| e.to_string())
}
use crate::app_ui::{with_app_state_mut, with_state_mut, AppState, UiHandles, UI};
use crate::model::{standardize, ConsoleSection, WorkspaceModel};
use crate::workspace_ops::{
    self, ConflictChoice, FileReferenceUpdate, MenuTarget, TransferOp, WorkspaceMenuAction,
};

thread_local! {
    /// Projects with a sidebar file operation running on a worker (`run_file_op`).
    static FILE_OP_ROOTS: RefCell<HashSet<Option<PathBuf>>> = RefCell::default();
}

fn join_rel(root: &Path, rel: &str) -> PathBuf {
    remote_core::join_relative(root, rel)
}

#[cfg(test)]
fn resolve_windows_open_in_terminal_shell(
    running: Option<crate::compat::WindowsShell>,
) -> crate::compat::WindowsShell {
    running.unwrap_or(crate::compat::WindowsShell::Cmd)
}

pub(crate) fn dismiss_workspace_popover() {
    let prev = UI.with(|ui| ui.workspace_popover.borrow_mut().take());
    if let Some(pop) = prev {
        pop.popdown();
        if pop.parent().is_some() {
            pop.unparent();
        }
    }
}

fn drag_action_for_target(target: &gtk4::DropTarget) -> gdk::DragAction {
    if target.current_drop().and_then(|d| d.drag()).is_some() {
        gdk::DragAction::MOVE
    } else {
        gdk::DragAction::COPY
    }
}

// ─── Tree rendering ─────────────────────────────────────────────────────────

#[derive(Default)]
pub(crate) struct WorkspaceTreeCache {
    list: glib::WeakRef<gtk4::ListBox>,
    tree_key: Option<(
        Option<PathBuf>,
        Vec<PathBuf>,
        Vec<PathBuf>,
        bool,
        Option<String>,
        Option<String>,
        String,
    )>,
    tree: Vec<project_feature::ProjectFileNode>,
    all_paths: HashSet<String>,
    collapsed: HashSet<String>,
    rows: HashMap<String, (gtk4::ListBoxRow, gtk4::Box)>,
    active_path: Option<String>,
    selected_paths: HashSet<String>,
    focused_path: Option<String>,
}

impl WorkspaceTreeCache {
    pub(crate) fn clear(&mut self) {
        self.list.set(None);
        self.tree_key = None;
        self.tree.clear();
        self.all_paths.clear();
        self.collapsed.clear();
        self.rows.clear();
        self.active_path = None;
        self.selected_paths.clear();
        self.focused_path = None;
    }

    /// Whether the rendered tree had the same root, scan limit, build
    /// targets and language: only then can its rows be kept.
    fn matches_frame(
        &self,
        root: &Option<PathBuf>,
        scan_limited: bool,
        pinned_rel: &Option<String>,
        auto_rel: &Option<String>,
        lang: &str,
    ) -> bool {
        let Some((k_root, _, _, k_limited, k_pinned, k_auto, k_lang)) = self.tree_key.as_ref() else {
            return false;
        };
        k_root == root && k_limited == &scan_limited && k_pinned == pinned_rel && k_auto == auto_rel && k_lang == lang
    }

    fn matches_files(&self, files: &[PathBuf], dirs: &[PathBuf]) -> bool {
        self.tree_key
            .as_ref()
            .is_some_and(|(_, k_files, k_dirs, ..)| k_files.as_slice() == files && k_dirs.as_slice() == dirs)
    }
}

fn rel_for_target(target: Option<&Path>, root: Option<&Path>) -> Option<String> {
    workspace_ops::relative_posix_path(target?, root?)
}

fn fast_relative_posix(url: &Path, root: &Path) -> Option<String> {
    if let Ok(rel) = url.strip_prefix(root) {
        // No row for a name that is not valid Unicode: every action rejoins
        // the row's string, and a lossy one names a different file.
        let s = rel.to_str()?.replace('\\', "/");
        if !s.is_empty() {
            return Some(s);
        }
    }
    workspace_ops::relative_posix_path(url, root)
}

fn sync_selection_and_focus_classes(
    cache: &mut WorkspaceTreeCache,
    selection: &workspace_ops::WorkspaceSelection,
) -> Option<gtk4::ListBoxRow> {
    let next_selected: HashSet<String> = selection.selected_paths().into_iter().collect();
    if cache.selected_paths != next_selected {
        for old in cache.selected_paths.difference(&next_selected) {
            if let Some((_, row)) = cache.rows.get(old) {
                row.remove_css_class("pitex-ws-selected");
            }
        }
        for new in next_selected.difference(&cache.selected_paths) {
            if let Some((_, row)) = cache.rows.get(new) {
                row.add_css_class("pitex-ws-selected");
            }
        }
        cache.selected_paths = next_selected;
    }

    let next_focused = selection.focus().map(str::to_string);
    if cache.focused_path != next_focused {
        if let Some(old) = &cache.focused_path {
            if let Some((_, row)) = cache.rows.get(old) {
                row.remove_css_class("pitex-ws-focused");
            }
        }
        if let Some(new) = &next_focused {
            if let Some((_, row)) = cache.rows.get(new) {
                row.add_css_class("pitex-ws-focused");
            }
        }
        cache.focused_path = next_focused;
    }
    cache
        .focused_path
        .as_deref()
        .and_then(|p| cache.rows.get(p).map(|(lbr, _)| lbr.clone()))
}

fn sync_workspace_row_classes(
    cache: &mut WorkspaceTreeCache,
    active_rel: Option<String>,
    selection: &workspace_ops::WorkspaceSelection,
) {
    if cache.active_path != active_rel {
        if let Some(old) = &cache.active_path {
            if let Some((_, row)) = cache.rows.get(old) {
                row.remove_css_class("pitex-tab-active");
            }
        }
        if let Some(new) = &active_rel {
            if let Some((_, row)) = cache.rows.get(new) {
                row.add_css_class("pitex-tab-active");
            }
        }
        cache.active_path = active_rel;
    }
    let _ = sync_selection_and_focus_classes(cache, selection);
}

fn flatten_visible_nodes<'a>(
    nodes: &'a [project_feature::ProjectFileNode],
    depth: u32,
    collapsed: &HashSet<String>,
    out: &mut Vec<(&'a project_feature::ProjectFileNode, u32)>,
) {
    for node in nodes {
        out.push((node, depth));
        if node.is_directory {
            if !collapsed.contains(&node.path) {
                if let Some(children) = node.children.as_deref() {
                    flatten_visible_nodes(children, depth + 1, collapsed, out);
                }
            }
        } else if let Some(children) = node.children.as_deref() {
            flatten_visible_nodes(children, depth + 1, collapsed, out);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn build_workspace_row(
    node: &project_feature::ProjectFileNode,
    depth: u32,
    root: &Option<PathBuf>,
    collapsed: bool,
    pinned_rel: Option<&str>,
    auto_rel: Option<&str>,
    active_rel: Option<&str>,
    selection: &workspace_ops::WorkspaceSelection,
) -> (gtk4::ListBoxRow, gtk4::Box) {
    let indent = 8 + (depth as i32) * 20;
    let row = gtk4::Box::new(gtk4::Orientation::Horizontal, 7);
    row.set_widget_name(&format!("ws-row:{}", node.path));
    row.set_margin_start(indent);
    row.set_margin_end(8);
    row.set_margin_top(3);
    row.set_margin_bottom(3);
    row.add_css_class("pitex-ws-row");

    if selection.is_selected(&node.path) {
        row.add_css_class("pitex-ws-selected");
    }
    if selection.is_focused(&node.path) {
        row.add_css_class("pitex-ws-focused");
    }

    let url = root
        .as_ref()
        .map(|r| join_rel(r, &node.path))
        .unwrap_or_else(|| PathBuf::from(&node.path));

    if node.is_directory {
        let disclosure = gtk4::Image::from_icon_name(if collapsed {
            "pan-end-symbolic"
        } else {
            "pan-down-symbolic"
        });
        let icon = gtk4::Image::from_icon_name("folder-symbolic");
        let name = gtk4::Label::new(Some(&node.name));
        name.set_xalign(0.0);
        name.set_hexpand(true);
        name.set_ellipsize(gtk4::pango::EllipsizeMode::Middle);
        row.append(&disclosure);
        row.append(&icon);
        row.append(&name);

        let lbr = gtk4::ListBoxRow::new();
        lbr.set_child(Some(&row));
        attach_row_interactions(&lbr, &node.path, true, &url);
        return (lbr, row);
    }

    let is_source = WorkspaceModel::is_source_file(&url);
    let icon = gtk4::Image::from_icon_name(if !is_source {
        "image-x-generic-symbolic"
    } else if url.extension().is_some_and(|e| e.eq_ignore_ascii_case("bib")) {
        "accessories-dictionary-symbolic"
    } else {
        "x-office-document-symbolic"
    });
    let spacer = gtk4::Label::new(None);
    spacer.set_width_chars(1);
    let name = gtk4::Label::new(Some(&node.name));
    name.set_xalign(0.0);
    name.set_hexpand(true);
    name.set_ellipsize(gtk4::pango::EllipsizeMode::Middle);
    row.append(&spacer);
    row.append(&icon);
    row.append(&name);

    if is_source && pinned_rel == Some(node.path.as_str()) {
        row.append(&gtk4::Image::from_icon_name("emblem-important-symbolic"));
    } else if is_source && auto_rel == Some(node.path.as_str()) {
        row.append(&gtk4::Image::from_icon_name(
            "applications-engineering-symbolic",
        ));
    }
    if active_rel == Some(node.path.as_str()) {
        row.add_css_class("pitex-tab-active");
    }

    let lbr = gtk4::ListBoxRow::new();
    lbr.set_child(Some(&row));
    attach_row_interactions(&lbr, &node.path, false, &url);
    (lbr, row)
}

pub(crate) fn render_workspace_tree(
    list: &gtk4::ListBox,
    state: &mut AppState,
    lang: &str,
) {
    dismiss_workspace_popover();

    let root = state.model.project_url.clone();
    let active_rel = rel_for_target(state.model.active_document_url.as_deref(), root.as_deref());
    let pinned_rel = rel_for_target(state.model.pinned_build_target.as_deref(), root.as_deref());
    let auto_rel = rel_for_target(state.model.automatic_build_target.as_deref(), root.as_deref());

    let mut cache_ref = state.workspace_tree_cache.borrow_mut();
    let cache = &mut *cache_ref;
    let same_list = cache.list.upgrade().as_ref() == Some(list);
    let keeps_rows = same_list
        && cache.matches_frame(&root, state.model.project_scan_limited, &pinned_rel, &auto_rel, lang);
    let same_files = keeps_rows && cache.matches_files(&state.model.project_files, &state.model.project_dirs);
    if same_files && cache.collapsed == state.model.collapsed_project_dirs {
        // Fast path: file switch, selection, or focus move — update CSS
        // classes on the changed rows in place without rebuilding the tree.
        state.workspace_selection.prune(&cache.all_paths);
        sync_workspace_row_classes(cache, active_rel, &state.workspace_selection);
        return;
    }

    let tree_key = (
        root.clone(),
        state.model.project_files.clone(),
        state.model.project_dirs.clone(),
        state.model.project_scan_limited,
        pinned_rel.clone(),
        auto_rel.clone(),
        lang.to_string(),
    );
    if !same_files {
        let mut seen_files = HashSet::new();
        let rel_files: Vec<String> = state
            .model
            .project_files
            .iter()
            .filter_map(|url| root.as_deref().and_then(|r| fast_relative_posix(url, r)))
            .filter(|rel| seen_files.insert(rel.clone()))
            .collect();
        let mut seen_dirs = HashSet::new();
        let rel_dirs: Vec<String> = state
            .model
            .project_dirs
            .iter()
            .filter_map(|url| root.as_deref().and_then(|r| fast_relative_posix(url, r)))
            .filter(|rel| seen_dirs.insert(rel.clone()))
            .collect();
        let tree = project_feature::build_project_file_tree_with_dirs(&rel_files, &rel_dirs);
        if keeps_rows {
            // A path that turned from a file into a folder (or back) needs a new row.
            let mut old_kinds = HashMap::new();
            collect_kinds(&cache.tree, &mut old_kinds);
            let mut new_kinds = HashMap::new();
            collect_kinds(&tree, &mut new_kinds);
            cache.rows.retain(|path, (lbr, _)| {
                let keep = new_kinds.get(path) == old_kinds.get(path);
                if !keep {
                    list.remove(lbr);
                }
                keep
            });
        } else {
            while let Some(row) = list.row_at_index(0) {
                list.remove(&row);
            }
            cache.rows.clear();
            cache.collapsed.clear();
            if state.model.project_scan_limited {
                let note = gtk4::Label::new(Some(&crate::l10n::tr(lang, "sidebar.scan_limited")));
                note.add_css_class("dim-label");
                note.set_wrap(true);
                note.set_xalign(0.0);
                note.set_margin_start(8);
                note.set_margin_end(8);
                note.set_margin_top(6);
                note.set_margin_bottom(6);
                list.append(&note);
            }
        }
        let mut existing = HashSet::new();
        collect_all_paths(&tree, &mut existing);
        cache.tree = tree;
        cache.all_paths = existing;
        cache.tree_key = Some(tree_key);
        cache.list.set(Some(list));
    }
    state.workspace_selection.prune(&cache.all_paths);

    // Keep the rows of paths still visible, remove the others, flip
    // disclosure arrows, and insert only the rows that are new.
    let mut flat = Vec::new();
    flatten_visible_nodes(&cache.tree, 0, &state.model.collapsed_project_dirs, &mut flat);
    let new_visible_set: HashSet<&str> = flat.iter().map(|(n, _)| n.path.as_str()).collect();
    cache.rows.retain(|path, (lbr, _)| {
        let keep = new_visible_set.contains(path.as_str());
        if !keep {
            list.remove(lbr);
        }
        keep
    });
    let mut visible_order = Vec::with_capacity(flat.len());
    let mut dir_set = HashSet::new();
    let offset = i32::from(state.model.project_scan_limited);
    for (idx, (node, depth)) in flat.iter().enumerate() {
        visible_order.push(node.path.clone());
        if node.is_directory {
            dir_set.insert(node.path.clone());
        }
        let is_collapsed = node.is_directory && state.model.collapsed_project_dirs.contains(&node.path);
        if let Some((_, row)) = cache.rows.get(&node.path) {
            if node.is_directory && is_collapsed != cache.collapsed.contains(&node.path) {
                if let Some(disclosure) = row.first_child().and_downcast::<gtk4::Image>() {
                    disclosure.set_icon_name(Some(if is_collapsed { "pan-end-symbolic" } else { "pan-down-symbolic" }));
                }
            }
        } else {
            let (lbr, row) = build_workspace_row(
                node,
                *depth,
                &root,
                is_collapsed,
                pinned_rel.as_deref(),
                auto_rel.as_deref(),
                active_rel.as_deref(),
                &state.workspace_selection,
            );
            list.insert(&lbr, offset + idx as i32);
            cache.rows.insert(node.path.clone(), (lbr, row));
        }
    }
    cache.collapsed = state.model.collapsed_project_dirs.clone();
    sync_workspace_row_classes(cache, active_rel, &state.workspace_selection);
    state.workspace_visible_order = visible_order;
    state.workspace_dir_set = dir_set;
}

fn collect_kinds(nodes: &[project_feature::ProjectFileNode], out: &mut HashMap<String, bool>) {
    for node in nodes {
        out.insert(node.path.clone(), node.is_directory);
        if let Some(children) = &node.children {
            collect_kinds(children, out);
        }
    }
}

fn collect_all_paths(nodes: &[project_feature::ProjectFileNode], out: &mut HashSet<String>) {
    for node in nodes {
        out.insert(node.path.clone());
        if let Some(children) = &node.children {
            collect_all_paths(children, out);
        }
    }
}

fn attach_row_interactions(
    row: &gtk4::ListBoxRow,
    rel_path: &str,
    is_directory: bool,
    full_url: &Path,
) {
    let left_click = gtk4::GestureClick::new();
    left_click.set_button(1);
    {
        let rel = rel_path.to_string();
        let url = full_url.to_path_buf();
        left_click.connect_released(move |gesture, _, _, _| {
            let mods = gesture.current_event_state();
            let ctrl = mods.contains(gdk::ModifierType::CONTROL_MASK);
            let shift = mods.contains(gdk::ModifierType::SHIFT_MASK);
            let rel = rel.clone();
            let url = url.clone();
            gesture.set_state(gtk4::EventSequenceState::Claimed);
            glib::idle_add_local_once(move || {
                UI.with(|ui| {
                    if let Some(list) = ui.workspace_list.borrow().as_ref() {
                        list.grab_focus();
                    }
                });
                with_app_state_mut(move |s| {
                    if ctrl {
                        s.workspace_selection.toggle(&rel);
                        s.refresh_workspace_selection_styles();
                        return;
                    }
                    if shift {
                        let order = s.workspace_visible_order.clone();
                        s.workspace_selection.select_range(&order, &rel);
                        s.refresh_workspace_selection_styles();
                        return;
                    }
                    s.workspace_selection.select_single(&rel);
                    if is_directory {
                        s.model.toggle_project_dir(&rel);
                        s.refresh_sidebar();
                    } else if WorkspaceModel::is_source_file(&url) {
                        s.activate_document(url);
                        s.refresh_workspace_selection_styles();
                    } else {
                        s.open_external(&url);
                        s.refresh_workspace_selection_styles();
                    }
                });
            });
        });
    }
    row.add_controller(left_click);

    let right_click = gtk4::GestureClick::new();
    right_click.set_button(3);
    {
        let rel = rel_path.to_string();
        let weak_row = row.downgrade();
        right_click.connect_pressed(move |gesture, _, x, y| {
            gesture.set_state(gtk4::EventSequenceState::Claimed);
            let Some(anchor_widget) = weak_row.upgrade() else { return };
            let rel = rel.clone();
            with_app_state_mut(move |s| {
                if !s.workspace_selection.is_selected(&rel) {
                    s.workspace_selection.select_single(&rel);
                    s.refresh_workspace_selection_styles();
                }
                let targets = s.workspace_selection.effective_targets(Some(&rel));
                s.workspace_open_context_menu(&anchor_widget, Some((x as i32, y as i32)), &targets);
            });
        });
    }
    row.add_controller(right_click);

    let drag = gtk4::DragSource::new();
    drag.set_actions(gdk::DragAction::COPY | gdk::DragAction::MOVE);
    {
        let rel = rel_path.to_string();
        drag.connect_prepare(move |_, _, _| {
            let paths: Vec<PathBuf> = crate::app_ui::STATE.with(|slot| {
                let Some(state) = slot.borrow().as_ref().cloned() else {
                    return Vec::new();
                };
                let Ok(s) = state.try_borrow() else {
                    return Vec::new();
                };
                let Some(root) = s.model.project_url.as_ref() else {
                    return Vec::new();
                };
                s.workspace_selection
                    .effective_targets(Some(&rel))
                    .into_iter()
                    .map(|p| join_rel(root, &p))
                    .collect()
            });
            if paths.is_empty() {
                return None;
            }
            let files: Vec<gio::File> = paths.iter().map(gio::File::for_path).collect();
            #[cfg(feature = "modern-gtk")]
            {
                let list = gdk::FileList::from_array(&files);
                Some(gdk::ContentProvider::for_value(&list.to_value()))
            }
            #[cfg(not(feature = "modern-gtk"))]
            {
                let mut uris = String::new();
                for file in &files {
                    uris.push_str(file.uri().as_str());
                    uris.push_str("\r\n");
                }
                Some(gdk::ContentProvider::for_bytes(
                    "text/uri-list",
                    &glib::Bytes::from_owned(uris.into_bytes()),
                ))
            }
        });
    }
    row.add_controller(drag);

    let drop_target_dir = if is_directory {
        full_url.to_path_buf()
    } else {
        full_url
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| full_url.to_path_buf())
    };
    let drop = gtk4::DropTarget::new(
        gdk::FileList::static_type(),
        gdk::DragAction::COPY | gdk::DragAction::MOVE,
    );
    {
        let weak_row = row.downgrade();
        drop.connect_enter(move |target, _, _| {
            if let Some(w) = weak_row.upgrade() {
                w.add_css_class("pitex-ws-drop-target");
            }
            drag_action_for_target(target)
        });
    }
    drop.connect_motion(|target, _, _| drag_action_for_target(target));
    {
        let weak_row = row.downgrade();
        drop.connect_leave(move |_| {
            if let Some(w) = weak_row.upgrade() {
                w.remove_css_class("pitex-ws-drop-target");
            }
        });
    }
    {
        let weak_row = row.downgrade();
        let target_dir = drop_target_dir;
        drop.connect_drop(move |_, value, _, _| {
            if let Some(w) = weak_row.upgrade() {
                w.remove_css_class("pitex-ws-drop-target");
            }
            let Ok(files) = value.get::<gdk::FileList>() else {
                return false;
            };
            let paths: Vec<PathBuf> = files.files().iter().filter_map(|f| f.path()).collect();
            if paths.is_empty() {
                return false;
            }
            let dest = target_dir.clone();
            glib::idle_add_local_once(move || {
                with_app_state_mut(move |s| s.handle_workspace_drop(paths, dest));
            });
            true
        });
    }
    row.add_controller(drop);
}

// ─── Container controllers (keyboard, root drop, empty-space right-click) ───

pub(crate) fn install_workspace_controllers(
    list: &gtk4::ListBox,
    scroll: &gtk4::ScrolledWindow,
    state: &Rc<RefCell<AppState>>,
) {
    list.set_focusable(true);
    list.set_can_focus(true);

    let key_ctrl = gtk4::EventControllerKey::new();
    {
        let state = state.clone();
        key_ctrl.connect_key_pressed(move |_, key, _, mods| {
            let handled = state
                .try_borrow_mut()
                .map(|mut s| s.workspace_handle_key(key, mods))
                .unwrap_or(false);
            if handled {
                glib::Propagation::Stop
            } else {
                glib::Propagation::Proceed
            }
        });
    }
    list.add_controller(key_ctrl);

    let bg_click = gtk4::GestureClick::new();
    bg_click.set_button(3);
    {
        let state = state.clone();
        let weak_scroll = scroll.downgrade();
        bg_click.connect_pressed(move |_, _, x, y| {
            let Some(widget) = weak_scroll.upgrade() else { return };
            with_state_mut(&state, move |s| {
                s.workspace_open_context_menu(&widget, Some((x as i32, y as i32)), &[]);
            });
        });
    }
    scroll.add_controller(bg_click);

    let root_drop = gtk4::DropTarget::new(
        gdk::FileList::static_type(),
        gdk::DragAction::COPY | gdk::DragAction::MOVE,
    );
    {
        let weak_scroll = scroll.downgrade();
        root_drop.connect_enter(move |target, _, _| {
            if let Some(w) = weak_scroll.upgrade() {
                w.add_css_class("pitex-ws-drop-target");
            }
            drag_action_for_target(target)
        });
    }
    root_drop.connect_motion(|target, _, _| drag_action_for_target(target));
    {
        let weak_scroll = scroll.downgrade();
        root_drop.connect_leave(move |_| {
            if let Some(w) = weak_scroll.upgrade() {
                w.remove_css_class("pitex-ws-drop-target");
            }
        });
    }
    {
        let weak_scroll = scroll.downgrade();
        root_drop.connect_drop(move |_, value, _, _| {
            if let Some(w) = weak_scroll.upgrade() {
                w.remove_css_class("pitex-ws-drop-target");
            }
            let Ok(files) = value.get::<gdk::FileList>() else {
                return false;
            };
            let paths: Vec<PathBuf> = files.files().iter().filter_map(|f| f.path()).collect();
            if paths.is_empty() {
                return false;
            }
            glib::idle_add_local_once(move || {
                with_app_state_mut(move |s| {
                    if let Some(root) = s.model.project_url.clone() {
                        s.handle_workspace_drop(paths, root);
                    }
                });
            });
            true
        });
    }
    scroll.add_controller(root_drop);
}

// ─── Editor file DropTarget ─────────────────────────────────────────────────

pub(crate) fn install_editor_drop_target(view: &sourceview5::View) {
    let drop = gtk4::DropTarget::new(
        gdk::FileList::static_type(),
        gdk::DragAction::COPY | gdk::DragAction::MOVE,
    );
    drop.set_propagation_phase(gtk4::PropagationPhase::Capture);
    drop.connect_enter(|_, _, _| gdk::DragAction::COPY);
    drop.connect_motion(|_, _, _| gdk::DragAction::COPY);
    drop.connect_drop(move |_, value, x, y| {
        let Ok(files) = value.get::<gdk::FileList>() else {
            return false;
        };
        let paths: Vec<PathBuf> = files.files().iter().filter_map(|f| f.path()).collect();
        if paths.is_empty() {
            return false;
        }
        crate::app_ui::STATE.with(|slot| {
            let Some(state) = slot.borrow().as_ref().cloned() else {
                return false;
            };
            state
                .try_borrow_mut()
                .map(|mut s| s.handle_editor_file_drop(&paths, Some((x, y))))
                .unwrap_or(false)
        })
    });
    view.add_controller(drop);
}

/// A temporary folder, removed however its use ends.
pub(crate) struct RemoveDirOnDrop(pub(crate) PathBuf);

impl Drop for RemoveDirOnDrop {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Ctrl+V with only an image on the clipboard (a screenshot) saves it into
/// the project and inserts its reference; text and copied files paste as usual.
pub(crate) fn install_editor_image_paste(view: &sourceview5::View) {
    view.connect_paste_clipboard(|view| {
        let clipboard = view.clipboard();
        let formats = clipboard.formats();
        if !formats.contains_type(gdk::Texture::static_type())
            || formats.contain_mime_type("text/plain")
            || formats.contains_type(glib::Type::STRING)
            || formats.contains_type(gdk::FileList::static_type())
            || !view.is_editable()
        {
            return;
        }
        view.stop_signal_emission_by_name("paste-clipboard");
        // The image goes into the document Ctrl+V was pressed in, or nowhere.
        crate::app_ui::with_app_state_mut(move |s| {
            let origin = s.callback_origin();
            clipboard.read_texture_async(gio::Cancellable::NONE, move |result| {
                if let Ok(Some(texture)) = result {
                    let png = texture.save_to_png_bytes();
                    crate::app_ui::with_origin_state_mut(origin, move |s| {
                        s.paste_image_into_editor(&png);
                    });
                }
            });
        });
    });
}

// ─── AppState workspace methods ─────────────────────────────────────────────

impl AppState {
    pub fn refresh_workspace_selection_styles(&self) {
        UI.with(|ui| {
            let Some(list) = ui.workspace_list.borrow().clone() else {
                return;
            };
            let focused_row = {
                let mut cache = self.workspace_tree_cache.borrow_mut();
                if cache.list.upgrade().as_ref() == Some(&list) {
                    sync_selection_and_focus_classes(&mut cache, &self.workspace_selection)
                } else {
                    drop(cache);
                    let mut found: Option<gtk4::ListBoxRow> = None;
                    let mut child = list.first_child();
                    while let Some(row_widget) = child {
                        if let Some(lbr) = row_widget.downcast_ref::<gtk4::ListBoxRow>() {
                            if let Some(box_child) = lbr.child() {
                                let name = box_child.widget_name();
                                if let Some(rel) = name.strip_prefix("ws-row:") {
                                    if self.workspace_selection.is_selected(rel) {
                                        box_child.add_css_class("pitex-ws-selected");
                                    } else {
                                        box_child.remove_css_class("pitex-ws-selected");
                                    }
                                    if self.workspace_selection.is_focused(rel) {
                                        box_child.add_css_class("pitex-ws-focused");
                                        found = Some(lbr.clone());
                                    } else {
                                        box_child.remove_css_class("pitex-ws-focused");
                                    }
                                }
                            }
                        }
                        child = row_widget.next_sibling();
                    }
                    found
                }
            };
            if let Some(row) = focused_row {
                if let Some(vadj) = list.adjustment() {
                    let (_, y) = row.translate_coordinates(&list, 0.0, 0.0).unwrap_or((0.0, 0.0));
                    let h = row.height() as f64;
                    let cur = vadj.value();
                    let page = vadj.page_size();
                    if y < cur {
                        vadj.set_value(y);
                    } else if y + h > cur + page && page > 0.0 {
                        vadj.set_value((y + h - page).max(0.0));
                    }
                }
            }
        });
    }

    pub fn workspace_handle_key(&mut self, key: gdk::Key, state: gdk::ModifierType) -> bool {
        let mods = state
            & (gdk::ModifierType::SHIFT_MASK
                | gdk::ModifierType::CONTROL_MASK
                | gdk::ModifierType::ALT_MASK
                | gdk::ModifierType::SUPER_MASK
                | gdk::ModifierType::META_MASK);
        let ctrl = mods.contains(gdk::ModifierType::CONTROL_MASK);
        let shift = mods.contains(gdk::ModifierType::SHIFT_MASK);
        let alt = mods.contains(gdk::ModifierType::ALT_MASK);
        let plain = mods.is_empty();

        match key {
            gdk::Key::Up if plain || mods == gdk::ModifierType::SHIFT_MASK => {
                let order = self.workspace_visible_order.clone();
                self.workspace_selection.move_focus(&order, -1, shift);
                self.refresh_workspace_selection_styles();
                true
            }
            gdk::Key::Down if plain || mods == gdk::ModifierType::SHIFT_MASK => {
                let order = self.workspace_visible_order.clone();
                self.workspace_selection.move_focus(&order, 1, shift);
                self.refresh_workspace_selection_styles();
                true
            }
            gdk::Key::Home if plain || mods == gdk::ModifierType::SHIFT_MASK => {
                if let Some(first) = self.workspace_visible_order.first().cloned() {
                    if shift {
                        let order = self.workspace_visible_order.clone();
                        self.workspace_selection.select_range(&order, &first);
                    } else {
                        self.workspace_selection.select_single(&first);
                    }
                    self.refresh_workspace_selection_styles();
                }
                true
            }
            gdk::Key::End if plain || mods == gdk::ModifierType::SHIFT_MASK => {
                if let Some(last) = self.workspace_visible_order.last().cloned() {
                    if shift {
                        let order = self.workspace_visible_order.clone();
                        self.workspace_selection.select_range(&order, &last);
                    } else {
                        self.workspace_selection.select_single(&last);
                    }
                    self.refresh_workspace_selection_styles();
                }
                true
            }
            gdk::Key::Right if plain => {
                let Some(focused) = self.workspace_selection.focus().map(str::to_string) else {
                    return false;
                };
                if self.workspace_dir_set.contains(&focused) {
                    if self.model.collapsed_project_dirs.contains(&focused) {
                        self.model.toggle_project_dir(&focused);
                        self.refresh_sidebar();
                    } else {
                        let order = self.workspace_visible_order.clone();
                        self.workspace_selection.move_focus(&order, 1, false);
                        self.refresh_workspace_selection_styles();
                    }
                    return true;
                }
                false
            }
            gdk::Key::Left if plain => {
                let Some(focused) = self.workspace_selection.focus().map(str::to_string) else {
                    return false;
                };
                if self.workspace_dir_set.contains(&focused)
                    && !self.model.collapsed_project_dirs.contains(&focused)
                {
                    self.model.toggle_project_dir(&focused);
                    self.refresh_sidebar();
                    return true;
                }
                if let Some((parent, _)) = focused.rsplit_once('/') {
                    self.workspace_selection.select_single(parent);
                    self.refresh_workspace_selection_styles();
                    return true;
                }
                false
            }
            gdk::Key::Return | gdk::Key::KP_Enter if plain => {
                let Some(focused) = self.workspace_selection.focus().map(str::to_string) else {
                    return false;
                };
                if self.workspace_dir_set.contains(&focused) {
                    self.model.toggle_project_dir(&focused);
                    self.refresh_sidebar();
                    return true;
                }
                if let Some(root) = self.model.project_url.clone() {
                    let url = join_rel(&root, &focused);
                    if WorkspaceModel::is_source_file(&url) {
                        self.activate_document(url);
                    } else {
                        self.open_external(&url);
                    }
                    return true;
                }
                false
            }
            gdk::Key::F2 if plain => {
                let targets = self.workspace_selection.effective_targets(None);
                if targets.len() == 1 {
                    self.prompt_rename_entry(&targets[0]);
                    return true;
                }
                false
            }
            gdk::Key::Delete | gdk::Key::BackSpace if plain => {
                let targets = self.workspace_selection.effective_targets(None);
                if !targets.is_empty() {
                    self.confirm_and_trash_entries(targets);
                    return true;
                }
                false
            }
            gdk::Key::d | gdk::Key::D if ctrl && !shift && !alt => {
                let targets = self.workspace_selection.effective_targets(None);
                if !targets.is_empty() {
                    self.workspace_duplicate_entries(&targets);
                    return true;
                }
                false
            }
            gdk::Key::a | gdk::Key::A if ctrl && !shift && !alt => {
                let order = self.workspace_visible_order.clone();
                self.workspace_selection.select_all(&order);
                self.refresh_workspace_selection_styles();
                true
            }
            gdk::Key::c | gdk::Key::C if ctrl && shift => {
                let targets = self.workspace_selection.effective_targets(None);
                if !targets.is_empty() {
                    self.workspace_copy_paths(&targets, alt);
                    return true;
                }
                false
            }
            gdk::Key::Menu | gdk::Key::F10 if key == gdk::Key::Menu || shift => {
                let targets = self.workspace_selection.effective_targets(None);
                let anchor = UI.with(|ui| {
                    let list = ui.workspace_list.borrow().clone()?;
                    if let Some(focus) = self.workspace_selection.focus() {
                        let expected = format!("ws-row:{focus}");
                        let mut child = list.first_child();
                        while let Some(w) = child {
                            if let Some(lbr) = w.downcast_ref::<gtk4::ListBoxRow>() {
                                if let Some(inner) = lbr.child() {
                                    if inner.widget_name() == expected {
                                        return Some(inner);
                                    }
                                }
                            }
                            child = w.next_sibling();
                        }
                    }
                    Some(list.upcast::<gtk4::Widget>())
                });
                if let Some(anchor) = anchor {
                    self.workspace_open_context_menu(&anchor, None, &targets);
                    return true;
                }
                false
            }
            gdk::Key::Escape if plain => {
                self.workspace_selection.clear();
                self.refresh_workspace_selection_styles();
                true
            }
            _ => false,
        }
    }

    pub fn workspace_menu_target(&self, targets: &[String]) -> MenuTarget {
        if targets.is_empty() {
            return MenuTarget::EmptySpace;
        }
        if targets.len() > 1 {
            return MenuTarget::Multiple {
                rel_paths: targets.to_vec(),
            };
        }
        let rel = &targets[0];
        let is_dir = self.workspace_dir_set.contains(rel)
            || self
                .model
                .project_url
                .as_ref()
                .is_some_and(|r| join_rel(r, rel).is_dir());
        if is_dir {
            MenuTarget::SingleDir {
                rel_path: rel.clone(),
            }
        } else {
            let full = self
                .model
                .project_url
                .as_ref()
                .map(|r| standardize(join_rel(r, rel)));
            let is_tex = Path::new(rel)
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("tex"));
            let is_pinned_main = full.is_some() && self.model.pinned_build_target == full;
            MenuTarget::SingleFile {
                rel_path: rel.clone(),
                is_tex,
                is_pinned_main,
            }
        }
    }

    pub fn workspace_open_context_menu(
        &self,
        anchor: &impl IsA<gtk4::Widget>,
        point: Option<(i32, i32)>,
        targets: &[String],
    ) {
        if self.model.project_url.is_none() {
            return;
        }
        let menu_target = self.workspace_menu_target(targets);
        let is_remote = self.model.remote.is_some();
        let specs = workspace_ops::menu_items_for(&menu_target, is_remote, self.model.read_write);

        dismiss_workspace_popover();

        let popover = gtk4::Popover::new();
        popover.set_has_arrow(false);
        popover.set_autohide(true);
        popover.set_parent(anchor);
        if let Some((x, y)) = point {
            popover.set_pointing_to(Some(&gdk::Rectangle::new(x, y, 1, 1)));
        }

        let box_list = gtk4::Box::new(gtk4::Orientation::Vertical, 2);
        box_list.set_margin_top(4);
        box_list.set_margin_bottom(4);
        box_list.set_margin_start(4);
        box_list.set_margin_end(4);

        let targets_owned: Vec<String> = targets.to_vec();
        for spec in specs {
            if spec.separator_before {
                let sep = gtk4::Separator::new(gtk4::Orientation::Horizontal);
                sep.set_margin_top(3);
                sep.set_margin_bottom(3);
                box_list.append(&sep);
            }
            let button = gtk4::Button::with_label(spec.label);
            button.add_css_class("flat");
            if let Some(child) = button.child().and_then(|c| c.downcast::<gtk4::Label>().ok()) {
                child.set_xalign(0.0);
            }
            if spec.destructive {
                button.add_css_class("destructive-action");
            }
            button.set_sensitive(spec.enabled);
            if let Some(reason) = spec.unavailable_reason {
                crate::compat::initial_tooltip(&button, reason);
            }
            let action = spec.action;
            let targets_clone = targets_owned.clone();
            let weak_pop = popover.downgrade();
            button.connect_clicked(move |_| {
                if let Some(pop) = weak_pop.upgrade() {
                    pop.popdown();
                }
                let targets = targets_clone.clone();
                glib::idle_add_local_once(move || {
                    with_app_state_mut(move |s| s.dispatch_workspace_menu_action(action, &targets));
                });
            });
            box_list.append(&button);
        }
        if self.model.remote.as_ref().is_some_and(|remote| !remote.trashed_places.is_empty()) {
            let button = gtk4::Button::with_label("Original Places of Trashed Items…");
            button.add_css_class("flat");
            if let Some(child) = button.child().and_then(|c| c.downcast::<gtk4::Label>().ok()) {
                child.set_xalign(0.0);
            }
            let weak_pop = popover.downgrade();
            button.connect_clicked(move |_| {
                if let Some(pop) = weak_pop.upgrade() {
                    pop.popdown();
                }
                glib::idle_add_local_once(|| with_app_state_mut(|s| s.present_trashed_places()));
            });
            box_list.append(&button);
        }

        popover.set_child(Some(&box_list));
        popover.connect_closed(|pop| {
            UI.with(|ui| {
                let mut slot = ui.workspace_popover.borrow_mut();
                if slot.as_ref().is_some_and(|p| p == pop) {
                    slot.take();
                }
            });
            let pop = pop.clone();
            glib::idle_add_local_once(move || {
                if pop.parent().is_some() {
                    pop.unparent();
                }
            });
        });
        UI.with(|ui| {
            ui.workspace_popover.replace(Some(popover.clone()));
        });
        popover.popup();
    }

    pub fn dispatch_workspace_menu_action(
        &mut self,
        action: WorkspaceMenuAction,
        targets: &[String],
    ) {
        let target_dir_rel = self.creation_parent_rel(targets);
        match action {
            WorkspaceMenuAction::NewFile => self.prompt_new_entry(&target_dir_rel, false),
            WorkspaceMenuAction::NewFolder => self.prompt_new_entry(&target_dir_rel, true),
            WorkspaceMenuAction::Rename => {
                if let Some(first) = targets.first() {
                    self.prompt_rename_entry(first);
                }
            }
            WorkspaceMenuAction::Duplicate => self.workspace_duplicate_entries(targets),
            WorkspaceMenuAction::MoveToTrash => {
                self.confirm_and_trash_entries(targets.to_vec());
            }
            WorkspaceMenuAction::ShowInFileManager => self.workspace_reveal_entries(targets),
            WorkspaceMenuAction::OpenWithDefaultApp => {
                if let Some(first) = targets.first() {
                    self.workspace_open_with_default_app(first);
                }
            }
            WorkspaceMenuAction::CopyPath => {
                self.workspace_copy_paths(targets, false);
            }
            WorkspaceMenuAction::CopyRelativePath => {
                self.workspace_copy_paths(targets, true);
            }
            WorkspaceMenuAction::OpenInTerminal => self.workspace_open_in_terminal(&target_dir_rel),
            WorkspaceMenuAction::SetAsMainFile => {
                if let Some(first) = targets.first() {
                    self.workspace_set_main_file(Some(first));
                }
            }
            WorkspaceMenuAction::UnsetMainFile => self.workspace_set_main_file(None),
        }
    }

    /// Resolves the target directory relative to project root for New File,
    /// New Folder, and Open in Terminal: the clicked directory itself, or the
    /// parent folder of a clicked file, or `""` (project root).
    fn creation_parent_rel(&self, targets: &[String]) -> String {
        let Some(first) = targets.first() else {
            return String::new();
        };
        let is_dir = self.workspace_dir_set.contains(first)
            || self
                .model
                .project_url
                .as_ref()
                .is_some_and(|r| remote_core::join_relative(r, first).is_dir());
        if is_dir {
            first.clone()
        } else {
            first
                .rsplit_once('/')
                .map(|(parent, _)| parent.to_string())
                .unwrap_or_default()
        }
    }

    // ── Create file / folder ────────────────────────────────────────────────

    #[allow(deprecated)]
    pub fn prompt_new_entry(&mut self, parent_rel: &str, is_dir: bool) {
        if !self.model.read_write {
            self.toast("This project was opened read-only.");
            return;
        }
        let window = UI.with(|ui| ui.window.borrow().clone());
        let title = if is_dir { "New Folder" } else { "New File" };
        let dialog = gtk4::MessageDialog::new(
            window.as_ref().map(|w| w.upcast_ref::<gtk4::Window>()),
            gtk4::DialogFlags::MODAL,
            gtk4::MessageType::Question,
            gtk4::ButtonsType::None,
            title,
        );
        if !parent_rel.is_empty() {
            dialog.set_secondary_text(Some(&format!("Inside {parent_rel}/")));
        }
        let entry = gtk4::Entry::new();
        entry.set_placeholder_text(Some(if is_dir { "figures" } else { "chapter.tex" }));
        entry.set_activates_default(true);
        dialog
            .message_area()
            .downcast::<gtk4::Box>()
            .unwrap()
            .append(&entry);
        dialog.add_button("Cancel", gtk4::ResponseType::Cancel);
        dialog
            .add_button("Create", gtk4::ResponseType::Accept)
            .add_css_class("suggested-action");
        dialog.set_default_response(gtk4::ResponseType::Accept);
        let parent_rel = parent_rel.to_string();
        dialog.connect_response(move |d, response| {
            if response == gtk4::ResponseType::Accept {
                let name = entry.text().to_string();
                let parent_rel = parent_rel.clone();
                with_app_state_mut(move |st| {
                    let result = if is_dir {
                        st.workspace_create_folder(&parent_rel, &name)
                    } else {
                        st.workspace_create_file(&parent_rel, &name)
                    };
                    if let Err(msg) = result {
                        st.toast(&msg);
                    }
                });
            }
            d.close();
        });
        dialog.present();
    }

    /// Runs file work that can stall on a worker thread when `background`
    /// (SSH calls, which also queue behind a running pull; large copies),
    /// then `finish` back on the GTK thread unless the project changed.
    /// A batch hands `finish` what it completed along with its first error.
    /// An error comes back when inline and shows as a toast otherwise.
    /// One operation per project at a time: a later one could act on a
    /// folder a copy still writes into.
    ///
    /// `moves` is set when a folder may leave its name. GLib watches a file
    /// on Windows by holding its folder open, and Windows refuses to rename
    /// a folder that has an open one below it, so the project is watched
    /// again only once the operation ends, whatever came of it (R11W-07).
    pub(crate) fn run_file_op<T: Send + 'static>(
        &mut self,
        background: bool,
        moves: bool,
        work: impl FnOnce() -> Result<T, String> + Send + 'static,
        finish: impl FnOnce(&mut AppState, T) -> Result<(), String> + 'static,
    ) -> Result<(), String> {
        let root = self.model.project_url.clone();
        if self.file_op_running() {
            return Err("Wait for the current file operation to finish.".into());
        }
        if moves {
            self.watchers.clear();
            // A save under way would write the old name again, and the moved
            // tab would take the saved text for an outside change.
            self.model.wait_for_pending_writes();
        }
        if !background {
            let result = work().and_then(|value| finish(self, value));
            self.file_op_ended(moves);
            return result;
        }
        FILE_OP_ROOTS.with_borrow_mut(|roots| roots.insert(root.clone()));
        glib::spawn_future_local(async move {
            let result = gio::spawn_blocking(work)
                .await
                .unwrap_or_else(|_| Err("The file operation stopped unexpectedly.".into()));
            FILE_OP_ROOTS.with_borrow_mut(|roots| roots.remove(&root));
            with_app_state_mut(move |st| {
                if st.model.project_url != root {
                    return;
                }
                let result = result.and_then(|value| finish(st, value));
                st.file_op_ended(moves);
                if let Err(msg) = result {
                    st.toast(&msg);
                }
            });
        });
        Ok(())
    }

    fn file_op_ended(&mut self, moves: bool) {
        self.install_watchers();
        let Some(root) = self.model.project_url.as_ref().filter(|_| moves) else { return };
        // What changed meanwhile was not watched.
        let open = self.model.registered_sessions.iter().map(|s| join_rel(root, s.path().raw_value())).collect();
        self.apply_disk_changes(&open);
    }

    /// A file operation of the open project runs on a worker.
    pub(crate) fn file_op_running(&self) -> bool {
        FILE_OP_ROOTS.with_borrow(|roots| roots.contains(&self.model.project_url))
    }

    pub fn workspace_create_file(&mut self, parent_rel: &str, name: &str) -> Result<(), String> {
        let root = self
            .model
            .project_url
            .clone()
            .ok_or_else(|| "No project is open.".to_string())?;
        let valid = workspace_ops::validate_entry_name(name).map_err(|e| e.to_string())?;
        let rel = if parent_rel.is_empty() {
            valid.clone()
        } else {
            format!("{parent_rel}/{valid}")
        };
        workspace_ops::ensure_project_key(&rel).map_err(|e| e.to_string())?;
        let parent = if parent_rel.is_empty() {
            root.clone()
        } else {
            join_rel(&root, parent_rel)
        };
        let remote = self.model.remote.as_ref().map(|r| r.sync.clone());
        let (parent_rel, work_rel) = (parent_rel.to_string(), rel.clone());
        self.run_file_op(
            remote.is_some(),
            false,
            move || match remote {
                Some(sync) => sync
                    .create_file(&work_rel)
                    .map(|_| join_rel(&root, &work_rel))
                    .map_err(|e| e.to_string()),
                None => workspace_ops::create_new_file(&parent, &valid, &root).map_err(|e| e.to_string()),
            },
            move |st, created| {
                if !parent_rel.is_empty() {
                    st.model.collapsed_project_dirs.remove(&parent_rel);
                }
                st.model.rescan_project();
                st.workspace_selection.select_single(&rel);
                st.refresh_sidebar();
                if WorkspaceModel::is_source_file(&created) {
                    st.activate_document(created);
                }
                Ok(())
            },
        )
    }

    pub fn workspace_create_folder(&mut self, parent_rel: &str, name: &str) -> Result<(), String> {
        let root = self
            .model
            .project_url
            .clone()
            .ok_or_else(|| "No project is open.".to_string())?;
        let valid = workspace_ops::validate_entry_name(name).map_err(|e| e.to_string())?;
        let rel = if parent_rel.is_empty() {
            valid.clone()
        } else {
            format!("{parent_rel}/{valid}")
        };
        workspace_ops::ensure_project_key(&rel).map_err(|e| e.to_string())?;
        let parent = if parent_rel.is_empty() {
            root.clone()
        } else {
            join_rel(&root, parent_rel)
        };
        let remote = self.model.remote.as_ref().map(|r| r.sync.clone());
        let (parent_rel, work_rel) = (parent_rel.to_string(), rel.clone());
        self.run_file_op(
            remote.is_some(),
            false,
            move || match remote {
                Some(sync) => sync.create_directory(&work_rel).map_err(|e| e.to_string()),
                None => workspace_ops::create_new_folder(&parent, &valid, &root)
                    .map(|_| ())
                    .map_err(|e| e.to_string()),
            },
            move |st, ()| {
                if !parent_rel.is_empty() {
                    st.model.collapsed_project_dirs.remove(&parent_rel);
                }
                st.model.rescan_project();
                st.workspace_selection.select_single(&rel);
                st.refresh_sidebar();
                Ok(())
            },
        )
    }

    // ── Rename (with reference update offer) ────────────────────────────────

    #[allow(deprecated)]
    pub fn prompt_rename_entry(&mut self, rel_path: &str) {
        if !self.model.read_write {
            self.toast("This project was opened read-only.");
            return;
        }
        let current_name = rel_path.rsplit('/').next().unwrap_or(rel_path);
        let window = UI.with(|ui| ui.window.borrow().clone());
        let dialog = gtk4::MessageDialog::new(
            window.as_ref().map(|w| w.upcast_ref::<gtk4::Window>()),
            gtk4::DialogFlags::MODAL,
            gtk4::MessageType::Question,
            gtk4::ButtonsType::None,
            &format!("Rename \"{current_name}\""),
        );
        let entry = gtk4::Entry::new();
        entry.set_text(current_name);
        entry.set_activates_default(true);
        if let Some(dot) = current_name.rfind('.').filter(|&d| d > 0) {
            let char_end = current_name[..dot].chars().count() as i32;
            entry.select_region(0, char_end);
        } else {
            entry.select_region(0, -1);
        }
        dialog
            .message_area()
            .downcast::<gtk4::Box>()
            .unwrap()
            .append(&entry);
        dialog.add_button("Cancel", gtk4::ResponseType::Cancel);
        dialog
            .add_button("Rename", gtk4::ResponseType::Accept)
            .add_css_class("suggested-action");
        dialog.set_default_response(gtk4::ResponseType::Accept);
        let old_rel = rel_path.to_string();
        dialog.connect_response(move |d, response| {
            if response == gtk4::ResponseType::Accept {
                let next_name = entry.text().to_string();
                let old_rel = old_rel.clone();
                with_app_state_mut(move |st| {
                    match st.workspace_rename_entry(&old_rel, &next_name, true) {
                        Ok(_) => {}
                        Err(msg) => st.toast(&msg),
                    }
                });
            }
            d.close();
        });
        dialog.present();
    }

    pub fn workspace_rename_entry(
        &mut self,
        old_rel: &str,
        new_name: &str,
        offer_ref_update: bool,
    ) -> Result<(), String> {
        let root = self
            .model
            .project_url
            .clone()
            .ok_or_else(|| "No project is open.".to_string())?;
        let valid = workspace_ops::validate_entry_name(new_name).map_err(|e| e.to_string())?;
        let new_rel = match old_rel.rsplit_once('/') {
            Some((parent, _)) => format!("{parent}/{valid}"),
            None => valid.clone(),
        };
        if new_rel == old_rel {
            return Ok(());
        }
        workspace_ops::ensure_project_key(&new_rel).map_err(|e| e.to_string())?;
        let old_abs = join_rel(&root, old_rel);
        self.refuse_conflicted_move(std::slice::from_ref(&old_abs))?;
        let remote = self.model.remote.as_ref().map(|r| r.sync.clone());
        let (old_rel, work_old, work_new, work_old_abs) =
            (old_rel.to_string(), old_rel.to_string(), new_rel.clone(), old_abs.clone());
        self.run_file_op(
            remote.is_some(),
            true,
            move || match remote {
                Some(sync) => sync
                    .move_entry(&work_old, &work_new, None)
                    .map(|_| join_rel(&root, &work_new))
                    .map_err(|e| e.to_string()),
                None => workspace_ops::rename_entry(&work_old_abs, &valid, &root).map_err(|e| e.to_string()),
            },
            move |st, new_abs| {
                st.workspace_selection.remap_prefix(&old_rel, &new_rel);
                st.finish_after_moves(&[(old_abs, new_abs)], offer_ref_update);
                Ok(())
            },
        )
    }

    /// An open file with an unresolved external-change conflict is resolved
    /// before it moves, as on the Mac: a moved buffer would lose its conflict.
    fn refuse_conflicted_move(&self, sources: &[PathBuf]) -> Result<(), String> {
        let Some(root) = self.model.project_url.as_ref() else { return Ok(()) };
        let sources: Vec<PathBuf> = sources.iter().map(|p| standardize(p.clone())).collect();
        for session in &self.model.registered_sessions {
            let snapshot = session.snapshot();
            let path = standardize(root.join(snapshot.path.raw_value()));
            if snapshot.save_state == document_session_core::DocumentSaveState::Conflicted
                && sources.iter().any(|source| path.starts_with(source))
            {
                return Err(format!(
                    "The file {} has an unresolved external-change conflict. Resolve it before moving it.",
                    snapshot.path.raw_value()
                ));
            }
        }
        Ok(())
    }

    pub(crate) fn finish_after_moves(&mut self, moves: &[(PathBuf, PathBuf)], offer_ref_update: bool) {
        let active_moved = self.model.adopt_moved_paths(moves);
        self.move_kept_editors(moves);
        // A tab the model could not rebind (another tab holds the new name)
        // keeps its draft under the old name. After a case-only rename
        // Windows resolves both names to one file, so it says nothing.
        let kept: Vec<PathBuf> = self
            .model
            .open_documents
            .iter()
            .map(|url| standardize(url.clone()))
            .filter(|url| {
                moves.iter().any(|(old, new)| {
                    let old = standardize(old.clone());
                    old != standardize(new.clone()) && url.starts_with(old)
                })
            })
            .collect();
        if !kept.is_empty() {
            let names: Vec<String> = kept
                .iter()
                .filter_map(|url| url.file_name().map(|n| n.to_string_lossy().into_owned()))
                .collect();
            self.toast(&format!(
                "{} stayed open under the old name because another open tab holds the new one. Use Save As to keep its edits.",
                names.join(", ")
            ));
        }
        let split_kept = self
            .editor_split
            .as_ref()
            .is_some_and(|split| kept.contains(&standardize(split.other.clone())));
        if !split_kept {
            self.adopt_split_after_moves(moves);
        }
        self.model.rescan_project();
        if active_moved {
            self.mount_active_session_after_rebind();
        }
        self.restart_embedded_preview();
        self.refresh_after_document_change();
        // R10L-07: a moved document is a new session; the timer armed for
        // the old one saves nothing.
        self.rearm_autosaves();

        if offer_ref_update {
            self.offer_reference_updates(moves.to_vec());
        }
    }

    fn mount_active_session_after_rebind(&mut self) {
        let Some(url) = self.model.active_document_url.clone() else {
            return;
        };
        let Some(session) = self.model.session_for_url(&url) else {
            return;
        };
        self.attach_session(session);
    }

    /// Reads the closed TeX sources and plans the reference updates on a
    /// worker, then asks; the prompt re-checks each file before it writes.
    fn offer_reference_updates(&self, moves: Vec<(PathBuf, PathBuf)>) {
        let Some(root) = self.model.project_url.clone() else {
            return;
        };
        let build_root_dir = self
            .model
            .build_source_url()
            .and_then(|u| u.parent().map(Path::to_path_buf))
            .unwrap_or_else(|| root.clone());
        let read_texts = self.model.project_tex_texts();
        glib::spawn_future_local(async move {
            let Ok(plan) = gio::spawn_blocking(move || {
                workspace_ops::plan_reference_updates(&moves, &build_root_dir, &read_texts())
            })
            .await
            else {
                return;
            };
            if plan == workspace_ops::ReferenceUpdatePlan::default() {
                return;
            }
            with_app_state_mut(move |st| {
                if st.model.project_url.as_ref() != Some(&root) {
                    return;
                }
                let mut notices = Vec::new();
                if !plan.unwritable.is_empty() {
                    let names: Vec<String> = plan
                        .unwritable
                        .iter()
                        .map(|f| workspace_ops::relative_posix_path(f, &root).unwrap_or_else(|| f.display().to_string()))
                        .collect();
                    notices.push(format!(
                        "References in {} keep the old name: TeX cannot read the new one, which has %, #, a brace or a backslash, or a comma, a space or an = this command does not take.",
                        names.join(", ")
                    ));
                }
                if !plan.ambiguous.is_empty() {
                    let names: Vec<String> = plan
                        .ambiguous
                        .iter()
                        .map(|f| workspace_ops::relative_posix_path(f, &root).unwrap_or_else(|| f.display().to_string()))
                        .collect();
                    notices.push(format!(
                        "Check the figure references in {}. The papers that include them need different paths, so those references were left unchanged.",
                        names.join(", ")
                    ));
                }
                if !plan.outside_includes.is_empty() {
                    let names: Vec<String> = plan
                        .outside_includes
                        .iter()
                        .map(|f| workspace_ops::relative_posix_path(f, &root).unwrap_or_else(|| f.display().to_string()))
                        .collect();
                    notices.push(format!(
                        "Check \\include in {}. Its chapters are now outside the main file's folder, where TeX may refuse to write their .aux files. Use \\input or move the chapters too.",
                        names.join(", ")
                    ));
                }
                if !plan.lost_names.is_empty() {
                    let places: Vec<String> = plan
                        .lost_names
                        .iter()
                        .take(6)
                        .map(|(f, line)| {
                            let name = workspace_ops::relative_posix_path(f, &root).unwrap_or_else(|| f.display().to_string());
                            format!("{name} line {line}")
                        })
                        .collect();
                    let extra = if plan.lost_names.len() > 6 {
                        format!(" and {} more", plan.lost_names.len() - 6)
                    } else {
                        String::new()
                    };
                    notices.push(format!(
                        "Check the file names in {}{extra}. They no longer fit after the move. Pitex left them unchanged, because it does not know the command there or cannot edit the file.",
                        places.join(", ")
                    ));
                }
                if !notices.is_empty() {
                    st.toast(&notices.join(" "));
                }
                if !plan.updates.is_empty() {
                    st.prompt_reference_updates(plan.updates);
                }
            });
        });
    }

    #[allow(deprecated)]
    fn prompt_reference_updates(&self, updates: Vec<FileReferenceUpdate>) {
        let total_refs: usize = updates.iter().map(|u| u.replacements).sum();
        let file_count = updates.len();
        let names: Vec<String> = updates
            .iter()
            .take(6)
            .map(|u| {
                self.model
                    .project_url
                    .as_ref()
                    .and_then(|r| workspace_ops::relative_posix_path(&u.file, r))
                    .unwrap_or_else(|| u.file.display().to_string())
            })
            .collect();
        let extra = if file_count > 6 {
            format!("\n… and {} more", file_count - 6)
        } else {
            String::new()
        };
        let heading = format!(
            "Update {total_refs} LaTeX {} in {file_count} {}?",
            if total_refs == 1 { "reference" } else { "references" },
            if file_count == 1 { "file" } else { "files" }
        );
        let detail = format!("Files to update:\n{}{extra}", names.join("\n"));

        let window = UI.with(|ui| ui.window.borrow().clone());
        let dialog = gtk4::MessageDialog::new(
            window.as_ref().map(|w| w.upcast_ref::<gtk4::Window>()),
            gtk4::DialogFlags::MODAL,
            gtk4::MessageType::Question,
            gtk4::ButtonsType::None,
            &heading,
        );
        dialog.set_secondary_text(Some(&detail));
        dialog.add_button("Skip", gtk4::ResponseType::Cancel);
        dialog
            .add_button("Update References", gtk4::ResponseType::Accept)
            .add_css_class("suggested-action");
        dialog.set_default_response(gtk4::ResponseType::Accept);
        dialog.connect_response(move |d, response| {
            if response == gtk4::ResponseType::Accept {
                let updates = updates.clone();
                with_app_state_mut(move |st| st.apply_reference_updates(updates));
            }
            d.close();
        });
        dialog.present();
    }

    pub fn apply_reference_updates(&mut self, updates: Vec<FileReferenceUpdate>) {
        let mut applied_files = 0usize;
        let mut applied_refs = 0usize;
        let mut skipped = Vec::new();
        let active_norm = self
            .model
            .active_document_url
            .clone()
            .map(standardize);

        for update in updates {
            let is_active = active_norm.as_ref() == Some(&standardize(update.file.clone()));
            if is_active {
                if let Some(editor) = self.editor.clone() {
                    // The prompt waits for the user: text typed meanwhile wins.
                    if editor.text() != update.original_text {
                        skipped.push(update.file);
                        continue;
                    }
                    let buffer = editor.buffer().clone();
                    // The caret can sit between two changed references.
                    let caret = buffer.iter_at_mark(&buffer.get_insert());
                    let caret = build_core::writing_tools::caret_offset(
                        caret.line() as usize,
                        caret.line_offset() as usize,
                        &update.updated_text,
                    );
                    crate::app_ui::replace_changed_text(&buffer, &update.updated_text);
                    buffer.place_cursor(&buffer.iter_at_offset(caret as i32));
                    applied_files += 1;
                    applied_refs += update.replacements;
                    continue;
                }
            }
            if self
                .model
                .apply_file_text_update(&update.file, &update.original_text, update.updated_text)
            {
                applied_files += 1;
                applied_refs += update.replacements;
            } else {
                skipped.push(update.file);
            }
        }
        self.model.push_remote();
        self.model.refresh_build_target();
        self.model.refresh_structure();
        self.refresh_after_document_change();
        let mut notes = Vec::new();
        if applied_files > 0 {
            notes.push(format!(
                "Updated {applied_refs} {} in {applied_files} {}.",
                if applied_refs == 1 { "reference" } else { "references" },
                if applied_files == 1 { "file" } else { "files" }
            ));
        }
        if !skipped.is_empty() {
            let root = self.model.project_url.clone().unwrap_or_default();
            let names: Vec<String> = skipped
                .iter()
                .map(|f| workspace_ops::relative_posix_path(f, &root).unwrap_or_else(|| f.display().to_string()))
                .collect();
            notes.push(format!(
                "Skipped reference updates in files that changed meanwhile or could not be written: {}.",
                names.join(", ")
            ));
        }
        if !notes.is_empty() {
            self.toast(&notes.join(" "));
        }
    }

    // ── Duplicate ───────────────────────────────────────────────────────────

    pub fn workspace_duplicate_entries(&mut self, targets: &[String]) {
        if !self.model.read_write {
            self.toast("This project was opened read-only.");
            return;
        }
        let Some(root) = self.model.project_url.clone() else {
            return;
        };
        let top = workspace_ops::top_level_targets(targets);
        let sources: Vec<PathBuf> = top.iter().map(|rel| join_rel(&root, rel)).collect();
        // `run_file_op` would refuse too, but only after this copy has taken
        // the saves to wait for from the next one.
        if self.file_op_running()
            || self.remote_save_is_queued() && !self.model.dirty_open_documents_under(&sources).is_empty()
        {
            self.toast("Wait for the current file operation to finish.");
            return;
        }
        let remote = self.model.remote.as_ref().map(|r| r.sync.clone());
        let work_root = root.clone();
        // The copy must hold what the user saved just before.
        let wait_for_saves = self.model.wait_for_saves_under(&sources);
        let copy_file = self.model.copy_between_saves();
        let started = self.run_file_op(
            true,
            false,
            move || {
                let root = work_root;
                if let Err(problem) = wait_for_saves() {
                    // The end of an upload shows its own problem.
                    return if remote.is_some() { Ok(Vec::new()) } else { Err(problem) };
                }
                Ok(top
                    .into_iter()
                    .filter_map(|rel| {
                        let src = join_rel(&root, &rel);
                        let Some(sync) = &remote else {
                            return Some(
                                workspace_ops::duplicate_entry(&src, &root, &copy_file)
                                    .map(|(dest, partial)| (dest, partial.map(|e| e.to_string())))
                                    .map_err(|e| e.to_string()),
                            );
                        };
                        let parent = src.parent().unwrap_or(&root);
                        let name = src
                            .file_name()
                            .map(|n| n.to_string_lossy().into_owned())
                            .unwrap_or_default();
                        let dest = workspace_ops::next_available_copy_name(parent, &name, src.is_dir());
                        let dest_rel = workspace_ops::relative_posix_path(&dest, &root)?;
                        Some(sync.duplicate_entry(&rel, &dest_rel).map(|_| (dest, None)).map_err(|e| e.to_string()))
                    })
                    .collect::<Vec<_>>())
            },
            move |st, results| {
                let mut created_rels = Vec::new();
                for result in results {
                    match result {
                        Ok((dest, partial)) => {
                            created_rels.extend(workspace_ops::relative_posix_path(&dest, &root));
                            if let Some(msg) = partial {
                                st.toast(&msg);
                            }
                        }
                        Err(msg) => st.toast(&msg),
                    }
                }
                if !created_rels.is_empty() {
                    st.model.rescan_project();
                    st.workspace_selection.clear();
                    for r in &created_rels {
                        st.workspace_selection.toggle(r);
                    }
                    st.refresh_sidebar();
                }
                Ok(())
            },
        );
        if let Err(msg) = started {
            self.toast(&msg);
        }
    }

    // ── Move to Trash (never permanent delete) ──────────────────────────────

    #[allow(deprecated)]
    pub fn confirm_and_trash_entries(&mut self, targets: Vec<String>) {
        if !self.model.read_write {
            self.toast("This project was opened read-only.");
            return;
        }
        let Some(root) = self.model.project_url.clone() else {
            return;
        };
        let top = workspace_ops::top_level_targets(&targets);
        if top.is_empty() {
            return;
        }
        let abs_paths: Vec<PathBuf> = top.iter().map(|r| join_rel(&root, r)).collect();
        let seen: Vec<_> = abs_paths
            .iter()
            .map(|p| workspace_ops::entry_stamp(p))
            .collect();
        let dirty = self.model.dirty_open_documents_under(&abs_paths);

        let heading = if top.len() == 1 {
            format!("Move \"{}\" to Trash?", top[0])
        } else {
            format!("Move {} items to Trash?", top.len())
        };
        let mut detail = if self.model.remote.is_some() {
            "Items will be moved to Trash on the remote host (never permanently deleted)."
                .to_string()
        } else {
            "Items will be moved to the system Trash (never permanently deleted).".to_string()
        };
        if !dirty.is_empty() {
            let names: Vec<String> = dirty
                .iter()
                .filter_map(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
                .collect();
            detail.push_str(&format!(
                "\n\nUnsaved edits in {} will be discarded.",
                names.join(", ")
            ));
        }

        let window = UI.with(|ui| ui.window.borrow().clone());
        let dialog = gtk4::MessageDialog::new(
            window.as_ref().map(|w| w.upcast_ref::<gtk4::Window>()),
            gtk4::DialogFlags::MODAL,
            gtk4::MessageType::Warning,
            gtk4::ButtonsType::None,
            &heading,
        );
        dialog.set_secondary_text(Some(&detail));
        dialog.add_button("Cancel", gtk4::ResponseType::Cancel);
        dialog
            .add_button("Move to Trash", gtk4::ResponseType::Accept)
            .add_css_class("destructive-action");
        dialog.set_default_response(gtk4::ResponseType::Cancel);
        dialog.connect_response(move |d, response| {
            if response == gtk4::ResponseType::Accept {
                // Only the entries the dialog named, as they were when it opened.
                let mut kept = Vec::new();
                let mut changed = None;
                for ((rel, abs), seen) in top.iter().zip(&abs_paths).zip(&seen) {
                    if workspace_ops::entry_stamp(abs) == *seen {
                        kept.push(rel.clone());
                    } else {
                        changed.get_or_insert_with(|| {
                            workspace_ops::WorkspaceOpError::ChangedSinceShown(abs.clone())
                        });
                    }
                }
                with_app_state_mut(move |st| {
                    let trashed = st.workspace_trash_entries(&kept);
                    if let Some(msg) = changed.map(|e| e.to_string()).or(trashed.err()) {
                        st.toast(&msg);
                    }
                });
            }
            d.close();
        });
        dialog.present();
    }

    pub fn workspace_trash_entries(&mut self, targets: &[String]) -> Result<(), String> {
        let root = self
            .model
            .project_url
            .clone()
            .ok_or_else(|| "No project is open.".to_string())?;
        let top = workspace_ops::top_level_targets(targets);
        if top.is_empty() {
            return Ok(());
        }
        let mut abs_paths = Vec::new();
        for rel in &top {
            let abs = workspace_ops::ensure_within_root(&join_rel(&root, rel), &root)
                .map_err(|e| e.to_string())?;
            abs_paths.push(abs);
        }
        let agreed = self.model.open_revisions_under(&abs_paths);
        let remote = self.model.remote.as_ref().map(|r| r.sync.clone());
        self.run_file_op(
            true,
            true,
            move || {
                // One item at a time: a failed item must not hide the ones already trashed.
                let mut trashed = Vec::new();
                let mut error = None;
                for (rel, abs) in top.iter().zip(abs_paths) {
                    let result = match &remote {
                        Some(sync) => sync.trash_entry(rel, &trash_locally).map_err(|e| e.to_string()),
                        None => PlatformWorkspaceOpener
                            .trash_items(std::slice::from_ref(&abs))
                            .map_err(|e| e.to_string()),
                    };
                    match result {
                        Ok(()) => trashed.push(abs),
                        Err(message) => {
                            error.get_or_insert(message);
                        }
                    }
                }
                Ok((trashed, error))
            },
            move |st, (trashed, error)| {
                st.note_trashed_places();
                if !trashed.is_empty() {
                    st.close_removed_documents(&trashed, &agreed);
                    st.model.rescan_project();
                    st.restart_embedded_preview();
                    st.refresh_after_document_change();
                }
                error.map_or(Ok(()), Err)
            },
        )
    }

    /// The device's Trash cannot say where an entry came from. The toast says
    /// so; its button and the context menu list every place of this session.
    fn note_trashed_places(&mut self) {
        let Some(remote) = self.model.remote.as_mut() else { return };
        let places = remote.sync.take_trashed_places();
        let what = match places.as_slice() {
            [] => return,
            [place] => format!("where {} was", place.rsplit('/').next().unwrap_or(place)),
            places => format!("where {} items were", places.len()),
        };
        let message = format!("The Trash on {} did not record {what}.", remote.device_name());
        remote.trashed_places.extend(places);
        self.toast_with_button(&message, Some(("Show Places", "win.trashedplaces")));
    }

    #[allow(deprecated)]
    pub(crate) fn present_trashed_places(&self) {
        let Some(remote) = self.model.remote.as_ref().filter(|remote| !remote.trashed_places.is_empty()) else { return };
        let window = UI.with(|ui| ui.window.borrow().clone());
        let dialog = gtk4::MessageDialog::new(
            window.as_ref().map(|w| w.upcast_ref::<gtk4::Window>()),
            gtk4::DialogFlags::MODAL,
            gtk4::MessageType::Info,
            gtk4::ButtonsType::Close,
            "Original Places of Trashed Items",
        );
        dialog.set_secondary_text(Some(&format!(
            "The Trash on {} recorded temporary folders. To restore an item, move it from there back to its place yourself:",
            remote.device_name()
        )));
        let places = gtk4::Label::new(Some(&remote.trashed_places.join("\n")));
        places.set_selectable(true);
        places.set_wrap(true);
        places.set_wrap_mode(gtk4::pango::WrapMode::WordChar);
        places.set_xalign(0.0);
        let scroller = gtk4::ScrolledWindow::new();
        scroller.set_policy(gtk4::PolicyType::Never, gtk4::PolicyType::Automatic);
        scroller.set_propagate_natural_height(true);
        scroller.set_max_content_height(320);
        scroller.set_child(Some(&places));
        dialog.message_area().downcast::<gtk4::Box>().unwrap().append(&scroller);
        dialog.connect_response(|d, _| d.close());
        dialog.present();
    }

    // ── Reveal, Open with Default App, Copy Path, Open in Terminal, Main ────

    pub fn workspace_reveal_entries(&self, targets: &[String]) {
        if self.model.remote.is_some() {
            self.toast("Show in File Manager is unavailable for remote SSH projects.");
            return;
        }
        let Some(root) = self.model.project_url.as_ref() else {
            return;
        };
        let urls: Vec<PathBuf> = if targets.is_empty() {
            vec![root.clone()]
        } else {
            workspace_ops::top_level_targets(targets)
                .into_iter()
                .map(|r| join_rel(root, &r))
                .collect()
        };
        if let Err(err) = PlatformWorkspaceOpener.reveal_in_file_manager(&urls) {
            self.toast(&err.to_string());
        }
    }

    pub fn workspace_open_with_default_app(&self, rel_path: &str) {
        if self.model.remote.is_some() {
            self.toast("Open with Default App is unavailable for remote SSH projects.");
            return;
        }
        let Some(root) = self.model.project_url.as_ref() else {
            return;
        };
        let path = join_rel(root, rel_path);
        if let Err(err) = PlatformWorkspaceOpener.open_document(&path) {
            self.toast(&err.to_string());
        }
    }

    pub fn workspace_copy_paths(&self, targets: &[String], relative: bool) -> Option<String> {
        let root = self.model.project_url.as_ref()?;
        let items: Vec<String> = if targets.is_empty() {
            if relative {
                vec![".".to_string()]
            } else if let Some(remote) = &self.model.remote {
                vec![remote.project.remote_root.clone()]
            } else {
                vec![workspace_ops::strip_verbatim_prefix(root)
                    .to_string_lossy()
                    .into_owned()]
            }
        } else {
            targets
                .iter()
                .map(|rel| {
                    if relative {
                        rel.clone()
                    } else if let Some(remote) = &self.model.remote {
                        remote
                            .sync
                            .remote_path(&join_rel(root, rel))
                            .unwrap_or_else(|| {
                                format!(
                                    "{}/{}",
                                    remote.project.remote_root.trim_end_matches('/'),
                                    rel
                                )
                            })
                    } else {
                        workspace_ops::strip_verbatim_prefix(&join_rel(root, rel))
                            .to_string_lossy()
                            .into_owned()
                    }
                })
                .collect()
        };
        let text = items.join("\n");
        if let Some(display) = gdk::Display::default() {
            display.clipboard().set_text(&text);
        }
        self.toast(if relative {
            "Copied relative path."
        } else {
            "Copied path."
        });
        Some(text)
    }

    pub fn workspace_open_in_terminal(&mut self, dir_rel: &str) {
        let Some(root) = self.model.project_url.clone() else {
            return;
        };
        #[cfg(windows)]
        let win_shell = {
            // R14W-06: `terminal_shell()` starts the embedded ConPTY shell first
            // so we know its actual running dialect; if ConPTY fails to spawn,
            // it returns `WindowsShell::Cmd` to match the external `cmd /k` fallback.
            Some(self.terminal_shell())
        };
        #[cfg(not(windows))]
        let win_shell = None;
        let command = if let Some(remote) = &self.model.remote {
            if win_shell == Some(crate::compat::WindowsShell::Other) {
                self.toast("Pitex cannot start an SSH session in this shell. Choose cmd, PowerShell, Git Bash or WSL.");
                return;
            }
            let local_shell = win_shell.map_or(remote_core::LocalShell::Posix, crate::compat::windows_local_shell);
            match remote
                .sync
                .interactive_shell_command((!dir_rel.is_empty()).then_some(dir_rel), local_shell)
            {
                Ok(cmd) => cmd,
                Err(err) => {
                    self.toast(&err.to_string());
                    return;
                }
            }
        } else {
            let dir = if dir_rel.is_empty() {
                root
            } else {
                join_rel(&root, dir_rel)
            };
            match workspace_ops::cd_for_shell(&dir, win_shell) {
                Ok(cmd) => cmd,
                Err(err) => {
                    self.toast(&err.to_string());
                    return;
                }
            }
        };
        self.model.bottom_panel_visible = true;
        self.set_console_section(ConsoleSection::Terminal);
        UI.with(|ui| {
            if let Some(term) = ui.terminal.borrow().as_ref() {
                term.send(&command, None);
                term.widget().grab_focus();
            }
        });
    }

    pub fn workspace_set_main_file(&mut self, rel_path: Option<&str>) {
        let target = match rel_path {
            Some(rel) => self.model.project_url.as_ref().map(|r| join_rel(r, rel)),
            None => None,
        };
        self.model.set_pinned_build_target(target);
        self.restart_embedded_preview();
        self.arm_embedded_timer();
        self.refresh_sidebar();
        self.refresh_pdf_ui();
    }

    // ── Drag-and-drop: Workspace (external copy-in & internal move) ─────────

    pub fn handle_workspace_drop(&mut self, paths: Vec<PathBuf>, target_dir: PathBuf) {
        if !self.model.read_write {
            self.toast("This project was opened read-only.");
            return;
        }
        let Some(root) = self.model.project_url.clone() else {
            return;
        };
        let all_inside = paths
            .iter()
            .all(|p| workspace_ops::ensure_within_root(p, &root).is_ok());
        if all_inside {
            match workspace_ops::plan_move(&paths, &target_dir, &root) {
                Ok(ops) if ops.is_empty() => {}
                Ok(ops) => {
                    if ops.iter().any(|o| o.conflict) {
                        self.prompt_transfer_conflict(ops, true);
                    } else if let Err(msg) =
                        self.apply_workspace_move(&ops, ConflictChoice::Skip, true)
                    {
                        self.toast(&msg);
                    }
                }
                Err(err) => self.toast(&err.to_string()),
            }
        } else {
            match workspace_ops::plan_copy_in(&paths, &target_dir, &root) {
                Ok(ops) if ops.is_empty() => {}
                Ok(ops) => {
                    if ops.iter().any(|o| o.conflict) {
                        self.prompt_transfer_conflict(ops, false);
                    } else if let Err(msg) = self.apply_workspace_copy_in(&ops, ConflictChoice::Skip)
                    {
                        self.toast(&msg);
                    }
                }
                Err(err) => self.toast(&err.to_string()),
            }
        }
    }

    #[allow(deprecated)]
    fn prompt_transfer_conflict(&self, ops: Vec<TransferOp>, is_move: bool) {
        let conflicts: Vec<String> = ops
            .iter()
            .filter(|o| o.conflict)
            .filter_map(|o| {
                o.dest
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
            })
            .collect();
        let heading = if conflicts.len() == 1 {
            format!("\"{}\" already exists here.", conflicts[0])
        } else {
            format!("{} items already exist in this folder.", conflicts.len())
        };
        let shown: Vec<&str> = conflicts.iter().take(6).map(String::as_str).collect();
        let extra = if conflicts.len() > 6 {
            format!("\n… and {} more", conflicts.len() - 6)
        } else {
            String::new()
        };
        let conflict_dests: Vec<PathBuf> = ops
            .iter()
            .filter(|o| o.conflict)
            .map(|o| o.dest.clone())
            .collect();
        let dirty = self.model.dirty_open_documents_under(&conflict_dests);
        let mut detail = format!(
            "Conflicting {}:\n{}{extra}\n\nChoose how to proceed without losing files.",
            if conflicts.len() == 1 { "item" } else { "items" },
            shown.join("\n")
        );
        if !dirty.is_empty() {
            let names: Vec<String> = dirty
                .iter()
                .filter_map(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
                .collect();
            detail.push_str(&format!(
                "\n\nReplacing will discard unsaved edits in {}.",
                names.join(", ")
            ));
        }

        let window = UI.with(|ui| ui.window.borrow().clone());
        let dialog = gtk4::MessageDialog::new(
            window.as_ref().map(|w| w.upcast_ref::<gtk4::Window>()),
            gtk4::DialogFlags::MODAL,
            gtk4::MessageType::Warning,
            gtk4::ButtonsType::None,
            &heading,
        );
        dialog.set_secondary_text(Some(&detail));
        const RESP_KEEP_BOTH: gtk4::ResponseType = gtk4::ResponseType::Other(1);
        const RESP_REPLACE: gtk4::ResponseType = gtk4::ResponseType::Other(2);
        const RESP_SKIP: gtk4::ResponseType = gtk4::ResponseType::Other(3);
        dialog.add_button("Cancel", gtk4::ResponseType::Cancel);
        dialog.add_button("Skip", RESP_SKIP);
        dialog
            .add_button("Replace", RESP_REPLACE)
            .add_css_class("destructive-action");
        dialog
            .add_button("Keep Both", RESP_KEEP_BOTH)
            .add_css_class("suggested-action");
        dialog.set_default_response(RESP_KEEP_BOTH);

        dialog.connect_response(move |d, response| {
            let choice = match response {
                RESP_KEEP_BOTH => ConflictChoice::KeepBoth,
                RESP_REPLACE => ConflictChoice::Replace,
                RESP_SKIP => ConflictChoice::Skip,
                _ => ConflictChoice::Cancel,
            };
            if choice != ConflictChoice::Cancel {
                let ops = ops.clone();
                with_app_state_mut(move |st| {
                    let result = if is_move {
                        st.apply_workspace_move(&ops, choice, true)
                    } else {
                        st.apply_workspace_copy_in(&ops, choice)
                    };
                    if let Err(msg) = result {
                        st.toast(&msg);
                    }
                });
            }
            d.close();
        });
        dialog.present();
    }

    /// Copies external items in on a worker thread, local or remote: a large
    /// folder must not freeze the window.
    pub fn apply_workspace_copy_in(&mut self, ops: &[TransferOp], policy: ConflictChoice) -> Result<(), String> {
        self.copy_in_then(ops, policy, |_, _| {})
    }

    /// `then` runs on the GTK thread with what the copy created.
    fn copy_in_then(
        &mut self,
        ops: &[TransferOp],
        policy: ConflictChoice,
        then: impl FnOnce(&mut AppState, &[PathBuf]) + 'static,
    ) -> Result<(), String> {
        let root = self
            .model
            .project_url
            .clone()
            .ok_or_else(|| "No project is open.".to_string())?;
        let replaced_dests: Vec<PathBuf> = if policy == ConflictChoice::Replace {
            ops.iter()
                .filter(|o| o.conflict || std::fs::symlink_metadata(&o.dest).is_ok())
                .map(|o| o.dest.clone())
                .collect()
        } else {
            Vec::new()
        };
        let agreed = self.model.open_revisions_under(&replaced_dests);
        let remote = self.model.remote.as_ref().map(|r| r.sync.clone());
        let sink = self.model.sink();
        let (ops, work_root) = (ops.to_vec(), root.clone());
        self.run_file_op(
            true,
            // A replaced folder goes to the Trash first.
            replaced_dests.iter().any(|dest| dest.is_dir()),
            move || {
                let Some(sync) = remote else {
                    let (created, error) = workspace_ops::execute_copy_in(&ops, policy, &mut |existing| {
                        PlatformWorkspaceOpener
                            .trash_items(&[existing.to_path_buf()])
                            .map_err(|e| e.to_string())
                    });
                    return Ok((created, error.map(|e| e.to_string())));
                };
                let ((created, error), pushed) =
                    workspace_ops::execute_remote_copy_in(&sync, &work_root, &ops, policy, &trash_locally);
                // The upload's conflicts and failure land like any other push.
                if let (Some(result), Some(sink)) = (pushed, sink) {
                    let root = sync.mirror.directory.clone();
                    let _ = sink
                        .send(crate::model::WorkspaceMessage::RemotePushFinished { root, result });
                }
                Ok((created, error.map(|e| e.to_string())))
            },
            move |st, (created, error)| {
                st.note_trashed_places();
                // Replaced by this batch, or trashed before its copy failed.
                let replaced: Vec<PathBuf> = replaced_dests
                    .iter()
                    .filter(|dest| created.contains(dest) || std::fs::symlink_metadata(dest).is_err())
                    .cloned()
                    .collect();
                if !replaced.is_empty() {
                    st.close_removed_documents(&replaced, &agreed);
                }
                if !created.is_empty() {
                    st.model.rescan_project();
                    st.workspace_selection.clear();
                    for path in &created {
                        if let Some(rel) = workspace_ops::relative_posix_path(path, &root) {
                            st.workspace_selection.toggle(&rel);
                        }
                    }
                    st.refresh_after_document_change();
                }
                then(st, &created);
                error.map_or(Ok(()), Err)
            },
        )
    }

    pub fn apply_workspace_move(
        &mut self,
        ops: &[TransferOp],
        policy: ConflictChoice,
        offer_ref_update: bool,
    ) -> Result<(), String> {
        let root = self
            .model
            .project_url
            .clone()
            .ok_or_else(|| "No project is open.".to_string())?;
        let sources: Vec<PathBuf> = ops.iter().map(|op| op.source.clone()).collect();
        self.refuse_conflicted_move(&sources)?;
        let replaced_dests: Vec<PathBuf> = if policy == ConflictChoice::Replace {
            ops.iter()
                .filter(|o| o.conflict || std::fs::symlink_metadata(&o.dest).is_ok())
                .map(|o| o.dest.clone())
                .collect()
        } else {
            Vec::new()
        };
        let agreed = self.model.open_revisions_under(&replaced_dests);
        let remote = self.model.remote.as_ref().map(|r| r.sync.clone());
        let (ops, work_root) = (ops.to_vec(), root.clone());
        self.run_file_op(
            true,
            true,
            move || {
                let (moved, error) = match remote {
                    Some(sync) => {
                        workspace_ops::execute_remote_move(&sync, &work_root, &ops, policy, &trash_locally)
                    }
                    None => workspace_ops::execute_move(&ops, policy, &mut |existing| {
                        PlatformWorkspaceOpener
                            .trash_items(&[existing.to_path_buf()])
                            .map_err(|e| e.to_string())
                    }),
                };
                Ok((moved, error.map(|e| e.to_string())))
            },
            move |st, (moved, error)| {
                st.note_trashed_places();
                for (old, new) in &moved {
                    if let (Some(old_rel), Some(new_rel)) = (
                        workspace_ops::relative_posix_path(old, &root),
                        workspace_ops::relative_posix_path(new, &root),
                    ) {
                        st.workspace_selection.remap_prefix(&old_rel, &new_rel);
                    }
                }
                // Replaced by this batch, or trashed before its move failed.
                let replaced: Vec<PathBuf> = replaced_dests
                    .iter()
                    .filter(|dest| {
                        moved.iter().any(|(_, done)| done == *dest) || std::fs::symlink_metadata(dest).is_err()
                    })
                    .cloned()
                    .collect();
                if !replaced.is_empty() {
                    st.close_removed_documents(&replaced, &agreed);
                }
                if !moved.is_empty() {
                    st.finish_after_moves(&moved, offer_ref_update);
                }
                error.map_or(Ok(()), Err)
            },
        )
    }

    /// Saves a pasted image as `figures/pasted-N.png` beside the snippet base
    /// and inserts its reference at the caret, through the same copy and drop
    /// paths as dragging a file in. Mirrors Swift `pasteImageForEditor`.
    pub fn paste_image_into_editor(&mut self, png: &[u8]) -> bool {
        if !self.model.read_write {
            self.toast("This project was opened read-only.");
            return false;
        }
        let (Some(editor), Some(active), Some(root)) =
            (self.editor.clone(), self.model.active_document_url.clone(), self.model.project_url.clone())
        else {
            return false;
        };
        let build_root_dir = self
            .model
            .build_source_url()
            .and_then(|u| u.parent().map(Path::to_path_buf))
            .unwrap_or_else(|| root.clone());
        let figures = workspace_ops::drop_base_dir(&active, &build_root_dir, &editor.text()).join("figures");
        let existing: HashSet<String> = std::fs::read_dir(&figures)
            .map(|entries| entries.filter_map(|e| e.ok()).map(|e| e.file_name().to_string_lossy().into_owned()).collect())
            .unwrap_or_default();
        let name = workspace_ops::pasted_image_name(&existing);
        let staging = RemoveDirOnDrop(
            std::env::temp_dir().join(format!("pitex-paste-{}-{}", std::process::id(), glib::monotonic_time())),
        );
        let remote = self.model.remote.as_ref().map(|r| r.sync.clone());
        let png = png.to_vec();
        let text_at_paste = editor.text();
        let buffer = editor.buffer();
        let caret = buffer.iter_at_mark(&buffer.get_insert()).offset();
        let selection = buffer.selection_bounds().map_or((caret, caret), |(start, end)| (start.offset(), end.offset()));
        // On a worker like every copy-in: making figures/ on an SSH project is a remote call.
        let started = self.run_file_op(
            true,
            false,
            move || {
                std::fs::create_dir_all(&staging.0).map_err(|e| e.to_string())?;
                let staged = staging.0.join(&name);
                std::fs::write(&staged, &png).map_err(|e| e.to_string())?;
                if !figures.is_dir() {
                    match (&remote, workspace_ops::relative_posix_path(&figures, &root)) {
                        // create_directory mirrors the folder itself and takes the mirror write gate.
                        (Some(sync), Some(rel)) => match sync.create_directory(&rel) {
                            Err(remote_core::SshError::Remote { status: 17, .. }) => {
                                let _write_gate = remote_core::MirrorWrites::shared().ticket();
                                std::fs::create_dir_all(&figures).map_err(|e| e.to_string())?;
                            }
                            other => other.map_err(|e| e.to_string())?,
                        },
                        _ => std::fs::create_dir_all(&figures).map_err(|e| e.to_string())?,
                    }
                }
                let ops = workspace_ops::plan_copy_in(&[staged], &figures, &root).map_err(|e| e.to_string())?;
                Ok((ops, staging))
            },
            move |st, (ops, staging)| {
                st.copy_in_then(&ops, ConflictChoice::KeepBoth, move |st, created| {
                    drop(staging);
                    let Some(saved) = created.first() else { return };
                    // The copy took a while: edits made meanwhile move the target to the caret,
                    // and another tab gets no insert, as on the Mac.
                    let editor = st.editor.clone().filter(|_| st.model.active_document_url.as_ref() == Some(&active));
                    let inserted = editor.is_some_and(|editor| {
                        let buffer = editor.buffer();
                        if editor.text() == text_at_paste {
                            buffer.select_range(&buffer.iter_at_offset(selection.0), &buffer.iter_at_offset(selection.1));
                        } else {
                            let caret = buffer.iter_at_mark(&buffer.get_insert());
                            buffer.place_cursor(&caret);
                        }
                        st.handle_editor_file_drop(created, None)
                    });
                    if !inserted {
                        let name = saved.file_name().unwrap_or_default().to_string_lossy();
                        st.toast(&crate::l10n::tr1(st.language, "workspace.pasted_image_not_inserted", &name));
                    }
                })
            },
        );
        if let Err(error) = &started {
            self.toast(error);
        }
        started.is_ok()
    }

    // ── Drag-and-drop: Workspace file into Editor ───────────────────────────

    pub fn handle_editor_file_drop(
        &mut self,
        paths: &[PathBuf],
        coords: Option<(f64, f64)>,
    ) -> bool {
        let Some(editor) = self.editable_editor() else {
            return false;
        };
        let Some(active_doc) = self.model.active_document_url.clone() else {
            return false;
        };
        let Some(root) = self.model.project_url.clone() else {
            return false;
        };
        let in_project: Vec<PathBuf> = paths
            .iter()
            .filter(|p| workspace_ops::ensure_within_root(p, &root).is_ok())
            .cloned()
            .collect();
        if in_project.is_empty() {
            return false;
        }
        let build_root_dir = self
            .model
            .build_source_url()
            .and_then(|u| u.parent().map(Path::to_path_buf))
            .unwrap_or(root);
        let active_text = editor.text();
        let (snippet, unwritable) =
            workspace_ops::latex_insertion_for_drop(&in_project, &active_doc, &build_root_dir, &active_text);
        if !unwritable.is_empty() {
            let names: Vec<String> = unwritable
                .iter()
                .filter_map(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
                .collect();
            self.toast(&format!(
                "Not inserted: {}. TeX cannot read a file name with %, #, a brace or a backslash, or a bibliography name with a comma or a space.",
                names.join(", ")
            ));
        }
        let Some(snippet) = snippet else {
            return false;
        };

        let buffer = editor.buffer().clone();
        let mut iter = coords
            .and_then(|(x, y)| {
                let (bx, by) = editor.view().window_to_buffer_coords(
                    gtk4::TextWindowType::Widget,
                    x as i32,
                    y as i32,
                );
                editor.view().iter_at_location(bx, by)
            })
            .unwrap_or_else(|| buffer.iter_at_mark(&buffer.get_insert()));

        buffer.begin_user_action();
        if coords.is_none() && buffer.delete_selection(true, true) {
            // A keyboard insert (image paste) replaces the selection.
            iter = buffer.iter_at_mark(&buffer.get_insert());
        }
        buffer.place_cursor(&iter);
        buffer.insert(&mut iter, &snippet);
        buffer.end_user_action();
        self.refresh_after_document_change();
        true
    }
}

// ─── Header helper buttons for Workspace pane ───────────────────────────────

pub(crate) fn append_workspace_header_buttons(
    header: &gtk4::Box,
    state: &Rc<RefCell<AppState>>,
    _ui: &UiHandles,
) {
    let new_file = gtk4::Button::from_icon_name("document-new-symbolic");
    new_file.add_css_class("flat");
    crate::compat::initial_tooltip(&new_file, "New File");
    {
        let state = state.clone();
        new_file.connect_clicked(move |_| {
            with_state_mut(&state, |s| {
                let targets = s.workspace_selection.effective_targets(None);
                let dir = s.creation_parent_rel(&targets);
                s.prompt_new_entry(&dir, false);
            });
        });
    }
    header.append(&new_file);

    let new_folder = gtk4::Button::from_icon_name("folder-new-symbolic");
    new_folder.add_css_class("flat");
    crate::compat::initial_tooltip(&new_folder, "New Folder");
    {
        let state = state.clone();
        new_folder.connect_clicked(move |_| {
            with_state_mut(&state, |s| {
                let targets = s.workspace_selection.effective_targets(None);
                let dir = s.creation_parent_rel(&targets);
                s.prompt_new_entry(&dir, true);
            });
        });
    }
    header.append(&new_folder);
}

#[cfg(all(test, unix))]
mod gtk_tests {
    use super::*;
    use crate::app_ui::{connect_workspace_open_events, STATE, UI};
    use crate::model::WorkspacePhase;
    use libadwaita as adw;
    use std::os::unix::fs::PermissionsExt;
    use std::time::{Duration, Instant};

    #[allow(deprecated)]
    fn dialogs() -> Vec<gtk4::MessageDialog> {
        let list = gtk4::Window::toplevels();
        (0..list.n_items())
            .filter_map(|i| list.item(i)?.downcast::<gtk4::MessageDialog>().ok())
            .collect()
    }

    fn shows_text(widget: &gtk4::Widget, text: &str) -> bool {
        widget.downcast_ref::<gtk4::Label>().is_some_and(|label| label.text() == text)
            || std::iter::successors(widget.first_child(), |child| child.next_sibling()).any(|child| shows_text(&child, text))
    }

    fn file_op_running() -> bool {
        FILE_OP_ROOTS.with_borrow(|roots| !roots.is_empty())
    }

    fn drive(label: &str, timeout: Duration, condition: &dyn Fn() -> bool) {
        let context = glib::MainContext::default();
        let deadline = Instant::now() + timeout;
        loop {
            for _ in 0..100 {
                if !context.pending() {
                    break;
                }
                context.iteration(false);
            }
            if condition() {
                return;
            }
            assert!(Instant::now() < deadline, "timed out waiting for: {label}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// R20D-14: a command the plan does not know keeps the old name, so the
    /// move says where, without a question.
    fn a_move_tells_where_a_name_lost_its_file(state: &Rc<RefCell<AppState>>, project: &Path) {
        crate::app_ui::LAST_TOAST.take();
        state.borrow_mut().workspace_rename_entry("figures/plot.png", "chart.png", true).unwrap();
        drive("lost names told", Duration::from_secs(5), &|| crate::app_ui::LAST_TOAST.with_borrow(|toast| toast.contains("plots.tex")));
        let toast = crate::app_ui::LAST_TOAST.take();
        assert!(toast.contains("plots.tex line 1, plots.tex line 2") && toast.contains("line 6 and 2 more"), "{toast}");
        assert!(!toast.contains("line 7") && dialogs().is_empty(), "{toast}");
        assert!(std::fs::read_to_string(project.join("plots.tex")).unwrap().contains("figures/plot.png"));
        state.borrow_mut().workspace_rename_entry("figures/chart.png", "plot.png", false).unwrap();
    }

    fn visible_ws_row_names() -> Vec<String> {
        UI.with(|ui| {
            let mut names = Vec::new();
            let Some(list) = ui.workspace_list.borrow().clone() else {
                return names;
            };
            let mut child = list.first_child();
            while let Some(w) = child {
                if let Some(lbr) = w.downcast_ref::<gtk4::ListBoxRow>() {
                    if let Some(inner) = lbr.child() {
                        let name = inner.widget_name().to_string();
                        if let Some(rel) = name.strip_prefix("ws-row:") {
                            names.push(rel.to_string());
                        }
                    }
                }
                child = w.next_sibling();
            }
            names
        })
    }

    fn popover_buttons() -> Vec<(String, bool)> {
        UI.with(|ui| {
            let mut out = Vec::new();
            let Some(pop) = ui.workspace_popover.borrow().clone() else {
                return out;
            };
            let Some(box_w) = pop.child().and_then(|c| c.downcast::<gtk4::Box>().ok()) else {
                return out;
            };
            let mut child = box_w.first_child();
            while let Some(w) = child {
                if let Some(btn) = w.downcast_ref::<gtk4::Button>() {
                    let label = btn.label().map(|s| s.to_string()).unwrap_or_default();
                    out.push((label, btn.is_sensitive()));
                }
                child = w.next_sibling();
            }
            out
        })
    }

    /// A name that is not valid Unicode gets no row: its lossy spelling is
    /// the name of another file, which every row action would act on.
    #[test]
    fn a_non_unicode_name_gets_no_tree_row() {
        use std::os::unix::ffi::OsStrExt;
        let root = Path::new("/project");
        let raw = root.join(std::ffi::OsStr::from_bytes(b"x\xff.tex"));
        assert_eq!(fast_relative_posix(&raw, root), None);
        let inside = root.join(std::ffi::OsStr::from_bytes(b"d\xff")).join("a.tex");
        assert_eq!(fast_relative_posix(&inside, root), None);
        let real = root.join("x\u{FFFD}.tex");
        assert_eq!(fast_relative_posix(&real, root).as_deref(), Some("x\u{FFFD}.tex"));
    }

    /// A file added to or removed from the project changes only its own
    /// row: the others stay the same widgets, in the order a full build gives.
    #[test]
    #[ignore = "requires a GTK display (use xvfb-run -a dbus-run-session)"]
    fn a_changed_file_set_keeps_the_other_rows() {
        adw::init().unwrap();
        let root = PathBuf::from("/project");
        let (tx, _rx) = std::sync::mpsc::channel();
        let mut st = AppState::new(
            crate::settings::SettingsStore::new(crate::settings::Preferences::standard()),
            tx,
            "tree".into(),
        );
        st.model.project_url = Some(root.clone());
        st.model.project_dirs = vec![root.join("ch")];
        st.model.project_files = vec![root.join("main.tex"), root.join("ch/one.tex"), root.join("zeta.bib")];
        let names = |list: &gtk4::ListBox| -> Vec<String> {
            (0..)
                .map_while(|i| list.row_at_index(i))
                .filter_map(|row| row.child().map(|c| c.widget_name().to_string()))
                .collect()
        };
        let list = gtk4::ListBox::new();
        render_workspace_tree(&list, &mut st, "en");
        let row_of = |list: &gtk4::ListBox, name: &str| {
            (0..).map_while(|i| list.row_at_index(i)).find(|row| {
                row.child().is_some_and(|c| c.widget_name() == format!("ws-row:{name}"))
            })
        };
        let main_row = row_of(&list, "main.tex").unwrap();

        st.model.project_files.push(root.join("ch/two.tex"));
        st.model.project_files.retain(|f| !f.ends_with("zeta.bib"));
        render_workspace_tree(&list, &mut st, "en");
        assert_eq!(row_of(&list, "main.tex").unwrap(), main_row);
        let fresh = gtk4::ListBox::new();
        render_workspace_tree(&fresh, &mut st, "en");
        assert_eq!(names(&list), names(&fresh));
        assert!(names(&list).contains(&"ws-row:ch/two.tex".to_string()), "{:?}", names(&list));
        assert!(!names(&list).contains(&"ws-row:zeta.bib".to_string()), "{:?}", names(&list));
        st.shutdown_agent();
    }

    fn isolate_xdg(root: &Path) -> PathBuf {
        let data_home = root.join("xdg-data");
        std::fs::create_dir_all(root).unwrap();
        std::env::set_var("HOME", root);
        for (var, sub) in [
            ("XDG_CONFIG_HOME", "xdg-config"),
            ("XDG_CACHE_HOME", "xdg-cache"),
            ("XDG_DATA_HOME", "xdg-data"),
            ("XDG_RUNTIME_DIR", "xdg-run"),
            ("PI_CODING_AGENT_DIR", "pi"),
        ] {
            let p = root.join(sub);
            std::fs::create_dir_all(&p).unwrap();
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o700)).unwrap();
            std::env::set_var(var, &p);
        }
        std::env::set_var("PI_AGENT_PATH", "/usr/bin/false");
        data_home
    }

    /// Real-app GTK proof under xvfb: verifies empty folder visibility,
    /// New File / New Folder, keyboard navigation & multi-select, right-click
    /// context menu, Set as Main File, Copy Path / Copy Relative Path, Open in
    /// Terminal, drag-to-editor LaTeX insertion (plus undo), external OS
    /// drag-and-drop copy-in with conflict dialog (Keep Both), in-tree move,
    /// Rename with reference update dialog, and Move to Trash into XDG Trash.
    #[test]
    #[ignore = "requires a GTK display (use xvfb-run -a dbus-run-session)"]
    fn workspace_tree_end_to_end_local_operations_dnd_keyboard_and_context_menu() {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let base = std::env::temp_dir().join(format!(
            "pitex-ws-gtk-e2e-{}-{stamp}",
            std::process::id()
        ));
        let data_home = isolate_xdg(&base);
        let project = base.join("project");
        let external = base.join("external");
        std::fs::create_dir_all(project.join("chapters")).unwrap();
        std::fs::create_dir_all(project.join("figures")).unwrap();
        std::fs::create_dir_all(&external).unwrap();

        let main_tex = concat!(
            "\\documentclass{article}\n",
            "\\begin{document}\n",
            "% \\input{chapters/intro}\n",
            "\\input{chapters/intro}\n",
            "\\end{document}\n"
        );
        std::fs::write(project.join("main.tex"), main_tex).unwrap();
        std::fs::write(project.join("chapters/intro.tex"), "\\section{Intro}\n").unwrap();
        // Closed files that also include it: one changes while the update prompt waits.
        std::fs::write(project.join("refs.tex"), "\\input{chapters/intro}\n").unwrap();
        std::fs::write(project.join("notes.tex"), "\\input{chapters/intro}\n").unwrap();
        std::fs::write(project.join("figures/plot.png"), "original-png").unwrap();
        std::fs::write(project.join("plots.tex"), "\\plotone{figures/plot.png}\n".repeat(8)).unwrap();
        std::fs::write(project.join("refs.bib"), "@article{k,title={T}}\n").unwrap();
        std::fs::write(external.join("plot.png"), "incoming-png").unwrap();

        let project = project.canonicalize().unwrap();
        adw::init().unwrap();
        let app = adw::Application::builder()
            .application_id("app.pitex.WorkspaceTreeE2E")
            .flags(gio::ApplicationFlags::HANDLES_OPEN | gio::ApplicationFlags::NON_UNIQUE)
            .build();
        connect_workspace_open_events(&app, "ws-test");
        app.register(None::<&gio::Cancellable>).unwrap();
        app.activate();

        let state = STATE.with(|slot| slot.borrow().as_ref().unwrap().clone());
        state.borrow_mut().open_selected(project.join("main.tex"));
        drive("project ready", Duration::from_secs(15), &|| {
            matches!(state.borrow().model.phase, WorkspacePhase::Ready)
                && state.borrow().editor.is_some()
        });

        // 1. New Folder (empty) + New File appear immediately in GTK Workspace tree.
        state
            .borrow_mut()
            .workspace_create_folder("", "appendix")
            .unwrap();
        let rows = visible_ws_row_names();
        assert!(rows.contains(&"appendix".to_string()), "empty folder missing: {rows:?}");
        state
            .borrow_mut()
            .workspace_create_file("appendix", "proof.tex")
            .unwrap();
        drive("proof activated", Duration::from_secs(10), &|| {
            state
                .borrow()
                .model
                .active_document_url
                .as_ref()
                .is_some_and(|u| u.ends_with("appendix/proof.tex"))
        });
        assert!(visible_ws_row_names().contains(&"appendix/proof.tex".to_string()));

        // Switch back to main.tex for drop & rename tests.
        state.borrow_mut().activate_document(project.join("main.tex"));
        drive("main active", Duration::from_secs(10), &|| {
            state
                .borrow()
                .model
                .active_document_url
                .as_ref()
                .is_some_and(|u| u.ends_with("main.tex"))
        });

        // 2. Keyboard navigation & multi-select (Down, Shift+Down, Ctrl+A, Left/Right).
        {
            let mut s = state.borrow_mut();
            s.workspace_selection.select_single("appendix");
            assert!(s.workspace_handle_key(gdk::Key::Left, gdk::ModifierType::empty()));
            assert!(s.model.collapsed_project_dirs.contains("appendix"));
            assert!(!visible_ws_row_names().contains(&"appendix/proof.tex".to_string()));
            assert!(s.workspace_handle_key(gdk::Key::Right, gdk::ModifierType::empty()));
            assert!(!s.model.collapsed_project_dirs.contains("appendix"));
            assert!(s.workspace_handle_key(gdk::Key::Down, gdk::ModifierType::SHIFT_MASK));
            assert_eq!(s.workspace_selection.len(), 2);
            assert!(s.workspace_handle_key(gdk::Key::a, gdk::ModifierType::CONTROL_MASK));
            assert_eq!(s.workspace_selection.len(), s.workspace_visible_order.len());
        }

        // 3. Real right-click context menu popover for a local .tex file.
        let list_widget = UI.with(|ui| ui.workspace_list.borrow().clone().unwrap());
        state.borrow().workspace_open_context_menu(
            &list_widget,
            None,
            &["chapters/intro.tex".to_string()],
        );
        let buttons = popover_buttons();
        let labels: Vec<&str> = buttons.iter().map(|(l, _)| l.as_str()).collect();
        for expected in [
            "New File…",
            "New Folder…",
            "Rename…",
            "Duplicate",
            "Move to Trash",
            "Set as Main File",
            "Show in File Manager",
            "Open with Default App",
            "Open in Terminal",
            "Copy Path",
            "Copy Relative Path",
        ] {
            assert!(labels.contains(&expected), "missing menu item {expected} in {labels:?}");
        }
        assert!(buttons.iter().all(|(_, sens)| *sens));

        // 4. Set as Main File, Copy Path / Copy Relative Path, Open in Terminal.
        state
            .borrow_mut()
            .workspace_set_main_file(Some("chapters/intro.tex"));
        assert_eq!(
            state.borrow().model.pinned_build_target,
            Some(standardize(project.join("chapters/intro.tex")))
        );
        state.borrow_mut().workspace_set_main_file(None);
        assert_eq!(
            state
                .borrow()
                .workspace_copy_paths(&["chapters/intro.tex".to_string()], true)
                .as_deref(),
            Some("chapters/intro.tex")
        );
        assert_eq!(
            state
                .borrow()
                .workspace_copy_paths(&["chapters/intro.tex".to_string()], false)
                .as_deref(),
            Some(project.join("chapters/intro.tex").to_string_lossy().as_ref())
        );
        state.borrow_mut().workspace_open_in_terminal("chapters");
        assert!(state.borrow().model.bottom_panel_visible);
        assert_eq!(state.borrow().model.console_section, ConsoleSection::Terminal);

        // 5. Drag Workspace files into Editor -> inserts \input / \includegraphics / \bibliography.
        let dropped = vec![
            project.join("chapters/intro.tex"),
            project.join("figures/plot.png"),
            project.join("refs.bib"),
        ];
        assert!(state.borrow_mut().handle_editor_file_drop(&dropped, None));
        let editor_text = state.borrow().editor.as_ref().unwrap().text();
        assert!(editor_text.contains("\\input{chapters/intro}"), "{editor_text}");
        assert!(editor_text.contains("\\includegraphics{figures/plot.png}"), "{editor_text}");
        assert!(editor_text.contains("\\bibliography{refs}"), "{editor_text}");
        // Undo reverts the drop cleanly.
        {
            let buf = state.borrow().editor.as_ref().unwrap().buffer().clone();
            buf.undo();
        }
        assert_eq!(state.borrow().editor.as_ref().unwrap().text(), main_tex);

        // 5b. A pasted image lands in figures/ and replaces the selection.
        {
            let buf = state.borrow().editor.as_ref().unwrap().buffer().clone();
            let selected = "% \\input{chapters/intro}";
            let start = main_tex.find(selected).unwrap() as i32;
            buf.select_range(&buf.iter_at_offset(start), &buf.iter_at_offset(start + selected.len() as i32));
        }
        assert!(state.borrow_mut().paste_image_into_editor(b"png"));
        {
            // Selected while the copy runs: not what the reference replaces.
            let buf = state.borrow().editor.as_ref().unwrap().buffer().clone();
            buf.select_range(&buf.iter_at_offset(0), &buf.iter_at_offset(10));
        }
        drive("pasted image inserted", Duration::from_secs(5), &|| {
            !file_op_running()
                && state.borrow().editor.as_ref().unwrap().text().contains("\\includegraphics{figures/pasted-1.png}")
        });
        assert_eq!(std::fs::read(project.join("figures/pasted-1.png")).unwrap(), b"png");
        let editor_text = state.borrow().editor.as_ref().unwrap().text();
        assert!(editor_text.contains("\\includegraphics{figures/pasted-1.png}"), "{editor_text}");
        assert!(!editor_text.contains("% \\input"), "{editor_text}");
        state.borrow().editor.as_ref().unwrap().buffer().undo();
        assert_eq!(state.borrow().editor.as_ref().unwrap().text(), main_tex);

        // 6. External OS drag-and-drop copy-in with conflict prompt -> Keep Both preserves original.
        state
            .borrow_mut()
            .handle_workspace_drop(vec![external.join("plot.png")], project.join("figures"));
        drive("conflict dialog open", Duration::from_secs(5), &|| !dialogs().is_empty());
        #[allow(deprecated)]
        dialogs()[0].response(gtk4::ResponseType::Other(1)); // Keep Both
        drive("keep-both copied", Duration::from_secs(5), &|| {
            project.join("figures/plot (1).png").is_file() && !file_op_running()
        });
        assert_eq!(std::fs::read_to_string(project.join("figures/plot.png")).unwrap(), "original-png");
        assert_eq!(std::fs::read_to_string(project.join("figures/plot (1).png")).unwrap(), "incoming-png");

        // 6b. A dropped FIFO is left out, never read: reading it would block
        // the copy until a writer opened it (LX-28). The drop returns at once
        // and the operation settles without creating anything.
        let fifo = external.join("stream.fifo");
        assert!(std::process::Command::new("mkfifo").arg(&fifo).status().unwrap().success());
        let started = Instant::now();
        state.borrow_mut().handle_workspace_drop(vec![fifo], project.join("figures"));
        let took = started.elapsed();
        assert!(took < Duration::from_millis(500), "copy-in blocked the GTK thread for {took:?}");
        drive("fifo copy settled", Duration::from_secs(5), &|| !file_op_running());
        assert!(std::fs::symlink_metadata(project.join("figures/stream.fifo")).is_err());

        // 7. In-tree drag-and-drop move: move appendix/proof.tex into chapters/.
        state
            .borrow_mut()
            .handle_workspace_drop(vec![project.join("appendix/proof.tex")], project.join("chapters"));
        drive("in-tree move settled", Duration::from_secs(5), &|| !file_op_running());
        assert!(!project.join("appendix/proof.tex").exists());
        assert!(project.join("chapters/proof.tex").is_file());
        assert!(state
            .borrow()
            .model
            .open_documents
            .contains(&standardize(project.join("chapters/proof.tex"))));

        // 8. Rename with reference update offer -> updates \input in main.tex, keeps comment untouched.
        state
            .borrow_mut()
            .workspace_rename_entry("chapters/intro.tex", "background.tex", true)
            .unwrap();
        drive("ref-update dialog open", Duration::from_secs(5), &|| !dialogs().is_empty());
        let changed_meanwhile = "\\input{chapters/intro}\nAppended elsewhere.\n";
        std::fs::write(project.join("refs.tex"), changed_meanwhile).unwrap();
        crate::app_ui::LAST_TOAST.take();
        #[allow(deprecated)]
        dialogs()[0].response(gtk4::ResponseType::Accept);
        drive("references updated", Duration::from_secs(5), &|| {
            state
                .borrow()
                .editor
                .as_ref()
                .unwrap()
                .text()
                .contains("\\input{chapters/background}")
        });
        let updated_main = state.borrow().editor.as_ref().unwrap().text();
        assert!(updated_main.contains("% \\input{chapters/intro}\n"), "{updated_main}");
        assert!(updated_main.contains("\n\\input{chapters/background}\n"), "{updated_main}");
        assert_eq!(std::fs::read_to_string(project.join("notes.tex")).unwrap(), "\\input{chapters/background}\n");
        assert_eq!(std::fs::read_to_string(project.join("refs.tex")).unwrap(), changed_meanwhile);
        let toast = crate::app_ui::LAST_TOAST.take();
        assert!(toast.contains("Skipped") && toast.contains("refs.tex") && !toast.contains("notes.tex"), "{toast}");

        a_move_tells_where_a_name_lost_its_file(&state, &project);

        // 8b. Renaming a file with unsaved edits carries the draft and never saves it (as on the Mac).
        let set_text = |text: &str| {
            state.borrow().editor.as_ref().unwrap().buffer().set_text(text);
            drive("editor text published", Duration::from_secs(5), &|| {
                state.borrow().model.document_snapshot.as_ref().is_some_and(|s| s.text.to_string() == text)
            });
        };
        state.borrow_mut().activate_document(project.join("chapters/background.tex"));
        drive("background active", Duration::from_secs(10), &|| {
            state.borrow().model.active_document_url.as_ref().is_some_and(|u| u.ends_with("chapters/background.tex"))
        });
        let draft = "\\section{Intro}\nUnsaved draft.\n";
        set_text(draft);
        state.borrow_mut().workspace_rename_entry("chapters/background.tex", "context.tex", false).unwrap();
        assert_eq!(std::fs::read_to_string(project.join("chapters/context.tex")).unwrap(), "\\section{Intro}\n");
        {
            let s = state.borrow();
            assert!(s.model.active_document_url.as_ref().is_some_and(|u| u.ends_with("chapters/context.tex")));
            let snapshot = s.model.document_snapshot.as_ref().unwrap();
            assert_eq!(snapshot.text.to_string(), draft);
            assert_eq!(snapshot.save_state, document_session_core::DocumentSaveState::Dirty);
        }
        // A buffer in conflict with an external change is resolved before it moves.
        std::fs::write(project.join("chapters/context.tex"), "\\section{Changed elsewhere}\n").unwrap();
        state.borrow_mut().model.process_disk_change(&project.join("chapters/context.tex"));
        assert_eq!(
            state.borrow().model.document_snapshot.as_ref().unwrap().save_state,
            document_session_core::DocumentSaveState::Conflicted
        );
        assert!(state.borrow_mut().workspace_rename_entry("chapters/context.tex", "elsewhere.tex", false).is_err());
        assert!(project.join("chapters/context.tex").is_file());
        std::fs::write(project.join("chapters/context.tex"), "\\section{Intro}\n").unwrap();
        state.borrow_mut().model.resolve_conflict(true);
        set_text("\\section{Intro}\n");
        state.borrow_mut().workspace_rename_entry("chapters/context.tex", "background.tex", false).unwrap();

        // 9. Duplicate + Move to Trash -> lands in XDG Trash, never permanent delete.
        state
            .borrow_mut()
            .workspace_duplicate_entries(&["chapters/background.tex".to_string()]);
        drive("duplicate settled", Duration::from_secs(5), &|| !file_op_running());
        assert!(project.join("chapters/background copy.tex").is_file());
        state
            .borrow_mut()
            .confirm_and_trash_entries(vec!["chapters/background copy.tex".to_string()]);
        drive("trash confirm open", Duration::from_secs(5), &|| !dialogs().is_empty());
        #[allow(deprecated)]
        dialogs()[0].response(gtk4::ResponseType::Accept);
        drive("trashed to XDG Trash", Duration::from_secs(5), &|| {
            !project.join("chapters/background copy.tex").exists()
        });
        let trash_files: Vec<String> = std::fs::read_dir(data_home.join("Trash/files"))
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert!(
            trash_files.iter().any(|n| n.starts_with("background copy.tex")),
            "expected trashed copy in XDG Trash, got {trash_files:?}"
        );

        // 9b. The trash prompt acts on the entry it named: one swapped for a
        // folder while it waits stays in place.
        std::fs::write(project.join("swap.tex"), "file").unwrap();
        state
            .borrow_mut()
            .confirm_and_trash_entries(vec!["swap.tex".to_string()]);
        drive("swap trash confirm open", Duration::from_secs(5), &|| {
            !dialogs().is_empty()
        });
        std::fs::remove_file(project.join("swap.tex")).unwrap();
        std::fs::create_dir_all(project.join("swap.tex")).unwrap();
        std::fs::write(project.join("swap.tex/real.tex"), "child").unwrap();
        crate::app_ui::LAST_TOAST.take();
        #[allow(deprecated)]
        dialogs()[0].response(gtk4::ResponseType::Accept);
        drive("swap refused", Duration::from_secs(5), &|| {
            !file_op_running() && crate::app_ui::LAST_TOAST.with(|t| t.borrow().contains("changed"))
        });
        assert_eq!(
            std::fs::read_to_string(project.join("swap.tex/real.tex")).unwrap(),
            "child"
        );
        std::fs::remove_dir_all(project.join("swap.tex")).unwrap();

        // 9c. Replace in the conflict prompt covers the collisions it showed:
        // a name taken while it waits keeps its file.
        std::fs::write(external.join("plot.png"), "incoming-png").unwrap();
        std::fs::write(external.join("late.png"), "incoming-late").unwrap();
        state.borrow_mut().handle_workspace_drop(
            vec![external.join("plot.png"), external.join("late.png")],
            project.join("figures"),
        );
        drive("late conflict dialog open", Duration::from_secs(5), &|| {
            !dialogs().is_empty()
        });
        std::fs::write(project.join("figures/late.png"), "theirs-late").unwrap();
        crate::app_ui::LAST_TOAST.take();
        #[allow(deprecated)]
        dialogs()[0].response(gtk4::ResponseType::Other(2)); // Replace
        drive("late conflict settled", Duration::from_secs(5), &|| {
            !file_op_running()
                && std::fs::read_to_string(project.join("figures/plot.png"))
                    .is_ok_and(|t| t == "incoming-png")
        });
        assert_eq!(
            std::fs::read_to_string(project.join("figures/late.png")).unwrap(),
            "theirs-late"
        );
        assert!(
            !crate::app_ui::LAST_TOAST.take().is_empty(),
            "the late collision must be reported"
        );

        // 10. A batch that fails halfway still rebinds and rescans what it finished.
        let op = |source: PathBuf, dest: PathBuf| TransferOp {
            source,
            dest,
            conflict: false,
            is_dir: false,
            seen: None,
        };
        crate::app_ui::LAST_TOAST.take();
        let moved = state.borrow_mut().apply_workspace_move(
            &[
                op(project.join("chapters/vanished.tex"), project.join("appendix/vanished.tex")),
                op(project.join("chapters/proof.tex"), project.join("appendix/proof.tex")),
            ],
            ConflictChoice::Skip,
            false,
        );
        assert!(moved.is_ok(), "the move runs off the GTK thread: {moved:?}");
        drive("half-failed move settled", Duration::from_secs(5), &|| !file_op_running());
        assert!(!crate::app_ui::LAST_TOAST.take().is_empty(), "the failed item must be reported");
        assert!(project.join("appendix/proof.tex").is_file());
        let open = state.borrow().model.open_documents.clone();
        assert!(open.contains(&standardize(project.join("appendix/proof.tex"))), "{open:?}");
        assert!(!open.contains(&standardize(project.join("chapters/proof.tex"))), "{open:?}");

        std::fs::write(external.join("fresh.png"), "fresh-png").unwrap();
        // Copy-in runs on a worker, so its error is a toast and the rescan lands later.
        crate::app_ui::LAST_TOAST.take();
        state
            .borrow_mut()
            .apply_workspace_copy_in(
                &[
                    op(external.join("vanished.png"), project.join("figures/vanished.png")),
                    op(external.join("fresh.png"), project.join("figures/fresh.png")),
                ],
                ConflictChoice::Skip,
            )
            .unwrap();
        drive("partly failed copy-in", Duration::from_secs(5), &|| {
            state.borrow().model.project_files.contains(&standardize(project.join("figures/fresh.png")))
        });
        let toast = crate::app_ui::LAST_TOAST.take();
        assert!(!toast.is_empty(), "the failed item must be reported");

        crate::app_ui::LAST_TOAST.take();
        assert!(state
            .borrow_mut()
            .workspace_trash_entries(&["chapters/vanished.tex".to_string(), "appendix/proof.tex".to_string()])
            .is_ok());
        // R11W-07: no watcher holds a folder open while one may be moved.
        state.borrow_mut().install_watchers();
        assert_eq!(state.borrow().watchers.len(), 0);
        let kept = |s: &&document_session_core::DocumentSession| {
            s.snapshot().save_state == document_session_core::DocumentSaveState::Clean && s.path().raw_value() != "appendix/proof.tex"
        };
        let open_session = state.borrow().model.registered_sessions.iter().find(kept).unwrap().clone();
        let open_file = project.join(open_session.path().raw_value());
        let outside = format!("{}% changed outside\n", std::fs::read_to_string(&open_file).unwrap());
        std::fs::write(&open_file, &outside).unwrap();
        drive("half-failed trash settled", Duration::from_secs(5), &|| !file_op_running());
        drive("the project is watched again", Duration::from_secs(5), &|| !state.borrow().watchers.is_empty());
        assert_eq!(open_session.snapshot().text.to_string(), outside, "a change made meanwhile is not missed");
        assert!(!crate::app_ui::LAST_TOAST.take().is_empty(), "the failed item must be reported");
        assert!(!project.join("appendix/proof.tex").exists());
        let open = state.borrow().model.open_documents.clone();
        assert!(!open.contains(&standardize(project.join("appendix/proof.tex"))), "{open:?}");

        // 11. A copy still running for a project that was closed does not
        // block file operations in the next project. A dropped FIFO no longer
        // holds a copy open (LX-28), so a worker waiting on a channel stands
        // in for the long copy.
        let (release, held) = std::sync::mpsc::channel::<()>();
        state
            .borrow_mut()
            .run_file_op(
                true,
                false,
                move || held.recv().map_err(|e| e.to_string()),
                |_, ()| Ok(()),
            )
            .unwrap();
        assert!(file_op_running());
        let other = base.join("other");
        std::fs::create_dir_all(&other).unwrap();
        std::fs::write(other.join("main.tex"), "\\documentclass{article}\n").unwrap();
        let other = other.canonicalize().unwrap();
        state.borrow_mut().open_selected(other.join("main.tex"));
        #[allow(deprecated)]
        if let Some(unsaved) = dialogs().first() {
            unsaved.response(gtk4::ResponseType::Accept); // Save
        }
        drive("second project ready", Duration::from_secs(15), &|| {
            let state = state.borrow();
            matches!(state.model.phase, WorkspacePhase::Ready) && state.model.project_url.as_ref() == Some(&other)
        });
        let created = state.borrow_mut().workspace_create_folder("", "notes");
        assert!(created.is_ok() && other.join("notes").is_dir(), "{created:?}");
        release.send(()).unwrap();
        drive("closed project's copy finished", Duration::from_secs(10), &|| !file_op_running());

        state.borrow_mut().shutdown_agent();
        UI.with(|ui| {
            if let Some(w) = ui.window.borrow().as_ref() {
                w.close();
            }
        });
        app.quit();
        let _ = std::fs::remove_dir_all(&base);
        eprintln!("PASS: workspace_tree_end_to_end_local_operations_dnd_keyboard_and_context_menu");
    }

    /// Real-app GTK proof under xvfb for a remote (SSH) project: local-only
    /// menu items are disabled with clear labels while remote create/rename/
    /// duplicate/trash/copy-path operate on the remote host and stay in sync.
    #[test]
    #[ignore = "requires a GTK display (use xvfb-run -a dbus-run-session)"]
    fn workspace_tree_remote_ssh_operations_and_unavailable_actions() {
        use remote_core::{RemoteMirror, RemoteProject, RemoteSync, SshClient, SshConnection};
        use std::sync::Arc;

        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let base = std::env::temp_dir().join(format!(
            "pitex-ws-gtk-remote-{}-{stamp}",
            std::process::id()
        ));
        let data_home = isolate_xdg(&base);
        let remote_root = base.join("remote-host");
        let store = base.join("mirror-store");
        std::fs::create_dir_all(&remote_root).unwrap();
        std::fs::write(remote_root.join("main.tex"), "\\documentclass{article}\\begin{document}Hi\\end{document}\n").unwrap();

        let fake_ssh = base.join("fake-ssh");
        crate::write_test_executable(
            &fake_ssh,
            &format!(
                "#!/bin/sh\nexport HOME={}\nexport XDG_DATA_HOME={}\n[ -e {} ] && sleep 1\nwhile [ $# -gt 1 ]; do shift; done\nexec /bin/sh -c \"$1\"\n",
                SshClient::quote(base.to_str().unwrap()),
                SshClient::quote(data_home.to_str().unwrap()),
                SshClient::quote(base.join("slow").to_str().unwrap())
            ),
            0o700,
        );
        let conn = SshConnection::new("lab", "unused.test", None, None, None);
        let mirror = RemoteMirror::prepare(
            RemoteProject::new(conn.clone(), remote_root.to_str().unwrap()),
            &store,
        )
        .unwrap();
        let mut client = SshClient::new(conn);
        client.ssh_executable = fake_ssh;
        client.control_directory = None;
        let sync = RemoteSync::install(
            mirror.clone(),
            client,
            Some(Arc::new(crate::remote::SharedGate)),
        );
        sync.pull().unwrap();

        adw::init().unwrap();
        let app = adw::Application::builder()
            .application_id("app.pitex.WorkspaceTreeRemoteE2E")
            .flags(gio::ApplicationFlags::HANDLES_OPEN | gio::ApplicationFlags::NON_UNIQUE)
            .build();
        connect_workspace_open_events(&app, "ws-remote-test");
        app.register(None::<&gio::Cancellable>).unwrap();
        app.activate();

        let state = STATE.with(|slot| slot.borrow().as_ref().unwrap().clone());
        state.borrow_mut().open_selected(mirror.root().join("main.tex"));
        drive("mirror opened", Duration::from_secs(15), &|| {
            matches!(state.borrow().model.phase, WorkspacePhase::Ready)
                && state.borrow().editor.is_some()
        });
        // The toast title is markup; names are not.
        state.borrow().toast("R&D <a> was kept");
        let overlay = UI.with(|ui| ui.toast_overlay.borrow().clone().unwrap());
        drive("toast text", Duration::from_secs(5), &|| shows_text(overlay.upcast_ref(), "R&D <a> was kept"));

        // Attach the installed RemoteWorkspace (open_selected uses default_store; wire our test mirror).
        {
            let mut s = state.borrow_mut();
            let mut rw = crate::remote::RemoteWorkspace::new(mirror.clone());
            rw.status = crate::remote::RemoteStatus::Synced;
            s.model.remote = Some(rw);
        }

        // Context menu disables Show in File Manager and Open with Default App on remote projects.
        let list_widget = UI.with(|ui| ui.workspace_list.borrow().clone().unwrap());
        state
            .borrow()
            .workspace_open_context_menu(&list_widget, None, &["main.tex".to_string()]);
        let buttons = popover_buttons();
        let reveal = buttons
            .iter()
            .find(|(l, _)| l.starts_with("Show in File Manager"))
            .unwrap();
        assert!(!reveal.1, "Show in File Manager must be disabled on remote");
        let open_def = buttons
            .iter()
            .find(|(l, _)| l.starts_with("Open with Default App"))
            .unwrap();
        assert!(!open_def.1, "Open with Default App must be disabled on remote");

        // Every remote operation now waits 1 s per SSH call, like a slow
        // link or a pull holding the sync lock: each call must return to the
        // GTK loop at once and land later.
        std::fs::write(base.join("slow"), "").unwrap();
        let quick = |label: &str, op: &dyn Fn()| {
            let started = Instant::now();
            op();
            let took = started.elapsed();
            assert!(took < Duration::from_millis(500), "{label} blocked the GTK thread for {took:?}");
        };
        let landed = |label: &str, condition: &dyn Fn() -> bool| {
            drive(label, Duration::from_secs(30), &|| condition() && !file_op_running())
        };
        let mirror_root = mirror.root();

        quick("create folder", &|| {
            state.borrow_mut().workspace_create_folder("", "sections").unwrap();
        });
        landed("folder created", &|| {
            remote_root.join("sections").is_dir() && visible_ws_row_names().contains(&"sections".to_string())
        });
        // Pasting an image creates figures/ on the device and uploads into it.
        quick("paste image", &|| {
            assert!(state.borrow_mut().paste_image_into_editor(b"png"));
        });
        landed("image pasted", &|| {
            std::fs::read(remote_root.join("figures/pasted-1.png")).is_ok_and(|bytes| bytes == b"png")
        });
        quick("create file", &|| {
            state.borrow_mut().workspace_create_file("sections", "part1.tex").unwrap();
        });
        landed("file created and opened", &|| {
            remote_root.join("sections/part1.tex").is_file()
                && state
                    .borrow()
                    .model
                    .active_document_url
                    .as_ref()
                    .is_some_and(|u| u.ends_with("sections/part1.tex"))
        });
        let copied = state
            .borrow()
            .workspace_copy_paths(&["sections/part1.tex".to_string()], false)
            .unwrap();
        assert_eq!(
            copied,
            format!("{}/sections/part1.tex", remote_root.to_string_lossy())
        );

        quick("rename", &|| {
            state
                .borrow_mut()
                .workspace_rename_entry("sections/part1.tex", "intro.tex", false)
                .unwrap();
        });
        landed("renamed", &|| {
            remote_root.join("sections/intro.tex").is_file()
                && !remote_root.join("sections/part1.tex").exists()
                && state
                    .borrow()
                    .model
                    .active_document_url
                    .as_ref()
                    .is_some_and(|u| u.ends_with("sections/intro.tex"))
        });

        quick("duplicate", &|| {
            state.borrow_mut().workspace_duplicate_entries(&["sections/intro.tex".to_string()]);
        });
        landed("duplicated", &|| {
            remote_root.join("sections/intro copy.tex").is_file()
                && visible_ws_row_names().contains(&"sections/intro copy.tex".to_string())
        });

        let external = base.join("external");
        std::fs::create_dir_all(&external).unwrap();
        std::fs::write(external.join("fig.png"), "png").unwrap();
        quick("copy in", &|| {
            state
                .borrow_mut()
                .handle_workspace_drop(vec![external.join("fig.png")], mirror_root.join("sections"));
        });
        // One file operation at a time: the copy still writes into sections/.
        assert!(state.borrow_mut().workspace_create_folder("", "busy").is_err());
        landed("copied in", &|| {
            remote_root.join("sections/fig.png").is_file() && visible_ws_row_names().contains(&"sections/fig.png".to_string())
        });
        assert!(!remote_root.join("busy").exists());

        // Replace trashes the existing remote copy, then copies over it.
        std::fs::write(external.join("fig.png"), "png2").unwrap();
        state
            .borrow_mut()
            .handle_workspace_drop(vec![external.join("fig.png")], mirror_root.join("sections"));
        drive("replace prompt open", Duration::from_secs(5), &|| !dialogs().is_empty());
        #[allow(deprecated)]
        dialogs()[0].response(gtk4::ResponseType::Other(2)); // Replace
        landed("replaced", &|| {
            std::fs::read_to_string(remote_root.join("sections/fig.png")).is_ok_and(|text| text == "png2")
        });
        let toast = crate::app_ui::LAST_TOAST.take();
        assert!(toast.contains("did not record where fig.png was"), "{toast}");
        // Two dropped items share a name: Replace never lets one take the
        // other's place, as on the Mac and on a local project.
        for dir in ["a", "b"] {
            std::fs::create_dir_all(external.join(dir)).unwrap();
            std::fs::write(external.join(dir).join("twin.png"), dir).unwrap();
        }
        crate::app_ui::LAST_TOAST.take();
        state.borrow_mut().handle_workspace_drop(
            vec![external.join("a/twin.png"), external.join("b/twin.png")],
            mirror_root.join("sections"),
        );
        drive("twin prompt open", Duration::from_secs(5), &|| !dialogs().is_empty());
        #[allow(deprecated)]
        dialogs()[0].response(gtk4::ResponseType::Other(2)); // Replace
        landed("first twin kept", &|| {
            std::fs::read_to_string(remote_root.join("sections/twin.png"))
                .is_ok_and(|text| text == "a")
        });
        let toast = crate::app_ui::LAST_TOAST.take();
        assert!(toast.contains("Keep Both"), "{toast}");
        // The device gained a file of that name since the last pull: it
        // keeps its bytes, and the conflict reaches the window.
        std::fs::write(remote_root.join("sections/clash.tex"), "theirs").unwrap();
        std::fs::write(external.join("clash.tex"), "mine").unwrap();
        state.borrow_mut().handle_workspace_drop(
            vec![external.join("clash.tex")],
            mirror_root.join("sections"),
        );
        landed("device conflict shown", &|| {
            state.borrow().model.remote.as_ref().is_some_and(|remote| {
                remote
                    .conflicts
                    .iter()
                    .any(|path| path == "sections/clash.tex")
            })
        });
        assert_eq!(
            std::fs::read_to_string(remote_root.join("sections/clash.tex")).unwrap(),
            "theirs"
        );
        quick("move", &|| {
            state
                .borrow_mut()
                .handle_workspace_drop(vec![mirror_root.join("sections/fig.png")], mirror_root.clone());
        });
        landed("moved", &|| {
            remote_root.join("fig.png").is_file() && !remote_root.join("sections/fig.png").exists()
        });

        quick("trash", &|| {
            state
                .borrow_mut()
                .workspace_trash_entries(&["sections/intro.tex".to_string()])
                .unwrap();
        });
        landed("trashed and closed", &|| {
            !remote_root.join("sections/intro.tex").exists()
                && !state
                    .borrow()
                    .model
                    .open_documents
                    .iter()
                    .any(|u| u.ends_with("sections/intro.tex"))
        });
        assert!(data_home.join("Trash/files").is_dir());
        let toast = crate::app_ui::LAST_TOAST.take();
        assert!(toast.contains("did not record where intro.tex was"), "{toast}");
        // Both ways to the list name every place in full, the earlier one too.
        let places = [remote_root.join("sections/fig.png"), remote_root.join("sections/intro.tex")].map(|path| path.to_str().unwrap().to_string()).join("\n");
        state.borrow().workspace_open_context_menu(&list_widget, None, &["main.tex".to_string()]);
        assert!(popover_buttons().iter().any(|(label, on)| label.starts_with("Original Places") && *on));
        dismiss_workspace_popover();
        let window = UI.with(|ui| ui.window.borrow().clone().unwrap());
        gtk4::prelude::WidgetExt::activate_action(&window, "win.trashedplaces", None).unwrap();
        drive("places listed", Duration::from_secs(5), &|| dialogs().iter().any(|dialog| shows_text(dialog.upcast_ref(), &places)));
        #[allow(deprecated)]
        dialogs()[0].response(gtk4::ResponseType::Close);

        state.borrow_mut().shutdown_agent();
        UI.with(|ui| {
            if let Some(w) = ui.window.borrow().as_ref() {
                w.close();
            }
        });
        app.quit();
        let _ = std::fs::remove_dir_all(&base);
        eprintln!("PASS: workspace_tree_remote_ssh_operations_and_unavailable_actions");
    }

    #[test]
    fn r14w06_r14w22_open_in_terminal_fallback_uses_cmd_and_wsl_uses_wsl_local_shell() {
        use crate::compat::WindowsShell;
        assert_eq!(
            super::resolve_windows_open_in_terminal_shell(None),
            WindowsShell::Cmd,
            "external cmd /k fallback must format for Cmd"
        );
        for shell in [
            WindowsShell::Cmd,
            WindowsShell::PowerShell,
            WindowsShell::Posix,
            WindowsShell::Wsl,
            WindowsShell::Other,
        ] {
            assert_eq!(super::resolve_windows_open_in_terminal_shell(Some(shell)), shell);
        }
        assert_eq!(
            crate::compat::windows_local_shell(WindowsShell::Wsl),
            remote_core::LocalShell::Wsl
        );
    }
}
