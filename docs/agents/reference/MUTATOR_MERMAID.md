# Transcript flowcharts

A closed `mermaid` fence renders a local flowchart (no network, JavaScript, external renderer, or additional Rust dependency). The Copy control in the bar above it copies the exact text between fences, including original whitespace. Unclosed fences remain labelled source while streaming, and no prefix of one is ever drawn as a chart. Chart geometry paints behind its line and carries no run at all: no link, no button, and nothing to sweep into a selection—the only target over it remains the code block's own Copy control.

## Supported syntax

- Header: `flowchart` or `graph`, then `LR`, `RL`, `TB`, `TD`, or `BT`; statements separated by newlines or semicolons; `%%` comment lines after header.
- Nodes: ASCII `[A-Za-z_][A-Za-z0-9_]*` IDs. Bare IDs label themselves; `A[plain text]` and `A["plain text"]` create rectangular nodes (Unicode allowed).
- Line breaks: `<br>`, `<br/>`, `<br />` (any case) inside a node, edge, or group label start a new line; they are the only markup a label may contain.
- Edges: `A --> B`, `A <-- B`, `A <--> B`, `A --- B`, optional `|edge label|` after connector, chains (`A --> B --> C`). Later node declarations may supply a label; conflicting explicit labels are rejected.
- Groups: `subgraph ID`, `subgraph ID[title]`, or `subgraph ID["title"]` opens a group, `end` closes it (separate statements). Every node mentioned inside belongs to that group, including one mentioned earlier outside every group. Drawn as a titled frame around its nodes and the edges between them.

## Layout and wrapping

- Layered acyclic layouts (including branches and joins) follow written source-to-destination order even for reverse or bidirectional arrows; every edge must connect adjacent layers.
- Node text wraps at normal transcript font size, between words and after a hyphen inside a word.
- Horizontal charts that cannot fit become vertical charts labelled “stacked to fit”; reverse directions keep their reversed ordering.
- Vertical charts, and groups stacked in one, may use one column to reduce broken words: each node on its own row, next-row edges straight down the gap, and longer edges in a right-side lane with labels in the gap left by them; if even that cannot fit, source remains visible.
- Edges meeting the same side of a node arrive at separate points so every arrowhead stays visible; an edge label in a vertical chart wraps to the part of its lane no other route crosses.
- Each group lays out on its own in the chart's direction. Vertical charts place groups side by side while every word of every label fits on a line whole, and stack them otherwise; horizontal charts stack them. Nodes outside every group lay out together without a frame, beside or under groups in first-named source order.

## Rejections and limits

This is intentionally a subset of Mermaid. Unsupported or malformed diagrams show their source with an explanation, never a partially accepted graph.

- Refused syntax/labels: other node shapes, diagram types, styling, entities, Markdown labels, escapes, click handlers, directives, any HTML tag except the line breaks above, and any label containing `` ` ``, `&`, `\`, `"`, `[`, `]`, or `|`.
- Unroutable graphs (remain source, as the local router cannot draw them faithfully): cycles, self-loops, and edges that skip a layer.
- Group rejections (remain source): a group inside a group, `direction` inside a group, an edge to/from a group itself, an edge between nodes of two different groups or between a group's node and a node outside every group, a node in two groups, an empty group, a repeated group ID, a group title without an ID, an unclosed group, or an `end` without one.
- Caps (measured before line breaks are decoded): at most 16 KiB, 24 nodes, 32 edges, 8 groups, 64 bytes per identifier, and 256 bytes per label.
- Rendering: font size never shrinks to squeeze a chart onto the screen; drawing clips to the transcript viewport; diagram allocations (group frames included) count against the Markdown cache budget.

## Visual inspection

Transcript-painter tests retain PNGs through the existing frame keeper when `SEEDDESK_APP_FRAME_DIR` names a directory (`scripts/cargo.sh` resolves relative paths from the checkout root), covering the multilingual fixture and grouped comparison:

```sh
make focused CMD='SEEDDESK_APP_FRAME_DIR=.artifacts/frames/transcript ./scripts/cargo.sh test -p seeddesk-mutator --all-features transcript_display_fixture_renders'
make focused CMD='SEEDDESK_APP_FRAME_DIR=.artifacts/frames/transcript ./scripts/cargo.sh test -p seeddesk-mutator --all-features the_compositor_comparison_paints'
```
