//! Spell checking of TeX prose through Enchant 2. The library is opened at
//! runtime, so builds need no Enchant headers; without the library or a
//! dictionary spell checking is simply unavailable.

use gtk4::prelude::*;
use language_core::SourceRange;
use std::cell::RefCell;
use std::collections::HashMap;
use std::ops::Range;
use unicode_segmentation::UnicodeSegmentation;

pub const MISSPELLED_TAG: &str = "pitex-misspelled";

/// Byte ranges of the prose words `is_correct` rejects. Words are runs of
/// letters with inner apostrophes; runs holding a digit and single letters
/// are skipped. A letter's combining marks, virama and joiners belong to it
/// (R9L-14), so the scan steps by grapheme cluster.
pub fn misspelled(source: &str, prose: &[SourceRange], mut is_correct: impl FnMut(&str) -> bool) -> Vec<Range<usize>> {
    let mut result = Vec::new();
    for range in prose {
        let base = range.utf8_offset as usize;
        let text = &source[base..range.end_utf8_offset() as usize];
        let mut word_start = None;
        let clusters = text.grapheme_indices(true).map(|(index, cluster)| (index, cluster.chars().next().unwrap_or(' ')));
        for (index, ch) in clusters.chain(std::iter::once((text.len(), ' '))) {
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
                    let word_range = offset..offset + word.len();
                    if language_core::ProseText::touches_accent_macro(source, word_range.clone()) {
                        continue;
                    }
                    if !is_correct(word) {
                        result.push(word_range);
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
    let Some(words) = with_underline_speller(language, |speller| {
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

#[derive(Default)]
struct Spellers {
    /// One per setting; `None` when its dictionary did not load, so a failed
    /// request is not retried on every highlight pass.
    by_setting: HashMap<String, Option<Speller>>,
    /// The setting whose dictionary drew the current underlines.
    current: Option<String>,
}

thread_local! {
    static SPELLERS: RefCell<Spellers> = RefCell::new(Spellers::default());
}

impl Spellers {
    fn speller(&mut self, setting: &str) -> Option<&mut Speller> {
        if !self.by_setting.contains_key(setting) {
            let tag = resolve_language(setting);
            let dict = enchant::Dict::request(&tag).or_else(|| {
                tag.split_once('_').and_then(|(language, _)| enchant::Dict::request(language))
            });
            self.by_setting.insert(setting.to_string(), dict.map(|dict| Speller { dict, cache: HashMap::new() }));
        }
        self.by_setting.get_mut(setting)?.as_mut()
    }
}

fn with_speller<R>(setting: &str, f: impl FnOnce(&mut Speller) -> R) -> Option<R> {
    SPELLERS.with(|cell| cell.borrow_mut().speller(setting).map(f))
}

/// `with_speller` for the underlines: the context menu then suggests, learns
/// and ignores in this dictionary, whatever Settings looks up meanwhile.
fn with_underline_speller<R>(setting: &str, f: impl FnOnce(&mut Speller) -> R) -> Option<R> {
    SPELLERS.with(|cell| {
        let mut spellers = cell.borrow_mut();
        spellers.current = Some(setting.to_string());
        spellers.speller(setting).map(f)
    })
}

/// The dictionary that drew the current underlines, if one loaded.
fn with_current_speller<R>(f: impl FnOnce(&mut Speller) -> R) -> Option<R> {
    SPELLERS.with(|cell| {
        let mut spellers = cell.borrow_mut();
        let current = spellers.current.clone()?;
        spellers.speller(&current).map(f)
    })
}

/// At most this many replacements, so Learn and Ignore stay on screen.
const MAX_SUGGESTIONS: usize = 5;

/// Replacements the current dictionary offers for `word`, best first.
pub fn suggestions(word: &str) -> Vec<String> {
    with_current_speller(|speller| {
        let mut words = speller.dict.suggest(word);
        words.truncate(MAX_SUGGESTIONS);
        words
    })
    .unwrap_or_default()
}

/// Learn Spelling: adds `word` to the user's personal dictionary for this
/// language, so it stays accepted after a restart.
pub fn learn(word: &str) {
    with_current_speller(|speller| {
        speller.dict.add(word);
        speller.cache.insert(word.to_string(), true);
    });
}

/// Ignore Spelling: accepts `word` until the app quits.
pub fn ignore(word: &str) {
    with_current_speller(|speller| {
        speller.dict.add_to_session(word);
        speller.cache.insert(word.to_string(), true);
    });
}

/// Right-clicking an underlined word puts its suggestions, Learn Spelling
/// and Ignore Spelling in the editor's context menu, as macOS does natively.
/// `accepted` runs after Learn or Ignore, whose word's underlines must go;
/// a replacement is an ordinary edit.
pub fn install_context_menu(view: &sourceview5::View, lang: &str, accepted: impl Fn() + 'static) {
    let accepted = std::rc::Rc::new(accepted);
    let target: std::rc::Rc<RefCell<Option<(String, gtk4::TextMark, gtk4::TextMark)>>> = Default::default();
    let group = gtk4::gio::SimpleActionGroup::new();
    let replace = gtk4::gio::SimpleAction::new("replace", Some(gtk4::glib::VariantTy::STRING));
    replace.connect_activate({
        let (view, target) = (view.downgrade(), target.clone());
        move |_, parameter| {
            let (Some(view), Some(word)) = (view.upgrade(), parameter.and_then(|p| p.str())) else { return };
            let Some((_, start, end)) = target.borrow().clone() else { return };
            if !view.is_editable() {
                return;
            }
            let buffer = view.buffer();
            let (mut from, mut to) = (buffer.iter_at_mark(&start), buffer.iter_at_mark(&end));
            buffer.begin_user_action();
            buffer.delete(&mut from, &mut to);
            buffer.insert(&mut from, word);
            buffer.end_user_action();
            // The word is gone: the Menu key must not offer its items again.
            view.set_extra_menu(None::<&gtk4::gio::MenuModel>);
        }
    });
    group.add_action(&replace);
    for (name, accept) in [("learn", learn as fn(&str)), ("ignore", ignore)] {
        let action = gtk4::gio::SimpleAction::new(name, None);
        let (target, accepted) = (target.clone(), accepted.clone());
        action.connect_activate(move |_, _| {
            let Some((word, _, _)) = target.borrow().clone() else { return };
            accept(&word);
            accepted();
        });
        group.add_action(&action);
    }
    view.insert_action_group("spell", Some(&group));

    let (no_guesses, learn_label, ignore_label) =
        (crate::l10n::tr(lang, "spell.no_guesses"), crate::l10n::tr(lang, "spell.learn"), crate::l10n::tr(lang, "spell.ignore"));
    let click = gtk4::GestureClick::new();
    click.set_button(3);
    // Before the view's own handler builds and shows the menu.
    click.set_propagation_phase(gtk4::PropagationPhase::Capture);
    let weak = view.downgrade();
    click.connect_pressed(move |_, _, x, y| {
        let Some(view) = weak.upgrade() else { return };
        let buffer = view.buffer();
        if let Some((_, start, end)) = target.borrow_mut().take() {
            buffer.delete_mark(&start);
            buffer.delete_mark(&end);
        }
        let Some((word, from, to)) = misspelled_word_at(&view, x, y) else {
            view.set_extra_menu(None::<&gtk4::gio::MenuModel>);
            return;
        };
        let menu = gtk4::gio::Menu::new();
        let guesses = gtk4::gio::Menu::new();
        // A read-only view cannot take a replacement.
        let suggested = if view.is_editable() { suggestions(&word) } else { Vec::new() };
        for guess in &suggested {
            let item = gtk4::gio::MenuItem::new(Some(guess), None);
            item.set_action_and_target_value(Some("spell.replace"), Some(&guess.to_variant()));
            guesses.append_item(&item);
        }
        if suggested.is_empty() {
            // No action: GTK shows the row greyed out.
            guesses.append(Some(&no_guesses), Some("spell.none"));
        }
        menu.append_section(None, &guesses);
        let accept = gtk4::gio::Menu::new();
        accept.append(Some(&learn_label), Some("spell.learn"));
        accept.append(Some(&ignore_label), Some("spell.ignore"));
        menu.append_section(None, &accept);
        *target.borrow_mut() = Some((word, buffer.create_mark(None, &from, true), buffer.create_mark(None, &to, false)));
        view.set_extra_menu(Some(&menu));
    });
    view.add_controller(click);
}

/// The underlined word under widget point `x`, `y`, with its bounds.
fn misspelled_word_at(view: &sourceview5::View, x: f64, y: f64) -> Option<(String, gtk4::TextIter, gtk4::TextIter)> {
    let buffer = view.buffer();
    let tag = buffer.tag_table().lookup(MISSPELLED_TAG)?;
    let (bx, by) = view.window_to_buffer_coords(gtk4::TextWindowType::Widget, x as i32, y as i32);
    let iter = view.iter_at_location(bx, by)?;
    if !iter.has_tag(&tag) {
        return None;
    }
    let (mut from, mut to) = (iter, iter);
    if !from.starts_tag(Some(&tag)) {
        from.backward_to_tag_toggle(Some(&tag));
    }
    to.forward_to_tag_toggle(Some(&tag));
    Some((buffer.text(&from, &to, false).to_string(), from, to))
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
        // Optional: an Enchant without them still checks, it just offers nothing.
        dict_suggest: Option<unsafe extern "C" fn(*mut c_void, *const c_char, isize, *mut usize) -> *mut *mut c_char>,
        free_string_list: Option<unsafe extern "C" fn(*mut c_void, *mut *mut c_char)>,
        dict_add: Option<unsafe extern "C" fn(*mut c_void, *const c_char, isize)>,
        dict_add_to_session: Option<unsafe extern "C" fn(*mut c_void, *const c_char, isize)>,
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
            dict_suggest: symbol(b"enchant_dict_suggest\0").map(|f| std::mem::transmute(f)),
            free_string_list: symbol(b"enchant_dict_free_string_list\0").map(|f| std::mem::transmute(f)),
            dict_add: symbol(b"enchant_dict_add\0").map(|f| std::mem::transmute(f)),
            dict_add_to_session: symbol(b"enchant_dict_add_to_session\0").map(|f| std::mem::transmute(f)),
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
                // Lazily: an eager `Dict(null)` would be dropped and freed.
                (!dict.is_null()).then(|| Dict(dict))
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

        pub fn suggest(&self, word: &str) -> Vec<String> {
            LIBRARY.with(|library| {
                let Some((suggest, free)) = library.as_ref().and_then(|l| l.dict_suggest.zip(l.free_string_list)) else {
                    return Vec::new();
                };
                let mut count = 0usize;
                unsafe {
                    let list = suggest(self.0, word.as_ptr().cast(), word.len() as isize, &mut count);
                    if list.is_null() {
                        return Vec::new();
                    }
                    let words = (0..count)
                        .map(|i| *list.add(i))
                        .filter(|w| !w.is_null())
                        .map(|w| CStr::from_ptr(w).to_string_lossy().into_owned())
                        .collect();
                    free(self.0, list);
                    words
                }
            })
        }

        pub fn add(&self, word: &str) {
            LIBRARY.with(|library| {
                if let Some(add) = library.as_ref().and_then(|l| l.dict_add) {
                    unsafe { add(self.0, word.as_ptr().cast(), word.len() as isize) };
                }
            });
        }

        pub fn add_to_session(&self, word: &str) {
            LIBRARY.with(|library| {
                if let Some(add) = library.as_ref().and_then(|l| l.dict_add_to_session) {
                    unsafe { add(self.0, word.as_ptr().cast(), word.len() as isize) };
                }
            });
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

    /// R9L-14: combining marks, a virama and ZWNJ stay inside the word.
    #[test]
    fn words_keep_their_marks_virama_and_joiners() {
        let source = "हिन्दी می\u{200c}خواهم cafe\u{301} nai\u{308}ve";
        let mut asked = Vec::new();
        misspelled(source, &prose(source), |word| {
            asked.push(word.to_string());
            true
        });
        assert_eq!(asked, ["हिन्दी", "می\u{200c}خواهم", "cafe\u{301}", "nai\u{308}ve"]);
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

    /// Needs the Enchant 2 runtime and an en_US dictionary; skips otherwise.
    #[test]
    fn the_current_dictionary_suggests_and_ignores_words() {
        if !available_languages().is_some_and(|l| l.iter().any(|l| l == "en_US")) {
            eprintln!("skipped: no Enchant en_US dictionary");
            return;
        }
        // The underlines choose the dictionary behind the menu.
        with_underline_speller("en_US", |_| ()).expect("en_US loads");
        let suggested = suggestions("sentense");
        assert!(suggested.iter().any(|w| w == "sentence"), "{suggested:?}");
        assert!(suggested.len() <= MAX_SUGGESTIONS);
        let source = "A Kullbackian sentence.";
        let flagged = |source: &str| {
            with_speller("en_US", |speller| misspelled(source, &prose(source), |word| speller.dict.check(word))).unwrap()
        };
        assert_eq!(flagged(source).len(), 1);
        // Settings looking up other languages must not move the menu to them.
        assert!(!dictionary_available("xx_NOPE"));
        for other in available_languages().unwrap().iter().filter(|l| *l != "en_US") {
            dictionary_available(other);
        }
        ignore("Kullbackian");
        assert!(flagged(source).is_empty());
    }

    #[test]
    fn automatic_language_follows_the_locale() {
        assert_eq!(resolve_language("ko_KR"), "ko_KR");
        assert_eq!(locale_tag("de_DE.UTF-8"), "de_DE");
        assert_eq!(locale_tag("sr_RS@latin"), "sr_RS");
        assert_eq!(locale_tag("C.UTF-8"), "en_US");
        assert_eq!(locale_tag(""), "en_US");
    }

    #[test]
    fn words_split_by_accent_macros_are_skipped() {
        let source = r#"Schr\"odinger and na\"ive caf\'e G\"odel sentense"#;
        let mut asked = Vec::new();
        let flagged = misspelled(source, &prose(source), |word| {
            asked.push(word.to_string());
            word == "and"
        });
        assert_eq!(asked, ["and", "sentense"]);
        assert_eq!(
            flagged.iter().map(|r| &source[r.clone()]).collect::<Vec<_>>(),
            ["sentense"]
        );
    }
}
