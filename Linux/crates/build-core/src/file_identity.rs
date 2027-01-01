//! Which file sits at a path: a file renamed or saved over it has another
//! identity. Port of `FileIdentity` in `FileStamp.swift`.

use std::path::Path;
use std::time::{Duration, SystemTime};

/// The volume and the file on it (`st_dev`/`st_ino`; on Windows the volume
/// serial number and file index).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct FileIdentity {
    pub device: u64,
    pub inode: u64,
}

/// None when nothing is there.
fn existing<T>(entry: std::io::Result<T>) -> std::io::Result<Option<T>> {
    match entry {
        Ok(entry) => Ok(Some(entry)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        #[cfg(unix)]
        Err(error) if error.raw_os_error() == Some(libc::ENOTDIR) => Ok(None),
        Err(error) => Err(error),
    }
}

/// The entry at `path` itself, a link not followed: its identity and
/// whether it is a regular file. None when nothing is there.
pub fn file_identity(path: &Path) -> std::io::Result<Option<(FileIdentity, bool)>> {
    let Some(metadata) = existing(std::fs::symlink_metadata(path))? else { return Ok(None) };
    let regular = metadata.file_type().is_file();
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Ok(Some((FileIdentity { device: metadata.dev(), inode: metadata.ino() }, regular)))
    }
    #[cfg(windows)]
    {
        windows_identity(path).map(|identity| Some((identity, regular)))
    }
}

/// One version of the entry at a path. A rewrite that keeps the size and puts
/// the modification time back still moves the change time, and a file put in
/// its place has another identity. Port of `FileStamp` in `FileStamp.swift`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileStamp {
    pub identity: FileIdentity,
    pub size: u64,
    pub modified: SystemTime,
    pub changed: SystemTime,
}

/// The stamp of the entry at `path` itself, a link not followed. None when
/// nothing is there.
pub fn file_stamp(path: &Path) -> std::io::Result<Option<FileStamp>> {
    #[cfg(unix)]
    let (metadata, identity, changed) = {
        use std::os::unix::fs::MetadataExt;
        let Some(metadata) = existing(std::fs::symlink_metadata(path))? else { return Ok(None) };
        let since_1970 = Duration::new(metadata.ctime().try_into().unwrap_or(0), metadata.ctime_nsec() as u32);
        let identity = FileIdentity { device: metadata.dev(), inode: metadata.ino() };
        (metadata, identity, SystemTime::UNIX_EPOCH + since_1970)
    };
    #[cfg(windows)]
    let (metadata, identity, changed) = {
        // One open for all of it: a save asks for every file of a mirror.
        let Some(file) = existing(open_entry(path))? else { return Ok(None) };
        (file.metadata()?, handle_identity(&file)?, handle_change_time(&file)?)
    };
    Ok(Some(FileStamp { identity, size: metadata.len(), modified: metadata.modified()?, changed }))
}

#[cfg(windows)]
fn windows_identity(path: &Path) -> std::io::Result<FileIdentity> {
    handle_identity(&open_entry(path)?)
}

/// A handle that only asks about the entry itself, a reparse point not followed.
#[cfg(windows)]
fn open_entry(path: &Path) -> std::io::Result<std::fs::File> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_DELETE, FILE_SHARE_READ,
        FILE_SHARE_WRITE,
    };
    std::fs::OpenOptions::new()
        .access_mode(0)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
}

/// `MetadataExt::change_time` is as unstable as `file_index`.
#[cfg(windows)]
fn handle_change_time(file: &std::fs::File) -> std::io::Result<SystemTime> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{FileBasicInfo, GetFileInformationByHandleEx, FILE_BASIC_INFO};
    let mut info: FILE_BASIC_INFO = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<FILE_BASIC_INFO>() as u32;
    let read = unsafe {
        GetFileInformationByHandleEx(file.as_raw_handle() as _, FileBasicInfo, std::ptr::addr_of_mut!(info).cast(), size)
    };
    if read == 0 {
        return Err(std::io::Error::last_os_error());
    }
    // 100 ns steps since 1601; 0 where the filesystem keeps no change time.
    let ticks = u64::try_from(info.ChangeTime).unwrap_or(0);
    let since_1601 = Duration::new(ticks / 10_000_000, (ticks % 10_000_000) as u32 * 100);
    Ok(SystemTime::UNIX_EPOCH - Duration::from_secs(11_644_473_600) + since_1601)
}

/// `MetadataExt::volume_serial_number` and `file_index` are unstable
/// (rust-lang/rust#63010): ask `GetFileInformationByHandle`.
#[cfg(windows)]
fn handle_identity(file: &std::fs::File) -> std::io::Result<FileIdentity> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION};
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    if unsafe { GetFileInformationByHandle(file.as_raw_handle() as _, &mut info) } == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(FileIdentity {
        device: u64::from(info.dwVolumeSerialNumber),
        inode: (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_rename_keeps_the_identity_and_a_new_file_at_the_path_has_another() {
        let dir = std::env::temp_dir().join(format!("pitex-identity-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (a, b) = (dir.join("a"), dir.join("b"));
        std::fs::write(&a, "x").unwrap();
        let (first, regular) = file_identity(&a).unwrap().unwrap();
        assert!(regular);
        std::fs::rename(&a, &b).unwrap();
        assert_eq!(file_identity(&b).unwrap().unwrap().0, first);
        assert_eq!(file_identity(&a).unwrap(), None);
        std::fs::write(&a, "x").unwrap();
        assert_ne!(file_identity(&a).unwrap().unwrap().0, first);
        // A folder is no regular file; a path under a file is nothing.
        assert!(!file_identity(&dir).unwrap().unwrap().1);
        assert_eq!(file_identity(&a.join("below")).unwrap(), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_stamp_tells_versions_of_one_size_and_date_apart() {
        let dir = std::env::temp_dir().join(format!("pitex-stamp-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (a, b) = (dir.join("a"), dir.join("b"));
        let old = SystemTime::now() - Duration::from_secs(3600);
        let write = |path: &Path, text: &str| {
            std::fs::write(path, text).unwrap();
            std::fs::File::options().write(true).open(path).unwrap().set_modified(old).unwrap();
        };
        let stamp = |path: &Path| file_stamp(path).unwrap().unwrap();
        write(&a, "x");
        write(&b, "y");
        let first = stamp(&a);
        assert_eq!(first, stamp(&a));
        assert_eq!((first.size, first.modified), (1, stamp(&b).modified));
        assert_ne!(first.identity, stamp(&b).identity);
        // Linux keeps change times by the clock tick.
        std::thread::sleep(Duration::from_millis(50));
        write(&a, "z");
        assert_eq!((stamp(&a).identity, stamp(&a).modified), (first.identity, first.modified));
        assert!(stamp(&a).changed > first.changed);
        assert!(SystemTime::now().duration_since(first.changed).unwrap() < Duration::from_secs(600));
        assert_eq!(file_stamp(&dir.join("none")).unwrap(), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
