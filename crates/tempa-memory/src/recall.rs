use std::cmp::Reverse;
use std::collections::HashSet;

use tempa_core::{Memory, MemoryFreshness};

/// Ranks `memories` against `query` and returns at most `limit` of them.
///
/// Ranking is a case-insensitive count of query terms that appear in the
/// memory text or its anchor path and symbol. Memories with no overlap and
/// [`MemoryFreshness::Orphaned`] memories are never returned. [`Stale`]
/// memories rank below all fresh and unanchored ones; within a tier, more
/// overlap wins, then the more recently created memory, then input order.
///
/// [`Stale`]: MemoryFreshness::Stale
pub fn recall<'a>(memories: &'a [Memory], query: &str, limit: usize) -> Vec<&'a Memory> {
    let query_terms = terms(query);
    if query_terms.is_empty() || limit == 0 {
        return Vec::new();
    }
    let mut scored: Vec<(&Memory, usize)> = memories
        .iter()
        .filter(|memory| memory.freshness != MemoryFreshness::Orphaned)
        .filter_map(|memory| {
            let memory_terms = memory_terms(memory);
            let overlap = query_terms
                .iter()
                .filter(|term| memory_terms.contains(*term))
                .count();
            (overlap > 0).then_some((memory, overlap))
        })
        .collect();
    // The sort is stable, so equal keys keep their input order.
    scored.sort_by_key(|(memory, overlap)| {
        (
            memory.freshness == MemoryFreshness::Stale,
            Reverse(*overlap),
            Reverse(memory.created_at),
        )
    });
    scored
        .into_iter()
        .take(limit)
        .map(|(memory, _)| memory)
        .collect()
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

/// Lowercased alphanumeric words; punctuation and `_` split words.
fn terms(text: &str) -> HashSet<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_lowercase)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempa_core::{CodeAnchor, MemoryId, MemoryScope};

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
        let found = recall(&memories, "Flush WAL checkpoint", 10);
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
        ];
        assert_eq!(recall(&memories, "alpha", 1).len(), 1);
        assert!(recall(&memories, "alpha", 0).is_empty());
        assert!(recall(&memories, "  ", 5).is_empty());
        assert!(recall(&memories, "beta", 5).is_empty());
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
