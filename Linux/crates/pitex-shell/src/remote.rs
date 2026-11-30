//! Port of `RemoteSupport.swift` — the app side of the SSH feature:
//! `RemoteWorkspace` session state, `beginRemoteSession` (called from
//! `open` before any file is read) and the status/recents strings. The
//! `WorkspaceBuildExecutor` routing lives with the model (model.rs).

use remote_core::{
    MirrorWriteGate, MirrorWrites, RemoteBuildExecutor, RemoteMirror, RemoteSync, SshConnection,
};
use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

/// `MirrorWriteGate` over the process-wide `MirrorWrites` — Rust has no
/// `&'static` → `Arc` conversion, so the shared gate gets a named shell.
/// Public so tests and embedders can pre-register an engine through
/// `RemoteSync::install` with the same gate the app uses.
pub struct SharedGate;
impl MirrorWriteGate for SharedGate {
    fn begin_sync_commit(&self) {
        MirrorWrites::shared().begin_sync_commit();
    }
    fn end_sync_commit(&self) {
        MirrorWrites::shared().end_sync_commit();
    }
}

/// `RemoteWorkspace.Status` — `offline` carries the last transfer's error.
#[derive(Debug)]
pub enum RemoteStatus {
    Synced,
    Syncing,
    Offline(String),
}

/// A project opened through "Open via SSH": the local mirror the editor
/// works on, its sync engine and the device's build executor.
pub struct RemoteWorkspace {
    pub project: remote_core::RemoteProject,
    pub sync: Arc<RemoteSync>,
    pub executor: Arc<RemoteBuildExecutor>,
    pub status: RemoteStatus,
    /// Files changed both here and on the device since the last sync.
    pub conflicts: Vec<String>,
    /// `lastPull` — `None` until the first successful pull (stale then).
    pub last_pull: Option<Instant>,
}

/// Closing the project ends its SSH logins once no other window has the
/// same remote folder open.
impl Drop for RemoteWorkspace {
    fn drop(&mut self) {
        self.sync.client.release_sessions();
    }
}

impl RemoteWorkspace {
    pub fn new(mirror: RemoteMirror) -> Self {
        let sync = RemoteSync::shared(mirror.clone(), Some(Arc::new(SharedGate)));
        sync.client.hold_sessions();
        let executor = Arc::new(RemoteBuildExecutor::new(sync.clone()));
        Self {
            project: mirror.project.clone(),
            sync,
            executor,
            status: RemoteStatus::Syncing,
            conflicts: Vec::new(),
            last_pull: None,
        }
    }

    pub fn device_name(&self) -> &str {
        &self.project.connection.name
    }
}

/// Outcome of `begin_remote_session` for the open worker.
pub enum RemoteOpen {
    /// `selected` is not inside a mirror — a plain local open.
    NotRemote,
    /// The workspace is ready (synced, or offline with a cached mirror).
    Ready(Box<RemoteWorkspace>),
    /// Nothing cached and the device is unreachable — fail the open.
    Failed { device: String, error: String },
}

/// `beginRemoteSession(for:)` — a mirror path makes this a remote
/// workspace and pulls the device's current state; a failed pull still
/// opens the cached copy (offline) when there is one, and fails the open
/// when there is none.
pub fn begin_remote_session(selected: &Path) -> RemoteOpen {
    begin_remote_session_in_store(selected, &RemoteMirror::default_store())
}

fn begin_remote_session_in_store(selected: &Path, store: &Path) -> RemoteOpen {
    let Some(mirror) = RemoteMirror::containing(selected, store) else {
        return RemoteOpen::NotRemote;
    };
    let mut workspace = RemoteWorkspace::new(mirror.clone());
    let cached = std::fs::read_dir(mirror.root())
        .map(|mut entries| entries.next().is_some())
        .unwrap_or(false);
    let result = workspace.sync.pull().map(|report| {
        workspace.last_pull = Some(Instant::now());
        report
    });
    match result {
        Ok(pulled) => {
            workspace.conflicts = pulled.conflicts;
            workspace.status = RemoteStatus::Synced;
            RemoteOpen::Ready(Box::new(workspace))
        }
        Err(error) => {
            if !cached {
                return RemoteOpen::Failed {
                    device: workspace.project.connection.name.clone(),
                    error: error.to_string(),
                };
            }
            workspace.status = RemoteStatus::Offline(error.to_string());
            RemoteOpen::Ready(Box::new(workspace))
        }
    }
}

/// `summary(_:)` — `user@destination:port` for the connection rows.
pub fn connection_summary(connection: &SshConnection) -> String {
    let mut text = connection.destination.clone();
    if let Some(user) = &connection.user {
        if !user.is_empty() {
            text = format!("{user}@{text}");
        }
    }
    if let Some(port) = connection.port {
        text += &format!(":{port}");
    }
    text
}

/// `remote.statusText` — the window-title subtitle while a remote project
/// is open.
pub fn status_text(language: &str, workspace: &RemoteWorkspace) -> String {
    let device = workspace.device_name();
    if !workspace.conflicts.is_empty() {
        return crate::l10n::trn(
            language,
            "remote.status.conflicts",
            &[device, &workspace.conflicts.len().to_string()],
        );
    }
    match &workspace.status {
        RemoteStatus::Synced => crate::l10n::trn(language, "remote.status.synced", &[device]),
        RemoteStatus::Syncing => crate::l10n::trn(language, "remote.status.syncing", &[device]),
        RemoteStatus::Offline(_) => {
            crate::l10n::trn(language, "remote.status.offline", &[device])
        }
    }
}

/// `recentTitle(for:)` — an Open Recent label naming the device a mirror
/// belongs to.
pub fn recent_title(language: &str, url: &Path) -> String {
    let name = url
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| url.display().to_string());
    match RemoteMirror::containing(url, &RemoteMirror::default_store()) {
        Some(mirror) => crate::l10n::trn(
            language,
            "remote.recent_title",
            &[&name, &mirror.project.connection.name],
        ),
        None => name,
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use remote_core::{RemoteProject, SshClient};
    use std::path::PathBuf;

    struct TempDir(PathBuf);

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn opening_remote_project_never_uploads_cached_edits() {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let temporary = TempDir(std::env::temp_dir().join(format!(
            "pitex-remote-open-{}-{nonce}",
            std::process::id()
        )));
        std::fs::create_dir_all(&temporary.0).unwrap();
        let store = std::fs::canonicalize(&temporary.0).unwrap().join("store");
        let connection = SshConnection::new("test", "unused.test", None, None, None);
        let mirror = RemoteMirror::prepare(
            RemoteProject::new(connection.clone(), "/project"),
            &store,
        )
        .unwrap();
        let cached_file = mirror.root().join("main.tex");
        std::fs::write(&cached_file, "% cached edit\n").unwrap();

        // Empty remote listing. A push would make another SSH request to
        // probe the cached file before attempting an upload.
        let calls = temporary.0.join("ssh-calls");
        let executable = temporary.0.join("ssh");
        crate::write_test_executable(
            &executable,
            &format!(
                "#!/bin/sh\nprintf 'call\\n' >> {}\n",
                SshClient::quote(calls.to_str().unwrap())
            ),
            0o700,
        );
        let mut client = SshClient::new(connection);
        client.ssh_executable = executable;
        client.control_directory = None;
        RemoteSync::install(mirror, client, Some(Arc::new(SharedGate)));

        let RemoteOpen::Ready(workspace) = begin_remote_session_in_store(&cached_file, &store) else {
            panic!("cached remote project should open");
        };
        assert!(matches!(workspace.status, RemoteStatus::Synced), "{:?}", workspace.status);
        assert!(workspace.last_pull.is_some());
        assert_eq!(std::fs::read_to_string(calls).unwrap(), "call\n");
        assert_eq!(std::fs::read_to_string(cached_file).unwrap(), "% cached edit\n");
    }
}
