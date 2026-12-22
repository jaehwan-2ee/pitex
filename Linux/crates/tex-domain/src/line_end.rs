//! Where a TeX source line ends: LF, CRLF and a lone CR each end one line,
//! as TeX and the GTK text buffer read it. Port of `TeXLineEnd.swift`.

/// Whether `bytes[at]` is the last byte of a line break: an LF, or a CR
/// not followed by an LF.
pub fn ends_line(bytes: &[u8], at: usize) -> bool {
    match bytes.get(at) {
        Some(b'\n') => true,
        Some(b'\r') => bytes.get(at + 1) != Some(&b'\n'),
        _ => false,
    }
}

/// The document's line break: the first one in `text` (LF, CRLF or a lone
/// CR), or LF when it has none. Port of `TeXSourceScan.lineBreak(in:)`.
pub fn line_break(text: &str) -> &'static str {
    let bytes = text.as_bytes();
    match bytes.iter().position(|&b| b == b'\n' || b == b'\r') {
        Some(i) if bytes[i] == b'\r' && bytes.get(i + 1) == Some(&b'\n') => "\r\n",
        Some(i) if bytes[i] == b'\r' => "\r",
        _ => "\n",
    }
}

/// `text` with each of its line breaks replaced by `line_break`.
pub fn with_line_break(text: &str, line_break: &str) -> String {
    let mut converted = String::with_capacity(text.len());
    for (start, content_end, end) in lines_with_breaks(text) {
        converted.push_str(&text[start..content_end]);
        if end > content_end {
            converted.push_str(line_break);
        }
    }
    converted
}

/// The 0-based line holding byte `offset` of `text`, and where it starts.
pub fn line_at(text: &str, offset: usize) -> (usize, usize) {
    let bytes = text.as_bytes();
    let offset = offset.min(bytes.len());
    let mut line = (0, 0);
    for i in (0..offset).filter(|&i| ends_line(bytes, i)) {
        line = (line.0 + 1, i + 1);
    }
    line
}

/// Each line of `text` as (start, end of content, end with its break).
pub fn lines_with_breaks(text: &str) -> impl Iterator<Item = (usize, usize, usize)> + '_ {
    let bytes = text.as_bytes();
    let mut start = 0;
    std::iter::from_fn(move || {
        if start >= bytes.len() {
            return None;
        }
        let content_end = bytes[start..]
            .iter()
            .position(|&b| b == b'\n' || b == b'\r')
            .map_or(bytes.len(), |n| start + n);
        let mut end = content_end;
        if bytes.get(end) == Some(&b'\r') {
            end += 1;
        }
        if bytes.get(end) == Some(&b'\n') {
            end += 1;
        }
        let line = (start, content_end, end);
        start = end;
        Some(line)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_break_is_the_documents() {
        assert_eq!(line_break("a\r\nb\nc"), "\r\n");
        assert_eq!(line_break("a\nb\r\n"), "\n");
        assert_eq!(line_break("a\rb"), "\r");
        assert_eq!(line_break("a\r"), "\r");
        assert_eq!(line_break("no break"), "\n");
    }

    #[test]
    fn every_break_becomes_the_one_asked_for() {
        assert_eq!(with_line_break("a\nb\r\n\rc", "\r\n"), "a\r\nb\r\n\r\nc");
        assert_eq!(with_line_break("a\r\nb\r\n", "\n"), "a\nb\n");
        assert_eq!(with_line_break("no break", "\r\n"), "no break");
    }

    #[test]
    fn lf_crlf_and_a_lone_cr_each_end_one_line() {
        let text = "a\nb\r\nc\rd\r\re";
        let lines: Vec<&str> = lines_with_breaks(text).map(|(s, c, _)| &text[s..c]).collect();
        assert_eq!(lines, ["a", "b", "c", "d", "", "e"]);
        let ends = (0..text.len()).filter(|&i| ends_line(text.as_bytes(), i)).count();
        assert_eq!(ends, lines.len() - 1);
        // The CR of a CRLF is not a line end of its own; a trailing CR is.
        assert!(!ends_line(b"\r\n", 0) && ends_line(b"\r\n", 1) && ends_line(b"x\r", 1));
        assert!(!ends_line(b"x", 0) && !ends_line(b"", 0));
        assert_eq!(lines_with_breaks("").count(), 0);
        assert_eq!(lines_with_breaks("a\r").map(|l| l.2).collect::<Vec<_>>(), [2]);
        assert_eq!(line_at(text, 0), (0, 0));
        assert_eq!(line_at(text, 6), (2, 5));
        // An offset between the CR and LF of a CRLF is still on its line.
        assert_eq!(line_at(text, 3), (1, 2));
        assert_eq!(line_at(text, 4), (1, 2));
        assert_eq!(line_at(text, 9), (4, 9));
        assert_eq!(line_at(text, 10), (5, 10));
        assert_eq!(line_at(text, 99), (5, 10));
    }
}
