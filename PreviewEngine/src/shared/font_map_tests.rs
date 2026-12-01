// Pitex-authored font-map regression checks (AGPL-3.0-or-later).
use super::*;
use std::ffi::{CStr, CString};

#[test]
fn map_updates_preserve_duplicates_replacements_removals_and_reset() {
    unsafe {
        let fc = font_cache_new(xdv_resolver { env: std::ptr::null_mut(), load: None });
        (*fc).map_loaded = true;
        let parse = |text: &str, mode| {
            let text = CString::new(text).unwrap();
            pitex_parse_map_text(fc, strdup(text.as_ptr()), mode);
        };
        let name = |index| CStr::from_ptr((*(*fc).map.offset(index)).psname).to_bytes();

        parse("a First\nb Second\nc Third\na Ignored\n", b'+');
        parse("b AlsoIgnored\nd Fourth\n", b'+');
        assert_eq!((*fc).nmap, 4);
        assert_eq!((*fc).duplicate_maps, 2);
        assert_eq!(name(0), b"First");
        assert_eq!(name(1), b"Second");

        parse("b Replaced\ne Fifth\ne ReplacedAgain\n", b'=');
        assert_eq!((*fc).nmap, 5);
        assert_eq!(name(1), b"Replaced");
        assert_eq!(name(4), b"ReplacedAgain");
        parse("b\nd\nmissing\nc\n", b'-');
        assert_eq!((*fc).nmap, 2);
        assert_eq!(name(0), b"First");
        assert_eq!(name(1), b"ReplacedAgain");

        font_map_reset(fc);
        assert_eq!((*fc).nmap, 0);
        assert_eq!((*fc).duplicate_maps, 0);
        assert!(!(*fc).map_loaded);
        parse("a NewGeneration\na Ignored\n", b'+');
        assert_eq!((*fc).nmap, 1);
        assert_eq!((*fc).duplicate_maps, 1);
        assert_eq!(name(0), b"NewGeneration");
        font_cache_free(fc);
    }
}

#[test]
fn math_size_variants_copy_as_their_base_character() {
    extern "C" {
        fn tbuf_from_copy(data: *const ::core::ffi::c_void, len: size_t) -> *mut tbuf;
    }
    unsafe extern "C" fn load(
        _: *mut ::core::ffi::c_void,
        name: *const ::core::ffi::c_char,
        _: xdv_res_kind,
    ) -> *mut tbuf {
        let bytes = std::fs::read(CStr::from_ptr(name).to_str().unwrap()).unwrap();
        tbuf_from_copy(bytes.as_ptr().cast(), bytes.len() as size_t)
    }
    let Ok(found) = std::process::Command::new("kpsewhich").arg("latinmodern-math.otf").output() else {
        return eprintln!("skipped: kpsewhich not found");
    };
    let path = String::from_utf8(found.stdout).unwrap();
    if path.trim().is_empty() {
        return eprintln!("skipped: latinmodern-math.otf not installed");
    }
    unsafe {
        let fc = font_cache_new(xdv_resolver { env: std::ptr::null_mut(), load: Some(load) });
        let name = CString::new(path.trim()).unwrap();
        let mut warnings: pbuf = std::mem::zeroed();
        let f = font_native(fc, name.as_ptr(), 0, &raw mut warnings);
        assert!((*f).ok);
        let to_unicode = std::slice::from_raw_parts((*f).to_unicode, (*f).num_glyphs as usize);
        for character in ['∑', '∫', '('] {
            let glyphs = to_unicode.iter().filter(|&&cp| cp == character as u32).count();
            assert!(glyphs >= 2, "{character} has {glyphs} glyphs with a ToUnicode entry");
        }
        font_cache_free(fc);
    }
}

#[test]
fn default_map_survives_reset_until_the_file_or_the_document_changes_it() {
    extern "C" {
        fn tbuf_from_copy(data: *const ::core::ffi::c_void, len: size_t) -> *mut tbuf;
        fn tbuf_keep(b: *mut tbuf) -> *mut tbuf;
    }
    // Stands in for the driver's resolver cache: the same buffer while the file is unchanged.
    static mut CURRENT: *mut tbuf = std::ptr::null_mut();
    static mut LOADS: i32 = 0;
    unsafe extern "C" fn load(_: *mut ::core::ffi::c_void, _: *const ::core::ffi::c_char, _: xdv_res_kind) -> *mut tbuf {
        LOADS += 1;
        tbuf_keep(CURRENT)
    }
    unsafe {
        let text = b"cmr10 CMR10 <cmr10.pfb\ncmr10 Duplicate\n";
        CURRENT = tbuf_from_copy(text.as_ptr().cast(), text.len() as size_t);
        let fc = font_cache_new(xdv_resolver { env: std::ptr::null_mut(), load: Some(load) });
        let cmr = CString::new("cmr10").unwrap();
        let first = font_map_lookup(fc, cmr.as_ptr());
        assert!(!first.is_null());
        assert_eq!((*fc).duplicate_maps, 1);

        font_map_reset(fc);
        assert!((*fc).map_loaded);
        assert_eq!((*fc).nmap, 1);
        assert_eq!((*fc).duplicate_maps, 1);
        assert_eq!(font_map_lookup(fc, cmr.as_ptr()), first);

        // A document's \pdfmapline makes the next conversion start over.
        let line = CString::new("=cmr10 Other <other.pfb").unwrap();
        font_map_line(fc, line.as_ptr());
        assert_eq!(CStr::from_ptr((*font_map_lookup(fc, cmr.as_ptr())).psname).to_bytes(), b"Other");
        font_map_reset(fc);
        assert!(!(*fc).map_loaded);
        assert_eq!(CStr::from_ptr((*font_map_lookup(fc, cmr.as_ptr())).psname).to_bytes(), b"CMR10");

        // A changed pdftex.map (new buffer) is parsed again.
        let loads = LOADS;
        tbuf_drop(CURRENT);
        let text = b"cmr10 Updated <cmr10.pfb\n";
        CURRENT = tbuf_from_copy(text.as_ptr().cast(), text.len() as size_t);
        font_map_reset(fc);
        assert_eq!(CStr::from_ptr((*font_map_lookup(fc, cmr.as_ptr())).psname).to_bytes(), b"Updated");
        assert_eq!(LOADS, loads + 2);
        font_cache_free(fc);
        tbuf_drop(CURRENT);
    }
}

#[test]
fn font_native_and_type1_release_raw_file_buffers_and_tbuf_reads_exact_capacity() {
    extern "C" {
        fn tbuf_from_copy(data: *const ::core::ffi::c_void, len: size_t) -> *mut tbuf;
        fn tbuf_keep(b: *mut tbuf) -> *mut tbuf;
        fn tbuf_read_file(path: *const ::core::ffi::c_char) -> *mut tbuf;
    }
    unsafe extern "C" fn load_tracked(
        env: *mut ::core::ffi::c_void,
        _: *const ::core::ffi::c_char,
        _: xdv_res_kind,
    ) -> *mut tbuf {
        tbuf_keep(env as *mut tbuf)
    }
    unsafe {
        let payload = b"not-a-valid-font-payload";
        let shared = tbuf_from_copy(payload.as_ptr().cast(), payload.len() as size_t);
        assert_eq!((*shared).refs, 1);
        let fc = font_cache_new(xdv_resolver {
            env: shared.cast(),
            load: Some(load_tracked),
        });
        let mut warnings: pbuf = std::mem::zeroed();
        let name = CString::new("dummy-native.otf").unwrap();
        let _ = font_native(fc, name.as_ptr(), 0, &raw mut warnings);
        let e = lookup(fc, K_NATIVE, name.as_ptr(), 0);
        assert!(!e.is_null());
        assert!((*e).file.is_null(), "font_native must not retain raw font tbuf");
        assert_eq!((*shared).refs, 1, "font_native must drop its tbuf ref");

        let t1 = CString::new("dummy-type1.pfb").unwrap();
        let _ = font_type1(fc, t1.as_ptr(), &raw mut warnings);
        let e1 = lookup(fc, K_TYPE1, t1.as_ptr(), 0);
        assert!(!e1.is_null());
        assert!((*e1).file.is_null(), "font_type1 must not retain raw font tbuf");
        assert_eq!((*shared).refs, 1, "font_type1 must drop its tbuf ref");

        pbuf_free(&raw mut warnings);
        font_cache_free(fc);
        tbuf_drop(shared);

        // Regular-file read sizes the tbuf to the exact file length and preserves exact bytes.
        assert!(tbuf_read_file(std::ptr::null()).is_null());
        let missing = CString::new("/nonexistent-pitex-tbuf-test-path").unwrap();
        assert!(tbuf_read_file(missing.as_ptr()).is_null());

        let tmp = std::env::temp_dir().join(format!("pitex-tbuf-exact-{}.bin", std::process::id()));
        let data: Vec<u8> = (0..5000usize).map(|i| (i % 251) as u8).collect();
        std::fs::write(&tmp, &data).unwrap();
        let cpath = CString::new(tmp.to_str().unwrap()).unwrap();
        let b = tbuf_read_file(cpath.as_ptr());
        assert!(!b.is_null());
        assert_eq!((*b).len, 5000);
        assert_eq!((*b).cap, 5000, "tbuf_read_file should not double regular-file capacity");
        assert_eq!(std::slice::from_raw_parts((*b).data, (*b).len), data.as_slice());
        tbuf_drop(b);

        // Empty regular file returns len == 0 without error.
        std::fs::write(&tmp, b"").unwrap();
        let empty = tbuf_read_file(cpath.as_ptr());
        let _ = std::fs::remove_file(&tmp);
        assert!(!empty.is_null());
        assert_eq!((*empty).len, 0);
        tbuf_drop(empty);
    }
}

#[test]
fn default_pdftex_map_cold_load_and_lookup_stay_within_budget_and_match_eager_parse() {
    extern "C" {
        fn tbuf_from_copy(data: *const ::core::ffi::c_void, len: size_t) -> *mut tbuf;
        fn tbuf_keep(b: *mut tbuf) -> *mut tbuf;
    }
    let Ok(found) = std::process::Command::new("kpsewhich").arg("pdftex.map").output() else {
        return eprintln!("skipped: kpsewhich not found");
    };
    let path = String::from_utf8(found.stdout).unwrap();
    let path = path.trim();
    if path.is_empty() {
        return eprintln!("skipped: pdftex.map not installed");
    }
    let bytes = std::fs::read(path).unwrap();
    unsafe extern "C" fn load_map_buf(
        env: *mut ::core::ffi::c_void,
        _: *const ::core::ffi::c_char,
        _: xdv_res_kind,
    ) -> *mut tbuf {
        tbuf_keep(env as *mut tbuf)
    }
    let probe_tfms = [
        "cmr10", "cmr7", "cmr5", "cmmi10", "cmsy10", "cmbx10", "cmbx12",
        "cmti10", "cmtt10", "cmex10", "ecrm1000", "ptmr8r", "phvr8r", "nonexistent-tfm-xyz",
    ];
    unsafe {
        let map_buf = tbuf_from_copy(bytes.as_ptr().cast(), bytes.len() as size_t);
        let t0 = std::time::Instant::now();
        let fc = font_cache_new(xdv_resolver {
            env: map_buf.cast(),
            load: Some(load_map_buf),
        });
        let mut results = Vec::new();
        for tfm in probe_tfms {
            let c = CString::new(tfm).unwrap();
            let entry = font_map_lookup(fc, c.as_ptr());
            if entry.is_null() {
                results.push((tfm, None));
            } else {
                let ps = if (*entry).psname.is_null() { None } else { Some(CStr::from_ptr((*entry).psname).to_bytes().to_vec()) };
                let ff = if (*entry).fontfile.is_null() { None } else { Some(CStr::from_ptr((*entry).fontfile).to_bytes().to_vec()) };
                let ef = if (*entry).encfile.is_null() { None } else { Some(CStr::from_ptr((*entry).encfile).to_bytes().to_vec()) };
                results.push((tfm, Some((ps, ff, ef, (*entry).slant, (*entry).extend))));
            }
        }
        let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
        let dupes = font_map_duplicate_count(fc);
        let materialized = (*fc).nmap;

        // Compare against eager pitex_parse_map_text for exact parity.
        let eager_fc = font_cache_new(xdv_resolver { env: std::ptr::null_mut(), load: None });
        (*eager_fc).map_loaded = true;
        let text = CString::new(bytes.iter().copied().take_while(|&b| b != 0).collect::<Vec<u8>>()).unwrap();
        pitex_parse_map_text(eager_fc, strdup(text.as_ptr()), b'+');
        assert_eq!(dupes, font_map_duplicate_count(eager_fc), "duplicate_maps mismatch");
        for (tfm, got) in &results {
            let c = CString::new(*tfm).unwrap();
            let entry = font_map_lookup(eager_fc, c.as_ptr());
            let want = if entry.is_null() {
                None
            } else {
                let ps = if (*entry).psname.is_null() { None } else { Some(CStr::from_ptr((*entry).psname).to_bytes().to_vec()) };
                let ff = if (*entry).fontfile.is_null() { None } else { Some(CStr::from_ptr((*entry).fontfile).to_bytes().to_vec()) };
                let ef = if (*entry).encfile.is_null() { None } else { Some(CStr::from_ptr((*entry).encfile).to_bytes().to_vec()) };
                Some((ps, ff, ef, (*entry).slant, (*entry).extend))
            };
            assert_eq!(got, &want, "parity mismatch for {tfm}");
        }
        // Also check font_map_ps_lookup parity on real pdftex.map entries.
        for ps in ["CMR10", "CMBX10", "NimbusRomNo9L-Regu", "NonExistentPS-XYZ"] {
            let c = CString::new(ps).unwrap();
            let got = font_map_ps_lookup(fc, c.as_ptr());
            let want = font_map_ps_lookup(eager_fc, c.as_ptr());
            assert_eq!(got.is_null(), want.is_null(), "ps lookup null mismatch for {ps}");
            if !got.is_null() {
                assert_eq!(
                    CStr::from_ptr((*got).tfm).to_bytes(),
                    CStr::from_ptr((*want).tfm).to_bytes(),
                    "ps lookup tfm mismatch for {ps}",
                );
            }
        }

        font_cache_free(eager_fc);
        font_cache_free(fc);
        tbuf_drop(map_buf);

        eprintln!("pdftex.map cold load + 14 lookups: {elapsed_ms:.2} ms, materialized={materialized}, dupes={dupes}");
        assert!(
            materialized <= probe_tfms.len() as i32,
            "load_map eagerly materialized {materialized} entries for {} lookups (elapsed {elapsed_ms:.2} ms)",
            probe_tfms.len()
        );
    }
}

#[test]
fn lazy_map_edge_cases_match_eager_parser() {
    extern "C" {
        fn tbuf_from_copy(data: *const ::core::ffi::c_void, len: size_t) -> *mut tbuf;
        fn tbuf_keep(b: *mut tbuf) -> *mut tbuf;
    }
    unsafe extern "C" fn load_buf(
        env: *mut ::core::ffi::c_void,
        _: *const ::core::ffi::c_char,
        _: xdv_res_kind,
    ) -> *mut tbuf {
        tbuf_keep(env as *mut tbuf)
    }
    // 1. Empty and comment-only map (all 4 comment chars: %, #, *, ;).
    unsafe {
        let comments = b"  % pct\n\t# hash\n* star\n; semi\n   \n";
        let buf = tbuf_from_copy(comments.as_ptr().cast(), comments.len() as size_t);
        let fc = font_cache_new(xdv_resolver { env: buf.cast(), load: Some(load_buf) });
        let probe = CString::new("cmr10").unwrap();
        assert!(font_map_lookup(fc, probe.as_ptr()).is_null());
        assert_eq!((*fc).nmap, 0);
        assert_eq!(font_map_duplicate_count(fc), 0);
        font_cache_free(fc);
        tbuf_drop(buf);
    }

    // 2. Synthetic edge cases: CRLF, quoted TFM, <[ / << / bare < at EOL,
    //    >40 unique entries to exercise open-addressed table rehashing, and embedded NUL truncation.
    let mut raw = Vec::new();
    raw.extend_from_slice(b"% c1\r\n# c2\n* c3\n; c4\n");
    raw.extend_from_slice(b"crlf_font CRLFPS <crlf.pfb\r\n");
    raw.extend_from_slice(b"\"quoted tfm\" QuotedPS <[enc.enc <<font.pfb\n");
    raw.extend_from_slice(b"bare_lt <\n");
    raw.extend_from_slice(b"spaced_lt <[ enc2.enc << font2.pfb SpacedPS\n");
    for i in 0..48 {
        raw.extend_from_slice(format!("bulk{i} BulkPS{i} <bulk{i}.pfb\n").as_bytes());
    }
    raw.extend_from_slice(b"bulk0 DupBulk <dup.pfb\n");
    raw.push(0);
    raw.extend_from_slice(b"after_nul AfterNulPS <after.pfb\n");

    unsafe {
        let buf = tbuf_from_copy(raw.as_ptr().cast(), raw.len() as size_t);
        let lazy_fc = font_cache_new(xdv_resolver { env: buf.cast(), load: Some(load_buf) });
        let eager_fc = font_cache_new(xdv_resolver { env: std::ptr::null_mut(), load: None });
        (*eager_fc).map_loaded = true;
        let nul_pos = raw.iter().position(|&b| b == 0).unwrap();
        let cstr = CString::new(&raw[..nul_pos]).unwrap();
        pitex_parse_map_text(eager_fc, strdup(cstr.as_ptr()), b'+');

        let tfms = [
            "crlf_font", "quoted tfm", "bare_lt", "spaced_lt",
            "bulk0", "bulk23", "bulk47", "after_nul", "missing",
        ];
        for tfm in tfms {
            let c = CString::new(tfm).unwrap();
            let got = font_map_lookup(lazy_fc, c.as_ptr());
            let want = font_map_lookup(eager_fc, c.as_ptr());
            assert_eq!(got.is_null(), want.is_null(), "tfm null mismatch for {tfm}");
            if !got.is_null() {
                assert_eq!(
                    (*got).psname.is_null(),
                    (*want).psname.is_null(),
                    "psname null mismatch for {tfm}",
                );
                if !(*got).psname.is_null() {
                    assert_eq!(
                        CStr::from_ptr((*got).psname).to_bytes(),
                        CStr::from_ptr((*want).psname).to_bytes(),
                    );
                }
                assert_eq!((*got).fontfile.is_null(), (*want).fontfile.is_null());
                assert_eq!((*got).encfile.is_null(), (*want).encfile.is_null());
            }
        }
        assert_eq!(font_map_duplicate_count(lazy_fc), font_map_duplicate_count(eager_fc));
        for ps in ["CRLFPS", "QuotedPS", "SpacedPS", "BulkPS47", "AfterNulPS"] {
            let c = CString::new(ps).unwrap();
            let got = font_map_ps_lookup(lazy_fc, c.as_ptr());
            let want = font_map_ps_lookup(eager_fc, c.as_ptr());
            assert_eq!(got.is_null(), want.is_null(), "ps null mismatch for {ps}");
            if !got.is_null() {
                assert_eq!(
                    CStr::from_ptr((*got).tfm).to_bytes(),
                    CStr::from_ptr((*want).tfm).to_bytes(),
                );
            }
        }

        // 3. Unmodified font_map_line before load_map does not load default_map;
        //    after load_map it materializes lazily loaded entries cleanly.
        let fresh_fc = font_cache_new(xdv_resolver { env: buf.cast(), load: Some(load_buf) });
        let custom = CString::new("custom_tfm CustomPS <custom.pfb").unwrap();
        font_map_line(fresh_fc, custom.as_ptr());
        assert!((*fresh_fc).lazy_map.is_null());
        assert!((*fresh_fc).default_map.is_null());
        let bulk0 = CString::new("bulk0").unwrap();
        assert!(font_map_lookup(fresh_fc, bulk0.as_ptr()).is_null());
        let custom_tfm = CString::new("custom_tfm").unwrap();
        assert!(!font_map_lookup(fresh_fc, custom_tfm.as_ptr()).is_null());

        font_cache_free(fresh_fc);
        font_cache_free(eager_fc);
        font_cache_free(lazy_fc);
        tbuf_drop(buf);
    }
}

#[test]
fn lazy_map_ps_lookup_and_pdfmapline_materialization_match_eager_order() {
    extern "C" {
        fn tbuf_from_copy(data: *const ::core::ffi::c_void, len: size_t) -> *mut tbuf;
        fn tbuf_keep(b: *mut tbuf) -> *mut tbuf;
    }
    unsafe extern "C" fn load_buf(
        env: *mut ::core::ffi::c_void,
        _: *const ::core::ffi::c_char,
        _: xdv_res_kind,
    ) -> *mut tbuf {
        tbuf_keep(env as *mut tbuf)
    }
    let sample = concat!(
        "% comment line\n",
        "alpha 4 < enc.enc \" 0.167 SlantFont \" AlphaPS <alpha.pfb\n",
        "beta AlphaPS <beta.pfb\n",
        "gamma GammaPS <<gamma.pfb\n",
        "alpha DuplicateAlpha <dup.pfb\n",
    );
    unsafe {
        let map_buf = tbuf_from_copy(sample.as_ptr().cast(), sample.len() as size_t);
        let fc = font_cache_new(xdv_resolver {
            env: map_buf.cast(),
            load: Some(load_buf),
        });
        // Lookup beta first, then PS-lookup AlphaPS: must still find alpha (first in map).
        let beta = CString::new("beta").unwrap();
        let b_entry = font_map_lookup(fc, beta.as_ptr());
        assert!(!b_entry.is_null());
        assert_eq!((*fc).nmap, 1);
        assert_eq!(font_map_duplicate_count(fc), 1);

        let alpha_ps = CString::new("AlphaPS").unwrap();
        let a_entry = font_map_ps_lookup(fc, alpha_ps.as_ptr());
        assert!(!a_entry.is_null());
        assert_eq!(CStr::from_ptr((*a_entry).tfm).to_bytes(), b"alpha");
        assert!(((*a_entry).slant - 0.167).abs() < 1e-9);
        assert_eq!(CStr::from_ptr((*a_entry).encfile).to_bytes(), b"enc.enc");

        // Mutating via \pdfmapline materializes in original order and applies updates.
        let upd = CString::new("=gamma GammaNew <gnew.pfb").unwrap();
        font_map_line(fc, upd.as_ptr());
        assert_eq!((*fc).nmap, 3);
        let g = CString::new("gamma").unwrap();
        let g_entry = font_map_lookup(fc, g.as_ptr());
        assert_eq!(CStr::from_ptr((*g_entry).psname).to_bytes(), b"GammaNew");
        // After materialization, PS lookup for AlphaPS still returns alpha first.
        let a2 = font_map_ps_lookup(fc, alpha_ps.as_ptr());
        assert_eq!(CStr::from_ptr((*a2).tfm).to_bytes(), b"alpha");

        font_cache_free(fc);
        tbuf_drop(map_buf);
    }
}
