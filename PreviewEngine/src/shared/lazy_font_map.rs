// Pitex-authored lazy pdftex.map index (AGPL-3.0-or-later).
//
// Indexes a default pdftex.map buffer in a single sequential pass without
// per-line heap allocations, tracking duplicate TFM count and supporting O(1)
// on-demand materialization of only the fonts a document actually uses.

#[derive(Clone, Copy, Debug)]
pub struct MapLine {
    pub line_start: u32,
    pub line_len: u32,
    pub tfm_start: u32,
    pub tfm_len: u32,
    /// Materialized index inside `font_cache.map`, or `-1` while lazy.
    pub slot: i32,
}

pub struct LazyFontMap {
    /// Unique non-comment lines in first-appearance order.
    pub lines: Vec<MapLine>,
    /// Open-addressed hash table storing 1-based indices into `lines` (0 = empty).
    table: Vec<u32>,
    pub duplicate_maps: i32,
}

#[inline]
fn find_byte(haystack: &[u8], needle: u8) -> Option<usize> {
    if haystack.is_empty() {
        return None;
    }
    let ptr = unsafe { libc::memchr(haystack.as_ptr().cast(), needle as libc::c_int, haystack.len()) };
    if ptr.is_null() {
        None
    } else {
        Some((ptr as usize) - (haystack.as_ptr() as usize))
    }
}

#[inline]
fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf29ce484222325;
    for &b in bytes {
        hash ^= b as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

/// Extract the next token from `line[pos..]`, matching `fonts.rs`'s `next_token()`.
/// Returns `(token_start_rel, token_len, quoted, next_pos)`.
fn next_token(line: &[u8], mut pos: usize) -> Option<(usize, usize, bool, usize)> {
    while pos < line.len() && matches!(line[pos], b' ' | b'\t') {
        pos += 1;
    }
    if pos >= line.len() {
        return None;
    }
    if line[pos] == b'"' {
        pos += 1;
        let start = pos;
        while pos < line.len() && line[pos] != b'"' {
            pos += 1;
        }
        let len = pos - start;
        if pos < line.len() {
            pos += 1;
        }
        Some((start, len, true, pos))
    } else {
        let start = pos;
        while pos < line.len() && !matches!(line[pos], b' ' | b'\t') {
            pos += 1;
        }
        let len = pos - start;
        if pos < line.len() {
            pos += 1;
        }
        Some((start, len, false, pos))
    }
}

/// Extract the PostScript name token from a single map line, matching `pitex_parse_map_text`.
fn extract_psname(line: &[u8]) -> Option<&[u8]> {
    let (_, _, _, mut pos) = next_token(line, 0)?;
    while let Some((start, len, quoted, next_pos)) = next_token(line, pos) {
        pos = next_pos;
        if quoted {
            continue;
        }
        let tok = &line[start..start + len];
        if tok.first() == Some(&b'<') {
            let mut f = &tok[1..];
            if matches!(f.first(), Some(b'<' | b'[')) {
                f = &f[1..];
            }
            if f.is_empty() {
                if let Some((_, _, _, consumed)) = next_token(line, pos) {
                    pos = consumed;
                } else {
                    break;
                }
            }
            continue;
        }
        if !tok.first().is_some_and(|b| b.is_ascii_digit()) {
            return Some(tok);
        }
    }
    None
}

impl LazyFontMap {
    /// Build a lazy index over `data` (truncated at the first NUL byte to match C strings).
    /// Returns `None` if `data` exceeds `u32::MAX` bytes.
    pub fn build(data: &[u8]) -> Option<Self> {
        let end = find_byte(data, 0).unwrap_or(data.len());
        if end > u32::MAX as usize {
            return None;
        }
        let bytes = &data[..end];
        let est_lines = (bytes.len() / 100).max(16);
        let initial_table_len = (est_lines.saturating_mul(2))
            .checked_next_power_of_two()
            .unwrap_or(1024)
            .max(64);
        let mut lines: Vec<MapLine> = Vec::with_capacity(est_lines);
        let mut table = vec![0u32; initial_table_len];
        let mut mask = table.len() - 1;
        let mut duplicate_maps: i32 = 0;

        let mut pos = 0usize;
        while pos < bytes.len() {
            let nl = find_byte(&bytes[pos..], b'\n').map(|off| pos + off);
            let line_end = nl.unwrap_or(bytes.len());
            let mut p = pos;
            while p < line_end && matches!(bytes[p], b' ' | b'\t') {
                p += 1;
            }
            if p < line_end && !matches!(bytes[p], b'%' | b'#' | b'*' | b';') {
                let line = &bytes[p..line_end];
                if let Some((tfm_rel, tfm_len, _, _)) = next_token(line, 0) {
                    let tfm_start = p + tfm_rel;
                    let tfm = &bytes[tfm_start..tfm_start + tfm_len];
                    let hash = fnv1a_64(tfm);

                    if (lines.len() + 1) * 2 > table.len() {
                        let new_len = table.len().checked_mul(2)?;
                        let mut new_table = vec![0u32; new_len];
                        let new_mask = new_len - 1;
                        for (idx, existing) in lines.iter().enumerate() {
                            let s = existing.tfm_start as usize;
                            let e = s + existing.tfm_len as usize;
                            let mut slot = (fnv1a_64(&bytes[s..e]) as usize) & new_mask;
                            while new_table[slot] != 0 {
                                slot = (slot + 1) & new_mask;
                            }
                            new_table[slot] = (idx + 1) as u32;
                        }
                        table = new_table;
                        mask = new_mask;
                    }

                    let mut slot = (hash as usize) & mask;
                    let mut duplicate = false;
                    while table[slot] != 0 {
                        let existing = &lines[(table[slot] - 1) as usize];
                        let s = existing.tfm_start as usize;
                        let e = s + existing.tfm_len as usize;
                        if &bytes[s..e] == tfm {
                            duplicate = true;
                            break;
                        }
                        slot = (slot + 1) & mask;
                    }
                    if duplicate {
                        duplicate_maps = duplicate_maps.saturating_add(1);
                    } else {
                        let idx = lines.len();
                        lines.push(MapLine {
                            line_start: p as u32,
                            line_len: (line_end - p) as u32,
                            tfm_start: tfm_start as u32,
                            tfm_len: tfm_len as u32,
                            slot: -1,
                        });
                        table[slot] = (idx + 1) as u32;
                    }
                }
            }
            pos = match nl {
                Some(i) => i + 1,
                None => break,
            };
        }

        Some(Self {
            lines,
            table,
            duplicate_maps,
        })
    }

    /// Look up a TFM name in O(1) expected time.
    pub fn find_tfm(&self, data: &[u8], tfm: &[u8]) -> Option<usize> {
        if self.table.is_empty() {
            return None;
        }
        let mask = self.table.len() - 1;
        let mut slot = (fnv1a_64(tfm) as usize) & mask;
        for _ in 0..self.table.len() {
            let entry_idx = self.table[slot];
            if entry_idx == 0 {
                return None;
            }
            let line = &self.lines[(entry_idx - 1) as usize];
            let s = line.tfm_start as usize;
            let e = s + line.tfm_len as usize;
            if data.get(s..e) == Some(tfm) {
                return Some((entry_idx - 1) as usize);
            }
            slot = (slot + 1) & mask;
        }
        None
    }

    /// Look up the first unique map line whose PostScript name matches `psname`.
    pub fn find_psname(&self, data: &[u8], psname: &[u8]) -> Option<usize> {
        for (idx, line) in self.lines.iter().enumerate() {
            let s = line.line_start as usize;
            let e = s + line.line_len as usize;
            let Some(slice) = data.get(s..e) else {
                continue;
            };
            if extract_psname(slice) == Some(psname) {
                return Some(idx);
            }
        }
        None
    }
}
