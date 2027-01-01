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
/// `LC_ALL`/`LC_MESSAGES`/`LANG`, or on Windows when those are absent, the
/// first available Windows language preference (R15W-30) falling back to English.
fn resolve_language(setting: &str) -> String {
    if !setting.is_empty() {
        return setting.to_string();
    }
    if let Some(locale) = posix_locale_env() {
        return locale_tag(&locale);
    }
    #[cfg(windows)]
    {
        let names = gtk4::glib::language_names();
        let candidates = automatic_language_candidates(None, names.iter().map(|s| s.as_str()));
        if let Some(available) = available_languages() {
            if let Some(found) = first_available_candidate(&candidates, &available) {
                return found;
            }
        }
    }
    "en_US".into()
}

fn posix_locale_env() -> Option<String> {
    ["LC_ALL", "LC_MESSAGES", "LANG"]
        .iter()
        .filter_map(|k| std::env::var(k).ok())
        .find(|v| !v.is_empty())
}

/// `ko_KR.UTF-8` → `ko_KR`; C/POSIX/unset → `en_US`.
fn locale_tag(locale: &str) -> String {
    let tag = locale.split(['.', '@']).next().unwrap_or("");
    if tag.is_empty() || tag == "C" || tag == "POSIX" { "en_US".into() } else { tag.into() }
}

/// Normalizes a BCP-47 / POSIX language preference (e.g. `fr-FR`, `ko_KR.UTF-8`,
/// `sr-RS@latin`) to an Enchant dictionary tag, skipping empty / `C` / `POSIX`.
#[cfg(any(windows, test))]
fn normalize_system_language_tag(raw: &str) -> Option<String> {
    let base = raw.split(['.', '@']).next().unwrap_or("");
    if base.is_empty() || base == "C" || base == "POSIX" {
        return None;
    }
    Some(base.replace('-', "_"))
}

/// Ordered dictionary candidates for Automatic (`setting == ""`).
/// When a POSIX locale variable is set, preserves exact `locale_tag` behavior;
/// otherwise collects normalized system language preferences with `"en_US"` as
/// the final fallback.
#[cfg(any(windows, test))]
fn automatic_language_candidates<'a>(
    posix_locale: Option<&str>,
    system_names: impl IntoIterator<Item = &'a str>,
) -> Vec<String> {
    if let Some(locale) = posix_locale.filter(|v| !v.is_empty()) {
        return vec![locale_tag(locale)];
    }
    let mut out = Vec::new();
    for raw in system_names {
        if let Some(tag) = normalize_system_language_tag(raw) {
            if !out.contains(&tag) {
                out.push(tag);
            }
        }
    }
    if !out.iter().any(|t| t == "en_US") {
        out.push("en_US".into());
    }
    out
}

#[cfg(any(windows, test))]
fn first_available_candidate(candidates: &[String], available: &[String]) -> Option<String> {
    for tag in candidates {
        if available.iter().any(|a| a == tag) {
            return Some(tag.clone());
        }
        if let Some((lang, _)) = tag.split_once('_') {
            if available.iter().any(|a| a == lang) {
                return Some(lang.to_string());
            }
        }
    }
    None
}

fn request_tag(tag: &str) -> Option<enchant::Dict> {
    enchant::Dict::request(tag).or_else(|| {
        tag.split_once('_').and_then(|(language, _)| enchant::Dict::request(language))
    })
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
            let dict = if setting.is_empty() {
                #[cfg(windows)]
                {
                    if let Some(locale) = posix_locale_env() {
                        request_tag(&locale_tag(&locale))
                    } else {
                        let names = gtk4::glib::language_names();
                        automatic_language_candidates(None, names.iter().map(|s| s.as_str()))
                            .iter()
                            .find_map(|tag| request_tag(tag))
                    }
                }
                #[cfg(not(windows))]
                {
                    let tag = resolve_language(setting);
                    request_tag(&tag)
                }
            } else {
                request_tag(setting)
            };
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
    let iter = crate::fold::iter_at_location(view, bx, by)?;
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

/// Whether the English dictionary loads and tells a typo from a word: what
/// the release checks of the Windows bundle ask of a copy of it.
pub fn finds_a_typo() -> bool {
    with_speller("en_US", |speller| speller.dict.check("sentence") && !speller.dict.check("sentense")).unwrap_or(false)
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
        let symbol = move |name: &[u8]| GetProcAddress(handle, name.as_ptr()).map(|f| f as *mut c_void);
        if handle.is_null() {
            return None;
        }
        if let (Some(look), Some(set), Some(prefix)) =
            (symbol(b"enchant_get_conf_dirs\0"), symbol(b"enchant_set_prefix_dir\0"), prefix(handle))
        {
            // R12W-08: Enchant reads its own path in the system's code page
            // and uses it as UTF-8, so under `C:\Users\홍길동` it found no
            // provider. The first call that needs a folder works that prefix
            // out and would replace ours, so it comes first.
            let look: unsafe extern "C" fn() -> *mut c_void = std::mem::transmute(look);
            let set: unsafe extern "C" fn(*const c_char) = std::mem::transmute(set);
            look();
            set(prefix.as_ptr());
        }
        Some(symbol)
    }

    /// The folder over the `bin` that holds the DLL, in UTF-8.
    #[cfg(windows)]
    unsafe fn prefix(dll: *mut c_void) -> Option<CString> {
        use std::os::windows::ffi::OsStringExt;
        let mut path = [0u16; 32768];
        let length = windows_sys::Win32::System::LibraryLoader::GetModuleFileNameW(dll, path.as_mut_ptr(), path.len() as u32);
        let path = std::path::PathBuf::from(std::ffi::OsString::from_wide(&path[..length as usize]));
        CString::new(path.parent()?.parent()?.to_str()?).ok()
    }

    #[cfg(any(windows, test))]
    struct ThreadLocaleGuard {
        configure: unsafe extern "C" fn(c_int) -> c_int,
        locale: unsafe extern "C" fn(c_int, *const c_char) -> *const c_char,
        category: c_int,
        mode: c_int,
        before: Option<CString>,
    }

    #[cfg(any(windows, test))]
    impl Drop for ThreadLocaleGuard {
        fn drop(&mut self) {
            unsafe {
                if let Some(before) = &self.before {
                    (self.locale)(self.category, before.as_ptr());
                }
                (self.configure)(self.mode);
            }
        }
    }

    #[cfg(any(windows, test))]
    pub(super) unsafe fn with_utf8_paths_using<R>(
        configure: unsafe extern "C" fn(c_int) -> c_int,
        locale: unsafe extern "C" fn(c_int, *const c_char) -> *const c_char,
        call: impl FnOnce() -> R,
    ) -> R {
        const PER_THREAD: c_int = 1;
        const LC_CTYPE: c_int = 2;
        let mode = configure(PER_THREAD);
        if mode == -1 {
            return call();
        }
        let mut guard = ThreadLocaleGuard {
            configure,
            locale,
            category: LC_CTYPE,
            mode,
            before: None,
        };
        let current = locale(LC_CTYPE, std::ptr::null());
        guard.before = (!current.is_null()).then(|| CStr::from_ptr(current).to_owned());
        locale(LC_CTYPE, b".UTF8\0".as_ptr().cast());
        call()
    }

    /// Runs a call in which Hunspell opens its dictionary or Enchant the
    /// personal word list. They hand a UTF-8 path to C functions, which on
    /// Windows read it in the system's code page, except under a UTF-8 locale
    /// (Windows 10 1803 or later).
    #[cfg(windows)]
    fn with_utf8_paths<R>(call: impl FnOnce() -> R) -> R {
        use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
        unsafe {
            let runtime = GetModuleHandleW(windows_sys::w!("ucrtbase.dll"));
            if runtime.is_null() {
                return call();
            }
            let (Some(configure), Some(locale)) = (
                GetProcAddress(runtime, b"_configthreadlocale\0".as_ptr()),
                GetProcAddress(runtime, b"setlocale\0".as_ptr()),
            ) else {
                return call();
            };
            let configure: unsafe extern "C" fn(c_int) -> c_int = std::mem::transmute(configure);
            let locale: unsafe extern "C" fn(c_int, *const c_char) -> *const c_char = std::mem::transmute(locale);
            with_utf8_paths_using(configure, locale, call)
        }
    }

    #[cfg(not(windows))]
    fn with_utf8_paths<R>(call: impl FnOnce() -> R) -> R {
        call()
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
                let dict = with_utf8_paths(|| unsafe {
                    let dict = (library.request_dict)(library.broker, tag.as_ptr());
                    if !dict.is_null() {
                        // Enchant reads the personal words at the first check.
                        (library.dict_check)(dict, b"0".as_ptr().cast(), 1);
                    }
                    dict
                });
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
                    with_utf8_paths(|| unsafe { add(self.0, word.as_ptr().cast(), word.len() as isize) });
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

    /// R12W-08: Pitex installed for the user 홍길동. A copy of this test and of
    /// Enchant runs there, and learns a word that a second run still knows.
    /// Needs Enchant with an en_US dictionary on `PATH`; skips otherwise.
    #[cfg(windows)]
    #[test]
    fn the_dictionary_loads_from_a_folder_outside_the_code_page() {
        const RESULT: &str = "PITEX_TEST_SPELLING_RESULT";
        if let Some(result) = std::env::var_os(RESULT) {
            let known = with_underline_speller("en_US", |speller| speller.dict.check("Kullbackian"));
            learn("Kullbackian");
            std::fs::write(result, format!("{} {known:?}", finds_a_typo())).unwrap();
            return;
        }
        let path = std::env::var_os("PATH").unwrap_or_default();
        let files = ["bin/libenchant-2-2.dll", "lib/enchant-2/enchant_hunspell.dll", "share/hunspell/en_US.aff", "share/hunspell/en_US.dic"];
        let installed = std::env::split_paths(&path)
            .filter_map(|folder| Some(folder.parent()?.to_path_buf()))
            .find(|prefix| files.iter().all(|file| prefix.join(file).is_file()));
        let Some(installed) = installed else { return eprintln!("skipped: no Enchant with an en_US dictionary") };
        let root = std::env::temp_dir().join(format!("pitex-홍길동-{}", crate::model::uuid_v4()));
        for file in files {
            let copy = root.join(file);
            std::fs::create_dir_all(copy.parent().unwrap()).unwrap();
            std::fs::copy(installed.join(file), copy).unwrap();
        }
        let exe = root.join("bin/pitex.exe");
        std::fs::copy(std::env::current_exe().unwrap(), &exe).unwrap();
        let result = root.join("result");
        let run = || {
            let _ = std::fs::remove_file(&result);
            let output = std::process::Command::new(&exe)
                .args(["--exact", "spell::tests::the_dictionary_loads_from_a_folder_outside_the_code_page"])
                .env(RESULT, &result)
                .env("ENCHANT_CONFIG_DIR", root.join("설정"))
                .output()
                .unwrap();
            std::fs::read_to_string(&result).unwrap_or_else(|_| String::from_utf8_lossy(&output.stderr).into_owned())
        };
        std::fs::create_dir_all(root.join("설정")).unwrap();
        let runs = [run(), run()];
        let _ = std::fs::remove_dir_all(&root);
        assert_eq!(runs, ["true Some(false)", "true Some(true)"]);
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

        // R15W-30: when POSIX locale vars are absent, system language
        // preferences are normalized and tried before falling back to en_US.
        let candidates = automatic_language_candidates(
            None,
            ["fr-FR", "ko_KR.UTF-8", "sr-RS@latin", "C", "POSIX", "fr_FR"],
        );
        assert_eq!(candidates, ["fr_FR", "ko_KR", "sr_RS", "en_US"]);
        assert_eq!(
            first_available_candidate(&candidates, &["en_US".into(), "ko_KR".into()]),
            Some("ko_KR".into())
        );
        assert_eq!(
            first_available_candidate(&candidates, &["en_US".into(), "fr".into()]),
            Some("fr".into())
        );
        assert_eq!(
            first_available_candidate(&candidates, &["en_US".into()]),
            Some("en_US".into())
        );
        // POSIX locale env still wins when present, preserving C/POSIX behavior.
        assert_eq!(
            automatic_language_candidates(Some("C.UTF-8"), ["ko-KR"]),
            ["en_US"]
        );
        assert_eq!(
            automatic_language_candidates(Some("de_DE.UTF-8"), ["ko-KR"]),
            ["de_DE"]
        );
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

    #[test]
    fn with_utf8_paths_handles_configure_failure_and_restores_on_unwind() {
        use std::ffi::{c_char, c_int, CStr};

        thread_local! {
            static LOG: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
            static FAIL_CONFIGURE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
        }
        unsafe extern "C" fn fake_configure(mode: c_int) -> c_int {
            LOG.with(|log| log.borrow_mut().push(format!("cfg({mode})")));
            if FAIL_CONFIGURE.with(|f| f.get()) {
                -1
            } else {
                2
            }
        }
        unsafe extern "C" fn fake_locale(cat: c_int, loc: *const c_char) -> *const c_char {
            if loc.is_null() {
                LOG.with(|log| log.borrow_mut().push(format!("loc({cat},null)")));
                b"Korean_Korea.949\0".as_ptr().cast()
            } else {
                let s = CStr::from_ptr(loc).to_string_lossy().into_owned();
                LOG.with(|log| log.borrow_mut().push(format!("loc({cat},{s})")));
                loc
            }
        }

        // Normal path: switches to .UTF8 and restores previous locale + mode.
        LOG.with(|log| log.borrow_mut().clear());
        FAIL_CONFIGURE.with(|f| f.set(false));
        let val = unsafe { enchant::with_utf8_paths_using(fake_configure, fake_locale, || 42) };
        assert_eq!(val, 42);
        assert_eq!(
            LOG.with(|log| log.borrow().clone()),
            vec!["cfg(1)", "loc(2,null)", "loc(2,.UTF8)", "loc(2,Korean_Korea.949)", "cfg(2)"]
        );

        // R14W-52: _configthreadlocale returning -1 skips setlocale and never calls cfg(-1).
        LOG.with(|log| log.borrow_mut().clear());
        FAIL_CONFIGURE.with(|f| f.set(true));
        let val = unsafe { enchant::with_utf8_paths_using(fake_configure, fake_locale, || 7) };
        assert_eq!(val, 7);
        assert_eq!(LOG.with(|log| log.borrow().clone()), vec!["cfg(1)"]);

        // R14W-52: panic inside call() still restores locale and mode via Drop guard.
        LOG.with(|log| log.borrow_mut().clear());
        FAIL_CONFIGURE.with(|f| f.set(false));
        let panicked = std::panic::catch_unwind(|| unsafe {
            enchant::with_utf8_paths_using(fake_configure, fake_locale, || panic!("boom"));
        });
        assert!(panicked.is_err());
        assert_eq!(
            LOG.with(|log| log.borrow().clone()),
            vec!["cfg(1)", "loc(2,null)", "loc(2,.UTF8)", "loc(2,Korean_Korea.949)", "cfg(2)"]
        );
    }
}
