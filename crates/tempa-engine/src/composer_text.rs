//! What T3 Code's rich text composer does to plain Markdown: lists, quotes and
//! code blocks carry on over a new line, Tab nests them, and the text is styled
//! where it is written.

use std::ops::Range;

/// A change to the message: `range` becomes `text`, then `selection` is chosen.
#[derive(Debug, PartialEq, Eq)]
pub struct ComposerEdit {
    pub range: Range<usize>,
    pub text: String,
    pub selection: Range<usize>,
}

fn replace(range: Range<usize>, text: String) -> ComposerEdit {
    let cursor = range.start + text.len();
    ComposerEdit {
        range,
        text,
        selection: cursor..cursor,
    }
}

fn line_start(text: &str, at: usize) -> usize {
    text[..at].rfind('\n').map_or(0, |ix| ix + 1)
}

fn line_end(text: &str, at: usize) -> usize {
    text[at..].find('\n').map_or(text.len(), |ix| at + ix)
}

/// The run of backticks or tildes with which `line` opens a code block. As in
/// T3 Code, it starts the line, and a backtick after the backticks makes it
/// code within a line.
fn opening(line: &str) -> Option<&str> {
    let mark = line.chars().next().filter(|c| matches!(c, '`' | '~'))?;
    let info = line.trim_start_matches(mark);
    let run = &line[..line.len() - info.len()];
    (run.len() >= 3 && !(mark == '`' && info.contains('`'))).then_some(run)
}

/// Whether `line` closes the block that `fence` opened.
fn closes(line: &str, fence: &str) -> bool {
    let body = line.trim_end();
    body.len() >= fence.len() && body.chars().all(|c| fence.starts_with(c))
}

/// The fence still open after `line`, `open` being the one before it.
fn after_line<'a>(open: Option<&'a str>, line: &'a str) -> Option<&'a str> {
    match open {
        Some(fence) => (!closes(line, fence)).then_some(fence),
        None => opening(line),
    }
}

/// The fence of the block that the line starting at `start` is inside.
fn fenced(text: &str, start: usize) -> Option<&str> {
    text[..start].lines().fold(None, after_line)
}

/// Whether Enter at `cursor` stays in the message: in a code block, or on the
/// line that opens or closes one.
pub fn enter_stays_in_code(text: &str, cursor: usize) -> bool {
    let start = line_start(text, cursor);
    fenced(text, start).is_some() || opening(&text[start..line_end(text, cursor)]).is_some()
}

/// The list or quote mark a line starts with.
struct Mark<'a> {
    indent: &'a str,
    /// The line's length up to its words.
    len: usize,
    /// The mark of the line after it.
    next: String,
}

fn mark(line: &str) -> Option<Mark<'_>> {
    let body = line.trim_start_matches([' ', '\t']);
    let indent = &line[..line.len() - body.len()];
    let done = |len: usize, next: String| {
        Some(Mark {
            indent,
            len: indent.len() + len,
            next,
        })
    };
    if body.starts_with('>') {
        let quote = body.len() - body.trim_start_matches(['>', ' ']).len();
        return done(quote, body[..quote].to_owned());
    }
    if let Some(bullet) = ["- ", "* ", "+ "].iter().find(|m| body.starts_with(**m)) {
        let task = ["[ ] ", "[x] ", "[X] "]
            .iter()
            .any(|box_| body[bullet.len()..].starts_with(box_));
        return match task {
            true => done(bullet.len() + 4, format!("{bullet}[ ] ")),
            false => done(bullet.len(), (*bullet).to_owned()),
        };
    }
    let digits = body.len() - body.trim_start_matches(|c: char| c.is_ascii_digit()).len();
    let after = body[digits..]
        .get(..2)
        .filter(|a| matches!(*a, ". " | ") "))?;
    let number: u64 = body[..digits].parse().ok()?;
    done(digits + 2, format!("{}{after}", number.saturating_add(1)))
}

/// What a new line at `selection` does, or `None` for a plain line break.
pub fn new_line(text: &str, selection: Range<usize>) -> Option<ComposerEdit> {
    let cursor = selection.start;
    let start = line_start(text, cursor);
    let line = &text[start..line_end(text, cursor)];
    let indent = &line[..line.len() - line.trim_start_matches([' ', '\t']).len()];
    let indent = &indent[..indent.len().min(cursor - start)];
    let inside = fenced(text, start);
    if inside.is_some() || opening(line).is_some() {
        // Two blank lines at the end of a block leave it.
        if let Some(fence) = inside
            && selection.is_empty()
            && line.trim().is_empty()
            && start > 0
        {
            let before = line_start(text, start - 1);
            if text[before..start - 1].trim().is_empty() && fenced(text, before).is_some() {
                let end = line_end(text, cursor);
                if end == text.len() {
                    return Some(replace(before..end, format!("{fence}\n")));
                }
                // A block closed further down has more code to come.
                let next_end = line_end(text, end + 1);
                let next = &text[end + 1..next_end];
                if closes(next, fence) {
                    return Some(replace(before..next_end, format!("{next}\n")));
                }
            }
        }
        return Some(replace(selection, format!("\n{indent}")));
    }
    let found = mark(line)?;
    if cursor - start < found.len {
        return None;
    }
    if selection.is_empty() && line[found.len..].trim().is_empty() {
        // An empty item steps out one level, then out of the list.
        let end = start + line.len();
        let rest = &line[found.indent.len().min(2)..];
        return Some(match found.indent.is_empty() {
            true => replace(start..end, String::new()),
            false => replace(start..end, rest.to_owned()),
        });
    }
    Some(replace(
        selection,
        format!("\n{}{}", found.indent, found.next),
    ))
}

/// Tab and Shift+Tab: nests or unnests the chosen lines of a list, quote or
/// code block. `None` anywhere else.
pub fn indent(text: &str, selection: Range<usize>, out: bool) -> Option<ComposerEdit> {
    let start = line_start(text, selection.start);
    // A selection that ends where a line begins leaves that line alone.
    let last = match selection.end > selection.start && text[..selection.end].ends_with('\n') {
        true => selection.end - 1,
        false => selection.end,
    };
    let end = line_end(text, last);
    let code = fenced(text, start).is_some();
    let block = &text[start..end];
    if !code && !block.split('\n').any(|line| mark(line).is_some()) {
        return None;
    }
    // Where each line's change is, in the old text, and how much it adds.
    let mut changes: Vec<(usize, isize)> = Vec::new();
    let mut at = start;
    let lines: Vec<String> = block
        .split('\n')
        .map(|line| {
            let quote = !code && line.starts_with('>');
            let unit = if quote { "> " } else { "  " };
            let new = if !out {
                format!("{unit}{line}")
            } else if let Some(rest) = line.strip_prefix(unit).or_else(|| line.strip_prefix('\t')) {
                rest.to_owned()
            } else {
                let short = if quote { ">" } else { " " };
                line.strip_prefix(short).unwrap_or(line).to_owned()
            };
            changes.push((at, new.len() as isize - line.len() as isize));
            at += line.len() + 1;
            new
        })
        .collect();
    let moved = |offset: usize| {
        let mut by = 0isize;
        for (line, change) in &changes {
            if offset >= *line {
                // A removal never moves the cursor before its line.
                by += (*change).max(-((offset - *line) as isize));
            }
        }
        offset.saturating_add_signed(by)
    };
    let selection = moved(selection.start)..moved(selection.end);
    Some(ComposerEdit {
        range: start..end,
        text: lines.join("\n"),
        selection,
    })
}

/// How a stretch of the message is drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Style {
    /// The Markdown marks themselves, which stay readable but quiet.
    Mark,
    Heading,
    Quote,
    Code,
    Strong,
    Emphasis,
    Strike,
}

/// The stretches of `text` to style, in order and never overlapping.
pub fn styles(text: &str) -> Vec<(Range<usize>, Style)> {
    let mut found = Vec::new();
    let mut code = None;
    let mut at = 0;
    for line in text.split('\n') {
        let (start, end) = (at, at + line.len());
        at = end + 1;
        let open = after_line(code, line);
        if code.is_some() != open.is_some() {
            code = open;
            found.push((start..end, Style::Mark));
        } else if code.is_some() {
            found.push((start..end, Style::Code));
        } else {
            let hashes = line.len() - line.trim_start_matches('#').len();
            if (1..=6).contains(&hashes) && line[hashes..].starts_with(' ') {
                found.push((start..start + hashes, Style::Mark));
                found.push((start + hashes..end, Style::Heading));
            } else if line.trim() == "---" {
                found.push((start..end, Style::Mark));
            } else {
                let mark = mark(line);
                let quote = line.trim_start().starts_with('>');
                let from = mark.map_or(0, |mark| mark.len);
                if from > 0 {
                    found.push((start..start + from, Style::Mark));
                }
                if quote {
                    found.push((start + from..end, Style::Quote));
                } else {
                    inline(&line[from..], start + from, &mut found);
                }
            }
        }
    }
    found.retain(|(range, _)| !range.is_empty());
    found
}

/// `code`, **strong**, *emphasis* and ~~struck~~ words within one line.
fn inline(line: &str, offset: usize, found: &mut Vec<(Range<usize>, Style)>) {
    const MARKS: [(&str, Style); 6] = [
        ("`", Style::Code),
        ("**", Style::Strong),
        ("__", Style::Strong),
        ("~~", Style::Strike),
        ("*", Style::Emphasis),
        ("_", Style::Emphasis),
    ];
    let word = |c: Option<char>| c.is_some_and(char::is_alphanumeric);
    let mut at = 0;
    while at < line.len() {
        let rest = &line[at..];
        let next = rest.chars().next().map_or(1, char::len_utf8);
        let span = MARKS.iter().find_map(|(mark, style)| {
            let inside = rest.strip_prefix(mark)?;
            // An underscore inside a word is part of the word.
            if mark.starts_with('_') && word(line[..at].chars().next_back()) {
                return None;
            }
            let close = inside.find(mark)?;
            let words = &inside[..close];
            let tight =
                *style == Style::Code || (words.trim() == words && !words.starts_with(&mark[..1]));
            (close > 0 && tight).then_some((mark.len(), close, *style))
        });
        let Some((mark, len, style)) = span else {
            // A run of marks that opened nothing is plain text as a whole.
            let run = rest.len() - rest.trim_start_matches(['*', '_', '~', '`']).len();
            at += run.max(next);
            continue;
        };
        let open = offset + at;
        found.push((open..open + mark, Style::Mark));
        found.push((open + mark..open + mark + len, style));
        found.push((open + mark + len..open + 2 * mark + len, Style::Mark));
        at += 2 * mark + len;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The text with `|` where the cursor or the selection ends are.
    fn marked(with: &str) -> (String, Range<usize>) {
        let start = with.find('|').unwrap();
        let end = with.rfind('|').unwrap();
        (with.replace('|', ""), start..end - usize::from(end > start))
    }

    fn applied(text: &str, edit: ComposerEdit) -> String {
        let mut text = text.to_owned();
        text.replace_range(edit.range, &edit.text);
        let Range { start, end } = edit.selection;
        if end > start {
            text.insert(end, '|');
        }
        text.insert(start, '|');
        text
    }

    fn enter(with: &str) -> Option<String> {
        let (text, selection) = marked(with);
        new_line(&text, selection).map(|edit| applied(&text, edit))
    }

    fn tab(with: &str, out: bool) -> Option<String> {
        let (text, selection) = marked(with);
        indent(&text, selection, out).map(|edit| applied(&text, edit))
    }

    #[test]
    fn a_new_line_carries_on_lists_and_quotes() {
        assert_eq!(enter("- one|").as_deref(), Some("- one\n- |"));
        assert_eq!(enter("  * one| two").as_deref(), Some("  * one\n  * | two"));
        assert_eq!(enter("9. nine|").as_deref(), Some("9. nine\n10. |"));
        assert_eq!(enter("- [x] done|").as_deref(), Some("- [x] done\n- [ ] |"));
        assert_eq!(enter("> said|").as_deref(), Some("> said\n> |"));
        // An empty item steps out.
        assert_eq!(enter("- one\n- |").as_deref(), Some("- one\n|"));
        assert_eq!(enter("  - |").as_deref(), Some("- |"));
        assert_eq!(enter("> |").as_deref(), Some("|"));
        assert_eq!(enter("plain|"), None);
        assert_eq!(enter("|- one"), None);
        assert_eq!(enter("1.5 is|"), None);
    }

    #[test]
    fn code_keeps_its_indent_and_closes_after_two_blank_lines() {
        assert_eq!(enter("```rust|").as_deref(), Some("```rust\n|"));
        assert_eq!(enter("```\n  a|").as_deref(), Some("```\n  a\n  |"));
        assert_eq!(enter("```\n- a|").as_deref(), Some("```\n- a\n|"));
        assert_eq!(enter("```\na\n```|").as_deref(), Some("```\na\n```\n|"));
        assert_eq!(enter("```\na\n\n|").as_deref(), Some("```\na\n```\n|"));
        let (text, at) = marked("```\na\n```\nb|");
        assert!(!enter_stays_in_code(&text, at.start));
        assert!(enter_stays_in_code("```\né", 6));
    }

    #[test]
    fn inline_backticks_are_not_a_fence() {
        let text = "```npm test``` fails, why?";
        assert!(!enter_stays_in_code(text, text.len()));
        assert_eq!(enter("```npm test``` fails|"), None);
        // A line with words after the backticks closes nothing.
        assert!(enter_stays_in_code("```\n``` not yet", 13));
        assert!(!enter_stays_in_code("~~~\n```\n~~~\nout", 15));
        // Neither do they open a block further in, as in T3 Code.
        assert!(!enter_stays_in_code("- a\n  ```", 9));
    }

    #[test]
    fn only_the_end_of_a_block_is_left() {
        assert_eq!(
            enter("```\na\n\n|\nb\n```").as_deref(),
            Some("```\na\n\n\n|\nb\n```")
        );
        assert_eq!(enter("```\na\n\n|\n```").as_deref(), Some("```\na\n```\n|"));
        assert_eq!(
            enter("```\na\n\n|\n```\nmore").as_deref(),
            Some("```\na\n```\n|\nmore")
        );
        assert_eq!(enter("~~~\na\n\n|").as_deref(), Some("~~~\na\n~~~\n|"));
    }

    #[test]
    fn tab_nests_lists_quotes_and_code() {
        assert_eq!(tab("- a|", false).as_deref(), Some("  - a|"));
        assert_eq!(tab("  - a|", true).as_deref(), Some("- a|"));
        assert_eq!(tab("> a|", false).as_deref(), Some("> > a|"));
        assert_eq!(tab("> > a|", true).as_deref(), Some("> a|"));
        assert_eq!(
            tab("```\n|a\nb|", false).as_deref(),
            Some("```\n  |a\n  b|")
        );
        assert_eq!(tab("```\n  |a", true).as_deref(), Some("```\n|a"));
        assert_eq!(tab("- a|\n", true).as_deref(), Some("- a|\n"));
        assert_eq!(tab("plain|", false), None);
    }

    #[test]
    fn styles_cover_the_words_and_quiet_the_marks() {
        let text = "# Title\n- **é** and `a_b` or snake_case_name, 2 * 3 * 4\n```\n*x*\n```";
        let spans: Vec<(&str, Style)> = styles(text)
            .into_iter()
            .map(|(range, style)| (&text[range], style))
            .collect();
        use Style::*;
        assert_eq!(
            spans,
            [
                ("#", Mark),
                (" Title", Heading),
                ("- ", Mark),
                ("**", Mark),
                ("é", Strong),
                ("**", Mark),
                ("`", Mark),
                ("a_b", Code),
                ("`", Mark),
                ("```", Mark),
                ("*x*", Code),
                ("```", Mark),
            ]
        );
        assert!(styles("** not ** and `open").is_empty());
    }
}
