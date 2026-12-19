//! Window chrome layout (sidebar, search, heading, page box); painting, pointer, keyboard
//! highlight, and Point at... all query this module so hit regions match drawn rows.

use seeddesk_app_drawing::geom::Rect;
use seeddesk_app_drawing::widget_source;
use seeddesk_app_widgets::find_bar;
use seeddesk_app_widgets::scroll_view::Extent;
use seeddesk_app_widgets::scrollbar::Scrollbar;
use seeddesk_app_widgets::split_pane::{Sizes, Split, SplitStyle};
use seeddesk_ui::appearance::metric;

use super::search::Hit;
use super::Shell;
use crate::page::{Group, PageId};
use seeddesk_app_drawing::widget::WidgetSource;

pub const DEFINITION: WidgetSource = widget_source!(Definition);

pub const SIDEBAR_SPLIT: WidgetSource = widget_source!(Definition);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    Search,
    Scrollbar,
    ClearSearch,
    Page(PageId),
    Group(Group),
    Hit(Hit),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Line {
    Heading(Group),
    Page(PageId),
    Hit(usize, Hit),
    Nothing,
}

/// One laid-out line and the box it occupies, before the list is clipped.
#[derive(Clone, Debug)]
pub struct Placed {
    pub line: Line,
    pub area: Rect,
}

/// The smallest box any page was designed for: Mouse & Touchpad is the
/// widest page at the smallest, and Startup Applications the tallest.
pub use seeddesk_settings_ui::page::PAGE_MINIMUM;

/// Smallest window size preserving PAGE_MINIMUM (scales with text/heading); uses sidebar's minimum
/// width so a wider user-chosen sidebar yields to the page.
pub fn minimum_window() -> (u32, u32) {
    let width = sidebar_sizes().least + SplitStyle::standard().thickness + PAGE_MINIMUM.0;
    let height = heading_height() + 1 + PAGE_MINIMUM.1;
    (
        u32::try_from(width).unwrap_or(u32::MAX),
        u32::try_from(height).unwrap_or(u32::MAX),
    )
}

/// Sidebar split sizes: default 252px until moved, minimum 200px so search box and page names
/// remain readable, and PAGE_MINIMUM.0 reserved for the page.
pub fn sidebar_sizes() -> Sizes {
    Sizes::new(metric(252), metric(200), PAGE_MINIMUM.0)
}

pub fn split(shell: &Shell) -> Split {
    shell.sidebar_split.layout(
        Rect::new(0, 0, shell.width, shell.height),
        1,
        &SplitStyle::standard(),
    )
}

pub fn sidebar(shell: &Shell) -> Rect {
    split(shell).first
}

pub fn title(shell: &Shell) -> Rect {
    let bar = sidebar(shell);
    Rect::new(
        bar.x + metric(18),
        metric(14),
        bar.width - metric(36),
        metric(30),
    )
}

pub fn search_box(shell: &Shell) -> Rect {
    let bar = sidebar(shell);
    Rect::new(
        bar.x + metric(12),
        metric(54),
        bar.width - metric(24),
        seeddesk_app_widgets::theme::field_height(),
    )
}

pub fn search_parts(shell: &Shell) -> find_bar::SearchBox {
    find_bar::lay_out_box(search_box(shell), !shell.search.is_empty())
}

pub fn search_text(shell: &Shell) -> Rect {
    search_parts(shell).text
}

pub fn clear_search(shell: &Shell) -> Option<Rect> {
    search_parts(shell).clear
}

pub fn list(shell: &Shell) -> Rect {
    let bar = sidebar(shell);
    let top = search_box(shell).bottom() + metric(12);
    Rect::new(bar.x, top, bar.width, (bar.bottom() - top).max(0))
}

fn line_height(line: &Line) -> i32 {
    match line {
        Line::Heading(_) => metric(30),
        Line::Page(_) | Line::Hit(_, Hit::Page(_)) => metric(38),
        Line::Hit(_, Hit::Setting(..)) => metric(30),
        Line::Nothing => metric(60),
    }
}

pub fn lines(shell: &Shell) -> Vec<Line> {
    if shell.searching() {
        if shell.hits.is_empty() {
            return vec![Line::Nothing];
        }
        return shell
            .hits
            .iter()
            .cloned()
            .enumerate()
            .map(|(index, hit)| Line::Hit(index, hit))
            .collect();
    }
    shell
        .tree
        .rows()
        .iter()
        .map(|r| match r.node.id {
            super::Navigation::Group(group) => Line::Heading(group),
            super::Navigation::Page(page) => Line::Page(page),
        })
        .collect()
}

pub fn tree_layout(shell: &Shell) -> seeddesk_app_widgets::tree::Layout<super::Navigation> {
    let list = list(shell).inset_xy(metric(10), metric(4));
    shell.tree.layout(
        list,
        shell.sidebar.pixels(),
        &seeddesk_app_widgets::tree::Style::default(),
    )
}
pub fn placed(shell: &Shell) -> Vec<Placed> {
    if !shell.searching() {
        return tree_layout(shell)
            .rows
            .into_iter()
            .map(|r| Placed {
                line: match r.id {
                    super::Navigation::Group(g) => Line::Heading(g),
                    super::Navigation::Page(p) => Line::Page(p),
                },
                area: r.area,
            })
            .collect();
    }
    let list = list(shell);
    let mut y = list.y + metric(4) - shell.sidebar.pixels();
    lines(shell)
        .into_iter()
        .map(|line| {
            let height = line_height(&line);
            let indent = match line {
                Line::Hit(_, Hit::Setting(..)) => metric(28),
                _ => 0,
            };
            let area = Rect::new(
                list.x + metric(10) + indent,
                y,
                list.width - metric(20) - indent,
                height - metric(2),
            );
            y += height;
            Placed { line, area }
        })
        .collect()
}

fn list_content(shell: &Shell) -> i32 {
    lines(shell).iter().map(line_height).sum::<i32>() + metric(8)
}

pub fn extent(shell: &Shell) -> Extent {
    Extent::pixels(list_content(shell), list(shell).height)
}

pub fn scrollbar(shell: &Shell) -> Scrollbar {
    let list = list(shell);
    shell.sidebar.bar(
        Rect::new(list.right() - metric(9), list.y, metric(7), list.height),
        extent(shell),
    )
}

pub fn page(shell: &Shell) -> Rect {
    let left = split(shell).second.x;
    let top = heading(shell).bottom() + 1;
    Rect::new(
        left,
        top,
        (shell.width - left).max(1),
        (shell.height - top).max(1),
    )
}

fn heading_height() -> i32 {
    metric(66)
}

pub fn heading(shell: &Shell) -> Rect {
    let left = split(shell).second.x;
    Rect::new(left, 0, (shell.width - left).max(0), heading_height())
}

pub fn target_at(shell: &Shell, x: f64, y: f64) -> Option<Target> {
    if !sidebar(shell).holds(x, y) {
        return None;
    }
    if let Some(clear) = clear_search(shell) {
        if clear.holds(x, y) {
            return Some(Target::ClearSearch);
        }
    }
    if search_box(shell).holds(x, y) {
        return Some(Target::Search);
    }
    if scrollbar(shell).press(x, y).is_some() {
        return Some(Target::Scrollbar);
    }
    if !list(shell).holds(x, y) {
        return None;
    }
    placed(shell)
        .into_iter()
        .find(|placed| placed.area.holds(x, y))
        .and_then(|placed| match placed.line {
            Line::Page(page) => Some(Target::Page(page)),
            Line::Hit(_, hit) => Some(Target::Hit(hit)),
            Line::Heading(group) => Some(Target::Group(group)),
            Line::Nothing => None,
        })
}

pub fn area_of(shell: &Shell, target: Target) -> Option<Rect> {
    match target {
        Target::Search => Some(search_box(shell)),
        Target::Scrollbar => {
            let bar = scrollbar(shell);
            bar.is_shown().then_some(bar.track)
        }
        Target::ClearSearch => clear_search(shell),
        Target::Group(group) => placed(shell)
            .into_iter()
            .find(|p| p.line == Line::Heading(group))
            .map(|p| p.area),
        Target::Page(page) => placed(shell)
            .into_iter()
            .find(|placed| placed.line == Line::Page(page))
            .map(|placed| placed.area),
        Target::Hit(hit) => placed(shell)
            .into_iter()
            .find(|placed| matches!(placed.line, Line::Hit(_, shown) if shown == hit))
            .map(|placed| placed.area),
    }
}
