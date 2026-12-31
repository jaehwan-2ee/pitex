//! Port of `Packages/TexCore/Tests/TexCoreTests/RemoteCoreTests.swift`,
//! plus the golden remote-script fixture check shared with Swift. Runs on
//! Windows too; the POSIX-shell pieces (a local /bin/sh, a live sshd) stay
//! `cfg(unix)`, and the Windows-only checks are `windows_tests` in lib.rs.

use remote_core::remote_scripts;
use remote_core::{
    RemoteDirectoryListing, RemoteFileState, RemoteMirror, RemoteProject, RemoteSync,
    RemoteSyncRules, SshClient, SshConfigParser, SshConnection, SshHostEntry, SyncPlanner,
};
#[cfg(unix)]
use remote_core::{MirrorWriteGate, RemoteBuildExecutor};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::process::Command;
#[cfg(unix)]
use std::sync::{Arc, Mutex};

/// For tests that never reach a file only the mirror holds.
#[cfg(unix)]
fn no_local_trash(urls: &[PathBuf]) -> Result<(), String> {
    panic!("unexpected local Trash: {urls:?}")
}

/// A local Trash that moves each item into `bin` and records what it took.
#[cfg(unix)]
fn trash_into(bin: &Path, taken: &Mutex<Vec<PathBuf>>, urls: &[PathBuf]) -> Result<(), String> {
    std::fs::create_dir_all(bin).map_err(|e| e.to_string())?;
    for url in urls {
        std::fs::rename(url, bin.join(url.file_name().unwrap())).map_err(|e| e.to_string())?;
        taken.lock().unwrap().push(url.clone());
    }
    Ok(())
}

/// A unique directory under the system temp folder, removed on drop.
struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "pitex-{tag}-{}",
            uuid_like()
        ));
        Self(dir)
    }
    fn path(&self) -> &Path {
        &self.0
    }
    fn join(&self, rest: &str) -> PathBuf {
        self.0.join(rest)
    }
}

fn uuid_like() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("{nanos:x}-{}", std::process::id())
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

#[cfg(unix)]
fn read(path: &Path) -> Option<String> {
    std::fs::read_to_string(path).ok()
}

#[cfg(unix)]
fn sha(text: &str) -> String {
    remote_core::sha256_hex(text.as_bytes())
}

#[cfg(unix)]
#[derive(Default)]
struct RecordingGate {
    events: Mutex<Vec<String>>,
}
#[cfg(unix)]
impl MirrorWriteGate for RecordingGate {
    fn begin_sync_commit(&self) {
        self.events.lock().unwrap().push("begin".into());
    }
    fn end_sync_commit(&self) {
        self.events.lock().unwrap().push("end".into());
    }
}

// ─── ssh config ──

#[test]
fn config_hosts_skip_patterns_match_blocks_and_keep_first_values() {
    let config = "# personal machines\n\
                  Host *\n  \
                      ServerAliveInterval 30\n\
                  Host mini studio\n  \
                      HostName mini.local\n  \
                      User \"jae hwan\"\n  \
                      Port=2222\n  \
                      HostName ignored.local\n\
                  Host !blocked *.corp\n  \
                      User nobody\n\
                  Match host mini\n  \
                      User matched\n\
                  Host=lab\n  \
                      Hostname = 10.0.0.5 # trailing comment\n\
                  Include extra\n";
    let hosts = SshConfigParser::hosts_in(config, |argument| {
        if argument == "extra" {
            vec!["Host included\n  User inc\nHost mini\n  User late".to_string()]
        } else {
            vec![]
        }
    });
    let aliases: Vec<&str> = hosts.iter().map(|h| h.alias.as_str()).collect();
    assert_eq!(aliases, ["mini", "studio", "lab", "included"]);
    assert_eq!(
        hosts[0],
        SshHostEntry::new(
            "mini",
            Some("mini.local".into()),
            Some("jae hwan".into()),
            Some(2222)
        )
    );
    assert_eq!(hosts[1].host_name.as_deref(), Some("mini.local"));
    assert_eq!(hosts[2].host_name.as_deref(), Some("10.0.0.5"));
    assert_eq!(hosts[2].user, None, "values under Match must not leak into later hosts");
    assert_eq!(hosts[3].user.as_deref(), Some("inc"));
    assert_eq!(hosts[0].summary(), "jae hwan@mini.local:2222");
}

#[test]
fn include_glob_and_missing_config() {
    let directory = TempDir::new("ssh");
    std::fs::create_dir_all(directory.path()).unwrap();
    write(&directory.join("one.conf"), "Host a\n");
    write(&directory.join("two.conf"), "Host b\n");
    write(&directory.join("skip.txt"), "Host c\n");
    let main = directory.join("config");
    write(
        &main,
        &format!("Include {}/*.conf\nHost main\n", directory.path().display()),
    );
    let aliases: Vec<String> = SshConfigParser::load_hosts(&main)
        .into_iter()
        .map(|h| h.alias)
        .collect();
    assert_eq!(aliases, ["a", "b", "main"]);
    assert!(SshConfigParser::load_hosts(&directory.join("missing")).is_empty());
    assert!(SshConfigParser::matches("*.conf", "x.conf"));
    assert!(!SshConfigParser::matches("*.conf", "x.txt"));
    assert!(SshConfigParser::matches("h?st", "host"));
}

/// ssh reads its config as bytes: one comment in a legacy encoding (EUC-KR
/// here), in the config or a file it includes, hides no host.
#[test]
fn a_config_comment_that_is_not_utf8_hides_no_host() {
    let directory = TempDir::new("ssh-euc");
    std::fs::create_dir_all(directory.path()).unwrap();
    let comment = b"# \xbf\xac\xb1\xb8\xbd\xc7 \xbc\xad\xb9\xf6\n";
    std::fs::write(directory.join("extra.conf"), [&comment[..], b"Host cluster\n"].concat()).unwrap();
    let main = directory.join("config");
    let text = format!("Include {}/extra.conf\nHost lab\n  HostName 10.0.0.5\n", directory.path().display());
    std::fs::write(&main, [&comment[..], text.as_bytes()].concat()).unwrap();
    let hosts = SshConfigParser::load_hosts(&main);
    let aliases: Vec<&str> = hosts.iter().map(|h| h.alias.as_str()).collect();
    assert_eq!(aliases, ["cluster", "lab"]);
    assert_eq!(hosts[1].host_name.as_deref(), Some("10.0.0.5"));
}

// ─── connection and argv ──

#[test]
fn connection_validation_rejects_option_injection() {
    assert!(SshConnection::new("mini", "mini", None, None, None)
        .validation_error()
        .is_none());
    for connection in [
        SshConnection::new("x", "-oProxyCommand=evil", None, None, None),
        SshConnection::new("x", "host name", None, None, None),
        SshConnection::new("x", "", None, None, None),
        SshConnection::new("x", "h", Some("-l".into()), None, None),
        SshConnection::new("x", "h", Some("a@b".into()), None, None),
        SshConnection::new("x", "h", None, Some(70000), None),
    ] {
        assert!(connection.validation_error().is_some(), "{connection:?}");
    }
}

#[test]
fn arguments_quote_the_script_and_keep_destination_after_double_dash() {
    let connection = SshConnection::new(
        "lab",
        "lab.example",
        Some("me".into()),
        Some(2200),
        Some("/k/id".into()),
    );
    let mut client = SshClient::new(connection);
    client.ssh_executable = PathBuf::from("/usr/bin/ssh");
    client.control_directory = None;
    let argv = client
        .arguments(r#"echo "$1""#, &["it's here".to_string()], false)
        .unwrap();
    assert!(argv.iter().any(|a| a == "BatchMode=yes"));
    assert!(
        !argv.iter().any(|a| a.contains("StrictHostKeyChecking")),
        "host keys stay checked"
    );
    let dashes = argv.iter().position(|a| a == "--").unwrap();
    assert_eq!(argv[dashes + 1], "lab.example");
    assert_eq!(
        argv[dashes + 2],
        r#"'/bin/sh' '-c' 'echo "$1"' 'pitex' 'it'\''s here'"#
    );
    assert_eq!(
        &argv[dashes - 8..dashes],
        ["-l", "me", "-p", "2200", "-i", "/k/id", "-o", "IdentitiesOnly=yes"]
    );
    assert!(SshClient::new(SshConnection::new("x", "-x", None, None, None))
        .arguments("true", &[], false)
        .is_err());
}

/// A host whose config entry starts tmux (`RemoteCommand`) still runs
/// Pitex's commands: the real ssh gets past its option check and reaches
/// the (failing) proxy, so nothing leaves this machine.
#[cfg(unix)]
#[test]
fn a_host_with_a_remote_command_still_runs_commands() {
    let ssh = PathBuf::from("/usr/bin/ssh");
    if !ssh.exists() {
        return;
    }
    let directory = TempDir::new("remote-command");
    let config = directory.join("config");
    write(&config, "Host lab\n  ProxyCommand false\n  RequestTTY yes\n  RemoteCommand tmux new -A -s main\n");
    let mut client = SshClient::new(SshConnection::new("lab", "lab", None, None, None));
    client.ssh_executable = ssh;
    client.control_directory = None;
    client.extra_arguments = vec!["-F".into(), config.to_str().unwrap().into()];
    let error = client.check().unwrap_err().to_string();
    assert!(!error.contains("Cannot execute command-line and remote command"), "{error}");
    let terminal = RemoteSync::new(
        RemoteMirror::prepare(RemoteProject::new(client.connection.clone(), "/srv/paper"), &directory.join("store")).unwrap(),
        client,
        None,
    )
    .interactive_shell_command(None, remote_core::LocalShell::Posix)
    .unwrap();
    assert!(terminal.contains("'-o' 'RemoteCommand=none'"), "{terminal}");
}

/// What ssh or the device says last is why a command failed: not the first
/// line of a changed host key's warning box or of a login banner, nor the
/// line tar closes with (R12M-33).
#[cfg(unix)]
#[test]
fn an_ssh_failure_names_its_reason() {
    let directory = TempDir::new("ssh-reason");
    std::fs::create_dir_all(directory.path()).unwrap();
    let changed_key = "@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@\n\
                       @    WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED!     @\n\
                       @@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@\n\
                       IT IS POSSIBLE THAT SOMEONE IS DOING SOMETHING NASTY!\n\
                       Offending ED25519 key in /home/me/.ssh/known_hosts:3\n\
                       Host key verification failed.\r\n";
    let banner = "***************************************************\n\
                  *  University cluster. Authorised use only.        *\n\
                  ***************************************************\n\
                  alice@lab: Permission denied (publickey).\n";
    let plain = "ssh: connect to host lab port 22: Connection refused\n";
    let full = "*  University cluster. Authorised use only.  *\nmkdir: cannot create directory 'x': Disk quota exceeded\n";
    let tar = "tar: a.tex: Cannot open: Permission denied\ntar: Exiting with failure status due to previous errors\n";
    for (index, (status, stderr, reason)) in [
        (255, changed_key, "Could not connect over SSH: Host key verification failed."),
        (255, banner, "Could not connect over SSH: alice@lab: Permission denied (publickey)."),
        (255, plain, "Could not connect over SSH: ssh: connect to host lab port 22: Connection refused"),
        (1, full, "mkdir: cannot create directory 'x': Disk quota exceeded"),
        (2, tar, "tar: a.tex: Cannot open: Permission denied"),
    ]
    .into_iter()
    .enumerate()
    {
        let text = directory.join(&format!("stderr-{index}"));
        write(&text, stderr);
        let executable = directory.join(&format!("ssh-{index}"));
        write_test_executable(&executable, &format!("#!/bin/sh\ncat {} >&2\nexit {status}\n", SshClient::quote(text.to_str().unwrap())), 0o700);
        let mut client = SshClient::new(SshConnection::new("lab", "lab", None, None, None));
        client.ssh_executable = executable;
        client.control_directory = None;
        let client = transport(client);
        assert_eq!(client.check().unwrap_err().to_string(), reason);
    }
}

#[cfg(unix)]
#[test]
fn control_directory_is_short_private_and_owned() {
    use std::os::unix::fs::PermissionsExt;
    // Room for "/<40 hex>.<16 chars>" under the 104-byte socket limit.
    let default = SshClient::default_control_directory().unwrap();
    assert!(default.as_os_str().len() + 58 < 104, "{default:?}");
    let base = TempDir::new("cd");
    std::fs::create_dir_all(base.path()).unwrap();
    let directory = base.join("dir");
    let link = base.join("link");
    assert_eq!(
        SshClient::usable_control_directory(&directory).as_deref(),
        Some(directory.as_path()),
        "created private on first use"
    );
    std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(
        SshClient::usable_control_directory(&directory),
        None,
        "group/other access disables multiplexing"
    );
    std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::os::unix::fs::symlink(&directory, &link).unwrap();
    assert_eq!(
        SshClient::usable_control_directory(&link),
        None,
        "a symlink is not trusted"
    );
    assert_eq!(
        SshClient::usable_control_directory(Path::new(&format!("/tmp/{}", "x".repeat(60)))),
        None,
        "too long for a socket path"
    );
}

// ─── hashing, parsing, planning ──

#[test]
fn sha256_matches_known_vectors() {
    assert_eq!(
        remote_core::sha256_hex(b""),
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
    assert_eq!(
        remote_core::sha256_hex(b"abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    assert_eq!(
        remote_core::sha256_hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
        "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
    );
    assert_eq!(
        remote_core::sha256_hex(&vec![0x61u8; 1_000_000]),
        "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0"
    );
}

#[test]
fn hash_and_listing_parsers_drop_unsafe_entries() {
    let hash = "a".repeat(64);
    let output = format!(
        "{hash}  ./main.tex\n{hash} *./fig/plot.pdf\n\\{hash}  ./weird\\nname\n{hash}  -\n{hash}  ./../escape.tex\n"
    );
    let parsed = remote_scripts::parse_hashes(&output);
    let expected: HashMap<String, String> = [
        ("main.tex".to_string(), hash.clone()),
        ("fig/plot.pdf".to_string(), hash),
    ]
    .into_iter()
    .collect();
    assert_eq!(parsed, expected);
    let listing = RemoteDirectoryListing::parse("/home/me\nD/papers\nF/notes.md\nD/Archive\n");
    assert_eq!(
        listing,
        Some(RemoteDirectoryListing {
            path: "/home/me".into(),
            folders: vec!["Archive".into(), "papers".into()],
            files: vec!["notes.md".into()],
        })
    );
    assert_eq!(RemoteDirectoryListing::parse("not a path\n"), None);
    let (now, stats) = remote_scripts::parse_stats(
        "1700000000\n12 1699999000 1699999001 77 ./main.tex\n9 1699999990 1699999995 78 ./fig/a b.pdf\n0 1 1 5 /dev/null\n1 2 3 4 ./../escape.tex\nstat: cannot stat\n",
    );
    assert_eq!(now, Some(1700000000));
    let expected: HashMap<String, (String, i64)> = [
        ("main.tex".to_string(), ("12 1699999000 1699999001 77".to_string(), 1699999001)),
        ("fig/a b.pdf".to_string(), ("9 1699999990 1699999995 78".to_string(), 1699999995)),
    ]
    .into_iter()
    .collect();
    assert_eq!(stats, expected);
    assert_eq!(remote_scripts::parse_stats("1 2 3 4 ./x\n").0, None, "no clock line");
    assert!(RemoteSyncRules::is_safe_relative_path("a/b.tex"));
    for path in ["", "/etc/passwd", "../x", "a/../b", "a//b", "a/./b", "a/\u{1}b"] {
        assert!(!RemoteSyncRules::is_safe_relative_path(path), "{path}");
    }
    assert!(RemoteSyncRules::is_excluded(".main.tex.texspark-1234.tmp"));
    assert!(RemoteSyncRules::is_excluded(".pitex-1234.tmp"));
    assert!(RemoteSyncRules::is_excluded(".pitex-4242-7.zip.tmp"));
    assert!(RemoteSyncRules::is_excluded(".git"));
    assert!(!RemoteSyncRules::is_excluded("main.tex"));
}

#[test]
fn pull_plan_never_overwrites_local_edits() {
    let remote: HashMap<String, String> = [
        ("same", "1"),
        ("remoteEdit", "2b"),
        ("bothEdit", "3b"),
        ("converged", "4b"),
        ("new", "5"),
        ("newClash", "6r"),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), v.to_string()))
    .collect();
    let manifest: HashMap<String, String> = [
        ("same", "1"),
        ("remoteEdit", "2"),
        ("bothEdit", "3"),
        ("converged", "4"),
        ("gone", "7"),
        ("goneEdited", "8"),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), v.to_string()))
    .collect();
    let local: HashMap<String, String> = [
        ("same", "1"),
        ("remoteEdit", "2"),
        ("bothEdit", "3l"),
        ("converged", "4b"),
        ("newClash", "6l"),
        ("gone", "7"),
        ("goneEdited", "8l"),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), v.to_string()))
    .collect();
    let plan = SyncPlanner::pull(&remote, &manifest, &local);
    assert_eq!(plan.download, ["new", "remoteEdit"]);
    let adopt: HashMap<String, String> = [("converged".to_string(), "4b".to_string())]
        .into_iter()
        .collect();
    assert_eq!(plan.adopt, adopt);
    assert_eq!(plan.delete, ["gone"]);
    assert_eq!(plan.conflicts, ["bothEdit", "goneEdited", "newClash"]);
}

/// `/bin/sh -n` syntax-checks each script — POSIX only.
#[cfg(unix)]
#[test]
fn remote_scripts_are_valid_single_line_sh() {
    for script in [
        remote_scripts::stat_tree(),
        remote_scripts::hash_paths(),
        remote_scripts::probe(),
        remote_scripts::commit_upload(),
        remote_scripts::tar_out(),
        remote_scripts::tar_existing_out(),
        remote_scripts::list_directory(),
        remote_scripts::login_exec(),
        remote_scripts::make_directories(),
        remote_scripts::git_state(),
    ] {
        assert!(!script.contains('\n'), "csh login shells need single-line scripts");
        let status = Command::new("/bin/sh")
            .args(["-n", "-c", &script])
            .status()
            .unwrap();
        assert_eq!(status.code(), Some(0), "{script}");
    }
}

/// A live build on the device keeps its output out of the device's Git,
/// like the local `prepare_build_directory`, and never writes through a
/// symlinked `.gitignore`.
#[cfg(unix)]
#[test]
fn make_directories_ignores_live_output_in_git() {
    let root = std::env::temp_dir().join(format!("pitex-mkdirs-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let run = |root: &std::path::Path| {
        let status = Command::new("/bin/sh")
            .args(["-c", &remote_scripts::make_directories(), "sh"])
            .arg(root)
            .arg(".pitex-live/main")
            .status()
            .unwrap();
        assert_eq!(status.code(), Some(0));
    };
    run(&root);
    assert!(root.join(".pitex-live/main").is_dir());
    assert_eq!(std::fs::read_to_string(root.join(".pitex-live/.gitignore")).unwrap(), "*\n");

    let other = root.join("elsewhere");
    std::fs::write(&other, "keep").unwrap();
    std::fs::remove_file(root.join(".pitex-live/.gitignore")).unwrap();
    std::os::unix::fs::symlink(&other, root.join(".pitex-live/.gitignore")).unwrap();
    run(&root);
    assert_eq!(std::fs::read_to_string(&other).unwrap(), "keep");
    std::fs::remove_dir_all(&root).unwrap();
}

/// The scripts Rust emits must be byte-identical to the ones Swift emits —
/// the fixtures under Fixtures/expected/remote-scripts/ are written from
/// `RemoteScripts` itself and checked on both platforms.
#[test]
fn remote_scripts_match_golden_fixtures() {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../../Fixtures/expected/remote-scripts");
    for (name, script) in [
        ("statTree.sh", remote_scripts::stat_tree()),
        ("hashPaths.sh", remote_scripts::hash_paths()),
        ("probe.sh", remote_scripts::probe()),
        ("commitUpload.sh", remote_scripts::commit_upload()),
        ("tarOut.sh", remote_scripts::tar_out()),
        ("listDirectory.sh", remote_scripts::list_directory()),
        ("loginExec.sh", remote_scripts::login_exec()),
        ("makeDirectories.sh", remote_scripts::make_directories()),
        ("gitState.sh", remote_scripts::git_state()),
    ] {
        let expected = std::fs::read(dir.join(name))
            .unwrap_or_else(|e| panic!("fixture {name}: {e}"));
        assert_eq!(
            script.as_bytes(),
            expected.as_slice(),
            "{name} must match the Swift-emitted fixture byte for byte"
        );
    }
}

#[test]
fn git_state_frames_keep_nul_and_newline_bytes_and_reject_cut_output() {
    let output = b"0 6 0\n/repo\n0 12 2\n## main\0a\nb\0er1 0 0\n";
    let frames = remote_scripts::parse_git_state(output).unwrap();
    let parsed: Vec<_> = frames
        .iter()
        .map(|f| (f.status, f.standard_output.as_slice(), f.standard_error.as_slice()))
        .collect();
    assert_eq!(
        parsed,
        [(0, &b"/repo\n"[..], &b""[..]), (0, b"## main\0a\nb\0", b"er"), (1, b"", b"")]
    );
    assert!(remote_scripts::parse_git_state(&output[..output.len() - 3]).is_none());
    assert!(remote_scripts::parse_git_state(b"0 99 0\nshort").is_none());
}

/// Runs a remote script with the local /bin/sh, as the device would.
/// PITEX_TEST_SH tries another shell.
#[cfg(unix)]
fn run_script(script: &str, root: &Path, input: &[u8]) -> String {
    let shell = std::env::var("PITEX_TEST_SH").unwrap_or_else(|_| "/bin/sh".to_string());
    let mut child = Command::new(shell)
        .args(["-c", script, "pitex"])
        .arg(root)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    use std::io::Write;
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(input)
        .unwrap();
    drop(child.stdin.take());
    let output = child.wait_with_output().unwrap();
    assert_eq!(output.status.code(), Some(0));
    String::from_utf8_lossy(&output.stdout).into_owned()
}

#[cfg(unix)]
#[test]
fn commit_upload_and_probe_scripts_decide_per_file() {
    let base = TempDir::new("script");
    let root = base.join("project");
    let outside = base.join("outside");
    let package = base.join("package");
    for directory in [
        root.clone(),
        outside.clone(),
        package.join("data/fresh"),
        package.join("data/link"),
        root.join("dir.tex"),
    ] {
        std::fs::create_dir_all(&directory).unwrap();
    }
    std::os::unix::fs::symlink(&outside, root.join("link")).unwrap();
    write(&root.join("keep.tex"), "old");
    write(&root.join("moved.tex"), "theirs");
    write(&root.join("same.tex"), "new");
    write(&root.join("taken.tex"), "exists");
    // A lock left by a process that no longer exists is taken over.
    let mut finished = Command::new("/bin/sh")
        .args(["-c", "exit 0"])
        .spawn()
        .unwrap();
    let finished_pid = finished.id();
    finished.wait().unwrap();
    std::fs::create_dir_all(root.join(".pitex-upload.lock")).unwrap();
    write(&root.join(".pitex-upload.lock/pid"), &format!("{finished_pid}\n"));

    let uploads: [(&str, String); 7] = [
        ("keep.tex", sha("old")),
        ("moved.tex", sha("old")),
        ("same.tex", sha("old")),
        ("fresh/one.tex", "-".into()),
        ("taken.tex", "-".into()),
        ("link/in.tex", "-".into()),
        ("dir.tex", "-".into()),
    ];
    let mut expect = String::new();
    for (path, base_hash) in &uploads {
        write(&package.join(format!("data/{path}")), "new");
        expect += &format!("{base_hash} {} {path}\n", sha("new"));
    }
    write(&package.join("expect"), &expect);
    let archive = base.join("upload.tar");
    let status = Command::new("/usr/bin/tar")
        .arg("-cf")
        .arg(&archive)
        .arg("-C")
        .arg(&package)
        .args(["expect", "data"])
        .status()
        .unwrap();
    assert!(status.success());

    let archive_bytes = std::fs::read(&archive).unwrap();
    let output = run_script(&remote_scripts::commit_upload(), &root, &archive_bytes);
    let lines: std::collections::HashSet<&str> = output.split('\n').filter(|l| !l.is_empty()).collect();
    let expected: std::collections::HashSet<&str> = [
        "U/keep.tex",
        "C/moved.tex",
        "S/same.tex",
        "U/fresh/one.tex",
        "C/taken.tex",
        "E/link/in.tex",
        "C/dir.tex",
    ]
    .into_iter()
    .collect();
    assert_eq!(lines, expected);
    assert_eq!(read(&root.join("keep.tex")).as_deref(), Some("new"));
    assert_eq!(
        read(&root.join("moved.tex")).as_deref(),
        Some("theirs"),
        "a changed remote file is never replaced"
    );
    assert_eq!(read(&root.join("fresh/one.tex")).as_deref(), Some("new"));
    assert_eq!(read(&root.join("taken.tex")).as_deref(), Some("exists"));
    assert_eq!(
        std::fs::read_dir(&outside).unwrap().count(),
        0,
        "nothing written through the symlink"
    );
    let leftovers: Vec<String> = walk(&root)
        .into_iter()
        .filter(|p| p.rsplit('/').next().unwrap_or("").starts_with(".pitex-upload"))
        .collect();
    assert_eq!(leftovers, Vec::<String>::new(), "staging, backups and the lock are cleaned up");

    let probed = remote_scripts::parse_probe(&run_script(
        &remote_scripts::probe(),
        &root,
        b"keep.tex\ngone.tex\nnodir/x.tex\nlink/in.tex\ndir.tex\n",
    ));
    let expected_probe: HashMap<String, RemoteFileState> = [
        ("keep.tex".into(), RemoteFileState::File(sha("new"))),
        ("gone.tex".into(), RemoteFileState::Absent),
        ("nodir/x.tex".into(), RemoteFileState::Absent),
        ("link/in.tex".into(), RemoteFileState::Unavailable),
        ("dir.tex".into(), RemoteFileState::Unavailable),
    ]
    .into_iter()
    .collect();
    assert_eq!(probed, expected_probe);
}

/// All files under `dir` as root-relative paths (the leftovers check).
#[cfg(unix)]
fn walk(dir: &Path) -> Vec<String> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(current) = stack.pop() {
        for entry in std::fs::read_dir(&current).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path.clone());
            }
            out.push(path.strip_prefix(dir).unwrap().to_string_lossy().into_owned());
        }
    }
    out
}

#[test]
fn probe_parser_separates_present_absent_and_unavailable() {
    let hash = "b".repeat(64);
    let states = remote_scripts::parse_probe(&format!("H{hash}/a b.tex\nA/gone.tex\nE/locked/x.tex\nHzz/bad\n"));
    let expected: HashMap<String, RemoteFileState> = [
        ("a b.tex".into(), RemoteFileState::File(hash)),
        ("gone.tex".into(), RemoteFileState::Absent),
        ("locked/x.tex".into(), RemoteFileState::Unavailable),
    ]
    .into_iter()
    .collect();
    assert_eq!(states, expected);
}

#[test]
fn mirror_is_found_again_from_any_path_inside() {
    let store = TempDir::new("store");
    let project = RemoteProject::new(
        SshConnection::new("Mac mini", "mini", None, None, None),
        "/Users/me/thesis",
    );
    let mirror = RemoteMirror::prepare(project.clone(), store.path()).unwrap();
    assert_eq!(mirror.root().file_name().unwrap(), "thesis");
    assert_eq!(
        RemoteMirror::containing(&mirror.root().join("ch/one.tex"), store.path())
            .map(|m| m.project),
        Some(project.clone())
    );
    assert_eq!(
        RemoteMirror::prepare(project, store.path())
            .unwrap()
            .directory,
        mirror.directory,
        "same folder, same mirror"
    );
    assert_eq!(
        RemoteMirror::containing(&mirror.directory.join("manifest.json"), store.path()),
        None
    );
    assert_eq!(
        RemoteMirror::containing(Path::new("/tmp/elsewhere.tex"), store.path()),
        None
    );
}

/// Writes an executable test fixture from a child process. A write descriptor held in
/// this multithreaded test process can leak into another thread's fork and make
/// exec fail with ETXTBSY ("Text file busy").
#[cfg(unix)]
fn write_test_executable(path: &Path, body: &str, mode: u32) {
    use std::io::Write;
    let mut child = std::process::Command::new("/bin/sh")
        .args(["-c", "cat > \"$1\" && chmod \"$2\" \"$1\"", "sh"])
        .arg(path)
        .arg(format!("{mode:o}"))
        .env("PATH", "/usr/bin:/bin")
        .stdin(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(body.as_bytes()).unwrap();
    assert!(child.wait().unwrap().success(), "could not write {}", path.display());
}

#[cfg(unix)]
#[test]
fn git_command_waits_for_mirror_transfer() {
    use std::time::{Duration, Instant};
    let directory = TempDir::new("git-queue");
    let remote = directory.join("remote");
    std::fs::create_dir_all(&remote).unwrap();
    let started = directory.join("transfer-started");
    let release = directory.join("release");
    let git_started = directory.join("git-started");
    let executable = directory.join("ssh-fixture");
    let quote = |path: &Path| SshClient::quote(path.to_str().unwrap());
    write_test_executable(&executable, &format!(
        "#!/bin/sh\nfor argument do command=$argument; done\n\
         case \"$command\" in\n\
         *'find . '*) : > {}; count=0; while [ ! -f {} ]; do\n\
         count=$((count+1)); [ \"$count\" -lt 500 ] || exit 9; sleep 0.02; done ;;\n\
         *GIT_TERMINAL_PROMPT=0*) : > {} ;;\n\
         esac\nexec /bin/sh -c \"exec $command\"\n",
        quote(&started), quote(&release), quote(&git_started),
    ), 0o700);
    let mut client = SshClient::new(SshConnection::new("fixture", "fixture", None, None, None));
    client.ssh_executable = executable;
    client.control_directory = None;
    let mirror = RemoteMirror::prepare(
        RemoteProject::new(client.connection.clone(), remote.to_str().unwrap()),
        &directory.join("store"),
    ).unwrap();
    let sync = Arc::new(RemoteSync::new(mirror, client, None));
    let worker = sync.clone();
    let transfer = std::thread::spawn(move || worker.pull());
    let deadline = Instant::now() + Duration::from_secs(5);
    while !started.exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(started.exists(), "transfer did not enter the fixture");
    let worker = sync.clone();
    let root = remote.to_str().unwrap().to_string();
    let git = std::thread::spawn(move || worker.run_git(&root, &["--version".into()]));
    std::thread::sleep(Duration::from_millis(150));
    let overlapped = git_started.exists();
    write(&release, "");
    transfer.join().unwrap().unwrap();
    let result = git.join().unwrap().unwrap();
    assert!(!overlapped, "Git must wait until the transfer completes");
    assert_eq!(result.status, 0, "{}", result.stderr_text());
    assert!(result.stdout_text().starts_with("git version"));
    assert!(git_started.exists());
}

/// A local-shell client whose device user has `home` and logs in with
/// bash, so `home/.bash_profile` runs before login-shell commands. None
/// without bash.
#[cfg(unix)]
fn login_shell_client(directory: &TempDir, home: &Path) -> Option<SshClient> {
    if !Path::new("/bin/bash").exists() {
        return None;
    }
    let executable = directory.join("ssh-login");
    write_test_executable(
        &executable,
        &format!(
            "#!/bin/sh\nexport HOME={} SHELL=/bin/bash GIT_CONFIG_NOSYSTEM=1\nunset GIT_SSH GIT_SSH_COMMAND\n\
             for argument do command=$argument; done\nexec /bin/sh -c \"exec $command\"\n",
            SshClient::quote(home.to_str().unwrap())
        ),
        0o700,
    );
    let mut client = SshClient::new(SshConnection::new("lab", "lab", None, None, None));
    client.ssh_executable = executable;
    client.control_directory = None;
    Some(transport(client))
}

#[cfg(unix)]
fn git_in(dir: &Path, args: &[&str]) {
    let status = Command::new("git").args(args).current_dir(dir).env("GIT_CONFIG_NOSYSTEM", "1").status().unwrap();
    assert!(status.success(), "git {args:?}");
}

/// A login profile that prints (`module load` on a cluster), with or
/// without a final newline, adds nothing to what Git sends back: the Git
/// panel's frames, a file's HEAD bytes for the gutter, and `which`.
#[cfg(unix)]
#[test]
fn a_login_profile_that_prints_leaves_git_output_alone() {
    let directory = TempDir::new("noisy-profile");
    let repo = directory.join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    let bytes: &[u8] = b"line\r\n\0binary\xff\nno final newline";
    std::fs::write(repo.join("data.bin"), bytes).unwrap();
    git_in(&repo, &["init", "-q"]);
    git_in(&repo, &["add", "data.bin"]);
    git_in(&repo, &["-c", "user.name=a", "-c", "user.email=a@b", "commit", "-q", "-m", "x"]);
    let home = directory.join("home");
    for profile in ["echo 'Loading texlive/2026'\n", "printf 'quota 42%%'\n"] {
        write(&home.join(".bash_profile"), profile);
        let Some(client) = login_shell_client(&directory, &home) else { return };
        let frames = client.read_git_state(repo.to_str().unwrap()).unwrap();
        assert_eq!(frames.len(), 3, "{profile}");
        assert_eq!(frames[0].stdout_text().trim(), std::fs::canonicalize(&repo).unwrap().to_str().unwrap());
        let head = client.run_git(repo.to_str().unwrap(), &["show".into(), "HEAD:./data.bin".into()]).unwrap();
        assert_eq!(head.status, 0, "{}", head.stderr_text());
        assert_eq!(head.standard_output, bytes, "{profile}");
        let git = client.which("git").unwrap().unwrap();
        assert!(git.starts_with('/') && git.ends_with("/git"), "{git:?}");
    }
}

/// Git on the device reaches the remote with the ssh command git itself
/// would use there — `GIT_SSH_COMMAND`, else `core.sshCommand` (a deploy
/// key), else `GIT_SSH`, else `ssh` — still in batch mode, with quoted
/// values and spaces intact. `plink` has its own batch option, and a
/// "simple" ssh takes none.
#[cfg(unix)]
#[test]
fn git_on_the_device_uses_the_ssh_command_git_would_pick() {
    let directory = TempDir::new("git-ssh-command");
    let repo = directory.join("repo");
    let bin = directory.join("bin dir");
    let log = directory.join("ssh.log");
    std::fs::create_dir_all(&repo).unwrap();
    std::fs::create_dir_all(&bin).unwrap();
    for name in ["ssh", "deploy-ssh", "env-ssh", "plain ssh", "plink"] {
        write_test_executable(
            &bin.join(name),
            &format!(
                "#!/bin/sh\nline=\"${{0##*/}}\"\nfor a do line=\"$line|$a\"; done\nprintf '%s\\n' \"$line\" >> {}\nexit 1\n",
                SshClient::quote(log.to_str().unwrap())
            ),
            0o755,
        );
    }
    git_in(&repo, &["init", "-q"]);
    git_in(&repo, &["remote", "add", "origin", "git@example.invalid:me/paper.git"]);
    let quoted_bin = SshClient::quote(bin.to_str().unwrap());
    let home = directory.join("home");
    let path = format!("export PATH={quoted_bin}:$PATH\n");
    let deploy = format!("{quoted_bin}/deploy-ssh -i '/k/my key'");
    let plink = format!("\"{}/plink\" -i /k/key.ppk", bin.display());
    let git_ssh = |name: &str| format!("{path}export GIT_SSH={}\n", SshClient::quote(bin.join(name).to_str().unwrap()));
    let batch = "|-o|BatchMode=yes|";
    // Profile, `core.sshCommand`, `ssh.variant`, the expected start and options.
    let cases = [
        (format!("{path}export GIT_SSH_COMMAND=\"{quoted_bin}/env-ssh -F '/k/a b'\"\n"), deploy.as_str(), "", "env-ssh|-F|/k/a b|", batch),
        (path.clone(), &deploy, "", "deploy-ssh|-i|/k/my key|", batch),
        (git_ssh("plain ssh"), "", "", "plain ssh|", batch),
        (path.clone(), "", "", "ssh|", batch),
        (path.clone(), &plink, "", "plink|-i|/k/key.ppk|", "|-batch|"),
        (git_ssh("plink"), "", "", "plink|", "|-batch|"),
        (path.clone(), "deploy-ssh", "simple", "deploy-ssh|", ""),
    ];
    for (profile, command, variant, expected, options) in cases {
        let _ = std::fs::remove_file(&log);
        write(&home.join(".bash_profile"), &profile);
        for (key, value) in [("core.sshCommand", command), ("ssh.variant", variant)] {
            if value.is_empty() {
                let _ = Command::new("git").args(["config", "--unset", key]).current_dir(&repo).status();
            } else {
                git_in(&repo, &["config", key, value]);
            }
        }
        let Some(client) = login_shell_client(&directory, &home) else { return };
        let result = client.run_git(repo.to_str().unwrap(), &["ls-remote".into(), "origin".into()]).unwrap();
        assert_ne!(result.status, 0);
        let used = read(&log).unwrap_or_default();
        let reached = |line: &&str| {
            let rest = line.strip_prefix(expected).and_then(|rest| {
                format!("|{rest}").strip_suffix("|git@example.invalid|git-upload-pack 'me/paper.git'").map(str::to_owned)
            });
            rest.is_some_and(|rest| if options.is_empty() { rest.is_empty() } else { format!("{rest}|").contains(options) })
        };
        assert!(used.lines().any(|line| reached(&line)), "expected {expected:?} {options:?} in {used:?}");
    }
}

/// PITEX_TEST_SSH_SESSION=1 runs the fixture clients over persistent
/// sessions: the same suite then checks both transports.
#[cfg(unix)]
fn transport(client: SshClient) -> SshClient {
    if std::env::var("PITEX_TEST_SSH_SESSION").is_ok_and(|value| value == "1") {
        client.with_sessions()
    } else {
        client
    }
}

/// A client whose "ssh" runs the command on this machine: the production
/// remote scripts against a local folder.
#[cfg(unix)]
fn local_shell_client(directory: &TempDir) -> SshClient {
    let executable = directory.join("ssh-local");
    // Written by a child process: a write fd held here while another test
    // thread forks makes exec fail with ETXTBSY.
    write_test_executable(
        &executable,
        "#!/bin/sh\nfor argument do command=$argument; done\nexec /bin/sh -c \"exec $command\"\n",
        0o700,
    );
    let mut client = SshClient::new(SshConnection::new("fixture", "fixture", None, None, None));
    client.ssh_executable = executable;
    client.control_directory = None;
    transport(client)
}

/// R03: a mirror edit that keeps the file's size and modification time
/// (a timestamp-preserving copy or restore) must still be compared by its
/// bytes before a pull replaces or deletes it.
#[cfg(unix)]
#[test]
fn pull_keeps_mirror_edit_that_preserves_size_and_mtime() {
    let directory = TempDir::new("stale-cache");
    let remote = directory.join("remote");
    write(&remote.join("edited.tex"), "base");
    write(&remote.join("removed.tex"), "base");
    let client = local_shell_client(&directory);
    let mirror = RemoteMirror::prepare(
        RemoteProject::new(client.connection.clone(), remote.to_str().unwrap()),
        &directory.join("store"),
    )
    .unwrap();
    let sync = RemoteSync::new(mirror.clone(), client, None);
    sync.pull().unwrap();
    sync.pull().unwrap(); // caches size+mtime → hash of "base"
    for name in ["edited.tex", "removed.tex"] {
        let url = mirror.root().join(name);
        let modified = std::fs::metadata(&url).unwrap().modified().unwrap();
        write(&url, "mine");
        std::fs::File::options().write(true).open(&url).unwrap().set_modified(modified).unwrap();
    }
    write(&remote.join("edited.tex"), "device");
    std::fs::remove_file(remote.join("removed.tex")).unwrap();
    let report = sync.pull().unwrap();
    assert_eq!(read(&mirror.root().join("edited.tex")).as_deref(), Some("mine"));
    assert_eq!(read(&mirror.root().join("removed.tex")).as_deref(), Some("mine"));
    assert_eq!(report.conflicts, ["edited.tex", "removed.tex"]);
}

/// A remote project of `files` pulled into its mirror through the local
/// shell, with the device's `out` folder read-only so a Clean of anything
/// in it fails there. None when this user ignores folder permissions.
#[cfg(unix)]
fn clean_fixture(directory: &TempDir, files: &[(&str, &str)]) -> Option<(PathBuf, RemoteMirror, RemoteSync)> {
    use std::os::unix::fs::PermissionsExt;
    let remote = directory.join("remote");
    for (name, text) in files {
        write(&remote.join(name), text);
    }
    let client = local_shell_client(directory);
    let mirror = RemoteMirror::prepare(
        RemoteProject::new(client.connection.clone(), remote.to_str().unwrap()),
        &directory.join("store"),
    )
    .unwrap();
    let sync = RemoteSync::new(mirror.clone(), client, None);
    sync.pull().unwrap();
    let out = remote.join("out");
    std::fs::set_permissions(&out, std::fs::Permissions::from_mode(0o555)).unwrap();
    if std::fs::write(out.join(".probe"), "").is_ok() {
        std::fs::set_permissions(&out, std::fs::Permissions::from_mode(0o755)).unwrap();
        return None;
    }
    Some((remote, mirror, sync))
}

/// MAC-21: an output the device could not remove and that is still in the
/// mirror keeps its baseline, so the device's next build downloads
/// without a conflict.
#[cfg(unix)]
#[test]
fn failed_clean_keeps_the_baseline_of_an_output_still_here() {
    use std::os::unix::fs::PermissionsExt;
    let directory = TempDir::new("clean-kept");
    let Some((remote, mirror, sync)) = clean_fixture(&directory, &[("out/main.pdf", "P1")]) else { return };
    let error = sync.remove_build_outputs(&["out/main.pdf".to_string()]).unwrap_err().to_string();
    std::fs::set_permissions(remote.join("out"), std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(error.contains("out/main.pdf"), "{error}");
    write(&remote.join("out/main.pdf"), "P2");
    let report = sync.pull().unwrap();
    assert!(report.conflicts.is_empty(), "{:?}", report.conflicts);
    assert_eq!(report.downloaded, ["out/main.pdf"]);
    assert_eq!(read(&mirror.root().join("out/main.pdf")).as_deref(), Some("P2"));
}

/// Removed here, kept on the device: the record goes, and the device's
/// copy is downloaded again. Removed on the device, kept here: the next
/// pull finishes the removal instead of uploading the old output later.
#[cfg(unix)]
#[test]
fn clean_bookkeeping_follows_what_is_still_here() {
    use std::os::unix::fs::PermissionsExt;
    let directory = TempDir::new("clean-split");
    let Some((remote, mirror, sync)) = clean_fixture(&directory, &[("out/main.pdf", "P1"), ("main.log", "L1")]) else {
        return;
    };
    std::fs::remove_file(mirror.root().join("out/main.pdf")).unwrap();
    let error = sync
        .remove_build_outputs(&["out/main.pdf".to_string(), "main.log".to_string()])
        .unwrap_err()
        .to_string();
    std::fs::set_permissions(remote.join("out"), std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(error.contains("out/main.pdf") && !error.contains("main.log"), "{error}");
    let report = sync.pull().unwrap();
    assert!(report.conflicts.is_empty(), "{:?}", report.conflicts);
    assert_eq!(report.downloaded, ["out/main.pdf"]);
    assert_eq!(report.deleted, ["main.log"]);
    assert!(!mirror.root().join("main.log").exists());
}

/// Clean while the device cannot be reached: the outputs removed here
/// leave the records anyway, so the device's next build downloads them
/// instead of turning them into conflicts, and nothing made here goes.
#[cfg(unix)]
#[test]
fn clean_while_the_device_is_unreachable_leaves_no_conflicts() {
    let directory = TempDir::new("clean-offline");
    let remote = directory.join("remote");
    for (name, text) in [("main.tex", "\\include{ch1}\n"), ("ch1.tex", "one\n"), ("main.pdf", "P1"), ("main.aux", "A1"), ("ch1.aux", "C1")] {
        write(&remote.join(name), text);
    }
    let offline = directory.join("offline");
    let executable = directory.join("ssh-offline");
    write_test_executable(
        &executable,
        &format!(
            "#!/bin/sh\nif [ -e {} ]; then echo 'ssh: connect to host lab port 22: Network is unreachable' >&2; exit 255; fi\n\
             for argument do command=$argument; done\nexec /bin/sh -c \"exec $command\"\n",
            SshClient::quote(offline.to_str().unwrap())
        ),
        0o700,
    );
    let mut client = SshClient::new(SshConnection::new("lab", "lab", None, None, None));
    client.ssh_executable = executable;
    client.control_directory = None;
    let mirror = RemoteMirror::prepare(RemoteProject::new(client.connection.clone(), remote.to_str().unwrap()), &directory.join("store")).unwrap();
    let sync = RemoteSync::new(mirror.clone(), client, None);
    sync.pull().unwrap();
    let outputs = ["main.pdf", "main.aux", "ch1.aux"].map(String::from);
    for output in &outputs {
        std::fs::remove_file(mirror.root().join(output)).unwrap();
    }
    write(&offline, "");
    let error = sync.remove_build_outputs(&outputs).unwrap_err().to_string();
    assert!(error.contains("Network is unreachable"), "{error}");
    std::fs::remove_file(&offline).unwrap();
    for (name, text) in [("main.pdf", "P2"), ("main.aux", "A2"), ("ch1.aux", "C2")] {
        write(&remote.join(name), text);
    }
    write(&mirror.root().join("notes.tex"), "mine\n");
    let report = sync.pull().unwrap();
    assert!(report.conflicts.is_empty(), "{:?}", report.conflicts);
    assert_eq!(report.downloaded, ["ch1.aux", "main.aux", "main.pdf"]);
    assert!(report.deleted.is_empty(), "{:?}", report.deleted);
    assert_eq!(read(&mirror.root().join("main.pdf")).as_deref(), Some("P2"));
    assert_eq!(read(&mirror.root().join("notes.tex")).as_deref(), Some("mine\n"));
    assert_eq!(read(&mirror.root().join("main.tex")).as_deref(), Some("\\include{ch1}\n"));
}

/// R5M-02: fetch reports the file it placed in the mirror by identity:
/// the new file, not the one it replaced.
#[cfg(unix)]
#[test]
fn fetch_reports_the_file_it_placed() {
    let directory = TempDir::new("fetch-identity");
    let remote = directory.join("remote");
    write(&remote.join("main.tex"), "doc");
    let client = local_shell_client(&directory);
    let mirror = RemoteMirror::prepare(
        RemoteProject::new(client.connection.clone(), remote.to_str().unwrap()),
        &directory.join("store"),
    )
    .unwrap();
    let sync = RemoteSync::new(mirror.clone(), client, None);
    sync.pull().unwrap();
    write(&remote.join("main.pdf"), "%PDF-device");
    let local = mirror.root().join("main.pdf");
    write(&local, "%PDF-old");
    let before = build_core::file_identity(&local).unwrap().unwrap().0;
    let (fetched, placed) = sync.fetch(&["main.pdf".to_string(), "absent.aux".to_string()]).unwrap();
    assert_eq!(fetched, ["main.pdf"]);
    let now = build_core::file_identity(&local).unwrap().unwrap().0;
    assert_eq!(placed.into_iter().collect::<Vec<_>>(), [now]);
    assert_ne!(now, before);
    assert_eq!(read(&local).as_deref(), Some("%PDF-device"));
}

/// The remote executor hands the orchestrator what its fetch placed, also
/// after a failed stage, so a failed remote build owns only those files.
#[cfg(unix)]
#[test]
fn a_remote_build_reports_the_outputs_it_placed() {
    let directory = TempDir::new("placed-outputs");
    let remote = directory.join("remote");
    write(&remote.join("main.tex"), "doc");
    let client = local_shell_client(&directory);
    let mirror = RemoteMirror::prepare(
        RemoteProject::new(client.connection.clone(), remote.to_str().unwrap()),
        &directory.join("store"),
    )
    .unwrap();
    let sync = Arc::new(RemoteSync::new(mirror.clone(), client, None));
    sync.pull().unwrap();
    let executor = RemoteBuildExecutor::new(sync.clone());
    executor.set_outputs(vec!["main.pdf".to_string(), "absent.aux".to_string()], None);
    let plan = build_core::DirectCommandPlan::new(
        "/bin/sh",
        vec!["-c".to_string(), "printf '%%PDF-partial' > main.pdf; exit 1".to_string()],
        build_core::WorkingDirectoryPolicy::ProjectRoot,
        build_core::EnvironmentPolicy::Inherit { overrides: HashMap::new() },
    )
    .unwrap();
    let request = build_core::BuildProcessRequest {
        build_id: build_core::BuildID::new("placed").unwrap(),
        stage_index: 0,
        command: build_core::BuildProcessCommand::Direct(plan),
        project_root: mirror.root(),
        source_directory: mirror.root(),
    };
    let result = build_core::BuildProcessExecuting::execute(&executor, &request, &mut |_| {}).unwrap();
    assert_eq!(result.exit_code, 1);
    let local = build_core::file_identity(&mirror.root().join("main.pdf")).unwrap().unwrap().0;
    assert_eq!(result.placed_outputs, Some([local].into_iter().collect()));
}

/// A local-shell "ssh" whose `sha256sum` appends every file it is given to
/// `<directory>/hashed` and whose every invocation appends to
/// `<directory>/spawned`: what a pull read on the device, and how often.
#[cfg(unix)]
fn hash_logging_client(directory: &TempDir) -> SshClient {
    let shims = directory.join("shims");
    std::fs::create_dir_all(&shims).unwrap();
    let quote = |path: &Path| SshClient::quote(path.to_str().unwrap());
    write_test_executable(&shims.join("sha256sum"), &format!(
        "#!/bin/sh\nfor f do printf '%s\\n' \"$f\" >> {log}; done\nexec /usr/bin/sha256sum \"$@\"\n",
        log = quote(&directory.join("hashed")),
    ), 0o700);
    let executable = directory.join("ssh-logging");
    write_test_executable(&executable, &format!(
        "#!/bin/sh\nfor argument do command=$argument; done\necho >> {spawned}\nPATH={shims}:$PATH exec /bin/sh -c \"exec $command\"\n",
        spawned = quote(&directory.join("spawned")),
        shims = quote(&shims),
    ), 0o700);
    let mut client = SshClient::new(SshConnection::new("fixture", "fixture", None, None, None));
    client.ssh_executable = executable;
    client.control_directory = None;
    transport(client)
}

/// Saves and builds over persistent sessions open one connection per
/// session kind: one for commands, one for the build terminal. Each line
/// in `spawned` is one ssh process, so one handshake with a real ssh.
#[cfg(unix)]
#[test]
fn sessions_carry_saves_and_builds_over_one_connection_each() {
    let directory = TempDir::new("sessions");
    let remote = directory.join("remote");
    write(&remote.join("main.tex"), "base\n");
    let client = hash_logging_client(&directory).with_sessions();
    let mirror = RemoteMirror::prepare(
        RemoteProject::new(client.connection.clone(), remote.to_str().unwrap()),
        &directory.join("store"),
    )
    .unwrap();
    let sync = Arc::new(RemoteSync::new(mirror.clone(), client, None));
    sync.pull().unwrap();
    for index in 0..5 {
        let text = format!("save {index}\n");
        write(&mirror.root().join("main.tex"), &text);
        assert_eq!(sync.push().unwrap().uploaded, ["main.tex"]);
        sync.verify_uploaded(&HashMap::from([("main.tex".to_string(), sha(&text))])).unwrap();
        assert_eq!(read(&remote.join("main.tex")).as_deref(), Some(text.as_str()));
    }
    let executor = RemoteBuildExecutor::new(sync.clone());
    let pdf = ".pitex-live/main/main.pdf";
    executor.set_outputs(vec![pdf.to_string()], Some(pdf.to_string()));
    for index in 0..3 {
        let plan = build_core::DirectCommandPlan::new(
            "/bin/sh",
            vec![
                "-c".to_string(),
                r#"echo "pass $1"; echo warn >&2; printf '%%PDF-%s' "$1" > .pitex-live/main/main.pdf; exit 2"#.to_string(),
                "sh".to_string(),
                index.to_string(),
            ],
            build_core::WorkingDirectoryPolicy::ProjectRoot,
            build_core::EnvironmentPolicy::Inherit { overrides: HashMap::new() },
        )
        .unwrap();
        let request = build_core::BuildProcessRequest {
            build_id: build_core::BuildID::new(&format!("b{index}")).unwrap(),
            stage_index: 0,
            command: build_core::BuildProcessCommand::Direct(plan),
            project_root: mirror.root(),
            source_directory: mirror.root(),
        };
        let text = Mutex::new(String::new());
        let result = build_core::BuildProcessExecuting::execute(&executor, &request, &mut |output| {
            text.lock().unwrap().push_str(&String::from_utf8_lossy(&output.bytes));
        })
        .unwrap();
        let text = text.into_inner().unwrap();
        assert_eq!(result.exit_code, 2, "{text}");
        assert!(text.contains(&format!("pass {index}")) && text.contains("warn"), "{text}");
        assert_eq!(read(&mirror.root().join(pdf)), Some(format!("%PDF-{index}")));
    }
    let spawned = read(&directory.join("spawned")).unwrap_or_default().lines().count();
    assert_eq!(spawned, 2, "one command session and one build session");
    // A clone with other ssh settings never borrows these logins.
    let mut other = sync.client.clone();
    other.ssh_executable = PathBuf::from("/bin/false");
    assert_eq!(other.run("true", &[], None, None).unwrap().status, 1, "it ran its own ssh");
}

/// A command session moves stdin and stdout byte for byte in both
/// directions at once, and a command that stops reading early leaves the
/// session in step for the next one.
#[cfg(unix)]
#[test]
fn session_commands_stream_large_input_and_output_exactly() {
    let directory = TempDir::new("session-stream");
    std::fs::create_dir_all(directory.path()).unwrap();
    let client = hash_logging_client(&directory).with_sessions();
    let input: Vec<u8> = (0..5_000_000u32).map(|i| (i.wrapping_mul(2654435761) >> 11) as u8).collect();
    let echoed = client.run("cat; echo done >&2; exit 4", &[], Some(&input), None).unwrap();
    assert_eq!(echoed.status, 4);
    assert!(echoed.standard_output == input, "stdout came back byte for byte");
    assert_eq!(echoed.stderr_text(), "done\n");
    let early = client.run("head -c 10 >/dev/null; echo early", &[], Some(&input), None).unwrap();
    assert_eq!(early.stdout_text(), "early\n");
    let file = directory.join("out.bin");
    client.run(r#"cat"#, &[], Some(&input), Some(&file)).unwrap();
    assert!(std::fs::read(&file).unwrap() == input, "an output file gets the same bytes");
    let unwritable = directory.join("missing/out.bin");
    assert!(client.run("cat", &[], Some(&input), Some(&unwritable)).is_err());
    assert_eq!(client.run(r#"printf '%s' "$1""#, &["after".to_string()], None, None).unwrap().stdout_text(), "after");
    let spawned = read(&directory.join("spawned")).unwrap_or_default().lines().count();
    assert_eq!(spawned, 1, "one session carried all of it");
}

/// Cancelling a build while its dispatch is still logging in a command
/// session stops that login too: the build ends at once, not after it.
#[cfg(unix)]
#[test]
fn session_cancel_stops_a_slow_dispatch_login() {
    let directory = TempDir::new("session-slow-login");
    let remote = directory.join("remote");
    write(&remote.join("main.tex"), "base\n");
    let executable = directory.join("ssh-slow-commands");
    // Only the command server's login is slow; the terminal starts at once.
    write_test_executable(&executable, "#!/bin/sh\nfor argument do command=$argument; done\ncase \"$command\" in *'while read -r c i'*) [ -e \"$SLOW\" ] && sleep 10 </dev/null >/dev/null 2>&1 ;; esac\nexec /bin/sh -c \"exec $command\"\n", 0o700);
    let mut client = SshClient::new(SshConnection::new("fixture", "fixture", None, None, None));
    client.ssh_executable = executable;
    client.control_directory = None;
    let client = client.with_sessions();
    let mirror = RemoteMirror::prepare(
        RemoteProject::new(client.connection.clone(), remote.to_str().unwrap()),
        &directory.join("store"),
    )
    .unwrap();
    std::env::set_var("SLOW", directory.join("slow"));
    let sync = Arc::new(RemoteSync::new(mirror.clone(), client.clone(), None));
    sync.pull().unwrap();
    // The pull's command session goes; the next one logs in slowly.
    sync.client.hold_sessions();
    sync.client.release_sessions();
    std::thread::sleep(std::time::Duration::from_millis(700));
    write(&directory.join("slow"), "");
    let scope = Arc::new(remote_core::CancelScope::new());
    let canceller = scope.clone();
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(500));
        canceller.cancel();
    });
    let started = std::time::Instant::now();
    let result = client.stream("echo never", &[], true, &scope, &mut |_, _| {});
    assert!(matches!(result, Err(remote_core::SshError::Cancelled)), "{result:?}");
    assert!(started.elapsed() < std::time::Duration::from_secs(3), "{:?}", started.elapsed());
}

/// A build's terminal output reaches the log as it is written, not when
/// more follows: the first line arrives while the job still sleeps. (The
/// fake ssh's job outlives the kill and holds the pipe; a real ssh's does
/// not, see `session_live`.)
#[cfg(unix)]
#[test]
fn session_build_output_arrives_before_the_job_ends() {
    let directory = TempDir::new("session-cancel");
    let remote = directory.join("remote");
    write(&remote.join("main.tex"), "base\n");
    let client = local_shell_client(&directory).with_sessions();
    let mirror = RemoteMirror::prepare(
        RemoteProject::new(client.connection.clone(), remote.to_str().unwrap()),
        &directory.join("store"),
    )
    .unwrap();
    let sync = Arc::new(RemoteSync::new(mirror.clone(), client, None));
    sync.pull().unwrap();
    let executor = RemoteBuildExecutor::new(sync.clone());
    let plan = build_core::DirectCommandPlan::new(
        "/bin/sh",
        vec!["-c".to_string(), "echo started; sleep 5".to_string()],
        build_core::WorkingDirectoryPolicy::ProjectRoot,
        build_core::EnvironmentPolicy::Inherit { overrides: HashMap::new() },
    )
    .unwrap();
    let request = build_core::BuildProcessRequest {
        build_id: build_core::BuildID::new("b1").unwrap(),
        stage_index: 0,
        command: build_core::BuildProcessCommand::Direct(plan),
        project_root: mirror.root(),
        source_directory: mirror.root(),
    };
    let started = std::time::Instant::now();
    let mut first_line = None;
    let result = build_core::BuildProcessExecuting::execute(&executor, &request, &mut |output| {
        if first_line.is_none() && String::from_utf8_lossy(&output.bytes).contains("started") {
            first_line = Some(started.elapsed());
            build_core::BuildProcessExecuting::cancel(&executor, &request.build_id);
        }
    })
    .unwrap();
    assert_eq!(result.exit_code, 130);
    // A cancelled remote build placed nothing here: nothing at its outputs is its own.
    assert_eq!(result.placed_outputs, Some(Default::default()));
    let first_line = first_line.expect("the job's output arrived");
    assert!(first_line < std::time::Duration::from_secs(3), "{first_line:?}");
}

/// Files `pull` handed to the device's hasher since the last call, and
/// clears the log.
#[cfg(unix)]
fn take_hashed(directory: &TempDir) -> Vec<String> {
    let log = directory.join("hashed");
    let mut files: Vec<String> = read(&log)
        .unwrap_or_default()
        .lines()
        .map(|line| line.trim_start_matches("./").to_string())
        .collect();
    let _ = std::fs::remove_file(&log);
    files.sort();
    files
}

/// An idle pull reads no file on the device again: unchanged files keep
/// their hash from the last pull. An edit that keeps the size and restores
/// the modification time still moves the ctime, so it is hashed and taken.
#[cfg(unix)]
#[test]
fn pull_rehashes_only_changed_remote_files() {
    let directory = TempDir::new("stat-cache");
    let remote = directory.join("remote");
    let names: Vec<String> = (0..20).map(|i| format!("sec{i:02}.tex")).collect();
    for name in &names {
        write(&remote.join(name), "base");
    }
    let client = hash_logging_client(&directory);
    let mirror = RemoteMirror::prepare(
        RemoteProject::new(client.connection.clone(), remote.to_str().unwrap()),
        &directory.join("store"),
    )
    .unwrap();
    let sync = RemoteSync::new(mirror.clone(), client, None);
    // Past the racy window: a file changed within the last seconds is
    // never trusted by its stat.
    std::thread::sleep(std::time::Duration::from_secs(3));
    assert_eq!(sync.pull().unwrap().downloaded.len(), 20);
    assert_eq!(take_hashed(&directory), names);
    assert!(sync.pull().unwrap().downloaded.is_empty());
    assert_eq!(take_hashed(&directory), Vec::<String>::new(), "an idle pull rehashed files");
    let edited = remote.join("sec07.tex");
    let modified = std::fs::metadata(&edited).unwrap().modified().unwrap();
    write(&edited, "edit");
    std::fs::File::options().write(true).open(&edited).unwrap().set_modified(modified).unwrap();
    let report = sync.pull().unwrap();
    assert_eq!(take_hashed(&directory), ["sec07.tex"]);
    assert_eq!(report.downloaded, ["sec07.tex"]);
    assert_eq!(read(&mirror.root().join("sec07.tex")).as_deref(), Some("edit"));
}

/// A device name that is not UTF-8 comes back lossy and cannot be hashed
/// by that name: the pull still takes every other file, on every pull.
#[cfg(target_os = "linux")]
#[test]
fn pull_survives_a_device_name_that_is_not_utf8() {
    use std::os::unix::ffi::OsStrExt;
    let directory = TempDir::new("stat-latin1");
    let remote = directory.join("remote");
    write(&remote.join("main.tex"), "base");
    std::fs::write(remote.join(std::ffi::OsStr::from_bytes(b"caf\xe9.tex")), "latin1").unwrap();
    let client = hash_logging_client(&directory);
    let mirror = RemoteMirror::prepare(
        RemoteProject::new(client.connection.clone(), remote.to_str().unwrap()),
        &directory.join("store"),
    )
    .unwrap();
    let sync = RemoteSync::new(mirror.clone(), client, None);
    assert_eq!(sync.pull().unwrap().downloaded, ["main.tex"]);
    assert_eq!(read(&mirror.root().join("main.tex")).as_deref(), Some("base"));
    assert!(sync.pull().unwrap().downloaded.is_empty());
}

/// A listed file deleted before the hashing session reaches it is only
/// missing from the hashes: the files that are still there hash.
#[cfg(unix)]
#[test]
fn hash_paths_skips_a_file_deleted_since_the_listing() {
    let directory = TempDir::new("hash-vanished");
    let remote = directory.join("remote");
    write(&remote.join("main.tex"), "base");
    let client = hash_logging_client(&directory);
    let result = client
        .run_checked(
            &remote_scripts::hash_paths(),
            &[remote.to_str().unwrap().to_string()],
            Some(b"./.main.tex.swp\n./main.tex\n"),
            None,
        )
        .unwrap();
    let hashes = remote_scripts::parse_hashes(&result.stdout_text());
    assert_eq!(hashes.keys().collect::<Vec<_>>(), ["main.tex"]);
}

/// A client whose device runs `shim` in place of `tool`: `shim` runs first
/// when the tool is handed `ckpt.tmp`, then the real tool.
#[cfg(unix)]
fn shimmed_client(directory: &TempDir, tool: &str, shim: &str) -> Option<SshClient> {
    let real = Command::new("/bin/sh").args(["-c", "command -v \"$1\"", "sh", tool]).output().unwrap();
    let real = String::from_utf8(real.stdout).unwrap().trim().to_string();
    if !real.starts_with('/') {
        return None;
    }
    let shims = directory.join("shims");
    std::fs::create_dir_all(&shims).unwrap();
    write_test_executable(
        &shims.join(tool),
        &format!("#!/bin/sh\ncase \" $* \" in *ckpt.tmp*) {shim} ;; esac\nexec {real} \"$@\"\n"),
        0o700,
    );
    let executable = directory.join("ssh-shimmed");
    write_test_executable(
        &executable,
        &format!(
            "#!/bin/sh\nfor argument do command=$argument; done\nPATH={}:$PATH exec /bin/sh -c \"exec $command\"\n",
            SshClient::quote(shims.to_str().unwrap())
        ),
        0o700,
    );
    let mut client = SshClient::new(SshConnection::new("lab", "lab", None, None, None));
    client.ssh_executable = executable;
    client.control_directory = None;
    Some(transport(client))
}

/// A temporary file a job on the device removes while the device lists or
/// hashes the folder is absent; the rest of the pull goes on. A hasher that
/// fails another way still fails the pull, and nothing here goes.
#[cfg(unix)]
#[test]
fn a_file_that_vanishes_while_the_device_lists_it_is_absent() {
    for tool in ["stat", "sha256sum"] {
        let directory = TempDir::new(&format!("vanish-{tool}"));
        let remote = directory.join("remote");
        for name in ["main.tex", "a.tex", "ckpt.tmp"] {
            write(&remote.join(name), name);
        }
        let remove = format!("rm -f {}", SshClient::quote(remote.join("ckpt.tmp").to_str().unwrap()));
        let Some(client) = shimmed_client(&directory, tool, &remove) else { return };
        let mirror = RemoteMirror::prepare(RemoteProject::new(client.connection.clone(), remote.to_str().unwrap()), &directory.join("store")).unwrap();
        let report = RemoteSync::new(mirror.clone(), client, None).pull().unwrap();
        assert_eq!(report.downloaded, ["a.tex", "main.tex"], "{tool}");
        assert!(report.failed.is_empty(), "{tool}: {:?}", report.failed);
        assert!(!mirror.root().join("ckpt.tmp").exists());
    }
    let directory = TempDir::new("vanish-killed");
    let remote = directory.join("remote");
    write(&remote.join("main.tex"), "v1");
    let Some(client) = shimmed_client(&directory, "sha256sum", "kill -KILL $$") else { return };
    let mirror = RemoteMirror::prepare(RemoteProject::new(client.connection.clone(), remote.to_str().unwrap()), &directory.join("store")).unwrap();
    let sync = RemoteSync::new(mirror.clone(), client, None);
    sync.pull().unwrap();
    write(&remote.join("main.tex"), "v2");
    write(&remote.join("ckpt.tmp"), "x");
    assert!(sync.pull().is_err());
    assert_eq!(read(&mirror.root().join("main.tex")).as_deref(), Some("v1"));
}

/// A file changed within the device's last seconds can still change again
/// in the same timestamp tick: its stat is not trusted on the next pull.
#[cfg(unix)]
#[test]
fn pull_does_not_trust_a_racy_stat() {
    let directory = TempDir::new("stat-racy");
    let remote = directory.join("remote");
    write(&remote.join("main.tex"), "base");
    let client = hash_logging_client(&directory);
    let mirror = RemoteMirror::prepare(
        RemoteProject::new(client.connection.clone(), remote.to_str().unwrap()),
        &directory.join("store"),
    )
    .unwrap();
    let sync = RemoteSync::new(mirror, client, None);
    sync.pull().unwrap();
    take_hashed(&directory);
    sync.pull().unwrap();
    assert_eq!(take_hashed(&directory), ["main.tex"]);
}

/// `cargo test --release -p remote-core --test remote_core pull_perf_large_tree -- --ignored --nocapture`:
/// times an idle pull over a 300-file, ~900 MiB device tree.
#[cfg(unix)]
#[test]
#[ignore]
fn pull_perf_large_tree() {
    use std::time::Instant;
    let directory = TempDir::new("stat-perf");
    let remote = directory.join("remote");
    let figure: Vec<u8> = (0..30u32 << 20).map(|i| (i.wrapping_mul(2654435761) >> 13) as u8).collect();
    for i in 0..30 {
        std::fs::create_dir_all(remote.join("fig")).unwrap();
        let mut bytes = figure.clone();
        bytes[0] = i as u8;
        std::fs::write(remote.join(format!("fig/plot{i:02}.pdf")), bytes).unwrap();
    }
    for i in 0..270 {
        write(&remote.join(format!("tex/sec{i:03}.tex")), &format!("\\section{{{i}}}\n").repeat(200));
    }
    let client = hash_logging_client(&directory);
    let mirror = RemoteMirror::prepare(
        RemoteProject::new(client.connection.clone(), remote.to_str().unwrap()),
        &directory.join("store"),
    )
    .unwrap();
    let sync = RemoteSync::new(mirror, client, None);
    std::thread::sleep(std::time::Duration::from_secs(3));
    sync.pull().unwrap();
    take_hashed(&directory);
    for run in 0..5 {
        let _ = std::fs::remove_file(directory.join("spawned"));
        let started = Instant::now();
        sync.pull().unwrap();
        let elapsed = started.elapsed();
        let hashed = take_hashed(&directory);
        let bytes: u64 = hashed
            .iter()
            .map(|path| std::fs::metadata(remote.join(path)).unwrap().len())
            .sum();
        let spawned = read(&directory.join("spawned")).unwrap_or_default().lines().count();
        println!(
            "idle pull {run}: {:.1} ms, {} files / {bytes} bytes hashed, {spawned} ssh spawns",
            elapsed.as_secs_f64() * 1000.0,
            hashed.len()
        );
    }
}

/// A local-shell "ssh" whose device `tar` rewrites `remote/main.tex` to
/// `torn` right before it archives, once per `arm` file: the archived bytes
/// no longer match the listing the pull planned from, as with a file
/// truncated or rewritten while tar read it.
#[cfg(unix)]
fn tearing_client(directory: &TempDir, remote: &Path, arm: &Path) -> SshClient {
    let shims = directory.join("tear-shims");
    std::fs::create_dir_all(&shims).unwrap();
    let quote = |path: &Path| SshClient::quote(path.to_str().unwrap());
    write_test_executable(&shims.join("tar"), &format!(
        "#!/bin/sh\ncase \"$1\" in -cf) if [ -f {arm} ]; then rm {arm}; printf torn > {file}; fi ;; esac\nexec /usr/bin/tar \"$@\"\n",
        arm = quote(arm), file = quote(&remote.join("main.tex")),
    ), 0o700);
    let executable = directory.join("ssh-tearing");
    write_test_executable(&executable, &format!(
        "#!/bin/sh\nfor argument do command=$argument; done\nPATH={shims}:$PATH exec /bin/sh -c \"exec $command\"\n",
        shims = quote(&shims),
    ), 0o700);
    let mut client = SshClient::new(SshConnection::new("fixture", "fixture", None, None, None));
    client.ssh_executable = executable;
    client.control_directory = None;
    transport(client)
}

/// A download whose bytes differ from the listed hash is not the file the
/// pull planned for: it must not land in the mirror or become the baseline.
#[cfg(unix)]
#[test]
fn pull_skips_download_that_differs_from_the_listing() {
    let directory = TempDir::new("torn-pull");
    let remote = directory.join("remote");
    write(&remote.join("main.tex"), "base");
    let arm = directory.join("arm");
    let client = tearing_client(&directory, &remote, &arm);
    let mirror = RemoteMirror::prepare(
        RemoteProject::new(client.connection.clone(), remote.to_str().unwrap()),
        &directory.join("store"),
    )
    .unwrap();
    let sync = RemoteSync::new(mirror.clone(), client, None);
    sync.pull().unwrap();
    write(&remote.join("main.tex"), "device");
    write(&arm, "");
    let report = sync.pull().unwrap();
    assert!(report.downloaded.is_empty(), "{:?}", report.downloaded);
    assert_eq!(read(&mirror.root().join("main.tex")).as_deref(), Some("base"));
    // The next pull plans from the device's current bytes and takes them.
    let report = sync.pull().unwrap();
    assert_eq!(report.downloaded, ["main.tex"]);
    assert_eq!(read(&mirror.root().join("main.tex")).as_deref(), Some("torn"));
    assert!(sync.push().unwrap().uploaded.is_empty(), "the baseline matches the device");
}

/// Taking the device's side of a conflict downloads after probing; bytes
/// that no longer match the probe must not replace the local copy.
#[cfg(unix)]
#[test]
fn resolve_refuses_download_that_differs_from_the_probe() {
    let directory = TempDir::new("torn-resolve");
    let remote = directory.join("remote");
    write(&remote.join("main.tex"), "base");
    let arm = directory.join("arm");
    let client = tearing_client(&directory, &remote, &arm);
    let mirror = RemoteMirror::prepare(
        RemoteProject::new(client.connection.clone(), remote.to_str().unwrap()),
        &directory.join("store"),
    )
    .unwrap();
    let sync = RemoteSync::new(mirror.clone(), client, None);
    sync.pull().unwrap();
    write(&mirror.root().join("main.tex"), "mine");
    write(&remote.join("main.tex"), "device");
    assert_eq!(sync.pull().unwrap().conflicts, ["main.tex"]);
    write(&arm, "");
    assert!(sync.resolve("main.tex", false).is_err());
    assert_eq!(read(&mirror.root().join("main.tex")).as_deref(), Some("mine"));
    assert_eq!(sync.resolve("main.tex", false).unwrap(), Vec::<String>::new());
    assert_eq!(read(&mirror.root().join("main.tex")).as_deref(), Some("torn"));
}

#[cfg(unix)]
fn is_case_insensitive(directory: &Path) -> bool {
    write(&directory.join("Probe"), "");
    let folded = directory.join("probe").exists();
    let _ = std::fs::remove_file(directory.join("Probe"));
    folded
}

/// R12: a case-only rename on a case-sensitive device must not delete the
/// only copy in a case-insensitive mirror (ext4 casefold, macOS APFS).
/// PITEX_TEST_CASEFOLD_DIR names a casefold (`chattr +F`) directory to hold
/// the mirror (CI mounts one); otherwise it runs only where the temporary
/// folder is case-insensitive, with the device on a case-sensitive image.
#[cfg(unix)]
#[test]
fn case_only_remote_rename_keeps_the_mirror_file() {
    let directory = TempDir::new("case-rename");
    let casefold = std::env::var_os("PITEX_TEST_CASEFOLD_DIR").map(PathBuf::from);
    let store_owner = casefold.as_ref().map(|dir| TempDir(dir.join(uuid_like())));
    let store = store_owner.as_ref().map_or_else(|| directory.join("store"), |dir| dir.0.clone());
    std::fs::create_dir_all(&store).unwrap();
    if !is_case_insensitive(&store) {
        assert!(casefold.is_none(), "PITEX_TEST_CASEFOLD_DIR is not case-insensitive");
        eprintln!("skipped: the temporary folder is case-sensitive; set PITEX_TEST_CASEFOLD_DIR");
        return;
    }
    let remote = directory.join("remote");
    std::fs::create_dir_all(&remote).unwrap();
    struct Detach(PathBuf);
    impl Drop for Detach {
        fn drop(&mut self) {
            let _ = Command::new("hdiutil").args(["detach", "-force"]).arg(&self.0).output();
        }
    }
    let mut _mounted = None;
    if is_case_insensitive(&remote) {
        let image = directory.join("device.dmg");
        let created = Command::new("hdiutil")
            .args(["create", "-size", "8m", "-fs", "Case-sensitive APFS", "-volname", "PitexDevice"])
            .arg(&image)
            .output();
        let attached = created.is_ok_and(|o| o.status.success())
            && Command::new("hdiutil")
                .args(["attach", "-nobrowse", "-mountpoint"])
                .arg(&remote)
                .arg(&image)
                .output()
                .is_ok_and(|o| o.status.success());
        if !attached {
            eprintln!("skipped: could not mount a case-sensitive device folder");
            return;
        }
        _mounted = Some(Detach(remote.clone()));
    }
    write(&remote.join("Main.tex"), "\\documentclass{article}\n");
    let client = local_shell_client(&directory);
    let mirror = RemoteMirror::prepare(
        RemoteProject::new(client.connection.clone(), remote.to_str().unwrap()),
        &store,
    )
    .unwrap();
    let sync = RemoteSync::new(mirror.clone(), client, None);
    sync.pull().unwrap();
    std::fs::rename(remote.join("Main.tex"), remote.join("main.tex")).unwrap();
    sync.pull().unwrap();
    sync.pull().unwrap();
    let names: Vec<String> = std::fs::read_dir(mirror.root())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name.ends_with(".tex"))
        .collect();
    assert_eq!(names, ["main.tex"]);
    assert_eq!(read(&mirror.root().join("main.tex")).as_deref(), Some("\\documentclass{article}\n"));
    assert!(sync.push().unwrap().uploaded.is_empty(), "the device and the mirror agree");
}

/// A mirror of `remote` pulled once through the local shell.
#[cfg(unix)]
fn pulled_mirror(directory: &TempDir, remote: &Path) -> (RemoteMirror, RemoteSync) {
    let client = local_shell_client(directory);
    let mirror = RemoteMirror::prepare(
        RemoteProject::new(client.connection.clone(), remote.to_str().unwrap()),
        &directory.join("store"),
    )
    .unwrap();
    let sync = RemoteSync::new(mirror.clone(), client, None);
    sync.pull().unwrap();
    (mirror, sync)
}

/// A file that grew past the size limit, or became a symlink, is still
/// there: a pull never replaces it with the device copy. While the device
/// copy is unchanged it is only a local change sync cannot hold; once the
/// device copy changes too it is a conflict.
#[cfg(unix)]
#[test]
fn pull_keeps_a_local_file_it_cannot_hash() {
    let directory = TempDir::new("unhashable");
    let remote = directory.join("remote");
    write(&remote.join("big.tex"), "device");
    write(&remote.join("link.tex"), "device");
    let (mirror, sync) = pulled_mirror(&directory, &remote);
    let big = mirror.root().join("big.tex");
    std::fs::File::options().write(true).open(&big).unwrap().set_len(RemoteSyncRules::MAXIMUM_FILE_SIZE).unwrap();
    let link = mirror.root().join("link.tex");
    std::fs::remove_file(&link).unwrap();
    write(&directory.join("elsewhere.tex"), "mine");
    std::os::unix::fs::symlink(directory.join("elsewhere.tex"), &link).unwrap();
    let report = sync.pull().unwrap();
    assert!(report.conflicts.is_empty(), "{:?}", report.conflicts);
    assert!(report.downloaded.is_empty());
    write(&remote.join("big.tex"), "device, edited");
    let report = sync.pull().unwrap();
    assert_eq!(report.conflicts, ["big.tex"]);
    assert!(report.downloaded.is_empty());
    assert_eq!(std::fs::metadata(&big).unwrap().len(), RemoteSyncRules::MAXIMUM_FILE_SIZE);
    assert!(std::fs::symlink_metadata(&link).unwrap().file_type().is_symlink());
}

/// "Keep mine" on the conflict as it was last reported.
#[cfg(unix)]
fn keep_mine(sync: &RemoteSync, path: &str) -> Vec<String> {
    sync.accept_local_conflict(path, sync.reported_conflicts().get(path).cloned()).unwrap()
}

/// A mirror whose `main.tex` was changed here and on the device.
#[cfg(unix)]
fn both_sides_changed(directory: &TempDir) -> (PathBuf, PathBuf, RemoteSync) {
    let remote = directory.join("remote");
    write(&remote.join("main.tex"), "base\n");
    let (mirror, sync) = pulled_mirror(directory, &remote);
    write(&mirror.root().join("main.tex"), "mine\n");
    write(&remote.join("main.tex"), "theirs\n");
    (remote.join("main.tex"), mirror.root().join("main.tex"), sync)
}

/// "Keep mine" replaces what the device held when the conflict was
/// reported, by a pull or by a save. Text written there since conflicts
/// again, and a second "Keep mine" takes that too.
#[cfg(unix)]
#[test]
fn keep_mine_does_not_replace_a_device_edit_made_after_the_report() {
    for by_save in [false, true] {
        let directory = TempDir::new("keep-mine-late-edit");
        let (theirs, mine, sync) = both_sides_changed(&directory);
        let report = if by_save { sync.push() } else { sync.pull() };
        assert_eq!(report.unwrap().conflicts, ["main.tex"]);
        write(&theirs, "theirs, written later\n");
        assert!(keep_mine(&sync, "main.tex").is_empty());
        assert_eq!(read(&theirs).as_deref(), Some("theirs, written later\n"));
        let report = sync.push().unwrap();
        assert_eq!((report.conflicts, report.uploaded), (vec!["main.tex".to_string()], vec![]));
        assert_eq!(read(&theirs).as_deref(), Some("theirs, written later\n"));
        assert_eq!(read(&mine).as_deref(), Some("mine\n"));

        assert!(keep_mine(&sync, "main.tex").is_empty());
        assert_eq!(read(&theirs).as_deref(), Some("theirs, written later\n"), "only Save uploads");
        assert_eq!(sync.push().unwrap().uploaded, ["main.tex"]);
        assert_eq!(read(&theirs).as_deref(), Some("mine\n"));
    }
}

/// Every pull renews what "Keep mine" decides on: a newer text, a deletion
/// on the device, and text that came back after one.
#[cfg(unix)]
#[test]
fn a_pull_renews_the_state_of_a_standing_conflict() {
    let directory = TempDir::new("keep-mine-renewed");
    let (theirs, _, sync) = both_sides_changed(&directory);
    let state = || sync.reported_conflicts().get("main.tex").cloned();
    sync.pull().unwrap();
    assert_eq!(state(), Some(RemoteFileState::File(sha("theirs\n"))));
    write(&theirs, "theirs, written later\n");
    sync.pull().unwrap();
    assert_eq!(state(), Some(RemoteFileState::File(sha("theirs, written later\n"))));
    std::fs::remove_file(&theirs).unwrap();
    sync.pull().unwrap();
    assert_eq!(state(), Some(RemoteFileState::Absent));

    // Deleted there as far as the user knows: new text is not replaced.
    write(&theirs, "back\n");
    assert!(keep_mine(&sync, "main.tex").is_empty());
    assert_eq!(sync.push().unwrap().conflicts, ["main.tex"]);
    assert_eq!(read(&theirs).as_deref(), Some("back\n"));

    // Nor does "Keep mine" bring a deleted file back before Save.
    std::fs::remove_file(&theirs).unwrap();
    assert_eq!(sync.pull().unwrap().conflicts, ["main.tex"]);
    assert_eq!(state(), Some(RemoteFileState::Absent));
    assert!(keep_mine(&sync, "main.tex").is_empty());
    assert!(!theirs.exists());
    assert_eq!(sync.push().unwrap().uploaded, ["main.tex"]);
    assert_eq!(read(&theirs).as_deref(), Some("mine\n"));
}

/// A file made on both sides has no baseline, so the plan of a pull no
/// longer names it once the device deletes its copy.
#[cfg(unix)]
#[test]
fn a_pull_renews_a_conflict_of_two_new_files_that_the_device_deleted() {
    let directory = TempDir::new("keep-mine-new-files");
    let remote = directory.join("remote");
    write(&remote.join("main.tex"), "main\n");
    let (mirror, sync) = pulled_mirror(&directory, &remote);
    write(&mirror.root().join("new.tex"), "mine\n");
    write(&remote.join("new.tex"), "theirs\n");
    assert_eq!(sync.pull().unwrap().conflicts, ["new.tex"]);
    std::fs::remove_file(remote.join("new.tex")).unwrap();
    assert_eq!(sync.pull().unwrap().conflicts, ["new.tex"]);
    assert_eq!(sync.reported_conflicts()["new.tex"], RemoteFileState::Absent);
    assert!(keep_mine(&sync, "new.tex").is_empty());
    assert_eq!(sync.push().unwrap().uploaded, ["new.tex"]);
}

/// A click that waited for a running pull decides on what the banner showed
/// before it: newer content stays a conflict, and one the pull or another
/// window settled keeps its baseline.
#[cfg(unix)]
#[test]
fn keep_mine_that_waited_for_a_pull_leaves_its_news_open() {
    let directory = TempDir::new("keep-mine-waited");
    let (theirs, mine, sync) = both_sides_changed(&directory);
    sync.pull().unwrap();
    let seen = sync.reported_conflicts().remove("main.tex");
    write(&theirs, "theirs, written later\n");
    sync.pull().unwrap();
    assert_eq!(sync.accept_local_conflict("main.tex", seen.clone()).unwrap(), ["main.tex"]);
    assert_eq!(sync.push().unwrap().conflicts, ["main.tex"]);
    assert_eq!(read(&theirs).as_deref(), Some("theirs, written later\n"));

    assert!(sync.resolve("main.tex", false).unwrap().is_empty());
    write(&mine, "mine, on top of theirs\n");
    assert!(sync.accept_local_conflict("main.tex", seen).unwrap().is_empty());
    assert_eq!(sync.push().unwrap().uploaded, ["main.tex"], "the settled baseline stands");
}

/// A pull that cannot read the device's file does not forget what was
/// reported: text that turns up there later has not been shown.
#[cfg(unix)]
#[test]
fn keep_mine_does_not_replace_text_that_took_the_place_of_a_folder() {
    let directory = TempDir::new("keep-mine-folder");
    let (theirs, _, sync) = both_sides_changed(&directory);
    sync.pull().unwrap();
    std::fs::remove_file(&theirs).unwrap();
    std::fs::create_dir(&theirs).unwrap();
    assert_eq!(sync.pull().unwrap().conflicts, ["main.tex"]);
    std::fs::remove_dir(&theirs).unwrap();
    write(&theirs, "never shown\n");
    assert!(keep_mine(&sync, "main.tex").is_empty());
    assert_eq!(sync.push().unwrap().conflicts, ["main.tex"]);
    assert_eq!(read(&theirs).as_deref(), Some("never shown\n"));

    // With the folder still there "Keep mine" settles it all the same.
    std::fs::remove_file(&theirs).unwrap();
    std::fs::create_dir(&theirs).unwrap();
    assert!(keep_mine(&sync, "main.tex").is_empty());
    assert!(sync.pull().unwrap().conflicts.is_empty());
    assert!(sync.push().is_err(), "a folder is in its place");
}

/// A pull that breaks off has settled a conflict without reporting it: the
/// next answer or Save takes it off the window's list.
#[cfg(unix)]
#[test]
fn a_conflict_that_a_broken_pull_settled_leaves_the_list() {
    for by_save in [false, true] {
        let directory = TempDir::new("settled-broken-pull");
        let (theirs, mine, sync) = both_sides_changed(&directory);
        assert_eq!(sync.pull().unwrap().conflicts, ["main.tex"]);
        write(&theirs, "base\n");
        write(&mine, "base\n");
        write(&directory.join("remote/other.tex"), "new\n");
        let work = sync.mirror.work_dir();
        let _ = std::fs::remove_dir_all(&work);
        write(&work, "in the way of the download");
        assert!(sync.pull().is_err());
        let left = if by_save { sync.push().unwrap().conflicts } else { keep_mine(&sync, "main.tex") };
        assert!(left.is_empty());
        assert!(sync.reported_conflicts().is_empty(), "by_save: {by_save}");
    }
}

/// The device is asked only when the reported state is not known.
#[cfg(unix)]
#[test]
fn keep_mine_reaches_the_device_only_for_an_unknown_state() {
    let directory = TempDir::new("keep-mine-offline");
    let (theirs, _, sync) = both_sides_changed(&directory);
    sync.pull().unwrap();
    let away = directory.join("away");
    std::fs::rename(directory.join("remote"), &away).unwrap();
    for unknown in [None, Some(RemoteFileState::Unavailable)] {
        assert!(sync.accept_local_conflict("main.tex", unknown).is_err());
        assert_eq!(sync.reported_conflicts().len(), 1, "a failed answer keeps the conflict");
    }
    assert!(keep_mine(&sync, "main.tex").is_empty());
    std::fs::rename(&away, directory.join("remote")).unwrap();
    assert_eq!(read(&theirs).as_deref(), Some("theirs\n"));
    assert_eq!(sync.push().unwrap().uploaded, ["main.tex"]);
    assert_eq!(read(&theirs).as_deref(), Some("mine\n"));

    write(&theirs, "theirs again\n");
    assert!(sync.accept_local_conflict("main.tex", None).unwrap().is_empty());
    assert_eq!(sync.pull().unwrap().downloaded, Vec::<String>::new(), "the device's text is the baseline");
}

/// Two files of one size and date (as an archive leaves them) that change
/// places, and one that is rewritten under its old date, are edits.
#[cfg(unix)]
#[test]
fn a_changed_file_with_the_same_size_and_date_is_uploaded() {
    let directory = TempDir::new("same-date");
    let remote = directory.join("remote");
    let names = ["one.dat", "two.dat", "three.dat"];
    for (name, text) in names.iter().zip(["1111", "2222", "3333"]) {
        write(&remote.join(name), text);
    }
    let (mirror, sync) = pulled_mirror(&directory, &remote);
    let old = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
    let local = |name: &str| mirror.root().join(name);
    let date = |name: &str| std::fs::File::options().write(true).open(local(name)).unwrap().set_modified(old).unwrap();
    names.iter().for_each(|name| date(name));
    std::thread::sleep(std::time::Duration::from_millis(1100));
    assert!(sync.push().unwrap().uploaded.is_empty());

    std::fs::rename(local("one.dat"), local("swap")).unwrap();
    std::fs::rename(local("two.dat"), local("one.dat")).unwrap();
    std::fs::rename(local("swap"), local("two.dat")).unwrap();
    write(&local("three.dat"), "4444");
    date("three.dat");
    for name in names {
        assert!(sync.has_unsynced_changes([name]), "{name}");
    }
    assert_eq!(sync.push().unwrap().uploaded, ["one.dat", "three.dat", "two.dat"]);
    for (name, text) in names.iter().zip(["2222", "1111", "4444"]) {
        assert_eq!(read(&remote.join(name)).as_deref(), Some(text));
    }
}

/// A synced file the device replaced with a link: an edit to it is a file
/// Save could not upload, never a conflict, and a conflict recorded for it
/// before the change settles with "Keep mine". The draft is never lost and
/// never looks uploaded.
#[cfg(unix)]
#[test]
fn a_file_the_device_turned_into_a_link_is_not_uploaded_and_settles() {
    let directory = TempDir::new("device-link");
    let remote = directory.join("remote");
    write(&remote.join("refs.bib"), "@book{a}\n");
    write(&remote.join("main.tex"), "main\n");
    let (mirror, sync) = pulled_mirror(&directory, &remote);
    write(&directory.join("shared.bib"), "@book{a}\n");
    let link = || {
        std::fs::remove_file(remote.join("refs.bib")).unwrap();
        std::os::unix::fs::symlink(directory.join("shared.bib"), remote.join("refs.bib")).unwrap();
    };
    link();
    assert!(sync.pull().unwrap().conflicts.is_empty());
    let mine = "@book{a}\n@book{mine}\n";
    write(&mirror.root().join("refs.bib"), mine);
    for _ in 0..2 {
        let error = sync.push().unwrap_err().to_string();
        assert!(error.contains("Could not upload refs.bib"), "{error}");
        assert!(sync.pull().unwrap().conflicts.is_empty());
    }

    // A file again on the device, changed on both sides, then a link again.
    std::fs::remove_file(remote.join("refs.bib")).unwrap();
    write(&remote.join("refs.bib"), "@book{a}\n@book{theirs}\n");
    assert_eq!(sync.pull().unwrap().conflicts, ["refs.bib"]);
    link();
    assert_eq!(sync.pull().unwrap().conflicts, ["refs.bib"]);
    assert_eq!(keep_mine(&sync, "refs.bib"), Vec::<String>::new());
    assert!(sync.pull().unwrap().conflicts.is_empty());
    let error = sync.push().unwrap_err().to_string();
    assert!(error.contains("Could not upload refs.bib"), "{error}");
    assert_eq!(read(&mirror.root().join("refs.bib")).as_deref(), Some(mine));
    assert_eq!(read(&directory.join("shared.bib")).as_deref(), Some("@book{a}\n"));
}

/// A file of 50 MB or more can never be uploaded, so it never stops its
/// folder from going to the device's Trash, and as the mirror holds its only
/// copy it goes to this computer's Trash.
#[cfg(unix)]
#[test]
fn trash_sends_a_local_file_sync_cannot_hold_to_the_local_trash() {
    let directory = TempDir::new("trash-oversized");
    let remote = directory.join("remote");
    let trash_dir = directory.join("xdg-data");
    std::fs::create_dir_all(&trash_dir).unwrap();
    write(&remote.join("drafts/old.tex"), "device");
    let client = local_shell_client_with_trash(&directory, &trash_dir);
    let mirror = RemoteMirror::prepare(
        RemoteProject::new(client.connection.clone(), remote.to_str().unwrap()),
        &directory.join("store"),
    )
    .unwrap();
    let sync = RemoteSync::new(mirror.clone(), client, None);
    sync.pull().unwrap();
    let big = mirror.root().join("drafts/big.bin");
    write(&big, "");
    std::fs::File::options().write(true).open(&big).unwrap().set_len(RemoteSyncRules::MAXIMUM_FILE_SIZE).unwrap();
    let bin = directory.join("local-trash");
    let taken = Mutex::new(Vec::new());
    // A failed local Trash leaves the mirror folder and its large file in place.
    let refused = sync.trash_entry("drafts", &|_| Err("no Trash here".into())).unwrap_err();
    assert!(refused.to_string().contains("no Trash here"), "{refused}");
    assert!(big.exists());
    write(&remote.join("drafts/old.tex"), "device");
    sync.trash_entry("drafts", &|urls| trash_into(&bin, &taken, urls)).unwrap();
    assert!(!remote.join("drafts").exists());
    assert!(!mirror.root().join("drafts").exists());
    assert_eq!(*taken.lock().unwrap(), [big.clone()]);
    assert_eq!(std::fs::metadata(bin.join("big.bin")).unwrap().len(), RemoteSyncRules::MAXIMUM_FILE_SIZE);

    // A large file alone exists only in the mirror: the device step finds
    // nothing, and the file goes to the local Trash.
    let lone = mirror.root().join("video.bin");
    write(&lone, "");
    std::fs::File::options().write(true).open(&lone).unwrap().set_len(RemoteSyncRules::MAXIMUM_FILE_SIZE).unwrap();
    sync.trash_entry("video.bin", &|urls| trash_into(&bin, &taken, urls)).unwrap();
    assert!(!lone.exists());
    assert!(bin.join("video.bin").exists());
}

/// The close prompt asks only whether the mirror differs from the last sync.
#[cfg(unix)]
#[test]
fn unsynced_changes_follow_the_manifest() {
    let directory = TempDir::new("unsynced");
    let remote = directory.join("remote");
    write(&remote.join("a.tex"), "device");
    write(&remote.join("b.tex"), "device");
    let (mirror, sync) = pulled_mirror(&directory, &remote);
    let paths = ["a.tex", "b.tex", "missing.tex", ".git/config"];
    assert!(!sync.has_unsynced_changes(paths));
    let a = mirror.root().join("a.tex");
    write(&a, "edited");
    assert!(sync.has_unsynced_changes(paths));
    write(&a, "device");
    assert!(!sync.has_unsynced_changes(paths), "back to the synced bytes");
    write(&mirror.root().join("new.tex"), "mine");
    assert!(sync.has_unsynced_changes(["new.tex"]), "a file the manifest never saw");
}

/// A relaunch starts from the device hashes the last run saved: an idle
/// pull reads nothing on the device. Without a manifest it starts over.
#[cfg(unix)]
#[test]
fn device_hashes_survive_a_relaunch() {
    let directory = TempDir::new("stat-persist");
    let remote = directory.join("remote");
    write(&remote.join("main.tex"), "base");
    let client = hash_logging_client(&directory);
    let mirror = RemoteMirror::prepare(
        RemoteProject::new(client.connection.clone(), remote.to_str().unwrap()),
        &directory.join("store"),
    )
    .unwrap();
    std::thread::sleep(std::time::Duration::from_secs(3));
    RemoteSync::new(mirror.clone(), client.clone(), None).pull().unwrap();
    assert_eq!(take_hashed(&directory), ["main.tex"]);
    let relaunched = RemoteSync::new(mirror.clone(), client.clone(), None);
    assert!(relaunched.pull().unwrap().downloaded.is_empty());
    assert_eq!(take_hashed(&directory), Vec::<String>::new(), "a relaunch rehashed the device");
    std::fs::remove_file(mirror.manifest_path()).unwrap();
    RemoteSync::new(mirror, client, None).pull().unwrap();
    assert_eq!(take_hashed(&directory), ["main.tex"]);
}

// ─── Live, against a real sshd (skipped unless configured) ──

/// Configure with PITEX_TEST_SSH_DESTINATION (+ _PORT, _KEY, _KNOWN_HOSTS).
/// The "remote" is expected to share this filesystem (localhost), so the
/// test edits remote files directly. Unix-only: the remote side assumes a
/// POSIX filesystem (symlinks, modes), which a Windows CI sshd would not
/// give it.
#[cfg(unix)]
fn live_client() -> Option<SshClient> {
    let destination = std::env::var("PITEX_TEST_SSH_DESTINATION").ok()?;
    let mut extra: Vec<String> = Vec::new();
    if let Ok(key) = std::env::var("PITEX_TEST_SSH_KEY") {
        extra.extend(["-i".to_string(), key, "-o".to_string(), "IdentitiesOnly=yes".to_string()]);
    }
    if let Ok(known) = std::env::var("PITEX_TEST_SSH_KNOWN_HOSTS") {
        extra.extend(["-o".to_string(), format!("UserKnownHostsFile={known}")]);
    }
    let port = std::env::var("PITEX_TEST_SSH_PORT").ok().and_then(|p| p.parse().ok());
    // The default control directory exercises multiplexing like the app.
    let mut client = SshClient::new(SshConnection::new("test", destination, None, port, None));
    client.extra_arguments = extra;
    Some(transport(client))
}

#[cfg(unix)]
#[test]
fn live_conflict_acceptance_waits_for_explicit_save_and_verifies_remote_bytes() {
    let Some(client) = live_client() else {
        eprintln!("skipped: PITEX_TEST_SSH_DESTINATION not set");
        return;
    };
    let remote = TempDir::new("remote-save");
    let store = TempDir::new("store-save");
    write(&remote.join("main.tex"), "initial\n");
    let mirror = RemoteMirror::prepare(
        RemoteProject::new(client.connection.clone(), remote.path().to_str().unwrap()),
        store.path(),
    ).unwrap();
    let sync = RemoteSync::new(mirror.clone(), client.clone(), None);
    sync.pull().unwrap();
    let draft = "local draft 한글\n";
    write(&mirror.root().join("main.tex"), draft);
    write(&remote.join("main.tex"), "remote edit\n");
    assert_eq!(sync.push().unwrap().conflicts, ["main.tex"]);
    assert!(keep_mine(&sync, "main.tex").is_empty());
    assert_eq!(read(&remote.join("main.tex")).as_deref(), Some("remote edit\n"), "accepting the local draft must not upload it");
    assert_eq!(read(&mirror.root().join("main.tex")).as_deref(), Some(draft));
    let expected = HashMap::from([("main.tex".to_string(), sha(draft))]);
    for path in ["../escape.tex", ".git/config", ".pitex-live/main.tex"] {
        assert!(sync.accept_local_conflict(path, None).is_err(), "an excluded or escaping source must not be accepted");
        assert!(sync.verify_uploaded(&HashMap::from([(path.to_string(), sha(draft))])).is_err(), "an excluded or escaping source must not be verified");
    }
    assert!(sync.verify_uploaded(&expected).is_err(), "an unpublished draft must fail verification");

    // The accepted baseline survives reopening, and a later remote edit
    // still conflicts instead of being overwritten by the next Save.
    let reopened = RemoteSync::new(mirror.clone(), client.clone(), None);
    write(&remote.join("main.tex"), "remote changed again\n");
    assert_eq!(reopened.push().unwrap().conflicts, ["main.tex"]);
    keep_mine(&reopened, "main.tex");
    assert_eq!(read(&remote.join("main.tex")).as_deref(), Some("remote changed again\n"));
    assert_eq!(reopened.push().unwrap().uploaded, ["main.tex"]);
    reopened.verify_uploaded(&expected).unwrap();
    assert_eq!(read(&remote.join("main.tex")).as_deref(), Some(draft));

    std::fs::remove_file(remote.join("main.tex")).unwrap();
    assert!(reopened.verify_uploaded(&expected).is_err(), "a missing remote source must fail verification");
    keep_mine(&reopened, "main.tex");
    assert!(!remote.join("main.tex").exists(), "acceptance must not recreate the remote file");
    reopened.push().unwrap();
    reopened.verify_uploaded(&expected).unwrap();
}

#[cfg(unix)]
#[test]
fn live_sync_round_trip() {
    let Some(client) = live_client() else {
        eprintln!("skipped: PITEX_TEST_SSH_DESTINATION not set");
        return;
    };
    let remote = TempDir::new("remote");
    let store = TempDir::new("store");
    std::fs::create_dir_all(remote.join("chapters/sub dir")).unwrap();
    std::fs::create_dir_all(remote.join(".git")).unwrap();
    write(&remote.join("main.tex"), "\\documentclass{article}\n\\input{chapters/one}\n");
    write(&remote.join("chapters/one.tex"), "한글 $x$\n");
    write(&remote.join("chapters/sub dir/it's.md"), "it's \"quoted\"\n");
    write(&remote.join(".git/config"), "secret");

    let listing = client.list_directory(remote.path().to_str().unwrap()).unwrap();
    assert_eq!(listing.folders, ["chapters"]);
    assert_eq!(listing.files, ["main.tex"]);
    let chapters = client
        .list_directory(remote.join("chapters").to_str().unwrap())
        .unwrap();
    assert_eq!(chapters.folders, ["sub dir"]);

    let mirror = RemoteMirror::prepare(
        RemoteProject::new(client.connection.clone(), remote.path().to_str().unwrap()),
        store.path(),
    )
    .unwrap();
    let sync = RemoteSync::new(mirror.clone(), client.clone(), None);
    let mut report = sync.pull().unwrap();
    let mut downloaded: Vec<&str> = report.downloaded.iter().map(String::as_str).collect();
    downloaded.sort_unstable();
    assert_eq!(downloaded, ["chapters/one.tex", "chapters/sub dir/it's.md", "main.tex"]);
    assert!(!mirror.root().join(".git/config").exists());
    assert_eq!(
        read(&mirror.root().join("chapters/one.tex")).as_deref(),
        Some("한글 $x$\n")
    );

    // Local edit + new local file → uploaded.
    write(&mirror.root().join("chapters/one.tex"), "한글 $y$\n");
    write(&mirror.root().join("chapters/two.tex"), "new\n");
    report = sync.push().unwrap();
    assert_eq!(report.uploaded, ["chapters/one.tex", "chapters/two.tex"]);
    assert_eq!(
        read(&remote.join("chapters/one.tex")).as_deref(),
        Some("한글 $y$\n")
    );
    let idle = sync.push().unwrap();
    assert!(idle.uploaded.is_empty(), "nothing left to push");
    assert!(
        !std::fs::read_dir(remote.path())
            .unwrap()
            .flatten()
            .any(|e| e.file_name().to_string_lossy().starts_with(".pitex-upload")),
        "the device-side staging directory is cleaned up"
    );

    // Remote edit → pulled; remote delete → deleted locally.
    write(&remote.join("main.tex"), "remote edit\n");
    std::fs::remove_file(remote.join("chapters/two.tex")).unwrap();
    report = sync.pull().unwrap();
    assert_eq!(report.downloaded, ["main.tex"]);
    assert_eq!(report.deleted, ["chapters/two.tex"]);
    assert!(!mirror.root().join("chapters/two.tex").exists());

    // Edited on both sides → conflict both ways, nothing overwritten.
    write(&remote.join("main.tex"), "remote side\n");
    write(&mirror.root().join("main.tex"), "local side\n");
    let pulled = sync.pull().unwrap();
    let pushed = sync.push().unwrap();
    assert_eq!(pulled.conflicts, ["main.tex"]);
    assert_eq!(pushed.conflicts, ["main.tex"]);
    assert_eq!(read(&mirror.root().join("main.tex")).as_deref(), Some("local side\n"));
    assert_eq!(read(&remote.join("main.tex")).as_deref(), Some("remote side\n"));

    // Resolving: keep mine uploads it; take remote replaces the local copy.
    sync.resolve("main.tex", true).unwrap();
    assert_eq!(read(&remote.join("main.tex")).as_deref(), Some("local side\n"));
    write(&remote.join("main.tex"), "remote again\n");
    write(&mirror.root().join("main.tex"), "local again\n");
    let clash = sync.pull().unwrap();
    assert_eq!(clash.conflicts, ["main.tex"]);
    sync.resolve("main.tex", false).unwrap();
    assert_eq!(read(&mirror.root().join("main.tex")).as_deref(), Some("remote again\n"));

    // A fresh RemoteSync reloads the manifest from disk.
    let reopened = RemoteSync::new(mirror.clone(), client.clone(), None);
    let again = reopened.pull().unwrap();
    assert!(again.downloaded.is_empty());

    // Both sides arriving at the same text settles the conflict.
    write(&remote.join("main.tex"), "remote 3\n");
    write(&mirror.root().join("main.tex"), "local 3\n");
    let third = sync.pull().unwrap();
    assert_eq!(third.conflicts, ["main.tex"]);
    write(&mirror.root().join("main.tex"), "remote 3\n");
    let settled = sync.pull().unwrap();
    assert!(settled.conflicts.is_empty());

    // A remote folder swapped for a symlink leading through an
    // unsearchable directory is not proof that its files are gone.
    let vault = TempDir::new("vault");
    std::fs::create_dir_all(vault.path()).unwrap();
    std::fs::rename(remote.join("chapters/sub dir"), vault.join("inner")).unwrap();
    std::os::unix::fs::symlink(vault.join("inner"), remote.join("chapters/sub dir")).unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(vault.path(), std::fs::Permissions::from_mode(0o000)).unwrap();
    let through_link = sync.pull().unwrap();
    std::fs::set_permissions(vault.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(through_link.deleted.is_empty());
    assert!(mirror.root().join("chapters/sub dir/it's.md").exists());
    std::fs::remove_file(remote.join("chapters/sub dir")).unwrap();
    std::fs::rename(vault.join("inner"), remote.join("chapters/sub dir")).unwrap();

    // An upload never writes through a symlinked remote folder.
    let elsewhere = TempDir::new("elsewhere");
    std::fs::create_dir_all(elsewhere.path()).unwrap();
    std::os::unix::fs::symlink(elsewhere.path(), remote.join("out")).unwrap();
    std::fs::create_dir_all(mirror.root().join("out")).unwrap();
    write(&mirror.root().join("out/new.tex"), "escape\n");
    assert!(sync.push().is_err(), "placing through a remote symlink must fail");
    assert!(!elsewhere.join("new.tex").exists());
    std::fs::remove_dir_all(mirror.root().join("out")).unwrap();
    std::fs::remove_file(remote.join("out")).unwrap();

    // R14L-15: an unsearchable directory fails the listing rather than
    // silently marking the mirror synced, and leaves cached mirror files intact.
    let locked = remote.join("chapters/sub dir");
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
    let hidden = sync.pull();
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(hidden.is_err(), "unsearchable remote directory must fail pull");
    assert!(mirror.root().join("chapters/sub dir/it's.md").exists());

    // A symlinked directory in the mirror never redirects a download.
    let outside2 = TempDir::new("outside");
    std::fs::create_dir_all(outside2.path()).unwrap();
    std::os::unix::fs::symlink(outside2.path(), mirror.root().join("figs")).unwrap();
    std::fs::create_dir_all(remote.join("figs")).unwrap();
    write(&remote.join("figs/plot.tex"), "plot");
    assert!(sync.pull().is_err(), "placing through a symlinked directory must fail");
    assert!(!outside2.join("plot.tex").exists());

    // Pushes wait at the app's write gate only around local commits.
    std::fs::remove_file(mirror.root().join("figs")).unwrap();
    let gate = Arc::new(RecordingGate::default());
    let gated = RemoteSync::new(
        mirror.clone(),
        client.clone(),
        Some(gate.clone() as Arc<dyn MirrorWriteGate>),
    );
    let gated_pull = gated.pull().unwrap();
    assert_eq!(gated_pull.downloaded, ["figs/plot.tex"]);
    assert_eq!(*gate.events.lock().unwrap(), vec!["begin", "end"]);
}

#[cfg(unix)]
#[test]
fn live_remote_build_streams_output_and_fetches_artifacts() {
    let Some(client) = live_client() else {
        eprintln!("skipped: PITEX_TEST_SSH_DESTINATION not set");
        return;
    };
    let remote = TempDir::new("remote");
    let store = TempDir::new("store");
    std::fs::create_dir_all(remote.join("src")).unwrap();
    write(&remote.join("src/main.tex"), "doc");
    let mirror = RemoteMirror::prepare(
        RemoteProject::new(client.connection.clone(), remote.path().to_str().unwrap()),
        store.path(),
    )
    .unwrap();
    let sync = Arc::new(RemoteSync::new(mirror.clone(), client.clone(), None));
    sync.pull().unwrap();
    let executor = RemoteBuildExecutor::new(sync.clone());
    executor.set_outputs(
        vec![
            "src/main.pdf".to_string(),
            "src/main.log".to_string(),
            "src/absent.aux".to_string(),
        ],
        None,
    );
    // A stand-in "engine": prints, writes the outputs, exits 3.
    let script =
        r#"printf 'pass %s\n' "$PWD"; echo warn >&2; printf '%%PDF-1.4' > main.pdf; echo log > main.log; exit 3"#;
    let plan = build_core::DirectCommandPlan::new(
        "/bin/sh",
        vec!["-c".to_string(), script.to_string()],
        build_core::WorkingDirectoryPolicy::SourceDirectory,
        build_core::EnvironmentPolicy::Inherit {
            overrides: HashMap::new(),
        },
    )
    .unwrap();
    let request = build_core::BuildProcessRequest {
        build_id: build_core::BuildID::new("b1").unwrap(),
        stage_index: 0,
        command: build_core::BuildProcessCommand::Direct(plan),
        project_root: mirror.root(),
        source_directory: mirror.root().join("src"),
    };
    let collected = Arc::new(Mutex::new(String::new()));
    let sink = collected.clone();
    let result = build_core::BuildProcessExecuting::execute(
        &executor,
        &request,
        &mut |output: build_core::BuildProcessOutput| {
            sink.lock()
                .unwrap()
                .push_str(&String::from_utf8_lossy(&output.bytes));
        },
    )
    .unwrap();
    assert_eq!(result.exit_code, 3);
    let text = collected.lock().unwrap().clone();
    let expected_dir = std::fs::canonicalize(remote.join("src"))
        .unwrap_or_else(|_| remote.join("src"));
    assert!(
        text.contains(&format!("pass {}", expected_dir.display()))
            || text.contains(&format!("pass {}", remote.join("src").display())),
        "{text}"
    );
    assert!(text.contains("warn"), "{text}");
    assert_eq!(
        read(&mirror.root().join("src/main.pdf")).as_deref(),
        Some("%PDF-1.4")
    );
    let after_build = sync.push().unwrap();
    assert!(
        after_build.uploaded.is_empty(),
        "fetched outputs are in the manifest, not pending uploads"
    );
}

/// A live build creates `.pitex-live/<job>` on the device with the
/// nested tex-parent layout (paths with spaces included), the PDF
/// downloads through explicit fetch, and ordinary sync never uploads,
/// deletes or conflicts with the local live tree — even under a manifest
/// entry written before the exclusion existed.
#[cfg(unix)]
#[test]
fn live_output_tree_created_fetched_and_kept_out_of_sync() {
    let Some(client) = live_client() else {
        eprintln!("skipped: PITEX_TEST_SSH_DESTINATION not set");
        return;
    };
    let remote = TempDir::new("remote");
    let store = TempDir::new("store");
    std::fs::create_dir_all(remote.join("manuscript/chapters/inner part")).unwrap();
    write(&remote.join("manuscript/main.tex"), "doc");
    write(&remote.join("manuscript/chapters/one.tex"), "one");
    write(&remote.join("manuscript/chapters/inner part/two.tex"), "inner");
    write(&remote.join("manuscript/logo.png"), "asset");
    let mirror = RemoteMirror::prepare(
        RemoteProject::new(client.connection.clone(), remote.path().to_str().unwrap()),
        store.path(),
    )
    .unwrap();
    let sync = Arc::new(RemoteSync::new(mirror.clone(), client.clone(), None));
    sync.pull().unwrap();
    let executor = RemoteBuildExecutor::new(sync.clone());
    let pdf = ".pitex-live/manuscript/main/main.pdf";
    executor.set_outputs(vec![pdf.to_string()], Some(pdf.to_string()));
    // A stand-in engine writing into the prepared output tree.
    let plan = build_core::DirectCommandPlan::new(
        "/bin/sh",
        vec![
            "-c".to_string(),
            "cd manuscript && printf '%%PDF-live' > ../.pitex-live/manuscript/main/main.pdf"
                .to_string(),
        ],
        build_core::WorkingDirectoryPolicy::ProjectRoot,
        build_core::EnvironmentPolicy::Inherit {
            overrides: HashMap::new(),
        },
    )
    .unwrap();
    let request = build_core::BuildProcessRequest {
        build_id: build_core::BuildID::new("b1").unwrap(),
        stage_index: 0,
        command: build_core::BuildProcessCommand::Direct(plan),
        project_root: mirror.root(),
        source_directory: mirror.root().join("manuscript"),
    };
    let result = build_core::BuildProcessExecuting::execute(&executor, &request, &mut |_| {}).unwrap();
    assert_eq!(result.exit_code, 0);
    assert_eq!(read(&remote.join(pdf)).as_deref(), Some("%PDF-live"));
    assert_eq!(
        read(&mirror.root().join(pdf)).as_deref(),
        Some("%PDF-live"),
        "explicit fetch still downloads outputs under .pitex-live"
    );
    for directory in [
        "manuscript",
        "manuscript/chapters",
        "manuscript/chapters/inner part",
        "chapters",
        "chapters/inner part",
    ] {
        assert!(
            remote.join(&format!(".pitex-live/manuscript/main/{directory}")).is_dir(),
            "{directory} is created for nested \\include aux files"
        );
    }

    // A stale manifest entry from before `.pitex-live` was excluded must
    // not let sync delete, upload or conflict the local output.
    let manifest_path = mirror.manifest_path();
    let mut manifest: HashMap<String, String> =
        serde_json::from_slice(&std::fs::read(&manifest_path).unwrap()).unwrap();
    manifest.insert(pdf.to_string(), sha("stale"));
    std::fs::write(&manifest_path, serde_json::to_vec(&manifest).unwrap()).unwrap();
    assert!(sync.push().unwrap().uploaded.is_empty());
    assert!(!remote.join(".pitex-live-synced").exists());
    assert_eq!(read(&remote.join(pdf)).as_deref(), Some("%PDF-live"));
    let pulled = sync.pull().unwrap();
    assert!(!pulled.deleted.iter().any(|p| p == pdf));
    assert!(!pulled.conflicts.iter().any(|p| p == pdf));
    assert!(mirror.root().join(pdf).is_file());
    let manifest: HashMap<String, String> =
        serde_json::from_slice(&std::fs::read(&manifest_path).unwrap()).unwrap();
    assert!(!manifest.contains_key(pdf), "the seeded entry is scrubbed out of planning");
}

/// `.pitex-live` swapped for a symlink into the sources aborts the stage
/// before the compiler runs — the manual PDF behind it is never
/// overwritten.
#[cfg(unix)]
#[test]
fn live_output_root_redirect_rejected() {
    let Some(client) = live_client() else {
        eprintln!("skipped: PITEX_TEST_SSH_DESTINATION not set");
        return;
    };
    let remote = TempDir::new("remote");
    let store = TempDir::new("store");
    std::fs::create_dir_all(remote.join("manuscript")).unwrap();
    write(&remote.join("manuscript/main.tex"), "doc");
    write(&remote.join("manuscript/main.pdf"), "%PDF-manual");
    // `.pitex-live` resolves inside the project: containment alone would
    // let the "live" PDF overwrite the manual one.
    std::os::unix::fs::symlink(remote.join("manuscript"), remote.join(".pitex-live")).unwrap();
    let mirror = RemoteMirror::prepare(
        RemoteProject::new(client.connection.clone(), remote.path().to_str().unwrap()),
        store.path(),
    )
    .unwrap();
    let sync = Arc::new(RemoteSync::new(mirror.clone(), client.clone(), None));
    sync.pull().unwrap();
    let executor = RemoteBuildExecutor::new(sync.clone());
    let pdf = ".pitex-live/manuscript/main/main.pdf";
    executor.set_outputs(vec![pdf.to_string()], Some(pdf.to_string()));
    let plan = build_core::DirectCommandPlan::new(
        "/bin/sh",
        vec![
            "-c".to_string(),
            "printf x > .pitex-live/manuscript/main/main.pdf".to_string(),
        ],
        build_core::WorkingDirectoryPolicy::ProjectRoot,
        build_core::EnvironmentPolicy::Inherit {
            overrides: HashMap::new(),
        },
    )
    .unwrap();
    let request = build_core::BuildProcessRequest {
        build_id: build_core::BuildID::new("b1").unwrap(),
        stage_index: 0,
        command: build_core::BuildProcessCommand::Direct(plan),
        project_root: mirror.root(),
        source_directory: mirror.root().join("manuscript"),
    };
    assert!(
        build_core::BuildProcessExecuting::execute(&executor, &request, &mut |_| {}).is_err(),
        "a redirected output root must fail before the compiler runs"
    );
    assert_eq!(
        read(&remote.join("manuscript/main.pdf")).as_deref(),
        Some("%PDF-manual"),
        "the sentinel behind the symlink survives"
    );
}

/// A symlink planted INSIDE the output tree (`…/main/chapters ->
/// manuscript/chapters`) is refused the same way.
#[cfg(unix)]
#[test]
fn live_output_child_redirect_rejected() {
    let Some(client) = live_client() else {
        eprintln!("skipped: PITEX_TEST_SSH_DESTINATION not set");
        return;
    };
    let remote = TempDir::new("remote");
    let store = TempDir::new("store");
    std::fs::create_dir_all(remote.join("manuscript/chapters")).unwrap();
    std::fs::create_dir_all(remote.join(".pitex-live/manuscript/main")).unwrap();
    write(&remote.join("manuscript/main.tex"), "doc");
    write(&remote.join("manuscript/chapters/one.tex"), "one");
    std::os::unix::fs::symlink(
        remote.join("manuscript/chapters"),
        remote.join(".pitex-live/manuscript/main/chapters"),
    )
    .unwrap();
    let mirror = RemoteMirror::prepare(
        RemoteProject::new(client.connection.clone(), remote.path().to_str().unwrap()),
        store.path(),
    )
    .unwrap();
    let sync = Arc::new(RemoteSync::new(mirror.clone(), client.clone(), None));
    sync.pull().unwrap();
    let executor = RemoteBuildExecutor::new(sync.clone());
    let pdf = ".pitex-live/manuscript/main/main.pdf";
    executor.set_outputs(vec![pdf.to_string()], Some(pdf.to_string()));
    let plan = build_core::DirectCommandPlan::new(
        "/bin/sh",
        vec![
            "-c".to_string(),
            "printf x > .pitex-live/manuscript/main/chapters/escape.pdf".to_string(),
        ],
        build_core::WorkingDirectoryPolicy::ProjectRoot,
        build_core::EnvironmentPolicy::Inherit {
            overrides: HashMap::new(),
        },
    )
    .unwrap();
    let request = build_core::BuildProcessRequest {
        build_id: build_core::BuildID::new("b1").unwrap(),
        stage_index: 0,
        command: build_core::BuildProcessCommand::Direct(plan),
        project_root: mirror.root(),
        source_directory: mirror.root().join("manuscript"),
    };
    assert!(
        build_core::BuildProcessExecuting::execute(&executor, &request, &mut |_| {}).is_err(),
        "a redirected output child must fail before the compiler runs"
    );
    assert!(!remote.join("manuscript/chapters/escape.pdf").exists());
    let mut entries: Vec<String> = std::fs::read_dir(remote.join("manuscript/chapters"))
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    entries.sort_unstable();
    assert_eq!(entries, ["one.tex"]);
}

/// A cancel landing during output setup or while the engine is still
/// mid-write never publishes a PDF — remotely or in the mirror.
#[cfg(unix)]
#[test]
fn live_cancel_before_engine_writes_publishes_nothing() {
    let Some(client) = live_client() else {
        eprintln!("skipped: PITEX_TEST_SSH_DESTINATION not set");
        return;
    };
    let remote = TempDir::new("remote");
    let store = TempDir::new("store");
    std::fs::create_dir_all(remote.join("manuscript")).unwrap();
    write(&remote.join("manuscript/main.tex"), "doc");
    let mirror = RemoteMirror::prepare(
        RemoteProject::new(client.connection.clone(), remote.path().to_str().unwrap()),
        store.path(),
    )
    .unwrap();
    let sync = Arc::new(RemoteSync::new(mirror.clone(), client.clone(), None));
    sync.pull().unwrap();
    let executor = Arc::new(RemoteBuildExecutor::new(sync.clone()));
    let pdf = ".pitex-live/manuscript/main/main.pdf";
    executor.set_outputs(vec![pdf.to_string()], Some(pdf.to_string()));
    // The engine sleeps before writing: any cancel up to that point
    // (setup, spawn, or the write's countdown) leaves no artifact.
    let plan = build_core::DirectCommandPlan::new(
        "/bin/sh",
        vec![
            "-c".to_string(),
            "sleep 5; printf '%PDF-late' > .pitex-live/manuscript/main/main.pdf".to_string(),
        ],
        build_core::WorkingDirectoryPolicy::ProjectRoot,
        build_core::EnvironmentPolicy::Inherit {
            overrides: HashMap::new(),
        },
    )
    .unwrap();
    let request = build_core::BuildProcessRequest {
        build_id: build_core::BuildID::new("b1").unwrap(),
        stage_index: 0,
        command: build_core::BuildProcessCommand::Direct(plan),
        project_root: mirror.root(),
        source_directory: mirror.root().join("manuscript"),
    };
    let runner = executor.clone();
    let worker = std::thread::spawn(move || {
        build_core::BuildProcessExecuting::execute(runner.as_ref(), &request, &mut |_| {})
    });
    let build_id = build_core::BuildID::new("b1").unwrap();
    while !worker.is_finished() {
        build_core::BuildProcessExecuting::cancel(&*executor, &build_id);
        std::thread::yield_now();
    }
    let status = worker.join().unwrap().map(|result| result.exit_code).unwrap_or(-1);
    assert_eq!(status, 130);
    assert!(
        !remote.join(pdf).exists(),
        "the remote compile never wrote its PDF"
    );
    assert!(
        !mirror.root().join(pdf).exists(),
        "nothing is fetched or published locally either"
    );
}

/// The "Building on …" line is emitted after the cancel scope is
/// registered, so a cancel issued by the output callback itself is
/// already visible: no remote setup, no engine, no artifact.
#[cfg(unix)]
#[test]
fn live_cancel_from_first_output_callback_skips_remote_work() {
    let Some(client) = live_client() else {
        eprintln!("skipped: PITEX_TEST_SSH_DESTINATION not set");
        return;
    };
    let remote = TempDir::new("remote");
    let store = TempDir::new("store");
    std::fs::create_dir_all(remote.join("manuscript")).unwrap();
    write(&remote.join("manuscript/main.tex"), "doc");
    let mirror = RemoteMirror::prepare(
        RemoteProject::new(client.connection.clone(), remote.path().to_str().unwrap()),
        store.path(),
    )
    .unwrap();
    let sync = Arc::new(RemoteSync::new(mirror.clone(), client.clone(), None));
    sync.pull().unwrap();
    let executor = RemoteBuildExecutor::new(sync.clone());
    let pdf = ".pitex-live/manuscript/main/main.pdf";
    executor.set_outputs(vec![pdf.to_string()], Some(pdf.to_string()));
    let plan = build_core::DirectCommandPlan::new(
        "/bin/sh",
        vec![
            "-c".to_string(),
            "printf '%PDF-late' > .pitex-live/manuscript/main/main.pdf".to_string(),
        ],
        build_core::WorkingDirectoryPolicy::ProjectRoot,
        build_core::EnvironmentPolicy::Inherit {
            overrides: HashMap::new(),
        },
    )
    .unwrap();
    let request = build_core::BuildProcessRequest {
        build_id: build_core::BuildID::new("b1").unwrap(),
        stage_index: 0,
        command: build_core::BuildProcessCommand::Direct(plan),
        project_root: mirror.root(),
        source_directory: mirror.root().join("manuscript"),
    };
    let mut emit = |output: build_core::BuildProcessOutput| {
        if output.channel == build_core::BuildLogChannel::System {
            build_core::BuildProcessExecuting::cancel(&executor, &request.build_id);
        }
    };
    let result = build_core::BuildProcessExecuting::execute(&executor, &request, &mut emit).unwrap();
    assert_eq!(result.exit_code, 130);
    assert!(
        !remote.join(".pitex-live").exists(),
        "remote output setup never ran"
    );
    assert!(!mirror.root().join(pdf).exists());
}

/// A manual nested target (required PDF outside `.pitex-live`) runs with
/// no output setup at all — the remote tree stays untouched.
#[cfg(unix)]
#[test]
fn live_manual_nested_target_runs_without_output_setup() {
    let Some(client) = live_client() else {
        eprintln!("skipped: PITEX_TEST_SSH_DESTINATION not set");
        return;
    };
    let remote = TempDir::new("remote");
    let store = TempDir::new("store");
    std::fs::create_dir_all(remote.join("manuscript")).unwrap();
    write(&remote.join("manuscript/main.tex"), "doc");
    let mirror = RemoteMirror::prepare(
        RemoteProject::new(client.connection.clone(), remote.path().to_str().unwrap()),
        store.path(),
    )
    .unwrap();
    let sync = Arc::new(RemoteSync::new(mirror.clone(), client.clone(), None));
    sync.pull().unwrap();
    let executor = RemoteBuildExecutor::new(sync.clone());
    executor.set_outputs(
        vec!["manuscript/main.pdf".to_string()],
        Some("manuscript/main.pdf".to_string()),
    );
    let plan = build_core::DirectCommandPlan::new(
        "/bin/sh",
        vec!["-c".to_string(), "printf '%%PDF-manual' > main.pdf".to_string()],
        build_core::WorkingDirectoryPolicy::SourceDirectory,
        build_core::EnvironmentPolicy::Inherit {
            overrides: HashMap::new(),
        },
    )
    .unwrap();
    let request = build_core::BuildProcessRequest {
        build_id: build_core::BuildID::new("b1").unwrap(),
        stage_index: 0,
        command: build_core::BuildProcessCommand::Direct(plan),
        project_root: mirror.root(),
        source_directory: mirror.root().join("manuscript"),
    };
    let result = build_core::BuildProcessExecuting::execute(&executor, &request, &mut |_| {}).unwrap();
    assert_eq!(result.exit_code, 0);
    assert_eq!(
        read(&mirror.root().join("manuscript/main.pdf")).as_deref(),
        Some("%PDF-manual")
    );
    assert!(
        !remote.join(".pitex-live").exists(),
        "no live tree is prepared for a manual target"
    );
}

/// `SshClient::run_git` end to end — a device repo reports top-level and
/// porcelain status exactly like the Git pane asks for them.
#[cfg(unix)]
#[test]
fn live_run_git_status() {
    let Some(client) = live_client() else {
        eprintln!("skipped: PITEX_TEST_SSH_DESTINATION not set");
        return;
    };
    let remote = TempDir::new("remote-git");
    std::fs::create_dir_all(remote.path()).unwrap();
    let dir = remote.path().to_str().unwrap().to_string();
    let git = |args: &[&str]| {
        let argv: Vec<String> = args.iter().map(|s| s.to_string()).collect();
        client.run_git(&dir, &argv).unwrap()
    };
    assert_eq!(git(&["init", "-q"]).status, 0);
    assert_eq!(git(&["config", "user.email", "test@example.com"]).status, 0);
    assert_eq!(git(&["config", "user.name", "Pitex Test"]).status, 0);
    write(&remote.join("main.tex"), "v1\n");
    assert_eq!(git(&["add", "main.tex"]).status, 0);
    assert_eq!(git(&["commit", "-q", "-m", "first"]).status, 0);
    write(&remote.join("main.tex"), "v2\n");
    write(&remote.join("notes.md"), "new\n");

    let top = git(&["rev-parse", "--show-toplevel"]);
    assert_eq!(top.status, 0, "{}", top.stderr_text());
    let root = top.stdout_text().trim().to_string();
    // The pane's exact status argv (git-core `status_args`); parsed
    // status is asserted at the pitex-shell level where git-core lives.
    let status = client
        .run_git(
            &root,
            &[
                "--no-optional-locks".to_string(),
                "status".to_string(),
                "--porcelain=v1".to_string(),
                "-z".to_string(),
                "--branch".to_string(),
                "--untracked-files=normal".to_string(),
            ],
        )
        .unwrap();
    assert_eq!(status.status, 0, "{}", status.stderr_text());
    let raw = status.stdout_text();
    assert!(raw.contains("## "), "{raw:?}");
    assert!(raw.contains(" M main.tex"), "{raw:?}");
    assert!(raw.contains("?? notes.md"), "{raw:?}");

    // A path that is not a repository answers non-zero — the only
    // "not a repository" signal the pane trusts.
    let plain = TempDir::new("not-a-repo");
    std::fs::create_dir_all(plain.path()).unwrap();
    let miss = client
        .run_git(
            plain.path().to_str().unwrap(),
            &[
                "rev-parse".to_string(),
                "--show-toplevel".to_string(),
            ],
        )
        .unwrap();
    assert_ne!(miss.status, 0);
}

// ─── Wave 1C regression tests ────────────────────────────────────────────────

#[cfg(unix)]
fn local_shell_client_with_trash(directory: &TempDir, trash_dir: &Path) -> SshClient {
    let executable = directory.join("fake-ssh-trash");
    write_test_executable(
        &executable,
        &format!(
            "#!/bin/sh\nexport HOME={home}\nexport XDG_DATA_HOME={xdg}\nfor argument do command=$argument; done\nexec /bin/sh -c \"exec $command\"\n",
            home = SshClient::quote(directory.path().to_str().unwrap()),
            xdg = SshClient::quote(trash_dir.to_str().unwrap()),
        ),
        0o700,
    );
    let mut client = SshClient::new(SshConnection::new("lab", "fixture", None, None, None));
    client.ssh_executable = executable;
    client.control_directory = None;
    transport(client)
}

#[cfg(unix)]
#[test]
fn trash_and_replace_keep_a_save_that_finishes_while_waiting_for_the_write_gate() {
    struct FinishingSave(PathBuf);
    impl MirrorWriteGate for FinishingSave {
        fn begin_sync_commit(&self) {
            if self.0.exists() {
                write(&self.0, "v2");
            }
        }
        fn end_sync_commit(&self) {}
    }

    for operation in ["trash", "replace", "move"] {
        let directory = TempDir::new(operation);
        let remote = directory.join("remote");
        let trash = directory.join("xdg");
        std::fs::create_dir_all(&trash).unwrap();
        write(&remote.join("main.tex"), "v1");
        write(&remote.join("incoming.tex"), "incoming");
        let client = local_shell_client_with_trash(&directory, &trash);
        let mirror = RemoteMirror::prepare(
            RemoteProject::new(client.connection.clone(), remote.to_str().unwrap()),
            &directory.join("store"),
        ).unwrap();
        let file = mirror.root().join("main.tex");
        let sync = RemoteSync::new(mirror, client, Some(Arc::new(FinishingSave(file.clone()))));
        sync.pull().unwrap();
        let result = match operation {
            "trash" => sync.trash_entry("main.tex", &no_local_trash),
            "replace" => sync.trash_replaced_entry("main.tex", &no_local_trash),
            _ => sync.move_entry("incoming.tex", "main.tex", Some(&no_local_trash)),
        };
        assert_eq!(read(&trash.join("Trash/files/main.tex")).as_deref(), Some("v1"));
        assert_eq!(read(&file).as_deref(), Some("v2"), "{operation}");
        assert!(result.is_err(), "{operation}");
    }
}

#[cfg(unix)]
#[test]
fn trash_preserves_excluded_and_non_utf8_entries_in_the_local_trash() {
    use std::os::unix::ffi::OsStrExt;

    let directory = TempDir::new("trash-native");
    let remote = directory.join("remote");
    let trash = directory.join("xdg");
    std::fs::create_dir_all(&trash).unwrap();
    write(&remote.join("drafts/old.tex"), "device");
    let client = local_shell_client_with_trash(&directory, &trash);
    let mirror = RemoteMirror::prepare(
        RemoteProject::new(client.connection.clone(), remote.to_str().unwrap()),
        &directory.join("store"),
    ).unwrap();
    let drafts = mirror.root().join("drafts");
    let sync = RemoteSync::new(mirror, client, None);
    sync.pull().unwrap();
    let name = std::ffi::OsStr::from_bytes(b"draft-\xff.tex");
    write(&drafts.join(name), "only draft");
    write(&drafts.join("venv/notes.tex"), "only notes");
    let bin = directory.join("local-trash");
    sync.trash_entry("drafts", &|urls| trash_into(&bin, &Mutex::default(), urls)).unwrap();
    assert!(!drafts.exists());
    assert_eq!(read(&bin.join(name)).as_deref(), Some("only draft"));
    assert_eq!(read(&bin.join("venv/notes.tex")).as_deref(), Some("only notes"));
    assert_eq!(read(&trash.join("Trash/files/drafts/old.tex")).as_deref(), Some("device"));
}

/// R6-06: Move to Trash, Rename, Duplicate, and New File must never destroy
/// text that exists only in the local mirror.
#[cfg(unix)]
#[test]
fn workspace_ops_refuse_to_destroy_mirror_only_text() {
    let directory = TempDir::new("r6-06-mirror-only");
    let remote = directory.join("remote");
    let trash_dir = directory.join("xdg-data");
    std::fs::create_dir_all(&trash_dir).unwrap();
    write(&remote.join("drafts/old.tex"), "V1 on device\n");
    write(&remote.join("a.tex"), "A on device\n");
    let client = local_shell_client_with_trash(&directory, &trash_dir);
    let mirror = RemoteMirror::prepare(
        RemoteProject::new(client.connection.clone(), remote.to_str().unwrap()),
        &directory.join("store"),
    )
    .unwrap();
    let sync = RemoteSync::new(mirror.clone(), client, None);
    sync.pull().unwrap();

    // (1) Unuploaded edit in drafts/old.tex: trash_entry(drafts) must refuse.
    write(&mirror.root().join("drafts/old.tex"), "V2 mirror only\n");
    let err = sync.trash_entry("drafts", &no_local_trash).unwrap_err();
    assert!(err.to_string().contains("unuploaded"), "{err}");
    assert_eq!(read(&mirror.root().join("drafts/old.tex")).as_deref(), Some("V2 mirror only\n"));
    assert_eq!(read(&remote.join("drafts/old.tex")).as_deref(), Some("V1 on device\n"));
    assert!(!trash_dir.join("Trash/files").exists());

    // (2) Mirror-only untitled.tex: rename (replace=false), replace (replace=true),
    // duplicate, and create_file must all refuse and keep the mirror-only text.
    write(&mirror.root().join("untitled.tex"), "Draft only in mirror\n");
    assert!(sync.move_entry("a.tex", "untitled.tex", None).is_err());
    assert_eq!(read(&mirror.root().join("untitled.tex")).as_deref(), Some("Draft only in mirror\n"));
    assert!(sync.move_entry("a.tex", "untitled.tex", Some(&no_local_trash)).is_err());
    assert_eq!(read(&mirror.root().join("untitled.tex")).as_deref(), Some("Draft only in mirror\n"));
    assert!(sync.duplicate_entry("a.tex", "untitled.tex").is_err());
    assert_eq!(read(&mirror.root().join("untitled.tex")).as_deref(), Some("Draft only in mirror\n"));
    assert!(sync.create_file("untitled.tex").is_err());
    assert_eq!(read(&mirror.root().join("untitled.tex")).as_deref(), Some("Draft only in mirror\n"));
}

/// R6B-50: Device Replace stages the displaced destination and verifies its
/// exact hash against the manifest before trashing, restoring on mismatch.
#[cfg(unix)]
#[test]
fn device_replace_stages_and_restores_on_concurrent_remote_edit() {
    let directory = TempDir::new("r6b-50-replace");
    let remote = directory.join("remote");
    let trash_dir = directory.join("xdg-data");
    std::fs::create_dir_all(&trash_dir).unwrap();
    write(&remote.join("src.tex"), "source\n");
    write(&remote.join("target.tex"), "v1\n");
    write(&remote.join("folder/a.tex"), "fa\n");
    let client = local_shell_client_with_trash(&directory, &trash_dir);
    let mirror = RemoteMirror::prepare(
        RemoteProject::new(client.connection.clone(), remote.to_str().unwrap()),
        &directory.join("store"),
    )
    .unwrap();
    let sync = RemoteSync::new(mirror.clone(), client, None);
    sync.pull().unwrap();

    // Collaborator saves newer target.tex on device after pull.
    write(&remote.join("target.tex"), "v2 collaborator\n");
    let err = sync.move_entry("src.tex", "target.tex", Some(&no_local_trash)).unwrap_err();
    assert!(err.to_string().contains("changed on"), "{err}");
    assert_eq!(read(&remote.join("target.tex")).as_deref(), Some("v2 collaborator\n"));
    assert_eq!(read(&remote.join("src.tex")).as_deref(), Some("source\n"));
    assert!(!trash_dir.join("Trash/files").exists(), "newer target must not go to Trash");

    // trash_replaced_entry also refuses and restores when device changed.
    let err = sync.trash_replaced_entry("target.tex", &no_local_trash).unwrap_err();
    assert!(err.to_string().contains("changed on"), "{err}");
    assert_eq!(read(&remote.join("target.tex")).as_deref(), Some("v2 collaborator\n"));
    assert!(!trash_dir.join("Trash/files").exists());

    // Collaborator adds an unrecorded file inside folder/: replacing folder/ refuses.
    write(&remote.join("folder/new_collab.tex"), "secret\n");
    let err = sync.move_entry("src.tex", "folder", Some(&no_local_trash)).unwrap_err();
    assert!(err.to_string().contains("changed on"), "{err}");
    assert_eq!(read(&remote.join("folder/new_collab.tex")).as_deref(), Some("secret\n"));
    assert_eq!(read(&remote.join("src.tex")).as_deref(), Some("source\n"));
    assert!(!trash_dir.join("Trash/files").exists());

    // After syncing, replacing the unchanged target.tex succeeds and trashes
    // the old copy under its original basename.
    sync.pull().unwrap();
    sync.move_entry("src.tex", "target.tex", Some(&no_local_trash)).unwrap();
    assert_eq!(read(&remote.join("target.tex")).as_deref(), Some("source\n"));
    assert!(!remote.join("src.tex").exists());
    assert_eq!(read(&trash_dir.join("Trash/files/target.tex")).as_deref(), Some("v2 collaborator\n"));
}

/// R6B-51: Remote build output placement verifies the pre-build mirror baseline
/// and preserves both the external mirror edit and the remote output on conflict.
#[cfg(unix)]
#[test]
fn remote_build_preserves_external_mirror_edit_on_output_conflict() {
    let directory = TempDir::new("r6b-51-build-conflict");
    let remote = directory.join("remote");
    write(&remote.join("main.tex"), "doc");
    write(&remote.join("main.pdf"), "%PDF-prebuild");
    let client = local_shell_client(&directory);
    let mirror = RemoteMirror::prepare(
        RemoteProject::new(client.connection.clone(), remote.to_str().unwrap()),
        &directory.join("store"),
    )
    .unwrap();
    let sync = Arc::new(RemoteSync::new(mirror.clone(), client, None));
    sync.pull().unwrap();

    let local_pdf = mirror.root().join("main.pdf");
    assert_eq!(read(&local_pdf).as_deref(), Some("%PDF-prebuild"));

    let executor = RemoteBuildExecutor::new(sync.clone());
    executor.set_outputs(vec!["main.pdf".to_string()], Some("main.pdf".to_string()));
    // Simulate a failing remote build that writes a partial PDF on the device
    // while an independent external edit replaces main.pdf in the local mirror.
    let script = format!(
        "printf '%%PDF-partial' > main.pdf; printf '%%PDF-external' > {}.new; mv {}.new {}; exit 1",
        SshClient::quote(local_pdf.to_str().unwrap()),
        SshClient::quote(local_pdf.to_str().unwrap()),
        SshClient::quote(local_pdf.to_str().unwrap()),
    );
    let plan = build_core::DirectCommandPlan::new(
        "/bin/sh",
        vec!["-c".to_string(), script],
        build_core::WorkingDirectoryPolicy::ProjectRoot,
        build_core::EnvironmentPolicy::Inherit { overrides: HashMap::new() },
    )
    .unwrap();
    let request = build_core::BuildProcessRequest {
        build_id: build_core::BuildID::new("r6b51").unwrap(),
        stage_index: 0,
        command: build_core::BuildProcessCommand::Direct(plan),
        project_root: mirror.root(),
        source_directory: mirror.root(),
    };
    let result = build_core::BuildProcessExecuting::execute(&executor, &request, &mut |_| {}).unwrap();
    assert_eq!(result.exit_code, 1);

    // External mirror edit must survive intact at main.pdf.
    assert_eq!(read(&local_pdf).as_deref(), Some("%PDF-external"));
    // Remote partial PDF must be preserved beside it.
    assert_eq!(
        read(&mirror.root().join("main (from remote build).pdf")).as_deref(),
        Some("%PDF-partial")
    );
    // main.pdf's identity must NOT be in placed_outputs so rollback leaves it alone.
    let ext_id = build_core::file_identity(&local_pdf).unwrap().unwrap().0;
    assert!(
        !result.placed_outputs.as_ref().unwrap().contains(&ext_id),
        "externally edited main.pdf must not be claimed in placed_outputs"
    );
}

/// A failed device build leaves its partial PDF on the device and its
/// rollback puts the PDF from before it back here. That copy is no edit:
/// Save does not upload it over the device's newer one, and the device's
/// next build downloads without a conflict. A PDF replaced by hand goes up.
#[cfg(unix)]
#[test]
fn an_output_put_back_after_a_failed_build_is_not_an_edit() {
    let directory = TempDir::new("restored-output");
    let remote = directory.join("remote");
    write(&remote.join("main.tex"), "doc");
    write(&remote.join("main.pdf"), "%PDF-first");
    let client = local_shell_client(&directory);
    let mirror = RemoteMirror::prepare(RemoteProject::new(client.connection.clone(), remote.to_str().unwrap()), &directory.join("store")).unwrap();
    let sync = Arc::new(RemoteSync::new(mirror.clone(), client, None));
    sync.pull().unwrap();
    let local_pdf = mirror.root().join("main.pdf");
    let executor = RemoteBuildExecutor::new(sync.clone());
    executor.set_outputs(vec!["main.pdf".to_string()], Some("main.pdf".to_string()));
    let plan = build_core::DirectCommandPlan::new(
        "/bin/sh",
        vec!["-c".to_string(), "printf '%s' '%PDF-second, partial' > main.pdf; exit 1".to_string()],
        build_core::WorkingDirectoryPolicy::ProjectRoot,
        build_core::EnvironmentPolicy::Inherit { overrides: HashMap::new() },
    )
    .unwrap();
    let request = build_core::BuildProcessRequest {
        build_id: build_core::BuildID::new("failed").unwrap(),
        stage_index: 0,
        command: build_core::BuildProcessCommand::Direct(plan),
        project_root: mirror.root(),
        source_directory: mirror.root(),
    };
    let result = build_core::BuildProcessExecuting::execute(&executor, &request, &mut |_| {}).unwrap();
    assert_eq!(result.exit_code, 1);
    assert_eq!(read(&local_pdf).as_deref(), Some("%PDF-second, partial"));
    // What the build's rollback does after the failed stage.
    write(&local_pdf, "%PDF-first");
    assert!(sync.push().unwrap().uploaded.is_empty());
    assert_eq!(read(&remote.join("main.pdf")).as_deref(), Some("%PDF-second, partial"));
    assert!(sync.pull().unwrap().downloaded.is_empty(), "the last good PDF stays here");
    sync.move_entry("main.pdf", "moved.pdf", None).unwrap();
    assert!(sync.push().unwrap().uploaded.is_empty(), "a rename must carry the rollback");
    drop(executor);
    drop(sync);
    let sync = RemoteSync::new(mirror.clone(), local_shell_client(&directory), None);
    assert!(sync.pull().unwrap().downloaded.is_empty());
    assert!(sync.push().unwrap().uploaded.is_empty(), "a restart must retain the rollback");
    assert_eq!(read(&remote.join("moved.pdf")).as_deref(), Some("%PDF-second, partial"));
    sync.move_entry("moved.pdf", "main.pdf", None).unwrap();
    write(&remote.join("main.pdf"), "%PDF-third, built in a terminal there");
    let report = sync.pull().unwrap();
    assert!(report.conflicts.is_empty(), "{:?}", report.conflicts);
    assert_eq!(report.downloaded, ["main.pdf"]);
    write(&local_pdf, "%PDF-replaced by hand");
    assert_eq!(sync.push().unwrap().uploaded, ["main.pdf"]);
    assert_eq!(read(&remote.join("main.pdf")).as_deref(), Some("%PDF-replaced by hand"));
}

#[cfg(unix)]
#[test]
fn a_damaged_rollback_record_cannot_authorize_overwriting_device_output() {
    let directory = TempDir::new("damaged-rollback");
    let remote = directory.join("remote");
    write(&remote.join("main.pdf"), "%PDF-device");
    let (mirror, sync) = pulled_mirror(&directory, &remote);
    drop(sync);
    write(&mirror.root().join("main.pdf"), "%PDF-restored");
    write(&mirror.directory.join("replaced-outputs.json"), "{");
    let reopened = RemoteSync::new(mirror.clone(), local_shell_client(&directory), None);
    assert_eq!(reopened.pull().unwrap().conflicts, ["main.pdf"]);
    assert!(reopened.push().unwrap().uploaded.is_empty());
    assert_eq!(read(&remote.join("main.pdf")).as_deref(), Some("%PDF-device"));
    assert_eq!(read(&mirror.root().join("main.pdf")).as_deref(), Some("%PDF-restored"));
}

/// A bibliography corrected by hand again, after a device build wrote over
/// the correction, is an edit like any other: only the PDF and its SyncTeX
/// data are ever put back by a build.
#[cfg(unix)]
#[test]
fn a_correction_made_again_after_a_device_build_is_uploaded() {
    let directory = TempDir::new("corrected-output");
    let remote = directory.join("remote");
    write(&remote.join("main.tex"), "doc");
    write(&remote.join("main.bbl"), "Smith, corrected");
    let (mirror, sync) = pulled_mirror(&directory, &remote);
    let sync = Arc::new(sync);
    let executor = RemoteBuildExecutor::new(sync.clone());
    executor.set_outputs(vec!["main.pdf".to_string(), "main.bbl".to_string()], Some("main.pdf".to_string()));
    let plan = build_core::DirectCommandPlan::new(
        "/bin/sh",
        vec!["-c".to_string(), "printf '%s' '%PDF-new' > main.pdf; printf 'Smth, regenerated' > main.bbl".to_string()],
        build_core::WorkingDirectoryPolicy::ProjectRoot,
        build_core::EnvironmentPolicy::Inherit { overrides: HashMap::new() },
    )
    .unwrap();
    let request = build_core::BuildProcessRequest {
        build_id: build_core::BuildID::new("bbl").unwrap(),
        stage_index: 0,
        command: build_core::BuildProcessCommand::Direct(plan),
        project_root: mirror.root(),
        source_directory: mirror.root(),
    };
    let result = build_core::BuildProcessExecuting::execute(&executor, &request, &mut |_| {}).unwrap();
    assert_eq!(result.exit_code, 0);
    let local = mirror.root().join("main.bbl");
    assert_eq!(read(&local).as_deref(), Some("Smth, regenerated"));
    write(&local, "Smith, corrected");
    assert_eq!(sync.push().unwrap().uploaded, ["main.bbl"]);
    assert_eq!(read(&remote.join("main.bbl")).as_deref(), Some("Smith, corrected"));
}

/// R8LW-07: a pull during a remote build (from the Git panel) writes the
/// half-written output into the mirror with its manifest hash. That copy is
/// the sync's, not the user's edit, so the finished output replaces it.
#[cfg(unix)]
#[test]
fn a_pull_during_a_remote_build_is_not_an_outside_edit() {
    let directory = TempDir::new("r8lw-07-pull-during-build");
    let remote = directory.join("remote");
    write(&remote.join("main.tex"), "doc");
    write(&remote.join("main.pdf"), "%PDF-prebuild");
    let (mirror, sync) = pulled_mirror(&directory, &remote);
    let sync = Arc::new(sync);
    let executor = RemoteBuildExecutor::new(sync.clone());
    executor.set_outputs(vec!["main.pdf".to_string()], Some("main.pdf".to_string()));
    let plan = build_core::DirectCommandPlan::new(
        "/bin/sh",
        vec!["-c".to_string(), "printf '%%PDF-partial' > main.pdf; sleep 3; printf '%%PDF-final' > main.pdf".to_string()],
        build_core::WorkingDirectoryPolicy::ProjectRoot,
        build_core::EnvironmentPolicy::Inherit { overrides: HashMap::new() },
    )
    .unwrap();
    let request = build_core::BuildProcessRequest {
        build_id: build_core::BuildID::new("r8lw07").unwrap(),
        stage_index: 0,
        command: build_core::BuildProcessCommand::Direct(plan),
        project_root: mirror.root(),
        source_directory: mirror.root(),
    };
    let build = std::thread::spawn(move || {
        build_core::BuildProcessExecuting::execute(&executor, &request, &mut |_| {}).unwrap()
    });
    std::thread::sleep(std::time::Duration::from_millis(1500));
    sync.pull().unwrap();
    assert_eq!(read(&mirror.root().join("main.pdf")).as_deref(), Some("%PDF-partial"));
    let result = build.join().unwrap();
    assert_eq!(result.exit_code, 0);
    assert_eq!(read(&mirror.root().join("main.pdf")).as_deref(), Some("%PDF-final"));
    assert!(!mirror.root().join("main (from remote build).pdf").exists());
}

/// R6-19: Missing source in move_entry / duplicate_entry reports the source
/// name, not the destination name.
#[cfg(unix)]
#[test]
fn move_and_duplicate_report_missing_source_name_not_destination() {
    let directory = TempDir::new("r6-19-source-name");
    let remote = directory.join("remote");
    write(&remote.join("main.tex"), "doc");
    let client = local_shell_client(&directory);
    let mirror = RemoteMirror::prepare(
        RemoteProject::new(client.connection.clone(), remote.to_str().unwrap()),
        &directory.join("store"),
    )
    .unwrap();
    let sync = RemoteSync::new(mirror.clone(), client, None);
    sync.pull().unwrap();

    let err = sync.move_entry("untitled.tex", "paper.tex", None).unwrap_err();
    assert!(err.to_string().contains("untitled.tex"), "{err}");
    assert!(!err.to_string().contains("paper.tex"), "{err}");

    let err = sync.duplicate_entry("untitled.tex", "paper.tex").unwrap_err();
    assert!(err.to_string().contains("untitled.tex"), "{err}");
    assert!(!err.to_string().contains("paper.tex"), "{err}");
}

/// R6-20: Pull mirrors empty folders on the device, and create_directory adopts
/// an existing real remote folder that is not yet in the local mirror.
#[cfg(unix)]
#[test]
fn pull_mirrors_empty_remote_folder_and_create_directory_adopts_existing_remote_dir() {
    let directory = TempDir::new("r6-20-empty-dir");
    let remote = directory.join("remote");
    write(&remote.join("main.tex"), "doc");
    std::fs::create_dir_all(remote.join("figures")).unwrap();
    let client = local_shell_client(&directory);
    let mirror = RemoteMirror::prepare(
        RemoteProject::new(client.connection.clone(), remote.to_str().unwrap()),
        &directory.join("store"),
    )
    .unwrap();
    let sync = RemoteSync::new(mirror.clone(), client, None);
    sync.pull().unwrap();
    assert!(mirror.root().join("figures").is_dir(), "empty remote folder must appear in mirror");

    // A folder created on the device after the last pull can be adopted by create_directory.
    std::fs::create_dir_all(remote.join("tables")).unwrap();
    assert!(!mirror.root().join("tables").exists());
    sync.create_directory("tables").unwrap();
    assert!(mirror.root().join("tables").is_dir());
    // Creating it again when already present in the mirror still refuses.
    assert!(sync.create_directory("tables").is_err());
}

#[cfg(unix)]
#[test]
fn a_file_blocking_an_empty_device_folder_makes_the_pull_partial() {
    let directory = TempDir::new("blocked-empty");
    let remote = directory.join("remote");
    std::fs::create_dir_all(remote.join("notes")).unwrap();
    let client = local_shell_client(&directory);
    let mirror = RemoteMirror::prepare(
        RemoteProject::new(client.connection.clone(), remote.to_str().unwrap()),
        &directory.join("store"),
    ).unwrap();
    write(&mirror.root().join("notes"), "draft");
    let sync = RemoteSync::new(mirror.clone(), client, None);
    let report = sync.pull().unwrap();
    assert_eq!(report.failed, ["notes"]);
    assert!(report.is_partial());
    assert_eq!(read(&mirror.root().join("notes")).as_deref(), Some("draft"));
}

/// An empty folder the device removed or renamed leaves the local copy
/// too, nested ones included, after a relaunch as well. A folder made only
/// here, or one that holds a file here, stays.
#[cfg(unix)]
#[test]
fn an_empty_folder_gone_on_the_device_goes_here_too() {
    let directory = TempDir::new("gone-folders");
    let remote = directory.join("remote");
    write(&remote.join("main.tex"), "doc");
    for dir in ["figs/old", "data", "notes", "later"] {
        std::fs::create_dir_all(remote.join(dir)).unwrap();
    }
    let (mirror, sync) = pulled_mirror(&directory, &remote);
    let here = |dir: &str| mirror.root().join(dir).is_dir();
    assert!(here("figs/old") && here("data") && here("notes"));
    std::fs::create_dir_all(mirror.root().join("mine")).unwrap();
    write(&mirror.root().join("notes/draft.tex"), "mine\n");
    std::fs::remove_dir_all(remote.join("figs")).unwrap();
    std::fs::rename(remote.join("data"), remote.join("data2")).unwrap();
    std::fs::remove_dir(remote.join("notes")).unwrap();
    let report = sync.pull().unwrap();
    assert!(report.failed.is_empty() && report.conflicts.is_empty(), "{report:?}");
    assert!(!here("figs") && !here("data") && here("data2"));
    assert!(here("mine"), "a folder made here stays");
    assert_eq!(read(&mirror.root().join("notes/draft.tex")).as_deref(), Some("mine\n"));
    sync.create_directory("figs").unwrap();
    assert!(remote.join("figs").is_dir());
    // After a relaunch the engine still knows which folders came from the device.
    drop(sync);
    std::fs::remove_dir(remote.join("later")).unwrap();
    let sync = RemoteSync::new(mirror.clone(), local_shell_client(&directory), None);
    sync.pull().unwrap();
    assert!(!here("later") && here("mine") && here("figs"));
}

/// R6-22: Pull resolves file<->folder type changes when the local entry is
/// untouched, and returns partial per-file failures in SyncReport::failed
/// without failing the whole pull for other files.
#[cfg(unix)]
#[test]
fn pull_resolves_file_folder_type_changes_and_reports_per_file_failures() {
    let directory = TempDir::new("r6-22-type-change");
    let remote = directory.join("remote");
    write(&remote.join("main.tex"), "doc");
    write(&remote.join("notes/a.tex"), "note a");
    let client = local_shell_client(&directory);
    let mirror = RemoteMirror::prepare(
        RemoteProject::new(client.connection.clone(), remote.to_str().unwrap()),
        &directory.join("store"),
    )
    .unwrap();
    let sync = RemoteSync::new(mirror.clone(), client, None);
    sync.pull().unwrap();
    assert!(mirror.root().join("notes/a.tex").is_file());

    // Case A: Folder notes/ replaced by regular file notes on device.
    std::fs::remove_dir_all(remote.join("notes")).unwrap();
    write(&remote.join("notes"), "plain file now");
    let report = sync.pull().unwrap();
    assert!(report.failed.is_empty(), "{:?}", report.failed);
    assert!(mirror.root().join("notes").is_file());
    assert_eq!(read(&mirror.root().join("notes")).as_deref(), Some("plain file now"));

    // Case B: Regular file notes replaced by folder notes/b.tex on device.
    std::fs::remove_file(remote.join("notes")).unwrap();
    write(&remote.join("notes/b.tex"), "note b");
    let report = sync.pull().unwrap();
    assert!(report.failed.is_empty(), "{:?}", report.failed);
    assert!(mirror.root().join("notes/b.tex").is_file());
    assert_eq!(read(&mirror.root().join("notes/b.tex")).as_deref(), Some("note b"));

    // Case C: Mirror has an unuploaded local file under notes/, while device
    // replaces notes/ with file notes AND adds new.tex. Pull must succeed with
    // new.tex downloaded, keep notes/local.tex intact, and list notes in failed.
    write(&mirror.root().join("notes/local.tex"), "keep me");
    std::fs::remove_dir_all(remote.join("notes")).unwrap();
    write(&remote.join("notes"), "remote file");
    write(&remote.join("new.tex"), "brand new");
    let report = sync.pull().unwrap();
    assert!(report.downloaded.contains(&"new.tex".to_string()), "{:?}", report.downloaded);
    assert_eq!(read(&mirror.root().join("new.tex")).as_deref(), Some("brand new"));
    assert_eq!(read(&mirror.root().join("notes/local.tex")).as_deref(), Some("keep me"));
    assert!(report.failed.contains(&"notes".to_string()), "{:?}", report.failed);
    assert!(report.is_partial());
}

/// R6B-45: Reopening the same remote folder with a different SSH identity
/// rebinds the shared client instead of sticking to the previous identity.
#[test]
fn shared_rebinds_client_when_ssh_identity_changes_while_sharing_state() {
    let directory = TempDir::new("r6b-45-identity");
    let store = directory.join("store");
    let conn1 = SshConnection::new(
        "lab",
        "lab.example",
        Some("alice".into()),
        Some(22),
        Some("~/.ssh/id_one".into()),
    );
    let conn2 = SshConnection::new(
        "lab",
        "lab.example",
        Some("alice".into()),
        Some(22),
        Some("~/.ssh/id_two".into()),
    );
    let m1 = RemoteMirror::prepare(RemoteProject::new(conn1, "/srv/paper"), &store).unwrap();
    let s1 = RemoteSync::shared(m1.clone(), None);
    assert_eq!(s1.client.connection.identity_file.as_deref(), Some("~/.ssh/id_one"));

    let m2 = RemoteMirror::prepare(RemoteProject::new(conn2, "/srv/paper"), &store).unwrap();
    assert_eq!(m1.directory, m2.directory);
    let s2 = RemoteSync::shared(m2, None);
    assert_eq!(s2.client.connection.identity_file.as_deref(), Some("~/.ssh/id_two"));
}

/// R6B-46: Pull restores a locally missing copy of an unchanged device file.
#[cfg(unix)]
#[test]
fn pull_restores_locally_deleted_unchanged_device_file() {
    let remote: HashMap<String, String> = [("main.tex".into(), "h1".into())].into_iter().collect();
    let manifest: HashMap<String, String> = [("main.tex".into(), "h1".into())].into_iter().collect();
    let local: HashMap<String, String> = HashMap::new();
    let plan = SyncPlanner::pull(&remote, &manifest, &local);
    assert_eq!(plan.download, ["main.tex"]);

    let directory = TempDir::new("r6b-46-restore");
    let remote_dir = directory.join("remote");
    write(&remote_dir.join("main.tex"), "doc");
    write(&remote_dir.join("chapter.tex"), "chapter text");
    let client = local_shell_client(&directory);
    let mirror = RemoteMirror::prepare(
        RemoteProject::new(client.connection.clone(), remote_dir.to_str().unwrap()),
        &directory.join("store"),
    )
    .unwrap();
    let sync = RemoteSync::new(mirror.clone(), client, None);
    sync.pull().unwrap();
    std::fs::remove_file(mirror.root().join("chapter.tex")).unwrap();
    assert!(!mirror.root().join("chapter.tex").exists());

    let report = sync.pull().unwrap();
    assert_eq!(report.downloaded, ["chapter.tex"]);
    assert_eq!(read(&mirror.root().join("chapter.tex")).as_deref(), Some("chapter text"));
}

/// R6B-56: Upload bounds its snapshot read and refuses a file that reached or
/// exceeded the 50 MiB SSH sync size limit.
#[cfg(unix)]
#[test]
fn upload_rejects_file_that_exceeds_size_limit() {
    let directory = TempDir::new("r6b-56-oversized");
    let remote = directory.join("remote");
    write(&remote.join("main.tex"), "doc");
    let client = local_shell_client(&directory);
    let mirror = RemoteMirror::prepare(
        RemoteProject::new(client.connection.clone(), remote.to_str().unwrap()),
        &directory.join("store"),
    )
    .unwrap();
    let sync = RemoteSync::new(mirror.clone(), client, None);
    sync.pull().unwrap();

    // Create a sparse 50 MiB file in the mirror (fast, zero disk blocks).
    let big = mirror.root().join("big.bin");
    let f = std::fs::File::create(&big).unwrap();
    f.set_len(RemoteSyncRules::MAXIMUM_FILE_SIZE).unwrap();
    drop(f);

    // push_paths must refuse it and never place big.bin on the device.
    let err = sync.push_paths(&["big.bin".to_string()]).unwrap_err();
    assert!(err.to_string().contains("50 MB"), "{err}");
    assert!(!remote.join("big.bin").exists());

    // Even resolve(..., true) — which bypasses local_hashes() preflight — must
    // reject the oversized snapshot before packing/sending.
    let err = sync.resolve("big.bin", true).unwrap_err();
    assert!(err.to_string().contains("50 MB"), "{err}");
    assert!(!remote.join("big.bin").exists());
}

/// A file written again while its upload runs (two TODOs ticked in a row):
/// the first upload reports what it sent as uploaded, and the second
/// write goes with the next one.
#[cfg(unix)]
#[test]
fn a_file_written_again_during_its_upload_is_not_reported_as_failed() {
    use std::time::{Duration, Instant};
    let directory = TempDir::new("rewrite-during-upload");
    let remote = directory.join("remote");
    write(&remote.join("chap.tex"), "% TODO: one\n% TODO: two\n");
    let (uploading, release) = (directory.join("uploading"), directory.join("release"));
    let quote = |path: &Path| SshClient::quote(path.to_str().unwrap());
    let executable = directory.join("ssh-slow-upload");
    write_test_executable(&executable, &format!(
        "#!/bin/sh\nfor argument do command=$argument; done\n\
         case \"$command\" in *'tar -xf - -C'*) : > {}; n=0; while [ ! -f {} ]; do\n\
         n=$((n+1)); [ \"$n\" -lt 500 ] || exit 9; sleep 0.02; done ;; esac\n\
         exec /bin/sh -c \"exec $command\"\n",
        quote(&uploading), quote(&release),
    ), 0o700);
    let mut client = SshClient::new(SshConnection::new("lab", "lab", None, None, None));
    client.ssh_executable = executable;
    client.control_directory = None;
    let mirror = RemoteMirror::prepare(RemoteProject::new(client.connection.clone(), remote.to_str().unwrap()), &directory.join("store")).unwrap();
    let sync = Arc::new(RemoteSync::new(mirror.clone(), client, None));
    sync.pull().unwrap();
    let file = mirror.root().join("chap.tex");
    write(&file, "% DONE: one\n% TODO: two\n");
    let worker = sync.clone();
    let first = std::thread::spawn(move || worker.push_paths(&["chap.tex".into()]));
    let deadline = Instant::now() + Duration::from_secs(10);
    while !uploading.exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(uploading.exists(), "the upload never started");
    write(&file, "% DONE: one\n% DONE: two\n");
    write(&release, "");
    let report = first.join().unwrap().unwrap();
    assert_eq!(report.uploaded, ["chap.tex"]);
    assert_eq!(read(&remote.join("chap.tex")).as_deref(), Some("% DONE: one\n% TODO: two\n"));
    assert_eq!(sync.push_paths(&["chap.tex".into()]).unwrap().uploaded, ["chap.tex"]);
    assert_eq!(read(&remote.join("chap.tex")).as_deref(), Some("% DONE: one\n% DONE: two\n"));
}

#[cfg(unix)]
#[test]
fn first_pull_reports_a_missing_source_rewritten_during_download() {
    let directory = TempDir::new("first-pull");
    let remote = directory.join("remote");
    write(&remote.join("main.tex"), "initial");
    let arm = directory.join("arm");
    let client = tearing_client(&directory, &remote, &arm);
    let mirror = RemoteMirror::prepare(
        RemoteProject::new(client.connection.clone(), remote.to_str().unwrap()),
        &directory.join("store"),
    ).unwrap();
    let sync = RemoteSync::new(mirror.clone(), client, None);
    write(&arm, "");
    let first = sync.pull().unwrap();
    assert!(!mirror.root().join("main.tex").exists());
    assert!(first.is_partial());
    assert_eq!(first.failed, ["main.tex"]);
    assert_eq!(sync.pull().unwrap().downloaded, ["main.tex"]);
    assert_eq!(read(&mirror.root().join("main.tex")).as_deref(), Some("torn"));
}

#[cfg(unix)]
#[test]
fn pull_reports_partial_failure_on_mid_pull_device_edit() {
    let directory = TempDir::new("r6b-57-torn-partial");
    let remote = directory.join("remote");
    write(&remote.join("main.tex"), "base");
    let arm = directory.join("arm");
    let client = tearing_client(&directory, &remote, &arm);
    let mirror = RemoteMirror::prepare(
        RemoteProject::new(client.connection.clone(), remote.to_str().unwrap()),
        &directory.join("store"),
    )
    .unwrap();
    let sync = RemoteSync::new(mirror.clone(), client, None);
    sync.pull().unwrap();

    write(&remote.join("main.tex"), "device");
    write(&arm, "");
    let report = sync.pull().unwrap();
    assert!(report.downloaded.is_empty());
    assert_eq!(report.failed, ["main.tex"]);
    assert!(report.is_partial());
    assert_eq!(read(&mirror.root().join("main.tex")).as_deref(), Some("base"));

    let report2 = sync.pull().unwrap();
    assert_eq!(report2.downloaded, ["main.tex"]);
    assert!(report2.failed.is_empty());
    assert!(!report2.is_partial());
}

/// R6-65: A named pipe (FIFO) at a synced path on the device must not block
/// probe() or pull().
#[cfg(unix)]
#[test]
fn probe_and_pull_do_not_block_on_remote_named_pipe() {
    let directory = TempDir::new("r6-65-fifo");
    let remote = directory.join("remote");
    write(&remote.join("main.tex"), "doc");
    let client = local_shell_client(&directory);
    let mirror = RemoteMirror::prepare(
        RemoteProject::new(client.connection.clone(), remote.to_str().unwrap()),
        &directory.join("store"),
    )
    .unwrap();
    let sync = Arc::new(RemoteSync::new(mirror.clone(), client, None));
    sync.pull().unwrap();

    // Replace main.tex on the device with a named pipe (FIFO).
    std::fs::remove_file(remote.join("main.tex")).unwrap();
    let status = std::process::Command::new("mkfifo")
        .arg(remote.join("main.tex"))
        .status()
        .unwrap();
    assert!(status.success());

    let (tx, rx) = std::sync::mpsc::channel();
    let sync_clone = sync.clone();
    std::thread::spawn(move || {
        let _ = tx.send(sync_clone.pull());
    });
    let result = rx
        .recv_timeout(std::time::Duration::from_secs(5))
        .expect("pull() blocked on remote named pipe");
    let report = result.unwrap();
    // main.tex is Unavailable (not Absent), so mirror copy is kept and pull returns promptly.
    assert!(report.deleted.is_empty());
    assert_eq!(read(&mirror.root().join("main.tex")).as_deref(), Some("doc"));
}

/// R6B-47: Backslash in a GNU/Linux device filename is decoded from sha256sum's
/// escaped format and synced instead of silently hidden.
#[cfg(unix)]
#[test]
fn parse_hashes_and_pull_handle_backslash_in_linux_filename() {
    let hash = "b".repeat(64);
    let parsed = remote_scripts::parse_hashes(&format!(
        "\\{hash}  ./a\\\\b.tex\n\\{hash}  ./bad\\nname.tex\n"
    ));
    assert_eq!(parsed.get("a\\b.tex"), Some(&hash));
    assert!(!parsed.contains_key("bad\nname.tex"));

    let directory = TempDir::new("r6b-47-backslash");
    let remote = directory.join("remote");
    write(&remote.join("main.tex"), "doc");
    write(&remote.join(r"a\b.tex"), "backslash content");
    let client = local_shell_client(&directory);
    let mirror = RemoteMirror::prepare(
        RemoteProject::new(client.connection.clone(), remote.to_str().unwrap()),
        &directory.join("store"),
    )
    .unwrap();
    let sync = RemoteSync::new(mirror.clone(), client, None);
    let report = sync.pull().unwrap();
    assert!(report.downloaded.contains(&r"a\b.tex".to_string()), "{:?}", report.downloaded);
    assert_eq!(read(&mirror.root().join(r"a\b.tex")).as_deref(), Some("backslash content"));
}

/// R6M-42: One unreadable file on the device must not fail the whole pull or
/// falsely delete an already-cached local copy of a file that later becomes
/// unreadable.
#[cfg(unix)]
#[test]
fn pull_skips_unreadable_remote_file_without_failing_or_deleting_cached_copy() {
    use std::os::unix::fs::PermissionsExt;

    let directory = TempDir::new("r6m-42-unreadable");
    let remote = directory.join("remote");
    write(&remote.join("main.tex"), "doc");
    write(&remote.join("notes/private.txt"), "secret");
    write(&remote.join("notes/cached.txt"), "cached");
    let private = remote.join("notes/private.txt");
    let cached = remote.join("notes/cached.txt");
    std::fs::set_permissions(&private, std::fs::Permissions::from_mode(0o000)).unwrap();

    // Ensure TempDir cleanup can remove chmod-000 files even if an assert fails.
    struct RestoreMode(Vec<PathBuf>);
    impl Drop for RestoreMode {
        fn drop(&mut self) {
            for path in &self.0 {
                let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o644));
            }
        }
    }
    let _restore = RestoreMode(vec![private.clone(), cached.clone()]);
    // Root (e.g. Ubuntu 22.04 CI container) can still read mode-000 files.
    if std::fs::File::open(&private).is_ok() {
        return;
    }

    let client = local_shell_client(&directory);
    let mirror = RemoteMirror::prepare(
        RemoteProject::new(client.connection.clone(), remote.to_str().unwrap()),
        &directory.join("store"),
    )
    .unwrap();
    let sync = RemoteSync::new(mirror.clone(), client, None);

    // Initial pull succeeds and downloads readable files while skipping private.txt.
    let report = sync.pull().unwrap();
    assert!(report.downloaded.contains(&"main.tex".to_string()), "{:?}", report.downloaded);
    assert!(report.downloaded.contains(&"notes/cached.txt".to_string()), "{:?}", report.downloaded);
    assert!(!report.downloaded.contains(&"notes/private.txt".to_string()), "{:?}", report.downloaded);
    assert_eq!(read(&mirror.root().join("main.tex")).as_deref(), Some("doc"));
    assert_eq!(read(&mirror.root().join("notes/cached.txt")).as_deref(), Some("cached"));
    assert!(!mirror.root().join("notes/private.txt").exists());

    // Making a previously-synced file unreadable must fail the pull (never
    // mark the stale mirror Synced) without deleting the cached local copy.
    std::fs::set_permissions(&cached, std::fs::Permissions::from_mode(0o000)).unwrap();
    write(&remote.join("main.tex"), "doc v2");
    let err = sync.pull().unwrap_err();
    assert!(err.to_string().contains("notes/cached.txt"), "{err}");
    assert_eq!(read(&mirror.root().join("notes/cached.txt")).as_deref(), Some("cached"));

    // Once permissions are restored, both updated and newly readable files sync.
    std::fs::set_permissions(&private, std::fs::Permissions::from_mode(0o644)).unwrap();
    std::fs::set_permissions(&cached, std::fs::Permissions::from_mode(0o644)).unwrap();
    let report3 = sync.pull().unwrap();
    assert!(report3.downloaded.contains(&"main.tex".to_string()), "{:?}", report3.downloaded);
    assert!(report3.downloaded.contains(&"notes/private.txt".to_string()), "{:?}", report3.downloaded);
    assert_eq!(read(&mirror.root().join("main.tex")).as_deref(), Some("doc v2"));
    assert_eq!(read(&mirror.root().join("notes/private.txt")).as_deref(), Some("secret"));
    assert_eq!(read(&mirror.root().join("notes/cached.txt")).as_deref(), Some("cached"));
}

/// R6M-102: Uploading edits over an existing remote file preserves the
/// remote file's permission bits (e.g. 0664 and 0755) instead of resetting
/// them to 0644.
#[cfg(unix)]
#[test]
fn push_preserves_existing_remote_file_permissions() {
    use std::os::unix::fs::PermissionsExt;

    let directory = TempDir::new("r6m-102-preserve-mode");
    let remote = directory.join("remote");
    let shared = remote.join("shared.tex");
    let script = remote.join("build.sh");
    write(&shared, "v1");
    write(&script, "#!/bin/sh\necho v1\n");
    std::fs::set_permissions(&shared, std::fs::Permissions::from_mode(0o664)).unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();

    let client = local_shell_client(&directory);
    let mirror = RemoteMirror::prepare(
        RemoteProject::new(client.connection.clone(), remote.to_str().unwrap()),
        &directory.join("store"),
    )
    .unwrap();
    let sync = RemoteSync::new(mirror.clone(), client, None);
    sync.pull().unwrap();

    // Edit in mirror and force mirror modes to 0644 (simulating umask / atomic
    // editor save / Windows client without POSIX modes).
    write(&mirror.root().join("shared.tex"), "v2");
    write(&mirror.root().join("build.sh"), "#!/bin/sh\necho v2\n");
    std::fs::set_permissions(mirror.root().join("shared.tex"), std::fs::Permissions::from_mode(0o644)).unwrap();
    std::fs::set_permissions(mirror.root().join("build.sh"), std::fs::Permissions::from_mode(0o644)).unwrap();

    let report = sync.push().unwrap();
    assert_eq!(report.uploaded, ["build.sh", "shared.tex"]);
    assert_eq!(read(&shared).as_deref(), Some("v2"));
    assert_eq!(read(&script).as_deref(), Some("#!/bin/sh\necho v2\n"));
    assert_eq!(
        std::fs::metadata(&shared).unwrap().permissions().mode() & 0o777,
        0o664,
        "shared.tex should retain 0664"
    );
    assert_eq!(
        std::fs::metadata(&script).unwrap().permissions().mode() & 0o777,
        0o755,
        "build.sh should retain 0755"
    );
}

/// R9L-13: a listed folder whose name ends with a space opens itself, not
/// the folder without the space.
#[cfg(unix)]
#[test]
fn list_directory_keeps_edge_spaces_of_a_folder_name() {
    let directory = TempDir::new("edge-space");
    let remote = directory.join("remote");
    std::fs::create_dir_all(remote.join("draft ")).unwrap();
    write(&remote.join("draft /inside.tex"), "x");
    std::fs::create_dir_all(remote.join("draft")).unwrap();
    write(&remote.join("draft/other.tex"), "x");
    let executable = directory.join("ssh-local");
    write_test_executable(&executable, "#!/bin/sh\nfor argument do command=$argument; done\nexec /bin/sh -c \"exec $command\"\n", 0o700);
    let mut client = SshClient::new(SshConnection::new("fixture", "fixture", None, None, None));
    client.ssh_executable = executable;
    client.control_directory = None;
    let root = remote.canonicalize().unwrap();
    let listing = client.list_directory(&format!("{}/draft ", root.display())).unwrap();
    assert_eq!(listing.files, ["inside.tex"]);
    assert!(listing.path.ends_with("/draft "), "{}", listing.path);
}

// ─── Round 14 regression tests ───────────────────────────────────────────────

/// R14L-15: unreadable directories, failing stat, unreadable synced files, and
/// failing sha256sum must fail pull() rather than silently marking a stale
/// mirror Synced.
#[cfg(unix)]
#[test]
fn r14l_15_incomplete_listing_and_hash_errors_fail_pull() {
    use std::os::unix::fs::PermissionsExt;

    // 1. Unreadable directory on device fails pull without deleting cached copy.
    {
        let directory = TempDir::new("r14l-15-dir");
        let remote = directory.join("remote");
        write(&remote.join("main.tex"), "v1");
        write(&remote.join("chapters/ch1.tex"), "ch1-v1");
        let client = local_shell_client(&directory);
        let mirror = RemoteMirror::prepare(
            RemoteProject::new(client.connection.clone(), remote.to_str().unwrap()),
            &directory.join("store"),
        )
        .unwrap();
        let sync = RemoteSync::new(mirror.clone(), client, None);
        sync.pull().unwrap();

        write(&remote.join("chapters/ch1.tex"), "ch1-v2");
        let chapters = remote.join("chapters");
        std::fs::set_permissions(&chapters, std::fs::Permissions::from_mode(0o000)).unwrap();
        let is_root = std::fs::read_dir(&chapters).is_ok();
        if !is_root {
            assert!(sync.pull().is_err(), "chmod 000 dir must fail pull");
            assert_eq!(read(&mirror.root().join("chapters/ch1.tex")).as_deref(), Some("ch1-v1"));
        }
        std::fs::set_permissions(&chapters, std::fs::Permissions::from_mode(0o755)).unwrap();
        if !is_root {
            let retry = sync.pull().unwrap();
            assert_eq!(retry.downloaded, ["chapters/ch1.tex"]);
            assert_eq!(read(&mirror.root().join("chapters/ch1.tex")).as_deref(), Some("ch1-v2"));
        }
    }

    // 2. Persistent stat or sha256sum failure fails pull and recovers cleanly once cleared.
    for tool in ["stat", "sha256sum"] {
        let directory = TempDir::new(&format!("r14l-15-{tool}"));
        let remote = directory.join("remote");
        let shims = directory.join("shims");
        std::fs::create_dir_all(&shims).unwrap();
        write(&remote.join("main.tex"), "v1");
        let ssh = directory.join("ssh-shim");
        write_test_executable(
            &ssh,
            &format!(
                "#!/bin/sh\nfor a do cmd=$a; done\nPATH={}:$PATH exec /bin/sh -c \"exec $cmd\"\n",
                SshClient::quote(shims.to_str().unwrap())
            ),
            0o700,
        );
        let mut client = SshClient::new(SshConnection::new("lab", "lab", None, None, None));
        client.ssh_executable = ssh;
        client.control_directory = None;
        let client = transport(client);
        let mirror = RemoteMirror::prepare(
            RemoteProject::new(client.connection.clone(), remote.to_str().unwrap()),
            &directory.join("store"),
        )
        .unwrap();
        let sync = RemoteSync::new(mirror.clone(), client, None);
        sync.pull().unwrap();

        write(&remote.join("main.tex"), "v2");
        let shim = shims.join(tool);
        let script = if tool == "stat" {
            "#!/bin/sh\ncase \" $* \" in *main.tex*) echo 'stat: I/O error' >&2; exit 1 ;; esac\nexec /usr/bin/stat \"$@\"\n"
        } else {
            "#!/bin/sh\nexit 1\n"
        };
        write_test_executable(&shim, script, 0o700);
        assert!(sync.pull().is_err(), "failing {tool} must fail pull");
        assert_eq!(read(&mirror.root().join("main.tex")).as_deref(), Some("v1"));
        std::fs::remove_file(&shim).unwrap();
        let retry = sync.pull().unwrap();
        assert_eq!(retry.downloaded, ["main.tex"]);
        assert_eq!(read(&mirror.root().join("main.tex")).as_deref(), Some("v2"));
    }
}

/// R14L-16: Save As validation, symlink traversal refusal in push_paths,
/// reporting excluded paths, and catching drifted device bytes when local
/// matches manifest.
#[cfg(unix)]
#[test]
fn r14l_16_save_as_validation_and_push_paths_verification() {
    let directory = TempDir::new("r14l-16-save-as");
    let remote = directory.join("remote");
    let outside = directory.join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    write(&remote.join("other.tex"), "v1");
    let client = local_shell_client(&directory);
    let mirror = RemoteMirror::prepare(
        RemoteProject::new(client.connection.clone(), remote.to_str().unwrap()),
        &directory.join("store"),
    )
    .unwrap();
    let sync = RemoteSync::new(mirror.clone(), client, None);
    sync.pull().unwrap();

    // validate_save_as rejects excluded, unsafe, dirs, symlinks, and oversized destinations.
    std::fs::create_dir_all(mirror.root().join("dir")).unwrap();
    std::os::unix::fs::symlink(&outside, mirror.root().join("link")).unwrap();
    for bad in ["../new.tex", "venv/new.tex", ".git/config", "dir", "link", "link/new.tex", "bad\nname.tex"] {
        assert!(sync.validate_save_as(bad, 10).is_err(), "{bad}");
    }
    assert!(sync.validate_save_as("large.tex", RemoteSyncRules::MAXIMUM_FILE_SIZE).is_err());
    sync.validate_save_as("dir/new.tex", 10).unwrap();

    // push_paths reports excluded paths in report.failed instead of silent default report.
    write(&mirror.root().join("venv/new.tex"), "saved in venv");
    let venv_report = sync.push_paths(&["venv/new.tex".into()]).unwrap();
    assert!(venv_report.failed.contains(&"venv/new.tex".to_string()), "{venv_report:?}");
    assert!(venv_report.is_partial());

    // push_paths fails when contained_url rejects symlink traversal while raw path exists.
    write(&mirror.root().join("link/new.tex"), "via symlink");
    assert!(sync.push_paths(&["link/new.tex".into()]).is_err());

    // push_paths verifies unchanged-vs-manifest files and detects remote drift.
    write(&remote.join("other.tex"), "v2-device-edit");
    write(&mirror.root().join("other.tex"), "v1");
    assert!(sync.push_paths(&["other.tex".into()]).is_err());

    // verify_saved_as surfaces conflicts (status 2) and verifies device bytes.
    write(&mirror.root().join("other.tex"), "local-edit");
    let conflict = sync.push_paths(&["other.tex".into()]).unwrap();
    assert!(conflict.conflicts.contains(&"other.tex".to_string()));
    let err = sync.verify_saved_as("other.tex", b"local-edit", &conflict).unwrap_err();
    assert!(matches!(err, remote_core::SshError::Remote { status: 2, .. }), "{err:?}");

    write(&mirror.root().join("new.tex"), "copy");
    let report = sync.push_paths(&["new.tex".into()]).unwrap();
    sync.verify_saved_as("new.tex", b"copy", &report).unwrap();
    write(&remote.join("new.tex"), "drifted");
    assert!(sync.verify_saved_as("new.tex", b"copy", &report).is_err());
}

/// R14L-17 & R14L-26: duplicate_entry preserves replaced_outputs rollback
/// protection, and multi-stage RemoteBuildExecutor preserves Stage 0's
/// pre-build baseline across later stages.
#[cfg(unix)]
#[test]
fn r14l_17_and_26_duplicate_and_multistage_preserve_pdf_rollback_protection() {
    use build_core::{
        BuildID, BuildProcessCommand, BuildProcessExecuting, BuildProcessRequest,
        EnvironmentPolicy, LoginShellCommandPlan, ShellAuthority, ShellAuthoritySource,
        WorkingDirectoryPolicy,
    };
    use std::sync::Arc;

    let directory = TempDir::new("r14l-17-26-rollback");
    let remote = directory.join("remote");
    write(&remote.join("main.pdf"), "%PDF-preexisting-H1");
    let client = local_shell_client(&directory);
    let mirror = RemoteMirror::prepare(
        RemoteProject::new(client.connection.clone(), remote.to_str().unwrap()),
        &directory.join("store"),
    )
    .unwrap();
    let sync = Arc::new(RemoteSync::new(mirror.clone(), client, None));
    sync.pull().unwrap();

    let executor = RemoteBuildExecutor::new(sync.clone());
    executor.set_outputs(vec!["main.pdf".into()], Some("main.pdf".into()));
    let run_stage = |build_id: &str, stage_index: usize, cmd: &str| {
        let req = BuildProcessRequest {
            build_id: BuildID { raw_value: build_id.into() },
            stage_index,
            command: BuildProcessCommand::LoginShell(
                LoginShellCommandPlan::new(
                    "/bin/sh",
                    cmd,
                    WorkingDirectoryPolicy::ProjectRoot,
                    EnvironmentPolicy::Inherit { overrides: HashMap::new() },
                    ShellAuthority {
                        source: ShellAuthoritySource::BuiltIn,
                        approved_by_user: true,
                        disclosure: String::new(),
                    },
                )
                .unwrap(),
            ),
            project_root: mirror.root(),
            source_directory: mirror.root(),
        };
        executor.execute(&req, &mut |_| {}).unwrap()
    };

    // Multi-stage build: Stage 0 writes H2, Stage 1 fails writing H3.
    assert_eq!(run_stage("b1", 0, "printf '%s' '%PDF-stage0-H2' > main.pdf; exit 0").exit_code, 0);
    assert_eq!(run_stage("b1", 1, "printf '%s' '%PDF-stage1-H3' > main.pdf; exit 1").exit_code, 1);
    // BuildOrchestrator restores H1 locally: push() must NOT overwrite device H3 with H1.
    write(&mirror.root().join("main.pdf"), "%PDF-preexisting-H1");
    assert!(sync.push().unwrap().uploaded.is_empty());
    assert_eq!(read(&remote.join("main.pdf")).as_deref(), Some("%PDF-stage1-H3"));

    // Duplicating the rolled-back PDF copies replaced_outputs and persists it.
    sync.duplicate_entry("main.pdf", "main copy.pdf").unwrap();
    assert_eq!(read(&remote.join("main copy.pdf")).as_deref(), Some("%PDF-stage1-H3"));
    assert_eq!(read(&mirror.root().join("main copy.pdf")).as_deref(), Some("%PDF-preexisting-H1"));
    assert!(sync.push().unwrap().uploaded.is_empty());
    assert_eq!(read(&remote.join("main copy.pdf")).as_deref(), Some("%PDF-stage1-H3"));

    // Survives relaunch as well.
    let reloaded = RemoteSync::new(mirror.clone(), local_shell_client(&directory), None);
    assert!(reloaded.push().unwrap().uploaded.is_empty());
    assert_eq!(read(&remote.join("main copy.pdf")).as_deref(), Some("%PDF-stage1-H3"));
}

/// R14L-18: create_file and duplicate_entry fail with AlreadyExists instead of
/// clobbering files created concurrently while SSH is in flight.
#[cfg(unix)]
#[test]
fn r14l_18_create_file_and_duplicate_do_not_clobber_concurrent_local_files() {
    use std::sync::Arc;
    struct ConcurrentCreator(PathBuf, &'static str);
    impl MirrorWriteGate for ConcurrentCreator {
        fn begin_sync_commit(&self) {
            write(&self.0, self.1);
        }
        fn end_sync_commit(&self) {}
    }

    // create_file
    {
        let directory = TempDir::new("r14l-18-create");
        let remote = directory.join("remote");
        std::fs::create_dir_all(&remote).unwrap();
        let client = local_shell_client(&directory);
        let mirror = RemoteMirror::prepare(
            RemoteProject::new(client.connection.clone(), remote.to_str().unwrap()),
            &directory.join("store"),
        )
        .unwrap();
        let target = mirror.root().join("new.tex");
        let sync = RemoteSync::new(
            mirror,
            client,
            Some(Arc::new(ConcurrentCreator(target.clone(), "IMPORTANT DRAFT"))),
        );
        assert!(sync.create_file("new.tex").is_err());
        assert_eq!(read(&target).as_deref(), Some("IMPORTANT DRAFT"));
    }

    // duplicate_entry
    {
        let directory = TempDir::new("r14l-18-dup");
        let remote = directory.join("remote");
        write(&remote.join("a.tex"), "original");
        let client = local_shell_client(&directory);
        let mirror = RemoteMirror::prepare(
            RemoteProject::new(client.connection.clone(), remote.to_str().unwrap()),
            &directory.join("store"),
        )
        .unwrap();
        let target = mirror.root().join("a copy.tex");
        let sync = RemoteSync::new(mirror.clone(), client.clone(), None);
        sync.pull().unwrap();
        let sync_gated = RemoteSync::new(
            mirror,
            client,
            Some(Arc::new(ConcurrentCreator(target.clone(), "IMPORTANT CONCURRENT COPY"))),
        );
        assert!(sync_gated.duplicate_entry("a.tex", "a copy.tex").is_err());
        assert_eq!(read(&target).as_deref(), Some("IMPORTANT CONCURRENT COPY"));
    }
}

/// R14L-19 & R14L-24: leading-dash folders work for trash/replace, unreadable
/// remote subdirs refuse trash instead of masking find errors, device-present
/// symlinks and >=50MB files can be trashed, and 0555 local subdirs fail
/// before SSH trash so the mirror is never left half-deleted.
#[cfg(unix)]
#[test]
fn r14l_19_and_24_dash_folders_unreadable_subdirs_and_unmanifested_trash() {
    use std::os::unix::fs::PermissionsExt;

    // 1. Leading-dash folder trash & move-replace.
    {
        let directory = TempDir::new("r14l-19-dash");
        let remote = directory.join("remote");
        let trash = directory.join("xdg");
        std::fs::create_dir_all(&trash).unwrap();
        write(&remote.join("-drafts/main.tex"), "v1");
        write(&remote.join("-drafts/other.tex"), "v2");
        write(&remote.join("src.tex"), "incoming");
        let client = local_shell_client_with_trash(&directory, &trash);
        let mirror = RemoteMirror::prepare(
            RemoteProject::new(client.connection.clone(), remote.to_str().unwrap()),
            &directory.join("store"),
        )
        .unwrap();
        let sync = RemoteSync::new(mirror.clone(), client, None);
        sync.pull().unwrap();

        sync.trash_entry("-drafts/other.tex", &no_local_trash).unwrap();
        assert!(!remote.join("-drafts/other.tex").exists());
        assert!(trash.join("Trash/files/other.tex").is_file());

        sync.move_entry("src.tex", "-drafts/main.tex", Some(&no_local_trash)).unwrap();
        assert_eq!(read(&remote.join("-drafts/main.tex")).as_deref(), Some("incoming"));
        assert_eq!(read(&mirror.root().join("-drafts/main.tex")).as_deref(), Some("incoming"));
        assert!(trash.join("Trash/files/main.tex").is_file());
    }

    // 2. Unreadable remote subdir inside folder being trashed must fail (exit 18).
    {
        let directory = TempDir::new("r14l-19-unreadable-remote");
        let remote = directory.join("remote");
        let trash = directory.join("xdg");
        std::fs::create_dir_all(&trash).unwrap();
        write(&remote.join("drafts/synced.tex"), "synced");
        let client = local_shell_client_with_trash(&directory, &trash);
        let mirror = RemoteMirror::prepare(
            RemoteProject::new(client.connection.clone(), remote.to_str().unwrap()),
            &directory.join("store"),
        )
        .unwrap();
        let sync = RemoteSync::new(mirror, client, None);
        sync.pull().unwrap();

        write(&remote.join("drafts/private/unsynced.tex"), "REMOTE ONLY");
        let priv_dir = remote.join("drafts/private");
        std::fs::set_permissions(&priv_dir, std::fs::Permissions::from_mode(0o000)).unwrap();
        let is_root = std::fs::read_dir(&priv_dir).is_ok();
        let res = sync.trash_entry("drafts", &no_local_trash);
        let _ = std::fs::set_permissions(&priv_dir, std::fs::Permissions::from_mode(0o755));
        if !is_root {
            assert!(res.is_err(), "chmod 000 remote subdir must block trash");
            assert!(remote.join("drafts/private/unsynced.tex").is_file());
        }
    }

    // 3. Device-present symlink and >=50 MB file can be trashed explicitly.
    {
        let directory = TempDir::new("r14l-24-unmanifested");
        let remote = directory.join("remote");
        let trash = directory.join("xdg");
        let local_bin = directory.join("local-trash");
        std::fs::create_dir_all(&trash).unwrap();
        write(&remote.join("target.tex"), "t");
        std::os::unix::fs::symlink("target.tex", remote.join("link.tex")).unwrap();
        write(&remote.join("huge.bin"), "");
        std::fs::File::options()
            .write(true)
            .open(remote.join("huge.bin"))
            .unwrap()
            .set_len(RemoteSyncRules::MAXIMUM_FILE_SIZE)
            .unwrap();
        let client = local_shell_client_with_trash(&directory, &trash);
        let mirror = RemoteMirror::prepare(
            RemoteProject::new(client.connection.clone(), remote.to_str().unwrap()),
            &directory.join("store"),
        )
        .unwrap();
        let sync = RemoteSync::new(mirror.clone(), client, None);
        sync.pull().unwrap();

        // Both sides have symlink and oversized file.
        std::os::unix::fs::symlink("target.tex", mirror.root().join("link.tex")).unwrap();
        write(&mirror.root().join("huge.bin"), "");
        std::fs::File::options()
            .write(true)
            .open(mirror.root().join("huge.bin"))
            .unwrap()
            .set_len(RemoteSyncRules::MAXIMUM_FILE_SIZE)
            .unwrap();

        let taken = Mutex::new(Vec::new());
        sync.trash_entry("link.tex", &|urls| trash_into(&local_bin, &taken, urls)).unwrap();
        assert!(std::fs::symlink_metadata(remote.join("link.tex")).is_err());
        assert!(std::fs::symlink_metadata(mirror.root().join("link.tex")).is_err());

        sync.trash_entry("huge.bin", &|urls| trash_into(&local_bin, &taken, urls)).unwrap();
        assert!(!remote.join("huge.bin").exists());
        assert!(!mirror.root().join("huge.bin").exists());

        // Still refuses trashing an unsynced < 50 MB collaborator file on the device.
        write(&remote.join("collab.tex"), "unsynced collaborator work");
        assert!(sync.trash_entry("collab.tex", &no_local_trash).is_err());
        assert_eq!(read(&remote.join("collab.tex")).as_deref(), Some("unsynced collaborator work"));
    }

    // 4. 0555 local subdir fails displacement_baseline BEFORE SSH runs so remote and mirror stay intact.
    {
        let directory = TempDir::new("r14l-24-ro-subdir");
        let remote = directory.join("remote");
        let trash = directory.join("xdg");
        std::fs::create_dir_all(&trash).unwrap();
        write(&remote.join("drafts/a.tex"), "a");
        write(&remote.join("drafts/ro/b.tex"), "b");
        let client = local_shell_client_with_trash(&directory, &trash);
        let mirror = RemoteMirror::prepare(
            RemoteProject::new(client.connection.clone(), remote.to_str().unwrap()),
            &directory.join("store"),
        )
        .unwrap();
        let sync = RemoteSync::new(mirror.clone(), client, None);
        sync.pull().unwrap();

        let ro = mirror.root().join("drafts/ro");
        std::fs::set_permissions(&ro, std::fs::Permissions::from_mode(0o555)).unwrap();
        let is_root = std::fs::write(ro.join(".probe"), "").is_ok();
        let _ = std::fs::remove_file(ro.join(".probe"));
        let res = sync.trash_entry("drafts", &no_local_trash);
        let _ = std::fs::set_permissions(&ro, std::fs::Permissions::from_mode(0o755));
        if !is_root {
            assert!(res.is_err());
            assert!(remote.join("drafts/a.tex").is_file(), "remote must stay intact");
            assert!(mirror.root().join("drafts/a.tex").is_file(), "mirror must not be half-deleted");
            assert!(mirror.root().join("drafts/ro/b.tex").is_file());
        }
    }
}

/// R14L-20: resolve("Take Remote") drops local_cache before re-hashing and
/// re-verifies local_unhashable so same-mtime edits and arriving symlinks are
/// not overwritten.
#[cfg(unix)]
#[test]
fn r14l_20_resolve_take_remote_rehashes_and_checks_unhashable() {
    use std::sync::Arc;
    use std::time::{Duration, SystemTime};

    // 1. Concurrent same-size same-mtime edit during download must abort resolve.
    {
        struct SameMtimeEdit {
            path: PathBuf,
            mtime: SystemTime,
        }
        impl MirrorWriteGate for SameMtimeEdit {
            fn begin_sync_commit(&self) {
                write(&self.path, "EDIT!");
                std::fs::File::options()
                    .write(true)
                    .open(&self.path)
                    .unwrap()
                    .set_modified(self.mtime)
                    .unwrap();
            }
            fn end_sync_commit(&self) {}
        }
        let directory = TempDir::new("r14l-20-cache");
        let remote = directory.join("remote");
        write(&remote.join("main.tex"), "base1");
        let client = local_shell_client(&directory);
        let mirror = RemoteMirror::prepare(
            RemoteProject::new(client.connection.clone(), remote.to_str().unwrap()),
            &directory.join("store"),
        )
        .unwrap();
        let file = mirror.root().join("main.tex");
        let old_time = SystemTime::now() - Duration::from_secs(10);
        let sync = RemoteSync::new(mirror.clone(), client.clone(), None);
        sync.pull().unwrap();
        write(&remote.join("main.tex"), "devc1");
        write(&file, "locl1");
        std::fs::File::options().write(true).open(&file).unwrap().set_modified(old_time).unwrap();

        let sync2 = RemoteSync::new(
            mirror,
            client,
            Some(Arc::new(SameMtimeEdit { path: file.clone(), mtime: old_time })),
        );
        assert!(sync2.resolve("main.tex", false).is_err());
        assert_eq!(read(&file).as_deref(), Some("EDIT!"));
    }

    // 2. Arriving symlink when mine == None must abort resolve.
    {
        struct ArrivingSymlink(PathBuf);
        impl MirrorWriteGate for ArrivingSymlink {
            fn begin_sync_commit(&self) {
                let _ = std::os::unix::fs::symlink("/nonexistent/user-link", &self.0);
            }
            fn end_sync_commit(&self) {}
        }
        let directory = TempDir::new("r14l-20-symlink");
        let remote = directory.join("remote");
        write(&remote.join("main.tex"), "remote-v2");
        let client = local_shell_client(&directory);
        let mirror = RemoteMirror::prepare(
            RemoteProject::new(client.connection.clone(), remote.to_str().unwrap()),
            &directory.join("store"),
        )
        .unwrap();
        let file = mirror.root().join("main.tex");
        let sync = RemoteSync::new(
            mirror,
            client,
            Some(Arc::new(ArrivingSymlink(file.clone()))),
        );
        assert!(sync.resolve("main.tex", false).is_err());
        assert!(std::fs::symlink_metadata(&file).unwrap().file_type().is_symlink());
    }
}

/// R14W-15: a local regular file blocking a non-empty remote directory records
/// a per-file failure, continues syncing remaining files, and saves manifest.json.
#[cfg(unix)]
#[test]
fn r14w_15_blocking_local_file_does_not_abort_pull_or_drop_manifest() {
    let directory = TempDir::new("r14w-15-blocking-file");
    let remote = directory.join("remote");
    write(&remote.join("a_first.tex"), "first");
    write(&remote.join("notes/a.tex"), "nested");
    write(&remote.join("z_last.tex"), "last");
    let client = local_shell_client(&directory);
    let mirror = RemoteMirror::prepare(
        RemoteProject::new(client.connection.clone(), remote.to_str().unwrap()),
        &directory.join("store"),
    )
    .unwrap();
    write(&mirror.root().join("notes"), "local file");
    let sync = RemoteSync::new(mirror.clone(), client, None);
    let report = sync.pull().unwrap();
    assert!(report.downloaded.contains(&"a_first.tex".to_string()), "{report:?}");
    assert!(report.downloaded.contains(&"z_last.tex".to_string()), "{report:?}");
    assert!(report.failed.contains(&"notes/a.tex".to_string()), "{report:?}");
    assert!(mirror.manifest_path().exists(), "manifest.json must be saved");
    assert_eq!(read(&mirror.root().join("notes")).as_deref(), Some("local file"));

    // Symlink redirection aborts pull with a containment error, yet persists
    // manifest.json for earlier applied downloads before returning Err.
    let outside = directory.join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    write(&remote.join("a_new.tex"), "applied first");
    write(&remote.join("link/b.tex"), "redirected");
    std::os::unix::fs::symlink(&outside, mirror.root().join("link")).unwrap();
    let err = sync.pull().unwrap_err();
    assert!(err.to_string().contains("not inside the project folder"), "{err}");
    let saved_manifest: HashMap<String, String> =
        serde_json::from_slice(&std::fs::read(mirror.manifest_path()).unwrap()).unwrap();
    assert!(saved_manifest.contains_key("a_new.tex"), "already-applied download must be persisted in manifest.json");
}

/// R14W-04: pull() deletes a removed file even when hard-linked to a surviving
/// sibling in the same folder (nlink > 1 must not trigger case-rename).
#[cfg(unix)]
#[test]
fn r14w_04_hard_linked_sibling_is_not_treated_as_case_rename() {
    let directory = TempDir::new("r14w-04-hardlink");
    let remote = directory.join("remote");
    write(&remote.join("a.tex"), "shared");
    write(&remote.join("b.tex"), "shared");
    let client = local_shell_client(&directory);
    let mirror = RemoteMirror::prepare(
        RemoteProject::new(client.connection.clone(), remote.to_str().unwrap()),
        &directory.join("store"),
    )
    .unwrap();
    let sync = RemoteSync::new(mirror.clone(), client, None);
    sync.pull().unwrap();
    // Replace mirror/b.tex with a hard link to mirror/a.tex (same inode, nlink=2).
    std::fs::remove_file(mirror.root().join("b.tex")).unwrap();
    std::fs::hard_link(mirror.root().join("a.tex"), mirror.root().join("b.tex")).unwrap();
    std::fs::remove_file(remote.join("a.tex")).unwrap();
    let report = sync.pull().unwrap();
    assert_eq!(report.deleted, ["a.tex"]);
    assert!(!mirror.root().join("a.tex").exists());
    assert_eq!(read(&mirror.root().join("b.tex")).as_deref(), Some("shared"));
}

/// R15L-07: SSH Clean allows `.pitex-live/<stem>/` (exact one-level folder)
/// while keeping `.git/`, bare `.pitex-live/`, deeper subpaths, and symlink
/// ancestry blocked.
#[cfg(unix)]
#[test]
fn r15l_07_remote_clean_removes_live_stem_dir_and_blocks_protected_paths() {
    let directory = TempDir::new("r15l-07-clean-live");
    let remote = directory.join("remote");
    write(&remote.join("main.tex"), "doc");
    write(&remote.join(".pitex-live/main/main.aux"), "aux");
    write(&remote.join(".pitex-live/other/other.aux"), "keep");
    write(&remote.join(".git/HEAD"), "ref: refs/heads/main\n");
    let client = local_shell_client(&directory);
    let mirror = RemoteMirror::prepare(
        RemoteProject::new(client.connection.clone(), remote.to_str().unwrap()),
        &directory.join("store"),
    )
    .unwrap();
    let sync = RemoteSync::new(mirror, client, None);

    sync.remove_build_outputs(&[
        ".pitex-live/main/".to_string(),
        ".pitex-live/".to_string(),
        ".pitex-live/other/sub/".to_string(),
        ".git/".to_string(),
    ])
    .unwrap();

    assert!(!remote.join(".pitex-live/main").exists(), ".pitex-live/<stem>/ must be cleaned");
    assert!(remote.join(".pitex-live/other/other.aux").exists(), "sibling live dir must stay");
    assert!(remote.join(".git/HEAD").exists(), ".git must stay blocked");
}

/// R15L-19: fetch() rejects unreadable existing outputs (`tar` exit 2) while
/// still skipping genuinely absent optional outputs (`absent.aux`).
#[cfg(unix)]
#[test]
fn r15l_19_fetch_rejects_unreadable_output_but_skips_absent_output() {
    use std::os::unix::fs::PermissionsExt;

    let directory = TempDir::new("r15l-19-fetch-tar");
    let remote = directory.join("remote");
    write(&remote.join("main.tex"), "doc");
    write(&remote.join("main.pdf"), "%PDF-1.7");
    write(&remote.join("main.synctex.gz"), "synctex");
    let synctex = remote.join("main.synctex.gz");
    std::fs::set_permissions(&synctex, std::fs::Permissions::from_mode(0o000)).unwrap();
    struct Restore(PathBuf);
    impl Drop for Restore {
        fn drop(&mut self) {
            let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o644));
        }
    }
    let _restore = Restore(synctex.clone());
    if std::fs::File::open(&synctex).is_ok() {
        return; // Running as root; chmod 000 is still readable.
    }

    let client = local_shell_client(&directory);
    let mirror = RemoteMirror::prepare(
        RemoteProject::new(client.connection.clone(), remote.to_str().unwrap()),
        &directory.join("store"),
    )
    .unwrap();
    let sync = RemoteSync::new(mirror, client, None);

    // Unreadable existing output must fail fetch() rather than silently dropping it.
    let err = sync
        .fetch(&["main.pdf".to_string(), "main.synctex.gz".to_string()])
        .unwrap_err();
    assert!(!err.to_string().is_empty(), "{err}");

    // Genuinely absent optional output is still skipped cleanly.
    let (fetched, _) = sync
        .fetch(&["main.pdf".to_string(), "absent.aux".to_string()])
        .unwrap();
    assert_eq!(fetched, ["main.pdf"]);
}

/// R16W-02: BSD tar exits 1 for an absent file where GNU tar exits 2. An
/// absent optional output never reaches `tar`, so neither can fail a build,
/// while an error of a present file still does.
#[cfg(unix)]
#[test]
fn r16w_02_fetch_skips_absent_outputs_whatever_tar_the_device_has() {
    let directory = TempDir::new("r16w-02-bsd-tar");
    let remote = directory.join("remote");
    write(&remote.join("paper/main.pdf"), "%PDF-1.7");
    write(&remote.join("paper/a b.log"), "log");
    let bin = directory.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let real = ["/usr/bin/tar", "/bin/tar"].into_iter().find(|p| Path::new(p).exists()).unwrap();
    write_test_executable(
        &bin.join("tar"),
        &format!("#!/bin/sh\n{real} \"$@\"; s=$?; [ $s = 2 ] && exit 1; [ -e \"${{0%/*}}/torn\" ] && exit 1; exit $s\n"),
        0o700,
    );
    let executable = directory.join("ssh-bsd");
    write_test_executable(
        &executable,
        &format!(
            "#!/bin/sh\nPATH={}:$PATH; export PATH\nfor argument do command=$argument; done\nexec /bin/sh -c \"exec $command\"\n",
            SshClient::quote(bin.to_str().unwrap())
        ),
        0o700,
    );
    let mut client = local_shell_client(&directory);
    client.ssh_executable = executable;
    let mirror = RemoteMirror::prepare(
        RemoteProject::new(client.connection.clone(), remote.to_str().unwrap()),
        &directory.join("store"),
    )
    .unwrap();
    let sync = RemoteSync::new(mirror, client, None);
    let names = |list: &[&str]| list.iter().map(|s| s.to_string()).collect::<Vec<_>>();

    let (mut fetched, _) = sync.fetch(&names(&["paper/main.pdf", "paper/main.idx", "paper/a b.log"])).unwrap();
    fetched.sort();
    assert_eq!(fetched, ["paper/a b.log", "paper/main.pdf"]);
    assert!(sync.fetch(&names(&["paper/main.idx"])).unwrap().0.is_empty(), "nothing to fetch is no error");
    // A file that changes while tar reads it: exit 1 stays an error.
    write(&bin.join("torn"), "");
    sync.fetch(&names(&["paper/main.pdf", "paper/main.idx"])).unwrap_err();
}

/// R15L-25: an unmanifested unreadable remote file is reported in
/// `report.failed` without failing the whole pull.
#[cfg(unix)]
#[test]
fn r15l_25_unmanifested_unreadable_remote_file_reported_in_failed() {
    use std::os::unix::fs::PermissionsExt;

    let directory = TempDir::new("r15l-25-unreadable-new");
    let remote = directory.join("remote");
    write(&remote.join("main.tex"), "doc");
    write(&remote.join("chapters/secret.tex"), "secret");
    let secret = remote.join("chapters/secret.tex");
    std::fs::set_permissions(&secret, std::fs::Permissions::from_mode(0o000)).unwrap();
    struct Restore(PathBuf);
    impl Drop for Restore {
        fn drop(&mut self) {
            let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o644));
        }
    }
    let _restore = Restore(secret.clone());
    if std::fs::File::open(&secret).is_ok() {
        return;
    }

    let client = local_shell_client(&directory);
    let mirror = RemoteMirror::prepare(
        RemoteProject::new(client.connection.clone(), remote.to_str().unwrap()),
        &directory.join("store"),
    )
    .unwrap();
    let sync = RemoteSync::new(mirror, client, None);

    let report = sync.pull().unwrap();
    assert!(report.downloaded.contains(&"main.tex".to_string()), "{report:?}");
    assert!(
        report.failed.contains(&"chapters/secret.tex".to_string()),
        "new unreadable remote file must be reported as failed, not silently Synced: {report:?}"
    );
    assert!(report.is_partial());
}

/// R15L-26: moving a file out of a read-only (0555) remote directory must fail
/// and clean up the hard-linked destination instead of turning Move into Copy.
#[cfg(unix)]
#[test]
fn r15l_26_move_out_of_readonly_remote_dir_fails_and_cleans_up_link() {
    use std::os::unix::fs::PermissionsExt;

    let directory = TempDir::new("r15l-26-ro-move");
    let remote = directory.join("remote");
    write(&remote.join("ro/a.tex"), "content");
    let ro_dir = remote.join("ro");
    let client = local_shell_client(&directory);
    let mirror = RemoteMirror::prepare(
        RemoteProject::new(client.connection.clone(), remote.to_str().unwrap()),
        &directory.join("store"),
    )
    .unwrap();
    let sync = RemoteSync::new(mirror.clone(), client, None);
    sync.pull().unwrap();

    std::fs::set_permissions(&ro_dir, std::fs::Permissions::from_mode(0o555)).unwrap();
    struct Restore(PathBuf);
    impl Drop for Restore {
        fn drop(&mut self) {
            let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o755));
        }
    }
    let _restore = Restore(ro_dir.clone());
    // Root can unlink from 0555 dirs.
    if std::fs::write(ro_dir.join(".probe"), "x").is_ok() {
        let _ = std::fs::remove_file(ro_dir.join(".probe"));
        return;
    }

    let err = sync.move_entry("ro/a.tex", "dest.tex", None).unwrap_err();
    assert!(!err.to_string().is_empty());
    assert!(remote.join("ro/a.tex").exists(), "source must remain on remote");
    assert!(!remote.join("dest.tex").exists(), "hard-linked destination must be cleaned up");
}

/// Sync never lists a link or a file of 50 MB, so another sync cannot help a
/// folder that holds one: the refusal names it, and nothing moves.
#[cfg(unix)]
#[test]
fn a_folder_kept_by_an_unsynced_child_names_that_child() {
    let limit = remote_core::RemoteSyncRules::MAXIMUM_FILE_SIZE;
    for (tag, held) in [
        ("plain", None),
        ("link", Some("sub/refs.bib (a link)")),
        ("large", Some("video.mp4 (50 MB or larger)")),
        ("unreadable", Some("sub/secret.tex (the SSH user can't read it)")),
        ("tab", Some("x\u{FFFD}y.tex (its name has a control character)")),
        ("newline", Some("x\u{FFFD}y.tex (its name has a control character)")),
        ("bytes", Some("x\u{FFFD}.tex (its name is not valid UTF-8)")),
        ("new", None),
    ] {
        let directory = TempDir::new(&format!("unsynced-{tag}"));
        let (remote, trash) = (directory.join("remote"), directory.join("xdg"));
        std::fs::create_dir_all(&trash).unwrap();
        for (path, text) in [("figs/a.tex", "a"), ("figs/sub/b.tex", "b"), ("src.tex", "source"), ("shared.bib", "s")] {
            write(&remote.join(path), text);
        }
        match tag {
            "link" => std::os::unix::fs::symlink("../../shared.bib", remote.join("figs/sub/refs.bib")).unwrap(),
            "large" => std::fs::File::create(remote.join("figs/video.mp4")).unwrap().set_len(limit).unwrap(),
            "unreadable" => {
                use std::os::unix::fs::PermissionsExt;
                let secret = remote.join("figs/sub/secret.tex");
                write(&secret, "secret");
                std::fs::set_permissions(&secret, std::fs::Permissions::from_mode(0o000)).unwrap();
                if std::fs::read(&secret).is_ok() {
                    continue; // root reads everything
                }
            }
            "tab" => write(&remote.join("figs/x\ty.tex"), "x"),
            "newline" => write(&remote.join("figs/x\ny.tex"), "x"),
            "bytes" => {
                use std::os::unix::ffi::OsStrExt;
                if std::fs::write(remote.join("figs").join(std::ffi::OsStr::from_bytes(b"x\xff.tex")), "x").is_err() {
                    continue; // macOS holds no such name
                }
            }
            _ => {}
        }
        let client = local_shell_client_with_trash(&directory, &trash);
        let mirror = RemoteMirror::prepare(RemoteProject::new(client.connection.clone(), remote.to_str().unwrap()), &directory.join("store")).unwrap();
        let sync = RemoteSync::new(mirror.clone(), client, None);
        sync.pull().unwrap();
        if tag == "new" {
            // One byte under the limit: a file the next sync does bring.
            std::fs::File::create(remote.join("figs/late.dat")).unwrap().set_len(limit - 1).unwrap();
        }
        let before = walk(&remote);
        if tag == "plain" {
            sync.trash_entry("figs", &no_local_trash).unwrap();
            assert!(!remote.join("figs").exists() && !mirror.root().join("figs").exists());
            continue;
        }
        for refused in [
            sync.trash_entry("figs", &no_local_trash),
            sync.trash_replaced_entry("figs", &no_local_trash),
            sync.move_entry("src.tex", "figs", Some(&no_local_trash)),
        ] {
            let message = refused.unwrap_err().to_string();
            match held {
                Some(held) => assert!(message.contains(held) && !message.contains("Sync the project"), "{tag}: {message}"),
                None => assert!(message.contains("Sync the project"), "{tag}: {message}"),
            }
            assert_eq!(walk(&remote), before, "{tag}");
            assert_eq!(read(&mirror.root().join("figs/a.tex")).as_deref(), Some("a"));
        }
        assert!(!trash.join("Trash/files").exists());
        assert!(sync.take_trashed_places().is_empty());
    }
}

/// The device's Trash records the temporary folder the verified entry was
/// moved to, so the user is told once where a restored entry belongs.
#[cfg(unix)]
#[test]
fn a_trashed_device_entry_reports_where_it_belongs() {
    let directory = TempDir::new("restore-notice");
    let (remote, trash) = (directory.join("remote"), directory.join("xdg"));
    std::fs::create_dir_all(&trash).unwrap();
    for (path, text) in [("chapters/intro.tex", "intro"), ("chapters/b.tex", "b"), ("src.tex", "source"), ("c.tex", "c"), ("c1/intro.tex", "1"), ("c2/intro.tex", "2"), ("c3/intro.tex", "3")] {
        write(&remote.join(path), text);
    }
    let client = local_shell_client_with_trash(&directory, &trash);
    let mirror = RemoteMirror::prepare(RemoteProject::new(client.connection.clone(), remote.to_str().unwrap()), &directory.join("store")).unwrap();
    let sync = RemoteSync::new(mirror, client, None);
    sync.pull().unwrap();

    sync.trash_entry("chapters/intro.tex", &no_local_trash).unwrap();
    assert_eq!(read(&trash.join("Trash/files/intro.tex")).as_deref(), Some("intro"));
    if let Some(record) = read(&trash.join("Trash/info/intro.tex.trashinfo")) {
        assert!(!record.contains("/chapters/intro.tex"), "the Trash records the place itself, drop the notice: {record}");
    }
    let place = |path: &str| remote.join(path).to_str().unwrap().to_string();
    assert_eq!(sync.take_trashed_places(), [place("chapters/intro.tex")]);
    assert!(sync.take_trashed_places().is_empty());

    // A replaced entry and the ones after it: every one is named.
    sync.move_entry("src.tex", "chapters/b.tex", Some(&no_local_trash)).unwrap();
    for name in ["c1", "c2", "c3"] {
        sync.trash_entry(&format!("{name}/intro.tex"), &no_local_trash).unwrap();
    }
    assert_eq!(read(&remote.join("chapters/b.tex")).as_deref(), Some("source"));
    // A concurrent edit is refused and put back, so there is nothing to restore.
    write(&remote.join("c.tex"), "edited on the device");
    assert!(sync.trash_entry("c.tex", &no_local_trash).is_err());
    assert_eq!(read(&remote.join("c.tex")).as_deref(), Some("edited on the device"));
    assert_eq!(sync.take_trashed_places(), ["chapters/b.tex", "c1/intro.tex", "c2/intro.tex", "c3/intro.tex"].map(place));
    // Moving to a free name trashes nothing.
    sync.pull().unwrap();
    sync.move_entry("c.tex", "d.tex", Some(&no_local_trash)).unwrap();
    assert!(sync.take_trashed_places().is_empty());
}

/// A folder that ignores letter case: `PITEX_TEST_CASEFOLD_DIR` or a
/// temporary folder that does.
#[cfg(unix)]
fn casefold_dir(directory: &TempDir) -> Option<TempDir> {
    let set = std::env::var_os("PITEX_TEST_CASEFOLD_DIR").map(PathBuf::from);
    let folder = TempDir(set.clone().unwrap_or_else(|| directory.0.clone()).join(uuid_like()));
    std::fs::create_dir_all(&folder.0).unwrap();
    if is_case_insensitive(&folder.0) {
        return Some(folder);
    }
    assert!(set.is_none(), "PITEX_TEST_CASEFOLD_DIR is not case-insensitive");
    eprintln!("skipped: the temporary folder is case-sensitive; set PITEX_TEST_CASEFOLD_DIR");
    None
}

/// A local-shell client whose device finds the tools put into the returned
/// folder first.
#[cfg(unix)]
fn client_with_tools(directory: &TempDir) -> (SshClient, PathBuf) {
    let tools = directory.join("tools");
    std::fs::create_dir_all(&tools).unwrap();
    let executable = directory.join("ssh-tools");
    write_test_executable(
        &executable,
        &format!(
            "#!/bin/sh\nfor argument do command=$argument; done\nPATH={}:$PATH exec /bin/sh -c \"exec $command\"\n",
            SshClient::quote(tools.to_str().unwrap())
        ),
        0o700,
    );
    let mut client = SshClient::new(SshConnection::new("lab", "lab", None, None, None));
    client.ssh_executable = executable;
    client.control_directory = None;
    (transport(client), tools)
}

#[cfg(unix)]
fn names_in(folder: &Path) -> Vec<String> {
    let mut names: Vec<String> =
        std::fs::read_dir(folder).unwrap().map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned()).collect();
    names.sort();
    names
}

/// A device that ignores letter case finds a file under its new name too:
/// the rename still goes through, and a failure puts the file back.
#[cfg(unix)]
#[test]
fn case_only_rename_works_on_a_device_that_ignores_letter_case() {
    let directory = TempDir::new("case-device");
    let Some(remote) = casefold_dir(&directory) else { return };
    write(&remote.join("main.tex"), "main");
    write(&remote.join("figs/plot.tex"), "plot");
    let (client, shims) = client_with_tools(&directory);
    let mirror = RemoteMirror::prepare(RemoteProject::new(client.connection.clone(), remote.path().to_str().unwrap()), &directory.join("store")).unwrap();
    let sync = RemoteSync::new(mirror.clone(), client, None);
    sync.pull().unwrap();

    sync.move_entry("main.tex", "Main.tex", None).unwrap();
    sync.move_entry("figs/plot.tex", "figs/Plot.tex", None).unwrap();
    sync.move_entry("figs", "Figs", None).unwrap();
    assert_eq!((names_in(remote.path()), names_in(&remote.join("Figs"))), (vec!["Figs".into(), "Main.tex".into()], vec!["Plot.tex".to_string()]));
    assert_eq!(read(&remote.join("Main.tex")).as_deref(), Some("main"));
    assert_eq!(read(&mirror.root().join("Main.tex")).as_deref(), Some("main"));
    let report = sync.pull().unwrap();
    assert!(!report.changed_locally() && !report.is_partial() && report.conflicts.is_empty(), "{report:?}");

    // The move to the new name fails: the file keeps its old one.
    write_test_executable(&shims.join("ln"), "#!/bin/sh\nexit 1\n", 0o700);
    write_test_executable(&shims.join("mv"), "#!/bin/sh\ncase $3 in ./MAIN.tex) exit 1 ;; esac\nexec /bin/mv \"$@\"\n", 0o700);
    assert!(sync.move_entry("Main.tex", "MAIN.tex", None).is_err());
    assert_eq!(names_in(remote.path()), ["Figs", "Main.tex"]);
    assert_eq!(read(&remote.join("Main.tex")).as_deref(), Some("main"));

    // Another program takes the name meanwhile: its file stays, and the
    // message says where the renamed one is.
    std::fs::remove_file(shims.join("ln")).unwrap();
    write_test_executable(
        &shims.join("mv"),
        "#!/bin/sh\n/bin/mv \"$@\" || exit\ncase $3 in ./.pitex-case-*) printf theirs > ./MAIN.tex ;; esac\n",
        0o700,
    );
    let message = sync.move_entry("Main.tex", "MAIN.tex", None).unwrap_err().to_string();
    assert_eq!(read(&remote.join("MAIN.tex")).as_deref(), Some("theirs"));
    let kept = message.split("Recover it at ").nth(1).unwrap_or_else(|| panic!("{message}")).trim().trim_end_matches('.');
    assert_eq!(read(&remote.join(kept)).as_deref(), Some("main"), "{message}");
    assert_eq!(read(&mirror.root().join("Main.tex")).as_deref(), Some("main"));
}

/// Two entries whose names differ only in letter case stay two entries,
/// also when they are hard links or links to one file.
#[cfg(unix)]
#[test]
fn a_case_only_rename_never_takes_the_name_of_a_twin() {
    for twin in ["file", "hard link", "link"] {
        let directory = TempDir::new("case-twin");
        let remote = directory.join("remote");
        write(&remote.join("main.tex"), "main");
        if is_case_insensitive(&remote) {
            return;
        }
        let client = local_shell_client(&directory);
        let mirror = RemoteMirror::prepare(RemoteProject::new(client.connection.clone(), remote.to_str().unwrap()), &directory.join("store")).unwrap();
        let sync = RemoteSync::new(mirror, client, None);
        sync.pull().unwrap();
        let other = remote.join("Main.tex");
        match twin {
            "file" => write(&other, "other"),
            "hard link" => std::fs::hard_link(remote.join("main.tex"), &other).unwrap(),
            _ => std::os::unix::fs::symlink("main.tex", &other).unwrap(),
        }
        let held = read(&other);
        let error = sync.move_entry("main.tex", "Main.tex", None).unwrap_err().to_string();
        assert!(error.contains("already exists"), "{twin}: {error}");
        assert_eq!(names_in(&remote), ["Main.tex", "main.tex"], "{twin}");
        assert_eq!((read(&remote.join("main.tex")).as_deref(), read(&other)), (Some("main"), held), "{twin}");
        std::fs::remove_file(&other).unwrap();
        sync.move_entry("main.tex", "Main.tex", None).unwrap();
        assert_eq!(names_in(&remote), ["Main.tex"]);
    }
}

/// In a mirror that ignores letter case `Plot.pdf` replaces the synced
/// `plot.pdf`: the old entry goes to the Trash under its own name, and the
/// new one arrives under the name asked for.
#[cfg(unix)]
#[test]
fn case_only_different_name_replaces_the_existing_entry() {
    let directory = TempDir::new("case-replace");
    let Some(folder) = casefold_dir(&directory) else { return };
    // The real tool picks another Trash for each mounted file system.
    let (client, tools) = client_with_tools(&directory);
    write_test_executable(&tools.join("gio"), &format!("#!/bin/sh\nexec mv -- \"$3\" {}/\n", SshClient::quote(directory.join("bin").to_str().unwrap())), 0o700);
    // A device that tells the names apart, and one that does not.
    for (index, remote) in [directory.join("remote"), folder.join("remote")].into_iter().enumerate() {
        let bin = directory.join("bin");
        let _ = std::fs::remove_dir_all(&bin);
        std::fs::create_dir_all(&bin).unwrap();
        for (path, text) in [
            ("figures/plot.pdf", "old plot"),
            ("main.tex", "old main"),
            ("sub/Main.tex", "new main"),
            ("Data/a.csv", "old data"),
            ("sub/data/b.csv", "new data"),
            ("Pics/0.png", "0"),
            ("one/pics/1.png", "1"),
            ("two/PICS/2.png", "2"),
            ("notes.tex", "notes"),
        ] {
            write(&remote.join(path), text);
        }
        std::fs::create_dir(remote.join("Empty")).unwrap();
        let mirror = RemoteMirror::prepare(
            RemoteProject::new(client.connection.clone(), remote.to_str().unwrap()),
            &folder.join(&format!("store{index}")),
        )
        .unwrap();
        let sync = RemoteSync::new(mirror.clone(), client.clone(), None);
        sync.pull().unwrap();

        // Copy in, as dropping a file on the folder does.
        sync.trash_replaced_entry("figures/Plot.pdf", &no_local_trash).unwrap();
        write(&mirror.root().join("figures/Plot.pdf"), "new plot");
        assert_eq!(sync.push_paths(&["figures/Plot.pdf".to_string()]).unwrap().uploaded, ["figures/Plot.pdf"]);
        assert_eq!(names_in(&remote.join("figures")), ["Plot.pdf"]);
        assert_eq!(read(&remote.join("figures/Plot.pdf")).as_deref(), Some("new plot"));
        assert_eq!(read(&bin.join("plot.pdf")).as_deref(), Some("old plot"));

        // A move over a file and over a folder.
        sync.move_entry("sub/Main.tex", "Main.tex", Some(&no_local_trash)).unwrap();
        sync.move_entry("sub/data", "data", Some(&no_local_trash)).unwrap();
        for root in [&remote, &mirror.root()] {
            assert_eq!(names_in(root), ["Empty", "Main.tex", "Pics", "data", "figures", "notes.tex", "one", "sub", "two"]);
            assert_eq!(read(&root.join("Main.tex")).as_deref(), Some("new main"));
            assert_eq!(names_in(&root.join("data")), ["b.csv"]);
        }
        assert_eq!(read(&bin.join("main.tex")).as_deref(), Some("old main"));
        assert_eq!(read(&bin.join("Data/a.csv")).as_deref(), Some("old data"));
        let report = sync.pull().unwrap();
        assert!(!report.changed_locally() && report.conflicts.is_empty() && !report.is_partial(), "{report:?}");

        // Twice in a row, each time in another spelling.
        for (from, to) in [("one/pics", "pics"), ("two/PICS", "PICS")] {
            sync.move_entry(from, to, Some(&no_local_trash)).unwrap();
        }
        for root in [&remote, &mirror.root()] {
            assert_eq!(names_in(&root.join("PICS")), ["2.png"]);
        }
        assert_eq!((names_in(&bin.join("Pics")), names_in(&bin.join("pics"))), (vec!["0.png".into()], vec!["1.png".to_string()]));
        // After a pull that found the folder renamed on the device.
        std::fs::rename(remote.join("Empty"), remote.join("tmp")).unwrap();
        std::fs::rename(remote.join("tmp"), remote.join("empty")).unwrap();
        sync.pull().unwrap();
        sync.move_entry("one", "EMPTY", Some(&no_local_trash)).unwrap();
        assert!(bin.join("empty").is_dir(), "{:?}", names_in(&bin));
        for spare in ["EMPTY", "two", "PICS"] {
            sync.trash_entry(spare, &no_local_trash).unwrap();
        }

        // An edit that never reached the device is still refused.
        write(&mirror.root().join("notes.tex"), "my edit");
        let error = sync.move_entry("Main.tex", "Notes.tex", Some(&no_local_trash)).unwrap_err().to_string();
        assert!(error.contains("unuploaded"), "{error}");
        assert_eq!(read(&mirror.root().join("notes.tex")).as_deref(), Some("my edit"));
        assert_eq!(read(&remote.join("notes.tex")).as_deref(), Some("notes"));
        write(&mirror.root().join("notes.tex"), "notes");

        // So is a twin the device got since the last pull.
        if index == 0 {
            write(&remote.join("Notes.tex"), "a colleague's");
            for refused in [
                sync.move_entry("Main.tex", "Notes.tex", Some(&no_local_trash)),
                sync.trash_replaced_entry("Notes.tex", &no_local_trash),
            ] {
                assert!(refused.unwrap_err().to_string().contains("already exists"));
            }
            assert_eq!(read(&remote.join("Notes.tex")).as_deref(), Some("a colleague's"));
            assert_eq!(read(&remote.join("notes.tex")).as_deref(), Some("notes"));
            assert_eq!(read(&remote.join("Main.tex")).as_deref(), Some("new main"));
            assert!(!bin.join("notes.tex").exists());
        }
        // An entry cannot replace the folder it is in, whatever the spelling.
        assert!(sync.move_entry("data/b.csv", "Data", Some(&no_local_trash)).is_err());
        assert_eq!(names_in(&remote.join("data")), ["b.csv"]);
    }
}

/// Two entries here, even hard links to one file, are never one alias.
#[cfg(unix)]
#[test]
fn replace_never_displaces_a_hard_linked_twin() {
    let directory = TempDir::new("replace-twin");
    let remote = directory.join("remote");
    write(&remote.join("plot.pdf"), "plot");
    write(&remote.join("src.pdf"), "source");
    if is_case_insensitive(&remote) {
        return;
    }
    let client = local_shell_client(&directory);
    let mirror = RemoteMirror::prepare(RemoteProject::new(client.connection.clone(), remote.to_str().unwrap()), &directory.join("store")).unwrap();
    let sync = RemoteSync::new(mirror.clone(), client, None);
    sync.pull().unwrap();
    std::fs::hard_link(mirror.root().join("plot.pdf"), mirror.root().join("Plot.pdf")).unwrap();
    assert!(sync.move_entry("src.pdf", "Plot.pdf", Some(&no_local_trash)).is_err());
    assert_eq!(names_in(&remote), ["plot.pdf", "src.pdf"]);
    assert_eq!(names_in(&mirror.root()), ["Plot.pdf", "plot.pdf", "src.pdf"]);
}
