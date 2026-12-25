//! How the command palette ranks what was typed, after T3 Code's
//! `paletteSearch.ts`: words are found at their starts, one typo is forgiven
//! only when nothing matches without it, and groups come in the order of their
//! best match.

// A match is a list of ranges, often of one.
#![allow(clippy::single_range_in_vec_init)]

use std::cmp::Ordering;
use std::ops::Range;

/// A whole word.
const WHOLE_WORD: f32 = 1.0;
/// What a name equal to the whole query is worth.
const WHOLE_NAME: f32 = 1.5;
const MID_WORD: f32 = 0.3;
const TYPO: f32 = 0.45;
/// Words typed together: above a hit inside a word, below one at a word start.
const JOINED_WORDS: f32 = 0.6;
/// The most a match in hidden keywords alone lifts its group.
const KEYWORD_QUALITY: f32 = 0.65;
/// Shorter queries must equal a keyword: "co" would list most settings.
const KEYWORD_QUERY_MIN: usize = 4;
const RECENCY_HALF_LIFE_MS: f64 = 14.0 * 24.0 * 60.0 * 60.0 * 1000.0;
const USE_BOOST_LIMIT: f32 = 2.5;
const PINNED_BOOST: f32 = 0.15;
const FILLER: [&str; 10] = [
    "a", "an", "and", "for", "in", "of", "on", "the", "to", "with",
];

fn is_accent(c: char) -> bool {
    matches!(c, '\u{300}'..='\u{36f}' | '\u{1ab0}'..='\u{1aff}' | '\u{1dc0}'..='\u{1dff}'
        | '\u{fe20}'..='\u{fe2f}' | '\u{3099}' | '\u{309a}')
}

/// Lower case without accents, one letter for one letter.
fn fold(c: char) -> char {
    if c.is_ascii() {
        return c.to_ascii_lowercase();
    }
    // shortcut: Latin letters of Western and Central Europe; use a Unicode
    // decomposition table when another script's accents must be ignored.
    match c.to_lowercase().next().unwrap_or(c) {
        'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' | 'ā' | 'ă' | 'ą' => 'a',
        'ç' | 'ć' | 'ĉ' | 'ċ' | 'č' => 'c',
        'ď' | 'đ' | 'ð' => 'd',
        'è' | 'é' | 'ê' | 'ë' | 'ē' | 'ĕ' | 'ė' | 'ę' | 'ě' => 'e',
        'ĝ' | 'ğ' | 'ġ' | 'ģ' => 'g',
        'ĥ' | 'ħ' => 'h',
        'ì' | 'í' | 'î' | 'ï' | 'ĩ' | 'ī' | 'ĭ' | 'į' | 'ı' => 'i',
        'ĵ' => 'j',
        'ķ' => 'k',
        'ĺ' | 'ļ' | 'ľ' | 'ŀ' | 'ł' => 'l',
        'ñ' | 'ń' | 'ņ' | 'ň' => 'n',
        'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'ø' | 'ō' | 'ŏ' | 'ő' => 'o',
        'ŕ' | 'ŗ' | 'ř' => 'r',
        'ś' | 'ŝ' | 'ş' | 'š' | 'ș' => 's',
        'ţ' | 'ť' | 'ŧ' | 'ț' => 't',
        'ù' | 'ú' | 'û' | 'ü' | 'ũ' | 'ū' | 'ŭ' | 'ů' | 'ű' | 'ų' => 'u',
        'ŵ' => 'w',
        'ý' | 'ÿ' | 'ŷ' => 'y',
        'ź' | 'ż' | 'ž' => 'z',
        '‘' | '’' => '\'',
        'ς' => 'σ',
        other => other,
    }
}

fn is_cjk(c: char) -> bool {
    matches!(c, '\u{3040}'..='\u{30ff}' | '\u{3400}'..='\u{4dbf}' | '\u{4e00}'..='\u{9fff}' | '\u{f900}'..='\u{faff}')
}

/// Vowel signs belong to the letter before them.
fn is_mark(c: char) -> bool {
    matches!(c, '\u{900}'..='\u{903}' | '\u{93a}'..='\u{94f}' | '\u{981}'..='\u{983}'
        | '\u{9bc}'..='\u{9d7}' | '\u{e31}' | '\u{e34}'..='\u{e4e}' | '\u{200c}' | '\u{200d}')
}

fn in_word(c: char) -> bool {
    c.is_alphanumeric() || is_mark(c)
}

fn mask_bit(c: char) -> u64 {
    match c {
        'a'..='z' => 1 << (c as u32 - 'a' as u32),
        '0'..='9' => 1 << (26 + c as u32 - '0' as u32),
        _ => 0,
    }
}

/// Text ready to be searched: folded, with its word starts and where each
/// letter came from. Prepare it once, then score it on every key press.
#[derive(Clone, Debug, Default)]
pub struct SearchText {
    chars: Vec<char>,
    starts: Vec<bool>,
    /// The bytes of the source each folded letter covers.
    source: Vec<(u32, u32)>,
    mask: u64,
}

impl SearchText {
    pub fn new(text: &str) -> Self {
        let mut out = Self::default();
        let mut raw: Vec<char> = Vec::with_capacity(text.len());
        for (at, c) in text.char_indices() {
            let end = (at + c.len_utf8()) as u32;
            if is_accent(c) {
                if let Some(last) = out.source.last_mut() {
                    last.1 = end;
                }
                continue;
            }
            raw.push(c);
            let folded = fold(c);
            out.mask |= mask_bit(folded);
            out.chars.push(folded);
            out.source.push((at as u32, end));
        }
        out.starts = (0..raw.len()).map(|i| starts_word(&raw, i)).collect();
        out
    }

    fn len(&self) -> usize {
        self.chars.len()
    }

    /// Where the word at `at` ends: the next word start or separator.
    fn word_end(&self, at: usize) -> usize {
        (at + 1..self.len())
            .find(|&i| self.starts[i] || !in_word(self.chars[i]))
            .unwrap_or(self.len())
    }

    fn ends_word(&self, end: usize) -> bool {
        end >= self.len()
            || (!is_mark(self.chars[end])
                && (self.starts[end] || !self.chars[end].is_alphanumeric()))
    }

    fn bytes(&self, range: Range<usize>) -> Range<usize> {
        self.source[range.start].0 as usize..self.source[range.end - 1].1 as usize
    }
}

/// After a non-letter, at a camel case or digit boundary, or at any Chinese or
/// Japanese character. A possessive does not start a word.
fn starts_word(raw: &[char], at: usize) -> bool {
    let c = raw[at];
    if !(c.is_alphanumeric() || (!c.is_ascii() && !c.is_whitespace() && c > '\u{2190}')) {
        return false;
    }
    let Some(&previous) = at.checked_sub(1).and_then(|i| raw.get(i)) else {
        return true;
    };
    if matches!(previous, '\'' | '’') && at >= 2 && raw[at - 2].is_alphanumeric() {
        return false;
    }
    !in_word(previous)
        || (previous.is_lowercase() && c.is_uppercase())
        || (previous.is_uppercase()
            && c.is_uppercase()
            && raw.get(at + 1).is_some_and(|next| next.is_lowercase()))
        || previous.is_numeric() != c.is_numeric()
        || is_cjk(c)
}

struct Word {
    chars: Vec<char>,
    mask: u64,
    has_letter: bool,
    filler: bool,
}

/// What was typed.
pub struct Query {
    words: Vec<Word>,
    /// The words joined by one space.
    joined: Vec<char>,
    /// In double quotes: the words together, as typed.
    exact: bool,
    short: bool,
}

impl Query {
    /// `None` when there is nothing to search for.
    pub fn new(typed: &str) -> Option<Self> {
        let trimmed = typed.trim();
        let quote = |c: char| matches!(c, '"' | '“' | '”');
        let exact =
            trimmed.chars().count() > 2 && trimmed.starts_with(quote) && trimmed.ends_with(quote);
        let bare =
            trimmed.trim_matches(|c: char| c.is_whitespace() || quote(c) || "'`‘’".contains(c));
        let words: Vec<Word> = bare
            .split_whitespace()
            .map(|word| {
                let chars = SearchText::new(word).chars;
                Word {
                    mask: chars.iter().fold(0, |mask, &c| mask | mask_bit(c)),
                    has_letter: chars.iter().any(|c| c.is_alphabetic()),
                    filler: FILLER
                        .iter()
                        .any(|filler| filler.chars().eq(chars.iter().copied())),
                    chars,
                }
            })
            .filter(|word| !word.chars.is_empty())
            .collect();
        if words.is_empty() {
            return None;
        }
        let joined = words
            .iter()
            .map(|word| word.chars.as_slice())
            .collect::<Vec<_>>()
            .join(&' ');
        let meaningful: Vec<usize> = words
            .iter()
            .filter(|word| !word.filler)
            .map(|word| word.chars.len())
            .collect();
        let length = if meaningful.is_empty() {
            joined.len()
        } else {
            meaningful.iter().sum::<usize>() + meaningful.len() - 1
        };
        Some(Self {
            short: length < KEYWORD_QUERY_MIN,
            words,
            joined,
            exact,
        })
    }
}

#[derive(Clone, Copy)]
struct Field<'a> {
    text: &'a SearchText,
    weight: f32,
    /// Only a whole word counts.
    whole_words: bool,
    /// Only a word start counts, without typos: a hidden term.
    keyword: bool,
    /// Where the row lives: helps a match, never makes it strong.
    context: bool,
    /// Four letters or more may match inside a word.
    mid_word: bool,
}

impl<'a> Field<'a> {
    fn new(text: &'a SearchText, weight: f32) -> Self {
        Self {
            text,
            weight,
            whole_words: false,
            keyword: false,
            context: false,
            mid_word: false,
        }
    }
}

/// How well a row answers the query.
#[derive(Clone, Debug)]
pub struct SearchMatch {
    pub score: f32,
    /// Roughly 0.3 (inside a word) to 1.5 (the whole name).
    pub quality: f32,
    /// Byte ranges of the name that matched.
    pub ranges: Vec<Range<usize>>,
    /// The quality its group ranks by.
    group_quality: f32,
    strong: bool,
    whole_words: bool,
    used: f32,
}

/// One edit apart: a substitution, a swap, or a letter more or less. Short
/// words may only swap.
fn one_edit(left: &[char], right: &[char], swap_only: bool) -> bool {
    let (a, b) = (left.len(), right.len());
    if (swap_only && a != b) || a.abs_diff(b) > 1 {
        return false;
    }
    let same = left.iter().zip(right).take_while(|(l, r)| l == r).count();
    if same == a && same == b {
        return !swap_only;
    }
    let swapped = a == b
        && a - same > 1
        && left[same] == right[same + 1]
        && left[same + 1] == right[same]
        && left[same + 2..] == right[same + 2..];
    if swap_only {
        return swapped;
    }
    match a.cmp(&b) {
        Ordering::Equal => swapped || left[same + 1..] == right[same + 1..],
        Ordering::Greater => left[same + 1..] == right[same..],
        Ordering::Less => left[same..] == right[same + 1..],
    }
}

type Hit = (f32, Vec<Range<usize>>);

fn typo_match(text: &SearchText, word: &[char]) -> Option<Hit> {
    let len = word.len();
    let short = len <= 4;
    for start in (0..text.len()).filter(|&i| text.starts[i]) {
        // The first letter is kept, unless it swaps with the second.
        let first = text.chars[start];
        let kept = first == word[0]
            || (len > 3 && first == word[1] && text.chars.get(start + 1) == Some(&word[0]));
        if !kept {
            continue;
        }
        let run = text.chars[start..]
            .iter()
            .take_while(|c| in_word(**c))
            .count();
        for (length, swap_only, allowed) in [
            (len, short, true),
            (len - 1, false, !short),
            (len + 1, false, true),
        ] {
            if allowed
                && length <= run
                && one_edit(word, &text.chars[start..start + length], swap_only)
            {
                return Some((TYPO, vec![start..start + length]));
            }
        }
    }
    None
}

/// "fixsid" is "Fix sid…": whole words and the start of the next one.
fn joined_match(text: &SearchText, word: &[char]) -> Option<Hit> {
    let first_start = text.starts.iter().position(|&s| s);
    for start in (0..text.len()).filter(|&i| text.starts[i] && text.chars[i] == word[0]) {
        let mut runs: Vec<Range<usize>> = Vec::new();
        let (mut at, mut typed) = (start, 0);
        while typed < word.len() && at < text.len() {
            let end = text.word_end(at);
            let rest = &word[typed..];
            if rest.len() <= end - at {
                if text.chars[at..at + rest.len()] == *rest && !runs.is_empty() {
                    runs.push(at..at + rest.len());
                    typed = word.len();
                }
                break;
            }
            if text.chars[at..end] != rest[..end - at] {
                break;
            }
            runs.push(at..end);
            typed += end - at;
            at = end;
            // "code's" reads as "codes" when what is left of the query is the "s".
            let rest = &word[typed..];
            let possessive = text.chars.get(at) == Some(&'\'')
                && at + 1 < text.len()
                && rest.len() <= text.word_end(at + 1) - (at + 1)
                && text.chars[at + 1..at + 1 + rest.len()] == *rest;
            if possessive {
                at += 1;
            } else {
                while at < text.len() && !text.starts[at] {
                    at += 1;
                }
            }
        }
        if typed < word.len() || runs.len() < 2 {
            continue;
        }
        let last = runs[runs.len() - 1].clone();
        let qualified = last.end == text.word_end(last.start)
            || last.len() >= 3
            || Some(start) == first_start
            || runs[..runs.len() - 1].iter().all(|run| run.len() >= 3);
        if qualified {
            return Some((JOINED_WORDS, runs));
        }
    }
    None
}

/// The best place one typed word has in a field.
fn match_word(field: &Field, word: &Word, typos: bool) -> Option<Hit> {
    let text = field.text;
    let len = word.chars.len();
    let typos = typos && !field.keyword && len >= 3 && word.has_letter;
    let missing = word.mask & !text.mask;
    if missing != 0 {
        // A typo explains one absent letter, never two.
        return (typos && missing.count_ones() == 1)
            .then(|| typo_match(text, &word.chars))
            .flatten();
    }
    let mut best: Option<Hit> = None;
    // ".ts" brings its own boundary.
    let own_boundary = !word.chars[0].is_alphanumeric();
    for at in 0..=text.len().saturating_sub(len) {
        if text.chars.get(at..at + len) != Some(word.chars.as_slice()) {
            continue;
        }
        let end = at + len;
        if text.starts[at] || own_boundary {
            if text.ends_word(end) {
                return Some((WHOLE_WORD, vec![at..end]));
            }
            let run = end
                + text.chars[end..]
                    .iter()
                    .take_while(|c| in_word(**c))
                    .count();
            let score = 0.7 + 0.2 * len as f32 / (run - at) as f32;
            if best.as_ref().is_none_or(|(best, _)| score > *best) {
                best = Some((score, vec![at..end]));
            }
        } else if field.mid_word && len >= 4 && best.is_none() {
            best = Some((MID_WORD, vec![at..end]));
        }
    }
    let weak = best.as_ref().is_none_or(|(score, _)| *score <= MID_WORD);
    if weak
        && len >= 2
        && let Some(joined) = joined_match(text, &word.chars)
    {
        return Some(joined);
    }
    if weak
        && typos
        && let Some(typo) = typo_match(text, &word.chars)
    {
        return Some(typo);
    }
    best
}

/// Where the words stand together as whole words, in order.
fn phrase_range(text: &SearchText, words: &[Word]) -> Option<Range<usize>> {
    let own_boundary = !words[0].chars[0].is_alphanumeric();
    'start: for start in 0..text.len() {
        if !text.starts[start] && !own_boundary {
            continue;
        }
        let mut at = start;
        for (index, word) in words.iter().enumerate() {
            if index > 0 {
                let spaces = text.chars[at..]
                    .iter()
                    .take_while(|c| c.is_whitespace())
                    .count();
                if spaces == 0 {
                    continue 'start;
                }
                at += spaces;
            }
            let end = at + word.chars.len();
            if text.chars.get(at..end) != Some(word.chars.as_slice()) {
                continue 'start;
            }
            at = end;
        }
        if text.ends_word(at) {
            return Some(start..at);
        }
    }
    None
}

struct FieldsMatch {
    quality: f32,
    whole_words: bool,
    strong: bool,
    /// Ranges in the first field, in its folded letters.
    name: Vec<Range<usize>>,
}

/// Every typed word must match some field. Quality is the mean of each word's
/// best weighted match, more when the name holds the whole query.
fn match_fields(query: &Query, fields: &[Field], typos: bool) -> Option<FieldsMatch> {
    if query.exact {
        let mut best = 0.0_f32;
        let mut range = None;
        for (index, field) in fields.iter().enumerate() {
            if let Some(found) = phrase_range(field.text, &query.words) {
                best = best.max(field.weight);
                if index == 0 {
                    range = Some(found);
                }
            }
        }
        if best == 0.0 {
            return None;
        }
        let whole_name = range
            .as_ref()
            .is_some_and(|range| *range == (0..fields[0].text.len()));
        let bonus = if whole_name {
            WHOLE_NAME - WHOLE_WORD
        } else if range.is_some() && query.words.len() > 1 {
            0.25
        } else {
            0.0
        };
        return Some(FieldsMatch {
            quality: best + bonus,
            whole_words: best >= WHOLE_WORD,
            strong: true,
            name: range.into_iter().collect(),
        });
    }

    let filler_optional = query.words.iter().any(|word| !word.filler);
    let (mut total, mut counted) = (0.0_f32, 0);
    let (mut strong, mut whole_words) = (true, true);
    let mut name: Vec<Range<usize>> = Vec::new();
    for word in &query.words {
        let mut best = 0.0_f32;
        let mut at_word_start = false;
        for (index, field) in fields.iter().enumerate() {
            let Some((score, ranges)) = match_word(field, word, typos) else {
                continue;
            };
            let least = if field.whole_words {
                WHOLE_WORD
            } else if field.keyword {
                0.7
            } else {
                0.0
            };
            if score < least {
                continue;
            }
            if index == 0 {
                name.extend(ranges);
            }
            at_word_start |= !field.context && score >= 0.7;
            best = best.max(score * field.weight);
        }
        if best == 0.0 {
            if filler_optional && word.filler {
                continue;
            }
            return None;
        }
        strong &= at_word_start;
        total += best;
        counted += 1;
        if word.filler {
            whole_words &= filler_optional;
        } else {
            whole_words &= word.chars.len() >= 3 && best >= WHOLE_WORD;
        }
    }
    if counted == 0 {
        return None;
    }
    let mut quality = total / counted as f32;
    if let Some(field) = fields.first() {
        let chars = &field.text.chars;
        if *chars == query.joined {
            quality += WHOLE_NAME - WHOLE_WORD;
        } else if query.words.len() > 1
            && chars.windows(query.joined.len()).any(|w| w == query.joined)
        {
            quality += 0.25;
        }
    }
    name.sort_by_key(|range| range.start);
    name.dedup_by(|next, last| {
        let overlaps = next.start <= last.end;
        if overlaps {
            last.end = last.end.max(next.end);
        }
        overlaps
    });
    Some(FieldsMatch {
        quality,
        whole_words,
        strong,
        name,
    })
}

fn byte_ranges(text: &SearchText, ranges: Vec<Range<usize>>) -> Vec<Range<usize>> {
    ranges.into_iter().map(|range| text.bytes(range)).collect()
}

/// A command, setting or project: `terms[0]` is the name it shows, the others
/// are hidden words that find it.
pub fn score_terms(query: &Query, terms: &[SearchText], typos: bool) -> Option<SearchMatch> {
    let fields: Vec<Field> = terms
        .iter()
        .enumerate()
        .map(|(index, text)| {
            let mut field = Field::new(text, 1.0);
            if index > 0 {
                field.weight = if query.short { 0.8 } else { 0.6 };
                field.whole_words = query.short;
                field.keyword = true;
            }
            field
        })
        .collect();
    let found = match_fields(query, &fields, typos)?;
    let group_quality = if found.name.is_empty() {
        found.quality.min(KEYWORD_QUALITY)
    } else {
        found.quality
    };
    Some(SearchMatch {
        score: found.quality,
        quality: found.quality,
        ranges: byte_ranges(&terms[0], found.name),
        group_quality,
        strong: found.strong,
        whole_words: found.whole_words,
        used: 0.0,
    })
}

/// A chat as the palette searches it.
#[derive(Clone, Debug, Default)]
pub struct ThreadSubject {
    pub title: SearchText,
    pub branch: SearchText,
    pub project: SearchText,
    pub activity_at: i64,
    pub pinned: bool,
}

pub fn score_thread(
    query: &Query,
    thread: &ThreadSubject,
    now_ms: i64,
    typos: bool,
) -> Option<SearchMatch> {
    let mut title = Field::new(&thread.title, 1.0);
    title.mid_word = true;
    let branch = Field::new(&thread.branch, 0.6);
    let mut project = Field::new(&thread.project, 0.25);
    project.context = true;
    let fields = [title, branch, project];
    let found = match_fields(query, &fields, typos)?;
    // A title that shows nothing needs one other field, with the project, to
    // explain the row: words spread over unrelated fields are a coincidence.
    if found.name.is_empty()
        && query.words.len() > 1
        && match_fields(query, &[branch, project], typos).is_none()
    {
        return None;
    }
    let age = (now_ms - thread.activity_at).max(0) as f64;
    let recency = (0.5_f64).powf(age / RECENCY_HALF_LIFE_MS) as f32;
    let used = 1.0 + recency + if thread.pinned { PINNED_BOOST } else { 0.0 };
    Some(SearchMatch {
        score: found.quality * used.min(USE_BOOST_LIMIT),
        quality: found.quality,
        ranges: byte_ranges(&thread.title, found.name),
        // A chat's whole title never lifts its group over a command of that name.
        group_quality: found.quality.min(WHOLE_NAME - 0.01),
        strong: found.strong,
        whole_words: found.whole_words,
        used,
    })
}

/// Whole words and prefixes share a class.
fn class(quality: f32) -> u8 {
    match quality {
        q if q >= WHOLE_NAME => 3,
        q if q >= 0.7 => 2,
        q if q >= 0.4 => 1,
        _ => 0,
    }
}

fn better_first(a: &SearchMatch, b: &SearchMatch) -> Ordering {
    class(b.quality)
        .cmp(&class(a.quality))
        .then(b.whole_words.cmp(&a.whole_words))
        .then(b.score.total_cmp(&a.score))
        .then(b.used.total_cmp(&a.used))
}

/// The rows of one group, best first, each with its place in the group.
pub type Ranked = Vec<(usize, SearchMatch)>;

/// Scores groups of rows, given as how many each has and how many to keep.
/// Typos count only when nothing matches strongly without them. Groups come in
/// the order of their best row, the given order breaking ties.
pub fn rank_groups(
    groups: &[(usize, usize)],
    score: impl Fn(usize, usize, bool) -> Option<SearchMatch>,
) -> Vec<(usize, Ranked)> {
    let rank = |typos: bool| {
        let mut strong = false;
        let mut found = Vec::new();
        for (group, &(count, limit)) in groups.iter().enumerate() {
            let mut rows: Ranked = (0..count)
                .filter_map(|row| score(group, row, typos).map(|found| (row, found)))
                .collect();
            let Some(best) = rows.iter().map(|(_, m)| class(m.group_quality)).max() else {
                continue;
            };
            strong |= rows.iter().any(|(_, m)| m.strong);
            rows.sort_by(|a, b| better_first(&a.1, &b.1));
            rows.truncate(limit);
            found.push((best, group, rows));
        }
        (strong, found)
    };
    let (strong, mut found) = rank(false);
    if !strong {
        found = rank(true).1;
    }
    found.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    found
        .into_iter()
        .map(|(_, group, rows)| (group, rows))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAY: i64 = 24 * 60 * 60 * 1000;
    const NOW: i64 = 1_000 * DAY;

    fn thread(title: &str, days_old: i64) -> ThreadSubject {
        ThreadSubject {
            title: SearchText::new(title),
            activity_at: NOW - days_old * DAY,
            ..Default::default()
        }
    }

    fn rank(query: &str, threads: &[ThreadSubject]) -> Vec<usize> {
        let Some(query) = Query::new(query) else {
            return Vec::new();
        };
        rank_groups(&[(threads.len(), usize::MAX)], |_, row, typos| {
            score_thread(&query, &threads[row], NOW, typos)
        })
        .into_iter()
        .flat_map(|(_, rows)| rows.into_iter().map(|(row, _)| row))
        .collect()
    }

    fn titles<'a>(query: &str, all: &[&'a str]) -> Vec<&'a str> {
        let threads: Vec<_> = all.iter().map(|title| thread(title, 30)).collect();
        rank(query, &threads).into_iter().map(|i| all[i]).collect()
    }

    fn ranges(query: &str, title: &str) -> Vec<Range<usize>> {
        score_thread(&Query::new(query).unwrap(), &thread(title, 0), NOW, false)
            .map(|found| found.ranges)
            .unwrap_or_default()
    }

    #[test]
    fn whole_words_beat_prefixes_which_beat_newer_hits_inside_words() {
        let threads = [
            thread("Fix oauth redirect", 0),
            thread("Authentication cleanup", 30),
            thread("Share auth across worktrees", 30),
        ];
        assert_eq!(rank("auth", &threads), [2, 1, 0]);
    }

    #[test]
    fn camel_case_paths_and_digits_start_words() {
        assert_eq!(ranges("search", "useThreadSearch hook"), [9..15]);
        assert_eq!(ranges("perf", "fix/sidebar-perf"), [12..16]);
        assert_eq!(ranges("12", "Upgrade to pnpm12"), [15..17]);
        assert_eq!(ranges("sch", "Fix JSONSchema parsing"), [8..11]);
        assert_eq!(ranges("ser", "Fix HTTPServer crash"), [8..11]);
        assert_eq!(ranges("api", "Add v2API client"), [6..9]);
        assert_eq!(ranges(".ts", "Rename index.ts"), [12..15]);
        assert_eq!(ranges("cafe", "Cafe\u{301} menu"), [0..6]);
        assert_eq!(ranges("resume", "Résumé parser"), [0..8]);
        // Short words never match inside one, nor a vowel sign's rest.
        assert!(titles("ci", &["Decision log"]).is_empty());
        assert!(titles("ताब", &["किताब सूची"]).is_empty());
    }

    #[test]
    fn recent_chats_and_pins_decide_between_equal_matches() {
        let threads = [
            thread("Goldbug epilogue", 20),
            thread("Goldbug processes", 1),
        ];
        assert_eq!(rank("goldbug", &threads), [1, 0]);
        let mut pinned = [thread("Goldbug one", 1), thread("Goldbug two", 1)];
        pinned[1].pinned = true;
        assert_eq!(rank("goldbug", &pinned), [1, 0]);
    }

    #[test]
    fn one_typo_is_forgiven_only_when_nothing_matches_without_it() {
        assert_eq!(
            titles("srv", &["Server restart", "Other"]),
            ["Server restart"]
        );
        assert_eq!(titles("sidb", &["Fix sidebar lag"]), ["Fix sidebar lag"]);
        assert_eq!(
            titles("githbu", &["GitHub API usage", "Other"]),
            ["GitHub API usage"]
        );
        assert_eq!(
            titles("macso", &["Fix macOS window", "Other"]),
            ["Fix macOS window"]
        );
        assert!(titles("ing", &["Nightly build fix"]).is_empty());
        assert!(titles("cron", &["Config cleanup"]).is_empty());
        assert_eq!(
            titles("cmd enter", &["Fix Cmd+Enter", "Open links external"]),
            ["Fix Cmd+Enter"]
        );
    }

    #[test]
    fn filler_apostrophes_and_joined_words() {
        assert_eq!(
            titles("fix the sidebar", &["Fix Sidebar Lag"]),
            ["Fix Sidebar Lag"]
        );
        assert!(titles("the", &["Fix sidebar lag"]).is_empty());
        assert_eq!(titles("don't", &["Don’t merge yet"]), ["Don’t merge yet"]);
        assert_eq!(titles("dont", &["Don’t merge yet"]), ["Don’t merge yet"]);
        assert_eq!(
            titles("vscodesettings", &["VS Code's settings"]),
            ["VS Code's settings"]
        );
        assert_eq!(ranges("fixsid", "Fix sidebar lag"), [0..3, 4..7]);
        assert!(titles("fsl", &["Fix sidebar lag"]).is_empty());
        let none = [
            "Projectless threads without Git",
            "Start a new conversation",
            "Design notes",
        ];
        for query in ["posthog", "cron", "stripe", "gpu", "fxsb", "lint", "deno"] {
            assert!(titles(query, &none).is_empty(), "{query}");
        }
    }

    #[test]
    fn quotes_ask_for_the_words_together() {
        let all = [
            "Fix sidebar lag",
            "Sidebar scroll lag",
            "Fix sidebar lagging",
            "Lag in the sidebar",
        ];
        assert_eq!(titles("sidebar lag", &all).len(), 4);
        assert_eq!(titles("\"sidebar lag\"", &all), ["Fix sidebar lag"]);
        assert_eq!(titles("“Sidebar  Lag”", &all), ["Fix sidebar lag"]);
        assert!(titles("\"sidebra lag\"", &all).is_empty());
        assert_eq!(titles("\"sidebar lag", &all).len(), 4);
    }

    #[test]
    fn words_spread_over_unrelated_fields_are_left_out() {
        let mut scattered = thread("Certificate update", 0);
        scattered.branch = SearchText::new("fix-picker");
        scattered.project = SearchText::new("lakebed");
        assert_eq!(
            rank("lakebed picker", std::slice::from_ref(&scattered)),
            [0]
        );
        assert!(rank("certificate speed", std::slice::from_ref(&scattered)).is_empty());
    }

    #[test]
    fn groups_come_by_their_best_row_then_in_the_given_order() {
        let groups: [&[&str]; 3] = [
            &["Open settings", "New thread"],
            &["Settings sync rewrite", "Thread settings", "Settings"],
            &["Settings app"],
        ];
        let query = Query::new("settings").unwrap();
        let ranked = rank_groups(&[(2, 1), (3, 1), (1, 1)], |group, row, typos| {
            score_terms(&query, &[SearchText::new(groups[group][row])], typos)
        });
        let names: Vec<_> = ranked
            .iter()
            .map(|(group, rows)| groups[*group][rows[0].0])
            .collect();
        assert_eq!(names, ["Settings", "Open settings", "Settings app"]);
    }

    #[test]
    fn hidden_terms_find_a_row_without_lifting_its_group() {
        let terms = [SearchText::new("Open pull requests"), SearchText::new("pr")];
        let found = score_terms(&Query::new("pr").unwrap(), &terms, false).unwrap();
        assert!(found.group_quality <= KEYWORD_QUALITY);
        let terms = [
            SearchText::new("Open Settings"),
            SearchText::new("preferences"),
        ];
        assert!(score_terms(&Query::new("pre").unwrap(), &terms, false).is_none());
        assert!(score_terms(&Query::new("pref").unwrap(), &terms, false).is_some());
    }

    #[test]
    fn five_thousand_chats_answer_a_key_press() {
        let threads: Vec<_> = (0..5000)
            .map(|i| {
                let mut thread = thread(
                    &format!("Fix the sidebar scroll position when a chat opens {i}"),
                    i % 90,
                );
                thread.branch = SearchText::new("perihelion/fix-sidebar-scroll");
                thread.project = SearchText::new("perihelion");
                thread
            })
            .collect();
        let started = std::time::Instant::now();
        assert!(!rank("sidebar scr", &threads).is_empty());
        // The worst case: nothing matches, so the typo pass runs too.
        assert!(rank("zebra", &threads).is_empty());
        // Far above what a release build takes, so a busy machine passes.
        assert!(started.elapsed() < std::time::Duration::from_secs(3));
    }
}
