// SPDX-License-Identifier: GPL-3.0-or-later
//! Ctrl+K search: a flat list of things the launcher can do or show, matched by
//! words in any order.

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry<A> {
    pub title: String,
    /// Extra words that should find this entry (synonyms, the setting's key).
    pub keywords: String,
    pub hint: String,
    pub action: A,
}

/// How well `entry` answers `query`; `None` when a word of the query is missing.
/// Title matches beat keyword matches; a match at the start of a word beats one inside.
pub fn score<A>(entry: &Entry<A>, query: &str) -> Option<u32> {
    let title = entry.title.to_lowercase();
    let keys = entry.keywords.to_lowercase();
    let mut total = 0;
    for word in query.to_lowercase().split_whitespace() {
        let starts = |hay: &str| {
            hay.split(|c: char| !c.is_alphanumeric())
                .any(|w| w.starts_with(word))
        };
        total += if title.starts_with(word) {
            100
        } else if starts(&title) {
            60
        } else if title.contains(word) {
            40
        } else if starts(&keys) {
            25
        } else if keys.contains(word) {
            10
        } else {
            return None;
        };
    }
    Some(total)
}

/// Entries matching `query`, best first; an empty query returns everything in order.
pub fn search<'a, A>(entries: &'a [Entry<A>], query: &str, limit: usize) -> Vec<&'a Entry<A>> {
    let mut hits: Vec<(u32, usize, &Entry<A>)> = entries
        .iter()
        .enumerate()
        .filter_map(|(i, e)| Some((score(e, query)?, i, e)))
        .collect();
    hits.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    hits.into_iter().take(limit).map(|h| h.2).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn e(title: &str, keywords: &str) -> Entry<u8> {
        Entry {
            title: title.into(),
            keywords: keywords.into(),
            hint: String::new(),
            action: 0,
        }
    }

    #[test]
    fn finds_by_any_words_and_ranks_titles_first() {
        let list = [
            e("Settings", "preferences options"),
            e("Frame generation", "LARP_FRAME_GENERATION fg dlss fsr"),
            e(
                "Collect logs for a bug report",
                "zip diagnostics play.log crash",
            ),
            e("Upscaler", "dlss fsr xess LARP_UPSCALER"),
            e("Back up saves", "backup save game"),
        ];
        let titles = |q: &str| -> Vec<&str> {
            search(&list, q, 10)
                .iter()
                .map(|e| e.title.as_str())
                .collect()
        };
        assert_eq!(titles("log"), ["Collect logs for a bug report"]);
        assert_eq!(titles("dlss"), ["Frame generation", "Upscaler"]);
        assert_eq!(titles("gen frame"), ["Frame generation"]);
        assert_eq!(titles("SAVE"), ["Back up saves"]);
        assert_eq!(titles("s")[..2], ["Settings", "Back up saves"]);
        assert_eq!(titles("upscaler LARP_"), ["Upscaler"]);
        assert!(titles("zzz").is_empty());
        assert_eq!(titles("").len(), 5);
        assert_eq!(search(&list, "", 2).len(), 2);
    }
}
