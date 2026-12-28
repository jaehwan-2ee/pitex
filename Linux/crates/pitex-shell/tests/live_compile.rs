//! Live-compile scheduler bridge — model-level integration tests:
//! real edit → coalesced debounce → auto-save → isolated `.pitex-live`
//! build, own-save non-retriggering, stale log/completion suppression,
//! orphan-completion busy release, and the `{outdir}` requirement for
//! arbitrary custom commands. Build commands are hermetic `/bin/sh`
//! one-liners — no TeX install needed.

#![cfg(unix)]

use build_core::{BuildEvent, BuildID, BuildLifecycle, BuildLogChannel, BuildLogEntry, BuildOutcome};
use document_session_core::DocumentMutation;
use pitex_shell::model::{
    ConsoleSection, WorkspaceBuildState, WorkspaceMessage, WorkspaceModel,
};
use pitex_shell::settings::{Preferences, SettingsStore};
use settings_feature::ShellExecutionPreference;
use pitex_shell::synctex::SyncTeXBinding;
use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "pitex-shell-live-compile-{tag}-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
    fn path(&self) -> &Path {
        &self.0
    }
    fn join(&self, rest: &str) -> PathBuf {
        self.0.join(rest)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn write(path: &Path, text: &str) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(path, text).unwrap();
}

/// Feeds results back into the model like the GTK dispatch until `want`
/// matches; the matching message is returned.
fn pump(
    model: &mut WorkspaceModel,
    rx: &Receiver<WorkspaceMessage>,
    want: impl Fn(&WorkspaceMessage) -> bool,
) -> WorkspaceMessage {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let message = rx
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .expect("a workspace message arrived before the deadline");
        match &message {
            WorkspaceMessage::SaveFinished { path, result } => {
                model.apply_save_finished(path, result.clone());
            }
            WorkspaceMessage::BuildEvent { build, event } => {
                model.apply_build_event(build, event.clone())
            }
            _ => {}
        }
        if want(&message) {
            return message;
        }
    }
}

/// Applies `text` appended at the end of `path`'s open session — the
/// same mutation path the editor adapter drives.
fn edit(model: &mut WorkspaceModel, path: &str, text: &str) {
    let session = model
        .registered_sessions
        .iter()
        .find(|s| s.path().raw_value() == path)
        .unwrap_or_else(|| panic!("session for {path}"))
        .clone();
    let snap = session.snapshot();
    session
        .apply(
            DocumentMutation::ReplaceRange {
                utf16_offset: snap.text.encode_utf16().count(),
                utf16_length: 0,
                text: text.to_string(),
            },
            snap.revision,
        )
        .unwrap();
    model.document_snapshot = Some(session.snapshot());
}

/// Deterministic scheduler clock the scenario winds by hand.
fn manual_clock() -> (Rc<Cell<u64>>, Rc<dyn Fn() -> u64>) {
    let cell = Rc::new(Cell::new(0u64));
    let moved = cell.clone();
    (cell, Rc::new(move || moved.get()))
}

/// A local project open with a custom build command the worker can
/// actually execute without a TeX install. `main` may be nested
/// ("manuscript/main.tex"); `command` should use `{file}`/`{outdir}`.
struct Fixture {
    _dir: TempDir,
    model: WorkspaceModel,
    tx: std::sync::mpsc::Sender<WorkspaceMessage>,
    rx: Receiver<WorkspaceMessage>,
    store: SettingsStore,
    now: Rc<Cell<u64>>,
}

impl Fixture {
    fn open(tag: &str, main: &str, command: &str) -> Self {
        Self::open_with(tag, main, command, &[])
    }

    /// `open` plus `extra` project files written before the scan.
    fn open_with(tag: &str, main: &str, command: &str, extra: &[(&str, &str)]) -> Self {
        let dir = TempDir::new(tag);
        // Most commands here copy the source as the "PDF": it needs the header.
        write(
            &dir.join(main),
            "%PDF\n\\documentclass{article}\n\\begin{document}\nhello\n\\end{document}\n",
        );
        for (path, text) in extra {
            write(&dir.join(path), text);
        }
        let mut store = SettingsStore::new(Preferences::standard());
        store.set_live_compile_enabled(true);
        // These scenarios exercise the compiler live-build path; the
        // embedded editing preview is the default backend.
        store.set_live_preview_backend("compiler");
        store.set_live_compile_delay_milliseconds(700);
        store.settings.build.custom_shell_acknowledged = true;
        let mut model = WorkspaceModel::new();
        let (tx, rx) = std::sync::mpsc::channel();
        model.set_event_sink(tx.clone());
        model.open(dir.path().to_path_buf(), tx.clone());
        let message = pump(&mut model, &rx, |m| {
            matches!(m, WorkspaceMessage::OpenFinished { .. })
        });
        let WorkspaceMessage::OpenFinished { result, .. } = message else {
            unreachable!()
        };
        let opened = result.unwrap_or_else(|f| {
            panic!(
                "open failed: {}",
                match f {
                    pitex_shell::model::OpenFailure::Error(e) => e,
                    pitex_shell::model::OpenFailure::RemoteOpen { error, .. } => error,
                }
            )
        });
        model.apply_open(&mut store, opened);
        model.build_command_text = command.to_string();
        let (now, clock) = manual_clock();
        model.set_live_clock(clock);
        Self {
            _dir: dir,
            model,
            tx,
            rx,
            store,
            now,
        }
    }

    /// Makes `path` the active document the way a tree click does.
    fn activate(&mut self, path: &str) {
        if self.model.active_document_url == Some(self._dir.join(path)) {
            return;
        }
        self.model.activate_document(self._dir.join(path), self.tx.clone());
        let WorkspaceMessage::ActivateFinished { result, .. } = pump(&mut self.model, &self.rx, |m| {
            matches!(m, WorkspaceMessage::ActivateFinished { .. })
        }) else {
            unreachable!()
        };
        self.model.apply_activate(result.unwrap_or_else(|e| panic!("activate {path}: {e}")));
    }

    /// main.tex-relative edit, noted through the real bridge.
    fn edit(&mut self, path: &str, text: &str) {
        edit(&mut self.model, path, text);
        let requests = self.model.note_source_edit(&self.store);
        self.model
            .dispatch_live_requests(requests, &self.store, "en");
    }

    /// Wind past the debounce and dispatch whatever the scheduler emits.
    fn fire(&mut self) {
        let now = self.now.get() + 700;
        self.now.set(now);
        let requests = self.model.poll_live(false);
        self.model
            .dispatch_live_requests(requests, &self.store, "en");
    }

    /// Pumps until the next `BuildFinished`, applies it to the model and
    /// returns `(build, outcome, output_pdf)`.
    fn finish_next(&mut self) -> (BuildID, Result<BuildOutcome, String>, String) {
        let message = pump(&mut self.model, &self.rx, |m| {
            matches!(m, WorkspaceMessage::BuildFinished { .. })
        });
        let WorkspaceMessage::BuildFinished {
            build,
            outcome,
            output_pdf,
        } = message
        else {
            unreachable!()
        };
        self.model
            .apply_build_finished(build.clone(), outcome.clone(), &output_pdf, &self.store, "en");
        (build, outcome, output_pdf)
    }
}

/// One entry point — `SettingsStore` writes through process-global XDG
/// paths, so scenarios run sequentially rather than as parallel tests.
#[test]
fn live_compile_scenarios() {
    let data = TempDir::new("data");
    std::env::set_var("XDG_DATA_HOME", data.path());
    std::env::set_var("XDG_CONFIG_HOME", data.join("config"));

    edit_coalescing_and_ime();
    live_build_writes_isolated_output();
    nested_source_output_stem();
    own_save_does_not_retrigger();
    manual_build_keeps_sibling_output();
    a_pdf_over_the_cap_is_shown_after_a_build();
    intermediate_success_then_latest_revision();
    resolved_target_change_retires_live_result();
    pending_edit_failure_keeps_last_good();
    stale_results_never_publish();
    invalidate_then_next_build_starts();
    retained_pdf_survives_current_failure();
    stale_prep_failure_dispatches_queued_replacement();
    composition_at_completion_holds_dispatch();
    stale_synctex_responses_never_rebind();
    post_build_jump_waits_for_its_own_binding();
    restore_binds_only_matched_pdf_and_metadata();
    retained_live_artifact_never_falls_back();
    custom_without_outdir_rejected();
    tectonic_preset_and_quoting();
    blank_build_command_runs_fallback();
    low_power_floors_both_preview_windows();
    a_failed_build_keeps_its_output();
    a_failed_build_lists_the_issues_of_its_last_run();
    closing_the_project_drops_its_build_diagnostics();
    each_project_opens_with_its_own_commands();
    closing_the_project_ends_its_build();
    the_tectonic_preset_builds_a_file_with_any_name();
    a_live_run_without_a_main_document_leaves_the_console_alone();
}

/// A failed compiler run keeps the output it streamed, the failure text
/// after it; a run with no output shows the failure alone. Both stay under
/// the log cap.
fn a_failed_build_keeps_its_output() {
    let mut fx = Fixture::open(
        "failed-log",
        "main.tex",
        "echo 'main.tex:3: Undefined control sequence.'; echo 'l.3 BrokenFirst'; exit 12",
    );
    fx.model.start_build(&fx.store, "en");
    let (_, outcome, _) = fx.finish_next();
    let error = outcome.expect_err("the command exits 12");
    let log = fx.model.build_log_text.clone();
    assert!(log.contains("l.3 BrokenFirst"), "the compiler context is gone: {log:?}");
    assert!(log.contains("Undefined control sequence."), "{log:?}");
    assert!(log.ends_with(&error), "the failure follows the output: {log:?}");
    assert!(matches!(fx.model.build_state, WorkspaceBuildState::Failed(_)));
    assert!(has_main_issue(&fx.model), "{:?}", fx.model.build_issues);
    assert_eq!(fx.model.console_section, ConsoleSection::Log);

    fx.model.build_command_text = "exit 12".into();
    fx.model.start_build(&fx.store, "en");
    let (_, outcome, _) = fx.finish_next();
    // A login profile may still print (no display on a headless host).
    let log = &fx.model.build_log_text;
    assert!(log.ends_with(&outcome.expect_err("the command exits 12")), "{log:?}");
    assert!(!log.starts_with('\n') && !log.contains("BrokenFirst"), "{log:?}");
}

/// R12M-10 + R14L-10: latexmk runs again until its references are right; what
/// an earlier pass of the same rule said and the last one did not is no longer
/// listed. (An arbitrary shell loop without `Run number` passes does not drop
/// earlier issues because it may be building distinct papers.)
fn a_failed_build_lists_the_issues_of_its_last_run() {
    let run = "echo \"Run number $pass of rule 'pdflatex'\"; echo 'This is pdfTeX, Version 3.14'; echo '(./main.tex'; echo \"./main.tex:$line: Undefined.\"; echo ')'; echo 'Transcript written on main.log.'";
    let mut fx = Fixture::open(
        "last-run",
        "main.tex",
        &format!("pass=0; for line in 4 3; do pass=$((pass + 1)); {run}; done; exit 12"),
    );
    fx.model.start_build(&fx.store, "en");
    let _ = fx.finish_next();
    assert!(matches!(fx.model.build_state, WorkspaceBuildState::Failed(_)));
    let lines: Vec<_> = fx.model.build_issues.iter().map(|issue| issue.line).collect();
    assert_eq!(lines, [Some(3)], "{}", fx.model.build_log_text);
}

/// Closing a project after a failed build takes its issues and log with
/// it: the next project in the window never built and shows neither, and
/// its own failure still publishes.
fn closing_the_project_drops_its_build_diagnostics() {
    let failing = "echo 'main.tex:3: Undefined control sequence.'; exit 12";
    let mut fx = Fixture::open("diagnostics-a", "main.tex", failing);
    fx.model.start_build(&fx.store, "en");
    let _ = fx.finish_next();
    assert!(has_main_issue(&fx.model), "{:?}", fx.model.build_issues);
    assert!(!fx.model.build_log_text.is_empty());

    fx.model.close();
    let other = TempDir::new("diagnostics-b");
    write(&other.join("main.tex"), "\\documentclass{article}\n\\begin{document}\nclean\n\\end{document}\n");
    fx.model.open(other.path().to_path_buf(), fx.tx.clone());
    let WorkspaceMessage::OpenFinished { result, .. } = pump(&mut fx.model, &fx.rx, |m| matches!(m, WorkspaceMessage::OpenFinished { .. })) else {
        unreachable!()
    };
    fx.model.apply_open(&mut fx.store, result.unwrap_or_else(|_| panic!("open B")));
    assert!(fx.model.build_issues.is_empty(), "{:?}", fx.model.build_issues);
    assert!(fx.model.build_log_text.is_empty(), "{:?}", fx.model.build_log_text);
    assert!(fx.model.step_issue((1, 0), true).is_none());

    fx.model.build_command_text = failing.into();
    fx.model.start_build(&fx.store, "en");
    let _ = fx.finish_next();
    assert!(has_main_issue(&fx.model), "{:?}", fx.model.build_issues);
    assert!(fx.model.build_log_text.contains("Undefined control sequence."));
}

/// A project folder with `main.tex` and nothing else.
fn small_project(tag: &str) -> TempDir {
    let dir = TempDir::new(tag);
    write(&dir.join("main.tex"), "\\documentclass{article}\n\\begin{document}\nx\n\\end{document}\n");
    dir
}

fn open_project(fx: &mut Fixture, root: &Path) {
    fx.model.open(root.to_path_buf(), fx.tx.clone());
    loop {
        match fx.rx.recv_timeout(Duration::from_secs(20)).expect("the project opens") {
            WorkspaceMessage::OpenFinished { result, .. } => {
                let opened = result.unwrap_or_else(|_| panic!("open {}", root.display()));
                return fx.model.apply_open(&mut fx.store, opened);
            }
            // The closed project's build can end first.
            WorkspaceMessage::BuildFinished { build, outcome, output_pdf } => {
                fx.model.apply_build_finished(build, outcome, &output_pdf, &fx.store, "en");
            }
            _ => {}
        }
    }
}

/// The commands stored for a project come back with it, and never run in
/// another one, which starts with the defaults from Settings.
fn each_project_opens_with_its_own_commands() {
    let mut fx = Fixture::open("commands-a", "main.tex", "unused");
    fx.model.build_command_text = "pdflatex {file}".into();
    fx.model.custom_command_text = "rm -rf build".into();
    fx.model.persist_commands(&mut fx.store);
    fx.store.set_default_build_command("lualatex {file}");
    fx.store.set_default_custom_command("make");
    let (a, b) = (fx._dir.path().to_path_buf(), small_project("commands-b"));

    let commands = |fx: &Fixture| (fx.model.build_command_text.clone(), fx.model.custom_command_text.clone());
    open_project(&mut fx, b.path());
    assert_eq!(commands(&fx), ("lualatex {file}".into(), "make".into()));
    open_project(&mut fx, &a);
    assert_eq!(commands(&fx), ("pdflatex {file}".into(), "rm -rf build".into()));
}

/// Close Project stops the build that is running, so the next project in the
/// window builds at once.
fn closing_the_project_ends_its_build() {
    let mut fx = Fixture::open("close-building", "main.tex", ": > started; sleep 30");
    fx.model.start_build(&fx.store, "en");
    let started = fx._dir.join("started");
    let deadline = Instant::now() + Duration::from_secs(20);
    while !started.exists() {
        assert!(Instant::now() < deadline, "the build never started");
        std::thread::sleep(Duration::from_millis(5));
    }

    let b = small_project("close-next");
    open_project(&mut fx, b.path());
    fx.model.build_command_text = "printf '%%PDF-b' > main.pdf".into();
    let pressed = Instant::now();
    fx.model.start_build(&fx.store, "en");
    while !b.join("main.pdf").exists() {
        assert!(pressed.elapsed() < Duration::from_secs(15), "the closed project's build is still in the way");
        // The closed project's run ends first and frees the slot.
        if let Ok(WorkspaceMessage::BuildFinished { build, outcome, output_pdf }) = fx.rx.recv_timeout(Duration::from_millis(50)) {
            fx.model.apply_build_finished(build, outcome, &output_pdf, &fx.store, "en");
        }
    }
}

/// The shipped Tectonic preset has no quotes around `{file}`: Pitex quotes
/// the name, or the shell would split it at a space and run `$( )` in it.
fn the_tectonic_preset_builds_a_file_with_any_name() {
    let bin = TempDir::new("tectonic-bin");
    let seen = bin.join("arguments");
    let tectonic = bin.join("tectonic");
    write(&tectonic, &format!("#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\n", seen.display()));
    std::fs::set_permissions(&tectonic, std::os::unix::fs::PermissionsExt::from_mode(0o700)).unwrap();
    let profile = bin.join("home");
    write(&profile.join(".profile"), &format!("PATH='{}':$PATH\n", bin.path().display()));
    let home = std::env::var_os("HOME");
    std::env::set_var("HOME", &profile);

    let name = "R&D $(touch pwned) report.tex";
    let mut fx = Fixture::open("tectonic-name", name, WorkspaceModel::TECTONIC_PRESET_COMMAND);
    fx.store.set_custom_shell_executable("/bin/sh");
    fx.model.start_build(&fx.store, "en");
    let _ = fx.finish_next();
    match home {
        Some(home) => std::env::set_var("HOME", home),
        None => std::env::remove_var("HOME"),
    }
    assert_eq!(std::fs::read_to_string(&seen).unwrap(), format!("--synctex\n{name}\n"), "{}", fx.model.build_log_text);
    assert!(!fx._dir.join("pwned").exists());
}

/// A live run that finds no main document reports it without taking the
/// console panel or its section from the user; Build shows the log.
fn a_live_run_without_a_main_document_leaves_the_console_alone() {
    let mut fx = Fixture::open_with(
        "live-no-main",
        "main.tex",
        "true",
        &[("chapter.tex", "% !TeX root = missing.tex\ntext\n")],
    );
    fx.activate("chapter.tex");
    fx.model.console_section = ConsoleSection::Terminal;
    fx.model.bottom_panel_visible = true;
    fx.edit("chapter.tex", "word\n");
    fx.fire();
    assert!(matches!(fx.model.build_state, WorkspaceBuildState::Failed(_)), "{:?}", fx.model.build_state);
    assert_eq!((fx.model.console_section, fx.model.bottom_panel_visible), (ConsoleSection::Terminal, true));

    fx.model.start_build(&fx.store, "en");
    assert_eq!((fx.model.console_section, fx.model.bottom_panel_visible), (ConsoleSection::Log, true));
}

fn has_main_issue(model: &WorkspaceModel) -> bool {
    model.build_issues.iter().any(|i| i.file.as_deref() == Some("main.tex") && i.line == Some(3))
}

/// Eight seconds of typing (an edit every 200 ms), each due build run at
/// once: battery saver floors both preview windows at 1.5 s, so fewer
/// builds start. Returns (builds, first compiler deadline, embedded window).
fn low_power_floors_both_preview_windows() {
    let typed = |low_power: bool| {
        let mut fx = Fixture::open("power", "main.tex", "cp {file} {outdir}/main.pdf");
        fx.model.set_low_power_probe(Rc::new(move || low_power));
        let (mut builds, mut deadline) = (0, None);
        for i in 0..40u64 {
            fx.now.set(i * 200);
            fx.edit("main.tex", "x");
            deadline = deadline.or(fx.model.live.pending_deadline());
            let requests = fx.model.poll_live(false);
            if !requests.is_empty() {
                fx.model.dispatch_live_requests(requests, &fx.store, "en");
                fx.finish_next().1.unwrap_or_else(|e| panic!("live build failed: {e}"));
                builds += 1;
            }
        }
        fx.store.set_live_preview_backend("embedded");
        fx.edit("main.tex", "y");
        (builds, deadline, fx.model.embedded_poll_delay(false))
    };
    let (normal, low_power) = (typed(false), typed(true));
    eprintln!("builds normal={} low_power={} (deadline, embedded window) normal={:?} low_power={:?}",
        normal.0, low_power.0, (normal.1, normal.2), (low_power.1, low_power.2));
    assert_eq!((normal.0, normal.1), (8, Some(700)));
    assert_eq!((low_power.0, low_power.1), (4, Some(1_500)));
    if pitex_shell::embedded_preview::SUPPORTED {
        assert_eq!((normal.2, low_power.2), (Some(16), Some(1_500)));
    }
}

fn edit_coalescing_and_ime() {
    let mut fx = Fixture::open("coalesce", "main.tex", "cp {file} {outdir}/main.pdf");
    // Five rapid edits → one pending deadline; IME holds, never drops.
    for i in 0..5 {
        fx.edit("main.tex", &format!("% edit {i}\n"));
    }
    assert!(fx.model.live.pending_deadline().is_some());
    assert!(fx.model.active_run.is_none());
    fx.now.set(700);
    assert!(fx.model.poll_live(true).is_empty(), "IME must hold the edit");
    assert!(fx.model.live.pending_deadline().is_some());
    let requests = fx.model.poll_live(false);
    assert_eq!(requests.len(), 1);
    fx.model
        .dispatch_live_requests(requests, &fx.store, "en");
    let run = fx.model.active_run.clone().expect("live run started");
    let ctx = run.live.as_ref().expect("live context");
    assert_eq!(ctx.output_pdf, ".pitex-live/main/main.pdf");
    assert!(fx.model.live.pending_deadline().is_none());
    let (_, outcome, _) = fx.finish_next();
    outcome.unwrap_or_else(|e| panic!("live build failed: {e}"));
    assert!(fx._dir.join(".pitex-live/main/main.pdf").exists());
    assert!(fx.model.active_run.is_none());
}

fn live_build_writes_isolated_output() {
    let mut fx = Fixture::open("isolated", "main.tex", "cp {file} {outdir}/main.pdf");
    fx.edit("main.tex", "% live\n");
    fx.fire();
    let (_, outcome, output_pdf) = fx.finish_next();
    outcome.unwrap_or_else(|e| panic!("live build failed: {e}"));
    assert_eq!(output_pdf, ".pitex-live/main/main.pdf");
    assert!(fx._dir.join(".pitex-live/main/main.pdf").exists());
    // The sibling stays empty — live artifacts never land beside the
    // source.
    assert!(!fx._dir.join("main.pdf").exists());
    assert!(matches!(
        fx.model.build_state,
        WorkspaceBuildState::Succeeded { .. }
    ));
    assert_eq!(
        fx.model.latest_built_pdf_name.as_deref(),
        Some(".pitex-live/main/main.pdf")
    );
}

fn nested_source_output_stem() {
    let mut fx = Fixture::open(
        "nested",
        "manuscript/main.tex",
        "cp {file} {outdir}/main.pdf",
    );
    fx.edit("manuscript/main.tex", "% nested\n");
    fx.fire();
    let (_, outcome, output_pdf) = fx.finish_next();
    outcome.unwrap_or_else(|e| panic!("live build failed: {e}"));
    assert_eq!(output_pdf, ".pitex-live/manuscript/main/main.pdf");
    assert!(fx
        ._dir
        .join(".pitex-live/manuscript/main/main.pdf")
        .exists());
}

fn own_save_does_not_retrigger() {
    let mut fx = Fixture::open("ownsave", "main.tex", "cp {file} {outdir}/main.pdf");
    fx.edit("main.tex", "% edit\n");
    fx.fire();
    let (_, outcome, _) = fx.finish_next();
    outcome.unwrap_or_else(|e| panic!("live build failed: {e}"));
    // The build's pre-pass already persisted the session; a follow-up
    // `save()` on a clean document emits nothing — and either way the
    // snapshot republish must not schedule a new run.
    fx.model.save();
    let session = fx
        .model
        .registered_sessions
        .iter()
        .find(|s| s.path().raw_value() == "main.tex")
        .unwrap()
        .clone();
    fx.model.document_snapshot = Some(session.snapshot());
    assert!(fx.model.note_source_edit(&fx.store).is_empty());
    assert!(fx.model.live.pending_deadline().is_none());
    // A dirty-then-clean save mid-debounce also stays silent: edit, then
    // the write commits the same content the signature already saw.
    fx.edit("main.tex", "% another\n");
    fx.model.note_source_edit(&fx.store);
    assert!(fx.model.live.pending_deadline().is_some());
    fx.fire();
    let _ = fx.finish_next();
}

fn manual_build_keeps_sibling_output() {
    let mut fx = Fixture::open("manual", "main.tex", "cp {file} {outdir}/main.pdf");
    // Live first — isolated artifact under .pitex-live.
    fx.edit("main.tex", "% live\n");
    fx.fire();
    let (_, outcome, _) = fx.finish_next();
    outcome.unwrap_or_else(|e| panic!("live build failed: {e}"));
    // Now a manual run: same command text but `{outdir}` maps to the
    // source's own directory — the sentinel sibling PDF proves manual
    // output semantics are unchanged.
    fx.model.start_build(&fx.store, "en");
    let (_, outcome, output_pdf) = fx.finish_next();
    outcome.unwrap_or_else(|e| panic!("manual build failed: {e}"));
    assert_eq!(output_pdf, "main.pdf");
    assert!(fx._dir.join("main.pdf").exists());
    assert!(fx._dir.join(".pitex-live/main/main.pdf").exists());
    assert_eq!(fx.model.latest_built_pdf_name.as_deref(), Some("main.pdf"));
}

/// The orchestrator keeps no bytes of a PDF over its in-memory cap, so the
/// build worker reads the one copy the preview shows.
fn a_pdf_over_the_cap_is_shown_after_a_build() {
    let mut fx = Fixture::open(
        "over-cap",
        "main.tex",
        "printf '%%PDF-1.4 big' > {outdir}/main.pdf && dd if=/dev/zero of={outdir}/main.pdf bs=1 count=1 seek=52428800 conv=notrunc 2>/dev/null && : {file}",
    );
    fx.model.start_build(&fx.store, "en");
    let (_, outcome, _) = fx.finish_next();
    outcome.unwrap_or_else(|e| panic!("build failed: {e}"));
    let shown = fx.model.retained_pdf.as_ref().expect("a retained PDF");
    assert_eq!(shown.pdf.len() as u64, build_core::MAX_BUILD_PDF_BYTES + 1);
    assert!(shown.pdf.starts_with(b"%PDF-1.4 big"));
    // One copy in the model: the build state shares the retained bytes.
    assert!(matches!(
        &fx.model.build_state,
        WorkspaceBuildState::Succeeded { pdf, .. } if std::sync::Arc::ptr_eq(pdf, &shown.pdf)
    ));
}

fn intermediate_success_then_latest_revision() {
    let mut fx = Fixture::open(
        "progressive",
        "main.tex",
        "mkdir {outdir}/running || exit 1; \
         cp {file} {outdir}/main.pdf && printf 'snapshot-ready\\n'; \
         while [ ! -e {outdir}/release ]; do sleep 0.01; done; rmdir {outdir}/running",
    );
    fx.edit("main.tex", "% intermediate\n");
    fx.fire();
    let first = fx.model.active_run.clone().expect("first run started");
    pump(&mut fx.model, &fx.rx, |m| {
        matches!(m, WorkspaceMessage::BuildEvent {
            event: BuildEvent::Log(entry), ..
        } if entry.text.contains("snapshot-ready"))
    });
    let intermediate = std::fs::read(fx._dir.join("main.tex")).unwrap();

    fx.edit("main.tex", "% latest\n");
    let latest = fx.model.document_snapshot.as_ref().unwrap().text.clone();
    fx.fire();
    assert_eq!(fx.model.active_run.as_ref().unwrap().build, first.build);
    assert!(fx.model.live.pending_deadline().is_some());
    assert!(!fx.model.build_cancel_requested.load(std::sync::atomic::Ordering::SeqCst));
    write(&fx._dir.join(".pitex-live/main/release"), "");

    let (finished, outcome, _) = fx.finish_next();
    assert_eq!(finished, first.build);
    assert!(matches!(outcome.unwrap().lifecycle, BuildLifecycle::Succeeded { .. }));
    assert_eq!(&*fx.model.retained_pdf.as_ref().unwrap().pdf, intermediate.as_slice());
    let queued = fx.model.active_run.as_ref().expect("due latest run started").build.clone();
    assert_ne!(queued, first.build);

    let (finished, outcome, _) = fx.finish_next();
    assert_eq!(finished, queued);
    assert!(matches!(outcome.unwrap().lifecycle, BuildLifecycle::Succeeded { .. }));
    assert_eq!(&*fx.model.retained_pdf.as_ref().unwrap().pdf, latest.as_bytes());
    assert_eq!(std::fs::read(fx._dir.join("main.tex")).unwrap(), latest.as_bytes());
    assert!(fx.model.active_run.is_none());
    assert!(fx.model.live.pending_deadline().is_none());
    // Republishing the auto-saved snapshot must not schedule a third run.
    let session = fx.model.registered_sessions.iter()
        .find(|s| s.path().raw_value() == "main.tex").unwrap();
    fx.model.document_snapshot = Some(session.snapshot());
    assert!(fx.model.note_source_edit(&fx.store).is_empty());
    fx.fire();
    assert!(fx.model.active_run.is_none());
    assert!(fx.model.live.pending_deadline().is_none());
}

fn resolved_target_change_retires_live_result() {
    let mut fx = Fixture::open(
        "resolved-target", "main.tex",
        "cp {file} {outdir}/main.pdf && printf 'snapshot-ready\\n'; \
         while [ ! -e {outdir}/release ]; do sleep 0.01; done",
    );
    fx.edit("main.tex", "% old main\n");
    fx.fire();
    pump(&mut fx.model, &fx.rx, |m| {
        matches!(m, WorkspaceMessage::BuildEvent {
            event: BuildEvent::Log(entry), ..
        } if entry.text.contains("snapshot-ready"))
    });
    let other = fx._dir.join("other.tex");
    write(&other, "\\documentclass{article}\n\\begin{document}Other main\\end{document}\n");
    fx.model.project_files.push(other.clone());
    fx.model.active_document_url = Some(other);
    fx.model.document_snapshot = None;
    fx.model.refresh_build_target();
    // Always release/drain the process before asserting, including on failure.
    write(&fx._dir.join(".pitex-live/main/release"), "");
    let _ = fx.finish_next();
    assert_eq!(fx.model.build_source_relative_path().as_deref(), Some("other.tex"));
    assert!(fx.model.retained_pdf.is_none(), "old main's PDF published into the new target");
    assert!(fx.model.active_run.is_none());
    assert!(!fx.model.is_building());
}

fn pending_edit_failure_keeps_last_good() {
    let mut fx = Fixture::open("pendingfailure", "main.tex", "cp {file} {outdir}/main.pdf");
    fx.edit("main.tex", "% good\n");
    fx.fire();
    let (_, outcome, _) = fx.finish_next();
    outcome.unwrap_or_else(|e| panic!("live build failed: {e}"));
    let WorkspaceBuildState::Succeeded { pdf: good_pdf, .. } = fx.model.build_state.clone()
    else {
        panic!("expected Succeeded")
    };
    let good_name = fx.model.latest_built_pdf_name.clone();

    // A failure remains current when a newer edit is pending; only its
    // status changes, never the retained last-good artifact.
    fx.model.build_command_text = "cp /definitely/missing {outdir}/main.pdf".into();
    fx.edit("main.tex", "% second\n");
    fx.fire();
    assert!(fx.model.is_building());
    fx.edit("main.tex", "% third\n");
    let _ = fx.finish_next();
    assert!(matches!(fx.model.build_state, WorkspaceBuildState::Failed(_)));
    assert!(fx.model.live.pending_deadline().is_some());
    let retained = fx.model.retained_pdf.clone().expect("retained pdf");
    assert_eq!(&retained.pdf[..], &good_pdf[..]);
    assert_eq!(fx.model.latest_built_pdf_name, good_name);
    // The failed run leaves the last good PDF on screen, and the toolbar
    // still saves and opens it.
    assert_eq!(fx.model.pdf_download_bytes().as_deref(), Some(&good_pdf[..]));
    assert_eq!(
        fx.model.pdf_file_url(),
        Some(fx._dir.join(good_name.as_deref().expect("artifact name"))),
    );
    // Its own debounced run still fires on time — drain it.
    fx.fire();
    let _ = fx.finish_next();
}

fn stale_results_never_publish() {
    let mut fx = Fixture::open("stale", "main.tex", "cp {file} {outdir}/main.pdf");
    // A run id that nothing started — log, issue and finish all land on
    // deaf ears.
    let ghost = BuildID::new("build-never-started").unwrap();
    fx.model.apply_build_event(
        &ghost,
        BuildEvent::Log(BuildLogEntry {
            sequence: 1,
            channel: BuildLogChannel::StandardOutput,
            text: "stale log".into(),
        }),
    );
    assert!(fx.model.build_log_text.is_empty());
    assert!(fx
        .model
        .apply_build_finished(
            ghost.clone(),
            Err("stale error".into()),
            "main.pdf",
            &fx.store,
            "en"
        )
        .is_none());
    assert!(!matches!(
        fx.model.build_state,
        WorkspaceBuildState::Failed(ref r) if r == "stale error"
    ));
    // A fabricated successful outcome from the same ghost id is equally
    // dead — nothing publishes.
    assert!(fx
        .model
        .apply_build_finished(
            ghost,
            Ok(BuildOutcome {
                build_id: BuildID::new("build-never-started").unwrap(),
                lifecycle: BuildLifecycle::Succeeded {
                    exit_code: 0,
                    finished_at_milliseconds: 0,
                },
                issues: Vec::new(),
                artifact_disposition:
                    build_core::BuildArtifactDisposition::ReplacedWithSuccessfulPDF,
            }),
            "main.pdf",
            &fx.store,
            "en"
        )
        .is_none());
}

fn invalidate_then_next_build_starts() {
    let mut fx = Fixture::open(
        "invalidate",
        "main.tex",
        "sleep 1 && cp {file} {outdir}/main.pdf",
    );
    fx.edit("main.tex", "% first\n");
    fx.fire();
    assert!(fx.model.is_building());
    let retired = fx.model.active_run.clone().expect("run started");
    // Same-workspace invalidation (command/target change): pending and
    // active live work retire; the in-flight run becomes an orphan whose
    // late completion must release the busy flag.
    fx.model.build_command_text = "cp {file} {outdir}/main.pdf".into();
    fx.model.invalidate_live();
    assert!(fx.model.active_run.is_none());
    let (finished_id, _, _) = fx.finish_next();
    assert_eq!(finished_id, retired.build);
    // The retired run releases busy state without publishing an artifact.
    assert!(!fx.model.is_building());
    assert!(matches!(fx.model.build_state, WorkspaceBuildState::Failed(_)));
    // Next build actually starts — the whole point of the fix.
    fx.edit("main.tex", "% second\n");
    fx.fire();
    assert!(fx.model.active_run.is_some());
    assert!(fx.model.is_building());
    let (_, outcome, _) = fx.finish_next();
    outcome.unwrap_or_else(|e| panic!("post-invalidate build failed: {e}"));
    assert!(fx._dir.join(".pitex-live/main/main.pdf").exists());
    // A manual build after invalidation works the same way.
    fx.model.start_build(&fx.store, "en");
    let _ = fx.finish_next();
}

/// A CURRENT failure keeps the honest Failed status and issues while the
/// retained last-good artifact stays untouched for the viewer.
fn retained_pdf_survives_current_failure() {
    let mut fx = Fixture::open("retained", "main.tex", "cp {file} {outdir}/main.pdf");
    fx.edit("main.tex", "% good\n");
    fx.fire();
    let (_, outcome, _) = fx.finish_next();
    outcome.unwrap_or_else(|e| panic!("live build failed: {e}"));
    let retained = fx.model.retained_pdf.clone().expect("retained pdf");
    let artifact = fx.model.latest_built_pdf_name.clone();

    // The same run's next build fails outright — it is the current run,
    // so the status and log publish, but the retained bytes/name do not
    // move.
    fx.model.build_command_text = "cp /definitely/missing {outdir}/main.pdf".into();
    fx.edit("main.tex", "% bad\n");
    fx.fire();
    let _ = fx.finish_next();
    assert!(
        matches!(fx.model.build_state, WorkspaceBuildState::Failed(_)),
        "expected Failed, got {:?}",
        fx.model.build_state
    );
    let after = fx.model.retained_pdf.clone().expect("retained pdf kept");
    assert_eq!(after.pdf, retained.pdf);
    assert_eq!(fx.model.latest_built_pdf_name, artifact);
}

/// An orphaned run finishing with an infrastructure error publishes
/// nothing — no error text in the log — and the queued live replacement
/// still dispatches.
fn stale_prep_failure_dispatches_queued_replacement() {
    let mut fx = Fixture::open(
        "staleprep",
        "main.tex",
        "sleep 1 && cp {file} {outdir}/main.pdf",
    );
    fx.edit("main.tex", "% first\n");
    fx.fire();
    assert!(fx.model.is_building());
    let retired = fx.model.active_run.clone().expect("run started");
    fx.model.invalidate_live();
    let log_before = fx.model.build_log_text.clone();
    // A newer edit is already due by the time the orphan's error lands —
    // the finish itself must dispatch the replacement run.
    fx.edit("main.tex", "% second\n");
    fx.now.set(fx.now.get() + 700);
    let message = pump(&mut fx.model, &fx.rx, |m| {
        matches!(m, WorkspaceMessage::BuildFinished { .. })
    });
    let WorkspaceMessage::BuildFinished {
        build,
        outcome,
        output_pdf,
    } = message
    else {
        unreachable!()
    };
    assert_eq!(build, retired.build);
    // Simulate the prep failure the remote path would produce.
    fx.model.apply_build_finished(
        build,
        Err("remote prep failed".into()),
        &output_pdf,
        &fx.store,
        "en",
    );
    let _ = outcome;
    // Nothing from the stale error published — the queued run is the one
    // now building.
    assert_eq!(fx.model.build_log_text, log_before);
    assert!(fx.model.is_building());
    assert_ne!(
        fx.model.active_run.as_ref().map(|r| r.build.clone()),
        Some(retired.build)
    );
    let (_, outcome, _) = fx.finish_next();
    outcome.unwrap_or_else(|e| panic!("replacement build failed: {e}"));
}

/// An IME composition active at completion holds the pending dispatch —
/// the scheduler's `composing` flag at that instant decides, not a stale
/// snapshot from build start.
fn composition_at_completion_holds_dispatch() {
    let mut fx = Fixture::open("imefinish", "main.tex", "cp {file} {outdir}/main.pdf");
    fx.edit("main.tex", "% first\n");
    fx.fire();
    assert!(fx.model.is_building());
    // Composition starts while the run is active and a second edit lands;
    // wind past its deadline so it is due when the run completes.
    fx.model.live_composing.set(true);
    fx.edit("main.tex", "% second\n");
    fx.now.set(fx.now.get() + 700);
    let (_, outcome, _) = fx.finish_next();
    outcome.unwrap_or_else(|e| panic!("live build failed: {e}"));
    // Completed with composing=true → the due edit stays pending; no
    // overlapping run started.
    assert!(fx.model.active_run.is_none());
    assert!(fx.model.live.pending_deadline().is_some());
    // Once composition ends the held edit fires immediately — the
    // original deadline already passed.
    fx.model.live_composing.set(false);
    let requests = fx.model.poll_live(false);
    assert_eq!(requests.len(), 1);
    fx.model
        .dispatch_live_requests(requests, &fx.store, "en");
    assert!(fx.model.is_building());
    let _ = fx.finish_next();
}

/// Stamped SyncTeX responses are dropped once the context moved on — a
/// newer build, a different artifact, or a different workspace root —
/// so a late worker reply can't rebind an old PDF or move the cursor.
/// Refresh/query ids come from the real message pump.
fn stale_synctex_responses_never_rebind() {
    let mut fx = Fixture::open("stalestx", "main.tex", "cp {file} {outdir}/main.pdf");
    let root = fx.model.project_url.clone().unwrap();
    let pdf = root.join("main.pdf");
    std::fs::write(&pdf, "%PDF-1.4 fake").unwrap();
    fx.model.latest_built_pdf_name = Some("main.pdf".into());
    let binding = || SyncTeXBinding {
        revision: synctex_core::SyncTeXRevision::new("b", 1).unwrap(),
        output_hash: "h".into(),
        pdf_url: pdf.clone(),
        project_root: root.clone(),
        source_root: root.clone(),
        source_paths: Default::default(),
        recorded_inputs: Default::default(),
        ansi_inputs: None,
        index: None,
    };
    // Issue a real refresh and capture its stamped response id.
    let refresh_id = |fx: &mut Fixture| -> u64 {
        fx.model.refresh_synctex_binding(pdf.clone(), None);
        let message = pump(&mut fx.model, &fx.rx, |m| {
            matches!(m, WorkspaceMessage::BindingRefreshed { .. })
        });
        let WorkspaceMessage::BindingRefreshed { id, .. } = message else {
            unreachable!()
        };
        id
    };

    // The response answering the newest refresh binds; a fabricated Ok
    // stands in for real metadata.
    let id = refresh_id(&mut fx);
    fx.model
        .apply_binding_refreshed(id, root.clone(), pdf.clone(), Ok(binding()));
    assert!(fx.model.synctex_binding.is_some(), "current refresh rejected");

    // A refresh issued right before a new build: its late response must
    // not rebind once the build invalidated SyncTeX.
    let old_id = refresh_id(&mut fx);
    fx.model.invalidate_synctex_for_build();
    assert!(fx.model.synctex_binding.is_none());
    fx.model
        .apply_binding_refreshed(old_id, root.clone(), pdf.clone(), Ok(binding()));
    assert!(fx.model.synctex_binding.is_none(), "stale refresh rebound");

    // A response naming a different artifact under the newest id is
    // equally stale.
    let new_id = refresh_id(&mut fx);
    fx.model.apply_binding_refreshed(
        new_id,
        root.clone(),
        root.join(".pitex-live/main/main.pdf"),
        Ok(binding()),
    );
    assert!(fx.model.synctex_binding.is_none(), "wrong artifact bound");
    // Same id, another workspace's root — rejected.
    fx.model.apply_binding_refreshed(
        new_id,
        PathBuf::from("/other"),
        pdf.clone(),
        Ok(binding()),
    );
    assert!(fx.model.synctex_binding.is_none(), "foreign root bound");

    // Query stamps: rebind, issue a real forward query, then a build
    // makes its late result stale — state must not move.
    let id = refresh_id(&mut fx);
    fx.model
        .apply_binding_refreshed(id, root.clone(), pdf.clone(), Ok(binding()));
    fx.model.sync_forward_at(1, 0);
    let message = pump(&mut fx.model, &fx.rx, |m| {
        matches!(m, WorkspaceMessage::ForwardResult { .. })
    });
    let WorkspaceMessage::ForwardResult {
        request, root: qroot, pdf: qpdf, ..
    } = message
    else {
        unreachable!()
    };
    fx.model.invalidate_synctex_for_build();
    let state_before = format!("{:?}", fx.model.synctex_state);
    fx.model.apply_forward_result(
        request,
        qroot,
        qpdf,
        Err("stale".into()),
    );
    assert_eq!(
        format!("{:?}", fx.model.synctex_state),
        state_before,
        "stale query result mutated state"
    );
}

/// "Sync PDF to the cursor after a build" runs one forward query, from the
/// caret, once that build's SyncTeX binding arrives. The setting off, or a
/// newer build, means no query. The live follow-cursor setting does the same.
fn post_build_jump_waits_for_its_own_binding() {
    let mut fx = Fixture::open("jump", "main.tex", "");
    let root = fx.model.project_url.clone().unwrap();
    // A stand-in engine: line 3 is on page 1, line 5 on page 2.
    let page = |number: usize, line: usize| {
        format!(
            "{{{number}\n[1,{line}:4736286,46220574:26673152,41484288,0\n\
             (1,{line}:8799518,8865054:22609920,455111,0\n\
             x1,{line}:11967096,8865054\n)\n]\n}}{number}\n"
        )
    };
    write(
        &root.join("engine/out.synctex"),
        &format!(
            "SyncTeX Version:1\nInput:1:{}/main.tex\nOutput:pdf\nMagnification:1000\n\
             Unit:1\nX Offset:0\nY Offset:0\nContent:\n{}{}Postamble:\nCount:2\nPost scriptum:\n",
            root.display(),
            page(1, 3),
            page(2, 5)
        ),
    );
    write(&root.join("engine/out.pdf"), "%PDF-1.4 fake");
    fx.model.build_command_text = format!(
        "cp {0}/engine/out.pdf {{outdir}}/main.pdf && cp {0}/engine/out.synctex {{outdir}}/main.synctex && : {{file}}",
        root.display()
    );
    edit(&mut fx.model, "main.tex", "% pagé two");
    let caret = fx.model.document_snapshot.as_ref().unwrap().text.encode_utf16().count();
    fx.model.editor_selection = (caret, 0);

    let finish = |fx: &mut Fixture| {
        let (_, outcome, _) = fx.finish_next();
        outcome.unwrap_or_else(|e| panic!("build failed: {e}"));
    };
    // Applies the finished build's binding and returns the pages of the
    // forward results that follow it.
    let jumped_to = |fx: &mut Fixture, expected: usize| -> Vec<i64> {
        let mut pages = Vec::new();
        let mut bound = false;
        loop {
            let wait = if bound && pages.len() >= expected { 300 } else { 10_000 };
            match fx.rx.recv_timeout(Duration::from_millis(wait)) {
                Ok(WorkspaceMessage::BindingRefreshed { id, root, pdf, result }) => {
                    fx.model.apply_binding_refreshed(id, root, pdf, result);
                    bound = fx.model.synctex_binding.is_some();
                }
                Ok(WorkspaceMessage::ForwardResult { result, .. }) => {
                    pages.push(result.expect("a forward match").pdf.page);
                }
                Ok(_) => {}
                Err(_) => {
                    assert!(bound, "the build's SyncTeX never bound");
                    return pages;
                }
            }
        }
    };

    fx.store.set_jump_to_cursor_after_build(true);
    fx.model.start_build(&fx.store, "en");
    finish(&mut fx);
    assert_eq!(jumped_to(&mut fx, 1), [2], "manual build");
    // The explicit command reads the same caret.
    fx.model.sync_forward();
    let WorkspaceMessage::ForwardResult { result, .. } = pump(&mut fx.model, &fx.rx, |m| {
        matches!(m, WorkspaceMessage::ForwardResult { .. })
    }) else {
        unreachable!()
    };
    assert_eq!(result.unwrap().pdf.page, 2, "explicit sync");

    // A jump whose build was superseded before its binding arrived is
    // dropped, and the next build follows its own setting (off).
    fx.model.start_build(&fx.store, "en");
    finish(&mut fx);
    let WorkspaceMessage::BindingRefreshed { id, root, pdf, result } =
        pump(&mut fx.model, &fx.rx, |m| matches!(m, WorkspaceMessage::BindingRefreshed { .. }))
    else {
        unreachable!()
    };
    fx.store.set_jump_to_cursor_after_build(false);
    fx.model.start_build(&fx.store, "en");
    fx.model.apply_binding_refreshed(id, root, pdf, result);
    finish(&mut fx);
    assert!(jumped_to(&mut fx, 0).is_empty(), "superseded build or setting off");

    for (follow, pages) in [(false, vec![]), (true, vec![2])] {
        fx.store.set_live_compile_follow_cursor(follow);
        fx.edit("main.tex", "!");
        fx.fire();
        finish(&mut fx);
        assert_eq!(jumped_to(&mut fx, pages.len()), pages, "live build, follow {follow}");
    }
    fx.store.set_live_compile_follow_cursor(false);
}

/// Displayed artifact and SyncTeX binding are always the same file.
/// On the very first restore a different candidate is only chosen as a
/// complete pair (bytes + artifact + metadata together); once a live
/// artifact is retained there is no fallback to sibling metadata, and a
/// failed/canceled run never lazily rebinds onto retained bytes.
fn restore_binds_only_matched_pdf_and_metadata() {
    let mut fx = Fixture::open("bindingpair", "main.tex", "cp {file} {outdir}/main.pdf");
    let root = fx.model.project_url.clone().unwrap();
    // The issued refresh messages are real — stamped id/root/pdf — only
    // the parse result is fabricated, so no `synctex` binary is needed
    // (as in `stale_synctex_responses_never_rebind`).
    let bound = |pdf: &Path| -> Result<SyncTeXBinding, String> {
        Ok(SyncTeXBinding {
            revision: synctex_core::SyncTeXRevision::new("b", 1).unwrap(),
            output_hash: "h".into(),
            pdf_url: pdf.to_path_buf(),
            project_root: root.clone(),
            source_root: root.clone(),
            source_paths: Default::default(),
            recorded_inputs: Default::default(),
            ansi_inputs: None,
            index: None,
        })
    };
    // Live artifact WITHOUT metadata; sibling WITH — the spaced-fixture
    // shape that reported "metadata could not be loaded".
    std::fs::write(root.join("main.pdf"), "%PDF-1.4 sibling").unwrap();
    std::fs::write(
        root.join("main.synctex"),
        format!("SyncTeX Version:1\nInput:1:{}/main.tex\n", root.display()),
    )
    .unwrap();
    std::fs::create_dir_all(root.join(".pitex-live/main")).unwrap();
    std::fs::write(root.join(".pitex-live/main/main.pdf"), "%PDF-1.4 live").unwrap();
    fx.model.latest_built_pdf_name = Some(".pitex-live/main/main.pdf".into());

    // Nothing retained yet → the sibling is picked as a complete pair:
    // the issued refresh names the artifact whose bytes were published.
    fx.model.restore_built_preview();
    let message = pump(&mut fx.model, &fx.rx, |m| {
        matches!(m, WorkspaceMessage::BindingRefreshed { .. })
    });
    let WorkspaceMessage::BindingRefreshed { id, root: broot, pdf, .. } = message else {
        unreachable!()
    };
    assert_eq!(broot, root);
    assert_eq!(pdf, root.join("main.pdf"), "issued for the sibling pair");
    assert_eq!(
        fx.model.latest_built_pdf_name.as_deref(),
        Some("main.pdf"),
        "published the same artifact the binding targets"
    );
    assert_eq!(
        fx.model.retained_pdf.as_ref().map(|r| r.pdf.as_ref()),
        Some(&b"%PDF-1.4 sibling"[..])
    );
    // A successful binding answering the SAME issued artifact binds.
    fx.model.apply_binding_refreshed(id, broot, pdf.clone(), bound(&pdf));
    assert_eq!(
        fx.model.synctex_binding.as_ref().map(|b| b.pdf_url.clone()),
        Some(pdf)
    );
    assert!(matches!(
        fx.model.synctex_state,
        pitex_shell::model::WorkspaceSyncTeXState::Current
    ));

    // Metadata on BOTH candidates now: a fresh restore prefers the
    // first candidate — the live artifact — as a coherent pair.
    std::fs::write(
        root.join(".pitex-live/main/main.synctex"),
        format!("SyncTeX Version:1\nInput:1:{}/main.tex\n", root.display()),
    )
    .unwrap();
    fx.model.retained_pdf = None;
    fx.model.latest_built_pdf_name = None;
    fx.model.synctex_binding = None;
    fx.model.restore_built_preview();
    let message = pump(&mut fx.model, &fx.rx, |m| {
        matches!(m, WorkspaceMessage::BindingRefreshed { .. })
    });
    let WorkspaceMessage::BindingRefreshed { id, root: broot, pdf, .. } = message else {
        unreachable!()
    };
    assert_eq!(pdf, root.join(".pitex-live/main/main.pdf"));
    fx.model.apply_binding_refreshed(id, broot, pdf.clone(), bound(&pdf));
    assert_eq!(
        fx.model.synctex_binding.as_ref().map(|b| b.pdf_url.clone()),
        Some(pdf)
    );
    assert_eq!(
        fx.model.retained_pdf.as_ref().map(|r| r.pdf.as_ref()),
        Some(&b"%PDF-1.4 live"[..]),
        "retained bytes belong to the bound artifact, never mixed"
    );
}

/// Once a live artifact is retained, restore never swaps to sibling
/// metadata: only the retained artifact itself may resolve; without its
/// own `.synctex` the honest result is Unavailable.
fn retained_live_artifact_never_falls_back() {
    // The artifact must carry a `%PDF` prefix — restore rejects
    // non-PDF bytes. (printf: %% escapes a literal %.)
    let mut fx = Fixture::open(
        "nofallback",
        "main.tex",
        "printf '%%PDF-1.4 live\\n' > {outdir}/main.pdf",
    );
    let root = fx.model.project_url.clone().unwrap();
    // A real live run → its artifact is retained; the publish path
    // issued a refresh against it which fails honestly (no `.synctex`
    // beside the live pdf — an `Err` result either way keeps the
    // binding empty, so no `synctex` binary is needed).
    fx.edit("main.tex", "% live\n");
    fx.fire();
    let (_, outcome, _) = fx.finish_next();
    outcome.unwrap_or_else(|e| panic!("live build failed: {e}"));
    assert_eq!(
        fx.model.retained_pdf.as_ref().map(|r| r.artifact.as_str()),
        Some(".pitex-live/main/main.pdf")
    );
    let message = pump(&mut fx.model, &fx.rx, |m| {
        matches!(m, WorkspaceMessage::BindingRefreshed { .. })
    });
    let WorkspaceMessage::BindingRefreshed { id, root: broot, pdf, result } = message else {
        unreachable!()
    };
    assert_eq!(pdf, root.join(".pitex-live/main/main.pdf"));
    fx.model.apply_binding_refreshed(id, broot, pdf, result);
    assert!(fx.model.synctex_binding.is_none());

    // A sibling with valid metadata appears — restore must still only
    // resolve the retained artifact, not the sibling pair.
    std::fs::write(root.join("main.pdf"), "%PDF-1.4 sibling").unwrap();
    std::fs::write(
        root.join("main.synctex"),
        format!("SyncTeX Version:1\nInput:1:{}/main.tex\n", root.display()),
    )
    .unwrap();
    fx.model.restore_built_preview();
    let message = pump(&mut fx.model, &fx.rx, |m| {
        matches!(m, WorkspaceMessage::BindingRefreshed { .. })
    });
    let WorkspaceMessage::BindingRefreshed { id, root: broot, pdf, result } = message else {
        unreachable!()
    };
    assert_eq!(
        pdf,
        root.join(".pitex-live/main/main.pdf"),
        "refresh stays on the retained artifact, not the sibling"
    );
    fx.model.apply_binding_refreshed(id, broot, pdf, result);
    assert!(fx.model.synctex_binding.is_none());
    assert_eq!(
        fx.model.latest_built_pdf_name.as_deref(),
        Some(".pitex-live/main/main.pdf"),
        "retained artifact stays on screen"
    );

    // After a failed/canceled run restore must not lazily rebind
    // metadata onto the retained bytes at all — even when a `.synctex`
    // shows up next to it.
    std::fs::write(
        root.join(".pitex-live/main/main.synctex"),
        format!("SyncTeX Version:1\nInput:1:{}/main.tex\n", root.display()),
    )
    .unwrap();
    fx.model.build_state = WorkspaceBuildState::Failed("Build cancelled.".into());
    fx.model.restore_built_preview();
    // No refresh was issued — nothing to apply; the retained artifact
    // and honest status are untouched.
    assert!(rx_is_empty(&fx.rx));
    assert!(fx.model.synctex_binding.is_none());
    assert!(matches!(
        fx.model.build_state,
        WorkspaceBuildState::Failed(_)
    ));
    assert_eq!(
        fx.model.retained_pdf.as_ref().map(|r| r.artifact.as_str()),
        Some(".pitex-live/main/main.pdf")
    );
}

fn rx_is_empty(rx: &Receiver<WorkspaceMessage>) -> bool {
    rx.recv_timeout(Duration::from_millis(300)).is_err()
}

fn custom_without_outdir_rejected() {
    let mut fx = Fixture::open("nooutdir", "main.tex", "latexmk -pdf {file}");
    fx.edit("main.tex", "% edit\n");
    fx.fire();
    // Nothing ran — the reservation completed against a clear,
    // non-modal error and the scheduler slot is free.
    assert!(fx.model.active_run.is_none());
    assert!(matches!(fx.model.build_state, WorkspaceBuildState::Failed(_)));
    assert_eq!(fx.model.console_section, ConsoleSection::Assistant, "the section the user chose stays");
    assert!(!fx.model.bottom_panel_visible);
    assert!(fx.model.live.active().is_none());
    // And the scheduler still accepts the next edit.
    fx.edit("main.tex", "% retry\n");
    assert!(fx.model.live.pending_deadline().is_some());
}

fn tectonic_preset_and_quoting() {
    // The shipped preset rewrites to a known-safe --outdir form.
    assert_eq!(
        WorkspaceModel::live_effective_command(WorkspaceModel::TECTONIC_PRESET_COMMAND)
            .as_deref(),
        Ok("tectonic --synctex --outdir {outdir} {file}")
    );
    assert!(WorkspaceModel::live_effective_command("latexmk -pdf {file}").is_err());
    assert_eq!(
        WorkspaceModel::live_effective_command("latexmk -outdir={outdir} {file}")
            .as_deref(),
        Ok("latexmk -outdir={outdir} {file}")
    );

    let fx = Fixture::open("quoting", "my file.tex", "unused");
    let model = &fx.model;
    // Manual `{file}` stays verbatim — existing templates relied on it.
    assert_eq!(
        model.substitute_command_placeholders("latexmk {file}", "/bin/bash"),
        "latexmk my file.tex"
    );
    // Already-quoted spans collapse to a single quoting layer.
    assert_eq!(
        model.substitute_command_placeholders("latexmk \"{file}\"", "/bin/bash"),
        "latexmk 'my file.tex'"
    );
    // Live mode quotes every value for POSIX shells — also the remote
    // context, which always runs under the device's `/bin/sh`.
    assert_eq!(
        model.substitute_command_placeholders_live(
            "cp {file} {outdir}/o.pdf",
            ".pitex-live/my file",
            "/bin/sh",
        ),
        "cp 'my file.tex' '.pitex-live/my file'/o.pdf"
    );
    // cmd.exe gets double quotes — single quotes are literals there.
    // (Remote builds never reach this branch: they force `/bin/sh`.)
    assert_eq!(
        model.substitute_command_placeholders_live(
            "cp {file} {outdir}",
            ".pitex-live/my file",
            "cmd.exe",
        ),
        "cp \"my file.tex\" \".pitex-live/my file\""
    );
    // PowerShell takes the POSIX single-quote form too.
    assert_eq!(
        model.substitute_command_placeholders("type \"{file}\"", "pwsh"),
        "type 'my file.tex'"
    );
    // Manual `{outdir}` maps to the source's directory.
    assert_eq!(
        model.substitute_command_placeholders("latexmk -outdir={outdir} {file}", "/bin/bash"),
        "latexmk -outdir=. my file.tex"
    );
}

/// A blank build-command field runs the Settings fallback command, and only
/// while the shell approval switch is on.
fn blank_build_command_runs_fallback() {
    let mut fx = Fixture::open("fallback", "main.tex", "  ");
    fx.store.settings.build.shell_execution = ShellExecutionPreference::Custom {
        command: "touch fallback-ran".into(),
    };
    let marker = fx._dir.join("fallback-ran");
    fx.model.start_build(&fx.store, "en");
    let _ = fx.finish_next();
    assert!(marker.exists(), "the fallback command did not run");

    std::fs::remove_file(&marker).unwrap();
    fx.store.settings.build.custom_shell_acknowledged = false;
    fx.model.start_build(&fx.store, "en");
    assert!(fx.model.active_run.is_none());
    assert!(
        matches!(&fx.model.build_state, WorkspaceBuildState::Failed(m) if m.contains("Enable shell commands")),
        "expected the approval error, got {:?}",
        fx.model.build_state
    );
    assert!(!marker.exists());
}

/// TeX cuts its messages at column 79 without `max_print_line`, and with them
/// the source line of a warning. A width the user set stays.
#[test]
fn a_custom_command_runs_with_the_line_width_of_the_built_in_ones() {
    let width = |command: &str| {
        let mut f = Fixture::open("line-width", "main.tex", command);
        f.model.start_build(&f.store, "en");
        let _ = f.finish_next();
        std::fs::read_to_string(f._dir.join("width")).unwrap().trim().to_string()
    };
    std::env::remove_var("max_print_line");
    assert_eq!(width("echo $max_print_line > width"), "10000");
    assert_eq!(width("max_print_line=200 sh -c 'echo $max_print_line' > width"), "200");
    std::env::set_var("max_print_line", "120");
    let inherited = width("echo $max_print_line > width");
    std::env::remove_var("max_print_line");
    assert_eq!(inherited, "120");
}

/// Owner report: in an SSH project, Save on notes.md uploaded it and then
/// started the LaTeX compiler. An explicit Save builds only when it commits
/// a TeX build input — the active document or any other dirty session.
#[test]
fn an_explicit_save_builds_only_when_it_saves_a_tex_build_input() {
    let starts_build = |active: &str, dirty: &[&str]| {
        let mut f = Fixture::open_with(
            "save-build",
            "main.tex",
            "true",
            &[
                ("notes.md", "# notes\n"),
                ("README.markdown", "# readme\n"),
                ("chapters/intro.tex", "intro\n"),
                ("refs.bib", "@misc{a, title={A}}\n"),
            ],
        );
        for path in dirty {
            f.activate(path);
            edit(&mut f.model, path, "more\n");
        }
        f.activate(active);
        f.model.save_starts_build()
    };
    // The Linux tree opens only .tex/.bib/.md/.markdown as sources.
    for plain in ["notes.md", "README.markdown"] {
        assert!(!starts_build(plain, &[plain]), "saving {plain} must not build");
    }
    assert!(starts_build("main.tex", &[]), "Save on the main .tex still builds");
    assert!(starts_build("main.tex", &["main.tex"]));
    assert!(starts_build("chapters/intro.tex", &["chapters/intro.tex"]));
    assert!(starts_build("refs.bib", &["refs.bib"]));
    // Save writes every dirty session; an unsaved chapter .tex goes too.
    assert!(starts_build("notes.md", &["chapters/intro.tex", "notes.md"]));
}
