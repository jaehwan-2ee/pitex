//! Document text that snapshots share instead of copying.
//!
//! A `DocumentText` is immutable: an edit makes a new one in O(log n) and
//! leaves every snapshot of the old one untouched. Clones share the rope and
//! the flat string, so a snapshot costs O(1). Reading it as `&str` builds the
//! flat string once per text and caches it for every clone of that text.

use ropey::Rope;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::fmt;
use std::hash::{Hash, Hasher};
use std::ops::Deref;
use std::sync::{Arc, OnceLock};

#[derive(Clone)]
pub struct DocumentText {
    rope: Rope,
    flat: Arc<OnceLock<String>>,
}

impl DocumentText {
    pub fn new(text: String) -> Self {
        let rope = Rope::from_str(&text);
        Self { rope, flat: Arc::new(OnceLock::from(text)) }
    }

    fn from_rope(rope: Rope) -> Self {
        Self { rope, flat: Arc::new(OnceLock::new()) }
    }

    pub fn as_str(&self) -> &str {
        self.flat.get_or_init(|| String::from(&self.rope))
    }

    /// Byte length, without building the flat string.
    pub fn len(&self) -> usize {
        self.rope.len_bytes()
    }

    pub fn is_empty(&self) -> bool {
        self.rope.len_bytes() == 0
    }

    pub fn char_len(&self) -> usize {
        self.rope.len_chars()
    }

    pub fn utf16_len(&self) -> usize {
        self.rope.len_utf16_cu()
    }

    /// UTF-16 offset of char `chars`, clamped to the end.
    pub fn char_to_utf16(&self, chars: usize) -> usize {
        self.rope.char_to_utf16_cu(chars.min(self.rope.len_chars()))
    }

    /// Char index at UTF-16 offset `utf16`; None inside a surrogate pair or
    /// past the end (`utf16_to_byte`'s contract).
    pub fn utf16_to_char(&self, utf16: usize) -> Option<usize> {
        if utf16 > self.rope.len_utf16_cu() {
            return None;
        }
        let chars = self.rope.utf16_cu_to_char(utf16);
        (self.rope.char_to_utf16_cu(chars) == utf16).then_some(chars)
    }

    /// Byte offset of char `chars`, clamped to the end.
    pub fn char_to_byte(&self, chars: usize) -> usize {
        self.rope.char_to_byte(chars.min(self.rope.len_chars()))
    }

    /// Char index of byte `bytes`, clamped to the end.
    pub fn byte_to_char(&self, bytes: usize) -> usize {
        self.rope.byte_to_char(bytes.min(self.rope.len_bytes()))
    }

    /// Byte range of the UTF-16 range; None when either end splits a
    /// surrogate pair or runs past the end.
    pub fn utf16_to_byte_range(&self, offset: usize, length: usize) -> Option<std::ops::Range<usize>> {
        let start = self.utf16_to_char(offset)?;
        let end = self.utf16_to_char(offset.checked_add(length)?)?;
        Some(self.char_to_byte(start)..self.char_to_byte(end))
    }

    /// Zero-based line of byte `bytes`, clamped to the end. LF, CRLF and a
    /// lone CR each end a line, as in `tex_domain::line_end` (ropey's
    /// `cr_lines`).
    pub fn byte_to_line(&self, bytes: usize) -> usize {
        self.rope.byte_to_line(bytes.min(self.rope.len_bytes()))
    }

    /// The bytes in `range`, which must lie on char boundaries, without
    /// building the flat string.
    pub fn byte_slice(&self, range: std::ops::Range<usize>) -> String {
        self.rope.byte_slice(range).to_string()
    }

    /// The text with chars `start..end` replaced by `text`.
    pub fn replacing_chars(&self, start: usize, end: usize, text: &str) -> Self {
        let mut rope = self.rope.clone();
        rope.remove(start..end);
        rope.insert(start, text);
        Self::from_rope(rope)
    }

    /// The text with the UTF-16 range replaced; None when the range splits
    /// a surrogate pair or runs past the end.
    pub fn replacing_utf16(&self, offset: usize, length: usize, text: &str) -> Option<Self> {
        let start = self.utf16_to_char(offset)?;
        let end = self.utf16_to_char(offset.checked_add(length)?)?;
        Some(self.replacing_chars(start, end, text))
    }

    /// The first byte in `start..end` where this text and `other` differ.
    /// `end` is at most both lengths.
    pub fn first_difference(&self, other: &Self, start: usize, end: usize) -> Option<usize> {
        fn from(rope: &Rope, start: usize) -> impl Iterator<Item = &[u8]> {
            let (chunks, chunk_start, _, _) = rope.chunks_at_byte(start);
            chunks.enumerate().map(move |(i, c)| &c.as_bytes()[if i == 0 { start - chunk_start } else { 0 }..])
        }
        let (mut a, mut b) = (from(&self.rope, start), from(&other.rope, start));
        let (mut x, mut y): (&[u8], &[u8]) = (&[], &[]);
        let mut at = start;
        while at < end {
            if x.is_empty() {
                x = a.next()?;
            }
            if y.is_empty() {
                y = b.next()?;
            }
            let n = x.len().min(y.len()).min(end - at);
            if let Some(i) = x[..n].iter().zip(&y[..n]).position(|(p, q)| p != q) {
                return Some(at + i);
            }
            (x, y, at) = (&x[n..], &y[n..], at + n);
        }
        None
    }

    /// `DiskContentHash::hashing(self)`, without building the flat string.
    pub fn content_hash(&self) -> crate::DiskContentHash {
        crate::DiskContentHash::new(tex_domain::fnv1a64_chunks(self.rope.chunks().map(str::as_bytes)))
    }

    /// The text's pieces in order; together they are `as_str()`.
    pub fn chunks(&self) -> impl Iterator<Item = &str> {
        self.rope.chunks()
    }

    fn same_text(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.flat, &other.flat)
    }
}

impl Deref for DocumentText {
    type Target = str;
    fn deref(&self) -> &str {
        self.as_str()
    }
}

impl AsRef<str> for DocumentText {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl Default for DocumentText {
    fn default() -> Self {
        Self::new(String::new())
    }
}

impl From<String> for DocumentText {
    fn from(text: String) -> Self {
        Self::new(text)
    }
}

impl From<&str> for DocumentText {
    fn from(text: &str) -> Self {
        Self::new(text.to_owned())
    }
}

impl From<DocumentText> for String {
    fn from(text: DocumentText) -> Self {
        match Arc::try_unwrap(text.flat) {
            Ok(flat) => flat.into_inner().unwrap_or_else(|| String::from(&text.rope)),
            Err(flat) => flat.get().cloned().unwrap_or_else(|| String::from(&text.rope)),
        }
    }
}

impl PartialEq for DocumentText {
    fn eq(&self, other: &Self) -> bool {
        self.same_text(other) || (self.len() == other.len() && self.rope == other.rope)
    }
}
impl Eq for DocumentText {}

impl PartialEq<str> for DocumentText {
    fn eq(&self, other: &str) -> bool {
        self.len() == other.len() && self.rope == other
    }
}
impl PartialEq<&str> for DocumentText {
    fn eq(&self, other: &&str) -> bool {
        *self == **other
    }
}
impl PartialEq<String> for DocumentText {
    fn eq(&self, other: &String) -> bool {
        *self == **other
    }
}
impl PartialEq<DocumentText> for str {
    fn eq(&self, other: &DocumentText) -> bool {
        other == self
    }
}
impl PartialEq<DocumentText> for &str {
    fn eq(&self, other: &DocumentText) -> bool {
        other == *self
    }
}
impl PartialEq<DocumentText> for String {
    fn eq(&self, other: &DocumentText) -> bool {
        other == self.as_str()
    }
}

impl Hash for DocumentText {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.as_str().hash(state)
    }
}

impl fmt::Debug for DocumentText {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self.as_str(), f)
    }
}

impl fmt::Display for DocumentText {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl Serialize for DocumentText {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for DocumentText {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        String::deserialize(deserializer).map(Self::new)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::utf16_to_byte;

    /// R9L-16: lines end where TeX ends them, so a lone-CR file reports the
    /// selection's real line, as `tex_domain::line_end::line_at` does.
    #[test]
    fn byte_to_line_counts_lf_crlf_and_lone_cr() {
        for source in ["a\rb\rc", "a\r\nb\r\nc", "a\nb\nc", "a\rb\r\nc\n"] {
            let text = DocumentText::new(source.to_string());
            for offset in 0..=source.len() {
                assert_eq!(text.byte_to_line(offset), tex_domain::line_end::line_at(source, offset).0, "{source:?} at {offset}");
            }
        }
    }

    /// Real LaTeX with astral characters, plus CRLF and a lone CR.
    fn documents() -> Vec<String> {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../../Fixtures/projects/large/main.tex");
        let large = std::fs::read_to_string(path).unwrap();
        let mut cut = 40_000;
        while !large.is_char_boundary(cut) {
            cut += 1;
        }
        vec![
            large[..cut].to_string(),
            "a\r\nb\rc\n\u{1F600}x\u{10348}\u{00E9}".to_string(),
            String::new(),
        ]
    }

    /// Deterministic xorshift, so a failure replays.
    struct Rng(u64);
    impl Rng {
        fn next(&mut self, bound: usize) -> usize {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 % bound.max(1) as u64) as usize
        }
    }

    /// The old session edit: a UTF-16 range resolved with `utf16_to_byte`
    /// and spliced into a `String`.
    fn old_replace(text: &mut String, offset: usize, length: usize, with: &str) -> bool {
        let Some(start) = utf16_to_byte(text, offset) else { return false };
        let Some(end) = utf16_to_byte(&text[start..], length) else { return false };
        text.replace_range(start..start + end, with);
        true
    }

    #[test]
    fn utf16_edits_match_the_string_splice_on_real_documents() {
        let inserts = ["", "x", "\u{1F600}", "\r\n", "\u{00E9}\u{10348}", "\\begin{x}\n"];
        for (seed, document) in documents().into_iter().enumerate() {
            let mut rng = Rng(0x9E37_79B9_7F4A_7C15 ^ seed as u64);
            let mut old = document.clone();
            let mut new = DocumentText::new(document);
            let snapshot = new.clone();
            for _ in 0..3000 {
                let units = old.encode_utf16().count();
                // Out-of-range and mid-surrogate offsets included.
                let offset = rng.next(units + 3);
                let length = rng.next(8);
                let with = inserts[rng.next(inserts.len())];
                let applied = old_replace(&mut old, offset, length, with);
                match new.replacing_utf16(offset, length, with) {
                    Some(next) => {
                        assert!(applied, "new accepted {offset}+{length} the old path rejected");
                        new = next;
                    }
                    None => assert!(!applied, "new rejected {offset}+{length} the old path accepted"),
                }
                assert_eq!(new.len(), old.len());
                assert_eq!(new.utf16_len(), old.encode_utf16().count());
            }
            assert_eq!(new.as_str(), old);
            assert_eq!(new, DocumentText::new(old.clone()));
            assert_eq!(String::from(new.clone()), old);
            assert_eq!(new.chunks().collect::<String>(), old);
            // A snapshot taken before the edits still reads the old text.
            assert_eq!(snapshot.as_str(), documents()[seed]);
        }
    }

    #[test]
    fn offsets_and_comparisons_match_str() {
        let text = DocumentText::from("a\u{1F600}b\u{00E9}");
        assert_eq!(text.utf16_len(), "a\u{1F600}b\u{00E9}".encode_utf16().count());
        assert_eq!(text.utf16_to_char(2), None, "inside the surrogate pair");
        assert_eq!(text.utf16_to_char(3), Some(2));
        assert_eq!(text.utf16_to_char(6), None, "past the end");
        assert_eq!(text.char_to_utf16(2), 3);
        assert_eq!(text.char_to_utf16(99), 5);
        assert_eq!(text.char_to_byte(2), 5);
        assert_eq!(text.byte_to_char(5), 2);
        assert_eq!(text.byte_to_char(99), 4);
        assert!(text == "a\u{1F600}b\u{00E9}" && text != "a");
        assert_eq!(serde_json::to_string(&text).unwrap(), "\"a\u{1F600}b\u{00E9}\"");
        let back: DocumentText = serde_json::from_str("\"a\u{1F600}b\u{00E9}\"").unwrap();
        assert_eq!(back, text);
        let edited = text.replacing_chars(1, 2, "xy");
        assert_eq!(edited.first_difference(&DocumentText::from("axyb\u{00E9}"), 0, edited.len()), None);
        assert_eq!(edited.first_difference(&DocumentText::from("axzb\u{00E9}"), 0, edited.len()), Some(2));
        assert_eq!(edited.first_difference(&DocumentText::from("axzb\u{00E9}"), 3, edited.len()), None);
        assert_eq!(edited.content_hash(), crate::DiskContentHash::hashing(edited.as_str()));
    }
}
