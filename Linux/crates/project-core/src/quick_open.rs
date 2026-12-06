//! Port of `Packages/TexCore/Sources/ProjectCore/QuickOpen.swift` — the
//! Quick Open file filter. Keep both suites aligned.

pub struct QuickOpen;

impl QuickOpen {
    /// `candidates` (relative paths with `/`) whose path holds the query,
    /// spaces removed, as a case-insensitive subsequence: basename
    /// substring matches first, then path substring matches, then the
    /// rest, each by path length then lexicographically. An empty query
    /// lists every candidate sorted.
    pub fn filter(query: &str, candidates: &[String]) -> Vec<String> {
        let query = query.replace(' ', "").to_lowercase();
        if query.is_empty() {
            let mut all = candidates.to_vec();
            all.sort();
            return all;
        }
        let mut ranked: Vec<(u8, usize, &String)> = candidates
            .iter()
            .filter_map(|path| {
                let lower = path.to_lowercase();
                let mut rest = lower.chars();
                if !query.chars().all(|q| rest.any(|c| c == q)) {
                    return None;
                }
                let basename = lower.rsplit('/').next().unwrap_or(&lower);
                let tier = if basename.contains(&query) { 0 } else if lower.contains(&query) { 1 } else { 2 };
                Some((tier, path.chars().count(), path))
            })
            .collect();
        ranked.sort();
        ranked.into_iter().map(|(_, _, path)| path.clone()).collect()
    }
}
