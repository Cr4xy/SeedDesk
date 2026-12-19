//! Self-arranging desktop layouts: `Split` (BSP splitting largest tile along longer axis, closing
//! merges sibling, exclusions float and restore free rects) and `Scroll` (horizontal column strip,
//! hiding off-screen columns so they do not bleed onto adjacent displays).

use crate::virtual_desktops::VIRTUAL_DESKTOP_COUNT;
use seeddesk_core::model::Rect;
use serde::{Deserialize, Serialize};

pub const TILE_SHARE_SCALE: u32 = 10_000;
pub const EVEN_SHARE: u32 = TILE_SHARE_SCALE / 2;
/// How deep the splits of one display may nest. Splitting the largest tile
/// keeps a tree shallow; this bounds one built some other way, and keeps
/// every stored tree well within what a desktop state may carry.
pub const MAX_TILE_DEPTH: usize = 24;
/// The most windows the tiles of the whole desktop hold. A window beyond it
/// stands free.
pub const MAX_TILED_WINDOWS: usize = 256;
pub const MAX_TILE_TREES: usize = VIRTUAL_DESKTOP_COUNT * 16;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DesktopArrangement {
    #[default]
    Free,
    Split,
    Scroll,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum TileNode {
    Window(u64),
    Split {
        /// Side by side when true, one above the other when false.
        across: bool,
        share: u32,
        first: Box<TileNode>,
        second: Box<TileNode>,
    },
}

/// The widths a scrolling column may take, as shares of the work area:
/// a third, a half, two thirds and all of it.
pub const COLUMN_WIDTHS: [u32; 4] = [3_334, EVEN_SHARE, 6_667, TILE_SHARE_SCALE];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScrollColumn {
    pub window: u64,
    pub width: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScrollStrip {
    pub desktop: u8,
    pub output: String,
    pub columns: Vec<ScrollColumn>,
    /// The leftmost column in sight.
    pub first: usize,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TileTree {
    pub desktop: u8,
    /// The display's name, so the tiles follow the screen rather than its
    /// place in the output list or its current size.
    pub output: String,
    pub root: TileNode,
}

impl TileNode {
    pub fn windows(&self, into: &mut Vec<u64>) {
        match self {
            Self::Window(window) => into.push(*window),
            Self::Split { first, second, .. } => {
                first.windows(into);
                second.windows(into);
            }
        }
    }

    pub fn depth(&self) -> usize {
        match self {
            Self::Window(_) => 1,
            Self::Split { first, second, .. } => 1 + first.depth().max(second.depth()),
        }
    }

    pub fn contains(&self, window: u64) -> bool {
        match self {
            Self::Window(own) => *own == window,
            Self::Split { first, second, .. } => first.contains(window) || second.contains(window),
        }
    }

    /// This node without one window: its sibling takes the split's place.
    pub fn without(self, window: u64) -> Option<Self> {
        match self {
            Self::Window(own) if own == window => None,
            Self::Window(_) => Some(self),
            Self::Split {
                across,
                share,
                first,
                second,
            } => match (first.without(window), second.without(window)) {
                (Some(first), Some(second)) => Some(Self::Split {
                    across,
                    share,
                    first: Box::new(first),
                    second: Box::new(second),
                }),
                (Some(only), None) | (None, Some(only)) => Some(only),
                (None, None) => None,
            },
        }
    }

    pub fn tiles(&self, area: Rect, into: &mut Vec<(u64, Rect)>) {
        match self {
            Self::Window(window) => into.push((*window, area)),
            Self::Split {
                across,
                share,
                first,
                second,
            } => {
                let (one, two) = split_area(area, *across, *share);
                first.tiles(one, into);
                second.tiles(two, into);
            }
        }
    }

    /// Replaces one window's tile with a split of it, the window first.
    pub fn split_window(&mut self, window: u64, across: bool, added: u64) -> bool {
        match self {
            Self::Window(own) if *own == window => {
                *self = Self::Split {
                    across,
                    share: EVEN_SHARE,
                    first: Box::new(Self::Window(window)),
                    second: Box::new(Self::Window(added)),
                };
                true
            }
            Self::Window(_) => false,
            Self::Split { first, second, .. } => {
                first.split_window(window, across, added)
                    || second.split_window(window, across, added)
            }
        }
    }

    pub fn exchange(&mut self, one: u64, two: u64) {
        match self {
            Self::Window(own) if *own == one => *own = two,
            Self::Window(own) if *own == two => *own = one,
            Self::Window(_) => {}
            Self::Split { first, second, .. } => {
                first.exchange(one, two);
                second.exchange(one, two);
            }
        }
    }

    pub fn replace(&mut self, old: u64, new: u64) {
        match self {
            Self::Window(own) if *own == old => *own = new,
            Self::Window(_) => {}
            Self::Split { first, second, .. } => {
                first.replace(old, new);
                second.replace(old, new);
            }
        }
    }
}

pub fn split_area(area: Rect, across: bool, share: u32) -> (Rect, Rect) {
    if across {
        let first = scaled_share(area.width, share);
        (
            Rect {
                width: first,
                ..area
            },
            Rect {
                x: area.x + first,
                width: area.width - first,
                ..area
            },
        )
    } else {
        let first = scaled_share(area.height, share);
        (
            Rect {
                height: first,
                ..area
            },
            Rect {
                y: area.y + first,
                height: area.height - first,
                ..area
            },
        )
    }
}

pub fn scaled_share(length: i32, share: u32) -> i32 {
    let length = i64::from(length.max(0));
    i32::try_from(length * i64::from(share) / i64::from(TILE_SHARE_SCALE)).unwrap_or(0)
}
