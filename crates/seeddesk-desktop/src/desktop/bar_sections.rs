//! The order of the bar's three sections, which a theme chooses ([`BarLayout`]).
//!
//! Everything on the bar is first laid out in Original's order — the launcher (the Menu button and
//! the desktop switcher), then the window buttons, then the status section (recording, tray, system
//! status, frame rate and clock) — and each section is then moved along the bar as a whole, to
//! where the theme's order puts it. Each section keeps its own length and inner arrangement, so the
//! three never overlap, and every box drawn, hit-tested or anchored on is taken from the moved
//! rectangles. Original's order moves nothing.

use super::*;
pub(super) use seeddesk_ui::appearance::theme::layout::{BarLayout, BarSection};

/// The active theme's bar layout; Original's on a surface held to SeedDesk's own appearance, as
/// everything else measured on the bar is.
pub(super) fn bar_layout() -> BarLayout {
    seeddesk_ui::appearance::theme::with(|theme| theme.layout.bar)
}

const fn index(section: BarSection) -> usize {
    match section {
        BarSection::Launcher => 0,
        BarSection::Windows => 1,
        BarSection::Status => 2,
    }
}

/// How far along the bar each section moves from where Original's order lays it out, by
/// [`BarSection::ALL`]'s order.
pub(super) fn bar_section_shifts(output: ShellOutput) -> [i32; 3] {
    bar_section_shifts_in(output, bar_layout())
}

/// The same for a stated `layout`: what a protected surface, which measures the bar in SeedDesk's
/// own appearance, takes from the theme so that it still stands where the theme's bar puts its
/// control.
pub(super) fn bar_section_shifts_in(output: ShellOutput, layout: BarLayout) -> [i32; 3] {
    if layout.is_original() || !output.bar {
        return [0; 3];
    }
    let edge = output.edge;
    let bar = bar_rect(output);
    let start = edge.start(bar);
    let end = edge.end(bar);
    let launcher_end = virtual_desktop_controls_end(output).clamp(start, end);
    let status_start = canonical_bar_status(output)
        .boxes()
        .map(|rectangle| edge.start(rectangle))
        .min()
        .unwrap_or(end)
        .clamp(launcher_end, end);
    let spans = [
        (start, launcher_end),
        (launcher_end, status_start),
        (status_start, end),
    ];
    let mut at = start;
    let mut shifts = [0; 3];
    for (place, section) in layout.section_order.into_iter().enumerate() {
        let (from, to) = spans[index(section)];
        // Original keeps the status section's margin between the clock and the display's edge,
        // and so does a bar that starts with it.
        let margin = if section == BarSection::Status && place == 0 {
            bar_end_margin(edge)
        } else {
            0
        };
        shifts[index(section)] = at - from + margin;
        at += to - from;
    }
    shifts
}

pub(super) fn bar_section_shift(output: ShellOutput, section: BarSection) -> i32 {
    bar_section_shifts(output)[index(section)]
}

/// `rectangle` moved `by` along the bar.
pub(super) const fn moved_along(edge: BarEdge, rectangle: Rect, by: i32) -> Rect {
    if by == 0 {
        rectangle
    } else {
        edge.span(
            rectangle,
            edge.start(rectangle) + by,
            edge.length(rectangle),
        )
    }
}

/// Where a panel opened from a control in `section` lines up along the bar: `inset` in from the end
/// of the bar the section stands at, as Original's panels do, or along the section itself where it
/// stands between the other two.
pub(super) fn section_panel_along(
    output: ShellOutput,
    section: BarSection,
    inset: i32,
) -> PanelAlong {
    let edge = output.edge;
    let bar = bar_rect(output);
    let place = bar_layout().position(section);
    let shift = bar_section_shift(output, section);
    match section {
        BarSection::Launcher if place == 2 => PanelAlong::End(edge.end(bar) - inset),
        BarSection::Launcher => PanelAlong::Start(edge.start(bar) + shift + inset),
        // The window buttons start where the launcher ends in Original's order.
        BarSection::Windows => PanelAlong::Start(
            virtual_desktop_controls_end(output).clamp(edge.start(bar), edge.end(bar))
                + shift
                + inset,
        ),
        BarSection::Status if place == 0 => PanelAlong::Start(edge.start(bar) + inset),
        BarSection::Status => PanelAlong::End(edge.end(bar) + shift - inset),
    }
}
