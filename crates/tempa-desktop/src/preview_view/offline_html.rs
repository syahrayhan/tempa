//! Offline HTML preview. The HTML5 DOM is projected to bounded native text
//! blocks; no HTML, URLs, styles or event handlers ever reach a renderer.

use super::TEXT_BYTES;
use crate::theme::Palette;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::{ActiveTheme as _, StyledExt as _, h_flex, v_flex};
use gpui_kit::{
    AnyElement, App, InteractiveElement as _, IntoElement, ParentElement as _, Role, SharedString,
    StatefulInteractiveElement as _, Styled as _, div, prelude::FluentBuilder as _, px,
};
use html5ever::{parse_document, tendril::TendrilSink as _};
use markup5ever_rcdom::{Handle, NodeData, RcDom};

const HTML_NS: &str = "http://www.w3.org/1999/xhtml";
const MAX_DEPTH: usize = 64;
const MAX_NODES: usize = 8192;
const MAX_BLOCKS: usize = 240;
const MAX_TEXT_BYTES: usize = 48 * 1024;
const MAX_BLOCK_BYTES: usize = 4096;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Paragraph,
    Heading(u8),
    Quote,
    Pre,
    List { level: usize, number: Option<usize> },
    TableRow,
    Rule,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Block {
    kind: Kind,
    text: String,
}

#[derive(Clone, Debug, Default)]
pub(super) struct Html {
    blocks: Vec<Block>,
    pub(super) truncated: bool,
}

#[derive(Default)]
struct Projection {
    html: Html,
    block: Option<Block>,
    bytes: usize,
    visited: usize,
    space: bool,
    block_exhausted: bool,
}

fn element(node: &Handle) -> Option<&str> {
    match &node.data {
        NodeData::Element { name, .. } if name.ns.as_ref() == HTML_NS => Some(name.local.as_ref()),
        _ => None,
    }
}

fn explicitly_hidden(node: &Handle) -> bool {
    if let NodeData::Element { attrs, .. } = &node.data {
        return attrs.borrow().iter().any(|attribute| {
            attribute.name.ns.as_ref().is_empty() && attribute.name.local.as_ref() == "hidden"
        });
    }
    false
}

pub(super) fn parse(source: &str, cut: bool) -> Html {
    let mut end = source.len().min(TEXT_BYTES as usize);
    while !source.is_char_boundary(end) {
        end -= 1;
    }
    let dom = parse_document(RcDom::default(), Default::default()).one(&source[..end]);
    let mut projection = Projection::default();
    projection.html.truncated = cut || end < source.len();
    let document = dom.document.children.borrow();
    if let Some(html) = document.iter().find(|node| element(node) == Some("html")) {
        let children = html.children.borrow();
        if let Some(body) = children.iter().find(|node| element(node) == Some("body")) {
            projection.visit(body, Kind::Paragraph, 0, 0);
        }
    }
    projection.flush();
    projection.html
}

impl Projection {
    fn full(&self) -> bool {
        self.visited >= MAX_NODES
            || self.html.blocks.len() >= MAX_BLOCKS
            || self.bytes >= MAX_TEXT_BYTES
    }

    fn flush(&mut self) {
        self.space = false;
        self.block_exhausted = false;
        if let Some(mut block) = self.block.take() {
            if block.kind != Kind::Pre {
                block.text.truncate(block.text.trim_end().len());
            }
            if !block.text.is_empty() && self.html.blocks.len() < MAX_BLOCKS {
                self.html.blocks.push(block);
            }
        }
    }

    fn append(&mut self, kind: Kind, ch: char) {
        if self.block.as_ref().is_some_and(|block| block.kind != kind) {
            self.flush();
        }
        let extra = ch.len_utf8();
        if self.html.blocks.len() >= MAX_BLOCKS || self.bytes + extra > MAX_TEXT_BYTES {
            self.html.truncated = true;
            self.bytes = MAX_TEXT_BYTES;
            return;
        }
        let block = self.block.get_or_insert_with(|| Block {
            kind,
            text: String::new(),
        });
        if block.text.len() + extra > MAX_BLOCK_BYTES {
            self.block_exhausted = true;
            self.html.truncated = true;
            return;
        }
        block.text.push(ch);
        self.bytes += extra;
    }

    fn text(&mut self, kind: Kind, text: &str) {
        for ch in text.chars() {
            if self.full() {
                self.html.truncated = true;
                break;
            }
            if self.block.as_ref().is_some_and(|block| {
                block.kind == kind && (self.block_exhausted || block.text.len() >= MAX_BLOCK_BYTES)
            }) {
                self.html.truncated = true;
                break;
            }
            if kind == Kind::Pre {
                if !ch.is_control() || matches!(ch, '\n' | '\t') {
                    self.append(kind, ch);
                }
            } else if ch.is_whitespace() {
                self.space = self
                    .block
                    .as_ref()
                    .is_some_and(|block| !block.text.ends_with('\n'));
            } else if !ch.is_control() {
                if self.space {
                    self.append(kind, ' ');
                    self.space = false;
                }
                self.append(kind, ch);
            }
        }
    }

    fn children(&mut self, node: &Handle, kind: Kind, level: usize, depth: usize) {
        for child in node.children.borrow().iter() {
            if self.full() {
                self.html.truncated = true;
                break;
            }
            self.visit(child, kind, level, depth + 1);
        }
    }

    fn group(&mut self, node: &Handle, kind: Kind, level: usize, depth: usize) {
        self.flush();
        self.children(node, kind, level, depth);
        self.flush();
    }

    fn list(&mut self, node: &Handle, ordered: bool, level: usize, depth: usize) {
        self.flush();
        let mut number = 0;
        for child in node.children.borrow().iter() {
            if self.full() {
                self.html.truncated = true;
                break;
            }
            if element(child) == Some("li") && !explicitly_hidden(child) {
                number += 1;
                self.visit(
                    child,
                    Kind::List {
                        level,
                        number: ordered.then_some(number),
                    },
                    level + 1,
                    depth + 1,
                );
            }
        }
        self.flush();
    }

    fn table_row(&mut self, node: &Handle, level: usize, depth: usize) {
        self.flush();
        let mut has_cell = false;
        for cell in node.children.borrow().iter() {
            if self.full() {
                self.html.truncated = true;
                break;
            }
            if matches!(element(cell), Some("td" | "th")) && !explicitly_hidden(cell) {
                if has_cell {
                    self.text(Kind::TableRow, "  |  ");
                }
                self.visit(cell, Kind::TableRow, level, depth + 1);
                has_cell = true;
            }
        }
        self.flush();
    }

    fn visit(&mut self, node: &Handle, kind: Kind, level: usize, depth: usize) {
        if self.full() || depth >= MAX_DEPTH {
            self.html.truncated = true;
            return;
        }
        self.visited += 1;
        if let NodeData::Text { contents } = &node.data {
            self.text(kind, &contents.borrow());
            return;
        }
        if explicitly_hidden(node) {
            return;
        }
        match element(node) {
            Some("body" | "thead" | "tbody" | "tfoot" | "td" | "th" | "colgroup") => {
                self.children(node, kind, level, depth)
            }
            Some("h1" | "h2" | "h3" | "h4" | "h5" | "h6") => {
                let heading = element(node).unwrap_or("h6").as_bytes()[1] - b'0';
                self.group(node, Kind::Heading(heading), level, depth);
            }
            Some("blockquote") => self.group(node, Kind::Quote, level, depth),
            Some("pre") => self.group(node, Kind::Pre, level, depth),
            Some("ul" | "ol") => self.list(node, element(node) == Some("ol"), level, depth),
            Some("li") => {
                let kind = if matches!(kind, Kind::List { .. }) {
                    kind
                } else {
                    Kind::List {
                        level,
                        number: None,
                    }
                };
                self.group(node, kind, level, depth)
            }
            Some("tr") => self.table_row(node, level, depth),
            Some(
                "p" | "div" | "main" | "article" | "section" | "header" | "footer" | "aside"
                | "nav" | "address" | "figure" | "figcaption" | "dl" | "dt" | "dd" | "table"
                | "caption",
            ) => self.group(node, kind, level, depth),
            Some("br") => {
                if self.block.is_some() {
                    self.space = false;
                    self.append(kind, '\n');
                }
            }
            Some("hr") => {
                self.flush();
                if self.html.blocks.len() < MAX_BLOCKS {
                    self.html.blocks.push(Block {
                        kind: Kind::Rule,
                        text: String::new(),
                    });
                } else {
                    self.html.truncated = true;
                }
            }
            Some(
                "a" | "span" | "strong" | "b" | "em" | "i" | "code" | "s" | "small" | "mark"
                | "kbd" | "samp" | "abbr" | "sup" | "sub" | "u" | "time" | "bdi" | "bdo" | "q"
                | "cite",
            ) => self.children(node, kind, level, depth),
            // Nothing else is traversed, including scripts, templates, media,
            // foreign namespaces, controls, unknown/custom tags and comments.
            _ => {}
        }
    }
}

impl Html {
    pub(super) fn render(&self, palette: Palette, cx: &App) -> AnyElement {
        let mono = cx.theme().mono_font_family.clone();
        v_flex()
            .id("preview-html-rendered")
            .test_support()
            .role(Role::Document)
            .aria_label("Offline HTML preview")
            .w_full()
            .p_5()
            .gap_3()
            .child(
                div()
                    .text_xs()
                    .text_color(palette.text_secondary)
                    .child("Offline preview · links, media and interactive content are inactive"),
            )
            .when(self.blocks.is_empty(), |this| {
                this.child(
                    div()
                        .text_sm()
                        .child("No previewable text in this HTML file."),
                )
            })
            .children(self.blocks.iter().enumerate().map(|(ix, block)| {
                let text = SharedString::from(block.text.clone());
                let mut label = div()
                    .id(("preview-html-block", ix))
                    .test_support()
                    .role(if matches!(block.kind, Kind::Heading(_)) {
                        Role::Heading
                    } else {
                        Role::Label
                    })
                    .aria_label(text.clone())
                    .min_w_0()
                    .text_sm();
                match block.kind {
                    Kind::Heading(level) => {
                        label = if level <= 2 {
                            label.text_xl()
                        } else {
                            label.text_lg()
                        };
                        label.font_semibold().child(text).into_any_element()
                    }
                    Kind::Quote => label
                        .border_l_2()
                        .border_color(cx.theme().border)
                        .pl_3()
                        .text_color(palette.text_secondary)
                        .child(text)
                        .into_any_element(),
                    Kind::Pre => label
                        .px_3()
                        .py_2()
                        .rounded(cx.theme().radius)
                        .bg(palette.surface)
                        .font_family(mono.clone())
                        .child(text)
                        .into_any_element(),
                    Kind::List { level, number } => h_flex()
                        .min_w_0()
                        .items_start()
                        .gap_2()
                        .ml(px(12.0 * level.min(6) as f32))
                        .child(
                            div()
                                .flex_none()
                                .text_sm()
                                .child(number.map_or_else(|| "•".into(), |n| format!("{n}."))),
                        )
                        .child(label.flex_1().child(text))
                        .into_any_element(),
                    Kind::TableRow => label
                        .px_2()
                        .py_1()
                        .border_b_1()
                        .border_color(cx.theme().border)
                        .font_family(mono.clone())
                        .child(text)
                        .into_any_element(),
                    Kind::Rule => div().h(px(1.)).bg(cx.theme().border).into_any_element(),
                    Kind::Paragraph => label.child(text).into_any_element(),
                }
            }))
            .when(self.truncated, |this| {
                this.child(super::truncated_note(palette))
            })
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn static_html_yields_only_native_document_blocks() {
        let doc = parse(
            r#"<!DOCTYPE html><html><head><title>Metadata only</title></head><body>
                <h1>One &amp; Two</h1><p>Plain <strong>words</strong> and
                <a href="https://example.invalid/link">link label</a>.</p>
                <ol><li>First</li><li>Second</li></ol><blockquote>Static quote</blockquote>
                <pre><code>one &lt; two
    indented</code></pre><table><tr><th>Key</th><td>Value</td></tr></table>
            </body></html>"#,
            false,
        );
        assert!(!doc.truncated);
        let content: Vec<_> = doc.blocks.iter().map(|b| b.text.as_str()).collect();
        assert_eq!(
            content,
            [
                "One & Two",
                "Plain words and link label.",
                "First",
                "Second",
                "Static quote",
                "one < two\n    indented",
                "Key | Value",
            ]
        );
        assert_eq!(doc.blocks[0].kind, Kind::Heading(1));
        assert_eq!(
            doc.blocks[2].kind,
            Kind::List {
                level: 0,
                number: Some(1)
            }
        );
        assert_eq!(doc.blocks[4].kind, Kind::Quote);
        assert_eq!(doc.blocks[5].kind, Kind::Pre);
        assert_eq!(doc.blocks[6].kind, Kind::TableRow);
    }

    #[test]
    fn non_document_content_and_resource_attributes_are_not_projected() {
        let doc = parse(
            r#"<p>Visible preview words</p>
                <p hidden>Hidden paragraph</p><script>Script fixture text</script>
                <style>Style fixture text</style><template>Template fixture text</template>
                <form action="https://example.invalid/form"><button>Control text</button></form>
                <svg><text>SVG label</text></svg><picture><img src="local-photo.png" alt="Alt text"></picture>
                <iframe src="https://example.invalid/frame"></iframe>
                <a href="https://example.invalid/page">Label only</a>"#,
            false,
        );
        assert_eq!(
            doc.blocks
                .iter()
                .map(|b| b.text.as_str())
                .collect::<Vec<_>>(),
            ["Visible preview words", "Label only"],
        );
    }

    #[test]
    fn empty_and_bounded_inputs_are_explicit() {
        assert!(
            parse("<title>Metadata only</title>", false)
                .blocks
                .is_empty()
        );
        assert!(parse("<p>Visible</p>", true).truncated);
        let deep = format!(
            "{}<p>Out of scope</p>{}",
            "<div>".repeat(90),
            "</div>".repeat(90)
        );
        assert!(parse(&deep, false).truncated);
        let many = parse(&"<p>row</p>".repeat(MAX_BLOCKS + 1), false);
        assert!(many.truncated);
        assert_eq!(many.blocks.len(), MAX_BLOCKS);
        let long = parse(&format!("<p>{}</p>", "漢".repeat(MAX_BLOCK_BYTES)), false);
        assert!(long.truncated);
        assert!(long.blocks[0].text.len() <= MAX_BLOCK_BYTES);
    }
}
