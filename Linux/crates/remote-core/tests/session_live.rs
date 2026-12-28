//! Handshakes and latency per remote save and build, against a real sshd.
//! Portable (the Windows job runs it against an sshd in WSL): the device is
//! only reached over SSH, never through a shared filesystem.
//!
//! Configure with PITEX_TEST_SSH_DESTINATION (+ _PORT, _KEY, _KNOWN_HOSTS)
//! and PITEX_TEST_SSHD_LOG, the sshd log path on the device (LogLevel
//! VERBOSE or higher, so each login logs "Accepted publickey").
//! PITEX_TEST_SSH_SESSION=0 measures one connection per command (the
//! Windows behaviour before persistent sessions) and skips the budget.

use build_core::{
    BuildID, BuildProcessCommand, BuildProcessExecuting, BuildProcessOutput, BuildProcessRequest,
    DirectCommandPlan, EnvironmentPolicy, WorkingDirectoryPolicy,
};
use remote_core::{RemoteBuildExecutor, RemoteMirror, RemoteProject, RemoteSync, SshClient, SshConnection};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const SAVES: usize = 10;
const BUILDS: usize = 5;

/// One test at a time: the budget counts every login in the device's log.
static DEVICE: Mutex<()> = Mutex::new(());

fn sessions_enabled() -> bool {
    std::env::var("PITEX_TEST_SSH_SESSION").map_or(true, |value| value != "0")
}

/// One connection per command, as on Windows before sessions: no
/// ControlMaster, whatever this platform's default is.
fn base_client() -> Option<SshClient> {
    let destination = std::env::var("PITEX_TEST_SSH_DESTINATION").ok()?;
    let port = std::env::var("PITEX_TEST_SSH_PORT").ok().and_then(|p| p.parse().ok());
    let key = std::env::var("PITEX_TEST_SSH_KEY").ok();
    let mut client = SshClient::new(SshConnection::new("test", destination, None, port, key));
    client.control_directory = None;
    if let Ok(known) = std::env::var("PITEX_TEST_SSH_KNOWN_HOSTS") {
        client.extra_arguments.extend(["-o".to_string(), format!("UserKnownHostsFile={known}")]);
    }
    Some(client)
}

fn engine_client(base: &SshClient) -> SshClient {
    if sessions_enabled() {
        base.clone().with_sessions()
    } else {
        base.clone()
    }
}

/// Logins sshd accepted so far. The probe is itself one login.
fn logins(probe: &SshClient, log: &str) -> usize {
    let result = probe
        .run_checked(r#"grep -c 'Accepted publickey' "$1" || true"#, &[log.to_string()], None, None)
        .unwrap();
    result.stdout_text().trim().parse().unwrap()
}

struct LocalDir(PathBuf);
impl Drop for LocalDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn build_request(mirror: &RemoteMirror, id: &str, script: &str) -> BuildProcessRequest {
    let plan = DirectCommandPlan::new(
        "/bin/sh",
        vec!["-c".to_string(), script.to_string(), "sh".to_string(), id.to_string()],
        WorkingDirectoryPolicy::ProjectRoot,
        EnvironmentPolicy::Inherit { overrides: HashMap::new() },
    )
    .unwrap();
    BuildProcessRequest {
        build_id: BuildID::new(id).unwrap(),
        stage_index: 0,
        command: BuildProcessCommand::Direct(plan),
        project_root: mirror.root(),
        source_directory: mirror.root(),
    }
}

fn build(executor: &RemoteBuildExecutor, request: &BuildProcessRequest) -> (i32, String) {
    let text = Mutex::new(String::new());
    let result = executor
        .execute(request, &mut |output: BuildProcessOutput| {
            text.lock().unwrap().push_str(&String::from_utf8_lossy(&output.bytes));
        })
        .unwrap();
    (result.exit_code, text.into_inner().unwrap())
}

fn per(total: Duration, count: usize) -> f64 {
    total.as_secs_f64() * 1000.0 / count as f64
}

#[test]
fn live_handshakes_and_latency_per_save_and_build() {
    let _device = DEVICE.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let Some(base) = base_client() else {
        eprintln!("skipped: PITEX_TEST_SSH_DESTINATION not set");
        return;
    };
    let log = std::env::var("PITEX_TEST_SSHD_LOG").expect("PITEX_TEST_SSHD_LOG names the device's sshd log");
    let probe = base.clone();
    let root = probe.run_checked("mktemp -d", &[], None, None).unwrap().stdout_text().trim().to_string();
    assert!(root.starts_with('/'), "{root}");
    probe
        .run_checked(r#"printf '%s' "$2" > "$1/main.tex""#, &[root.clone(), "seed\n".to_string()], None, None)
        .unwrap();

    // Sessions other runs left on the device (a killed test process).
    let baseline = servers(&probe);
    let store = LocalDir(std::env::temp_dir().join(format!("pitex-session-live-{}", std::process::id())));
    let client = engine_client(&base);
    let mirror = RemoteMirror::prepare(RemoteProject::new(client.connection.clone(), root.clone()), &store.0).unwrap();
    let sync = Arc::new(RemoteSync::new(mirror.clone(), client.clone(), None));
    sync.client.hold_sessions();
    sync.pull().unwrap();
    let executor = RemoteBuildExecutor::new(sync.clone());
    let pdf = ".pitex-live/main/main.pdf";
    executor.set_outputs(vec![pdf.to_string()], Some(pdf.to_string()));
    let engine = r#"printf 'pass %s\n' "$1"; echo warn >&2; printf '%%PDF-%s' "$1" > .pitex-live/main/main.pdf"#;

    // What a remote Save does: upload, verify the device bytes, refresh Git.
    let save = |text: &str| {
        std::fs::write(mirror.root().join("main.tex"), text).unwrap();
        let report = sync.push().unwrap();
        assert_eq!(report.uploaded, ["main.tex"]);
        sync.verify_uploaded(&HashMap::from([("main.tex".to_string(), remote_core::sha256_hex(text.as_bytes()))])).unwrap();
        sync.read_git_state(&root).unwrap();
    };
    save("warm-up\n");
    let (status, _) = build(&executor, &build_request(&mirror, "warm", engine));
    assert_eq!(status, 0);

    let before = logins(&probe, &log);
    let started = Instant::now();
    for index in 0..SAVES {
        save(&format!("save {index} 한글\n"));
    }
    let save_time = started.elapsed();
    let after_saves = logins(&probe, &log);

    let started = Instant::now();
    for index in 0..BUILDS {
        let id = format!("b{index}");
        let (status, text) = build(&executor, &build_request(&mirror, &id, engine));
        assert_eq!(status, 0, "{text}");
        assert!(text.contains(&format!("pass {id}")) && text.contains("warn"), "{text}");
        assert_eq!(std::fs::read(mirror.root().join(pdf)).unwrap(), format!("%PDF-{id}").as_bytes());
    }
    let build_time = started.elapsed();
    let after_builds = logins(&probe, &log);

    // Each `logins` call is one login of its own.
    let save_logins = after_saves - before - 1;
    let build_logins = after_builds - after_saves - 1;
    let remote = probe
        .run_checked(r#"cat "$1/main.tex""#, &[root.clone()], None, None)
        .unwrap()
        .stdout_text();
    assert_eq!(remote, format!("save {} 한글\n", SAVES - 1));
    eprintln!(
        "sessions={} saves={SAVES}: {save_logins} logins, {:.1} ms/save; builds={BUILDS}: {build_logins} logins, {:.1} ms/build",
        sessions_enabled(),
        per(save_time, SAVES),
        per(build_time, BUILDS),
    );
    if sessions_enabled() {
        assert_eq!(save_logins, 0, "saves reuse the project's connection");
        assert_eq!(build_logins, 0, "builds reuse the project's connection");
        lifecycle(&probe, &log, &root, &sync, &executor, &mirror, &save, baseline);
    }
    probe.run_checked(r#"rm -rf -- "$1""#, &[root], None, None).unwrap();
}

/// The device's session servers, whoever started them (`[c]`/`[m]` keep
/// this probe's own shell out of the match).
fn servers(probe: &SshClient) -> usize {
    let found = probe
        .run_checked(r#"pgrep -f -c 'while read -r [c] i|[m]kfifo "\$d/f"' || true"#, &[], None, None)
        .unwrap();
    found.stdout_text().trim().parse().unwrap()
}

/// Idle check, cancel, reconnect after a drop and close, over sessions.
#[allow(clippy::too_many_arguments)]
fn lifecycle(
    probe: &SshClient,
    log: &str,
    root: &str,
    sync: &RemoteSync,
    executor: &RemoteBuildExecutor,
    mirror: &RemoteMirror,
    save: &dyn Fn(&str),
    baseline: usize,
) {
    let new_logins = |since: usize| logins(probe, log) - since - 1;

    // Past ssh's keepalive interval the session is checked, then reused.
    std::thread::sleep(Duration::from_secs(16));
    let since = logins(probe, log);
    save("after idle\n");
    let (status, _) = build(executor, &build_request(mirror, "idle", r#"printf '%%PDF-idle' > .pitex-live/main/main.pdf"#));
    assert_eq!(status, 0);
    assert_eq!(new_logins(since), 0, "idle sessions answer their check and stay");

    // Cancel hangs up the build terminal: the remote job never finishes.
    let request = build_request(mirror, "cancelled", r#"echo started; sleep 3; printf late > late.txt"#);
    let id = request.build_id.clone();
    let result = executor
        .execute(&request, &mut |output: BuildProcessOutput| {
            if String::from_utf8_lossy(&output.bytes).contains("started") {
                executor.cancel(&id);
            }
        })
        .unwrap();
    assert_eq!(result.exit_code, 130);
    std::thread::sleep(Duration::from_secs(4));
    let late = probe.run(r#"test -e "$1/late.txt""#, &[root.to_string()], None, None).unwrap();
    assert_ne!(late.status, 0, "the cancelled remote job was stopped");
    let since = logins(probe, log);
    let (status, _) = build(executor, &build_request(mirror, "again", r#"printf '%%PDF-again' > .pitex-live/main/main.pdf"#));
    assert_eq!(status, 0);
    assert_eq!(new_logins(since), 1, "the next build opens one new terminal");

    // A dropped command session is replaced before the next command.
    probe.run(r#"pkill -f 'while read -r [c] i'"#, &[], None, None).unwrap();
    std::thread::sleep(Duration::from_secs(1));
    let since = logins(probe, log);
    save("after drop\n");
    assert_eq!(new_logins(since), 1, "one new login replaces the dropped session");

    // A build job keeps default signals, and what it leaves running in the
    // background is hung up when it ends, as with a one-shot terminal.
    // The leftover's argv carries this run's token: other processes on the device may sleep too.
    let leftover_tag = format!("pitex-leftover-{}", std::process::id());
    let script = format!(r#"grep SigIgn /proc/self/status; sh -c 'sleep 30; :' {leftover_tag} & printf '%%PDF-sig' > .pitex-live/main/main.pdf"#);
    let (status, text) = build(executor, &build_request(mirror, "signals", &script));
    assert_eq!(status, 0, "{text}");
    let ignored = text.lines().find_map(|line| line.trim().strip_prefix("SigIgn:")).map(|mask| u64::from_str_radix(mask.trim(), 16).unwrap());
    assert_eq!(ignored.map(|mask| mask & 0b110), Some(0), "SIGINT and SIGQUIT are not ignored: {text}");
    std::thread::sleep(Duration::from_millis(500));
    // `[r]` keeps the probe's own shell, whose argv holds the pattern, out of the match.
    let pattern = leftover_tag.replace("leftover", "leftove[r]");
    let leftover = probe.run(r#"pgrep -f "$1""#, &[pattern], None, None).unwrap();
    assert_ne!(leftover.status, 0, "the job's background leftover was hung up");

    // Closing the project ends every session on the device, also one a
    // late command (a Git refresh still running) logs in afterwards.
    assert!(servers(probe) > baseline);
    sync.client.release_sessions();
    sync.client.run("true", &[], None, None).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while servers(probe) > baseline && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(200));
    }
    assert_eq!(servers(probe), baseline, "closing leaves no session running on the device");
}

/// Only a mirror that ignores letter case can show it: `Main.pdf` was synced,
/// and a build makes `main.pdf`.
#[cfg(windows)]
#[test]
fn a_build_after_a_case_only_rename_downloads_its_pdf_or_names_the_clash() {
    let _device = DEVICE.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let Some(base) = base_client() else {
        eprintln!("skipped: PITEX_TEST_SSH_DESTINATION not set");
        return;
    };
    let root = base.run_checked("mktemp -d", &[], None, None).unwrap().stdout_text().trim().to_string();
    let shell = |script: &str| base.run_checked(&format!("cd -- \"$1\" && {script}"), &[root.clone()], None, None).unwrap();
    shell("printf text > Main.tex; printf figure > Main.pdf; printf other > notes.pdf; mkdir -p figs other/figs; printf 1 > figs/plot.pdf; printf 2 > other/figs/b.pdf; printf 3 > figs/fig:1.pdf");
    let store = LocalDir(std::env::temp_dir().join(format!("pitex-case-live-{}", std::process::id())));
    let mirror = RemoteMirror::prepare(RemoteProject::new(base.connection.clone(), root.clone()), &store.0).unwrap();
    let sync = Arc::new(RemoteSync::new(mirror.clone(), base.clone(), None));
    sync.pull().unwrap();
    sync.move_entry("Main.tex", "main.tex", None).unwrap();
    let executor = RemoteBuildExecutor::new(sync.clone());
    executor.set_outputs(vec!["main.pdf".to_string()], Some("main.pdf".to_string()));
    let run = |id: &str, script: &str| {
        executor.execute(&build_request(&mirror, id, script), &mut |_| {}).map(|done| done.exit_code).map_err(|error| error.to_string())
    };
    let local = || std::fs::read_to_string(mirror.root().join("main.pdf")).unwrap();

    // The device holds both: neither is lost, and the message says why.
    let error = run("twins", "printf built > main.pdf").unwrap_err();
    assert!(error.contains("Main.pdf") && error.contains("letter case"), "{error}");
    assert_eq!(local(), "figure");
    // Only the old spelling is left there: it may be another file.
    let error = run("none", "rm main.pdf").unwrap_err();
    assert!(error.contains("did not produce main.pdf"), "{error}");
    assert_eq!(local(), "figure");
    // Only the new one is left: the stale record follows it.
    assert_eq!(run("single", "rm Main.pdf; printf built > main.pdf"), Ok(0));
    assert_eq!(local(), "built");
    let report = sync.pull().unwrap();
    assert!(report.conflicts.is_empty() && report.failed == ["figs/fig:1.pdf"], "{report:?}");
    assert!(sync.push().unwrap().uploaded.is_empty());
    assert_eq!(shell("cat main.pdf notes.pdf").stdout_text(), "builtother");
    // Replace finds the synced entry behind another spelling; the device may
    // have no Trash tool.
    if let Err(error) = sync.trash_replaced_entry("NOTES.pdf", &|urls| Err(format!("unexpected local Trash: {urls:?}"))) {
        assert!(error.to_string().contains("Move to Trash is unavailable"), "{error}");
    }
    // Windows cannot hold `fig:1.pdf`, so no sync brings it: it is named.
    let error = sync.trash_entry("figs", &|_| Ok(())).unwrap_err().to_string();
    assert!(error.contains("fig:1.pdf (Windows can't hold its name)"), "{error}");
    shell("rm figs/fig:1.pdf");
    // Also right after the folder changed its own letter case.
    sync.move_entry("figs", "Figs", None).unwrap();
    if let Err(error) = sync.move_entry("other/figs", "figs", Some(&|urls| Err(format!("unexpected local Trash: {urls:?}")))) {
        assert!(error.to_string().contains("Move to Trash is unavailable"), "{error}");
    }
    shell("rm -rf -- \"$1\"");
}
