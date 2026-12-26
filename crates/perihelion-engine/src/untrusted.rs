//! Text a code host returns that goes into a prompt: it never ends the block it is quoted in.

/// `text` for between tags: the `<` of anything that reads as a closing tag is written out.
pub(crate) fn inside_tags(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for (at, c) in text.char_indices() {
        let mut after = text[at + c.len_utf8()..]
            .chars()
            .take_while(|c| !c.is_alphanumeric());
        if c == '<' && after.any(|c| c == '/') {
            out.push_str("&lt;");
        } else {
            out.push(c);
        }
    }
    out
}

/// `text` for a name or an address: one line, with no tag and no quote of its own.
pub(crate) fn one_line(text: &str) -> String {
    text.replace(['\r', '\n'], " ")
        .replace('<', "&lt;")
        .replace('"', "'")
}

/// Characters that change or hide what is around them.
pub(crate) fn unseen(c: char) -> bool {
    matches!(
        c,
        '\u{ad}'
            | '\u{61c}'
            | '\u{115f}'
            | '\u{1160}'
            | '\u{180e}'
            | '\u{200b}'
            | '\u{200e}'
            | '\u{200f}'
            | '\u{2028}'..='\u{202e}'
            | '\u{2060}'..='\u{2064}'
            | '\u{2066}'..='\u{206f}'
            | '\u{3164}'
            | '\u{feff}'
            | '\u{ffa0}'
            | '\u{fff9}'..='\u{fffb}'
            | '\u{e0000}'..='\u{e007f}'
    )
}

/// `text` from outside as a label: one line of at most `max` characters, with
/// nothing unseen and no control character.
pub(crate) fn label(text: &str, max: usize) -> String {
    let words: Vec<&str> = text.split_whitespace().collect();
    let line: String = words
        .join(" ")
        .chars()
        .filter(|&c| !c.is_control() && !unseen(c))
        .take(max)
        .collect();
    line.trim().to_owned()
}

/// A backtick fence longer than any in `text`, so `text` cannot end it.
pub(crate) fn fence(text: &str) -> String {
    let longest = text.split(|c| c != '`').map(str::len).max().unwrap_or(0);
    "`".repeat(longest.max(2) + 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_closing_tags_are_written_out_and_a_fence_outgrows_the_text() {
        assert_eq!(
            inside_tags("a < b / c <= d <br> </x> < /x> <\u{200b}/x>"),
            "a < b / c <= d <br> &lt;/x> &lt; /x> &lt;\u{200b}/x>"
        );
        assert_eq!(one_line("a\n\"<b>"), "a '&lt;b>");
        assert_eq!(label(" a\n\u{202e}b \u{0}\t c\u{2066}d ", 80), "a b  cd");
        assert_eq!(label("abc def", 4), "abc");
        assert_eq!(fence("no ticks"), "```");
        assert_eq!(fence("x\n```\ny ````` z"), "``````");
    }
}
