//! Offline allowlisted diagrams: source produces only native shapes, lines and plain text.
mod camera;
mod draw;
mod sequence;
mod viewer;

pub(crate) use draw::{render, render_inline};

use std::{collections::HashMap, fmt, sync::Arc};

pub(crate) const MAX_BYTES: usize = 16 * 1024;
const MAX_NODES: usize = 36;
const MAX_EDGES: usize = 64;
const MAX_ID: usize = 40;
const MAX_NODE_LABEL: usize = 64;
const MAX_EDGE_LABEL: usize = 24;
const PADDING: f32 = 58.;
const MAX_CANVAS: f32 = 4_096.;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Problem {
    UnsupportedDiagram,
    Syntax(usize),
    SequenceSyntax(usize),
    Limits,
    Empty,
}

impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedDiagram => {
                f.write_str("Only basic Mermaid flowcharts and sequence diagrams render here.")
            }
            Self::Syntax(line) => write!(f, "Not in the supported flowchart subset (line {line})."),
            Self::SequenceSyntax(line) => write!(
                f,
                "Not in the supported sequence diagram subset (line {line})."
            ),
            Self::Limits => f.write_str(
                "This diagram exceeds a preview limit (input, labels, elements, or layout size).",
            ),
            Self::Empty => f.write_str("This diagram has no nodes or participants."),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Shape {
    Box,
    Rounded,
    Decision,
    Circle,
    Stadium,
    Actor,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Link {
    Arrow,
    Line,
    Dashed,
    DottedLine,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Direction {
    Down,
    Up,
    Right,
    Left,
}

#[derive(Debug)]
struct Node {
    title: String,
    shape: Shape,
}
#[derive(Debug)]
struct Edge {
    from: usize,
    to: usize,
    link: Link,
    title: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct XY {
    x: f32,
    y: f32,
}

impl XY {
    fn new(x: f32, y: f32) -> Self {
        Self { x, y }
    }
}

#[derive(Debug)]
struct PlacedNode {
    node: Node,
    center: XY,
    width: f32,
    height: f32,
}

#[derive(Debug)]
struct PlacedEdge {
    edge: Edge,
    path: Vec<XY>,
    label_at: XY,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SceneKind {
    Flowchart,
    Sequence,
}

#[derive(Debug)]
pub(crate) struct Scene {
    kind: SceneKind,
    width: f32,
    height: f32,
    nodes: Vec<PlacedNode>,
    edges: Vec<PlacedEdge>,
    lifelines: Vec<[XY; 2]>,
    notes: Vec<sequence::Note>,
}

impl Scene {
    pub(crate) fn accessibility_label(&self) -> &'static str {
        match self.kind {
            SceneKind::Flowchart => "Static Mermaid flowchart",
            SceneKind::Sequence => "Static Mermaid sequence diagram",
        }
    }
}

#[derive(Default)]
struct Graph<'a> {
    ids: HashMap<&'a str, usize>,
    nodes: Vec<Node>,
    edges: Vec<Edge>,
}

pub(crate) fn compile(source: &str, truncated: bool) -> Result<Arc<Scene>, Problem> {
    if truncated || source.len() > MAX_BYTES {
        return Err(Problem::Limits);
    }
    let source = source.trim_start_matches('\u{feff}');
    let mut lines = source.lines().enumerate();
    if lines
        .find(|(_, line)| !ignorable(line.trim()))
        .is_some_and(|(_, line)| line.trim() == "sequenceDiagram")
    {
        return sequence::compile(lines).map(Arc::new);
    }
    let mut direction = None;
    let mut graph = Graph::default();
    for (ix, line) in source.lines().enumerate() {
        let line = line.trim();
        if ignorable(line) {
            continue;
        }
        let line_no = ix + 1;
        for statement in statements(line).ok_or(Problem::Syntax(line_no))? {
            let statement = statement.trim();
            if statement.is_empty() {
                continue;
            }
            if direction.is_none() {
                let mut words = statement.split_whitespace();
                if !matches!(words.next(), Some("flowchart" | "graph")) {
                    return Err(Problem::UnsupportedDiagram);
                }
                direction = Some(match words.next() {
                    Some("TD" | "TB") => Direction::Down,
                    Some("BT") => Direction::Up,
                    Some("LR") => Direction::Right,
                    Some("RL") => Direction::Left,
                    _ => return Err(Problem::Syntax(line_no)),
                });
                if words.next().is_some() {
                    return Err(Problem::Syntax(line_no));
                }
            } else {
                graph.statement(statement, line_no)?;
            }
        }
    }
    let direction = direction.ok_or(Problem::UnsupportedDiagram)?;
    if graph.nodes.is_empty() {
        return Err(Problem::Empty);
    }
    Ok(Arc::new(layout(graph, direction)?))
}

fn ignorable(line: &str) -> bool {
    line.is_empty() || (line.starts_with("%%") && !line.starts_with("%%{"))
}

/// Split same-line statements only outside labels, including quoted Unicode text.
fn statements(line: &str) -> Option<Vec<&str>> {
    let mut parts = Vec::new();
    let mut closers = Vec::new();
    let mut quotes = false;
    let mut start = 0;
    for (at, ch) in line.char_indices() {
        match ch {
            '"' => quotes = !quotes,
            _ if quotes => {}
            ch if closers.last() == Some(&ch) => {
                closers.pop();
            }
            '[' => closers.push(']'),
            '(' => closers.push(')'),
            '{' => closers.push('}'),
            '|' if closers.is_empty() => closers.push('|'),
            ';' if closers.is_empty() => {
                parts.push(&line[start..at]);
                start = at + 1;
            }
            _ => {}
        }
        if closers.len() > 2 {
            return None;
        }
    }
    if quotes || !closers.is_empty() {
        return None;
    }
    parts.push(&line[start..]);
    Some(parts)
}

impl<'a> Graph<'a> {
    fn statement(&mut self, mut tail: &'a str, line: usize) -> Result<(), Problem> {
        let syntax = Problem::Syntax(line);
        let mut from = self.node(&mut tail, syntax)?;
        while !tail.is_empty() {
            let (link, rest) = [
                ("-->", Link::Arrow),
                ("-.->", Link::Dashed),
                ("---", Link::Line),
            ]
            .into_iter()
            .find_map(|(op, link)| tail.strip_prefix(op).map(|rest| (link, rest)))
            .ok_or(syntax)?;
            tail = rest.trim_start();
            let title = if let Some(rest) = tail.strip_prefix('|') {
                let (label, rest) = label(rest, "|", MAX_EDGE_LABEL, syntax)?;
                tail = rest.trim_start();
                Some(label)
            } else {
                None
            };
            let to = self.node(&mut tail, syntax)?;
            if self.edges.len() == MAX_EDGES {
                return Err(Problem::Limits);
            }
            self.edges.push(Edge {
                from,
                to,
                link,
                title,
            });
            from = to;
        }
        Ok(())
    }

    fn node(&mut self, tail: &mut &'a str, syntax: Problem) -> Result<usize, Problem> {
        let length = tail
            .bytes()
            .take_while(|byte| byte.is_ascii_alphanumeric() || *byte == b'_')
            .count();
        let (id, rest) = tail.split_at(length);
        if id.is_empty()
            || matches!(
                id,
                "click"
                    | "class"
                    | "classDef"
                    | "style"
                    | "linkStyle"
                    | "subgraph"
                    | "end"
                    | "direction"
                    | "accTitle"
                    | "accDescr"
            )
        {
            return Err(syntax);
        }
        if length > MAX_ID {
            return Err(Problem::Limits);
        }
        let mut specific = None;
        *tail = rest.trim_start();
        if let Some((start, end, shape)) = [
            ("((", "))", Shape::Circle),
            ("([", "])", Shape::Stadium),
            ("(", ")", Shape::Rounded),
            ("[", "]", Shape::Box),
            ("{", "}", Shape::Decision),
        ]
        .into_iter()
        .find(|(start, _, _)| rest.starts_with(start))
        {
            let (title, rest) = label(&rest[start.len()..], end, MAX_NODE_LABEL, syntax)?;
            specific = Some(Node { title, shape });
            *tail = rest.trim_start();
        }
        if let Some(&index) = self.ids.get(id) {
            if let Some(specific) = specific {
                self.nodes[index] = specific;
            }
            return Ok(index);
        }
        let index = self.nodes.len();
        if index == MAX_NODES {
            return Err(Problem::Limits);
        }
        self.ids.insert(id, index);
        self.nodes.push(specific.unwrap_or_else(|| Node {
            title: id.to_owned(),
            shape: Shape::Box,
        }));
        Ok(index)
    }
}

fn label<'a>(
    text: &'a str,
    end: &str,
    max: usize,
    syntax: Problem,
) -> Result<(String, &'a str), Problem> {
    let (label, rest) = if let Some(quoted) = text.trim_start().strip_prefix('"') {
        let (title, rest) = quoted.split_once('"').ok_or(syntax)?;
        (title, rest.trim_start().strip_prefix(end).ok_or(syntax)?)
    } else {
        let (title, rest) = text.split_once(end).ok_or(syntax)?;
        if title.contains(['[', ']', '{', '}', '(', ')', '|', '"']) {
            return Err(syntax);
        }
        (title, rest)
    };
    let label = label.trim();
    if label.is_empty()
        || label.chars().any(|c| {
            c.is_control()
                || matches!(c, '\u{0060}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
    {
        return Err(syntax);
    }
    if label.chars().count() > max {
        return Err(Problem::Limits);
    }
    Ok((label.to_string(), rest))
}

/// Bounded deterministic topological pass. When a cycle has no ready node,
/// start at its first declared node and route feedback links around the ranks.
fn ranks(count: usize, edges: &[Edge]) -> Vec<usize> {
    let mut rank = vec![0; count];
    let mut incoming = vec![0_usize; count];
    let mut order = vec![false; count];
    for edge in edges.iter().filter(|edge| edge.from != edge.to) {
        incoming[edge.to] += 1;
    }
    for _ in 0..count {
        let index = (0..count)
            .find(|&i| !order[i] && incoming[i] == 0)
            .or_else(|| order.iter().position(|done| !done))
            .expect("one rank per node");
        order[index] = true;
        for edge in edges
            .iter()
            .filter(|edge| edge.from == index && !order[edge.to])
        {
            incoming[edge.to] -= 1;
            rank[edge.to] = rank[edge.to].max(rank[index] + 1);
        }
    }
    rank
}

fn layout(graph: Graph<'_>, direction: Direction) -> Result<Scene, Problem> {
    let horizontal = matches!(direction, Direction::Left | Direction::Right);
    let invert = matches!(direction, Direction::Left | Direction::Up);
    let point = |main, cross| {
        if horizontal {
            XY::new(main, cross)
        } else {
            XY::new(cross, main)
        }
    };
    let ranks = ranks(graph.nodes.len(), &graph.edges);
    let layers = ranks.iter().max().copied().unwrap_or(0) + 1;
    let mut distribution = vec![0_u16; layers];
    for rank in &ranks {
        distribution[*rank] += 1;
    }
    let widest_layer = f32::from(distribution.iter().max().copied().unwrap_or(0));
    let longest = graph
        .nodes
        .iter()
        .map(|node| node.title.chars().count())
        .max()
        .unwrap_or(0);
    let node_w = (longest as f32 * 6.5 + 30.).clamp(102., 242.);
    let node_h = 64.;
    let (main_step, cross_step) = if horizontal {
        (node_w + 84., node_h + 28.)
    } else {
        (node_h + 66., node_w + 24.)
    };
    let (main_max, cross_max) = (
        (layers - 1) as f32 * main_step + 2. * PADDING + if horizontal { node_w } else { node_h },
        (widest_layer - 1.) * cross_step + 2. * PADDING + if horizontal { node_h } else { node_w },
    );
    if main_max.max(cross_max) > MAX_CANVAS {
        return Err(Problem::Limits);
    }
    let mut next = vec![0_u16; layers];
    let nodes: Vec<_> = graph
        .nodes
        .into_iter()
        .zip(&ranks)
        .map(|(node, &rank)| {
            let main_index = if invert { layers - 1 - rank } else { rank };
            let main = PADDING
                + if horizontal { node_w / 2. } else { node_h / 2. }
                + main_index as f32 * main_step;
            let cross = cross_max / 2.
                + (f32::from(next[rank]) - (f32::from(distribution[rank]) - 1.) / 2.) * cross_step;
            next[rank] += 1;
            let width = if node.shape == Shape::Circle {
                node_h
            } else {
                node_w
            };
            PlacedNode {
                node,
                center: point(main, cross),
                width,
                height: node_h,
            }
        })
        .collect();
    let coords = |p: XY| if horizontal { (p.x, p.y) } else { (p.y, p.x) };
    let outer_span = |node: &PlacedNode| {
        if horizontal {
            (node.width / 2., node.height / 2.)
        } else {
            (node.height / 2., node.width / 2.)
        }
    };
    let edges = graph
        .edges
        .into_iter()
        .enumerate()
        .map(|(i, edge)| {
            let src = &nodes[edge.from];
            let dst = &nodes[edge.to];
            let (a, b) = coords(src.center);
            let (c, d) = coords(dst.center);
            let (src_main, src_cross) = outer_span(src);
            let (dst_main, _) = outer_span(dst);
            let sign = if c >= a { 1. } else { -1. };
            let start = a + src_main * sign;
            let end = c - dst_main * sign;
            let middle = (start + end) / 2.;
            let median_cross = (b + d) / 2.;
            let lane = 18. + (i % 4) as f32 * 5.;
            let (path, label_at) = if edge.from == edge.to {
                let lead = start + 17.;
                let high = b + src_cross + 19.;
                (
                    vec![
                        point(start, b),
                        point(lead, b),
                        point(lead, high),
                        point(a, high),
                        point(a, b + src_cross),
                    ],
                    point(lead, high),
                )
            } else if (a - c).abs() < f32::EPSILON {
                let lead = a + src_main.max(dst_main) + 22.;
                (
                    vec![
                        point(start, b),
                        point(lead, b),
                        point(lead, d),
                        point(c + dst_main, d),
                    ],
                    point(lead, median_cross),
                )
            } else if ranks[edge.to] != ranks[edge.from] + 1 {
                let gutter = if median_cross < cross_max / 2. {
                    lane
                } else {
                    cross_max - lane
                };
                let lead = start + 19. * sign;
                let arrive = end - 19. * sign;
                (
                    vec![
                        point(start, b),
                        point(lead, b),
                        point(lead, gutter),
                        point(arrive, gutter),
                        point(arrive, d),
                        point(end, d),
                    ],
                    point((lead + arrive) / 2., gutter),
                )
            } else {
                (
                    vec![
                        point(start, b),
                        point(middle, b),
                        point(middle, d),
                        point(end, d),
                    ],
                    point(middle, median_cross),
                )
            };
            PlacedEdge {
                edge,
                path,
                label_at,
            }
        })
        .collect();
    let dimensions = point(main_max, cross_max);
    Ok(Scene {
        kind: SceneKind::Flowchart,
        width: dimensions.x,
        height: dimensions.y,
        nodes,
        edges,
        lifelines: Vec::new(),
        notes: Vec::new(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn supports_shapes_chains_quotes_directions_and_back_edges() {
        let sample = "%% A static flow\nflowchart LR; A([Start]) --> B{\"Valid; [local]?\"} -->|Yes| C((Done))\nB -.->|Retry| A\nC --- D(Manual)";
        let scene = compile(sample, false).unwrap();
        assert_eq!(scene.nodes.len(), 4);
        assert_eq!(scene.edges.len(), 4);
        assert_eq!(scene.nodes[0].node.shape, Shape::Stadium);
        assert_eq!(scene.nodes[1].node.shape, Shape::Decision);
        assert_eq!(scene.nodes[1].node.title, "Valid; [local]?");
        assert_eq!(scene.nodes[2].node.shape, Shape::Circle);
        assert_eq!(scene.nodes[3].node.shape, Shape::Rounded);
        assert!(scene.nodes[0].center.x < scene.nodes[1].center.x);
        assert_eq!(scene.edges[1].edge.title.as_deref(), Some("Yes"));
        assert_eq!(scene.edges[2].edge.link, Link::Dashed);
        assert!(scene.edges[2].path.len() > 4);
        for (dir, sign, horizontal) in [
            ("TD", 1., false),
            ("TB", 1., false),
            ("BT", -1., false),
            ("LR", 1., true),
            ("RL", -1., true),
        ] {
            let scene = compile(&format!("graph {dir}\nA-->B\nB-->B"), false).unwrap();
            let a = scene.nodes[0].center;
            let b = scene.nodes[1].center;
            assert_eq!(
                if horizontal {
                    (b.x - a.x).signum()
                } else {
                    (b.y - a.y).signum()
                },
                sign
            );
            assert!(scene.edges[1].path.len() > 4);
        }
    }

    #[test]
    fn rejects_unrecognized_diagrams_directives_and_actionable_syntax() {
        for source in [
            "---\nconfig: {}\n---\nflowchart TD\nA-->B",
            "classDiagram\nA --> B",
            "%%{init: {'theme': 'dark'}}%%\nflowchart TD\nA-->B",
            "flowchart TD\nA-->B\nclick A \"https://example.invalid\"",
            "flowchart TD\nA@{img: \"file:///irrelevant\"}",
            "flowchart TD\nsubgraph Group\nA-->B\nend",
            "flowchart TD\nA:::accent",
            "flowchart TD\nA-->B\nstyle A fill:red",
            "flowchart TD\nA-->B\nlinkStyle 0 stroke-width:4px",
            "flowchart TD\nA[\"unclosed]",
        ] {
            assert!(compile(source, false).is_err(), "{source}");
        }
        let scene = compile("graph LR\nA[\"<b>just text</b>\"] --> B", false).unwrap();
        assert_eq!(scene.nodes[0].node.title, "<b>just text</b>");
    }

    #[test]
    fn exact_limits_are_accepted_when_layout_fits() {
        let heading = "flowchart LR\nA-->B\n%%";
        let maximum_bytes = format!("{heading}{}", "o".repeat(MAX_BYTES - heading.len()));
        assert_eq!(maximum_bytes.len(), MAX_BYTES);
        assert!(compile(&maximum_bytes, false).is_ok());
        assert!(compile(&format!("{maximum_bytes}x"), false).is_err());

        let mut source = "flowchart TD\n".to_string();
        let mut edge_total = 0;
        use std::fmt::Write as _;
        for row in 0..5 {
            for col in 0..6 {
                writeln!(source, "N{row}_{col}-->N{}_{col}", row + 1).unwrap();
                edge_total += 1;
            }
        }
        for col in [0, 1, 2, 3, 4, 5]
            .into_iter()
            .cycle()
            .take(MAX_EDGES - edge_total)
        {
            writeln!(source, "N0_{col}-->N1_{}", (col + 1) % 6).unwrap();
        }
        let scene = compile(&source, false).unwrap();
        assert_eq!(scene.nodes.len(), MAX_NODES);
        assert_eq!(scene.edges.len(), MAX_EDGES);
        assert!(scene.width <= MAX_CANVAS && scene.height <= MAX_CANVAS);

        let long = format!(
            "graph LR; A[{}] -->|{}| B",
            "a".repeat(MAX_NODE_LABEL),
            "b".repeat(MAX_EDGE_LABEL)
        );
        assert!(compile(&long, false).is_ok());
    }

    #[test]
    fn bounds_input_nodes_edges_labels_and_canvas_before_rendering() {
        assert!(matches!(
            compile("flowchart TD", false),
            Err(Problem::Empty)
        ));
        assert!(matches!(compile("graph TD; A", true), Err(Problem::Limits)));
        assert!(matches!(
            compile(&" ".repeat(MAX_BYTES + 1), false),
            Err(Problem::Limits)
        ));
        assert!(matches!(
            compile(
                &format!("graph TD; A[{}]", "x".repeat(MAX_NODE_LABEL + 1)),
                false
            ),
            Err(Problem::Limits)
        ));
        assert!(matches!(
            compile(
                &format!("graph TD; A -->|{}| B", "x".repeat(MAX_EDGE_LABEL + 1)),
                false
            ),
            Err(Problem::Limits)
        ));
        let source = format!("graph TD\n{}", "A-->B\n".repeat(MAX_EDGES + 1));
        assert!(matches!(compile(&source, false), Err(Problem::Limits)));
        let ids = (0..=MAX_NODES).map(|i| format!("N{i}")).collect::<Vec<_>>();
        let source = format!("graph TD\n{}", ids.join("\n"));
        assert!(matches!(compile(&source, false), Err(Problem::Limits)));
        let source = format!("graph LR; {}", ids[..MAX_NODES].join("-->"));
        assert!(matches!(compile(&source, false), Err(Problem::Limits)));
    }
}
