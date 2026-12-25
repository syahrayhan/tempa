//! What is done to a transcript: hesitation words dropped, the dictionary's
//! spellings applied, and the spacing around the cursor.

use serde::{Deserialize, Serialize};

/// Combined personal and project entries, as in T3 Code.
pub const MAX_WORDS: usize = 100;

/// A term to spell the user's way, and the misspellings that mean it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CustomWord {
    pub term: String,
    #[serde(default)]
    pub aliases: Vec<String>,
}

impl CustomWord {
    fn spellings(&self) -> impl Iterator<Item = &str> {
        std::iter::once(&self.term)
            .chain(&self.aliases)
            .map(String::as_str)
    }
}

/// `first` then what of `rest` shares no spelling with it, up to [`MAX_WORDS`].
pub fn merge_words(first: &[CustomWord], rest: &[CustomWord]) -> Vec<CustomWord> {
    let taken: Vec<String> = first
        .iter()
        .flat_map(CustomWord::spellings)
        .map(str::to_lowercase)
        .collect();
    first
        .iter()
        .chain(
            rest.iter()
                .filter(|w| !w.spellings().any(|s| taken.contains(&s.to_lowercase()))),
        )
        .take(MAX_WORDS)
        .cloned()
        .collect()
}

fn word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// Where `spelling` next stands alone in `text` at or after `from`, ignoring case.
fn find_word(text: &str, spelling: &str, from: usize) -> Option<(usize, usize)> {
    let first = spelling.chars().next()?;
    for (start, _) in text[from..].char_indices().map(|(i, c)| (i + from, c)) {
        let mut rest = text[start..].char_indices();
        let mut end = start;
        let matched = spelling.chars().all(|want| match rest.next() {
            Some((i, got)) => {
                end = start + i + got.len_utf8();
                got.to_lowercase().eq(want.to_lowercase())
            }
            None => false,
        });
        if !matched {
            continue;
        }
        let before = text[..start].chars().next_back();
        let after = text[end..].chars().next();
        if (word_char(first) && before.is_some_and(word_char))
            || (spelling.ends_with(word_char) && after.is_some_and(word_char))
        {
            continue;
        }
        return Some((start, end));
    }
    None
}

/// `text` with every alias, and every other casing of a term, spelled as the term.
// shortcut: whole words only; T3 also matches misheard terms by sound. Add that
// if aliases prove too much work to keep.
pub fn apply_words(text: &str, words: &[CustomWord]) -> String {
    let mut text = text.to_owned();
    for word in words {
        for spelling in word.spellings().filter(|s| !s.trim().is_empty()) {
            let mut from = 0;
            while let Some((start, end)) = find_word(&text, spelling, from) {
                text.replace_range(start..end, &word.term);
                from = start + word.term.len();
            }
        }
    }
    text
}

const FILLERS: [&str; 13] = [
    "uh", "uhm", "umm", "uhh", "uhhh", "ehh", "ehm", "ahm", "hmm", "hm", "mmm", "хм", "ммм",
];

fn language_fillers(language: &str) -> &'static [&'static str] {
    match language {
        "en" => &["um", "ah", "eh"],
        "de" => &["äh", "ähm"],
        "fr" => &["euh"],
        "pl" => &["yyy", "yyyy", "eee", "eeee"],
        _ => &[],
    }
}

fn comma(c: char) -> bool {
    ",，،、､".contains(c)
}

fn terminal(c: char) -> bool {
    ".!?…。．｡！？".contains(c)
}

/// `text` without hesitation words and the commas that went with them. A word
/// that is part of the correction cue stays.
pub fn remove_fillers(text: &str, language: &str, cue: &str) -> String {
    let own = language_fillers(language);
    let cue: Vec<String> = cue.split_whitespace().map(str::to_lowercase).collect();
    let mut out = String::new();
    let mut rest = text;
    let mut removed = false;
    let mut capitalize = false;
    while !rest.is_empty() {
        let end = rest.find(|c| !word_char(c)).unwrap_or(rest.len());
        if end == 0 {
            let c = rest.chars().next().unwrap_or_default();
            out.push(c);
            rest = &rest[c.len_utf8()..];
            continue;
        }
        let (word, after) = rest.split_at(end);
        rest = after;
        let lower = word.to_lowercase();
        // A dot or dash inside a name such as hmm.ai or uh-oh keeps it.
        let joined = |s: &str| {
            let mut chars = s.chars();
            matches!(chars.next(), Some('.' | '-' | '\'' | '’'))
                && chars.next().is_some_and(word_char)
        };
        let before_joined = {
            let mut chars = out.chars().rev();
            matches!(chars.next(), Some('.' | '-' | '\'' | '’'))
                && chars.next().is_some_and(word_char)
        };
        if !(FILLERS.contains(&lower.as_str()) || own.contains(&lower.as_str()))
            || cue.contains(&lower)
            || joined(rest)
            || before_joined
        {
            if std::mem::take(&mut capitalize) {
                let mut chars = word.chars();
                if let Some(first) = chars.next() {
                    out.extend(first.to_uppercase());
                    out.push_str(chars.as_str());
                }
            } else {
                out.push_str(word);
            }
            continue;
        }
        removed = true;
        let kept = out.trim_end_matches([' ', '\t']);
        let starts = kept.is_empty() || kept.ends_with(|c| terminal(c) || c == '\n');
        rest = rest.trim_start_matches(comma);
        if starts {
            rest = rest.trim_start_matches(terminal);
            capitalize = word.starts_with(char::is_uppercase);
        } else {
            let next = rest.trim_start_matches([' ', '\t']);
            if next.is_empty() || next.starts_with(terminal) {
                let kept = kept.trim_end_matches(comma).len();
                out.truncate(kept);
                rest = next;
                continue;
            }
        }
        while out.ends_with([' ', '\t']) && rest.starts_with([' ', '\t']) {
            rest = &rest[1..];
        }
        if out.is_empty() {
            rest = rest.trim_start_matches([' ', '\t']);
        }
    }
    if removed { out.trim().to_owned() } else { out }
}

/// `text` with the spaces it needs between `before` and `after`.
pub fn spaced(before: &str, text: &str, after: &str) -> String {
    let mut out = String::new();
    if before
        .chars()
        .next_back()
        .is_some_and(|c| !c.is_whitespace() && !"([{\"'“‘".contains(c))
        && !text.starts_with(|c: char| terminal(c) || comma(c))
    {
        out.push(' ');
    }
    out.push_str(text);
    if after.chars().next().is_some_and(char::is_alphanumeric) {
        out.push(' ');
    }
    out
}
