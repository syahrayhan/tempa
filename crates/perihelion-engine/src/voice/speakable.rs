//! A reply as it is read out: its words without the Markdown around them.

use std::panic::{AssertUnwindSafe, catch_unwind};

use markdown::mdast::Node;

/// The text of `markdown` to read aloud, a line per block. Code blocks are
/// left out unless `code` asks for them.
pub fn speakable(markdown: &str, code: bool) -> String {
    let options = markdown::ParseOptions::gfm();
    // The parser panics on a few inputs; then the source is read as it is.
    let tree = catch_unwind(AssertUnwindSafe(|| {
        markdown::to_mdast(markdown, &options).ok()
    }));
    let mut out = String::new();
    match tree {
        Ok(Some(tree)) => walk(&tree, code, &mut out),
        _ => out.push_str(markdown),
    }
    out.trim().to_owned()
}

fn walk(node: &Node, code: bool, out: &mut String) {
    match node {
        Node::Text(text) => out.push_str(&text.value),
        Node::InlineCode(inline) => out.push_str(&inline.value),
        Node::InlineMath(math) => out.push_str(&math.value),
        Node::Image(image) => out.push_str(&image.alt),
        Node::Break(_) => out.push('\n'),
        Node::Code(block) if code => out.push_str(&block.value),
        Node::Code(_) | Node::Html(_) | Node::Math(_) | Node::Definition(_) => return,
        _ => {
            for child in node.children().into_iter().flatten() {
                walk(child, code, out);
            }
        }
    }
    let gap = match node {
        Node::Paragraph(_) | Node::Heading(_) | Node::Code(_) | Node::TableRow(_) => "\n",
        Node::TableCell(_) => " ",
        _ => return,
    };
    if !out.is_empty() && !out.ends_with(char::is_whitespace) {
        out.push_str(gap);
    }
}
