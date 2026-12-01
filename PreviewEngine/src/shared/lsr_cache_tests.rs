// Pitex-authored ls-R cache & lookup tests (AGPL-3.0-or-later).
use super::*;
use std::ffi::{CStr, CString};
use std::os::unix::ffi::OsStrExt;
use std::time::{SystemTime, UNIX_EPOCH};

#[test]
fn find_terminates_on_full_table_and_matches_mapped_cache_parity() {
    unsafe {
        // A completely full hash table (every cell offset != 0) must not infinite-loop on miss.
        let mut full_cells = [cell { hash: 1, offset: 1 }; 16];
        let mut entries_buf: [::core::ffi::c_char; 8] = [0, b'a' as i8, 0, 0, 0, 0, 0, 0];
        let mut full_table = table {
            hash: C2RustUnnamed_0 {
                pow: 4,
                count: 16,
                cells: full_cells.as_mut_ptr(),
            },
            entries: C2RustUnnamed {
                buffer: entries_buf.as_mut_ptr(),
                cap: entries_buf.len() as i32,
                len: entries_buf.len() as i32,
            },
        };
        let miss = CString::new("missing.sty").unwrap();
        assert!(find(&raw mut full_table, miss.as_ptr()).is_null());

        // Fresh parse vs mmap'd cache parity + invalidation + TOCTOU rejection.
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "pitex-lsr-provider-{}-{stamp}",
            std::process::id()
        ));
        let cache = root.join("cache");
        let lsr = root.join("ls-R");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(
            &lsr,
            b"./tex/latex/base:\narticle.cls\nbook.cls\n./tex/generic/foo:\nbar.tex\n",
        )
        .unwrap();

        let mut fresh = table {
            hash: C2RustUnnamed_0 {
                pow: 0,
                count: 0,
                cells: std::ptr::null_mut(),
            },
            entries: C2RustUnnamed {
                buffer: std::ptr::null_mut(),
                cap: 0,
                len: 0,
            },
        };
        init(&raw mut fresh);
        let lsr_bytes = lsr.as_os_str().as_bytes().to_vec();
        let pre_stamp = pitex_preview_engine::lsr_cache::stamp_path(&lsr_bytes).unwrap();
        let c_lsr = CString::new(lsr_bytes.as_slice()).unwrap();
        let raw_lsr = strdup(c_lsr.as_ptr());
        process_line(&raw mut fresh, raw_lsr);
        free(raw_lsr as *mut ::core::ffi::c_void);

        let cells = std::slice::from_raw_parts(
            fresh.hash.cells as *const u8,
            (1usize << fresh.hash.pow) * ::core::mem::size_of::<cell>(),
        );
        let entries = std::slice::from_raw_parts(
            fresh.entries.buffer as *const u8,
            fresh.entries.len as usize,
        );
        let inputs = vec![(lsr_bytes.clone(), pre_stamp)];
        if pitex_preview_engine::lsr_cache::save(
            &cache,
            &inputs,
            fresh.hash.pow,
            fresh.hash.count,
            cells,
            entries,
        ) {
            let mut env_bytes = lsr_bytes.clone();
            env_bytes.push(b'\n');
            let mapped = pitex_preview_engine::lsr_cache::try_load(&cache, Some(&env_bytes))
                .expect("mapped cache loads");
            let mut mapped_table = table {
                hash: C2RustUnnamed_0 {
                    pow: mapped.pow,
                    count: mapped.count,
                    cells: mapped.cells_ptr as *mut cell,
                },
                entries: C2RustUnnamed {
                    buffer: mapped.entries_ptr as *mut ::core::ffi::c_char,
                    cap: mapped.entries_len,
                    len: mapped.entries_len,
                },
            };
            for key in ["article.cls", "book.cls", "bar.tex", "notfound.sty"] {
                let ckey = CString::new(key).unwrap();
                let a = find(&raw mut fresh, ckey.as_ptr());
                let b = find(&raw mut mapped_table, ckey.as_ptr());
                assert_eq!(a.is_null(), b.is_null(), "presence mismatch for {key}");
                if !a.is_null() {
                    assert_eq!(CStr::from_ptr(a).to_bytes(), CStr::from_ptr(b).to_bytes());
                }
            }
            drop(mapped);

            // Mutating ls-R invalidates both try_load and save with the stale pre-parse stamp.
            std::fs::write(&lsr, b"./tex/latex/base:\narticle.cls\n").unwrap();
            assert!(pitex_preview_engine::lsr_cache::try_load(&cache, Some(&env_bytes)).is_none());
            assert!(!pitex_preview_engine::lsr_cache::save(
                &cache,
                &inputs,
                fresh.hash.pow,
                fresh.hash.count,
                cells,
                entries,
            ));
        }

        free(fresh.hash.cells as *mut ::core::ffi::c_void);
        free(fresh.entries.buffer as *mut ::core::ffi::c_void);
        let _ = std::fs::remove_dir_all(&root);
    }
}
