// Pitex-authored bindings to the existing system ICU library.
// SPDX-License-Identifier: AGPL-3.0-or-later
// ICU supplies Unicode algorithms, not Biber/Perl implementation code. These
// handles are local to one auxiliary pass and never survive engine checkpoints.
#[cfg(pitex_native_icu)]
mod native {
    use std::ffi::{c_char, c_void, CString};

    extern "C" {
        #[link_name = concat!("ucol_open_", env!("PITEX_PREVIEW_ICU_MAJOR"))]
        fn col_open(locale: *const c_char, status: *mut i32) -> *mut c_void;
        #[link_name = concat!("ucol_openRules_", env!("PITEX_PREVIEW_ICU_MAJOR"))]
        fn col_open_rules(
            rules: *const u16,
            rules_length: i32,
            normalization_mode: i32,
            strength: i32,
            parse_error: *mut c_void,
            status: *mut i32,
        ) -> *mut c_void;
        #[link_name = concat!("ucol_close_", env!("PITEX_PREVIEW_ICU_MAJOR"))]
        fn col_close(collator: *mut c_void);
        #[link_name = concat!("ucol_setAttribute_", env!("PITEX_PREVIEW_ICU_MAJOR"))]
        fn col_attribute(collator: *mut c_void, attribute: i32, value: i32, status: *mut i32);
        #[link_name = concat!("ucol_setReorderCodes_", env!("PITEX_PREVIEW_ICU_MAJOR"))]
        fn col_reorder(collator: *mut c_void, codes: *const i32, length: i32, status: *mut i32);
        #[link_name = concat!("ucol_getSortKey_", env!("PITEX_PREVIEW_ICU_MAJOR"))]
        fn col_key(
            collator: *const c_void,
            source: *const u16,
            length: i32,
            out: *mut u8,
            capacity: i32,
        ) -> i32;
        #[link_name = concat!("uregex_open_", env!("PITEX_PREVIEW_ICU_MAJOR"))]
        fn re_open(
            pattern: *const u16,
            length: i32,
            flags: u32,
            parse_error: *mut c_void,
            status: *mut i32,
        ) -> *mut c_void;
        #[link_name = concat!("uregex_close_", env!("PITEX_PREVIEW_ICU_MAJOR"))]
        fn re_close(expression: *mut c_void);
        #[link_name = concat!("uregex_setText_", env!("PITEX_PREVIEW_ICU_MAJOR"))]
        fn re_text(expression: *mut c_void, text: *const u16, length: i32, status: *mut i32);
        #[link_name = concat!("uregex_findNext_", env!("PITEX_PREVIEW_ICU_MAJOR"))]
        fn re_next(expression: *mut c_void, status: *mut i32) -> i8;
        #[link_name = concat!("uregex_start_", env!("PITEX_PREVIEW_ICU_MAJOR"))]
        fn re_start(expression: *mut c_void, group: i32, status: *mut i32) -> i32;
        #[link_name = concat!("uregex_end_", env!("PITEX_PREVIEW_ICU_MAJOR"))]
        fn re_end(expression: *mut c_void, group: i32, status: *mut i32) -> i32;
        #[link_name = concat!("uregex_groupCount_", env!("PITEX_PREVIEW_ICU_MAJOR"))]
        fn re_count(expression: *mut c_void, status: *mut i32) -> i32;
        #[link_name = concat!("uregex_groupNumberFromName_", env!("PITEX_PREVIEW_ICU_MAJOR"))]
        fn re_named(
            expression: *mut c_void,
            name: *const u16,
            length: i32,
            status: *mut i32,
        ) -> i32;
        #[link_name = concat!("uregex_setTimeLimit_", env!("PITEX_PREVIEW_ICU_MAJOR"))]
        fn re_time(expression: *mut c_void, limit: i32, status: *mut i32);
        #[link_name = concat!("uregex_setStackLimit_", env!("PITEX_PREVIEW_ICU_MAJOR"))]
        fn re_stack(expression: *mut c_void, limit: i32, status: *mut i32);
        #[link_name = concat!("u_errorName_", env!("PITEX_PREVIEW_ICU_MAJOR"))]
        fn error_name(status: i32) -> *const c_char;
        #[link_name = concat!("unorm2_getNFDInstance_", env!("PITEX_PREVIEW_ICU_MAJOR"))]
        fn nfd(status: *mut i32) -> *const c_void;
        #[link_name = concat!("unorm2_getNFCInstance_", env!("PITEX_PREVIEW_ICU_MAJOR"))]
        fn nfc(status: *mut i32) -> *const c_void;
        #[link_name = concat!("unorm2_normalize_", env!("PITEX_PREVIEW_ICU_MAJOR"))]
        fn normalize_utf16(
            normalizer: *const c_void,
            source: *const u16,
            length: i32,
            destination: *mut u16,
            capacity: i32,
            status: *mut i32,
        ) -> i32;
        #[link_name = concat!("ucnv_open_", env!("PITEX_PREVIEW_ICU_MAJOR"))]
        fn conv_open(name: *const c_char, status: *mut i32) -> *mut c_void;
        #[link_name = concat!("ucnv_close_", env!("PITEX_PREVIEW_ICU_MAJOR"))]
        fn conv_close(converter: *mut c_void);
        #[link_name = concat!("ucnv_toUChars_", env!("PITEX_PREVIEW_ICU_MAJOR"))]
        fn conv_decode(
            converter: *mut c_void,
            destination: *mut u16,
            capacity: i32,
            source: *const c_char,
            length: i32,
            status: *mut i32,
        ) -> i32;
        #[link_name = concat!("ucnv_fromUChars_", env!("PITEX_PREVIEW_ICU_MAJOR"))]
        fn conv_encode(
            converter: *mut c_void,
            destination: *mut c_char,
            capacity: i32,
            source: *const u16,
            length: i32,
            status: *mut i32,
        ) -> i32;
    }
    fn check(status: i32) -> Result<(), String> {
        if status <= 0 {
            Ok(())
        } else {
            Err(unsafe {
                std::ffi::CStr::from_ptr(error_name(status))
                    .to_string_lossy()
                    .into_owned()
            })
        }
    }
    struct Converter(*mut c_void);
    impl Drop for Converter {
        fn drop(&mut self) {
            unsafe { conv_close(self.0) }
        }
    }
    impl Converter {
        fn new(encoding: &str) -> Option<Self> {
            // A plain name, never a path or a converter option.
            if encoding.is_empty() || !encoding.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') {
                return None;
            }
            let name = CString::new(encoding).ok()?;
            let mut status = 0;
            let converter = unsafe { conv_open(name.as_ptr(), &mut status) };
            (status <= 0 && !converter.is_null()).then_some(Self(converter))
        }
        fn decode(&self, bytes: &[u8]) -> Option<String> {
            let length = i32::try_from(bytes.len()).ok()?;
            // No character set has a byte that stands for more than two units.
            let mut units = vec![0u16; bytes.len() * 2 + 1];
            let capacity = i32::try_from(units.len()).ok()?;
            let mut status = 0;
            let length = unsafe { conv_decode(self.0, units.as_mut_ptr(), capacity, bytes.as_ptr().cast(), length, &mut status) };
            check(status).ok()?;
            units.truncate(usize::try_from(length).ok()?);
            String::from_utf16(&units).ok()
        }
    }
    /// The text of a file in another encoding than UTF-8.
    pub(crate) fn decode(bytes: &[u8], encoding: &str) -> Option<String> {
        Converter::new(encoding)?.decode(bytes)
    }
    /// The bytes of a text in an encoding that has all its characters.
    pub(crate) fn encode(text: &str, encoding: &str) -> Option<Vec<u8>> {
        let converter = Converter::new(encoding)?;
        let units = text.encode_utf16().collect::<Vec<_>>();
        let mut bytes = vec![0u8; units.len() * 8 + 1];
        let mut status = 0;
        let (length, capacity) = (i32::try_from(units.len()).ok()?, i32::try_from(bytes.len()).ok()?);
        let length = unsafe { conv_encode(converter.0, bytes.as_mut_ptr().cast(), capacity, units.as_ptr(), length, &mut status) };
        check(status).ok()?;
        bytes.truncate(usize::try_from(length).ok()?);
        // ICU writes a substitute for what the encoding lacks.
        (converter.decode(&bytes)? == text).then_some(bytes)
    }
    // The documented bibliography interchange normalizes input to NFD and
    // UTF-8 output to NFC. In particular \p{L} excludes decomposed accent marks.
    pub(crate) fn normalize(text: &str, compose: bool) -> Result<String, String> {
        // ICU rejects an empty buffer: the source and the result share an address.
        if text.is_empty() {
            return Ok(String::new());
        }
        let source = text.encode_utf16().collect::<Vec<_>>();
        let mut status = 0;
        let normalizer = unsafe {
            if compose {
                nfc(&mut status)
            } else {
                nfd(&mut status)
            }
        };
        check(status)?;
        let length = unsafe {
            normalize_utf16(
                normalizer,
                source.as_ptr(),
                source.len() as i32,
                std::ptr::null_mut(),
                0,
                &mut status,
            )
        };
        if status != 15 {
            check(status)?;
        }
        if length < 0 || length > 16 * 1024 * 1024 {
            return Err("Bibliography normalization output limit exceeded".into());
        }
        let mut result = vec![0; length as usize];
        status = 0;
        unsafe {
            normalize_utf16(
                normalizer,
                source.as_ptr(),
                source.len() as i32,
                result.as_mut_ptr(),
                length,
                &mut status,
            );
        }
        check(status)?;
        String::from_utf16(&result).map_err(|_| "Invalid Unicode normalization result".into())
    }
    enum LocaleOverride {
        Locale(&'static str),
        Rules(&'static str),
    }
    // Biber sorts with Perl's Unicode::Collate::Locale, whose rules differ from
    // newer CLDR/ICU for a handful of locales and legacy collation variants.
    fn biber_collation_override(locale: &str, upper: bool) -> Option<LocaleOverride> {
        let (base, keywords) = locale.split_once('@').unwrap_or((locale, ""));
        let base = base.split('.').next().unwrap_or(base);
        let mut parts = base.split(['_', '-']).filter(|part| !part.is_empty());
        let lang = parts.next()?.to_ascii_lowercase();
        let rest: Vec<String> = parts.map(|part| part.to_ascii_lowercase()).collect();
        let collation = keywords
            .split(';')
            .find_map(|pair| {
                let (key, value) = pair.split_once('=')?;
                key.eq_ignore_ascii_case("collation")
                    .then(|| value.to_ascii_lowercase())
            })
            .or_else(|| {
                rest.iter()
                    .find(|part| matches!(part.as_str(), "phonebook" | "traditional" | "reformed"))
                    .cloned()
            });
        let region = rest
            .first()
            .filter(|part| part.len() == 2 && part.bytes().all(|b| b.is_ascii_alphabetic()))
            .map(String::as_str);
        match (lang.as_str(), region, collation.as_deref()) {
            ("sv", _, Some("reformed")) => Some(LocaleOverride::Locale("sv")),
            ("sv", _, None) => Some(LocaleOverride::Rules("[import sv]&V<<w<<<W")),
            ("fi", _, Some("phonebook")) => Some(LocaleOverride::Rules("[import fi]&ð<<đ<<<Đ")),
            ("fi", _, None) => Some(LocaleOverride::Rules("[import fi]&V<<w<<<W&ð<<đ<<<Đ")),
            ("ca", _, None) => Some(LocaleOverride::Rules(if upper {
                "&C<ch<<<Ch<<<cH<<<CH&L<ll<<<l·l<<<Ll<<<L·l<<<lL<<<l·L<<<LL<<<L·L"
            } else {
                "&C<ch<<<cH<<<Ch<<<CH&L<ll<<<l·l<<<lL<<<l·L<<<Ll<<<L·l<<<LL<<<L·L"
            })),
            ("gl", _, None) => Some(LocaleOverride::Locale("")),
            ("sl", _, None) => Some(LocaleOverride::Rules("&C<č<<<Č&S<š<<<Š&Z<ž<<<Ž")),
            ("lv", _, None) => Some(LocaleOverride::Rules(
                "&[before 1]D<č<<<Č&[before 1]H<ģ<<<Ģ&[before 1]L<ķ<<<Ķ&[before 1]M<ļ<<<Ļ&[before 1]O<ņ<<<Ņ&[before 1]S<ŗ<<<Ŗ&[before 1]T<š<<<Š&[before 1]Ʒ<ž<<<Ž",
            )),
            ("da", _, None) => Some(LocaleOverride::Rules("[import da]&ä<<ę<<<Ę&ő<<œ<<<Œ")),
            ("de", Some("at"), Some("phonebook")) => Some(LocaleOverride::Rules(
                "&A<ä<<<Ä&O<ö<<<Ö&U<ü<<<Ü&ss<<<ß<<<ẞ",
            )),
            ("de", _, Some("phonebook")) => {
                Some(LocaleOverride::Rules("&æ<<ä<<<Ä&œ<<ö<<<Ö&ue<<ü<<<Ü"))
            }
            ("es", _, Some("traditional")) => {
                Some(LocaleOverride::Locale("es@collation=traditional"))
            }
            _ => None,
        }
    }
    pub(crate) struct Collator(*mut c_void);
    impl Drop for Collator {
        fn drop(&mut self) {
            unsafe { col_close(self.0) }
        }
    }
    impl Collator {
        pub(crate) fn new(locale: &str, case: bool, upper: bool) -> Result<Self, String> {
            let mut status = 0;
            let collator = match biber_collation_override(locale, upper) {
                Some(LocaleOverride::Rules(rules)) => {
                    let units = rules.encode_utf16().collect::<Vec<_>>();
                    unsafe {
                        col_open_rules(
                            units.as_ptr(),
                            units.len() as i32,
                            17,
                            if case { 2 } else { 1 },
                            std::ptr::null_mut(),
                            &mut status,
                        )
                    }
                }
                Some(LocaleOverride::Locale(mapped)) => {
                    let locale =
                        CString::new(mapped).map_err(|_| "NUL in bibliography sorting locale")?;
                    unsafe { col_open(locale.as_ptr(), &mut status) }
                }
                None => {
                    let locale =
                        CString::new(locale).map_err(|_| "NUL in bibliography sorting locale")?;
                    unsafe { col_open(locale.as_ptr(), &mut status) }
                }
            };
            check(status)?;
            if collator.is_null() {
                return Err("ICU returned a null collator".into());
            }
            let result = Self(collator);
            // UCOL_NORMALIZATION_MODE=4, UCOL_CASE_FIRST=2, UCOL_STRENGTH=5.
            // Secondary strength preserves accents but ignores case, as sortcase=false.
            unsafe {
                col_attribute(collator, 4, 17, &mut status);
                col_attribute(collator, 2, if upper { 25 } else { 24 }, &mut status);
                col_attribute(collator, 5, if case { 2 } else { 1 }, &mut status);
                // UCOL_REORDER_CODE_NONE=103. ICU puts the script of the language
                // first, Biber the Latin letters.
                col_reorder(collator, &103, 1, &mut status);
            }
            check(status)?;
            Ok(result)
        }
        pub(crate) fn key(&self, text: &str) -> Vec<u8> {
            let source = text.encode_utf16().collect::<Vec<_>>();
            let size = unsafe {
                col_key(
                    self.0,
                    source.as_ptr(),
                    source.len() as i32,
                    std::ptr::null_mut(),
                    0,
                )
            };
            let mut key = vec![0; size.max(0) as usize];
            unsafe {
                col_key(
                    self.0,
                    source.as_ptr(),
                    source.len() as i32,
                    key.as_mut_ptr(),
                    size,
                );
            }
            key
        }
        /// Primary-level collation weight bytes (before the first 0x01/0x00 level separator).
        pub(crate) fn primary_key(&self, text: &str) -> Vec<u8> {
            let key = self.key(text);
            let end = key.iter().position(|&b| b <= 1).unwrap_or(key.len());
            key[..end].to_vec()
        }
    }
    struct Expression(*mut c_void);
    impl Drop for Expression {
        fn drop(&mut self) {
            unsafe { re_close(self.0) }
        }
    }
    // ICU accepts the usual Perl lookarounds, captures, backreferences, atomic
    // groups, possessive quantifiers, inline flags and Unicode properties. Normalize
    // Perl's alternative spelling for named groups and explicit backreferences.
    fn pattern_spelling(pattern: &str) -> Result<String, String> {
        let mut out = String::new();
        let mut chars = pattern.chars().peekable();
        let mut class = false;
        let mut quoted = false;
        let (mut depth, mut alternatives) = (0, false);
        while let Some(c) = chars.next() {
            if c == '\\' {
                let Some(next) = chars.next() else {
                    out.push(c);
                    break;
                };
                if !class && next == 'Q' {
                    quoted = true;
                } else if quoted && next == 'E' {
                    quoted = false;
                }
                if !class && !quoted && next == 'K' && depth == 0 && !alternatives {
                    // The match starts here; what is in front of it stays.
                    out = format!("(?<={out})");
                    continue;
                }
                if !class && !quoted && (next == 'g' || next == 'k') && chars.peek() == Some(&'{') {
                    chars.next();
                    let mut name = String::new();
                    let mut closed = false;
                    while let Some(c) = chars.next() {
                        if c == '}' {
                            closed = true;
                            break;
                        }
                        name.push(c);
                    }
                    if !closed {
                        return Err("Unclosed Perl bibliography backreference".into());
                    }
                    if name.starts_with(['-', '+']) {
                        return Err(
                            "Relative Perl bibliography backreferences are unsupported".into()
                        );
                    }
                    if next == 'g' && !name.is_empty() && name.chars().all(|c| c.is_ascii_digit()) {
                        out.push('\\');
                        out.push_str(&name);
                    } else {
                        out.push_str("\\k<");
                        out.push_str(&name);
                        out.push('>');
                    }
                } else {
                    out.push('\\');
                    out.push(next);
                }
                continue;
            }
            if quoted {
                out.push(c);
                continue;
            }
            if c == '[' {
                class = true;
            } else if c == ']' {
                class = false;
            } else if !class {
                match c {
                    '(' => depth += 1,
                    ')' => depth -= 1,
                    '|' => alternatives |= depth == 0,
                    _ => {}
                }
            }
            out.push(c);
            if !class && c == '(' && chars.peek() == Some(&'?') {
                chars.next();
                out.push('?');
                if chars.peek() == Some(&'\'') {
                    chars.next();
                    out.push('<');
                    while let Some(c) = chars.next() {
                        if c == '\'' {
                            break;
                        }
                        out.push(c);
                    }
                    out.push('>');
                }
            }
        }
        Ok(out)
    }
    fn capture(expression: &Expression, source: &[u16], group: i32) -> Result<String, String> {
        let mut status = 0;
        let start = unsafe { re_start(expression.0, group, &mut status) };
        let end = unsafe { re_end(expression.0, group, &mut status) };
        check(status)?;
        if start < 0 {
            return Ok(String::new());
        }
        let value = source
            .get(start as usize..end as usize)
            .ok_or("Invalid ICU capture range")?;
        String::from_utf16(value).map_err(|_| "Invalid Unicode capture".into())
    }
    // Replacement text is data. Interpret Perl's documented capture and case
    // interpolation forms without evaluating Perl, variables, or executable code.
    fn replacement(expression: &Expression, source: &[u16], value: &str) -> Result<String, String> {
        let mut status = 0;
        let count = unsafe { re_count(expression.0, &mut status) };
        check(status)?;
        let mut chars = value.chars().peekable();
        let mut out = String::new();
        let mut case = None;
        let mut once = None;
        while let Some(c) = chars.next() {
            let piece = if c == '\\' {
                match chars.next() {
                    Some('U') => {
                        case = Some(true);
                        continue;
                    }
                    Some('L') => {
                        case = Some(false);
                        continue;
                    }
                    Some('u') => {
                        once = Some(true);
                        continue;
                    }
                    Some('l') => {
                        once = Some(false);
                        continue;
                    }
                    Some('E') => {
                        case = None;
                        continue;
                    }
                    Some('n') => "\n".into(),
                    Some('r') => "\r".into(),
                    Some('t') => "\t".into(),
                    Some('x') => {
                        let mut look = chars.clone();
                        let decoded = if look.next_if_eq(&'{').is_some() {
                            let mut digits = String::new();
                            while let Some(d) = look.next_if(char::is_ascii_hexdigit) {
                                digits.push(d);
                            }
                            if !digits.is_empty() && look.next_if_eq(&'}').is_some() {
                                u32::from_str_radix(&digits, 16)
                                    .ok()
                                    .and_then(char::from_u32)
                            } else {
                                None
                            }
                        } else {
                            let mut digits = String::new();
                            while digits.len() < 2 {
                                let Some(d) = look.next_if(char::is_ascii_hexdigit) else {
                                    break;
                                };
                                digits.push(d);
                            }
                            if !digits.is_empty() {
                                u32::from_str_radix(&digits, 16)
                                    .ok()
                                    .and_then(char::from_u32)
                            } else {
                                None
                            }
                        };
                        if let Some(ch) = decoded {
                            chars = look;
                            ch.to_string()
                        } else {
                            "\\x".into()
                        }
                    }
                    Some(c) => c.to_string(),
                    None => "\\".into(),
                }
            } else if c == '$' {
                if chars.peek().is_some_and(|c| c.is_ascii_digit()) || chars.peek() == Some(&'{') {
                    let brace = chars.peek() == Some(&'{');
                    if brace {
                        chars.next();
                    }
                    let mut number = String::new();
                    while chars.peek().is_some_and(|c| c.is_ascii_digit()) {
                        number.push(chars.next().unwrap());
                    }
                    if brace && chars.next() != Some('}') {
                        return Err("Unsupported bibliography replacement variable".into());
                    }
                    let group = number
                        .parse::<i32>()
                        .map_err(|_| "Unsupported bibliography replacement variable")?;
                    if group > count {
                        String::new()
                    } else {
                        capture(expression, source, group)?
                    }
                } else if chars.peek() == Some(&'+') {
                    chars.next();
                    if chars.next() != Some('{') {
                        return Err("Unsupported bibliography replacement variable".into());
                    }
                    let mut name = String::new();
                    let mut closed = false;
                    while let Some(c) = chars.next() {
                        if c == '}' {
                            closed = true;
                            break;
                        }
                        name.push(c);
                    }
                    if !closed {
                        return Err("Unclosed bibliography replacement capture name".into());
                    }
                    let name = name.encode_utf16().collect::<Vec<_>>();
                    let group = unsafe {
                        re_named(expression.0, name.as_ptr(), name.len() as i32, &mut status)
                    };
                    check(status)?;
                    capture(expression, source, group)?
                } else if chars.peek() == Some(&'&') {
                    chars.next();
                    capture(expression, source, 0)?
                } else if chars.peek() == Some(&'`') || chars.peek() == Some(&'\'') {
                    let pre = chars.next() == Some('`');
                    let index = unsafe {
                        if pre {
                            re_start(expression.0, 0, &mut status)
                        } else {
                            re_end(expression.0, 0, &mut status)
                        }
                    } as usize;
                    check(status)?;
                    String::from_utf16(if pre {
                        &source[..index]
                    } else {
                        &source[index..]
                    })
                    .map_err(|_| "Invalid Unicode replacement")?
                } else if chars.peek().is_some_and(|c| c.is_alphabetic() || *c == '_') {
                    return Err(
                        "Executable or variable Perl bibliography replacements are unsupported"
                            .into(),
                    );
                } else {
                    "$".into()
                }
            } else {
                c.to_string()
            };
            for c in piece.chars() {
                match once.take().or(case) {
                    Some(true) => out.extend(c.to_uppercase()),
                    Some(false) => out.extend(c.to_lowercase()),
                    None => out.push(c),
                }
            }
        }
        Ok(out)
    }
    fn expression(
        pattern: &str,
        text: &str,
        insensitive: bool,
    ) -> Result<(Expression, Vec<u16>), String> {
        if pattern.len() > 65_536 || text.len() > 16 * 1024 * 1024 {
            return Err("Bibliography regex input limit exceeded".into());
        }
        let pattern = normalize(&pattern_spelling(pattern)?, false)?
            .encode_utf16()
            .collect::<Vec<_>>();
        let source = normalize(text, false)?.encode_utf16().collect::<Vec<_>>();
        let mut status = 0;
        let pointer = unsafe {
            re_open(
                pattern.as_ptr(),
                pattern.len() as i32,
                512 | if insensitive { 2 } else { 0 },
                std::ptr::null_mut(),
                &mut status,
            )
        };
        check(status)?;
        if pointer.is_null() {
            return Err("ICU returned a null regex".into());
        }
        let expression = Expression(pointer);
        unsafe {
            re_time(pointer, 100, &mut status);
            re_stack(pointer, 8 * 1024 * 1024, &mut status);
            re_text(pointer, source.as_ptr(), source.len() as i32, &mut status);
        }
        check(status)?;
        Ok((expression, source))
    }
    /// What Perl's `m//g` returns in list context: the groups of every match,
    /// or the matches themselves for a pattern without groups. Empty without a
    /// match. Maps name them by $1 to $99, so more are not collected.
    pub(crate) fn captures(pattern: &str, text: &str, insensitive: bool) -> Result<Vec<String>, String> {
        let (expression, source) = expression(pattern, text, insensitive)?;
        let mut status = 0;
        let count = unsafe { re_count(expression.0, &mut status) };
        check(status)?;
        let mut found = Vec::new();
        while found.len() < 99 && unsafe { re_next(expression.0, &mut status) } != 0 {
            for group in count.min(1)..=count {
                found.push(normalize(&capture(&expression, &source, group)?, true)?);
            }
        }
        check(status)?;
        Ok(found)
    }
    pub(crate) fn regex(
        pattern: &str,
        text: &str,
        insensitive: bool,
        replace: Option<&str>,
    ) -> Result<(bool, Option<String>), String> {
        let (expression, source) = expression(pattern, text, insensitive)?;
        let pointer = expression.0;
        let replacement_text = replace
            .map(|replacement| normalize(replacement, false))
            .transpose()?;
        let replace = replacement_text.as_deref();
        let mut status = 0;
        let mut found = false;
        let mut result = String::new();
        let mut last = 0usize;
        loop {
            let matched = unsafe { re_next(pointer, &mut status) } != 0;
            check(status)?;
            if !matched {
                break;
            }
            found = true;
            let Some(replace) = replace else {
                return Ok((true, None));
            };
            let start = unsafe { re_start(pointer, 0, &mut status) } as usize;
            let end = unsafe { re_end(pointer, 0, &mut status) } as usize;
            check(status)?;
            result.push_str(
                &String::from_utf16(&source[last..start]).map_err(|_| "Invalid Unicode match")?,
            );
            result.push_str(&replacement(&expression, &source, replace)?);
            if result.len() > 16 * 1024 * 1024 {
                return Err("Bibliography replacement output limit exceeded".into());
            }
            last = end;
        }
        if replace.is_some() {
            result.push_str(
                &String::from_utf16(&source[last..]).map_err(|_| "Invalid Unicode tail")?,
            );
        }
        Ok((
            found,
            replace.map(|_| normalize(&result, true)).transpose()?,
        ))
    }
    #[cfg(test)]
    mod tests {
        use super::*;
        #[test]
        fn unicode_empty_matches_and_quoted_pattern() {
            assert_eq!(
                regex("(?=.)", "é😊", false, Some("-")).unwrap(),
                (true, Some("-e-\u{301}-😊".into()))
            );
            assert_eq!(regex("e+", "", false, Some("-")).unwrap(), (false, Some(String::new())));
            assert_eq!(regex("[ae]", "area", false, Some("")).unwrap(), (true, Some("r".into())));
            assert!(
                regex(r"\Q\g{1}(?'name')\E", r"\g{1}(?'name')", false, None)
                    .unwrap()
                    .0
            );
        }
        #[test]
        fn a_match_can_start_behind_text_that_stays() {
            assert_eq!(regex(r"(?:\A|[^{])\K\.([^\d}])", "v. {.x} .5", false, Some("$1")).unwrap(), (true, Some("v {.x} .5".into())));
            assert!(regex(r"x|a\Kb", "ab", false, None).is_err());
        }
        #[test]
        fn encodings_take_only_the_characters_they_have() {
            assert_eq!(decode(b"M\xfcller \xb9", "iso-8859-2").unwrap(), "Müller š");
            assert_eq!(encode("Müller š", "iso-8859-2").unwrap(), b"M\xfcller \xb9");
            assert_eq!(encode("Müller š", "latin1"), None);
            for name in ["", "nothing", "../latin1", "latin1,swaplfnl"] {
                assert_eq!(decode(b"a", name), None, "{name}");
            }
        }
        #[test]
        fn captures_follow_perl_list_matches() {
            assert_eq!(captures("(a)(x)?|b", "ab", false).unwrap(), ["a", "", "", ""]);
            assert_eq!(captures("[a-c]", "abd", false).unwrap(), ["a", "b"]);
            assert_eq!(captures("(É)", "é", true).unwrap(), ["é"]);
            assert!(captures("(z)", "ab", false).unwrap().is_empty());
        }
        #[test]
        fn unsupported_perl_is_reported() {
            for pattern in [r"\g{1", r"\g{-1}", "(?R)", "(?{system('false')})"] {
                assert!(regex(pattern, "text", false, None).is_err(), "{pattern}");
            }
            assert!(regex("(text)", "text", false, Some("$variable")).is_err());
        }
        #[test]
        fn canonical_collation_and_case_settings() {
            let english = Collator::new("en_US", false, true).unwrap();
            assert_eq!(english.key("é"), english.key("e\u{301}"));
            assert_eq!(english.key("Alpha"), english.key("alpha"));
            let swedish = Collator::new("sv_SE", true, true).unwrap();
            assert!(swedish.key("Z") < swedish.key("Å"));
            for (locale, letter) in [("zh@collation=pinyin", "大"), ("ru_RU", "Б")] {
                let collator = Collator::new(locale, true, true).unwrap();
                assert!(collator.key("Z") < collator.key(letter), "{locale}");
            }
            let upper = Collator::new("en_US", true, true).unwrap();
            let lower = Collator::new("en_US", true, false).unwrap();
            assert!(upper.key("Alpha") < upper.key("alpha"));
            assert!(lower.key("alpha") < lower.key("Alpha"));
        }
        #[test]
        fn hex_escapes_decode_valid_and_preserve_invalid_literally() {
            assert_eq!(
                regex("^(.*)$", "One", false, Some(r"Vol.\x20$1")).unwrap(),
                (true, Some("Vol. One".into()))
            );
            assert_eq!(
                regex("^(.*)$", "One", false, Some(r"\x{00E9}\x{20}$1")).unwrap(),
                (true, Some("é One".into()))
            );
            for bad in [r"\xZZ", r"\x{}", r"\x{D800}", r"\x{110000}", r"\x{20"] {
                let (_, out) = regex("^(.*)$", "x", false, Some(bad)).unwrap();
                let out = out.unwrap();
                assert!(!out.contains('\0'), "NUL injected for {bad}: {out:?}");
                assert_eq!(out, bad, "malformed escape altered: {bad}");
            }
        }
        #[test]
        fn biber_locale_tailorings_and_primary_keys_match_biber() {
            fn sort<'a>(locale: &str, mut items: Vec<&'a str>) -> Vec<&'a str> {
                let col = Collator::new(locale, true, true).unwrap();
                items.sort_by_key(|s| col.key(s));
                items
            }
            // Swedish & Finnish merge V and W as one primary letter (unlike reformed Swedish).
            assert_eq!(
                sort("sv_SE", vec!["Vik", "Wahl", "Vonn", "Wennberg", "Urban", "Xu"]),
                ["Urban", "Wahl", "Wennberg", "Vik", "Vonn", "Xu"]
            );
            assert_eq!(
                sort("sv_SE_reformed", vec!["Vik", "Wahl", "Vonn", "Wennberg"]),
                ["Vik", "Vonn", "Wahl", "Wennberg"]
            );
            assert_eq!(
                sort("fi_FI", vec!["Vik", "Wahl", "Vonn", "Wennberg", "Đa", "Ða"]),
                ["Ða", "Đa", "Wahl", "Wennberg", "Vik", "Vonn"]
            );
            // Catalan ch / ll, Galician root (no ñ tailoring), Slovene (no ć/đ), Latvian (y != i).
            assert_eq!(sort("ca_ES", vec!["Ci", "Ch", "Cz", "Lz", "Ll", "L·l"]), ["Ci", "Cz", "Ch", "Lz", "Ll", "L·l"]);
            assert_eq!(sort("gl_ES", vec!["Nz", "Ña", "Na"]), ["Na", "Ña", "Nz"]);
            assert_eq!(sort("sl_SI", vec!["Cz", "Ća", "Ča", "Dz", "Đa"]), ["Ća", "Cz", "Ča", "Đa", "Dz"]);
            assert_eq!(sort("lv_LV", vec!["Ia", "Ja", "Ya", "Za"]), ["Ia", "Ja", "Ya", "Za"]);
            // Danish Ę after Ä and Œ after Ő.
            assert_eq!(sort("da_DK", vec!["Ea", "Ęa", "Æa", "Äa", "Oe", "Œa", "Øa", "Őa", "Za"]), ["Ea", "Oe", "Za", "Æa", "Äa", "Ęa", "Øa", "Őa", "Œa"]);
            // Explicit legacy variants: German phonebook (DE & AT) and Spanish traditional.
            assert_eq!(sort("de_DE_phonebook", vec!["Af", "Äa", "Ae", "Æa", "Of", "Öa", "Oe", "Œa"]), ["Ae", "Æa", "Äa", "Af", "Oe", "Œa", "Öa", "Of"]);
            assert_eq!(sort("de_AT_phonebook", vec!["Af", "Äa", "Ae"]), ["Ae", "Af", "Äa"]);
            assert_eq!(sort("es_ES_traditional", vec!["Cz", "Ch", "Lz", "Ll", "Nz", "Ña"]), ["Cz", "Ch", "Lz", "Ll", "Nz", "Ña"]);

            // Primary keys fold accents and case in en_US, while keeping language-specific letters distinct.
            let en = Collator::new("en_US", true, true).unwrap();
            assert_eq!(en.primary_key("A"), en.primary_key("a"));
            assert_eq!(en.primary_key("A"), en.primary_key("Á"));
            assert_eq!(en.primary_key("S"), en.primary_key("Š"));
            let sv = Collator::new("sv_SE", true, true).unwrap();
            assert_eq!(sv.primary_key("A"), sv.primary_key("Á"));
            assert_ne!(sv.primary_key("A"), sv.primary_key("Å"));
            assert_ne!(sv.primary_key("A"), sv.primary_key("Ä"));
            assert_eq!(sv.primary_key("V"), sv.primary_key("W"));
        }
    }
}
#[cfg(pitex_native_icu)]
pub(super) use native::{captures, decode, encode, normalize, regex, Collator};

#[cfg(not(pitex_native_icu))]
pub(super) struct Collator;
#[cfg(not(pitex_native_icu))]
impl Collator {
    pub(super) fn new(_: &str, _: bool, _: bool) -> Result<Self, String> {
        Err("System ICU is unavailable for bibliography controls".into())
    }
    pub(super) fn key(&self, _: &str) -> Vec<u8> {
        unreachable!("a collator cannot be created without ICU")
    }
    pub(super) fn primary_key(&self, _: &str) -> Vec<u8> {
        unreachable!("a collator cannot be created without ICU")
    }
}
#[cfg(not(pitex_native_icu))]
pub(super) fn normalize(_: &str, _: bool) -> Result<String, String> {
    Err("System ICU is unavailable for bibliography normalization".into())
}
#[cfg(not(pitex_native_icu))]
pub(super) fn decode(_: &[u8], _: &str) -> Option<String> {
    None
}
#[cfg(not(pitex_native_icu))]
pub(super) fn encode(_: &str, _: &str) -> Option<Vec<u8>> {
    None
}
#[cfg(not(pitex_native_icu))]
pub(super) fn regex(
    _: &str,
    _: &str,
    _: bool,
    _: Option<&str>,
) -> Result<(bool, Option<String>), String> {
    Err("System ICU is unavailable for bibliography sourcemaps".into())
}
#[cfg(not(pitex_native_icu))]
pub(super) fn captures(_: &str, _: &str, _: bool) -> Result<Vec<String>, String> {
    Err("System ICU is unavailable for bibliography sourcemaps".into())
}
