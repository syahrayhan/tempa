//! What a reader sees of a Markdown message, for "Find in thread" to count in.

use std::panic::{AssertUnwindSafe, catch_unwind};

use markdown::mdast::Node;

use crate::markdown_depth::shallow;

/// The text of `source` without its marks, one line per block. Images and
/// formulas are drawn rather than read, so they are left out. A source the
/// parser can't handle is given as it is.
pub fn visible_markdown(source: &str) -> String {
    let source = shallow(source);
    let tree = catch_unwind(AssertUnwindSafe(|| {
        markdown::to_mdast(&source, &markdown::ParseOptions::gfm()).ok()
    }));
    let Ok(Some(tree)) = tree else {
        return source.into_owned();
    };
    let mut out = String::with_capacity(source.len());
    walk(&tree, &mut out);
    out
}

fn walk(node: &Node, out: &mut String) {
    match node {
        Node::Text(text) => out.push_str(&text.value),
        Node::InlineCode(code) => out.push_str(&code.value),
        Node::Code(code) => out.push_str(&code.value),
        Node::Break(_) => out.push('\n'),
        Node::Html(html) => push_html(&html.value, out),
        _ => {}
    }
    for child in node.children().into_iter().flatten() {
        walk(child, out);
    }
    match node {
        Node::TableCell(_) => out.push(' '),
        Node::Paragraph(_) | Node::Heading(_) | Node::Code(_) | Node::TableRow(_) => out.push('\n'),
        _ => {}
    }
}

/// The words raw HTML shows: a whole block of it, or one tag within a line.
fn push_html(mut html: &str, out: &mut String) {
    let mut words = String::new();
    while let Some(open) = html.find('<') {
        words.push_str(&html[..open]);
        html = &html[open..];
        // A comment and what a script or a style holds are never shown.
        let end = [
            ("<!--", "-->"),
            ("<script", "</script>"),
            ("<style", "</style>"),
        ]
        .into_iter()
        .find(|(start, _)| starts_with_ignoring_case(html, start))
        .map_or(">", |(_, end)| end);
        let Some(len) = (html.char_indices())
            .find(|&(at, _)| starts_with_ignoring_case(&html[at..], end))
            .map(|(at, _)| at + end.len())
        else {
            html = "";
            break;
        };
        // These part the words on either side.
        let tag = &html[1..len];
        let name = tag
            .trim_start_matches('/')
            .split(|c: char| !c.is_ascii_alphanumeric())
            .next()
            .unwrap_or_default();
        let parts = ["br", "div", "p", "li", "td", "th", "tr", "summary"];
        if parts.iter().any(|part| name.eq_ignore_ascii_case(part)) {
            words.push('\n');
        }
        html = &html[len..];
    }
    words.push_str(html);
    for (entity, shown) in [
        ("&lt;", "<"),
        ("&gt;", ">"),
        ("&quot;", "\""),
        ("&#39;", "'"),
        ("&nbsp;", " "),
        ("&amp;", "&"),
    ] {
        words = words.replace(entity, shown);
    }
    out.push_str(&words);
}

fn starts_with_ignoring_case(text: &str, start: &str) -> bool {
    (text.as_bytes().get(..start.len()))
        .is_some_and(|head| head.eq_ignore_ascii_case(start.as_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marks_and_addresses_are_not_part_of_what_a_reader_sees() {
        let seen = visible_markdown(
            "## A **bold** [link](https://example.com/bold)\n\n- `code`\n\n| a | b |\n|---|---|\n| c | d |",
        );
        assert_eq!(seen, "A bold link\ncode\na b \nc d \n");
    }

    #[test]
    fn raw_html_counts_the_words_it_draws() {
        for (source, matches) in [
            ("<div>fox</div>", 1),
            (
                "<details>\n<summary>fox</summary>\nfox and fox\n</details>",
                3,
            ),
            ("<details>\n<summary>fox</summary>\n\nfox\n\n</details>", 2),
            ("a <b>fo</b>x <!-- fox --> c", 1),
            ("<SCRIPT>fox</SCRIPT>\n\n<style>fox</style>", 0),
            ("<p>f &amp; fox</p>\n<img src=fox.png alt=fox>", 1),
            ("<ul><li>fo</li><li>x</li></ul>", 0),
            ("<div>ünd fox <unclosed", 1),
        ] {
            let found = perihelion_core::find_ranges(&visible_markdown(source), "fox");
            assert_eq!(found.len(), matches, "{source}");
        }
    }
}
