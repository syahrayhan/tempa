use std::cmp::Reverse;
use std::collections::HashSet;

use perihelion_core::{Memory, MemoryFreshness};

/// Words that carry no signal for matching: English function words plus
/// common code keywords.
const STOPWORDS: &[&str] = &[
    "the", "and", "for", "with", "this", "that", "from", "into", "should", "must", "use", "always",
    "never", "not", "are", "was", "have", "has", "does", "what", "how", "when", "where", "why",
    "can", "will", "all", "any", "but", "its", "our", "you", "your", "pub", "let", "mut", "impl",
    "self", "true", "false", "none", "some",
];

/// Picks at most `limit` memories to show the agent for `query`.
///
/// [`MemoryFreshness::Orphaned`] memories are never returned, and `limit == 0`
/// returns nothing.
///
/// - **Always-loaded floor**: when the non-orphaned memories fit within
///   `limit`, all of them are returned and `query` is ignored (even if empty).
///   Order: fresh and unanchored before [`Stale`], then the most recent
///   (`created_at` or `verified_at`, whichever is later) first.
/// - **Ranked path**: otherwise each memory is scored by how many distinct
///   query terms it shares with its text, anchor path and anchor symbol
///   (case-insensitive; stopwords and tokens under 3 characters are ignored).
///   Order: more overlap first, then fresh before [`Stale`], then most recent.
///   Zero-overlap memories are kept and fill any slots left by that order.
///
/// Ties keep input order.
///
/// [`Stale`]: MemoryFreshness::Stale
pub fn recall<'a>(memories: &'a [Memory], query: &str, limit: usize) -> Vec<&'a Memory> {
    if limit == 0 {
        return Vec::new();
    }
    let mut live: Vec<&Memory> = memories
        .iter()
        .filter(|memory| memory.freshness != MemoryFreshness::Orphaned)
        .collect();
    // The sorts are stable, so equal keys keep their input order.
    if live.len() <= limit {
        live.sort_by_key(|memory| {
            (
                memory.freshness == MemoryFreshness::Stale,
                Reverse(recency(memory)),
            )
        });
        return live;
    }
    let query_terms = terms(query);
    let mut scored: Vec<(&Memory, usize)> = live
        .into_iter()
        .map(|memory| {
            let memory_terms = memory_terms(memory);
            let overlap = query_terms
                .iter()
                .filter(|term| memory_terms.contains(*term))
                .count();
            (memory, overlap)
        })
        .collect();
    scored.sort_by_key(|(memory, overlap)| {
        (
            Reverse(*overlap),
            memory.freshness == MemoryFreshness::Stale,
            Reverse(recency(memory)),
        )
    });
    scored
        .into_iter()
        .take(limit)
        .map(|(memory, _)| memory)
        .collect()
}

/// The later of creation and last verification.
fn recency(memory: &Memory) -> i64 {
    memory.created_at.max(memory.verified_at.unwrap_or(0))
}

fn memory_terms(memory: &Memory) -> HashSet<String> {
    let mut set = terms(&memory.text);
    if let Some(anchor) = &memory.anchor {
        set.extend(terms(&anchor.path));
        if let Some(symbol) = &anchor.symbol {
            set.extend(terms(symbol));
        }
    }
    set
}

/// Lowercased alphanumeric words of 3+ characters, minus [`STOPWORDS`];
/// punctuation and `_` split words.
fn terms(text: &str) -> HashSet<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .map(str::to_lowercase)
        .filter(|word| word.chars().count() >= 3 && !STOPWORDS.contains(&word.as_str()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use perihelion_core::{CodeAnchor, MemoryId, MemoryScope};

    fn memory(text: &str, freshness: MemoryFreshness, created_at: i64) -> Memory {
        Memory {
            id: MemoryId::generate(),
            project_id: None,
            scope: MemoryScope::Project,
            branch: None,
            text: text.to_owned(),
            anchor: None,
            freshness,
            supersedes: None,
            source_thread_id: None,
            created_at,
            verified_at: None,
        }
    }

    fn texts<'a>(found: &[&'a Memory]) -> Vec<&'a str> {
        found.iter().map(|m| m.text.as_str()).collect()
    }

    #[test]
    fn ranks_by_overlap_case_insensitively() {
        let memories = vec![
            memory("The WAL needs a FLUSH on close", MemoryFreshness::Fresh, 1),
            memory("flush the wal before checkpoint", MemoryFreshness::Fresh, 2),
            memory("unrelated note about colors", MemoryFreshness::Fresh, 3),
            memory("checkpoint only", MemoryFreshness::Unanchored, 4),
        ];
        let found = recall(&memories, "Flush WAL checkpoint", 3);
        assert_eq!(
            texts(&found),
            vec![
                "flush the wal before checkpoint",
                "The WAL needs a FLUSH on close",
                "checkpoint only",
            ]
        );
    }

    #[test]
    fn never_returns_orphaned_and_ranks_stale_last() {
        let memories = vec![
            memory("wal flush orphaned", MemoryFreshness::Orphaned, 1),
            memory("wal flush wal flush stale", MemoryFreshness::Stale, 2),
            memory("wal fresh", MemoryFreshness::Fresh, 3),
            memory("wal unanchored", MemoryFreshness::Unanchored, 4),
        ];
        let found = recall(&memories, "wal flush", 10);
        // Fresh and unanchored first, even with less overlap, stale after.
        assert_eq!(
            texts(&found),
            vec!["wal unanchored", "wal fresh", "wal flush wal flush stale"]
        );
    }

    #[test]
    fn respects_limit_and_empty_queries() {
        let memories = vec![
            memory("alpha", MemoryFreshness::Fresh, 1),
            memory("alpha", MemoryFreshness::Fresh, 2),
            memory("gamma", MemoryFreshness::Fresh, 3),
        ];
        assert_eq!(recall(&memories, "alpha", 1).len(), 1);
        assert!(recall(&memories, "alpha", 0).is_empty());
        // Empty or unmatched queries still fill `limit` (ranked path, no overlap).
        assert_eq!(texts(&recall(&memories, "  ", 2)), vec!["gamma", "alpha"]);
        assert_eq!(texts(&recall(&memories, "beta", 2)), vec!["gamma", "alpha"]);
    }

    #[test]
    fn floor_includes_everything_when_few() {
        let mut verified = memory("verified old", MemoryFreshness::Fresh, 1);
        verified.verified_at = Some(50);
        let memories = vec![
            memory("stale newest", MemoryFreshness::Stale, 100),
            memory("fresh older", MemoryFreshness::Fresh, 10),
            memory("orphaned", MemoryFreshness::Orphaned, 200),
            memory("unanchored newer", MemoryFreshness::Unanchored, 20),
            verified,
        ];
        let expected = vec![
            "verified old",
            "unanchored newer",
            "fresh older",
            "stale newest",
        ];
        // Query is ignored, even when empty or unmatched; exactly `limit` fits too.
        assert_eq!(texts(&recall(&memories, "", 10)), expected);
        assert_eq!(texts(&recall(&memories, "zzz", 4)), expected);
    }

    #[test]
    fn stopwords_and_short_tokens_do_not_score() {
        let memories = vec![
            memory("the and for with this that", MemoryFreshness::Fresh, 5),
            memory("go db io", MemoryFreshness::Fresh, 4),
            memory("wal flush", MemoryFreshness::Fresh, 1),
        ];
        let found = recall(&memories, "the and for go db wal", 1);
        assert_eq!(texts(&found), vec!["wal flush"]);
    }

    #[test]
    fn ranked_path_prefers_overlap_then_freshness_then_recency() {
        let mut verified = memory("unrelated dates", MemoryFreshness::Fresh, 1);
        verified.verified_at = Some(20);
        let memories = vec![
            memory("flush wal checkpoint ordering", MemoryFreshness::Fresh, 1),
            memory("flush wal stale", MemoryFreshness::Stale, 9),
            memory("flush wal fresh", MemoryFreshness::Fresh, 2),
            memory("wal flush notes", MemoryFreshness::Fresh, 5),
            memory("checkpoint", MemoryFreshness::Fresh, 3),
            memory("unrelated apples", MemoryFreshness::Fresh, 4),
            memory("unrelated bananas", MemoryFreshness::Unanchored, 6),
            memory("unrelated cherries", MemoryFreshness::Stale, 10),
            memory(
                "flush wal checkpoint orphaned",
                MemoryFreshness::Orphaned,
                11,
            ),
            verified,
        ];
        let found = recall(&memories, "flush wal checkpoint", 7);
        assert_eq!(
            texts(&found),
            vec![
                // overlap 3
                "flush wal checkpoint ordering",
                // overlap 2: fresh by recency, then stale
                "wal flush notes",
                "flush wal fresh",
                "flush wal stale",
                // overlap 1
                "checkpoint",
                // overlap 0 fills the rest: recency (verified_at counts), fresh first
                "unrelated dates",
                "unrelated bananas",
            ]
        );
    }

    #[test]
    fn matches_anchor_path_and_symbol() {
        let mut anchored = memory("be careful here", MemoryFreshness::Fresh, 1);
        anchored.anchor = Some(CodeAnchor {
            path: "src/store.rs".to_owned(),
            symbol: Some("Store::open".to_owned()),
            ast_hash: "h".to_owned(),
        });
        let memories = vec![anchored];
        assert_eq!(recall(&memories, "store open", 5).len(), 1);
    }
}
