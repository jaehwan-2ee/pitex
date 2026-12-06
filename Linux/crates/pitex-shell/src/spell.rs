//! Spell checking of TeX prose through Enchant 2. The library is opened at
//! runtime, so builds need no Enchant headers; without the library or a
//! dictionary spell checking is simply unavailable.

use gtk4::prelude::*;
use language_core::SourceRange;
use std::cell::RefCell;
use std::collections::HashMap;
use std::ops::Range;

pub const MISSPELLED_TAG: &str = "pitex-misspelled";

/// Byte ranges of the prose words `is_correct` rejects. Words are runs of
/// letters with inner apostrophes; runs holding a digit and single letters
/// are skipped.
pub fn misspelled(source: &str, prose: &[SourceRange], mut is_correct: impl FnMut(&str) -> bool) -> Vec<Range<usize>> {
    let mut result = Vec::new();
    for range in prose {
        let base = range.utf8_offset as usize;
        let text = &source[base..range.end_utf8_offset() as usize];
        let mut word_start = None;
        for (index, ch) in text.char_indices().chain(std::iter::once((text.len(), ' '))) {
            let in_word = ch.is_alphanumeric() || ch == '\'' || ch == '\u{2019}';
            match (in_word, word_start) {
                (true, None) => word_start = Some(index),
                (false, Some(start)) => {
                    word_start = None;
                    let word = text[start..index].trim_matches(|c| c == '\'' || c == '\u{2019}');
                    if word.chars().count() < 2 || word.chars().any(|c| c.is_numeric()) {
                        continue;
                    }
                    let offset = base + start + text[start..index].find(word).unwrap_or(0);
                    if !is_correct(word) {
                        result.push(offset..offset + word.len());
                    }
                }
                _ => {}
            }
        }
    }
    result
}

/// Dictionary tags Enchant offers, sorted; `None` when Enchant is missing.
fn misspelled_tag(buffer: &gtk4::TextBuffer) -> gtk4::TextTag {
    let table = buffer.tag_table();
    table.lookup(MISSPELLED_TAG).unwrap_or_else(|| {
        let tag = gtk4::TextTag::new(Some(MISSPELLED_TAG));
        tag.set_underline(gtk4::pango::Underline::Error);
        tag.set_underline_rgba(Some(&gtk4::gdk::RGBA::new(0.86, 0.15, 0.15, 1.0)));
        table.add(&tag);
        tag
    })
}

/// Removes the spelling marks in `start..end`.
pub fn clear(buffer: &gtk4::TextBuffer, start: &gtk4::TextIter, end: &gtk4::TextIter) {
    if let Some(tag) = buffer.tag_table().lookup(MISSPELLED_TAG) {
        buffer.remove_tag(&tag, start, end);
    }
}

/// The misspelled words of `prose` in `language`, if it has a dictionary.
#[cfg(test)]
pub(crate) fn check(text: &str, prose: &[SourceRange], language: &str) -> Option<Vec<Range<usize>>> {
    with_speller(language, |speller| misspelled(text, prose, |word| speller.dict.check(word)))
}

/// Marks the misspelled words of `prose`, ranges of `text`, which the
/// buffer holds.
pub fn underline_range(buffer: &gtk4::TextBuffer, text: &document_session_core::DocumentText, prose: &[SourceRange], language: &str) {
    let Some(words) = with_speller(language, |speller| {
        misspelled(text, prose, |word| {
            if speller.cache.len() > 50_000 {
                speller.cache.clear();
            }
            *speller.cache.entry(word.to_string()).or_insert_with(|| speller.dict.check(word))
        })
    }) else {
        return;
    };
    let tag = misspelled_tag(buffer);
    for word in words {
        let (from, to) = (text.byte_to_char(word.start) as i32, text.byte_to_char(word.end) as i32);
        buffer.apply_tag(&tag, &buffer.iter_at_offset(from), &buffer.iter_at_offset(to));
    }
}

pub fn available_languages() -> Option<Vec<String>> {
    enchant::list_dicts()
}

/// The dictionary tag for an empty (automatic) setting: the locale from
/// `LC_ALL`/`LC_MESSAGES`/`LANG`.
fn resolve_language(setting: &str) -> String {
    if !setting.is_empty() {
        return setting.to_string();
    }
    let locale = ["LC_ALL", "LC_MESSAGES", "LANG"]
        .iter()
        .filter_map(|k| std::env::var(k).ok())
        .find(|v| !v.is_empty())
        .unwrap_or_default();
    locale_tag(&locale)
}

/// `ko_KR.UTF-8` → `ko_KR`; C/POSIX/unset → `en_US`.
fn locale_tag(locale: &str) -> String {
    let tag = locale.split(['.', '@']).next().unwrap_or("");
    if tag.is_empty() || tag == "C" || tag == "POSIX" { "en_US".into() } else { tag.into() }
}

struct Speller {
    dict: enchant::Dict,
    cache: HashMap<String, bool>,
}

thread_local! {
    // Keyed by the setting so a failed dictionary request is not retried
    // on every highlight pass.
    static SPELLER: RefCell<Option<(String, Option<Speller>)>> = const { RefCell::new(None) };
}

fn with_speller<R>(setting: &str, f: impl FnOnce(&mut Speller) -> R) -> Option<R> {
    SPELLER.with(|cell| {
        let mut cell = cell.borrow_mut();
        if cell.as_ref().map(|(s, _)| s.as_str()) != Some(setting) {
            let tag = resolve_language(setting);
            let dict = enchant::Dict::request(&tag).or_else(|| {
                tag.split_once('_').and_then(|(language, _)| enchant::Dict::request(language))
            });
            *cell = Some((setting.to_string(), dict.map(|dict| Speller { dict, cache: HashMap::new() })));
        }
        cell.as_mut().and_then(|(_, speller)| speller.as_mut()).map(f)
    })
}

/// Whether a dictionary for `setting` ("" = automatic) can be loaded.
pub fn dictionary_available(setting: &str) -> bool {
    with_speller(setting, |_| ()).is_some()
}

/// The dictionary for a document: its `% !TEX spellcheck` tag, else the
/// Settings language. A tag with no installed dictionary falls back to
/// automatic (""), as on macOS.
pub fn document_language(tag: Option<String>, setting: String) -> String {
    thread_local! {
        // The highlighter asks on every edit; a tag is looked up once.
        static LAST: RefCell<Option<(String, bool)>> = const { RefCell::new(None) };
    }
    let Some(tag) = tag else { return setting };
    let available = LAST.with(|last| {
        let mut last = last.borrow_mut();
        if last.as_ref().map(|(t, _)| t.as_str()) != Some(tag.as_str()) {
            *last = Some((tag.clone(), dictionary_available(&tag)));
        }
        last.as_ref().is_some_and(|(_, ok)| *ok)
    });
    if available { tag } else { String::new() }
}


mod enchant {
    use std::ffi::{c_char, c_int, c_void, CStr, CString};

    type DictDescribe = unsafe extern "C" fn(*const c_char, *const c_char, *const c_char, *const c_char, *mut c_void);

    struct Library {
        broker: *mut c_void,
        request_dict: unsafe extern "C" fn(*mut c_void, *const c_char) -> *mut c_void,
        free_dict: unsafe extern "C" fn(*mut c_void, *mut c_void),
        dict_check: unsafe extern "C" fn(*mut c_void, *const c_char, isize) -> c_int,
        list_dicts: unsafe extern "C" fn(*mut c_void, DictDescribe, *mut c_void),
    }

    thread_local! {
        static LIBRARY: Option<Library> = unsafe { load() };
    }

    #[cfg(unix)]
    unsafe fn open() -> Option<impl Fn(&[u8]) -> Option<*mut c_void>> {
        let handle = libc::dlopen(b"libenchant-2.so.2\0".as_ptr().cast(), libc::RTLD_NOW | libc::RTLD_LOCAL);
        (!handle.is_null()).then_some(move |name: &[u8]| {
            let pointer = libc::dlsym(handle, name.as_ptr().cast());
            (!pointer.is_null()).then_some(pointer)
        })
    }

    /// Windows/build.sh bundles the DLL next to pitex.exe, with its providers
    /// in lib/enchant-2 and dictionaries in share/hunspell, found relative to it.
    #[cfg(windows)]
    unsafe fn open() -> Option<impl Fn(&[u8]) -> Option<*mut c_void>> {
        use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
        let file: Vec<u16> = "libenchant-2-2.dll".encode_utf16().chain([0]).collect();
        let handle = LoadLibraryW(file.as_ptr());
        (!handle.is_null()).then_some(move |name: &[u8]| GetProcAddress(handle, name.as_ptr()).map(|f| f as *mut c_void))
    }

    unsafe fn load() -> Option<Library> {
        let symbol = open()?;
        let init: unsafe extern "C" fn() -> *mut c_void = std::mem::transmute(symbol(b"enchant_broker_init\0")?);
        let library = Library {
            broker: std::ptr::null_mut(),
            request_dict: std::mem::transmute(symbol(b"enchant_broker_request_dict\0")?),
            free_dict: std::mem::transmute(symbol(b"enchant_broker_free_dict\0")?),
            dict_check: std::mem::transmute(symbol(b"enchant_dict_check\0")?),
            list_dicts: std::mem::transmute(symbol(b"enchant_broker_list_dicts\0")?),
        };
        // The broker lives as long as the process.
        let broker = init();
        (!broker.is_null()).then_some(Library { broker, ..library })
    }

    pub fn list_dicts() -> Option<Vec<String>> {
        unsafe extern "C" fn describe(tag: *const c_char, _: *const c_char, _: *const c_char, _: *const c_char, data: *mut c_void) {
            let tags = &mut *data.cast::<Vec<String>>();
            tags.push(CStr::from_ptr(tag).to_string_lossy().into_owned());
        }
        LIBRARY.with(|library| {
            let library = library.as_ref()?;
            let mut tags: Vec<String> = Vec::new();
            unsafe { (library.list_dicts)(library.broker, describe, (&mut tags as *mut Vec<String>).cast()) };
            tags.sort();
            tags.dedup();
            Some(tags)
        })
    }

    pub struct Dict(*mut c_void);

    impl Dict {
        pub fn request(tag: &str) -> Option<Dict> {
            let tag = CString::new(tag).ok()?;
            LIBRARY.with(|library| {
                let library = library.as_ref()?;
                let dict = unsafe { (library.request_dict)(library.broker, tag.as_ptr()) };
                (!dict.is_null()).then_some(Dict(dict))
            })
        }

        /// True unless the dictionary rejects `word` (lookup errors count as correct).
        pub fn check(&self, word: &str) -> bool {
            LIBRARY.with(|library| {
                library.as_ref().map_or(true, |library| unsafe {
                    (library.dict_check)(self.0, word.as_ptr().cast(), word.len() as isize) <= 0
                })
            })
        }
    }

    impl Drop for Dict {
        fn drop(&mut self) {
            // try_with: the library may already be gone at thread exit.
            let _ = LIBRARY.try_with(|library| {
                if let Some(library) = library {
                    unsafe { (library.free_dict)(library.broker, self.0) };
                }
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use language_core::{DeterministicTeXLexer, ProseText, TeXDialect};

    fn prose(source: &str) -> Vec<SourceRange> {
        ProseText::ranges(&DeterministicTeXLexer::tokenize(source, TeXDialect::Latex), source)
    }

    #[test]
    fn only_prose_words_reach_the_dictionary() {
        let source = "Helo don't \\label{sec:helo} $helo$ \\helo x2 helo's 'quoted' 2nd";
        let mut asked = Vec::new();
        let words = misspelled(source, &prose(source), |word| {
            asked.push(word.to_string());
            !word.starts_with("helo")
        });
        assert_eq!(asked, ["Helo", "don't", "helo's", "quoted"]);
        assert_eq!(words.iter().map(|r| &source[r.clone()]).collect::<Vec<_>>(), ["helo's"]);
    }

    #[test]
    fn a_document_tag_without_a_dictionary_falls_back_to_automatic() {
        assert_eq!(document_language(None, "de".into()), "de");
        assert_eq!(document_language(Some("xx_NOPE".into()), "de".into()), "");
    }

    /// Needs the Enchant 2 runtime and an en_US dictionary; skips otherwise.
    #[test]
    fn enchant_rejects_a_typo_in_prose_only() {
        let Some(languages) = available_languages() else {
            eprintln!("skipped: libenchant-2.so.2 is not installed");
            return;
        };
        if !languages.iter().any(|l| l == "en_US") {
            eprintln!("skipped: no en_US dictionary (have {languages:?})");
            return;
        }
        let source = "\\section{Intro}\\label{tpyo} This sentense is fine $tpyo$ \\tpyo.";
        let words = with_speller("en_US", |speller| {
            misspelled(source, &prose(source), |word| speller.dict.check(word))
        })
        .expect("en_US loads");
        assert_eq!(words.iter().map(|r| &source[r.clone()]).collect::<Vec<_>>(), ["sentense"]);
        assert!(dictionary_available("en_US"));
        assert!(!dictionary_available("xx_NOPE"));
    }

    #[test]
    fn automatic_language_follows_the_locale() {
        assert_eq!(resolve_language("ko_KR"), "ko_KR");
        assert_eq!(locale_tag("de_DE.UTF-8"), "de_DE");
        assert_eq!(locale_tag("sr_RS@latin"), "sr_RS");
        assert_eq!(locale_tag("C.UTF-8"), "en_US");
        assert_eq!(locale_tag(""), "en_US");
    }
}
