//! Opt-in, native Mermaid blocks in assistant Markdown. Only the fenced source
//! is read; neither diagrams nor image syntax grant file or URL access.
use super::code_block;
use crate::{math, mermaid, theme};
use gpui_kit::base::StyledExt as _;
use gpui_kit::component::ActiveTheme as _;
use gpui_kit::component::text::{
    MarkdownExtensions, MarkdownNode, MarkdownParseContext, MarkdownPlugin, TextView,
    TextViewState, TextViewStyle, markdown_ast::Node,
};
use gpui_kit::{
    App, Entity, ImageSource, IntoElement, ParentElement as _, RenderImage, StyleRefinement,
    Styled as _, Window, div,
};
use std::sync::{Arc, OnceLock};

const DIAGRAM: &str = "perihelion-inline-diagram";
const IMAGE_REFERENCE: &str = "perihelion-unverified-image";
// Stable even if the reply grows: cap how far into it diagrams are compiled.
const MARKDOWN_PREVIEW_PREFIX: usize = 32 * 1024;

pub(crate) fn assistant_markdown(state: &Entity<TextViewState>, cx: &App) -> TextView {
    reply_style(TextView::new(state), cx)
}

/// `view` with the look and the limits of a reply.
pub(super) fn reply_style(view: TextView, cx: &App) -> TextView {
    static EXTENSIONS: OnceLock<MarkdownExtensions> = OnceLock::new();
    let extensions = EXTENSIONS.get_or_init(|| {
        math::extend(MarkdownExtensions::default())
            .parser_revision(3)
            .plugin(InertImage)
            .block_parser(parse_diagram)
            .block_renderer(DIAGRAM, |node, _, cx| {
                node.data::<Arc<mermaid::Scene>>()
                    .map(|scene| mermaid::render_inline(scene, theme::palette(cx)))
                    .unwrap_or_else(|| div().child(node.as_text().to_owned()).into_any_element())
            })
    });
    let rule = cx.theme().border;
    // Tables are rows between hairlines, without a frame or a tinted header.
    let table = StyleRefinement::default()
        .bg(cx.theme().transparent)
        .border_0()
        .border_b_1()
        .border_color(rule)
        .rounded_none();
    let cell = StyleRefinement::default()
        .px_0()
        .pr_3()
        .border_color(cx.theme().transparent);
    let head = StyleRefinement::default()
        .bg(cx.theme().transparent)
        .text_color(cx.theme().foreground)
        .font_semibold();
    code_block::with_bar(view, None)
        .style(TextViewStyle {
            table,
            table_cell: cell,
            table_head: head,
            code_block: code_block::block_style(cx),
            is_dark: cx.theme().is_dark(),
            ..Default::default()
        })
        .selectable(true)
        .markdown_extensions(extensions.clone())
        // Defence in depth for image forms converted internally by the HTML
        // renderer. This is authoritative even when sizing the image; the
        // original URI is never consulted. Leave ordinary text links alone.
        .image_source(|_| {
            static BLANK: OnceLock<Arc<RenderImage>> = OnceLock::new();
            ImageSource::Render(
                BLANK
                    .get_or_init(|| {
                        Arc::new(RenderImage::new([image::Frame::new(
                            image::RgbaImage::new(1, 1),
                        )]))
                    })
                    .clone(),
            )
        })
}

fn parse_diagram(node: &Node, cx: &MarkdownParseContext<'_>) -> Option<MarkdownNode> {
    let Node::Code(code) = node else { return None };
    if code.lang.as_deref() != Some("mermaid")
        || code.value.len() > mermaid::MAX_BYTES
        || cx
            .offset()
            .saturating_add(code.position.as_ref()?.start.offset)
            >= MARKDOWN_PREVIEW_PREFIX
    {
        return None;
    }
    let syntax = cx.node_source(node)?;
    if !closed_mermaid_fence(syntax) {
        return None;
    }
    let compiled = mermaid::compile(&code.value, false).ok()?;
    let label = compiled.accessibility_label();
    Some(
        MarkdownNode::new(DIAGRAM, compiled)
            .text(code.value.clone())
            .markdown(syntax)
            .accessibility_label(label),
    )
}

fn closed_mermaid_fence(source: &str) -> bool {
    let Some((first, rest)) = source.split_once('\n') else {
        return false;
    };
    let first = first.trim_start();
    let Some(marker @ (b'`' | b'~')) = first.bytes().next() else {
        return false;
    };
    let width = first.bytes().take_while(|&byte| byte == marker).count();
    let Some(last) = rest.lines().last() else {
        return false;
    };
    let last = last.trim();
    width >= 3
        && first[width..].trim() == "mermaid"
        && last.len() >= width
        && last.bytes().all(|byte| byte == marker)
}

/// A navigable Markdown link is different from an image resource. Only
/// image/image-reference syntax, or links wrapping one, are replaced.
struct InertImage;

impl MarkdownPlugin for InertImage {
    fn name(&self) -> &str {
        IMAGE_REFERENCE
    }

    fn parse(&self, node: &Node, cx: &MarkdownParseContext<'_>) -> Option<MarkdownNode> {
        let alt = image_alt(node)?.trim();
        let label: String = alt
            .chars()
            .take(200)
            .filter(|c| {
                !c.is_control() && !matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
            })
            .take(100)
            .collect();
        let caption = if label.is_empty() {
            "Image preview unavailable".to_string()
        } else {
            format!("Image preview unavailable: {label}")
        };
        let mut result = MarkdownNode::new(self.name(), ()).text(caption.clone());
        if let Some(source) = cx.node_source(node) {
            // Preserve source-based copying, with no second URI interpretation.
            result = result.markdown(if source.len() <= 1024 {
                source
            } else {
                &caption
            });
        }
        Some(result)
    }

    fn render(&self, node: &MarkdownNode, _: &mut Window, cx: &mut App) -> impl IntoElement {
        div()
            .text_xs()
            .px_1()
            .rounded_sm()
            .text_color(theme::palette(cx).text_secondary)
            .child(node.as_text().to_owned())
    }
}

fn image_alt(node: &Node) -> Option<&str> {
    match node {
        Node::Image(image) => Some(&image.alt),
        Node::ImageReference(image) => Some(&image.alt),
        Node::Html(html)
            if html
                .value
                .trim_start()
                .as_bytes()
                .get(..4)
                .is_some_and(|tag| tag.eq_ignore_ascii_case(b"<img")) =>
        {
            Some("")
        }
        Node::Link(_) | Node::LinkReference(_) => {
            node.children()?.iter().find_map(nested_image_alt)
        }
        _ => None,
    }
}

fn nested_image_alt(node: &Node) -> Option<&str> {
    match node {
        Node::Emphasis(_) | Node::Strong(_) | Node::Delete(_) => {
            node.children()?.iter().find_map(nested_image_alt)
        }
        _ => image_alt(node),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workspace::*;
    use gpui_kit::{base::Root, component::WindowExt as _, size, test::TestWindowExt as _};

    #[test]
    fn only_closed_mermaid_fences_can_render() {
        assert!(closed_mermaid_fence("```mermaid\nflowchart TD\nA-->B\n```"));
        assert!(closed_mermaid_fence(
            "~~~~mermaid\r\nflowchart RL\r\nA --> B\r\n~~~~\r\n"
        ));
        assert!(!closed_mermaid_fence("```mermaid\nflowchart TD\nA-->B"));
        assert!(!closed_mermaid_fence(
            "````mermaid\nflowchart TD\nA-->B\n```"
        ));
        assert!(!closed_mermaid_fence("```text\nflowchart TD\nA-->B\n```"));
        assert!(!closed_mermaid_fence(
            "```mermaid\nflowchart TD\nA-->B\n```still typing"
        ));
    }

    #[gpui_kit::test]
    fn linked_image_is_inert_but_ordinary_markdown_link_works(cx: &mut gpui_kit::TestAppContext) {
        struct Fixture(Entity<TextViewState>);
        impl gpui_kit::Render for Fixture {
            fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                div().w(px(400.)).child(assistant_markdown(&self.0, cx))
            }
        }
        cx.update(gpui_kit::init);
        let ordinary = "https://example.invalid/release";
        let (image, view) = cx.add_window_view(|_, cx| {
            Fixture(cx.new(|cx| {
                TextViewState::markdown(
                    "[![Diagram badge][asset]](https://example.invalid/image)

[asset]: http://127.0.0.1:9/example.png",
                    cx,
                )
            }))
        });
        view.simulate_click(
            gpui_kit::point(px(16.), px(10.)),
            gpui_kit::Modifiers::default(),
        );
        assert!(view.opened_url().is_none());
        view.update(|_, app| {
            assert!(
                image
                    .read(app)
                    .0
                    .read(app)
                    .rendered_text()
                    .as_str()
                    .contains("Image preview unavailable: Diagram badge")
            );
        });
        let (_, view) = cx.add_window_view(|_, cx| {
            Fixture(
                cx.new(|cx| TextViewState::markdown(&format!("[Release notes]({ordinary})"), cx)),
            )
        });
        view.simulate_click(
            gpui_kit::point(px(16.), px(10.)),
            gpui_kit::Modifiers::default(),
        );
        assert_eq!(view.opened_url().as_deref(), Some(ordinary));
    }

    #[gpui_kit::test]
    fn assistant_only_inline_mermaid_keeps_markdown_and_reader_position(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        let data = tempfile::tempdir().unwrap();
        let folder = tempfile::tempdir().unwrap();
        let engine = Engine::open(data.path()).unwrap();
        let project = engine.add_project(folder.path()).unwrap();
        let chat = engine
            .create_thread(
                &project.id,
                "Native inline diagrams",
                Isolation::ProjectRoot,
            )
            .unwrap();
        let cache = serde_json::to_string(&SessionConfig::default()).unwrap();
        for agent in engine.workspace_agents() {
            engine
                .store()
                .set_setting(
                    &format!("model_cache_v2:catalog:{}", agent.provider_scope()),
                    &cache,
                )
                .unwrap();
        }
        let graph = "```mermaid\nflowchart LR\nA[Draft] --> B[Review]\n```";
        let reply =
            format!("Design sketch\n\n{graph}\n\n[Release notes](https://example.invalid/notes)");
        let make_item = |kind, text, at| Item {
            id: ItemId::generate(),
            thread_id: chat.id.clone(),
            run_id: None,
            run_ordinal: 0,
            session_id: None,
            kind,
            text,
            detail: None,
            status: ItemStatus::Completed,
            run_status: None,
            created_at: at,
        };
        let mut marker = None;
        let mut message = None;
        for i in 0..120 {
            let item = match i {
                10 => {
                    // The same exact fence in user text is not assistant output.
                    let item = make_item(ItemKind::UserMessage, graph.into(), i);
                    marker = Some(item.id.clone());
                    item
                }
                11 => {
                    let item = make_item(ItemKind::AssistantMessage, reply.clone(), i);
                    message = Some(item.id.clone());
                    item
                }
                13 => make_item(
                    ItemKind::AssistantMessage,
                    "```mermaid\nsequenceDiagram\nloop unsupported\nAlice->>Bob: Hello\nend\n```"
                        .into(),
                    i,
                ),
                15 => make_item(
                    ItemKind::AssistantMessage,
                    "```mermaid\nflowchart TD\nA-->B".into(),
                    i,
                ),
                _ => make_item(
                    if i % 2 == 0 {
                        ItemKind::UserMessage
                    } else {
                        ItemKind::AssistantMessage
                    },
                    format!(
                        "Ordinary transcript fixture {i} {}",
                        "more context. ".repeat(i as usize % 7)
                    ),
                    i,
                ),
            };
            engine.store().insert_item(&item).unwrap();
        }
        let marker = SharedString::from(format!("marker-{}", marker.unwrap()));
        let copy = SharedString::from(format!("copy-reply-{}", message.unwrap()));
        cx.update(gpui_kit::init);
        let mut workspace = None;
        let window = cx.open_window(size(px(1240.), px(820.)), |window, app| {
            let entity = app.new(|cx| Workspace::new(engine, data.path().into(), window, cx));
            workspace = Some(entity.clone());
            Root::new(entity, window, app)
        });
        let workspace = workspace.unwrap();
        cx.run_until_parked();
        let list = cx
            .update_window(window.into(), |_, w, app| {
                w.render_frame(app);
                assert!(w.try_find("inline-mermaid-diagram").is_none());
                let list = workspace.read(app).transcript_scroll.clone();
                assert!(list.logical_scroll_top().item_ix > 90);
                w.click(marker, app);
                list
            })
            .unwrap();
        cx.background_executor
            .advance_clock(std::time::Duration::from_millis(350));
        cx.run_until_parked();
        cx.update_window(window.into(), |_, w, app| {
            w.render_frame(app);
            assert_eq!(
                w.find_all("inline-mermaid-diagram")
                    .iter()
                    .filter(|el| el.visible())
                    .count(),
                1
            );
            let bounds = w.find("inline-mermaid-diagram").bounds();
            assert!(
                bounds.size.width > px(80.) && bounds.size.height > px(50.),
                "{bounds:?}"
            );
            assert!(bounds.size.height <= px(350.));
            assert!(w.find("inline-mermaid-node-0").visible());
            assert!(!list.is_following_tail());
            w.click(copy, app);
            assert_eq!(
                app.read_from_clipboard().unwrap().text().as_deref(),
                Some(reply.as_str())
            );

            let before_pos = list.logical_scroll_top();
            let before = before_pos.item_ix;
            w.click("inline-mermaid-expand", app);
            w.render_frame(app);
            assert!(w.find("mermaid-expanded-viewport").visible());
            let fit = w.find("expanded-mermaid-diagram").bounds().size.width;
            w.click("mermaid-zoom-in", app);
            w.render_frame(app);
            assert!(w.find("expanded-mermaid-diagram").bounds().size.width > fit);
            w.click("mermaid-zoom-actual", app);
            w.render_frame(app);
            w.click("mermaid-zoom-fit", app);
            w.render_frame(app);
            assert_eq!(w.find("expanded-mermaid-diagram").bounds().size.width, fit);
            w.press("escape", app);
            w.render_frame(app);
            assert!(!w.has_active_dialog(app));
            assert_eq!(list.logical_scroll_top().item_ix, before);
            assert_eq!(
                list.logical_scroll_top().offset_in_item,
                before_pos.offset_in_item
            );
            workspace.update(app, |this, cx| {
                let open = this.open.as_mut().unwrap();
                let changed = upsert(
                    &mut open.items,
                    make_item(ItemKind::AssistantMessage, "New output below".into(), 200),
                );
                open.transcript.changed(changed);
                cx.notify();
            });
            w.render_frame(app);
            assert_eq!(list.logical_scroll_top().item_ix, before);
            assert!(w.find("inline-mermaid-diagram").visible());
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn narrow_thread_sequence_keeps_reader_position_while_zooming_and_panning(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        let data = tempfile::tempdir().unwrap();
        let folder = tempfile::tempdir().unwrap();
        let engine = Engine::open(data.path()).unwrap();
        let project = engine.add_project(folder.path()).unwrap();
        let chat = engine
            .create_thread(&project.id, "Sequence fixture", Isolation::ProjectRoot)
            .unwrap();
        for agent in engine.workspace_agents() {
            engine
                .store()
                .set_setting(
                    &format!("model_cache_v2:catalog:{}", agent.provider_scope()),
                    "{}",
                )
                .unwrap();
        }
        let source = format!(
            "```mermaid\nsequenceDiagram\nactor User\nparticipant API as App\n{}\n```",
            "User->>API: Request\nAPI-->>User: Reply\n".repeat(20),
        );
        for (at, kind, text) in [
            (0, ItemKind::UserMessage, "Show me the events".to_owned()),
            (1, ItemKind::AssistantMessage, source),
        ] {
            engine
                .store()
                .insert_item(&Item {
                    id: ItemId::generate(),
                    thread_id: chat.id.clone(),
                    run_id: None,
                    run_ordinal: 0,
                    session_id: None,
                    kind,
                    text,
                    detail: None,
                    status: ItemStatus::Completed,
                    run_status: None,
                    created_at: at,
                })
                .unwrap();
        }
        cx.update(gpui_kit::init);
        let mut workspace = None;
        let frame = cx.open_window(size(px(820.), px(780.)), |window, app| {
            let entity = app.new(|cx| Workspace::new(engine, data.path().into(), window, cx));
            workspace = Some(entity.clone());
            Root::new(entity, window, app)
        });
        let workspace = workspace.unwrap();
        cx.run_until_parked();
        cx.update_window(frame.into(), |_, window, app| {
            window.render_frame(app);
            let bounds = window.find("inline-mermaid-diagram").bounds();
            assert!(bounds.size.width > px(30.));
            assert!(bounds.size.height <= px(350.));
            assert!(window.find("inline-mermaid-overview-labels").visible());
            let scroll = workspace.read(app).transcript_scroll.clone();
            let before = scroll.logical_scroll_top();
            window.click("inline-mermaid-expand", app);
            let fit = window.find("expanded-mermaid-diagram").bounds();
            window.click("mermaid-zoom-actual", app);
            let actual = window.find("expanded-mermaid-diagram").bounds();
            assert!(actual.size.height > fit.size.height);
            assert_ne!(window.find("mermaid-pan-down").disabled(), Some(true));
            window.click("mermaid-pan-down", app);
            assert!(window.find("expanded-mermaid-diagram").bounds().top() < actual.top());
            window.click("mermaid-zoom-fit", app);
            assert_eq!(window.find("expanded-mermaid-diagram").bounds(), fit);
            window.press("escape", app);
            assert!(!window.has_active_dialog(app));
            let after = scroll.logical_scroll_top();
            assert_eq!(after.item_ix, before.item_ix);
            assert_eq!(after.offset_in_item, before.offset_in_item);
            assert_eq!(window.find("inline-mermaid-diagram").bounds(), bounds);
        })
        .unwrap();
    }
}
