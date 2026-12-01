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
