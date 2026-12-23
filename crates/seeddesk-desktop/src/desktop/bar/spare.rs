//! The panel bar's unused room past its window buttons, handed to a theme's
//! module as a chrome slot: the same strip a clockwork in the bar takes, and
//! the hairline along the inner margin from the engaged button to it. The
//! geometry knows no theme; only the bundle asking for the slot does.

use super::*;
use seeddesk_core::desktop_protocol::{
    DesktopChromeSlot, DesktopChromeSlotKind, MAX_DESKTOP_CHROME_SLOT_CONTROLS,
};

/// The shortest strip worth handing a module, in logical pixels along the bar.
const MIN_SPARE_LENGTH: i32 = 16;

fn edge_code(edge: BarEdge) -> u8 {
    match edge {
        BarEdge::Bottom => 0,
        BarEdge::Top => 1,
        BarEdge::Left => 2,
        BarEdge::Right => 3,
    }
}

/// The bar's spare strip and rail on output `index`, leaving room for the
/// longest open chip even while all chips are closed. None under a
/// scrollbar, on a bar thinner than 24 or thicker than 64 logical pixels,
/// with a button margin below 2, or with too little room.
pub(in crate::desktop) fn spare_slot(
    state: &DesktopState,
    output: ShellOutput,
    index: usize,
    view: &BarProjection,
) -> Option<DesktopChromeSlot> {
    if view.scrollbar.is_some() {
        return None;
    }
    let edge = view.edge;
    let bar = bar_rect(output);
    let depth = if edge.is_side() {
        bar.width
    } else {
        bar.height
    };
    if !(24..=64).contains(&depth) || window_button_margin() < 2 {
        return None;
    }
    let end = edge.end(view.buttons.last()?.rectangle);
    let spare = if edge.is_side()
        || view
            .buttons
            .iter()
            .any(|b| b.open || b.rectangle.width >= window_button_width())
    {
        0
    } else {
        (window_button_width() - window_button_mark_width()).max(0)
    };
    let start = end + window_button_gap().max(2) + spare;
    let available = edge.end(view.strip) - start;
    if available < MIN_SPARE_LENGTH {
        return None;
    }
    let bounds = edge.span(edge.inset_across(bar, 1), start, available);
    // Only an available chip of a single window links; a grouped chip has no
    // single window to switch to.
    let linked: Vec<(u64, Rect)> = view
        .buttons
        .iter()
        .filter(|b| b.available && b.entry.windows.len() == 1)
        .map(|b| (b.entry.windows[0], b.rectangle))
        .take(MAX_DESKTOP_CHROME_SLOT_CONTROLS)
        .collect();
    let focused = focused_window_place(state);
    let active = linked.iter().position(|(id, _)| Some(*id) == focused);
    let inner = match edge {
        BarEdge::Bottom => BarEdge::Top,
        BarEdge::Top => BarEdge::Bottom,
        BarEdge::Left => BarEdge::Right,
        BarEdge::Right => BarEdge::Left,
    };
    // The rail runs inside the bar's inner margin, clear of every button's
    // hit area, from the engaged button's middle to the strip.
    let anchor = linked
        .get(active.unwrap_or(0))
        .and_then(|(_, button)| {
            let from = edge.start(*button) + edge.length(*button) / 2;
            (1..=2048).contains(&(start - from)).then(|| {
                edge.span(
                    inner.strip(
                        edge.inset_across(bar, 1),
                        (window_button_margin() - 1).min(3),
                    ),
                    from,
                    start - from,
                )
            })
        })
        .filter(|rail| rail.width > 0 && rail.height > 0);
    let mut visible_clips = vec![bounds];
    visible_clips.extend(anchor);
    Some(DesktopChromeSlot {
        kind: DesktopChromeSlotKind::PanelBarSpare,
        output_index: u32::try_from(index).ok()?,
        target_window: None,
        edge: edge_code(edge),
        bounds,
        anchor: anchor.unwrap_or(Rect {
            x: bounds.x,
            y: bounds.y,
            width: 0,
            height: 0,
        }),
        visible_clips,
        linked_controls: linked.iter().map(|(id, _)| *id).collect(),
        active_control_index: active.and_then(|at| u32::try_from(at).ok()),
    })
}
