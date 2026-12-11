//! Matching for the command palette and the keyboard shortcut table. Kept
//! free of the DOM so they can be tested natively.
// Native builds compile this module only for its tests.
#![cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
use crate::route::Page;

/// How well `text` matches `query`, lower is better, or `None` when it does
/// not. Every word of the query must appear in the text; words found at the
/// start of a word in the text rank higher, and earlier matches rank higher.
pub fn score(query: &str, text: &str) -> Option<u32> {
    let text = text.to_lowercase();
    let mut total = 0u32;
    for word in query.to_lowercase().split_whitespace() {
        let at = text.find(word)?;
        let starts_word = at == 0 || !text.as_bytes()[at - 1].is_ascii_alphanumeric();
        total += at as u32 + if starts_word { 0 } else { 50 };
    }
    Some(total)
}

/// The indices of `texts` that match `query`, best first, at most `limit`.
/// Ties keep their original order, so groups stay together.
pub fn rank<'a>(query: &str, texts: impl IntoIterator<Item = &'a str>, limit: usize) -> Vec<usize> {
    let mut hits: Vec<(u32, usize)> = texts
        .into_iter()
        .enumerate()
        .filter_map(|(i, t)| score(query, t).map(|s| (s, i)))
        .collect();
    hits.sort_by_key(|&(s, i)| (s, i));
    hits.into_iter().take(limit).map(|(_, i)| i).collect()
}

/// After `g`, the key that opens each page.
pub const GO_KEYS: &[(&str, Page)] = &[
    ("o", Page::Overview),
    ("s", Page::Sessions),
    ("t", Page::Timeline),
    ("u", Page::Usage),
    ("h", Page::Recorder),
    ("c", Page::Checkpoints),
    ("p", Page::Privacy),
    ("d", Page::Storage),
    ("i", Page::Integrations),
    (",", Page::Settings),
    ("a", Page::About),
];

pub fn go_key(key: &str) -> Option<Page> {
    GO_KEYS.iter().find(|(k, _)| *k == key).map(|(_, p)| *p)
}

/// Every shortcut, for the reference sheet. None restores or deletes anything.
pub const SHORTCUTS: &[(&str, &str)] = &[
    ("Ctrl K  or  ⌘ K", "Open the command palette"),
    ("?", "Show these shortcuts"),
    ("[", "Collapse or expand the sidebar"),
    (
        "Escape",
        "Close a dialog, the navigation drawer or full screen",
    ),
    ("← →  or  ↑ ↓", "Step through timeline events"),
    ("Home  End", "First or newest timeline event"),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_query_word_must_match_and_word_starts_rank_first() {
        assert_eq!(score("", "Anything"), Some(0));
        assert!(score("chk", "Checkpoints").is_none());
        assert!(score("token cost", "Tokens & cost").is_some());
        assert!(score("cost zebra", "Tokens & cost").is_none());
        let start = score("set", "Settings").unwrap();
        let middle = score("set", "Reset view").unwrap();
        assert!(start < middle);
    }

    #[test]
    fn ranking_is_stable_and_limited() {
        let texts = [
            "Go to Timeline",
            "Go to Tokens & cost",
            "Theme: Light",
            "Go to Sessions",
        ];
        assert_eq!(rank("go", texts, 10), [0, 1, 3]);
        assert_eq!(rank("t", texts, 2), [2, 0]);
        assert_eq!(rank("", texts, 3), [0, 1, 2]);
    }

    #[test]
    fn go_keys_name_every_page_once() {
        use crate::route::NAVIGATION;
        let pages: Vec<Page> = NAVIGATION.iter().flat_map(|s| s.pages).copied().collect();
        for page in &pages {
            assert_eq!(
                GO_KEYS.iter().filter(|(_, p)| p == page).count(),
                1,
                "{page:?}"
            );
        }
        assert_eq!(go_key("c"), Some(Page::Checkpoints));
        assert_eq!(go_key("x"), None);
    }
}
