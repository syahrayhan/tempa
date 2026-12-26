//! A reply as it is read out: its words without the Markdown around them.

use std::panic::{AssertUnwindSafe, catch_unwind};

use markdown::mdast::Node;

/// The parser and the tree it builds recurse once per level, and overflow the
/// stack of the thread they run on past a few thousand.
const MAX_NESTING: usize = 1000;
/// Parsing takes time with the square of the length for some inputs, so a
/// longer reply is read as plain text.
const MAX_PARSED: usize = 32 * 1024;

/// The text of `markdown` to read aloud, a line per block. Code blocks are
/// left out unless `code` asks for them. Not for the UI thread: a hostile
/// reply takes seconds.
pub fn speakable(markdown: &str, code: bool) -> String {
    if markdown.len() > MAX_PARSED || nests_too_deep(markdown) {
        return plain(markdown, code);
    }
    let options = markdown::ParseOptions::gfm();
    // The parser panics on a few inputs; then the source is read as it is.
    let tree = catch_unwind(AssertUnwindSafe(|| {
        markdown::to_mdast(markdown, &options).ok()
    }));
    let mut out = String::new();
    match tree {
        Ok(Some(tree)) => walk(tree, code, &mut out),
        _ => out.push_str(markdown),
    }
    out.trim().to_owned()
}

/// The words of `text`, each with where it starts.
fn words(text: &str) -> Vec<(usize, &str)> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(|word| (word.as_ptr() as usize - text.as_ptr() as usize, word))
        .collect()
}

/// Words of a passage looked for, enough to tell it from the rest.
const PASSAGE_WORDS: usize = 12;

/// The first place in `text` that agrees with the most words from the start of `passage`, with
/// how many, and with how many of them whole. A selection (`cut`) can start and end inside a
/// word, but whole words are the better place.
fn place_of(
    text: &[(usize, &str)],
    passage: &[(usize, &str)],
    cut: bool,
) -> Option<(usize, usize, usize)> {
    let last = passage.len().saturating_sub(1);
    let same = |ix: usize, said: &str, shown: &str| {
        said == shown
            || cut
                && match (ix == 0, ix == last) {
                    (true, true) => said.contains(shown),
                    (true, false) => said.ends_with(shown),
                    (false, true) => said.starts_with(shown),
                    (false, false) => false,
                }
    };
    let agreeing = |at: usize| {
        text[at..]
            .iter()
            .zip(passage.iter().take(PASSAGE_WORDS))
            .enumerate()
            .take_while(|(ix, (said, shown))| same(*ix, said.1, shown.1))
            .fold((0, 0), |(count, whole), (_, (said, shown))| {
                (count + 1, whole + usize::from(said.1 == shown.1))
            })
    };
    (0..text.len())
        .map(|at| (agreeing(at), std::cmp::Reverse(at)))
        .max()
        .filter(|((count, _), _)| *count > 0)
        .map(|((count, whole), at)| (at.0, count, whole))
}

/// Words that show that a passage is in the read text, and not only a word of it: skipped code
/// often has one that the prose has too.
const SURE_WORDS: usize = 3;

/// Where in the read `text` to go on from, in bytes: the start of `passage` as the screen shows
/// it, or with a `word` the first such word in that passage. None if the passage is not read.
// shortcut: of two same words in one paragraph the first is read; hit-test the text once the
// kit tells where a click landed.
pub fn spoken_offset(text: &str, passage: &str, word: Option<&str>) -> Option<usize> {
    let all = words(text);
    let shown = passage;
    let passage = words(shown);
    let (at, agreeing, whole) = place_of(&all, &passage, word.is_none())?;
    if agreeing < passage.len().min(SURE_WORDS) {
        return None;
    }
    // One or two words with a cut one agree with a lot, such as `ls -a` with "calls a".
    let line = |text: &str| text.split_whitespace().collect::<Vec<_>>().join(" ");
    if agreeing < SURE_WORDS && whole < agreeing && !line(text).contains(&line(shown)) {
        return None;
    }
    let word = word.and_then(|word| Some(words(word).first()?.1));
    all[at..]
        .iter()
        .take(passage.len())
        .find(|(_, other)| Some(*other) == word)
        .or(all.get(at))
        .map(|(start, _)| *start)
}

/// `markdown` without parsing it: its marks dropped, and its fenced code too
/// unless `code` asks for it.
fn plain(markdown: &str, code: bool) -> String {
    let mut fence: Option<(char, usize)> = None;
    let lines: Vec<&str> = markdown
        .lines()
        .filter(|line| {
            let line = line.trim_start();
            let mark = line.chars().next().filter(|c| matches!(c, '`' | '~'));
            let run = mark.map_or(0, |mark| line.chars().take_while(|c| *c == mark).count());
            let ends = match (mark, fence) {
                // With another backtick after them they are inline code.
                (Some(mark), None) if run >= 3 && !(mark == '`' && line[run..].contains('`')) => {
                    fence = Some((mark, run));
                    true
                }
                // Only a longer or equal run of the same mark closes it.
                (Some(mark), Some((open, length)))
                    if mark == open && run >= length && line[run..].trim().is_empty() =>
                {
                    fence = None;
                    true
                }
                _ => false,
            };
            !ends && (code || fence.is_none())
        })
        .collect();
    lines
        .join("\n")
        .replace(['>', '*', '_', '~', '[', ']', '<', '#', '`'], "")
        .trim()
        .to_owned()
}

/// Whether the parser could have to nest more than [`MAX_NESTING`] levels: the
/// quote and list markers in front of a line, or the openers in one paragraph.
/// Counting too many only costs the formatting.
fn nests_too_deep(markdown: &str) -> bool {
    let mut openers = 0;
    markdown.split(['\n', '\r']).any(|line| {
        let rest = line.trim_start_matches(|c: char| {
            c.is_whitespace()
                || c.is_ascii_digit()
                || matches!(c, '>' | '-' | '+' | '*' | '.' | ')')
        });
        let front = &line[..line.len() - rest.len()];
        let markers = front.matches(['>', '-', '+', '*', '.', ')']).count();
        // A list also nests by indentation, two spaces a level.
        let indent = front.chars().filter(|c| c.is_whitespace()).count() / 2;
        if rest.is_empty() {
            openers = 0;
        }
        openers += rest.matches(['*', '_', '~', '[', '<']).count();
        markers + indent > MAX_NESTING || openers > MAX_NESTING
    })
}

/// Walks and takes apart `tree` without recursion, its own drop included.
fn walk(tree: Node, code: bool, out: &mut String) {
    enum Step {
        Enter(Node),
        Gap(&'static str),
    }
    let mut steps = vec![Step::Enter(tree)];
    while let Some(step) = steps.pop() {
        let mut node = match step {
            Step::Enter(node) => node,
            Step::Gap(gap) => {
                if !out.is_empty() && !out.ends_with(char::is_whitespace) {
                    out.push_str(gap);
                }
                continue;
            }
        };
        match &node {
            Node::Text(text) => out.push_str(&text.value),
            Node::InlineCode(inline) => out.push_str(&inline.value),
            Node::InlineMath(math) => out.push_str(&math.value),
            Node::Image(image) => out.push_str(&image.alt),
            Node::Break(_) => out.push('\n'),
            Node::Code(block) if code => out.push_str(&block.value),
            Node::Code(_) | Node::Html(_) | Node::Math(_) | Node::Definition(_) => continue,
            _ => {}
        }
        match &node {
            Node::Paragraph(_) | Node::Heading(_) | Node::Code(_) | Node::TableRow(_) => {
                steps.push(Step::Gap("\n"));
            }
            Node::TableCell(_) => steps.push(Step::Gap(" ")),
            _ => {}
        }
        if let Some(children) = node.children_mut() {
            steps.extend(std::mem::take(children).into_iter().rev().map(Step::Enter));
        }
    }
}
