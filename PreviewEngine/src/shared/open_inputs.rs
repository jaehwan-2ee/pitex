// Original Pitex record of the files that the engine opens itself.
// Copyright (c) 2026 Pitex contributors. SPDX-License-Identifier: AGPL-3.0-or-later
// The files the engine reads itself. A fork shares their offsets: the copy that
// runs on moves them, and the older process must find them where it left them.

use std::sync::Mutex;

static OPEN: Mutex<Vec<libc::c_int>> = Mutex::new(Vec::new());

pub fn opened(fd: libc::c_int) {
    OPEN.lock().unwrap_or_else(|poison| poison.into_inner()).push(fd);
}

pub fn closed(fd: libc::c_int) {
    OPEN.lock().unwrap_or_else(|poison| poison.into_inner()).retain(|&open| open != fd);
}

/// Taken before a fork, for `restore` when the older process runs again.
pub fn offsets() -> Vec<(libc::c_int, libc::off_t)> {
    let open = OPEN.lock().unwrap_or_else(|poison| poison.into_inner());
    open.iter().map(|&fd| (fd, unsafe { libc::lseek(fd, 0, libc::SEEK_CUR) })).collect()
}

/// The C library's buffer is part of the process and still fits these offsets.
pub fn restore(offsets: &[(libc::c_int, libc::off_t)]) {
    for &(fd, offset) in offsets {
        unsafe { libc::lseek(fd, offset, libc::SEEK_SET) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::CString;

    #[test]
    fn an_older_process_reads_a_file_to_its_end_after_its_copy_did() {
        let path = std::env::temp_dir().join(format!("pitex-open-inputs-{}", std::process::id()));
        let text: String = (0..3000).map(|n| format!("line {n}\n")).collect();
        std::fs::write(&path, &text).unwrap();
        unsafe {
            let name = CString::new(path.to_str().unwrap()).unwrap();
            let file = libc::fopen(name.as_ptr(), c"rb".as_ptr());
            assert!(!file.is_null());
            opened(libc::fileno(file));
            let mut read = Vec::new();
            for _ in 0..100 {
                read.push(libc::fgetc(file) as u8);
            }
            let kept = offsets();
            // A duplicate shares the offset, as the descriptor of a forked process does.
            let copy = libc::dup(libc::fileno(file));
            let mut rest = [0u8; 4096];
            while libc::read(copy, rest.as_mut_ptr().cast(), rest.len()) > 0 {}
            libc::close(copy);
            restore(&kept);
            loop {
                match libc::fgetc(file) {
                    libc::EOF => break,
                    byte => read.push(byte as u8),
                }
            }
            closed(libc::fileno(file));
            libc::fclose(file);
            let _ = std::fs::remove_file(&path);
            assert!(read == text.as_bytes(), "{} of {} bytes", read.len(), text.len());
        }
    }
}
