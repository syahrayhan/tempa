//! Keeps deeply nested Markdown away from the views.
//!
//! GPUI Kit converts, draws and drops a Markdown tree with one call per level,
//! on threads as small as 512 KB, so a few hundred levels abort the whole app.
//! The text comes from agents and other people.
//!
//! [`bound`] is a quick count that is never below the depth. Only a text over
//! the limit by it is built as the kit builds it and counted, by [`exact`].

use std::borrow::Cow;
use std::collections::HashMap;
use std::io::Cursor;
use std::panic::{AssertUnwindSafe, catch_unwind};

use html5ever::tendril::TendrilSink as _;
use html5ever::{ParseOpts, parse_document};
use markdown::ParseOptions;
use markdown::mdast::Node;
use markup5ever_rcdom::{NodeData, RcDom};

mod html5minify;

/// The deepest nesting a view is given: quotes, list items, footnotes,
/// emphasis, links, pairs of tags and HTML elements inside one another.
///
/// GitHub and T3 Code show 10 to 20 levels at most. In a release build a 512 KB
/// thread bears 110 levels of the costliest kinds (tables, emphasis) and the
/// main thread 280 and more. A debug build bears only about 20.
pub const MAX_DEPTH: usize = 48;

/// Over this bound a text is deep without a closer look, which would itself
/// take a parser, a minifier and HTML5's tree rules that deep.
const MAX_BOUND: usize = 1_000;
/// So is a longer text over the limit: one answer is to stay under 50 ms.
const MAX_PARSED: usize = 64 * 1024;

/// `text` as it is, or, when it nests deeper than [`MAX_DEPTH`], all of it as
/// one code block, to be read and copied.
pub fn shallow(text: &str) -> Cow<'_, str> {
    if !is_deep(text) {
        return Cow::Borrowed(text);
    }
    let (mut run, mut longest) = (0, 2);
    for byte in text.bytes() {
        run = if byte == b'`' { run + 1 } else { 0 };
        longest = longest.max(run);
    }
    let fence = "`".repeat(longest + 1);
    Cow::Owned(format!("{fence}\n{text}\n{fence}"))
}

/// Whether `text` may nest deeper than [`MAX_DEPTH`].
pub(crate) fn is_deep(text: &str) -> bool {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let bound = bound(text);
    bound > MAX_DEPTH && (bound > MAX_BOUND || text.len() > MAX_PARSED || exact(text) > MAX_DEPTH)
}

/// A count that is never below the depth, in one pass: the most block markers
/// of a line, the most emphasis of a stretch and the most tags of a stretch.
///
/// - A container that goes on takes two columns of space or a `>` on the line,
///   and a new one takes a marker.
/// - Emphasis, strong and strikethrough take two of `*`, `_` and `~` each, of
///   those that can open or close, and none crosses the end of its paragraph.
/// - Links do not nest, but for an address in one and in a formula in one,
///   which is read again: three.
/// - An element or a pair of tags takes a `<` before its name, written as it is
///   or as a character reference. An HTML block ends at a blank line at the
///   latest, but for those that start with `<!`, `<?` or a raw text tag.
fn bound(text: &str) -> usize {
    let (mut blocks, mut emphasis, mut tags) = (0, 0, 0);
    // Of the stretch: emphasis characters, tags, open brackets, and whether a
    // line that starts like a fence may be HTML or a definition's title.
    let (mut marks, mut angles, mut brackets, mut unsure) = (0, 0, 0_isize, false);
    // Something that goes on over blank lines and may hold such a line.
    let (mut html, mut math) = (false, false);
    let mut fence: Option<(u8, usize)> = None;
    // A code block could not be followed: none is left out from there on.
    let mut lost = false;
    // A lone carriage return ends a line too.
    let lines =
        (text.split('\n')).flat_map(|line| line.strip_suffix('\r').unwrap_or(line).split('\r'));
    for line in lines {
        if let Some((mark, length)) = fence {
            if closes(line, mark, length) {
                fence = None;
            }
            continue;
        }
        if line.trim_start_matches([' ', '\t']).is_empty() {
            (marks, brackets, unsure) = (0, 0, false);
            if !html {
                angles = 0;
            }
            continue;
        }
        // A footnote's label can hold anything, and containers follow it.
        let footnote = line.as_bytes().windows(2).any(|pair| pair == b"[^");
        let (level, content) = leading(line, footnote);
        blocks = blocks.max(level);
        // Only a block at the top level is surely one, and surely ends where it
        // seems to: its lines count for nothing.
        if let Some(found) = opening(line)
            && !(lost || html || math || unsure || brackets != 0)
        {
            (fence, marks) = (Some(found), 0);
            continue;
        }
        let fenced = |text: &str| text.starts_with("```") || text.starts_with("~~~");
        lost |= fenced(content) || (footnote && (line.contains("```") || line.contains("~~~")));
        let heading = is_heading(line);
        if heading || starts_item(line) || is_empty_quote(line) {
            marks = 0;
        }
        let bytes = line.as_bytes();
        for (at, &byte) in bytes.iter().enumerate() {
            let space = |at| matches!(bytes.get(at), None | Some(b' ' | b'\t'));
            match byte {
                // With space on both sides it neither opens nor closes.
                b'*' | b'_' | b'~' if (at == 0 || space(at - 1)) && space(at + 1) => {}
                b'*' | b'~' => marks += 1,
                // Inside a word it neither opens nor closes.
                b'_' if !(at > 0
                    && bytes[at - 1].is_ascii_alphanumeric()
                    && bytes.get(at + 1).is_some_and(u8::is_ascii_alphanumeric)) =>
                {
                    marks += 1;
                }
                b'[' => brackets += 1,
                b']' => {
                    brackets -= 1;
                    unsure |= bytes.get(at + 1) == Some(&b':');
                }
                b'<' => {
                    unsure = true;
                    angles += tag(&bytes[at + 1..]);
                    html |= keeps_blank_lines(&bytes[at + 1..]);
                }
                b'&' if is_less_than(&bytes[at + 1..]) => angles += 2,
                b'$' => math |= bytes.get(at + 1) == Some(&b'$'),
                _ => {}
            }
        }
        emphasis = emphasis.max(marks / 2 + 3);
        tags = tags.max(angles);
        if heading {
            marks = 0;
        }
    }
    blocks + emphasis + tags
}

/// The length of the list marker `bytes` start with.
fn marker(bytes: &[u8]) -> Option<usize> {
    let ends = |at: usize| matches!(bytes.get(at), None | Some(b' ' | b'\t'));
    match bytes.first()? {
        b'-' | b'*' | b'+' => ends(1).then_some(1),
        b'0'..=b'9' => {
            let digits = (bytes.iter().take(10))
                .take_while(|b| b.is_ascii_digit())
                .count();
            (digits <= 9 && matches!(bytes.get(digits), Some(b'.' | b')')) && ends(digits + 1))
                .then_some(digits + 1)
        }
        _ => None,
    }
}

/// How many containers a line can be in, and the line without the spaces,
/// quote and list markers it starts with.
fn leading(line: &str, footnote: bool) -> (usize, &str) {
    let bytes = line.as_bytes();
    let (mut at, mut columns, mut quotes, mut items) = (0, 0, 0, 0);
    while let Some(&byte) = bytes.get(at) {
        match byte {
            b' ' => columns += 1,
            b'\t' => columns += 4,
            b'>' => quotes += 1,
            _ => {
                let Some(length) = marker(&bytes[at..]) else {
                    break;
                };
                (at, items) = (at + length, items + 1);
                continue;
            }
        }
        at += 1;
    }
    if footnote {
        (columns, quotes, items) = (0, 0, line.matches("[^").count());
        for (ix, &byte) in bytes.iter().enumerate() {
            match byte {
                b' ' => columns += 1,
                b'\t' => columns += 4,
                b'>' => quotes += 1,
                _ => items += usize::from(marker(&bytes[ix..]).is_some()),
            }
        }
    }
    (columns / 2 + quotes + items, &line[at..])
}

/// `line` without up to three spaces: more make it code or a continuation.
fn unindented(line: &str) -> Option<&str> {
    let rest = line.trim_start_matches(' ');
    (line.len() - rest.len() <= 3 && !rest.starts_with('\t')).then_some(rest)
}

/// The fence a code block at the top level opens with.
fn opening(line: &str) -> Option<(u8, usize)> {
    let mark = *line.as_bytes().first()?;
    let length = line.bytes().take_while(|&b| b == mark).count();
    let opens = match mark {
        b'`' => !line[length..].contains('`'),
        b'~' => true,
        _ => false,
    };
    (opens && length >= 3).then_some((mark, length))
}

fn closes(line: &str, mark: u8, length: usize) -> bool {
    let Some(rest) = unindented(line) else {
        return false;
    };
    let rest = rest.trim_end_matches([' ', '\t']);
    rest.len() >= length && rest.bytes().all(|b| b == mark)
}

/// An ATX heading ends the paragraph before it.
fn is_heading(line: &str) -> bool {
    unindented(line).is_some_and(|rest| {
        let after = rest.trim_start_matches('#');
        (1..=6).contains(&(rest.len() - after.len()))
            && (after.is_empty() || after.starts_with([' ', '\t']))
    })
}

/// So does a list item with text, when it is a bullet or numbered 1.
fn starts_item(line: &str) -> bool {
    unindented(line).is_some_and(|rest| {
        let number = rest.starts_with("1.") || rest.starts_with("1)");
        let bullet = rest.starts_with(['-', '*', '+']);
        (number || bullet)
            && (marker(rest.as_bytes()))
                .is_some_and(|length| !rest[length..].trim_matches([' ', '\t']).is_empty())
    })
}

/// And a quote marker with nothing behind it.
fn is_empty_quote(line: &str) -> bool {
    unindented(line).is_some_and(|rest| {
        rest.starts_with('>')
            && rest
                .trim_end_matches([' ', '\t'])
                .split("> ")
                .all(|p| p.is_empty() || p.bytes().all(|b| b == b'>'))
    })
}

/// What the tag that `rest`, which follows a `<`, starts counts.
fn tag(rest: &[u8]) -> usize {
    match rest {
        // `<table><td>` makes four elements.
        [b't' | b'T', ..] => 2,
        // Its name may be written as a reference.
        [b'&', ..] => 2,
        [letter, ..] if letter.is_ascii_alphabetic() => 1,
        // These two make an element although they close one.
        [b'/', b'p' | b'P', ..] | [b'/', b'b' | b'B', b'r' | b'R', ..] => 1,
        _ => 0,
    }
}

/// Whether the HTML block that `rest`, which follows a `<`, may start goes on
/// over blank lines.
fn keeps_blank_lines(rest: &[u8]) -> bool {
    matches!(rest, [b'!' | b'?', ..])
        || ["pre", "script", "style", "textarea"].iter().any(|name| {
            (rest.get(..name.len()))
                .is_some_and(|start| start.eq_ignore_ascii_case(name.as_bytes()))
        })
}

/// Whether `rest`, which follows a `&`, may stand for `<`. The minifier writes
/// some attribute values as they are read, so a tag written so becomes one.
fn is_less_than(rest: &[u8]) -> bool {
    let Some(number) = rest.strip_prefix(b"#") else {
        return [&b"lt"[..], b"LT", b"nvlt"]
            .iter()
            .any(|name| rest.starts_with(name));
    };
    let (number, code): (_, &[u8]) = match number.strip_prefix(b"x") {
        Some(hex) => (hex, b"3c"),
        None => match number.strip_prefix(b"X") {
            Some(hex) => (hex, b"3c"),
            None => (number, b"60"),
        },
    };
    let zeros = number.iter().take_while(|&&b| b == b'0').count();
    (number[zeros..].get(..2)).is_some_and(|digits| digits.eq_ignore_ascii_case(code))
}

/// The kit's parse options; `math` is off where it parses a formula nobody
/// claims again, as prose.
fn parse(source: &str, math: bool) -> Option<Node> {
    let mut options = ParseOptions::gfm();
    options.constructs.math_text = math;
    options.constructs.math_flow = math;
    // The parser panics on some texts; the kit then shows them as plain text.
    catch_unwind(AssertUnwindSafe(|| {
        markdown::to_mdast(source, &options).ok()
    }))
    .ok()
    .flatten()
}

/// How deep the kit's calls go over what it builds of `text`. Nothing here
/// recurses deeper than [`MAX_DEPTH`].
fn exact(text: &str) -> usize {
    let Some(root) = parse(text, true) else {
        return 0;
    };
    let mut deepest = 0;
    // Each node, the depth around it and whether it is among blocks.
    let mut nodes = vec![(root, 0, false)];
    while let Some((mut node, mut depth, flow)) = nodes.pop() {
        match &node {
            Node::Blockquote(_)
            | Node::ListItem(_)
            | Node::FootnoteDefinition(_)
            | Node::Emphasis(_)
            | Node::Strong(_)
            | Node::Delete(_)
            | Node::Link(_)
            | Node::LinkReference(_) => depth += 1,
            Node::Html(html) => {
                let elements = html_depth(&html.value);
                // Between words it is a single tag, which its pair counts.
                depth += if flow {
                    elements
                } else {
                    elements.saturating_sub(1)
                };
            }
            Node::InlineMath(_) => {
                let prose = (node.position())
                    .and_then(|at| text.get(at.start.offset..at.end.offset))
                    .and_then(|source| parse(source, false));
                if let Some(Node::Root(mut root)) = prose
                    && let [Node::Paragraph(paragraph)] = root.children.as_mut_slice()
                {
                    let children = std::mem::take(&mut paragraph.children);
                    let around = depth + pairs(&children);
                    nodes.extend(children.into_iter().map(|child| (child, around, false)));
                }
            }
            _ => {}
        }
        deepest = deepest.max(depth);
        let flow = matches!(
            node,
            Node::Root(_) | Node::Blockquote(_) | Node::ListItem(_) | Node::FootnoteDefinition(_)
        );
        // Taken out, so dropping the node does not recurse.
        if let Some(children) = node.children_mut() {
            let children = std::mem::take(children);
            let around = depth + if flow { 0 } else { pairs(&children) };
            nodes.extend(children.into_iter().map(|child| (child, around, flow)));
        }
    }
    deepest
}

/// How many of the inline tags among `siblings` the kit can put inside one
/// another: it pairs each name on its own.
fn pairs(siblings: &[Node]) -> usize {
    // For each name: how deep the pairs are inside each open tag, and at most.
    let mut names: HashMap<String, (Vec<usize>, usize)> = HashMap::new();
    for node in siblings {
        let Node::Html(html) = node else {
            continue;
        };
        let Some(inner) = (html.value.trim().strip_prefix('<'))
            .and_then(|rest| rest.strip_suffix('>'))
            .filter(|inner| !inner.ends_with('/'))
        else {
            continue;
        };
        let (closing, rest) = match inner.strip_prefix('/') {
            Some(rest) => (true, rest),
            None => (false, inner),
        };
        let name: String = (rest.chars())
            .take_while(char::is_ascii_alphanumeric)
            .map(|c| c.to_ascii_lowercase())
            .collect();
        if name.is_empty() {
            continue;
        }
        let (open, most) = names.entry(name).or_default();
        if !closing {
            open.push(0);
        } else if let Some(inside) = open.pop() {
            *most = (*most).max(inside + 1);
            if let Some(outer) = open.last_mut() {
                *outer = (*outer).max(inside + 1);
            }
        }
    }
    names.values().map(|(_, most)| most).sum()
}

/// How deep the elements of an HTML block are, as the kit reads it: before and
/// after its minifier, which can make the tree deeper.
fn html_depth(source: &str) -> usize {
    let first = elements(source.as_bytes());
    // The minifier recurses over the first tree, so it must not be deep.
    if first > MAX_DEPTH {
        return first;
    }
    let mut cleaned = Cursor::new(Vec::new());
    let mut minifier = html5minify::Minifier::new(&mut cleaned);
    minifier.omit_doctype(true);
    let again = match minifier.minify(&mut Cursor::new(source)) {
        Ok(()) => elements(&cleaned.into_inner()),
        Err(_) => 0,
    };
    first.max(again)
}

/// The deepest element of the document, but for the three it always has.
fn elements(source: &[u8]) -> usize {
    let parsed = parse_document(RcDom::default(), ParseOpts::default())
        .from_utf8()
        .read_from(&mut Cursor::new(source));
    let Ok(dom) = parsed else {
        return 0;
    };
    let mut deepest = 0;
    let mut nodes = vec![(dom.document.clone(), 0)];
    while let Some((node, mut depth)) = nodes.pop() {
        if let NodeData::Element { name, .. } = &node.data
            && !matches!(&*name.local, "html" | "head" | "body")
        {
            depth += 1;
        }
        deepest = deepest.max(depth);
        nodes.extend(
            node.children
                .borrow()
                .iter()
                .map(|child| (child.clone(), depth)),
        );
    }
    deepest
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each kind of nesting, `levels` deep.
    fn deep(levels: usize) -> Vec<(&'static str, String)> {
        let many = |part: &str| part.repeat(levels);
        let third = |part: &str| part.repeat(levels / 3);
        let quoted =
            |before: &str, levels: usize| format!("{before}> ~~~\n{}x", "> ".repeat(levels));
        vec![
            ("quotes", many("> ") + "x"),
            ("bullets", many("- ") + "x"),
            ("numbers", many("1. ") + "x"),
            ("stars", many("*a ") + &many("a* ")),
            ("strong", many("**a ") + &many("a** ")),
            ("underscores", many("_a ") + &many("a_ ")),
            ("tildes", many("~~a ") + &many("a~~ ")),
            ("divs", many("<div>") + "x" + &many("</div>")),
            ("list tags", many("<ul><li>") + "x"),
            (
                "bold tags",
                "a ".to_owned() + &many("<b>") + "x" + &many("</b>"),
            ),
            (
                "quote tags",
                "a ".to_owned() + &many("<q>") + "x" + &many("</q>"),
            ),
            ("footnotes", many("[^a]: ") + "x"),
            (
                "quoted lists and stars",
                third("> - ") + &third("*a ") + &third("a* "),
            ),
            (
                "quoted divs",
                "> ".repeat(levels / 2) + &"<div>".repeat(levels / 2),
            ),
            (
                "stars across tags",
                third("*a ") + &third("<b>b ") + &third("_c ") + &third("c_ b</b> a* "),
            ),
            ("fence in a list", quoted("- ", levels)),
            ("fence in a numbered list", quoted("10. ", levels)),
            ("fence in a footnote", quoted("[^a]: ", levels)),
            ("fence behind a tab", quoted("\t", levels)),
            ("names with a colon", "<div>".to_owned() + &many("<br:x>")),
            (
                "closers with a colon",
                "<div>".to_owned() + &many("<div>a</div:x>"),
            ),
            (
                "hidden closers",
                "<div>".to_owned() + &many("<div>a<?x </div>"),
            ),
            (
                "declared closers",
                "<div>".to_owned() + &many("<div>a<!x </div>"),
            ),
            (
                "bogus closers",
                "<div>".to_owned() + &many("<div>a</ </div>"),
            ),
            ("cells in svg", "<div><svg>".to_owned() + &many("<td>")),
            (
                "tags with a hyphen",
                "a ".to_owned() + &many("<b-x>") + "x" + &many("</b-x>"),
            ),
            ("escaped labels", many("[^a\\]b]: ") + "x"),
            // The minifier writes the value without quotes.
            (
                "tags in an attribute",
                format!("<div x={}>a</div>", many("&lt;div&gt;")),
            ),
            (
                "tags in an inline attribute",
                format!("a <a href=\"{}\">b</a>", many("&#x3c;b&#62;")),
            ),
        ]
    }

    #[test]
    fn deep_texts_become_one_code_block_on_a_small_stack() {
        let worker = std::thread::Builder::new()
            .stack_size(512 * 1024)
            .spawn(|| {
                // The smaller size is counted exactly, the larger by the bound.
                for levels in [200, 10_000] {
                    for (kind, text) in deep(levels) {
                        let shown = shallow(&text);
                        let Cow::Owned(shown) = shown else {
                            panic!("{kind} passed at {levels}");
                        };
                        assert_eq!(shown, format!("```\n{text}\n```"), "{kind}");
                        assert!(matches!(
                            parse(&shown, true).unwrap().children().map(Vec::as_slice),
                            Some([Node::Code(code)]) if code.value == text
                        ));
                    }
                }
                // Lists nested by indentation.
                let lists: String = (0..200).map(|i| "  ".repeat(i) + "- x\n").collect();
                assert!(is_deep(&lists));
            });
        worker.unwrap().join().unwrap();
    }

    #[test]
    fn links_in_a_formula_in_a_link_are_counted() {
        let text = "[$[www.]()$]()";
        assert_eq!((bound(text), exact(text)), (3, 3));
    }

    #[test]
    fn the_fence_is_longer_than_any_run_inside() {
        let text = format!("a `````\n{}", "> ".repeat(100));
        assert_eq!(shallow(&text), format!("``````\n{text}\n``````"));
    }

    #[test]
    fn only_a_sure_code_block_is_left_out_of_the_bound() {
        let deep = "> ".repeat(100) + "x";
        for before in [
            "    ```",
            "text\n    ```",
            "<!--\n\n```\n-->",
            "<div>\n```\n",
            "$$\n```\n$$",
            "[a]: u \"\n```\n\"",
            "[a\n```\n]: u",
            "- a\n  ```\n",
            "> ```\n",
            " ```\n      ```\n```",
            "  ```\nb\n  ```",
            "```a`b",
        ] {
            let text = format!("{before}\n{deep}");
            assert!(bound(&text) > 100, "{before:?}");
        }
        assert!(bound(&format!("```\n{deep}\n```")) < MAX_DEPTH);
        // These are code too, which the exact count sees.
        for text in [
            format!("- a\n\n  ```sh\n  {deep}\n  ```"),
            format!("> ~~~\n> {deep}\n> ~~~"),
        ] {
            assert!(!is_deep(&text), "{text}");
        }
    }

    #[test]
    fn ordinary_texts_stay_as_they_are() {
        let readme = include_str!("../../../README.md");
        let changelog = include_str!("../../../CHANGELOG.md");
        let nested: String = (0..8).map(|i| "  ".repeat(i) + "- **a** _b_\n").collect();
        let pointers = "Take *ptr and _name, then 2 * 3 and Vec<T> or a_b_c. ".repeat(300);
        let table = "| a | **b** |\n|---|---|\n".to_owned()
            + &"| `x` | **y** [z](https://a.example/b_c) |\n".repeat(100);
        let details = "<details>\n<summary>A</summary>\n<details>\n<summary>B</summary>\n\
                       <ul>\n<li>a\n<li>b\n</ul>\n</details>\n</details>\n";
        let mut texts = vec![
            readme.to_owned(),
            changelog.to_owned(),
            nested,
            pointers,
            table,
            details.to_owned(),
        ];
        for line in [
            "- **see [the docs](https://a.example/x)** and **`use`** it\n",
            "- **a -> b** x\n",
            "- **see https://e.co/a** x\n",
            "- **costs $5** x\n",
            "- **`$HOME`** x\n",
            "- **1) a** x\n",
            "- **wrapped\n  bold** text\n",
            "- <a href=\"https://e.co\">x</a> y\n",
            "- a\n  - **b**\n    - **c**\n      - **d**\n",
            "- <kbd>a</kbd> + <kbd>b</kbd>\n",
        ] {
            texts.push(line.repeat(200));
        }
        texts.push((1..=200).map(|n| format!("{}. **a** b\n", n + 1)).collect());
        texts.push(
            "| a | b |\n|---|---|\n".to_owned()
                + &"| **c** | <a href=\"https://e.co\">d</a> |\n".repeat(200),
        );
        texts.push(format!(
            "<table>\n<tr>{}</tr>\n</table>",
            "<td><a href=\"u\"><img src=\"s\"></a></td>".repeat(60)
        ));
        texts.push(format!("<svg>\n{}</svg>", "<path d=\"M0\"/>\n".repeat(100)));
        for text in &texts {
            assert!(
                matches!(shallow(text), Cow::Borrowed(_)),
                "{}",
                &text[..text.len().min(200)]
            );
        }
    }

    #[test]
    fn the_bound_is_never_below_the_exact_depth() {
        const PARTS: &[&str] = &[
            "> ", "- ", "1. ", "*a ", "a* ", "**a ", "a** ", "_a ", "a_ ", "~~a ", "a~~ ", "*",
            "_", "**", "~", "a", " ", " ", "\n", "  ", "`", "[", "]", "(u)", ".", "\\", "é",
            "\u{301}", "。", "<b>", "</b>", "\n\n", "```", "$", "(", ")", "@", "www.", "://", "|",
            "<a x=\"", "\">", "![", "~~~", "<div>", "</div>", "<br:x>", "<svg>", "<td>", "<?",
            "<!--", "-->", "$$", "[^a]: ", "# ", "\t", "\r", "&lt;", "&#62;", "<li>", "<dd>",
            "</p>", "<table>", "href=", "\"", "'", ">",
        ];
        const PAIRS: &[(&str, &str)] = &[
            ("*a ", " a*"),
            ("**a ", " a**"),
            ("_a ", " a_"),
            ("~~a ", " a~~"),
            ("***a ", " a***"),
            ("*a [b](u) ", " [b](u) a*"),
            ("$*a ", " a*$"),
            ("<b>", "</b>"),
            ("<li><dd>", "</dd>"),
            ("[", "](u)"),
        ];
        let mut seed = 0x9e37_79b9_7f4a_7c15_u64;
        let mut next = move |below: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % below as u64) as usize
        };
        let mut over = 0;
        for round in 0..2_000 {
            // A few of the parts at a time, so they pile up.
            let few: Vec<&str> = (0..2 + next(6)).map(|_| PARTS[next(PARTS.len())]).collect();
            let pairs: Vec<_> = (0..1 + next(3)).map(|_| PAIRS[next(PAIRS.len())]).collect();
            let noise = 2 + next(60);
            let mut text = String::new();
            let mut closers = Vec::new();
            for _ in 0..next(150) {
                // Every other text is mostly pairs inside one another.
                if round % 2 == 0 && next(noise) > 0 {
                    let (open, close) = pairs[next(pairs.len())];
                    text += open;
                    closers.push(close);
                } else {
                    text += few[next(few.len())];
                }
            }
            text += "a";
            for close in closers.iter().rev() {
                if next(noise * 2) == 0 {
                    text += few[next(few.len())];
                }
                text += close;
            }
            let (bound, exact) = (bound(&text), exact(&text));
            assert!(bound >= exact, "{bound} < {exact}: {text:?}");
            over += usize::from(exact > MAX_DEPTH);
        }
        assert!(over > 20, "only {over} texts were deep");
    }

    #[test]
    #[cfg_attr(debug_assertions, ignore = "times the release build")]
    fn the_bound_of_a_megabyte_takes_under_ten_milliseconds() {
        let changelog = include_str!("../../../CHANGELOG.md");
        let text = changelog.repeat(1_000_000 / changelog.len() + 1);
        for text in [
            &text,
            &"*a ".repeat(350_000),
            &"- **a** `b` <c>\n".repeat(65_000),
            &"<".repeat(1_000_000),
            &"\n".repeat(1_000_000),
        ] {
            let started = std::time::Instant::now();
            let _ = std::hint::black_box(bound(std::hint::black_box(text)));
            let took = started.elapsed();
            println!("{} bytes in {took:?}", text.len());
            assert!(took < std::time::Duration::from_millis(10), "{took:?}");
        }
    }
}
