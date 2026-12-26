//! Matching for every "Find" bar, as T3 Code folds case (`threadSearch.ts`).

use std::ops::Range;

/// Every match of `query` in `text`, as byte ranges of `text`, left to right
/// and without overlaps. Case is ignored, a straight quote finds a curly one and
/// any run of whitespace in the query finds any run in the text.
// shortcut: composed and decomposed spellings of one letter are not matched
// with each other; add NFC folding when someone types one and stores the other.
pub fn find_ranges(text: &str, query: &str) -> Vec<Range<usize>> {
    let (needle, _) = fold(query.trim());
    if needle.is_empty() {
        return Vec::new();
    }
    let (folded, starts) = fold(text);
    let mut ranges = Vec::new();
    let mut from = 0;
    while let Some(at) = folded[from..].find(&needle).map(|at| at + from) {
        let end = at + needle.len();
        // Never ends between a letter and the mark written on it.
        let splits = folded[end..].starts_with(|c: char| ('\u{300}'..='\u{36f}').contains(&c));
        if splits {
            from = at + folded[at..].chars().next().map_or(1, char::len_utf8);
            continue;
        }
        ranges.push(original(&starts, at)..original(&starts, end));
        from = end;
    }
    ranges
}

/// `text` as it is compared, and for each of its characters where it starts
/// there and in `text`, with both ends as a last pair.
fn fold(text: &str) -> (String, Vec<(usize, usize)>) {
    let mut folded = String::with_capacity(text.len());
    let mut starts = Vec::with_capacity(text.len() + 1);
    let mut space = false;
    let mut chars = text.char_indices().peekable();
    while let Some((at, c)) = chars.next() {
        if c.is_whitespace() {
            if !space {
                starts.push((folded.len(), at));
                folded.push(' ');
            }
            space = true;
            continue;
        }
        space = false;
        starts.push((folded.len(), at));
        match c {
            // Lowercasing it would add a dot, the only change of length.
            'İ' => folded.push('i'),
            'ς' => folded.push('σ'),
            '‘' | '’' => folded.push('\''),
            '“' | '”' => folded.push('"'),
            _ => folded.extend(c.to_lowercase()),
        }
        // İ can also be stored as I and a combining dot.
        if folded.ends_with('i') {
            chars.next_if(|&(_, next)| next == '\u{307}');
        }
    }
    starts.push((folded.len(), text.len()));
    (folded, starts)
}

fn original(starts: &[(usize, usize)], folded: usize) -> usize {
    // A match starts and ends on a character of the folded text, as it matched
    // whole characters.
    let at = starts.partition_point(|&(f, _)| f < folded);
    starts[at.min(starts.len() - 1)].1
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found<'a>(text: &'a str, query: &str) -> Vec<&'a str> {
        find_ranges(text, query)
            .into_iter()
            .map(|range| &text[range])
            .collect()
    }

    #[test]
    fn matches_every_occurrence_whatever_the_case() {
        assert_eq!(found("Fox fox FOX", "fox"), ["Fox", "fox", "FOX"]);
        assert_eq!(found("aaaa", "aa"), ["aa", "aa"]);
        assert_eq!(
            found("say “hi” to  Ann\n\nLee", "\"HI\" to ann lee"),
            ["“hi” to  Ann\n\nLee"]
        );
        assert!(found("abc", "   ").is_empty());
    }

    #[test]
    fn folding_that_changes_lengths_keeps_the_ranges_on_characters() {
        assert_eq!(
            found("İstanbul istanbul I\u{307}ST", "ist"),
            ["İst", "ist", "I\u{307}ST"]
        );
        assert_eq!(found("straße STRAẞE", "ße"), ["ße", "ẞE"]);
        assert_eq!(found("ΟΔΟΣ οδός", "σ"), ["Σ", "ς"]);
        assert_eq!(found("é e\u{301}", "e"), Vec::<&str>::new());
        assert_eq!(found("😀İ😀", "i"), ["İ"]);
    }
}
