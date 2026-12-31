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
            b"",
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
                b"",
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

#[test]
fn indexed_files_must_belong_to_their_formats_search_path() {
    use pitex_preview_engine::lsr_cache::UserTrees;
    use std::path::Path;
    let trees = UserTrees::read(
        b"!!/dist/tex/latex//:!!/dist/flat\n!!/dist/fonts/tfm//\n!!/dist/bibtex/bib//\n\n\n!!/dist/fonts/map//\n\n\n\n\n!!/dist/fonts/enc//\n\n\n\n!!/dist/fonts/cmap//",
    );
    assert!(trees.accepts_indexed(Path::new("/dist/tex/latex/base/article.cls"), None));
    assert!(trees.accepts_indexed(Path::new("/dist/flat/custom.sty"), None));
    assert!(!trees.accepts_indexed(Path::new("/dist/flat/sub/custom.sty"), None));
    assert!(!trees.accepts_indexed(Path::new("/dist/fonts/map/dvips/base14flags.tex"), None));
    assert!(trees.accepts_indexed(Path::new("/dist/fonts/tfm/public/cmr10.tfm"), None));
    assert!(!trees.accepts_indexed(Path::new("/dist/tex/latex/cmr10.tfm"), None));
    assert!(trees.accepts_indexed(Path::new("/dist/web2c/texmf.cnf"), None));
    // R14L-27: TeX-format opens of .cmap/.enc/.bib/.map under tex/ must use TEXINPUTS.
    assert!(!trees.accepts_indexed(Path::new("/dist/tex/latex/cmap/t1.cmap"), None));
    assert!(trees.accepts_indexed(Path::new("/dist/tex/latex/cmap/t1.cmap"), Some("tex")));
    assert!(!trees.accepts_indexed(Path::new("/dist/tex/latex/cjk/CJK.enc"), None));
    assert!(trees.accepts_indexed(Path::new("/dist/tex/latex/cjk/CJK.enc"), Some("tex")));
    assert!(trees.accepts_indexed(Path::new("/dist/tex/latex/pkg/data.bib"), Some("tex")));
    assert!(trees.accepts_indexed(Path::new("/dist/tex/latex/pkg/data.map"), Some("tex")));
    assert!(!trees.accepts_indexed(Path::new("/dist/fonts/enc/dvips/8r.enc"), Some("tex")));
    assert!(trees.accepts_indexed(Path::new("/dist/fonts/enc/dvips/8r.enc"), Some("enc")));
    let restricted = UserTrees::read(b"/empty");
    assert!(!restricted.accepts_indexed(Path::new("/dist/tex/latex/base/article.cls"), None));
    assert!(!restricted.accepts_indexed(Path::new("/dist/tex/latex/cmap/t1.cmap"), Some("tex")));
    assert!(!restricted.accepts_indexed(Path::new("/dist/tex/latex/graphics/graphics.cfg"), Some("tex")));
}

#[test]
fn user_trees_follow_kpathsea_order_and_notice_new_files() {
    use pitex_preview_engine::lsr_cache::UserTrees;
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = std::env::temp_dir().join(format!("pitex-user-trees-{}-{stamp}", std::process::id()));
    let put = |path: &str| {
        let path = root.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, b"x").unwrap();
    };
    for path in [
        "home/tex/plain/a.sty",
        "home/tex/latex/pkg/a.sty",
        "home/tex/generic/g.sty",
        "home/doc/latex/only-doc.sty",
        "home/.git/hidden.sty",
        "home/fonts/tfm/f.tfm",
        "home/fonts/tfm/wrong.sty",
        "home/unsearched/lost.sty",
        "home/tex/latex/other.tfm",
        "first/deep/er/a.sty",
        "first/deep/er/b.sty",
        "flat/c.sty",
        "flat/sub/d.sty",
        "last/e.sty",
        "system/ls-R",
    ] {
        put(path);
    }
    let at = |path: &str| Some(root.join(path));
    let r = root.display();
    let search = format!(
        "{r}/first//:.:{r}/flat:{r}/home/tex/latex//:!!{r}/system/tex/latex//:{r}/home/tex/generic//:!!{r}/system/tex/generic//:{r}/home/tex///:!!{r}/system/tex///:{r}/last//\n{r}/home/fonts/tfm//"
    );
    let mut trees = UserTrees::read(search.as_bytes());
    let missing = || None;
    assert_eq!(trees.find(b"a.sty", None, missing), at("first/deep/er/a.sty"), "TEXINPUTS precedes TEXMFHOME");
    assert_eq!(trees.find(b"er/b.sty", None, missing), at("first/deep/er/b.sty"));
    assert_eq!(trees.find(b"other/b.sty", None, missing), None);
    assert_eq!(trees.find(b"c.sty", None, missing), at("flat/c.sty"));
    assert_eq!(trees.find(b"sub/d.sty", None, missing), at("flat/sub/d.sty"));
    assert_eq!(trees.find(b"d.sty", None, missing), None, "without // a folder's subfolders are not searched");
    assert_eq!(trees.find(b"f.tfm", None, missing), at("home/fonts/tfm/f.tfm"));
    assert_eq!(trees.find(b"other.tfm", None, missing), None);
    assert_eq!(trees.find(b"wrong.sty", None, missing), None);
    assert_eq!(trees.find(b"lost.sty", None, missing), None);
    assert_eq!(trees.find(b"e.sty", None, missing), at("last/e.sty"));
    let system_has = |path: &'static str| move || at(path);
    assert_eq!(trees.find(b"e.sty", None, system_has("system/tex/plain/e.sty")), None, "the system trees come before this entry");
    assert_eq!(trees.find(b"g.sty", None, system_has("system/tex/generic/g.sty")), at("home/tex/generic/g.sty"));
    assert_eq!(trees.find(b"g.sty", None, system_has("system/tex/latex/g.sty")), None, "tex/latex precedes tex/generic in every tree");
    assert_eq!(trees.find(b"G.sty", None, missing), at("home/tex/generic/g.sty"), "case is ignored when nothing else matches");
    // A disk that ignores letter case, as on macOS, finds the file under the name asked for.
    let asked = if root.join("flat/sub/D.STY").is_file() { "flat/sub/D.STY" } else { "flat/sub/d.sty" };
    assert_eq!(trees.find(b"sub/D.STY", None, missing), at(asked));
    assert_eq!(trees.find(b"G.sty", None, system_has("system/tex/latex/G.sty")), None);
    for name in [b"only-doc.sty" as &[u8], b"hidden.sty", b"ls-R", b"./c.sty"] {
        assert_eq!(trees.find(name, None, missing), None);
    }

    std::fs::remove_dir_all(root.join("first")).unwrap();
    put("home/tex/latex/new/new.sty");
    trees.refresh();
    assert_eq!(trees.find(b"a.sty", None, missing), at("home/tex/latex/pkg/a.sty"), "tex/latex precedes tex/plain");
    assert_eq!(trees.find(b"new.sty", None, missing), at("home/tex/latex/new/new.sty"));
    put("first/deep/again.sty");
    trees.refresh();
    assert_eq!(trees.find(b"again.sty", None, missing), at("first/deep/again.sty"), "a tree that appears later");

    // Without TEXINPUTS, kpsewhich lists the default path, which is not a user entry.
    let search = format!(".:{r}/home/tex/latex//:!!{r}/system/tex/latex//:{r}/home/tex///:!!{r}/system/tex///");
    let trees = UserTrees::read(search.as_bytes());
    assert_eq!(trees.find(b"a.sty", None, missing), at("home/tex/latex/pkg/a.sty"));
    assert_eq!(trees.find(b"c.sty", None, missing), None);
    assert_eq!(trees.find_before_cwd(b"a.sty", None, missing), None, "nothing precedes .");

    // R14L-29: a stale ls-R entry in a non-!! tree must fall back to disk search.
    assert_eq!(
        trees.find(b"a.sty", None, system_has("home/tex/latex/stale/a.sty")),
        at("home/tex/latex/pkg/a.sty"),
        "stale ls-R entry on non-!! tree falls back to disk"
    );
    // An existing ls-R entry in a non-!! tree still short-circuits.
    assert_eq!(
        trees.find(b"a.sty", None, system_has("home/tex/latex/pkg/a.sty")),
        None,
        "valid ls-R entry on non-!! tree short-circuits"
    );

    // R14L-38: TEXINPUTS segments ahead of . precede CWD; segments after . do not.
    let search_override = format!("{r}/first//:.:{r}/flat");
    let trees_override = UserTrees::read(search_override.as_bytes());
    assert_eq!(
        trees_override.find_before_cwd(b"again.sty", None, missing),
        at("first/deep/again.sty"),
        "TEXINPUTS segment ahead of . is returned by find_before_cwd"
    );
    assert_eq!(
        trees_override.find_before_cwd(b"c.sty", None, missing),
        None,
        "segment after . is not returned by find_before_cwd"
    );

    // R17L-14: a path that leaves out the working folder is not one that ends with it.
    let ends_with_cwd = UserTrees::read(format!("{r}/first//:.").as_bytes());
    let without_cwd = UserTrees::read(format!("{r}/first//").as_bytes());
    for tree in [&ends_with_cwd, &without_cwd] {
        assert_eq!(tree.find_before_cwd(b"again.sty", None, missing), at("first/deep/again.sty"));
    }
    assert!(ends_with_cwd.searches_cwd(b"a.sty"));
    assert!(!without_cwd.searches_cwd(b"a.sty"));
    assert!(!without_cwd.searches_cwd(b"sub/a.sty"));
    for name in [b"./a.sty" as &[u8], b"../a.sty", b"/a.sty"] {
        assert!(without_cwd.searches_cwd(name), "an explicit path is not searched for");
    }
    assert!(UserTrees::read(b"").searches_cwd(b"a.sty"), "an unread path counts as the default");

    // R14L-38: find_ignoring_case strips self.root so components above root never match.
    let search_root_name = format!("{r}/flat//");
    let trees_root_name = UserTrees::read(search_root_name.as_bytes());
    assert_eq!(
        trees_root_name.find(b"flat/C.STY", None, missing),
        None,
        "parent component above tree root must not match case-insensitively"
    );
    assert_eq!(
        trees_root_name.find(b"sub/D.STY", None, missing),
        at("flat/sub/d.sty"),
        "relative subfolder inside tree root still matches case-insensitively"
    );
    std::fs::remove_dir_all(&root).unwrap();
}

#[test]
fn letter_case_is_ignored_as_kpathsea_does() {
    use pitex_preview_engine::lsr_cache::UserTrees;
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = std::env::temp_dir().join(format!("pitex-letter-case-{}-{stamp}", std::process::id()));
    let put = |path: &str| {
        let path = root.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, b"x").unwrap();
    };
    for path in ["figs/plot.png", "figs/\u{e9}t\u{e9}.png", "a/Table.tex", "b/table.tex", "pk/ljfour/public/bbm/bbm10.600pk"] {
        put(path);
    }
    std::fs::create_dir_all(root.join("figs/Folder.png")).unwrap();
    // On a disk that ignores letter case, as on macOS, every name below exists as written.
    if root.join("figs/PLOT.png").is_file() {
        std::fs::remove_dir_all(&root).unwrap();
        return;
    }
    let r = root.display();
    // The lines of the other formats, of the installation and of texmf_casefold_search follow.
    let read = |tex: &str, value: &str| {
        UserTrees::read(format!("{tex}{}{r}/pk//\n\n\n\n{value}", "\n".repeat(15)).as_bytes())
    };
    let trees = read(&format!(".:{r}/a:{r}/b"), "1");
    let other = |name: &str| trees.other_case(root.join(name).as_os_str().as_bytes());
    let at = |path: &str| Some(root.join(path));
    assert_eq!(other("figs/Plot.PNG"), at("figs/plot.png"));
    assert_eq!(other("figs/plot.png"), None, "the name as written needs no other");
    assert_eq!(other("Figs/plot.png"), None, "only the last component is compared without case");
    assert_eq!(other("figs/plot.pdf"), None);
    assert_eq!(other("figs/\u{e9}T\u{e9}.png"), at("figs/\u{e9}t\u{e9}.png"));
    assert_eq!(other("figs/\u{c9}t\u{e9}.png"), None, "strcasecmp folds ASCII letters only");
    assert_eq!(other("figs/folder.png"), None, "a folder is not a file");
    assert_eq!(other("figs/"), None);
    assert_eq!(other(""), None);
    assert_eq!(trees.other_case(b""), None);
    put("figs/Draw.eps");
    let converted = pitex_preview_engine::select_program(None) == "pdflatex";
    assert_eq!(other("figs/draw.eps"), at("figs/Draw.eps").filter(|_| !converted), "epstopdf wants the exact name");
    // A file that arrives, changes its case or goes is seen at the next question.
    put("figs/New.PNG");
    assert_eq!(other("figs/new.png"), at("figs/New.PNG"));
    std::fs::rename(root.join("figs/New.PNG"), root.join("figs/new.png")).unwrap();
    assert_eq!(other("figs/new.png"), None);
    assert_eq!(other("figs/NEW.png"), at("figs/new.png"));
    std::fs::remove_file(root.join("figs/new.png")).unwrap();
    assert_eq!(other("figs/NEW.png"), None);

    // kpathsea ends the search in the first folder that has the name in any case.
    let missing = || None;
    assert_eq!(trees.find(b"table.tex", None, missing), at("a/Table.tex"));
    let system = read(&format!(".:{r}/a:!!/dist/tex//"), "1");
    assert_eq!(system.find(b"table.tex", None, || Some("/dist/tex/table.tex".into())), at("a/Table.tex"));
    assert_eq!(system.find(b"other.tex", None, || Some("/dist/tex/other.tex".into())), None);
    assert_eq!(read(&format!("{r}/a:."), "1").find_before_cwd(b"table.tex", None, missing), at("a/Table.tex"));

    for (value, folds) in [("0", false), ("false", false), ("$texmf_casefold_search", false), ("1", true), ("no", true)] {
        let trees = read(&format!(".:{r}/a:{r}/b"), value);
        assert_eq!(trees.other_case(root.join("figs/Plot.PNG").as_os_str().as_bytes()).is_some(), folds, "{value}");
        assert_eq!(trees.find(b"table.tex", None, missing), at(if folds { "a/Table.tex" } else { "b/table.tex" }), "{value}");
        assert_eq!(trees.find(b"TABLE.tex", None, missing).is_some(), folds, "{value}");
    }

    // mktexpk puts the resolution in the extension.
    assert_eq!(trees.find(b"bbm10.600pk", None, missing), at("pk/ljfour/public/bbm/bbm10.600pk"));
    assert_eq!(trees.find(b"bbm10.300pk", None, missing), None);
    std::fs::remove_dir_all(&root).unwrap();
}
