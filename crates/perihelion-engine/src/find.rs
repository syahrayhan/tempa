//! What a reader sees of a Markdown message, for "Find in thread" to count in.

use std::panic::{AssertUnwindSafe, catch_unwind};

use markdown::mdast::Node;

use crate::markdown_depth::shallow;

/// The text of `source` without its marks, one line per block. Images, raw HTML
/// and formulas are drawn rather than read, so they are left out. A source the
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
}
