//! Port of the `WorkspaceModel` extension in
//! `Mac/Sources/Features/GitIntegrationView.swift` — git subprocess calls
//! for the Git Integration pane. Every invocation runs on a worker thread
//! and reports back through `WorkspaceMessage`; `app_ui.rs` applies them.
//!
//! `GitRunner` is the single choke point deciding whether a command runs
//! locally or on the device: while a remote workspace is open every call
//! lands over SSH through `RemoteSync.run_git` (the login-shell runner),
//! queued with file saves and downloads, using explicitly saved remote
//! files. Worktree-changing Git operations pull device-side changes into
//! the mirror afterward; index/ref-only operations just refresh Git. Local
//! projects take `local_git_output` byte for byte.

use crate::app_ui::AppState;
use crate::model::{GitDiff, GitDiffSource, GitRefresh, WorkspaceMessage, WorkspaceModel};
use crate::settings::SettingsStore;
use crate::workspace_tree::RemoveDirOnDrop;
use build_core::equation_exact::ExactEquationEngine;
use git_core::{self, GitChange, GitChangeKind, GitCommitFile};
use std::path::{Path, PathBuf};
use std::io::Read;
use std::process::{Command, Stdio};
use std::sync::mpsc::Sender;
use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;
use std::collections::VecDeque;

/// Identifies the mounted workspace, including the particular SSH sync
/// instance. Closing and reopening the same path starts a new generation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitWorkspaceContext {
    project: Option<PathBuf>,
    remote: Option<usize>,
    generation: u64,
}

#[derive(Default)]
pub(crate) struct GitCache {
    context: Option<GitWorkspaceContext>,
    root: String,
    status: Option<Arc<git_core::GitStatus>>,
    commit_state: Option<git_core::CommitGuardState>,
    refs: Option<String>,
    branch: String,
    min_valid_request: u64,
    diffs: VecDeque<((String, Option<String>), Arc<git_core::GitDiffContent>)>,
    diff_bytes: usize,
}

/// Associates each live `Arc<GitStatus>` snapshot produced by `collect_git_for_request`
/// with the exact `CommitGuardState` captured at that moment so Commit verifies
/// the state the user actually reviewed (even across separate caches or in-flight polls).
static COMMIT_GUARD_STATES: std::sync::OnceLock<
    Mutex<Vec<(std::sync::Weak<git_core::GitStatus>, git_core::CommitGuardState)>>,
> = std::sync::OnceLock::new();

fn commit_guard_registry(
) -> &'static Mutex<Vec<(std::sync::Weak<git_core::GitStatus>, git_core::CommitGuardState)>> {
    COMMIT_GUARD_STATES.get_or_init(|| Mutex::new(Vec::new()))
}

fn remember_commit_guard_state(
    status: &Arc<git_core::GitStatus>,
    state: git_core::CommitGuardState,
) {
    let mut entries = commit_guard_registry().lock().unwrap();
    entries.retain(|(weak, _)| weak.strong_count() > 0);
    if let Some((_, existing)) = entries
        .iter_mut()
        .find(|(weak, _)| weak.upgrade().is_some_and(|live| Arc::ptr_eq(&live, status)))
    {
        *existing = state;
    } else {
        entries.push((Arc::downgrade(status), state));
    }
}

fn lookup_commit_guard_state(
    status: &Arc<git_core::GitStatus>,
) -> Option<git_core::CommitGuardState> {
    let entries = commit_guard_registry().lock().unwrap();
    entries
        .iter()
        .find(|(weak, _)| weak.upgrade().is_some_and(|live| Arc::ptr_eq(&live, status)))
        .map(|(_, state)| state.clone())
}

impl GitCache {
    const DIFF_BUDGET: usize = 16 * 1024 * 1024;

    fn select(&mut self, context: &GitWorkspaceContext, root: &str) {
        if self.context.as_ref() != Some(context) || self.root != root {
            *self = Self {
                context: Some(context.clone()),
                root: root.into(),
                min_valid_request: self.min_valid_request,
                ..Self::default()
            };
        }
    }

    fn remember_diff(&mut self, key: (String, Option<String>), content: Arc<git_core::GitDiffContent>) {
        // This is a 16 MiB estimated allocation budget for cached
        // payloads, not a hard resident-memory cap; active UI payloads
        // and allocator bookkeeping are outside the cache's ownership.
        let bytes = Self::diff_cost(&key, &content);
        if bytes > Self::DIFF_BUDGET { return; }
        while self.diff_bytes.saturating_add(bytes) > Self::DIFF_BUDGET || self.diffs.len() >= 16 {
            if let Some((old_key, old)) = self.diffs.pop_front() {
                self.diff_bytes = self.diff_bytes.saturating_sub(Self::diff_cost(&old_key, &old));
            } else { break; }
        }
        self.diff_bytes += bytes;
        self.diffs.push_back((key, content));
    }

    fn diff_cost(key: &(String, Option<String>), content: &git_core::GitDiffContent) -> usize {
        content.estimated_bytes.saturating_add(key.0.capacity())
            .saturating_add(key.1.as_ref().map_or(0, String::capacity))
            .saturating_add(std::mem::size_of::<((String, Option<String>), Arc<git_core::GitDiffContent>)>())
    }
}

/// Raw subprocess result — `run_codes` turns it into the Ok/Err shape
/// the pane's callers expect. `stdout` stays bytes so status names reach
/// `parse_status` undecoded.
struct GitOutput {
    code: i32,
    stdout: Vec<u8>,
    stderr: String,
}

impl GitOutput {
    fn text(self) -> String {
        String::from_utf8(self.stdout)
            .unwrap_or_else(|error| String::from_utf8_lossy(error.as_bytes()).into_owned())
    }

    fn error_text(&self) -> String {
        let stderr = self.stderr.trim();
        if stderr.is_empty() {
            String::from_utf8_lossy(&self.stdout).trim().to_string()
        } else {
            stderr.to_string()
        }
    }
}

/// `run_git` with an explicit set of success exit codes — `git diff
/// --no-index` exits 1 when the compared files differ, which is not an
/// error for the untracked-file diff. The local-primitive choke point
/// stays exercised by the unit tests.
#[cfg(test)]
pub(crate) fn run_git_codes<I, S>(dir: &Path, args: I, ok: &[i32]) -> Result<String, String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let args: Vec<String> = args
        .into_iter()
        .map(|a| a.as_ref().to_string())
        .collect();
    match local_git_output(dir, &args) {
        Err(e) => Err(e),
        Ok(output) if ok.contains(&output.code) => Ok(output.text()),
        Ok(output) => Err(output.error_text()),
    }
}

/// `git args` in `dir` that cannot wait on a terminal: git prompts no one
/// there. On Unix it runs in a session of its own, so neither git nor ssh
/// has a terminal to ask on, as when Pitex starts from the desktop. On
/// Windows the hidden console is one, and Windows' own ssh.exe would wait on
/// it for good: `ssh_prompt_environment` sends its questions elsewhere. A
/// missing credential fails at once; askpass programs, credential helpers
/// and the user's ssh command still work.
fn local_git_command(dir: &Path, args: &[String]) -> Command {
    let mut command = Command::new("git");
    command.args(args).current_dir(dir).stdin(Stdio::null()).env("GIT_TERMINAL_PROMPT", "0");
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // SAFETY: setsid is async-signal-safe, and a forked child is never a
        // process group leader, so it cannot fail.
        unsafe {
            command.pre_exec(|| {
                libc::setsid();
                Ok(())
            });
        }
    }
    // The pane polls every few seconds — no console window per call.
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        command.envs(ssh_prompt_environment(std::env::var_os("SSH_ASKPASS"), std::env::current_exe().ok()));
    }
    command
}

/// R12W-09: makes ssh ask through the user's askpass program and never on the
/// console. Without one, the bundled preview helper stands in: it takes only
/// options, so it refuses every question at once and shows no window.
#[cfg(any(windows, test))]
fn ssh_prompt_environment(
    askpass: Option<std::ffi::OsString>,
    pitex: Option<PathBuf>,
) -> Vec<(&'static str, std::ffi::OsString)> {
    let refuses = || pitex.map(|exe| exe.with_file_name("pitex-preview.exe").into_os_string());
    let mut environment = vec![("SSH_ASKPASS_REQUIRE", "force".into())];
    environment.extend(askpass.filter(|program| !program.is_empty()).or_else(refuses).map(|program| ("SSH_ASKPASS", program)));
    environment
}

fn local_git_output(dir: &Path, args: &[String]) -> Result<GitOutput, String> {
    git_output(local_git_command(dir, args))
}

fn git_output(mut command: Command) -> Result<GitOutput, String> {
    let output = command.output().map_err(|e| e.to_string())?;
    Ok(GitOutput {
        code: output.status.code().unwrap_or(-1),
        stdout: output.stdout,
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    })
}

/// Live `git status` can print one line per file. Stop reading, kill the
/// child, and surface an error instead of parsing a partial `-z` stream
/// into millions of changes. Four mebibytes is far above a real project
/// and far below a Downloads-sized listing.
const MAX_STATUS_STDOUT: usize = 4 * 1024 * 1024;

/// The 4 s pane timer refreshes an SSH project on every eighth tick (32 s):
/// a remote read holds the sync lock that saves wait on. Saves, disk
/// changes, Git operations and showing the pane still refresh at once.
const REMOTE_GIT_POLL_TICKS: u32 = 8;

pub(crate) fn git_poll_due(remote: bool, tick: u32) -> bool {
    !remote || tick % REMOTE_GIT_POLL_TICKS == 0
}

fn status_too_large() -> String {
    "This Git repository has too many changes to list.".into()
}

fn local_git_output_capped(dir: &Path, args: &[String], limit: usize) -> Result<GitOutput, String> {
    let mut command = local_git_command(dir, args);
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = command.spawn().map_err(|e| e.to_string())?;
    let mut stdout = child
        .stdout
        .take()
        .ok_or_else(|| "git produced no output".to_string())?;
    let stderr_pipe = child.stderr.take();
    let stderr_thread = std::thread::spawn(move || {
        let mut err = Vec::new();
        if let Some(mut pipe) = stderr_pipe {
            let _ = Read::read_to_end(&mut pipe, &mut err);
        }
        err
    });
    let mut buf = Vec::new();
    let mut tmp = [0u8; 32 * 1024];
    let mut too_big = false;
    loop {
        match stdout.read(&mut tmp) {
            Ok(0) => break,
            Ok(n) => {
                if buf.len().saturating_add(n) > limit {
                    too_big = true;
                    break;
                }
                buf.extend_from_slice(&tmp[..n]);
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => {
                drop(stdout);
                let _ = child.kill();
                let _ = child.wait();
                let _ = stderr_thread.join();
                return Err(e.to_string());
            }
        }
    }
    drop(stdout);
    if too_big {
        let _ = child.kill();
        let _ = child.wait();
        let _ = stderr_thread.join();
        return Err(status_too_large());
    }
    let status = child.wait().map_err(|e| e.to_string())?;
    let stderr = stderr_thread.join().unwrap_or_default();
    Ok(GitOutput {
        code: status.code().unwrap_or(-1),
        stdout: buf,
        stderr: String::from_utf8_lossy(&stderr).into_owned(),
    })
}

#[cfg(test)]
pub(crate) fn run_git<I, S>(dir: &Path, args: I) -> Result<String, String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    run_git_codes(dir, args, &[0])
}

impl From<remote_core::SshCommandResult> for GitOutput {
    fn from(result: remote_core::SshCommandResult) -> Self {
        Self {
            code: result.status,
            stderr: result.stderr_text(),
            stdout: result.standard_output,
        }
    }
}

/// Where git commands run — the macOS `GitRunner.run(in:remote:)` choke
/// point. `Local` spawns `git`; `Remote` sends it to the device through
/// `SshClient::run_git` while an SSH workspace is open.
#[derive(Clone)]
enum GitRunner {
    Local,
    Remote(Arc<remote_core::RemoteSync>),
    #[cfg(test)]
    CountingLocal(Arc<Mutex<Vec<Vec<String>>>>),
}

impl GitRunner {
    fn for_workspace(remote: Option<&crate::remote::RemoteWorkspace>) -> Self {
        match remote {
            Some(remote) => Self::Remote(remote.sync.clone()),
            None => Self::Local,
        }
    }

    fn is_remote(&self) -> bool {
        matches!(self, Self::Remote(_))
    }

    /// `dir` expressed in the runner's own space: a local/mirror path
    /// maps to its device counterpart for `Remote` and passes through
    /// for `Local`.
    fn project_dir(&self, dir: &Path) -> String {
        match self {
            Self::Remote(sync) => sync
                .remote_path(dir)
                .unwrap_or_else(|| dir.to_string_lossy().into_owned()),
            Self::Local => dir.to_string_lossy().into_owned(),
            #[cfg(test)]
            Self::CountingLocal(_) => dir.to_string_lossy().into_owned(),
        }
    }

    /// `git args` in `dir` — `dir` already in the runner's space: a
    /// filesystem path for `Local`, a device path for `Remote`
    /// (`status.root` comes back from `rev-parse --show-toplevel` *on
    /// the device*). `Err` is a transport failure — a non-zero git exit
    /// lands in `GitOutput.code`.
    fn output(&self, dir: &str, args: &[String]) -> Result<GitOutput, String> {
        match self {
            Self::Local => local_git_output(Path::new(dir), args),
            #[cfg(test)]
            Self::CountingLocal(calls) => {
                calls.lock().unwrap().push(args.to_vec());
                local_git_output(Path::new(dir), args)
            }
            Self::Remote(sync) => sync.run_git(dir, args).map(GitOutput::from).map_err(|error| error.to_string()),
        }
    }

    /// rev-parse in `project_root`, then status and show-ref in the root it
    /// found; `None` after a failed rev-parse. `Remote` sends all frames
    /// (including commit-guard state and fingerprints) in one ssh call, which
    /// on Windows (no ControlMaster) is one handshake. Local status stops at
    /// `MAX_STATUS_STDOUT` and kills git; a remote status that is already
    /// buffered is refused at the same size.
    fn read_repository(&self, project_root: &Path) -> Result<RepositoryRead, String> {
        if let Self::Remote(sync) = self {
            let alias = concat!(
                "alias.pitex-read-repo=!f() { ",
                "d=$(mktemp -d) || exit 127; trap 'rm -rf -- \"$d\"' 0; ",
                "run() { \"$@\" >\"$d/o\" 2>\"$d/e\"; c=$?; printf '%s %s %s\\n' \"$c\" $(wc -c <\"$d/o\") $(wc -c <\"$d/e\"); cat -- \"$d/o\" \"$d/e\"; }; ",
                "cs() { ( cd -- \"$1\" || exit 1; sym=$(git symbolic-ref -q HEAD 2>/dev/null || true); printf 'SYM=%s\\n' \"$sym\"; h=$(git rev-parse -q --verify \"${sym:-HEAD}^{commit}\" 2>/dev/null || true); printf 'HEAD=%s\\n' \"$h\"; mhp=$(git rev-parse --git-path MERGE_HEAD 2>/dev/null || true); if [ -n \"$mhp\" ] && [ -f \"$mhp\" ]; then mh=''; while IFS= read -r l || [ -n \"$l\" ]; do l=$(printf '%s' \"$l\" | tr -d ' \\t\\r' | tr '[:upper:]' '[:lower:]'); [ -n \"$l\" ] && mh=\"${mh:+$mh,}$l\"; done <\"$mhp\"; else mh=$(git rev-parse -q --verify MERGE_HEAD 2>/dev/null || true); fi; printf 'MERGE_HEAD=%s\\n' \"$mh\"; for ref in CHERRY_PICK_HEAD REVERT_HEAD; do o=$(git rev-parse -q --verify \"$ref\" 2>/dev/null || true); printf '%s=%s\\n' \"$ref\" \"$o\"; done; ); }; ",
                "st() { cd -- \"$1\" || return 3; git diff --cached --name-only -z >\"$2/st\" || return 4; if [ -s \"$2/st\" ]; then xargs -0 git --literal-pathspecs ls-files --stage -z -- <\"$2/st\"; fi; }; ",
                "wt() { cd -- \"$1\" || return 3; git diff --no-renames --name-only --diff-filter=AMT -z >\"$2/wt\" || return 4; if [ -s \"$2/wt\" ]; then xargs -0 sh -c 'for p in \"$@\"; do if [ -L \"$p\" ]; then t=$(readlink -- \"$p\" 2>/dev/null) || exit 4; printf \"%s\\0L:%s\\0\" \"$p\" \"$t\"; elif [ -f \"$p\" ]; then if [ -x \"$p\" ]; then m=755; else m=644; fi; h=$(git hash-object --no-filters -- \"$p\") || exit 5; printf \"%s\\0F:%s:%s\\0\" \"$p\" \"$m\" \"$h\"; elif [ -d \"$p\" ]; then if [ -e \"$p/.git\" ]; then g=$(git -C \"$p\" rev-parse -q --verify HEAD 2>/dev/null || true); if [ -n \"$g\" ]; then printf \"%s\\0D:%s\\0\" \"$p\" \"$g\"; else printf \"%s\\0D\\0\" \"$p\"; fi; else printf \"%s\\0D\\0\" \"$p\"; fi; elif [ -e \"$p\" ]; then printf \"%s\\0S\\0\" \"$p\"; else exit 6; fi; done' _ <\"$2/wt\"; fi; }; ",
                "run env LC_ALL=C git rev-parse --show-toplevel; [ \"$c\" = 0 ] || exit 0; ",
                "r=$(cat -- \"$d/o\"); ",
                "run git -C \"$r\" --no-optional-locks status --porcelain=v1 -z --branch --untracked-files=normal; ",
                "run git -C \"$r\" show-ref --head; ",
                "run cs \"$r\"; ",
                "run st \"$r\" \"$d\"; ",
                "run wt \"$r\" \"$d\"; ",
                "}; f"
            );
            let args = ["-c", alias, "pitex-read-repo"].map(String::from);
            let result = sync
                .run_git(&self.project_dir(project_root), &args)
                .map_err(|error| error.to_string())?;
            if result.standard_output.is_empty() && result.status != 0 {
                return Ok(RepositoryRead {
                    top: GitOutput::from(result),
                    rest: None,
                    remote_commit: None,
                });
            }
            let frames = remote_core::remote_scripts::parse_git_state(&result.standard_output)
                .filter(|frames| {
                    frames.len() == 6 || (frames.len() == 1 && frames[0].status != 0)
                })
                .ok_or_else(|| {
                    format!(
                        "{} sent unreadable Git output.",
                        sync.mirror.project.connection.name
                    )
                })?;
            let mut frames = frames.into_iter().map(GitOutput::from);
            let top = frames.next().ok_or("The device sent no Git output.")?;
            let rest = frames.next().zip(frames.next());
            if rest
                .as_ref()
                .is_some_and(|(status, _)| status.stdout.len() > MAX_STATUS_STDOUT)
            {
                return Err(status_too_large());
            }
            let remote_commit = match (frames.next(), frames.next(), frames.next()) {
                (Some(commit_state), Some(staged_index), Some(worktree_hashes)) => {
                    Some(RemoteCommitRead {
                        commit_state,
                        staged_index,
                        worktree_hashes,
                    })
                }
                _ => None,
            };
            return Ok(RepositoryRead {
                top,
                rest,
                remote_commit,
            });
        }
        let top_args: Vec<String> = git_core::top_level_args().map(String::from).to_vec();
        #[cfg(test)]
        if let Self::CountingLocal(calls) = self { calls.lock().unwrap().push(top_args.clone()); }
        let mut rev_parse = local_git_command(project_root, &top_args);
        // English, for `git_core::is_not_repository`; the root is printed as is.
        rev_parse.env("LC_ALL", "C");
        let top = git_output(rev_parse)?;
        if top.code != 0 {
            return Ok(RepositoryRead {
                top,
                rest: None,
                remote_commit: None,
            });
        }
        let root = git_core::parse_top_level(&top.stdout)?;
        let args: Vec<String> = git_core::status_args().map(String::from).to_vec();
        #[cfg(test)]
        if let Self::CountingLocal(calls) = self { calls.lock().unwrap().push(args.clone()); }
        let status = local_git_output_capped(Path::new(&root), &args, MAX_STATUS_STDOUT)?;
        let refs = self.output(&root, git_core::refs_args().map(String::from).as_slice())?;
        Ok(RepositoryRead {
            top,
            rest: Some((status, refs)),
            remote_commit: None,
        })
    }

    /// `output` with `dir` as a local/mirror path — `Remote` maps it to
    /// the device path first.
    fn output_in(&self, dir: &Path, args: &[String]) -> Result<GitOutput, String> {
        match self {
            Self::Local => local_git_output(dir, args),
            Self::Remote(_) => self.output(&self.project_dir(dir), args),
            #[cfg(test)]
            Self::CountingLocal(_) => self.output(&self.project_dir(dir), args),
        }
    }

    fn run(&self, dir: &str, args: &[String]) -> Result<String, String> {
        self.run_codes(dir, args, &[0])
    }

    /// `Ok(stdout)` on an accepted exit code, `Err(stderr|stdout)` on a
    /// non-zero git exit or a transport failure — same shape `run_git`
    /// gave the local-only callers.
    fn run_codes(&self, dir: &str, args: &[String], ok: &[i32]) -> Result<String, String> {
        match self.output(dir, args) {
            Err(e) => Err(e),
            Ok(output) if ok.contains(&output.code) => Ok(output.text()),
            Ok(output) => Err(output.error_text()),
        }
    }

    /// `run` with `dir` as a local/mirror path.
    fn run_in(&self, dir: &Path, args: &[String]) -> Result<String, String> {
        match self.output_in(dir, args) {
            Err(e) => Err(e),
            Ok(output) if output.code == 0 => Ok(output.text()),
            Ok(output) => Err(output.error_text()),
        }
    }

    /// The bytes of each file, or `None` for a symlink, special file or file
    /// above `MAX_UNTRACKED_FILE_BYTES`. A remote runner reads all of them
    /// with one device command.
    fn read_small_files(&self, root: &str, files: &[String]) -> Result<Vec<Option<Vec<u8>>>, String> {
        let Self::Remote(sync) = self else {
            return files.iter().map(|file| read_small_local_file(&Path::new(root).join(file))).collect();
        };
        let script = format!(
            concat!(
                "cd -- \"$1\" || exit 3; shift; ",
                // Each file is read once into a scratch file and the frame
                // carries what was read, so a file that changes meanwhile
                // cannot shift the frames after it.
                "t=$(mktemp) || exit 4; trap 'rm -f \"$t\"' EXIT; ",
                "for p in \"$@\"; do ",
                "if [ -L \"$p\" ] || [ ! -f \"$p\" ]; then printf 'O\\n'; ",
                "else head -c {over} -- \"$p\" > \"$t\" || exit 5; n=$(wc -c < \"$t\") || exit 4; ",
                "if [ \"$n\" -gt {cap} ]; then printf 'O\\n'; ",
                "else printf 'F %s\\n' \"$n\"; cat -- \"$t\" || exit 5; fi; fi; ",
                "done"
            ),
            cap = MAX_UNTRACKED_FILE_BYTES,
            over = MAX_UNTRACKED_FILE_BYTES + 1
        );
        let mut args = vec![root.to_string()];
        args.extend(files.iter().cloned());
        let output = sync.client.run(&script, &args, None, None).map_err(|e| e.to_string())?;
        if output.status != 0 {
            return Err(output.stderr_text().trim().to_string());
        }
        parse_file_frames(&output.standard_output, files.len())
    }

    fn read_diff_output(&self, dir: &str, args: &[String], cancel: &build_core::CancellationToken) -> Result<GitOutput, String> {
        if cancel.is_cancelled() { return Err("Git diff cancelled".into()); }
        let output = if self.is_remote() {
            // The SSH API is synchronous; discard superseded responses
            // before parsing and publishing them.
            self.output(dir, args)?
        } else {
            #[cfg(test)]
            if let Self::CountingLocal(calls) = self { calls.lock().unwrap().push(args.to_vec()); }
            let plan = build_core::DirectCommandPlan::new(
                "git", args.to_vec(),
                build_core::WorkingDirectoryPolicy::Explicit(dir.into()),
                build_core::EnvironmentPolicy::Inherit { overrides: [("GIT_TERMINAL_PROMPT".into(), "0".into())].into() },
            ).map_err(|e| e.to_string())?;
            let result = build_core::ProcessRunner::default().run(&plan, Path::new(dir), None,
                None, Some(cancel), None).map_err(|e| e.to_string())?;
            GitOutput {
                code: match result.termination { build_core::ProcessTermination::Exited { code } => code, _ => -1 },
                stdout: result.standard_output,
                stderr: String::from_utf8_lossy(&result.standard_error).into_owned(),
            }
        };
        if cancel.is_cancelled() { return Err("Git diff cancelled".into()); }
        Ok(output)
    }

    fn read_diff(&self, dir: &str, args: &[String], ok: &[i32], cancel: &build_core::CancellationToken) -> Result<String, String> {
        let output = self.read_diff_output(dir, args, cancel)?;
        if ok.contains(&output.code) {
            if output.code != 0 && output.stdout.is_empty() && !output.stderr.trim().is_empty() {
                return Err(output.error_text());
            }
            Ok(output.text())
        } else {
            Err(output.error_text())
        }
    }
}

fn git_rewrites_worktree(args: &[String]) -> bool {
    git_core::changes_worktree(args)
}

/// Detects Git's binary-diff header lines outside hunk bodies so a text file
/// containing the words "Binary files" is never mislabelled binary.
fn is_binary_diff(raw: &str) -> bool {
    for line in raw.lines() {
        let line = line.strip_suffix('\r').unwrap_or(line);
        if line.starts_with("@@ ") {
            return false;
        }
        if line.starts_with("Binary files ")
            || line == "Binary files differ"
            || line == "GIT binary patch"
        {
            return true;
        }
    }
    false
}

fn collect_commit_diff(
    runner: &GitRunner, root: &str, context: &GitWorkspaceContext,
    cache: &Mutex<GitCache>, hash: &str, file: Option<GitCommitFile>,
    cancel: &build_core::CancellationToken,
) -> Result<Arc<git_core::GitDiffContent>, String> {
    if cancel.is_cancelled() { return Err("Git diff cancelled".into()); }
    let key = (hash.to_string(), file.as_ref().map(|f| f.path.clone()));
    {
        let mut cache = cache.lock().unwrap();
        cache.select(context, root);
        if let Some((_, content)) = cache.diffs.iter().find(|(cached, _)| cached == &key) {
            return Ok(content.clone());
        }
    }
    let sections = if let Some(file) = file {
        let raw = runner.read_diff(root, &git_core::commit_file_diff_args(hash, &file), &[0], cancel)?;
        // The old name's pathspec also selects a folder that took its place.
        let renamed = file.original_path.as_ref().and_then(|_| {
            git_core::parse_commit_diff_sections(&raw).into_iter().find(|section| section.file.path == file.path)
        });
        vec![renamed.unwrap_or_else(|| git_core::GitDiffFileSection {
            binary: is_binary_diff(&raw), rows: git_core::parse_file_diff(&raw), file,
        })]
    } else {
        let raw = runner.read_diff(root, &git_core::commit_diff_args(hash), &[0], cancel)?;
        git_core::parse_commit_diff_sections(&raw)
    };
    if cancel.is_cancelled() { return Err("Git diff cancelled".into()); }
    let content = Arc::new(git_core::GitDiffContent::new(sections));
    let mut cache = cache.lock().unwrap();
    cache.select(context, root);
    cache.remember_diff(key, content.clone());
    Ok(content)
}

/// Cap expanded untracked-directory diffs so a massive folder cannot stall the diff view.
const MAX_UNTRACKED_DIR_DIFF_FILES: usize = 200;

/// Untracked files above this size keep the per-file `git diff --no-index`.
const MAX_UNTRACKED_FILE_BYTES: usize = 256 * 1024;

fn read_small_local_file(path: &Path) -> Result<Option<Vec<u8>>, String> {
    let name = path.display();
    let meta = std::fs::symlink_metadata(path).map_err(|e| format!("{name}: {e}"))?;
    if !meta.file_type().is_file() {
        return Ok(None);
    }
    let file = std::fs::File::open(path).map_err(|e| format!("{name}: {e}"))?;
    let mut bytes = Vec::new();
    file.take(MAX_UNTRACKED_FILE_BYTES as u64 + 1).read_to_end(&mut bytes).map_err(|e| format!("{name}: {e}"))?;
    Ok((bytes.len() <= MAX_UNTRACKED_FILE_BYTES).then_some(bytes))
}

/// Reads the `O\n` / `F <size>\n<bytes>` frames `read_small_files` asks the device for.
fn parse_file_frames(mut rest: &[u8], count: usize) -> Result<Vec<Option<Vec<u8>>>, String> {
    let bad = || "The device sent unreadable file contents.".to_string();
    let mut files = Vec::with_capacity(count);
    for _ in 0..count {
        let end = rest.iter().position(|&b| b == b'\n').ok_or_else(bad)?;
        let header = std::str::from_utf8(&rest[..end]).map_err(|_| bad())?;
        rest = &rest[end + 1..];
        if header == "O" {
            files.push(None);
            continue;
        }
        let size: usize = header.strip_prefix("F ").and_then(|n| n.trim().parse().ok()).ok_or_else(bad)?;
        let (body, tail) = rest.split_at_checked(size).ok_or_else(bad)?;
        files.push(Some(body.to_vec()));
        rest = tail;
    }
    Ok(files)
}

/// Reads the 5 frames returned by the remote `pitex-conflict` alias:
/// `O\n` (absent/empty), `D\n` (non-empty real directory -> refusal), or
/// `F <size>\n<bytes>`.
fn parse_conflict_frames(mut rest: &[u8], path: &str) -> Result<Vec<Option<Vec<u8>>>, String> {
    let bad = || "The device sent unreadable file contents.".to_string();
    let mut files = Vec::with_capacity(5);
    for _ in 0..5 {
        let end = rest.iter().position(|&b| b == b'\n').ok_or_else(bad)?;
        let header = std::str::from_utf8(&rest[..end]).map_err(|_| bad())?;
        rest = &rest[end + 1..];
        if header == "O" {
            files.push(None);
            continue;
        }
        if header == "D" {
            return Err(git_core::non_empty_folder_conflict_message(path));
        }
        let size: usize = header.strip_prefix("F ").and_then(|n| n.trim().parse().ok()).ok_or_else(bad)?;
        if rest.len() < size {
            return Err(bad());
        }
        let (body, tail) = rest.split_at(size);
        files.push(Some(body.to_vec()));
        rest = tail;
    }
    Ok(files)
}

fn collect_working_diff(
    runner: &GitRunner,
    root: &str,
    change: &GitChange,
    cancel: &build_core::CancellationToken,
) -> Result<Arc<git_core::GitDiffContent>, String> {
    if cancel.is_cancelled() {
        return Err("Git diff cancelled".into());
    }
    if change.kind == GitChangeKind::Untracked && change.path.ends_with('/') {
        let mut list_args: Vec<String> = [
            "--no-optional-locks",
            "status",
            "--porcelain=v1",
            "-z",
            "--untracked-files=all",
            "--",
        ]
        .map(String::from)
        .to_vec();
        list_args.push(format!(":(literal){}", change.path));
        let list_out = runner.read_diff_output(root, &list_args, cancel)?;
        if list_out.code != 0 {
            return Err(list_out.error_text());
        }
        let raw_files: Vec<Vec<u8>> = git_core::snapshot_files_bytes(&list_out.stdout)
            .into_iter()
            .take(MAX_UNTRACKED_DIR_DIFF_FILES)
            .collect();
        let mut sections = Vec::new();
        if runner.is_remote() {
            let utf8_paths: Vec<String> = raw_files
                .iter()
                .filter_map(|raw| std::str::from_utf8(raw).ok().map(str::to_owned))
                .collect();
            let mut remote_contents = runner.read_small_files(root, &utf8_paths)?.into_iter();
            for raw in raw_files {
                if cancel.is_cancelled() {
                    return Err("Git diff cancelled".into());
                }
                let path = match String::from_utf8(raw) {
                    Ok(path) => path,
                    Err(error) => {
                        let display = String::from_utf8_lossy(error.as_bytes()).into_owned();
                        sections.push(git_core::GitDiffFileSection {
                            binary: false,
                            rows: vec![git_core::GitDiffRow::Meta(
                                "Cannot preview file: filename is not valid UTF-8.".into(),
                            )],
                            file: GitCommitFile {
                                path: display,
                                original_path: None,
                                kind: GitChangeKind::Untracked,
                            },
                        });
                        continue;
                    }
                };
                let content = remote_contents.next().flatten();
                let stdout = match content {
                    Some(bytes) => git_core::untracked_file_diff(&path, &bytes),
                    None => {
                        let child = GitChange {
                            path: path.clone(),
                            original_path: None,
                            kind: GitChangeKind::Untracked,
                            staged: false,
                        };
                        let args = git_core::working_file_diff_args(&child);
                        runner.read_diff(root, args.as_slice(), &[0, 1], cancel)?
                    }
                };
                sections.push(git_core::GitDiffFileSection {
                    binary: is_binary_diff(&stdout),
                    rows: git_core::parse_file_diff(&stdout),
                    file: GitCommitFile {
                        path,
                        original_path: None,
                        kind: GitChangeKind::Untracked,
                    },
                });
            }
        } else {
            let root_path = Path::new(root);
            for raw in raw_files {
                if cancel.is_cancelled() {
                    return Err("Git diff cancelled".into());
                }
                let display_path = String::from_utf8_lossy(&raw).into_owned();
                let Ok(full) = local_path_from_bytes(root_path, &raw) else {
                    sections.push(git_core::GitDiffFileSection {
                        binary: false,
                        rows: vec![git_core::GitDiffRow::Meta(
                            "Cannot preview file: filename is not valid UTF-8.".into(),
                        )],
                        file: GitCommitFile {
                            path: display_path,
                            original_path: None,
                            kind: GitChangeKind::Untracked,
                        },
                    });
                    continue;
                };
                let content = read_small_local_file(&full)?;
                let stdout = match content {
                    Some(bytes) => git_core::untracked_file_diff(&display_path, &bytes),
                    None => match std::str::from_utf8(&raw) {
                        Ok(path) => {
                            let child = GitChange {
                                path: path.to_owned(),
                                original_path: None,
                                kind: GitChangeKind::Untracked,
                                staged: false,
                            };
                            let args = git_core::working_file_diff_args(&child);
                            runner.read_diff(root, args.as_slice(), &[0, 1], cancel)?
                        }
                        Err(_) => {
                            if std::fs::symlink_metadata(&full)
                                .is_ok_and(|meta| meta.file_type().is_symlink())
                            {
                                let target = std::fs::read_link(&full)
                                    .map_err(|e| format!("{display_path}: {e}"))?;
                                git_core::untracked_file_diff(
                                    &display_path,
                                    target.as_os_str().as_encoded_bytes(),
                                )
                            } else {
                                sections.push(git_core::GitDiffFileSection {
                                    binary: false,
                                    rows: vec![git_core::GitDiffRow::Meta(
                                        "Cannot preview large or special non-UTF-8 file.".into(),
                                    )],
                                    file: GitCommitFile {
                                        path: display_path,
                                        original_path: None,
                                        kind: GitChangeKind::Untracked,
                                    },
                                });
                                continue;
                            }
                        }
                    },
                };
                sections.push(git_core::GitDiffFileSection {
                    binary: is_binary_diff(&stdout),
                    rows: git_core::parse_file_diff(&stdout),
                    file: GitCommitFile {
                        path: display_path,
                        original_path: None,
                        kind: GitChangeKind::Untracked,
                    },
                });
            }
        }
        return Ok(Arc::new(git_core::GitDiffContent::new(sections)));
    }
    let args = git_core::working_file_diff_args(change);
    // `git diff --no-index` (untracked files) exits 1 on differences.
    let ok: &[i32] = if change.kind == GitChangeKind::Untracked {
        &[0, 1]
    } else {
        &[0]
    };
    let stdout = runner.read_diff(root, args.as_slice(), ok, cancel)?;
    Ok(Arc::new(git_core::GitDiffContent::new(vec![
        git_core::GitDiffFileSection {
            binary: is_binary_diff(&stdout),
            rows: git_core::parse_file_diff(&stdout),
            file: GitCommitFile {
                path: change.path.clone(),
                original_path: None,
                kind: change.kind,
            },
        },
    ])))
}

/// Pull after a remote git op so device-side file rewrites (checkout,
/// switch, pull) land in the mirror — `RemotePullFinished` drives the
/// existing post-pull adoption for open documents. A no-op for `Local`.
/// Runs on the Git worker before a row action's first mutation, through
/// the same runner as the action.
fn guard_refusal(
    runner: &GitRunner,
    root: &str,
    guard: Option<&git_core::RowGuard>,
) -> Option<String> {
    let guard = guard?;
    match runner.output(root, &guard.status_args()) {
        Ok(output) if output.code == 0 => guard
            .refusal(&output.stdout)
            .or_else(|| parent_blocking_refusal(runner, root, guard))
            .or_else(|| unstaged_work_refusal(runner, root, guard, &output.stdout)),
        Ok(output) => Some(output.error_text()),
        Err(error) => Some(error),
    }
}

/// Refuses a row action when a parent component of the row's names is now a
/// file, symlink, or special file in the worktree (which `git checkout` would
/// unlink to recreate the parent directory).
fn parent_blocking_refusal(
    runner: &GitRunner,
    root: &str,
    guard: &git_core::RowGuard,
) -> Option<String> {
    let args = guard.parent_blocking_args()?;
    match runner.output(root, &args) {
        Ok(output) if output.code == 0 => guard.parent_blocking_refusal(&output.stdout),
        Ok(output) => Some(output.error_text()),
        Err(error) => Some(error),
    }
}

/// Discard of a staged row must not take an edit of the same file with it that
/// is not staged. `status` is what `RowGuard::status_args` printed.
fn unstaged_work_refusal(runner: &GitRunner, root: &str, guard: &git_core::RowGuard, status: &[u8]) -> Option<String> {
    if !guard.replaces_worktree() {
        return None;
    }
    let index = match runner.output(root, &guard.snapshot_index_args()) {
        Ok(output) if output.code == 0 => output.stdout,
        Ok(output) => return Some(output.error_text()),
        Err(error) => return Some(error),
    };
    if guard.is_submodule(&index) {
        // Edits inside a submodule can be neither staged nor discarded here, so
        // they must not stand in the way of a Discard that leaves them alone.
        if guard.resets_recorded_commit(status) {
            return None;
        }
        match runner.output(root, &guard.submodule_work_args()) {
            Ok(output) if output.code == 0 => {}
            Ok(_) => return Some(guard.submodule_work_message()),
            Err(error) => return Some(error),
        }
    }
    guard.unstaged_edit_refusal(status)
}

/// `git clean` skips a nested repository and still succeeds, so a Discard that
/// would leave one behind stops here and says why.
fn nested_repository_refusal(
    runner: &GitRunner,
    root: &str,
    steps: &[Vec<String>],
    guard: Option<&git_core::RowGuard>,
) -> Option<String> {
    let guard = guard.filter(|guard| guard.is_untracked_folder())?;
    if !steps.iter().any(|args| args[0] == "clean") {
        return None;
    }
    match runner.output(root, &guard.snapshot_status_args()) {
        Ok(output) if output.code == 0 => guard.nested_repository_refusal(&output.stdout),
        Ok(output) => Some(output.error_text()),
        Err(error) => Some(error),
    }
}

/// Conservatively treats an unreadable directory as non-empty so guards fail
/// closed instead of deleting unseen files.
fn local_dir_is_non_empty(dir: &Path) -> bool {
    match std::fs::read_dir(dir) {
        Ok(mut entries) => entries.next().is_some(),
        Err(_) => true,
    }
}

/// Returns which of `paths` currently exist in the worktree as non-empty (or
/// unreadable) real directories (not symlinks).
fn non_empty_dirs(runner: &GitRunner, root: &str, paths: &[&str]) -> Result<Vec<String>, String> {
    if paths.is_empty() {
        return Ok(Vec::new());
    }
    if runner.is_remote() {
        let output = runner.output(root, &git_core::non_empty_dir_check_args(paths))?;
        if output.code != 0 {
            return Err(output.error_text());
        }
        return Ok(git_core::parse_non_empty_dir_output(&output.stdout));
    }
    let root_path = Path::new(root);
    let mut offending = Vec::new();
    for &path in paths {
        let full = remote_core::join_relative(root_path, path);
        match std::fs::symlink_metadata(&full) {
            Ok(meta)
                if meta.file_type().is_dir()
                    && !meta.file_type().is_symlink()
                    && local_dir_is_non_empty(&full) =>
            {
                offending.push(path.to_string());
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(format!("{path}: {error}")),
        }
    }
    Ok(offending)
}

/// Refuses Discard before rewriting the worktree when a non-submodule row's
/// path on disk is a non-empty real directory (including a nested Git repo
/// replacing a tracked file as `TypeChanged`).
fn non_empty_directory_discard_refusal(
    runner: &GitRunner,
    root: &str,
    steps: &[Vec<String>],
    guard: Option<&git_core::RowGuard>,
) -> Option<String> {
    let guard = guard?;
    if !steps.iter().any(|args| git_rewrites_worktree(args)) {
        return None;
    }
    let paths = guard.worktree_paths();
    if paths.is_empty() {
        return None;
    }
    let offending = match non_empty_dirs(runner, root, &paths) {
        Ok(dirs) if dirs.is_empty() => return None,
        Ok(dirs) => dirs,
        Err(error) => return Some(error),
    };
    let index = match runner.output(root, &guard.snapshot_index_args()) {
        Ok(output) if output.code == 0 => output.stdout,
        Ok(output) => return Some(output.error_text()),
        Err(error) => return Some(error),
    };
    offending
        .into_iter()
        .find(|path| !git_core::lists_submodule(&index, path))
        .map(|path| guard.non_empty_directory_message(&path))
}

/// The steps of Accept Ours/Theirs from the row's unmerged entries now, paired
/// with whether any unmerged stage records a submodule (`160000`). A read that
/// failed or no longer lists the conflict is an error, never a deletion.
fn conflict_steps_inner(
    runner: &GitRunner,
    root: &str,
    guard: &git_core::RowGuard,
    path: &str,
    ours: bool,
) -> Result<(Vec<Vec<String>>, bool), String> {
    let output = runner.output(root, &git_core::unmerged_args(path))?;
    if output.code != 0 {
        return Err(output.error_text());
    }
    let steps = git_core::resolve_conflict_steps(path, ours, &output.stdout)
        .ok_or_else(|| guard.changed_message())?;
    let is_submodule = git_core::lists_submodule(&output.stdout, path);
    // Checking out a file deletes a folder that stands at its name.
    if steps[0][0] == "checkout" {
        if is_submodule {
            if runner.output(root, &git_core::submodule_work_args(path, false))?.code != 0 {
                return Err(guard.submodule_work_message());
            }
        } else if !non_empty_dirs(runner, root, &[path])?.is_empty() {
            return Err(git_core::non_empty_folder_conflict_message(path));
        }
    } else if !is_submodule
        && steps[0][0] == "rm"
        && steps[0].get(1).map(String::as_str) != Some("--cached")
        && !non_empty_dirs(runner, root, &[path])?.is_empty()
    {
        return Err(format!(
            "'{path}' is a folder that is not empty. Move the folder away first; nothing was changed."
        ));
    }
    Ok((steps, is_submodule))
}

/// The steps of Accept Ours/Theirs from the row's unmerged entries now. A read
/// that failed or no longer lists the conflict is an error, never a deletion.
#[cfg(test)]
fn conflict_steps(
    runner: &GitRunner,
    root: &str,
    guard: &git_core::RowGuard,
    path: &str,
    ours: bool,
) -> Result<Vec<Vec<String>>, String> {
    conflict_steps_inner(runner, root, guard, path, ours).map(|(steps, _)| steps)
}

/// The conflict's stages 1 to 3 as git holds them, then what lies at `path`
/// in the working tree (a file's bytes, a link's target, or `None`), then what
/// `git merge-file` makes of the stages.
fn conflict_contents(runner: &GitRunner, root: &str, path: &str) -> Result<Vec<Option<Vec<u8>>>, String> {
    if runner.is_remote() {
        // One round trip, in the frames of `read_small_files` plus `D\n` for a
        // non-empty real directory.
        let alias = concat!(
            "alias.pitex-conflict=!f() { shift; p=$1; q=$p; case $p in -*) q=\"./$p\" ;; esac; ",
            "t=$(mktemp -d) || exit 4; trap 'rm -rf \"$t\"' EXIT; ",
            "frame() { printf 'F %s\n' $(wc -c <\"$t/$1\"); cat -- \"$t/$1\"; }; ",
            "for s in 1 2 3; do if git cat-file blob \":$s:$p\" >\"$t/$s\" 2>/dev/null; then frame $s; else printf 'O\n'; fi; done; ",
            "if [ -L \"$q\" ]; then readlink -n -- \"$q\" >\"$t/w\" || exit 5; frame w; ",
            "elif [ -f \"$q\" ]; then cat -- \"$q\" >\"$t/w\" || exit 5; frame w; ",
            "elif [ -d \"$q\" ]; then out=$(ls -A -- \"$q\" 2>&1 && printf x); ",
            "if [ $? -ne 0 ] || [ \"$out\" != x ]; then printf 'D\n'; else printf 'O\n'; fi; ",
            "else printf 'O\n'; fi; ",
            "git merge-file -p -L ours -L base -L theirs \"$t/2\" \"$t/1\" \"$t/3\" >\"$t/m\" 2>/dev/null; ",
            "if [ $? -lt 128 ]; then frame m; else printf 'O\n'; fi; }; f"
        );
        let output = runner.output(root, &["-c", alias, "pitex-conflict", "--", path].map(String::from))?;
        return if output.code == 0 {
            parse_conflict_frames(&output.stdout, path)
        } else {
            Err(output.error_text())
        };
    }
    let mut contents = Vec::with_capacity(5);
    for stage in 1..=3 {
        let output = runner.output(root, &["cat-file".into(), "blob".into(), format!(":{stage}:{path}")])?;
        contents.push((output.code == 0).then_some(output.stdout));
    }
    let merged = in_merge_folder(|dir| {
        for (name, stage) in ["base", "ours", "theirs"].into_iter().zip(&contents) {
            std::fs::write(dir.join(name), stage.as_deref().unwrap_or_default()).ok()?;
        }
        let output = local_git_output(dir, &["merge-file", "-p", "ours", "base", "theirs"].map(String::from)).ok()?;
        // The exit code counts the conflicts, up to 127.
        (0..=127).contains(&output.code).then_some(output.stdout)
    });
    // Read last: a save that lands meanwhile counts.
    contents.push(local_working_file(root, path)?);
    contents.push(merged);
    Ok(contents)
}

fn local_working_file(root: &str, path: &str) -> Result<Option<Vec<u8>>, String> {
    let file = remote_core::join_relative(Path::new(root), path);
    Ok(match std::fs::symlink_metadata(&file) {
        Ok(meta) if meta.file_type().is_symlink() => {
            Some(std::fs::read_link(&file).map_err(|e| e.to_string())?.as_os_str().as_encoded_bytes().to_vec())
        }
        Ok(meta) if meta.file_type().is_file() => Some(std::fs::read(&file).map_err(|e| e.to_string())?),
        Ok(meta) if meta.file_type().is_dir() && local_dir_is_non_empty(&file) => {
            return Err(git_core::non_empty_folder_conflict_message(path));
        }
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(error.to_string()),
        _ => None,
    })
}

fn working_file(runner: &GitRunner, root: &str, path: &str) -> Result<Option<Vec<u8>>, String> {
    if runner.is_remote() { Ok(conflict_contents(runner, root, path)?.swap_remove(3)) } else { local_working_file(root, path) }
}

/// Runs `merge` in a private folder of its own.
fn in_merge_folder(merge: impl FnOnce(&Path) -> Option<Vec<u8>>) -> Option<Vec<u8>> {
    let dir = RemoveDirOnDrop(std::env::temp_dir().join(format!("pitex-merge-{}", crate::model::uuid_v4())));
    document_session_core::create_private_dir(&dir.0).ok()?;
    merge(&dir.0)
}

/// Whether Accept Ours/Theirs would replace text that only the working file
/// holds: neither a version git keeps nor the conflict git wrote. True as well
/// when that cannot be told.
fn conflict_was_edited(runner: &GitRunner, root: &str, path: &str) -> bool {
    let Ok(contents) = conflict_contents(runner, root, path) else { return true };
    let [base, ours, theirs, working, merged] = &contents[..] else { return true };
    let edited = 'edited: {
        let Some(working) = working else { break 'edited false };
        // One char per byte, so no encoding hides an edit. Git may have changed
        // the line endings on the way to the working tree.
        let text = |bytes: &[u8]| bytes.iter().filter(|&&b| b != b'\r').map(|&b| char::from(b)).collect::<String>();
        let shown = text(working);
        if [base, ours, theirs].into_iter().flatten().any(|stage| text(stage) == shown) {
            break 'edited false;
        }
        let (Some(ours), Some(theirs)) = (ours, theirs) else { break 'edited true };
        // A last line without a line break got one in the conflict.
        let base_text = text(base.as_deref().unwrap_or_default()) + "\n";
        if git_core::conflict_bases(&shown).iter().any(|section| !base_text.contains(section)) {
            break 'edited true;
        }
        let versions = [ours, base.as_deref().unwrap_or_default(), theirs].map(text);
        let known: std::collections::HashSet<&str> = versions.iter().flat_map(|version| version.split('\n')).filter(|line| line.starts_with(['<', '|', '>'])).collect();
        let labels = git_core::conflict_labels(&shown, |line| known.contains(line));
        let stages = [Some(&ours[..]), base.as_deref(), Some(&theirs[..])];
        // Git gives every conflict of a file the same labels.
        if labels.iter().zip(stages).enumerate().any(|(role, (labels, stage))| match &labels[..] {
            [] => false,
            [label] => !git_wrote_label(runner, root, path, role, label, stage),
            _ => true,
        }) {
            break 'edited true;
        }
        // Not byte for byte: the labels, a base section and how neighbouring
        // conflicts are grouped depend on the command and the settings.
        let shown = git_core::conflict_sides(&shown);
        let same = |merged: &[u8]| git_core::conflict_sides(&text(merged)) == shown;
        !merged.as_deref().is_some_and(same) && !merge_as_git(base.as_deref(), ours, theirs).as_deref().is_some_and(same)
    };
    // A save may have landed while git merged.
    edited || working_file(runner, root, path).map_or(true, |now| now != *working)
}

/// Whether git wrote `label` on the `<<<<<<<`, `|||||||` or `>>>>>>>` line
/// (`role` 0 to 2) of the conflict in `path`: one of its fixed names, or a
/// commit whose file is `stage`, the version shown there. `label` has one char
/// per byte.
/// shortcut: a subtree merge and `git am`, which writes only the subject of a
/// mail, are asked about; look the file up there if users report it.
fn git_wrote_label(runner: &GitRunner, root: &str, path: &str, role: usize, label: &str, stage: Option<&[u8]>) -> bool {
    const FIXED: [&[&str]; 3] = [
        &["HEAD", "ours", "Updated upstream"],
        &["base", "Stash base", "merged common ancestors", "constructed merge base", "constructed fake ancestor", "empty tree"],
        &["theirs", "Stashed changes", "local"],
    ];
    let git = |args: &[&str]| {
        let output = runner.output(root, &args.iter().map(|arg| arg.to_string()).collect::<Vec<_>>()).ok()?;
        (output.code == 0).then_some(output.stdout)
    };
    let file = |commit: &str, at: &str| git(&["cat-file", "blob", &format!("{commit}:{at}")]);
    let utf8 = |text: &str| String::from_utf8(text.chars().map(|c| c as u8).collect()).ok();
    // `label` is `name`; after a rename the path on that side follows it.
    let named = |name: &str| match label.strip_prefix(name)? {
        "" => Some(path.to_string()),
        rest => utf8(rest.strip_prefix(':')?),
    };
    if let Some(at) = FIXED[role].iter().find_map(|name| named(name)) {
        // A renamed file is not there any more under its old name.
        return at == path
            || file("", &at).is_none() && ["HEAD", "MERGE_HEAD", "REBASE_HEAD", "refs/stash", "@{-1}"].iter().any(|commit| file(commit, &at).is_some());
    }
    // `git merge -s resolve` names its temporary files.
    if label.strip_prefix(".merge_file_").is_some_and(|rest| rest.len() == 6 && rest.bytes().all(|b| b.is_ascii_alphanumeric())) {
        return true;
    }
    let is_hex = |name: &str| name.len() >= 4 && name.bytes().all(|b| b.is_ascii_hexdigit());
    let subject = |commit: &str| {
        let commit: String = git(&["cat-file", "commit", commit])?.iter().filter(|&&b| b != b'\r').map(|&b| char::from(b)).collect();
        // The message follows the first empty line.
        let (_, message) = commit.split_once("\n\n")?;
        Some(message.split('\n').find(|line| !line.trim().is_empty()).unwrap_or_default().to_string())
    };
    let shows = |commit: &str, at: &str| match (stage, file(commit, at)) {
        (Some(stage), Some(version)) => version == stage,
        // Both sides added the file: the base has none, under no other name.
        (None, None) => at == path && git(&["rev-parse", "-q", "--verify", &format!("{commit}^{{commit}}")]).is_some(),
        _ => false,
    };
    // `0123abc (subject)`, and `parent of` before it for the version without that commit.
    let described = || {
        let (before, rest) = if label.starts_with("parent of ") { label.split_at(10) } else { ("", label) };
        let hex = rest.split_once(" (").map(|(hex, _)| hex).filter(|hex| is_hex(hex))?;
        let at = named(&format!("{before}{hex} ({})", subject(hex)?))?;
        let parents: &[&str] = if before.is_empty() { &[""] } else { &["^", "^2"] };
        Some(parents.iter().any(|parent| shows(&format!("{hex}{parent}"), &at)))
    };
    // What `git merge` was given. Not the forms that hold free text:
    // `main@{any words}`, `main^{/any words}`, `any-words-g0123abc`.
    let given = || {
        let name = &label[..label.find(':').unwrap_or(label.len())];
        let (commit, at) = (utf8(name)?, named(name)?);
        let (name, steps) = name.split_at(name.find(['~', '^']).unwrap_or(name.len()));
        let free_text = name.split_once("@{").is_some_and(|(_, at)| {
            let at = at.strip_suffix('}').unwrap_or("?");
            !matches!(at, "u" | "upstream" | "push") && !at.trim_start_matches('-').bytes().all(|b| b.is_ascii_digit())
        }) || name.rsplit_once("-g").is_some_and(|(_, hex)| is_hex(hex))
            || !steps.bytes().all(|b| matches!(b, b'~' | b'^' | b'0'..=b'9'));
        if name.is_empty() || name.starts_with('-') || free_text {
            return None;
        }
        // A fetch may have moved the branch on since the merge.
        Some(shows(&commit, &at) || role == 2 && shows("MERGE_HEAD", &at) && git(&["merge-base", "--is-ancestor", "MERGE_HEAD", &commit]).is_some())
    };
    // `git rebase --apply` writes the subject alone.
    let applied = || Some(shows("REBASE_HEAD", &named(&subject("REBASE_HEAD")?)?));
    described() == Some(true) || given() == Some(true) || applied() == Some(true)
}

/// The conflict text of a real `git merge` of these versions: it compares lines
/// in another way than `git merge-file`, so it may group the changes otherwise.
fn merge_as_git(base: Option<&[u8]>, ours: &[u8], theirs: &[u8]) -> Option<Vec<u8>> {
    in_merge_folder(|dir| {
        let mut import = Vec::new();
        for (name, from, version) in [("base", "", base), ("ours", "from refs/heads/base\n", Some(ours)), ("theirs", "from refs/heads/base\n", Some(theirs))] {
            import.extend(format!("commit refs/heads/{name}\ncommitter p <p> 0 +0000\ndata 0\n{from}").bytes());
            if let Some(bytes) = version {
                import.extend(format!("M 100644 inline file\ndata {}\n", bytes.len()).bytes());
                import.extend(bytes);
                import.push(b'\n');
            }
            import.push(b'\n');
        }
        std::fs::write(dir.join("import"), import).ok()?;
        let git = |args: &[&str]| {
            let settings = ["core.autocrlf=false", "core.hooksPath=none", "user.name=p", "user.email=p"];
            let args: Vec<String> = settings.iter().flat_map(|setting| ["-c", setting]).chain(args.iter().copied()).map(String::from).collect();
            local_git_command(dir, &args)
        };
        git_output(git(&["init", "-q"])).ok()?;
        let mut import = git(&["fast-import", "--quiet"]);
        import.stdin(std::fs::File::open(dir.join("import")).ok()?);
        git_output(import).ok()?;
        git_output(git(&["checkout", "-q", "ours"])).ok()?;
        git_output(git(&["merge", "-q", "--no-commit", "theirs"])).ok()?;
        std::fs::read(dir.join("file")).ok()
    })
}

/// Keeps a copy of the file at `path`; `None` when there is none.
fn keep_working_file(runner: &GitRunner, root: &str, path: &str) -> Result<Option<PathBuf>, String> {
    let Some(bytes) = working_file(runner, root, path)? else { return Ok(None) };
    let name = path.rsplit('/').next().unwrap_or(path);
    crate::buffer_recovery::keep_replaced(name, &bytes).map(Some).map_err(|error| error.to_string())
}

/// The row's content captured before its confirmation prompt can be answered (`git_row_snapshot`).
pub struct GitRowSnapshot {
    root: String,
    baseline: Result<Vec<u8>, String>,
}

impl GitRowSnapshot {
    /// Runs on the Git worker after `guard_refusal`: the confirmed baseline
    /// must have succeeded and match a fresh snapshot in the same repository.
    fn refusal(self, runner: &GitRunner, root: &str, guard: &git_core::RowGuard) -> Option<String> {
        let changed = || Some(guard.changed_message());
        if self.root != root {
            return changed();
        }
        let confirmed = match self.baseline {
            Ok(confirmed) => confirmed,
            Err(error) => return Some(error),
        };
        match row_snapshot(runner, root, guard) {
            Ok(now) if now == confirmed => None,
            Ok(_) => changed(),
            Err(error) => Some(error),
        }
    }
}

/// Joins raw Git relative path bytes onto `root` without lossy UTF-8 decoding
/// on Unix, and refuses non-UTF-8 paths on platforms that cannot address them
/// losslessly.
fn local_path_from_bytes(root: &Path, raw: &[u8]) -> Result<PathBuf, String> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        Ok(root.join(std::ffi::OsStr::from_bytes(raw)))
    }
    #[cfg(not(unix))]
    {
        let rel = std::str::from_utf8(raw).map_err(|_| {
            format!(
                "Cannot verify '{}': the folder contains a filename Pitex cannot verify safely.",
                String::from_utf8_lossy(raw)
            )
        })?;
        Ok(remote_core::join_relative(root, rel))
    }
}

/// Snapshots a single local worktree entry without following symlinks and
/// without opening special files (FIFOs, sockets, device nodes).
fn snapshot_local_entry_path(full: &Path, label: &str) -> Result<String, String> {
    let meta = std::fs::symlink_metadata(full).map_err(|e| format!("{label}: {e}"))?;
    let ft = meta.file_type();
    if ft.is_symlink() {
        let target = std::fs::read_link(full).map_err(|e| format!("{label}: {e}"))?;
        let hash = remote_core::sha256_hex(target.as_os_str().as_encoded_bytes());
        return Ok(format!("L:{hash}"));
    }
    if ft.is_file() {
        let mut file = std::fs::File::open(full).map_err(|e| format!("{label}: {e}"))?;
        let open_meta = file.metadata().map_err(|e| format!("{label}: {e}"))?;
        if !open_meta.file_type().is_file() {
            return Ok("S:changed".to_string());
        }
        #[cfg(unix)]
        let exec = {
            use std::os::unix::fs::MetadataExt;
            // Git records the owner's bit only.
            if open_meta.mode() & 0o100 != 0 { "755" } else { "644" }
        };
        #[cfg(not(unix))]
        let exec = "644";
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes).map_err(|e| format!("{label}: {e}"))?;
        let hash = remote_core::sha256_hex(&bytes);
        return Ok(format!("F:{exec}:{hash}"));
    }
    if ft.is_dir() {
        return Ok(snapshot_local_dir(full));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        return Ok(format!("S:{}:{}:{}", meta.mode() & 0o170000, meta.dev(), meta.ino()));
    }
    #[cfg(not(unix))]
    {
        Ok("S".to_string())
    }
}

/// Deterministically fingerprints a local directory (and nested repo HEAD when
/// present) without following symlinks or opening special files, so post-prompt
/// writes inside a directory change `row_snapshot`.
/// shortcut: capped at 16 levels / 2,000 entries / 8 MiB of hashed file bytes
/// so a huge directory cannot stall the snapshot; widen if users report misses.
fn snapshot_local_dir(full: &Path) -> String {
    const MAX_DEPTH: usize = 16;
    const MAX_ENTRIES: usize = 2_000;
    const MAX_FILE_BYTES: u64 = 256 * 1024;
    const MAX_TOTAL_BYTES: usize = 8 * 1024 * 1024;

    let head = if std::fs::symlink_metadata(full.join(".git")).is_ok() {
        local_git_output(
            full,
            &["rev-parse".into(), "-q".into(), "--verify".into(), "HEAD".into()],
        )
        .ok()
        .filter(|out| out.code == 0)
        .map(|out| out.text().trim().to_string())
        .unwrap_or_default()
    } else {
        String::new()
    };

    struct WalkState {
        buf: Vec<u8>,
        entries: usize,
        bytes_read: usize,
        truncated: bool,
    }

    fn walk(dir: &Path, depth: usize, state: &mut WalkState) {
        if depth > MAX_DEPTH || state.entries >= MAX_ENTRIES {
            state.truncated = true;
            return;
        }
        let read_dir = match std::fs::read_dir(dir) {
            Ok(rd) => rd,
            Err(_) => {
                state.buf.extend_from_slice(b"ERR_DIR\0");
                return;
            }
        };
        let mut names: Vec<std::ffi::OsString> = Vec::new();
        for entry in read_dir {
            match entry {
                Ok(e) => names.push(e.file_name()),
                Err(_) => state.buf.extend_from_slice(b"ERR_ENTRY\0"),
            }
        }
        names.sort_unstable_by(|a, b| a.as_encoded_bytes().cmp(b.as_encoded_bytes()));
        for name in names {
            if state.entries >= MAX_ENTRIES {
                state.truncated = true;
                break;
            }
            state.entries += 1;
            let name_bytes = name.as_encoded_bytes();
            let child = dir.join(&name);
            state.buf.extend_from_slice(name_bytes);
            state.buf.push(0);
            let meta = match std::fs::symlink_metadata(&child) {
                Ok(m) => m,
                Err(_) => {
                    state.buf.extend_from_slice(b"ERR_STAT\0");
                    continue;
                }
            };
            let ft = meta.file_type();
            if ft.is_symlink() {
                state.buf.extend_from_slice(b"L:");
                match std::fs::read_link(&child) {
                    Ok(target) => state.buf.extend_from_slice(target.as_os_str().as_encoded_bytes()),
                    Err(_) => state.buf.extend_from_slice(b"ERR"),
                }
                state.buf.push(0);
            } else if ft.is_file() {
                let (secs, nanos) = meta
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map_or((0, 0), |d| (d.as_secs(), d.subsec_nanos()));
                #[cfg(unix)]
                let exec = {
                    use std::os::unix::fs::MetadataExt;
                    if meta.mode() & 0o100 != 0 { "755" } else { "644" }
                };
                #[cfg(not(unix))]
                let exec = "644";
                let len = meta.len();
                state.buf.extend_from_slice(format!("F:{exec}:{len}:{secs}.{nanos}:").as_bytes());
                if len <= MAX_FILE_BYTES && state.bytes_read.saturating_add(len as usize) <= MAX_TOTAL_BYTES {
                    if let Ok(mut f) = std::fs::File::open(&child) {
                        if matches!(f.metadata(), Ok(m) if m.file_type().is_file()) {
                            let mut bytes = Vec::with_capacity(len as usize);
                            if f.by_ref().take(MAX_FILE_BYTES + 1).read_to_end(&mut bytes).is_ok() {
                                state.bytes_read = state.bytes_read.saturating_add(bytes.len());
                                state.buf.extend_from_slice(remote_core::sha256_hex(&bytes).as_bytes());
                            }
                        }
                    }
                }
                state.buf.push(0);
            } else if ft.is_dir() {
                state.buf.extend_from_slice(b"D:\0");
                if name_bytes == b".git" {
                    // Avoid walking thousands of .git/objects; capture HEAD & index state instead.
                    for key in ["HEAD", "index"] {
                        let p = child.join(key);
                        if let Ok(m) = std::fs::symlink_metadata(&p) {
                            if m.file_type().is_file() {
                                let (secs, nanos) = m
                                    .modified()
                                    .ok()
                                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                                    .map_or((0, 0), |d| (d.as_secs(), d.subsec_nanos()));
                                state.buf.extend_from_slice(
                                    format!("G:{key}:{}:{secs}.{nanos}\0", m.len()).as_bytes(),
                                );
                            }
                        }
                    }
                } else {
                    walk(&child, depth + 1, state);
                    state.buf.extend_from_slice(b"END_D\0");
                }
            } else {
                state.buf.extend_from_slice(b"S\0");
            }
        }
    }

    let mut state = WalkState {
        buf: Vec::new(),
        entries: 0,
        bytes_read: 0,
        truncated: false,
    };
    walk(full, 0, &mut state);
    if state.truncated {
        state.buf.extend_from_slice(b"TRUNC\0");
    }
    let tree_hash = remote_core::sha256_hex(&state.buf);
    if head.is_empty() {
        format!("D::{tree_hash}")
    } else {
        format!("D:{head}:{tree_hash}")
    }
}

/// Snapshots remote worktree entries without following symlinks or opening
/// FIFOs/special files. Directory entries are walked with bounded depth/count
/// and hashed via `git hash-object --stdin` so post-prompt writes inside a
/// directory change `row_snapshot`. The loop is a git alias so that it runs as
/// the pane's other device commands do, through the login shell, at the root.
fn snapshot_remote_entries_raw(runner: &GitRunner, root: &str, files: &[String]) -> Result<Vec<u8>, String> {
    let alias = concat!(
        "alias.pitex-snapshot=!wd() { ",
        "[ \"$2\" -le 16 ] && [ \"$n\" -lt 2000 ] || { printf 'T\\0'; return; }; ",
        "[ -r \"$1\" ] && [ -x \"$1\" ] || { printf 'U\\0'; return; }; ",
        "for e in \"$1\"/* \"$1\"/.[!.]* \"$1\"/..?*; do ",
        "[ -e \"$e\" ] || [ -L \"$e\" ] || continue; ",
        "n=$((n + 1)); [ \"$n\" -le 2000 ] || { printf 'T\\0'; return; }; ",
        "b=${e#\"$1/\"}; ",
        "if [ -L \"$e\" ]; then t=$(readlink -- \"$e\" 2>/dev/null || printf '?'); printf 'L:%s:%s\\0' \"$b\" \"$t\"; ",
        "elif [ -f \"$e\" ]; then if [ -x \"$e\" ]; then em=755; else em=644; fi; h=$(git hash-object --no-filters -- \"$e\" 2>/dev/null || printf '?'); printf 'F:%s:%s:%s\\0' \"$b\" \"$em\" \"$h\"; ",
        "elif [ -d \"$e\" ]; then printf 'D:%s\\0' \"$b\"; ",
        "if [ \"$b\" = .git ]; then for k in HEAD index; do if [ -f \"$e/$k\" ] && [ ! -L \"$e/$k\" ]; then kh=$(git hash-object --no-filters -- \"$e/$k\" 2>/dev/null || printf '?'); printf 'G:%s:%s\\0' \"$k\" \"$kh\"; fi; done; ",
        "else wd \"$e\" $(($2 + 1)); printf 'E\\0'; fi; ",
        "else printf 'S:%s\\0' \"$b\"; fi; ",
        "done; }; ",
        "f() { shift; ",
        "for p in \"$@\"; do ",
        "q=$p; case $p in -*) q=\"./$p\" ;; esac; ",
        "if [ -L \"$q\" ]; then t=$(readlink -- \"$q\" 2>/dev/null) || exit 4; printf 'L:%s\\0' \"$t\"; ",
        "elif [ -f \"$q\" ]; then if [ -x \"$q\" ]; then m=755; else m=644; fi; h=$(git hash-object --no-filters -- \"$p\") || exit 5; printf 'F:%s:%s\\0' \"$m\" \"$h\"; ",
        "elif [ -d \"$q\" ]; then g=''; if [ -e \"$q/.git\" ] || [ -L \"$q/.git\" ]; then g=$(unset GIT_DIR GIT_WORK_TREE; git -C \"$q\" rev-parse -q --verify HEAD 2>/dev/null || true); fi; ",
        "dh=$(n=0; wd \"$q\" 0 | git hash-object --stdin) || exit 7; printf 'D:%s:%s\\0' \"$g\" \"$dh\"; ",
        "elif [ -e \"$q\" ]; then printf 'S\\0'; ",
        "else exit 6; fi; ",
        "done; }; f"
    );
    // `--` first: git reads an alias's first argument `--help` as a help request.
    let mut args: Vec<String> = ["-c", alias, "pitex-snapshot", "--"].map(String::from).to_vec();
    args.extend(files.iter().cloned());
    let output = runner.output(root, &args)?;
    if output.code != 0 {
        let err = output.stderr.trim();
        return Err(if err.is_empty() {
            format!("Remote snapshot failed with status {}", output.code)
        } else {
            err.to_string()
        });
    }
    Ok(output.stdout)
}

/// Every index entry, listed file and file content/link-target under the row's
/// names, as raw comparable bytes so non-UTF-8 siblings never collapse to U+FFFD.
fn row_snapshot(runner: &GitRunner, root: &str, guard: &git_core::RowGuard) -> Result<Vec<u8>, String> {
    let status_out = runner.output(root, &guard.snapshot_status_args())?;
    if status_out.code != 0 {
        return Err(status_out.error_text());
    }
    let index_out = runner.output(root, &guard.snapshot_index_args())?;
    if index_out.code != 0 {
        return Err(index_out.error_text());
    }
    let mut snapshot = index_out.stdout;
    snapshot.extend_from_slice(b"\0\0");
    snapshot.extend_from_slice(&status_out.stdout);
    let files = git_core::snapshot_files_bytes(&status_out.stdout);
    match runner {
        GitRunner::Remote(_) => {
            let utf8_files: Vec<String> = files
                .into_iter()
                .map(|bytes| {
                    String::from_utf8(bytes).map_err(|error| {
                        format!(
                            "Cannot discard '{}': the folder contains a filename Pitex cannot verify safely. Discard it from a terminal.",
                            String::from_utf8_lossy(error.as_bytes())
                        )
                    })
                })
                .collect::<Result<_, _>>()?;
            for chunk in utf8_files.chunks(200) {
                snapshot.extend_from_slice(b"\0\0");
                snapshot.extend_from_slice(&snapshot_remote_entries_raw(runner, root, chunk)?);
            }
        }
        GitRunner::Local => {
            let root_path = Path::new(root);
            for file in &files {
                let full = local_path_from_bytes(root_path, file)?;
                let label = String::from_utf8_lossy(file);
                snapshot.extend_from_slice(b"\0\0");
                snapshot.extend_from_slice(snapshot_local_entry_path(&full, &label)?.as_bytes());
            }
        }
        #[cfg(test)]
        GitRunner::CountingLocal(_) => {
            let root_path = Path::new(root);
            for file in &files {
                let full = local_path_from_bytes(root_path, file)?;
                let label = String::from_utf8_lossy(file);
                snapshot.extend_from_slice(b"\0\0");
                snapshot.extend_from_slice(snapshot_local_entry_path(&full, &label)?.as_bytes());
            }
        }
    }
    Ok(snapshot)
}

struct RepositoryRead {
    top: GitOutput,
    rest: Option<(GitOutput, GitOutput)>,
    remote_commit: Option<RemoteCommitRead>,
}

struct RemoteCommitRead {
    commit_state: GitOutput,
    staged_index: GitOutput,
    worktree_hashes: GitOutput,
}

/// Normalizes and hashes raw `git ls-files --stage -z` records into a stable
/// staged-commit fingerprint, optionally restricting entries to `allowed_paths`.
fn fingerprint_staged_index_bytes(
    chunks: &[&[u8]],
    allowed_paths: Option<&std::collections::HashSet<&[u8]>>,
) -> String {
    let mut normalized = Vec::new();
    for chunk in chunks {
        normalized.extend_from_slice(&git_core::normalize_index_stage_output(chunk));
    }
    let mut entries: Vec<&[u8]> = normalized
        .split(|&b| b == 0)
        .filter(|entry| !entry.is_empty())
        .filter(|entry| {
            let Some(allowed) = allowed_paths else { return true };
            entry
                .iter()
                .position(|&b| b == b'\t')
                .is_some_and(|tab| allowed.contains(&entry[tab + 1..]))
        })
        .collect();
    entries.sort_unstable();
    entries.dedup();
    let mut joined = Vec::with_capacity(normalized.len());
    for entry in entries {
        joined.extend_from_slice(entry);
        joined.push(0);
    }
    format!("staged:{}", remote_core::sha256_hex(&joined))
}

fn staged_path_set(status: &git_core::GitStatus) -> std::collections::HashSet<&[u8]> {
    let mut paths = std::collections::HashSet::new();
    for change in &status.staged {
        if change.path.starts_with(".pitex-live/") || change.path.contains("/.pitex-live/") {
            continue;
        }
        paths.insert(change.path.as_bytes());
        if change.kind == GitChangeKind::Renamed {
            if let Some(original) = &change.original_path {
                paths.insert(original.as_bytes());
            }
        }
    }
    paths
}

fn compute_commit_content_fingerprint(
    runner: &GitRunner,
    root: &str,
    status: &git_core::GitStatus,
) -> Result<Option<String>, String> {
    if !status.has_committable_changes() || status.hidden_in_commit() > 0 {
        return Ok(None);
    }
    if status.commits_index_only() {
        let mut outputs = Vec::new();
        if let Some(stage_commands) = git_core::commit_index_stage_args(status) {
            outputs.reserve(stage_commands.len());
            for command in &stage_commands {
                let out = runner.output(root, command)?;
                if out.code != 0 {
                    return Err(out.error_text());
                }
                outputs.push(out.stdout);
            }
        }
        let slices: Vec<&[u8]> = outputs.iter().map(Vec::as_slice).collect();
        return Ok(Some(fingerprint_staged_index_bytes(&slices, None)));
    }
    let files = git_core::commit_worktree_files(status);
    let mut buf = Vec::new();
    match runner {
        GitRunner::Remote(_) => {
            for chunk in files.chunks(200) {
                let raw = snapshot_remote_entries_raw(runner, root, chunk)?;
                let mut tags = raw.split(|&b| b == 0);
                for file in chunk {
                    let Some(tag) = tags.next() else {
                        return Err("Remote commit fingerprint ended early.".into());
                    };
                    buf.extend_from_slice(file.as_bytes());
                    buf.push(0);
                    buf.extend_from_slice(tag);
                    buf.push(0);
                }
            }
        }
        GitRunner::Local => {
            let root_path = Path::new(root);
            for file in &files {
                let full = remote_core::join_relative(root_path, file);
                let tag = snapshot_local_entry_path(&full, file)?;
                buf.extend_from_slice(file.as_bytes());
                buf.push(0);
                buf.extend_from_slice(tag.as_bytes());
                buf.push(0);
            }
        }
        #[cfg(test)]
        GitRunner::CountingLocal(_) => {
            let root_path = Path::new(root);
            for file in &files {
                let full = remote_core::join_relative(root_path, file);
                let tag = snapshot_local_entry_path(&full, file)?;
                buf.extend_from_slice(file.as_bytes());
                buf.push(0);
                buf.extend_from_slice(tag.as_bytes());
                buf.push(0);
            }
        }
    }
    Ok(Some(format!("worktree:{}", remote_core::sha256_hex(&buf))))
}

fn resolve_local_git_dir(root: &Path) -> Option<PathBuf> {
    if std::env::var_os("GIT_DIR").is_some() {
        return None;
    }
    let dot_git = root.join(".git");
    let meta = std::fs::symlink_metadata(&dot_git).ok()?;
    let git_dir = if meta.is_dir() {
        dot_git
    } else if meta.is_file() {
        let text = std::fs::read_to_string(&dot_git).ok()?;
        let target = text.lines().next()?.strip_prefix("gitdir:")?.trim();
        if target.is_empty() {
            return None;
        }
        let path = PathBuf::from(target);
        if path.is_absolute() { path } else { root.join(path) }
    } else {
        return None;
    };
    // Reject legacy symlinked `.git/HEAD` so callers fall back to `commit_state_args` (R15L-22).
    let head_meta = std::fs::symlink_metadata(git_dir.join("HEAD")).ok()?;
    if git_dir.join("reftable").exists() || !head_meta.file_type().is_file() {
        return None;
    }
    Some(git_dir)
}

fn read_local_special_head(git_dir: &Path, name: &str, multi_line: bool) -> Result<Option<String>, ()> {
    let path = git_dir.join(name);
    match std::fs::read_to_string(&path) {
        Ok(raw) => {
            let mut oids = Vec::new();
            for line in raw.lines() {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                if (trimmed.len() == 40 || trimmed.len() == 64)
                    && trimmed.bytes().all(|b| b.is_ascii_hexdigit())
                {
                    oids.push(trimmed.to_ascii_lowercase());
                    if !multi_line {
                        break;
                    }
                } else {
                    return Err(());
                }
            }
            if oids.is_empty() {
                Err(())
            } else {
                Ok(Some(oids.join(",")))
            }
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err(()),
    }
}

/// Fast local read of symbolic `HEAD` and in-progress merge/cherry-pick/revert
/// head files directly from `git_dir`, keeping steady-state local polls at
/// 3 git subprocesses. Returns `None` for non-standard layouts (e.g. reftable
/// or `GIT_DIR`), letting callers fall back to `commit_state_args`.
fn read_local_commit_state(
    root: &Path,
    head_oid: Option<&str>,
    status_raw: &[u8],
) -> Option<git_core::CommitGuardState> {
    let git_dir = resolve_local_git_dir(root)?;
    let head_raw = std::fs::read_to_string(git_dir.join("HEAD")).ok()?;
    let head_line = head_raw.lines().next()?.trim();
    let symbolic_head = if let Some(rest) = head_line.strip_prefix("ref:") {
        let name = rest.trim();
        if name.is_empty() {
            return None;
        }
        Some(name.to_string())
    } else if (head_line.len() == 40 || head_line.len() == 64)
        && head_line.bytes().all(|b| b.is_ascii_hexdigit())
    {
        None
    } else {
        return None;
    };
    let merge_head = read_local_special_head(&git_dir, "MERGE_HEAD", true).ok()?;
    let cherry_pick_head = read_local_special_head(&git_dir, "CHERRY_PICK_HEAD", false).ok()?;
    let revert_head = read_local_special_head(&git_dir, "REVERT_HEAD", false).ok()?;
    let detached_head =
        git_core::is_detached_head_status(status_raw) || (symbolic_head.is_none() && head_oid.is_some());
    Some(git_core::CommitGuardState {
        symbolic_head,
        detached_head,
        merge_head,
        cherry_pick_head,
        revert_head,
        content_fingerprint: None,
    })
}

fn read_commit_guard_state(
    runner: &GitRunner,
    root: &str,
    status: &git_core::GitStatus,
    status_raw: &[u8],
) -> Result<(Option<String>, git_core::CommitGuardState), String> {
    let state_out = runner.output(root, &git_core::commit_state_args())?;
    if state_out.code != 0 {
        return Err(state_out.error_text());
    }
    let (head_oid, mut state) = git_core::parse_commit_state(&state_out.text());
    state.detached_head =
        git_core::is_detached_head_status(status_raw) || (state.symbolic_head.is_none() && head_oid.is_some());
    state.content_fingerprint = compute_commit_content_fingerprint(runner, root, status)?;
    Ok((head_oid, state))
}

fn commit_guard_state_from_remote_read(
    runner: &GitRunner,
    root: &str,
    status: &mut git_core::GitStatus,
    status_raw: &[u8],
    remote_commit: RemoteCommitRead,
) -> Result<git_core::CommitGuardState, String> {
    if remote_commit.commit_state.code != 0 {
        return Err(remote_commit.commit_state.error_text());
    }
    let (head_oid, mut state) = git_core::parse_commit_state(&remote_commit.commit_state.text());
    status.merging = state.merge_head.is_some();
    state.detached_head =
        git_core::is_detached_head_status(status_raw) || (state.symbolic_head.is_none() && head_oid.is_some());
    if !status.has_committable_changes() || status.hidden_in_commit() > 0 {
        state.content_fingerprint = None;
        return Ok(state);
    }
    if status.commits_index_only() {
        if remote_commit.staged_index.code == 0 {
            let allowed = staged_path_set(status);
            state.content_fingerprint = Some(fingerprint_staged_index_bytes(
                &[&remote_commit.staged_index.stdout],
                Some(&allowed),
            ));
            return Ok(state);
        }
    } else if remote_commit.worktree_hashes.code == 0 {
        let files = git_core::commit_worktree_files(status);
        let mut map = std::collections::HashMap::new();
        let mut fields = remote_commit.worktree_hashes.stdout.split(|&b| b == 0);
        while let (Some(path), Some(tag)) = (fields.next(), fields.next()) {
            if !path.is_empty() {
                map.insert(path, tag);
            }
        }
        let mut buf = Vec::new();
        let mut all_found = true;
        for file in &files {
            if let Some(tag) = map.get(file.as_bytes()) {
                buf.extend_from_slice(file.as_bytes());
                buf.push(0);
                buf.extend_from_slice(tag);
                buf.push(0);
            } else {
                all_found = false;
                break;
            }
        }
        if all_found {
            state.content_fingerprint = Some(format!("worktree:{}", remote_core::sha256_hex(&buf)));
            return Ok(state);
        }
    }
    state.content_fingerprint = compute_commit_content_fingerprint(runner, root, status)?;
    Ok(state)
}

/// Rechecks the live index, active merge/cherry-pick/revert heads, detached vs
/// literal-branch HEAD, and staged/worktree content fingerprint right before
/// committing so newly staged hidden (non-UTF-8) files, in-progress merge
/// states, or out-of-band content edits never slip into a commit unseen.
fn commit_guard_refusal(
    runner: &GitRunner,
    root: &str,
    expected: &git_core::GitStatus,
    expected_state: Option<&git_core::CommitGuardState>,
) -> Option<String> {
    let args: Vec<String> = git_core::status_args().map(String::from).to_vec();
    let output = match runner.output(root, &args) {
        Ok(output) if output.code == 0 => output,
        Ok(output) => return Some(output.error_text()),
        Err(error) => return Some(error),
    };
    let mut now = git_core::parse_status(&output.stdout, root);
    // Read `now` as the kind of commit the button was pressed for; a merge
    // that began or ended since is refused by its `merge_head` below.
    now.merging = expected.merging;
    let hidden = now.hidden_in_commit();
    if hidden > 0 {
        return Some(format!(
            "{hidden} changed file(s) have names Pitex cannot show, so a commit here could include them unseen. Commit from a terminal."
        ));
    }
    let (head_oid, now_state) = match read_commit_guard_state(runner, root, &now, &output.stdout) {
        Ok(state) => state,
        Err(error) => return Some(error),
    };
    now.head_oid = head_oid;
    let Some(shown_state) = expected_state else {
        return Some(
            "Cannot commit: the pending changes changed after the list was shown. Review the list and try again."
                .into(),
        );
    };
    if git_core::commit_scope_changed_with_state(expected, shown_state, &now, &now_state) {
        return Some(
            "Cannot commit: the pending changes changed after the list was shown. Review the list and try again."
                .into(),
        );
    }
    None
}

fn report_pull(tx: &Sender<WorkspaceMessage>, runner: &GitRunner) {
    let GitRunner::Remote(sync) = runner else { return };
    let _ = tx.send(WorkspaceMessage::RemotePullFinished {
        root: sync.mirror.directory.clone(),
        result: sync.pull().map_err(|e| e.to_string()),
    });
}

/// `path`'s folder and file name as text for a Git argument, or `None`
/// when either is not UTF-8: a lossy name could name a sibling file.
fn native_parent_and_name(path: &Path) -> Option<(&str, &str)> {
    Some((path.parent()?.to_str()?, path.file_name()?.to_str()?))
}

/// `refreshGit()`'s off-thread half — detect the repo, then read status,
/// branches, and the commit log. Only git's "not a git repository" is
/// `Ok(None)`; any other failure — a repository git refuses (dubious
/// ownership, a broken `.git`), SSH down for `Remote`, no git binary — is
/// `Err` with the reason, so the pane does not offer Initialize.
#[cfg(test)]
fn collect_git(
    project_root: &Path,
    runner: &GitRunner,
    context: &GitWorkspaceContext,
    cache: &Mutex<GitCache>,
) -> Result<Option<GitRefresh>, String> {
    collect_git_for_request(project_root, runner, context, cache, u64::MAX)
}

fn collect_git_for_request(
    project_root: &Path,
    runner: &GitRunner,
    context: &GitWorkspaceContext,
    cache: &Mutex<GitCache>,
    request: u64,
) -> Result<Option<GitRefresh>, String> {
    let result = read_git_for_request(project_root, runner, context, cache, request);
    // The pane drops its history over a local error, so the next refresh has
    // to send it again. Over a device error the pane keeps it.
    if result.is_err() && !runner.is_remote() {
        let mut cache = cache.lock().unwrap();
        if request >= cache.min_valid_request {
            cache.refs = None;
        }
    }
    result
}

fn read_git_for_request(
    project_root: &Path,
    runner: &GitRunner,
    context: &GitWorkspaceContext,
    cache: &Mutex<GitCache>,
    request: u64,
) -> Result<Option<GitRefresh>, String> {
    // An unreachable device is `Err`, never "not a repo".
    let RepositoryRead {
        top,
        rest,
        remote_commit,
    } = runner.read_repository(project_root)?;
    if top.code != 0 {
        if !git_core::is_not_repository(&top.stderr) {
            let detail = top.error_text();
            return Err(match runner {
                _ if !detail.is_empty() => detail,
                // The device's login shell found no `git`.
                GitRunner::Remote(sync) if top.code == 127 => {
                    format!("git was not found on {}", sync.mirror.project.connection.name)
                }
                _ => format!("git rev-parse failed with status {}.", top.code),
            });
        }
        let mut cache = cache.lock().unwrap();
        let min_valid_request = cache.min_valid_request;
        if request >= min_valid_request {
            *cache = GitCache {
                min_valid_request,
                ..GitCache::default()
            };
        }
        return Ok(None);
    }
    let root = git_core::parse_top_level(&top.stdout)?;
    let (status_output, refs_output) = rest.ok_or("The Git read ended early.")?;
    if status_output.code != 0 {
        return Err(status_output.error_text());
    }
    let status_raw = status_output.stdout;
    // `show-ref` returns 1 with empty output in an unborn repository.
    if !matches!(refs_output.code, 0 | 1) {
        return Err(refs_output.error_text());
    }
    let refs_raw = refs_output.text();
    let refs = git_core::history_refs(&refs_raw);
    let mut status = git_core::parse_status(&status_raw, &root);
    status.head_oid = refs_raw.lines().find_map(|line| line.strip_suffix(" HEAD")).map(str::to_owned);
    let commit_state = if let Some(remote_commit) = remote_commit {
        commit_guard_state_from_remote_read(runner, &root, &mut status, &status_raw, remote_commit)?
    } else {
        // Read with no changed rows too: a merge resolved to our side has none.
        let local = if runner.is_remote() {
            None
        } else {
            read_local_commit_state(Path::new(&root), status.head_oid.as_deref(), &status_raw)
        };
        let mut state = match local {
            Some(state) => state,
            None => read_commit_guard_state(runner, &root, &status, &status_raw)?.1,
        };
        status.merging = state.merge_head.is_some();
        // What Commit takes depends on `merging`, so this comes after it.
        state.content_fingerprint = compute_commit_content_fingerprint(runner, &root, &status)?;
        state
    };
    let mut cache = cache.lock().unwrap();
    cache.select(context, &root);
    let refs_changed = cache.refs.as_ref() != Some(&refs);
    let history_changed = refs_changed || cache.branch != status.branch;
    let commits = if history_changed {
        // A branch with no commits has no log; an empty refs fingerprint
        // lets us avoid that failing subprocess entirely.
        let raw = if refs.is_empty() { String::new() } else { runner.run(&root, git_core::log_args(80).as_slice())? };
        Some(git_core::parse_log(&raw))
    } else { None };
    let branches = refs_changed.then(|| git_core::branches_from_refs(&refs_raw));
    let has_stash = refs_raw.lines().any(|line| line.ends_with(" refs/stash"));
    let stashes = if has_stash {
        runner
            .run(&root, git_core::stash_list_args().map(String::from).as_slice())
            .ok()
            .map(|raw| git_core::parse_stash_list(&raw))
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    let status = if request >= cache.min_valid_request {
        cache.refs = Some(refs);
        cache.branch = status.branch.clone();
        // Compare on the worker; an unchanged poll keeps the model and scroll position.
        let status = match cache.status.take() {
            Some(old) if *old == status && cache.commit_state.as_ref() == Some(&commit_state) => old,
            _ => {
                let fresh = Arc::new(status);
                remember_commit_guard_state(&fresh, commit_state.clone());
                fresh
            }
        };
        cache.commit_state = Some(commit_state);
        cache.status = Some(status.clone());
        status
    } else {
        let fresh = Arc::new(status);
        remember_commit_guard_state(&fresh, commit_state);
        fresh
    };
    Ok(Some(GitRefresh {
        status,
        commits,
        branches,
        stashes,
    }))
}

impl WorkspaceModel {
    pub(crate) fn git_context(&self) -> GitWorkspaceContext {
        GitWorkspaceContext {
            project: self.project_url.clone(),
            remote: self.remote.as_ref().map(|remote| Arc::as_ptr(&remote.sync) as usize),
            generation: self.git_context_seq.get(),
        }
    }

    /// Supersedes any in-flight refresh so a dropped reply can never leave
    /// `GitCache.refs` ahead of what GTK actually received.
    fn invalidate_git_refresh(&self) {
        let next = self.git_refresh_seq.get().wrapping_add(1);
        self.git_refresh_seq.set(next);
        self.git_refresh_pending.set(false);
        let mut cache = self.git_cache.lock().unwrap();
        cache.min_valid_request = next;
        cache.refs = None;
    }

    /// `refreshGit()` — repo detection, status, branches, and log on a
    /// worker; the `GitRefreshed` message applies the result. Remote Git
    /// reads only the files uploaded by an explicit Save action.
    pub fn refresh_git(&self) {
        if self.console_section != crate::model::ConsoleSection::Git
            || !self.bottom_panel_visible || self.git_busy { return; }
        let Some(tx) = self.sink() else { return };
        let context = self.git_context();
        let request = self.git_refresh_seq.get().wrapping_add(1);
        let Some(root) = self.project_url.clone() else {
            self.git_refresh_seq.set(request);
            let _ = tx.send(WorkspaceMessage::GitRefreshed { context, request, result: Ok(None) });
            return;
        };
        if self.git_refresh_pending.replace(true) { return; }
        self.git_refresh_seq.set(request);
        let cache = self.git_cache.clone();
        let runner = GitRunner::for_workspace(self.remote.as_ref());
        std::thread::spawn(move || {
            let result = collect_git_for_request(&root, &runner, &context, &cache, request);
            let _ = tx.send(WorkspaceMessage::GitRefreshed { context, request, result });
        });
    }

    /// Loads `HEAD` text for the active document so the editor gutter can
    /// show live added/modified/deleted bars even before the Git panel opens.
    /// The text stays until the reply lands, unless it belongs to another document.
    pub fn refresh_active_git_head(&mut self) {
        let request = self.git_head_request.get().wrapping_add(1);
        self.git_head_request.set(request);
        self.git_head_retry = false;
        if self.git_head_doc != self.active_document_url {
            self.git_head_text = None;
        }
        self.git_head_doc = self.active_document_url.clone();
        let Some(doc) = self.active_document_url.clone() else {
            return;
        };
        let Some(tx) = self.sink() else { return };
        let (dir, rel_path) = if let Some(remote) = self.remote.as_ref() {
            let Some(local_root) = self.project_url.as_ref() else {
                self.git_head_text = None;
                return;
            };
            let Some(rel) = doc.strip_prefix(local_root).ok().and_then(Path::to_str) else {
                self.git_head_text = None;
                return;
            };
            (remote.project.remote_root.clone(), format!("./{}", rel.replace('\\', "/")))
        } else {
            let Some((parent, name)) = native_parent_and_name(&doc) else {
                self.git_head_text = None;
                return;
            };
            (parent.to_owned(), format!("./{name}"))
        };
        let runner = GitRunner::for_workspace(self.remote.as_ref());
        std::thread::spawn(move || {
            let args = git_core::head_file_args(&rel_path);
            let text = match runner.output(&dir, &args) {
                Ok(output) if output.code == 0 => Ok(Some(output.text())),
                // git's own refusal: the file is not in HEAD, or there is no commit.
                Ok(output) if output.code == 128 => Ok(None),
                Ok(output) => Err(output.error_text()),
                Err(error) => Err(error),
            };
            let _ = tx.send(WorkspaceMessage::GitHeadLoaded { path: doc, request, text });
        });
    }

    /// After a Git poll: HEAD text changes only with HEAD, the branch or the
    /// active document, and `history_changed` covers the first two. A read
    /// that failed is tried again.
    pub fn refresh_active_git_head_if_changed(&mut self, history_changed: bool) {
        if history_changed || self.git_head_retry || self.git_head_doc != self.active_document_url {
            self.refresh_active_git_head();
        }
    }

    /// A read that failed (a dropped connection, a spawn error) keeps the
    /// markers as they are and is tried again at the next Git poll.
    pub fn apply_git_head_loaded(&mut self, path: PathBuf, request: u64, text: Result<Option<String>, String>) -> bool {
        if request != self.git_head_request.get() || self.active_document_url.as_ref() != Some(&path) {
            return false;
        }
        let Ok(text) = text else {
            self.git_head_retry = true;
            return false;
        };
        let changed = self.git_head_text != text;
        self.git_head_text = text;
        changed
    }

    /// `runGit` — sequential steps inside the repository; first failure
    /// wins. Remote ops pull afterward, so device-side writes
    /// (checkout, switch, pull) reach the mirror and open editors.
    fn git_operation(&mut self, steps: Vec<Vec<String>>, clear_commit: bool) {
        self.git_operation_with_rollback(steps, None, None, None, None, clear_commit);
    }

    fn git_operation_with_rollback(
        &mut self,
        steps: Vec<Vec<String>>,
        rollback: Option<Vec<String>>,
        guard: Option<git_core::RowGuard>,
        confirmed: Option<GitRowSnapshot>,
        commit_guard: Option<(Arc<git_core::GitStatus>, Option<git_core::CommitGuardState>)>,
        clear_commit: bool,
    ) {
        if self.git_busy { return; }
        let Some(root) = self.git_status.as_ref().map(|s| s.root.clone()) else {
            return;
        };
        let Some(tx) = self.sink() else { return };
        self.git_busy = true;
        self.git_error = None;
        self.invalidate_git_refresh();
        let context = self.git_context();
        // Index/ref-only commands cannot rewrite the saved worktree.
        let needs_pull = steps.iter().any(|args| git_rewrites_worktree(args));
        let runner = GitRunner::for_workspace(self.remote.as_ref());
        std::thread::spawn(move || {
            let refusal = guard_refusal(&runner, &root, guard.as_ref())
                .or_else(|| nested_repository_refusal(&runner, &root, &steps, guard.as_ref()))
                .or_else(|| non_empty_directory_discard_refusal(&runner, &root, &steps, guard.as_ref()))
                .or_else(|| confirmed.and_then(|confirmed| confirmed.refusal(&runner, &root, guard.as_ref()?)))
                .or_else(|| {
                    commit_guard.as_ref().and_then(|(expected, state)| {
                        commit_guard_refusal(&runner, &root, expected, state.as_ref())
                    })
                });
            if let Some(error) = refusal {
                let _ = tx.send(WorkspaceMessage::GitOpFinished { context, error: Some(error), clear_commit });
                return;
            }
            let mut error = None;
            for (index, args) in steps.iter().enumerate() {
                if let Err(e) = runner.run(&root, args) {
                    if index > 0 {
                        if let Some(rollback) = &rollback {
                            let _ = runner.run(&root, rollback);
                        }
                    }
                    error = Some(e);
                    break;
                }
            }
            if needs_pull { report_pull(&tx, &runner); }
            let _ = tx.send(WorkspaceMessage::GitOpFinished {
                context,
                error,
                clear_commit,
            });
        });
    }

    /// `gitOperationAny` — argv candidates tried in order until one exits 0
    /// (`restore --staged` → `reset HEAD`). `no_head` runs last, and only on a
    /// repository with no commit; with a HEAD the first error is reported.
    /// Runs the first candidate whose commands all succeed, in order.
    fn git_operation_any(&mut self, candidates: Vec<Vec<Vec<String>>>, no_head: Vec<String>, guard: Option<git_core::RowGuard>) {
        if self.git_busy { return; }
        let Some(root) = self.git_status.as_ref().map(|s| s.root.clone()) else {
            return;
        };
        let Some(tx) = self.sink() else { return };
        self.git_busy = true;
        self.git_error = None;
        self.invalidate_git_refresh();
        let context = self.git_context();
        let runner = GitRunner::for_workspace(self.remote.as_ref());
        std::thread::spawn(move || {
            if let Some(error) = guard_refusal(&runner, &root, guard.as_ref()) {
                let _ = tx.send(WorkspaceMessage::GitOpFinished { context, error: Some(error), clear_commit: false });
                return;
            }
            let mut error = None;
            for commands in &candidates {
                match commands.iter().try_for_each(|args| runner.run(&root, args).map(drop)) {
                    Ok(_) => {
                        error = None;
                        break;
                    }
                    Err(e) => error = error.or(Some(e)),
                }
            }
            // Only git itself saying "no HEAD" (exit 1) means there is no
            // commit; a dropped connection must not unstage by deleting.
            let no_commit = || {
                runner.output(&root, &git_core::head_exists_args().map(String::from)).is_ok_and(|probe| probe.code == 1)
            };
            if error.is_some() && no_commit() {
                error = runner.run(&root, &no_head).err();
            }
            let _ = tx.send(WorkspaceMessage::GitOpFinished {
                context,
                error,
                clear_commit: false,
            });
        });
    }

    pub fn git_stage(&mut self, change: &GitChange) {
        let stage = vec![git_core::stage_change_args(change)];
        let guard = self.git_status.as_deref().map(|shown| git_core::row_guard(change, shown));
        self.git_operation_with_rollback(stage, None, guard, None, None, false);
    }

    pub fn git_unstage(&mut self, change: &GitChange) {
        self.git_operation_any(vec![
            vec![git_core::unstage_args(change)],
            vec![git_core::unstage_fallback_args(change)],
        ], git_core::unstage_no_head_args(&change.path).to_vec(), Some(git_core::unstage_guard(change)));
    }

    pub fn git_stage_all(&mut self) {
        self.git_operation(
            vec![git_core::stage_all_args().map(String::from).to_vec()],
            false,
        );
    }

    pub fn git_unstage_all(&mut self) {
        let Some(status) = self.git_status.as_ref() else {
            return;
        };
        let (Some(staged_args), Some(fallback_args)) =
            (git_core::unstage_all_staged_args(status), git_core::unstage_all_fallback_args(status))
        else {
            return;
        };
        let no_head = git_core::unstage_all_no_head_args().map(String::from).to_vec();
        self.git_operation_any(vec![staged_args, fallback_args], no_head, None);
    }

    pub fn git_commit(&mut self) {
        if let Some(hidden) = self
            .git_status
            .as_ref()
            .map(|status| status.hidden_in_commit())
            .filter(|&n| n > 0)
        {
            self.git_error = Some(format!(
                "{hidden} changed file(s) have names Pitex cannot show, so a commit here could include them unseen. Commit from a terminal."
            ));
            return;
        }
        let Some((status, steps, rollback)) = self.git_status.as_ref().and_then(|status| {
            let steps = git_core::commit_steps(status, &self.git_commit_message)?;
            Some((
                status.clone(),
                steps,
                git_core::commit_failure_rollback_args(status),
            ))
        }) else {
            return;
        };
        let commit_state = lookup_commit_guard_state(&status);
        self.git_operation_with_rollback(
            steps,
            rollback,
            None,
            None,
            Some((status, commit_state)),
            true,
        );
    }

    pub fn git_pull(&mut self) {
        self.git_operation(
            vec![git_core::pull_args().map(String::from).to_vec()],
            false,
        );
    }
    pub fn git_push(&mut self) {
        self.git_operation(
            vec![git_core::push_args().map(String::from).to_vec()],
            false,
        );
    }
    pub fn git_sync(&mut self) {
        self.git_operation(
            vec![
                git_core::pull_args().map(String::from).to_vec(),
                git_core::push_args().map(String::from).to_vec(),
            ],
            false,
        );
    }

    pub fn git_stash_push(&mut self) {
        let msg = self.git_commit_message.clone();
        self.git_operation(vec![git_core::stash_push_args(&msg)], false);
    }

    pub fn git_stash_pop(&mut self, entry: &git_core::GitStashEntry) {
        self.git_stash_verified(entry.clone(), true);
    }

    pub fn git_stash_drop(&mut self, entry: &git_core::GitStashEntry) {
        self.git_stash_verified(entry.clone(), false);
    }

    fn git_stash_verified(&mut self, entry: git_core::GitStashEntry, pop: bool) {
        if self.git_busy { return; }
        let Some(root) = self.git_status.as_ref().map(|s| s.root.clone()) else {
            return;
        };
        let Some(tx) = self.sink() else { return };
        self.git_busy = true;
        self.git_error = None;
        self.invalidate_git_refresh();
        let context = self.git_context();
        let runner = GitRunner::for_workspace(self.remote.as_ref());
        let stale_msg = crate::l10n::tr(self.language, "git.stash_stale");
        std::thread::spawn(move || {
            let result = if pop {
                run_verified_stash_pop(&root, &runner, &entry, &stale_msg)
            } else {
                run_verified_stash_drop(&root, &runner, &entry, &stale_msg)
            };
            if pop { report_pull(&tx, &runner); }
            let _ = tx.send(WorkspaceMessage::GitOpFinished {
                context,
                error: result.err(),
                clear_commit: false,
            });
        });
    }

    /// Accept Ours/Theirs. A file edited since the conflict is only replaced
    /// with `confirmed`, the row as it was when the user was asked, and a copy
    /// of its text is kept.
    pub fn git_resolve_conflict(&mut self, change: &GitChange, ours: bool, confirmed: Option<GitRowSnapshot>) {
        if self.git_busy { return; }
        let Some(shown) = self.git_status.as_deref() else { return };
        let Some(tx) = self.sink() else { return };
        let (root, guard) = (shown.root.clone(), git_core::row_guard(change, shown));
        self.git_busy = true;
        self.git_error = None;
        self.invalidate_git_refresh();
        let context = self.git_context();
        let runner = GitRunner::for_workspace(self.remote.as_ref());
        let change = change.clone();
        let language = self.language;
        std::thread::spawn(move || {
            let path = &change.path;
            let mut kept = None;
            let steps = match guard_refusal(&runner, &root, Some(&guard)) {
                Some(error) => Err(error),
                None => conflict_steps_inner(&runner, &root, &guard, path, ours),
            };
            let steps = match (steps, confirmed) {
                (Ok((steps, _)), _)
                    if steps[0][0] == "update-index"
                        || (steps[0][0] == "rm"
                            && steps[0].get(1).map(String::as_str) == Some("--cached")) =>
                {
                    Ok(steps)
                }
                (Ok((steps, true)), None)
                    if !non_empty_dirs(&runner, &root, &[path])
                        .unwrap_or_default()
                        .is_empty() =>
                {
                    // Submodule conflict whose folder was already verified clean by `submodule_work_args`.
                    Ok(steps)
                }
                (Ok(_), None) if conflict_was_edited(&runner, &root, path) => {
                    let baseline = row_snapshot(&runner, &root, &guard);
                    let snapshot = GitRowSnapshot { root, baseline };
                    let _ = tx.send(WorkspaceMessage::GitResolveConfirm { context, change, ours, snapshot });
                    return;
                }
                (Ok((steps, _)), Some(confirmed)) => match confirmed.refusal(&runner, &root, &guard) {
                    Some(error) => Err(error),
                    None => keep_working_file(&runner, &root, path)
                        .map(|copy| {
                            kept = copy;
                            steps
                        })
                        .map_err(|error| crate::l10n::tr1(language, "git.resolve_copy_failed", &error)),
                },
                (Ok((steps, _)), None) => Ok(steps),
                (Err(error), _) => Err(error),
            };
            let error = match steps {
                Ok(steps) => {
                    let error = steps.iter().find_map(|args| runner.run(&root, args).err());
                    if error.is_none() && steps[0][0] == "update-index" {
                        let _ = tx.send(WorkspaceMessage::GitSubmoduleChosen(path.clone()));
                    }
                    report_pull(&tx, &runner);
                    error
                }
                Err(error) => Some(error),
            };
            if let Some(copy) = kept {
                let _ = tx.send(WorkspaceMessage::GitReplacedKept(copy));
            }
            let _ = tx.send(WorkspaceMessage::GitOpFinished { context, error, clear_commit: false });
        });
    }

    pub fn blame_line(&mut self, line_1based: usize) {
        let request = self.git_blame_request.get().wrapping_add(1);
        self.git_blame_request.set(request);
        let Some(doc) = self.active_document_url.clone() else {
            self.active_line_blame = None;
            return;
        };
        let is_clean = self
            .document_snapshot
            .as_ref()
            .is_some_and(|s| s.save_state == document_session_core::DocumentSaveState::Clean);
        if !is_clean {
            self.active_line_blame = Some(crate::l10n::tr(self.language, "git.blame_unsaved"));
            return;
        }
        let Some(tx) = self.sink() else { return };
        let (dir, rel_path) = if let Some(remote) = self.remote.as_ref() {
            let Some(local_root) = self.project_url.as_ref() else { return };
            let Some(rel) = doc.strip_prefix(local_root).ok().and_then(Path::to_str) else { return };
            (remote.project.remote_root.clone(), format!("./{}", rel.replace('\\', "/")))
        } else {
            let Some((parent, name)) = native_parent_and_name(&doc) else { return };
            (parent.to_owned(), format!("./{name}"))
        };
        let lang = self.language;
        let runner = GitRunner::for_workspace(self.remote.as_ref());
        std::thread::spawn(move || {
            let args = git_core::blame_line_args(&rel_path, line_1based);
            let text = runner
                .run(&dir, &args)
                .ok()
                .and_then(|raw| git_core::parse_blame_porcelain(&raw))
                .map(|info| {
                    if info.uncommitted {
                        crate::l10n::tr(lang, "git.blame_uncommitted")
                    } else {
                        let date = format_unix_date(info.timestamp);
                        format!("{} ({}, {}) — {}", info.author, info.hash, date, info.summary)
                    }
                });
            let _ = tx.send(WorkspaceMessage::GitBlameLoaded { path: doc, request, text });
        });
    }

    pub fn apply_git_blame_loaded(&mut self, path: PathBuf, request: u64, text: Option<String>) -> bool {
        let is_clean = self
            .document_snapshot
            .as_ref()
            .is_some_and(|s| s.save_state == document_session_core::DocumentSaveState::Clean);
        if !is_clean
            || request != self.git_blame_request.get()
            || self.active_document_url.as_ref() != Some(&path)
        {
            return false;
        }
        self.active_line_blame = text;
        true
    }
}

/// Verify `entry.reference` still resolves to `entry.oid` before dropping so a
/// newly pushed stash in another terminal can never be dropped by stale ordinal.
fn verify_stash_selector(
    root: &str,
    runner: &GitRunner,
    entry: &git_core::GitStashEntry,
    stale_msg: &str,
) -> Result<(), String> {
    if entry.oid.is_empty() {
        return Err(stale_msg.to_string());
    }
    let actual = runner
        .run(root, &git_core::stash_rev_parse_args(&entry.reference))
        .map_err(|_| stale_msg.to_string())?;
    if actual.trim() != entry.oid {
        return Err(stale_msg.to_string());
    }
    Ok(())
}

fn parse_stash_ordinal(reference: &str) -> Option<usize> {
    reference
        .strip_prefix("stash@{")?
        .strip_suffix('}')?
        .parse::<usize>()
        .ok()
}

struct LockFileGuard {
    path: PathBuf,
    armed: bool,
}

impl LockFileGuard {
    fn acquire(path: PathBuf) -> Result<(Self, std::fs::File), String> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .map_err(|e| e.to_string())?;
        Ok((Self { path, armed: true }, file))
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for LockFileGuard {
    fn drop(&mut self) {
        if self.armed {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

fn resolve_git_path(root: &str, runner: &GitRunner, rel: &str) -> Result<PathBuf, String> {
    let args = vec!["rev-parse".into(), "--git-path".into(), rel.into()];
    let raw = runner.run(root, &args)?;
    let path = PathBuf::from(raw.trim());
    Ok(if path.is_absolute() {
        path
    } else {
        Path::new(root).join(path)
    })
}

/// Atomically compare-and-delete `entry` from `refs/stash` so a concurrent
/// `git stash push` that shifts ordinals can never cause the wrong stash to be dropped.
fn atomic_stash_drop(
    root: &str,
    runner: &GitRunner,
    entry: &git_core::GitStashEntry,
    stale_msg: &str,
) -> Result<(), String> {
    use std::io::Write;

    if entry.oid.is_empty() {
        return Err(stale_msg.to_string());
    }
    let Some(ordinal) = parse_stash_ordinal(&entry.reference) else {
        return Err(stale_msg.to_string());
    };

    // Fast path (atomic on both local and remote, files and reftable backends):
    // when this is the sole stash entry, `git update-ref -d refs/stash <oid>`
    // atomically verifies `refs/stash == <oid>` and deletes both the ref and its log.
    let list_raw = runner.run(
        root,
        &["stash".into(), "list".into(), "--format=%H".into()],
    )?;
    let oids: Vec<&str> = list_raw.lines().filter(|l| !l.trim().is_empty()).collect();
    if oids.get(ordinal).copied() != Some(entry.oid.as_str()) {
        return Err(stale_msg.to_string());
    }
    if oids.len() == 1 {
        let args = vec![
            "update-ref".into(),
            "-d".into(),
            "refs/stash".into(),
            entry.oid.clone(),
        ];
        return runner
            .run(root, &args)
            .map(|_| ())
            .map_err(|_| stale_msg.to_string());
    }

    // Multi-stash local files backend: acquire Git's own `refs/stash.lock`
    // (`O_CREAT | O_EXCL`), re-verify the ordinal's OID inside the lock, and
    // atomically rewrite `logs/refs/stash` (and `refs/stash` when dropping stash@{0}).
    if !runner.is_remote() {
        let refs_path = resolve_git_path(root, runner, "refs/stash")?;
        let logs_path = resolve_git_path(root, runner, "logs/refs/stash")?;
        if logs_path.is_file() {
            let refs_lock_path = PathBuf::from(format!("{}.lock", refs_path.display()));
            let (mut refs_lock, mut refs_lock_file) = LockFileGuard::acquire(refs_lock_path)
                .map_err(|_| stale_msg.to_string())?;
            let content = std::fs::read_to_string(&logs_path).map_err(|e| e.to_string())?;
            let lines: Vec<&str> = content.lines().filter(|l| !l.is_empty()).collect();
            if ordinal >= lines.len() {
                return Err(stale_msg.to_string());
            }
            let target_idx = lines.len() - 1 - ordinal;
            fn split_oids(line: &str) -> Option<(&str, &str, &str)> {
                let (old_oid, rest) = line.split_once(' ')?;
                let (new_oid, tail) = rest.split_once(' ')?;
                Some((old_oid, new_oid, tail))
            }
            let Some((removed_old_oid, removed_new_oid, _)) = split_oids(lines[target_idx]) else {
                return Err(stale_msg.to_string());
            };
            if removed_new_oid != entry.oid {
                return Err(stale_msg.to_string());
            }
            if ordinal == 0 && refs_path.is_file() {
                let current_tip = std::fs::read_to_string(&refs_path).map_err(|e| e.to_string())?;
                if current_tip.trim() != entry.oid {
                    return Err(stale_msg.to_string());
                }
            }
            let mut updated: Vec<String> = Vec::with_capacity(lines.len().saturating_sub(1));
            for (i, line) in lines.iter().enumerate() {
                if i == target_idx {
                    continue;
                }
                if i == target_idx + 1 {
                    let Some((_, new_oid, tail)) = split_oids(line) else {
                        return Err(stale_msg.to_string());
                    };
                    updated.push(format!("{removed_old_oid} {new_oid} {tail}"));
                } else {
                    updated.push((*line).to_string());
                }
            }
            if updated.is_empty() {
                drop(refs_lock_file);
                drop(refs_lock);
                let args = vec![
                    "update-ref".into(),
                    "-d".into(),
                    "refs/stash".into(),
                    entry.oid.clone(),
                ];
                return runner
                    .run(root, &args)
                    .map(|_| ())
                    .map_err(|_| stale_msg.to_string());
            }
            let logs_lock_path = PathBuf::from(format!("{}.lock", logs_path.display()));
            let (mut logs_lock, mut logs_lock_file) = LockFileGuard::acquire(logs_lock_path)
                .map_err(|_| stale_msg.to_string())?;
            for line in &updated {
                writeln!(logs_lock_file, "{line}").map_err(|e| e.to_string())?;
            }
            logs_lock_file.flush().map_err(|e| e.to_string())?;
            drop(logs_lock_file);
            std::fs::rename(&logs_lock.path, &logs_path).map_err(|e| e.to_string())?;
            logs_lock.disarm();
            if ordinal == 0 {
                let Some((_, new_tip_oid, _)) = split_oids(updated.last().unwrap()) else {
                    return Err(stale_msg.to_string());
                };
                writeln!(refs_lock_file, "{new_tip_oid}").map_err(|e| e.to_string())?;
                refs_lock_file.flush().map_err(|e| e.to_string())?;
                drop(refs_lock_file);
                std::fs::rename(&refs_lock.path, &refs_path).map_err(|e| e.to_string())?;
                refs_lock.disarm();
            }
            return Ok(());
        }
    }

    // A remote repository or a non-files ref backend: one git process on the
    // device verifies the entry and drops it.
    runner
        .run(root, &git_core::verified_stash_drop_args(&entry.reference, &entry.oid))
        .map(|_| ())
        .map_err(|_| stale_msg.to_string())
}

fn run_verified_stash_drop(
    root: &str,
    runner: &GitRunner,
    entry: &git_core::GitStashEntry,
    stale_msg: &str,
) -> Result<(), String> {
    atomic_stash_drop(root, runner, entry, stale_msg)
}

fn run_verified_stash_pop(
    root: &str,
    runner: &GitRunner,
    entry: &git_core::GitStashEntry,
    stale_msg: &str,
) -> Result<(), String> {
    verify_stash_selector(root, runner, entry, stale_msg)?;
    runner.run(root, &git_core::stash_apply_args(&entry.oid))?;
    atomic_stash_drop(root, runner, entry, stale_msg)
}

/// Convert Unix seconds to `YYYY-MM-DD` (Howard Hinnant's civil-from-days).
fn format_unix_date(ts: i64) -> String {
    let z = ts.div_euclid(86_400) + 719_468;
    let era = z.div_euclid(146_097);
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = y + if m <= 2 { 1 } else { 0 };
    format!("{y:04}-{m:02}-{d:02}")
}

impl WorkspaceModel {
    pub fn git_switch(&mut self, branch: &str) {
        self.git_operation(vec![git_core::switch_args(branch).to_vec()], false);
    }
    /// `at` pins the start point — the graph context menu branches off
    /// the selected commit, like VSCode's "Create Branch…" there.
    pub fn git_create_branch(&mut self, name: &str, at: Option<&str>) {
        let name = name.trim();
        if name.is_empty() {
            return;
        }
        self.git_operation(vec![git_core::create_branch_args(name, at)], false);
    }

    pub fn git_discard(&mut self, change: &GitChange) {
        self.git_discard_confirmed(change, None);
    }

    /// The read that captures what `change` holds before its Discard
    /// confirmation prompt can be answered; it hashes every file under the
    /// row, so run it off the GTK thread. `git_discard_confirmed` refuses
    /// unless the files, symlinks, and index entries under the row are still
    /// identical.
    pub fn git_row_snapshot(&self, change: &GitChange) -> Option<impl FnOnce() -> GitRowSnapshot + Send + 'static> {
        let shown = self.git_status.as_deref()?;
        let guard = git_core::row_guard(change, shown);
        let root = shown.root.clone();
        let runner = GitRunner::for_workspace(self.remote.as_ref());
        Some(move || {
            let baseline = row_snapshot(&runner, &root, &guard);
            GitRowSnapshot { root, baseline }
        })
    }

    pub fn git_discard_confirmed(&mut self, change: &GitChange, confirmed: Option<GitRowSnapshot>) {
        self.git_operation_with_rollback(
            git_core::discard_steps(change),
            git_core::discard_rollback_args(change),
            self.git_status.as_deref().map(|shown| git_core::row_guard(change, shown)),
            confirmed,
            None,
            false,
        );
    }

    /// `git init` at the project root — `remote_root` on the device for a
    /// remote workspace.
    pub fn git_init(&mut self) {
        if self.git_busy { return; }
        let Some(tx) = self.sink() else { return };
        let Some(root) = self.project_url.clone() else {
            return;
        };
        self.git_busy = true;
        self.git_error = None;
        self.invalidate_git_refresh();
        let context = self.git_context();
        let runner = GitRunner::for_workspace(self.remote.as_ref());
        std::thread::spawn(move || {
            let error = runner
                .run_in(&root, git_core::init_args().map(String::from).as_slice())
                .err();
            let _ = tx.send(WorkspaceMessage::GitOpFinished {
                context,
                error,
                clear_commit: false,
            });
        });
    }

    /// `suggestCommitMessage()` — the "Suggest" half of the commit box: a
    /// one-shot `pi --print` run with the pending diff inline. A dedicated
    /// subprocess (like ghost completion) keeps the chat transcript and any
    /// in-flight ask untouched; failures surface in the panel's error line.
    pub fn git_suggest_message(&mut self) {
        let Some(status) = self.git_status.clone() else {
            return;
        };
        if self.git_suggest_busy {
            return;
        }
        let Some(tx) = self.sink() else { return };
        self.git_suggest_busy = true;
        self.git_error = None;
        let context = self.git_context();
        let runner = GitRunner::for_workspace(self.remote.as_ref());
        // pi runs locally — its working directory is the mirror, since a
        // remote `status.root` does not exist on this filesystem.
        let work_dir = self.project_url.clone();
        std::thread::spawn(move || {
            let result = suggest_commit_message(&status, work_dir.as_deref(), &runner);
            let _ = tx.send(WorkspaceMessage::GitSuggestFinished { context, result });
        });
    }

    /// "Compare with latexdiff…" — marks up the main document's saved
    /// working tree against `commit` and typesets the result on a worker;
    /// `GitLatexdiffFinished` opens the PDF. Local projects only: the
    /// TeX tools and the old revision live on this machine.
    pub fn git_latexdiff(&mut self, commit: &git_core::GitCommit, store: &SettingsStore) -> Result<(), &'static str> {
        if self.git_busy { return Ok(()); }
        if self.remote.is_some() { return Err("git.latexdiff_remote"); }
        let Some(main) = self.build_source_url() else { return Err("git.latexdiff_no_main") };
        let Some((dir, name)) = native_parent_and_name(&main) else {
            return Err("git.latexdiff_no_main");
        };
        let (dir, name) = (PathBuf::from(dir), name.to_owned());
        let Some(tx) = self.sink() else { return Ok(()) };
        self.git_busy = true;
        self.git_error = None;
        let context = self.git_context();
        let rev = commit.hash.clone();
        let engine = git_core::latexdiff_engine(
            self.exact_equation_profile(store).map(|profile| profile.engine.raw_value()),
            store.settings.build.build_command(&self.build_command_text),
            self.main_magic_comments().engine.and_then(ExactEquationEngine::from_stage).map(ExactEquationEngine::raw_value),
        );
        std::thread::spawn(move || {
            let result = run_latexdiff(&dir, &name, &rev, engine);
            let _ = tx.send(WorkspaceMessage::GitLatexdiffFinished { context, result });
        });
        Ok(())
    }

    /// The local path of `change` when it lies inside the open project (the
    /// mirror for SSH), or `None` for a sibling folder in a parent Git
    /// repository.
    fn git_change_project_path(&self, change: &GitChange) -> Option<PathBuf> {
        let root = &self.git_status.as_ref()?.root;
        let path = match &self.remote {
            Some(remote) => remote.sync.mirror.local_path(root, &change.path)?,
            None => PathBuf::from(root).join(&change.path),
        };
        path.starts_with(self.project_url.as_ref()?).then_some(path)
    }

    /// The path the Changes row's open button leads to: a source file of the
    /// open project that still exists. A cheap check, since every bound row
    /// runs it.
    pub fn git_change_openable_path(&self, change: &GitChange) -> Option<PathBuf> {
        let path = self.git_change_project_path(change)?;
        (change.kind != GitChangeKind::Deleted && !change.path.ends_with('/') && Self::is_source_file(&path)).then_some(path)
    }

    /// `openGitChange` — open the file at its repo-relative path. A remote
    /// `root` is a device path, so the change maps back into the mirror;
    /// other paths report why they cannot open.
    pub fn git_open_change(&mut self, change: &GitChange) {
        if self.git_status.is_none() {
            return;
        }
        let Some(path) = self.git_change_openable_path(change) else {
            self.git_error = Some(if self.git_change_project_path(change).is_some() {
                format!("Cannot open '{}': Pitex opens only text sources of a project.", change.path)
            } else {
                format!("Cannot open '{}': it is outside the open project.", change.path)
            });
            return;
        };
        let Some(tx) = self.sink() else { return };
        self.activate_document(path, tx);
    }

    /// `toggleGitCommit` — a graph row's disclosure: the first expansion
    /// fetches the commit's `--name-status` list on a worker.
    pub fn git_toggle_commit(&mut self, commit: &git_core::GitCommit) {
        if self.git_expanded_commits.contains(&commit.full_hash) {
            self.git_expanded_commits.remove(&commit.full_hash);
            return;
        }
        self.git_expanded_commits.insert(commit.full_hash.clone());
        if self.git_commit_files.contains_key(&commit.full_hash) || self.git_commit_files_busy.contains(&commit.full_hash) {
            return;
        }
        let Some(root) = self.git_status.as_ref().map(|s| s.root.clone()) else {
            return;
        };
        let Some(tx) = self.sink() else { return };
        self.git_commit_files_busy.insert(commit.full_hash.clone());
        let hash = commit.full_hash.clone();
        let key = commit.full_hash.clone();
        let context = self.git_context();
        let runner = GitRunner::for_workspace(self.remote.as_ref());
        std::thread::spawn(move || {
            let files = runner
                .run(&root, git_core::commit_files_args(&hash).as_slice())
                .map(|raw| git_core::parse_commit_files(&raw));
            let _ = tx.send(WorkspaceMessage::GitCommitFilesLoaded {
                context,
                hash: key,
                root,
                files,
            });
        });
    }

    /// A list that could not be read is not kept: the row folds up with the
    /// error shown, and expanding it again reads the list again.
    pub fn apply_git_commit_files_loaded(
        &mut self,
        context: GitWorkspaceContext,
        hash: String,
        root: String,
        files: Result<Vec<GitCommitFile>, String>,
    ) {
        if context != self.git_context() || self.git_status.as_ref().map(|s| s.root.as_str()) != Some(root.as_str()) {
            return;
        }
        self.git_commit_files_busy.remove(&hash);
        match files {
            Ok(files) => {
                self.git_commit_files.insert(hash, files);
            }
            Err(error) => {
                self.git_expanded_commits.remove(&hash);
                self.git_error = Some(error);
            }
        }
    }

    /// `openGitDiff(_:file:)` — clicking a file under a commit opens its
    /// diff over the editor area.
    pub fn git_open_commit_diff(&mut self, commit: &git_core::GitCommit, file: GitCommitFile) {
        let Some(root) = self.git_status.as_ref().map(|s| s.root.clone()) else {
            return;
        };
        let Some(tx) = self.sink() else { return };
        let id = self.next_git_diff_id();
        self.git_diff = Some(GitDiff {
            id,
            source: GitDiffSource::Commit(commit.clone()),
            file: Some(file.clone()),
            sections: None,
            error: None,
        });
        let hash = commit.full_hash.clone();
        let context = self.git_context();
        let cache = self.git_cache.clone();
        let cancel = self.git_diff_cancel.borrow().as_ref().unwrap().clone();
        let runner = GitRunner::for_workspace(self.remote.as_ref());
        std::thread::spawn(move || {
            let result = collect_commit_diff(&runner, &root, &context, &cache, &hash, Some(file), &cancel);
            let _ = tx.send(WorkspaceMessage::GitDiffLoaded { context, id, root, result });
        });
    }

    /// `openGitDiff(_:)` — the context menu's "Open Changes": the whole
    /// commit as a multi-file diff, like VSCode's multi-diff editor.
    pub fn git_open_commit_full_diff(&mut self, commit: &git_core::GitCommit) {
        let Some(root) = self.git_status.as_ref().map(|s| s.root.clone()) else {
            return;
        };
        let Some(tx) = self.sink() else { return };
        let id = self.next_git_diff_id();
        self.git_diff = Some(GitDiff {
            id,
            source: GitDiffSource::Commit(commit.clone()),
            file: None,
            sections: None,
            error: None,
        });
        let hash = commit.full_hash.clone();
        let context = self.git_context();
        let cache = self.git_cache.clone();
        let cancel = self.git_diff_cancel.borrow().as_ref().unwrap().clone();
        let runner = GitRunner::for_workspace(self.remote.as_ref());
        std::thread::spawn(move || {
            let result = collect_commit_diff(&runner, &root, &context, &cache, &hash, None, &cancel);
            let _ = tx.send(WorkspaceMessage::GitDiffLoaded { context, id, root, result });
        });
    }

    /// `openGitWorkingDiff` — clicking a Changes row opens its
    /// working-tree diff the same way; the row's ↗ button still opens
    /// the file itself. Remote diffs read the last explicitly saved files.
    pub fn git_open_working_diff(&mut self, change: &GitChange) {
        let Some(root) = self.git_status.as_ref().map(|s| s.root.clone()) else {
            return;
        };
        let Some(tx) = self.sink() else { return };
        let is_untracked_dir =
            change.kind == GitChangeKind::Untracked && change.path.ends_with('/');
        let file = (!is_untracked_dir).then(|| GitCommitFile {
            path: change.path.clone(),
            original_path: None,
            kind: change.kind,
        });
        let id = self.next_git_diff_id();
        self.git_diff = Some(GitDiff {
            id,
            source: GitDiffSource::WorkingTree {
                staged: change.staged,
            },
            file,
            sections: None,
            error: None,
        });
        let change = change.clone();
        let context = self.git_context();
        let cancel = self.git_diff_cancel.borrow().as_ref().unwrap().clone();
        let runner = GitRunner::for_workspace(self.remote.as_ref());
        std::thread::spawn(move || {
            let result = collect_working_diff(&runner, &root, &change, &cancel);
            let _ = tx.send(WorkspaceMessage::GitDiffLoaded { context, id, root, result });
        });
    }

    /// `closeGitDiff` — the diff overlay's close button.
    pub fn git_close_diff(&mut self) {
        if let Some(cancel) = self.git_diff_cancel.borrow_mut().take() { cancel.cancel(); }
        let old = self.git_diff.take();
        if old.is_some() { std::thread::spawn(move || drop(old)); }
    }

    /// `openGitDiff*` sessions get a monotonically increasing id — the
    /// dispatch drops worker results for superseded sessions (the Swift
    /// `gitDiff?.source == …` guards).
    fn next_git_diff_id(&self) -> u64 {
        let id = self.git_diff_seq.get() + 1;
        self.git_diff_seq.set(id);
        if let Some(cancel) = self.git_diff_cancel.replace(Some(build_core::CancellationToken::new())) { cancel.cancel(); }
        id
    }
}

impl AppState {
    /// `refreshGit()` — repo detection, status, branches, and log on a
    /// worker; the `GitRefreshed` message applies the result.
    pub fn refresh_git(&self) {
        self.model.refresh_git();
    }

    pub fn git_stage(&mut self, change: &GitChange) {
        self.model.git_stage(change);
        self.refresh_git_panel();
    }

    pub fn git_unstage(&mut self, change: &GitChange) {
        self.model.git_unstage(change);
        self.refresh_git_panel();
    }

    pub fn git_stage_all(&mut self) {
        self.model.git_stage_all();
        self.refresh_git_panel();
    }

    pub fn git_unstage_all(&mut self) {
        self.model.git_unstage_all();
        self.refresh_git_panel();
    }

    /// VSCode "Commit": staged changes only; when nothing is staged the
    /// button commits the tracked changes (`git_core::commit_steps`).
    pub fn git_commit(&mut self) {
        self.model.git_commit();
        self.refresh_git_panel();
    }

    pub fn git_pull(&mut self) {
        self.model.git_pull();
        self.refresh_git_panel();
    }
    pub fn git_push(&mut self) {
        self.model.git_push();
        self.refresh_git_panel();
    }
    pub fn git_sync(&mut self) {
        self.model.git_sync();
        self.refresh_git_panel();
    }
    pub fn git_stash_push(&mut self) {
        self.model.git_stash_push();
        self.refresh_git_panel();
    }
    pub fn git_stash_pop(&mut self, entry: &git_core::GitStashEntry) {
        self.model.git_stash_pop(entry);
        self.refresh_git_panel();
    }
    pub fn git_stash_drop(&mut self, entry: &git_core::GitStashEntry) {
        self.model.git_stash_drop(entry);
        self.refresh_git_panel();
    }
    pub fn git_resolve_conflict(&mut self, change: &GitChange, ours: bool, confirmed: Option<GitRowSnapshot>) {
        self.model.git_resolve_conflict(change, ours, confirmed);
        self.refresh_git_panel();
    }
    pub fn blame_current_line(&mut self) {
        use gtk4::prelude::TextBufferExt;
        let line = self.editor.as_ref().map(|e| {
            let buf = e.buffer();
            (buf.iter_at_mark(&buf.get_insert()).line().max(0) + 1) as usize
        }).unwrap_or(1);
        self.model.blame_line(line);
        self.refresh_blame_footer();
    }
    pub fn git_switch(&mut self, branch: &str) {
        self.model.git_switch(branch);
        self.refresh_git_panel();
    }
    /// `at` pins the start point — the graph context menu branches off
    /// the selected commit, like VSCode's "Create Branch…" there.
    pub fn git_create_branch(&mut self, name: &str, at: Option<&str>) {
        self.model.git_create_branch(name, at);
        self.refresh_git_panel();
    }

    /// See `git_core::discard_steps`.
    pub fn git_discard(&mut self, change: &GitChange, confirmed: Option<GitRowSnapshot>) {
        self.model.git_discard_confirmed(change, confirmed);
        self.refresh_git_panel();
    }

    /// `git init` at the project root — the panel's only op when the
    /// project is not yet a repository.
    pub fn git_init(&mut self) {
        self.model.git_init();
        self.refresh_git_panel();
    }

    /// `suggestCommitMessage()` — the "Suggest" half of the commit box: a
    /// one-shot `pi --print` run with the pending diff inline. A dedicated
    /// subprocess (like ghost completion) keeps the chat transcript and any
    /// in-flight ask untouched; failures surface in the panel's error line.
    pub fn git_suggest_message(&mut self) {
        self.model.git_suggest_message();
        self.refresh_git_commit_button();
    }

    /// `openGitChange` — open the file at its repo-relative path.
    pub fn git_open_change(&mut self, change: &GitChange) {
        self.model.git_open_change(change);
        self.refresh_git_diff();
        self.refresh_git_panel();
    }

    pub fn git_latexdiff(&mut self, commit: &git_core::GitCommit) {
        if let Err(key) = self.model.git_latexdiff(commit, &self.store) {
            self.model.git_error = Some(crate::l10n::tr(self.language, key));
        }
        self.refresh_git_panel();
    }

    /// `toggleGitCommit` — a graph row's disclosure: the first expansion
    /// fetches the commit's `--name-status` list on a worker.
    pub fn git_toggle_commit(&mut self, commit: &git_core::GitCommit) {
        self.model.git_toggle_commit(commit);
    }

    /// `openGitDiff(_:file:)` — clicking a file under a commit opens its
    /// diff over the editor area.
    pub fn git_open_commit_diff(&mut self, commit: &git_core::GitCommit, file: GitCommitFile) {
        self.model.git_open_commit_diff(commit, file);
        self.refresh_git_diff();
    }

    /// `openGitDiff(_:)` — the context menu's "Open Changes": the whole
    /// commit as a multi-file diff, like VSCode's multi-diff editor.
    pub fn git_open_commit_full_diff(&mut self, commit: &git_core::GitCommit) {
        self.model.git_open_commit_full_diff(commit);
        self.refresh_git_diff();
    }

    /// `openGitWorkingDiff` — clicking a Changes row opens its
    /// working-tree diff the same way; the row's ↗ button still opens
    /// the file itself.
    pub fn git_open_working_diff(&mut self, change: &GitChange) {
        self.model.git_open_working_diff(change);
        self.refresh_git_diff();
    }

    /// `closeGitDiff` — the diff overlay's close button.
    pub fn git_close_diff(&mut self) {
        self.model.git_close_diff();
        self.refresh_git_diff();
    }
}

/// Why a latexdiff comparison produced no PDF.
#[derive(Debug, PartialEq)]
pub enum LatexdiffError {
    /// The named TeX tool is not on PATH.
    Missing(&'static str),
    /// The tool ran and failed; the tail of its output.
    Failed(String),
}

/// The marked-up source is written into a fresh private temp folder, so the
/// project directory is never written or deleted; latexmk typesets it with `dir` as working directory so project inputs resolve.
/// `engine` is `git_core::latexdiff_engine`'s answer.
/// A PDF counts as success even when latexmk reports errors, since latexdiff
/// markup often trips harmless ones.
pub(crate) fn run_latexdiff(dir: &Path, main: &str, rev: &str, engine: &str) -> Result<PathBuf, LatexdiffError> {
    run_latexdiff_in(dir, main, rev, engine, &std::env::temp_dir())
}

fn run_latexdiff_in(
    dir: &Path,
    main: &str,
    rev: &str,
    engine: &str,
    temp_base: &Path,
) -> Result<PathBuf, LatexdiffError> {
    git_core::validate_latexdiff_inputs(rev, main).map_err(LatexdiffError::Failed)?;
    let outdir = create_private_latexdiff_dir_in(temp_base, rev)?;
    let Some(outdir_str) = outdir.to_str().map(str::to_owned) else {
        let _ = std::fs::remove_dir(&outdir);
        return Err(LatexdiffError::Failed("The temporary folder path is not valid UTF-8.".into()));
    };
    let diff_file = git_core::latexdiff_output(main, rev);
    let diff_path = outdir.join(&diff_file);
    // Use temporary GIT_INDEX_FILE + `git read-tree` + `git checkout-index`
    // (with symlink/unsafe-entry validation) + direct `latexdiff --flatten` on
    // all platforms so Perl `latexdiff-vc` never runs unquoted shell pipelines
    // over `$TMPDIR`, tracked symlinks are rejected, and `export-ignore` files
    // stay intact (R19L-39).
    let marked_up = mark_up_without_shell(dir, main, rev, &outdir_str, &diff_path);
    let result = marked_up.and_then(|()| {
        let compile = git_core::latexdiff_compile_args(
            engine,
            &diff_path.to_string_lossy(),
            &outdir_str,
        );
        run_tex_tool(dir, "latexmk", compile)
    });
    let pdf = outdir.join(Path::new(&diff_file).with_extension("pdf"));
    if pdf.is_file() {
        return Ok(pdf);
    }
    let _ = std::fs::remove_dir_all(&outdir);
    match result {
        Err(error) => Err(error),
        Ok(_) => Err(LatexdiffError::Failed(format!("latexmk wrote no {}", pdf.display()))),
    }
}

/// Extracts a normalized Windows volume identifier (`disk:C`, `unc:HOST:SHARE`,
/// or `vol:...`) from a Windows path string, returning `None` for POSIX or
/// drive-relative paths.
fn windows_volume_key(path: &str) -> Option<String> {
    let normalized = path.replace('/', "\\");
    if let Some(rest) = normalized
        .strip_prefix(r"\\?\UNC\")
        .or_else(|| normalized.strip_prefix(r"\\?\unc\"))
    {
        let mut parts = rest.split('\\').filter(|s| !s.is_empty());
        let server = parts.next()?.to_ascii_uppercase();
        let share = parts.next()?.to_ascii_uppercase();
        return Some(format!("unc:{server}:{share}"));
    }
    if let Some(rest) = normalized
        .strip_prefix(r"\\?\")
        .or_else(|| normalized.strip_prefix(r"\\.\"))
    {
        let bytes = rest.as_bytes();
        if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
            return Some(format!("disk:{}", (bytes[0] as char).to_ascii_uppercase()));
        }
        let head = rest.split('\\').next().unwrap_or(rest).to_ascii_uppercase();
        return (!head.is_empty()).then(|| format!("vol:{head}"));
    }
    if let Some(rest) = normalized.strip_prefix(r"\\") {
        let mut parts = rest.split('\\').filter(|s| !s.is_empty());
        let server = parts.next()?.to_ascii_uppercase();
        let share = parts.next()?.to_ascii_uppercase();
        return Some(format!("unc:{server}:{share}"));
    }
    let bytes = normalized.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return Some(format!("disk:{}", (bytes[0] as char).to_ascii_uppercase()));
    }
    None
}

/// True when `old_dir` and `work_dir` sit on different Windows volumes (e.g.
/// `C:` temp dir vs `D:\` or `\\server\share` project), where upstream
/// `latexdiff`'s `File::Spec->splitpath` drops the drive/volume prefix during
/// `--flatten`.
fn differs_in_windows_volume(old_dir: &Path, work_dir: &Path) -> bool {
    let resolve = |path: &Path| -> Option<String> {
        if let Some(key) = path.to_str().and_then(windows_volume_key) {
            return Some(key);
        }
        #[cfg(windows)]
        {
            if let Ok(cwd) = std::env::current_dir() {
                return cwd.join(path).to_str().and_then(windows_volume_key);
            }
        }
        None
    };
    match (resolve(old_dir), resolve(work_dir)) {
        (Some(a), Some(b)) => a != b,
        _ => false,
    }
}

/// Removes the `%DIF PREAMBLE EXTENSION ADDED BY LATEXDIFF` wrapper block that
/// `latexdiff --flatten` appends even when diffing a file against itself with
/// an empty `--preamble`, leaving pure flattened TeX.
fn strip_latexdiff_preamble(raw: &[u8]) -> Vec<u8> {
    const START: &[u8] = b"%DIF PREAMBLE EXTENSION ADDED BY LATEXDIFF";
    const END: &[u8] = b"%DIF END PREAMBLE EXTENSION ADDED BY LATEXDIFF";
    let mut out = Vec::with_capacity(raw.len());
    let mut skipping = false;
    for line in raw.split_inclusive(|&b| b == b'\n') {
        let trimmed = line.strip_suffix(b"\n").unwrap_or(line);
        let trimmed = trimmed.strip_suffix(b"\r").unwrap_or(trimmed);
        if !skipping && trimmed == START {
            skipping = true;
            continue;
        }
        if skipping {
            if trimmed == END {
                skipping = false;
            }
            continue;
        }
        out.extend_from_slice(line);
    }
    out
}

/// Flattens `old_main` in its own directory (so `cwd` shares the volume of
/// `old_main`, avoiding upstream `latexdiff`'s cross-drive `splitpath` bug)
/// and writes a standalone flattened TeX file into `outdir`.
fn preflatten_old_revision(old_main: &Path, outdir: &Path) -> Result<PathBuf, LatexdiffError> {
    let failed = |e: std::io::Error| LatexdiffError::Failed(format!("latexdiff: {e}"));
    let old_dir = old_main.parent().ok_or_else(|| {
        LatexdiffError::Failed("latexdiff: unpacked historical document has no parent folder.".into())
    })?;
    let old_name = old_main.file_name().and_then(|n| n.to_str()).ok_or_else(|| {
        LatexdiffError::Failed("latexdiff: unpacked historical filename is not valid UTF-8.".into())
    })?;
    let empty_preamble = outdir.join("empty-preamble.tex");
    std::fs::write(&empty_preamble, b"").map_err(failed)?;
    let args = vec![
        "--flatten".into(),
        "--no-label".into(),
        format!("--preamble={}", empty_preamble.to_string_lossy()),
        "--".into(),
        old_name.into(),
        old_name.into(),
    ];
    let flattened = run_tex_tool(old_dir, "latexdiff", args);
    let _ = std::fs::remove_file(&empty_preamble);
    let flattened = strip_latexdiff_preamble(&flattened?);
    let flat_path = outdir.join("old-flat.tex");
    std::fs::write(&flat_path, flattened).map_err(failed)?;
    Ok(flat_path)
}

/// Archives `rev` from the Git repository root, unpacks it strictly without
/// symlinks or shell commands, and runs `latexdiff --flatten` directly.
fn mark_up_without_shell(dir: &Path, main: &str, rev: &str, outdir: &str, diff_path: &Path) -> Result<(), LatexdiffError> {
    mark_up_without_shell_with_preflatten(dir, main, rev, outdir, diff_path, None)
}

fn mark_up_without_shell_with_preflatten(
    dir: &Path,
    main: &str,
    rev: &str,
    outdir: &str,
    diff_path: &Path,
    force_preflatten: Option<bool>,
) -> Result<(), LatexdiffError> {
    let failed = |e: std::io::Error| LatexdiffError::Failed(format!("latexdiff: {e}"));
    // Run from the repository root so nested manuscripts like
    // `manuscript/main.tex` with `\input{../shared/macros}` include sibling trees.
    let top_out = run_tex_tool(dir, "git", git_core::top_level_args().map(String::from).to_vec())?;
    let repo_root = git_core::parse_top_level(&top_out).map_err(LatexdiffError::Failed)?;
    let prefix_out = run_tex_tool(dir, "git", vec!["rev-parse".into(), "--show-prefix".into()])?;
    let prefix_bytes = prefix_out.strip_suffix(b"\n").unwrap_or(&prefix_out);
    let prefix_bytes = prefix_bytes.strip_suffix(b"\r").unwrap_or(prefix_bytes);
    let prefix = std::str::from_utf8(prefix_bytes)
        .map_err(|_| {
            LatexdiffError::Failed("The document folder path inside Git is not valid UTF-8.".into())
        })?
        .trim_end_matches('/');
    let main_rel = if prefix.is_empty() {
        main.to_string()
    } else {
        format!("{prefix}/{main}")
    };

    let scoped_paths = match narrow_latexdiff_archive_paths(Path::new(&repo_root), rev, &main_rel) {
        LatexdiffExtractScope::All => None,
        LatexdiffExtractScope::Scoped(paths) => Some(paths),
        LatexdiffExtractScope::Refused(reason) => return Err(LatexdiffError::Failed(reason)),
    };

    let outdir_path = Path::new(outdir);
    let old = outdir_path.join("old");
    std::fs::create_dir_all(&old).map_err(failed)?;
    let index_file = outdir_path.join("old.index");
    let _ = std::fs::remove_file(&index_file);
    let mut index_env = std::collections::HashMap::new();
    index_env.insert("GIT_INDEX_FILE".to_string(), index_file.to_string_lossy().into_owned());
    let mut prefix_arg = old.to_string_lossy().into_owned();
    if !prefix_arg.ends_with('/') && !prefix_arg.ends_with('\\') {
        prefix_arg.push('/');
    }
    let checkout_result = run_tex_tool_with_env(
        Path::new(&repo_root),
        "git",
        git_core::latexdiff_read_tree_args(rev),
        &index_env,
    )
    .and_then(|_| {
        let args = git_core::latexdiff_checkout_index_args(&prefix_arg, scoped_paths.as_deref());
        run_tex_tool_with_env(Path::new(&repo_root), "git", args, &index_env)
    });
    let _ = std::fs::remove_file(&index_file);
    if let Err(err) = checkout_result {
        let _ = std::fs::remove_dir_all(&old);
        return Err(err);
    }

    let old_main = remote_core::join_relative(&old, &main_rel);
    if !old_main.is_file() {
        let _ = std::fs::remove_dir_all(&old);
        return Err(LatexdiffError::Failed(format!(
            "latexdiff: '{main_rel}' does not exist in revision '{rev}'."
        )));
    }
    let old_dir = old_main.parent().unwrap_or(&old);
    let should_preflatten =
        force_preflatten.unwrap_or_else(|| differs_in_windows_volume(old_dir, dir));
    let (old_arg, flat_path) = if should_preflatten {
        let flat = match preflatten_old_revision(&old_main, outdir_path) {
            Ok(flat) => flat,
            Err(err) => {
                let _ = std::fs::remove_dir_all(&old);
                return Err(err);
            }
        };
        let _ = std::fs::remove_dir_all(&old);
        (flat.clone(), Some(flat))
    } else {
        (old_main, None)
    };

    let arguments = git_core::latexdiff_direct_args(&old_arg.to_string_lossy(), main);
    let marked_up = run_tex_tool(dir, "latexdiff", arguments);
    if let Some(flat) = flat_path {
        let _ = std::fs::remove_file(&flat);
    } else {
        let _ = std::fs::remove_dir_all(&old);
    }
    std::fs::write(diff_path, marked_up?).map_err(failed)?;
    Ok(())
}

#[derive(Debug, PartialEq, Eq)]
enum LatexdiffExtractScope {
    /// Clean tree with no symlinks or platform-unsafe paths: extract all entries.
    All,
    /// Problematic entries exist elsewhere in the tree, but `main_rel` and all
    /// its transitive includes are proven-safe regular files.
    Scoped(Vec<String>),
    /// Tree contains tracked symlinks or unsafe paths whose irrelevance to
    /// `main_rel` cannot be proven: refuse fail-closed before extraction.
    Refused(String),
}

/// R15W-02 / R14L-14 / R19L-39: Inspects `rev` via `git ls-tree` before
/// `checkout-index` so tracked symlinks (and on Windows, unrepresentable or
/// case-colliding paths) are refused unless `main_rel` and every transitive
/// include are proven-safe regular files.
fn narrow_latexdiff_archive_paths(repo_root: &Path, rev: &str, main_rel: &str) -> LatexdiffExtractScope {
    let Ok(raw) = run_tex_tool(
        repo_root,
        "git",
        vec!["ls-tree".into(), "-r".into(), "-z".into(), rev.into()],
    ) else {
        // Let `git read-tree <rev>` surface the exact `git:` error for invalid revs.
        return LatexdiffExtractScope::All;
    };
    let mut regular_files: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    let mut bad_paths: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut first_bad: Option<String> = None;
    let mut has_problematic = false;
    #[cfg(windows)]
    let mut seen_lower: std::collections::HashSet<String> = std::collections::HashSet::new();
    #[cfg(windows)]
    let mut seen_folders: std::collections::HashMap<String, String> = std::collections::HashMap::new();

    for entry in raw.split(|&b| b == 0).filter(|e| !e.is_empty()) {
        let Some(tab) = entry.iter().position(|&b| b == b'\t') else {
            return LatexdiffExtractScope::Refused(
                "Cannot extract Git entry: malformed ls-tree output.".into(),
            );
        };
        let Ok(header) = std::str::from_utf8(&entry[..tab]) else {
            return LatexdiffExtractScope::Refused(
                "Cannot extract Git entry: non-UTF-8 ls-tree header.".into(),
            );
        };
        let mut parts = header.split(' ');
        let (Some(mode), Some(_kind), Some(oid)) = (parts.next(), parts.next(), parts.next()) else {
            return LatexdiffExtractScope::Refused(
                "Cannot extract Git entry: incomplete ls-tree header.".into(),
            );
        };
        let path_bytes = &entry[tab + 1..];
        let Ok(path) = std::str::from_utf8(path_bytes) else {
            has_problematic = true;
            first_bad.get_or_insert_with(|| String::from_utf8_lossy(path_bytes).into_owned());
            continue;
        };
        if mode == "120000" {
            has_problematic = true;
            first_bad.get_or_insert_with(|| path.to_string());
            bad_paths.insert(path.to_string());
            continue;
        }
        if mode == "160000" {
            continue;
        }
        #[cfg(windows)]
        {
            if respells_folder(&mut seen_folders, path) {
                has_problematic = true;
                first_bad.get_or_insert_with(|| path.to_string());
            }
            if is_windows_unrepresentable_archive_path(path) || !seen_lower.insert(path.to_lowercase()) {
                has_problematic = true;
                first_bad.get_or_insert_with(|| path.to_string());
                bad_paths.insert(path.to_string());
                continue;
            }
        }
        if mode == "100644" || mode == "100755" {
            regular_files.insert(path.to_string(), oid.to_string());
        }
    }
    // A file named like a folder (`notes` beside `Notes/`) stops it too.
    #[cfg(windows)]
    {
        if let Some(clash) = seen_lower.iter().find(|file| seen_folders.contains_key(*file)) {
            has_problematic = true;
            if first_bad.is_none() {
                first_bad = Some(clash.clone());
            }
        }
    }
    if !has_problematic {
        return LatexdiffExtractScope::All;
    }

    let refused = |target: Option<&str>| -> LatexdiffExtractScope {
        let name = target.or(first_bad.as_deref()).unwrap_or(main_rel);
        LatexdiffExtractScope::Refused(format!(
            "Cannot extract Git entry '{name}': tracked symlinks or unsafe paths in Git history are refused."
        ))
    };

    let touches_bad = |candidate: &str| -> bool {
        if bad_paths.contains(candidate) {
            return true;
        }
        let mut prefix = candidate;
        while let Some((parent, _)) = prefix.rsplit_once('/') {
            if bad_paths.contains(parent) {
                return true;
            }
            prefix = parent;
        }
        false
    };

    if touches_bad(main_rel) {
        return refused(Some(main_rel));
    }
    if !regular_files.contains_key(main_rel) {
        return LatexdiffExtractScope::Scoped(Vec::new());
    }
    let main_dir = main_rel.rsplit_once('/').map_or("", |(dir, _)| dir);
    let mut needed: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    let mut queue: std::collections::VecDeque<String> = std::collections::VecDeque::new();
    needed.insert(main_rel.to_string());
    queue.push_back(main_rel.to_string());

    while let Some(current) = queue.pop_front() {
        let Some(oid) = regular_files.get(&current) else {
            return refused(Some(&current));
        };
        let Ok(bytes) = run_tex_tool(
            repo_root,
            "git",
            vec!["cat-file".into(), "blob".into(), oid.clone()],
        ) else {
            return refused(Some(&current));
        };
        let Ok(text) = std::str::from_utf8(&bytes) else {
            return refused(Some(&current));
        };
        let current_dir = current.rsplit_once('/').map_or("", |(dir, _)| dir);
        let Some(includes) = scan_tex_includes_for_compare(text, main_dir, current_dir) else {
            return refused(None);
        };
        for target in includes {
            let has_ext = target.rsplit('/').next().is_some_and(|name| name.contains('.'));
            let candidates: [String; 2] = if has_ext {
                [target.clone(), format!("{target}.tex")]
            } else {
                [format!("{target}.tex"), target.clone()]
            };
            if let Some(bad) = candidates.iter().find(|c| touches_bad(c)) {
                return refused(Some(bad));
            }
            let Some(resolved) = candidates.into_iter().find(|c| regular_files.contains_key(c)) else {
                return refused(None);
            };
            if needed.insert(resolved.clone()) {
                if needed.len() > 200 {
                    return refused(None);
                }
                queue.push_back(resolved);
            }
        }
    }
    LatexdiffExtractScope::Scoped(needed.into_iter().collect())
}

/// Whether a folder of `path` was seen before in another letter case
/// (`Figures/` and `figures/`): each file is fine alone, but Windows cannot
/// unpack both folders (R16W-11).
#[cfg(any(windows, test))]
fn respells_folder(seen: &mut std::collections::HashMap<String, String>, path: &str) -> bool {
    path.match_indices('/').fold(false, |respelled, (end, _)| {
        let folder = &path[..end];
        let first = seen.entry(folder.to_lowercase()).or_insert_with(|| folder.to_string());
        respelled | (first != folder)
    })
}

#[cfg(windows)]
fn is_windows_unrepresentable_archive_path(path: &str) -> bool {
    const RESERVED: &[&str] = &[
        "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
        "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
    ];
    path.split('/').any(|comp| {
        if comp.is_empty()
            || comp.ends_with([' ', '.'])
            || comp.chars().any(|c| c.is_control() || matches!(c, '<' | '>' | ':' | '"' | '\\' | '|' | '?' | '*'))
        {
            return true;
        }
        let stem = comp.split('.').next().unwrap_or(comp);
        RESERVED.iter().any(|r| stem.eq_ignore_ascii_case(r))
    })
}

fn normalize_repo_rel(base_dir: &str, raw: &str, allow_root: bool) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() && !allow_root {
        return None;
    }
    if trimmed.starts_with('/')
        || trimmed.contains(['\\', '#', '{', '}', '\0', '\n', '\r'])
        || trimmed.chars().any(|c| c.is_control())
    {
        return None;
    }
    let mut stack: Vec<&str> = if base_dir.is_empty() {
        Vec::new()
    } else {
        base_dir.split('/').filter(|s| !s.is_empty()).collect()
    };
    for comp in trimmed.split('/') {
        match comp {
            "" | "." => {}
            ".." => {
                stack.pop()?;
            }
            other => stack.push(other),
        }
    }
    if stack.is_empty() && !allow_root {
        None
    } else {
        Some(stack.join("/"))
    }
}

/// Scans TeX input commands (`\input`, `\include`, `\subfile`, `\import`,
/// `\subimport`, `\inputfrom`, `\includefrom`, `\subinputfrom`, `\subincludefrom`)
/// over comment/verbatim-blanked text. Returns `None` on dynamic/malformed args.
fn scan_tex_includes_for_compare(text: &str, main_dir: &str, current_dir: &str) -> Option<Vec<String>> {
    let blanked = language_core::blank_inert(text);
    let bytes = blanked.as_bytes();
    let mut i = 0;
    let mut out = Vec::new();
    while i < bytes.len() {
        if bytes[i] != b'\\' {
            i += 1;
            continue;
        }
        let start = i + 1;
        let mut end = start;
        while end < bytes.len() && bytes[end].is_ascii_alphabetic() {
            end += 1;
        }
        if end == start {
            i = (start + 1).min(bytes.len());
            continue;
        }
        let cmd = &blanked[start..end];
        i = end;
        if i < bytes.len() && bytes[i] == b'*' {
            i += 1;
        }
        let read_braced = |pos: &mut usize| -> Option<String> {
            while *pos < bytes.len() && bytes[*pos].is_ascii_whitespace() {
                *pos += 1;
            }
            if *pos >= bytes.len() || bytes[*pos] != b'{' {
                return None;
            }
            *pos += 1;
            let arg_start = *pos;
            while *pos < bytes.len() && bytes[*pos] != b'}' {
                if matches!(bytes[*pos], b'{' | b'\\' | b'#') {
                    return None;
                }
                *pos += 1;
            }
            if *pos >= bytes.len() {
                return None;
            }
            let val = blanked[arg_start..*pos].to_string();
            *pos += 1;
            Some(val)
        };
        match cmd {
            "input" => {
                let mut pos = i;
                while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
                    pos += 1;
                }
                let raw = if pos < bytes.len() && bytes[pos] == b'{' {
                    read_braced(&mut i)?
                } else {
                    let arg_start = pos;
                    while pos < bytes.len() && !bytes[pos].is_ascii_whitespace() {
                        if matches!(bytes[pos], b'\\' | b'#' | b'{' | b'}') {
                            return None;
                        }
                        pos += 1;
                    }
                    i = pos;
                    blanked[arg_start..pos].to_string()
                };
                out.push(normalize_repo_rel(main_dir, &raw, false)?);
            }
            "include" | "subfile" => {
                let raw = read_braced(&mut i)?;
                out.push(normalize_repo_rel(main_dir, &raw, false)?);
            }
            "import" | "inputfrom" | "includefrom" => {
                let dir = read_braced(&mut i)?;
                let file = read_braced(&mut i)?;
                let base = normalize_repo_rel(main_dir, &dir, true)?;
                out.push(normalize_repo_rel(&base, &file, false)?);
            }
            "subimport" | "subinputfrom" | "subincludefrom" => {
                let dir = read_braced(&mut i)?;
                let file = read_braced(&mut i)?;
                let base = normalize_repo_rel(current_dir, &dir, true)?;
                out.push(normalize_repo_rel(&base, &file, false)?);
            }
            _ => {}
        }
    }
    Some(out)
}

fn create_private_latexdiff_dir_in(base: &Path, rev: &str) -> Result<PathBuf, LatexdiffError> {
    let Some(base_str) = base.to_str() else {
        return Err(LatexdiffError::Failed(
            "The temporary folder path is not valid UTF-8.".into(),
        ));
    };
    // R15L-20: latexmk passes `-outdir` through Perl double-quoted shell strings
    // where backticks execute commands and `$` / `"` fail compilation.
    if base_str.contains(['`', '$', '"']) {
        return Err(LatexdiffError::Failed(
            "Cannot run latexdiff: the temporary folder path cannot contain '`', '$', or '\"'.".into(),
        ));
    }
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let pid = std::process::id();
    for _ in 0..32 {
        let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let candidate = base.join(format!("pitex-latexdiff-{pid}-{seq}-{rev}"));
        let mut builder = std::fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        match builder.create(&candidate) {
            Ok(()) => return Ok(candidate),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(LatexdiffError::Failed(e.to_string())),
        }
    }
    Err(LatexdiffError::Failed("Could not create temporary directory for latexdiff".into()))
}

/// A runaway TeX run (an endless rerun loop) must not hold the Git pane busy forever.
const LATEXDIFF_TIMEOUT: Duration = Duration::from_secs(300);

/// Runs `tool` in `dir`; what it wrote to standard output.
fn run_tex_tool(dir: &Path, tool: &'static str, args: Vec<String>) -> Result<Vec<u8>, LatexdiffError> {
    run_tex_tool_with_env(dir, tool, args, &std::collections::HashMap::new())
}

fn run_tex_tool_with_env(
    dir: &Path,
    tool: &'static str,
    args: Vec<String>,
    extra_env: &std::collections::HashMap<String, String>,
) -> Result<Vec<u8>, LatexdiffError> {
    let failed = |e: String| LatexdiffError::Failed(e);
    let plan = build_core::DirectCommandPlan::new(
        tool, args,
        // `ProjectRoot` is `dir` itself, passed natively below.
        build_core::WorkingDirectoryPolicy::ProjectRoot,
        build_core::EnvironmentPolicy::Inherit {
            overrides: build_core::augmented_environment(extra_env),
        },
    ).map_err(|e| failed(e.to_string()))?;
    let result = match build_core::ProcessRunner::default().run(&plan, dir, None, Some(LATEXDIFF_TIMEOUT), None, None) {
        Err(build_core::ProcessRunnerError::SpawnFailed { .. }) => return Err(LatexdiffError::Missing(tool)),
        other => other.map_err(|e| failed(e.to_string()))?,
    };
    if matches!(result.termination, build_core::ProcessTermination::Exited { code: 0 }) {
        return Ok(result.standard_output);
    }
    let mut output = String::from_utf8_lossy(&result.standard_output).into_owned();
    output.push_str(&String::from_utf8_lossy(&result.standard_error));
    let lines: Vec<&str> = output.lines().filter(|l| !l.trim().is_empty()).collect();
    Err(failed(format!("{tool}: {}", lines[lines.len().saturating_sub(12)..].join("\n"))))
}

/// Off-thread half of `git_suggest_message`: gather the diff, discover the
/// toolchain, then run one-shot `pi --print`. Mirrors the Swift extension
/// in `GitIntegrationView.swift` step for step.
fn suggest_commit_message(
    status: &git_core::GitStatus,
    work_dir: Option<&Path>,
    runner: &GitRunner,
) -> Result<String, String> {
    use crate::agent::{locate_pi_executable_in, AgentCoordinator, PiToolchain};
    // The pi child is a local process — its directory is the mirror, not
    // a device path that does not exist locally.
    let root = if runner.is_remote() {
        work_dir
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from(&status.root))
    } else {
        PathBuf::from(&status.root)
    };
    let staged = status.has_committable_staged_changes();
    let diff = runner
        .run(&status.root, &git_core::diff_args(staged))
        .unwrap_or_default();
    let tools = PiToolchain::discover(
        std::env::vars_os()
            .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)))
            .collect(),
        &dirs::home_dir().unwrap_or_default(),
        &PiToolchain::SYSTEM_DIRECTORIES,
    );
    let Some(executable) = locate_pi_executable_in(&tools.environment) else {
        return Err("Pitex Agent is not installed yet — see Settings → AI.".into());
    };
    // What Commit would take: with nothing staged, tracked changes only.
    let changes: Vec<&GitChange> = if staged {
        status.staged.iter().collect()
    } else {
        status.unstaged.iter().filter(|c| c.kind != GitChangeKind::Untracked).collect()
    };
    let files: Vec<String> = changes
        .iter()
        .take(100)
        .map(|c| format!("{} {}", c.kind.badge(), c.path))
        .collect();
    let total = changes.len();
    let prompt = commit_message_prompt(&status.branch, &files, &diff, total);
    let arguments = vec![
        "--no-session".to_string(),
        "--no-tools".to_string(),
        "--print".to_string(),
        prompt,
    ];
    let (executable, arguments) = tools.launch(&executable, &arguments)?;
    let environment = AgentCoordinator::child_environment(&executable, &tools.environment);
    let plan = build_core::DirectCommandPlan::new(
        executable.to_str().ok_or("The pi executable path is not valid UTF-8.")?.to_owned(),
        arguments,
        // `ProjectRoot` is `root` itself, passed natively below.
        build_core::WorkingDirectoryPolicy::ProjectRoot,
        build_core::EnvironmentPolicy::Inherit {
            overrides: environment,
        },
    )
    .map_err(|e| e.to_string())?;
    let result = build_core::ProcessRunner::default()
        .run(
            &plan,
            &root,
            None,
            Some(std::time::Duration::from_secs(90)),
            None,
            None,
        )
        .map_err(|e| e.to_string())?;
    let text = cleaned_commit_message(&String::from_utf8_lossy(&result.standard_output));
    if result.termination == (build_core::ProcessTermination::Exited { code: 0 })
        && !text.is_empty()
    {
        return Ok(text);
    }
    let detail = String::from_utf8_lossy(&result.standard_error)
        .trim()
        .to_string();
    Err(if detail.is_empty() {
        "Pitex Agent did not return a commit message.".into()
    } else {
        detail
            .chars()
            .skip(detail.chars().count().saturating_sub(400))
            .collect()
    })
}

/// Conventional-commit ask: branch + change list + the diff itself. The
/// diff is capped so a generated/mass-rename changeset cannot blow past the
/// model's context on a one-shot prompt.
fn commit_message_prompt(branch: &str, files: &[String], diff: &str, total_files: usize) -> String {
    const LIMIT: usize = 20_000;
    let body = if diff.len() > LIMIT {
        let mut end = LIMIT;
        while !diff.is_char_boundary(end) {
            end -= 1;
        }
        format!("{}\n… [diff truncated]", &diff[..end])
    } else {
        diff.to_string()
    };
    let names = files.join("\n");
    let mut file_list: String = names.chars().take(5_000).collect();
    if total_files > files.len() || file_list.len() < names.len() {
        file_list.push_str(&format!("\n… [file list truncated; {total_files} files total]"));
    }
    format!(
        "Write the git commit message for this change set on branch '{branch}'.\n\
         Changed files:\n{}\n\nDiff:\n{body}\n\n\
         Reply with ONLY the commit message: one imperative subject line of at \
         most 72 characters, then optionally a blank line and a short body. No \
         quotes, no code fences, no commentary.",
        file_list
    )
}

/// `pi --print` should already answer with just the message; this drops a
/// wrapping code fence or quote pair when a model adds one anyway. The
/// opening fence line goes whole, with the language it may name.
fn cleaned_commit_message(raw: &str) -> String {
    let mut text = raw.trim().to_string();
    if text.starts_with("```") {
        let mut lines: Vec<&str> = text.lines().skip(1).collect();
        if lines.last().map(|l| l.starts_with("```")).unwrap_or(false) {
            lines.pop();
        }
        text = lines.join("\n").trim().to_string();
    }
    if text.len() > 1 && text.starts_with('"') && text.ends_with('"') {
        text = text[1..text.len() - 1].to_string();
    }
    text.chars().take(500).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn unchanged_refresh_reuses_snapshot_but_staging_updates_it() {
        let _environment = crate::TEST_ENV_LOCK.lock().unwrap();
        let root = std::env::temp_dir().join(format!("pitex-git-refresh-{}-{}", std::process::id(), crate::model::uuid_v4()));
        std::fs::create_dir(&root).unwrap();
        run_git(&root, ["init", "-q"]).unwrap();
        let path = "한글 file.tex";
        std::fs::write(root.join(path), "hello").unwrap();
        let runner = GitRunner::Local;
        let context = context(&root);
        let cache = Mutex::new(GitCache::default());
        let first = collect_git(&root, &runner, &context, &cache).unwrap().unwrap().status;
        let next = collect_git(&root, &runner, &context, &cache).unwrap().unwrap().status;
        assert!(Arc::ptr_eq(&first, &next));
        assert_eq!(next.unstaged[0].path, path);
        run_git(&root, git_core::stage_args(path)).unwrap();
        let staged = collect_git(&root, &runner, &context, &cache).unwrap().unwrap().status;
        assert!(!Arc::ptr_eq(&staged, &next));
        assert_eq!(staged.staged[0].path, path);
        assert!(staged.unstaged.is_empty());
        run_git(&root, git_core::unstage_no_head_args(path)).unwrap();
        let unstaged = collect_git(&root, &runner, &context, &cache).unwrap().unwrap().status;
        assert!(unstaged.staged.is_empty());
        assert_eq!(unstaged.unstaged[0].path, path);
        std::fs::remove_dir_all(root).unwrap();
    }

    struct TestProject(PathBuf);
    impl TestProject {
        fn new() -> Self {
            use std::sync::atomic::{AtomicU64, Ordering};
            static NEXT_ID: AtomicU64 = AtomicU64::new(0);
            let seq = NEXT_ID.fetch_add(1, Ordering::Relaxed);
            let root = std::env::temp_dir().join(format!(
                "pitex-git-service-{}-{seq}-{}",
                std::process::id(),
                crate::model::uuid_v4(),
            ));
            std::fs::create_dir_all(&root).unwrap();
            Self(root)
        }
        fn init(&self) {
            run_git(&self.0, ["init", "-q", "--initial-branch=main"]).unwrap();
            run_git(&self.0, ["config", "user.name", "Git Service Test"]).unwrap();
            run_git(&self.0, ["config", "user.email", "git-service@example.invalid"]).unwrap();
        }
        fn commit(&self, message: &str) -> String {
            run_git(&self.0, ["add", "--all"]).unwrap();
            run_git(&self.0, ["commit", "-qm", message]).unwrap();
            run_git(&self.0, ["rev-parse", "HEAD"]).unwrap().trim().into()
        }
    }
    impl Drop for TestProject { fn drop(&mut self) { let _ = std::fs::remove_dir_all(&self.0); } }
    fn store(project: &TestProject) -> SettingsStore {
        SettingsStore::new(crate::settings::Preferences::load(project.0.with_extension("preferences.json")).0)
    }
    fn context(root: &Path) -> GitWorkspaceContext {
        GitWorkspaceContext { project: Some(root.into()), remote: None, generation: 1 }
    }

    #[test]
    fn commit_rechecks_the_branch_and_head_even_when_the_rows_match() {
        let project = TestProject::new();
        project.init();
        let root = &project.0;
        let runner = GitRunner::Local;
        let cache = Mutex::new(GitCache::default());
        let review = || collect_git(root, &runner, &context(root), &cache).unwrap().unwrap().status;
        let refused = |shown: &Arc<git_core::GitStatus>| {
            assert_eq!(shown.staged, review().staged);
            let state = lookup_commit_guard_state(shown);
            commit_guard_refusal(&runner, root.to_str().unwrap(), shown, state.as_ref()).is_some()
        };
        std::fs::write(root.join("main.tex"), "first").unwrap();
        run_git(root, ["add", "main.tex"]).unwrap();
        let unborn = review();
        assert!(!refused(&unborn));
        run_git(root, ["symbolic-ref", "HEAD", "refs/heads/other"]).unwrap();
        assert!(refused(&unborn));
        let first = project.commit("first");
        run_git(root, ["commit", "--allow-empty", "-qm", "same tree"]).unwrap();
        std::fs::write(root.join("main.tex"), "edit").unwrap();
        run_git(root, ["add", "main.tex"]).unwrap();
        let shown = review();
        assert!(!refused(&shown));
        run_git(root, ["reset", "--soft", &first]).unwrap();
        assert!(refused(&shown));
        let attached = review();
        run_git(root, ["switch", "--detach"]).unwrap();
        assert!(refused(&attached));
        let detached = review();
        assert!(!refused(&detached));
        run_git(root, ["reset", "--soft", &shown.head_oid.clone().unwrap()]).unwrap();
        assert!(refused(&detached));
    }

    #[test]
    fn latexdiff_typesets_marked_up_changes_and_leaves_the_project_clean() {
        let project = TestProject::new();
        project.init();
        let paper = project.0.join("paper");
        std::fs::create_dir_all(paper.join("ch")).unwrap();
        std::fs::write(paper.join("main.tex"), "\\documentclass{article}\n\\begin{document}\nThe old text.\n\\input{ch/one}\n\\end{document}\n").unwrap();
        std::fs::write(paper.join("ch/one.tex"), "Cats are nice.\n").unwrap();
        let rev = project.commit("first");
        std::fs::write(paper.join("ch/one.tex"), "Dogs are nice.\n").unwrap();
        let pdf = match run_latexdiff(&paper, "main.tex", &rev[..8], "-pdf") {
            Err(LatexdiffError::Missing(tool)) => return eprintln!("skipped: {tool} is not installed"),
            other => other.unwrap(),
        };
        assert!(pdf.is_file());
        assert_eq!(pdf.file_name().unwrap().to_string_lossy(), format!("main-diff{}.pdf", &rev[..8]));
        assert_eq!(run_git(&project.0, ["status", "--porcelain"]).unwrap(), " M paper/ch/one.tex\n");

        // Repeat run on the same rev after a fatal LaTeX break must fail,
        // never silently return the previous run's still-open PDF.
        std::fs::write(paper.join("main.tex"), "\\documentclass{nonexistentclass12345}\n\\begin{document}\nHi\n\\end{document}\n").unwrap();
        assert!(matches!(run_latexdiff(&paper, "main.tex", &rev[..8], "-pdf"), Err(LatexdiffError::Failed(e)) if e.starts_with("latexmk:")));
        let _ = std::fs::remove_dir_all(pdf.parent().unwrap());

        assert!(matches!(run_latexdiff(&paper, "main.tex", "nosuchrev", "-pdf"), Err(LatexdiffError::Failed(e)) if e.starts_with("git:")));
        assert_eq!(run_git(&project.0, ["status", "--porcelain"]).unwrap(), " M paper/ch/one.tex\n M paper/main.tex\n");
    }

    /// R12M-39: the comparison runs the engine the build runs. `fontspec`
    /// stops pdfLaTeX, so each PDF proves which one it was.
    #[test]
    fn latexdiff_typesets_with_the_engine_the_build_runs() {
        let project = TestProject::new();
        project.init();
        for (tool, argument) in [("latexdiff", "--version"), ("latexmk", "--version"), ("xelatex", "--version"), ("kpsewhich", "fontspec.sty")] {
            if run_tex_tool(&project.0, tool, vec![argument.into()]).is_err() {
                return eprintln!("skipped: no {tool} for {argument}");
            }
        }
        let main = project.0.join("main.tex");
        let source = |magic: &str, text: &str| {
            format!("{magic}\\documentclass{{article}}\n\\usepackage{{fontspec}}\n\\begin{{document}}\n{text} text.\n\\end{{document}}\n")
        };
        let (tx, rx) = std::sync::mpsc::channel();
        let mut model = WorkspaceModel::new();
        model.set_event_sink(tx);
        model.project_url = Some(project.0.clone());
        model.project_files = vec![main.clone()];
        model.pinned_build_target = Some(main.clone());
        let store = store(&project);
        for (magic, command) in [
            ("% !TEX program = xelatex\n", "latexmk -pdf -interaction=nonstopmode -synctex=1 {file}"),
            ("% !TEX TS-program = xelatex\n", ""),
            ("% !TEX program = xelatex\n", "make paper"),
            ("% !TEX program = pdflatex\n", "latexmk -pdfxe {file}"),
            ("", "tectonic --synctex {file}"),
        ] {
            std::fs::write(&main, source(magic, "Old")).unwrap();
            project.commit("old");
            let commit = collect_git(&project.0, &GitRunner::Local, &context(&project.0), &Mutex::new(GitCache::default()));
            let commit = commit.unwrap().unwrap().commits.unwrap().remove(0);
            std::fs::write(&main, source(magic, "New")).unwrap();
            model.build_command_text = command.into();
            model.git_busy = false;
            model.git_latexdiff(&commit, &store).unwrap();
            let result = match rx.recv_timeout(Duration::from_secs(120)).unwrap() {
                WorkspaceMessage::GitLatexdiffFinished { result, .. } => result,
                other => panic!("expected GitLatexdiffFinished, got {other:?}"),
            };
            let pdf = result.unwrap_or_else(|e| panic!("{magic}{command}: {e:?}"));
            let _ = std::fs::remove_dir_all(pdf.parent().unwrap());
        }
    }

    /// R11W-08: the steps Windows takes mark up the same source as
    /// `latexdiff-vc`. Perl there reads file names in the system code page,
    /// so only other systems flatten a Korean one.
    #[test]
    fn latexdiff_without_a_shell_writes_what_latexdiff_vc_does() {
        let (main, chapter) = if cfg!(windows) { ("main.tex", "ch/one") } else { ("논문.tex", "장/하나") };
        let project = TestProject::new();
        project.init();
        let paper = project.0.join("paper");
        let chapter_file = paper.join(format!("{chapter}.tex"));
        std::fs::create_dir_all(chapter_file.parent().unwrap()).unwrap();
        std::fs::write(
            paper.join(main),
            format!("\\documentclass{{article}}\n\\begin{{document}}\nThe old text.\n\\input{{{chapter}}}\n\\end{{document}}\n"),
        )
        .unwrap();
        std::fs::write(&chapter_file, "Cats are nice.\n").unwrap();
        let rev = project.commit("first")[..8].to_string();
        std::fs::write(&chapter_file, "Dogs are nice.\n").unwrap();
        let outdir = project.0.join("out");
        std::fs::create_dir(&outdir).unwrap();
        let outdir_text = outdir.to_string_lossy().into_owned();
        let diff = outdir.join("diff.tex");
        match mark_up_without_shell(&paper, main, &rev, &outdir_text, &diff) {
            Err(LatexdiffError::Missing(tool)) => return eprintln!("skipped: {tool} is not installed"),
            other => other.unwrap(),
        }
        let marked_up = std::fs::read_to_string(&diff).unwrap();
        assert!(marked_up.contains("\\DIFdel{Cats") && marked_up.contains("\\DIFadd{Dogs"), "{marked_up}");
        assert_eq!(std::fs::read_dir(&outdir).unwrap().count(), 1, "only the marked-up source stays");
        if !cfg!(windows) {
            run_tex_tool(&paper, "latexdiff-vc", git_core::latexdiff_args(&rev, main, &outdir_text)).unwrap();
            let body = |text: &str| text.split_once("\\begin{document}").unwrap().1.to_string();
            assert_eq!(body(&marked_up), body(&std::fs::read_to_string(outdir.join(main)).unwrap()));
        }
        assert!(matches!(mark_up_without_shell(&paper, main, "nosuchrev", &outdir_text, &diff), Err(LatexdiffError::Failed(e)) if e.starts_with("git:")));
    }

    #[test]
    fn latexdiff_r19l39_includes_export_ignore_files_from_historical_revision() {
        let project = TestProject::new();
        project.init();
        std::fs::create_dir_all(project.0.join("sections")).unwrap();
        std::fs::write(project.0.join(".gitattributes"), "sections/appendix.tex export-ignore\n").unwrap();
        std::fs::write(
            project.0.join("main.tex"),
            "\\documentclass{article}\n\\begin{document}\nBody.\n\\input{sections/appendix}\n\\end{document}\n",
        )
        .unwrap();
        std::fs::write(project.0.join("sections/appendix.tex"), "Unchanged appendix text.\n").unwrap();
        let rev = project.commit("first")[..8].to_string();

        let outdir = project.0.join("out");
        std::fs::create_dir(&outdir).unwrap();
        let outdir_text = outdir.to_string_lossy().into_owned();
        let diff = outdir.join("diff.tex");
        match mark_up_without_shell(&project.0, "main.tex", &rev, &outdir_text, &diff) {
            Err(LatexdiffError::Missing(tool)) => return eprintln!("skipped: {tool} is not installed"),
            other => other.unwrap(),
        }
        let marked_up = std::fs::read_to_string(&diff).unwrap();
        let body = marked_up.split_once("\\begin{document}").map(|(_, b)| b).unwrap_or(&marked_up);
        assert!(!body.contains("\\DIFadd"), "unchanged export-ignore appendix marked as added: {body}");
        assert!(body.contains("Unchanged appendix text."), "{body}");
    }

    #[test]
    fn conflict_resolve_uses_literal_pathspec_for_globs_and_leading_colon() {
        let project = TestProject::new();
        project.init();
        run_git(&project.0, ["config", "core.autocrlf", "false"]).unwrap();
        std::fs::write(project.0.join("chapter[1].tex"), "base\n").unwrap();
        std::fs::write(project.0.join("chapter1.tex"), "base\n").unwrap();
        if cfg!(unix) {
            std::fs::write(project.0.join(":colon.tex"), "base\n").unwrap();
        }
        project.commit("base");

        run_git(&project.0, ["checkout", "-b", "incoming"]).unwrap();
        std::fs::write(project.0.join("chapter[1].tex"), "incoming-bracket\n").unwrap();
        std::fs::write(project.0.join("chapter1.tex"), "incoming-plain\n").unwrap();
        if cfg!(unix) {
            std::fs::write(project.0.join(":colon.tex"), "incoming-colon\n").unwrap();
        }
        project.commit("incoming");

        run_git(&project.0, ["checkout", "-"]).unwrap();
        std::fs::write(project.0.join("chapter[1].tex"), "ours-bracket\n").unwrap();
        std::fs::write(project.0.join("chapter1.tex"), "ours-plain\n").unwrap();
        if cfg!(unix) {
            std::fs::write(project.0.join(":colon.tex"), "ours-colon\n").unwrap();
        }
        project.commit("ours");

        // Trigger real merge conflicts on all files.
        let _ = run_git(&project.0, ["merge", "incoming"]);
        // User starts hand-resolving chapter1.tex before accepting ours on chapter[1].tex.
        std::fs::write(project.0.join("chapter1.tex"), "hand-edited\n").unwrap();

        run_git(&project.0, git_core::checkout_ours_args("chapter[1].tex")).unwrap();
        run_git(&project.0, git_core::stage_args("chapter[1].tex")).unwrap();

        assert_eq!(std::fs::read_to_string(project.0.join("chapter[1].tex")).unwrap(), "ours-bracket\n");
        assert_eq!(
            std::fs::read_to_string(project.0.join("chapter1.tex")).unwrap(),
            "hand-edited\n",
            "resolving chapter[1].tex must not overwrite chapter1.tex"
        );
        let status = run_git(&project.0, ["status", "--porcelain"]).unwrap();
        assert!(status.contains("UU chapter1.tex"), "chapter1.tex must remain conflicted, got:\n{status}");

        // Leading colon filename must also resolve and stage cleanly on platforms allowing ':'.
        if cfg!(unix) {
            run_git(&project.0, git_core::checkout_theirs_args(":colon.tex")).unwrap();
            run_git(&project.0, git_core::stage_args(":colon.tex")).unwrap();
            assert_eq!(std::fs::read_to_string(project.0.join(":colon.tex")).unwrap(), "incoming-colon\n");
        }
    }

    fn listed_status(project: &TestProject) -> Arc<git_core::GitStatus> {
        collect_git(
            &project.0,
            &GitRunner::Local,
            &context(&project.0),
            &Mutex::new(GitCache::default()),
        )
        .unwrap()
        .unwrap()
        .status
    }

    /// The panel's row for `path` as a refresh lists it.
    fn listed_row(
        project: &TestProject,
        path: &str,
        staged: bool,
    ) -> (Arc<git_core::GitStatus>, GitChange) {
        let status = listed_status(project);
        let rows = if staged {
            &status.staged
        } else {
            &status.unstaged
        };
        let change = rows
            .iter()
            .find(|c| c.path == path)
            .unwrap_or_else(|| panic!("no row for {path}: {status:?}"))
            .clone();
        (status, change)
    }

    /// Runs one Changes-row action on a row listed earlier, as the panel
    /// does, and returns the error line it would show.
    fn act_on_row(
        project: &TestProject,
        (status, change): (Arc<git_core::GitStatus>, GitChange),
        action: fn(&mut WorkspaceModel, &GitChange),
    ) -> Option<String> {
        let (tx, rx) = std::sync::mpsc::channel();
        let mut model = WorkspaceModel::new();
        model.set_event_sink(tx);
        model.project_url = Some(project.0.clone());
        model.git_status = Some(status);
        action(&mut model, &change);
        match rx.recv_timeout(Duration::from_secs(10)).unwrap() {
            WorkspaceMessage::GitOpFinished { error, .. } => error,
            other => panic!("expected GitOpFinished, got {other:?}"),
        }
    }

    fn changes_row(
        project: &TestProject,
        path: &str,
        staged: bool,
        action: fn(&mut WorkspaceModel, &GitChange),
    ) -> Option<String> {
        act_on_row(project, listed_row(project, path, staged), action)
    }

    /// LX-06: a staged name the panel cannot show must not widen or hide
    /// the commit's scope.
    #[cfg(unix)]
    #[test]
    fn commit_refuses_while_status_hides_an_entry() {
        use std::os::unix::ffi::OsStrExt;
        let project = TestProject::new();
        project.init();
        std::fs::write(project.0.join("paper.tex"), "base\n").unwrap();
        let head = project.commit("base");
        std::fs::write(project.0.join("paper.tex"), "left unstaged\n").unwrap();
        let raw = project.0.join(std::ffi::OsStr::from_bytes(b"a\xFF.tex"));
        if std::fs::write(&raw, "raw\n").is_err() {
            return eprintln!("skipped: the file system refuses non-UTF-8 names");
        }
        std::process::Command::new("git").arg("add").arg("--").arg(&raw).current_dir(&project.0).status().unwrap();
        let status = listed_status(&project);
        assert!(status.staged.is_empty());
        assert_eq!(status.hidden, 1);
        assert!(git_core::commit_steps(&status, "msg").is_none());
        let mut model = WorkspaceModel::new();
        let (tx, _rx) = std::sync::mpsc::channel();
        model.set_event_sink(tx);
        model.project_url = Some(project.0.clone());
        model.git_status = Some(status);
        model.git_commit_message = "msg".into();
        model.git_commit();
        assert!(!model.git_busy);
        assert!(model.git_error.as_ref().is_some_and(|e| e.contains("1 changed file")), "{:?}", model.git_error);
        assert_eq!(run_git(&project.0, ["rev-parse", "HEAD"]).unwrap().trim(), head);
        // An untracked unrepresentable name does not change the commit's scope.
        std::process::Command::new("git").args(["rm", "-q", "--cached", "--"]).arg(&raw).current_dir(&project.0).status().unwrap();
        let status = listed_status(&project);
        assert_eq!(status.hidden, 0);
        assert!(git_core::commit_steps(&status, "msg").is_some());
    }

    /// LX-06: a hidden entry with only an unstaged change cannot widen a
    /// commit of what the user staged, so that commit goes ahead and
    /// leaves it out.
    #[cfg(unix)]
    #[test]
    fn commit_of_staged_files_ignores_a_hidden_unstaged_entry() {
        use std::os::unix::ffi::OsStrExt;
        let project = TestProject::new();
        project.init();
        let raw = project.0.join(std::ffi::OsStr::from_bytes(b"a\xFF.tex"));
        if std::fs::write(&raw, "raw\n").is_err() {
            return eprintln!("skipped: the file system refuses non-UTF-8 names");
        }
        std::fs::write(project.0.join("paper.tex"), "base\n").unwrap();
        run_git(&project.0, ["add", "-A"]).unwrap();
        project.commit("base");
        std::fs::write(&raw, "raw edit\n").unwrap();
        std::fs::write(project.0.join("paper.tex"), "staged\n").unwrap();
        run_git(&project.0, ["add", "--", "paper.tex"]).unwrap();
        let status = listed_status(&project);
        assert_eq!((status.hidden, status.hidden_in_commit()), (1, 0));
        let mut model = WorkspaceModel::new();
        let (tx, rx) = std::sync::mpsc::channel();
        model.set_event_sink(tx);
        model.project_url = Some(project.0.clone());
        model.git_status = Some(status);
        model.git_commit_message = "msg".into();
        model.git_commit();
        assert!(model.git_error.is_none(), "{:?}", model.git_error);
        match rx.recv_timeout(Duration::from_secs(10)).unwrap() {
            WorkspaceMessage::GitOpFinished { error, .. } => assert_eq!(error, None),
            other => panic!("expected GitOpFinished, got {other:?}"),
        }
        let files = run_git(&project.0, ["show", "--name-only", "--format=", "HEAD"]).unwrap();
        assert_eq!(files.trim(), "paper.tex");
        assert_eq!(std::fs::read(&raw).unwrap(), b"raw edit\n");
    }

    /// LX-05: Discard binds to what the row held when its prompt opened.
    /// A later save that keeps the status letter, a new file in a listed
    /// untracked folder, or a re-staged file needs a fresh confirmation.
    #[test]
    fn discard_refuses_content_that_changed_after_the_prompt_opened() {
        let project = TestProject::new();
        project.init();
        run_git(&project.0, ["config", "core.autocrlf", "false"]).unwrap();
        std::fs::write(project.0.join("a.tex"), "base\n").unwrap();
        std::fs::write(project.0.join("b.tex"), "base\n").unwrap();
        project.commit("base");
        std::fs::write(project.0.join("a.tex"), "shown\n").unwrap();
        std::fs::write(project.0.join("b.tex"), "shown\n").unwrap();
        std::fs::write(project.0.join("fresh.tex"), "shown\n").unwrap();
        std::fs::create_dir_all(project.0.join("sub")).unwrap();
        std::fs::write(project.0.join("sub/one.tex"), "shown\n").unwrap();
        let read = |path: &str| std::fs::read_to_string(project.0.join(path)).ok();
        // Prompt opens (snapshot), the file changes, then Discard is accepted.
        let confirm_then = |path: &str, staged: bool, change: &dyn Fn()| {
            let (status, row) = listed_row(&project, path, staged);
            let (tx, rx) = std::sync::mpsc::channel();
            let mut model = WorkspaceModel::new();
            model.set_event_sink(tx);
            model.project_url = Some(project.0.clone());
            model.git_status = Some(status);
            let snapshot = model.git_row_snapshot(&row).unwrap()();
            change();
            model.git_discard_confirmed(&row, Some(snapshot));
            match rx.recv_timeout(Duration::from_secs(10)).unwrap() {
                WorkspaceMessage::GitOpFinished { error, .. } => error,
                other => panic!("expected GitOpFinished, got {other:?}"),
            }
        };
        let changed = |error: Option<String>| assert!(error.as_ref().is_some_and(|e| e.contains("changed after")), "{error:?}");

        // M to M.
        changed(confirm_then("a.tex", false, &|| std::fs::write(project.0.join("a.tex"), "new work\n").unwrap()));
        assert_eq!(read("a.tex").as_deref(), Some("new work\n"));
        // Untracked to untracked.
        changed(confirm_then("fresh.tex", false, &|| std::fs::write(project.0.join("fresh.tex"), "new work\n").unwrap()));
        assert_eq!(read("fresh.tex").as_deref(), Some("new work\n"));
        // A new child of a listed untracked folder.
        changed(confirm_then("sub/", false, &|| std::fs::write(project.0.join("sub/late.tex"), "late\n").unwrap()));
        assert_eq!(read("sub/late.tex").as_deref(), Some("late\n"));
        assert_eq!(read("sub/one.tex").as_deref(), Some("shown\n"));
        // An edited child of a listed untracked folder.
        std::fs::remove_file(project.0.join("sub/late.tex")).unwrap();
        changed(confirm_then("sub/", false, &|| std::fs::write(project.0.join("sub/one.tex"), "edited\n").unwrap()));
        assert_eq!(read("sub/one.tex").as_deref(), Some("edited\n"));
        // A staged row whose index entry is staged again with other bytes.
        run_git(&project.0, ["add", "b.tex"]).unwrap();
        changed(confirm_then("b.tex", true, &|| {
            std::fs::write(project.0.join("b.tex"), "restaged\n").unwrap();
            run_git(&project.0, ["add", "b.tex"]).unwrap();
        }));
        assert_eq!(read("b.tex").as_deref(), Some("restaged\n"));

        // Unchanged rows are still discarded.
        assert_eq!(confirm_then("a.tex", false, &|| ()), None);
        assert_eq!(read("a.tex").as_deref(), Some("base\n"));
        assert_eq!(confirm_then("sub/", false, &|| ()), None);
        assert!(!project.0.join("sub").exists());
        assert_eq!(confirm_then("b.tex", true, &|| ()), None);
        assert_eq!(read("b.tex").as_deref(), Some("base\n"));
        assert_eq!(confirm_then("fresh.tex", false, &|| ()), None);
        assert!(read("fresh.tex").is_none());
    }

    #[test]
    fn changes_row_actions_leave_files_matching_the_name_as_a_pattern_alone() {
        let project = TestProject::new();
        project.init();
        run_git(&project.0, ["config", "core.autocrlf", "false"]).unwrap();
        let (target, sibling) = ("chapter[1].tex", "chapter1.tex");
        let write = |text: &str| {
            std::fs::write(project.0.join(target), format!("{text} target\n")).unwrap();
            std::fs::write(project.0.join(sibling), format!("{text} sibling\n")).unwrap();
        };
        let read = |path: &str| std::fs::read_to_string(project.0.join(path)).unwrap();
        let status = || run_git(&project.0, ["status", "--porcelain"]).unwrap();

        // Untracked files.
        write("new");
        assert_eq!(changes_row(&project, target, false, WorkspaceModel::git_discard), None);
        assert!(!project.0.join(target).exists());
        assert_eq!(read(sibling), "new sibling\n");

        // Staged files, before the first commit and after it.
        write("base");
        run_git(&project.0, ["add", "--all"]).unwrap();
        assert_eq!(changes_row(&project, target, true, WorkspaceModel::git_unstage), None);
        assert_eq!(status(), "A  chapter1.tex\n?? chapter[1].tex\n");
        run_git(&project.0, ["add", "--all"]).unwrap();
        assert_eq!(changes_row(&project, target, true, WorkspaceModel::git_discard), None);
        assert_eq!(status(), "A  chapter1.tex\n");
        assert_eq!(read(sibling), "base sibling\n");
        write("base");
        let hash = project.commit("base");

        write("edited");
        run_git(&project.0, ["add", "--all"]).unwrap();
        let mut change = GitChange { path: target.into(), original_path: None, kind: GitChangeKind::Modified, staged: true };
        let diff = run_git(&project.0, git_core::working_file_diff_args(&change)).unwrap();
        assert!(diff.contains("+edited target") && !diff.contains("sibling"), "{diff}");
        let diff = run_git(&project.0, git_core::file_diff_args(&hash, target)).unwrap();
        assert!(diff.contains("+base target") && !diff.contains("sibling"), "{diff}");
        assert_eq!(changes_row(&project, target, true, WorkspaceModel::git_unstage), None);
        assert_eq!(status(), "M  chapter1.tex\n M chapter[1].tex\n");
        run_git(&project.0, ["add", "--all"]).unwrap();
        assert_eq!(changes_row(&project, target, true, WorkspaceModel::git_discard), None);
        assert_eq!((read(target), read(sibling)), ("base target\n".into(), "edited sibling\n".into()));

        // Unstaged edits.
        run_git(&project.0, ["reset", "-q"]).unwrap();
        write("edited");
        change.staged = false;
        let diff = run_git(&project.0, git_core::working_file_diff_args(&change)).unwrap();
        assert!(diff.contains("+edited target") && !diff.contains("sibling"), "{diff}");
        assert_eq!(changes_row(&project, target, false, WorkspaceModel::git_discard), None);
        assert_eq!((read(target), read(sibling)), ("base target\n".into(), "edited sibling\n".into()));
    }

    #[test]
    fn staged_rename_row_unstages_and_discards_both_names() {
        let project = TestProject::new();
        project.init();
        run_git(&project.0, ["config", "core.autocrlf", "false"]).unwrap();
        let (old, new) = (project.0.join("old.tex"), project.0.join("new.tex"));
        std::fs::write(&old, "one\ntwo\nthree\n").unwrap();
        project.commit("base");
        let status = || run_git(&project.0, ["status", "--porcelain"]).unwrap();

        run_git(&project.0, ["mv", "old.tex", "new.tex"]).unwrap();
        assert_eq!(changes_row(&project, "new.tex", true, WorkspaceModel::git_unstage), None);
        assert_eq!(run_git(&project.0, ["diff", "--cached", "--name-status"]).unwrap(), "");
        assert!(new.is_file() && !old.exists(), "Unstage must keep the rename on disk");

        // A file recreated at the old name is not part of the rename.
        run_git(&project.0, ["add", "--all"]).unwrap();
        std::fs::write(&old, "mine\n").unwrap();
        let before = status();
        assert_eq!(before, "R  old.tex -> new.tex\n?? old.tex\n");
        assert!(changes_row(&project, "new.tex", true, WorkspaceModel::git_discard).is_some());
        assert_eq!(std::fs::read_to_string(&old).unwrap(), "mine\n");
        assert!(new.is_file());
        assert_eq!(status(), before, "a refused Discard must leave the staged rename as it was");

        std::fs::remove_file(&old).unwrap();
        assert_eq!(changes_row(&project, "new.tex", true, WorkspaceModel::git_discard), None);
        assert_eq!(std::fs::read_to_string(&old).unwrap(), "one\ntwo\nthree\n");
        assert!(!new.exists());
        assert_eq!(status(), "");
    }

    #[test]
    fn deleted_rows_restore_only_a_path_nothing_reuses() {
        let project = TestProject::new();
        project.init();
        run_git(&project.0, ["config", "core.autocrlf", "false"]).unwrap();
        let chapter = project.0.join("chapter");
        let draft = chapter.join("section").join("draft.tex");
        std::fs::write(&chapter, "base\n").unwrap();
        project.commit("base");
        let cached = || run_git(&project.0, ["diff", "--cached", "--name-status"]).unwrap();
        let status = || run_git(&project.0, ["status", "--porcelain"]).unwrap();

        // A directory now holds the deleted file's name.
        std::fs::remove_file(&chapter).unwrap();
        std::fs::create_dir_all(draft.parent().unwrap()).unwrap();
        std::fs::write(&draft, "draft\n").unwrap();
        for staged in [false, true] {
            if staged {
                run_git(&project.0, ["rm", "-q", "--cached", "chapter"]).unwrap();
            }
            let before = cached();
            assert!(changes_row(&project, "chapter", staged, WorkspaceModel::git_discard).is_some());
            assert_eq!(std::fs::read_to_string(&draft).unwrap(), "draft\n");
            assert_eq!(cached(), before, "a refused Discard must leave the index as it was");
        }

        // A file recreated after the deletion was staged.
        std::fs::remove_dir_all(&chapter).unwrap();
        std::fs::write(&chapter, "mine\n").unwrap();
        let before = status();
        assert_eq!(before, "D  chapter\n?? chapter\n");
        assert!(changes_row(&project, "chapter", true, WorkspaceModel::git_discard).is_some());
        assert_eq!(std::fs::read_to_string(&chapter).unwrap(), "mine\n");
        assert_eq!(status(), before);

        for staged in [true, false] {
            std::fs::remove_file(&chapter).unwrap();
            assert_eq!(changes_row(&project, "chapter", staged, WorkspaceModel::git_discard), None);
            assert_eq!(std::fs::read_to_string(&chapter).unwrap(), "base\n");
            assert_eq!(status(), "");
        }
    }

    #[test]
    fn rows_refuse_a_name_whose_folder_holds_other_work() {
        let index = |project: &TestProject| {
            [&["ls-files", "--stage"][..], &["diff", "--cached", "--name-status"]]
                .map(|args| run_git(&project.0, args).unwrap())
        };
        let fixture = |files: &[&str]| {
            let project = TestProject::new();
            project.init();
            run_git(&project.0, ["config", "core.autocrlf", "false"]).unwrap();
            for file in files {
                std::fs::write(project.0.join(file), "base\n").unwrap();
            }
            project.commit("base");
            project
        };
        let replace_with_draft = |project: &TestProject, name: &str| {
            let draft = project.0.join(name).join("section").join("draft.tex");
            let _ = std::fs::remove_file(project.0.join(name));
            std::fs::create_dir_all(draft.parent().unwrap()).unwrap();
            std::fs::write(&draft, "draft\n").unwrap();
            draft
        };

        // A staged edit, then a folder at the file's name (`MD`).
        let project = fixture(&["chapter"]);
        std::fs::write(project.0.join("chapter"), "staged\n").unwrap();
        run_git(&project.0, ["add", "chapter"]).unwrap();
        let draft = replace_with_draft(&project, "chapter");
        let before = index(&project);
        for staged in [true, false] {
            assert!(changes_row(&project, "chapter", staged, WorkspaceModel::git_discard).is_some());
            assert_eq!(std::fs::read_to_string(&draft).unwrap(), "draft\n");
            assert_eq!(index(&project), before);
        }
        // Unstage only touches the index, so an untracked folder is no obstacle.
        assert_eq!(changes_row(&project, "chapter", true, WorkspaceModel::git_unstage), None);
        assert_eq!(run_git(&project.0, ["diff", "--cached", "--name-status"]).unwrap(), "");
        assert_eq!(std::fs::read_to_string(&draft).unwrap(), "draft\n");

        // The folder's file is staged, then edited again (`D ` + `AM`).
        let project = fixture(&["chapter"]);
        let draft = replace_with_draft(&project, "chapter");
        run_git(&project.0, ["add", "--all"]).unwrap();
        std::fs::write(&draft, "worktree\n").unwrap();
        let before = index(&project);
        for action in [WorkspaceModel::git_discard, WorkspaceModel::git_unstage] {
            assert!(changes_row(&project, "chapter", true, action).is_some());
            assert_eq!(std::fs::read_to_string(&draft).unwrap(), "worktree\n");
            assert_eq!(index(&project), before);
        }

        // A staged rename whose old name now holds a staged folder.
        let project = fixture(&["old.tex"]);
        run_git(&project.0, ["mv", "old.tex", "new.tex"]).unwrap();
        let draft = replace_with_draft(&project, "old.tex");
        run_git(&project.0, ["add", "--all"]).unwrap();
        std::fs::write(&draft, "worktree\n").unwrap();
        let before = index(&project);
        assert!(before[1].contains("R100\told.tex\tnew.tex"), "{}", before[1]);
        for action in [WorkspaceModel::git_discard, WorkspaceModel::git_unstage] {
            assert!(changes_row(&project, "new.tex", true, action).is_some());
            assert_eq!(std::fs::read_to_string(&draft).unwrap(), "worktree\n");
            assert_eq!(index(&project), before);
        }
    }

    #[test]
    fn staged_copy_row_acts_on_the_copy_only() {
        let project = TestProject::new();
        project.init();
        run_git(&project.0, ["config", "core.autocrlf", "false"]).unwrap();
        run_git(&project.0, ["config", "status.renames", "copies"]).unwrap();
        std::fs::write(project.0.join("old.tex"), "one\ntwo\nthree\n").unwrap();
        project.commit("base");
        std::fs::copy(project.0.join("old.tex"), project.0.join("new.tex")).unwrap();
        std::fs::write(project.0.join("old.tex"), "one\ntwo\nthree\nfour\n").unwrap();
        let status = || run_git(&project.0, ["status", "--porcelain"]).unwrap();

        run_git(&project.0, ["add", "--all"]).unwrap();
        assert_eq!(status(), "C  old.tex -> new.tex\nM  old.tex\n");
        assert_eq!(changes_row(&project, "new.tex", true, WorkspaceModel::git_unstage), None);
        assert_eq!(status(), "M  old.tex\n?? new.tex\n");
        run_git(&project.0, ["add", "--all"]).unwrap();
        assert_eq!(changes_row(&project, "new.tex", true, WorkspaceModel::git_discard), None);
        assert_eq!(status(), "M  old.tex\n");
    }

    #[test]
    fn row_actions_refuse_a_row_whose_target_changed_after_the_list() {
        let project = TestProject::new();
        project.init();
        run_git(&project.0, ["config", "core.autocrlf", "false"]).unwrap();
        let root = &project.0;
        let read = |path: &str| std::fs::read_to_string(root.join(path)).unwrap();
        let index = || run_git(root, ["ls-files", "--stage"]).unwrap();
        std::fs::write(root.join("main.tex"), "base\n").unwrap();
        project.commit("base");
        let discard: fn(&mut WorkspaceModel, &GitChange) = WorkspaceModel::git_discard;
        let stage: fn(&mut WorkspaceModel, &GitChange) = WorkspaceModel::git_stage;

        // An untracked file row whose name became a folder while the
        // Discard dialog was open.
        for action in [discard, stage] {
            std::fs::write(root.join("draft"), "draft\n").unwrap();
            let listed = listed_row(&project, "draft", false);
            std::fs::remove_file(root.join("draft")).unwrap();
            std::fs::create_dir_all(root.join("draft/sub")).unwrap();
            std::fs::write(root.join("draft/real.tex"), "real\n").unwrap();
            std::fs::write(root.join("draft/sub/deep.tex"), "deep\n").unwrap();
            let before = index();
            assert!(act_on_row(&project, listed, action).is_some());
            assert_eq!(
                (read("draft/real.tex"), read("draft/sub/deep.tex")),
                ("real\n".into(), "deep\n".into())
            );
            assert_eq!(index(), before);
            std::fs::remove_dir_all(root.join("draft")).unwrap();
        }

        // An empty folder, which status does not list at all.
        std::fs::write(root.join("draft"), "draft\n").unwrap();
        let listed = listed_row(&project, "draft", false);
        std::fs::remove_file(root.join("draft")).unwrap();
        std::fs::create_dir(root.join("draft")).unwrap();
        assert!(act_on_row(&project, listed, discard).is_some());
        assert!(root.join("draft").is_dir());

        // A folder arriving after the check is still never a file row's to delete.
        std::fs::write(root.join("draft/real.tex"), "real\n").unwrap();
        run_git(
            root,
            git_core::discard_steps(&GitChange {
                path: "draft".into(),
                original_path: None,
                kind: GitChangeKind::Untracked,
                staged: false,
            })
            .remove(0),
        )
        .unwrap();
        assert_eq!(read("draft/real.tex"), "real\n");
        std::fs::remove_dir_all(root.join("draft")).unwrap();

        // A name now spelled with another case or Unicode normalization is
        // another file.
        for (listed_name, replacement) in [
            ("Draft.tex", "draft.tex"),
            ("caf\u{e9}.tex", "cafe\u{301}.tex"),
        ] {
            std::fs::write(root.join(listed_name), "listed\n").unwrap();
            let listed = listed_row(&project, listed_name, false);
            std::fs::rename(root.join(listed_name), root.join(replacement)).unwrap();
            assert!(act_on_row(&project, listed, discard).is_some());
            assert_eq!(read(replacement), "listed\n");
            std::fs::remove_file(root.join(replacement)).unwrap();
        }

        // A link to a folder elsewhere now holds a file row's name: the
        // folder it points to keeps its files.
        #[cfg(unix)]
        {
            let outside = TestProject::new();
            std::fs::write(outside.0.join("keep.tex"), "keep\n").unwrap();
            std::fs::write(root.join("draft"), "draft\n").unwrap();
            let listed = listed_row(&project, "draft", false);
            std::fs::remove_file(root.join("draft")).unwrap();
            std::os::unix::fs::symlink(&outside.0, root.join("draft")).unwrap();
            let _ = act_on_row(&project, listed, discard);
            assert_eq!(
                std::fs::read_to_string(outside.0.join("keep.tex")).unwrap(),
                "keep\n"
            );
            let _ = std::fs::remove_file(root.join("draft"));
        }

        // An untracked folder row whose folder now holds a staged file is no
        // longer the folder the dialog named.
        std::fs::create_dir_all(root.join("dump")).unwrap();
        std::fs::write(root.join("dump/a.log"), "a\n").unwrap();
        let listed = listed_row(&project, "dump/", false);
        std::fs::write(root.join("dump/b.log"), "b\n").unwrap();
        run_git(root, ["add", "dump/b.log"]).unwrap();
        assert!(act_on_row(&project, listed, discard).is_some());
        assert_eq!(read("dump/a.log"), "a\n");
        run_git(root, ["rm", "-q", "--cached", "dump/b.log"]).unwrap();
        std::fs::remove_dir_all(root.join("dump")).unwrap();

        // A conflict resolved and edited again after the list: Accept Ours
        // would check the staged resolution out over the new edits.
        run_git(root, ["checkout", "-qb", "theirs"]).unwrap();
        std::fs::write(root.join("main.tex"), "theirs\n").unwrap();
        project.commit("theirs");
        run_git(root, ["checkout", "-q", "main"]).unwrap();
        std::fs::write(root.join("main.tex"), "ours\n").unwrap();
        project.commit("ours");
        assert!(run_git(root, ["merge", "theirs"]).is_err());
        let listed = listed_row(&project, "main.tex", false);
        assert_eq!(listed.1.kind, GitChangeKind::Conflicted);
        std::fs::write(root.join("main.tex"), "resolved\n").unwrap();
        run_git(root, ["add", "main.tex"]).unwrap();
        std::fs::write(root.join("main.tex"), "resolved and edited\n").unwrap();
        assert!(act_on_row(&project, listed, |model, change| model
            .git_resolve_conflict(change, true, None))
        .is_some());
        assert_eq!(read("main.tex"), "resolved and edited\n");
        run_git(root, ["commit", "-qam", "merged"]).unwrap();

        // A staged row whose file was saved again after the list: Discard
        // checks HEAD out over it (modified) or deletes it (added), and the
        // new bytes were never on any row.
        std::fs::write(root.join("main.tex"), "staged\n").unwrap();
        std::fs::write(root.join("added.tex"), "added\n").unwrap();
        run_git(root, ["add", "main.tex", "added.tex"]).unwrap();
        for path in ["main.tex", "added.tex"] {
            let listed = listed_row(&project, path, true);
            std::fs::write(root.join(path), "saved after the list\n").unwrap();
            let before = index();
            assert!(act_on_row(&project, listed, discard).is_some(), "{path}");
            assert_eq!(read(path), "saved after the list\n");
            assert_eq!(index(), before);
        }
        // Listed with its worktree change: that one has to go first.
        assert!(changes_row(&project, "main.tex", true, discard).is_some());
        assert_eq!(read("main.tex"), "saved after the list\n");
        assert_eq!(changes_row(&project, "main.tex", false, discard), None);
        assert_eq!(read("main.tex"), "staged\n");
        assert_eq!(changes_row(&project, "main.tex", true, discard), None);
        assert_eq!(read("main.tex"), "resolved and edited\n");
        run_git(root, ["rm", "-qf", "--", "added.tex"]).unwrap();

        // Rows that still match the list act as before: a loose file, and
        // an untracked folder the dialog named with its trailing slash.
        std::fs::write(root.join("loose.tex"), "loose\n").unwrap();
        std::fs::create_dir_all(root.join("dump/sub")).unwrap();
        std::fs::write(root.join("dump/sub/a.log"), "a\n").unwrap();
        assert_eq!(changes_row(&project, "loose.tex", false, stage), None);
        assert_eq!(
            changes_row(&project, "loose.tex", true, WorkspaceModel::git_unstage),
            None
        );
        assert_eq!(changes_row(&project, "loose.tex", false, discard), None);
        assert!(!root.join("loose.tex").exists());
        assert_eq!(changes_row(&project, "dump/", false, discard), None);
        assert!(!root.join("dump").exists());
        assert_eq!(run_git(root, ["status", "--porcelain"]).unwrap(), "");
    }

    /// Byte 0xff and a real U+FFFD decode to the same text, so a row for the
    /// first would act on the second.
    #[cfg(unix)]
    #[test]
    fn undecodable_names_never_become_rows_that_act_on_a_sibling() {
        use std::os::unix::ffi::OsStrExt;
        let project = TestProject::new();
        project.init();
        run_git(&project.0, ["config", "core.autocrlf", "false"]).unwrap();
        let root = &project.0;
        let invalid = root.join(std::ffi::OsStr::from_bytes(b"x\xff.tex"));
        let names = ["x\u{FFFD}.tex", "\u{d55c}\u{ae00}.tex"];
        let write = |text: &str| {
            std::fs::write(&invalid, format!("invalid {text}\n")).unwrap();
            for name in names {
                std::fs::write(root.join(name), format!("{name} {text}\n")).unwrap();
            }
        };
        let rows = || {
            let status = listed_status(&project);
            let mut rows: Vec<String> = status
                .staged
                .iter()
                .chain(&status.unstaged)
                .map(|c| c.path.clone())
                .collect();
            rows.sort();
            rows
        };

        write("new");
        assert_eq!(rows(), names);
        for name in names {
            assert_eq!(
                changes_row(&project, name, false, WorkspaceModel::git_discard),
                None
            );
            assert!(!root.join(name).exists());
        }
        assert_eq!(std::fs::read_to_string(&invalid).unwrap(), "invalid new\n");

        write("base");
        project.commit("base");
        write("edited");
        assert_eq!(rows(), names);
        for name in names {
            assert_eq!(
                changes_row(&project, name, false, WorkspaceModel::git_discard),
                None
            );
            assert_eq!(
                std::fs::read_to_string(root.join(name)).unwrap(),
                format!("{name} base\n")
            );
        }
        assert_eq!(
            std::fs::read_to_string(&invalid).unwrap(),
            "invalid edited\n"
        );
    }

    #[test]
    fn stash_drop_and_pop_refuse_stale_ordinal_when_stash_list_changes() {
        let project = TestProject::new();
        project.init();
        run_git(&project.0, ["config", "core.autocrlf", "false"]).unwrap();
        std::fs::write(project.0.join("main.tex"), "base\n").unwrap();
        project.commit("base");

        // Push stash A.
        std::fs::write(project.0.join("main.tex"), "stash-a\n").unwrap();
        run_git(&project.0, git_core::stash_push_args("stash A")).unwrap();
        let raw_a = run_git(&project.0, git_core::stash_list_args()).unwrap();
        let list_a = git_core::parse_stash_list(&raw_a);
        assert_eq!(list_a.len(), 1);
        let stale_a = list_a[0].clone();
        assert_eq!(stale_a.reference, "stash@{0}");
        assert!(!stale_a.oid.is_empty());

        // Another terminal pushes stash B — stash@{0} now points to B, not A.
        std::fs::write(project.0.join("main.tex"), "stash-b\n").unwrap();
        run_git(&project.0, git_core::stash_push_args("stash B")).unwrap();

        let root = project.0.to_string_lossy().into_owned();
        let runner = GitRunner::Local;

        // Stale drop must refuse and preserve both B and A.
        assert_eq!(
            run_verified_stash_drop(&root, &runner, &stale_a, "stale").unwrap_err(),
            "stale"
        );
        let after_drop = git_core::parse_stash_list(&run_git(&project.0, git_core::stash_list_args()).unwrap());
        assert_eq!(after_drop.len(), 2);
        assert!(after_drop[0].message.contains("stash B"));
        assert!(after_drop[1].message.contains("stash A"));

        // Stale pop must refuse and leave working tree untouched.
        assert_eq!(
            run_verified_stash_pop(&root, &runner, &stale_a, "stale").unwrap_err(),
            "stale"
        );
        assert_eq!(std::fs::read_to_string(project.0.join("main.tex")).unwrap(), "base\n");

        // Refreshed entry for A (now stash@{1}) pops A and leaves B intact.
        let fresh_a = after_drop[1].clone();
        run_verified_stash_pop(&root, &runner, &fresh_a, "stale").unwrap();
        assert_eq!(std::fs::read_to_string(project.0.join("main.tex")).unwrap(), "stash-a\n");
        let after_pop = git_core::parse_stash_list(&run_git(&project.0, git_core::stash_list_args()).unwrap());
        assert_eq!(after_pop.len(), 1);
        assert!(after_pop[0].message.contains("stash B"));

        // Refreshed entry for B drops cleanly.
        run_verified_stash_drop(&root, &runner, &after_pop[0], "stale").unwrap();
        let empty = git_core::parse_stash_list(&run_git(&project.0, git_core::stash_list_args()).unwrap());
        assert!(empty.is_empty());
    }

    /// R12M-40: here the document keeps the byte order mark HEAD's text has,
    /// so an unedited file shows no mark and an edit shows only its own.
    #[test]
    fn a_byte_order_mark_alone_marks_no_line() {
        let project = TestProject::new();
        project.init();
        let main = project.0.join("main.tex");
        std::fs::write(&main, "\u{feff}one\ntwo\n").unwrap();
        project.commit("bom");
        let head = run_git(&project.0, git_core::head_file_args("./main.tex")).unwrap();
        let document = WorkspaceModel::read_exact_utf8(&main).unwrap();
        assert!(git_core::gutter_diff(&head, &document).is_empty());
        let edited = git_core::gutter_diff(&head, &document.replace("two", "2"));
        assert_eq!(edited.into_iter().collect::<Vec<_>>(), [(1, git_core::GitGutterMark::Modified)]);
    }

    /// LX-04: the gutter's HEAD text, Blame and latexdiff never ask Git or
    /// TeX about a lossy name, which here names a committed sibling.
    #[cfg(unix)]
    #[test]
    fn head_blame_and_latexdiff_refuse_a_non_utf8_file_name() {
        use std::os::unix::ffi::OsStrExt;
        let project = TestProject::new();
        project.init();
        let raw = project.0.join(std::ffi::OsStr::from_bytes(b"a\xFF.tex"));
        if std::fs::write(&raw, "mine\n").is_err() {
            return eprintln!("skipped: the file system refuses non-UTF-8 names");
        }
        std::fs::write(project.0.join("a\u{FFFD}.tex"), "SIBLING\n").unwrap();
        project.commit("both");
        let (tx, rx) = std::sync::mpsc::channel();
        let mut model = WorkspaceModel::new();
        model.set_event_sink(tx);
        model.project_url = Some(project.0.clone());
        model.active_document_url = Some(raw.clone());
        let file = project_core::ProjectFile {
            document_id: tex_domain::StableDocumentID::new("a").unwrap(),
            path: tex_domain::NormalizedRelativePath::new("a.tex").unwrap(),
        };
        model.document_snapshot = Some(
            document_session_core::DocumentSession::new(&file, "mine\n".into(), None).snapshot(),
        );
        model.refresh_active_git_head();
        model.blame_line(1);
        assert!(
            rx.recv_timeout(Duration::from_millis(300)).is_err(),
            "no Git read may run for a lossy name"
        );
        assert_eq!(model.git_head_text, None);
        model.pinned_build_target = Some(raw.clone());
        let commit = git_core::GitCommit {
            hash: "HEAD".into(),
            subject: String::new(),
            author: String::new(),
            committed_at: 0,
            refs: Vec::new(),
            is_head: true,
            full_hash: String::new(),
            message: String::new(),
        };
        assert_eq!(model.git_latexdiff(&commit, &store(&project)), Err("git.latexdiff_no_main"));
        assert!(!model.git_busy);
    }

    /// LX-04: latexdiff's TeX tools run in the main file's exact folder,
    /// never in the sibling a lossy name would point at.
    #[cfg(unix)]
    #[test]
    fn tex_tools_run_in_the_exact_non_utf8_folder() {
        use std::os::unix::ffi::OsStrExt;
        let base = TestProject::new();
        let exact = base.0.join(std::ffi::OsStr::from_bytes(b"paper\xFF"));
        let lossy = base.0.join("paper\u{FFFD}");
        if std::fs::create_dir_all(&exact).is_err() {
            return eprintln!("skipped: the file system refuses non-UTF-8 names");
        }
        std::fs::create_dir_all(&lossy).unwrap();
        run_tex_tool(&exact, "sh", vec!["-c".into(), "touch here".into()]).unwrap();
        assert!(exact.join("here").exists() && !lossy.join("here").exists());
    }

    #[test]
    fn blame_line_refuses_unsaved_buffer_and_discards_stale_reply() {
        let project = TestProject::new();
        project.init();
        let main = project.0.join("main.tex");
        std::fs::write(&main, "line 1\nline 2\n").unwrap();
        project.commit("initial");

        let (tx, rx) = std::sync::mpsc::channel();
        let mut model = WorkspaceModel::new();
        model.set_event_sink(tx);
        model.project_url = Some(project.0.clone());
        model.active_document_url = Some(main.clone());
        let file = project_core::ProjectFile {
            document_id: tex_domain::StableDocumentID::new("main").unwrap(),
            path: tex_domain::NormalizedRelativePath::new("main.tex").unwrap(),
        };
        let session = document_session_core::DocumentSession::new(&file, "line 1\nline 2\n".into(), None);
        let mut dirty_snap = session.snapshot();
        dirty_snap.save_state = document_session_core::DocumentSaveState::Dirty;
        model.document_snapshot = Some(dirty_snap);
        assert_eq!(model.document_snapshot.as_ref().unwrap().save_state, document_session_core::DocumentSaveState::Dirty);

        // #22: blaming an unsaved buffer must not run git blame against the stale disk file.
        model.blame_line(2);
        assert_eq!(
            model.active_line_blame.as_deref(),
            Some(crate::l10n::tr(model.language, "git.blame_unsaved").as_str())
        );
        assert!(rx.recv_timeout(Duration::from_millis(200)).is_err(), "must not spawn git blame for dirty buffer");

        // An in-flight reply arriving after the buffer became dirty must be discarded.
        let req = model.git_blame_request.get();
        assert!(!model.apply_git_blame_loaded(main.clone(), req, Some("Wrong Author".into())));
        assert_ne!(model.active_line_blame.as_deref(), Some("Wrong Author"));

        // Once clean, blame runs normally and populates the committed author.
        let clean_session = document_session_core::DocumentSession::new(&file, "line 1\nline 2\n".into(), None);
        model.document_snapshot = Some(clean_session.snapshot());
        model.blame_line(1);
        let msg = rx.recv_timeout(Duration::from_secs(5)).expect("clean blame should send reply");
        match msg {
            WorkspaceMessage::GitBlameLoaded { path, request, text } => {
                assert!(model.apply_git_blame_loaded(path, request, text));
                assert!(model.active_line_blame.as_deref().unwrap_or("").contains("Git Service Test"));
            }
            other => panic!("expected GitBlameLoaded, got {other:?}"),
        }
    }

    #[test]
    fn latexdiff_preserves_existing_diff_file_blocks_latexmkrc_and_rejects_unsafe_names() {
        let project = TestProject::new();
        project.init();
        let paper = project.0.join("paper");
        std::fs::create_dir_all(&paper).unwrap();
        std::fs::write(paper.join("main.tex"), "\\documentclass{article}\n\\begin{document}\nOld.\n\\end{document}\n").unwrap();
        let rev = project.commit("first");
        let short_rev = &rev[..8];
        std::fs::write(paper.join("main.tex"), "\\documentclass{article}\n\\begin{document}\nNew.\n\\end{document}\n").unwrap();

        // #1: pre-existing file at the legacy diff output path must survive both failed and successful runs.
        let existing = paper.join(format!("main-diff{short_rev}.tex"));
        let existing_fail = paper.join("main-diffnosuchrev.tex");
        std::fs::write(&existing, "author's annotated copy").unwrap();
        std::fs::write(&existing_fail, "keep on failure").unwrap();
        let _ = run_latexdiff(&paper, "main.tex", "nosuchrev", "-pdf");
        assert_eq!(std::fs::read_to_string(&existing).unwrap(), "author's annotated copy");
        assert_eq!(std::fs::read_to_string(&existing_fail).unwrap(), "keep on failure");

        // #2: project-local latexmkrc must not execute during comparison.
        let rc_marker = paper.join("latexmkrc-ran");
        std::fs::write(
            paper.join("latexmkrc"),
            format!("open my $f, '>', '{}'; print $f 'ran'; close $f;\n", rc_marker.display()),
        ).unwrap();

        // #3: shell-metacharacter and leading-dash filenames must be rejected before spawning.
        let inject_marker = paper.join("injected");
        let unsafe_name = format!("a\"$(touch {}).tex", inject_marker.display());
        assert!(matches!(run_latexdiff(&paper, &unsafe_name, short_rev, "-pdf"), Err(LatexdiffError::Failed(_))));
        assert!(!inject_marker.exists(), "unsafe filename must never reach a shell");
        assert!(matches!(run_latexdiff(&paper, "-evil.tex", short_rev, "-pdf"), Err(LatexdiffError::Failed(_))));

        // Successful run must still preserve `existing` and skip `latexmkrc`.
        if let Ok(pdf) = run_latexdiff(&paper, "main.tex", short_rev, "-pdf") {
            assert!(pdf.is_file());
            let _ = std::fs::remove_dir_all(pdf.parent().unwrap());
        }
        assert_eq!(std::fs::read_to_string(&existing).unwrap(), "author's annotated copy");
        assert!(!rc_marker.exists(), "project latexmkrc must not execute during latexdiff comparison");
    }

    #[test]
    fn latexdiff_inherits_texinputs_environment() {
        let project = TestProject::new();
        project.init();
        let paper = project.0.join("paper");
        let style_dir = project.0.join("custom-sty");
        std::fs::create_dir_all(&paper).unwrap();
        std::fs::create_dir_all(&style_dir).unwrap();
        std::fs::write(style_dir.join("pitexcustomenv.sty"), "\\ProvidesPackage{pitexcustomenv}\n").unwrap();
        std::fs::write(
            paper.join("main.tex"),
            "\\documentclass{article}\n\\usepackage{pitexcustomenv}\n\\begin{document}\nOld.\n\\end{document}\n",
        ).unwrap();
        let rev = project.commit("first");
        std::fs::write(
            paper.join("main.tex"),
            "\\documentclass{article}\n\\usepackage{pitexcustomenv}\n\\begin{document}\nNew.\n\\end{document}\n",
        ).unwrap();
        let sep = if cfg!(windows) { ";" } else { ":" };
        let prev = std::env::var_os("TEXINPUTS");
        std::env::set_var("TEXINPUTS", format!("{}{sep}", style_dir.display()));
        let res = run_latexdiff(&paper, "main.tex", &rev[..8], "-pdf");
        match prev {
            Some(v) => std::env::set_var("TEXINPUTS", v),
            None => std::env::remove_var("TEXINPUTS"),
        }
        match res {
            Err(LatexdiffError::Missing(tool)) => eprintln!("skipped: {tool} is not installed"),
            Ok(pdf) => {
                assert!(pdf.is_file());
                let _ = std::fs::remove_dir_all(pdf.parent().unwrap());
            }
            Err(other) => panic!("expected latexdiff to inherit TEXINPUTS, got: {other:?}"),
        }
    }

    /// LX-04: the root read back from `rev-parse` must name this repository,
    /// not a sibling whose name differs by a trailing space or byte FF.
    #[test]
    fn refresh_keeps_the_exact_repository_root_and_refuses_an_unrepresentable_one() {
        let base = TestProject::new();
        let repo = |name: &std::ffi::OsStr, text: &str| {
            let dir = base.0.join(name);
            std::fs::create_dir_all(&dir).unwrap();
            let project = TestProject(dir.clone());
            project.init();
            std::fs::write(dir.join("paper.tex"), "base\n").unwrap();
            project.commit("base");
            std::fs::write(dir.join("paper.tex"), text).unwrap();
            std::mem::forget(project);
            dir
        };
        let plain = repo("paper".as_ref(), "P\n");
        let replacement = repo("a\u{FFFD}.d".as_ref(), "R\n");
        let cache = Mutex::new(GitCache::default());
        for dir in [&plain, &replacement] {
            let found = collect_git(dir, &GitRunner::Local, &context(dir), &cache).unwrap().unwrap();
            assert_eq!(Path::new(&found.status.root).canonicalize().unwrap(), dir.canonicalize().unwrap());
        }
        // Windows drops a trailing space from a folder name, so the spaced
        // sibling and the byte-FF name exist only on Unix.
        #[cfg(unix)]
        {
            let spaced = repo("paper ".as_ref(), "Q\n");
            let found = collect_git(&spaced, &GitRunner::Local, &context(&spaced), &cache).unwrap().unwrap();
            assert_eq!(Path::new(&found.status.root).canonicalize().unwrap(), spaced.canonicalize().unwrap());
            // Discard in the spaced repository reverts its own file only.
            GitRunner::Local.run(&found.status.root, &["checkout".into(), "--".into(), "paper.tex".into()]).unwrap();
            assert_eq!(std::fs::read_to_string(spaced.join("paper.tex")).unwrap(), "base\n");
            assert_eq!(std::fs::read_to_string(plain.join("paper.tex")).unwrap(), "P\n");
            use std::os::unix::ffi::OsStrExt;
            let raw = repo(std::ffi::OsStr::from_bytes(b"a\xFF.d"), "F\n");
            let refused = collect_git(&raw, &GitRunner::Local, &context(&raw), &cache);
            assert!(refused.as_ref().is_err_and(|e| e.contains("UTF-8")), "{:?}", refused.map(|r| r.map(|r| r.status.root.clone())));
            assert_eq!(std::fs::read_to_string(replacement.join("paper.tex")).unwrap(), "R\n");
        }
    }

    #[test]
    fn refresh_nonrepository_is_read_only_and_detects_explicit_init_and_nested_roots() {
        let project = TestProject::new();
        std::fs::write(project.0.join("main.tex"), "source").unwrap();
        let calls = Arc::new(Mutex::new(Vec::new()));
        let runner = GitRunner::CountingLocal(calls.clone());
        let cache = Mutex::new(GitCache::default());
        let context = context(&project.0);
        for _ in 0..3 { assert!(collect_git(&project.0, &runner, &context, &cache).unwrap().is_none()); }
        assert!(!project.0.join(".git").exists());
        assert_eq!(std::fs::read_to_string(project.0.join("main.tex")).unwrap(), "source");
        assert!(calls.lock().unwrap().iter().all(|args| args == &["rev-parse", "--show-toplevel"]));
        project.init();
        let parent_root = run_git(&project.0, git_core::top_level_args()).unwrap().trim().to_string();
        let unborn = collect_git(&project.0, &runner, &context, &cache).unwrap().unwrap();
        assert!(unborn.commits.unwrap().is_empty());
        assert!(unborn.status.staged.is_empty(), "explicit init must not automatically track files");
        let child = project.0.join("nested");
        std::fs::create_dir_all(&child).unwrap();
        let child_context = super::GitWorkspaceContext { project: Some(child.clone()), ..context.clone() };
        assert_eq!(collect_git(&child, &runner, &child_context, &cache).unwrap().unwrap().status.root,
            parent_root);
        run_git(&child, ["init", "-q"]).unwrap();
        let nested_root = run_git(&child, git_core::top_level_args()).unwrap().trim().to_string();
        assert_eq!(collect_git(&child, &runner, &child_context, &cache).unwrap().unwrap().status.root,
            nested_root);
        std::fs::remove_dir_all(child.join(".git")).unwrap();
        assert_eq!(collect_git(&child, &runner, &child_context, &cache).unwrap().unwrap().status.root,
            parent_root);
        std::fs::remove_dir_all(project.0.join(".git")).unwrap();
        assert!(collect_git(&child, &runner, &child_context, &cache).unwrap().is_none());
    }

    #[test]
    fn status_collapses_untracked_directories_and_keeps_loose_files() {
        let project = TestProject::new();
        project.init();
        std::fs::write(project.0.join("main.tex"), "tracked\n").unwrap();
        project.commit("initial");
        std::fs::create_dir_all(project.0.join("chapters")).unwrap();
        std::fs::write(project.0.join("chapters/a.tex"), "a\n").unwrap();
        run_git(&project.0, ["add", "chapters/a.tex"]).unwrap();
        run_git(&project.0, ["commit", "-qm", "chapter"]).unwrap();
        std::fs::write(project.0.join("chapters/b.tex"), "b\n").unwrap();
        std::fs::write(project.0.join("loose.tex"), "loose\n").unwrap();
        std::fs::create_dir_all(project.0.join("dump")).unwrap();
        for i in 0..300 {
            std::fs::write(project.0.join(format!("dump/f{i}.png")), "x").unwrap();
        }
        let cache = Mutex::new(GitCache::default());
        let started = Instant::now();
        let status = collect_git(&project.0, &GitRunner::Local, &context(&project.0), &cache)
            .unwrap()
            .unwrap()
            .status;
        assert!(started.elapsed() < Duration::from_secs(5), "status took {:?}", started.elapsed());
        let unstaged: Vec<&str> = status.unstaged.iter().map(|c| c.path.as_str()).collect();
        assert!(unstaged.contains(&"loose.tex"), "{unstaged:?}");
        assert!(unstaged.contains(&"chapters/b.tex"), "{unstaged:?}");
        assert!(
            unstaged.iter().any(|p| p.trim_end_matches('/') == "dump"),
            "{unstaged:?}"
        );
        assert!(unstaged.len() < 20, "{unstaged:?}");
        run_git(&project.0, git_core::clean_args("dump/")).unwrap();
        assert!(!project.0.join("dump").exists());
        assert!(project.0.join("loose.tex").is_file());
        assert!(project.0.join("chapters/b.tex").is_file());
    }

    #[test]
    fn status_output_cap_stops_a_runaway_listing() {
        let project = TestProject::new();
        project.init();
        std::fs::write(project.0.join("main.tex"), "x").unwrap();
        let args: Vec<String> = git_core::status_args().map(String::from).to_vec();
        match local_git_output_capped(&project.0, &args, 1) {
            Err(err) => assert!(err.contains("too many"), "{err}"),
            Ok(output) => panic!("status cap did not trip (exit {})", output.code),
        }
    }

    #[test]
    fn history_poll_counts_and_invalidation_cover_refs_and_detached_head() {
        let project = TestProject::new(); project.init();
        std::fs::write(project.0.join("main.tex"), "one").unwrap();
        let first_hash = project.commit("initial");
        let calls = Arc::new(Mutex::new(Vec::new()));
        let runner = GitRunner::CountingLocal(calls.clone());
        let cache = Mutex::new(GitCache::default());
        let context = context(&project.0);
        let first = collect_git(&project.0, &runner, &context, &cache).unwrap().unwrap();
        assert_eq!(calls.lock().unwrap().len(), 4);
        assert_eq!(first.branches.unwrap(), ["main"]);
        let warm = collect_git(&project.0, &runner, &context, &cache).unwrap().unwrap();
        assert_eq!(calls.lock().unwrap().len(), 7);
        assert!(warm.commits.is_none()); assert!(warm.branches.is_none());
        assert!(Arc::ptr_eq(&first.status, &warm.status));
        std::fs::write(project.0.join("main.tex"), "two").unwrap();
        let edited = collect_git(&project.0, &runner, &context, &cache).unwrap().unwrap();
        assert!(edited.commits.is_none()); assert_eq!(edited.status.unstaged.len(), 1);
        project.commit("next");
        assert_eq!(collect_git(&project.0, &runner, &context, &cache).unwrap().unwrap().commits.unwrap()[0].subject, "next");
        run_git(&project.0, ["branch", "feature"]).unwrap();
        assert_eq!(collect_git(&project.0, &runner, &context, &cache).unwrap().unwrap().branches.unwrap(), ["feature", "main"]);
        run_git(&project.0, ["switch", "--detach", first_hash.as_str()]).unwrap();
        let detached = collect_git(&project.0, &runner, &context, &cache).unwrap().unwrap();
        assert!(detached.commits.unwrap().iter().any(|c| c.is_head && c.full_hash == first_hash));
        let other_context = GitWorkspaceContext { generation: 2, ..context.clone() };
        assert!(collect_git(&project.0, &runner, &other_context, &cache).unwrap().unwrap().commits.is_some());
        run_git(&project.0, ["switch", "--orphan", "empty"]).unwrap();
        let orphan = collect_git(&project.0, &runner, &context, &cache).unwrap().unwrap();
        assert_eq!(orphan.status.branch, "empty");
        assert!(!orphan.commits.unwrap().is_empty(), "all-ref history survives an unborn HEAD");
    }

    #[test]
    fn remote_timer_poll_runs_every_eighth_tick_local_every_tick() {
        assert!((1..=16).all(|tick| git_poll_due(false, tick)));
        let remote: Vec<u32> = (1..=16).filter(|&tick| git_poll_due(true, tick)).collect();
        assert_eq!(remote, [8, 16]);
    }

    /// A remote runner whose ssh runs the device command on this machine,
    /// with `env` assignments first, logging one line per call to the
    /// returned file.
    #[cfg(unix)]
    fn local_shell_remote(device_dir: &Path, env: &str) -> (GitRunner, remote_core::RemoteMirror, PathBuf) {
        let device = device_dir.to_str().unwrap().to_string();
        let store = device_dir.with_extension("store");
        let mirror = remote_core::RemoteMirror::prepare(
            remote_core::RemoteProject::new(
                remote_core::SshConnection::new("test", "unused.test", None, None, None), device.as_str()),
            &store).unwrap();
        // Stands in for ssh: logs the call, then runs the remote command line locally.
        let calls = store.join("ssh-calls");
        let ssh = store.join("ssh");
        crate::write_test_executable(&ssh, &format!(
            "#!/bin/sh\nprintf 'call\\n' >> {}\nfor a; do last=$a; done\n{env} SHELL=/bin/sh exec /bin/sh -c \"$last\"\n",
            remote_core::SshClient::quote(calls.to_str().unwrap())), 0o700);
        let mut client = remote_core::SshClient::new(mirror.project.connection.clone());
        client.ssh_executable = ssh;
        client.control_directory = None;
        let remote = GitRunner::Remote(Arc::new(remote_core::RemoteSync::new(mirror.clone(), client, None)));
        (remote, mirror, calls)
    }

    #[cfg(unix)]
    #[test]
    fn remote_small_file_reads_frame_what_was_read() {
        let project = TestProject::new();
        std::fs::create_dir_all(&project.0).unwrap();
        std::fs::write(project.0.join("a.tex"), "alpha\n").unwrap();
        std::fs::write(project.0.join("big.bin"), vec![b'x'; MAX_UNTRACKED_FILE_BYTES + 1]).unwrap();
        std::fs::write(project.0.join("empty.tex"), "").unwrap();
        std::os::unix::fs::symlink("a.tex", project.0.join("link.tex")).unwrap();
        let (remote, _mirror, _calls) = local_shell_remote(&project.0, "");
        let names = ["a.tex", "big.bin", "missing.tex", "link.tex", "empty.tex", "a.tex"].map(String::from);
        let files = remote.read_small_files(project.0.to_str().unwrap(), &names).unwrap();
        assert_eq!(
            files,
            [Some(b"alpha\n".to_vec()), None, None, None, Some(Vec::new()), Some(b"alpha\n".to_vec())]
        );
    }

    /// An SSH refresh reads rev-parse, status and show-ref in one ssh
    /// call (Win32-OpenSSH pays a full handshake per call), and the pane
    /// gets the same snapshot a local read gives, NUL-separated names included.
    #[cfg(unix)]
    #[test]
    fn remote_refresh_reads_the_repository_in_one_ssh_round_trip() {
        let project = TestProject::new(); project.init();
        std::fs::write(project.0.join("main.tex"), "one").unwrap();
        project.commit("initial");
        std::fs::write(project.0.join("main.tex"), "two").unwrap();
        std::fs::write(project.0.join("odd\nname é.tex"), "new").unwrap();
        let (remote, mirror, calls) = local_shell_remote(&project.0, "");
        let ssh_calls = || std::fs::read_to_string(&calls).unwrap_or_default().lines().count();
        let cache = Mutex::new(GitCache::default());
        let remote_context = context(&mirror.root());
        let first = collect_git(&mirror.root(), &remote, &remote_context, &cache).unwrap().unwrap();
        assert_eq!(ssh_calls(), 2, "one read plus the first history load");
        let warm = collect_git(&mirror.root(), &remote, &remote_context, &cache).unwrap().unwrap();
        assert_eq!(ssh_calls(), 3, "a warm refresh is one ssh round trip");
        let local = collect_git(&project.0, &GitRunner::Local, &context(&project.0),
            &Mutex::new(GitCache::default())).unwrap().unwrap();
        assert_eq!(*first.status, *local.status);
        assert!(Arc::ptr_eq(&first.status, &warm.status));
        assert_eq!(first.branches, local.branches);
        assert_eq!(first.commits.unwrap().len(), local.commits.unwrap().len());
        assert!(local.status.unstaged.iter().any(|change| change.path == "odd\nname é.tex"));
        std::fs::rename(project.0.join(".git"), project.0.join("git-off")).unwrap();
        assert!(collect_git(&mirror.root(), &remote, &remote_context, &cache).unwrap().is_none(),
            "a device folder outside any repository is not an error");
        let moved = project.0.with_extension("moved");
        std::fs::rename(&project.0, &moved).unwrap();
        let missing = collect_git(&mirror.root(), &remote, &remote_context, &cache);
        std::fs::rename(&moved, &project.0).unwrap();
        assert!(missing.is_err(), "a missing device folder is an error, not \"not a repository\"");
        let script = remote_core::remote_scripts::git_state();
        for args in [&git_core::top_level_args()[..], &git_core::status_args()[..], &git_core::refs_args()[..]] {
            assert!(script.contains(&args.join(" ")), "git_state runs {args:?}");
        }
        let _ = std::fs::remove_dir_all(project.0.with_extension("store"));
    }

    /// Only "not a git repository" reads as no repository; a repository git
    /// refuses is an error with git's reason, here and on the device.
    #[test]
    fn a_repository_git_refuses_is_an_error_not_a_missing_repository() {
        let project = TestProject::new();
        project.init();
        run_git(&project.0, ["config", "core.repositoryformatversion", "99"]).unwrap();
        let cache = Mutex::new(GitCache::default());
        let local = collect_git(&project.0, &GitRunner::Local, &context(&project.0), &cache);
        assert!(local.as_ref().is_err_and(|e| e.contains("repo version")), "{:?}", local.map(|r| r.is_some()));
        #[cfg(unix)]
        {
            let (remote, mirror, _calls) = local_shell_remote(&project.0, "");
            let device = collect_git(&mirror.root(), &remote, &context(&mirror.root()), &cache);
            assert!(device.as_ref().is_err_and(|e| e.contains("repo version")), "{:?}", device.map(|r| r.is_some()));
            let _ = std::fs::remove_dir_all(project.0.with_extension("store"));
        }
        std::fs::remove_dir_all(project.0.join(".git")).unwrap();
        assert!(collect_git(&project.0, &GitRunner::Local, &context(&project.0), &cache).unwrap().is_none());
    }

    /// R12L-08: a worktree whose repository was moved away answers `not a git
    /// repository: <path>` (git 2.56: `gitfile does not point to a valid
    /// repository`), and `git init` fails on it with the same words.
    #[test]
    fn a_worktree_whose_repository_was_moved_is_an_error_not_a_missing_repository() {
        let project = TestProject::new();
        project.init();
        std::fs::write(project.0.join("main.tex"), "one\n").unwrap();
        project.commit("first");
        let paper = project.0.with_extension("paper");
        run_git(&project.0, ["worktree", "add", "-q", &paper.to_string_lossy()]).unwrap();
        let moved = project.0.with_extension("moved");
        std::fs::rename(&project.0, &moved).unwrap();
        let cache = Mutex::new(GitCache::default());
        let local = collect_git(&paper, &GitRunner::Local, &context(&paper), &cache).map(|r| r.is_some());
        #[cfg(unix)]
        let device = {
            let (remote, mirror, _calls) = local_shell_remote(&paper, "");
            collect_git(&mirror.root(), &remote, &context(&mirror.root()), &cache).map(|r| r.is_some())
        };
        std::fs::rename(&moved, &project.0).unwrap();
        let _ = std::fs::remove_dir_all(&paper);
        let _ = std::fs::remove_dir_all(paper.with_extension("store"));
        assert!(local.as_ref().is_err_and(|e| e.contains("fatal: ")), "{local:?}");
        #[cfg(unix)]
        assert!(device.as_ref().is_err_and(|e| e.contains("fatal: ")), "{device:?}");
    }

    /// git on the device is on the login shell's PATH only (Homebrew,
    /// `module load`): Discard's confirmation snapshot still finds it.
    #[cfg(unix)]
    #[test]
    fn device_snapshot_finds_git_on_the_login_path_only() {
        let project = TestProject::new();
        project.init();
        std::fs::write(project.0.join("a.tex"), "1\n").unwrap();
        project.commit("base");
        std::fs::write(project.0.join("a.tex"), "2\n").unwrap();
        let (status, change) = listed_row(&project, "a.tex", false);
        let device = project.0.with_extension("device");
        for dir in ["bin", "gitbin", "home"] {
            std::fs::create_dir_all(device.join(dir)).unwrap();
        }
        for tool in ["env", "readlink", "cat", "rm", "mktemp", "wc"] {
            let found = ["/usr/bin", "/bin"].map(|dir| Path::new(dir).join(tool)).into_iter().find(|path| path.exists());
            std::os::unix::fs::symlink(found.unwrap(), device.join("bin").join(tool)).unwrap();
        }
        let git = String::from_utf8(Command::new("/bin/sh").args(["-c", "command -v git"]).output().unwrap().stdout).unwrap();
        std::os::unix::fs::symlink(git.trim(), device.join("gitbin/git")).unwrap();
        std::fs::write(device.join("home/.profile"), format!("PATH={}:$PATH\n", device.join("gitbin").display())).unwrap();
        let env = format!("HOME={} PATH={}", device.join("home").display(), device.join("bin").display());
        let (remote, _mirror, _calls) = local_shell_remote(&project.0, &env);
        let snapshot = row_snapshot(&remote, &status.root, &git_core::row_guard(&change, &status));
        let _ = std::fs::remove_dir_all(&device);
        let _ = std::fs::remove_dir_all(project.0.with_extension("store"));
        assert!(snapshot.as_ref().is_ok_and(|s| s.windows(2).any(|w| w == b"F:")), "{snapshot:?}");
    }

    /// A commit's file list that could not be read is not kept as an empty
    /// one: the error shows, and expanding the commit again reads it again.
    #[test]
    fn a_commit_file_list_that_failed_to_load_is_read_again() {
        let project = TestProject::new();
        project.init();
        std::fs::write(project.0.join("main.tex"), "one\n").unwrap();
        project.commit("initial");
        let refresh = collect_git(&project.0, &GitRunner::Local, &context(&project.0), &Mutex::new(GitCache::default()));
        let refresh = refresh.unwrap().unwrap();
        let commit = refresh.commits.unwrap().remove(0);
        let (tx, rx) = std::sync::mpsc::channel();
        let mut model = WorkspaceModel::new();
        model.set_event_sink(tx);
        model.project_url = Some(project.0.clone());
        model.git_status = Some(refresh.status);
        let load = |model: &mut WorkspaceModel| match rx.recv_timeout(Duration::from_secs(10)).unwrap() {
            WorkspaceMessage::GitCommitFilesLoaded { context, hash, root, files } => {
                model.apply_git_commit_files_loaded(context, hash, root, files)
            }
            other => panic!("expected GitCommitFilesLoaded, got {other:?}"),
        };
        // The repository cannot be read while the list loads.
        std::fs::rename(project.0.join(".git"), project.0.join("git-off")).unwrap();
        model.git_toggle_commit(&commit);
        load(&mut model);
        std::fs::rename(project.0.join("git-off"), project.0.join(".git")).unwrap();
        assert!(model.git_error.is_some());
        assert!(!model.git_commit_files.contains_key(&commit.full_hash));
        if model.git_expanded_commits.contains(&commit.full_hash) {
            model.git_toggle_commit(&commit);
        }
        model.git_toggle_commit(&commit);
        load(&mut model);
        assert_eq!(
            model.git_commit_files.get(&commit.full_hash).map(Vec::as_slice),
            Some(&[GitCommitFile { path: "main.tex".into(), original_path: None, kind: GitChangeKind::Added }][..])
        );
    }

    /// R12W-09: Windows' ssh.exe waited for an answer on the hidden console.
    #[test]
    fn ssh_on_windows_asks_a_program_that_refuses_unless_the_user_has_one() {
        let bin = std::path::Path::new("bundle").join("bin");
        let environment = |askpass: Option<&str>| ssh_prompt_environment(askpass.map(Into::into), Some(bin.join("pitex.exe")));
        let force = ("SSH_ASKPASS_REQUIRE", "force".into());
        let refuses = ("SSH_ASKPASS", bin.join("pitex-preview.exe").into_os_string());
        assert_eq!(environment(None), [force.clone(), refuses.clone()]);
        assert_eq!(environment(Some("")), [force.clone(), refuses]);
        assert_eq!(environment(Some(r"C:\tools\askpass.exe")), [force, ("SSH_ASKPASS", r"C:\tools\askpass.exe".into())]);
        #[cfg(windows)]
        {
            let command = local_git_command(Path::new("."), &[]);
            let set: Vec<_> = command.get_envs().filter_map(|(name, value)| Some((name.to_str()?, value?))).collect();
            assert!(set.contains(&("SSH_ASKPASS_REQUIRE", "force".as_ref())), "{set:?}");
        }
    }

    /// Pitex started from a terminal: a push whose ssh would ask for a
    /// passphrase there fails at once instead of waiting on it. The test runs
    /// itself again under `script`, which gives it a terminal.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_push_that_would_ask_on_the_terminal_fails_at_once() {
        const CHILD: &str = "PITEX_TEST_PUSH_RESULT";
        if let Some(result) = std::env::var_os(CHILD) {
            let has_terminal = std::fs::File::open("/dev/tty").is_ok();
            let project = TestProject::new();
            project.init();
            run_git(&project.0, ["commit", "-q", "--allow-empty", "-m", "empty"]).unwrap();
            let ssh = project.0.join("asking-ssh");
            crate::write_test_executable(&ssh, concat!(
                "#!/bin/sh\n",
                "if ( : </dev/tty ) 2>/dev/null; then printf 'Enter passphrase for key: ' >/dev/tty; read x </dev/tty; fi\n",
                "echo 'Permission denied (publickey).' >&2\nexit 255\n",
            ), 0o700);
            run_git(&project.0, ["remote", "add", "origin", "git@unused.invalid:me/paper.git"]).unwrap();
            run_git(&project.0, ["config", "core.sshCommand", ssh.to_str().unwrap()]).unwrap();
            let push = local_git_output(&project.0, &["push", "origin", "main"].map(String::from));
            let text = push.map_or_else(|e| e, |o| o.error_text());
            std::fs::write(result, format!("terminal={has_terminal}\n{text}")).unwrap();
            return;
        }
        let result = std::env::temp_dir().join(format!("pitex-push-prompt-{}", crate::model::uuid_v4()));
        let exe = std::env::current_exe().unwrap();
        let command = format!(
            "{} git::tests::a_push_that_would_ask_on_the_terminal_fails_at_once --exact --test-threads=1",
            remote_core::SshClient::quote(exe.to_str().unwrap())
        );
        // stdin stays open: at EOF script would end the session's input.
        let spawned = Command::new("script")
            .args(["-qec", &command, "/dev/null"])
            .env(CHILD, &result)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
        let mut child = match spawned {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return eprintln!("skipped: no script(1)"),
            other => other.unwrap(),
        };
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        while child.try_wait().unwrap().is_none() && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        let finished = child.try_wait().unwrap().is_some();
        if !finished {
            let _ = child.kill();
            let _ = child.wait();
        }
        let text = std::fs::read_to_string(&result).unwrap_or_default();
        let _ = std::fs::remove_file(&result);
        if finished && text.starts_with("terminal=false") {
            return eprintln!("skipped: script(1) gave no terminal");
        }
        assert!(finished && text.contains("Permission denied"), "the push was still waiting after 20 s: {text:?}");
    }

    #[test]
    fn a_fenced_suggestion_loses_its_whole_fence_line() {
        assert_eq!(cleaned_commit_message("```text\nFix the abstract\n\nShorter.\n```\n"), "Fix the abstract\n\nShorter.");
        assert_eq!(cleaned_commit_message("```\nFix the abstract\n```"), "Fix the abstract");
        assert_eq!(cleaned_commit_message("\"Fix the abstract\""), "Fix the abstract");
    }

    #[test]
    fn immutable_diff_cache_uses_one_command_and_preserves_file_kinds_and_special_paths() {
        let project = TestProject::new(); project.init();
        run_git(&project.0, ["config", "core.quotePath", "true"]).unwrap();
        // Use the same legal Unicode-and-space name on both platforms;
        // Git appends a TAB delimiter even when this header is quoted.
        let spaced_path = "한글 name.tex";
        std::fs::write(project.0.join(spaced_path), "space\n").unwrap();
        #[cfg(unix)] let path = "한글\tname\n.tex";
        #[cfg(windows)] let path = spaced_path;
        std::fs::write(project.0.join(path), "first\n").unwrap();
        let hash = project.commit("initial");
        let calls = Arc::new(Mutex::new(Vec::new()));
        let runner = GitRunner::CountingLocal(calls.clone());
        let cache = Mutex::new(GitCache::default());
        let context = context(&project.0);
        let cancel = build_core::CancellationToken::new();
        let root = project.0.to_string_lossy();
        let first = collect_commit_diff(&runner, &root, &context, &cache, &hash, None, &cancel).unwrap();
        assert!(first.sections.iter().any(|section| section.file == GitCommitFile { path: path.into(), original_path: None, kind: GitChangeKind::Added }));
        assert!(first.sections.iter().any(|section| section.file == GitCommitFile { path: spaced_path.into(), original_path: None, kind: GitChangeKind::Added }));
        assert_eq!(calls.lock().unwrap().len(), 1);
        let next = collect_commit_diff(&runner, &root, &context, &cache, &hash, None, &cancel).unwrap();
        assert!(Arc::ptr_eq(&first, &next)); assert_eq!(calls.lock().unwrap().len(), 1);
        let names = runner.run(&root, &git_core::commit_files_args(&hash)).unwrap();
        assert!(git_core::parse_commit_files(&names).iter().any(|file| file.path == path));
        let other = GitWorkspaceContext { generation: 2, ..context };
        collect_commit_diff(&runner, &root, &other, &cache, &hash, None, &cancel).unwrap();
        assert_eq!(calls.lock().unwrap().len(), 3, "other workspace must not reuse cached content");
        cancel.cancel();
        assert!(collect_commit_diff(&runner, &root, &other, &cache, &hash, None, &cancel).is_err());
        assert_eq!(calls.lock().unwrap().len(), 3, "cancelled requests must not start git");
    }

    #[cfg(unix)]
    #[test]
    fn superseded_local_diff_kills_its_process_group() {
        let project = TestProject::new();
        let cancel = build_core::CancellationToken::new();
        let background_cancel = cancel.clone();
        std::thread::spawn(move || { std::thread::sleep(Duration::from_millis(50)); background_cancel.cancel(); });
        let started = Instant::now();
        let result = GitRunner::Local.read_diff(&project.0.to_string_lossy(),
            &["-c".into(), "alias.pause=!sleep 10".into(), "pause".into()], &[0], &cancel);
        assert!(result.is_err());
        assert!(started.elapsed() < Duration::from_secs(2), "cancelled child remained running");
    }

    #[test]
    fn mirror_refresh_is_limited_to_worktree_rewriting_operations() {
        for args in [git_core::stage_all_args().map(String::from).to_vec(),
            git_core::push_args().map(String::from).to_vec(), git_core::unstage_no_head_args("main.tex").to_vec(),
            git_core::unstage_all_args().map(String::from).to_vec(), git_core::init_args().map(String::from).to_vec()] {
            assert!(!git_rewrites_worktree(&args), "{args:?}");
        }
        for args in [git_core::commit_args("message", false), git_core::pull_args().map(String::from).to_vec(), git_core::switch_args("main").to_vec(),
            git_core::discard_args("main.tex").to_vec(), git_core::remove_file_args("main.tex").to_vec(),
            git_core::discard_steps(&GitChange { path: "main.tex".into(), original_path: None, kind: GitChangeKind::Deleted, staged: false }).remove(0)] {
            assert!(git_rewrites_worktree(&args), "{args:?}");
        }
    }

    #[test]
    fn close_and_reopen_same_path_invalidates_git_context_and_cancels_diff() {
        let project = TestProject::new();
        let mut model = WorkspaceModel::new();
        model.project_url = Some(project.0.clone());
        let previous = model.git_context();
        model.next_git_diff_id();
        let cancel = model.git_diff_cancel.borrow().as_ref().unwrap().clone();
        let request = model.git_refresh_seq.get();
        model.close();
        model.project_url = Some(project.0.clone());
        assert_ne!(previous, model.git_context());
        assert_ne!(request, model.git_refresh_seq.get());
        assert!(cancel.is_cancelled());
    }

    #[test]
    fn diff_cache_budget_counts_empty_rows_and_fold_storage_and_evicts_consistently() {
        let mut cache = GitCache::default();
        let context_line = git_core::GitDiffLine {
            number: 1, text: String::new(), kind: git_core::GitDiffLineKind::Context,
        };
        let rows = (0..200_000).map(|_| git_core::GitDiffRow::Pair {
            left: Some(context_line.clone()), right: Some(context_line.clone()),
        }).collect();
        let large = Arc::new(git_core::GitDiffContent::new(vec![git_core::GitDiffFileSection {
            file: GitCommitFile { path: "empty-lines.tex".into(), original_path: None, kind: GitChangeKind::Modified },
            binary: false, rows,
        }]));
        assert_eq!(large.text_bytes, 0);
        assert!(large.estimated_bytes > GitCache::DIFF_BUDGET, "empty text still allocates rows and folded pairs");
        cache.remember_diff(("large".into(), None), large);
        assert!(cache.diffs.is_empty()); assert_eq!(cache.diff_bytes, 0);

        let payload = || Arc::new(git_core::GitDiffContent::new(vec![git_core::GitDiffFileSection {
            file: GitCommitFile { path: "large-metadata.tex".into(), original_path: None, kind: GitChangeKind::Modified },
            binary: false, rows: vec![git_core::GitDiffRow::Meta("x".repeat(9 * 1024 * 1024))],
        }]));
        cache.remember_diff(("first".into(), None), payload());
        assert_eq!(cache.diffs.len(), 1);
        cache.remember_diff(("second".into(), None), payload());
        assert_eq!(cache.diffs.len(), 1, "two payloads exceed the estimated budget");
        assert_eq!(cache.diffs[0].0.0, "second");
        assert_eq!(cache.diff_bytes, GitCache::diff_cost(&cache.diffs[0].0, &cache.diffs[0].1));
        assert!(cache.diff_bytes <= GitCache::DIFF_BUDGET);
    }

    #[test]
    #[ignore = "actual subprocess service benchmark; run with --ignored --nocapture"]
    fn git_service_performance() {
        let project = TestProject::new(); project.init();
        for i in 0..2_000 { std::fs::write(project.0.join(format!("file-{i}.tex")), "source\n").unwrap(); }
        let hash = project.commit("initial");
        for i in 0..20 { std::fs::write(project.0.join("file-0.tex"), format!("revision {i}\n")).unwrap(); project.commit(&format!("revision {i}")); }
        std::fs::write(project.0.join("file-1.tex"), "pending\n").unwrap();
        let calls = Arc::new(Mutex::new(Vec::new()));
        let runner = GitRunner::CountingLocal(calls.clone());
        let root = project.0.to_string_lossy();
        let baseline_started = Instant::now();
        for _ in 0..20 {
            runner.run(&root, &git_core::top_level_args().map(String::from)).unwrap();
            runner.run(&root, &git_core::status_args().map(String::from)).unwrap();
            runner.run(&root, &git_core::branch_args().map(String::from)).unwrap();
            runner.run(&root, &git_core::log_args(80)).unwrap();
        }
        let baseline = baseline_started.elapsed();
        assert_eq!(calls.lock().unwrap().len(), 80);
        calls.lock().unwrap().clear();
        let cache = Mutex::new(GitCache::default()); let context = context(&project.0);
        collect_git(&project.0, &runner, &context, &cache).unwrap();
        calls.lock().unwrap().clear();
        let started = Instant::now();
        for _ in 0..20 { collect_git(&project.0, &runner, &context, &cache).unwrap(); }
        let optimized = started.elapsed();
        assert_eq!(calls.lock().unwrap().len(), 60);
        assert!(calls.lock().unwrap().iter().all(|a| a[0] != "log" && a[0] != "branch"));
        calls.lock().unwrap().clear();
        let cancel = build_core::CancellationToken::new();
        for _ in 0..10 { collect_commit_diff(&runner, &root, &context, &cache, &hash, None, &cancel).unwrap(); }
        assert_eq!(calls.lock().unwrap().len(), 1);
        println!("Git service: 2000 files, 21 commits, 20 polls: baseline={baseline:?}/80 processes, cached={optimized:?}/60 processes; 10 immutable diff opens=1 process");
    }

    #[test]
    fn commit_prompt_is_bounded_for_mass_changes_and_unicode_paths() {
        let files = vec!["한".repeat(4_096); 100];
        let prompt = commit_message_prompt("main", &files, &"한".repeat(100_000), 1_012_101);
        assert!(prompt.len() < 50_000);
        assert!(prompt.contains("1012101 files total"));
        assert!(prompt.contains("[diff truncated]"));
    }

    #[test]
    fn commit_untracks_previously_committed_pitex_live_without_deleting_files() {
        let project = TestProject::new();
        project.init();
        std::fs::write(project.0.join("main.tex"), "v1\n").unwrap();
        std::fs::create_dir_all(project.0.join(".pitex-live/main")).unwrap();
        std::fs::write(project.0.join(".pitex-live/main/main.pdf"), b"old-pdf").unwrap();
        std::fs::create_dir_all(project.0.join("sub/.pitex-live/main")).unwrap();
        std::fs::write(project.0.join("sub/.pitex-live/main/main.pdf"), b"sub-pdf").unwrap();
        std::fs::create_dir_all(project.0.join(".pitex-live-notes")).unwrap();
        std::fs::write(project.0.join(".pitex-live-notes/keep.tex"), "keep\n").unwrap();
        project.commit("older pitex committed live output");

        std::fs::write(project.0.join(".pitex-live/.gitignore"), "*\n").unwrap();
        std::fs::write(project.0.join(".pitex-live/main/main.pdf"), b"fresh-pdf").unwrap();
        std::fs::write(project.0.join("main.tex"), "v2\n").unwrap();

        let (tx, rx) = std::sync::mpsc::channel();
        let mut model = WorkspaceModel::new();
        model.set_event_sink(tx);
        model.project_url = Some(project.0.clone());
        let cache = Mutex::new(GitCache::default());
        let ctx = model.git_context();
        let refresh = collect_git(&project.0, &GitRunner::Local, &ctx, &cache).unwrap().unwrap();
        model.git_status = Some(refresh.status);
        model.git_commit_message = "edit main".into();
        model.git_commit();
        let error = match rx.recv_timeout(Duration::from_secs(10)).unwrap() {
            WorkspaceMessage::GitOpFinished { error, .. } => error,
            other => panic!("expected GitOpFinished, got {other:?}"),
        };
        assert_eq!(error, None);
        model.git_busy = false;

        let tracked: Vec<String> = run_git(&project.0, ["ls-files"])
            .unwrap()
            .lines()
            .map(str::to_string)
            .collect();
        assert_eq!(tracked, vec![".pitex-live-notes/keep.tex", "main.tex"]);
        assert_eq!(std::fs::read(project.0.join(".pitex-live/main/main.pdf")).unwrap(), b"fresh-pdf");
        assert_eq!(std::fs::read(project.0.join("sub/.pitex-live/main/main.pdf")).unwrap(), b"sub-pdf");
        assert_eq!(run_git(&project.0, ["show", "HEAD:main.tex"]).unwrap(), "v2\n");

        run_git(&project.0, ["add", "-f", ".pitex-live/main/main.pdf"]).unwrap();
        run_git(&project.0, ["commit", "-m", "retrack live"]).unwrap();
        std::fs::write(project.0.join(".pitex-live/main/main.pdf"), b"staged-pdf").unwrap();
        run_git(&project.0, ["add", "-f", ".pitex-live/main/main.pdf"]).unwrap();
        std::fs::write(project.0.join(".pitex-live/main/main.pdf"), b"worktree-pdf").unwrap();
        std::fs::write(project.0.join("main.tex"), "v3\n").unwrap();
        run_git(&project.0, ["add", "main.tex"]).unwrap();

        let refresh = collect_git(&project.0, &GitRunner::Local, &ctx, &cache).unwrap().unwrap();
        model.git_status = Some(refresh.status);
        model.git_commit_message = "edit with mm live".into();
        model.git_commit();
        let error = match rx.recv_timeout(Duration::from_secs(10)).unwrap() {
            WorkspaceMessage::GitOpFinished { error, .. } => error,
            other => panic!("expected GitOpFinished, got {other:?}"),
        };
        assert_eq!(error, None);

        let tracked: Vec<String> = run_git(&project.0, ["ls-files"])
            .unwrap()
            .lines()
            .map(str::to_string)
            .collect();
        assert_eq!(tracked, vec![".pitex-live-notes/keep.tex", "main.tex"]);
        assert_eq!(std::fs::read(project.0.join(".pitex-live/main/main.pdf")).unwrap(), b"worktree-pdf");
        assert_eq!(run_git(&project.0, ["show", "HEAD:main.tex"]).unwrap(), "v3\n");
    }

    #[test]
    fn commit_handles_staged_added_live_output_unborn_head_and_failed_commit_rollback() {
        let project = TestProject::new();
        project.init();
        std::fs::write(project.0.join("main.tex"), "v1\n").unwrap();
        std::fs::create_dir_all(project.0.join(".pitex-live/main")).unwrap();
        std::fs::write(project.0.join(".pitex-live/main/main.pdf"), b"pdf1").unwrap();
        run_git(&project.0, ["add", "--all"]).unwrap();

        let (tx, rx) = std::sync::mpsc::channel();
        let mut model = WorkspaceModel::new();
        model.set_event_sink(tx);
        model.project_url = Some(project.0.clone());
        let cache = Mutex::new(GitCache::default());
        let ctx = model.git_context();
        let run_commit = |model: &mut WorkspaceModel, message: &str| {
            let refresh = collect_git(&project.0, &GitRunner::Local, &ctx, &cache).unwrap().unwrap();
            model.git_status = Some(refresh.status);
            model.git_commit_message = message.into();
            model.git_commit();
            let error = match rx.recv_timeout(Duration::from_secs(10)).unwrap() {
                WorkspaceMessage::GitOpFinished { error, .. } => error,
                other => panic!("expected GitOpFinished, got {other:?}"),
            };
            model.git_busy = false;
            error
        };

        // Unborn HEAD with main.tex + .pitex-live staged drops .pitex-live and commits main.tex.
        assert_eq!(run_commit(&mut model, "initial"), None);
        assert_eq!(run_git(&project.0, ["ls-files"]).unwrap().lines().collect::<Vec<_>>(), vec!["main.tex"]);
        assert_eq!(std::fs::read(project.0.join(".pitex-live/main/main.pdf")).unwrap(), b"pdf1");

        // Newly added .pitex-live staged alone + unstaged main.tex edit still commits main.tex.
        run_git(&project.0, ["add", "-f", ".pitex-live/main/main.pdf"]).unwrap();
        std::fs::write(project.0.join("main.tex"), "v2\n").unwrap();
        assert_eq!(run_commit(&mut model, "edit v2"), None);
        assert_eq!(run_git(&project.0, ["ls-files"]).unwrap().lines().collect::<Vec<_>>(), vec!["main.tex"]);
        assert_eq!(run_git(&project.0, ["show", "HEAD:main.tex"]).unwrap(), "v2\n");

        // Failed commit -am rolls back the .pitex-live index deletion so retry commits main.tex too.
        run_git(&project.0, ["add", "-f", ".pitex-live/main/main.pdf"]).unwrap();
        run_git(&project.0, ["commit", "-m", "track live"]).unwrap();
        std::fs::write(project.0.join(".pitex-live/main/main.pdf"), b"pdf2").unwrap();
        std::fs::write(project.0.join("main.tex"), "v3\n").unwrap();
        #[cfg(unix)]
        {
            let missing_hooks = project.0.join("hooks-fail");
            std::fs::create_dir(&missing_hooks).unwrap();
            crate::write_test_executable(&missing_hooks.join("pre-commit"), "#!/bin/sh\nexit 1\n", 0o755);
            run_git(&project.0, ["config", "core.hooksPath", &missing_hooks.to_string_lossy()]).unwrap();
            assert!(run_commit(&mut model, "edit v3").is_some(), "hook must reject first commit");
            let after_fail = collect_git(&project.0, &GitRunner::Local, &ctx, &cache).unwrap().unwrap().status;
            assert!(after_fail.staged.is_empty(), "failed commit -am must not leave D .pitex-live staged");
            run_git(&project.0, ["config", "--unset", "core.hooksPath"]).unwrap();
            assert_eq!(run_commit(&mut model, "edit v3"), None);
            assert_eq!(run_git(&project.0, ["ls-files"]).unwrap().lines().collect::<Vec<_>>(), vec!["main.tex"]);
            assert_eq!(run_git(&project.0, ["show", "HEAD:main.tex"]).unwrap(), "v3\n");
            assert_eq!(std::fs::read(project.0.join(".pitex-live/main/main.pdf")).unwrap(), b"pdf2");
        }
    }

    /// R6-03: Unstage All during a conflicted merge must unstage only staged
    /// files while preserving MERGE_HEAD and unmerged conflict index stages.
    #[test]
    fn unstage_all_during_conflicted_merge_preserves_merge_head_and_conflicts() {
        let project = TestProject::new();
        project.init();
        std::fs::write(project.0.join("intro.tex"), "base\n").unwrap();
        std::fs::write(project.0.join("methods.tex"), "base\n").unwrap();
        project.commit("base");

        run_git(&project.0, ["checkout", "-qb", "coauthor"]).unwrap();
        std::fs::write(project.0.join("intro.tex"), "theirs\n").unwrap();
        std::fs::write(project.0.join("methods.tex"), "coauthor\n").unwrap();
        project.commit("coauthor");

        run_git(&project.0, ["checkout", "-q", "main"]).unwrap();
        std::fs::write(project.0.join("intro.tex"), "ours\n").unwrap();
        project.commit("ours");

        let _ = run_git(&project.0, ["merge", "coauthor"]);
        assert!(project.0.join(".git/MERGE_HEAD").exists());

        let status = listed_status(&project);
        assert!(status.staged.iter().any(|c| c.path == "methods.tex"));
        assert!(status
            .unstaged
            .iter()
            .any(|c| c.path == "intro.tex" && c.kind == GitChangeKind::Conflicted));

        let (tx, rx) = std::sync::mpsc::channel();
        let mut model = WorkspaceModel::new();
        model.set_event_sink(tx);
        model.project_url = Some(project.0.clone());
        model.git_status = Some(status);
        model.git_unstage_all();
        match rx.recv_timeout(Duration::from_secs(10)).unwrap() {
            WorkspaceMessage::GitOpFinished { error, .. } => assert_eq!(error, None),
            other => panic!("expected GitOpFinished, got {other:?}"),
        }

        assert!(
            project.0.join(".git/MERGE_HEAD").exists(),
            "MERGE_HEAD must survive Unstage All"
        );
        let after = listed_status(&project);
        assert!(after.staged.is_empty(), "methods.tex should be unstaged");
        assert!(
            after
                .unstaged
                .iter()
                .any(|c| c.path == "intro.tex" && c.kind == GitChangeKind::Conflicted),
            "intro.tex must remain conflicted"
        );
        assert!(
            !after.has_committable_changes(),
            "Commit must remain blocked while conflict exists"
        );
    }

    fn unstage_all_from(project: &TestProject, status: Arc<git_core::GitStatus>) -> Option<String> {
        let (tx, rx) = std::sync::mpsc::channel();
        let mut model = WorkspaceModel::new();
        model.set_event_sink(tx);
        model.project_url = Some(project.0.clone());
        model.git_status = Some(status);
        model.git_unstage_all();
        match rx.recv_timeout(Duration::from_secs(10)).unwrap() {
            WorkspaceMessage::GitOpFinished { error, .. } => error,
            other => panic!("expected GitOpFinished, got {other:?}"),
        }
    }

    #[test]
    fn unstage_all_with_a_stale_panel_keeps_every_tracked_file_in_the_index() {
        let project = TestProject::new();
        project.init();
        std::fs::write(project.0.join("a.tex"), "a\n").unwrap();
        std::fs::write(project.0.join("b.tex"), "b\n").unwrap();
        project.commit("base");
        std::fs::write(project.0.join("new.tex"), "new\n").unwrap();
        run_git(&project.0, ["add", "new.tex"]).unwrap();
        let shown = listed_status(&project);
        // The panel is a few seconds old: the path is no longer staged.
        run_git(&project.0, ["restore", "--staged", "new.tex"]).unwrap();

        unstage_all_from(&project, shown);
        assert_eq!(run_git(&project.0, ["ls-files"]).unwrap(), "a.tex\nb.tex\n");
        assert_eq!(run_git(&project.0, ["status", "--porcelain"]).unwrap(), "?? new.tex\n");
    }

    #[test]
    fn unstage_all_before_the_first_commit_empties_the_index() {
        let project = TestProject::new();
        project.init();
        std::fs::write(project.0.join("a.tex"), "a\n").unwrap();
        run_git(&project.0, ["add", "a.tex"]).unwrap();
        assert_eq!(unstage_all_from(&project, listed_status(&project)), None);
        assert_eq!(run_git(&project.0, ["status", "--porcelain"]).unwrap(), "?? a.tex\n");
    }

    #[test]
    fn discard_of_an_unstaged_rename_restores_the_old_name_and_removes_the_new_one() {
        let project = TestProject::new();
        project.init();
        std::fs::write(project.0.join("old.tex"), "one\ntwo\nthree\n").unwrap();
        project.commit("base");
        std::fs::rename(project.0.join("old.tex"), project.0.join("new.tex")).unwrap();
        run_git(&project.0, ["add", "-N", "new.tex"]).unwrap();
        let row = listed_row(&project, "new.tex", false);
        assert_eq!((row.1.kind, row.1.original_path.as_deref()), (GitChangeKind::Renamed, Some("old.tex")));
        assert!(git_core::discard_deletes_file(&row.1));

        assert_eq!(act_on_row(&project, row, WorkspaceModel::git_discard), None);
        assert!(!project.0.join("new.tex").exists());
        // Git for Windows checks the file out with CRLF (core.autocrlf).
        let restored = std::fs::read_to_string(project.0.join("old.tex")).unwrap();
        assert_eq!(restored.replace("\r\n", "\n"), "one\ntwo\nthree\n");
        assert_eq!(run_git(&project.0, ["status", "--porcelain"]).unwrap(), "");
    }

    /// The confirmation snapshot reads the row's files; the old name of a
    /// worktree rename is no record of its own, whatever its third character.
    #[test]
    fn confirmed_discard_of_an_unstaged_rename_from_a_spaced_name() {
        let project = TestProject::new();
        project.init();
        std::fs::write(project.0.join("my chapter.tex"), "one\n").unwrap();
        project.commit("base");
        std::fs::rename(project.0.join("my chapter.tex"), project.0.join("intro.tex")).unwrap();
        run_git(&project.0, ["add", "-N", "intro.tex"]).unwrap();
        let row = listed_row(&project, "intro.tex", false);
        assert_eq!(row.1.original_path.as_deref(), Some("my chapter.tex"));
        let discard = |model: &mut WorkspaceModel, change: &GitChange| {
            let snapshot = model.git_row_snapshot(change).unwrap()();
            model.git_discard_confirmed(change, Some(snapshot));
        };
        assert_eq!(act_on_row(&project, row, discard), None);
        assert!(!project.0.join("intro.tex").exists());
        assert!(project.0.join("my chapter.tex").is_file());
        assert_eq!(run_git(&project.0, ["status", "--porcelain"]).unwrap(), "");
    }

    #[test]
    fn discard_of_an_unstaged_intent_to_add_file_removes_it_instead_of_emptying_it() {
        let project = TestProject::new();
        project.init();
        std::fs::write(project.0.join("a.tex"), "a\n").unwrap();
        project.commit("base");
        std::fs::write(project.0.join("new.tex"), "new\n").unwrap();
        run_git(&project.0, ["add", "-N", "new.tex"]).unwrap();
        assert_eq!(changes_row(&project, "new.tex", false, WorkspaceModel::git_discard), None);
        assert!(!project.0.join("new.tex").exists());
        assert_eq!(run_git(&project.0, ["status", "--porcelain"]).unwrap(), "");
    }

    /// R6-69: Discard must handle an untracked dangling symlink, an untracked
    /// symlink to a folder, and an untracked folder containing a dangling symlink.
    #[cfg(unix)]
    #[test]
    fn discard_allows_untracked_dangling_symlink_folder_symlink_and_folder_holding_links() {
        use std::os::unix::fs::symlink;
        let project = TestProject::new();
        project.init();
        std::fs::write(project.0.join("main.tex"), "base\n").unwrap();
        std::fs::create_dir(project.0.join("target_dir")).unwrap();
        std::fs::write(project.0.join("target_dir/keep.tex"), "keep\n").unwrap();
        project.commit("base");

        symlink("nonexistent_target", project.0.join("dangling_link")).unwrap();
        symlink("target_dir", project.0.join("dir_link")).unwrap();
        std::fs::create_dir(project.0.join("link_dir")).unwrap();
        symlink("nowhere", project.0.join("link_dir/broken")).unwrap();

        for name in ["dangling_link", "dir_link", "link_dir/"] {
            let (status, row) = listed_row(&project, name, false);
            let (tx, rx) = std::sync::mpsc::channel();
            let mut model = WorkspaceModel::new();
            model.set_event_sink(tx);
            model.project_url = Some(project.0.clone());
            model.git_status = Some(status);
            let snapshot = model.git_row_snapshot(&row).unwrap()();
            model.git_discard_confirmed(&row, Some(snapshot));
            match rx.recv_timeout(Duration::from_secs(10)).unwrap() {
                WorkspaceMessage::GitOpFinished { error, .. } => {
                    assert_eq!(error, None, "discarding {name} failed: {error:?}");
                }
                other => panic!("expected GitOpFinished, got {other:?}"),
            }
        }
        assert!(std::fs::symlink_metadata(project.0.join("dangling_link")).is_err());
        assert!(std::fs::symlink_metadata(project.0.join("dir_link")).is_err());
        assert!(std::fs::symlink_metadata(project.0.join("link_dir")).is_err());
        assert_eq!(
            std::fs::read_to_string(project.0.join("target_dir/keep.tex")).unwrap(),
            "keep\n",
            "discarding a symlink to a folder must not delete the target folder"
        );
    }

    /// R6-71: A text file containing the phrase "Binary files" must not be
    /// mislabelled as binary in commit or working-tree diffs.
    #[test]
    fn text_file_containing_binary_files_phrase_is_not_labelled_binary() {
        let project = TestProject::new();
        project.init();
        let text = "Intro\nBinary files a/foo and b/foo differ\nEnd\n";
        std::fs::write(project.0.join("notes.tex"), text).unwrap();
        std::fs::write(project.0.join("img.bin"), b"\x00\x01\x02\x03\x00").unwrap();
        let hash = project.commit("add text and binary");

        let runner = GitRunner::Local;
        let root = project.0.to_string_lossy().into_owned();
        let ctx = context(&project.0);
        let cache = Mutex::new(GitCache::default());
        let cancel = build_core::CancellationToken::new();

        let text_diff = collect_commit_diff(
            &runner,
            &root,
            &ctx,
            &cache,
            &hash,
            Some(GitCommitFile {
                path: "notes.tex".into(),
                original_path: None,
                kind: GitChangeKind::Added,
            }),
            &cancel,
        )
        .unwrap();
        assert!(!text_diff.sections[0].binary);
        assert!(!text_diff.sections[0].rows.is_empty());

        let bin_diff = collect_commit_diff(
            &runner,
            &root,
            &ctx,
            &cache,
            &hash,
            Some(GitCommitFile {
                path: "img.bin".into(),
                original_path: None,
                kind: GitChangeKind::Added,
            }),
            &cancel,
        )
        .unwrap();
        assert!(bin_diff.sections[0].binary);

        // Also check working-tree diff on a modified text file mentioning "Binary files".
        std::fs::write(
            project.0.join("notes.tex"),
            "Intro\nBinary files differ here too\nEnd\n",
        )
        .unwrap();
        let (_, row) = listed_row(&project, "notes.tex", false);
        let working = collect_working_diff(&runner, &root, &row, &cancel).unwrap();
        assert!(!working.sections[0].binary);
        assert!(!working.sections[0].rows.is_empty());
    }

    /// R6B-01: A hidden (non-UTF-8) file staged externally after the last poll,
    /// or an out-of-band tracked edit in the automatic -a case, must be refused
    /// by the commit worker.
    #[cfg(unix)]
    #[test]
    fn commit_worker_refuses_newly_staged_hidden_file_and_scope_changes() {
        use std::os::unix::ffi::OsStrExt;
        let project = TestProject::new();
        project.init();
        std::fs::write(project.0.join("paper.tex"), "base\n").unwrap();
        std::fs::write(project.0.join("other.tex"), "base\n").unwrap();
        let head = project.commit("base");

        // Staged mode: cache shows only paper.tex staged, then external terminal stages non-UTF-8 file.
        std::fs::write(project.0.join("paper.tex"), "staged\n").unwrap();
        run_git(&project.0, ["add", "paper.tex"]).unwrap();
        let cached_status = listed_status(&project);
        assert_eq!(cached_status.hidden_in_commit(), 0);

        let hidden = project.0.join(std::ffi::OsStr::from_bytes(b"hidden\xFF.tex"));
        if std::fs::write(&hidden, "secret\n").is_err() {
            return eprintln!("skipped: filesystem refuses non-UTF-8 names");
        }
        std::process::Command::new("git")
            .args(["add", "--"])
            .arg(&hidden)
            .current_dir(&project.0)
            .status()
            .unwrap();

        let (tx, rx) = std::sync::mpsc::channel();
        let mut model = WorkspaceModel::new();
        model.set_event_sink(tx);
        model.project_url = Some(project.0.clone());
        model.git_status = Some(cached_status);
        model.git_commit_message = "should refuse".into();
        model.git_commit();
        match rx.recv_timeout(Duration::from_secs(10)).unwrap() {
            WorkspaceMessage::GitOpFinished { error, .. } => {
                assert!(
                    error.as_ref().is_some_and(|e| e.contains("cannot show")),
                    "expected hidden-file refusal, got {error:?}"
                );
            }
            other => panic!("expected GitOpFinished, got {other:?}"),
        }
        assert_eq!(run_git(&project.0, ["rev-parse", "HEAD"]).unwrap().trim(), head);

        // Clean up hidden file and test automatic -a scope change.
        std::process::Command::new("git")
            .args(["rm", "-qf", "--cached", "--"])
            .arg(&hidden)
            .current_dir(&project.0)
            .status()
            .unwrap();
        let _ = std::fs::remove_file(&hidden);
        run_git(&project.0, ["restore", "--staged", "--", "paper.tex"]).unwrap();

        let cached_auto = listed_status(&project);
        assert!(cached_auto.staged.is_empty());
        // Externally edit another tracked file before Commit runs.
        std::fs::write(project.0.join("other.tex"), "surprise\n").unwrap();
        model.git_busy = false;
        model.git_status = Some(cached_auto);
        model.git_commit_message = "auto -a".into();
        model.git_commit();
        match rx.recv_timeout(Duration::from_secs(10)).unwrap() {
            WorkspaceMessage::GitOpFinished { error, .. } => {
                assert!(
                    error.as_ref().is_some_and(|e| e.contains("changed after")),
                    "expected scope-change refusal, got {error:?}"
                );
            }
            other => panic!("expected GitOpFinished, got {other:?}"),
        }
        assert_eq!(run_git(&project.0, ["rev-parse", "HEAD"]).unwrap().trim(), head);
    }

    /// R6B-02: `git_row_snapshot` completes the baseline synchronously before
    /// returning so an edit made immediately afterward is always refused.
    #[test]
    fn discard_snapshot_completes_before_returning_so_immediate_edit_is_refused() {
        let project = TestProject::new();
        project.init();
        std::fs::write(project.0.join("a.tex"), "base\n").unwrap();
        project.commit("base");
        std::fs::write(project.0.join("a.tex"), "v1\n").unwrap();

        let (status, row) = listed_row(&project, "a.tex", false);
        let (tx, rx) = std::sync::mpsc::channel();
        let mut model = WorkspaceModel::new();
        model.set_event_sink(tx);
        model.project_url = Some(project.0.clone());
        model.git_status = Some(status);

        let snapshot = model.git_row_snapshot(&row).unwrap()();
        // Immediate edit with no sleep — baseline must already have captured "v1\n".
        std::fs::write(project.0.join("a.tex"), "v2-newer\n").unwrap();
        model.git_discard_confirmed(&row, Some(snapshot));
        match rx.recv_timeout(Duration::from_secs(10)).unwrap() {
            WorkspaceMessage::GitOpFinished { error, .. } => {
                assert!(
                    error.as_ref().is_some_and(|e| e.contains("changed after")),
                    "expected changed-after refusal, got {error:?}"
                );
            }
            other => panic!("expected GitOpFinished, got {other:?}"),
        }
        assert_eq!(
            std::fs::read_to_string(project.0.join("a.tex")).unwrap(),
            "v2-newer\n"
        );
    }

    /// R6B-03: Retargeting an untracked symlink between two files with identical
    /// contents must be detected and refused on Discard.
    #[cfg(unix)]
    #[test]
    fn discard_refuses_retargeted_symlink_even_when_targets_have_identical_bytes() {
        use std::os::unix::fs::symlink;
        let project = TestProject::new();
        project.init();
        std::fs::write(project.0.join("first.txt"), "Foo\n").unwrap();
        std::fs::write(project.0.join("second.txt"), "Foo\n").unwrap();
        project.commit("base");
        symlink("first.txt", project.0.join("mylink")).unwrap();

        let (status, row) = listed_row(&project, "mylink", false);
        let (tx, rx) = std::sync::mpsc::channel();
        let mut model = WorkspaceModel::new();
        model.set_event_sink(tx);
        model.project_url = Some(project.0.clone());
        model.git_status = Some(status);

        let snapshot = model.git_row_snapshot(&row).unwrap()();
        std::fs::remove_file(project.0.join("mylink")).unwrap();
        symlink("second.txt", project.0.join("mylink")).unwrap();

        model.git_discard_confirmed(&row, Some(snapshot));
        match rx.recv_timeout(Duration::from_secs(10)).unwrap() {
            WorkspaceMessage::GitOpFinished { error, .. } => {
                assert!(
                    error.as_ref().is_some_and(|e| e.contains("changed after")),
                    "expected refusal for retargeted symlink, got {error:?}"
                );
            }
            other => panic!("expected GitOpFinished, got {other:?}"),
        }
        assert_eq!(
            std::fs::read_link(project.0.join("mylink")).unwrap(),
            PathBuf::from("second.txt")
        );
    }

    /// R6B-04: A symlink pointing to a FIFO pipe without a writer must not block
    /// Discard snapshot or confirmation.
    #[cfg(unix)]
    #[test]
    fn discard_symlink_to_fifo_does_not_block() {
        use std::os::unix::fs::symlink;
        let project = TestProject::new();
        project.init();
        std::fs::write(project.0.join("main.tex"), "base\n").unwrap();
        project.commit("base");

        let fifo = project.0.join("mypipe");
        let status_mkfifo = std::process::Command::new("mkfifo").arg(&fifo).status();
        if !status_mkfifo.is_ok_and(|s| s.success()) {
            return eprintln!("skipped: mkfifo unavailable");
        }
        symlink(&fifo, project.0.join("fifo_link")).unwrap();

        let (status, row) = listed_row(&project, "fifo_link", false);
        let (tx, rx) = std::sync::mpsc::channel();
        let mut model = WorkspaceModel::new();
        model.set_event_sink(tx);
        model.project_url = Some(project.0.clone());
        model.git_status = Some(status);

        let started = Instant::now();
        let snapshot = model.git_row_snapshot(&row).unwrap()();
        model.git_discard_confirmed(&row, Some(snapshot));
        match rx.recv_timeout(Duration::from_secs(5)).unwrap() {
            WorkspaceMessage::GitOpFinished { error, .. } => assert_eq!(error, None),
            other => panic!("expected GitOpFinished, got {other:?}"),
        }
        assert!(started.elapsed() < Duration::from_secs(5));
        assert!(std::fs::symlink_metadata(project.0.join("fifo_link")).is_err());
        assert!(std::fs::symlink_metadata(&fifo).is_ok());
    }

    /// R6B-06: A discarded status reply (superseded by an operation invalidating
    /// `git_refresh_seq`) must not lose a branch or history update on the next poll.
    #[test]
    fn discarded_status_reply_does_not_lose_branch_or_history_updates() {
        let project = TestProject::new();
        project.init();
        std::fs::write(project.0.join("main.tex"), "base\n").unwrap();
        project.commit("base");

        let mut model = WorkspaceModel::new();
        model.project_url = Some(project.0.clone());
        let ctx = model.git_context();
        let runner = GitRunner::Local;

        // Poll 1: baseline.
        let r1 = collect_git_for_request(&project.0, &runner, &ctx, &model.git_cache, 1)
            .unwrap()
            .unwrap();
        assert_eq!(r1.branches.as_deref(), Some(&["main".to_string()][..]));

        // External tool creates a new branch.
        run_git(&project.0, ["branch", "feature"]).unwrap();

        // Poll 2 commits refs, then an op invalidates refresh_seq BEFORE GTK consumes Poll 2.
        let r2 = collect_git_for_request(&project.0, &runner, &ctx, &model.git_cache, 2)
            .unwrap()
            .unwrap();
        assert!(r2
            .branches
            .as_deref()
            .is_some_and(|b| b.contains(&"feature".to_string())));
        model.git_refresh_seq.set(2);
        model.invalidate_git_refresh();

        // Poll 3 (after op) must still deliver branches and commits including "feature".
        let req3 = model.git_refresh_seq.get().wrapping_add(1);
        let r3 = collect_git_for_request(&project.0, &runner, &ctx, &model.git_cache, req3)
            .unwrap()
            .unwrap();
        assert!(
            r3.branches
                .as_deref()
                .is_some_and(|b| b.contains(&"feature".to_string())),
            "branches update was lost after discarded poll: {:?}",
            r3.branches
        );
        assert!(r3.commits.is_some());

        // Reverse order: invalidate happens BEFORE a stale in-flight poll finishes.
        run_git(&project.0, ["branch", "feature2"]).unwrap();
        let stale_req = model.git_refresh_seq.get();
        model.invalidate_git_refresh();
        let _stale = collect_git_for_request(&project.0, &runner, &ctx, &model.git_cache, stale_req)
            .unwrap()
            .unwrap();
        let fresh_req = model.git_refresh_seq.get().wrapping_add(1);
        let fresh = collect_git_for_request(&project.0, &runner, &ctx, &model.git_cache, fresh_req)
            .unwrap()
            .unwrap();
        assert!(
            fresh
                .branches
                .as_deref()
                .is_some_and(|b| b.contains(&"feature2".to_string())),
            "stale poll must not advance cache.refs: {:?}",
            fresh.branches
        );
    }

    /// R6B-38: `git_change_openable_path` distinguishes files inside the open
    /// subproject from sibling paths in a parent repository, and `git_open_change`
    /// surfaces an error for unavailable paths instead of silently doing nothing.
    #[test]
    fn git_open_change_rejects_paths_outside_open_subproject_with_error() {
        let project = TestProject::new();
        project.init();
        std::fs::create_dir(project.0.join("paper")).unwrap();
        std::fs::write(project.0.join("paper/main.tex"), "base\n").unwrap();
        std::fs::write(project.0.join("notes.tex"), "sibling\n").unwrap();
        project.commit("base");
        std::fs::write(project.0.join("paper/main.tex"), "edited\n").unwrap();
        std::fs::write(project.0.join("notes.tex"), "edited sibling\n").unwrap();

        let status = listed_status(&project);
        let root_path = PathBuf::from(&status.root);
        let in_project = root_path.join("paper/main.tex");

        let mut model = WorkspaceModel::new();
        model.project_url = Some(root_path.join("paper"));
        model.project_files = vec![in_project.clone()];
        model.git_status = Some(status.clone());

        let inside_row = status
            .unstaged
            .iter()
            .find(|c| c.path == "paper/main.tex")
            .unwrap();
        let outside_row = status
            .unstaged
            .iter()
            .find(|c| c.path == "notes.tex")
            .unwrap();

        assert_eq!(model.git_change_openable_path(inside_row), Some(in_project));
        assert_eq!(model.git_change_openable_path(outside_row), None);

        // A file type the editor does not open is inside the project, so its
        // message says so instead of calling it outside.
        std::fs::write(project.0.join("paper/tool.py"), "print(1)\n").unwrap();
        let script = GitChange { path: "paper/tool.py".into(), original_path: None, kind: GitChangeKind::Untracked, staged: false };
        assert_eq!(model.git_change_openable_path(&script), None);
        model.git_open_change(&script);
        assert!(model.git_error.as_deref().is_some_and(|e| e.contains("tool.py") && !e.contains("outside")), "{:?}", model.git_error);

        model.git_open_change(outside_row);
        assert!(
            model
                .git_error
                .as_deref()
                .is_some_and(|e| e.contains("notes.tex") && e.contains("outside")),
            "expected error for sibling path, got {:?}",
            model.git_error
        );
    }

    /// R6B-48: Opening the working-tree diff of an untracked directory row
    /// (`sub/`) must expand its files into diff sections instead of silently
    /// rendering an empty diff.
    #[test]
    fn working_diff_of_untracked_directory_expands_files_into_sections() {
        let project = TestProject::new();
        project.init();
        std::fs::write(project.0.join("main.tex"), "base\n").unwrap();
        project.commit("base");
        std::fs::create_dir_all(project.0.join("sub")).unwrap();
        std::fs::write(project.0.join("sub/a.tex"), "alpha\n").unwrap();
        std::fs::write(project.0.join("sub/b.tex"), "beta\n").unwrap();

        let (_, row) = listed_row(&project, "sub/", false);
        let cancel = build_core::CancellationToken::new();
        let content = collect_working_diff(
            &GitRunner::Local,
            &project.0.to_string_lossy(),
            &row,
            &cancel,
        )
        .unwrap();
        let paths: Vec<&str> = content.sections.iter().map(|s| s.file.path.as_str()).collect();
        assert_eq!(paths, vec!["sub/a.tex", "sub/b.tex"]);
        assert!(content.sections.iter().all(|s| !s.rows.is_empty()));
    }

    #[test]
    fn untracked_folder_diff_reads_files_without_a_git_process_per_file() {
        let project = TestProject::new();
        project.init();
        std::fs::write(project.0.join("main.tex"), "base\n").unwrap();
        project.commit("base");
        std::fs::create_dir_all(project.0.join("sub")).unwrap();
        std::fs::write(project.0.join("sub/a.tex"), "alpha\nbeta\n").unwrap();
        std::fs::write(project.0.join("sub/blob.bin"), [0u8, 1, 2]).unwrap();
        std::fs::write(project.0.join("sub/big.tex"), vec![b'x'; MAX_UNTRACKED_FILE_BYTES + 1]).unwrap();

        let (_, row) = listed_row(&project, "sub/", false);
        let calls = Arc::new(Mutex::new(Vec::new()));
        let content = collect_working_diff(
            &GitRunner::CountingLocal(calls.clone()),
            &project.0.to_string_lossy(),
            &row,
            &build_core::CancellationToken::new(),
        )
        .unwrap();
        let sections: Vec<(&str, bool)> = content.sections.iter().map(|s| (s.file.path.as_str(), s.binary)).collect();
        assert_eq!(sections, [("sub/a.tex", false), ("sub/big.tex", false), ("sub/blob.bin", true)]);
        assert!(!content.sections[0].rows.is_empty());
        // One status call plus one `git diff --no-index` for the file above the cap.
        let diffs = calls.lock().unwrap().iter().filter(|args| args[0] == "diff").count();
        assert_eq!(diffs, 1);
    }

    #[test]
    fn device_file_frames_round_trip_and_reject_truncated_output() {
        let frames = parse_file_frames(b"F 3\nabcO\nF  0\n", 3).unwrap();
        assert_eq!(frames, [Some(b"abc".to_vec()), None, Some(Vec::new())]);
        assert!(parse_file_frames(b"F 9\nabc", 1).is_err());
        assert!(parse_file_frames(b"O\n", 2).is_err());
    }

    #[test]
    fn git_poll_keeps_the_head_text_and_reloads_it_only_when_history_or_document_changed() {
        let project = TestProject::new();
        project.init();
        std::fs::write(project.0.join("main.tex"), "one\n").unwrap();
        std::fs::write(project.0.join("other.tex"), "two\n").unwrap();
        project.commit("base");
        let (tx, rx) = std::sync::mpsc::channel();
        let mut model = WorkspaceModel::new();
        model.set_event_sink(tx);
        model.project_url = Some(project.0.clone());
        model.active_document_url = Some(project.0.join("main.tex"));
        let load = |model: &mut WorkspaceModel| match rx.recv_timeout(Duration::from_secs(10)).unwrap() {
            WorkspaceMessage::GitHeadLoaded { path, request, text } => model.apply_git_head_loaded(path, request, text),
            other => panic!("expected GitHeadLoaded, got {other:?}"),
        };
        model.refresh_active_git_head();
        assert!(load(&mut model));
        assert_eq!(model.git_head_text.as_deref(), Some("one\n"));

        model.refresh_active_git_head_if_changed(false);
        assert!(rx.recv_timeout(Duration::from_millis(300)).is_err(), "an unchanged poll must not read HEAD");

        model.refresh_active_git_head_if_changed(true);
        assert_eq!(model.git_head_text.as_deref(), Some("one\n"), "the old text stays until the new one arrives");
        assert!(!load(&mut model), "identical text is not a change");

        model.active_document_url = Some(project.0.join("other.tex"));
        model.refresh_active_git_head_if_changed(false);
        assert_eq!(model.git_head_text, None);
        assert!(load(&mut model));
        assert_eq!(model.git_head_text.as_deref(), Some("two\n"));

        // A failed read keeps the markers, and the next poll reads HEAD again.
        let request = model.git_head_request.get();
        let failed = Err("ssh: connection reset".to_string());
        assert!(!model.apply_git_head_loaded(project.0.join("other.tex"), request, failed));
        assert_eq!(model.git_head_text.as_deref(), Some("two\n"));
        model.refresh_active_git_head_if_changed(false);
        assert!(!load(&mut model), "the retry reads the same text");

        // A file that is not in HEAD has no HEAD text.
        std::fs::write(project.0.join("new.tex"), "x\n").unwrap();
        model.active_document_url = Some(project.0.join("new.tex"));
        model.refresh_active_git_head_if_changed(false);
        load(&mut model);
        assert_eq!(model.git_head_text, None);
        assert_eq!(model.git_head_doc, model.active_document_url, "not in HEAD is an answer, not a failure");
    }

    /// R6B-55: Atomic stash drop/pop must compare-and-delete under Git's ref
    /// lock (multi-stash) or `update-ref -d` (single-stash) and refuse without
    /// deleting a concurrently pushed stash.
    #[test]
    fn atomic_stash_drop_and_pop_preserve_concurrent_stash_and_drop_exact_entry() {
        let project = TestProject::new();
        project.init();
        std::fs::write(project.0.join("main.tex"), "base\n").unwrap();
        project.commit("base");

        std::fs::write(project.0.join("main.tex"), "s1\n").unwrap();
        run_git(&project.0, git_core::stash_push_args("stash 1")).unwrap();
        std::fs::write(project.0.join("main.tex"), "s2\n").unwrap();
        run_git(&project.0, git_core::stash_push_args("stash 2")).unwrap();
        std::fs::write(project.0.join("main.tex"), "s3\n").unwrap();
        run_git(&project.0, git_core::stash_push_args("stash 3")).unwrap();

        let root = project.0.to_string_lossy().into_owned();
        let runner = GitRunner::Local;
        let list = git_core::parse_stash_list(
            &run_git(&project.0, git_core::stash_list_args()).unwrap(),
        );
        assert_eq!(list.len(), 3);

        // Drop middle entry (stash@{1} = stash 2): stash 3 stays stash@{0}, stash 1 becomes stash@{1}.
        run_verified_stash_drop(&root, &runner, &list[1], "stale").unwrap();
        let after_mid = git_core::parse_stash_list(
            &run_git(&project.0, git_core::stash_list_args()).unwrap(),
        );
        assert_eq!(after_mid.len(), 2);
        assert!(after_mid[0].message.contains("stash 3"));
        assert!(after_mid[1].message.contains("stash 1"));

        // Holding refs/stash.lock (concurrent writer) must cause drop to refuse without modifying stashes.
        let lock_path = project.0.join(".git/refs/stash.lock");
        let _held = LockFileGuard::acquire(lock_path).unwrap();
        assert_eq!(
            run_verified_stash_drop(&root, &runner, &after_mid[0], "stale").unwrap_err(),
            "stale"
        );
        drop(_held);

        // Drop top entry (stash@{0} = stash 3): refs/stash must update to stash 1.
        run_verified_stash_drop(&root, &runner, &after_mid[0], "stale").unwrap();
        let after_top = git_core::parse_stash_list(
            &run_git(&project.0, git_core::stash_list_args()).unwrap(),
        );
        assert_eq!(after_top.len(), 1);
        assert!(after_top[0].message.contains("stash 1"));

        // Drop final entry via atomic `update-ref -d`: list becomes empty.
        run_verified_stash_drop(&root, &runner, &after_top[0], "stale").unwrap();
        let empty = git_core::parse_stash_list(
            &run_git(&project.0, git_core::stash_list_args()).unwrap(),
        );
        assert!(empty.is_empty());
    }

    /// R14L-14: `run_latexdiff` never invokes Perl `latexdiff-vc` on Linux, so
    /// spaces and shell metacharacters in `TMPDIR` work safely without shell
    /// injection, and tracked symlinks in Git history are rejected instead of
    /// reading outside-repo files into the diff.
    #[cfg(unix)]
    #[test]
    fn r14l14_latexdiff_handles_tmpdir_spaces_metachars_and_rejects_tracked_symlinks() {
        let project = TestProject::new();
        project.init();
        std::fs::write(
            project.0.join("my paper.tex"),
            "\\documentclass{article}\n\\begin{document}\nOld text.\n\\end{document}\n",
        )
        .unwrap();
        let rev = project.commit("first");
        std::fs::write(
            project.0.join("my paper.tex"),
            "\\documentclass{article}\n\\begin{document}\nNew text.\n\\end{document}\n",
        )
        .unwrap();

        let scratch = TestProject::new();
        let space_tmp = scratch.0.join("dir with space");
        std::fs::create_dir_all(&space_tmp).unwrap();
        let res_space = run_latexdiff_in(&project.0, "my paper.tex", &rev[..8], "-pdf", &space_tmp);

        let pwned = scratch.0.join("pwned");
        let meta_tmp = scratch.0.join(format!("bad;touch {};", pwned.display()));
        std::fs::create_dir_all(&meta_tmp).unwrap();
        let res_meta = run_latexdiff_in(&project.0, "my paper.tex", &rev[..8], "-pdf", &meta_tmp);

        for (label, res) in [("space TMPDIR", res_space), ("meta TMPDIR", res_meta)] {
            match res {
                Err(LatexdiffError::Missing(tool)) => return eprintln!("skipped: {tool} is not installed"),
                Ok(pdf) => {
                    assert!(pdf.is_file(), "{label}: expected PDF at {}", pdf.display());
                    let _ = std::fs::remove_dir_all(pdf.parent().unwrap());
                }
                Err(other) => panic!("{label} failed: {other:?}"),
            }
        }
        assert!(!pwned.exists(), "TMPDIR shell metacharacters must never execute commands");

        // Tracked symlink in Git history pointing outside the repository must be refused.
        let outside = TestProject::new();
        let secret = outside.0.join("secret.tex");
        std::fs::write(&secret, "TOP_SECRET_OUTSIDE_REPO\n").unwrap();
        std::os::unix::fs::symlink(&secret, project.0.join("link.tex")).unwrap();
        std::fs::write(
            project.0.join("my paper.tex"),
            "\\documentclass{article}\n\\begin{document}\n\\input{link}\n\\end{document}\n",
        )
        .unwrap();
        let sym_rev = project.commit("with symlink");
        std::fs::write(
            project.0.join("my paper.tex"),
            "\\documentclass{article}\n\\begin{document}\nChanged \\input{link}\n\\end{document}\n",
        )
        .unwrap();
        let outdir = scratch.0.join("sym-out");
        std::fs::create_dir_all(&outdir).unwrap();
        let diff = outdir.join("diff.tex");
        let err = mark_up_without_shell(
            &project.0,
            "my paper.tex",
            &sym_rev[..8],
            outdir.to_str().unwrap(),
            &diff,
        )
        .expect_err("tracked symlink in Git history must be rejected");
        assert!(matches!(err, LatexdiffError::Failed(msg) if msg.contains("Cannot extract Git entry")));
        assert!(!diff.exists(), "refused comparison must not write diff output");
    }

    /// R14W-37: `git archive` runs from the repository root so nested
    /// manuscripts like `manuscript/main.tex` with `\input{../shared/macros}`
    /// resolve sibling includes from the historical revision too.
    #[test]
    fn r14w37_latexdiff_archives_repo_root_for_nested_manuscript_parent_includes() {
        let project = TestProject::new();
        project.init();
        let manuscript = project.0.join("manuscript");
        let shared = project.0.join("shared");
        std::fs::create_dir_all(&manuscript).unwrap();
        std::fs::create_dir_all(&shared).unwrap();
        std::fs::write(shared.join("macros.tex"), "OldSharedText\n").unwrap();
        std::fs::write(
            manuscript.join("main.tex"),
            "\\documentclass{article}\n\\begin{document}\n\\input{../shared/macros}\n\\end{document}\n",
        )
        .unwrap();
        let rev = project.commit("first");
        std::fs::write(shared.join("macros.tex"), "NewSharedText\n").unwrap();

        let outdir = project.0.join("diff-out");
        std::fs::create_dir_all(&outdir).unwrap();
        let diff = outdir.join("diff.tex");
        match mark_up_without_shell(
            &manuscript,
            "main.tex",
            &rev[..8],
            outdir.to_str().unwrap(),
            &diff,
        ) {
            Err(LatexdiffError::Missing(tool)) => return eprintln!("skipped: {tool} is not installed"),
            other => other.unwrap(),
        }
        let marked = std::fs::read_to_string(&diff).unwrap();
        assert!(
            marked.contains("\\DIFdel{OldSharedText") && marked.contains("\\DIFadd{NewSharedText"),
            "expected diff across ../shared/macros.tex, got:\n{marked}"
        );
        assert_eq!(std::fs::read_dir(&outdir).unwrap().count(), 1);
    }

    /// R14W-18: Cross-drive and UNC Windows volume detection plus pre-flattening
    /// of the unpacked historical revision so `latexdiff --flatten` expands old
    /// includes without relying on `old` sharing `cwd`'s volume.
    #[test]
    fn r14w18_cross_drive_volume_detection_and_old_preflatten() {
        assert!(!differs_in_windows_volume(
            Path::new(r"C:\Temp\old\paper"),
            Path::new(r"c:/Users/alice/paper"),
        ));
        assert!(!differs_in_windows_volume(
            Path::new(r"\\?\C:\Temp\old"),
            Path::new(r"C:\proj\paper"),
        ));
        assert!(differs_in_windows_volume(
            Path::new(r"C:\Temp\old\paper"),
            Path::new(r"D:\proj\paper"),
        ));
        assert!(differs_in_windows_volume(
            Path::new(r"C:\Temp\old\paper"),
            Path::new(r"\\server\share\proj\paper"),
        ));
        assert!(!differs_in_windows_volume(
            Path::new(r"\\Server\Share\a"),
            Path::new(r"\\?\UNC\server\share\b"),
        ));
        assert!(differs_in_windows_volume(
            Path::new(r"\\server\share1\a"),
            Path::new(r"\\server\share2\a"),
        ));
        assert!(!differs_in_windows_volume(
            Path::new("/tmp/old/paper"),
            Path::new("/home/alice/paper"),
        ));

        let project = TestProject::new();
        project.init();
        let manuscript = project.0.join("manuscript");
        let shared = project.0.join("shared");
        std::fs::create_dir_all(manuscript.join("ch")).unwrap();
        std::fs::create_dir_all(&shared).unwrap();
        std::fs::write(shared.join("macros.tex"), "\\newcommand{\\pet}{Cats}\n").unwrap();
        std::fs::write(manuscript.join("ch/one.tex"), "Old chapter with \\pet.\n").unwrap();
        std::fs::write(
            manuscript.join("main.tex"),
            "\\documentclass{article}\n\\input{../shared/macros}\n\\begin{document}\n\\input{ch/one}\n\\end{document}\n",
        )
        .unwrap();
        let rev = project.commit("first");
        std::fs::write(shared.join("macros.tex"), "\\newcommand{\\pet}{Dogs}\n").unwrap();
        std::fs::write(manuscript.join("ch/one.tex"), "New chapter with \\pet.\n").unwrap();

        let outdir = project.0.join("preflatten-out");
        std::fs::create_dir_all(&outdir).unwrap();
        let diff_preflatten = outdir.join("diff-preflatten.tex");
        match mark_up_without_shell_with_preflatten(
            &manuscript,
            "main.tex",
            &rev[..8],
            outdir.to_str().unwrap(),
            &diff_preflatten,
            Some(true),
        ) {
            Err(LatexdiffError::Missing(tool)) => return eprintln!("skipped: {tool} is not installed"),
            other => other.unwrap(),
        }
        assert_eq!(std::fs::read_dir(&outdir).unwrap().count(), 1, "only diff output remains");
        let marked = std::fs::read_to_string(&diff_preflatten).unwrap();
        assert!(
            marked.contains("\\DIFdel{Old") && marked.contains("\\DIFadd{New"),
            "preflattened old diff missing chapter changes:\n{marked}"
        );
        assert!(
            !marked.contains("%DIF < %DIF PREAMBLE EXTENSION"),
            "preflatten must strip its intermediate latexdiff preamble block:\n{marked}"
        );

        let direct_outdir = project.0.join("direct-out");
        std::fs::create_dir_all(&direct_outdir).unwrap();
        let diff_direct = direct_outdir.join("diff-direct.tex");
        mark_up_without_shell_with_preflatten(
            &manuscript,
            "main.tex",
            &rev[..8],
            direct_outdir.to_str().unwrap(),
            &diff_direct,
            Some(false),
        )
        .unwrap();
        let body = |text: &str| text.split_once("\\begin{document}").unwrap().1.to_string();
        assert_eq!(
            body(&marked),
            body(&std::fs::read_to_string(&diff_direct).unwrap()),
            "pre-flattened cross-drive output must match direct latexdiff --flatten"
        );
    }

    /// R14L-22: Commit refuses when `MERGE_HEAD`/`CHERRY_PICK_HEAD`/`REVERT_HEAD`
    /// starts, when staged or worktree content bytes change while porcelain
    /// status stays identical, or when `HEAD` switches between detached and a
    /// literal branch named `HEAD` at the same OID.
    #[test]
    fn r14l22_commit_guard_refuses_merge_state_content_edits_and_head_branch_switch() {
        let project = TestProject::new();
        project.init();
        let root = &project.0;
        std::fs::write(root.join("main.tex"), "base\n").unwrap();
        let base_oid = project.commit("base");

        // Prepare a feature branch with a non-conflicting change to main.tex.
        run_git(root, ["checkout", "-qb", "feature"]).unwrap();
        std::fs::write(root.join("main.tex"), "from feature\n").unwrap();
        let feature_oid = project.commit("feature");
        run_git(root, ["checkout", "-q", "main"]).unwrap();

        let attempt_commit = |status: Arc<git_core::GitStatus>, message: &str| -> Option<String> {
            let (tx, rx) = std::sync::mpsc::channel();
            let mut model = WorkspaceModel::new();
            model.set_event_sink(tx);
            model.project_url = Some(root.clone());
            model.git_status = Some(status);
            model.git_commit_message = message.into();
            model.git_commit();
            match rx.recv_timeout(Duration::from_secs(10)).unwrap() {
                WorkspaceMessage::GitOpFinished { error, .. } => error,
                other => panic!("expected GitOpFinished, got {other:?}"),
            }
        };

        // 1. Active MERGE_HEAD appearing with identical branch, head_oid, and `M  main.tex`.
        std::fs::write(root.join("main.tex"), "from feature\n").unwrap();
        run_git(root, ["add", "main.tex"]).unwrap();
        let before_merge = listed_status(&project);
        run_git(root, ["restore", "--staged", "main.tex"]).unwrap();
        run_git(root, ["checkout", "--", "main.tex"]).unwrap();
        run_git(root, ["merge", "--no-commit", "--no-ff", "feature"]).unwrap();
        assert!(root.join(".git/MERGE_HEAD").exists());
        let merge_err = attempt_commit(before_merge, "unintended merge commit");
        assert!(
            merge_err.as_deref().is_some_and(|e| e.contains("changed after")),
            "expected MERGE_HEAD refusal, got {merge_err:?}"
        );
        assert_eq!(run_git(root, ["rev-parse", "HEAD"]).unwrap().trim(), base_oid);
        run_git(root, ["merge", "--abort"]).unwrap();

        // 2. Active CHERRY_PICK_HEAD / REVERT_HEAD appearing with identical staged bytes.
        std::fs::write(root.join("main.tex"), "reviewed staged\n").unwrap();
        run_git(root, ["add", "main.tex"]).unwrap();
        let before_cp = listed_status(&project);
        std::fs::write(root.join(".git/CHERRY_PICK_HEAD"), format!("{feature_oid}\n")).unwrap();
        let cp_err = attempt_commit(before_cp.clone(), "cherry-pick hijack");
        assert!(
            cp_err.as_deref().is_some_and(|e| e.contains("changed after")),
            "expected CHERRY_PICK_HEAD refusal, got {cp_err:?}"
        );
        std::fs::remove_file(root.join(".git/CHERRY_PICK_HEAD")).unwrap();
        std::fs::write(root.join(".git/REVERT_HEAD"), format!("{feature_oid}\n")).unwrap();
        let rev_err = attempt_commit(before_cp.clone(), "revert hijack");
        assert!(
            rev_err.as_deref().is_some_and(|e| e.contains("changed after")),
            "expected REVERT_HEAD refusal, got {rev_err:?}"
        );
        std::fs::remove_file(root.join(".git/REVERT_HEAD")).unwrap();

        // 3. Staged file re-staged with different bytes while staying `M  main.tex`.
        std::fs::write(root.join("main.tex"), "unreviewed restaged bytes\n").unwrap();
        run_git(root, ["add", "main.tex"]).unwrap();
        let restaged_err = attempt_commit(before_cp, "stale staged bytes");
        assert!(
            restaged_err.as_deref().is_some_and(|e| e.contains("changed after")),
            "expected staged-content refusal, got {restaged_err:?}"
        );
        assert_eq!(run_git(root, ["rev-parse", "HEAD"]).unwrap().trim(), base_oid);

        // 4. Worktree file edited in `commit -am` mode while staying ` M main.tex`.
        run_git(root, ["restore", "--staged", "main.tex"]).unwrap();
        std::fs::write(root.join("main.tex"), "reviewed worktree\n").unwrap();
        let before_wt = listed_status(&project);
        assert!(before_wt.staged.is_empty());
        std::fs::write(root.join("main.tex"), "unreviewed worktree edit\n").unwrap();
        let wt_err = attempt_commit(before_wt, "stale worktree bytes");
        assert!(
            wt_err.as_deref().is_some_and(|e| e.contains("changed after")),
            "expected worktree-content refusal, got {wt_err:?}"
        );
        assert_eq!(run_git(root, ["rev-parse", "HEAD"]).unwrap().trim(), base_oid);

        // 5. Detached HEAD vs literal branch named `HEAD` at the exact same OID.
        run_git(root, ["add", "main.tex"]).unwrap();
        run_git(root, ["switch", "--detach", &base_oid]).unwrap();
        let detached = listed_status(&project);
        assert_eq!(detached.branch, "HEAD");
        run_git(root, ["update-ref", "refs/heads/HEAD", &base_oid]).unwrap();
        run_git(root, ["symbolic-ref", "HEAD", "refs/heads/HEAD"]).unwrap();
        let head_branch = listed_status(&project);
        assert_eq!(head_branch.branch, "HEAD");
        assert_eq!(detached.head_oid, head_branch.head_oid);
        let switch_err = attempt_commit(detached, "detached vs literal HEAD branch");
        assert!(
            switch_err.as_deref().is_some_and(|e| e.contains("changed after")),
            "expected detached-vs-HEAD-branch refusal, got {switch_err:?}"
        );
        // Fresh status on literal branch `HEAD` succeeds.
        assert_eq!(attempt_commit(head_branch, "fresh commit on HEAD branch"), None);
        assert_eq!(
            run_git(root, ["show", "refs/heads/HEAD:main.tex"]).unwrap(),
            "unreviewed worktree edit\n"
        );

        // 6. Remote SSH refresh + commit guard catches MERGE_HEAD and worktree edits in 1 round trip.
        #[cfg(unix)]
        {
            run_git(root, ["checkout", "-q", "main"]).unwrap();
            std::fs::write(root.join("main.tex"), "remote v1\n").unwrap();
            let (remote, mirror, _calls) = local_shell_remote(root, "");
            let cache = Mutex::new(GitCache::default());
            let shown = collect_git(&mirror.root(), &remote, &context(&mirror.root()), &cache)
                .unwrap()
                .unwrap()
                .status;
            let state = lookup_commit_guard_state(&shown);
            assert_eq!(
                commit_guard_refusal(&remote, &shown.root, &shown, state.as_ref()),
                None
            );
            std::fs::write(root.join("main.tex"), "remote v2\n").unwrap();
            assert!(
                commit_guard_refusal(&remote, &shown.root, &shown, state.as_ref()).is_some(),
                "remote worktree edit must refuse stale commit"
            );
            let _ = std::fs::remove_dir_all(root.with_extension("store"));
        }
    }

    /// R14L-23: Raw byte handling in `guard_refusal`, `row_snapshot`, and
    /// `collect_working_diff` preserves non-UTF-8 siblings (`a\xff.tex` beside
    /// `a\u{FFFD}.tex`) without colliding or skipping hashing.
    #[cfg(unix)]
    #[test]
    fn r14l23_non_utf8_files_in_untracked_dir_do_not_collide_or_skip_discard_hash() {
        use std::os::unix::ffi::OsStrExt;
        let project = TestProject::new();
        project.init();
        let root = &project.0;
        std::fs::write(root.join("main.tex"), "base\n").unwrap();
        project.commit("base");

        let dump = root.join("dump");
        std::fs::create_dir(&dump).unwrap();
        let raw_file = dump.join(std::ffi::OsStr::from_bytes(b"a\xff.tex"));
        if std::fs::write(&raw_file, "raw-v1\n").is_err() {
            return eprintln!("skipped: filesystem refuses non-UTF-8 names");
        }
        let fffd_file = dump.join("a\u{FFFD}.tex");
        std::fs::write(&fffd_file, "fffd-v1\n").unwrap();

        // 1. Working diff of `dump/` reads the distinct actual contents of BOTH files.
        let (status, row) = listed_row(&project, "dump/", false);
        let cancel = build_core::CancellationToken::new();
        let diff = collect_working_diff(&GitRunner::Local, &status.root, &row, &cancel).unwrap();
        assert_eq!(diff.sections.len(), 2);
        let all_added: Vec<String> = diff
            .sections
            .iter()
            .flat_map(|s| s.rows.iter())
            .filter_map(|r| match r {
                git_core::GitDiffRow::Pair { right: Some(line), .. } => Some(line.text.clone()),
                _ => None,
            })
            .collect();
        assert!(all_added.iter().any(|t| t == "raw-v1"), "{all_added:?}");
        assert!(all_added.iter().any(|t| t == "fffd-v1"), "{all_added:?}");

        // 2. Editing ONLY `dump/a\xff.tex` after confirmation snapshot must refuse Discard.
        let (tx, rx) = std::sync::mpsc::channel();
        let mut model = WorkspaceModel::new();
        model.set_event_sink(tx);
        model.project_url = Some(root.clone());
        model.git_status = Some(status.clone());
        let snapshot = model.git_row_snapshot(&row).unwrap()();
        std::fs::write(&raw_file, "raw-v2-important\n").unwrap();
        model.git_discard_confirmed(&row, Some(snapshot));
        let err = match rx.recv_timeout(Duration::from_secs(10)).unwrap() {
            WorkspaceMessage::GitOpFinished { error, .. } => error,
            other => panic!("expected GitOpFinished, got {other:?}"),
        };
        assert!(
            err.as_deref().is_some_and(|e| e.contains("changed after")),
            "editing non-UTF-8 sibling must refuse Discard, got {err:?}"
        );
        assert_eq!(std::fs::read(&raw_file).unwrap(), b"raw-v2-important\n");
        assert_eq!(std::fs::read(&fffd_file).unwrap(), b"fffd-v1\n");

        // 3. Remote snapshot of an untracked dir with a non-UTF-8 file must refuse safely.
        let (remote, _mirror, _calls) = local_shell_remote(root, "");
        let remote_snap = row_snapshot(&remote, &status.root, &git_core::row_guard(&row, &status));
        let _ = std::fs::remove_dir_all(root.with_extension("store"));
        assert!(remote_snap.is_err(), "remote snapshot must refuse unaddressable non-UTF-8 file");

        // 4. Without the U+FFFD sibling, diff and confirmed Discard both succeed cleanly.
        std::fs::remove_file(&fffd_file).unwrap();
        let solo_diff = collect_working_diff(&GitRunner::Local, &status.root, &row, &cancel).unwrap();
        assert_eq!(solo_diff.sections.len(), 1);
        model.git_busy = false;
        let fresh_snap = model.git_row_snapshot(&row).unwrap()();
        model.git_discard_confirmed(&row, Some(fresh_snap));
        let ok = match rx.recv_timeout(Duration::from_secs(10)).unwrap() {
            WorkspaceMessage::GitOpFinished { error, .. } => error,
            other => panic!("expected GitOpFinished, got {other:?}"),
        };
        assert_eq!(ok, None);
        assert!(!dump.exists());

        // 5. `guard_refusal` passes raw bytes to `RowGuard::refusal` so a non-UTF-8
        // file placed inside a replaced file row is detected cleanly.
        std::fs::write(root.join("chapter"), "base\n").unwrap();
        project.commit("add chapter");
        std::fs::write(root.join("chapter"), "edited\n").unwrap();
        let (ch_status, ch_row) = listed_row(&project, "chapter", false);
        std::fs::remove_file(root.join("chapter")).unwrap();
        std::fs::create_dir(root.join("chapter")).unwrap();
        std::fs::write(
            root.join("chapter").join(std::ffi::OsStr::from_bytes(b"note\xff.tex")),
            "draft\n",
        )
        .unwrap();
        let guard = git_core::row_guard(&ch_row, &ch_status);
        let refusal = guard_refusal(&GitRunner::Local, &ch_status.root, Some(&guard));
        assert!(
            refusal.as_deref().is_some_and(|e| e.contains("in its place")),
            "expected entry_inside refusal for non-UTF-8 child, got {refusal:?}"
        );
    }

    /// R15L-20: refuse temporary folders containing backticks, `$`, or `"` before
    /// creating a directory or invoking `latexmk`.
    #[test]
    fn r15l20_latexdiff_refuses_metacharacters_in_temp_dir() {
        let scratch = TestProject::new();
        for name in ["bad`touch x`dir", "bad$HOME", "bad\"quote"] {
            let dir = scratch.0.join(name);
            let err = create_private_latexdiff_dir_in(&dir, "abc12345")
                .expect_err("unsafe temp folder must be refused");
            assert!(
                matches!(err, LatexdiffError::Failed(ref msg) if msg.contains("temporary folder path")),
                "{name}: unexpected error {err:?}"
            );
            assert!(!dir.exists());
        }
    }

    /// R15L-21: when only a tracked `.pitex-live/...` file is staged,
    /// `compute_commit_content_fingerprint` must still emit the `"staged:"` prefix.
    #[test]
    fn r15l21_staged_only_pitex_live_uses_staged_fingerprint_prefix() {
        let project = TestProject::new();
        project.init();
        let live = project.0.join(".pitex-live").join("main");
        std::fs::create_dir_all(&live).unwrap();
        std::fs::write(live.join("main.pdf"), "%PDF-1\n").unwrap();
        project.commit("track live pdf");
        std::fs::write(live.join("main.pdf"), "%PDF-2\n").unwrap();
        run_git(&project.0, &["add", ".pitex-live/main/main.pdf"]).unwrap();

        let root = project.0.to_str().unwrap();
        let status_out = local_git_output(&project.0, &git_core::status_args().map(String::from)).unwrap();
        let status = git_core::parse_status(&status_out.stdout, root);
        assert!(status.has_committable_staged_changes());
        assert!(git_core::commit_index_stage_args(&status).is_none());

        let fp = compute_commit_content_fingerprint(&GitRunner::Local, root, &status)
            .unwrap()
            .expect("fingerprint");
        assert!(
            fp.starts_with("staged:"),
            "expected staged: prefix for staged-only .pitex-live, got {fp}"
        );
    }

    /// R15L-22: reject symlinked `.git/HEAD` in `resolve_local_git_dir`, read all
    /// `MERGE_HEAD` lines for octopus merges, and never fall back to `refs/heads/HEAD`
    /// on an unborn orphan branch.
    #[cfg(unix)]
    #[test]
    fn r15l22_commit_guard_handles_symlink_head_octopus_merge_and_orphan_head_branch() {
        let project = TestProject::new();
        project.init();
        std::fs::write(project.0.join("main.tex"), "base\n").unwrap();
        let base_oid = project.commit("base");

        // 1. Legacy symlink `.git/HEAD -> refs/heads/main` must be rejected by
        // `resolve_local_git_dir` so polling falls back to `commit_state_args`.
        let git_dir = project.0.join(".git");
        let head_path = git_dir.join("HEAD");
        let orig_head = std::fs::read(&head_path).unwrap();
        std::fs::remove_file(&head_path).unwrap();
        std::os::unix::fs::symlink("refs/heads/main", &head_path).unwrap();
        assert!(resolve_local_git_dir(&project.0).is_none());
        std::fs::remove_file(&head_path).unwrap();
        std::fs::write(&head_path, &orig_head).unwrap();
        assert!(resolve_local_git_dir(&project.0).is_some());

        // 2. Octopus `MERGE_HEAD` must differ from single-parent `MERGE_HEAD` in
        // both `read_local_commit_state` and `read_commit_guard_state`.
        run_git(&project.0, &["checkout", "-qb", "b1"]).unwrap();
        std::fs::write(project.0.join("b1.tex"), "1\n").unwrap();
        let b1 = project.commit("b1");
        run_git(&project.0, &["checkout", "-q", "main"]).unwrap();
        run_git(&project.0, &["checkout", "-qb", "b2"]).unwrap();
        std::fs::write(project.0.join("b2.tex"), "2\n").unwrap();
        let b2 = project.commit("b2");
        run_git(&project.0, &["checkout", "-q", "main"]).unwrap();

        std::fs::write(project.0.join("main.tex"), "edited\n").unwrap();
        let root = project.0.to_str().unwrap();
        let status_out = local_git_output(&project.0, &git_core::status_args().map(String::from)).unwrap();
        let status = git_core::parse_status(&status_out.stdout, root);

        std::fs::write(git_dir.join("MERGE_HEAD"), format!("{b1}\n")).unwrap();
        let local_one = read_local_commit_state(&project.0, Some(&base_oid), &status_out.stdout).unwrap();
        let (_, cmd_one) = read_commit_guard_state(&GitRunner::Local, root, &status, &status_out.stdout).unwrap();
        assert_eq!(local_one.merge_head, cmd_one.merge_head);

        std::fs::write(git_dir.join("MERGE_HEAD"), format!("{b1}\n{b2}\n")).unwrap();
        let local_two = read_local_commit_state(&project.0, Some(&base_oid), &status_out.stdout).unwrap();
        let (_, cmd_two) = read_commit_guard_state(&GitRunner::Local, root, &status, &status_out.stdout).unwrap();
        assert_eq!(local_two.merge_head, cmd_two.merge_head);
        assert_ne!(local_one.merge_head, local_two.merge_head);
        let _ = std::fs::remove_file(git_dir.join("MERGE_HEAD"));
    }

    /// R16W-11: the archive cannot hold `Figures/` and `figures/` on Windows.
    #[test]
    fn r16w11_a_folder_in_two_letter_cases_is_noticed() {
        let respelled = |paths: &[&str]| {
            let mut seen = std::collections::HashMap::new();
            paths.iter().filter(|path| respells_folder(&mut seen, path)).count()
        };
        assert_eq!(respelled(&["main.tex", "Figures/a.pdf", "Figures/sub/b.pdf", "Figures/sub/c.pdf"]), 0);
        assert_eq!(respelled(&["Figures/a.pdf", "figures/b.pdf"]), 1);
        assert_eq!(respelled(&["a/Sub/x", "a/sub/y", "a/z"]), 1);
        assert_eq!(respelled(&["Figures", "figures"]), 0, "files are compared on their own");
    }

    /// R17W-09: Windows cannot unpack the file `notes` beside the folder `Notes/`,
    /// so Compare leaves out whichever the paper does not read.
    #[cfg(windows)]
    #[test]
    fn r17w09_compare_leaves_out_an_unused_file_named_like_a_folder() {
        let project = TestProject::new();
        project.init();
        let paper = "\\documentclass{article}\n\\begin{document}\n\\input{Notes/ch}\n\\end{document}\n";
        std::fs::write(project.0.join("main.tex"), paper).unwrap();
        run_git(&project.0, ["add", "main.tex"]).unwrap();
        let blob = run_git(&project.0, ["hash-object", "-w", "main.tex"]).unwrap();
        // Straight into the index: this disk cannot hold both names either.
        let scoped_with = |name: &str| {
            let entry = format!("100644,{},{name}", blob.trim());
            run_git(&project.0, ["update-index", "--add", "--cacheinfo", &entry]).unwrap();
            let tree = run_git(&project.0, ["write-tree"]).unwrap();
            narrow_latexdiff_archive_paths(&project.0, tree.trim(), "main.tex")
        };
        assert_eq!(scoped_with("Notes/ch.tex"), LatexdiffExtractScope::All, "nothing clashes yet");
        assert_eq!(
            scoped_with("notes"),
            LatexdiffExtractScope::Scoped(vec!["Notes/ch.tex".to_string(), "main.tex".to_string()])
        );
    }

    /// R15L-23: `commit -am` fingerprint must detect `chmod +x` mode changes
    /// and submodule HEAD commit changes.
    #[cfg(unix)]
    #[test]
    fn r15l23_worktree_fingerprint_tracks_exec_bit_and_submodule_head() {
        use std::os::unix::fs::PermissionsExt;

        let project = TestProject::new();
        project.init();
        let script = project.0.join("run.sh");
        std::fs::write(&script, "#!/bin/sh\necho hi\n").unwrap();
        project.commit("add script");
        std::fs::write(&script, "#!/bin/sh\necho bye\n").unwrap();

        let tag_644 = snapshot_local_entry_path(&script, "run.sh").unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let tag_755 = snapshot_local_entry_path(&script, "run.sh").unwrap();
        assert_ne!(tag_644, tag_755, "chmod +x must change local worktree tag");
        assert!(tag_644.starts_with("F:644:"));
        assert!(tag_755.starts_with("F:755:"));

        // R16L-18: Git looks at the owner's bit alone (0650 is a plain file).
        for (mode, tag) in [(0o650, "F:644:"), (0o605, "F:644:"), (0o744, "F:755:")] {
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(mode)).unwrap();
            assert!(snapshot_local_entry_path(&script, "run.sh").unwrap().starts_with(tag), "{mode:o}");
        }

        // Nested git repo (submodule layout) tracks its HEAD OID.
        let sub = project.0.join("sub");
        std::fs::create_dir_all(&sub).unwrap();
        run_git(&sub, &["init", "-q"]).unwrap();
        run_git(&sub, &["config", "user.email", "test@example.com"]).unwrap();
        run_git(&sub, &["config", "user.name", "Test"]).unwrap();
        std::fs::write(sub.join("f.tex"), "v1\n").unwrap();
        run_git(&sub, &["add", "."]).unwrap();
        run_git(&sub, &["commit", "-qm", "v1"]).unwrap();
        let sub_tag_1 = snapshot_local_entry_path(&sub, "sub").unwrap();
        std::fs::write(sub.join("f.tex"), "v2\n").unwrap();
        run_git(&sub, &["add", "."]).unwrap();
        run_git(&sub, &["commit", "-qm", "v2"]).unwrap();
        let sub_tag_2 = snapshot_local_entry_path(&sub, "sub").unwrap();
        assert_ne!(sub_tag_1, sub_tag_2, "submodule HEAD advance must change tag");
        assert!(sub_tag_1.starts_with("D:") && sub_tag_2.starts_with("D:"));
    }

    /// R15W-02: Compare with `latexdiff` succeeds when an unrelated tracked
    /// symlink exists elsewhere in the repository, while still failing closed on
    /// a referenced symlink.
    #[cfg(unix)]
    #[test]
    fn r15w02_latexdiff_excludes_unrelated_symlink_and_keeps_strict_extraction() {
        let project = TestProject::new();
        project.init();
        let paper = project.0.join("paper");
        let shared = project.0.join("shared");
        let docs = project.0.join("docs");
        std::fs::create_dir_all(&paper).unwrap();
        std::fs::create_dir_all(&shared).unwrap();
        std::fs::create_dir_all(&docs).unwrap();
        std::fs::write(project.0.join("README.md"), "repo readme\n").unwrap();
        std::os::unix::fs::symlink("../README.md", docs.join("README.md")).unwrap();
        std::fs::write(shared.join("macros.tex"), "OldMacro\n").unwrap();
        std::fs::write(
            paper.join("main.tex"),
            "\\documentclass{article}\n\\begin{document}\n\\input{../shared/macros}\n\\end{document}\n",
        )
        .unwrap();
        let rev = project.commit("paper with unrelated symlink");
        std::fs::write(shared.join("macros.tex"), "NewMacro\n").unwrap();

        let outdir = project.0.join("diff-out");
        std::fs::create_dir_all(&outdir).unwrap();
        let diff = outdir.join("diff.tex");
        match mark_up_without_shell(
            &paper,
            "main.tex",
            &rev[..8],
            outdir.to_str().unwrap(),
            &diff,
        ) {
            Err(LatexdiffError::Missing(tool)) => return eprintln!("skipped: {tool} is not installed"),
            other => other.unwrap(),
        }
        let marked = std::fs::read_to_string(&diff).unwrap();
        assert!(
            marked.contains("\\DIFdel{OldMacro") && marked.contains("\\DIFadd{NewMacro"),
            "expected diff across ../shared/macros.tex despite unrelated docs/README.md symlink:\n{marked}"
        );
    }

    /// `main` and `incoming` both changed `main.tex` and wait for the merge.
    /// `theirs_deletes` has `incoming` delete the file instead.
    fn conflicted_project(theirs_deletes: bool) -> TestProject {
        let project = TestProject::new();
        project.init();
        std::fs::write(project.0.join("main.tex"), "base\n").unwrap();
        std::fs::write(project.0.join("notes.tex"), "notes\n").unwrap();
        project.commit("base");
        run_git(&project.0, ["switch", "-qc", "incoming"]).unwrap();
        if theirs_deletes {
            std::fs::remove_file(project.0.join("main.tex")).unwrap();
        } else {
            std::fs::write(project.0.join("main.tex"), "theirs\n").unwrap();
        }
        project.commit("incoming");
        run_git(&project.0, ["switch", "-q", "main"]).unwrap();
        std::fs::write(project.0.join("main.tex"), "ours\n").unwrap();
        project.commit("ours");
        run_git(&project.0, ["merge", "incoming"]).unwrap_err();
        project
    }

    /// Two paragraphs in conflict in `name`, by `how` git got there.
    fn two_conflicts(how: &str, name: &str, settings: &[(&str, &str)]) -> TestProject {
        let project = TestProject::new();
        project.init();
        let git = |args: &[&str]| run_git(&project.0, args.iter().copied());
        for (key, value) in settings {
            git(&["config", key, value]).unwrap();
        }
        let crlf = settings.contains(&("core.autocrlf", "true"));
        let write = |side: &str| {
            // Common text between the conflicts, and no line break at the end.
            let text = format!("Intro {side}.\n\nCommon.\nCommon.\nCommon.\nCommon.\n\nEnd {side}.");
            let file = project.0.join(name);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, if crlf { text.replace('\n', "\r\n") } else { text }).unwrap();
        };
        if how != "add/add" {
            write("base");
        }
        std::fs::write(project.0.join("other.tex"), "other\n").unwrap();
        project.commit("base");
        if how == "stash pop" {
            write("theirs");
            git(&["stash"]).unwrap();
        } else {
            git(&["switch", "-qc", "incoming"]).unwrap();
            write("theirs");
            project.commit("fix(x): theirs (a) b\nsecond line\n\nbody");
            git(&["switch", "-q", "main"]).unwrap();
        }
        write("ours");
        project.commit("ours");
        match how {
            "merge" | "add/add" => git(&["merge", "incoming"]),
            how => git(&how.split(' ').chain((how != "stash pop").then_some("incoming")).collect::<Vec<_>>()),
        }
        .unwrap_err();
        project
    }

    /// R20D-02: Accept Ours/Theirs asks once the file holds something git does
    /// not, and only then.
    #[test]
    fn only_an_edited_conflict_is_asked_about() {
        let cases = ["merge", "rebase", "add/add", "cherry-pick", "stash pop"].into_iter().enumerate().map(|(n, how)| {
            let name = ["main.tex", "my paper.tex", "sub/\u{b17c}\u{bb38} [1].tex"][n % 3];
            (how, name, [("merge.conflictStyle", ["merge", "diff3"][n % 2]), ("core.autocrlf", ["true", "false"][usize::from(n % 3 != 0)])])
        });
        for (how, name, settings) in cases {
            let case = format!("{how} {name} {settings:?}");
            let project = two_conflicts(how, name, &settings);
            let (root, file) = (project.0.to_str().unwrap(), project.0.join(name));
            let edited = || conflict_was_edited(&GitRunner::Local, root, name);
            let git_wrote = std::fs::read_to_string(&file).unwrap();
            assert_eq!(git_core::find_conflict_blocks(&git_wrote).len(), 2, "{case}: {git_wrote}");
            assert!(!edited(), "{case}: as git wrote it");
            // Another Git client regrouped or relabelled it: no text of the user.
            run_git(&project.0, ["checkout", "--conflict=diff3", "--", name]).unwrap();
            assert!(!edited(), "{case}: written again with other labels");

            let first = git_core::resolve_conflict_at_line(&git_wrote, 0, git_core::GitConflictChoice::Current).unwrap();
            let last = git_wrote.rfind("<<<<<<<").unwrap();
            for (what, text) in [
                ("the first conflict resolved", first),
                ("a word changed outside", git_wrote.replacen("Common.", "Shared.", 1)),
                ("the last conflict emptied", git_wrote[..last].to_string()),
                ("a word added inside", git_wrote.replacen("Intro theirs", "Intro, not theirs", 1)),
            ] {
                std::fs::write(&file, text).unwrap();
                assert!(edited(), "{case}: {what}");
            }
            std::fs::write(&file, [git_wrote.as_bytes(), b"caf\xe9"].concat()).unwrap();
            assert!(edited(), "{case}: Latin-1 bytes");
            // A version git keeps, and no file at all, lose nothing.
            std::fs::write(&file, run_git(&project.0, ["show", &format!(":2:{name}")]).unwrap()).unwrap();
            assert!(!edited(), "{case}: our version");
            std::fs::remove_file(&file).unwrap();
            assert!(!edited(), "{case}: no file");
        }
        let project = two_conflicts("merge", "main.tex", &[("merge.conflictStyle", "diff3")]);
        let file = project.0.join("main.tex");
        let text = std::fs::read_to_string(&file).unwrap();
        std::fs::write(&file, text.replacen("Intro base", "Intro base, my note", 1)).unwrap();
        assert!(conflict_was_edited(&GitRunner::Local, project.0.to_str().unwrap(), "main.tex"), "typed into the base section");
    }

    /// A note on a marker line is the user's text too, in every shape and for
    /// every command that leaves conflicts. The labels git writes are not.
    #[test]
    fn a_note_on_a_conflict_marker_is_asked_about() {
        const REDO: [&[&[&str]]; 16] = [
            &[&["merge", "incoming"]],
            &[&["tag", "-am", "v", "v1", "incoming"], &["merge", "v1"]],
            &[&["merge", "incoming~0"]],
            &[&["switch", "-q", "incoming"], &["switch", "-q", "main"], &["merge", "-"]],
            &[&["fetch", "-q", ".", "incoming:refs/remotes/origin/incoming"], &["merge", "origin/incoming"]],
            &[&["pull", "--no-rebase", ".", "incoming"]],
            &[&["pull", "--rebase", ".", "incoming"]],
            &[&["branch", "-q", "-u", "incoming"], &["merge", "@{u}"]],
            &[&["rebase", "--apply", "incoming"]],
            &[&["merge", "--squash", "incoming"]],
            &[&["cherry-pick", "incoming"]],
            &[&["cherry-pick", "-n", "incoming"]],
            &[&["commit", "-q", "--allow-empty", "-m", "ours: (again)"], &["cherry-pick", "incoming"]],
            &[&["checkout", "-q", "incoming", "--", "main.tex"], &["commit", "-qm", "later"], &["revert", "--no-edit", "HEAD~1"]],
            &[&["checkout", "-q", "incoming~", "--", "main.tex"], &["switch", "-qm", "incoming"]],
            &[&["mv", "main.tex", "my paper.tex"], &["commit", "-qm", "moved"], &["merge", "incoming"]],
        ];
        let check = |project: &TestProject, name: &str, case: &str, every_shape: bool| {
            let (root, file) = (project.0.to_str().unwrap(), project.0.join(name));
            let edited = || conflict_was_edited(&GitRunner::Local, root, name);
            let git_wrote = std::fs::read_to_string(&file).unwrap();
            let markers: std::collections::BTreeSet<&str> = git_wrote.lines().filter(|line| ["<<<<<<< ", "||||||| ", ">>>>>>> "].iter().any(|m| line.starts_with(m))).collect();
            assert!(markers.len() >= 2, "{case}: {git_wrote}");
            assert!(!edited(), "{case}: as git wrote it\n{git_wrote}");
            for marker in markers {
                let note = |text: String, what: &str| {
                    std::fs::write(&file, text).unwrap();
                    assert!(edited(), "{case}: {what} on {marker}");
                };
                note(git_wrote.replacen(marker, &format!("{marker} % keep Eq. 7"), 1), "a note in one place");
                if !every_shape {
                    continue;
                }
                for note_text in [" % use both references, keep Eq. 7", "-keep-Eq-7", ":keep Eq. 7", ")", " ", "@{keep Eq. 7}", "@{keep}", "^{/theirs}", "\tnote", " \u{b450} \u{c2dd}"] {
                    note(git_wrote.replace(marker, &format!("{marker}{note_text}")), note_text);
                }
                for label in ["", " ", " keep Eq. 7", " keep-Eq-7", " HEAD@{keep}", " main@{keep}", " incoming^{/theirs}", " keep-Eq-7-gHEX", " --all", " ours:other.tex", " base:other.tex", " theirs:other.tex", " HEAD:other.tex", " incoming:other.tex"] {
                    let label = label.replace("HEX", run_git(&project.0, ["rev-parse", if marker.starts_with('<') || case == "stash pop" { "HEAD" } else { "incoming" }]).unwrap().trim());
                    note(git_wrote.replace(marker, &format!("{}{label}", &marker[..7])), &label);
                }
            }
            std::fs::write(&file, &git_wrote).unwrap();
            assert!(!edited(), "{case}: written back");
        };
        // Git before 2.35 does not know it.
        let zdiff3 = !run_git(&std::env::temp_dir(), ["-c", "merge.conflictStyle=zdiff3", "checkout", "-h"]).is_err_and(|error| error.contains("unknown style"));
        std::thread::scope(|scope| {
            for start in 0..4 {
                scope.spawn(move || for (n, redo) in REDO.iter().enumerate().skip(start).step_by(4) {
                    let style = ["diff3", "zdiff3"][usize::from(zdiff3 && n % 2 == 1)];
                    let project = two_conflicts("merge", "main.tex", &[("merge.conflictStyle", style)]);
                    run_git(&project.0, ["merge", "--abort"]).unwrap();
                    let (last, before) = redo.split_last().unwrap();
                    for args in before {
                        run_git(&project.0, args.iter().copied()).unwrap();
                    }
                    if last[0] == "switch" {
                        let text = std::fs::read_to_string(project.0.join("main.tex")).unwrap();
                        run_git(&project.0, ["reset", "-q", "--hard", "incoming~"]).unwrap();
                        std::fs::write(project.0.join("main.tex"), text.replace("base", "changed")).unwrap();
                    }
                    let _ = run_git(&project.0, last.iter().copied());
                    let moved = project.0.join("my paper.tex").exists();
                    check(&project, if moved { "my paper.tex" } else { "main.tex" }, &format!("{redo:?} {style}"), [&["merge", "incoming"][..], &["cherry-pick", "incoming"]].contains(last) && before.is_empty());
                });
            }
            for how in ["stash pop", "add/add", "rebase"] {
                scope.spawn(move || check(&two_conflicts(how, "main.tex", &[("merge.conflictStyle", "diff3")]), "main.tex", how, how == "stash pop"));
            }
        });
    }

    /// Labels that git writes in rarer cases: none is a note.
    #[test]
    fn an_unusual_label_of_git_is_not_asked_about() {
        // The message of our commit, the commands up to the conflict, one more after it.
        const CASES: [(&str, &[&[&str]], &[&str]); 12] = [
            ("wrapped\nsecond line", &[&["rebase", "--apply", "incoming"]], &[]),
            ("main: fix", &[&["rebase", "--apply", "incoming"]], &[]),
            ("2024", &[&["rebase", "--apply", "incoming"]], &[]),
            ("", &[&["rebase", "incoming"]], &[]),
            ("", &[&["rebase", "--apply", "incoming"]], &[]),
            ("x", &[&["config", "i18n.commitEncoding", "euc-kr"], &["commit", "--amend", "-qF", ".git/euc-kr"], &["rebase", "incoming"]], &[]),
            ("x", &[&["merge", "-s", "resolve", "incoming"]], &[]),
            ("x", &[&["tag", "incoming", "incoming"], &["merge", "incoming"]], &[]),
            ("x", &[&["merge", "-qs", "ours", "incoming"], &["checkout", "-q", "incoming~", "--", "main.tex"], &["commit", "-qm", "y"], &["revert", "--no-edit", "-m", "2", "HEAD~1"]], &[]),
            // The branch moves on after the merge.
            ("x", &[&["branch", "-q", "moved", "incoming"], &["switch", "-qc", "later", "incoming"], &["checkout", "main", "--", "main.tex"], &["commit", "-qm", "y"],
                &["switch", "-q", "main"], &["merge", "moved"]], &["branch", "-qf", "moved", "later"]),
            // They renamed the file.
            ("x", &[&["switch", "-q", "incoming"], &["mv", "main.tex", "my paper.tex"], &["commit", "-qm", "y"], &["switch", "-q", "main"], &["rebase", "--apply", "incoming"]], &[]),
            ("x", &[&["switch", "-q", "incoming"], &["mv", "main.tex", "my paper.tex"], &["commit", "-qm", "y"], &["switch", "-q", "--detach", "incoming~2"],
                &["checkout", "main", "--", "main.tex"], &["restore", "--staged", "main.tex"], &["switch", "-qm", "incoming"]], &[]),
        ];
        std::thread::scope(|scope| {
            for cases in CASES.chunks(3) {
                scope.spawn(move || for case @ (message, commands, after) in cases {
                    let project = two_conflicts("merge", "main.tex", &[("merge.conflictStyle", "diff3")]);
                    let git = |args: &[&str]| run_git(&project.0, args.iter().copied());
                    std::fs::write(project.0.join(".git/euc-kr"), b"\xb3\xed\xb9\xae (1)\n").unwrap();
                    git(&["merge", "--abort"]).unwrap();
                    git(&["commit", "--amend", "-q", "--allow-empty-message", "-m", message]).unwrap();
                    let (last, before) = commands.split_last().unwrap();
                    before.iter().for_each(|args| drop(git(args).unwrap()));
                    let _ = git(last);
                    if !after.is_empty() {
                        git(after).unwrap();
                    }
                    let name = if project.0.join("my paper.tex").exists() { "my paper.tex" } else { "main.tex" };
                    let edited = || conflict_was_edited(&GitRunner::Local, project.0.to_str().unwrap(), name);
                    let git_wrote = std::fs::read(project.0.join(name)).unwrap();
                    let shown = String::from_utf8_lossy(&git_wrote);
                    assert_eq!(git_core::find_conflict_blocks(&shown).len(), 2, "{case:?}: {shown}");
                    assert!(!edited(), "{case:?}: {shown}");
                    let end = git_wrote.windows(8).position(|bytes| bytes.starts_with(b">>>>>>>")).unwrap();
                    let end = end + git_wrote[end..].iter().position(|&b| b == b'\n').unwrap();
                    std::fs::write(project.0.join(name), [&git_wrote[..end], b" keep Eq. 7", &git_wrote[end..]].concat()).unwrap();
                    assert!(edited(), "{case:?}: a note");
                });
            }
        });
    }

    /// Conflict markers that were committed belong to the versions, with any label.
    #[test]
    fn committed_conflict_markers_are_not_asked_about() {
        let project = TestProject::new();
        project.init();
        let write = |side: &str| std::fs::write(project.0.join("main.tex"), format!("<<<<<<< an example\na\n=======\nb\n>>>>>>> of a conflict\n\n1\n2\n3\n\n{side}\n")).unwrap();
        write("base");
        project.commit("base");
        run_git(&project.0, ["switch", "-qc", "incoming"]).unwrap();
        write("theirs");
        project.commit("theirs");
        run_git(&project.0, ["switch", "-q", "main"]).unwrap();
        write("ours");
        project.commit("ours");
        run_git(&project.0, ["merge", "incoming"]).unwrap_err();
        let edited = || conflict_was_edited(&GitRunner::Local, project.0.to_str().unwrap(), "main.tex");
        assert!(!edited());
        let shown = std::fs::read_to_string(project.0.join("main.tex")).unwrap();
        std::fs::write(project.0.join("main.tex"), shown.replace("an example", "an example, my note")).unwrap();
        assert!(edited());
    }

    /// `git merge` and `git merge-file` split these changes in two ways.
    #[test]
    fn a_conflict_git_merge_groups_in_its_own_way_is_not_asked_about() {
        let project = TestProject::new();
        project.init();
        let write = |lines: &str| std::fs::write(project.0.join("main.tex"), lines.replace(' ', "\n").replace('~', "") + "\n").unwrap();
        write("P0 ~ P1 ~ P2 ~ P3 ~ P4 ~ P5 ~ P6 ~ P7 ~ P8 ~");
        project.commit("base");
        run_git(&project.0, ["switch", "-qc", "incoming"]).unwrap();
        write("P0 ~ P1 e3 P2 n6 ~ n3 ~ ~ P3 e0 P4 P5 ~ e2 ~ P7 ~ P8 ~");
        project.commit("theirs");
        run_git(&project.0, ["switch", "-q", "main"]).unwrap();
        write("P0 ~ P1 P2 P3 ~ P4 ~ P5 ~ P6 ~ P7 ~ P8 ~");
        project.commit("ours");
        run_git(&project.0, ["merge", "incoming"]).unwrap_err();
        let edited = || conflict_was_edited(&GitRunner::Local, project.0.to_str().unwrap(), "main.tex");
        assert!(!edited());
        let shown = std::fs::read_to_string(project.0.join("main.tex")).unwrap();
        std::fs::write(project.0.join("main.tex"), shown.replace("P8", "P8, by hand")).unwrap();
        assert!(edited());
    }

    #[test]
    fn an_untouched_conflict_without_markers_is_not_asked_about() {
        let edited = |project: &TestProject, name: &str| conflict_was_edited(&GitRunner::Local, project.0.to_str().unwrap(), name);
        // The other side deleted the file: git left our version.
        let project = conflicted_project(true);
        assert!(!edited(&project, "main.tex"));
        std::fs::write(project.0.join("main.tex"), "ours, then more\n").unwrap();
        assert!(edited(&project, "main.tex"));

        // Binary, and text the other side renamed.
        let project = TestProject::new();
        project.init();
        let lines = |first: &str| format!("{first}\nCommon two.\nCommon three.\nCommon four.\n");
        std::fs::write(project.0.join("figure.bin"), b"\0base\n").unwrap();
        std::fs::write(project.0.join("old.tex"), lines("base")).unwrap();
        project.commit("base");
        run_git(&project.0, ["switch", "-qc", "incoming"]).unwrap();
        run_git(&project.0, ["mv", "old.tex", "new.tex"]).unwrap();
        std::fs::write(project.0.join("figure.bin"), b"\0theirs\n").unwrap();
        std::fs::write(project.0.join("new.tex"), lines("theirs")).unwrap();
        project.commit("theirs");
        run_git(&project.0, ["switch", "-q", "main"]).unwrap();
        std::fs::write(project.0.join("figure.bin"), b"\0ours\n").unwrap();
        std::fs::write(project.0.join("old.tex"), lines("ours")).unwrap();
        project.commit("ours");
        run_git(&project.0, ["merge", "incoming"]).unwrap_err();
        for name in ["figure.bin", "new.tex"] {
            assert!(!edited(&project, name), "{name}");
            let bytes = std::fs::read(project.0.join(name)).unwrap();
            std::fs::write(project.0.join(name), [&bytes[..], b"edit"].concat()).unwrap();
            assert!(edited(&project, name), "{name} edited");
        }
    }

    /// The worker asks and changes nothing; an answer given for a file that
    /// changed since is refused.
    #[test]
    fn an_edited_conflict_waits_for_an_answer_about_this_very_text() {
        let project = conflicted_project(false);
        let file = project.0.join("main.tex");
        std::fs::write(&file, "merged by hand\n").unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let mut model = WorkspaceModel::new();
        model.set_event_sink(tx);
        model.project_url = Some(project.0.clone());
        let (status, change) = listed_row(&project, "main.tex", false);
        model.git_status = Some(status);
        let before = run_git(&project.0, ["status", "--porcelain"]).unwrap();
        model.git_resolve_conflict(&change, false, None);
        assert!(model.git_busy);
        let snapshot = match rx.recv_timeout(Duration::from_secs(10)).unwrap() {
            WorkspaceMessage::GitResolveConfirm { change: asked, ours, snapshot, .. } => {
                assert_eq!((asked, ours), (change.clone(), false));
                snapshot
            }
            other => panic!("expected a question, got {other:?}"),
        };
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "merged by hand\n");
        assert_eq!(run_git(&project.0, ["status", "--porcelain"]).unwrap(), before);

        model.git_busy = false;
        std::fs::write(&file, "merged by hand, then more\n").unwrap();
        model.git_resolve_conflict(&change, false, Some(snapshot));
        match rx.recv_timeout(Duration::from_secs(10)).unwrap() {
            WorkspaceMessage::GitOpFinished { error, .. } => assert!(error.unwrap().contains("changed after")),
            other => panic!("expected a refusal, got {other:?}"),
        }
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "merged by hand, then more\n");
        assert_eq!(run_git(&project.0, ["status", "--porcelain"]).unwrap(), before);
    }

    /// On an SSH project the device's file counts, whatever the mirror holds.
    #[cfg(unix)]
    #[test]
    fn an_ssh_conflict_is_read_from_the_device() {
        for name in ["-x.tex", "sub/\u{b17c}\u{bb38} it's [1].tex"] {
            let project = two_conflicts("merge", name, &[]);
            let (root, file) = (project.0.to_str().unwrap(), project.0.join(name));
            let (remote, _mirror, calls) = local_shell_remote(&project.0, "");
            let read = |runner: &GitRunner| conflict_contents(runner, root, name).unwrap();
            assert_eq!(read(&remote), read(&GitRunner::Local), "{name}");
            assert!(read(&remote).iter().all(Option::is_some));
            assert_eq!(std::fs::read_to_string(calls).unwrap().lines().count(), 2, "one round trip each");
            assert!(!conflict_was_edited(&remote, root, name));
            let git_wrote = std::fs::read_to_string(&file).unwrap();
            std::fs::write(&file, git_wrote.replacen(">>>>>>> incoming", ">>>>>>> incoming, keep Eq. 7", 1)).unwrap();
            assert!(conflict_was_edited(&remote, root, name), "{name}: a note on a marker");
            std::fs::write(&file, format!("merged by hand\n{}", "long\n".repeat(100_000))).unwrap();
            assert!(conflict_was_edited(&remote, root, name));
            assert_eq!(read(&remote), read(&GitRunner::Local), "{name}: a large file");
            std::fs::remove_file(&file).unwrap();
            assert_eq!(read(&remote)[3], None);
            std::os::unix::fs::symlink("else\nwhere.tex", &file).unwrap();
            assert_eq!(read(&remote)[3].as_deref(), Some(&b"else\nwhere.tex"[..]));
            assert_eq!(read(&remote), read(&GitRunner::Local), "{name}: a link");
            run_git(&project.0, ["merge", "--abort"]).unwrap();
            assert_eq!(read(&remote)[..3], [None, None, None], "{name}: no conflict");
            let _ = std::fs::remove_dir_all(project.0.with_extension("store"));
        }
    }

    fn commit_listed(project: &TestProject, status: Arc<git_core::GitStatus>) -> Option<String> {
        let row = GitChange { path: String::new(), original_path: None, kind: GitChangeKind::Modified, staged: false };
        act_on_row(project, (status, row), |model, _| {
            model.git_commit_message = "merge".into();
            model.git_commit();
        })
    }

    #[test]
    fn commit_concludes_a_merge_resolved_to_our_side() {
        let project = conflicted_project(false);
        let root = &project.0;
        assert!(!listed_status(&project).has_committable_changes(), "a conflict is left");
        assert_eq!(changes_row(&project, "main.tex", false, |model, change| model.git_resolve_conflict(change, true, None)), None);
        let shown = listed_status(&project);
        assert!(shown.staged.is_empty() && shown.unstaged.is_empty());
        assert!(shown.concludes_merge() && shown.has_committable_changes());
        #[cfg(unix)]
        {
            let (remote, mirror, _calls) = local_shell_remote(root, "");
            let cache = Mutex::new(GitCache::default());
            let device = collect_git(&mirror.root(), &remote, &context(&mirror.root()), &cache).unwrap().unwrap().status;
            assert_eq!(*device, *shown);
            let state = lookup_commit_guard_state(&device);
            assert_eq!(state, lookup_commit_guard_state(&shown));
            assert_eq!(commit_guard_refusal(&remote, &device.root, &device, state.as_ref()), None);
            let _ = std::fs::remove_dir_all(root.with_extension("store"));
        }
        // An edit made after the list was shown is neither committed nor in the way.
        std::fs::write(root.join("notes.tex"), "unrelated edit\n").unwrap();
        assert_eq!(commit_listed(&project, shown.clone()), None);
        assert_eq!(run_git(root, ["log", "-1", "--format=%P"]).unwrap().split_whitespace().count(), 2);
        assert_eq!(run_git(root, ["show", "HEAD:notes.tex"]).unwrap(), "notes\n");
        assert_eq!(run_git(root, ["status", "--porcelain"]).unwrap(), " M notes.tex\n");
        // The merge is over: the old list may not start an ordinary commit.
        assert!(commit_listed(&project, shown).unwrap().contains("changed after"));
        assert!(!listed_status(&project).merging);
    }

    #[test]
    fn commit_of_a_merge_refuses_a_merge_that_changed_since() {
        let project = conflicted_project(false);
        assert_eq!(changes_row(&project, "main.tex", false, |model, change| model.git_resolve_conflict(change, true, None)), None);
        let shown = listed_status(&project);
        std::fs::write(project.0.join("extra.tex"), "x\n").unwrap();
        run_git(&project.0, ["add", "extra.tex"]).unwrap();
        assert!(commit_listed(&project, shown.clone()).unwrap().contains("changed after"), "a file was staged since");
        run_git(&project.0, ["rm", "-qf", "extra.tex"]).unwrap();
        run_git(&project.0, ["merge", "--abort"]).unwrap();
        std::fs::write(project.0.join("notes.tex"), "edit\n").unwrap();
        assert!(commit_listed(&project, shown).unwrap().contains("changed after"), "the merge was given up");
        assert_eq!(run_git(&project.0, ["log", "-1", "--format=%s"]).unwrap(), "ours\n");
    }

    #[test]
    fn a_cherry_pick_with_nothing_left_stays_uncommittable() {
        let project = conflicted_project(false);
        run_git(&project.0, ["merge", "--abort"]).unwrap();
        run_git(&project.0, ["cherry-pick", "incoming"]).unwrap_err();
        assert_eq!(changes_row(&project, "main.tex", false, |model, change| model.git_resolve_conflict(change, true, None)), None);
        assert!(project.0.join(".git/CHERRY_PICK_HEAD").exists());
        assert!(!listed_status(&project).has_committable_changes());
    }

    #[test]
    fn accepting_the_side_that_deleted_the_file_stages_the_deletion() {
        for (ours, left) in [(false, "D  main.tex\n"), (true, "")] {
            let project = conflicted_project(true);
            let accept: fn(&mut WorkspaceModel, &GitChange) =
                if ours { |model, change| model.git_resolve_conflict(change, true, None) } else { |model, change| model.git_resolve_conflict(change, false, None) };
            assert_eq!(changes_row(&project, "main.tex", false, accept), None);
            assert_eq!(run_git(&project.0, ["status", "--porcelain"]).unwrap(), left);
            assert_eq!(project.0.join("main.tex").exists(), ours);
        }
    }

    #[test]
    fn a_conflict_that_cannot_be_read_or_is_gone_removes_nothing() {
        let project = conflicted_project(true);
        let (status, change) = listed_row(&project, "main.tex", false);
        let guard = git_core::row_guard(&change, &status);
        let steps = |root: &Path| conflict_steps(&GitRunner::Local, root.to_str().unwrap(), &guard, "main.tex", false);
        assert_eq!(steps(&project.0).unwrap()[0][0], "rm");
        let elsewhere = TestProject::new();
        assert!(steps(&elsewhere.0).is_err(), "a failed read is an error");
        run_git(&project.0, ["add", "main.tex"]).unwrap();
        assert_eq!(steps(&project.0).unwrap_err(), guard.changed_message());
        assert!(act_on_row(&project, (status, change), |model, change| model.git_resolve_conflict(change, false, None)).is_some());
        assert_eq!(std::fs::read_to_string(project.0.join("main.tex")).unwrap(), "ours\n");
    }

    #[test]
    fn a_tracked_file_in_an_ignored_folder_stages_and_resolves_without_an_error() {
        let project = TestProject::new();
        project.init();
        let kept = project.0.join("build/kept.tex");
        std::fs::create_dir(project.0.join("build")).unwrap();
        std::fs::write(project.0.join(".gitignore"), "build/\n").unwrap();
        std::fs::write(&kept, "base\n").unwrap();
        run_git(&project.0, ["add", "-f", "build/kept.tex"]).unwrap();
        project.commit("base");
        run_git(&project.0, ["switch", "-qc", "incoming"]).unwrap();
        std::fs::write(&kept, "theirs\n").unwrap();
        run_git(&project.0, ["commit", "-qam", "incoming"]).unwrap();
        run_git(&project.0, ["switch", "-q", "main"]).unwrap();
        std::fs::write(&kept, "ours\n").unwrap();
        assert_eq!(changes_row(&project, "build/kept.tex", false, |model, change| model.git_stage(change)), None);
        run_git(&project.0, ["commit", "-qm", "ours"]).unwrap();
        run_git(&project.0, ["merge", "incoming"]).unwrap_err();
        assert_eq!(changes_row(&project, "build/kept.tex", false, |model, change| model.git_resolve_conflict(change, false, None)), None);
        assert_eq!(run_git(&project.0, ["show", ":build/kept.tex"]).unwrap(), "theirs\n");
        // A new file still takes the plain add.
        std::fs::write(project.0.join("new.tex"), "new\n").unwrap();
        assert_eq!(changes_row(&project, "new.tex", false, |model, change| model.git_stage(change)), None);
        assert_eq!(run_git(&project.0, ["status", "--porcelain"]).unwrap(), "M  build/kept.tex\nA  new.tex\n");
    }

    #[test]
    fn discard_refuses_a_nested_repository_and_says_why() {
        let project = TestProject::new();
        project.init();
        std::fs::write(project.0.join("main.tex"), "a\n").unwrap();
        project.commit("base");
        // One repository is the row itself, one lies deeper in an untracked folder.
        for nested in ["lib", "outer/inner"] {
            let nested = project.0.join(nested);
            std::fs::create_dir_all(&nested).unwrap();
            run_git(&nested, ["init", "-q"]).unwrap();
            std::fs::write(nested.join("x.tex"), "x\n").unwrap();
        }
        std::fs::write(project.0.join("outer/loose.tex"), "loose\n").unwrap();
        let confirmed: fn(&mut WorkspaceModel, &GitChange) = |model, change| {
            let snapshot = model.git_row_snapshot(change).unwrap()();
            model.git_discard_confirmed(change, Some(snapshot));
        };
        for (row, nested) in [("lib/", "'lib/'"), ("outer/", "'outer/inner/'")] {
            for discard in [confirmed, |model: &mut WorkspaceModel, change: &GitChange| model.git_discard(change)] {
                let error = changes_row(&project, row, false, discard).unwrap();
                assert!(error.contains(nested) && error.contains("separate Git repository"), "{error}");
            }
        }
        assert!(project.0.join("lib/x.tex").exists() && project.0.join("lib/.git").exists());
        assert!(project.0.join("outer/loose.tex").exists() && project.0.join("outer/inner/x.tex").exists());
        // Without a repository inside, the folder still goes.
        std::fs::remove_dir_all(project.0.join("outer/inner")).unwrap();
        assert_eq!(changes_row(&project, "outer/", false, confirmed), None);
        assert!(!project.0.join("outer").exists());
    }

    #[cfg(unix)]
    #[test]
    fn device_rows_find_a_nested_repository_and_a_deleted_side() {
        let project = conflicted_project(true);
        let nested = project.0.join("lib");
        std::fs::create_dir(&nested).unwrap();
        run_git(&nested, ["init", "-q"]).unwrap();
        let (remote, _mirror, _calls) = local_shell_remote(&project.0, "");
        let root = project.0.to_str().unwrap();
        let (status, lib) = listed_row(&project, "lib/", false);
        let guard = git_core::row_guard(&lib, &status);
        let refusal = nested_repository_refusal(&remote, root, &git_core::discard_steps(&lib), Some(&guard));
        assert!(refusal.unwrap().contains("separate Git repository"));
        let (status, change) = listed_row(&project, "main.tex", false);
        let guard = git_core::row_guard(&change, &status);
        for step in conflict_steps(&remote, root, &guard, "main.tex", false).unwrap() {
            remote.run(root, &step).unwrap();
        }
        assert_eq!(run_git(&project.0, ["status", "--porcelain"]).unwrap(), "D  main.tex\n?? lib/\n");
        let _ = std::fs::remove_dir_all(project.0.with_extension("store"));
    }

    #[test]
    fn discard_of_a_staged_row_keeps_an_edit_that_is_not_staged() {
        let project = TestProject::new();
        project.init();
        run_git(&project.0, ["config", "core.autocrlf", "false"]).unwrap();
        let text = "one\ntwo\nthree\nfour\nfive\n";
        for name in ["main.tex", "paper.tex"] {
            std::fs::write(project.0.join(name), format!("{name}\n{text}")).unwrap();
        }
        project.commit("base");
        std::fs::write(project.0.join("main.tex"), "staged\n").unwrap();
        std::fs::write(project.0.join("new.tex"), "staged\n").unwrap();
        run_git(&project.0, ["mv", "paper.tex", "renamed.tex"]).unwrap();
        run_git(&project.0, ["add", "--all"]).unwrap();
        let names = ["main.tex", "new.tex", "renamed.tex"];
        for name in names {
            std::fs::write(project.0.join(name), "not staged\n").unwrap();
        }
        let listed = names.map(|name| listed_row(&project, name, true));
        let before = run_git(&project.0, ["status", "--porcelain"]).unwrap();
        for name in names {
            let error = changes_row(&project, name, true, |model, change| model.git_discard(change)).unwrap();
            assert_eq!(error, format!("'{name}' also has unstaged edits. Stage or discard them first, then try again."));
            assert_eq!(std::fs::read_to_string(project.0.join(name)).unwrap(), "not staged\n");
        }
        assert_eq!(run_git(&project.0, ["status", "--porcelain"]).unwrap(), before);
        // A file deleted after the list was shown holds nothing.
        for (name, row) in names.into_iter().zip(listed) {
            std::fs::remove_file(project.0.join(name)).unwrap();
            assert_eq!(act_on_row(&project, row, |model, change| model.git_discard(change)), None, "{name}");
        }
        assert_eq!(run_git(&project.0, ["status", "--porcelain"]).unwrap(), "");
        assert_eq!(std::fs::read_to_string(project.0.join("paper.tex")).unwrap(), format!("paper.tex\n{text}"));
    }

    /// The old name of a staged rename may be in use again.
    #[test]
    fn discard_of_a_staged_rename_keeps_a_new_file_at_the_old_name() {
        let project = TestProject::new();
        project.init();
        std::fs::write(project.0.join("paper.tex"), "one\ntwo\nthree\n").unwrap();
        project.commit("base");
        run_git(&project.0, ["mv", "paper.tex", "renamed.tex"]).unwrap();
        std::fs::write(project.0.join("paper.tex"), "another text\n").unwrap();
        assert!(changes_row(&project, "renamed.tex", true, |model, change| model.git_discard(change)).is_some());
        assert_eq!(std::fs::read_to_string(project.0.join("paper.tex")).unwrap(), "another text\n");
        assert!(project.0.join("renamed.tex").exists());
        assert_eq!(run_git(&project.0, ["status", "--porcelain"]).unwrap(), "R  paper.tex -> renamed.tex\n?? paper.tex\n");
    }

    /// A repository to use as a submodule, and its commits `base`, `ours` and
    /// `theirs`. The last two both follow `base`.
    fn submodule_source() -> (TestProject, [String; 3]) {
        let source = TestProject::new();
        source.init();
        let commits = ["base", "ours", "theirs"].map(|name| {
            if name == "theirs" {
                run_git(&source.0, ["checkout", "-q", "-b", "other", "HEAD~1"]).unwrap();
            }
            std::fs::write(source.0.join("one.tex"), format!("{name}\n")).unwrap();
            source.commit(name)
        });
        (source, commits)
    }

    fn add_submodule(project: &TestProject, source: &TestProject, path: &str) {
        let url = source.0.to_str().unwrap().replace('\\', "/");
        run_git(&project.0, ["-c", "protocol.file.allow=always", "submodule", "--quiet", "add", &url, path]).unwrap();
    }

    #[test]
    fn discard_of_a_new_submodule_keeps_work_inside_its_folder() {
        let (source, commits) = submodule_source();
        let discard: fn(&mut WorkspaceModel, &GitChange) = |model, change| model.git_discard(change);
        let path = if cfg!(windows) { "참고 lib, a" } else { "참고 lib, \"a\"" };
        let project = TestProject::new();
        project.init();
        std::fs::write(project.0.join("main.tex"), "base\n").unwrap();
        project.commit("base");
        add_submodule(&project, &source, path);
        let folder = project.0.join(path);
        let refused = |kept: &str| {
            let error = changes_row(&project, path, true, discard).unwrap();
            assert!(error.contains("holds work that would be lost"), "{error}");
            assert!(folder.join(kept).exists());
            assert!(run_git(&project.0, ["ls-files", "--stage"]).unwrap().contains("160000"));
        };
        // An edit, and a new file whether or not the settings show those.
        std::fs::write(folder.join("one.tex"), "work\n").unwrap();
        refused("one.tex");
        assert_eq!(std::fs::read_to_string(folder.join("one.tex")).unwrap(), "work\n");
        run_git(&folder, ["checkout", "-q", "--", "one.tex"]).unwrap();
        std::fs::write(folder.join("new.tex"), "work\n").unwrap();
        refused("new.tex");
        run_git(&folder, ["config", "status.showUntrackedFiles", "no"]).unwrap();
        refused("new.tex");
        std::fs::remove_file(folder.join("new.tex")).unwrap();
        // Another commit checked out there can be staged, so the row says so.
        run_git(&folder, ["checkout", "-q", &commits[0]]).unwrap();
        let error = changes_row(&project, path, true, discard).unwrap();
        assert!(error.contains("Stage or discard them first"), "{error}");
        assert_eq!(changes_row(&project, path, false, |model, change| model.git_stage(change)), None);
        // Without its repository the folder holds plain files, which status does not list.
        let link = std::fs::read(folder.join(".git")).unwrap();
        std::fs::remove_file(folder.join(".git")).unwrap();
        refused("one.tex");
        std::fs::write(folder.join(".git"), link).unwrap();
        assert_eq!(changes_row(&project, path, true, discard), None);
        assert!(!folder.exists());
        // An empty folder holds nothing.
        run_git(&project.0, ["update-index", "--add", "--cacheinfo", &format!("160000,{},{path}", commits[0])]).unwrap();
        std::fs::create_dir(&folder).unwrap();
        assert_eq!(changes_row(&project, path, true, discard), None);
    }

    #[test]
    fn discard_of_a_new_submodule_commit_leaves_the_edits_inside_alone() {
        let (source, commits) = submodule_source();
        let discard: fn(&mut WorkspaceModel, &GitChange) = |model, change| model.git_discard(change);
        let project = TestProject::new();
        project.init();
        add_submodule(&project, &source, "sm");
        project.commit("base");
        let folder = project.0.join("sm");
        run_git(&folder, ["checkout", "-q", &commits[0]]).unwrap();
        run_git(&project.0, ["add", "sm"]).unwrap();
        std::fs::write(folder.join("one.tex"), "work\n").unwrap();
        let recorded = || run_git(&project.0, ["rev-parse", ":sm"]).unwrap();
        // This setting makes a plain checkout write over the folder too.
        run_git(&project.0, ["config", "submodule.recurse", "true"]).unwrap();
        assert_eq!(changes_row(&project, "sm", true, discard), None);
        assert_eq!(recorded().trim(), commits[2]);
        assert_eq!(std::fs::read_to_string(folder.join("one.tex")).unwrap(), "work\n");
    }

    /// Runs Accept on the conflict at `path`: the error, and the submodule that
    /// the notice names.
    fn accept(project: &TestProject, path: &str, ours: bool) -> (Option<String>, Option<String>) {
        let (status, change) = listed_row(project, path, false);
        let (tx, rx) = std::sync::mpsc::channel();
        let mut model = WorkspaceModel::new();
        model.set_event_sink(tx);
        // The panel serves a project in a folder of the repository as well.
        model.project_url = Some(project.0.join("chapters"));
        model.git_status = Some(status);
        model.git_resolve_conflict(&change, ours, None);
        let mut notice = None;
        loop {
            match rx.recv_timeout(Duration::from_secs(10)).unwrap() {
                WorkspaceMessage::GitSubmoduleChosen(path) => notice = Some(path),
                WorkspaceMessage::GitOpFinished { error, .. } => return (error, notice),
                other => panic!("expected GitOpFinished, got {other:?}"),
            }
        }
    }

    /// A merge (or with `rebase` a rebase of `main`) in which both sides record
    /// another commit of the submodule at `path`; its folder is at `base`.
    /// `None` deletes it on that side.
    fn submodule_conflict(source: &TestProject, path: &str, [base, ours, theirs]: [Option<&String>; 3], rebase: bool) -> TestProject {
        let project = TestProject::new();
        project.init();
        std::fs::create_dir(project.0.join("chapters")).unwrap();
        std::fs::write(project.0.join("chapters/one.tex"), "one\n").unwrap();
        add_submodule(&project, source, path);
        let record = |commit: Option<&String>, message: &str| {
            match commit {
                Some(commit) => run_git(&project.0, ["update-index", "--cacheinfo", &format!("160000,{commit},{path}")]).unwrap(),
                None => run_git(&project.0, ["update-index", "--force-remove", "--", path]).unwrap(),
            };
            run_git(&project.0, ["commit", "-qm", message]).unwrap();
        };
        run_git(&project.0.join(path), ["checkout", "-q", base.unwrap()]).unwrap();
        record(base, "base");
        run_git(&project.0, ["branch", "incoming"]).unwrap();
        record(ours, "ours");
        run_git(&project.0, ["symbolic-ref", "HEAD", "refs/heads/incoming"]).unwrap();
        run_git(&project.0, ["reset", "-q"]).unwrap();
        record(theirs, "theirs");
        run_git(&project.0, ["symbolic-ref", "HEAD", "refs/heads/main"]).unwrap();
        run_git(&project.0, ["reset", "-q"]).unwrap();
        // The folder waits for `git submodule update`; a rebase wants it ignored.
        run_git(&project.0, ["config", "diff.ignoreSubmodules", "all"]).unwrap();
        run_git(&project.0, if rebase { ["rebase", "incoming"] } else { ["merge", "incoming"] }).unwrap_err();
        run_git(&project.0, ["config", "--unset", "diff.ignoreSubmodules"]).unwrap();
        project
    }

    #[test]
    fn accept_records_the_chosen_commit_of_a_submodule_and_keeps_its_folder() {
        let (source, [base, ours, theirs]) = submodule_source();
        let versions = [Some(&base), Some(&ours), Some(&theirs)];
        for path in ["sm", "lib/참고, [a] b"] {
            // A rebase replays `main` on `incoming`: its "ours" is stage 2 there too.
            for (accept_ours, rebase, chosen) in [(true, false, &ours), (false, false, &theirs), (true, true, &theirs), (false, true, &ours)] {
                let project = submodule_conflict(&source, path, versions, rebase);
                let folder = project.0.join(path);
                std::fs::write(folder.join("one.tex"), "work\n").unwrap();
                assert_eq!(accept(&project, path, accept_ours), (None, Some(path.to_string())), "{path} {rebase}");
                let entry = run_git(&project.0, ["ls-files", "--stage", "-z", "--", &git_core::literal_pathspec(path)]).unwrap();
                assert_eq!(entry, format!("160000 {chosen} 0\t{path}\0"));
                assert_eq!(run_git(&folder, ["rev-parse", "HEAD"]).unwrap().trim(), base);
                assert_eq!(std::fs::read_to_string(folder.join("one.tex")).unwrap(), "work\n");
            }
        }
    }

    #[test]
    fn accepting_the_side_that_deleted_a_submodule_keeps_its_folder() {
        let (source, [base, ours, _]) = submodule_source();
        for path in ["sm", "lib/참고, [a] b"] {
            for (versions, accept_ours) in [([Some(&base), None, Some(&ours)], true), ([Some(&base), Some(&ours), None], false)] {
                for rebase in [false, true] {
                    let project = submodule_conflict(&source, path, versions, rebase);
                    let folder = project.0.join(path);
                    let exclude = run_git(&folder, ["rev-parse", "--git-path", "info/exclude"]).unwrap();
                    std::fs::write(folder.join(exclude.trim()), "ignored.tex\n").unwrap();
                    for file in ["one.tex", "new.tex", "ignored.tex"] {
                        std::fs::write(folder.join(file), "work\n").unwrap();
                    }
                    // A rebase replays `main` on `incoming`, so the sides change places.
                    let case = format!("{path}, ours {accept_ours}, rebase {rebase}");
                    assert_eq!(accept(&project, path, accept_ours != rebase), (None, None), "{case}");
                    let entry = run_git(&project.0, ["ls-files", "--stage", "--", &git_core::literal_pathspec(path)]).unwrap();
                    assert_eq!(entry, "", "{case}");
                    for file in ["one.tex", "new.tex", "ignored.tex"] {
                        assert_eq!(std::fs::read_to_string(folder.join(file)).unwrap(), "work\n", "{case}: {file}");
                    }
                    assert_eq!(run_git(&folder, ["rev-parse", "HEAD"]).unwrap().trim(), base, "{case}");
                }
            }
        }
    }

    /// `merge -s resolve` leaves a file and a submodule at one name.
    #[test]
    fn accepting_a_file_keeps_work_in_the_submodule_folder_at_its_name() {
        let (source, [_, _, commit]) = submodule_source();
        let project = TestProject::new();
        project.init();
        run_git(&project.0, ["config", "core.autocrlf", "false"]).unwrap();
        add_submodule(&project, &source, "sm");
        project.commit("base");
        std::fs::write(project.0.join("file.tex"), "a file\n").unwrap();
        let blob = run_git(&project.0, ["hash-object", "-w", "file.tex"]).unwrap();
        // Both stages by hand, as an index has them after that merge.
        let conflict = || {
            run_git(&project.0, ["update-index", "--force-remove", "--", "sm"]).unwrap();
            let entries = format!("160000 {commit} 2\tsm\n100644 {} 3\tsm\n", blob.trim());
            let mut child = local_git_command(&project.0, &["update-index", "--index-info"].map(String::from));
            let mut child = child.stdin(Stdio::piped()).spawn().unwrap();
            std::io::Write::write_all(&mut child.stdin.take().unwrap(), entries.as_bytes()).unwrap();
            assert!(child.wait().unwrap().success());
        };
        conflict();
        let new = project.0.join("sm/new.tex");
        std::fs::write(&new, "work\n").unwrap();
        let (error, _) = accept(&project, "sm", false);
        assert!(error.unwrap().contains("holds work that would be lost") && new.exists());
        assert_eq!(accept(&project, "sm", true), (None, Some("sm".into())));
        assert!(new.exists());
        conflict();
        std::fs::remove_file(&new).unwrap();
        assert_eq!(accept(&project, "sm", false), (None, None));
        assert_eq!(std::fs::read_to_string(project.0.join("sm")).unwrap(), "a file\n");
    }

    #[cfg(unix)]
    #[test]
    fn device_rows_keep_work_inside_a_submodule() {
        let (source, [base, ours, theirs]) = submodule_source();
        let path = "lib, \"참고\" $a";
        let project = submodule_conflict(&source, path, [Some(&base), Some(&ours), Some(&theirs)], false);
        add_submodule(&project, &source, "new one");
        let (remote, _mirror, _calls) = local_shell_remote(&project.0, "");
        let root = project.0.to_str().unwrap();
        let (status, change) = listed_row(&project, "new one", true);
        let refusal = || guard_refusal(&remote, root, Some(&git_core::row_guard(&change, &status)));
        assert_eq!(refusal(), None);
        std::fs::write(project.0.join("new one/new.tex"), "work\n").unwrap();
        run_git(&project.0.join("new one"), ["config", "status.showUntrackedFiles", "no"]).unwrap();
        assert!(refusal().unwrap().contains("holds work that would be lost"));
        let (status, change) = listed_row(&project, path, false);
        for step in conflict_steps(&remote, root, &git_core::row_guard(&change, &status), path, false).unwrap() {
            remote.run(root, &step).unwrap();
        }
        assert!(run_git(&project.0, ["ls-files", "--stage", "-z"]).unwrap().contains(&format!("160000 {theirs} 0\t{path}\0")));
        let _ = std::fs::remove_dir_all(project.0.with_extension("store"));
    }

    #[test]
    fn a_renamed_file_opened_from_the_history_shows_its_change() {
        let project = TestProject::new();
        project.init();
        std::fs::write(project.0.join("chapter"), "l1\nl2\nl3\nl4\nl5\n").unwrap();
        project.commit("add");
        // The old name comes back as a folder, which its pathspec also selects.
        run_git(&project.0, ["mv", "chapter", "new.tex"]).unwrap();
        std::fs::write(project.0.join("new.tex"), "l1\nl2\nl3\nl4\nl5\nl6\n").unwrap();
        std::fs::create_dir(project.0.join("chapter")).unwrap();
        std::fs::write(project.0.join("chapter/other.tex"), "one\ntwo\n").unwrap();
        let hash = project.commit("rename");
        let files = git_core::parse_commit_files(&run_git(&project.0, git_core::commit_files_args(&hash)).unwrap());
        let file = files.into_iter().find(|file| file.path == "new.tex").unwrap();
        let content = collect_commit_diff(
            &GitRunner::Local, project.0.to_str().unwrap(), &context(&project.0), &Mutex::new(GitCache::default()),
            &hash, Some(file.clone()), &build_core::CancellationToken::new(),
        ).unwrap();
        assert_eq!((content.sections.len(), &content.sections[0].file), (1, &file));
        assert_eq!(content.stats, [(1, 0)]);
    }

    #[test]
    fn the_history_returns_after_a_failed_local_refresh() {
        let project = TestProject::new();
        project.init();
        std::fs::write(project.0.join("main.tex"), "a\n").unwrap();
        project.commit("first");
        let cache = Mutex::new(GitCache::default());
        let context = context(&project.0);
        let mut model = WorkspaceModel::new();
        let mut poll = || {
            let result = collect_git(&project.0, &GitRunner::Local, &context, &cache);
            model.apply_git_refreshed(&result);
            (model.git_commits.len(), model.git_branches.clone())
        };
        let before = poll();
        assert_eq!(before, (1, vec!["main".to_string()]));
        let config = project.0.join(".git/config");
        let saved = std::fs::read(&config).unwrap();
        std::fs::write(&config, b"[broken\n").unwrap();
        assert_eq!(poll(), (0, vec![]));
        // A superseded request may not touch what a newer one recorded.
        let refs = || cache.lock().unwrap().refs.clone();
        cache.lock().unwrap().refs = Some("newer".into());
        cache.lock().unwrap().min_valid_request = 5;
        assert!(collect_git_for_request(&project.0, &GitRunner::Local, &context, &cache, 4).is_err());
        assert_eq!(refs().as_deref(), Some("newer"));
        assert!(collect_git_for_request(&project.0, &GitRunner::Local, &context, &cache, 5).is_err());
        assert_eq!(refs(), None);
        std::fs::write(&config, saved).unwrap();
        assert_eq!([poll(), poll()], [before.clone(), before]);
    }

    /// The pane keeps its history while the device is away, so the refresh
    /// after that has nothing to send again.
    #[cfg(unix)]
    #[test]
    fn a_device_error_keeps_the_known_history() {
        let project = TestProject::new();
        project.init();
        std::fs::write(project.0.join("main.tex"), "a\n").unwrap();
        project.commit("first");
        let (remote, mirror, _calls) = local_shell_remote(&project.0, "");
        let cache = Mutex::new(GitCache::default());
        let context = context(&mirror.root());
        assert!(collect_git(&mirror.root(), &remote, &context, &cache).unwrap().unwrap().commits.is_some());
        let away = project.0.with_extension("away");
        std::fs::rename(&project.0, &away).unwrap();
        let failed = collect_git(&mirror.root(), &remote, &context, &cache);
        std::fs::rename(&away, &project.0).unwrap();
        assert!(failed.is_err());
        let back = collect_git(&mirror.root(), &remote, &context, &cache).unwrap().unwrap();
        assert!(back.commits.is_none() && back.branches.is_none());
        let _ = std::fs::remove_dir_all(project.0.with_extension("store"));
    }

    /// R22D-07: Discard must refuse when a parent directory of a staged row
    /// was replaced by a regular file or symlink, while still allowing a
    /// missing parent directory or a normal directory holding other files.
    #[test]
    fn r22d07_discard_keeps_file_or_symlink_replacing_parent_directory() {
        let project = TestProject::new();
        project.init();
        run_git(&project.0, ["config", "core.autocrlf", "false"]).unwrap();
        std::fs::create_dir_all(project.0.join("notes")).unwrap();
        std::fs::create_dir_all(project.0.join("a/b")).unwrap();
        std::fs::write(project.0.join("notes/a.tex"), "one\n").unwrap();
        std::fs::write(project.0.join("a/b/c.tex"), "one\n").unwrap();
        project.commit("base");

        std::fs::write(project.0.join("notes/a.tex"), "one\ntwo\n").unwrap();
        std::fs::write(project.0.join("a/b/c.tex"), "one\ntwo\n").unwrap();
        run_git(&project.0, ["add", "-A"]).unwrap();

        let confirmed: fn(&mut WorkspaceModel, &GitChange) = |model, change| {
            let snapshot = model.git_row_snapshot(change).unwrap()();
            model.git_discard_confirmed(change, Some(snapshot));
        };

        // 1. Replace `notes/` with an untracked file `notes`: refused, file kept.
        std::fs::remove_dir_all(project.0.join("notes")).unwrap();
        std::fs::write(project.0.join("notes"), "MY EDIT\n").unwrap();
        for discard in [WorkspaceModel::git_discard, confirmed] {
            let err = changes_row(&project, "notes/a.tex", true, discard).unwrap();
            assert!(err.contains("'notes' is in its place"), "{err}");
            assert_eq!(std::fs::read_to_string(project.0.join("notes")).unwrap(), "MY EDIT\n");
        }

        // 2. Ignored file at `notes`: still refused, file kept.
        std::fs::write(project.0.join(".gitignore"), "notes\n").unwrap();
        let err = changes_row(&project, "notes/a.tex", true, confirmed).unwrap();
        assert!(err.contains("'notes' is in its place"), "{err}");
        assert_eq!(std::fs::read_to_string(project.0.join("notes")).unwrap(), "MY EDIT\n");
        std::fs::remove_file(project.0.join(".gitignore")).unwrap();

        // 3. Symlinks at `notes` (to file, broken, and to directory) + remote SSH runner.
        #[cfg(unix)]
        {
            std::fs::remove_file(project.0.join("notes")).unwrap();
            std::fs::create_dir_all(project.0.join("realdir")).unwrap();
            std::fs::write(project.0.join("realdir/a.tex"), "REALDIR\n").unwrap();
            for target in ["realdir/a.tex", "missing-target", "realdir"] {
                let _ = std::fs::remove_file(project.0.join("notes"));
                std::os::unix::fs::symlink(target, project.0.join("notes")).unwrap();
                let err = changes_row(&project, "notes/a.tex", true, confirmed).unwrap();
                assert!(err.contains("'notes' is in its place"), "{target}: {err}");
                assert!(std::fs::symlink_metadata(project.0.join("notes")).unwrap().file_type().is_symlink());
                assert_eq!(std::fs::read_to_string(project.0.join("realdir/a.tex")).unwrap(), "REALDIR\n");
            }
            let (remote, _mirror, _calls) = local_shell_remote(&project.0, "");
            let (status, row) = listed_row(&project, "notes/a.tex", true);
            let guard = git_core::row_guard(&row, &status);
            let remote_err = guard_refusal(&remote, project.0.to_str().unwrap(), Some(&guard)).unwrap();
            assert!(remote_err.contains("'notes' is in its place"), "{remote_err}");
            std::fs::remove_file(project.0.join("notes")).unwrap();
            assert_eq!(guard_refusal(&remote, project.0.to_str().unwrap(), Some(&guard)), None);
            let _ = std::fs::remove_dir_all(project.0.with_extension("store"));
            std::fs::remove_dir_all(project.0.join("realdir")).unwrap();
        }
        #[cfg(not(unix))]
        std::fs::remove_file(project.0.join("notes")).unwrap();

        // 4. Guardrail: missing parent directory `notes/` is still allowed and recreated.
        assert_eq!(changes_row(&project, "notes/a.tex", true, confirmed), None);
        assert_eq!(std::fs::read_to_string(project.0.join("notes/a.tex")).unwrap(), "one\n");

        // 5. Guardrail: real parent directory with other untracked files is allowed.
        std::fs::write(project.0.join("notes/a.tex"), "one\nthree\n").unwrap();
        run_git(&project.0, ["add", "notes/a.tex"]).unwrap();
        std::fs::write(project.0.join("notes/other.tex"), "keep me\n").unwrap();
        assert_eq!(changes_row(&project, "notes/a.tex", true, confirmed), None);
        assert_eq!(std::fs::read_to_string(project.0.join("notes/a.tex")).unwrap(), "one\n");
        assert_eq!(std::fs::read_to_string(project.0.join("notes/other.tex")).unwrap(), "keep me\n");

        // 6. Nested parent `a/b` replaced by a file blocks discarding `a/b/c.tex`.
        std::fs::remove_dir_all(project.0.join("a/b")).unwrap();
        std::fs::write(project.0.join("a/b"), "MY B\n").unwrap();
        let err = changes_row(&project, "a/b/c.tex", true, confirmed).unwrap();
        assert!(err.contains("'a/b' is in its place"), "{err}");
        assert_eq!(std::fs::read_to_string(project.0.join("a/b")).unwrap(), "MY B\n");
        std::fs::remove_file(project.0.join("a/b")).unwrap();
        assert_eq!(changes_row(&project, "a/b/c.tex", true, confirmed), None);

        // 7. Staged rename `notes/a.tex -> moved/b.tex` with file at `notes` is refused.
        std::fs::create_dir_all(project.0.join("moved")).unwrap();
        run_git(&project.0, ["mv", "notes/a.tex", "moved/b.tex"]).unwrap();
        let _ = std::fs::remove_dir_all(project.0.join("notes"));
        std::fs::write(project.0.join("notes"), "MY RENAMED NOTES\n").unwrap();
        let err = changes_row(&project, "moved/b.tex", true, confirmed).unwrap();
        assert!(err.contains("'notes/a.tex': 'notes' is in its place"), "{err}");
        assert_eq!(std::fs::read_to_string(project.0.join("notes")).unwrap(), "MY RENAMED NOTES\n");
    }

    /// R22D-02 nested-submodule regression: discarding a staged file-to-submodule
    /// type change must refuse when a nested submodule (`lib/inner`) holds an
    /// untracked draft hidden by `status.showUntrackedFiles=no`, preserving both
    /// the draft bytes and the staged `lib` row, while still allowing genuinely
    /// clean replacements and non-recursive recorded-commit resets.
    #[test]
    fn r22d02_discard_preserves_hidden_untracked_file_in_nested_submodule() {
        let leaf = TestProject::new();
        leaf.init();
        run_git(&leaf.0, ["config", "core.autocrlf", "false"]).unwrap();
        std::fs::write(leaf.0.join("main.tex"), "seed\n").unwrap();
        leaf.commit("seed");

        let middle = TestProject::new();
        middle.init();
        run_git(&middle.0, ["config", "core.autocrlf", "false"]).unwrap();
        std::fs::write(middle.0.join("main.tex"), "seed\n").unwrap();
        middle.commit("seed");
        add_submodule(&middle, &leaf, "inner");
        middle.commit("nested");
        let middle_v1 = run_git(&middle.0, ["rev-parse", "HEAD"]).unwrap().trim().to_string();
        std::fs::write(middle.0.join("main.tex"), "seed two\n").unwrap();
        middle.commit("second");

        let paper = TestProject::new();
        paper.init();
        run_git(&paper.0, ["config", "core.autocrlf", "false"]).unwrap();
        std::fs::write(paper.0.join("main.tex"), "seed\n").unwrap();
        std::fs::write(paper.0.join("lib"), "plain\n").unwrap();
        paper.commit("plain");

        run_git(&paper.0, ["rm", "-q", "lib"]).unwrap();
        add_submodule(&paper, &middle, "lib");
        run_git(&paper.0, ["-c", "protocol.file.allow=always", "submodule", "update", "--init", "--recursive"]).unwrap();
        let inner = paper.0.join("lib").join("inner");
        run_git(&inner, ["config", "status.showUntrackedFiles", "no"]).unwrap();

        let draft = inner.join("draft.tex");
        std::fs::write(&draft, "MY EDIT\n").unwrap();

        let confirmed: fn(&mut WorkspaceModel, &GitChange) = |model, change| {
            let snapshot = model.git_row_snapshot(change).unwrap()();
            model.git_discard_confirmed(change, Some(snapshot));
        };

        // Trigger: staged file-to-submodule type change with hidden nested draft must refuse.
        let err = changes_row(&paper, "lib", true, confirmed).unwrap();
        assert!(err.contains("holds work that would be lost"), "{err}");
        assert_eq!(std::fs::read_to_string(&draft).unwrap(), "MY EDIT\n");
        let (status, row) = listed_row(&paper, "lib", true);
        assert_eq!(row.kind, GitChangeKind::TypeChanged);
        assert!(status.staged.iter().any(|c| c.path == "lib"));

        // Control 1: genuinely clean nested submodule type change can be discarded to restore file `lib`.
        std::fs::remove_file(&draft).unwrap();
        assert_eq!(changes_row(&paper, "lib", true, confirmed), None);
        assert!(paper.0.join("lib").is_file());
        assert_eq!(std::fs::read_to_string(paper.0.join("lib")).unwrap(), "plain\n");

        // Control 2: recorded-commit reset of a committed submodule with `submodule.recurse=true`
        // and a hidden nested draft resets the gitlink without touching the nested draft.
        add_submodule(&paper, &middle, "sub");
        run_git(&paper.0, ["-c", "protocol.file.allow=always", "submodule", "update", "--init", "--recursive"]).unwrap();
        run_git(&paper.0.join("sub"), ["checkout", "-q", &middle_v1]).unwrap();
        paper.commit("add sub at v1");
        run_git(&paper.0.join("sub"), ["checkout", "-q", "-"]).unwrap();
        run_git(&paper.0, ["add", "sub"]).unwrap();
        run_git(&paper.0, ["config", "submodule.recurse", "true"]).unwrap();
        let sub_inner = paper.0.join("sub").join("inner");
        run_git(&sub_inner, ["config", "status.showUntrackedFiles", "no"]).unwrap();
        let sub_draft = sub_inner.join("draft.tex");
        std::fs::write(&sub_draft, "MY EDIT\n").unwrap();

        assert_eq!(changes_row(&paper, "sub", true, confirmed), None);
        assert_eq!(std::fs::read_to_string(&sub_draft).unwrap(), "MY EDIT\n");
        let stage = run_git(&paper.0, ["ls-files", "--stage", "--", "sub"]).unwrap();
        assert!(stage.contains(&format!("160000 {middle_v1} 0\tsub")), "{stage}");
    }

    /// Creates a nested Git repository with a commit (`paper.tex`) and an
    /// untracked file (`untracked.tex`) at `dir`.
    fn init_nested_repo(dir: &Path) {
        std::fs::create_dir_all(dir).unwrap();
        run_git(dir, ["init", "-q"]).unwrap();
        run_git(dir, ["config", "user.email", "test@example.com"]).unwrap();
        run_git(dir, ["config", "user.name", "Test"]).unwrap();
        std::fs::write(dir.join("paper.tex"), "PRECIOUS NESTED REPO WORK\n").unwrap();
        run_git(dir, ["add", "paper.tex"]).unwrap();
        run_git(dir, ["commit", "-q", "-m", "nested commit"]).unwrap();
        std::fs::write(dir.join("untracked.tex"), "UNTRACKED WORK\n").unwrap();
    }

    /// R26D-01: Accepting Ours/Theirs on a conflicted file replaced on disk by
    /// a non-empty real directory (or nested Git repository) must refuse before
    /// `git checkout`, preserving `.git` and files, while empty directories,
    /// missing files, symlinks, and edited regular files keep working cleanly.
    #[test]
    fn r26d01_conflict_resolve_refuses_non_empty_dir_and_preserves_controls() {
        // 1. Conflicted file replaced by a nested Git repo -> refused (both Ours and Theirs).
        for ours in [true, false] {
            let project = conflicted_project(false);
            let target = project.0.join("main.tex");
            std::fs::remove_file(&target).unwrap();
            init_nested_repo(&target);

            let (tx, rx) = std::sync::mpsc::channel();
            let mut model = WorkspaceModel::new();
            model.set_event_sink(tx);
            model.project_url = Some(project.0.clone());
            let (status, change) = listed_row(&project, "main.tex", false);
            model.git_status = Some(status);
            model.git_resolve_conflict(&change, ours, None);
            let msg = rx.recv_timeout(Duration::from_secs(10)).unwrap();
            match msg {
                WorkspaceMessage::GitOpFinished { error: Some(err), .. } => {
                    assert!(err.contains("folder that is not empty"), "ours={ours}: {err}");
                }
                other => panic!("expected refusal GitOpFinished for ours={ours}, got {other:?}"),
            }
            assert!(target.join(".git").is_dir(), "nested .git must survive");
            assert_eq!(
                std::fs::read_to_string(target.join("paper.tex")).unwrap(),
                "PRECIOUS NESTED REPO WORK\n"
            );
            assert_eq!(
                std::fs::read_to_string(target.join("untracked.tex")).unwrap(),
                "UNTRACKED WORK\n"
            );
            assert!(conflict_was_edited(&GitRunner::Local, project.0.to_str().unwrap(), "main.tex"));
        }

        // 2. Conflicted file replaced by a regular directory containing only an empty subdir -> refused.
        {
            let project = conflicted_project(false);
            let target = project.0.join("main.tex");
            std::fs::remove_file(&target).unwrap();
            std::fs::create_dir_all(target.join("inner_empty")).unwrap();
            let err = changes_row(&project, "main.tex", false, |m, c| m.git_resolve_conflict(c, true, None))
                .expect("non-empty directory with empty subdir must be refused");
            assert!(err.contains("folder that is not empty"), "{err}");
            assert!(target.join("inner_empty").is_dir());
        }

        // 3. Unreadable directory is treated conservatively as non-empty (Unix, non-root).
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let project = conflicted_project(false);
            let target = project.0.join("main.tex");
            std::fs::remove_file(&target).unwrap();
            std::fs::create_dir(&target).unwrap();
            std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o000)).unwrap();
            if std::fs::read_dir(&target).is_err() {
                let err = changes_row(&project, "main.tex", false, |m, c| m.git_resolve_conflict(c, true, None))
                    .expect("unreadable dir must be refused");
                assert!(err.contains("folder that is not empty"), "{err}");
                assert!(std::fs::symlink_metadata(&target).unwrap().file_type().is_dir());
            }
            let _ = std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o700));
        }

        // 4. Control: empty directory resolves cleanly.
        {
            let project = conflicted_project(false);
            run_git(&project.0, ["config", "core.autocrlf", "false"]).unwrap();
            let target = project.0.join("main.tex");
            std::fs::remove_file(&target).unwrap();
            std::fs::create_dir(&target).unwrap();
            assert_eq!(
                changes_row(&project, "main.tex", false, |m, c| m.git_resolve_conflict(c, true, None)),
                None
            );
            assert!(target.is_file());
            assert_eq!(std::fs::read_to_string(&target).unwrap(), "ours\n");
        }

        // 5. Control: missing file resolves cleanly.
        {
            let project = conflicted_project(false);
            run_git(&project.0, ["config", "core.autocrlf", "false"]).unwrap();
            let target = project.0.join("main.tex");
            std::fs::remove_file(&target).unwrap();
            assert_eq!(
                changes_row(&project, "main.tex", false, |m, c| m.git_resolve_conflict(c, false, None)),
                None
            );
            assert!(target.is_file());
            assert_eq!(std::fs::read_to_string(&target).unwrap(), "theirs\n");
        }

        // 6. Control: edited regular file still triggers GitResolveConfirm.
        {
            let project = conflicted_project(false);
            std::fs::write(project.0.join("main.tex"), "USER MANUAL MERGE\n").unwrap();
            let (tx, rx) = std::sync::mpsc::channel();
            let mut model = WorkspaceModel::new();
            model.set_event_sink(tx);
            model.project_url = Some(project.0.clone());
            let (status, change) = listed_row(&project, "main.tex", false);
            model.git_status = Some(status);
            model.git_resolve_conflict(&change, true, None);
            let msg = rx.recv_timeout(Duration::from_secs(10)).unwrap();
            assert!(
                matches!(msg, WorkspaceMessage::GitResolveConfirm { .. }),
                "edited regular file must still prompt: {msg:?}"
            );
        }

        // 7. Control: symlink to a non-empty directory is treated as a symlink, not a folder.
        #[cfg(unix)]
        {
            let project = conflicted_project(false);
            let real_dir = project.0.join("real_nested");
            init_nested_repo(&real_dir);
            let target = project.0.join("main.tex");
            std::fs::remove_file(&target).unwrap();
            std::os::unix::fs::symlink("real_nested", &target).unwrap();

            let (tx, rx) = std::sync::mpsc::channel();
            let mut model = WorkspaceModel::new();
            model.set_event_sink(tx);
            model.project_url = Some(project.0.clone());
            let (status, change) = listed_row(&project, "main.tex", false);
            model.git_status = Some(status);
            model.git_resolve_conflict(&change, true, None);
            let snapshot = match rx.recv_timeout(Duration::from_secs(10)).unwrap() {
                WorkspaceMessage::GitResolveConfirm { snapshot, .. } => snapshot,
                other => panic!("symlink replacing conflict should prompt confirm, got {other:?}"),
            };
            model.git_busy = false;
            model.git_resolve_conflict(&change, true, Some(snapshot));
            let mut finished_err = Some("missing".to_string());
            while let Ok(msg) = rx.recv_timeout(Duration::from_secs(10)) {
                if let WorkspaceMessage::GitOpFinished { error, .. } = msg {
                    finished_err = error;
                    break;
                }
            }
            assert_eq!(finished_err, None);
            assert!(target.is_file());
            assert_eq!(std::fs::read_to_string(&target).unwrap(), "ours\n");
            // The symlink target directory must remain completely untouched.
            assert!(real_dir.join(".git").is_dir());
            assert!(real_dir.join("paper.tex").is_file());
        }

        // 8. Frame parser unit check (runs on all platforms including Windows).
        assert_eq!(
            parse_conflict_frames(b"O\nF 1\naF 1\nbO\nO\n", "main.tex").unwrap(),
            vec![None, Some(b"a".to_vec()), Some(b"b".to_vec()), None, None]
        );
        let dir_err = parse_conflict_frames(b"O\nF 1\naF 1\nbD\nO\n", "main.tex").unwrap_err();
        assert!(dir_err.contains("folder that is not empty"), "{dir_err}");
    }

    /// R26D-01 remote/SSH: `pitex-conflict`, `conflict_contents`, `conflict_was_edited`,
    /// and `conflict_steps` over an SSH runner refuse a non-empty real directory
    /// (including nested Git repos and leading-dash paths) while allowing empty dirs,
    /// missing files, and symlinks.
    #[cfg(unix)]
    #[test]
    fn r26d01_remote_conflict_refuses_non_empty_dir_and_allows_empty_or_symlink() {
        for name in ["main.tex", "-x.tex"] {
            let project = two_conflicts("merge", name, &[]);
            let root = project.0.to_str().unwrap();
            let file = project.0.join(name);
            let (remote, _mirror, _calls) = local_shell_remote(&project.0, "");
            let (status, change) = listed_row(&project, name, false);
            let guard = git_core::row_guard(&change, &status);

            // Replace conflicted file with a nested Git repository.
            std::fs::remove_file(&file).unwrap();
            init_nested_repo(&file);

            let contents_err = conflict_contents(&remote, root, name).unwrap_err();
            assert!(contents_err.contains("folder that is not empty"), "{name}: {contents_err}");
            assert!(conflict_was_edited(&remote, root, name), "{name}");
            let steps_err = conflict_steps(&remote, root, &guard, name, true).unwrap_err();
            assert!(steps_err.contains("folder that is not empty"), "{name}: {steps_err}");
            assert!(file.join(".git").is_dir() && file.join("paper.tex").is_file());

            // Replace with an empty directory -> allowed cleanly.
            std::fs::remove_dir_all(&file).unwrap();
            std::fs::create_dir(&file).unwrap();
            assert_eq!(conflict_contents(&remote, root, name).unwrap()[3], None, "{name}");
            assert!(!conflict_was_edited(&remote, root, name), "{name}");
            assert!(conflict_steps(&remote, root, &guard, name, true).is_ok(), "{name}");

            // Replace with a symlink to a non-empty directory -> treated as symlink, not folder.
            let target_dir = project.0.join("real_target");
            init_nested_repo(&target_dir);
            std::fs::remove_dir(&file).unwrap();
            std::os::unix::fs::symlink("real_target", &file).unwrap();
            assert_eq!(
                conflict_contents(&remote, root, name).unwrap()[3].as_deref(),
                Some(&b"real_target"[..]),
                "{name}"
            );
            assert!(conflict_steps(&remote, root, &guard, name, true).is_ok(), "{name}");

            let _ = std::fs::remove_dir_all(project.0.with_extension("store"));
        }
    }

    /// R26D-02: Discarding a non-submodule row replaced on disk by a nested Git
    /// repo (`TypeChanged`) or non-empty regular directory must refuse before
    /// `git checkout`; `row_snapshot` must detect post-prompt writes inside
    /// directories (both local and remote); controls (submodule `TypeChanged`,
    /// file-to-symlink `TypeChanged`, empty directory, and untracked nested repo)
    /// must behave cleanly.
    #[test]
    fn r26d02_discard_refuses_non_empty_dir_and_hardens_row_snapshot() {
        let confirmed: fn(&mut WorkspaceModel, &GitChange) = |model, change| {
            let snapshot = model.git_row_snapshot(change).unwrap()();
            model.git_discard_confirmed(change, Some(snapshot));
        };

        // 1. Tracked file replaced by a nested Git repo (`TypeChanged`) -> refused, preserved.
        {
            let project = TestProject::new();
            project.init();
            std::fs::write(project.0.join("main.tex"), "original\n").unwrap();
            project.commit("init");

            let target = project.0.join("main.tex");
            std::fs::remove_file(&target).unwrap();
            init_nested_repo(&target);

            let (status, change) = listed_row(&project, "main.tex", false);
            assert_eq!(change.kind, GitChangeKind::TypeChanged);
            let guard = git_core::row_guard(&change, &status);
            let root = project.0.to_str().unwrap();

            // Local `row_snapshot` must detect a post-prompt write inside `main.tex/`.
            let snap1 = row_snapshot(&GitRunner::Local, root, &guard).unwrap();
            let snap1_repeat = row_snapshot(&GitRunner::Local, root, &guard).unwrap();
            assert_eq!(snap1, snap1_repeat, "local directory snapshot must be deterministic");
            std::fs::write(target.join("after_prompt.tex"), "WRITTEN AFTER PROMPT\n").unwrap();
            let snap2 = row_snapshot(&GitRunner::Local, root, &guard).unwrap();
            assert_ne!(snap1, snap2, "local row_snapshot must detect new file inside directory");
            std::fs::write(target.join("after_prompt.tex"), "EDITED AFTER PROMPT!\n").unwrap();
            let snap3 = row_snapshot(&GitRunner::Local, root, &guard).unwrap();
            assert_ne!(snap2, snap3, "local row_snapshot must detect edit inside directory");

            // Remote `row_snapshot` and remote `non_empty_directory_discard_refusal`.
            #[cfg(unix)]
            {
                // Include a symlink loop and broken symlink to verify remote & local walkers never hang/fail.
                std::os::unix::fs::symlink(".", target.join("loop")).unwrap();
                std::os::unix::fs::symlink("missing", target.join("broken")).unwrap();
                let (remote, _mirror, _calls) = local_shell_remote(&project.0, "");
                let r1 = row_snapshot(&remote, root, &guard).unwrap();
                let r1_repeat = row_snapshot(&remote, root, &guard).unwrap();
                assert_eq!(r1, r1_repeat, "remote directory snapshot must be deterministic");
                std::fs::write(target.join("remote_after.tex"), "REMOTE WRITE\n").unwrap();
                let r2 = row_snapshot(&remote, root, &guard).unwrap();
                assert_ne!(r1, r2, "remote row_snapshot must detect new file inside directory");
                std::fs::write(target.join("remote_after.tex"), "REMOTE EDIT!\n").unwrap();
                let r3 = row_snapshot(&remote, root, &guard).unwrap();
                assert_ne!(r2, r3, "remote row_snapshot must detect edit inside directory");

                let remote_refusal = non_empty_directory_discard_refusal(
                    &remote,
                    root,
                    &git_core::discard_steps(&change),
                    Some(&guard),
                )
                .expect("remote discard must refuse TypeChanged nested repo");
                assert!(remote_refusal.contains("non-empty folder"), "{remote_refusal}");
                let _ = std::fs::remove_dir_all(project.0.with_extension("store"));
            }

            // Local Discard (both unconfirmed and confirmed) must refuse and preserve everything.
            for discard in [WorkspaceModel::git_discard, confirmed] {
                let err = changes_row(&project, "main.tex", false, discard)
                    .expect("TypeChanged nested repo discard must be refused");
                assert!(err.contains("non-empty folder"), "{err}");
            }
            assert!(target.join(".git").is_dir());
            assert_eq!(
                std::fs::read_to_string(target.join("paper.tex")).unwrap(),
                "PRECIOUS NESTED REPO WORK\n"
            );
            assert_eq!(
                std::fs::read_to_string(target.join("after_prompt.tex")).unwrap(),
                "EDITED AFTER PROMPT!\n"
            );
        }

        // 2. Tracked file replaced by a regular non-empty directory (both with files and subdir-only) -> refused.
        {
            let project = TestProject::new();
            project.init();
            std::fs::write(project.0.join("main.tex"), "original\n").unwrap();
            project.commit("init");
            let target = project.0.join("main.tex");
            std::fs::remove_file(&target).unwrap();
            std::fs::create_dir_all(target.join("nested_empty")).unwrap();
            let err = changes_row(&project, "main.tex", false, confirmed)
                .expect("regular directory with empty subdir must be refused");
            assert!(err.contains("non-empty folder"), "{err}");
            assert!(target.join("nested_empty").is_dir());

            std::fs::write(target.join("draft.tex"), "MY DRAFT\n").unwrap();
            let err = changes_row(&project, "main.tex", false, confirmed)
                .expect("regular directory with file must be refused");
            assert!(err.contains("is in its place") || err.contains("non-empty folder"), "{err}");
            assert_eq!(std::fs::read_to_string(target.join("draft.tex")).unwrap(), "MY DRAFT\n");
        }

        // 3. Control: empty directory replacing tracked file does NOT trigger non-empty folder refusal.
        {
            let project = TestProject::new();
            project.init();
            std::fs::write(project.0.join("main.tex"), "original\n").unwrap();
            project.commit("init");
            let target = project.0.join("main.tex");
            std::fs::remove_file(&target).unwrap();
            std::fs::create_dir(&target).unwrap();
            let (status, change) = listed_row(&project, "main.tex", false);
            let guard = git_core::row_guard(&change, &status);
            assert_eq!(
                non_empty_directory_discard_refusal(
                    &GitRunner::Local,
                    project.0.to_str().unwrap(),
                    &git_core::discard_steps(&change),
                    Some(&guard),
                ),
                None
            );
            #[cfg(unix)]
            {
                let (remote, _mirror, _calls) = local_shell_remote(&project.0, "");
                assert_eq!(
                    non_empty_directory_discard_refusal(
                        &remote,
                        project.0.to_str().unwrap(),
                        &git_core::discard_steps(&change),
                        Some(&guard),
                    ),
                    None
                );
                let _ = std::fs::remove_dir_all(project.0.with_extension("store"));
            }
        }

        // 4. Control: file-to-symlink TypeChanged (including symlink to non-empty dir) discards cleanly.
        #[cfg(unix)]
        {
            let project = TestProject::new();
            project.init();
            std::fs::write(project.0.join("main.tex"), "original\n").unwrap();
            project.commit("init");
            let real_dir = project.0.join("target_repo");
            init_nested_repo(&real_dir);
            let target = project.0.join("main.tex");
            std::fs::remove_file(&target).unwrap();
            std::os::unix::fs::symlink("target_repo", &target).unwrap();

            let (status, change) = listed_row(&project, "main.tex", false);
            assert_eq!(change.kind, GitChangeKind::TypeChanged);
            let (remote, _mirror, _calls) = local_shell_remote(&project.0, "");
            assert_eq!(
                non_empty_directory_discard_refusal(
                    &remote,
                    project.0.to_str().unwrap(),
                    &git_core::discard_steps(&change),
                    Some(&git_core::row_guard(&change, &status)),
                ),
                None
            );
            let _ = std::fs::remove_dir_all(project.0.with_extension("store"));

            assert_eq!(changes_row(&project, "main.tex", false, confirmed), None);
            assert!(target.is_file());
            assert_eq!(std::fs::read_to_string(&target).unwrap(), "original\n");
            assert!(real_dir.join(".git").is_dir() && real_dir.join("paper.tex").is_file());
        }

        // 5. Control: clean submodule TypeChanged (mode 160000) still discards cleanly.
        {
            let (source, _) = submodule_source();
            let project = TestProject::new();
            project.init();
            run_git(&project.0, ["config", "core.autocrlf", "false"]).unwrap();
            std::fs::write(project.0.join("lib"), "plain file\n").unwrap();
            project.commit("base");
            run_git(&project.0, ["rm", "-q", "lib"]).unwrap();
            add_submodule(&project, &source, "lib");

            let (status, change) = listed_row(&project, "lib", true);
            assert_eq!(change.kind, GitChangeKind::TypeChanged);
            let guard = git_core::row_guard(&change, &status);
            assert_eq!(
                non_empty_directory_discard_refusal(
                    &GitRunner::Local,
                    project.0.to_str().unwrap(),
                    &git_core::discard_steps(&change),
                    Some(&guard),
                ),
                None
            );
            #[cfg(unix)]
            {
                let (remote, _mirror, _calls) = local_shell_remote(&project.0, "");
                assert_eq!(
                    non_empty_directory_discard_refusal(
                        &remote,
                        project.0.to_str().unwrap(),
                        &git_core::discard_steps(&change),
                        Some(&guard),
                    ),
                    None
                );
                let _ = std::fs::remove_dir_all(project.0.with_extension("store"));
            }
            assert_eq!(changes_row(&project, "lib", true, confirmed), None);
            assert!(project.0.join("lib").is_file());
            assert_eq!(std::fs::read_to_string(project.0.join("lib")).unwrap(), "plain file\n");
        }

        // 6. Control: untracked nested Git repo is still refused by Discard.
        {
            let project = TestProject::new();
            project.init();
            std::fs::write(project.0.join("main.tex"), "orig\n").unwrap();
            project.commit("init");
            let sub = project.0.join("sub");
            init_nested_repo(&sub);
            let err = changes_row(&project, "sub/", false, confirmed)
                .expect("untracked nested repo must still be refused");
            assert!(err.contains("separate Git repository"), "{err}");
            assert!(sub.join(".git").is_dir() && sub.join("paper.tex").is_file());
        }
    }
}
