//! Crash recovery for unsaved buffers. Each running process keeps a copy of
//! every unsaved buffer in its own folder under the app's data directory and
//! holds a lock on that folder; a folder whose lock can be taken was left by
//! a process that ended without a clean exit.

use crate::{AtomicDocumentStore, DiskContentHash, DocumentSaveState, DocumentSnapshot};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};

const LOCK: &str = "lock";
/// Far longer than the moment between creating `lock.pending` and renaming it.
const PENDING_STALE: std::time::Duration = std::time::Duration::from_secs(60);

/// One unsaved buffer: the text and the disk hash it was based on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecoveredBuffer {
    /// The project root the buffer belongs to.
    pub root: PathBuf,
    /// Relative to `root`.
    pub path: String,
    pub disk_baseline_hash: DiskContentHash,
    pub text: String,
    #[serde(skip)]
    file: PathBuf,
    /// When the copy was written; the newest copy of a file comes first.
    #[serde(skip)]
    pub modified: Option<std::time::SystemTime>,
}

impl RecoveredBuffer {
    /// The copy a snapshot needs, or `None` when it has nothing unsaved.
    pub fn of(root: &Path, snapshot: &DocumentSnapshot) -> Option<Self> {
        (snapshot.save_state != DocumentSaveState::Clean).then(|| Self {
            root: root.to_path_buf(),
            path: snapshot.path.raw_value().to_string(),
            disk_baseline_hash: snapshot.disk_baseline_hash,
            text: snapshot.text.to_string(),
            file: PathBuf::new(),
            modified: None,
        })
    }

    pub fn url(&self) -> PathBuf {
        self.root.join(&self.path)
    }

    fn file_name(&self) -> String {
        let key = format!("{}\0{}", self.root.display(), self.path);
        format!("{:016x}.json", DiskContentHash::hashing(&key).raw_value)
    }

    /// Deletes this copy, after it was restored or the user discarded it.
    pub fn discard(&self) -> io::Result<()> {
        match std::fs::remove_file(&self.file) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
            _ => Ok(()),
        }
    }
}

/// This process's recovery folder.
pub struct RecoveryStore {
    dir: PathBuf,
    lock: Option<File>,
    /// File name → hash of the text last written there.
    written: HashMap<String, DiskContentHash>,
}

impl RecoveryStore {
    /// Creates and locks a new folder under `base`.
    pub fn open(base: &Path) -> io::Result<Self> {
        create_private_dir(base)?;
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.subsec_nanos());
        let dir = base.join(format!("{}-{nanos:09}", std::process::id()));
        create_private_dir(&dir)?;
        // Locked under another name first: a scan never sees an unlocked `lock`.
        let pending = dir.join(format!("{LOCK}.pending"));
        let lock = lock(&pending, true)?
            .ok_or_else(|| io::Error::new(io::ErrorKind::WouldBlock, "recovery folder is in use"))?;
        std::fs::rename(&pending, dir.join(LOCK))?;
        Ok(Self { dir, lock: Some(lock), written: HashMap::new() })
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Makes the folder hold exactly `buffers`: writes new or changed copies
    /// and deletes the ones no longer unsaved (saved, discarded or closed).
    pub fn record(&mut self, buffers: &[RecoveredBuffer]) -> io::Result<()> {
        let mut result = Ok(());
        let mut keep = HashMap::new();
        for buffer in buffers {
            let name = buffer.file_name();
            // The whole record, not just its text: the same draft over a
            // newer disk baseline is a new copy (LX-22).
            let json = serde_json::to_string(buffer).map_err(io::Error::other)?;
            let hash = DiskContentHash::hashing(&json);
            if self.written.get(&name) != Some(&hash) {
                if let Err(message) = AtomicDocumentStore::replace_bytes(json.as_bytes(), &self.dir.join(&name)) {
                    result = Err(io::Error::other(message));
                    // The older copy stays until a newer one is written.
                    if let Some(old) = self.written.get(&name) {
                        keep.insert(name, *old);
                    }
                    continue;
                }
            }
            keep.insert(name, hash);
        }
        let gone: Vec<String> = self.written.keys().filter(|name| !keep.contains_key(*name)).cloned().collect();
        for name in gone {
            if let Err(error) = std::fs::remove_file(self.dir.join(&name)) {
                if error.kind() != io::ErrorKind::NotFound {
                    result = Err(error);
                    // Retried next time.
                    keep.insert(name, DiskContentHash::new(0));
                }
            }
        }
        self.written = keep;
        result
    }

    /// Clean exit: nothing is left to recover.
    pub fn close(mut self) {
        // The copies go while the lock is held, so no scan can offer them.
        if let Ok(files) = std::fs::read_dir(&self.dir) {
            for file in files.flatten().map(|entry| entry.path()) {
                if file.file_name().is_some_and(|name| name != LOCK) {
                    let _ = std::fs::remove_file(file);
                }
            }
        }
        drop(self.lock.take());
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// Unsaved buffers left by processes that ended without a clean exit. The
/// folders stay locked while this is alive, so a second instance cannot
/// offer the same buffers; dropping it removes the folders it emptied.
pub struct Orphans {
    locks: Vec<(PathBuf, File)>,
    pub buffers: Vec<RecoveredBuffer>,
}

impl Orphans {
    /// `own`: this process's folder, never an orphan even where a second
    /// lock from the same process succeeds (flock emulated on NFS).
    pub fn find(base: &Path, own: Option<&Path>) -> Self {
        let mut orphans = Self { locks: Vec::new(), buffers: Vec::new() };
        let Ok(entries) = std::fs::read_dir(base) else { return orphans };
        for dir in entries.flatten().map(|entry| entry.path()) {
            if own == Some(dir.as_path()) {
                continue;
            }
            // `lock.pending` alone and old: the process died before renaming it, so the folder holds
            // no copies. A fresh one may belong to a process that has opened but not yet locked it.
            let Ok(Some(lock)) = lock(&dir.join(LOCK), false).or_else(|_| {
                let pending = dir.join(format!("{LOCK}.pending"));
                let stale = std::fs::metadata(&pending)
                    .and_then(|meta| meta.modified())
                    .ok()
                    .and_then(|modified| modified.elapsed().ok())
                    .is_some_and(|age| age > PENDING_STALE);
                if stale { lock(&pending, false) } else { Ok(None) }
            }) else {
                continue;
            };
            let Ok(files) = std::fs::read_dir(&dir) else { continue };
            for file in files.flatten().map(|entry| entry.path()) {
                if file.extension().is_some_and(|e| e == "json") {
                    let parsed = std::fs::read(&file)
                        .ok()
                        .and_then(|data| serde_json::from_slice::<RecoveredBuffer>(&data).ok());
                    if let Some(mut buffer) = parsed {
                        buffer.modified = std::fs::metadata(&file).and_then(|m| m.modified()).ok();
                        buffer.file = file;
                        orphans.buffers.push(buffer);
                    }
                }
            }
            orphans.locks.push((dir, lock));
        }
        orphans.buffers.sort_by(|a, b| {
            (&a.root, &a.path).cmp(&(&b.root, &b.path)).then(b.modified.cmp(&a.modified))
        });
        orphans
    }
}

impl Drop for Orphans {
    fn drop(&mut self) {
        for (dir, lock) in self.locks.drain(..) {
            let has_buffers = std::fs::read_dir(&dir).map_or(true, |files| {
                files.flatten().any(|f| f.path().extension().is_some_and(|e| e == "json"))
            });
            drop(lock);
            if !has_buffers {
                // Only the lock and leftover temporary writes remain.
                let _ = std::fs::remove_dir_all(&dir);
            }
        }
    }
}

/// An exclusive lock on the file at `path` that another process (or another
/// open of the same file) cannot take while it is held; dropping the file
/// releases it, as does the process ending. `None`: someone holds it. The
/// lock a live process holds on its recovery folder, and the claim one
/// window holds on an update or an agent install.
#[cfg(unix)]
pub fn lock(path: &Path, create: bool) -> io::Result<Option<File>> {
    use std::os::unix::io::AsRawFd;
    let file = std::fs::OpenOptions::new().read(true).write(true).create(create).open(path)?;
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
        return Ok(Some(file));
    }
    let error = io::Error::last_os_error();
    if error.kind() == io::ErrorKind::WouldBlock {
        Ok(None)
    } else {
        Err(error)
    }
}

/// Windows: an open that shares nothing but delete is the lock.
#[cfg(windows)]
pub fn lock(path: &Path, create: bool) -> io::Result<Option<File>> {
    use std::os::windows::fs::OpenOptionsExt;
    const FILE_SHARE_DELETE: u32 = 4;
    const ERROR_SHARING_VIOLATION: i32 = 32;
    match std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(create)
        .share_mode(FILE_SHARE_DELETE)
        .open(path)
    {
        Ok(file) => Ok(Some(file)),
        Err(error) if error.raw_os_error() == Some(ERROR_SHARING_VIOLATION) => Ok(None),
        Err(error) => Err(error),
    }
}

/// The copies hold document text: keep them private to the user.
fn create_private_dir(dir: &Path) -> io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(dir)
}
