//! Pairing's native dialog. All wording is supplied by the service catalog;
//! codes stay in the transient form and are never interpolated into statuses.
use super::{
    bluez::pairing::{Answer, Kind, Prompt, RequestId},
    pair_form::{Focus, Form},
};
use seeddesk_app_drawing::{
    canvas::Canvas,
    geom::Rect,
    text::{Align, Text},
    widget::{Hierarchy, WidgetSource},
    widget_source,
};
use seeddesk_app_widgets::{
    controls, dialog,
    field_input::View,
    keys::Key,
    scroll_view::{Extent, ScrollView, Wheel},
    theme,
};
use seeddesk_ui::{ButtonInteraction, ButtonState};

pub const DEFINITION: WidgetSource = widget_source!(Definition);
pub const ACTION: WidgetSource = widget_source!(Action);
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Labels {
    pub title: String,
    pub device: String,
    pub instruction: String,
    pub progress: String,
    pub field: String,
    pub code: String,
    pub invalid: String,
    pub cancel: String,
    pub reject: String,
    pub accept: String,
    pub accept_room: String,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Effect {
    Cancel,
    Answer(RequestId, Answer),
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Target {
    request: Option<RequestId>,
    button: usize,
}

pub struct Panel {
    pub form: Form,
    pub labels: Labels,
    pub area: Rect,
    pointer: Option<(f64, f64)>,
    pressing: ButtonInteraction<Target>,
    scroll: ScrollView,
}
impl Panel {
    pub fn new(operation: u64, area: Rect, labels: Labels) -> Self {
        Self {
            form: Form::new(operation),
            labels,
            area,
            pointer: None,
            pressing: Default::default(),
            scroll: ScrollView::new(),
        }
    }
    pub fn update(&mut self, prompt: Option<Prompt>) -> bool {
        let before = self.form.prompt.as_ref().map(|p| p.id);
        let changed = self.form.update(prompt);
        if before != self.form.prompt.as_ref().map(|p| p.id) {
            self.pressing.cancel();
        }
        changed
    }
    pub fn relabel(&mut self, labels: Labels) {
        // Progress occupies a fixed slot. Updating its count must not undo a
        // held Cancel; changed wording or geometry still ends a held press.
        self.labels.progress = labels.progress.clone();
        if self.labels != labels {
            self.pressing.cancel();
        }
        self.labels = labels;
    }
    pub fn resized(&mut self, area: Rect) {
        self.pressing.cancel();
        self.area = area;
    }
    pub fn revoke(&mut self) {
        self.pressing.cancel();
        self.form.revoke();
    }
    fn buttons(&self) -> [dialog::Button<'_>; 3] {
        [
            dialog::Button::plain(&self.labels.cancel).enabled(!self.form.revoked),
            dialog::Button::plain(&self.labels.reject)
                .enabled(self.form.compare() && !self.form.awaiting && !self.form.revoked),
            dialog::Button::primary(&self.labels.accept)
                .room_for(&self.labels.accept_room)
                .enabled(self.form.can_accept()),
        ]
    }
    fn spec<'a>(&'a self, buttons: &'a [dialog::Button<'a>]) -> dialog::Spec<'a> {
        let focus = match self.form.focus {
            Focus::Field => None,
            Focus::Cancel => Some(0),
            Focus::Reject => Some(1),
            Focus::Accept => Some(2),
        };
        dialog::Spec::new(&self.labels.title, &self.labels.device, buttons)
            .note(Some(&self.labels.instruction))
            .steady(6)
            .scrolled(self.scroll.offset())
            .complaint(
                self.form
                    .invalid_edit
                    .then_some(self.labels.invalid.as_str()),
            )
            .content(dialog::Content::exactly(
                theme::field_height() + 3 * theme::button_height(),
            ))
            .focused(focus)
    }
    pub fn layout(&self, text: &Text) -> dialog::Placed {
        dialog::layout(
            self.area,
            text,
            &self.spec(&self.buttons()),
            &dialog::DialogStyle::standard(),
        )
    }
    fn field_area_in(content: Rect) -> Rect {
        Rect::new(
            content.x,
            content.y + theme::button_height(),
            content.width,
            theme::field_height().min((content.height - theme::button_height()).max(0)),
        )
    }
    pub fn field_area(&self, text: &Text) -> Rect {
        Self::field_area_in(self.layout(text).content)
    }
    pub fn field_view<'a>(&'a self, text: &'a Text) -> Option<View<'a>> {
        if !self.form.needs_input() || self.form.focus != Focus::Field {
            return None;
        }
        let field = self.field_area(text);
        Some(super::theme::field().view(text, &self.form.field, field.inset(theme::role_gap())))
    }
    pub fn field_at(&mut self, text: &Text, x: f64, y: f64) -> bool {
        if self.form.needs_input() && self.field_area(text).holds(x, y) {
            self.form.focus = Focus::Field;
            true
        } else {
            false
        }
    }
    fn readable(&self, text: &Text) -> bool {
        if let Some(Prompt {
            kind: Kind::Compare(code),
            ..
        }) = &self.form.prompt
        {
            let area = self.field_area(text);
            area.width
                >= text
                    .display()
                    .measure(code.as_str(), theme::heading_text_size())
                && area.height >= theme::heading_text_size().ceil() as i32
        } else {
            true
        }
    }
    fn active_buttons(&self, text: &Text) -> [dialog::Button<'_>; 3] {
        let mut buttons = self.buttons();
        buttons[2].enabled &= self.readable(text);
        buttons
    }
    pub fn paint(&self, canvas: &mut Canvas, text: &Text) {
        let buttons = self.active_buttons(text);
        let spec = self.spec(&buttons);
        let placed = self.layout(text);
        let hovered = self.current_target(text);
        dialog::paint(
            canvas,
            text,
            &placed,
            &spec,
            &dialog::DialogStyle::standard(),
            |button| {
                let target = self.token(button);
                self.pressing
                    .state(&target, hovered.as_ref(), buttons[button].enabled)
            },
        );
        let content = placed.content;
        let label = Rect::new(
            content.x,
            content.y,
            content.width,
            theme::button_height().min(content.height),
        );
        let area = Self::field_area_in(content);
        if self.form.needs_input() {
            text.draw_in(
                canvas,
                label,
                Align::Left,
                &self.labels.field,
                theme::text_size(),
                theme::role_text(),
            );
            controls::styled_field_box(
                canvas,
                text,
                area,
                area.inset(theme::role_gap()),
                &self.form.field,
                self.form.focus == Focus::Field,
                "",
                &super::theme::field(),
            );
        } else if let Some(code) = self.form.prompt.as_ref().and_then(|p| match &p.kind {
            Kind::Compare(code) | Kind::DisplayPin(code) | Kind::DisplayPasskey { code, .. } => {
                Some(code)
            }
            _ => None,
        }) {
            text.draw_in(
                canvas,
                label,
                Align::Left,
                &self.labels.code,
                theme::text_size(),
                theme::role_text(),
            );
            {
                // Whoever can copy the code can answer for the person.
                let _unrecorded = seeddesk_app_drawing::shown_text::unrecorded();
                text.display().draw_in(
                    canvas,
                    area,
                    Align::Centre,
                    code.as_str(),
                    theme::heading_text_size(),
                    theme::role_text_strong(),
                );
            }
            let progress = Rect::new(
                content.x,
                area.bottom() + theme::role_gap(),
                content.width,
                (content.bottom() - area.bottom() - theme::role_gap()).max(0),
            );
            text.draw_in(
                canvas,
                progress,
                Align::Left,
                &self.labels.progress,
                theme::text_size(),
                theme::role_text_muted(),
            );
        }
    }
    fn token(&self, button: usize) -> Target {
        Target {
            request: self.form.prompt.as_ref().map(|p| p.id),
            button,
        }
    }
    fn target(&self, text: &Text, x: f64, y: f64) -> Option<Target> {
        let button = self.layout(text).button_at(x, y)?;
        self.buttons()
            .get(button)
            .filter(|b| b.enabled && (button != 2 || self.readable(text)))
            .map(|_| self.token(button))
    }
    fn current_target(&self, text: &Text) -> Option<Target> {
        self.pointer.and_then(|(x, y)| self.target(text, x, y))
    }
    pub fn motion(&mut self, x: f64, y: f64) {
        self.pointer = Some((x, y));
    }
    pub fn leave(&mut self) {
        self.pointer = None;
        self.pressing.cancel();
    }
    pub fn press(&mut self, text: &Text) {
        let target = self.current_target(text);
        self.pressing.press(target);
    }
    fn release_inner(&mut self, text: &Text, allow_answer: bool) -> Option<Effect> {
        let target = self.current_target(text);
        let target = self.pressing.release(target.as_ref())?;
        (allow_answer || target.button == 0)
            .then(|| self.activate(target.button, text))
            .flatten()
    }
    pub fn release(&mut self, text: &Text) -> Option<Effect> {
        self.release_inner(text, true)
    }
    /// The button came up while the window does not have the keyboard. Cancel
    /// still cancels; a code is answered only from a window that has it.
    pub fn release_without_answering(&mut self, text: &Text) -> Option<Effect> {
        self.release_inner(text, false)
    }
    pub fn scroll_message(&mut self, text: &Text, wheel: Wheel) -> bool {
        let placed = self.layout(text);
        self.scroll.wheel(
            wheel,
            3,
            placed.message_line_height as f64,
            Extent::new(placed.message_max_scroll.saturating_add(1), 1),
        )
    }
    pub fn key_before_commands(
        &mut self,
        text: &Text,
        key: &seeddesk_app_window::shell::Key<'_>,
    ) -> bool {
        let named = Key::from_keysym(key.keysym());
        if key.repeat
            && matches!(
                named,
                Some(Key::Enter | Key::Space | Key::Tab | Key::Escape)
            )
        {
            return true;
        }
        let m = key.modifiers;
        if !m.control && !m.alt && !m.logo && matches!(named, Some(Key::PageUp | Key::PageDown)) {
            self.key(text, named.expect("a page movement key"), m.shift);
            return true;
        }
        false
    }
    pub fn key(&mut self, text: &Text, key: Key, shift: bool) -> Option<Effect> {
        match key {
            Key::Escape => {
                self.revoke();
                return Some(Effect::Cancel);
            }
            Key::Tab => self.form.step_focus(shift),
            Key::PageUp | Key::PageDown => {
                let placed = self.layout(text);
                let page =
                    (placed.message_extent.viewport / placed.message_line_height.max(1)).max(1);
                self.scroll.scroll_by(
                    if key == Key::PageDown {
                        page as isize
                    } else {
                        -(page as isize)
                    },
                    Extent::new(placed.message_max_scroll.saturating_add(1), 1),
                );
            }
            Key::Enter | Key::Space => {
                let button = match self.form.focus {
                    Focus::Cancel => 0,
                    Focus::Reject => 1,
                    Focus::Accept => 2,
                    Focus::Field if key == Key::Enter => 2,
                    Focus::Field => return None,
                };
                return self.activate(button, text);
            }
            _ => {}
        }
        None
    }
    fn activate(&mut self, button: usize, text: &Text) -> Option<Effect> {
        if !self.buttons().get(button).is_some_and(|b| b.enabled)
            || (button == 2 && !self.readable(text))
        {
            return None;
        }
        if button == 0 {
            self.revoke();
            Some(Effect::Cancel)
        } else {
            self.form
                .answer(button == 2)
                .map(|(id, answer)| Effect::Answer(id, answer))
        }
    }
    pub fn hovered_button_state(&self, text: &Text) -> Option<ButtonState> {
        let target = self.current_target(text)?;
        Some(self.pressing.state(&target, Some(&target), true))
    }
    pub fn inspect(&self, nodes: &mut Hierarchy, text: &Text, x: f64, y: f64) {
        let buttons = self.active_buttons(text);
        let placed = self.layout(text);
        if dialog::inspect(
            nodes,
            &placed,
            &self.spec(&buttons),
            x,
            y,
            &[DEFINITION],
            &[ACTION],
        ) {
            return;
        }
        if self.form.needs_input() {
            nodes.push_rect(
                &self.labels.field,
                "password",
                true,
                self.field_area(text),
                &[DEFINITION, ACTION],
            );
        } else {
            nodes.push_rect(
                &self.labels.code,
                "text",
                false,
                placed.content,
                &[DEFINITION],
            );
        }
    }
}

#[cfg(test)]
#[path = "pair_panel_tests.rs"]
mod tests;
