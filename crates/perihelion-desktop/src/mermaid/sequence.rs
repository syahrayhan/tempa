//! Small, deterministic sequence-diagram subset. Nothing is executed or fetched.
use std::collections::HashMap;

use super::{
    Edge, Link, MAX_CANVAS, MAX_EDGES, MAX_ID, MAX_NODE_LABEL, Node, PADDING, PlacedEdge,
    PlacedNode, Problem, Scene, SceneKind, Shape, XY, ignorable,
};

const MAX_PARTICIPANTS: usize = 12;
const MAX_NOTE_OR_MESSAGE: usize = 64;
const MAX_EVENTS: usize = MAX_EDGES;
const HEADER_H: f32 = 72.;
const SELF_SPAN: f32 = 46.;

#[derive(Debug)]
enum Event {
    Message(Edge),
    Note {
        first: usize,
        last: usize,
        text: String,
    },
}

#[derive(Debug)]
pub(super) struct Note {
    pub(super) center: XY,
    pub(super) width: f32,
    pub(super) text: String,
}

#[derive(Default)]
struct Diagram<'a> {
    ids: HashMap<&'a str, usize>,
    declared: Vec<bool>,
    participants: Vec<Node>,
    events: Vec<Event>,
}

pub(super) fn compile<'a>(lines: impl Iterator<Item = (usize, &'a str)>) -> Result<Scene, Problem> {
    let mut diagram = Diagram::default();
    for (ix, line) in lines {
        let line = line.trim();
        if !ignorable(line) {
            diagram.statement(line, Problem::SequenceSyntax(ix + 1))?;
        }
    }
    if diagram.participants.is_empty() {
        return Err(Problem::Empty);
    }
    layout(diagram)
}

impl<'a> Diagram<'a> {
    fn participant(&mut self, id: &'a str, syntax: Problem) -> Result<usize, Problem> {
        if id.is_empty() || !id.bytes().all(is_id_char) {
            return Err(syntax);
        }
        if id.len() > MAX_ID {
            return Err(Problem::Limits);
        }
        if let Some(&index) = self.ids.get(id) {
            return Ok(index);
        }
        let index = self.participants.len();
        if index == MAX_PARTICIPANTS {
            return Err(Problem::Limits);
        }
        self.ids.insert(id, index);
        self.declared.push(false);
        self.participants.push(Node {
            title: id.to_owned(),
            shape: Shape::Rounded,
        });
        Ok(index)
    }

    fn statement(&mut self, line: &'a str, syntax: Problem) -> Result<(), Problem> {
        let (keyword, remainder) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
        if matches!(keyword, "participant" | "actor") {
            let mut parts = remainder.trim().splitn(2, char::is_whitespace);
            let id = parts.next().unwrap_or_default();
            let index = self.participant(id, syntax)?;
            if self.declared[index] {
                return Err(syntax);
            }
            self.declared[index] = true;
            let title = if let Some(alias) = parts.next() {
                let (as_keyword, value) = alias
                    .trim_start()
                    .split_once(char::is_whitespace)
                    .ok_or(syntax)?;
                if as_keyword != "as" {
                    return Err(syntax);
                }
                plain_label(value, MAX_NODE_LABEL, syntax)?
            } else {
                id.to_owned()
            };
            self.participants[index] = Node {
                title,
                shape: if keyword == "actor" {
                    Shape::Actor
                } else {
                    Shape::Rounded
                },
            };
            return Ok(());
        }
        if self.events.len() == MAX_EVENTS {
            return Err(Problem::Limits);
        }
        let (operands, text) = line.split_once(':').ok_or(syntax)?;
        let text = plain_label(text, MAX_NOTE_OR_MESSAGE, syntax)?;
        let event = if matches!(keyword, "Note" | "note") {
            let (over, participants) = operands[keyword.len()..]
                .trim_start()
                .split_once(char::is_whitespace)
                .ok_or(syntax)?;
            if over != "over" {
                return Err(syntax);
            }
            let (first, last) = participants
                .split_once(',')
                .unwrap_or((participants, participants));
            Event::Note {
                first: self.participant(first.trim(), syntax)?,
                last: self.participant(last.trim(), syntax)?,
                text,
            }
        } else {
            let end = operands.bytes().take_while(|&b| is_id_char(b)).count();
            let (from, tail) = operands.split_at(end);
            let (link, to) = [
                ("-->>", Link::Dashed),
                ("->>", Link::Arrow),
                ("-->", Link::DottedLine),
                ("->", Link::Line),
            ]
            .into_iter()
            .find_map(|(op, link)| tail.trim_start().strip_prefix(op).map(|id| (link, id)))
            .ok_or(syntax)?;
            Event::Message(Edge {
                from: self.participant(from, syntax)?,
                to: self.participant(to.trim(), syntax)?,
                link,
                title: Some(text),
            })
        };
        self.events.push(event);
        Ok(())
    }
}

fn is_id_char(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

fn plain_label(text: &str, max: usize, syntax: Problem) -> Result<String, Problem> {
    let text = text.trim();
    if text.is_empty()
        || text.chars().any(|c| {
            c.is_control()
                || matches!(
                    c,
                    '<' | '>' | ';' | '`' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'
                )
        })
    {
        return Err(syntax);
    }
    if text.chars().count() > max {
        return Err(Problem::Limits);
    }
    Ok(text.to_owned())
}

pub(super) fn caption_width(text: &str) -> f32 {
    // Allow room for up to two plain-text lines; match the native 12 pt label.
    (text.chars().count() as f32 * 10. + 24.).clamp(60., 440.)
}

fn layout(diagram: Diagram<'_>) -> Result<Scene, Problem> {
    let title_chars = diagram
        .participants
        .iter()
        .map(|node| node.title.chars().count())
        .max()
        .unwrap_or(0);
    let header_w = (title_chars as f32 * 7. + 28.).clamp(120., 252.);
    let lane = header_w + 50.;
    let lanes_width = (diagram.participants.len() - 1) as f32 * lane;
    let longest_caption = diagram
        .events
        .iter()
        .map(|event| match event {
            Event::Message(edge) => edge.title.as_deref().unwrap_or_default(),
            Event::Note { text, .. } => text,
        })
        .map(caption_width)
        .fold(0_f32, f32::max);
    let width = (lanes_width + header_w + 2. * PADDING).max(longest_caption + 2. * PADDING);
    let header_y = 28. + HEADER_H / 2.;
    let nodes: Vec<_> = diagram
        .participants
        .into_iter()
        .enumerate()
        .map(|(i, node)| PlacedNode {
            node,
            center: XY::new((width - lanes_width) / 2. + i as f32 * lane, header_y),
            width: header_w,
            height: HEADER_H,
        })
        .collect();
    let mut y = header_y + HEADER_H / 2. + 10.;
    let mut edges = Vec::new();
    let mut notes = Vec::new();
    for event in diagram.events {
        match event {
            Event::Message(edge) => {
                let a = nodes[edge.from].center.x;
                let b = nodes[edge.to].center.x;
                let arrow_y = y + 40.;
                let (path, label_x, height) = if edge.from == edge.to {
                    let x = a + SELF_SPAN;
                    (
                        vec![
                            XY::new(a, arrow_y),
                            XY::new(x, arrow_y),
                            XY::new(x, arrow_y + 20.),
                            XY::new(a, arrow_y + 20.),
                        ],
                        a + SELF_SPAN / 2.,
                        69.,
                    )
                } else {
                    (
                        vec![XY::new(a, arrow_y), XY::new(b, arrow_y)],
                        (a + b) / 2.,
                        50.,
                    )
                };
                edges.push(PlacedEdge {
                    edge,
                    path,
                    label_at: XY::new(label_x, y + 19.),
                });
                y += height;
            }
            Event::Note { first, last, text } => {
                let a = nodes[first].center.x;
                let b = nodes[last].center.x;
                let note_w = ((a - b).abs() + header_w)
                    .max(caption_width(&text))
                    .min(width - 16.);
                notes.push(Note {
                    center: XY::new(
                        ((a + b) / 2.).clamp(note_w / 2. + 8., width - note_w / 2. - 8.),
                        y + 22.,
                    ),
                    width: note_w,
                    text,
                });
                y += 52.;
            }
        }
    }
    let height = y + 36.;
    if width.max(height) > MAX_CANVAS {
        return Err(Problem::Limits);
    }
    let lifelines = nodes
        .iter()
        .map(|node| {
            let x = node.center.x;
            [
                XY::new(x, header_y + HEADER_H / 2.),
                XY::new(x, height - 18.),
            ]
        })
        .collect();
    Ok(Scene {
        kind: SceneKind::Sequence,
        width,
        height,
        nodes,
        edges,
        lifelines,
        notes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lifelines_keep_aliases_and_messages_keep_source_order_and_direction() {
        let scene = super::super::compile(
            "\u{feff}%% Local example\nsequenceDiagram\nactor B as Requester\nparticipant A as App server\nA->>B: Request: confirm\nNote over A,B: These lanes share a note\nB-->>A: Confirmed\nA->>A: Update state\nA-->C: signal\nC->A: end",
            false
        ).unwrap();
        assert_eq!(scene.kind, SceneKind::Sequence);
        assert_eq!(scene.nodes.len(), 3);
        assert_eq!(scene.nodes[0].node.title, "Requester");
        assert_eq!(scene.nodes[0].node.shape, Shape::Actor);
        assert_eq!(scene.nodes[1].node.title, "App server");
        assert_eq!(scene.nodes[2].node.title, "C");
        assert_eq!(scene.lifelines.len(), 3);
        assert_eq!(
            scene.edges[0].edge.title.as_deref(),
            Some("Request: confirm")
        );
        assert!(scene.edges[0].path[0].x > scene.edges[0].path[1].x);
        assert_eq!(scene.edges[1].edge.link, Link::Dashed);
        assert!(scene.edges[1].path[0].x < scene.edges[1].path[1].x);
        assert_eq!(scene.edges[2].path.len(), 4);
        assert_eq!(scene.edges[3].edge.link, Link::DottedLine);
        assert_eq!(scene.edges[4].edge.link, Link::Line);
        assert!(
            scene
                .edges
                .windows(2)
                .all(|p| p[0].path[0].y < p[1].path[0].y)
        );
        assert!(scene.notes[0].center.y > scene.edges[0].path[0].y);
        assert!(scene.notes[0].center.y < scene.edges[1].path[0].y);
        assert!(
            scene
                .lifelines
                .iter()
                .all(|[a, b]| a.x == b.x && b.y > scene.edges[4].path[0].y)
        );
    }

    #[test]
    fn unsupported_syntax_and_limits_prevent_partial_renders() {
        let compile = |source: &str| super::super::compile(source, false);
        for line in [
            "loop branch",
            "alt option",
            "activate A",
            "A->>+B: begin",
            "A-xB: Stop",
            "participant A@{ type: database }",
            "Note left of A: Note",
            "link A: Website @ https://example.invalid",
            "A->>B: <img src='file:///tmp/irrelevant'>",
            "A->>B: label; B->>A: wrong",
            "%%{init: { 'theme':'dark' }}%%",
            "participant A as duplicate",
        ] {
            assert!(
                matches!(
                    compile(&format!(
                        "sequenceDiagram\nparticipant A\nA->>B: Valid\n{line}"
                    )),
                    Err(Problem::SequenceSyntax(4))
                ),
                "{line}"
            );
        }
        assert!(matches!(compile("sequenceDiagram"), Err(Problem::Empty)));
        assert!(matches!(
            compile(&format!("sequenceDiagram\nA->>B: {}", "x".repeat(65))),
            Err(Problem::Limits)
        ));
        assert!(matches!(
            compile(&format!(
                "sequenceDiagram\n{}",
                "A->>B: entry\n".repeat(MAX_EVENTS + 1)
            )),
            Err(Problem::Limits)
        ));
        assert!(matches!(
            compile(&format!(
                "sequenceDiagram\n{}",
                "A->>A: entry\n".repeat(MAX_EVENTS)
            )),
            Err(Problem::Limits)
        ));
        assert!(matches!(
            compile(&format!(
                "sequenceDiagram\n{}",
                (0..=MAX_PARTICIPANTS)
                    .map(|i| format!("participant P{i}\n"))
                    .collect::<String>()
            )),
            Err(Problem::Limits)
        ));
    }
}
