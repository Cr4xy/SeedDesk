//! Painting a placed tree, through the shared painters only.
//!
//! Every word goes through the shared text face, so the window records it
//! for selection and copying; every control through its shared painter,
//! which marks its text as the control's; every field box keeps its contents
//! unrecorded. Boxes fill through the shared canvas, which applies high
//! contrast. The `const` beside
//! each painter is what Point at... names as the place a node was drawn.

use seeddesk_app_drawing::canvas::Canvas;
use seeddesk_app_drawing::geom::Rect;
use seeddesk_app_drawing::text::{Align, Text};
use seeddesk_app_drawing::widget::WidgetSource;
use seeddesk_app_drawing::widget_source;
use seeddesk_app_widgets::controls::{self, CheckBoxStyle};
use seeddesk_app_widgets::date_picker;
use seeddesk_app_widgets::scrollbar::Look as ScrollbarLook;
use seeddesk_app_widgets::switch::{self, SwitchStyle};

use crate::host::Host;
use crate::tree::{Kind, Tree};

pub const PANEL_DRAW: WidgetSource = widget_source!(Draw);
pub const LABEL_DRAW: WidgetSource = widget_source!(Draw);
pub const PARAGRAPH_DRAW: WidgetSource = widget_source!(Draw);
pub const BUTTON_DRAW: WidgetSource = widget_source!(Draw);
pub const CHECK_DRAW: WidgetSource = widget_source!(Draw);
pub const SWITCH_DRAW: WidgetSource = widget_source!(Draw);
pub const FIELD_DRAW: WidgetSource = widget_source!(Draw);
pub const SCROLLBAR_DRAW: WidgetSource = widget_source!(Draw);

impl<K: Copy + Eq> Tree<K> {
    /// Paint the placed tree into `canvas`. Custom places and split
    /// dividers are drawn by the host, in the order the tree holds them.
    pub fn paint(&self, canvas: &mut Canvas, text: &Text, host: &impl Host<K>) {
        if !self.nodes.is_empty() {
            self.paint_node(0, canvas, text, host);
        }
    }

    fn paint_children(&self, index: usize, canvas: &mut Canvas, text: &Text, host: &impl Host<K>) {
        for child in self.children(index) {
            self.paint_node(child, canvas, text, host);
        }
    }

    fn paint_node(&self, index: usize, canvas: &mut Canvas, text: &Text, host: &impl Host<K>) {
        let node = &self.nodes[index];
        let rect = node.rect;
        if node.visible.is_empty() {
            return;
        }
        if let Some(colour) = node.background {
            canvas.fill(rect, colour);
        }
        if let Some(colour) = node.rule_above {
            canvas.fill(Rect::new(rect.x, rect.y, rect.width, 1), colour);
        }
        match &node.kind {
            Kind::Row { .. }
            | Kind::Column { .. }
            | Kind::Stack
            | Kind::Padding(_)
            | Kind::Wrap { .. } => self.paint_children(index, canvas, text, host),
            Kind::Scroll(scroll) => {
                canvas.clipped(scroll.viewport, |canvas| {
                    self.paint_children(index, canvas, text, host);
                });
                let look = ScrollbarLook::standard();
                let lit = scroll.key.as_ref().is_some_and(|key| host.lit(key));
                scroll
                    .bar
                    .paint(canvas, if lit { look.lit() } else { look });
            }
            Kind::Split { key, split } => {
                self.paint_children(index, canvas, text, host);
                if let Some(split) = split {
                    host.paint_split(canvas, key, split);
                }
            }
            Kind::Spacer => {}
            Kind::Label {
                words,
                size,
                colour,
                align,
                ..
            } => {
                text.draw_in(canvas, rect, *align, words, *size, *colour);
            }
            Kind::Paragraph {
                words: _,
                size,
                colour,
                lines,
            } => {
                let line = text.line_height(*size);
                for (row, words) in lines.iter().enumerate() {
                    let top = rect.y + line * i32::try_from(row).unwrap_or(i32::MAX);
                    text.draw_in(
                        canvas,
                        Rect::new(rect.x, top, rect.width, line),
                        Align::Start,
                        words,
                        *size,
                        *colour,
                    );
                }
            }
            Kind::Button { key, label, style } => {
                controls::button(
                    canvas,
                    text,
                    rect,
                    label,
                    &style.focused(host.focused(key)),
                    host.state(key),
                );
            }
            Kind::Check { key, label } => {
                controls::styled_check_box(
                    canvas,
                    text,
                    rect,
                    label,
                    host.checked(key),
                    host.state(key),
                    &CheckBoxStyle::standard().focused(host.focused(key)),
                );
            }
            Kind::Switch { key, label } => {
                switch::switch(
                    canvas,
                    text,
                    rect,
                    label,
                    host.checked(key),
                    host.state(key),
                    &SwitchStyle::standard().focused(host.focused(key)),
                );
            }
            Kind::Field { key, hint, picker } => {
                if let Some(field) = host.field(key) {
                    controls::field_box(
                        canvas,
                        text,
                        rect,
                        field_content(rect, picker.is_some()),
                        field,
                        host.focused(key),
                        hint,
                    );
                }
                if let Some((picker, kind)) = picker {
                    date_picker::paint_button(
                        canvas,
                        date_picker::button(rect),
                        *kind,
                        host.state(picker),
                        host.picker_open(picker),
                    );
                }
            }
            Kind::Custom { key, .. } => {
                canvas.clipped(node.visible, |canvas| {
                    host.paint_custom(canvas, text, key.as_ref(), rect);
                });
            }
        }
    }
}

/// Where a field's words stand in its box: the shared inset, less the picker
/// button at its end when it has one. The painter and the field's input
/// measure the line in the same box, so the caret lands where the words are.
pub(crate) fn field_content(field: Rect, with_picker: bool) -> Rect {
    if with_picker {
        date_picker::button_text_area(field)
    } else {
        controls::field_text_area(field)
    }
}
