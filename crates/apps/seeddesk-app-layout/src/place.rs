//! Width-dependent natural sizing with greedy fixed/hug allocation in child order (clamped to
//! remaining space so trailing controls shrink instead of overflowing) and weighted fill sharing.
//! Positions are computed LTR and mirrored for RTL.

use seeddesk_app_drawing::geom::Rect;
use seeddesk_app_drawing::text::{self, Text};
use seeddesk_app_widgets::controls;
use seeddesk_app_widgets::scroll_view::Extent;
use seeddesk_app_widgets::switch;
use seeddesk_app_widgets::theme;

use crate::host::Host;
use crate::tree::{Cross, Kind, Length, Main, Node, Tree};

/// How wide a field is when its tree says nothing: room for a few words.
fn field_width() -> i32 {
    theme::field_height() * 8
}

impl<K: Copy + Eq> Tree<K> {
    /// Lay the tree out in `area`, the window's logical pixels. Call it
    /// again whenever the area, the text size or anything the tree shows
    /// changes; everything else reads what it decided.
    pub fn place(&mut self, text: &Text, area: Rect, host: &impl Host<K>) {
        if !self.nodes.is_empty() {
            self.sizes.reset();
            self.arrange(0, area, area, text, host);
        }
    }

    #[must_use]
    pub fn natural_size(&self, text: &Text, width: i32) -> (i32, i32) {
        if self.nodes.is_empty() {
            (0, 0)
        } else {
            self.sizes.reset();
            self.natural(0, width, text)
        }
    }

    pub(crate) fn children(&self, index: usize) -> impl Iterator<Item = usize> + '_ {
        let end = self.nodes[index].end;
        let mut next = index + 1;
        std::iter::from_fn(move || {
            (next < end).then(|| {
                let child = next;
                next = self.nodes[child].end;
                child
            })
        })
    }

    /// A node's natural size when it may be `available` wide. It depends
    /// only on the width its content is given, so that is what the answer is
    /// remembered by.
    pub(crate) fn natural(&self, index: usize, available: i32, text: &Text) -> (i32, i32) {
        let node = &self.nodes[index];
        let width_for_content = match node.width {
            Length::Fixed(width) => width,
            _ => available,
        }
        .clamp(node.min.0.min(node.max.0), node.max.0)
        .max(0);
        if let Some(size) = self.sizes.get(index, width_for_content) {
            return size;
        }
        let size = self.measure(index, width_for_content, text);
        self.sizes.put(index, width_for_content, size);
        size
    }

    fn measure(&self, index: usize, width_for_content: i32, text: &Text) -> (i32, i32) {
        let node = &self.nodes[index];
        let (width, height) = self.content(index, width_for_content, text);
        let width = match node.width {
            Length::Fixed(fixed) => fixed,
            _ => width,
        };
        let height = match node.height {
            Length::Fixed(fixed) => fixed,
            _ => height,
        };
        (clamp_width(node, width), clamp_height(node, height))
    }

    fn content(&self, index: usize, width: i32, text: &Text) -> (i32, i32) {
        match &self.nodes[index].kind {
            Kind::Row { gap, .. } => {
                let widths = self.row_widths(index, width, *gap, text);
                let children: Vec<_> = self.children(index).collect();
                let height = children
                    .iter()
                    .zip(&widths)
                    .map(|(child, width)| self.natural(*child, *width, text).1)
                    .max()
                    .unwrap_or(0);
                // A filling child wants what its share makes of it; the rest
                // what they would take of the whole row.
                let inner = (width - gaps(*gap, children.len())).max(0);
                let wanted = children
                    .iter()
                    .zip(&widths)
                    .map(|(child, share)| match self.nodes[*child].width {
                        Length::Fill(_) => self.natural(*child, *share, text).0,
                        _ => self.natural(*child, inner, text).0,
                    })
                    .sum::<i32>()
                    + gaps(*gap, children.len());
                (wanted, height)
            }
            Kind::Column { gap, cross, .. } => {
                let mut wanted = 0;
                let mut height = 0;
                let mut count = 0;
                for child in self.children(index) {
                    let (child_width, child_height) = self.natural(child, width, text);
                    let across = if *cross == Cross::Stretch {
                        width
                    } else {
                        child_width.min(width)
                    };
                    wanted = wanted.max(child_width);
                    height += if across == width {
                        child_height
                    } else {
                        self.natural(child, across, text).1
                    };
                    count += 1;
                }
                (wanted, height + gaps(*gap, count))
            }
            Kind::Stack | Kind::Split { .. } => self
                .children(index)
                .map(|child| self.natural(child, width, text))
                .fold((0, 0), |(w, h), (cw, ch)| (w.max(cw), h.max(ch))),
            Kind::Padding(insets) => {
                let across = insets.start + insets.end;
                let down = insets.top + insets.bottom;
                let (w, h) = self
                    .children(index)
                    .map(|child| self.natural(child, (width - across).max(0), text))
                    .fold((0, 0), |(w, h), (cw, ch)| (w.max(cw), h.max(ch)));
                (w + across, h + down)
            }
            Kind::Wrap { gap, line_gap } => {
                let placed = self.flow(index, width, *gap, *line_gap, text);
                let right = placed.iter().map(|rect| rect.right()).max().unwrap_or(0);
                let bottom = placed.iter().map(|rect| rect.bottom()).max().unwrap_or(0);
                (right, bottom)
            }
            Kind::Scroll(_) => {
                let gutter = theme::role_scrollbar_width();
                let (w, h) = self.scrolled_content(index, (width - gutter).max(0), text);
                (w + gutter, h)
            }
            Kind::Spacer | Kind::Custom { .. } => (0, 0),
            Kind::Label { words, size, .. } => {
                (text.measure(words, *size), text.line_height(*size))
            }
            Kind::Paragraph { words, size, .. } => {
                let lines = text::wrap(text, words, width.max(1), *size);
                let widest = lines
                    .iter()
                    .map(|line| text.measure(line, *size))
                    .max()
                    .unwrap_or(0);
                let count = i32::try_from(lines.len()).unwrap_or(i32::MAX);
                (widest, text.line_height(*size).saturating_mul(count))
            }
            Kind::Button { label, .. } => {
                (theme::button_width(text, label), theme::button_height())
            }
            Kind::Check { label, .. } => {
                let height = theme::button_height();
                (controls::check_box_width(text, label, height), height)
            }
            Kind::Switch { label, .. } => {
                let height = theme::button_height();
                (switch::width(text, label, height), height)
            }
            Kind::Field { .. } => (field_width(), theme::field_height()),
        }
    }

    fn scrolled_content(&self, index: usize, width: i32, text: &Text) -> (i32, i32) {
        self.children(index)
            .map(|child| self.natural(child, width, text))
            .fold((0, 0), |(w, h), (cw, ch)| (w.max(cw), h + ch))
    }

    fn row_widths(&self, index: usize, width: i32, gap: i32, text: &Text) -> Vec<i32> {
        let children: Vec<_> = self.children(index).collect();
        let inner = (width - gaps(gap, children.len())).max(0);
        let mut left = inner;
        let mut widths = vec![0; children.len()];
        let mut weights = 0_i64;
        for (slot, child) in children.iter().enumerate() {
            let node = &self.nodes[*child];
            match node.width {
                Length::Fill(weight) => weights += i64::from(weight.max(1)),
                _ => {
                    // Asked about the whole row, as the row's own natural
                    // width asks it, and then given no more than is left.
                    let wanted = self.natural(*child, inner, text).0;
                    widths[slot] = wanted.min(left).max(0);
                    left -= widths[slot];
                }
            }
        }
        share(&children, &mut widths, left, weights, |child| {
            let node = &self.nodes[child];
            (node.width, node.min.0, node.max.0)
        });
        widths
    }

    fn column_heights(
        &self,
        index: usize,
        widths: &[i32],
        height: i32,
        gap: i32,
        text: &Text,
    ) -> Vec<i32> {
        let children: Vec<_> = self.children(index).collect();
        let mut left = (height - gaps(gap, children.len())).max(0);
        let mut heights = vec![0; children.len()];
        let mut weights = 0_i64;
        for (slot, child) in children.iter().enumerate() {
            let node = &self.nodes[*child];
            match node.height {
                Length::Fill(weight) => weights += i64::from(weight.max(1)),
                _ => {
                    let wanted = self.natural(*child, widths[slot], text).1;
                    heights[slot] = wanted.min(left).max(0);
                    left -= heights[slot];
                }
            }
        }
        share(&children, &mut heights, left, weights, |child| {
            let node = &self.nodes[child];
            (node.height, node.min.1, node.max.1)
        });
        heights
    }

    fn flow(&self, index: usize, width: i32, gap: i32, line_gap: i32, text: &Text) -> Vec<Rect> {
        let mut placed = Vec::new();
        let (mut x, mut y, mut line) = (0, 0, 0);
        for child in self.children(index) {
            let (w, h) = self.natural(child, width, text);
            let w = w.min(width).max(0);
            if x > 0 && x + w > width {
                x = 0;
                y += line + line_gap;
                line = 0;
            }
            placed.push(Rect::new(x, y, w, h));
            x += w + gap;
            line = line.max(h);
        }
        placed
    }

    fn arrange(&mut self, index: usize, rect: Rect, clip: Rect, text: &Text, host: &impl Host<K>) {
        let visible = rect.intersect(clip);
        let node = &mut self.nodes[index];
        node.rect = rect;
        node.visible = visible;
        let kind = node.kind.clone_shape();
        match kind {
            Shape::Row { gap, main, cross } => {
                let widths = self.row_widths(index, rect.width, gap, text);
                let children: Vec<_> = self.children(index).collect();
                let fills = children
                    .iter()
                    .any(|child| matches!(self.nodes[*child].width, Length::Fill(_)));
                let used = widths.iter().sum::<i32>() + gaps(gap, children.len());
                let mut x = rect.x + lead(main, rect.width - used, fills);
                for (child, width) in children.into_iter().zip(widths) {
                    let (y, height) = self.across(child, cross, rect.y, rect.height, |tree| {
                        tree.natural(child, width, text).1
                    });
                    let place = Rect::new(x, y, width, height).directed_in(rect);
                    self.arrange(child, place, visible, text, host);
                    x += width + gap;
                }
            }
            Shape::Column { gap, main, cross } => {
                let children: Vec<_> = self.children(index).collect();
                let columns: Vec<(i32, i32)> = children
                    .iter()
                    .map(|child| {
                        self.across_width(*child, cross, rect.x, rect.width, |tree| {
                            tree.natural(*child, rect.width, text).0
                        })
                    })
                    .collect();
                let widths: Vec<i32> = columns.iter().map(|(_, width)| *width).collect();
                let heights = self.column_heights(index, &widths, rect.height, gap, text);
                let fills = children
                    .iter()
                    .any(|child| matches!(self.nodes[*child].height, Length::Fill(_)));
                let used = heights.iter().sum::<i32>() + gaps(gap, children.len());
                let mut y = rect.y + lead(main, rect.height - used, fills);
                for ((child, (x, width)), height) in children.into_iter().zip(columns).zip(heights)
                {
                    let place = Rect::new(x, y, width, height).directed_in(rect);
                    self.arrange(child, place, visible, text, host);
                    y += height + gap;
                }
            }
            Shape::Stack => {
                let children: Vec<_> = self.children(index).collect();
                for child in children {
                    self.arrange(child, rect, visible, text, host);
                }
            }
            Shape::Padding(insets) => {
                let inside = Rect::new(
                    rect.x + insets.start,
                    rect.y + insets.top,
                    (rect.width - insets.start - insets.end).max(0),
                    (rect.height - insets.top - insets.bottom).max(0),
                )
                .directed_in(rect);
                let children: Vec<_> = self.children(index).collect();
                for child in children {
                    self.arrange(child, inside, visible, text, host);
                }
            }
            Shape::Wrap { gap, line_gap } => {
                let placed = self.flow(index, rect.width, gap, line_gap, text);
                let children: Vec<_> = self.children(index).collect();
                for (child, at) in children.into_iter().zip(placed) {
                    let place = at.offset(rect.x, rect.y).directed_in(rect);
                    self.arrange(child, place, visible, text, host);
                }
            }
            Shape::Scroll => {
                let gutter = theme::role_scrollbar_width().min(rect.width);
                let (viewport, track) = rect.split_right(gutter);
                let content = self.scrolled_content(index, viewport.width, text).1;
                let extent = Extent::pixels(content, viewport.height);
                let Kind::Scroll(scroll) = &mut self.nodes[index].kind else {
                    return;
                };
                let offset = i32::try_from(scroll.view.within(extent)).unwrap_or(i32::MAX);
                scroll.viewport = viewport;
                scroll.extent = extent;
                scroll.bar = scroll.view.bar(track, extent);
                let inside = visible.intersect(viewport);
                let children: Vec<_> = self.children(index).collect();
                let mut y = viewport.y - offset;
                for child in children {
                    let height = self.natural(child, viewport.width, text).1;
                    let place = Rect::new(viewport.x, y, viewport.width, height);
                    self.arrange(child, place, inside, text, host);
                    y += height;
                }
            }
            Shape::Split(key) => {
                let split = host.split(&key, rect);
                if let Kind::Split { split: placed, .. } = &mut self.nodes[index].kind {
                    *placed = split;
                }
                let children: Vec<_> = self.children(index).collect();
                for (slot, child) in children.into_iter().enumerate() {
                    let pane = match (split, slot) {
                        (Some(split), 0) => split.first,
                        (Some(split), 1) => split.second,
                        (Some(_), _) => Rect::EMPTY,
                        (None, _) => rect,
                    };
                    self.arrange(child, pane, visible, text, host);
                }
            }
            Shape::Paragraph => {
                if let Kind::Paragraph {
                    words, size, lines, ..
                } = &mut self.nodes[index].kind
                {
                    *lines = text::wrap(text, words, rect.width.max(1), *size);
                }
            }
            Shape::Leaf => {}
        }
    }

    fn across(
        &self,
        child: usize,
        cross: Cross,
        top: i32,
        room: i32,
        natural: impl FnOnce(&Self) -> i32,
    ) -> (i32, i32) {
        let node = &self.nodes[child];
        let height = match (node.height, cross) {
            (Length::Fill(_), _) | (_, Cross::Stretch) => clamp_height(node, room),
            _ => natural(self),
        }
        .min(room)
        .max(0);
        (top + lead_cross(cross, room - height), height)
    }

    fn across_width(
        &self,
        child: usize,
        cross: Cross,
        left: i32,
        room: i32,
        natural: impl FnOnce(&Self) -> i32,
    ) -> (i32, i32) {
        let node = &self.nodes[child];
        let width = match (node.width, cross) {
            (Length::Fill(_), _) | (_, Cross::Stretch) => clamp_width(node, room),
            _ => natural(self),
        }
        .min(room)
        .max(0);
        (left + lead_cross(cross, room - width), width)
    }
}

/// What placement needs to know of a node's kind, without holding a borrow
/// of the tree while it places the node's children.
enum Shape<K> {
    Row { gap: i32, main: Main, cross: Cross },
    Column { gap: i32, main: Main, cross: Cross },
    Stack,
    Padding(crate::tree::Insets),
    Wrap { gap: i32, line_gap: i32 },
    Scroll,
    Split(K),
    Paragraph,
    Leaf,
}

impl<K: Copy> Kind<K> {
    fn clone_shape(&self) -> Shape<K> {
        match self {
            Self::Row { gap, main, cross } => Shape::Row {
                gap: *gap,
                main: *main,
                cross: *cross,
            },
            Self::Column { gap, main, cross } => Shape::Column {
                gap: *gap,
                main: *main,
                cross: *cross,
            },
            Self::Stack => Shape::Stack,
            Self::Padding(insets) => Shape::Padding(*insets),
            Self::Wrap { gap, line_gap } => Shape::Wrap {
                gap: *gap,
                line_gap: *line_gap,
            },
            Self::Scroll(_) => Shape::Scroll,
            Self::Split { key, .. } => Shape::Split(*key),
            Self::Paragraph { .. } => Shape::Paragraph,
            _ => Shape::Leaf,
        }
    }
}

fn gaps(gap: i32, count: usize) -> i32 {
    gap.saturating_mul(i32::try_from(count.saturating_sub(1)).unwrap_or(i32::MAX))
}

fn lead(main: Main, spare: i32, fills: bool) -> i32 {
    if fills || spare <= 0 {
        return 0;
    }
    match main {
        Main::Start => 0,
        Main::Centre => spare / 2,
        Main::End => spare,
    }
}

fn lead_cross(cross: Cross, spare: i32) -> i32 {
    match cross {
        Cross::Start | Cross::Stretch => 0,
        Cross::Centre => spare.max(0) / 2,
        Cross::End => spare.max(0),
    }
}

fn clamp_width<K>(node: &Node<K>, width: i32) -> i32 {
    width.max(node.min.0).min(node.max.0)
}

fn clamp_height<K>(node: &Node<K>, height: i32) -> i32 {
    height.max(node.min.1).min(node.max.1)
}

fn share(
    children: &[usize],
    sizes: &mut [i32],
    mut left: i32,
    weights: i64,
    bounds: impl Fn(usize) -> (Length, i32, i32),
) {
    if weights == 0 {
        return;
    }
    let pool = i64::from(left.max(0));
    let mut weight_left = weights;
    for (slot, child) in children.iter().enumerate() {
        let (Length::Fill(weight), least, most) = bounds(*child) else {
            continue;
        };
        let weight = i64::from(weight.max(1));
        // The last filling child takes whatever rounding left, so the
        // children always meet the far edge exactly.
        let share = if weight_left == weight {
            i64::from(left.max(0))
        } else {
            pool * weight / weights
        };
        weight_left -= weight;
        let size = i32::try_from(share)
            .unwrap_or(i32::MAX)
            .max(least)
            .min(most)
            .min(left.max(0));
        sizes[slot] = size;
        left -= size;
    }
}
