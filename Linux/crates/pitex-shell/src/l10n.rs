//! Localization — the same `Localizable.strings` tables the macOS bundle
//! ships, parsed at runtime. Language selection follows
//! `AppearanceSettings.language`; `system` resolves through `LANGUAGE`/`LANG`.

use crate::settings::AppLanguage;
use std::collections::HashMap;
use std::sync::OnceLock;

const EN: &str = include_str!("../../../../Mac/Resources/en.lproj/Localizable.strings");
const JA: &str = include_str!("../../../../Mac/Resources/ja.lproj/Localizable.strings");
const KO: &str = include_str!("../../../../Mac/Resources/ko.lproj/Localizable.strings");
const VI: &str = include_str!("../../../../Mac/Resources/vi.lproj/Localizable.strings");
const ES: &str = include_str!("../../../../Mac/Resources/es.lproj/Localizable.strings");
const RU: &str = include_str!("../../../../Mac/Resources/ru.lproj/Localizable.strings");
const ZH_HANS: &str = include_str!("../../../../Mac/Resources/zh-Hans.lproj/Localizable.strings");

/// `RUST_ONLY`'s columns.
const LANGUAGES: [&str; 7] = ["en", "ja", "ko", "vi", "es", "ru", "zh-Hans"];

/// Texts only this shell shows, so the macOS bundle does not carry them.
pub const RUST_ONLY: &[(&str, [&str; 7])] = &[
    (
        "submission.removed_text",
        [
            "Text TeX never reads (after \\end{document}, or between \\iffalse and \\fi) was left out.",
            "TeX が読まないテキスト（\\end{document} の後、または \\iffalse と \\fi の間）は除外しました。",
            "TeX이 읽지 않는 글(\\end{document} 뒤, 또는 \\iffalse와 \\fi 사이)은 뺐습니다.",
            "Đã bỏ phần văn bản mà TeX không đọc (sau \\end{document}, hoặc giữa \\iffalse và \\fi).",
            "Se omitió el texto que TeX nunca lee (después de \\end{document} o entre \\iffalse y \\fi).",
            "Текст, который TeX не читает (после \\end{document} или между \\iffalse и \\fi), не включён.",
            "已去除 TeX 不会读取的文本（\\end{document} 之后，或 \\iffalse 与 \\fi 之间）。",
        ],
    ),
    (
        "submission.kept_text",
        [
            "Text TeX never reads (after \\end{document}, or between \\iffalse and \\fi) is still in %@. Check it before you submit.",
            "TeX が読まないテキスト（\\end{document} の後、または \\iffalse と \\fi の間）が %@ に残っています。提出前に確認してください。",
            "TeX이 읽지 않는 글(\\end{document} 뒤, 또는 \\iffalse와 \\fi 사이)이 %@에 남아 있습니다. 제출하기 전에 확인하세요.",
            "Phần văn bản mà TeX không đọc (sau \\end{document}, hoặc giữa \\iffalse và \\fi) vẫn còn trong %@. Hãy kiểm tra trước khi nộp.",
            "El texto que TeX nunca lee (después de \\end{document} o entre \\iffalse y \\fi) sigue en %@. Revíselo antes de enviarlo.",
            "Текст, который TeX не читает (после \\end{document} или между \\iffalse и \\fi), остался в %@. Проверьте его перед отправкой.",
            "TeX 不会读取的文本（\\end{document} 之后，或 \\iffalse 与 \\fi 之间）仍保留在 %@ 中。请在提交前检查。",
        ],
    ),
    (
        "submission.kept_comments",
        [
            "%1$@ comments are still in %2$@, because a source changes the meaning of % or is not UTF-8. Check them before you submit.",
            "% の意味を変えるソース、または UTF-8 でないソースがあるため、コメント %1$@ 件が %2$@ に残っています。提出前に確認してください。",
            "%의 뜻을 바꾸는 소스이거나 UTF-8이 아닌 소스라서 주석 %1$@개가 %2$@에 남아 있습니다. 제출하기 전에 확인하세요.",
            "%1$@ chú thích vẫn còn trong %2$@, vì có tệp nguồn thay đổi ý nghĩa của % hoặc không phải UTF-8. Hãy kiểm tra trước khi nộp.",
            "%1$@ comentarios siguen en %2$@, porque un archivo fuente cambia el significado de % o no es UTF-8. Revíselos antes de enviarlo.",
            "Комментарии (%1$@) остались в %2$@, так как исходный файл меняет значение % или не в UTF-8. Проверьте их перед отправкой.",
            "由于某个源文件改变了 % 的含义或不是 UTF-8，仍有 %1$@ 条注释保留在 %2$@ 中。请在提交前检查。",
        ],
    ),
    (
        "submission.unread_inputs",
        [
            "Not in the project, and the last build did not read it: %@",
            "プロジェクトになく、前回のビルドでも読まれなかったファイル: %@",
            "프로젝트에 없고 마지막 빌드도 읽지 않은 파일: %@",
            "Không có trong dự án và lần biên dịch trước không đọc: %@",
            "No está en el proyecto y la última compilación no lo leyó: %@",
            "Нет в проекте, и последняя сборка это не читала: %@",
            "不在项目中，且上次构建未读取：%@",
        ],
    ),
    (
        "git.resolve_confirm",
        [
            "“%@” was edited after the conflict. Replace the whole file? A copy of the current text is kept.",
            "「%@」は競合の後に編集されています。ファイル全体を置き換えますか？現在のテキストのコピーは保存されます。",
            "“%@” 파일은 충돌이 난 뒤에 편집되었습니다. 파일 전체를 바꿀까요? 지금 내용은 사본으로 남겨 둡니다.",
            "“%@” đã được chỉnh sửa sau khi xảy ra xung đột. Thay thế toàn bộ tệp? Một bản sao của văn bản hiện tại sẽ được giữ lại.",
            "«%@» se editó después del conflicto. ¿Reemplazar todo el archivo? Se guarda una copia del texto actual.",
            "Файл «%@» был изменён после конфликта. Заменить его целиком? Копия текущего текста сохранится.",
            "“%@”在冲突发生后被编辑过。要替换整个文件吗？当前文本会保留一份副本。",
        ],
    ),
    (
        "git.resolve_copy_kept",
        [
            "The replaced text was kept at %@.",
            "置き換えたテキストは %@ に保存しました。",
            "바꾸기 전 내용은 %@에 남겨 두었습니다.",
            "Văn bản bị thay thế đã được giữ tại %@.",
            "El texto reemplazado se guardó en %@.",
            "Заменённый текст сохранён в %@.",
            "被替换的文本已保存在 %@。",
        ],
    ),
    (
        "git.resolve_submodule",
        [
            "The chosen version of the submodule “%@” is recorded. Run “git submodule update” in a terminal to update its files.",
            "サブモジュール「%@」の選択したバージョンを記録しました。ファイルを更新するには、ターミナルで「git submodule update」を実行してください。",
            "서브모듈 “%@”의 선택한 버전을 기록했습니다. 파일까지 바꾸려면 터미널에서 “git submodule update”를 실행하세요.",
            "Đã ghi nhận phiên bản đã chọn của mô-đun con “%@”. Hãy chạy “git submodule update” trong terminal để cập nhật các tệp của nó.",
            "Se registró la versión elegida del submódulo «%@». Ejecute «git submodule update» en un terminal para actualizar sus archivos.",
            "Выбранная версия подмодуля «%@» записана. Чтобы обновить его файлы, выполните в терминале «git submodule update».",
            "已记录子模块“%@”的所选版本。请在终端中运行“git submodule update”来更新其文件。",
        ],
    ),
    (
        "git.resolve_copy_failed",
        [
            "Nothing was changed, because the current text could not be kept: %@",
            "現在のテキストを保存できなかったため、何も変更していません: %@",
            "지금 내용을 남겨 둘 수 없어 아무것도 바꾸지 않았습니다: %@",
            "Không thay đổi gì vì không thể giữ lại văn bản hiện tại: %@",
            "No se cambió nada porque no se pudo guardar el texto actual: %@",
            "Ничего не изменено: не удалось сохранить текущий текст: %@",
            "未做任何更改，因为无法保留当前文本：%@",
        ],
    ),
    (
        "recovery.unplaced_title",
        [
            "Some unsaved text could not be restored",
            "復元できない未保存のテキストがあります",
            "복원하지 못한 저장되지 않은 내용이 있습니다",
            "Không thể khôi phục một số văn bản chưa lưu",
            "No se pudo restaurar parte del texto sin guardar",
            "Часть несохранённого текста не удалось восстановить",
            "部分未保存的文本无法恢复",
        ],
    ),
    (
        "recovery.unplaced_detail",
        [
            "These files are missing from %1$@ or cannot be opened:\n%2$@\nSave the text as a new file, or decide at the next start.",
            "次のファイルは %1$@ にないか、開けません:\n%2$@\nテキストを新しいファイルとして保存するか、次回の起動時に決めてください。",
            "다음 파일은 %1$@에 없거나 열 수 없습니다:\n%2$@\n내용을 새 파일로 저장하거나 다음에 시작할 때 결정하세요.",
            "Các tệp này không có trong %1$@ hoặc không thể mở:\n%2$@\nHãy lưu văn bản thành tệp mới, hoặc quyết định ở lần khởi động sau.",
            "Estos archivos faltan en %1$@ o no se pueden abrir:\n%2$@\nGuarde el texto como un archivo nuevo o decida en el próximo inicio.",
            "Этих файлов нет в %1$@, или их нельзя открыть:\n%2$@\nСохраните текст в новый файл или решите при следующем запуске.",
            "以下文件不在 %1$@ 中或无法打开：\n%2$@\n请将文本另存为新文件，或在下次启动时再决定。",
        ],
    ),
];

static TABLES: OnceLock<HashMap<&'static str, HashMap<String, String>>> = OnceLock::new();

fn tables() -> &'static HashMap<&'static str, HashMap<String, String>> {
    TABLES.get_or_init(|| {
        let mut m = HashMap::new();
        m.insert("en", parse_strings(EN));
        m.insert("ja", parse_strings(JA));
        m.insert("ko", parse_strings(KO));
        m.insert("vi", parse_strings(VI));
        m.insert("es", parse_strings(ES));
        m.insert("ru", parse_strings(RU));
        m.insert("zh-Hans", parse_strings(ZH_HANS));
        for (key, texts) in RUST_ONLY {
            for (language, text) in LANGUAGES.iter().zip(texts) {
                m.entry(*language).or_default().insert(key.to_string(), text.to_string());
            }
        }
        m
    })
}

/// `.strings` parser: `"key" = "value";` lines, // comments, \-escapes.
fn parse_strings(raw: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for line in raw.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with("//") || !line.starts_with('"') {
            continue;
        }
        let Some(key_end) = line[1..].find('"') else { continue };
        let key = &line[1..1 + key_end];
        let rest = line[1 + key_end + 1..].trim_start();
        let Some(rest) = rest.strip_prefix('=') else { continue };
        let rest = rest.trim_start();
        if !rest.starts_with('"') {
            continue;
        }
        // Parse the value honoring backslash escapes.
        let mut value = String::new();
        let mut chars = rest[1..].chars().peekable();
        while let Some(c) = chars.next() {
            match c {
                '\\' => {
                    if let Some(next) = chars.next() {
                        match next {
                            'n' => value.push('\n'),
                            't' => value.push('\t'),
                            '"' => value.push('"'),
                            '\\' => value.push('\\'),
                            // `\uXXXX` / `\UXXXX` — the old-style plist
                            // Unicode escape Apple's strings parser honors.
                            'u' | 'U' => {
                                let mut code = 0u32;
                                let mut digits = 0;
                                while digits < 4 {
                                    match chars.peek().copied().and_then(|h| h.to_digit(16)) {
                                        Some(d) => {
                                            code = code * 16 + d;
                                            chars.next();
                                            digits += 1;
                                        }
                                        None => break,
                                    }
                                }
                                match (digits == 4).then(|| char::from_u32(code)).flatten() {
                                    Some(escaped) => value.push(escaped),
                                    None => {
                                        value.push(next);
                                        value.push_str(&format!("{code:0width$x}", width = digits));
                                    }
                                }
                            }
                            other => value.push(other),
                        }
                    }
                }
                '"' => break,
                other => value.push(other),
            }
        }
        map.insert(key.to_string(), value);
    }
    map
}

/// Resolved language for the session (AppearanceSettings or system locale).
pub fn resolve_language(setting: AppLanguage) -> &'static str {
    match setting {
        AppLanguage::En => "en",
        AppLanguage::Ko => "ko",
        AppLanguage::Ja => "ja",
        AppLanguage::Vi => "vi",
        AppLanguage::Ru => "ru",
        AppLanguage::ZhHans => "zh-Hans",
        AppLanguage::Es => "es",
        AppLanguage::System => {
            let names = gtk4::glib::language_names();
            resolve_system_language(names.iter().map(|name| name.as_str()))
        }
    }
}

/// Maps an ordered list of BCP-47 / POSIX locale names (such as
/// `glib::language_names()`) to the first supported UI language, falling back
/// to `"en"`.
fn resolve_system_language<'a>(names: impl IntoIterator<Item = &'a str>) -> &'static str {
    for raw in names {
        let code = raw
            .split(['.', ':', '_', '-', '@'])
            .next()
            .unwrap_or("")
            .to_lowercase();
        match code.as_str() {
            "en" | "c" | "posix" => return "en",
            "ko" => return "ko",
            "ja" => return "ja",
            "vi" => return "vi",
            "ru" => return "ru",
            "es" => return "es",
            "zh" => return "zh-Hans",
            _ => continue,
        }
    }
    "en"
}

/// `String(localized:)` — look up `key` in `language` with English fallback,
/// and `%@`/`%u` printf-style substitution like the Swift strings.
pub fn tr(language: &str, key: &str) -> String {
    let tables = tables();
    tables
        .get(language)
        .and_then(|t| t.get(key))
        .or_else(|| tables.get("en").and_then(|t| t.get(key)))
        .cloned()
        .unwrap_or_else(|| key.to_string())
}
/// `tr` with a single substitution.
pub fn tr1(language: &str, key: &str, arg: &str) -> String {
    tr(language, key)
        .replacen("%@", arg, 1)
        .replacen("%u", arg, 1)
}

/// `String(format:localized:, args)` — substitution like the macOS
/// format strings, in one pass so substituted text is never re-scanned:
/// `%N$@`/`%N$ld`/`%N$d`/`%N$u` take `args[N-1]`, bare `%@`/`%ld`/`%d`/`%u`
/// take the next sequential argument, `%%` is a literal percent.
pub fn trn(language: &str, key: &str, args: &[&str]) -> String {
    substitute_args(&tr(language, key), args)
}

fn substitute_args(template: &str, args: &[&str]) -> String {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    let mut next = 0usize;
    'scan: while let Some(pos) = rest.find('%') {
        out.push_str(&rest[..pos]);
        let spec = &rest[pos + 1..];
        if spec.starts_with('%') {
            out.push('%');
            rest = &spec[1..];
            continue;
        }
        // `%N$kind` — the digits before `$` pick args[N-1].
        if let Some(dollar) = spec
            .find('$')
            .filter(|d| !spec[..*d].is_empty() && spec[..*d].chars().all(|c| c.is_ascii_digit()))
        {
            if let Ok(n) = spec[..dollar].parse::<usize>() {
                if n >= 1 && n <= args.len() {
                    for kind in ["@", "ld", "d", "u"] {
                        if spec[dollar + 1..].starts_with(kind) {
                            out.push_str(args[n - 1]);
                            rest = &spec[dollar + 1 + kind.len()..];
                            continue 'scan;
                        }
                    }
                }
            }
        }
        for kind in ["@", "ld", "d", "u"] {
            if spec.starts_with(kind) {
                if next < args.len() {
                    out.push_str(args[next]);
                    next += 1;
                }
                rest = &spec[kind.len()..];
                continue 'scan;
            }
        }
        // Not a specifier — a literal percent.
        out.push('%');
        rest = spec;
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::{parse_strings, resolve_system_language, substitute_args, tr, trn, LANGUAGES, RUST_ONLY};

    #[test]
    fn rust_only_texts_take_the_same_arguments_in_every_language() {
        for (key, _) in RUST_ONLY {
            let holes = |language: &str| trn(language, key, &["<1>", "<2>"]).matches(['<', '>']).count();
            for language in LANGUAGES {
                assert_ne!(tr(language, key), *key, "{language}");
                assert_eq!(holes(language), holes("en"), "{key} {language}");
            }
        }
    }

    #[test]
    fn parses_unicode_escapes() {
        let m = parse_strings("\"k\" = \"a\\u0041\\U00e9b\";");
        assert_eq!(m.get("k").map(String::as_str), Some("aA\u{e9}b"));
    }

    #[test]
    fn malformed_unicode_escape_stays_literal() {
        let m = parse_strings("\"k\" = \"x\\u12g\";");
        assert_eq!(m.get("k").map(String::as_str), Some("xu12g"));
        // Lone surrogate — not a valid scalar, preserved verbatim.
        let m = parse_strings("\"k\" = \"\\ud800\";");
        assert_eq!(m.get("k").map(String::as_str), Some("ud800"));
    }

    #[test]
    fn parses_standard_escapes() {
        let m = parse_strings("\"k\" = \"a\\nb\\t\\\"q\\\"\\\\\";");
        assert_eq!(m.get("k").map(String::as_str), Some("a\nb\t\"q\"\\"));
    }

    #[test]
    fn substitute_never_rescans_arguments() {
        // An argument that itself looks like a specifier stays text.
        assert_eq!(
            substitute_args("a %@ b", &["%2$@ inside %@"]),
            "a %2$@ inside %@ b"
        );
        assert_eq!(
            substitute_args("%1$@ / %2$@", &["%@", "tail %1$ld"]),
            "%@ / tail %1$ld"
        );
    }

    #[test]
    fn substitute_indexed_and_sequential_and_percent() {
        assert_eq!(
            substitute_args("%2$@ then %@ of %1$ld", &["7", "dev"]),
            "dev then 7 of 7"
        );
        assert_eq!(substitute_args("%d+%u=%ld", &["1", "2", "3"]), "1+2=3");
        assert_eq!(substitute_args("100%% done %@", &["x"]), "100% done x");
        // Unknown or out-of-range specifiers stay literal.
        assert_eq!(substitute_args("%9$@ %x %", &["a"]), "%9$@ %x %");
    }

    #[test]
    fn resolve_system_language_uses_first_supported_locale() {
        assert_eq!(resolve_system_language(["ko_KR.UTF-8", "ko", "C"]), "ko");
        assert_eq!(resolve_system_language(["fr_FR", "fr", "ja_JP", "C"]), "ja");
        assert_eq!(resolve_system_language(["en_US", "en", "ko_KR"]), "en");
        assert_eq!(resolve_system_language(["zh-Hans", "zh", "C"]), "zh-Hans");
        assert_eq!(resolve_system_language(["es_MX@euro", "C"]), "es");
        assert_eq!(resolve_system_language(["", "C"]), "en");
        assert_eq!(resolve_system_language(["de_DE", "fr_FR"]), "en");
    }
}
