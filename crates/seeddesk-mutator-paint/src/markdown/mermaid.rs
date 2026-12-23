//! Bounded, local Mermaid flowcharts. See
//! `docs/agents/reference/MUTATOR_MERMAID.md` for the grammar.
//! Nothing here executes source, loads resources, or creates link targets.

use super::Metrics;
use seeddesk_ui::text_edit::wrap_offsets;
use std::cmp::Ordering;

const MAX_SOURCE: usize = 16 * 1024;
const MAX_NODES: usize = 24;
const MAX_EDGES: usize = 32;
const MAX_GROUPS: usize = 8;
const MAX_LABEL: usize = 256;
const PAD: i32 = 12;
const TITLE_DROP: i32 = 6;
/// 3-column painter backdrop padding per side + 2 columns clearance from other routes.
const CLEARANCE: i32 = 5;
const RESERVED: [&str; 8] = [
    "end",
    "subgraph",
    "direction",
    "click",
    "style",
    "class",
    "classDef",
    "linkStyle",
];

#[derive(Clone, Debug, PartialEq)]
pub struct Label {
    pub text: String,
    pub x: i32,
    pub baseline: i32,
    pub width: i32,
    /// The columns, left and right, that the whole label this row belongs to
    /// covers: its widest row's. The painter's backdrop spans them, so a
    /// route under a label of several rows stops at all of its rows alike.
    pub span: (i32, i32),
    /// What the label stands on. The painter repeats it behind the text, so a
    /// route under an edge label stops at the words.
    pub ground: Ground,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ground {
    /// The chart's own panel, which is also the inside of every node.
    Panel,
    Group,
}

#[derive(Clone, Debug, PartialEq)]
pub struct NodeBox {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

/// The titled frame around one group's nodes and the edges between them. Its
/// title is drawn as labels standing on [`Ground::Group`] at its top.
#[derive(Clone, Debug, PartialEq)]
pub struct GroupBox {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct EdgePath {
    pub points: Vec<(i32, i32)>,
    pub start_arrow: bool,
    pub end_arrow: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Diagram {
    pub width: i32,
    pub height: i32,
    /// One box per node, in the order the source first names them.
    pub nodes: Vec<NodeBox>,
    /// One route per edge, in source order.
    pub edges: Vec<EdgePath>,
    pub labels: Vec<Label>,
    /// One frame per group, in the order the source declares them.
    pub groups: Vec<GroupBox>,
    pub size: f32,
}

impl Diagram {
    pub fn retained_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            + self.nodes.capacity() * std::mem::size_of::<NodeBox>()
            + self.edges.capacity() * std::mem::size_of::<EdgePath>()
            + self
                .edges
                .iter()
                .map(|edge| edge.points.capacity() * 8)
                .sum::<usize>()
            + self.labels.capacity() * std::mem::size_of::<Label>()
            + self
                .labels
                .iter()
                .map(|label| label.text.capacity())
                .sum::<usize>()
            + self.groups.capacity() * std::mem::size_of::<GroupBox>()
    }
}

#[derive(Debug)]
struct Node {
    id: String,
    label: String,
    explicit: bool,
    group: Option<usize>,
}

#[derive(Debug)]
struct Edge {
    from: usize,
    to: usize,
    label: String,
    start_arrow: bool,
    end_arrow: bool,
}

#[derive(Debug)]
struct Group {
    id: String,
    title: String,
}

#[derive(Debug)]
struct Graph {
    nodes: Vec<Node>,
    edges: Vec<Edge>,
    groups: Vec<Group>,
    horizontal: bool,
    reverse: bool,
}

struct Parser<'a> {
    rest: &'a str,
    graph: Graph,
    open: Option<usize>,
}

impl<'a> Parser<'a> {
    fn space(&mut self) {
        self.rest = self.rest.trim_start_matches([' ', '\t', '\r']);
    }

    fn take(&mut self, prefix: &str) -> bool {
        if let Some(rest) = self.rest.strip_prefix(prefix) {
            self.rest = rest;
            true
        } else {
            false
        }
    }

    fn ends_statement(&self) -> bool {
        self.rest.is_empty() || self.rest.starts_with(['\n', ';'])
    }

    fn identifier(&self) -> Option<&'a str> {
        let count = self
            .rest
            .bytes()
            .take_while(|b| b.is_ascii_alphanumeric() || *b == b'_')
            .count();
        if count == 0 || count > 64 || self.rest.as_bytes()[0].is_ascii_digit() {
            return None;
        }
        Some(&self.rest[..count])
    }

    /// Consume `word` when it is the whole identifier the rest starts with, so
    /// `end` closes a group while `endpoint` stays a node.
    fn keyword(&mut self, word: &str) -> bool {
        if self.identifier() != Some(word) {
            return false;
        }
        self.rest = &self.rest[word.len()..];
        true
    }

    fn label(&mut self, end: &str) -> Option<String> {
        let at = self.rest.find(end)?;
        let label = &self.rest[..at];
        // Mermaid's entities, escapes and Markdown labels need their own
        // semantics, and so does every HTML tag but a line break. Reject
        // them, rather than drawing a different label.
        if label.len() > MAX_LABEL
            || label
                .chars()
                .any(|c| c.is_control() || "`&\\\"[]|".contains(c))
        {
            return None;
        }
        let label = line_breaks(label)?;
        self.rest = &self.rest[at + end.len()..];
        Some(label)
    }

    /// The `[text]` or `["text"]` a node or group may be given, `Some(None)`
    /// when it has none, and `None` when the one it has cannot be drawn.
    fn bracketed(&mut self) -> Option<Option<String>> {
        if self.take("[\"") {
            Some(Some(self.label("\"]")?))
        } else if self.take("[") {
            Some(Some(self.label("]")?))
        } else {
            Some(None)
        }
    }

    fn node(&mut self) -> Option<usize> {
        self.space();
        let id = self.identifier()?;
        // An edge to a group's own name would need the group drawn as its end.
        if RESERVED.contains(&id) || self.graph.groups.iter().any(|group| group.id == id) {
            return None;
        }
        self.rest = &self.rest[id.len()..];
        self.space();
        let label = self.bracketed()?;
        let index = if let Some(index) = self.graph.nodes.iter().position(|node| node.id == id) {
            let node = &mut self.graph.nodes[index];
            if let Some(label) = label {
                if node.explicit && node.label != label {
                    return None;
                }
                node.label = label;
                node.explicit = true;
            }
            index
        } else {
            if self.graph.nodes.len() == MAX_NODES {
                return None;
            }
            self.graph.nodes.push(Node {
                id: id.to_owned(),
                explicit: label.is_some(),
                label: label.unwrap_or_else(|| id.to_owned()),
                group: None,
            });
            self.graph.nodes.len() - 1
        };
        if let Some(open) = self.open {
            // A node two groups both mention has no one frame to stand in.
            let group = &mut self.graph.nodes[index].group;
            if group.is_some_and(|group| group != open) {
                return None;
            }
            *group = Some(open);
        }
        Some(index)
    }

    fn group(&mut self) -> Option<()> {
        // A group inside a group would need a frame inside a frame.
        if self.open.is_some() || self.graph.groups.len() == MAX_GROUPS {
            return None;
        }
        self.space();
        let id = self.identifier()?;
        if RESERVED.contains(&id)
            || self.graph.groups.iter().any(|group| group.id == id)
            || self.graph.nodes.iter().any(|node| node.id == id)
        {
            return None;
        }
        self.rest = &self.rest[id.len()..];
        self.space();
        let title = self.bracketed()?.unwrap_or_else(|| id.to_owned());
        self.space();
        if !self.ends_statement() {
            return None;
        }
        self.open = Some(self.graph.groups.len());
        self.graph.groups.push(Group {
            id: id.to_owned(),
            title,
        });
        Some(())
    }
}

/// Normalizes case-insensitive <br>/<br/>/<br /> to \n and trims row spaces to match Mermaid's
/// renderer; rejects any other < or > as unsupported markup.
fn line_breaks(source: &str) -> Option<String> {
    let mut rows = vec![];
    let mut rest = source;
    while let Some(at) = rest.find(['<', '>']) {
        let tag = rest[at..].strip_prefix('<')?;
        let after = tag
            .get(..2)
            .filter(|name| name.eq_ignore_ascii_case("br"))
            .map(|name| &tag[name.len()..])?
            .trim_start_matches(' ');
        let after = after.strip_prefix('/').unwrap_or(after).strip_prefix('>')?;
        rows.push(&rest[..at]);
        rest = after;
    }
    rows.push(rest);
    Some(
        rows.iter()
            .map(|row| row.trim_matches(' '))
            .collect::<Vec<_>>()
            .join("\n"),
    )
}

fn parse(source: &str) -> Option<Graph> {
    if source.len() > MAX_SOURCE {
        return None;
    }
    let mut parser = Parser {
        rest: source.trim(),
        graph: Graph {
            nodes: vec![],
            edges: vec![],
            groups: vec![],
            horizontal: false,
            reverse: false,
        },
        open: None,
    };
    if !(parser.take("flowchart ") || parser.take("graph ")) {
        return None;
    }
    parser.space();
    let direction = parser.rest.get(..2)?;
    match direction {
        "LR" => parser.graph.horizontal = true,
        "RL" => {
            parser.graph.horizontal = true;
            parser.graph.reverse = true;
        }
        "TB" | "TD" => {}
        "BT" => parser.graph.reverse = true,
        _ => return None,
    }
    parser.rest = &parser.rest[2..];
    // Statements cannot silently begin in the middle of the header.
    parser.space();
    if !parser.ends_statement() {
        return None;
    }
    loop {
        parser.rest = parser.rest.trim_start_matches([' ', '\t', '\r', '\n', ';']);
        if parser.rest.is_empty() {
            break;
        }
        if parser.take("%%") {
            parser.rest = parser.rest.split_once('\n').map_or("", |(_, rest)| rest);
            continue;
        }
        if parser.keyword("subgraph") {
            parser.group()?;
            continue;
        }
        if parser.keyword("end") {
            parser.space();
            if parser.open.take().is_none() || !parser.ends_statement() {
                return None;
            }
            continue;
        }
        let mut from = parser.node()?;
        loop {
            parser.space();
            if parser.ends_statement() {
                break;
            }
            let (start_arrow, end_arrow) = if parser.take("<-->") {
                (true, true)
            } else if parser.take("-->") {
                (false, true)
            } else if parser.take("<--") {
                (true, false)
            } else if parser.take("---") {
                (false, false)
            } else {
                return None;
            };
            parser.space();
            let label = if parser.take("|") {
                parser.label("|")?
            } else {
                String::new()
            };
            let to = parser.node()?;
            if from == to || parser.graph.edges.len() == MAX_EDGES {
                return None;
            }
            parser.graph.edges.push(Edge {
                from,
                to,
                label,
                start_arrow,
                end_arrow,
            });
            from = to;
        }
    }
    // A group left open, a group holding no node, and an edge leaving its
    // group all say something these frames cannot draw.
    if parser.open.is_some() {
        return None;
    }
    let graph = parser.graph;
    let empty =
        (0..graph.groups.len()).any(|g| graph.nodes.iter().all(|node| node.group != Some(g)));
    let leaving = graph
        .edges
        .iter()
        .any(|edge| graph.nodes[edge.from].group != graph.nodes[edge.to].group);
    (!graph.nodes.is_empty() && !empty && !leaving).then_some(graph)
}

/// A layered graph, interpreting the written left-to-right node order as the
/// layout relation even for bidirectional arrows. Cycles and edges skipping a
/// layer stay source: this small router cannot draw them without node crossings.
fn ranks(graph: &Graph) -> Option<Vec<usize>> {
    let count = graph.nodes.len();
    let mut rank = vec![0; count];
    let mut remaining = vec![0; count];
    for edge in &graph.edges {
        remaining[edge.to] += 1;
    }
    let mut done = vec![false; count];
    for _ in 0..count {
        let node = (0..count).find(|&n| !done[n] && remaining[n] == 0)?;
        done[node] = true;
        for edge in graph.edges.iter().filter(|edge| edge.from == node) {
            rank[edge.to] = rank[edge.to].max(rank[node] + 1);
            remaining[edge.to] -= 1;
        }
    }
    graph
        .edges
        .iter()
        .all(|edge| rank[edge.to] == rank[edge.from] + 1)
        .then_some(rank)
}

/// Sentinel inserted after hyphens for wrap_offsets and stripped afterward so compound words break
/// at hyphens.
const HYPHEN_BREAK: char = '\u{200A}';

fn hyphen_breaks(text: &str) -> String {
    let mut breakable = String::with_capacity(text.len());
    let mut characters = text.chars().peekable();
    let mut previous = None;
    while let Some(character) = characters.next() {
        breakable.push(character);
        if character == '-'
            && previous.is_some_and(char::is_alphanumeric)
            && characters.peek().is_some_and(|next| next.is_alphanumeric())
        {
            breakable.push(HYPHEN_BREAK);
        }
        previous = Some(character);
    }
    breakable
}

fn wrapped(text: &str, width: i32, metrics: &Metrics<'_>) -> Vec<String> {
    let breakable = hyphen_breaks(text);
    wrap_offsets(&breakable, width.max(1) as f32, |c| {
        if c == HYPHEN_BREAK {
            0.0
        } else {
            (metrics.advance)(c, metrics.size)
        }
    })
    .into_iter()
    .map(|range| {
        breakable[range]
            .replace(HYPHEN_BREAK, "")
            .trim_end()
            .to_owned()
    })
    .collect()
}

fn measured(text: &str, metrics: &Metrics<'_>) -> i32 {
    metrics.measure(text, metrics.size).ceil() as i32
}

fn widest(text: &str, metrics: &Metrics<'_>) -> i32 {
    text.split('\n')
        .map(|row| measured(row, metrics))
        .max()
        .unwrap_or(0)
}

fn broken_words(text: &str, width: i32, metrics: &Metrics<'_>) -> usize {
    hyphen_breaks(text)
        .split(char::is_whitespace)
        .filter(|word| measured(word, metrics) > width)
        .count()
}

/// Prefer the requested direction. A wide horizontal graph uses a clearly
/// labelled vertical arrangement at narrow widths; font size never shrinks.
pub fn layout(source: &str, width: i32, metrics: &Metrics<'_>) -> Option<Diagram> {
    let graph = parse(source)?;
    let rank = ranks(&graph)?;
    if graph.horizontal {
        if let Some(diagram) = arrange(&graph, &rank, width, metrics, true) {
            return Some(diagram);
        }
    }
    arrange(&graph, &rank, width, metrics, false)
}

/// Everything placed so far, each node and edge beside the index the graph
/// knows it by.
#[derive(Default)]
struct Placed {
    nodes: Vec<(usize, NodeBox)>,
    edges: Vec<(usize, EdgePath)>,
    groups: Vec<(usize, GroupBox)>,
    labels: Vec<Label>,
}

impl Placed {
    fn add(&mut self, other: Placed, dx: i32, dy: i32) {
        self.nodes
            .extend(other.nodes.into_iter().map(|(index, node)| {
                (
                    index,
                    NodeBox {
                        x: node.x + dx,
                        y: node.y + dy,
                        ..node
                    },
                )
            }));
        self.edges
            .extend(other.edges.into_iter().map(|(index, mut edge)| {
                for point in &mut edge.points {
                    *point = (point.0 + dx, point.1 + dy);
                }
                (index, edge)
            }));
        self.groups
            .extend(other.groups.into_iter().map(|(index, group)| {
                (
                    index,
                    GroupBox {
                        x: group.x + dx,
                        y: group.y + dy,
                        ..group
                    },
                )
            }));
        self.labels
            .extend(other.labels.into_iter().map(|label| Label {
                x: label.x + dx,
                baseline: label.baseline + dy,
                span: (label.span.0 + dx, label.span.1 + dx),
                ..label
            }));
    }
}

/// One group's nodes, or every node of a chart without groups, laid out in
/// coordinates of its own, with at least `PAD` clear on every side.
struct Block {
    width: i32,
    height: i32,
    broken_words: usize,
    placed: Placed,
}

fn arrange(
    graph: &Graph,
    rank: &[usize],
    width: i32,
    metrics: &Metrics<'_>,
    horizontal: bool,
) -> Option<Diagram> {
    let width = width.min(4096);
    if width < 140 {
        return None;
    }
    let (line_height, baseline) = (metrics.line_box)(metrics.size);
    let heading = if graph.horizontal && !horizontal {
        "Flowchart · stacked to fit"
    } else {
        "Flowchart"
    };
    let heading_rows = wrapped(heading, width - PAD * 2, metrics);
    let heading_width = heading_rows
        .iter()
        .map(|row| measured(row, metrics))
        .max()?;
    let top = heading_rows.len() as i32 * line_height + PAD * 2;
    let mut placed = Placed::default();
    let (mut diagram_width, height) = if graph.groups.is_empty() {
        let every: Vec<usize> = (0..graph.nodes.len()).collect();
        let block = if horizontal {
            lay_block(graph, rank, &every, width, metrics, true, Ground::Panel)?
        } else {
            lay_vertical(graph, rank, &every, width, metrics, Ground::Panel)?
        };
        let size = (block.width, top + block.height);
        placed.add(block.placed, 0, top);
        size
    } else {
        // A vertical chart sets its groups beside one another while every
        // word still fits whole there, and stacks them otherwise.
        let beside = (!horizontal)
            .then(|| frame_groups(graph, rank, width, top, metrics, horizontal, true))
            .flatten();
        let (framed, size) = match beside {
            Some(beside) => beside,
            None => frame_groups(graph, rank, width, top, metrics, horizontal, false)?,
        };
        placed.add(framed, 0, 0);
        size
    };
    diagram_width = diagram_width.max(heading_width + PAD * 2);
    if diagram_width > width {
        return None;
    }
    let mut labels: Vec<Label> = heading_rows
        .into_iter()
        .enumerate()
        .map(|(row, text)| {
            let width = measured(&text, metrics);
            Label {
                text,
                x: PAD,
                baseline: PAD + baseline + row as i32 * line_height,
                width,
                span: (PAD, PAD + width),
                ground: Ground::Panel,
            }
        })
        .collect();
    labels.append(&mut placed.labels);
    placed.nodes.sort_by_key(|(index, _)| *index);
    placed.edges.sort_by_key(|(index, _)| *index);
    placed.groups.sort_by_key(|(index, _)| *index);
    Some(Diagram {
        width: diagram_width,
        height,
        nodes: placed.nodes.into_iter().map(|(_, node)| node).collect(),
        edges: placed.edges.into_iter().map(|(_, edge)| edge).collect(),
        labels,
        groups: placed.groups.into_iter().map(|(_, group)| group).collect(),
        size: metrics.size,
    })
}

/// Lays out each group in a titled frame below the heading at `top` (side by side when `beside`,
/// else stacked) plus ungrouped nodes without a frame; returns placed items and total (width,
/// height).
fn frame_groups(
    graph: &Graph,
    rank: &[usize],
    width: i32,
    top: i32,
    metrics: &Metrics<'_>,
    horizontal: bool,
    beside: bool,
) -> Option<(Placed, (i32, i32))> {
    let (line_height, baseline) = (metrics.line_box)(metrics.size);
    let mut sets: Vec<(Option<usize>, Vec<usize>)> = (0..graph.groups.len())
        .map(Some)
        .chain([None])
        .map(|group| {
            let members: Vec<usize> = (0..graph.nodes.len())
                .filter(|&n| graph.nodes[n].group == group)
                .collect();
            (group, members)
        })
        .filter(|(_, members)| !members.is_empty())
        .collect();
    sets.sort_by_key(|(_, members)| members[0]);
    let inner = width - PAD * 2;
    let count = sets.len() as i32;
    // Beside one another, each set takes a share of the width in proportion
    // to the widest of its layers.
    let weights: Vec<i32> = sets
        .iter()
        .map(|(_, members)| {
            let mut layers = vec![0; graph.nodes.len()];
            for &n in members {
                layers[rank[n]] += 1;
            }
            layers.into_iter().max().unwrap_or(1)
        })
        .collect();
    let room = inner - PAD * (count - 1);
    let total: i32 = weights.iter().sum();
    let mut given = 0;
    let mut laid = vec![];
    for (index, ((group, members), weight)) in sets.iter().zip(&weights).enumerate() {
        let share = if !beside {
            inner
        } else if index as i32 == count - 1 {
            room - given
        } else {
            room * weight / total
        };
        given += share;
        let ground = if group.is_some() {
            Ground::Group
        } else {
            Ground::Panel
        };
        // Beside one another, a group keeps its layers side by side; only
        // a group with the width to itself may fall back to one column.
        let block = if horizontal || beside {
            lay_block(graph, rank, members, share, metrics, horizontal, ground)?
        } else {
            lay_vertical(graph, rank, members, share, metrics, ground)?
        };
        let title = group.map_or_else(Vec::new, |g| {
            wrapped(&graph.groups[g].title, share - PAD * 2, metrics)
        });
        let broken = block.broken_words
            + group.map_or(0, |g| {
                broken_words(&graph.groups[g].title, share - PAD * 2, metrics)
            });
        if beside && broken > 0 {
            return None;
        }
        laid.push((*group, block, title));
    }
    // A frame is as wide as its block and its title need. Frames stacked in
    // a horizontal chart all take the widest one's width, so they line up.
    let mut frames: Vec<i32> = laid
        .iter()
        .map(|(_, block, title)| {
            title
                .iter()
                .map(|row| measured(row, metrics) + PAD * 2)
                .fold(block.width, i32::max)
        })
        .collect();
    if horizontal {
        let widest = frames.iter().copied().max()?;
        frames.fill(widest);
    }
    let drop = |title: &[String]| {
        if title.is_empty() {
            0
        } else {
            TITLE_DROP + title.len() as i32 * line_height
        }
    };
    let row_height = laid
        .iter()
        .map(|(_, block, title)| drop(title) + block.height)
        .max()?;
    let stack_width = frames.iter().copied().max()? + PAD * 2;
    let mut placed = Placed::default();
    let (mut x, mut y) = (PAD, top);
    for ((group, block, title), frame) in laid.into_iter().zip(frames) {
        if frame > inner {
            return None;
        }
        let height = if beside {
            row_height
        } else {
            drop(&title) + block.height
        };
        if let Some(group) = group {
            placed.groups.push((
                group,
                GroupBox {
                    x,
                    y,
                    width: frame,
                    height,
                },
            ));
        }
        for (row, text) in title
            .iter()
            .enumerate()
            .filter(|(_, text)| !text.is_empty())
        {
            let measured = measured(text, metrics);
            let left = x + (frame - measured) / 2;
            placed.labels.push(Label {
                text: text.clone(),
                x: left,
                baseline: y + TITLE_DROP + baseline + row as i32 * line_height,
                width: measured,
                span: (left, left + measured),
                ground: Ground::Group,
            });
        }
        placed.add(
            block.placed,
            x + (frame - block.width) / 2,
            y + drop(&title),
        );
        if beside {
            x += frame + PAD;
        } else {
            y += height + PAD;
        }
    }
    let size = match (beside, horizontal) {
        (true, _) => (width, y + row_height + PAD),
        (false, true) => (stack_width, y),
        (false, false) => (width, y),
    };
    Some((placed, size))
}

/// A vertical block with its layers side by side while every word of every
/// label fits whole there, and otherwise in whichever of that and one column
/// breaks fewer words.
fn lay_vertical(
    graph: &Graph,
    rank: &[usize],
    members: &[usize],
    width: i32,
    metrics: &Metrics<'_>,
    ground: Ground,
) -> Option<Block> {
    let layers = lay_block(graph, rank, members, width, metrics, false, ground);
    if layers.as_ref().is_some_and(|block| block.broken_words == 0) {
        return layers;
    }
    match (
        layers,
        lay_column(graph, rank, members, width, metrics, ground),
    ) {
        (Some(layers), Some(column)) if column.broken_words < layers.broken_words => Some(column),
        (layers, column) => layers.or(column),
    }
}

/// The widest stretch of a lane from `start` to `end` that keeps `CLEARANCE`
/// from every other route crossing the lane at `cuts`, and still meets the
/// run `low..=high` the edge's own route takes along it.
fn free_stretch(
    mut cuts: Vec<i32>,
    (start, end): (i32, i32),
    (low, high): (i32, i32),
) -> Option<(i32, i32)> {
    cuts.sort_unstable();
    let mut from = start;
    let mut free = vec![];
    for cut in cuts {
        free.push((from, (cut - CLEARANCE).min(end)));
        from = from.max(cut + CLEARANCE);
    }
    free.push((from, end));
    free.into_iter()
        .filter(|&(from, to)| from < to && from <= high && to >= low)
        .max_by_key(|&(from, to)| to - from)
}

/// Set an edge label's rows centered on `lane`, inside `stretch`, as near the
/// middle of the run `low..=high` its route takes along that lane as the
/// stretch allows. Every row's backdrop spans the widest row, so a route
/// under the label stops at all of its rows alike.
#[allow(clippy::too_many_arguments)]
fn lane_label(
    rows: &[String],
    stretch: (i32, i32),
    (low, high): (i32, i32),
    lane: i32,
    ground: Ground,
    metrics: &Metrics<'_>,
    labels: &mut Vec<Label>,
) -> Option<()> {
    let (line_height, baseline) = (metrics.line_box)(metrics.size);
    let text_width = rows
        .iter()
        .map(|row| measured(row, metrics))
        .max()
        .unwrap_or(0);
    if text_width > stretch.1 - stretch.0 {
        return None;
    }
    let (low, high) = (low.max(stretch.0), high.min(stretch.1));
    let left = ((low + high) / 2 - text_width / 2).clamp(stretch.0, stretch.1 - text_width);
    for (i, text) in rows.iter().enumerate() {
        if text.is_empty() {
            continue;
        }
        let measured = measured(text, metrics);
        labels.push(Label {
            text: text.clone(),
            x: left + (text_width - measured) / 2,
            baseline: lane - rows.len() as i32 * line_height / 2
                + baseline
                + i as i32 * line_height,
            width: measured,
            span: (left, left + text_width),
            ground,
        });
    }
    Some(())
}

fn node_label(
    rows: &[String],
    node: &NodeBox,
    metrics: &Metrics<'_>,
    labels: &mut Vec<Label>,
) -> Option<()> {
    let (line_height, baseline) = (metrics.line_box)(metrics.size);
    for (i, text) in rows.iter().enumerate() {
        let measured = measured(text, metrics);
        if measured > node.width - PAD {
            return None;
        }
        if text.is_empty() {
            continue;
        }
        let x = node.x + (node.width - measured) / 2;
        labels.push(Label {
            text: text.clone(),
            x,
            baseline: node.y
                + (node.height - rows.len() as i32 * line_height) / 2
                + baseline
                + i as i32 * line_height,
            width: measured,
            span: (x, x + measured),
            ground: Ground::Panel,
        });
    }
    Some(())
}

/// A block's layers side by side across the chart, each layer's nodes in the
/// order the source first names them.
fn lay_block(
    graph: &Graph,
    rank: &[usize],
    members: &[usize],
    width: i32,
    metrics: &Metrics<'_>,
    horizontal: bool,
    ground: Ground,
) -> Option<Block> {
    let line_height = (metrics.line_box)(metrics.size).0;
    let levels = members.iter().map(|&n| rank[n]).max()? + 1;
    let layers: Vec<Vec<usize>> = (0..levels)
        .map(|r| members.iter().copied().filter(|&n| rank[n] == r).collect())
        .collect();
    let max_layer = layers.iter().map(Vec::len).max()?;
    // No edge leaves its group, so an edge starting here ends here too.
    let edges: Vec<usize> = (0..graph.edges.len())
        .filter(|&e| members.contains(&graph.edges[e].from))
        .collect();
    let node_widths: Vec<i32> = layers
        .iter()
        .map(|layer| {
            if horizontal {
                layer
                    .iter()
                    .map(|&n| widest(&graph.nodes[n].label, metrics) + PAD * 2)
                    .max()
                    .unwrap_or(72)
                    .clamp(72, 180)
            } else {
                ((width - PAD * 2) / max_layer as i32 - PAD).min(240)
            }
        })
        .collect();
    if node_widths.iter().any(|width| *width < 72) {
        return None;
    }
    let mut broken = 0;
    let mut node_text = vec![Vec::new(); graph.nodes.len()];
    for &n in members {
        let room = node_widths[rank[n]] - PAD * 2;
        broken += broken_words(&graph.nodes[n].label, room, metrics);
        node_text[n] = wrapped(&graph.nodes[n].label, room, metrics);
    }
    let node_height =
        members.iter().map(|&n| node_text[n].len()).max()? as i32 * line_height + PAD * 2;
    let edge_layers: Vec<Vec<usize>> = (0..levels)
        .map(|r| {
            edges
                .iter()
                .copied()
                .filter(|&e| rank[graph.edges[e].from] == r)
                .collect()
        })
        .collect();
    let max_edges = edge_layers.iter().map(Vec::len).max().unwrap_or(0);
    let mut edge_text = vec![Vec::new(); graph.edges.len()];
    // A horizontal chart's labels stand in columns of their own between the
    // layers, where nothing else is drawn, as wide as its widest label needs.
    // A vertical chart's may take at most this much of a lane.
    let label_width = if horizontal {
        edges
            .iter()
            .map(|&e| widest(&graph.edges[e].label, metrics))
            .max()
            .unwrap_or(0)
            .clamp(1, 132)
    } else {
        (width - PAD * 4).min(220)
    };
    if horizontal {
        for &e in &edges {
            broken += broken_words(&graph.edges[e].label, label_width, metrics);
            edge_text[e] = wrapped(&graph.edges[e].label, label_width, metrics);
        }
    }
    // Places each node at the center of its layer slot; vertical charts already know their
    // cross-axis width, while horizontal charts defer cross-axis height until label heights are
    // known from column widths.
    let slot_center = |n: usize, cross: i32| {
        let layer = &layers[rank[n]];
        let slot = layer.iter().position(|&id| id == n).unwrap_or(0) as i32;
        cross * (slot * 2 + 1) / (layer.len() as i32 * 2)
    };
    let node_cross = |n: usize, cross: i32| -> (i32, i32) {
        // The node's first column or row across the chart, and its extent.
        if horizontal {
            (
                PAD / 2 + slot_center(n, cross) - node_height / 2,
                node_height,
            )
        } else {
            let width = node_widths[rank[n]];
            (PAD + slot_center(n, cross) - width / 2, width)
        }
    };
    // Edges sharing one side of a node meet it at points spread evenly
    // along that side, in the order of the nodes at their other ends, so two
    // arrows into one node never share a tip.
    let port = |e: usize, outgoing: bool, cross: i32| -> i32 {
        let ends = |o: usize| {
            let edge = &graph.edges[o];
            if outgoing {
                (edge.from, edge.to)
            } else {
                (edge.to, edge.from)
            }
        };
        let node = ends(e).0;
        let mut sharing: Vec<usize> = edges
            .iter()
            .copied()
            .filter(|&o| ends(o).0 == node)
            .collect();
        sharing.sort_by_key(|&o| (slot_center(ends(o).1, cross), o));
        let k = sharing.iter().position(|&o| o == e).unwrap_or(0) as i32;
        let (start, extent) = node_cross(node, cross);
        start + extent * (k + 1) / (sharing.len() as i32 + 1)
    };
    let vertical_cross = width - PAD * 2;
    let mut stretches = vec![(PAD, width - PAD); graph.edges.len()];
    if !horizontal {
        // Every column of a vertical chart is known before any of its rows,
        // so each label is wrapped to the stretch of its own lane that no
        // other route crosses on its way down.
        for gap in &edge_layers {
            for (slot, &e) in gap.iter().enumerate() {
                if graph.edges[e].label.is_empty() {
                    continue;
                }
                let cuts = gap
                    .iter()
                    .enumerate()
                    .filter_map(|(other, &o)| match other.cmp(&slot) {
                        // A later lane's route leaves its source through this
                        // lane's band, and an earlier one's reaches its target.
                        Ordering::Greater => Some(port(o, true, vertical_cross)),
                        Ordering::Less => Some(port(o, false, vertical_cross)),
                        Ordering::Equal => None,
                    })
                    .collect();
                let source = port(e, true, vertical_cross);
                let target = port(e, false, vertical_cross);
                let (from, to) = free_stretch(
                    cuts,
                    (PAD, width - PAD),
                    (source.min(target), source.max(target)),
                )?;
                let room = (to - from).min(label_width);
                broken += broken_words(&graph.edges[e].label, room, metrics);
                edge_text[e] = wrapped(&graph.edges[e].label, room, metrics);
                stretches[e] = (from, to);
            }
        }
    }
    let label_height = edges
        .iter()
        .map(|&e| edge_text[e].len())
        .max()
        .unwrap_or(1)
        .max(1) as i32
        * line_height
        + 12;
    let cross = if horizontal {
        (max_layer as i32 * (node_height + PAD)).max(max_edges as i32 * label_height)
    } else {
        vertical_cross
    };
    let mut positions = vec![0; levels];
    let mut axis = PAD;
    for r in 0..levels {
        positions[r] = axis;
        axis += if horizontal {
            node_widths[r]
        } else {
            node_height
        };
        if r + 1 < levels {
            axis += if horizontal {
                label_width + PAD * 4 + edge_layers[r].len() as i32 * 8
            } else {
                edge_layers[r].len() as i32 * label_height + PAD * 2
            };
        }
    }
    let (block_width, block_height) = if horizontal {
        (axis + PAD, cross + PAD)
    } else {
        (width, axis + PAD)
    };
    if block_width > width {
        return None;
    }
    let mut placed = Placed::default();
    let mut boxes = vec![None; graph.nodes.len()];
    for &n in members {
        let r = rank[n];
        let node_width = node_widths[r];
        let axis_pos = if graph.reverse {
            axis - positions[r] - if horizontal { node_width } else { node_height } + PAD
        } else {
            positions[r]
        };
        let (start, _) = node_cross(n, cross);
        let (x, y) = if horizontal {
            (axis_pos, start)
        } else {
            (start, axis_pos)
        };
        let node = NodeBox {
            x,
            y,
            width: node_width,
            height: node_height,
        };
        node_label(&node_text[n], &node, metrics, &mut placed.labels)?;
        boxes[n] = Some(node.clone());
        placed.nodes.push((n, node));
    }
    let forward = !graph.reverse;
    for gap in &edge_layers {
        for (slot, &e) in gap.iter().enumerate() {
            let edge = &graph.edges[e];
            let a = boxes[edge.from].as_ref()?;
            let b = boxes[edge.to].as_ref()?;
            let slot = slot as i32;
            let source = port(e, true, cross);
            let target = port(e, false, cross);
            let (points, run, lane, stretch) = if horizontal {
                let sx = a.x + if forward { a.width } else { 0 };
                let tx = b.x + if forward { 0 } else { b.width };
                let sign = if forward { 1 } else { -1 };
                let near = sx + sign * (PAD + slot * 4);
                let far = tx - sign * (PAD + slot * 4);
                let lane = PAD / 2 + cross * (slot * 2 + 1) / (gap.len() as i32 * 2);
                (
                    vec![
                        (sx, source),
                        (near, source),
                        (near, lane),
                        (far, lane),
                        (far, target),
                        (tx, target),
                    ],
                    (sx.min(tx), sx.max(tx)),
                    lane,
                    (PAD, block_width - PAD),
                )
            } else {
                let sy = a.y + if forward { a.height } else { 0 };
                let ty = b.y + if forward { 0 } else { b.height };
                let lane = if forward {
                    sy + PAD + slot * label_height + label_height / 2
                } else {
                    sy - PAD - slot * label_height - label_height / 2
                };
                (
                    vec![(source, sy), (source, lane), (target, lane), (target, ty)],
                    (source.min(target), source.max(target)),
                    lane,
                    stretches[e],
                )
            };
            lane_label(
                &edge_text[e],
                stretch,
                run,
                lane,
                ground,
                metrics,
                &mut placed.labels,
            )?;
            placed.edges.push((
                e,
                EdgePath {
                    points,
                    start_arrow: edge.start_arrow,
                    end_arrow: edge.end_arrow,
                },
            ));
        }
    }
    if !routes_stay_apart(placed.edges.iter().map(|(_, edge)| edge)) {
        return None;
    }
    Some(Block {
        width: block_width,
        height: block_height,
        broken_words: broken,
        placed,
    })
}

/// One lane of a gap between two rows of a column: the edge it carries, the
/// columns its route takes above and below the lane, and whether its label
/// stands there.
struct Lane {
    edge: usize,
    above: i32,
    below: i32,
    /// Whether the edge leaves its source by this lane, its label with it.
    leaves: bool,
    arrives: bool,
}

/// Single-column fallback for narrow vertical blocks: adjacent edges route directly in the gap,
/// while multi-row edges exit into the gap below (where their label sits), run down a dedicated
/// right-side lane past intermediate rows, and re-enter above the target.
fn lay_column(
    graph: &Graph,
    rank: &[usize],
    members: &[usize],
    width: i32,
    metrics: &Metrics<'_>,
    ground: Ground,
) -> Option<Block> {
    let line_height = (metrics.line_box)(metrics.size).0;
    let mut rows = members.to_vec();
    rows.sort_by_key(|&n| (rank[n], n));
    let mut row_of = vec![0; graph.nodes.len()];
    for (row, &n) in rows.iter().enumerate() {
        row_of[n] = row;
    }
    let edges: Vec<usize> = (0..graph.edges.len())
        .filter(|&e| members.contains(&graph.edges[e].from))
        .collect();
    let span = |e: usize| row_of[graph.edges[e].to] - row_of[graph.edges[e].from];
    // Longer edges take the lanes further out, so shorter ones nest inside.
    let mut long: Vec<usize> = edges.iter().copied().filter(|&e| span(e) > 1).collect();
    long.sort_by_key(|&e| (span(e), e));
    let lanes_width = if long.is_empty() {
        0
    } else {
        PAD + (long.len() as i32 - 1) * 6
    };
    let node_width = (width - PAD * 2 - lanes_width).min(240);
    if node_width < 72 {
        return None;
    }
    let left = (width - node_width - lanes_width) / 2;
    let lane_x = |e: usize| {
        left + node_width + PAD + long.iter().position(|&o| o == e).unwrap_or(0) as i32 * 6
    };
    let room = node_width - PAD * 2;
    let mut broken = 0;
    let mut node_text = vec![Vec::new(); graph.nodes.len()];
    for &n in members {
        broken += broken_words(&graph.nodes[n].label, room, metrics);
        node_text[n] = wrapped(&graph.nodes[n].label, room, metrics);
    }
    let node_height = |n: usize| node_text[n].len() as i32 * line_height + PAD * 2;
    // Where an edge meets a node: along its bottom for edges leaving it and
    // its top for edges reaching it, those to or from a neighbouring row
    // first, then the longer ones by the row at their other end.
    let port = |e: usize, outgoing: bool| {
        let ends = |o: usize| {
            let edge = &graph.edges[o];
            if outgoing {
                (edge.from, edge.to)
            } else {
                (edge.to, edge.from)
            }
        };
        let node = ends(e).0;
        let mut sharing: Vec<usize> = edges
            .iter()
            .copied()
            .filter(|&o| ends(o).0 == node)
            .collect();
        sharing.sort_by_key(|&o| (span(o) > 1, row_of[ends(o).1], o));
        let k = sharing.iter().position(|&o| o == e).unwrap_or(0) as i32;
        left + node_width * (k + 1) / (sharing.len() as i32 + 1)
    };
    // Orders gap lanes top-to-bottom as leaving -> adjacent -> arriving; because routes enter a
    // lane from above and exit below, this keeps leaving and arriving segments from colliding.
    let gaps: Vec<Vec<Lane>> = (0..rows.len().saturating_sub(1))
        .map(|gap| {
            let mut leaving: Vec<Lane> = long
                .iter()
                .filter(|&&e| row_of[graph.edges[e].from] == gap)
                .map(|&e| Lane {
                    edge: e,
                    above: port(e, true),
                    below: lane_x(e),
                    leaves: true,
                    arrives: false,
                })
                .collect();
            leaving.sort_by_key(|lane| std::cmp::Reverse(lane.above));
            let next: Vec<Lane> = edges
                .iter()
                .filter(|&&e| row_of[graph.edges[e].from] == gap && span(e) == 1)
                .map(|&e| Lane {
                    edge: e,
                    above: port(e, true),
                    below: port(e, false),
                    leaves: true,
                    arrives: true,
                })
                .collect();
            let mut arriving: Vec<Lane> = long
                .iter()
                .filter(|&&e| row_of[graph.edges[e].to] == gap + 1)
                .map(|&e| Lane {
                    edge: e,
                    above: lane_x(e),
                    below: port(e, false),
                    leaves: false,
                    arrives: true,
                })
                .collect();
            arriving.sort_by_key(|lane| lane.below);
            leaving.into_iter().chain(next).chain(arriving).collect()
        })
        .collect();
    let column = (left, left + node_width);
    let mut texts: Vec<Vec<Vec<String>>> = vec![];
    let mut stretches: Vec<Vec<(i32, i32)>> = vec![];
    for gap in &gaps {
        let mut gap_texts = vec![];
        let mut gap_stretches = vec![];
        for (index, lane) in gap.iter().enumerate() {
            let label = &graph.edges[lane.edge].label;
            if !lane.leaves || label.is_empty() {
                gap_texts.push(vec![]);
                gap_stretches.push(column);
                continue;
            }
            let cuts = gap
                .iter()
                .enumerate()
                .filter_map(|(other, crossing)| match other.cmp(&index) {
                    Ordering::Greater => Some(crossing.above),
                    Ordering::Less => Some(crossing.below),
                    Ordering::Equal => None,
                })
                .collect();
            let (from, to) = free_stretch(
                cuts,
                column,
                (lane.above.min(lane.below), lane.above.max(lane.below)),
            )?;
            broken += broken_words(label, to - from, metrics);
            gap_texts.push(wrapped(label, to - from, metrics));
            gap_stretches.push((from, to));
        }
        texts.push(gap_texts);
        stretches.push(gap_stretches);
    }
    // Rows and lanes from the top; a reversed chart is the same column
    // turned upside down, its labels still read top to bottom.
    let mut tops = vec![];
    let mut lanes: Vec<Vec<i32>> = vec![];
    let mut y = PAD;
    for (row, &n) in rows.iter().enumerate() {
        tops.push(y);
        y += node_height(n);
        if let Some(gap_texts) = texts.get(row) {
            y += PAD;
            let mut gap_lanes = vec![];
            for text in gap_texts {
                let height = text.len() as i32 * line_height + 12;
                gap_lanes.push(y + height / 2);
                y += height;
            }
            lanes.push(gap_lanes);
            y += PAD;
        }
    }
    let height = y + PAD;
    let flip = |y: i32| if graph.reverse { height - y } else { y };
    let mut placed = Placed::default();
    let mut boxes = vec![None; graph.nodes.len()];
    for (row, &n) in rows.iter().enumerate() {
        let top = if graph.reverse {
            height - tops[row] - node_height(n)
        } else {
            tops[row]
        };
        let node = NodeBox {
            x: left,
            y: top,
            width: node_width,
            height: node_height(n),
        };
        node_label(&node_text[n], &node, metrics, &mut placed.labels)?;
        boxes[n] = Some(node.clone());
        placed.nodes.push((n, node));
    }
    let mut leaves = vec![None; graph.edges.len()];
    let mut arrives = vec![None; graph.edges.len()];
    for (g, gap) in gaps.iter().enumerate() {
        for (index, lane) in gap.iter().enumerate() {
            let y = flip(lanes[g][index]);
            if lane.arrives {
                arrives[lane.edge] = Some(y);
            }
            if !lane.leaves {
                continue;
            }
            leaves[lane.edge] = Some(y);
            lane_label(
                &texts[g][index],
                stretches[g][index],
                (lane.above.min(lane.below), lane.above.max(lane.below)),
                y,
                ground,
                metrics,
                &mut placed.labels,
            )?;
        }
    }
    for &e in &edges {
        let edge = &graph.edges[e];
        let (a, b) = (boxes[edge.from].as_ref()?, boxes[edge.to].as_ref()?);
        let (sy, ty) = if graph.reverse {
            (a.y, b.y + b.height)
        } else {
            (a.y + a.height, b.y)
        };
        let (source, target) = (port(e, true), port(e, false));
        let (leave, arrive) = (leaves[e]?, arrives[e]?);
        let points = if span(e) == 1 {
            vec![(source, sy), (source, leave), (target, leave), (target, ty)]
        } else {
            let lane = lane_x(e);
            vec![
                (source, sy),
                (source, leave),
                (lane, leave),
                (lane, arrive),
                (target, arrive),
                (target, ty),
            ]
        };
        placed.edges.push((
            e,
            EdgePath {
                points,
                start_arrow: edge.start_arrow,
                end_arrow: edge.end_arrow,
            },
        ));
    }
    if !routes_stay_apart(placed.edges.iter().map(|(_, edge)| edge)) {
        return None;
    }
    Some(Block {
        width,
        height,
        broken_words: broken,
        placed,
    })
}

/// Whether no two edges run along one stretch of line, which would draw them
/// as a single route. Crossing at a point is fine; sharing pixels is not.
fn routes_stay_apart<'a>(edges: impl IntoIterator<Item = &'a EdgePath>) -> bool {
    let segments: Vec<_> = edges
        .into_iter()
        .enumerate()
        .flat_map(|(e, edge)| {
            edge.points
                .windows(2)
                .map(move |pair| (e, pair[0], pair[1]))
        })
        .filter(|(_, a, b)| a != b)
        .collect();
    let overlap = |a: i32, b: i32, c: i32, d: i32| a.min(b).max(c.min(d)) < a.max(b).min(c.max(d));
    segments.iter().enumerate().all(|(i, &(e, a, b))| {
        segments[i + 1..].iter().all(|&(f, c, d)| {
            e == f
                || !(a.0 == b.0 && c.0 == d.0 && a.0 == c.0 && overlap(a.1, b.1, c.1, d.1)
                    || a.1 == b.1 && c.1 == d.1 && a.1 == c.1 && overlap(a.0, b.0, c.0, d.0))
        })
    })
}

/// The comparison a person drew of two desktops' layers: two titled groups of
/// three nodes, labels broken into rows, and two bidirectional labelled edges
/// in each. It is the example groups and line breaks are held to.
#[cfg(any(test, feature = "test-support"))]
pub const COMPOSITOR_COMPARISON: &str = r#"flowchart TB
    subgraph O["Omarchy"]
        OS["Quickshell shell<br/>Panels, menus, notifications, lock UI"]
        OH["Hyprland<br/>Window-management policy + compositor"]
        OA["Applications"]
        OS <-->|Wayland and Hyprland IPC| OH
        OA <-->|Wayland / Xwayland| OH
    end

    subgraph S["SeedDesk"]
        SG["Replaceable desktop generation<br/>Shell + window-management policy"]
        SB["Stable Smithay broker<br/>Compositor, devices, clients, windows"]
        SA["Applications"]
        SG <-->|Validated typed protocol| SB
        SA <-->|Wayland / per-launch Xwayland| SB
    end"#;

/// Hold a drawn chart to what its reader needs: nothing drawn over anything
/// it does not belong to. `groups` names each group's title and its nodes'
/// indices; `line_box` is the one the chart's text was laid out with.
#[cfg(any(test, feature = "test-support"))]
pub fn assert_legible(
    diagram: &Diagram,
    (line_height, baseline): (i32, i32),
    groups: &[(&str, &[usize])],
) {
    // Left, top, right and bottom, the last two exclusive.
    type Area = (i32, i32, i32, i32);
    let meets = |a: Area, b: Area| a.0 < b.2 && b.0 < a.2 && a.1 < b.3 && b.1 < a.3;
    let inside = |a: Area, b: Area| a.0 >= b.0 && a.1 >= b.1 && a.2 <= b.2 && a.3 <= b.3;
    let node = |n: &NodeBox| (n.x, n.y, n.x + n.width, n.y + n.height);
    let frame = |g: &GroupBox| (g.x, g.y, g.x + g.width, g.y + g.height);
    // A label as the painter draws it, backdrop included.
    let label = |l: &Label| {
        assert!(
            l.span.0 <= l.x && l.x + l.width <= l.span.1,
            "{l:?} leaves its span"
        );
        let top = l.baseline - baseline;
        (l.span.0 - 3, top, l.span.1 + 3, top + line_height)
    };
    // Every stroke of an edge, its arrowheads' reach included.
    let strokes = |edge: &EdgePath| {
        let mut strokes: Vec<Area> = edge
            .points
            .windows(2)
            .map(|pair| {
                let (a, b) = (pair[0], pair[1]);
                (
                    a.0.min(b.0),
                    a.1.min(b.1),
                    a.0.max(b.0) + 1,
                    a.1.max(b.1) + 1,
                )
            })
            .collect();
        let tips = [
            (edge.start_arrow, edge.points[0]),
            (edge.end_arrow, *edge.points.last().unwrap()),
        ];
        for (_, tip) in tips.into_iter().filter(|(drawn, _)| *drawn) {
            strokes.push((tip.0 - 7, tip.1 - 7, tip.0 + 8, tip.1 + 8));
        }
        strokes
    };
    let whole = (0, 0, diagram.width, diagram.height);
    for (n, a) in diagram.nodes.iter().enumerate() {
        assert!(inside(node(a), whole), "node {n} leaves the chart");
        for b in &diagram.nodes[n + 1..] {
            assert!(!meets(node(a), node(b)), "nodes {a:?} and {b:?} overlap");
        }
    }
    for (g, a) in diagram.groups.iter().enumerate() {
        assert!(inside(frame(a), whole), "group {g} leaves the chart");
        for b in &diagram.groups[g + 1..] {
            assert!(!meets(frame(a), frame(b)), "frames {a:?} and {b:?} overlap");
        }
    }
    assert_eq!(diagram.groups.len(), groups.len(), "one frame per group");
    for (frame_box, (title, members)) in diagram.groups.iter().zip(groups) {
        let area = frame(frame_box);
        for (n, a) in diagram.nodes.iter().enumerate() {
            if members.contains(&n) {
                assert!(inside(node(a), area), "node {n} stands outside {title}");
            } else {
                assert!(!meets(node(a), area), "node {n} stands inside {title}");
            }
        }
        let first_row = members
            .iter()
            .map(|&n| diagram.nodes[n].y)
            .chain(
                diagram
                    .edges
                    .iter()
                    .filter(|edge| inside(strokes(edge)[0], area))
                    .flat_map(|edge| edge.points.iter().map(|point| point.1)),
            )
            .min()
            .unwrap();
        let heading: Vec<&str> = diagram
            .labels
            .iter()
            .filter(|l| inside(label(l), area) && label(l).3 <= first_row)
            .map(|l| {
                assert_eq!(l.ground, Ground::Group, "{title} stands on its frame");
                l.text.as_str()
            })
            .collect();
        assert_eq!(heading.join(" "), *title, "the frame is titled");
    }
    for (e, edge) in diagram.edges.iter().enumerate() {
        // The frame an edge starts in is the one it stays in.
        let home = diagram
            .groups
            .iter()
            .position(|group| inside(strokes(edge)[0], frame(group)));
        for stroke in strokes(edge) {
            assert!(inside(stroke, whole), "edge {e} leaves the chart");
            for (g, frame_box) in diagram.groups.iter().enumerate() {
                if Some(g) == home {
                    assert!(
                        inside(stroke, frame(frame_box)),
                        "edge {e} leaves its frame"
                    );
                } else {
                    assert!(!meets(stroke, frame(frame_box)), "edge {e} enters a frame");
                }
            }
        }
        for stroke in edge.points.windows(2).map(|pair| {
            let (a, b) = (pair[0], pair[1]);
            (
                a.0.min(b.0),
                a.1.min(b.1),
                a.0.max(b.0) + 1,
                a.1.max(b.1) + 1,
            )
        }) {
            for n in &diagram.nodes {
                let core = (n.x + 1, n.y + 1, n.x + n.width - 1, n.y + n.height - 1);
                assert!(!meets(stroke, core), "edge {e} runs through {n:?}");
            }
        }
    }
    assert!(routes_stay_apart(&diagram.edges), "two routes share a line");
    let tips: Vec<(i32, i32)> = diagram
        .edges
        .iter()
        .flat_map(|edge| {
            [
                edge.start_arrow.then_some(edge.points[0]),
                edge.end_arrow.then(|| *edge.points.last().unwrap()),
            ]
        })
        .flatten()
        .collect();
    for (i, a) in tips.iter().enumerate() {
        for b in &tips[i + 1..] {
            assert!(
                (a.0 - b.0).abs().max((a.1 - b.1).abs()) >= 12,
                "arrowheads at {a:?} and {b:?} would read as one"
            );
        }
    }
    for (i, a) in diagram.labels.iter().enumerate() {
        assert!(!a.text.is_empty());
        assert!(inside(label(a), whole), "{a:?} leaves the chart");
        for b in &diagram.labels[i + 1..] {
            assert!(!meets(label(a), label(b)), "{a:?} overlaps {b:?}");
        }
        // A label is a node's own text inside it, or stands clear of every
        // node and of every route but at most its own.
        if diagram.nodes.iter().any(|n| inside(label(a), node(n))) {
            assert_eq!(a.ground, Ground::Panel);
            continue;
        }
        assert!(
            diagram.nodes.iter().all(|n| !meets(label(a), node(n))),
            "{a:?} overlaps a node"
        );
        let touched = diagram
            .edges
            .iter()
            .filter(|edge| {
                strokes(edge)
                    .into_iter()
                    .any(|stroke| meets(stroke, label(a)))
            })
            .count();
        assert!(touched <= 1, "{a:?} stands on {touched} routes");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const EXAMPLE: &str = "flowchart LR\n    A[\"Application text field\"] <-->|text-input| B[\"Compositor\"]\n    B <-->|input-method| C[\"Input method service\"]";

    fn metrics() -> Metrics<'static> {
        Metrics {
            size: 15.0,
            advance: &|_, _| 8.0,
            code_advance: &|_, _| 8.0,
            line_box: &|_| (22, 17),
            fences: Default::default(),
            captions: Default::default(),
        }
    }

    const OMARCHY: (&str, &[usize]) = ("Omarchy", &[0, 1, 2]);
    const SEEDDESK: (&str, &[usize]) = ("SeedDesk", &[3, 4, 5]);

    fn texts(chart: &Diagram) -> Vec<&str> {
        chart
            .labels
            .iter()
            .map(|label| label.text.as_str())
            .collect()
    }

    /// Hold every drawn row to breaking only between the words of its label
    /// or after a hyphen inside one, never inside a word.
    fn assert_words_whole(chart: &Diagram, source: &str) {
        let graph = parse(source).unwrap();
        let words: Vec<&str> = graph
            .nodes
            .iter()
            .map(|node| node.label.as_str())
            .chain(graph.edges.iter().map(|edge| edge.label.as_str()))
            .chain(graph.groups.iter().map(|group| group.title.as_str()))
            .chain(["Flowchart · stacked to fit"])
            .flat_map(str::split_whitespace)
            .collect();
        for token in texts(chart).iter().flat_map(|text| text.split(' ')) {
            let whole = words.iter().any(|word| {
                word.match_indices(token).any(|(at, _)| {
                    let end = at + token.len();
                    (at == 0 || word[..at].ends_with('-'))
                        && (end == word.len() || token.ends_with('-'))
                })
            });
            assert!(whole, "{token:?} is part of a word broken inside");
        }
    }

    #[test]
    fn exact_input_method_flowchart_and_adaptive_layout() {
        let graph = parse(EXAMPLE).unwrap();
        assert_eq!(
            graph
                .nodes
                .iter()
                .map(|n| n.label.as_str())
                .collect::<Vec<_>>(),
            [
                "Application text field",
                "Compositor",
                "Input method service"
            ]
        );
        assert_eq!((graph.edges[0].from, graph.edges[0].to), (0, 1));
        assert_eq!((graph.edges[1].from, graph.edges[1].to), (1, 2));
        assert_eq!(graph.edges[0].label, "text-input");
        assert_eq!(graph.edges[1].label, "input-method");
        assert!(graph.groups.is_empty() && graph.nodes.iter().all(|n| n.group.is_none()));
        for width in [140, 240, 360, 600, 1000] {
            let chart = layout(EXAMPLE, width, &metrics()).unwrap();
            assert_eq!(chart.nodes.len(), 3);
            assert_eq!(chart.edges.len(), 2);
            assert!(chart.groups.is_empty());
            assert!(chart.edges.iter().all(|e| e.start_arrow && e.end_arrow));
            assert!(chart.width <= width);
            assert_legible(&chart, (22, 17), &[]);
            if width == 1000 {
                assert!(chart.nodes[0].x < chart.nodes[1].x);
            }
            if width == 240 {
                assert!(chart.nodes[0].y < chart.nodes[1].y);
                assert!(chart.labels[0].text.contains("stacked"));
            }
        }
    }

    #[test]
    fn chains_branches_labels_forward_references_and_all_directions() {
        for direction in ["LR", "RL", "TD", "TB", "BT"] {
            let source = format!("graph {direction}; A -->|yes| B; A <-- C; B --- D; C <--> D; D[東京];\n%% a comment\n");
            let chart = layout(&source, 1000, &metrics()).unwrap();
            assert_eq!((chart.nodes.len(), chart.edges.len()), (4, 4));
            assert!(!chart.edges[0].start_arrow && chart.edges[0].end_arrow);
            assert!(chart.edges[1].start_arrow && !chart.edges[1].end_arrow);
            assert!(!chart.edges[2].start_arrow && !chart.edges[2].end_arrow);
            assert!(chart.labels.iter().any(|label| label.text == "東京"));
            assert_legible(&chart, (22, 17), &[]);
            if direction == "RL" {
                assert!(chart.nodes[0].x > chart.nodes[1].x);
            }
            if direction == "BT" {
                assert!(chart.nodes[0].y > chart.nodes[1].y);
            }
        }
        assert_eq!(parse("flowchart TB\nA --> B --> C").unwrap().edges.len(), 2);
    }

    #[test]
    fn edges_sharing_a_side_of_a_node_meet_it_at_separate_points() {
        for direction in ["TB", "LR", "BT", "RL"] {
            let source = format!("flowchart {direction}\nA --> B --> D\nA --> C --> D");
            let chart = layout(&source, 1000, &metrics()).unwrap();
            let ends = |e: usize| {
                (
                    chart.edges[e].points[0],
                    *chart.edges[e].points.last().unwrap(),
                )
            };
            assert_ne!(
                ends(0).0,
                ends(2).0,
                "{direction}: A's two edges leave apart"
            );
            assert_ne!(
                ends(1).1,
                ends(3).1,
                "{direction}: D's two edges arrive apart"
            );
            assert_legible(&chart, (22, 17), &[]);
        }
    }

    #[test]
    fn subgraphs_keep_their_titles_members_and_labelled_edges() {
        let graph = parse(COMPOSITOR_COMPARISON).unwrap();
        assert_eq!(
            graph
                .groups
                .iter()
                .map(|g| (g.id.as_str(), g.title.as_str()))
                .collect::<Vec<_>>(),
            [("O", "Omarchy"), ("S", "SeedDesk")]
        );
        assert_eq!(
            graph
                .nodes
                .iter()
                .map(|n| (n.id.as_str(), n.group))
                .collect::<Vec<_>>(),
            [
                ("OS", Some(0)),
                ("OH", Some(0)),
                ("OA", Some(0)),
                ("SG", Some(1)),
                ("SB", Some(1)),
                ("SA", Some(1)),
            ]
        );
        assert_eq!(
            graph.nodes[0].label,
            "Quickshell shell\nPanels, menus, notifications, lock UI"
        );
        assert_eq!(graph.nodes[2].label, "Applications");
        assert_eq!(
            graph
                .edges
                .iter()
                .map(|e| (e.from, e.to, e.label.as_str(), e.start_arrow && e.end_arrow))
                .collect::<Vec<_>>(),
            [
                (0, 1, "Wayland and Hyprland IPC", true),
                (2, 1, "Wayland / Xwayland", true),
                (3, 4, "Validated typed protocol", true),
                (5, 4, "Wayland / per-launch Xwayland", true),
            ]
        );
        // Groups and line breaks each stand on their own.
        let flat = COMPOSITOR_COMPARISON.replace("<br/>", " ");
        let chart = layout(&flat, 1000, &metrics()).unwrap();
        assert_eq!(
            (chart.nodes.len(), chart.edges.len(), chart.groups.len()),
            (6, 4, 2)
        );
        assert!(texts(&chart).contains(&"Omarchy"));
        let ungrouped: String = COMPOSITOR_COMPARISON
            .lines()
            .filter(|line| !line.contains("subgraph") && line.trim() != "end")
            .map(|line| format!("{line}\n"))
            .collect();
        let chart = layout(&ungrouped, 1000, &metrics()).unwrap();
        assert_eq!(
            (chart.nodes.len(), chart.edges.len(), chart.groups.len()),
            (6, 4, 0)
        );
        assert!(texts(&chart).contains(&"Hyprland"));
        assert_legible(&chart, (22, 17), &[]);
    }

    #[test]
    fn the_compositor_comparison_draws_two_titled_frames_at_every_width() {
        for width in (236..=1400).step_by(4) {
            let chart = layout(COMPOSITOR_COMPARISON, width, &metrics())
                .unwrap_or_else(|| panic!("no chart at {width}"));
            assert_eq!((chart.nodes.len(), chart.edges.len()), (6, 4));
            assert!(chart.edges.iter().all(|e| e.start_arrow && e.end_arrow));
            assert!(chart.width <= width);
            assert_legible(&chart, (22, 17), &[OMARCHY, SEEDDESK]);
            // Every word of every label is drawn, in its order.
            // A row broken after a hyphen joins the next one again.
            let drawn = texts(&chart).join(" ").replace("- ", "-");
            for word in [
                "Wayland and Hyprland IPC",
                "Wayland / Xwayland",
                "Validated typed protocol",
                "Wayland / per-launch Xwayland",
            ]
            .iter()
            .flat_map(|label| label.split(' '))
            {
                assert!(
                    drawn.split(' ').any(|drawn| drawn == word),
                    "{word} at {width}"
                );
            }
            assert_words_whole(&chart, COMPOSITOR_COMPARISON);
            let (o, s) = (&chart.groups[0], &chart.groups[1]);
            if width >= 1000 {
                assert_eq!(o.y, s.y, "wide charts set the groups side by side");
                assert!(o.x + o.width < s.x);
            }
            if width <= 600 {
                assert_eq!(o.x, s.x, "narrow charts stack the groups");
                assert!(o.y + o.height < s.y);
            }
        }
        // Sideways, the groups stand one under the other while they fit, and
        // the chart turns downward, saying so, once they do not.
        let sideways = COMPOSITOR_COMPARISON.replace("flowchart TB", "flowchart LR");
        let chart = layout(&sideways, 1400, &metrics()).unwrap();
        assert!(
            chart.nodes[0].x < chart.nodes[1].x,
            "edges run left to right"
        );
        assert!(chart.groups[0].y + chart.groups[0].height < chart.groups[1].y);
        assert_eq!(chart.groups[0].width, chart.groups[1].width);
        assert_legible(&chart, (22, 17), &[OMARCHY, SEEDDESK]);
        let chart = layout(&sideways, 400, &metrics()).unwrap();
        assert!(chart.labels[0].text.contains("stacked"));
        assert!(chart.nodes[0].y < chart.nodes[1].y);
        assert_legible(&chart, (22, 17), &[OMARCHY, SEEDDESK]);
        // A wide chart breaks the labels only where the source does.
        let chart = layout(COMPOSITOR_COMPARISON, 1200, &metrics()).unwrap();
        for row in [
            "Quickshell shell",
            "Hyprland",
            "Applications",
            "Stable Smithay broker",
        ] {
            assert!(texts(&chart).contains(&row), "{row}");
        }
    }

    #[test]
    fn a_group_too_narrow_for_its_layers_stands_in_one_column_with_words_whole() {
        let column = |chart: &Diagram, members: [usize; 3]| {
            let nodes = members.map(|n| &chart.nodes[n]);
            assert!(nodes.iter().all(|node| node.x == nodes[0].x), "one column");
            nodes.map(|node| node.y)
        };
        let chart = layout(COMPOSITOR_COMPARISON, 236, &metrics()).unwrap();
        assert_legible(&chart, (22, 17), &[OMARCHY, SEEDDESK]);
        assert_words_whole(&chart, COMPOSITOR_COMPARISON);
        // Sources first, in the order they are written, and their target last.
        for members in [[0, 2, 1], [3, 5, 4]] {
            let [first, second, target] = column(&chart, members);
            assert!(first < second && second < target);
        }
        assert!(chart
            .nodes
            .iter()
            .all(|node| node.width * 2 > chart.groups[0].width));
        assert!(texts(&chart).contains(&"Applications"));
        // Reversed, the column turns over and its labels still read down.
        let reversed = COMPOSITOR_COMPARISON.replace("flowchart TB", "flowchart BT");
        let chart = layout(&reversed, 236, &metrics()).unwrap();
        assert_legible(&chart, (22, 17), &[OMARCHY, SEEDDESK]);
        assert_words_whole(&chart, &reversed);
        for members in [[0, 2, 1], [3, 5, 4]] {
            let [first, second, target] = column(&chart, members);
            assert!(first > second && second > target);
        }
        let quickshell: Vec<i32> = chart
            .labels
            .iter()
            .filter(|label| {
                label.text.starts_with("Quickshell") || label.text.starts_with("Panels")
            })
            .map(|label| label.baseline)
            .collect();
        assert!(quickshell.len() == 2 && quickshell[0] < quickshell[1]);
        // A chart without groups whose layer cannot stand side by side at all
        // takes one column too, and every arrow into the join stays its own.
        let fan = "flowchart TB\nA[first source] -->|one| D[joined target]\nB[second source] -->|two| D\nC[third source] -->|three| D";
        let chart = layout(fan, 240, &metrics()).unwrap();
        assert_legible(&chart, (22, 17), &[]);
        assert_words_whole(&chart, fan);
        assert!(chart.nodes.iter().all(|node| node.x == chart.nodes[0].x));
        for word in ["one", "two", "three"] {
            assert!(texts(&chart).contains(&word));
        }
    }

    #[test]
    fn hyphenated_words_break_after_their_hyphen() {
        let metrics = metrics();
        assert_eq!(
            wrapped("Window-management policy", 80, &metrics),
            ["Window-", "management", "policy"]
        );
        assert_eq!(
            wrapped("Window-management", 400, &metrics),
            ["Window-management"]
        );
        assert_eq!(wrapped("a - b --flag", 400, &metrics), ["a - b --flag"]);
        assert_eq!(broken_words("Window-management", 80, &metrics), 0);
        assert_eq!(broken_words("notifications", 80, &metrics), 1);
    }

    #[test]
    fn line_breaks_are_rows_in_every_spelling_and_are_measured_row_by_row() {
        for spelling in ["<br>", "<br/>", "<br />", "<BR>", "<Br/>", "<br  />"] {
            assert_eq!(
                line_breaks(&format!("one{spelling}two")).as_deref(),
                Some("one\ntwo")
            );
        }
        assert_eq!(line_breaks(" one <br/> two ").as_deref(), Some("one\ntwo"));
        assert_eq!(line_breaks("a<br><br>b").as_deref(), Some("a\n\nb"));
        for markup in [
            "<b>bold</b>",
            "a<br",
            "a>b",
            "a<bra>",
            "<br/ >",
            "<script>",
            "<p>",
            "a < b",
            "<br//>",
        ] {
            assert_eq!(line_breaks(markup), None, "{markup}");
        }
        // Rows are measured one by one: the node is as wide as its widest row.
        let source = "flowchart LR\nA[\"Hyprland<br>Policy\"] -->|one<br/>two| B";
        let chart = layout(source, 1000, &metrics()).unwrap();
        assert_eq!(chart.nodes[0].width, 8 * 8 + PAD * 2);
        let rows: Vec<&Label> = chart
            .labels
            .iter()
            .filter(|l| l.text == "Hyprland" || l.text == "Policy")
            .collect();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[1].baseline - rows[0].baseline, 22);
        let rows: Vec<&Label> = chart
            .labels
            .iter()
            .filter(|l| l.text == "one" || l.text == "two")
            .collect();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[1].baseline - rows[0].baseline, 22);
        assert_legible(&chart, (22, 17), &[]);
        // Copying keeps the source; only the drawn label is decoded.
        assert!(texts(&chart).iter().all(|text| !text.contains('<')));
    }

    #[test]
    fn unsupported_or_ambiguous_source_never_draws_a_partial_graph() {
        for source in [
            "sequenceDiagram\nA->>B: hello",
            "flowchart XX\nA --> B",
            "flowchart LR A --> B",
            "flowchart LR\nA --> B\nclick B \"https://example.com\"",
            "flowchart LR\nA --> B\nB --> A",
            "flowchart LR\nA --> A",
            "flowchart LR\nA --> B --> C\nA --> C",
            "flowchart LR\nA((circle)) --> B",
            "flowchart LR\nA[old]\nA[new]",
            "flowchart LR\nA[<b>HTML</b>]",
            "flowchart LR\nA[x &amp; y]",
            "flowchart LR\nA[x &lt;br&gt; y]",
            "flowchart LR\nA[\"one<br>two<i>three</i>\"]",
            "flowchart LR\nA -->|a<script>| B",
            "flowchart LR\nA -->|unfinished B",
            "flowchart LR\nA -.-> B",
            "flowchart LR\nA --> B\nstyle A fill:red",
            "flowchart LR\nA --> B\ngarbage!",
            "flowchart TB\nsubgraph G\nA --> B\n",
            "flowchart TB\nA --> B\nend",
            "flowchart TB\nsubgraph G\nA\nend\nend",
            "flowchart TB\nsubgraph G\nsubgraph H\nA\nend\nend",
            "flowchart TB\nsubgraph G\ndirection LR\nA --> B\nend",
            "flowchart TB\nsubgraph G\nA\nend\nB --> G",
            "flowchart TB\nsubgraph G\nA\nend\nG --> B",
            "flowchart TB\nsubgraph G\nA\nend\nsubgraph H\nB\nend\nA --> B",
            "flowchart TB\nsubgraph G\nA\nend\nA --> B",
            "flowchart TB\nsubgraph G\nA\nend\nsubgraph H\nA\nend",
            "flowchart TB\nsubgraph G\nend",
            "flowchart TB\nsubgraph G\nA\nend\nsubgraph G\nB\nend",
            "flowchart TB\nA\nsubgraph A\nB\nend",
            "flowchart TB\nsubgraph\nA\nend",
            "flowchart TB\nsubgraph G title\nA\nend",
            "flowchart TB\nsubgraph \"title\"\nA\nend",
            "flowchart TB\nsubgraph G[\"<b>title</b>\"]\nA\nend",
            "flowchart TB\nsubgraph G\nA\nend B",
            "flowchart TB\nsubgraph end\nA\nend",
        ] {
            assert!(layout(source, 1000, &metrics()).is_none(), "{source}");
        }
        for source in [
            "flowchart TB\nsubgraph G\nA --> B\nend",
            "flowchart TB\nsubgraph G[Title]; A --> B; end",
            "flowchart TB\nA\nsubgraph G\nA --> B\nend",
            "flowchart TB\nendpoint --> subgraphs",
            "flowchart TB\nsubgraph G\nA --> B\nend\nC --> D",
        ] {
            assert!(layout(source, 1000, &metrics()).is_some(), "{source}");
        }
    }

    #[test]
    fn parser_and_layout_have_explicit_resource_bounds() {
        assert!(parse(&format!("flowchart LR\nA[{}]", "a".repeat(MAX_LABEL + 1))).is_none());
        assert!(parse(&"x".repeat(MAX_SOURCE + 1)).is_none());
        assert!(parse(&format!(
            "flowchart LR\n{}",
            (0..=MAX_NODES)
                .map(|n| format!("N{n}\n"))
                .collect::<String>()
        ))
        .is_none());
        assert!(parse(&format!(
            "flowchart LR\n{}",
            "A --> B\n".repeat(MAX_EDGES + 1)
        ))
        .is_none());
        let groups = |count: usize| {
            format!(
                "flowchart LR\n{}",
                (0..count)
                    .map(|g| format!("subgraph G{g}\nN{g}\nend\n"))
                    .collect::<String>()
            )
        };
        assert_eq!(parse(&groups(MAX_GROUPS)).unwrap().groups.len(), MAX_GROUPS);
        assert!(parse(&groups(MAX_GROUPS + 1)).is_none());
        for width in [0, 1, 80, 139] {
            assert!(layout(EXAMPLE, width, &metrics()).is_none());
            assert!(layout(COMPOSITOR_COMPARISON, width, &metrics()).is_none());
        }
        for end in EXAMPLE.char_indices().map(|(at, _)| at) {
            let _ = layout(&EXAMPLE[..end], 300, &metrics());
        }
        for end in COMPOSITOR_COMPARISON.char_indices().map(|(at, _)| at) {
            for width in [236, 600, 980] {
                let _ = layout(&COMPOSITOR_COMPARISON[..end], width, &metrics());
            }
        }
    }
}
