//! Which file sits at a path: a file renamed or saved over it has another
//! identity. Port of `FileIdentity` in `FileStamp.swift`.

use std::path::Path;

/// The volume and the file on it (`st_dev`/`st_ino`; on Windows the volume
/// serial number and file index).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct FileIdentity {
    pub device: u64,
    pub inode: u64,
}

/// The entry at `path` itself, a link not followed: its identity and
/// whether it is a regular file. None when nothing is there.
pub fn file_identity(path: &Path) -> std::io::Result<Option<(FileIdentity, bool)>> {
    let metadata = match std::fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        #[cfg(unix)]
        Err(error) if error.raw_os_error() == Some(libc::ENOTDIR) => return Ok(None),
        Err(error) => return Err(error),
    };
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

/// `MetadataExt::volume_serial_number` and `file_index` are unstable
/// (rust-lang/rust#63010): ask `GetFileInformationByHandle` on a handle to
/// the entry itself, a reparse point not followed.
#[cfg(windows)]
fn windows_identity(path: &Path) -> std::io::Result<FileIdentity> {
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION, FILE_FLAG_BACKUP_SEMANTICS,
        FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    };
    let file = std::fs::OpenOptions::new()
        .access_mode(0)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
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
}
