//! Multi-cursor caret set; mirrors `Packages/TexApp/Sources/EditorFeature/CaretSet.swift`.
//! Offsets are buffer character (Unicode scalar) offsets, as GTK text iters count them.

use std::ops::Range;

/// One replacement in buffer character offsets.
pub type CaretEdit = (Range<usize>, String);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaretMove {
    Left,
    Right,
}

/// Sorted, non-overlapping carets and selections. The primary range is the
/// most recently added one and mirrors the buffer's own selection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaretSet {
    ranges: Vec<Range<usize>>,
    primary: usize,
}

impl CaretSet {
    /// Sorts and merges `ranges`; `primary` indexes the input and follows its merged group.
    /// A caret touching a selection joins it; touching selections stay apart.
    pub fn new(ranges: Vec<Range<usize>>, primary: usize) -> Self {
        assert!(primary < ranges.len(), "a caret set needs its primary range");
        let mut order: Vec<usize> = (0..ranges.len()).collect();
        order.sort_by_key(|&i| (ranges[i].start, ranges[i].end));
        let mut merged: Vec<Range<usize>> = Vec::with_capacity(ranges.len());
        let mut merged_primary = 0;
        for i in order {
            let range = ranges[i].clone();
            match merged.last_mut() {
                Some(last)
                    if range.start < last.end
                        || (range.start == last.end && (range.is_empty() || last.start == last.end)) =>
                {
                    last.end = last.end.max(range.end);
                }
                _ => merged.push(range),
            }
            if i == primary {
                merged_primary = merged.len() - 1;
            }
        }
        Self { ranges: merged, primary: merged_primary }
    }

    pub fn single(range: Range<usize>) -> Self {
        Self::new(vec![range], 0)
    }

    pub fn ranges(&self) -> &[Range<usize>] {
        &self.ranges
    }

    pub fn primary_index(&self) -> usize {
        self.primary
    }

    pub fn primary(&self) -> Range<usize> {
        self.ranges[self.primary].clone()
    }

    pub fn is_multi(&self) -> bool {
        self.ranges.len() > 1
    }

    /// Adds a 0-length caret at `offset` (as primary), or removes it when it is
    /// already present among multiple carets.
    pub fn toggle_caret(&self, offset: usize) -> Self {
        if self.ranges.len() > 1 {
            if let Some(pos) = self.ranges.iter().position(|r| r.start == offset && r.end == offset) {
                let mut ranges = self.ranges.clone();
                ranges.remove(pos);
                let primary = if self.primary == pos {
                    pos.min(ranges.len() - 1)
                } else if self.primary > pos {
                    self.primary - 1
                } else {
                    self.primary
                };
                return Self::new(ranges, primary);
            }
        }
        let mut ranges = self.ranges.clone();
        ranges.push(offset..offset);
        Self::new(ranges, self.ranges.len())
    }

    /// An empty primary selects the word around it; otherwise adds the next
    /// case-sensitive occurrence of the primary's text after it, wrapping
    /// around and skipping occurrences that overlap a selection.
    pub fn add_next_occurrence(&self, text: &str) -> Self {
        let primary = self.primary();
        if primary.is_empty() {
            let Some(word) = word_at(text, primary.start) else { return self.clone() };
            let mut ranges = self.ranges.clone();
            ranges[self.primary] = word;
            return Self::new(ranges, self.primary);
        }
        let found = occurrences(text, slice(text, &primary));
        let free = |r: &&Range<usize>| {
            !self.ranges.iter().any(|s| !s.is_empty() && r.start < s.end && s.start < r.end)
        };
        let after = found.iter().filter(|r| r.start >= primary.end);
        match after.chain(found.iter()).find(free) {
            Some(next) => {
                let mut ranges = self.ranges.clone();
                ranges.push(next.clone());
                Self::new(ranges, self.ranges.len())
            }
            None => self.clone(),
        }
    }

    /// Every non-overlapping occurrence of the primary's text (or of the word
    /// around an empty primary); the primary is reserved first and stays
    /// primary, and an occurrence overlapping it or an earlier pick is skipped.
    pub fn select_all_occurrences(&self, text: &str) -> Self {
        let mut primary = self.primary();
        if primary.is_empty() {
            let Some(word) = word_at(text, primary.start) else { return self.clone() };
            primary = word;
        }
        let mut ranges: Vec<Range<usize>> = Vec::new();
        let mut index = None;
        for range in occurrences(text, slice(text, &primary)) {
            let free = range.end <= primary.start || range.start >= primary.end;
            if range == primary {
                index = Some(ranges.len());
            } else if !free || ranges.last().is_some_and(|last| range.start < last.end) {
                continue;
            }
            ranges.push(range);
        }
        match index {
            Some(index) => Self::new(ranges, index),
            None => self.clone(),
        }
    }

    pub fn insert(&self, string: &str) -> (Vec<CaretEdit>, Self) {
        self.replace_each(|r| r.clone(), string)
    }

    pub fn delete_backward(&self) -> (Vec<CaretEdit>, Self) {
        self.replace_each(
            |r| if r.is_empty() { r.start.saturating_sub(1)..r.end } else { r.clone() },
            "",
        )
    }

    /// Like `delete_backward`, but treats a `\r\n` line ending as one unit so
    /// backspacing at a line start removes both `\r` and `\n`.
    pub fn delete_backward_in(&self, text: &str) -> (Vec<CaretEdit>, Self) {
        let chars: Vec<char> = text.chars().collect();
        self.replace_targets(
            self.ranges
                .iter()
                .map(|r| if r.is_empty() { step_backward(&chars, r.start)..r.end } else { r.clone() })
                .collect(),
            "",
        )
    }

    /// `len` is the buffer's character count.
    pub fn delete_forward(&self, len: usize) -> (Vec<CaretEdit>, Self) {
        self.replace_each(
            |r| if r.is_empty() { r.start..(r.end + 1).min(len) } else { r.clone() },
            "",
        )
    }

    /// Like `delete_forward`, but treats a `\r\n` line ending as one unit so
    /// deleting at a line end removes both `\r` and `\n`.
    pub fn delete_forward_in(&self, text: &str) -> (Vec<CaretEdit>, Self) {
        let chars: Vec<char> = text.chars().collect();
        self.replace_targets(
            self.ranges
                .iter()
                .map(|r| if r.is_empty() { r.start..step_forward(&chars, r.end) } else { r.clone() })
                .collect(),
            "",
        )
    }

    /// Collapses selections onto the side moved toward, else steps one character.
    pub fn move_carets(&self, direction: CaretMove, len: usize) -> Self {
        let ranges = self
            .ranges
            .iter()
            .map(|r| {
                let at = match (direction, r.is_empty()) {
                    (CaretMove::Left, true) => r.start.saturating_sub(1),
                    (CaretMove::Left, false) => r.start,
                    (CaretMove::Right, true) => (r.end + 1).min(len),
                    (CaretMove::Right, false) => r.end,
                };
                at..at
            })
            .collect();
        Self::new(ranges, self.primary)
    }

    /// Like `move_carets`, but treats a `\r\n` line ending as one unit so
    /// carets never land between `\r` and `\n`.
    pub fn move_carets_in(&self, direction: CaretMove, text: &str) -> Self {
        let chars: Vec<char> = text.chars().collect();
        let ranges = self
            .ranges
            .iter()
            .map(|r| {
                let at = match (direction, r.is_empty()) {
                    (CaretMove::Left, true) => step_backward(&chars, r.start),
                    (CaretMove::Left, false) => r.start,
                    (CaretMove::Right, true) => step_forward(&chars, r.end),
                    (CaretMove::Right, false) => r.end,
                };
                at..at
            })
            .collect();
        Self::new(ranges, self.primary)
    }

    /// Replaces `target(range)` with `with` for every range. Targets never
    /// overlap because touching carets were merged. Edits come back last first
    /// so each applies without shifting the ones still to come.
    fn replace_each(&self, target: impl Fn(&Range<usize>) -> Range<usize>, with: &str) -> (Vec<CaretEdit>, Self) {
        let targets = self.ranges.iter().map(target).collect();
        self.replace_targets(targets, with)
    }

    /// Merges any overlapping targets (e.g. if two carets straddled `\r\n`),
    /// then emits descending edits and the updated `CaretSet`.
    fn replace_targets(&self, targets: Vec<Range<usize>>, with: &str) -> (Vec<CaretEdit>, Self) {
        let mut merged: Vec<Range<usize>> = Vec::with_capacity(targets.len());
        let mut merged_primary = 0;
        for (idx, target) in targets.into_iter().enumerate() {
            match merged.last_mut() {
                Some(last) if target.start < last.end => {
                    last.end = last.end.max(target.end);
                }
                _ => merged.push(target),
            }
            if idx == self.primary {
                merged_primary = merged.len() - 1;
            }
        }
        let inserted = with.chars().count();
        let (mut added, mut removed) = (0, 0);
        let mut edits = Vec::new();
        let mut carets = Vec::with_capacity(merged.len());
        for target in merged {
            let at = target.start + added - removed + inserted;
            carets.push(at..at);
            added += inserted;
            removed += target.len();
            if !target.is_empty() || !with.is_empty() {
                edits.push((target, with.to_owned()));
            }
        }
        edits.reverse();
        (edits, Self::new(carets, merged_primary))
    }
}

fn step_backward(chars: &[char], offset: usize) -> usize {
    if offset == 0 {
        0
    } else if offset >= 2 && chars.get(offset - 2) == Some(&'\r') && chars.get(offset - 1) == Some(&'\n') {
        offset - 2
    } else {
        offset - 1
    }
}

fn step_forward(chars: &[char], offset: usize) -> usize {
    if offset >= chars.len() {
        chars.len()
    } else if chars.get(offset) == Some(&'\r') && chars.get(offset + 1) == Some(&'\n') {
        offset + 2
    } else {
        offset + 1
    }
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn byte_offset(text: &str, chars: usize) -> usize {
    text.char_indices().nth(chars).map_or(text.len(), |(byte, _)| byte)
}

fn slice<'a>(text: &'a str, range: &Range<usize>) -> &'a str {
    let start = byte_offset(text, range.start);
    &text[start..start + byte_offset(&text[start..], range.len())]
}

fn word_at(text: &str, offset: usize) -> Option<Range<usize>> {
    let at = byte_offset(text, offset);
    let before = text[..at].chars().rev().take_while(|&c| is_word(c)).count();
    let after = text[at..].chars().take_while(|&c| is_word(c)).count();
    (before + after > 0).then(|| offset - before..offset + after)
}

/// Every occurrence of `needle`, overlapping ones included, in character offsets.
fn occurrences(text: &str, needle: &str) -> Vec<Range<usize>> {
    if needle.is_empty() {
        return Vec::new();
    }
    let length = needle.chars().count();
    let mut found = Vec::new();
    let (mut from, mut counted_bytes, mut counted_chars) = (0, 0, 0);
    while let Some(found_at) = text[from..].find(needle) {
        let at = from + found_at;
        counted_chars += text[counted_bytes..at].chars().count();
        counted_bytes = at;
        found.push(counted_chars..counted_chars + length);
        from = at + text[at..].chars().next().map_or(1, char::len_utf8);
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    fn carets(offsets: &[usize]) -> CaretSet {
        CaretSet::new(offsets.iter().map(|&o| o..o).collect(), offsets.len() - 1)
    }

    fn apply(text: &str, edits: &[CaretEdit]) -> String {
        let mut chars: Vec<char> = text.chars().collect();
        let mut last = usize::MAX;
        for (range, replacement) in edits {
            assert!(range.end <= last, "edits must come in descending order: {edits:?}");
            last = range.start;
            chars.splice(range.clone(), replacement.chars());
        }
        chars.into_iter().collect()
    }

    #[test]
    fn new_sorts_merges_and_keeps_the_primary_group() {
        let set = CaretSet::new(vec![5..8, 0..2, 7..9, 3..3, 3..3], 2);
        assert_eq!(set.ranges(), &[0..2, 3..3, 5..9]);
        assert_eq!(set.primary(), 5..9);
        // A caret touching a selection joins it; two touching selections stay apart.
        let set = CaretSet::new(vec![3..3, 0..3], 0);
        assert_eq!(set.ranges(), &[0..3]);
        let set = CaretSet::new(vec![0..3, 3..6], 1);
        assert_eq!(set.ranges(), &[0..3, 3..6]);
        assert_eq!(set.primary(), 3..6);
    }

    #[test]
    fn add_next_occurrence_selects_the_word_under_an_empty_caret() {
        let text = "foo bar_1 foo";
        assert_eq!(CaretSet::single(5..5).add_next_occurrence(text).ranges(), &[4..9]);
        // A caret right after a word takes that word.
        assert_eq!(CaretSet::single(3..3).add_next_occurrence(text).ranges(), &[0..3]);
        // No word under the caret: nothing changes.
        let text = "a  b";
        assert_eq!(CaretSet::single(2..2).add_next_occurrence(text), CaretSet::single(2..2));
    }

    #[test]
    fn add_next_occurrence_adds_after_the_primary_and_wraps() {
        let text = "foo x foo y foo";
        let set = CaretSet::single(6..9).add_next_occurrence(text);
        assert_eq!(set.ranges(), &[6..9, 12..15]);
        assert_eq!(set.primary(), 12..15);
        let set = set.add_next_occurrence(text);
        assert_eq!(set.ranges(), &[0..3, 6..9, 12..15]);
        assert_eq!(set.primary(), 0..3);
        // Every occurrence is selected: nothing to add.
        assert_eq!(set.add_next_occurrence(text), set);
    }

    #[test]
    fn add_next_occurrence_is_case_sensitive() {
        let text = "Foo foo FOO";
        let set = CaretSet::single(4..7);
        assert_eq!(set.add_next_occurrence(text), set);
    }

    #[test]
    fn add_next_occurrence_skips_overlapping_occurrences() {
        let set = CaretSet::single(0..1);
        let set = set.add_next_occurrence("aaa");
        assert_eq!(set.ranges(), &[0..1, 1..2]);
        let set = set.add_next_occurrence("aaa");
        assert_eq!(set.ranges(), &[0..1, 1..2, 2..3]);
        assert_eq!(set.add_next_occurrence("aaa"), set);

        let set = CaretSet::single(0..2).add_next_occurrence("aaaa");
        assert_eq!(set.ranges(), &[0..2, 2..4]);
        assert_eq!(set.add_next_occurrence("aaaa"), set);
    }

    #[test]
    fn select_all_occurrences_keeps_the_primary_occurrence() {
        let text = "foo bar foo bar foo";
        let set = CaretSet::single(9..9).select_all_occurrences(text);
        assert_eq!(set.ranges(), &[0..3, 8..11, 16..19]);
        assert_eq!(set.primary(), 8..11);
        let set = CaretSet::single(4..7).select_all_occurrences(text);
        assert_eq!(set.ranges(), &[4..7, 12..15]);
        assert_eq!(set.primary(), 4..7);
    }

    #[test]
    fn select_all_occurrences_reserves_the_primary_among_overlapping_hits() {
        // The second `aba` of `ababa` stays selected, not the first.
        let set = CaretSet::single(2..5).select_all_occurrences("ababa");
        assert_eq!(set.ranges(), &[2..5]);
        assert_eq!(set.primary(), 2..5);
        let (edits, _) = set.insert("X");
        assert_eq!(apply("ababa", &edits), "abX");
        let set = CaretSet::single(0..3).select_all_occurrences("ababa");
        assert_eq!((set.ranges(), set.primary()), (&[0..3][..], 0..3));

        let set = CaretSet::single(1..2).select_all_occurrences("aaa");
        assert_eq!(set.ranges(), &[0..1, 1..2, 2..3]);
        assert_eq!(set.primary(), 1..2);
        let set = CaretSet::single(1..3).select_all_occurrences("aaa");
        assert_eq!((set.ranges(), set.primary()), (&[1..3][..], 1..3));

        // Non-overlapping hits on both sides join, adjacent ones included.
        let set = CaretSet::single(2..4).select_all_occurrences("aaaaaa");
        assert_eq!(set.ranges(), &[0..2, 2..4, 4..6]);
        assert_eq!(set.primary(), 2..4);
        let set = CaretSet::single(3..5).select_all_occurrences("aaaaaaaa");
        assert_eq!(set.ranges(), &[0..2, 3..5, 5..7]);
        assert_eq!(set.primary(), 3..5);
        let (edits, _) = set.insert("-");
        assert_eq!(apply("aaaaaaaa", &edits), "-a--a");
    }

    #[test]
    fn insert_replaces_every_selection_in_one_descending_batch() {
        let text = "foo x foo y foo";
        let set = CaretSet::single(0..0).select_all_occurrences(text);
        let (edits, after) = set.insert("ba");
        assert_eq!(edits, vec![(12..15, "ba".to_owned()), (6..9, "ba".to_owned()), (0..3, "ba".to_owned())]);
        assert_eq!(apply(text, &edits), "ba x ba y ba");
        assert_eq!(after.ranges(), &[2..2, 7..7, 12..12]);
        assert_eq!(after.primary(), 2..2);
    }

    #[test]
    fn backspacing_carets_into_each_other_merges_them() {
        let text = "abc";
        let (edits, after) = carets(&[1, 2]).delete_backward();
        assert_eq!(apply(text, &edits), "c");
        assert_eq!(after, CaretSet::single(0..0));
        // A caret at the start deletes nothing and emits no edit.
        let (edits, after) = carets(&[0, 2]).delete_backward();
        assert_eq!(edits, vec![(1..2, String::new())]);
        assert_eq!(after.ranges(), &[0..0, 1..1]);
    }

    #[test]
    fn delete_forward_removes_selections_and_merges_carets() {
        let text = "abcd";
        let (edits, after) = carets(&[1, 2]).delete_forward(4);
        assert_eq!(apply(text, &edits), "ad");
        assert_eq!(after, CaretSet::single(1..1));
        let (edits, after) = CaretSet::new(vec![0..2, 4..4], 1).delete_forward(4);
        assert_eq!(apply(text, &edits), "cd");
        assert_eq!(after.ranges(), &[0..0, 2..2]);
        assert_eq!(after.primary(), 2..2);
    }

    #[test]
    fn moving_collapses_selections_then_steps_and_clamps() {
        let set = CaretSet::new(vec![2..4, 6..6, 9..9], 0);
        assert_eq!(set.move_carets(CaretMove::Left, 9).ranges(), &[2..2, 5..5, 8..8]);
        assert_eq!(set.move_carets(CaretMove::Right, 9).ranges(), &[4..4, 7..7, 9..9]);
        let merged = carets(&[0, 1]).move_carets(CaretMove::Left, 5);
        assert_eq!(merged, CaretSet::single(0..0));
    }

    #[test]
    fn offsets_count_characters_not_bytes() {
        let text = "한국 😀한국 한국";
        let set = CaretSet::single(1..1).select_all_occurrences(text);
        assert_eq!(set.ranges(), &[0..2, 4..6, 7..9]);
        let (edits, after) = set.insert("어");
        assert_eq!(apply(text, &edits), "어 😀어 어");
        assert_eq!(after.ranges(), &[1..1, 4..4, 6..6]);
        let (edits, after) = after.delete_backward();
        assert_eq!(apply("어 😀어 어", &edits), " 😀 ");
        assert_eq!(after.ranges(), &[0..0, 2..2, 3..3]);
    }

    #[test]
    fn crlf_is_moved_and_deleted_as_one_unit() {
        let text = "foo\r\nfoo\r\nbar";
        // Moving right from line ends (3 and 8) jumps over `\r\n` to line starts (5 and 10).
        let at_ends = carets(&[3, 8]);
        let after_right = at_ends.move_carets_in(CaretMove::Right, text);
        assert_eq!(after_right.ranges(), &[5..5, 10..10]);
        // Moving left from line starts jumps back over `\r\n` to line ends (3 and 8).
        let after_left = after_right.move_carets_in(CaretMove::Left, text);
        assert_eq!(after_left.ranges(), &[3..3, 8..8]);
        // Backspace at line starts deletes both `\r` and `\n`, leaving no lone `\r`.
        let (edits, next) = after_right.delete_backward_in(text);
        assert_eq!(apply(text, &edits), "foofoobar");
        assert_eq!(next.ranges(), &[3..3, 6..6]);
        // Delete forward at line ends also deletes both `\r` and `\n`.
        let (edits, next) = at_ends.delete_forward_in(text);
        assert_eq!(apply(text, &edits), "foofoobar");
        assert_eq!(next.ranges(), &[3..3, 6..6]);
        // Lone CR and lone LF still delete one character.
        let lone = "a\rb\nc";
        let (edits, _) = carets(&[2, 4]).delete_backward_in(lone);
        assert_eq!(apply(lone, &edits), "abc");
    }
}
