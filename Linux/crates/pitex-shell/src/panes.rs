//! Pane builders: the bottom console (Assistant | Terminal | Issues | Log),
//! the right-hand PDF preview column, and the settings sheet. Mirrors
//! `BottomConsoleView.swift`, `Preview.swift`, `AgentPanel.swift`, and
//! `SettingsView.swift`.

use std::cell::RefCell;
use std::rc::Rc;
use std::path::PathBuf;

use gtk4::prelude::*;
use libadwaita as adw;
use adw::prelude::*;

#[cfg(unix)]
use linux_platform::{
    LinuxDefaultEditorRegistration as PlatformDefaultEditorRegistration,
    LinuxWorkspaceOpener as PlatformWorkspaceOpener,
};
#[cfg(windows)]
use windows_platform::{
    WindowsDefaultEditorRegistration as PlatformDefaultEditorRegistration,
    WindowsWorkspaceOpener as PlatformWorkspaceOpener,
};

use crate::app_ui::{a11y, with_app_state_mut, with_state_mut, AppState, UiHandles, STATE, UI};
use crate::compat;
use crate::l10n::tr;
use crate::model::ConsoleSection;
use git_core::{GitChange, GitChangeKind, GitCommit};
use settings_feature::ShellExecutionPreference;

// ─── Bottom console ─────────────────────────────────────────────────────────

/// `BottomConsoleView`: segmented picker + assistant/terminal/issues/log panes.
pub fn build_console(state: &Rc<RefCell<AppState>>, ui: &UiHandles) -> gtk4::Widget {
    let lang = state.borrow().language;
    let root = gtk4::Box::new(gtk4::Orientation::Vertical, 0);

    // Header: section picker + build/custom command entries + run buttons.
    let header = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
    header.set_margin_start(8);
    header.set_margin_end(8);
    header.set_margin_top(6);
    header.set_margin_bottom(6);

    let section_items = [
        tr(lang, "assistant.title"),
        tr(lang, "git.integration"),
        tr(lang, "build.issues"),
        tr(lang, "console.terminal"),
        tr(lang, "build.log"),
    ];
    let section_strs: Vec<&str> = section_items.iter().map(String::as_str).collect();
    let section = gtk4::DropDown::from_strings(&section_strs);
    compat::initial_tooltip(&section, &tr(lang, "console.terminal"));
    {
        let state = state.clone();
        section.connect_selected_notify(move |dd| {
            let section = match dd.selected() {
                0 => ConsoleSection::Assistant,
                1 => ConsoleSection::Git,
                2 => ConsoleSection::Issues,
                3 => ConsoleSection::Terminal,
                _ => ConsoleSection::Log,
            };
            if let Ok(mut s) = state.try_borrow_mut() {
                s.set_console_section(section);
            }
        });
    }
    ui.console_section_dropdown.replace(Some(section.clone()));
    header.append(&section);

    // Build command entry — `{file}` placeholder, persisted per project.
    let build_entry = gtk4::Entry::new();
    build_entry.set_hexpand(true);
    compat::initial_tooltip(&build_entry, &tr(lang, "console.build_command_help"));
    a11y(&build_entry, "pitex.console.buildCommand", "console.build_command_help");
    {
        let state2 = state.clone();
        let state3 = state.clone();
        build_entry.connect_changed(move |e| {
            let Ok(mut s) = state2.try_borrow_mut() else { return };
            s.model.build_command_text = e.text().to_string();
            s.persist_commands();
        });
        build_entry.connect_activate(move |_| with_state_mut(&state3, |s| s.start_build_action()));
    }
    ui.build_command_entry.replace(Some(build_entry.clone()));
    header.append(&build_entry);

    let run_build = gtk4::Button::from_icon_name("media-playback-start-symbolic");
    let tooltip_state = Rc::downgrade(state);
    compat::dynamic_tooltip(&run_build, move || {
        let state = tooltip_state.upgrade()?;
        let state = state.try_borrow().ok()?;
        Some(state.model.build_unavailable_reason().unwrap_or_else(|| tr(state.language, "build.start")))
    });
    a11y(&run_build, "pitex.console.build", "build.start");
    {
        let state = state.clone();
        run_build.connect_clicked(move |_| with_state_mut(&state, |s| s.start_build_action()));
    }
    ui.build_button.replace(Some(run_build.clone()));
    header.append(&run_build);

    // `pitex.buildStatus` — mirrors the toolbar's building/succeeded/failed
    // indicator (`BuildStatusView`).
    let build_status = gtk4::Label::new(None);
    build_status.add_css_class("caption");
    a11y(&build_status, "pitex.buildStatus", "build.title");
    ui.build_status.replace(Some(build_status.clone()));
    header.append(&build_status);

    let custom_entry = gtk4::Entry::new();
    custom_entry.set_width_chars(18);
    custom_entry.set_placeholder_text(Some(&tr(lang, "console.custom_command_help")));
    compat::initial_tooltip(&custom_entry, &tr(lang, "console.custom_command_help"));
    a11y(&custom_entry, "pitex.console.customCommand", "console.custom_command_help");
    {
        let state = state.clone();
        custom_entry.connect_changed(move |e| {
            let Ok(mut s) = state.try_borrow_mut() else { return };
            s.model.custom_command_text = e.text().to_string();
            s.persist_commands();
        });
    }
    ui.custom_command_entry.replace(Some(custom_entry.clone()));
    header.append(&custom_entry);

    let run_custom = gtk4::Button::from_icon_name("utilities-terminal-symbolic");
    compat::initial_tooltip(&run_custom, &tr(lang, "console.custom_run_help"));
    a11y(&run_custom, "pitex.console.customRun", "command.run_custom");
    {
        let state = state.clone();
        run_custom.connect_clicked(move |_| with_state_mut(&state, |s| s.run_custom_command_action()));
    }
    header.append(&run_custom);
    root.append(&header);
    root.append(&gtk4::Separator::new(gtk4::Orientation::Horizontal));

    // Panes.
    let stack = gtk4::Stack::new();
    stack.set_vexpand(true);
    stack.add_named(&build_assistant_pane(state, ui), Some("assistant"));
    stack.add_named(&build_git_pane(state, ui), Some("git"));
    stack.add_named(&build_terminal_pane(state, ui), Some("terminal"));
    stack.add_named(&build_issues_pane(state, ui), Some("issues"));
    stack.add_named(&build_log_pane(state, ui), Some("log"));
    stack.set_visible_child_name("terminal");
    ui.console_stack.replace(Some(stack.clone()));
    root.append(&stack);
    root.upcast()
}

/// Guards against infinite shell respawn loops when `$SHELL` exits immediately.
struct ShellRespawnGuard {
    last_spawn: std::time::Instant,
    consecutive_fast_exits: u32,
}

impl ShellRespawnGuard {
    const FAST_EXIT_WINDOW: std::time::Duration = std::time::Duration::from_millis(500);
    const MAX_FAST_EXITS: u32 = 3;

    fn new(now: std::time::Instant) -> Self {
        Self { last_spawn: now, consecutive_fast_exits: 0 }
    }

    fn should_respawn(&mut self, now: std::time::Instant) -> bool {
        if now.saturating_duration_since(self.last_spawn) < Self::FAST_EXIT_WINDOW {
            self.consecutive_fast_exits = self.consecutive_fast_exits.saturating_add(1);
        } else {
            self.consecutive_fast_exits = 0;
        }
        self.last_spawn = now;
        self.consecutive_fast_exits < Self::MAX_FAST_EXITS
    }
}

fn build_terminal_pane(state: &Rc<RefCell<AppState>>, ui: &UiHandles) -> gtk4::Widget {
    let terminal = compat::ShellTerminal::new();
    let widget = terminal.widget();
    widget.set_hexpand(true);
    widget.set_vexpand(true);
    a11y(&widget, "pitex.console.terminal", "console.terminal");
    let (font, dir) = {
        let s = state.borrow();
        (s.terminal_font_desc(), s.model.project_url.clone())
    };
    terminal.set_font(Some(&font));
    // Spawn a login shell rooted at the project — `TerminalShellView` parity.
    // Builds without VTE embed the terminal-core engine instead; an external
    // emulator is only the fallback if the shell fails to spawn (reported via
    // `terminal_running`) or exits.
    {
        let state = state.clone();
        terminal.spawn_shell(dir.as_deref(), move |ok| with_state_mut(&state, move |s| s.terminal_running = ok));
    }
    let respawn_guard = std::sync::Mutex::new(ShellRespawnGuard::new(std::time::Instant::now()));
    terminal.connect_exited(move |term| {
        term.feed("\r\n\x1b[90m(shell exited)\x1b[0m\r\n");
        let should_respawn = respawn_guard
            .lock()
            .map(|mut guard| guard.should_respawn(std::time::Instant::now()))
            .unwrap_or(false);
        let dir = STATE.with(|slot| {
            slot.borrow()
                .as_ref()
                .and_then(|s| s.try_borrow().ok())
                .and_then(|s| s.model.project_url.clone())
        });
        with_app_state_mut(|s| s.terminal_running = false);
        if should_respawn {
            term.spawn_shell(dir.as_deref(), move |ok| {
                with_app_state_mut(move |s| s.terminal_running = ok);
            });
        }
    });
    ui.terminal.replace(Some(terminal));
    widget
}

fn build_issues_pane(state: &Rc<RefCell<AppState>>, ui: &UiHandles) -> gtk4::Widget {
    let lang = state.borrow().language;
    let root = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
    // Severity filter chips: All | Errors | Warnings | Bad Boxes.
    let filter_items = [
        tr(lang, "issues.filter.all"),
        tr(lang, "issues.filter.errors"),
        tr(lang, "issues.filter.warnings"),
        tr(lang, "issues.filter.bad_boxes"),
    ];
    let filter_strs: Vec<&str> = filter_items.iter().map(String::as_str).collect();
    let filter = gtk4::DropDown::from_strings(&filter_strs);
    filter.set_margin_start(8);
    filter.set_margin_top(6);
    filter.set_margin_bottom(6);
    filter.set_halign(gtk4::Align::Start);
    {
        let state = state.clone();
        filter.connect_selected_notify(move |_| with_state_mut(&state, |s| s.refresh_issues()));
    }
    ui.issue_filter.replace(Some(filter.clone()));
    root.append(&filter);

    let scroll = gtk4::ScrolledWindow::new();
    scroll.set_vexpand(true);
    let store = gtk4::gio::ListStore::new::<gtk4::glib::BoxedAnyObject>();
    let list = {
        let state = state.clone();
        crate::app_ui::row_list(&store, move |index| {
            with_state_mut(&state, move |s| s.jump_to_issue(index as usize));
        })
    };
    list.add_css_class("rich-list");
    list.set_margin_start(8);
    list.set_margin_end(8);
    list.set_margin_bottom(8);
    a11y(&list, "pitex.issues", "build.issues");
    scroll.set_child(Some(&list));
    ui.issues_list.replace(Some(store));
    root.append(&scroll);
    root.upcast()
}

/// `GitIntegrationView` — repository header (name, branch picker, sync
/// buttons), staged/unstaged change lists, the commit box, and the commit
/// graph. `AppState::refresh_git_panel` repopulates it from the model.
fn build_git_pane(state: &Rc<RefCell<AppState>>, ui: &UiHandles) -> gtk4::Widget {
    let lang = state.borrow().language;
    let stack = gtk4::Stack::new();
    stack.set_vexpand(true);
    a11y(&stack, "pitex.git", "git.integration");
    ui.git_stack.replace(Some(stack.clone()));

    // ── Repository page ─────────────────────────────────────────────────
    let repo = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
    let header = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
    header.set_margin_start(8);
    header.set_margin_end(8);
    header.set_margin_top(6);
    header.set_margin_bottom(6);

    let repo_name = gtk4::Label::new(None);
    repo_name.add_css_class("heading");
    ui.git_repo_name.replace(Some(repo_name.clone()));
    header.append(&repo_name);

    // Branch picker + new-branch — the VSCode branch chip.
    let branch_model = gtk4::StringList::new(&[]);
    let branch_dd = gtk4::DropDown::new(Some(branch_model.clone()), gtk4::Expression::NONE);
    a11y(&branch_dd, "pitex.git.branch", "git.branch");
    compat::initial_tooltip(&branch_dd, &tr(lang, "git.branch"));
    {
        let state = state.clone();
        branch_dd.connect_selected_notify(move |dd| {
            let Ok(mut s) = state.try_borrow_mut() else {
                return;
            };
            if s.git_branch_updating.get() {
                return;
            }
            let Some(branch) = dd
                .selected_item()
                .and_then(|o| o.downcast::<gtk4::StringObject>().ok())
                .map(|o| o.string().to_string())
            else {
                return;
            };
            let current = s
                .model
                .git_status
                .as_ref()
                .map(|g| g.branch.clone())
                .unwrap_or_default();
            if !branch.is_empty() && branch != current {
                s.git_switch(&branch);
            }
        });
    }
    ui.git_branch_model.replace(Some(branch_model));
    ui.git_branch_dropdown.replace(Some(branch_dd.clone()));
    header.append(&branch_dd);

    let new_branch = gtk4::Button::from_icon_name("list-add-symbolic");
    compat::initial_tooltip(&new_branch, &tr(lang, "git.branch_new"));
    a11y(&new_branch, "pitex.git.branchNew", "git.branch_new");
    {
        let state = state.clone();
        new_branch.connect_clicked(move |_| with_state_mut(&state, |s| s.git_new_branch_dialog(None)));
    }
    header.append(&new_branch);

    let ahead_behind = gtk4::Label::new(None);
    ahead_behind.add_css_class("caption");
    ahead_behind.add_css_class("dim-label");
    ahead_behind.set_visible(false);
    ui.git_ahead_behind.replace(Some(ahead_behind.clone()));
    header.append(&ahead_behind);

    let spacer = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
    spacer.set_hexpand(true);
    header.append(&spacer);

    let busy = gtk4::Spinner::new();
    busy.set_visible(false);
    ui.git_busy_spinner.replace(Some(busy.clone()));
    header.append(&busy);

    let pull = git_tool_button(lang, "go-down-symbolic", "git.pull", state, git_pull);
    a11y(&pull, "pitex.git.pull", "git.pull");
    header.append(&pull);
    let push = git_tool_button(lang, "go-up-symbolic", "git.push", state, git_push);
    a11y(&push, "pitex.git.push", "git.push");
    header.append(&push);
    let sync = git_tool_button(lang, "emblem-synchronizing-symbolic", "git.sync", state, git_sync);
    a11y(&sync, "pitex.git.sync", "git.sync");
    header.append(&sync);
    let stash_btn = gtk4::MenuButton::new();
    stash_btn.set_icon_name("folder-download-symbolic");
    stash_btn.add_css_class("flat");
    compat::initial_tooltip(&stash_btn, &tr(lang, "git.stash"));
    a11y(&stash_btn, "pitex.git.stash", "git.stash");
    let stash_box = gtk4::Box::new(gtk4::Orientation::Vertical, 4);
    stash_box.set_margin_top(6);
    stash_box.set_margin_bottom(6);
    stash_box.set_margin_start(6);
    stash_box.set_margin_end(6);
    let stash_popover = gtk4::Popover::new();
    stash_popover.set_child(Some(&stash_box));
    stash_btn.set_popover(Some(&stash_popover));
    ui.git_stash_box.replace(Some(stash_box));
    ui.git_stash_popover.replace(Some(stash_popover));
    header.append(&stash_btn);
    let refresh = git_tool_button(lang, "view-refresh-symbolic", "git.refresh", state, git_refresh);
    a11y(&refresh, "pitex.git.refresh", "git.refresh");
    header.append(&refresh);
    repo.append(&header);

    let error = gtk4::Label::new(None);
    error.add_css_class("caption");
    error.add_css_class("error");
    error.set_xalign(0.0);
    error.set_wrap(true);
    error.set_margin_start(8);
    error.set_margin_end(8);
    error.set_visible(false);
    ui.git_error_label.replace(Some(error.clone()));
    repo.append(&error);
    repo.append(&gtk4::Separator::new(gtk4::Orientation::Horizontal));

    // Content: changes column | graph column — a draggable Paned like the
    // macOS HSplitView (`set_position` seeds the old fixed 340).
    let content = gtk4::Paned::new(gtk4::Orientation::Horizontal);
    content.set_vexpand(true);
    content.set_wide_handle(true);
    content.set_position(340);
    content.set_shrink_start_child(false);
    content.set_shrink_end_child(false);

    let left = gtk4::Box::new(gtk4::Orientation::Vertical, 4);
    left.set_width_request(240);
    left.set_margin_start(8);
    left.set_margin_end(8);
    left.set_margin_bottom(8);
    let changes_scroll = gtk4::ScrolledWindow::new();
    changes_scroll.set_vexpand(true);
    let changes_model = crate::git_list::GitList::new();
    let selection = gtk4::NoSelection::new(Some(changes_model.clone()));
    let factory = gtk4::SignalListItemFactory::new();
    let state_for_bind = state.clone();
    factory.connect_bind(move |_, object| {
        use crate::git_list::Row;
        let item = object.downcast_ref::<gtk4::ListItem>().unwrap();
        let row = item.item().unwrap().downcast::<gtk4::glib::BoxedAnyObject>().unwrap();
        let row = row.borrow::<Row>();
        item.set_selectable(false);
        item.set_activatable(matches!(*row, Row::Change(_)));
        let child: gtk4::Widget = match &*row {
            Row::Empty => {
                let label = gtk4::Label::new(Some(&tr(lang, "git.no_changes")));
                label.add_css_class("dim-label");
                label.set_margin_top(12);
                label.upcast()
            }
            Row::Section { staged, count } => git_section_row(
                &tr(lang, if *staged { "git.staged" } else { "git.changes" }), *count,
                if *staged { "list-remove-symbolic" } else { "list-add-symbolic" },
                &tr(lang, if *staged { "git.unstage_all" } else { "git.stage_all" }),
                if *staged { AppState::git_unstage_all } else { AppState::git_stage_all },
            ).upcast(),
            Row::Change(change) => {
                let openable = state_for_bind
                    .try_borrow()
                    .ok()
                    .is_some_and(|s| s.model.git_change_openable_path(change).is_some());
                git_change_row_with_openable(change, lang, openable).upcast()
            }
        };
        item.set_child(Some(&child));
    });
    factory.connect_unbind(|_, object| {
        object.downcast_ref::<gtk4::ListItem>().unwrap().set_child(None::<&gtk4::Widget>);
    });
    let changes_list = gtk4::ListView::new(Some(selection), Some(factory));
    changes_list.set_single_click_activate(true);
    changes_list.add_css_class("boxed-list");
    a11y(&changes_list, "pitex.git.changes", "git.changes");
    {
        let state = state.clone();
        let model = changes_model.clone();
        changes_list.connect_activate(move |_, position| {
            if let Some(crate::git_list::Row::Change(change)) = model.row(position) {
                with_state_mut(&state, move |s| s.git_open_working_diff(&change));
            }
        });
    }
    changes_scroll.set_child(Some(&changes_list));
    ui.git_changes_list.replace(Some(changes_list.clone()));
    ui.git_changes_model.replace(Some(changes_model));
    left.append(&changes_scroll);

    // Commit box — TextView (⌃Enter commits) + suggested-action button.
    let commit_box = gtk4::Box::new(gtk4::Orientation::Vertical, 6);
    let commit_scroll = gtk4::ScrolledWindow::new();
    commit_scroll.set_height_request(52);
    commit_scroll.set_propagate_natural_height(true);
    let commit_view = gtk4::TextView::new();
    commit_view.set_wrap_mode(gtk4::WrapMode::Word);
    commit_view.set_top_margin(4);
    commit_view.set_bottom_margin(4);
    commit_view.set_left_margin(6);
    commit_view.set_right_margin(6);
    commit_scroll.set_child(Some(&commit_view));
    commit_scroll.add_css_class("card");
    commit_box.append(&commit_scroll);
    {
        // Buffer → `gitCommitMessage`.
        let state = state.clone();
        commit_view.buffer().connect_changed(move |b| {
            let Ok(mut s) = state.try_borrow_mut() else {
                return;
            };
            s.model.set_git_commit_message(
                b.text(&b.start_iter(), &b.end_iter(), false).to_string(),
            );
            s.refresh_git_commit_button();
        });
    }
    {
        // ⌃Enter commits — capture on the ancestor so it lands before the
        // view inserts a newline.
        let keyctl = gtk4::EventControllerKey::new();
        keyctl.set_propagation_phase(gtk4::PropagationPhase::Capture);
        let view = commit_view.clone();
        keyctl.connect_key_pressed(move |_, key, _, mods| {
            if key == gtk4::gdk::Key::Return
                && mods.contains(gtk4::gdk::ModifierType::CONTROL_MASK)
                && view.has_focus()
            {
                with_app_state_mut(|st| st.git_commit());
                return gtk4::glib::Propagation::Stop;
            }
            gtk4::glib::Propagation::Proceed
        });
        commit_box.add_controller(keyctl);
    }
    ui.git_commit_view.replace(Some(commit_view));

    // Commit | Suggest — the right half asks Pitex Agent to draft the
    // message into the box; Commit still requires a message.
    let commit_row = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
    let commit_button = gtk4::Button::with_label(&tr(lang, "git.commit"));
    commit_button.add_css_class("suggested-action");
    commit_button.set_hexpand(true);
    a11y(&commit_button, "pitex.git.commit", "git.commit");
    {
        let state = state.clone();
        commit_button.connect_clicked(move |_| with_state_mut(&state, |s| s.git_commit()));
    }
    ui.git_commit_button.replace(Some(commit_button.clone()));
    commit_row.append(&commit_button);
    let suggest_button = gtk4::Button::with_label(&tr(lang, "git.suggest"));
    suggest_button.set_hexpand(true);
    compat::initial_tooltip(&suggest_button, &tr(lang, "git.suggest_help"));
    a11y(&suggest_button, "pitex.git.suggest", "git.suggest");
    {
        let state = state.clone();
        suggest_button.connect_clicked(move |_| with_state_mut(&state, |s| s.git_suggest_message()));
    }
    ui.git_suggest_button.replace(Some(suggest_button.clone()));
    commit_row.append(&suggest_button);
    commit_box.append(&commit_row);
    left.append(&commit_box);
    content.set_start_child(Some(&left));

    let right = gtk4::Box::new(gtk4::Orientation::Vertical, 4);
    right.set_hexpand(true);
    right.set_margin_start(8);
    right.set_margin_end(8);
    right.set_margin_top(4);
    let graph_title = gtk4::Label::new(Some(&tr(lang, "git.graph")));
    graph_title.add_css_class("caption");
    graph_title.add_css_class("heading");
    graph_title.set_xalign(0.0);
    right.append(&graph_title);
    let graph_scroll = gtk4::ScrolledWindow::new();
    graph_scroll.set_vexpand(true);
    let graph_list = gtk4::ListBox::new();
    graph_list.set_selection_mode(gtk4::SelectionMode::None);
    a11y(&graph_list, "pitex.git.graph", "git.graph");
    {
        // `toggleGitCommit` — activation expands/collapses the file list.
        let state = state.clone();
        graph_list.connect_row_activated(move |_, row| {
            let name = row.widget_name();
            let hash = name.strip_prefix("pitex.git.commit.").unwrap_or(&name).to_string();
            with_state_mut(&state, move |s| {
                let Some(commit) = s
                    .model
                    .git_commits
                    .iter()
                    .find(|c| c.hash == hash)
                    .cloned()
                else {
                    return;
                };
                s.git_toggle_commit(&commit);
                s.refresh_git_panel();
            });
        });
    }
    graph_scroll.set_child(Some(&graph_list));
    ui.git_graph_list.replace(Some(graph_list.clone()));
    right.append(&graph_scroll);
    content.set_end_child(Some(&right));

    repo.append(&content);
    stack.add_named(&repo, Some("repo"));

    // ── Empty page ──────────────────────────────────────────────────────
    let empty = adw::StatusPage::new();
    empty.set_title(&tr(lang, "git.no_repo"));
    empty.set_icon_name(Some("folder-symbolic"));
    let empty_box = gtk4::Box::new(gtk4::Orientation::Vertical, 8);
    let init = gtk4::Button::with_label(&tr(lang, "git.init"));
    init.add_css_class("suggested-action");
    init.set_halign(gtk4::Align::Center);
    a11y(&init, "pitex.git.init", "git.init");
    {
        let state = state.clone();
        init.connect_clicked(move |_| with_state_mut(&state, |s| s.git_init()));
    }
    empty_box.append(&init);
    ui.git_init_button.replace(Some(init));
    // `git_error` mirrored from the repo page — an unreachable device
    // reports its SSH failure here rather than looking like "not a repo".
    let empty_error = gtk4::Label::new(None);
    empty_error.add_css_class("caption");
    empty_error.add_css_class("error");
    empty_error.set_wrap(true);
    empty_error.set_justify(gtk4::Justification::Center);
    empty_error.set_visible(false);
    ui.git_empty_error_label.replace(Some(empty_error.clone()));
    empty_box.append(&empty_error);
    empty.set_child(Some(&empty_box));
    stack.add_named(&empty, Some("empty"));
    ui.git_empty_page.replace(Some(empty));
    stack.set_visible_child_name("empty");
    stack.upcast()
}

fn git_refresh(s: &mut AppState) {
    s.refresh_git();
}
fn git_pull(s: &mut AppState) {
    s.git_pull();
}
fn git_push(s: &mut AppState) {
    s.git_push();
}
fn git_sync(s: &mut AppState) {
    s.git_sync();
}

fn git_tool_button(
    lang: &str,
    icon: &str,
    tip: &str,
    state: &Rc<RefCell<AppState>>,
    action: fn(&mut AppState),
) -> gtk4::Button {
    let button = gtk4::Button::from_icon_name(icon);
    compat::initial_tooltip(&button, &tr(lang, tip));
    let state = state.clone();
    button.connect_clicked(move |_| with_state_mut(&state, action));
    button
}

/// Section header row inside the changes list — `git.staged`/`git.changes`
/// label, count, and the stage-all/unstage-all action.
pub(crate) fn git_section_row(
    title: &str,
    count: usize,
    icon: &str,
    tip: &str,
    action: fn(&mut AppState),
) -> gtk4::Box {
    let hbox = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
    hbox.set_margin_start(8);
    hbox.set_margin_end(8);
    hbox.set_margin_top(4);
    hbox.set_margin_bottom(4);
    let label = gtk4::Label::new(Some(&format!("{title} ({count})")));
    label.add_css_class("caption");
    label.add_css_class("heading");
    label.set_xalign(0.0);
    label.set_hexpand(true);
    hbox.append(&label);
    let button = gtk4::Button::from_icon_name(icon);
    compat::initial_tooltip(&button, tip);
    button.add_css_class("flat");
    button.connect_clicked(move |_| with_app_state_mut(action));
    hbox.append(&button);
    hbox
}

/// One `GitChange` row — badge letter, file name, path, and the
/// open-file + stage/unstage + discard actions (row activation opens
/// the working-tree diff).
#[allow(dead_code)]
pub(crate) fn git_change_row(change: &GitChange, lang: &str) -> gtk4::Box {
    git_change_row_with_openable(change, lang, true)
}

fn git_change_row_with_openable(change: &GitChange, lang: &str, openable: bool) -> gtk4::Box {
    let hbox = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
    hbox.set_margin_start(8);
    hbox.set_margin_end(8);
    hbox.set_margin_top(2);
    hbox.set_margin_bottom(2);
    hbox.set_widget_name(&format!(
        "gitc:{}:{}",
        if change.staged { "s" } else { "u" },
        change.path
    ));

    let badge = gtk4::Label::new(Some(change.kind.badge()));
    badge.add_css_class("caption");
    badge.add_css_class("monospace");
    badge.add_css_class(match change.kind {
        GitChangeKind::Modified | GitChangeKind::TypeChanged => "warning",
        GitChangeKind::Added | GitChangeKind::Untracked => "success",
        GitChangeKind::Deleted | GitChangeKind::Conflicted => "error",
        GitChangeKind::Renamed | GitChangeKind::Copied => "accent",
    });
    hbox.append(&badge);

    let name = change
        .path
        .rsplit('/')
        .next()
        .unwrap_or(&change.path)
        .to_string();
    let name_label = gtk4::Label::new(Some(&name));
    name_label.set_ellipsize(gtk4::pango::EllipsizeMode::End);
    hbox.append(&name_label);
    if let Some(dir) = change.path.rsplit_once('/').map(|(d, _)| d) {
        let dir_label = gtk4::Label::new(Some(dir));
        dir_label.add_css_class("caption");
        dir_label.add_css_class("dim-label");
        dir_label.set_ellipsize(gtk4::pango::EllipsizeMode::Start);
        dir_label.set_hexpand(true);
        dir_label.set_xalign(0.0);
        hbox.append(&dir_label);
    } else {
        let spacer = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
        spacer.set_hexpand(true);
        hbox.append(&spacer);
    }

    let change = change.clone();
    // Cloned before the toggle closure moves `change` — discard renders last.
    let discard_change = change.clone();
    if openable {
        // ↗ opens the file itself — row activation shows its diff.
        let change = change.clone();
        let open = gtk4::Button::from_icon_name("document-open-symbolic");
        compat::initial_tooltip(&open, &tr(lang, "git.open_file"));
        open.add_css_class("flat");
        open.connect_clicked(move |_| {
            let change = change.clone();
            with_app_state_mut(move |st| st.git_open_change(&change));
        });
        hbox.append(&open);
    }
    if change.kind == GitChangeKind::Conflicted {
        for (ours, key) in [(true, "git.resolve_ours"), (false, "git.resolve_theirs")] {
            let change = change.clone();
            let btn = gtk4::Button::with_label(&tr(lang, key));
            btn.add_css_class("flat");
            btn.add_css_class("caption");
            btn.connect_clicked(move |_| {
                let change = change.clone();
                with_app_state_mut(move |st| st.git_resolve_conflict(&change, ours, None));
            });
            hbox.append(&btn);
        }
    }
    {
        let toggle = gtk4::Button::from_icon_name(if change.staged {
            "list-remove-symbolic"
        } else {
            "list-add-symbolic"
        });
        compat::initial_tooltip(&toggle, &tr(
            lang,
            if change.staged {
                "git.unstage"
            } else {
                "git.stage"
            },
        ));
        toggle.add_css_class("flat");
        toggle.connect_clicked(move |_| {
            let change = change.clone();
            with_app_state_mut(move |st| {
                if change.staged {
                    st.git_unstage(&change);
                } else {
                    st.git_stage(&change);
                }
            });
        });
        hbox.append(&toggle);
    }
    {
        let change = discard_change;
        let discard = gtk4::Button::from_icon_name("user-trash-symbolic");
        compat::initial_tooltip(&discard, &tr(lang, "git.discard"));
        discard.add_css_class("flat");
        discard.connect_clicked(move |_| {
            let change = change.clone();
            with_app_state_mut(move |st| {
                st.git_pending_discard = Some(change);
                st.git_discard_dialog();
            });
        });
        hbox.append(&discard);
    }
    hbox
}

/// One `GitCommit` row — disclosure chevron, lane dot + connector,
/// subject, ref chips, and the author · date · hash subtitle. Activation
/// toggles the changed-files list (VSCode/GitLens-style expansion).
const GIT_COMMIT_SUBTITLE: &str = "pitex.git.commit.subtitle";

fn git_commit_subtitle(commit: &GitCommit) -> String {
    format!(
        "{} · {} · {}",
        commit.author,
        git_core::relative_age(commit.committed_at, gtk4::glib::real_time() / 1_000_000),
        commit.hash
    )
}

/// R9L-09: brings a row's commit age up to date in place, so a minute tick
/// keeps the row (and a context menu open on it).
pub(crate) fn refresh_git_commit_age(row: &gtk4::Widget, commit: &GitCommit) {
    fn find(widget: &gtk4::Widget) -> Option<gtk4::Label> {
        if widget.widget_name() == GIT_COMMIT_SUBTITLE {
            return widget.clone().downcast().ok();
        }
        let mut child = widget.first_child();
        while let Some(current) = child {
            if let Some(found) = find(&current) {
                return Some(found);
            }
            child = current.next_sibling();
        }
        None
    }
    if let Some(label) = find(row) {
        label.set_text(&git_commit_subtitle(commit));
    }
}

pub(crate) fn git_commit_row(
    commit: &GitCommit,
    expanded: bool,
    files: Option<&[git_core::GitCommitFile]>,
    busy: bool,
    lang: &'static str,
) -> gtk4::ListBoxRow {
    let row = gtk4::ListBoxRow::new();
    row.set_activatable(true);
    row.set_selectable(false);
    row.set_widget_name(&format!("pitex.git.commit.{}", commit.hash));
    let outer = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
    let hbox = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
    hbox.set_margin_start(8);
    hbox.set_margin_end(8);
    hbox.set_margin_top(2);
    hbox.set_margin_bottom(2);

    let chevron = gtk4::Image::from_icon_name(if expanded {
        "pan-down-symbolic"
    } else {
        "pan-end-symbolic"
    });
    chevron.add_css_class("dim-label");
    chevron.set_valign(gtk4::Align::Start);
    chevron.set_margin_top(4);
    hbox.append(&chevron);

    let lane = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
    let dot = gtk4::Label::new(Some("●"));
    if commit.is_head {
        dot.add_css_class("accent");
    } else {
        dot.add_css_class("dim-label");
    }
    lane.append(&dot);
    let line = gtk4::Separator::new(gtk4::Orientation::Vertical);
    line.set_vexpand(true);
    line.set_opacity(0.3);
    lane.append(&line);
    hbox.append(&lane);

    let vbox = gtk4::Box::new(gtk4::Orientation::Vertical, 2);
    let title = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
    let subject = gtk4::Label::new(Some(&commit.subject));
    subject.set_ellipsize(gtk4::pango::EllipsizeMode::End);
    subject.set_xalign(0.0);
    title.append(&subject);
    for r in &commit.refs {
        let chip = gtk4::Label::new(Some(&format!("[{}]", r.replace("tag: ", ""))));
        chip.add_css_class("caption");
        chip.add_css_class("accent");
        title.append(&chip);
    }
    vbox.append(&title);
    let subtitle = gtk4::Label::new(Some(&git_commit_subtitle(commit)));
    subtitle.set_widget_name(GIT_COMMIT_SUBTITLE);
    subtitle.add_css_class("caption");
    subtitle.add_css_class("dim-label");
    subtitle.set_xalign(0.0);
    vbox.append(&subtitle);
    vbox.set_hexpand(true);
    hbox.append(&vbox);
    outer.append(&hbox);

    // Changed files under an expanded commit — each opens the diff.
    if expanded {
        let file_list = gtk4::Box::new(gtk4::Orientation::Vertical, 2);
        file_list.set_margin_start(28);
        file_list.set_margin_top(2);
        file_list.set_margin_bottom(2);
        if busy {
            let spinner = gtk4::Spinner::new();
            spinner.set_halign(gtk4::Align::Start);
            spinner.start();
            file_list.append(&spinner);
        } else {
            for file in files.unwrap_or(&[]) {
                file_list.append(&commit_file_row(commit, file, lang));
            }
        }
        outer.append(&file_list);
    }

    row.set_child(Some(&outer));
    attach_commit_menu(&row, commit, lang);
    row
}

/// A file under an expanded commit — badge + name + dim directory;
/// clicking opens the side-by-side diff (`pitex.git.commitFile`).
fn commit_file_row(
    commit: &GitCommit,
    file: &git_core::GitCommitFile,
    lang: &'static str,
) -> gtk4::Button {
    let button = gtk4::Button::new();
    button.add_css_class("flat");
    button.set_widget_name("pitex.git.commitFile");
    compat::initial_tooltip(&button, &tr(lang, "git.open_diff"));
    let hbox = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
    let badge = gtk4::Label::new(Some(file.kind.badge()));
    badge.add_css_class("monospace");
    badge.add_css_class("caption");
    badge.add_css_class(match file.kind {
        git_core::GitChangeKind::Modified | git_core::GitChangeKind::TypeChanged => "warning",
        git_core::GitChangeKind::Added | git_core::GitChangeKind::Untracked => "success",
        git_core::GitChangeKind::Deleted | git_core::GitChangeKind::Conflicted => "error",
        git_core::GitChangeKind::Renamed | git_core::GitChangeKind::Copied => "accent",
    });
    badge.set_width_chars(2);
    hbox.append(&badge);
    let name = file.path.rsplit('/').next().unwrap_or(&file.path).to_string();
    let name_label = gtk4::Label::new(Some(&name));
    name_label.set_ellipsize(gtk4::pango::EllipsizeMode::End);
    name_label.set_xalign(0.0);
    hbox.append(&name_label);
    if let Some(dir) = file.path.rsplit_once('/').map(|(d, _)| d) {
        let dir_label = gtk4::Label::new(Some(dir));
        dir_label.add_css_class("caption");
        dir_label.add_css_class("dim-label");
        dir_label.set_ellipsize(gtk4::pango::EllipsizeMode::Start);
        dir_label.set_xalign(0.0);
        hbox.append(&dir_label);
    }
    button.set_child(Some(&hbox));
    {
        let commit = commit.clone();
        let file = file.clone();
        button.connect_clicked(move |_| {
            let (commit, file) = (commit.clone(), file.clone());
            with_app_state_mut(move |st| st.git_open_commit_diff(&commit, file));
        });
    }
    button
}

/// Right-click popover on a graph row — VSCode's commit context menu:
/// Open Changes, Copy Commit Hash, Copy Commit Message, New Branch.
fn attach_commit_menu(row: &gtk4::ListBoxRow, commit: &GitCommit, lang: &'static str) {
    let click = gtk4::GestureClick::new();
    click.set_button(gtk4::gdk::BUTTON_SECONDARY);
    let commit = commit.clone();
    click.connect_pressed(move |gesture, _n, x, y| {
        let row = gesture.widget();
        let popover = gtk4::Popover::new();
        let vbox = gtk4::Box::new(gtk4::Orientation::Vertical, 2);
        vbox.set_margin_top(4);
        vbox.set_margin_bottom(4);
        vbox.set_margin_start(4);
        vbox.set_margin_end(4);
        popover.set_child(Some(&vbox));

        let open = gtk4::Button::with_label(&tr(lang, "git.open_changes"));
        open.set_widget_name("pitex.git.commit.openChanges");
        open.set_has_frame(false);
        {
            let commit = commit.clone();
            let popover = popover.clone();
            open.connect_clicked(move |_| {
                popover.popdown();
                let commit = commit.clone();
                with_app_state_mut(move |st| st.git_open_commit_full_diff(&commit));
            });
        }
        vbox.append(&open);

        let latexdiff = gtk4::Button::with_label(&tr(lang, "git.latexdiff"));
        latexdiff.set_widget_name("pitex.git.commit.latexdiff");
        latexdiff.set_has_frame(false);
        compat::initial_tooltip(&latexdiff, &tr(lang, "git.latexdiff_help"));
        {
            let commit = commit.clone();
            let popover = popover.clone();
            latexdiff.connect_clicked(move |_| {
                popover.popdown();
                let commit = commit.clone();
                with_app_state_mut(move |st| st.git_latexdiff(&commit));
            });
        }
        vbox.append(&latexdiff);

        let copy_hash = gtk4::Button::with_label(&tr(lang, "git.copy_hash"));
        copy_hash.set_widget_name("pitex.git.commit.copyHash");
        copy_hash.set_has_frame(false);
        {
            let text = commit.full_hash.clone();
            let popover = popover.clone();
            copy_hash.connect_clicked(move |b| {
                b.clipboard().set_text(&text);
                popover.popdown();
            });
        }
        vbox.append(&copy_hash);

        let copy_message = gtk4::Button::with_label(&tr(lang, "git.copy_message"));
        copy_message.set_widget_name("pitex.git.commit.copyMessage");
        copy_message.set_has_frame(false);
        {
            let text = commit.message.clone();
            let popover = popover.clone();
            copy_message.connect_clicked(move |b| {
                b.clipboard().set_text(&text);
                popover.popdown();
            });
        }
        vbox.append(&copy_message);

        vbox.append(&gtk4::Separator::new(gtk4::Orientation::Horizontal));

        let branch = gtk4::Button::with_label(&tr(lang, "git.branch_new"));
        branch.set_widget_name("pitex.git.commit.newBranch");
        branch.set_has_frame(false);
        {
            let hash = commit.full_hash.clone();
            let popover = popover.clone();
            branch.connect_clicked(move |_| {
                popover.popdown();
                let hash = hash.clone();
                with_app_state_mut(move |st| st.git_new_branch_dialog(Some(hash)));
            });
        }
        vbox.append(&branch);

        popover.set_pointing_to(Some(&gtk4::gdk::Rectangle::new(x as i32, y as i32, 1, 1)));
        popover.set_parent(&row);
        popover.connect_closed(|p| p.unparent());
        popover.popup();
    });
    row.add_controller(click);
}

fn build_log_pane(state: &Rc<RefCell<AppState>>, ui: &UiHandles) -> gtk4::Widget {
    let root = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
    let filter = gtk4::SearchEntry::new();
    filter.set_placeholder_text(Some(&tr(state.borrow().language, "build.log_filter")));
    filter.set_halign(gtk4::Align::End);
    filter.set_margin_top(6);
    filter.set_margin_bottom(6);
    filter.set_margin_end(8);
    a11y(&filter, "pitex.buildLog.filter", "build.log_filter");
    {
        let state = state.clone();
        filter.connect_search_changed(move |_| with_state_mut(&state, |s| s.refresh_build_ui()));
    }
    ui.build_log_filter.replace(Some(filter.clone()));
    root.append(&filter);
    let scroll = gtk4::ScrolledWindow::new();
    scroll.set_vexpand(true);
    let view = gtk4::TextView::new();
    view.set_editable(false);
    view.set_monospace(true);
    view.set_cursor_visible(false);
    view.set_wrap_mode(gtk4::WrapMode::Word);
    a11y(&view, "pitex.buildLog", "build.log");
    scroll.set_child(Some(&view));
    ui.build_log_view.replace(Some(view.clone()));
    view.buffer().set_text(&tr(state.borrow().language, "build.log_empty"));
    root.append(&scroll);
    root.upcast()
}

// ─── Assistant pane ─────────────────────────────────────────────────────────

fn build_assistant_pane(state: &Rc<RefCell<AppState>>, ui: &UiHandles) -> gtk4::Widget {
    let lang = state.borrow().language;
    let root = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
    a11y(&root, "pitex.assistant", "assistant.title");

    // Control row: model picker, reasoning picker, attach toggle, clear.
    let controls = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
    controls.set_margin_start(10);
    controls.set_margin_end(10);
    controls.set_margin_top(6);
    controls.set_margin_bottom(2);
    let model_picker = gtk4::DropDown::from_strings(&[tr(lang, "assistant.model_placeholder").as_str()]);
    model_picker.set_size_request(180, -1);
    // Ellipsized rows: a long "backend · model (id) · provider" title shrinks to fit the
    // pane instead of widening it; the open list still shows whole names.
    let factory = gtk4::SignalListItemFactory::new();
    factory.connect_setup(|_, object| {
        let Some(item) = object.downcast_ref::<gtk4::ListItem>() else { return };
        let label = gtk4::Label::new(None);
        label.set_xalign(0.0);
        label.set_ellipsize(gtk4::pango::EllipsizeMode::End);
        item.set_child(Some(&label));
    });
    factory.connect_bind(|_, object| {
        let Some(item) = object.downcast_ref::<gtk4::ListItem>() else { return };
        let text = item.item().and_downcast::<gtk4::StringObject>().map(|row| row.string());
        if let (Some(label), Some(text)) = (item.child().and_downcast::<gtk4::Label>(), text) {
            label.set_text(&text);
        }
    });
    model_picker.set_factory(Some(&factory));
    a11y(&model_picker, "pitex.assistantModel", "assistant.model");
    {
        let state = state.clone();
        model_picker.connect_selected_notify(move |dd| {
            let Ok(mut s) = state.try_borrow_mut() else { return };
            let index = dd.selected() as usize;
            let lang = s.language;
            let notice = tr(lang, "assistant.switched_backend");
            let crate::app_ui::AppState { agent, store, .. } = &mut *s;
            let Some(agent) = agent.as_mut() else { return };
            let generation = agent.catalog_generation();
            let Some(row_id) = agent.catalog_menu(lang).rows.get(index).map(|row| row.id.clone()) else {
                return;
            };
            agent.apply_catalog(
                &crate::catalog::SelectionIntent::Row(row_id),
                generation,
                store,
                &notice,
            );
        });
    }
    ui.agent_model_picker.replace(Some(model_picker.clone()));
    controls.append(&model_picker);

    let reasoning = gtk4::DropDown::from_strings(&["off"]);
    compat::initial_tooltip(&reasoning, &tr(lang, "assistant.reasoning_help"));
    a11y(&reasoning, "pitex.assistantReasoning", "assistant.reasoning_help");
    {
        let state = state.clone();
        reasoning.connect_selected_notify(move |dd| {
            let Ok(mut s) = state.try_borrow_mut() else { return };
            let Some(agent) = s.agent.as_mut() else { return };
            let level = agent
                .thinking_levels
                .get(dd.selected() as usize)
                .map(|l| l.to_string());
            if let Some(level) = level {
                agent.select_thinking_level(&level);
            }
        });
    }
    ui.agent_reasoning_picker.replace(Some(reasoning.clone()));
    controls.append(&reasoning);

    // Permission mode (Ask before edits / Accept edits / Plan); hidden unless the backend lists modes.
    let mode_picker = gtk4::DropDown::from_strings(&[]);
    mode_picker.set_visible(false);
    compat::initial_tooltip(&mode_picker, &tr(lang, "assistant.mode.help"));
    a11y(&mode_picker, "pitex.assistantMode", "assistant.mode.help");
    {
        let state = state.clone();
        mode_picker.connect_selected_notify(move |dd| {
            // Fails while refresh_assistant fills the list, so only user picks get here.
            let Ok(mut s) = state.try_borrow_mut() else { return };
            let Some(agent) = s.agent.as_mut() else { return };
            let id = agent.mode.as_ref().and_then(|mode| mode.options.get(dd.selected() as usize)).map(|(id, _)| id.clone());
            if let Some(id) = id {
                agent.select_mode(&id);
            }
        });
    }
    ui.agent_mode_picker.replace(Some(mode_picker.clone()));

    let attach_label = gtk4::Label::new(Some(&tr(lang, "assistant.attach_document")));
    // Shrinks before the pane outgrows a narrow window.
    attach_label.set_ellipsize(gtk4::pango::EllipsizeMode::End);
    // The full text when the label is cut short.
    attach_label.set_tooltip_text(Some(&tr(lang, "assistant.attach_document")));
    controls.append(&attach_label);
    let attach_toggle = gtk4::Switch::new();
    attach_toggle.set_valign(gtk4::Align::Center);
    attach_toggle.set_tooltip_text(Some(&tr(lang, "assistant.attach_document")));
    a11y(&attach_toggle, "pitex.assistantContext", "assistant.attach_document");
    {
        let state = state.clone();
        attach_toggle.connect_state_set(move |_, on| {
            let Ok(mut s) = state.try_borrow_mut() else {
                return gtk4::glib::Propagation::Proceed;
            };
            let crate::app_ui::AppState { agent, store, .. } = &mut *s;
            if let Some(agent) = agent.as_mut() {
                agent.set_attach_active_document(store, on);
            }
            gtk4::glib::Propagation::Proceed
        });
    }
    ui.agent_attach_toggle.replace(Some(attach_toggle.clone()));
    controls.append(&attach_toggle);

    let clear = gtk4::Button::from_icon_name("user-trash-symbolic");
    compat::initial_tooltip(&clear, &tr(lang, "assistant.clear"));
    a11y(&clear, "pitex.agent.newSession", "assistant.clear");
    {
        let state = state.clone();
        clear.connect_clicked(move |_| with_state_mut(&state, |s| {
            if let Some(agent) = s.agent.as_mut() {
                agent.new_session();
            }
            s.refresh_assistant();
        }));
    }
    controls.append(&clear);

    // Past conversations of this project; `/resume` opens it too.
    let history = gtk4::Button::from_icon_name("document-open-recent-symbolic");
    compat::initial_tooltip(&history, &tr(lang, "assistant.history"));
    {
        let state = state.clone();
        // The popover opens from `refresh_assistant` once the list is fresh.
        history.connect_clicked(move |_| with_state_mut(&state, |s| {
            let Some(agent) = s.agent.as_mut() else { return };
            agent.open_history();
            s.refresh_assistant();
        }));
    }
    ui.agent_history_button.replace(Some(history.clone()));
    controls.append(&history);
    root.append(&controls);

    // Why an enabled backend lists no models; selectable to copy a command.
    let catalog_notes = gtk4::Label::new(None);
    catalog_notes.set_xalign(0.0);
    catalog_notes.set_wrap(true);
    catalog_notes.set_selectable(true);
    catalog_notes.set_margin_start(10);
    catalog_notes.set_margin_end(10);
    catalog_notes.add_css_class("dim-label");
    catalog_notes.add_css_class("caption");
    catalog_notes.set_visible(false);
    a11y(&catalog_notes, "pitex.assistant.catalogNotes", "assistant.model");
    ui.agent_catalog_notes.replace(Some(catalog_notes.clone()));
    root.append(&catalog_notes);

    // Transcript.
    let scroll = gtk4::ScrolledWindow::new();
    scroll.set_vexpand(true);
    scroll.set_propagate_natural_height(true);
    let transcript = gtk4::Box::new(gtk4::Orientation::Vertical, 10);
    transcript.set_margin_start(10);
    transcript.set_margin_end(10);
    transcript.set_margin_top(6);
    a11y(&transcript, "pitex.ai", "assistant.title");
    scroll.set_child(Some(&transcript));
    ui.transcript_box.replace(Some(transcript.clone()));
    ui.transcript_scroll.replace(Some(scroll.clone()));
    // Follow new content only while the view is at the bottom (`ScrollPin`).
    let adj = scroll.vadjustment();
    adj.connect_value_changed(|adj| {
        UI.with(|ui| {
            let mut pin = ui.transcript_pin.get();
            pin.scrolled(adj.value(), adj.page_size(), adj.upper());
            ui.transcript_pin.set(pin);
            if let Some(button) = ui.agent_jump_button.borrow().as_ref() {
                button.set_visible(pin.unseen);
            }
        });
    });
    adj.connect_changed(|adj| {
        UI.with(|ui| {
            let grew = adj.upper() > ui.transcript_upper.replace(adj.upper()) && ui.transcript_fresh.take();
            let mut pin = ui.transcript_pin.get();
            let follow = if grew { pin.content_added() } else { pin.pinned };
            ui.transcript_pin.set(pin);
            if follow {
                // `changed` fires inside the viewport's allocation, where a new value is not
                // drawn until the next layout; move it after this frame's layout instead.
                let adj = adj.clone();
                gtk4::glib::idle_add_local_once(move || adj.set_value(adj.upper() - adj.page_size()));
            }
            if let Some(button) = ui.agent_jump_button.borrow().as_ref() {
                button.set_visible(pin.unseen);
            }
        });
    });
    let jump = gtk4::Button::with_label(&tr(lang, "assistant.jump_latest"));
    jump.set_halign(gtk4::Align::Center);
    jump.set_valign(gtk4::Align::End);
    jump.set_margin_bottom(8);
    jump.add_css_class("pill");
    jump.add_css_class("osd");
    jump.set_visible(false);
    a11y(&jump, "pitex.assistant.jumpLatest", "assistant.jump_latest");
    jump.connect_clicked(|button| {
        button.set_visible(false);
        UI.with(|ui| {
            let mut pin = ui.transcript_pin.get();
            pin.jump();
            ui.transcript_pin.set(pin);
            if let Some(scroll) = ui.transcript_scroll.borrow().as_ref() {
                let adj = scroll.vadjustment();
                adj.set_value(adj.upper() - adj.page_size());
            }
        });
    });
    ui.agent_jump_button.replace(Some(jump.clone()));
    let transcript_overlay = gtk4::Overlay::new();
    transcript_overlay.set_vexpand(true);
    transcript_overlay.set_child(Some(&scroll));
    transcript_overlay.add_overlay(&jump);
    root.append(&transcript_overlay);

    let status = gtk4::Label::new(None);
    status.set_xalign(0.0);
    status.set_wrap(true);
    status.set_margin_start(10);
    status.set_margin_end(10);
    status.add_css_class("dim-label");
    a11y(&status, "pitex.assistant.status", "assistant.title");
    ui.agent_status_label.replace(Some(status.clone()));
    root.append(&status);

    // Selection attachment chip.
    let chip = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
    chip.set_margin_start(10);
    chip.set_margin_end(10);
    chip.set_margin_bottom(4);
    chip.set_visible(false);
    chip.add_css_class("card");
    let chip_label = gtk4::Label::new(None);
    chip_label.set_ellipsize(gtk4::pango::EllipsizeMode::Middle);
    chip_label.set_hexpand(true);
    chip_label.set_xalign(0.0);
    let chip_close = gtk4::Button::from_icon_name("window-close-symbolic");
    chip_close.add_css_class("flat");
    a11y(&chip_close, "pitex.assistant.selectionRemove", "assistant.selection_remove");
    {
        let state = state.clone();
        chip_close.connect_clicked(move |_| with_state_mut(&state, |s| {
            if let Some(agent) = s.agent.as_mut() {
                agent.clear_selection_attachment();
            }
            s.refresh_selection_chip();
        }));
    }
    chip.append(&chip_label);
    chip.append(&chip_close);
    a11y(&chip, "pitex.assistant.selection", "assistant.title");
    ui.selection_chip.replace(Some(chip.clone()));
    ui.selection_chip_label.replace(Some(chip_label.clone()));
    root.append(&chip);

    // CLI approval card (tool, question, or plan). Hidden until a request arrives;
    // `refresh_assistant` builds its contents.
    let approval = gtk4::Box::new(gtk4::Orientation::Vertical, 4);
    approval.set_margin_start(10);
    approval.set_margin_end(10);
    approval.set_margin_bottom(4);
    approval.set_visible(false);
    approval.add_css_class("card");
    ui.agent_approval_box.replace(Some(approval.clone()));
    root.append(&approval);

    // The agent's todo list, pinned while the chat has one; `refresh_assistant` fills it.
    let todos = gtk4::Expander::new(None);
    todos.set_margin_start(10);
    todos.set_margin_end(10);
    todos.set_margin_bottom(4);
    todos.set_visible(false);
    todos.add_css_class("card");
    todos.add_css_class("pitex-todos");
    a11y(&todos, "pitex.assistant.todos", "assistant.todo.title");
    ui.agent_todos.replace(Some(todos.clone()));
    root.append(&todos);

    // Queued messages and attached images sit just above the composer;
    // `refresh_assistant` fills both.
    let queue_box = gtk4::Box::new(gtk4::Orientation::Vertical, 2);
    queue_box.set_margin_start(10);
    queue_box.set_margin_end(10);
    queue_box.set_visible(false);
    queue_box.add_css_class("card");
    queue_box.add_css_class("pitex-queue");
    a11y(&queue_box, "pitex.assistant.queue", "assistant.queue.label");
    ui.agent_queue_box.replace(Some(queue_box.clone()));
    root.append(&queue_box);
    let images_box = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
    images_box.set_margin_start(10);
    images_box.set_margin_end(10);
    images_box.set_margin_top(4);
    images_box.set_visible(false);
    a11y(&images_box, "pitex.assistant.images", "assistant.image.label");
    ui.agent_images_box.replace(Some(images_box.clone()));
    root.append(&images_box);

    // Composer: attach, a 1–8 line text view, permission mode, send/stop.
    let composer = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
    composer.set_margin_start(10);
    composer.set_margin_end(10);
    composer.set_margin_top(6);
    composer.set_margin_bottom(10);
    let attach = gtk4::Button::from_icon_name("mail-attachment-symbolic");
    attach.set_valign(gtk4::Align::End);
    compat::initial_tooltip(&attach, &tr(lang, "assistant.attach_help"));
    a11y(&attach, "pitex.assistant.attach", "assistant.attach_help");
    {
        let state = state.clone();
        attach.connect_clicked(move |b| {
            let state2 = state.clone();
            attach_files_dialog(b, move |paths| with_state_mut(&state2, move |s| s.attach_files_action(paths)));
        });
    }
    ui.agent_attach_button.replace(Some(attach.clone()));
    composer.append(&attach);

    let entry = gtk4::TextView::new();
    entry.set_wrap_mode(gtk4::WrapMode::WordChar);
    entry.set_accepts_tab(false);
    entry.set_top_margin(6);
    entry.set_bottom_margin(6);
    entry.set_left_margin(8);
    entry.set_right_margin(8);
    entry.add_css_class("pitex-conv-font");
    entry.add_css_class("pitex-composer");
    a11y(&entry, "pitex.assistant.message", "assistant.message_placeholder");
    let entry_scroll = gtk4::ScrolledWindow::new();
    // External: wheel and caret still scroll past 8 lines, but a scrollbar's minimum
    // length (46 px) no longer makes the one-line composer two lines tall.
    entry_scroll.set_policy(gtk4::PolicyType::Never, gtk4::PolicyType::External);
    entry_scroll.set_propagate_natural_height(true);
    // shortcut: about 8 lines at the default 13 pt; the cap does not follow ai.fontSize.
    entry_scroll.set_max_content_height(180);
    entry_scroll.set_child(Some(&entry));
    entry_scroll.add_css_class("pitex-composer-frame");
    // While the draft fits under the cap, keep its first line in view as it grows
    // (the view scrolls to the caret before the frame has grown).
    let keep_top = |adj: &gtk4::Adjustment| {
        if adj.upper() <= 180.0 && adj.value() != 0.0 {
            adj.set_value(0.0);
        }
    };
    entry_scroll.vadjustment().connect_changed(keep_top);
    entry_scroll.vadjustment().connect_value_changed(keep_top);
    // TextView has no placeholder: a label over it while the buffer is empty.
    let placeholder = gtk4::Label::new(Some(&tr(lang, "assistant.message_placeholder")));
    placeholder.add_css_class("dim-label");
    placeholder.add_css_class("pitex-conv-font");
    placeholder.set_halign(gtk4::Align::Start);
    placeholder.set_valign(gtk4::Align::Start);
    placeholder.set_margin_start(10);
    placeholder.set_margin_top(7);
    placeholder.set_can_target(false);
    placeholder.set_ellipsize(gtk4::pango::EllipsizeMode::End);
    let overlay = gtk4::Overlay::new();
    overlay.set_hexpand(true);
    overlay.set_child(Some(&entry_scroll));
    overlay.add_overlay(&placeholder);
    {
        let placeholder = placeholder.clone();
        entry.buffer().connect_changed(move |buffer| placeholder.set_visible(buffer.char_count() == 0));
    }
    ui.agent_composer.replace(Some(entry.clone()));
    composer.append(&overlay);
    // Beside the composer, as in Claude Code and Paseo: the header row is already full.
    mode_picker.set_valign(gtk4::Align::End);
    composer.append(&mode_picker);

    // One completion popover for `/` commands (at the start of the draft) and
    // `@` project files (nearest the caret). The caret stays in the composer:
    // its key handler moves the selection.
    let completion_list = gtk4::ListBox::new();
    completion_list.set_selection_mode(gtk4::SelectionMode::Single);
    completion_list.set_can_focus(false);
    let completion_scroll = gtk4::ScrolledWindow::new();
    completion_scroll.set_max_content_height(280);
    completion_scroll.set_min_content_width(420);
    completion_scroll.set_propagate_natural_height(true);
    completion_scroll.set_child(Some(&completion_list));
    let completion = gtk4::Popover::new();
    completion.set_child(Some(&completion_scroll));
    completion.set_position(gtk4::PositionType::Top);
    completion.set_has_arrow(false);
    completion.set_autohide(false);
    completion.set_can_focus(false);
    completion.set_parent(&overlay);
    a11y(&completion_list, "pitex.assistant.completions", "assistant.mention.label");
    {
        // autohide is off so typing keeps the list; leaving the composer, or a click
        // in the transcript (which takes no focus), closes it.
        let popover = completion.clone();
        let focus = gtk4::EventControllerFocus::new();
        focus.connect_leave(move |_| popover.popdown());
        entry.add_controller(focus);
        let popover = completion.clone();
        let click = gtk4::GestureClick::new();
        click.set_propagation_phase(gtk4::PropagationPhase::Capture);
        click.connect_pressed(move |_, _, _, _| popover.popdown());
        scroll.add_controller(click);
    }
    // What each row inserts: the whole draft for a command, or the mention replacement.
    let picks: Rc<RefCell<Vec<CompletionPick>>> = Rc::new(RefCell::new(Vec::new()));
    let apply_pick: Rc<dyn Fn(usize)> = {
        let entry = entry.clone();
        let popover = completion.clone();
        let picks = picks.clone();
        Rc::new(move |index| {
            let Some(pick) = picks.borrow().get(index).cloned() else { return };
            let buffer = entry.buffer();
            let (text, caret) = match pick {
                CompletionPick::Command(name) => {
                    let text = format!("/{name} ");
                    let caret = text.chars().count();
                    (text, caret)
                }
                CompletionPick::Mention(mention, path) => {
                    let text = buffer.text(&buffer.start_iter(), &buffer.end_iter(), false).to_string();
                    crate::composer::apply_mention(&text, &mention, &path)
                }
            };
            popover.popdown();
            buffer.set_text(&text);
            buffer.place_cursor(&buffer.iter_at_offset(caret as i32));
            entry.grab_focus();
        })
    };
    {
        let apply_pick = apply_pick.clone();
        completion_list.connect_row_activated(move |_, row| apply_pick(row.index().max(0) as usize));
    }
    let update_completion: Rc<dyn Fn()> = {
        let state = state.clone();
        let entry = entry.clone();
        let popover = completion.clone();
        let list = completion_list.clone();
        let picks = picks.clone();
        Rc::new(move || {
            let buffer = entry.buffer();
            let text = buffer.text(&buffer.start_iter(), &buffer.end_iter(), false).to_string();
            let caret = buffer.cursor_position().max(0) as usize;
            let Ok(s) = state.try_borrow() else { return };
            let mut rows: Vec<(CompletionPick, String, Option<String>, Option<String>)> = Vec::new();
            if text.starts_with('/') && !text.contains(char::is_whitespace) {
                let prefix = text[1..].to_lowercase();
                if let Some(agent) = s.agent.as_ref() {
                    for command in agent.commands.iter().filter(|c| c.name.to_lowercase().starts_with(&prefix)).take(8) {
                        let suffix = command.argument_hint.clone().filter(|h| !h.is_empty())
                            .or_else(|| Some(command.source.clone()).filter(|s| !s.is_empty()));
                        rows.push((CompletionPick::Command(command.name.clone()), format!("/{}", command.name), command.description.clone(), suffix));
                    }
                }
            } else if let Some(mention) = crate::composer::active_mention(&text, caret) {
                let files = s.mention_files();
                for path in crate::composer::mention_matches(&files, &mention.query, 8) {
                    let name = path.rsplit('/').next().unwrap_or(path).to_string();
                    rows.push((CompletionPick::Mention(mention.clone(), path.clone()), name, Some(path.clone()), None));
                }
            }
            drop(s);
            if rows.is_empty() {
                popover.popdown();
                return;
            }
            while let Some(child) = list.first_child() {
                list.remove(&child);
            }
            *picks.borrow_mut() = rows.iter().map(|row| row.0.clone()).collect();
            for (_, title, subtitle, suffix) in &rows {
                let row = adw::ActionRow::new();
                row.set_title(&gtk4::glib::markup_escape_text(title));
                if let Some(subtitle) = subtitle {
                    row.set_subtitle(&gtk4::glib::markup_escape_text(subtitle));
                }
                if let Some(suffix) = suffix {
                    let label = gtk4::Label::new(Some(suffix));
                    label.set_ellipsize(gtk4::pango::EllipsizeMode::End);
                    label.set_max_width_chars(20);
                    label.add_css_class("dim-label");
                    label.add_css_class("caption");
                    label.set_valign(gtk4::Align::Center);
                    row.add_suffix(&label);
                }
                row.set_activatable(true);
                row.set_can_focus(false);
                row.update_property(&[gtk4::accessible::Property::Label(title)]);
                list.append(&row);
            }
            list.select_row(list.row_at_index(0).as_ref());
            popover.popup();
        })
    };
    {
        let update = update_completion.clone();
        entry.buffer().connect_changed(move |_| update());
    }
    {
        // Moving the caret onto or off an @word opens or closes the list.
        let update = update_completion.clone();
        entry.buffer().connect_notify_local(Some("cursor-position"), move |_, _| update());
    }
    let preedit = Rc::new(std::cell::Cell::new(false));
    {
        let preedit = preedit.clone();
        entry.connect_preedit_changed(move |_, text| preedit.set(!text.is_empty()));
    }
    {
        // Capture phase, before the view inserts a newline. An IME composition
        // keeps its keys, except a Return it has no use for.
        let keys = gtk4::EventControllerKey::new();
        keys.set_propagation_phase(gtk4::PropagationPhase::Capture);
        let state = state.clone();
        let popover = completion.clone();
        let list = completion_list.clone();
        let view = entry.downgrade();
        keys.connect_key_pressed(move |keys, key, _, mods| {
            use gtk4::gdk::Key;
            let enter = matches!(key, Key::Return | Key::KP_Enter | Key::ISO_Enter);
            if preedit.get() {
                if !enter {
                    return gtk4::glib::Propagation::Proceed;
                }
                if view.upgrade().is_some_and(|view| crate::app_ui::input_method_takes(keys, &view)) {
                    return gtk4::glib::Propagation::Stop;
                }
            }
            if popover.is_visible() {
                let selected = list.selected_row().map(|row| row.index()).unwrap_or(-1);
                let count = picks_len(&list);
                match key {
                    Key::Up | Key::Down => {
                        let next = if key == Key::Up { (selected - 1).max(0) } else { (selected + 1).min(count - 1) };
                        list.select_row(list.row_at_index(next).as_ref());
                        return gtk4::glib::Propagation::Stop;
                    }
                    Key::Tab | Key::ISO_Left_Tab => {
                        apply_pick(selected.max(0) as usize);
                        return gtk4::glib::Propagation::Stop;
                    }
                    Key::Escape => {
                        popover.popdown();
                        return gtk4::glib::Propagation::Stop;
                    }
                    _ if enter && !mods.contains(gtk4::gdk::ModifierType::SHIFT_MASK) => {
                        apply_pick(selected.max(0) as usize);
                        return gtk4::glib::Propagation::Stop;
                    }
                    _ => {}
                }
            }
            if !enter || mods.contains(gtk4::gdk::ModifierType::SHIFT_MASK) {
                // Shift+Return falls through: the view inserts a newline.
                return gtk4::glib::Propagation::Proceed;
            }
            let now = mods.intersects(gtk4::gdk::ModifierType::CONTROL_MASK | gtk4::gdk::ModifierType::META_MASK);
            with_state_mut(&state, move |s| s.send_agent_draft(now));
            gtk4::glib::Propagation::Stop
        });
        entry.add_controller(keys);
    }
    {
        // A pasted image becomes a chip; text and files paste as usual.
        let state = state.clone();
        entry.connect_paste_clipboard(move |view| {
            let clipboard = view.clipboard();
            if !should_intercept_composer_image_paste(&clipboard.formats()) {
                return;
            }
            view.stop_signal_emission_by_name("paste-clipboard");
            let state = state.clone();
            clipboard.read_texture_async(gtk4::gio::Cancellable::NONE, move |result| {
                if let Ok(Some(texture)) = result {
                    let bytes = texture.save_to_png_bytes();
                    with_state_mut(&state, move |s| s.attach_image_bytes("pasted.png", "image/png", &bytes));
                }
            });
        });
    }
    {
        // Dropped image files become chips; other files go in as paths.
        let drop = gtk4::DropTarget::new(gtk4::gdk::FileList::static_type(), gtk4::gdk::DragAction::COPY);
        drop.set_types(&[gtk4::gdk::FileList::static_type(), gtk4::gdk::Texture::static_type()]);
        drop.set_propagation_phase(gtk4::PropagationPhase::Capture);
        let state = state.clone();
        drop.connect_drop(move |_, value, _, _| {
            if let Ok(texture) = value.get::<gtk4::gdk::Texture>() {
                let png = texture.save_to_png_bytes();
                with_state_mut(&state, move |s| s.attach_image_bytes("dropped.png", "image/png", &png));
                return true;
            }
            let Ok(files) = value.get::<gtk4::gdk::FileList>() else { return false };
            let paths: Vec<String> = files.files().iter().filter_map(|f| f.path()).map(|p| p.to_string_lossy().into_owned()).collect();
            with_state_mut(&state, move |s| s.attach_files_action(paths));
            true
        });
        composer.add_controller(drop);
    }

    // Context meter: bar and "38% · 76k/200k"; the popover lists tokens and cost.
    // A plain button with its own popover.
    let meter = gtk4::Button::new();
    meter.set_valign(gtk4::Align::End);
    meter.set_has_frame(false);
    meter.set_visible(false);
    let meter_row = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
    let bar = gtk4::LevelBar::for_interval(0.0, 100.0);
    // The band classes color it; the default low/high offsets would fight them.
    for offset in ["low", "high", "full"] {
        bar.remove_offset_value(Some(offset));
    }
    bar.set_size_request(36, 6);
    bar.set_valign(gtk4::Align::Center);
    bar.add_css_class("pitex-meter");
    let usage = gtk4::Label::new(None);
    usage.add_css_class("dim-label");
    usage.add_css_class("caption");
    usage.add_css_class("numeric");
    usage.set_widget_name("pitex.assistant.usage");
    // Fixed width so the composer does not jump as the numbers change.
    usage.set_width_chars(14);
    usage.set_xalign(0.0);
    meter_row.append(&bar);
    meter_row.append(&usage);
    meter.set_child(Some(&meter_row));
    let details = gtk4::Label::new(None);
    details.set_xalign(0.0);
    details.add_css_class("numeric");
    details.set_margin_start(6);
    details.set_margin_end(6);
    details.set_margin_top(4);
    details.set_margin_bottom(4);
    let meter_popover = gtk4::Popover::new();
    meter_popover.set_child(Some(&details));
    meter_popover.set_parent(&meter);
    meter.connect_clicked(move |_| meter_popover.popup());
    a11y(&meter, "pitex.assistant.contextMeter", "assistant.context.title");
    ui.agent_meter.replace(Some(meter.clone()));
    ui.agent_meter_bar.replace(Some(bar));
    ui.agent_usage_label.replace(Some(usage));
    ui.agent_meter_details.replace(Some(details));
    composer.append(&meter);

    let send = gtk4::Button::from_icon_name("go-up-symbolic");
    send.set_valign(gtk4::Align::End);
    compat::initial_tooltip(&send, &tr(lang, "assistant.send_help"));
    a11y(&send, "pitex.assistantSend", "assistant.send");
    {
        let state = state.clone();
        send.connect_clicked(move |_| with_state_mut(&state, |s| s.send_agent_draft(false)));
    }
    ui.agent_send_button.replace(Some(send.clone()));
    composer.append(&send);

    let stop = gtk4::Button::from_icon_name("media-playback-stop-symbolic");
    stop.set_valign(gtk4::Align::End);
    compat::initial_tooltip(&stop, &tr(lang, "assistant.stop_help"));
    stop.set_visible(false);
    a11y(&stop, "pitex.assistantCancel", "assistant.stop");
    {
        let state = state.clone();
        stop.connect_clicked(move |_| with_state_mut(&state, |s| {
            if let Some(agent) = s.agent.as_mut() {
                agent.stop();
            }
        }));
    }
    ui.agent_stop_button.replace(Some(stop.clone()));
    composer.append(&stop);
    root.append(&composer);
    root.upcast()
}

/// Multi-select file dialog whose result paths are composer-inserted
/// (project-relative when possible, matching `attachFiles()`).
fn attach_files_dialog(button: &gtk4::Button, on_paths: impl Fn(Vec<String>) + 'static) {
    let window = button.root().and_then(|r| r.downcast::<gtk4::Window>().ok());
    compat::pick_files(window.as_ref(), "Attach files", move |paths| {
        on_paths(
            paths
                .iter()
                .map(|p| p.to_string_lossy().into_owned())
                .collect(),
        );
    });
}

// ─── PDF preview column ─────────────────────────────────────────────────────

/// `Preview.preview`: SyncTeX status row, toolbar, page view. The whole
/// column swaps for the Markdown preview while a Markdown document is
/// active (`refresh_pdf_ui` toggles the two children).
pub fn build_preview_pane(state: &Rc<RefCell<AppState>>, ui: &UiHandles) -> gtk4::Widget {
    let lang = state.borrow().language;
    let root = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
    ui.pdf_column.replace(Some(root.clone()));

    // SyncTeX status header.
    let status = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
    status.set_margin_start(10);
    status.set_margin_end(10);
    status.set_margin_top(10);
    status.set_margin_bottom(10);
    let status_icon = gtk4::Image::from_icon_name("emblem-synchronizing-symbolic");
    let status_text = gtk4::Box::new(gtk4::Orientation::Vertical, 2);
    status_text.set_hexpand(true);
    let title = gtk4::Label::new(Some(&tr(lang, "preview.synctex")));
    title.set_xalign(0.0);
    title.add_css_class("caption");
    let detail = gtk4::Label::new(None);
    detail.set_xalign(0.0);
    detail.add_css_class("dim-label");
    detail.set_wrap(true);
    status_text.append(&title);
    status_text.append(&detail);
    status.append(&status_icon);
    status.append(&status_text);
    a11y(&status, "pitex.synctexStatus", "preview.synctex");
    ui.synctex_status_icon.replace(Some(status_icon.clone()));
    ui.synctex_status_label.replace(Some(detail.clone()));
    root.append(&status);
    root.append(&gtk4::Separator::new(gtk4::Orientation::Horizontal));

    // PDF toolbar: name, external open, save copy.
    let toolbar = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
    toolbar.set_margin_start(10);
    toolbar.set_margin_end(10);
    toolbar.set_margin_top(6);
    toolbar.set_margin_bottom(6);
    let name = gtk4::Label::new(None);
    name.set_hexpand(true);
    name.set_xalign(0.0);
    name.set_ellipsize(gtk4::pango::EllipsizeMode::Middle);
    name.add_css_class("caption");
    ui.pdf_name_label.replace(Some(name.clone()));
    toolbar.append(&name);
    let back = gtk4::Button::from_icon_name("go-previous-symbolic");
    compat::initial_tooltip(&back, &tr(lang, "preview.back"));
    a11y(&back, "pitex.pdf.back", "preview.back");
    back.set_sensitive(false);
    {
        let state = state.clone();
        back.connect_clicked(move |_| with_state_mut(&state, |s| s.pdf_go_back()));
    }
    toolbar.append(&back);
    let forward = gtk4::Button::from_icon_name("go-next-symbolic");
    compat::initial_tooltip(&forward, &tr(lang, "preview.forward"));
    a11y(&forward, "pitex.pdf.forward", "preview.forward");
    forward.set_sensitive(false);
    {
        let state = state.clone();
        forward.connect_clicked(move |_| with_state_mut(&state, |s| s.pdf_go_forward()));
    }
    toolbar.append(&forward);
    ui.pdf_back_button.replace(Some(back));
    ui.pdf_forward_button.replace(Some(forward));
    let external = gtk4::Button::from_icon_name("document-send-symbolic");
    compat::initial_tooltip(&external, &tr(lang, "preview.open_external"));
    a11y(&external, "pitex.pdf.openExternal", "preview.open_external");
    {
        let state = state.clone();
        external.connect_clicked(move |_| with_state_mut(&state, |s| s.open_pdf_externally()));
    }
    toolbar.append(&external);
    let download = gtk4::Button::from_icon_name("document-save-symbolic");
    compat::initial_tooltip(&download, &tr(lang, "preview.download"));
    a11y(&download, "pitex.pdf.download", "preview.download");
    {
        let state = state.clone();
        download.connect_clicked(move |b| {
            let window = b.root().and_then(|r| r.downcast::<gtk4::Window>().ok());
            let state2 = state.clone();
            with_state_mut(&state, move |s| {
                let Some(data) = s.model.pdf_download_bytes() else { return };
                compat::save_file(window.as_ref(), "Save PDF", Some(s.pdf_export_name().as_str()), move |path| {
                    if let Err(error) = document_session_core::AtomicDocumentStore::replace_bytes(&data, &path) {
                        with_state_mut(&state2, move |st| st.toast(&error));
                    }
                });
            });
        });
    }
    toolbar.append(&download);
    let detach = gtk4::Button::from_icon_name("window-new-symbolic");
    compat::initial_tooltip(&detach, &tr(lang, "preview.detach"));
    a11y(&detach, "pitex.pdf.detach", "preview.detach");
    detach.connect_clicked(move |_| {
        if UI.with(|ui| ui.pdf_window.borrow().is_some()) {
            attach_preview();
        } else {
            detach_preview(lang);
        }
    });
    toolbar.append(&detach);
    ui.pdf_detach_button.replace(Some(detach));
    ui.pdf_toolbar.replace(Some(toolbar.clone()));
    root.append(&toolbar);
    root.append(&gtk4::Separator::new(gtk4::Orientation::Horizontal));

    // Page navigation + zoom.
    let nav = gtk4::FlowBox::new();
    nav.set_margin_start(10);
    nav.set_margin_end(10);
    nav.set_margin_top(4);
    nav.set_margin_bottom(4);
    // Up/down: pages stack vertically, and left/right is the link history.
    let prev = gtk4::Button::from_icon_name("go-up-symbolic");
    compat::initial_tooltip(&prev, &tr(lang, "preview.previous_page"));
    let next = gtk4::Button::from_icon_name("go-down-symbolic");
    compat::initial_tooltip(&next, &tr(lang, "preview.next_page"));
    let page_entry = gtk4::Entry::new();
    page_entry.set_width_chars(3);
    page_entry.set_max_width_chars(5);
    page_entry.set_input_purpose(gtk4::InputPurpose::Digits);
    gtk4::prelude::EntryExt::set_alignment(&page_entry, 1.0);
    compat::initial_tooltip(&page_entry, &tr(lang, "preview.page_number"));
    a11y(&page_entry, "pitex.pdf.pageNumber", "preview.page_number");
    {
        let s = state.clone();
        page_entry.connect_activate(move |entry| {
            let typed = entry.text().trim().parse::<usize>().ok();
            with_state_mut(&s, move |s| match typed {
                Some(number) => s.pdf_go_to_page_number(number),
                None => s.update_pdf_nav_chrome(),
            });
        });
    }
    let page_label = gtk4::Label::new(Some("—"));
    page_label.add_css_class("dim-label");
    let zoom_out = gtk4::Button::from_icon_name("zoom-out-symbolic");
    compat::initial_tooltip(&zoom_out, &tr(lang, "preview.zoom_out"));
    let zoom_in = gtk4::Button::from_icon_name("zoom-in-symbolic");
    compat::initial_tooltip(&zoom_in, &tr(lang, "preview.zoom_in"));
    {
        let s = state.clone();
        prev.connect_clicked(move |_| with_state_mut(&s, |s| s.pdf_prev_page()));
    }
    {
        let s = state.clone();
        next.connect_clicked(move |_| with_state_mut(&s, |s| s.pdf_next_page()));
    }
    {
        let s = state.clone();
        zoom_out.connect_clicked(move |_| with_state_mut(&s, |s| s.pdf_zoom(1.0 / 1.15)));
    }
    {
        let s = state.clone();
        zoom_in.connect_clicked(move |_| with_state_mut(&s, |s| s.pdf_zoom(1.15)));
    }
    let zoom_label = gtk4::Label::new(None);
    zoom_label.set_width_chars(5);
    zoom_label.add_css_class("caption");
    // Sideways and up-down arrows, like the Mac bar's pair.
    let fit = gtk4::Button::from_icon_name("object-flip-horizontal-symbolic");
    compat::initial_tooltip(&fit, &tr(lang, "preview.fit_width"));
    a11y(&fit, "pitex.pdf.zoomFit", "preview.fit_width");
    {
        let s = state.clone();
        fit.connect_clicked(move |_| with_state_mut(&s, |s| s.pdf_zoom_to_fit(crate::pdf::PdfFit::Width)));
    }
    let fit_page = gtk4::Button::from_icon_name("object-flip-vertical-symbolic");
    compat::initial_tooltip(&fit_page, &tr(lang, "preview.fit_page"));
    a11y(&fit_page, "pitex.pdf.zoomFitPage", "preview.fit_page");
    {
        let s = state.clone();
        fit_page.connect_clicked(move |_| with_state_mut(&s, |s| s.pdf_zoom_to_fit(crate::pdf::PdfFit::Page)));
    }
    let invert = gtk4::ToggleButton::new();
    invert.set_icon_name("weather-clear-night-symbolic");
    invert.set_active(state.borrow().store.pdf_invert());
    compat::initial_tooltip(&invert, &tr(lang, "preview.invert"));
    a11y(&invert, "pitex.pdf.invert", "preview.invert");
    {
        let s = state.clone();
        invert.connect_toggled(move |b| {
            let on = b.is_active();
            with_state_mut(&s, move |s| s.set_pdf_invert(on));
        });
    }
    let find = gtk4::ToggleButton::new();
    find.set_icon_name("edit-find-symbolic");
    compat::initial_tooltip(&find, &tr(lang, "preview.find"));
    a11y(&find, "pitex.pdf.find", "preview.find");
    {
        let s = state.clone();
        find.connect_toggled(move |b| {
            let on = b.is_active();
            with_state_mut(&s, move |s| s.set_pdf_find_visible(on));
        });
    }
    let sidebar_toggle = gtk4::ToggleButton::new();
    sidebar_toggle.set_icon_name("sidebar-show-symbolic");
    compat::initial_tooltip(&sidebar_toggle, &tr(lang, "preview.sidebar"));
    a11y(&sidebar_toggle, "pitex.pdf.sidebar", "preview.sidebar");
    // The page and view groups wrap onto a second line in a narrow column
    // instead of widening it.
    let group = |widgets: &[&gtk4::Widget]| {
        let row = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
        for widget in widgets {
            row.append(*widget);
        }
        row
    };
    nav.set_selection_mode(gtk4::SelectionMode::None);
    nav.set_homogeneous(false);
    nav.set_column_spacing(12);
    nav.set_row_spacing(4);
    nav.set_max_children_per_line(2);
    for row in [
        group(&[sidebar_toggle.upcast_ref(), prev.upcast_ref(), next.upcast_ref(), page_entry.upcast_ref(), page_label.upcast_ref()]),
        group(&[zoom_out.upcast_ref(), zoom_label.upcast_ref(), zoom_in.upcast_ref(), fit.upcast_ref(), fit_page.upcast_ref(), invert.upcast_ref(), find.upcast_ref()]),
    ] {
        nav.insert(&row, -1);
        // Keyboard focus belongs to the buttons, not the flow box cells.
        if let Some(cell) = row.parent() {
            cell.set_focusable(false);
        }
    }
    ui.pdf_find_button.replace(Some(find));
    ui.pdf_sidebar_button.replace(Some(sidebar_toggle.clone()));
    ui.pdf_page_entry.replace(Some(page_entry));
    ui.pdf_zoom_label.replace(Some(zoom_label));
    ui.pdf_fit_button.replace(Some(fit));
    ui.pdf_fit_page_button.replace(Some(fit_page));
    ui.pdf_invert_button.replace(Some(invert));
    ui.pdf_prev_button.replace(Some(prev.clone()));
    ui.pdf_next_button.replace(Some(next.clone()));
    ui.pdf_page_label.replace(Some(page_label.clone()));
    root.append(&nav);

    // Page surface: native Poppler text selection over the rendered picture.
    let scroll = gtk4::ScrolledWindow::new();
    scroll.set_vexpand(true);
    a11y(&scroll, "pitex.preview", "preview.title");
    // PDFView `singlePageContinuous`: pages are stacked in this column and
    // the scroller (wheel, trackpad, scrollbar drag) moves through them.
    // Spacing matches `pdf::PDF_PAGE_GAP`.
    let pages = gtk4::Box::new(gtk4::Orientation::Vertical, crate::pdf::PDF_PAGE_GAP as i32);
    pages.set_hexpand(true);
    pages.set_halign(gtk4::Align::Fill);
    a11y(&pages, "pitex.pdf", "preview.title");
    scroll.set_child(Some(&pages));
    ui.pdf_pages.replace(Some(pages));
    {
        // Observe the frame clock's `after-paint` instead of `add_tick_callback`:
        // `add_tick_callback` keeps the frame clock ticking at 60 Hz forever while
        // idle, whereas `after-paint` fires only on frames GTK actually runs
        // (map, resize, paned drag, scroll anchor settling).
        let state = state.clone();
        let last_size = Rc::new(std::cell::Cell::new((0, 0)));
        let clock_handler: Rc<RefCell<Option<(gtk4::gdk::FrameClock, gtk4::glib::SignalHandlerId)>>> =
            Rc::new(RefCell::new(None));
        scroll.connect_map({
            let state = state.clone();
            let last_size = last_size.clone();
            let clock_handler = clock_handler.clone();
            move |widget| {
                if let Some((old_clock, old_id)) = clock_handler.borrow_mut().take() {
                    old_clock.disconnect(old_id);
                }
                let Some(clock) = widget.frame_clock() else { return };
                let weak = widget.downgrade();
                let state = state.clone();
                let last_size = last_size.clone();
                let id = clock.connect_after_paint(move |_| {
                    let Some(widget) = weak.upgrade() else { return };
                    // Fit Page follows the height too.
                    let size = (widget.width(), widget.height());
                    if let Ok(mut s) = state.try_borrow_mut() {
                        if size != last_size.replace(size) && size.0 > 0 {
                            s.pdf_viewport_resized();
                        }
                        s.apply_pdf_scroll_anchor();
                    }
                });
                *clock_handler.borrow_mut() = Some((clock, id));
            }
        });
        scroll.connect_unmap(move |_| {
            if let Some((clock, id)) = clock_handler.borrow_mut().take() {
                clock.disconnect(id);
            }
        });
    }
    {
        let state = state.clone();
        scroll.vadjustment().connect_value_changed(move |_| with_state_mut(&state, |s| s.on_pdf_scrolled()));
    }
    {
        // Ctrl+wheel / pinch-to-zoom style zoom, like PDFView's magnify.
        let zoom = gtk4::EventControllerScroll::new(gtk4::EventControllerScrollFlags::BOTH_AXES);
        zoom.set_propagation_phase(gtk4::PropagationPhase::Capture);
        let state = state.clone();
        zoom.connect_scroll(move |controller, dx, dy| {
            // A touchpad on Wayland reports pixels (GTK 4.8+); about 50 make a wheel notch.
            #[cfg(feature = "modern-gtk")]
            let (dx, dy) = match controller.unit() {
                gtk4::gdk::ScrollUnit::Surface => (dx / 50.0, dy / 50.0),
                _ => (dx, dy),
            };
            let modifiers = controller.current_event_state();
            if !modifiers.contains(gtk4::gdk::ModifierType::CONTROL_MASK) || dy == 0.0 {
                // Shift+wheel and sideways pans stay horizontal scrolls.
                let vertical = !modifiers.contains(gtk4::gdk::ModifierType::SHIFT_MASK) && dy.abs() > dx.abs();
                let flipped = vertical && state.try_borrow_mut().is_ok_and(|mut s| s.pdf_wheel_flip(dy));
                return if flipped { gtk4::glib::Propagation::Stop } else { gtk4::glib::Propagation::Proceed };
            }
            // Proportional to the scroll, so a touchpad's many small deltas zoom smoothly.
            let factor = 1.1_f64.powf(-dy.clamp(-3.0, 3.0));
            with_state_mut(&state, move |s| s.pdf_zoom(factor));
            gtk4::glib::Propagation::Stop
        });
        scroll.add_controller(zoom);
    }
    // Highlight rectangle drawn on top after forward sync. Reparented onto
    // the destination page when a forward sync arrives.
    let highlight = gtk4::DrawingArea::new();
    highlight.set_draw_func(|_, cr, w, h| {
        cr.set_source_rgba(1.0, 0.8, 0.0, 0.35);
        cr.rectangle(0.0, 0.0, w as f64, h as f64);
        cr.fill().expect("highlight fill");
    });
    highlight.set_visible(false);
    highlight.set_can_target(false);
    ui.pdf_highlight.replace(Some(highlight));
    ui.pdf_scroll.replace(Some(scroll.clone()));
    root.append(&build_pdf_find_bar(state, ui, lang));
    let body = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
    body.set_vexpand(true);
    let sidebar = build_pdf_sidebar(state, ui, lang);
    sidebar.set_visible(false);
    {
        let s = state.clone();
        let sidebar = sidebar.clone();
        sidebar_toggle.connect_toggled(move |b| {
            sidebar.set_visible(b.is_active());
            with_state_mut(&s, |s| s.refresh_pdf_sidebar());
        });
    }
    scroll.set_hexpand(true);
    body.append(&sidebar);
    body.append(&scroll);
    root.append(&body);

    // Empty state shown when no PDF is available.
    let empty = adw::StatusPage::new();
    empty.set_title(&tr(lang, "preview.no_pdf"));
    empty.set_description(Some(&tr(lang, "preview.no_pdf_detail")));
    empty.set_icon_name(Some("x-office-document-symbolic"));
    empty.set_vexpand(true);
    a11y(&empty, "pitex.preview.empty", "preview.no_pdf");
    ui.pdf_empty.replace(Some(empty.clone()));
    root.append(&empty);
    scroll.set_visible(false);
    nav.set_visible(false);
    toolbar.set_visible(false);
    let markdown = state.borrow().markdown.widget.clone();
    markdown.set_visible(false);
    let outer = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
    a11y(&outer, "pitex.inspector", "preview.title");
    outer.append(&root);
    outer.append(&markdown);
    outer.upcast()
}

/// Width of a sidebar thumbnail, in pixels.
pub(crate) const PDF_THUMB_WIDTH: f64 = 110.0;

/// Find in PDF: the query field, the hit count, previous/next and close.
/// Enter steps forward, Shift+Enter back, Escape closes.
fn build_pdf_find_bar(state: &Rc<RefCell<AppState>>, ui: &UiHandles, lang: &'static str) -> gtk4::Box {
    let bar = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
    bar.set_margin_start(10);
    bar.set_margin_end(10);
    bar.set_margin_bottom(4);
    let entry = gtk4::SearchEntry::new();
    entry.set_hexpand(true);
    entry.set_placeholder_text(Some(&tr(lang, "preview.find")));
    a11y(&entry, "pitex.pdf.findField", "preview.find");
    let count = gtk4::Label::new(None);
    count.add_css_class("dim-label");
    count.add_css_class("caption");
    let previous = gtk4::Button::from_icon_name("go-up-symbolic");
    compat::initial_tooltip(&previous, &tr(lang, "preview.find_previous"));
    a11y(&previous, "pitex.pdf.findPrevious", "preview.find_previous");
    let next = gtk4::Button::from_icon_name("go-down-symbolic");
    compat::initial_tooltip(&next, &tr(lang, "preview.find_next"));
    a11y(&next, "pitex.pdf.findNext", "preview.find_next");
    {
        let s = state.clone();
        entry.connect_search_changed(move |e| {
            let query = e.text().to_string();
            with_state_mut(&s, move |s| s.pdf_find(query));
        });
    }
    {
        let s = state.clone();
        entry.connect_activate(move |_| with_state_mut(&s, |s| s.pdf_find_step(true)));
    }
    {
        let s = state.clone();
        entry.connect_stop_search(move |_| with_state_mut(&s, |s| s.set_pdf_find_visible(false)));
    }
    let keys = gtk4::EventControllerKey::new();
    {
        let s = state.clone();
        keys.connect_key_pressed(move |_, key, _, modifiers| {
            if matches!(key, gtk4::gdk::Key::Return | gtk4::gdk::Key::KP_Enter)
                && modifiers.contains(gtk4::gdk::ModifierType::SHIFT_MASK)
            {
                with_state_mut(&s, |s| s.pdf_find_step(false));
                return gtk4::glib::Propagation::Stop;
            }
            gtk4::glib::Propagation::Proceed
        });
    }
    entry.add_controller(keys);
    {
        let s = state.clone();
        previous.connect_clicked(move |_| with_state_mut(&s, |s| s.pdf_find_step(false)));
    }
    {
        let s = state.clone();
        next.connect_clicked(move |_| with_state_mut(&s, |s| s.pdf_find_step(true)));
    }
    bar.append(&entry);
    bar.append(&count);
    bar.append(&previous);
    bar.append(&next);
    bar.set_visible(false);
    ui.pdf_find_bar.replace(Some(bar.clone()));
    ui.pdf_find_entry.replace(Some(entry));
    ui.pdf_find_label.replace(Some(count));
    bar
}

/// Outline and thumbnails beside the pages, filled for each document by
/// `fill_pdf_outline` / `fill_pdf_thumbnails`.
fn build_pdf_sidebar(state: &Rc<RefCell<AppState>>, ui: &UiHandles, lang: &'static str) -> gtk4::Box {
    let sidebar = gtk4::Box::new(gtk4::Orientation::Vertical, 4);
    sidebar.set_size_request(PDF_THUMB_WIDTH as i32 + 40, -1);
    a11y(&sidebar, "pitex.pdf.sidebarPane", "preview.sidebar");
    let stack = gtk4::Stack::new();
    stack.set_vexpand(true);
    let outline = gtk4::ListBox::new();
    outline.set_selection_mode(gtk4::SelectionMode::None);
    outline.set_activate_on_single_click(true);
    a11y(&outline, "pitex.pdf.outline", "preview.outline");
    let empty = gtk4::Label::new(Some(&tr(lang, "preview.no_outline")));
    empty.add_css_class("dim-label");
    empty.set_wrap(true);
    empty.set_margin_top(12);
    outline.set_placeholder(Some(&empty));
    {
        let s = state.clone();
        outline.connect_row_activated(move |_, row| {
            let index = row.index().max(0) as usize;
            with_state_mut(&s, move |s| {
                if let Some(target) = s.pdf_sidebar_outline.get(index).and_then(|i| i.target.clone()) {
                    s.pdf_follow_target(target);
                }
            });
        });
    }
    let outline_scroll = gtk4::ScrolledWindow::new();
    outline_scroll.set_hscrollbar_policy(gtk4::PolicyType::Never);
    outline_scroll.set_child(Some(&outline));
    // Icons keep the switcher (and so the sidebar) narrow; titles stay as tooltips.
    stack.add_titled(&outline_scroll, Some("outline"), &tr(lang, "preview.outline"))
        .set_icon_name("view-list-symbolic");
    let thumbs = gtk4::Box::new(gtk4::Orientation::Vertical, 6);
    thumbs.set_margin_top(6);
    thumbs.set_margin_bottom(6);
    let thumb_scroll = gtk4::ScrolledWindow::new();
    thumb_scroll.set_hscrollbar_policy(gtk4::PolicyType::Never);
    thumb_scroll.set_child(Some(&thumbs));
    a11y(&thumb_scroll, "pitex.pdf.thumbnails", "preview.thumbnails");
    {
        let s = state.clone();
        thumb_scroll.vadjustment().connect_value_changed(move |_| with_state_mut(&s, |s| s.render_visible_pdf_thumbnails()));
    }
    {
        let s = state.clone();
        // After the layout that follows the map, so the thumbnails have their positions.
        thumb_scroll.connect_map(move |_| {
            let s = s.clone();
            gtk4::glib::idle_add_local_once(move || with_state_mut(&s, |s| s.render_visible_pdf_thumbnails()));
        });
    }
    stack.add_titled(&thumb_scroll, Some("thumbnails"), &tr(lang, "preview.thumbnails"))
        .set_icon_name("view-grid-symbolic");
    let switcher = gtk4::StackSwitcher::new();
    switcher.set_stack(Some(&stack));
    switcher.set_halign(gtk4::Align::Center);
    sidebar.append(&switcher);
    sidebar.append(&stack);
    ui.pdf_sidebar_stack.replace(Some(stack.clone()));
    ui.pdf_outline_list.replace(Some(outline));
    ui.pdf_thumb_scroll.replace(Some(thumb_scroll));
    ui.pdf_thumb_box.replace(Some(thumbs));
    let wrapper = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
    wrapper.append(&sidebar);
    wrapper.append(&gtk4::Separator::new(gtk4::Orientation::Vertical));
    // The separator hides with the sidebar.
    sidebar.bind_property("visible", &wrapper, "visible").sync_create().build();
    // The toggle shows and hides the wrapper.
    ui.pdf_sidebar.replace(Some(wrapper.clone()));
    wrapper
}

/// One row per outline entry, indented by depth; a placeholder when empty.
pub(crate) fn fill_pdf_outline(items: &[crate::pdf::PdfOutlineItem]) {
    UI.with(|ui| {
        let Some(list) = ui.pdf_outline_list.borrow().clone() else { return };
        while let Some(row) = list.row_at_index(0) {
            list.remove(&row);
        }
        for item in items {
            let label = gtk4::Label::new(Some(&item.title));
            label.set_xalign(0.0);
            label.set_ellipsize(gtk4::pango::EllipsizeMode::End);
            label.set_tooltip_text(Some(&item.title));
            label.set_margin_start(6 + 12 * item.depth.min(8) as i32);
            label.set_margin_top(3);
            label.set_margin_bottom(3);
            list.append(&label);
        }
    });
}

/// One button per page (a picture filled by `render_visible_pdf_thumbnails`
/// and the page number); kept when the page count is unchanged.
pub(crate) fn fill_pdf_thumbnails(count: usize) {
    let state = STATE.with(|slot| slot.borrow().as_ref().cloned());
    UI.with(|ui| {
        let Some(column) = ui.pdf_thumb_box.borrow().clone() else { return };
        if ui.pdf_thumb_pictures.borrow().len() == count { return; }
        while let Some(child) = column.first_child() {
            column.remove(&child);
        }
        let mut pictures = ui.pdf_thumb_pictures.borrow_mut();
        pictures.clear();
        for page in 0..count {
            let picture = gtk4::Picture::new();
            picture.set_size_request(PDF_THUMB_WIDTH as i32, (PDF_THUMB_WIDTH * 1.3) as i32);
            picture.set_can_shrink(true);
            let caption = gtk4::Label::new(Some(&(page + 1).to_string()));
            caption.add_css_class("caption");
            let content = gtk4::Box::new(gtk4::Orientation::Vertical, 2);
            content.append(&picture);
            content.append(&caption);
            let button = gtk4::Button::new();
            button.set_child(Some(&content));
            button.add_css_class("flat");
            button.set_halign(gtk4::Align::Center);
            if let Some(state) = &state {
                let state = Rc::downgrade(state);
                button.connect_clicked(move |_| {
                    let Some(state) = state.upgrade() else { return };
                    // Like PDFThumbnailView on the Mac: no Back entry.
                    with_state_mut(&state, move |s| s.scroll_pdf_to_page(page));
                });
            }
            column.append(&button);
            pictures.push(picture);
        }
    });
}

/// Moves the preview column into its own window, the Mac `detachPreview()`.
/// The widgets move with their state, so rendering, SyncTeX, links and the
/// Markdown preview keep working; closing the window (or Ctrl+W in it, or
/// the toolbar button) puts the column back.
pub fn detach_preview(lang: &'static str) {
    UI.with(|ui| {
        if let Some(window) = ui.pdf_window.borrow().as_ref() {
            window.present();
            return;
        }
        let (Some(paned), Some(main)) = (ui.inner_paned.borrow().clone(), ui.window.borrow().clone()) else { return };
        // Flip Panels swaps the paned's children: find the preview's slot.
        let Some(preview) = ui.pdf_column.borrow().as_ref().and_then(|c| c.parent()) else { return };
        if paned.start_child().as_ref() == Some(&preview) {
            paned.set_start_child(None::<&gtk4::Widget>);
        } else if paned.end_child().as_ref() == Some(&preview) {
            paned.set_end_child(None::<&gtk4::Widget>);
        } else {
            return;
        }
        let window = gtk4::Window::new();
        window.set_application(main.application().as_ref());
        window.set_title(Some(&tr(lang, "preview.title")));
        window.set_default_size(560, 760);
        // The inspector may have been hidden; the window always shows it.
        preview.set_visible(true);
        window.set_child(Some(&preview));
        window.connect_close_request(|_| {
            attach_preview();
            gtk4::glib::Propagation::Stop
        });
        let shortcuts = gtk4::ShortcutController::new();
        shortcuts.add_shortcut(gtk4::Shortcut::new(
            gtk4::ShortcutTrigger::parse_string("<Control>w"),
            Some(gtk4::CallbackAction::new(|_, _| {
                attach_preview();
                gtk4::glib::Propagation::Stop
            })),
        ));
        window.add_controller(shortcuts);
        window.connect_destroy(move |_| set_detach_button(false, lang));
        set_detach_button(true, lang);
        ui.pdf_window.replace(Some(window.clone()));
        window.present();
    });
}

fn set_detach_button(detached: bool, lang: &'static str) {
    UI.with(|ui| {
        let Some(button) = ui.pdf_detach_button.borrow().clone() else { return };
        let (icon, tip) = if detached { ("view-restore-symbolic", "preview.attach") } else { ("window-new-symbolic", "preview.detach") };
        button.set_icon_name(icon);
        button.set_tooltip_text(Some(&tr(lang, tip)));
    });
}

/// Returns the preview column to the inspector and closes its window; a
/// no-op while attached (also runs when the project closes).
pub fn attach_preview() {
    let window = UI.with(|ui| {
        let window = ui.pdf_window.take()?;
        let preview = window.child();
        window.set_child(None::<&gtk4::Widget>);
        if let (Some(paned), Some(preview)) = (ui.inner_paned.borrow().as_ref(), preview) {
            // The empty slot, whichever side Flip Panels left it on.
            if paned.start_child().is_none() {
                paned.set_start_child(Some(&preview));
            } else {
                paned.set_end_child(Some(&preview));
            }
        }
        window.set_visible(false);
        Some(window)
    });
    let Some(window) = window else { return };
    let Some(state) = STATE.with(|slot| slot.borrow().as_ref().cloned()) else {
        window.destroy();
        return;
    };
    with_state_mut(&state, move |s| {
        // A hidden Markdown preview never maps on the way back, so its
        // WebView2 window is moved explicitly before its old parent dies.
        s.markdown.follow_toplevel();
        window.destroy();
        // Moving the column back shows the inspector, whatever it was before.
        s.model.inspector_visible = true;
        s.refresh_console_visibility();
    });
}

// ─── Settings ────────────────────────────────────────────────────────────────

/// `SettingsView` — an `adw::PreferencesWindow` with the six panes
/// (TeX Compile / Markdown / Editor / Appearance / AI / Updates) replacing
/// the capsule tab strip.
/// One page surface in the continuous column: the raster, text selection,
/// and a vertical drag that pans the scroller the way a PDFView document
/// moves under the pointer. Ctrl-click stays inverse SyncTeX.
pub(crate) fn mount_pdf_page(page: usize) -> (gtk4::Overlay, gtk4::Picture, gtk4::DrawingArea) {
    let state = STATE.with(|slot| slot.borrow().as_ref().cloned());
    let overlay = gtk4::Overlay::new();
    overlay.set_halign(gtk4::Align::Center);
    overlay.set_valign(gtk4::Align::Start);
    let picture = gtk4::Picture::new();
    // The size request sets the page's size. A raster from an earlier zoom
    // stays on screen until the new one arrives and must not hold the page
    // at that zoom's size.
    picture.set_can_shrink(true);
    picture.set_halign(gtk4::Align::Center);
    picture.set_valign(gtk4::Align::Start);
    picture.set_focusable(true);
    picture.set_cursor_from_name(Some("text"));
    overlay.set_child(Some(&picture));
    overlay.set_cursor_from_name(Some("text"));
    let selection = gtk4::DrawingArea::new();
    selection.set_can_target(false);
    selection.set_draw_func({
        let state = state.as_ref().map(Rc::downgrade);
        move |_, cr, width, height| {
            let Some(state) = state.as_ref().and_then(|s| s.upgrade()) else { return };
            let Ok(state) = state.try_borrow() else { return };
            let Some((scale, ox, oy)) = state.pdf_transform_for(page, width, height) else { return };
            // Find in PDF hits: all in yellow, the selected one in orange.
            for (index, hit) in state.pdf_matches.iter().enumerate().filter(|(_, m)| m.page == page) {
                if state.pdf_match == Some(index) {
                    cr.set_source_rgba(1.0, 0.55, 0.0, 0.5);
                } else {
                    cr.set_source_rgba(1.0, 0.85, 0.0, 0.4);
                }
                cr.rectangle(ox + hit.rect.x1 * scale, oy + hit.rect.y1 * scale,
                    (hit.rect.x2 - hit.rect.x1) * scale, (hit.rect.y2 - hit.rect.y1) * scale);
                let _ = cr.fill();
            }
            if state.pdf_selection_page != page || state.pdf_selection.regions.is_empty() {
                return;
            }
            cr.set_source_rgba(0.2, 0.45, 0.9, 0.3);
            for region in &state.pdf_selection.regions {
                cr.rectangle(ox + region.x as f64 * scale, oy + region.y as f64 * scale,
                    region.width as f64 * scale, region.height as f64 * scale);
            }
            let _ = cr.fill();
        }
    });
    overlay.add_overlay(&selection);
    if let Some(state) = state.as_ref() {
        let drag = gtk4::GestureDrag::new();
        drag.set_button(gtk4::gdk::BUTTON_PRIMARY);
        drag.connect_drag_begin({
            let state = Rc::downgrade(state);
            move |gesture, x, y| {
                if gesture.current_event_state().contains(gtk4::gdk::ModifierType::CONTROL_MASK) {
                    gesture.set_state(gtk4::EventSequenceState::Denied);
                    return;
                }
                let Some(state) = state.upgrade() else { return };
                let Ok(picture) = gesture.widget().downcast::<gtk4::Picture>() else { return };
                // The claim is decided now, so a busy state denies instead of queueing.
                let Ok(mut s) = state.try_borrow_mut() else {
                    gesture.set_state(gtk4::EventSequenceState::Denied);
                    return;
                };
                let claim = s.pdf_pointer_drag_begin(page, &picture, x, y);
                drop(s);
                if claim {
                    gesture.set_state(gtk4::EventSequenceState::Claimed);
                    gesture.widget().grab_focus();
                }
            }
        });
        drag.connect_drag_update({
            let state = Rc::downgrade(state);
            move |gesture, dx, dy| {
                let Some((x, y)) = gesture.start_point() else { return };
                let Some(state) = state.upgrade() else { return };
                let Ok(picture) = gesture.widget().downcast::<gtk4::Picture>() else { return };
                with_state_mut(&state, move |s| s.pdf_pointer_drag_update(page, &picture, x + dx, y + dy, dx, dy));
            }
        });
        drag.connect_drag_end({
            let state = Rc::downgrade(state);
            move |gesture, dx, dy| {
                let Some((x, y)) = gesture.start_point() else { return };
                let Some(state) = state.upgrade() else { return };
                let Ok(picture) = gesture.widget().downcast::<gtk4::Picture>() else { return };
                // Fires synchronously when a re-render removes the page mid-drag,
                // under the renderer's own borrow; queue instead of panicking.
                with_state_mut(&state, move |s| s.pdf_pointer_drag_end(page, &picture, x + dx, y + dy, dx, dy));
            }
        });
        picture.add_controller(drag);
        let copy = gtk4::EventControllerKey::new();
        copy.connect_key_pressed({
            let state = Rc::downgrade(state);
            move |controller, key, _, modifiers| {
                if modifiers.contains(gtk4::gdk::ModifierType::CONTROL_MASK)
                    && matches!(key, gtk4::gdk::Key::c | gtk4::gdk::Key::C)
                {
                    if let Some(state) = state.upgrade() {
                        let state = state.borrow();
                        if !state.pdf_selection.text.is_empty() {
                            controller.widget().clipboard().set_text(&state.pdf_selection.text);
                            return gtk4::glib::Propagation::Stop;
                        }
                    }
                }
                gtk4::glib::Propagation::Proceed
            }
        });
        picture.add_controller(copy);
        let click = gtk4::GestureClick::new();
        click.set_button(1);
        let picture_for_click = picture.clone();
        click.connect_released({
            let state = Rc::downgrade(state);
            move |gesture, _, x, y| {
                if !gesture.current_event_state().contains(gtk4::gdk::ModifierType::CONTROL_MASK) {
                    return;
                }
                let Some(state) = state.upgrade() else { return };
                let picture = picture_for_click.clone();
                with_state_mut(&state, move |s| s.pdf_click(page, &picture, x, y));
            }
        });
        picture.add_controller(click);
        // PDFView's pointing hand over links.
        let motion = gtk4::EventControllerMotion::new();
        motion.connect_motion({
            let state = Rc::downgrade(state);
            move |controller, x, y| {
                let Some(state) = state.upgrade() else { return };
                let Ok(s) = state.try_borrow() else { return };
                if s.pdf_pointer_drag_active() { return; }
                let Ok(picture) = controller.widget().downcast::<gtk4::Picture>() else { return };
                let over_link = s.pdf_link_at(page, &picture, x, y).is_some();
                picture.set_cursor_from_name(Some(if over_link { "pointer" } else { "text" }));
            }
        });
        picture.add_controller(motion);
    }
    (overlay, picture, selection)
}

pub fn show_settings(state: &Rc<RefCell<AppState>>, parent: &gtk4::Window) {
    let (lang, store_settings) = {
        let s = state.borrow();
        (s.language, s.store.settings.clone())
    };
    let window = adw::PreferencesWindow::new();
    window.set_transient_for(Some(parent));
    window.set_modal(true);
    window.set_title(Some(&tr(lang, "settings.title")));
    window.set_default_size(720, 560);

    // ── Compile ──
    let compile = adw::PreferencesPage::new();
    compile.set_title(&tr(lang, "settings.tab.compile"));
    compile.set_icon_name(Some("tools-check-spelling-symbolic"));
    let presets_group = adw::PreferencesGroup::new();
    presets_group.set_title(&tr(lang, "settings.compile.presets"));
    // Bound widgets sharing the command text — the preset buttons and the
    // commands entry both track the same live value in SwiftUI.
    let build_cmd_cell: Rc<RefCell<Option<gtk4::Entry>>> = Rc::new(RefCell::new(None));
    for (label, command) in [
        ("preset.pdflatex", "pdflatex -interaction=nonstopmode -synctex=1 {file}"),
        ("preset.xelatex", "xelatex -interaction=nonstopmode -synctex=1 {file}"),
        ("preset.lualatex", "lualatex -interaction=nonstopmode -synctex=1 {file}"),
        ("preset.latexmk", "latexmk -pdf -interaction=nonstopmode -synctex=1 {file}"),
        ("preset.tectonic", "tectonic --synctex {file}"),
    ] {
        let row = adw::ActionRow::new();
        row.set_title(&tr(lang, label));
        row.set_subtitle(command);
        let apply = gtk4::Button::with_label(&tr(lang, "assistant.apply"));
        let state = state.clone();
        let cmd = command.to_string();
        let build_cmd_cell = build_cmd_cell.clone();
        // `applyPreset` — the workspace command while a project is open,
        // `defaultBuildCommand` otherwise.
        apply.connect_clicked(move |_| {
            let (cmd, build_cmd_cell) = (cmd.clone(), build_cmd_cell.clone());
            with_state_mut(&state, move |s| {
                if s.model.has_project() {
                    s.model.build_command_text = cmd.clone();
                    s.persist_commands();
                    s.sync_build_entries();
                } else {
                    s.store.set_default_build_command(&cmd);
                }
                if let Some(e) = build_cmd_cell.borrow().as_ref() {
                    e.set_text(&cmd);
                }
            });
        });
        row.add_suffix(&apply);
        presets_group.add(&row);
    }
    compile.add(&presets_group);

    let commands = adw::PreferencesGroup::new();
    commands.set_title(&tr(lang, "settings.compile.commands"));
    commands.set_description(Some(&tr(lang, "settings.compile.commands_note")));
    // `buildCommandTextBinding` — the live workspace command when a project
    // is open, the persisted default otherwise.
    let (build_cmd_row, build_cmd) = compat::entry_row(&tr(lang, "settings.compile.build_command"));
    {
        let s = state.borrow();
        let text = if s.model.has_project() {
            s.model.build_command_text.clone()
        } else {
            s.store.default_build_command()
        };
        build_cmd.set_text(&text);
    }
    *build_cmd_cell.borrow_mut() = Some(build_cmd.clone());
    {
        let state = state.clone();
        build_cmd.connect_changed(move |row| {
            let Ok(mut s) = state.try_borrow_mut() else { return };
            if s.model.has_project() {
                s.model.build_command_text = row.text().to_string();
                s.persist_commands();
                s.sync_build_entries();
            } else {
                s.store.set_default_build_command(&row.text());
            }
        });
    }
    commands.add(&build_cmd_row);
    // `customCommandTextBinding` — same workspace/default split.
    let (custom_cmd_row, custom_cmd) = compat::entry_row(&tr(lang, "settings.compile.custom_command"));
    {
        let s = state.borrow();
        let text = if s.model.has_project() {
            s.model.custom_command_text.clone()
        } else {
            s.store.default_custom_command()
        };
        custom_cmd.set_text(&text);
    }
    {
        let state = state.clone();
        custom_cmd.connect_changed(move |row| {
            let text = row.text().to_string();
            with_state_mut(&state, move |s| {
                if s.model.has_project() {
                    s.model.custom_command_text = text;
                    s.persist_commands();
                    s.sync_build_entries();
                } else {
                    s.store.set_default_custom_command(&text);
                }
            });
        });
    }
    commands.add(&custom_cmd_row);
    compile.add(&commands);

    let behavior = adw::PreferencesGroup::new();
    behavior.set_title(&tr(lang, "settings.compile.behavior"));
    let (switch_pdf_row, switch_pdf) = compat::switch_row(&tr(lang, "settings.compile.switch_pdf"));
    switch_pdf.set_active(state.borrow().store.switch_to_pdf_on_build());
    {
        let state = state.clone();
        switch_pdf.connect_active_notify(move |r| {
            let on = r.is_active();
            with_state_mut(&state, move |s| s.store.set_switch_to_pdf_on_build(on));
        });
    }
    behavior.add(&switch_pdf_row);
    let (preview_window_row, preview_window) = compat::switch_row(&tr(lang, "settings.compile.preview_window"));
    preview_window.set_active(state.borrow().store.preview_in_separate_window());
    {
        let state = state.clone();
        preview_window.connect_active_notify(move |r| {
            let on = r.is_active();
            with_state_mut(&state, move |s| s.store.set_preview_in_separate_window(on));
        });
    }
    behavior.add(&preview_window_row);
    // `PDFPreferences.pageLayout`, shared with the Mac settings.
    let page_layout = adw::ComboRow::new();
    page_layout.set_title(&tr(lang, "settings.pdf.page_layout"));
    let layout_items = [
        tr(lang, "settings.pdf.layout.single_page"),
        tr(lang, "settings.pdf.layout.continuous"),
        tr(lang, "settings.pdf.layout.two_up"),
    ];
    let layout_strs: Vec<&str> = layout_items.iter().map(String::as_str).collect();
    page_layout.set_model(Some(&gtk4::StringList::new(&layout_strs)));
    const LAYOUTS: [settings_feature::PDFPageLayout; 3] = [
        settings_feature::PDFPageLayout::SinglePage,
        settings_feature::PDFPageLayout::Continuous,
        settings_feature::PDFPageLayout::TwoUp,
    ];
    let current = store_settings.pdf.page_layout;
    page_layout.set_selected(LAYOUTS.iter().position(|l| *l == current).unwrap_or(1) as u32);
    a11y(&page_layout, "pitex.settings.pdf.pageLayout", "settings.pdf.page_layout");
    {
        let state = state.clone();
        page_layout.connect_selected_notify(move |r| {
            let layout = LAYOUTS.get(r.selected() as usize).copied().unwrap_or(settings_feature::PDFPageLayout::Continuous);
            with_state_mut(&state, move |s| s.set_pdf_page_layout(layout));
        });
    }
    behavior.add(&page_layout);
    let (jump_row, jump) = compat::switch_row(&tr(lang, "settings.compile.jump_cursor"));
    jump.set_active(state.borrow().store.jump_to_cursor_after_build());
    {
        let state = state.clone();
        jump.connect_active_notify(move |r| {
            let on = r.is_active();
            with_state_mut(&state, move |s| s.store.set_jump_to_cursor_after_build(on));
        });
    }
    behavior.add(&jump_row);
    let (stop_err_row, stop_err) = compat::switch_row(&tr(lang, "settings.compile.stop_error"));
    stop_err.set_active(store_settings.build.stops_after_first_error);
    {
        let state = state.clone();
        stop_err.connect_active_notify(move |r| {
            let on = r.is_active();
            with_state_mut(&state, move |s| s.update_build_prefs(|b| b.stops_after_first_error = on));
        });
    }
    behavior.add(&stop_err_row);
    compile.add(&behavior);

    // Live compile — rebuilds on edits after an idle delay. The switch
    // and delay/follow rows persist the flat `pitex.pref.build.live*`
    // keys; `apply_live_settings` pushes them into the scheduler so a
    // toggle or delay change retires/re-arms live work immediately.
    let live_group = adw::PreferencesGroup::new();
    live_group.set_title(&tr(lang, "settings.compile.live"));
    let (live_auto_row, live_auto) = compat::switch_row(&tr(lang, "settings.compile.live_auto"));
    // The auto-save warning only applies to the compiler path; the embedded
    // engine typesets in-memory buffers, so pick the note by backend and
    // keep it updated from the backend row's callback below.
    let live_auto_note_embedded = tr(lang, "settings.compile.live_auto_note_embedded");
    let live_auto_note_compiler = tr(lang, "settings.compile.live_auto_note");
    let remote_project = state.borrow().model.remote.is_some();
    let remote_preview_note = tr(lang, "remote.preview.unsupported");
    live_auto_row.set_subtitle(if remote_project {
        if crate::embedded_preview::SUPPORTED { &live_auto_note_embedded } else { &remote_preview_note }
    } else {
        match state.borrow().store.live_preview_backend() {
            "embedded" => &live_auto_note_embedded,
            _ => &live_auto_note_compiler,
        }
    });
    live_auto.set_active(state.borrow().store.live_compile_enabled());
    {
        let state = state.clone();
        live_auto.connect_active_notify(move |r| {
            let on = r.is_active();
            with_state_mut(&state, move |s| {
                s.store.set_live_compile_enabled(on);
                s.apply_live_settings();
            });
        });
    }
    live_group.add(&live_auto_row);
    let (live_delay_row, live_delay) =
        compat::spin_row(&tr(lang, "settings.compile.live_delay"), 200.0, 10_000.0, 50.0);
    live_delay.set_value(state.borrow().store.live_compile_delay_milliseconds() as f64);
    {
        let state = state.clone();
        live_delay.connect_value_notify(move |r| {
            let v = r.value() as i64;
            with_state_mut(&state, move |s| {
                s.store.set_live_compile_delay_milliseconds(v);
                s.apply_live_settings();
            });
        });
    }
    live_group.add(&live_delay_row);
    let (live_follow_row, live_follow) =
        compat::switch_row(&tr(lang, "settings.compile.live_follow"));
    live_follow.set_active(state.borrow().store.live_compile_follow_cursor());
    {
        let state = state.clone();
        live_follow.connect_active_notify(move |r| {
            let on = r.is_active();
            with_state_mut(&state, move |s| s.store.set_live_compile_follow_cursor(on));
        });
    }
    live_group.add(&live_follow_row);
    // Backend picker — `pitex.pref.build.livePreviewBackend`: embedded
    // editing preview vs compiler compatibility path. Manual Build still
    // uses the project compiler; this row only picks the preview source.
    let live_backend = adw::ComboRow::new();
    live_backend.set_title(&tr(lang, "settings.compile.live_backend"));
    live_backend.set_subtitle(&tr(lang, "settings.compile.live_backend.note"));
    let backend_items = [
        tr(lang, "settings.compile.live_backend.embedded"),
        tr(lang, "settings.compile.live_backend.compiler"),
    ];
    let backend_strs: Vec<&str> = backend_items.iter().map(String::as_str).collect();
    live_backend.set_model(Some(&gtk4::StringList::new(&backend_strs)));
    live_backend.set_selected(if remote_project { 0 } else {
        match state.borrow().store.live_preview_backend() {
            "compiler" => 1,
            _ => 0,
        }
    });
    live_backend.set_sensitive(!remote_project);
    {
        let state = state.clone();
        let live_auto_row = live_auto_row.clone();
        live_backend.connect_selected_notify(move |r| {
            let v = ["embedded", "compiler"]
                .get(r.selected() as usize)
                .copied()
                .unwrap_or("embedded");
            let note = if v == "embedded" { live_auto_note_embedded.clone() } else { live_auto_note_compiler.clone() };
            let live_auto_row = live_auto_row.clone();
            with_state_mut(&state, move |s| {
                if s.model.remote.is_some() { return; }
                live_auto_row.set_subtitle(&note);
                s.store.set_live_preview_backend(v);
                // Retires the other backend's session/runs immediately.
                s.apply_live_settings();
            });
        });
    }
    // Builds without the helper offer compiler previews for local projects;
    // SSH projects show the unavailable note and keep automatic builds off.
    if crate::embedded_preview::SUPPORTED {
        live_group.add(&live_backend);
    }
    compile.add(&live_group);

    let shell_group = adw::PreferencesGroup::new();
    shell_group.set_title(&tr(lang, "settings.compile.shell"));
    let (shell_path_row, shell_path) = compat::entry_row(&tr(lang, "settings.compile.shell_path"));
    shell_path.set_text(&state.borrow().store.custom_shell_executable());
    {
        let state = state.clone();
        shell_path.connect_changed(move |row| {
            let t = row.text().to_string();
            with_state_mut(&state, move |s| s.store.set_custom_shell_executable(&t));
        });
    }
    shell_group.add(&shell_path_row);
    let (ack_row, ack) = compat::switch_row(&tr(lang, "settings.compile.shell_ack"));
    ack.set_active(store_settings.build.custom_shell_acknowledged);
    {
        let state = state.clone();
        ack.connect_active_notify(move |r| {
            let on = r.is_active();
            with_state_mut(&state, move |s| s.update_shell_acknowledgement(on));
        });
    }
    shell_group.add(&ack_row);
    // `TextField("settings.compile.fallback_command", text: customCommandBinding)`
    let (fallback_row, fallback) = compat::entry_row(&tr(lang, "settings.compile.fallback_command"));
    if let ShellExecutionPreference::Custom { command } =
        &store_settings.build.shell_execution
    {
        fallback.set_text(command);
    }
    {
        let state = state.clone();
        fallback.connect_changed(move |row| {
            let t = row.text().to_string();
            with_state_mut(&state, move |s| s.set_shell_execution(&t));
        });
    }
    // `.help("settings.compile.fallback_help")`
    fallback_row.set_tooltip_text(Some(&tr(lang, "settings.compile.fallback_help")));
    shell_group.add(&fallback_row);
    compile.add(&shell_group);

    // `DefaultEditorRegistration.registerAsDefault()` — claim the declared
    // types via xdg-mime, the LaunchServices counterpart.
    let default_group = adw::PreferencesGroup::new();
    let make_default = adw::ActionRow::new();
    make_default.set_title(&tr(lang, "settings.compile.make_default_editor"));
    make_default.set_subtitle(&tr(lang, "settings.compile.make_default_note"));
    make_default.set_activatable(true);
    {
        let window = window.downgrade();
        make_default.connect_activated(move |_| {
            if let (Err(error), Some(window)) =
                (PlatformDefaultEditorRegistration::register_as_default(), window.upgrade())
            {
                window.add_toast(adw::Toast::new(&error.to_string()));
            }
        });
    }
    default_group.add(&make_default);
    compile.add(&default_group);
    window.add(&compile);

    // ── Markdown ──
    let markdown = adw::PreferencesPage::new();
    markdown.set_title(&tr(lang, "settings.tab.markdown"));
    markdown.set_icon_name(Some("text-x-generic-symbolic"));
    let preview_group = adw::PreferencesGroup::new();
    // The `markdownTab` order — Live preview, Sync scrolling, Preview
    // theme, Preview font size.
    let (live_row, live) = compat::switch_row(&tr(lang, "settings.markdown.live_preview"));
    live_row.set_subtitle(&tr(lang, "settings.markdown.live_preview_note"));
    live.set_active(state.borrow().store.markdown_live_preview());
    {
        let state = state.clone();
        live.connect_active_notify(move |r| {
            let on = r.is_active();
            with_state_mut(&state, move |s| {
                s.store.set_markdown_live_preview(on);
                s.render_markdown_now();
            });
        });
    }
    preview_group.add(&live_row);
    let (sync_row, sync) = compat::switch_row(&tr(lang, "settings.markdown.sync_scroll"));
    sync_row.set_subtitle(&tr(lang, "settings.markdown.sync_scroll_note"));
    sync.set_active(state.borrow().store.markdown_sync_scroll());
    {
        let state = state.clone();
        sync.connect_active_notify(move |r| {
            let on = r.is_active();
            with_state_mut(&state, move |s| s.store.set_markdown_sync_scroll(on));
        });
    }
    preview_group.add(&sync_row);
    let theme = adw::ComboRow::new();
    theme.set_title(&tr(lang, "settings.markdown.theme"));
    let theme_items = [
        tr(lang, "settings.markdown.theme.system"),
        tr(lang, "settings.markdown.theme.light"),
        tr(lang, "settings.markdown.theme.dark"),
    ];
    let theme_strs: Vec<&str> = theme_items.iter().map(String::as_str).collect();
    theme.set_model(Some(&gtk4::StringList::new(&theme_strs)));
    theme.set_selected(match state.borrow().store.markdown_theme() {
        "light" => 1,
        "dark" => 2,
        _ => 0,
    });
    {
        let state = state.clone();
        theme.connect_selected_notify(move |r| {
            let v = ["system", "light", "dark"]
                .get(r.selected() as usize)
                .copied()
                .unwrap_or("system");
            with_state_mut(&state, move |s| {
                s.store.set_markdown_theme(v);
                s.render_markdown_now();
            });
        });
    }
    preview_group.add(&theme);
    let (size_row, size) =
        compat::spin_row(&tr(lang, "settings.markdown.font_size"), 10.0, 28.0, 1.0);
    size.set_value(state.borrow().store.markdown_font_size());
    {
        let state = state.clone();
        size.connect_value_notify(move |r| {
            let v = r.value();
            with_state_mut(&state, move |s| {
                s.store.set_markdown_font_size(v);
                s.render_markdown_now();
            });
        });
    }
    preview_group.add(&size_row);
    markdown.add(&preview_group);
    // Markdown twin of the TeX Compile page's default-editor row — shown
    // wherever the Markdown preview exists (every Linux build, and Windows
    // whose `markdown-preview` feature maps to WebView2).
    #[cfg(feature = "markdown-preview")]
    {
        let default_group = adw::PreferencesGroup::new();
        let make_default = adw::ActionRow::new();
        make_default.set_title(&tr(lang, "settings.markdown.make_default_editor"));
        make_default.set_subtitle(&tr(lang, "settings.markdown.make_default_note"));
        make_default.set_activatable(true);
        let window = window.downgrade();
        make_default.connect_activated(move |_| {
            if let (Err(error), Some(window)) = (
                PlatformDefaultEditorRegistration::register_markdown_as_default(),
                window.upgrade(),
            ) {
                window.add_toast(adw::Toast::new(&error.to_string()));
            }
        });
        default_group.add(&make_default);
        markdown.add(&default_group);
    }
    window.add(&markdown);

    // ── Editor ──
    let editor = adw::PreferencesPage::new();
    editor.set_title(&tr(lang, "settings.tab.editor"));
    editor.set_icon_name(Some("document-edit-symbolic"));
    let autosave_group = adw::PreferencesGroup::new();
    autosave_group.set_title(&tr(lang, "settings.editor.autosave"));
    let (auto_save_row, auto_save) = compat::switch_row(&tr(lang, "settings.editor.autosave"));
    let remote_project = state.borrow().model.remote.is_some();
    auto_save.set_active(!remote_project && state.borrow().store.auto_save());
    auto_save_row.set_sensitive(!remote_project);
    if remote_project {
        auto_save_row.set_subtitle(&tr(lang, "remote.autosave.unsupported"));
    }
    autosave_group.add(&auto_save_row);
    // `.disabled(!store.autoSave)` — the delay picker greys out while
    // autosave is off.
    let delay = adw::ComboRow::new();
    delay.set_title(&tr(lang, "settings.editor.autosave_delay"));
    delay.set_sensitive(!remote_project && state.borrow().store.auto_save());
    {
        let state = state.clone();
        let delay = delay.clone();
        auto_save.connect_active_notify(move |r| {
            if remote_project {
                return;
            }
            let on = r.is_active();
            delay.set_sensitive(on);
            with_state_mut(&state, move |s| s.store.set_auto_save(on));
        });
    }
    let delay_items = [
        tr(lang, "settings.editor.delay_2"),
        tr(lang, "settings.editor.delay_5"),
        tr(lang, "settings.editor.delay_10"),
    ];
    let delay_strs: Vec<&str> = delay_items.iter().map(String::as_str).collect();
    let delays = gtk4::StringList::new(&delay_strs);
    delay.set_model(Some(&delays));
    let current_delay = state.borrow().store.auto_save_delay();
    delay.set_selected(match current_delay {
        0..=3 => 0,
        4..=7 => 1,
        _ => 2,
    });
    {
        let state = state.clone();
        delay.connect_selected_notify(move |r| {
            if remote_project {
                return;
            }
            let v = match r.selected() {
                0 => 2,
                1 => 5,
                _ => 10,
            };
            with_state_mut(&state, move |s| s.store.set_auto_save_delay(v));
        });
    }
    autosave_group.add(&delay);
    editor.add(&autosave_group);

    let editing = adw::PreferencesGroup::new();
    editing.set_title(&tr(lang, "settings.editor.editing"));
    // `Toggle("settings.editor.autocomplete", isOn: completesDelimitersBinding)`
    let (autocomplete_row, autocomplete) = compat::switch_row(&tr(lang, "settings.editor.autocomplete"));
    autocomplete.set_active(store_settings.editor.completes_delimiters);
    {
        let state = state.clone();
        autocomplete.connect_active_notify(move |r| {
            let on = r.is_active();
            with_state_mut(&state, move |s| s.update_editor_prefs(|e| e.completes_delimiters = on));
        });
    }
    editing.add(&autocomplete_row);
    let (folding_row, folding) = compat::switch_row(&tr(lang, "settings.editor.folding"));
    folding.set_active(state.borrow().store.code_folding());
    {
        let state = state.clone();
        folding.connect_active_notify(move |r| {
            let on = r.is_active();
            with_state_mut(&state, move |s| {
                s.store.set_code_folding(on);
                s.apply_editor_preferences();
            });
        });
    }
    editing.add(&folding_row);
    let (vim_row, vim) = compat::switch_row(&tr(lang, "settings.editor.vim_mode"));
    vim_row.set_subtitle(&tr(lang, "settings.editor.vim_mode_d"));
    vim.set_active(state.borrow().store.vim_mode());
    {
        let state = state.clone();
        vim.connect_active_notify(move |r| {
            let on = r.is_active();
            with_state_mut(&state, move |s| {
                s.store.set_vim_mode(on);
                s.apply_editor_preferences();
                s.refresh_footer();
            });
        });
    }
    editing.add(&vim_row);
    // Enchant is loaded at runtime; without it or a dictionary the rows
    // stay visible but disabled with the reason.
    let languages = crate::spell::available_languages().unwrap_or_default();
    let (spell_row, spell) = compat::switch_row(&tr(lang, "settings.editor.spellcheck"));
    let spell_language = adw::ComboRow::new();
    spell_language.set_title(&tr(lang, "settings.editor.spellcheck_language"));
    let stored_language = state.borrow().store.spell_check_language();
    let mut tags = languages.clone();
    if !stored_language.is_empty() && !tags.contains(&stored_language) {
        tags.push(stored_language.clone());
    }
    let mut items = vec![tr(lang, "settings.editor.spellcheck_automatic")];
    items.extend(tags.iter().cloned());
    let item_strs: Vec<&str> = items.iter().map(String::as_str).collect();
    spell_language.set_model(Some(&gtk4::StringList::new(&item_strs)));
    spell_language.set_selected(tags.iter().position(|t| *t == stored_language).map_or(0, |i| i as u32 + 1));
    let spell_available = !languages.is_empty();
    let note_availability = {
        let spell_row = spell_row.clone();
        let unavailable = tr(lang, "settings.editor.spellcheck_unavailable");
        move |language: &str| {
            let ok = spell_available && crate::spell::dictionary_available(language);
            spell_row.set_subtitle(if ok { "" } else { &unavailable });
        }
    };
    note_availability(&stored_language);
    spell.set_active(state.borrow().store.spell_check());
    spell.set_sensitive(spell_available);
    spell_language.set_sensitive(spell_available && spell.is_active());
    {
        let state = state.clone();
        let spell_language = spell_language.clone();
        spell.connect_active_notify(move |r| {
            let on = r.is_active();
            spell_language.set_sensitive(spell_available && on);
            with_state_mut(&state, move |s| {
                s.store.set_spell_check(on);
                s.rehighlight();
            });
        });
    }
    {
        let state = state.clone();
        spell_language.connect_selected_notify(move |r| {
            let tag = (r.selected() as usize).checked_sub(1).and_then(|i| tags.get(i)).cloned().unwrap_or_default();
            note_availability(&tag);
            with_state_mut(&state, move |s| {
                s.store.set_spell_check_language(&tag);
                s.rehighlight();
            });
        });
    }
    editing.add(&spell_row);
    editing.add(&spell_language);
    let (minimap_row, minimap) = compat::switch_row(&tr(lang, "settings.editor.minimap"));
    minimap.set_active(state.borrow().store.minimap());
    {
        let state = state.clone();
        minimap.connect_active_notify(move |r| {
            let on = r.is_active();
            with_state_mut(&state, move |s| {
                s.store.set_minimap(on);
                s.apply_editor_preferences();
            });
        });
    }
    editing.add(&minimap_row);
    let (lt_row, lt_switch) = compat::switch_row(&tr(lang, "settings.editor.languagetool"));
    let lt_on = state.borrow().store.language_tool_enabled();
    lt_switch.set_active(lt_on);
    let (lt_url_row, lt_url_entry) = compat::entry_row(&tr(lang, "settings.editor.languagetool_url"));
    lt_url_entry.set_text(&state.borrow().store.language_tool_url());
    lt_url_row.set_sensitive(lt_on);
    lt_url_row.set_subtitle(&tr(lang, "settings.editor.languagetool_hint"));
    {
        let state = state.clone();
        let lt_url_row = lt_url_row.clone();
        lt_switch.connect_active_notify(move |r| {
            let on = r.is_active();
            lt_url_row.set_sensitive(on);
            with_state_mut(&state, move |s| s.store.set_language_tool_enabled(on));
        });
    }
    {
        let state = state.clone();
        lt_url_entry.connect_changed(move |e| {
            let url = e.text().to_string();
            with_state_mut(&state, move |s| s.store.set_language_tool_url(&url));
        });
    }
    editing.add(&lt_row);
    editing.add(&lt_url_row);
    editor.add(&editing);

    let snippets_group = adw::PreferencesGroup::new();
    snippets_group.set_title(&tr(lang, "settings.editor.snippets"));
    snippets_group.set_description(Some(&tr(lang, "settings.editor.snippets_hint")));
    let snippets_view = gtk4::TextView::new();
    snippets_view.set_monospace(true);
    snippets_view.set_top_margin(6);
    snippets_view.set_bottom_margin(6);
    snippets_view.set_left_margin(8);
    snippets_view.set_right_margin(8);
    let snippets_buf = snippets_view.buffer();
    snippets_buf.set_text(&state.borrow().store.snippets());
    let snippets_scroll = gtk4::ScrolledWindow::builder()
        .min_content_height(180)
        .max_content_height(260)
        .hscrollbar_policy(gtk4::PolicyType::Automatic)
        .vscrollbar_policy(gtk4::PolicyType::Automatic)
        .child(&snippets_view)
        .build();
    snippets_scroll.add_css_class("card");
    let snippets_errors = gtk4::Label::new(None);
    snippets_errors.set_halign(gtk4::Align::Start);
    snippets_errors.set_wrap(true);
    snippets_errors.add_css_class("caption");
    snippets_errors.add_css_class("error");
    let format_snippet_errors = move |text: &str| -> String {
        let (_, errors) = editor_feature::snippets::parse_library(text);
        errors
            .iter()
            .map(|e| {
                let reason_key = match e.kind {
                    editor_feature::snippets::SnippetErrorKind::MissingTrigger => "settings.editor.snippet_error.missing_trigger",
                    editor_feature::snippets::SnippetErrorKind::InvalidTrigger => "settings.editor.snippet_error.invalid_trigger",
                    editor_feature::snippets::SnippetErrorKind::DuplicateTrigger => "settings.editor.snippet_error.duplicate_trigger",
                    editor_feature::snippets::SnippetErrorKind::Unterminated => "settings.editor.snippet_error.unterminated",
                    editor_feature::snippets::SnippetErrorKind::StrayText => "settings.editor.snippet_error.stray_text",
                };
                crate::l10n::trn(lang, "settings.editor.snippet_error", &[&e.line.to_string(), &tr(lang, reason_key)])
            })
            .collect::<Vec<_>>()
            .join("\n")
    };
    let initial_err = format_snippet_errors(&state.borrow().store.snippets());
    snippets_errors.set_text(&initial_err);
    snippets_errors.set_visible(!initial_err.is_empty());
    {
        let state = state.clone();
        let snippets_errors = snippets_errors.clone();
        snippets_buf.connect_changed(move |buf| {
            let text = buf.text(&buf.start_iter(), &buf.end_iter(), false).to_string();
            let err = format_snippet_errors(&text);
            snippets_errors.set_text(&err);
            snippets_errors.set_visible(!err.is_empty());
            with_state_mut(&state, move |s| s.store.set_snippets(&text));
        });
    }
    let snippets_box = gtk4::Box::new(gtk4::Orientation::Vertical, 6);
    snippets_box.append(&snippets_scroll);
    snippets_box.append(&snippets_errors);
    snippets_group.add(&snippets_box);
    editor.add(&snippets_group);

    let session_group = adw::PreferencesGroup::new();
    session_group.set_title(&tr(lang, "settings.editor.session"));
    // `Stepper(..., value: tabWidthBinding, in: 1...16)`
    let (tab_width_row, tab_width) = compat::spin_row(&tr1(
        lang,
        "settings.editor.tab_width",
        &store_settings.editor.tab_width.to_string(),
    ), 1.0, 16.0, 1.0);
    tab_width.set_value(store_settings.editor.tab_width as f64);
    {
        let state = state.clone();
        let row = tab_width_row.downgrade();
        tab_width.connect_value_notify(move |r| {
            let w = r.value().clamp(1.0, 16.0) as u8;
            if let Some(row) = row.upgrade() {
                row.set_title(&tr1(lang, "settings.editor.tab_width", &w.to_string()));
            }
            with_state_mut(&state, move |s| {
                s.update_editor_prefs(|e| e.tab_width = w);
                s.apply_editor_preferences();
            });
        });
    }
    session_group.add(&tab_width_row);
    let (wrap_row, wrap) = compat::switch_row(&tr(lang, "settings.editor.wrap"));
    wrap.set_active(store_settings.editor.wraps_lines);
    {
        let state = state.clone();
        wrap.connect_active_notify(move |r| {
            let on = r.is_active();
            with_state_mut(&state, move |s| {
                s.update_editor_prefs(|e| e.wraps_lines = on);
                s.apply_editor_preferences();
            });
        });
    }
    session_group.add(&wrap_row);
    let (spaces_row, spaces) = compat::switch_row(&tr(lang, "settings.editor.insert_spaces"));
    spaces.set_active(store_settings.editor.inserts_spaces);
    {
        let state = state.clone();
        spaces.connect_active_notify(move |r| {
            let on = r.is_active();
            with_state_mut(&state, move |s| {
                s.update_editor_prefs(|e| e.inserts_spaces = on);
                s.apply_editor_preferences();
            });
        });
    }
    session_group.add(&spaces_row);
    editor.add(&session_group);

    // `Section("SyncTeX")` — independent highlight toggles, both off by
    // default; navigation works regardless.
    let synctex_group = adw::PreferencesGroup::new();
    synctex_group.set_title("SyncTeX");
    let (inverse_highlight_row, inverse_highlight) = compat::switch_row(&tr(lang, "settings.synctex.inverse_highlight"));
    inverse_highlight.set_active(state.borrow().store.inverse_sync_highlight());
    a11y(&inverse_highlight, "pitex.settings.synctex.inverseHighlight", "settings.synctex.inverse_highlight");
    {
        let state = state.clone();
        inverse_highlight.connect_active_notify(move |r| {
            let on = r.is_active();
            with_state_mut(&state, move |s| s.store.set_inverse_sync_highlight(on));
        });
    }
    synctex_group.add(&inverse_highlight_row);
    let (forward_highlight_row, forward_highlight) = compat::switch_row(&tr(lang, "settings.synctex.forward_highlight"));
    forward_highlight.set_active(state.borrow().store.forward_sync_highlight());
    a11y(&forward_highlight, "pitex.settings.synctex.forwardHighlight", "settings.synctex.forward_highlight");
    {
        let state = state.clone();
        forward_highlight.connect_active_notify(move |r| {
            let on = r.is_active();
            with_state_mut(&state, move |s| {
                s.store.set_forward_sync_highlight(on);
                // `clearSyncHighlight()` when the preference turns off — the
                // generation bump also cancels a pending auto-hide.
                if !on {
                    s.clear_synctex_highlight();
                }
            });
        });
    }
    synctex_group.add(&forward_highlight_row);
    // `Section("settings.editor.equation_preview.title")` — the same five
    // rows and order as the macOS editorTab; store getters normalize, so
    // selected indices always match the persisted tags.
    let eq_group = adw::PreferencesGroup::new();
    eq_group.set_title(&tr(lang, "settings.editor.equation_preview.title"));
    let (eq_enabled_row, eq_enabled) =
        compat::switch_row(&tr(lang, "settings.editor.equation_preview.enabled"));
    eq_enabled.set_active(state.borrow().store.equation_preview_enabled());
    eq_group.add(&eq_enabled_row);
    a11y(&eq_enabled, "pitex.settings.equationPreview.enabled", "settings.editor.equation_preview.enabled");
    let (eq_typing_row, eq_typing) =
        compat::switch_row(&tr(lang, "settings.editor.equation_preview.while_typing"));
    eq_typing.set_active(state.borrow().store.equation_preview_while_typing());
    eq_typing_row.set_sensitive(eq_enabled.is_active());
    eq_group.add(&eq_typing_row);
    a11y(&eq_typing, "pitex.settings.equationPreview.whileTyping", "settings.editor.equation_preview.while_typing");
    let eq_placement = adw::ComboRow::new();
    eq_placement.set_title(&tr(lang, "settings.editor.equation_preview.placement"));
    let eq_placement_items = [
        tr(lang, "settings.editor.equation_preview.placement.above"),
        tr(lang, "settings.editor.equation_preview.placement.below"),
    ];
    let eq_placement_strs: Vec<&str> = eq_placement_items.iter().map(String::as_str).collect();
    eq_placement.set_model(Some(&gtk4::StringList::new(&eq_placement_strs)));
    eq_placement.set_selected(if state.borrow().store.equation_preview_placement() == "below" {
        1
    } else {
        0
    });
    eq_placement.set_sensitive(eq_enabled.is_active());
    eq_group.add(&eq_placement);
    let eq_renderer = adw::ComboRow::new();
    eq_renderer.set_title(&tr(lang, "settings.editor.equation_preview.renderer"));
    let eq_renderer_items = [
        tr(lang, "settings.editor.equation_preview.renderer.fast"),
        tr(lang, "settings.editor.equation_preview.renderer.fast_tex"),
    ];
    let eq_renderer_strs: Vec<&str> = eq_renderer_items.iter().map(String::as_str).collect();
    eq_renderer.set_model(Some(&gtk4::StringList::new(&eq_renderer_strs)));
    eq_renderer.set_selected(if state.borrow().store.equation_preview_renderer() == "fastWithTeXFallback" {
        1
    } else {
        0
    });
    eq_renderer.set_sensitive(eq_enabled.is_active());
    eq_group.add(&eq_renderer);
    let eq_delay = adw::ComboRow::new();
    eq_delay.set_title(&tr(lang, "settings.editor.equation_preview.delay"));
    let eq_delay_items = [
        tr(lang, "settings.editor.equation_preview.delay.instant"),
        tr(lang, "settings.editor.equation_preview.delay.80"),
        tr(lang, "settings.editor.equation_preview.delay.150"),
    ];
    let eq_delay_strs: Vec<&str> = eq_delay_items.iter().map(String::as_str).collect();
    eq_delay.set_model(Some(&gtk4::StringList::new(&eq_delay_strs)));
    eq_delay.set_selected(match state.borrow().store.equation_preview_delay_milliseconds() {
        0 => 0,
        150 => 2,
        _ => 1,
    });
    eq_delay.set_sensitive(eq_enabled.is_active());
    eq_group.add(&eq_delay);
    let eq_footnote = adw::ActionRow::new();
    eq_footnote.set_subtitle(&tr(lang, "settings.editor.equation_preview.footnote"));
    eq_footnote.set_sensitive(false);
    eq_group.add(&eq_footnote);
    editor.add(&eq_group);
    // `Section { Toggle("settings.reference_hover") }` right below the
    // equation preview, as on macOS.
    let hover_group = adw::PreferencesGroup::new();
    let (hover_row, hover) = compat::switch_row(&tr(lang, "settings.reference_hover"));
    hover.set_active(state.borrow().store.reference_hover_enabled());
    a11y(&hover, "pitex.settings.referenceHover", "settings.reference_hover");
    {
        let state = state.clone();
        hover.connect_active_notify(move |r| {
            let on = r.is_active();
            with_state_mut(&state, move |s| s.store.set_reference_hover_enabled(on));
        });
    }
    hover_group.add(&hover_row);
    editor.add(&hover_group);
    {
        let state = state.clone();
        let eq_typing_row = eq_typing_row.clone();
        let eq_placement = eq_placement.clone();
        let eq_renderer = eq_renderer.clone();
        let eq_delay = eq_delay.clone();
        eq_enabled.connect_active_notify(move |r| {
            let on = r.is_active();
            with_state_mut(&state, move |s| {
                s.store.set_equation_preview_enabled(on);
                s.sync_equation_preview();
            });
            eq_typing_row.set_sensitive(on);
            eq_placement.set_sensitive(on);
            eq_renderer.set_sensitive(on);
            eq_delay.set_sensitive(on);
        });
    }
    {
        let state = state.clone();
        eq_typing.connect_active_notify(move |r| {
            let on = r.is_active();
            with_state_mut(&state, move |s| {
                s.store.set_equation_preview_while_typing(on);
                s.sync_equation_preview();
            });
        });
    }
    {
        let state = state.clone();
        eq_placement.connect_selected_notify(move |r| {
            let v = if r.selected() == 1 { "below" } else { "above" };
            with_state_mut(&state, move |s| {
                s.store.set_equation_preview_placement(v);
                s.sync_equation_preview();
            });
        });
    }
    {
        let state = state.clone();
        eq_renderer.connect_selected_notify(move |r| {
            let v = if r.selected() == 1 { "fastWithTeXFallback" } else { "fast" };
            with_state_mut(&state, move |s| {
                s.store.set_equation_preview_renderer(v);
                s.sync_equation_preview();
            });
        });
    }
    {
        let state = state.clone();
        eq_delay.connect_selected_notify(move |r| {
            let v = match r.selected() {
                0 => 0,
                2 => 150,
                _ => 80,
            };
            with_state_mut(&state, move |s| {
                s.store.set_equation_preview_delay_milliseconds(v);
                s.sync_equation_preview();
            });
        });
    }
    // `Text("settings.synctex.highlight_note").font(.caption)` — a subtitle
    // row carries the same secondary-text styling.
    let note = adw::ActionRow::new();
    note.set_subtitle(&tr(lang, "settings.synctex.highlight_note"));
    note.set_sensitive(false);
    synctex_group.add(&note);
    editor.add(&synctex_group);
    window.add(&editor);
    let reload_shortcuts = shortcuts_page(&window, state, lang, parent.application());

    // ── Appearance ──
    let appearance = adw::PreferencesPage::new();
    appearance.set_title(&tr(lang, "settings.tab.appearance"));
    appearance.set_icon_name(Some("applications-graphics-symbolic"));
    let theme_group = adw::PreferencesGroup::new();
    theme_group.set_title(&tr(lang, "settings.appearance.theme"));
    // No separate light/dark row — each theme preset already picks the
    // app-wide mode it implies (apply_preset sets `appearance.theme`).
    let preset = adw::ComboRow::new();
    preset.set_title(&tr(lang, "settings.appearance.theme"));
    let preset_names: Vec<String> = crate::settings::AppearanceThemePreset::ALL
        .iter()
        .map(|p| p.title().to_string())
        .collect();
    let preset_strs: Vec<&str> = preset_names.iter().map(String::as_str).collect();
    let preset_list = gtk4::StringList::new(&preset_strs);
    preset.set_model(Some(&preset_list));
    // The preset the palette equals. Colors of the user's own show as an extra
    // "Custom" item, so that every preset can still be chosen.
    let show_preset = {
        let state = state.clone();
        let preset = preset.clone();
        Rc::new(move || {
            let presets = crate::settings::AppearanceThemePreset::ALL;
            let matching = {
                let s = state.borrow();
                s.appearance.matching_preset(s.store.prefs())
            };
            let shown = matching.and_then(|m| presets.iter().position(|p| *p == m)).unwrap_or(presets.len()) as u32;
            let own = presets.len() as u32;
            if shown == own && preset_list.n_items() == own {
                preset_list.append("Custom");
            }
            preset.set_selected(shown);
            if shown != own && preset_list.n_items() > own {
                preset_list.remove(own);
            }
        })
    };
    show_preset();
    // Widgets bound to the palette — populated by the colors/preview
    // sections below so a preset pick re-paints them like SwiftUI's
    // `@ObservedObject appearance` does.
    let color_wells: Rc<RefCell<Vec<compat::ColorWell>>> =
        Rc::new(RefCell::new(Vec::new()));
    let preview_label_cell: Rc<RefCell<Option<gtk4::Label>>> = Rc::new(RefCell::new(None));
    let palette_refreshing = Rc::new(std::cell::Cell::new(false));
    {
        let state = state.clone();
        let color_wells = color_wells.clone();
        let preview_label_cell = preview_label_cell.clone();
        let palette_refreshing = palette_refreshing.clone();
        let show_preset = Rc::downgrade(&show_preset);
        preset.connect_selected_notify(move |r| {
            if let Some(p) = crate::settings::AppearanceThemePreset::ALL.get(r.selected() as usize) {
                let p = *p;
                let (color_wells, preview_label_cell, palette_refreshing) =
                    (color_wells.clone(), preview_label_cell.clone(), palette_refreshing.clone());
                with_state_mut(&state, move |s| {
                    {
                        let crate::app_ui::AppState { appearance, store, .. } = &mut *s;
                        appearance.apply_preset(store.prefs_mut(), p);
                    }
                    s.apply_theme();
                    s.rehighlight();
                    palette_refreshing.set(true);
                    for (i, well) in color_wells.borrow().iter().enumerate() {
                        let (r2, g, b, a) = s
                            .appearance
                            .color(s.store.prefs(), crate::settings::AppearanceColorRole::ALL[i]);
                        well.set_rgba(&gtk4::gdk::RGBA::new(
                            r2 as f32, g as f32, b as f32, a as f32,
                        ));
                    }
                    palette_refreshing.set(false);
                    if let Some(l) = preview_label_cell.borrow().as_ref() {
                        apply_syntax_preview(s, l);
                    }
                });
                // Not from inside the selection change: it can drop "Custom".
                let show_preset = show_preset.clone();
                gtk4::glib::idle_add_local_once(move || {
                    if let Some(show_preset) = show_preset.upgrade() {
                        show_preset();
                    }
                });
            }
        });
    }
    theme_group.add(&preset);
    let language_row = adw::ComboRow::new();
    language_row.set_title(&tr(lang, "settings.appearance.language"));
    let language_items = [
        tr(lang, "settings.appearance.language_system"),
        "English".to_string(),
        "한국어".to_string(),
        "日本語".to_string(),
        "Tiếng Việt".to_string(),
        "Русский".to_string(),
        "简体中文".to_string(),
        "Español".to_string(),
    ];
    let language_strs: Vec<&str> = language_items.iter().map(String::as_str).collect();
    let languages = gtk4::StringList::new(&language_strs);
    language_row.set_model(Some(&languages));
    language_row.set_selected(match state.borrow().appearance.language {
        crate::settings::AppLanguage::En => 1,
        crate::settings::AppLanguage::Ko => 2,
        crate::settings::AppLanguage::Ja => 3,
        crate::settings::AppLanguage::Vi => 4,
        crate::settings::AppLanguage::Ru => 5,
        crate::settings::AppLanguage::ZhHans => 6,
        crate::settings::AppLanguage::Es => 7,
        _ => 0,
    });
    // `if appearance.languageRestartPending { Text("settings.appearance.language_restart") }`
    let restart_row = adw::ActionRow::new();
    restart_row.set_subtitle(&tr(lang, "settings.appearance.language_restart"));
    restart_row.set_sensitive(false);
    restart_row.set_visible(state.borrow().appearance.language_restart_pending());
    {
        let state = state.clone();
        let restart_row = restart_row.clone();
        language_row.connect_selected_notify(move |r| {
            let lang = match r.selected() {
                1 => crate::settings::AppLanguage::En,
                2 => crate::settings::AppLanguage::Ko,
                3 => crate::settings::AppLanguage::Ja,
                4 => crate::settings::AppLanguage::Vi,
                5 => crate::settings::AppLanguage::Ru,
                6 => crate::settings::AppLanguage::ZhHans,
                7 => crate::settings::AppLanguage::Es,
                _ => crate::settings::AppLanguage::System,
            };
            let restart_row = restart_row.clone();
            with_state_mut(&state, move |s| {
                let crate::app_ui::AppState { appearance, store, .. } = &mut *s;
                appearance.set_language(store.prefs_mut(), lang);
                restart_row.set_visible(s.appearance.language_restart_pending());
            });
        });
    }
    theme_group.add(&language_row);
    theme_group.add(&restart_row);
    appearance.add(&theme_group);

    let font_group = adw::PreferencesGroup::new();
    font_group.set_title(&tr(lang, "settings.appearance.font"));
    let font_button = compat::FontPicker::new();
    font_button.set_font_desc(&state.borrow().editor_font_desc());
    // `SyntaxPreview()` — styled sample lines in the palette + editor font;
    // refreshed whenever the font or a role color changes.
    let preview = gtk4::Box::new(gtk4::Orientation::Vertical, 2);
    preview.add_css_class("pitex-syntax-preview");
    let preview_label = gtk4::Label::new(None);
    preview_label.set_halign(gtk4::Align::Start);
    preview_label.set_xalign(0.0);
    preview.append(&preview_label);
    *preview_label_cell.borrow_mut() = Some(preview_label.clone());
    {
        let s = state.borrow();
        apply_syntax_preview(&s, &preview_label);
    }
    {
        let state = state.clone();
        let preview_label = preview_label.clone();
        font_button.connect_changed(move |b| {
            if let Some(desc) = b.font_desc() {
                let family = desc.family().map(|f| f.to_string()).unwrap_or_default();
                // `Slider(value: $appearance.fontSize, in: 9...24, step: 1)`
                let size = (desc.size() as f64 / gtk4::pango::SCALE as f64).clamp(9.0, 24.0);
                let preview_label = preview_label.clone();
                with_state_mut(&state, move |s| {
                    let crate::app_ui::AppState { appearance, store, .. } = &mut *s;
                    appearance.set_font(store.prefs_mut(), &family, size);
                    // The editor's font rides in the `.pitex-editor` display CSS —
                    // `apply_theme` regenerates it; `apply_editor_preferences`
                    // covers the terminal font.
                    s.apply_theme();
                    s.apply_editor_preferences();
                    apply_syntax_preview(s, &preview_label);
                });
            }
        });
    }
    let font_row = adw::ActionRow::new();
    font_row.set_title(&tr(lang, "settings.appearance.family"));
    font_row.add_suffix(font_button.widget());
    font_group.add(&font_row);
    font_group.add(&preview);
    // `Toggle("settings.appearance.terminal_font_custom")` — off means the
    // terminal follows the editor font (empty family).
    let (term_font_row, term_font_switch) =
        compat::switch_row(&tr(lang, "settings.appearance.terminal_font_custom"));
    term_font_switch.set_active(!state.borrow().appearance.terminal_font_family.is_empty());
    let term_font_button = compat::FontPicker::new();
    term_font_button.set_font_desc(&state.borrow().terminal_font_desc());
    let term_font_picker_row = adw::ActionRow::new();
    term_font_picker_row.set_title(&tr(lang, "settings.appearance.terminal_font_family"));
    term_font_picker_row.add_suffix(term_font_button.widget());
    term_font_picker_row.set_sensitive(term_font_switch.is_active());
    {
        let state = state.clone();
        let term_font_picker_row = term_font_picker_row.clone();
        let term_font_button = term_font_button.clone_ref();
        term_font_switch.connect_active_notify(move |sw| {
            let on = sw.is_active();
            term_font_picker_row.set_sensitive(on);
            let term_font_button = term_font_button.clone_ref();
            with_state_mut(&state, move |s| {
                if on {
                    // Seed with the editor font so the picker shows a real font.
                    let (family, size) = {
                        let a = &s.appearance;
                        (
                            if a.font_family.is_empty() { "Monospace".to_string() } else { a.font_family.clone() },
                            a.font_size,
                        )
                    };
                    {
                        let crate::app_ui::AppState { appearance, store, .. } = &mut *s;
                        appearance.set_terminal_font(store.prefs_mut(), &family, size);
                    }
                    term_font_button.set_font_desc(&s.terminal_font_desc());
                } else {
                    {
                        let crate::app_ui::AppState { appearance, store, .. } = &mut *s;
                        appearance.set_terminal_font(store.prefs_mut(), "", 13.0);
                    }
                }
                s.apply_editor_preferences();
            });
        });
    }
    {
        let state = state.clone();
        term_font_button.connect_changed(move |b| {
            if let Some(desc) = b.font_desc() {
                let family = desc.family().map(|f| f.to_string()).unwrap_or_default();
                let size = (desc.size() as f64 / gtk4::pango::SCALE as f64).clamp(9.0, 24.0);
                with_state_mut(&state, move |s| {
                    let crate::app_ui::AppState { appearance, store, .. } = &mut *s;
                    appearance.set_terminal_font(store.prefs_mut(), &family, size);
                    s.apply_editor_preferences();
                });
            }
        });
    }
    font_group.add(&term_font_row);
    font_group.add(&term_font_picker_row);
    appearance.add(&font_group);

    // `Section("settings.appearance.colors")` — one ColorWellButton per role.
    let colors_group = adw::PreferencesGroup::new();
    colors_group.set_title(&tr(lang, "settings.appearance.colors"));
    for role in crate::settings::AppearanceColorRole::ALL {
        let row = adw::ActionRow::new();
        row.set_title(&tr(lang, role.title_key()));
        row.set_subtitle(&tr(lang, role.detail_key()));
        let well = compat::ColorWell::new();
        {
            let s = state.borrow();
            let (r, g, b, a) = s.appearance.color(s.store.prefs(), role);
            well.set_rgba(&gtk4::gdk::RGBA::new(r as f32, g as f32, b as f32, a as f32));
        }
        {
            let state = state.clone();
            let preview_label = preview_label.clone();
            let palette_refreshing = palette_refreshing.clone();
            let show_preset = show_preset.clone();
            well.connect_changed(move |w| {
                // Preset picks re-set every well — don't re-store the same
                // hexes eleven times over.
                if palette_refreshing.get() {
                    return;
                }
                let rgba = w.rgba();
                let hex = crate::settings::rgba_to_hex_string(
                    rgba.red() as f64,
                    rgba.green() as f64,
                    rgba.blue() as f64,
                    rgba.alpha() as f64,
                );
                let preview_label = preview_label.clone();
                with_state_mut(&state, move |s| {
                    {
                        let crate::app_ui::AppState { appearance, store, .. } = &mut *s;
                        appearance.set_color(store.prefs_mut(), role, &hex);
                    }
                    s.apply_theme();
                    s.rehighlight();
                    apply_syntax_preview(s, &preview_label);
                });
                show_preset();
            });
        }
        row.add_suffix(well.widget());
        color_wells.borrow_mut().push(well);
        colors_group.add(&row);
    }
    appearance.add(&colors_group);
    window.add(&appearance);

    // ── AI ──
    let ai = adw::PreferencesPage::new();
    ai.set_title(&tr(lang, "settings.tab.ai"));
    ai.set_icon_name(Some("starred-symbolic"));
    let agent_group = adw::PreferencesGroup::new();
    agent_group.set_title(&tr(lang, "settings.ai.agent"));
    let current = state.borrow().store.agent_provider();
    let backend_label = gtk4::Label::new(Some(&tr(lang, "settings.ai.backend")));
    backend_label.set_xalign(0.0);
    backend_label.set_margin_start(12);
    backend_label.set_margin_end(12);
    backend_label.set_margin_bottom(6);
    a11y(&backend_label, "pitex.settings.ai.backend", "settings.ai.backend");
    agent_group.add(&backend_label);
    let unavailable = gtk4::Label::new(Some(&tr(lang, "settings.ai.backend_apple_fm_unavailable")));
    unavailable.set_wrap(true);
    unavailable.set_xalign(0.0);
    unavailable.add_css_class("dim-label");
    unavailable.set_margin_start(12);
    unavailable.set_margin_end(12);
    unavailable.set_margin_bottom(8);
    unavailable.set_visible(crate::settings::agent_provider_is_on_device(&current));
    let offered: Vec<&crate::settings::AgentProviderChoice> =
        crate::settings::visible_agent_providers().collect();
    let disabled = state.borrow().store.disabled_backend_ids().unwrap_or_default();
    for choice in &offered {
        let (row, toggle) = compat::switch_row(&tr(lang, choice.label_key));
        toggle.set_active(!disabled.iter().any(|id| id == choice.id));
        let id = choice.id;
        let state = state.clone();
        toggle.connect_active_notify(move |toggle| {
            let enabled = toggle.is_active();
            with_state_mut(&state, move |s| {
                let offered = crate::catalog::gtk_offered();
                let stored = s.store.disabled_backend_ids();
                let current = crate::catalog::DisabledBackends::parse(stored.as_deref(), &offered);
                let next = current.toggled(id, !enabled, &offered);
                if next.ids() == current.ids() {
                    return;
                }
                s.store.set_disabled_backend_ids(next.ids());
                let lang = s.language;
                let notice = tr(lang, "assistant.switched_backend");
                let crate::app_ui::AppState { agent, store, .. } = &mut *s;
                if let Some(agent) = agent.as_mut() {
                    agent.reconcile_enablement(store, &notice);
                }
            });
        });
        agent_group.add(&row);
    }
    agent_group.add(&unavailable);
    let backend_note = gtk4::Label::new(Some(&tr(lang, "settings.ai.backend_note")));
    backend_note.set_wrap(true);
    backend_note.set_xalign(0.0);
    backend_note.add_css_class("dim-label");
    backend_note.set_margin_start(12);
    backend_note.set_margin_end(12);
    backend_note.set_margin_bottom(8);
    agent_group.add(&backend_note);
#[cfg(feature = "modern-gtk")]
fn set_plain_action_row_text(row: &adw::ActionRow, title: &str, subtitle: Option<&str>) {
    row.set_use_markup(false);
    row.set_title(title);
    if let Some(subtitle) = subtitle {
        row.set_subtitle(subtitle);
    }
}

#[cfg(not(feature = "modern-gtk"))]
fn set_plain_action_row_text(row: &adw::ActionRow, title: &str, subtitle: Option<&str>) {
    row.set_title(&gtk4::glib::markup_escape_text(title));
    if let Some(subtitle) = subtitle {
        row.set_subtitle(&gtk4::glib::markup_escape_text(subtitle));
    }
}

    let location = adw::ActionRow::new();
    let runtime_dir = crate::agent::pi_paths::runtime_directory();
    set_plain_action_row_text(
        &location,
        &tr(lang, "settings.ai.location"),
        Some(&runtime_dir.to_string_lossy()),
    );
    agent_group.add(&location);
    let (attach_default_row, attach_default) = compat::switch_row(&tr(lang, "settings.ai.attach_default"));
    attach_default.set_active(state.borrow().store.ai_attach_default());
    {
        let state = state.clone();
        attach_default.connect_active_notify(move |r| {
            let on = r.is_active();
            with_state_mut(&state, move |s| s.store.set_ai_attach_default(on));
        });
    }
    agent_group.add(&attach_default_row);
    // `Toggle("settings.ai.autocompletion")` — Copilot-style ghost text;
    // the completion coordinator re-reads the setting at every fire so
    // the toggle applies without touching the editor.
    let (autocompletion_row, autocompletion) =
        compat::switch_row(&tr(lang, "settings.ai.autocompletion"));
    autocompletion.set_active(state.borrow().store.ai_autocompletion());
    {
        let state = state.clone();
        autocompletion.connect_active_notify(move |r| {
            let on = r.is_active();
            with_state_mut(&state, move |s| {
                s.store.set_ai_autocompletion(on);
                if !on {
                    s.completion.dismiss();
                }
                // The footer's "AI completion off" notice follows the setting.
                s.refresh_footer();
            });
        });
    }
    agent_group.add(&autocompletion_row);
    let (completion_model_row, completion_model) =
        compat::entry_row(&tr(lang, "settings.ai.autocompletion_model"));
    completion_model.set_placeholder_text(Some(&tr(lang, "settings.ai.autocompletion_model_placeholder")));
    completion_model.set_text(&state.borrow().store.ai_autocompletion_model());
    a11y(&completion_model, "pitex.settings.ai.autocompletionModel", "settings.ai.autocompletion_model");
    {
        let state = state.clone();
        completion_model.connect_changed(move |entry| {
            let model = entry.text().to_string();
            with_state_mut(&state, move |s| {
                s.store.set_ai_autocompletion_model(&model);
                s.completion.follow_model(&s.store.ai_autocompletion_model());
                s.refresh_footer();
            });
        });
    }
    agent_group.add(&completion_model_row);
    // `LabeledContent("settings.ai.font_size")` — 10…24pt slider + pt readout
    // + a live preview line, like the Swift settings page.
    let font_row = adw::ActionRow::new();
    font_row.set_title(&tr(lang, "settings.ai.font_size"));
    let font_scale = gtk4::Scale::with_range(gtk4::Orientation::Horizontal, 10.0, 24.0, 1.0);
    font_scale.set_size_request(180, -1);
    font_scale.set_valign(gtk4::Align::Center);
    font_scale.set_draw_value(false);
    font_scale.set_value(state.borrow().store.ai_font_size());
    a11y(&font_scale, "pitex.settings.ai.fontSize", "settings.ai.font_size");
    let font_value = gtk4::Label::new(Some(&format!(
        "{} pt",
        state.borrow().store.ai_font_size() as i64
    )));
    font_value.add_css_class("dim-label");
    font_value.set_width_chars(5);
    font_row.add_suffix(&font_scale);
    font_row.add_suffix(&font_value);
    agent_group.add(&font_row);
    let preview_label = gtk4::Label::new(Some(&tr(lang, "settings.ai.font_preview")));
    preview_label.set_xalign(0.0);
    preview_label.set_wrap(true);
    preview_label.set_margin_start(12);
    preview_label.set_margin_end(12);
    preview_label.set_margin_bottom(8);
    preview_label.set_attributes(Some(&crate::app_ui::font_attrs(
        state.borrow().store.ai_font_size(),
    )));
    {
        let state = state.clone();
        let preview_label = preview_label.clone();
        font_scale.connect_value_changed(move |scale| {
            let size = scale.value().round().clamp(10.0, 24.0);
            font_value.set_text(&format!("{} pt", size as i64));
            preview_label.set_attributes(Some(&crate::app_ui::font_attrs(size)));
            with_state_mut(&state, move |s| {
                s.store.set_ai_font_size(size);
                s.refresh_assistant();
            });
        });
    }
    agent_group.add(&preview_label);
    let login = adw::ActionRow::new();
    login.set_title(&tr(lang, "settings.ai.setup_providers"));
    login.set_activatable(true);
    {
        let state = state.clone();
        login.connect_activated(move |_| with_state_mut(&state, |s| s.run_agent_auth_script(false)));
    }
    agent_group.add(&login);
    let logout = adw::ActionRow::new();
    logout.set_title(&tr(lang, "settings.ai.logout"));
    logout.set_activatable(true);
    {
        let state = state.clone();
        logout.connect_activated(move |_| with_state_mut(&state, |s| s.run_agent_auth_script(true)));
    }
    agent_group.add(&logout);
    // `Button("settings.ai.custom_provider")` — opens models.json.
    let custom_provider = adw::ActionRow::new();
    custom_provider.set_title(&tr(lang, "settings.ai.custom_provider"));
    custom_provider.set_activatable(true);
    custom_provider.connect_activated(|_| {
        if let Ok(path) = crate::agent::pi_paths::configuration_file(true) {
            let _ = app_ports::WorkspaceOpening::open_document(
                &PlatformWorkspaceOpener,
                &path,
            );
        }
    });
    let update_agent = gtk4::Button::with_label(&tr(lang, "settings.ai.update_agent"));
    update_agent.set_valign(gtk4::Align::Center);
    a11y(&update_agent, "pitex.settings.ai.updateAgent", "settings.ai.update_agent");
    custom_provider.add_suffix(&update_agent);
    agent_group.add(&custom_provider);
    let config = adw::ActionRow::new();
    config.set_title(&tr(lang, "settings.ai.open_config"));
    config.set_activatable(true);
    config.connect_activated(|_| {
        if let Ok(path) = crate::agent::pi_paths::configuration_file(false) {
            let _ = app_ports::WorkspaceOpening::open_document(
                &PlatformWorkspaceOpener,
                &path,
            );
        }
    });
    agent_group.add(&config);
    let install = adw::ActionRow::new();
    install.set_widget_name("pitex.settings.ai.runtimeStatus");
    install.set_title(&tr(lang, if crate::agent::app_local_runtime_installed() {
        "settings.ai.reinstall_runtime"
    } else {
        "settings.ai.install_runtime"
    }));
    install.set_subtitle(&tr(lang, "settings.ai.runtime_note"));
    install.set_activatable(true);
    install.connect_activated(move |_| {
        // The install renames the runtime folder aside, which a running agent
        // holds open on Windows: stop it first, as Update does.
        with_app_state_mut(move |s| {
            if crate::agent::pi_installer::installation_in_progress() {
                s.toast(&tr(lang, "settings.ai.updating_agent"));
                return;
            }
            if s.agent.as_ref().is_some_and(|agent| agent.is_running) {
                s.toast(&tr(lang, "settings.ai.update_busy"));
                return;
            }
            if let Some(agent) = s.agent.as_mut() {
                agent.shutdown();
                agent.connection = crate::agent::Connection::Connecting;
            }
            s.refresh_assistant();
            crate::app_ui::install_agent_runtime(true);
        });
    });
    agent_group.add(&install);
    ai.add(&agent_group);

    // `Section("settings.ai.skills")` — installed skills under the agent
    // dir plus an install row (`pi install <source>` on a worker thread).
    let skills_group = adw::PreferencesGroup::new();
    skills_group.set_title(&tr(lang, "settings.ai.skills"));
    let skill_rows: Rc<RefCell<Vec<gtk4::Widget>>> = Rc::new(RefCell::new(Vec::new()));
    // `compat::entry_row` — `adw::EntryRow` needs libadwaita 1.2 but the
    // Ubuntu 22.04 compat build targets 1.1.
    let (install_row, install_entry) = crate::compat::entry_row(&tr(lang, "settings.ai.install_skill"));
    let install_button = gtk4::Button::with_label(&tr(lang, "settings.ai.install"));
    install_button.set_valign(gtk4::Align::Center);
    install_row.add_suffix(&install_button);
    let rebuild: Rc<RefCell<Option<Rc<dyn Fn()>>>> = Rc::new(RefCell::new(None));
    {
        let skills_group = skills_group.clone();
        let skill_rows = skill_rows.clone();
        let install_row = install_row.clone();
        let rebuild = rebuild.clone();
        let cell = rebuild.clone();
        *cell.borrow_mut() = Some(Rc::new(move || {
            for row in skill_rows.borrow_mut().drain(..) {
                skills_group.remove(&row);
            }
            // Re-append the install row last — `add` appends at the end.
            if install_row.parent().is_some() { skills_group.remove(&install_row); }
            for skill in installed_skills() {
                let row = adw::ActionRow::new();
                let subtitle = if skill.builtin {
                    Some(tr(lang, "settings.ai.builtin"))
                } else if !skill.description.is_empty() {
                    Some(skill.description.clone())
                } else {
                    None
                };
                set_plain_action_row_text(&row, &skill.name, subtitle.as_deref());
                if !skill.builtin {
                    let remove = gtk4::Button::with_label(&tr(lang, "settings.ai.remove"));
                    remove.set_valign(gtk4::Align::Center);
                    remove.add_css_class("flat");
                    let path = skill.path.clone();
                    let rebuild = rebuild.clone();
                    remove.connect_clicked(move |_| {
                        let _ = std::fs::remove_dir_all(&path);
                        if let Some(f) = rebuild.borrow().as_ref() {
                            f();
                        }
                    });
                    row.add_suffix(&remove);
                }
                skills_group.add(&row);
                skill_rows.borrow_mut().push(row.upcast());
            }
            if skill_rows.borrow().is_empty() {
                let empty = adw::ActionRow::new();
                empty.set_title(&tr(lang, "settings.ai.no_skills"));
                empty.set_sensitive(false);
                skills_group.add(&empty);
                skill_rows.borrow_mut().push(empty.upcast());
            }
            skills_group.add(&install_row);
        }));
    }
    if let Some(f) = rebuild.borrow().as_ref() {
        f();
    }
    {
        let state = state.clone();
        let install_entry = install_entry.clone();
        SKILLS_REBUILD.with(|t| *t.borrow_mut() = rebuild.borrow().clone());
        install_button.connect_clicked(move |_| {
            let source = install_entry.text().trim().to_string();
            if source.is_empty() {
                return;
            }
            install_entry.set_text("");
            with_state_mut(&state, move |s| s.toast(&tr(lang, "settings.ai.skill_installing")));
            std::thread::spawn(move || {
                let result = crate::agent::pi_installer::install_skill(&source);
                gtk4::glib::MainContext::default().invoke(move || {
                    let message = match &result {
                        Ok(()) => tr(lang, "settings.ai.skill_installed"),
                        Err(e) => tr1(lang, "settings.ai.skill_failed", e),
                    };
                    with_app_state_mut(move |st| st.toast(&message));
                    SKILLS_REBUILD.with(|t| {
                        if let Some(f) = t.borrow().as_ref() {
                            f();
                        }
                    });
                });
            });
        });
    }
    ai.add(&skills_group);
    {
        let state = state.clone();
        let agent_group = agent_group.downgrade();
        let skills_group = skills_group.downgrade();
        let status = install.downgrade();
        update_agent.connect_clicked(move |button| {
            let (Some(agent_group), Some(skills_group), Some(status)) =
                (agent_group.upgrade(), skills_group.upgrade(), status.upgrade()) else { return };
            let button = button.clone();
            let state2 = state.clone();
            // The checks gate the rest, so the whole tail runs in the action.
            with_state_mut(&state, move |s| {
                if crate::agent::pi_installer::installation_in_progress() {
                    s.toast(&tr(lang, "settings.ai.updating_agent"));
                    return;
                }
                if s.agent.as_ref().is_some_and(|agent| agent.is_running) {
                    s.toast(&tr(lang, "settings.ai.update_busy"));
                    return;
                }
                if let Some(agent) = s.agent.as_mut() {
                    agent.shutdown();
                    agent.connection = crate::agent::Connection::Connecting;
                }
                s.refresh_assistant();
                agent_group.set_sensitive(false);
                skills_group.set_sensitive(false);
                button.set_label(&tr(lang, "settings.ai.updating_agent"));
                status.set_subtitle(&tr(lang, "settings.ai.updating_agent"));
                let state = state2;
                gtk4::glib::MainContext::default().spawn_local(async move {
                    let result = gtk4::gio::spawn_blocking(crate::agent::pi_installer::update).await
                        .unwrap_or_else(|_| Err("Agent update worker failed.".into()));
                    let message = match result {
                        Ok(version) => tr1(lang, "settings.ai.agent_updated", &version),
                        Err(error) => error,
                    };
                    button.set_label(&tr(lang, "settings.ai.update_agent"));
                    status.set_subtitle(&message);
                    agent_group.set_sensitive(true);
                    skills_group.set_sensitive(true);
                    with_state_mut(&state, move |s| {
                        if let Some(agent) = s.agent.as_mut() { agent.restart(); }
                        s.refresh_assistant();
                        s.toast(&message);
                    });
                    SKILLS_REBUILD.with(|slot| {
                        if let Some(rebuild) = slot.borrow().as_ref() { rebuild(); }
                    });
                });
            });
        });
    }
    window.add(&ai);

    // ── SSH ──
    // `SSHSettingsPane` — the devices "Open via SSH" can open folders on.
    {
        let ssh_page = adw::PreferencesPage::new();
        ssh_page.set_title(&tr(lang, "settings.tab.ssh"));
        ssh_page.set_icon_name(Some("network-workgroup-symbolic"));
        let group = adw::PreferencesGroup::new();
        group.set_title(&tr(lang, "settings.ssh.connections"));
        group.set_description(Some(&tr(lang, "settings.ssh.note")));
        ssh_page.add(&group);

        // The rows rebuild whenever the store's connection list changes —
        // the SwiftUI `ForEach(store.sshConnections)` redraw. Rows added to
        // a PreferencesGroup are reparented into its internal listbox, so
        // removals must go through the exact widgets `add()` saw.
        let rows: Rc<RefCell<Vec<gtk4::Widget>>> = Rc::new(RefCell::new(Vec::new()));
        let rebuild: Rc<RefCell<Option<Rc<dyn Fn()>>>> = Rc::new(RefCell::new(None));
        *rebuild.borrow_mut() = Some({
            let group = group.clone();
            let window = window.clone();
            let state = state.clone();
            let rebuild = rebuild.clone();
            let rows = rows.clone();
            Rc::new(move || {
                // Drop every row the last pass added.
                for row in rows.borrow_mut().drain(..) {
                    group.remove(&row);
                }
                let connections = state.borrow().store.ssh_connections();
                if connections.is_empty() {
                    let empty = adw::ActionRow::new();
                    empty.set_title(&tr(lang, "settings.ssh.empty"));
                    empty.set_selectable(false);
                    group.add(&empty);
                    rows.borrow_mut().push(empty.upcast());
                }
                for connection in &connections {
                    // The check result is a line under the user@host:port
                    // summary like the Swift `checks[id]` text — not a
                    // suffix, so only the Test and trash buttons sit right.
                    // A PreferencesRow keeps the card styling an ActionRow
                    // would lose inside a plain wrapper box.
                    let row = adw::PreferencesRow::new();
                    a11y(&row, "pitex.settings.ssh.connection", "settings.ssh.connections");
                    let content = gtk4::Box::new(gtk4::Orientation::Horizontal, 12);
                    content.set_margin_start(12);
                    content.set_margin_end(12);
                    content.set_margin_top(8);
                    content.set_margin_bottom(8);
                    let text_col = gtk4::Box::new(gtk4::Orientation::Vertical, 2);
                    text_col.set_hexpand(true);
                    text_col.set_valign(gtk4::Align::Center);
                    let title = gtk4::Label::new(Some(&connection.name));
                    title.set_xalign(0.0);
                    let subtitle =
                        gtk4::Label::new(Some(&crate::remote::connection_summary(connection)));
                    subtitle.set_xalign(0.0);
                    subtitle.add_css_class("dim-label");
                    let status_box = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
                    status_box.set_margin_top(2);
                    status_box.set_visible(false);
                    let status_icon = gtk4::Image::new();
                    status_icon.set_pixel_size(14);
                    status_icon.set_valign(gtk4::Align::Start);
                    let status = gtk4::Label::new(None);
                    status.set_xalign(0.0);
                    status.add_css_class("caption");
                    status.set_wrap(true);
                    status.set_lines(3);
                    status.set_ellipsize(gtk4::pango::EllipsizeMode::End);
                    status_box.append(&status_icon);
                    status_box.append(&status);
                    text_col.append(&title);
                    text_col.append(&subtitle);
                    text_col.append(&status_box);
                    content.append(&text_col);
                    let spinner = gtk4::Spinner::new();
                    spinner.set_visible(false);
                    spinner.set_valign(gtk4::Align::Center);
                    content.append(&spinner);
                    let test = gtk4::Button::with_label(&tr(lang, "settings.ssh.test"));
                    test.set_valign(gtk4::Align::Center);
                    {
                        let connection = connection.clone();
                        let spinner = spinner.clone();
                        let button = test.clone();
                        let test_c = test.clone();
                        let status_box_c = status_box.clone();
                        let status_icon_c = status_icon.clone();
                        let status_c = status.clone();
                        button.connect_clicked(move |_| {
                            // `test(_:)` — `check()` then `which("latexmk")`
                            // off the GTK thread; the result lands via
                            // `MainContext::invoke` inside `test_connection`.
                            spinner.set_visible(true);
                            spinner.start();
                            test_c.set_sensitive(false);
                            let status_box = status_box_c.clone();
                            let status_icon = status_icon_c.clone();
                            let status = status_c.clone();
                            let spinner = spinner.clone();
                            let test = test_c.clone();
                            crate::ssh_ui::test_connection(
                                connection.clone(),
                                lang,
                                Rc::new(move |result| {
                                    spinner.stop();
                                    spinner.set_visible(false);
                                    test.set_sensitive(true);
                                    status_box.set_visible(true);
                                    match result {
                                        Ok(text) => {
                                            status_icon.set_icon_name(Some(
                                                "emblem-ok-symbolic",
                                            ));
                                            status_icon.remove_css_class("error");
                                            status_icon.add_css_class("success");
                                            status.set_text(&text);
                                        }
                                        Err(error) => {
                                            status_icon.set_icon_name(Some(
                                                "dialog-error-symbolic",
                                            ));
                                            status_icon.remove_css_class("success");
                                            status_icon.add_css_class("error");
                                            status.set_text(&error);
                                        }
                                    }
                                }),
                            );
                        });
                    }
                    content.append(&test);
                    let remove = gtk4::Button::from_icon_name("user-trash-symbolic");
                    remove.add_css_class("flat");
                    remove.set_valign(gtk4::Align::Center);
                    crate::compat::initial_tooltip(&remove, &tr(lang, "settings.ssh.remove"));
                    {
                        let state = state.clone();
                        let rebuild = rebuild.clone();
                        let id = connection.id.clone();
                        remove.connect_clicked(move |_| {
                            let (id, rebuild) = (id.clone(), rebuild.borrow().clone());
                            with_state_mut(&state, move |s| {
                                let mut connections = s.store.ssh_connections();
                                connections.retain(|c| c.id != id);
                                s.store.set_ssh_connections(&connections);
                                // The rebuild reads the state, so it runs once this borrow ends.
                                if let Some(run) = rebuild {
                                    gtk4::glib::idle_add_local_once(move || run());
                                }
                            });
                        });
                    }
                    content.append(&remove);
                    row.set_child(Some(&content));
                    group.add(&row);
                    rows.borrow_mut().push(row.upcast());
                }
                let add_row = adw::ActionRow::new();
                let add = gtk4::Button::with_label(&tr(lang, "settings.ssh.add"));
                a11y(&add, "pitex.settings.ssh.add", "settings.ssh.add");
                {
                    let window = window.clone();
                    let rebuild = rebuild.clone();
                    add.connect_clicked(move |_| {
                        let parent = window.clone().upcast::<gtk4::Window>();
                        let rebuild = rebuild.clone();
                        crate::ssh_ui::present_add_connection(
                            &parent,
                            lang,
                            Rc::new(move |_| {
                                if let Some(run) = rebuild.borrow().as_ref() {
                                    run();
                                }
                            }),
                        );
                    });
                }
                add_row.add_suffix(&add);
                add_row.set_selectable(false);
                group.add(&add_row);
                rows.borrow_mut().push(add_row.upcast());
            })
        });
        if let Some(run) = rebuild.borrow().as_ref() {
            run();
        }
        window.add(&ssh_page);
    }

    // ── General ──
    // Settings backup (export/import — the file moves between macOS and
    // Linux/Windows unchanged) plus the update controls. Check GitHub
    // Releases on a worker thread; widgets are touched back on the main
    // loop through `SendWrapper` (they are !Send like every GTK object).
    // The pending UpdateInfo is main-thread `Rc` state shared by the
    // check and install buttons.
    let updates_page = adw::PreferencesPage::new();
    updates_page.set_title(&tr(lang, "settings.tab.general"));
    updates_page.set_icon_name(Some("emblem-system-symbolic"));

    let backup_group = adw::PreferencesGroup::new();
    backup_group.set_title(&tr(lang, "settings.general.section"));
    let export_row = adw::ActionRow::new();
    export_row.set_title(&tr(lang, "settings.general.export"));
    export_row.set_activatable(true);
    a11y(&export_row, "pitex.settings.general.export", "settings.general.export");
    {
        let state = state.clone();
        let window = window.clone();
        export_row.connect_activated(move |row| {
            let row = row.clone();
            let window = window.clone().upcast::<gtk4::Window>();
            let state = state.clone();
            crate::compat::save_file(
                Some(&window),
                &tr(lang, "settings.general.export"),
                Some("pitex-settings.json"),
                move |path| {
                    let json = state.borrow().store.prefs().export_backup();
                    let msg = match std::fs::write(&path, serde_json::to_vec_pretty(&json).unwrap_or_default()) {
                        Ok(()) => tr(lang, "settings.general.exported"),
                        Err(e) => e.to_string(),
                    };
                    row.set_subtitle(&msg);
                },
            );
        });
    }
    backup_group.add(&export_row);
    let import_row = adw::ActionRow::new();
    import_row.set_title(&tr(lang, "settings.general.import"));
    import_row.set_activatable(true);
    a11y(&import_row, "pitex.settings.general.import", "settings.general.import");
    {
        let state = state.clone();
        let window = window.clone();
        import_row.connect_activated(move |row| {
            let row = row.clone();
            let window = window.clone().upcast::<gtk4::Window>();
            let state = state.clone();
            let reload_shortcuts = reload_shortcuts.clone();
            crate::compat::pick_settings_file(
                Some(&window),
                &tr(lang, "settings.general.import"),
                move |path| {
                    // A regular file only: a picked pipe would block the UI thread.
                    let data = match document_session_core::open_regular_file(&path).and_then(
                        |mut file| {
                            let mut data = Vec::new();
                            std::io::Read::read_to_end(&mut file, &mut data).map(|_| data)
                        },
                    ) {
                        Ok(data) => data,
                        Err(e) => return row.set_subtitle(&e.to_string()),
                    };
                    let (row, reload_shortcuts) = (row.clone(), reload_shortcuts.clone());
                    with_state_mut(&state, move |s| {
                        // Bind first — a match scrutinee keeps its
                        // temporaries (the prefs_mut borrow) alive for
                        // the whole match.
                        let result = s.store.prefs_mut().import_backup(&data);
                        let msg = match result {
                            Ok(count) => {
                                s.reload_imported_settings();
                                reload_shortcuts(&s.store);
                                tr1(lang, "settings.general.imported", &count.to_string())
                            }
                            Err(e) => e,
                        };
                        row.set_subtitle(&msg);
                    });
                },
            );
        });
    }
    backup_group.add(&import_row);
    let backup_note = gtk4::Label::new(Some(&tr(lang, "settings.general.note")));
    backup_note.set_xalign(0.0);
    backup_note.set_wrap(true);
    backup_note.add_css_class("dim-label");
    backup_note.set_margin_start(12);
    backup_note.set_margin_bottom(8);
    backup_group.add(&backup_note);
    updates_page.add(&backup_group);

    let update_group = adw::PreferencesGroup::new();
    update_group.set_title(&tr(lang, "settings.updates.section"));

    let version_row = adw::ActionRow::new();
    version_row.set_title(&tr(lang, "settings.updates.current_version"));
    version_row.set_subtitle(&state.borrow().app_version);
    update_group.add(&version_row);

    let check_row = adw::ActionRow::new();
    check_row.set_title(&tr(lang, "settings.updates.check"));
    check_row.set_activatable(true);
    a11y(&check_row, "pitex.settings.updates.check", "settings.updates.check");

    let install_row = adw::ActionRow::new();
    install_row.set_activatable(true);
    install_row.set_visible(false);
    a11y(&install_row, "pitex.settings.updates.install", "settings.updates.install");

    let pending_update: Rc<RefCell<Option<crate::update::UpdateInfo>>> =
        Rc::new(RefCell::new(None));
    UPDATE_ROWS.with(|t| {
        *t.borrow_mut() = Some(UpdateRows {
            check: check_row.downgrade(),
            install: install_row.downgrade(),
            pending: pending_update.clone(),
        });
    });

    {
        let state = state.clone();
        let install_row = install_row.clone();
        check_row.connect_activated(move |row| {
            row.set_sensitive(false);
            install_row.set_sensitive(false);
            row.set_subtitle(&tr(lang, "settings.updates.checking"));
            let version = state.borrow().app_version.clone();
            std::thread::spawn(move || {
                let result = crate::update::check_for_update(&version);
                // `invoke` needs `Send` — only the result crosses; the rows
                // are reached through the main-thread-local weak refs.
                gtk4::glib::MainContext::default().invoke(move || {
                    UPDATE_ROWS.with(|t| {
                        let rows = t.borrow();
                        let Some(rows) = rows.as_ref() else { return };
                        let Some(row) = rows.check.upgrade() else { return };
                        row.set_sensitive(true);
                        if let Some(install) = rows.install.upgrade() {
                            install.set_sensitive(true);
                        }
                        match result {
                            Ok(Some(info)) => {
                                if let Some(install) = rows.install.upgrade() {
                                    install.set_title(&tr1(
                                        lang,
                                        "settings.updates.install_version",
                                        &info.tag,
                                    ));
                                    install.set_visible(true);
                                }
                                row.set_subtitle(&tr1(
                                    lang,
                                    "settings.updates.available",
                                    &info.tag,
                                ));
                                *rows.pending.borrow_mut() = Some(info);
                            }
                            Ok(None) => {
                                row.set_subtitle(&tr(lang, "settings.updates.up_to_date"));
                                *rows.pending.borrow_mut() = None;
                                if let Some(install) = rows.install.upgrade() {
                                    install.set_visible(false);
                                }
                            }
                            Err(e) => {
                                row.set_subtitle(&tr1(lang, "settings.updates.failed", &e))
                            }
                        }
                    });
                });
            });
        });
    }
    update_group.add(&check_row);

    {
        let check_row = check_row.clone();
        install_row.connect_activated(move |row| {
            let Some(info) = pending_update.borrow().clone() else { return };
            row.set_sensitive(false);
            check_row.set_sensitive(false);
            row.set_subtitle(&tr(lang, "settings.updates.downloading"));
            std::thread::spawn(move || {
                let outcome = crate::update::download_and_install(&info);
                gtk4::glib::MainContext::default().invoke(move || {
                    let exit = matches!(outcome, Ok(crate::update::InstallOutcome::ExitRequested));
                    // The installer must be released even if Settings was closed.
                    if exit {
                        crate::app_ui::request_exit_for_update();
                    }
                    UPDATE_ROWS.with(|t| {
                        let rows = t.borrow();
                        let Some(rows) = rows.as_ref() else { return };
                        let Some(row) = rows.install.upgrade() else { return };
                        if let Some(check) = rows.check.upgrade() {
                            check.set_sensitive(true);
                        }
                        // An exit for the update can still be canceled at
                        // the unsaved-changes prompt; Install stays usable.
                        row.set_sensitive(exit || outcome.is_err());
                        match outcome {
                            Ok(crate::update::InstallOutcome::ExitRequested) => row.set_subtitle(""),
                            Ok(crate::update::InstallOutcome::AwaitingRestart) => {
                                row.set_subtitle(&tr(lang, "settings.updates.installed"));
                            }
                            Ok(crate::update::InstallOutcome::HandedToTerminal) => {
                                row.set_subtitle(&tr(
                                    lang,
                                    "settings.updates.install_terminal",
                                ));
                            }
                            Ok(crate::update::InstallOutcome::ManualFallback) => {
                                row.set_subtitle(&tr(lang, "settings.updates.manual"));
                            }
                            Err(e) => {
                                row.set_subtitle(&tr1(lang, "settings.updates.failed", &e))
                            }
                        }
                    });
                });
            });
        });
    }
    update_group.add(&install_row);

    let (auto_row, auto_switch) = compat::switch_row(&tr(lang, "settings.updates.auto_install"));
    auto_switch.set_active(state.borrow().store.auto_install_updates());
    a11y(&auto_switch, "pitex.settings.updates.autoInstall", "settings.updates.auto_install");
    {
        let state = state.clone();
        auto_switch.connect_active_notify(move |r| {
            let on = r.is_active();
            with_state_mut(&state, move |s| s.store.set_auto_install_updates(on));
        });
    }
    update_group.add(&auto_row);
    updates_page.add(&update_group);
    window.add(&updates_page);

    window.present();
}

/// Settings → Keyboard Shortcuts: one row per `keybindings::COMMANDS` entry.
/// The shortcut button records the next chord (Esc cancels, Backspace or
/// Delete unbinds); every change re-registers the app accelerators at once.
/// Returns a closure that re-reads and applies the keymap after a settings import.
fn shortcuts_page(
    window: &adw::PreferencesWindow,
    state: &Rc<RefCell<AppState>>,
    lang: &'static str,
    app: Option<gtk4::Application>,
) -> Rc<dyn Fn(&crate::settings::SettingsStore)> {
    use crate::keybindings::{self, Keymap, COMMANDS};
    let page = adw::PreferencesPage::new();
    page.set_title(&tr(lang, "settings.tab.shortcuts"));
    page.set_icon_name(Some("preferences-desktop-keyboard-shortcuts-symbolic"));
    let group = adw::PreferencesGroup::new();
    group.set_description(Some(&tr(lang, "settings.shortcuts.note")));
    let rows: Rc<Vec<(&'static str, adw::ActionRow, gtk4::Button, gtk4::Button)>> = Rc::new(
        COMMANDS
            .iter()
            .map(|(id, title, _)| {
                let row = adw::ActionRow::new();
                row.set_title(&tr(lang, title));
                let record = gtk4::Button::new();
                record.set_valign(gtk4::Align::Center);
                let reset = gtk4::Button::from_icon_name("edit-undo-symbolic");
                reset.set_valign(gtk4::Align::Center);
                reset.add_css_class("flat");
                compat::initial_tooltip(&reset, &tr(lang, "settings.shortcuts.reset"));
                row.add_suffix(&record);
                row.add_suffix(&reset);
                group.add(&row);
                (*id, row, record, reset)
            })
            .collect(),
    );
    let keymap = Rc::new(RefCell::new(keybindings::load(&state.borrow().store)));
    let recording: Rc<std::cell::Cell<Option<&'static str>>> = Rc::default();
    let reset_group = adw::PreferencesGroup::new();
    let reset_all = gtk4::Button::with_label(&tr(lang, "settings.shortcuts.reset_all"));
    reset_all.set_halign(gtk4::Align::End);
    // `note` is (row id, text) for the row whose new shortcut came from others.
    let refresh: Rc<dyn Fn(Option<(&'static str, String)>)> = {
        let (rows, keymap, recording, reset_all) =
            (rows.clone(), keymap.clone(), recording.clone(), reset_all.clone());
        Rc::new(move |note| {
            let keymap = keymap.borrow();
            reset_all.set_sensitive(!keymap.overrides().is_empty());
            for (id, row, record, reset) in rows.iter() {
                let accels = keymap.accels(id);
                record.set_label(&if recording.get() == Some(*id) {
                    tr(lang, "settings.shortcuts.record")
                } else if accels.is_empty() {
                    tr(lang, "settings.shortcuts.none")
                } else {
                    keybindings::label(&accels)
                });
                // Hidden by opacity so the shortcut buttons stay in one column.
                let overridden = keymap.is_overridden(id);
                reset.set_opacity(if overridden { 1.0 } else { 0.0 });
                reset.set_sensitive(overridden);
                row.set_subtitle(note.as_ref().filter(|(at, _)| at == id).map_or("", |(_, text)| text.as_str()));
            }
        })
    };
    type Change = Box<dyn FnOnce(&mut Keymap) -> Vec<&'static str>>;
    let edit: Rc<dyn Fn(&'static str, Change)> = {
        let (state, app, keymap, refresh) = (state.clone(), app.clone(), keymap.clone(), refresh.clone());
        Rc::new(move |id, change| {
            let lost = change(&mut keymap.borrow_mut());
            let overrides = keymap.borrow().overrides().clone();
            with_state_mut(&state, move |s| s.store.set_keybinding_overrides(&overrides));
            if let Some(app) = &app {
                keybindings::apply(app, &keymap.borrow());
            }
            let titles: Vec<String> = lost
                .iter()
                .filter_map(|lost| COMMANDS.iter().find(|(id, _, _)| id == lost))
                .map(|(_, title, _)| tr(lang, title))
                .collect();
            refresh((!titles.is_empty()).then(|| (id, tr1(lang, "settings.shortcuts.moved", &titles.join(", ")))));
        })
    };
    for (id, _, record, reset) in rows.iter() {
        let id = *id;
        {
            let (recording, refresh) = (recording.clone(), refresh.clone());
            record.connect_clicked(move |_| {
                recording.set(if recording.get() == Some(id) { None } else { Some(id) });
                refresh(None);
            });
        }
        let (edit, recording) = (edit.clone(), recording.clone());
        reset.connect_clicked(move |_| {
            recording.set(None);
            edit(id, Box::new(move |keys| keys.reset(id)));
        });
    }
    // Switching away from the Keyboard Shortcuts tab cancels recording so
    // typing in other tabs is never swallowed.
    {
        let (recording, refresh, page_weak) = (recording.clone(), refresh.clone(), page.downgrade());
        window.connect_visible_page_notify(move |win| {
            if recording.get().is_some()
                && win.visible_page().as_ref().map(|p| p.upcast_ref::<gtk4::Widget>())
                    != page_weak.upgrade().as_ref().map(|p| p.upcast_ref::<gtk4::Widget>())
            {
                recording.set(None);
                refresh(None);
            }
        });
    }
    // Capture phase: the chord reaches the recorder before any widget or
    // accelerator in this window.
    let keys = gtk4::EventControllerKey::new();
    keys.set_propagation_phase(gtk4::PropagationPhase::Capture);
    {
        let (recording, refresh, edit, keymap, win_weak, page_weak) = (
            recording.clone(),
            refresh.clone(),
            edit.clone(),
            keymap.clone(),
            window.downgrade(),
            page.downgrade(),
        );
        keys.connect_key_pressed(move |_, key, keycode, mods| {
            use gtk4::gdk::Key;
            let Some(id) = recording.get() else {
                return gtk4::glib::Propagation::Proceed;
            };
            let on_page = win_weak
                .upgrade()
                .zip(page_weak.upgrade())
                .is_some_and(|(w, p)| w.visible_page().as_ref() == Some(p.upcast_ref()));
            if !on_page {
                recording.set(None);
                refresh(None);
                return gtk4::glib::Propagation::Proceed;
            }
            let mods = mods & gtk4::accelerator_get_default_mod_mask();
            if mods.is_empty() && key == Key::Escape {
                recording.set(None);
                refresh(None);
            } else if mods.is_empty() && matches!(key, Key::BackSpace | Key::Delete | Key::KP_Delete) {
                recording.set(None);
                edit(id, Box::new(move |keys| {
                    keys.unbind(id);
                    Vec::new()
                }));
            } else {
                // Use the unshifted keyval when Shift is held so Ctrl+Shift+'
                // matches `<Control><Shift>apostrophe` instead of `quotedbl`.
                let base_key = if mods.contains(gtk4::gdk::ModifierType::SHIFT_MASK) {
                    gtk4::gdk::Display::default()
                        .and_then(|d| d.map_keycode(keycode))
                        .and_then(|entries| entries.into_iter().find(|(k, _)| k.level() == 0).map(|(_, kv)| kv))
                        .unwrap_or(key)
                } else {
                    key
                };
                if let Some(accel) = keybindings::canonical(&gtk4::accelerator_name(base_key, mods)) {
                    recording.set(None);
                    if keymap.borrow().is_reserved(&accel) {
                        refresh(Some((id, format!("{} is reserved", keybindings::label(&[accel])))));
                    } else {
                        edit(id, Box::new(move |keys| keys.assign(id, &accel)));
                    }
                }
            }
            // A lone modifier or an unmodified key keeps listening.
            gtk4::glib::Propagation::Stop
        });
    }
    window.add_controller(keys);
    page.add(&group);
    {
        let recording = recording.clone();
        reset_all.connect_clicked(move |_| {
            recording.set(None);
            edit("", Box::new(|keys| {
                keys.reset_all();
                Vec::new()
            }));
        });
    }
    reset_group.add(&reset_all);
    page.add(&reset_group);
    window.add(&page);
    refresh(None);
    Rc::new(move |store| {
        *keymap.borrow_mut() = keybindings::load(store);
        if let Some(app) = &app {
            keybindings::apply(app, &keymap.borrow());
        }
        refresh(None);
    })
}

fn tr1(lang: &str, key: &str, arg: &str) -> String {
    crate::l10n::tr1(lang, key, arg)
}

/// `SyntaxPreview` — the six styled sample lines rendered in the palette and
/// the editor font, over the editor-background role color.
fn apply_syntax_preview(
    state: &AppState,
    label: &gtk4::Label,
) {
    use crate::settings::AppearanceColorRole as R;
    let prefs = state.store.prefs();
    // Pango `foreground` takes #RRGGBB; translucency rides in `alpha`.
    let span_attrs = |role: R| {
        let (r, g, b, a) = state.appearance.color(prefs, role);
        let c = |v: f64| (v.clamp(0.0, 1.0) * 255.0).round() as u32;
        let mut attrs = format!("foreground=\"#{:02X}{:02X}{:02X}\"", c(r), c(g), c(b));
        if a < 1.0 {
            attrs += &format!(" alpha=\"{}\"", (a.clamp(0.0, 1.0) * 65535.0).round() as u32);
        }
        attrs
    };
    // `styled(_:_:)` — words take roles[min(index, count-1)].
    let styled = |text: &str, roles: &[R]| -> String {
        text.split(' ')
            .enumerate()
            .map(|(i, word)| {
                let role = roles[i.min(roles.len() - 1)];
                format!(
                    "<span {}>{}</span>",
                    span_attrs(role),
                    gtk4::glib::markup_escape_text(word)
                )
            })
            .collect::<Vec<_>>()
            .join(" ")
    };
    let lines = [
        styled("\\documentclass{article}", &[R::Commands, R::BodyText]),
        styled("% A comment", &[R::Comments]),
        styled("\\begin{equation}", &[R::Environments]),
        styled("  E = mc^2", &[R::Math]),
        styled("\\end{equation}", &[R::Environments]),
        styled(
            "Body text with \\textbf{braces}.",
            &[R::BodyText, R::Commands, R::Braces],
        ),
    ];
    label.set_markup(&format!(
        "<span font_desc=\"{}\">{}</span>",
        gtk4::glib::markup_escape_text(&state.appearance.font_description()),
        lines.join("\n")
    ));
    // `.background(Color(appearance.color(for: .editorBackground)))` with the
    // rounded, lightly-stroked border.
    let (r, g, b, a) = state
        .appearance
        .color(prefs, R::EditorBackground);
    PREVIEW_CSS.with(|cell| {
        let provider = cell.get_or_init(|| {
            let p = gtk4::CssProvider::new();
            if let Some(display) = gtk4::gdk::Display::default() {
                gtk4::style_context_add_provider_for_display(
                    &display,
                    &p,
                    gtk4::STYLE_PROVIDER_PRIORITY_APPLICATION,
                );
            }
            p
        });
        provider.load_from_data(&format!(
            "box.pitex-syntax-preview {{ background: rgba({},{},{},{}); border-radius: 6px; \
             border: 1px solid alpha(currentColor, 0.3); padding: 10px; }}",
            (r * 255.0).round() as u32,
            (g * 255.0).round() as u32,
            (b * 255.0).round() as u32,
            a
        ));
    });
}

thread_local! {
    static PREVIEW_CSS: std::cell::OnceCell<gtk4::CssProvider> = std::cell::OnceCell::new();
    /// Weak handles to the settings Updates rows — worker threads post their
    /// results through `MainContext::invoke` and paint them here, since the
    /// widgets themselves are !Send and can't cross the boundary.
    static UPDATE_ROWS: RefCell<Option<UpdateRows>> = const { RefCell::new(None) };
    /// The skills list rebuild closure — the install worker posts back
    /// through `MainContext::invoke` (Send), so the !Send `Rc` lives here
    /// like `UPDATE_ROWS`.
    static SKILLS_REBUILD: RefCell<Option<Rc<dyn Fn()>>> = const { RefCell::new(None) };
}

struct UpdateRows {
    check: gtk4::glib::WeakRef<adw::ActionRow>,
    install: gtk4::glib::WeakRef<adw::ActionRow>,
    pending: Rc<RefCell<Option<crate::update::UpdateInfo>>>,
}
/// One installed skill row — parsed from `SKILL.md` frontmatter.
struct SkillRow {
    name: String,
    description: String,
    builtin: bool,
    path: PathBuf,
}

/// Skill directory names shipped inside the app bundle — the same set
/// `pi_installer::install_bundled_skills` copies (no remove button).
const BUNDLED_SKILLS: [&str; 8] = [
    "citation-management",
    "scientific-writing",
    "submission-preflight",
    "humanizer",
    "latex-compile",
    "latex-doctor",
    "scispace",
    "texlive-runtime-installer",
];

/// Subdirs of `pi_paths::skills_directory()` containing a `SKILL.md`.
fn installed_skills() -> Vec<SkillRow> {
    let mut skills = Vec::new();
    let Ok(entries) = std::fs::read_dir(crate::agent::pi_paths::skills_directory()) else {
        return skills;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let dir_name = entry.file_name().to_string_lossy().into_owned();
        let skill_md = path.join("SKILL.md");
        if !skill_md.is_file() {
            continue;
        }
        let (name, description) = skill_frontmatter(&skill_md);
        skills.push(SkillRow {
            name: name.unwrap_or(dir_name.clone()),
            description,
            builtin: BUNDLED_SKILLS.contains(&dir_name.as_str()),
            path,
        });
    }
    skills.sort_by(|a, b| a.name.cmp(&b.name));
    skills
}

/// `name:`/`description:` from a `SKILL.md` YAML frontmatter block — a
/// simple line parse (no serde_yaml): `description: |` block scalars take
/// their first indented line.
fn skill_frontmatter(path: &PathBuf) -> (Option<String>, String) {
    let Ok(text) = std::fs::read_to_string(path) else {
        return (None, String::new());
    };
    let mut name = None;
    let mut description = String::new();
    let mut in_frontmatter = false;
    let mut block_scalar = false;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed == "---" {
            if in_frontmatter {
                break;
            }
            in_frontmatter = true;
            continue;
        }
        if !in_frontmatter {
            continue;
        }
        if block_scalar {
            if line.starts_with(' ') || line.starts_with('\t') {
                if !trimmed.is_empty() {
                    description = trimmed.to_string();
                }
            }
            block_scalar = false;
            continue;
        }
        if let Some(value) = trimmed.strip_prefix("name:") {
            name = Some(value.trim().trim_matches('"').trim_matches('\'').to_string());
        } else if let Some(value) = trimmed.strip_prefix("description:") {
            let value = value.trim();
            if value == "|" || value == ">" {
                block_scalar = true;
            } else {
                description = value.trim_matches('"').trim_matches('\'').to_string();
            }
        }
    }
    (name, description)
}

/// Handler checks that need an `AppState`, which only `app_ui` can build;
/// its GTK test module calls these.
#[cfg(test)]
#[allow(dead_code)]
pub(crate) mod busy_state_tests {
    use super::*;

    fn find(root: &gtk4::Widget, name: &str) -> Option<gtk4::Widget> {
        if root.widget_name() == name { return Some(root.clone()); }
        let mut child = root.first_child();
        while let Some(widget) = child {
            if let Some(found) = find(&widget, name) { return Some(found); }
            child = widget.next_sibling();
        }
        None
    }

    fn pump() {
        let context = gtk4::glib::MainContext::default();
        for _ in 0..20 {
            while context.pending() { context.iteration(false); }
            std::thread::sleep(std::time::Duration::from_millis(15));
        }
    }

    /// A settings switch flipped while a callback up the stack holds the
    /// app state was dropped; it must land once that borrow ends.
    pub(crate) fn settings_switch_flipped_under_a_borrow_is_saved(state: &Rc<RefCell<AppState>>) {
        let parent = gtk4::Window::new();
        show_settings(state, &parent);
        let window = gtk4::Window::list_toplevels().into_iter()
            .find_map(|w| w.downcast::<adw::PreferencesWindow>().ok()).unwrap();
        let switch = find(window.upcast_ref(), "pitex.settings.synctex.inverseHighlight").unwrap()
            .downcast::<gtk4::Switch>().unwrap();
        let before = state.borrow().store.inverse_sync_highlight();
        {
            let _held = state.borrow_mut();
            switch.set_active(!before);
        }
        pump();
        assert_eq!(state.borrow().store.inverse_sync_highlight(), !before, "the flip was dropped");
        window.close();
    }
}

#[cfg(test)]
mod skill_frontmatter_tests {
    use super::skill_frontmatter;

    #[test]
    fn parses_inline_and_block_scalar_descriptions() {
        let dir = std::env::temp_dir().join(format!("pitex-skill-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("SKILL.md");
        std::fs::write(
            &path,
            "---\nname: humanizer\ndescription: |\n  Rewrite AI-sounding text.\nlicense: MIT\n---\n",
        )
        .unwrap();
        let (name, description) = skill_frontmatter(&path);
        assert_eq!(name.as_deref(), Some("humanizer"));
        assert_eq!(description, "Rewrite AI-sounding text.");
        std::fs::write(
            &path,
            "---\nname: \"latex-doctor\"\ndescription: Detect TeX tools.\n---\n",
        )
        .unwrap();
        let (name, description) = skill_frontmatter(&path);
        assert_eq!(name.as_deref(), Some("latex-doctor"));
        assert_eq!(description, "Detect TeX tools.");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// The resumable conversations of the current project, newest first, with a
/// title search. Each row shows its age and owning backend; another
/// backend's rows say where they open. A lazy `ListView`, so 500 rows stay
/// fast. Takes the list by value: `refresh_assistant` calls this while it
/// holds the app state, so only the row activation touches `STATE`.
pub(crate) fn show_session_history(
    anchor: &gtk4::Button,
    sessions: Vec<crate::agent::AgentSessionSummary>,
    active: String,
    lang: &'static str,
) {
    let popover = gtk4::Popover::new();
    let column = gtk4::Box::new(gtk4::Orientation::Vertical, 6);
    column.set_width_request(380);
    column.set_margin_top(6);
    column.set_margin_bottom(6);
    column.set_margin_start(6);
    column.set_margin_end(6);
    let search = gtk4::SearchEntry::new();
    search.set_placeholder_text(Some(&tr(lang, "assistant.history_search")));
    a11y(&search, "pitex.assistant.historySearch", "assistant.history_search");
    column.append(&search);

    let sessions = std::rc::Rc::new(sessions);
    let now = std::time::SystemTime::now();
    // Items are indices into `sessions`.
    let indices: Vec<String> = (0..sessions.len()).map(|i| i.to_string()).collect();
    let model = gtk4::StringList::new(&indices.iter().map(String::as_str).collect::<Vec<_>>());
    let index_of = |item: &gtk4::glib::Object| -> Option<usize> {
        item.downcast_ref::<gtk4::StringObject>()?.string().parse().ok()
    };
    let filter = {
        let sessions = sessions.clone();
        let search = search.clone();
        gtk4::CustomFilter::new(move |item| {
            index_of(item)
                .and_then(|i| sessions.get(i))
                .is_some_and(|session| crate::agent::session_matches(&session.title, &search.text()))
        })
    };
    let filtered = gtk4::FilterListModel::new(Some(model), Some(filter.clone()));
    let selection = gtk4::SingleSelection::new(Some(filtered.clone()));
    selection.set_autoselect(true);
    let factory = gtk4::SignalListItemFactory::new();
    {
        let sessions = sessions.clone();
        let active = active.clone();
        factory.connect_bind(move |_, object| {
            let item = object.downcast_ref::<gtk4::ListItem>().unwrap();
            let Some(session) = item.item().as_ref().and_then(index_of).and_then(|i| sessions.get(i)) else { return };
            item.set_child(Some(&session_history_row(session, &active, now, lang)));
        });
    }
    factory.connect_unbind(|_, object| {
        object.downcast_ref::<gtk4::ListItem>().unwrap().set_child(None::<&gtk4::Widget>);
    });
    let list = gtk4::ListView::new(Some(selection.clone()), Some(factory));
    list.set_single_click_activate(true);
    a11y(&list, "pitex.assistant.historyList", "assistant.history");
    {
        let popover = popover.clone();
        let sessions = sessions.clone();
        let filtered = filtered.clone();
        list.connect_activate(move |_, position| {
            let Some(session) = filtered.item(position).as_ref().and_then(index_of).and_then(|i| sessions.get(i)).cloned()
            else {
                return;
            };
            popover.popdown();
            with_app_state_mut(move |st| {
                let crate::app_ui::AppState { agent, store, .. } = &mut *st;
                if let Some(agent) = agent.as_mut() {
                    agent.open_session(&session, store, lang);
                }
                st.refresh_assistant();
            });
        });
    }
    let empty = gtk4::Label::new(Some(&tr(
        lang,
        if sessions.is_empty() { "assistant.history_empty" } else { "assistant.history_no_match" },
    )));
    empty.add_css_class("dim-label");
    empty.set_margin_top(16);
    empty.set_margin_bottom(16);
    empty.set_visible(sessions.is_empty());
    {
        let filter = filter.clone();
        let filtered = filtered.clone();
        let empty = empty.clone();
        search.connect_search_changed(move |_| {
            filter.changed(gtk4::FilterChange::Different);
            empty.set_visible(filtered.n_items() == 0);
        });
    }
    // Return opens the highlighted row; Up and Down move the highlight while typing goes on filtering.
    {
        let list = list.clone();
        let selection = selection.clone();
        search.connect_activate(move |_| {
            if selection.selected() != gtk4::INVALID_LIST_POSITION {
                list.emit_by_name::<()>("activate", &[&selection.selected()]);
            }
        });
    }
    {
        let keys = gtk4::EventControllerKey::new();
        let list = list.clone();
        let selection = selection.clone();
        keys.connect_key_pressed(move |_, key, _, _| {
            let step: i64 = match key {
                gtk4::gdk::Key::Down => 1,
                gtk4::gdk::Key::Up => -1,
                _ => return gtk4::glib::Propagation::Proceed,
            };
            let count = i64::from(selection.n_items());
            if count > 0 {
                let current = selection.selected();
                let next = if current == gtk4::INVALID_LIST_POSITION { 0 } else { (i64::from(current) + step).clamp(0, count - 1) };
                selection.set_selected(next as u32);
                // GtkListBase's own action (GTK 4.0+); `ListView::scroll_to` needs 4.12.
                let _ = list.activate_action("list.scroll-to-item", Some(&(next as u32).to_variant()));
            }
            gtk4::glib::Propagation::Stop
        });
        search.add_controller(keys);
    }
    let scroll = gtk4::ScrolledWindow::new();
    scroll.set_policy(gtk4::PolicyType::Never, gtk4::PolicyType::Automatic);
    scroll.set_min_content_height(320);
    scroll.set_max_content_height(320);
    scroll.set_min_content_width(380);
    scroll.set_child(Some(&list));
    column.append(&empty);
    column.append(&scroll);
    popover.set_child(Some(&column));
    popover.set_parent(anchor);
    popover.connect_closed(|p| p.unparent());
    popover.popup();
    search.grab_focus();
}

/// One history row: the title on one line; age and backend badge below.
fn session_history_row(
    session: &crate::agent::AgentSessionSummary,
    active: &str,
    now: std::time::SystemTime,
    lang: &str,
) -> gtk4::Box {
    let row = gtk4::Box::new(gtk4::Orientation::Vertical, 2);
    row.set_margin_top(4);
    row.set_margin_bottom(4);
    row.set_margin_start(6);
    row.set_margin_end(6);
    let title = gtk4::Label::new(Some(&session.title));
    title.set_xalign(0.0);
    title.set_single_line_mode(true);
    title.set_ellipsize(gtk4::pango::EllipsizeMode::End);
    title.set_max_width_chars(48);
    row.append(&title);
    let meta = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
    let when = gtk4::Label::new(Some(&crate::agent::relative_time(lang, now, session.modified)));
    when.add_css_class("dim-label");
    when.add_css_class("caption");
    meta.append(&when);
    let source = crate::agent::session_source_label(session.source);
    let badge = gtk4::Label::new(Some(source));
    badge.add_css_class("caption");
    badge.add_css_class("pitex-history-badge");
    meta.append(&badge);
    let foreign = session.source != active;
    let mut spoken = format!("{}, {}, {}", session.title, when.text(), source);
    if foreign {
        // Another backend's chat: picking it switches the backend first.
        let opens = crate::l10n::tr1(lang, "assistant.history_other_backend", source);
        let note = gtk4::Label::new(Some(&opens));
        note.add_css_class("dim-label");
        note.add_css_class("caption");
        meta.append(&note);
        badge.add_css_class("pitex-history-badge-other");
        row.set_tooltip_text(Some(&opens));
        spoken = format!("{spoken}, {opens}");
    }
    row.append(&meta);
    row.update_property(&[gtk4::accessible::Property::Label(&spoken)]);
    row
}

/// What a completion row inserts.
#[derive(Clone)]
enum CompletionPick {
    Command(String),
    Mention(crate::composer::Mention, String),
}

fn picks_len(list: &gtk4::ListBox) -> i32 {
    let mut count = 0;
    while list.row_at_index(count).is_some() {
        count += 1;
    }
    count
}

/// True when a clipboard paste in the assistant composer carries only an image
/// and should become an image chip instead of pasting text or files.
fn should_intercept_composer_image_paste(formats: &gtk4::gdk::ContentFormats) -> bool {
    formats.contains_type(gtk4::gdk::Texture::static_type())
        && !formats.contain_mime_type("text/plain")
        && !formats.contain_mime_type("text/plain;charset=utf-8")
        && !formats.contains_type(gtk4::glib::Type::STRING)
        && !formats.contains_type(gtk4::gdk::FileList::static_type())
}

#[cfg(test)]
mod wave3b_pane_tests {
    use super::*;
    use std::time::{Duration, Instant};

    /// R14W-53: clipboards that carry UTF-8 text, GString, or FileList alongside
    /// a bitmap preview (Office, browsers) must paste normally rather than attach
    /// an image chip.
    #[test]
    fn composer_image_paste_only_intercepts_image_only_clipboards() {
        let formats = |types: &[gtk4::glib::Type], mimes: &[&str]| {
            let mut builder = gtk4::gdk::ContentFormatsBuilder::new();
            for &ty in types {
                builder = builder.add_type(ty);
            }
            for &mime in mimes {
                builder = builder.add_mime_type(mime);
            }
            builder.build()
        };
        let texture = gtk4::gdk::Texture::static_type();
        let file_list = gtk4::gdk::FileList::static_type();
        let gstring = gtk4::glib::Type::STRING;

        assert!(should_intercept_composer_image_paste(&formats(&[texture], &[])));
        assert!(should_intercept_composer_image_paste(&formats(&[texture], &["image/png"])));
        assert!(!should_intercept_composer_image_paste(&formats(&[], &["text/plain"])));
        assert!(!should_intercept_composer_image_paste(&formats(&[texture], &["text/plain"])));
        assert!(!should_intercept_composer_image_paste(&formats(
            &[texture],
            &["text/plain;charset=utf-8", "image/png"],
        )));
        assert!(!should_intercept_composer_image_paste(&formats(&[texture, gstring], &[])));
        assert!(!should_intercept_composer_image_paste(&formats(&[texture, file_list], &[])));
    }

    /// R6-41: normal shell exits respawn indefinitely; rapid consecutive crashes
    /// stop after MAX_FAST_EXITS so a broken `$SHELL` never spins.
    #[test]
    fn shell_respawn_guard_respawns_normal_exits_and_caps_rapid_crash_loops() {
        let t0 = Instant::now();
        let mut guard = ShellRespawnGuard::new(t0);
        // Normal exit after running a sign-in script (> 500ms) always respawns.
        let t1 = t0 + Duration::from_secs(2);
        assert!(guard.should_respawn(t1));
        // Even a quick exit right after (e.g. fast `bash script && exit`) respawns.
        let t2 = t1 + Duration::from_millis(50);
        assert!(guard.should_respawn(t2));
        let t3 = t2 + Duration::from_millis(50);
        assert!(guard.should_respawn(t3));
        // Third rapid consecutive exit stops respawning.
        let t4 = t3 + Duration::from_millis(50);
        assert!(!guard.should_respawn(t4));
        // Once enough time passes, respawning is allowed again.
        let t5 = t4 + Duration::from_secs(2);
        assert!(guard.should_respawn(t5));
    }

    /// R6B-38: `git_change_row_with_openable` omits the Open File button when
    /// the change is outside the open subproject.
    #[test]
    #[ignore = "requires a GTK display (use xvfb-run)"]
    fn git_change_row_omits_open_button_when_not_openable() {
        gtk4::init().unwrap();
        let change = GitChange {
            path: "notes.tex".into(),
            original_path: None,
            kind: GitChangeKind::Modified,
            staged: false,
        };
        let has_open_button = |row: &gtk4::Box| {
            let mut child = row.first_child();
            while let Some(widget) = child {
                if let Ok(btn) = widget.clone().downcast::<gtk4::Button>() {
                    if btn.icon_name().as_deref() == Some("document-open-symbolic") {
                        return true;
                    }
                }
                child = widget.next_sibling();
            }
            false
        };
        assert!(has_open_button(&git_change_row_with_openable(&change, "en", true)));
        assert!(!has_open_button(&git_change_row_with_openable(&change, "en", false)));
    }
}
