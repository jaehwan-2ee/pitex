//! The tar archives a transfer sends to and receives from the device, and
//! the one `git archive` writes for a comparison. They are read and written
//! here, not by a local `tar`: Windows' `tar.exe` takes
//! a name without a charset mark in the system code page, so `논문.tex` came
//! out under another name and could not be packed (R11W-02).

use std::collections::HashMap;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;

const BLOCK: usize = 512;
/// The name field of a header; a longer name comes in an entry of its own.
const NAME_FIELD: usize = 100;
/// More than any extended header holds; a larger one is not an archive of ours.
const MAXIMUM_EXTENSION: u64 = 1024 * 1024;

/// Appends the regular file `name`, as GNU tar writes it: the name's UTF-8
/// bytes, a long one in an `L` entry, which bsdtar and busybox read too.
pub(crate) fn append_file(archive: &mut Vec<u8>, name: &str, mode: u32, modified: u64, data: &[u8]) {
    let name = name.as_bytes();
    if name.len() > NAME_FIELD {
        append_entry(archive, b"././@LongLink", b'L', 0o644, 0, &[name, b"\0"].concat());
    }
    append_entry(archive, &name[..name.len().min(NAME_FIELD)], b'0', mode, modified, data);
}

/// The two zero blocks after the last entry.
pub(crate) fn finish(archive: &mut Vec<u8>) {
    archive.resize(archive.len() + 2 * BLOCK, 0);
}

fn append_entry(archive: &mut Vec<u8>, name: &[u8], kind: u8, mode: u32, modified: u64, data: &[u8]) {
    let mut header = [0u8; BLOCK];
    header[..name.len()].copy_from_slice(name);
    header[100..107].copy_from_slice(format!("{:07o}", mode & 0o7777).as_bytes());
    header[108..115].copy_from_slice(b"0000000"); // uid
    header[116..123].copy_from_slice(b"0000000"); // gid
    header[124..135].copy_from_slice(format!("{:011o}", data.len()).as_bytes());
    header[136..147].copy_from_slice(format!("{modified:011o}").as_bytes());
    header[156] = kind;
    header[257..265].copy_from_slice(b"ustar  \0");
    let sum = format!("{:06o}\0 ", checksum(&header));
    header[148..156].copy_from_slice(sum.as_bytes());
    archive.extend_from_slice(&header);
    archive.extend_from_slice(data);
    archive.resize(archive.len().next_multiple_of(BLOCK), 0);
}

/// The sum of the header's bytes, its own field read as spaces.
fn checksum(header: &[u8; BLOCK]) -> u64 {
    header.iter().enumerate().map(|(at, &byte)| if (148..156).contains(&at) { 32 } else { u64::from(byte) }).sum()
}

pub(crate) enum Extraction<'a> {
    /// SSH checks the hash of each requested entry and reports missing ones individually.
    Requested(&'a dyn Fn(&str) -> bool),
    /// Git comparison requires a complete historical tree.
    Git,
}

pub(crate) fn unpack(archive: &mut impl Read, mode: Extraction<'_>, directory: &Path) -> io::Result<()> {
    unpack_with_case_check(archive, mode, directory, cfg!(windows))
}

#[cfg(any(windows, test))]
fn record_directory_prefixes(
    seen_dirs: &mut HashMap<String, String>,
    relative_path: &str,
    is_dir_entry: bool,
) -> io::Result<()> {
    let dir_part = if is_dir_entry {
        relative_path.trim_end_matches('/')
    } else {
        match relative_path.rsplit_once('/') {
            Some((parent, _)) => parent,
            None => return Ok(()),
        }
    };
    if dir_part.is_empty() {
        return Ok(());
    }
    let mut prefix = String::new();
    for component in dir_part.split('/') {
        if !prefix.is_empty() {
            prefix.push('/');
        }
        prefix.push_str(component);
        let folded = super::fold_case_bmp(&prefix);
        if let Some(existing) = seen_dirs.get(&folded) {
            if existing != &prefix {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!(
                        "Cannot extract Git entry {relative_path}: directory {prefix} collides with {existing}"
                    ),
                ));
            }
        } else {
            seen_dirs.insert(folded, prefix.clone());
        }
    }
    Ok(())
}

fn unpack_with_case_check(
    archive: &mut impl Read,
    mode: Extraction<'_>,
    directory: &Path,
    check_case_dirs: bool,
) -> io::Result<()> {
    let place = |name: &[u8]| -> io::Result<Option<std::path::PathBuf>> {
        let text = std::str::from_utf8(name).ok();
        let accepted = match mode {
            Extraction::Requested(wanted) => text.filter(|path| wanted(path)),
            Extraction::Git => text.filter(|path| {
                #[cfg(windows)]
                if !super::RemoteSyncRules::is_supported_local_path(path) {
                    return false;
                }
                super::RemoteSyncRules::is_safe_relative_path(path)
            }),
        };
        if accepted.is_none() && matches!(mode, Extraction::Git) {
            return Err(io::Error::new(io::ErrorKind::InvalidData, format!(
                "Cannot extract Git entry {}", String::from_utf8_lossy(name)
            )));
        }
        Ok(accepted.map(|path| super::join_relative(directory, path)))
    };
    let mut extended = HashMap::new();
    #[cfg(any(windows, test))]
    let mut seen_dirs: HashMap<String, String> = HashMap::new();
    #[cfg(not(any(windows, test)))]
    let _ = check_case_dirs;
    while let Some(header) = next_header(archive)? {
        let kind = header[156];
        let mut size = number(&header[124..136]);
        // Extension entries describe the file after them.
        if matches!(kind, b'x' | b'g' | b'L' | b'K') {
            if size > MAXIMUM_EXTENSION {
                return Err(malformed());
            }
            let mut data = vec![0; size as usize];
            archive.read_exact(&mut data)?;
            skip_padding(archive, size)?;
            match kind {
                b'x' => extended.extend(pax_records(&data).ok_or_else(malformed)?),
                b'L' => drop(extended.insert("path".into(), field(&data).to_vec())),
                b'K' => drop(extended.insert("linkpath".into(), field(&data).to_vec())),
                _ => {}
            }
            continue;
        }
        let extended = std::mem::take(&mut extended);
        let text = |key: &str| extended.get(key).and_then(|value| std::str::from_utf8(value).ok());
        if let Some(real) = text("size").and_then(|size| size.parse().ok()) {
            size = real;
        }
        // bsdtar stores a file with holes under a made-up `path`.
        let name = extended.get("GNU.sparse.name").or(extended.get("path")).cloned().unwrap_or_else(|| {
            let name = field(&header[..NAME_FIELD]);
            // Only the POSIX format splits a long name; GNU uses the field for times.
            match field(&header[345..500]) {
                prefix if &header[257..263] == b"ustar\0" && !prefix.is_empty() => [prefix, b"/", name].concat(),
                _ => name.to_vec(),
            }
        });
        if matches!(mode, Extraction::Git) && !matches!(kind, 0 | b'0' | b'1' | b'5' | b'7') {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("Cannot extract Git entry {}", String::from_utf8_lossy(&name)),
            ));
        }
        if matches!(mode, Extraction::Git) && kind == b'5' {
            let trimmed = match std::str::from_utf8(&name) {
                Ok(s) => s.trim_end_matches('/'),
                Err(_) => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("Cannot extract Git entry {}", String::from_utf8_lossy(&name)),
                    ));
                }
            };
            if !trimmed.is_empty() && trimmed != "." {
                place(trimmed.as_bytes())?;
                #[cfg(any(windows, test))]
                if check_case_dirs {
                    record_directory_prefixes(&mut seen_dirs, trimmed, true)?;
                }
            }
        }
        let mut data = archive.by_ref().take(size);
        if matches!(kind, 0 | b'0' | b'1' | b'7') {
            if let Some(target) = place(&name)? {
                #[cfg(any(windows, test))]
                if matches!(mode, Extraction::Git) && check_case_dirs {
                    if let Ok(rel) = std::str::from_utf8(&name) {
                        record_directory_prefixes(&mut seen_dirs, rel, false)?;
                        if let Some(existing) = seen_dirs.get(&super::fold_case_bmp(rel)) {
                            return Err(io::Error::new(
                                io::ErrorKind::InvalidData,
                                format!(
                                    "Cannot extract Git entry {rel}: collides with directory {existing}"
                                ),
                            ));
                        }
                    }
                }
                let result = if kind == b'1' && size == 0 {
                    let link = extended.get("linkpath").map_or(field(&header[157..257]), |link| link.as_slice());
                    match place(link)? {
                        Some(first) => File::open(first)
                            .and_then(|mut first| write_file(&target, &header, &mut first, None)),
                        None => Ok(()),
                    }
                } else {
                    let real_size = text("GNU.sparse.realsize").and_then(|size| size.parse().ok());
                    write_file(&target, &header, &mut data, real_size)
                };
                if matches!(mode, Extraction::Git) {
                    result.map_err(|error| io::Error::new(error.kind(), format!(
                        "Cannot extract Git entry {}: {error}", String::from_utf8_lossy(&name)
                    )))?;
                }
            }
        }
        let left = data.limit();
        if io::copy(&mut data, &mut io::sink())? < left {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        skip_padding(archive, size)?;
    }
    Ok(())
}

/// Writes `data` to `target` with the entry's mode and time. With
/// `sparse_size` the data is a map of the file's regions, then their bytes.
fn write_file(target: &Path, header: &[u8; BLOCK], data: &mut impl Read, sparse_size: Option<u64>) -> io::Result<()> {
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut options = File::options();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, number(&header[100..108]) as u32 & 0o777);
    let mut file = options.open(target)?;
    let written = (|| -> io::Result<()> {
        match sparse_size {
            None => drop(io::copy(data, &mut file)?),
            Some(size) => {
                file.set_len(size)?;
                for (offset, length) in sparse_map(data)? {
                    file.seek(SeekFrom::Start(offset))?;
                    if io::copy(&mut data.by_ref().take(length), &mut file)? != length {
                        return Err(io::ErrorKind::UnexpectedEof.into());
                    }
                }
            }
        }
        Ok(())
    })();
    if written.is_err() {
        // Part of a file must never pass for all of it.
        drop(file);
        let _ = std::fs::remove_file(target);
        return written;
    }
    let modified = std::time::UNIX_EPOCH.checked_add(std::time::Duration::from_secs(number(&header[136..148])));
    if let Some(modified) = modified {
        let _ = file.set_modified(modified);
    }
    Ok(())
}

/// The next entry's header; None at the all-zero end-of-archive trailer block.
fn next_header(archive: &mut impl Read) -> io::Result<Option<[u8; BLOCK]>> {
    let mut header = [0u8; BLOCK];
    let mut filled = 0;
    while filled < BLOCK {
        match archive.read(&mut header[filled..])? {
            0 => return Err(io::ErrorKind::UnexpectedEof.into()),
            count => filled += count,
        }
    }
    if header.iter().all(|&byte| byte == 0) {
        return Ok(None);
    }
    if number(&header[148..156]) != checksum(&header) {
        return Err(malformed());
    }
    Ok(Some(header))
}

/// A field up to its NUL.
fn field(bytes: &[u8]) -> &[u8] {
    &bytes[..bytes.iter().position(|&byte| byte == 0).unwrap_or(bytes.len())]
}

/// An octal field, or GNU's binary one (first bit set).
fn number(bytes: &[u8]) -> u64 {
    if bytes[0] & 0x80 != 0 {
        return bytes[1..].iter().fold(0, |value, &byte| (value << 8) | u64::from(byte));
    }
    bytes
        .iter()
        .skip_while(|&&byte| byte == b' ')
        .take_while(|byte| (b'0'..=b'7').contains(byte))
        .fold(0, |value, &byte| (value << 3) | u64::from(byte - b'0'))
}

/// `LENGTH KEY=VALUE\n` records; None when they are not that.
fn pax_records(mut data: &[u8]) -> Option<Vec<(String, Vec<u8>)>> {
    let mut records = Vec::new();
    while !data.is_empty() {
        let space = data.iter().position(|&byte| byte == b' ')?;
        let length: usize = std::str::from_utf8(&data[..space]).ok()?.parse().ok()?;
        let record = data.get(space + 1..length)?.strip_suffix(b"\n")?;
        let equals = record.iter().position(|&byte| byte == b'=')?;
        records.push((String::from_utf8_lossy(&record[..equals]).into_owned(), record[equals + 1..].to_vec()));
        data = &data[length..];
    }
    Some(records)
}

/// The regions (offset, length) of a GNU 1.0 sparse file: decimal lines
/// with their count first, padded to a whole block.
fn sparse_map(data: &mut impl Read) -> io::Result<Vec<(u64, u64)>> {
    let mut read = 0;
    let mut line = || -> io::Result<u64> {
        let mut value = 0u64;
        loop {
            let mut byte = [0];
            data.read_exact(&mut byte)?;
            read += 1;
            match byte[0] {
                b'\n' => return Ok(value),
                digit @ b'0'..=b'9' if value < u64::MAX / 100 => value = value * 10 + u64::from(digit - b'0'),
                _ => return Err(malformed()),
            }
        }
    };
    let mut regions = Vec::new();
    for _ in 0..line()? {
        regions.push((line()?, line()?));
    }
    skip_padding(data, read)?;
    Ok(regions)
}

fn skip_padding(archive: &mut impl Read, size: u64) -> io::Result<()> {
    let padding = size.next_multiple_of(BLOCK as u64) - size;
    archive.read_exact(&mut [0; BLOCK][..padding as usize])
}

fn malformed() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "The device sent a damaged archive.")
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Scratch(std::path::PathBuf);
    impl Scratch {
        fn new(tag: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("pitex-tar-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }
    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// A Korean and an accented name, one past the 100-byte field, an empty
    /// file and one that ends on a block.
    fn project() -> Vec<(String, Vec<u8>)> {
        vec![
            ("논문.tex".into(), b"\\documentclass{article}\n".to_vec()),
            ("chapters/café.tex".into(), vec![b'x'; BLOCK]),
            (format!("{}/그림.pdf", "부록".repeat(20)), vec![7; 3 * BLOCK + 1]),
            ("empty.bib".into(), Vec::new()),
        ]
    }

    fn archive_of(files: &[(String, Vec<u8>)]) -> Vec<u8> {
        let mut archive = Vec::new();
        for (name, data) in files {
            append_file(&mut archive, name, 0o755, 1_000_000_000, data);
        }
        finish(&mut archive);
        archive
    }

    fn assert_unpacks(mut archive: &[u8], files: &[(String, Vec<u8>)], into: &Path) {
        unpack(&mut archive, Extraction::Requested(&|name| files.iter().any(|(wanted, _)| wanted == name)), into).unwrap();
        for (name, data) in files {
            assert_eq!(&std::fs::read(into.join(name)).unwrap_or_else(|e| panic!("{name}: {e}")), data, "{name}");
        }
    }

    /// R11W-02: every name comes back byte for byte.
    #[test]
    fn names_outside_ascii_and_long_ones_survive_a_round_trip() {
        let scratch = Scratch::new("round");
        assert_unpacks(&archive_of(&project()), &project(), &scratch.0);
        let written = std::fs::metadata(scratch.0.join("논문.tex")).unwrap();
        let time = written.modified().unwrap().duration_since(std::time::UNIX_EPOCH).unwrap();
        assert_eq!(time.as_secs(), 1_000_000_000);
        #[cfg(unix)]
        assert_eq!(std::os::unix::fs::PermissionsExt::mode(&written.permissions()) & 0o700, 0o700);
    }

    #[test]
    fn only_wanted_regular_files_are_written() {
        let scratch = Scratch::new("hostile");
        let inside = scratch.0.join("staging");
        std::fs::create_dir_all(&inside).unwrap();
        let mut archive = Vec::new();
        append_file(&mut archive, "../outside.tex", 0o644, 0, b"no");
        append_file(&mut archive, "unasked.tex", 0o644, 0, b"no");
        // `dir` is a link here and a folder in the next entry's name.
        append_entry(&mut archive, b"dir", b'2', 0o777, 0, b"");
        append_file(&mut archive, "dir/main.tex", 0o644, 0, b"yes");
        finish(&mut archive);
        unpack(&mut archive.as_slice(), Extraction::Requested(&|name| ["dir", "dir/main.tex"].contains(&name)), &inside).unwrap();
        assert_eq!(std::fs::read(inside.join("dir/main.tex")).unwrap(), b"yes");
        assert!(std::fs::symlink_metadata(inside.join("dir")).unwrap().is_dir());
        assert_eq!(std::fs::read_dir(&inside).unwrap().count(), 1);
        assert_eq!(std::fs::read_dir(&scratch.0).unwrap().count(), 1);
    }

    #[test]
    fn git_archive_refuses_a_collision_or_a_missing_regular_file() {
        let scratch = Scratch::new("history");
        let tar = scratch.0.join("history.tar");
        let old = scratch.0.join("old");
        let second = if cfg!(windows) { "chapter.tex" } else { "Chapter.tex" };
        let archive = archive_of(&[
            ("Chapter.tex".into(), b"old".to_vec()),
            (second.into(), b"unrelated".to_vec()),
        ]);
        std::fs::write(&tar, archive).unwrap();
        let error = crate::unpack_archive(&tar, &old).unwrap_err();
        assert!(error.to_string().contains(second), "{error}");
        assert_eq!(std::fs::read(old.join("Chapter.tex")).unwrap(), b"old");

        std::fs::write(&tar, archive_of(&[("../lost.tex".into(), b"missing".to_vec())])).unwrap();
        let error = crate::unpack_archive(&tar, &old).unwrap_err();
        assert!(error.to_string().contains("lost.tex"), "{error}");
        assert!(!scratch.0.join("lost.tex").exists());
    }

    /// A name this computer cannot hold (a long decomposed Korean title, as
    /// a Mac stores it) is left out, and so is a file that could only be
    /// written in part; the entries around them arrive.
    #[test]
    fn an_entry_that_cannot_be_written_leaves_the_others() {
        let scratch = Scratch::new("too-long");
        // Over ext4's 255 bytes and NTFS's 255 UTF-16 units alike.
        let long = format!("refs/{}.pdf", "\u{1112}\u{1161}\u{11ab}".repeat(90));
        let mut archive = Vec::new();
        append_file(&mut archive, "main.tex", 0o644, 0, b"main");
        append_file(&mut archive, &long, 0o644, 0, b"PDF");
        // A file with holes whose map of regions is damaged.
        let records = ["GNU.sparse.realsize=4096", "GNU.sparse.name=holes.dat"]
            .map(|record| {
                let length = (1..).find(|n: &usize| n.to_string().len() + record.len() + 2 == *n).unwrap();
                format!("{length} {record}\n")
            })
            .concat();
        append_entry(&mut archive, b"pax", b'x', 0o644, 0, records.as_bytes());
        append_entry(&mut archive, b"holes.dat", b'0', 0o644, 0, b"zz\n");
        append_file(&mut archive, "a.tex", 0o644, 0, b"a");
        finish(&mut archive);
        unpack(&mut archive.as_slice(), Extraction::Requested(&|_| true), &scratch.0).unwrap();
        assert_eq!(std::fs::read(scratch.0.join("main.tex")).unwrap(), b"main");
        assert_eq!(std::fs::read(scratch.0.join("a.tex")).unwrap(), b"a");
        assert!(std::fs::read(scratch.0.join(&long)).is_err());
        assert!(!scratch.0.join("holes.dat").exists(), "a file written in part is left out");
    }

    #[test]
    fn a_cut_or_damaged_archive_is_an_error() {
        let scratch = Scratch::new("cut");
        let archive = archive_of(&project());
        for cut in [BLOCK / 2, BLOCK + 3] {
            assert!(unpack(&mut &archive[..cut], Extraction::Requested(&|_| true), &scratch.0).is_err(), "cut at {cut}");
        }
        let mut damaged = archive;
        damaged[0] ^= 1;
        assert!(unpack(&mut damaged.as_slice(), Extraction::Requested(&|_| true), &scratch.0).is_err());
    }

    /// Both directions against the tar a Linux device runs, in each format
    /// it can be configured for, with a hard link and a file with a hole.
    #[cfg(unix)]
    #[test]
    fn the_devices_tar_agrees_in_both_directions() {
        use std::io::Write;
        use std::process::Command;
        let scratch = Scratch::new("device");
        let (sent, project_dir) = (scratch.0.join("sent"), scratch.0.join("project"));
        std::fs::create_dir_all(&sent).unwrap();
        let upload = scratch.0.join("upload.tar");
        std::fs::write(&upload, archive_of(&project())).unwrap();
        assert!(Command::new("tar").arg("-xf").arg(&upload).arg("-C").arg(&sent).status().unwrap().success());
        let mut files = project();
        for (name, data) in &files {
            assert_eq!(&std::fs::read(sent.join(name)).unwrap(), data, "{name}");
            let path = project_dir.join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, data).unwrap();
        }
        std::fs::hard_link(project_dir.join("논문.tex"), project_dir.join("같은 논문.tex")).unwrap();
        files.push(("같은 논문.tex".into(), files[0].1.clone()));
        let mut holes = vec![0; 1 << 20];
        holes[600_000..600_005].copy_from_slice(b"tail\n");
        let mut sparse = File::create(project_dir.join("구멍.dat")).unwrap();
        sparse.set_len(holes.len() as u64).unwrap();
        sparse.seek(SeekFrom::Start(600_000)).unwrap();
        sparse.write_all(b"tail\n").unwrap();
        files.push(("구멍.dat".into(), holes));
        for format in [&["--format=gnu"][..], &["--format=posix"], &["--format=posix", "--sparse"], &["--format=ustar"]] {
            let download = scratch.0.join("download.tar");
            let packed = Command::new("tar")
                .args(format)
                .arg("-cf")
                .arg(&download)
                .arg("-C")
                .arg(&project_dir)
                .args(files.iter().map(|(name, _)| name))
                .status()
                .unwrap();
            // ustar has no room for the long name; it is split at a `/`.
            assert!(packed.success(), "{format:?}");
            let received = scratch.0.join(format!("received{}", format.concat()));
            std::fs::create_dir_all(&received).unwrap();
            assert_unpacks(&std::fs::read(&download).unwrap(), &files, &received);
        }
    }

    #[test]
    fn truncated_at_entry_boundary_and_short_sparse_segments_fail() {
        let scratch = Scratch::new("r14-trunc-sparse");
        // Entry-boundary truncation (no zero end-of-archive block).
        let mut two = Vec::new();
        append_file(&mut two, "a.tex", 0o644, 0, b"hello a\n");
        append_file(&mut two, "b.tex", 0o644, 0, b"hello b\n");
        finish(&mut two);
        // 512 header + 512 data = 1024 bytes: cleanly cut between a.tex and b.tex.
        let truncated = &two[..2 * BLOCK];
        let err = unpack(&mut &truncated[..], Extraction::Requested(&|_| true), &scratch.0.join("req")).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::UnexpectedEof);
        let tar_path = scratch.0.join("trunc.tar");
        std::fs::write(&tar_path, truncated).unwrap();
        let err = crate::unpack_archive(&tar_path, &scratch.0.join("git")).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::UnexpectedEof);

        // Truncated GNU sparse segment payload (declares 100 bytes, only 5 present).
        let mut sparse = Vec::new();
        let pax = ["GNU.sparse.realsize=4096", "GNU.sparse.name=sparse.dat"]
            .map(|r| {
                let len = (1..).find(|n: &usize| n.to_string().len() + r.len() + 2 == *n).unwrap();
                format!("{len} {r}\n")
            })
            .concat();
        append_entry(&mut sparse, b"pax", b'x', 0o644, 0, pax.as_bytes());
        let mut payload = b"1\n0\n100\n".to_vec();
        payload.resize(BLOCK, 0);
        payload.extend_from_slice(b"hello");
        append_entry(&mut sparse, b"sparse.dat", b'0', 0o644, 0, &payload);
        finish(&mut sparse);
        let sparse_tar = scratch.0.join("sparse.tar");
        std::fs::write(&sparse_tar, &sparse).unwrap();
        let out_git = scratch.0.join("out-sparse-git");
        let err = crate::unpack_archive(&sparse_tar, &out_git).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::UnexpectedEof);
        assert!(!out_git.join("sparse.dat").exists(), "partial sparse file must be removed");
        // In Requested mode, the corrupt sparse file is also removed and never written zero-padded.
        let out_req = scratch.0.join("out-sparse-req");
        unpack(&mut sparse.as_slice(), Extraction::Requested(&|_| true), &out_req).unwrap();
        assert!(!out_req.join("sparse.dat").exists());
    }

    #[test]
    fn git_archive_rejects_symlinks_special_entries_and_case_colliding_dirs() {
        let scratch = Scratch::new("r14-git-strict");
        // Symlink entry (b'2') and FIFO entry (b'6') must fail with InvalidData.
        for kind in [b'2', b'3', b'4', b'6'] {
            let mut archive = Vec::new();
            append_file(&mut archive, "main.tex", 0o644, 0, b"\\input{macros}\n");
            append_entry(&mut archive, b"macros.tex", kind, 0o777, 0, b"");
            finish(&mut archive);
            let tar = scratch.0.join(format!("kind-{kind}.tar"));
            std::fs::write(&tar, archive).unwrap();
            let err = crate::unpack_archive(&tar, &scratch.0.join(format!("out-{kind}"))).unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::InvalidData, "kind {kind}: {err}");
        }
        // Directory entries (b'5') with consistent spelling succeed, while case-colliding
        // directory spellings fail when case-directory checking is active (Windows).
        let mut ok_archive = Vec::new();
        append_entry(&mut ok_archive, b"Sub/", b'5', 0o755, 0, b"");
        append_file(&mut ok_archive, "Sub/a.tex", 0o644, 0, b"a");
        append_file(&mut ok_archive, "Sub/b.tex", 0o644, 0, b"b");
        finish(&mut ok_archive);
        unpack_with_case_check(&mut ok_archive.as_slice(), Extraction::Git, &scratch.0.join("ok-dirs"), true).unwrap();

        let mut clash_archive = Vec::new();
        append_file(&mut clash_archive, "Sub/a.tex", 0o644, 0, b"a");
        append_file(&mut clash_archive, "sub/b.tex", 0o644, 0, b"b");
        finish(&mut clash_archive);
        let err = unpack_with_case_check(&mut clash_archive.as_slice(), Extraction::Git, &scratch.0.join("clash-dirs"), true)
            .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData, "{err}");

        // Unicode expansion siblings (straße/ vs strasse/) do NOT collide on NTFS.
        let mut sharp_s = Vec::new();
        append_file(&mut sharp_s, "straße/a.tex", 0o644, 0, b"a");
        append_file(&mut sharp_s, "strasse/b.tex", 0o644, 0, b"b");
        finish(&mut sharp_s);
        unpack_with_case_check(&mut sharp_s.as_slice(), Extraction::Git, &scratch.0.join("sharp-s"), true).unwrap();
    }
}
