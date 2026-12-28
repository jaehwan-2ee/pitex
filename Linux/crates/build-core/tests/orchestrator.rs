//! Port of `Packages/TexCore/Tests/TexCoreTests/BuildOrchestratorTests.swift`.

use build_core::*;
use std::collections::{HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};

// ---------------------------------------------------------------------------
// Fixture

struct Fixture {
    root: PathBuf,
    source_url: PathBuf,
    output_url: PathBuf,
    target: BuildTarget,
}

impl Fixture {
    fn unique_root() -> PathBuf {
        use std::sync::atomic::{AtomicU64, Ordering};
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!(
            "BuildOrchestratorTests-{}-{nanos}-{id}",
            std::process::id()
        ))
    }

    fn new(extra_generated: &[&str]) -> Self {
        let root = Self::unique_root();
        std::fs::create_dir_all(&root).unwrap();
        let source_url = root.join("main.tex");
        let output_url = root.join("main.pdf");
        std::fs::write(&source_url, "source").unwrap();
        let mut generated: HashSet<String> =
            extra_generated.iter().map(|s| s.to_string()).collect();
        generated.insert("main.pdf".to_string());
        let target = BuildTarget::new(
            &root,
            "main.tex",
            "main.pdf",
            generated,
            if extra_generated.contains(&"build") {
                Some("build".to_string())
            } else {
                None
            },
        )
        .unwrap();
        Self {
            root,
            source_url,
            output_url,
            target,
        }
    }

    /// A nested-source project built into `.pitex-live/`.
    fn live(source_path: &str) -> Self {
        let root = Self::unique_root();
        let source_url = root.join(source_path);
        std::fs::create_dir_all(source_url.parent().unwrap()).unwrap();
        std::fs::write(&source_url, "source").unwrap();
        let target = BuildTarget::live(&root, source_path).unwrap();
        let output_url = target.project_root.join(&target.output_pdf_path);
        Self {
            root,
            source_url,
            output_url,
            target,
        }
    }

    /// Paths resolved the way `BuildTarget` sees them (project root has
    /// symlinks resolved at initialization).
    fn resolved(&self, relative_path: &str) -> PathBuf {
        self.target.project_root.join(relative_path)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

// ---------------------------------------------------------------------------
// FakeExecutor — a Mutex+Condvar port of the Swift actor fake.

enum Behavior {
    Success {
        chunks: Vec<BuildProcessOutput>,
        pdf: Option<Vec<u8>>,
    },
    Failure {
        exit_code: i32,
        chunks: Vec<BuildProcessOutput>,
        partial_pdf: Option<Vec<u8>>,
    },
    ToolMissing(String),
    WaitForCancellation {
        partial_pdf: Option<Vec<u8>>,
    },
}

/// How the fake writes its PDF: in place, as TeX engines and latexmk do;
/// renamed in by the command itself (a custom build's `mv`); or renamed
/// in and reported, as a remote build's fetch does.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Writes {
    InPlace,
    Renamed,
    Placed,
}

struct FakeState {
    behaviors: VecDeque<Behavior>,
    requests: Vec<BuildProcessRequest>,
    pending: Option<(BuildProcessRequest, Option<Vec<u8>>)>,
    /// What a cancelled request's write placed.
    placed: Option<FileIdentity>,
}

struct FakeExecutor {
    state: Mutex<FakeState>,
    started: Condvar,
    resumed: Condvar,
    pdf_path: String,
    writes: Writes,
}

impl FakeExecutor {
    fn new(behaviors: Vec<Behavior>) -> Self {
        Self::with_pdf_path(behaviors, "main.pdf")
    }

    fn with_pdf_path(behaviors: Vec<Behavior>, pdf_path: &str) -> Self {
        Self {
            state: Mutex::new(FakeState {
                behaviors: behaviors.into(),
                requests: Vec::new(),
                pending: None,
                placed: None,
            }),
            started: Condvar::new(),
            resumed: Condvar::new(),
            pdf_path: pdf_path.to_string(),
            writes: Writes::InPlace,
        }
    }

    fn writing(behaviors: Vec<Behavior>, writes: Writes) -> Self {
        Self { writes, ..Self::new(behaviors) }
    }

    /// The result of a run that exited with `exit_code` after `placed`.
    fn result(&self, exit_code: i32, placed: Option<FileIdentity>) -> BuildProcessResult {
        BuildProcessResult {
            exit_code,
            placed_outputs: (self.writes == Writes::Placed).then(|| placed.into_iter().collect()),
        }
    }

    fn wait_until_started(&self) {
        let mut state = self.state.lock().unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while state.pending.is_none() {
            let Some(remaining) = deadline.checked_duration_since(std::time::Instant::now()) else {
                panic!("executor never reached the pending state");
            };
            let (guard, result) = self.started.wait_timeout(state, remaining).unwrap();
            state = guard;
            if result.timed_out() && state.pending.is_none() {
                panic!("executor never reached the pending state");
            }
        }
    }

    fn request_count(&self) -> usize {
        self.state.lock().unwrap().requests.len()
    }

    fn executables(&self) -> Vec<String> {
        self.state
            .lock()
            .unwrap()
            .requests
            .iter()
            .filter_map(|r| match &r.command {
                BuildProcessCommand::Direct(plan) => Some(plan.executable.clone()),
                _ => None,
            })
            .collect()
    }

    fn direct_arguments(&self) -> Vec<Vec<String>> {
        self.state
            .lock()
            .unwrap()
            .requests
            .iter()
            .filter_map(|r| match &r.command {
                BuildProcessCommand::Direct(plan) => Some(plan.arguments.clone()),
                _ => None,
            })
            .collect()
    }

    fn shell_commands(&self) -> Vec<String> {
        self.state
            .lock()
            .unwrap()
            .requests
            .iter()
            .filter_map(|r| match &r.command {
                BuildProcessCommand::LoginShell(plan) => Some(plan.command.clone()),
                _ => None,
            })
            .collect()
    }

    fn write_pdf(&self, data: &Option<Vec<u8>>, request: &BuildProcessRequest) -> Option<FileIdentity> {
        let data = data.as_ref()?;
        let path = request.project_root.join(&self.pdf_path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        if self.writes == Writes::InPlace {
            std::fs::write(&path, data).unwrap();
            return None;
        }
        let staged = path.with_file_name(".fake-staged.pdf");
        std::fs::write(&staged, data).unwrap();
        let identity = file_identity(&staged).unwrap().unwrap().0;
        std::fs::rename(&staged, &path).unwrap();
        Some(identity)
    }
}

impl BuildProcessExecuting for FakeExecutor {
    fn execute(
        &self,
        request: &BuildProcessRequest,
        output: &mut (dyn FnMut(BuildProcessOutput) + Send),
    ) -> Result<BuildProcessResult, BuildProcessExecutorError> {
        let behavior = {
            let mut state = self.state.lock().unwrap();
            state.requests.push(request.clone());
            state
                .behaviors
                .pop_front()
                .ok_or_else(|| BuildProcessExecutorError::LaunchFailed("unexpected request".into()))?
        };
        match behavior {
            Behavior::Success { chunks, pdf } => {
                for chunk in chunks {
                    output(chunk);
                }
                let placed = self.write_pdf(&pdf, request);
                Ok(self.result(0, placed))
            }
            Behavior::Failure {
                exit_code,
                chunks,
                partial_pdf,
            } => {
                for chunk in chunks {
                    output(chunk);
                }
                let placed = self.write_pdf(&partial_pdf, request);
                Ok(self.result(exit_code, placed))
            }
            Behavior::ToolMissing(tool) => Err(BuildProcessExecutorError::ToolNotFound(tool)),
            Behavior::WaitForCancellation { partial_pdf } => {
                let mut state = self.state.lock().unwrap();
                state.pending = Some((request.clone(), partial_pdf));
                self.started.notify_all();
                while state.pending.is_some() {
                    let (guard, _) = self
                        .resumed
                        .wait_timeout(state, std::time::Duration::from_secs(5))
                        .unwrap();
                    state = guard;
                }
                let placed = state.placed.take();
                Ok(self.result(0, placed))
            }
        }
    }

    fn cancel(&self, build_id: &BuildID) {
        let mut state = self.state.lock().unwrap();
        if let Some((pending_request, partial_pdf)) = state.pending.take() {
            if pending_request.build_id == *build_id {
                state.placed = self.write_pdf(&partial_pdf, &pending_request);
            }
            self.resumed.notify_all();
        }
    }
}

fn chunk(text: &str, channel: BuildLogChannel) -> BuildProcessOutput {
    BuildProcessOutput {
        channel,
        bytes: text.as_bytes().to_vec(),
    }
}

struct EventRecorder {
    events: Mutex<Vec<BuildEvent>>,
}
impl EventRecorder {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            events: Mutex::new(Vec::new()),
        })
    }
    fn handler(self: &Arc<Self>) -> EventHandler {
        let this = Arc::clone(self);
        Arc::new(move |event| {
            this.events.lock().unwrap().push(event);
        })
    }
    fn log_sequences(&self) -> Vec<u64> {
        self.events
            .lock()
            .unwrap()
            .iter()
            .filter_map(|e| match e {
                BuildEvent::Log(entry) => Some(entry.sequence),
                _ => None,
            })
            .collect()
    }
}

// ---------------------------------------------------------------------------

/// Wraps an `Arc<FakeExecutor>` so the test can inspect it after moving the
/// executor into the orchestrator.
struct FakeExecutorRef(Arc<FakeExecutor>);
impl BuildProcessExecuting for FakeExecutorRef {
    fn execute(
        &self,
        request: &BuildProcessRequest,
        output: &mut (dyn FnMut(BuildProcessOutput) + Send),
    ) -> Result<BuildProcessResult, BuildProcessExecutorError> {
        self.0.execute(request, output)
    }
    fn cancel(&self, build_id: &BuildID) {
        self.0.cancel(build_id)
    }
}

#[test]
fn successful_multi_pass_build_runs_in_order_and_publishes_ordered_logs() {
    let fixture = Fixture::new(&[]);
    let fake = Arc::new(FakeExecutor::new(vec![
        Behavior::Success {
            chunks: vec![chunk("first\n", BuildLogChannel::StandardOutput)],
            pdf: None,
        },
        Behavior::Success {
            chunks: vec![chunk("second\n", BuildLogChannel::StandardOutput)],
            pdf: None,
        },
        Behavior::Success {
            chunks: vec![chunk("third\n", BuildLogChannel::StandardOutput)],
            pdf: Some(b"%PDF-v1".to_vec()),
        },
    ]));
    let orchestrator = BuildOrchestrator::new(FakeExecutorRef(Arc::clone(&fake)));
    orchestrator
        .select(
            fixture.target.clone(),
            BuildPipeline::Stages(vec![
                BuildStagePlan {
                    tool: BuildToolStage::Pdflatex,
                    options: EngineOptions::default(),
                },
                BuildStagePlan {
                    tool: BuildToolStage::Bibtex,
                    options: EngineOptions::default(),
                },
                BuildStagePlan {
                    tool: BuildToolStage::Pdflatex,
                    options: EngineOptions::default(),
                },
            ]),
        )
        .unwrap();
    let events = EventRecorder::new();
    let outcome = orchestrator
        .build(BuildID::new("multi").unwrap(), events.handler())
        .unwrap();

    assert_eq!(
        fake.executables(),
        ["pdflatex", "bibtex", "pdflatex"]
    );
    assert_eq!(events.log_sequences(), [0, 1, 2]);
    match outcome.lifecycle {
        BuildLifecycle::Succeeded { exit_code, .. } => assert_eq!(exit_code, 0),
        other => panic!("unexpected lifecycle {other:?}"),
    }
    assert_eq!(
        outcome.artifact_disposition,
        BuildArtifactDisposition::ReplacedWithSuccessfulPDF
    );
    assert_eq!(orchestrator.successful_pdf(), Some(b"%PDF-v1".to_vec()));
}

#[test]
fn log_text_survives_utf8_sequences_split_across_chunks() {
    let text = "한국어 로그 👩🏽‍💻 é\n";
    let bytes = text.as_bytes();
    let stdout_of = |chunks: Vec<BuildProcessOutput>| {
        let fixture = Fixture::new(&[]);
        let fake = Arc::new(FakeExecutor::new(vec![Behavior::Success {
            chunks,
            pdf: Some(b"%PDF".to_vec()),
        }]));
        let orchestrator = BuildOrchestrator::new(FakeExecutorRef(Arc::clone(&fake)));
        orchestrator
            .select(
                fixture.target.clone(),
                BuildPipeline::Stages(vec![BuildStagePlan { tool: BuildToolStage::Pdflatex, options: EngineOptions::default() }]),
            )
            .unwrap();
        let events = EventRecorder::new();
        orchestrator.build(BuildID::new("utf8").unwrap(), events.handler()).unwrap();
        let sequences = events.log_sequences();
        assert!(sequences.windows(2).all(|pair| pair[0] < pair[1]), "{sequences:?}");
        let stdout: String = events
            .events
            .lock()
            .unwrap()
            .iter()
            .filter_map(|event| match event {
                BuildEvent::Log(entry) if entry.channel == BuildLogChannel::StandardOutput => {
                    Some(entry.text.clone())
                }
                _ => None,
            })
            .collect();
        stdout
    };
    let raw = |channel, bytes: &[u8]| BuildProcessOutput { channel, bytes: bytes.to_vec() };
    // R11W-14: a line in the console's code page is text there, wherever a
    // chunk cuts it; every OEM code page has these two bytes.
    #[cfg(windows)]
    for split in 1..8 {
        let line = b"log\n\xb0\xa1\r\nend\n";
        let stdout = stdout_of(vec![
            raw(BuildLogChannel::StandardOutput, &line[..split]),
            raw(BuildLogChannel::StandardOutput, &line[split..]),
        ]);
        assert!(stdout.starts_with("log\n") && stdout.ends_with("\r\nend\n"), "split at {split}: {stdout:?}");
        assert!(!stdout.contains('\u{FFFD}'), "split at {split}: {stdout:?}");
    }
    for split in 1..bytes.len() {
        // A stderr chunk in between must not disturb stdout's carry.
        let stdout = stdout_of(vec![
            raw(BuildLogChannel::StandardOutput, &bytes[..split]),
            raw(BuildLogChannel::StandardError, b"err\n"),
            raw(BuildLogChannel::StandardOutput, &bytes[split..]),
        ]);
        assert_eq!(stdout, text, "split at byte {split}");
    }
    // A sequence still cut off when the process ends stays in the log,
    // decoded lossily as before.
    let cut = "a한".as_bytes();
    assert_eq!(stdout_of(vec![raw(BuildLogChannel::StandardOutput, &cut[..3])]), "a\u{FFFD}");
}

#[test]
fn tool_missing_fails_closed_without_trying_another_stage() {
    let fixture = Fixture::new(&[]);
    let fake = Arc::new(FakeExecutor::new(vec![Behavior::ToolMissing("xelatex".into())]));
    let orchestrator = BuildOrchestrator::new(FakeExecutorRef(Arc::clone(&fake)));
    orchestrator
        .select(
            fixture.target.clone(),
            BuildPipeline::Stages(vec![
                BuildStagePlan {
                    tool: BuildToolStage::Xelatex,
                    options: EngineOptions::default(),
                },
                BuildStagePlan {
                    tool: BuildToolStage::Pdflatex,
                    options: EngineOptions::default(),
                },
            ]),
        )
        .unwrap();

    let error = orchestrator
        .build(
            BuildID::new("missing").unwrap(),
            EventRecorder::new().handler(),
        )
        .unwrap_err();
    assert!(
        matches!(error, BuildOrchestratorError::ProcessError(_)),
        "unexpected error: {error:?}"
    );
    assert_eq!(fake.request_count(), 1);
}

#[test]
fn parser_handles_every_utf8_and_line_boundary_split() {
    let root = Path::new("/tmp/project");
    let bytes = "main.tex:12:4: warning: café 漢字\n".as_bytes();

    for split in 0..=bytes.len() {
        let mut parser = BuildLogParser::new(root);
        let mut issues = parser.consume_bytes(&bytes[..split], BuildLogChannel::StandardError);
        issues.extend(parser.consume_bytes(&bytes[split..], BuildLogChannel::StandardError));
        issues.extend(parser.finish());
        assert_eq!(issues.len(), 1, "split {split}");
        assert_eq!(issues[0].message, "warning: café 漢字");
        assert_eq!(issues[0].file.as_deref(), Some("main.tex"));
        assert_eq!(issues[0].line, Some(12));
        assert_eq!(issues[0].column, Some(3));
        assert!(issues[0].is_clickable());
    }
}

#[test]
fn file_line_column_converts_from_one_based_to_zero_based() {
    let mut parser = BuildLogParser::new(Path::new("/tmp/project"));
    let mut issues = parser.consume(
        "main.tex:1:1: Undefined control sequence.\nmain.tex:2:4: Undefined control sequence.\nmain.tex:3:0: warning: zero column\n",
        BuildLogChannel::StandardOutput,
    );
    issues.extend(parser.finish());
    assert_eq!(issues.len(), 3);
    assert_eq!(issues[0].column, Some(0));
    assert_eq!(issues[0].underline_range("\\badcmd ok"), Some(0..7));
    assert_eq!(issues[1].column, Some(3));
    assert_eq!(issues[1].underline_range("ab \\badcmd ok"), Some(3..10));
    assert_eq!(issues[2].column, None);
}

#[test]
fn parser_tracks_nested_files_classic_errors_warnings_and_control_characters() {
    let mut parser = BuildLogParser::new(Path::new("/work/project"));
    let mut issues = parser.consume(
        "(./main.tex\n(./chapters/one.tex\n! Undefined control sequence.\nl.27 \\bad\n)\nOverfull \\hbox (2.0pt too wide) at lines 40--41\nWarning--empty journal\u{1B}\n",
        BuildLogChannel::StandardOutput,
    );
    issues.extend(parser.finish());

    let severities: Vec<BuildIssueSeverity> = issues.iter().map(|i| i.severity).collect();
    assert_eq!(
        severities,
        [
            BuildIssueSeverity::Error,
            BuildIssueSeverity::Warning,
            BuildIssueSeverity::Warning
        ]
    );
    assert_eq!(issues[0].file.as_deref(), Some("chapters/one.tex"));
    assert_eq!(issues[0].line, Some(27));
    assert_eq!(issues[1].file.as_deref(), Some("main.tex"));
    assert_eq!(issues[1].line, Some(40));
    assert!(issues[2].message.contains("\\u{1B}"));
}

/// GAP-12: Stop on first error reaches the engines as an argv word:
/// -halt-on-error for a direct engine, -latexoption for latexmk.
#[test]
fn halt_on_error_reaches_direct_engines_and_the_default_latexmk_preset() {
    let fixture = Fixture::new(&[]);
    let fake = Arc::new(FakeExecutor::new(vec![
        Behavior::Success { chunks: vec![], pdf: None },
        Behavior::Success { chunks: vec![], pdf: Some(b"%PDF".to_vec()) },
    ]));
    let orchestrator = BuildOrchestrator::new(FakeExecutorRef(Arc::clone(&fake)));
    let options = EngineOptions { halt_on_error: true, ..EngineOptions::default() };
    orchestrator
        .select(
            fixture.target.clone(),
            BuildPipeline::Stages(vec![
                BuildStagePlan { tool: BuildToolStage::Xelatex, options: options.clone() },
                BuildStagePlan { tool: BuildToolStage::LatexmkXeLaTeX, options },
            ]),
        )
        .unwrap();
    orchestrator.build(BuildID::new("options").unwrap(), EventRecorder::new().handler()).unwrap();
    let arguments = fake.direct_arguments();
    assert_eq!(arguments[0], ["-synctex=1", "-interaction=nonstopmode", "-file-line-error", "-halt-on-error", "main.tex"]);
    assert_eq!(
        arguments[1],
        ["-pdfxe", "-cd", "-synctex=1", "-interaction=nonstopmode", "-file-line-error", "-latexoption=-halt-on-error", "main.tex"]
    );
}

#[test]
fn duplicate_issues_are_emitted_once() {
    let fixture = Fixture::new(&[]);
    let line = chunk("main.tex:3: warning: duplicate\n", BuildLogChannel::StandardError);
    let fake = Arc::new(FakeExecutor::new(vec![Behavior::Success {
        chunks: vec![line.clone(), line],
        pdf: Some(b"%PDF".to_vec()),
    }]));
    let orchestrator = BuildOrchestrator::new(FakeExecutorRef(Arc::clone(&fake)));
    orchestrator
        .select(
            fixture.target.clone(),
            BuildPipeline::single_pass(BuildToolStage::Pdflatex, EngineOptions::default()),
        )
        .unwrap();
    let outcome = orchestrator
        .build(
            BuildID::new("dedupe").unwrap(),
            EventRecorder::new().handler(),
        )
        .unwrap();
    assert_eq!(outcome.issues.len(), 1);
}

#[test]
fn cancellation_wins_race_and_prohibits_remaining_passes() {
    let fixture = Fixture::new(&[]);
    let fake = Arc::new(FakeExecutor::new(vec![
        Behavior::WaitForCancellation {
            partial_pdf: Some(b"%PDF-partial".to_vec()),
        },
        Behavior::Success {
            chunks: vec![],
            pdf: Some(b"must-not-run".to_vec()),
        },
    ]));
    let orchestrator = BuildOrchestrator::new(FakeExecutorRef(Arc::clone(&fake)));
    orchestrator
        .select(
            fixture.target.clone(),
            BuildPipeline::Stages(vec![
                BuildStagePlan {
                    tool: BuildToolStage::Pdflatex,
                    options: EngineOptions::default(),
                },
                BuildStagePlan {
                    tool: BuildToolStage::Pdflatex,
                    options: EngineOptions::default(),
                },
            ]),
        )
        .unwrap();

    let orchestrator = Arc::new(orchestrator);
    let orchestrator2 = Arc::clone(&orchestrator);
    let id = BuildID::new("cancel").unwrap();
    let handle = std::thread::spawn(move || {
        orchestrator2.build(id, EventRecorder::new().handler())
    });
    fake.wait_until_started();
    orchestrator.cancel(0).unwrap();

    let outcome = handle.join().unwrap().unwrap();
    assert!(
        matches!(outcome.lifecycle, BuildLifecycle::Cancelled { .. }),
        "cancellation must win over the child result"
    );
    assert_eq!(fake.request_count(), 1);
    assert!(!fixture.output_url.exists());
}

#[test]
fn partial_pdf_cannot_replace_last_successful_pdf() {
    let fixture = Fixture::new(&[]);
    let fake = Arc::new(FakeExecutor::new(vec![
        Behavior::Success {
            chunks: vec![],
            pdf: Some(b"%PDF-good".to_vec()),
        },
        Behavior::Failure {
            exit_code: 1,
            chunks: vec![],
            partial_pdf: Some(b"bad".to_vec()),
        },
    ]));
    let orchestrator = BuildOrchestrator::new(FakeExecutorRef(Arc::clone(&fake)));
    orchestrator
        .select(
            fixture.target.clone(),
            BuildPipeline::single_pass(BuildToolStage::Pdflatex, EngineOptions::default()),
        )
        .unwrap();
    orchestrator
        .build(
            BuildID::new("good").unwrap(),
            EventRecorder::new().handler(),
        )
        .unwrap();

    let error = orchestrator
        .build(
            BuildID::new("bad").unwrap(),
            EventRecorder::new().handler(),
        )
        .unwrap_err();
    assert_eq!(
        error,
        BuildOrchestratorError::ProcessFailed {
            stage: 0,
            exit_code: 1
        }
    );
    assert_eq!(std::fs::read(&fixture.output_url).unwrap(), b"%PDF-good".to_vec());
    assert_eq!(orchestrator.successful_pdf(), Some(b"%PDF-good".to_vec()));
    assert_eq!(
        orchestrator
            .last_outcome()
            .unwrap()
            .artifact_disposition,
        BuildArtifactDisposition::PreservedLastSuccessfulPDF {
            partial_output_was_discarded: true
        }
    );
}

#[test]
fn custom_login_shell_command_is_authoritative_and_runs_exactly_once() {
    let fixture = Fixture::new(&[]);
    let authority = ShellAuthority::new(
        ShellAuthoritySource::UserConfiguration,
        true,
        "Test-approved custom build",
    )
    .unwrap();
    let command = LoginShellCommandPlan::new(
        "/bin/sh",
        "printf custom",
        WorkingDirectoryPolicy::ProjectRoot,
        EnvironmentPolicy::Inherit {
            overrides: Default::default(),
        },
        authority,
    )
    .unwrap();
    let fake = Arc::new(FakeExecutor::new(vec![Behavior::Success {
        chunks: vec![],
        pdf: Some(b"%PDF-custom".to_vec()),
    }]));
    let orchestrator = BuildOrchestrator::new(FakeExecutorRef(Arc::clone(&fake)));
    orchestrator
        .select(fixture.target.clone(), BuildPipeline::Custom(command))
        .unwrap();

    orchestrator
        .build(
            BuildID::new("custom").unwrap(),
            EventRecorder::new().handler(),
        )
        .unwrap();

    assert_eq!(fake.request_count(), 1);
    assert_eq!(fake.shell_commands(), ["printf custom"]);
    assert!(fake.executables().is_empty());
}

#[test]
fn cleanup_only_removes_declared_generated_children() {
    let fixture = Fixture::new(&["main.aux", "build"]);
    std::fs::write(fixture.root.join("main.aux"), "aux").unwrap();
    std::fs::create_dir(fixture.root.join("build")).unwrap();
    let fake = Arc::new(FakeExecutor::new(vec![]));
    let orchestrator = BuildOrchestrator::new(FakeExecutorRef(Arc::clone(&fake)));
    orchestrator
        .select(
            fixture.target.clone(),
            BuildPipeline::single_pass(BuildToolStage::Pdflatex, EngineOptions::default()),
        )
        .unwrap();

    let removed = orchestrator
        .cleanup(&CleanupPolicy::RemoveKnownAuxiliaryFiles(
            ["main.aux".to_string()].into_iter().collect(),
        ))
        .unwrap();
    assert_eq!(removed, ["main.aux"]);
    assert_eq!(
        orchestrator
            .cleanup(&CleanupPolicy::RemoveKnownAuxiliaryFiles(
                ["main.tex".to_string()].into_iter().collect()
            ))
            .unwrap_err(),
        BuildOrchestratorError::UndeclaredGeneratedPath("main.tex".into())
    );
    assert_eq!(
        orchestrator
            .cleanup(&CleanupPolicy::RemoveKnownAuxiliaryFiles(
                ["../outside.aux".to_string()].into_iter().collect()
            ))
            .unwrap_err(),
        BuildOrchestratorError::PathTraversal("../outside.aux".into())
    );
    assert!(fixture.source_url.exists());
}

#[test]
fn target_rejects_traversal_absolute_paths_and_source_in_build_directory() {
    let root = Path::new("/tmp/project");
    assert!(BuildTarget::new(
        root,
        "../main.tex",
        "main.pdf",
        ["main.pdf".to_string()].into_iter().collect(),
        None,
    )
    .is_err());
    assert!(BuildTarget::new(
        root,
        "main.tex",
        "/tmp/main.pdf",
        ["/tmp/main.pdf".to_string()].into_iter().collect(),
        None,
    )
    .is_err());
    assert!(BuildTarget::new(
        root,
        "build/main.tex",
        "build/main.pdf",
        ["build".to_string(), "build/main.pdf".to_string()]
            .into_iter()
            .collect(),
        Some("build".to_string()),
    )
    .is_err());
}

#[test]
fn latexmk_stages_pass_engine_flag_and_change_to_source_directory() {
    for (stage, engine) in [
        (BuildToolStage::Latexmk, "-pdf"),
        (BuildToolStage::LatexmkXeLaTeX, "-pdfxe"),
        (BuildToolStage::LatexmkLuaLaTeX, "-pdflua"),
    ] {
        let fixture = Fixture::new(&[]);
        let fake = Arc::new(FakeExecutor::new(vec![Behavior::Success {
            chunks: vec![],
            pdf: Some(b"%PDF".to_vec()),
        }]));
        let orchestrator = BuildOrchestrator::new(FakeExecutorRef(Arc::clone(&fake)));
        orchestrator
            .select(
                fixture.target.clone(),
                BuildPipeline::single_pass(stage, EngineOptions::default()),
            )
            .unwrap();
        let events = EventRecorder::new();
        orchestrator
            .build(BuildID::new("latexmk").unwrap(), events.handler())
            .unwrap();
        let state = fake.state.lock().unwrap();
        let BuildProcessCommand::Direct(plan) = &state.requests[0].command else {
            panic!("expected a direct latexmk invocation");
        };
        assert_eq!(plan.executable, "latexmk");
        assert_eq!(
            plan.arguments,
            [
                engine,
                "-cd",
                "-synctex=1",
                "-interaction=nonstopmode",
                "-file-line-error",
                "main.tex"
            ]
        );
    }
}

#[test]
fn live_target_passes_relative_output_paths_to_every_tool() {
    let fixture = Fixture::live("manuscript/main.tex");
    let fake = Arc::new(FakeExecutor::with_pdf_path(
        vec![
            Behavior::Success {
                chunks: vec![],
                pdf: None,
            },
            Behavior::Success {
                chunks: vec![],
                pdf: None,
            },
            Behavior::Success {
                chunks: vec![],
                pdf: Some(b"%PDF".to_vec()),
            },
        ],
        ".pitex-live/manuscript/main/main.pdf",
    ));
    let orchestrator = BuildOrchestrator::new(FakeExecutorRef(Arc::clone(&fake)));
    orchestrator
        .select(
            fixture.target.clone(),
            BuildPipeline::Stages(vec![
                BuildStagePlan {
                    tool: BuildToolStage::Latexmk,
                    options: EngineOptions::default(),
                },
                BuildStagePlan {
                    tool: BuildToolStage::Pdflatex,
                    options: EngineOptions::default(),
                },
                BuildStagePlan {
                    tool: BuildToolStage::Bibtex,
                    options: EngineOptions::default(),
                },
            ]),
        )
        .unwrap();

    orchestrator
        .build(
            BuildID::new("live-args").unwrap(),
            EventRecorder::new().handler(),
        )
        .unwrap();

    let arguments = fake.direct_arguments();
    // latexmk -cd enters manuscript/, so -outdir climbs back out with a
    // relative path that also works on a remote host.
    assert_eq!(
        arguments[0],
        [
            "-pdf",
            "-cd",
            "-synctex=1",
            "-interaction=nonstopmode",
            "-file-line-error",
            "-outdir=../.pitex-live/manuscript/main",
            "manuscript/main.tex"
        ]
    );
    assert_eq!(
        arguments[1],
        [
            "-synctex=1",
            "-interaction=nonstopmode",
            "-file-line-error",
            "-output-directory=.pitex-live/manuscript/main",
            "manuscript/main.tex"
        ]
    );
    assert_eq!(arguments[2], [".pitex-live/manuscript/main/main"]);
}

#[test]
fn unset_build_directory_keeps_existing_arguments() {
    let fixture = Fixture::new(&[]);
    let fake = Arc::new(FakeExecutor::new(vec![
        Behavior::Success {
            chunks: vec![],
            pdf: None,
        },
        Behavior::Success {
            chunks: vec![],
            pdf: None,
        },
        Behavior::Success {
            chunks: vec![],
            pdf: Some(b"%PDF".to_vec()),
        },
    ]));
    let orchestrator = BuildOrchestrator::new(FakeExecutorRef(Arc::clone(&fake)));
    orchestrator
        .select(
            fixture.target.clone(),
            BuildPipeline::Stages(vec![
                BuildStagePlan {
                    tool: BuildToolStage::Pdflatex,
                    options: EngineOptions::default(),
                },
                BuildStagePlan {
                    tool: BuildToolStage::Latexmk,
                    options: EngineOptions::default(),
                },
                BuildStagePlan {
                    tool: BuildToolStage::Bibtex,
                    options: EngineOptions::default(),
                },
            ]),
        )
        .unwrap();

    orchestrator
        .build(
            BuildID::new("plain-args").unwrap(),
            EventRecorder::new().handler(),
        )
        .unwrap();

    let arguments = fake.direct_arguments();
    assert_eq!(
        arguments[0],
        [
            "-synctex=1",
            "-interaction=nonstopmode",
            "-file-line-error",
            "main.tex"
        ]
    );
    assert_eq!(
        arguments[1],
        [
            "-pdf",
            "-cd",
            "-synctex=1",
            "-interaction=nonstopmode",
            "-file-line-error",
            "main.tex"
        ]
    );
    assert_eq!(arguments[2], ["main"]);
}

#[test]
fn live_build_isolates_outputs_and_mirrors_only_tex_subdirectories() {
    let fixture = Fixture::live("manuscript/main.tex");
    // A chapter that needs an aux directory under the output root.
    std::fs::create_dir_all(fixture.resolved("manuscript/chapters")).unwrap();
    std::fs::write(fixture.resolved("manuscript/chapters/chapter.tex"), "chapter").unwrap();
    // Non-TeX content and a dependency cache must not be mirrored.
    std::fs::create_dir_all(fixture.resolved("manuscript/assets")).unwrap();
    std::fs::write(fixture.resolved("manuscript/assets/logo.png"), "png").unwrap();
    std::fs::create_dir_all(fixture.resolved("node_modules/pkg")).unwrap();
    std::fs::write(fixture.resolved("node_modules/pkg/x.tex"), "vendored").unwrap();
    // A manual PDF beside the source is left untouched.
    let manual_pdf = fixture.resolved("manuscript/main.pdf");
    std::fs::write(&manual_pdf, "manual").unwrap();

    let fake = Arc::new(FakeExecutor::with_pdf_path(
        vec![Behavior::Success {
            chunks: vec![],
            pdf: Some(b"%PDF-live".to_vec()),
        }],
        ".pitex-live/manuscript/main/main.pdf",
    ));
    let orchestrator = BuildOrchestrator::new(FakeExecutorRef(Arc::clone(&fake)));
    orchestrator
        .select(
            fixture.target.clone(),
            BuildPipeline::single_pass(BuildToolStage::Latexmk, EngineOptions::default()),
        )
        .unwrap();

    let outcome = orchestrator
        .build(
            BuildID::new("live").unwrap(),
            EventRecorder::new().handler(),
        )
        .unwrap();

    assert_eq!(
        outcome.artifact_disposition,
        BuildArtifactDisposition::ReplacedWithSuccessfulPDF
    );
    let output = fixture.resolved(".pitex-live/manuscript/main");
    assert_eq!(
        std::fs::read(output.join("main.pdf")).unwrap(),
        b"%PDF-live".to_vec()
    );
    // Mirrored for latexmk's -cd view and for engines at the root.
    assert!(output.join("chapters").is_dir());
    assert!(output.join("manuscript/chapters").is_dir());
    assert!(!output.join("assets").exists());
    assert!(!output.join("manuscript/assets").exists());
    assert!(!output.join("node_modules").exists());
    assert_eq!(std::fs::read(&manual_pdf).unwrap(), b"manual".to_vec());
    // Git never lists the live output, so a Commit that stages everything cannot sweep it in.
    let git = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .args(args)
            .current_dir(&fixture.target.project_root)
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8(out.stdout).unwrap()
    };
    git(&["init", "-q"]);
    let status = git(&["status", "--porcelain", "--untracked-files=all"]);
    assert!(!status.contains(".pitex-live"), "{status}");
    assert!(status.contains("manuscript/main.tex"), "{status}");
}

#[cfg(unix)]
#[test]
fn output_child_symlink_escape_is_rejected() {
    let fixture = Fixture::live("manuscript/main.tex");
    std::fs::create_dir_all(fixture.resolved("manuscript/chapters")).unwrap();
    std::fs::write(fixture.resolved("manuscript/chapters/chapter.tex"), "chapter").unwrap();
    let output = fixture.resolved(".pitex-live/manuscript/main");
    std::fs::create_dir_all(&output).unwrap();
    let escape = std::env::temp_dir().join(format!("escape-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&escape);
    std::fs::create_dir(&escape).unwrap();
    std::os::unix::fs::symlink(&escape, output.join("chapters")).unwrap();

    let fake = Arc::new(FakeExecutor::new(vec![Behavior::Success {
        chunks: vec![],
        pdf: Some(b"%PDF".to_vec()),
    }]));
    let orchestrator = BuildOrchestrator::new(FakeExecutorRef(Arc::clone(&fake)));
    orchestrator
        .select(
            fixture.target.clone(),
            BuildPipeline::single_pass(BuildToolStage::Pdflatex, EngineOptions::default()),
        )
        .unwrap();

    let error = orchestrator
        .build(
            BuildID::new("escape").unwrap(),
            EventRecorder::new().handler(),
        )
        .unwrap_err();
    assert_eq!(error, BuildOrchestratorError::PathTraversal("chapters".into()));
    assert_eq!(fake.request_count(), 0);
    assert_eq!(std::fs::read_dir(&escape).unwrap().count(), 0);
    let _ = std::fs::remove_dir_all(&escape);
}

#[cfg(unix)]
#[test]
fn output_root_symlink_redirect_is_rejected_and_manual_pdf_survives() {
    let fixture = Fixture::live("manuscript/main.tex");
    let manual_pdf = fixture.resolved("manuscript/main.pdf");
    std::fs::write(&manual_pdf, "manual").unwrap();
    std::fs::create_dir_all(fixture.resolved(".pitex-live/manuscript")).unwrap();
    // An in-project redirect: .pitex-live/manuscript/main -> manuscript.
    std::os::unix::fs::symlink(
        fixture.resolved("manuscript"),
        fixture.resolved(".pitex-live/manuscript/main"),
    )
    .unwrap();

    let fake = Arc::new(FakeExecutor::new(vec![Behavior::Success {
        chunks: vec![],
        pdf: Some(b"%PDF".to_vec()),
    }]));
    let orchestrator = BuildOrchestrator::new(FakeExecutorRef(Arc::clone(&fake)));
    orchestrator
        .select(
            fixture.target.clone(),
            BuildPipeline::single_pass(BuildToolStage::Pdflatex, EngineOptions::default()),
        )
        .unwrap();

    let error = orchestrator
        .build(
            BuildID::new("redirect").unwrap(),
            EventRecorder::new().handler(),
        )
        .unwrap_err();
    assert_eq!(
        error,
        BuildOrchestratorError::PathTraversal(".pitex-live/manuscript/main".into())
    );
    assert_eq!(fake.request_count(), 0);
    assert_eq!(std::fs::read(&manual_pdf).unwrap(), b"manual".to_vec());
}

/// R11W-12: the folders an earlier build made keep their spelling when a
/// source folder or the main file is renamed only in letter case.
#[cfg(windows)]
#[test]
fn a_rename_in_letter_case_only_keeps_live_builds_working() {
    let fixture = Fixture::live("main.tex");
    std::fs::create_dir_all(fixture.resolved("Chapters")).unwrap();
    std::fs::write(fixture.resolved("Chapters/one.tex"), "chapter").unwrap();
    let build = |target: BuildTarget| {
        let pdf_path = target.output_pdf_path.clone();
        let fake = Arc::new(FakeExecutor::with_pdf_path(
            vec![Behavior::Success { chunks: vec![], pdf: Some(b"%PDF-live".to_vec()) }],
            &pdf_path,
        ));
        let orchestrator = BuildOrchestrator::new(FakeExecutorRef(fake));
        orchestrator
            .select(target, BuildPipeline::single_pass(BuildToolStage::Latexmk, EngineOptions::default()))
            .unwrap();
        orchestrator
            .build(BuildID::new("case").unwrap(), EventRecorder::new().handler())
            .unwrap()
            .artifact_disposition
    };
    assert_eq!(build(fixture.target.clone()), BuildArtifactDisposition::ReplacedWithSuccessfulPDF);
    std::fs::rename(fixture.resolved("Chapters"), fixture.resolved("chapters")).unwrap();
    std::fs::rename(fixture.resolved("main.tex"), fixture.resolved("Main.tex")).unwrap();
    let renamed = BuildTarget::live(&fixture.root, "Main.tex").unwrap();
    assert_eq!(build(renamed), BuildArtifactDisposition::ReplacedWithSuccessfulPDF);
}

#[test]
fn build_directory_setup_failure_clears_active_for_retry() {
    let fixture = Fixture::live("manuscript/main.tex");
    // A regular file where a directory must be created.
    std::fs::write(fixture.resolved(".pitex-live"), "blocker").unwrap();

    let fake = Arc::new(FakeExecutor::with_pdf_path(
        vec![Behavior::Success {
            chunks: vec![],
            pdf: Some(b"%PDF".to_vec()),
        }],
        ".pitex-live/manuscript/main/main.pdf",
    ));
    let orchestrator = BuildOrchestrator::new(FakeExecutorRef(Arc::clone(&fake)));
    orchestrator
        .select(
            fixture.target.clone(),
            BuildPipeline::single_pass(BuildToolStage::Pdflatex, EngineOptions::default()),
        )
        .unwrap();

    orchestrator
        .build(
            BuildID::new("blocked").unwrap(),
            EventRecorder::new().handler(),
        )
        .unwrap_err();
    assert_eq!(
        orchestrator.last_outcome().unwrap().artifact_disposition,
        BuildArtifactDisposition::NoPDF {
            partial_output_was_discarded: false
        }
    );

    std::fs::remove_file(fixture.resolved(".pitex-live")).unwrap();
    let outcome = orchestrator
        .build(
            BuildID::new("retry").unwrap(),
            EventRecorder::new().handler(),
        )
        .unwrap();
    assert_eq!(
        outcome.artifact_disposition,
        BuildArtifactDisposition::ReplacedWithSuccessfulPDF
    );
}

#[test]
fn cancel_racing_build_start_does_not_panic_or_wedge() {
    for _ in 0..16 {
        let fixture = Fixture::new(&[]);
        let fake = Arc::new(FakeExecutor::new(vec![Behavior::Success {
            chunks: vec![],
            pdf: Some(b"%PDF".to_vec()),
        }]));
        let orchestrator = Arc::new(BuildOrchestrator::new(FakeExecutorRef(Arc::clone(&fake))));
        orchestrator
            .select(
                fixture.target.clone(),
                BuildPipeline::single_pass(BuildToolStage::Pdflatex, EngineOptions::default()),
            )
            .unwrap();
        let worker = Arc::clone(&orchestrator);
        let handle = std::thread::spawn(move || {
            worker.build(BuildID::new("race").unwrap(), EventRecorder::new().handler())
        });
        // May land before or after `active` is installed; either way the
        // build thread must return, never panic on a stale lifecycle read.
        let _ = orchestrator.cancel(0);
        let _ = handle.join().unwrap();
    }
}

/// A cancel triggered by the `StageStarted` callback itself wins before
/// the stage launches — the executor is never invoked at all.
#[test]
fn stage_started_cancellation_prevents_executor() {
    let fixture = Fixture::new(&[]);
    let fake = Arc::new(FakeExecutor::new(vec![Behavior::Success {
        chunks: vec![],
        pdf: Some(b"must-not-run".to_vec()),
    }]));
    let orchestrator = Arc::new(BuildOrchestrator::new(FakeExecutorRef(Arc::clone(&fake))));
    orchestrator
        .select(
            fixture.target.clone(),
            BuildPipeline::single_pass(BuildToolStage::Pdflatex, EngineOptions::default()),
        )
        .unwrap();

    // A reentrant cancel on the callback's own thread would deadlock the
    // handler lock, so a helper thread cancels while the callback spins
    // until the flag is visible — the post-event guard then
    // deterministically refuses to launch.
    let canceller = Arc::clone(&orchestrator);
    let handler: EventHandler = Arc::new(move |event| {
        if !matches!(event, BuildEvent::StageStarted { .. }) {
            return;
        }
        let orchestrator = Arc::clone(&canceller);
        std::thread::spawn(move || {
            let _ = orchestrator.cancel(0);
        });
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !matches!(canceller.current_lifecycle(), Some(BuildLifecycle::Cancelling)) {
            assert!(
                std::time::Instant::now() < deadline,
                "the cancel never landed"
            );
            std::thread::yield_now();
        }
    });
    let outcome = orchestrator
        .build(BuildID::new("stage-cancel").unwrap(), handler)
        .unwrap();

    assert!(matches!(
        outcome.lifecycle,
        BuildLifecycle::Cancelled { .. }
    ));
    assert_eq!(fake.request_count(), 0);
    assert!(!fixture.output_url.exists());
}

#[test]
fn a_pdf_over_the_cap_stays_on_disk_and_the_build_succeeds() {
    let fixture = Fixture::new(&[]);
    let file = std::fs::File::create(&fixture.output_url).unwrap();
    file.set_len(MAX_BUILD_PDF_BYTES + 1).unwrap();
    let fake = Arc::new(FakeExecutor::new(vec![Behavior::Success {
        chunks: vec![],
        pdf: None,
    }]));
    let orchestrator = BuildOrchestrator::new(FakeExecutorRef(fake));
    orchestrator
        .select(
            fixture.target.clone(),
            BuildPipeline::Stages(vec![BuildStagePlan {
                tool: BuildToolStage::Pdflatex,
                options: EngineOptions::default(),
            }]),
        )
        .unwrap();
    let outcome = orchestrator
        .build(BuildID::new("huge").unwrap(), EventRecorder::new().handler())
        .unwrap();
    assert!(matches!(outcome.lifecycle, BuildLifecycle::Succeeded { .. }));
    assert_eq!(
        std::fs::metadata(&fixture.output_url).unwrap().len(),
        MAX_BUILD_PDF_BYTES + 1
    );
    assert!(orchestrator.successful_pdf().is_none());
    assert!(restore_files(&fixture.output_url).is_empty());
}

#[test]
fn a_failed_build_restores_a_pdf_over_the_cap() {
    let fixture = Fixture::new(&[]);
    let mut file = std::fs::File::create(&fixture.output_url).unwrap();
    std::io::Write::write_all(&mut file, b"ORIGINAL").unwrap();
    file.set_len(MAX_BUILD_PDF_BYTES + 1).unwrap();
    drop(file);
    let fake = Arc::new(FakeExecutor::new(vec![Behavior::Failure {
        exit_code: 1,
        chunks: vec![],
        partial_pdf: Some(b"replaced".to_vec()),
    }]));
    let orchestrator = BuildOrchestrator::new(FakeExecutorRef(fake));
    orchestrator
        .select(
            fixture.target.clone(),
            BuildPipeline::Stages(vec![BuildStagePlan {
                tool: BuildToolStage::Pdflatex,
                options: EngineOptions::default(),
            }]),
        )
        .unwrap();
    assert!(orchestrator
        .build(
            BuildID::new("huge-restore").unwrap(),
            EventRecorder::new().handler()
        )
        .is_err());
    let mut restored = std::fs::File::open(&fixture.output_url).unwrap();
    let mut head = [0u8; 8];
    std::io::Read::read_exact(&mut restored, &mut head).unwrap();
    assert_eq!(&head, b"ORIGINAL");
    assert_eq!(restored.metadata().unwrap().len(), MAX_BUILD_PDF_BYTES + 1);
    assert!(restore_files(&fixture.output_url).is_empty());
}

fn head(path: &std::path::Path) -> [u8; 8] {
    let mut head = [0u8; 8];
    std::io::Read::read_exact(&mut std::fs::File::open(path).unwrap(), &mut head).unwrap();
    head
}

/// A restore that fails keeps its backup, and the next build moves it back
/// before it backs anything up.
#[cfg(unix)]
#[test]
fn a_build_finishes_a_restore_that_never_finished() {
    let fixture = Fixture::new(&[]);
    let output = fixture.output_url.clone();
    let mut file = std::fs::File::create(&output).unwrap();
    std::io::Write::write_all(&mut file, b"ORIGINAL").unwrap();
    file.set_len(MAX_BUILD_PDF_BYTES + 1).unwrap();
    drop(file);
    let fake = Arc::new(FakeExecutor::new(vec![
        Behavior::Failure { exit_code: 1, chunks: vec![], partial_pdf: None },
        Behavior::Failure { exit_code: 1, chunks: vec![], partial_pdf: Some(b"replaced".to_vec()) },
    ]));
    let orchestrator = BuildOrchestrator::new(FakeExecutorRef(fake));
    orchestrator
        .select(
            fixture.target.clone(),
            BuildPipeline::Stages(vec![BuildStagePlan {
                tool: BuildToolStage::Pdflatex,
                options: EngineOptions::default(),
            }]),
        )
        .unwrap();

    // The engine rewrites the PDF in place, then its folder turns
    // read-only, so the backup cannot be renamed back.
    use std::os::unix::fs::PermissionsExt;
    let folder = output.parent().unwrap().to_path_buf();
    let probe = folder.join(".probe");
    std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o555)).unwrap();
    let ignores_modes = std::fs::write(&probe, "").is_ok();
    std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o755)).unwrap();
    if ignores_modes {
        // Root renames in any folder: nothing can block the restore.
        return;
    }
    let (blocked, locked) = (output.clone(), folder.clone());
    let handler: EventHandler = Arc::new(move |event| {
        if matches!(event, BuildEvent::StageStarted { .. }) {
            std::fs::write(&blocked, "replaced").unwrap();
            std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o555)).unwrap();
        }
    });
    assert_eq!(
        orchestrator.build(BuildID::new("blocked").unwrap(), handler).unwrap_err(),
        BuildOrchestratorError::ArtifactRestorationFailed
    );
    let backups = restore_files(&output);
    assert_eq!(backups.len(), 1);
    assert_eq!(&head(&backups[0]), b"ORIGINAL");

    // Still blocked: the build fails before it touches the backup.
    assert!(orchestrator
        .build(BuildID::new("still-blocked").unwrap(), EventRecorder::new().handler())
        .is_err());
    assert_eq!(&head(&backups[0]), b"ORIGINAL");

    std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(orchestrator
        .build(BuildID::new("unblocked").unwrap(), EventRecorder::new().handler())
        .is_err());
    assert_eq!(&head(&output), b"ORIGINAL");
    assert_eq!(std::fs::metadata(&output).unwrap().len(), MAX_BUILD_PDF_BYTES + 1);
    assert!(restore_files(&output).is_empty());
}

/// A file at the backup's name that this orchestrator did not keep (a crashed
/// process with the same pid left it) never replaces the output.
#[test]
fn a_backup_the_orchestrator_did_not_keep_is_left_alone() {
    let fixture = Fixture::new(&[]);
    std::fs::write(&fixture.output_url, b"GOOD").unwrap();
    std::fs::write(kept_pdf_backup(&fixture.output_url), b"STALE").unwrap();
    let fake = Arc::new(FakeExecutor::new(vec![Behavior::Failure {
        exit_code: 1,
        chunks: vec![],
        partial_pdf: None,
    }]));
    let orchestrator = BuildOrchestrator::new(FakeExecutorRef(fake));
    orchestrator
        .select(
            fixture.target.clone(),
            BuildPipeline::Stages(vec![BuildStagePlan {
                tool: BuildToolStage::Pdflatex,
                options: EngineOptions::default(),
            }]),
        )
        .unwrap();
    assert!(orchestrator
        .build(BuildID::new("stale").unwrap(), EventRecorder::new().handler())
        .is_err());
    assert_eq!(std::fs::read(&fixture.output_url).unwrap(), b"GOOD");
}

/// A link someone left at the backup's name (a shared or synced folder) is
/// replaced, never written through: the file it points at keeps its bytes
/// and the PDF over the cap still comes back after a failed build.
#[cfg(unix)]
#[test]
fn a_link_at_the_backup_name_is_never_written_through() {
    let fixture = Fixture::new(&[]);
    let output = fixture.output_url.clone();
    let mut file = std::fs::File::create(&output).unwrap();
    std::io::Write::write_all(&mut file, b"ORIGINAL").unwrap();
    file.set_len(MAX_BUILD_PDF_BYTES + 1).unwrap();
    drop(file);
    let outside = fixture.root.with_extension("user-file");
    std::fs::write(&outside, b"USER").unwrap();
    std::os::unix::fs::symlink(&outside, kept_pdf_backup(&output)).unwrap();
    let fake = Arc::new(FakeExecutor::new(vec![Behavior::Failure {
        exit_code: 1,
        chunks: vec![],
        partial_pdf: Some(b"replaced".to_vec()),
    }]));
    let orchestrator = BuildOrchestrator::new(FakeExecutorRef(fake));
    orchestrator
        .select(
            fixture.target.clone(),
            BuildPipeline::Stages(vec![BuildStagePlan {
                tool: BuildToolStage::Pdflatex,
                options: EngineOptions::default(),
            }]),
        )
        .unwrap();
    assert!(orchestrator
        .build(BuildID::new("linked-backup").unwrap(), EventRecorder::new().handler())
        .is_err());
    let user_len = std::fs::metadata(&outside).unwrap().len();
    let user_head = std::fs::read(&outside).unwrap().into_iter().take(8).collect::<Vec<u8>>();
    let _ = std::fs::remove_file(&outside);
    assert_eq!((user_len, user_head.as_slice()), (4, &b"USER"[..]), "the linked file is untouched");
    assert_eq!(&head(&output), b"ORIGINAL");
    assert_eq!(std::fs::metadata(&output).unwrap().len(), MAX_BUILD_PDF_BYTES + 1);
    assert!(restore_files(&output).is_empty());
}

/// The name of a backup as the process `pid` on this machine writes it.
fn backup_of(output: &std::path::Path, pid: u32) -> PathBuf {
    let own = kept_pdf_backup(output);
    let name = own.file_name().unwrap().to_str().unwrap();
    let stem = name.strip_suffix(&std::process::id().to_string()).unwrap();
    own.with_file_name(format!("{stem}{pid}"))
}

/// A build that died with its process left its hidden backup behind. The
/// next build removes it. It leaves alone the backup of a process that is
/// still running (a build in progress) and any backup that does not carry
/// this machine's name: on a shared or synced folder another machine's
/// build may be using it, and its pid means nothing here.
#[test]
fn a_build_removes_the_backup_a_dead_process_left() {
    use std::process::{Command, Stdio};
    let fixture = Fixture::new(&[]);
    let mut dead = if cfg!(windows) {
        Command::new("cmd").args(["/C", "exit"]).spawn().unwrap()
    } else {
        Command::new("true").spawn().unwrap()
    };
    dead.wait().unwrap();
    let mut alive = if cfg!(windows) {
        Command::new("cmd").args(["/C", "pause"]).stdin(Stdio::piped()).stdout(Stdio::null()).spawn().unwrap()
    } else {
        Command::new("sleep").arg("60").spawn().unwrap()
    };
    let name = fixture.output_url.file_name().unwrap().to_str().unwrap();
    let elsewhere = fixture
        .output_url
        .with_file_name(format!(".{name}.pitex-restore-another-machine-{}", dead.id()));
    let unnamed = fixture
        .output_url
        .with_file_name(format!(".{name}.pitex-restore-{}", dead.id()));
    std::fs::write(backup_of(&fixture.output_url, dead.id()), b"abandoned").unwrap();
    std::fs::write(backup_of(&fixture.output_url, alive.id()), b"in progress").unwrap();
    std::fs::write(&elsewhere, b"another machine").unwrap();
    // The same file as the abandoned one until backups carry the machine's name.
    let _ = std::fs::write(&unnamed, b"another machine, older version");

    let fake = Arc::new(FakeExecutor::new(vec![Behavior::Success {
        chunks: vec![],
        pdf: Some(b"%PDF".to_vec()),
    }]));
    let orchestrator = BuildOrchestrator::new(FakeExecutorRef(fake));
    orchestrator
        .select(
            fixture.target.clone(),
            BuildPipeline::Stages(vec![BuildStagePlan {
                tool: BuildToolStage::Pdflatex,
                options: EngineOptions::default(),
            }]),
        )
        .unwrap();
    let built = orchestrator.build(BuildID::new("sweep").unwrap(), EventRecorder::new().handler());
    let mut left = restore_files(&fixture.output_url);
    left.sort();
    alive.kill().unwrap();
    alive.wait().unwrap();
    built.unwrap();
    let mut expected = vec![backup_of(&fixture.output_url, alive.id()), elsewhere, unnamed];
    expected.sort();
    assert_eq!(left, expected);
}

fn restore_files(output: &std::path::Path) -> Vec<std::path::PathBuf> {
    let parent = output.parent().unwrap();
    std::fs::read_dir(parent)
        .unwrap()
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.contains("pitex-restore"))
        })
        .collect()
}

#[test]
fn a_failed_build_leaves_a_pdf_over_the_cap_on_disk() {
    let fixture = Fixture::new(&[]);
    let file = std::fs::File::create(&fixture.output_url).unwrap();
    file.set_len(MAX_BUILD_PDF_BYTES + 1).unwrap();
    let fake = Arc::new(FakeExecutor::new(vec![Behavior::Failure {
        exit_code: 1,
        chunks: vec![],
        partial_pdf: None,
    }]));
    let orchestrator = BuildOrchestrator::new(FakeExecutorRef(fake));
    orchestrator
        .select(
            fixture.target.clone(),
            BuildPipeline::Stages(vec![BuildStagePlan {
                tool: BuildToolStage::Pdflatex,
                options: EngineOptions::default(),
            }]),
        )
        .unwrap();
    assert!(orchestrator
        .build(BuildID::new("huge-fail").unwrap(), EventRecorder::new().handler())
        .is_err());
    assert_eq!(
        std::fs::metadata(&fixture.output_url).unwrap().len(),
        MAX_BUILD_PDF_BYTES + 1
    );
}

/// GAP-15: an issue underlines its word from the column (a `\ref` key up to
/// the brace), or its line's text without the indentation when no column is
/// known; a blank line gets none. macOS runs the same table in UTF-16 units.
#[test]
fn issues_underline_their_word_or_their_line() {
    let issue = |column: Option<i64>| BuildIssueRecord {
        sequence: 0,
        severity: BuildIssueSeverity::Warning,
        message: "m".into(),
        file: Some("main.tex".into()),
        line: Some(1),
        column,
    };
    let line = "  See \\ref{sec:intro, sec:b} here.  ";
    let key = line.find("sec:intro").unwrap();
    assert_eq!(issue(Some(key as i64)).underline_range(line), Some(key..key + "sec:intro".len()));
    assert_eq!(issue(None).underline_range(line), Some(2..line.trim_end().len()));
    assert_eq!(issue(Some(0)).underline_range(line), Some(2..line.trim_end().len()), "a column on a space falls back");
    assert_eq!(issue(Some(999)).underline_range(line), Some(2..line.trim_end().len()));
    assert_eq!(issue(None).underline_range(" \t "), None);
    assert_eq!(issue(Some(1)).underline_range("éx}"), Some(1..2), "columns count chars");
    assert_eq!(issue(Some(4)).underline_range("See \\ref{alpha}."), Some(4..15), "a command keeps its brace");
}

/// GAP-15: Overfull and Underfull boxes get their own Issues filter chip.
#[test]
fn bad_boxes_are_told_apart_from_other_warnings() {
    let issue = |message: &str| BuildIssueRecord {
        sequence: 0,
        severity: BuildIssueSeverity::Warning,
        message: message.into(),
        file: None,
        line: None,
        column: None,
    };
    assert!(issue("Overfull \\hbox (12.3pt too wide) in paragraph at lines 3--4").is_bad_box());
    assert!(issue("Underfull \\vbox (badness 10000) has occurred while \\output is active").is_bad_box());
    assert!(!issue("Package natbib Warning: Citation `foo' undefined").is_bad_box());
    assert!(!issue("LaTeX Warning: Reference `sec:x' on page 1 undefined").is_bad_box());

    // The log parser files a \vbox the same way it files a \hbox.
    let mut parser = BuildLogParser::new(Path::new("/work/project"));
    let mut parsed = parser.consume(
        "(./main.tex\nUnderfull \\vbox (badness 10000) has occurred while \\output is active\n)\n",
        BuildLogChannel::StandardOutput,
    );
    parsed.extend(parser.finish());
    assert_eq!(parsed.len(), 1);
    assert_eq!(parsed[0].severity, BuildIssueSeverity::Warning);
    assert!(parsed[0].is_bad_box());
}

/// GAP-10: magic comments pick the engine, the BibTeX, the spelling
/// dictionary and shell escape; unknown values never reach a plan.
#[test]
fn magic_comments_parse_only_known_values() {
    let header = "% !TeX TS-program = XeLaTeX\n%!BIB program = upbibtex\n% !TEX spellcheck = en_GB\n\
                  % !TEX options = -synctex=1 --shell-escape\n% !TEX program = lualatex\n\\documentclass{article}\n";
    assert_eq!(
        TeXMagicComments::parse(header),
        TeXMagicComments {
            engine: Some(BuildToolStage::LatexmkXeLaTeX),
            bib_program: Some("upbibtex".into()),
            spellcheck: Some("en_GB".into()),
            shell_escape: true,
        }
    );
    assert_eq!(TeXMagicComments::parse("% !TEX program = pdflatex\n").engine, Some(BuildToolStage::Latexmk));
    assert_eq!(
        TeXMagicComments::parse("% !TEX program = rm -rf /\n% !BIB program = sh -c x\n% !TEX spellcheck = ../../x\n"),
        TeXMagicComments::default()
    );
    assert_eq!(TeXMagicComments::parse("Text % !TEX program = xelatex\n"), TeXMagicComments::default(), "only a comment line counts");
    assert!(!TeXMagicComments::parse("% !TEX options = -shell-restricted\n").shell_escape);
    // Only a space or a tab separates the key's words, and only a newline ends a line, on every platform.
    assert_eq!(TeXMagicComments::parse("% !TEX\u{a0}program = xelatex\n"), TeXMagicComments::default());
    assert_eq!(TeXMagicComments::parse("x\u{2028}% !TEX options = --shell-escape\n"), TeXMagicComments::default());
    // The editor reads `% !TEX spellcheck` from the first 20 lines only.
    let after = |n: usize| format!("{}% !TEX spellcheck = de\n", "x\n".repeat(n));
    assert_eq!(TeXMagicComments::parse_header(&after(19)).spellcheck.as_deref(), Some("de"));
    assert_eq!(TeXMagicComments::parse_header(&after(20)).spellcheck, None);
    let crlf = |n: usize| format!("{}% !TEX spellcheck = de\r\n", "x\r\n".repeat(n));
    assert_eq!(TeXMagicComments::parse_header(&crlf(19)).spellcheck.as_deref(), Some("de"));
    assert_eq!(TeXMagicComments::parse_header(&crlf(20)).spellcheck, None);
}

/// GAP-10: shell escape and the BibTeX program reach latexmk as argv words;
/// biber and unknown names add nothing.
#[test]
fn shell_escape_and_bib_program_reach_latexmk_as_argv_words() {
    let fixture = Fixture::new(&[]);
    let fake = Arc::new(FakeExecutor::new(vec![
        Behavior::Success { chunks: vec![], pdf: None },
        Behavior::Success { chunks: vec![], pdf: None },
        Behavior::Success { chunks: vec![], pdf: None },
        Behavior::Success { chunks: vec![], pdf: Some(b"%PDF".to_vec()) },
    ]));
    let orchestrator = BuildOrchestrator::new(FakeExecutorRef(Arc::clone(&fake)));
    let options = EngineOptions { halt_on_error: false, shell_escape: true, bib_program: Some("upbibtex".into()) };
    let unknown = EngineOptions { bib_program: Some("make".into()), ..EngineOptions::default() };
    let biber = EngineOptions { bib_program: Some("biber".into()), ..EngineOptions::default() };
    orchestrator
        .select(
            fixture.target.clone(),
            BuildPipeline::Stages(vec![
                BuildStagePlan { tool: BuildToolStage::Pdflatex, options: options.clone() },
                BuildStagePlan { tool: BuildToolStage::LatexmkXeLaTeX, options },
                BuildStagePlan { tool: BuildToolStage::Latexmk, options: unknown },
                BuildStagePlan { tool: BuildToolStage::Latexmk, options: biber },
            ]),
        )
        .unwrap();
    orchestrator.build(BuildID::new("magic").unwrap(), EventRecorder::new().handler()).unwrap();
    let arguments = fake.direct_arguments();
    assert_eq!(arguments[0], ["-synctex=1", "-interaction=nonstopmode", "-file-line-error", "-shell-escape", "main.tex"]);
    assert_eq!(
        arguments[1],
        [
            "-pdfxe", "-cd", "-synctex=1", "-interaction=nonstopmode", "-file-line-error",
            "-latexoption=-shell-escape", "-e", "$bibtex=q/upbibtex %O %S/", "main.tex",
        ]
    );
    assert_eq!(arguments[2], ["-pdf", "-cd", "-synctex=1", "-interaction=nonstopmode", "-file-line-error", "main.tex"]);
    assert_eq!(arguments[3], arguments[2]);
}

fn select_and_build<E: BuildProcessExecuting>(orchestrator: &BuildOrchestrator<E>, fixture: &Fixture, id: &str) -> Result<BuildOutcome, BuildOrchestratorError> {
    // The shell selects the target again before every build.
    orchestrator
        .select(
            fixture.target.clone(),
            BuildPipeline::single_pass(BuildToolStage::Pdflatex, EngineOptions::default()),
        )
        .unwrap();
    orchestrator.build(BuildID::new(id).unwrap(), EventRecorder::new().handler())
}

/// LX-07: a failure puts back the disk as this run found it, not the last
/// successful bytes: an external edit or deletion since then survives.
#[test]
fn failure_restores_the_fresh_disk_state_not_the_last_successful_pdf() {
    let fixture = Fixture::new(&[]);
    let fake = Arc::new(FakeExecutor::new(vec![
        Behavior::Success { chunks: vec![], pdf: Some(b"%PDF-original".to_vec()) },
        Behavior::ToolMissing("pdflatex".into()),
        Behavior::ToolMissing("pdflatex".into()),
        Behavior::Failure { exit_code: 1, chunks: vec![], partial_pdf: Some(b"%PDF-partial".to_vec()) },
        Behavior::WaitForCancellation { partial_pdf: Some(b"%PDF-partial".to_vec()) },
    ]));
    let orchestrator = Arc::new(BuildOrchestrator::new(FakeExecutorRef(Arc::clone(&fake))));
    select_and_build(&orchestrator, &fixture, "one").unwrap();

    std::fs::write(&fixture.output_url, b"%PDF-annotated").unwrap();
    select_and_build(&orchestrator, &fixture, "missing-tool").unwrap_err();
    assert_eq!(std::fs::read(&fixture.output_url).unwrap(), b"%PDF-annotated");

    std::fs::remove_file(&fixture.output_url).unwrap();
    select_and_build(&orchestrator, &fixture, "missing-again").unwrap_err();
    assert!(!fixture.output_url.exists(), "a deleted PDF must stay deleted");

    // A failing compiler that writes output: removed again, as found.
    select_and_build(&orchestrator, &fixture, "partial").unwrap_err();
    assert!(!fixture.output_url.exists());

    // Cancellation with partial output restores the annotated file.
    std::fs::write(&fixture.output_url, b"%PDF-annotated").unwrap();
    let background = {
        let orchestrator = Arc::clone(&orchestrator);
        let target = fixture.target.clone();
        std::thread::spawn(move || {
            orchestrator
                .select(target, BuildPipeline::single_pass(BuildToolStage::Pdflatex, EngineOptions::default()))
                .unwrap();
            orchestrator.build(BuildID::new("cancel").unwrap(), EventRecorder::new().handler())
        })
    };
    fake.wait_until_started();
    orchestrator.cancel(0).unwrap();
    let outcome = background.join().unwrap().unwrap();
    assert!(matches!(outcome.lifecycle, BuildLifecycle::Cancelled { .. }));
    assert_eq!(std::fs::read(&fixture.output_url).unwrap(), b"%PDF-annotated");
    // The last success is still what the viewer may show as previous.
    assert_eq!(orchestrator.successful_pdf(), Some(b"%PDF-original".to_vec()));
}

/// LX-07 with a previous PDF over the size cap: the fresh disk state wins.
#[test]
fn failure_after_an_oversized_previous_pdf_keeps_the_external_replacement() {
    let fixture = Fixture::new(&[]);
    let big = vec![b'x'; MAX_BUILD_PDF_BYTES as usize + 1];
    let fake = Arc::new(FakeExecutor::new(vec![
        Behavior::Success { chunks: vec![], pdf: Some(big) },
        Behavior::ToolMissing("pdflatex".into()),
    ]));
    let orchestrator = BuildOrchestrator::new(FakeExecutorRef(Arc::clone(&fake)));
    select_and_build(&orchestrator, &fixture, "big").unwrap();
    std::fs::write(&fixture.output_url, b"%PDF-small").unwrap();
    select_and_build(&orchestrator, &fixture, "missing").unwrap_err();
    assert_eq!(std::fs::read(&fixture.output_url).unwrap(), b"%PDF-small");
}

/// LX-08: a TeX run that wrote no pages, or an empty output file, is not
/// a successful build of the old PDF; a no-op rerun still is.
#[test]
fn no_pages_or_empty_output_fails_but_an_up_to_date_rerun_succeeds() {
    let fixture = Fixture::new(&[]);
    let stdout = BuildLogChannel::StandardOutput;
    let fake = Arc::new(FakeExecutor::new(vec![
        Behavior::Success { chunks: vec![], pdf: Some(b"%PDF-old title".to_vec()) },
        // The marker arrives split across two chunks.
        Behavior::Success {
            chunks: vec![chunk("Transcript written.\nNo pages of ", stdout), chunk("output.\n", stdout)],
            pdf: None,
        },
        // latexmk with nothing to do: no TeX pass, same file.
        Behavior::Success {
            chunks: vec![chunk("Latexmk: Nothing to do for 'main.tex'.\nLatexmk: All targets (main.pdf) are up-to-date\n", stdout)],
            pdf: None,
        },
        Behavior::Success { chunks: vec![], pdf: Some(Vec::new()) },
        Behavior::Success { chunks: vec![], pdf: Some(b"\n".to_vec()) },
        Behavior::Success { chunks: vec![], pdf: Some(b"tool: no document\n".to_vec()) },
    ]));
    let orchestrator = BuildOrchestrator::new(FakeExecutorRef(Arc::clone(&fake)));
    select_and_build(&orchestrator, &fixture, "titled").unwrap();

    assert_eq!(select_and_build(&orchestrator, &fixture, "empty-body").unwrap_err(), BuildOrchestratorError::MissingPDF);
    let outcome = orchestrator.last_outcome().unwrap();
    assert!(matches!(outcome.lifecycle, BuildLifecycle::Failed { .. }));
    assert_eq!(
        outcome.artifact_disposition,
        BuildArtifactDisposition::PreservedLastSuccessfulPDF { partial_output_was_discarded: false }
    );
    assert_eq!(std::fs::read(&fixture.output_url).unwrap(), b"%PDF-old title");

    let outcome = select_and_build(&orchestrator, &fixture, "up-to-date").unwrap();
    assert!(matches!(outcome.lifecycle, BuildLifecycle::Succeeded { .. }));
    assert_eq!(orchestrator.successful_pdf(), Some(b"%PDF-old title".to_vec()));

    for id in ["zero-bytes", "blank-line", "error-text"] {
        assert_eq!(select_and_build(&orchestrator, &fixture, id).unwrap_err(), BuildOrchestratorError::MissingPDF, "{id}");
        assert_eq!(std::fs::read(&fixture.output_url).unwrap(), b"%PDF-old title", "{id}");
    }
}

/// XeLaTeX through latexmk writes an XDV first. A PDF that comes out the same
/// byte for byte is still this build's, not one "written to main.xdv".
#[test]
fn an_identical_pdf_made_from_an_xdv_is_a_successful_build() {
    let fixture = Fixture::new(&["main.xdv"]);
    std::fs::write(&fixture.output_url, b"%PDF-same").unwrap();
    std::fs::write(fixture.root.join("main.xdv"), b"xdv").unwrap();
    let log = "Output written on main.xdv (1 page, 5068 bytes).\nmain.xdv -> main.pdf\n";
    let fake = Arc::new(FakeExecutor::new(vec![Behavior::Success {
        chunks: vec![BuildProcessOutput { channel: BuildLogChannel::StandardOutput, bytes: log.as_bytes().to_vec() }],
        pdf: Some(b"%PDF-same".to_vec()),
    }]));
    let orchestrator = BuildOrchestrator::new(FakeExecutorRef(fake));
    orchestrator
        .select(fixture.target.clone(), BuildPipeline::single_pass(BuildToolStage::LatexmkXeLaTeX, EngineOptions::default()))
        .unwrap();
    let outcome = orchestrator.build(BuildID::new("same").unwrap(), EventRecorder::new().handler()).unwrap();
    assert!(matches!(outcome.lifecycle, BuildLifecycle::Succeeded { .. }));
}

/// A TeX that asks at its `?` prompt reads end of file, whatever Pitex itself
/// has as standard input.
#[cfg(unix)]
#[test]
fn a_build_never_reads_the_input_pitex_was_started_with() {
    let fixture = Fixture::new(&[]);
    let mut ends = [0i32; 2];
    // An input that never ends, like a terminal nobody types into.
    unsafe {
        assert_eq!(libc::pipe(ends.as_mut_ptr()), 0);
        assert_eq!(libc::dup2(ends[0], 0), 0);
    }
    let authority = ShellAuthority::new(ShellAuthoritySource::UserConfiguration, true, "test").unwrap();
    let plan = build_core::LoginShellCommandPlan::new(
        "/bin/sh",
        "cat; echo ended",
        WorkingDirectoryPolicy::ProjectRoot,
        EnvironmentPolicy::Inherit { overrides: Default::default() },
        authority,
    )
    .unwrap();
    let result = build_core::ProcessRunner::default()
        .run_login_shell(&plan, &fixture.root, None, Some(std::time::Duration::from_secs(10)), None, None)
        .unwrap();
    unsafe { libc::close(ends[1]) };
    assert!(String::from_utf8_lossy(&result.standard_output).contains("ended"), "{:?}", result.stop_reason);
}

/// R9L-01: latexmk's "up-to-date" run leaves the recorder in place; it must
/// then be dated after the sources, or Export keeps calling it stale.
#[test]
fn latexmk_up_to_date_run_redates_the_recorder() {
    let fixture = Fixture::new(&["main.fls"]);
    let stdout = BuildLogChannel::StandardOutput;
    let recorder = fixture.root.join("main.fls");
    let hour_ago = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
    let age = |path: &PathBuf| std::fs::metadata(path).unwrap().modified().unwrap();
    let nothing_to_do = "Latexmk: Nothing to do for 'main.tex'.\nLatexmk: All targets (main.pdf) are up-to-date\n";
    // R10L-02: latexmk ends a run that compiled with the same "All targets"
    // line; only "Nothing to do" means no pass ran.
    let compiled = "Latexmk: applying rule 'pdflatex'...\nLatexmk: All targets (main.pdf) are up-to-date\n";
    let fake = Arc::new(FakeExecutor::new(vec![
        Behavior::Success { chunks: vec![], pdf: Some(b"%PDF-1".to_vec()) },
        Behavior::Success { chunks: vec![chunk(compiled, stdout)], pdf: Some(b"%PDF-2".to_vec()) },
        Behavior::Success { chunks: vec![chunk(nothing_to_do, stdout)], pdf: None },
        Behavior::Success { chunks: vec![chunk(nothing_to_do, stdout)], pdf: None },
    ]));
    let orchestrator = BuildOrchestrator::new(FakeExecutorRef(Arc::clone(&fake)));
    let set_old = || {
        std::fs::write(&recorder, "INPUT main.tex\n").unwrap();
        std::fs::File::options().write(true).open(&recorder).unwrap().set_modified(hour_ago).unwrap();
    };
    set_old();
    select_and_build(&orchestrator, &fixture, "full").unwrap();
    assert_eq!(age(&recorder), hour_ago, "a real pass owns its recorder");

    set_old();
    select_and_build(&orchestrator, &fixture, "compiled").unwrap();
    assert_eq!(age(&recorder), hour_ago, "a pass that compiled owns its recorder");

    set_old();
    std::fs::write(&fixture.source_url, "source").unwrap();
    select_and_build(&orchestrator, &fixture, "up-to-date").unwrap();
    assert!(age(&recorder) >= age(&fixture.source_url));

    // With `$aux_dir` the file beside the PDF is not latexmk's recorder.
    set_old();
    std::fs::write(fixture.root.join(".latexmkrc"), "$aux_dir = 'aux';\n").unwrap();
    select_and_build(&orchestrator, &fixture, "aux-dir").unwrap();
    assert_eq!(age(&recorder), hour_ago, "a leftover recorder stays stale");
}

/// LX-08 with the real compiler: an empty body after a titled build fails
/// and leaves the old PDF as the previous result; latexmk's no-op rerun of
/// an unchanged paper still succeeds.
#[test]
fn real_pdflatex_without_pages_fails_and_latexmk_noop_succeeds() {
    let on_path = |tool: &str| std::env::var_os("PATH")
        .is_some_and(|paths| std::env::split_paths(&paths).any(|dir| dir.join(tool).is_file()));
    if !on_path("pdflatex") || !on_path("latexmk") {
        return eprintln!("skipped: pdflatex or latexmk is not installed");
    }
    let fixture = Fixture::new(&["main.aux", "main.log", "main.fls", "main.fdb_latexmk", "main.synctex.gz"]);
    let orchestrator = BuildOrchestrator::new(StreamingBuildExecutor::default());
    let build = |stage: BuildToolStage, id: &str| {
        orchestrator
            .select(fixture.target.clone(), BuildPipeline::single_pass(stage, EngineOptions::default()))
            .unwrap();
        orchestrator.build(BuildID::new(id).unwrap(), EventRecorder::new().handler())
    };
    std::fs::write(&fixture.source_url, "\\documentclass{article}\\begin{document}Old title\\end{document}\n").unwrap();
    build(BuildToolStage::Pdflatex, "titled").unwrap();
    let titled = std::fs::read(&fixture.output_url).unwrap();

    std::fs::write(&fixture.source_url, "\\documentclass{article}\\begin{document}\\end{document}\n").unwrap();
    assert_eq!(build(BuildToolStage::Pdflatex, "empty").unwrap_err(), BuildOrchestratorError::MissingPDF);
    assert_eq!(std::fs::read(&fixture.output_url).unwrap(), titled);

    std::fs::write(&fixture.source_url, "\\documentclass{article}\\begin{document}New title\\end{document}\n").unwrap();
    build(BuildToolStage::Latexmk, "latexmk").unwrap();
    let outcome = build(BuildToolStage::Latexmk, "latexmk-noop").unwrap();
    assert!(matches!(outcome.lifecycle, BuildLifecycle::Succeeded { .. }));
}

fn write_oversized(path: &Path, head: &[u8]) {
    let mut file = std::fs::File::create(path).unwrap();
    std::io::Write::write_all(&mut file, head).unwrap();
    file.set_len(MAX_BUILD_PDF_BYTES + 1).unwrap();
}

fn pdflatex() -> BuildPipeline {
    BuildPipeline::Stages(vec![BuildStagePlan { tool: BuildToolStage::Pdflatex, options: EngineOptions::default() }])
}

/// Runs one build of `fake` on `fixture`; `during` runs once the stage
/// starts, or, when the behavior waits for a cancel, before the cancel.
fn run_build(
    fixture: &Fixture,
    fake: &Arc<FakeExecutor>,
    pipeline: BuildPipeline,
    cancel: bool,
    during: impl Fn() + Send + Sync + 'static,
) -> Result<BuildOutcome, BuildOrchestratorError> {
    let orchestrator = Arc::new(BuildOrchestrator::new(FakeExecutorRef(Arc::clone(fake))));
    orchestrator.select(fixture.target.clone(), pipeline).unwrap();
    let during = Arc::new(during);
    let on_start = Arc::clone(&during);
    let handler: EventHandler = Arc::new(move |event| {
        if !cancel && matches!(event, BuildEvent::StageStarted { .. }) {
            on_start();
        }
    });
    let running = Arc::clone(&orchestrator);
    let build = std::thread::spawn(move || running.build(BuildID::new("run").unwrap(), handler));
    if cancel {
        fake.wait_until_started();
        during();
        orchestrator.cancel(0).unwrap();
    }
    build.join().unwrap()
}

/// MAC-01, MAC-04: while a build runs, something other than the build
/// replaces its output: a folder holding notes, a link to a file elsewhere,
/// or a PDF another program saved atomically. When the build fails or is
/// cancelled the replacement stays exactly as it is, the PDF from before
/// the build is kept beside it, and the error says so. The same holds for
/// an executor that renames its own outputs into place (a remote build,
/// R5M-02): only what it placed is its own.
#[test]
fn a_replacement_the_build_did_not_write_survives_a_failed_build() {
    let original = b"%PDF-original".to_vec();
    let edited = b"%PDF-edited-by-other".to_vec();
    let replacements: &[&str] = if cfg!(unix) {
        &["folder", "link", "saved"]
    } else {
        &["folder", "saved"]
    };
    for &replacement in replacements {
        for oversized in [false, true] {
            for cancel in [false, true] {
                for writes in [Writes::InPlace, Writes::Placed] {
                    let label = format!("{replacement}, oversized: {oversized}, cancel: {cancel}, {writes:?}");
                    let fixture = Fixture::new(&[]);
                    let output = fixture.output_url.clone();
                    if oversized {
                        write_oversized(&output, &original);
                    } else {
                        std::fs::write(&output, &original).unwrap();
                    }
                    let elsewhere = fixture.root.join("elsewhere.pdf");
                    std::fs::write(&elsewhere, "elsewhere").unwrap();
                    let (at, other, saved) = (output.clone(), elsewhere.clone(), edited.clone());
                    let replace = move || {
                        let moved = at.with_file_name("moved-away.pdf");
                        match replacement {
                            "folder" => {
                                std::fs::rename(&at, &moved).unwrap();
                                std::fs::create_dir(&at).unwrap();
                                std::fs::write(at.join("notes.txt"), "notes").unwrap();
                            }
                            #[cfg(unix)]
                            "link" => {
                                std::fs::rename(&at, &moved).unwrap();
                                std::os::unix::fs::symlink(&other, &at).unwrap();
                            }
                            _ => {
                                // A safe save: a new file renamed over the old one.
                                let staged = at.with_file_name(".saved.pdf");
                                std::fs::write(&staged, &saved).unwrap();
                                std::fs::rename(&staged, &at).unwrap();
                            }
                        }
                    };
                    let behavior = if cancel {
                        Behavior::WaitForCancellation { partial_pdf: None }
                    } else {
                        Behavior::Failure { exit_code: 1, chunks: vec![], partial_pdf: None }
                    };
                    let fake = Arc::new(FakeExecutor::writing(vec![behavior], writes));
                    let error = run_build(&fixture, &fake, pdflatex(), cancel, replace).unwrap_err();
                    assert_eq!(
                        error,
                        BuildOrchestratorError::OutputReplacedDuringBuild {
                            path: "main.pdf".into(),
                            kept_as: Some("main (before failed build).pdf".into()),
                        },
                        "{label}"
                    );
                    assert!(error.to_string().contains("main (before failed build).pdf"), "{label}");
                    match replacement {
                        "folder" => assert_eq!(std::fs::read(output.join("notes.txt")).unwrap(), b"notes", "{label}"),
                        "link" => assert_eq!(std::fs::read_link(&output).unwrap(), elsewhere, "{label}"),
                        _ => assert_eq!(std::fs::read(&output).unwrap(), edited, "{label}"),
                    }
                    assert_eq!(std::fs::read(&elsewhere).unwrap(), b"elsewhere", "{label}");
                    let kept = fixture.root.join("main (before failed build).pdf");
                    assert_eq!(&head(&kept), b"%PDF-ori", "{label}");
                    let size = if oversized { MAX_BUILD_PDF_BYTES + 1 } else { original.len() as u64 };
                    assert_eq!(std::fs::metadata(&kept).unwrap().len(), size, "{label}");
                    assert!(restore_files(&output).is_empty(), "{label}");
                }
            }
        }
    }
}

/// A second conflict on the same output keeps its PDF under the next free
/// name; nothing already there is overwritten.
#[test]
fn a_second_conflict_keeps_the_pdf_under_the_next_free_name() {
    let fixture = Fixture::new(&[]);
    let output = fixture.output_url.clone();
    std::fs::write(&output, "%PDF-second").unwrap();
    std::fs::write(fixture.root.join("main (before failed build).pdf"), "first").unwrap();
    let fake = Arc::new(FakeExecutor::new(vec![Behavior::Failure { exit_code: 1, chunks: vec![], partial_pdf: None }]));
    let at = output.clone();
    let error = run_build(&fixture, &fake, pdflatex(), false, move || {
        let staged = at.with_file_name(".saved.pdf");
        std::fs::write(&staged, "theirs").unwrap();
        std::fs::rename(&staged, &at).unwrap();
    })
    .unwrap_err();
    assert_eq!(
        error,
        BuildOrchestratorError::OutputReplacedDuringBuild {
            path: "main.pdf".into(),
            kept_as: Some("main (before failed build 2).pdf".into()),
        }
    );
    assert_eq!(std::fs::read(fixture.root.join("main (before failed build).pdf")).unwrap(), b"first");
    assert_eq!(std::fs::read(fixture.root.join("main (before failed build 2).pdf")).unwrap(), b"%PDF-second");
    assert_eq!(std::fs::read(&output).unwrap(), b"theirs");
}

/// An executor that renames its outputs into place (a remote build's
/// fetch) still has its partial PDF discarded, not kept as a conflict.
#[test]
fn an_executor_that_renames_its_output_still_has_its_partial_pdf_discarded() {
    let fixture = Fixture::new(&[]);
    std::fs::write(&fixture.output_url, "%PDF-original").unwrap();
    let fake = Arc::new(FakeExecutor::writing(
        vec![Behavior::Failure { exit_code: 1, chunks: vec![], partial_pdf: Some(b"%PDF-partial".to_vec()) }],
        Writes::Placed,
    ));
    let error = run_build(&fixture, &fake, pdflatex(), false, || {}).unwrap_err();
    assert_eq!(error, BuildOrchestratorError::ProcessFailed { stage: 0, exit_code: 1 });
    assert_eq!(std::fs::read(&fixture.output_url).unwrap(), b"%PDF-original");
    assert!(!fixture.root.join("main (before failed build).pdf").exists());
}

/// R5M-02: with no PDF before the build, a file another program saves at
/// the output while a remote build runs is not the build's: it was not
/// placed by the executor, so it stays.
#[test]
fn a_file_another_program_created_during_a_remote_build_survives() {
    let fixture = Fixture::new(&[]);
    let fake = Arc::new(FakeExecutor::writing(
        vec![Behavior::Failure { exit_code: 1, chunks: vec![], partial_pdf: None }],
        Writes::Placed,
    ));
    let at = fixture.output_url.clone();
    let error = run_build(&fixture, &fake, pdflatex(), false, move || {
        std::fs::write(&at, "%PDF-saved-by-other").unwrap();
    })
    .unwrap_err();
    assert_eq!(error, BuildOrchestratorError::OutputReplacedDuringBuild { path: "main.pdf".into(), kept_as: None });
    assert_eq!(std::fs::read(&fixture.output_url).unwrap(), b"%PDF-saved-by-other");
}

/// R5M-13: a configured build command may install its PDF by rename (`mv
/// build/main.pdf .`). When it then fails, its partial PDF is its own:
/// discarded, the previous PDF put back, and no copy kept beside.
#[test]
fn a_custom_command_that_renames_its_pdf_in_still_has_its_partial_pdf_discarded() {
    let fixture = Fixture::new(&[]);
    std::fs::write(&fixture.output_url, "%PDF-original").unwrap();
    let command = LoginShellCommandPlan::new(
        "/bin/sh",
        "make",
        WorkingDirectoryPolicy::ProjectRoot,
        EnvironmentPolicy::Inherit { overrides: Default::default() },
        ShellAuthority::new(ShellAuthoritySource::UserConfiguration, true, "Test-approved custom build").unwrap(),
    )
    .unwrap();
    let fake = Arc::new(FakeExecutor::writing(
        vec![Behavior::Failure { exit_code: 2, chunks: vec![], partial_pdf: Some(b"%PDF-partial".to_vec()) }],
        Writes::Renamed,
    ));
    let error = run_build(&fixture, &fake, BuildPipeline::Custom(command), false, || {}).unwrap_err();
    assert_eq!(error, BuildOrchestratorError::ProcessFailed { stage: 0, exit_code: 2 });
    assert_eq!(std::fs::read(&fixture.output_url).unwrap(), b"%PDF-original");
    assert!(!fixture.root.join("main (before failed build).pdf").exists());
}

/// The engines' own rule: a preset build's tools rewrite the PDF in place,
/// so a renamed-in file is another program's.
#[test]
fn a_preset_build_keeps_a_renamed_in_pdf_as_another_programs() {
    let fixture = Fixture::new(&[]);
    std::fs::write(&fixture.output_url, "%PDF-original").unwrap();
    let fake = Arc::new(FakeExecutor::writing(
        vec![Behavior::Failure { exit_code: 1, chunks: vec![], partial_pdf: Some(b"%PDF-renamed".to_vec()) }],
        Writes::Renamed,
    ));
    let error = run_build(&fixture, &fake, pdflatex(), false, || {}).unwrap_err();
    assert_eq!(
        error,
        BuildOrchestratorError::OutputReplacedDuringBuild {
            path: "main.pdf".into(),
            kept_as: Some("main (before failed build).pdf".into()),
        }
    );
    assert_eq!(std::fs::read(&fixture.output_url).unwrap(), b"%PDF-renamed");
    assert_eq!(std::fs::read(fixture.root.join("main (before failed build).pdf")).unwrap(), b"%PDF-original");
}

/// MAC-22: the build rewrites the start of a PDF over the cap in place and
/// puts its size and date back. The failed build still restores the exact
/// bytes it found.
#[test]
fn a_failed_build_restores_a_pdf_over_the_cap_that_kept_its_size_and_date() {
    for cancel in [false, true] {
        let fixture = Fixture::new(&[]);
        let output = fixture.output_url.clone();
        write_oversized(&output, b"%PDF-original");
        let date = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
        std::fs::File::options().write(true).open(&output).unwrap().set_modified(date).unwrap();
        let at = output.clone();
        let corrupt = move || {
            let mut file = std::fs::File::options().write(true).open(&at).unwrap();
            std::io::Write::write_all(&mut file, b"BAD!").unwrap();
            file.set_modified(date).unwrap();
        };
        let behavior = if cancel {
            Behavior::WaitForCancellation { partial_pdf: None }
        } else {
            Behavior::Failure { exit_code: 1, chunks: vec![], partial_pdf: None }
        };
        let fake = Arc::new(FakeExecutor::new(vec![behavior]));
        let outcome = run_build(&fixture, &fake, pdflatex(), cancel, corrupt);
        assert_eq!(&head(&output), b"%PDF-ori", "cancel: {cancel}");
        assert_eq!(std::fs::metadata(&output).unwrap().len(), MAX_BUILD_PDF_BYTES + 1);
        assert!(restore_files(&output).is_empty());
        if cancel {
            assert_eq!(
                outcome.unwrap().artifact_disposition,
                BuildArtifactDisposition::PreservedLastSuccessfulPDF { partial_output_was_discarded: true }
            );
        }
    }
}

/// A failed build that left a PDF over the cap as it found it keeps it
/// without a put-back, and says nothing was discarded.
#[test]
fn an_untouched_pdf_over_the_cap_is_left_in_place() {
    let fixture = Fixture::new(&[]);
    write_oversized(&fixture.output_url, b"%PDF-original");
    let found = file_identity(&fixture.output_url).unwrap().unwrap().0;
    let fake = Arc::new(FakeExecutor::new(vec![Behavior::WaitForCancellation { partial_pdf: None }]));
    let outcome = run_build(&fixture, &fake, pdflatex(), true, || {}).unwrap();
    assert_eq!(
        outcome.artifact_disposition,
        BuildArtifactDisposition::PreservedLastSuccessfulPDF { partial_output_was_discarded: false }
    );
    assert_eq!(file_identity(&fixture.output_url).unwrap().unwrap().0, found);
    assert!(restore_files(&fixture.output_url).is_empty());
}

/// A backup a failed restore kept goes back only over the build's own file:
/// a PDF another program saved at the output before the next build stays,
/// and the old PDF moves beside it.
#[cfg(unix)]
#[test]
fn a_kept_backup_never_replaces_a_pdf_saved_before_the_next_build() {
    use std::os::unix::fs::PermissionsExt;
    let fixture = Fixture::new(&[]);
    let output = fixture.output_url.clone();
    write_oversized(&output, b"ORIGINAL");
    let folder = output.parent().unwrap().to_path_buf();
    std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o555)).unwrap();
    let ignores_modes = std::fs::write(folder.join(".probe"), "").is_ok();
    std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o755)).unwrap();
    if ignores_modes {
        return;
    }
    let fake = Arc::new(FakeExecutor::new(vec![
        Behavior::Failure { exit_code: 1, chunks: vec![], partial_pdf: None },
        Behavior::Failure { exit_code: 1, chunks: vec![], partial_pdf: None },
    ]));
    let orchestrator = BuildOrchestrator::new(FakeExecutorRef(fake));
    orchestrator.select(fixture.target.clone(), pdflatex()).unwrap();
    let (blocked, locked) = (output.clone(), folder.clone());
    let handler: EventHandler = Arc::new(move |event| {
        if matches!(event, BuildEvent::StageStarted { .. }) {
            std::fs::write(&blocked, "replaced").unwrap();
            std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o555)).unwrap();
        }
    });
    assert_eq!(
        orchestrator.build(BuildID::new("blocked").unwrap(), handler).unwrap_err(),
        BuildOrchestratorError::ArtifactRestorationFailed
    );
    std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o755)).unwrap();
    // Another program saves its own PDF there before the next build.
    let staged = folder.join(".saved.pdf");
    std::fs::write(&staged, "%PDF-saved").unwrap();
    std::fs::rename(&staged, &output).unwrap();
    let _ = orchestrator.build(BuildID::new("next").unwrap(), EventRecorder::new().handler());
    assert_eq!(std::fs::read(&output).unwrap(), b"%PDF-saved");
    let kept = folder.join("main (before failed build).pdf");
    assert_eq!(&head(&kept), b"ORIGINAL");
    assert_eq!(std::fs::metadata(&kept).unwrap().len(), MAX_BUILD_PDF_BYTES + 1);
    assert!(restore_files(&output).is_empty());
}

// ---------------------------------------------------------------------------
// Wave 1A behavior tests (R6-01, R6B-52/53/54, R6-11..15, R6B-60, R6-60..62, R6-92)

struct LaunchFailExecutor;
impl BuildProcessExecuting for LaunchFailExecutor {
    fn execute(
        &self,
        _request: &BuildProcessRequest,
        _output: &mut (dyn FnMut(BuildProcessOutput) + Send),
    ) -> Result<BuildProcessResult, BuildProcessExecutorError> {
        Err(BuildProcessExecutorError::LaunchFailed("ToolNotFound".into()))
    }
    fn cancel(&self, _build_id: &BuildID) {}
}

/// R6-01: BuildTarget::url and BuildLogParser normalize paths using Path
/// components rather than `{root}/` string prefixing (runs on Windows too).
#[test]
fn build_target_url_and_log_parser_accept_native_paths() {
    let fixture = Fixture::new(&[]);
    let resolved_pdf = fixture.target.url(&fixture.target.output_pdf_path).unwrap();
    let canonical_root = std::fs::canonicalize(&fixture.target.project_root).unwrap();
    #[cfg(windows)]
    let expected_root = canonical_root
        .to_str()
        .and_then(|s| {
            s.strip_prefix(r"\\?\UNC\")
                .map(|r| format!(r"\\{r}"))
                .or_else(|| s.strip_prefix(r"\\?\").map(str::to_string))
        })
        .map(PathBuf::from)
        .unwrap_or(canonical_root);
    #[cfg(not(windows))]
    let expected_root = canonical_root;
    let expected_pdf = expected_root.join(&fixture.target.output_pdf_path);
    assert_eq!(resolved_pdf, expected_pdf);
    assert!(fixture.target.url("../escape.pdf").is_err());

    let mut parser = BuildLogParser::new(&fixture.target.project_root);
    let issues = parser.consume("./main.tex:5: Undefined control sequence.\n", BuildLogChannel::StandardOutput);
    assert_eq!(issues.len(), 1);
    assert_eq!(issues[0].file.as_deref(), Some("main.tex"));
    assert_eq!(issues[0].line, Some(5));
}

/// R6B-52: with no preexisting PDF, a launch failure (tool never ran) must
/// never unlink a PDF written concurrently by another application.
#[test]
fn launch_failure_never_unlinks_concurrent_pdf() {
    let fixture = Fixture::new(&[]);
    let orchestrator = BuildOrchestrator::new(LaunchFailExecutor);
    orchestrator.select(fixture.target.clone(), pdflatex()).unwrap();
    let at = fixture.output_url.clone();
    let handler: EventHandler = Arc::new(move |event| {
        if matches!(event, BuildEvent::StageStarted { .. }) {
            std::fs::write(&at, b"%PDF-other").unwrap();
        }
    });
    let err = orchestrator.build(BuildID::new("r6b52").unwrap(), handler).unwrap_err();
    assert_eq!(
        err,
        BuildOrchestratorError::OutputReplacedDuringBuild {
            path: "main.pdf".into(),
            kept_as: None,
        }
    );
    assert_eq!(std::fs::read(&fixture.output_url).unwrap(), b"%PDF-other");
}

/// R6B-53: when a tool fails to launch, in-place annotations saved to the
/// existing PDF by another app must not be reverted.
#[test]
fn launch_failure_never_overwrites_in_place_pdf_edits() {
    let fixture = Fixture::new(&[]);
    std::fs::write(&fixture.output_url, b"%PDF-original").unwrap();
    let orchestrator = BuildOrchestrator::new(LaunchFailExecutor);
    orchestrator.select(fixture.target.clone(), pdflatex()).unwrap();
    let at = fixture.output_url.clone();
    let handler: EventHandler = Arc::new(move |event| {
        if matches!(event, BuildEvent::StageStarted { .. }) {
            let mut file = std::fs::OpenOptions::new().write(true).truncate(true).open(&at).unwrap();
            std::io::Write::write_all(&mut file, b"%PDF-annotated").unwrap();
        }
    });
    let err = orchestrator.build(BuildID::new("r6b53").unwrap(), handler).unwrap_err();
    assert_eq!(
        err,
        BuildOrchestratorError::OutputReplacedDuringBuild {
            path: "main.pdf".into(),
            kept_as: Some("main (before failed build).pdf".into()),
        }
    );
    assert_eq!(std::fs::read(&fixture.output_url).unwrap(), b"%PDF-annotated");
    assert_eq!(
        std::fs::read(fixture.root.join("main (before failed build).pdf")).unwrap(),
        b"%PDF-original"
    );
}

/// R6B-54: a custom command that fails to launch must not overwrite an
/// independent atomic replacement of the output PDF.
#[test]
fn custom_command_launch_failure_preserves_concurrent_replacement() {
    let fixture = Fixture::new(&[]);
    std::fs::write(&fixture.output_url, b"%PDF-original").unwrap();
    let command = LoginShellCommandPlan::new(
        "/bin/sh",
        "nonexistent-custom-tool",
        WorkingDirectoryPolicy::ProjectRoot,
        EnvironmentPolicy::Inherit { overrides: Default::default() },
        ShellAuthority::new(ShellAuthoritySource::UserConfiguration, true, "Test").unwrap(),
    )
    .unwrap();
    let orchestrator = BuildOrchestrator::new(LaunchFailExecutor);
    orchestrator
        .select(fixture.target.clone(), BuildPipeline::Custom(command))
        .unwrap();
    let at = fixture.output_url.clone();
    let handler: EventHandler = Arc::new(move |event| {
        if matches!(event, BuildEvent::StageStarted { .. }) {
            let staged = at.with_file_name(".other.pdf");
            std::fs::write(&staged, b"%PDF-other").unwrap();
            std::fs::rename(&staged, &at).unwrap();
        }
    });
    let err = orchestrator.build(BuildID::new("r6b54").unwrap(), handler).unwrap_err();
    assert_eq!(
        err,
        BuildOrchestratorError::OutputReplacedDuringBuild {
            path: "main.pdf".into(),
            kept_as: Some("main (before failed build).pdf".into()),
        }
    );
    assert_eq!(std::fs::read(&fixture.output_url).unwrap(), b"%PDF-other");
    assert_eq!(
        std::fs::read(fixture.root.join("main (before failed build).pdf")).unwrap(),
        b"%PDF-original"
    );
}

/// R6-11: with `manuscript/main.tex` under latexmk (`-cd`), TeX reports paths
/// relative to `manuscript/`; issues must be relativized to the project root.
#[test]
fn nested_main_latexmk_issues_relativize_to_project_root() {
    let fixture = Fixture::live("manuscript/main.tex");
    std::fs::create_dir_all(fixture.resolved("manuscript/sections")).unwrap();
    std::fs::write(fixture.resolved("manuscript/sections/intro.tex"), "intro\n").unwrap();
    // Distractor at project root with the same relative spelling:
    std::fs::create_dir_all(fixture.resolved("sections")).unwrap();
    std::fs::write(fixture.resolved("sections/intro.tex"), "WRONG FILE\n").unwrap();

    let log = "./sections/intro.tex:3: Undefined control sequence.\n./main.tex:4: Missing $ inserted.\n";
    let fake = Arc::new(FakeExecutor::with_pdf_path(
        vec![Behavior::Failure {
            exit_code: 12,
            chunks: vec![BuildProcessOutput {
                channel: BuildLogChannel::StandardOutput,
                bytes: log.as_bytes().to_vec(),
            }],
            partial_pdf: None,
        }],
        ".pitex-live/manuscript/main/main.pdf",
    ));
    let orchestrator = BuildOrchestrator::new(FakeExecutorRef(fake));
    orchestrator
        .select(
            fixture.target.clone(),
            BuildPipeline::single_pass(BuildToolStage::Latexmk, EngineOptions::default()),
        )
        .unwrap();
    let recorder = EventRecorder::new();
    let _ = orchestrator.build(BuildID::new("r6-11").unwrap(), recorder.handler());
    let issues = orchestrator.last_outcome().unwrap().issues;
    assert_eq!(issues.len(), 2);
    assert_eq!(issues[0].file.as_deref(), Some("manuscript/sections/intro.tex"));
    assert_eq!(issues[0].line, Some(3));
    assert_eq!(issues[1].file.as_deref(), Some("manuscript/main.tex"));
    assert_eq!(issues[1].line, Some(4));
}

/// R6-12: when `.latexmkrc` sets `$out_dir = "build"` and the compiler writes
/// `build/main.pdf`, Pitex must not publish an older `main.pdf` as fresh, and
/// must fail with a clear message naming `build/main.pdf`.
#[test]
fn out_dir_mismatch_fails_clearly_instead_of_publishing_stale_pdf() {
    let fixture = Fixture::new(&[]);
    std::fs::write(&fixture.output_url, b"%PDF-old").unwrap();
    let build_dir = fixture.root.join("build");
    std::fs::create_dir_all(&build_dir).unwrap();
    std::fs::write(build_dir.join("main.pdf"), b"%PDF-new-in-build").unwrap();

    let log = "Output written on build/main.pdf (1 page, 10393 bytes).\n";
    let fake = Arc::new(FakeExecutor::new(vec![Behavior::Success {
        chunks: vec![BuildProcessOutput {
            channel: BuildLogChannel::StandardOutput,
            bytes: log.as_bytes().to_vec(),
        }],
        pdf: None,
    }]));
    let orchestrator = BuildOrchestrator::new(FakeExecutorRef(fake));
    orchestrator
        .select(
            fixture.target.clone(),
            BuildPipeline::single_pass(BuildToolStage::Latexmk, EngineOptions::default()),
        )
        .unwrap();
    let err = orchestrator
        .build(BuildID::new("r6-12").unwrap(), EventRecorder::new().handler())
        .unwrap_err();
    match err {
        BuildOrchestratorError::ProcessError(msg) => {
            assert!(msg.contains("build/main.pdf"), "expected build/main.pdf in {msg}");
        }
        other => panic!("expected ProcessError naming build/main.pdf, got {other:?}"),
    }
    assert_eq!(std::fs::read(&fixture.output_url).unwrap(), b"%PDF-old");
}

/// R12M-08: a command may build several documents, and find this one up to
/// date. Only a PDF older than its own sources is the wrong paper.
#[test]
fn a_build_of_another_document_keeps_an_up_to_date_pdf() {
    let up_to_date = |pdf: &str| format!("Latexmk: Nothing to do for 'main.tex'.\nLatexmk: All targets ({pdf}) are up-to-date\n");
    let written = |pdf: &str| format!("Output written on {pdf} (1 page, 8 bytes).\n");
    let now = std::time::SystemTime::now();
    // Files with their age in seconds; the source is 100 and its PDF 50 seconds old.
    type Case<'a> = (&'a str, &'a str, &'a [(&'a str, u64)], String, Option<&'a str>);
    let died = "!  ==> Fatal error occurred, no output PDF file produced!\n".to_string();
    let cases: [Case; 16] = [
        ("another document was built", "", &[("supplement.pdf", 0)], written("supplement.pdf"), None),
        ("both are up to date", "", &[("supplement.pdf", 40)], up_to_date("main.pdf") + &up_to_date("supplement.pdf"), None),
        (
            "latexmk -cd names the folder",
            "sub/",
            &[("main.pdf", 500)],
            format!("Latexmk: Changing directory to 'sub/'\n{}Latexmk: Undoing directory change\n", up_to_date("main.pdf")),
            None,
        ),
        ("the command changed to the folder", "sub/", &[("main.pdf", 500)], up_to_date("main.pdf"), None),
        ("copied from the build folder", "", &[("build/main.pdf", 50)], up_to_date("build/main.pdf"), None),
        ("the source is newer than the PDF", "", &[("main.tex", 10), ("paper.pdf", 0)], written("paper.pdf"), Some("paper.pdf")),
        ("this document died without a PDF", "", &[("supplement.pdf", 0)], died + &written("supplement.pdf"), Some("supplement.pdf")),
        (
            "a chapter is newer than the PDF",
            "",
            &[("main.fls", 50), ("ch/a.tex", 10), ("paper.pdf", 0)],
            written("paper.pdf"),
            Some("paper.pdf"),
        ),
        (
            "a same-stem chapter read from the recorder working directory changed",
            "sub/",
            &[("sub/main.fls", 50), ("ch/main.tex", 10), ("paper.pdf", 0)],
            written("paper.pdf"),
            Some("paper.pdf"),
        ),
        (
            "a generated bibliography beside the main output is not a newer source (R15L-10)",
            "sub/",
            &[("sub/main.fls", 50), ("sub/main.bbl", 10), ("sub/main.blg", 10), ("paper.pdf", 0)],
            written("paper.pdf"),
            None,
        ),
        (
            "a bibliography written by hand is a source (R16L-05)",
            "sub/",
            &[("sub/main.fls", 50), ("sub/main.bbl", 10), ("paper.pdf", 0)],
            written("paper.pdf"),
            Some("paper.pdf"),
        ),
        (
            "a bibliography corrected after BibTeX ran is a source (R16L-05)",
            "sub/",
            &[("sub/main.fls", 50), ("sub/main.blg", 60), ("sub/main.bbl", 10), ("paper.pdf", 0)],
            written("paper.pdf"),
            Some("paper.pdf"),
        ),
        (
            "a nomenclature its log names is not a newer source (R17L-02)",
            "sub/",
            &[("sub/main.fls", 50), ("sub/main.nls", 10), ("sub/main.ilg", 10), ("paper.pdf", 0)],
            written("paper.pdf"),
            None,
        ),
        (
            "an index beside a nomenclature's log is a source (R17L-02)",
            "sub/",
            &[("sub/main.fls", 50), ("sub/main.ind", 10), ("sub/main.ilg", 10), ("paper.pdf", 0)],
            written("paper.pdf"),
            Some("paper.pdf"),
        ),
        (
            "a rewritten recorder output is not a changed source",
            "sub/",
            &[("sub/main.fls", 50), ("ch/main.tex", 100), ("ch/notes.aux", 10), ("paper.pdf", 0)],
            written("paper.pdf"),
            None,
        ),
        (
            "the new PDF went to another folder",
            "",
            &[("main.tex", 10), ("build/main.pdf", 0)],
            written("build/main.pdf"),
            Some("build/main.pdf"),
        ),
    ];
    for (name, folder, files, log, elsewhere) in cases {
        let fixture = Fixture::new(&[]);
        let (source, pdf) = (format!("{folder}main.tex"), format!("{folder}main.pdf"));
        for (path, age) in [(source.as_str(), 100), (pdf.as_str(), 50)].iter().chain(files) {
            let file = fixture.root.join(path);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            let text = if *path == "sub/main.fls" {
                format!("PWD {}\nINPUT ch/main.tex\nINPUT sub/main.bbl\nINPUT sub/main.ind\nINPUT sub/main.nls\nINPUT ch/notes.aux\nOUTPUT ch/notes.aux\n", fixture.root.display())
            } else if path.ends_with(".ilg") {
                "Output written in sub/main.nls.\n".to_string()
            } else if path.ends_with(".fls") {
                "PWD /x\nINPUT ch/a.tex\nOUTPUT main.pdf\n".to_string()
            } else if path.ends_with("main.pdf") && elsewhere.is_none() && folder.is_empty() {
                "%PDF-main".to_string()
            } else {
                format!("%PDF-{path}")
            };
            std::fs::write(&file, text).unwrap();
            let date = now - std::time::Duration::from_secs(*age);
            std::fs::File::options().write(true).open(&file).unwrap().set_modified(date).unwrap();
        }
        let potential_outputs = HashSet::from([pdf.clone(), format!("{folder}main.bbl")]);
        let target = BuildTarget::new(&fixture.root, source, pdf, potential_outputs, None).unwrap();
        let command = LoginShellCommandPlan::new(
            "/bin/sh",
            "make",
            WorkingDirectoryPolicy::ProjectRoot,
            EnvironmentPolicy::Inherit { overrides: Default::default() },
            ShellAuthority::new(ShellAuthoritySource::UserConfiguration, true, "Test-approved custom build").unwrap(),
        )
        .unwrap();
        let fake = FakeExecutor::new(vec![Behavior::Success { chunks: vec![chunk(&log, BuildLogChannel::StandardOutput)], pdf: None }]);
        let orchestrator = BuildOrchestrator::new(FakeExecutorRef(Arc::new(fake)));
        orchestrator.select(target, BuildPipeline::Custom(command)).unwrap();
        let failure = orchestrator.build(BuildID::new("two").unwrap(), EventRecorder::new().handler()).err();
        let expected = elsewhere.map(|path| format!("Build succeeded, but output was written to {path} instead of {folder}main.pdf."));
        assert_eq!(failure, expected.map(BuildOrchestratorError::ProcessError), "{name}");
    }
}

/// R12M-09: latexmk does not run a tool whose files did not change; its last
/// log says what is still wrong. The log of another state of the sources is
/// not read, and one whose tool ran is not read twice.
#[test]
fn logs_of_tools_latexmk_skipped_keep_their_issues() {
    let citation = "LaTeX Warning: Citation `k' on page 1 undefined on input line 3.";
    let nothing_to_do = "Latexmk: Nothing to do for 'main.tex'.\nLatexmk: All targets (main.pdf) are up-to-date\n";
    let both = [("Repeated entry", Some("refs.bib")), ("(There was 1 error message)", None), (citation, Some("main.tex"))];
    let pdftex = "This is pdfTeX, Version 3.14 (TeX Live 2023)\n(./main.tex)\nTranscript written on main.log.\nLatexmk: All targets (main.pdf) are up-to-date\n";
    let xelatex = "Latexmk: All targets (aux/main.xdv main.pdf) are up-to-date\n";
    let dvi = "Latexmk: All targets (main.dvi main.ps main.pdf) are up-to-date\n";
    for (name, folder, source_size, stage, log, expected) in [
        ("nothing to do", "", 6, BuildToolStage::Latexmk, nothing_to_do, &both[..]),
        ("the logs lie in $aux_dir", "aux/", 6, BuildToolStage::Latexmk, nothing_to_do, &both[..]),
        ("XeLaTeX names the folder of the logs", "aux/", 6, BuildToolStage::LatexmkXeLaTeX, xelatex, &both[..]),
        ("BibTeX was skipped", "", 6, BuildToolStage::Latexmk, pdftex, &both[..2]),
        ("latexmk went by way of DVI", "", 6, BuildToolStage::Latexmk, dvi, &both[..]),
        ("logs of other sources", "", 7, BuildToolStage::Latexmk, nothing_to_do, &[]),
    ] {
        let fixture = Fixture::new(&[]);
        std::fs::write(&fixture.output_url, "%PDF-old").unwrap();
        if !folder.is_empty() {
            std::fs::write(fixture.root.join(".latexmkrc"), "$aux_dir = 'aux';\n").unwrap();
        }
        let logs = fixture.root.join(folder);
        std::fs::create_dir_all(&logs).unwrap();
        let database = format!(
            r#"# Fdb version 4
["bibtex {folder}main"] 1766560000 "{folder}main.aux" "{folder}main.bbl" "{folder}main" 1766560000 0
  "{folder}main.aux" 1766560000 90 c0ffee "pdflatex"
  (generated)
  "{folder}main.bbl"
  "{folder}main.blg"
["pdflatex"] 1766560000 "main.tex" "main.pdf" "main" 1766560000 0
  "main.tex" 1766560000 {source_size} c0ffee ""
  (generated)
  "{folder}main.aux"
  "{folder}main.log"
"#
        );
        std::fs::write(logs.join("main.fdb_latexmk"), database).unwrap();
        let tex = format!("This is pdfTeX, Version 3.14 (TeX Live 2023)\n(./main.tex\nPackage: natbib 2010/09/13 (error messages)\n\n{citation}\n\n)\n");
        std::fs::write(logs.join("main.log"), tex).unwrap();
        let bibtex = "This is BibTeX, Version 0.99d (TeX Live 2023/Debian)\nRepeated entry---line 2 of file refs.bib\n(There was 1 error message)\n";
        std::fs::write(logs.join("main.blg"), bibtex).unwrap();
        let fake = Arc::new(FakeExecutor::new(vec![Behavior::Success { chunks: vec![chunk(log, BuildLogChannel::StandardOutput)], pdf: None }]));
        let pipeline = BuildPipeline::single_pass(stage, EngineOptions::default());
        let outcome = run_build(&fixture, &fake, pipeline, false, || {}).unwrap();
        let issues: Vec<_> = outcome.issues.iter().map(|issue| (issue.message.as_str(), issue.file.as_deref())).collect();
        assert_eq!(issues, expected, "{name}");
    }
}

/// R12M-09: `cd sub && latexmk main.tex` finds nothing to do for the paper in
/// `sub`; the logs of another `main.tex`, in the project folder, are not its.
#[test]
fn logs_of_another_paper_are_not_read() {
    let fixture = Fixture::new(&[]);
    for (folder, line) in [("", 3), ("sub", 5)] {
        let directory = fixture.root.join(folder);
        std::fs::create_dir_all(&directory).unwrap();
        for (file, text) in [
            ("main.tex", "source".to_string()),
            ("main.pdf", format!("%PDF-{line}")),
            (
                "main.fdb_latexmk",
                r#"# Fdb version 4
["pdflatex"] 0 "main.tex" "main.pdf" "main" 0 0
  "main.tex" 0 6 c0ffee ""
  (generated)
  "main.log"
"#
                .to_string(),
            ),
            (
                "main.log",
                format!("This is pdfTeX, Version 3.14 (TeX Live 2023)\n(./main.tex\n\nLaTeX Warning: Reference `r' on page 1 undefined on input line {line}.\n\n)\n"),
            ),
        ] {
            std::fs::write(directory.join(file), text).unwrap();
        }
        // Both papers were built before.
        let pdf = std::fs::File::options().write(true).open(directory.join("main.pdf")).unwrap();
        pdf.set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(3600)).unwrap();
    }
    let target = BuildTarget::new(&fixture.root, "sub/main.tex", "sub/main.pdf", HashSet::from(["sub/main.pdf".to_string()]), None).unwrap();
    let command = LoginShellCommandPlan::new(
        "/bin/sh",
        "cd sub && latexmk -pdf main.tex",
        WorkingDirectoryPolicy::ProjectRoot,
        EnvironmentPolicy::Inherit { overrides: Default::default() },
        ShellAuthority::new(ShellAuthoritySource::UserConfiguration, true, "Test-approved custom build").unwrap(),
    )
    .unwrap();
    let log = "Latexmk: Nothing to do for 'main.tex'.\nLatexmk: All targets (main.pdf) are up-to-date\n";
    let fake = FakeExecutor::new(vec![Behavior::Success { chunks: vec![chunk(log, BuildLogChannel::StandardOutput)], pdf: None }]);
    let orchestrator = BuildOrchestrator::new(FakeExecutorRef(Arc::new(fake)));
    orchestrator.select(target, BuildPipeline::Custom(command)).unwrap();
    let outcome = orchestrator.build(BuildID::new("sub").unwrap(), EventRecorder::new().handler()).unwrap();
    let places: Vec<_> = outcome.issues.iter().map(|issue| (issue.file.as_deref(), issue.line)).collect();
    assert_eq!(places, [(Some("sub/main.tex"), Some(5))]);
}

/// R12M-10: the build ends with what the last run of the document said, and
/// the window that follows the events shows the same.
#[test]
fn issues_of_an_earlier_run_are_replaced() {
    let fixture = Fixture::new(&[]);
    let run = |lines: &[i64]| {
        let warnings: String =
            lines.iter().map(|line| format!("LaTeX Warning: Reference `r{line}' on page 1 undefined on input line {line}.\n\n")).collect();
        let log = format!("This is pdfTeX, Version 3.14 (TeX Live 2023)\n(./main.tex\n\n{warnings})\nTranscript written on main.log.\n");
        chunk(&log, BuildLogChannel::StandardOutput)
    };
    let bibtex = chunk("This is BibTeX, Version 0.99d\nWarning--empty year in k\n(There was 1 warning)\n", BuildLogChannel::StandardOutput);
    let fake = FakeExecutor::new(vec![Behavior::Success { chunks: vec![run(&[3, 4, 5]), bibtex, run(&[4, 9])], pdf: Some(b"%PDF-new".to_vec()) }]);
    let orchestrator = BuildOrchestrator::new(FakeExecutorRef(Arc::new(fake)));
    orchestrator.select(fixture.target.clone(), BuildPipeline::single_pass(BuildToolStage::Latexmk, EngineOptions::default())).unwrap();
    let recorder = EventRecorder::new();
    let outcome = orchestrator.build(BuildID::new("runs").unwrap(), recorder.handler()).unwrap();
    assert_eq!(outcome.issues.iter().map(|issue| issue.line).collect::<Vec<_>>(), [Some(4), None, Some(9)]);
    let mut shown = Vec::new();
    for event in recorder.events.lock().unwrap().iter() {
        match event {
            BuildEvent::Issue(issue) => shown.push(issue.clone()),
            BuildEvent::IssuesReplaced(issues) => shown.clone_from(issues),
            _ => {}
        }
    }
    assert_eq!(shown, outcome.issues);
}

/// R6-13: a failed build restores both the previous PDF and its `.synctex.gz`
/// companion (and removes any new SyncTeX if there was none before).
#[test]
fn failed_build_restores_synctex_companion_with_pdf() {
    let fixture = Fixture::new(&[]);
    let synctex = fixture.output_url.with_extension("synctex.gz");
    std::fs::write(&fixture.output_url, b"%PDF-build-1").unwrap();
    std::fs::write(&synctex, b"synctex-build-1").unwrap();

    let fake = Arc::new(FakeExecutor::new(vec![Behavior::Failure {
        exit_code: 1,
        chunks: vec![],
        partial_pdf: Some(b"%PDF-build-2-broken".to_vec()),
    }]));
    let synctex_during = synctex.clone();
    let err = run_build(&fixture, &fake, pdflatex(), false, move || {
        std::fs::write(&synctex_during, b"synctex-build-2-broken").unwrap();
    })
    .unwrap_err();
    assert_eq!(err, BuildOrchestratorError::ProcessFailed { stage: 0, exit_code: 1 });
    assert_eq!(std::fs::read(&fixture.output_url).unwrap(), b"%PDF-build-1");
    assert_eq!(std::fs::read(&synctex).unwrap(), b"synctex-build-1");
}

/// A SyncTeX file too large to snapshot is not one the build created: a
/// failed build leaves it where the previous good build wrote it.
#[test]
fn failed_build_keeps_a_synctex_companion_it_could_not_snapshot() {
    let fixture = Fixture::new(&[]);
    let synctex = fixture.output_url.with_extension("synctex");
    std::fs::write(&fixture.output_url, b"%PDF-build-1").unwrap();
    write_oversized(&synctex, b"synctex-build-1");

    let fake = Arc::new(FakeExecutor::new(vec![Behavior::Failure {
        exit_code: 1,
        chunks: vec![],
        partial_pdf: Some(b"%PDF-build-2-broken".to_vec()),
    }]));
    let err = run_build(&fixture, &fake, pdflatex(), false, || {}).unwrap_err();
    assert_eq!(err, BuildOrchestratorError::ProcessFailed { stage: 0, exit_code: 1 });
    assert_eq!(std::fs::read(&fixture.output_url).unwrap(), b"%PDF-build-1");
    assert_eq!(std::fs::metadata(&synctex).unwrap().len(), MAX_BUILD_PDF_BYTES + 1);
}

/// R6-14: with `.latexmkrc` setting `$aux_dir`, latexmk moves the PDF into
/// place (new inode); a failed build must restore the previous PDF cleanly
/// without blaming another program or creating `(before failed build)` copies.
#[test]
fn failed_latexmk_with_aux_dir_restores_pdf_without_blaming_other_program() {
    let fixture = Fixture::new(&[]);
    std::fs::write(fixture.root.join(".latexmkrc"), "$aux_dir = 'build';\n").unwrap();
    std::fs::write(&fixture.output_url, b"%PDF-good").unwrap();

    let fake = Arc::new(FakeExecutor::writing(
        vec![Behavior::Failure {
            exit_code: 12,
            chunks: vec![],
            partial_pdf: Some(b"%PDF-partial-moved-from-aux".to_vec()),
        }],
        Writes::Renamed,
    ));
    let err = run_build(
        &fixture,
        &fake,
        BuildPipeline::single_pass(BuildToolStage::Latexmk, EngineOptions::default()),
        false,
        || {},
    )
    .unwrap_err();
    assert_eq!(err, BuildOrchestratorError::ProcessFailed { stage: 0, exit_code: 12 });
    assert_eq!(std::fs::read(&fixture.output_url).unwrap(), b"%PDF-good");
    assert!(!fixture.root.join("main (before failed build).pdf").exists());
}

/// R6-15: LuaLaTeX prints lowercase `no pages of output.`; a zero-page build
/// must not publish the old PDF as fresh.
#[test]
fn lowercase_no_pages_lualatex_log_rejects_stale_pdf() {
    let fixture = Fixture::new(&[]);
    std::fs::write(&fixture.output_url, b"%PDF-old-titled").unwrap();
    let log = "warning  (pdf backend): no pages of output.\n";
    let fake = Arc::new(FakeExecutor::new(vec![Behavior::Success {
        chunks: vec![BuildProcessOutput {
            channel: BuildLogChannel::StandardOutput,
            bytes: log.as_bytes().to_vec(),
        }],
        pdf: None,
    }]));
    let orchestrator = BuildOrchestrator::new(FakeExecutorRef(fake));
    orchestrator
        .select(
            fixture.target.clone(),
            BuildPipeline::single_pass(BuildToolStage::Lualatex, EngineOptions::default()),
        )
        .unwrap();
    let err = orchestrator
        .build(BuildID::new("r6-15").unwrap(), EventRecorder::new().handler())
        .unwrap_err();
    assert_eq!(err, BuildOrchestratorError::MissingPDF);
    assert_eq!(std::fs::read(&fixture.output_url).unwrap(), b"%PDF-old-titled");
}

/// R6B-60: CR-only documents must still parse `% !TeX program = xelatex`.
#[test]
fn cr_only_document_parses_tex_program_directive() {
    let cr_doc = "% !TeX program = xelatex\r\\documentclass{article}\r\\begin{document}hi\\end{document}\r";
    let magic = TeXMagicComments::parse_header(cr_doc);
    assert_eq!(magic.engine, Some(BuildToolStage::LatexmkXeLaTeX));
}

/// R6-60: TeX's 79-column line wrap splits long `file:line:` diagnostics;
/// BuildLogParser must re-join wrapped lines, and TeX stages set max_print_line.
#[test]
fn wrapped_79_column_file_line_diagnostic_rejoins_long_path() {
    let fixture = Fixture::new(&[]);
    let long_rel = "chapters/very-long-directory-name-for-testing/operating-procedures-and-testing-procedures.tex";
    let full_line = format!("./{long_rel}:3: Undefined control sequence.");
    assert!(full_line.len() > 79);
    let wrapped = format!("{}\n{}\n", &full_line[..79], &full_line[79..]);

    let mut parser = BuildLogParser::new(&fixture.target.project_root);
    let issues = parser.consume(&wrapped, BuildLogChannel::StandardOutput);
    assert_eq!(issues.len(), 1);
    assert_eq!(issues[0].file.as_deref(), Some(long_rel));
    assert_eq!(issues[0].line, Some(3));
    assert_eq!(issues[0].message, "Undefined control sequence.");
}

/// R12M-10, 11, 18 and 19: logs of the real tools, read in one piece and in
/// small chunks, and with the lines cut as each TeX cuts them. The Swift
/// `BuildCore` reads the same `Fixtures/build-log/cases.json`.
#[test]
fn logs_of_the_real_tools_leave_the_right_issues() {
    type Issue = (String, String, Option<String>, Option<i64>);
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../Fixtures/build-log/cases.json");
    let fixture: serde_json::Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    for case in fixture["cases"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let log = case["log"].as_str().unwrap();
        let expected: Vec<Issue> = serde_json::from_value(case["issues"].clone()).unwrap();
        let issues = |log: &[u8], chunk: usize| {
            let directory = Path::new("/work/project");
            let mut parser = BuildLogParser::with_base_directory(directory, directory);
            let mut records = Vec::new();
            if case.get("file").is_some() {
                records = parser.read_log_file(log);
            } else {
                for part in log.chunks(chunk) {
                    records.extend(parser.consume_bytes(part, BuildLogChannel::StandardOutput));
                }
                records.extend(parser.finish());
            }
            let superseded = parser.take_superseded();
            let mut seen: Vec<Issue> = Vec::new();
            for record in records.into_iter().filter(|record| !superseded.contains(&record.sequence)) {
                let severity = if record.severity == BuildIssueSeverity::Error { "error" } else { "warning" };
                let issue = (severity.to_string(), record.message, record.file, record.line);
                if !seen.contains(&issue) {
                    seen.push(issue);
                }
            }
            seen
        };
        for chunk in [log.len(), 1, 61] {
            assert_eq!(issues(log.as_bytes(), chunk), expected, "{name}, chunks of {chunk}");
        }
        if case.get("wraps").is_none() {
            continue;
        }
        for tex in ["pdfTeX", "XeTeX", "LuaTeX"] {
            let cut_line = |line: &str| -> Vec<u8> {
                let mut cut: Vec<u8> = Vec::new();
                let mut width = 0;
                for character in line.chars() {
                    let character = character.to_string();
                    // pdfTeX counts bytes and cuts between any two, XeTeX counts characters, LuaTeX bytes of whole characters.
                    for part in character.as_bytes().chunks(if tex == "pdfTeX" { 1 } else { 4 }) {
                        let step = if tex == "XeTeX" { 1 } else { part.len() };
                        if width + step > 79 && !line.starts_with("This is ") {
                            cut.push(b'\n');
                            width = 0;
                        }
                        cut.extend_from_slice(part);
                        width += step;
                    }
                }
                cut
            };
            let log = log.replace("This is pdfTeX", &format!("This is {tex}"));
            let cut = log.split('\n').map(cut_line).collect::<Vec<_>>().join(&b'\n');
            // The end of a message on the next line stays there.
            let places = |issues: Vec<Issue>| issues.into_iter().map(|(severity, _, file, line)| (severity, file, line)).collect::<Vec<_>>();
            assert_eq!(places(issues(&cut, 61)), places(expected.clone()), "{name}, cut by {tex}");
        }
    }
}

/// A 79-column line of ordinary output is not the start of the next
/// diagnostic: the error keeps its own file.
#[test]
fn a_79_column_line_of_output_is_not_glued_to_the_next_error() {
    let fixture = Fixture::new(&[]);
    let prose = format!("{:<79}", "Running the custom build step with a long description of what it does");
    assert_eq!(prose.len(), 79);
    let log = format!("{prose}\n./main.tex:12: Undefined control sequence.\n");
    let mut parser = BuildLogParser::new(&fixture.target.project_root);
    let issues = parser.consume(&log, BuildLogChannel::StandardOutput);
    assert_eq!(issues.len(), 1);
    assert_eq!(issues[0].file.as_deref(), Some("main.tex"));
    assert_eq!(issues[0].line, Some(12));
}

/// R6-61: LaTeX warnings with `on input line <n>` must extract the line number.
#[test]
fn latex_warning_on_input_line_extracts_line_number() {
    let fixture = Fixture::new(&[]);
    let mut parser = BuildLogParser::new(&fixture.target.project_root);
    let log = "(./main.tex\nLaTeX Warning: Reference `missing' on page 1 undefined on input line 3.\n)\n";
    let issues = parser.consume(log, BuildLogChannel::StandardOutput);
    assert_eq!(issues.len(), 1);
    assert_eq!(issues[0].severity, BuildIssueSeverity::Warning);
    assert_eq!(issues[0].file.as_deref(), Some("main.tex"));
    assert_eq!(issues[0].line, Some(3));
}

/// A package goes on with its warning on lines that start with its name in
/// parentheses, and the source line is on the last of them.
#[test]
fn a_package_warning_over_several_lines_is_one_issue_with_its_line() {
    let log = "(./main.tex (./a.tex\n\
        Package hyperref Warning: Token not allowed in a PDF string (Unicode):\n\
        (hyperref)                removing `math shift' on input line 5.\n\n\
        Package hyperref Warning: Token not allowed in a PDF string (Unicode):\n\
        (hyperref)                removing `\\alpha' on input line 9.\n\
        Class mine Warning: File `x' not found (see\n\
        (mine)              the manual at line 3)\n\
        (mine)\n\
        (mine)              or ask on input line 11.\n\
        )\n\
        Package a Warning: first on input line 2.\n\
        (b)                another package's note on input line 7.\n\
        Package a Warning: second on input line 3.\n\
        LaTeX Warning: Reference `r' on page 1 undefined on input line 4.\n\
        Package a Warning: third.\n\
        Warning--empty year in k\n\
        --line 8 of file refs.bib\n\
        Package a Warning: last\n\
        (a)                part on input line 12.";
    let expected: Vec<(&str, Option<&str>, Option<i64>)> = vec![
        ("Package hyperref Warning: Token not allowed in a PDF string (Unicode): removing `math shift' on input line 5.", Some("a.tex"), Some(5)),
        ("Package hyperref Warning: Token not allowed in a PDF string (Unicode): removing `\\alpha' on input line 9.", Some("a.tex"), Some(9)),
        ("Class mine Warning: File `x' not found (see the manual at line 3) or ask on input line 11.", Some("a.tex"), Some(11)),
        ("Package a Warning: first on input line 2.", Some("main.tex"), Some(2)),
        ("Package a Warning: second on input line 3.", Some("main.tex"), Some(3)),
        ("LaTeX Warning: Reference `r' on page 1 undefined on input line 4.", Some("main.tex"), Some(4)),
        ("Package a Warning: third.", Some("main.tex"), None),
        ("Warning--empty year in k", Some("refs.bib"), Some(8)),
        ("Package a Warning: last part on input line 12.", Some("main.tex"), Some(12)),
    ];
    for chunk in [log.len(), 7] {
        let mut parser = BuildLogParser::new(Path::new("/work/project"));
        let mut issues = Vec::new();
        for bytes in log.as_bytes().chunks(chunk) {
            issues.extend(parser.consume_bytes(bytes, BuildLogChannel::StandardOutput));
        }
        issues.extend(parser.finish());
        let found: Vec<_> = issues.iter().map(|i| (i.message.as_str(), i.file.as_deref(), i.line)).collect();
        assert_eq!(found, expected);
    }
}

/// R6-62: live build skips unreadable subdirectories (e.g. `lost+found`) and
/// mirrors linked folder names so `\include{chapters/x}` can write aux files.
#[cfg(unix)]
#[test]
fn live_build_skips_unreadable_subdir_and_mirrors_linked_folder() {
    use std::os::unix::fs::PermissionsExt;
    let fixture = Fixture::live("main.tex");
    let unreadable = fixture.resolved("lost+found");
    std::fs::create_dir_all(&unreadable).unwrap();
    std::fs::set_permissions(&unreadable, std::fs::Permissions::from_mode(0o000)).unwrap();

    let external_chapters = fixture.root.join("_external_chapters");
    std::fs::create_dir_all(&external_chapters).unwrap();
    std::fs::write(external_chapters.join("x.tex"), "chapter x\n").unwrap();
    std::os::unix::fs::symlink(&external_chapters, fixture.resolved("chapters")).unwrap();

    let fake = Arc::new(FakeExecutor::with_pdf_path(
        vec![Behavior::Success {
            chunks: vec![],
            pdf: Some(b"%PDF-live".to_vec()),
        }],
        ".pitex-live/main/main.pdf",
    ));
    let orchestrator = BuildOrchestrator::new(FakeExecutorRef(fake));
    orchestrator
        .select(
            fixture.target.clone(),
            BuildPipeline::single_pass(BuildToolStage::Latexmk, EngineOptions::default()),
        )
        .unwrap();
    let outcome = orchestrator
        .build(BuildID::new("r6-62").unwrap(), EventRecorder::new().handler())
        .expect("live build must succeed beside unreadable folder and linked chapter dir");
    assert!(matches!(outcome.lifecycle, BuildLifecycle::Succeeded { .. }));
    assert!(fixture.resolved(".pitex-live/main/chapters").is_dir());

    std::fs::set_permissions(&unreadable, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// R6-92: a main file whose name starts with `-` is passed as `./-name.tex`
/// so pdflatex and latexmk do not parse it as an option flag.
#[test]
fn leading_hyphen_main_source_is_prefixed_with_dot_slash() {
    let fixture = Fixture::new(&[]);
    let root = fixture.root.clone();
    let source = "-report.tex";
    let pdf = "-report.pdf";
    std::fs::write(root.join(source), "\\documentclass{article}\n").unwrap();
    let target = BuildTarget::new(
        &root,
        source,
        pdf,
        [pdf.to_string()].into_iter().collect(),
        None,
    )
    .unwrap();
    let fake = Arc::new(FakeExecutor::with_pdf_path(
        vec![
            Behavior::Success { chunks: vec![], pdf: Some(b"%PDF-1".to_vec()) },
            Behavior::Success { chunks: vec![], pdf: Some(b"%PDF-2".to_vec()) },
        ],
        pdf,
    ));
    let orchestrator = BuildOrchestrator::new(FakeExecutorRef(Arc::clone(&fake)));
    orchestrator
        .select(
            target,
            BuildPipeline::Stages(vec![
                BuildStagePlan { tool: BuildToolStage::Pdflatex, options: EngineOptions::default() },
                BuildStagePlan { tool: BuildToolStage::Latexmk, options: EngineOptions::default() },
            ]),
        )
        .unwrap();
    orchestrator
        .build(BuildID::new("r6-92").unwrap(), EventRecorder::new().handler())
        .unwrap();
    let recorded = fake.state.lock().unwrap().requests.clone();
    assert_eq!(recorded.len(), 2);
    for request in &recorded {
        let BuildProcessCommand::Direct(plan) = &request.command else { panic!("expected direct plan") };
        assert_eq!(plan.arguments.last().map(String::as_str), Some("./-report.tex"));
    }
}

fn write_aged(path: &Path, content: &[u8], age_secs: u64) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(path, content).unwrap();
    let time = std::time::SystemTime::now() - std::time::Duration::from_secs(age_secs);
    std::fs::File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(time)
        .unwrap();
}

fn approved_custom(command: &str, wd: WorkingDirectoryPolicy) -> LoginShellCommandPlan {
    LoginShellCommandPlan::new(
        "/bin/sh",
        command,
        wd,
        EnvironmentPolicy::Inherit { overrides: Default::default() },
        ShellAuthority::new(
            ShellAuthoritySource::UserConfiguration,
            true,
            "Test-approved custom build",
        )
        .unwrap(),
    )
    .unwrap()
}

/// R14L-02: `has_newer_source` lexically standardizes and resolves recorder paths
/// before subtracting `OUTPUT` from `INPUT`, tracks multiple `PWD` lines over
/// raw OS bytes, maps remote device `PWD`/project-root prefixes into the local
/// mirror, and consults `$aux_dir` / `-auxdir=` for `.fls`.
#[test]
fn has_newer_source_handles_standardized_remote_multi_pwd_non_utf8_and_aux_dir() {
    let run_other_pdf = |root: &Path, source: &str, pdf: &str, cmd: &str, log: &str| {
        let target = BuildTarget::new(
            root,
            source,
            pdf,
            HashSet::from([pdf.to_string()]),
            None,
        )
        .unwrap();
        let fake = FakeExecutor::new(vec![Behavior::Success {
            chunks: vec![chunk(log, BuildLogChannel::StandardOutput)],
            pdf: None,
        }]);
        let orchestrator = BuildOrchestrator::new(FakeExecutorRef(Arc::new(fake)));
        orchestrator
            .select(target, BuildPipeline::Custom(approved_custom(cmd, WorkingDirectoryPolicy::ProjectRoot)))
            .unwrap();
        orchestrator.build(BuildID::new("r14l02").unwrap(), EventRecorder::new().handler())
    };

    // (a) Relative OUTPUT ../build/ch.aux cancels absolute INPUT /abs/build/ch.aux.
    {
        let fixture = Fixture::new(&[]);
        std::fs::create_dir_all(fixture.root.join("sub")).unwrap();
        std::fs::create_dir_all(fixture.root.join("build")).unwrap();
        write_aged(&fixture.root.join("sub/main.tex"), b"x", 100);
        write_aged(&fixture.root.join("sub/main.pdf"), b"%PDF-old", 50);
        write_aged(&fixture.root.join("paper.pdf"), b"%PDF-paper", 0);
        write_aged(&fixture.root.join("build/ch.aux"), b"rewritten", 10);
        let fls = format!(
            "PWD {}\nINPUT main.tex\nOUTPUT ../build/ch.aux\nINPUT {}\nOUTPUT main.pdf\n",
            fixture.root.join("sub").display(),
            fixture.root.join("build/ch.aux").display()
        );
        write_aged(&fixture.root.join("sub/main.fls"), fls.as_bytes(), 50);
        assert!(
            run_other_pdf(
                &fixture.root,
                "sub/main.tex",
                "sub/main.pdf",
                "make",
                "Output written on paper.pdf (1 page, 8 bytes).\n",
            )
            .is_ok(),
            "standardized OUTPUT/INPUT of the same aux file must cancel"
        );
    }

    // (b) SSH absolute INPUT under device PWD maps into local mirror.
    {
        let fixture = Fixture::new(&[]);
        write_aged(&fixture.root.join("main.tex"), b"x", 100);
        write_aged(&fixture.root.join("main.pdf"), b"%PDF-old", 50);
        write_aged(&fixture.root.join("paper.pdf"), b"%PDF-paper", 0);
        write_aged(&fixture.root.join("ch/a.tex"), b"edited", 10);
        let fls = "PWD /remote/proj\nINPUT /remote/proj/ch/a.tex\nOUTPUT /remote/proj/main.pdf\n";
        write_aged(&fixture.root.join("main.fls"), fls.as_bytes(), 50);
        assert!(
            run_other_pdf(
                &fixture.root,
                "main.tex",
                "main.pdf",
                "make",
                "Output written on paper.pdf (1 page, 8 bytes).\n",
            )
            .is_err(),
            "edited chapter referenced by remote device PWD must fail stale PDF"
        );
    }

    // (c) Nested SSH paper maps absolute sibling input via widened project root.
    {
        let fixture = Fixture::new(&[]);
        write_aged(&fixture.root.join("papers/main.tex"), b"x", 100);
        write_aged(&fixture.root.join("papers/main.pdf"), b"%PDF-old", 50);
        write_aged(&fixture.root.join("papers/other.pdf"), b"%PDF-other", 0);
        write_aged(&fixture.root.join("shared/macros.tex"), b"edited", 10);
        let fls = "PWD /srv/remote-proj/papers\nINPUT ./main.tex\nINPUT /srv/remote-proj/shared/macros.tex\nOUTPUT main.pdf\n";
        write_aged(&fixture.root.join("papers/main.fls"), fls.as_bytes(), 50);
        assert!(
            run_other_pdf(
                &fixture.root,
                "papers/main.tex",
                "papers/main.pdf",
                "make",
                "Output written on papers/other.pdf (1 page, 8 bytes).\n",
            )
            .is_err(),
            "edited remote sibling macro must fail stale nested PDF"
        );
    }

    // (d) Nested SSH paper built with remote PWD at project root (R14M-24).
    {
        let fixture = Fixture::new(&[]);
        write_aged(&fixture.root.join("papers/main.tex"), b"x", 100);
        write_aged(&fixture.root.join("papers/main.pdf"), b"%PDF-old", 50);
        write_aged(&fixture.root.join("papers/other.pdf"), b"%PDF-other", 0);
        write_aged(&fixture.root.join("shared/defs.tex"), b"edited", 10);
        let fls = "PWD /srv/remote-proj\nINPUT papers/main.tex\nINPUT shared/defs.tex\nOUTPUT papers/main.pdf\n";
        write_aged(&fixture.root.join("papers/main.fls"), fls.as_bytes(), 50);
        assert!(
            run_other_pdf(
                &fixture.root,
                "papers/main.tex",
                "papers/main.pdf",
                "make",
                "Output written on papers/other.pdf (1 page, 8 bytes).\n",
            )
            .is_err(),
            "remote project-root PWD must not double nested paths"
        );
    }

    // (e) Multiple PWD lines track active directory per line.
    {
        let fixture = Fixture::new(&[]);
        std::fs::create_dir_all(fixture.root.join("dir1")).unwrap();
        std::fs::create_dir_all(fixture.root.join("dir2")).unwrap();
        write_aged(&fixture.root.join("main.tex"), b"x", 100);
        write_aged(&fixture.root.join("main.pdf"), b"%PDF-old", 50);
        write_aged(&fixture.root.join("paper.pdf"), b"%PDF-paper", 0);
        write_aged(&fixture.root.join("dir2/ch.tex"), b"edited", 10);
        let fls = format!(
            "PWD {}\nINPUT main.tex\nPWD {}\nINPUT ch.tex\n",
            fixture.root.join("dir1").display(),
            fixture.root.join("dir2").display()
        );
        write_aged(&fixture.root.join("main.fls"), fls.as_bytes(), 50);
        assert!(
            run_other_pdf(
                &fixture.root,
                "main.tex",
                "main.pdf",
                "make",
                "Output written on paper.pdf (1 page, 8 bytes).\n",
            )
            .is_err(),
            "second PWD block input edit must be detected"
        );
    }

    // (f) Non-UTF-8 Unix path in .fls is preserved byte-for-byte.
    #[cfg(unix)]
    {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;
        let fixture = Fixture::new(&[]);
        write_aged(&fixture.root.join("main.tex"), b"x", 100);
        write_aged(&fixture.root.join("main.pdf"), b"%PDF-old", 50);
        write_aged(&fixture.root.join("paper.pdf"), b"%PDF-paper", 0);
        let bad = OsStr::from_bytes(b"chap_\xff.tex");
        if std::fs::write(fixture.root.join(bad), b"edited").is_ok() {
            let time = std::time::SystemTime::now() - std::time::Duration::from_secs(10);
            std::fs::File::options()
                .write(true)
                .open(fixture.root.join(bad))
                .unwrap()
                .set_modified(time)
                .unwrap();
            let mut fls = format!("PWD {}\nINPUT ", fixture.root.display()).into_bytes();
            fls.extend_from_slice(b"chap_\xff.tex\n");
            write_aged(&fixture.root.join("main.fls"), &fls, 50);
            assert!(
                run_other_pdf(
                    &fixture.root,
                    "main.tex",
                    "main.pdf",
                    "make",
                    "Output written on paper.pdf (1 page, 8 bytes).\n",
                )
                .is_err(),
                "non-UTF-8 input edit must be detected"
            );
        }
    }

    // (g) `$aux_dir = 'aux'` locates `aux/main.fls` instead of stale `main.fls`.
    {
        let fixture = Fixture::new(&[]);
        write_aged(&fixture.root.join(".latexmkrc"), b"$aux_dir = 'aux';\n", 100);
        write_aged(&fixture.root.join("main.tex"), b"x", 100);
        write_aged(&fixture.root.join("main.pdf"), b"%PDF-old", 50);
        write_aged(&fixture.root.join("paper.pdf"), b"%PDF-paper", 0);
        write_aged(&fixture.root.join("ch1.tex"), b"edited", 10);
        let aux_fls = format!("PWD {}\nINPUT main.tex\nINPUT ch1.tex\n", fixture.root.display());
        write_aged(&fixture.root.join("aux/main.fls"), aux_fls.as_bytes(), 50);
        assert!(
            run_other_pdf(
                &fixture.root,
                "main.tex",
                "main.pdf",
                "make",
                "Output written on paper.pdf (1 page, 8 bytes).\n",
            )
            .is_err(),
            "recorder inside $aux_dir must be consulted"
        );
    }

    // (h) Symlinked recorder PWD canonicalizes INPUT and OUTPUT identically (R14M-23).
    #[cfg(unix)]
    {
        let fixture = Fixture::new(&[]);
        let real = fixture.root.join("real");
        let link = fixture.root.join("link");
        std::fs::create_dir_all(&real).unwrap();
        std::os::unix::fs::symlink(&real, &link).unwrap();
        write_aged(&real.join("main.tex"), b"x", 100);
        write_aged(&real.join("main.pdf"), b"%PDF-old", 50);
        write_aged(&real.join("paper.pdf"), b"%PDF-paper", 0);
        write_aged(&real.join("main.aux"), b"gen", 10);
        let fls = format!(
            "PWD {}\nINPUT {}/main.aux\nOUTPUT ./main.aux\n",
            link.display(),
            link.display()
        );
        write_aged(&real.join("main.fls"), fls.as_bytes(), 50);
        assert!(
            run_other_pdf(
                &real,
                "main.tex",
                "main.pdf",
                "make",
                "Output written on paper.pdf (1 page, 8 bytes).\n",
            )
            .is_ok(),
            "symlinked recorder PWD must not cause false failure on generated aux"
        );
    }
}

/// R14L-03, R14M-04, and R14M-16: verify TeX job identity before trusting a
/// no-work PDF or touching `.fls`, never infer `is_known` from relative
/// `Changing directory` when `fixed == false`, and tokenize quoted words in
/// `LatexmkRun::working_directory`.
#[test]
fn build_orchestrator_verifies_job_identity_and_avoids_r14m04_and_r14m16() {
    // 1a: Unrelated `Nothing to do for 'supplement.tex'` must NOT touch `main.fls`.
    {
        let fixture = Fixture::new(&[]);
        write_aged(&fixture.root.join("main.tex"), b"\\documentclass{article}", 100);
        write_aged(&fixture.root.join("main.pdf"), b"%PDF-old-main", 50);
        write_aged(&fixture.root.join("main.fls"), b"PWD /tmp\nINPUT main.tex\nOUTPUT main.pdf\n", 100);
        write_aged(&fixture.root.join("supplement.pdf"), b"%PDF-supp", 60);
        let old_fls = std::fs::metadata(fixture.root.join("main.fls")).unwrap().modified().unwrap();
        let log = "Latexmk: Nothing to do for 'supplement.tex'.\nLatexmk: All targets (supplement.pdf) are up-to-date\n";
        let fake = FakeExecutor::new(vec![Behavior::Success {
            chunks: vec![chunk(log, BuildLogChannel::StandardOutput)],
            pdf: None,
        }]);
        let orch = BuildOrchestrator::new(FakeExecutorRef(Arc::new(fake)));
        orch.select(
            fixture.target.clone(),
            BuildPipeline::Custom(approved_custom("make", WorkingDirectoryPolicy::ProjectRoot)),
        )
        .unwrap();
        assert!(orch.build(BuildID::new("1a").unwrap(), EventRecorder::new().handler()).is_ok());
        let new_fls = std::fs::metadata(fixture.root.join("main.fls")).unwrap().modified().unwrap();
        assert_eq!(new_fls, old_fls, "unrelated supplement check must not touch main.fls");
    }

    // 1b: `(cd other && latexmk main.tex)` with edited main.tex fails and keeps main.fls untouched.
    {
        let fixture = Fixture::new(&[]);
        write_aged(&fixture.root.join("main.tex"), b"edited", 10);
        write_aged(&fixture.root.join("main.pdf"), b"%PDF-stale", 50);
        write_aged(&fixture.root.join("main.fls"), b"INPUT main.tex\n", 100);
        let old_fls = std::fs::metadata(fixture.root.join("main.fls")).unwrap().modified().unwrap();
        let log = "Latexmk: Nothing to do for 'main.tex'.\nLatexmk: All targets (main.pdf) are up-to-date\n";
        let fake = FakeExecutor::new(vec![Behavior::Success {
            chunks: vec![chunk(log, BuildLogChannel::StandardOutput)],
            pdf: None,
        }]);
        let orch = BuildOrchestrator::new(FakeExecutorRef(Arc::new(fake)));
        orch.select(
            fixture.target.clone(),
            BuildPipeline::Custom(approved_custom("(cd other && latexmk main.tex)", WorkingDirectoryPolicy::ProjectRoot)),
        )
        .unwrap();
        let err = orch.build(BuildID::new("1b").unwrap(), EventRecorder::new().handler()).unwrap_err();
        assert_eq!(
            err,
            BuildOrchestratorError::ProcessError("The build did not verify that main.pdf is up to date.".into())
        );
        let new_fls = std::fs::metadata(fixture.root.join("main.fls")).unwrap().modified().unwrap();
        assert_eq!(new_fls, old_fls);
    }

    // 1c: Custom `-auxdir=aux` must not touch leftover `main.fls` beside PDF.
    {
        let fixture = Fixture::new(&[]);
        write_aged(&fixture.root.join("main.tex"), b"body", 100);
        write_aged(&fixture.root.join("main.pdf"), b"%PDF-ok", 50);
        write_aged(&fixture.root.join("main.fls"), b"INPUT old.tex\n", 100);
        let old_fls = std::fs::metadata(fixture.root.join("main.fls")).unwrap().modified().unwrap();
        let log = "Latexmk: Nothing to do for 'main.tex'.\nLatexmk: All targets (main.pdf) are up-to-date\n";
        let fake = FakeExecutor::new(vec![Behavior::Success {
            chunks: vec![chunk(log, BuildLogChannel::StandardOutput)],
            pdf: None,
        }]);
        let orch = BuildOrchestrator::new(FakeExecutorRef(Arc::new(fake)));
        orch.select(
            fixture.target.clone(),
            BuildPipeline::Custom(approved_custom("latexmk -pdf -auxdir=aux main.tex", WorkingDirectoryPolicy::ProjectRoot)),
        )
        .unwrap();
        assert!(orch.build(BuildID::new("1c").unwrap(), EventRecorder::new().handler()).is_ok());
        let new_fls = std::fs::metadata(fixture.root.join("main.fls")).unwrap().modified().unwrap();
        assert_eq!(new_fls, old_fls, "-auxdir=aux must not touch leftover main.fls");
    }

    // 1d & 1e: Unfetched `other.pdf` and older `other.pdf` with edited `main.tex` must fail.
    for (label, write_other_pdf) in [("unfetched", false), ("older", true)] {
        let fixture = Fixture::new(&[]);
        write_aged(&fixture.root.join("main.tex"), b"edited", 10);
        write_aged(&fixture.root.join("main.pdf"), b"%PDF-stale", 50);
        if write_other_pdf {
            write_aged(&fixture.root.join("other.pdf"), b"%PDF-other", 100);
        }
        let log = "Latexmk: Nothing to do for 'other.tex'.\nLatexmk: All targets (other.pdf) are up-to-date\n";
        let fake = FakeExecutor::new(vec![Behavior::Success {
            chunks: vec![chunk(log, BuildLogChannel::StandardOutput)],
            pdf: None,
        }]);
        let orch = BuildOrchestrator::new(FakeExecutorRef(Arc::new(fake)));
        orch.select(
            fixture.target.clone(),
            BuildPipeline::Custom(approved_custom("make", WorkingDirectoryPolicy::ProjectRoot)),
        )
        .unwrap();
        assert!(
            orch.build(BuildID::new(label).unwrap(), EventRecorder::new().handler()).is_err(),
            "{label} other.pdf must fail when main.tex is newer than main.pdf"
        );
    }

    // 1f: `(cd other && latexmk main.tex)` must not read `sub/main.log`.
    {
        let fixture = Fixture::new(&[]);
        write_aged(&fixture.root.join("sub/main.tex"), b"hi\n", 100);
        write_aged(&fixture.root.join("sub/main.pdf"), b"%PDF-sub", 50);
        write_aged(
            &fixture.root.join("sub/main.log"),
            b"This is pdfTeX, Version 3.14\n(./main.tex\nLaTeX Warning: Wrong paper warning on input line 9.\n)\n",
            50,
        );
        write_aged(
            &fixture.root.join("sub/main.fdb_latexmk"),
            b"[\"pdflatex\"] 0\n  \"main.tex\" 0 3 abc \"\"\n  (generated)\n  \"main.log\"\n",
            50,
        );
        let target = BuildTarget::new(
            &fixture.root,
            "sub/main.tex",
            "sub/main.pdf",
            HashSet::from(["sub/main.pdf".to_string()]),
            None,
        )
        .unwrap();
        let log = "Latexmk: Nothing to do for 'main.tex'.\nLatexmk: All targets (main.pdf) are up-to-date\n";
        let fake = FakeExecutor::new(vec![Behavior::Success {
            chunks: vec![chunk(log, BuildLogChannel::StandardOutput)],
            pdf: None,
        }]);
        let orch = BuildOrchestrator::new(FakeExecutorRef(Arc::new(fake)));
        orch.select(
            target,
            BuildPipeline::Custom(approved_custom("(cd other && latexmk main.tex)", WorkingDirectoryPolicy::ProjectRoot)),
        )
        .unwrap();
        let outcome = orch.build(BuildID::new("1f").unwrap(), EventRecorder::new().handler()).unwrap();
        assert!(outcome.issues.is_empty(), "must not leak sub/main.log: {:?}", outcome.issues);
    }

    // R14M-04: relative `Latexmk: Changing directory to 'sub/'` from an unscoped
    // shell command must NOT flip `is_known = true`.
    {
        let fixture = Fixture::new(&[]);
        write_aged(&fixture.root.join("sub/main.tex"), b"edited", 10);
        write_aged(&fixture.root.join("sub/main.pdf"), b"%PDF-stale", 50);
        write_aged(&fixture.root.join("sub/main.fls"), b"INPUT main.tex\n", 100);
        let old_fls = std::fs::metadata(fixture.root.join("sub/main.fls")).unwrap().modified().unwrap();
        let target = BuildTarget::new(
            &fixture.root,
            "sub/main.tex",
            "sub/main.pdf",
            HashSet::from(["sub/main.pdf".to_string()]),
            None,
        )
        .unwrap();
        let log = "Latexmk: Changing directory to 'sub/'\nLatexmk: Nothing to do for 'main.tex'.\nLatexmk: All targets (main.pdf) are up-to-date\nLatexmk: Undoing directory change\n";
        let fake = FakeExecutor::new(vec![Behavior::Success {
            chunks: vec![chunk(log, BuildLogChannel::StandardOutput)],
            pdf: None,
        }]);
        let orch = BuildOrchestrator::new(FakeExecutorRef(Arc::new(fake)));
        orch.select(
            target,
            BuildPipeline::Custom(approved_custom(
                "(cd other && latexmk -pdf -cd sub/main.tex)",
                WorkingDirectoryPolicy::ProjectRoot,
            )),
        )
        .unwrap();
        let err = orch.build(BuildID::new("r14m04").unwrap(), EventRecorder::new().handler()).unwrap_err();
        assert_eq!(
            err,
            BuildOrchestratorError::ProcessError("The build did not verify that sub/main.pdf is up to date.".into())
        );
        let new_fls = std::fs::metadata(fixture.root.join("sub/main.fls")).unwrap().modified().unwrap();
        assert_eq!(new_fls, old_fls);
    }

    // R14M-16: quoted words like `-outdir='.pitex-live/main' 'main.tex'` and
    // `"main.tex"` keep the latexmk command scoped, succeed on no-op rebuilds
    // even after touching main.tex, and refresh the recorder mtime.
    for (id, cmd, out_rel, targets) in [
        ("r14m16-live", "latexmk -pdf -outdir='.pitex-live/main' 'main.tex'", ".pitex-live/main/main.pdf", ".pitex-live/main/main.pdf"),
        ("r14m16-dot", "latexmk -pdf -outdir='.' main.tex", "main.pdf", "main.pdf"),
        ("r14m16-dquote", "latexmk -pdf \"main.tex\"", "main.pdf", "main.pdf"),
    ] {
        let fixture = Fixture::new(&[]);
        write_aged(&fixture.root.join("main.tex"), b"re-saved same text", 10);
        write_aged(&fixture.root.join(out_rel), b"%PDF-current", 50);
        let fls_path = fixture.root.join(out_rel).with_extension("fls");
        write_aged(&fls_path, b"INPUT main.tex\n", 100);
        let old_fls = std::fs::metadata(&fls_path).unwrap().modified().unwrap();
        let target = BuildTarget::new(
            &fixture.root,
            "main.tex",
            out_rel,
            HashSet::from([out_rel.to_string()]),
            None,
        )
        .unwrap();
        let log = format!(
            "Latexmk: Nothing to do for 'main.tex'.\nLatexmk: All targets ({targets}) are up-to-date\n"
        );
        let fake = FakeExecutor::new(vec![Behavior::Success {
            chunks: vec![chunk(&log, BuildLogChannel::StandardOutput)],
            pdf: None,
        }]);
        let orch = BuildOrchestrator::new(FakeExecutorRef(Arc::new(fake)));
        orch.select(
            target,
            BuildPipeline::Custom(approved_custom(cmd, WorkingDirectoryPolicy::ProjectRoot)),
        )
        .unwrap();
        assert!(
            orch.build(BuildID::new(id).unwrap(), EventRecorder::new().handler()).is_ok(),
            "{id} ({cmd}) must stay scoped and accept verified no-op rebuild"
        );
        let new_fls = std::fs::metadata(&fls_path).unwrap().modified().unwrap();
        assert!(new_fls > old_fls, "{id} must refresh recorder mtime");
    }
}

/// R14L-10: unscoped shell runs keep earlier warnings across identical relative
/// transcript names, `latexmk` passes still supersede, and `BuildPipeline::Custom`
/// honors `command.working_directory`.
#[test]
fn log_parser_superseding_and_custom_working_directory() {
    let fixture = Fixture::new(&[]);
    let first = "This is pdfTeX, Version 3.14\n(./main.tex\nLaTeX Warning: Missing reference on input line 7.\n)\nTranscript written on main.log.\n";
    let second = "This is pdfTeX, Version 3.14\n(./main.tex)\nTranscript written on main.log.\n";

    // Two shell runs in different folders keep pass-1 warnings.
    let fake = FakeExecutor::new(vec![Behavior::Success {
        chunks: vec![
            chunk(first, BuildLogChannel::StandardOutput),
            chunk(second, BuildLogChannel::StandardOutput),
        ],
        pdf: Some(b"%PDF-new".to_vec()),
    }]);
    let orch = BuildOrchestrator::new(FakeExecutorRef(Arc::new(fake)));
    orch.select(
        fixture.target.clone(),
        BuildPipeline::Custom(approved_custom(
            "(cd a && pdflatex main); (cd b && pdflatex main)",
            WorkingDirectoryPolicy::ProjectRoot,
        )),
    )
    .unwrap();
    let outcome = orch.build(BuildID::new("r14l10a").unwrap(), EventRecorder::new().handler()).unwrap();
    assert_eq!(outcome.issues.iter().map(|i| i.line).collect::<Vec<_>>(), vec![Some(7)]);

    // Direct `BuildLogParser::new` does not supersede relative transcripts,
    // while `Run number N of rule '...'` inside latexmk does.
    let mut unscoped = BuildLogParser::new(&fixture.root);
    let mut warnings = unscoped.consume(first, BuildLogChannel::StandardOutput);
    warnings.extend(unscoped.consume(second, BuildLogChannel::StandardOutput));
    warnings.extend(unscoped.finish());
    assert_eq!(warnings.iter().map(|i| i.line).collect::<Vec<_>>(), vec![Some(7)]);
    assert!(unscoped.take_superseded().is_empty());

    let mut latexmk_parser = BuildLogParser::new(&fixture.root);
    let log = format!(
        "Latexmk: This is Latexmk\nRun number 1 of rule 'pdflatex'\n{first}Run number 2 of rule 'pdflatex'\n{second}"
    );
    let mut issues = latexmk_parser.consume(&log, BuildLogChannel::StandardOutput);
    issues.extend(latexmk_parser.finish());
    let expected: HashSet<u64> = issues.iter().map(|i| i.sequence).collect();
    assert_eq!(latexmk_parser.take_superseded(), expected);

    // Custom command with Explicit("sub") resolves `./chapter.tex:4:` under `sub/`.
    write_aged(&fixture.root.join("sub/chapter.tex"), b"x", 10);
    let fake2 = FakeExecutor::new(vec![Behavior::Success {
        chunks: vec![chunk("./chapter.tex:4: Undefined control sequence.\n", BuildLogChannel::StandardOutput)],
        pdf: Some(b"%PDF-new".to_vec()),
    }]);
    let orch2 = BuildOrchestrator::new(FakeExecutorRef(Arc::new(fake2)));
    orch2
        .select(
            fixture.target.clone(),
            BuildPipeline::Custom(approved_custom(
                "pdflatex chapter.tex",
                WorkingDirectoryPolicy::Explicit("sub".into()),
            )),
        )
        .unwrap();
    let outcome2 = orch2.build(BuildID::new("r14l10b").unwrap(), EventRecorder::new().handler()).unwrap();
    assert_eq!(
        outcome2.issues.first().and_then(|i| i.file.as_deref()),
        Some("sub/chapter.tex")
    );
}

/// R14L-12: stdout and stderr keep separate `output_scan_line` and `log_tail`
/// buffers so interleaved stderr never breaks output-path or no-pages detection.
#[test]
fn interleaved_stdout_and_stderr_do_not_corrupt_output_scanning() {
    // Interleaved stderr mid-line during `Output written on other.pdf`.
    {
        let fixture = Fixture::new(&[]);
        write_aged(&fixture.root.join("main.tex"), b"edited", 10);
        write_aged(&fixture.root.join("main.pdf"), b"%PDF-stale", 50);
        write_aged(&fixture.root.join("other.pdf"), b"%PDF-other", 0);
        let fake = FakeExecutor::new(vec![Behavior::Success {
            chunks: vec![
                chunk("Output written on ", BuildLogChannel::StandardOutput),
                chunk("stderr note\n", BuildLogChannel::StandardError),
                chunk("other.pdf (1 page, 8 bytes).\n", BuildLogChannel::StandardOutput),
            ],
            pdf: None,
        }]);
        let orch = BuildOrchestrator::new(FakeExecutorRef(Arc::new(fake)));
        orch.select(
            fixture.target.clone(),
            BuildPipeline::Custom(approved_custom("make", WorkingDirectoryPolicy::ProjectRoot)),
        )
        .unwrap();
        assert!(
            orch.build(BuildID::new("r14l12a").unwrap(), EventRecorder::new().handler()).is_err(),
            "interleaved stderr must not hide Output written on other.pdf"
        );
    }

    // Interleaved stderr mid-line during `No pages of output.` (without trailing newline).
    {
        let fixture = Fixture::new(&[]);
        write_aged(&fixture.root.join("main.pdf"), b"%PDF-old", 50);
        let fake = FakeExecutor::new(vec![Behavior::Success {
            chunks: vec![
                chunk("No pages ", BuildLogChannel::StandardOutput),
                chunk("warning on stderr", BuildLogChannel::StandardError),
                chunk("of output.", BuildLogChannel::StandardOutput),
            ],
            pdf: None,
        }]);
        let orch = BuildOrchestrator::new(FakeExecutorRef(Arc::new(fake)));
        orch.select(
            fixture.target.clone(),
            BuildPipeline::single_pass(BuildToolStage::Pdflatex, EngineOptions::default()),
        )
        .unwrap();
        assert_eq!(
            orch.build(BuildID::new("r14l12b").unwrap(), EventRecorder::new().handler()).unwrap_err(),
            BuildOrchestratorError::MissingPDF
        );
    }
}

/// R14L-13: a leading UTF-8 BOM on line 1 must not prevent magic-comment parsing.
#[test]
fn utf8_bom_does_not_break_tex_magic_comments() {
    let source = "\u{FEFF}% !TEX program = xelatex\n% !BIB program = biber\n% !TEX options = --shell-escape\n\\documentclass{article}\n";
    for magic in [TeXMagicComments::parse(source), TeXMagicComments::parse_header(source)] {
        assert_eq!(magic.engine, Some(BuildToolStage::LatexmkXeLaTeX));
        assert_eq!(magic.bib_program.as_deref(), Some("biber"));
        assert!(magic.shell_escape);
    }
}

/// R15L-08: reject `latexmk -e` / `-usepretex` in fixed working directory
/// detection, and supersede resolved pass-1 warnings for standard non-latexmk
/// TeX tool chains like `pdflatex && bibtex && pdflatex`.
#[test]
fn r15l08_rejects_latexmk_code_flags_and_supersedes_fixed_tool_chains() {
    for cmd in [
        "latexmk -e 'chdir(\"other\")' main.tex",
        "latexmk --e=1 main.tex",
        "latexmk -usepretex='\\def\\x{}' main.tex",
        "latexmk --usepretex main.tex",
    ] {
        let fixture = Fixture::new(&[]);
        write_aged(&fixture.root.join("main.tex"), b"edited", 10);
        write_aged(&fixture.root.join("main.pdf"), b"%PDF-stale", 50);
        write_aged(&fixture.root.join("main.fls"), b"INPUT main.tex\n", 100);
        let old_fls = std::fs::metadata(fixture.root.join("main.fls")).unwrap().modified().unwrap();
        let log = "Latexmk: Nothing to do for 'main.tex'.\nLatexmk: All targets (main.pdf) are up-to-date\n";
        let fake = FakeExecutor::new(vec![Behavior::Success {
            chunks: vec![chunk(log, BuildLogChannel::StandardOutput)],
            pdf: None,
        }]);
        let orch = BuildOrchestrator::new(FakeExecutorRef(Arc::new(fake)));
        orch.select(
            fixture.target.clone(),
            BuildPipeline::Custom(approved_custom(cmd, WorkingDirectoryPolicy::ProjectRoot)),
        )
        .unwrap();
        let err = orch.build(BuildID::new("r15l08-flag").unwrap(), EventRecorder::new().handler()).unwrap_err();
        assert_eq!(
            err,
            BuildOrchestratorError::ProcessError("The build did not verify that main.pdf is up to date.".into()),
            "{cmd}"
        );
        let new_fls = std::fs::metadata(fixture.root.join("main.fls")).unwrap().modified().unwrap();
        assert_eq!(new_fls, old_fls, "{cmd} must not touch main.fls");
    }

    // Standard `pdflatex && bibtex && pdflatex` chain must supersede pass-1 warnings.
    {
        let fixture = Fixture::new(&[]);
        let log = concat!(
            "This is pdfTeX, Version 3.141592653 (TeX Live 2023)\n",
            "(./main.tex\n",
            "LaTeX Warning: Citation `ref1' on page 1 undefined on input line 3.\n",
            "Output written on main.pdf (1 page, 100 bytes).\n",
            "Transcript written on main.log.\n",
            "This is BibTeX, Version 0.99d\n",
            "This is pdfTeX, Version 3.141592653 (TeX Live 2023)\n",
            "(./main.tex\n",
            "Output written on main.pdf (1 page, 100 bytes).\n",
            "Transcript written on main.log.\n",
        );
        let fake = FakeExecutor::new(vec![Behavior::Success {
            chunks: vec![chunk(log, BuildLogChannel::StandardOutput)],
            pdf: Some(b"%PDF-1.7\n".to_vec()),
        }]);
        let orch = BuildOrchestrator::new(FakeExecutorRef(Arc::new(fake)));
        orch.select(
            fixture.target.clone(),
            BuildPipeline::Custom(approved_custom(
                "pdflatex main.tex && bibtex main && pdflatex main.tex",
                WorkingDirectoryPolicy::ProjectRoot,
            )),
        )
        .unwrap();
        let outcome = orch.build(BuildID::new("r15l08-chain").unwrap(), EventRecorder::new().handler()).unwrap();
        assert!(outcome.issues.is_empty(), "resolved pass-1 warning should be superseded: {:?}", outcome.issues);
    }
}

/// R15L-10: non-assignment `$aux_dir` expressions in `.latexmkrc` must not
/// break recorder lookup and hide edited inputs.
#[test]
fn r15l10_ignores_non_assignment_aux_dir_in_latexmkrc() {
    for rc in [
        "if ($aux_dir) { $pdf_mode = 1; }\n",
        "if ($aux_dir == 1) { $pdf_mode = 1; }\n",
        "if ($aux_dir =~ /aux/) { $pdf_mode = 1; }\n",
    ] {
        let fixture = Fixture::new(&[]);
        std::fs::write(fixture.root.join(".latexmkrc"), rc).unwrap();
        write_aged(&fixture.root.join("main.tex"), b"\\input{ch1}", 100);
        write_aged(&fixture.root.join("ch1.tex"), b"edited", 10);
        write_aged(&fixture.root.join("main.pdf"), b"%PDF-stale", 50);
        write_aged(&fixture.root.join("main.fls"), b"PWD .\nINPUT main.tex\nINPUT ch1.tex\nOUTPUT main.pdf\n", 100);
        let log = "Output written on other.pdf (1 page, 100 bytes).\n";
        let fake = FakeExecutor::new(vec![Behavior::Success {
            chunks: vec![chunk(log, BuildLogChannel::StandardOutput)],
            pdf: None,
        }]);
        let orch = BuildOrchestrator::new(FakeExecutorRef(Arc::new(fake)));
        orch.select(
            fixture.target.clone(),
            BuildPipeline::Custom(approved_custom("make", WorkingDirectoryPolicy::ProjectRoot)),
        )
        .unwrap();
        assert!(
            orch.build(BuildID::new("r15l10-rc").unwrap(), EventRecorder::new().handler()).is_err(),
            "stale main.pdf must fail with .latexmkrc: {rc:?}"
        );
    }
}

/// R15L-17: a second `Latexmk: This is Latexmk` banner resets `LogDirectory`
/// after an aborted `latexmk -cd`.
#[test]
fn r15l17_second_latexmk_banner_resets_aborted_cd_directory() {
    let fixture = Fixture::new(&[]);
    let mut parser = BuildLogParser::with_base_directory(&fixture.root, &fixture.root);
    let log = concat!(
        "Latexmk: This is Latexmk, John Collins, 7 Jan. 2023.\n",
        "Latexmk: Changing directory to 'papers/'\n",
        "Latexmk: This is Latexmk, John Collins, 7 Jan. 2023.\n",
        "./main.tex:12: Undefined control sequence.\n",
    );
    let issues = parser.consume(log, BuildLogChannel::StandardOutput);
    assert_eq!(issues.len(), 1);
    assert_eq!(issues[0].file.as_deref(), Some("main.tex"));
}

/// R15W-24: admit literal backslash separators for known Windows shells
/// (`cmd.exe`, `pwsh.exe`) while keeping POSIX shells conservative.
#[test]
fn r15w24_windows_shell_accepts_literal_backslash_paths() {
    let run_case = |shell: &str, cmd: &str| {
        let fixture = Fixture::new(&[]);
        write_aged(&fixture.root.join("main.tex"), b"edited", 10);
        write_aged(&fixture.root.join("main.pdf"), b"%PDF-ok", 50);
        write_aged(&fixture.root.join("main.fls"), b"INPUT main.tex\nOUTPUT main.pdf\n", 100);
        let log = "Latexmk: Nothing to do for 'main.tex'.\nLatexmk: All targets (main.pdf) are up-to-date\n";
        let fake = FakeExecutor::new(vec![Behavior::Success {
            chunks: vec![chunk(log, BuildLogChannel::StandardOutput)],
            pdf: None,
        }]);
        let plan = LoginShellCommandPlan::new(
            shell,
            cmd,
            WorkingDirectoryPolicy::ProjectRoot,
            EnvironmentPolicy::Inherit { overrides: Default::default() },
            ShellAuthority::new(ShellAuthoritySource::UserConfiguration, true, "Test").unwrap(),
        )
        .unwrap();
        let orch = BuildOrchestrator::new(FakeExecutorRef(Arc::new(fake)));
        orch.select(fixture.target.clone(), BuildPipeline::Custom(plan)).unwrap();
        orch.build(BuildID::new("r15w24").unwrap(), EventRecorder::new().handler())
    };

    assert!(run_case("cmd.exe", r"latexmk -pdf .\main.tex").is_ok());
    assert!(run_case("pwsh.exe", r#"latexmk -pdf ".\main.tex""#).is_ok());
    assert!(run_case("/bin/sh", r"latexmk -pdf .\main.tex").is_err());
    assert!(run_case("cmd.exe", r#"latexmk -pdf "main\"tex""#).is_err());
    assert!(run_case("cmd.exe", r#"latexmk -pdf "%TEMP%\main.tex""#).is_err());
}
