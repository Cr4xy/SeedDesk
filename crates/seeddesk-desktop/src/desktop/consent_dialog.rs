//! Shared geometry, painting, scrolling, pointer-hold, and widget-inspection
//! scaffolding for protected local consent dialogs (`camera_consent`,
//! `background_consent`, `dynamic_launcher_consent`).
//!
//! Each consent module retains its own authority bindings, security invariants,
//! button labels, and `WidgetSite` provenance.

use super::*;
use seeddesk_ui::appearance::skin;
use seeddesk_ui::appearance::theme::Theme;
use std::thread::LocalKey;

#[derive(Clone, Debug, PartialEq)]
pub(super) struct ConsentLine {
    pub(super) font: ShellFont,
    pub(super) text: String,
    pub(super) y: i32,
    pub(super) bright: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct WrappedConsentButton<T> {
    pub(super) rectangle: Rect,
    pub(super) target: T,
    pub(super) lines: Vec<String>,
}

pub(super) struct ScrollableConsentPlacement<T> {
    pub(super) panel: Rect,
    pub(super) viewport: Rect,
    pub(super) lines: Vec<ConsentLine>,
    pub(super) buttons: Vec<WrappedConsentButton<T>>,
    pub(super) scroll: i32,
    pub(super) max_scroll: i32,
    pub(super) scroll_step: i32,
}

impl<T> ScrollableConsentPlacement<T> {
    pub(super) fn place_in_viewport(&self, rect: Rect) -> Option<Rect> {
        let placed = Rect {
            x: rect.x + self.panel.x,
            y: rect.y + self.viewport.y - self.scroll,
            ..rect
        };
        fully_inside(placed, self.viewport).then_some(placed)
    }
}

/// Computes `(inset, width, padding, content_width)` for a consent panel
/// bounded inside `bounds`.
pub(super) fn consent_panel_frame(
    bounds: Rect,
    max_width: i32,
    max_inset: i32,
    max_padding: i32,
    min_margin: i32,
) -> (i32, i32, i32, i32) {
    let inset = max_inset.min((bounds.width.min(bounds.height) / 8).max(min_margin));
    let width = (bounds.width - inset * 2).clamp(1, max_width);
    let padding = max_padding.min((width / 10).max(min_margin));
    (inset, width, padding, (width - padding * 2).max(1))
}

pub(super) struct ConsentLayoutBuilder<T> {
    bounds: Rect,
    inset: i32,
    width: i32,
    pub(super) padding: i32,
    pub(super) content_width: i32,
    gap: i32,
    y: i32,
    lines: Vec<ConsentLine>,
    buttons: Vec<WrappedConsentButton<T>>,
}

impl<T> ConsentLayoutBuilder<T> {
    pub(super) fn new(
        bounds: Rect,
        max_width: i32,
        max_inset: i32,
        max_padding: i32,
        gap: i32,
        min_margin: i32,
    ) -> Self {
        let (inset, width, padding, content_width) =
            consent_panel_frame(bounds, max_width, max_inset, max_padding, min_margin);
        Self {
            bounds,
            inset,
            width,
            padding,
            content_width,
            gap,
            y: 0,
            lines: Vec::new(),
            buttons: Vec::new(),
        }
    }

    pub(super) fn push_wrapped_lines(
        &mut self,
        font: ShellFont,
        text: &str,
        max_lines: Option<usize>,
        bright: bool,
        after_gap: i32,
    ) {
        let limit = max_lines.unwrap_or_else(|| text.chars().count().max(1));
        for line in wrapped_text(font, text, self.content_width, limit) {
            self.lines.push(ConsentLine {
                font,
                text: line,
                y: self.y,
                bright,
            });
            self.y += font.line_height + 2;
        }
        self.y += after_gap;
    }

    pub(super) fn reserve_box(&mut self, width: i32, height: i32, after_gap: i32) -> Rect {
        let rect = Rect {
            x: self.padding,
            y: self.y,
            width,
            height,
        };
        self.y += height + after_gap;
        rect
    }

    pub(super) fn push_wrapped_buttons<'a>(
        &mut self,
        items: impl IntoIterator<Item = (T, &'a str)>,
    ) {
        for (target, label) in items {
            let rows = wrapped_text(
                body_font(),
                label,
                (self.content_width - 16).max(1),
                label.chars().count(),
            );
            let height =
                (i32::try_from(rows.len()).unwrap_or(i32::MAX / 64) * body_font().line_height + 12)
                    .max(PORTAL_PICKER_BUTTON_HEIGHT);
            let rectangle = self.reserve_box(self.content_width, height, self.gap);
            self.buttons.push(WrappedConsentButton {
                rectangle,
                target,
                lines: rows,
            });
        }
    }

    /// Computes the panel, scrollable viewport, visible content buttons, and
    /// optional fixed ScrollUp/ScrollDown footer buttons. Partially clipped
    /// answers are never returned.
    pub(super) fn finish_scrollable(
        mut self,
        top_inset: i32,
        scroll: i32,
        extra_largest: i32,
        scroll_up: (T, &str),
        scroll_down: (T, &str),
    ) -> ScrollableConsentPlacement<T>
    where
        T: Copy,
    {
        let content_height = self.y;
        let height_limit = (self.bounds.height - self.inset * 2).max(1);
        let total_height = top_inset + content_height + self.padding;
        let height = total_height.min(height_limit);
        let overflow = total_height > height;
        let footer = PORTAL_PICKER_BUTTON_HEIGHT + 8;
        let panel = centered_panel_rect(self.bounds, self.width, height);
        let viewport = Rect {
            x: panel.x + self.padding,
            y: panel.y + top_inset,
            width: self.content_width,
            height: (height - top_inset - self.padding - if overflow { footer } else { 0 }).max(1),
        };
        let max_scroll = (content_height - viewport.height).max(0);
        let scroll = scroll.clamp(0, max_scroll);
        let largest = self
            .buttons
            .iter()
            .map(|button| button.rectangle.height)
            .max()
            .unwrap_or(1)
            .max(extra_largest);
        // Overlap a line and the largest answer so a button cannot straddle
        // every page without ever becoming fully visible.
        let scroll_step = (viewport.height - largest)
            .max(1)
            .min((viewport.height / 2).max(1));
        for line in &mut self.lines {
            line.y += viewport.y - scroll;
        }
        let mut buttons = Vec::new();
        for mut button in self.buttons {
            button.rectangle.x += panel.x;
            button.rectangle.y += viewport.y - scroll;
            if fully_inside(button.rectangle, viewport) {
                buttons.push(button);
            }
        }
        if overflow {
            let nav_width = ((self.content_width - self.gap) / 2).max(1);
            let nav_y = panel.y + panel.height - self.padding - PORTAL_PICKER_BUTTON_HEIGHT;
            for (index, (target, label), enabled) in [
                (0, scroll_up, scroll > 0),
                (1, scroll_down, scroll < max_scroll),
            ] {
                if enabled {
                    buttons.push(WrappedConsentButton {
                        rectangle: Rect {
                            x: viewport.x + index * (nav_width + self.gap),
                            y: nav_y,
                            width: nav_width,
                            height: PORTAL_PICKER_BUTTON_HEIGHT,
                        },
                        target,
                        lines: vec![label.to_owned()],
                    });
                }
            }
        }
        ScrollableConsentPlacement {
            panel,
            viewport,
            lines: self.lines,
            buttons,
            scroll,
            max_scroll,
            scroll_step,
        }
    }
}

pub(super) fn fully_inside(rect: Rect, bounds: Rect) -> bool {
    rect.x >= bounds.x
        && rect.y >= bounds.y
        && rect.right() <= bounds.right()
        && rect.bottom() <= bounds.bottom()
}

pub(super) fn consent_output_for_pointer(state: &DesktopState) -> usize {
    state
        .outputs
        .iter()
        .position(|output| output.contains(state.pointer))
        .unwrap_or(0)
}

pub(super) fn sticky_consent_output(state: &DesktopState, saved: Option<Rect>) -> usize {
    saved
        .and_then(|bounds| state.outputs.iter().position(|output| *output == bounds))
        .unwrap_or_else(|| consent_output_for_pointer(state))
}

pub(super) fn centered_panel_rect(bounds: Rect, width: i32, height: i32) -> Rect {
    Rect {
        x: bounds.x + (bounds.width - width) / 2,
        y: bounds.y + (bounds.height - height) / 2,
        width,
        height,
    }
}

pub(super) fn consent_scroll_direction(vertical: f64) -> Option<i32> {
    (vertical.is_finite() && vertical != 0.0).then_some(if vertical.is_sign_negative() {
        -1
    } else {
        1
    })
}

pub(super) fn consent_scroll_key_direction(evdev_code: u32) -> Option<i32> {
    match evdev_code {
        UP_EVDEV_CODE | PAGE_UP_EVDEV_CODE => Some(-1),
        DOWN_EVDEV_CODE | PAGE_DOWN_EVDEV_CODE => Some(1),
        _ => None,
    }
}

/// Runs the shared primary-button press/hold/release state machine for a
/// consent dialog. A press begun while the question settles, or received before
/// its answers were shown enabled, is swallowed and never answers it.
#[allow(clippy::too_many_arguments)]
pub(super) fn consent_pointer_release<L, H>(
    state: &DesktopState,
    button: u32,
    edge: DesktopPointerButtonState,
    slot: &'static LocalKey<RefCell<Option<H>>>,
    layout_fn: impl FnOnce(&DesktopState) -> Option<L>,
    reset: impl FnOnce(),
    capture_press: impl FnOnce(&L, Point) -> Option<H>,
    still_valid: impl FnOnce(&H, &L, Point) -> bool,
) -> Option<(H, L)> {
    if button != PRIMARY_POINTER_BUTTON {
        return None;
    }
    let layout = layout_fn(state);
    if edge == DesktopPointerButtonState::Pressed {
        if consent_press_swallowed(state) {
            reset();
            return None;
        }
        let held = layout
            .as_ref()
            .and_then(|layout| capture_press(layout, state.pointer));
        slot.with(|cell| *cell.borrow_mut() = held);
        return None;
    }
    let held = slot.with(|cell| cell.borrow_mut().take())?;
    let layout = layout?;
    still_valid(&held, &layout, state.pointer).then_some((held, layout))
}

pub(super) struct ConsentPainter<'a> {
    pub(super) elements: &'a mut Vec<SolidSceneElement>,
    pub(super) grid: OutputGrid,
    pub(super) theme: Arc<Theme>,
    panel: Rect,
}

impl<'a> ConsentPainter<'a> {
    pub(super) fn begin(
        elements: &'a mut Vec<SolidSceneElement>,
        state: &DesktopState,
        output: usize,
        panel: Rect,
    ) -> Self {
        push_unique_output_veils(elements, state, portal_veil_rgba(), true);
        let grid = OutputGrid::of(state, output);
        let theme = shell_theme();
        skin::dialog(
            &mut ScenePainter::solids(elements, grid).claiming(Claim::Ground),
            &theme,
            area(panel),
            &panel_look(),
        );
        Self {
            elements,
            grid,
            theme,
            panel,
        }
    }

    pub(super) fn title(&mut self, explanation: Rect, title: &str, clip_to_panel: bool) {
        let padding = explanation.x - self.panel.x;
        let start = self.elements.len();
        push_text(
            self.elements,
            self.grid,
            heading_font(),
            &fitted_text(heading_font(), title, explanation.width),
            explanation.x,
            self.panel.y + padding,
            text_rgba(),
        );
        if clip_to_panel {
            clip_elements_from(self.elements, start, &[self.panel]);
        }
    }

    pub(super) fn lines(
        &mut self,
        x: i32,
        lines: &[ConsentLine],
        viewport: Option<Rect>,
        cull_to_viewport: bool,
    ) {
        let start = self.elements.len();
        for line in lines {
            if cull_to_viewport
                && viewport.is_some_and(|vp| {
                    line.y >= vp.bottom() || line.y + line.font.line_height <= vp.y
                })
            {
                continue;
            }
            push_text(
                self.elements,
                self.grid,
                line.font,
                &line.text,
                x,
                line.y,
                if line.bright {
                    text_rgba()
                } else {
                    start_detail_rgba()
                },
            );
        }
        if let Some(vp) = viewport {
            clip_elements_from(self.elements, start, &[vp]);
        }
    }

    fn button_with_lines(
        &mut self,
        rectangle: Rect,
        lines: &[String],
        disabled: bool,
        hovered: bool,
        pressed: bool,
        clip_to_panel: bool,
    ) {
        let start = self.elements.len();
        skin::button(
            &mut ScenePainter::solids(self.elements, self.grid).claiming(Claim::Ground),
            &self.theme,
            area(rectangle),
            &armed_button_look(),
            skin::State::REST
                .disabled(disabled)
                .hovered(hovered)
                .pressed(pressed),
        );
        let text_height = i32::try_from(lines.len()).unwrap_or(0) * body_font().line_height;
        for (index, line) in lines.iter().enumerate() {
            push_text(
                self.elements,
                self.grid,
                body_font(),
                line,
                rectangle.x + (rectangle.width - text_width(body_font(), line)) / 2,
                rectangle.y
                    + (rectangle.height - text_height) / 2
                    + i32::try_from(index).unwrap_or(0) * body_font().line_height,
                text_rgba(),
            );
        }
        if clip_to_panel {
            clip_elements_from(self.elements, start, &[self.panel]);
        }
    }

    pub(super) fn fitted_button(
        &mut self,
        rectangle: Rect,
        label: &str,
        disabled: bool,
        hovered: bool,
        pressed: bool,
    ) {
        let text = fitted_text(body_font(), label, (rectangle.width - 12).max(1));
        self.button_with_lines(rectangle, &[text], disabled, hovered, pressed, false);
    }

    pub(super) fn wrapped_buttons<T>(
        &mut self,
        pointer: Point,
        buttons: &[WrappedConsentButton<T>],
        mut is_disabled: impl FnMut(&WrappedConsentButton<T>) -> bool,
        mut is_pressed: impl FnMut(&WrappedConsentButton<T>) -> bool,
    ) {
        for button in buttons {
            self.button_with_lines(
                button.rectangle,
                &button.lines,
                is_disabled(button),
                button.rectangle.contains(pointer),
                is_pressed(button),
                true,
            );
        }
    }
}

pub(super) struct ConsentWidgetView<'a> {
    pub(super) draw: WidgetSource,
    pub(super) hit: WidgetSource,
    pub(super) overlay: &'a str,
    pub(super) dialog: String,
    pub(super) output: Rect,
    pub(super) panel: Rect,
    pub(super) text_area: Rect,
    pub(super) lines: &'a [ConsentLine],
    pub(super) filter_text: bool,
}

pub(super) fn consent_widget_nodes(
    view: ConsentWidgetView<'_>,
    pointer: Point,
    button_hit: Option<(String, bool, Rect)>,
    extra_hit: Option<WidgetNode>,
) -> Vec<WidgetNode> {
    let mut nodes = vec![widget_node(
        view.overlay,
        "overlay",
        false,
        view.output,
        vec![view.draw.clone()],
    )];
    if !view.panel.contains(pointer) {
        return nodes;
    }
    nodes.push(widget_node(
        view.dialog,
        "dialog",
        false,
        view.panel,
        vec![view.draw.clone()],
    ));
    if let Some((label, enabled, rectangle)) = button_hit {
        nodes.push(widget_node(
            label,
            "button",
            enabled,
            rectangle,
            vec![view.draw, view.hit],
        ));
    } else if let Some(extra) = extra_hit {
        nodes.push(extra);
    } else if view.text_area.contains(pointer) {
        let clip = view.filter_text.then_some(view.text_area);
        let words = view
            .lines
            .iter()
            .filter(|line| {
                clip.is_none_or(|vp| line.y + line.font.line_height > vp.y && line.y < vp.bottom())
            })
            .map(|line| line.text.as_str())
            .collect::<Vec<_>>()
            .join(" ");
        nodes.push(widget_node(
            words
                .chars()
                .take(MAX_WIDGET_LABEL_CHARS)
                .collect::<String>(),
            "text",
            false,
            view.text_area,
            vec![view.draw],
        ));
    }
    nodes
}

pub(super) fn consent_dialog_control_id(
    node: &WidgetNode,
    panel: Rect,
    dialog_id: &str,
    buttons: impl IntoIterator<Item = (Rect, &'static str)>,
) -> Option<String> {
    match node.role.as_str() {
        "dialog" if node.region == WidgetRegion::logical(panel) => Some(dialog_id.to_owned()),
        "button" => buttons
            .into_iter()
            .find(|(rect, _)| node.region == WidgetRegion::logical(*rect))
            .map(|(_, id)| id.to_owned()),
        _ => None,
    }
}
