//! Adapts a `seeddesk-control-ui` form into an untitled Settings page (the window draws the page
//! heading) and translates window events into form calls.

use std::any::Any;
use std::time::{Duration, Instant};

use seeddesk_app_drawing::canvas::Canvas;
use seeddesk_app_drawing::text::Text;
use seeddesk_app_widgets::controls::Look;
use seeddesk_app_widgets::field_input::Input;
use seeddesk_app_widgets::keys;
use seeddesk_app_widgets::scroll_view::Wheel;
use seeddesk_control_ui::form::{App, Key};
use seeddesk_control_ui::{theme, Model, Palette, Style};
use seeddesk_ui::ButtonState;
use smithay_client_toolkit::seat::keyboard::{KeyEvent, Keysym, Modifiers};
use smithay_client_toolkit::seat::pointer::{PointerEventKind, BTN_LEFT};

use crate::page::Page;

pub const STYLE: Style = Style {
    titled: false,
    margin: seeddesk_ui::appearance::theme::settings::SettingsSpacing::ORIGINAL.form_margin,
    radius: seeddesk_ui::appearance::theme::settings::SettingsShape::ORIGINAL.form_radius,
    track: Some(
        seeddesk_ui::appearance::theme::settings::SettingsSpacing::ORIGINAL
            .page_keyboard_scrollbar_width,
    ),
    palette,
};

fn style() -> Style {
    Style {
        margin: seeddesk_ui::appearance::theme::with(|t| t.spacing.settings.form_margin),
        radius: seeddesk_ui::appearance::theme::with(|t| t.shape.settings.form_radius),
        track: Some(crate::theme::spacing(|s| s.page_keyboard_scrollbar_width)),
        ..STYLE
    }
}

fn palette() -> Palette {
    Palette {
        background: crate::theme::role_background(),
        text: crate::theme::role_text(),
        muted: crate::theme::role_text_muted(),
        heading: crate::theme::role_text_strong(),
        button: crate::theme::button(Look::Plain, theme::body_pixels()),
        field: crate::theme::field(theme::body_pixels()),
        chosen: crate::theme::accent(),
        track: crate::theme::role_surface(),
        thumb: seeddesk_ui::appearance::theme::with(|t| t.palette.settings.form_thumb.argb()),
        notice: seeddesk_ui::appearance::theme::with(|t| t.palette.settings.form_notice.argb()),
        notice_text: seeddesk_ui::appearance::theme::with(|t| {
            t.palette.settings.form_notice_text.argb()
        }),
        warning_edge: crate::theme::role_text_error(),
    }
}

/// What a page draws over its form once the form is drawn, given the form as
/// it was laid out: pictures the shared rows have no place for.
pub type Overlay = Box<dyn FnMut(&mut Canvas<'_>, &App)>;

pub struct FormPage {
    app: App,
    overlay: Option<Overlay>,
    /// The setting a search asked for before the form had read its rows. It is shown as soon as
    /// they hold it, unless the person has begun using the form meanwhile.
    pending_reveal: Option<String>,
}

/// What a catalog setting may be called on a page: as the search showed it, as the service pages
/// word it, and in English, which is also how a page without its own translation says it.
fn names_of(setting: &str) -> [&str; 3] {
    let language = seeddesk_app_services::regional::preferences().language;
    [
        crate::localization::CATALOG.text_or_key(language, setting),
        crate::service_locale::CATALOG.text_or_key(language, setting),
        setting,
    ]
}

impl FormPage {
    pub fn with_pointer_assistance_controls(mut self, resume: &str, cancel: &str) -> Self {
        self.app
            .set_pointer_assistance_controls(Some(resume), Some(cancel));
        self
    }
    pub fn new(text: Text, title: &str, model: Box<dyn Model>, wake: Box<dyn Fn() + Send>) -> Self {
        Self {
            app: App::new(text, title, model, wake, STYLE).with_theme_style(style),
            overlay: None,
            pending_reveal: None,
        }
    }

    fn show_setting(&mut self, setting: &str) -> bool {
        names_of(setting)
            .into_iter()
            .any(|name| self.app.reveal_setting(name))
    }

    /// The containing window checks the origin of a personal press in
    /// the seat callback and sends the matching answer back to this form.
    pub fn controls(&mut self) -> &mut App {
        &mut self.app
    }

    pub fn with_overlay(mut self, overlay: Overlay) -> Self {
        self.overlay = Some(overlay);
        self
    }
}

impl Page for FormPage {
    fn leaving(&mut self) {
        self.app.keyboard_left();
    }

    fn shown(&mut self, shown: bool) {
        if !shown {
            self.pending_reveal = None;
        }
        self.app.set_shown(shown);
    }

    fn reveal(&mut self, setting: &str) -> bool {
        let found = self.show_setting(setting);
        // Reading may still move or add rows, so what was shown before is shown again after it.
        self.pending_reveal = (!self.app.loaded()).then(|| setting.to_owned());
        found
    }

    fn key_before_commands(
        &mut self,
        _: &mut Input,
        key: &seeddesk_app_window::shell::Key<'_>,
    ) -> bool {
        key.repeat
            && key.event.keysym == Keysym::space
            && self
                .app
                .view
                .rows
                .iter()
                .any(|row| row.personal && Some(&row.id) == self.app.focus.as_ref())
    }

    fn observe_pointer_assistance(&mut self, enabled: bool) {
        self.app.observe_pointer_assistance(enabled);
    }
    fn pointer_target(
        &self,
        x: f64,
        y: f64,
    ) -> Option<seeddesk_ui::accessibility::pointer::PointerTarget> {
        self.app.pointer_target(x, y)
    }
    fn assist_pointer(
        &mut self,
        target: &seeddesk_ui::accessibility::pointer::PointerTarget,
        operation: seeddesk_ui::accessibility::pointer::PointerOperation,
        position: (f64, f64),
    ) -> bool {
        operation == seeddesk_ui::accessibility::pointer::PointerOperation::PrimaryClick
            && self.app.assisted_click(target, position)
    }
    fn focus_geometry(&self) -> Option<seeddesk_ui::accessibility::geometry::FocusGeometry> {
        seeddesk_control_ui::inspect::focus_geometry(&self.app)
    }

    fn preclose(&self) -> crate::page::Preclose<'_> {
        let what = self
            .app
            .leaving
            .unsaved()
            .map_or(self.app.view.title.as_str(), |unsaved| {
                unsaved.what.as_str()
            });
        if self.app.save_in_progress() {
            crate::page::Preclose::Saving(what)
        } else if self.app.has_unsaved_settings() {
            crate::page::Preclose::Unsaved(what)
        } else {
            crate::page::Preclose::Clean
        }
    }
    fn save_before_close(&mut self) {
        self.app.save_before_parent_close();
    }
    fn discard_before_close(&mut self) {
        self.app.discard_before_parent_close();
    }
    fn cancel_close(&mut self) {
        self.app.cancel_parent_close();
    }

    fn commands(&self) -> seeddesk_app_widgets::commands::Table<u32> {
        self.app.command_table()
    }
    fn command(&mut self, _: &mut Input, action: u32) -> bool {
        self.pending_reveal = None;
        self.app.run_table_command(action)
    }

    fn appearance_changed(&mut self) {
        self.app.appearance_changed();
    }

    fn resized(&mut self, width: i32, height: i32) {
        self.app.resized(width, height);
    }

    fn set_scale(&mut self, scale: i32) {
        self.app.text.set_scale(scale);
    }

    fn poll(&mut self, input: Option<&mut Input>, now: Instant) -> bool {
        let mut changed = false;
        if let Some(input) = input {
            changed |= input.poll(&mut self.app, now);
        }
        changed |= self.app.poll();
        if self.app.loaded() {
            if let Some(setting) = self.pending_reveal.take() {
                changed |= self.show_setting(&setting);
            }
        }
        changed
    }

    fn wait(&self) -> Option<Duration> {
        // A row that moved is held for half a second; the form has to be
        // drawn again when that hold ends.
        self.app.next_settle()
    }

    fn paint(&mut self, canvas: &mut Canvas) {
        seeddesk_control_ui::paint::frame(canvas, &self.app);
        if let Some(overlay) = &mut self.overlay {
            overlay(canvas, &self.app);
        }
    }

    fn key(&mut self, input: &mut Input, event: &KeyEvent, modifiers: Modifiers) -> bool {
        self.pending_reveal = None;
        let typing = self.app.focus.as_ref().is_some_and(|id| {
            self.app.fields.contains_key(id) || self.app.numbers.contains_key(id)
        });
        let held = modifiers.ctrl || modifiers.alt || modifiers.shift || modifiers.logo;
        let field_modifiers = keys::modifiers(modifiers);
        if input.key(
            &mut self.app,
            event.keysym.raw(),
            event.utf8.as_deref(),
            field_modifiers,
        ) {
            return true;
        }
        let typed = keys::typed_text(event.keysym.raw(), event.utf8.as_deref(), field_modifiers);
        let key = match seeddesk_control_ui::key_of(event.keysym, modifiers) {
            // Space alone presses the row the keyboard is on, as Enter does;
            // typed into a field or a number it is a space.
            _ if event.keysym == Keysym::space && !typing && !held => Key::Enter,
            Some(key) => key,
            None => Key::Character,
        };
        if key == Key::Character && typed.is_none() {
            return false;
        }
        self.app.key(key, field_modifiers, typed.as_deref())
    }

    fn keyboard_focus(&mut self, input: &mut Input, focused: bool) -> bool {
        input.focus(&mut self.app, focused);
        if focused {
            self.app.typing_here(true)
        } else {
            self.app.keyboard_left()
        }
    }

    fn pointer(
        &mut self,
        input: &mut Input,
        kind: &PointerEventKind,
        (x, y): (f64, f64),
        modifiers: Modifiers,
    ) -> bool {
        if matches!(
            kind,
            PointerEventKind::Press { .. } | PointerEventKind::Axis { .. }
        ) {
            self.pending_reveal = None;
        }
        let text_handled = match kind {
            PointerEventKind::Enter { .. } | PointerEventKind::Motion { .. } => {
                input.motion(&mut self.app, x)
            }
            PointerEventKind::Press { button, serial, .. } if *button == BTN_LEFT => {
                input.clipboard.serial(*serial);
                input.press(&mut self.app, x, y, modifiers.shift)
            }
            PointerEventKind::Release { button, .. } if *button == BTN_LEFT => {
                input.release(&mut self.app)
            }
            _ => false,
        };
        if text_handled {
            return true;
        }
        match kind {
            PointerEventKind::Enter { .. } | PointerEventKind::Motion { .. } => {
                self.app.pointer_moved(x, y)
            }
            PointerEventKind::Leave { .. } => self.app.pointer_left(),
            PointerEventKind::Press { button, .. } if *button == BTN_LEFT => {
                self.app.pointer_moved(x, y);
                self.app.press(x, y)
            }
            PointerEventKind::Release { button, .. } if *button == BTN_LEFT => {
                self.app.release(x, y)
            }
            PointerEventKind::Axis { vertical, .. }
                if vertical.discrete != 0 && self.app.wheel_number(x, y, vertical.discrete) =>
            {
                true
            }
            PointerEventKind::Axis { vertical, .. } => self.app.wheel(Wheel::of(vertical)),
            PointerEventKind::Press { .. } | PointerEventKind::Release { .. } => false,
        }
    }

    fn hovered_button_state(&mut self) -> Option<ButtonState> {
        self.app.hovered_button_state()
    }

    fn inspect(&mut self, x: f64, y: f64) -> Option<serde_json::Value> {
        serde_json::to_value(seeddesk_control_ui::inspect::payload(&self.app, x, y)?).ok()
    }

    fn inventory(&mut self, max_nodes: u32) -> Option<serde_json::Value> {
        let inventory = seeddesk_control_ui::inspect::inventory(&self.app, max_nodes);
        if !inventory.is_available() {
            return None;
        }
        serde_json::to_value(inventory).ok()
    }

    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
}

#[cfg(test)]
mod tests {
    use super::palette;
    use seeddesk_app_widgets::own_colours::{shortfalls_under, themes};
    use seeddesk_ui::appearance::{presented_argb, Ink};

    /// Verifies WCAG 2 AA contrast floors across all themes (high contrast off/on): 4.5:1 for body
    /// text and 3:1 for warning icon/border against notice band and page background.
    #[test]
    fn settings_warning_palette_meets_wcag_aa_in_every_theme_with_and_without_high_contrast() {
        for high_contrast in [false, true] {
            let snapshots = themes().into_iter().map(|mut snapshot| {
                snapshot.preferences.high_contrast = high_contrast;
                snapshot
            });
            let found = shortfalls_under(snapshots, |reads| {
                let colors = palette();
                let background = presented_argb(colors.background, Ink::Fill);
                let notice = presented_argb(colors.notice, Ink::Fill);
                let notice_text = presented_argb(colors.notice_text, Ink::Text);
                let sign = presented_argb(colors.warning_edge, Ink::Text);
                let border = presented_argb(colors.warning_edge, Ink::Edge);
                reads.text("warning text on notice band", notice_text, notice);
                reads.mark("warning sign on notice band", sign, notice);
                reads.mark("warning border on page background", border, background);
                reads.mark("warning border on notice band", border, notice);
            });
            assert!(
                found.is_empty(),
                "high_contrast={high_contrast}:\n{}",
                found.join("\n")
            );
        }
    }
}
