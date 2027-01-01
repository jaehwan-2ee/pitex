// Original Pitex ls-R hash-table cache: persists the parsed TeX Live file
// index under PITEX_PREVIEW_CACHE and maps it read-only across helper and
// engine processes so warm-cache sessions skip kpsewhich and ls-R parsing.
// Also finds files in the directories kpathsea searches without an ls-R.
// Copyright (c) 2026 Pitex contributors. SPDX-License-Identifier: AGPL-3.0-or-later

#[cfg(unix)]
mod unix {
    use std::cell::RefCell;
    use std::collections::{HashMap, HashSet};
    use std::ffi::{CString, OsStr, OsString};
    use std::fs::{self, OpenOptions};
    use std::io::Write;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    use std::os::unix::io::AsRawFd;
    use std::path::{Path, PathBuf};
    use std::ptr;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    fn cache_filename() -> &'static str {
        match crate::select_program(None) {
            "pdflatex" => "lsr-index-v5-pdflatex.bin",
            _ => "lsr-index-v5-xelatex.bin",
        }
    }

    const MAGIC: [u8; 8] = *b"PITXLSR5";
    const MAX_CACHE_BYTES: usize = 512 * 1024 * 1024;
    const MAX_POW: u32 = 26;
    /// shortcut: a recursive search path is read up to this many directories;
    /// raise it if a real tree is larger.
    const MAX_TREE_DIRS: usize = 20_000;
    const CELL_BYTES: usize = 16;
    const HEADER_BYTES: usize = 8 + 8 + 4 + 4 + 8 + 8 + 8 + 8 + (8 * 5 + 4 + 4 + 4);

    static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct FileStamp {
        pub dev: u64,
        pub ino: u64,
        pub size: u64,
        pub mtime_sec: i64,
        pub mtime_nsec: i64,
    }

    pub struct MappedLsrCache {
        base: *mut libc::c_void,
        map_len: usize,
        pub pow: i32,
        pub count: i32,
        pub cells_ptr: *const u8,
        pub entries_ptr: *const u8,
        pub entries_len: i32,
        pub lsr_env: Vec<u8>,
        /// The expanded search path for each file format.
        pub search: Vec<u8>,
    }

    impl Drop for MappedLsrCache {
        fn drop(&mut self) {
            if !self.base.is_null() && self.map_len > 0 {
                unsafe {
                    libc::munmap(self.base, self.map_len);
                }
            }
        }
    }

    fn arch_tag() -> u64 {
        (std::mem::size_of::<usize>() as u64)
            | ((std::mem::size_of::<libc::c_ulong>() as u64) << 8)
            | ((cfg!(target_endian = "little") as u64) << 16)
    }

    fn fnv1a_update(mut hash: u64, bytes: &[u8]) -> u64 {
        for &b in bytes {
            hash ^= b as u64;
            hash = hash.wrapping_mul(0x100000001b3);
        }
        hash
    }

    fn is_tex_env_key(key: &[u8]) -> bool {
        if key == b"TEXPRESSO_FD" {
            return false;
        }
        let base = key.split(|&b| b == b'_' || b == b'.').next().unwrap_or(key);
        key == b"PATH"
            || key == b"HOME"
            || base == b"WEB2C"
            || base == b"VARTEXFONTS"
            || base == b"OSFONTDIR"
            || base == b"SYSTEXMF"
            || key.starts_with(b"TEX")
            || key.starts_with(b"KPSE")
            || base.ends_with(b"FONTS")
            || base.ends_with(b"INPUTS")
            || key.ends_with(b"FONTS")
            || key.ends_with(b"INPUTS")
            || key == b"MAKETEX_MODE"
            || base == b"texmf"
            || base == b"PSHEADERS"
            || key.starts_with(b"SELFAUTO")
    }

    fn current_env_hash() -> u64 {
        let mut vars: Vec<(Vec<u8>, Vec<u8>)> = std::env::vars_os()
            .filter_map(|(k, v)| {
                let kb = k.as_bytes();
                is_tex_env_key(kb).then(|| (kb.to_vec(), v.as_bytes().to_vec()))
            })
            .collect();
        vars.sort_by(|a, b| a.0.cmp(&b.0));
        let mut hash = 0xcbf29ce484222325u64;
        for (k, v) in vars {
            hash = fnv1a_update(hash, &k);
            hash = fnv1a_update(hash, b"=");
            hash = fnv1a_update(hash, &v);
            hash = fnv1a_update(hash, &[0]);
        }
        hash
    }

    fn resolve_kpsewhich() -> Option<PathBuf> {
        let path_var = std::env::var_os("PATH")?;
        for dir in std::env::split_paths(&path_var) {
            let candidate = dir.join("kpsewhich");
            let Ok(meta) = fs::metadata(&candidate) else {
                continue;
            };
            if !meta.is_file() {
                continue;
            }
            let Ok(c_path) = CString::new(candidate.as_os_str().as_bytes()) else {
                continue;
            };
            if unsafe { libc::access(c_path.as_ptr(), libc::X_OK) == 0 } {
                return Some(candidate);
            }
        }
        None
    }

    fn stamp_of(path: &Path) -> Option<FileStamp> {
        let meta = fs::metadata(path).ok()?;
        if !meta.is_file() {
            return None;
        }
        Some(FileStamp {
            dev: meta.dev(),
            ino: meta.ino(),
            size: meta.size(),
            mtime_sec: meta.mtime(),
            mtime_nsec: meta.mtime_nsec(),
        })
    }

    pub fn stamp_path(path: &[u8]) -> Option<FileStamp> {
        stamp_of(Path::new(OsStr::from_bytes(path)))
    }

    fn read_u32(buf: &[u8], off: &mut usize) -> Option<u32> {
        let bytes: [u8; 4] = buf.get(*off..*off + 4)?.try_into().ok()?;
        *off += 4;
        Some(u32::from_le_bytes(bytes))
    }

    fn read_u64(buf: &[u8], off: &mut usize) -> Option<u64> {
        let bytes: [u8; 8] = buf.get(*off..*off + 8)?.try_into().ok()?;
        *off += 8;
        Some(u64::from_le_bytes(bytes))
    }

    fn read_i64(buf: &[u8], off: &mut usize) -> Option<i64> {
        let bytes: [u8; 8] = buf.get(*off..*off + 8)?.try_into().ok()?;
        *off += 8;
        Some(i64::from_le_bytes(bytes))
    }

    fn read_stamp(buf: &[u8], off: &mut usize) -> Option<FileStamp> {
        Some(FileStamp {
            dev: read_u64(buf, off)?,
            ino: read_u64(buf, off)?,
            size: read_u64(buf, off)?,
            mtime_sec: read_i64(buf, off)?,
            mtime_nsec: read_i64(buf, off)?,
        })
    }

    fn write_stamp(out: &mut Vec<u8>, s: FileStamp) {
        out.extend_from_slice(&s.dev.to_le_bytes());
        out.extend_from_slice(&s.ino.to_le_bytes());
        out.extend_from_slice(&s.size.to_le_bytes());
        out.extend_from_slice(&s.mtime_sec.to_le_bytes());
        out.extend_from_slice(&s.mtime_nsec.to_le_bytes());
    }

    fn align16(v: usize) -> usize {
        (v + 15) & !15
    }

    /// Maps the format-specific cache read-only if it is intact and every
    /// recorded input (`kpsewhich`, environment, and all `ls-R` files) matches.
    pub fn try_load(cache_dir: &Path, expected_lsr_env: Option<&[u8]>) -> Option<MappedLsrCache> {
        let path = cache_dir.join(cache_filename());
        let file = fs::File::open(&path).ok()?;
        let meta = file.metadata().ok()?;
        if !meta.is_file() {
            return None;
        }
        let file_len = usize::try_from(meta.len()).ok()?;
        if file_len < HEADER_BYTES || file_len > MAX_CACHE_BYTES {
            return None;
        }
        let base = unsafe {
            libc::mmap(
                ptr::null_mut(),
                file_len,
                libc::PROT_READ,
                libc::MAP_SHARED,
                file.as_raw_fd(),
                0,
            )
        };
        drop(file);
        if base == libc::MAP_FAILED || base.is_null() {
            return None;
        }
        let mut mapped = MappedLsrCache {
            base,
            map_len: file_len,
            pow: 0,
            count: 0,
            cells_ptr: ptr::null(),
            entries_ptr: ptr::null(),
            entries_len: 0,
            lsr_env: Vec::new(),
            search: Vec::new(),
        };
        let bytes = unsafe { std::slice::from_raw_parts(base as *const u8, file_len) };
        if bytes.get(0..8)? != MAGIC {
            return None;
        }
        let mut off = 8usize;
        if read_u64(bytes, &mut off)? != arch_tag() {
            return None;
        }
        let pow = read_u32(bytes, &mut off)?;
        let count = read_u32(bytes, &mut off)?;
        let entries_len = usize::try_from(read_u64(bytes, &mut off)?).ok()?;
        let cells_offset = usize::try_from(read_u64(bytes, &mut off)?).ok()?;
        let entries_offset = usize::try_from(read_u64(bytes, &mut off)?).ok()?;
        let env_hash = read_u64(bytes, &mut off)?;
        let kpse_stamp = read_stamp(bytes, &mut off)?;
        let kpse_path_len = read_u32(bytes, &mut off)? as usize;
        let lsr_count = read_u32(bytes, &mut off)? as usize;
        let search_len = read_u32(bytes, &mut off)? as usize;

        if pow < 1
            || pow > MAX_POW
            || count >= (1u32 << pow)
            || entries_len == 0
            || entries_len > i32::MAX as usize
        {
            return None;
        }
        if lsr_count == 0 || lsr_count > 1024 {
            return None;
        }
        let cells_bytes = (1usize << pow).checked_mul(CELL_BYTES)?;
        if cells_offset % 16 != 0
            || entries_offset % 16 != 0
            || cells_offset.checked_add(cells_bytes)? > entries_offset
            || entries_offset.checked_add(entries_len)? > file_len
        {
            return None;
        }
        let kpse_path_bytes = bytes.get(off..off.checked_add(kpse_path_len)?)?;
        off += kpse_path_len;
        mapped.search = bytes.get(off..off.checked_add(search_len)?)?.to_vec();
        off += search_len;

        if env_hash != current_env_hash() {
            return None;
        }
        let expected_list: Option<Vec<&[u8]>> = expected_lsr_env.map(|raw| {
            raw.split(|&b| b == b'\n')
                .filter(|s| !s.is_empty())
                .collect()
        });
        if expected_list.is_none() {
            let kpse = resolve_kpsewhich()?;
            if kpse.as_os_str().as_bytes() != kpse_path_bytes {
                return None;
            }
            if stamp_of(&kpse)? != kpse_stamp {
                return None;
            }
        } else if expected_list.as_ref().is_some_and(|list| list.len() != lsr_count) {
            return None;
        }

        let mut lsr_env = Vec::new();
        for idx in 0..lsr_count {
            let stamp = read_stamp(bytes, &mut off)?;
            let plen = read_u32(bytes, &mut off)? as usize;
            let pbytes = bytes.get(off..off.checked_add(plen)?)?;
            off += plen;
            if let Some(ref expected) = expected_list {
                if expected[idx] != pbytes {
                    return None;
                }
            }
            let p = Path::new(OsStr::from_bytes(pbytes));
            if stamp_of(p)? != stamp {
                return None;
            }
            lsr_env.extend_from_slice(pbytes);
            lsr_env.push(b'\n');
        }
        if off > cells_offset {
            return None;
        }
        let entries_slice = bytes.get(entries_offset..entries_offset + entries_len)?;
        if entries_slice[0] != 0 || entries_slice[entries_len - 1] != 0 {
            return None;
        }
        mapped.pow = pow as i32;
        mapped.count = i32::try_from(count).ok()?;
        mapped.cells_ptr = unsafe { (base as *const u8).add(cells_offset) };
        mapped.entries_ptr = unsafe { (base as *const u8).add(entries_offset) };
        mapped.entries_len = entries_len as i32;
        mapped.lsr_env = lsr_env;
        Some(mapped)
    }

    /// Atomically writes the parsed `ls-R` hash table to the format-specific cache.
    /// Each entry in `lsr_inputs` carries the file stamp observed *before* parsing;
    /// if any file changed during parsing, the write is skipped to avoid caching stale data.
    pub fn save(
        cache_dir: &Path,
        lsr_inputs: &[(Vec<u8>, FileStamp)],
        search: &[u8],
        pow: i32,
        count: i32,
        cells: &[u8],
        entries: &[u8],
    ) -> bool {
        if lsr_inputs.is_empty() || lsr_inputs.len() > 1024 {
            return false;
        }
        let Ok(pow_u32) = u32::try_from(pow) else {
            return false;
        };
        let Ok(count_u32) = u32::try_from(count) else {
            return false;
        };
        if pow_u32 < 1 || pow_u32 > MAX_POW || count_u32 >= (1u32 << pow_u32) {
            return false;
        }
        if cells.len() != (1usize << pow_u32) * CELL_BYTES {
            return false;
        }
        if entries.is_empty()
            || entries.len() > i32::MAX as usize
            || entries[0] != 0
            || entries[entries.len() - 1] != 0
        {
            return false;
        }
        let Some(kpse) = resolve_kpsewhich() else {
            return false;
        };
        let Some(kpse_stamp) = stamp_of(&kpse) else {
            return false;
        };
        let kpse_bytes = kpse.as_os_str().as_bytes();
        let Ok(kpse_path_len) = u32::try_from(kpse_bytes.len()) else {
            return false;
        };
        let Ok(search_len) = u32::try_from(search.len()) else {
            return false;
        };

        let mut meta_buf = Vec::new();
        meta_buf.extend_from_slice(kpse_bytes);
        meta_buf.extend_from_slice(search);
        for (pbytes, pre_stamp) in lsr_inputs {
            let Some(post_stamp) = stamp_of(Path::new(OsStr::from_bytes(pbytes))) else {
                return false;
            };
            if post_stamp != *pre_stamp {
                return false;
            }
            let Ok(plen) = u32::try_from(pbytes.len()) else {
                return false;
            };
            write_stamp(&mut meta_buf, *pre_stamp);
            meta_buf.extend_from_slice(&plen.to_le_bytes());
            meta_buf.extend_from_slice(pbytes);
        }

        let Some(cells_offset) = HEADER_BYTES
            .checked_add(meta_buf.len())
            .map(align16)
        else {
            return false;
        };
        let Some(entries_offset) = cells_offset.checked_add(cells.len()).map(align16) else {
            return false;
        };
        let Some(total_bytes) = entries_offset.checked_add(entries.len()) else {
            return false;
        };
        if total_bytes > MAX_CACHE_BYTES {
            return false;
        }
        let pad1 = cells_offset - (HEADER_BYTES + meta_buf.len());
        let pad2 = entries_offset - (cells_offset + cells.len());

        let mut header = Vec::with_capacity(HEADER_BYTES);
        header.extend_from_slice(&MAGIC);
        header.extend_from_slice(&arch_tag().to_le_bytes());
        header.extend_from_slice(&pow_u32.to_le_bytes());
        header.extend_from_slice(&count_u32.to_le_bytes());
        header.extend_from_slice(&(entries.len() as u64).to_le_bytes());
        header.extend_from_slice(&(cells_offset as u64).to_le_bytes());
        header.extend_from_slice(&(entries_offset as u64).to_le_bytes());
        header.extend_from_slice(&current_env_hash().to_le_bytes());
        write_stamp(&mut header, kpse_stamp);
        header.extend_from_slice(&kpse_path_len.to_le_bytes());
        header.extend_from_slice(&(lsr_inputs.len() as u32).to_le_bytes());
        header.extend_from_slice(&search_len.to_le_bytes());
        debug_assert_eq!(header.len(), HEADER_BYTES);

        if fs::create_dir_all(cache_dir).is_err() {
            return false;
        }
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp = cache_dir.join(format!("lsr-index-v5.{}.{}.tmp", std::process::id(), seq));
        let zeros = [0u8; 16];
        let write_ok = (|| -> std::io::Result<()> {
            let mut f = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&tmp)?;
            f.write_all(&header)?;
            f.write_all(&meta_buf)?;
            f.write_all(&zeros[..pad1])?;
            f.write_all(cells)?;
            f.write_all(&zeros[..pad2])?;
            f.write_all(entries)?;
            f.flush()?;
            Ok(())
        })();
        if write_ok.is_err() {
            let _ = fs::remove_file(&tmp);
            return false;
        }
        if fs::rename(&tmp, cache_dir.join(cache_filename())).is_err() {
            let _ = fs::remove_file(&tmp);
            return false;
        }
        for old in ["v1", "v2", "v3-pdflatex", "v3-xelatex", "v4-pdflatex", "v4-xelatex"] {
            let _ = fs::remove_file(cache_dir.join(format!("lsr-index-{old}.bin")));
        }
        true
    }

    /// One searched directory. `//` reads the whole tree below it once; without it
    /// a name is looked up in place.
    struct UserTree {
        root: PathBuf,
        recursive: bool,
        /// File name in lower case to every path with that name, in search order.
        files: HashMap<Vec<u8>, Vec<PathBuf>>,
        /// Directories read, with their times, to notice a later change.
        directories: Vec<(PathBuf, Option<(i64, i64)>)>,
    }

    fn directory_time(path: &Path) -> Option<(i64, i64)> {
        let meta = fs::metadata(path).ok()?;
        meta.is_dir().then(|| (meta.mtime(), meta.mtime_nsec()))
    }

    impl UserTree {
        fn read(root: PathBuf, recursive: bool) -> Self {
            let mut tree = Self { root, recursive, files: HashMap::new(), directories: Vec::new() };
            if !recursive { return tree; }
            let mut visited = HashSet::new();
            let mut pending = vec![tree.root.clone()];
            while let Some(directory) = pending.pop() {
                if tree.directories.len() >= MAX_TREE_DIRS { break; }
                tree.directories.push((directory.clone(), directory_time(&directory)));
                let Ok(meta) = fs::metadata(&directory) else { continue };
                if !visited.insert((meta.dev(), meta.ino())) { continue; }
                let Ok(entries) = fs::read_dir(&directory) else { continue };
                let mut entries: Vec<_> = entries.flatten().map(|entry| entry.path()).collect();
                entries.sort();
                let mut children = Vec::new();
                for path in entries {
                    let Some(name) = path.file_name().map(OsStrExt::as_bytes) else { continue };
                    // kpathsea never enters a hidden directory.
                    if name.starts_with(b".") { continue; }
                    let Ok(meta) = fs::metadata(&path) else { continue };
                    if meta.is_dir() {
                        children.push(path);
                    } else if meta.is_file() {
                        tree.files.entry(name.to_ascii_lowercase()).or_default().push(path);
                    }
                }
                pending.extend(children.into_iter().rev());
            }
            tree
        }

        fn find(&self, name: &[u8]) -> Option<PathBuf> {
            if !self.recursive {
                let path = self.root.join(OsStr::from_bytes(name));
                return path.is_file().then_some(path);
            }
            let base = name.rsplit(|&byte| byte == b'/').next()?;
            // Path::ends_with compares whole components, so `sub/a.sty` needs that folder.
            self.files.get(&base.to_ascii_lowercase())?.iter().find(|path| {
                path.strip_prefix(&self.root).is_ok_and(|relative| relative.ends_with(OsStr::from_bytes(name))) && path.is_file()
            }).cloned()
        }

        /// kpathsea's second search, without regard to case in the file name.
        fn find_ignoring_case(&self, name: &[u8]) -> Option<PathBuf> {
            let at = name.iter().rposition(|&byte| byte == b'/').map_or(0, |slash| slash + 1);
            let (folder, base) = (Path::new(OsStr::from_bytes(&name[..at])), &name[at..]);
            let matches = |path: &Path| {
                path.strip_prefix(&self.root).ok().is_some_and(|relative| {
                    relative.file_name().is_some_and(|found| found.as_bytes().eq_ignore_ascii_case(base))
                        && relative.parent().is_some_and(|parent| parent.ends_with(folder))
                }) && path.is_file()
            };
            if !self.recursive {
                let entries = fs::read_dir(self.root.join(folder)).ok()?;
                return entries.flatten().map(|entry| entry.path()).filter(|path| matches(path)).min();
            }
            self.files.get(&base.to_ascii_lowercase())?.iter().find(|path| matches(path)).cloned()
        }
    }

    // Expand the formats used by the driver in the same kpsewhich call as
    // ls-R. Keep their paths separate: TEXINPUTS does not apply to fonts.
    const FORMATS: &[(&str, &str)] = &[
        ("tex", "TEXINPUTS"), ("tfm", "TFMFONTS"), ("bib", "BIBINPUTS"),
        ("bst", "BSTINPUTS"), ("vf", "VFFONTS"), ("map", "TEXFONTMAPS"),
        ("afm", "AFMFONTS"), (".ttf", "TTFONTS"), (".otf", "OPENTYPEFONTS"),
        (".pfb", "T1FONTS"), (".enc", "ENCFONTS"), ("ofm", "OFMFONTS"),
        ("ovf", "OVFFONTS"), (".sfd", "SFDFONTS"), ("cmap", "CMAPFONTS"),
        ("pk", "PKFONTS"), (".pro", "TEXPSHEADERS"),
        // dvipdfmx.cfg and the files it includes.
        ("other text files", "DVIPDFMXINPUTS"),
    ];

    /// Sentinel path element placed between variables in `index_command`.
    /// Wrapped in colons so kpathsea does not distribute brace expansion across it,
    /// and distinct from kpathsea syntax (`!!`) that can legitimately appear in `TEXINPUTS`.
    const FORMAT_SEP: &str = "\x1fPITEX_FMT\x1f";

    pub fn kpse_args() -> [&'static str; 2] {
        match crate::select_program(None) {
            "pdflatex" => ["-engine=pdftex", "-progname=pdflatex"],
            _ => ["-engine=xetex", "-progname=xelatex"],
        }
    }

    pub fn index_command() -> CString {
        let mut variables = FORMATS.iter().map(|(_, var)| format!("${var}")).collect::<Vec<_>>();
        variables.push("$texmf_casefold_search".into());
        let joined = variables.join(&format!(":{FORMAT_SEP}:"));
        CString::new(format!("kpsewhich --all {} -expand-braces='{}' ls-R",
            kpse_args().join(" "), joined)).unwrap()
    }

    /// An empty path component asks kpathsea to splice in the default path.
    /// Brace expansion alone leaves the component empty for an environment override.
    pub fn expand_defaults(search: &[u8]) -> Option<Vec<u8>> {
        let mut paths = Vec::new();
        let mut raw = search.split(|&c| c == b':');
        for (format, _) in FORMATS {
            let mut parts = Vec::new();
            for part in raw.by_ref() {
                if part == FORMAT_SEP.as_bytes() { break; }
                parts.push(part);
            }
            if parts.is_empty() { return None; }
            if parts.iter().any(|part| part.is_empty() || part.starts_with(b"$")) {
                let result = std::process::Command::new("kpsewhich")
                    .args(kpse_args()).arg(format!("--show-path={format}")).output().ok()?;
                if !result.status.success() { return None; }
                paths.extend_from_slice(result.stdout.strip_suffix(b"\n").unwrap_or(&result.stdout));
            } else {
                paths.extend_from_slice(&parts.join(&b':'));
            }
            paths.push(b'\n');
        }
        // Building the format still needs the distribution's own directory
        // order when the document replaces TEXINPUTS, e.g. for fonttext.cfg.
        let prog_texinputs = match crate::select_program(None) {
            "pdflatex" => "TEXINPUTS_pdflatex",
            _ => "TEXINPUTS_xelatex",
        };
        if std::env::var_os("TEXINPUTS").is_some()
            || std::env::var_os(prog_texinputs).is_some()
        {
            let result = std::process::Command::new("kpsewhich")
                .args(kpse_args())
                .arg("--show-path=tex")
                .env_remove("TEXINPUTS")
                .env_remove(prog_texinputs)
                .output()
                .ok()?;
            if !result.status.success() { return None; }
            paths.extend_from_slice(result.stdout.strip_suffix(b"\n").unwrap_or(&result.stdout));
        }
        paths.push(b'\n');
        paths.extend_from_slice(raw.next().unwrap_or_default());
        Some(paths)
    }

    struct SearchDir {
        root: PathBuf,
        recursive: bool,
        indexed: bool,
        tree: std::cell::OnceCell<UserTree>,
    }

    impl SearchDir {
        fn contains(&self, file: &Path) -> bool {
            self.recursive && file.starts_with(&self.root) || file.parent() == Some(&self.root)
        }
    }

    struct FormatPath {
        dirs: Vec<SearchDir>,
        /// Number of leading entries in `dirs` that appear ahead of `.` (CWD),
        /// or `None` when the path leaves the working folder out.
        before_cwd: Option<usize>,
    }

    /// The names in one folder of the project, by their lower case.
    struct Listing {
        time: (i64, i64),
        /// A folder that has just changed can change again within the same tick.
        settled: bool,
        names: HashMap<Vec<u8>, Vec<OsString>>,
    }

    impl Listing {
        fn read(folder: &Path, time: (i64, i64)) -> Self {
            let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
            let changed = Duration::new(time.0.max(0) as u64, time.1.clamp(0, 999_999_999) as u32);
            // A file system without nanoseconds counts whole or even seconds.
            let tick = Duration::from_millis(if time.1 == 0 { 2000 } else { 50 });
            let mut names: HashMap<Vec<u8>, Vec<OsString>> = HashMap::new();
            for entry in fs::read_dir(folder).into_iter().flatten().flatten() {
                let name = entry.file_name();
                names.entry(name.as_bytes().to_ascii_lowercase()).or_default().push(name);
            }
            Self { time, settled: now > changed + tick, names }
        }
    }

    pub struct UserTrees {
        paths: HashMap<&'static str, FormatPath>,
        format_dirs: Vec<SearchDir>,
        /// kpathsea's texmf_casefold_search.
        casefold: bool,
        /// LaTeX asks for many files that the project does not have.
        listings: RefCell<HashMap<PathBuf, Listing>>,
    }

    impl UserTrees {
        pub fn read(search: &[u8]) -> Self {
            let directories = |line: &[u8]| {
                let mut folders = Vec::new();
                let mut before_cwd: Option<usize> = None;
                for item in line.split(|&c| c == b':') {
                    let mut path = item.strip_prefix(b"!!").unwrap_or(item);
                    while path.len() > 1 && path.ends_with(b"/") { path = &path[..path.len() - 1]; }
                    let recursive = item.ends_with(b"//");
                    if path.is_empty() { continue; }
                    if path == b"." && !recursive {
                        before_cwd.get_or_insert(folders.len());
                        continue;
                    }
                    if path == b"." && recursive {
                        before_cwd.get_or_insert(folders.len());
                    }
                    folders.push(SearchDir {
                        root: PathBuf::from(OsStr::from_bytes(path)),
                        recursive,
                        indexed: item.starts_with(b"!!"),
                        tree: std::cell::OnceCell::new(),
                    });
                }
                FormatPath { before_cwd, dirs: folders }
            };
            let mut lines = search.split(|&c| c == b'\n');
            let paths = FORMATS.iter().zip(&mut lines)
                .map(|((format, _), line)| (format.trim_start_matches('.'), directories(line)))
                .collect();
            let format_dirs = lines.next().map(|line| directories(line).dirs).unwrap_or_default();
            // kpathsea takes any other value for yes; a variable without a value stays as it is.
            let casefold = lines.next()
                .is_none_or(|value| !value.starts_with(b"0") && !value.starts_with(b"f") && !value.starts_with(b"$"));
            Self { paths, format_dirs, casefold, listings: RefCell::default() }
        }

        fn format_entry(&self, name: &[u8], extension: Option<&str>) -> Option<&FormatPath> {
            let ext = extension.map(|s| s.trim_start_matches('.')).or_else(|| {
                Path::new(OsStr::from_bytes(name)).extension()?.to_str()
            }).unwrap_or_default().to_ascii_lowercase();
            let format = match ext.as_str() {
                // mktexpk names a font by its resolution: bbm10.600pk.
                size if size.len() > 2 && size.ends_with("pk") && size[..size.len() - 2].bytes().all(|c| c.is_ascii_digit()) => "pk",
                "sty" | "cls" | "fd" | "aux" | "bbl" | "def" | "clo" | "ldf" | "ltx"
                | "bbx" | "cbx" | "lbx" => "tex",
                "ttc" | "dfont" => "ttf",
                "pfa" => "pfb",
                _ => &ext,
            };
            self.paths.get(format)
        }

        fn format_path(&self, name: &[u8], extension: Option<&str>) -> Option<&[SearchDir]> {
            self.format_entry(name, extension).map(|entry| entry.dirs.as_slice())
        }

        fn folders_entry(&self, name: &[u8], extension: Option<&str>) -> Option<&FormatPath> {
            self.format_entry(name, extension)
                .or_else(|| self.paths.get("tex"))
        }

        fn folders(&self, name: &[u8], extension: Option<&str>) -> &[SearchDir] {
            self.folders_entry(name, extension)
                .map(|entry| entry.dirs.as_slice())
                .unwrap_or_default()
        }

        /// ls-R covers the whole installation. Only formats whose paths we
        /// know can be filtered here. Other engine resources use their own lookup.
        /// When the caller opens a file with an explicit TeX format (e.g., `TTBC_FILE_FORMAT_TEX`),
        /// pass `Some("tex")` so `.cmap`/`.enc`/`.bib`/`.map` files under `tex/` are accepted.
        pub fn accepts_indexed(&self, path: &Path, extension: Option<&str>) -> bool {
            self.format_path(path.as_os_str().as_bytes(), extension)
                .is_none_or(|folders| folders.iter().any(|dir| dir.contains(path)))
        }

        /// When several ls-R entries have the same leaf, keep the earliest
        /// directory on that file type's path, even across different databases.
        pub fn precedes(&self, candidate: &Path, existing: &Path) -> bool {
            let folders = self.folders(existing.as_os_str().as_bytes(), None);
            let rank = |file: &Path| folders.iter().chain(&self.format_dirs)
                .position(|dir| dir.contains(file)).unwrap_or(usize::MAX);
            rank(candidate) < rank(existing)
        }

        /// Whether kpathsea looks for `name` in the working folder. A path that
        /// could not be read counts as the default one, which holds `.`.
        pub fn searches_cwd(&self, name: &[u8]) -> bool {
            [b"/" as &[u8], b"./", b"../"].iter().any(|start| name.starts_with(start))
                || self.format_entry(name, None)
                    .is_none_or(|entry| entry.dirs.is_empty() || entry.before_cwd.is_some())
        }

        /// The file that kpathsea takes in a project folder for a name that is not
        /// there as written: only the last component may have other letter case.
        pub fn other_case(&self, name: &[u8]) -> Option<PathBuf> {
            let path = Path::new(OsStr::from_bytes(name));
            if !self.casefold || name.ends_with(b"/") || path.is_file() { return None; }
            // pdfLaTeX hands the name as written to epstopdf, which does not find the file.
            let eps = path.extension().is_some_and(|extension| extension.eq_ignore_ascii_case("eps"));
            if eps && crate::select_program(None) == "pdflatex" { return None; }
            let (folder, wanted) = (path.parent()?, path.file_name()?.as_bytes().to_ascii_lowercase());
            let place = if folder.as_os_str().is_empty() { Path::new(".") } else { folder };
            let time = directory_time(place)?;
            let mut listings = self.listings.borrow_mut();
            if !listings.get(place).is_some_and(|listing| listing.settled && listing.time == time) {
                listings.insert(place.to_path_buf(), Listing::read(place, time));
            }
            listings.get(place)?.names.get(&wanted)?.iter()
                .map(|found| folder.join(found)).find(|found| found.is_file())
        }

        /// kpathsea ignores letter case within one directory of the path before
        /// it goes on to the next.
        fn find_in(&self, dir: &SearchDir, name: &[u8]) -> Option<PathBuf> {
            let tree = dir.tree.get_or_init(|| UserTree::read(dir.root.clone(), dir.recursive));
            tree.find(name).or_else(|| self.casefold.then(|| tree.find_ignoring_case(name)).flatten())
        }

        /// Searches only directories appearing ahead of `.` (CWD) in kpathsea's path.
        pub fn find_before_cwd(&self, name: &[u8], extension: Option<&str>, system: impl FnOnce() -> Option<PathBuf>) -> Option<PathBuf> {
            if name.is_empty() || [b"/" as &[u8], b"./", b"../"].iter().any(|start| name.starts_with(start)) { return None; }
            let entry = self.folders_entry(name, extension)?;
            let prefix = &entry.dirs[..entry.before_cwd.unwrap_or(entry.dirs.len())];
            if prefix.is_empty() { return None; }
            let system = system();
            for dir in prefix {
                if let Some(path) = system.as_ref().filter(|path| dir.contains(path) && path.is_file()) {
                    return Some(path.clone());
                }
                if !dir.indexed {
                    if let Some(path) = self.find_in(dir, name) { return Some(path); }
                }
            }
            None
        }

        /// Return None when the ls-R entry comes first. A disk search only
        /// walks a subtree when kpathsea put // on that particular directory.
        pub fn find(&self, name: &[u8], extension: Option<&str>, system: impl FnOnce() -> Option<PathBuf>) -> Option<PathBuf> {
            if name.is_empty() || [b"/" as &[u8], b"./", b"../"].iter().any(|start| name.starts_with(start)) { return None; }
            let system = system();
            let folders = self.folders(name, extension);
            for dir in folders {
                if system.as_ref().is_some_and(|path| dir.contains(path) && (dir.indexed || path.is_file())) { return None; }
                if !dir.indexed {
                    if let Some(path) = self.find_in(dir, name) { return Some(path); }
                }
            }
            None
        }

        pub fn refresh(&mut self) {
            let changed = self.paths.values().flat_map(|entry| &entry.dirs)
                .filter_map(|dir| dir.tree.get())
                .flat_map(|tree| &tree.directories)
                .any(|(path, time)| directory_time(path) != *time);
            if changed {
                // A recursive root can overlap several format-specific directories.
                for dir in self.paths.values_mut().flat_map(|entry| &mut entry.dirs) {
                    dir.tree.take();
                }
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn temp_dir(tag: &str) -> PathBuf {
            let stamp = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let dir = std::env::temp_dir().join(format!(
                "pitex-lsr-cache-{tag}-{}-{stamp}",
                std::process::id()
            ));
            fs::create_dir_all(&dir).unwrap();
            dir
        }

        #[test]
        fn round_trip_mmap_invalidates_on_lsr_change_and_rejects_corruption() {
            if resolve_kpsewhich().is_none() {
                return;
            }
            let root = temp_dir("rt");
            let cache = root.join("cache");
            let lsr = root.join("ls-R");
            fs::write(&lsr, b"./tex/latex/base:\narticle.cls\n").unwrap();
            let lsr_bytes = lsr.as_os_str().as_bytes().to_vec();
            let pre_stamp = stamp_path(&lsr_bytes).unwrap();

            let pow = 4i32;
            let mut cells = vec![0u8; (1usize << pow) * CELL_BYTES];
            cells[0..8].copy_from_slice(&42u64.to_le_bytes());
            cells[8..16].copy_from_slice(&32u64.to_le_bytes());
            let entries = b"\0/usr/share/texmf/tex/latex/base/article.cls\0".to_vec();
            let inputs = vec![(lsr_bytes.clone(), pre_stamp)];
            assert!(save(&cache, &inputs, b".:/home/a/texmf/tex/latex//\n", pow, 1, &cells, &entries));

            let mapped = try_load(&cache, None).expect("warm cache hit");
            assert_eq!(mapped.pow, pow);
            assert_eq!(mapped.count, 1);
            assert_eq!(mapped.entries_len, entries.len() as i32);
            let mapped_cells =
                unsafe { std::slice::from_raw_parts(mapped.cells_ptr, cells.len()) };
            let mapped_entries =
                unsafe { std::slice::from_raw_parts(mapped.entries_ptr, entries.len()) };
            assert_eq!(mapped_cells, cells.as_slice());
            assert_eq!(mapped_entries, entries.as_slice());
            let mut expected_env = lsr_bytes.clone();
            expected_env.push(b'\n');
            assert_eq!(mapped.lsr_env, expected_env);
            assert_eq!(mapped.search, b".:/home/a/texmf/tex/latex//\n");
            assert!(try_load(&cache, Some(&expected_env)).is_some());
            assert!(try_load(&cache, Some(b"/other/ls-R\n")).is_none());
            drop(mapped);

            // Modifying ls-R invalidates the cache and also makes save() refuse a stale pre-stamp.
            fs::write(&lsr, b"./tex/latex/base:\narticle.cls\nbook.cls\n").unwrap();
            assert!(try_load(&cache, None).is_none());
            assert!(try_load(&cache, Some(&expected_env)).is_none());
            assert!(!save(&cache, &inputs, b"", pow, 1, &cells, &entries));

            // Full hash table (count == 1 << pow) is refused by both save and try_load.
            let fresh_stamp = stamp_path(&lsr_bytes).unwrap();
            let fresh_inputs = vec![(lsr_bytes, fresh_stamp)];
            assert!(!save(&cache, &fresh_inputs, b"", pow, 1 << pow, &cells, &entries));
            assert!(save(&cache, &fresh_inputs, b"", pow, 1, &cells, &entries));
            let bin_path = cache.join(cache_filename());
            let good = fs::read(&bin_path).unwrap();

            let mut full_count = good.clone();
            full_count[20..24].copy_from_slice(&(1u32 << pow).to_le_bytes());
            fs::write(&bin_path, &full_count).unwrap();
            assert!(try_load(&cache, None).is_none());

            let mut bad_magic = good.clone();
            bad_magic[0] = b'X';
            fs::write(&bin_path, &bad_magic).unwrap();
            assert!(try_load(&cache, None).is_none());

            fs::write(&bin_path, &good[..good.len() / 2]).unwrap();
            assert!(try_load(&cache, None).is_none());

            let mut bad_sentinel = good.clone();
            *bad_sentinel.last_mut().unwrap() = b'Z';
            fs::write(&bin_path, &bad_sentinel).unwrap();
            assert!(try_load(&cache, None).is_none());

            // R14L-28: env_hash mismatch must be rejected even when expected_lsr_env matches.
            let mut bad_env = good.clone();
            let stored_hash = u64::from_le_bytes(bad_env[48..56].try_into().unwrap());
            bad_env[48..56].copy_from_slice(&(stored_hash ^ 1).to_le_bytes());
            fs::write(&bin_path, &bad_env).unwrap();
            assert!(try_load(&cache, None).is_none());
            assert!(try_load(&cache, Some(&expected_env)).is_none());

            let _ = fs::remove_dir_all(&root);
        }

        #[test]
        fn tex_env_keys_cover_program_qualified_vars_and_exclude_ipc_fd() {
            assert!(is_tex_env_key(b"BIBINPUTS_pdflatex"));
            assert!(is_tex_env_key(b"BSTINPUTS_pdflatex"));
            assert!(is_tex_env_key(b"TFMFONTS_pdflatex"));
            assert!(is_tex_env_key(b"OPENTYPEFONTS_xelatex"));
            assert!(is_tex_env_key(b"ENCFONTS_xelatex"));
            assert!(is_tex_env_key(b"PSHEADERS_pdflatex"));
            assert!(is_tex_env_key(b"TEXINPUTS_pdflatex"));
            assert!(is_tex_env_key(b"texmf_casefold_search"));
            assert!(!is_tex_env_key(b"TEXPRESSO_FD"));
            assert!(!is_tex_env_key(b"PITEX_PREVIEW_LS_R"));
            assert!(!is_tex_env_key(b"PITEX_PREVIEW_SEARCH"));
            assert!(!is_tex_env_key(b"UNRELATED_VAR"));
        }

        #[test]
        fn expand_defaults_handles_bare_bang_bang_without_shifting_formats() {
            if resolve_kpsewhich().is_none() {
                return;
            }
            let sep = format!(":{FORMAT_SEP}:");
            let mut raw = String::from("/dir_a:!!:/dir_b");
            for (idx, _) in FORMATS.iter().enumerate().skip(1) {
                raw.push_str(&sep);
                raw.push_str(&format!("/fmt{idx}"));
            }
            raw.push_str(&format!("{sep}0"));
            let expanded = expand_defaults(raw.as_bytes()).expect("expand_defaults succeeds");
            assert!(!UserTrees::read(&expanded).casefold, "texmf_casefold_search comes last");
            let lines: Vec<&[u8]> = expanded.split(|&b| b == b'\n').collect();
            assert!(lines.len() >= FORMATS.len());
            assert_eq!(lines[0], b"/dir_a:!!:/dir_b");
            assert_eq!(lines[1], b"/fmt1");
            assert_eq!(lines[FORMATS.len() - 1], format!("/fmt{}", FORMATS.len() - 1).as_bytes());

            // Bare `!!:` at the start of TEXINPUTS also expands without failing.
            let mut bang_raw = String::from("!!:");
            for (idx, _) in FORMATS.iter().enumerate().skip(1) {
                bang_raw.push_str(&sep);
                bang_raw.push_str(&format!("/fmt{idx}"));
            }
            let expanded = expand_defaults(bang_raw.as_bytes()).expect("bare !!: expands");
            let lines: Vec<&[u8]> = expanded.split(|&b| b == b'\n').collect();
            assert!(lines.len() >= FORMATS.len());
            assert_eq!(lines[1], b"/fmt1");
        }
    }
}

#[cfg(unix)]
pub use unix::{expand_defaults, index_command, kpse_args, save, stamp_path, try_load, FileStamp, MappedLsrCache, UserTrees};
